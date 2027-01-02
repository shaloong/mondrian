//! RES-05 Deflicker authoring, graph contract and temporal executor tests.

use std::collections::{BTreeSet, HashMap};

use crate::{
    apply_compiled_effect_graph_rgba_f32, apply_deflicker_f32_controlled, effect_library_types,
    prepare_temporal_frame_execution, DeflickerGrade, DeflickerSampling, DeflickerStabilize,
    EffectExecutionContinuity, EffectExecutionModes, EffectExecutionSession,
    EffectExecutionSessionConfig, EffectFloatFrameView, EffectFrameContext, EffectFrameExtent,
    EffectGraphBuildError, EffectGraphNodeId, EffectGraphNodeKind, EffectNode, EffectNodeExt,
    EffectPixelRoi, EffectProjectGeometry, EffectRenderOp, EffectRoiPropagation,
    EffectTemporalExecutionError, EffectTemporalExecutionRequest, EffectTemporalFrameProvider,
    EffectTemporalFrameProviderError, EffectTemporalFrameRequest, EffectTemporalGpuPlanBlocker,
    EffectTemporalInputExtent, EffectTemporalSourceIdentity, EffectTemporalSpan, EffectType,
    EffectValueFormat, EffectWorkingPrecision, LutPreparationCache, PreparedEffectProgram,
    PreparedEffectTemporalExecution, DEFLICKER_DEFAULT_BLACK_POINT, DEFLICKER_DEFAULT_MIDPOINT,
    DEFLICKER_DEFAULT_SAMPLE_SIZE, DEFLICKER_DEFAULT_WHITE_POINT, DEFLICKER_MAX_COORDINATE,
    DEFLICKER_MAX_SAMPLE_SIZE, DEFLICKER_MIN_SAMPLE_SIZE,
};
use mondrian_core::{
    automation::{Keyframe, PropertyValue},
    ColorFrameAlpha, ExecutionCancellationToken, ImageSampling, ParameterUnit, PropertyValueType,
    Rational, SampleAspectRatio, TimelineTime, TimelineTimeRange, WorkingColorSpace,
};

const WS: WorkingColorSpace = WorkingColorSpace::LinearRec709;
const WIDTH: usize = 9;
const HEIGHT: usize = 5;
const FRAME_BYTES: usize = WIDTH * HEIGHT * std::mem::size_of::<[f32; 4]>();
const PROBE: [f32; 4] = [0.11, 0.22, 0.33, 0.5];
const PROBE_LATER: [f32; 4] = [0.09, 0.18, 0.27, 0.0];
const REFERENCE_BLACK: [f32; 3] = [0.2, 0.2, 0.2];
const REFERENCE_MIDPOINT: [f32; 3] = [0.5, 0.5, 0.5];
const REFERENCE_WHITE: [f32; 3] = [0.8, 0.8, 0.8];
const CURRENT_BLACK: [f32; 3] = [0.15, 0.15, 0.15];
const CURRENT_MIDPOINT: [f32; 3] = [0.35, 0.35, 0.35];
const CURRENT_WHITE: [f32; 3] = [0.6, 0.6, 0.6];

fn tt(n: i64, d: i64) -> TimelineTime {
    TimelineTime::new(n, d).expect("timeline time")
}

fn frame_step() -> TimelineTime {
    tt(1, 25)
}

fn extent() -> EffectFrameExtent {
    EffectFrameExtent::new(WIDTH as u32, HEIGHT as u32)
}

fn property_id(name: &str) -> mondrian_core::ParameterId {
    EffectType::Deflicker.parameter_id(name).expect("deflicker parameter id")
}

fn frame_context(start: TimelineTime, duration: TimelineTime) -> EffectFrameContext {
    EffectFrameContext::new(
        Rational::FPS_25,
        EffectProjectGeometry::new(WIDTH as u32, HEIGHT as u32, SampleAspectRatio::SQUARE)
            .expect("deflicker geometry"),
        TimelineTimeRange::new(start, duration).expect("deflicker range"),
    )
    .expect("deflicker frame context")
}

fn prepare_program(
    effects: &[EffectNode],
    start: TimelineTime,
    duration: TimelineTime,
) -> PreparedEffectProgram {
    PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        effects,
        &[],
        &[],
        &[],
        WS,
        frame_context(start, duration),
        &LutPreparationCache::uncached(),
    )
    .expect("prepare deflicker program")
}

/// Sampling layout used by the temporal tests: three uniform 3x3 windows on
/// rows 1..=3 with probe rows above and below that no window touches.
fn anchored_frame(
    black: [f32; 3],
    midpoint: [f32; 3],
    white: [f32; 3],
    probe: [f32; 4],
) -> Vec<[f32; 4]> {
    let mut frame = vec![probe; WIDTH * HEIGHT];
    for y in 1..=3 {
        for x in 0..WIDTH {
            let rgb = if x <= 2 {
                black
            } else if x <= 5 {
                midpoint
            } else {
                white
            };
            frame[y * WIDTH + x] = [rgb[0], rgb[1], rgb[2], 1.0];
        }
    }
    frame
}

fn reference_frame() -> Vec<[f32; 4]> {
    anchored_frame(REFERENCE_BLACK, REFERENCE_MIDPOINT, REFERENCE_WHITE, PROBE)
}

fn current_frame() -> Vec<[f32; 4]> {
    anchored_frame(CURRENT_BLACK, CURRENT_MIDPOINT, CURRENT_WHITE, PROBE_LATER)
}

fn deflicker_effect(stabilize: &str) -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::Deflicker);
    for (name, value) in [
        (
            PROPERTY_STABILIZE,
            PropertyValue::Enum(stabilize.to_owned()),
        ),
        (
            "black_point",
            PropertyValue::Vec2(glam::Vec2::new(1.0, 2.0)),
        ),
        ("midpoint", PropertyValue::Vec2(glam::Vec2::new(4.0, 2.0))),
        (
            "white_point",
            PropertyValue::Vec2(glam::Vec2::new(7.0, 2.0)),
        ),
        ("sample_size", PropertyValue::Float(1.0)),
    ] {
        effect
            .set_static_value_by_parameter(&property_id(name), value)
            .expect("author deflicker control");
    }
    effect
}

const PROPERTY_STABILIZE: &str = "stabilize";

fn deflicker_nodes(graph: &crate::CompiledEffectGraph) -> Vec<(EffectGraphNodeId, DeflickerGrade)> {
    graph
        .graph()
        .nodes
        .iter()
        .filter_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::Deflicker { grade }, ..
            } => Some((node.id, *grade)),
            _ => None,
        })
        .collect()
}

