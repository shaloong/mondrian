//! Unit contracts and original native qualification wrappers.
use super::*;
use crate as app_host;
use mondrian_core::Rational;
use mondrian_effects::*;
#[path = "../../tests/openfx_host/general_fixture.rs"]
mod fixture;
use fixture::{parameters, PORTS, RATE};

#[test]
fn general_output_only_definition_keeps_its_fixed_noimage_contract() {
    let plugin = OpenFxPluginDescriptor {
        identifier: "fixture.general.selection".into(),
        api_version: 1,
        version_major: 1,
        version_minor: 0,
    };
    let inspection = OpenFxBinaryInspection::metadata_fixture(
        PathBuf::from("must-never-load.ofx"),
        "a".repeat(64),
        vec![plugin.clone()],
    );
    let description = OpenFxFilterDescription {
        backend: crate::openfx_host::OpenFxRenderBackend::Cpu,
        frame_order: crate::openfx_host::OpenFxFrameOrder::Independent,
        instance_policy: crate::openfx_host::OpenFxInstancePolicy::MULTI_INSTANCE_FIXTURE,
        identifier: plugin.identifier.clone(),
        label: "General metadata".into(),
        parameters: Vec::new(),
        buttons: Vec::new(),
        group_layout: Vec::new(),
        clips: vec![crate::openfx_host::OpenFxClipDescription {
            name: "Output".into(),
            optional: false,
            temporal_access: false,
            is_mask: false,
            supported_components: vec![crate::openfx_host::OpenFxClipComponent::Rgba],
        }],
    };
    let key = format!(
        "fixture.general.selection.{}",
        mondrian_core::EffectId::new()
    );
    let definition = build_definition_for_key(
        Path::new("must-never-spawn"),
        &inspection,
        &plugin,
        description.clone(),
        &key,
        OpenFxContext::General,
    )
    .expect("Output-only General has an explicit empty layout");
    assert_eq!(definition.key(), key);
    assert!(effect_type_for_plugin(&inspection, &plugin, OpenFxContext::General).is_err());
    let factory = general_processor_factory(
        Path::new("must-never-spawn"),
        &inspection,
        &plugin,
        &description,
        Vec::new(),
    )
    .unwrap();
    assert_eq!(factory.input_role(), EffectFloatProcessorInputRole::NoImage);
    assert!(!factory.requires_input_service());
    register_effect_definition(definition).unwrap();
    let author = instantiate_effect_node(EffectType::External(key)).unwrap();
    let rate = Rational::new(30_000, 1_001);
    let context = EffectFrameContext::new(
        rate,
        EffectProjectGeometry::new(13, 7, mondrian_core::SampleAspectRatio::SQUARE).unwrap(),
        mondrian_core::TimelineTimeRange::new(
            mondrian_core::TimelineTime::ZERO,
            mondrian_core::TimelineTime::new(20 * rate.den, rate.num).unwrap(),
        )
        .unwrap(),
    )
    .unwrap();
    let graph = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        &[author],
        &[],
        &[],
        &[],
        mondrian_core::WorkingColorSpace::LinearRec709,
        context,
        &LutPreparationCache::uncached(),
    )
    .unwrap()
    .evaluate(mondrian_core::TimelineTime::new(7 * rate.den, rate.num).unwrap())
    .unwrap();
    assert!(!graph.requires_source_image());
    assert!(!graph.requires_processor_input_service());
    let params = graph
        .graph()
        .nodes
        .iter()
        .find_map(|node| match &node.kind {
            EffectGraphNodeKind::CustomSource {
                op: EffectRenderOp::Custom { params, .. }, ..
            } => Some(serde_json::from_value::<OpenFxGraphParameters>(params.clone()).unwrap()),
            _ => None,
        })
        .expect("same compiled no-image executor");
    assert_eq!(params.author_frame_rate, rate);
    assert_eq!(
        params.author_time,
        Some(mondrian_core::TimelineTime::new(7 * rate.den, rate.num).unwrap())
    );
    assert!(matches!(params.input_ranges.as_deref(), Some([])));
    assert!((params.timing.frame - 7.).abs() < 1e-9);
}

