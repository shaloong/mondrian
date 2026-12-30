use super::*;
use crate::graph::EffectGraphNodeKind;
use mondrian_core::{
    automation::{
        Keyframe, PropertyHost, PropertyMutation, PropertyValue, PropertyValueType,
        QualifierSample, QualifierSampleOperation, QualifierSampleSet,
    },
    TimelineTime, WorkingColorSpace,
};

const TEST_WORKING_SPACE: WorkingColorSpace = WorkingColorSpace::LinearRec709;

fn tt(frame: i64) -> TimelineTime {
    TimelineTime::new(frame, 25).expect("valid test time")
}

#[test]
fn frame_projection_preserves_exact_native_image_periods_on_sequence_grids() {
    let geometry = EffectProjectGeometry::new(1, 1, SampleAspectRatio::SQUARE).unwrap();
    for (rate, start) in [
        (Rational::new(30000, 1001), 15),
        (Rational::new(24000, 1001), 9),
        (Rational::new(60000, 1001), -15),
        (Rational::new(60, 1), 123),
    ] {
        let first = TimelineTime::new(start * rate.den, rate.num).unwrap();
        let period = TimelineTime::new(rate.den, rate.num).unwrap();
        let range = TimelineTimeRange::new(first, period).unwrap();
        let context = EffectFrameContext::new(rate, geometry, range).unwrap();
        assert_eq!(context.available_frames().unwrap(), (start, start));
        for quarter in -1..=4 {
            let coordinate = 4 * start + quarter;
            let time = TimelineTime::new(coordinate * rate.den, 4 * rate.num).unwrap();
            let projected = context.frame_coordinate(time);
            assert_eq!(projected, coordinate as f64 / 4.0, "{rate:?} at {time:?}");
            assert_eq!(
                projected >= start as f64 && projected < (start + 1) as f64,
                range.contains(time).unwrap(),
                "exact image-period ownership must survive Double lowering"
            );
        }
    }
}

#[test]
fn project_geometry_validates_external_coordinates_without_raster_limits() {
    assert_eq!(
        EffectProjectGeometry::new(0, 7, SampleAspectRatio::SQUARE),
        Err(EffectProjectGeometryError::EmptyExtent)
    );
    assert_eq!(
        EffectProjectGeometry::new(10, 0, SampleAspectRatio::SQUARE),
        Err(EffectProjectGeometryError::EmptyExtent)
    );
    let parse = |width, height, numerator, denominator| {
        serde_json::from_value::<EffectProjectGeometry>(serde_json::json!({
            "width": width, "height": height,
            "pixel_aspect_ratio": {"numerator": numerator, "denominator": denominator}
        }))
    };
    assert!(parse(10, 7, 0, 1).is_err());
    assert!(parse(10, 7, 1, 0).is_err());
    assert!(parse(0, 7, 1, 1).is_err());
    let geometry = parse(10, 7, 4, 2).expect("equivalent ratios normalize");
    assert_eq!(geometry.canonical_size(), [20.0, 7.0]);
    assert_eq!(
        geometry.pixel_aspect_ratio(),
        SampleAspectRatio::new(2, 1).unwrap()
    );
    let mut wire = serde_json::to_value(geometry).expect("geometry wire");
    assert_eq!(
        serde_json::from_value::<EffectProjectGeometry>(wire.clone()).unwrap(),
        geometry
    );
    wire["offset"] = serde_json::json!([1, 0]);
    assert!(serde_json::from_value::<EffectProjectGeometry>(wire).is_err());
    let huge = EffectProjectGeometry::new(
        u32::MAX,
        u32::MAX,
        SampleAspectRatio::new(u32::MAX, 1).unwrap(),
    )
    .expect("coordinates are not allocation");
    assert!(huge.canonical_size().iter().all(|v| v.is_finite()));
    let invalid_ratio: SampleAspectRatio =
        serde_json::from_value(serde_json::json!({"numerator": 1, "denominator": 0})).unwrap();
    assert_eq!(
        EffectProjectGeometry::new(10, 7, invalid_ratio),
        Err(EffectProjectGeometryError::InvalidPixelAspectRatio)
    );
}

#[test]
fn frame_context_covers_subframe_clip_range_without_dropping_it() {
    let range = TimelineTimeRange::new(
        TimelineTime::new(1, 100).expect("start"),
        TimelineTime::new(1, 100).expect("duration"),
    )
    .expect("short range");
    let context = EffectFrameContext::new(
        Rational::FPS_25,
        EffectProjectGeometry::new(10, 7, SampleAspectRatio::SQUARE).unwrap(),
        range,
    )
    .expect("subframe range remains renderable");
    assert_eq!(context.available_frames().expect("frame bounds"), (0, 0));
    assert_eq!(context.frame_coordinate(range.start), 0.25);

    let ntsc = EffectFrameContext::new(
        Rational::FPS_23976,
        EffectProjectGeometry::new(10, 7, SampleAspectRatio::new(4, 3).expect("sample aspect"))
            .unwrap(),
        TimelineTimeRange::new(
            TimelineTime::ZERO,
            TimelineTime::new(1001, 24000).expect("one frame"),
        )
        .expect("frame range"),
    )
    .expect("NTSC context");
    assert_eq!(ntsc.available_frames().expect("NTSC bounds"), (0, 0));
    assert_eq!(
        ntsc.frame_coordinate(ntsc.available_range().end().expect("end")),
        1.0
    );
    assert_eq!(ntsc.pixel_aspect_ratio().to_f64(), 4.0 / 3.0);
}

fn test_extension_execution_contract() -> EffectExecutionContract {
    EffectExecutionContract {
        execution_modes: crate::EffectExecutionModes::CPU_F32,
        determinism: crate::EffectDeterminism::Deterministic,
        state_model: crate::EffectStateModel::Stateless,
        temporal_input: crate::EffectTemporalInputExtent::CURRENT_FRAME,
        roi_propagation: crate::EffectRoiPropagation::PixelLocal,
        resource_lifetime: crate::EffectResourceLifetime::Frame,
        topology: crate::EffectGraphTopology::LinearChain,
    }
}

fn test_custom_execution_contract() -> EffectExecutionContract {
    EffectExecutionContract {
        roi_propagation: crate::EffectRoiPropagation::UnknownRequiresFullFrame,
        execution_modes: crate::EffectExecutionModes::CPU_U8,
        ..test_extension_execution_contract()
    }
}

#[test]
fn authored_float_custom_backend_executes_through_compiled_graph() {
    let extension_type = EffectType::External("plugin.test.float.custom_backend".to_owned());
    register_effect_definition(
        EffectDefinition::new(
            extension_type.key(),
            "Float Custom",
            PropertyBag::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            roi_propagation: crate::EffectRoiPropagation::UnknownRequiresFullFrame,
            ..test_extension_execution_contract()
        })
        .with_custom_float_render_backend(
            Arc::new(|_, _| Ok(Some(serde_json::json!({ "gain": 0.25 })))),
            None,
            EffectCachePolicy::Deterministic,
            Arc::new(|pixels, params, _| {
                pixels[0][0] += params["gain"].as_f64().unwrap_or_default() as f32;
                Ok(())
            }),
        ),
    )
    .expect("register float custom effect");
    let effect = EffectNode::with_defaults(extension_type);
    let compiled = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile float custom effect");
    assert!(crate::compiled_effect_graph_supports_rgba_f32(&compiled));
    assert_eq!(
        crate::apply_compiled_effect_graph_rgba_f32(
            crate::EffectFloatFrameView::new(
                crate::EffectFrameExtent::new(1, 1),
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &[[2.0, -0.25, 0.5, 1.0]]
            ),
            &compiled,
            0
        )
        .expect("execute float custom effect")
        .pixels(),
        vec![[2.25, -0.25, 0.5, 1.0]]
    );
}

#[test]
fn production_instantiation_requires_a_registered_definition_and_forks_owner_identity() {
    let first =
        instantiate_effect_node(EffectType::GaussianBlur).expect("registered built-in Effect");
    let second = instantiate_effect_node(EffectType::GaussianBlur)
        .expect("second registered built-in Effect");
    let first_property = first.properties.iter().next().expect("built-in property").1;
    let second_property = second.properties.iter().next().expect("built-in property").1;

    assert_ne!(first.id, second.id);
    assert_ne!(first_property.track_id, second_property.track_id);
    assert_eq!(first_property.descriptor, second_property.descriptor);
    assert_eq!(
        first_property.static_value(),
        second_property.static_value()
    );

    let missing = EffectType::External("plugin.test.not_registered".to_owned());
    assert!(matches!(
        instantiate_effect_node(missing),
        Err(EffectInstantiationError::DefinitionUnavailable { .. })
    ));
}

fn emitted_op_contract_violation(
    key: &str,
    contract: EffectExecutionContract,
    op: EffectRenderOp,
) -> crate::EffectExecutionContractViolation {
    let effect_type = EffectType::External(key.to_owned());
    register_effect_definition(
        EffectDefinition::new(
            effect_type.key(),
            "Contract Validation",
            PropertyBag::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(contract)
        .with_graph_builder(Arc::new(move |_, _, graph| {
            graph.append_unary(op.clone());
            Ok(())
        })),
    )
    .expect("register contract validation definition");
    match build_effect_render_graph(
        &[EffectNode::new(effect_type)],
        TimelineTime::ZERO,
        TEST_WORKING_SPACE,
    )
    .expect_err("optimistic declaration must fail closed")
    {
        EffectGraphBuildError::ExecutionContractViolation { violation, .. } => *violation,
        other => panic!("unexpected graph error: {other:?}"),
    }
}

#[test]
fn compile_clip_effect_graph_reuses_static_identity_for_empty_clip() {
    let first =
        compile_clip_effect_graph(&[], &[], tt(0), TEST_WORKING_SPACE).expect("identity graph");
    let second =
        compile_clip_effect_graph(&[], &[], tt(100), TEST_WORKING_SPACE).expect("identity graph");

    assert!(Arc::ptr_eq(&first, &second));
    assert!(first.graph().is_identity());
}

#[test]
fn compile_clip_effect_graph_reuses_static_identity_for_disabled_effects() {
    let mut effect = EffectNode::with_defaults(EffectType::GaussianBlur);
    effect.is_enabled = false;

    let first = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE)
        .expect("identity graph");
    let second =
        compile_clip_effect_graph(&[], &[], tt(0), TEST_WORKING_SPACE).expect("identity graph");

    assert!(Arc::ptr_eq(&first, &second));
    assert!(first.graph().is_identity());
}

#[test]
fn builtin_effect_properties_are_animatable() {
    let mut effect = EffectNode::with_defaults(EffectType::GaussianBlur);
    let radius_path = EffectType::GaussianBlur.property_path("radius");
    effect
        .apply_property_mutation(PropertyMutation::SetKeyframe {
            path: radius_path.clone(),
            keyframe: Keyframe::linear(tt(0), PropertyValue::Float(8.0)),
        })
        .expect("set start keyframe");
    effect
        .apply_property_mutation(PropertyMutation::SetKeyframe {
            path: radius_path.clone(),
            keyframe: Keyframe::linear(tt(10), PropertyValue::Float(28.0)),
        })
        .expect("set end keyframe");

    let value = effect
        .evaluate_property(&radius_path, tt(5))
        .and_then(|value| value.as_f32())
        .expect("evaluate blur");
    assert!((value - 18.0).abs() < 0.01);
}

#[test]
fn builtin_effect_keys_and_property_namespaces_are_canonical() {
    let builtins = EffectType::BUILTINS;
    for effect_type in builtins {
        let key = effect_type.key();
        let namespace = effect_type.property_namespace();
        assert_eq!(
            key.strip_prefix("builtin."),
            Some(namespace.as_str()),
            "builtin key and property namespace should stay in lockstep for {effect_type:?}"
        );

        let properties = default_properties_for(effect_type.clone());
        let mut parameter_ids = std::collections::BTreeSet::new();
        for (path, property) in properties.iter() {
            assert!(
                path.starts_with(&format!("effect.{namespace}.")),
                "property path {path} should use canonical namespace {namespace}"
            );
            assert!(
                parameter_ids.insert(property.descriptor.parameter_id().clone()),
                "parameter IDs must be unique within {effect_type:?}"
            );
            assert!(
                property
                    .descriptor
                    .parameter_id()
                    .as_str()
                    .starts_with(&format!("mondrian.effect.{key}.")),
                "built-in parameter identity must be definition-stable"
            );
        }
    }
}

fn hue_saturation_op(graph: &EffectRenderGraph) -> Option<(crate::HueBand, [f32; 7])> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::HueSaturation { grade }, ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::HueSaturation { grade }, ..
        } => Some((grade.band(), grade.author_controls())),
        _ => None,
    })
}

fn black_and_white_op(graph: &EffectRenderGraph) -> Option<crate::BlackAndWhiteGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::BlackAndWhite { grade }, ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::BlackAndWhite { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

#[test]
fn black_and_white_defaults_compile_to_the_listed_weights() {
    let effect = instantiate_effect_node(EffectType::BlackAndWhite)
        .expect("registered Black and White definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate default Black and White");

    let grade = black_and_white_op(&graph).expect("black and white defaults reach the op");
    assert_eq!(grade.weights(), [40.0, 60.0, 40.0, 60.0, 20.0, 80.0]);
    assert_eq!(grade.tint_amount(), 0.0);
    assert_eq!(grade.tint_color(), [0.88, 0.83, 0.70]);
}

#[test]
fn black_and_white_authored_state_reaches_the_operation() {
    let mut effect = instantiate_effect_node(EffectType::BlackAndWhite)
        .expect("registered Black and White definition");
    for (parameter, value) in [
        ("red", PropertyValue::Float(120.0)),
        ("magenta", PropertyValue::Float(-40.0)),
        ("tint_amount", PropertyValue::Float(0.5)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::BlackAndWhite.property_path(parameter),
                value,
            })
            .unwrap_or_else(|error| panic!("author Black and White {parameter}: {error}"));
    }
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::BlackAndWhite.property_path("tint_color"),
            value: PropertyValue::Color(mondrian_core::Color { r: 0.5, g: 0.25, b: 0.75, a: 1.0 }),
        })
        .expect("author the tint color");

    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate authored Black and White");
    let grade = black_and_white_op(&graph).expect("authored state reaches the op");
    assert_eq!(grade.weights(), [120.0, 60.0, 40.0, 60.0, 20.0, -40.0]);
    assert_eq!(grade.tint_amount(), 0.5);
    assert_eq!(grade.tint_color(), [0.5, 0.25, 0.75]);
}

#[test]
fn black_and_white_rejects_author_values_outside_the_declared_ranges() {
    for (parameter, value) in [
        ("red", PropertyValue::Float(301.0)),
        ("cyan", PropertyValue::Float(-201.0)),
        ("tint_amount", PropertyValue::Float(1.5)),
    ] {
        let mut effect = instantiate_effect_node(EffectType::BlackAndWhite)
            .expect("registered Black and White definition");
        assert!(
            effect
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: EffectType::BlackAndWhite.property_path(parameter),
                    value,
                })
                .is_err(),
            "{parameter} must reject values outside the authored contract"
        );
    }
}

#[test]
fn black_and_white_converts_hue_weighted_lightness_without_clamping() {
    let mut effect = instantiate_effect_node(EffectType::BlackAndWhite)
        .expect("registered Black and White definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::BlackAndWhite.property_path("red"),
            value: PropertyValue::Float(300.0),
        })
        .expect("author Black and White");

    // A saturated red keeps the red weight (lightness 0.5 * 3 = 1.5), a
    // neutral gray keeps its own lightness, and an extended-range red maps to
    // 3.75 instead of being clamped into the scene-linear range.
    let input = [
        [1.0, 0.0, 0.0, 1.0],
        [0.5, 0.5, 0.5, 1.0],
        [2.0, 0.5, 0.5, 1.0],
    ];
    let view = || {
        crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(3, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &input,
        )
    };

    let compiled = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile Black and White");
    let output =
        crate::apply_compiled_effect_graph_rgba_f32(view(), &compiled, 0).expect("execute");

    assert_eq!(output[0], [1.5, 1.5, 1.5, 1.0]);
    assert_eq!(output[1], [0.5, 0.5, 0.5, 1.0]);
    assert_eq!(output[2], [3.75, 3.75, 3.75, 1.0]);
}

#[test]
fn black_and_white_authored_state_survives_project_serialization_round_trip() {
    let mut effect = instantiate_effect_node(EffectType::BlackAndWhite)
        .expect("registered Black and White definition");
    for (parameter, value) in [
        ("yellow", PropertyValue::Float(10.0)),
        ("blue", PropertyValue::Float(240.0)),
        ("tint_amount", PropertyValue::Float(0.4)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::BlackAndWhite.property_path(parameter),
                value,
            })
            .expect("author Black and White");
    }

    let wire = serde_json::to_string(&effect).expect("serialize the Black and White node");
    let restored: EffectNode =
        serde_json::from_str(&wire).expect("restore the Black and White node");
    assert_eq!(restored.effect_type, EffectType::BlackAndWhite);
    assert_eq!(restored, effect);

    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate the restored Black and White node");
    let grade = black_and_white_op(&graph).expect("restored state reaches the op");
    assert_eq!(grade.weights(), [40.0, 10.0, 40.0, 60.0, 240.0, 80.0]);
    assert_eq!(grade.tint_amount(), 0.4);
}

fn shift_channels_op(graph: &EffectRenderGraph) -> Option<crate::ShiftChannelsGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::ShiftChannels { grade }, ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::ShiftChannels { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

#[test]
fn shift_channels_defaults_compile_to_identity() {
    let effect = instantiate_effect_node(EffectType::ShiftChannels)
        .expect("registered Shift Channels definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate default Shift Channels");

    assert!(
        shift_channels_op(&graph).is_none(),
        "the listed defaults are the identity rewire"
    );
}

#[test]
fn shift_channels_authored_state_reaches_the_operation() {
    let mut effect = instantiate_effect_node(EffectType::ShiftChannels)
        .expect("registered Shift Channels definition");
    for (parameter, source) in [("red", "green"), ("blue", "alpha"), ("alpha", "luminance")] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::ShiftChannels.property_path(parameter),
                value: PropertyValue::Enum(source.to_owned()),
            })
            .unwrap_or_else(|error| panic!("author Shift Channels {parameter}: {error}"));
    }

    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate authored Shift Channels");
    let grade = shift_channels_op(&graph).expect("shift channels state reaches the op");
    assert_eq!(
        grade.outputs(),
        [
            crate::ChannelSource::Green,
            crate::ChannelSource::Green,
            crate::ChannelSource::Alpha,
            crate::ChannelSource::Luminance,
        ]
    );
    assert_eq!(
        grade.luminance_coefficients(),
        TEST_WORKING_SPACE.luminance_coefficients()
    );
}

#[test]
fn shift_channels_rejects_an_unknown_source_at_authoring() {
    let mut effect = instantiate_effect_node(EffectType::ShiftChannels)
        .expect("registered Shift Channels definition");
    let rejected = effect.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: EffectType::ShiftChannels.property_path("red"),
        value: PropertyValue::Enum("magenta_plus".to_owned()),
    });
    assert!(
        rejected.is_err(),
        "unknown enum keys must not be authorable"
    );
}

#[test]
fn shift_channels_swaps_channels_on_scene_linear_float_frames() {
    let mut effect = instantiate_effect_node(EffectType::ShiftChannels)
        .expect("registered Shift Channels definition");
    for (parameter, source) in [
        ("red", "green"),
        ("green", "red"),
        ("blue", "lightness"),
        ("alpha", "blue"),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::ShiftChannels.property_path(parameter),
                value: PropertyValue::Enum(source.to_owned()),
            })
            .expect("author Shift Channels");
    }

    // Channel copies are exact and unclamped: the extended-range pixel keeps
    // -0.25 and 1.5 in its color channels, while HSL lightness feeds blue.
    let input = [[0.25, 0.5, 0.75, 0.5], [1.5, -0.25, 0.5, 1.0]];
    let view = || {
        crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(2, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &input,
        )
    };

    let compiled = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile Shift Channels");
    let output =
        crate::apply_compiled_effect_graph_rgba_f32(view(), &compiled, 0).expect("execute");

    assert_eq!(output[0], [0.5, 0.25, 0.5, 0.75]);
    assert_eq!(output[1], [-0.25, 1.5, 0.625, 0.5]);
}

#[test]
fn shift_channels_authored_state_survives_project_serialization_round_trip() {
    let mut effect = instantiate_effect_node(EffectType::ShiftChannels)
        .expect("registered Shift Channels definition");
    for (parameter, source) in [("red", "blue"), ("alpha", "saturation")] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::ShiftChannels.property_path(parameter),
                value: PropertyValue::Enum(source.to_owned()),
            })
            .expect("author Shift Channels");
    }

    let wire = serde_json::to_string(&effect).expect("serialize the Shift Channels node");
    let restored: EffectNode =
        serde_json::from_str(&wire).expect("restore the Shift Channels node");
    assert_eq!(restored.effect_type, EffectType::ShiftChannels);
    assert_eq!(restored, effect);

    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate the restored Shift Channels node");
    let grades = shift_channels_op(&graph).expect("restored state reaches the op");
    assert_eq!(
        grades.outputs(),
        [
            crate::ChannelSource::Blue,
            crate::ChannelSource::Green,
            crate::ChannelSource::Blue,
            crate::ChannelSource::Saturation,
        ]
    );
}

fn drop_shadow_op(graph: &EffectRenderGraph) -> Option<crate::DropShadowGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::DropShadow { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::DropShadow { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

#[test]
fn drop_shadow_defaults_compile_to_the_listed_shadow() {
    let effect =
        instantiate_effect_node(EffectType::DropShadow).expect("registered Drop Shadow definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate default Drop Shadow");
    let grade = drop_shadow_op(&graph).expect("the listed defaults produce a shadow");

    assert_eq!(grade.color(), [0.0, 0.0, 0.0]);
    assert!((grade.opacity() - 0.5).abs() < 1.0e-6);
    assert_eq!(grade.direction_degrees(), 135.0);
    assert_eq!(grade.distance(), 5.0);
    assert_eq!(grade.softness(), 0.0);
    assert!(!grade.shadow_only());
}

#[test]
fn drop_shadow_authored_state_reaches_the_operation() {
    let mut effect =
        instantiate_effect_node(EffectType::DropShadow).expect("registered Drop Shadow definition");
    for (parameter, value) in [
        (
            "color",
            PropertyValue::Color(mondrian_core::Color { r: 0.25, g: 0.5, b: 0.75, a: 1.0 }),
        ),
        ("opacity", PropertyValue::Float(51.0)),
        ("direction", PropertyValue::Float(90.0)),
        ("distance", PropertyValue::Float(12.5)),
        ("softness", PropertyValue::Float(8.0)),
        ("shadow_only", PropertyValue::Bool(true)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::DropShadow.property_path(parameter),
                value,
            })
            .unwrap_or_else(|error| panic!("author Drop Shadow {parameter}: {error}"));
    }

    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate authored Drop Shadow");
    let grade = drop_shadow_op(&graph).expect("drop shadow state reaches the op");
    assert_eq!(grade.color(), [0.25, 0.5, 0.75]);
    assert!((grade.opacity() - 0.2).abs() < 1.0e-6);
    assert_eq!(grade.direction_degrees(), 90.0);
    assert_eq!(grade.distance(), 12.5);
    assert_eq!(grade.softness(), 8.0);
    assert!(grade.shadow_only());
}

#[test]
fn drop_shadow_rejects_author_values_outside_the_declared_ranges() {
    let mut effect =
        instantiate_effect_node(EffectType::DropShadow).expect("registered Drop Shadow definition");
    for (parameter, value) in [
        ("opacity", PropertyValue::Float(255.5)),
        ("distance", PropertyValue::Float(4_001.0)),
        ("softness", PropertyValue::Float(-1.0)),
    ] {
        let rejected = effect.apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::DropShadow.property_path(parameter),
            value,
        });
        assert!(
            rejected.is_err(),
            "Drop Shadow {parameter} outside its range must not be authorable"
        );
    }
}

#[test]
fn drop_shadow_composites_the_offset_shadow_under_the_source() {
    let mut effect =
        instantiate_effect_node(EffectType::DropShadow).expect("registered Drop Shadow definition");
    for (parameter, value) in [
        ("opacity", PropertyValue::Float(255.0)),
        ("direction", PropertyValue::Float(90.0)),
        ("distance", PropertyValue::Float(1.0)),
        ("softness", PropertyValue::Float(0.0)),
        (
            "color",
            PropertyValue::Color(mondrian_core::Color { r: 2.0, g: 0.5, b: 0.0, a: 1.0 }),
        ),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::DropShadow.property_path(parameter),
                value,
            })
            .expect("author Drop Shadow");
    }

    // The white pixel keeps its color on top of the shadow; the empty second pixel
    // receives the offset shadow, whose extended-range red proves the op does not clamp.
    let input = [
        [1.0, 1.0, 1.0, 1.0],
        [0.0, 0.0, 0.0, 0.0],
        [0.0, 0.0, 0.0, 0.0],
    ];
    let view = || {
        crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(3, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &input,
        )
    };

    let compiled = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile Drop Shadow");
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&compiled).unwrap();
    let [crate::EffectGpuStage::Spatial {
        pass: pass @ crate::EffectGpuSpatialPass::DropShadow { grade },
        ..
    }] = pipeline.stages()
    else {
        panic!("expected a single drop shadow stage");
    };
    assert_eq!(
        (pass.horizontal_halo(), pass.vertical_halo()),
        grade.input_halo().unwrap()
    );
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&EffectRenderOp::DropShadow {
            grade: *grade
        }),
        1
    );
    let output =
        crate::apply_compiled_effect_graph_rgba_f32(view(), &compiled, 0).expect("execute");

    assert_eq!(output[0], [1.0, 1.0, 1.0, 1.0]);
    for (channel, expected) in [2.0_f32, 0.5, 0.0, 1.0].into_iter().enumerate() {
        assert!(
            (output[1][channel] - expected).abs() < 1.0e-5,
            "channel {channel}: {} != {expected}",
            output[1][channel]
        );
    }
    assert_eq!(output[2], [0.0, 0.0, 0.0, 0.0]);
}

#[test]
fn drop_shadow_authored_state_survives_project_serialization_round_trip() {
    let mut effect =
        instantiate_effect_node(EffectType::DropShadow).expect("registered Drop Shadow definition");
    for (parameter, value) in [
        ("distance", PropertyValue::Float(21.0)),
        ("softness", PropertyValue::Float(6.0)),
        ("shadow_only", PropertyValue::Bool(true)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::DropShadow.property_path(parameter),
                value,
            })
            .expect("author Drop Shadow");
    }

    let wire = serde_json::to_string(&effect).expect("serialize the Drop Shadow node");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restore the Drop Shadow node");
    assert_eq!(restored.effect_type, EffectType::DropShadow);
    assert_eq!(restored, effect);

    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate the restored Drop Shadow node");
    let grade = drop_shadow_op(&graph).expect("restored state reaches the op");
    assert_eq!(grade.distance(), 21.0);
    assert_eq!(grade.softness(), 6.0);
    assert!(grade.shadow_only());
}

fn channel_mixer_op(graph: &EffectRenderGraph) -> Option<crate::ChannelMixerGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::ChannelMixer { grade }, .. }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::ChannelMixer { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

#[test]
fn channel_mixer_defaults_compile_to_identity() {
    let effect = instantiate_effect_node(EffectType::ChannelMixer)
        .expect("registered Channel Mixer definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate default Channel Mixer");

    assert!(
        channel_mixer_op(&graph).is_none(),
        "the listed diagonal weights are the identity"
    );
}

#[test]
fn channel_mixer_inverts_an_authored_affine_matrix_and_migrates_old_nodes() {
    let kind = EffectType::ChannelMixer;
    let mut effect = instantiate_effect_node(kind.clone()).unwrap();
    let inverse = kind.parameter_id("inverse").unwrap();
    let inverse_path = kind.property_path("inverse");
    assert!(effect.properties.remove_property(&inverse_path).is_some());
    let wire = serde_json::to_string(&effect).unwrap();
    let mut effect: EffectNode = serde_json::from_str(&wire).unwrap();
    assert_eq!(
        effect.evaluate_parameter(&inverse, tt(0)),
        Some(PropertyValue::Bool(false))
    );
    for (key, value) in [
        ("red_red", 25.0),
        ("red_green", 50.0),
        ("red_constant", 25.0),
        ("green_constant", -50.0),
    ] {
        effect
            .set_static_value_by_parameter(
                &kind.parameter_id(key).unwrap(),
                PropertyValue::Float(value),
            )
            .unwrap();
    }
    let forward = build_effect_render_graph(&[effect.clone()], tt(0), TEST_WORKING_SPACE).unwrap();
    let forward = channel_mixer_op(&forward).unwrap();
    effect
        .set_static_value_by_parameter(&inverse, PropertyValue::Bool(true))
        .unwrap();
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE).unwrap();
    let grade = channel_mixer_op(&graph).unwrap();
    assert_eq!(&grade.weights()[..4], &[400.0, -200.0, 0.0, -200.0]);
    let input = [-0.5, 2.0, 3.0];
    assert_eq!(grade.apply(forward.apply(input)), input);
}

#[test]
fn channel_mixer_authored_state_reaches_the_operation() {
    let mut effect = instantiate_effect_node(EffectType::ChannelMixer)
        .expect("registered Channel Mixer definition");
    for (parameter, value) in [
        ("red_red", PropertyValue::Float(0.0)),
        ("red_green", PropertyValue::Float(100.0)),
        ("blue_constant", PropertyValue::Float(25.0)),
        ("monochrome", PropertyValue::Bool(true)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::ChannelMixer.property_path(parameter),
                value,
            })
            .unwrap_or_else(|error| panic!("author Channel Mixer {parameter}: {error}"));
    }

    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate authored Channel Mixer");
    let grade = channel_mixer_op(&graph).expect("channel mixer state reaches the op");
    let mut expected = [0.0_f32; 12];
    expected[1] = 100.0;
    expected[5] = 100.0;
    expected[10] = 100.0;
    expected[11] = 25.0;
    assert_eq!(grade.weights(), expected);
    assert!(grade.monochrome());
}

#[test]
fn channel_mixer_rejects_author_values_outside_the_declared_range() {
    let mut effect = instantiate_effect_node(EffectType::ChannelMixer)
        .expect("registered Channel Mixer definition");
    for weight in [201.0_f32, -201.0] {
        let rejected = effect.apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::ChannelMixer.property_path("green_blue"),
            value: PropertyValue::Float(weight),
        });
        assert!(
            rejected.is_err(),
            "weights outside -200..=200 must not be authorable"
        );
    }
}

#[test]
fn channel_mixer_mixes_channels_on_scene_linear_float_frames() {
    let mut effect = instantiate_effect_node(EffectType::ChannelMixer)
        .expect("registered Channel Mixer definition");
    for (parameter, value) in [
        ("red_red", PropertyValue::Float(0.0)),
        ("red_green", PropertyValue::Float(100.0)),
        ("blue_blue", PropertyValue::Float(0.0)),
        ("blue_constant", PropertyValue::Float(50.0)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::ChannelMixer.property_path(parameter),
                value,
            })
            .expect("author Channel Mixer");
    }

    // Red comes from green, blue is a constant offset, and the extended-range
    // second pixel proves the linear mix never clamps to the unit interval.
    let input = [[0.25, 0.5, 0.75, 1.0], [2.0, -1.0, 0.25, 0.5]];
    let view = || {
        crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(2, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &input,
        )
    };

    let compiled = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile Channel Mixer");
    let output =
        crate::apply_compiled_effect_graph_rgba_f32(view(), &compiled, 0).expect("execute");

    assert_eq!(output[0], [0.5, 0.5, 0.5, 1.0]);
    assert_eq!(output[1], [-1.0, -1.0, 0.5, 0.5]);
}

#[test]
fn channel_mixer_authored_state_survives_project_serialization_round_trip() {
    let mut effect = instantiate_effect_node(EffectType::ChannelMixer)
        .expect("registered Channel Mixer definition");
    for (parameter, value) in [
        ("red_green", PropertyValue::Float(100.0)),
        ("blue_constant", PropertyValue::Float(25.0)),
        ("monochrome", PropertyValue::Bool(true)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::ChannelMixer.property_path(parameter),
                value,
            })
            .expect("author Channel Mixer");
    }

    let wire = serde_json::to_string(&effect).expect("serialize the Channel Mixer node");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restore the Channel Mixer node");
    assert_eq!(restored.effect_type, EffectType::ChannelMixer);
    assert_eq!(restored, effect);

    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate the restored Channel Mixer node");
    let grade = channel_mixer_op(&graph).expect("restored state reaches the op");
    assert_eq!(grade.weights()[1], 100.0);
    assert_eq!(grade.weights()[11], 25.0);
    assert!(grade.monochrome());
}

#[test]
fn hue_saturation_defaults_compile_to_identity() {
    let effect = instantiate_effect_node(EffectType::HueSaturation)
        .expect("registered Hue/Saturation definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate default Hue/Saturation");

    assert_eq!(hue_saturation_op(&graph), None);
}

#[test]
fn hue_saturation_authored_state_reaches_the_operation() {
    let mut effect = instantiate_effect_node(EffectType::HueSaturation)
        .expect("registered Hue/Saturation definition");
    for (parameter, value) in [
        ("band", PropertyValue::Enum("greens".to_owned())),
        ("hue", PropertyValue::Float(90.0)),
        ("saturation", PropertyValue::Float(50.0)),
        ("lightness", PropertyValue::Float(-20.0)),
        ("tint_hue", PropertyValue::Float(-30.0)),
        ("tint_saturation", PropertyValue::Float(40.0)),
        ("tint_lightness", PropertyValue::Float(10.0)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::HueSaturation.property_path(parameter),
                value,
            })
            .unwrap_or_else(|error| panic!("author Hue/Saturation {parameter}: {error}"));
    }

    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate authored Hue/Saturation");
    assert_eq!(
        hue_saturation_op(&graph),
        Some((
            crate::HueBand::Greens,
            [90.0, 50.0, -20.0, 0.0, -30.0, 40.0, 10.0]
        ))
    );
}

#[test]
fn hue_saturation_rejects_an_unknown_band_key_at_authoring() {
    let mut effect = instantiate_effect_node(EffectType::HueSaturation)
        .expect("registered Hue/Saturation definition");

    // The typed parameter schema rejects out-of-menu keys before the graph
    // builder runs; the builder keeps the same check as a defensive backstop
    // for state restored from an older or hand-edited project.
    assert!(
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::HueSaturation.property_path("band"),
                value: PropertyValue::Enum("teal".to_owned()),
            })
            .is_err(),
        "an unregistered band key must fail closed instead of grading every hue"
    );
    assert_eq!(
        hue_saturation_op(
            &build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
                .expect("default state still compiles")
        ),
        None
    );
}

#[test]
fn hue_saturation_rejects_author_values_outside_the_declared_ranges() {
    let effect = instantiate_effect_node(EffectType::HueSaturation)
        .expect("registered Hue/Saturation definition");
    for (parameter, value) in [
        ("hue", PropertyValue::Float(181.0)),
        ("saturation", PropertyValue::Float(101.0)),
        ("lightness", PropertyValue::Float(-101.0)),
        ("colorize", PropertyValue::Float(1.5)),
        ("tint_saturation", PropertyValue::Float(-1.0)),
    ] {
        let mut effect = effect.clone();
        assert!(
            effect
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: EffectType::HueSaturation.property_path(parameter),
                    value,
                })
                .is_err(),
            "the numeric contract rejects {parameter} outside its authored range"
        );
    }
}

#[test]
fn hue_saturation_master_band_executes_on_scene_linear_float_frames() {
    let mut effect = instantiate_effect_node(EffectType::HueSaturation)
        .expect("registered Hue/Saturation definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::HueSaturation.property_path("hue"),
            value: PropertyValue::Float(180.0),
        })
        .expect("author a half-turn hue rotation");

    let input = [[0.8, 0.3, 0.1, 1.0], [1.6, 0.6, 0.2, 0.5]];
    let view = || {
        crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(2, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &input,
        )
    };

    let compiled = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile Hue/Saturation");
    let output =
        crate::apply_compiled_effect_graph_rgba_f32(view(), &compiled, 0).expect("execute");
    let pixels = output.pixels();
    assert_eq!(pixels.len(), 2);

    // The master band must agree with the established HSL rotation, and the
    // extended-range pixel must keep its coverage and stay off the [0, 1] clamp.
    let grade = crate::HslGrade::new(180.0, 1.0, 0.0).expect("hsl");
    for (pixel, source) in pixels.iter().zip(input.iter()) {
        let expected = grade.apply([source[0], source[1], source[2]]);
        for channel in 0..3 {
            assert!(
                (pixel[channel] - expected[channel]).abs() <= 1.0e-6,
                "master band reproduced {pixel:?} instead of {expected:?}"
            );
        }
        assert_eq!(pixel[3], source[3]);
    }
}

#[test]
fn hue_saturation_authored_state_survives_project_serialization_round_trip() {
    let mut effect = instantiate_effect_node(EffectType::HueSaturation)
        .expect("registered Hue/Saturation definition");
    for (parameter, value) in [
        ("band", PropertyValue::Enum("blues".to_owned())),
        ("hue", PropertyValue::Float(-45.0)),
        ("saturation", PropertyValue::Float(35.0)),
        ("lightness", PropertyValue::Float(12.0)),
        ("colorize", PropertyValue::Float(0.25)),
        ("tint_hue", PropertyValue::Float(120.0)),
        ("tint_saturation", PropertyValue::Float(60.0)),
        ("tint_lightness", PropertyValue::Float(-15.0)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::HueSaturation.property_path(parameter),
                value,
            })
            .unwrap_or_else(|error| panic!("author Hue/Saturation {parameter}: {error}"));
    }

    let wire = serde_json::to_string(&effect).expect("serialize the Hue/Saturation node");
    let restored: EffectNode =
        serde_json::from_str(&wire).expect("restore the Hue/Saturation node");
    assert_eq!(restored.effect_type, EffectType::HueSaturation);
    assert_eq!(restored, effect);

    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate the restored Hue/Saturation node");
    assert_eq!(
        hue_saturation_op(&graph),
        Some((
            crate::HueBand::Blues,
            [-45.0, 35.0, 12.0, 0.25, 120.0, 60.0, -15.0]
        ))
    );
}

fn find_edges_op(graph: &EffectRenderGraph) -> Option<crate::FindEdgesGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::FindEdges { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::FindEdges { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

#[test]
fn find_edges_defaults_compile_to_the_listed_mix() {
    let effect =
        instantiate_effect_node(EffectType::FindEdges).expect("registered Find Edges definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate default Find Edges");
    let grade = find_edges_op(&graph).expect("the listed defaults produce edges");
    assert_eq!(grade.blend_with_original(), 0.0);
    assert!(!grade.invert());
}

#[test]
fn find_edges_authored_state_reaches_the_operation() {
    let mut effect =
        instantiate_effect_node(EffectType::FindEdges).expect("registered Find Edges definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::FindEdges.property_path("blend_with_original"),
            value: PropertyValue::Float(0.25),
        })
        .expect("set blend");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::FindEdges.property_path("invert"),
            value: PropertyValue::Bool(true),
        })
        .expect("set invert");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate authored Find Edges");
    let grade = find_edges_op(&graph).expect("authored state reaches the op");
    assert!((grade.blend_with_original() - 0.25).abs() < 1.0e-6);
    assert!(grade.invert());
}

#[test]
fn find_edges_full_mix_compiles_to_identity() {
    let mut effect =
        instantiate_effect_node(EffectType::FindEdges).expect("registered Find Edges definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::FindEdges.property_path("blend_with_original"),
            value: PropertyValue::Float(1.0),
        })
        .expect("set blend");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate identity Find Edges");
    assert!(find_edges_op(&graph).is_none());
}

#[test]
fn find_edges_authored_state_survives_project_serialization_round_trip() {
    let mut effect =
        instantiate_effect_node(EffectType::FindEdges).expect("registered Find Edges definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::FindEdges.property_path("blend_with_original"),
            value: PropertyValue::Float(0.4),
        })
        .expect("set blend");
    let wire = serde_json::to_string(&effect).expect("serialize effect");
    let restored: crate::EffectNode = serde_json::from_str(&wire).expect("deserialize effect");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate restored Find Edges");
    let grade = find_edges_op(&graph).expect("restored state reaches the op");
    assert!((grade.blend_with_original() - 0.4).abs() < 1.0e-6);
}

#[test]
fn effect_library_exposes_only_builtins_with_executable_graphs() {
    let expected = [
        EffectType::BasicCorrection,
        EffectType::WhiteBalance,
        EffectType::Lut3D,
        EffectType::ColorWheel,
        EffectType::AscCdl,
        EffectType::Curves,
        EffectType::HdrGrading,
        EffectType::GamutCompression,
        EffectType::HighlightRecovery,
        EffectType::Qualifier,
        EffectType::LumaKey,
        EffectType::HueSaturationLightness,
        EffectType::ChromaKey,
        EffectType::Crop,
        EffectType::GaussianBlur,
        EffectType::Sharpen,
        EffectType::Vignette,
        EffectType::ChromaticAberration,
        EffectType::Grain,
        EffectType::Invert,
        EffectType::BoxBlur,
        EffectType::UnsharpMask,
        EffectType::HueSaturation,
        EffectType::BlackAndWhite,
        EffectType::ShiftChannels,
        EffectType::DirectionalBlur,
        EffectType::ChannelMixer,
        EffectType::DropShadow,
        EffectType::FindEdges,
        EffectType::Emboss,
        EffectType::ColorEmboss,
        EffectType::Threshold,
        EffectType::Mosaic,
        EffectType::Posterize,
        EffectType::MotionTile,
        EffectType::Kaleidoscope,
        EffectType::Bevel,
        EffectType::Scatter,
        EffectType::BrushStrokes,
        EffectType::Tint,
        EffectType::Vibrance,
        EffectType::Tritone,
        EffectType::RadialBlur,
        EffectType::Convolution,
        EffectType::Offset,
        EffectType::Twirl,
        EffectType::Spherize,
        EffectType::Noise,
        EffectType::Mirror,
        EffectType::PolarCoordinates,
        EffectType::LensDistortion,
        EffectType::Flip,
        EffectType::Ripple,
        EffectType::WaveWarp,
        EffectType::LensFlare,
        EffectType::Bulge,
        EffectType::Split,
        EffectType::LinearColorKey,
        EffectType::Extract,
        EffectType::ColorOffset,
        EffectType::BrightnessContrast,
        EffectType::Levels,
        EffectType::Transform,
        EffectType::CornerPin,
        EffectType::TurbulentDisplace,
        EffectType::Deband,
        EffectType::Ramp,
        EffectType::Glow,
        EffectType::FractalNoise,
        EffectType::Keylight,
        EffectType::MatteRefine,
        EffectType::Echo,
        EffectType::Arithmetic,
        EffectType::LeaveColor,
        EffectType::BroadcastSafe,
        EffectType::Choker,
        EffectType::TestSignals,
        EffectType::ColorBalance,
        EffectType::Minimax,
        EffectType::SpillSuppressor,
        EffectType::ChannelBlur,
        EffectType::Dent,
        EffectType::Warp,
        EffectType::GridWarp,
        EffectType::WireRemoval,
        EffectType::Median,
        EffectType::SelectiveColor,
        EffectType::RoughenEdges,
        EffectType::ChangeToColor,
        EffectType::FourColorGradient,
        EffectType::EyedropperFill,
        EffectType::Checkerboard,
        EffectType::Grid,
        EffectType::CircleEllipse,
        EffectType::Stroke,
        EffectType::MaskPathStroke,
        EffectType::Vegas,
        EffectType::Scribble,
        EffectType::WriteOn,
        EffectType::RadioWaves,
        EffectType::Fill,
        EffectType::Magnify,
        EffectType::DustScratches,
        EffectType::BezierWarp,
        EffectType::VrRotateSphere,
        EffectType::VrSphereToPlane,
        EffectType::VrProject2D,
        EffectType::HdrToneMapping,
        EffectType::CellPattern,
        EffectType::Fractal,
        EffectType::RemoveColorMatting,
        EffectType::PhotoFilter,
        EffectType::JpegDamage,
        EffectType::Colorama,
        EffectType::KeyCleaner,
        EffectType::ChannelCombiner,
        EffectType::BilateralBlur,
        EffectType::SmartBlur,
        EffectType::ChromaticAberrationRemoval,
        EffectType::Basic3D,
        EffectType::CameraView,
        EffectType::BlankingFill,
        EffectType::SetMatte,
        EffectType::DisplacementMap,
        EffectType::GrowBounds,
        EffectType::Smear,
        EffectType::Reshape,
        EffectType::DetailPreservingUpscale,
        EffectType::Glass,
        EffectType::VideoCollage,
        EffectType::PosterizeTime,
        EffectType::Timewarp,
        EffectType::ParticleSystem,
        EffectType::Stabilizer,
        EffectType::Deinterlace,
        EffectType::Watercolor,
        EffectType::Scanlines,
        EffectType::Abstraction,
        EffectType::Cartoon,
        EffectType::LightLeak,
        EffectType::Highlight,
        EffectType::ColorDifferenceKey,
        EffectType::CineonConverter,
        EffectType::ChromaticAdaptation,
        EffectType::StarBurst,
        EffectType::ColorSpaceTransform,
        EffectType::AcesTransform,
        EffectType::LightSweep,
        EffectType::Strobe,
        EffectType::RadialShadow,
        EffectType::FilmLook,
        EffectType::ZoomBlur,
        EffectType::PageTurn,
        EffectType::DifferenceMatte,
        EffectType::Blend,
        EffectType::CompoundArithmetic,
        EffectType::Calculations,
        EffectType::SetChannels,
        EffectType::AnaglyphStereo,
        EffectType::Equalize,
        EffectType::AutoCorrect,
        EffectType::PaintBucket,
        EffectType::PixelPolly,
        EffectType::BallAction,
        EffectType::Plasma,
        EffectType::ObjectRemoval,
        EffectType::VectorBlur,
        EffectType::LightRays,
        EffectType::CameraLensBlur,
        EffectType::AdvancedLightning,
        EffectType::SurfaceMap,
        EffectType::LightingEffects,
        EffectType::Paint,
        EffectType::Liquify,
        EffectType::FilmDamage,
        EffectType::CleanPlate,
        EffectType::DeadPixelFixer,
        EffectType::OcioColorSpaceTransform,
        EffectType::ColorProfileConverter,
        EffectType::CompoundBlur,
        EffectType::Texturize,
        EffectType::PictureInPicture,
        EffectType::Beam,
        EffectType::InnerOuterKey,
        EffectType::Shape,
        EffectType::SolidComposite,
        EffectType::Denoise,
        EffectType::Deflicker,
        EffectType::SimpleWireRemoval,
        EffectType::ColorCompressor,
        EffectType::GamutMapping,
        EffectType::LumetriColor,
    ]
    .into_iter()
    .map(|effect_type| effect_type.key())
    .collect::<std::collections::BTreeSet<_>>();
    let actual = effect_library_types()
        .into_iter()
        .filter(|effect_type| !matches!(effect_type, EffectType::External(_)))
        .map(|effect_type| effect_type.key())
        .collect::<std::collections::BTreeSet<_>>();

    assert_eq!(actual, expected);
    for effect_type in EffectType::BUILTINS {
        assert!(
            effect_definition(effect_type)
                .expect("built-in definition")
                .supports_visual_evaluation(),
            "{effect_type:?} must have an executable graph"
        );
    }
}

#[test]
fn legacy_luma_key_keeps_bright_or_dark_pixels_with_original_alpha() {
    let mut effect = EffectNode::with_defaults(EffectType::LumaKey);
    effect.properties = legacy_luma_key_properties();
    let input = [[0.02, 0.02, 0.02, 0.5], [2.0, 2.0, 2.0, 0.5]];
    let compiled = compile_clip_effect_graph(&[effect.clone()], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile Luma Key");
    assert!(crate::compiled_effect_graph_supports_rgba_f32(&compiled));
    let output = crate::apply_compiled_effect_graph_rgba_f32(
        crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(2, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &input,
        ),
        &compiled,
        0,
    )
    .expect("execute Luma Key");
    assert!(output[0][3] <= 1.0e-6);
    assert!((output[1][3] - 0.5).abs() <= 1.0e-6);

    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::LumaKey.property_path("invert"),
            value: PropertyValue::Bool(true),
        })
        .expect("retain dark pixels");
    let inverted = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile inverted Luma Key");
    let output = crate::apply_compiled_effect_graph_rgba_f32(
        crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(2, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &input,
        ),
        &inverted,
        0,
    )
    .expect("execute inverted Luma Key");
    assert!((output[0][3] - 0.5).abs() <= 1.0e-6);
    assert!(output[1][3] <= 1.0e-6);
}

#[test]
fn legacy_chroma_key_removes_bright_and_shadowed_green_without_keying_black() {
    let mut effect = EffectNode::with_defaults(EffectType::ChromaKey);
    effect.properties = legacy_chroma_key_properties();
    let input = [
        [0.0, 0.1, 0.0, 0.5],
        [0.0, 2.0, 0.0, 0.5],
        [2.0, 0.0, 0.0, 0.5],
        [0.0, 0.0, 0.0, 0.5],
    ];
    let compiled = compile_clip_effect_graph(&[effect.clone()], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile Chroma Key");
    assert!(crate::compiled_effect_graph_supports_rgba_f32(&compiled));
    assert!(compiled
        .execution_envelope()
        .admit_single_frame_backend(
            crate::EffectProcessingBackend::Gpu,
            crate::EffectWorkingPrecision::Float32,
        )
        .is_err());
    let output = crate::apply_compiled_effect_graph_rgba_f32(
        crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(4, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &input,
        ),
        &compiled,
        0,
    )
    .expect("execute Chroma Key");
    assert!(output[0][3] <= 1.0e-6);
    assert!(output[1][3] <= 1.0e-6);
    assert!((output[2][3] - 0.5).abs() <= 1.0e-6);
    assert!((output[3][3] - 0.5).abs() <= 1.0e-6);

    let saved = serde_json::to_vec(&effect).expect("save Chroma Key author state");
    let reopened: EffectNode = serde_json::from_slice(&saved).expect("reopen Chroma Key");
    let reopened_graph = compile_clip_effect_graph(&[reopened], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile reopened Chroma Key");
    assert_eq!(
        crate::apply_compiled_effect_graph_rgba_f32(
            crate::EffectFloatFrameView::new(
                crate::EffectFrameExtent::new(4, 1),
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &input
            ),
            &reopened_graph,
            0
        )
        .expect("execute reopened Chroma Key"),
        output,
    );

    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::ChromaKey.property_path("invert"),
            value: PropertyValue::Bool(true),
        })
        .expect("keep key color");
    let inverted = compile_clip_effect_graph(&[effect.clone()], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile inverted Chroma Key");
    let output = crate::apply_compiled_effect_graph_rgba_f32(
        crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(4, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &input,
        ),
        &inverted,
        0,
    )
    .expect("execute inverted Chroma Key");
    assert!((output[0][3] - 0.5).abs() <= 1.0e-6);
    assert!(output[2][3] <= 1.0e-6);

    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::ChromaKey.property_path("key_color"),
            value: PropertyValue::Color(Color::BLACK),
        })
        .expect("author black key color");
    assert!(matches!(
        compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE),
        Err(EffectGraphBuildError::InvalidAuthorState { .. })
    ));
}

#[test]
fn authored_hsl_runs_in_float_without_clipping_hdr_or_alpha() {
    let mut effect =
        instantiate_effect_node(EffectType::HueSaturationLightness).expect("HSL definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::HueSaturationLightness.property_path("hue"),
            value: PropertyValue::Float(180.0),
        })
        .expect("author HSL hue");
    let compiled =
        compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE).expect("compile HSL");
    assert!(crate::compiled_effect_graph_supports_rgba_f32(&compiled));
    assert!(compiled
        .execution_envelope()
        .admit_single_frame_backend(
            crate::EffectProcessingBackend::Gpu,
            crate::EffectWorkingPrecision::Float32,
        )
        .is_err());
    assert_eq!(
        crate::apply_compiled_effect_graph_rgba_f32(
            crate::EffectFloatFrameView::new(
                crate::EffectFrameExtent::new(1, 1),
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &[[2.0, -1.0, -1.0, 0.4]]
            ),
            &compiled,
            0
        )
        .expect("execute HSL")
        .pixels(),
        vec![[-1.0, 2.0, 2.0, 0.4]],
    );
}

#[test]
fn color_curves_serialize_rebuild_and_lower_with_stable_structured_parameters() {
    let mut effect = instantiate_effect_node(EffectType::Curves).expect("Curves definition");
    assert_eq!(effect.properties.iter().count(), 11);
    assert!(effect
        .properties
        .iter()
        .map(|(_, property)| property)
        .filter(|property| matches!(property.static_value(), PropertyValue::Curve(_)))
        .all(|property| !property.descriptor.schema.is_animatable));

    let mode_path = EffectType::Curves.property_path("mode");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: mode_path,
            value: PropertyValue::Enum("yrgb".to_owned()),
        })
        .expect("set YRGB mode");
    let master = NormalizedCurve::new(vec![
        NormalizedCurvePoint::new(0.0, 0.02),
        NormalizedCurvePoint::new(0.4, 0.31),
        NormalizedCurvePoint::new(1.0, 0.96),
    ])
    .expect("master curve");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Curves.property_path("master"),
            value: PropertyValue::Curve(master.clone()),
        })
        .expect("set master curve");
    let hue_vs_saturation = NormalizedCurve::new(vec![
        NormalizedCurvePoint::new(0.0, 0.5),
        NormalizedCurvePoint::new(0.5, 0.58),
        NormalizedCurvePoint::new(1.0, 0.5),
    ])
    .expect("secondary curve");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Curves.property_path("hue_vs_saturation"),
            value: PropertyValue::Curve(hue_vs_saturation.clone()),
        })
        .expect("set secondary curve");

    let original_addresses = effect
        .properties
        .iter()
        .map(|(_, property)| property)
        .map(|property| {
            (
                property.track_id,
                property.descriptor.parameter_id().clone(),
                property.static_value().clone(),
            )
        })
        .collect::<Vec<_>>();
    let graph = build_effect_render_graph(&[effect.clone()], tt(0), TEST_WORKING_SPACE)
        .expect("Curves graph");
    let curves = graph
        .nodes
        .iter()
        .find_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::ColorCurves { curves }, ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::ColorCurves { curves },
                ..
            } => Some(curves),
            _ => None,
        })
        .expect("compiled ColorCurves op");
    assert_eq!(curves.mode(), crate::ColorCurvesMode::YRgb);
    assert!(!curves.secondary_identity());

    let encoded = serde_json::to_vec(&effect).expect("serialize Curves effect");
    let decoded: EffectNode = serde_json::from_slice(&encoded).expect("deserialize Curves");
    let decoded_addresses = decoded
        .properties
        .iter()
        .map(|(_, property)| property)
        .map(|property| {
            (
                property.track_id,
                property.descriptor.parameter_id().clone(),
                property.static_value().clone(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(decoded_addresses, original_addresses);

    let rebuilt = build_effect_render_graph(&[decoded], tt(0), TEST_WORKING_SPACE)
        .expect("rebuilt Curves graph");
    let compiled = crate::compile_reference_render_graph(rebuilt).expect("compiled graph");
    let gpu_plan = crate::lower_effect_graph_to_gpu_plan(&compiled).expect("Curves GPU plan");
    assert!(matches!(
        gpu_plan.operations(),
        [crate::EffectGpuPointOp::ColorCurves { curves }]
            if curves.mode() == crate::ColorCurvesMode::YRgb
                && !curves.secondary_identity()
    ));
    let rebuilt_curves = match &gpu_plan.operations()[0] {
        crate::EffectGpuPointOp::ColorCurves { curves } => curves,
        _ => unreachable!("asserted ColorCurves operation"),
    };
    assert_eq!(
        rebuilt_curves.semantic_fingerprint(),
        curves.semantic_fingerprint()
    );
    assert!(decoded_addresses
        .iter()
        .any(|(_, _, value)| value == &PropertyValue::Curve(master.clone())));
    assert!(decoded_addresses
        .iter()
        .any(|(_, _, value)| value == &PropertyValue::Curve(hue_vs_saturation.clone())));
}

#[test]
fn qualifier_is_authorable_domain_typed_topology_sensitive_and_cpu_executable() {
    let mut effect =
        instantiate_effect_node(EffectType::Qualifier).expect("registered Qualifier definition");
    let samples_id = EffectType::Qualifier.parameter_id("samples").expect("samples ID");
    let preview_id = EffectType::Qualifier.parameter_id("matte_preview").expect("preview ID");
    let samples_path = EffectType::Qualifier.property_path("samples");
    let preview_path = EffectType::Qualifier.property_path("matte_preview");
    let samples = QualifierSampleSet::new(vec![
        QualifierSample::new([0.0, 1.0, 0.0], QualifierSampleOperation::Include),
        QualifierSample::new([1.0, 0.0, 0.0], QualifierSampleOperation::Exclude),
    ])
    .expect("valid Include/Exclude samples");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: samples_path.clone(),
            value: PropertyValue::QualifierSamples(samples.clone()),
        })
        .expect("author Qualifier samples");
    let sample_property = effect.properties.property(&samples_path).expect("samples property");
    let sample_track_id = sample_property.track_id;
    assert_eq!(sample_property.descriptor.parameter_id(), &samples_id);
    assert!(!sample_property.descriptor.schema.is_animatable);
    assert_eq!(
        sample_property.descriptor.schema.cache_impact,
        ParameterCacheImpact::Value
    );
    let preview_property = effect.properties.property(&preview_path).expect("preview property");
    assert_eq!(preview_property.descriptor.parameter_id(), &preview_id);
    assert_eq!(
        preview_property.descriptor.schema.cache_impact,
        ParameterCacheImpact::Topology
    );

    let normal =
        build_effect_render_graph(&[effect.clone()], TimelineTime::ZERO, TEST_WORKING_SPACE)
            .expect("normal Qualifier graph");
    let qualifier = normal
        .nodes
        .iter()
        .find_map(|node| match &node.kind {
            EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::QualifierKeyer { keyer },
                domain_contract,
                ..
            } => Some((*keyer.semantic_fingerprint(), *domain_contract, node.id)),
            _ => None,
        })
        .expect("fresh QualifierKeyer domain node");
    assert!(
        normal.nodes.iter().all(|node| !matches!(
            &node.kind,
            EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Qualifier { .. }, .. }
        )),
        "fresh 41-key bags must never fall back to the legacy Qualifier op"
    );
    assert_ne!(qualifier.0, [0; 32]);
    assert_eq!(
        qualifier.1,
        EffectColorDomainContract {
            input: EffectColorDomain::SceneLinearRgb,
            output: EffectColorDomain::AlphaMask,
        }
    );
    assert!(matches!(
        normal.output.and_then(|output| normal.nodes.get(output.0 as usize)),
        Some(crate::graph::EffectGraphNode {
            kind: EffectGraphNodeKind::Mask { mask, .. },
            ..
        }) if *mask == qualifier.2
    ));
    let normal_compiled =
        crate::compile_reference_render_graph(normal).expect("compiled normal Qualifier graph");
    assert_eq!(
        normal_compiled.domain_plan().node_output_domains[&qualifier.2],
        EffectColorDomain::AlphaMask
    );
    assert!(normal_compiled.domain_plan().blockers.is_empty());

    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: preview_path,
            value: PropertyValue::Bool(true),
        })
        .expect("enable Matte preview");
    let preview =
        build_effect_render_graph(&[effect.clone()], TimelineTime::ZERO, TEST_WORKING_SPACE)
            .expect("Matte preview graph");
    assert!(matches!(
        preview.output.and_then(|output| preview.nodes.get(output.0 as usize)),
        Some(crate::graph::EffectGraphNode {
            kind: EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::MattePreview { invert: false },
                domain_contract: EffectColorDomainContract {
                    input: EffectColorDomain::AlphaMask,
                    output: EffectColorDomain::SceneLinearRgb,
                },
                ..
            },
            ..
        })
    ));
    let preview_compiled =
        crate::compile_reference_render_graph(preview).expect("compiled Matte preview graph");
    assert_ne!(
        normal_compiled.semantic_fingerprint(),
        preview_compiled.semantic_fingerprint(),
        "Matte preview is a topology-changing observation route"
    );
    assert!(preview_compiled.domain_plan().blockers.is_empty());

    let input = [
        [0.0, 1.0, 0.0, 1.0],
        [1.0, 0.0, 0.0, 1.0],
        [-0.25, 4.0, 0.15, 0.5],
    ];
    let normal_output = crate::apply_compiled_effect_graph_rgba_f32(
        crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(3, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &input,
        ),
        &normal_compiled,
        0,
    )
    .expect("CPU Mask output");
    // Fresh default invert=true removes the selected green range and keeps
    // the other colours: the old default kept green, the fresh one keys it.
    assert_eq!(normal_output[0][3], 0.0, "fresh default keys green out");
    assert_eq!(normal_output[1][3], 1.0, "fresh default retains red");
    assert!(normal_output.iter().flatten().all(|channel| channel.is_finite()));
    let preview_output = crate::apply_compiled_effect_graph_rgba_f32(
        crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(3, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &input,
        ),
        &preview_compiled,
        0,
    )
    .expect("CPU Matte preview");
    assert!(preview_output
        .iter()
        .all(|pixel| { pixel[0] == pixel[1] && pixel[1] == pixel[2] && pixel[3] == 1.0 }));

    let encoded = serde_json::to_vec(&effect).expect("serialize Qualifier effect");
    let decoded: EffectNode = serde_json::from_slice(&encoded).expect("deserialize Qualifier");
    let decoded_property = decoded.properties.property(&samples_path).expect("decoded samples");
    assert_eq!(decoded.id, effect.id);
    assert_eq!(decoded_property.track_id, sample_track_id);
    assert_eq!(decoded_property.descriptor.parameter_id(), &samples_id);
    assert_eq!(
        decoded_property.static_value(),
        &PropertyValue::QualifierSamples(samples)
    );
    decoded.validate_author_state().expect("valid decoded Qualifier state");
    let rebuilt_graph =
        build_effect_render_graph(&[decoded], TimelineTime::ZERO, TEST_WORKING_SPACE)
            .expect("rebuilt Qualifier graph");
    let rebuilt = crate::compile_reference_render_graph(rebuilt_graph)
        .expect("compiled rebuilt Qualifier graph");
    assert_eq!(
        rebuilt.semantic_fingerprint(),
        preview_compiled.semantic_fingerprint()
    );
}

#[test]
fn primary_grade_effects_animate_serialize_and_rebuild_identically() {
    let mut white_balance = EffectNode::with_defaults(EffectType::WhiteBalance);
    white_balance.properties = legacy_white_balance_properties();
    let temperature_path = EffectType::WhiteBalance.property_path("temperature");
    white_balance
        .apply_property_mutation(PropertyMutation::SetKeyframe {
            path: temperature_path.clone(),
            keyframe: Keyframe::linear(tt(0), PropertyValue::Float(0.0)),
        })
        .expect("White Balance start");
    white_balance
        .apply_property_mutation(PropertyMutation::SetKeyframe {
            path: temperature_path,
            keyframe: Keyframe::linear(tt(10), PropertyValue::Float(1.0)),
        })
        .expect("White Balance end");

    let mut primaries =
        instantiate_effect_node(EffectType::ColorWheel).expect("Primaries definition");
    // COL-09: fresh ColorWheel is the 35-key three-way bag. This test pins
    // the frozen legacy Primaries animation path, so bind the old four-key
    // schema explicitly; its offset keyframes, op hash and pixels are all
    // the unchanged legacy ones.
    primaries.properties = legacy_color_wheel_properties();
    let offset_path = EffectType::ColorWheel.property_path("offset");
    primaries
        .apply_property_mutation(PropertyMutation::SetKeyframe {
            path: offset_path.clone(),
            keyframe: Keyframe::linear(tt(0), PropertyValue::Vec3(glam::Vec3::ZERO)),
        })
        .expect("Primaries start");
    primaries
        .apply_property_mutation(PropertyMutation::SetKeyframe {
            path: offset_path,
            keyframe: Keyframe::linear(
                tt(10),
                PropertyValue::Vec3(glam::Vec3::new(0.2, -0.1, 0.4)),
            ),
        })
        .expect("Primaries end");

    let mut cdl = instantiate_effect_node(EffectType::AscCdl).expect("ASC CDL definition");
    let saturation_path = EffectType::AscCdl.property_path("saturation");
    cdl.apply_property_mutation(PropertyMutation::SetKeyframe {
        path: saturation_path.clone(),
        keyframe: Keyframe::linear(tt(0), PropertyValue::Float(1.0)),
    })
    .expect("CDL start");
    cdl.apply_property_mutation(PropertyMutation::SetKeyframe {
        path: saturation_path,
        keyframe: Keyframe::linear(tt(10), PropertyValue::Float(0.5)),
    })
    .expect("CDL end");

    let effects = vec![white_balance, primaries, cdl];
    let graph = build_effect_render_graph(&effects, tt(5), TEST_WORKING_SPACE)
        .expect("animated primary grade graph");
    let operations = graph
        .nodes
        .iter()
        .filter_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect { op, .. }
            | EffectGraphNodeKind::DomainEffect { op, .. } => Some(op),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(matches!(operations[0], EffectRenderOp::WhiteBalance { .. }));
    let EffectRenderOp::Primaries { grade } = operations[1] else {
        panic!("expected animated Primaries operation");
    };
    assert_eq!(grade.offset(), [0.1, -0.05, 0.2]);
    let EffectRenderOp::AscCdl { grade } = operations[2] else {
        panic!("expected animated ASC CDL operation");
    };
    assert!((grade.saturation() - 0.75).abs() <= 1.0e-6);

    let encoded = serde_json::to_vec(&effects).expect("serialize primary effects");
    let decoded: Vec<EffectNode> =
        serde_json::from_slice(&encoded).expect("deserialize primary effects");
    let rebuilt = build_effect_render_graph(&decoded, tt(5), TEST_WORKING_SPACE)
        .expect("rebuild serialized primary grade graph");
    assert_eq!(
        EffectRenderPlan { ops: operations.into_iter().cloned().collect() }.signature_hash(),
        EffectRenderPlan {
            ops: rebuilt
                .nodes
                .iter()
                .filter_map(|node| match &node.kind {
                    EffectGraphNodeKind::UnaryEffect { op, .. }
                    | EffectGraphNodeKind::DomainEffect { op, .. } => Some(op.clone()),
                    _ => None,
                })
                .collect(),
        }
        .signature_hash()
    );
}

#[test]
fn gamut_and_highlight_effects_animate_serialize_and_execute_float32() {
    let mut gamut =
        instantiate_effect_node(EffectType::GamutCompression).expect("gamut definition");
    // CMT-08 makes the fresh Gamut Compression definition the additive v2
    // limiter, where `amount` is inert. This test retains the frozen legacy
    // amount-only dialect by binding its original one-property bag.
    gamut.properties = crate::effect::legacy_gamut_compression_properties();
    let amount_path = EffectType::GamutCompression.property_path("amount");
    gamut
        .apply_property_mutation(PropertyMutation::SetKeyframe {
            path: amount_path.clone(),
            keyframe: Keyframe::linear(tt(0), PropertyValue::Float(0.0)),
        })
        .expect("gamut start");
    gamut
        .apply_property_mutation(PropertyMutation::SetKeyframe {
            path: amount_path,
            keyframe: Keyframe::linear(tt(10), PropertyValue::Float(1.0)),
        })
        .expect("gamut end");

    let mut highlight =
        instantiate_effect_node(EffectType::HighlightRecovery).expect("highlight definition");
    // COL-14 makes the fresh Highlight Recovery node the additive v2
    // Shadow/Highlight dialect, where `strength` is inert. This test pins
    // the frozen legacy HDR chroma path by binding its original
    // three-property bag.
    highlight.properties = crate::effect::legacy_highlight_recovery_properties();
    let strength_path = EffectType::HighlightRecovery.property_path("strength");
    highlight
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: strength_path,
            value: PropertyValue::Float(0.75),
        })
        .expect("highlight strength");

    let effects = vec![gamut, highlight];
    let graph = build_effect_render_graph(&effects, tt(5), WorkingColorSpace::LinearRec2020)
        .expect("gamut/highlight graph");
    let compiled = crate::compile_reference_render_graph(graph).expect("compiled graph");
    let input = [[3.0, -0.4, 0.2, 0.35], [0.5, 0.25, 0.1, 0.8]];
    let output = crate::apply_compiled_effect_graph_rgba_f32(
        crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(2, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &input,
        ),
        &compiled,
        0,
    )
    .expect("float32 execution");
    assert_eq!(output[0][3], input[0][3]);
    assert_eq!(output[1][3], input[1][3]);
    assert_ne!(output[0][..3], input[0][..3]);
    assert_eq!(output[1], input[1], "below-threshold pixel stays exact");
    assert!(output.iter().flatten().all(|value| value.is_finite()));

    let encoded = serde_json::to_vec(&effects).expect("serialize effects");
    let decoded: Vec<EffectNode> = serde_json::from_slice(&encoded).expect("deserialize effects");
    let rebuilt = crate::compile_reference_render_graph(
        build_effect_render_graph(&decoded, tt(5), WorkingColorSpace::LinearRec2020)
            .expect("rebuilt graph"),
    )
    .expect("compiled rebuilt graph");
    assert_eq!(
        compiled.semantic_fingerprint(),
        rebuilt.semantic_fingerprint()
    );
}

#[test]
fn crop_author_parameters_are_animatable_and_compile_to_normalized_insets() {
    let mut effect = instantiate_effect_node(EffectType::Crop).expect("registered Crop definition");
    let left_path = EffectType::Crop.property_path("left");
    effect
        .apply_property_mutation(PropertyMutation::SetKeyframe {
            path: left_path.clone(),
            keyframe: Keyframe::linear(tt(0), PropertyValue::Float(0.0)),
        })
        .expect("set Crop start keyframe");
    effect
        .apply_property_mutation(PropertyMutation::SetKeyframe {
            path: left_path,
            keyframe: Keyframe::linear(tt(10), PropertyValue::Float(50.0)),
        })
        .expect("set Crop end keyframe");

    let graph = build_effect_render_graph(&[effect], tt(5), TEST_WORKING_SPACE)
        .expect("evaluate animated Crop");
    let crop = graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::Crop { left, top, right, bottom },
            ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::Crop { left, top, right, bottom },
            ..
        } => Some((*left, *top, *right, *bottom)),
        _ => None,
    });

    assert_eq!(crop, Some((0.25, 0.0, 0.0, 0.0)));
}

#[test]
fn invert_defaults_compile_to_rgb_channel_inversion() {
    let effect = instantiate_effect_node(EffectType::Invert).expect("registered Invert definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate default Invert");

    let op = graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::Invert { channels, blend_with_original },
            ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::Invert { channels, blend_with_original },
            ..
        } => Some((*channels, *blend_with_original)),
        _ => None,
    });

    assert_eq!(op, Some((crate::InvertChannels::Rgb, 0.0)));
}

#[test]
fn invert_channel_scope_is_authorable_and_reaches_the_op() {
    let mut effect =
        instantiate_effect_node(EffectType::Invert).expect("registered Invert definition");
    let channels_path = EffectType::Invert.property_path("channels");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: channels_path,
            value: PropertyValue::Enum("hue".to_string()),
        })
        .expect("author the hue channel scope");

    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate Invert with the hue scope");
    let op = graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::Invert { channels, .. }, ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::Invert { channels, .. }, ..
        } => Some(*channels),
        _ => None,
    });

    assert_eq!(op, Some(crate::InvertChannels::Hue));
}

#[test]
fn invert_mix_is_authored_in_percent_and_animates_into_the_op() {
    let mut effect =
        instantiate_effect_node(EffectType::Invert).expect("registered Invert definition");
    let blend_path = EffectType::Invert.property_path("blend_with_original");
    effect
        .apply_property_mutation(PropertyMutation::SetKeyframe {
            path: blend_path.clone(),
            keyframe: Keyframe::linear(tt(0), PropertyValue::Float(0.0)),
        })
        .expect("set Invert blend start keyframe");
    effect
        .apply_property_mutation(PropertyMutation::SetKeyframe {
            path: blend_path,
            keyframe: Keyframe::linear(tt(10), PropertyValue::Float(100.0)),
        })
        .expect("set Invert blend end keyframe");

    let graph = build_effect_render_graph(&[effect], tt(5), TEST_WORKING_SPACE)
        .expect("evaluate animated Invert blend");
    let blend = graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::Invert { blend_with_original, .. },
            ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::Invert { blend_with_original, .. },
            ..
        } => Some(*blend_with_original),
        _ => None,
    });

    assert_eq!(blend, Some(0.5));
}

#[test]
fn invert_full_original_blend_compiles_to_identity() {
    let mut effect =
        instantiate_effect_node(EffectType::Invert).expect("registered Invert definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Invert.property_path("blend_with_original"),
            value: PropertyValue::Float(100.0),
        })
        .expect("author a full original-image blend");

    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate fully blended Invert");

    assert!(
        !graph.nodes.iter().any(|node| matches!(
            &node.kind,
            EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Invert { .. }, .. }
        )),
        "a fully retained original image must not emit an Invert operation"
    );
}

#[test]
fn invert_channel_menu_exposes_sixteen_distinct_scopes() {
    let definition = effect_definition(&EffectType::Invert).expect("Invert definition");
    let channels_id = builtin_parameter_id(&EffectType::Invert, "channels");
    let channels = definition
        .default_properties()
        .iter()
        .find(|(_, property)| property.descriptor.parameter_id() == &channels_id)
        .expect("Invert channel property");

    let options = &channels.1.descriptor.schema.enum_options;
    let keys: Vec<&str> = options.iter().map(|option| option.key.as_str()).collect();

    assert_eq!(keys.len(), crate::InvertChannels::ALL.len());
    assert_eq!(keys.len(), 16);
    for scope in crate::InvertChannels::ALL {
        assert!(
            keys.contains(&scope.key()),
            "missing invert channel scope `{}`",
            scope.key()
        );
    }
    let mut unique = keys.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(
        unique.len(),
        keys.len(),
        "invert channel scopes must be unique"
    );
}

#[test]
fn invert_executes_channel_inversion_on_scene_linear_float_frames() {
    let mut effect =
        instantiate_effect_node(EffectType::Invert).expect("registered Invert definition");
    let input = [[0.25, 2.0, -0.5, 0.75], [0.0, 0.0, 0.0, 0.0]];
    let view = || {
        crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(2, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &input,
        )
    };

    let compiled = compile_clip_effect_graph(&[effect.clone()], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile default Invert");
    assert!(crate::compiled_effect_graph_supports_rgba_f32(&compiled));
    let output = crate::apply_compiled_effect_graph_rgba_f32(view(), &compiled, 0)
        .expect("execute default Invert");
    assert!((output[0][0] - 0.75).abs() <= 1.0e-6);
    assert!((output[0][1] + 1.0).abs() <= 1.0e-6);
    assert!((output[0][2] - 1.5).abs() <= 1.0e-6);
    assert!((output[0][3] - 0.75).abs() <= 1.0e-6);
    assert_eq!(
        output[1],
        [0.0, 0.0, 0.0, 0.0],
        "pixels without positive coverage stay untouched"
    );

    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Invert.property_path("channels"),
            value: PropertyValue::Enum("alpha".to_string()),
        })
        .expect("author the alpha channel scope");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Invert.property_path("blend_with_original"),
            value: PropertyValue::Float(50.0),
        })
        .expect("author a half blend");
    let compiled = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile alpha Invert");
    let output = crate::apply_compiled_effect_graph_rgba_f32(view(), &compiled, 0)
        .expect("execute alpha Invert");
    assert!((output[0][0] - 0.25).abs() <= 1.0e-6);
    assert!((output[0][3] - 0.5).abs() <= 1.0e-6);
}

#[test]
fn invert_authored_state_survives_project_serialization_round_trip() {
    let mut effect =
        instantiate_effect_node(EffectType::Invert).expect("registered Invert definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Invert.property_path("channels"),
            value: PropertyValue::Enum("green_blue".to_string()),
        })
        .expect("author the green/blue channel scope");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Invert.property_path("blend_with_original"),
            value: PropertyValue::Float(40.0),
        })
        .expect("author a 40 percent blend");

    let wire = serde_json::to_string(&effect).expect("serialize the Invert node");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restore the Invert node");
    assert_eq!(restored.effect_type, EffectType::Invert);
    assert_eq!(restored, effect);

    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate the restored Invert node");
    let op = graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::Invert { channels, blend_with_original },
            ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::Invert { channels, blend_with_original },
            ..
        } => Some((*channels, (*blend_with_original * 100.0).round() as i32)),
        _ => None,
    });
    assert_eq!(op, Some((crate::InvertChannels::GreenBlue, 40)));
}

#[test]
fn box_blur_defaults_compile_to_identity() {
    let effect =
        instantiate_effect_node(EffectType::BoxBlur).expect("registered Box Blur definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate default Box Blur");

    assert!(
        !graph.nodes.iter().any(|node| matches!(
            &node.kind,
            EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::BoxBlur { .. }, .. }
        )),
        "a zero authored radius is the identity and must not emit an operation"
    );
}

#[test]
fn box_blur_authored_extremes_keep_gpu_eligibility_and_budget_both_axes() {
    for (radius, iterations, halo) in [(0.0001f32, 1, 1), (3.25, 3, 12), (30000., 50, u32::MAX)] {
        let mut effect = instantiate_effect_node(EffectType::BoxBlur).unwrap();
        for (parameter, value) in [
            ("radius", PropertyValue::Float(radius)),
            ("iterations", PropertyValue::Int(iterations)),
        ] {
            effect
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: EffectType::BoxBlur.property_path(parameter),
                    value,
                })
                .unwrap();
        }
        let compiled =
            compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE).unwrap();
        let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&compiled).unwrap();
        let [crate::EffectGpuStage::Spatial { pass, node_id }] = pipeline.stages() else {
            panic!("expected a box pass")
        };
        assert!(
            matches!(pass,crate::EffectGpuSpatialPass::BoxBlur{radius:r,iterations:n,..} if *r==radius && i64::from(*n)==iterations)
        );
        assert_eq!(
            compiled.node_execution_modes(*node_id),
            Some(crate::EffectExecutionModes::CPU_F32.union(crate::EffectExecutionModes::GPU_F32))
        );
        assert_eq!((pass.horizontal_halo(), pass.vertical_halo()), (halo, halo));
        assert_eq!(
            compiled.execution_envelope().aggregate().roi_propagation,
            if halo == u32::MAX {
                crate::EffectRoiPropagation::FullFrame
            } else {
                crate::EffectRoiPropagation::Expand {
                    horizontal_pixels: halo,
                    vertical_pixels: halo,
                }
            }
        );
        let op = EffectRenderOp::BoxBlur {
            radius,
            iterations: iterations as u32,
            direction: crate::BoxBlurDirection::HorizontalAndVertical,
            repeat_edge_pixels: true,
        };
        assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 1);
        let scratch = crate::adjustment::render_op_tile_scratch_bytes(&op, 4096, 2160);
        assert!((1..=4096 * 16 * 32).contains(&scratch));
    }
}

#[test]
fn box_blur_authored_state_reaches_the_operation() {
    let mut effect =
        instantiate_effect_node(EffectType::BoxBlur).expect("registered Box Blur definition");
    for (parameter, value) in [
        ("radius", PropertyValue::Float(4.0)),
        ("iterations", PropertyValue::Int(2)),
        ("direction", PropertyValue::Enum("horizontal".to_string())),
        ("repeat_edge_pixels", PropertyValue::Bool(false)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::BoxBlur.property_path(parameter),
                value,
            })
            .unwrap_or_else(|error| panic!("author Box Blur {parameter}: {error}"));
    }

    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate authored Box Blur");
    let op = graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::BoxBlur { radius, iterations, direction, repeat_edge_pixels },
            ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::BoxBlur { radius, iterations, direction, repeat_edge_pixels },
            ..
        } => Some((*radius, *iterations, *direction, *repeat_edge_pixels)),
        _ => None,
    });

    assert_eq!(
        op,
        Some((4.0, 2, crate::BoxBlurDirection::Horizontal, false))
    );
}

#[test]
fn box_blur_rejects_author_values_outside_the_declared_ranges() {
    let mut effect =
        instantiate_effect_node(EffectType::BoxBlur).expect("registered Box Blur definition");
    assert!(
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::BoxBlur.property_path("radius"),
                value: PropertyValue::Float(crate::BOX_BLUR_AUTHOR_MAX_RADIUS_PIXELS + 1.0),
            })
            .is_err(),
        "the numeric contract rejects a radius above the authored maximum"
    );
    assert!(
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::BoxBlur.property_path("iterations"),
                value: PropertyValue::Int(0),
            })
            .is_err(),
        "the numeric contract rejects fewer than one iteration"
    );
}

#[test]
fn box_blur_executes_a_normalized_average_on_scene_linear_float_frames() {
    let mut effect =
        instantiate_effect_node(EffectType::BoxBlur).expect("registered Box Blur definition");
    for (parameter, value) in [
        ("radius", PropertyValue::Float(1.0)),
        ("iterations", PropertyValue::Int(1)),
        ("direction", PropertyValue::Enum("horizontal".to_string())),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::BoxBlur.property_path(parameter),
                value,
            })
            .expect("author Box Blur");
    }

    let input = [
        [0.0, 0.0, 0.0, 1.0],
        [0.0, 2.0, 0.0, 1.0],
        [0.0, 0.0, 0.0, 1.0],
        [0.0, 4.0, 0.0, 1.0],
    ];
    let view = || {
        crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(4, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &input,
        )
    };

    let compiled = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile Box Blur");
    assert!(crate::compiled_effect_graph_supports_rgba_f32(&compiled));
    let output = crate::apply_compiled_effect_graph_rgba_f32(view(), &compiled, 0)
        .expect("execute Box Blur");

    // A radius-one horizontal pass averages three samples with replicated
    // edges, and values above one pass through unclamped.
    for (index, expected) in [2.0 / 3.0, 2.0 / 3.0, 2.0, 8.0 / 3.0].into_iter().enumerate() {
        assert!(
            (output[index][1] - expected).abs() <= 1.0e-6,
            "{index}: {:?}",
            output[index]
        );
        assert!(
            (output[index][3] - 1.0).abs() <= 1.0e-6,
            "{index}: {:?}",
            output[index]
        );
    }
}

#[test]
fn box_blur_authored_state_survives_project_serialization_round_trip() {
    let mut effect =
        instantiate_effect_node(EffectType::BoxBlur).expect("registered Box Blur definition");
    for (parameter, value) in [
        ("radius", PropertyValue::Float(6.5)),
        ("iterations", PropertyValue::Int(5)),
        ("direction", PropertyValue::Enum("vertical".to_string())),
        ("repeat_edge_pixels", PropertyValue::Bool(false)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::BoxBlur.property_path(parameter),
                value,
            })
            .expect("author Box Blur");
    }

    let wire = serde_json::to_string(&effect).expect("serialize the Box Blur node");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restore the Box Blur node");
    assert_eq!(restored.effect_type, EffectType::BoxBlur);
    assert_eq!(restored, effect);

    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate the restored Box Blur node");
    let op = graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::BoxBlur { radius, iterations, direction, repeat_edge_pixels },
            ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::BoxBlur { radius, iterations, direction, repeat_edge_pixels },
            ..
        } => Some((*radius, *iterations, *direction, *repeat_edge_pixels)),
        _ => None,
    });
    assert_eq!(op, Some((6.5, 5, crate::BoxBlurDirection::Vertical, false)));
}

fn unsharp_mask_op(graph: &EffectRenderGraph) -> Option<(f32, f32, f32)> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::UnsharpMask { gain, radius, threshold },
            ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::UnsharpMask { gain, radius, threshold },
            ..
        } => Some((*gain, *radius, *threshold)),
        _ => None,
    })
}

#[test]
fn directional_blur_defaults_compile_to_identity() {
    let effect = instantiate_effect_node(EffectType::DirectionalBlur)
        .expect("registered Directional Blur definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate default Directional Blur");

    assert!(
        !graph.nodes.iter().any(|node| matches!(
            &node.kind,
            EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::DirectionalBlur { .. }, .. }
        )),
        "a zero authored length is the identity and must not emit an operation"
    );
}

#[test]
fn directional_blur_graph_preserves_the_integrated_span_and_half_turn_identity() {
    let mut node = instantiate_effect_node(EffectType::DirectionalBlur).unwrap();
    let mut compile = |length, angle| {
        for (name, value) in [("length", length), ("direction", angle)] {
            node.apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::DirectionalBlur.property_path(name),
                value: PropertyValue::Float(value),
            })
            .unwrap();
        }
        compile_clip_effect_graph(std::slice::from_ref(&node), &[], tt(0), TEST_WORKING_SPACE)
            .unwrap()
    };
    for (length, angle, halo) in [
        (0.5, 0., 3),
        (128., -34.5, 66),
        (1000., 90., 502),
        (1000., 37.5, 502),
    ] {
        let graph = compile(length, angle);
        let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let [crate::EffectGpuStage::Spatial { pass, node_id }] = pipeline.stages() else {
            panic!("expected one directional pass")
        };
        assert_eq!(
            graph.node_execution_modes(*node_id),
            Some(crate::EffectExecutionModes::CPU_F32.union(crate::EffectExecutionModes::GPU_F32))
        );
        assert_eq!(pass.name(), "directional_blur");
        assert_eq!((pass.horizontal_halo(), pass.vertical_halo()), (halo, halo));
        assert_eq!(
            graph.execution_envelope().aggregate().roi_propagation,
            crate::EffectRoiPropagation::Expand { horizontal_pixels: halo, vertical_pixels: halo }
        );
        let op = EffectRenderOp::DirectionalBlur { length, direction_degrees: angle };
        assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 1);
        let heap = crate::adjustment::render_op_tile_scratch_bytes(&op, 4096, 2160);
        if length == 0.5 {
            // One horizontal suffix fits in the inline accumulator.
            assert_eq!(heap, 0);
        } else {
            assert!(heap > 0);
        }
        assert_eq!(
            graph.semantic_fingerprint(),
            compile(length, angle + 180.).semantic_fingerprint()
        );
        assert_ne!(
            graph.semantic_fingerprint(),
            compile(length, angle + 1.).semantic_fingerprint()
        );
    }
}

#[test]
fn directional_blur_authored_state_reaches_the_operation() {
    let mut effect = instantiate_effect_node(EffectType::DirectionalBlur)
        .expect("registered Directional Blur definition");
    for (parameter, value) in [
        ("length", PropertyValue::Float(6.5)),
        ("direction", PropertyValue::Float(30.0)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::DirectionalBlur.property_path(parameter),
                value,
            })
            .unwrap_or_else(|error| panic!("author Directional Blur {parameter}: {error}"));
    }

    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate authored Directional Blur");
    let op = graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::DirectionalBlur { length, direction_degrees },
            ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::DirectionalBlur { length, direction_degrees },
            ..
        } => Some((*length, *direction_degrees)),
        _ => None,
    });

    assert_eq!(op, Some((6.5, 30.0)));
}

#[test]
fn directional_blur_rejects_author_values_outside_the_declared_range() {
    let mut effect = instantiate_effect_node(EffectType::DirectionalBlur)
        .expect("registered Directional Blur definition");
    for length in [crate::DIRECTIONAL_BLUR_AUTHOR_MAX_LENGTH_PIXELS + 1.0, -1.0] {
        assert!(
            effect
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: EffectType::DirectionalBlur.property_path("length"),
                    value: PropertyValue::Float(length),
                })
                .is_err(),
            "the numeric contract rejects length {length}"
        );
    }
}

#[test]
fn directional_blur_smears_along_the_authored_direction_only() {
    let mut effect = instantiate_effect_node(EffectType::DirectionalBlur)
        .expect("registered Directional Blur definition");
    for (parameter, value) in [
        ("length", PropertyValue::Float(2.0)),
        ("direction", PropertyValue::Float(90.0)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::DirectionalBlur.property_path(parameter),
                value,
            })
            .expect("author Directional Blur");
    }

    let mut input = [[0.0_f32, 0.0, 0.0, 1.0]; 25];
    input[2 * 5 + 2] = [1.0, 1.0, 1.0, 1.0];
    let view = || {
        crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(5, 5),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &input,
        )
    };

    let compiled = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile Directional Blur");
    let output = crate::apply_compiled_effect_graph_rgba_f32(view(), &compiled, 0)
        .expect("execute Directional Blur");
    let pixels = output.pixels();

    // A vertical smear of length two reads half a pixel above and below each sample, so the
    // impulse spreads over its own column and never into the columns beside it.
    assert!(pixels[2 * 5 + 2][0] > 0.0, "the impulse stays in place");
    for row in 1..=3 {
        assert!(
            pixels[row * 5 + 2][0] > 0.0,
            "row {row} of the smeared column"
        );
    }
    assert_eq!(pixels[2][0], 0.0, "the smear stops halfway into row zero");
    assert_eq!(pixels[4 * 5 + 2][0], 0.0, "the smear stops before row four");
    for row in 0..5 {
        for column in [0, 1, 3, 4] {
            assert_eq!(
                pixels[row * 5 + column][0],
                0.0,
                "row {row} column {column} must not receive the vertical smear"
            );
        }
    }
    assert!(
        (pixels[2 * 5 + 2][3] - 1.0).abs() < 1.0e-6,
        "fully covered columns keep their coverage"
    );
}

#[test]
fn directional_blur_authored_state_survives_project_serialization_round_trip() {
    let mut effect = instantiate_effect_node(EffectType::DirectionalBlur)
        .expect("registered Directional Blur definition");
    for (parameter, value) in [
        ("length", PropertyValue::Float(12.5)),
        ("direction", PropertyValue::Float(135.0)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::DirectionalBlur.property_path(parameter),
                value,
            })
            .expect("author Directional Blur");
    }

    let wire = serde_json::to_string(&effect).expect("serialize the Directional Blur node");
    let restored: EffectNode =
        serde_json::from_str(&wire).expect("restore the Directional Blur node");
    assert_eq!(restored.effect_type, EffectType::DirectionalBlur);
    assert_eq!(restored, effect);

    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate the restored Directional Blur node");
    let op = graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::DirectionalBlur { length, direction_degrees },
            ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::DirectionalBlur { length, direction_degrees },
            ..
        } => Some((*length, *direction_degrees)),
        _ => None,
    });
    assert_eq!(op, Some((12.5, 135.0)));
}

#[test]
fn sharpen_preserves_legacy_gain_curves_and_authors_percent_on_new_nodes() {
    let path = EffectType::Sharpen.property_path("amount");
    for (legacy, maximum, mid, end) in [(true, 4., 1., 2.), (false, 4000., 10., 40.)] {
        let mut effect = instantiate_effect_node(EffectType::Sharpen).unwrap();
        if legacy {
            effect.properties = legacy_sharpen_properties();
        }
        let schema = &effect.properties.property(&path).unwrap().descriptor.schema;
        assert_eq!(
            schema.unit,
            if legacy {
                ParameterUnit::Unitless
            } else {
                ParameterUnit::Percent
            }
        );
        assert_eq!(
            schema.numeric.as_ref().unwrap()[0].hard_range.max,
            f64::from(maximum)
        );
        assert!(effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: path.clone(),
                value: PropertyValue::Float(maximum + 1.)
            })
            .is_err());
        for (t, amount) in [(0, 0.), (12, maximum)] {
            effect
                .apply_property_mutation(PropertyMutation::SetKeyframe {
                    path: path.clone(),
                    keyframe: Keyframe::linear(tt(t), PropertyValue::Float(amount)),
                })
                .unwrap();
        }
        let restored: EffectNode =
            serde_json::from_str(&serde_json::to_string(&effect).unwrap()).unwrap();
        let compile = |time| {
            compile_clip_effect_graph(
                std::slice::from_ref(&restored),
                &[],
                tt(time),
                TEST_WORKING_SPACE,
            )
            .unwrap()
        };
        assert_eq!(compile(0).graph().nodes.len(), 1);
        for (t, gain) in [(3, mid), (12, end)] {
            let graph = compile(t);
            let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
            let [crate::EffectGpuStage::Spatial { pass, node_id }] = pipeline.stages() else {
                panic!("expected sharpen pass")
            };
            let crate::EffectGpuSpatialPass::Sharpen { grade } = pass else {
                panic!("wrong sharpening kernel")
            };
            assert_eq!(grade.gain(), gain);
            assert_eq!(
                graph.node_execution_modes(*node_id),
                Some(
                    crate::EffectExecutionModes::CPU_F32
                        .union(crate::EffectExecutionModes::GPU_F32)
                )
            );
            assert_eq!((pass.horizontal_halo(), pass.vertical_halo()), (3, 3));
            assert_eq!(
                graph.execution_envelope().aggregate().roi_propagation,
                crate::EffectRoiPropagation::Expand { horizontal_pixels: 3, vertical_pixels: 3 }
            );
            assert_eq!(
                crate::adjustment::render_op_f32_scratch_frames(&EffectRenderOp::Sharpen {
                    amount: gain
                }),
                1
            );
        }
    }
}

#[test]
fn sharpen_byte_adapter_and_float_graph_preserve_coverage_at_maximum_amount() {
    let mut effect = instantiate_effect_node(EffectType::Sharpen).unwrap();
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Sharpen.property_path("amount"),
            value: PropertyValue::Float(4000.),
        })
        .unwrap();
    let graph = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE).unwrap();
    let mut bytes = vec![
        0, 0, 255, 0, 35, 44, 81, 255, 113, 88, 20, 255, 35, 44, 81, 255,
    ];
    let frame = bytes
        .chunks_exact(4)
        .map(|p| [p[0], p[1], p[2], p[3]].map(|c| f32::from(c) / 255.))
        .collect::<Vec<_>>();
    let format = crate::EffectValueFormat::new(
        crate::EffectWorkingPrecision::Float32,
        crate::EffectColorDomain::SceneLinearRgb,
        mondrian_core::ColorFrameAlpha::StraightCoverage,
    );
    let view = crate::EffectFloatFrameView::new(
        crate::EffectFrameExtent::new(4, 1),
        format,
        mondrian_core::ImageSampling::UNIT_SQUARE,
        &frame,
    );
    let result = crate::apply_compiled_effect_graph_rgba_f32(view, &graph, 0).unwrap();
    assert!(result[2][0] > 1.);
    assert_eq!(result[0], frame[0]);
    crate::adjustment::apply_render_op(
        &mut bytes,
        4,
        1,
        &EffectRenderOp::Sharpen { amount: 40. },
        0,
    )
    .unwrap();
    assert_eq!(
        bytes,
        result
            .pixels()
            .iter()
            .flatten()
            .map(|c| (c.clamp(0., 1.) * 255.).round() as u8)
            .collect::<Vec<_>>()
    );
}

#[test]
fn unsharp_mask_defaults_compile_to_the_authored_default_gain() {
    let effect = instantiate_effect_node(EffectType::UnsharpMask)
        .expect("registered Unsharp Mask definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate default Unsharp Mask");

    // The list default is 50% amount at a 1 px radius and no threshold, so
    // the default state is a real operation rather than the identity.
    assert_eq!(unsharp_mask_op(&graph), Some((0.5, 1.0, 0.0)));
}

#[test]
fn unsharp_mask_authored_state_reaches_the_operation() {
    let mut effect = instantiate_effect_node(EffectType::UnsharpMask)
        .expect("registered Unsharp Mask definition");
    for (parameter, value) in [
        ("amount", PropertyValue::Float(150.0)),
        ("radius", PropertyValue::Float(3.5)),
        ("threshold", PropertyValue::Float(0.25)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::UnsharpMask.property_path(parameter),
                value,
            })
            .unwrap_or_else(|error| panic!("author Unsharp Mask {parameter}: {error}"));
    }

    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate authored Unsharp Mask");
    assert_eq!(unsharp_mask_op(&graph), Some((1.5, 3.5, 0.25)));
}

#[test]
fn unsharp_mask_zero_amount_compiles_to_identity() {
    let mut effect = instantiate_effect_node(EffectType::UnsharpMask)
        .expect("registered Unsharp Mask definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::UnsharpMask.property_path("amount"),
            value: PropertyValue::Float(0.0),
        })
        .expect("author zero amount");

    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate zero-amount Unsharp Mask");
    assert_eq!(unsharp_mask_op(&graph), None);
}

#[test]
fn unsharp_mask_rejects_author_values_outside_the_declared_ranges() {
    let effect = instantiate_effect_node(EffectType::UnsharpMask)
        .expect("registered Unsharp Mask definition");
    for (parameter, value) in [
        ("amount", PropertyValue::Float(501.0)),
        ("radius", PropertyValue::Float(600.0)),
        ("threshold", PropertyValue::Float(1.5)),
    ] {
        let mut effect = effect.clone();
        assert!(
            effect
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: EffectType::UnsharpMask.property_path(parameter),
                    value,
                })
                .is_err(),
            "the numeric contract rejects {parameter} outside its authored range"
        );
    }
}

#[test]
fn unsharp_mask_leaves_a_flat_frame_unchanged() {
    let mut effect = instantiate_effect_node(EffectType::UnsharpMask)
        .expect("registered Unsharp Mask definition");
    for (parameter, value) in [
        ("amount", PropertyValue::Float(100.0)),
        ("radius", PropertyValue::Float(6.0)),
        ("threshold", PropertyValue::Float(0.0)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::UnsharpMask.property_path(parameter),
                value,
            })
            .expect("author Unsharp Mask");
    }

    let input = [[0.25, 0.25, 0.25, 1.0]; 8];
    let view = || {
        crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(8, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &input,
        )
    };

    let compiled = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile Unsharp Mask");
    let output =
        crate::apply_compiled_effect_graph_rgba_f32(view(), &compiled, 0).expect("execute");
    for pixel in output.pixels() {
        assert!(
            (pixel[0] - 0.25).abs() <= 1.0e-6,
            "a flat frame has no difference to amplify: {pixel:?}"
        );
        assert!((pixel[3] - 1.0).abs() <= 1.0e-6, "{pixel:?}");
    }
}

#[test]
fn unsharp_mask_amplifies_the_peak_of_an_impulse_without_clamping() {
    let mut effect = instantiate_effect_node(EffectType::UnsharpMask)
        .expect("registered Unsharp Mask definition");
    for (parameter, value) in [
        ("amount", PropertyValue::Float(100.0)),
        ("radius", PropertyValue::Float(6.0)),
        ("threshold", PropertyValue::Float(0.0)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::UnsharpMask.property_path(parameter),
                value,
            })
            .expect("author Unsharp Mask");
    }

    let mut input = [[0.0, 0.0, 0.0, 1.0]; 9];
    input[4] = [1.0, 1.0, 1.0, 1.0];
    let view = || {
        crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(9, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &input,
        )
    };

    let compiled = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile Unsharp Mask");
    let output =
        crate::apply_compiled_effect_graph_rgba_f32(view(), &compiled, 0).expect("execute");

    // The Gaussian-blurred peak stays below the source peak, so a 100%
    // amount pushes the sharpened peak above the scene-linear range instead
    // of clamping it back to one.
    assert!(
        output[4][0] > 1.0 + 1.0e-3,
        "the isolated peak must be amplified: {:?}",
        output[4]
    );
    for pixel in output.pixels() {
        assert!(pixel[0].is_finite() && pixel[3] == 1.0, "{pixel:?}");
    }
}

#[test]
fn unsharp_mask_authored_state_survives_project_serialization_round_trip() {
    let mut effect = instantiate_effect_node(EffectType::UnsharpMask)
        .expect("registered Unsharp Mask definition");
    for (parameter, value) in [
        ("amount", PropertyValue::Float(150.0)),
        ("radius", PropertyValue::Float(3.5)),
        ("threshold", PropertyValue::Float(0.25)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::UnsharpMask.property_path(parameter),
                value,
            })
            .expect("author Unsharp Mask");
    }

    let wire = serde_json::to_string(&effect).expect("serialize the Unsharp Mask node");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restore the Unsharp Mask node");
    assert_eq!(restored.effect_type, EffectType::UnsharpMask);
    assert_eq!(restored, effect);

    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate the restored Unsharp Mask node");
    assert_eq!(unsharp_mask_op(&graph), Some((1.5, 3.5, 0.25)));
}

#[test]
fn builtin_spatial_roi_contract_tracks_author_and_kernel_bounds() {
    let blur = effect_definition(&EffectType::GaussianBlur).expect("blur definition");
    let radius_id = builtin_parameter_id(&EffectType::GaussianBlur, "radius");
    let authored_max = blur
        .default_properties()
        .iter()
        .find(|(_, property)| property.descriptor.parameter_id() == &radius_id)
        .and_then(|(_, property)| {
            property
                .descriptor
                .schema
                .numeric
                .as_ref()
                .and_then(|contracts| contracts.first())
                .copied()
        })
        .map(|numeric| numeric.hard_range.max)
        .expect("blur radius hard maximum");
    assert_eq!(
        blur.execution_contract().roi_propagation,
        crate::EffectRoiPropagation::Expand {
            horizontal_pixels: crate::adjustment::gaussian_blur_input_halo(authored_max as f32)
                .expect("finite maximum blur halo"),
            vertical_pixels: crate::adjustment::gaussian_blur_input_halo(authored_max as f32)
                .expect("finite maximum blur halo"),
        }
    );

    let sharpen = effect_definition(&EffectType::Sharpen).expect("sharpen definition");
    assert_eq!(
        sharpen.execution_contract().roi_propagation,
        crate::EffectRoiPropagation::Expand {
            horizontal_pixels: crate::adjustment::gaussian_blur_input_halo(
                SHARPEN_BLUR_RADIUS_PIXELS
            )
            .expect("finite sharpen halo"),
            vertical_pixels: crate::adjustment::gaussian_blur_input_halo(
                SHARPEN_BLUR_RADIUS_PIXELS
            )
            .expect("finite sharpen halo"),
        }
    );
}

#[test]
fn enabled_lut_without_processing_space_fails_instead_of_guessing_from_file() {
    let effect = EffectNode::with_defaults(EffectType::Lut3D);
    let processing_space_id = EffectType::Lut3D
        .parameter_id("processing_space")
        .expect("processing-space parameter ID");

    let error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect_err("unassigned LUT processing space must fail");

    assert!(matches!(
        &error,
        EffectGraphBuildError::ResourceUnavailable {
            effect_key,
            parameter_id,
            recovery: EffectResourceRecovery::AuthorEdit,
            ..
        } if effect_key == "builtin.lut_3d" && *parameter_id == processing_space_id
    ));
    assert!(!error.dependency_refresh_retryable());
}

#[test]
fn enabled_lut_with_explicit_space_but_unbound_resource_fails_closed() {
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
        .expect("set processing space");

    let error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect_err("unbound LUT resource must fail");

    assert!(matches!(
        &error,
        EffectGraphBuildError::ResourceUnavailable {
            parameter_id,
            recovery: EffectResourceRecovery::AuthorEdit,
            ..
        }
            if *parameter_id == path_id
    ));
    assert!(!error.dependency_refresh_retryable());
}

#[test]
fn foreign_and_ownerless_lut_paths_require_author_repair() {
    #[cfg(windows)]
    let foreign = mondrian_core::NativePath::from_unix_bytes(b"/studio/look.cube".to_vec());
    #[cfg(not(windows))]
    let foreign = mondrian_core::NativePath::from_windows_units(
        r"C:\studio\look.cube".encode_utf16().collect(),
    );
    for path in [foreign, std::path::PathBuf::from("relative.cube").into()] {
        let mut effect = EffectNode::with_defaults(EffectType::Lut3D);
        effect
            .set_static_value_by_parameter(
                &EffectType::Lut3D.parameter_id("processing_space").expect("id"),
                PropertyValue::Enum("scene_linear".into()),
            )
            .expect("space");
        effect
            .set_static_value_by_parameter(
                &EffectType::Lut3D.parameter_id("path").expect("id"),
                PropertyValue::Resource(ParameterResourceReference::ExternalFile { path }),
            )
            .expect("preserve author intent");
        let error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect_err("must not open local CWD");
        assert!(matches!(
            error,
            EffectGraphBuildError::ResourceUnavailable {
                recovery: EffectResourceRecovery::AuthorEdit,
                ..
            }
        ));
        assert!(!error.dependency_refresh_retryable());
    }
}

#[test]
fn bound_missing_lut_is_retryable_external_dependency_failure() {
    let mut effect = EffectNode::with_defaults(EffectType::Lut3D);
    let processing_space_id = EffectType::Lut3D
        .parameter_id("processing_space")
        .expect("processing-space parameter ID");
    let path_id = EffectType::Lut3D.parameter_id("path").expect("path parameter ID");
    let path = std::env::temp_dir().join(format!("mondrian-missing-{}.cube", effect.id));
    let _ = std::fs::remove_file(&path);
    effect
        .set_static_value_by_parameter(
            &processing_space_id,
            PropertyValue::Enum("scene_linear".to_owned()),
        )
        .expect("set processing space");
    effect
        .set_static_value_by_parameter(
            &path_id,
            PropertyValue::Resource(ParameterResourceReference::ExternalFile { path: path.into() }),
        )
        .expect("bind missing LUT path");

    let error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect_err("bound missing LUT must fail closed");

    assert!(matches!(
        &error,
        EffectGraphBuildError::ResourceUnavailable {
            parameter_id,
            recovery: EffectResourceRecovery::ExternalChange,
            ..
        } if *parameter_id == path_id
    ));
    assert!(error.dependency_refresh_retryable());
}

#[test]
fn primary_color_graph_identity_includes_sequence_working_space() {
    let fresh = EffectNode::with_defaults(EffectType::BasicCorrection);
    let mut document = serde_json::to_value(&fresh).expect("serialize legacy fixture");
    let bag = document
        .get_mut("properties")
        .and_then(|value| value.get_mut("properties"))
        .and_then(serde_json::Value::as_object_mut)
        .expect("serialized property bag");
    for parameter in crate::EXPOSURE_V2_PARAMETER_IDS {
        bag.remove(&EffectType::BasicCorrection.property_path(parameter));
    }
    let mut effect: EffectNode =
        serde_json::from_value(document).expect("reopen three-property legacy node");
    let saturation_id = EffectType::BasicCorrection
        .parameter_id("saturation")
        .expect("saturation parameter ID");
    effect
        .set_static_value_by_parameter(&saturation_id, PropertyValue::Float(0.5))
        .expect("set saturation");

    let rec709 = compile_clip_effect_graph(
        &[effect.clone()],
        &[],
        tt(0),
        WorkingColorSpace::LinearRec709,
    )
    .expect("compile Rec.709 graph");
    let rec2020 =
        compile_clip_effect_graph(&[effect], &[], tt(0), WorkingColorSpace::LinearRec2020)
            .expect("compile Rec.2020 graph");

    assert_ne!(rec709.signature_hash(), rec2020.signature_hash());
}

#[test]
fn enabled_unknown_extension_effect_fails_instead_of_rendering_identity() {
    let effect = EffectNode::new(EffectType::External(
        "plugin.missing.persisted-definition".to_string(),
    ));

    let error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect_err("missing extension definition must not render as identity");

    assert!(matches!(
        error,
        EffectGraphBuildError::DefinitionUnavailable { effect_key, .. }
            if effect_key == "plugin.missing.persisted-definition"
    ));
}

#[test]
fn builtin_execution_uses_parameter_identity_and_value_invalidates_graph_signature() {
    let mut effect = EffectNode::with_defaults(EffectType::GaussianBlur);
    let radius_id = builtin_parameter_id(&EffectType::GaussianBlur, "radius");

    let mut addressed = PropertyBag::default();
    for (index, (_, property)) in effect.properties.iter().enumerate() {
        let mut property = property.clone();
        property.descriptor.path = format!("effect.instance.alias_changed.{index}");
        addressed.upsert(property);
    }
    effect.properties = addressed;
    effect
        .set_static_value_by_parameter(&radius_id, PropertyValue::Float(4.0))
        .expect("set radius by stable ID");
    let first = compile_clip_effect_graph(&[effect.clone()], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile first graph");

    effect
        .set_static_value_by_parameter(&radius_id, PropertyValue::Float(12.0))
        .expect("set changed radius by stable ID");
    let second = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile second graph");

    assert_ne!(first.signature_hash(), second.signature_hash());
    let blur_radius = |graph: &CompiledEffectGraph| {
        graph.graph().nodes.iter().find_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::GaussianBlur { radius },
                ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::GaussianBlur { radius },
                ..
            } => Some(*radius),
            _ => None,
        })
    };
    assert_eq!(blur_radius(&first), Some(4.0));
    assert_eq!(blur_radius(&second), Some(12.0));
}

#[test]
fn builtin_lut_effect_builds_render_op_from_cube_path() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let path = std::env::temp_dir().join(format!("mondrian-effect-lut-{unique}.cube"));
    std::fs::write(
        &path,
        "LUT_3D_SIZE 2
0 0 0
1 0 0
0 1 0
1 1 0
0 0 1
1 0 1
0 1 1
1 1 1
",
    )
    .expect("cube");

    let mut effect = EffectNode::with_defaults(EffectType::Lut3D);
    let path_id = EffectType::Lut3D.parameter_id("path").expect("path parameter ID");
    let intensity_id = EffectType::Lut3D.parameter_id("intensity").expect("intensity parameter ID");
    let processing_space_id = EffectType::Lut3D
        .parameter_id("processing_space")
        .expect("processing-space parameter ID");
    effect
        .set_static_value_by_parameter(
            &processing_space_id,
            PropertyValue::Enum("scene_linear".to_owned()),
        )
        .expect("set LUT processing space");
    effect
        .set_static_value_by_parameter(
            &path_id,
            PropertyValue::Resource(ParameterResourceReference::ExternalFile {
                path: path.clone().into(),
            }),
        )
        .expect("set lut path");
    effect
        .set_static_value_by_parameter(&intensity_id, PropertyValue::Float(0.75))
        .expect("set intensity");

    let graph =
        build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE).expect("build LUT graph");
    assert!(graph.nodes.iter().any(|n| matches!(
        &n.kind,
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Lut3D { .. }, .. }
            | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Lut3D { .. }, .. }
    )));

    let _ = std::fs::remove_file(path);
}

const CMT01_CUBE: &str = "TITLE CMT01 interpolation golden
LUT_3D_SIZE 2
0 0 0
0 0 0
0 0 0
0 0 1
0 0 0
0 1 0
1 0 0
1 1 1
";

fn write_cmt01_cube(label: &str) -> std::path::PathBuf {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let path = std::env::temp_dir().join(format!("mondrian-cmt01-{label}-{unique}.cube"));
    std::fs::write(&path, CMT01_CUBE).expect("write CMT-01 cube");
    path
}

fn author_cmt01_lut(path: &std::path::Path, intensity: f32) -> EffectNode {
    let effect_type = EffectType::Lut3D;
    let mut effect = EffectNode::with_defaults(effect_type.clone());
    for (parameter, value) in [
        (
            "processing_space",
            PropertyValue::Enum("scene_linear".to_owned()),
        ),
        (
            "path",
            PropertyValue::Resource(ParameterResourceReference::ExternalFile {
                path: path.to_path_buf().into(),
            }),
        ),
        ("intensity", PropertyValue::Float(intensity)),
    ] {
        effect
            .set_static_value_by_parameter(
                &effect_type.parameter_id(parameter).expect("LUT parameter id"),
                value,
            )
            .expect("author LUT parameter");
    }
    effect
}

fn authored_lut_op(graph: &EffectRenderGraph) -> Option<&EffectRenderOp> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: op @ EffectRenderOp::Lut3D { .. }, .. }
        | EffectGraphNodeKind::DomainEffect { op: op @ EffectRenderOp::Lut3D { .. }, .. } => {
            Some(op)
        }
        _ => None,
    })
}

fn authored_lut_options(graph: &EffectRenderGraph) -> Option<crate::Lut3DOptions> {
    match authored_lut_op(graph) {
        Some(EffectRenderOp::Lut3D { options, .. }) => Some(*options),
        _ => None,
    }
}

#[test]
fn lut_apply_controls_expose_exact_schema_defaults_and_choices() {
    let effect_type = EffectType::Lut3D;
    let properties = default_properties_for(effect_type.clone());
    assert_eq!(properties.iter().count(), 6);
    let property = |parameter: &str| {
        properties
            .property(&effect_type.property_path(parameter))
            .unwrap_or_else(|| panic!("LUT parameter {parameter} should be defined"))
    };
    for (parameter, label, default, kind) in [
        (
            "interpolation",
            "插值方式",
            PropertyValue::Enum("tetrahedral".to_owned()),
            PropertyValueType::Enum,
        ),
        (
            "invert",
            "反转",
            PropertyValue::Bool(false),
            PropertyValueType::Bool,
        ),
        (
            "input_range",
            "输入范围",
            PropertyValue::Enum("auto".to_owned()),
            PropertyValueType::Enum,
        ),
    ] {
        let property = property(parameter);
        assert_eq!(property.descriptor.display_name, label);
        assert_eq!(property.descriptor.schema.value_type, kind);
        assert_eq!(property.descriptor.schema.default_value, default);
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("LUT")
        );
    }
    let expected = [
        (
            "trilinear",
            "三线性",
            "builtin.lut_3d.interpolation.trilinear",
        ),
        (
            "tetrahedral",
            "四面体",
            "builtin.lut_3d.interpolation.tetrahedral",
        ),
    ];
    let interpolation = property("interpolation").descriptor.schema.enum_options.clone();
    assert_eq!(interpolation.len(), expected.len());
    for (actual, (key, name, message_id)) in interpolation.iter().zip(expected) {
        assert_eq!(actual.key, key);
        assert_eq!(actual.display_name, name);
        assert_eq!(actual.message_id, message_id);
    }
    let expected = [
        ("auto", "自动", "builtin.lut_3d.input_range.auto"),
        ("full", "全范围", "builtin.lut_3d.input_range.full"),
        ("video", "视频范围", "builtin.lut_3d.input_range.video"),
    ];
    let ranges = property("input_range").descriptor.schema.enum_options.clone();
    assert_eq!(ranges.len(), expected.len());
    for (actual, (key, name, message_id)) in ranges.iter().zip(expected) {
        assert_eq!(actual.key, key);
        assert_eq!(actual.display_name, name);
        assert_eq!(actual.message_id, message_id);
    }
    assert_eq!(
        effect_type.parameter_id("invert").expect("invert id").as_str(),
        "mondrian.effect.builtin.lut_3d.invert"
    );
}

#[test]
fn lut_apply_controls_author_defaults_and_missing_legacy_properties() {
    let path = write_cmt01_cube("defaults");
    let effect = author_cmt01_lut(&path, 1.0);
    let defaults = crate::Lut3DOptions::default();
    for (parameter, value) in [
        (
            "interpolation",
            PropertyValue::Enum("tetrahedral".to_owned()),
        ),
        ("invert", PropertyValue::Bool(false)),
        ("input_range", PropertyValue::Enum("auto".to_owned())),
    ] {
        assert_eq!(
            effect.evaluate_parameter(
                &EffectType::Lut3D.parameter_id(parameter).expect("parameter id"),
                tt(0)
            ),
            Some(value)
        );
    }
    let graph = build_effect_render_graph(std::slice::from_ref(&effect), tt(0), TEST_WORKING_SPACE)
        .expect("default LUT graph");
    assert_eq!(authored_lut_options(&graph), Some(defaults));

    let mut document = serde_json::to_value(&effect).expect("serialize LUT");
    let bag = document
        .get_mut("properties")
        .and_then(|properties| properties.get_mut("properties"))
        .and_then(serde_json::Value::as_object_mut)
        .expect("serialized property bag");
    for parameter in ["interpolation", "invert", "input_range"] {
        let path = EffectType::Lut3D.property_path(parameter);
        assert!(
            bag.remove(&path).is_some(),
            "the legacy fixture should omit {parameter}"
        );
    }
    let legacy: EffectNode =
        serde_json::from_value(document.clone()).expect("legacy LUT without apply controls");
    for parameter in ["interpolation", "invert", "input_range"] {
        let id = EffectType::Lut3D.parameter_id(parameter).expect("parameter id");
        assert_eq!(legacy.evaluate_parameter(&id, tt(0)), None);
    }
    let legacy_graph =
        build_effect_render_graph(&[legacy], tt(0), TEST_WORKING_SPACE).expect("legacy LUT graph");
    assert_eq!(authored_lut_options(&legacy_graph), Some(defaults));
    let (Some(EffectRenderOp::Lut3D { lut, .. }), Some(EffectRenderOp::Lut3D { lut: fresh, .. })) =
        (authored_lut_op(&legacy_graph), authored_lut_op(&graph))
    else {
        panic!("both graphs must contain the LUT op");
    };
    assert_eq!(lut.semantic_fingerprint(), fresh.semantic_fingerprint());
    let quarter = [0.25; 3];
    assert_eq!(
        lut.sample_with_options(quarter, defaults).map(f32::to_bits),
        quarter.map(f32::to_bits)
    );
    let required_bag = document
        .get_mut("properties")
        .and_then(|properties| properties.get_mut("properties"))
        .and_then(serde_json::Value::as_object_mut)
        .expect("serialized property bag");
    assert!(required_bag.remove(&EffectType::Lut3D.property_path("intensity")).is_some());
    let missing_required: EffectNode =
        serde_json::from_value(document).expect("LUT missing a legacy field");
    let error = build_effect_render_graph(&[missing_required], tt(0), TEST_WORKING_SPACE)
        .expect_err("a legacy LUT must still provide its original fields");
    assert!(
        matches!(
            &error,
            EffectGraphBuildError::InvalidAuthorState { reason, .. }
                if reason.contains("missing parameter schema")
                    && reason.contains("lut_3d.intensity")
        ),
        "unexpected legacy-LUT error: {error:?}"
    );
    let _ = std::fs::remove_file(path);
}

#[test]
fn lut_apply_controls_reject_malformed_serialized_values_inside_the_builder() {
    let path = write_cmt01_cube("malformed");
    let base = author_cmt01_lut(&path, 1.0);
    for (parameter, replacement, expected) in [
        (
            "interpolation",
            serde_json::json!({"Enum": "linear"}),
            "effect.lut_3d.interpolation",
        ),
        (
            "interpolation",
            serde_json::json!({"Float": 0.5}),
            "effect.lut_3d.interpolation",
        ),
        (
            "invert",
            serde_json::json!({"Float": 1.0}),
            "effect.lut_3d.invert",
        ),
        (
            "input_range",
            serde_json::json!({"Enum": "limited"}),
            "effect.lut_3d.input_range",
        ),
        (
            "input_range",
            serde_json::json!({"Bool": true}),
            "effect.lut_3d.input_range",
        ),
    ] {
        let mut document = serde_json::to_value(&base).expect("serialize LUT");
        overwrite_static_value(
            &mut document,
            &EffectType::Lut3D.property_path(parameter),
            replacement,
        );
        let tampered: EffectNode = serde_json::from_value(document).expect("reopen tampered LUT");
        let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
            .expect_err("malformed apply controls must fail in the builder");
        match &error {
            EffectGraphBuildError::InvalidAuthorState { reason, .. } => {
                assert!(reason.contains(expected), "unexpected reason: {reason}");
            }
            other => panic!("unexpected builder error: {other:?}"),
        }
    }
    let _ = std::fs::remove_file(path);
}

#[test]
fn lut_apply_controls_enter_the_graph_signature_without_reloading_the_file() {
    let path = write_cmt01_cube("signature");
    let mut effect = author_cmt01_lut(&path, 0.75);
    let interpolation = EffectType::Lut3D
        .parameter_id("interpolation")
        .expect("interpolation parameter ID");
    let muted = build_effect_render_graph(&[effect.clone()], tt(0), TEST_WORKING_SPACE)
        .expect("default LUT");
    effect
        .set_static_value_by_parameter(&interpolation, PropertyValue::Enum("trilinear".to_owned()))
        .expect("set trilinear interpolation");
    let trilinear = build_effect_render_graph(&[effect.clone()], tt(0), TEST_WORKING_SPACE)
        .expect("trilinear LUT");
    assert_ne!(muted.signature_hash(), trilinear.signature_hash());
    let muted_op = authored_lut_op(&muted).expect("default LUT op");
    let trilinear_op = authored_lut_op(&trilinear).expect("trilinear LUT op");
    let mut muted_state = std::collections::hash_map::DefaultHasher::new();
    let mut trilinear_state = std::collections::hash_map::DefaultHasher::new();
    muted_op.hash_signature(&mut muted_state);
    trilinear_op.hash_signature(&mut trilinear_state);
    assert_ne!(
        std::hash::Hasher::finish(&muted_state),
        std::hash::Hasher::finish(&trilinear_state)
    );
    let (EffectRenderOp::Lut3D { lut: before, .. }, EffectRenderOp::Lut3D { lut: after, .. }) =
        (muted_op, trilinear_op)
    else {
        unreachable!("both operations are LUTs");
    };
    assert_eq!(before.semantic_fingerprint(), after.semantic_fingerprint());

    let expected = crate::Lut3DOptions {
        interpolation: crate::LutInterpolation::Trilinear,
        ..Default::default()
    };
    assert_eq!(authored_lut_options(&trilinear), Some(expected));
    assert_eq!(
        before.sample_with_options([0.25; 3], expected).map(f32::to_bits),
        [0.0625f32; 3].map(f32::to_bits)
    );
    let _ = std::fs::remove_file(path);
}

#[test]
fn extension_can_register_custom_effect_property() {
    let extension_type = EffectType::External("plugin.ai.auto_exposure".to_string());
    let exposure_path = extension_type.property_path("exposure");
    let exposure_id = extension_type.parameter_id("exposure").expect("parameter ID");
    let mut properties = PropertyBag::default();
    properties.define(
        PropertyDescriptor::new(
            exposure_path.clone(),
            "AI 自动曝光",
            PropertyValue::Float(0.0),
        )
        .with_parameter_id(exposure_id.clone()),
    );
    register_effect_definition(
        EffectDefinition::new(
            extension_type.key(),
            "AI 自动曝光",
            properties,
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(test_extension_execution_contract())
        .with_graph_builder(Arc::new(move |effect, context, graph| {
            let exposure = effect.evaluate_f32_parameter(&exposure_id, context.time, 0.0);
            if exposure.abs() > 1e-4 {
                graph.append_unary(EffectRenderOp::ColorAdjust {
                    exposure,
                    contrast: 1.0,
                    saturation: 1.0,
                    working_color_space: context.working_color_space,
                });
            }
            Ok(())
        })),
    )
    .expect("register auto exposure definition");

    let mut effect = EffectNode::with_defaults(extension_type.clone());
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: exposure_path.clone(),
            value: PropertyValue::Float(0.85),
        })
        .expect("set extension property");

    let value = effect
        .evaluate_property(&exposure_path, tt(0))
        .and_then(|value| value.as_f32())
        .expect("read extension property");
    assert!((value - 0.85).abs() < 0.001);

    // Verify the effect produces a graph node
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("build extension graph");
    assert!(!graph.nodes.is_empty());
    assert_eq!(
        effect_display_name(&extension_type),
        "AI 自动曝光".to_string()
    );
}

#[test]
fn extension_can_build_custom_render_op_plan() {
    let extension_type = EffectType::External("plugin.render.glow".to_string());
    let amount_id = extension_type.parameter_id("amount").expect("parameter ID");
    let mut properties = PropertyBag::default();
    properties.define(
        PropertyDescriptor::new(
            "plugin.render.glow.amount",
            "Glow Amount",
            PropertyValue::Float(0.4),
        )
        .with_parameter_id(amount_id.clone()),
    );
    register_effect_definition(
        EffectDefinition::new(
            extension_type.key(),
            "Glow",
            properties,
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(test_custom_execution_contract())
        .with_custom_render_processor(
            Arc::new(move |effect, context| {
                let amount = effect.evaluate_f32_parameter(&amount_id, context.time, 0.0);
                if amount > 0.0 {
                    Ok(Some(serde_json::json!({ "amount": amount })))
                } else {
                    Ok(None)
                }
            }),
            Arc::new(|_, _, _, _, _| Ok(())),
        ),
    )
    .expect("register custom render definition");

    let effect = EffectNode::with_defaults(extension_type);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("build custom graph");
    let custom_node = graph.nodes.iter().find(|n| {
        matches!(
            &n.kind,
            EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Custom { .. }, .. }
        )
    });
    assert!(custom_node.is_some(), "expected custom render op node");
    if let EffectGraphNodeKind::UnaryEffect {
        op: EffectRenderOp::Custom { key, params, cache_key, cache_policy, .. },
        ..
    } = &custom_node.unwrap().kind
    {
        assert_eq!(key, "plugin.render.glow");
        assert_eq!(*cache_key, None);
        assert_eq!(*cache_policy, EffectCachePolicy::Deterministic);
        assert!(
            (params["amount"].as_f64().expect("amount should be numeric") - 0.4).abs() < 1.0e-6
        );
    }
}

#[test]
fn emitted_graph_rejects_optimistic_mode_determinism_and_roi_contracts() {
    let backend = emitted_op_contract_violation(
        "plugin.contract.backend",
        EffectExecutionContract {
            execution_modes: crate::EffectExecutionModes::GPU_F32,
            roi_propagation: crate::EffectRoiPropagation::FullFrame,
            ..test_extension_execution_contract()
        },
        EffectRenderOp::ChromaticAberration { amount: 0.5 },
    );
    assert!(matches!(
        backend,
        crate::EffectExecutionContractViolation::ExecutionModesTooOptimistic { .. }
    ));

    let determinism = emitted_op_contract_violation(
        "plugin.contract.determinism",
        EffectExecutionContract {
            execution_modes: crate::EffectExecutionModes::CPU_F32
                .union(crate::EffectExecutionModes::GPU_F32),
            ..test_extension_execution_contract()
        },
        EffectRenderOp::Grain { amount: 0.5 },
    );
    assert!(matches!(
        determinism,
        crate::EffectExecutionContractViolation::DeterminismTooOptimistic { .. }
    ));

    let roi = emitted_op_contract_violation(
        "plugin.contract.roi",
        test_extension_execution_contract(),
        EffectRenderOp::GaussianBlur { radius: 7.25 },
    );
    assert!(matches!(
        roi,
        crate::EffectExecutionContractViolation::RoiTooOptimistic { .. }
    ));

    let unsupported_gpu_representation = emitted_op_contract_violation(
        "plugin.contract.gpu_u8",
        EffectExecutionContract {
            execution_modes: crate::EffectExecutionModes::GPU_U8,
            ..test_extension_execution_contract()
        },
        EffectRenderOp::ColorAdjust {
            exposure: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            working_color_space: TEST_WORKING_SPACE,
        },
    );
    assert!(matches!(
        unsupported_gpu_representation,
        crate::EffectExecutionContractViolation::ExecutionModesTooOptimistic { .. }
    ));

    let unsupported_custom_representation = emitted_op_contract_violation(
        "plugin.contract.custom_precision",
        EffectExecutionContract {
            execution_modes: crate::EffectExecutionModes::CPU_F32,
            roi_propagation: crate::EffectRoiPropagation::UnknownRequiresFullFrame,
            ..test_extension_execution_contract()
        },
        EffectRenderOp::Custom {
            key: "plugin.contract.custom_precision".to_owned(),
            params: serde_json::json!({}),
            cache_key: None,
            cache_policy: EffectCachePolicy::Deterministic,
            processor: None,
        },
    );
    assert!(matches!(
        unsupported_custom_representation,
        crate::EffectExecutionContractViolation::ExecutionModesTooOptimistic { .. }
    ));
}

#[test]
fn extension_can_build_branching_render_graph() {
    let extension_type = EffectType::External("plugin.graph.glow_mix".to_string());
    let radius_id = extension_type.parameter_id("radius").expect("radius ID");
    let opacity_id = extension_type.parameter_id("opacity").expect("opacity ID");
    let mut properties = PropertyBag::default();
    properties.define(
        PropertyDescriptor::new(
            "plugin.graph.glow_mix.radius",
            "Glow Radius",
            PropertyValue::Float(4.0),
        )
        .with_parameter_id(radius_id.clone()),
    );
    properties.define(
        PropertyDescriptor::new(
            "plugin.graph.glow_mix.opacity",
            "Glow Opacity",
            PropertyValue::Float(0.35),
        )
        .with_parameter_id(opacity_id.clone()),
    );
    register_effect_definition(
        EffectDefinition::new(
            extension_type.key(),
            "Glow Mix",
            properties,
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            roi_propagation: crate::EffectRoiPropagation::Expand {
                horizontal_pixels: 4,
                vertical_pixels: 4,
            },
            ..test_extension_execution_contract()
        })
        .with_branching_graph_builder(Arc::new(move |effect, context, graph| {
            let radius = effect.evaluate_f32_parameter(&radius_id, context.time, 0.0);
            let opacity =
                effect.evaluate_f32_parameter(&opacity_id, context.time, 0.0).clamp(0.0, 1.0);
            if radius <= 1.0e-4 || opacity <= 1.0e-4 {
                return Ok(());
            }

            graph.blend_current_with(
                mondrian_core::types::BlendMode::Screen,
                opacity,
                |graph, source| {
                    graph.add_unary_from(source, EffectRenderOp::GaussianBlur { radius })
                },
            );
            Ok(())
        })),
    )
    .expect("register branching definition");

    let effect = EffectNode::with_defaults(extension_type.clone());
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("build branching graph");
    assert_eq!(graph.nodes.len(), 3);
    assert!(matches!(
        graph.node(crate::graph::EffectGraphNodeId(1)).map(|node| &node.kind),
        Some(crate::graph::EffectGraphNodeKind::UnaryEffect { .. })
    ));
    assert!(matches!(
        graph.node(crate::graph::EffectGraphNodeId(2)).map(|node| &node.kind),
        Some(crate::graph::EffectGraphNodeKind::Blend { .. })
    ));

    let definition = effect_definition(&extension_type).expect("effect definition");
    let contract = definition.execution_contract();
    assert_eq!(contract.topology, EffectGraphTopology::GeneralDag);
    assert!(contract.execution_modes.contains(
        crate::EffectProcessingBackend::Cpu,
        crate::EffectWorkingPrecision::Float32,
    ));
}

#[test]
fn custom_render_backend_can_provide_stable_cache_key_contract() {
    let extension_type = EffectType::External("plugin.render.lut_loader".to_string());
    let path_id = extension_type.parameter_id("asset_path").expect("asset path ID");
    let mut properties = PropertyBag::default();
    properties.define(
        PropertyDescriptor::new(
            "plugin.render.lut_loader.asset_path",
            "LUT Path",
            PropertyValue::Text("looks/teal_orange.cube".to_string()),
        )
        .with_parameter_id(path_id.clone())
        .with_cache_impact(mondrian_core::automation::ParameterCacheImpact::Resource),
    );
    let params_path_id = path_id.clone();
    let cache_path_id = path_id;
    register_effect_definition(
        EffectDefinition::new(
            extension_type.key(),
            "LUT Loader",
            properties,
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(test_custom_execution_contract())
        .with_custom_render_backend(
            Arc::new(move |effect, context| {
                let path = effect
                    .evaluate_parameter(&params_path_id, context.time)
                    .and_then(|value| match value {
                        PropertyValue::Text(text) => Some(text),
                        _ => None,
                    })
                    .unwrap_or_default();
                Ok(Some(serde_json::json!({ "asset_path": path })))
            }),
            Some(Arc::new(move |effect, context| {
                effect
                    .evaluate_parameter(&cache_path_id, context.time)
                    .and_then(|value| match value {
                        PropertyValue::Text(text) => Some(text),
                        _ => None,
                    })
                    .map(|path| format!("lut:{path}"))
            })),
            EffectCachePolicy::Deterministic,
            Arc::new(|_, _, _, _, _| Ok(())),
        ),
    )
    .expect("register cached render definition");

    let effect = EffectNode::with_defaults(extension_type.clone());
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("build cached graph");
    let custom_node = graph.nodes.iter().find_map(|n| match &n.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::Custom { cache_key, cache_policy, .. },
            ..
        } => Some((cache_key.clone(), *cache_policy)),
        _ => None,
    });
    let (cache_key, cache_policy) = custom_node.expect("expected custom render op node");
    assert_eq!(cache_key.as_deref(), Some("lut:looks/teal_orange.cube"));
    assert_eq!(cache_policy, EffectCachePolicy::Deterministic);

    let contract = effect_definition(&extension_type)
        .expect("effect definition")
        .execution_contract();
    assert_eq!(contract.topology, EffectGraphTopology::LinearChain);
    assert!(contract.execution_modes.contains(
        crate::EffectProcessingBackend::Cpu,
        crate::EffectWorkingPrecision::NormalizedU8,
    ));
}

#[test]
fn custom_cache_key_does_not_hide_dynamic_parameters_from_graph_identity() {
    let plan = |amount| EffectRenderPlan {
        ops: vec![EffectRenderOp::Custom {
            key: "plugin.render.animated".to_owned(),
            params: serde_json::json!({ "amount": amount }),
            cache_key: Some("stable-resource-v1".to_owned()),
            cache_policy: EffectCachePolicy::Deterministic,
            processor: None,
        }],
    };

    assert_ne!(
        plan(0.25).signature_hash(),
        plan(0.75).signature_hash(),
        "a stable external-resource key must not freeze animated parameters"
    );
}

#[test]
fn failing_extension_graph_builder_isolated_and_hidden_after_disable_policy() {
    let extension_type = EffectType::External("plugin.graph.unstable".to_string());
    register_effect_definition(
        EffectDefinition::new(
            extension_type.key(),
            "Unstable Graph",
            PropertyBag::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(test_extension_execution_contract())
        .with_extension_contract(
            crate::EffectExtensionContract::new("1.0.0")
                .with_runtime_failure_policy(
                    crate::EffectExtensionRuntimeFailurePolicy::DisableDefinition,
                )
                .with_library_policy(crate::EffectExtensionLibraryPolicy::HideWhenUnavailable),
        )
        .with_graph_builder(Arc::new(|_, _, _| {
            panic!("unstable graph builder");
        })),
    )
    .expect("register unstable definition");

    let effect = EffectNode::new(extension_type.clone());
    let error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect_err("builder must fail");
    assert!(matches!(
        error,
        EffectGraphBuildError::BuilderPanicked { .. }
    ));

    let status = crate::effect_extension_runtime_status(&extension_type.key())
        .expect("extension runtime status");
    assert!(status.disabled);
    assert_eq!(
        status.last_error.as_deref(),
        Some("effect graph builder panicked")
    );
    assert!(!effect_library_types().contains(&extension_type));
}

fn emboss_view(input: &[[f32; 4]]) -> crate::EffectFloatFrameView<'_> {
    crate::EffectFloatFrameView::new(
        crate::EffectFrameExtent::new(input.len() as u32, 1),
        crate::EffectValueFormat::new(
            crate::EffectWorkingPrecision::Float32,
            crate::EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightCoverage,
        ),
        mondrian_core::ImageSampling::UNIT_SQUARE,
        input,
    )
}

#[test]
fn emboss_defaults_compile_to_a_visible_relief() {
    let effect = instantiate_effect_node(EffectType::Emboss).expect("registered emboss definition");
    let compiled = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile emboss");
    let input = [[0.25, 0.25, 0.25, 1.0]; 3];
    let output = crate::apply_compiled_effect_graph_rgba_f32(emboss_view(&input), &compiled, 0)
        .expect("execute emboss");
    let pixels = output.pixels();
    assert_eq!(pixels.len(), 3);
    // A flat frame has no gradient, so the default relief is the neutral mid grey.
    for pixel in pixels {
        for channel in 0..3 {
            assert!(
                (pixel[channel] - 0.5).abs() <= 1.0e-6,
                "flat frame produced {pixel:?}"
            );
        }
        assert_eq!(pixel[3], 1.0);
    }
}

#[test]
fn emboss_full_mix_compiles_to_identity() {
    let mut effect =
        instantiate_effect_node(EffectType::Emboss).expect("registered emboss definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Emboss.property_path("blend_with_original"),
            value: PropertyValue::Float(1.0),
        })
        .expect("author a full source mix");
    let compiled = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile emboss identity");
    let input = [[0.1, 0.4, 0.9, 0.5], [1.5, 0.2, 0.3, 1.0]];
    let output = crate::apply_compiled_effect_graph_rgba_f32(emboss_view(&input), &compiled, 0)
        .expect("execute emboss identity");
    assert_eq!(output.pixels(), &input[..]);
}

#[test]
fn emboss_rejects_author_values_outside_the_declared_ranges() {
    let effect = instantiate_effect_node(EffectType::Emboss).expect("registered emboss definition");
    for (parameter, value) in [
        ("relief", PropertyValue::Float(1_001.0)),
        ("relief", PropertyValue::Float(-1.0)),
        ("contrast", PropertyValue::Float(-1.0)),
        ("blend_with_original", PropertyValue::Float(1.5)),
    ] {
        let mut effect = effect.clone();
        assert!(
            effect
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: EffectType::Emboss.property_path(parameter),
                    value,
                })
                .is_err(),
            "the numeric contract rejects {parameter} outside its authored range"
        );
    }
}

#[test]
fn emboss_relief_follows_the_authored_direction_without_clamping() {
    let mut effect =
        instantiate_effect_node(EffectType::Emboss).expect("registered emboss definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Emboss.property_path("blend_with_original"),
            value: PropertyValue::Float(0.5),
        })
        .expect("author a half source mix");
    let compiled = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile emboss");
    let input = [
        [0.0, 0.0, 0.0, 1.0],
        [0.0, 0.0, 0.0, 1.0],
        [2.0, 2.0, 2.0, 1.0],
    ];
    let output = crate::apply_compiled_effect_graph_rgba_f32(emboss_view(&input), &compiled, 0)
        .expect("execute emboss");
    let pixels = output.pixels();
    // A step from black to an extended-range white lights the middle pixel above the
    // neutral 0.5 relief, and half of the 2.0 source keeps the result above 1.0.
    assert!(
        pixels[1][0] > 0.5 + 1.0e-3,
        "expected a lit ramp, got {:?}",
        pixels[1]
    );
    assert!(
        pixels[2][0] > 1.0,
        "extended-range source must not be clamped, got {:?}",
        pixels[2]
    );
    assert_eq!(pixels[2][3], 1.0);
}

#[test]
fn emboss_authored_state_survives_project_serialization_round_trip() {
    let mut effect =
        instantiate_effect_node(EffectType::Emboss).expect("registered emboss definition");
    for (parameter, value) in [
        ("direction", PropertyValue::Float(135.0)),
        ("relief", PropertyValue::Float(12.5)),
        ("contrast", PropertyValue::Float(240.0)),
        ("blend_with_original", PropertyValue::Float(0.35)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Emboss.property_path(parameter),
                value,
            })
            .expect("author emboss state");
    }
    let encoded = serde_json::to_string(&effect).expect("serialize emboss state");
    let restored: EffectNode = serde_json::from_str(&encoded).expect("deserialize emboss state");
    assert_eq!(restored, effect);
}
fn color_emboss_op(graph: &EffectRenderGraph) -> Option<crate::ColorEmbossGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::ColorEmboss { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::ColorEmboss { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

#[test]
fn color_emboss_defaults_compile_to_a_visible_relief() {
    let effect = instantiate_effect_node(EffectType::ColorEmboss)
        .expect("registered color emboss definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate default color emboss");
    let grade = color_emboss_op(&graph).expect("the listed defaults produce a relief");
    assert_eq!(grade.direction_degrees(), 45.0);
    assert_eq!(grade.relief(), 1.0);
    assert_eq!(grade.contrast_percent(), 100.0);
    assert_eq!(grade.blend_with_original(), 0.0);
}

#[test]
fn color_emboss_full_mix_compiles_to_identity() {
    let mut effect = instantiate_effect_node(EffectType::ColorEmboss)
        .expect("registered color emboss definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::ColorEmboss.property_path("blend_with_original"),
            value: PropertyValue::Float(100.0),
        })
        .expect("author a full source mix");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate identity color emboss");
    assert!(color_emboss_op(&graph).is_none());
}

#[test]
fn color_emboss_rejects_author_values_outside_the_declared_ranges() {
    let effect = instantiate_effect_node(EffectType::ColorEmboss)
        .expect("registered color emboss definition");
    for (parameter, value) in [
        ("relief", PropertyValue::Float(1_001.0)),
        ("relief", PropertyValue::Float(-1.0)),
        ("contrast", PropertyValue::Float(-1.0)),
        ("blend_with_original", PropertyValue::Float(101.0)),
    ] {
        let mut effect = effect.clone();
        assert!(
            effect
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: EffectType::ColorEmboss.property_path(parameter),
                    value,
                })
                .is_err(),
            "the numeric contract rejects {parameter} outside its authored range"
        );
    }
}

#[test]
fn color_emboss_relief_keeps_channels_independent() {
    let mut effect = instantiate_effect_node(EffectType::ColorEmboss)
        .expect("registered color emboss definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::ColorEmboss.property_path("relief"),
            value: PropertyValue::Float(4.0),
        })
        .expect("author a taller relief");
    let compiled = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile color emboss");
    let input = [
        [0.0, 0.0, 0.0, 1.0],
        [0.0, 0.0, 0.0, 1.0],
        [1.0, 0.0, 0.0, 1.0],
    ];
    let output = crate::apply_compiled_effect_graph_rgba_f32(emboss_view(&input), &compiled, 0)
        .expect("execute color emboss");
    let pixels = output.pixels();
    // Only the red channel carries the step, so green and blue stay neutral.
    assert!(
        pixels[1][0] > 0.5,
        "expected a lit red relief, got {:?}",
        pixels[1]
    );
    assert_eq!(pixels[1][1], 0.5);
    assert_eq!(pixels[1][2], 0.5);
    assert_eq!(pixels[1][3], 1.0);
}

#[test]
fn color_emboss_authored_state_survives_project_serialization_round_trip() {
    let mut effect = instantiate_effect_node(EffectType::ColorEmboss)
        .expect("registered color emboss definition");
    for (parameter, value) in [
        ("direction", PropertyValue::Float(120.0)),
        ("relief", PropertyValue::Float(2.5)),
        ("contrast", PropertyValue::Float(150.0)),
        ("blend_with_original", PropertyValue::Float(25.0)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::ColorEmboss.property_path(parameter),
                value,
            })
            .expect("author color emboss");
    }
    let encoded = serde_json::to_string(&effect).expect("serialize color emboss");
    let restored: crate::EffectNode =
        serde_json::from_str(&encoded).expect("deserialize color emboss");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate restored color emboss");
    let grade = color_emboss_op(&graph).expect("the restored state produces a relief");
    assert_eq!(grade.direction_degrees(), 120.0);
    assert_eq!(grade.relief(), 2.5);
    assert_eq!(grade.contrast_percent(), 150.0);
    assert_eq!(grade.blend_with_original(), 0.25);
}
fn threshold_op(graph: &EffectRenderGraph) -> Option<crate::ThresholdGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Threshold { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Threshold { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

#[test]
fn threshold_defaults_compile_to_the_listed_level() {
    let effect =
        instantiate_effect_node(EffectType::Threshold).expect("registered threshold definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate default threshold");
    let grade = threshold_op(&graph).expect("threshold always quantises");
    assert_eq!(grade.level(), 0.5);
    assert_eq!(
        grade.luminance_coefficients(),
        TEST_WORKING_SPACE.luminance_coefficients()
    );
}

#[test]
fn threshold_rejects_levels_outside_the_declared_window() {
    let effect =
        instantiate_effect_node(EffectType::Threshold).expect("registered threshold definition");
    for level in [30_001.0, -30_001.0] {
        let mut effect = effect.clone();
        assert!(
            effect
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: EffectType::Threshold.property_path("level"),
                    value: PropertyValue::Float(level),
                })
                .is_err(),
            "the numeric contract rejects level {level}"
        );
    }
}

#[test]
fn threshold_quantizes_scene_linear_float_frames() {
    let effect =
        instantiate_effect_node(EffectType::Threshold).expect("registered threshold definition");
    let compiled = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile threshold");
    let input = [[0.2, 0.2, 0.2, 1.0], [0.8, 0.8, 0.8, 0.5]];
    let output = crate::apply_compiled_effect_graph_rgba_f32(emboss_view(&input), &compiled, 0)
        .expect("execute threshold");
    let pixels = output.pixels();
    assert_eq!(pixels[0], [0.0, 0.0, 0.0, 1.0]);
    assert_eq!(pixels[1], [1.0, 1.0, 1.0, 0.5]);
}

#[test]
fn threshold_reads_the_working_space_luminance() {
    let effect =
        instantiate_effect_node(EffectType::Threshold).expect("registered threshold definition");
    let compiled = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile threshold");
    let input = [[0.0, 0.8, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0]];
    let output = crate::apply_compiled_effect_graph_rgba_f32(emboss_view(&input), &compiled, 0)
        .expect("execute threshold");
    let pixels = output.pixels();
    assert_eq!(pixels[0][0], 1.0, "bright green passes the level");
    assert_eq!(pixels[1][0], 0.0, "bright blue does not");
}

#[test]
fn threshold_authored_state_survives_project_serialization_round_trip() {
    let mut effect =
        instantiate_effect_node(EffectType::Threshold).expect("registered threshold definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Threshold.property_path("level"),
            value: PropertyValue::Float(0.25),
        })
        .expect("author a level");
    let encoded = serde_json::to_string(&effect).expect("serialize threshold");
    let restored: crate::EffectNode =
        serde_json::from_str(&encoded).expect("deserialize threshold");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate restored threshold");
    assert_eq!(threshold_op(&graph).expect("threshold op").level(), 0.25);
}
fn mosaic_op(graph: &EffectRenderGraph) -> Option<crate::MosaicGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Mosaic { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Mosaic { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

#[test]
fn mosaic_defaults_compile_to_the_listed_grid() {
    let effect = instantiate_effect_node(EffectType::Mosaic).expect("registered mosaic definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate default mosaic");
    let grade = mosaic_op(&graph).expect("the default grid quantises");
    assert_eq!(grade.horizontal(), 10);
    assert_eq!(grade.vertical(), 10);
    assert!(!grade.sharp_colors());
}

#[test]
fn mosaic_authored_state_reaches_the_operation() {
    let mut effect =
        instantiate_effect_node(EffectType::Mosaic).expect("registered mosaic definition");
    for (parameter, value) in [
        ("horizontal", PropertyValue::Int(4)),
        ("vertical", PropertyValue::Int(8)),
        ("sharp_colors", PropertyValue::Bool(true)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Mosaic.property_path(parameter),
                value,
            })
            .expect("author the mosaic grid");
    }
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate authored mosaic");
    let grade = mosaic_op(&graph).expect("mosaic op");
    assert_eq!(grade.horizontal(), 4);
    assert_eq!(grade.vertical(), 8);
    assert!(grade.sharp_colors());
}

#[test]
fn mosaic_rejects_grids_outside_the_declared_window() {
    let effect = instantiate_effect_node(EffectType::Mosaic).expect("registered mosaic definition");
    for value in [0_i64, 4_001] {
        let mut effect = effect.clone();
        assert!(
            effect
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: EffectType::Mosaic.property_path("horizontal"),
                    value: PropertyValue::Int(value),
                })
                .is_err(),
            "the numeric contract rejects a {value} pixel block"
        );
    }
}

#[test]
fn mosaic_averages_blocks_on_scene_linear_float_frames() {
    let mut effect =
        instantiate_effect_node(EffectType::Mosaic).expect("registered mosaic definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Mosaic.property_path("horizontal"),
            value: PropertyValue::Int(2),
        })
        .expect("author horizontal block");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Mosaic.property_path("vertical"),
            value: PropertyValue::Int(2),
        })
        .expect("author vertical block");
    let compiled = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile mosaic");
    assert_eq!(
        compiled.execution_envelope().aggregate().roi_propagation,
        crate::EffectRoiPropagation::FullFrame
    );
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&compiled).unwrap();
    assert!(matches!(
        pipeline.stages(),
        [crate::EffectGpuStage::Spatial {
            pass: crate::EffectGpuSpatialPass::Mosaic { .. },
            ..
        }]
    ));
    let input = [[0.2, 0.2, 0.2, 1.0], [0.6, 0.6, 0.6, 1.0]];
    let output = crate::apply_compiled_effect_graph_rgba_f32(emboss_view(&input), &compiled, 0)
        .expect("execute mosaic");
    let pixels = output.pixels();
    assert!((pixels[0][0] - 0.4).abs() < 1.0e-6, "{:?}", pixels[0]);
    assert!((pixels[1][0] - 0.4).abs() < 1.0e-6, "{:?}", pixels[1]);
}

#[test]
fn mosaic_authored_state_survives_project_serialization_round_trip() {
    let mut effect =
        instantiate_effect_node(EffectType::Mosaic).expect("registered mosaic definition");
    for (parameter, value) in [
        ("horizontal", PropertyValue::Int(3)),
        ("vertical", PropertyValue::Int(5)),
        ("sharp_colors", PropertyValue::Bool(true)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Mosaic.property_path(parameter),
                value,
            })
            .expect("author the mosaic grid");
    }
    let encoded = serde_json::to_string(&effect).expect("serialize mosaic");
    let restored: crate::EffectNode = serde_json::from_str(&encoded).expect("deserialize mosaic");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate restored mosaic");
    let grade = mosaic_op(&graph).expect("mosaic op");
    assert_eq!((grade.horizontal(), grade.vertical()), (3, 5));
    assert!(grade.sharp_colors());
}
fn motion_tile_op(graph: &EffectRenderGraph) -> Option<crate::MotionTileGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::MotionTile { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::MotionTile { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

#[test]
fn motion_tile_defaults_compile_to_identity() {
    let effect =
        instantiate_effect_node(EffectType::MotionTile).expect("registered motion tile definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds motion tile graph");
    assert!(motion_tile_op(&graph).is_none());
}

#[test]
fn motion_tile_centre_alone_translates_and_lowers_as_a_full_frame_pass() {
    let mut effect = instantiate_effect_node(EffectType::MotionTile).unwrap();
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::MotionTile.property_path("center_x"),
            value: PropertyValue::Float(0.),
        })
        .unwrap();
    let graph = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE).unwrap();
    assert_eq!(
        graph.execution_envelope().aggregate().roi_propagation,
        crate::EffectRoiPropagation::FullFrame
    );
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    let [crate::EffectGpuStage::Spatial {
        pass: crate::EffectGpuSpatialPass::MotionTile { grade },
        ..
    }] = pipeline.stages()
    else {
        panic!("expected one motion tile pass")
    };
    let op = EffectRenderOp::MotionTile { grade: *grade };
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 1);
    let input = [[2., -0.25, 0., 1.], [0., 1., 0., 0.5]];
    let output =
        crate::apply_compiled_effect_graph_rgba_f32(emboss_view(&input), &graph, 0).unwrap();
    assert_eq!(output.pixels(), &[input[1], input[0]]);
}

#[test]
fn motion_tile_authored_state_reaches_the_operation() {
    let mut effect =
        instantiate_effect_node(EffectType::MotionTile).expect("registered motion tile definition");
    for (parameter, value) in [
        ("center_x", 0.0_f32),
        ("center_y", 0.5),
        ("tile_width", 50.0),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::MotionTile.property_path(parameter),
                value: PropertyValue::Float(value),
            })
            .expect("authors motion tile parameter");
    }
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::MotionTile.property_path("mirror_edges"),
            value: PropertyValue::Bool(true),
        })
        .expect("authors mirror edges");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds motion tile graph");
    let grade = motion_tile_op(&graph).expect("motion tile op");
    assert_eq!(grade.tile_width_percent(), 50.0);
    assert!(grade.mirror_edges());
    assert_eq!(grade.source_pixel(2, 0, 8, 1), (7, 0));
}

#[test]
fn motion_tile_rejects_author_values_outside_the_declared_ranges() {
    for (parameter, value) in [("tile_width", 30001.0_f32), ("horizontal_phase", 1.5)] {
        let mut effect = instantiate_effect_node(EffectType::MotionTile)
            .expect("registered motion tile definition");
        let applied = effect.apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::MotionTile.property_path(parameter),
            value: PropertyValue::Float(value),
        });
        assert!(applied.is_err(), "{parameter} must be rejected");
    }
}

#[test]
fn motion_tile_repeats_the_frame_across_the_tiled_field() {
    let grade = crate::MotionTileGrade::new([0.0, 0.5], 50.0, 100.0, 100.0, 100.0, false, 0.0, 0.0)
        .expect("tiled grade");
    let mut frame: Vec<[f32; 4]> = (0..8).map(|index| [index as f32, 0.0, 0.0, 1.0]).collect();
    assert!(crate::motion_tile_frame_f32(&mut frame, 8, 1, &grade));
    let reds: Vec<f32> = frame.iter().map(|pixel| pixel[0]).collect();
    assert_eq!(reds, vec![5.0, 7.0, 1.0, 3.0, 5.0, 7.0, 1.0, 3.0]);
}

#[test]
fn motion_tile_authored_state_survives_project_serialization_round_trip() {
    let mut effect =
        instantiate_effect_node(EffectType::MotionTile).expect("registered motion tile definition");
    for (parameter, value) in [("output_width", 200.0_f32), ("phase", 3.0_f32)] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::MotionTile.property_path(parameter),
                value: PropertyValue::Float(value),
            })
            .expect("authors motion tile parameter");
    }
    let wire = serde_json::to_string(&effect).expect("serializes");
    let restored: EffectNode = serde_json::from_str(&wire).expect("deserializes");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("builds restored motion tile graph");
    let grade = motion_tile_op(&graph).expect("motion tile op");
    assert_eq!(grade.output_width_percent(), 200.0);
    assert_eq!(grade.phase(), 3.0);
}

fn posterize_op(graph: &EffectRenderGraph) -> Option<crate::PosterizeGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Posterize { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Posterize { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

#[test]
fn posterize_defaults_compile_to_the_listed_levels() {
    let effect =
        instantiate_effect_node(EffectType::Posterize).expect("registered posterize definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate default posterize");
    assert_eq!(posterize_op(&graph).expect("posterize op").levels(), 7);
}

#[test]
fn posterize_rejects_level_counts_outside_the_declared_window() {
    let effect =
        instantiate_effect_node(EffectType::Posterize).expect("registered posterize definition");
    for levels in [1_i64, 256] {
        let mut effect = effect.clone();
        assert!(
            effect
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: EffectType::Posterize.property_path("levels"),
                    value: PropertyValue::Int(levels),
                })
                .is_err(),
            "the numeric contract rejects {levels} levels"
        );
    }
}

#[test]
fn posterize_quantises_scene_linear_float_frames() {
    let effect =
        instantiate_effect_node(EffectType::Posterize).expect("registered posterize definition");
    let compiled = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile posterize");
    let input = [[0.1, 0.5, 0.9, 1.0], [2.0, -0.5, 1.75, 0.25]];
    let output = crate::apply_compiled_effect_graph_rgba_f32(emboss_view(&input), &compiled, 0)
        .expect("execute posterize");
    let pixels = output.pixels();
    // Seven levels means six steps: 1/6, 5/6 and 11/6 are the nearest levels.
    for (index, expected) in [
        (0, [1.0 / 6.0_f32, 0.5, 5.0 / 6.0, 1.0]),
        (1, [2.0, -0.5, 11.0 / 6.0, 0.25]),
    ] {
        for channel in 0..4 {
            assert!(
                (pixels[index][channel] - expected[channel]).abs() < 1.0e-6,
                "pixel {index} channel {channel}: {:?}",
                pixels[index]
            );
        }
    }
}

#[test]
fn posterize_authored_state_survives_project_serialization_round_trip() {
    let mut effect =
        instantiate_effect_node(EffectType::Posterize).expect("registered posterize definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Posterize.property_path("levels"),
            value: PropertyValue::Int(3),
        })
        .expect("author the level count");
    let encoded = serde_json::to_string(&effect).expect("serialize posterize");
    let restored: crate::EffectNode =
        serde_json::from_str(&encoded).expect("deserialize posterize");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate restored posterize");
    assert_eq!(posterize_op(&graph).expect("posterize op").levels(), 3);
}
fn kaleidoscope_op(graph: &EffectRenderGraph) -> Option<crate::KaleidoscopeGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Kaleidoscope { grade }, .. }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::Kaleidoscope { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

#[test]
fn kaleidoscope_defaults_compile_to_the_listed_wedges() {
    let effect = instantiate_effect_node(EffectType::Kaleidoscope)
        .expect("registered kaleidoscope definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds kaleidoscope graph");
    let grade = kaleidoscope_op(&graph).expect("kaleidoscope op");
    assert_eq!(grade.center(), [128.0, 128.0]);
    assert_eq!(grade.size_percent(), 20.0);
    assert_eq!(grade.mirroring(), 6);
    assert_eq!(grade.rotation_degrees(), 0.0);
    assert!(!grade.floating_center());
}

#[test]
fn kaleidoscope_compiles_to_one_full_frame_pass_with_snapshot_budget() {
    let mut node = instantiate_effect_node(EffectType::Kaleidoscope).unwrap();
    for (key, value) in [
        ("center_x", PropertyValue::Float(1.)),
        ("center_y", PropertyValue::Float(0.5)),
        ("size", PropertyValue::Float(100.)),
        ("mirroring", PropertyValue::Int(4)),
    ] {
        node.apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Kaleidoscope.property_path(key),
            value,
        })
        .unwrap();
    }
    let graph = compile_clip_effect_graph(&[node], &[], tt(0), TEST_WORKING_SPACE).unwrap();
    assert_eq!(
        graph.execution_envelope().aggregate().roi_propagation,
        crate::EffectRoiPropagation::FullFrame
    );
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    let [crate::EffectGpuStage::Spatial {
        pass: crate::EffectGpuSpatialPass::Kaleidoscope { grade },
        ..
    }] = pipeline.stages()
    else {
        panic!("expected a kaleidoscope pass")
    };
    let op = EffectRenderOp::Kaleidoscope { grade: *grade };
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 1);
    let input = [[0., 0., 0., 1.], [2., -0.5, 1., 0.25]];
    let output =
        crate::apply_compiled_effect_graph_rgba_f32(emboss_view(&input), &graph, 0).unwrap();
    assert_eq!(output.pixels(), &[input[1]; 2]);
}

#[test]
fn kaleidoscope_authored_state_reaches_the_operation() {
    let mut effect = instantiate_effect_node(EffectType::Kaleidoscope)
        .expect("registered kaleidoscope definition");
    for (parameter, value) in [("size", 50.0_f32), ("rotation", 30.0)] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Kaleidoscope.property_path(parameter),
                value: PropertyValue::Float(value),
            })
            .expect("authors kaleidoscope parameter");
    }
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Kaleidoscope.property_path("mirroring"),
            value: PropertyValue::Int(4),
        })
        .expect("authors kaleidoscope mirroring");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds kaleidoscope graph");
    let grade = kaleidoscope_op(&graph).expect("kaleidoscope op");
    assert_eq!(grade.mirroring(), 4);
    assert_eq!(grade.size_percent(), 50.0);
    assert_eq!(grade.rotation_degrees(), 30.0);
}

#[test]
fn kaleidoscope_rejects_author_values_outside_the_declared_ranges() {
    for (parameter, value) in [
        ("size", PropertyValue::Float(0.5)),
        ("mirroring", PropertyValue::Int(10)),
    ] {
        let mut effect = instantiate_effect_node(EffectType::Kaleidoscope)
            .expect("registered kaleidoscope definition");
        let error = effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Kaleidoscope.property_path(parameter),
                value,
            })
            .expect_err("rejects out of range kaleidoscope parameter");
        assert!(
            format!("{error}").contains(parameter),
            "unexpected error: {error}"
        );
    }
}

#[test]
fn kaleidoscope_authored_state_survives_project_serialization_round_trip() {
    let mut effect = instantiate_effect_node(EffectType::Kaleidoscope)
        .expect("registered kaleidoscope definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Kaleidoscope.property_path("mirroring"),
            value: PropertyValue::Int(3),
        })
        .expect("authors kaleidoscope mirroring");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Kaleidoscope.property_path("size"),
            value: PropertyValue::Float(75.0),
        })
        .expect("authors kaleidoscope size");
    let wire = serde_json::to_string(&effect).expect("serializes kaleidoscope effect");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restores kaleidoscope effect");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("builds restored kaleidoscope graph");
    let grade = kaleidoscope_op(&graph).expect("kaleidoscope op");
    assert_eq!(grade.mirroring(), 3);
    assert_eq!(grade.size_percent(), 75.0);
}
fn bevel_op(graph: &EffectRenderGraph) -> Option<crate::BevelGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Bevel { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Bevel { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

#[test]
fn bevel_defaults_compile_to_the_listed_light() {
    let effect = instantiate_effect_node(EffectType::Bevel).expect("registered bevel definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds bevel graph");
    let grade = bevel_op(&graph).expect("bevel op");
    assert_eq!(grade.thickness(), 2.0);
    assert_eq!(grade.angle_degrees(), -60.0);
    assert_eq!(grade.light_color(), [1.0, 1.0, 1.0]);
    assert_eq!(grade.intensity(), 0.4);
}

#[test]
fn bevel_lowers_with_a_one_pixel_halo_and_shades_only_covered_edges() {
    let effect = instantiate_effect_node(EffectType::Bevel).unwrap();
    let graph = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE).unwrap();
    assert_eq!(
        graph.execution_envelope().aggregate().roi_propagation,
        crate::EffectRoiPropagation::Expand { horizontal_pixels: 1, vertical_pixels: 1 }
    );
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    let [crate::EffectGpuStage::Spatial { pass, .. }] = pipeline.stages() else {
        panic!("expected a single bevel pass")
    };
    let crate::EffectGpuSpatialPass::Bevel { grade } = pass else {
        panic!("unexpected pass {pass:?}")
    };
    assert_eq!((pass.horizontal_halo(), pass.vertical_halo()), (1, 1));
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&EffectRenderOp::Bevel { grade: *grade }),
        0
    );
    let input = [[1., 2., 3., 0.], [2., -0.2, 0., 1.], [2., -0.2, 0., 1.]];
    let output =
        crate::apply_compiled_effect_graph_rgba_f32(emboss_view(&input), &graph, 0).unwrap();
    assert_eq!(output.pixels()[0], [0.; 4]);
    assert!(output.pixels()[1][0] > 2.);
    assert_eq!(output.pixels()[1][3], 1.);
    assert_eq!(output.pixels()[2], input[2]);
}

#[test]
fn bevel_zero_strength_or_thickness_bypasses_the_coverage_cleanup() {
    for parameter in ["thickness", "intensity"] {
        let mut effect = instantiate_effect_node(EffectType::Bevel).unwrap();
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Bevel.property_path(parameter),
                value: PropertyValue::Float(0.),
            })
            .unwrap();
        let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE).unwrap();
        assert!(bevel_op(&graph).is_none());
    }
}

#[test]
fn bevel_authored_state_reaches_the_operation() {
    let mut effect =
        instantiate_effect_node(EffectType::Bevel).expect("registered bevel definition");
    for (parameter, value) in [("thickness", 8.0_f32), ("angle", 45.0), ("intensity", 0.9)] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Bevel.property_path(parameter),
                value: PropertyValue::Float(value),
            })
            .expect("authors bevel parameter");
    }
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Bevel.property_path("light_color"),
            value: PropertyValue::Color(Color { r: 1.0, g: 0.5, b: 0.25, a: 1.0 }),
        })
        .expect("authors bevel colour");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds bevel graph");
    let grade = bevel_op(&graph).expect("bevel op");
    assert_eq!(grade.thickness(), 8.0);
    assert_eq!(grade.angle_degrees(), 45.0);
    assert_eq!(grade.intensity(), 0.9);
    assert_eq!(grade.light_color(), [1.0, 0.5, 0.25]);
}

#[test]
fn bevel_rejects_author_values_outside_the_declared_ranges() {
    for (parameter, value) in [
        ("thickness", PropertyValue::Float(201.0)),
        ("intensity", PropertyValue::Float(1.5)),
    ] {
        let mut effect =
            instantiate_effect_node(EffectType::Bevel).expect("registered bevel definition");
        let error = effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Bevel.property_path(parameter),
                value,
            })
            .expect_err("rejects out of range bevel parameter");
        assert!(
            format!("{error}").contains(parameter),
            "unexpected error: {error}"
        );
    }
}

#[test]
fn bevel_authored_state_survives_project_serialization_round_trip() {
    let mut effect =
        instantiate_effect_node(EffectType::Bevel).expect("registered bevel definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Bevel.property_path("thickness"),
            value: PropertyValue::Float(12.0),
        })
        .expect("authors bevel thickness");
    let wire = serde_json::to_string(&effect).expect("serializes bevel effect");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restores bevel effect");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("builds restored bevel graph");
    let grade = bevel_op(&graph).expect("bevel op");
    assert_eq!(grade.thickness(), 12.0);
}
fn scatter_op(graph: &EffectRenderGraph) -> Option<crate::ScatterGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Scatter { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Scatter { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

#[test]
fn scatter_defaults_compile_to_identity() {
    let effect =
        instantiate_effect_node(EffectType::Scatter).expect("registered scatter definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds scatter graph");
    assert!(scatter_op(&graph).is_none());
}

#[test]
fn scatter_composites_over_hidden_colour_and_lowers_with_the_authored_halo() {
    let mut node = instantiate_effect_node(EffectType::Scatter).unwrap();
    node.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: EffectType::Scatter.property_path("amount"),
        value: PropertyValue::Float(2.),
    })
    .unwrap();
    let graph = compile_clip_effect_graph(&[node], &[], tt(0), TEST_WORKING_SPACE).unwrap();
    assert_eq!(
        graph.execution_envelope().aggregate().roi_propagation,
        crate::EffectRoiPropagation::FullFrame
    );
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    let [crate::EffectGpuStage::Spatial { pass, .. }] = pipeline.stages() else {
        panic!("expected a single pass")
    };
    let crate::EffectGpuSpatialPass::Scatter { grade } = pass else {
        panic!("expected scatter")
    };
    assert_eq!((pass.horizontal_halo(), pass.vertical_halo()), (2, 2));
    let op = EffectRenderOp::Scatter { grade: *grade };
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 1);
    let mut input = [[0., 1., 0., 0.]; 5];
    input[3] = [2., 0., -0.5, 0.5];
    let output =
        crate::apply_compiled_effect_graph_rgba_f32(emboss_view(&input), &graph, 0).unwrap();
    // The first copy at (4, 0) samples floor(-0.615, 0.788) relative to its origin.
    assert_eq!(output.pixels()[4], input[3]);
}

#[test]
fn scatter_authored_state_reaches_the_operation() {
    let mut effect =
        instantiate_effect_node(EffectType::Scatter).expect("registered scatter definition");
    for (parameter, value) in [("amount", 12.0_f32), ("randomness", 0.5)] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Scatter.property_path(parameter),
                value: PropertyValue::Float(value),
            })
            .expect("authors scatter parameter");
    }
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Scatter.property_path("copies"),
            value: PropertyValue::Int(2),
        })
        .expect("authors scatter copies");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds scatter graph");
    let grade = scatter_op(&graph).expect("scatter op");
    assert_eq!(grade.amount_pixels(), 12.0);
    assert_eq!(grade.copies(), 2);
    assert_eq!(grade.randomness(), 0.5);
}

#[test]
fn scatter_rejects_author_values_outside_the_declared_ranges() {
    for (parameter, value) in [
        ("amount", PropertyValue::Float(1001.0)),
        ("copies", PropertyValue::Int(4)),
        ("randomness", PropertyValue::Float(1.5)),
    ] {
        let mut effect =
            instantiate_effect_node(EffectType::Scatter).expect("registered scatter definition");
        let error = effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Scatter.property_path(parameter),
                value,
            })
            .expect_err("rejects out of range scatter parameter");
        assert!(
            format!("{error}").contains(parameter),
            "unexpected error: {error}"
        );
    }
}

#[test]
fn scatter_authored_state_survives_project_serialization_round_trip() {
    let mut effect =
        instantiate_effect_node(EffectType::Scatter).expect("registered scatter definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Scatter.property_path("amount"),
            value: PropertyValue::Float(30.0),
        })
        .expect("authors scatter amount");
    let wire = serde_json::to_string(&effect).expect("serializes scatter effect");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restores scatter effect");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("builds restored scatter graph");
    let grade = scatter_op(&graph).expect("scatter op");
    assert_eq!(grade.amount_pixels(), 30.0);
}

fn brush_strokes_op(graph: &EffectRenderGraph) -> Option<crate::BrushStrokesGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::BrushStrokes { grade }, .. }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::BrushStrokes { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

#[test]
fn brush_strokes_defaults_reach_the_operation() {
    let effect = instantiate_effect_node(EffectType::BrushStrokes)
        .expect("registered brush strokes definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds brush strokes graph");
    let grade = brush_strokes_op(&graph).expect("brush strokes op");
    assert_eq!(grade.angle_degrees(), 135.0);
    assert_eq!(grade.size(), 2.0);
    assert_eq!(grade.length(), 5.0);
    assert_eq!(grade.density(), 1.0);
    assert_eq!(grade.randomness(), 1.0);
    assert_eq!(grade.surface(), 1);
    assert_eq!(grade.blend_with_original(), 0.0);
}

#[test]
fn brush_strokes_graph_blends_in_coverage_space_and_budgets_the_snapshot() {
    let mut effect = instantiate_effect_node(EffectType::BrushStrokes).unwrap();
    for (parameter, value) in [
        ("angle", 0.),
        ("length", 2.),
        ("randomness", 0.),
        ("blend_with_original", 0.5),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::BrushStrokes.property_path(parameter),
                value: PropertyValue::Float(value),
            })
            .unwrap();
    }
    let graph = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE).unwrap();
    assert_eq!(
        graph.execution_envelope().aggregate().roi_propagation,
        crate::EffectRoiPropagation::FullFrame
    );
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    let [crate::EffectGpuStage::Spatial { pass, .. }] = pipeline.stages() else {
        panic!("expected one brush pass")
    };
    let crate::EffectGpuSpatialPass::BrushStrokes { grade } = pass else {
        panic!("unexpected pass {pass:?}")
    };
    assert_eq!((pass.horizontal_halo(), pass.vertical_halo()), (1, 0));
    let op = EffectRenderOp::BrushStrokes { grade: *grade };
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 1);
    let input = [[2., 0., -0.125, 0.5], [0., 1., 0., 0.], [0., 0., 1., 0.]];
    let output =
        crate::apply_compiled_effect_graph_rgba_f32(emboss_view(&input), &graph, 0).unwrap();
    assert_eq!(output.pixels()[1], [2., 0., -0.125, 0.125]);
    assert_eq!(output.pixels()[2], [0.; 4]);
}

#[test]
fn brush_strokes_authored_state_reaches_the_operation() {
    let mut effect = instantiate_effect_node(EffectType::BrushStrokes)
        .expect("registered brush strokes definition");
    for (parameter, value) in [
        ("angle", 30.0_f32),
        ("size", 4.0),
        ("length", 24.0),
        ("density", 1.5),
        ("randomness", 0.25),
        ("blend_with_original", 0.5),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::BrushStrokes.property_path(parameter),
                value: PropertyValue::Float(value),
            })
            .expect("authors brush strokes parameter");
    }
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::BrushStrokes.property_path("surface"),
            value: PropertyValue::Int(3),
        })
        .expect("authors brush strokes surface");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds brush strokes graph");
    let grade = brush_strokes_op(&graph).expect("brush strokes op");
    assert_eq!(grade.angle_degrees(), 30.0);
    assert_eq!(grade.size(), 4.0);
    assert_eq!(grade.length(), 24.0);
    assert_eq!(grade.density(), 1.5);
    assert_eq!(grade.randomness(), 0.25);
    assert_eq!(grade.surface(), 3);
    assert_eq!(grade.blend_with_original(), 0.5);
}

#[test]
fn brush_strokes_full_original_blend_compiles_to_identity() {
    let mut effect = instantiate_effect_node(EffectType::BrushStrokes)
        .expect("registered brush strokes definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::BrushStrokes.property_path("blend_with_original"),
            value: PropertyValue::Float(1.0),
        })
        .expect("authors brush strokes blend");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds brush strokes graph");
    assert!(brush_strokes_op(&graph).is_none());
}

#[test]
fn brush_strokes_reject_author_values_outside_the_declared_ranges() {
    for (parameter, value) in [
        ("size", PropertyValue::Float(6.0)),
        ("length", PropertyValue::Float(41.0)),
        ("density", PropertyValue::Float(2.5)),
        ("blend_with_original", PropertyValue::Float(1.5)),
    ] {
        let mut effect = instantiate_effect_node(EffectType::BrushStrokes)
            .expect("registered brush strokes definition");
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::BrushStrokes.property_path(parameter),
                value,
            })
            .expect_err("rejects out of range brush strokes parameter");
    }
    for value in [0, 5] {
        let mut effect = instantiate_effect_node(EffectType::BrushStrokes)
            .expect("registered brush strokes definition");
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::BrushStrokes.property_path("surface"),
                value: PropertyValue::Int(value),
            })
            .expect_err("rejects out of range brush strokes surface");
    }
}

#[test]
fn brush_strokes_authored_state_survives_project_serialization_round_trip() {
    let mut effect = instantiate_effect_node(EffectType::BrushStrokes)
        .expect("registered brush strokes definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::BrushStrokes.property_path("length"),
            value: PropertyValue::Float(18.0),
        })
        .expect("authors brush strokes length");
    let wire = serde_json::to_string(&effect).expect("serializes brush strokes effect");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restores brush strokes effect");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("builds restored brush strokes graph");
    let grade = brush_strokes_op(&graph).expect("brush strokes op");
    assert_eq!(grade.length(), 18.0);
}

fn tint_op(graph: &EffectRenderGraph) -> Option<crate::TintGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Tint { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Tint { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_tint(parameter: &str, value: PropertyValue) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::Tint).expect("registered tint definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Tint.property_path(parameter),
            value,
        })
        .expect("authors tint parameter");
    effect
}

#[test]
fn tint_defaults_reach_the_operation() {
    // The declared defaults are the neutral duotone: black stays black and
    // white stays white, so a 100% amount renders a luminance monochrome.
    let effect = instantiate_effect_node(EffectType::Tint).expect("registered tint definition");
    let graph =
        build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE).expect("builds tint graph");
    let grade = tint_op(&graph).expect("tint op");
    assert_eq!(grade.black(), [0.0, 0.0, 0.0]);
    assert_eq!(grade.white(), [1.0, 1.0, 1.0]);
    assert_eq!(grade.amount(), 1.0);
}

#[test]
fn tint_authored_state_reaches_the_operation() {
    let mut effect = author_tint(
        "map_black",
        PropertyValue::Color(Color { r: 0.1, g: 0.05, b: 0.3, a: 1.0 }),
    );
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Tint.property_path("map_white"),
            value: PropertyValue::Color(Color { r: 0.9, g: 0.9, b: 0.8, a: 1.0 }),
        })
        .expect("authors tint white target");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Tint.property_path("amount"),
            value: PropertyValue::Float(60.0),
        })
        .expect("authors tint amount");
    let graph =
        build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE).expect("builds tint graph");
    let grade = tint_op(&graph).expect("tint op");
    assert_eq!(grade.black(), [0.1, 0.05, 0.3]);
    assert_eq!(grade.white(), [0.9, 0.9, 0.8]);
    assert_eq!(grade.amount(), 0.6);
}

#[test]
fn tint_zero_amount_compiles_to_identity() {
    let mut effect = author_tint(
        "map_black",
        PropertyValue::Color(Color { r: 0.2, g: 0.4, b: 0.1, a: 1.0 }),
    );
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Tint.property_path("amount"),
            value: PropertyValue::Float(0.0),
        })
        .expect("authors tint amount");
    let graph =
        build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE).expect("builds tint graph");
    assert!(tint_op(&graph).is_none());
}

#[test]
fn tint_rejects_author_values_outside_the_declared_ranges() {
    for value in [PropertyValue::Float(-1.0), PropertyValue::Float(101.0)] {
        let mut effect =
            instantiate_effect_node(EffectType::Tint).expect("registered tint definition");
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Tint.property_path("amount"),
                value,
            })
            .expect_err("rejects out of range tint amount");
    }
}

#[test]
fn tint_authored_state_survives_project_serialization_round_trip() {
    let mut effect = author_tint(
        "map_white",
        PropertyValue::Color(Color { r: 0.7, g: 0.2, b: 0.1, a: 1.0 }),
    );
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Tint.property_path("amount"),
            value: PropertyValue::Float(35.0),
        })
        .expect("authors tint amount");
    let wire = serde_json::to_string(&effect).expect("serializes tint effect");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restores tint effect");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("builds restored tint graph");
    let grade = tint_op(&graph).expect("tint op");
    assert_eq!(grade.white(), [0.7, 0.2, 0.1]);
    assert_eq!(grade.amount(), 0.35);
}

fn vibrance_op(graph: &EffectRenderGraph) -> Option<crate::VibranceGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Vibrance { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Vibrance { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_vibrance(parameter: &str, value: PropertyValue) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Vibrance).expect("registered vibrance definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Vibrance.property_path(parameter),
            value,
        })
        .expect("authors vibrance parameter");
    effect
}

#[test]
fn vibrance_defaults_compile_to_identity() {
    // Both controls default to zero, so the effect is a no-op and must not
    // reach the render graph at all.
    let effect =
        instantiate_effect_node(EffectType::Vibrance).expect("registered vibrance definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds vibrance graph");
    assert!(vibrance_op(&graph).is_none());
}

#[test]
fn vibrance_authored_state_reaches_the_operation() {
    let mut effect = author_vibrance("vibrance", PropertyValue::Float(55.0));
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Vibrance.property_path("saturation"),
            value: PropertyValue::Float(-20.0),
        })
        .expect("authors vibrance saturation");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds vibrance graph");
    let grade = vibrance_op(&graph).expect("vibrance op");
    assert_eq!(grade.vibrance(), 0.55);
    assert_eq!(grade.saturation(), -0.2);
}

#[test]
fn vibrance_rejects_author_values_outside_the_declared_ranges() {
    for parameter in ["vibrance", "saturation"] {
        for value in [PropertyValue::Float(-101.0), PropertyValue::Float(101.0)] {
            let effect =
                instantiate_effect_node(EffectType::Vibrance).expect("vibrance definition");
            let mut effect = effect;
            effect
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: EffectType::Vibrance.property_path(parameter),
                    value,
                })
                .expect_err("rejects out of range vibrance parameter");
        }
    }
}

#[test]
fn vibrance_scale_keeps_luminance_and_stays_positive() {
    let grade =
        crate::VibranceGrade::for_space(1.0, -1.0, TEST_WORKING_SPACE).expect("valid vibrance");
    // The combined scale can reach zero (all vibrance and saturation
    // removed) but never crosses it, so no colour can invert its hue.
    for rgb in [[0.9_f32, 0.1, 0.05], [0.2, 0.6, 0.1], [1.5, -0.2, 0.3]] {
        let out = grade.apply_rgb(rgb);
        let luma = |value: [f32; 3]| {
            let coefficients = grade.luminance_coefficients();
            value[0] * coefficients[0] + value[1] * coefficients[1] + value[2] * coefficients[2]
        };
        assert!((luma(out) - luma(rgb)).abs() <= 1.0e-5);
    }
}

#[test]
fn vibrance_authored_state_survives_project_serialization_round_trip() {
    let effect = author_vibrance("vibrance", PropertyValue::Float(-40.0));
    let wire = serde_json::to_string(&effect).expect("serializes vibrance effect");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restores vibrance effect");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("builds restored vibrance graph");
    let grade = vibrance_op(&graph).expect("vibrance op");
    assert_eq!(grade.vibrance(), -0.4);
}

fn tritone_op(graph: &EffectRenderGraph) -> Option<crate::TritoneGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Tritone { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Tritone { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_tritone(parameter: &str, value: PropertyValue) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Tritone).expect("registered tritone definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Tritone.property_path(parameter),
            value,
        })
        .expect("authors tritone parameter");
    effect
}

#[test]
fn tritone_defaults_reach_the_operation() {
    // The declared defaults are the neutral ramp: black stays black, mid grey
    // picks up the sepia midtone and white stays white, fully replacing the
    // source because the blend with the original starts at zero.
    let effect =
        instantiate_effect_node(EffectType::Tritone).expect("registered tritone definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds tritone graph");
    let grade = tritone_op(&graph).expect("tritone op");
    assert_eq!(grade.highlights(), [1.0, 1.0, 1.0]);
    assert_eq!(grade.midtones(), [0.5, 0.39, 0.27]);
    assert_eq!(grade.shadows(), [0.0, 0.0, 0.0]);
    assert_eq!(grade.blend_with_original(), 0.0);
    assert!(!grade.is_identity());
}

#[test]
fn tritone_authored_state_reaches_the_operation() {
    let mut effect = author_tritone(
        "shadows",
        PropertyValue::Color(Color { r: 0.05, g: 0.1, b: 0.3, a: 1.0 }),
    );
    for (parameter, value) in [
        (
            "highlights",
            PropertyValue::Color(Color { r: 1.0, g: 0.95, b: 0.8, a: 1.0 }),
        ),
        ("blend_with_original", PropertyValue::Float(40.0)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Tritone.property_path(parameter),
                value,
            })
            .expect("authors tritone parameter");
    }
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds tritone graph");
    let grade = tritone_op(&graph).expect("tritone op");
    assert_eq!(grade.shadows(), [0.05, 0.1, 0.3]);
    assert_eq!(grade.highlights(), [1.0, 0.95, 0.8]);
    assert!((grade.blend_with_original() - 0.4).abs() < 1e-6);
}

#[test]
fn tritone_full_blend_compiles_to_identity() {
    let effect = author_tritone("blend_with_original", PropertyValue::Float(100.0));
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds tritone graph");
    assert!(tritone_op(&graph).is_none());
}

#[test]
fn tritone_rejects_author_values_outside_the_declared_ranges() {
    for value in [PropertyValue::Float(-1.0), PropertyValue::Float(101.0)] {
        let mut effect =
            instantiate_effect_node(EffectType::Tritone).expect("registered tritone definition");
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Tritone.property_path("blend_with_original"),
                value,
            })
            .expect_err("rejects out of range tritone blend");
    }
}

#[test]
fn tritone_authored_state_survives_project_serialization_round_trip() {
    let effect = author_tritone(
        "midtones",
        PropertyValue::Color(Color { r: 0.2, g: 0.5, b: 0.1, a: 1.0 }),
    );
    let wire = serde_json::to_string(&effect).expect("serializes tritone effect");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restores tritone effect");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("builds restored tritone graph");
    let grade = tritone_op(&graph).expect("tritone op");
    assert_eq!(grade.midtones(), [0.2, 0.5, 0.1]);
}

fn noise_op(graph: &EffectRenderGraph) -> Option<crate::NoiseGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Noise { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_noise(parameter: &str, value: PropertyValue) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Noise).expect("registered noise definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Noise.property_path(parameter),
            value,
        })
        .expect("authors noise parameter");
    effect
}

fn author_noise_more(mut effect: EffectNode, parameter: &str, value: PropertyValue) -> EffectNode {
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Noise.property_path(parameter),
            value,
        })
        .expect("authors noise parameter");
    effect
}

#[test]
fn noise_defaults_compile_to_identity() {
    // The list declares a zero default amount, so a fresh effect must not
    // add a render node at all.
    let effect = instantiate_effect_node(EffectType::Noise).expect("registered noise definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds noise graph");
    assert!(noise_op(&graph).is_none());
}

#[test]
fn noise_authored_state_reaches_the_operation() {
    let effect = author_noise("amount", PropertyValue::Float(60.0));
    let effect = author_noise_more(effect, "noise_type", PropertyValue::Enum("hls".to_owned()));
    let effect = author_noise_more(effect, "clip", PropertyValue::Int(0));
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds noise graph");
    let grade = noise_op(&graph).expect("noise op");
    assert!((grade.amount() - 0.6).abs() < 1.0e-6);
    assert_eq!(grade.noise_type(), crate::NoiseType::Hls);
    assert!(!grade.clips_output());
}

#[test]
fn noise_zero_amount_compiles_to_identity() {
    let effect = author_noise("amount", PropertyValue::Float(0.0));
    let effect = author_noise_more(effect, "noise_type", PropertyValue::Enum("rgb".to_owned()));
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds noise graph");
    assert!(noise_op(&graph).is_none());
}

#[test]
fn noise_rejects_author_values_outside_the_declared_ranges() {
    for value in [101.0_f32, -1.0] {
        let mut effect =
            instantiate_effect_node(EffectType::Noise).expect("registered noise definition");
        let _error = effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Noise.property_path("amount"),
                value: PropertyValue::Float(value),
            })
            .expect_err("rejects an out-of-range noise amount");
    }
}

#[test]
fn noise_authored_state_survives_project_serialization_round_trip() {
    let effect = author_noise("amount", PropertyValue::Float(35.0));
    let effect = author_noise_more(effect, "noise_type", PropertyValue::Enum("hls".to_owned()));
    let wire = serde_json::to_string(&effect).expect("serializes noise effect");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restores noise effect");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("builds restored noise graph");
    let grade = noise_op(&graph).expect("noise op");
    assert!((grade.amount() - 0.35).abs() < 1.0e-6);
    assert_eq!(grade.noise_type(), crate::NoiseType::Hls);
}
fn spherize_op(graph: &EffectRenderGraph) -> Option<crate::SpherizeGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Spherize { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_spherize(parameter: &str, value: PropertyValue) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Spherize).expect("registered spherize definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Spherize.property_path(parameter),
            value,
        })
        .expect("authors spherize parameter");
    effect
}

fn author_spherize_more(
    mut effect: EffectNode,
    parameter: &str,
    value: PropertyValue,
) -> EffectNode {
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Spherize.property_path(parameter),
            value,
        })
        .expect("authors spherize parameter");
    effect
}

#[test]
fn spherize_defaults_compile_to_identity() {
    let effect =
        instantiate_effect_node(EffectType::Spherize).expect("registered spherize definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds spherize graph");
    assert!(spherize_op(&graph).is_none());
}

#[test]
fn spherize_authored_state_reaches_the_operation() {
    let effect = author_spherize("radius", PropertyValue::Float(12.5));
    let effect = author_spherize_more(effect, "centre_x", PropertyValue::Float(40.0));
    let effect = author_spherize_more(effect, "centre_y", PropertyValue::Float(70.0));
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds spherize graph");
    let grade = spherize_op(&graph).expect("spherize op");
    assert!((grade.radius_pixels() - 12.5).abs() < 1.0e-5);
    assert_eq!(grade.centre(), [40.0, 70.0]);
}

#[test]
fn spherize_zero_radius_compiles_to_identity() {
    let effect = author_spherize("radius", PropertyValue::Float(0.0));
    let effect = author_spherize_more(effect, "centre_x", PropertyValue::Float(4.0));
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds spherize graph");
    assert!(spherize_op(&graph).is_none());
}

#[test]
fn spherize_rejects_author_values_outside_the_declared_ranges() {
    for value in [2_501.0_f32, -1.0] {
        let mut effect =
            instantiate_effect_node(EffectType::Spherize).expect("registered spherize definition");
        let _error = effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Spherize.property_path("radius"),
                value: PropertyValue::Float(value),
            })
            .expect_err("rejects an out-of-range spherize radius");
    }
}

#[test]
fn spherize_authored_state_survives_project_serialization_round_trip() {
    let effect = author_spherize("radius", PropertyValue::Float(88.0));
    let effect = author_spherize_more(effect, "centre_y", PropertyValue::Float(-16.0));
    let wire = serde_json::to_string(&effect).expect("serializes spherize effect");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restores spherize effect");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("builds restored spherize graph");
    let grade = spherize_op(&graph).expect("spherize op");
    assert!((grade.radius_pixels() - 88.0).abs() < 1.0e-5);
    assert_eq!(grade.centre()[1], -16.0);
}

fn vr_rotate_sphere_op(graph: &EffectRenderGraph) -> Option<crate::VrRotateSphereGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::VrRotateSphere { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_vr_rotate_sphere(parameter: &str, value: PropertyValue) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::VrRotateSphere)
        .expect("registered vr rotate sphere definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::VrRotateSphere.property_path(parameter),
            value,
        })
        .expect("authors vr rotate sphere parameter");
    effect
}

fn vr_rotate_sphere_grade() -> crate::VrRotateSphereGrade {
    crate::VrRotateSphereGrade::new(
        360.0,
        180.0,
        10.0,
        20.0,
        30.0,
        crate::VrFrameLayout::Monoscopic,
        false,
    )
    .expect("valid vr rotate sphere grade")
}

#[test]
fn vr_rotate_sphere_default_graph_has_no_node() {
    let effect = instantiate_effect_node(EffectType::VrRotateSphere)
        .expect("registered vr rotate sphere definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds vr rotate sphere graph");
    assert!(vr_rotate_sphere_op(&graph).is_none());
}

#[test]
fn a_nonzero_tilt_appends_exactly_one_node() {
    let identity = instantiate_effect_node(EffectType::VrRotateSphere)
        .expect("registered vr rotate sphere definition");
    let identity_graph = build_effect_render_graph(&[identity], tt(0), TEST_WORKING_SPACE)
        .expect("builds identity vr rotate sphere graph");
    let effect = author_vr_rotate_sphere("tilt_x", PropertyValue::Float(10.0));
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds tilted vr rotate sphere graph");
    assert_eq!(graph.nodes.len(), identity_graph.nodes.len() + 1);
    let grade = vr_rotate_sphere_op(&graph).expect("vr rotate sphere op");
    assert_eq!(grade.tilt_x_degrees(), 10.0);
    assert_eq!(grade.pan_y_degrees(), 0.0);
    assert_eq!(grade.roll_z_degrees(), 0.0);
}

#[test]
fn the_shape_tag_is_100_and_the_hash_tag_is_99() {
    // The design's numbers are stale: DST-15 already owns hash 99 and shape
    // 100, so VR rotate sphere lands on hash 100 and shape 101.
    let grade = vr_rotate_sphere_grade();
    let op = EffectRenderOp::VrRotateSphere { grade };
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        101
    );
    let mut actual = std::collections::hash_map::DefaultHasher::new();
    op.hash_signature(&mut actual);
    let mut expected = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(&100u8, &mut expected);
    let (params, extra, aces, extra1) = grade.gpu_controls();
    for value in params.into_iter().chain(extra).chain(aces).chain(extra1) {
        std::hash::Hash::hash(&value.to_bits(), &mut expected);
    }
    assert_eq!(
        std::hash::Hasher::finish(&actual),
        std::hash::Hasher::finish(&expected)
    );
}

#[test]
fn render_op_requirements_reports_full_frame_and_both_modes() {
    let op = EffectRenderOp::VrRotateSphere { grade: vr_rotate_sphere_grade() };
    let requirements = crate::graph::render_op_requirements(&op);
    assert!(requirements.execution_modes.contains(
        crate::EffectProcessingBackend::Cpu,
        crate::EffectWorkingPrecision::Float32,
    ));
    assert!(requirements.execution_modes.contains(
        crate::EffectProcessingBackend::Gpu,
        crate::EffectWorkingPrecision::Float32,
    ));
    assert!(!requirements.execution_modes.contains(
        crate::EffectProcessingBackend::Cpu,
        crate::EffectWorkingPrecision::NormalizedU8,
    ));
    assert!(!requirements.execution_modes.contains(
        crate::EffectProcessingBackend::Gpu,
        crate::EffectWorkingPrecision::NormalizedU8,
    ));
    assert_eq!(
        requirements.roi_from_effect_input,
        crate::EffectRoiPropagation::FullFrame
    );
}

#[test]
fn toggling_auto_vr_leaves_the_graph_bit_identical() {
    let off = author_vr_rotate_sphere("auto_vr", PropertyValue::Bool(false));
    let on = author_vr_rotate_sphere("auto_vr", PropertyValue::Bool(true));
    let off_graph = build_effect_render_graph(&[off], tt(0), TEST_WORKING_SPACE)
        .expect("builds auto vr off graph");
    let on_graph = build_effect_render_graph(&[on], tt(0), TEST_WORKING_SPACE)
        .expect("builds auto vr on graph");
    assert_eq!(format!("{off_graph:?}"), format!("{on_graph:?}"));
    assert!(vr_rotate_sphere_op(&off_graph).is_none());
    assert!(vr_rotate_sphere_op(&on_graph).is_none());
}

fn vr_sphere_to_plane_op(graph: &EffectRenderGraph) -> Option<crate::VrSphereToPlaneGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::VrSphereToPlane { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_vr_sphere_to_plane(parameter: &str, value: PropertyValue) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::VrSphereToPlane)
        .expect("registered vr sphere to plane definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::VrSphereToPlane.property_path(parameter),
            value,
        })
        .expect("authors vr sphere to plane parameter");
    effect
}

fn author_vr_sphere_to_plane_more(
    mut effect: EffectNode,
    parameter: &str,
    value: PropertyValue,
) -> EffectNode {
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::VrSphereToPlane.property_path(parameter),
            value,
        })
        .expect("authors vr sphere to plane parameter");
    effect
}

fn vr_sphere_to_plane_grade() -> crate::VrSphereToPlaneGrade {
    crate::VrSphereToPlaneGrade::new(120.0, 10.0, 20.0, 30.0, false)
        .expect("valid vr sphere to plane grade")
}

#[test]
fn vr_sphere_to_plane_default_graph_appends_one_node() {
    // Every perspective projection has a lens, so the default view is not
    // the identity and the pass must still run.
    let effect = instantiate_effect_node(EffectType::VrSphereToPlane)
        .expect("registered vr sphere to plane definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds vr sphere to plane graph");
    assert_eq!(
        graph
            .nodes
            .iter()
            .filter(|node| matches!(
                node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::VrSphereToPlane { .. }, .. }
            ))
            .count(),
        1,
        "the default view must still append the projection pass"
    );
    let grade = vr_sphere_to_plane_op(&graph).expect("vr sphere to plane op");
    assert_eq!(grade.horizontal_fov_degrees(), 90.0);
    assert_eq!(grade.projection_tilt_x_degrees(), 0.0);
    assert_eq!(grade.projection_tilt_y_degrees(), 0.0);
    assert_eq!(grade.projection_tilt_z_degrees(), 0.0);
    assert!(!grade.invert());
}

#[test]
fn vr_sphere_to_plane_authored_state_reaches_the_operation() {
    let effect = author_vr_sphere_to_plane("horizontal_fov", PropertyValue::Float(120.0));
    let effect =
        author_vr_sphere_to_plane_more(effect, "projection_tilt_x", PropertyValue::Float(10.0));
    let effect =
        author_vr_sphere_to_plane_more(effect, "projection_tilt_y", PropertyValue::Float(-5.0));
    let effect =
        author_vr_sphere_to_plane_more(effect, "projection_tilt_z", PropertyValue::Float(90.0));
    let effect = author_vr_sphere_to_plane_more(effect, "invert", PropertyValue::Bool(true));
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds vr sphere to plane graph");
    let grade = vr_sphere_to_plane_op(&graph).expect("vr sphere to plane op");
    assert_eq!(grade.horizontal_fov_degrees(), 120.0);
    assert_eq!(grade.projection_tilt_x_degrees(), 10.0);
    assert_eq!(grade.projection_tilt_y_degrees(), -5.0);
    assert_eq!(grade.projection_tilt_z_degrees(), 90.0);
    assert!(grade.invert());
}

#[test]
fn the_vr_sphere_to_plane_shape_tag_is_102_and_the_hash_tag_is_101() {
    // VR rotate sphere owns hash 100 / shape 101, so the next pass lands on
    // hash 101 / shape 102.
    let grade = vr_sphere_to_plane_grade();
    let op = EffectRenderOp::VrSphereToPlane { grade };
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        102
    );
    let mut actual = std::collections::hash_map::DefaultHasher::new();
    op.hash_signature(&mut actual);
    let mut expected = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(&101u8, &mut expected);
    let (params, extra, aces, extra1) = grade.gpu_controls();
    for value in params.into_iter().chain(extra).chain(aces).chain(extra1) {
        std::hash::Hash::hash(&value.to_bits(), &mut expected);
    }
    assert_eq!(
        std::hash::Hasher::finish(&actual),
        std::hash::Hasher::finish(&expected)
    );
}

#[test]
fn vr_sphere_to_plane_requirements_report_full_frame_and_both_modes() {
    let op = EffectRenderOp::VrSphereToPlane { grade: vr_sphere_to_plane_grade() };
    let requirements = crate::graph::render_op_requirements(&op);
    assert!(requirements.execution_modes.contains(
        crate::EffectProcessingBackend::Cpu,
        crate::EffectWorkingPrecision::Float32,
    ));
    assert!(requirements.execution_modes.contains(
        crate::EffectProcessingBackend::Gpu,
        crate::EffectWorkingPrecision::Float32,
    ));
    assert!(!requirements.execution_modes.contains(
        crate::EffectProcessingBackend::Cpu,
        crate::EffectWorkingPrecision::NormalizedU8,
    ));
    assert!(!requirements.execution_modes.contains(
        crate::EffectProcessingBackend::Gpu,
        crate::EffectWorkingPrecision::NormalizedU8,
    ));
    assert_eq!(
        requirements.roi_from_effect_input,
        crate::EffectRoiPropagation::FullFrame
    );
}

fn vr_project_2d_op(graph: &EffectRenderGraph) -> Option<crate::VrProject2DGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::VrProject2D { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_vr_project_2d(parameter: &str, value: PropertyValue) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::VrProject2D)
        .expect("registered vr project 2d definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::VrProject2D.property_path(parameter),
            value,
        })
        .expect("authors vr project 2d parameter");
    effect
}

fn vr_project_2d_grade() -> crate::VrProject2DGrade {
    crate::VrProject2DGrade::new(
        120.0,
        90.0,
        45.0,
        10.0,
        20.0,
        5.0,
        -10.0,
        15.0,
        20.0,
        30.0,
        40.0,
        crate::VrFrameLayout::SideBySide,
    )
    .expect("valid vr project 2d grade")
}

#[test]
fn vr_project_2d_default_graph_appends_one_node() {
    // A 60 degree card at the centre is the normal result, so the default
    // parameters are not the identity and the pass must still run.
    let effect = instantiate_effect_node(EffectType::VrProject2D)
        .expect("registered vr project 2d definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds vr project 2d graph");
    assert_eq!(
        graph
            .nodes
            .iter()
            .filter(|node| matches!(
                node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::VrProject2D { .. }, .. }
            ))
            .count(),
        1,
        "the default card must still append the projection pass"
    );
    let grade = vr_project_2d_op(&graph).expect("vr project 2d op");
    assert_eq!(grade.horizontal_fov_degrees(), 360.0);
    assert_eq!(grade.vertical_fov_degrees(), 180.0);
    assert_eq!(grade.scale_degrees(), 60.0);
    assert_eq!(grade.stereo_disparity_degrees(), 0.0);
    assert_eq!(grade.feather_percent(), 10.0);
    assert_eq!(grade.source_tilt_x_degrees(), 0.0);
    assert_eq!(grade.source_pan_y_degrees(), 0.0);
    assert_eq!(grade.source_roll_z_degrees(), 0.0);
    assert_eq!(grade.projection_tilt_x_degrees(), 0.0);
    assert_eq!(grade.projection_pan_y_degrees(), 0.0);
    assert_eq!(grade.projection_roll_z_degrees(), 0.0);
    assert_eq!(grade.layout(), crate::VrFrameLayout::Monoscopic);
    assert!(grade.placement_is_identity());
}

#[test]
fn the_vr_project_2d_shape_tag_is_103_and_the_hash_tag_is_102() {
    // VR sphere to plane owns hash 101 / shape 102, so the next pass lands
    // on hash 102 / shape 103.
    let grade = vr_project_2d_grade();
    let op = EffectRenderOp::VrProject2D { grade };
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        103
    );
    let mut actual = std::collections::hash_map::DefaultHasher::new();
    op.hash_signature(&mut actual);
    let mut expected = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(&102u8, &mut expected);
    let (params, extra, aces, extra1) = grade.gpu_controls();
    for value in params.into_iter().chain(extra).chain(aces).chain(extra1) {
        std::hash::Hash::hash(&value.to_bits(), &mut expected);
    }
    assert_eq!(
        std::hash::Hasher::finish(&actual),
        std::hash::Hasher::finish(&expected)
    );
}

#[test]
fn vr_project_2d_requirements_report_full_frame_and_both_modes() {
    let op = EffectRenderOp::VrProject2D { grade: vr_project_2d_grade() };
    let requirements = crate::graph::render_op_requirements(&op);
    assert!(requirements.execution_modes.contains(
        crate::EffectProcessingBackend::Cpu,
        crate::EffectWorkingPrecision::Float32,
    ));
    assert!(requirements.execution_modes.contains(
        crate::EffectProcessingBackend::Gpu,
        crate::EffectWorkingPrecision::Float32,
    ));
    assert!(!requirements.execution_modes.contains(
        crate::EffectProcessingBackend::Cpu,
        crate::EffectWorkingPrecision::NormalizedU8,
    ));
    assert!(!requirements.execution_modes.contains(
        crate::EffectProcessingBackend::Gpu,
        crate::EffectWorkingPrecision::NormalizedU8,
    ));
    assert_eq!(
        requirements.roi_from_effect_input,
        crate::EffectRoiPropagation::FullFrame
    );
}

#[test]
fn toggling_auto_vr_leaves_the_vr_project_2d_graph_bit_identical() {
    let off = author_vr_project_2d("auto_vr", PropertyValue::Bool(false));
    let on = author_vr_project_2d("auto_vr", PropertyValue::Bool(true));
    let off_graph = build_effect_render_graph(&[off], tt(0), TEST_WORKING_SPACE)
        .expect("builds auto vr off graph");
    let on_graph = build_effect_render_graph(&[on], tt(0), TEST_WORKING_SPACE)
        .expect("builds auto vr on graph");
    assert_eq!(format!("{off_graph:?}"), format!("{on_graph:?}"));
    assert!(vr_project_2d_op(&off_graph).is_some());
    assert!(vr_project_2d_op(&on_graph).is_some());
}

fn dent_op(graph: &EffectRenderGraph) -> Option<crate::DentGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Dent { grade }, .. } => Some(*grade),
        _ => None,
    })
}

fn author_dent(parameter: &str, value: PropertyValue) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::Dent).expect("registered dent definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Dent.property_path(parameter),
            value,
        })
        .expect("authors dent parameter");
    effect
}

fn author_dent_more(mut effect: EffectNode, parameter: &str, value: PropertyValue) -> EffectNode {
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Dent.property_path(parameter),
            value,
        })
        .expect("authors dent parameter");
    effect
}

#[test]
fn dent_defaults_compile_to_the_documented_operation() {
    let effect = instantiate_effect_node(EffectType::Dent).expect("registered dent definition");
    let graph =
        build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE).expect("builds dent graph");
    let grade = dent_op(&graph).expect("dent op");
    assert!((grade.size_fraction() - crate::DENT_DEFAULT_SIZE_FRACTION).abs() < 1.0e-6);
    assert!((grade.strength() - crate::DENT_DEFAULT_STRENGTH).abs() < 1.0e-6);
    assert_eq!(grade.centre(), [crate::DENT_DEFAULT_CENTRE_PIXELS; 2]);
    assert_eq!(grade.kind(), crate::DentKind::Dent);
    assert_eq!(grade.edge(), crate::DentEdge::Smooth);
}

#[test]
fn dent_zero_controls_compile_to_identity() {
    for (parameter, value) in [("strength", 0.0_f32), ("size", 0.0_f32)] {
        let effect = author_dent(parameter, PropertyValue::Float(value));
        let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect("builds dent graph");
        assert!(dent_op(&graph).is_none());
    }
}

#[test]
fn dent_authored_state_reaches_the_operation() {
    let effect = author_dent("size", PropertyValue::Float(0.75));
    let effect = author_dent_more(effect, "strength", PropertyValue::Float(0.8));
    let effect = author_dent_more(effect, "centre_x", PropertyValue::Float(40.0));
    let effect = author_dent_more(effect, "centre_y", PropertyValue::Float(70.0));
    let effect = author_dent_more(effect, "kind", PropertyValue::Enum("bulge".to_owned()));
    let effect = author_dent_more(effect, "edge", PropertyValue::Enum("hard".to_owned()));
    let graph =
        build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE).expect("builds dent graph");
    let grade = dent_op(&graph).expect("dent op");
    assert!((grade.size_fraction() - 0.75).abs() < 1.0e-6);
    assert!((grade.strength() - 0.8).abs() < 1.0e-6);
    assert_eq!(grade.centre(), [40.0, 70.0]);
    assert_eq!(grade.kind(), crate::DentKind::Bulge);
    assert_eq!(grade.edge(), crate::DentEdge::Hard);
}

#[test]
fn dent_rejects_author_values_outside_the_declared_ranges() {
    for (parameter, value) in [("size", 1.5_f32), ("size", -0.5_f32), ("strength", 2.0_f32)] {
        let mut effect =
            instantiate_effect_node(EffectType::Dent).expect("registered dent definition");
        let _error = effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Dent.property_path(parameter),
                value: PropertyValue::Float(value),
            })
            .expect_err("rejects an out-of-range dent control");
    }
}

#[test]
fn dent_authored_state_survives_project_serialization_round_trip() {
    let effect = author_dent("size", PropertyValue::Float(0.8));
    let effect = author_dent_more(effect, "centre_y", PropertyValue::Float(-16.0));
    let effect = author_dent_more(effect, "kind", PropertyValue::Enum("bulge".to_owned()));
    let wire = serde_json::to_string(&effect).expect("serializes dent effect");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restores dent effect");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("builds restored dent graph");
    let grade = dent_op(&graph).expect("dent op");
    assert!((grade.size_fraction() - 0.8).abs() < 1.0e-6);
    assert_eq!(grade.centre()[1], -16.0);
    assert_eq!(grade.kind(), crate::DentKind::Bulge);
}

fn bezier_warp_op(graph: &EffectRenderGraph) -> Option<crate::BezierWarpGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::BezierWarp { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_bezier_warp(parameter: &str, value: PropertyValue) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::BezierWarp).expect("registered bezier warp definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::BezierWarp.property_path(parameter),
            value,
        })
        .expect("authors bezier warp parameter");
    effect
}

#[test]
fn bezier_warp_defaults_compile_to_identity() {
    let effect =
        instantiate_effect_node(EffectType::BezierWarp).expect("registered bezier warp definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds bezier warp graph");
    assert!(bezier_warp_op(&graph).is_none());
}

#[test]
fn bezier_warp_with_a_bent_edge_appends_one_stage() {
    let effect = author_bezier_warp("top-handle-left-y", PropertyValue::Float(40.0));
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds bezier warp graph");
    let grade = bezier_warp_op(&graph).expect("bezier warp op");
    assert!(!grade.is_identity());
    assert!((grade.points()[1][1] - 40.0 / crate::BEZIER_WARP_REFERENCE_EXTENT).abs() < 1.0e-6);
    let stages = graph
        .nodes
        .iter()
        .filter(|node| {
            matches!(
                &node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::BezierWarp { .. }, .. }
            )
        })
        .count();
    assert_eq!(stages, 1);
}

#[test]
fn bezier_warp_rejects_an_undeclared_quality() {
    for quality in ["0", "11"] {
        let mut effect = instantiate_effect_node(EffectType::BezierWarp)
            .expect("registered bezier warp definition");
        let _error = effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::BezierWarp.property_path("quality"),
                value: PropertyValue::Enum(quality.to_owned()),
            })
            .expect_err("rejects an undeclared quality option");
    }
}

fn warp_op(graph: &EffectRenderGraph) -> Option<crate::WarpGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Warp { grade }, .. } => Some(*grade),
        _ => None,
    })
}

fn author_warp(parameter: &str, value: PropertyValue) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::Warp).expect("registered warp definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Warp.property_path(parameter),
            value,
        })
        .expect("authors warp parameter");
    effect
}

fn author_warp_more(mut effect: EffectNode, parameter: &str, value: PropertyValue) -> EffectNode {
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Warp.property_path(parameter),
            value,
        })
        .expect("authors warp parameter");
    effect
}

#[test]
fn warp_defaults_compile_to_the_documented_operation() {
    let effect = instantiate_effect_node(EffectType::Warp).expect("registered warp definition");
    let graph =
        build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE).expect("builds warp graph");
    let grade = warp_op(&graph).expect("warp op");
    assert!((grade.bend() - crate::WARP_DEFAULT_BEND).abs() < 1.0e-6);
    assert!((grade.horizontal_distortion() - crate::WARP_DEFAULT_DISTORTION).abs() < 1.0e-6);
    assert!((grade.vertical_distortion() - crate::WARP_DEFAULT_DISTORTION).abs() < 1.0e-6);
    assert_eq!(grade.style(), crate::WarpStyle::Arc);
    assert_eq!(grade.axis(), crate::WarpAxis::Horizontal);
}

#[test]
fn warp_zero_controls_compile_to_identity() {
    let effect = author_warp("bend", PropertyValue::Float(0.0));
    let graph =
        build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE).expect("builds warp graph");
    assert!(warp_op(&graph).is_none());
}

#[test]
fn warp_authored_state_reaches_the_operation() {
    let effect = author_warp("bend", PropertyValue::Float(-80.0));
    let effect = author_warp_more(effect, "horizontal_distortion", PropertyValue::Float(-40.0));
    let effect = author_warp_more(effect, "vertical_distortion", PropertyValue::Float(25.0));
    let effect = author_warp_more(effect, "style", PropertyValue::Enum("wave".to_owned()));
    let effect = author_warp_more(effect, "axis", PropertyValue::Enum("vertical".to_owned()));
    let graph =
        build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE).expect("builds warp graph");
    let grade = warp_op(&graph).expect("warp op");
    assert!((grade.bend() + 80.0).abs() < 1.0e-6);
    assert!((grade.horizontal_distortion() + 40.0).abs() < 1.0e-6);
    assert!((grade.vertical_distortion() - 25.0).abs() < 1.0e-6);
    assert_eq!(grade.style(), crate::WarpStyle::Wave);
    assert_eq!(grade.axis(), crate::WarpAxis::Vertical);
}

#[test]
fn warp_rejects_author_values_outside_the_declared_ranges() {
    for (parameter, value) in [
        ("bend", 100.5_f32),
        ("bend", -100.5_f32),
        ("horizontal_distortion", 120.0_f32),
        ("vertical_distortion", -120.0_f32),
    ] {
        let mut effect =
            instantiate_effect_node(EffectType::Warp).expect("registered warp definition");
        let _error = effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Warp.property_path(parameter),
                value: PropertyValue::Float(value),
            })
            .expect_err("rejects an out-of-range warp control");
    }
}

#[test]
fn warp_authored_state_survives_project_serialization_round_trip() {
    let effect = author_warp("bend", PropertyValue::Float(75.0));
    let effect = author_warp_more(effect, "style", PropertyValue::Enum("flag".to_owned()));
    let effect = author_warp_more(effect, "axis", PropertyValue::Enum("vertical".to_owned()));
    let wire = serde_json::to_string(&effect).expect("serializes warp effect");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restores warp effect");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("builds restored warp graph");
    let grade = warp_op(&graph).expect("warp op");
    assert!((grade.bend() - 75.0).abs() < 1.0e-6);
    assert_eq!(grade.style(), crate::WarpStyle::Flag);
    assert_eq!(grade.axis(), crate::WarpAxis::Vertical);
}

fn grid_warp_op(graph: &EffectRenderGraph) -> Option<crate::GridWarpGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::GridWarp { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_grid_warp(parameter: &str, value: PropertyValue) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::GridWarp).expect("registered grid warp definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::GridWarp.property_path(parameter),
            value,
        })
        .expect("authors grid warp parameter");
    effect
}

fn author_grid_warp_more(
    mut effect: EffectNode,
    parameter: &str,
    value: PropertyValue,
) -> EffectNode {
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::GridWarp.property_path(parameter),
            value,
        })
        .expect("authors grid warp parameter");
    effect
}

#[test]
fn grid_warp_defaults_compile_to_the_documented_operation() {
    let effect =
        instantiate_effect_node(EffectType::GridWarp).expect("registered grid warp definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds grid warp graph");
    let grade = grid_warp_op(&graph).expect("grid warp op");
    assert_eq!(grade.columns(), crate::GRID_WARP_DEFAULT_AXIS as u32);
    assert_eq!(grade.rows(), crate::GRID_WARP_DEFAULT_AXIS as u32);
    assert_eq!(grade.quality(), crate::GRID_WARP_DEFAULT_QUALITY);
}

#[test]
fn grid_warp_identity_axes_compile_to_identity() {
    let effect = author_grid_warp("row_count", PropertyValue::Int(2));
    let effect = author_grid_warp_more(effect, "column_count", PropertyValue::Int(2));
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds identity grid warp graph");
    assert!(grid_warp_op(&graph).is_none());
}

#[test]
fn grid_warp_authored_state_reaches_the_operation() {
    let effect = author_grid_warp("row_count", PropertyValue::Int(5));
    let effect = author_grid_warp_more(effect, "column_count", PropertyValue::Int(9));
    let effect = author_grid_warp_more(effect, "quality", PropertyValue::Enum("10".to_owned()));
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds grid warp graph");
    let grade = grid_warp_op(&graph).expect("grid warp op");
    assert_eq!(grade.rows(), 5);
    assert_eq!(grade.columns(), 9);
    assert_eq!(grade.quality(), 10);
}

#[test]
fn grid_warp_rejects_author_values_outside_the_declared_ranges() {
    for (parameter, value) in [
        ("row_count", PropertyValue::Int(0)),
        ("row_count", PropertyValue::Int(32)),
        ("column_count", PropertyValue::Int(0)),
        ("column_count", PropertyValue::Int(32)),
        ("quality", PropertyValue::Enum("0".to_owned())),
        ("quality", PropertyValue::Enum("11".to_owned())),
    ] {
        let mut effect =
            instantiate_effect_node(EffectType::GridWarp).expect("registered grid warp definition");
        let _error = effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::GridWarp.property_path(parameter),
                value,
            })
            .expect_err("rejects an out-of-range grid warp control");
    }
}

#[test]
fn grid_warp_authored_state_survives_project_serialization_round_trip() {
    let effect = author_grid_warp("row_count", PropertyValue::Int(4));
    let effect = author_grid_warp_more(effect, "column_count", PropertyValue::Int(6));
    let effect = author_grid_warp_more(effect, "quality", PropertyValue::Enum("7".to_owned()));
    let wire = serde_json::to_string(&effect).expect("serializes grid warp effect");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restores grid warp effect");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("builds restored grid warp graph");
    let grade = grid_warp_op(&graph).expect("grid warp op");
    assert_eq!(grade.rows(), 4);
    assert_eq!(grade.columns(), 6);
    assert_eq!(grade.quality(), 7);
}

fn wire_removal_op(graph: &EffectRenderGraph) -> Option<crate::WireRemovalGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::WireRemoval { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_wire_removal(parameter: &str, value: PropertyValue) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::WireRemoval)
        .expect("registered wire removal definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::WireRemoval.property_path(parameter),
            value,
        })
        .expect("authors wire removal parameter");
    effect
}

fn author_wire_removal_more(
    mut effect: EffectNode,
    parameter: &str,
    value: PropertyValue,
) -> EffectNode {
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::WireRemoval.property_path(parameter),
            value,
        })
        .expect("authors wire removal parameter");
    effect
}

#[test]
fn wire_removal_defaults_compile_to_the_documented_operation() {
    let effect = instantiate_effect_node(EffectType::WireRemoval)
        .expect("registered wire removal definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds wire removal graph");
    let grade = wire_removal_op(&graph).expect("wire removal op");
    assert_eq!(grade.point_a(), [128.0, 192.0]);
    assert_eq!(grade.point_b(), [128.0, 64.0]);
    assert_eq!(grade.style(), crate::RemovalStyle::Both);
    assert_eq!(grade.thickness(), 2.0);
    assert_eq!(grade.slope(), 0.5);
    assert_eq!(grade.mirror_blend(), 0.25);
    assert_eq!(grade.frame_offset(), 5);
}

#[test]
fn wire_removal_author_values_reach_the_operation() {
    let effect = author_wire_removal("point_a_x", PropertyValue::Float(20.0));
    let effect = author_wire_removal_more(effect, "point_a_y", PropertyValue::Float(30.0));
    let effect = author_wire_removal_more(effect, "point_b_x", PropertyValue::Float(200.0));
    let effect = author_wire_removal_more(effect, "point_b_y", PropertyValue::Float(40.0));
    let effect = author_wire_removal_more(
        effect,
        "removal_style",
        PropertyValue::Enum("cross".to_owned()),
    );
    let effect = author_wire_removal_more(effect, "thickness", PropertyValue::Float(7.5));
    let effect = author_wire_removal_more(effect, "slope", PropertyValue::Float(0.25));
    let effect = author_wire_removal_more(effect, "mirror_blend", PropertyValue::Float(0.6));
    let effect = author_wire_removal_more(effect, "frame_offset", PropertyValue::Float(-12.0));
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds wire removal graph");
    let grade = wire_removal_op(&graph).expect("wire removal op");
    assert_eq!(grade.point_a(), [20.0, 30.0]);
    assert_eq!(grade.point_b(), [200.0, 40.0]);
    assert_eq!(grade.style(), crate::RemovalStyle::Cross);
    assert_eq!(grade.thickness(), 7.5);
    assert_eq!(grade.slope(), 0.25);
    assert_eq!(grade.mirror_blend(), 0.6);
    assert_eq!(grade.frame_offset(), -12);
}

#[test]
fn wire_removal_offers_the_four_documented_styles() {
    let menus: Vec<i64> =
        crate::RemovalStyle::ALL.into_iter().map(crate::RemovalStyle::as_menu).collect();
    assert_eq!(menus, vec![1, 2, 3, 4]);
    for style in crate::RemovalStyle::ALL {
        let effect = author_wire_removal(
            "removal_style",
            PropertyValue::Enum(style.as_key().to_owned()),
        );
        let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect("builds wire removal graph");
        let grade = wire_removal_op(&graph).expect("wire removal op");
        assert_eq!(grade.style(), style);
    }
}

#[test]
fn wire_removal_identity_geometry_compiles_to_identity() {
    let effect = author_wire_removal("point_b_y", PropertyValue::Float(192.0));
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds degenerate wire removal graph");
    assert!(wire_removal_op(&graph).is_none());

    let effect = author_wire_removal("thickness", PropertyValue::Float(0.0));
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds zero thickness wire removal graph");
    assert!(wire_removal_op(&graph).is_none());
}

#[test]
fn wire_removal_rejects_author_values_outside_the_declared_ranges() {
    for (parameter, value) in [
        ("point_a_x", PropertyValue::Float(1_000_001.0)),
        ("point_a_y", PropertyValue::Float(-1_000_001.0)),
        ("thickness", PropertyValue::Float(101.0)),
        ("thickness", PropertyValue::Float(-1.0)),
        ("slope", PropertyValue::Float(1.5)),
        ("slope", PropertyValue::Float(-0.1)),
        ("mirror_blend", PropertyValue::Float(1.5)),
        ("frame_offset", PropertyValue::Float(121.0)),
        ("frame_offset", PropertyValue::Float(-121.0)),
        ("removal_style", PropertyValue::Enum("sideways".to_owned())),
    ] {
        let mut effect = instantiate_effect_node(EffectType::WireRemoval)
            .expect("registered wire removal definition");
        let _error = effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::WireRemoval.property_path(parameter),
                value,
            })
            .expect_err("rejects an out-of-range wire removal control");
    }
}

#[test]
fn wire_removal_authored_state_survives_project_serialization_round_trip() {
    let effect = author_wire_removal("point_a_x", PropertyValue::Float(64.0));
    let effect = author_wire_removal_more(effect, "point_a_y", PropertyValue::Float(32.0));
    let effect = author_wire_removal_more(effect, "point_b_x", PropertyValue::Float(64.0));
    let effect = author_wire_removal_more(effect, "point_b_y", PropertyValue::Float(96.0));
    let effect = author_wire_removal_more(
        effect,
        "removal_style",
        PropertyValue::Enum("right".to_owned()),
    );
    let effect = author_wire_removal_more(effect, "thickness", PropertyValue::Float(4.0));
    let effect = author_wire_removal_more(effect, "slope", PropertyValue::Float(0.75));
    let effect = author_wire_removal_more(effect, "mirror_blend", PropertyValue::Float(0.5));
    let effect = author_wire_removal_more(effect, "frame_offset", PropertyValue::Float(14.0));
    let wire = serde_json::to_string(&effect).expect("serializes wire removal effect");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restores wire removal effect");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("builds restored wire removal graph");
    let grade = wire_removal_op(&graph).expect("wire removal op");
    assert_eq!(grade.point_a(), [64.0, 32.0]);
    assert_eq!(grade.point_b(), [64.0, 96.0]);
    assert_eq!(grade.style(), crate::RemovalStyle::Right);
    assert_eq!(grade.thickness(), 4.0);
    assert_eq!(grade.slope(), 0.75);
    assert_eq!(grade.mirror_blend(), 0.5);
    assert_eq!(grade.frame_offset(), 14);
}

fn twirl_op(graph: &EffectRenderGraph) -> Option<crate::TwirlGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Twirl { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_twirl(parameter: &str, value: PropertyValue) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Twirl).expect("registered twirl definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Twirl.property_path(parameter),
            value,
        })
        .expect("authors twirl parameter");
    effect
}

fn author_twirl_more(mut effect: EffectNode, parameter: &str, value: PropertyValue) -> EffectNode {
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Twirl.property_path(parameter),
            value,
        })
        .expect("authors twirl parameter");
    effect
}

#[test]
fn twirl_defaults_compile_to_identity() {
    let effect = instantiate_effect_node(EffectType::Twirl).expect("registered twirl definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds twirl graph");
    assert!(twirl_op(&graph).is_none());
}

#[test]
fn twirl_authored_state_reaches_the_operation() {
    let effect = author_twirl("angle", PropertyValue::Float(90.0));
    let effect = author_twirl_more(effect, "radius", PropertyValue::Float(40.0));
    let effect = author_twirl_more(effect, "centre_x", PropertyValue::Float(32.0));
    let effect = author_twirl_more(effect, "centre_y", PropertyValue::Float(64.0));
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds twirl graph");
    let grade = twirl_op(&graph).expect("twirl op");
    assert_eq!(grade.angle_degrees(), 90.0);
    assert!((grade.radius_percent() - 40.0).abs() < 1.0e-5);
    assert_eq!(grade.centre(), [32.0, 64.0]);
}

#[test]
fn twirl_zero_radius_compiles_to_identity() {
    let effect = author_twirl("angle", PropertyValue::Float(120.0));
    let effect = author_twirl_more(effect, "radius", PropertyValue::Float(0.0));
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds twirl graph");
    assert!(twirl_op(&graph).is_none());
}

#[test]
fn twirl_rejects_author_values_outside_the_declared_ranges() {
    // The declared radius range rejects the mutation outright.
    for value in [101.0_f32, -1.0] {
        let mut effect =
            instantiate_effect_node(EffectType::Twirl).expect("registered twirl definition");
        let _error = effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Twirl.property_path("radius"),
                value: PropertyValue::Float(value),
            })
            .expect_err("rejects an out-of-range twirl radius");
    }
    // The angle is deliberately unbounded in the schema, so the accepted
    // magnitude is enforced while the graph is built instead.
    let effect = author_twirl("angle", PropertyValue::Float(400_000.0));
    let _error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect_err("rejects an angle beyond the accepted magnitude");
}

#[test]
fn twirl_authored_state_survives_project_serialization_round_trip() {
    let effect = author_twirl("angle", PropertyValue::Float(-45.0));
    let effect = author_twirl_more(effect, "radius", PropertyValue::Float(80.0));
    let wire = serde_json::to_string(&effect).expect("serializes twirl effect");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restores twirl effect");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("builds restored twirl graph");
    let grade = twirl_op(&graph).expect("twirl op");
    assert_eq!(grade.angle_degrees(), -45.0);
    assert!((grade.radius_percent() - 80.0).abs() < 1.0e-5);
}

fn offset_op(graph: &EffectRenderGraph) -> Option<crate::OffsetGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Offset { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_offset(parameter: &str, value: PropertyValue) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Offset).expect("registered offset definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Offset.property_path(parameter),
            value,
        })
        .expect("authors offset parameter");
    effect
}

fn author_offset_more(mut effect: EffectNode, parameter: &str, value: PropertyValue) -> EffectNode {
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Offset.property_path(parameter),
            value,
        })
        .expect("authors offset parameter");
    effect
}

#[test]
fn offset_defaults_compile_to_identity() {
    let effect = instantiate_effect_node(EffectType::Offset).expect("registered offset definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds offset graph");
    assert!(offset_op(&graph).is_none());
}

#[test]
fn offset_authored_state_reaches_the_operation() {
    let effect = author_offset("shift_x", PropertyValue::Float(12.0));
    let effect = author_offset_more(effect, "shift_y", PropertyValue::Float(-30.0));
    let effect = author_offset_more(effect, "blend_with_original", PropertyValue::Float(40.0));
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds offset graph");
    let grade = offset_op(&graph).expect("offset op");
    assert_eq!(grade.shift(), [12.0, -30.0]);
    assert!((grade.blend_with_original() - 0.4).abs() < 1.0e-6);
}

#[test]
fn offset_full_blend_compiles_to_identity() {
    let effect = author_offset("blend_with_original", PropertyValue::Float(100.0));
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds offset graph");
    assert!(offset_op(&graph).is_none());
}

#[test]
fn offset_rejects_author_values_outside_the_declared_ranges() {
    for (parameter, value) in [
        ("shift_x", PropertyValue::Float(1_000_001.0)),
        ("shift_y", PropertyValue::Float(-1_000_001.0)),
        ("blend_with_original", PropertyValue::Float(101.0)),
    ] {
        let mut effect =
            instantiate_effect_node(EffectType::Offset).expect("registered offset definition");
        let _error = effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Offset.property_path(parameter),
                value,
            })
            .expect_err("rejects an out-of-range offset value");
    }
}

#[test]
fn offset_authored_state_survives_project_serialization_round_trip() {
    let effect = author_offset("shift_x", PropertyValue::Float(-6.0));
    let effect = author_offset_more(effect, "blend_with_original", PropertyValue::Float(60.0));
    let wire = serde_json::to_string(&effect).expect("serializes offset effect");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restores offset effect");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("builds restored offset graph");
    let grade = offset_op(&graph).expect("offset op");
    assert_eq!(grade.shift(), [-6.0, 0.0]);
    assert!((grade.blend_with_original() - 0.6).abs() < 1.0e-6);
}

fn convolution_op(graph: &EffectRenderGraph) -> Option<crate::ConvolutionGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Convolution { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Convolution { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_convolution(parameter: &str, value: PropertyValue) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::Convolution)
        .expect("registered convolution definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Convolution.property_path(parameter),
            value,
        })
        .expect("authors convolution parameter");
    effect
}

#[test]
fn convolution_defaults_compile_to_identity() {
    // The declared defaults are the neutral matrix, so the effect drops out of
    // the graph instead of copying every frame.
    let effect = instantiate_effect_node(EffectType::Convolution)
        .expect("registered convolution definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds convolution graph");
    assert!(convolution_op(&graph).is_none());
}

#[test]
fn convolution_authored_state_reaches_the_operation() {
    let mut effect = author_convolution("cell_2", PropertyValue::Float(-1.0));
    for (parameter, value) in [
        ("cell_4", PropertyValue::Float(-1.0)),
        ("cell_5", PropertyValue::Float(5.0)),
        ("cell_6", PropertyValue::Float(-1.0)),
        ("cell_8", PropertyValue::Float(-1.0)),
        ("absolute_values", PropertyValue::Bool(true)),
        ("blend_with_original", PropertyValue::Float(25.0)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Convolution.property_path(parameter),
                value,
            })
            .expect("authors convolution parameter");
    }
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds convolution graph");
    let grade = convolution_op(&graph).expect("convolution op");
    assert_eq!(
        grade.kernel(),
        [0.0, -1.0, 0.0, -1.0, 5.0, -1.0, 0.0, -1.0, 0.0]
    );
    assert!(grade.absolute_values());
    assert!((grade.blend_with_original() - 0.25).abs() <= 1.0e-6);
    assert!(!grade.is_identity());
}

#[test]
fn convolution_full_blend_compiles_to_identity() {
    let effect = author_convolution("blend_with_original", PropertyValue::Float(100.0));
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds convolution graph");
    assert!(convolution_op(&graph).is_none());
}

#[test]
fn convolution_rejects_author_values_outside_the_declared_ranges() {
    let mut effect = instantiate_effect_node(EffectType::Convolution)
        .expect("registered convolution definition");
    for (parameter, value) in [
        ("cell_1", PropertyValue::Float(101.0_f32)),
        ("cell_1", PropertyValue::Float(-101.0_f32)),
        ("blend_with_original", PropertyValue::Float(150.0_f32)),
    ] {
        let _error = effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Convolution.property_path(parameter),
                value,
            })
            .expect_err("rejects an out-of-range convolution value");
    }
}

#[test]
fn convolution_authored_state_survives_project_serialization_round_trip() {
    let mut effect = author_convolution("cell_9", PropertyValue::Float(-2.0));
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Convolution.property_path("absolute_values"),
            value: PropertyValue::Bool(true),
        })
        .expect("authors absolute values");
    let encoded = serde_json::to_string(&effect).expect("serializes convolution effect");
    let decoded: EffectNode =
        serde_json::from_str(&encoded).expect("deserializes convolution effect");
    let graph = build_effect_render_graph(&[decoded], tt(0), TEST_WORKING_SPACE)
        .expect("builds convolution graph");
    let grade = convolution_op(&graph).expect("convolution op");
    assert_eq!(grade.kernel()[8], -2.0);
    assert!(grade.absolute_values());
}

#[test]
fn convolution_compiled_graph_binds_the_real_kernel_and_charges_its_snapshot() {
    let node = author_convolution("cell_9", PropertyValue::Float(-100.));
    let graph = compile_clip_effect_graph(&[node], &[], tt(0), TEST_WORKING_SPACE).unwrap();
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    let [crate::EffectGpuStage::Spatial { pass, node_id }] = pipeline.stages() else {
        panic!("expected a single spatial stage")
    };
    let crate::EffectGpuSpatialPass::Convolution { grade } = pass else {
        panic!("wrong convolution kernel")
    };
    assert_eq!(grade.kernel(), [0., 0., 0., 0., 1., 0., 0., 0., -100.]);
    assert_eq!((pass.horizontal_halo(), pass.vertical_halo()), (1, 1));
    assert_eq!(
        graph.execution_envelope().aggregate().roi_propagation,
        crate::EffectRoiPropagation::Expand { horizontal_pixels: 1, vertical_pixels: 1 }
    );
    assert_eq!(
        graph.node_execution_modes(*node_id),
        Some(crate::EffectExecutionModes::CPU_F32.union(crate::EffectExecutionModes::GPU_F32))
    );
    let scratch = |grade| {
        crate::adjustment::render_op_f32_scratch_frames(&EffectRenderOp::Convolution { grade })
    };
    assert_eq!(scratch(*grade), 1);
    assert_eq!(
        scratch(crate::ConvolutionGrade::new(grade.kernel(), true, 1.).unwrap()),
        0
    );
}

fn mirror_op(graph: &EffectRenderGraph) -> Option<crate::MirrorGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Mirror { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Mirror { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_mirror(parameter: &str, value: PropertyValue) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Mirror).expect("registered mirror definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Mirror.property_path(parameter),
            value,
        })
        .expect("authors mirror parameter");
    effect
}

#[test]
fn mirror_defaults_reach_the_operation() {
    let effect = instantiate_effect_node(EffectType::Mirror).expect("registered mirror definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds mirror graph");
    let grade = mirror_op(&graph).expect("mirror op");
    assert_eq!(grade.centre(), [128.0, 128.0]);
    assert_eq!(grade.angle_degrees(), 0.0);
}

#[test]
fn mirror_always_emits_a_node() {
    // Whether a pixel falls on the reflected side depends on the frame
    // geometry rather than on the authored state, so even the default state
    // has to reach the execution path.
    let effect = instantiate_effect_node(EffectType::Mirror).expect("registered mirror definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds mirror graph");
    assert!(mirror_op(&graph).is_some());
}

#[test]
fn mirror_authored_state_reaches_the_operation() {
    let mut effect = author_mirror("angle", PropertyValue::Float(37.5));
    for (parameter, value) in [
        ("centre_x", PropertyValue::Float(24.0)),
        ("centre_y", PropertyValue::Float(-8.0)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Mirror.property_path(parameter),
                value,
            })
            .expect("authors mirror parameter");
    }
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds mirror graph");
    let grade = mirror_op(&graph).expect("mirror op");
    assert_eq!(grade.angle_degrees(), 37.5);
    assert_eq!(grade.centre(), [24.0, -8.0]);
}

#[test]
fn mirror_rejects_author_values_outside_the_declared_ranges() {
    // The list leaves the angle unbounded, so the graph builder is the place
    // that has to reject an angle the trigonometric reduction cannot carry.
    let effect = author_mirror("angle", PropertyValue::Float(400_000.0));
    let _error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect_err("rejects an unrepresentable axis angle");
}

#[test]
fn mirror_authored_state_survives_project_serialization_round_trip() {
    let effect = author_mirror("angle", PropertyValue::Float(-12.0));
    let wire = serde_json::to_string(&effect).expect("serializes mirror effect");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restores mirror effect");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("builds restored mirror graph");
    let grade = mirror_op(&graph).expect("mirror op");
    assert_eq!(grade.angle_degrees(), -12.0);
}

fn color_offset_op(graph: &EffectRenderGraph) -> Option<crate::ColorOffsetGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::ColorOffset { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::ColorOffset { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_color_offset(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::ColorOffset)
        .expect("colour offset effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::ColorOffset.property_path(parameter),
                value: value.clone(),
            })
            .expect("colour offset parameter should be assignable");
    }
    effect
}

#[test]
fn color_offset_defaults_compile_to_identity() {
    let effect = instantiate_effect_node(EffectType::ColorOffset)
        .expect("colour offset effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("default colour offset should compile");
    assert!(color_offset_op(&graph).is_none());
    assert_eq!(graph.nodes.len(), 1);
}

#[test]
fn color_offset_authored_state_reaches_the_operation() {
    let effect = author_color_offset(&[
        ("red_phase", PropertyValue::Float(3.0)),
        ("green_phase", PropertyValue::Float(-1.5)),
        ("blue_phase", PropertyValue::Float(0.25)),
        ("overflow", PropertyValue::Enum("mirror".to_string())),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("authored colour offset should compile");
    let grade = color_offset_op(&graph).expect("a colour offset node should exist");
    assert_eq!(grade.phases(), [3.0, -1.5, 0.25]);
    assert_eq!(grade.overflow(), crate::ColorOffsetOverflow::Mirror);
}

#[test]
fn color_offset_needs_every_phase_at_zero_to_stay_identity() {
    let effect = author_color_offset(&[("blue_phase", PropertyValue::Float(2.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("authored colour offset should compile");
    let grade = color_offset_op(&graph).expect("a colour offset node should exist");
    assert_eq!(grade.phases(), [0.0, 0.0, 2.0]);
    assert_eq!(grade.overflow(), crate::ColorOffsetOverflow::Clamp);
}

#[test]
fn color_offset_rejects_author_values_outside_the_declared_ranges() {
    let mut effect = instantiate_effect_node(EffectType::ColorOffset)
        .expect("colour offset effect should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::ColorOffset.property_path("red_phase"),
            value: PropertyValue::Float(1_000_001.0),
        })
        .expect_err("a phase past the declared range should be rejected");
    let _ = error;
    let mut effect = instantiate_effect_node(EffectType::ColorOffset)
        .expect("colour offset effect should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::ColorOffset.property_path("overflow"),
            value: PropertyValue::Enum("reflect".to_string()),
        })
        .expect_err("an undeclared overflow option should be rejected");
    let _ = error;
}

#[test]
fn color_offset_authored_state_survives_project_serialization_round_trip() {
    let effect = author_color_offset(&[
        ("red_phase", PropertyValue::Float(-2.0)),
        ("green_phase", PropertyValue::Float(1.25)),
        ("blue_phase", PropertyValue::Float(0.5)),
        ("overflow", PropertyValue::Enum("wrap".to_string())),
    ]);
    let encoded = serde_json::to_string(&effect).expect("colour offset should serialize");
    let restored: EffectNode = serde_json::from_str(&encoded).expect("colour offset should parse");
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("restored colour offset should compile");
    let grade = color_offset_op(&graph).expect("a colour offset node should exist");
    assert_eq!(grade.phases(), [-2.0, 1.25, 0.5]);
    assert_eq!(grade.overflow(), crate::ColorOffsetOverflow::Wrap);
}
fn extract_op(graph: &EffectRenderGraph) -> Option<crate::ExtractGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Extract { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Extract { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_extract(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Extract).expect("extract effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Extract.property_path(parameter),
                value: value.clone(),
            })
            .expect("extract parameter should be assignable");
    }
    effect
}

#[test]
fn extract_defaults_reach_the_operation() {
    let effect =
        instantiate_effect_node(EffectType::Extract).expect("extract effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("default extract should compile");
    let grade = extract_op(&graph).expect("an extract node should exist");
    assert_eq!(grade.channel(), crate::ExtractChannel::Luma);
    assert_eq!(grade.black_point(), 0.0);
    assert_eq!(grade.white_point(), 1.0);
    assert_eq!(grade.black_softness(), 0.0);
    assert_eq!(grade.white_softness(), 0.0);
    assert!(!grade.inverted());
}

#[test]
fn extract_authored_state_reaches_the_operation() {
    let effect = author_extract(&[
        ("channel", PropertyValue::Enum("blue".to_string())),
        ("black_point", PropertyValue::Float(51.0)),
        ("white_point", PropertyValue::Float(204.0)),
        ("black_softness", PropertyValue::Float(25.5)),
        ("white_softness", PropertyValue::Float(51.0)),
        ("invert", PropertyValue::Enum("on".to_string())),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("authored extract should compile");
    let grade = extract_op(&graph).expect("an extract node should exist");
    assert_eq!(grade.channel(), crate::ExtractChannel::Blue);
    assert!((grade.black_point() - 0.2).abs() <= 1.0e-6);
    assert!((grade.white_point() - 0.8).abs() <= 1.0e-6);
    assert!((grade.black_softness() - 0.1).abs() <= 1.0e-6);
    assert!((grade.white_softness() - 0.2).abs() <= 1.0e-6);
    assert!(grade.inverted());
}

#[test]
fn extract_reads_the_authored_channel_out_of_the_frame() {
    let effect = author_extract(&[
        ("channel", PropertyValue::Enum("green".to_string())),
        ("white_point", PropertyValue::Float(128.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("authored extract should compile");
    let grade = extract_op(&graph).expect("an extract node should exist");
    assert_eq!(grade.apply([0.4, 0.25, 0.9, 0.6]), [1.0, 1.0, 1.0, 0.6]);
    assert_eq!(grade.apply([0.4, 0.75, 0.9, 0.6]), [0.0, 0.0, 0.0, 0.6]);
}

#[test]
fn extract_rejects_author_values_outside_the_declared_ranges() {
    let mut effect =
        instantiate_effect_node(EffectType::Extract).expect("extract effect should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Extract.property_path("white_point"),
            value: PropertyValue::Float(300.0),
        })
        .expect_err("a white point above 255 should be rejected");
    let _ = error;
    // A black point at the white point is rejected when the graph is built.
    let effect = author_extract(&[
        ("black_point", PropertyValue::Float(255.0)),
        ("white_point", PropertyValue::Float(255.0)),
    ]);
    build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect_err("a degenerate range should not compile");
}

#[test]
fn extract_authored_state_survives_project_serialization_round_trip() {
    let effect = author_extract(&[
        ("channel", PropertyValue::Enum("alpha".to_string())),
        ("black_point", PropertyValue::Float(38.25)),
        ("white_point", PropertyValue::Float(216.75)),
        ("white_softness", PropertyValue::Float(12.75)),
        ("invert", PropertyValue::Enum("on".to_string())),
    ]);
    let encoded = serde_json::to_string(&effect).expect("extract effect should serialize");
    let restored: EffectNode = serde_json::from_str(&encoded).expect("extract effect should parse");
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("restored extract should compile");
    let grade = extract_op(&graph).expect("an extract node should exist");
    assert_eq!(grade.channel(), crate::ExtractChannel::Alpha);
    assert!((grade.black_point() - 0.15).abs() <= 1.0e-6);
    assert!((grade.white_point() - 0.85).abs() <= 1.0e-6);
    assert!((grade.white_softness() - 0.05).abs() <= 1.0e-6);
    assert!(grade.inverted());
}

fn linear_color_key_op(graph: &EffectRenderGraph) -> Option<crate::LinearColorKeyGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::LinearColorKey { grade }, ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::LinearColorKey { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_linear_color_key(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::LinearColorKey)
        .expect("linear colour key effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::LinearColorKey.property_path(parameter),
                value: value.clone(),
            })
            .expect("linear colour key parameter should be assignable");
    }
    effect
}

#[test]
fn linear_color_key_defaults_reach_the_operation() {
    let effect = instantiate_effect_node(EffectType::LinearColorKey)
        .expect("linear colour key effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("default linear colour key should compile");
    let grade = linear_color_key_op(&graph).expect("a key node should always exist");
    assert_eq!(grade.key(), [0.0, 1.0, 0.0]);
    assert_eq!(grade.match_colours(), crate::MatchColours::Rgb);
    assert_eq!(grade.operation(), crate::KeyOperation::KeyColours);
    assert_eq!(grade.tolerance(), 0.0);
    assert_eq!(grade.softness(), 0.0);
}

#[test]
fn linear_color_key_authored_state_reaches_the_operation() {
    let effect = author_linear_color_key(&[
        (
            "key_colour",
            PropertyValue::Color(Color { r: 0.2, g: 0.4, b: 0.6, a: 1.0 }),
        ),
        ("match_colours", PropertyValue::Enum("chroma".to_string())),
        ("tolerance", PropertyValue::Float(35.0)),
        ("softness", PropertyValue::Float(15.0)),
        ("operation", PropertyValue::Enum("keep_colours".to_string())),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("authored linear colour key should compile");
    let grade = linear_color_key_op(&graph).expect("a key node should always exist");
    assert_eq!(grade.key(), [0.2, 0.4, 0.6]);
    assert_eq!(grade.match_colours(), crate::MatchColours::Chroma);
    assert_eq!(grade.operation(), crate::KeyOperation::KeepColours);
    assert_eq!(grade.tolerance(), 0.35);
    assert_eq!(grade.softness(), 0.15);
}

#[test]
fn linear_color_key_zero_tolerance_only_keys_exact_colours() {
    let effect = author_linear_color_key(&[
        (
            "key_colour",
            PropertyValue::Color(Color { r: 0.25, g: 0.5, b: 0.75, a: 1.0 }),
        ),
        ("match_colours", PropertyValue::Enum("rgb".to_string())),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("a zero tolerance key should compile");
    let grade = linear_color_key_op(&graph).expect("a key node should always exist");
    assert_eq!(grade.coverage([0.25, 0.5, 0.75]), 0.0);
    assert_eq!(grade.coverage([0.2505, 0.5, 0.75]), 1.0);
}

#[test]
fn linear_color_key_rejects_author_values_outside_the_declared_ranges() {
    let mut effect = instantiate_effect_node(EffectType::LinearColorKey)
        .expect("linear colour key effect should instantiate");
    let _error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::LinearColorKey.property_path("tolerance"),
            value: PropertyValue::Float(101.0),
        })
        .expect_err("a tolerance above 100 percent must be rejected");
    let _error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::LinearColorKey.property_path("match_colours"),
            value: PropertyValue::Enum("lab".to_string()),
        })
        .expect_err("an undeclared match mode must be rejected by the schema");
}

#[test]
fn linear_color_key_authored_state_survives_project_serialization_round_trip() {
    let effect = author_linear_color_key(&[
        (
            "key_colour",
            PropertyValue::Color(Color { r: 0.1, g: 0.85, b: 0.3, a: 1.0 }),
        ),
        ("match_colours", PropertyValue::Enum("green".to_string())),
        ("tolerance", PropertyValue::Float(20.0)),
        ("operation", PropertyValue::Enum("keep_colours".to_string())),
    ]);
    let encoded =
        serde_json::to_string(&effect).expect("linear colour key effect should serialize");
    let restored: EffectNode =
        serde_json::from_str(&encoded).expect("linear colour key effect should parse");
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("restored linear colour key should compile");
    let grade = linear_color_key_op(&graph).expect("a key node should always exist");
    assert_eq!(grade.key(), [0.1, 0.85, 0.3]);
    assert_eq!(grade.match_colours(), crate::MatchColours::Green);
    assert_eq!(grade.operation(), crate::KeyOperation::KeepColours);
    assert_eq!(grade.tolerance(), 0.2);
}

fn split_op(graph: &EffectRenderGraph) -> Option<crate::SplitGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Split { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Split { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_split(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Split).expect("split effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Split.property_path(parameter),
                value: value.clone(),
            })
            .expect("split parameter should be assignable");
    }
    effect
}

#[test]
fn split_defaults_compile_to_identity() {
    let effect =
        instantiate_effect_node(EffectType::Split).expect("split effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("default split should compile");
    assert!(
        split_op(&graph).is_none(),
        "a zero split amount adds no node"
    );
}

#[test]
fn split_authored_state_reaches_the_operation() {
    let effect = author_split(&[
        ("point_a_x", PropertyValue::Float(2.5)),
        ("point_a_y", PropertyValue::Float(3.5)),
        ("point_b_x", PropertyValue::Float(11.0)),
        ("point_b_y", PropertyValue::Float(7.25)),
        ("split", PropertyValue::Float(12.5)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("authored split should compile");
    let grade = split_op(&graph).expect("split node should exist");
    assert_eq!(grade.point_a(), [2.5, 3.5]);
    assert_eq!(grade.point_b(), [11.0, 7.25]);
    assert_eq!(grade.split_pixels(), 12.5);
}

#[test]
fn split_degenerate_line_compiles_to_identity() {
    let effect = author_split(&[
        ("point_a_x", PropertyValue::Float(5.0)),
        ("point_a_y", PropertyValue::Float(5.0)),
        ("point_b_x", PropertyValue::Float(5.0)),
        ("point_b_y", PropertyValue::Float(5.0)),
        ("split", PropertyValue::Float(30.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("degenerate split should compile");
    assert!(
        split_op(&graph).is_none(),
        "a degenerate line has no direction to split along"
    );
}

#[test]
fn split_rejects_author_values_outside_the_declared_ranges() {
    let mut effect =
        instantiate_effect_node(EffectType::Split).expect("split effect should instantiate");
    let _error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Split.property_path("split"),
            value: PropertyValue::Float(251.0),
        })
        .expect_err("a split above 250 px must be rejected");
    // The author surface declares no coordinate range, so an absurd point is
    // rejected by the builder instead of by the property schema.
    let far = author_split(&[(
        "point_a_x",
        PropertyValue::Float(crate::SPLIT_MAX_COORDINATE * 2.0),
    )]);
    let _error = build_effect_render_graph(&[far], tt(0), TEST_WORKING_SPACE)
        .expect_err("a point beyond the declared coordinate range must fail to build");
}

#[test]
fn split_authored_state_survives_project_serialization_round_trip() {
    let effect = author_split(&[
        ("point_a_x", PropertyValue::Float(1.25)),
        ("point_b_y", PropertyValue::Float(9.75)),
        ("split", PropertyValue::Float(7.5)),
    ]);
    let encoded = serde_json::to_string(&effect).expect("split effect should serialize");
    let restored: EffectNode = serde_json::from_str(&encoded).expect("split effect should parse");
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("restored split should compile");
    let grade = split_op(&graph).expect("split node should exist");
    assert_eq!(grade.point_a(), [1.25, 128.0]);
    assert_eq!(grade.point_b(), [192.0, 9.75]);
    assert_eq!(grade.split_pixels(), 7.5);
}

fn bulge_op(graph: &EffectRenderGraph) -> Option<crate::BulgeGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Bulge { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Bulge { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_bulge(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Bulge).expect("bulge effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Bulge.property_path(parameter),
                value: value.clone(),
            })
            .expect("bulge parameter should be assignable");
    }
    effect
}

#[test]
fn bulge_defaults_reach_the_operation() {
    let effect =
        instantiate_effect_node(EffectType::Bulge).expect("bulge effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("default bulge should compile");
    let grade = bulge_op(&graph).expect("bulge node should exist");
    assert_eq!(grade.radius(), [50.0, 50.0]);
    assert_eq!(grade.centre(), [128.0, 128.0]);
    assert_eq!(grade.height(), 1.0);
    assert_eq!(grade.taper_radius(), 0.0);
    assert!(!grade.antialias());
    assert!(!grade.pinned());
}

#[test]
fn bulge_graph_reaches_a_single_gpu_pass_and_accounts_for_the_source_copy() {
    let effect = author_bulge(&[
        ("radius_x", PropertyValue::Float(4.)),
        ("radius_y", PropertyValue::Float(1.)),
        ("centre_x", PropertyValue::Float(4.)),
        ("centre_y", PropertyValue::Float(0.)),
        ("height", PropertyValue::Float(1.)),
    ]);
    let graph = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE).unwrap();
    assert_eq!(
        graph.execution_envelope().aggregate().roi_propagation,
        crate::EffectRoiPropagation::FullFrame
    );
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    let [crate::EffectGpuStage::Spatial { pass, .. }] = pipeline.stages() else {
        panic!("expected a single bulge pass")
    };
    let crate::EffectGpuSpatialPass::Bulge { grade } = pass else {
        panic!("unexpected pass {pass:?}")
    };
    assert_eq!(
        (pass.horizontal_halo(), pass.vertical_halo()),
        (u32::MAX, u32::MAX)
    );
    let op = EffectRenderOp::Bulge { grade: *grade };
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 1);
    let mut input = [[0., 4., 0., 0.]; 9];
    input[4] = [2., 0., -1., 1.];
    let output =
        crate::apply_compiled_effect_graph_rgba_f32(emboss_view(&input), &graph, 0).unwrap();
    let p = output.pixels()[5];
    assert_eq!(&p[..3], &[2., 0., -1.]);
    assert!(p[3] > 0. && p[3] < 1.);
}

#[test]
fn bulge_authored_state_reaches_the_operation() {
    let effect = author_bulge(&[
        ("radius_x", PropertyValue::Float(20.0)),
        ("radius_y", PropertyValue::Float(30.0)),
        ("centre_x", PropertyValue::Float(10.0)),
        ("centre_y", PropertyValue::Float(12.0)),
        ("height", PropertyValue::Float(-1.5)),
        ("taper_radius", PropertyValue::Float(4.0)),
        ("antialias", PropertyValue::Enum("on".to_string())),
        ("pinned", PropertyValue::Enum("on".to_string())),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("authored bulge should compile");
    let grade = bulge_op(&graph).expect("bulge node should exist");
    assert_eq!(grade.radius(), [20.0, 30.0]);
    assert_eq!(grade.centre(), [10.0, 12.0]);
    assert_eq!(grade.height(), -1.5);
    assert_eq!(grade.taper_radius(), 4.0);
    assert!(grade.antialias());
    assert!(grade.pinned());
}

#[test]
fn bulge_zero_height_compiles_to_identity() {
    let effect = author_bulge(&[("height", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("flat bulge should compile");
    assert!(bulge_op(&graph).is_none(), "a flat bulge adds no node");
    assert_eq!(graph.nodes.len(), 1, "only the source node remains");
}

#[test]
fn bulge_rejects_author_values_outside_the_declared_ranges() {
    let mut effect =
        instantiate_effect_node(EffectType::Bulge).expect("bulge effect should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Bulge.property_path("height"),
            value: PropertyValue::Float(5.0),
        })
        .expect_err("a height above four must be rejected");
    let _ = error;

    let mut radius =
        instantiate_effect_node(EffectType::Bulge).expect("bulge effect should instantiate");
    let error = radius
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Bulge.property_path("radius_x"),
            value: PropertyValue::Float(8_001.0),
        })
        .expect_err("a radius above eight thousand must be rejected");
    let _ = error;
}

#[test]
fn bulge_authored_state_survives_project_serialization_round_trip() {
    let effect = author_bulge(&[
        ("radius_x", PropertyValue::Float(64.0)),
        ("height", PropertyValue::Float(2.0)),
        ("pinned", PropertyValue::Enum("on".to_string())),
    ]);
    let encoded = serde_json::to_string(&effect).expect("effect should serialize");
    let decoded: EffectNode = serde_json::from_str(&encoded).expect("effect should deserialize");
    let graph = build_effect_render_graph(&[decoded], tt(0), TEST_WORKING_SPACE)
        .expect("restored bulge should compile");
    let grade = bulge_op(&graph).expect("bulge node should exist");
    assert_eq!(grade.radius(), [64.0, 50.0]);
    assert_eq!(grade.height(), 2.0);
    assert!(grade.pinned());
}

fn flip_op(graph: &EffectRenderGraph) -> Option<crate::FlipGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Flip { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Flip { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_flip(parameter: &str, value: PropertyValue) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Flip).expect("flip node should be instantiable");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Flip.property_path(parameter),
            value,
        })
        .expect("authored value should be accepted");
    effect
}

#[test]
fn flip_defaults_reach_the_operation() {
    let effect =
        instantiate_effect_node(EffectType::Flip).expect("flip node should be instantiable");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("default graph should build");
    let grade = flip_op(&graph).expect("the default blend is a full flip");
    assert_eq!(grade.axis(), crate::FlipAxis::Horizontal);
    assert_eq!(grade.centre(), [128.0, 128.0]);
    assert!((grade.blend() - 1.0).abs() <= 1e-6);
}

#[test]
fn flip_project_defaults_follow_the_actual_raster_without_reinterpreting_legacy_centres() {
    let geometry = EffectProjectGeometry::new(1920, 1080, SampleAspectRatio::SQUARE).unwrap();
    let mut node =
        instantiate_effect_node_with_project_geometry(EffectType::Flip, geometry).unwrap();
    node.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: EffectType::Flip.property_path("axis"),
        value: PropertyValue::Enum("vertical".into()),
    })
    .unwrap();
    let serialized = serde_json::to_string(&node).unwrap();
    let saved: EffectNode = serde_json::from_str(&serialized).unwrap();
    let compile =
        |node| compile_clip_effect_graph(&[node], &[], tt(0), TEST_WORKING_SPACE).unwrap();
    let graph = compile(saved.clone());
    assert_eq!(
        graph.execution_envelope().aggregate().roi_propagation,
        crate::EffectRoiPropagation::FullFrame
    );
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    let [crate::EffectGpuStage::Spatial {
        pass: crate::EffectGpuSpatialPass::Flip { grade }, ..
    }] = pipeline.stages()
    else {
        panic!("expected one flip pass");
    };
    assert_eq!(grade.centre(), [959.5, 539.5]);
    assert!(grade.is_frame_permutation());
    let op = EffectRenderOp::Flip { grade: *grade };
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 0);
    let input = std::array::from_fn::<_, 9, _>(|i| [i as f32, -1., 3., 1.]);
    let run = |graph: &crate::CompiledEffectGraph| {
        crate::apply_compiled_effect_graph_rgba_f32(emboss_view(&input), graph, 0).unwrap()
    };
    let output = run(&graph);
    assert!(output.pixels().iter().eq(input.iter().rev()));

    // Same values on a saved, unbound instance are absolute input pixels.
    node.params = serde_json::json!({});
    let legacy = compile(node);
    assert_ne!(legacy.semantic_fingerprint(), graph.semantic_fingerprint());
    assert_eq!(run(&legacy).pixels(), &[input[8]; 9]);
    let mut moved = saved;
    moved
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Flip.property_path("centre_x"),
            value: PropertyValue::Float(479.5),
        })
        .unwrap();
    // Quarter-frame at the authoring resolution projects to x=1.75 here.
    let moved = compile(moved);
    assert_eq!(run(&moved).pixels()[0][0], 3.5);
}

#[test]
fn flip_rejects_a_corrupt_reference_grid_instead_of_switching_coordinate_spaces() {
    for bad in [
        serde_json::json!([0, 2]),
        serde_json::json!([2]),
        serde_json::json!([1, -1]),
        serde_json::Value::Null,
    ] {
        let mut node = instantiate_effect_node(EffectType::Flip).unwrap();
        node.params["flip_reference_grid_v1"] = bad;
        assert!(matches!(
            build_effect_render_graph(&[node], tt(0), TEST_WORKING_SPACE),
            Err(EffectGraphBuildError::InvalidAuthorState { .. })
        ));
    }
}

#[test]
fn flip_authored_state_reaches_the_operation() {
    let mut effect = author_flip("axis", PropertyValue::Enum("both".to_string()));
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Flip.property_path("centre_x"),
            value: PropertyValue::Float(40.0),
        })
        .expect("the centre is accepted");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Flip.property_path("centre_y"),
            value: PropertyValue::Float(12.5),
        })
        .expect("the centre is accepted");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Flip.property_path("blend_with_original"),
            value: PropertyValue::Float(25.0),
        })
        .expect("the blend is accepted");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored graph should build");
    let grade = flip_op(&graph).expect("a quarter blend still emits a node");
    assert_eq!(grade.axis(), crate::FlipAxis::Both);
    assert_eq!(grade.centre(), [40.0, 12.5]);
    assert!((grade.blend() - 0.25).abs() <= 1e-6);
}

#[test]
fn flip_zero_blend_compiles_to_identity() {
    let effect = author_flip("blend_with_original", PropertyValue::Float(0.0));
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("a zero blend graph should build");
    assert!(
        flip_op(&graph).is_none(),
        "a zero blend leaves the frame untouched"
    );
}

#[test]
fn flip_rejects_author_values_outside_the_declared_ranges() {
    let mut effect =
        instantiate_effect_node(EffectType::Flip).expect("flip node should be instantiable");
    let outside = effect.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: EffectType::Flip.property_path("blend_with_original"),
        value: PropertyValue::Float(101.0),
    });
    assert!(outside.is_err(), "the blend is bounded by the schema");

    let mut unknown =
        instantiate_effect_node(EffectType::Flip).expect("flip node should be instantiable");
    let rejected = unknown.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: EffectType::Flip.property_path("axis"),
        value: PropertyValue::Enum("diagonal".to_string()),
    });
    assert!(rejected.is_err(), "an undeclared axis option is rejected");
}

#[test]
fn flip_authored_state_survives_serialization_round_trip() {
    let mut effect = author_flip("axis", PropertyValue::Enum("vertical".to_string()));
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Flip.property_path("blend_with_original"),
            value: PropertyValue::Float(60.0),
        })
        .expect("the blend is accepted");
    let json = serde_json::to_string(&effect).expect("the node serialises");
    let restored: EffectNode = serde_json::from_str(&json).expect("the node restores");
    assert_eq!(restored, effect);
}

fn ripple_op(graph: &EffectRenderGraph) -> Option<crate::RippleGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Ripple { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Ripple { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_ripple(parameter: &str, value: PropertyValue) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Ripple).expect("ripple node should be instantiable");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Ripple.property_path(parameter),
            value,
        })
        .expect("authored value should be accepted");
    effect
}

#[test]
fn ripple_defaults_compile_to_identity() {
    let effect =
        instantiate_effect_node(EffectType::Ripple).expect("ripple node should be instantiable");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default graph should build");
    assert!(
        ripple_op(&graph).is_none(),
        "a zero radius leaves the frame untouched"
    );
}

#[test]
fn ripple_authored_state_reaches_the_operation() {
    let mut effect = author_ripple("radius", PropertyValue::Float(50.0));
    for (parameter, value) in [
        ("centre_x", 40.0),
        ("centre_y", 12.5),
        ("wave_width", 30.0),
        ("wave_height", 12.0),
        ("phase", 0.25),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Ripple.property_path(parameter),
                value: PropertyValue::Float(value),
            })
            .expect("the value is accepted");
    }
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Ripple.property_path("wave_type"),
            value: PropertyValue::Enum("symmetric".to_string()),
        })
        .expect("the wave type is accepted");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored graph should build");
    let grade = ripple_op(&graph).expect("a non-zero radius emits a node");
    assert!((grade.radius_percent() - 50.0).abs() <= 1e-6);
    assert_eq!(grade.centre(), [40.0, 12.5]);
    assert_eq!(grade.wave_type(), crate::RippleType::Symmetric);
    assert!((grade.wave_width() - 30.0).abs() <= 1e-6);
    assert!((grade.wave_height() - 12.0).abs() <= 1e-6);
    assert!((grade.phase_turns() - 0.25).abs() <= 1e-6);
}

#[test]
fn ripple_wave_speed_folds_the_frame_time_into_the_phase() {
    let mut effect = author_ripple("radius", PropertyValue::Float(40.0));
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Ripple.property_path("wave_speed"),
            value: PropertyValue::Float(2.0),
        })
        .expect("the wave speed is accepted");
    // Two turns per second for 0.2 s advance the phase by 0.4 turns.
    let graph = build_effect_render_graph(&[effect], tt(5), TEST_WORKING_SPACE)
        .expect("the animated graph should build");
    let grade = ripple_op(&graph).expect("a non-zero radius emits a node");
    assert!((grade.phase_turns() - 0.4).abs() <= 1e-6);
}

#[test]
fn ripple_rejects_author_values_outside_the_declared_ranges() {
    let mut effect =
        instantiate_effect_node(EffectType::Ripple).expect("ripple node should be instantiable");
    let outside = effect.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: EffectType::Ripple.property_path("radius"),
        value: PropertyValue::Float(101.0),
    });
    assert!(outside.is_err(), "the radius is bounded by the schema");

    let mut unknown =
        instantiate_effect_node(EffectType::Ripple).expect("ripple node should be instantiable");
    let rejected = unknown.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: EffectType::Ripple.property_path("wave_type"),
        value: PropertyValue::Enum("triangular".to_string()),
    });
    assert!(rejected.is_err(), "an undeclared wave type is rejected");
}

#[test]
fn ripple_authored_state_survives_serialization_round_trip() {
    let mut effect = author_ripple("radius", PropertyValue::Float(75.0));
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Ripple.property_path("wave_type"),
            value: PropertyValue::Enum("symmetric".to_string()),
        })
        .expect("the wave type is accepted");
    let json = serde_json::to_string(&effect).expect("the node serialises");
    let restored: EffectNode = serde_json::from_str(&json).expect("the node restores");
    assert_eq!(restored, effect);
}

fn wave_warp_op(graph: &EffectRenderGraph) -> Option<crate::WaveWarpGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::WaveWarp { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::WaveWarp { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_wave_warp(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::WaveWarp)
        .expect("the wave warp effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::WaveWarp.property_path(parameter),
                value: value.clone(),
            })
            .expect("the wave warp parameter should be assignable");
    }
    effect
}

#[test]
fn wave_warp_noise_advances_over_whole_turns_and_hashes_the_exact_projection() {
    let signature = |grade| {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        EffectRenderOp::WaveWarp { grade }.hash_signature(&mut h);
        std::hash::Hasher::finish(&h)
    };
    let at = |kind: &str, speed: f32, frame| {
        let node = author_wave_warp(&[
            ("wave_type", PropertyValue::Enum(kind.into())),
            ("wave_speed", PropertyValue::Float(speed)),
            ("wave_width", PropertyValue::Float(4.)),
        ]);
        let graph = build_effect_render_graph(&[node], tt(frame), TEST_WORKING_SPACE).unwrap();
        wave_warp_op(&graph).unwrap()
    };
    for kind in ["noise", "smooth_noise"] {
        let start = at(kind, 1., 0);
        let original: Vec<_> = (0..128).map(|i| [i as f32, 0., 0., 1.]).collect();
        let mut base = original.clone();
        assert!(crate::wave_warp_frame_f32(&mut base, 128, 1, start));
        for speed in [-1., 1.] {
            let next = at(kind, speed, 25);
            assert_ne!(signature(start), signature(next));
            let mut frame = original.clone();
            assert!(crate::wave_warp_frame_f32(&mut frame, 128, 1, next));
            for (i, pixel) in frame.iter().enumerate().take(112).skip(16) {
                let prev = (i as i32 - 4 * speed as i32) as usize;
                assert!((pixel[0] - base[prev][0] - 4. * speed).abs() < 2e-5);
            }
        }
    }
    assert_eq!(signature(at("sine", 1., 0)), signature(at("sine", 1., 25)));
    let make = |degrees| {
        crate::WaveWarpGrade::new(
            crate::WaveType::Sine,
            10.,
            1.,
            degrees,
            0.,
            crate::WavePin::None,
            crate::WaveQuality::Low,
        )
        .unwrap()
    };
    let a = make(230.);
    let b = make(f32::from_bits(230f32.to_bits() + 1));
    assert_eq!(a.gpu_controls(), b.gpu_controls());
    assert_ne!(signature(a), signature(b));
}

#[test]
fn wave_warp_compiles_to_one_full_frame_pass_with_private_cpu_output() {
    let effect = author_wave_warp(&[("wave_speed", PropertyValue::Float(-1.0))]);
    let compiled =
        crate::compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE).unwrap();
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&compiled).unwrap();
    let [crate::EffectGpuStage::Spatial { pass, node_id }] = pipeline.stages() else {
        panic!("expected one wave warp draw")
    };
    assert_eq!(
        compiled.node_execution_modes(*node_id),
        Some(crate::EffectExecutionModes::CPU_F32.union(crate::EffectExecutionModes::GPU_F32))
    );
    let grade = wave_warp_op(compiled.graph()).unwrap();
    assert_eq!(pass, &crate::EffectGpuSpatialPass::WaveWarp { grade });
    assert_eq!(
        (pass.horizontal_halo(), pass.vertical_halo()),
        (u32::MAX, u32::MAX)
    );
    assert_eq!(
        crate::adjustment::render_op_tile_scratch_bytes(
            &EffectRenderOp::WaveWarp { grade },
            4096,
            2160
        ),
        65536
    );
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&EffectRenderOp::WaveWarp { grade }),
        1
    );
}

#[test]
fn wave_warp_defaults_reach_the_operation() {
    let effect = instantiate_effect_node(EffectType::WaveWarp)
        .expect("the wave warp effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default wave warp should compile");
    let grade = wave_warp_op(&graph).expect("the non-zero default height emits a node");
    assert_eq!(grade.wave_type(), crate::WaveType::Sine);
    assert!((grade.wave_height() - 10.0).abs() <= 1e-6);
    assert!((grade.wave_width() - 40.0).abs() <= 1e-6);
    assert!((grade.direction_degrees() - 90.0).abs() <= 1e-6);
    assert!(grade.phase_turns().abs() <= 1e-6);
    assert_eq!(grade.pin(), crate::WavePin::None);
    assert_eq!(grade.quality(), crate::WaveQuality::Low);
}

#[test]
fn wave_warp_authored_state_reaches_the_operation() {
    let effect = author_wave_warp(&[
        ("wave_type", PropertyValue::Enum("triangle".to_string())),
        ("wave_height", PropertyValue::Float(12.5)),
        ("wave_width", PropertyValue::Float(33.0)),
        ("direction", PropertyValue::Float(30.0)),
        ("wave_speed", PropertyValue::Float(0.0)),
        ("phase", PropertyValue::Float(90.0)),
        ("pin", PropertyValue::Enum("all_edges".to_string())),
        ("quality", PropertyValue::Enum("high".to_string())),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored graph should build");
    let grade = wave_warp_op(&graph).expect("the authored graph emits a node");
    assert_eq!(grade.wave_type(), crate::WaveType::Triangle);
    assert!((grade.wave_height() - 12.5).abs() <= 1e-6);
    assert!((grade.wave_width() - 33.0).abs() <= 1e-6);
    assert!((grade.direction_degrees() - 30.0).abs() <= 1e-6);
    assert!((grade.phase_turns() - 0.25).abs() <= 1e-6);
    assert_eq!(grade.pin(), crate::WavePin::AllEdges);
    assert_eq!(grade.quality(), crate::WaveQuality::High);
}

#[test]
fn wave_warp_speed_folds_the_frame_time_into_the_phase() {
    let effect = author_wave_warp(&[
        ("wave_speed", PropertyValue::Float(2.0)),
        ("phase", PropertyValue::Float(0.0)),
    ]);
    // Two turns per second for 0.2 s advance the phase by 0.4 turns.
    let graph = build_effect_render_graph(&[effect], tt(5), TEST_WORKING_SPACE)
        .expect("the animated graph should build");
    let grade = wave_warp_op(&graph).expect("the animated graph emits a node");
    assert!((grade.phase_turns() - 0.4).abs() <= 1e-6);
}

#[test]
fn wave_warp_zero_height_compiles_to_identity() {
    let effect = author_wave_warp(&[("wave_height", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the identity graph should build");
    assert!(wave_warp_op(&graph).is_none());
}

#[test]
fn wave_warp_rejects_author_values_outside_the_declared_ranges() {
    let mut effect = instantiate_effect_node(EffectType::WaveWarp)
        .expect("the wave warp effect should instantiate");
    let outside = effect.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: EffectType::WaveWarp.property_path("wave_height"),
        value: PropertyValue::Float(32_001.0),
    });
    assert!(
        outside.is_err(),
        "the crest height is bounded by the schema"
    );

    let mut unknown = instantiate_effect_node(EffectType::WaveWarp)
        .expect("the wave warp effect should instantiate");
    let rejected = unknown.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: EffectType::WaveWarp.property_path("pin"),
        value: PropertyValue::Enum("diagonal".to_string()),
    });
    assert!(rejected.is_err(), "an undeclared pin is rejected");
}

#[test]
fn wave_warp_authored_state_survives_serialization_round_trip() {
    let effect = author_wave_warp(&[
        ("wave_type", PropertyValue::Enum("noise".to_string())),
        ("wave_height", PropertyValue::Float(-7.5)),
    ]);
    let json = serde_json::to_string(&effect).expect("the node serialises");
    let restored: EffectNode = serde_json::from_str(&json).expect("the node restores");
    assert_eq!(restored, effect);
}

fn transform_op(graph: &EffectRenderGraph) -> Option<crate::TransformGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Transform { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Transform { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_transform(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::Transform)
        .expect("the transform effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Transform.property_path(parameter),
                value: value.clone(),
            })
            .expect("the transform parameter should be assignable");
    }
    effect
}

#[test]
fn transform_defaults_compile_to_identity() {
    let effect = instantiate_effect_node(EffectType::Transform)
        .expect("the transform effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default transform should compile");
    assert!(transform_op(&graph).is_none());
}

#[test]
fn transform_authored_state_reaches_the_operation() {
    let effect = author_transform(&[
        ("anchor_x", PropertyValue::Float(12.5)),
        ("anchor_y", PropertyValue::Float(-3.0)),
        ("position_x", PropertyValue::Float(7.0)),
        ("position_y", PropertyValue::Float(-4.5)),
        ("uniform_scale", PropertyValue::Float(90.0)),
        ("scale_width", PropertyValue::Float(110.0)),
        ("scale_height", PropertyValue::Float(80.0)),
        ("skew", PropertyValue::Float(12.0)),
        ("skew_axis", PropertyValue::Float(45.0)),
        ("rotation", PropertyValue::Float(30.0)),
        ("opacity", PropertyValue::Float(60.0)),
        (
            "use_composition_shutter",
            PropertyValue::Enum("on".to_string()),
        ),
        ("shutter_angle", PropertyValue::Float(200.0)),
        ("sampling", PropertyValue::Enum("high".to_string())),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored graph should build");
    let grade = transform_op(&graph).expect("the authored graph emits a node");
    assert_eq!(grade.anchor(), [12.5, -3.0]);
    assert_eq!(grade.position(), [7.0, -4.5]);
    assert!((grade.uniform_scale() - 90.0).abs() <= 1e-6);
    assert!((grade.scale_width() - 110.0).abs() <= 1e-6);
    assert!((grade.scale_height() - 80.0).abs() <= 1e-6);
    assert!((grade.skew_degrees() - 12.0).abs() <= 1e-6);
    assert!((grade.skew_axis_degrees() - 45.0).abs() <= 1e-6);
    assert!((grade.rotation_degrees() - 30.0).abs() <= 1e-6);
    assert!((grade.opacity_percent() - 60.0).abs() <= 1e-6);
    assert!(grade.use_composition_shutter());
    assert!((grade.shutter_angle_degrees() - 200.0).abs() <= 1e-6);
    assert_eq!(grade.sampling(), crate::TransformSampling::High);
}

#[test]
fn transform_any_single_deviation_still_emits_a_node() {
    for (parameter, value) in [
        ("anchor_x", PropertyValue::Float(1.0)),
        ("position_y", PropertyValue::Float(-1.0)),
        ("uniform_scale", PropertyValue::Float(99.0)),
        ("scale_width", PropertyValue::Float(101.0)),
        ("scale_height", PropertyValue::Float(99.5)),
        ("skew", PropertyValue::Float(0.5)),
        ("rotation", PropertyValue::Float(0.25)),
        ("opacity", PropertyValue::Float(99.0)),
    ] {
        let effect = author_transform(&[(parameter, value)]);
        let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect("the deviating graph should build");
        assert!(
            transform_op(&graph).is_some(),
            "{parameter} must not be elided"
        );
    }
}

#[test]
fn transform_rejects_author_values_outside_the_declared_ranges() {
    let mut effect = instantiate_effect_node(EffectType::Transform)
        .expect("the transform effect should instantiate");
    let outside = effect.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: EffectType::Transform.property_path("skew"),
        value: PropertyValue::Float(89.5),
    });
    assert!(outside.is_err(), "the skew angle is bounded by the schema");

    let mut unknown = instantiate_effect_node(EffectType::Transform)
        .expect("the transform effect should instantiate");
    let rejected = unknown.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: EffectType::Transform.property_path("sampling"),
        value: PropertyValue::Enum("ultra".to_string()),
    });
    assert!(
        rejected.is_err(),
        "an undeclared sampling option is rejected"
    );
}

#[test]
fn transform_authored_state_survives_serialization_round_trip() {
    let effect = author_transform(&[
        ("rotation", PropertyValue::Float(-45.0)),
        ("sampling", PropertyValue::Enum("normal".to_string())),
    ]);
    let json = serde_json::to_string(&effect).expect("the node serialises");
    let restored: EffectNode = serde_json::from_str(&json).expect("the node restores");
    assert_eq!(restored, effect);
}

fn corner_pin_op(graph: &EffectRenderGraph) -> Option<crate::CornerPinGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::CornerPin { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::CornerPin { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_corner_pin(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::CornerPin)
        .expect("the corner pin effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::CornerPin.property_path(parameter),
                value: value.clone(),
            })
            .expect("the corner pin parameter should be assignable");
    }
    effect
}

#[test]
fn corner_pin_defaults_compile_to_no_node() {
    let effect = instantiate_effect_node(EffectType::CornerPin)
        .expect("the corner pin effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default corner pin should compile");
    assert!(corner_pin_op(&graph).is_none());
}

#[test]
fn corner_pin_authored_quad_reaches_the_operation_and_hits_the_corners() {
    let effect = author_corner_pin(&[
        ("top_left_x", PropertyValue::Float(0.1)),
        ("top_left_y", PropertyValue::Float(0.2)),
        ("top_right_x", PropertyValue::Float(1.05)),
        ("top_right_y", PropertyValue::Float(-0.05)),
        ("bottom_left_x", PropertyValue::Float(0.15)),
        ("bottom_left_y", PropertyValue::Float(0.85)),
        ("bottom_right_x", PropertyValue::Float(0.95)),
        ("bottom_right_y", PropertyValue::Float(1.1)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored graph should build");
    let grade = corner_pin_op(&graph).expect("the authored graph emits a node");
    assert_eq!(
        grade.corners(),
        [[0.1, 0.2], [1.05, -0.05], [0.15, 0.85], [0.95, 1.1]]
    );
    let matrix = grade.homography(64, 64).expect("the quad is non-degenerate");
    for (source, expected) in [
        ([0.0, 0.0], grade.top_left()),
        ([1.0, 0.0], grade.top_right()),
        ([0.0, 1.0], grade.bottom_left()),
        ([1.0, 1.0], grade.bottom_right()),
    ] {
        let projected = project(&matrix, source[0], source[1]);
        assert!((projected[0] - expected[0] as f64).abs() <= 1e-5);
        assert!((projected[1] - expected[1] as f64).abs() <= 1e-5);
    }
}

#[test]
fn corner_pin_swapped_corners_mirror_the_quad() {
    let effect = author_corner_pin(&[
        ("top_left_x", PropertyValue::Float(1.0)),
        ("top_left_y", PropertyValue::Float(0.0)),
        ("top_right_x", PropertyValue::Float(0.0)),
        ("top_right_y", PropertyValue::Float(0.0)),
        ("bottom_left_x", PropertyValue::Float(1.0)),
        ("bottom_left_y", PropertyValue::Float(1.0)),
        ("bottom_right_x", PropertyValue::Float(0.0)),
        ("bottom_right_y", PropertyValue::Float(1.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the mirrored graph should build");
    let grade = corner_pin_op(&graph).expect("the mirrored graph emits a node");
    assert_eq!(
        grade.corners(),
        [[1.0, 0.0], [0.0, 0.0], [1.0, 1.0], [0.0, 1.0]]
    );
    let matrix = grade.homography(64, 64).expect("the quad is non-degenerate");
    let top_left = project(&matrix, 0.0, 0.0);
    let top_right = project(&matrix, 1.0, 0.0);
    assert!((top_left[0] - 1.0).abs() <= 1e-6);
    assert!(top_left[1].abs() <= 1e-6);
    assert!(top_right[0].abs() <= 1e-6);
    assert!(top_right[1].abs() <= 1e-6);
    // The mirrored homography reverses the orientation of the frame.
    assert!(matrix[0] * matrix[4] - matrix[1] * matrix[3] < 0.0);
}

#[test]
fn corner_pin_rejects_author_values_outside_the_declared_ranges() {
    let mut effect = instantiate_effect_node(EffectType::CornerPin)
        .expect("the corner pin effect should instantiate");
    let outside = effect.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: EffectType::CornerPin.property_path("bottom_left_x"),
        value: PropertyValue::Float(10.5),
    });
    assert!(
        outside.is_err(),
        "the author range is bounded by the schema"
    );

    let below = effect.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: EffectType::CornerPin.property_path("top_right_y"),
        value: PropertyValue::Float(-10.25),
    });
    assert!(below.is_err(), "the author range is bounded from below");
}

#[test]
fn corner_pin_authored_state_survives_serialization_round_trip() {
    let effect = author_corner_pin(&[
        ("top_left_x", PropertyValue::Float(-0.25)),
        ("top_left_y", PropertyValue::Float(0.125)),
        ("bottom_right_x", PropertyValue::Float(1.25)),
        ("bottom_right_y", PropertyValue::Float(0.875)),
    ]);
    let json = serde_json::to_string(&effect).expect("the node serialises");
    let restored: EffectNode = serde_json::from_str(&json).expect("the node restores");
    assert_eq!(restored, effect);
}

fn project(matrix: &[f64; 9], x: f64, y: f64) -> [f64; 2] {
    let third = matrix[6] * x + matrix[7] * y + matrix[8];
    [
        (matrix[0] * x + matrix[1] * y + matrix[2]) / third,
        (matrix[3] * x + matrix[4] * y + matrix[5]) / third,
    ]
}

fn brightness_contrast_op(graph: &EffectRenderGraph) -> Option<crate::BrightnessContrastGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::BrightnessContrast { grade },
            ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::BrightnessContrast { grade },
            ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_brightness_contrast(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::BrightnessContrast)
        .expect("the brightness contrast effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::BrightnessContrast.property_path(parameter),
                value: value.clone(),
            })
            .expect("the brightness contrast parameter should be assignable");
    }
    effect
}

#[test]
fn brightness_contrast_defaults_compile_to_identity() {
    let effect = instantiate_effect_node(EffectType::BrightnessContrast)
        .expect("the brightness contrast effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default brightness contrast should compile");
    assert!(brightness_contrast_op(&graph).is_none());
}

#[test]
fn brightness_contrast_authored_state_reaches_the_operation() {
    let effect = author_brightness_contrast(&[
        ("brightness", PropertyValue::Float(60.0)),
        ("contrast", PropertyValue::Float(50.0)),
        ("legacy", PropertyValue::Enum("on".to_string())),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored graph should build");
    let grade = brightness_contrast_op(&graph).expect("the authored graph emits a node");
    assert!((grade.brightness() - 60.0).abs() <= 1e-6);
    assert!((grade.contrast() - 50.0).abs() <= 1e-6);
    assert!(grade.legacy());
    // Half contrast is 2/3 of the way from -1 toward 1, i.e. a gain of 4/3.
    assert!((grade.gain() - 4.0 / 3.0).abs() <= 1e-6);
    assert!((grade.bias() - 0.2).abs() <= 1e-6);
}

#[test]
fn brightness_contrast_legacy_toggle_selects_the_clamping_path() {
    let modern = author_brightness_contrast(&[("brightness", PropertyValue::Float(30.0))]);
    let graph = build_effect_render_graph(&[modern], tt(0), TEST_WORKING_SPACE)
        .expect("the modern graph should build");
    let grade = brightness_contrast_op(&graph).expect("the modern graph emits a node");
    assert!(!grade.legacy());
    assert!((grade.gpu_controls().0[2]).abs() <= 1e-6);

    let legacy = author_brightness_contrast(&[
        ("brightness", PropertyValue::Float(30.0)),
        ("legacy", PropertyValue::Enum("on".to_string())),
    ]);
    let graph = build_effect_render_graph(&[legacy], tt(0), TEST_WORKING_SPACE)
        .expect("the legacy graph should build");
    let grade = brightness_contrast_op(&graph).expect("the legacy graph emits a node");
    assert!(grade.legacy());
    assert!((grade.gpu_controls().0[2] - 1.0).abs() <= 1e-6);
}

#[test]
fn brightness_contrast_rejects_author_values_outside_the_declared_ranges() {
    let mut effect = instantiate_effect_node(EffectType::BrightnessContrast)
        .expect("the brightness contrast effect should instantiate");
    let outside = effect.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: EffectType::BrightnessContrast.property_path("brightness"),
        value: PropertyValue::Float(151.0),
    });
    assert!(outside.is_err(), "the brightness is bounded by the schema");

    let outside = effect.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: EffectType::BrightnessContrast.property_path("contrast"),
        value: PropertyValue::Float(-100.5),
    });
    assert!(outside.is_err(), "the contrast is bounded by the schema");

    let unknown = effect.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: EffectType::BrightnessContrast.property_path("legacy"),
        value: PropertyValue::Enum("sometimes".to_string()),
    });
    assert!(unknown.is_err(), "an undeclared legacy key is rejected");
}

#[test]
fn brightness_contrast_authored_state_survives_serialization_round_trip() {
    let effect = author_brightness_contrast(&[
        ("brightness", PropertyValue::Float(12.5)),
        ("contrast", PropertyValue::Float(-25.0)),
        ("legacy", PropertyValue::Enum("on".to_string())),
    ]);
    let json = serde_json::to_string(&effect).expect("the node serialises");
    let restored: EffectNode = serde_json::from_str(&json).expect("the node restores");
    assert_eq!(restored, effect);
}

fn levels_op(graph: &EffectRenderGraph) -> Option<crate::LevelsGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Levels { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Levels { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_levels(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Levels).expect("the levels effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Levels.property_path(parameter),
                value: value.clone(),
            })
            .expect("the levels parameter should be assignable");
    }
    effect
}

#[test]
fn levels_defaults_compile_to_identity() {
    let effect =
        instantiate_effect_node(EffectType::Levels).expect("the levels effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default levels should compile");
    assert!(levels_op(&graph).is_none());
}

#[test]
fn levels_authored_state_reaches_the_operation() {
    let effect = author_levels(&[
        ("input_black", PropertyValue::Float(0.2)),
        ("input_white", PropertyValue::Float(0.85)),
        ("gamma", PropertyValue::Float(2.2)),
        ("output_black", PropertyValue::Float(0.05)),
        ("output_white", PropertyValue::Float(0.95)),
        ("channel", PropertyValue::Enum("red".to_string())),
        (
            "clip_output_black",
            PropertyValue::Enum("clamp_display".to_string()),
        ),
        (
            "clip_output_white",
            PropertyValue::Enum("clamp_output".to_string()),
        ),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored graph should build");
    let grade = levels_op(&graph).expect("the authored graph emits a node");
    assert!((grade.input_black() - 0.2).abs() <= 1e-6);
    assert!((grade.input_white() - 0.85).abs() <= 1e-6);
    assert!((grade.gamma() - 2.2).abs() <= 1e-6);
    assert!((grade.output_black() - 0.05).abs() <= 1e-6);
    assert!((grade.output_white() - 0.95).abs() <= 1e-6);
    assert_eq!(grade.channel(), crate::LevelsChannel::Red);
    assert_eq!(grade.clip_output_black(), crate::LevelsClip::ClampDisplay);
    assert_eq!(grade.clip_output_white(), crate::LevelsClip::ClampOutput);
    assert_eq!(grade.gpu_controls().0, [0.2, 0.85, 2.2, 0.05]);
    assert_eq!(grade.gpu_controls().1, [0.95, 2.0, 3.0, 2.0]);
}

#[test]
fn levels_channel_and_clip_menus_resolve_to_the_declared_keys() {
    let effect = author_levels(&[
        ("gamma", PropertyValue::Float(1.5)),
        ("channel", PropertyValue::Enum("alpha".to_string())),
        (
            "clip_output_black",
            PropertyValue::Enum("clamp_display".to_string()),
        ),
        (
            "clip_output_white",
            PropertyValue::Enum("clamp_display".to_string()),
        ),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored graph should build");
    let grade = levels_op(&graph).expect("the authored graph emits a node");
    assert_eq!(grade.channel(), crate::LevelsChannel::Alpha);
    assert_eq!(grade.clip_output_black(), crate::LevelsClip::ClampDisplay);
    assert_eq!(grade.clip_output_white(), crate::LevelsClip::ClampDisplay);

    let defaults = author_levels(&[("gamma", PropertyValue::Float(1.5))]);
    let graph = build_effect_render_graph(&[defaults], tt(0), TEST_WORKING_SPACE)
        .expect("the default menus should compile");
    let grade = levels_op(&graph).expect("the authored graph emits a node");
    assert_eq!(grade.channel(), crate::LevelsChannel::Rgb);
    assert_eq!(grade.clip_output_black(), crate::LevelsClip::Off);
    assert_eq!(grade.clip_output_white(), crate::LevelsClip::Off);
}

#[test]
fn levels_rejects_author_values_outside_the_declared_ranges() {
    let mut effect =
        instantiate_effect_node(EffectType::Levels).expect("the levels effect should instantiate");
    let outside = effect.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: EffectType::Levels.property_path("input_black"),
        value: PropertyValue::Float(10_000.5),
    });
    assert!(outside.is_err(), "the input black is bounded by the schema");

    let outside = effect.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: EffectType::Levels.property_path("gamma"),
        value: PropertyValue::Float(5.5),
    });
    assert!(outside.is_err(), "the gamma is bounded by the schema");

    let unknown = effect.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: EffectType::Levels.property_path("channel"),
        value: PropertyValue::Enum("luma".to_string()),
    });
    assert!(unknown.is_err(), "an undeclared channel key is rejected");

    let unknown = effect.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: EffectType::Levels.property_path("clip_output_black"),
        value: PropertyValue::Enum("clamp".to_string()),
    });
    assert!(unknown.is_err(), "an undeclared clipping key is rejected");

    let zero_gamma = author_levels(&[("gamma", PropertyValue::Float(0.0))]);
    let Err(error) = build_effect_render_graph(&[zero_gamma], tt(0), TEST_WORKING_SPACE) else {
        panic!("a zero gamma is rejected by the graph builder");
    };
    assert!(
        format!("{error}").contains("levels gamma"),
        "unexpected error: {error}"
    );
}

#[test]
fn levels_authored_state_survives_serialization_round_trip() {
    let effect = author_levels(&[
        ("input_black", PropertyValue::Float(0.1)),
        ("input_white", PropertyValue::Float(0.9)),
        ("gamma", PropertyValue::Float(1.8)),
        ("output_black", PropertyValue::Float(0.02)),
        ("output_white", PropertyValue::Float(0.98)),
        ("channel", PropertyValue::Enum("blue".to_string())),
        (
            "clip_output_black",
            PropertyValue::Enum("clamp_output".to_string()),
        ),
        (
            "clip_output_white",
            PropertyValue::Enum("clamp_display".to_string()),
        ),
    ]);
    let json = serde_json::to_string(&effect).expect("the node serialises");
    let restored: EffectNode = serde_json::from_str(&json).expect("the node restores");
    assert_eq!(restored, effect);
}

fn turbulent_displace_op(graph: &EffectRenderGraph) -> Option<crate::TurbulentDisplaceGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::TurbulentDisplace { grade },
            ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::TurbulentDisplace { grade },
            ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_turbulent_displace(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::TurbulentDisplace)
        .expect("the turbulent displace effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::TurbulentDisplace.property_path(parameter),
                value: value.clone(),
            })
            .expect("the turbulent displace parameter should be assignable");
    }
    effect
}

#[test]
fn turbulent_displace_defaults_compile_to_the_documented_operation() {
    // The default grade is not the identity: `amount` defaults to 50 px, so
    // the node must appear and carry exactly the documented defaults.
    let effect = instantiate_effect_node(EffectType::TurbulentDisplace)
        .expect("the turbulent displace effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default turbulent displace should compile");
    let grade = turbulent_displace_op(&graph).expect("the default grade emits a node");
    assert_eq!(grade.displacement(), crate::DisplacementType::Turbulent);
    assert_eq!(grade.amount(), 50.0);
    assert_eq!(grade.size(), 100.0);
    assert_eq!(grade.offset(), [128.0, 128.0]);
    assert_eq!(grade.complexity(), 1);
    assert_eq!(grade.evolution(), 0.0);
    assert!(!grade.cycle_evolution());
    assert_eq!(grade.cycle(), 1);
    assert_eq!(grade.random_seed(), 0);
    assert_eq!(grade.pin(), crate::DisplacePin::None);
    assert_eq!(grade.resize_layer(), 0.0);
    assert_eq!(grade.antialias(), crate::DisplaceAntialias::Low);
}

#[test]
fn turbulent_displace_authored_configuration_reaches_the_operation() {
    let effect = author_turbulent_displace(&[
        ("displacement", PropertyValue::Enum("bulge".to_string())),
        ("amount", PropertyValue::Float(120.0)),
        ("size", PropertyValue::Float(40.0)),
        ("offset_x", PropertyValue::Float(10.0)),
        ("offset_y", PropertyValue::Float(20.0)),
        ("complexity", PropertyValue::Int(3)),
        ("evolution", PropertyValue::Float(0.25)),
        ("cycle_evolution", PropertyValue::Bool(true)),
        ("cycle", PropertyValue::Int(4)),
        ("random_seed", PropertyValue::Int(77)),
        ("pin", PropertyValue::Enum("all_edges".to_string())),
        ("resize_layer", PropertyValue::Float(0.5)),
        ("antialias", PropertyValue::Enum("high".to_string())),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored graph should build");
    let grade = turbulent_displace_op(&graph).expect("the authored graph emits a node");
    assert_eq!(grade.displacement(), crate::DisplacementType::Bulge);
    assert!((grade.amount() - 120.0).abs() <= 1e-6);
    assert!((grade.size() - 40.0).abs() <= 1e-6);
    assert_eq!(grade.offset(), [10.0, 20.0]);
    assert_eq!(grade.complexity(), 3);
    assert!((grade.evolution() - 0.25).abs() <= 1e-6);
    assert!(grade.cycle_evolution());
    assert_eq!(grade.cycle(), 4);
    assert_eq!(grade.random_seed(), 77);
    assert_eq!(grade.pin(), crate::DisplacePin::AllEdges);
    assert!((grade.resize_layer() - 0.5).abs() <= 1e-6);
    assert_eq!(grade.antialias(), crate::DisplaceAntialias::High);
}

#[test]
fn turbulent_displace_zero_amount_compiles_to_no_node() {
    let effect = author_turbulent_displace(&[
        ("amount", PropertyValue::Float(0.0)),
        ("size", PropertyValue::Float(12.0)),
        ("complexity", PropertyValue::Int(4)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("a zero amount should compile");
    assert!(turbulent_displace_op(&graph).is_none());
}

#[test]
fn turbulent_displace_out_of_range_amount_is_rejected() {
    let mut effect = instantiate_effect_node(EffectType::TurbulentDisplace)
        .expect("the turbulent displace effect should instantiate");
    // The property contract rejects the value before the graph builder runs.
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::TurbulentDisplace.property_path("amount"),
            value: PropertyValue::Float(10_001.0),
        })
        .expect_err("an out-of-range amount must be rejected");
    let rendered = format!("{error:?}");
    assert!(rendered.contains("outside [-10000, 10000]"), "{rendered}");
}

#[test]
fn turbulent_displace_undeclared_displacement_key_is_rejected() {
    let mut effect = instantiate_effect_node(EffectType::TurbulentDisplace)
        .expect("the turbulent displace effect should instantiate");
    // The enum contract rejects the key before the graph builder runs.
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::TurbulentDisplace.property_path("displacement"),
            value: PropertyValue::Enum("mystery".to_string()),
        })
        .expect_err("an undeclared displacement key must be rejected");
    let rendered = format!("{error:?}");
    assert!(
        rendered.contains("unknown enum key `mystery`"),
        "{rendered}"
    );
}

fn deband_op(graph: &EffectRenderGraph) -> Option<crate::DebandGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Deband { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Deband { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_deband(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Deband).expect("the deband effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Deband.property_path(parameter),
                value: value.clone(),
            })
            .expect("the deband parameter should be assignable");
    }
    effect
}

#[test]
fn deband_defaults_compile_to_the_documented_operation() {
    // The default grade is not the identity: `radius` defaults to 3 px, so
    // the node must appear and carry exactly the documented defaults.
    let effect =
        instantiate_effect_node(EffectType::Deband).expect("the deband effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default deband should compile");
    let grade = deband_op(&graph).expect("the default grade emits a node");
    assert_eq!(grade.edge_threshold(), 0.025);
    assert_eq!(grade.radius(), 3.0);
    assert_eq!(grade.post_optimization(), 0.05);
    assert!(!grade.is_identity());
}

#[test]
fn deband_authored_configuration_reaches_the_operation() {
    let effect = author_deband(&[
        ("edge_threshold", PropertyValue::Float(0.25)),
        ("radius", PropertyValue::Float(12.5)),
        ("post_optimization", PropertyValue::Float(0.5)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored graph should build");
    let grade = deband_op(&graph).expect("the authored graph emits a node");
    assert_eq!(grade.edge_threshold(), 0.25);
    assert_eq!(grade.radius(), 12.5);
    assert_eq!(grade.post_optimization(), 0.5);
}

#[test]
fn deband_identity_compiles_to_no_node() {
    let effect = author_deband(&[
        ("radius", PropertyValue::Float(0.0)),
        ("post_optimization", PropertyValue::Float(0.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the identity grade should compile");
    assert!(deband_op(&graph).is_none());
}

#[test]
fn deband_zero_radius_still_emits_a_dither_node() {
    // The identity is exactly `radius == 0 && post_optimization == 0`: a zero
    // radius with dither is a real operation, not an identity.
    let effect = author_deband(&[
        ("radius", PropertyValue::Float(0.0)),
        ("post_optimization", PropertyValue::Float(0.5)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("a dithered identity radius should compile");
    let grade = deband_op(&graph).expect("the dither still emits a node");
    assert_eq!(grade.radius(), 0.0);
    assert_eq!(grade.post_optimization(), 0.5);
}

#[test]
fn deband_out_of_range_radius_is_rejected() {
    let mut effect =
        instantiate_effect_node(EffectType::Deband).expect("the deband effect should instantiate");
    // The property contract rejects the value before the graph builder runs.
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Deband.property_path("radius"),
            value: PropertyValue::Float(101.0),
        })
        .expect_err("an out-of-range radius must be rejected");
    let rendered = format!("{error:?}");
    assert!(rendered.contains("outside [0, 100]"), "{rendered}");
}

fn glow_op(graph: &EffectRenderGraph) -> Option<crate::GlowGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Glow { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Glow { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_glow(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Glow).expect("the glow effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Glow.property_path(parameter),
                value: value.clone(),
            })
            .expect("the glow parameter should be assignable");
    }
    effect
}

#[test]
fn glow_defaults_compile_to_the_documented_operation() {
    // The default grade is not the identity: `radius` defaults to 10 px and
    // `strength` to 1, so the node must appear and carry the defaults.
    let effect =
        instantiate_effect_node(EffectType::Glow).expect("the glow effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default glow should compile");
    let grade = glow_op(&graph).expect("the default grade emits a node");
    assert_eq!(grade.threshold(), 153.0);
    assert_eq!(grade.radius(), 10.0);
    assert_eq!(grade.strength(), 1.0);
    assert_eq!(grade.intensity(), 0.01);
    assert_eq!(grade.based_on(), crate::GlowBasedOn::Color);
    assert_eq!(grade.composite_original(), crate::GlowComposite::OnTop);
    assert_eq!(grade.operation(), crate::GlowOperation::Screen);
    assert_eq!(grade.colors(), crate::GlowColors::Original);
    assert_eq!(grade.color_loops(), 1.0);
    assert_eq!(grade.color_phase(), 0.0);
    assert_eq!(grade.midpoint(), 0.5);
    assert_eq!(grade.color_a(), [1.0, 1.0, 1.0]);
    assert_eq!(grade.color_b(), [0.0, 0.0, 0.0]);
    assert_eq!(grade.dimensions(), crate::GlowDimensions::Both);
    assert_eq!(
        grade.luminance_coefficients(),
        TEST_WORKING_SPACE.luminance_coefficients()
    );
    assert!(!grade.is_identity());
}

#[test]
fn legacy_glow_restores_the_color_menu_and_retains_authored_values() {
    let kind = EffectType::Glow;
    let based_on = kind.parameter_id("based_on").unwrap();
    for on_clip in [false, true] {
        let mut effect = author_glow(&[("threshold", PropertyValue::Float(90.0))]);
        assert!(effect.properties.remove_property(&kind.property_path("based_on")).is_some());
        if on_clip {
            effect.instantiate_for_clip("发光".to_owned());
        }
        let wire = serde_json::to_string(&effect).unwrap();
        let mut restored: EffectNode = serde_json::from_str(&wire).unwrap();
        let graph = build_effect_render_graph(&[restored.clone()], tt(0), TEST_WORKING_SPACE)
            .expect("legacy Glow still compiles");
        let grade = glow_op(&graph).unwrap();
        assert_eq!(grade.based_on(), crate::GlowBasedOn::Color);
        assert_eq!(grade.threshold(), 90.0);
        assert!(restored
            .set_static_value_by_parameter(&based_on, PropertyValue::Enum("color_and_alpha".into()))
            .is_err());
        restored
            .set_static_value_by_parameter(&based_on, PropertyValue::Enum("alpha".into()))
            .expect("the restored menu is editable");
        let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE).unwrap();
        assert_eq!(
            glow_op(&graph).unwrap().based_on(),
            crate::GlowBasedOn::Alpha
        );
    }
}

#[test]
fn authored_alpha_glow_lowers_and_creates_coverage_in_the_float_graph() {
    let effect = author_glow(&[
        ("based_on", PropertyValue::Enum("alpha".into())),
        ("radius", PropertyValue::Float(2.0)),
        ("strength", PropertyValue::Float(100.0)),
    ]);
    let compiled = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE).unwrap();
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&compiled).unwrap();
    let [crate::EffectGpuStage::Spatial {
        pass: crate::EffectGpuSpatialPass::Glow { grade }, ..
    }] = pipeline.stages()
    else {
        panic!("expected one Glow spatial stage");
    };
    assert_eq!(grade.based_on(), crate::GlowBasedOn::Alpha);
    let mut pixels = [[0.9, 0.0, 0.0, 0.0]; 21];
    pixels[5..16].fill([0.1, 0.2, 0.3, 1.0]);
    let output = crate::apply_compiled_effect_graph_rgba_f32(
        crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(21, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &pixels,
        ),
        &compiled,
        0,
    )
    .unwrap();
    assert_eq!(output.len(), pixels.len());
    assert_eq!(&output[4][..3], &[1.0; 3]);
    assert!(output[4][3] > 0.0);
    assert_eq!(output[10], pixels[10]);
    assert_eq!(output[0], pixels[0]);
}

#[test]
fn glow_authored_configuration_reaches_the_operation() {
    let effect = author_glow(&[
        ("threshold", PropertyValue::Float(90.0)),
        ("radius", PropertyValue::Float(12.0)),
        ("strength", PropertyValue::Float(120.0)),
        ("composite_original", PropertyValue::Float(2.0)),
        ("operation", PropertyValue::Float(17.0)),
        ("colors", PropertyValue::Float(2.0)),
        ("color_loops", PropertyValue::Float(3.0)),
        ("color_phase", PropertyValue::Float(120.0)),
        ("midpoint", PropertyValue::Float(0.25)),
        (
            "color_a",
            PropertyValue::Color(Color { r: 1.0, g: 0.25, b: 0.0, a: 1.0 }),
        ),
        (
            "color_b",
            PropertyValue::Color(Color { r: 0.0, g: 0.5, b: 2.0, a: 1.0 }),
        ),
        ("dimensions", PropertyValue::Float(1.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored graph should build");
    let grade = glow_op(&graph).expect("the authored graph emits a node");
    assert_eq!(grade.threshold(), 90.0);
    assert_eq!(grade.radius(), 12.0);
    assert_eq!(grade.strength(), 120.0);
    assert_eq!(grade.intensity(), 1.2);
    assert_eq!(grade.composite_original(), crate::GlowComposite::Behind);
    assert_eq!(grade.operation(), crate::GlowOperation::LinearDodge);
    assert_eq!(grade.operation().as_menu(), 17);
    assert_eq!(grade.colors(), crate::GlowColors::AAndB);
    assert_eq!(grade.color_loops(), 3.0);
    assert_eq!(grade.color_phase(), 120.0);
    assert_eq!(grade.midpoint(), 0.25);
    assert_eq!(grade.color_a(), [1.0, 0.25, 0.0]);
    assert_eq!(grade.color_b(), [0.0, 0.5, 2.0]);
    assert_eq!(grade.dimensions(), crate::GlowDimensions::Horizontal);
    assert_eq!(grade.dimensions().as_menu(), 1);
}

#[test]
fn glow_zero_radius_compiles_to_no_node() {
    let effect = author_glow(&[("radius", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the identity grade should compile");
    assert!(glow_op(&graph).is_none());
}

#[test]
fn glow_zero_strength_is_the_identity() {
    let effect = author_glow(&[("strength", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the identity grade should compile");
    assert!(glow_op(&graph).is_none());
}

#[test]
fn glow_menus_fail_closed_outside_their_authored_range() {
    assert_eq!(crate::GlowComposite::from_menu(0), None);
    assert_eq!(crate::GlowComposite::from_menu(4), None);
    assert_eq!(crate::GlowOperation::from_menu(0), None);
    assert_eq!(crate::GlowOperation::from_menu(26), None);
    assert_eq!(crate::GlowColors::from_menu(4), None);
    assert_eq!(crate::GlowDimensions::from_menu(4), None);
    let mut effect =
        instantiate_effect_node(EffectType::Glow).expect("the glow effect should instantiate");
    // The property contract rejects the value before the graph builder runs.
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Glow.property_path("operation"),
            value: PropertyValue::Float(26.0),
        })
        .expect_err("an out-of-range operation must be rejected");
    let rendered = format!("{error:?}");
    assert!(rendered.contains("outside [1, 25]"), "{rendered}");
}

#[test]
fn glow_authored_state_round_trips_through_serialization() {
    let effect = author_glow(&[
        ("threshold", PropertyValue::Float(90.0)),
        ("radius", PropertyValue::Float(12.0)),
        ("colors", PropertyValue::Float(3.0)),
        ("color_loops", PropertyValue::Float(3.0)),
        ("color_phase", PropertyValue::Float(120.0)),
        ("dimensions", PropertyValue::Float(2.0)),
    ]);
    let json = serde_json::to_string(&effect).expect("the node serialises");
    let restored: EffectNode = serde_json::from_str(&json).expect("the node restores");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("the restored glow should compile");
    let grade = glow_op(&graph).expect("the restored grade emits a node");
    assert_eq!(grade.colors(), crate::GlowColors::Cycle);
    assert_eq!(grade.color_loops(), 3.0);
    assert_eq!(grade.color_phase(), 120.0);
    assert_eq!(grade.dimensions(), crate::GlowDimensions::Vertical);
}

fn fractal_noise_op(graph: &EffectRenderGraph) -> Option<crate::FractalNoiseGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::FractalNoise { grade }, .. }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::FractalNoise { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_fractal_noise(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::FractalNoise)
        .expect("the fractal noise effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::FractalNoise.property_path(parameter),
                value: value.clone(),
            })
            .expect("the fractal noise parameter should be assignable");
    }
    effect
}

#[test]
fn fractal_noise_defaults_compile_to_the_documented_operation() {
    let effect = instantiate_effect_node(EffectType::FractalNoise)
        .expect("the fractal noise effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default fractal noise should compile");
    let grade = fractal_noise_op(&graph).expect("the default grade emits a node");
    assert_eq!(grade.fractal_type(), crate::FractalType::Basic);
    assert_eq!(grade.noise_type(), crate::FractalNoiseType::SoftLinear);
    assert!(!grade.invert());
    assert_eq!(grade.contrast(), 100.0);
    assert_eq!(grade.brightness(), 0.0);
    assert_eq!(grade.overflow(), crate::FractalOverflow::Clip);
    assert_eq!(grade.rotation(), 0.0);
    assert!(grade.uniform_scale());
    assert_eq!(grade.scale(), 100.0);
    assert_eq!(grade.scale_width(), 100.0);
    assert_eq!(grade.scale_height(), 100.0);
    assert_eq!(grade.offset_turbulence(), [0.0, 0.0]);
    assert!(!grade.perspective_offset());
    assert_eq!(grade.complexity(), 6);
    assert_eq!(grade.sub_influence(), 50.0);
    assert_eq!(grade.sub_scale(), 50.0);
    assert_eq!(grade.sub_rotation(), 0.0);
    assert_eq!(grade.sub_offset(), [0.0, 0.0]);
    assert_eq!(grade.centre_auxiliary(), 0.0);
    assert_eq!(grade.evolution(), 0.0);
    assert!(!grade.cycle_evolution());
    assert_eq!(grade.cycle(), 1);
    assert_eq!(grade.random_seed(), 0);
    assert_eq!(grade.opacity(), 100.0);
    assert_eq!(grade.blend_mode(), mondrian_core::BlendMode::Normal);
}

#[test]
fn fractal_noise_defaults_compile_to_a_non_identity_operation() {
    // A full-opacity normal blend over the source is a real operation, so the
    // default grade must not be elided by the builder.
    let effect = instantiate_effect_node(EffectType::FractalNoise)
        .expect("the fractal noise effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default fractal noise should compile");
    let grade = fractal_noise_op(&graph).expect("the default grade emits a node");
    assert!(!grade.is_identity());
}

#[test]
fn fractal_noise_authored_configuration_reaches_the_operation() {
    let effect = author_fractal_noise(&[
        (
            "fractal_type",
            PropertyValue::Enum("turbulent_sharp".to_string()),
        ),
        ("noise_type", PropertyValue::Enum("spline".to_string())),
        ("invert", PropertyValue::Bool(true)),
        ("contrast", PropertyValue::Float(175.0)),
        ("brightness", PropertyValue::Float(-20.0)),
        ("overflow", PropertyValue::Enum("soft_clamp".to_string())),
        ("rotation", PropertyValue::Float(45.0)),
        ("uniform_scale", PropertyValue::Bool(false)),
        ("scale", PropertyValue::Float(250.0)),
        ("scale_width", PropertyValue::Float(120.0)),
        ("scale_height", PropertyValue::Float(80.0)),
        (
            "offset_turbulence",
            PropertyValue::Vec2(glam::Vec2::new(200.0, -150.0)),
        ),
        ("perspective_offset", PropertyValue::Bool(true)),
        ("complexity", PropertyValue::Int(4)),
        ("sub_influence", PropertyValue::Float(60.0)),
        ("sub_scale", PropertyValue::Float(80.0)),
        ("sub_rotation", PropertyValue::Float(30.0)),
        (
            "sub_offset",
            PropertyValue::Vec2(glam::Vec2::new(2.0, -3.0)),
        ),
        ("centre_auxiliary", PropertyValue::Float(1.0)),
        ("evolution", PropertyValue::Float(90.0)),
        ("cycle_evolution", PropertyValue::Bool(true)),
        ("cycle", PropertyValue::Int(2)),
        ("random_seed", PropertyValue::Int(1234)),
        ("opacity", PropertyValue::Float(60.0)),
        ("blend_mode", PropertyValue::Enum("screen".to_string())),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored graph should build");
    let grade = fractal_noise_op(&graph).expect("the authored graph emits a node");
    assert_eq!(grade.fractal_type(), crate::FractalType::TurbulentSharp);
    assert_eq!(grade.noise_type(), crate::FractalNoiseType::Spline);
    assert!(grade.invert());
    assert_eq!(grade.contrast(), 175.0);
    assert_eq!(grade.brightness(), -20.0);
    assert_eq!(grade.overflow(), crate::FractalOverflow::SoftClamp);
    assert_eq!(grade.rotation(), 45.0);
    assert!(!grade.uniform_scale());
    assert_eq!(grade.scale(), 250.0);
    assert_eq!(grade.scale_width(), 120.0);
    assert_eq!(grade.scale_height(), 80.0);
    assert_eq!(grade.offset_turbulence(), [200.0, -150.0]);
    assert!(grade.perspective_offset());
    assert_eq!(grade.complexity(), 4);
    assert_eq!(grade.sub_influence(), 60.0);
    assert_eq!(grade.sub_scale(), 80.0);
    assert_eq!(grade.sub_rotation(), 30.0);
    assert_eq!(grade.sub_offset(), [2.0, -3.0]);
    assert_eq!(grade.centre_auxiliary(), 1.0);
    assert_eq!(grade.evolution(), 90.0);
    assert!(grade.cycle_evolution());
    assert_eq!(grade.cycle(), 2);
    assert_eq!(grade.random_seed(), 1234);
    assert_eq!(grade.opacity(), 60.0);
    assert_eq!(grade.blend_mode(), mondrian_core::BlendMode::Screen);
}

#[test]
fn fractal_noise_zero_opacity_compiles_to_no_node() {
    let effect = author_fractal_noise(&[("opacity", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the identity grade should compile");
    assert!(fractal_noise_op(&graph).is_none());
}

#[test]
fn fractal_noise_undeclared_keys_fail_closed() {
    assert_eq!(crate::FractalType::from_key("mystery"), None);
    assert_eq!(crate::FractalNoiseType::from_key("mystery"), None);
    assert_eq!(crate::FractalOverflow::from_key("mystery"), None);
    assert_eq!(crate::fractal_noise::blend_mode_from_key("mystery"), None);
    assert_eq!(
        crate::fractal_noise::blend_mode_from_key("normal"),
        Some(mondrian_core::BlendMode::Normal)
    );
    let mut effect = instantiate_effect_node(EffectType::FractalNoise)
        .expect("the fractal noise effect should instantiate");
    // The enum contract rejects the key before the graph builder runs.
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::FractalNoise.property_path("fractal_type"),
            value: PropertyValue::Enum("mystery".to_string()),
        })
        .expect_err("an undeclared fractal type key must be rejected");
    let rendered = format!("{error:?}");
    assert!(
        rendered.contains("unknown enum key `mystery`"),
        "{rendered}"
    );
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::FractalNoise.property_path("contrast"),
            value: PropertyValue::Float(401.0),
        })
        .expect_err("an out-of-range contrast must be rejected");
    let rendered = format!("{error:?}");
    assert!(rendered.contains("outside [0, 400]"), "{rendered}");
}

#[test]
fn fractal_noise_authored_state_round_trips_through_serialization() {
    let effect = author_fractal_noise(&[
        ("fractal_type", PropertyValue::Enum("swirly".to_string())),
        ("noise_type", PropertyValue::Enum("linear".to_string())),
        ("overflow", PropertyValue::Enum("wrap".to_string())),
        ("complexity", PropertyValue::Int(3)),
        ("blend_mode", PropertyValue::Enum("multiply".to_string())),
    ]);
    let json = serde_json::to_string(&effect).expect("the node serialises");
    let restored: EffectNode = serde_json::from_str(&json).expect("the node restores");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("the restored fractal noise should compile");
    let grade = fractal_noise_op(&graph).expect("the restored grade emits a node");
    assert_eq!(grade.fractal_type(), crate::FractalType::Swirly);
    assert_eq!(grade.noise_type(), crate::FractalNoiseType::Linear);
    assert_eq!(grade.overflow(), crate::FractalOverflow::Wrap);
    assert_eq!(grade.complexity(), 3);
    assert_eq!(grade.blend_mode(), mondrian_core::BlendMode::Multiply);
}

fn keylight_op(graph: &EffectRenderGraph) -> Option<crate::KeylightGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Keylight { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Keylight { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_keylight(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::Keylight)
        .expect("the keylight effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Keylight.property_path(parameter),
                value: value.clone(),
            })
            .expect("the keylight parameter should be assignable");
    }
    effect
}

#[test]
fn keylight_defaults_compile_to_the_documented_operation() {
    let effect = instantiate_effect_node(EffectType::Keylight)
        .expect("the keylight effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default keylight should compile");
    let grade = keylight_op(&graph).expect("the default grade emits a node");
    assert_eq!(grade.screen_color(), [0.0, 1.0, 0.0]);
    assert_eq!(grade.screen_gain(), 1.0);
    assert_eq!(grade.screen_balance(), 0.5);
    assert_eq!(grade.despill(), 1.0);
    assert_eq!(grade.despill_bias(), [0.5, 0.5, 0.5]);
    assert_eq!(grade.inner_matte(), 0.0);
    assert_eq!(grade.outer_matte(), 100.0);
    assert_eq!(grade.preblur(), 0.0);
    assert_eq!(grade.edge_shrink(), 0.0);
    assert_eq!(grade.edge_feather(), 0.0);
    assert_eq!(grade.display(), crate::KeylightDisplay::Final);
    assert_eq!(grade.key_channel(), 1);
}

#[test]
fn keylight_defaults_compile_to_a_non_identity_operation() {
    // A live key with the default gain is a real operation, so the default
    // grade must not be elided by the builder.
    let effect = instantiate_effect_node(EffectType::Keylight)
        .expect("the keylight effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default keylight should compile");
    let grade = keylight_op(&graph).expect("the default grade emits a node");
    assert!(!grade.is_identity());
}

#[test]
fn keylight_authored_configuration_reaches_the_operation() {
    let effect = author_keylight(&[
        (
            "screen_color",
            PropertyValue::Color(Color { r: 0.0, g: 0.2, b: 0.9, a: 1.0 }),
        ),
        ("screen_gain", PropertyValue::Float(2.5)),
        ("screen_balance", PropertyValue::Float(0.25)),
        ("despill", PropertyValue::Float(1.5)),
        (
            "despill_bias",
            PropertyValue::Color(Color { r: 0.1, g: 0.75, b: 0.3, a: 1.0 }),
        ),
        ("inner_matte", PropertyValue::Float(20.0)),
        ("outer_matte", PropertyValue::Float(80.0)),
        ("preblur", PropertyValue::Float(3.0)),
        ("edge_shrink", PropertyValue::Float(2.0)),
        ("edge_feather", PropertyValue::Float(4.0)),
        ("display", PropertyValue::Enum("matte".to_string())),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored graph should build");
    let grade = keylight_op(&graph).expect("the authored graph emits a node");
    assert_eq!(grade.screen_color(), [0.0, 0.2, 0.9]);
    assert_eq!(grade.key_channel(), 2);
    assert_eq!(grade.screen_gain(), 2.5);
    assert_eq!(grade.screen_balance(), 0.25);
    assert_eq!(grade.despill(), 1.5);
    assert_eq!(grade.despill_bias(), [0.1, 0.75, 0.3]);
    assert_eq!(grade.inner_matte(), 20.0);
    assert_eq!(grade.outer_matte(), 80.0);
    assert_eq!(grade.preblur(), 3.0);
    assert_eq!(grade.edge_shrink(), 2.0);
    assert_eq!(grade.shrink_radius(), 2);
    assert_eq!(grade.edge_feather(), 4.0);
    assert_eq!(grade.display(), crate::KeylightDisplay::Matte);
}

#[test]
fn keylight_disabled_key_compiles_to_no_node() {
    // A zero gain keys nothing out, and the remaining defaults change
    // nothing else, so the builder elides the operation.
    let effect = author_keylight(&[
        ("screen_gain", PropertyValue::Float(0.0)),
        ("despill", PropertyValue::Float(0.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the identity grade should compile");
    assert!(keylight_op(&graph).is_none());
}

#[test]
fn keylight_undeclared_keys_fail_closed() {
    assert_eq!(crate::KeylightDisplay::from_key("mystery"), None);
    assert_eq!(crate::KeylightDisplay::from_menu(5), None);
    assert_eq!(
        crate::KeylightDisplay::from_key("background"),
        Some(crate::KeylightDisplay::Background)
    );
    let mut effect = instantiate_effect_node(EffectType::Keylight)
        .expect("the keylight effect should instantiate");
    // The enum contract rejects the key before the graph builder runs.
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Keylight.property_path("display"),
            value: PropertyValue::Enum("mystery".to_string()),
        })
        .expect_err("an undeclared display key must be rejected");
    let rendered = format!("{error:?}");
    assert!(
        rendered.contains("unknown enum key `mystery`"),
        "{rendered}"
    );
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Keylight.property_path("screen_gain"),
            value: PropertyValue::Float(11.0),
        })
        .expect_err("an out-of-range screen gain must be rejected");
    let rendered = format!("{error:?}");
    assert!(rendered.contains("outside [0, 10]"), "{rendered}");
}

#[test]
fn keylight_authored_state_round_trips_through_serialization() {
    let effect = author_keylight(&[
        (
            "screen_color",
            PropertyValue::Color(Color { r: 0.1, g: 0.2, b: 0.9, a: 1.0 }),
        ),
        ("screen_gain", PropertyValue::Float(1.4)),
        ("edge_feather", PropertyValue::Float(6.0)),
        ("display", PropertyValue::Enum("background".to_string())),
    ]);
    let json = serde_json::to_string(&effect).expect("the node serialises");
    let restored: EffectNode = serde_json::from_str(&json).expect("the node restores");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("the restored keylight should compile");
    let grade = keylight_op(&graph).expect("the restored grade emits a node");
    assert_eq!(grade.screen_color(), [0.1, 0.2, 0.9]);
    assert_eq!(grade.key_channel(), 2);
    assert_eq!(grade.screen_gain(), 1.4);
    assert_eq!(grade.edge_feather(), 6.0);
    assert_eq!(grade.display(), crate::KeylightDisplay::Background);
}

fn matte_refine_op(graph: &EffectRenderGraph) -> Option<crate::MatteRefineGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::MatteRefine { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::MatteRefine { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_matte_refine(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::MatteRefine)
        .expect("the matte refine effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::MatteRefine.property_path(parameter),
                value: value.clone(),
            })
            .expect("the matte refine parameter should be assignable");
    }
    effect
}

#[test]
fn matte_refine_defaults_are_identity_and_compile_to_no_node() {
    let effect = instantiate_effect_node(EffectType::MatteRefine)
        .expect("the matte refine effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default matte refine should compile");
    assert!(matte_refine_op(&graph).is_none());
}

#[test]
fn matte_refine_authored_configuration_reaches_the_operation() {
    let effect = author_matte_refine(&[
        ("edge_detail", PropertyValue::Float(0.25)),
        ("other_edge_radius", PropertyValue::Float(18.0)),
        ("view_edge_region", PropertyValue::Float(0.5)),
        ("smooth", PropertyValue::Float(6.0)),
        ("feather", PropertyValue::Float(12.0)),
        ("contrast", PropertyValue::Float(60.0)),
        ("shift_edge", PropertyValue::Float(-4.0)),
        ("better_quality", PropertyValue::Bool(true)),
        ("clean_edge_color", PropertyValue::Bool(true)),
        ("clean_amount", PropertyValue::Float(80.0)),
        ("extend_smooth", PropertyValue::Bool(true)),
        ("expand_radius", PropertyValue::Float(8.0)),
        ("view_map", PropertyValue::Float(1.0)),
        ("tremor_reduction", PropertyValue::Float(3.0)),
        ("tremor_amount", PropertyValue::Float(120.0)),
        ("more_motion_blur", PropertyValue::Float(0.5)),
        ("per_frame_samples", PropertyValue::Float(16.0)),
        ("shutter_angle_degrees", PropertyValue::Float(270.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored graph should build");
    let grade = matte_refine_op(&graph).expect("the authored graph emits a node");
    assert_eq!(grade.edge_detail(), 0.25);
    assert_eq!(grade.other_edge_radius(), 18.0);
    assert_eq!(grade.view_edge_region(), 0.5);
    assert_eq!(grade.smooth(), 6.0);
    assert_eq!(grade.feather(), 12.0);
    assert_eq!(grade.contrast(), 60.0);
    assert_eq!(grade.shift_edge(), -4.0);
    assert_eq!(grade.grow_radius(), 8.0);
    assert_eq!(grade.shrink_radius(), 4.0);
    assert!(grade.better_quality());
    assert!(grade.cleans_edge_color());
    assert_eq!(grade.clean_amount(), 80.0);
    assert!(grade.extend_smooth());
    assert_eq!(grade.expand_radius(), 8.0);
    assert!(grade.views_map());
    assert_eq!(grade.tremor_reduction(), 3.0);
    assert_eq!(grade.tremor_amount(), 120.0);
    assert_eq!(grade.more_motion_blur(), 0.5);
    assert_eq!(grade.per_frame_samples(), 16.0);
    assert_eq!(grade.shutter_angle_degrees(), 270.0);
}

#[test]
fn matte_refine_neutral_authors_elide_the_operation() {
    // A view flag alone is an authored operation even though the alpha
    // refinement stages are neutral.
    let viewing = author_matte_refine(&[("view_map", PropertyValue::Float(1.0))]);
    let graph = build_effect_render_graph(&[viewing], tt(0), TEST_WORKING_SPACE)
        .expect("the view grade should compile");
    assert!(matte_refine_op(&graph).is_some());

    let neutral = author_matte_refine(&[
        ("smooth", PropertyValue::Float(0.0)),
        ("feather", PropertyValue::Float(0.0)),
        ("contrast", PropertyValue::Float(0.0)),
        ("shift_edge", PropertyValue::Float(0.0)),
        ("expand_radius", PropertyValue::Float(0.0)),
    ]);
    let graph = build_effect_render_graph(&[neutral], tt(0), TEST_WORKING_SPACE)
        .expect("the neutral grade should compile");
    assert!(matte_refine_op(&graph).is_none());
}

#[test]
fn matte_refine_fail_closed_authors_are_rejected() {
    let mut effect = instantiate_effect_node(EffectType::MatteRefine)
        .expect("the matte refine effect should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::MatteRefine.property_path("smooth"),
            value: PropertyValue::Float(51.0),
        })
        .expect_err("an out-of-range smooth radius must be rejected");
    let rendered = format!("{error:?}");
    assert!(rendered.contains("outside [0, 50]"), "{rendered}");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::MatteRefine.property_path("shift_edge"),
            value: PropertyValue::Float(-101.0),
        })
        .expect_err("an out-of-range edge shift must be rejected");
    let rendered = format!("{error:?}");
    assert!(rendered.contains("outside [-100, 100]"), "{rendered}");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::MatteRefine.property_path("better_quality"),
            value: PropertyValue::Float(1.0),
        })
        .expect_err("a float on a boolean parameter must be rejected");
    let rendered = format!("{error:?}");
    assert!(rendered.contains("期望 bool"), "{rendered}");
}

#[test]
fn matte_refine_authored_state_round_trips_through_serialization() {
    let effect = author_matte_refine(&[
        ("feather", PropertyValue::Float(12.0)),
        ("smooth", PropertyValue::Float(6.0)),
        ("shift_edge", PropertyValue::Float(-4.0)),
        ("clean_edge_color", PropertyValue::Bool(true)),
        ("view_edge_region", PropertyValue::Float(1.0)),
    ]);
    let json = serde_json::to_string(&effect).expect("the node serialises");
    let restored: EffectNode = serde_json::from_str(&json).expect("the node restores");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("the restored matte refine should compile");
    let grade = matte_refine_op(&graph).expect("the restored grade emits a node");
    assert_eq!(grade.feather(), 12.0);
    assert_eq!(grade.smooth(), 6.0);
    assert_eq!(grade.shift_edge(), -4.0);
    assert!(grade.cleans_edge_color());
    assert!(grade.views_edge_region());
}

fn echo_sample_offsets(graph: &EffectRenderGraph) -> Vec<f64> {
    graph
        .nodes
        .iter()
        .filter_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::TemporalFrameBlend { sample_offset, .. },
                ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::TemporalFrameBlend { sample_offset, .. },
                ..
            } => Some(sample_offset.to_f64()),
            _ => None,
        })
        .collect()
}

fn echo_blend_steps(graph: &EffectRenderGraph) -> Vec<(mondrian_core::BlendMode, f32)> {
    graph
        .nodes
        .iter()
        .filter_map(|node| match &node.kind {
            EffectGraphNodeKind::Blend { blend_mode, opacity, .. } => Some((*blend_mode, *opacity)),
            _ => None,
        })
        .collect()
}

fn author_echo(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Echo).expect("the echo effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Echo.property_path(parameter),
                value: value.clone(),
            })
            .expect("the echo parameter should be assignable");
    }
    effect
}

#[test]
fn echo_defaults_compile_to_one_past_sample() {
    let effect =
        instantiate_effect_node(EffectType::Echo).expect("the echo effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default echo should compile");
    let offsets = echo_sample_offsets(&graph);
    assert_eq!(offsets.len(), 1, "{offsets:?}");
    let expected = f64::from(crate::ECHO_DEFAULT_TIME_SECONDS);
    assert!((offsets[0] - expected).abs() < 1e-6, "{}", offsets[0]);
    assert!(offsets[0] < 0.0, "the default echo samples the past");
    assert_eq!(
        echo_blend_steps(&graph),
        vec![(mondrian_core::BlendMode::LinearDodge, 1.0)]
    );
}

#[test]
fn echo_authored_trail_reaches_the_graph() {
    let effect = author_echo(&[
        ("echo_time", PropertyValue::Float(-0.04)),
        ("echo_count", PropertyValue::Float(3.0)),
        ("starting_intensity", PropertyValue::Float(0.8)),
        ("decay", PropertyValue::Float(50.0)),
        ("operator", PropertyValue::Enum("screen".to_string())),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored echo should compile");
    let offsets = echo_sample_offsets(&graph);
    assert_eq!(offsets.len(), 3, "{offsets:?}");
    for (index, offset) in offsets.iter().enumerate() {
        let expected = -0.04 * (index as f64 + 1.0);
        assert!((offset - expected).abs() < 1e-9, "{offset} vs {expected}");
    }
    let steps = echo_blend_steps(&graph);
    assert_eq!(steps.len(), 3);
    assert!(steps.iter().all(|(mode, _)| *mode == mondrian_core::BlendMode::Screen));
    assert!((steps[0].1 - 0.8).abs() < 1e-7, "{}", steps[0].1);
    assert!((steps[1].1 - 0.4).abs() < 1e-7, "{}", steps[1].1);
    assert!((steps[2].1 - 0.2).abs() < 1e-7, "{}", steps[2].1);
}

#[test]
fn echo_zero_time_compiles_to_no_sample() {
    let effect = author_echo(&[
        ("echo_time", PropertyValue::Float(0.0)),
        ("echo_count", PropertyValue::Float(4.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("a still echo should compile");
    assert!(echo_sample_offsets(&graph).is_empty());
    assert!(echo_blend_steps(&graph).is_empty());
}

fn author_posterize_time(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::PosterizeTime)
        .expect("the posterize time effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::PosterizeTime.property_path(parameter),
                value: value.clone(),
            })
            .expect("the posterize time parameter should be assignable");
    }
    effect
}

fn posterize_time_mixes(graph: &EffectRenderGraph) -> Vec<f32> {
    graph
        .nodes
        .iter()
        .filter_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::TemporalFrameBlend { mix, .. },
                ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::TemporalFrameBlend { mix, .. },
                ..
            } => Some(*mix),
            _ => None,
        })
        .collect()
}

#[test]
fn posterize_time_holds_the_sample_off_the_grid() {
    let effect = author_posterize_time(&[("frame_rate", PropertyValue::Float(24.0))]);
    let now = TimelineTime::new(51, 100).expect("valid test time");
    let graph = build_effect_render_graph(&[effect], now, TEST_WORKING_SPACE)
        .expect("a posterized frame should compile");
    let offsets = echo_sample_offsets(&graph);
    assert_eq!(offsets.len(), 1, "{offsets:?}");
    // 24 fps holds 0.51 s at 0.5 s, so the frame one step back is the held one.
    assert!((offsets[0] + 0.01).abs() < 1e-6, "{}", offsets[0]);
    assert!(offsets[0] < 0.0, "posterize time only ever reads backwards");
    assert_eq!(posterize_time_mixes(&graph), vec![1.0]);
}

#[test]
fn posterize_time_on_the_grid_compiles_to_no_sample() {
    let effect = author_posterize_time(&[("frame_rate", PropertyValue::Float(24.0))]);
    let now = TimelineTime::new(1, 2).expect("valid test time");
    let graph = build_effect_render_graph(&[effect], now, TEST_WORKING_SPACE)
        .expect("a kept frame should compile");
    assert!(echo_sample_offsets(&graph).is_empty());
    assert!(
        graph.nodes.iter().all(|node| matches!(&node.kind, EffectGraphNodeKind::Source)),
        "a kept frame is the graded source alone: {:?}",
        graph.nodes.len()
    );
}

#[test]
fn posterize_time_contract_admits_gpu_temporal_execution() {
    let definition =
        effect_definition(&EffectType::PosterizeTime).expect("posterize time definition");
    let contract = definition.execution_contract();
    assert!(
        contract.execution_modes.contains(
            crate::EffectProcessingBackend::Cpu,
            crate::EffectWorkingPrecision::Float32
        ),
        "posterize time keeps the scalar executor"
    );
    assert!(
        contract.execution_modes.contains(
            crate::EffectProcessingBackend::Gpu,
            crate::EffectWorkingPrecision::Float32
        ),
        "posterize time is admitted to the device temporal executor"
    );
    assert_eq!(contract.topology, crate::EffectGraphTopology::GeneralDag);
    assert_eq!(
        contract.temporal_input,
        crate::EffectTemporalInputExtent::UNBOUNDED,
        "the definition declares the unbounded base; instances narrow it"
    );
}

fn posterize_time_past_extent(rate: f32) -> f64 {
    let effect = author_posterize_time(&[("frame_rate", PropertyValue::Float(rate))]);
    let program = crate::PreparedEffectProgram::prepare(&[effect], &[], TEST_WORKING_SPACE)
        .expect("prepare the posterize time program");
    let compiled = program
        .evaluate(TimelineTime::ZERO)
        .expect("evaluate the posterize time program");
    let extent = compiled
        .primary_temporal_input_extent()
        .expect("posterize time declares a bounded extent");
    match extent.past {
        crate::EffectTemporalSpan::Finite(past) => past.to_f64(),
        other => panic!("posterize time must declare a finite past, {other:?}"),
    }
}

#[test]
fn posterize_time_specializes_the_contract_to_the_held_step() {
    let fast = posterize_time_past_extent(24.0);
    assert!((fast - 1.0 / 24.0).abs() < 1e-6, "{fast}");
    let slow = posterize_time_past_extent(crate::POSTERIZE_TIME_MIN_RATE as f32);
    assert!(
        (slow - 100.05).abs() < 0.01,
        "the slowest rate holds for {slow} s"
    );
    assert!(slow > fast, "a slower rate reads further back");
}

#[test]
fn posterize_time_animated_rate_reserves_the_slowest_step() {
    let mut effect = author_posterize_time(&[("frame_rate", PropertyValue::Float(24.0))]);
    let path = EffectType::PosterizeTime.property_path("frame_rate");
    for (frame, rate) in [(0_i64, 24.0_f32), (10, 60.0)] {
        effect
            .apply_property_mutation(PropertyMutation::SetKeyframe {
                path: path.clone(),
                keyframe: Keyframe::linear(tt(frame), PropertyValue::Float(rate)),
            })
            .expect("animate the frame rate");
    }
    let program = crate::PreparedEffectProgram::prepare(&[effect], &[], TEST_WORKING_SPACE)
        .expect("prepare the animated posterize time program");
    let compiled = program
        .evaluate(TimelineTime::ZERO)
        .expect("evaluate the animated posterize time program");
    let extent = compiled
        .primary_temporal_input_extent()
        .expect("the animated rate still reserves a finite extent");
    match extent.past {
        crate::EffectTemporalSpan::Finite(past) => {
            assert!(
                (past.to_f64() - 100.05).abs() < 0.01,
                "an animated rate reserves the slowest step, got {} s",
                past.to_f64()
            );
        }
        other => panic!("an animated rate must stay finite, {other:?}"),
    }
}

#[test]
fn echo_authoring_ranges_fail_closed() {
    for (parameter, value, expected) in [
        ("echo_count", PropertyValue::Float(33.0), "outside [0, 32]"),
        (
            "echo_time",
            PropertyValue::Float(30_001.0),
            "outside [-30000, 30000]",
        ),
        (
            "starting_intensity",
            PropertyValue::Float(1.5),
            "outside [0, 1]",
        ),
        ("decay", PropertyValue::Float(101.0), "outside [0, 100]"),
    ] {
        let mut effect =
            instantiate_effect_node(EffectType::Echo).expect("the echo effect should instantiate");
        let error = effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Echo.property_path(parameter),
                value,
            })
            .expect_err("an out-of-range echo value must be rejected");
        let rendered = format!("{error:?}");
        assert!(rendered.contains(expected), "{parameter}: {rendered}");
    }
    let mut effect =
        instantiate_effect_node(EffectType::Echo).expect("the echo effect should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Echo.property_path("operator"),
            value: PropertyValue::Enum("ghost".to_string()),
        })
        .expect_err("an undeclared operator key must be rejected");
    let rendered = format!("{error:?}");
    assert!(rendered.contains("unknown enum key `ghost`"), "{rendered}");
}

#[test]
fn echo_authored_state_round_trips_through_serialization() {
    let effect = author_echo(&[
        ("echo_time", PropertyValue::Float(-0.5)),
        ("echo_count", PropertyValue::Float(2.0)),
        ("starting_intensity", PropertyValue::Float(0.6)),
        ("decay", PropertyValue::Float(25.0)),
        ("operator", PropertyValue::Enum("multiply".to_string())),
    ]);
    let json = serde_json::to_string(&effect).expect("the node serialises");
    let restored: EffectNode = serde_json::from_str(&json).expect("the node restores");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("the restored echo should compile");
    assert_eq!(echo_sample_offsets(&graph).len(), 2);
    assert_eq!(
        echo_blend_steps(&graph)[0].0,
        mondrian_core::BlendMode::Multiply
    );
}

fn ramp_op(graph: &EffectRenderGraph) -> Option<crate::RampGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Ramp { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Ramp { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_ramp(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Ramp).expect("the ramp effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Ramp.property_path(parameter),
                value: value.clone(),
            })
            .expect("the ramp parameter should be assignable");
    }
    effect
}

#[test]
fn ramp_defaults_compile_to_the_documented_operation() {
    // The default blend is 0, so the default grade is a real operation: a
    // vertical ramp from black at row 0 to white at row 256.
    let effect =
        instantiate_effect_node(EffectType::Ramp).expect("the ramp effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default ramp should compile");
    let grade = ramp_op(&graph).expect("the default grade emits a node");
    assert_eq!(grade.start(), [128.0, 0.0]);
    assert_eq!(grade.end(), [128.0, 256.0]);
    assert_eq!(grade.start_color(), [0.0, 0.0, 0.0]);
    assert_eq!(grade.end_color(), [1.0, 1.0, 1.0]);
    assert_eq!(grade.shape(), crate::RampShape::Linear);
    assert_eq!(grade.scatter(), 0.0);
    assert_eq!(grade.blend_with_original(), 0.0);
    assert!(!grade.is_identity());
}

#[test]
fn ramp_authored_configuration_reaches_the_operation() {
    let effect = author_ramp(&[
        ("start", PropertyValue::Vec2(glam::Vec2::new(32.0, 8.0))),
        (
            "start_color",
            PropertyValue::Color(Color { r: 1.0, g: 0.25, b: 0.0, a: 1.0 }),
        ),
        ("end", PropertyValue::Vec2(glam::Vec2::new(320.0, 8.0))),
        (
            "end_color",
            PropertyValue::Color(Color { r: 0.0, g: 0.5, b: 2.0, a: 1.0 }),
        ),
        ("shape", PropertyValue::Enum("radial".to_string())),
        ("scatter", PropertyValue::Float(120.0)),
        ("blend_with_original", PropertyValue::Float(0.35)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored graph should build");
    let grade = ramp_op(&graph).expect("the authored graph emits a node");
    assert_eq!(grade.start(), [32.0, 8.0]);
    assert_eq!(grade.end(), [320.0, 8.0]);
    assert_eq!(grade.start_color(), [1.0, 0.25, 0.0]);
    assert_eq!(grade.end_color(), [0.0, 0.5, 2.0]);
    assert_eq!(grade.shape(), crate::RampShape::Radial);
    assert_eq!(grade.scatter(), 120.0);
    assert_eq!(grade.blend_with_original(), 0.35);
}

#[test]
fn ramp_identity_compiles_to_no_node() {
    let effect = author_ramp(&[("blend_with_original", PropertyValue::Float(1.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the identity grade should compile");
    assert!(ramp_op(&graph).is_none());
}

#[test]
fn ramp_undeclared_shape_key_is_rejected_at_authoring() {
    let mut effect =
        instantiate_effect_node(EffectType::Ramp).expect("the ramp effect should instantiate");
    // The enum contract rejects the key before the graph builder runs.
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Ramp.property_path("shape"),
            value: PropertyValue::Enum("mystery".to_string()),
        })
        .expect_err("an undeclared shape key must be rejected");
    let rendered = format!("{error:?}");
    assert!(
        rendered.contains("unknown enum key `mystery`"),
        "{rendered}"
    );
}

#[test]
fn ramp_out_of_range_scatter_is_rejected_at_authoring() {
    let mut effect =
        instantiate_effect_node(EffectType::Ramp).expect("the ramp effect should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Ramp.property_path("scatter"),
            value: PropertyValue::Float(513.0),
        })
        .expect_err("an out-of-range scatter must be rejected");
    let rendered = format!("{error:?}");
    assert!(rendered.contains("outside [0, 512]"), "{rendered}");
}

fn arithmetic_op(graph: &EffectRenderGraph) -> Option<crate::ArithmeticGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Arithmetic { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Arithmetic { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_arithmetic(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::Arithmetic)
        .expect("the arithmetic effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Arithmetic.property_path(parameter),
                value: value.clone(),
            })
            .expect("the arithmetic parameter should be assignable");
    }
    effect
}

#[test]
fn arithmetic_defaults_compile_to_the_documented_operation() {
    // The documented default is `and` with three zero values and clipping on,
    // which turns every colour into black: a real operation, not the identity.
    let effect = instantiate_effect_node(EffectType::Arithmetic)
        .expect("the arithmetic effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default arithmetic should compile");
    let grade = arithmetic_op(&graph).expect("the defaults emit a node");
    assert_eq!(grade.operator(), crate::ArithmeticOperator::And);
    assert_eq!(grade.red(), 0.0);
    assert_eq!(grade.green(), 0.0);
    assert_eq!(grade.blue(), 0.0);
    assert!(grade.clipping());
    assert!(!grade.is_identity());
}

#[test]
fn arithmetic_authored_configuration_reaches_the_operation() {
    let effect = author_arithmetic(&[
        ("operator", PropertyValue::Enum("screen".to_string())),
        ("red", PropertyValue::Float(128.0)),
        ("green", PropertyValue::Float(64.0)),
        ("blue", PropertyValue::Float(200.0)),
        ("clipping", PropertyValue::Int(0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored graph should build");
    let grade = arithmetic_op(&graph).expect("the authored graph emits a node");
    assert_eq!(grade.operator(), crate::ArithmeticOperator::Screen);
    assert_eq!(grade.red(), 128.0);
    assert_eq!(grade.green(), 64.0);
    assert_eq!(grade.blue(), 200.0);
    assert!(!grade.clipping());
}

#[test]
fn arithmetic_undeclared_operator_key_is_rejected_at_authoring() {
    let mut effect = instantiate_effect_node(EffectType::Arithmetic)
        .expect("the arithmetic effect should instantiate");
    // The enum contract rejects the key before the graph builder runs.
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Arithmetic.property_path("operator"),
            value: PropertyValue::Enum("mystery".to_string()),
        })
        .expect_err("an undeclared operator key must be rejected");
    let rendered = format!("{error:?}");
    assert!(
        rendered.contains("unknown enum key `mystery`"),
        "{rendered}"
    );
}

#[test]
fn arithmetic_out_of_range_value_is_rejected_at_authoring() {
    let mut effect = instantiate_effect_node(EffectType::Arithmetic)
        .expect("the arithmetic effect should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Arithmetic.property_path("red"),
            value: PropertyValue::Float(256.0),
        })
        .expect_err("an out-of-range value must be rejected");
    let rendered = format!("{error:?}");
    assert!(rendered.contains("outside [0, 255]"), "{rendered}");
}

#[test]
fn arithmetic_authored_state_survives_project_serialization_round_trip() {
    let effect = author_arithmetic(&[
        ("operator", PropertyValue::Enum("slice".to_string())),
        ("red", PropertyValue::Float(12.0)),
        ("green", PropertyValue::Float(240.0)),
        ("blue", PropertyValue::Float(96.0)),
        ("clipping", PropertyValue::Int(0)),
    ]);
    let wire = serde_json::to_string(&effect).expect("serialize the arithmetic node");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restore the arithmetic node");
    assert_eq!(restored.effect_type, EffectType::Arithmetic);
    assert_eq!(restored, effect);

    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate the restored arithmetic node");
    let grade = arithmetic_op(&graph).expect("restored state reaches the op");
    assert_eq!(grade.operator(), crate::ArithmeticOperator::Slice);
    assert_eq!(grade.red(), 12.0);
    assert_eq!(grade.green(), 240.0);
    assert_eq!(grade.blue(), 96.0);
    assert!(!grade.clipping());
}

fn leave_color_op(graph: &EffectRenderGraph) -> Option<crate::LeaveColorGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::LeaveColor { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::LeaveColor { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_leave_color(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::LeaveColor)
        .expect("the leave color effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::LeaveColor.property_path(parameter),
                value: value.clone(),
            })
            .expect("the leave color parameter should be assignable");
    }
    effect
}

#[test]
fn leave_color_defaults_are_the_elided_identity() {
    // The documented default amount is zero, which leaves every sample as it
    // is: the builder must elide the operation instead of emitting a no-op.
    let effect = instantiate_effect_node(EffectType::LeaveColor)
        .expect("the leave color effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default leave color should compile");
    assert!(
        !graph.nodes.iter().any(|node| matches!(
            &node.kind,
            EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::LeaveColor { .. }, .. }
                | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::LeaveColor { .. }, .. }
        )),
        "a zero amount must be elided"
    );
}

#[test]
fn leave_color_authored_configuration_reaches_the_operation() {
    let effect = author_leave_color(&[
        ("amount", PropertyValue::Float(60.0)),
        (
            "colour",
            PropertyValue::Color(Color { r: 0.2, g: 0.4, b: 0.6, a: 1.0 }),
        ),
        ("tolerance", PropertyValue::Float(25.0)),
        ("edge_softness", PropertyValue::Float(10.0)),
        ("match", PropertyValue::Enum("hue".to_string())),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored graph should build");
    let grade = leave_color_op(&graph).expect("the authored graph emits a node");
    assert_eq!(grade.amount(), 60.0);
    assert_eq!(grade.colour(), [0.2, 0.4, 0.6]);
    assert_eq!(grade.tolerance(), 25.0);
    assert_eq!(grade.softness(), 10.0);
    assert_eq!(grade.match_mode(), crate::LeaveColorMatch::Hue);
    let (params, color) = grade.gpu_controls();
    assert_eq!(params, [0.6, 0.25, 0.1, 1.0]);
    assert_eq!(color, [0.2, 0.4, 0.6, 0.0]);
}

#[test]
fn leave_color_undeclared_match_key_is_rejected_at_authoring() {
    let mut effect = instantiate_effect_node(EffectType::LeaveColor)
        .expect("the leave color effect should instantiate");
    // The enum contract rejects the key before the graph builder runs.
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::LeaveColor.property_path("match"),
            value: PropertyValue::Enum("mystery".to_string()),
        })
        .expect_err("an undeclared match key must be rejected");
    let rendered = format!("{error:?}");
    assert!(
        rendered.contains("unknown enum key `mystery`"),
        "{rendered}"
    );
}

#[test]
fn leave_color_out_of_range_value_is_rejected_at_authoring() {
    let mut effect = instantiate_effect_node(EffectType::LeaveColor)
        .expect("the leave color effect should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::LeaveColor.property_path("tolerance"),
            value: PropertyValue::Float(120.0),
        })
        .expect_err("an out-of-range value must be rejected");
    let rendered = format!("{error:?}");
    assert!(rendered.contains("outside [0, 100]"), "{rendered}");
}

#[test]
fn leave_color_authored_state_survives_project_serialization_round_trip() {
    let effect = author_leave_color(&[
        ("amount", PropertyValue::Float(100.0)),
        (
            "colour",
            PropertyValue::Color(Color { r: 0.1, g: 0.2, b: 0.3, a: 1.0 }),
        ),
        ("tolerance", PropertyValue::Float(5.0)),
        ("edge_softness", PropertyValue::Float(40.0)),
        ("match", PropertyValue::Enum("rgb".to_string())),
    ]);
    let wire = serde_json::to_string(&effect).expect("serialize the leave color node");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restore the leave color node");
    assert_eq!(restored.effect_type, EffectType::LeaveColor);
    assert_eq!(restored, effect);

    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate the restored leave color node");
    let grade = leave_color_op(&graph).expect("restored state reaches the op");
    assert_eq!(grade.amount(), 100.0);
    assert_eq!(grade.colour(), [0.1, 0.2, 0.3]);
    assert_eq!(grade.tolerance(), 5.0);
    assert_eq!(grade.softness(), 40.0);
    assert_eq!(grade.match_mode(), crate::LeaveColorMatch::Rgb);
}

fn change_to_color_op(graph: &EffectRenderGraph) -> Option<crate::ChangeToColorGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::ChangeToColor { grade }, ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::ChangeToColor { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_change_to_color(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::ChangeToColor)
        .expect("the change to color effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::ChangeToColor.property_path(parameter),
                value: value.clone(),
            })
            .expect("the change to color parameter should be assignable");
    }
    effect
}

#[test]
fn a_default_change_to_color_node_does_not_append_an_op() {
    // The documented default pairs an equal source and target with the
    // relative change-by, which shifts every sample by zero: the builder must
    // elide the operation instead of emitting a no-op.
    let effect = instantiate_effect_node(EffectType::ChangeToColor)
        .expect("the change to color effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default change to color should compile");
    assert!(
        !graph.nodes.iter().any(|node| matches!(
            &node.kind,
            EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::ChangeToColor { .. }, .. }
                | EffectGraphNodeKind::DomainEffect {
                    op: EffectRenderOp::ChangeToColor { .. },
                    ..
                }
        )),
        "the default state must be elided"
    );
}

#[test]
fn the_graph_builder_maps_every_parameter() {
    let effect = author_change_to_color(&[
        (
            "from",
            PropertyValue::Color(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 }),
        ),
        (
            "to",
            PropertyValue::Color(Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 }),
        ),
        (
            "change",
            PropertyValue::Enum("hue_lightness_saturation".to_string()),
        ),
        ("change_by", PropertyValue::Enum("relative".to_string())),
        ("hue", PropertyValue::Float(0.5)),
        ("lightness", PropertyValue::Float(0.75)),
        ("saturation", PropertyValue::Float(1.25)),
        ("softness", PropertyValue::Float(0.25)),
        ("view_matte", PropertyValue::Float(0.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored change to color should build");
    let grade = change_to_color_op(&graph).expect("the authored graph emits a node");
    assert_eq!(grade.from(), [1.0, 0.0, 0.0]);
    assert_eq!(grade.to(), [0.0, 1.0, 0.0]);
    assert_eq!(
        grade.change(),
        crate::ChangeToColorChange::HueLightnessSaturation
    );
    assert_eq!(grade.change_by(), crate::ChangeToColorBy::Relative);
    assert_eq!(grade.hue(), 0.5);
    assert_eq!(grade.lightness(), 0.75);
    assert_eq!(grade.saturation(), 1.25);
    assert_eq!(grade.softness(), 0.25);
    assert_eq!(grade.view_matte(), 0.0);
    let (params, color) = grade.gpu_controls();
    assert_eq!(params, [0.5, 0.75, 1.25, 0.25]);
    assert_eq!(color, [0.0, 1.0, 0.0, 0.0]);
    assert_eq!(grade.gpu_source(), [1.0, 0.0, 0.0, 0.0]);
    assert_eq!(grade.gpu_view(), 0.0);
    assert_eq!(grade.change_flags(), 0b111);
    assert_eq!(grade.change_by_index(), 0);
}

#[test]
fn an_invalid_parameter_value_is_an_invalid_author_state() {
    let mut effect = instantiate_effect_node(EffectType::ChangeToColor)
        .expect("the change to color effect should instantiate");
    // The built-in numeric contract declares `ParameterInvalidValuePolicy::Reject`
    // with the same soft and hard range, so the authoring interface refuses
    // an out-of-range amount instead of storing it. Serialized author state —
    // a project file written by an older build — is the remaining route into
    // the graph builder, and the builder must reject it rather than clamping.
    assert!(effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::ChangeToColor.property_path("hue"),
            value: PropertyValue::Float(2.5),
        })
        .is_err());
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize change to color");
    overwrite_static_value(
        &mut document,
        "change_to_color.hue",
        serde_json::json!({"Float": 2.5}),
    );
    let tampered: EffectNode = serde_json::from_value(document).expect("reopen change to color");
    let error = compile_clip_effect_graph(&[tampered], &[], tt(0), TEST_WORKING_SPACE)
        .expect_err("an out-of-range amount is an invalid author state");
    assert!(matches!(
        error,
        EffectGraphBuildError::InvalidAuthorState {
            effect_id: reported,
            ..
        } if reported == effect_id
    ));
}

/// Replace one serialized property's static value, leaving its descriptor intact.
fn overwrite_static_value(
    value: &mut serde_json::Value,
    parameter_path_suffix: &str,
    replacement: serde_json::Value,
) {
    match value {
        serde_json::Value::Object(object) => {
            let matches_parameter = object
                .get("descriptor")
                .and_then(|descriptor| descriptor.get("path"))
                .and_then(serde_json::Value::as_str)
                .is_some_and(|path| path.ends_with(parameter_path_suffix));
            if matches_parameter && object.contains_key("static_value") {
                object.insert("static_value".to_owned(), replacement);
                return;
            }
            for nested in object.values_mut() {
                overwrite_static_value(nested, parameter_path_suffix, replacement.clone());
            }
        }
        serde_json::Value::Array(items) => {
            for nested in items {
                overwrite_static_value(nested, parameter_path_suffix, replacement.clone());
            }
        }
        _ => {}
    }
}

#[test]
fn the_effect_declares_pixel_local_roi() {
    // The effect is pixel local: a full-frame declaration would raise
    // `RoiTooOptimistic` against the operation's own requirement.
    let definition =
        effect_definition(&EffectType::ChangeToColor).expect("change to color definition");
    assert_eq!(
        definition.execution_contract().roi_propagation,
        crate::EffectRoiPropagation::PixelLocal
    );
    let effect = author_change_to_color(&[
        (
            "from",
            PropertyValue::Color(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 }),
        ),
        (
            "to",
            PropertyValue::Color(Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 }),
        ),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("a non-identity change to color compiles within the pixel-local contract");
    assert!(change_to_color_op(&graph).is_some());
}

fn broadcast_safe_op(graph: &EffectRenderGraph) -> Option<crate::BroadcastSafeGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::BroadcastSafe { grade }, ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::BroadcastSafe { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_broadcast_safe(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::BroadcastSafe)
        .expect("the broadcast safe effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::BroadcastSafe.property_path(parameter),
                value: value.clone(),
            })
            .expect("the broadcast safe parameter should be assignable");
    }
    effect
}

#[test]
fn broadcast_safe_defaults_still_emit_the_operation() {
    // Safety is never an identity, so the documented defaults must emit the
    // operation instead of being elided the way an unconfigured grade is.
    let effect = instantiate_effect_node(EffectType::BroadcastSafe)
        .expect("the broadcast safe effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default broadcast safe should compile");
    let grade = broadcast_safe_op(&graph).expect("the default parameters emit a node");
    assert_eq!(grade.locale(), crate::BroadcastLocale::Ntsc);
    assert_eq!(grade.mode(), crate::BroadcastSafeMode::ReduceLuminance);
    assert_eq!(grade.ire(), 110.0);
    let expected: f32 = (110.0 - 7.5) / (100.0 - 7.5);
    assert_eq!(grade.limit(), expected);
}

#[test]
fn broadcast_safe_authored_configuration_reaches_the_operation() {
    let effect = author_broadcast_safe(&[
        ("locale", PropertyValue::Enum("pal".to_string())),
        ("mode", PropertyValue::Enum("key_out_safe".to_string())),
        ("ire", PropertyValue::Float(95.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored graph should build");
    let grade = broadcast_safe_op(&graph).expect("the authored graph emits a node");
    assert_eq!(grade.locale(), crate::BroadcastLocale::Pal);
    assert_eq!(grade.mode(), crate::BroadcastSafeMode::KeyOutSafe);
    assert_eq!(grade.ire(), 95.0);
    assert_eq!(grade.limit(), 0.95);
    // The fused point uniform carries the CPU-computed limit, the zero-based
    // mode, and the zero-based locale: the shader never re-derives the IRE.
    let (params, extra0) = grade.gpu_controls();
    assert_eq!(params, [3.0, 0.95, 0.0, 0.0]);
    assert_eq!(extra0, [1.0, 0.0, 0.0, 0.0]);
}

#[test]
fn broadcast_safe_undeclared_enum_key_is_rejected_at_authoring() {
    let mut effect = instantiate_effect_node(EffectType::BroadcastSafe)
        .expect("the broadcast safe effect should instantiate");
    // The enum contract rejects the key before the graph builder runs.
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::BroadcastSafe.property_path("mode"),
            value: PropertyValue::Enum("mystery".to_string()),
        })
        .expect_err("an undeclared mode key must be rejected");
    let rendered = format!("{error:?}");
    assert!(
        rendered.contains("unknown enum key `mystery`"),
        "{rendered}"
    );
}

#[test]
fn broadcast_safe_out_of_range_amplitude_is_rejected_at_authoring() {
    for amplitude in [89.0, 121.0] {
        let mut effect = instantiate_effect_node(EffectType::BroadcastSafe)
            .expect("the broadcast safe effect should instantiate");
        let error = effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::BroadcastSafe.property_path("ire"),
                value: PropertyValue::Float(amplitude),
            })
            .expect_err("an out-of-range amplitude must be rejected");
        let rendered = format!("{error:?}");
        assert!(rendered.contains("outside [90, 120]"), "{rendered}");
    }
}

#[test]
fn broadcast_safe_authored_state_survives_project_serialization_round_trip() {
    let effect = author_broadcast_safe(&[
        ("locale", PropertyValue::Enum("pal".to_string())),
        ("mode", PropertyValue::Enum("clamp_rgb".to_string())),
        ("ire", PropertyValue::Float(120.0)),
    ]);
    let wire = serde_json::to_string(&effect).expect("serialize the broadcast safe node");
    let restored: EffectNode =
        serde_json::from_str(&wire).expect("restore the broadcast safe node");
    assert_eq!(restored.effect_type, EffectType::BroadcastSafe);
    assert_eq!(restored, effect);

    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate the restored broadcast safe node");
    let grade = broadcast_safe_op(&graph).expect("restored state reaches the op");
    assert_eq!(grade.locale(), crate::BroadcastLocale::Pal);
    assert_eq!(grade.mode(), crate::BroadcastSafeMode::ClampRgb);
    assert_eq!(grade.ire(), 120.0);
    assert_eq!(grade.limit(), 1.2);
}

fn hdr_tone_mapping_op(graph: &EffectRenderGraph) -> Option<crate::HdrToneMappingGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::HdrToneMapping { grade }, ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::HdrToneMapping { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_hdr_tone_mapping(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::HdrToneMapping)
        .expect("the hdr tone mapping effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::HdrToneMapping.property_path(parameter),
                value: value.clone(),
            })
            .expect("the hdr tone mapping parameter should be assignable");
    }
    effect
}

#[test]
fn hdr_tone_mapping_defaults_still_append_exactly_one_node() {
    // Tone mapping has no identity configuration: both curves compress every
    // positive value even at the documented defaults, so the builder must
    // append the operation instead of eliding it.
    let effect = instantiate_effect_node(EffectType::HdrToneMapping)
        .expect("the hdr tone mapping effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default hdr tone mapping should compile");
    // An identity-elided effect leaves only the source node behind, so the
    // graph here is the source plus exactly one tone mapping node.
    assert_eq!(
        graph.nodes.len(),
        2,
        "the source plus exactly one tone mapping node"
    );
    let mapping_nodes = graph
        .nodes
        .iter()
        .filter(|node| {
            matches!(
                &node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::HdrToneMapping { .. }, .. }
                    | EffectGraphNodeKind::DomainEffect {
                        op: EffectRenderOp::HdrToneMapping { .. },
                        ..
                    }
            )
        })
        .count();
    assert_eq!(
        mapping_nodes, 1,
        "the default parameters must append exactly one node"
    );
    let grade = hdr_tone_mapping_op(&graph).expect("the default parameters emit a node");
    assert!(!grade.is_identity());
    assert_eq!(grade.mode(), crate::ToneMapMode::Reinhard);
    assert_eq!(grade.gain(), 1.0);
    assert_eq!(grade.gamma(), 1.0);
    let (params, extra0) = grade.gpu_controls();
    assert_eq!(
        params,
        [1.0, 1.0, 1.0, crate::HDR_TONE_MAPPING_WHITE_POINT_INVERSE]
    );
    assert_eq!(extra0, [0.0; 4]);
}

#[test]
fn hdr_tone_mapping_authored_configuration_reaches_the_operation() {
    let effect = author_hdr_tone_mapping(&[
        ("mode", PropertyValue::Enum("hable".to_string())),
        ("gain", PropertyValue::Float(2.5)),
        ("gamma", PropertyValue::Float(2.2)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored graph should build");
    let grade = hdr_tone_mapping_op(&graph).expect("the authored graph emits a node");
    assert_eq!(grade.mode(), crate::ToneMapMode::Hable);
    assert_eq!(grade.gain(), 2.5);
    assert_eq!(grade.gamma(), 2.2);
    // The fused point uniform carries the one-based mode code, the exposure,
    // the display gamma and the CPU-computed white-point inverse: the shader
    // never re-derives `hable(11.2)`.
    let (params, extra0) = grade.gpu_controls();
    assert_eq!(
        params,
        [2.0, 2.5, 2.2, crate::HDR_TONE_MAPPING_WHITE_POINT_INVERSE]
    );
    assert_eq!(extra0, [0.0; 4]);
}

#[test]
fn hdr_tone_mapping_out_of_range_controls_are_rejected_at_authoring() {
    for (parameter, value, upper_bound) in
        [("gain", 100.5_f32, ", 100]"), ("gamma", 11.0_f32, ", 10]")]
    {
        let mut effect = instantiate_effect_node(EffectType::HdrToneMapping)
            .expect("the hdr tone mapping effect should instantiate");
        let error = effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::HdrToneMapping.property_path(parameter),
                value: PropertyValue::Float(value),
            })
            .expect_err("an out-of-range control must be rejected");
        let rendered = format!("{error:?}");
        assert!(
            rendered.contains(&format!("effect.hdr_tone_mapping.{parameter}")),
            "{parameter}: {rendered}"
        );
        assert!(rendered.contains("is outside ["), "{parameter}: {rendered}");
        assert!(rendered.contains(upper_bound), "{parameter}: {rendered}");
    }
}

#[test]
fn hdr_tone_mapping_authored_state_survives_project_serialization_round_trip() {
    let effect = author_hdr_tone_mapping(&[
        ("mode", PropertyValue::Enum("hable".to_string())),
        ("gain", PropertyValue::Float(0.5)),
        ("gamma", PropertyValue::Float(0.45)),
    ]);
    let wire = serde_json::to_string(&effect).expect("serialize the hdr tone mapping node");
    let restored: EffectNode =
        serde_json::from_str(&wire).expect("restore the hdr tone mapping node");
    assert_eq!(restored.effect_type, EffectType::HdrToneMapping);
    assert_eq!(restored, effect);

    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate the restored hdr tone mapping node");
    let grade = hdr_tone_mapping_op(&graph).expect("restored state reaches the op");
    assert_eq!(grade.mode(), crate::ToneMapMode::Hable);
    assert_eq!(grade.gain(), 0.5);
    assert_eq!(grade.gamma(), 0.45);
    assert_eq!(grade.gpu_controls().0[0], 2.0);
}

fn test_signals_op(graph: &EffectRenderGraph) -> Option<crate::TestSignalsGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::TestSignals { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::TestSignals { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_test_signals(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::TestSignals)
        .expect("the test signals effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::TestSignals.property_path(parameter),
                value: value.clone(),
            })
            .expect("the test signals parameter should be assignable");
    }
    effect
}

#[test]
fn test_signals_defaults_still_emit_the_generator() {
    // A generator replaces the whole frame, so even the default parameters
    // must emit the operation instead of being elided as an identity.
    let effect = instantiate_effect_node(EffectType::TestSignals)
        .expect("the test signals effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default test signals should compile");
    let grade = test_signals_op(&graph).expect("the default parameters emit a node");
    assert_eq!(grade.pattern(), crate::TestSignalsPattern::Bars);
    assert_eq!(grade.intensity(), 100.0);
    assert!(!grade.display_labels());
    assert!(!grade.safe_frames());
    assert!(!grade.is_identity());
    // The fused point uniform carries [pattern ordinal, intensity / 100,
    // labels, safety] and leaves the frame extent for the host.
    assert_eq!(
        grade.gpu_controls(),
        ([0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 0.0, 0.0])
    );
}

#[test]
fn test_signals_authored_configuration_reaches_the_operation() {
    let effect = author_test_signals(&[
        ("pattern", PropertyValue::Enum("zone_plate".to_string())),
        ("intensity", PropertyValue::Float(50.0)),
        ("display_labels", PropertyValue::Bool(true)),
        ("safe_frames", PropertyValue::Bool(true)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored graph should build");
    let grade = test_signals_op(&graph).expect("the authored graph emits a node");
    assert_eq!(grade.pattern(), crate::TestSignalsPattern::ZonePlate);
    assert_eq!(grade.intensity(), 50.0);
    assert!(grade.display_labels());
    assert!(grade.safe_frames());
    assert_eq!(
        grade.gpu_controls(),
        ([5.0, 0.5, 1.0, 1.0], [0.0, 0.0, 0.0, 0.0])
    );
}

#[test]
fn test_signals_authored_state_survives_project_serialization_round_trip() {
    let effect = author_test_signals(&[
        (
            "pattern",
            PropertyValue::Enum("concentric_rings".to_string()),
        ),
        ("intensity", PropertyValue::Float(75.0)),
        ("display_labels", PropertyValue::Bool(true)),
    ]);
    let wire = serde_json::to_string(&effect).expect("serialize the test signals node");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restore the test signals node");
    assert_eq!(restored.effect_type, EffectType::TestSignals);
    assert_eq!(restored, effect);

    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate the restored test signals node");
    let grade = test_signals_op(&graph).expect("restored state reaches the op");
    assert_eq!(grade.pattern(), crate::TestSignalsPattern::ConcentricRings);
    assert_eq!(grade.intensity(), 75.0);
    assert!(grade.display_labels());
    assert!(!grade.safe_frames());
}

#[test]
fn test_signals_out_of_range_intensity_is_rejected_at_authoring() {
    let mut effect = instantiate_effect_node(EffectType::TestSignals)
        .expect("the test signals effect should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::TestSignals.property_path("intensity"),
            value: PropertyValue::Float(150.0),
        })
        .expect_err("an out-of-range intensity must be rejected");
    let rendered = format!("{error:?}");
    assert!(rendered.contains("outside [0, 100]"), "{rendered}");
}

fn four_color_gradient_op(graph: &EffectRenderGraph) -> Option<crate::FourColorGradientGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::FourColorGradient { grade },
            ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::FourColorGradient { grade },
            ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_four_color_gradient(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::FourColorGradient)
        .expect("the four color gradient effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::FourColorGradient.property_path(parameter),
                value: value.clone(),
            })
            .expect("the four color gradient parameter should be assignable");
    }
    effect
}

#[test]
fn four_color_gradient_defaults_match_the_dump() {
    let effect_type = EffectType::FourColorGradient;
    let properties = default_properties_for(effect_type.clone());
    let expected = [
        ("point_1", "点 1", ParameterUnit::Pixels),
        ("color_1", "颜色 1", ParameterUnit::Unitless),
        ("point_2", "点 2", ParameterUnit::Pixels),
        ("color_2", "颜色 2", ParameterUnit::Unitless),
        ("point_3", "点 3", ParameterUnit::Pixels),
        ("color_3", "颜色 3", ParameterUnit::Unitless),
        ("point_4", "点 4", ParameterUnit::Pixels),
        ("color_4", "颜色 4", ParameterUnit::Unitless),
        ("blend", "混合", ParameterUnit::Pixels),
        ("dither", "抖动", ParameterUnit::Unitless),
        ("opacity", "不透明度", ParameterUnit::Percent),
        ("blend_mode", "混合模式", ParameterUnit::Unitless),
    ];
    assert_eq!(properties.iter().count(), expected.len());
    for (order, (parameter, name, unit)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(property.descriptor.schema.unit, *unit);
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("四色渐变")
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }

    let default_of = |parameter: &str| {
        properties
            .property(&effect_type.property_path(parameter))
            .expect("the parameter should be defined")
            .descriptor
            .schema
            .default_value
            .clone()
    };
    assert_eq!(
        default_of("point_1"),
        PropertyValue::Vec2(glam::Vec2::new(25.6, 25.6))
    );
    assert_eq!(
        default_of("point_2"),
        PropertyValue::Vec2(glam::Vec2::new(230.4, 25.6))
    );
    assert_eq!(
        default_of("point_3"),
        PropertyValue::Vec2(glam::Vec2::new(25.6, 230.4))
    );
    assert_eq!(
        default_of("point_4"),
        PropertyValue::Vec2(glam::Vec2::new(230.4, 230.4))
    );
    assert_eq!(
        default_of("color_1"),
        PropertyValue::Color(Color { r: 1.0, g: 1.0, b: 0.0, a: 1.0 })
    );
    assert_eq!(
        default_of("color_2"),
        PropertyValue::Color(Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 })
    );
    assert_eq!(
        default_of("color_3"),
        PropertyValue::Color(Color { r: 1.0, g: 0.0, b: 1.0, a: 1.0 })
    );
    assert_eq!(
        default_of("color_4"),
        PropertyValue::Color(Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 })
    );
    assert_eq!(default_of("blend"), PropertyValue::Float(100.0));
    assert_eq!(default_of("dither"), PropertyValue::Float(0.0));
    assert_eq!(default_of("opacity"), PropertyValue::Float(100.0));
    assert_eq!(
        default_of("blend_mode"),
        PropertyValue::Enum("normal".to_owned())
    );

    // The menu reuses the shared blend-mode captions minus `Dissolve`.
    let blend_mode = properties
        .property(&effect_type.property_path("blend_mode"))
        .expect("the blend mode should be defined");
    let options = &blend_mode.descriptor.schema.enum_options;
    assert_eq!(options.len(), 26);
    assert_eq!(options[0].key, "normal");
    assert!(!options.iter().any(|option| option.key == "dissolve"));
    for (option, shared) in options.iter().zip(
        mondrian_core::display_labels::blend_mode_options().iter().filter(|option| {
            option.mode.is_some_and(|mode| mode != mondrian_core::BlendMode::Dissolve)
        }),
    ) {
        assert_eq!(option.display_name, shared.label);
    }
}

#[test]
fn four_color_gradient_builder_appends_the_generator() {
    let effect = instantiate_effect_node(EffectType::FourColorGradient)
        .expect("the four color gradient effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default four color gradient should compile");
    let grade = four_color_gradient_op(&graph).expect("the default parameters emit the generator");
    assert_eq!(grade.blend(), 100.0);
    assert_eq!(grade.dither(), 0.0);
    assert_eq!(grade.opacity(), 1.0);
    assert_eq!(grade.blend_mode(), mondrian_core::BlendMode::Normal);
    assert!(!grade.is_identity());
    // The fused uniform is (params, color, extra0, extra1, extra2, extra3):
    // points 1/2, colour 1 + blend radius, points 3/4, colour 2 + dither,
    // colour 3 + opacity, colour 4 + blend-mode ordinal.
    let (params, color, extra0, extra1, extra2, extra3) = grade.gpu_controls();
    assert_eq!(params, [25.6, 25.6, 230.4, 25.6]);
    assert_eq!(color, [1.0, 1.0, 0.0, 100.0]);
    assert_eq!(extra0, [25.6, 230.4, 230.4, 230.4]);
    assert_eq!(extra1, [0.0, 1.0, 0.0, 0.0]);
    assert_eq!(extra2, [1.0, 0.0, 1.0, 1.0]);
    assert_eq!(extra3, [0.0, 0.0, 1.0, 0.0]);

    // Zero coverage is the identity, so the builder elides the operation
    // instead of appending a no-op generator.
    let effect = author_four_color_gradient(&[("opacity", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("zero coverage compiles");
    assert!(four_color_gradient_op(&graph).is_none());
}

#[test]
fn four_color_gradient_builder_rejects_dissolve_and_bad_geometry() {
    let effect = instantiate_effect_node(EffectType::FourColorGradient)
        .expect("the four color gradient effect should instantiate");
    let effect_id = effect.id;

    let mut document = serde_json::to_value(&effect).expect("serialize the gradient");
    overwrite_static_value(
        &mut document,
        "four_color_gradient.blend_mode",
        serde_json::json!({"Enum": "dissolve"}),
    );
    let tampered: EffectNode = serde_json::from_value(document).expect("reopen the gradient node");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("dissolve needs a frame seed the generator kernel does not receive");
    assert!(matches!(
        error,
        EffectGraphBuildError::InvalidAuthorState {
            effect_id: reported,
            ..
        } if reported == effect_id
    ));
    assert!(format!("{error:?}").contains("dissolve"));

    let mut document = serde_json::to_value(&effect).expect("serialize the gradient");
    overwrite_static_value(
        &mut document,
        "four_color_gradient.point_2",
        serde_json::json!({"Float": 1.0}),
    );
    let tampered: EffectNode = serde_json::from_value(document).expect("reopen the gradient node");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("a scalar point is not a usable control point");
    // The parameter layer rejects the representation before the builder's
    // own type guard runs, but both routes surface as an invalid author
    // state rather than silently substituting a default point.
    assert!(matches!(
        &error,
        EffectGraphBuildError::InvalidAuthorState { effect_key, .. }
            if effect_key == "builtin.four_color_gradient"
    ));
}

fn checkerboard_op(graph: &EffectRenderGraph) -> Option<crate::CheckerboardGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Checkerboard { grade }, .. }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::Checkerboard { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_checkerboard(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::Checkerboard)
        .expect("the checkerboard effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Checkerboard.property_path(parameter),
                value: value.clone(),
            })
            .expect("the checkerboard parameter should be assignable");
    }
    effect
}

#[test]
fn checkerboard_defaults_match_the_dump() {
    let effect_type = EffectType::Checkerboard;
    let properties = default_properties_for(effect_type.clone());
    let expected = [
        ("anchor", "锚点", ParameterUnit::Pixels),
        ("size_from", "大小依据", ParameterUnit::Unitless),
        ("corner", "边角", ParameterUnit::Pixels),
        ("width", "宽度", ParameterUnit::Pixels),
        ("height", "高度", ParameterUnit::Pixels),
        ("feather_width", "羽化·宽度", ParameterUnit::Pixels),
        ("feather_height", "羽化·高度", ParameterUnit::Pixels),
        ("color", "颜色", ParameterUnit::Unitless),
        ("opacity", "不透明度", ParameterUnit::Percent),
        ("blend_mode", "混合模式", ParameterUnit::Unitless),
    ];
    assert_eq!(properties.iter().count(), expected.len());
    for (order, (parameter, name, unit)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(property.descriptor.schema.unit, *unit);
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("棋盘")
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }

    let effect = instantiate_effect_node(EffectType::Checkerboard)
        .expect("the checkerboard effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default checkerboard should compile");
    let grade = checkerboard_op(&graph).expect("the default parameters emit the generator");
    assert_eq!(
        grade.gpu_controls(),
        (
            [128.0, 128.0, 148.48, 148.48],
            [1.0, 1.0, 1.0, 1.0],
            [16.0, 8.0, 0.0, 0.0],
        )
    );
    assert_eq!(grade.size_from(), crate::CheckerboardSizeFrom::WidthSlider);
    assert_eq!(grade.blend_mode(), mondrian_core::BlendMode::Normal);
}

#[test]
fn checkerboard_builder_appends_the_generator() {
    let effect = instantiate_effect_node(EffectType::Checkerboard)
        .expect("the checkerboard effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default checkerboard should compile");
    let mut effect_nodes = 0;
    for node in &graph.nodes {
        if let EffectGraphNodeKind::UnaryEffect { .. } | EffectGraphNodeKind::DomainEffect { .. } =
            &node.kind
        {
            effect_nodes += 1;
        }
    }
    assert_eq!(effect_nodes, 1);
    let grade = checkerboard_op(&graph).expect("the default parameters emit the generator");
    assert!(!grade.is_identity());
    let compiled = crate::compile_reference_render_graph(graph).expect("compile the generator");
    assert_eq!(
        compiled.execution_envelope().aggregate().roi_propagation,
        crate::EffectRoiPropagation::PixelLocal
    );

    // Zero opacity is the identity, so the builder elides the operation
    // instead of appending a no-op generator.
    let effect = author_checkerboard(&[("opacity", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("zero opacity compiles");
    assert!(checkerboard_op(&graph).is_none());
}

#[test]
fn checkerboard_builder_rejects_bad_geometry() {
    let effect = instantiate_effect_node(EffectType::Checkerboard)
        .expect("the checkerboard effect should instantiate");
    let effect_id = effect.id;

    let mut document = serde_json::to_value(&effect).expect("serialize the checkerboard");
    overwrite_static_value(
        &mut document,
        "checkerboard.width",
        serde_json::json!({"Float": 0.0}),
    );
    let tampered: EffectNode =
        serde_json::from_value(document).expect("reopen the checkerboard node");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("a zero cell width cannot be authored through the schema");
    assert!(matches!(
        error,
        EffectGraphBuildError::InvalidAuthorState {
            effect_id: reported,
            ..
        } if reported == effect_id
    ));
    // The parameter layer rejects the persisted value before the builder's
    // own range guard runs, but both routes surface as an invalid author
    // state rather than silently clamping the cell to a legal size.
    assert!(
        format!("{error:?}").contains("outside [1, 4000]"),
        "{error:?}"
    );
}

fn grid_op(graph: &EffectRenderGraph) -> Option<crate::GridGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Grid { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Grid { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_grid(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Grid).expect("the grid effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Grid.property_path(parameter),
                value: value.clone(),
            })
            .expect("the grid parameter should be assignable");
    }
    effect
}

#[test]
fn grid_defaults_match_the_dump() {
    let effect_type = EffectType::Grid;
    let properties = default_properties_for(effect_type.clone());
    let expected = [
        ("anchor", "锚点", ParameterUnit::Pixels),
        ("size_from", "大小依据", ParameterUnit::Unitless),
        ("corner", "边角", ParameterUnit::Pixels),
        ("width", "宽度", ParameterUnit::Pixels),
        ("height", "高度", ParameterUnit::Pixels),
        ("border", "边界", ParameterUnit::Pixels),
        ("feather_width", "羽化·宽度", ParameterUnit::Pixels),
        ("feather_height", "羽化·高度", ParameterUnit::Pixels),
        ("invert", "反转网格", ParameterUnit::Unitless),
        ("color", "颜色", ParameterUnit::Unitless),
        ("opacity", "不透明度", ParameterUnit::Percent),
        ("blend_mode", "混合模式", ParameterUnit::Unitless),
    ];
    assert_eq!(properties.iter().count(), expected.len());
    for (order, (parameter, name, unit)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(property.descriptor.schema.unit, *unit);
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("网格")
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }

    let effect =
        instantiate_effect_node(EffectType::Grid).expect("the grid effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default grid should compile");
    let grade = grid_op(&graph).expect("the default parameters emit the generator");
    assert_eq!(
        grade.gpu_controls(),
        (
            [128.0, 128.0, 153.6, 153.6],
            [1.0, 1.0, 1.0, 1.0],
            [32.0, 24.0, 5.0, 0.0],
            [0.0, 0.0, 0.0, 0.0],
        )
    );
    assert_eq!(grade.size_from(), crate::GridSizeFrom::Corner);
    assert_eq!(grade.blend_mode(), mondrian_core::BlendMode::Normal);
    assert!(!grade.invert());
}

#[test]
fn grid_builder_appends_the_generator() {
    let effect =
        instantiate_effect_node(EffectType::Grid).expect("the grid effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default grid should compile");
    let mut effect_nodes = 0;
    for node in &graph.nodes {
        if let EffectGraphNodeKind::UnaryEffect { .. } | EffectGraphNodeKind::DomainEffect { .. } =
            &node.kind
        {
            effect_nodes += 1;
        }
    }
    assert_eq!(effect_nodes, 1);
    let grade = grid_op(&graph).expect("the default parameters emit the generator");
    assert!(!grade.is_identity());
    let compiled = crate::compile_reference_render_graph(graph).expect("compile the generator");
    assert_eq!(
        compiled.execution_envelope().aggregate().roi_propagation,
        crate::EffectRoiPropagation::PixelLocal
    );

    // Zero opacity is the identity, so the builder elides the operation
    // instead of appending a no-op generator.
    let effect = author_grid(&[("opacity", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("zero opacity compiles");
    assert!(grid_op(&graph).is_none());
}

#[test]
fn grid_builder_rejects_bad_geometry() {
    let effect =
        instantiate_effect_node(EffectType::Grid).expect("the grid effect should instantiate");
    let effect_id = effect.id;

    let mut document = serde_json::to_value(&effect).expect("serialize the grid");
    overwrite_static_value(
        &mut document,
        "grid.width",
        serde_json::json!({"Float": 0.0}),
    );
    let tampered: EffectNode = serde_json::from_value(document).expect("reopen the grid node");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("a zero cell width cannot be authored through the schema");
    assert!(matches!(
        error,
        EffectGraphBuildError::InvalidAuthorState {
            effect_id: reported,
            ..
        } if reported == effect_id
    ));
    // The parameter layer rejects the persisted value before the builder's
    // own range guard runs, but both routes surface as an invalid author
    // state rather than silently clamping the cell to a legal size.
    assert!(
        format!("{error:?}").contains("outside [1, 4000]"),
        "{error:?}"
    );
}

fn fractal_op(graph: &EffectRenderGraph) -> Option<crate::FractalGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Fractal { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Fractal { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_fractal(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::Fractal)
        .expect("the fractal effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Fractal.property_path(parameter),
                value: value.clone(),
            })
            .expect("the fractal parameter should be assignable");
    }
    effect
}

#[test]
fn fractal_g1_defaults_append_exactly_one_generator_node() {
    let effect = instantiate_effect_node(EffectType::Fractal)
        .expect("the fractal effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default fractal should compile");
    assert_eq!(graph.nodes.len(), 2);
    let mut effect_nodes = 0;
    for node in &graph.nodes {
        if let EffectGraphNodeKind::UnaryEffect { .. } | EffectGraphNodeKind::DomainEffect { .. } =
            &node.kind
        {
            effect_nodes += 1;
        }
    }
    assert_eq!(effect_nodes, 1);
    let grade = fractal_op(&graph).expect("the default parameters emit the generator");
    assert_eq!(
        grade.gpu_controls(),
        (
            [-0.703, 0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [29.0, 0.0, 0.0, 1.0],
            [4.0, 1.4],
        )
    );
    assert_eq!(grade.effective_iterations(), 300);
    assert_eq!(grade.set_choice(), crate::FractalSetChoice::Mandelbrot);
    assert_eq!(grade.equation(), crate::FractalEquation::Power2);
    assert_eq!(grade.palette(), crate::FractalPalette::LightnessGradient);
    assert!(!grade.is_identity());
    let compiled = crate::compile_reference_render_graph(graph).expect("compile the generator");
    assert_eq!(
        compiled.execution_envelope().aggregate().roi_propagation,
        crate::EffectRoiPropagation::PixelLocal
    );

    // Measured against the tree at HEAD 385def04: hash 104 (cell pattern)
    // and shape 105 were the maxima, so the fractal takes hash 105, shape
    // 106 and the 105th effect-library slot.
    let op = EffectRenderOp::Fractal { grade };
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        106
    );
    assert!(EffectType::BUILTINS.contains(&EffectType::Fractal));
    let mut actual = std::collections::hash_map::DefaultHasher::new();
    op.hash_signature(&mut actual);
    let mut expected = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(&105u8, &mut expected);
    std::hash::Hash::hash(&grade.set_choice().index(), &mut expected);
    std::hash::Hash::hash(&grade.equation().index(), &mut expected);
    std::hash::Hash::hash(&grade.effective_iterations(), &mut expected);
    let (params, color, extra0, extra1, extra2) = grade.gpu_controls();
    for value in params.into_iter().chain(color).chain(extra0).chain(extra1).chain(extra2) {
        std::hash::Hash::hash(&value.to_bits(), &mut expected);
    }
    assert_eq!(
        std::hash::Hasher::finish(&actual),
        std::hash::Hasher::finish(&expected)
    );
}

#[test]
fn fractal_g2_schema_has_the_designed_twenty_one_properties() {
    let effect_type = EffectType::Fractal;
    let properties = default_properties_for(effect_type.clone());
    assert_eq!(properties.iter().count(), 21);
    struct Expected {
        id: &'static str,
        label: &'static str,
        group: &'static str,
        default: f32,
        range: Option<(f64, f64)>,
        step: f64,
        unit: ParameterUnit,
    }
    let expected = [
        Expected {
            id: "set_choice",
            label: "设置选项",
            group: "分形",
            default: 1.0,
            range: None,
            step: 1.0,
            unit: ParameterUnit::Unitless,
        },
        Expected {
            id: "equation",
            label: "等式",
            group: "分形",
            default: 1.0,
            range: None,
            step: 1.0,
            unit: ParameterUnit::Unitless,
        },
        Expected {
            id: "mandelbrot_x",
            label: "曼德布罗特·X（真实的）",
            group: "曼德布罗特",
            default: -0.703,
            range: None,
            step: 0.001,
            unit: ParameterUnit::Unitless,
        },
        Expected {
            id: "mandelbrot_y",
            label: "曼德布罗特·Y（虚构的）",
            group: "曼德布罗特",
            default: 0.0,
            range: None,
            step: 0.001,
            unit: ParameterUnit::Unitless,
        },
        Expected {
            id: "mandelbrot_magnification",
            label: "曼德布罗特·放大率",
            group: "曼德布罗特",
            default: 0.0,
            range: Some((-29.0, 100.0)),
            step: 1.0,
            unit: ParameterUnit::Unitless,
        },
        Expected {
            id: "mandelbrot_escape_limit",
            label: "曼德布罗特·扩展限制",
            group: "曼德布罗特",
            default: 300.0,
            range: Some((1.0, 1_000_000.0)),
            step: 1.0,
            unit: ParameterUnit::Unitless,
        },
        Expected {
            id: "julia_x",
            label: "朱莉娅·X（真实的）",
            group: "朱莉娅",
            default: 0.0,
            range: None,
            step: 0.001,
            unit: ParameterUnit::Unitless,
        },
        Expected {
            id: "julia_y",
            label: "朱莉娅·Y（虚构的）",
            group: "朱莉娅",
            default: 0.0,
            range: None,
            step: 0.001,
            unit: ParameterUnit::Unitless,
        },
        Expected {
            id: "julia_magnification",
            label: "朱莉娅·放大率",
            group: "朱莉娅",
            default: 0.0,
            range: Some((-29.0, 100.0)),
            step: 1.0,
            unit: ParameterUnit::Unitless,
        },
        Expected {
            id: "julia_escape_limit",
            label: "朱莉娅·扩展限制",
            group: "朱莉娅",
            default: 300.0,
            range: Some((1.0, 1_000_000.0)),
            step: 1.0,
            unit: ParameterUnit::Unitless,
        },
        Expected {
            id: "post_inversion_offset_x",
            label: "反转后偏移·X（真实的）",
            group: "反转后偏移",
            default: 0.0,
            range: None,
            step: 0.001,
            unit: ParameterUnit::Unitless,
        },
        Expected {
            id: "post_inversion_offset_y",
            label: "反转后偏移·Y（虚构的）",
            group: "反转后偏移",
            default: 0.0,
            range: None,
            step: 0.001,
            unit: ParameterUnit::Unitless,
        },
        Expected {
            id: "overlay",
            label: "叠加",
            group: "颜色",
            default: 0.0,
            range: Some((0.0, 1.0)),
            step: 1.0,
            unit: ParameterUnit::Normalized,
        },
        Expected {
            id: "transparency",
            label: "透明度",
            group: "颜色",
            default: 0.0,
            range: Some((0.0, 1.0)),
            step: 1.0,
            unit: ParameterUnit::Normalized,
        },
        Expected {
            id: "palette",
            label: "调板",
            group: "颜色",
            default: 1.0,
            range: None,
            step: 1.0,
            unit: ParameterUnit::Unitless,
        },
        Expected {
            id: "hue",
            label: "色相",
            group: "颜色",
            default: 0.0,
            range: None,
            step: 1.0,
            unit: ParameterUnit::Degrees,
        },
        Expected {
            id: "cycle_steps",
            label: "循环步骤",
            group: "颜色",
            default: 29.0,
            range: Some((1.0, 32_768.0)),
            step: 1.0,
            unit: ParameterUnit::Unitless,
        },
        Expected {
            id: "cycle_offset",
            label: "循环位移",
            group: "颜色",
            default: 0.0,
            range: None,
            step: 1.0,
            unit: ParameterUnit::Degrees,
        },
        Expected {
            id: "edge_highlight",
            label: "边缘高亮（强制 LQ）",
            group: "高品质",
            default: 0.0,
            range: Some((0.0, 1.0)),
            step: 1.0,
            unit: ParameterUnit::Normalized,
        },
        Expected {
            id: "oversample_method",
            label: "过采样方法",
            group: "高品质",
            default: 1.0,
            range: None,
            step: 1.0,
            unit: ParameterUnit::Unitless,
        },
        Expected {
            id: "oversample_factor",
            label: "过采样因素",
            group: "高品质",
            default: 4.0,
            range: Some((2.0, 16.0)),
            step: 1.0,
            unit: ParameterUnit::Unitless,
        },
    ];
    for (order, expected) in expected.iter().enumerate() {
        let path = effect_type.property_path(expected.id);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{} should be defined", expected.id));
        assert_eq!(
            property.descriptor.schema.parameter_id.as_str(),
            format!("mondrian.effect.builtin.fractal.{}", expected.id)
        );
        assert_eq!(property.descriptor.display_name, expected.label);
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some(expected.group)
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
        let enum_default = match expected.id {
            "set_choice" => Some("mandelbrot"),
            "equation" => Some("power_2"),
            "palette" => Some("lightness_gradient"),
            "oversample_method" => Some("edge_detect"),
            _ => None,
        };
        match enum_default {
            Some(key) => assert_eq!(
                property.evaluate(tt(0)),
                PropertyValue::Enum(key.to_owned()),
                "{} default",
                expected.id
            ),
            None => assert_eq!(
                property.evaluate(tt(0)),
                PropertyValue::Float(expected.default),
                "{} default",
                expected.id
            ),
        }
        assert_eq!(property.descriptor.schema.unit, expected.unit);
        match property.descriptor.schema.numeric.as_ref() {
            Some(numeric) => {
                let contract = numeric.first().expect("one numeric contract");
                let (min, max) = expected.range.expect("bounded parameter");
                assert_eq!(contract.hard_range.min, min, "{} minimum", expected.id);
                assert_eq!(contract.hard_range.max, max, "{} maximum", expected.id);
                assert_eq!(contract.step, Some(expected.step), "{} step", expected.id);
            }
            None => assert!(
                expected.range.is_none(),
                "{} should be unbounded",
                expected.id
            ),
        }
    }
    let options = |id: &str| {
        properties
            .property(&effect_type.property_path(id))
            .expect("menu parameter")
            .descriptor
            .schema
            .enum_options
            .clone()
    };
    let set_choices = options("set_choice");
    assert_eq!(set_choices.len(), 6);
    assert_eq!(set_choices[0].key, "mandelbrot");
    assert_eq!(set_choices[5].key, "julia_inverse");
    let equations = options("equation");
    assert_eq!(equations.len(), 4);
    assert_eq!(equations[0].key, "power_2");
    assert_eq!(equations[3].key, "power_7");
    let palettes = options("palette");
    assert_eq!(palettes.len(), 7);
    assert_eq!(palettes[0].key, "lightness_gradient");
    assert_eq!(palettes[6].key, "apple_ii");
    let methods = options("oversample_method");
    assert_eq!(methods.len(), 2);
    assert_eq!(methods[0].key, "edge_detect");
    assert_eq!(methods[1].key, "brute_force");
    assert_eq!(
        set_choices[2].message_id,
        "mondrian.effect.fractal.set_choice.mandelbrot-over-julia"
    );
    assert_eq!(
        equations[1].message_id,
        "mondrian.effect.fractal.equation.power-3"
    );
    assert_eq!(
        palettes[4].message_id,
        "mondrian.effect.fractal.palette.escape-angle"
    );
    assert_eq!(
        methods[1].message_id,
        "mondrian.effect.fractal.oversample_method.brute-force"
    );
}

#[test]
fn fractal_g3_key_lookup_is_exact() {
    assert_eq!(EffectType::Fractal.key(), "builtin.fractal");
    assert_eq!(EffectType::from_key("builtin.fractal"), EffectType::Fractal);
    assert_ne!(
        EffectType::from_key("builtin.fractal_"),
        EffectType::Fractal
    );
    assert_ne!(
        EffectType::from_key("builtin.fractal_noise"),
        EffectType::Fractal
    );
    assert_eq!(
        EffectType::from_key("builtin.fractal_noise"),
        EffectType::FractalNoise
    );
}

#[test]
fn fractal_g4_metadata_matches_the_generator_family() {
    assert_eq!(EffectType::Fractal.display_name(), "分形");
    assert_eq!(EffectType::Fractal.category_path(), vec!["生成器"]);
    assert_eq!(EffectType::Fractal.property_namespace(), "fractal");
    assert_eq!(builtin_display_name(&EffectType::Fractal), "分形");
}

#[test]
fn fractal_g5_cost_and_monotonicity() {
    let effect = instantiate_effect_node(EffectType::Fractal)
        .expect("the fractal effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default fractal should compile");
    let grade = fractal_op(&graph).expect("default generator");
    assert_eq!(EffectRenderOp::Fractal { grade }.estimated_cost(), 42);

    let high = author_fractal(&[
        ("mandelbrot_escape_limit", PropertyValue::Float(1_000_000.0)),
        ("oversample_factor", PropertyValue::Float(4.0)),
    ]);
    let graph = build_effect_render_graph(&[high], tt(0), TEST_WORKING_SPACE)
        .expect("the high-quality fractal should compile");
    let grade = fractal_op(&graph).expect("high generator");
    assert_eq!(grade.effective_iterations(), 2_048);
    assert_eq!(grade.oversample_side(), 2);
    assert_eq!(EffectRenderOp::Fractal { grade }.estimated_cost(), 258);

    let low = author_fractal(&[
        ("mandelbrot_escape_limit", PropertyValue::Float(32.0)),
        ("oversample_factor", PropertyValue::Float(2.0)),
    ]);
    let graph = build_effect_render_graph(&[low], tt(0), TEST_WORKING_SPACE)
        .expect("the low-quality fractal should compile");
    assert!(
        EffectRenderOp::Fractal { grade: fractal_op(&graph).expect("low generator") }
            .estimated_cost()
            < 258
    );
}

#[test]
fn fractal_g6_builder_rejects_out_of_range_set_choice() {
    let effect = instantiate_effect_node(EffectType::Fractal)
        .expect("the fractal effect should instantiate");
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the fractal");
    overwrite_static_value(
        &mut document,
        "fractal.set_choice",
        serde_json::json!({"Enum": "7"}),
    );
    let tampered: EffectNode = serde_json::from_value(document).expect("reopen the fractal node");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("a seventh set choice cannot be authored");
    assert!(matches!(
        error,
        EffectGraphBuildError::InvalidAuthorState {
            effect_id: reported,
            ..
        } if reported == effect_id
    ));
}

fn cell_pattern_op(graph: &EffectRenderGraph) -> Option<crate::CellPatternGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::CellPattern { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::CellPattern { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_cell_pattern(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::CellPattern)
        .expect("the cell pattern effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::CellPattern.property_path(parameter),
                value: value.clone(),
            })
            .expect("the cell pattern parameter should be assignable");
    }
    effect
}

#[test]
fn cell_pattern_defaults_append_exactly_one_generator_node() {
    let effect_type = EffectType::CellPattern;
    let properties = default_properties_for(effect_type.clone());
    assert_eq!(properties.iter().count(), 14);
    let expected = [
        ("pattern", "单元格图案"),
        ("invert", "反转"),
        ("contrast", "对比度"),
        ("overflow", "溢出"),
        ("disperse", "分散"),
        ("size", "大小"),
        ("offset", "偏移"),
        ("tiling", "启用平铺"),
        ("cells_horizontal", "水平单元格"),
        ("cells_vertical", "垂直单元格"),
        ("evolution", "演化"),
        ("cycle_evolution", "循环演化"),
        ("cycle_revolutions", "循环（旋转次数）"),
        ("seed", "随机植入"),
    ];
    for (order, (parameter, name)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("单元格图案")
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }
    let size = properties
        .property(&effect_type.property_path("size"))
        .expect("the cell size should be defined");
    assert_eq!(size.descriptor.schema.unit, ParameterUnit::Pixels);
    let offset = properties
        .property(&effect_type.property_path("offset"))
        .expect("the cell offset should be defined");
    assert_eq!(offset.descriptor.schema.unit, ParameterUnit::Pixels);
    let pattern = properties
        .property(&effect_type.property_path("pattern"))
        .expect("the cell type should be defined");
    assert_eq!(pattern.descriptor.schema.enum_options.len(), 12);
    assert_eq!(pattern.descriptor.schema.enum_options[0].key, "bubbles");
    let overflow = properties
        .property(&effect_type.property_path("overflow"))
        .expect("the overflow mode should be defined");
    assert_eq!(overflow.descriptor.schema.enum_options.len(), 3);
    assert_eq!(overflow.descriptor.schema.enum_options[0].key, "clip");

    let effect = instantiate_effect_node(EffectType::CellPattern)
        .expect("the cell pattern effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default cell pattern should compile");
    // The graph always carries a source node; the generator adds one more.
    assert_eq!(graph.nodes.len(), 2);
    let mut effect_nodes = 0;
    for node in &graph.nodes {
        if let EffectGraphNodeKind::UnaryEffect { .. } | EffectGraphNodeKind::DomainEffect { .. } =
            &node.kind
        {
            effect_nodes += 1;
        }
    }
    assert_eq!(effect_nodes, 1);
    let grade = cell_pattern_op(&graph).expect("the default parameters emit the generator");
    assert_eq!(
        grade.gpu_controls(),
        (
            [60.0, 128.0, 128.0, 1.0],
            [4.0, 4.0, 0.0, 100.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, 0.0],
        )
    );
    assert_eq!(grade.header_flags(), 0);
    assert_eq!(grade.pattern(), crate::CellPatternType::Bubbles);
    assert_eq!(grade.overflow(), crate::CellPatternOverflow::Clip);
    assert!(!grade.is_identity());
    let compiled = crate::compile_reference_render_graph(graph).expect("compile the generator");
    assert_eq!(
        compiled.execution_envelope().aggregate().roi_propagation,
        crate::EffectRoiPropagation::PixelLocal
    );

    // Measured against the tree at HEAD 385def04: hash 104 and shape 105
    // were the maxima (HDR tone mapping and cell pattern), so the cell
    // pattern took hash 104, shape 105 and the 104th effect-library slot.
    let op = EffectRenderOp::CellPattern { grade };
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        105
    );
    assert!(EffectType::BUILTINS.contains(&EffectType::CellPattern));
    let mut actual = std::collections::hash_map::DefaultHasher::new();
    op.hash_signature(&mut actual);
    let mut expected = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(&104u8, &mut expected);
    let (params, color, extra0, _extra1) = grade.gpu_controls();
    for cell in [params, color, extra0] {
        std::hash::Hash::hash(&cell.map(f32::to_bits), &mut expected);
    }
    std::hash::Hash::hash(&grade.pattern().index(), &mut expected);
    std::hash::Hash::hash(&grade.overflow().index(), &mut expected);
    std::hash::Hash::hash(&grade.invert(), &mut expected);
    std::hash::Hash::hash(&grade.tiling(), &mut expected);
    std::hash::Hash::hash(&grade.cycle_evolution(), &mut expected);
    assert_eq!(
        std::hash::Hasher::finish(&actual),
        std::hash::Hasher::finish(&expected)
    );
}

#[test]
fn cell_pattern_authored_configuration_reaches_the_op() {
    let effect = author_cell_pattern(&[
        ("pattern", PropertyValue::Enum("crystals".to_owned())),
        ("invert", PropertyValue::Bool(true)),
        ("contrast", PropertyValue::Float(250.0)),
        ("overflow", PropertyValue::Enum("wrap_back".to_owned())),
        ("disperse", PropertyValue::Float(0.5)),
        ("size", PropertyValue::Float(32.0)),
        ("offset", PropertyValue::Vec2(glam::Vec2::new(10.0, 20.0))),
        ("tiling", PropertyValue::Bool(true)),
        ("cells_horizontal", PropertyValue::Float(3.0)),
        ("cells_vertical", PropertyValue::Float(5.0)),
        ("evolution", PropertyValue::Float(2.5)),
        ("cycle_evolution", PropertyValue::Bool(true)),
        ("cycle_revolutions", PropertyValue::Float(4.0)),
        ("seed", PropertyValue::Float(7.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored cell pattern should compile");
    let grade = cell_pattern_op(&graph).expect("the authored parameters emit the generator");
    assert_eq!(grade.pattern(), crate::CellPatternType::Crystals);
    assert_eq!(grade.overflow(), crate::CellPatternOverflow::WrapBack);
    assert!(grade.invert());
    assert!(grade.tiling());
    assert!(grade.cycle_evolution());
    assert_eq!(grade.contrast(), 250.0);
    assert_eq!(grade.disperse(), 0.5);
    assert_eq!(grade.size(), 32.0);
    assert_eq!(grade.offset(), [10.0, 20.0]);
    assert_eq!(grade.cells_horizontal(), 3.0);
    assert_eq!(grade.cells_vertical(), 5.0);
    assert_eq!(grade.evolution(), 2.5);
    assert_eq!(grade.cycle_revolutions(), 4.0);
    assert_eq!(grade.seed(), 7.0);
    // Every authored header field is packed into the flag word.
    assert_eq!(grade.header_flags(), 0b111);
}

#[test]
fn cell_pattern_builder_rejects_out_of_range_parameters() {
    let effect = instantiate_effect_node(EffectType::CellPattern)
        .expect("the cell pattern effect should instantiate");
    let effect_id = effect.id;

    let mut document = serde_json::to_value(&effect).expect("serialize the cell pattern");
    overwrite_static_value(
        &mut document,
        "cell_pattern.size",
        serde_json::json!({"Float": 1.0}),
    );
    let tampered: EffectNode =
        serde_json::from_value(document).expect("reopen the cell pattern node");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("a cell size below the minimum cannot be authored through the schema");
    assert!(matches!(
        error,
        EffectGraphBuildError::InvalidAuthorState {
            effect_id: reported,
            ..
        } if reported == effect_id
    ));
    // The parameter layer rejects the persisted value before the builder's
    // own range guard runs, but both routes surface as an invalid author
    // state rather than silently clamping the cell to a legal size.
    assert!(format!("{error:?}").contains("outside"), "{error:?}");
}

#[test]
fn cell_pattern_round_trips_through_serialization() {
    let effect = author_cell_pattern(&[
        ("pattern", PropertyValue::Enum("mixed_crystals".to_owned())),
        ("contrast", PropertyValue::Float(140.0)),
        ("size", PropertyValue::Float(48.0)),
        ("tiling", PropertyValue::Bool(true)),
        ("cells_horizontal", PropertyValue::Float(6.0)),
        ("evolution", PropertyValue::Float(-3.25)),
        ("seed", PropertyValue::Float(11.0)),
    ]);
    let document = serde_json::to_value(&effect).expect("serialize the cell pattern");
    let reopened: EffectNode =
        serde_json::from_value(document).expect("reopen the cell pattern node");
    assert_eq!(reopened, effect);
    assert_eq!(reopened.effect_type.key(), "builtin.cell_pattern");
    let before = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored cell pattern should compile");
    let after = build_effect_render_graph(&[reopened], tt(0), TEST_WORKING_SPACE)
        .expect("the reopened cell pattern should compile");
    assert_eq!(cell_pattern_op(&before), cell_pattern_op(&after));
    assert_eq!(
        cell_pattern_op(&after)
            .expect("the reopened parameters emit the generator")
            .pattern(),
        crate::CellPatternType::MixedCrystals
    );
}

fn circle_ellipse_op(graph: &EffectRenderGraph) -> Option<crate::CircleEllipseGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::CircleEllipse { grade }, ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::CircleEllipse { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn circle_ellipse_v2_op(graph: &EffectRenderGraph) -> Option<crate::CircleEllipseV2Grade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::CircleEllipseV2 { grade }, ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::CircleEllipseV2 { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_legacy_circle_ellipse(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::CircleEllipse);
    effect.properties = legacy_circle_ellipse_properties();
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::CircleEllipse.property_path(parameter),
                value: value.clone(),
            })
            .expect("the legacy circle parameter should be assignable");
    }
    effect
}

fn author_circle_ellipse(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::CircleEllipse)
        .expect("the circle effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::CircleEllipse.property_path(parameter),
                value: value.clone(),
            })
            .expect("the circle parameter should be assignable");
    }
    effect
}

#[test]
fn circle_ellipse_defaults_match_the_dump() {
    let effect_type = EffectType::CircleEllipse;
    let properties = default_properties_for(effect_type.clone());
    let expected = [
        ("center", "中心", ParameterUnit::Pixels),
        ("radius", "半径", ParameterUnit::Pixels),
        ("radius_y", "半径 Y", ParameterUnit::Pixels),
        ("edge_mode", "边缘", ParameterUnit::Unitless),
        ("context_slider", "上下文滑块", ParameterUnit::Unitless),
        ("feather_outer", "外侧羽化", ParameterUnit::Pixels),
        ("feather_inner", "内侧羽化", ParameterUnit::Pixels),
        ("invert", "反转", ParameterUnit::Unitless),
        ("color", "颜色", ParameterUnit::Unitless),
        ("opacity", "不透明度", ParameterUnit::Percent),
        ("blend_mode", "混合模式", ParameterUnit::Unitless),
    ];
    assert_eq!(properties.iter().count(), expected.len());
    assert_eq!(expected.len(), 11, "fresh v2 schema has eleven controls");
    for (order, (parameter, name, unit)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(property.descriptor.schema.unit, *unit);
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("圆形与椭圆")
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }
    // Fresh schema carries `radius_y` and the five-mode menu, not the old
    // numeric `edge`; old stored bags keep the frozen legacy schema.
    assert!(properties.property(&effect_type.property_path("edge")).is_none());
    let radius_y = properties
        .property(&effect_type.property_path("radius_y"))
        .expect("radius_y should be defined");
    assert_eq!(
        radius_y.descriptor.schema.default_value,
        PropertyValue::Float(75.0)
    );
    assert!(radius_y.descriptor.schema.is_animatable);
    let edge_mode = properties
        .property(&effect_type.property_path("edge_mode"))
        .expect("edge_mode should be defined");
    assert_eq!(
        edge_mode.descriptor.schema.default_value,
        PropertyValue::Enum("none".to_owned())
    );
    assert!(!edge_mode.descriptor.schema.is_animatable);
    assert_eq!(
        edge_mode
            .descriptor
            .schema
            .enum_options
            .iter()
            .map(|option| option.key.as_str())
            .collect::<Vec<_>>(),
        [
            "none",
            "edge_radius",
            "thickness",
            "thickness_radius",
            "thickness_feather_radius",
        ]
    );

    let effect = instantiate_effect_node(EffectType::CircleEllipse)
        .expect("the circle effect should instantiate");
    assert_eq!(effect.properties.iter().count(), 11);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default circle should compile");
    assert!(circle_ellipse_op(&graph).is_none());
    let grade = circle_ellipse_v2_op(&graph).expect("the default parameters emit the v2 generator");
    assert_eq!(
        grade.gpu_controls(),
        (
            [128.0, 128.0, 75.0, 75.0],
            [1.0, 1.0, 1.0, 1.0],
            [0.0; 4],
            [0.0; 4],
        )
    );
    assert_eq!(grade.center(), [128.0, 128.0]);
    assert_eq!(grade.radius(), 75.0);
    assert_eq!(grade.radius_y(), 75.0);
    assert_eq!(grade.edge_mode(), crate::CircleEllipseEdgeMode::None);
    assert_eq!(grade.context_slider(), 0.0);
    assert_eq!(grade.blend_mode(), mondrian_core::BlendMode::Normal);
    assert!(!grade.invert());
    assert!(!grade.is_identity());
    let compiled = crate::compile_reference_render_graph(graph).expect("compile the generator");
    assert_eq!(
        compiled.execution_envelope().aggregate().roi_propagation,
        crate::EffectRoiPropagation::PixelLocal
    );
}

#[test]
fn circle_ellipse_builder_appends_the_generator() {
    let effect = instantiate_effect_node(EffectType::CircleEllipse)
        .expect("the circle effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default circle should compile");
    let mut effect_nodes = 0;
    for node in &graph.nodes {
        if let EffectGraphNodeKind::UnaryEffect { .. } | EffectGraphNodeKind::DomainEffect { .. } =
            &node.kind
        {
            effect_nodes += 1;
        }
    }
    assert_eq!(effect_nodes, 1);
    assert!(circle_ellipse_v2_op(&graph).is_some());
    assert!(circle_ellipse_op(&graph).is_none());

    // Zero opacity is the only identity, so the builder elides the op.
    let effect = author_circle_ellipse(&[("opacity", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("zero opacity compiles");
    assert!(circle_ellipse_v2_op(&graph).is_none());
    assert!(circle_ellipse_op(&graph).is_none());

    // A single zero axis is a degenerate ellipse: an empty paint, but not
    // an identity, so the builder still emits it (inverting it reveals the
    // whole frame).
    let effect = author_circle_ellipse(&[("radius", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("a zero X semi-axis compiles");
    let grade = circle_ellipse_v2_op(&graph).expect("a degenerate ellipse is not an identity");
    assert_eq!(grade.radius(), 0.0);
    assert_eq!(grade.radius_y(), 75.0);
    assert!(!grade.is_identity());
    assert_eq!(grade.coverage(128, 128), 0.0);

    // Both axes zero on the circle path keep the soft dot: at a centre on
    // a pixel centre the dot is half coverage.
    let dot = author_circle_ellipse(&[
        ("center", PropertyValue::Vec2(glam::Vec2::new(0.5, 0.5))),
        ("radius", PropertyValue::Float(0.0)),
        ("radius_y", PropertyValue::Float(0.0)),
    ]);
    let graph = build_effect_render_graph(&[dot], tt(0), TEST_WORKING_SPACE)
        .expect("a both-zero circle compiles");
    let grade = circle_ellipse_v2_op(&graph).expect("the soft dot is not an identity");
    assert!(!grade.is_identity());
    assert_eq!(grade.coverage(0, 0), 0.5);
    assert_eq!(grade.coverage(1, 0), 0.0);
}

#[test]
fn legacy_circle_ellipse_context_slider_stays_lazy() {
    use std::hash::Hasher as _;

    let default_effect = author_legacy_circle_ellipse(&[]);
    let default_graph = build_effect_render_graph(&[default_effect], tt(0), TEST_WORKING_SPACE)
        .expect("the legacy default circle should compile");
    assert!(circle_ellipse_v2_op(&default_graph).is_none());
    let default_grade =
        circle_ellipse_op(&default_graph).expect("the legacy default emits the v1 generator");
    assert_eq!(default_grade.edge(), 1.0);
    assert_eq!(
        default_grade.gpu_controls(),
        (
            [128.0, 128.0, 75.0, 1.0],
            [1.0, 1.0, 1.0, 1.0],
            [0.0; 4],
            [0.0; 4],
        )
    );

    // The lazy slider is part of the legacy schema, but it may change
    // neither the uniforms nor the effect cache key.
    let slid_effect =
        author_legacy_circle_ellipse(&[("context_slider", PropertyValue::Float(9_999.0))]);
    let slid_graph = build_effect_render_graph(&[slid_effect], tt(0), TEST_WORKING_SPACE)
        .expect("the legacy lazy slider does not change the graph");
    let slid_grade = circle_ellipse_op(&slid_graph).expect("the generator is still emitted");
    assert_eq!(slid_grade.gpu_controls(), default_grade.gpu_controls());

    let hash_of = |grade: crate::CircleEllipseGrade| {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        EffectRenderOp::CircleEllipse { grade }.hash_signature(&mut hasher);
        hasher.finish()
    };
    assert_eq!(hash_of(slid_grade), hash_of(default_grade));

    // The same comparator does see a real edit, including state that only
    // lives in the uniform header (`invert`) and the blend mode.
    let bigger_effect = author_legacy_circle_ellipse(&[("radius", PropertyValue::Float(90.0))]);
    let bigger_graph = build_effect_render_graph(&[bigger_effect], tt(0), TEST_WORKING_SPACE)
        .expect("a bigger legacy circle compiles");
    let bigger_grade = circle_ellipse_op(&bigger_graph).expect("the generator is still emitted");
    assert_ne!(hash_of(bigger_grade), hash_of(default_grade));

    let inverted_effect = author_legacy_circle_ellipse(&[("invert", PropertyValue::Bool(true))]);
    let inverted_graph = build_effect_render_graph(&[inverted_effect], tt(0), TEST_WORKING_SPACE)
        .expect("an inverted legacy circle compiles");
    let inverted_grade =
        circle_ellipse_op(&inverted_graph).expect("the generator is still emitted");
    assert_eq!(inverted_grade.gpu_controls(), default_grade.gpu_controls());
    assert_ne!(hash_of(inverted_grade), hash_of(default_grade));

    let blended_effect =
        author_legacy_circle_ellipse(&[("blend_mode", PropertyValue::Enum("screen".to_owned()))]);
    let blended_graph = build_effect_render_graph(&[blended_effect], tt(0), TEST_WORKING_SPACE)
        .expect("a blended legacy circle compiles");
    let blended_grade = circle_ellipse_op(&blended_graph).expect("the generator is still emitted");
    assert_eq!(blended_grade.gpu_controls(), default_grade.gpu_controls());
    assert_ne!(hash_of(blended_grade), hash_of(default_grade));

    // Every legacy numeric edge 1..=5 stays a legacy op with that width.
    for edge in [1.0_f32, 2.0, 3.0, 4.0, 5.0] {
        let node = author_legacy_circle_ellipse(&[("edge", PropertyValue::Float(edge))]);
        let graph = build_effect_render_graph(&[node], tt(0), TEST_WORKING_SPACE)
            .expect("legacy edge width compiles");
        assert!(circle_ellipse_v2_op(&graph).is_none());
        let grade = circle_ellipse_op(&graph).expect("legacy edge emits the v1 generator");
        assert_eq!(grade.edge(), edge);
    }
}

fn stroke_op(graph: &EffectRenderGraph) -> Option<crate::StrokeGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Stroke { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Stroke { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_stroke(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Stroke).expect("the stroke effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Stroke.property_path(parameter),
                value: value.clone(),
            })
            .expect("the stroke parameter should be assignable");
    }
    effect
}

#[test]
fn stroke_defaults_match_the_dump() {
    let effect_type = EffectType::Stroke;
    let properties = default_properties_for(effect_type.clone());
    let expected = [
        ("path", "路径", ParameterUnit::Unitless),
        ("all_masks", "所有蒙版", ParameterUnit::Unitless),
        ("sequential_stroke", "连续描边", ParameterUnit::Unitless),
        ("color", "颜色", ParameterUnit::Unitless),
        ("brush_size", "画笔大小", ParameterUnit::Pixels),
        ("brush_hardness", "画笔硬度", ParameterUnit::Normalized),
        ("opacity", "不透明度", ParameterUnit::Normalized),
        ("start", "起点", ParameterUnit::Percent),
        ("end", "终点", ParameterUnit::Percent),
        ("spacing", "间距", ParameterUnit::Percent),
        ("paint_style", "描边样式", ParameterUnit::Unitless),
    ];
    assert_eq!(properties.iter().count(), expected.len());
    for (order, (parameter, name, unit)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(property.descriptor.schema.unit, *unit);
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("描边")
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }
    assert_eq!(
        effect_type.property_namespace(),
        "stroke",
        "the namespace is the FTL key stem"
    );

    let effect =
        instantiate_effect_node(EffectType::Stroke).expect("the stroke effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default stroke should compile");
    let grade = stroke_op(&graph).expect("the default parameters emit the band");
    assert_eq!(
        grade.gpu_controls(),
        ([1, 0, 0, 0], [1.0, 1.0, 1.0, 1.0], [2.0, 0.75, 0.0, 0.0])
    );
    assert_eq!(grade.paint_style(), crate::StrokePaintStyle::OnOriginal);
    assert!(!grade.is_identity());
    let compiled = crate::compile_reference_render_graph(graph).expect("compile the band");
    // The contour search reads the whole frame, so the ROI is not pixel
    // local even though the kernel writes in place.
    assert_eq!(
        compiled.execution_envelope().aggregate().roi_propagation,
        crate::EffectRoiPropagation::FullFrame
    );
}

#[test]
fn stroke_builder_appends_the_band() {
    let effect =
        instantiate_effect_node(EffectType::Stroke).expect("the stroke effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default stroke should compile");
    let mut effect_nodes = 0;
    for node in &graph.nodes {
        if let EffectGraphNodeKind::UnaryEffect { .. } | EffectGraphNodeKind::DomainEffect { .. } =
            &node.kind
        {
            effect_nodes += 1;
        }
    }
    assert_eq!(effect_nodes, 1);

    // A zero brush and a zero opacity are the two documented identities.
    let effect = author_stroke(&[("brush_size", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("a zero brush compiles");
    assert!(stroke_op(&graph).is_none());
    let effect = author_stroke(&[("opacity", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("zero opacity compiles");
    assert!(stroke_op(&graph).is_none());

    let effect = author_stroke(&[
        ("brush_size", PropertyValue::Float(40.0)),
        ("brush_hardness", PropertyValue::Float(0.0)),
        (
            "paint_style",
            PropertyValue::Enum("reveal_original".to_owned()),
        ),
        (
            "color",
            PropertyValue::Color(Color { r: 0.0, g: 0.5, b: 1.0, a: 1.0 }),
        ),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("an authored stroke compiles");
    let grade = stroke_op(&graph).expect("the authored band is emitted");
    assert_eq!(
        grade.gpu_controls(),
        ([3, 0, 0, 0], [0.0, 0.5, 1.0, 1.0], [40.0, 0.0, 0.0, 0.0])
    );
}

#[test]
fn stroke_rejects_out_of_range_parameters() {
    for (parameter, value) in [
        ("brush_size", 201.0),
        ("brush_hardness", 0.96),
        ("opacity", 1.01),
    ] {
        let mut effect = instantiate_effect_node(EffectType::Stroke)
            .expect("the stroke effect should instantiate");
        let error = effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Stroke.property_path(parameter),
                value: PropertyValue::Float(value),
            })
            .expect_err("the author value is outside the declared range");
        assert!(
            format!("{error:?}").contains("outside"),
            "{parameter}: {error:?}"
        );
    }
}

#[test]
fn stroke_lazy_parameters_are_inert() {
    use std::hash::Hasher as _;

    let default_effect = author_stroke(&[]);
    let default_graph = build_effect_render_graph(&[default_effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default stroke should compile");
    let default_grade = stroke_op(&default_graph).expect("the default parameters emit the band");

    // The six path-layout parameters are part of the schema so they show
    // up in the UI and survive serialization, but they may change neither
    // the uniform nor the effect cache key.
    let lazy_effect = author_stroke(&[
        ("path", PropertyValue::Float(9.0)),
        ("all_masks", PropertyValue::Float(1.0)),
        ("sequential_stroke", PropertyValue::Float(0.0)),
        ("start", PropertyValue::Float(10.0)),
        ("end", PropertyValue::Float(90.0)),
        ("spacing", PropertyValue::Float(33.0)),
    ]);
    let lazy_graph = build_effect_render_graph(&[lazy_effect], tt(0), TEST_WORKING_SPACE)
        .expect("the lazy parameters do not change the graph");
    let lazy_grade = stroke_op(&lazy_graph).expect("the band is still emitted");
    assert_eq!(lazy_grade.gpu_controls(), default_grade.gpu_controls());

    let hash_of = |grade: crate::StrokeGrade| {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        EffectRenderOp::Stroke { grade }.hash_signature(&mut hasher);
        hasher.finish()
    };
    assert_eq!(hash_of(lazy_grade), hash_of(default_grade));

    // The same comparator does see a real edit.
    let bigger_effect = author_stroke(&[("brush_size", PropertyValue::Float(40.0))]);
    let bigger_graph = build_effect_render_graph(&[bigger_effect], tt(0), TEST_WORKING_SPACE)
        .expect("a bigger band compiles");
    let bigger_grade = stroke_op(&bigger_graph).expect("the band is still emitted");
    assert_ne!(hash_of(bigger_grade), hash_of(default_grade));
}

fn fill_op(graph: &EffectRenderGraph) -> Option<crate::FillGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Fill { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Fill { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_fill(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Fill).expect("the fill effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Fill.property_path(parameter),
                value: value.clone(),
            })
            .expect("the fill parameter should be assignable");
    }
    effect
}

#[test]
fn fill_defaults_match_the_dump() {
    let effect_type = EffectType::Fill;
    let properties = default_properties_for(effect_type.clone());
    let expected = [
        ("fill_mask", "填充蒙版", ParameterUnit::Unitless),
        ("all_masks", "所有蒙版", ParameterUnit::Normalized),
        ("color", "颜色", ParameterUnit::Unitless),
        ("invert", "反转", ParameterUnit::Unitless),
        ("feather_x", "水平羽化", ParameterUnit::Pixels),
        ("feather_y", "垂直羽化", ParameterUnit::Pixels),
        ("opacity", "不透明度", ParameterUnit::Normalized),
    ];
    assert_eq!(properties.iter().count(), expected.len());
    for (order, (parameter, name, unit)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(property.descriptor.schema.unit, *unit);
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("填充")
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }
    assert_eq!(
        effect_type.property_namespace(),
        "fill",
        "the namespace is the FTL key stem"
    );
    // The dump declares a hard range for the feather and the opacity, so an
    // out-of-range author value has to be rejected at the mutation.
    for (parameter, value) in [
        ("feather_x", 1000.0),
        ("feather_y", 1000.0),
        ("opacity", 1.01),
    ] {
        let mut effect =
            instantiate_effect_node(EffectType::Fill).expect("the fill effect should instantiate");
        let error = effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Fill.property_path(parameter),
                value: PropertyValue::Float(value),
            })
            .expect_err("the author value is outside the declared range");
        assert!(
            format!("{error:?}").contains("outside"),
            "{parameter}: {error:?}"
        );
    }

    let effect = author_fill(&[]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default fill should compile");
    let grade = fill_op(&graph).expect("the default parameters emit the fill");
    // The dump's defaults: no feather, pure red, opaque. `opacity` is 0..1,
    // so the uniform cell carries the authored value unchanged.
    assert_eq!(
        grade.gpu_controls(),
        ([0.0, 0.0, 0.0, 0.0], [1.0, 0.0, 0.0, 1.0])
    );
    assert!(!grade.invert());
    assert!(!grade.is_identity());
    let compiled = crate::compile_reference_render_graph(graph).expect("compile the fill");
    // A pure per-pixel generator reads no neighbour, so its ROI stays local.
    assert_eq!(
        compiled.execution_envelope().aggregate().roi_propagation,
        crate::EffectRoiPropagation::PixelLocal
    );
}

#[test]
fn fill_defaults_build_one_fill_op() {
    let effect = author_fill(&[]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default fill should compile");
    let mut effect_nodes = 0;
    for node in &graph.nodes {
        if let EffectGraphNodeKind::UnaryEffect { .. } | EffectGraphNodeKind::DomainEffect { .. } =
            &node.kind
        {
            effect_nodes += 1;
        }
    }
    assert_eq!(effect_nodes, 1);
    let grade = fill_op(&graph).expect("the default parameters emit the fill");
    // The fused point stage writes in place: no scratch frame, cost one.
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&EffectRenderOp::Fill { grade }),
        0
    );
}

#[test]
fn fill_opacity_zero_appends_nothing() {
    let effect = author_fill(&[("opacity", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("zero opacity compiles");
    assert!(fill_op(&graph).is_none());
    let effect_nodes = graph
        .nodes
        .iter()
        .filter(|node| {
            matches!(
                node.kind,
                EffectGraphNodeKind::UnaryEffect { .. } | EffectGraphNodeKind::DomainEffect { .. }
            )
        })
        .count();
    assert_eq!(effect_nodes, 0, "zero opacity must append no operation");

    // Inverting a hard-edged fill is the other identity: the coverage is
    // exactly 1.0, so the complement paints nothing.
    let effect = author_fill(&[("invert", PropertyValue::Bool(true))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("an inverted hard edge compiles");
    assert!(fill_op(&graph).is_none());
}

#[test]
fn fill_invalid_color_is_an_author_error() {
    // Design §1.7 asks for `InvalidAuthorState` here, but the property type
    // check fires first: the schema declares `color` as a colour, so the
    // authoring boundary rejects a float before any graph builder runs. The
    // builder keeps its own defensive arm for symmetry with the other
    // generators, but this test can only pin the guard that actually fires.
    let mut effect =
        instantiate_effect_node(EffectType::Fill).expect("the fill effect should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Fill.property_path("color"),
            value: PropertyValue::Float(0.5),
        })
        .expect_err("a float colour is not a legal fill author state");
    let reason = format!("{error:?}");
    assert!(
        reason.contains("effect.fill.color"),
        "the rejection must name the colour property: {reason}"
    );
    assert!(
        !reason.contains("fill colour must be a colour"),
        "the graph builder is never reached: {reason}"
    );
}

#[test]
fn fill_gpu_plan_has_one_point_op() {
    let grade = crate::FillGrade::new(3.0, 2.0, true, [0.2, 0.4, 0.6], 0.8)
        .expect("the grade should validate");
    let mut builder = EffectGraphBuilderState::new();
    builder.append_unary(EffectRenderOp::Fill { grade });
    let compiled = crate::compile_reference_render_graph(builder.finish())
        .expect("the fill graph should compile");
    let plan = crate::lower_effect_graph_to_gpu_plan(&compiled)
        .expect("the fill lowers to the fused point stage");
    assert_eq!(plan.operations().len(), 1);
    let crate::EffectGpuPointOp::Fill { grade: planned } = plan.operations()[0] else {
        panic!("expected a fill point op, got {:?}", plan.operations()[0]);
    };
    assert_eq!(planned, grade);
    assert_eq!(
        planned.gpu_controls(),
        ([3.0, 2.0, 0.0, 0.0], [0.2, 0.4, 0.6, 0.8])
    );
    // No spatial pass: the fill is a point operation, so the plan must not
    // ask the spatial driver for a kernel.
    assert!(crate::spatial_pass_for(&EffectRenderOp::Fill { grade }).is_none());
}

#[test]
fn fill_mask_parameters_require_a_real_source() {
    use std::hash::Hasher as _;

    let default_effect = author_fill(&[]);
    let default_graph = build_effect_render_graph(&[default_effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default fill should compile");
    let default_grade = fill_op(&default_graph).expect("the default parameters emit the fill");

    // A selected mask is executable authoring intent, not an inert hint.
    let lazy_effect = author_fill(&[
        ("fill_mask", PropertyValue::Float(7.0)),
        ("all_masks", PropertyValue::Float(1.0)),
    ]);
    assert!(
        matches!(build_effect_render_graph(&[lazy_effect], tt(0), TEST_WORKING_SPACE),
        Err(EffectGraphBuildError::InvalidAuthorState { reason, .. })
            if reason.contains("missing or disabled"))
    );

    let hash_of = |grade: crate::FillGrade| {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        EffectRenderOp::Fill { grade }.hash_signature(&mut hasher);
        hasher.finish()
    };

    // The same comparator does see a real edit.
    let feathered = author_fill(&[("feather_x", PropertyValue::Float(12.0))]);
    let feathered_graph = build_effect_render_graph(&[feathered], tt(0), TEST_WORKING_SPACE)
        .expect("a feathered fill compiles");
    let feathered_grade = fill_op(&feathered_graph).expect("the fill is still emitted");
    assert_ne!(hash_of(feathered_grade), hash_of(default_grade));

    // `invert` rides in the uniform header rather than in `gpu_controls`, so
    // it must not move the surface but it must move the cache key. A hard
    // edge cannot show that (it is the documented identity), hence the
    // feather.
    let inverted = author_fill(&[
        ("feather_x", PropertyValue::Float(12.0)),
        ("invert", PropertyValue::Bool(true)),
    ]);
    let inverted_graph = build_effect_render_graph(&[inverted], tt(0), TEST_WORKING_SPACE)
        .expect("an inverted fill compiles");
    let inverted_grade = fill_op(&inverted_graph).expect("the fill is still emitted");
    assert_eq!(
        inverted_grade.gpu_controls(),
        feathered_grade.gpu_controls()
    );
    assert_ne!(hash_of(inverted_grade), hash_of(feathered_grade));
}

fn color_balance_op(graph: &EffectRenderGraph) -> Option<crate::ColorBalanceGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::ColorBalance { grade }, .. }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::ColorBalance { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_color_balance(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::ColorBalance)
        .expect("the color balance effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::ColorBalance.property_path(parameter),
                value: value.clone(),
            })
            .expect("the color balance parameter should be assignable");
    }
    effect
}

#[test]
fn color_balance_defaults_are_elided_from_the_graph() {
    // Every balance starts at zero and the switch is off, which is the
    // documented identity: there is nothing for the renderer to run.
    let effect = instantiate_effect_node(EffectType::ColorBalance)
        .expect("the color balance effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default color balance should compile");
    assert_eq!(color_balance_op(&graph), None);
}

#[test]
fn color_balance_preserve_luminosity_alone_is_elided_from_the_graph() {
    // The switch only rescales the shades the balances already produced, so
    // on its own it must stay an identity instead of emitting a no-op op.
    let effect = author_color_balance(&[("preserve_luminosity", PropertyValue::Bool(true))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the preserve-only color balance should compile");
    assert_eq!(color_balance_op(&graph), None);
}

#[test]
fn color_balance_authored_configuration_reaches_the_operation() {
    let effect = author_color_balance(&[
        ("shadow_red", PropertyValue::Float(100.0)),
        ("midtone_green", PropertyValue::Float(-50.0)),
        ("highlight_blue", PropertyValue::Float(25.0)),
        ("preserve_luminosity", PropertyValue::Bool(true)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored graph should build");
    let grade = color_balance_op(&graph).expect("the authored graph emits a node");
    assert_eq!(grade.shadow(), [100.0, 0.0, 0.0]);
    assert_eq!(grade.midtone(), [0.0, -50.0, 0.0]);
    assert_eq!(grade.highlight(), [0.0, 0.0, 25.0]);
    assert!(grade.preserve_luminosity());
    assert!(!grade.is_identity());
    // The fused point uniform carries the nine balances verbatim and the
    // switch as an extra flag.
    assert_eq!(
        grade.gpu_controls(),
        (
            [100.0, 0.0, 0.0, 0.0],
            [-50.0, 0.0, 0.0, 0.0],
            [25.0, 1.0, 0.0, 0.0]
        )
    );
}

#[test]
fn color_balance_authored_state_survives_project_serialization_round_trip() {
    let effect = author_color_balance(&[
        ("shadow_blue", PropertyValue::Float(-35.0)),
        ("midtone_red", PropertyValue::Float(20.0)),
        ("highlight_green", PropertyValue::Float(60.0)),
    ]);
    let wire = serde_json::to_string(&effect).expect("serialize the color balance node");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restore the color balance node");
    assert_eq!(restored.effect_type, EffectType::ColorBalance);
    assert_eq!(restored, effect);

    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate the restored color balance node");
    let grade = color_balance_op(&graph).expect("restored state reaches the op");
    assert_eq!(grade.shadow(), [0.0, 0.0, -35.0]);
    assert_eq!(grade.midtone(), [20.0, 0.0, 0.0]);
    assert_eq!(grade.highlight(), [0.0, 60.0, 0.0]);
    assert!(!grade.preserve_luminosity());
}

#[test]
fn color_balance_out_of_range_amount_is_rejected_at_authoring() {
    for amount in [-101.0, 101.0] {
        let mut effect = instantiate_effect_node(EffectType::ColorBalance)
            .expect("the color balance effect should instantiate");
        let error = effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::ColorBalance.property_path("shadow_red"),
                value: PropertyValue::Float(amount),
            })
            .expect_err("an out-of-range balance must be rejected");
        let rendered = format!("{error:?}");
        assert!(rendered.contains("outside [-100, 100]"), "{rendered}");
    }
}

fn selective_color_op(graph: &EffectRenderGraph) -> Option<crate::SelectiveColorGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::SelectiveColor { grade }, ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::SelectiveColor { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_selective_color(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::SelectiveColor)
        .expect("the selective color effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::SelectiveColor.property_path(parameter),
                value: value.clone(),
            })
            .expect("the selective color parameter should be assignable");
    }
    effect
}

#[test]
fn selective_color_defaults_build_no_stage() {
    // All forty sliders default to zero, which is the documented identity:
    // there is nothing for the renderer to run.
    let effect = instantiate_effect_node(EffectType::SelectiveColor)
        .expect("the selective color effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default selective color should compile");
    assert_eq!(selective_color_op(&graph), None);
}

#[test]
fn selective_color_lowers_to_a_spatial_stage() {
    let effect = author_selective_color(&[
        ("method", PropertyValue::Enum("absolute".to_owned())),
        ("colors", PropertyValue::Enum("reds".to_owned())),
        ("reds_cyan", PropertyValue::Float(50.0)),
        ("reds_black", PropertyValue::Float(-25.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored selective color graph should build");
    let grade = selective_color_op(&graph).expect("the authored graph emits a node");
    assert_eq!(grade.method(), crate::SelectiveColorMethod::Absolute);
    assert_eq!(grade.range(), crate::SelectiveColorRange::Reds);
    assert_eq!(grade.trim(), [0.0; 4]);
    assert_eq!(grade.deltas()[0], [0.5, 0.0, 0.0, -0.25]);
    assert!(!grade.is_identity());
    let op = graph
        .nodes
        .iter()
        .find_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect { op, .. }
            | EffectGraphNodeKind::DomainEffect { op, .. } => Some(op),
            _ => None,
        })
        .expect("the graph keeps the authored operation");
    assert!(matches!(
        crate::gpu_pipeline::spatial_pass_for(op),
        Some(crate::gpu_pipeline::EffectGpuSpatialPass::SelectiveColor { .. })
    ));
}

#[test]
fn selective_color_rejects_a_non_finite_parameter() {
    let effect = author_selective_color(&[("reds_cyan", PropertyValue::Float(100.0))]);
    let mut document = serde_json::to_value(&effect).expect("serialize the selective color");
    // Deserialization bypasses authoring validation, so an overflowing
    // float reaches the builder as an infinity.
    overwrite_static_value(
        &mut document,
        "selective_color.reds_cyan",
        serde_json::json!({ "Float": 1.0e39 }),
    );
    let tampered: EffectNode =
        serde_json::from_value(document).expect("restore the tampered selective color");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("a non-finite slider must fail closed");
    assert!(
        matches!(
            &error,
            EffectGraphBuildError::InvalidAuthorState { effect_key, .. }
                if effect_key == "builtin.selective_color"
        ),
        "{error:?}"
    );
}

fn roughen_edges_op(graph: &EffectRenderGraph) -> Option<crate::RoughenEdgesGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::RoughenEdges { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_roughen_edges(parameter: &str, value: PropertyValue) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::RoughenEdges)
        .expect("registered roughen edges definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::RoughenEdges.property_path(parameter),
            value,
        })
        .expect("authors roughen edges parameter");
    effect
}

#[test]
fn roughen_edges_defaults_build_one_spatial_stage() {
    let effect = instantiate_effect_node(EffectType::RoughenEdges)
        .expect("registered roughen edges definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds roughen edges graph");
    let stages = graph
        .nodes
        .iter()
        .filter(|node| {
            matches!(
                &node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::RoughenEdges { .. }, .. }
            )
        })
        .count();
    assert_eq!(stages, 1);
    let grade = roughen_edges_op(&graph).expect("roughen edges op");
    assert_eq!(grade.edge_type(), crate::RoughenEdgesType::Roughen);
    assert_eq!(grade.border(), 8.0);
    assert_eq!(grade.sharpness(), 1.0);
    assert_eq!(grade.influence(), 1.0);
    assert_eq!(grade.scale(), 100.0);
    assert_eq!(grade.stretch(), 0.0);
    assert_eq!(grade.offset(), [0.0, 0.0]);
    assert_eq!(grade.complexity(), 2);
    assert_eq!(grade.evolution(), 0.0);
    assert!(!grade.cycle_evolution());
    assert_eq!(grade.cycle(), 1);
    assert_eq!(grade.random_seed(), 0);
    assert!(!grade.is_identity());
    let op = graph
        .nodes
        .iter()
        .find_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect { op, .. }
            | EffectGraphNodeKind::DomainEffect { op, .. } => Some(op),
            _ => None,
        })
        .expect("the graph keeps the authored operation");
    assert!(matches!(
        crate::gpu_pipeline::spatial_pass_for(op),
        Some(crate::gpu_pipeline::EffectGpuSpatialPass::RoughenEdges { .. })
    ));
}

#[test]
fn roughen_edges_with_zero_border_builds_no_stage() {
    let effect = author_roughen_edges("border", PropertyValue::Float(0.0));
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds roughen edges graph");
    assert!(roughen_edges_op(&graph).is_none());
}

#[test]
fn roughen_edges_rejects_a_non_finite_parameter() {
    let effect = instantiate_effect_node(EffectType::RoughenEdges)
        .expect("registered roughen edges definition");
    let mut document = serde_json::to_value(&effect).expect("serialize the roughen edges");
    // Deserialization bypasses authoring validation, so an overflowing
    // float reaches the builder as an infinity.
    overwrite_static_value(
        &mut document,
        "roughen_edges.border",
        serde_json::json!({ "Float": 1.0e39 }),
    );
    let tampered: EffectNode =
        serde_json::from_value(document).expect("restore the tampered roughen edges");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("a non-finite border must fail closed");
    assert!(
        matches!(
            &error,
            EffectGraphBuildError::InvalidAuthorState { effect_key, .. }
                if effect_key == "builtin.roughen_edges"
        ),
        "{error:?}"
    );
}

fn eyedropper_fill_op(graph: &EffectRenderGraph) -> Option<crate::EyedropperFillGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::EyedropperFill { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_eyedropper_fill(parameter: &str, value: PropertyValue) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::EyedropperFill)
        .expect("registered eyedropper fill definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::EyedropperFill.property_path(parameter),
            value,
        })
        .expect("authors eyedropper fill parameter");
    effect
}

#[test]
fn eyedropper_fill_defaults_build_one_cpu_stage() {
    let definition =
        effect_definition(&EffectType::EyedropperFill).expect("eyedropper fill definition");
    assert_eq!(
        definition.default_properties().iter().count(),
        6,
        "the eyedropper fill schema keeps six parameters"
    );
    let mode_id = builtin_parameter_id(&EffectType::EyedropperFill, "average_mode");
    let mode = definition
        .default_properties()
        .iter()
        .find(|(_, property)| property.descriptor.parameter_id() == &mode_id)
        .expect("average mode property");
    let keys: Vec<&str> = mode
        .1
        .descriptor
        .schema
        .enum_options
        .iter()
        .map(|option| option.key.as_str())
        .collect();
    assert_eq!(keys, ["mean", "median", "mode", "luminance"]);

    let effect = instantiate_effect_node(EffectType::EyedropperFill)
        .expect("registered eyedropper fill definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds eyedropper fill graph");
    let stages = graph
        .nodes
        .iter()
        .filter(|node| {
            matches!(
                &node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::EyedropperFill { .. }, .. }
            )
        })
        .count();
    assert_eq!(stages, 1);
    let grade = eyedropper_fill_op(&graph).expect("eyedropper fill op");
    assert_eq!(grade.sample(), [128.0, 128.0]);
    assert_eq!(grade.radius(), 10.0);
    assert_eq!(grade.mode(), crate::AverageMode::Mean);
    assert!(!grade.preserve_alpha());
    assert_eq!(grade.blend_with_original(), 0.0);
    assert!(!grade.is_identity());
    let op = graph
        .nodes
        .iter()
        .find_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect { op, .. }
            | EffectGraphNodeKind::DomainEffect { op, .. } => Some(op),
            _ => None,
        })
        .expect("the graph keeps the authored operation");
    assert!(crate::gpu_pipeline::spatial_pass_for(op).is_none());
}

#[test]
fn eyedropper_fill_with_full_blend_builds_no_stage() {
    let effect = author_eyedropper_fill("blend_with_original", PropertyValue::Float(1.0));
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds eyedropper fill graph");
    assert!(eyedropper_fill_op(&graph).is_none());
}

#[test]
fn eyedropper_fill_samples_upstream_effects_in_a_chain() {
    let first = instantiate_effect_node(EffectType::Invert).expect("registered Invert");
    let second = instantiate_effect_node(EffectType::EyedropperFill)
        .expect("registered eyedropper fill definition");
    let graph = build_effect_render_graph(&[first, second], tt(0), TEST_WORKING_SPACE)
        .expect("builds the effect chain");
    assert!(eyedropper_fill_op(&graph).is_some());
    // The eyedropper node samples the frame produced by the upstream invert.
    let last = graph.nodes.last().expect("chain nodes");
    assert!(matches!(
        last.kind,
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::EyedropperFill { .. }, .. }
    ));
}

#[test]
fn eyedropper_fill_tracks_a_keyframed_sample_point() {
    let mut effect = instantiate_effect_node(EffectType::EyedropperFill)
        .expect("registered eyedropper fill definition");
    let path = EffectType::EyedropperFill.property_path("sample_x");
    effect
        .apply_property_mutation(PropertyMutation::SetKeyframe {
            path: path.clone(),
            keyframe: Keyframe::linear(tt(0), PropertyValue::Float(128.0)),
        })
        .expect("set the start keyframe");
    effect
        .apply_property_mutation(PropertyMutation::SetKeyframe {
            path,
            keyframe: Keyframe::linear(tt(10), PropertyValue::Float(576.0)),
        })
        .expect("set the end keyframe");
    let graph = build_effect_render_graph(&[effect], tt(5), TEST_WORKING_SPACE)
        .expect("builds the keyframed eyedropper fill");
    let grade = eyedropper_fill_op(&graph).expect("eyedropper fill op");
    assert!(
        (grade.sample()[0] - 352.0).abs() < 0.01,
        "{}",
        grade.sample()[0]
    );
    assert_eq!(grade.sample()[1], 128.0);
}

#[test]
fn eyedropper_fill_rejects_a_non_finite_parameter() {
    let effect = instantiate_effect_node(EffectType::EyedropperFill)
        .expect("registered eyedropper fill definition");
    let mut document = serde_json::to_value(&effect).expect("serialize the eyedropper fill");
    // Deserialization bypasses authoring validation, so an overflowing
    // float reaches the builder as an infinity.
    overwrite_static_value(
        &mut document,
        "eyedropper_fill.sample_x",
        serde_json::json!({ "Float": 1.0e39 }),
    );
    let tampered: EffectNode =
        serde_json::from_value(document).expect("restore the tampered eyedropper fill");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("a non-finite sample point must fail closed");
    assert!(
        matches!(
            &error,
            EffectGraphBuildError::InvalidAuthorState { effect_key, .. }
                if effect_key == "builtin.eyedropper_fill"
        ),
        "{error:?}"
    );
}

fn choker_op(graph: &EffectRenderGraph) -> Option<crate::ChokerGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Choker { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Choker { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_choker(choke: f32) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Choker).expect("the choker effect should instantiate");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Choker.property_path("choke"),
            value: PropertyValue::Float(choke),
        })
        .expect("the choker amount should be assignable");
    effect
}

#[test]
fn choker_defaults_are_elided_from_the_graph() {
    // A zero choke is the documented identity, so the builder must not emit
    // an operation at all: there is nothing for the renderer to run.
    let effect =
        instantiate_effect_node(EffectType::Choker).expect("the choker effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default choker should compile");
    assert_eq!(choker_op(&graph), None);
}

#[test]
fn choker_authored_amount_reaches_the_operation() {
    let eroded = author_choker(3.5);
    let graph = build_effect_render_graph(&[eroded], tt(0), TEST_WORKING_SPACE)
        .expect("the authored choker should build");
    let grade = choker_op(&graph).expect("a non-zero amount emits a node");
    assert_eq!(grade.choke(), 3.5);
    assert_eq!(grade.radius(), 4);
    assert!(!grade.dilates());
    // The stage uniform is [radius, mode, 0, 0] with mode 0 for the min
    // filter and 1 for the max filter.
    assert_eq!(grade.gpu_controls(), ([4.0, 0.0, 0.0, 0.0], [0.0; 4]));

    let dilated = author_choker(-4.0);
    let graph = build_effect_render_graph(&[dilated], tt(0), TEST_WORKING_SPACE)
        .expect("the authored dilation should build");
    let grade = choker_op(&graph).expect("a non-zero amount emits a node");
    assert_eq!(grade.choke(), -4.0);
    assert!(grade.dilates());
    assert_eq!(grade.gpu_controls(), ([4.0, 1.0, 0.0, 0.0], [0.0; 4]));
}

#[test]
fn choker_out_of_range_amount_is_rejected_at_authoring() {
    for choke in [100.1, -100.1] {
        let mut effect = instantiate_effect_node(EffectType::Choker)
            .expect("the choker effect should instantiate");
        let error = effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Choker.property_path("choke"),
                value: PropertyValue::Float(choke),
            })
            .expect_err("an out-of-range choke must be rejected");
        let rendered = format!("{error:?}");
        assert!(rendered.contains("outside [-100, 100]"), "{rendered}");
    }
}

#[test]
fn choker_authored_state_survives_project_serialization_round_trip() {
    let effect = author_choker(-6.0);
    let wire = serde_json::to_string(&effect).expect("serialize the choker node");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restore the choker node");
    assert_eq!(restored.effect_type, EffectType::Choker);
    assert_eq!(restored, effect);

    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate the restored choker node");
    let grade = choker_op(&graph).expect("restored state reaches the op");
    assert_eq!(grade.choke(), -6.0);
    assert!(grade.dilates());
    assert_eq!(grade.radius(), 6);
}

fn minimax_op(graph: &EffectRenderGraph) -> Option<crate::MinimaxGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Minimax { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Minimax { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_minimax(
    radius: f32,
    operation: &str,
    channel: &str,
    direction: &str,
    dont_shrink_edges: f32,
) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::Minimax)
        .expect("the minimax effect should instantiate");
    for (parameter, value) in [
        ("operation", PropertyValue::Enum(operation.to_owned())),
        ("channel", PropertyValue::Enum(channel.to_owned())),
        ("direction", PropertyValue::Enum(direction.to_owned())),
        ("radius", PropertyValue::Float(radius)),
        ("dont_shrink_edges", PropertyValue::Float(dont_shrink_edges)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Minimax.property_path(parameter),
                value,
            })
            .expect("the minimax parameter should be assignable");
    }
    effect
}

#[test]
fn minimax_defaults_are_elided_from_the_graph() {
    let effect = instantiate_effect_node(EffectType::Minimax)
        .expect("the minimax effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default minimax should compile");
    assert_eq!(minimax_op(&graph), None, "a zero radius is the identity");
}

#[test]
fn minimax_authored_state_reaches_the_operation() {
    let effect = author_minimax(2.4, "minimum_then_maximum", "alpha", "both", 1.0);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored minimax should build");
    let grade = minimax_op(&graph).expect("a non-zero radius emits a node");
    assert_eq!(grade.radius(), 2);
    assert_eq!(
        grade.operation(),
        crate::MinimaxOperation::MinimumThenMaximum
    );
    assert_eq!(grade.channel(), crate::MinimaxChannel::Alpha);
    assert_eq!(grade.direction(), crate::MinimaxDirection::Both);
    assert!(grade.dont_shrink_edges());
    assert_eq!(grade.pass_count(), 4);
    // The first pass packs [radius, axis, extreme, mask]; the authored mask
    // travels as-is and the shader strips alpha from minimum passes itself.
    assert_eq!(
        grade.gpu_controls(),
        ([2.0, 0.0, 0.0, 8.0], [1.0, 0.0, 0.0, 0.0])
    );
}

#[test]
fn minimax_menu_out_of_range_is_rejected_at_authoring() {
    let mut effect = instantiate_effect_node(EffectType::Minimax)
        .expect("the minimax effect should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Minimax.property_path("operation"),
            value: PropertyValue::Enum("not_an_operation".to_owned()),
        })
        .expect_err("an undeclared menu option must be rejected");
    let rendered = format!("{error:?}");
    assert!(
        rendered.contains("not_an_operation") || rendered.contains("option"),
        "{rendered}"
    );

    let mut effect = instantiate_effect_node(EffectType::Minimax)
        .expect("the minimax effect should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Minimax.property_path("radius"),
            value: PropertyValue::Float(crate::MINIMAX_MAX_RADIUS as f32 + 1.0),
        })
        .expect_err("a radius past the authored range must be rejected");
    let rendered = format!("{error:?}");
    assert!(rendered.contains("outside [0, 32000]"), "{rendered}");
}

#[test]
fn minimax_authored_state_survives_project_serialization_round_trip() {
    let effect = author_minimax(3.0, "maximum_then_minimum", "color", "vertical", 0.0);
    let wire = serde_json::to_string(&effect).expect("serialize the minimax node");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restore the minimax node");
    assert_eq!(restored.effect_type, EffectType::Minimax);
    assert_eq!(restored, effect);

    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate the restored minimax node");
    let grade = minimax_op(&graph).expect("restored state reaches the op");
    assert_eq!(grade.radius(), 3);
    assert_eq!(
        grade.operation(),
        crate::MinimaxOperation::MaximumThenMinimum
    );
    assert_eq!(grade.channel(), crate::MinimaxChannel::Color);
    assert_eq!(grade.direction(), crate::MinimaxDirection::Vertical);
    assert!(!grade.dont_shrink_edges());
    assert_eq!(grade.gpu_controls(), ([3.0, 1.0, 1.0, 7.0], [0.0; 4]));
}

fn channel_blur_op(graph: &EffectRenderGraph) -> Option<crate::ChannelBlurGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::ChannelBlur { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::ChannelBlur { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_channel_blur(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::ChannelBlur)
        .expect("the channel blur effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::ChannelBlur.property_path(parameter),
                value: value.clone(),
            })
            .expect("the channel blur parameter should be assignable");
    }
    effect
}

#[test]
fn channel_blur_defaults_compile_to_identity() {
    // Every radius defaults to zero, so the builder elides the node.
    let effect = instantiate_effect_node(EffectType::ChannelBlur)
        .expect("the channel blur effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the identity channel blur should compile");
    assert_eq!(channel_blur_op(&graph), None);
}

#[test]
fn channel_blur_authored_configuration_reaches_the_operation() {
    let effect = author_channel_blur(&[
        ("red_blur", PropertyValue::Float(4.4)),
        ("green_blur", PropertyValue::Float(0.0)),
        ("blue_blur", PropertyValue::Float(2.0)),
        ("alpha_blur", PropertyValue::Float(0.0)),
        ("edge_behavior", PropertyValue::Float(0.0)),
        ("direction", PropertyValue::Enum("vertical".to_owned())),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored channel blur should build");
    let grade = channel_blur_op(&graph).expect("the authored graph emits a node");
    assert_eq!(grade.amounts(), [4.4, 0.0, 2.0, 0.0]);
    assert!(!grade.is_identity());
    assert!(!grade.repeat_edge_pixels());
    assert_eq!(grade.direction(), crate::ChannelBlurDirection::Vertical);
    // The horizontal axis rides as 0 and the vertical axis as 1; a
    // two-axis blur records the horizontal pass first.
    assert_eq!(
        grade.gpu_controls(),
        ([4.4, 0.0, 2.0, 0.0], [0.0, 1.0, 0.0, 0.0])
    );
    // Radii round to whole pixels and clamp to the frame extent.
    assert_eq!(grade.radii(64, 32), [4, 0, 2, 0]);
    // The clamp is `max(width, height)`, the largest window a frame holds.
    assert_eq!(grade.radii(2, 2), [2, 0, 2, 0]);
}

#[test]
fn channel_blur_axes_reach_the_operation() {
    for (key, horizontal, vertical) in [
        ("horizontal", true, false),
        ("vertical", false, true),
        ("both", true, true),
    ] {
        let effect = author_channel_blur(&[
            ("red_blur", PropertyValue::Float(1.0)),
            ("direction", PropertyValue::Enum(key.to_owned())),
        ]);
        let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect("the authored channel blur should build");
        let grade = channel_blur_op(&graph).expect("the authored graph emits a node");
        let direction = grade.direction();
        assert_eq!(direction.blurs_horizontal(), horizontal, "{key}");
        assert_eq!(direction.blurs_vertical(), vertical, "{key}");
    }
}

#[test]
fn channel_blur_menu_out_of_range_is_rejected_at_authoring() {
    let mut effect = instantiate_effect_node(EffectType::ChannelBlur)
        .expect("the channel blur effect should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::ChannelBlur.property_path("direction"),
            value: PropertyValue::Enum("diagonal".to_owned()),
        })
        .expect_err("an undeclared menu option must be rejected");
    let rendered = format!("{error:?}");
    assert!(
        rendered.contains("diagonal") || rendered.contains("option"),
        "{rendered}"
    );

    let mut effect = instantiate_effect_node(EffectType::ChannelBlur)
        .expect("the channel blur effect should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::ChannelBlur.property_path("red_blur"),
            value: PropertyValue::Float(crate::CHANNEL_BLUR_MAX_RADIUS as f32 + 1.0),
        })
        .expect_err("a radius past the authored range must be rejected");
    let rendered = format!("{error:?}");
    assert!(rendered.contains("outside"), "{rendered}");
}

#[test]
fn channel_blur_authored_state_survives_project_serialization_round_trip() {
    let effect = author_channel_blur(&[
        ("red_blur", PropertyValue::Float(6.0)),
        ("blue_blur", PropertyValue::Float(0.5)),
        ("edge_behavior", PropertyValue::Float(1.0)),
        ("direction", PropertyValue::Enum("horizontal".to_owned())),
    ]);
    let wire = serde_json::to_string(&effect).expect("serialize the channel blur node");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restore the channel blur node");
    assert_eq!(restored.effect_type, EffectType::ChannelBlur);
    assert_eq!(restored, effect);

    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate the restored channel blur node");
    let grade = channel_blur_op(&graph).expect("restored state reaches the op");
    assert_eq!(grade.amounts(), [6.0, 0.0, 0.5, 0.0]);
    assert!(grade.repeat_edge_pixels());
    assert_eq!(grade.direction(), crate::ChannelBlurDirection::Horizontal);
    assert_eq!(
        grade.gpu_controls(),
        ([6.0, 0.0, 0.5, 0.0], [1.0, 0.0, 0.0, 0.0])
    );
}

fn median_op(graph: &EffectRenderGraph) -> Option<crate::MedianGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Median { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Median { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_median(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Median).expect("the median effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Median.property_path(parameter),
                value: value.clone(),
            })
            .expect("the median parameter should be assignable");
    }
    effect
}

#[test]
fn median_defaults_compile_to_identity() {
    // A radius of zero is the identity, so the builder elides the node.
    let effect =
        instantiate_effect_node(EffectType::Median).expect("the median effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the identity median should compile");
    assert_eq!(median_op(&graph), None);
}

#[test]
fn median_authored_configuration_reaches_the_operation() {
    let effect = author_median(&[
        ("radius", PropertyValue::Float(2.0)),
        ("operate_on_alpha", PropertyValue::Float(1.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored median should build");
    let grade = median_op(&graph).expect("the authored graph emits a node");
    assert_eq!(grade.radius(), 2.0);
    assert!(grade.operates_on_alpha());
    assert!(!grade.is_identity());
    assert!(grade.gpu_supported());
    assert_eq!(grade.radius_pixels(64, 32), 2);
    assert_eq!(grade.gpu_controls(), ([2.0, 1.0, 0.0, 0.0], [0.0; 4]));
}

#[test]
fn median_out_of_range_parameters_are_rejected_at_authoring() {
    let mut effect =
        instantiate_effect_node(EffectType::Median).expect("the median effect should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Median.property_path("radius"),
            value: PropertyValue::Float(crate::MEDIAN_MAX_RADIUS as f32 + 1.0),
        })
        .expect_err("a radius past the authored range must be rejected");
    let rendered = format!("{error:?}");
    assert!(rendered.contains("outside"), "{rendered}");

    let mut effect =
        instantiate_effect_node(EffectType::Median).expect("the median effect should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Median.property_path("operate_on_alpha"),
            value: PropertyValue::Float(1.5),
        })
        .expect_err("an alpha toggle past the authored range must be rejected");
    let rendered = format!("{error:?}");
    assert!(rendered.contains("outside"), "{rendered}");
}

#[test]
fn median_authored_state_survives_project_serialization_round_trip() {
    let effect = author_median(&[
        ("radius", PropertyValue::Float(5.0)),
        ("operate_on_alpha", PropertyValue::Float(0.0)),
    ]);
    let wire = serde_json::to_string(&effect).expect("serialize the median node");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restore the median node");
    assert_eq!(restored.effect_type, EffectType::Median);
    assert_eq!(restored, effect);

    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate the restored median node");
    let grade = median_op(&graph).expect("restored state reaches the op");
    assert_eq!(grade.radius(), 5.0);
    assert!(!grade.operates_on_alpha());
    // Past the GPU admission gate, so the layer would fall back to the CPU.
    assert!(!grade.gpu_supported());
}

#[test]
fn median_instantiated_node_round_trips_through_the_graph() {
    let effect =
        instantiate_effect_node(EffectType::Median).expect("the median effect should instantiate");
    let wire = serde_json::to_string(&effect).expect("serialize the default median node");
    let restored: EffectNode =
        serde_json::from_str(&wire).expect("restore the default median node");
    assert_eq!(restored, effect);
    assert_eq!(restored.effect_type, EffectType::Median);
    for parameter in ["radius", "operate_on_alpha"] {
        let property = restored
            .properties
            .property(&EffectType::Median.property_path(parameter))
            .expect("the instantiated node declares the parameter");
        assert_eq!(property.evaluate(tt(0)), PropertyValue::Float(0.0));
    }
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("the default median should compile");
    assert_eq!(median_op(&graph), None);
}

fn dust_scratches_op(graph: &EffectRenderGraph) -> Option<crate::DustScratchesGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::DustScratches { grade }, ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::DustScratches { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_dust_scratches(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::DustScratches)
        .expect("the dust & scratches effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::DustScratches.property_path(parameter),
                value: value.clone(),
            })
            .expect("the dust & scratches parameter should be assignable");
    }
    effect
}

#[test]
fn dust_scratches_defaults_match_the_dump() {
    let effect_type = EffectType::DustScratches;
    let properties = default_properties_for(effect_type.clone());
    let expected = [
        ("radius", "半径", ParameterUnit::Pixels),
        ("threshold", "阈值", ParameterUnit::Normalized),
        (
            "operate_on_alpha",
            "在 Alpha 通道上运算",
            ParameterUnit::Unitless,
        ),
    ];
    assert_eq!(properties.iter().count(), expected.len());
    for (order, (parameter, name, unit)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(property.descriptor.schema.unit, *unit);
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("蒙尘与划痕")
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }
    assert_eq!(
        effect_type.property_namespace(),
        "dust_scratches",
        "the namespace is the FTL key stem"
    );
    // The dump declares a hard range for every parameter, and the authored
    // default has to sit on the same 8-bit grid the kernel quantises to.
    let defaults = [
        (crate::DUST_SCRATCHES_DEFAULT_RADIUS, 0.0, 255.0),
        (crate::DUST_SCRATCHES_DEFAULT_THRESHOLD, 0.0, 1.0),
        (crate::DUST_SCRATCHES_DEFAULT_OPERATE_ON_ALPHA, 0.0, 1.0),
    ];
    for (parameter, (default, min, max)) in
        ["radius", "threshold", "operate_on_alpha"].into_iter().zip(defaults)
    {
        let path = effect_type.property_path(parameter);
        let property = properties.property(&path).expect("the parameter is defined");
        assert_eq!(
            property.evaluate(tt(0)),
            PropertyValue::Float(default),
            "{parameter} default"
        );
        let numeric = property
            .descriptor
            .schema
            .numeric
            .as_ref()
            .unwrap_or_else(|| panic!("{parameter} should declare a numeric contract"));
        let contract = numeric.first().expect("one numeric contract per parameter");
        assert_eq!(contract.hard_range.min, min, "{parameter} minimum");
        assert_eq!(contract.hard_range.max, max, "{parameter} maximum");
    }

    // A default radius of one pixel is already a repair window, so the
    // grade is not the identity and the GPU can take it.
    let grade = crate::DustScratchesGrade::documented_defaults();
    assert_eq!(grade.radius(), crate::DUST_SCRATCHES_DEFAULT_RADIUS);
    assert_eq!(grade.threshold(), crate::DUST_SCRATCHES_DEFAULT_THRESHOLD);
    assert!(!grade.is_identity());
    assert!(grade.gpu_supported());
    assert_eq!(grade.radius_pixels(1920, 1080), 1);
    assert_eq!(grade.gpu_controls(), ([1.0, 0.0, 0.0, 0.0], [0.0; 4]));
}

#[test]
fn dust_scratches_defaults_build_one_op_with_scratch() {
    let effect = instantiate_effect_node(EffectType::DustScratches)
        .expect("the dust & scratches effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default dust & scratches should compile");
    let grade = dust_scratches_op(&graph).expect("the default parameters emit the repair");
    assert_eq!(grade, crate::DustScratchesGrade::documented_defaults());
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&EffectRenderOp::DustScratches { grade }),
        1,
        "the sliding histogram reads a staged source frame"
    );
}

#[test]
fn dust_scratches_threshold_one_appends_nothing() {
    let effect = author_dust_scratches(&[("threshold", PropertyValue::Float(1.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the identity dust & scratches should compile");
    assert_eq!(
        dust_scratches_op(&graph),
        None,
        "a threshold of one repairs nothing, so no node is appended"
    );
}

#[test]
fn dust_scratches_invalid_radius_is_an_author_error() {
    // The authoring boundary rejects anything outside the dump's range, but
    // a persisted document can still carry a stale value, so the builder
    // has its own defensive arm. Reopening a tampered node exercises it.
    let effect = instantiate_effect_node(EffectType::DustScratches)
        .expect("the dust & scratches effect should instantiate");
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(
        &mut document,
        "dust_scratches.radius",
        serde_json::json!({"Float": 300.0}),
    );
    let tampered: EffectNode = serde_json::from_value(document).expect("reopen the tampered node");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("a radius past the authored range must not reach a graph");
    assert!(matches!(
        error,
        EffectGraphBuildError::InvalidAuthorState {
            effect_id: reported,
            ..
        } if reported == effect_id
    ));
    let reason = format!("{error:?}");
    assert!(
        reason.contains("outside [0, 255]"),
        "the rejection must name the radius range: {reason}"
    );
}

fn key_cleaner_op(graph: &EffectRenderGraph) -> Option<crate::KeyCleanerGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::KeyCleaner { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::KeyCleaner { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_key_cleaner(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::KeyCleaner)
        .expect("the key cleaner effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::KeyCleaner.property_path(parameter),
                value: value.clone(),
            })
            .expect("the key cleaner parameter should be assignable");
    }
    effect
}

#[test]
fn key_cleaner_defaults_match_the_dump() {
    let effect_type = EffectType::KeyCleaner;
    let properties = default_properties_for(effect_type.clone());
    let expected = [
        ("other_edge_radius", "其他边缘半径", ParameterUnit::Pixels),
        ("reduce_chatter", "减少震颤", ParameterUnit::Normalized),
        ("alpha_contrast", "Alpha 对比度", ParameterUnit::Percent),
        ("strength", "强度", ParameterUnit::Percent),
    ];
    assert_eq!(properties.iter().count(), expected.len());
    for (order, (parameter, name, unit)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(property.descriptor.schema.unit, *unit);
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("键控清理")
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }
    assert_eq!(
        effect_type.property_namespace(),
        "key_cleaner",
        "the namespace is the FTL key stem"
    );
    assert_eq!(
        effect_type.category_path(),
        vec!["边缘修补"],
        "the effect lives in its own category"
    );

    let defaults = [
        (crate::KEY_CLEANER_DEFAULT_EDGE_RADIUS_PIXELS, 0.0, 250.0),
        (crate::KEY_CLEANER_DEFAULT_REDUCE_CHATTER, 0.0, 1.0),
        (crate::KEY_CLEANER_DEFAULT_ALPHA_CONTRAST, 0.0, 100.0),
        (crate::KEY_CLEANER_DEFAULT_STRENGTH, 0.0, 100.0),
    ];
    for (parameter, (default, min, max)) in [
        "other_edge_radius",
        "reduce_chatter",
        "alpha_contrast",
        "strength",
    ]
    .into_iter()
    .zip(defaults)
    {
        let path = effect_type.property_path(parameter);
        let property = properties.property(&path).expect("the parameter is defined");
        assert_eq!(
            property.evaluate(tt(0)),
            PropertyValue::Float(default),
            "{parameter} default"
        );
        let numeric = property
            .descriptor
            .schema
            .numeric
            .as_ref()
            .unwrap_or_else(|| panic!("{parameter} should declare a numeric contract"));
        let contract = numeric.first().expect("one numeric contract per parameter");
        assert_eq!(contract.hard_range.min, min, "{parameter} minimum");
        assert_eq!(contract.hard_range.max, max, "{parameter} maximum");
    }

    // Ten pixels of erosion at the default strength is a real cleanup, so the
    // documented defaults are not the identity.
    let grade = crate::KeyCleanerGrade::documented_defaults();
    assert_eq!(grade.radius_pixels(), 10);
    assert_eq!(grade.chatter_pixels(), 0);
    assert!(!grade.is_identity());
}

#[test]
fn key_cleaner_defaults_build_one_op_with_scratch() {
    let effect = instantiate_effect_node(EffectType::KeyCleaner)
        .expect("the key cleaner effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default key cleaner should compile");
    let grade = key_cleaner_op(&graph).expect("the default parameters emit the cleanup");
    assert_eq!(grade, crate::KeyCleanerGrade::documented_defaults());
    assert_eq!(
        graph.nodes.len(),
        2,
        "the source plus exactly one key cleaner node"
    );
    let cleaner_nodes = graph
        .nodes
        .iter()
        .filter(|node| {
            matches!(
                &node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::KeyCleaner { .. }, .. }
                    | EffectGraphNodeKind::DomainEffect {
                        op: EffectRenderOp::KeyCleaner { .. },
                        ..
                    }
            )
        })
        .count();
    assert_eq!(
        cleaner_nodes, 1,
        "the default effect appends exactly one node"
    );
    let op = EffectRenderOp::KeyCleaner { grade };
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        2,
        "the erosion and the softening each need a matte plane"
    );
    assert_eq!(
        op.estimated_cost(),
        3,
        "three passes without the softening box"
    );
}

#[test]
fn key_cleaner_chatter_costs_one_more_pass() {
    let effect = author_key_cleaner(&[
        ("other_edge_radius", PropertyValue::Float(10.0)),
        ("reduce_chatter", PropertyValue::Float(0.5)),
        ("strength", PropertyValue::Float(100.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the softened key cleaner should compile");
    let grade = key_cleaner_op(&graph).expect("a chatter fraction emits the cleanup");
    assert_eq!(grade.chatter_pixels(), 5);
    assert_eq!(EffectRenderOp::KeyCleaner { grade }.estimated_cost(), 4);
}

#[test]
fn key_cleaner_identity_appends_nothing() {
    // Zero strength blends the processed matte back out, so the kernel is the
    // identity and no node is appended.
    let effect = author_key_cleaner(&[
        ("other_edge_radius", PropertyValue::Float(10.0)),
        ("alpha_contrast", PropertyValue::Float(80.0)),
        ("strength", PropertyValue::Float(0.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the identity key cleaner should compile");
    assert_eq!(key_cleaner_op(&graph), None);
}

#[test]
fn key_cleaner_zero_radius_keeps_the_contrast_curve() {
    // A zero radius is only the identity when the contrast is neutral too:
    // the S-curve still reshapes the alpha without any erosion.
    let effect = author_key_cleaner(&[
        ("other_edge_radius", PropertyValue::Float(0.0)),
        ("alpha_contrast", PropertyValue::Float(40.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the contrast-only key cleaner should compile");
    let grade = key_cleaner_op(&graph).expect("a non-neutral contrast emits the cleanup");
    assert_eq!(grade.radius_pixels(), 0);
    assert!(!grade.is_identity());
}

#[test]
fn key_cleaner_parameters_round_trip() {
    let effect = author_key_cleaner(&[
        ("other_edge_radius", PropertyValue::Float(12.0)),
        ("reduce_chatter", PropertyValue::Float(0.5)),
        ("alpha_contrast", PropertyValue::Float(40.0)),
        ("strength", PropertyValue::Float(75.0)),
    ]);
    let document = serde_json::to_value(&effect).expect("serialize the node");
    let restored: EffectNode = serde_json::from_value(document).expect("reopen the authored node");
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("the reopened key cleaner should compile");
    assert_eq!(
        key_cleaner_op(&graph),
        Some(
            crate::KeyCleanerGrade::new(12.0, 0.5, 40.0, 75.0)
                .expect("the authored values are in range")
        )
    );
}

#[test]
fn key_cleaner_invalid_edge_radius_is_an_author_error() {
    // The authoring boundary rejects anything outside the dump's range, but a
    // persisted document can still carry a stale value, so the builder has
    // its own defensive arm. Reopening a tampered node exercises it.
    let effect = instantiate_effect_node(EffectType::KeyCleaner)
        .expect("the key cleaner effect should instantiate");
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(
        &mut document,
        "key_cleaner.other_edge_radius",
        serde_json::json!({"Float": 300.0}),
    );
    let tampered: EffectNode = serde_json::from_value(document).expect("reopen the tampered node");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("a radius past the authored range must not reach a graph");
    assert!(matches!(
        error,
        EffectGraphBuildError::InvalidAuthorState {
            effect_id: reported,
            ..
        } if reported == effect_id
    ));
    let reason = format!("{error:?}");
    // The persisted-value contract fires before the builder's own grade
    // validation, so this is the message the author actually sees. It names
    // the parameter and the same [0, 250] range the kernel enforces.
    assert!(
        reason.contains("key_cleaner.other_edge_radius") && reason.contains("outside [0, 250]"),
        "the rejection must name the radius range: {reason}"
    );
}

fn spill_suppressor_op(graph: &EffectRenderGraph) -> Option<crate::SpillSuppressorGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::SpillSuppressor { grade }, ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::SpillSuppressor { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_spill_suppressor(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::SpillSuppressor)
        .expect("the spill suppressor effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::SpillSuppressor.property_path(parameter),
                value: value.clone(),
            })
            .expect("the spill suppressor parameter should be assignable");
    }
    effect
}

#[test]
fn spill_suppressor_defaults_reach_the_operation() {
    // Full suppression against a green key is the documented default, so the
    // default effect is not an identity and must emit a node.
    let effect = instantiate_effect_node(EffectType::SpillSuppressor)
        .expect("the spill suppressor effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default spill suppressor should compile");
    let grade = spill_suppressor_op(&graph).expect("the default grade emits a node");
    assert_eq!(grade.method(), crate::SpillSuppressorMethod::FinalResult);
    assert_eq!(grade.suppression(), crate::SPILL_SUPPRESSOR_DEFAULT);
    assert_eq!(grade.key(), [0.0, 1.0, 0.0]);
    assert_eq!(grade.tolerance(), crate::SPILL_SUPPRESSOR_DEFAULT_TOLERANCE);
    assert_eq!(
        grade.desaturation(),
        crate::SPILL_SUPPRESSOR_DEFAULT_DESATURATION
    );
    assert_eq!(grade.range(), crate::SPILL_SUPPRESSOR_DEFAULT_RANGE);
    assert_eq!(
        grade.colour_correction(),
        crate::SPILL_SUPPRESSOR_DEFAULT_COLOUR_CORRECTION
    );
    assert_eq!(
        grade.luminance_correction(),
        crate::SPILL_SUPPRESSOR_DEFAULT_LUMINANCE_CORRECTION
    );
    assert!(!grade.is_identity());
    // The green key leaves green dominant, so the host pins channel 1.
    assert_eq!(
        grade.gpu_controls(),
        (
            [1.0, 0.5, 0.5, 0.5],
            [0.0, 1.0, 0.0, 0.5],
            [0.0, 0.0, 1.0, 0.0]
        )
    );
}

#[test]
fn spill_suppressor_zero_suppression_is_elided_from_the_graph() {
    // Zero suppression is the documented identity: no node is appended.
    let effect = author_spill_suppressor(&[("suppression", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the identity spill suppressor should compile");
    assert_eq!(spill_suppressor_op(&graph), None);
}

#[test]
fn spill_suppressor_authored_configuration_reaches_the_operation() {
    let effect = author_spill_suppressor(&[
        ("method", PropertyValue::Enum("color_only".to_owned())),
        ("suppression", PropertyValue::Float(60.0)),
        (
            "key_colour",
            PropertyValue::Color(Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 }),
        ),
        ("tolerance", PropertyValue::Float(0.0)),
        ("desaturation", PropertyValue::Float(40.0)),
        ("spill_range", PropertyValue::Float(75.0)),
        ("colour_correction", PropertyValue::Float(25.0)),
        ("luminance_correction", PropertyValue::Float(100.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored spill suppressor should build");
    let grade = spill_suppressor_op(&graph).expect("the authored graph emits a node");
    assert_eq!(grade.method(), crate::SpillSuppressorMethod::ColorOnly);
    assert_eq!(grade.suppression(), 60.0);
    assert_eq!(grade.key(), [0.0, 0.0, 1.0]);
    assert_eq!(grade.tolerance(), 0.0);
    assert_eq!(grade.desaturation(), 40.0);
    assert_eq!(grade.range(), 75.0);
    assert_eq!(grade.colour_correction(), 25.0);
    assert_eq!(grade.luminance_correction(), 100.0);
    // The blue key pins channel 2 and the menu rides as 0-based 1.
    assert_eq!(
        grade.gpu_controls(),
        (
            [0.6, 0.0, 0.4, 0.75],
            [0.0, 0.0, 1.0, 0.25],
            [1.0, 1.0, 2.0, 0.0]
        )
    );
}

#[test]
fn spill_suppressor_menu_out_of_range_is_rejected_at_authoring() {
    let mut effect = instantiate_effect_node(EffectType::SpillSuppressor)
        .expect("the spill suppressor effect should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::SpillSuppressor.property_path("method"),
            value: PropertyValue::Enum("not_a_method".to_owned()),
        })
        .expect_err("an undeclared menu option must be rejected");
    let rendered = format!("{error:?}");
    assert!(
        rendered.contains("not_a_method") || rendered.contains("option"),
        "{rendered}"
    );

    let mut effect = instantiate_effect_node(EffectType::SpillSuppressor)
        .expect("the spill suppressor effect should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::SpillSuppressor.property_path("suppression"),
            value: PropertyValue::Float(crate::SPILL_SUPPRESSOR_MAX_AMOUNT + 1.0),
        })
        .expect_err("suppression past the authored range must be rejected");
    let rendered = format!("{error:?}");
    assert!(rendered.contains("outside [0, 100]"), "{rendered}");
}

#[test]
fn spill_suppressor_authored_state_survives_project_serialization_round_trip() {
    let effect = author_spill_suppressor(&[
        ("method", PropertyValue::Enum("color_only".to_owned())),
        ("suppression", PropertyValue::Float(60.0)),
        (
            "key_colour",
            PropertyValue::Color(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 }),
        ),
        ("tolerance", PropertyValue::Float(0.0)),
        ("luminance_correction", PropertyValue::Float(100.0)),
    ]);
    let wire = serde_json::to_string(&effect).expect("serialize the spill suppressor node");
    let restored: EffectNode =
        serde_json::from_str(&wire).expect("restore the spill suppressor node");
    assert_eq!(restored.effect_type, EffectType::SpillSuppressor);
    assert_eq!(restored, effect);

    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate the restored spill suppressor node");
    let grade = spill_suppressor_op(&graph).expect("restored state reaches the op");
    assert_eq!(grade.method(), crate::SpillSuppressorMethod::ColorOnly);
    assert_eq!(grade.key(), [1.0, 0.0, 0.0]);
    assert_eq!(grade.luminance_correction(), 100.0);
    // The red key pins channel 0.
    assert_eq!(
        grade.gpu_controls(),
        (
            [0.6, 0.0, 0.5, 0.5],
            [1.0, 0.0, 0.0, 0.5],
            [1.0, 1.0, 0.0, 0.0]
        )
    );
}

fn lens_distortion_op(graph: &EffectRenderGraph) -> Option<crate::LensDistortionGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::LensDistortion { grade }, ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::LensDistortion { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_lens_distortion(parameter: &str, value: PropertyValue) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::LensDistortion)
        .expect("lens distortion node should be instantiable");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::LensDistortion.property_path(parameter),
            value,
        })
        .expect("authored value should be accepted");
    effect
}

#[test]
fn lens_distortion_project_centres_survive_serialization_and_lower_on_the_actual_grid() {
    let geometry = EffectProjectGeometry::new(1920, 1080, SampleAspectRatio::SQUARE).unwrap();
    let mut node =
        instantiate_effect_node_with_project_geometry(EffectType::LensDistortion, geometry)
            .unwrap();
    let set = |node: &mut EffectNode, key: &str, value| {
        node.apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::LensDistortion.property_path(key),
            value,
        })
        .unwrap();
    };
    set(&mut node, "fov", PropertyValue::Float(100.));
    let saved: EffectNode = serde_json::from_str(&serde_json::to_string(&node).unwrap()).unwrap();
    let compile =
        |node| compile_clip_effect_graph(&[node], &[], tt(0), TEST_WORKING_SPACE).unwrap();
    let compiled = compile(saved);
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&compiled).unwrap();
    let [crate::EffectGpuStage::Spatial {
        pass: crate::EffectGpuSpatialPass::LensDistortion { grade },
        node_id,
    }] = pipeline.stages()
    else {
        panic!("expected one lens pass");
    };
    assert_eq!(
        compiled.node_execution_modes(*node_id),
        Some(crate::EffectExecutionModes::CPU_F32.union(crate::EffectExecutionModes::GPU_F32))
    );
    assert_eq!(
        compiled.execution_envelope().aggregate().roi_propagation,
        crate::EffectRoiPropagation::FullFrame
    );
    assert_eq!(grade.centre(), [959.5, 539.5]);
    assert_eq!(grade.sample_position(4., 2., 9, 5), [4., 2.]);
    let op = EffectRenderOp::LensDistortion { grade: *grade };
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 1);
    assert_eq!(
        crate::adjustment::render_op_tile_scratch_bytes(&op, 4096, 2160),
        grade.projection_bytes(4096, 2160)
    );
    let mut legacy = node.clone();
    legacy.params = serde_json::json!({});
    let old = compile(legacy);
    assert_ne!(old.semantic_fingerprint(), compiled.semantic_fingerprint());
    assert_ne!(
        lens_distortion_op(old.graph()).unwrap().sample_position(4., 2., 9, 5),
        [4., 2.]
    );
    set(&mut node, "invert", PropertyValue::Enum("on".into()));
    let inverse = compile(node.clone());
    set(&mut node, "best_pixels", PropertyValue::Enum("on".into()));
    let restored = compile(node.clone());
    assert_eq!(
        inverse.semantic_fingerprint(),
        restored.semantic_fingerprint()
    );
    assert!(lens_distortion_op(restored.graph()).unwrap().uses_best_pixels());
    node.params["lens_reference_grid_v1"] = serde_json::json!([0, 1]);
    assert!(matches!(
        build_effect_render_graph(&[node], tt(0), TEST_WORKING_SPACE),
        Err(EffectGraphBuildError::InvalidAuthorState { .. })
    ));
}

#[test]
fn lens_distortion_defaults_compile_to_identity() {
    let effect = instantiate_effect_node(EffectType::LensDistortion)
        .expect("lens distortion node should be instantiable");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("default graph should build");
    assert!(
        lens_distortion_op(&graph).is_none(),
        "a zero field of view adds no node"
    );
}

#[test]
fn lens_distortion_authored_state_reaches_the_operation() {
    let mut effect = author_lens_distortion("fov", PropertyValue::Float(82.5));
    for (parameter, value) in [
        ("centre_x", PropertyValue::Float(10.0)),
        ("centre_y", PropertyValue::Float(20.0)),
        ("invert", PropertyValue::Enum("on".to_string())),
        ("fov_direction", PropertyValue::Enum("vertical".to_string())),
        ("best_pixels", PropertyValue::Enum("on".to_string())),
        ("resize", PropertyValue::Enum("expand".to_string())),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::LensDistortion.property_path(parameter),
                value,
            })
            .expect("authored value should be accepted");
    }
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("authored graph should build");
    let grade = lens_distortion_op(&graph).expect("lens distortion op should be present");
    assert!((grade.field_of_view() - 82.5).abs() <= 1.0e-6);
    assert_eq!(grade.centre(), [10.0, 20.0]);
    assert!(grade.inverts());
    assert_eq!(grade.direction(), crate::LensDistortionDirection::Vertical);
    assert!(grade.uses_best_pixels());
    assert_eq!(grade.resize(), crate::LensDistortionResize::Expand);
}

#[test]
fn lens_distortion_zero_field_of_view_compiles_to_identity() {
    let effect = author_lens_distortion("fov", PropertyValue::Float(0.0));
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("zero field of view graph should build");
    assert!(
        lens_distortion_op(&graph).is_none(),
        "a zero field of view adds no node"
    );
}

#[test]
fn lens_distortion_rejects_author_values_outside_the_declared_ranges() {
    let mut effect = instantiate_effect_node(EffectType::LensDistortion)
        .expect("lens distortion node should be instantiable");
    let _error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::LensDistortion.property_path("fov"),
            value: PropertyValue::Float(181.0),
        })
        .expect_err("a field of view past the declared window must be refused");
    let mut effect = instantiate_effect_node(EffectType::LensDistortion)
        .expect("lens distortion node should be instantiable");
    let _error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::LensDistortion.property_path("centre_x"),
            value: PropertyValue::Float(f32::NAN),
        })
        .expect_err("a non-finite centre must be refused by the value contract");
}

#[test]
fn lens_distortion_authored_state_survives_project_serialization_round_trip() {
    let mut effect = author_lens_distortion("fov", PropertyValue::Float(64.0));
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::LensDistortion.property_path("resize"),
            value: PropertyValue::Enum("contract".to_string()),
        })
        .expect("resize mode should be accepted");
    let encoded = serde_json::to_string(&effect).expect("effect should serialize");
    let decoded: EffectNode = serde_json::from_str(&encoded).expect("effect should deserialize");
    let graph = build_effect_render_graph(&[decoded], tt(0), TEST_WORKING_SPACE)
        .expect("restored lens distortion should compile");
    let grade = lens_distortion_op(&graph).expect("lens distortion node should exist");
    assert!((grade.field_of_view() - 64.0).abs() <= 1.0e-6);
    assert_eq!(grade.resize(), crate::LensDistortionResize::Contract);
}
fn lens_flare_op(graph: &EffectRenderGraph) -> Option<crate::LensFlareGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::LensFlare { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::LensFlare { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_lens_flare(parameter: &str, value: PropertyValue) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::LensFlare)
        .expect("lens flare effect should instantiate");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::LensFlare.property_path(parameter),
            value,
        })
        .expect("lens flare parameter should be assignable");
    effect
}

#[test]
fn lens_flare_defaults_reach_the_operation() {
    let effect = instantiate_effect_node(EffectType::LensFlare)
        .expect("lens flare effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("default lens flare should compile");
    let grade = lens_flare_op(&graph).expect("lens flare node should exist");
    assert_eq!(grade.brightness(), 1.0);
    assert_eq!(grade.blend_with_original(), 0.0);
    assert_eq!(grade.centre(), [102.4, 102.4]);
    assert_eq!(grade.lens(), crate::LensFlareType::Zoom50To300);
}

#[test]
fn lens_flare_authored_state_reaches_the_operation() {
    let mut effect = author_lens_flare("brightness", PropertyValue::Float(250.0));
    effect = {
        let mutation = PropertyMutation::SetStaticValue {
            path: EffectType::LensFlare.property_path("blend_with_original"),
            value: PropertyValue::Float(25.0),
        };
        let mut node = effect;
        node.apply_property_mutation(mutation).expect("blend assignable");
        node
    };
    for (parameter, value) in [
        ("centre_x", PropertyValue::Float(10.0)),
        ("centre_y", PropertyValue::Float(20.0)),
        ("lens_type", PropertyValue::Enum("prime_105".to_string())),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::LensFlare.property_path(parameter),
                value,
            })
            .expect("parameter assignable");
    }
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("authored lens flare should compile");
    let grade = lens_flare_op(&graph).expect("lens flare node should exist");
    assert!((grade.brightness() - 2.5).abs() <= 1.0e-6);
    assert!((grade.blend_with_original() - 0.25).abs() <= 1.0e-6);
    assert_eq!(grade.centre(), [10.0, 20.0]);
    assert_eq!(grade.lens(), crate::LensFlareType::Prime105);
}

#[test]
fn lens_flare_zero_brightness_compiles_to_identity() {
    let effect = author_lens_flare("brightness", PropertyValue::Float(0.0));
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("dark flare should compile");
    assert!(lens_flare_op(&graph).is_none(), "a dark flare adds no node");
    assert_eq!(graph.nodes.len(), 1, "only the source node remains");
}

#[test]
fn lens_flare_rejects_author_values_outside_the_declared_ranges() {
    let mut effect = instantiate_effect_node(EffectType::LensFlare)
        .expect("lens flare effect should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::LensFlare.property_path("brightness"),
            value: PropertyValue::Float(301.0),
        })
        .expect_err("brightness above 300 percent must be rejected");
    let _ = error;

    let mut blending = instantiate_effect_node(EffectType::LensFlare)
        .expect("lens flare effect should instantiate");
    let error = blending
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::LensFlare.property_path("blend_with_original"),
            value: PropertyValue::Float(101.0),
        })
        .expect_err("blend above 100 percent must be rejected");
    let _ = error;
}

#[test]
fn lens_flare_authored_state_survives_project_serialization_round_trip() {
    let mut effect = author_lens_flare("brightness", PropertyValue::Float(175.0));
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::LensFlare.property_path("lens_type"),
            value: PropertyValue::Enum("prime_35".to_string()),
        })
        .expect("lens type assignable");
    let encoded = serde_json::to_string(&effect).expect("effect should serialize");
    let decoded: EffectNode = serde_json::from_str(&encoded).expect("effect should deserialize");
    let graph = build_effect_render_graph(&[decoded], tt(0), TEST_WORKING_SPACE)
        .expect("restored lens flare should compile");
    let grade = lens_flare_op(&graph).expect("lens flare node should exist");
    assert!((grade.brightness() - 1.75).abs() <= 1.0e-6);
    assert_eq!(grade.lens(), crate::LensFlareType::Prime35);
}

fn polar_coordinates_op(graph: &EffectRenderGraph) -> Option<crate::PolarCoordinatesGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::PolarCoordinates { grade }, ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::PolarCoordinates { grade },
            ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_polar_coordinates(parameter: &str, value: PropertyValue) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::PolarCoordinates)
        .expect("registered polar coordinates definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::PolarCoordinates.property_path(parameter),
            value,
        })
        .expect("authors polar coordinates parameter");
    effect
}

#[test]
fn polar_coordinates_defaults_reach_the_operation() {
    let effect = instantiate_effect_node(EffectType::PolarCoordinates)
        .expect("registered polar coordinates definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds polar coordinates graph");
    let grade = polar_coordinates_op(&graph).expect("polar coordinates op");
    assert_eq!(grade.conversion(), crate::PolarConversion::RectToPolar);
    assert_eq!(grade.interpolation(), crate::PolarInterpolation::Bilinear);
}

#[test]
fn polar_coordinates_always_emits_a_node() {
    // Both directions reinterpret every pixel, so even the default state has
    // to reach the execution path instead of being dropped as an identity.
    let effect = instantiate_effect_node(EffectType::PolarCoordinates)
        .expect("registered polar coordinates definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds polar coordinates graph");
    assert!(polar_coordinates_op(&graph).is_some());
}

#[test]
fn polar_coordinates_authored_state_reaches_the_operation() {
    let mut effect = author_polar_coordinates(
        "conversion",
        PropertyValue::Enum("polar_to_rect".to_owned()),
    );
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::PolarCoordinates.property_path("interpolation"),
            value: PropertyValue::Enum("nearest".to_owned()),
        })
        .expect("authors polar coordinates parameter");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds polar coordinates graph");
    let grade = polar_coordinates_op(&graph).expect("polar coordinates op");
    assert_eq!(grade.conversion(), crate::PolarConversion::PolarToRect);
    assert_eq!(grade.interpolation(), crate::PolarInterpolation::Nearest);
}

#[test]
fn polar_coordinates_rejects_options_that_are_not_declared() {
    // The schema owns the declared option keys, so an undeclared one is
    // rejected when it is authored instead of reaching the graph builder.
    let mut effect = instantiate_effect_node(EffectType::PolarCoordinates)
        .expect("registered polar coordinates definition");
    let _error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::PolarCoordinates.property_path("interpolation"),
            value: PropertyValue::Enum("cubic".to_owned()),
        })
        .expect_err("rejects an interpolation the schema does not declare");
}

#[test]
fn polar_coordinates_authored_state_survives_project_serialization_round_trip() {
    let effect = author_polar_coordinates(
        "conversion",
        PropertyValue::Enum("polar_to_rect".to_owned()),
    );
    let wire = serde_json::to_string(&effect).expect("serializes polar coordinates effect");
    let restored: EffectNode =
        serde_json::from_str(&wire).expect("restores polar coordinates effect");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("builds restored polar coordinates graph");
    let grade = polar_coordinates_op(&graph).expect("polar coordinates op");
    assert_eq!(grade.conversion(), crate::PolarConversion::PolarToRect);
}

fn radial_blur_op(graph: &EffectRenderGraph) -> Option<crate::RadialBlurGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::RadialBlur { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::RadialBlur { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_radial_blur(parameter: &str, value: PropertyValue) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::RadialBlur).expect("registered radial blur definition");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::RadialBlur.property_path(parameter),
            value,
        })
        .expect("authors radial blur parameter");
    effect
}

#[test]
fn radial_blur_project_centres_survive_serialization_and_lower_on_the_actual_grid() {
    let geometry = EffectProjectGeometry::new(1920, 1080, SampleAspectRatio::SQUARE).unwrap();
    let mut node =
        instantiate_effect_node_with_project_geometry(EffectType::RadialBlur, geometry).unwrap();
    let saved: EffectNode = serde_json::from_str(&serde_json::to_string(&node).unwrap()).unwrap();
    let compile =
        |node| compile_clip_effect_graph(&[node], &[], tt(0), TEST_WORKING_SPACE).unwrap();
    let compiled = compile(saved);
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&compiled).unwrap();
    let [crate::EffectGpuStage::Spatial {
        pass: crate::EffectGpuSpatialPass::RadialBlur { grade },
        node_id,
    }] = pipeline.stages()
    else {
        panic!("expected one radial pass");
    };
    assert_eq!(
        compiled.node_execution_modes(*node_id),
        Some(crate::EffectExecutionModes::CPU_F32.union(crate::EffectExecutionModes::GPU_F32))
    );
    assert_eq!(
        compiled.execution_envelope().aggregate().roi_propagation,
        crate::EffectRoiPropagation::FullFrame
    );
    assert_eq!(grade.centre(), [959.5, 539.5]);
    assert_eq!(grade.projected_centre(9, 5), [4., 2.]);
    let op = EffectRenderOp::RadialBlur { grade: *grade };
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 1);
    assert_eq!(
        crate::adjustment::render_op_tile_scratch_bytes(&op, 4096, 2160),
        48 * (1 + 5 * 64)
    );
    let mut legacy = node.clone();
    legacy.params = serde_json::json!({});
    let old = compile(legacy);
    assert_ne!(old.semantic_fingerprint(), compiled.semantic_fingerprint());
    assert_ne!(
        radial_blur_op(old.graph()).unwrap().projected_centre(9, 5),
        [4., 2.]
    );
    assert!(node
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::RadialBlur.property_path("seed"),
            value: PropertyValue::Int(10001)
        })
        .is_err());
    node.params["radial_reference_grid_v1"] = serde_json::json!([0, 1]);
    assert!(matches!(
        build_effect_render_graph(&[node], tt(0), TEST_WORKING_SPACE),
        Err(EffectGraphBuildError::InvalidAuthorState { .. })
    ));
}

#[test]
fn radial_blur_defaults_reach_the_operation() {
    // The declared defaults author the catalogue's spin preset: amount ten,
    // the frame centre, cheapest sampling and no jitter seed.
    let effect =
        instantiate_effect_node(EffectType::RadialBlur).expect("registered radial blur definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds radial blur graph");
    let grade = radial_blur_op(&graph).expect("radial blur op");
    assert_eq!(grade.amount(), 10.0);
    assert_eq!(grade.centre(), [128.0, 128.0]);
    assert_eq!(grade.mode(), crate::RadialBlurMode::Spin);
    assert!(!grade.antialiasing());
    assert_eq!(grade.seed(), 0);
}

#[test]
fn radial_blur_authored_state_reaches_the_operation() {
    let mut effect = author_radial_blur("amount", PropertyValue::Float(250.0));
    for (parameter, value) in [
        ("centre_x", PropertyValue::Float(40.0)),
        ("centre_y", PropertyValue::Float(90.0)),
        ("mode", PropertyValue::Enum("zoom".to_owned())),
        ("antialiasing", PropertyValue::Enum("best".to_owned())),
        ("seed", PropertyValue::Int(7)),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::RadialBlur.property_path(parameter),
                value,
            })
            .expect("authors radial blur parameter");
    }
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds radial blur graph");
    let grade = radial_blur_op(&graph).expect("radial blur op");
    assert_eq!(grade.amount(), 250.0);
    assert_eq!(grade.centre(), [40.0, 90.0]);
    assert_eq!(grade.mode(), crate::RadialBlurMode::Zoom);
    assert!(grade.antialiasing());
    assert_eq!(grade.seed(), 7);
}

#[test]
fn radial_blur_zero_amount_compiles_to_identity() {
    let effect = author_radial_blur("amount", PropertyValue::Float(0.0));
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds radial blur graph");
    assert!(radial_blur_op(&graph).is_none());
}

#[test]
fn radial_blur_rejects_author_values_outside_the_declared_ranges() {
    let mut effect =
        instantiate_effect_node(EffectType::RadialBlur).expect("registered radial blur definition");
    let _error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::RadialBlur.property_path("amount"),
            value: PropertyValue::Float(1001.0),
        })
        .expect_err("rejects out of range radial blur amount");
}

#[test]
fn radial_blur_authored_state_survives_project_serialization_round_trip() {
    let effect = author_radial_blur("mode", PropertyValue::Enum("zoom".to_owned()));
    let wire = serde_json::to_string(&effect).expect("serializes radial blur effect");
    let restored: EffectNode = serde_json::from_str(&wire).expect("restores radial blur effect");
    assert_eq!(restored, effect);
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("builds restored radial blur graph");
    let grade = radial_blur_op(&graph).expect("radial blur op");
    assert_eq!(grade.mode(), crate::RadialBlurMode::Zoom);
}
fn magnify_op(graph: &EffectRenderGraph) -> Option<crate::MagnifyGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Magnify { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_magnify(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Magnify).expect("registered magnify definition");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Magnify.property_path(parameter),
                value: value.clone(),
            })
            .expect("authors magnify parameter");
    }
    effect
}

fn magnify_source_frame(width: u32, height: u32) -> Vec<[f32; 4]> {
    let mut pixels = Vec::with_capacity((width * height) as usize);
    for y in 0..height {
        for x in 0..width {
            let u = x as f32 / width as f32;
            let v = y as f32 / height as f32;
            pixels.push([0.1 + 0.8 * u, 0.2 + 0.6 * v, 0.3 + 0.5 * u * v, 1.0]);
        }
    }
    pixels
}

fn render_magnify_op(op: &EffectRenderOp, width: u32, height: u32, pixels: &mut Vec<[f32; 4]>) {
    let supported = crate::adjustment::apply_render_op_f32_region_controlled(
        pixels,
        crate::adjustment::EffectRasterRegion::full_frame(width, height),
        mondrian_core::ImageSampling::UNIT_SQUARE,
        op,
        0,
        &mut || Ok::<(), std::convert::Infallible>(()),
    )
    .expect("executes the magnify op");
    assert!(supported, "the magnify op must be supported on Float32");
}

#[test]
fn magnify_at_one_hundred_percent_compiles_to_identity() {
    let effect = author_magnify(&[("magnification", PropertyValue::Float(100.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds the identity magnify graph");
    assert!(
        magnify_op(&graph).is_none(),
        "one hundred percent with a normal blend is the identity"
    );
}

#[test]
fn magnify_with_multiply_survives_at_one_hundred_percent() {
    let effect = author_magnify(&[
        ("magnification", PropertyValue::Float(100.0)),
        ("blend_mode", PropertyValue::Enum("multiply".to_owned())),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds the multiply magnify graph");
    let grade = magnify_op(&graph).expect("a multiply lens is never the identity");
    assert_eq!(grade.magnification(), 1.0);
    assert_eq!(grade.blend_mode(), mondrian_core::BlendMode::Multiply);
}

#[test]
fn magnify_rejects_an_undeclared_shape_option() {
    let effect = author_magnify(&[("magnification", PropertyValue::Float(200.0))]);
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the magnify node");
    overwrite_static_value(
        &mut document,
        "magnify.shape",
        serde_json::json!({"Enum": "hexagon"}),
    );
    let tampered: EffectNode = serde_json::from_value(document).expect("reopen the magnify node");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("hexagon is not a declared lens shape");
    assert!(matches!(
        error,
        EffectGraphBuildError::InvalidAuthorState {
            effect_id: reported,
            ..
        } if reported == effect_id
    ));
    assert!(format!("{error:?}").contains("hexagon"));

    // The same guard rejects authored scalars outside their declared ranges:
    // the grade only ever sees the diameter resolved through the link mode, so
    // the authored `1..=4000` size bound can only be proven here.
    for (parameter, value) in [
        ("magnify.size", serde_json::json!({"Float": 4_001.0})),
        (
            "magnify.magnification",
            serde_json::json!({"Float": 20_001.0}),
        ),
        ("magnify.feather", serde_json::json!({"Float": -0.1})),
        ("magnify.opacity", serde_json::json!({"Float": 100.1})),
    ] {
        let mut document = serde_json::to_value(&effect).expect("serialize the magnify node");
        overwrite_static_value(&mut document, parameter, value);
        let tampered: EffectNode =
            serde_json::from_value(document).expect("reopen the magnify node");
        let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
            .expect_err("an out-of-range scalar must not compile");
        assert!(matches!(
            error,
            EffectGraphBuildError::InvalidAuthorState {
                effect_id: reported,
                ..
            } if reported == effect_id
        ));
    }
}

#[test]
fn magnify_region_offsets_match_a_whole_frame_render() {
    let effect = author_magnify(&[
        ("magnification", PropertyValue::Float(250.0)),
        ("size", PropertyValue::Float(60.0)),
        ("centre_x", PropertyValue::Float(11.0)),
        ("centre_y", PropertyValue::Float(9.0)),
        ("feather", PropertyValue::Float(6.0)),
        ("blend_mode", PropertyValue::Enum("screen".to_owned())),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("builds the magnify graph");
    let grade = magnify_op(&graph).expect("authored magnify op");
    let op = EffectRenderOp::Magnify { grade };
    let (width, height) = (24_u32, 18_u32);
    let source = magnify_source_frame(width, height);

    let mut through_region = source.clone();
    render_magnify_op(&op, width, height, &mut through_region);
    let mut through_kernel = source.clone();
    let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
    assert!(crate::magnify::apply_magnify_f32_controlled(
        &mut through_kernel,
        width as usize,
        height as usize,
        grade,
        &mut checkpoint,
    )
    .expect("runs the magnify kernel"));
    assert_eq!(
        through_region, through_kernel,
        "the region entry point must reproduce the kernel bit for bit"
    );
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 1);

    // The effect is declared FullFrame, so a pixel crop never reaches the
    // kernel: an incomplete region is reported unsupported instead of being
    // rendered at a stale offset.
    let mut cropped = source.clone();
    let supported = crate::adjustment::apply_render_op_f32_region_controlled(
        &mut cropped,
        crate::adjustment::EffectRasterRegion::new(width, height, 0, 6, width, 6),
        mondrian_core::ImageSampling::UNIT_SQUARE,
        &op,
        0,
        &mut || Ok::<(), std::convert::Infallible>(()),
    )
    .expect("the cropped region is rejected without running the kernel");
    assert!(!supported);
    assert_eq!(
        cropped, source,
        "an unsupported region must leave the frame untouched"
    );
}

#[test]
fn resize_layer_does_not_change_a_single_bit() {
    let (width, height) = (21_u32, 17_u32);
    let mut frames = Vec::new();
    for resize_layer in [0.0_f32, 1.0] {
        let effect = author_magnify(&[
            ("magnification", PropertyValue::Float(400.0)),
            ("size", PropertyValue::Float(80.0)),
            ("feather", PropertyValue::Float(10.0)),
            ("resize_layer", PropertyValue::Float(resize_layer)),
        ]);
        let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect("builds the magnify graph");
        let grade = magnify_op(&graph).expect("authored magnify op");
        let mut pixels = magnify_source_frame(width, height);
        render_magnify_op(
            &EffectRenderOp::Magnify { grade },
            width,
            height,
            &mut pixels,
        );
        frames.push(pixels);
    }
    assert_eq!(
        frames[0], frames[1],
        "resize_layer is lazy and must not touch the rendered frame"
    );
}
fn remove_color_matting_op(graph: &EffectRenderGraph) -> Option<crate::RemoveColorMattingGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::RemoveColorMatting { grade },
            ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::RemoveColorMatting { grade },
            ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_remove_color_matting(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::RemoveColorMatting)
        .expect("the remove color matting effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::RemoveColorMatting.property_path(parameter),
                value: value.clone(),
            })
            .expect("the remove color matting parameter should be assignable");
    }
    effect
}

fn remove_color_matting_effect_nodes(graph: &EffectRenderGraph) -> usize {
    graph
        .nodes
        .iter()
        .filter(|node| {
            matches!(
                node.kind,
                EffectGraphNodeKind::UnaryEffect { .. } | EffectGraphNodeKind::DomainEffect { .. }
            )
        })
        .count()
}

#[test]
fn remove_color_matting_g1_defaults_are_the_elided_identity() {
    let effect = author_remove_color_matting(&[]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default matte removal should compile");
    assert!(remove_color_matting_op(&graph).is_none());
    assert_eq!(
        remove_color_matting_effect_nodes(&graph),
        0,
        "the default black matte with clipping is the identity"
    );

    // Measured against the tree at HEAD c4d26520: the hash tags stopped at
    // 105, the shape tags at 106 and the library held 105 entries, so the
    // matte removal takes hash 106, shape 107 and the 106th slot. The photo
    // filter that landed later took 107/108 and the JPEG damage 108/109,
    // bringing the library to 108.
    assert!(EffectType::BUILTINS.contains(&EffectType::RemoveColorMatting));
    let default = crate::RemoveColorMattingGrade::new([0.0, 0.0, 0.0, 1.0], true)
        .expect("the documented default validates");
    assert!(default.is_identity());
    assert_eq!(
        default.gpu_controls(),
        ([43.0, 1.0, 0.0, 0.0], [0.0, 0.0, 0.0, 0.0])
    );
}

#[test]
fn remove_color_matting_g2_authored_state_reaches_the_operation() {
    let effect_type = EffectType::RemoveColorMatting;
    let properties = default_properties_for(effect_type.clone());
    let expected = [("background_color", "背景颜色"), ("clip", "剪切")];
    assert_eq!(properties.iter().count(), expected.len());
    for (order, (parameter, name)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(property.descriptor.schema.unit, ParameterUnit::Unitless);
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("移除颜色遮罩")
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }

    let effect = author_remove_color_matting(&[(
        "background_color",
        PropertyValue::Color(mondrian_core::Color { r: 0.25, g: 0.5, b: 0.75, a: 1.0 }),
    )]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("an authored background should compile");
    assert_eq!(remove_color_matting_effect_nodes(&graph), 1);
    let grade = remove_color_matting_op(&graph).expect("the authored grade reaches the graph");
    assert_eq!(grade.background_color(), [0.25, 0.5, 0.75, 1.0]);
    assert!(grade.clip());
    assert_eq!(
        grade.gpu_controls(),
        ([43.0, 1.0, 0.0, 0.0], [0.25, 0.5, 0.75, 0.0])
    );
    // One fused point op, no scratch frame and no spatial kernel.
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&EffectRenderOp::RemoveColorMatting {
            grade
        }),
        0
    );
    assert!(crate::spatial_pass_for(&EffectRenderOp::RemoveColorMatting { grade }).is_none());

    // A float standing in for the colour never reaches the builder through
    // the authoring API: the property schema rejects it first.
    let mut effect = instantiate_effect_node(EffectType::RemoveColorMatting)
        .expect("the remove color matting effect should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::RemoveColorMatting.property_path("background_color"),
            value: PropertyValue::Float(0.5),
        })
        .expect_err("a float background is not a legal author state");
    assert!(
        format!("{error:?}").contains("effect.remove_color_matting.background_color"),
        "the rejection names the colour property: {error:?}"
    );

    // A persisted type mismatch is rejected by the schema type check, which
    // runs before the graph builder. The builder keeps its own defensive
    // arms for the same reason the other point effects do, but the guard
    // that actually fires is the property type check, so that is what this
    // test pins.
    for parameter in ["background_color", "clip"] {
        let effect = instantiate_effect_node(EffectType::RemoveColorMatting)
            .expect("the remove color matting effect should instantiate");
        let mut document = serde_json::to_value(&effect).expect("serialize the effect");
        overwrite_static_value(
            &mut document,
            &format!("remove_color_matting.{parameter}"),
            serde_json::json!({"Float": 1.0}),
        );
        let tampered: EffectNode = serde_json::from_value(document).expect("reopen the node");
        let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
            .expect_err("a mistyped parameter cannot be authored");
        let reason = format!("{error:?}");
        assert!(
            matches!(error, EffectGraphBuildError::InvalidAuthorState { .. }),
            "a mistyped parameter is an author error: {reason}"
        );
        assert!(
            reason.contains(&format!("effect.remove_color_matting.{parameter}")),
            "the rejection names the property: {reason}"
        );
        assert!(
            reason.contains("property_type_check"),
            "the schema type check fires before the builder: {reason}"
        );
    }
}

#[test]
fn remove_color_matting_g3_clip_off_changes_the_graph_shape_and_the_hash() {
    let elided = build_effect_render_graph(
        &[author_remove_color_matting(&[])],
        tt(0),
        TEST_WORKING_SPACE,
    )
    .expect("the default compiles");
    assert_eq!(remove_color_matting_effect_nodes(&elided), 0);

    // Turning the clip off makes the grade non-identity even with a black
    // matte (a tiny alpha can still push a channel below zero), so the
    // builder must stop eliding it.
    let authored = build_effect_render_graph(
        &[author_remove_color_matting(&[(
            "clip",
            PropertyValue::Bool(false),
        )])],
        tt(0),
        TEST_WORKING_SPACE,
    )
    .expect("an unclipped grade compiles");
    assert_eq!(remove_color_matting_effect_nodes(&authored), 1);
    let grade = remove_color_matting_op(&authored).expect("clip off must not be elided");
    assert!(!grade.clip());
    assert_eq!(
        grade.gpu_controls(),
        ([43.0, 0.0, 0.0, 0.0], [0.0, 0.0, 0.0, 0.0])
    );
    assert_eq!(
        grade.apply_pixel([1.5, -0.5, 0.5, 0.5]),
        [1.5, -0.5, 0.5, 0.5],
        "the unclipped grade leaves out-of-range channels alone"
    );
    let clipped_grade = crate::RemoveColorMattingGrade::new([0.0, 0.0, 0.0, 1.0], true)
        .expect("the default validates");
    assert_eq!(
        clipped_grade.apply_pixel([1.5, -0.5, 0.5, 0.5]),
        [1.0, 0.0, 0.5, 0.5]
    );

    let unclipped = EffectRenderOp::RemoveColorMatting { grade };
    let clipped = EffectRenderOp::RemoveColorMatting { grade: clipped_grade };
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&unclipped),
        107
    );
    let mut actual = std::collections::hash_map::DefaultHasher::new();
    unclipped.hash_signature(&mut actual);
    let mut expected = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(&106u8, &mut expected);
    std::hash::Hash::hash(&grade.background_color().map(f32::to_bits), &mut expected);
    std::hash::Hash::hash(&grade.clip(), &mut expected);
    assert_eq!(
        std::hash::Hasher::finish(&actual),
        std::hash::Hasher::finish(&expected)
    );
    let mut other = std::collections::hash_map::DefaultHasher::new();
    clipped.hash_signature(&mut other);
    assert_ne!(
        std::hash::Hasher::finish(&actual),
        std::hash::Hasher::finish(&other),
        "the clip switch is part of the persisted signature"
    );
}

#[test]
fn remove_color_matting_g4_key_lookup_and_metadata() {
    assert_eq!(
        EffectType::RemoveColorMatting.key(),
        "builtin.remove_color_matting"
    );
    assert_eq!(
        EffectType::from_key("builtin.remove_color_matting"),
        EffectType::RemoveColorMatting
    );
    // An unknown key is not silently folded onto the builtin: it becomes an
    // external plugin effect that the authoring layer cannot instantiate.
    assert_eq!(
        EffectType::from_key("builtin.remove_color_matting_"),
        EffectType::External("builtin.remove_color_matting_".to_owned())
    );
    assert!(
        instantiate_effect_node(EffectType::External(
            "builtin.remove_color_matting_".to_owned()
        ))
        .is_err(),
        "an unknown key must not author"
    );
    assert_eq!(
        EffectType::RemoveColorMatting.display_name(),
        "移除颜色遮罩"
    );
    assert_eq!(EffectType::RemoveColorMatting.category_path(), vec!["通道"]);
    assert_eq!(
        EffectType::RemoveColorMatting.property_namespace(),
        "remove_color_matting"
    );
    assert_eq!(
        EffectType::RemoveColorMatting.property_path("clip"),
        "effect.remove_color_matting.clip"
    );
    assert_eq!(
        builtin_display_name(&EffectType::RemoveColorMatting),
        "移除颜色遮罩"
    );
    assert!(effect_definition(&EffectType::RemoveColorMatting).is_some());
}

fn photo_filter_op(graph: &EffectRenderGraph) -> Option<crate::PhotoFilterGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::PhotoFilter { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::PhotoFilter { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_photo_filter(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::PhotoFilter)
        .expect("the photo filter effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::PhotoFilter.property_path(parameter),
                value: value.clone(),
            })
            .expect("the photo filter parameter should be assignable");
    }
    effect
}

fn photo_filter_effect_nodes(graph: &EffectRenderGraph) -> usize {
    graph
        .nodes
        .iter()
        .filter(|node| {
            matches!(
                node.kind,
                EffectGraphNodeKind::UnaryEffect { .. } | EffectGraphNodeKind::DomainEffect { .. }
            )
        })
        .count()
}

#[test]
fn photo_filter_g1_defaults_are_not_elided_but_zero_density_is() {
    let effect = author_photo_filter(&[]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default photo filter should compile");
    assert_eq!(
        photo_filter_effect_nodes(&graph),
        1,
        "the default 25% warming gel is not the identity"
    );
    let grade = photo_filter_op(&graph).expect("the default grade reaches the graph");
    assert_eq!(grade.colour(), crate::PHOTO_FILTER_DEFAULT_COLOR);
    assert_eq!(grade.density(), crate::PHOTO_FILTER_DEFAULT_DENSITY);
    assert!(!grade.preserve_luminosity());
    assert!(!grade.is_identity());

    // Zero density is the exact identity, so the builder must not leave a
    // node behind: pulling the slider back to zero returns the project to
    // the unfiltered graph bit for bit.
    let zero = author_photo_filter(&[("density", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[zero], tt(0), TEST_WORKING_SPACE)
        .expect("zero density compiles");
    assert!(photo_filter_op(&graph).is_none());
    assert_eq!(photo_filter_effect_nodes(&graph), 0);
}

#[test]
fn photo_filter_g2_authored_state_and_tags_reach_the_operation() {
    let effect_type = EffectType::PhotoFilter;
    let properties = default_properties_for(effect_type.clone());
    let expected = [
        ("filter", "滤镜", ParameterUnit::Unitless),
        ("color", "颜色", ParameterUnit::Unitless),
        ("density", "密度", ParameterUnit::Percent),
        ("preserve_luminosity", "保持发光度", ParameterUnit::Unitless),
    ];
    assert_eq!(properties.iter().count(), expected.len());
    for (order, (parameter, name, unit)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(property.descriptor.schema.unit, *unit);
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("照片滤镜")
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }
    let filter = properties
        .property(&effect_type.property_path("filter"))
        .expect("the filter preset is defined");
    assert_eq!(filter.descriptor.schema.enum_options.len(), 21);
    assert_eq!(filter.descriptor.schema.enum_options[0].key, "warming_85");
    assert_eq!(filter.descriptor.schema.enum_options[20].key, "custom");
    assert_eq!(
        filter.descriptor.schema.enum_options[0].message_id,
        "mondrian.effect.photo_filter.filter.warming_85"
    );

    let effect = author_photo_filter(&[
        ("filter", PropertyValue::Enum("custom".to_owned())),
        (
            "color",
            PropertyValue::Color(mondrian_core::Color { r: 0.2, g: 0.4, b: 0.6, a: 1.0 }),
        ),
        ("density", PropertyValue::Float(40.0)),
        ("preserve_luminosity", PropertyValue::Bool(true)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("an authored custom gel should compile");
    assert_eq!(photo_filter_effect_nodes(&graph), 1);
    let grade = photo_filter_op(&graph).expect("the authored grade reaches the graph");
    assert_eq!(grade.colour(), [0.2, 0.4, 0.6]);
    assert_eq!(grade.density(), 40.0);
    assert!(grade.preserve_luminosity());
    assert_eq!(grade.gpu_controls().0, [44, 1, 0, 0]);
    let (_, params, color) = grade.gpu_controls();
    for (channel, gel) in [0.2_f32, 0.4, 0.6].iter().enumerate() {
        assert_eq!(params[channel], 1.0 - 0.4 + 0.4 * gel);
    }
    assert_eq!(params[3], 0.4);
    assert_eq!(color, [0.2, 0.4, 0.6, 0.0]);
    // One fused point op, no scratch frame and no spatial kernel.
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&EffectRenderOp::PhotoFilter { grade }),
        0
    );
    assert!(crate::spatial_pass_for(&EffectRenderOp::PhotoFilter { grade }).is_none());

    // Measured against HEAD e6585a60: the hash tags stopped at 106 and the
    // shapes at 107, so the photo filter takes hash 107 and shape 108.
    let op = EffectRenderOp::PhotoFilter { grade };
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        108
    );
    let mut actual = std::collections::hash_map::DefaultHasher::new();
    op.hash_signature(&mut actual);
    let mut expected_hash = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(&107u8, &mut expected_hash);
    std::hash::Hash::hash(&grade.colour().map(f32::to_bits), &mut expected_hash);
    std::hash::Hash::hash(&grade.density().to_bits(), &mut expected_hash);
    std::hash::Hash::hash(&grade.preserve_luminosity(), &mut expected_hash);
    assert_eq!(
        std::hash::Hasher::finish(&actual),
        std::hash::Hasher::finish(&expected_hash)
    );
}

#[test]
fn photo_filter_g3_an_unknown_preset_fails_closed() {
    let effect = author_photo_filter(&[]);
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the photo filter node");
    overwrite_static_value(
        &mut document,
        "photo_filter.filter",
        serde_json::json!({"Enum": "sepia_"}),
    );
    let tampered: EffectNode =
        serde_json::from_value(document).expect("reopen the photo filter node");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("an undeclared preset cannot author");
    assert!(matches!(
        error,
        EffectGraphBuildError::InvalidAuthorState {
            effect_id: reported,
            ..
        } if reported == effect_id
    ));
    let reason = format!("{error:?}");
    assert!(
        reason.contains("sepia_"),
        "the rejection names the undeclared preset: {reason}"
    );

    // The density contract rejects an out-of-range value before the builder.
    let mut effect = instantiate_effect_node(EffectType::PhotoFilter)
        .expect("the photo filter effect should instantiate");
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::PhotoFilter.property_path("density"),
            value: PropertyValue::Float(101.0),
        })
        .expect_err("101 percent is outside the declared range");

    // A custom gel needs a colour; a non-colour value is an author error.
    let effect = author_photo_filter(&[("filter", PropertyValue::Enum("custom".to_owned()))]);
    let mut document = serde_json::to_value(&effect).expect("serialize the custom gel");
    overwrite_static_value(
        &mut document,
        "photo_filter.color",
        serde_json::json!({"Float": 0.5}),
    );
    let tampered: EffectNode = serde_json::from_value(document).expect("reopen the custom gel");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("a float colour cannot author a custom gel");
    assert!(matches!(
        error,
        EffectGraphBuildError::InvalidAuthorState { .. }
    ));
    assert!(
        format!("{error:?}").contains("photo_filter.color"),
        "the rejection names the colour property: {error:?}"
    );
}

#[test]
fn photo_filter_g4_authoring_round_trips_and_key_lookup() {
    assert_eq!(EffectType::PhotoFilter.key(), "builtin.photo_filter");
    assert_eq!(
        EffectType::from_key("builtin.photo_filter"),
        EffectType::PhotoFilter
    );
    assert_eq!(EffectType::PhotoFilter.display_name(), "照片滤镜");
    assert_eq!(EffectType::PhotoFilter.category_path(), vec!["颜色"]);
    assert_eq!(EffectType::PhotoFilter.property_namespace(), "photo_filter");
    assert_eq!(
        EffectType::PhotoFilter.property_path("density"),
        "effect.photo_filter.density"
    );
    assert_eq!(builtin_display_name(&EffectType::PhotoFilter), "照片滤镜");
    assert!(effect_definition(&EffectType::PhotoFilter).is_some());

    let effect = author_photo_filter(&[
        ("filter", PropertyValue::Enum("custom".to_owned())),
        (
            "color",
            PropertyValue::Color(mondrian_core::Color { r: 0.2, g: 0.4, b: 0.6, a: 1.0 }),
        ),
        ("density", PropertyValue::Float(40.0)),
        ("preserve_luminosity", PropertyValue::Bool(true)),
    ]);
    let document = serde_json::to_value(&effect).expect("serialize the photo filter node");
    let reopened: EffectNode =
        serde_json::from_value(document).expect("reopen the photo filter node");
    let authored = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored gel compiles");
    let restored = build_effect_render_graph(&[reopened], tt(0), TEST_WORKING_SPACE)
        .expect("the reopened gel compiles");
    assert_eq!(photo_filter_op(&authored), photo_filter_op(&restored));

    // Two presets with the same density produce different persisted hashes,
    // so a preset switch invalidates a cached render.
    let red = author_photo_filter(&[("filter", PropertyValue::Enum("red".to_owned()))]);
    let blue = author_photo_filter(&[("filter", PropertyValue::Enum("blue".to_owned()))]);
    let red_graph =
        build_effect_render_graph(&[red], tt(0), TEST_WORKING_SPACE).expect("the red gel compiles");
    let blue_graph = build_effect_render_graph(&[blue], tt(0), TEST_WORKING_SPACE)
        .expect("the blue gel compiles");
    let mut red_hash = std::collections::hash_map::DefaultHasher::new();
    EffectRenderOp::PhotoFilter {
        grade: photo_filter_op(&red_graph).expect("red reaches the graph"),
    }
    .hash_signature(&mut red_hash);
    let mut blue_hash = std::collections::hash_map::DefaultHasher::new();
    EffectRenderOp::PhotoFilter {
        grade: photo_filter_op(&blue_graph).expect("blue reaches the graph"),
    }
    .hash_signature(&mut blue_hash);
    assert_ne!(
        std::hash::Hasher::finish(&red_hash),
        std::hash::Hasher::finish(&blue_hash),
        "the preset gel is part of the persisted signature"
    );
}

fn author_jpeg_damage(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::JpegDamage)
        .expect("the JPEG damage effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::JpegDamage.property_path(parameter),
                value: value.clone(),
            })
            .expect("the JPEG damage parameter should be assignable");
    }
    effect
}

fn jpeg_damage_op(graph: &EffectRenderGraph) -> Option<crate::JpegDamageGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::JpegDamage { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::JpegDamage { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

#[test]
fn jpeg_damage_g1_identity_grade_elides_the_node() {
    let effect = author_jpeg_damage(&[
        ("quality", PropertyValue::Float(100.0)),
        ("resolution", PropertyValue::Float(1.0)),
        ("macroblock_aspect", PropertyValue::Float(1.0)),
        ("frequency_scale", PropertyValue::Float(1.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the identity JPEG damage should compile");
    assert!(
        jpeg_damage_op(&graph).is_none(),
        "an exact identity must not leave a node behind"
    );
    assert_eq!(
        graph
            .nodes
            .iter()
            .filter(|node| matches!(
                node.kind,
                EffectGraphNodeKind::UnaryEffect { .. } | EffectGraphNodeKind::DomainEffect { .. }
            ))
            .count(),
        0
    );
}

#[test]
fn jpeg_damage_g2_default_parameters_append_one_jpeg_damage_node() {
    let effect_type = EffectType::JpegDamage;
    let properties = default_properties_for(effect_type.clone());
    let expected = [
        ("quality", "质量", ParameterUnit::Unitless),
        ("resolution", "分辨率", ParameterUnit::Unitless),
        ("macroblock_aspect", "宏块宽高比", ParameterUnit::Unitless),
        ("frequency_scale", "频率缩放", ParameterUnit::Unitless),
        ("scaling_component", "缩放组件", ParameterUnit::Unitless),
    ];
    assert_eq!(properties.iter().count(), expected.len());
    for (order, (parameter, name, unit)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(property.descriptor.schema.unit, *unit);
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("JPEG 损坏")
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }
    let component = properties
        .property(&effect_type.property_path("scaling_component"))
        .expect("the scaling component is defined");
    let keys: Vec<&str> = component
        .descriptor
        .schema
        .enum_options
        .iter()
        .map(|option| option.key.as_str())
        .collect();
    assert_eq!(keys, ["luma", "chroma", "both"]);
    assert_eq!(
        component.descriptor.schema.enum_options[1].message_id,
        "mondrian.effect.jpeg_damage.scaling_component.chroma"
    );

    let effect = author_jpeg_damage(&[]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default JPEG damage should compile");
    assert_eq!(
        graph
            .nodes
            .iter()
            .filter(|node| matches!(
                node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::JpegDamage { .. }, .. }
            ))
            .count(),
        1,
        "the default is not the identity and must reach the graph once"
    );
    let grade = jpeg_damage_op(&graph).expect("the default grade reaches the graph");
    assert_eq!(grade.quality(), crate::JPEG_DAMAGE_DEFAULT_QUALITY);
    assert_eq!(grade.resolution(), crate::JPEG_DAMAGE_DEFAULT_RESOLUTION);
    assert_eq!(
        grade.macroblock_aspect(),
        crate::JPEG_DAMAGE_DEFAULT_MACROBLOCK_ASPECT
    );
    assert_eq!(
        grade.frequency_scale(),
        crate::JPEG_DAMAGE_DEFAULT_FREQUENCY_SCALE
    );
    assert_eq!(
        grade.scaling_component(),
        crate::JPEG_DAMAGE_DEFAULT_COMPONENT
    );
    assert!(!grade.is_identity());
    // One fused point op, no scratch frame and no spatial kernel.
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&EffectRenderOp::JpegDamage { grade }),
        0
    );
    assert!(crate::spatial_pass_for(&EffectRenderOp::JpegDamage { grade }).is_none());
}

#[test]
fn jpeg_damage_g3_builder_coerces_enum_and_rejects_unknown_keys() {
    let effect = author_jpeg_damage(&[]);
    let graph = jpeg_damage_graph_with_component(&effect, serde_json::json!({"Enum": "both"}));
    assert_eq!(
        jpeg_damage_op(&graph)
            .expect("the coerced component reaches the graph")
            .scaling_component(),
        crate::JpegDamageScalingComponent::Both
    );

    for key in ["chroma ", "BOTH", ""] {
        let effect = author_jpeg_damage(&[]);
        let effect_id = effect.id;
        let mut document = serde_json::to_value(&effect).expect("serialize the node");
        overwrite_static_value(
            &mut document,
            "jpeg_damage.scaling_component",
            serde_json::json!({"Enum": key}),
        );
        let tampered: EffectNode = serde_json::from_value(document).expect("reopen the node");
        let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
            .expect_err("an undeclared component cannot author");
        assert!(matches!(
            error,
            EffectGraphBuildError::InvalidAuthorState {
                effect_id: reported,
                ..
            } if reported == effect_id
        ));
        assert!(
            format!("{error:?}").contains(key),
            "the rejection names the undeclared key: {error:?}"
        );
    }

    let effect = author_jpeg_damage(&[]);
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(
        &mut document,
        "jpeg_damage.scaling_component",
        serde_json::json!({"Bool": true}),
    );
    let tampered: EffectNode = serde_json::from_value(document).expect("reopen the node");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("a boolean component cannot author");
    assert!(matches!(
        error,
        EffectGraphBuildError::InvalidAuthorState { .. }
    ));
    // The schema's type gate rejects the boolean before the builder reads
    // it, so the reason names the property rather than the expected type.
    assert!(
        format!("{error:?}").contains("scaling_component"),
        "the rejection names the component property: {error:?}"
    );
}

fn jpeg_damage_graph_with_component(
    effect: &EffectNode,
    value: serde_json::Value,
) -> EffectRenderGraph {
    let mut document = serde_json::to_value(effect).expect("serialize the node");
    overwrite_static_value(&mut document, "jpeg_damage.scaling_component", value);
    let tampered: EffectNode = serde_json::from_value(document).expect("reopen the node");
    build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect("the coerced component compiles")
}

#[test]
fn jpeg_damage_g4_effect_type_round_trips_and_hash_separates_grades() {
    assert_eq!(EffectType::JpegDamage.key(), "builtin.jpeg_damage");
    assert_eq!(
        EffectType::from_key("builtin.jpeg_damage"),
        EffectType::JpegDamage
    );
    assert_eq!(EffectType::JpegDamage.display_name(), "JPEG 损坏");
    assert_eq!(EffectType::JpegDamage.category_path(), vec!["胶片质感"]);
    assert_eq!(EffectType::JpegDamage.property_namespace(), "jpeg_damage");
    assert_eq!(
        EffectType::JpegDamage.property_path("quality"),
        "effect.jpeg_damage.quality"
    );
    assert_eq!(builtin_display_name(&EffectType::JpegDamage), "JPEG 损坏");
    assert!(effect_definition(&EffectType::JpegDamage).is_some());

    let default_grade = crate::JpegDamageGrade::default();
    let other_grade = crate::JpegDamageGrade::new(
        50.0,
        2.0,
        0.5,
        0.25,
        crate::JpegDamageScalingComponent::Luma,
    )
    .expect("the grade is valid");
    let mut default_hash = std::collections::hash_map::DefaultHasher::new();
    EffectRenderOp::JpegDamage { grade: default_grade }.hash_signature(&mut default_hash);
    let mut other_hash = std::collections::hash_map::DefaultHasher::new();
    EffectRenderOp::JpegDamage { grade: other_grade }.hash_signature(&mut other_hash);
    assert_ne!(
        std::hash::Hasher::finish(&default_hash),
        std::hash::Hasher::finish(&other_hash),
        "the grade is part of the persisted signature"
    );
    let mut repeat_hash = std::collections::hash_map::DefaultHasher::new();
    EffectRenderOp::JpegDamage { grade: default_grade }.hash_signature(&mut repeat_hash);
    assert_eq!(
        std::hash::Hasher::finish(&default_hash),
        std::hash::Hasher::finish(&repeat_hash),
        "an equal grade hashes equally"
    );
}
fn author_colorama(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::Colorama)
        .expect("the colour map effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Colorama.property_path(parameter),
                value: value.clone(),
            })
            .expect("the colour map parameter should be assignable");
    }
    effect
}

fn colorama_op(graph: &EffectRenderGraph) -> Option<crate::ColoramaGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Colorama { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Colorama { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn colorama_effect_nodes(graph: &EffectRenderGraph) -> usize {
    graph
        .nodes
        .iter()
        .filter(|node| {
            matches!(
                node.kind,
                EffectGraphNodeKind::UnaryEffect { .. } | EffectGraphNodeKind::DomainEffect { .. }
            )
        })
        .count()
}

#[test]
fn colorama_g1_identity_configurations_elide_the_node() {
    for (parameter, value) in [
        ("blend_with_original", PropertyValue::Float(100.0)),
        ("cycle_repetitions", PropertyValue::Float(0.0)),
    ] {
        let effect = author_colorama(&[(parameter, value)]);
        let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect("the identity colour map should compile");
        assert!(
            colorama_op(&graph).is_none(),
            "{parameter} must not leave a node behind"
        );
        assert_eq!(colorama_effect_nodes(&graph), 0);
    }
}

#[test]
fn colorama_g2_default_properties_and_grade_match_the_design() {
    let effect_type = EffectType::Colorama;
    let properties = default_properties_for(effect_type.clone());
    let expected = [
        (
            "get_phase_from",
            "来源",
            ParameterUnit::Unitless,
            "输入相位",
        ),
        ("add_phase", "添加相位", ParameterUnit::Unitless, "输入相位"),
        (
            "add_phase_from",
            "添加来源",
            ParameterUnit::Unitless,
            "输入相位",
        ),
        ("add_mode", "添加模式", ParameterUnit::Unitless, "输入相位"),
        (
            "phase_shift",
            "相位偏移",
            ParameterUnit::Degrees,
            "输入相位",
        ),
        (
            "preset_palette",
            "预设调色板",
            ParameterUnit::Unitless,
            "输出循环",
        ),
        (
            "cycle_repetitions",
            "循环次数",
            ParameterUnit::Unitless,
            "输出循环",
        ),
        ("interpolate", "插值", ParameterUnit::Unitless, "输出循环"),
        ("modify", "修改", ParameterUnit::Unitless, "修改"),
        (
            "modify_alpha",
            "修改 Alpha",
            ParameterUnit::Normalized,
            "修改",
        ),
        (
            "change_empty_pixels",
            "改变空像素",
            ParameterUnit::Normalized,
            "修改",
        ),
        (
            "matching_color",
            "匹配颜色",
            ParameterUnit::Unitless,
            "像素选择",
        ),
        (
            "matching_tolerance",
            "匹配容差",
            ParameterUnit::Normalized,
            "像素选择",
        ),
        (
            "matching_softness",
            "匹配柔化",
            ParameterUnit::Normalized,
            "像素选择",
        ),
        (
            "matching_mode",
            "匹配模式",
            ParameterUnit::Unitless,
            "像素选择",
        ),
        ("mask_layer", "蒙版图层", ParameterUnit::Unitless, "遮罩"),
        ("mask_mode", "蒙版模式", ParameterUnit::Unitless, "遮罩"),
        (
            "composite_on_layer",
            "合成到图层",
            ParameterUnit::Normalized,
            "修改",
        ),
        (
            "blend_with_original",
            "与原图混合",
            ParameterUnit::Percent,
            "修改",
        ),
    ];
    assert_eq!(properties.iter().count(), expected.len());
    for (order, (parameter, name, unit, group)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(property.descriptor.schema.unit, *unit);
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some(*group)
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }
    let palette = properties
        .property(&effect_type.property_path("preset_palette"))
        .expect("the palette is defined");
    assert_eq!(palette.descriptor.schema.enum_options.len(), 35);
    assert_eq!(palette.descriptor.schema.enum_options[0].key, "hue_cycle");
    assert_eq!(palette.descriptor.schema.enum_options[34].key, "none");
    assert_eq!(
        palette.descriptor.schema.enum_options[0].message_id,
        "mondrian.effect.colorama.preset_palette.hue_cycle"
    );
    let phase = properties
        .property(&effect_type.property_path("get_phase_from"))
        .expect("the phase source is defined");
    assert_eq!(phase.descriptor.schema.enum_options.len(), 10);
    let modify = properties
        .property(&effect_type.property_path("modify"))
        .expect("the modify target is defined");
    assert_eq!(modify.descriptor.schema.enum_options.len(), 14);

    let effect = author_colorama(&[]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default colour map should compile");
    assert_eq!(colorama_effect_nodes(&graph), 1);
    let grade = colorama_op(&graph).expect("the default grade reaches the graph");
    assert_eq!(
        grade,
        crate::ColoramaGrade::new(crate::ColoramaSettings::default())
            .expect("the defaults are finite")
    );
    assert_eq!(
        grade.get_phase_from(),
        crate::ColoramaPhaseSource::Intensity
    );
    assert_eq!(grade.add_phase(), 0.0);
    assert_eq!(
        grade.add_phase_from(),
        crate::ColoramaPhaseSource::Intensity
    );
    assert_eq!(grade.add_mode(), crate::ColoramaAddMode::Wrap);
    assert_eq!(grade.phase_shift(), 0.0);
    assert_eq!(grade.preset_palette(), crate::ColoramaPalette::HUE_CYCLE);
    assert_eq!(grade.cycle_repetitions(), 1.0);
    assert!(grade.interpolate());
    assert_eq!(grade.modify(), crate::ColoramaModify::All);
    assert_eq!(grade.modify_alpha(), 1.0);
    assert_eq!(grade.change_empty_pixels(), 0.0);
    assert_eq!(grade.matching_color(), [1.0, 0.0, 0.0]);
    assert_eq!(grade.matching_tolerance(), 0.5);
    assert_eq!(grade.matching_softness(), 0.0);
    assert_eq!(grade.matching_mode(), crate::ColoramaMatchMode::Off);
    assert_eq!(grade.mask_layer(), 0.0);
    assert_eq!(grade.mask_mode(), crate::ColoramaMaskMode::Off);
    assert_eq!(grade.composite_on_layer(), 1.0);
    assert_eq!(grade.blend_with_original(), 0.0);
}

#[test]
fn colorama_g3_hash_and_shape_separate_grades() {
    let base = crate::ColoramaGrade::new(crate::ColoramaSettings::default())
        .expect("the defaults are finite");
    let masked_settings = crate::ColoramaSettings {
        mask_layer: 1.0,
        ..crate::ColoramaSettings::default()
    };
    let masked = crate::ColoramaGrade::new(masked_settings).expect("the grade is finite");
    let base_op = EffectRenderOp::Colorama { grade: base };
    let masked_op = EffectRenderOp::Colorama { grade: masked };
    let mut base_hash = std::collections::hash_map::DefaultHasher::new();
    base_op.hash_signature(&mut base_hash);
    let mut masked_hash = std::collections::hash_map::DefaultHasher::new();
    masked_op.hash_signature(&mut masked_hash);
    assert_ne!(
        std::hash::Hasher::finish(&base_hash),
        std::hash::Hasher::finish(&masked_hash),
        "a mask layer that changes the pixels is part of the signature"
    );
    let mut repeat_hash = std::collections::hash_map::DefaultHasher::new();
    base_op.hash_signature(&mut repeat_hash);
    assert_eq!(
        std::hash::Hasher::finish(&base_hash),
        std::hash::Hasher::finish(&repeat_hash),
        "an equal grade hashes equally"
    );
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&base_op),
        110
    );
}

#[test]
fn colorama_g4_contract_flags_and_effect_type_round_trip() {
    assert_eq!(EffectType::Colorama.key(), "builtin.colorama");
    assert_eq!(
        EffectType::from_key("builtin.colorama"),
        EffectType::Colorama
    );
    assert_eq!(EffectType::Colorama.display_name(), "色光");
    assert_eq!(EffectType::Colorama.category_path(), vec!["颜色", "调色"]);
    assert_eq!(EffectType::Colorama.property_namespace(), "colorama");
    assert_eq!(
        EffectType::Colorama.property_path("cycle_repetitions"),
        "effect.colorama.cycle_repetitions"
    );
    assert_eq!(builtin_display_name(&EffectType::Colorama), "色光");
    assert!(effect_definition(&EffectType::Colorama).is_some());

    let contract = builtin_effect_execution_contract(&EffectType::Colorama);
    assert_eq!(
        contract.execution_modes,
        crate::EffectExecutionModes::CPU_F32.union(crate::EffectExecutionModes::GPU_F32)
    );
    assert_eq!(
        contract.roi_propagation,
        crate::EffectRoiPropagation::PixelLocal
    );

    let grade = crate::ColoramaGrade::new(crate::ColoramaSettings::default())
        .expect("the defaults are finite");
    let op = EffectRenderOp::Colorama { grade };
    assert_eq!(op.estimated_cost(), 2);
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 0);
    assert!(crate::spatial_pass_for(&op).is_none());
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        110
    );

    let controls = grade.gpu_controls();
    assert_eq!(controls.header[0], crate::COLORAMA_KIND);
    assert_eq!(controls.header[1], 0);
    // composite on, alpha write on, change-empty off, interpolation on,
    // matte off: bits 24, 25 and 27 are set.
    assert_eq!(controls.header[2], 0x0B00_0000);
}

fn author_channel_combiner(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::ChannelCombiner)
        .expect("the channel combiner should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::ChannelCombiner.property_path(parameter),
                value: value.clone(),
            })
            .expect("the channel combiner parameter should be assignable");
    }
    effect
}

fn channel_combiner_op(graph: &EffectRenderGraph) -> Option<crate::ChannelCombinerGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::ChannelCombiner { grade }, ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::ChannelCombiner { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn channel_combiner_effect_nodes(graph: &EffectRenderGraph) -> usize {
    graph
        .nodes
        .iter()
        .filter(|node| {
            matches!(
                node.kind,
                EffectGraphNodeKind::UnaryEffect { .. } | EffectGraphNodeKind::DomainEffect { .. }
            )
        })
        .count()
}

fn compile_channel_combiner(
    parameters: &[(&str, PropertyValue)],
) -> Result<EffectRenderGraph, EffectGraphBuildError> {
    build_effect_render_graph(
        &[author_channel_combiner(parameters)],
        tt(0),
        TEST_WORKING_SPACE,
    )
}

fn tampered_channel_combiner(
    parameters: &[(&str, PropertyValue)],
    suffix: &str,
    replacement: serde_json::Value,
) -> EffectNode {
    let effect = author_channel_combiner(parameters);
    let mut document = serde_json::to_value(&effect).expect("serialize the channel combiner");
    overwrite_static_value(&mut document, suffix, replacement);
    serde_json::from_value(document).expect("reopen the channel combiner")
}

fn channel_combiner_invalid_reason(error: EffectGraphBuildError) -> String {
    match error {
        EffectGraphBuildError::InvalidAuthorState { reason, .. } => reason,
        _ => panic!("expected an invalid author state"),
    }
}

/// Drive the evaluator directly, bypassing the serialized-value contract
/// that the public compile path enforces first.
fn build_channel_combiner_directly(effect: &EffectNode) -> Result<(), EffectGraphBuildError> {
    let builder = authoring::frame_builder(&EffectType::ChannelCombiner)
        .expect("the channel combiner has a graph builder");
    let mut state = crate::graph::EffectGraphBuilderState::new();
    builder(
        effect,
        EffectEvalContext {
            time: tt(0),
            working_color_space: TEST_WORKING_SPACE,
            frame_context: None,
        },
        &mut state,
    )
}

#[test]
fn channel_combiner_g1_default_appends_exactly_one_node() {
    let graph = compile_channel_combiner(&[]).expect("the default combiner should compile");
    assert_eq!(channel_combiner_effect_nodes(&graph), 1);
    let grade = channel_combiner_op(&graph).expect("the default grade reaches the graph");
    let expected = crate::ChannelCombinerGrade::new(
        crate::ChannelCombinerChannel::Alpha,
        crate::ChannelCombinerChannel::RedGreen,
        false,
        0.0,
        TEST_WORKING_SPACE.luminance_coefficients(),
    )
    .expect("the documented default validates");
    assert_eq!(grade, expected);
    assert_eq!(
        grade.gpu_controls(),
        ([47, 0xFF33, 0, 0], [0.0, 0.2126, 0.7152, 0.0722])
    );
    assert!(EffectType::BUILTINS.contains(&EffectType::ChannelCombiner));
}

#[test]
fn channel_combiner_g2_default_properties_and_options_match_the_design() {
    let effect_type = EffectType::ChannelCombiner;
    let properties = default_properties_for(effect_type.clone());
    let expected = [
        ("use_second_layer", "使用第二图层", "第二图层"),
        ("source_layer", "旧版源图层槽位", "第二图层"),
        ("from", "自", "通道合成器"),
        ("to", "至", "通道合成器"),
        ("invert", "反转", "通道合成器"),
        ("solid_alpha", "纯色 Alpha", "通道合成器"),
        ("second_layer_source", "源图层", "第二图层"),
    ];
    assert_eq!(properties.iter().count(), expected.len());
    for (order, (parameter, name, group)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(property.descriptor.schema.unit, ParameterUnit::Unitless);
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some(*group)
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }
    let from = properties
        .property(&effect_type.property_path("from"))
        .expect("the source channel is defined");
    assert_eq!(from.descriptor.schema.enum_options.len(), 19);
    for (index, channel) in crate::ChannelCombinerChannel::SOURCE_ALL.iter().enumerate() {
        assert_eq!(
            from.descriptor.schema.enum_options[index].key,
            channel.key()
        );
        assert_eq!(
            from.descriptor.schema.enum_options[index].message_id,
            format!("mondrian.effect.channel_combiner.from.{}", channel.key())
        );
    }
    let to = properties
        .property(&effect_type.property_path("to"))
        .expect("the destination channel is defined");
    assert_eq!(to.descriptor.schema.enum_options.len(), 17);
    for (index, channel) in crate::ChannelCombinerChannel::DESTINATION_ALL.iter().enumerate() {
        assert_eq!(to.descriptor.schema.enum_options[index].key, channel.key());
        assert_eq!(
            to.descriptor.schema.enum_options[index].message_id,
            format!("mondrian.effect.channel_combiner.to.{}", channel.key())
        );
    }
    // The defaults are the documented alpha → red/green template.
    let grade = channel_combiner_op(&compile_channel_combiner(&[]).expect("the default compiles"))
        .expect("the default grade reaches the graph");
    assert_eq!(grade.source(), crate::ChannelCombinerChannel::Alpha);
    assert_eq!(grade.destination(), crate::ChannelCombinerChannel::RedGreen);
    assert!(!grade.invert());
    assert_eq!(grade.solid_alpha(), 0.0);
}

#[test]
fn channel_combiner_g3_self_mapping_elides_the_node() {
    for parameters in [
        vec![
            ("from", PropertyValue::Enum("red_green".to_owned())),
            ("to", PropertyValue::Enum("red_green".to_owned())),
        ],
        vec![
            ("from", PropertyValue::Enum("luminance".to_owned())),
            ("to", PropertyValue::Enum("luminance".to_owned())),
        ],
    ] {
        let graph = compile_channel_combiner(&parameters)
            .expect("an identity configuration should compile");
        assert!(channel_combiner_op(&graph).is_none());
        assert_eq!(channel_combiner_effect_nodes(&graph), 0);
    }
}

#[test]
fn channel_combiner_g4_out_of_range_solid_alpha_is_rejected_before_the_builder() {
    let mut effect = instantiate_effect_node(EffectType::ChannelCombiner)
        .expect("the channel combiner should instantiate");
    assert!(effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::ChannelCombiner.property_path("solid_alpha"),
            value: PropertyValue::Float(1.5),
        })
        .is_err());
    for replacement in [
        serde_json::json!({"Float": 1.5}),
        serde_json::json!({"Float": -0.1}),
    ] {
        let tampered = tampered_channel_combiner(&[], "channel_combiner.solid_alpha", replacement);
        let error = compile_clip_effect_graph(&[tampered], &[], tt(0), TEST_WORKING_SPACE)
            .expect_err("a stored out-of-range solid alpha is an invalid author state");
        let reason = channel_combiner_invalid_reason(error);
        // The persisted-value contract fires before the graph builder.
        assert!(
            reason.contains("effect.channel_combiner.solid_alpha"),
            "the reason should name the parameter: {reason}"
        );
        assert!(
            reason.contains("outside [0, 1]"),
            "the reason should name the range: {reason}"
        );
    }
    // A caller that bypasses the persisted-value contract still gets the
    // kernel's own message from the builder.
    let tampered = tampered_channel_combiner(
        &[],
        "channel_combiner.solid_alpha",
        serde_json::json!({"Float": 1.5}),
    );
    let error = build_channel_combiner_directly(&tampered)
        .expect_err("the builder rejects an out-of-range solid alpha on its own");
    assert_eq!(
        channel_combiner_invalid_reason(error),
        crate::ChannelCombinerError::SolidAlpha.to_string()
    );
}

#[test]
fn channel_combiner_g5_second_layer_fails_closed() {
    let effect = author_channel_combiner(&[("use_second_layer", PropertyValue::Bool(true))]);
    let effect_id = effect.id;
    let error = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE)
        .expect_err("an enabled second layer requires a bound source");
    assert!(matches!(
        error,
        EffectGraphBuildError::MissingAuxiliaryInput { effect_id: reported, parameter_id, .. }
            if reported == effect_id
                && parameter_id == builtin_parameter_id(
                    &EffectType::ChannelCombiner, "second_layer_source",
                )
    ));
}

#[test]
fn channel_combiner_g6_source_layer_is_validated_but_inert() {
    let one = compile_channel_combiner(&[("source_layer", PropertyValue::Int(1))])
        .expect("the source layer one compiles");
    let nine = compile_channel_combiner(&[("source_layer", PropertyValue::Int(9))])
        .expect("the source layer nine compiles");
    assert_eq!(channel_combiner_effect_nodes(&one), 1);
    assert_eq!(channel_combiner_effect_nodes(&nine), 1);
    let one_grade = channel_combiner_op(&one).expect("the grade is present");
    let nine_grade = channel_combiner_op(&nine).expect("the grade is present");
    assert_eq!(one_grade, nine_grade);
    assert_eq!(one_grade.gpu_controls(), nine_grade.gpu_controls());
    for value in [0_i64, 20_i64] {
        let tampered = tampered_channel_combiner(
            &[],
            "channel_combiner.source_layer",
            serde_json::json!({"Int": value}),
        );
        let error = compile_clip_effect_graph(
            std::slice::from_ref(&tampered),
            &[],
            tt(0),
            TEST_WORKING_SPACE,
        )
        .expect_err("an out-of-range source layer is an invalid author state");
        assert!(matches!(
            error,
            EffectGraphBuildError::InvalidAuthorState { .. }
        ));
        // Bypassing the persisted-value contract reaches the builder's own
        // `源图层` rejection.
        let error = build_channel_combiner_directly(&tampered)
            .expect_err("the builder rejects an out-of-range source layer");
        let reason = channel_combiner_invalid_reason(error);
        assert!(
            reason.contains("源图层"),
            "the reason should name the source layer: {reason}"
        );
    }
}

#[test]
fn channel_combiner_g7_enum_keys_round_trip_through_the_graph() {
    let graph = compile_channel_combiner(&[
        ("from", PropertyValue::Enum("lightness".to_owned())),
        ("to", PropertyValue::Enum("alpha".to_owned())),
    ])
    .expect("a lightness to alpha combiner should compile");
    let grade = channel_combiner_op(&graph).expect("the grade is present");
    assert_eq!(grade.source(), crate::ChannelCombinerChannel::Lightness);
    assert_eq!(grade.destination(), crate::ChannelCombinerChannel::Alpha);
    let tampered = tampered_channel_combiner(
        &[],
        "channel_combiner.from",
        serde_json::json!({"Enum": "ultraviolet"}),
    );
    let error = compile_clip_effect_graph(
        std::slice::from_ref(&tampered),
        &[],
        tt(0),
        TEST_WORKING_SPACE,
    )
    .expect_err("an undeclared option is an invalid author state");
    let reason = channel_combiner_invalid_reason(error);
    assert!(
        reason.contains("effect.channel_combiner.from"),
        "the reason should name the parameter: {reason}"
    );
    // Bypassing the persisted-value contract reaches the builder's own
    // `源通道` rejection.
    let error = build_channel_combiner_directly(&tampered)
        .expect_err("the builder rejects an undeclared option");
    let reason = channel_combiner_invalid_reason(error);
    assert!(
        reason.contains("源通道"),
        "the reason should name the source channel: {reason}"
    );
}

#[test]
fn channel_combiner_g8_contract_flags_and_determinism() {
    assert_eq!(
        EffectType::ChannelCombiner.key(),
        "builtin.channel_combiner"
    );
    assert_eq!(
        EffectType::from_key("builtin.channel_combiner"),
        EffectType::ChannelCombiner
    );
    assert_eq!(EffectType::ChannelCombiner.display_name(), "通道合成器");
    assert_eq!(EffectType::ChannelCombiner.category_path(), vec!["通道"]);
    assert_eq!(
        EffectType::ChannelCombiner.property_namespace(),
        "channel_combiner"
    );
    assert_eq!(
        EffectType::ChannelCombiner.property_path("solid_alpha"),
        "effect.channel_combiner.solid_alpha"
    );
    assert_eq!(
        builtin_display_name(&EffectType::ChannelCombiner),
        "通道合成器"
    );
    assert!(effect_definition(&EffectType::ChannelCombiner).is_some());

    let contract = builtin_effect_execution_contract(&EffectType::ChannelCombiner);
    assert_eq!(
        contract.execution_modes,
        crate::EffectExecutionModes::CPU_F32.union(crate::EffectExecutionModes::GPU_F32)
    );
    assert_eq!(
        contract.determinism,
        crate::EffectDeterminism::Deterministic
    );
    assert_eq!(contract.state_model, crate::EffectStateModel::Stateless);
    assert_eq!(
        contract.temporal_input,
        crate::EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert_eq!(
        contract.roi_propagation,
        crate::EffectRoiPropagation::PixelLocal
    );
    assert_eq!(
        contract.resource_lifetime,
        crate::EffectResourceLifetime::Frame
    );
    assert_eq!(contract.topology, crate::EffectGraphTopology::GeneralDag);

    let grade = channel_combiner_op(&compile_channel_combiner(&[]).expect("the default compiles"))
        .expect("the default grade reaches the graph");
    let op = EffectRenderOp::ChannelCombiner { grade };
    assert_eq!(op.estimated_cost(), 1);
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 0);
    assert!(crate::spatial_pass_for(&op).is_none());
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        112
    );
    let mut first = std::collections::hash_map::DefaultHasher::new();
    op.hash_signature(&mut first);
    let mut second = std::collections::hash_map::DefaultHasher::new();
    EffectRenderOp::ChannelCombiner { grade }.hash_signature(&mut second);
    assert_eq!(
        std::hash::Hasher::finish(&first),
        std::hash::Hasher::finish(&second),
        "an equal grade hashes equally"
    );
}

#[test]
fn bilateral_blur_authoring_lowers_and_zero_color_radius_elides() {
    let kind = EffectType::BilateralBlur;
    let mut effect = instantiate_effect_node(kind.clone()).unwrap();
    let graph = build_effect_render_graph(&[effect.clone()], tt(0), TEST_WORKING_SPACE).unwrap();
    let compiled = crate::compile_reference_render_graph(graph).unwrap();
    let gpu = crate::lower_effect_graph_to_gpu_pipeline(&compiled).unwrap();
    assert!(matches!(gpu.stages(), [crate::EffectGpuStage::Spatial {
        pass: crate::EffectGpuSpatialPass::BilateralBlur { grade }, ..
    }] if grade.colorize() && grade.filters_neighbors()));
    effect
        .set_static_value_by_parameter(
            &kind.parameter_id("radius").unwrap(),
            PropertyValue::Float(0.0),
        )
        .unwrap();
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE).unwrap();
    assert_eq!(graph.nodes.len(), 1);
}

fn smart_blur_op(graph: &EffectRenderGraph) -> Option<crate::SmartBlurGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::SmartBlur { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::SmartBlur { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_smart_blur(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::SmartBlur)
        .expect("the smart blur effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::SmartBlur.property_path(parameter),
                value: value.clone(),
            })
            .expect("the smart blur parameter should be assignable");
    }
    effect
}

#[test]
fn smart_blur_defaults_match_the_dump() {
    let effect_type = EffectType::SmartBlur;
    let properties = default_properties_for(effect_type.clone());
    let expected = [
        ("radius", "半径", ParameterUnit::Pixels),
        ("threshold", "阈值", ParameterUnit::Percent),
        ("mode", "模式", ParameterUnit::Unitless),
    ];
    assert_eq!(properties.iter().count(), expected.len());
    for (order, (parameter, name, unit)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(property.descriptor.schema.unit, *unit);
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("智能模糊")
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }
    assert_eq!(
        effect_type.property_namespace(),
        "smart_blur",
        "the namespace is the FTL key stem"
    );
    assert_eq!(effect_type.category_path(), vec!["模糊与锐化"]);

    let defaults = [
        (
            crate::SMART_BLUR_DEFAULT_RADIUS_PIXELS,
            crate::SMART_BLUR_AUTHOR_MIN_RADIUS_PIXELS as f64,
            crate::SMART_BLUR_AUTHOR_MAX_RADIUS_PIXELS as f64,
        ),
        (
            crate::SMART_BLUR_DEFAULT_THRESHOLD,
            crate::SMART_BLUR_MIN_THRESHOLD as f64,
            crate::SMART_BLUR_MAX_THRESHOLD as f64,
        ),
    ];
    for (parameter, (default, min, max)) in ["radius", "threshold"].into_iter().zip(defaults) {
        let path = effect_type.property_path(parameter);
        let property = properties.property(&path).expect("the parameter is defined");
        assert_eq!(property.evaluate(tt(0)), PropertyValue::Float(default));
        let numeric = property
            .descriptor
            .schema
            .numeric
            .as_ref()
            .expect("both numeric parameters declare a range");
        let contract = numeric.first().expect("one numeric contract per parameter");
        assert_eq!(contract.hard_range.min, min, "{parameter} minimum");
        assert_eq!(contract.hard_range.max, max, "{parameter} maximum");
    }

    let mode = properties
        .property(&effect_type.property_path("mode"))
        .expect("the mode is defined");
    assert_eq!(
        mode.evaluate(tt(0)),
        PropertyValue::Enum(
            crate::SmartBlurGrade::documented_defaults().mode().as_key().to_owned()
        )
    );
}

#[test]
fn smart_blur_defaults_build_one_op_with_scratch() {
    let effect = instantiate_effect_node(EffectType::SmartBlur)
        .expect("the smart blur effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default smart blur should compile");
    let grade = smart_blur_op(&graph).expect("the default parameters emit the blur");
    assert_eq!(grade, crate::SmartBlurGrade::documented_defaults());
    assert_eq!(
        graph.nodes.len(),
        2,
        "the source plus exactly one smart blur node"
    );
    let op = EffectRenderOp::SmartBlur { grade };
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        2,
        "the premultiplied snapshot and the horizontal pass each need a frame"
    );
    assert_eq!(op.estimated_cost(), 3);
    assert!(crate::spatial_pass_for(&op).is_some());
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        113
    );
}

#[test]
fn smart_blur_minimum_radius_still_appends_a_node() {
    // No authored combination is the identity, so even the 0.1 floor emits
    // the node; there is no is_identity() short circuit to test.
    let effect = author_smart_blur(&[("radius", PropertyValue::Float(0.1))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the minimum radius should compile");
    assert!(smart_blur_op(&graph).is_some());
}

#[test]
fn smart_blur_parameters_round_trip() {
    let effect = author_smart_blur(&[
        ("radius", PropertyValue::Float(6.5)),
        ("threshold", PropertyValue::Float(40.0)),
        ("mode", PropertyValue::Enum("edge_only".to_owned())),
    ]);
    let document = serde_json::to_value(&effect).expect("serialize the node");
    let restored: EffectNode = serde_json::from_value(document).expect("reopen the authored node");
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("the reopened smart blur should compile");
    assert_eq!(
        smart_blur_op(&graph),
        Some(
            crate::SmartBlurGrade::new(6.5, 40.0, crate::SmartBlurMode::EdgeOnly)
                .expect("the authored values are in range")
        )
    );
}

#[test]
fn smart_blur_invalid_radius_is_an_author_error() {
    let effect = instantiate_effect_node(EffectType::SmartBlur)
        .expect("the smart blur effect should instantiate");
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(
        &mut document,
        "smart_blur.radius",
        serde_json::json!({"Float": 300.0}),
    );
    let tampered: EffectNode = serde_json::from_value(document).expect("reopen the tampered node");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("a radius past the authored range must not reach a graph");
    assert!(matches!(
        error,
        EffectGraphBuildError::InvalidAuthorState {
            effect_id: reported,
            ..
        } if reported == effect_id
    ));
    let reason = format!("{error:?}");
    assert!(
        reason.contains("smart_blur.radius"),
        "the persisted value contract names the parameter: {reason}"
    );
}

fn abstraction_op(graph: &EffectRenderGraph) -> Option<crate::AbstractionGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Abstraction { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Abstraction { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_abstraction(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::Abstraction)
        .expect("the abstraction effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Abstraction.property_path(parameter),
                value: value.clone(),
            })
            .expect("the abstraction parameter should be assignable");
    }
    effect
}

#[test]
fn abstraction_defaults_match_the_dump() {
    let effect_type = EffectType::Abstraction;
    let properties = default_properties_for(effect_type.clone());
    let expected = [
        ("blur", "预模糊"),
        ("smoothness", "抽象强度"),
        ("iterations", "重复抽象"),
        ("quantize_control", "量化控制"),
        ("quantize", "量化"),
        ("bins", "步数"),
        ("softness", "柔化"),
        ("edge_control", "绘制边缘控制"),
        ("draw_edges", "绘制边缘"),
        ("edge_strength", "边缘强度"),
        ("edge_threshold", "边缘阈值"),
    ];
    assert_eq!(properties.iter().count(), expected.len());
    for (order, (parameter, name)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("抽象画")
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }
    assert_eq!(
        effect_type.property_namespace(),
        "abstraction",
        "the namespace is the FTL key stem"
    );
    assert_eq!(effect_type.category_path(), vec!["风格化"]);

    let defaults = [
        ("blur", crate::ABSTRACTION_DEFAULT_BLUR, 0.0, 1.0),
        (
            "smoothness",
            crate::ABSTRACTION_DEFAULT_SMOOTHNESS,
            0.0,
            1.0,
        ),
        (
            "iterations",
            crate::ABSTRACTION_DEFAULT_ITERATIONS as f32,
            crate::ABSTRACTION_MIN_ITERATIONS as f64,
            crate::ABSTRACTION_MAX_ITERATIONS as f64,
        ),
        (
            "quantize_control",
            crate::ABSTRACTION_DEFAULT_QUANTIZE_CONTROL,
            0.0,
            1.0,
        ),
        ("quantize", 0.0, 0.0, 1.0),
        (
            "bins",
            crate::ABSTRACTION_DEFAULT_BINS as f32,
            crate::ABSTRACTION_MIN_BINS as f64,
            crate::ABSTRACTION_MAX_BINS as f64,
        ),
        ("softness", crate::ABSTRACTION_DEFAULT_SOFTNESS, 0.0, 1.0),
        (
            "edge_control",
            crate::ABSTRACTION_DEFAULT_EDGE_CONTROL,
            0.0,
            1.0,
        ),
        ("draw_edges", 1.0, 0.0, 1.0),
        (
            "edge_strength",
            crate::ABSTRACTION_DEFAULT_EDGE_STRENGTH,
            0.0,
            crate::ABSTRACTION_MAX_EDGE_STRENGTH as f64,
        ),
        (
            "edge_threshold",
            crate::ABSTRACTION_DEFAULT_EDGE_THRESHOLD,
            0.0,
            1.0,
        ),
    ];
    for (parameter, (default, min, max)) in
        defaults.into_iter().map(|entry| (entry.0, (entry.1, entry.2, entry.3)))
    {
        let path = effect_type.property_path(parameter);
        let property = properties.property(&path).expect("the parameter is defined");
        assert_eq!(property.evaluate(tt(0)), PropertyValue::Float(default));
        let numeric = property
            .descriptor
            .schema
            .numeric
            .as_ref()
            .expect("every numeric parameter declares a range");
        let contract = numeric.first().expect("one numeric contract per parameter");
        assert_eq!(contract.hard_range.min, min, "{parameter} minimum");
        assert_eq!(contract.hard_range.max, max, "{parameter} maximum");
    }
    assert_eq!(
        crate::AbstractionGrade::documented_defaults().parameters().bins,
        crate::ABSTRACTION_DEFAULT_BINS as f32
    );
}

#[test]
fn abstraction_defaults_build_one_spatial_op_with_scratch() {
    let effect = instantiate_effect_node(EffectType::Abstraction)
        .expect("the abstraction effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default abstraction should compile");
    let grade = abstraction_op(&graph).expect("the default parameters emit the redraw");
    assert_eq!(grade, crate::AbstractionGrade::documented_defaults());
    assert_eq!(
        graph.nodes.len(),
        2,
        "the source plus exactly one abstraction node"
    );
    let op = EffectRenderOp::Abstraction { grade };
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        2,
        "the two separable blur planes are full-frame scratch"
    );
    assert_eq!(op.estimated_cost(), 3);
    let pass = crate::spatial_pass_for(&op).expect("the redraw runs as a spatial pass");
    assert_eq!(pass.name(), "abstraction");
    assert_eq!(pass.horizontal_halo(), 2);
    assert_eq!(pass.vertical_halo(), 2);
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        130
    );
}

#[test]
fn abstraction_identity_builds_no_node() {
    // With no blur, no quantisation and no edge overlay the kernel is a byte
    // identity, so the builder must elide the node.
    let effect = author_abstraction(&[
        ("blur", PropertyValue::Float(0.0)),
        ("quantize", PropertyValue::Float(0.0)),
        ("draw_edges", PropertyValue::Float(0.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the identity configuration should compile");
    assert_eq!(graph.nodes.len(), 1);
    assert_eq!(abstraction_op(&graph), None);
}

#[test]
fn abstraction_parameters_round_trip() {
    let effect = author_abstraction(&[
        ("blur", PropertyValue::Float(0.5)),
        ("bins", PropertyValue::Float(16.0)),
        ("iterations", PropertyValue::Float(5.0)),
        ("quantize", PropertyValue::Float(1.0)),
        ("edge_strength", PropertyValue::Float(5.0)),
    ]);
    let document = serde_json::to_value(&effect).expect("serialize the node");
    let restored: EffectNode = serde_json::from_value(document).expect("reopen the authored node");
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("the reopened abstraction should compile");
    let parameters = crate::AbstractionParameters {
        blur: 0.5,
        bins: 16.0,
        iterations: 5.0,
        quantize: 1.0,
        edge_strength: 5.0,
        ..crate::AbstractionParameters::default()
    };
    let grade = abstraction_op(&graph).expect("the authored values emit the redraw");
    assert_eq!(
        grade,
        crate::AbstractionGrade::new(parameters).expect("the authored values are in range")
    );
    assert_eq!(grade.radius(), 4, "round(0.5 * 8) widens the blur window");
    assert_eq!(grade.bins(), 16);
    assert_eq!(grade.iterations(), 5);
}

#[test]
fn abstraction_invalid_edge_strength_is_an_author_error() {
    let effect = instantiate_effect_node(EffectType::Abstraction)
        .expect("the abstraction effect should instantiate");
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(
        &mut document,
        "abstraction.edge_strength",
        serde_json::json!({"Float": 20.0}),
    );
    let tampered: EffectNode = serde_json::from_value(document).expect("reopen the tampered node");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("an edge strength past the authored range must not reach a graph");
    assert!(matches!(
        error,
        EffectGraphBuildError::InvalidAuthorState {
            effect_id: reported,
            ..
        } if reported == effect_id
    ));
    let reason = format!("{error:?}");
    assert!(
        reason.contains("abstraction.edge_strength"),
        "the persisted value contract names the parameter: {reason}"
    );
}

fn light_leak_op(graph: &EffectRenderGraph) -> Option<crate::LightLeakGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::LightLeak { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::LightLeak { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_light_leak(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::LightLeak)
        .expect("the light leak effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::LightLeak.property_path(parameter),
                value: value.clone(),
            })
            .expect("the light leak parameter should be assignable");
    }
    effect
}

#[test]
fn light_leak_defaults_match_the_dump() {
    let effect_type = EffectType::LightLeak;
    let properties = default_properties_for(effect_type.clone());
    let expected = [
        ("intensity", "强度"),
        ("colour", "颜色"),
        ("angle", "角度"),
        ("position", "位置"),
        ("speed", "速度"),
        ("blend", "混合模式"),
        ("flicker", "闪烁"),
    ];
    assert_eq!(properties.iter().count(), expected.len());
    for (order, (parameter, name)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("漏光")
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }
    assert_eq!(
        effect_type.property_namespace(),
        "light_leak",
        "the namespace is the FTL key stem"
    );
    assert_eq!(effect_type.category_path(), vec!["胶片质感"]);

    let defaults = [
        (
            "intensity",
            crate::LIGHT_LEAK_DEFAULT_INTENSITY,
            crate::LIGHT_LEAK_MIN_INTENSITY as f64,
            crate::LIGHT_LEAK_MAX_INTENSITY as f64,
        ),
        (
            "angle",
            crate::LIGHT_LEAK_DEFAULT_ANGLE_DEGREES,
            -180.0,
            180.0,
        ),
        (
            "speed",
            crate::LIGHT_LEAK_DEFAULT_SPEED,
            crate::LIGHT_LEAK_MIN_SPEED as f64,
            crate::LIGHT_LEAK_MAX_SPEED as f64,
        ),
        (
            "flicker",
            crate::LIGHT_LEAK_DEFAULT_FLICKER,
            crate::LIGHT_LEAK_MIN_FLICKER as f64,
            crate::LIGHT_LEAK_MAX_FLICKER as f64,
        ),
    ];
    for (parameter, (default, min, max)) in
        defaults.into_iter().map(|entry| (entry.0, (entry.1, entry.2, entry.3)))
    {
        let path = effect_type.property_path(parameter);
        let property = properties.property(&path).expect("the parameter is defined");
        assert_eq!(property.evaluate(tt(0)), PropertyValue::Float(default));
        let numeric = property
            .descriptor
            .schema
            .numeric
            .as_ref()
            .expect("every numeric parameter declares a range");
        let contract = numeric.first().expect("one numeric contract per parameter");
        assert_eq!(contract.hard_range.min, min, "{parameter} minimum");
        assert_eq!(contract.hard_range.max, max, "{parameter} maximum");
    }

    let colour = properties
        .property(&effect_type.property_path("colour"))
        .expect("the colour is defined");
    assert_eq!(
        colour.evaluate(tt(0)),
        PropertyValue::Color(mondrian_core::Color {
            r: crate::LIGHT_LEAK_DEFAULT_COLOUR[0],
            g: crate::LIGHT_LEAK_DEFAULT_COLOUR[1],
            b: crate::LIGHT_LEAK_DEFAULT_COLOUR[2],
            a: 1.0,
        })
    );
    let position = properties
        .property(&effect_type.property_path("position"))
        .expect("the position is defined");
    assert_eq!(
        position.evaluate(tt(0)),
        PropertyValue::Vec2(glam::Vec2::new(
            crate::LIGHT_LEAK_DEFAULT_POSITION[0],
            crate::LIGHT_LEAK_DEFAULT_POSITION[1],
        ))
    );
    let blend = properties
        .property(&effect_type.property_path("blend"))
        .expect("the blend mode is defined");
    assert_eq!(
        blend.evaluate(tt(0)),
        PropertyValue::Enum("screen".to_owned())
    );
    assert_eq!(
        crate::LightLeakBlend::ALL.map(|blend| blend.as_key()),
        ["screen", "overlay", "add", "normal"]
    );
    assert_eq!(
        crate::LightLeakGrade::documented_defaults().parameters().intensity,
        crate::LIGHT_LEAK_DEFAULT_INTENSITY
    );
}

#[test]
fn light_leak_defaults_build_one_point_op_without_scratch() {
    let effect = instantiate_effect_node(EffectType::LightLeak)
        .expect("the light leak effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default light leak should compile");
    let grade = light_leak_op(&graph).expect("the default parameters emit the leak");
    assert_eq!(grade, crate::LightLeakGrade::documented_defaults());
    assert_eq!(
        graph.nodes.len(),
        2,
        "the source plus exactly one light leak node"
    );
    let op = EffectRenderOp::LightLeak { grade };
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        0,
        "the leak is computed from the pixel's own coordinate"
    );
    assert_eq!(op.estimated_cost(), 1);
    assert!(
        crate::spatial_pass_for(&op).is_none(),
        "the light leak is a fused point operation, not a spatial pass"
    );
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        131
    );
}

#[test]
fn light_leak_zero_intensity_builds_no_node() {
    let effect = author_light_leak(&[("intensity", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the zero intensity should compile");
    assert_eq!(graph.nodes.len(), 1);
    assert_eq!(light_leak_op(&graph), None);
}

#[test]
fn light_leak_parameters_round_trip() {
    let effect = author_light_leak(&[
        ("intensity", PropertyValue::Float(80.0)),
        (
            "colour",
            PropertyValue::Color(mondrian_core::Color { r: 0.25, g: 0.5, b: 0.75, a: 1.0 }),
        ),
        ("angle", PropertyValue::Float(90.0)),
        ("position", PropertyValue::Vec2(glam::Vec2::new(0.25, 0.75))),
        ("speed", PropertyValue::Float(3.0)),
        ("blend", PropertyValue::Enum("add".to_owned())),
        ("flicker", PropertyValue::Float(40.0)),
    ]);
    let document = serde_json::to_value(&effect).expect("serialize the node");
    let restored: EffectNode = serde_json::from_value(document).expect("reopen the authored node");
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("the reopened light leak should compile");
    let parameters = crate::LightLeakParameters {
        intensity: 80.0,
        colour: [0.25, 0.5, 0.75],
        angle_degrees: 90.0,
        position: [0.25, 0.75],
        speed: 3.0,
        blend: crate::LightLeakBlend::Add,
        flicker: 40.0,
    };
    assert_eq!(
        light_leak_op(&graph),
        Some(crate::LightLeakGrade::new(parameters).expect("the authored values are in range"))
    );
}

#[test]
fn light_leak_invalid_intensity_is_an_author_error() {
    let effect = instantiate_effect_node(EffectType::LightLeak)
        .expect("the light leak effect should instantiate");
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(
        &mut document,
        "light_leak.intensity",
        serde_json::json!({"Float": 200.0}),
    );
    let tampered: EffectNode = serde_json::from_value(document).expect("reopen the tampered node");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("an intensity past the authored range must not reach a graph");
    assert!(matches!(
        error,
        EffectGraphBuildError::InvalidAuthorState {
            effect_id: reported,
            ..
        } if reported == effect_id
    ));
    let reason = format!("{error:?}");
    assert!(
        reason.contains("light_leak.intensity"),
        "the persisted value contract names the parameter: {reason}"
    );
}

fn color_difference_key_op(graph: &EffectRenderGraph) -> Option<crate::ColorDifferenceKeyGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::ColorDifferenceKey { grade },
            ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::ColorDifferenceKey { grade },
            ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_color_difference_key(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::ColorDifferenceKey)
        .expect("the colour difference key should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::ColorDifferenceKey.property_path(parameter),
                value: value.clone(),
            })
            .expect("the colour difference key parameter should be assignable");
    }
    effect
}

#[test]
fn color_difference_key_defaults_match_the_dump() {
    let effect_type = EffectType::ColorDifferenceKey;
    let properties = default_properties_for(effect_type.clone());
    let expected = [
        ("key_colour", "主色"),
        ("accuracy", "颜色匹配准确度"),
        ("black_a", "黑色区域的 A 部分"),
        ("white_a", "白色区域的 A 部分"),
        ("gamma_a", "A 部分的灰度系数"),
        ("black_outside_a", "黑色区域外的 A 部分"),
        ("white_outside_a", "白色区域外的 A 部分"),
        ("black_b", "黑色的部分 B"),
        ("white_b", "白色区域中的 B 部分"),
        ("gamma_b", "B 部分的灰度系数"),
        ("black_outside_b", "黑色区域外的 B 部分"),
        ("white_outside_b", "白色区域外的 B 部分"),
        ("black_mask", "黑色遮罩"),
        ("white_mask", "白色遮罩"),
        ("mask_gamma", "遮罩灰度系数"),
    ];
    assert_eq!(properties.iter().count(), expected.len());
    for (order, (parameter, name)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("颜色差值键")
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }
    assert_eq!(
        effect_type.property_namespace(),
        "color_difference_key",
        "the namespace is the FTL key stem"
    );
    assert_eq!(effect_type.category_path(), vec!["抠像"]);

    let key_colour = properties
        .property(&effect_type.property_path("key_colour"))
        .expect("the key colour is defined");
    assert_eq!(
        key_colour.evaluate(tt(0)),
        PropertyValue::Color(mondrian_core::Color {
            r: crate::COLOR_DIFFERENCE_KEY_DEFAULT_KEY_COLOUR[0],
            g: crate::COLOR_DIFFERENCE_KEY_DEFAULT_KEY_COLOUR[1],
            b: crate::COLOR_DIFFERENCE_KEY_DEFAULT_KEY_COLOUR[2],
            a: 1.0,
        })
    );

    let defaults = [
        (
            "accuracy",
            crate::COLOR_DIFFERENCE_KEY_DEFAULT_ACCURACY,
            crate::COLOR_DIFFERENCE_KEY_MIN_ACCURACY as f64,
            crate::COLOR_DIFFERENCE_KEY_MAX_ACCURACY as f64,
        ),
        (
            "black_a",
            crate::COLOR_DIFFERENCE_KEY_DEFAULT_BLACK,
            0.0,
            1.0,
        ),
        (
            "white_a",
            crate::COLOR_DIFFERENCE_KEY_DEFAULT_WHITE,
            0.0,
            1.0,
        ),
        (
            "gamma_a",
            crate::COLOR_DIFFERENCE_KEY_DEFAULT_GAMMA,
            crate::COLOR_DIFFERENCE_KEY_MIN_GAMMA as f64,
            crate::COLOR_DIFFERENCE_KEY_MAX_GAMMA as f64,
        ),
        (
            "black_outside_a",
            crate::COLOR_DIFFERENCE_KEY_DEFAULT_BLACK,
            0.0,
            1.0,
        ),
        (
            "white_outside_a",
            crate::COLOR_DIFFERENCE_KEY_DEFAULT_WHITE,
            0.0,
            1.0,
        ),
    ];
    for (parameter, default, min, max) in defaults {
        let path = effect_type.property_path(parameter);
        let property = properties.property(&path).expect("the parameter is defined");
        assert_eq!(property.evaluate(tt(0)), PropertyValue::Float(default));
        let numeric = property
            .descriptor
            .schema
            .numeric
            .as_ref()
            .expect("every numeric parameter declares a range");
        let contract = numeric.first().expect("one numeric contract per parameter");
        assert_eq!(contract.hard_range.min, min, "{parameter} minimum");
        assert_eq!(contract.hard_range.max, max, "{parameter} maximum");
    }

    // The second partial matte opens wide so the documented defaults key on
    // the A matte alone; narrowing B is an explicit trim of the result.
    let open = ["black_b", "white_b", "black_outside_b", "white_outside_b"];
    for parameter in open {
        let path = effect_type.property_path(parameter);
        let property = properties.property(&path).expect("the parameter is defined");
        assert_eq!(property.evaluate(tt(0)), PropertyValue::Float(1.0));
    }
    let masks = [
        ("black_mask", crate::COLOR_DIFFERENCE_KEY_DEFAULT_BLACK_MASK),
        ("white_mask", crate::COLOR_DIFFERENCE_KEY_DEFAULT_WHITE_MASK),
        ("mask_gamma", crate::COLOR_DIFFERENCE_KEY_DEFAULT_GAMMA),
    ];
    for (parameter, default) in masks {
        let path = effect_type.property_path(parameter);
        let property = properties.property(&path).expect("the parameter is defined");
        assert_eq!(property.evaluate(tt(0)), PropertyValue::Float(default));
    }

    let documented = crate::ColorDifferenceKeyGrade::documented_defaults();
    assert_eq!(
        documented.parameters().accuracy,
        crate::COLOR_DIFFERENCE_KEY_DEFAULT_ACCURACY
    );
    assert_eq!(documented.parameters().black_b, 1.0);
    assert_eq!(documented.parameters().mask_gamma, 1.0);
}

#[test]
fn color_difference_key_defaults_build_one_point_op_without_scratch() {
    let effect = instantiate_effect_node(EffectType::ColorDifferenceKey)
        .expect("the colour difference key should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default colour difference key should compile");
    let grade = color_difference_key_op(&graph).expect("the default parameters key the frame");
    assert_eq!(grade, crate::ColorDifferenceKeyGrade::documented_defaults());
    assert_eq!(
        graph.nodes.len(),
        2,
        "the source plus exactly one colour difference key node"
    );
    let op = EffectRenderOp::ColorDifferenceKey { grade };
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        0,
        "the matte is derived from the pixel's own colour"
    );
    assert_eq!(op.estimated_cost(), 1);
    assert!(
        crate::spatial_pass_for(&op).is_none(),
        "the colour difference key is a fused point operation, not a spatial pass"
    );
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        133
    );
}

#[test]
fn color_difference_key_parameters_round_trip() {
    let effect = author_color_difference_key(&[
        (
            "key_colour",
            PropertyValue::Color(mondrian_core::Color { r: 0.1, g: 0.8, b: 0.2, a: 1.0 }),
        ),
        ("accuracy", PropertyValue::Float(1.5)),
        ("black_a", PropertyValue::Float(0.1)),
        ("white_a", PropertyValue::Float(0.7)),
        ("gamma_a", PropertyValue::Float(2.0)),
        ("black_mask", PropertyValue::Float(0.25)),
        ("white_mask", PropertyValue::Float(0.75)),
        ("mask_gamma", PropertyValue::Float(3.0)),
    ]);
    let document = serde_json::to_value(&effect).expect("serialize the node");
    let restored: EffectNode = serde_json::from_value(document).expect("reopen the authored node");
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("the reopened colour difference key should compile");
    let parameters = crate::ColorDifferenceKeyParameters {
        key_colour: [0.1, 0.8, 0.2],
        accuracy: 1.5,
        black_a: 0.1,
        white_a: 0.7,
        gamma_a: 2.0,
        black_mask: 0.25,
        white_mask: 0.75,
        mask_gamma: 3.0,
        ..crate::ColorDifferenceKeyParameters::default()
    };
    assert_eq!(
        color_difference_key_op(&graph),
        Some(
            crate::ColorDifferenceKeyGrade::new(parameters)
                .expect("the authored values are in range")
        )
    );
}

#[test]
fn color_difference_key_invalid_gamma_is_an_author_error() {
    let effect = instantiate_effect_node(EffectType::ColorDifferenceKey)
        .expect("the colour difference key should instantiate");
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(
        &mut document,
        "color_difference_key.gamma_a",
        serde_json::json!({"Float": 11.0}),
    );
    let tampered: EffectNode = serde_json::from_value(document).expect("reopen the tampered node");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("a gamma past the authored range must not reach a graph");
    assert!(matches!(
        error,
        EffectGraphBuildError::InvalidAuthorState {
            effect_id: reported,
            ..
        } if reported == effect_id
    ));
    let reason = format!("{error:?}");
    assert!(
        reason.contains("color_difference_key.gamma_a"),
        "the persisted value contract names the parameter: {reason}"
    );
}

fn cineon_converter_op(graph: &EffectRenderGraph) -> Option<crate::CineonConverterGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::CineonConverter { grade }, ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::CineonConverter { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_cineon_converter(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::CineonConverter)
        .expect("the Cineon converter should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::CineonConverter.property_path(parameter),
                value: value.clone(),
            })
            .expect("the Cineon converter parameter should be assignable");
    }
    effect
}

#[test]
fn cineon_converter_defaults_match_the_dump() {
    let effect_type = EffectType::CineonConverter;
    let properties = default_properties_for(effect_type.clone());
    let expected = [
        ("conversion", "转换类型"),
        ("black_point", "10 位黑场"),
        ("internal_black", "内部黑场"),
        ("white_point", "10 位白场"),
        ("internal_white", "内部白场"),
        ("gamma", "灰度系数"),
        ("highlight", "高光滤除"),
    ];
    assert_eq!(properties.iter().count(), expected.len());
    for (order, (parameter, name)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("对数转换")
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }
    assert_eq!(
        effect_type.property_namespace(),
        "cineon_converter",
        "the namespace is the FTL key stem"
    );
    assert_eq!(effect_type.category_path(), vec!["颜色"]);

    let conversion = properties
        .property(&effect_type.property_path("conversion"))
        .expect("the conversion menu is defined");
    assert_eq!(
        conversion.evaluate(tt(0)),
        PropertyValue::Enum("log_to_linear".to_owned())
    );
    let options = &conversion.descriptor.schema.enum_options;
    assert_eq!(options.len(), 3);
    assert_eq!(options[0].key, "log_to_linear");
    assert_eq!(options[1].key, "linear_to_log");
    assert_eq!(options[2].key, "linear_to_linear");
    assert_eq!(
        options[1].message_id,
        "builtin.cineon_converter.conversion.linear_to_log"
    );

    let numeric = [
        ("black_point", 95.0),
        ("internal_black", 0.0),
        ("white_point", 685.0),
        ("internal_white", 1.0),
        ("gamma", 1.7),
        ("highlight", 20.0),
    ];
    for (parameter, default) in numeric {
        let path = effect_type.property_path(parameter);
        let property = properties.property(&path).expect("the parameter is defined");
        let evaluated = match property.evaluate(tt(0)) {
            PropertyValue::Float(value) => value,
            PropertyValue::Int(value) => value as f32,
            other => panic!("{parameter} evaluated to {other:?}"),
        };
        assert!((evaluated - default).abs() < 1.0e-6, "{parameter}");
    }
}

#[test]
fn cineon_converter_defaults_build_one_point_op_without_scratch() {
    let effect = instantiate_effect_node(EffectType::CineonConverter)
        .expect("the Cineon converter should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default Cineon converter should compile");
    let grade = cineon_converter_op(&graph).expect("the defaults always convert");
    assert_eq!(grade, crate::CineonConverterGrade::documented_defaults());
    assert_eq!(
        graph.nodes.len(),
        2,
        "the source plus exactly one Cineon converter node"
    );
    let op = EffectRenderOp::CineonConverter { grade };
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        0,
        "the converter remaps each pixel in place"
    );
    assert_eq!(op.estimated_cost(), 1);
    assert!(
        crate::spatial_pass_for(&op).is_none(),
        "the Cineon converter is a fused point operation, not a spatial pass"
    );
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        134
    );
}

#[test]
fn cineon_converter_identity_authoring_appends_no_node() {
    let effect = author_cineon_converter(&[
        ("black_point", PropertyValue::Int(0)),
        ("white_point", PropertyValue::Int(1023)),
        ("gamma", PropertyValue::Float(1.0)),
        ("highlight", PropertyValue::Float(0.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("an identity converter should compile");
    assert!(cineon_converter_op(&graph).is_none());
    assert_eq!(graph.nodes.len(), 1, "only the source node remains");
}

#[test]
fn cineon_converter_parameters_round_trip() {
    let effect = author_cineon_converter(&[
        (
            "conversion",
            PropertyValue::Enum("linear_to_log".to_owned()),
        ),
        ("black_point", PropertyValue::Int(120)),
        ("internal_black", PropertyValue::Float(0.05)),
        ("white_point", PropertyValue::Int(940)),
        ("internal_white", PropertyValue::Float(0.9)),
        ("gamma", PropertyValue::Float(2.2)),
        ("highlight", PropertyValue::Float(60.0)),
    ]);
    let document = serde_json::to_value(&effect).expect("serialize the node");
    let restored: EffectNode = serde_json::from_value(document).expect("reopen the authored node");
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("the reopened Cineon converter should compile");
    let parameters = crate::CineonConverterParameters {
        conversion: crate::CineonConversion::LinearToLog,
        black_point: 120.0,
        internal_black: 0.05,
        white_point: 940.0,
        internal_white: 0.9,
        gamma: 2.2,
        highlight: 60.0,
    };
    assert_eq!(
        cineon_converter_op(&graph),
        Some(
            crate::CineonConverterGrade::new(parameters).expect("the authored values are in range")
        )
    );
}

#[test]
fn cineon_converter_invalid_gamma_is_an_author_error() {
    let effect = instantiate_effect_node(EffectType::CineonConverter)
        .expect("the Cineon converter should instantiate");
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(
        &mut document,
        "cineon_converter.gamma",
        serde_json::json!({"Float": 9.0}),
    );
    let tampered: EffectNode = serde_json::from_value(document).expect("reopen the tampered node");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("a gamma past the authored range must not reach a graph");
    assert!(matches!(
        error,
        EffectGraphBuildError::InvalidAuthorState {
            effect_id: reported,
            ..
        } if reported == effect_id
    ));
    let reason = format!("{error:?}");
    assert!(
        reason.contains("cineon_converter.gamma"),
        "the persisted value contract names the parameter: {reason}"
    );
}

#[test]
fn cineon_converter_unknown_menu_key_is_an_author_error() {
    let effect = instantiate_effect_node(EffectType::CineonConverter)
        .expect("the Cineon converter should instantiate");
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(
        &mut document,
        "cineon_converter.conversion",
        serde_json::json!({"Enum": "log_to_video"}),
    );
    let tampered: EffectNode = serde_json::from_value(document).expect("reopen the tampered node");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("an unknown menu key must not reach a graph");
    let reason = format!("{error:?}");
    assert!(
        reason.contains("log_to_video"),
        "the error names the rejected menu key: {reason}"
    );
}

fn star_burst_op(graph: &EffectRenderGraph) -> Option<crate::StarBurstGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::StarBurst { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::StarBurst { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_star_burst(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::StarBurst)
        .expect("the star burst effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::StarBurst.property_path(parameter),
                value: value.clone(),
            })
            .expect("the star burst parameter should be assignable");
    }
    effect
}

#[test]
fn star_burst_defaults_match_the_dump() {
    let effect_type = EffectType::StarBurst;
    let properties = default_properties_for(effect_type.clone());
    let expected = [
        ("grid_spacing", "网格间距"),
        ("size", "尺寸"),
        ("shading", "明暗"),
        ("scatter", "散布"),
        ("speed", "速度"),
        ("phase", "相位"),
        ("blend", "与原图像混合"),
    ];
    assert_eq!(properties.iter().count(), expected.len());
    for (order, (parameter, name)) in expected.iter().enumerate() {
        let property = properties
            .property(&effect_type.property_path(parameter))
            .expect("the parameter is defined");
        assert_eq!(property.descriptor.display_name, *name, "{parameter}");
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("星空")
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }
    assert_eq!(
        effect_type.property_namespace(),
        "star_burst",
        "the namespace is the FTL key stem"
    );
    assert_eq!(effect_type.category_path(), vec!["生成器"]);

    let numeric = [
        ("grid_spacing", 4.0),
        ("size", 100.0),
        ("shading", 0.0),
        ("scatter", 100.0),
        ("speed", 1.0),
        ("phase", 0.0),
        ("blend", 0.0),
    ];
    for (parameter, default) in numeric {
        let property = properties
            .property(&effect_type.property_path(parameter))
            .expect("the parameter is defined");
        let evaluated = match property.evaluate(tt(0)) {
            PropertyValue::Float(value) => value,
            PropertyValue::Int(value) => value as f32,
            other => panic!("{parameter} evaluated to {other:?}"),
        };
        assert!((evaluated - default).abs() < 1.0e-6, "{parameter}");
    }
}

#[test]
fn star_burst_defaults_leave_the_frame_alone() {
    let effect = instantiate_effect_node(EffectType::StarBurst)
        .expect("the star burst effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default star burst should compile");
    assert!(
        star_burst_op(&graph).is_none(),
        "a blend of zero leaves the source untouched"
    );
    assert_eq!(graph.nodes.len(), 1, "only the source node remains");
}

#[test]
fn star_burst_authored_blend_builds_one_point_op() {
    let effect = author_star_burst(&[
        ("blend", PropertyValue::Float(0.5)),
        ("grid_spacing", PropertyValue::Float(8.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("a blended star field should compile");
    let grade = star_burst_op(&graph).expect("the star field is not the identity");
    assert_eq!(
        grade,
        crate::StarBurstGrade::new(crate::StarBurstParameters {
            grid_spacing: 8.0,
            blend: 0.5,
            ..crate::StarBurstParameters::default()
        })
        .expect("the authored values are in range")
    );
    assert_eq!(graph.nodes.len(), 2, "the source plus one star node");
    let op = EffectRenderOp::StarBurst { grade };
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        0,
        "the star field decides each pixel in place"
    );
    assert_eq!(op.estimated_cost(), 2);
    assert!(
        crate::spatial_pass_for(&op).is_none(),
        "the star field is a fused point operation, not a spatial pass"
    );
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        136
    );
}

#[test]
fn star_burst_parameters_round_trip() {
    let effect = author_star_burst(&[
        ("grid_spacing", PropertyValue::Float(12.0)),
        ("size", PropertyValue::Float(240.0)),
        ("shading", PropertyValue::Float(-40.0)),
        ("scatter", PropertyValue::Float(250.0)),
        ("speed", PropertyValue::Float(-2.5)),
        ("phase", PropertyValue::Float(3.25)),
        ("blend", PropertyValue::Float(0.75)),
    ]);
    let document = serde_json::to_value(&effect).expect("serialize the node");
    let restored: EffectNode = serde_json::from_value(document).expect("reopen the authored node");
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("the reopened star burst should compile");
    let parameters = crate::StarBurstParameters {
        grid_spacing: 12.0,
        size: 240.0,
        shading: -40.0,
        scatter: 250.0,
        speed: -2.5,
        phase: 3.25,
        blend: 0.75,
    };
    assert_eq!(
        star_burst_op(&graph),
        Some(crate::StarBurstGrade::new(parameters).expect("the authored values are in range"))
    );
}

#[test]
fn star_burst_invalid_grid_spacing_is_an_author_error() {
    let effect = instantiate_effect_node(EffectType::StarBurst)
        .expect("the star burst effect should instantiate");
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(
        &mut document,
        "star_burst.grid_spacing",
        serde_json::json!({"Float": 0.5}),
    );
    let tampered: EffectNode = serde_json::from_value(document).expect("reopen the tampered node");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("an out of range grid spacing should fail");
    match error {
        EffectGraphBuildError::InvalidAuthorState { effect_key, effect_id: failed, reason } => {
            assert_eq!(effect_key, "builtin.star_burst");
            assert_eq!(failed, effect_id);
            assert!(reason.contains("star_burst.grid_spacing"), "{reason}");
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn star_burst_non_numeric_parameter_is_rejected_by_the_contract() {
    let effect = instantiate_effect_node(EffectType::StarBurst)
        .expect("the star burst effect should instantiate");
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(
        &mut document,
        "star_burst.size",
        serde_json::json!({"Bool": true}),
    );
    let tampered: EffectNode = serde_json::from_value(document).expect("reopen the tampered node");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("a boolean size should fail");
    // The property contract runs before the builder, so the boolean is
    // coerced to one and rejected for lying outside the documented range.
    let message = error.to_string();
    assert!(message.contains("star_burst.size"), "{message}");
    assert!(message.contains("parameter_value_contract"), "{message}");
}

fn color_space_transform_op(graph: &EffectRenderGraph) -> Option<crate::ColorSpaceTransformGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::ColorSpaceTransform { grade },
            ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::ColorSpaceTransform { grade },
            ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_color_space_transform(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::ColorSpaceTransform)
        .expect("the colour space transform should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::ColorSpaceTransform.property_path(parameter),
                value: value.clone(),
            })
            .expect("the colour space parameter should be assignable");
    }
    effect
}

#[test]
fn color_space_transform_defaults_match_the_dump() {
    let effect_type = EffectType::ColorSpaceTransform;
    let properties = default_properties_for(effect_type.clone());
    let expected = [
        ("input_color_space", "输入色彩空间"),
        ("input_gamma", "输入伽马"),
        ("output_color_space", "输出色彩空间"),
        ("output_gamma", "输出伽马"),
        ("tone_mapping_method", "色调映射方式"),
        ("gamut_mapping_method", "色域映射方式"),
        ("color_space_transform", "色彩空间转换"),
        ("swap", "交换"),
        ("tone_mapping", "色调映射"),
        ("use_custom_max_input", "使用自定义最大输入"),
        ("max_input_nits", "最大输入（尼特）"),
        ("use_custom_max_output", "使用自定义最大输出"),
        ("max_output_nits", "最大输出（尼特）"),
        ("adaptation", "适配"),
        ("saturation_rolloff_start", "饱和度过渡开始（尼特）"),
        ("saturation_rolloff_limit", "饱和度过渡限制（尼特）"),
        ("gamut_mapping", "色域映射"),
        ("saturation_knee", "饱和度拐点"),
        ("saturation_max", "饱和度最大值"),
        ("advanced", "高级"),
        ("use_hdr_standard_conversions", "使用 HDR 标准转换"),
        ("use_hdr_diffuse_white", "使用 HDR 203 尼特漫反射白"),
        ("apply_forward_ootf", "应用正向OOTF"),
        ("apply_inverse_ootf", "应用反向OOTF"),
        ("use_white_point_adaptation", "使用白点自适应"),
    ];
    assert_eq!(properties.iter().count(), expected.len());
    for (order, (parameter, name)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("色彩空间转换")
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }
    assert_eq!(
        effect_type.property_namespace(),
        "color_space_transform",
        "the namespace is the FTL key stem"
    );
    assert_eq!(effect_type.category_path(), vec!["颜色"]);

    let menus = [
        ("input_color_space", "rec709", 7),
        ("input_gamma", "linear", 6),
        ("output_color_space", "rec709", 7),
        ("output_gamma", "linear", 6),
        ("tone_mapping_method", "none", 4),
        ("gamut_mapping_method", "none", 3),
    ];
    for (parameter, default, count) in menus {
        let property = properties
            .property(&effect_type.property_path(parameter))
            .expect("the menu is defined");
        assert_eq!(
            property.evaluate(tt(0)),
            PropertyValue::Enum(default.to_owned()),
            "{parameter}"
        );
        let options = &property.descriptor.schema.enum_options;
        assert_eq!(options.len(), count, "{parameter}");
        for option in options {
            assert_eq!(
                option.message_id,
                format!("builtin.color_space_transform.{parameter}.{}", option.key)
            );
        }
    }

    let numeric = [
        ("color_space_transform", 1.0),
        ("swap", 0.0),
        ("tone_mapping", 1.0),
        ("use_custom_max_input", 0.0),
        ("max_input_nits", 100.0),
        ("use_custom_max_output", 0.0),
        ("max_output_nits", 100.0),
        ("adaptation", 9.0),
        ("saturation_rolloff_start", 100.0),
        ("saturation_rolloff_limit", 10000.0),
        ("gamut_mapping", 1.0),
        ("saturation_knee", 0.9),
        ("saturation_max", 1.0),
        ("advanced", 1.0),
        ("use_hdr_standard_conversions", 1.0),
        ("use_hdr_diffuse_white", 1.0),
        ("apply_forward_ootf", 0.0),
        ("apply_inverse_ootf", 0.0),
        ("use_white_point_adaptation", 1.0),
    ];
    for (parameter, default) in numeric {
        let property = properties
            .property(&effect_type.property_path(parameter))
            .expect("the parameter is defined");
        let evaluated = match property.evaluate(tt(0)) {
            PropertyValue::Float(value) => value,
            PropertyValue::Int(value) => value as f32,
            other => panic!("{parameter} evaluated to {other:?}"),
        };
        assert!((evaluated - default).abs() < 1.0e-6, "{parameter}");
    }
}

#[test]
fn color_space_transform_defaults_leave_the_frame_alone() {
    let effect = instantiate_effect_node(EffectType::ColorSpaceTransform)
        .expect("the colour space transform should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the identity transform should compile");
    assert!(
        color_space_transform_op(&graph).is_none(),
        "the documented defaults are the identity"
    );
}

#[test]
fn color_space_transform_authored_primaries_build_one_point_op() {
    let effect = author_color_space_transform(&[(
        "input_color_space",
        PropertyValue::Enum("p3d65".to_owned()),
    )]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("a primaries conversion should compile");
    let grade = color_space_transform_op(&graph).expect("the transform is not the identity");
    assert_eq!(
        grade,
        crate::ColorSpaceTransformGrade::new(crate::ColorSpaceTransformParameters {
            input_color_space: crate::ColorSpaceTransformSpace::P3D65,
            ..crate::ColorSpaceTransformParameters::default()
        })
        .expect("the authored values are in range")
    );
    assert_eq!(graph.nodes.len(), 2, "the source plus one transform node");
    let op = EffectRenderOp::ColorSpaceTransform { grade };
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        0,
        "the transform decides each pixel in place"
    );
    assert_eq!(op.estimated_cost(), 4);
    assert!(
        crate::spatial_pass_for(&op).is_none(),
        "the transform is a fused point operation, not a spatial pass"
    );
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        137
    );
}

#[test]
fn color_space_transform_parameters_round_trip() {
    let effect = author_color_space_transform(&[
        (
            "input_color_space",
            PropertyValue::Enum("aces_ap1".to_owned()),
        ),
        ("input_gamma", PropertyValue::Enum("srgb".to_owned())),
        (
            "output_color_space",
            PropertyValue::Enum("p3d65".to_owned()),
        ),
        ("output_gamma", PropertyValue::Enum("gamma_2_2".to_owned())),
        (
            "tone_mapping_method",
            PropertyValue::Enum("hable".to_owned()),
        ),
        (
            "gamut_mapping_method",
            PropertyValue::Enum("clip".to_owned()),
        ),
        ("swap", PropertyValue::Float(1.0)),
        ("max_input_nits", PropertyValue::Float(400.0)),
        ("use_custom_max_input", PropertyValue::Float(1.0)),
        ("saturation_knee", PropertyValue::Float(0.45)),
        ("apply_inverse_ootf", PropertyValue::Float(1.0)),
    ]);
    let document = serde_json::to_value(&effect).expect("serialize the node");
    let restored: EffectNode = serde_json::from_value(document).expect("reopen the authored node");
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("the reopened transform should compile");
    let parameters = crate::ColorSpaceTransformParameters {
        input_color_space: crate::ColorSpaceTransformSpace::AcesAp1,
        input_gamma: crate::ColorSpaceTransformGamma::Srgb,
        output_color_space: crate::ColorSpaceTransformSpace::P3D65,
        output_gamma: crate::ColorSpaceTransformGamma::Gamma22,
        tone_mapping_method: crate::ColorSpaceTransformToneMapping::Hable,
        gamut_mapping_method: crate::ColorSpaceTransformGamutMapping::Clip,
        swap: 1.0,
        max_input_nits: 400.0,
        use_custom_max_input: 1.0,
        saturation_knee: 0.45,
        apply_inverse_ootf: 1.0,
        ..crate::ColorSpaceTransformParameters::default()
    };
    assert_eq!(
        color_space_transform_op(&graph),
        Some(
            crate::ColorSpaceTransformGrade::new(parameters)
                .expect("the authored values are in range")
        )
    );
}

#[test]
fn color_space_transform_invalid_nits_is_an_author_error() {
    let effect = instantiate_effect_node(EffectType::ColorSpaceTransform)
        .expect("the colour space transform should instantiate");
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(
        &mut document,
        "color_space_transform.max_input_nits",
        serde_json::json!(0.5),
    );
    let result: Result<EffectNode, _> = serde_json::from_value(document);
    if let Ok(effect) = result {
        let error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect_err("a dimmer than one nit input should fail");
        match error {
            EffectGraphBuildError::InvalidAuthorState { effect_key, reason, .. } => {
                assert_eq!(effect_key, "builtin.color_space_transform");
                assert!(
                    reason.contains("color_space_transform.max_input_nits"),
                    "{reason}"
                );
            }
            other => panic!("unexpected error {other:?} for {effect_id}"),
        }
    }
}

#[test]
fn color_space_transform_unknown_menu_key_is_an_author_error() {
    let mut effect = instantiate_effect_node(EffectType::ColorSpaceTransform)
        .expect("the colour space transform should instantiate");
    // The property contract rejects a key the schema never declared, so the
    // mutation itself fails closed before the graph builder runs.
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::ColorSpaceTransform.property_path("input_color_space"),
            value: PropertyValue::Enum("rec2100".to_owned()),
        })
        .expect_err("an unknown menu key should fail");
    let message = error.to_string();
    assert!(message.contains("rec2100"), "{message}");
    assert!(message.contains("parameter_value_contract"), "{message}");
}

fn aces_transform_op(graph: &EffectRenderGraph) -> Option<crate::AcesTransformGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::AcesTransform { grade }, ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::AcesTransform { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_aces_transform(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::AcesTransform)
        .expect("the ACES transform should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::AcesTransform.property_path(parameter),
                value: value.clone(),
            })
            .expect("the ACES parameter should be assignable");
    }
    effect
}

#[test]
fn aces_transform_identity_builds_no_node() {
    let effect = author_aces_transform(&[("aces_transform", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the switched-off transform should compile");
    assert!(
        aces_transform_op(&graph).is_none(),
        "the master switch off is the identity"
    );
}

#[test]
fn aces_transform_defaults_build_one_point_op() {
    let effect = instantiate_effect_node(EffectType::AcesTransform)
        .expect("the ACES transform should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the documented defaults should compile");
    let grade = aces_transform_op(&graph).expect("the defaults are not the identity");
    assert_eq!(grade, crate::AcesTransformGrade::documented_defaults());
    assert_eq!(graph.nodes.len(), 2, "the source plus one transform node");
    let op = EffectRenderOp::AcesTransform { grade };
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        0,
        "the transform decides each pixel in place"
    );
    assert_eq!(op.estimated_cost(), 5);
    assert!(
        crate::spatial_pass_for(&op).is_none(),
        "the transform is a fused point operation, not a spatial pass"
    );
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        138
    );

    use std::hash::Hasher;
    let mut default_hasher = std::collections::hash_map::DefaultHasher::new();
    op.hash_signature(&mut default_hasher);
    let mut authored_hasher = std::collections::hash_map::DefaultHasher::new();
    EffectRenderOp::AcesTransform {
        grade: crate::AcesTransformGrade::new(crate::AcesTransformParameters::default())
            .expect("the authored values are in range"),
    }
    .hash_signature(&mut authored_hasher);
    assert_eq!(
        default_hasher.finish(),
        authored_hasher.finish(),
        "the default node hashes like the authored parameters"
    );
}

#[test]
fn aces_transform_menu_keys_round_trip_through_the_schema() {
    let effect_type = EffectType::AcesTransform;
    let properties = default_properties_for(effect_type.clone());
    let menus: [(&str, &str, &[&str]); 5] = [
        (
            "aces_version",
            "aces_2_0",
            &["aces_1_0", "aces_1_1", "aces_2_0"],
        ),
        (
            "input_transform",
            "none",
            &["none", "srgb", "rec709", "acescc", "acescct"],
        ),
        (
            "exposure_index",
            "800",
            &["100", "200", "400", "800", "1600", "3200"],
        ),
        (
            "output_transform",
            "rec709",
            &["rec709", "srgb", "p3d65", "rec2020"],
        ),
        ("gamut_compress_type", "none", &["none", "aces", "clip"]),
    ];
    for (parameter, default, keys) in menus {
        let property = properties
            .property(&effect_type.property_path(parameter))
            .expect("the menu is defined");
        assert_eq!(
            property.evaluate(tt(0)),
            PropertyValue::Enum(default.to_owned()),
            "{parameter}"
        );
        let options = &property.descriptor.schema.enum_options;
        assert_eq!(options.len(), keys.len(), "{parameter}");
        for (option, key) in options.iter().zip(keys) {
            assert_eq!(option.key, *key, "{parameter}");
            assert_eq!(
                option.message_id,
                format!("builtin.aces_transform.{parameter}.{key}")
            );
        }
    }

    use crate::{
        AcesExposureIndex, AcesGamutCompression, AcesInputTransform, AcesOutputTransform,
        AcesVersion,
    };
    for (key, version) in [
        ("aces_1_0", AcesVersion::Aces10),
        ("aces_1_1", AcesVersion::Aces11),
        ("aces_2_0", AcesVersion::Aces20),
    ] {
        assert_eq!(AcesVersion::from_key(key), Some(version));
        assert_eq!(version.as_key(), key);
    }
    for (key, transform) in [
        ("none", AcesInputTransform::None),
        ("srgb", AcesInputTransform::Srgb),
        ("rec709", AcesInputTransform::Rec709),
        ("acescc", AcesInputTransform::Acescc),
        ("acescct", AcesInputTransform::Acescct),
    ] {
        assert_eq!(AcesInputTransform::from_key(key), Some(transform));
        assert_eq!(transform.as_key(), key);
    }
    for (key, index) in [
        ("100", AcesExposureIndex::E100),
        ("200", AcesExposureIndex::E200),
        ("400", AcesExposureIndex::E400),
        ("800", AcesExposureIndex::E800),
        ("1600", AcesExposureIndex::E1600),
        ("3200", AcesExposureIndex::E3200),
    ] {
        assert_eq!(AcesExposureIndex::from_key(key), Some(index));
        assert_eq!(index.as_key(), key);
    }
    for (key, transform) in [
        ("rec709", AcesOutputTransform::Rec709),
        ("srgb", AcesOutputTransform::Srgb),
        ("p3d65", AcesOutputTransform::P3D65),
        ("rec2020", AcesOutputTransform::Rec2020),
    ] {
        assert_eq!(AcesOutputTransform::from_key(key), Some(transform));
        assert_eq!(transform.as_key(), key);
    }
    for (key, compression) in [
        ("none", AcesGamutCompression::None),
        ("aces", AcesGamutCompression::Aces),
        ("clip", AcesGamutCompression::Clip),
    ] {
        assert_eq!(AcesGamutCompression::from_key(key), Some(compression));
        assert_eq!(compression.as_key(), key);
    }
}

#[test]
fn aces_transform_contract_admits_both_modes() {
    use crate::EffectExecutionModes;

    let kind = EffectType::AcesTransform;
    let contract = effect_definition(&kind).unwrap().execution_contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
    assert_eq!(contract.roi_propagation, EffectRoiPropagation::PixelLocal);
}

#[test]
fn aces_transform_out_of_range_parameter_is_an_author_error() {
    let mut effect = instantiate_effect_node(EffectType::AcesTransform)
        .expect("the ACES transform should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::AcesTransform.property_path("aces_transform"),
            value: PropertyValue::Float(2.0),
        })
        .expect_err("the master switch above one should fail");
    let message = error.to_string();
    assert!(
        message.contains("aces_transform.aces_transform"),
        "{message}"
    );
    assert!(message.contains("parameter_value_contract"), "{message}");

    // A value the property contract cannot see because it is authored
    // through the serialized document is rejected by the kernel instead.
    let effect = instantiate_effect_node(EffectType::AcesTransform)
        .expect("the ACES transform should instantiate");
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(
        &mut document,
        "aces_transform.rolloff",
        serde_json::json!(11.0),
    );
    let result: Result<EffectNode, _> = serde_json::from_value(document);
    if let Ok(effect) = result {
        let error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect_err("a roll-off above ten should fail");
        match error {
            EffectGraphBuildError::InvalidAuthorState { effect_key, reason, .. } => {
                assert_eq!(effect_key, "builtin.aces_transform");
                assert!(reason.contains("rolloff"), "{reason}");
            }
            other => panic!("unexpected error {other:?} for {effect_id}"),
        }
    }
}

#[test]
fn aces_transform_point_lowering_exposes_the_four_control_cells() {
    let effect = author_aces_transform(&[
        ("exposure_index", PropertyValue::Enum("1600".to_owned())),
        ("output_transform", PropertyValue::Enum("p3d65".to_owned())),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored transform should compile");
    let grade = aces_transform_op(&graph).expect("the authored transform is not the identity");
    let op = EffectRenderOp::AcesTransform { grade };
    let node_id = graph.nodes[1].id;
    let lowered =
        crate::gpu_plan::lower_point_op(node_id, &op).expect("the transform is point-lowerable");
    match lowered {
        crate::gpu_plan::EffectGpuPointOp::AcesTransform { grade: lowered } => {
            let cells = lowered.gpu_controls();
            assert_eq!(
                cells,
                grade.gpu_controls(),
                "the lowered grade is carried whole"
            );
            assert_eq!(cells.0[0], 1.0, "the master switch");
            assert_eq!(cells.1[1], 15.0, "the output mid grey");
            assert_eq!(
                (cells.0.len(), cells.1.len(), cells.2.len(), cells.3.len()),
                (4, 4, 4, 4),
                "the point pass reads four four-component cells"
            );
        }
        other => panic!("unexpected lowered point op {other:?}"),
    }
}

fn light_sweep_op(graph: &EffectRenderGraph) -> Option<crate::LightSweepGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::LightSweep { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::LightSweep { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_light_sweep(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::LightSweep)
        .expect("the light sweep should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::LightSweep.property_path(parameter),
                value: value.clone(),
            })
            .expect("the light sweep parameter should be assignable");
    }
    effect
}

#[test]
fn light_sweep_identity_builds_no_node() {
    let effect = author_light_sweep(&[
        ("sweep_intensity", PropertyValue::Float(0.0)),
        ("edge_intensity", PropertyValue::Float(0.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the switched-off sweep should compile");
    assert!(
        light_sweep_op(&graph).is_none(),
        "both intensities at zero is the identity"
    );
}

#[test]
fn light_sweep_defaults_build_one_point_op() {
    let effect = instantiate_effect_node(EffectType::LightSweep)
        .expect("the light sweep should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the documented defaults should compile");
    let grade = light_sweep_op(&graph).expect("the defaults are not the identity");
    assert_eq!(grade, crate::LightSweepGrade::documented_defaults());
    assert_eq!(graph.nodes.len(), 2, "the source plus one sweep node");
    let op = EffectRenderOp::LightSweep { grade };
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        0,
        "the sweep decides each pixel in place"
    );
    assert_eq!(op.estimated_cost(), 1);
    assert!(
        crate::spatial_pass_for(&op).is_none(),
        "the sweep is a fused point operation, not a spatial pass"
    );
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        139
    );

    use std::hash::Hasher;
    let mut default_hasher = std::collections::hash_map::DefaultHasher::new();
    op.hash_signature(&mut default_hasher);
    let mut authored_hasher = std::collections::hash_map::DefaultHasher::new();
    EffectRenderOp::LightSweep {
        grade: crate::LightSweepGrade::new(crate::LightSweepParameters::default())
            .expect("the authored values are in range"),
    }
    .hash_signature(&mut authored_hasher);
    assert_eq!(
        default_hasher.finish(),
        authored_hasher.finish(),
        "the default node hashes like the authored parameters"
    );
}

#[test]
fn light_sweep_menu_keys_round_trip_through_the_schema() {
    let effect_type = EffectType::LightSweep;
    let properties = default_properties_for(effect_type.clone());
    let menus: [(&str, &str, &[&str]); 2] = [
        ("shape", "soft", &["hard", "linear", "soft"]),
        ("reception", "screen", &["screen", "add", "normal"]),
    ];
    for (parameter, default, keys) in menus {
        let property = properties
            .property(&effect_type.property_path(parameter))
            .expect("the menu is defined");
        assert_eq!(
            property.evaluate(tt(0)),
            PropertyValue::Enum(default.to_owned()),
            "{parameter}"
        );
        let options = &property.descriptor.schema.enum_options;
        assert_eq!(options.len(), keys.len(), "{parameter}");
        for (option, key) in options.iter().zip(keys) {
            assert_eq!(option.key, *key, "{parameter}");
            assert_eq!(
                option.message_id,
                format!("builtin.light_sweep.{parameter}.{key}")
            );
        }
    }

    use crate::{LightSweepReception, LightSweepShape};
    for (key, shape) in [
        ("hard", LightSweepShape::Hard),
        ("linear", LightSweepShape::Linear),
        ("soft", LightSweepShape::Soft),
    ] {
        assert_eq!(LightSweepShape::from_key(key), Some(shape));
        assert_eq!(shape.as_key(), key);
    }
    for (key, reception) in [
        ("screen", LightSweepReception::Screen),
        ("add", LightSweepReception::Add),
        ("normal", LightSweepReception::Normal),
    ] {
        assert_eq!(LightSweepReception::from_key(key), Some(reception));
        assert_eq!(reception.as_key(), key);
    }
}

#[test]
fn light_sweep_contract_admits_both_modes() {
    use crate::EffectExecutionModes;

    let kind = EffectType::LightSweep;
    let contract = effect_definition(&kind).unwrap().execution_contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
    assert_eq!(contract.roi_propagation, EffectRoiPropagation::PixelLocal);
}

#[test]
fn light_sweep_out_of_range_parameter_is_an_author_error() {
    let mut effect = instantiate_effect_node(EffectType::LightSweep)
        .expect("the light sweep should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::LightSweep.property_path("width"),
            value: PropertyValue::Float(4001.0),
        })
        .expect_err("a width above four thousand should fail");
    let message = error.to_string();
    assert!(message.contains("light_sweep.width"), "{message}");
    assert!(message.contains("parameter_value_contract"), "{message}");

    // A value the property contract cannot see because it is authored
    // through the serialized document is rejected by the kernel instead.
    let effect = instantiate_effect_node(EffectType::LightSweep)
        .expect("the light sweep should instantiate");
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(
        &mut document,
        "light_sweep.width",
        serde_json::json!(5000.0),
    );
    let result: Result<EffectNode, _> = serde_json::from_value(document);
    if let Ok(effect) = result {
        let error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect_err("a width above four thousand should fail");
        match error {
            EffectGraphBuildError::InvalidAuthorState { effect_key, reason, .. } => {
                assert_eq!(effect_key, "builtin.light_sweep");
                assert!(reason.contains("width"), "{reason}");
            }
            other => panic!("unexpected error {other:?} for {effect_id}"),
        }
    }
}

#[test]
fn light_sweep_point_lowering_exposes_the_six_control_cells() {
    let effect = author_light_sweep(&[
        ("direction", PropertyValue::Float(45.0)),
        ("shape", PropertyValue::Enum("linear".to_owned())),
        ("width", PropertyValue::Float(120.0)),
        ("reception", PropertyValue::Enum("add".to_owned())),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored sweep should compile");
    let grade = light_sweep_op(&graph).expect("the authored sweep is not the identity");
    let op = EffectRenderOp::LightSweep { grade };
    let node_id = graph.nodes[1].id;
    let lowered =
        crate::gpu_plan::lower_point_op(node_id, &op).expect("the sweep is point-lowerable");
    match lowered {
        crate::gpu_plan::EffectGpuPointOp::LightSweep { grade: lowered } => {
            let cells = lowered.gpu_controls();
            assert_eq!(
                cells,
                grade.gpu_controls(),
                "the lowered grade is carried whole"
            );
            assert_eq!(cells.0[2], 120.0, "the beam width");
            assert_eq!(cells.2[3], 1.0, "the linear shape tag");
            assert_eq!(cells.3[0], 1.0, "the add reception tag");
            assert_eq!(
                (
                    cells.0.len(),
                    cells.1.len(),
                    cells.2.len(),
                    cells.3.len(),
                    cells.4.len(),
                    cells.5.len(),
                ),
                (4, 4, 4, 4, 4, 4),
                "the point pass reads six four-component cells"
            );
        }
        other => panic!("unexpected lowered point op {other:?}"),
    }
}

#[test]
fn shape_identity_builds_no_node() {
    let switched_off = author_shape(&[("opacity", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[switched_off], tt(0), TEST_WORKING_SPACE)
        .expect("a switched-off shape should compile");
    assert!(
        shape_op(&graph).is_none(),
        "zero opacity is the identity in Add mode"
    );

    let hollow = author_shape(&[
        ("fill_opacity", PropertyValue::Float(0.0)),
        ("stroke_width", PropertyValue::Float(0.0)),
    ]);
    let graph = build_effect_render_graph(&[hollow], tt(0), TEST_WORKING_SPACE)
        .expect("an empty rectangle should compile");
    assert!(
        shape_op(&graph).is_none(),
        "no fill and no stroke leave the source untouched"
    );

    for parameters in [
        vec![("opacity", PropertyValue::Float(0.0))],
        vec![
            ("fill_opacity", PropertyValue::Float(0.0)),
            ("stroke_width", PropertyValue::Float(0.0)),
        ],
    ] {
        let mut parameters = parameters;
        parameters.push(("boolean_mode", PropertyValue::Enum("intersect".to_owned())));
        let graph =
            build_effect_render_graph(&[author_shape(&parameters)], tt(0), TEST_WORKING_SPACE)
                .expect("empty intersections compile");
        assert!(
            shape_op(&graph).is_some(),
            "empty intersections must clear the source, not disappear"
        );
    }

    // The line keeps a one-pixel spine, so the same values still draw.
    let line = author_shape(&[
        ("shape_type", PropertyValue::Enum("line".to_owned())),
        ("fill_opacity", PropertyValue::Float(0.0)),
        ("stroke_width", PropertyValue::Float(0.0)),
    ]);
    let graph = build_effect_render_graph(&[line], tt(0), TEST_WORKING_SPACE)
        .expect("a hairline should compile");
    assert!(
        shape_op(&graph).is_some(),
        "a zero-width line still draws its spine"
    );
}

#[test]
fn shape_defaults_build_one_point_op() {
    let effect = instantiate_effect_node(EffectType::Shape).expect("the shape should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the documented defaults should compile");
    let grade = shape_op(&graph).expect("the defaults are not the identity");
    assert_eq!(grade, crate::ShapeGrade::documented_defaults());
    assert_eq!(graph.nodes.len(), 2, "the source plus one shape node");
    let op = EffectRenderOp::Shape { grade };
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        0,
        "the generator decides each pixel from its own coordinates"
    );
    assert_eq!(op.estimated_cost(), 1);
    assert!(
        crate::spatial_pass_for(&op).is_none(),
        "the shape is a fused point operation, not a spatial pass"
    );
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        154
    );

    use std::hash::Hasher;
    let mut default_hasher = std::collections::hash_map::DefaultHasher::new();
    op.hash_signature(&mut default_hasher);
    let mut authored_hasher = std::collections::hash_map::DefaultHasher::new();
    EffectRenderOp::Shape {
        grade: crate::ShapeGrade::new(crate::ShapeParameters::default())
            .expect("the authored values are in range"),
    }
    .hash_signature(&mut authored_hasher);
    assert_eq!(
        default_hasher.finish(),
        authored_hasher.finish(),
        "the default node hashes like the authored parameters"
    );
}

#[test]
fn shape_menu_keys_round_trip_through_the_schema() {
    let effect_type = EffectType::Shape;
    let properties = default_properties_for(effect_type.clone());
    let menus: [(&str, &str, &[&str]); 3] = [
        (
            "shape_type",
            "rectangle",
            &["rectangle", "circle", "ellipse", "polygon", "star", "line"],
        ),
        (
            "stroke_position",
            "centred",
            &["inside", "centred", "outside"],
        ),
        (
            "boolean_mode",
            "add",
            &["add", "subtract", "intersect", "exclude"],
        ),
    ];
    for (parameter, default, keys) in menus {
        let property = properties
            .property(&effect_type.property_path(parameter))
            .expect("the menu is defined");
        assert_eq!(
            property.evaluate(tt(0)),
            PropertyValue::Enum(default.to_owned()),
            "{parameter}"
        );
        let options = &property.descriptor.schema.enum_options;
        assert_eq!(options.len(), keys.len(), "{parameter}");
        for (option, key) in options.iter().zip(keys) {
            assert_eq!(option.key, *key, "{parameter}");
            assert_eq!(
                option.message_id,
                format!("mondrian.effect.shape.{parameter}.{key}")
            );
        }
    }

    for shape in crate::ShapeKind::ALL {
        assert_eq!(crate::ShapeKind::from_key(shape.as_key()), Some(shape));
    }
    for position in crate::ShapeStrokePosition::ALL {
        assert_eq!(
            crate::ShapeStrokePosition::from_key(position.as_key()),
            Some(position)
        );
    }
    for mode in crate::ShapeBooleanMode::ALL {
        assert_eq!(crate::ShapeBooleanMode::from_key(mode.as_key()), Some(mode));
    }
    assert_eq!(crate::ShapeKind::Rectangle.as_u8(), 0);
    assert_eq!(crate::ShapeKind::Line.as_u8(), 5);
    assert_eq!(crate::ShapeBooleanMode::Exclude.as_u8(), 3);
}

#[test]
fn shape_contract_admits_both_modes() {
    use crate::EffectExecutionModes;

    let kind = EffectType::Shape;
    let contract = effect_definition(&kind).unwrap().execution_contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
    assert_eq!(contract.roi_propagation, EffectRoiPropagation::PixelLocal);
}

#[test]
fn shape_out_of_range_parameter_is_an_author_error() {
    let mut effect =
        instantiate_effect_node(EffectType::Shape).expect("the shape should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Shape.property_path("corner_radius"),
            value: PropertyValue::Float(501.0),
        })
        .expect_err("a corner radius above five hundred should fail");
    let message = error.to_string();
    assert!(message.contains("shape.corner_radius"), "{message}");
    assert!(message.contains("parameter_value_contract"), "{message}");

    let effect = instantiate_effect_node(EffectType::Shape).expect("the shape should instantiate");
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(&mut document, "shape.vertices", serde_json::json!(64.0));
    let result: Result<EffectNode, _> = serde_json::from_value(document);
    if let Ok(effect) = result {
        let error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect_err("too many vertices should fail");
        match error {
            EffectGraphBuildError::InvalidAuthorState { effect_key, reason, .. } => {
                assert_eq!(effect_key, "builtin.shape");
                assert!(reason.contains("vertices"), "{reason}");
            }
            other => panic!("unexpected error {other:?} for {effect_id}"),
        }
    }
}

#[test]
fn shape_point_lowering_exposes_the_six_control_cells() {
    let effect = author_shape(&[
        ("shape_type", PropertyValue::Enum("star".to_owned())),
        ("size", PropertyValue::Vec2(glam::Vec2::new(300.0, 120.0))),
        ("corner_radius", PropertyValue::Float(12.0)),
        ("vertices", PropertyValue::Float(7.0)),
        ("inner_ratio", PropertyValue::Float(0.3)),
        ("stroke_width", PropertyValue::Float(8.0)),
        ("stroke_position", PropertyValue::Enum("outside".to_owned())),
        ("rotation", PropertyValue::Float(30.0)),
        ("fill_opacity", PropertyValue::Float(90.0)),
        ("opacity", PropertyValue::Float(80.0)),
        ("boolean_mode", PropertyValue::Enum("subtract".to_owned())),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored star should compile");
    let grade = shape_op(&graph).expect("the authored star is not the identity");
    let op = EffectRenderOp::Shape { grade };
    let node_id = graph.nodes[1].id;
    let lowered =
        crate::gpu_plan::lower_point_op(node_id, &op).expect("the shape is point-lowerable");
    match lowered {
        crate::gpu_plan::EffectGpuPointOp::Shape { grade: lowered } => {
            let cells = lowered.gpu_controls();
            assert_eq!(
                cells,
                grade.gpu_controls(),
                "the lowered grade is carried whole"
            );
            assert_eq!(
                cells.0,
                [150.0, 60.0, 12.0, 7.0],
                "half extents, corner radius and vertex count"
            );
            assert_eq!(cells.1[0], 0.3, "the star inner ratio");
            assert_eq!(cells.1[1], 8.0, "the stroke width");
            assert_eq!(cells.1[2], 30.0_f32.to_radians(), "the rotation");
            assert_eq!(cells.1[3], 0.8, "the shape opacity");
            assert_eq!(cells.2, [0.9, 4.0, 2.0, 1.0], "fill, kind, band, boolean");
            assert_eq!(cells.3, [1.0, 1.0, 1.0, 1.0], "the default fill colour");
            assert_eq!(cells.4, [0.0, 0.0, 0.0, 1.0], "the default stroke colour");
            assert_eq!(cells.5, [0.5, 0.5, 0.0, 0.0], "the normalized centre");
            assert_eq!(
                (
                    cells.0.len(),
                    cells.1.len(),
                    cells.2.len(),
                    cells.3.len(),
                    cells.4.len(),
                    cells.5.len(),
                ),
                (4, 4, 4, 4, 4, 4),
                "the point pass reads six four-component cells"
            );
        }
        other => panic!("unexpected lowered point op {other:?}"),
    }
}

#[test]
fn shape_authored_grade_renders_the_expected_default_geometry() {
    // A two-pixel box in the middle of a four-by-four frame: the centre
    // pixel is fully covered, the corner pixel is fully outside.
    let effect = author_shape(&[("size", PropertyValue::Vec2(glam::Vec2::new(2.0, 2.0)))]);
    let compiled = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE)
        .expect("the small rectangle should compile");
    let source = vec![[0.0_f32; 4]; 16];
    let pixels = crate::apply_compiled_effect_graph_rgba_f32(
        crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(4, 4),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &source,
        ),
        &compiled,
        0,
    )
    .expect("the graph executor must dispatch the shape kernel");
    assert_eq!(
        pixels[2 * 4 + 2],
        [1.0, 1.0, 1.0, 1.0],
        "the covered centre"
    );
    assert_eq!(pixels[0], [0.0, 0.0, 0.0, 0.0], "the uncovered corner");
    assert_eq!(pixels[2 * 4], [0.0, 0.0, 0.0, 0.0], "the uncovered edge");
}

fn shape_op(graph: &EffectRenderGraph) -> Option<crate::ShapeGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Shape { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Shape { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_shape(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Shape).expect("the shape should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Shape.property_path(parameter),
                value: value.clone(),
            })
            .expect("the shape parameter should be assignable");
    }
    effect
}

fn beam_op(graph: &EffectRenderGraph) -> Option<crate::BeamGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Beam { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Beam { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_beam(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Beam).expect("the beam should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Beam.property_path(parameter),
                value: value.clone(),
            })
            .expect("the beam parameter should be assignable");
    }
    effect
}

#[test]
fn beam_identity_builds_no_node() {
    let effect = author_beam(&[("length", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the hidden beam should compile");
    assert!(
        beam_op(&graph).is_none(),
        "a zero length beam is the identity"
    );

    let effect = author_beam(&[
        ("thickness_start", PropertyValue::Float(0.0)),
        ("thickness_end", PropertyValue::Float(0.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the flat beam should compile");
    assert!(
        beam_op(&graph).is_none(),
        "both thicknesses at zero is the identity"
    );

    // The perspective only scales the width, so it never hides the beam.
    let effect = author_beam(&[("perspective", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the flat perspective beam should compile");
    assert!(
        beam_op(&graph).is_some(),
        "the perspective alone is not the identity"
    );
}

#[test]
fn beam_defaults_build_one_point_op() {
    let effect = instantiate_effect_node(EffectType::Beam).expect("the beam should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the documented defaults should compile");
    let grade = beam_op(&graph).expect("the defaults are not the identity");
    assert_eq!(grade, crate::BeamGrade::documented_defaults());
    assert_eq!(graph.nodes.len(), 2, "the source plus one beam node");
    let op = EffectRenderOp::Beam { grade };
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        0,
        "the beam decides each pixel in place"
    );
    assert_eq!(op.estimated_cost(), 2);
    assert!(
        crate::spatial_pass_for(&op).is_none(),
        "the beam is a fused point operation, not a spatial pass"
    );
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        151
    );

    use std::hash::Hasher;
    let mut default_hasher = std::collections::hash_map::DefaultHasher::new();
    op.hash_signature(&mut default_hasher);
    let mut authored_hasher = std::collections::hash_map::DefaultHasher::new();
    EffectRenderOp::Beam {
        grade: crate::BeamGrade::new(crate::BeamParameters::default())
            .expect("the authored values are in range"),
    }
    .hash_signature(&mut authored_hasher);
    assert_eq!(
        default_hasher.finish(),
        authored_hasher.finish(),
        "the default node hashes like the authored parameters"
    );
}

#[test]
fn beam_schema_exposes_the_eleven_parameters_and_units() {
    let effect_type = EffectType::Beam;
    let properties = default_properties_for(effect_type.clone());
    let expected = [
        ("start", "起始点", ParameterUnit::Normalized),
        ("end", "结束点", ParameterUnit::Normalized),
        ("length", "长度", ParameterUnit::Unitless),
        ("time", "时间", ParameterUnit::Unitless),
        ("thickness_start", "起始厚度", ParameterUnit::Pixels),
        ("thickness_end", "结束厚度", ParameterUnit::Pixels),
        ("softness", "柔和度", ParameterUnit::Unitless),
        ("inside_color", "内部颜色", ParameterUnit::Unitless),
        ("outside_color", "外部颜色", ParameterUnit::Unitless),
        ("perspective", "3D 透视", ParameterUnit::Unitless),
        ("composite", "在原始图像上合成", ParameterUnit::Unitless),
    ];
    assert_eq!(properties.iter().count(), expected.len());
    for (order, (parameter, name, unit)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(property.descriptor.schema.unit, *unit);
        assert!(
            property.descriptor.schema.enum_options.is_empty(),
            "{parameter} has no menu"
        );
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("光束")
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }

    let defaults = crate::BeamParameters::default();
    for (parameter, value) in [
        ("length", defaults.length),
        ("time", defaults.time),
        ("thickness_start", defaults.thickness_start),
        ("thickness_end", defaults.thickness_end),
        ("softness", defaults.softness),
        ("perspective", defaults.perspective),
        ("composite", defaults.composite),
    ] {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(
            property.evaluate(tt(0)),
            PropertyValue::Float(value),
            "{parameter}"
        );
    }
    let start = properties
        .property(&effect_type.property_path("start"))
        .expect("the start point is defined");
    assert_eq!(
        start.evaluate(tt(0)),
        PropertyValue::Vec2(glam::Vec2::new(
            crate::BEAM_DEFAULT_START[0],
            crate::BEAM_DEFAULT_START[1],
        ))
    );
    let inside = properties
        .property(&effect_type.property_path("inside_color"))
        .expect("the inside colour is defined");
    assert_eq!(
        inside.evaluate(tt(0)),
        PropertyValue::Color(Color {
            r: crate::BEAM_DEFAULT_INSIDE_COLOUR[0],
            g: crate::BEAM_DEFAULT_INSIDE_COLOUR[1],
            b: crate::BEAM_DEFAULT_INSIDE_COLOUR[2],
            a: 1.0,
        })
    );
}

#[test]
fn beam_contract_admits_both_modes() {
    use crate::EffectExecutionModes;

    let kind = EffectType::Beam;
    let contract = effect_definition(&kind).unwrap().execution_contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
    assert_eq!(contract.roi_propagation, EffectRoiPropagation::PixelLocal);
}

#[test]
fn beam_out_of_range_parameter_is_an_author_error() {
    let mut effect =
        instantiate_effect_node(EffectType::Beam).expect("the beam should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Beam.property_path("thickness_start"),
            value: PropertyValue::Float(4001.0),
        })
        .expect_err("a thickness above four thousand should fail");
    let message = error.to_string();
    assert!(message.contains("beam.thickness_start"), "{message}");
    assert!(message.contains("parameter_value_contract"), "{message}");

    // A value the property contract cannot see because it is authored
    // through the serialized document is rejected by the kernel instead.
    let effect = instantiate_effect_node(EffectType::Beam).expect("the beam should instantiate");
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(
        &mut document,
        "beam.thickness_start",
        serde_json::json!(5000.0),
    );
    let result: Result<EffectNode, _> = serde_json::from_value(document);
    if let Ok(effect) = result {
        let error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect_err("a thickness above four thousand should fail");
        match error {
            EffectGraphBuildError::InvalidAuthorState { effect_key, reason, .. } => {
                assert_eq!(effect_key, "builtin.beam");
                assert!(reason.contains("thickness_start"), "{reason}");
            }
            other => panic!("unexpected error {other:?} for {effect_id}"),
        }
    }
}

#[test]
fn beam_point_lowering_keeps_the_six_control_cells() {
    let effect = author_beam(&[
        ("start", PropertyValue::Vec2(glam::Vec2::new(0.2, 0.4))),
        ("end", PropertyValue::Vec2(glam::Vec2::new(0.8, 0.6))),
        ("length", PropertyValue::Float(0.6)),
        ("time", PropertyValue::Float(0.2)),
        ("thickness_start", PropertyValue::Float(120.0)),
        ("thickness_end", PropertyValue::Float(40.0)),
        ("perspective", PropertyValue::Float(0.5)),
        ("composite", PropertyValue::Float(0.25)),
        (
            "inside_color",
            PropertyValue::Color(Color { r: 0.9, g: 0.8, b: 0.7, a: 1.0 }),
        ),
        (
            "outside_color",
            PropertyValue::Color(Color { r: 0.1, g: 0.2, b: 0.3, a: 1.0 }),
        ),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored beam should compile");
    let grade = beam_op(&graph).expect("the authored beam is not the identity");
    let op = EffectRenderOp::Beam { grade };
    let node_id = graph.nodes[1].id;
    let lowered =
        crate::gpu_plan::lower_point_op(node_id, &op).expect("the beam is point-lowerable");
    match lowered {
        crate::gpu_plan::EffectGpuPointOp::Beam { grade: lowered } => {
            let cells = lowered.gpu_controls();
            assert_eq!(
                cells,
                grade.gpu_controls(),
                "the lowered grade is carried whole"
            );
            assert_eq!(
                cells.0,
                [0.6, 0.2, 120.0, 40.0],
                "length, time, thicknesses"
            );
            assert_eq!(
                cells.1,
                [0.5, 0.5, 0.25, 0.0],
                "softness, perspective, composite"
            );
            assert_eq!(cells.2, [0.2, 0.4, 0.8, 0.6], "the two endpoints");
            assert_eq!(cells.3, [0.9, 0.8, 0.7, 1.0], "the inside tint and tag");
            assert_eq!(cells.4, [0.1, 0.2, 0.3, 0.0], "the outside tint");
            assert_eq!(cells.5, [0.0, 0.0, 0.0, 0.0], "the spare cell");
            assert_eq!(
                (
                    cells.0.len(),
                    cells.1.len(),
                    cells.2.len(),
                    cells.3.len(),
                    cells.4.len(),
                    cells.5.len(),
                ),
                (4, 4, 4, 4, 4, 4),
                "the point pass reads six four-component cells"
            );
        }
        other => panic!("unexpected lowered point op {other:?}"),
    }
}

fn strobe_op(graph: &EffectRenderGraph) -> Option<crate::StrobeGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Strobe { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Strobe { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_strobe(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Strobe).expect("the strobe should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Strobe.property_path(parameter),
                value: value.clone(),
            })
            .expect("the strobe parameter should be assignable");
    }
    effect
}

#[test]
fn strobe_identity_builds_no_node() {
    let effect = author_strobe(&[("blend_with_original", PropertyValue::Float(100.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the invisible flash should compile");
    assert!(
        strobe_op(&graph).is_none(),
        "blending the flash away completely is the identity"
    );
}

#[test]
fn strobe_defaults_build_one_point_op() {
    let effect =
        instantiate_effect_node(EffectType::Strobe).expect("the strobe should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the documented defaults should compile");
    let grade = strobe_op(&graph).expect("the defaults flash at the start of the cycle");
    assert_eq!(grade, crate::StrobeGrade::documented_defaults());
    assert_eq!(graph.nodes.len(), 2, "the source plus one flash node");
    let op = EffectRenderOp::Strobe { grade };
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        0,
        "the flash decides each pixel in place"
    );
    assert_eq!(op.estimated_cost(), 1);
    assert!(
        crate::spatial_pass_for(&op).is_none(),
        "the flash is a fused point operation, not a spatial pass"
    );
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        141
    );

    use std::hash::Hasher;
    let mut default_hasher = std::collections::hash_map::DefaultHasher::new();
    op.hash_signature(&mut default_hasher);
    let mut authored_hasher = std::collections::hash_map::DefaultHasher::new();
    EffectRenderOp::Strobe {
        grade: crate::StrobeGrade::new(crate::StrobeParameters::default())
            .expect("the authored values are in range"),
    }
    .hash_signature(&mut authored_hasher);
    assert_eq!(
        default_hasher.finish(),
        authored_hasher.finish(),
        "the default node hashes like the authored parameters"
    );
}

#[test]
fn strobe_menu_keys_round_trip_through_the_schema() {
    let effect_type = EffectType::Strobe;
    let properties = default_properties_for(effect_type.clone());
    let menus: [(&str, &str, &[&str]); 2] = [
        ("strobe", "color_only", &["color_only", "masks_layer"]),
        (
            "operator",
            "copy",
            &[
                "copy",
                "add",
                "subtract",
                "multiply",
                "difference",
                "and",
                "or",
                "xor",
                "lighter",
                "darker",
                "minimum",
                "maximum",
                "screen",
            ],
        ),
    ];
    for (parameter, default, keys) in menus {
        let property = properties
            .property(&effect_type.property_path(parameter))
            .expect("the menu is defined");
        assert_eq!(
            property.evaluate(tt(0)),
            PropertyValue::Enum(default.to_owned()),
            "{parameter}"
        );
        let options = &property.descriptor.schema.enum_options;
        assert_eq!(options.len(), keys.len(), "{parameter}");
        for (option, key) in options.iter().zip(keys) {
            assert_eq!(option.key, *key, "{parameter}");
            assert_eq!(
                option.message_id,
                format!("builtin.strobe.{parameter}.{key}")
            );
        }
    }

    use crate::{StrobeMode, StrobeOperator};
    for (key, mode) in [
        ("color_only", StrobeMode::ColorOnly),
        ("masks_layer", StrobeMode::MasksLayer),
    ] {
        assert_eq!(StrobeMode::from_key(key), Some(mode));
        assert_eq!(mode.as_key(), key);
    }
    for (index, operator) in StrobeOperator::ALL.into_iter().enumerate() {
        assert_eq!(StrobeOperator::from_key(operator.as_key()), Some(operator));
        assert_eq!(operator.as_u8(), index as u8 + 1);
    }
}

#[test]
fn strobe_contract_admits_both_modes() {
    use crate::EffectExecutionModes;

    let kind = EffectType::Strobe;
    let contract = effect_definition(&kind).unwrap().execution_contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
    assert_eq!(contract.roi_propagation, EffectRoiPropagation::PixelLocal);
}

#[test]
fn strobe_out_of_range_parameter_is_an_author_error() {
    let mut effect =
        instantiate_effect_node(EffectType::Strobe).expect("the strobe should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Strobe.property_path("duration"),
            value: PropertyValue::Float(40000.0),
        })
        .expect_err("a duration above thirty-two seconds should fail");
    let message = error.to_string();
    assert!(message.contains("strobe.duration"), "{message}");
    assert!(message.contains("parameter_value_contract"), "{message}");

    // A value the property contract cannot see because it is authored
    // through the serialized document is rejected by the kernel instead.
    let effect =
        instantiate_effect_node(EffectType::Strobe).expect("the strobe should instantiate");
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(&mut document, "strobe.duration", serde_json::json!(40000.0));
    let result: Result<EffectNode, _> = serde_json::from_value(document);
    if let Ok(effect) = result {
        let error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect_err("a duration above thirty-two seconds should fail");
        match error {
            EffectGraphBuildError::InvalidAuthorState { effect_key, reason, .. } => {
                assert_eq!(effect_key, "builtin.strobe");
                assert!(reason.contains("duration"), "{reason}");
            }
            other => panic!("unexpected error {other:?} for {effect_id}"),
        }
    }
}

#[test]
fn strobe_point_lowering_exposes_the_three_control_cells() {
    let effect = author_strobe(&[
        (
            "color",
            PropertyValue::Color(Color { r: 0.2, g: 0.6, b: 0.9, a: 1.0 }),
        ),
        ("blend_with_original", PropertyValue::Float(50.0)),
        ("strobe", PropertyValue::Enum("masks_layer".to_owned())),
        ("operator", PropertyValue::Enum("screen".to_owned())),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored flash should compile");
    let grade = strobe_op(&graph).expect("the authored flash is not the identity");
    let op = EffectRenderOp::Strobe { grade };
    let node_id = graph.nodes[1].id;
    let lowered =
        crate::gpu_plan::lower_point_op(node_id, &op).expect("the flash is point-lowerable");
    match lowered {
        crate::gpu_plan::EffectGpuPointOp::Strobe { grade: lowered } => {
            let cells = lowered.gpu_controls();
            assert_eq!(
                cells,
                grade.gpu_controls(),
                "the lowered grade is carried whole"
            );
            assert_eq!(cells.0, [0.2, 0.6, 0.9, 0.5], "the flash colour and weight");
            assert_eq!(cells.1[0], 2.0, "the masks-layer mode tag");
            assert_eq!(cells.1[1], 13.0, "the screen operator tag");
            assert_eq!(
                (cells.0.len(), cells.1.len(), cells.2.len()),
                (4, 4, 4),
                "the point pass reads three four-component cells"
            );
        }
        other => panic!("unexpected lowered point op {other:?}"),
    }
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        0,
        "the flash decides each pixel in place"
    );
    assert!(
        crate::spatial_pass_for(&op).is_none(),
        "the flash is a fused point operation, not a spatial pass"
    );
}

fn radial_shadow_op(graph: &EffectRenderGraph) -> Option<crate::RadialShadowGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::RadialShadow { grade }, .. }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::RadialShadow { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_radial_shadow(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::RadialShadow)
        .expect("the radial shadow should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::RadialShadow.property_path(parameter),
                value: value.clone(),
            })
            .expect("the radial shadow parameter should be assignable");
    }
    effect
}

#[test]
fn radial_shadow_identity_builds_no_node() {
    let effect = author_radial_shadow(&[("opacity", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the invisible shadow should compile");
    assert!(
        radial_shadow_op(&graph).is_none(),
        "a fully transparent shadow is the identity"
    );
}

#[test]
fn radial_shadow_defaults_build_one_spatial_op() {
    let effect = instantiate_effect_node(EffectType::RadialShadow)
        .expect("the radial shadow should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the documented defaults should compile");
    let grade = radial_shadow_op(&graph).expect("the defaults are not the identity");
    assert_eq!(grade, crate::RadialShadowGrade::documented_defaults());
    assert_eq!(grade.cost(), 4);
    assert_eq!(graph.nodes.len(), 2, "the source plus one shadow node");
    let op = EffectRenderOp::RadialShadow { grade };
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        1,
        "the spatial pass reads the source through one scratch frame"
    );
    assert_eq!(op.estimated_cost(), 4);
    let pass = crate::spatial_pass_for(&op).expect("the shadow is a spatial pass");
    assert_eq!(pass, crate::EffectGpuSpatialPass::RadialShadow { grade });
    assert_eq!(pass.name(), "radial_shadow");
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        142
    );

    use std::hash::Hasher;
    let mut default_hasher = std::collections::hash_map::DefaultHasher::new();
    op.hash_signature(&mut default_hasher);
    let mut authored_hasher = std::collections::hash_map::DefaultHasher::new();
    EffectRenderOp::RadialShadow {
        grade: crate::RadialShadowGrade::new(crate::RadialShadowParameters::default())
            .expect("the authored values are in range"),
    }
    .hash_signature(&mut authored_hasher);
    assert_eq!(
        default_hasher.finish(),
        authored_hasher.finish(),
        "the default node hashes like the authored parameters"
    );
}

#[test]
fn radial_shadow_menu_keys_round_trip_through_the_schema() {
    let effect_type = EffectType::RadialShadow;
    let properties = default_properties_for(effect_type.clone());
    for parameter in [
        "shadow_color",
        "opacity",
        "light",
        "projection_distance",
        "softness",
        "render",
        "color_influence",
        "shadow_only",
        "resize_layer",
    ] {
        assert!(
            properties.property(&effect_type.property_path(parameter)).is_some(),
            "the {parameter} value is authored"
        );
    }
    let property = properties
        .property(&effect_type.property_path("render"))
        .expect("the render menu is defined");
    assert_eq!(
        property.evaluate(tt(0)),
        PropertyValue::Enum("regular".to_owned())
    );
    let options = &property.descriptor.schema.enum_options;
    let keys = ["regular", "glass_edge"];
    assert_eq!(options.len(), keys.len());
    for (option, key) in options.iter().zip(keys) {
        assert_eq!(option.key, key);
        assert_eq!(
            option.message_id,
            format!("builtin.radial_shadow.render.{key}")
        );
    }
    for (key, render) in [
        ("regular", crate::RadialShadowRender::Regular),
        ("glass_edge", crate::RadialShadowRender::GlassEdge),
    ] {
        assert_eq!(crate::RadialShadowRender::from_key(key), Some(render));
        assert_eq!(render.as_key(), key);
    }
    assert_eq!(crate::RadialShadowRender::Regular.label(), "常规");
    assert_eq!(crate::RadialShadowRender::GlassEdge.label(), "玻璃边缘");
}

#[test]
fn radial_shadow_contract_admits_both_modes() {
    use crate::EffectExecutionModes;

    let kind = EffectType::RadialShadow;
    let contract = effect_definition(&kind).unwrap().execution_contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
        "the kernel has an f32 reference and a gpu pass"
    );
    assert_eq!(
        contract.roi_propagation,
        EffectRoiPropagation::FullFrame,
        "the shadow samples the projected and softened neighbourhood"
    );
}

#[test]
fn radial_shadow_out_of_range_parameter_is_an_author_error() {
    let mut effect = instantiate_effect_node(EffectType::RadialShadow)
        .expect("the radial shadow should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::RadialShadow.property_path("softness"),
            value: PropertyValue::Float(150.0),
        })
        .expect_err("a softness above one hundred should fail");
    let message = error.to_string();
    assert!(message.contains("radial_shadow.softness"), "{message}");
    assert!(message.contains("parameter_value_contract"), "{message}");

    // A value the property contract cannot see because it is authored
    // through the serialized document is rejected by the kernel instead.
    let effect = instantiate_effect_node(EffectType::RadialShadow)
        .expect("the radial shadow should instantiate");
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(
        &mut document,
        "radial_shadow.softness",
        serde_json::json!(150.0),
    );
    let result: Result<EffectNode, _> = serde_json::from_value(document);
    if let Ok(effect) = result {
        let error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect_err("a softness above one hundred should fail");
        match error {
            EffectGraphBuildError::InvalidAuthorState { effect_key, reason, .. } => {
                assert_eq!(effect_key, "builtin.radial_shadow");
                assert!(reason.contains("softness"), "{reason}");
            }
            other => panic!("unexpected error {other:?} for {effect_id}"),
        }
    }
}

#[test]
fn radial_shadow_lowering_carries_the_authored_grade() {
    let effect = author_radial_shadow(&[
        (
            "shadow_color",
            PropertyValue::Color(Color { r: 0.1, g: 0.2, b: 0.3, a: 1.0 }),
        ),
        ("opacity", PropertyValue::Float(0.8)),
        ("light", PropertyValue::Vec2(glam::Vec2::new(0.2, 0.7))),
        ("projection_distance", PropertyValue::Float(40.0)),
        ("softness", PropertyValue::Float(25.0)),
        ("render", PropertyValue::Enum("glass_edge".to_owned())),
        ("color_influence", PropertyValue::Float(1.5)),
        ("shadow_only", PropertyValue::Bool(true)),
        ("resize_layer", PropertyValue::Bool(true)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored shadow should compile");
    let grade = radial_shadow_op(&graph).expect("the authored shadow is not the identity");
    let parameters = grade.parameters();
    assert_eq!(parameters.shadow_color, [0.1, 0.2, 0.3]);
    assert_eq!(parameters.opacity, 0.8);
    assert_eq!(parameters.light, [0.2, 0.7]);
    assert_eq!(parameters.projection_distance, 40.0);
    assert_eq!(parameters.softness, 25.0);
    assert_eq!(parameters.render, crate::RadialShadowRender::GlassEdge);
    assert_eq!(parameters.color_influence, 1.5);
    assert!(parameters.shadow_only);
    assert!(parameters.resize_layer);

    let op = EffectRenderOp::RadialShadow { grade };
    assert_eq!(
        crate::spatial_pass_for(&op),
        Some(crate::EffectGpuSpatialPass::RadialShadow { grade }),
        "the authored grade reaches the spatial pass unmodified"
    );
    match crate::gpu_plan::lower_point_op(graph.nodes[1].id, &op) {
        Err(crate::gpu_plan::EffectGpuPlanBlocker::UnsupportedOperation { op: name, .. }) => {
            assert_eq!(name, "radial_shadow", "the spatial pass is refused by name");
        }
        other => panic!("unexpected point lowering {other:?}"),
    }
}

fn picture_in_picture_op(graph: &EffectRenderGraph) -> Option<crate::PictureInPictureGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::PictureInPicture { grade }, ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::PictureInPicture { grade },
            ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_picture_in_picture(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::PictureInPicture)
        .expect("the picture in picture should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::PictureInPicture.property_path(parameter),
                value: value.clone(),
            })
            .expect("the picture in picture parameter should be assignable");
    }
    effect
}

#[test]
fn picture_in_picture_defaults_build_one_spatial_node() {
    let effect = instantiate_effect_node(EffectType::PictureInPicture)
        .expect("the picture in picture should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the documented defaults should compile");
    let grade = picture_in_picture_op(&graph).expect("the defaults are not the identity");
    assert_eq!(grade, crate::PictureInPictureGrade::documented_defaults());
    assert_eq!(grade.cost(), 5);
    assert_eq!(grade.input_halo(), (0, 0));
    assert_eq!(graph.nodes.len(), 2, "the source plus one window node");
    let op = EffectRenderOp::PictureInPicture { grade };
    assert_eq!(op.estimated_cost(), 5);
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        0,
        "the frozen budget charges no scratch frame beyond the destination"
    );
    let pass = crate::spatial_pass_for(&op).expect("the window is a spatial pass");
    assert_eq!(
        pass,
        crate::EffectGpuSpatialPass::PictureInPicture { grade }
    );
    assert_eq!(pass.name(), "picture_in_picture");
    assert_eq!(
        (pass.horizontal_halo(), pass.vertical_halo()),
        (u32::MAX, u32::MAX),
        "the window resamples the complete source raster"
    );
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        152
    );
}

#[test]
fn picture_in_picture_identity_builds_no_node() {
    let effect = author_picture_in_picture(&[
        ("opacity", PropertyValue::Float(0.0)),
        ("shadow", PropertyValue::Float(0.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the invisible window should compile");
    assert!(
        picture_in_picture_op(&graph).is_none(),
        "an invisible window without a shadow, border or fill is the identity"
    );

    for (parameter, value) in [("fill", 1.0), ("border", 1.0)] {
        let effect = author_picture_in_picture(&[
            ("opacity", PropertyValue::Float(0.0)),
            ("shadow", PropertyValue::Float(0.0)),
            (parameter, PropertyValue::Float(value)),
        ]);
        let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect("the {parameter} window should compile");
        assert!(
            picture_in_picture_op(&graph).is_some(),
            "a {parameter} keeps the node even when the content is invisible"
        );
    }
}

#[test]
fn picture_in_picture_schema_round_trips_its_thirty_five_parameters() {
    let effect_type = EffectType::PictureInPicture;
    let properties = default_properties_for(effect_type.clone());
    let defaults = crate::PictureInPictureParameters::default();
    let expected = [
        ("content", "内容", ParameterUnit::Unitless, 0.0_f32),
        ("scale", "缩放", ParameterUnit::Unitless, defaults.scale),
        ("pan_x", "平移", ParameterUnit::Unitless, defaults.pan_x),
        ("pan_y", "竖移", ParameterUnit::Unitless, defaults.pan_y),
        (
            "anti_alias",
            "柔化",
            ParameterUnit::Pixels,
            defaults.anti_alias,
        ),
        ("anchor", "位置", ParameterUnit::Unitless, 0.0),
        (
            "lock_aspect",
            "Lock Aspect Ratio",
            ParameterUnit::Unitless,
            0.0,
        ),
        ("width", "宽度", ParameterUnit::Unitless, defaults.width),
        ("height", "高度", ParameterUnit::Unitless, defaults.height),
        (
            "aspect_ratio",
            "Aspect Ratio",
            ParameterUnit::Unitless,
            defaults.aspect_ratio,
        ),
        ("style", "样式", ParameterUnit::Unitless, 1.0),
        (
            "rounding",
            "圆角",
            ParameterUnit::Unitless,
            defaults.rounding,
        ),
        (
            "rotation",
            "旋转",
            ParameterUnit::Degrees,
            defaults.rotation,
        ),
        (
            "opacity",
            "不透明度",
            ParameterUnit::Unitless,
            defaults.opacity,
        ),
        ("border", "边框", ParameterUnit::Unitless, defaults.border),
        (
            "border_width",
            "边框宽度",
            ParameterUnit::Unitless,
            defaults.border_width,
        ),
        (
            "border_red",
            "边框颜色 Red",
            ParameterUnit::Unitless,
            defaults.border_red,
        ),
        (
            "border_green",
            "边框颜色 Green",
            ParameterUnit::Unitless,
            defaults.border_green,
        ),
        (
            "border_blue",
            "边框颜色 Blue",
            ParameterUnit::Unitless,
            defaults.border_blue,
        ),
        (
            "border_opacity",
            "边框不透明度",
            ParameterUnit::Unitless,
            defaults.border_opacity,
        ),
        (
            "fill_matching",
            "填充与边框一致",
            ParameterUnit::Unitless,
            defaults.fill_matching,
        ),
        ("fill", "填充", ParameterUnit::Unitless, defaults.fill),
        (
            "fill_red",
            "填充颜色 Red",
            ParameterUnit::Unitless,
            defaults.fill_red,
        ),
        (
            "fill_green",
            "填充颜色 Green",
            ParameterUnit::Unitless,
            defaults.fill_green,
        ),
        (
            "fill_blue",
            "填充颜色 Blue",
            ParameterUnit::Unitless,
            defaults.fill_blue,
        ),
        (
            "fill_opacity",
            "填充不透明度",
            ParameterUnit::Unitless,
            defaults.fill_opacity,
        ),
        (
            "shadow",
            "下拉阴影",
            ParameterUnit::Unitless,
            defaults.shadow,
        ),
        (
            "shadow_strength",
            "强度",
            ParameterUnit::Unitless,
            defaults.shadow_strength,
        ),
        (
            "shadow_red",
            "颜色 Red",
            ParameterUnit::Unitless,
            defaults.shadow_red,
        ),
        (
            "shadow_green",
            "颜色 Green",
            ParameterUnit::Unitless,
            defaults.shadow_green,
        ),
        (
            "shadow_blue",
            "颜色 Blue",
            ParameterUnit::Unitless,
            defaults.shadow_blue,
        ),
        (
            "shadow_angle",
            "投影角度",
            ParameterUnit::Degrees,
            defaults.shadow_angle,
        ),
        (
            "shadow_distance",
            "投影距离",
            ParameterUnit::Unitless,
            defaults.shadow_distance,
        ),
        (
            "shadow_zoom",
            "扩展",
            ParameterUnit::Unitless,
            defaults.shadow_zoom,
        ),
        (
            "shadow_blur",
            "模糊",
            ParameterUnit::Unitless,
            defaults.shadow_blur,
        ),
    ];
    assert_eq!(
        expected.len(),
        35,
        "the design authors thirty-five controls"
    );
    assert_eq!(properties.iter().count(), expected.len());
    for (order, (parameter, name, unit, default)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(property.descriptor.schema.unit, *unit);
        assert!(
            property.descriptor.schema.enum_options.is_empty(),
            "{parameter} is authored as a number, not a menu"
        );
        assert_eq!(
            property.evaluate(tt(0)),
            PropertyValue::Float(*default),
            "{parameter} evaluates to its documented default"
        );
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("画中画")
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }
    assert_eq!(crate::PictureInPictureContent::Stretch.code(), 0);
    assert_eq!(crate::PictureInPictureStyle::RoundedRect.code(), 1);
    assert_eq!(crate::PictureInPictureAnchor::TopLeft.code(), 0);
    assert_eq!(crate::PictureInPictureAnchor::BottomRight.code(), 8);
}

#[test]
fn picture_in_picture_contract_admits_both_modes() {
    use crate::EffectExecutionModes;

    let kind = EffectType::PictureInPicture;
    let contract = effect_definition(&kind).unwrap().execution_contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
        "the kernel has an f32 reference and a gpu pass"
    );
    assert_eq!(
        contract.roi_propagation,
        EffectRoiPropagation::FullFrame,
        "the window resamples the complete source raster"
    );
    assert_eq!(
        contract.topology,
        crate::EffectGraphTopology::GeneralDag,
        "the window reads the same raster it writes"
    );
}

#[test]
fn picture_in_picture_out_of_range_parameter_is_an_author_error() {
    let mut effect = instantiate_effect_node(EffectType::PictureInPicture)
        .expect("the picture in picture should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::PictureInPicture.property_path("width"),
            value: PropertyValue::Float(2.0),
        })
        .expect_err("a width above one should fail");
    let message = error.to_string();
    assert!(message.contains("picture_in_picture.width"), "{message}");
    assert!(message.contains("parameter_value_contract"), "{message}");

    for (parameter, value, hint) in [
        ("content", 2.6_f64, "内容"),
        ("anchor", 9.0, "位置"),
        ("style", 3.0, "样式"),
        ("rotation", 400.0, "rotation"),
    ] {
        let effect = instantiate_effect_node(EffectType::PictureInPicture)
            .expect("the picture in picture should instantiate");
        let mut document = serde_json::to_value(&effect).expect("serialize the node");
        overwrite_static_value(
            &mut document,
            &format!("picture_in_picture.{parameter}"),
            serde_json::json!(value),
        );
        let result: Result<EffectNode, _> = serde_json::from_value(document);
        if let Ok(effect) = result {
            let error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
                .expect_err("an out-of-range control should fail");
            match error {
                EffectGraphBuildError::InvalidAuthorState { effect_key, reason, .. } => {
                    assert_eq!(effect_key, "builtin.picture_in_picture");
                    assert!(reason.contains(hint), "{parameter}: {reason}");
                }
                other => panic!("unexpected error {other:?} for {parameter}"),
            }
        }
    }
}

#[test]
fn picture_in_picture_width_changes_the_hash() {
    use std::hash::Hasher;

    let narrow = instantiate_effect_node(EffectType::PictureInPicture)
        .expect("the picture in picture should instantiate");
    let narrow = build_effect_render_graph(&[narrow], tt(0), TEST_WORKING_SPACE)
        .expect("the documented defaults should compile");
    let narrow = picture_in_picture_op(&narrow).expect("the defaults are not the identity");

    let wide = author_picture_in_picture(&[("width", PropertyValue::Float(0.5))]);
    let wide = build_effect_render_graph(&[wide], tt(0), TEST_WORKING_SPACE)
        .expect("the wider window should compile");
    let wide = picture_in_picture_op(&wide).expect("the wider window is not the identity");
    assert_ne!(wide, narrow, "the authored width reaches the grade");

    let mut narrow_hasher = std::collections::hash_map::DefaultHasher::new();
    EffectRenderOp::PictureInPicture { grade: narrow }.hash_signature(&mut narrow_hasher);
    let mut wide_hasher = std::collections::hash_map::DefaultHasher::new();
    EffectRenderOp::PictureInPicture { grade: wide }.hash_signature(&mut wide_hasher);
    assert_ne!(
        narrow_hasher.finish(),
        wide_hasher.finish(),
        "the width is part of the identity"
    );

    let op = EffectRenderOp::PictureInPicture { grade: wide };
    assert_eq!(
        crate::spatial_pass_for(&op),
        Some(crate::EffectGpuSpatialPass::PictureInPicture { grade: wide }),
        "the authored grade reaches the spatial pass unmodified"
    );
    let (cells, _) = wide.gpu_controls(24, 16);
    assert_eq!(
        cells[1][0], 12.0,
        "the window width resolves at record time"
    );
}

#[test]
fn picture_in_picture_grade_carries_no_frame_extent() {
    use std::hash::Hasher;

    let effect = instantiate_effect_node(EffectType::PictureInPicture)
        .expect("the picture in picture should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the documented defaults should compile");
    let grade = picture_in_picture_op(&graph).expect("the defaults are not the identity");
    assert_eq!(grade, crate::PictureInPictureGrade::documented_defaults());

    let mut first = std::collections::hash_map::DefaultHasher::new();
    grade.hash_state(&mut first);
    let before = first.finish();
    let (small, _) = grade.gpu_controls(24, 16);
    let (large, _) = grade.gpu_controls(1920, 1080);
    assert_eq!(small[0][0], 24.0);
    assert_eq!(large[0][0], 1920.0);
    assert_eq!(small[1][0], 6.0, "24 * 0.25");
    assert_eq!(large[1][0], 480.0, "1920 * 0.25");
    let mut second = std::collections::hash_map::DefaultHasher::new();
    grade.hash_state(&mut second);
    assert_eq!(
        before,
        second.finish(),
        "the authored grade is immutable and carries no frame extent"
    );
}

fn inner_outer_key_op(graph: &EffectRenderGraph) -> Option<crate::InnerOuterKeyGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::InnerOuterKey { grade }, ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::InnerOuterKey { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_inner_outer_key(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::InnerOuterKey)
        .expect("the inner/outer key should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::InnerOuterKey.property_path(parameter),
                value: value.clone(),
            })
            .expect("the inner/outer key parameter should be assignable");
    }
    effect
}

#[test]
fn inner_outer_key_defaults_build_one_spatial_node() {
    let effect = instantiate_effect_node(EffectType::InnerOuterKey)
        .expect("the inner/outer key should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the documented defaults should compile");
    let grade = inner_outer_key_op(&graph)
        .expect("the defaults key the screen colour, so they are never the identity");
    assert_eq!(
        grade,
        crate::InnerOuterKeyGrade::documented_defaults()
            .expect("the documented defaults satisfy the documented range")
    );
    assert!(!grade.is_identity(), "the effect has no identity case");
    assert_eq!(grade.cost(), 4);
    assert_eq!(
        grade.halo(),
        1,
        "no choke and no feather leaves the estimate tap"
    );
    assert_eq!(
        grade.pass_count(),
        3,
        "the texture chain pools three planes"
    );
    assert_eq!(
        grade.draw_pass_count(),
        2,
        "the estimate pass and the composite"
    );
    assert_eq!(graph.nodes.len(), 2, "the source plus one key node");

    let op = EffectRenderOp::InnerOuterKey { grade };
    assert_eq!(op.estimated_cost(), 4);
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        2,
        "the matte chain pings two intermediate planes"
    );
    let pass = crate::spatial_pass_for(&op).expect("the key is a spatial pass");
    assert_eq!(pass, crate::EffectGpuSpatialPass::InnerOuterKey { grade });
    assert_eq!(pass.name(), "inner_outer_key");
    assert_eq!(
        (pass.horizontal_halo(), pass.vertical_halo()),
        (1, 1),
        "the halo covers the estimate tap when both radii are zero"
    );
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        153
    );
}

#[test]
fn inner_outer_key_schema_round_trips_its_nine_parameters() {
    let effect_type = EffectType::InnerOuterKey;
    let properties = default_properties_for(effect_type.clone());
    let defaults = crate::InnerOuterKeyParameters::default();
    let expected = [
        (
            "foreground_colour",
            "前景色",
            ParameterUnit::Unitless,
            PropertyValue::Color(Color {
                r: defaults.foreground_colour[0],
                g: defaults.foreground_colour[1],
                b: defaults.foreground_colour[2],
                a: 1.0,
            }),
        ),
        (
            "background_colour",
            "背景色",
            ParameterUnit::Unitless,
            PropertyValue::Color(Color {
                r: defaults.background_colour[0],
                g: defaults.background_colour[1],
                b: defaults.background_colour[2],
                a: 1.0,
            }),
        ),
        (
            "foreground_point",
            "前景取样点",
            ParameterUnit::Normalized,
            PropertyValue::Vec2(glam::Vec2::new(
                defaults.foreground_point[0],
                defaults.foreground_point[1],
            )),
        ),
        (
            "background_point",
            "背景取样点",
            ParameterUnit::Normalized,
            PropertyValue::Vec2(glam::Vec2::new(
                defaults.background_point[0],
                defaults.background_point[1],
            )),
        ),
        (
            "matte_source",
            "遮罩来源",
            ParameterUnit::Unitless,
            PropertyValue::Enum("foreground".to_string()),
        ),
        (
            "colour_purity",
            "颜色纯度",
            ParameterUnit::Unitless,
            PropertyValue::Enum("loose".to_string()),
        ),
        (
            "choke",
            "收缩扩张",
            ParameterUnit::Pixels,
            PropertyValue::Float(defaults.choke),
        ),
        (
            "feather",
            "边缘羽化",
            ParameterUnit::Pixels,
            PropertyValue::Float(defaults.feather),
        ),
        (
            "despill",
            "去溢色",
            ParameterUnit::Unitless,
            PropertyValue::Int(1),
        ),
    ];
    assert_eq!(expected.len(), 9, "the design authors nine controls");
    assert_eq!(properties.iter().count(), expected.len());
    for (order, (parameter, name, unit, default)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(property.descriptor.schema.unit, *unit);
        assert_eq!(
            property.evaluate(tt(0)),
            *default,
            "{parameter} evaluates to its documented default"
        );
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("内部/外部键")
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }
    let purity = properties
        .property(&effect_type.property_path("colour_purity"))
        .expect("the purity menu should be defined");
    let option_keys = purity
        .descriptor
        .schema
        .enum_options
        .iter()
        .map(|option| option.key.as_str())
        .collect::<Vec<_>>();
    assert_eq!(option_keys, ["loose", "standard", "strict"]);
}

#[test]
fn inner_outer_key_contract_admits_both_modes() {
    use crate::EffectExecutionModes;

    let kind = EffectType::InnerOuterKey;
    let contract = effect_definition(&kind).unwrap().execution_contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
        "the kernel has an f32 reference and a gpu chain"
    );
    assert_eq!(
        contract.roi_propagation,
        EffectRoiPropagation::FullFrame,
        "the estimate samples the frame at an authored point"
    );
    assert_eq!(
        contract.topology,
        crate::EffectGraphTopology::LinearChain,
        "the key reads only the frame it writes"
    );
}

#[test]
fn inner_outer_key_out_of_range_parameter_is_an_author_error() {
    let mut effect = instantiate_effect_node(EffectType::InnerOuterKey)
        .expect("the inner/outer key should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::InnerOuterKey.property_path("choke"),
            value: PropertyValue::Float(25.0),
        })
        .expect_err("a choke above twenty pixels should fail");
    let message = error.to_string();
    assert!(message.contains("inner_outer_key.choke"), "{message}");
    assert!(message.contains("parameter_value_contract"), "{message}");

    for (parameter, value, hint) in [
        ("despill", serde_json::json!(5), "去溢色"),
        ("matte_source", serde_json::json!("sideways"), "遮罩来源"),
        ("colour_purity", serde_json::json!("fuzzy"), "颜色纯度"),
    ] {
        let effect = instantiate_effect_node(EffectType::InnerOuterKey)
            .expect("the inner/outer key should instantiate");
        let mut document = serde_json::to_value(&effect).expect("serialize the node");
        overwrite_static_value(
            &mut document,
            &format!("inner_outer_key.{parameter}"),
            value,
        );
        let result: Result<EffectNode, _> = serde_json::from_value(document);
        if let Ok(effect) = result {
            let error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
                .expect_err("an out-of-range control should fail");
            match error {
                EffectGraphBuildError::InvalidAuthorState { effect_key, reason, .. } => {
                    assert_eq!(effect_key, "builtin.inner_outer_key");
                    assert!(reason.contains(hint), "{parameter}: {reason}");
                }
                other => panic!("unexpected error {other:?} for {parameter}"),
            }
        }
    }
}

#[test]
fn inner_outer_key_changing_the_matte_source_changes_the_hash() {
    use std::hash::Hasher;

    let foreground = instantiate_effect_node(EffectType::InnerOuterKey)
        .expect("the inner/outer key should instantiate");
    let foreground = build_effect_render_graph(&[foreground], tt(0), TEST_WORKING_SPACE)
        .expect("the documented defaults should compile");
    let foreground = inner_outer_key_op(&foreground).expect("the defaults are not the identity");

    let background = author_inner_outer_key(&[(
        "matte_source",
        PropertyValue::Enum("background".to_string()),
    )]);
    let background = build_effect_render_graph(&[background], tt(0), TEST_WORKING_SPACE)
        .expect("the background key should compile");
    let background =
        inner_outer_key_op(&background).expect("the background key is not the identity");
    assert_ne!(background, foreground, "the source reaches the grade");

    let mut foreground_hasher = std::collections::hash_map::DefaultHasher::new();
    EffectRenderOp::InnerOuterKey { grade: foreground }.hash_signature(&mut foreground_hasher);
    let mut background_hasher = std::collections::hash_map::DefaultHasher::new();
    EffectRenderOp::InnerOuterKey { grade: background }.hash_signature(&mut background_hasher);
    assert_ne!(
        foreground_hasher.finish(),
        background_hasher.finish(),
        "the matte source is part of the identity"
    );
}

#[test]
fn inner_outer_key_choking_and_feathering_widen_the_halo() {
    let plain = crate::InnerOuterKeyGrade::documented_defaults()
        .expect("the documented defaults satisfy the documented range");
    assert_eq!(plain.halo(), 1);
    assert_eq!(plain.draw_pass_count(), 2);
    assert_eq!(plain.pass_count(), 3);

    let choked = author_inner_outer_key(&[("choke", PropertyValue::Float(3.0))]);
    let choked = build_effect_render_graph(&[choked], tt(0), TEST_WORKING_SPACE)
        .expect("the choked key should compile");
    let choked = inner_outer_key_op(&choked).expect("the choked key is not the identity");
    assert_eq!(choked.halo(), 4, "ceil(3) + ceil(0) + 1");
    assert_eq!(choked.draw_pass_count(), 4, "two extra choke passes");
    let pass = crate::spatial_pass_for(&EffectRenderOp::InnerOuterKey { grade: choked })
        .expect("the choked key is a spatial pass");
    assert_eq!((pass.horizontal_halo(), pass.vertical_halo()), (4, 4));

    let feathered = author_inner_outer_key(&[
        ("choke", PropertyValue::Float(2.0)),
        ("feather", PropertyValue::Float(5.0)),
    ]);
    let feathered = build_effect_render_graph(&[feathered], tt(0), TEST_WORKING_SPACE)
        .expect("the feathered key should compile");
    let feathered = inner_outer_key_op(&feathered).expect("the feathered key is not the identity");
    assert_eq!(feathered.halo(), 8, "ceil(2) + ceil(5) + 1");
    assert_eq!(
        feathered.draw_pass_count(),
        5,
        "two choke and one feather pass"
    );
}

#[test]
fn inner_outer_key_grade_carries_no_frame_extent() {
    use std::hash::Hasher;

    let effect = instantiate_effect_node(EffectType::InnerOuterKey)
        .expect("the inner/outer key should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the documented defaults should compile");
    let grade = inner_outer_key_op(&graph).expect("the defaults are not the identity");
    assert_eq!(
        grade,
        crate::InnerOuterKeyGrade::documented_defaults()
            .expect("the documented defaults satisfy the documented range")
    );

    let matte_controls = grade.matte_gpu_controls();
    let choke_controls = grade.choke_gpu_controls();
    let composite_controls = grade.composite_gpu_controls();
    let mut first = std::collections::hash_map::DefaultHasher::new();
    grade.hash_state(&mut first);
    let before = first.finish();
    assert_eq!(grade.matte_gpu_controls(), matte_controls);
    assert_eq!(grade.choke_gpu_controls(), choke_controls);
    assert_eq!(grade.composite_gpu_controls(), composite_controls);
    let mut second = std::collections::hash_map::DefaultHasher::new();
    grade.hash_state(&mut second);
    assert_eq!(
        before,
        second.finish(),
        "the authored grade is immutable and carries no frame extent"
    );
}

fn zoom_blur_op(graph: &EffectRenderGraph) -> Option<crate::ZoomBlurGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::ZoomBlur { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::ZoomBlur { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_zoom_blur(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::ZoomBlur).expect("the zoom blur should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::ZoomBlur.property_path(parameter),
                value: value.clone(),
            })
            .expect("the zoom blur parameter should be assignable");
    }
    effect
}

/// The schema defaults differ from the kernel defaults for the three inert
/// group toggles, so the documented authoring state is spelled out here
/// instead of going through `ZoomBlurGrade::documented_defaults`.
fn zoom_blur_schema_defaults() -> crate::ZoomBlurParameters {
    crate::ZoomBlurParameters {
        channel_adjust: true,
        centre_group: true,
        advanced_controls: true,
        ..crate::ZoomBlurParameters::default()
    }
}

#[test]
fn zoom_blur_identity_builds_no_node() {
    let effect = author_zoom_blur(&[("zoom", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("a zero zoom should compile");
    assert!(
        zoom_blur_op(&graph).is_none(),
        "a zero zoom radius leaves the frame untouched"
    );
}

#[test]
fn zoom_blur_defaults_build_one_spatial_op() {
    let effect =
        instantiate_effect_node(EffectType::ZoomBlur).expect("the zoom blur should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the documented defaults should compile");
    let grade = zoom_blur_op(&graph).expect("the defaults are not the identity");
    assert_eq!(grade.parameters(), zoom_blur_schema_defaults());
    assert_eq!(grade.cost(), 3);
    assert_eq!(graph.nodes.len(), 2, "the source plus one zoom node");
    let op = EffectRenderOp::ZoomBlur { grade };
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        0,
        "the zoom pass samples the source plane in place"
    );
    assert_eq!(op.estimated_cost(), 3);
    let pass = crate::spatial_pass_for(&op).expect("the zoom blur is a spatial pass");
    assert_eq!(pass, crate::EffectGpuSpatialPass::ZoomBlur { grade });
    assert_eq!(pass.name(), "zoom_blur");
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        144
    );

    use std::hash::Hasher;
    let mut default_hasher = std::collections::hash_map::DefaultHasher::new();
    op.hash_signature(&mut default_hasher);
    let mut authored_hasher = std::collections::hash_map::DefaultHasher::new();
    EffectRenderOp::ZoomBlur {
        grade: crate::ZoomBlurGrade::new(zoom_blur_schema_defaults())
            .expect("the authored values are in range"),
    }
    .hash_signature(&mut authored_hasher);
    assert_eq!(
        default_hasher.finish(),
        authored_hasher.finish(),
        "the default node hashes like the authored parameters"
    );
}

#[test]
fn zoom_blur_menu_keys_round_trip_through_the_schema() {
    let effect_type = EffectType::ZoomBlur;
    let properties = default_properties_for(effect_type.clone());
    for parameter in [
        "smoothness",
        "zoom",
        "blur_type",
        "centre_exclusion",
        "channel_adjust",
        "relative_red",
        "relative_green",
        "relative_blue",
        "relative_alpha",
        "center_position",
        "x_position",
        "y_position",
        "position",
        "advanced_controls",
        "quality",
        "border_type",
        "follow_sizing",
        "blur_alpha",
    ] {
        assert!(
            properties.property(&effect_type.property_path(parameter)).is_some(),
            "the {parameter} value is authored"
        );
    }
    let blur_type = properties
        .property(&effect_type.property_path("blur_type"))
        .expect("the blur type menu is defined");
    assert_eq!(
        blur_type.evaluate(tt(0)),
        PropertyValue::Enum("realistic".to_owned())
    );
    let options = &blur_type.descriptor.schema.enum_options;
    let keys = ["realistic", "linear"];
    assert_eq!(options.len(), keys.len());
    for (option, key) in options.iter().zip(keys) {
        assert_eq!(option.key, key);
        assert_eq!(
            option.message_id,
            format!("builtin.zoom_blur.blur_type.{key}")
        );
    }
    for (key, blur_type) in [
        ("realistic", crate::ZoomBlurType::Realistic),
        ("linear", crate::ZoomBlurType::Linear),
    ] {
        assert_eq!(crate::ZoomBlurType::from_key(key), Some(blur_type));
        assert_eq!(blur_type.as_key(), key);
    }
    assert_eq!(crate::ZoomBlurType::Realistic.label(), "真实");
    assert_eq!(crate::ZoomBlurType::Linear.label(), "线性");

    let quality = properties
        .property(&effect_type.property_path("quality"))
        .expect("the quality menu is defined");
    assert_eq!(
        quality.evaluate(tt(0)),
        PropertyValue::Enum("better".to_owned())
    );
    let options = &quality.descriptor.schema.enum_options;
    let keys = ["better", "faster"];
    assert_eq!(options.len(), keys.len());
    for (option, key) in options.iter().zip(keys) {
        assert_eq!(option.key, key);
        assert_eq!(
            option.message_id,
            format!("builtin.zoom_blur.quality.{key}")
        );
    }
    assert_eq!(crate::ZoomBlurQuality::Better.label(), "更好");
    assert_eq!(crate::ZoomBlurQuality::Faster.label(), "更快");

    let border_type = properties
        .property(&effect_type.property_path("border_type"))
        .expect("the border menu is defined");
    assert_eq!(
        border_type.evaluate(tt(0)),
        PropertyValue::Enum("replicate".to_owned())
    );
    let options = &border_type.descriptor.schema.enum_options;
    let keys = ["replicate", "mirror", "black", "white"];
    assert_eq!(options.len(), keys.len());
    for (option, key) in options.iter().zip(keys) {
        assert_eq!(option.key, key);
        assert_eq!(
            option.message_id,
            format!("builtin.zoom_blur.border_type.{key}")
        );
    }
    assert_eq!(crate::ZoomBlurBorder::Replicate.label(), "复制边缘");
    assert_eq!(crate::ZoomBlurBorder::White.label(), "白色");
}

#[test]
fn zoom_blur_contract_admits_both_modes() {
    use crate::EffectExecutionModes;

    let kind = EffectType::ZoomBlur;
    let contract = effect_definition(&kind).unwrap().execution_contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
        "the kernel has an f32 reference and a gpu pass"
    );
    assert_eq!(
        contract.roi_propagation,
        EffectRoiPropagation::FullFrame,
        "the rays can reach the frame diagonal"
    );
}

#[test]
fn zoom_blur_out_of_range_parameter_is_an_author_error() {
    let mut effect =
        instantiate_effect_node(EffectType::ZoomBlur).expect("the zoom blur should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::ZoomBlur.property_path("zoom"),
            value: PropertyValue::Float(2.0),
        })
        .expect_err("a zoom above one should fail");
    let message = error.to_string();
    assert!(message.contains("zoom_blur.zoom"), "{message}");
    assert!(message.contains("parameter_value_contract"), "{message}");

    // A value the property contract cannot see because it is authored
    // through the serialized document is rejected by the kernel instead.
    let effect =
        instantiate_effect_node(EffectType::ZoomBlur).expect("the zoom blur should instantiate");
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(&mut document, "zoom_blur.zoom", serde_json::json!(2.0));
    let result: Result<EffectNode, _> = serde_json::from_value(document);
    if let Ok(effect) = result {
        let error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect_err("a zoom above one should fail");
        match error {
            EffectGraphBuildError::InvalidAuthorState { effect_key, reason, .. } => {
                assert_eq!(effect_key, "builtin.zoom_blur");
                assert!(reason.contains("zoom"), "{reason}");
            }
            other => panic!("unexpected error {other:?} for {effect_id}"),
        }
    }
}

#[test]
fn zoom_blur_lowering_carries_the_authored_grade() {
    let effect = author_zoom_blur(&[
        ("smoothness", PropertyValue::Float(0.75)),
        ("zoom", PropertyValue::Float(0.6)),
        ("blur_type", PropertyValue::Enum("linear".to_owned())),
        ("centre_exclusion", PropertyValue::Float(0.2)),
        ("channel_adjust", PropertyValue::Bool(false)),
        ("relative_red", PropertyValue::Float(0.25)),
        ("relative_green", PropertyValue::Float(0.5)),
        ("relative_blue", PropertyValue::Float(0.75)),
        ("relative_alpha", PropertyValue::Float(0.3)),
        ("center_position", PropertyValue::Bool(true)),
        ("x_position", PropertyValue::Float(0.2)),
        ("y_position", PropertyValue::Float(0.8)),
        ("position", PropertyValue::Vec2(glam::Vec2::new(0.1, 0.9))),
        ("advanced_controls", PropertyValue::Bool(true)),
        ("quality", PropertyValue::Enum("faster".to_owned())),
        ("border_type", PropertyValue::Enum("mirror".to_owned())),
        ("follow_sizing", PropertyValue::Bool(false)),
        ("blur_alpha", PropertyValue::Bool(false)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored zoom blur should compile");
    let grade = zoom_blur_op(&graph).expect("the authored zoom blur is not the identity");
    let parameters = grade.parameters();
    assert_eq!(parameters.smoothness, 0.75);
    assert_eq!(parameters.zoom, 0.6);
    assert_eq!(parameters.blur_type, crate::ZoomBlurType::Linear);
    assert_eq!(parameters.centre_exclusion, 0.2);
    assert!(!parameters.channel_adjust);
    assert_eq!(parameters.relative_red, 0.25);
    assert_eq!(parameters.relative_green, 0.5);
    assert_eq!(parameters.relative_blue, 0.75);
    assert_eq!(parameters.relative_alpha, 0.3);
    assert!(parameters.centre_group);
    assert_eq!(parameters.x_position, 0.2);
    assert_eq!(parameters.y_position, 0.8);
    assert_eq!(parameters.position, [0.1, 0.9]);
    assert!(parameters.advanced_controls);
    assert_eq!(parameters.quality, crate::ZoomBlurQuality::Faster);
    assert_eq!(parameters.border_type, crate::ZoomBlurBorder::Mirror);
    assert!(!parameters.follow_sizing);
    assert!(!parameters.blur_alpha);

    let op = EffectRenderOp::ZoomBlur { grade };
    assert_eq!(
        crate::spatial_pass_for(&op),
        Some(crate::EffectGpuSpatialPass::ZoomBlur { grade }),
        "the authored grade reaches the spatial pass unmodified"
    );
    match crate::gpu_plan::lower_point_op(graph.nodes[1].id, &op) {
        Err(crate::gpu_plan::EffectGpuPlanBlocker::UnsupportedOperation { op: name, .. }) => {
            assert_eq!(name, "zoom_blur", "the spatial pass is refused by name");
        }
        other => panic!("unexpected point lowering {other:?}"),
    }
}

fn page_turn_op(graph: &EffectRenderGraph) -> Option<crate::PageTurnGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::PageTurn { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::PageTurn { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_page_turn(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::PageTurn).expect("the page turn should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::PageTurn.property_path(parameter),
                value: value.clone(),
            })
            .expect("the page turn parameter should be assignable");
    }
    effect
}

#[test]
fn page_turn_defaults_build_one_spatial_op() {
    let effect =
        instantiate_effect_node(EffectType::PageTurn).expect("the page turn should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the documented defaults should compile");
    let grade = page_turn_op(&graph).expect("the defaults are never the identity");
    assert_eq!(grade.parameters(), crate::PageTurnParameters::default());
    assert_eq!(grade.cost(), 3);
    assert_eq!(graph.nodes.len(), 2, "the source plus one fold node");
    let op = EffectRenderOp::PageTurn { grade };
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        0,
        "the fold pass samples the source plane in place"
    );
    assert_eq!(op.estimated_cost(), 3);
    let pass = crate::spatial_pass_for(&op).expect("the page turn is a spatial pass");
    assert_eq!(pass, crate::EffectGpuSpatialPass::PageTurn { grade });
    assert_eq!(pass.name(), "page_turn");
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        145
    );

    use std::hash::Hasher;
    let mut default_hasher = std::collections::hash_map::DefaultHasher::new();
    op.hash_signature(&mut default_hasher);
    let mut authored_hasher = std::collections::hash_map::DefaultHasher::new();
    EffectRenderOp::PageTurn { grade: crate::PageTurnGrade::documented_defaults() }
        .hash_signature(&mut authored_hasher);
    assert_eq!(
        default_hasher.finish(),
        authored_hasher.finish(),
        "the default node hashes like the documented defaults"
    );
}

#[test]
fn page_turn_menu_keys_round_trip_through_the_schema() {
    let effect_type = EffectType::PageTurn;
    let properties = default_properties_for(effect_type.clone());
    for parameter in [
        "controls",
        "fold_position",
        "fold_direction",
        "fold_radius",
        "light_direction",
        "render",
        "back_page",
        "back_opacity",
        "paper_colour",
    ] {
        assert!(
            properties.property(&effect_type.property_path(parameter)).is_some(),
            "the {parameter} value is authored"
        );
    }

    let controls = properties
        .property(&effect_type.property_path("controls"))
        .expect("the controls menu is defined");
    assert_eq!(
        controls.evaluate(tt(0)),
        PropertyValue::Enum("bottom_right".to_owned())
    );
    let options = &controls.descriptor.schema.enum_options;
    let keys = [
        "classic",
        "top_left",
        "top_right",
        "bottom_left",
        "bottom_right",
    ];
    assert_eq!(options.len(), keys.len());
    for (option, key) in options.iter().zip(keys) {
        assert_eq!(option.key, key);
        assert_eq!(
            option.message_id,
            format!("builtin.page_turn.controls.{key}")
        );
    }
    for (key, controls) in [
        ("classic", crate::PageTurnControls::Classic),
        ("top_left", crate::PageTurnControls::TopLeft),
        ("top_right", crate::PageTurnControls::TopRight),
        ("bottom_left", crate::PageTurnControls::BottomLeft),
        ("bottom_right", crate::PageTurnControls::BottomRight),
    ] {
        assert_eq!(crate::PageTurnControls::from_key(key), Some(controls));
        assert_eq!(controls.as_key(), key);
    }
    assert_eq!(crate::PageTurnControls::Classic.label(), "经典界面");
    assert_eq!(crate::PageTurnControls::BottomRight.label(), "右下角");

    let render = properties
        .property(&effect_type.property_path("render"))
        .expect("the render menu is defined");
    assert_eq!(
        render.evaluate(tt(0)),
        PropertyValue::Enum("front_and_back".to_owned())
    );
    let options = &render.descriptor.schema.enum_options;
    let keys = ["front_and_back", "back_page", "front_page"];
    assert_eq!(options.len(), keys.len());
    for (option, key) in options.iter().zip(keys) {
        assert_eq!(option.key, key);
        assert_eq!(option.message_id, format!("builtin.page_turn.render.{key}"));
    }
    for (key, render) in [
        ("front_and_back", crate::PageTurnRender::FrontAndBack),
        ("back_page", crate::PageTurnRender::BackPage),
        ("front_page", crate::PageTurnRender::FrontPage),
    ] {
        assert_eq!(crate::PageTurnRender::from_key(key), Some(render));
        assert_eq!(render.as_key(), key);
    }
    assert_eq!(crate::PageTurnRender::FrontAndBack.label(), "正面与背面");
    assert_eq!(crate::PageTurnRender::FrontPage.label(), "正面");
}

#[test]
fn page_turn_contract_admits_both_modes() {
    use crate::EffectExecutionModes;

    let kind = EffectType::PageTurn;
    let contract = effect_definition(&kind).unwrap().execution_contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
        "the kernel has an f32 reference and a gpu pass"
    );
    assert_eq!(
        contract.roi_propagation,
        EffectRoiPropagation::FullFrame,
        "the fold can sample anywhere in the frame"
    );
}

#[test]
fn page_turn_out_of_range_parameter_is_an_author_error() {
    let mut effect =
        instantiate_effect_node(EffectType::PageTurn).expect("the page turn should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::PageTurn.property_path("fold_radius"),
            value: PropertyValue::Float(2000.0),
        })
        .expect_err("a fold radius above one thousand should fail");
    let message = error.to_string();
    assert!(message.contains("page_turn.fold_radius"), "{message}");
    assert!(message.contains("parameter_value_contract"), "{message}");

    // A value the property contract cannot see because it is authored
    // through the serialized document is rejected by the kernel instead.
    let effect =
        instantiate_effect_node(EffectType::PageTurn).expect("the page turn should instantiate");
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(
        &mut document,
        "page_turn.fold_radius",
        serde_json::json!(2000.0),
    );
    let result: Result<EffectNode, _> = serde_json::from_value(document);
    if let Ok(effect) = result {
        let error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect_err("a fold radius above one thousand should fail");
        match error {
            EffectGraphBuildError::InvalidAuthorState { effect_key, reason, .. } => {
                assert_eq!(effect_key, "builtin.page_turn");
                assert!(reason.contains("fold_radius"), "{reason}");
            }
            other => panic!("unexpected error {other:?} for {effect_id}"),
        }
    }
}

#[test]
fn page_turn_lowering_carries_the_authored_grade() {
    let effect = author_page_turn(&[
        ("controls", PropertyValue::Enum("top_left".to_owned())),
        (
            "fold_position",
            PropertyValue::Vec2(glam::Vec2::new(0.25, 0.75)),
        ),
        ("fold_direction", PropertyValue::Float(-120.0)),
        ("fold_radius", PropertyValue::Float(80.0)),
        ("light_direction", PropertyValue::Float(45.0)),
        ("render", PropertyValue::Enum("back_page".to_owned())),
        ("back_page", PropertyValue::Float(12.0)),
        ("back_opacity", PropertyValue::Float(40.0)),
        (
            "paper_colour",
            PropertyValue::Color(Color { r: 0.5, g: 0.6, b: 0.7, a: 1.0 }),
        ),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored page turn should compile");
    let grade = page_turn_op(&graph).expect("the authored page turn is never built as absent");
    let parameters = grade.parameters();
    assert_eq!(parameters.controls, crate::PageTurnControls::TopLeft);
    assert_eq!(parameters.fold_position, [0.25, 0.75]);
    assert_eq!(parameters.fold_direction, -120.0);
    assert_eq!(parameters.fold_radius, 80.0);
    assert_eq!(parameters.light_direction, 45.0);
    assert_eq!(parameters.render, crate::PageTurnRender::BackPage);
    assert_eq!(parameters.back_page, 12.0);
    assert_eq!(parameters.back_opacity, 40.0);
    assert_eq!(parameters.paper_colour, [0.5, 0.6, 0.7]);

    let op = EffectRenderOp::PageTurn { grade };
    assert_eq!(
        crate::spatial_pass_for(&op),
        Some(crate::EffectGpuSpatialPass::PageTurn { grade }),
        "the authored grade reaches the spatial pass unmodified"
    );
    match crate::gpu_plan::lower_point_op(graph.nodes[1].id, &op) {
        Err(crate::gpu_plan::EffectGpuPlanBlocker::UnsupportedOperation { op: name, .. }) => {
            assert_eq!(name, "page_turn", "the spatial pass is refused by name");
        }
        other => panic!("unexpected point lowering {other:?}"),
    }
}

#[test]
fn page_turn_light_direction_changes_the_hash() {
    let build = |light_direction: f32| {
        let effect =
            author_page_turn(&[("light_direction", PropertyValue::Float(light_direction))]);
        let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect("the authored page turn should compile");
        EffectRenderOp::PageTurn {
            grade: page_turn_op(&graph).expect("the page turn is never the identity"),
        }
    };
    use std::hash::Hasher;
    let mut left = std::collections::hash_map::DefaultHasher::new();
    build(30.0).hash_signature(&mut left);
    let mut right = std::collections::hash_map::DefaultHasher::new();
    build(-30.0).hash_signature(&mut right);
    assert_ne!(
        left.finish(),
        right.finish(),
        "the light direction is part of the render identity"
    );
}

fn difference_matte_node(
    graph: &EffectRenderGraph,
) -> Option<(
    crate::DifferenceMatteGrade,
    crate::AuxiliaryRole,
    crate::AuxiliarySampling,
    crate::EffectGraphNodeId,
)> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::AuxiliaryEffect {
            op: EffectRenderOp::DifferenceMatte { grade },
            auxiliary,
            role,
            sampling,
            ..
        } => Some((*grade, *role, *sampling, *auxiliary)),
        _ => None,
    })
}

fn author_difference_matte(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::DifferenceMatte)
        .expect("the difference matte should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::DifferenceMatte.property_path(parameter),
                value: value.clone(),
            })
            .expect("the difference matte parameter should be assignable");
    }
    effect
}

#[test]
fn difference_matte_defaults_build_one_auxiliary_node() {
    let effect = instantiate_effect_node(EffectType::DifferenceMatte)
        .expect("the difference matte should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the documented defaults should compile");
    let (grade, role, sampling, auxiliary) =
        difference_matte_node(&graph).expect("the defaults key against a reference");
    assert_eq!(grade, crate::DifferenceMatteGrade::documented_defaults());
    assert_eq!(
        role,
        crate::AuxiliaryRole::Layer,
        "the reference is a complete picture, not a coverage matte"
    );
    assert_eq!(
        sampling,
        crate::AuxiliarySampling::FRAME_TRANSFORM_LINEAR_CLAMP,
        "the reference is sampled through the delivery transform, bilinearly"
    );
    match &graph.node(auxiliary).expect("the reference input exists").kind {
        EffectGraphNodeKind::ExternalInput { slot, .. } => {
            assert_eq!(
                *slot,
                crate::DEFAULT_LAYER,
                "the layer slot names the input"
            );
        }
        other => panic!("unexpected reference input {other:?}"),
    }
    let op = EffectRenderOp::DifferenceMatte { grade };
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        2,
        "one straight source snapshot and one horizontal difference plane"
    );
    assert_eq!(op.estimated_cost(), 3);
    assert_eq!(
        crate::spatial_pass_for(&op),
        None,
        "a unary node has no bound reference to lower"
    );
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        146
    );
    let pass = crate::gpu_pipeline::lower_auxiliary_spatial_pass(
        &op,
        crate::AuxiliaryRole::Layer,
        crate::AuxiliarySampling::FRAME_TRANSFORM_LINEAR_CLAMP,
        Some(crate::DEFAULT_LAYER),
        false,
    )
    .expect("the auxiliary lowering carries the difference kernel");
    assert_eq!(pass.name(), "difference_matte");
    assert_eq!((pass.horizontal_halo(), pass.vertical_halo()), (1, 1));
    assert_eq!(pass.auxiliary_slot(), Some(Some(crate::DEFAULT_LAYER)));
    assert!(matches!(
        pass,
        crate::EffectGpuSpatialPass::DifferenceMatte { .. }
    ));

    use std::hash::Hasher;
    let mut default_hasher = std::collections::hash_map::DefaultHasher::new();
    op.hash_signature(&mut default_hasher);
    let mut authored_hasher = std::collections::hash_map::DefaultHasher::new();
    EffectRenderOp::DifferenceMatte {
        grade: crate::DifferenceMatteGrade::documented_defaults(),
    }
    .hash_signature(&mut authored_hasher);
    assert_eq!(
        default_hasher.finish(),
        authored_hasher.finish(),
        "the default node hashes like the documented defaults"
    );
}

#[test]
fn difference_matte_menu_keys_round_trip_through_the_schema() {
    let effect_type = EffectType::DifferenceMatte;
    let properties = default_properties_for(effect_type.clone());
    for parameter in ["layer", "size_mode", "tolerance", "softness", "blur"] {
        assert!(
            properties.property(&effect_type.property_path(parameter)).is_some(),
            "the {parameter} value is authored"
        );
    }
    let layer = properties
        .property(&effect_type.property_path("layer"))
        .expect("the layer slot is defined");
    assert_eq!(layer.evaluate(tt(0)), PropertyValue::Int(6));
    assert_eq!(layer.descriptor.display_name, "参考图层");
    assert_eq!(
        layer.descriptor.ui_metadata.group_name.as_deref(),
        Some("差值遮罩")
    );
    assert_eq!(layer.descriptor.schema.unit, ParameterUnit::Unitless);

    let size_mode = properties
        .property(&effect_type.property_path("size_mode"))
        .expect("the size mode menu is defined");
    assert_eq!(
        size_mode.evaluate(tt(0)),
        PropertyValue::Enum("stretch".to_owned())
    );
    let options = &size_mode.descriptor.schema.enum_options;
    let keys = ["stretch", "center_crop"];
    assert_eq!(options.len(), keys.len());
    for (option, key) in options.iter().zip(keys) {
        assert_eq!(option.key, key);
        assert_eq!(
            option.message_id,
            format!("mondrian.effect.difference_matte.size_mode.{key}")
        );
    }
    for (key, mode) in [
        ("stretch", crate::DifferenceMatteSizeMode::Stretch),
        ("center_crop", crate::DifferenceMatteSizeMode::CenterCrop),
    ] {
        assert_eq!(crate::DifferenceMatteSizeMode::from_key(key), Some(mode));
        assert_eq!(mode.as_key(), key);
    }
    assert_eq!(crate::DifferenceMatteSizeMode::Stretch.label(), "拉伸适配");
    assert_eq!(
        crate::DifferenceMatteSizeMode::CenterCrop.label(),
        "中心裁剪"
    );

    let tolerance = properties
        .property(&effect_type.property_path("tolerance"))
        .expect("the tolerance is defined");
    assert_eq!(tolerance.evaluate(tt(0)), PropertyValue::Float(15.0));
    assert_eq!(tolerance.descriptor.schema.unit, ParameterUnit::Percent);
    let softness = properties
        .property(&effect_type.property_path("softness"))
        .expect("the softness is defined");
    assert_eq!(softness.evaluate(tt(0)), PropertyValue::Float(0.0));
    assert_eq!(softness.descriptor.schema.unit, ParameterUnit::Percent);
    let blur = properties
        .property(&effect_type.property_path("blur"))
        .expect("the blur is defined");
    assert_eq!(blur.evaluate(tt(0)), PropertyValue::Float(0.0));
    assert_eq!(blur.descriptor.schema.unit, ParameterUnit::Pixels);
}

#[test]
fn difference_matte_contract_admits_both_modes() {
    use crate::EffectExecutionModes;

    let kind = EffectType::DifferenceMatte;
    let contract = effect_definition(&kind).unwrap().execution_contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
        "the kernel has an f32 reference and a gpu pass"
    );
    assert_eq!(
        contract.roi_propagation,
        EffectRoiPropagation::FullFrame,
        "the box average can read any neighbour of the frame"
    );
}

#[test]
fn difference_matte_out_of_range_parameters_are_author_errors() {
    let builtin_key = "builtin.difference_matte";
    for (parameter, value, needle) in [
        ("layer", serde_json::json!(20), "19"),
        ("blur", serde_json::json!(1001.0), "blur"),
    ] {
        let effect = instantiate_effect_node(EffectType::DifferenceMatte)
            .expect("the difference matte should instantiate");
        let effect_id = effect.id;
        let mut document = serde_json::to_value(&effect).expect("serialize the node");
        overwrite_static_value(
            &mut document,
            &format!("difference_matte.{parameter}"),
            value,
        );
        let result: Result<EffectNode, _> = serde_json::from_value(document);
        if let Ok(effect) = result {
            let error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
                .expect_err("an out-of-range parameter should fail");
            match error {
                EffectGraphBuildError::InvalidAuthorState { effect_key, reason, .. } => {
                    assert_eq!(effect_key, builtin_key);
                    assert!(reason.contains(needle), "{reason}");
                }
                other => panic!("unexpected error {other:?} for {effect_id}"),
            }
        }
    }
}

#[test]
fn difference_matte_tolerance_changes_the_hash() {
    let build = |tolerance: f32| {
        let effect = author_difference_matte(&[("tolerance", PropertyValue::Float(tolerance))]);
        let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect("the authored difference matte should compile");
        let (grade, ..) =
            difference_matte_node(&graph).expect("the matte is never built as absent");
        EffectRenderOp::DifferenceMatte { grade }
    };
    use std::hash::Hasher;
    let mut left = std::collections::hash_map::DefaultHasher::new();
    build(15.0).hash_signature(&mut left);
    let mut right = std::collections::hash_map::DefaultHasher::new();
    build(45.0).hash_signature(&mut right);
    assert_ne!(
        left.finish(),
        right.finish(),
        "the tolerance is part of the render identity"
    );
}

#[test]
fn difference_matte_size_mode_selects_the_auxiliary_sampling() {
    let build = |mode: &str| {
        let effect =
            author_difference_matte(&[("size_mode", PropertyValue::Enum(mode.to_owned()))]);
        let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect("the authored difference matte should compile");
        let (_, role, sampling, _) =
            difference_matte_node(&graph).expect("the matte is never built as absent");
        (role, sampling)
    };
    let (stretch_role, stretch) = build("stretch");
    let (crop_role, crop) = build("center_crop");
    assert_eq!(stretch_role, crate::AuxiliaryRole::Layer);
    assert_eq!(crop_role, crate::AuxiliaryRole::Layer);
    assert_eq!(
        stretch,
        crate::AuxiliarySampling::FRAME_TRANSFORM_LINEAR_CLAMP
    );
    assert_eq!(
        crop,
        crate::AuxiliarySampling::new(
            crate::AuxiliaryCoordinateMapping::FrameTransform,
            crate::AuxiliaryFilter::Linear,
            crate::AuxiliaryOutOfBounds::Transparent,
        )
    );
    assert_ne!(
        stretch, crop,
        "the size mode changes how the reference is read"
    );
}

#[test]
fn difference_matte_blur_widens_the_halo_and_keeps_the_slot() {
    let effect = author_difference_matte(&[
        ("layer", PropertyValue::Int(12)),
        ("size_mode", PropertyValue::Enum("center_crop".to_owned())),
        ("tolerance", PropertyValue::Float(35.0)),
        ("softness", PropertyValue::Float(20.0)),
        ("blur", PropertyValue::Float(10.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored difference matte should compile");
    let (grade, role, sampling, auxiliary) =
        difference_matte_node(&graph).expect("the authored matte is never absent");
    assert_eq!(grade.layer(), 12);
    assert_eq!(
        grade.size_mode(),
        crate::DifferenceMatteSizeMode::CenterCrop
    );
    assert_eq!(grade.tolerance(), 35.0);
    assert_eq!(grade.softness(), 20.0);
    assert_eq!(grade.blur(), 10.0);
    assert_eq!(role, crate::AuxiliaryRole::Layer);
    assert_eq!(
        sampling,
        crate::AuxiliarySampling::new(
            crate::AuxiliaryCoordinateMapping::FrameTransform,
            crate::AuxiliaryFilter::Linear,
            crate::AuxiliaryOutOfBounds::Transparent,
        ),
        "a crop window outside the reference reads transparent, not the border texel"
    );
    match &graph.node(auxiliary).expect("the reference input exists").kind {
        EffectGraphNodeKind::ExternalInput { slot, .. } => assert_eq!(*slot, 12),
        other => panic!("unexpected reference input {other:?}"),
    }
    let op = EffectRenderOp::DifferenceMatte { grade };
    let pass = crate::gpu_pipeline::lower_auxiliary_spatial_pass(
        &op,
        crate::AuxiliaryRole::Layer,
        sampling,
        Some(12),
        false,
    )
    .expect("the authored grade reaches the auxiliary lowering");
    assert_eq!((pass.horizontal_halo(), pass.vertical_halo()), (11, 11));
    assert_eq!(
        grade.gpu_controls(),
        ([0.35, 0.2, 2.0, 0.0], [10.0, 1.0 / 21.0, 0.0, 12.0])
    );

    use std::hash::Hasher;
    let mut left = std::collections::hash_map::DefaultHasher::new();
    op.hash_signature(&mut left);
    let mut right = std::collections::hash_map::DefaultHasher::new();
    EffectRenderOp::DifferenceMatte {
        grade: crate::DifferenceMatteGrade::documented_defaults(),
    }
    .hash_signature(&mut right);
    assert_ne!(
        left.finish(),
        right.finish(),
        "the authored layer and matte controls are part of the render identity"
    );
}

fn blend_node(
    graph: &EffectRenderGraph,
) -> Option<(
    crate::BlendGrade,
    crate::AuxiliaryRole,
    crate::AuxiliarySampling,
    crate::EffectGraphNodeId,
)> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::AuxiliaryEffect {
            op: EffectRenderOp::Blend { grade },
            auxiliary,
            role,
            sampling,
            ..
        } => Some((*grade, *role, *sampling, *auxiliary)),
        _ => None,
    })
}

fn author_blend(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Blend).expect("the blend should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Blend.property_path(parameter),
                value: value.clone(),
            })
            .expect("the blend parameter should be assignable");
    }
    effect
}

#[test]
fn blend_defaults_compile_to_identity() {
    let effect = instantiate_effect_node(EffectType::Blend).expect("registered Blend definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate default Blend");

    assert!(
        blend_node(&graph).is_none(),
        "layer 0 means no second layer, so the defaults are the identity"
    );

    let effect = author_blend(&[
        ("layer", PropertyValue::Int(6)),
        ("blend_with_original", PropertyValue::Float(1.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate a full mix with the original");
    assert!(
        blend_node(&graph).is_none(),
        "a full mix keeps the primary, so no node is needed"
    );
}

#[test]
fn blend_layer_builds_one_auxiliary_node() {
    let effect = author_blend(&[
        ("layer", PropertyValue::Int(6)),
        ("blend_with_original", PropertyValue::Float(0.25)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored blend should compile");
    let (grade, role, sampling, auxiliary) =
        blend_node(&graph).expect("the authored layer should key a second raster");
    assert_eq!(
        grade,
        crate::BlendGrade::new(
            6,
            crate::BlendMode::ColorOnly,
            0.25,
            crate::BlendSizeMode::Stretch
        )
        .expect("the authored controls are within range")
    );
    assert_eq!(
        role,
        crate::AuxiliaryRole::Layer,
        "the layer is a complete picture, not a coverage matte"
    );
    assert_eq!(
        sampling,
        crate::AuxiliarySampling::FRAME_TRANSFORM_LINEAR_CLAMP,
        "a stretch samples the layer through the delivery transform"
    );
    match &graph.node(auxiliary).expect("the layer input exists").kind {
        EffectGraphNodeKind::ExternalInput { slot, .. } => {
            assert_eq!(*slot, 6, "the layer slot names the input");
        }
        other => panic!("unexpected layer input {other:?}"),
    }
    let op = EffectRenderOp::Blend { grade };
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        0,
        "the kernel reads the bound raster directly"
    );
    assert_eq!(op.estimated_cost(), 1);
    assert_eq!(
        crate::spatial_pass_for(&op),
        None,
        "a unary node has no bound layer to lower"
    );
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        147
    );
    let pass = crate::gpu_pipeline::lower_auxiliary_spatial_pass(
        &op,
        crate::AuxiliaryRole::Layer,
        sampling,
        Some(6),
        false,
    )
    .expect("the auxiliary lowering carries the blend kernel");
    assert_eq!(pass.name(), "blend");
    assert_eq!((pass.horizontal_halo(), pass.vertical_halo()), (0, 0));
    assert_eq!(pass.auxiliary_slot(), Some(Some(6)));
    assert!(matches!(pass, crate::EffectGpuSpatialPass::Blend { .. }));
}

#[test]
fn blend_menu_keys_round_trip_through_the_schema() {
    let effect_type = EffectType::Blend;
    let properties = default_properties_for(effect_type.clone());
    for parameter in ["layer", "mode", "blend_with_original", "size_mode"] {
        let property = properties
            .property(&effect_type.property_path(parameter))
            .unwrap_or_else(|| panic!("the {parameter} value is authored"));
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("混合"),
            "the {parameter} control sits in the blend group"
        );
        assert_eq!(
            property.descriptor.schema.unit,
            ParameterUnit::Unitless,
            "the {parameter} control is unitless"
        );
    }
    let layer = properties
        .property(&effect_type.property_path("layer"))
        .expect("the layer slot is defined");
    assert_eq!(layer.evaluate(tt(0)), PropertyValue::Int(0));
    assert_eq!(layer.descriptor.display_name, "与图层混合");

    let mode = properties
        .property(&effect_type.property_path("mode"))
        .expect("the mode menu is defined");
    assert_eq!(
        mode.evaluate(tt(0)),
        PropertyValue::Enum("color_only".to_owned())
    );
    assert_eq!(mode.descriptor.display_name, "模式");
    let keys = [
        "color_only",
        "tint_only",
        "darken_only",
        "lighten_only",
        "crossfade",
    ];
    let labels = ["仅颜色", "仅色调", "仅变暗", "仅变亮", "交叉淡化"];
    let options = &mode.descriptor.schema.enum_options;
    assert_eq!(options.len(), keys.len());
    for ((option, key), label) in options.iter().zip(keys).zip(labels) {
        assert_eq!(option.key, key);
        assert_eq!(option.display_name, label);
        assert_eq!(
            option.message_id,
            format!("mondrian.effect.blend.mode.{key}")
        );
        let mode = crate::BlendMode::from_key(key).expect("every menu key round trips");
        assert_eq!(mode.as_key(), key);
    }

    let mix = properties
        .property(&effect_type.property_path("blend_with_original"))
        .expect("the mix with the original is defined");
    assert_eq!(mix.evaluate(tt(0)), PropertyValue::Float(1.0));
    assert_eq!(mix.descriptor.display_name, "与原始图像混合");

    let size_mode = properties
        .property(&effect_type.property_path("size_mode"))
        .expect("the size mode menu is defined");
    assert_eq!(
        size_mode.evaluate(tt(0)),
        PropertyValue::Enum("stretch".to_owned())
    );
    assert_eq!(size_mode.descriptor.display_name, "如果图层大小不同");
    let keys = ["stretch", "center_crop"];
    let labels = ["拉伸适配", "中心裁剪"];
    let options = &size_mode.descriptor.schema.enum_options;
    assert_eq!(options.len(), keys.len());
    for ((option, key), label) in options.iter().zip(keys).zip(labels) {
        assert_eq!(option.key, key);
        assert_eq!(option.display_name, label);
        assert_eq!(
            option.message_id,
            format!("mondrian.effect.blend.size_mode.{key}")
        );
        let size_mode = crate::BlendSizeMode::from_key(key).expect("the size key round trips");
        assert_eq!(size_mode.as_key(), key);
    }
}

#[test]
fn blend_contract_admits_both_modes() {
    use crate::EffectExecutionModes;

    let contract = effect_definition(&EffectType::Blend)
        .expect("registered Blend definition")
        .execution_contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
        "the kernel has an f32 reference and a gpu pass"
    );
    assert_eq!(
        contract.roi_propagation,
        crate::EffectRoiPropagation::PixelLocal,
        "both rasters are sampled at the same output coordinate"
    );
    assert_eq!(
        contract.topology,
        crate::EffectGraphTopology::GeneralDag,
        "the effect reads a second input"
    );
}

#[test]
fn blend_out_of_range_parameters_are_author_errors() {
    let builtin_key = "builtin.blend";
    for (parameter, value, needle) in [
        ("layer", serde_json::json!(20), "19"),
        (
            "blend_with_original",
            serde_json::json!(1.5),
            "blend_with_original",
        ),
    ] {
        let effect =
            instantiate_effect_node(EffectType::Blend).expect("the blend should instantiate");
        let effect_id = effect.id;
        let mut document = serde_json::to_value(&effect).expect("serialize the node");
        overwrite_static_value(&mut document, &format!("blend.{parameter}"), value);
        let result: Result<EffectNode, _> = serde_json::from_value(document);
        if let Ok(effect) = result {
            let error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
                .expect_err("an out-of-range parameter should fail");
            match error {
                EffectGraphBuildError::InvalidAuthorState { effect_key, reason, .. } => {
                    assert_eq!(effect_key, builtin_key);
                    assert!(reason.contains(needle), "{reason}");
                    assert!(reason.starts_with("混合的"), "{reason}");
                }
                other => panic!("unexpected error {other:?} for {effect_id}"),
            }
        }
    }
}

#[test]
fn blend_center_crop_selects_transparent_sampling() {
    let effect = author_blend(&[
        ("layer", PropertyValue::Int(6)),
        ("blend_with_original", PropertyValue::Float(0.5)),
        ("size_mode", PropertyValue::Enum("center_crop".to_owned())),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored blend should compile");
    let (grade, role, sampling, auxiliary) =
        blend_node(&graph).expect("the authored layer should build the node");
    assert_eq!(grade.size_mode(), crate::BlendSizeMode::CenterCrop);
    assert_eq!(role, crate::AuxiliaryRole::Layer);
    assert_eq!(
        sampling,
        crate::AuxiliarySampling::new(
            crate::AuxiliaryCoordinateMapping::FrameTransform,
            crate::AuxiliaryFilter::Linear,
            crate::AuxiliaryOutOfBounds::Transparent,
        ),
        "a crop window outside the layer reads transparent, not the border texel"
    );
    match &graph.node(auxiliary).expect("the layer input exists").kind {
        EffectGraphNodeKind::ExternalInput { slot, .. } => assert_eq!(*slot, 6),
        other => panic!("unexpected layer input {other:?}"),
    }
}

#[test]
fn blend_mode_and_mix_change_the_hash() {
    let build = |mode: &str, blend_with_original: f32| {
        let effect = author_blend(&[
            ("layer", PropertyValue::Int(6)),
            ("mode", PropertyValue::Enum(mode.to_owned())),
            (
                "blend_with_original",
                PropertyValue::Float(blend_with_original),
            ),
        ]);
        let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect("the authored blend should compile");
        let (grade, ..) = blend_node(&graph).expect("the blend is never built as absent");
        EffectRenderOp::Blend { grade }
    };
    use std::hash::Hasher;
    let hash = |op: EffectRenderOp| {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        op.hash_signature(&mut hasher);
        hasher.finish()
    };
    assert_ne!(
        hash(build("color_only", 0.5)),
        hash(build("crossfade", 0.5)),
        "the mode is part of the render identity"
    );
    assert_ne!(
        hash(build("crossfade", 0.5)),
        hash(build("crossfade", 0.25)),
        "the mix with the original is part of the render identity"
    );
}

fn compound_arithmetic_node(
    graph: &EffectRenderGraph,
) -> Option<(
    crate::CompoundArithmeticGrade,
    crate::AuxiliaryRole,
    crate::AuxiliarySampling,
    crate::EffectGraphNodeId,
)> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::AuxiliaryEffect {
            op: EffectRenderOp::CompoundArithmetic { grade },
            auxiliary,
            role,
            sampling,
            ..
        } => Some((*grade, *role, *sampling, *auxiliary)),
        _ => None,
    })
}

fn author_compound_arithmetic(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::CompoundArithmetic)
        .expect("the compound arithmetic should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::CompoundArithmetic.property_path(parameter),
                value: value.clone(),
            })
            .expect("the compound arithmetic parameter should be assignable");
    }
    effect
}

#[test]
fn compound_arithmetic_defaults_build_one_auxiliary_node() {
    let effect = instantiate_effect_node(EffectType::CompoundArithmetic)
        .expect("registered CompoundArithmetic definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate the default compound arithmetic");
    let (grade, role, sampling, auxiliary) =
        compound_arithmetic_node(&graph).expect("the defaults already key the sixth layer");
    assert_eq!(
        grade,
        crate::CompoundArithmeticGrade::new(
            6,
            crate::CompoundOperator::Copy,
            crate::CompoundChannels::Rgb,
            crate::CompoundOverflow::Clip,
            crate::CompoundStretch::Stretch,
            0.0,
        )
        .expect("the documented defaults are within range"),
        "the documented defaults are deliberately not the identity"
    );
    assert_eq!(role, crate::AuxiliaryRole::Layer);
    assert_eq!(
        sampling,
        crate::AuxiliarySampling::new(
            crate::AuxiliaryCoordinateMapping::PrimaryGrid,
            crate::AuxiliaryFilter::Linear,
            crate::AuxiliaryOutOfBounds::Transparent,
        ),
        "the fit ratio lives in the kernel reference uv, so no affine is applied twice"
    );
    match &graph.node(auxiliary).expect("the layer input exists").kind {
        EffectGraphNodeKind::ExternalInput { slot, .. } => {
            assert_eq!(*slot, 6, "the default layer slot names the sixth input");
        }
        other => panic!("unexpected layer input {other:?}"),
    }
    let op = EffectRenderOp::CompoundArithmetic { grade };
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 0);
    assert_eq!(op.estimated_cost(), 1);
    assert_eq!(crate::spatial_pass_for(&op), None);
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        148
    );
    let pass = crate::gpu_pipeline::lower_auxiliary_spatial_pass(
        &op,
        crate::AuxiliaryRole::Layer,
        sampling,
        Some(6),
        false,
    )
    .expect("the auxiliary lowering carries the compound kernel");
    assert_eq!(pass.name(), "compound_arithmetic");
    assert_eq!((pass.horizontal_halo(), pass.vertical_halo()), (0, 0));
    assert_eq!(pass.auxiliary_slot(), Some(Some(6)));
    assert!(matches!(
        pass,
        crate::EffectGpuSpatialPass::CompoundArithmetic { .. }
    ));
}

#[test]
fn compound_arithmetic_menu_keys_round_trip_through_the_schema() {
    let effect_type = EffectType::CompoundArithmetic;
    let properties = default_properties_for(effect_type.clone());
    for (parameter, unit) in [
        ("layer", ParameterUnit::Unitless),
        ("operator", ParameterUnit::Unitless),
        ("channels", ParameterUnit::Unitless),
        ("overflow", ParameterUnit::Unitless),
        ("stretch", ParameterUnit::Unitless),
        ("blend_with_original", ParameterUnit::Percent),
    ] {
        let property = properties
            .property(&effect_type.property_path(parameter))
            .unwrap_or_else(|| panic!("the {parameter} value is authored"));
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("复合运算"),
            "the {parameter} control sits in the compound group"
        );
        assert_eq!(property.descriptor.schema.unit, unit);
    }
    let layer = properties
        .property(&effect_type.property_path("layer"))
        .expect("the layer slot is defined");
    assert_eq!(layer.descriptor.display_name, "第二个源图层");
    assert_eq!(layer.evaluate(tt(0)), PropertyValue::Int(6));
    let blend = properties
        .property(&effect_type.property_path("blend_with_original"))
        .expect("the mix with the original is defined");
    assert_eq!(blend.descriptor.display_name, "与原始图像混合");
    assert_eq!(blend.evaluate(tt(0)), PropertyValue::Float(0.0));

    let operators: Vec<(&str, &str)> = crate::CompoundOperator::ALL
        .iter()
        .map(|operator| (operator.as_key(), operator.label()))
        .collect();
    let channels: Vec<(&str, &str)> = crate::CompoundChannels::ALL
        .iter()
        .map(|mode| (mode.as_key(), mode.label()))
        .collect();
    let overflows: Vec<(&str, &str)> = crate::CompoundOverflow::ALL
        .iter()
        .map(|rule| (rule.as_key(), rule.label()))
        .collect();
    let stretches: Vec<(&str, &str)> = crate::CompoundStretch::ALL
        .iter()
        .map(|fit| (fit.as_key(), fit.label()))
        .collect();
    let menus = [
        ("operator", "运算符", "copy", operators),
        ("channels", "在通道上运算", "rgb", channels),
        ("overflow", "溢出特性", "clip", overflows),
        ("stretch", "伸缩第二个源以适合", "stretch", stretches),
    ];
    let mut option_count = 0;
    for (parameter, display, default, expected) in menus {
        let property = properties
            .property(&effect_type.property_path(parameter))
            .unwrap_or_else(|| panic!("the {parameter} menu is defined"));
        assert_eq!(property.descriptor.display_name, display);
        assert_eq!(
            property.evaluate(tt(0)),
            PropertyValue::Enum(default.to_owned())
        );
        let options = &property.descriptor.schema.enum_options;
        assert_eq!(options.len(), expected.len());
        option_count += options.len();
        for (option, (key, label)) in options.iter().zip(&expected) {
            assert_eq!(option.key, *key);
            assert_eq!(option.display_name, *label);
            assert_eq!(
                option.message_id,
                format!("mondrian.effect.compound_arithmetic.{parameter}.{key}")
            );
        }
    }
    assert_eq!(
        option_count, 23,
        "15 operators, 3 channels, 3 rules, 2 fits"
    );

    assert_eq!(crate::CompoundOperator::ALL.len(), 15);
    for (index, operator) in crate::CompoundOperator::ALL.iter().enumerate() {
        assert_eq!(operator.code(), index as u32 + 1);
        assert_eq!(
            crate::CompoundOperator::from_key(operator.as_key()),
            Some(*operator)
        );
        assert_eq!(
            crate::CompoundOperator::from_code(operator.code()),
            Some(*operator)
        );
    }
    assert_eq!(crate::CompoundChannels::ALL.len(), 3);
    for (index, channels) in crate::CompoundChannels::ALL.iter().enumerate() {
        assert_eq!(channels.code(), index as u32 + 1);
        assert_eq!(
            crate::CompoundChannels::from_key(channels.as_key()),
            Some(*channels)
        );
        assert_eq!(
            crate::CompoundChannels::from_code(channels.code()),
            Some(*channels)
        );
    }
    assert_eq!(crate::CompoundOverflow::ALL.len(), 3);
    for (index, overflow) in crate::CompoundOverflow::ALL.iter().enumerate() {
        assert_eq!(overflow.code(), index as u32 + 1);
        assert_eq!(
            crate::CompoundOverflow::from_key(overflow.as_key()),
            Some(*overflow)
        );
        assert_eq!(
            crate::CompoundOverflow::from_code(overflow.code()),
            Some(*overflow)
        );
    }
    assert_eq!(crate::CompoundStretch::ALL.len(), 2);
    for (index, stretch) in crate::CompoundStretch::ALL.iter().enumerate() {
        assert_eq!(stretch.code(), index as u32 + 1);
        assert_eq!(
            crate::CompoundStretch::from_key(stretch.as_key()),
            Some(*stretch)
        );
        assert_eq!(
            crate::CompoundStretch::from_code(stretch.code()),
            Some(*stretch)
        );
    }
}

#[test]
fn compound_arithmetic_contract_admits_both_modes() {
    use crate::EffectExecutionModes;

    let contract = effect_definition(&EffectType::CompoundArithmetic)
        .expect("registered CompoundArithmetic definition")
        .execution_contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
        "the kernel has an f32 reference and a gpu pass"
    );
    assert_eq!(
        contract.roi_propagation,
        crate::EffectRoiPropagation::PixelLocal,
        "both rasters are sampled at the same output coordinate"
    );
    assert_eq!(contract.topology, crate::EffectGraphTopology::GeneralDag);
}

#[test]
fn compound_arithmetic_out_of_range_parameters_are_author_errors() {
    let builtin_key = "builtin.compound_arithmetic";
    for (parameter, value, needle, prefix) in [
        (
            "layer",
            serde_json::json!(20),
            "19",
            "复合运算的第二个源图层",
        ),
        (
            "blend_with_original",
            serde_json::json!(101.0),
            "blend_with_original",
            "复合运算的参数",
        ),
    ] {
        let effect = instantiate_effect_node(EffectType::CompoundArithmetic)
            .expect("the compound arithmetic should instantiate");
        let effect_id = effect.id;
        let mut document = serde_json::to_value(&effect).expect("serialize the node");
        overwrite_static_value(
            &mut document,
            &format!("compound_arithmetic.{parameter}"),
            value,
        );
        let result: Result<EffectNode, _> = serde_json::from_value(document);
        if let Ok(effect) = result {
            let error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
                .expect_err("an out-of-range parameter should fail");
            match error {
                EffectGraphBuildError::InvalidAuthorState { effect_key, reason, .. } => {
                    assert_eq!(effect_key, builtin_key);
                    assert!(reason.contains(needle), "{reason}");
                    assert!(reason.starts_with(prefix), "{reason}");
                }
                other => panic!("unexpected error {other:?} for {effect_id}"),
            }
        }
    }
}

#[test]
fn compound_arithmetic_operator_changes_the_hash() {
    let build = |operator: &str| {
        let effect = author_compound_arithmetic(&[
            ("layer", PropertyValue::Int(6)),
            ("operator", PropertyValue::Enum(operator.to_owned())),
        ]);
        let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect("the authored compound arithmetic should compile");
        let (grade, ..) = compound_arithmetic_node(&graph).expect("the layer builds the node");
        EffectRenderOp::CompoundArithmetic { grade }
    };
    use std::hash::Hasher;
    let hash = |op: EffectRenderOp| {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        op.hash_signature(&mut hasher);
        hasher.finish()
    };
    assert_ne!(
        hash(build("copy")),
        hash(build("screen")),
        "the operator is part of the render identity"
    );
}

#[test]
fn compound_arithmetic_scale_overflow_still_builds_the_node() {
    let effect = author_compound_arithmetic(&[
        ("layer", PropertyValue::Int(3)),
        ("overflow", PropertyValue::Enum("scale".to_owned())),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the scale rule is executable on the cpu");
    let (grade, ..) = compound_arithmetic_node(&graph).expect("the layer builds the node");
    assert_eq!(grade.overflow(), crate::CompoundOverflow::Scale);
    assert!(
        !grade.gpu_supported(),
        "the whole-frame range reduction keeps the gpu pass away"
    );
}

#[test]
fn compound_arithmetic_identity_parameters_build_no_node() {
    for parameters in [
        vec![("layer", PropertyValue::Int(0))],
        vec![
            ("layer", PropertyValue::Int(6)),
            ("blend_with_original", PropertyValue::Float(100.0)),
        ],
    ] {
        let effect = author_compound_arithmetic(&parameters);
        let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect("the identity should compile");
        assert!(
            compound_arithmetic_node(&graph).is_none(),
            "layer 0 and a full mix with the original need no node: {parameters:?}"
        );
    }
}

fn compound_blur_node(
    graph: &EffectRenderGraph,
) -> Option<(
    crate::CompoundBlurGrade,
    crate::AuxiliaryRole,
    crate::AuxiliarySampling,
    crate::EffectGraphNodeId,
)> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::AuxiliaryEffect {
            op: EffectRenderOp::CompoundBlur { grade },
            auxiliary,
            role,
            sampling,
            ..
        } => Some((*grade, *role, *sampling, *auxiliary)),
        _ => None,
    })
}

fn author_compound_blur(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::CompoundBlur)
        .expect("the compound blur should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::CompoundBlur.property_path(parameter),
                value: value.clone(),
            })
            .expect("the compound blur parameter should be assignable");
    }
    effect
}

#[test]
fn compound_blur_defaults_build_one_auxiliary_node() {
    let effect = instantiate_effect_node(EffectType::CompoundBlur)
        .expect("registered CompoundBlur definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate the default compound blur");
    let (grade, role, sampling, auxiliary) =
        compound_blur_node(&graph).expect("the defaults already key the sixth layer");
    assert_eq!(
        grade,
        crate::CompoundBlurGrade::new(6, 20.0, crate::CompoundBlurSizeMode::Stretch, false,)
            .expect("the documented defaults are within range"),
        "the documented defaults are deliberately not the identity"
    );
    assert_eq!(role, crate::AuxiliaryRole::Map);
    assert_eq!(
        sampling,
        crate::AuxiliarySampling::PRIMARY_GRID_LINEAR_CLAMP
    );
    match &graph.node(auxiliary).expect("the map input exists").kind {
        EffectGraphNodeKind::ExternalInput { slot, .. } => {
            assert_eq!(*slot, 6, "the default blur layer names the sixth input");
        }
        other => panic!("unexpected map input {other:?}"),
    }
    let op = EffectRenderOp::CompoundBlur { grade };
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 1);
    assert_eq!(crate::auxiliary::render_op_auxiliary_scratch_frames(&op), 1);
    assert_eq!(op.estimated_cost(), 5);
    assert_eq!(crate::spatial_pass_for(&op), None);
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        149
    );
    let pass = crate::gpu_pipeline::lower_auxiliary_spatial_pass(
        &op,
        crate::AuxiliaryRole::Map,
        sampling,
        Some(6),
        false,
    )
    .expect("the auxiliary lowering carries the compound blur kernel");
    assert_eq!(pass.name(), "compound_blur");
    assert_eq!(
        (pass.horizontal_halo(), pass.vertical_halo()),
        (u32::MAX, u32::MAX)
    );
    assert_eq!(pass.auxiliary_slot(), Some(Some(6)));
    assert!(matches!(
        pass,
        crate::EffectGpuSpatialPass::CompoundBlur { .. }
    ));
}

#[test]
fn compound_blur_menu_keys_round_trip_through_the_schema() {
    let effect_type = EffectType::CompoundBlur;
    let properties = default_properties_for(effect_type.clone());
    for (parameter, unit) in [
        ("blur_layer", ParameterUnit::Unitless),
        ("max_blur", ParameterUnit::Pixels),
        ("size_mode", ParameterUnit::Unitless),
        ("invert_blur", ParameterUnit::Unitless),
    ] {
        let property = properties
            .property(&effect_type.property_path(parameter))
            .unwrap_or_else(|| panic!("the {parameter} value is authored"));
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("复合模糊"),
            "the {parameter} control sits in the compound blur group"
        );
        assert_eq!(property.descriptor.schema.unit, unit);
    }
    let blur_layer = properties
        .property(&effect_type.property_path("blur_layer"))
        .expect("the blur layer slot is defined");
    assert_eq!(blur_layer.descriptor.display_name, "模糊图层");
    assert_eq!(blur_layer.evaluate(tt(0)), PropertyValue::Int(6));
    let max_blur = properties
        .property(&effect_type.property_path("max_blur"))
        .expect("the maximum radius is defined");
    assert_eq!(max_blur.descriptor.display_name, "最大模糊");
    assert_eq!(max_blur.evaluate(tt(0)), PropertyValue::Float(20.0));
    let invert_blur = properties
        .property(&effect_type.property_path("invert_blur"))
        .expect("the invert toggle is defined");
    assert_eq!(invert_blur.descriptor.display_name, "反转模糊");
    assert_eq!(invert_blur.evaluate(tt(0)), PropertyValue::Bool(false));

    let size_modes: Vec<(&str, &str)> = crate::CompoundBlurSizeMode::ALL
        .iter()
        .map(|mode| (mode.as_key(), mode.label()))
        .collect();
    let size_mode = properties
        .property(&effect_type.property_path("size_mode"))
        .expect("the size mode menu is defined");
    assert_eq!(size_mode.descriptor.display_name, "如果图层大小不同");
    assert_eq!(
        size_mode.evaluate(tt(0)),
        PropertyValue::Enum("stretch".to_owned())
    );
    let options = &size_mode.descriptor.schema.enum_options;
    assert_eq!(options.len(), size_modes.len());
    for (option, (key, label)) in options.iter().zip(&size_modes) {
        assert_eq!(option.key, *key);
        assert_eq!(option.display_name, *label);
        assert_eq!(
            option.message_id,
            format!("mondrian.effect.compound_blur.size_mode.{key}")
        );
    }
    assert_eq!(crate::CompoundBlurSizeMode::Stretch.code(), 1);
    assert_eq!(crate::CompoundBlurSizeMode::CenterCrop.code(), 2);
    for mode in crate::CompoundBlurSizeMode::ALL {
        assert_eq!(
            crate::CompoundBlurSizeMode::from_key(mode.as_key()),
            Some(mode)
        );
        assert_eq!(
            crate::CompoundBlurSizeMode::from_code(mode.code()),
            Some(mode)
        );
    }
}

#[test]
fn compound_blur_contract_admits_both_modes() {
    use crate::EffectExecutionModes;

    let contract = effect_definition(&EffectType::CompoundBlur)
        .expect("registered CompoundBlur definition")
        .execution_contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
        "the kernel has an f32 reference and a gpu pass"
    );
    assert_eq!(
        contract.roi_propagation,
        crate::EffectRoiPropagation::FullFrame,
        "the radius reaches into the whole frame"
    );
    assert_eq!(contract.topology, crate::EffectGraphTopology::GeneralDag);
}

#[test]
fn compound_blur_out_of_range_parameters_are_author_errors() {
    let builtin_key = "builtin.compound_blur";
    for (parameter, value, needle, prefix) in [
        (
            "blur_layer",
            serde_json::json!(20),
            "19",
            "复合模糊的模糊图层",
        ),
        (
            "max_blur",
            serde_json::json!(4000.5),
            "max_blur",
            "复合模糊的参数",
        ),
    ] {
        let effect = instantiate_effect_node(EffectType::CompoundBlur)
            .expect("the compound blur should instantiate");
        let effect_id = effect.id;
        let mut document = serde_json::to_value(&effect).expect("serialize the node");
        overwrite_static_value(&mut document, &format!("compound_blur.{parameter}"), value);
        let result: Result<EffectNode, _> = serde_json::from_value(document);
        if let Ok(effect) = result {
            let error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
                .expect_err("an out-of-range parameter should fail");
            match error {
                EffectGraphBuildError::InvalidAuthorState { effect_key, reason, .. } => {
                    assert_eq!(effect_key, builtin_key);
                    assert!(reason.contains(needle), "{reason}");
                    assert!(reason.starts_with(prefix), "{reason}");
                }
                other => panic!("unexpected error {other:?} for {effect_id}"),
            }
        }
    }
}

#[test]
fn compound_blur_max_blur_changes_the_hash() {
    let build = |max_blur: f32| {
        let effect = author_compound_blur(&[("max_blur", PropertyValue::Float(max_blur))]);
        let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect("the authored compound blur should compile");
        let (grade, ..) = compound_blur_node(&graph).expect("the map builds the node");
        EffectRenderOp::CompoundBlur { grade }
    };
    use std::hash::Hasher;
    let hash = |op: EffectRenderOp| {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        op.hash_signature(&mut hasher);
        hasher.finish()
    };
    assert_ne!(
        hash(build(20.0)),
        hash(build(40.0)),
        "the largest radius is part of the render identity"
    );
}

#[test]
fn compound_blur_invert_changes_the_hash() {
    let build = |invert: bool| {
        let effect = author_compound_blur(&[("invert_blur", PropertyValue::Bool(invert))]);
        let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect("the authored compound blur should compile");
        let (grade, ..) = compound_blur_node(&graph).expect("the map builds the node");
        EffectRenderOp::CompoundBlur { grade }
    };
    use std::hash::Hasher;
    let hash = |op: EffectRenderOp| {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        op.hash_signature(&mut hasher);
        hasher.finish()
    };
    assert_ne!(
        hash(build(false)),
        hash(build(true)),
        "the invert flag is part of the render identity"
    );
}

#[test]
fn compound_blur_center_crop_changes_the_sampling() {
    let build = |size_mode: &str| {
        let effect =
            author_compound_blur(&[("size_mode", PropertyValue::Enum(size_mode.to_owned()))]);
        let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect("the authored compound blur should compile");
        compound_blur_node(&graph).expect("the map builds the node").2
    };
    assert_eq!(
        build("stretch"),
        crate::AuxiliarySampling::PRIMARY_GRID_LINEAR_CLAMP
    );
    assert_eq!(
        build("center_crop"),
        crate::AuxiliarySampling::new(
            crate::AuxiliaryCoordinateMapping::PrimaryGrid,
            crate::AuxiliaryFilter::Linear,
            crate::AuxiliaryOutOfBounds::Transparent,
        )
    );
    assert_ne!(
        build("stretch"),
        build("center_crop"),
        "the size mode changes the declared sampling"
    );
}

fn texturize_node(
    graph: &EffectRenderGraph,
) -> Option<(
    crate::TexturizeGrade,
    crate::AuxiliaryRole,
    crate::AuxiliarySampling,
    crate::EffectGraphNodeId,
)> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::AuxiliaryEffect {
            op: EffectRenderOp::Texturize { grade },
            auxiliary,
            role,
            sampling,
            ..
        } => Some((*grade, *role, *sampling, *auxiliary)),
        _ => None,
    })
}

fn author_texturize(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::Texturize).expect("the texturize should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Texturize.property_path(parameter),
                value: value.clone(),
            })
            .expect("the texturize parameter should be assignable");
    }
    effect
}

#[test]
fn texturize_defaults_are_the_identity_and_build_no_node() {
    let defaults = crate::TexturizeGrade::documented_defaults();
    assert_eq!(
        defaults,
        crate::TexturizeGrade::new(
            0,
            crate::TEXTURIZE_DEFAULT_LIGHT_DIRECTION,
            crate::TEXTURIZE_DEFAULT_CONTRAST,
            crate::TexturizePlacement::Tile,
        )
        .expect("the documented defaults are within range")
    );
    assert!(defaults.is_identity(), "layer 0 is the documented identity");
    let effect =
        instantiate_effect_node(EffectType::Texturize).expect("registered Texturize definition");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate the default texturize");
    assert!(
        texturize_node(&graph).is_none(),
        "the documented defaults need no node"
    );
    let effect = author_texturize(&[("texture_contrast", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate a zero contrast texturize");
    assert!(
        texturize_node(&graph).is_none(),
        "zero contrast is a pixel-for-pixel identity"
    );
}

#[test]
fn texturize_builds_one_auxiliary_node() {
    let effect = author_texturize(&[("texture_layer", PropertyValue::Int(1))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("evaluate the authored texturize");
    let (grade, role, sampling, auxiliary) =
        texturize_node(&graph).expect("the authored layer builds the node");
    assert_eq!(
        grade,
        crate::TexturizeGrade::new(1, 135.0, 1.0, crate::TexturizePlacement::Tile,)
            .expect("the authored values are within range")
    );
    assert_eq!(role, crate::AuxiliaryRole::Map);
    assert_eq!(
        sampling,
        crate::AuxiliarySampling::PRIMARY_GRID_LINEAR_CLAMP
    );
    match &graph.node(auxiliary).expect("the height map exists").kind {
        EffectGraphNodeKind::ExternalInput { slot, .. } => {
            assert_eq!(*slot, 1, "the texture layer names the first input");
        }
        other => panic!("unexpected height map input {other:?}"),
    }
    let op = EffectRenderOp::Texturize { grade };
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 0);
    assert_eq!(crate::auxiliary::render_op_auxiliary_scratch_frames(&op), 0);
    assert_eq!(op.estimated_cost(), 3);
    assert_eq!(crate::spatial_pass_for(&op), None);
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        150
    );
    let pass = crate::gpu_pipeline::lower_auxiliary_spatial_pass(
        &op,
        crate::AuxiliaryRole::Map,
        sampling,
        Some(1),
        false,
    )
    .expect("the auxiliary lowering carries the texturize kernel");
    assert_eq!(pass.name(), "texturize");
    assert_eq!((pass.horizontal_halo(), pass.vertical_halo()), (2, 2));
    assert_eq!(pass.auxiliary_slot(), Some(Some(1)));
    assert!(matches!(
        pass,
        crate::EffectGpuSpatialPass::Texturize { .. }
    ));
}

#[test]
fn texturize_menu_keys_round_trip_through_the_schema() {
    let effect_type = EffectType::Texturize;
    let properties = default_properties_for(effect_type.clone());
    for (parameter, unit) in [
        ("texture_layer", ParameterUnit::Unitless),
        ("light_direction", ParameterUnit::Degrees),
        ("texture_contrast", ParameterUnit::Unitless),
        ("texture_placement", ParameterUnit::Unitless),
    ] {
        let property = properties
            .property(&effect_type.property_path(parameter))
            .unwrap_or_else(|| panic!("the {parameter} value is authored"));
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("纹理化"),
            "the {parameter} control sits in the texturize group"
        );
        assert_eq!(property.descriptor.schema.unit, unit);
    }
    let texture_layer = properties
        .property(&effect_type.property_path("texture_layer"))
        .expect("the texture layer slot is defined");
    assert_eq!(texture_layer.descriptor.display_name, "纹理图层");
    assert_eq!(texture_layer.evaluate(tt(0)), PropertyValue::Int(0));
    let light_direction = properties
        .property(&effect_type.property_path("light_direction"))
        .expect("the light direction is defined");
    assert_eq!(light_direction.descriptor.display_name, "灯光方向");
    assert_eq!(light_direction.evaluate(tt(0)), PropertyValue::Float(135.0));
    let texture_contrast = properties
        .property(&effect_type.property_path("texture_contrast"))
        .expect("the contrast is defined");
    assert_eq!(texture_contrast.descriptor.display_name, "纹理对比度");
    assert_eq!(texture_contrast.evaluate(tt(0)), PropertyValue::Float(1.0));

    let placements: Vec<(&str, &str)> = crate::TexturizePlacement::ALL
        .iter()
        .map(|placement| (placement.as_key(), placement.label()))
        .collect();
    let texture_placement = properties
        .property(&effect_type.property_path("texture_placement"))
        .expect("the placement menu is defined");
    assert_eq!(texture_placement.descriptor.display_name, "纹理位置");
    assert_eq!(
        texture_placement.evaluate(tt(0)),
        PropertyValue::Enum("tile".to_owned())
    );
    let options = &texture_placement.descriptor.schema.enum_options;
    assert_eq!(options.len(), placements.len());
    for (option, (key, label)) in options.iter().zip(&placements) {
        assert_eq!(option.key, *key);
        assert_eq!(option.display_name, *label);
        assert_eq!(
            option.message_id,
            format!("mondrian.effect.texturize.placement.{key}")
        );
    }
    assert_eq!(crate::TexturizePlacement::Tile.code(), 1);
    assert_eq!(crate::TexturizePlacement::Center.code(), 2);
    assert_eq!(crate::TexturizePlacement::Stretch.code(), 3);
    for placement in crate::TexturizePlacement::ALL {
        assert_eq!(
            crate::TexturizePlacement::from_key(placement.as_key()),
            Some(placement)
        );
        assert_eq!(
            crate::TexturizePlacement::from_code(placement.code()),
            Some(placement)
        );
    }
}

#[test]
fn texturize_contract_admits_both_modes() {
    use crate::EffectExecutionModes;

    let contract = effect_definition(&EffectType::Texturize)
        .expect("registered Texturize definition")
        .execution_contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
        "the kernel has an f32 reference and a gpu pass"
    );
    assert_eq!(
        contract.roi_propagation,
        crate::EffectRoiPropagation::FullFrame,
        "the texture is sampled on its own grid, so the whole frame is read"
    );
    assert_eq!(contract.topology, crate::EffectGraphTopology::GeneralDag);
}

#[test]
fn texturize_out_of_range_parameters_are_author_errors() {
    let builtin_key = "builtin.texturize";
    for (parameter, value, needle, prefix) in [
        (
            "texture_layer",
            serde_json::json!(20),
            "19",
            "纹理化的纹理图层",
        ),
        (
            "light_direction",
            serde_json::json!(360.5),
            "360",
            "纹理化的灯光方向",
        ),
        (
            "texture_contrast",
            serde_json::json!(2.5),
            "2",
            "纹理化的纹理对比度",
        ),
    ] {
        let effect = instantiate_effect_node(EffectType::Texturize)
            .expect("the texturize should instantiate");
        let effect_id = effect.id;
        let mut document = serde_json::to_value(&effect).expect("serialize the node");
        overwrite_static_value(&mut document, &format!("texturize.{parameter}"), value);
        let result: Result<EffectNode, _> = serde_json::from_value(document);
        if let Ok(effect) = result {
            let error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
                .expect_err("an out-of-range parameter should fail");
            match error {
                EffectGraphBuildError::InvalidAuthorState { effect_key, reason, .. } => {
                    assert_eq!(effect_key, builtin_key);
                    assert!(reason.contains(needle), "{reason}");
                    assert!(reason.starts_with(prefix), "{reason}");
                }
                other => panic!("unexpected error {other:?} for {effect_id}"),
            }
        }
    }
}

#[test]
fn texturize_light_direction_changes_the_hash() {
    let build = |light_direction: f32| {
        let effect = author_texturize(&[
            ("texture_layer", PropertyValue::Int(2)),
            ("light_direction", PropertyValue::Float(light_direction)),
        ]);
        let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect("the authored texturize should compile");
        let (grade, ..) = texturize_node(&graph).expect("the height map builds the node");
        EffectRenderOp::Texturize { grade }
    };
    use std::hash::Hasher;
    let hash = |op: EffectRenderOp| {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        op.hash_signature(&mut hasher);
        hasher.finish()
    };
    assert_ne!(
        hash(build(0.0)),
        hash(build(135.0)),
        "the light direction is part of the render identity"
    );
}

#[test]
fn texturize_placement_changes_the_hash() {
    let build = |placement: &str| {
        let effect = author_texturize(&[
            ("texture_layer", PropertyValue::Int(2)),
            (
                "texture_placement",
                PropertyValue::Enum(placement.to_owned()),
            ),
        ]);
        let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect("the authored texturize should compile");
        let (grade, ..) = texturize_node(&graph).expect("the height map builds the node");
        EffectRenderOp::Texturize { grade }
    };
    use std::hash::Hasher;
    let hash = |op: EffectRenderOp| {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        op.hash_signature(&mut hasher);
        hasher.finish()
    };
    assert_ne!(
        hash(build("tile")),
        hash(build("stretch")),
        "the placement is part of the render identity"
    );
}

fn film_look_op(graph: &EffectRenderGraph) -> Option<crate::FilmLookGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::FilmLook { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::FilmLook { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_film_look(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::FilmLook).expect("the film look should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::FilmLook.property_path(parameter),
                value: value.clone(),
            })
            .expect("the film look parameter should be assignable");
    }
    effect
}

#[test]
fn film_look_identity_builds_no_node() {
    let effect = author_film_look(&[("strength", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the zero-strength film look should compile");
    assert!(
        film_look_op(&graph).is_none(),
        "a zero strength leaves every pixel untouched"
    );
}

#[test]
fn film_look_defaults_build_one_spatial_op() {
    let effect =
        instantiate_effect_node(EffectType::FilmLook).expect("the film look should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the documented defaults should compile");
    let grade = film_look_op(&graph).expect("the defaults are not the identity");
    assert_eq!(grade, crate::FilmLookGrade::documented_defaults());
    assert_eq!(grade.cost(), 3);
    assert_eq!(graph.nodes.len(), 2, "the source plus one film look node");
    let op = EffectRenderOp::FilmLook { grade };
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        2,
        "the film look reads the source through two scratch frames"
    );
    assert_eq!(op.estimated_cost(), 3);
    let pass = crate::spatial_pass_for(&op).expect("the film look is a spatial pass");
    assert_eq!(pass, crate::EffectGpuSpatialPass::FilmLook { grade });
    assert_eq!(pass.name(), "film_look");
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        143
    );

    use std::hash::Hasher;
    let mut default_hasher = std::collections::hash_map::DefaultHasher::new();
    op.hash_signature(&mut default_hasher);
    let mut authored_hasher = std::collections::hash_map::DefaultHasher::new();
    EffectRenderOp::FilmLook {
        grade: crate::FilmLookGrade::new(crate::FilmLookParameters::default())
            .expect("the authored values are in range"),
    }
    .hash_signature(&mut authored_hasher);
    assert_eq!(
        default_hasher.finish(),
        authored_hasher.finish(),
        "the default node hashes like the authored parameters"
    );
}

#[test]
fn film_look_menu_keys_round_trip_through_the_schema() {
    let effect_type = EffectType::FilmLook;
    let properties = default_properties_for(effect_type.clone());
    for parameter in [
        "stock", "strength", "grain", "halation", "glow", "tint", "contrast", "fade",
    ] {
        assert!(
            properties.property(&effect_type.property_path(parameter)).is_some(),
            "the {parameter} value is authored"
        );
    }
    let property = properties
        .property(&effect_type.property_path("stock"))
        .expect("the stock menu is defined");
    assert_eq!(
        property.evaluate(tt(0)),
        PropertyValue::Enum("kodak_portra".to_owned())
    );
    let options = &property.descriptor.schema.enum_options;
    let keys = [
        "kodak_portra",
        "kodak_ektar",
        "fuji_velvia",
        "cinestill_800t",
        "ilford_hp5",
        "kodachrome_64",
    ];
    assert_eq!(options.len(), keys.len());
    for (option, key) in options.iter().zip(keys) {
        assert_eq!(option.key, key);
        assert_eq!(option.message_id, format!("builtin.film_look.stock.{key}"));
    }
    for (key, stock) in [
        ("kodak_portra", crate::FilmStock::KodakPortra),
        ("kodak_ektar", crate::FilmStock::KodakEktar),
        ("fuji_velvia", crate::FilmStock::FujiVelvia),
        ("cinestill_800t", crate::FilmStock::Cinestill800T),
        ("ilford_hp5", crate::FilmStock::IlfordHp5),
        ("kodachrome_64", crate::FilmStock::Kodachrome64),
    ] {
        assert_eq!(crate::FilmStock::from_key(key), Some(stock));
        assert_eq!(stock.as_key(), key);
    }
    assert_eq!(crate::FilmStock::KodakPortra.label(), "柯达 Portra 400");
    assert_eq!(crate::FilmStock::Kodachrome64.label(), "柯达 Kodachrome 64");
}

#[test]
fn film_look_contract_admits_both_modes() {
    use crate::EffectExecutionModes;

    let kind = EffectType::FilmLook;
    let contract = effect_definition(&kind).unwrap().execution_contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
        "the kernel has an f32 reference and a gpu pass"
    );
    assert_eq!(
        contract.roi_propagation,
        EffectRoiPropagation::PixelLocal,
        "the film look only reads its own pixel plus a fixed halo"
    );
}

#[test]
fn film_look_out_of_range_parameter_is_an_author_error() {
    let mut effect =
        instantiate_effect_node(EffectType::FilmLook).expect("the film look should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::FilmLook.property_path("strength"),
            value: PropertyValue::Float(150.0),
        })
        .expect_err("a strength above one hundred should fail");
    let message = error.to_string();
    assert!(message.contains("film_look.strength"), "{message}");
    assert!(message.contains("parameter_value_contract"), "{message}");

    // A value the property contract cannot see because it is authored
    // through the serialized document is rejected by the kernel instead.
    let effect =
        instantiate_effect_node(EffectType::FilmLook).expect("the film look should instantiate");
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(
        &mut document,
        "film_look.strength",
        serde_json::json!(150.0),
    );
    let result: Result<EffectNode, _> = serde_json::from_value(document);
    if let Ok(effect) = result {
        let error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect_err("a strength above one hundred should fail");
        match error {
            EffectGraphBuildError::InvalidAuthorState { effect_key, reason, .. } => {
                assert_eq!(effect_key, "builtin.film_look");
                assert!(reason.contains("strength"), "{reason}");
            }
            other => panic!("unexpected error {other:?} for {effect_id}"),
        }
    }
}

#[test]
fn film_look_lowering_carries_the_authored_grade() {
    let effect = author_film_look(&[
        ("stock", PropertyValue::Enum("ilford_hp5".to_owned())),
        ("strength", PropertyValue::Float(80.0)),
        ("grain", PropertyValue::Float(50.0)),
        ("halation", PropertyValue::Float(30.0)),
        ("glow", PropertyValue::Float(20.0)),
        (
            "tint",
            PropertyValue::Color(Color { r: 0.6, g: 0.4, b: 0.35, a: 1.0 }),
        ),
        ("contrast", PropertyValue::Float(25.0)),
        ("fade", PropertyValue::Float(15.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the authored film look should compile");
    let grade = film_look_op(&graph).expect("the authored film look is not the identity");
    let parameters = grade.parameters();
    assert_eq!(parameters.stock, crate::FilmStock::IlfordHp5);
    assert_eq!(parameters.strength, 80.0);
    assert_eq!(parameters.grain, 50.0);
    assert_eq!(parameters.halation, 30.0);
    assert_eq!(parameters.glow, 20.0);
    assert_eq!(parameters.tint, [0.6, 0.4, 0.35]);
    assert_eq!(parameters.contrast, 25.0);
    assert_eq!(parameters.fade, 15.0);

    let op = EffectRenderOp::FilmLook { grade };
    assert_eq!(
        crate::spatial_pass_for(&op),
        Some(crate::EffectGpuSpatialPass::FilmLook { grade }),
        "the authored grade reaches the spatial pass unmodified"
    );
    match crate::gpu_plan::lower_point_op(graph.nodes[1].id, &op) {
        Err(crate::gpu_plan::EffectGpuPlanBlocker::UnsupportedOperation { op: name, .. }) => {
            assert_eq!(name, "film_look", "the spatial pass is refused by name");
        }
        other => panic!("unexpected point lowering {other:?}"),
    }

    // Grain is the only time-varying component, so the per-frame seed must
    // follow the frame coordinate while every authored value stays put.
    let effect = author_film_look(&[("grain", PropertyValue::Float(50.0))]);
    let first = build_effect_render_graph(std::slice::from_ref(&effect), tt(0), TEST_WORKING_SPACE)
        .expect("the first frame should compile");
    let second = build_effect_render_graph(&[effect], tt(25), TEST_WORKING_SPACE)
        .expect("the second frame should compile");
    let first_grade = film_look_op(&first).expect("the grainy film look is not the identity");
    let second_grade = film_look_op(&second).expect("the grainy film look is not the identity");
    assert_eq!(first_grade.parameters(), second_grade.parameters());
    assert_ne!(
        first_grade.grain_seed(),
        second_grade.grain_seed(),
        "the grain pattern changes with the frame coordinate"
    );
    assert_eq!(
        second_grade.grain_seed(),
        crate::FilmLookGrade::seed_for_frame(24.0),
        "one second at twenty-five frames is frame twenty-four"
    );
}

fn cartoon_op(graph: &EffectRenderGraph) -> Option<crate::CartoonGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Cartoon { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Cartoon { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_cartoon(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::Cartoon)
        .expect("the cartoon effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Cartoon.property_path(parameter),
                value: value.clone(),
            })
            .expect("the cartoon parameter should be assignable");
    }
    effect
}

#[test]
fn cartoon_identity_builds_no_node() {
    let effect = author_cartoon(&[
        ("render", PropertyValue::Enum("edges".to_owned())),
        ("opacity", PropertyValue::Float(0.0)),
        ("edge_black_level", PropertyValue::Float(0.0)),
    ]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the switched-off cartoon should compile");
    assert!(
        cartoon_op(&graph).is_none(),
        "edges-only output at zero opacity is the identity"
    );
    assert_eq!(graph.nodes.len(), 1, "only the source survives");
}

#[test]
fn cartoon_defaults_build_one_spatial_op() {
    let effect =
        instantiate_effect_node(EffectType::Cartoon).expect("the cartoon should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the documented defaults should compile");
    let grade = cartoon_op(&graph).expect("the defaults are not the identity");
    assert_eq!(grade, crate::CartoonGrade::documented_defaults());
    assert_eq!(graph.nodes.len(), 2, "the source plus one cartoon node");
    let op = EffectRenderOp::Cartoon { grade };
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        2,
        "the shade and edge passes each keep one plane"
    );
    assert_eq!(op.estimated_cost(), 3);
    let pass = crate::spatial_pass_for(&op).expect("the cartoon is a spatial pass");
    assert_eq!(pass, crate::EffectGpuSpatialPass::Cartoon { grade });
    assert_eq!(pass.name(), "cartoon");
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        140
    );

    use std::hash::Hasher;
    let mut default_hasher = std::collections::hash_map::DefaultHasher::new();
    op.hash_signature(&mut default_hasher);
    let mut authored_hasher = std::collections::hash_map::DefaultHasher::new();
    EffectRenderOp::Cartoon {
        grade: crate::CartoonGrade::new(crate::CartoonParameters::default())
            .expect("the authored values are in range"),
    }
    .hash_signature(&mut authored_hasher);
    assert_eq!(
        default_hasher.finish(),
        authored_hasher.finish(),
        "the default node hashes like the authored parameters"
    );
}

#[test]
fn cartoon_menu_keys_round_trip_through_the_schema() {
    let effect_type = EffectType::Cartoon;
    let properties = default_properties_for(effect_type.clone());
    let property = properties
        .property(&effect_type.property_path("render"))
        .expect("the render menu is defined");
    assert_eq!(
        property.evaluate(tt(0)),
        PropertyValue::Enum("fill_and_edges".to_owned())
    );
    let options = &property.descriptor.schema.enum_options;
    let keys: &[&str] = &["fill", "edges", "fill_and_edges"];
    assert_eq!(options.len(), keys.len());
    for (option, key) in options.iter().zip(keys) {
        assert_eq!(option.key, *key);
        assert_eq!(option.message_id, format!("builtin.cartoon.render.{key}"));
    }

    for (key, render) in [
        ("fill", crate::CartoonRender::Fill),
        ("edges", crate::CartoonRender::Edges),
        ("fill_and_edges", crate::CartoonRender::FillAndEdges),
    ] {
        assert_eq!(crate::CartoonRender::from_key(key), Some(render));
        assert_eq!(render.as_key(), key);
    }
    assert_eq!(crate::CartoonRender::Fill.label(), "填充");
    assert_eq!(crate::CartoonRender::Edges.label(), "边缘");
    assert_eq!(crate::CartoonRender::FillAndEdges.label(), "填充与边缘");
}

#[test]
fn cartoon_contract_admits_both_modes() {
    use crate::EffectExecutionModes;

    let kind = EffectType::Cartoon;
    let contract = effect_definition(&kind).unwrap().execution_contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
    assert_eq!(contract.roi_propagation, EffectRoiPropagation::FullFrame);
}

#[test]
fn cartoon_out_of_range_parameter_is_an_author_error() {
    let mut effect =
        instantiate_effect_node(EffectType::Cartoon).expect("the cartoon should instantiate");
    let error = effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Cartoon.property_path("detail_radius"),
            value: PropertyValue::Float(41.0),
        })
        .expect_err("a radius above forty should fail");
    let message = error.to_string();
    assert!(message.contains("cartoon.detail_radius"), "{message}");
    assert!(message.contains("parameter_value_contract"), "{message}");

    // A value the property contract cannot see because it is authored
    // through the serialized document is rejected by the kernel instead.
    let effect =
        instantiate_effect_node(EffectType::Cartoon).expect("the cartoon should instantiate");
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(
        &mut document,
        "cartoon.detail_radius",
        serde_json::json!(41.5),
    );
    let result: Result<EffectNode, _> = serde_json::from_value(document);
    if let Ok(effect) = result {
        let error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect_err("a radius above forty should fail");
        match error {
            EffectGraphBuildError::InvalidAuthorState { effect_key, reason, .. } => {
                assert_eq!(effect_key, "builtin.cartoon");
                assert!(reason.contains("detail_radius"), "{reason}");
            }
            other => panic!("unexpected error {other:?} for {effect_id}"),
        }
    }
}

#[test]
fn cartoon_halo_covers_the_blur_and_the_edge_reach() {
    let parameters = crate::CartoonParameters {
        detail_radius: 10.0,
        width: 3.4,
        ..crate::CartoonParameters::default()
    };
    let grade = crate::CartoonGrade::new(parameters).expect("the authored values are in range");
    assert_eq!(grade.radius(), 10);
    assert_eq!(grade.edge_width(), 4);
    let expected = grade.radius() + grade.edge_width() + 1;
    assert_eq!(grade.input_halo(), (expected, expected));
    assert_eq!(grade.input_halo(), (15, 15));

    let op = EffectRenderOp::Cartoon { grade };
    let pass = crate::spatial_pass_for(&op).expect("the cartoon is a spatial pass");
    assert_eq!(pass.horizontal_halo(), expected);
    assert_eq!(pass.vertical_halo(), expected);
}

fn chromatic_adaptation_op(graph: &EffectRenderGraph) -> Option<crate::ChromaticAdaptationGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::ChromaticAdaptation { grade },
            ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::ChromaticAdaptation { grade },
            ..
        } => Some(*grade),
        _ => None,
    })
}

fn author_chromatic_adaptation(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::ChromaticAdaptation)
        .expect("the chromatic adaptation effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::ChromaticAdaptation.property_path(parameter),
                value: value.clone(),
            })
            .expect("the chromatic adaptation parameter should be assignable");
    }
    effect
}

#[test]
fn chromatic_adaptation_defaults_match_the_dump() {
    let effect_type = EffectType::ChromaticAdaptation;
    let properties = default_properties_for(effect_type.clone());
    let expected = [
        ("method", "方法"),
        ("source_weight", "光源"),
        ("source_mode", "光源类型"),
        ("source_preset", "标准光源"),
        ("source_kelvin", "开尔文"),
        ("source_tint", "色调"),
        ("source_x", "x"),
        ("source_y", "y"),
        ("target_weight", "目标光源"),
        ("target_mode", "光源类型"),
        ("target_preset", "标准光源"),
        ("target_kelvin", "开尔文"),
        ("target_tint", "色调"),
        ("target_x", "x"),
        ("target_y", "y"),
        ("use_colour_space", "当前色彩空间和伽马"),
        ("colour_space", "色彩空间"),
        ("gamma", "伽马"),
    ];
    assert_eq!(properties.iter().count(), expected.len());
    for (order, (parameter, name)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("色度适应")
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }
    assert_eq!(
        effect_type.property_namespace(),
        "chromatic_adaptation",
        "the namespace is the FTL key stem"
    );
    assert_eq!(effect_type.category_path(), vec!["颜色"]);

    let menus = [
        (
            "method",
            "cat02",
            vec!["bradford", "cat02", "von_kries", "xyz_scaling"],
        ),
        (
            "source_mode",
            "preset",
            vec!["preset", "kelvin", "chromatic"],
        ),
        (
            "source_preset",
            "d65",
            vec!["d50", "d55", "d65", "d75", "a", "c", "e"],
        ),
        (
            "target_mode",
            "preset",
            vec!["preset", "kelvin", "chromatic"],
        ),
        (
            "target_preset",
            "d65",
            vec!["d50", "d55", "d65", "d75", "a", "c", "e"],
        ),
        ("colour_space", "rec709", vec!["rec709", "p3d65", "rec2020"]),
        (
            "gamma",
            "linear",
            vec!["linear", "srgb", "rec709", "gamma_2_2", "gamma_2_4"],
        ),
    ];
    for (parameter, default, keys) in menus {
        let property = properties
            .property(&effect_type.property_path(parameter))
            .expect("the menu is defined");
        assert_eq!(
            property.evaluate(tt(0)),
            PropertyValue::Enum(default.to_owned()),
            "{parameter}"
        );
        let options = &property.descriptor.schema.enum_options;
        assert_eq!(options.len(), keys.len(), "{parameter}");
        for (option, key) in options.iter().zip(keys) {
            assert_eq!(option.key, key, "{parameter}");
            assert_eq!(
                option.message_id,
                format!("builtin.chromatic_adaptation.{parameter}.{key}")
            );
        }
    }

    let numeric = [
        ("source_weight", 1.0),
        ("source_kelvin", 6500.0),
        ("source_tint", 0.0),
        ("source_x", 0.3127),
        ("source_y", 0.329),
        ("target_weight", 1.0),
        ("target_kelvin", 6500.0),
        ("target_tint", 0.0),
        ("target_x", 0.3127),
        ("target_y", 0.329),
    ];
    for (parameter, default) in numeric {
        let property = properties
            .property(&effect_type.property_path(parameter))
            .expect("the parameter is defined");
        let evaluated = match property.evaluate(tt(0)) {
            PropertyValue::Float(value) => value,
            PropertyValue::Int(value) => value as f32,
            other => panic!("{parameter} evaluated to {other:?}"),
        };
        assert!((evaluated - default).abs() < 1.0e-6, "{parameter}");
    }
    assert_eq!(
        properties
            .property(&effect_type.property_path("use_colour_space"))
            .expect("the switch is defined")
            .evaluate(tt(0)),
        PropertyValue::Bool(true)
    );
}

#[test]
fn chromatic_adaptation_defaults_leave_the_frame_alone() {
    let effect = instantiate_effect_node(EffectType::ChromaticAdaptation)
        .expect("the chromatic adaptation effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default adaptation should compile");
    assert!(
        chromatic_adaptation_op(&graph).is_none(),
        "equal white points and a linear transfer are the identity"
    );
    assert_eq!(graph.nodes.len(), 1, "only the source node remains");
}

#[test]
fn chromatic_adaptation_authored_white_point_builds_one_point_op() {
    let effect =
        author_chromatic_adaptation(&[("source_preset", PropertyValue::Enum("d50".to_owned()))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("a moved white point should compile");
    let grade = chromatic_adaptation_op(&graph).expect("the adaptation is not the identity");
    assert_eq!(
        grade,
        crate::ChromaticAdaptationGrade::new(crate::ChromaticAdaptationParameters {
            source_preset: crate::StandardIlluminant::D50,
            ..crate::ChromaticAdaptationParameters::default()
        })
        .expect("the authored values are in range")
    );
    assert_eq!(graph.nodes.len(), 2, "the source plus one adaptation node");
    let op = EffectRenderOp::ChromaticAdaptation { grade };
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        0,
        "the adaptation remaps each pixel in place"
    );
    assert_eq!(op.estimated_cost(), 2);
    assert!(
        crate::spatial_pass_for(&op).is_none(),
        "the adaptation is a fused point operation, not a spatial pass"
    );
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        135
    );
}

#[test]
fn chromatic_adaptation_parameters_round_trip() {
    let effect = author_chromatic_adaptation(&[
        ("method", PropertyValue::Enum("bradford".to_owned())),
        ("source_weight", PropertyValue::Float(0.5)),
        ("source_mode", PropertyValue::Enum("kelvin".to_owned())),
        ("source_kelvin", PropertyValue::Float(3200.0)),
        ("source_tint", PropertyValue::Float(0.25)),
        ("target_mode", PropertyValue::Enum("chromatic".to_owned())),
        ("target_x", PropertyValue::Float(0.29)),
        ("target_y", PropertyValue::Float(0.31)),
        ("target_weight", PropertyValue::Float(0.75)),
        ("colour_space", PropertyValue::Enum("p3d65".to_owned())),
        ("gamma", PropertyValue::Enum("srgb".to_owned())),
        ("use_colour_space", PropertyValue::Bool(true)),
    ]);
    let document = serde_json::to_value(&effect).expect("serialize the node");
    let restored: EffectNode = serde_json::from_value(document).expect("reopen the authored node");
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("the reopened adaptation should compile");
    let parameters = crate::ChromaticAdaptationParameters {
        method: crate::ChromaticAdaptationMethod::Bradford,
        source_weight: 0.5,
        source_mode: crate::IlluminantMode::Kelvin,
        source_kelvin: 3200.0,
        source_tint: 0.25,
        target_mode: crate::IlluminantMode::Chromatic,
        target_x: 0.29,
        target_y: 0.31,
        target_weight: 0.75,
        colour_space: crate::ChromaticAdaptationSpace::P3D65,
        gamma: crate::ChromaticAdaptationGamma::Srgb,
        ..crate::ChromaticAdaptationParameters::default()
    };
    assert_eq!(
        chromatic_adaptation_op(&graph),
        Some(
            crate::ChromaticAdaptationGrade::new(parameters)
                .expect("the authored values are in range")
        )
    );
}

#[test]
fn chromatic_adaptation_invalid_weight_is_an_author_error() {
    let effect = instantiate_effect_node(EffectType::ChromaticAdaptation)
        .expect("the chromatic adaptation effect should instantiate");
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(
        &mut document,
        "chromatic_adaptation.target_weight",
        serde_json::json!({"Float": 1.5}),
    );
    let tampered: EffectNode = serde_json::from_value(document).expect("reopen the tampered node");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("a weight past the authored range must not reach a graph");
    assert!(matches!(
        error,
        EffectGraphBuildError::InvalidAuthorState {
            effect_id: reported,
            ..
        } if reported == effect_id
    ));
    let reason = format!("{error:?}");
    assert!(
        reason.contains("chromatic_adaptation.target_weight"),
        "the persisted value contract names the parameter: {reason}"
    );
}

#[test]
fn chromatic_adaptation_unknown_menu_key_is_an_author_error() {
    let effect = instantiate_effect_node(EffectType::ChromaticAdaptation)
        .expect("the chromatic adaptation effect should instantiate");
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(
        &mut document,
        "chromatic_adaptation.method",
        serde_json::json!({"Enum": "ciecam02"}),
    );
    let tampered: EffectNode = serde_json::from_value(document).expect("reopen the tampered node");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("an unknown menu key must not reach a graph");
    let reason = format!("{error:?}");
    assert!(
        reason.contains("ciecam02"),
        "the error names the rejected menu key: {reason}"
    );
}

fn highlight_op(graph: &EffectRenderGraph) -> Option<crate::HighlightGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Highlight { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Highlight { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_highlight(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::Highlight)
        .expect("the highlight effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Highlight.property_path(parameter),
                value: value.clone(),
            })
            .expect("the highlight parameter should be assignable");
    }
    effect
}

#[test]
fn highlight_defaults_match_the_dump() {
    let effect_type = EffectType::Highlight;
    let properties = default_properties_for(effect_type.clone());
    let expected = [
        ("alpha_scale", "Alpha比例"),
        ("low", "低"),
        ("merge_over", "向上合并"),
        ("curve", "曲线"),
        ("points", "点的数量"),
        ("red_scale", "红色比例"),
        ("green_scale", "绿色比例"),
        ("blue_scale", "蓝色比例"),
        ("angle", "角度"),
        ("length", "长度"),
        ("colour_scale", "颜色比例"),
        ("high", "高"),
        ("highlight_mask", "高光遮罩"),
        ("mask_layer", "高光遮罩 Layering"),
    ];
    assert_eq!(properties.iter().count(), expected.len());
    for (order, (parameter, name)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("高光提取")
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }
    assert_eq!(
        effect_type.property_namespace(),
        "highlight",
        "the namespace is the FTL key stem"
    );
    assert_eq!(effect_type.category_path(), vec!["光效"]);

    let defaults = [
        (
            "alpha_scale",
            crate::HIGHLIGHT_DEFAULT_ALPHA_SCALE,
            0.0,
            1.0,
        ),
        ("low", crate::HIGHLIGHT_DEFAULT_LOW, 0.0, 1.0),
        ("merge_over", 1.0, 0.0, 1.0),
        (
            "curve",
            crate::HIGHLIGHT_DEFAULT_CURVE,
            crate::HIGHLIGHT_MIN_CURVE as f64,
            crate::HIGHLIGHT_MAX_CURVE as f64,
        ),
        (
            "points",
            crate::HIGHLIGHT_DEFAULT_POINTS as f32,
            crate::HIGHLIGHT_MIN_POINTS as f64,
            crate::HIGHLIGHT_MAX_POINTS as f64,
        ),
        ("red_scale", 1.0, 0.0, crate::HIGHLIGHT_MAX_SCALE as f64),
        ("green_scale", 1.0, 0.0, crate::HIGHLIGHT_MAX_SCALE as f64),
        ("blue_scale", 1.0, 0.0, crate::HIGHLIGHT_MAX_SCALE as f64),
        (
            "angle",
            crate::HIGHLIGHT_DEFAULT_ANGLE_DEGREES,
            -180.0,
            180.0,
        ),
        ("length", crate::HIGHLIGHT_DEFAULT_LENGTH, 0.0, 1.0),
        (
            "colour_scale",
            crate::HIGHLIGHT_DEFAULT_COLOUR_SCALE,
            0.0,
            crate::HIGHLIGHT_MAX_SCALE as f64,
        ),
        ("high", crate::HIGHLIGHT_DEFAULT_HIGH, 0.0, 1.0),
    ];
    for (parameter, default, min, max) in defaults {
        let path = effect_type.property_path(parameter);
        let property = properties.property(&path).expect("the parameter is defined");
        assert_eq!(property.evaluate(tt(0)), PropertyValue::Float(default));
        let numeric = property
            .descriptor
            .schema
            .numeric
            .as_ref()
            .expect("every numeric parameter declares a range");
        let contract = numeric.first().expect("one numeric contract per parameter");
        assert_eq!(contract.hard_range.min, min, "{parameter} minimum");
        assert_eq!(contract.hard_range.max, max, "{parameter} maximum");
    }

    let mask = properties
        .property(&effect_type.property_path("highlight_mask"))
        .expect("the mask is defined");
    assert_eq!(mask.evaluate(tt(0)), PropertyValue::MaskReference(None));
    let layer = properties
        .property(&effect_type.property_path("mask_layer"))
        .expect("the mask layer is defined");
    assert_eq!(layer.evaluate(tt(0)), PropertyValue::Int(1));
    let numeric = layer.descriptor.schema.numeric.as_ref().expect("the layer declares a range");
    let contract = numeric.first().expect("one numeric contract per parameter");
    assert_eq!(contract.hard_range.min, 1.0);
    assert_eq!(contract.hard_range.max, 19.0);
    assert_eq!(
        crate::HighlightGrade::documented_defaults().parameters().alpha_scale,
        crate::HIGHLIGHT_DEFAULT_ALPHA_SCALE
    );
}

#[test]
fn highlight_defaults_build_one_spatial_op_with_scratch() {
    let effect = instantiate_effect_node(EffectType::Highlight)
        .expect("the highlight effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default highlight should compile");
    let grade = highlight_op(&graph).expect("the default parameters emit the streak");
    assert_eq!(grade, crate::HighlightGrade::documented_defaults());
    assert_eq!(
        graph.nodes.len(),
        2,
        "the source plus exactly one highlight node"
    );
    let op = EffectRenderOp::Highlight { grade };
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        1,
        "the kernel keeps one straight snapshot of the source frame"
    );
    assert_eq!(op.estimated_cost(), 4);
    let pass = crate::spatial_pass_for(&op).expect("the streak runs as a spatial pass");
    assert_eq!(pass.name(), "highlight");
    assert_eq!(pass.horizontal_halo(), u32::MAX);
    assert_eq!(pass.vertical_halo(), u32::MAX);
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        132
    );
}

#[test]
fn highlight_zero_alpha_merge_builds_no_node() {
    let effect = author_highlight(&[("alpha_scale", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the zero alpha merge should compile");
    assert_eq!(graph.nodes.len(), 1);
    assert_eq!(highlight_op(&graph), None);
}

#[test]
fn highlight_parameters_round_trip() {
    let effect = author_highlight(&[
        ("alpha_scale", PropertyValue::Float(0.5)),
        ("low", PropertyValue::Float(0.25)),
        ("high", PropertyValue::Float(0.75)),
        ("merge_over", PropertyValue::Float(0.0)),
        ("curve", PropertyValue::Float(2.0)),
        ("points", PropertyValue::Float(8.0)),
        ("red_scale", PropertyValue::Float(0.25)),
        ("green_scale", PropertyValue::Float(0.5)),
        ("blue_scale", PropertyValue::Float(2.0)),
        ("angle", PropertyValue::Float(90.0)),
        ("length", PropertyValue::Float(0.5)),
        ("colour_scale", PropertyValue::Float(0.5)),
        ("mask_layer", PropertyValue::Int(3)),
    ]);
    let document = serde_json::to_value(&effect).expect("serialize the node");
    let restored: EffectNode = serde_json::from_value(document).expect("reopen the authored node");
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("the reopened highlight should compile");
    let parameters = crate::HighlightParameters {
        alpha_scale: 0.5,
        low: 0.25,
        high: 0.75,
        merge_over: 0.0,
        curve: 2.0,
        points: 8.0,
        red_scale: 0.25,
        green_scale: 0.5,
        blue_scale: 2.0,
        angle_degrees: 90.0,
        length: 0.5,
        colour_scale: 0.5,
    };
    assert_eq!(
        highlight_op(&graph),
        Some(crate::HighlightGrade::new(parameters).expect("the authored values are in range"))
    );
}

#[test]
fn highlight_invalid_curve_is_an_author_error() {
    let effect = instantiate_effect_node(EffectType::Highlight)
        .expect("the highlight effect should instantiate");
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(
        &mut document,
        "highlight.curve",
        serde_json::json!({"Float": 5.0}),
    );
    let tampered: EffectNode = serde_json::from_value(document).expect("reopen the tampered node");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("a curve past the authored range must not reach a graph");
    assert!(matches!(
        error,
        EffectGraphBuildError::InvalidAuthorState {
            effect_id: reported,
            ..
        } if reported == effect_id
    ));
    let reason = format!("{error:?}");
    assert!(
        reason.contains("highlight.curve"),
        "the value contract names the parameter: {reason}"
    );
}

#[test]
fn highlight_bound_mask_fails_closed() {
    let effect = instantiate_effect_node(EffectType::Highlight)
        .expect("the highlight effect should instantiate");
    let effect_id = effect.id;
    let mask = mondrian_core::MaskId::new();
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(
        &mut document,
        "highlight.highlight_mask",
        serde_json::json!({"MaskReference": mask.to_string()}),
    );
    let tampered: EffectNode =
        serde_json::from_value(document).expect("reopen the node with a bound mask");
    let graph = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE);
    if let Ok(graph) = graph {
        assert_eq!(highlight_op(&graph), None, "a bound mask must not stream");
    } else {
        let reason = format!("{graph:?}");
        assert!(
            reason.contains("高光遮罩"),
            "the refusal names the unported mask: {reason}"
        );
        assert!(
            reason.contains(&effect_id.to_string()),
            "the refusal names the effect"
        );
    }
}

fn scanlines_op(graph: &EffectRenderGraph) -> Option<crate::ScanlinesGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Scanlines { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Scanlines { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_scanlines(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::Scanlines)
        .expect("the scanlines effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Scanlines.property_path(parameter),
                value: value.clone(),
            })
            .expect("the scanlines parameter should be assignable");
    }
    effect
}

#[test]
fn scanlines_defaults_match_the_dump() {
    let effect_type = EffectType::Scanlines;
    let properties = default_properties_for(effect_type.clone());
    let expected = [
        ("appearance", "外观"),
        ("frequency", "扫描线频率"),
        ("sharpness", "扫描线锐度"),
        ("angle", "扫描线角度"),
        ("line_width", "线条宽度"),
        ("shift", "扫描线移位"),
        ("colour", "色彩"),
        ("color1_red", "色彩1 红"),
        ("color1_green", "色彩1 绿"),
        ("color1_blue", "色彩1 蓝"),
        ("color2_red", "色彩2 红"),
        ("color2_green", "色彩2 绿"),
        ("color2_blue", "色彩2 蓝"),
        ("red_offset", "红色偏移"),
        ("green_offset", "绿色偏移"),
        ("blue_offset", "蓝色偏移"),
        ("composite", "合成"),
        ("lines_only", "仅显示扫描线"),
        ("composite_type", "合成类型"),
    ];
    assert_eq!(properties.iter().count(), expected.len());
    for (order, (parameter, name)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("扫描线")
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
    }
    assert_eq!(
        effect_type.property_namespace(),
        "scanlines",
        "the namespace is the FTL key stem"
    );
    assert_eq!(effect_type.category_path(), vec!["胶片质感"]);

    let defaults = [
        ("appearance", crate::SCANLINES_DEFAULT_APPEARANCE, 0.0, 1.0),
        (
            "frequency",
            crate::SCANLINES_DEFAULT_FREQUENCY,
            crate::SCANLINES_MIN_FREQUENCY as f64,
            crate::SCANLINES_MAX_FREQUENCY as f64,
        ),
        ("sharpness", crate::SCANLINES_DEFAULT_SHARPNESS, 0.0, 1.0),
        (
            "angle",
            crate::SCANLINES_DEFAULT_ANGLE_DEGREES,
            -180.0,
            180.0,
        ),
        (
            "line_width",
            crate::SCANLINES_DEFAULT_LINE_WIDTH,
            crate::SCANLINES_MIN_LINE_WIDTH as f64,
            crate::SCANLINES_MAX_LINE_WIDTH as f64,
        ),
        ("shift", crate::SCANLINES_DEFAULT_SHIFT, -1.0, 1.0),
        ("colour", crate::SCANLINES_DEFAULT_COLOUR, 0.0, 1.0),
        ("composite", crate::SCANLINES_DEFAULT_COMPOSITE, 0.0, 1.0),
        ("lines_only", crate::SCANLINES_DEFAULT_LINES_ONLY, 0.0, 1.0),
    ];
    for (parameter, (default, min, max)) in
        defaults.into_iter().map(|entry| (entry.0, (entry.1, entry.2, entry.3)))
    {
        let path = effect_type.property_path(parameter);
        let property = properties.property(&path).expect("the parameter is defined");
        assert_eq!(property.evaluate(tt(0)), PropertyValue::Float(default));
        let numeric = property
            .descriptor
            .schema
            .numeric
            .as_ref()
            .expect("every numeric parameter declares a range");
        let contract = numeric.first().expect("one numeric contract per parameter");
        assert_eq!(contract.hard_range.min, min, "{parameter} minimum");
        assert_eq!(contract.hard_range.max, max, "{parameter} maximum");
    }

    let composite_type = properties
        .property(&effect_type.property_path("composite_type"))
        .expect("the composite type is defined");
    assert_eq!(
        composite_type.evaluate(tt(0)),
        PropertyValue::Enum("overlay".to_owned())
    );
    assert_eq!(
        crate::ScanlinesComposite::ALL.map(|composite| composite.as_key()),
        ["overlay", "screen", "add", "multiply", "normal"]
    );
    assert_eq!(
        crate::ScanlinesGrade::documented_defaults().parameters().frequency,
        crate::SCANLINES_DEFAULT_FREQUENCY
    );
}

#[test]
fn scanlines_defaults_build_one_point_op_without_scratch() {
    let effect = instantiate_effect_node(EffectType::Scanlines)
        .expect("the scanlines effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default scanlines should compile");
    let grade = scanlines_op(&graph).expect("the default parameters emit the pattern");
    assert_eq!(grade, crate::ScanlinesGrade::documented_defaults());
    assert_eq!(
        graph.nodes.len(),
        2,
        "the source plus exactly one scanlines node"
    );
    let op = EffectRenderOp::Scanlines { grade };
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        0,
        "the pattern is computed from the pixel's own coordinate"
    );
    assert_eq!(op.estimated_cost(), 1);
    assert!(
        crate::spatial_pass_for(&op).is_none(),
        "scanlines is a fused point operation, not a spatial pass"
    );
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        129
    );
}

#[test]
fn scanlines_zero_appearance_builds_no_node() {
    let effect = author_scanlines(&[("appearance", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the zero appearance should compile");
    assert_eq!(graph.nodes.len(), 1);
    assert_eq!(scanlines_op(&graph), None);
}

#[test]
fn scanlines_parameters_round_trip() {
    let effect = author_scanlines(&[
        ("frequency", PropertyValue::Float(30.0)),
        ("angle", PropertyValue::Float(90.0)),
        ("color2_red", PropertyValue::Float(0.25)),
        ("composite_type", PropertyValue::Enum("screen".to_owned())),
    ]);
    let document = serde_json::to_value(&effect).expect("serialize the node");
    let restored: EffectNode = serde_json::from_value(document).expect("reopen the authored node");
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("the reopened scanlines should compile");
    let parameters = crate::ScanlinesParameters {
        frequency: 30.0,
        angle_degrees: 90.0,
        color2: [0.25, 0.0, 0.0],
        composite_type: crate::ScanlinesComposite::Screen,
        ..crate::ScanlinesParameters::default()
    };
    assert_eq!(
        scanlines_op(&graph),
        Some(crate::ScanlinesGrade::new(parameters).expect("the authored values are in range"))
    );
}

#[test]
fn scanlines_invalid_frequency_is_an_author_error() {
    let effect = instantiate_effect_node(EffectType::Scanlines)
        .expect("the scanlines effect should instantiate");
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(
        &mut document,
        "scanlines.frequency",
        serde_json::json!({"Float": 200.0}),
    );
    let tampered: EffectNode = serde_json::from_value(document).expect("reopen the tampered node");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("a frequency past the authored range must not reach a graph");
    assert!(matches!(
        error,
        EffectGraphBuildError::InvalidAuthorState {
            effect_id: reported,
            ..
        } if reported == effect_id
    ));
    let reason = format!("{error:?}");
    assert!(
        reason.contains("scanlines.frequency"),
        "the persisted value contract names the parameter: {reason}"
    );
}

fn deinterlace_op(graph: &EffectRenderGraph) -> Option<crate::DeinterlaceGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Deinterlace { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Deinterlace { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_deinterlace(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::Deinterlace)
        .expect("the deinterlace effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Deinterlace.property_path(parameter),
                value: value.clone(),
            })
            .expect("the deinterlace parameter should be assignable");
    }
    effect
}

#[test]
fn deinterlace_defaults_match_the_dump() {
    let effect_type = EffectType::Deinterlace;
    let properties = default_properties_for(effect_type.clone());
    let expected = [("softness", "柔和度", ParameterUnit::Unitless)];
    assert_eq!(properties.iter().count(), expected.len());
    for (order, (parameter, name, unit)) in expected.iter().enumerate() {
        let path = effect_type.property_path(parameter);
        let property = properties
            .property(&path)
            .unwrap_or_else(|| panic!("{parameter} should be defined"));
        assert_eq!(property.descriptor.display_name, *name);
        assert_eq!(property.descriptor.schema.unit, *unit);
        assert_eq!(
            property.descriptor.ui_metadata.group_name.as_deref(),
            Some("去交错")
        );
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(order as u32)
        );
        assert_eq!(property.evaluate(tt(0)), PropertyValue::Float(0.0));
        let numeric = property
            .descriptor
            .schema
            .numeric
            .as_ref()
            .expect("the softness declares a range");
        let contract = numeric.first().expect("one numeric contract per parameter");
        assert_eq!(contract.hard_range.min, 0.0);
        assert_eq!(contract.hard_range.max, 1000.0);
    }
    assert_eq!(effect_type.property_namespace(), "deinterlace");
    assert_eq!(effect_type.category_path(), vec!["修复"]);
    assert_eq!(crate::DeinterlaceGrade::documented_defaults().taps(), 1);
}

#[test]
fn deinterlace_defaults_build_one_op_without_scratch() {
    let effect = instantiate_effect_node(EffectType::Deinterlace)
        .expect("the deinterlace effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default deinterlace should compile");
    let grade = deinterlace_op(&graph).expect("the default parameters emit the rebuild");
    assert_eq!(grade, crate::DeinterlaceGrade::documented_defaults());
    assert_eq!(
        graph.nodes.len(),
        2,
        "the source plus exactly one deinterlace node"
    );
    let op = EffectRenderOp::Deinterlace { grade };
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        0,
        "the rebuild only writes odd rows and only reads even rows"
    );
    assert_eq!(op.estimated_cost(), 1);
    let pass = crate::spatial_pass_for(&op).expect("the rebuild runs as a spatial pass");
    assert_eq!(pass.name(), "deinterlace");
    assert_eq!(pass.horizontal_halo(), 0);
    assert_eq!(pass.vertical_halo(), 1);
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        127
    );
}

#[test]
fn deinterlace_parameters_round_trip() {
    let effect = author_deinterlace(&[("softness", PropertyValue::Float(640.0))]);
    let document = serde_json::to_value(&effect).expect("serialize the node");
    let restored: EffectNode = serde_json::from_value(document).expect("reopen the authored node");
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("the reopened deinterlace should compile");
    let grade = deinterlace_op(&graph).expect("the authored softness emits the rebuild");
    assert_eq!(grade.softness(), 640.0);
    assert_eq!(grade.taps(), 3, "640 crosses the third tap step");
    assert_eq!(grade.halo(), 5);
}

#[test]
fn deinterlace_invalid_softness_is_an_author_error() {
    let effect = instantiate_effect_node(EffectType::Deinterlace)
        .expect("the deinterlace effect should instantiate");
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(
        &mut document,
        "deinterlace.softness",
        serde_json::json!({"Float": 1000.5}),
    );
    let tampered: EffectNode = serde_json::from_value(document).expect("reopen the tampered node");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("softness past the authored range must not reach a graph");
    assert!(matches!(
        error,
        EffectGraphBuildError::InvalidAuthorState {
            effect_id: reported,
            ..
        } if reported == effect_id
    ));
    let reason = format!("{error:?}");
    assert!(
        reason.contains("deinterlace.softness"),
        "the persisted value contract names the parameter: {reason}"
    );
}
fn watercolor_op(graph: &EffectRenderGraph) -> Option<crate::WatercolorGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Watercolor { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Watercolor { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn author_watercolor(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::Watercolor)
        .expect("the watercolor effect should instantiate");
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Watercolor.property_path(parameter),
                value: value.clone(),
            })
            .expect("the watercolor parameter should be assignable");
    }
    effect
}

#[test]
fn watercolor_defaults_match_the_dump() {
    let effect_type = EffectType::Watercolor;
    let properties = default_properties_for(effect_type.clone());
    assert_eq!(properties.iter().count(), 2);
    let channel = properties
        .property(&effect_type.property_path("channel"))
        .expect("the guide channel should be defined");
    assert_eq!(channel.descriptor.display_name, "通道");
    assert_eq!(
        channel.descriptor.ui_metadata.group_name.as_deref(),
        Some("水彩")
    );
    assert_eq!(channel.descriptor.ui_metadata.display_order, Some(0));
    assert_eq!(
        channel.evaluate(tt(0)),
        PropertyValue::Enum("luminance".to_owned())
    );
    assert_eq!(
        crate::WatercolorChannel::ALL.map(|guide| guide.as_key()),
        ["luminance", "red", "green", "blue"]
    );
    let smoothness = properties
        .property(&effect_type.property_path("smoothness"))
        .expect("the smoothness should be defined");
    assert_eq!(smoothness.descriptor.display_name, "平滑度");
    assert_eq!(
        smoothness.descriptor.ui_metadata.group_name.as_deref(),
        Some("水彩")
    );
    assert_eq!(smoothness.descriptor.ui_metadata.display_order, Some(1));
    assert_eq!(smoothness.evaluate(tt(0)), PropertyValue::Float(0.01));
    let numeric = smoothness
        .descriptor
        .schema
        .numeric
        .as_ref()
        .expect("the smoothness declares a range");
    let contract = numeric.first().expect("one numeric contract per parameter");
    assert_eq!(contract.hard_range.min, 0.0);
    assert_eq!(contract.hard_range.max, 1.0);
    assert_eq!(effect_type.property_namespace(), "watercolor");
    assert_eq!(effect_type.category_path(), vec!["风格化"]);
    assert_eq!(crate::WatercolorGrade::documented_defaults().radius(), 1);
}

#[test]
fn watercolor_defaults_build_one_op_with_scratch() {
    let effect = instantiate_effect_node(EffectType::Watercolor)
        .expect("the watercolor effect should instantiate");
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the default watercolor should compile");
    let grade = watercolor_op(&graph).expect("the default parameters emit the diffusion");
    assert_eq!(grade, crate::WatercolorGrade::documented_defaults());
    assert_eq!(
        graph.nodes.len(),
        2,
        "the source plus exactly one watercolor node"
    );
    let op = EffectRenderOp::Watercolor { grade };
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&op),
        1,
        "the kernel keeps one straight snapshot of the source frame"
    );
    assert_eq!(op.estimated_cost(), 2);
    let pass = crate::spatial_pass_for(&op).expect("the diffusion runs as a spatial pass");
    assert_eq!(pass.name(), "watercolor");
    assert_eq!(pass.horizontal_halo(), 1);
    assert_eq!(pass.vertical_halo(), 1);
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        128
    );
}

#[test]
fn watercolor_zero_smoothness_builds_no_node() {
    // The smoothness floor is a byte identity, so the builder elides it.
    let effect = author_watercolor(&[("smoothness", PropertyValue::Float(0.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
        .expect("the identity configuration should compile");
    assert_eq!(graph.nodes.len(), 1);
    assert_eq!(watercolor_op(&graph), None);
}

#[test]
fn watercolor_parameters_round_trip() {
    let effect = author_watercolor(&[
        ("channel", PropertyValue::Enum("red".to_owned())),
        ("smoothness", PropertyValue::Float(0.5)),
    ]);
    let document = serde_json::to_value(&effect).expect("serialize the node");
    let restored: EffectNode = serde_json::from_value(document).expect("reopen the authored node");
    let graph = build_effect_render_graph(&[restored], tt(0), TEST_WORKING_SPACE)
        .expect("the reopened watercolor should compile");
    let grade = watercolor_op(&graph).expect("the authored pair emits the diffusion");
    assert_eq!(grade.channel(), crate::WatercolorChannel::Red);
    assert_eq!(grade.smoothness(), 0.5);
    assert_eq!(grade.radius(), 3, "1 + round(1.5) widens the window");
}

#[test]
fn watercolor_invalid_smoothness_is_an_author_error() {
    let effect = instantiate_effect_node(EffectType::Watercolor)
        .expect("the watercolor effect should instantiate");
    let effect_id = effect.id;
    let mut document = serde_json::to_value(&effect).expect("serialize the node");
    overwrite_static_value(
        &mut document,
        "watercolor.smoothness",
        serde_json::json!({"Float": 1.5}),
    );
    let tampered: EffectNode = serde_json::from_value(document).expect("reopen the tampered node");
    let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
        .expect_err("smoothness past the authored range must not reach a graph");
    assert!(matches!(
        error,
        EffectGraphBuildError::InvalidAuthorState {
            effect_id: reported,
            ..
        } if reported == effect_id
    ));
    let reason = format!("{error:?}");
    assert!(
        reason.contains("watercolor.smoothness"),
        "the persisted value contract names the parameter: {reason}"
    );
}

fn chromatic_aberration_removal_op(graph: &EffectRenderGraph) -> Option<&EffectRenderOp> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: op @ EffectRenderOp::ChromaticAberrationRemoval { .. },
            ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: op @ EffectRenderOp::ChromaticAberrationRemoval { .. },
            ..
        } => Some(op),
        _ => None,
    })
}

fn author_chromatic_aberration_removal(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let kind = EffectType::ChromaticAberrationRemoval;
    let mut effect = instantiate_effect_node(kind.clone()).unwrap();
    for (parameter, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: kind.property_path(parameter),
                value: value.clone(),
            })
            .unwrap();
    }
    effect
}

fn build_chromatic_aberration_removal_directly(
    parameters: &[(&str, PropertyValue)],
) -> Result<EffectRenderGraph, EffectGraphBuildError> {
    let kind = EffectType::ChromaticAberrationRemoval;
    let mut effect = EffectNode::new(kind.clone());
    for (field, value) in parameters {
        effect.define_property(
            PropertyDescriptor::new(kind.property_path(field), *field, value.clone())
                .with_parameter_id(builtin_parameter_id(&kind, field)),
        );
    }
    let mut state = EffectGraphBuilderState::new();
    authoring::frame_builder(&kind).unwrap()(
        &effect,
        EffectEvalContext {
            time: tt(0),
            working_color_space: TEST_WORKING_SPACE,
            frame_context: None,
        },
        &mut state,
    )?;
    Ok(state.finish())
}

#[test]
fn a_zero_chroma_amount_builds_no_operation() {
    let effect = author_chromatic_aberration_removal(&[("edge_scale", PropertyValue::Float(10.0))]);
    let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE).unwrap();
    assert!(graph.is_identity());
}

#[test]
fn chromatic_aberration_removal_carries_the_authored_amounts() {
    let effect = author_chromatic_aberration_removal(&[
        ("lateral", PropertyValue::Float(2.0)),
        ("longitudinal", PropertyValue::Float(-1.0)),
        ("edge_scale", PropertyValue::Float(4.0)),
        ("centre", PropertyValue::Vec2(glam::Vec2::new(0.25, 0.75))),
    ]);
    let kind = EffectType::ChromaticAberrationRemoval;
    assert_eq!(EffectType::from_key(&kind.key()), kind);
    let properties = default_properties_for(kind.clone());
    assert_eq!(properties.iter().count(), 4);
    let centre = properties.property(&kind.property_path("centre")).unwrap();
    assert_eq!(centre.descriptor.schema.unit, ParameterUnit::Normalized);
    assert_eq!(
        centre.evaluate(tt(0)),
        PropertyValue::Vec2(glam::Vec2::splat(0.5))
    );
    let reopened = serde_json::from_value(serde_json::to_value(effect).unwrap()).unwrap();
    let graph = build_effect_render_graph(&[reopened], tt(0), TEST_WORKING_SPACE).unwrap();
    let Some(EffectRenderOp::ChromaticAberrationRemoval { grade }) =
        chromatic_aberration_removal_op(&graph)
    else {
        panic!("the reopened correction must reach the graph");
    };
    assert_eq!(
        *grade,
        crate::ChromaticAberrationRemovalGrade::new(2.0, -1.0, 4.0, [0.25, 0.75]).unwrap()
    );
}

#[test]
fn an_animated_chroma_amount_changes_the_hash() {
    let mut effect = author_chromatic_aberration_removal(&[]);
    for (time, value) in [(tt(0), 0.5), (tt(30), 2.0)] {
        effect
            .apply_property_mutation(PropertyMutation::SetKeyframe {
                path: EffectType::ChromaticAberrationRemoval.property_path("lateral"),
                keyframe: Keyframe::linear(time, PropertyValue::Float(value)),
            })
            .unwrap();
    }
    let at = |time| {
        let graph =
            build_effect_render_graph(std::slice::from_ref(&effect), time, TEST_WORKING_SPACE)
                .unwrap();
        EffectRenderPlan {
            ops: vec![chromatic_aberration_removal_op(&graph).unwrap().clone()],
        }
        .signature_hash()
    };
    assert_ne!(at(tt(0)), at(tt(30)));
}

#[test]
fn chromatic_aberration_removal_centre_accepts_both_vec2_representations() {
    for centre in [
        PropertyValue::Vec2(glam::Vec2::new(0.25, 0.75)),
        PropertyValue::DoubleVec2([0.25, 0.75]),
    ] {
        let graph = build_chromatic_aberration_removal_directly(&[
            ("lateral", PropertyValue::Float(1.0)),
            ("centre", centre),
        ])
        .unwrap();
        let Some(EffectRenderOp::ChromaticAberrationRemoval { grade }) =
            chromatic_aberration_removal_op(&graph)
        else {
            panic!("active correction");
        };
        assert_eq!(grade.centre(), [0.25, 0.75]);
    }
    assert!(matches!(
        build_chromatic_aberration_removal_directly(&[("centre", PropertyValue::Float(0.5))]),
        Err(EffectGraphBuildError::InvalidAuthorState { reason, .. }) if reason.contains("point")
    ));
}

#[test]
fn an_out_of_window_chroma_amount_is_refused() {
    let value = PropertyValue::Float(6.0);
    assert!(matches!(
        build_chromatic_aberration_removal_directly(&[("lateral", value.clone())]),
        Err(EffectGraphBuildError::InvalidAuthorState { reason, .. }) if reason.contains("lateral")
    ));
    let mut document = serde_json::to_value(author_chromatic_aberration_removal(&[])).unwrap();
    overwrite_static_value(
        &mut document,
        "chromatic_aberration_removal.lateral",
        serde_json::to_value(value).unwrap(),
    );
    let tampered = serde_json::from_value(document).unwrap();
    assert!(matches!(
        build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE),
        Err(EffectGraphBuildError::InvalidAuthorState { reason, .. }) if reason.contains("chromatic_aberration_removal.lateral")
    ));
}

#[test]
fn a_non_finite_chroma_amount_is_refused() {
    assert!(matches!(
        build_chromatic_aberration_removal_directly(&[("lateral", PropertyValue::Float(f32::NAN))]),
        Err(EffectGraphBuildError::InvalidAuthorState { reason, .. }) if reason.contains("lateral") && reason.contains("finite")
    ));
}

#[test]
fn chromatic_aberration_removal_contract_admits_both_modes_and_executes_the_full_frame() {
    use crate::EffectExecutionModes;

    let kind = EffectType::ChromaticAberrationRemoval;
    let contract = effect_definition(&kind).unwrap().execution_contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
    assert_eq!(contract.roi_propagation, EffectRoiPropagation::FullFrame);
    let effect = author_chromatic_aberration_removal(&[("lateral", PropertyValue::Float(1.0))]);
    let compiled = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE).unwrap();
    let op = chromatic_aberration_removal_op(compiled.graph()).unwrap();
    assert_eq!(op.estimated_cost(), 3);
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(op),
        115
    );
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(op), 1);
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&compiled).unwrap();
    assert!(matches!(
        pipeline.stages(),
        [crate::EffectGpuStage::Spatial {
            pass: crate::EffectGpuSpatialPass::ChromaticAberrationRemoval { .. },
            ..
        }]
    ));
    let pixels: Vec<_> = (0..81)
        .map(|index| {
            let x = (index % 9) as f32;
            [x, (index / 9) as f32, x, 1.0]
        })
        .collect();
    let output = crate::apply_compiled_effect_graph_rgba_f32(
        crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(9, 9),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &pixels,
        ),
        &compiled,
        0,
    )
    .unwrap();
    assert_eq!(output[4 * 9 + 6], [6.5, 4.0, 5.5, 1.0]);
}

#[test]
fn basic_3d_round_trips_author_values_and_schema() {
    let kind = EffectType::Basic3D;
    assert_eq!(EffectType::from_key("builtin.basic_3d"), kind);
    let mut effect = instantiate_effect_node(kind.clone()).unwrap();
    assert_eq!(default_properties_for(kind.clone()).iter().count(), 4);
    assert!(
        build_effect_render_graph(std::slice::from_ref(&effect), tt(0), TEST_WORKING_SPACE)
            .unwrap()
            .is_identity()
    );
    let expected = [
        ("swivel", 37.0, ParameterUnit::Degrees),
        ("tilt", -21.0, ParameterUnit::Degrees),
        ("distance", 12.0, ParameterUnit::Pixels),
        ("specular", 0.75, ParameterUnit::Normalized),
    ];
    let properties = default_properties_for(kind.clone());
    for (field, value, unit) in expected {
        let path = kind.property_path(field);
        let property = properties.property(&path).unwrap();
        assert_eq!(property.descriptor.schema.unit, unit);
        assert_eq!(property.evaluate(tt(0)), PropertyValue::Float(0.0));
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path,
                value: PropertyValue::Float(value),
            })
            .unwrap();
    }
    let reopened = serde_json::from_value(serde_json::to_value(effect).unwrap()).unwrap();
    let compiled = compile_clip_effect_graph(&[reopened], &[], tt(0), TEST_WORKING_SPACE).unwrap();
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&compiled).unwrap();
    let [crate::EffectGpuStage::Spatial {
        pass: crate::EffectGpuSpatialPass::Basic3D { grade },
        ..
    }] = pipeline.stages()
    else {
        panic!("the reopened card must lower to one Basic 3D stage");
    };
    assert_eq!(grade.authored_values(), expected.map(|(_, value, _)| value));
}

#[test]
fn a_basic_3d_keyframe_changes_the_compiled_fingerprint() {
    let kind = EffectType::Basic3D;
    let mut effect = instantiate_effect_node(kind.clone()).unwrap();
    for (time, value) in [(tt(0), 5.0), (tt(30), 15.0)] {
        effect
            .apply_property_mutation(PropertyMutation::SetKeyframe {
                path: kind.property_path("tilt"),
                keyframe: Keyframe::linear(time, PropertyValue::Float(value)),
            })
            .unwrap();
    }
    let at = |time| {
        compile_clip_effect_graph(std::slice::from_ref(&effect), &[], time, TEST_WORKING_SPACE)
            .unwrap()
            .semantic_fingerprint()
    };
    assert_ne!(at(tt(0)), at(tt(30)));
}

#[test]
fn basic_3d_rejects_persisted_distance_outside_the_schema() {
    let kind = EffectType::Basic3D;
    let mut document = serde_json::to_value(instantiate_effect_node(kind).unwrap()).unwrap();
    overwrite_static_value(
        &mut document,
        "basic_3d.distance",
        serde_json::to_value(PropertyValue::Float(30_001.0)).unwrap(),
    );
    let tampered = serde_json::from_value(document).unwrap();
    assert!(matches!(
        build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE),
        Err(EffectGraphBuildError::InvalidAuthorState { reason, .. })
            if reason.contains("basic_3d.distance")
    ));
}

#[test]
fn basic_3d_executes_a_full_frame_float32_graph() {
    use std::hash::{Hash, Hasher};

    use crate::EffectExecutionModes;

    let kind = EffectType::Basic3D;
    let contract = effect_definition(&kind).unwrap().execution_contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
    assert_eq!(contract.roi_propagation, EffectRoiPropagation::FullFrame);
    let mut effect = instantiate_effect_node(kind.clone()).unwrap();
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: kind.property_path("distance"),
            value: PropertyValue::Float(9.0),
        })
        .unwrap();
    let compiled = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE).unwrap();
    let op = compiled
        .graph()
        .nodes
        .iter()
        .find_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: op @ EffectRenderOp::Basic3D { .. }, ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: op @ EffectRenderOp::Basic3D { .. }, ..
            } => Some(op),
            _ => None,
        })
        .unwrap();
    assert_eq!(op.estimated_cost(), 5);
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(op),
        116
    );
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(op), 1);
    let mut actual_hash = std::collections::hash_map::DefaultHasher::new();
    let mut expected_hash = std::collections::hash_map::DefaultHasher::new();
    op.hash_signature(&mut actual_hash);
    115u8.hash(&mut expected_hash);
    [0.0_f32, 0.0, 9.0, 0.0].map(f32::to_bits).hash(&mut expected_hash);
    assert_eq!(actual_hash.finish(), expected_hash.finish());
    let pixels: Vec<_> = (0..81)
        .map(|index| [(index % 9) as f32, (index / 9) as f32, 0.25, 1.0])
        .collect();
    let output = crate::apply_compiled_effect_graph_rgba_f32(
        crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(9, 9),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &pixels,
        ),
        &compiled,
        0,
    )
    .unwrap();
    assert_eq!(output[4 * 9 + 4], pixels[4 * 9 + 4]);
    assert_eq!(output[4 * 9 + 6], pixels[4 * 9 + 8]);
    assert_eq!(output[4 * 9 + 7], [0.0; 4]);
}

fn author_camera_view(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let kind = EffectType::CameraView;
    let mut effect = instantiate_effect_node(kind.clone()).unwrap();
    for (field, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: kind.property_path(field),
                value: value.clone(),
            })
            .unwrap();
    }
    effect
}

#[test]
fn camera_view_exposes_eight_typed_properties_and_elides_default_geometry() {
    let kind = EffectType::CameraView;
    assert_eq!(EffectType::from_key("builtin.camera_view"), kind);
    let properties = default_properties_for(kind.clone());
    assert_eq!(properties.iter().count(), 8);
    for (field, unit, expected) in [
        (
            "longitude",
            ParameterUnit::Degrees,
            PropertyValue::Float(0.0),
        ),
        (
            "latitude",
            ParameterUnit::Degrees,
            PropertyValue::Float(0.0),
        ),
        ("roll", ParameterUnit::Degrees, PropertyValue::Float(0.0)),
        (
            "focal_length",
            ParameterUnit::Pixels,
            PropertyValue::Float(500.0),
        ),
        (
            "distance",
            ParameterUnit::Unitless,
            PropertyValue::Float(1.0),
        ),
        ("zoom", ParameterUnit::Percent, PropertyValue::Float(100.0)),
        (
            "fill_color",
            ParameterUnit::Unitless,
            PropertyValue::Color(Color::WHITE),
        ),
        (
            "fill_alpha",
            ParameterUnit::Normalized,
            PropertyValue::Float(1.0),
        ),
    ] {
        let property = properties.property(&kind.property_path(field)).unwrap();
        assert_eq!(property.descriptor.schema.unit, unit);
        assert_eq!(property.evaluate(tt(0)), expected);
    }
    for effect in [
        author_camera_view(&[]),
        author_camera_view(&[("fill_alpha", PropertyValue::Float(0.25))]),
    ] {
        assert!(
            build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
                .unwrap()
                .is_identity()
        );
    }
}

#[test]
fn camera_view_preserves_author_values_and_hashes_animation() {
    use std::hash::{Hash, Hasher};

    let kind = EffectType::CameraView;
    let mut effect = author_camera_view(&[
        ("longitude", PropertyValue::Float(33.0)),
        ("latitude", PropertyValue::Float(-21.0)),
        ("roll", PropertyValue::Float(15.0)),
        ("focal_length", PropertyValue::Float(625.0)),
        ("distance", PropertyValue::Float(2.0)),
        ("zoom", PropertyValue::Float(125.0)),
        (
            "fill_color",
            PropertyValue::Color(Color { r: 0.25, g: 0.5, b: 0.75, a: 0.5 }),
        ),
    ]);
    for (time, value) in [(tt(0), 0.5), (tt(30), 0.75)] {
        effect
            .apply_property_mutation(PropertyMutation::SetKeyframe {
                path: kind.property_path("fill_alpha"),
                keyframe: Keyframe::linear(time, PropertyValue::Float(value)),
            })
            .unwrap();
    }
    let reopened =
        serde_json::from_value::<EffectNode>(serde_json::to_value(effect).unwrap()).unwrap();
    let at = |time| {
        compile_clip_effect_graph(
            std::slice::from_ref(&reopened),
            &[],
            time,
            TEST_WORKING_SPACE,
        )
        .unwrap()
    };
    let compiled = at(tt(0));
    assert_ne!(
        compiled.semantic_fingerprint(),
        at(tt(30)).semantic_fingerprint()
    );
    let op = compiled
        .graph()
        .nodes
        .iter()
        .find_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: op @ EffectRenderOp::CameraView { .. }, ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: op @ EffectRenderOp::CameraView { .. },
                ..
            } => Some(op),
            _ => None,
        })
        .unwrap();
    let EffectRenderOp::CameraView { grade } = op else {
        panic!("the reopened Camera View must reach the graph");
    };
    let expected = [
        33.0_f32, -21.0, 15.0, 625.0, 2.0, 125.0, 0.25, 0.5, 0.75, 0.5, 0.5,
    ];
    assert_eq!(grade.authored_values(), expected);
    assert_eq!(op.estimated_cost(), 5);
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(op),
        117
    );
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(op), 1);
    let mut actual_hash = std::collections::hash_map::DefaultHasher::new();
    let mut expected_hash = std::collections::hash_map::DefaultHasher::new();
    op.hash_signature(&mut actual_hash);
    116u8.hash(&mut expected_hash);
    expected.map(f32::to_bits).hash(&mut expected_hash);
    assert_eq!(actual_hash.finish(), expected_hash.finish());
}

#[test]
fn camera_view_rejects_a_persisted_focal_length_outside_the_schema() {
    let mut document = serde_json::to_value(author_camera_view(&[])).unwrap();
    overwrite_static_value(
        &mut document,
        "camera_view.focal_length",
        serde_json::to_value(PropertyValue::Float(0.0)).unwrap(),
    );
    let tampered = serde_json::from_value(document).unwrap();
    assert!(matches!(
        build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE),
        Err(EffectGraphBuildError::InvalidAuthorState { reason, .. })
            if reason.contains("camera_view.focal_length")
    ));
}

#[test]
fn camera_view_compiled_graph_creates_fill_coverage_at_the_frame_edges() {
    use crate::EffectExecutionModes;

    let contract = effect_definition(&EffectType::CameraView).unwrap().execution_contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
    assert_eq!(contract.roi_propagation, EffectRoiPropagation::FullFrame);
    let effect = author_camera_view(&[
        ("distance", PropertyValue::Float(2.0)),
        (
            "fill_color",
            PropertyValue::Color(Color { r: 0.25, g: 0.5, b: 0.75, a: 0.5 }),
        ),
        ("fill_alpha", PropertyValue::Float(0.5)),
    ]);
    let compiled = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE).unwrap();
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&compiled).unwrap();
    assert!(matches!(
        pipeline.stages(),
        [crate::EffectGpuStage::Spatial {
            pass: crate::EffectGpuSpatialPass::CameraView { .. },
            ..
        }]
    ));
    let pixels = [[-0.25, 0.75, 1.25, 0.0]; 81];
    let output = crate::apply_compiled_effect_graph_rgba_f32(
        crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(9, 9),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &pixels,
        ),
        &compiled,
        0,
    )
    .unwrap();
    assert_eq!(output[0], [0.25, 0.5, 0.75, 0.25]);
    assert_eq!(output[40], [0.0; 4]);
}

fn author_blanking_fill(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let kind = EffectType::BlankingFill;
    let mut effect = instantiate_effect_node(kind.clone()).unwrap();
    for (field, value) in parameters {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: kind.property_path(field),
                value: value.clone(),
            })
            .unwrap();
    }
    effect
}

#[test]
fn blanking_fill_has_twenty_six_controls_and_five_menu_options() {
    let kind = EffectType::BlankingFill;
    assert_eq!(EffectType::from_key("builtin.blanking_fill"), kind);
    let properties = default_properties_for(kind.clone());
    assert_eq!(properties.iter().count(), 26);
    let mode = properties.property(&kind.property_path("zoom_mode")).unwrap();
    assert_eq!(mode.evaluate(tt(0)), PropertyValue::Enum("stretch".into()));
    assert_eq!(
        mode.descriptor
            .schema
            .enum_options
            .iter()
            .map(|option| option.key.as_str())
            .collect::<Vec<_>>(),
        ["stretch", "zoom", "manual", "warp", "mirror"]
    );
    let crop = properties.property(&kind.property_path("crop_left")).unwrap();
    assert_eq!(crop.evaluate(tt(0)), PropertyValue::Float(0.05));
    assert_eq!(crop.descriptor.schema.unit, ParameterUnit::Normalized);
    let graph =
        build_effect_render_graph(&[author_blanking_fill(&[])], tt(0), TEST_WORKING_SPACE).unwrap();
    assert!(!graph.is_identity());
    let identity = author_blanking_fill(&[("crop_left", PropertyValue::Float(0.0))]);
    assert!(
        build_effect_render_graph(&[identity], tt(0), TEST_WORKING_SPACE)
            .unwrap()
            .is_identity()
    );
}

#[test]
fn blanking_fill_round_trips_author_controls_and_animated_fingerprint() {
    use std::hash::Hasher;

    let kind = EffectType::BlankingFill;
    let mut effect = author_blanking_fill(&[
        ("source_zoom", PropertyValue::Float(1.25)),
        ("split_lr", PropertyValue::Bool(true)),
        ("split_tb", PropertyValue::Bool(true)),
        ("crop_left", PropertyValue::Float(0.125)),
        ("crop_right", PropertyValue::Float(0.25)),
        ("crop_top", PropertyValue::Float(0.0625)),
        ("crop_bottom", PropertyValue::Float(0.1875)),
        ("center", PropertyValue::Bool(true)),
        ("zoom_mode", PropertyValue::Enum("manual".into())),
        ("expand", PropertyValue::Float(2.0)),
        ("aspect", PropertyValue::Float(0.75)),
        ("blend_edges", PropertyValue::Float(0.25)),
        ("background_blur", PropertyValue::Float(0.75)),
        (
            "fade_color",
            PropertyValue::Color(Color { r: 0.25, g: 0.5, b: 0.75, a: 0.5 }),
        ),
        ("shadow_strength", PropertyValue::Float(0.5)),
        ("shadow_angle", PropertyValue::Float(-45.0)),
        ("shadow_distance", PropertyValue::Float(0.25)),
        ("shadow_blur", PropertyValue::Float(0.125)),
        (
            "shadow_color",
            PropertyValue::Color(Color { r: 0.125, g: 0.25, b: 0.5, a: 0.75 }),
        ),
        ("stretch_split_lr", PropertyValue::Bool(true)),
        ("stretch_split_tb", PropertyValue::Bool(true)),
        ("stretch_left", PropertyValue::Float(-0.125)),
        ("stretch_right", PropertyValue::Float(-0.25)),
        ("stretch_top", PropertyValue::Float(-0.0625)),
        ("stretch_bottom", PropertyValue::Float(-0.1875)),
    ]);
    for (time, value) in [(tt(0), 0.125), (tt(30), 0.75)] {
        effect
            .apply_property_mutation(PropertyMutation::SetKeyframe {
                path: kind.property_path("fade"),
                keyframe: Keyframe::linear(time, PropertyValue::Float(value)),
            })
            .unwrap();
    }
    let reopened: EffectNode =
        serde_json::from_value(serde_json::to_value(effect).unwrap()).unwrap();
    let at = |time| {
        compile_clip_effect_graph(
            std::slice::from_ref(&reopened),
            &[],
            time,
            TEST_WORKING_SPACE,
        )
        .unwrap()
    };
    let graph = at(tt(0));
    assert_ne!(
        graph.semantic_fingerprint(),
        at(tt(30)).semantic_fingerprint()
    );
    let op = graph
        .graph()
        .nodes
        .iter()
        .find_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: op @ EffectRenderOp::BlankingFill { .. },
                ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: op @ EffectRenderOp::BlankingFill { .. },
                ..
            } => Some(op),
            _ => None,
        })
        .unwrap();
    let EffectRenderOp::BlankingFill { grade } = op else {
        panic!("the reopened effect must reach the graph");
    };
    assert_eq!(
        grade.parameters(),
        crate::BlankingFillParameters {
            source_zoom: 1.25,
            crop_split: [true; 2],
            crop: [0.125, 0.0625, 0.25, 0.1875],
            center: true,
            mode: crate::BlankingFillMode::Manual,
            expand: 2.0,
            aspect: 0.75,
            blend_edges: 0.25,
            background_blur: 0.75,
            fade: 0.125,
            fade_color: [0.25, 0.5, 0.75, 0.5],
            shadow_strength: 0.5,
            shadow_angle: -45.0,
            shadow_distance: 0.25,
            shadow_blur: 0.125,
            shadow_color: [0.125, 0.25, 0.5, 0.75],
            stretch_split: [true; 2],
            stretch: [-0.125, -0.0625, -0.25, -0.1875],
        }
    );
    assert_eq!(op.estimated_cost(), 8);
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(op),
        118
    );
    let mut actual = std::collections::hash_map::DefaultHasher::new();
    let mut expected = std::collections::hash_map::DefaultHasher::new();
    op.hash_signature(&mut actual);
    expected.write_u8(117);
    grade.hash_controls(&mut expected);
    assert_eq!(actual.finish(), expected.finish());
}

#[test]
fn blanking_fill_rejects_bad_crop_and_mode_in_persisted_projects() {
    for (field, value) in [
        ("blanking_fill.crop_right", PropertyValue::Float(0.5)),
        (
            "blanking_fill.zoom_mode",
            PropertyValue::Enum("invalid_mode".into()),
        ),
    ] {
        let mut document = serde_json::to_value(author_blanking_fill(&[])).unwrap();
        overwrite_static_value(&mut document, field, serde_json::to_value(value).unwrap());
        let tampered = serde_json::from_value(document).unwrap();
        assert!(matches!(
            build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE),
            Err(EffectGraphBuildError::InvalidAuthorState { reason, .. }) if reason.contains(field)
        ));
    }
}

#[test]
fn blanking_fill_compiled_graph_keeps_dimensions_and_handles_coverage() {
    use crate::EffectExecutionModes;

    let contract = effect_definition(&EffectType::BlankingFill).unwrap().execution_contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
    assert_eq!(contract.roi_propagation, EffectRoiPropagation::FullFrame);
    let pixels = [[0.0; 4]; 96];
    for mode in [
        crate::BlankingFillMode::Stretch,
        crate::BlankingFillMode::Warp,
    ] {
        let effect = author_blanking_fill(&[
            ("crop_left", PropertyValue::Float(0.25)),
            ("zoom_mode", PropertyValue::Enum(mode.key().into())),
            ("fade", PropertyValue::Float(0.5)),
        ]);
        let compiled =
            compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE).unwrap();
        let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&compiled).unwrap();
        let [crate::EffectGpuStage::Spatial {
            pass: crate::EffectGpuSpatialPass::BlankingFill { grade },
            ..
        }] = pipeline.stages()
        else {
            panic!("expected one Blanking Fill stage")
        };
        assert_eq!(grade.parameters().mode, mode);
        let scratch =
            crate::adjustment::render_op_f32_scratch_frames(&EffectRenderOp::BlankingFill {
                grade: *grade,
            });
        assert_eq!(scratch, if grade.warps_top_layer() { 1 } else { 2 });
        let output = crate::apply_compiled_effect_graph_rgba_f32(
            crate::EffectFloatFrameView::new(
                crate::EffectFrameExtent::new(12, 8),
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &pixels,
            ),
            &compiled,
            0,
        )
        .unwrap();
        assert_eq!(output.len(), 96);
        assert_eq!(
            output[0],
            if grade.warps_top_layer() {
                [0.0; 4]
            } else {
                [1.0, 1.0, 1.0, 0.5]
            }
        );
        assert_eq!(output[4 * 12 + 6], [0.0; 4]);
    }
}