fn op_hash(op: &EffectRenderOp) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    op.hash_signature(&mut hasher);
    op.estimated_cost().hash(&mut hasher);
    hasher.finish()
}

fn assert_invalid_author(error: &EffectGraphBuildError, needle: &str) {
    match error {
        EffectGraphBuildError::InvalidAuthorState { reason, .. } => assert!(
            reason.contains(needle),
            "reason should mention {needle:?}, got {reason:?}"
        ),
        other => panic!("expected InvalidAuthorState mentioning {needle:?}, got {other:?}"),
    }
}

#[test]
fn deflicker_schema_exposes_workbook_controls_ranges_units_and_static_menu() {
    let effect = EffectNode::with_defaults(EffectType::Deflicker);
    let properties: HashMap<String, _> = effect
        .properties
        .iter()
        .map(|(_, property)| {
            (
                property
                    .descriptor
                    .schema
                    .parameter_id
                    .as_str()
                    .rsplit('.')
                    .next()
                    .expect("parameter suffix")
                    .to_owned(),
                property.descriptor.clone(),
            )
        })
        .collect();
    let expected_names = [
        "stabilize",
        "black_point",
        "midpoint",
        "white_point",
        "sample_size",
    ];
    let mut ordered = effect.properties.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|(_, property)| {
        property.descriptor.ui_metadata.display_order.unwrap_or(u32::MAX)
    });
    let actual_names: Vec<_> = ordered
        .iter()
        .map(|(_, property)| {
            property
                .descriptor
                .schema
                .parameter_id
                .as_str()
                .rsplit('.')
                .next()
                .expect("parameter suffix")
                .to_owned()
        })
        .collect();
    assert_eq!(actual_names, expected_names);
    assert_eq!(properties.len(), 5);

    let stabilize = &properties["stabilize"].schema;
    assert_eq!(stabilize.value_type, PropertyValueType::Enum);
    assert_eq!(
        stabilize.default_value,
        PropertyValue::Enum("levels".to_owned())
    );
    assert!(!stabilize.is_animatable, "stabilize is a static menu");
    assert_eq!(stabilize.unit, ParameterUnit::Unitless);
    let options: Vec<_> = stabilize
        .enum_options
        .iter()
        .map(|option| {
            (
                option.key.as_str(),
                option.display_name.as_str(),
                option.message_id.as_str(),
            )
        })
        .collect();
    assert_eq!(
        options,
        [
            (
                "brightness",
                "亮度",
                "builtin.deflicker.stabilize.brightness"
            ),
            ("levels", "色阶", "builtin.deflicker.stabilize.levels"),
            ("curves", "曲线", "builtin.deflicker.stabilize.curves"),
        ]
    );

    for (name, label, default) in [
        ("black_point", "黑场", DEFLICKER_DEFAULT_BLACK_POINT),
        ("midpoint", "中点", DEFLICKER_DEFAULT_MIDPOINT),
        ("white_point", "白场", DEFLICKER_DEFAULT_WHITE_POINT),
    ] {
        let descriptor = &properties[name];
        let schema = &descriptor.schema;
        assert_eq!(descriptor.display_name, label);
        assert_eq!(schema.value_type, PropertyValueType::Vec2);
        assert_eq!(
            schema.default_value,
            PropertyValue::Vec2(glam::Vec2::new(default[0], default[1]))
        );
        assert!(schema.is_animatable);
        assert_eq!(schema.unit, ParameterUnit::Pixels);
        assert!(schema.enum_options.is_empty());
        let numeric = schema.numeric.as_ref().expect("bounded point range");
        assert_eq!(numeric.len(), 2, "{name} bounds both coordinates");
        for contract in numeric.iter() {
            assert_eq!(
                contract.hard_range.min,
                -f64::from(DEFLICKER_MAX_COORDINATE)
            );
            assert_eq!(contract.hard_range.max, f64::from(DEFLICKER_MAX_COORDINATE));
            assert_eq!(contract.step, Some(1.0));
        }
    }
    let sample_size = &properties["sample_size"];
    assert_eq!(sample_size.display_name, "采样半径");
    assert_eq!(sample_size.schema.value_type, PropertyValueType::Float);
    assert_eq!(
        sample_size.schema.default_value,
        PropertyValue::Float(DEFLICKER_DEFAULT_SAMPLE_SIZE)
    );
    assert!(sample_size.schema.is_animatable);
    assert_eq!(sample_size.schema.unit, ParameterUnit::Pixels);
    assert!(sample_size.schema.enum_options.is_empty());
    let numeric = sample_size.schema.numeric.as_ref().expect("bounded sample size");
    assert_eq!(numeric.len(), 1);
    assert_eq!(
        (
            numeric[0].hard_range.min,
            numeric[0].hard_range.max,
            numeric[0].step
        ),
        (
            f64::from(DEFLICKER_MIN_SAMPLE_SIZE),
            f64::from(DEFLICKER_MAX_SAMPLE_SIZE),
            Some(1.0)
        )
    );
    for name in expected_names {
        assert_eq!(
            properties[name].ui_metadata.group_name.as_deref(),
            Some("去闪烁"),
            "{name}"
        );
    }
}

#[test]
fn deflicker_registration_category_and_builtin_count_are_consistent() {
    assert_eq!(EffectType::Deflicker.key(), "builtin.deflicker");
    assert_eq!(
        EffectType::from_key("builtin.deflicker"),
        EffectType::Deflicker
    );
    assert_eq!(EffectType::Deflicker.display_name(), "去闪烁");
    assert_eq!(EffectType::Deflicker.property_namespace(), "deflicker");
    assert_eq!(EffectType::Deflicker.category_path(), ["颜色", "调色"]);
    let builtins = effect_library_types()
        .into_iter()
        .filter(|effect_type| effect_type.key().starts_with("builtin."))
        .map(|effect_type| effect_type.key())
        .collect::<BTreeSet<_>>();
    assert_eq!(builtins.len(), crate::EXPECTED_BUILTIN_COUNT);
    assert!(builtins.contains("builtin.deflicker"));
    let colors = crate::effect_category_tree()
        .into_iter()
        .find(|node| node.name == "颜色")
        .expect("颜色 category root");
    let grading = colors
        .children
        .into_iter()
        .find(|node| node.name == "调色")
        .expect("颜色 / 调色 category");
    assert!(grading.effects.contains(&EffectType::Deflicker));
}

