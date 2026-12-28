//! Actual General processing through compiler-selected immutable factories.
use super::*;

pub(super) fn register(
    key: &str,
    helper: &Path,
    inspection: &OpenFxBinaryInspection,
    plugin: &OpenFxPluginDescriptor,
    description: &OpenFxFilterDescription,
) -> Arc<AtomicUsize> {
    let selections = Arc::new(AtomicUsize::new(0));
    let calls = selections.clone();
    let retained_bytes = serde_json::to_vec(&(
        helper,
        &inspection.binary_path,
        inspection.binary_sha256(),
        &inspection.plugins,
        plugin,
        description,
    ))
    .unwrap()
    .len()
    .saturating_mul(4);
    let helper = helper.to_owned();
    let inspection = inspection.clone();
    let plugin = plugin.clone();
    let description = description.clone();
    register_effect_definition(
        EffectDefinition::new(
            key,
            "General selected inputs fixture",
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
            Arc::new(|effect, context, inputs| {
                assert_eq!(inputs.clock(), EffectProcessorInputClock::Clip);
                let ports = inputs.ports();
                let frame =
                    context.frame_context.expect("fixture binds its exact owner frame context");
                let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason,
                };
                let mut snapshot = parameters(frame.frame_coordinate(context.time), ports.len());
                snapshot.values.insert(
                    "Transition".into(),
                    OpenFxParameterBinding::constant(OpenFxParameterValue::Double(
                        effect.params["Transition"].as_f64().unwrap(),
                    )),
                );
                snapshot.input_ranges = Some(
                    ports
                        .iter()
                        .map(|port| {
                            let EffectImageInputNominalRange::Finite(range) = port.nominal_range
                            else {
                                return Err(invalid(
                                    "fixture expects explicit finite nominal input labels".into(),
                                ));
                            };
                            let interval = EffectFrameContext::new(
                                frame.frame_rate(),
                                frame.project_geometry(),
                                range,
                            )
                            .map_err(|error| invalid(error.to_string()))?;
                            let (first, last) = interval
                                .available_frames()
                                .map_err(|error| invalid(error.to_string()))?;
                            Ok(OpenFxInputRange { first: first as f64, last: last as f64 })
                        })
                        .collect::<Result<Vec<_>, _>>()?
                        .into_boxed_slice(),
                );
                Ok(Some(serde_json::to_value(snapshot).unwrap()))
            }),
            Arc::new(move |names| {
                calls.fetch_add(1, Ordering::SeqCst);
                general_processor_factory(
                    &helper,
                    &inspection,
                    &plugin,
                    &description,
                    names.to_vec(),
                )
                .map_err(|error| EffectGraphBuildError::InvalidExecutionContract {
                    reason: error.to_string(),
                })
            }),
            retained_bytes,
        ),
    )
    .unwrap();
    selections
}

pub(super) fn ports(names: &[&str]) -> Vec<EffectImageInputPort> {
    names
        .iter()
        .map(|name| EffectImageInputPort {
            name: (*name).into(),
            nominal_range: EffectImageInputNominalRange::Finite(
                mondrian_core::TimelineTimeRange::new(at(0.), at(2.)).unwrap(),
            ),
        })
        .collect()
}

pub(super) fn prepare(
    author: &EffectNode,
    ports: &[EffectImageInputPort],
    previous: Option<&PreparedEffectProgram>,
) -> PreparedEffectProgram {
    let definition = effect_definition(&author.effect_type).unwrap();
    let layout = definition
        .prepare_image_inputs(
            author,
            ports,
            EffectProcessorInputClock::Clip,
            previous.and_then(|program| program.image_input_layout(author.id)),
        )
        .unwrap();
    let context = EffectFrameContext::new(
        RATE,
        EffectProjectGeometry::new(WIDTH, HEIGHT, SampleAspectRatio::SQUARE).unwrap(),
        mondrian_core::TimelineTimeRange::new(at(0.), at(9.)).unwrap(),
    )
    .unwrap();
    PreparedEffectProgram::prepare_hierarchical_with_resources(
        std::slice::from_ref(author),
        &[],
        &[],
        &[],
        mondrian_core::WorkingColorSpace::LinearRec709,
        Some(context),
        EffectPreparationContext::new(&LutPreparationCache::uncached())
            .with_image_inputs(&[layout]),
        false,
    )
    .unwrap()
}