#[test]
fn general_input_definition_requires_explicit_ports_and_preserves_author_parameters() {
    use crate::openfx_host::{OpenFxClipComponent, OpenFxClipDescription, OpenFxNumericChannel};
    use mondrian_core::{SampleAspectRatio, TimelineTime, TimelineTimeRange};
    let plugin = OpenFxPluginDescriptor {
        identifier: "fixture.general.prepared".into(),
        api_version: 1,
        version_major: 3,
        version_minor: 7,
    };
    let inspection = OpenFxBinaryInspection::metadata_fixture(
        PathBuf::from("must-never-load.ofx"),
        "b".repeat(64),
        vec![plugin.clone()],
    );
    let clip = |name: &str, optional| OpenFxClipDescription {
        name: name.into(),
        optional,
        temporal_access: true,
        is_mask: false,
        supported_components: vec![OpenFxClipComponent::Rgba],
    };
    let rate = Rational::new(30_000, 1_001);
    let at = |halves| TimelineTime::new(halves * rate.den, 2 * rate.num).unwrap();
    let frame = EffectFrameContext::new(
        rate,
        EffectProjectGeometry::new(13, 7, SampleAspectRatio::new(2, 1).unwrap()).unwrap(),
        TimelineTimeRange::new(at(0), at(40)).unwrap(),
    )
    .unwrap();
    for optional in [false, true] {
        let key = format!(
            "fixture.general.prepared.{}",
            mondrian_core::EffectId::new()
        );
        let definition = build_definition_for_key(
            Path::new("must-never-spawn"),
            &inspection,
            &plugin,
            OpenFxFilterDescription {
                backend: crate::openfx_host::OpenFxRenderBackend::Cpu,
                frame_order: crate::openfx_host::OpenFxFrameOrder::Independent,
                instance_policy: crate::openfx_host::OpenFxInstancePolicy::MULTI_INSTANCE_FIXTURE,
                identifier: plugin.identifier.clone(),
                label: "Prepared General".into(),
                buttons: Vec::new(),
                group_layout: Vec::new(),
                clips: vec![
                    clip("Output", false),
                    clip("Input B", optional),
                    clip("Input A", true),
                ],
                parameters: vec![crate::openfx_host::OpenFxParameterDescription {
                    name: "Transition".into(),
                    label: "Editable General value".into(),
                    hint: String::new(),
                    default_value: OpenFxParameterValue::Double(0.125),
                    choices: vec![],
                    preferred_interpolation:
                        mondrian_core::automation::ParameterInterpolation::Linear,
                    double_type: Some(OpenFxDoubleType::Plain),
                    spatial_defaults: None,
                    show_time_marker: false,
                    string_mode: None,
                    parametric_channel_labels: Vec::new(),
                    parametric_background: false,
                    numeric_channels: vec![OpenFxNumericChannel {
                        minimum: -2.,
                        maximum: 2.,
                        display_minimum: -1.,
                        display_maximum: 1.,
                    }],
                    can_animate: true,
                    secret: false,
                    persistent: true,
                    enabled: true,
                }],
            },
            &key,
            OpenFxContext::General,
        )
        .expect("a declaration can be registered without choosing or loading sources");
        register_effect_definition(definition).unwrap();
        let mut author = instantiate_effect_node(EffectType::External(key)).unwrap();
        let path = author.properties.iter().next().unwrap().0.to_owned();
        author.properties.set_static_value(&path, PropertyValue::Double(0.625)).unwrap();
        // Opaque legacy params cannot override the canonical authored property.
        author.params = serde_json::json!({"Transition": -1.5});
        let snapshot = serde_json::to_value(&author).unwrap();
        let definition = effect_definition(&author.effect_type).unwrap();
        let prepare = |inputs: &[PreparedEffectImageInputs]| {
            PreparedEffectProgram::prepare_hierarchical_with_resources(
                std::slice::from_ref(&author),
                &[],
                &[],
                &[],
                mondrian_core::WorkingColorSpace::LinearRec709,
                Some(frame),
                EffectPreparationContext::new(&LutPreparationCache::uncached())
                    .with_image_inputs(inputs),
                false,
            )
        };
        assert!(
            prepare(&[]).is_err(),
            "even all-optional declarations need explicit intent"
        );
        let empty =
            definition.prepare_image_inputs(&author, &[], EffectProcessorInputClock::Clip, None);
        if optional {
            let program = prepare(&[empty.unwrap()]).unwrap();
            let graph = program.evaluate(at(14)).unwrap();
            assert!(!graph.requires_source_image());
            assert!(!graph.requires_processor_input_service());
        } else {
            assert!(empty.is_err(), "every required input must be connected");
        }
        let ports = [
            EffectImageInputPort {
                name: "Input A".into(),
                nominal_range: EffectImageInputNominalRange::Finite(
                    TimelineTimeRange::new(at(-7), at(11)).unwrap(),
                ),
            },
            EffectImageInputPort {
                name: "Input B".into(),
                nominal_range: EffectImageInputNominalRange::Finite(
                    TimelineTimeRange::new(at(4), at(10)).unwrap(),
                ),
            },
        ];
        let layout = definition
            .prepare_image_inputs(&author, &ports, EffectProcessorInputClock::Clip, None)
            .unwrap();
        let program = prepare(std::slice::from_ref(&layout)).unwrap();
        let graph = program.evaluate(at(14)).unwrap();
        assert!(!graph.requires_source_image());
        assert!(graph.requires_processor_input_service());
        let parameters = graph
            .graph()
            .nodes
            .iter()
            .find_map(|node| match &node.kind {
                EffectGraphNodeKind::CustomSource {
                    op: EffectRenderOp::Custom { params, .. },
                    ..
                } => Some(serde_json::from_value::<OpenFxGraphParameters>(params.clone()).unwrap()),
                _ => None,
            })
            .unwrap();
        assert_eq!(parameters.author_frame_rate, rate);
        assert_eq!(parameters.timing.frame, 7.);
        let ranges = parameters.input_ranges.unwrap();
        assert_eq!(
            ranges.iter().map(|r| (r.first, r.last)).collect::<Vec<_>>(),
            [(-4., 1.), (2., 6.)]
        );
        assert_eq!(
            parameters.values["Transition"].value,
            OpenFxParameterValue::Double(0.625)
        );
        let mut invalid_ports = ports.clone();
        invalid_ports[0].name = "Undeclared".into();
        assert!(definition
            .prepare_image_inputs(
                &author,
                &invalid_ports,
                EffectProcessorInputClock::Clip,
                None
            )
            .is_err());
        let foreign_clock = definition
            .prepare_image_inputs(&author, &ports, EffectProcessorInputClock::Sequence, None)
            .unwrap();
        assert!(prepare(&[foreign_clock]).is_err());
        let mut unbounded = ports;
        unbounded[0].nominal_range = EffectImageInputNominalRange::Unbounded;
        let unbounded = definition
            .prepare_image_inputs(&author, &unbounded, EffectProcessorInputClock::Clip, None)
            .unwrap();
        let program = prepare(&[unbounded]).unwrap();
        let graph = program.evaluate(at(14)).unwrap();
        let params = graph
            .graph()
            .nodes
            .iter()
            .find_map(|node| match &node.kind {
                EffectGraphNodeKind::CustomSource {
                    op: EffectRenderOp::Custom { params, .. },
                    ..
                } => Some(params),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            params["input_ranges"][0],
            serde_json::json!({
                "first": "-infinity", "last": "+infinity"
            })
        );
        let decoded: OpenFxGraphParameters = serde_json::from_value(params.clone()).unwrap();
        let ranges = decoded.input_ranges.unwrap();
        assert_eq!(
            (ranges[0].first, ranges[0].last),
            (f64::NEG_INFINITY, f64::INFINITY)
        );
        assert_eq!((ranges[1].first, ranges[1].last), (2., 6.));
        assert_eq!(serde_json::to_value(&author).unwrap(), snapshot);
    }
}

#[test]
fn compiled_general_snapshot_requires_original_clock_and_exact_connection_ranges() {
    use crate::openfx_host::OpenFxInputLayout;
    let layout = OpenFxInputLayout::named_rgba(PORTS.map(String::from));
    assert!(parameters(2.25, PORTS.len()).validate_input_contract(&layout).is_ok());
    for count in [0, PORTS.len() - 1, PORTS.len() + 1] {
        assert!(matches!(
            parameters(2.25, count).validate_input_contract(&layout),
            Err(EffectProcessorInvocationError::InputFailed(_))
        ));
    }
    let mut foreign = parameters(2.25, PORTS.len());
    foreign.timing.frame_rate = RATE.to_f64() + 1.;
    assert!(matches!(
        foreign.validate_input_contract(&layout),
        Err(EffectProcessorInvocationError::InputFailed(_))
    ));
    let mut invalid = parameters(2.25, PORTS.len());
    invalid.author_frame_rate = Rational::new(0, 1);
    assert!(invalid.validate_input_contract(&layout).is_err());
    let zero = OpenFxInputLayout::Named(Box::new([]));
    let mut empty = parameters(2.25, 0);
    assert!(empty.validate_input_contract(&zero).is_ok());
    assert!(empty.validate_input_contract(&OpenFxInputLayout::OutputOnly).is_err());
    empty.input_ranges = None;
    assert!(empty.validate_input_contract(&zero).is_err());
    assert!(empty.validate_input_contract(&OpenFxInputLayout::OutputOnly).is_ok());
    assert!(empty.validate_input_contract(&OpenFxInputLayout::Source).is_ok());
}

#[test]
#[ignore = "requires owned GeneralProbe and same-source normal Product under native supervision"]
fn normal_product_general_three_inputs_keep_original_owner_and_recover_source_failures() {
    const TEST: &str = "openfx_effect::general_native_tests::normal_product_general_three_inputs_keep_original_owner_and_recover_source_failures";
    if !crate::openfx_host::shared_frame_tests::qualification_child(
        TEST,
        &[("MONDRIAN_OPENFX_GENERAL_MODE", "normal")],
    ) {
        return;
    }
    fixture::run_three_inputs(
        Some(crate::openfx_host::refuse_next_packet_allocation),
        describe_observed,
    );
}

#[test]
#[ignore = "requires owned GeneralProbe and same-source normal Product under native supervision"]
fn normal_product_general_compiled_graph_keeps_owner_and_recovers_sources() {
    const TEST: &str = "openfx_effect::general_native_tests::normal_product_general_compiled_graph_keeps_owner_and_recovers_sources";
    if !crate::openfx_host::shared_frame_tests::qualification_child(
        TEST,
        &[("MONDRIAN_OPENFX_GENERAL_MODE", "normal")],
    ) {
        return;
    }
    fixture::run_three_inputs_graph(
        Some(crate::openfx_host::refuse_next_packet_allocation),
        describe_observed,
    );
}

#[test]
#[ignore = "requires owned GeneralProbe, same-source Product and bounded native lab"]
fn normal_product_nominal_input_ranges_update_without_recreating_owner() {
    const TEST: &str = "openfx_effect::general_native_tests::normal_product_nominal_input_ranges_update_without_recreating_owner";
    if !crate::openfx_host::shared_frame_tests::qualification_child(
        TEST,
        &[
            ("MONDRIAN_OPENFX_GENERAL_MODE", "normal"),
            ("MONDRIAN_OPENFX_GENERAL_RANGE_UPDATES", "1"),
        ],
    ) {
        return;
    }
    fixture::run_nominal_range_updates(describe_observed);
}

#[test]
#[ignore = "requires owned Output-only GeneralProbe and same-source Product under native supervision"]
fn normal_product_prepared_empty_layout_keeps_parameter_edits_and_native_owner() {
    const TEST: &str = "openfx_effect::general_native_tests::normal_product_prepared_empty_layout_keeps_parameter_edits_and_native_owner";
    if !crate::openfx_host::shared_frame_tests::qualification_child(
        TEST,
        &[("MONDRIAN_OPENFX_GENERAL_MODE", "source-free")],
    ) {
        return;
    }
    fixture::run_prepared_zero_inputs(describe_observed);
}

#[test]
#[ignore = "requires owned zero-input GeneralProbe and same-source normal Product under native supervision"]
fn normal_product_general_zero_uses_existing_noimage_graph_and_retains_instance() {
    const TEST: &str = "openfx_effect::general_native_tests::normal_product_general_zero_uses_existing_noimage_graph_and_retains_instance";
    if !crate::openfx_host::shared_frame_tests::qualification_child(
        TEST,
        &[("MONDRIAN_OPENFX_GENERAL_MODE", "zero")],
    ) {
        return;
    }
    fixture::run_zero_inputs(describe_observed);
}

fn describe_observed(
    helper: &Path,
    inspection: &OpenFxBinaryInspection,
    plugin: &OpenFxPluginDescriptor,
    context: OpenFxContext,
) -> OpenFxFilterDescription {
    let observed = observe_selected_openfx_with_checkpoint(
        helper,
        inspection,
        plugin,
        context,
        &mut || Ok(()),
    )
    .unwrap();
    assert!(observed.notices.complete && !observed.notices.fatal);
    assert_eq!(observed.notices.requested_plugin, *plugin);
    observed.outcome.unwrap()
}

#[test]
#[ignore = "requires owned GeneralProbe, same-source normal Product and controlled parent target refusal"]
fn complete_image_target_refusal_preserves_original_bank_owner() {
    const TEST: &str = "openfx_effect::general_native_tests::complete_image_target_refusal_preserves_original_bank_owner";
    if !crate::openfx_host::shared_frame_tests::qualification_child(
        TEST,
        &[("MONDRIAN_OPENFX_GENERAL_MODE", "domain-query")],
    ) {
        return;
    }
    let (helper, inspection, plugin, _) = fixture::selected(describe_observed);
    let kind =
        register_selected_openfx_version(&helper, &inspection, &plugin, OpenFxContext::General)
            .unwrap();
    let mut author = instantiate_effect_node(kind.clone()).unwrap();
    let parameter = author.properties.iter().next().unwrap().1.descriptor.parameter_id().clone();
    author
        .set_static_value_by_parameter(&parameter, PropertyValue::Double(0.25))
        .unwrap();
    let context = EffectFrameContext::new(
        RATE,
        EffectProjectGeometry::new(4, 3, mondrian_core::SampleAspectRatio::SQUARE).unwrap(),
        mondrian_core::TimelineTimeRange::new(
            mondrian_core::TimelineTime::ZERO,
            mondrian_core::TimelineTime::new(9, 24).unwrap(),
        )
        .unwrap(),
    )
    .unwrap();
    let program = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        std::slice::from_ref(&author),
        &[],
        &[],
        &[],
        mondrian_core::WorkingColorSpace::LinearRec709,
        context,
        &LutPreparationCache::uncached(),
    )
    .unwrap();
    let graph = program.evaluate(mondrian_core::TimelineTime::new(3, 32).unwrap()).unwrap();
    let node = graph
        .graph()
        .nodes
        .iter()
        .find(|node| matches!(node.kind, EffectGraphNodeKind::CustomSource { .. }))
        .unwrap()
        .id;
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        mondrian_core::ColorFrameAlpha::StraightFloat,
    );
    let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
    let mut bank = EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: 1,
        max_processor_bytes: 64 * 1024 * 1024,
        ..EffectExecutionSessionConfig::uncached(512 * 1024 * 1024)
    });
    let mut control = EffectProcessorControl::uncancelled();
    let layout = bank
        .query_processor_image_layout_f32(
            &graph,
            node,
            None,
            EffectFrameExtent::new(4, 3),
            format,
            sampling,
            0,
            &mut control,
        )
        .unwrap();
    let feedback = control.take_feedback().unwrap();
    let receipt = feedback.iter().next().unwrap();
    let owner = (
        receipt.feedback.owner,
        receipt.feedback.snapshot.native_owner(),
    );
    let serial = receipt.feedback.snapshot.invocation();
    let guard = crate::openfx_host::refuse_next_full_image_target();
    let refused = bank.produce_processor_image_f32(
        &graph,
        node,
        None,
        EffectFrameExtent::new(4, 3),
        format,
        sampling,
        0,
        &mut control,
    );
    drop(guard);
    assert!(
        matches!(refused, Err(EffectFloatExecutionError::CustomProcessor(EffectExecutionError::ProcessorPreflightResourceRefused { receipt, .. })) if receipt.retention == EffectProcessorRetention::Retained)
    );
    let feedback = control.take_feedback().unwrap();
    let receipt = feedback.iter().next().unwrap();
    assert_eq!(
        (
            receipt.feedback.owner,
            receipt.feedback.snapshot.native_owner()
        ),
        owner
    );
    assert_eq!(receipt.feedback.snapshot.invocation(), serial + 1);
    let recovered = bank
        .produce_processor_image_f32(
            &graph,
            node,
            None,
            EffectFrameExtent::new(4, 3),
            format,
            sampling,
            0,
            &mut control,
        )
        .unwrap();
    assert_eq!(recovered.layout(), layout);
    assert!(
        recovered
            .image()
            .unwrap()
            .0
            .pixels()
            .iter()
            .all(|pixel| pixel[0] == 1. && pixel[2..] == [-2., 1.5]),
        "refused target did not run DSP or reset the native owner"
    );
    let feedback = control.take_feedback().unwrap();
    let receipt = feedback.iter().next().unwrap();
    assert_eq!(
        (
            receipt.feedback.owner,
            receipt.feedback.snapshot.native_owner()
        ),
        owner
    );
    assert_eq!(receipt.feedback.snapshot.invocation(), serial + 2);
    assert!(!effect_extension_runtime_status(&kind.key()).unwrap().disabled);
    bank.retire_processor_resources();
    assert_eq!(bank.diagnostics().processor_instances, 0);
}