#[test]
fn default_deflicker_requires_frame_context_and_declares_a_finite_closed_contract() {
    let effect = EffectNode::with_defaults(EffectType::Deflicker);
    let missing = PreparedEffectProgram::prepare(std::slice::from_ref(&effect), &[], WS)
        .expect_err("standalone default node has no frame context");
    assert_invalid_author(&missing, "frame");

    let start = tt(10, 1);
    let program = prepare_program(std::slice::from_ref(&effect), start, TimelineTime::ONE);
    let graph = program.evaluate(start).expect("first frame graph");
    let nodes = deflicker_nodes(&graph);
    assert_eq!(
        nodes.len(),
        1,
        "the first frame still emits the Deflicker node"
    );
    let (node_id, grade) = nodes[0];
    assert_eq!(grade.stabilize(), DeflickerStabilize::Levels);
    assert_eq!(grade.current(), DeflickerSampling::default());
    assert_eq!(grade.reference(), DeflickerSampling::default());
    assert_eq!(grade.reference_offset(), TimelineTime::ZERO);
    assert_eq!(grade.history_span(), TimelineTime::ONE);
    assert_eq!(grade.luminance_coefficients(), WS.luminance_coefficients());
    let expected = DeflickerGrade::new(
        DeflickerStabilize::Levels,
        DeflickerSampling::default(),
        DeflickerSampling::default(),
        TimelineTime::ZERO,
        TimelineTime::ONE,
        WS.luminance_coefficients(),
    )
    .expect("default grade");
    assert_eq!(grade, expected);

    assert_eq!(
        graph.node_execution_modes(node_id),
        Some(EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32))
    );
    assert_eq!(
        graph.execution_envelope().aggregate().execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
    assert_eq!(
        graph.execution_envelope().aggregate().roi_propagation,
        EffectRoiPropagation::FullFrame
    );
    assert!(graph.requires_primary_temporal_execution());
    assert_eq!(
        graph.primary_temporal_input_extent().expect("finite primary extent"),
        EffectTemporalInputExtent {
            past: EffectTemporalSpan::Finite(TimelineTime::ONE),
            future: EffectTemporalSpan::None,
        }
    );
    let stage = graph
        .stage_bindings()
        .iter()
        .find(|binding| binding.emitted_nodes().contains(&node_id))
        .expect("deflicker stage");
    assert_eq!(
        stage.contract().execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
    assert_eq!(
        stage.contract().roi_propagation,
        EffectRoiPropagation::FullFrame
    );
    assert_eq!(
        stage.contract().temporal_input,
        EffectTemporalInputExtent {
            past: EffectTemporalSpan::Finite(TimelineTime::ONE),
            future: EffectTemporalSpan::None,
        }
    );
}

#[test]
fn deflicker_rejects_absent_context_invalid_times_and_invalid_authored_values() {
    let effect = deflicker_effect("levels");
    let missing = PreparedEffectProgram::prepare(std::slice::from_ref(&effect), &[], WS)
        .expect_err("missing frame context");
    assert_invalid_author(&missing, "frame");

    let start = tt(10, 1);
    let program = prepare_program(std::slice::from_ref(&effect), start, TimelineTime::ONE);
    for invalid in [tt(0, 1), tt(9, 1), tt(11, 1), tt(12, 1)] {
        let error = program.evaluate(invalid).expect_err("time outside [start, end)");
        assert_invalid_author(&error, "available range");
    }
    assert!(program.evaluate(start).is_ok());
    let in_range = start.checked_add(frame_step()).expect("in range");
    let grade = deflicker_nodes(&program.evaluate(in_range).expect("in range graph"))[0].1;
    assert_eq!(grade.reference_offset(), past_offset(frame_step()));
    assert_eq!(grade.history_span(), TimelineTime::ONE);
    assert!(program.evaluate(start.checked_add(TimelineTime::ONE).expect("end")).is_err());

    for (name, value, needle) in [
        (
            "black_point",
            PropertyValue::Vec2(glam::Vec2::new(DEFLICKER_MAX_COORDINATE + 1.0, 0.0)),
            "black_point",
        ),
        (
            "midpoint",
            PropertyValue::Vec2(glam::Vec2::new(f32::NAN, 0.0)),
            "midpoint",
        ),
        (
            "white_point",
            PropertyValue::Vec2(glam::Vec2::new(0.0, -DEFLICKER_MAX_COORDINATE - 1.0)),
            "white_point",
        ),
        (
            "sample_size",
            PropertyValue::Float(DEFLICKER_MIN_SAMPLE_SIZE - 0.5),
            "sample_size",
        ),
        (
            "sample_size",
            PropertyValue::Float(DEFLICKER_MAX_SAMPLE_SIZE + 0.5),
            "sample_size",
        ),
        (
            "sample_size",
            PropertyValue::Float(f32::INFINITY),
            "sample_size",
        ),
    ] {
        let mut tampered = effect.clone();
        let rejected = tampered
            .set_static_value_by_parameter(&property_id(name), value)
            .expect_err("invalid authored control must fail closed");
        assert!(
            format!("{rejected:?}").contains(needle),
            "rejected {name}: {rejected:?}"
        );
    }
    let mut endpoints = effect;
    for (name, value) in [
        (
            "black_point",
            PropertyValue::Vec2(glam::Vec2::new(
                DEFLICKER_MAX_COORDINATE,
                -DEFLICKER_MAX_COORDINATE,
            )),
        ),
        (
            "sample_size",
            PropertyValue::Float(DEFLICKER_MIN_SAMPLE_SIZE),
        ),
        (
            "sample_size",
            PropertyValue::Float(DEFLICKER_MAX_SAMPLE_SIZE),
        ),
    ] {
        endpoints
            .set_static_value_by_parameter(&property_id(name), value)
            .expect("inclusive endpoint accepted");
    }
}

fn past_offset(value: TimelineTime) -> TimelineTime {
    TimelineTime::ZERO.checked_sub(value).expect("negative offset")
}

#[test]
fn deflicker_grade_tracks_custom_controls_and_freezes_reference_sampling_at_start() {
    let mut effect = deflicker_effect("curves");
    effect
        .set_static_value_by_parameter(&property_id("sample_size"), PropertyValue::Float(2.5))
        .expect("custom radius");
    let start = tt(10, 1);
    let duration = TimelineTime::ONE;
    let later = start.checked_add(tt(2, 25)).expect("later frame");
    let program = prepare_program(std::slice::from_ref(&effect), start, duration);

    let first = deflicker_nodes(&program.evaluate(start).expect("first graph"));
    assert_eq!(first.len(), 1);
    assert_eq!(
        first[0].1.current(),
        DeflickerSampling::new([1.0, 2.0], [4.0, 2.0], [7.0, 2.0], 2.5).expect("sampling")
    );
    assert_eq!(first[0].1.reference(), first[0].1.current());
    assert_eq!(first[0].1.reference_offset(), TimelineTime::ZERO);

    let current = deflicker_nodes(&program.evaluate(later).expect("later graph"));
    assert_eq!(current.len(), 1);
    let grade = current[0].1;
    let expected_sampling =
        DeflickerSampling::new([1.0, 2.0], [4.0, 2.0], [7.0, 2.0], 2.5).expect("sampling");
    assert_eq!(grade.current(), expected_sampling);
    assert_eq!(grade.reference(), expected_sampling);
    assert_eq!(grade.reference_offset(), past_offset(tt(2, 25)));
    assert_eq!(grade.history_span(), duration);
    assert_eq!(grade.luminance_coefficients(), WS.luminance_coefficients());

    // Animate the black point and sample radius: the current side follows the
    // output time while the reference side stays frozen at the owner start.
    let mut animated = EffectNode::with_defaults(EffectType::Deflicker);
    animated
        .set_static_value_by_parameter(
            &property_id("stabilize"),
            PropertyValue::Enum("levels".to_owned()),
        )
        .expect("levels");
    animated
        .set_static_value_by_parameter(
            &property_id("midpoint"),
            PropertyValue::Vec2(glam::Vec2::new(4.0, 2.0)),
        )
        .expect("midpoint");
    animated
        .set_static_value_by_parameter(
            &property_id("white_point"),
            PropertyValue::Vec2(glam::Vec2::new(7.0, 2.0)),
        )
        .expect("white point");
    for (name, start_value, later_value) in [
        (
            "black_point",
            PropertyValue::Vec2(glam::Vec2::new(20.0, 20.0)),
            PropertyValue::Vec2(glam::Vec2::new(40.0, 20.0)),
        ),
        (
            "sample_size",
            PropertyValue::Float(2.0),
            PropertyValue::Float(6.0),
        ),
    ] {
        let path = EffectType::Deflicker.property_path(name);
        animated
            .properties
            .set_keyframe(&path, Keyframe::linear(start, start_value))
            .expect("start keyframe");
        animated
            .properties
            .set_keyframe(&path, Keyframe::linear(later, later_value))
            .expect("later keyframe");
    }
    let animated_program = prepare_program(std::slice::from_ref(&animated), start, duration);
    let grade = deflicker_nodes(&animated_program.evaluate(later).expect("animated graph"))[0].1;
    assert_eq!(grade.current().black_point(), [40.0, 20.0]);
    assert_eq!(grade.reference().black_point(), [20.0, 20.0]);
    assert_eq!(grade.current().sample_size(), 6.0);
    assert_eq!(grade.reference().sample_size(), 2.0);
    assert_eq!(grade.current().midpoint(), [4.0, 2.0]);
    assert_eq!(grade.reference().midpoint(), [4.0, 2.0]);
    assert_eq!(grade.current().white_point(), [7.0, 2.0]);
    assert_eq!(grade.reference().white_point(), [7.0, 2.0]);

    // Changing only the reference-side keyframe leaves current sampling intact
    // but must change the operation hash (the complete grade is hashed).
    let mut changed_reference = animated.clone();
    let black_path = EffectType::Deflicker.property_path("black_point");
    changed_reference
        .properties
        .set_keyframe(
            &black_path,
            Keyframe::linear(start, PropertyValue::Vec2(glam::Vec2::new(22.0, 20.0))),
        )
        .expect("changed start keyframe");
    let changed_program =
        prepare_program(std::slice::from_ref(&changed_reference), start, duration);
    let changed = deflicker_nodes(&changed_program.evaluate(later).expect("changed graph"))[0].1;
    assert_eq!(changed.current(), grade.current());
    assert_eq!(changed.reference().black_point(), [22.0, 20.0]);
    assert_ne!(
        op_hash(&EffectRenderOp::Deflicker { grade }),
        op_hash(&EffectRenderOp::Deflicker { grade: changed })
    );
}

#[test]
fn deflicker_hash_is_sensitive_to_every_grade_field_and_uses_shape_191() {
    let current = DeflickerSampling::new([1.0, 2.0], [4.0, 2.0], [7.0, 2.0], 1.0).unwrap();
    let reference = DeflickerSampling::new([2.0, 3.0], [5.0, 3.0], [8.0, 3.0], 2.0).unwrap();
    let base = DeflickerGrade::new(
        DeflickerStabilize::Curves,
        current,
        reference,
        TimelineTime::new(-1, 2).unwrap(),
        TimelineTime::ONE,
        [0.2126, 0.7152, 0.0722],
    )
    .unwrap();
    let base_hash = op_hash(&EffectRenderOp::Deflicker { grade: base });
    assert_eq!(
        base_hash,
        op_hash(&EffectRenderOp::Deflicker { grade: base }),
        "hashing must be deterministic"
    );
    let variants = [
        DeflickerGrade::new(
            DeflickerStabilize::Brightness,
            current,
            reference,
            TimelineTime::new(-1, 2).unwrap(),
            TimelineTime::ONE,
            [0.2126, 0.7152, 0.0722],
        )
        .unwrap(),
        DeflickerGrade::new(
            DeflickerStabilize::Levels,
            current,
            reference,
            TimelineTime::new(-1, 2).unwrap(),
            TimelineTime::ONE,
            [0.2126, 0.7152, 0.0722],
        )
        .unwrap(),
        DeflickerGrade::new(
            DeflickerStabilize::Curves,
            DeflickerSampling::new([1.5, 2.0], [4.0, 2.0], [7.0, 2.0], 1.0).unwrap(),
            reference,
            TimelineTime::new(-1, 2).unwrap(),
            TimelineTime::ONE,
            [0.2126, 0.7152, 0.0722],
        )
        .unwrap(),
        DeflickerGrade::new(
            DeflickerStabilize::Curves,
            DeflickerSampling::new([1.0, 2.0], [4.5, 2.0], [7.0, 2.0], 1.0).unwrap(),
            reference,
            TimelineTime::new(-1, 2).unwrap(),
            TimelineTime::ONE,
            [0.2126, 0.7152, 0.0722],
        )
        .unwrap(),
        DeflickerGrade::new(
            DeflickerStabilize::Curves,
            DeflickerSampling::new([1.0, 2.0], [4.0, 2.0], [7.5, 2.0], 1.0).unwrap(),
            reference,
            TimelineTime::new(-1, 2).unwrap(),
            TimelineTime::ONE,
            [0.2126, 0.7152, 0.0722],
        )
        .unwrap(),
        DeflickerGrade::new(
            DeflickerStabilize::Curves,
            DeflickerSampling::new([1.0, 2.0], [4.0, 2.0], [7.0, 2.0], 1.5).unwrap(),
            reference,
            TimelineTime::new(-1, 2).unwrap(),
            TimelineTime::ONE,
            [0.2126, 0.7152, 0.0722],
        )
        .unwrap(),
        DeflickerGrade::new(
            DeflickerStabilize::Curves,
            current,
            DeflickerSampling::new([2.5, 3.0], [5.0, 3.0], [8.0, 3.0], 2.0).unwrap(),
            TimelineTime::new(-1, 2).unwrap(),
            TimelineTime::ONE,
            [0.2126, 0.7152, 0.0722],
        )
        .unwrap(),
        DeflickerGrade::new(
            DeflickerStabilize::Curves,
            current,
            DeflickerSampling::new([2.0, 3.0], [5.5, 3.0], [8.0, 3.0], 2.0).unwrap(),
            TimelineTime::new(-1, 2).unwrap(),
            TimelineTime::ONE,
            [0.2126, 0.7152, 0.0722],
        )
        .unwrap(),
        DeflickerGrade::new(
            DeflickerStabilize::Curves,
            current,
            DeflickerSampling::new([2.0, 3.0], [5.0, 3.0], [8.5, 3.0], 2.0).unwrap(),
            TimelineTime::new(-1, 2).unwrap(),
            TimelineTime::ONE,
            [0.2126, 0.7152, 0.0722],
        )
        .unwrap(),
        DeflickerGrade::new(
            DeflickerStabilize::Curves,
            current,
            DeflickerSampling::new([2.0, 3.0], [5.0, 3.0], [8.0, 3.0], 2.5).unwrap(),
            TimelineTime::new(-1, 2).unwrap(),
            TimelineTime::ONE,
            [0.2126, 0.7152, 0.0722],
        )
        .unwrap(),
        DeflickerGrade::new(
            DeflickerStabilize::Curves,
            current,
            reference,
            TimelineTime::new(-1, 4).unwrap(),
            TimelineTime::ONE,
            [0.2126, 0.7152, 0.0722],
        )
        .unwrap(),
        DeflickerGrade::new(
            DeflickerStabilize::Curves,
            current,
            reference,
            TimelineTime::new(-1, 2).unwrap(),
            TimelineTime::new(2, 1).unwrap(),
            [0.2126, 0.7152, 0.0722],
        )
        .unwrap(),
        DeflickerGrade::new(
            DeflickerStabilize::Curves,
            current,
            reference,
            TimelineTime::new(-1, 2).unwrap(),
            TimelineTime::ONE,
            [0.2126, 0.7152, 0.0723],
        )
        .unwrap(),
    ];
    assert_eq!(variants.len(), 13);
    for (index, variant) in variants.into_iter().enumerate() {
        assert_ne!(
            op_hash(&EffectRenderOp::Deflicker { grade: variant }),
            base_hash,
            "grade variant {index} must have a distinct hash"
        );
    }
    let op = EffectRenderOp::Deflicker { grade: base };
    assert_eq!(op.estimated_cost(), 2);
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        191
    );
    let debug = format!("{op:?}");
    assert!(debug.contains("Deflicker"), "{debug}");
    assert!(debug.contains("grade"), "{debug}");
}