pub(super) fn zero(describe: Describe) {
    let (helper, inspection, plugin, description) = selected(describe);
    assert_eq!(
        description.clips.iter().map(|clip| clip.name.as_str()).collect::<Vec<_>>(),
        ["Output"]
    );
    let key = format!(
        "fixture.general.prepared-zero.{}",
        mondrian_core::EffectId::new()
    );
    let selections = register(&key, &helper, &inspection, &plugin, &description);
    let factory =
        general_processor_factory(&helper, &inspection, &plugin, &description, vec![]).unwrap();
    let mut author = EffectNode::new(EffectType::External(key));
    let mut previous: Option<PreparedEffectProgram> = None;
    let mut image_owner = None;
    let mut viewport_owner = None;
    let mut revision = None;
    let mut session = bank(factory.as_ref(), author.id.into());
    // Repeat the same edits on each backing in one session. Changing the
    // backing must replace the instance, editing the parameter must not.
    let edits = [(2.25, 0.25), (6.25, 0.625), (2.25, 0.375)];
    for (image, (current, value)) in edits
        .map(|edit| (true, edit))
        .into_iter()
        .chain(edits.map(|edit| (false, edit)))
    {
        author.params = serde_json::json!({"Transition": value});
        let expected_author = serde_json::to_value(&author).unwrap();
        let program = prepare(&author, &[], previous.as_ref());
        let selected = program.image_input_layout(author.id).unwrap().provider_revision();
        assert_eq!(*revision.get_or_insert(selected), selected);
        assert!(program.named_image_input_binding(author.id).is_none());
        let graph = program.evaluate_with_session(at(current), &mut session).unwrap();
        let mut control = EffectProcessorControl::uncancelled();
        let output = if image {
            let node = graph
                .graph()
                .nodes
                .iter()
                .find(|node| matches!(node.kind, EffectGraphNodeKind::CustomSource { .. }))
                .unwrap()
                .id;
            let layout = session
                .query_processor_image_layout_f32(
                    &graph,
                    node,
                    None,
                    EffectFrameExtent::new(WIDTH, HEIGHT),
                    format(ColorFrameAlpha::StraightFloat),
                    ImageSampling::UNIT_SQUARE,
                    0,
                    &mut control,
                )
                .unwrap();
            assert_eq!(
                layout.raster(),
                Some((EffectFrameExtent::new(WIDTH, HEIGHT), [0, 0]))
            );
            let queried = control.take_feedback().unwrap();
            assert_eq!(queried.iter().count(), 1);
            let queried = queried.iter().next().unwrap();
            let queried_owner = (
                queried.feedback.owner,
                queried.feedback.snapshot.native_owner(),
            );
            assert_eq!(*image_owner.get_or_insert(queried_owner), queried_owner);
            let complete = session
                .produce_processor_image_f32(
                    &graph,
                    node,
                    None,
                    EffectFrameExtent::new(WIDTH, HEIGHT),
                    format(ColorFrameAlpha::StraightFloat),
                    ImageSampling::UNIT_SQUARE,
                    0,
                    &mut control,
                )
                .unwrap();
            assert_eq!(complete.layout(), layout);
            complete.into_image().unwrap().0
        } else {
            session
                .generate_compiled_rgba_f32(
                    EffectFrameExtent::new(WIDTH, HEIGHT),
                    format(ColorFrameAlpha::StraightFloat),
                    ImageSampling::UNIT_SQUARE,
                    &graph,
                    0,
                    &mut control,
                )
                .unwrap()
        };
        assert_eq!(output.pixels().len(), (WIDTH * HEIGHT) as usize);
        assert_eq!(output.format(), format(ColorFrameAlpha::StraightFloat));
        assert_eq!(output.sampling(), ImageSampling::UNIT_SQUARE);
        let expected = [(2. + value) as f32, (-1. + current / 16.) as f32, 3., 0.4];
        for pixel in output.pixels() {
            assert_eq!(pixel.map(f32::to_bits), expected.map(f32::to_bits));
        }
        let feedback = control.take_feedback().unwrap();
        assert_eq!(feedback.iter().count(), 1);
        let receipt = feedback.iter().next().unwrap();
        let actual = (
            receipt.feedback.owner,
            receipt.feedback.snapshot.native_owner(),
        );
        let owner = if image {
            &mut image_owner
        } else {
            &mut viewport_owner
        };
        assert_eq!(
            *owner.get_or_insert(actual),
            actual,
            "parameter reprepare retains the native instance"
        );
        assert_eq!(serde_json::to_value(&author).unwrap(), expected_author);
        previous = Some(program);
    }
    assert_ne!(image_owner.unwrap(), viewport_owner.unwrap());
    assert_eq!(selections.load(Ordering::SeqCst), 1);
    assert_eq!(session.diagnostics().processor_instances, 1);
}