// ---------------------------------------------------------------------------
// Temporal executor wiring
// ---------------------------------------------------------------------------

struct FlickerProvider {
    extent: EffectFrameExtent,
    identity: EffectTemporalSourceIdentity,
    frames: HashMap<TimelineTime, Vec<[f32; 4]>>,
    requests: Vec<EffectTemporalFrameRequest>,
}

impl FlickerProvider {
    fn new(
        extent: EffectFrameExtent,
        frames: impl IntoIterator<Item = (TimelineTime, Vec<[f32; 4]>)>,
    ) -> Self {
        Self {
            extent,
            identity: EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([7; 32]),
            frames: frames.into_iter().collect(),
            requests: Vec::new(),
        }
    }
}

impl EffectTemporalFrameProvider for FlickerProvider {
    fn source_identity(
        &self,
    ) -> Result<EffectTemporalSourceIdentity, EffectTemporalFrameProviderError> {
        Ok(self.identity)
    }

    fn retained_coverage_bytes(&self) -> usize {
        0
    }

    fn copy_frame(
        &mut self,
        request: EffectTemporalFrameRequest,
        cancellation: &ExecutionCancellationToken,
        destination: &mut Vec<[f32; 4]>,
    ) -> Result<(), EffectTemporalFrameProviderError> {
        if cancellation.is_canceled() {
            return Err(EffectTemporalFrameProviderError::Canceled);
        }
        let pixels = self.frames.get(&request.time()).ok_or_else(|| {
            EffectTemporalFrameProviderError::Unavailable {
                reason: format!("no frozen frame at {:?}", request.time()),
            }
        })?;
        if request.input_roi().region() != self.extent.full_frame_roi() {
            return Err(EffectTemporalFrameProviderError::InvalidTile {
                reason: "deflicker requires the complete input frame".to_owned(),
            });
        }
        destination.extend_from_slice(pixels);
        self.requests.push(request);
        Ok(())
    }
}

fn temporal_request(
    time: TimelineTime,
    generation: u64,
    output_roi: EffectPixelRoi,
    cancellation: ExecutionCancellationToken,
) -> EffectTemporalExecutionRequest {
    EffectTemporalExecutionRequest::new(
        generation,
        EffectExecutionContinuity::Discontinuous,
        time,
        extent(),
        ImageSampling::UNIT_SQUARE,
        output_roi,
        cancellation,
    )
}

fn prepare_execution(
    program: &PreparedEffectProgram,
    request: &EffectTemporalExecutionRequest,
) -> Result<PreparedEffectTemporalExecution, EffectTemporalExecutionError> {
    prepare_temporal_frame_execution(program, request, |_| Ok(1))
}

fn run_execution(
    execution: &PreparedEffectTemporalExecution,
    mut provider: FlickerProvider,
    budget: usize,
) -> Result<
    (
        crate::EffectTemporalExecutionOutput,
        Vec<EffectTemporalFrameRequest>,
    ),
    EffectTemporalExecutionError,
> {
    let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(budget));
    let output = session.execute_prepared_temporal_f32(execution, &mut provider)?;
    Ok((output, provider.requests))
}

fn direct_deflicker(
    current: &[[f32; 4]],
    reference: Option<&[[f32; 4]]>,
    grade: &DeflickerGrade,
) -> Vec<[f32; 4]> {
    let mut pixels = current.to_vec();
    let mut checkpoint = || Ok::<(), ()>(());
    apply_deflicker_f32_controlled(
        &mut pixels,
        reference,
        WIDTH,
        HEIGHT,
        grade,
        &mut checkpoint,
    )
    .expect("direct deflicker kernel");
    pixels
}

fn sorted_request_times(requests: &[EffectTemporalFrameRequest]) -> Vec<TimelineTime> {
    let mut times = requests.iter().map(|request| request.time()).collect::<Vec<_>>();
    times.sort();
    times
}

fn assert_full_frame_requests(requests: &[EffectTemporalFrameRequest]) {
    assert!(
        requests
            .iter()
            .all(|request| request.input_roi().region() == extent().full_frame_roi()),
        "deflicker must request the complete frame for every sample"
    );
}

#[test]
fn deflicker_first_frame_reads_current_only_and_later_frames_read_exact_start() {
    let effect = deflicker_effect("levels");
    let program = prepare_program(
        std::slice::from_ref(&effect),
        TimelineTime::ZERO,
        TimelineTime::ONE,
    );
    let reference = reference_frame();
    let current = current_frame();
    let later = tt(3, 25);

    let first_request = temporal_request(
        TimelineTime::ZERO,
        1,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let first_execution = prepare_execution(&program, &first_request).expect("first execution");
    let schedule = first_execution.plan_gpu_execution().unwrap();
    assert_eq!(schedule.leaves().len(), 1);
    assert_eq!(schedule.steps().len(), 1);
    assert!(matches!(
        schedule.steps()[0].operation(),
        crate::TemporalGpuStepOperation::TemporalHold {
            input: crate::TemporalGpuValue::Source(time)
        } if time.is_zero()
    ));
    let first_grades = deflicker_nodes(first_execution.graph());
    assert_eq!(first_grades.len(), 1);
    assert_eq!(first_grades[0].1.reference_offset(), TimelineTime::ZERO);
    let (first_output, first_requests) = run_execution(
        &first_execution,
        FlickerProvider::new(extent(), [(TimelineTime::ZERO, reference.clone())]),
        64 * 1024,
    )
    .expect("first frame");
    assert_eq!(sorted_request_times(&first_requests), [TimelineTime::ZERO]);
    assert_full_frame_requests(&first_requests);
    assert_eq!(
        first_output.tile().pixels(),
        reference.as_slice(),
        "the first frame is a bit-identical identity"
    );

    let later_request = temporal_request(
        later,
        2,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let later_execution = prepare_execution(&program, &later_request).expect("later execution");
    let grades = deflicker_nodes(later_execution.graph());
    assert_eq!(grades.len(), 1);
    let grade = grades[0].1;
    assert_eq!(grade.reference_offset(), past_offset(later));
    assert_eq!(grade.history_span(), TimelineTime::ONE);
    let (later_output, later_requests) = run_execution(
        &later_execution,
        FlickerProvider::new(
            extent(),
            [
                (TimelineTime::ZERO, reference.clone()),
                (later, current.clone()),
            ],
        ),
        64 * 1024,
    )
    .expect("later frame");
    assert_eq!(
        sorted_request_times(&later_requests),
        [TimelineTime::ZERO, later],
        "later frames request exactly the owner start and the current time"
    );
    assert_eq!(
        later_requests.len(),
        2,
        "the start and current reads are deduplicated"
    );
    assert_full_frame_requests(&later_requests);
    let expected = direct_deflicker(&current, Some(&reference), &grade);
    assert_ne!(
        expected, current,
        "levels correction must change eligible pixels"
    );
    assert_eq!(later_output.tile().pixels(), expected.as_slice());
    assert_eq!(later_output.tile().pixels()[0], PROBE_LATER);
    assert_eq!(
        later_output.tile().pixels()[WIDTH * HEIGHT - 1],
        PROBE_LATER
    );
}

#[test]
fn deflicker_reference_is_the_owner_start_not_timeline_zero_and_trimming_changes_identity() {
    let effect = deflicker_effect("levels");
    let start = tt(10, 1);
    let now = start.checked_add(tt(2, 25)).expect("now");
    let reference = reference_frame();
    let current = current_frame();

    let program = prepare_program(std::slice::from_ref(&effect), start, TimelineTime::ONE);
    let request = temporal_request(
        now,
        3,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_execution(&program, &request).expect("nonzero owner start");
    let grade = deflicker_nodes(execution.graph())[0].1;
    assert_eq!(grade.reference_offset(), past_offset(tt(2, 25)));
    assert_eq!(grade.history_span(), TimelineTime::ONE);
    let (output, requests) = run_execution(
        &execution,
        FlickerProvider::new(
            extent(),
            [(start, reference.clone()), (now, current.clone())],
        ),
        64 * 1024,
    )
    .expect("nonzero owner start execution");
    assert_eq!(
        sorted_request_times(&requests),
        [start, now],
        "the reference is the owner's 10s start, never TimelineTime::ZERO"
    );
    assert_full_frame_requests(&requests);
    let expected = direct_deflicker(&current, Some(&reference), &grade);
    assert_eq!(output.tile().pixels(), expected.as_slice());

    // Trimming the owner start by one frame changes the exact reference
    // instant and therefore the temporal program / cache identity.
    let trimmed_start = start.checked_add(frame_step()).expect("trimmed start");
    let trimmed_program = prepare_program(
        std::slice::from_ref(&effect),
        trimmed_start,
        TimelineTime::ONE,
    );
    let trimmed_request = temporal_request(
        now,
        4,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let trimmed_execution =
        prepare_execution(&trimmed_program, &trimmed_request).expect("trimmed owner");
    let trimmed_grade = deflicker_nodes(trimmed_execution.graph())[0].1;
    assert_eq!(trimmed_grade.reference_offset(), past_offset(frame_step()));
    let trimmed_reference = anchored_frame([0.25; 3], [0.55; 3], [0.85; 3], PROBE);
    let (trimmed_output, trimmed_requests) = run_execution(
        &trimmed_execution,
        FlickerProvider::new(
            extent(),
            [
                (trimmed_start, trimmed_reference.clone()),
                (now, current.clone()),
            ],
        ),
        64 * 1024,
    )
    .expect("trimmed execution");
    assert_eq!(
        sorted_request_times(&trimmed_requests),
        [trimmed_start, now]
    );
    assert_ne!(output.cache_identity(), trimmed_output.cache_identity());
    let trimmed_expected = direct_deflicker(&current, Some(&trimmed_reference), &trimmed_grade);
    assert_eq!(trimmed_output.tile().pixels(), trimmed_expected.as_slice());
    assert_ne!(output.tile().pixels(), trimmed_output.tile().pixels());
}

#[test]
fn deflicker_reference_uses_the_upstream_keyframed_effect_at_start() {
    let prefix_start = TimelineTime::ZERO;
    let now = tt(2, 25);
    let mut prefix = EffectNode::with_defaults(EffectType::BrightnessContrast);
    let path = EffectType::BrightnessContrast.property_path("brightness");
    prefix
        .properties
        .set_keyframe(
            &path,
            Keyframe::linear(prefix_start, PropertyValue::Float(0.25)),
        )
        .expect("start brightness keyframe");
    prefix
        .properties
        .set_keyframe(&path, Keyframe::linear(now, PropertyValue::Float(0.75)))
        .expect("later brightness keyframe");
    let effect = deflicker_effect("levels");
    let program = prepare_program(&[prefix.clone(), effect], prefix_start, TimelineTime::ONE);
    let raw_start = reference_frame();
    let raw_now = current_frame();

    let prefix_program = prepare_program(
        std::slice::from_ref(&prefix),
        prefix_start,
        TimelineTime::ONE,
    );
    let upstream_at = |time: TimelineTime, raw: &[[f32; 4]]| -> Vec<[f32; 4]> {
        let graph = prefix_program.evaluate(time).expect("prefix graph");
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            crate::EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        );
        let view = EffectFloatFrameView::new(extent(), format, ImageSampling::UNIT_SQUARE, raw);
        apply_compiled_effect_graph_rgba_f32(view, &graph, 0)
            .expect("prefix frame")
            .pixels()
            .to_vec()
    };
    let upstream_start = upstream_at(prefix_start, &raw_start);
    let upstream_now = upstream_at(now, &raw_now);
    assert_ne!(
        upstream_start, raw_start,
        "keyframed prefix must change start pixels"
    );
    assert_ne!(
        upstream_now, raw_now,
        "keyframed prefix must change current pixels"
    );

    let request = temporal_request(
        now,
        5,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_execution(&program, &request).expect("prefixed execution");
    let schedule = execution.plan_gpu_execution().unwrap();
    let crate::TemporalGpuStepOperation::Deflicker {
        input: crate::TemporalGpuValue::Graph { context: current, .. },
        reference: crate::TemporalGpuValue::Graph { context: reference, .. },
        ..
    } = schedule.steps().last().unwrap().operation()
    else {
        panic!("both entering edges must include the upstream grade");
    };
    assert_eq!(schedule.contexts()[*current].time(), now);
    assert_eq!(schedule.contexts()[*reference].time(), prefix_start);
    assert_eq!(deflicker_nodes(execution.graph()).len(), 1);
    let grade = deflicker_nodes(execution.graph())[0].1;
    let (output, requests) = run_execution(
        &execution,
        FlickerProvider::new(
            extent(),
            [(prefix_start, raw_start.clone()), (now, raw_now.clone())],
        ),
        64 * 1024,
    )
    .expect("prefixed execution");
    assert_eq!(sorted_request_times(&requests), [prefix_start, now]);
    let expected = direct_deflicker(&upstream_now, Some(&upstream_start), &grade);
    assert_eq!(output.tile().pixels(), expected.as_slice());
    let raw_reference_output = direct_deflicker(&upstream_now, Some(&raw_start), &grade);
    assert_ne!(
        output.tile().pixels(),
        raw_reference_output.as_slice(),
        "the reference must be the upstream effect evaluated at start, not raw media"
    );
}

#[test]
fn deflicker_random_access_and_discontinuity_repeat_bit_identically() {
    let effect = deflicker_effect("levels");
    let program = prepare_program(
        std::slice::from_ref(&effect),
        TimelineTime::ZERO,
        TimelineTime::ONE,
    );
    let reference = reference_frame();
    let current = current_frame();
    let first = tt(1, 25);
    let later = tt(3, 25);

    struct Sample {
        pixels: Vec<[f32; 4]>,
        identity: Option<[u8; 32]>,
        times: Vec<TimelineTime>,
        grade: DeflickerGrade,
    }
    let run = |time: TimelineTime, continuity: EffectExecutionContinuity, generation: u64| {
        let request = EffectTemporalExecutionRequest::new(
            generation,
            continuity,
            time,
            extent(),
            ImageSampling::UNIT_SQUARE,
            extent().full_frame_roi(),
            ExecutionCancellationToken::new(),
        );
        let execution = prepare_execution(&program, &request).expect("random access execution");
        let grade = deflicker_nodes(execution.graph())[0].1;
        let (output, requests) = run_execution(
            &execution,
            FlickerProvider::new(
                extent(),
                [
                    (TimelineTime::ZERO, reference.clone()),
                    (first, current_frame()),
                    (later, current.clone()),
                ],
            ),
            64 * 1024,
        )
        .expect("random access run");
        Sample {
            pixels: output.tile().pixels().to_vec(),
            identity: output.cache_identity(),
            times: sorted_request_times(&requests),
            grade,
        }
    };
    let later_a = run(later, EffectExecutionContinuity::Discontinuous, 11);
    let first_b = run(first, EffectExecutionContinuity::Discontinuous, 11);
    let later_c = run(later, EffectExecutionContinuity::Discontinuous, 11);
    assert_eq!(
        later_a.pixels, later_c.pixels,
        "out-of-order repeats are bit-identical"
    );
    assert_eq!(
        later_a.identity, later_c.identity,
        "the same exact request has the same cache identity"
    );
    assert_eq!(later_a.times, [TimelineTime::ZERO, later]);
    assert_eq!(first_b.times, [TimelineTime::ZERO, first]);
    let later_expected = direct_deflicker(&current, Some(&reference), &later_a.grade);
    assert_eq!(later_a.pixels, later_expected);
    let first_expected = direct_deflicker(&current_frame(), Some(&reference), &first_b.grade);
    assert_eq!(first_b.pixels, first_expected);
    let continuous = run(later, EffectExecutionContinuity::Continuous, 12);
    assert_eq!(
        continuous.pixels, later_a.pixels,
        "continuity does not change the stateless pixels"
    );
}

#[test]
fn deflicker_working_set_needs_current_reference_and_output_and_reports_typed_budget() {
    let effect = deflicker_effect("levels");
    let program = prepare_program(
        std::slice::from_ref(&effect),
        TimelineTime::ZERO,
        TimelineTime::ONE,
    );
    let later = tt(2, 25);
    let reference = reference_frame();
    let current = current_frame();
    let request = temporal_request(
        later,
        7,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_execution(&program, &request).expect("budget execution");

    // Current frame + the exact reference frame + the output/assembly plane.
    let required = 3 * FRAME_BYTES;
    let (output, _) = run_execution(
        &execution,
        FlickerProvider::new(
            extent(),
            [
                (TimelineTime::ZERO, reference.clone()),
                (later, current.clone()),
            ],
        ),
        required,
    )
    .expect("exact budget succeeds");
    assert_eq!(output.provider_requests(), 2);
    assert_eq!(output.peak_working_bytes(), required);

    let error = run_execution(
        &execution,
        FlickerProvider::new(
            extent(),
            [(TimelineTime::ZERO, reference.clone()), (later, current)],
        ),
        required - 1,
    )
    .expect_err("one byte short must fail closed");
    match error {
        EffectTemporalExecutionError::WorkingSetBudgetExceeded { required_bytes, budget_bytes } => {
            assert_eq!(budget_bytes, required - 1);
            assert!(required_bytes > budget_bytes);
        }
        other => panic!("expected typed working-set failure, got {other:?}"),
    }
}

#[test]
fn deflicker_partial_output_roi_still_samples_full_frame_and_returns_requested_region() {
    let effect = deflicker_effect("levels");
    let program = prepare_program(
        std::slice::from_ref(&effect),
        TimelineTime::ZERO,
        TimelineTime::ONE,
    );
    let later = tt(2, 25);
    let reference = reference_frame();
    let current = current_frame();
    let roi = EffectPixelRoi::new(2, 1, 4, 3);
    let request = temporal_request(later, 8, roi, ExecutionCancellationToken::new());
    let execution = prepare_execution(&program, &request).expect("partial output execution");
    assert_eq!(execution.request().output_roi(), roi);
    assert!(matches!(
        execution.plan_gpu_execution(),
        Err(EffectTemporalGpuPlanBlocker::PartialRoi)
    ));
    let grade = deflicker_nodes(execution.graph())[0].1;
    let (output, requests) = run_execution(
        &execution,
        FlickerProvider::new(
            extent(),
            [
                (TimelineTime::ZERO, reference.clone()),
                (later, current.clone()),
            ],
        ),
        64 * 1024,
    )
    .expect("partial output execution");
    assert_eq!(output.tile().roi(), roi);
    assert_eq!(output.tile().pixels().len(), 4 * 3);
    assert_eq!(requests.len(), 2);
    assert_full_frame_requests(&requests);
    let expected = direct_deflicker(&current, Some(&reference), &grade);
    let mut expected_roi = Vec::new();
    for y in roi.y()..roi.y() + roi.height() {
        for x in roi.x()..roi.x() + roi.width() {
            expected_roi.push(expected[(y * WIDTH as u32 + x) as usize]);
        }
    }
    assert_eq!(output.tile().pixels(), expected_roi.as_slice());
}

#[test]
fn deflicker_device_schedule_uses_exact_reference_and_rejects_missing_input_or_cancellation() {
    let effect = deflicker_effect("levels");
    let program = prepare_program(
        std::slice::from_ref(&effect),
        TimelineTime::ZERO,
        TimelineTime::ONE,
    );
    let later = tt(2, 25);
    let current = current_frame();
    let request = temporal_request(
        later,
        9,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_execution(&program, &request).expect("frozen execution");
    let schedule = execution.plan_gpu_execution().unwrap();
    let (node_id, grade) = deflicker_nodes(execution.graph())[0];
    assert_eq!(schedule.leaves().len(), 2);
    assert_eq!(schedule.steps().len(), 1);
    assert!(matches!(
        schedule.steps()[0].value(),
        crate::TemporalGpuValue::Graph { node_id: id, .. } if id == node_id
    ));
    assert!(matches!(
        schedule.steps()[0].operation(),
        crate::TemporalGpuStepOperation::Deflicker {
            input: crate::TemporalGpuValue::Source(current),
            reference: crate::TemporalGpuValue::Source(start),
            grade: frozen,
        } if *current == later && start.is_zero() && *frozen == grade
    ));

    let cancellation = ExecutionCancellationToken::new();
    cancellation.cancel();
    let canceled = temporal_request(later, 10, extent().full_frame_roi(), cancellation);
    assert!(matches!(
        prepare_execution(&program, &canceled),
        Err(EffectTemporalExecutionError::Canceled)
    ));

    let missing_reference = run_execution(
        &execution,
        FlickerProvider::new(extent(), [(later, current.clone())]),
        64 * 1024,
    );
    assert!(matches!(
        missing_reference,
        Err(EffectTemporalExecutionError::Provider(
            EffectTemporalFrameProviderError::Unavailable { .. }
        ))
    ));
}

#[test]
fn stacked_deflickers_share_the_start_reference_through_nested_time_expansion() {
    let first = deflicker_effect("brightness");
    let second = deflicker_effect("levels");
    let program = prepare_program(&[first, second], TimelineTime::ZERO, TimelineTime::ONE);
    let later = tt(2, 25);
    let reference = reference_frame();
    let current = current_frame();
    let request = temporal_request(
        later,
        13,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_execution(&program, &request).expect("stacked execution");
    let grades = deflicker_nodes(execution.graph());
    assert_eq!(grades.len(), 2);
    assert!(grades.iter().all(|(_, grade)| grade.reference_offset() == past_offset(later)));
    let (output, requests) = run_execution(
        &execution,
        FlickerProvider::new(
            extent(),
            [
                (TimelineTime::ZERO, reference.clone()),
                (later, current.clone()),
            ],
        ),
        64 * 1024,
    )
    .expect("stacked execution");
    assert_eq!(sorted_request_times(&requests), [TimelineTime::ZERO, later]);
    assert_eq!(
        requests.len(),
        2,
        "nested Deflicker references deduplicate the source read"
    );
    let first_applied = direct_deflicker(&current, Some(&reference), &grades[0].1);
    let expected = direct_deflicker(&first_applied, Some(&reference), &grades[1].1);
    assert_eq!(output.tile().pixels(), expected.as_slice());
    assert_ne!(output.tile().pixels(), current.as_slice());
}
