//! RES-07 v2 integration: clean-room Simple Wire Removal authoring, hashing,
//! CPU/GPU Float32 spatial kernels and exact finite Frame Offset temporal reads.
//!
//! The legacy `WireRemoval` schema/kernel/hash/GPU pass is pinned as frozen:
//! nothing here renumbers or edits it.

use std::collections::{BTreeSet, HashMap};
use std::hash::Hasher;

use crate::{
    apply_compiled_effect_graph_rgba_f32, collect_temporal_frame_demands, effect_category_tree,
    effect_library_types, prepare_temporal_frame_execution, simple_wire_removal_frame_f32,
    simple_wire_removal_frame_offset_f32, EffectColorDomain, EffectExecutionContinuity,
    EffectExecutionModes, EffectExecutionSession, EffectExecutionSessionConfig,
    EffectFloatFrameView, EffectFrameContext, EffectFrameExtent, EffectGraphBuildError,
    EffectGraphNodeId, EffectGraphNodeKind, EffectNode, EffectNodeExt, EffectPixelRoi,
    EffectProjectGeometry, EffectRenderOp, EffectRoiPropagation, EffectTemporalExecutionError,
    EffectTemporalExecutionRequest, EffectTemporalFrameProvider, EffectTemporalFrameProviderError,
    EffectTemporalFrameRequest, EffectTemporalGpuPlanBlocker, EffectTemporalInputExtent,
    EffectTemporalSourceIdentity, EffectTemporalSpan, EffectType, EffectValueFormat,
    EffectWorkingPrecision, LutPreparationCache, PreparedEffectProgram,
    PreparedEffectTemporalExecution, SimpleWireRemovalGrade, SimpleWireRemovalStyle,
    SIMPLE_WIRE_REMOVAL_DEFAULT_FRAME_OFFSET, SIMPLE_WIRE_REMOVAL_DEFAULT_MIRROR_BLEND,
    SIMPLE_WIRE_REMOVAL_DEFAULT_POINT_A, SIMPLE_WIRE_REMOVAL_DEFAULT_POINT_B,
    SIMPLE_WIRE_REMOVAL_DEFAULT_SLOPE, SIMPLE_WIRE_REMOVAL_DEFAULT_THICKNESS,
    SIMPLE_WIRE_REMOVAL_MAX_COORDINATE, SIMPLE_WIRE_REMOVAL_MAX_FRAME_OFFSET,
    SIMPLE_WIRE_REMOVAL_MAX_THICKNESS,
};
use mondrian_core::{
    automation::{Keyframe, PropertyValue, PropertyValueType},
    ColorFrameAlpha, ExecutionCancellationToken, ImageSampling, ParameterUnit, Rational,
    SampleAspectRatio, TimelineTime, TimelineTimeRange, WorkingColorSpace,
};

const WS: WorkingColorSpace = WorkingColorSpace::LinearRec709;
const WIDTH: usize = 9;
const HEIGHT: usize = 5;
const FRAME_BYTES: usize = WIDTH * HEIGHT * std::mem::size_of::<[f32; 4]>();
const FPS_25: Rational = Rational::FPS_25;
/// Horizontal authored line at row 2 with T=4 and Slope=.5: rows 1..=3 are at
/// full weight (`w=1`), rows 0 and 4 are on the exact boundary (`w=0`), the
/// rest are outside the slab.
const LINE_A: [f32; 2] = [0.0, 2.0];
const LINE_B: [f32; 2] = [8.0, 2.0];
const BAND_ROWS: [usize; 3] = [1, 2, 3];
const OUTSIDE_ROWS: [usize; 2] = [0, 4];

fn tt(n: i64, d: i64) -> TimelineTime {
    TimelineTime::new(n, d).expect("timeline time")
}

fn frame_time(fps: Rational, frame: i64) -> TimelineTime {
    TimelineTime::new(frame * fps.den, fps.num).expect("exact frame time")
}

fn extent() -> EffectFrameExtent {
    EffectFrameExtent::new(WIDTH as u32, HEIGHT as u32)
}

fn property_id(name: &str) -> mondrian_core::ParameterId {
    EffectType::SimpleWireRemoval
        .parameter_id(name)
        .expect("simple wire removal parameter id")
}

fn frame_context_with(
    fps: Rational,
    start: TimelineTime,
    duration: TimelineTime,
) -> EffectFrameContext {
    EffectFrameContext::new(
        fps,
        EffectProjectGeometry::new(WIDTH as u32, HEIGHT as u32, SampleAspectRatio::SQUARE)
            .expect("simple wire removal geometry"),
        TimelineTimeRange::new(start, duration).expect("simple wire removal range"),
    )
    .expect("simple wire removal frame context")
}

fn prepare_program_with_fps(
    effects: &[EffectNode],
    fps: Rational,
    start: TimelineTime,
    duration: TimelineTime,
) -> PreparedEffectProgram {
    PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        effects,
        &[],
        &[],
        &[],
        WS,
        frame_context_with(fps, start, duration),
        &LutPreparationCache::uncached(),
    )
    .expect("prepare simple wire removal program")
}

fn prepare_program(
    effects: &[EffectNode],
    start: TimelineTime,
    duration: TimelineTime,
) -> PreparedEffectProgram {
    prepare_program_with_fps(effects, FPS_25, start, duration)
}

fn wire_effect(values: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::SimpleWireRemoval);
    for (name, value) in values {
        effect
            .set_static_value_by_parameter(&property_id(name), value.clone())
            .expect("author simple wire removal control");
    }
    effect
}

fn float(value: f32) -> PropertyValue {
    PropertyValue::Float(value)
}

fn style(key: &str) -> PropertyValue {
    PropertyValue::Enum(key.to_owned())
}

fn band_effect(remove_style: &str) -> EffectNode {
    wire_effect(&[
        ("point_a_x", float(LINE_A[0])),
        ("point_a_y", float(LINE_A[1])),
        ("point_b_x", float(LINE_B[0])),
        ("point_b_y", float(LINE_B[1])),
        ("removal_style", style(remove_style)),
        ("thickness", float(4.0)),
        ("slope", float(0.5)),
        ("mirror_blend", float(0.75)),
    ])
}

fn frame_offset_effect(offset: f32) -> EffectNode {
    let mut effect = band_effect("frame_offset");
    effect
        .set_static_value_by_parameter(&property_id("frame_offset"), float(offset))
        .expect("author frame offset");
    effect
}

fn wire_nodes(
    graph: &crate::CompiledEffectGraph,
) -> Vec<(
    EffectGraphNodeId,
    SimpleWireRemovalGrade,
    Option<TimelineTime>,
)> {
    graph
        .graph()
        .nodes
        .iter()
        .filter_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::SimpleWireRemoval { grade, frame_shift },
                ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::SimpleWireRemoval { grade, frame_shift },
                ..
            } => Some((node.id, *grade, *frame_shift)),
            _ => None,
        })
        .collect()
}

fn legacy_wire_node(
    graph: &crate::CompiledEffectGraph,
) -> (EffectGraphNodeId, crate::WireRemovalGrade) {
    graph
        .graph()
        .nodes
        .iter()
        .find_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::WireRemoval { grade }, ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::WireRemoval { grade }, ..
            } => Some((node.id, *grade)),
            _ => None,
        })
        .expect("legacy wire removal op")
}

fn op_hash(op: &EffectRenderOp) -> u64 {
    use std::hash::Hash;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    op.hash_signature(&mut hasher);
    op.estimated_cost().hash(&mut hasher);
    hasher.finish()
}

/// Hasher that records every byte written by `Hash` / `Hasher` defaults, so a
/// stable leading tag can be asserted without pinning a DefaultHasher value.
#[derive(Default)]
struct RecordingHasher {
    bytes: Vec<u8>,
}

impl Hasher for RecordingHasher {
    fn finish(&self) -> u64 {
        0
    }

    fn write(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }
}

fn hash_tag(op: &EffectRenderOp) -> u8 {
    let mut hasher = RecordingHasher::default();
    op.hash_signature(&mut hasher);
    *hasher.bytes.first().expect("hash tag byte")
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

fn labelled_frame(label: f32) -> Vec<[f32; 4]> {
    let mut frame = vec![[0.0_f32; 4]; WIDTH * HEIGHT];
    for row in 0..HEIGHT {
        for column in 0..WIDTH {
            frame[row * WIDTH + column] = [
                label,
                row as f32 / 10.0,
                column as f32 / 100.0 + 0.25,
                0.5 + row as f32 / 10.0,
            ];
        }
    }
    frame
}

fn view_format() -> EffectValueFormat {
    EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    )
}

fn execute_compiled(compiled: &crate::CompiledEffectGraph, pixels: &[[f32; 4]]) -> Vec<[f32; 4]> {
    let view =
        EffectFloatFrameView::new(extent(), view_format(), ImageSampling::UNIT_SQUARE, pixels);
    apply_compiled_effect_graph_rgba_f32(view, compiled, 0)
        .expect("execute compiled graph")
        .pixels()
        .to_vec()
}

fn direct_spatial(original: &[[f32; 4]], grade: SimpleWireRemovalGrade) -> Vec<[f32; 4]> {
    let mut pixels = original.to_vec();
    assert!(simple_wire_removal_frame_f32(
        &mut pixels,
        WIDTH,
        HEIGHT,
        grade
    ));
    pixels
}

fn direct_frame_offset(
    current: &[[f32; 4]],
    neighbor: &[[f32; 4]],
    grade: &SimpleWireRemovalGrade,
) -> Vec<[f32; 4]> {
    let mut pixels = current.to_vec();
    assert!(simple_wire_removal_frame_offset_f32(
        &mut pixels,
        neighbor,
        WIDTH,
        HEIGHT,
        grade
    ));
    pixels
}

fn evaluate_prefix(
    program: &PreparedEffectProgram,
    time: TimelineTime,
    raw: &[[f32; 4]],
) -> Vec<[f32; 4]> {
    let graph = program.evaluate(time).expect("prefix graph");
    let view = EffectFloatFrameView::new(extent(), view_format(), ImageSampling::UNIT_SQUARE, raw);
    apply_compiled_effect_graph_rgba_f32(view, &graph, 0)
        .expect("prefix apply")
        .pixels()
        .to_vec()
}

// ---------------------------------------------------------------------------
// Schema, registration, localization contract and legacy freeze
// ---------------------------------------------------------------------------

#[test]
fn res07_v2_schema_defaults_ranges_units_animation_and_serialization() {
    let effect = EffectNode::with_defaults(EffectType::SimpleWireRemoval);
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
    assert_eq!(properties.len(), 9);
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
    assert_eq!(
        actual_names,
        [
            "point_a_x",
            "point_a_y",
            "point_b_x",
            "point_b_y",
            "removal_style",
            "thickness",
            "slope",
            "mirror_blend",
            "frame_offset",
        ]
    );

    for (name, label, default) in [
        ("point_a_x", "起点 A X", 128.0),
        ("point_a_y", "起点 A Y", 192.0),
        ("point_b_x", "终点 B X", 128.0),
        ("point_b_y", "终点 B Y", 64.0),
    ] {
        let descriptor = &properties[name];
        let schema = &descriptor.schema;
        assert_eq!(descriptor.display_name, label);
        assert_eq!(schema.value_type, PropertyValueType::Float);
        assert_eq!(schema.default_value, PropertyValue::Float(default));
        assert!(schema.is_animatable, "{name} must be animatable");
        assert_eq!(schema.unit, ParameterUnit::Pixels);
        assert!(schema.enum_options.is_empty());
        let numeric = schema.numeric.as_ref().expect("bounded point range");
        assert_eq!(numeric.len(), 1);
        assert_eq!(
            numeric[0].hard_range.min,
            -f64::from(SIMPLE_WIRE_REMOVAL_MAX_COORDINATE)
        );
        assert_eq!(
            numeric[0].hard_range.max,
            f64::from(SIMPLE_WIRE_REMOVAL_MAX_COORDINATE)
        );
        assert_eq!(numeric[0].step, Some(1.0));
    }

    let removal_style = &properties["removal_style"];
    assert_eq!(removal_style.display_name, "移除样式");
    let schema = &removal_style.schema;
    assert_eq!(schema.value_type, PropertyValueType::Enum);
    assert_eq!(
        schema.default_value,
        PropertyValue::Enum("displace".to_owned())
    );
    assert!(!schema.is_animatable, "Removal Style is a static menu");
    assert_eq!(schema.unit, ParameterUnit::Unitless);
    let options: Vec<_> = schema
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
                "fade",
                "渐隐",
                "mondrian.effect.simple_wire_removal.removal_style.fade"
            ),
            (
                "frame_offset",
                "帧偏移",
                "mondrian.effect.simple_wire_removal.removal_style.frame_offset"
            ),
            (
                "displace",
                "置换",
                "mondrian.effect.simple_wire_removal.removal_style.displace"
            ),
            (
                "displace_horizontal",
                "水平置换",
                "mondrian.effect.simple_wire_removal.removal_style.displace_horizontal"
            ),
        ]
    );

    for (name, label, default, minimum, maximum, step, unit) in [
        (
            "thickness",
            "厚度",
            2.0,
            0.0,
            100.0,
            Some(1.0),
            ParameterUnit::Pixels,
        ),
        (
            "slope",
            "斜率",
            0.5,
            0.0,
            1.0,
            Some(0.01),
            ParameterUnit::Unitless,
        ),
        (
            "mirror_blend",
            "镜像混合（仅置换类）",
            0.25,
            0.0,
            1.0,
            Some(0.01),
            ParameterUnit::Normalized,
        ),
        (
            "frame_offset",
            "帧偏移（仅帧偏移样式）",
            5.0,
            -120.0,
            120.0,
            Some(1.0),
            ParameterUnit::Unitless,
        ),
    ] {
        let descriptor = &properties[name];
        let schema = &descriptor.schema;
        assert_eq!(descriptor.display_name, label, "{name}");
        assert_eq!(schema.value_type, PropertyValueType::Float, "{name}");
        assert_eq!(
            schema.default_value,
            PropertyValue::Float(default),
            "{name}"
        );
        assert!(schema.is_animatable, "{name} must be animatable");
        assert_eq!(schema.unit, unit, "{name}");
        assert!(schema.enum_options.is_empty(), "{name}");
        let numeric = schema.numeric.as_ref().expect("bounded scalar range");
        assert_eq!(numeric.len(), 1, "{name}");
        assert_eq!(numeric[0].hard_range.min, minimum, "{name}");
        assert_eq!(numeric[0].hard_range.max, maximum, "{name}");
        assert_eq!(numeric[0].step, step, "{name}");
    }
    for name in properties.keys() {
        assert_eq!(
            properties[name].ui_metadata.group_name.as_deref(),
            Some("简易祛线"),
            "{name}"
        );
    }
    assert_eq!(SIMPLE_WIRE_REMOVAL_DEFAULT_POINT_A, [128.0, 192.0]);
    assert_eq!(SIMPLE_WIRE_REMOVAL_DEFAULT_POINT_B, [128.0, 64.0]);
    assert_eq!(SIMPLE_WIRE_REMOVAL_DEFAULT_THICKNESS, 2.0);
    assert_eq!(SIMPLE_WIRE_REMOVAL_DEFAULT_SLOPE, 0.5);
    assert_eq!(SIMPLE_WIRE_REMOVAL_DEFAULT_MIRROR_BLEND, 0.25);
    assert_eq!(SIMPLE_WIRE_REMOVAL_DEFAULT_FRAME_OFFSET, 5.0);
    assert_eq!(SIMPLE_WIRE_REMOVAL_MAX_THICKNESS, 100.0);
    assert_eq!(SIMPLE_WIRE_REMOVAL_MAX_FRAME_OFFSET, 120);

    // New default is Displace (menu 3); old RemovalStyle::from_menu(3) stays Both.
    assert_eq!(
        SimpleWireRemovalStyle::from_menu(3),
        Some(SimpleWireRemovalStyle::Displace)
    );
    assert_eq!(
        crate::RemovalStyle::from_menu(3),
        Some(crate::RemovalStyle::Both)
    );

    // Reject malformed authored values at the authoring boundary.
    for (name, value, needle) in [
        (
            "point_a_x",
            float(SIMPLE_WIRE_REMOVAL_MAX_COORDINATE + 1.0),
            "point_a_x",
        ),
        ("point_b_y", float(f32::NAN), "point_b_y"),
        (
            "thickness",
            float(SIMPLE_WIRE_REMOVAL_MAX_THICKNESS + 0.5),
            "thickness",
        ),
        ("slope", float(1.01), "slope"),
        ("mirror_blend", float(-0.01), "mirror_blend"),
        ("frame_offset", float(120.5), "frame_offset"),
        ("removal_style", style("left"), "removal_style"),
    ] {
        let mut tampered = EffectNode::with_defaults(EffectType::SimpleWireRemoval);
        let rejected = tampered
            .set_static_value_by_parameter(&property_id(name), value)
            .expect_err("invalid authored value must fail closed");
        assert!(
            format!("{rejected:?}").contains(needle),
            "{name}: {rejected:?}"
        );
    }

    // Authored state survives project serialization.
    let authored = wire_effect(&[
        ("point_a_x", float(4.0)),
        ("point_a_y", float(5.0)),
        ("point_b_x", float(6.0)),
        ("point_b_y", float(7.0)),
        ("removal_style", style("fade")),
        ("thickness", float(7.5)),
        ("slope", float(0.25)),
        ("mirror_blend", float(0.6)),
        ("frame_offset", float(-12.0)),
    ]);
    let json = serde_json::to_string(&authored).expect("serialize effect");
    let restored: EffectNode = serde_json::from_str(&json).expect("deserialize effect");
    assert_eq!(restored, authored);
}

#[test]
fn res07_v2_grid_is_persistent_and_literal_projects_keep_their_coordinates_and_fingerprint() {
    let geometry = EffectProjectGeometry::new(1920, 1080, SampleAspectRatio::SQUARE).unwrap();
    let kind = EffectType::SimpleWireRemoval;
    let mut node =
        crate::instantiate_effect_node_with_project_geometry(kind.clone(), geometry).unwrap();
    let compile = |node: &EffectNode, time| {
        PreparedEffectProgram::prepare(std::slice::from_ref(node), &[], WS)
            .unwrap()
            .evaluate(time)
            .unwrap()
    };
    let at_zero = compile(&node, TimelineTime::ZERO);
    let (_, initial, _) = wire_nodes(&at_zero)[0];
    assert_eq!(initial.point_a(), [960., 810.]);
    assert_eq!(initial.point_b(), [960., 270.]);
    assert_eq!(initial.thickness(), 2.);
    for endpoint in ["point_a_x", "point_b_x"] {
        let path = kind.property_path(endpoint);
        for (time, value) in [(TimelineTime::ZERO, 960.), (TimelineTime::ONE, 980.)] {
            node.properties
                .set_keyframe(&path, Keyframe::linear(time, float(value)))
                .unwrap();
        }
    }
    let round_trip = |n: &EffectNode| {
        serde_json::from_str::<EffectNode>(&serde_json::to_string(n).unwrap()).unwrap()
    };
    let authored = round_trip(&node);
    let bound = compile(&authored, tt(1, 2));
    let (_, grade, _) = wire_nodes(&bound)[0];
    assert_eq!(grade.point_a(), [970., 810.]);
    let mut literal = node;
    literal.params = serde_json::json!({});
    let old = compile(&round_trip(&literal), tt(1, 2));
    let (_, legacy, _) = wire_nodes(&old)[0];
    let reference = SimpleWireRemovalGrade::new(
        [970., 810.],
        [970., 270.],
        SimpleWireRemovalStyle::Displace,
        2.,
        0.5,
        0.25,
        5,
    )
    .unwrap();
    assert_eq!(legacy, reference);
    assert_eq!(
        legacy.semantic_fingerprint(None),
        reference.semantic_fingerprint(None)
    );
    assert_ne!(
        grade.semantic_fingerprint(None),
        legacy.semantic_fingerprint(None)
    );
    assert_ne!(bound.semantic_fingerprint(), old.semantic_fingerprint());
    assert_eq!(grade.gpu_words(1920, 1080), legacy.gpu_words(1920, 1080));
    assert_ne!(grade.gpu_words(960, 540), legacy.gpu_words(960, 540));
    let mut changed = authored;
    changed.params["simple_wire_removal_reference_grid_v1"] = serde_json::json!([3840, 2160]);
    assert_ne!(
        compile(&changed, tt(1, 2)).semantic_fingerprint(),
        bound.semantic_fingerprint()
    );
}

#[test]
fn res07_v2_grid_invalid_dimensions_fail_even_when_geometry_is_inert() {
    for (grid, reason) in [
        (serde_json::json!([0, 1080]), "non-empty reference grid"),
        (serde_json::json!([1920, 0]), "non-empty reference grid"),
        (serde_json::json!([-1, 1]), "invalid reference grid"),
        (serde_json::json!([1920]), "invalid reference grid"),
        (serde_json::Value::Null, "invalid reference grid"),
    ] {
        let mut node = wire_effect(&[("thickness", float(0.))]);
        node.params["simple_wire_removal_reference_grid_v1"] = grid;
        let error = PreparedEffectProgram::prepare(&[node], &[], WS)
            .expect_err("a static grid must be validated before evaluating frames");
        assert_invalid_author(&error, reason);
    }
}

#[test]
fn res07_v2_registration_counts_category_and_legacy_are_consistent() {
    assert_eq!(
        EffectType::SimpleWireRemoval.key(),
        "builtin.simple_wire_removal"
    );
    assert_eq!(
        EffectType::from_key("builtin.simple_wire_removal"),
        EffectType::SimpleWireRemoval
    );
    assert_eq!(EffectType::SimpleWireRemoval.display_name(), "简易祛线");
    assert_eq!(
        EffectType::SimpleWireRemoval.property_namespace(),
        "simple_wire_removal"
    );
    assert_eq!(EffectType::SimpleWireRemoval.category_path(), ["抠像"]);
    assert_eq!(EffectType::WireRemoval.key(), "builtin.wire_removal");
    assert_eq!(EffectType::WireRemoval.display_name(), "祛线");
    assert_eq!(EffectType::WireRemoval.category_path(), ["修复"]);

    let builtins = effect_library_types()
        .into_iter()
        .filter(|effect_type| effect_type.key().starts_with("builtin."))
        .map(|effect_type| effect_type.key())
        .collect::<BTreeSet<_>>();
    assert_eq!(builtins.len(), crate::EXPECTED_BUILTIN_COUNT);
    assert!(builtins.contains("builtin.simple_wire_removal"));
    assert!(builtins.contains("builtin.wire_removal"));

    let keying = effect_category_tree()
        .into_iter()
        .find(|node| node.name == "抠像")
        .expect("抠像 category root");
    assert!(keying.effects.contains(&EffectType::SimpleWireRemoval));
    assert!(keying.effects.contains(&EffectType::Qualifier));
    let repair = effect_category_tree()
        .into_iter()
        .find(|node| node.name == "修复")
        .expect("修复 category root");
    assert!(repair.effects.contains(&EffectType::WireRemoval));
    assert!(!repair.effects.contains(&EffectType::SimpleWireRemoval));
}

#[test]
fn res07_v2_legacy_wire_removal_schema_kernel_hash_and_gpu_admission_stay_frozen() {
    // Old schema and menu: nine controls, default style "both"; menu 3 = Both.
    let legacy = EffectNode::with_defaults(EffectType::WireRemoval);
    assert_eq!(legacy.properties.iter().count(), 9);
    let old_style = legacy
        .properties
        .iter()
        .find(|(_, property)| {
            property.descriptor.schema.parameter_id
                == property_of(EffectType::WireRemoval, "removal_style")
        })
        .expect("legacy removal_style")
        .1
        .descriptor
        .clone();
    assert_eq!(
        old_style.schema.default_value,
        PropertyValue::Enum("both".to_owned())
    );
    assert_eq!(
        old_style
            .schema
            .enum_options
            .iter()
            .map(|option| option.key.as_str())
            .collect::<Vec<_>>(),
        ["left", "right", "both", "cross"]
    );
    assert_eq!(
        crate::RemovalStyle::from_menu(3),
        Some(crate::RemovalStyle::Both)
    );
    for (menu, old) in [
        (1_i64, crate::RemovalStyle::Left),
        (2, crate::RemovalStyle::Right),
        (3, crate::RemovalStyle::Both),
        (4, crate::RemovalStyle::Cross),
    ] {
        assert_eq!(crate::RemovalStyle::from_menu(menu), Some(old));
        assert_eq!(old.as_menu(), menu);
    }

    // Old default compile still emits EffectRenderOp::WireRemoval with Both.
    let program = PreparedEffectProgram::prepare(&[legacy], &[], WS).expect("legacy program");
    let graph = program.evaluate(tt(0, 1)).expect("legacy graph");
    let (legacy_node_id, legacy_grade) = legacy_wire_node(&graph);
    assert_eq!(legacy_grade.style(), crate::RemovalStyle::Both);
    assert_eq!(legacy_grade.frame_offset(), 5);
    let legacy_op = EffectRenderOp::WireRemoval { grade: legacy_grade };
    assert_eq!(
        hash_tag(&legacy_op),
        86,
        "legacy WireRemoval hash tag is frozen at 86"
    );
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&legacy_op),
        87,
        "legacy WireRemoval shape tag is frozen at 87"
    );
    assert_eq!(legacy_op.estimated_cost(), 4);
    // The literal legacy hash payload: tag 86 followed by the eight packed
    // control floats (position A x/y, position B x/y, thickness, slope,
    // mirror blend, style as f32). Bytes and order are unchanged.
    let mut recording = RecordingHasher::default();
    legacy_op.hash_signature(&mut recording);
    let mut expected = vec![86_u8];
    for value in [128.0_f32, 192.0, 128.0, 64.0, 2.0, 0.5, 0.25, 2.0] {
        expected.extend_from_slice(&value.to_bits().to_le_bytes());
    }
    assert_eq!(
        recording.bytes, expected,
        "legacy op hash payload is byte-identical"
    );
    assert_eq!(
        crate::graph::render_op_requirements(&legacy_op).execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
        "legacy WireRemoval keeps CPU+GPU admission"
    );
    assert!(
        crate::gpu_pipeline::spatial_pass_for(&legacy_op).is_some(),
        "legacy WireRemoval keeps its GPU spatial pass"
    );
    assert_eq!(
        graph.node_execution_modes(legacy_node_id),
        Some(EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32))
    );

    // Old kernel pixels: 9x9 frame, rows 0..4 red, rows 5..8 blue, horizontal
    // line at row 4 with the old Both style averages one tap from each side.
    let mut old_pixels = vec![[1.0_f32, 0.0, 0.0, 1.0]; 9 * 9];
    for row in 5..9 {
        for column in 0..9 {
            old_pixels[row * 9 + column] = [0.0_f32, 0.0, 1.0, 1.0];
        }
    }
    let old_grade = crate::WireRemovalGrade::new(
        [0.0, 4.0],
        [10.0, 4.0],
        crate::RemovalStyle::Both,
        2.0,
        0.5,
        0.0,
        0,
    )
    .expect("legacy grade");
    let original_old = old_pixels.clone();
    assert!(crate::wire_removal_frame_f32(
        &mut old_pixels,
        9,
        9,
        old_grade
    ));
    for row in 3..=5 {
        for column in 0..9 {
            assert_eq!(old_pixels[row * 9 + column], [0.5, 0.0, 0.5, 1.0]);
        }
    }
    assert_eq!(old_pixels[0], original_old[0]);
    assert_eq!(old_pixels[8 * 9], original_old[8 * 9]);

    // The new default is not the legacy Both operation and uses tag/shape 192.
    let new_program = PreparedEffectProgram::prepare(
        &[EffectNode::with_defaults(EffectType::SimpleWireRemoval)],
        &[],
        WS,
    )
    .expect("new default program");
    let new_graph = new_program.evaluate(tt(0, 1)).expect("new default graph");
    let (_, new_grade, new_shift) = wire_nodes(&new_graph)[0];
    assert_eq!(new_grade.style(), SimpleWireRemovalStyle::Displace);
    assert_eq!(new_shift, None);
    let new_op = EffectRenderOp::SimpleWireRemoval { grade: new_grade, frame_shift: None };
    assert_eq!(hash_tag(&new_op), 192);
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&new_op),
        192
    );
    assert_ne!(op_hash(&new_op), op_hash(&legacy_op));
    assert!(
        matches!(crate::gpu_pipeline::spatial_pass_for(&new_op),Some(crate::EffectGpuSpatialPass::SimpleWireRemoval{grade}) if grade==new_grade)
    );
}

fn property_of(effect_type: EffectType, name: &str) -> mondrian_core::ParameterId {
    effect_type.parameter_id(name).expect("builtin parameter id")
}

// ---------------------------------------------------------------------------
// Spatial graph, op hashing, dispatcher and pixel integration
// ---------------------------------------------------------------------------

#[test]
fn res07_v2_default_displace_admits_float32_shape_192_hash_192_and_cost_6() {
    let effect = EffectNode::with_defaults(EffectType::SimpleWireRemoval);
    let program = PreparedEffectProgram::prepare(std::slice::from_ref(&effect), &[], WS)
        .expect("spatial defaults need no frame context");
    let graph = program.evaluate(tt(0, 1)).expect("default graph");
    let nodes = wire_nodes(&graph);
    assert_eq!(nodes.len(), 1);
    let (node_id, grade, frame_shift) = nodes[0];
    assert_eq!(grade.point_a(), SIMPLE_WIRE_REMOVAL_DEFAULT_POINT_A);
    assert_eq!(grade.point_b(), SIMPLE_WIRE_REMOVAL_DEFAULT_POINT_B);
    assert_eq!(grade.style(), SimpleWireRemovalStyle::Displace);
    assert_eq!(grade.thickness(), SIMPLE_WIRE_REMOVAL_DEFAULT_THICKNESS);
    assert_eq!(grade.slope(), SIMPLE_WIRE_REMOVAL_DEFAULT_SLOPE);
    assert_eq!(
        grade.mirror_blend(),
        SIMPLE_WIRE_REMOVAL_DEFAULT_MIRROR_BLEND
    );
    assert_eq!(grade.frame_offset(), 5);
    assert_eq!(
        frame_shift, None,
        "spatial styles operate on the current frame only"
    );
    assert!(!graph.requires_primary_temporal_execution());
    assert_eq!(
        graph.primary_temporal_input_extent().expect("primary extent"),
        EffectTemporalInputExtent::CURRENT_FRAME
    );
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
    let op = EffectRenderOp::SimpleWireRemoval { grade, frame_shift };
    assert_eq!(hash_tag(&op), 192, "new op hash tag is 192");
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        192
    );
    assert_eq!(op.estimated_cost(), 6);
    let debug = format!("{op:?}");
    assert!(debug.contains("SimpleWireRemoval"), "{debug}");
    assert!(debug.contains("grade"), "{debug}");
    assert!(debug.contains("frame_shift"), "{debug}");
    let pass = crate::gpu_pipeline::spatial_pass_for(&op).unwrap();
    assert_eq!(pass.name(), "simple_wire_removal");
    assert_eq!(pass.auxiliary_slot(), None);
    assert_eq!((pass.horizontal_halo(), pass.vertical_halo()), (3, 0));
    assert!(crate::compiled_effect_graph_supports_rgba_f32(&graph));
    let requirements = crate::graph::render_op_requirements(&op);
    assert_eq!(
        requirements.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
    assert_eq!(
        requirements.temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert_eq!(
        requirements.roi_from_effect_input,
        EffectRoiPropagation::FullFrame
    );
    assert_eq!(
        requirements.determinism,
        crate::EffectDeterminism::Deterministic
    );
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 1);
    assert_eq!(
        crate::adjustment::render_op_tile_scratch_bytes(&op, WIDTH as u32, HEIGHT as u32),
        0
    );

    // Changing the active Mirror Blend changes the op hash, and changing the
    // inert authored Frame Offset integer does not.
    let mut blend = effect.clone();
    blend
        .set_static_value_by_parameter(&property_id("mirror_blend"), float(0.6))
        .expect("mirror blend");
    let blend_graph = PreparedEffectProgram::prepare(&[blend], &[], WS)
        .expect("blend program")
        .evaluate(tt(0, 1))
        .expect("blend graph");
    let (_, blend_grade, blend_shift) = wire_nodes(&blend_graph)[0];
    assert_ne!(
        op_hash(&op),
        op_hash(&EffectRenderOp::SimpleWireRemoval {
            grade: blend_grade,
            frame_shift: blend_shift
        })
    );
    let mut inert = effect;
    inert
        .set_static_value_by_parameter(&property_id("frame_offset"), float(-99.0))
        .expect("inert frame offset");
    let inert_graph = PreparedEffectProgram::prepare(&[inert], &[], WS)
        .expect("inert program")
        .evaluate(tt(0, 1))
        .expect("inert graph");
    let (_, inert_grade, inert_shift) = wire_nodes(&inert_graph)[0];
    assert_eq!(
        op_hash(&op),
        op_hash(&EffectRenderOp::SimpleWireRemoval {
            grade: inert_grade,
            frame_shift: inert_shift
        }),
        "Frame Offset is inert for Displace"
    );
    assert_eq!(inert_grade.frame_offset(), -99);
}

#[test]
fn res07_v2_spatial_styles_admit_gpu_and_match_direct_kernels() {
    let original = labelled_frame(0.4);
    for style in ["fade", "displace", "displace_horizontal"] {
        let effect = band_effect(style);
        let program = PreparedEffectProgram::prepare(std::slice::from_ref(&effect), &[], WS)
            .expect("spatial program");
        let graph = program.evaluate(tt(0, 1)).expect("spatial graph");
        let nodes = wire_nodes(&graph);
        assert_eq!(nodes.len(), 1, "{style}");
        let (node_id, grade, frame_shift) = nodes[0];
        assert_eq!(frame_shift, None);
        assert_eq!(grade.style().as_key(), style);
        assert_eq!(
            graph.node_execution_modes(node_id),
            Some(EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32))
        );
        assert!(!graph.requires_primary_temporal_execution());
        assert_eq!(
            graph.primary_temporal_input_extent().expect("extent"),
            EffectTemporalInputExtent::CURRENT_FRAME
        );
        let op = EffectRenderOp::SimpleWireRemoval { grade, frame_shift };
        let pass = crate::gpu_pipeline::spatial_pass_for(&op).expect("spatial lowering");
        assert!(matches!(pass,crate::EffectGpuSpatialPass::SimpleWireRemoval{grade:g} if g==grade));
        assert_eq!(pass.auxiliary_slot(), None);
        assert!(crate::lower_effect_graph_to_gpu_pipeline(&graph).is_ok());
        assert_eq!(hash_tag(&op), 192, "{style}");

        let expected = direct_spatial(&original, grade);
        let actual = execute_compiled(&graph, &original);
        assert_eq!(
            actual, expected,
            "{style}: compiled path must match the direct kernel"
        );
        for row in OUTSIDE_ROWS {
            for column in 0..WIDTH {
                assert_eq!(
                    actual[row * WIDTH + column],
                    original[row * WIDTH + column],
                    "{style}: outside pixel {row},{column}"
                );
            }
        }
        if style == "fade" {
            for row in BAND_ROWS {
                for column in 0..WIDTH {
                    assert_eq!(actual[row * WIDTH + column], [0.0; 4], "{style} w=1");
                }
            }
        } else {
            for row in BAND_ROWS {
                for column in 0..WIDTH {
                    assert_ne!(
                        actual[row * WIDTH + column],
                        original[row * WIDTH + column],
                        "{style}: band pixel {row},{column}"
                    );
                }
            }
        }

        // The direct Float32 adjustment dispatcher accepts spatial styles.
        let mut working = original.clone();
        assert!(crate::adjustment::apply_render_op_f32(
            &mut working,
            WIDTH as u32,
            HEIGHT as u32,
            &op,
            0
        ));
        assert_eq!(working, expected, "{style}: adjustment dispatcher");

        // The 8-bit dispatcher explicitly refuses the new Float32-only op.
        let mut bytes = vec![0_u8; WIDTH * HEIGHT * 4];
        let error =
            crate::adjustment::apply_render_op(&mut bytes, WIDTH as u32, HEIGHT as u32, &op, 0)
                .expect_err("u8 path must refuse simple wire removal");
        match error {
            crate::EffectExecutionError::InvalidRenderParameter { op: name, parameter } => {
                assert_eq!(name, "simple_wire_removal", "{style}");
                assert_eq!(parameter, "requires_float32", "{style}");
            }
            other => panic!("unexpected u8 error: {other:?}"),
        }
        assert!(
            bytes.iter().all(|byte| *byte == 0),
            "{style}: u8 raster untouched"
        );
    }
}

#[test]
fn res07_v2_scratch_accounting_and_single_frame_temporal_refusal() {
    for (style, scratch) in [
        (SimpleWireRemovalStyle::Fade, 0),
        (SimpleWireRemovalStyle::FrameOffset, 0),
        (SimpleWireRemovalStyle::Displace, 1),
        (SimpleWireRemovalStyle::DisplaceHorizontal, 1),
    ] {
        let grade = SimpleWireRemovalGrade::new(LINE_A, LINE_B, style, 4.0, 0.5, 0.25, 5)
            .expect("style grade");
        let spatial_op = EffectRenderOp::SimpleWireRemoval { grade, frame_shift: None };
        assert_eq!(
            crate::adjustment::render_op_f32_scratch_frames(&spatial_op),
            scratch,
            "{style:?} scratch frames"
        );
        assert_eq!(
            crate::adjustment::render_op_tile_scratch_bytes(&spatial_op, 64, 64),
            0
        );
    }
    let temporal_grade = SimpleWireRemovalGrade::new(
        LINE_A,
        LINE_B,
        SimpleWireRemovalStyle::FrameOffset,
        4.0,
        0.5,
        0.25,
        5,
    )
    .expect("temporal grade");
    let temporal_op = EffectRenderOp::SimpleWireRemoval {
        grade: temporal_grade,
        frame_shift: Some(TimelineTime::ZERO),
    };
    assert!(crate::gpu_pipeline::spatial_pass_for(&temporal_op).is_none());
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&temporal_op),
        0
    );
    // A temporal op (even with Some(0)) must be refused by the single-frame
    // Float32 dispatcher, never silently run as its current frame.
    let original = labelled_frame(0.4);
    let mut working = original.clone();
    assert!(!crate::adjustment::apply_render_op_f32(
        &mut working,
        WIDTH as u32,
        HEIGHT as u32,
        &temporal_op,
        0
    ));
    assert_eq!(
        working, original,
        "temporal op must not touch the single-frame raster"
    );
    // Requirements for Some(0) still declare the current instant; the graph
    // forces temporal execution through the temporal-kernel match.
    assert_eq!(
        crate::graph::render_op_requirements(&temporal_op).temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    let nonzero = EffectRenderOp::SimpleWireRemoval {
        grade: temporal_grade,
        frame_shift: Some(tt(-1, 25)),
    };
    assert_eq!(
        crate::graph::render_op_requirements(&nonzero).temporal_input,
        EffectTemporalInputExtent {
            past: EffectTemporalSpan::Finite(tt(1, 25)),
            future: EffectTemporalSpan::None,
        }
    );
}

// ---------------------------------------------------------------------------
// Temporal Frame Offset: contracts, timing, execution
// ---------------------------------------------------------------------------

fn finite_extent(span: TimelineTime) -> EffectTemporalInputExtent {
    EffectTemporalInputExtent {
        past: EffectTemporalSpan::Finite(span),
        future: EffectTemporalSpan::Finite(span),
    }
}

#[test]
fn res07_v2_frame_offset_static_contracts_envelope_and_zero_identity() {
    let start = tt(0, 1);
    let duration = tt(6, 25);

    // Static offset 5 at frame 0 targets frame 5: exact shift +5 frames.
    let program = prepare_program(&[frame_offset_effect(5.0)], start, duration);
    let graph = program.evaluate(start).expect("frame 0 graph");
    let nodes = wire_nodes(&graph);
    assert_eq!(nodes.len(), 1);
    let (node_id, grade, frame_shift) = nodes[0];
    assert_eq!(grade.style(), SimpleWireRemovalStyle::FrameOffset);
    assert_eq!(frame_shift, Some(tt(5, 25)));
    assert!(graph.requires_primary_temporal_execution());
    assert_eq!(
        graph.primary_temporal_input_extent().expect("extent"),
        finite_extent(duration),
        "min(121 frames, owner duration)"
    );
    let stage = graph
        .stage_bindings()
        .iter()
        .find(|binding| binding.emitted_nodes().contains(&node_id))
        .expect("simple wire removal stage");
    assert_eq!(
        stage.contract().execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
    assert_eq!(
        stage.contract().roi_propagation,
        EffectRoiPropagation::FullFrame
    );
    assert_eq!(stage.contract().temporal_input, finite_extent(duration));
    assert_eq!(
        graph.node_execution_modes(node_id),
        Some(EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32))
    );
    assert_eq!(
        crate::graph::render_op_requirements(&EffectRenderOp::SimpleWireRemoval {
            grade,
            frame_shift
        })
        .temporal_input,
        EffectTemporalInputExtent {
            past: EffectTemporalSpan::None,
            future: EffectTemporalSpan::Finite(tt(5, 25)),
        }
    );

    // Positive offset at a later frame.
    let later = program.evaluate(tt(1, 25)).expect("frame 1 graph");
    let (_, _, shift) = wire_nodes(&later)[0];
    // At t=1/25, offset 5 => target 6 clamps to last frame 5 => shift = 4/25.
    assert_eq!(shift, Some(tt(4, 25)));

    // Static offset -5 at the first frame clamps to the current frame: the node
    // still exists with Some(0) because the declared contract is finite.
    let negative = prepare_program(&[frame_offset_effect(-5.0)], start, duration);
    let first = negative.evaluate(start).expect("negative first frame");
    let (_, _, shift) = wire_nodes(&first)[0];
    assert_eq!(shift, Some(TimelineTime::ZERO));
    assert!(first.requires_primary_temporal_execution());
    assert_eq!(
        first.primary_temporal_input_extent().expect("extent"),
        finite_extent(duration)
    );
    let interior = negative.evaluate(tt(2, 25)).expect("negative interior");
    let (_, _, shift) = wire_nodes(&interior)[0];
    assert_eq!(shift, Some(tt(-2, 25)), "frame 2 -> target 0 => -2 frames");

    // Static authored offset 0: no op, current-frame contract, no temporal program.
    let zero = prepare_program(&[frame_offset_effect(0.0)], start, duration);
    let zero_graph = zero.evaluate(start).expect("zero graph");
    assert!(wire_nodes(&zero_graph).is_empty());
    assert!(!zero_graph.requires_primary_temporal_execution());
    assert_eq!(
        zero_graph.primary_temporal_input_extent().expect("extent"),
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    // Rounded-zero static offsets behave the same as exact zero.
    let rounded_zero = prepare_program(&[frame_offset_effect(0.4)], start, duration);
    assert!(wire_nodes(&rounded_zero.evaluate(start).expect("rounded zero")).is_empty());
    assert!(!rounded_zero
        .evaluate(start)
        .expect("rounded zero")
        .requires_primary_temporal_execution());
}

#[test]
fn res07_v2_frame_offset_extent_tracks_fps_and_owner_range() {
    // 10 frames: min(121 frames, owner duration=10 frames)=10 frames.
    // 300 frames: min(121 frames, 300 frames)=121 frames.
    for fps in [
        Rational::new(24, 1),
        Rational::new(25, 1),
        Rational::new(60, 1),
        Rational::new(30_000, 1001),
        Rational::new(24_000, 1001),
    ] {
        let short_duration = TimelineTime::new(10 * fps.den, fps.num).expect("short duration");
        let long_duration = TimelineTime::new(300 * fps.den, fps.num).expect("long duration");
        let short = prepare_program_with_fps(
            &[frame_offset_effect(5.0)],
            fps,
            TimelineTime::ZERO,
            short_duration,
        );
        let graph = short.evaluate(frame_time(fps, 2)).expect("short graph at frame 2");
        assert_eq!(
            graph.primary_temporal_input_extent().expect("extent"),
            finite_extent(short_duration),
            "{fps:?}: min(121 frames, owner duration)"
        );
        let (_, _, shift) = wire_nodes(&graph)[0];
        assert_eq!(
            shift,
            Some(TimelineTime::new(5 * fps.den, fps.num).expect("5 frames")),
            "{fps:?}"
        );

        let long = prepare_program_with_fps(
            &[frame_offset_effect(5.0)],
            fps,
            TimelineTime::ZERO,
            long_duration,
        );
        let graph = long.evaluate(frame_time(fps, 2)).expect("long graph at frame 2");
        let maximum = TimelineTime::new(121 * fps.den, fps.num).expect("121 frames");
        assert!(
            maximum < long_duration,
            "{fps:?}: 121 frames must be smaller than 300 frames"
        );
        assert_eq!(
            graph.primary_temporal_input_extent().expect("extent"),
            finite_extent(maximum),
            "{fps:?}: capped at 121 frames"
        );
        let (_, _, shift) = wire_nodes(&graph)[0];
        assert_eq!(
            shift,
            Some(TimelineTime::new(5 * fps.den, fps.num).expect("5 frames")),
            "{fps:?}"
        );
    }
    let negative_program = prepare_program_with_fps(
        &[frame_offset_effect(-5.0)],
        Rational::new(30_000, 1001),
        TimelineTime::ZERO,
        TimelineTime::new(10 * 1001, 30_000).expect("10 frames at 29.97"),
    );
    let graph = negative_program
        .evaluate(frame_time(Rational::new(30_000, 1001), 3))
        .expect("negative ntsc graph");
    let (_, _, shift) = wire_nodes(&graph)[0];
    assert_eq!(
        shift,
        Some(TimelineTime::new(-3 * 1001, 30_000).expect("-3 frames"))
    );
}

#[test]
fn res07_v2_frame_offset_missing_context_out_of_range_and_identity_geometry() {
    let effect = frame_offset_effect(5.0);
    let missing = PreparedEffectProgram::prepare(std::slice::from_ref(&effect), &[], WS)
        .expect_err("Frame Offset always requires frame context");
    assert_invalid_author(&missing, "frame offset requires frame context");

    // Even a static zero offset requires the frame context in the builder.
    let zero = frame_offset_effect(0.0);
    let missing_zero = PreparedEffectProgram::prepare(std::slice::from_ref(&zero), &[], WS)
        .expect_err("zero Frame Offset still requires frame context");
    assert_invalid_author(&missing_zero, "frame offset requires frame context");

    let start = tt(10, 1);
    let program = prepare_program(
        std::slice::from_ref(&effect),
        start,
        TimelineTime::new(6, 25).unwrap(),
    );
    for invalid in [
        tt(9, 1),
        tt(10, 1).checked_sub(tt(1, 25)).unwrap(),
        tt(10, 1).checked_add(tt(6, 25)).unwrap(),
    ] {
        let error = program.evaluate(invalid).expect_err("time outside available range");
        assert_invalid_author(&error, "available range");
    }

    // Statically identity geometry (T=0 or degenerate line) emits no node and
    // declares CURRENT_FRAME even with a nonzero Frame Offset.
    for (a, b, thickness) in [(LINE_A, LINE_B, 0.0_f32), ([2.0, 2.0], [2.0, 2.0], 4.0)] {
        let identity = wire_effect(&[
            ("point_a_x", float(a[0])),
            ("point_a_y", float(a[1])),
            ("point_b_x", float(b[0])),
            ("point_b_y", float(b[1])),
            ("removal_style", style("frame_offset")),
            ("thickness", float(thickness)),
            ("frame_offset", float(5.0)),
        ]);
        let identity_program =
            prepare_program(&[identity], start, TimelineTime::new(6, 25).unwrap());
        let graph = identity_program.evaluate(start).expect("identity graph");
        assert!(
            wire_nodes(&graph).is_empty(),
            "identity geometry emits no node"
        );
        assert!(!graph.requires_primary_temporal_execution());
        assert_eq!(
            graph.primary_temporal_input_extent().expect("extent"),
            EffectTemporalInputExtent::CURRENT_FRAME
        );
    }
}

#[test]
fn res07_v2_frame_offset_animated_offset_always_emits_and_animated_geometry_keeps_contract() {
    let start = tt(0, 1);
    let duration = tt(6, 25);
    let mut animated = band_effect("frame_offset");
    let path = EffectType::SimpleWireRemoval.property_path("frame_offset");
    for (time, value) in [
        (start, -2.0_f32),
        (tt(1, 25), 2.0),
        (tt(3, 25), -2.0),
        (tt(5, 25), 3.0),
    ] {
        animated
            .properties
            .set_keyframe(&path, Keyframe::linear(time, float(value)))
            .expect("animated frame offset keyframe");
    }
    let program = prepare_program(&[animated], start, duration);
    // frame 0: -2 clamps to current frame 0 -> Some(0) but the node exists.
    let first = program.evaluate(start).expect("animated frame 0");
    let nodes = wire_nodes(&first);
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].2, Some(TimelineTime::ZERO));
    assert!(first.requires_primary_temporal_execution());
    assert_eq!(
        first.primary_temporal_input_extent().expect("extent"),
        finite_extent(duration)
    );
    // frame 1: +2 -> target 3.
    let second = program.evaluate(tt(1, 25)).expect("animated frame 1");
    assert_eq!(wire_nodes(&second)[0].2, Some(tt(2, 25)));
    // frame 2: interpolated value 0 -> shift zero, node still present.
    let middle = program.evaluate(tt(2, 25)).expect("animated frame 2");
    let middle_nodes = wire_nodes(&middle);
    assert_eq!(middle_nodes.len(), 1);
    assert_eq!(middle_nodes[0].2, Some(TimelineTime::ZERO));
    // frame 3: -2 -> target 1.
    let third = program.evaluate(tt(3, 25)).expect("animated frame 3");
    assert_eq!(wire_nodes(&third)[0].2, Some(tt(-2, 25)));
    // frame 5: +3 clamps to current last frame -> Some(0).
    let last = program.evaluate(tt(5, 25)).expect("animated frame 5");
    assert_eq!(wire_nodes(&last)[0].2, Some(TimelineTime::ZERO));

    // Animated thickness with a static nonzero offset: the declared contract
    // stays finite, and a node is emitted even at a frame where the geometry is
    // currently the identity so the temporal contract never loses its node.
    let mut animated_thickness = frame_offset_effect(2.0);
    let thickness_path = EffectType::SimpleWireRemoval.property_path("thickness");
    animated_thickness
        .properties
        .set_keyframe(&thickness_path, Keyframe::linear(start, float(0.0)))
        .expect("thickness start keyframe");
    animated_thickness
        .properties
        .set_keyframe(&thickness_path, Keyframe::linear(tt(1, 25), float(4.0)))
        .expect("thickness later keyframe");
    let geometry_program = prepare_program(&[animated_thickness], start, duration);
    let identity_time = geometry_program.evaluate(start).expect("animated thickness frame 0");
    let identity_nodes = wire_nodes(&identity_time);
    assert_eq!(
        identity_nodes.len(),
        1,
        "animated geometry keeps its temporal node"
    );
    assert!(identity_nodes[0].1.is_identity());
    assert_eq!(identity_nodes[0].2, Some(tt(2, 25)));
    assert!(identity_time.requires_primary_temporal_execution());
    assert_eq!(
        identity_time.primary_temporal_input_extent().expect("extent"),
        finite_extent(duration)
    );
    let active_time = geometry_program.evaluate(tt(1, 25)).expect("animated thickness frame 1");
    let active_nodes = wire_nodes(&active_time);
    assert_eq!(active_nodes.len(), 1);
    assert!(!active_nodes[0].1.is_identity());
    assert_eq!(active_nodes[0].2, Some(tt(2, 25)));
}

// ---------------------------------------------------------------------------
// Temporal executor test harness
// ---------------------------------------------------------------------------

struct WireProvider {
    extent: EffectFrameExtent,
    identity: EffectTemporalSourceIdentity,
    frames: HashMap<TimelineTime, Vec<[f32; 4]>>,
    requests: Vec<EffectTemporalFrameRequest>,
}

impl WireProvider {
    fn new(frames: impl IntoIterator<Item = (TimelineTime, Vec<[f32; 4]>)>) -> Self {
        Self {
            extent: extent(),
            identity: EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([7; 32]),
            frames: frames.into_iter().collect(),
            requests: Vec::new(),
        }
    }
}

impl EffectTemporalFrameProvider for WireProvider {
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
                reason: "simple wire removal requires the complete input frame".to_owned(),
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

fn prepare_temporal(
    program: &PreparedEffectProgram,
    request: &EffectTemporalExecutionRequest,
) -> Result<PreparedEffectTemporalExecution, EffectTemporalExecutionError> {
    prepare_temporal_frame_execution(program, request, |_| Ok(1))
}

fn run_temporal(
    execution: &PreparedEffectTemporalExecution,
    mut provider: WireProvider,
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
        "all Frame Offset samples request the complete frame"
    );
}

fn all_frames() -> WireProvider {
    WireProvider::new((0..6_i64).map(|frame| (tt(frame, 25), labelled_frame(frame as f32))))
}

#[test]
fn res07_v2_frame_offset_positive_reads_exact_target_and_is_not_recursive() {
    let program = prepare_program(&[frame_offset_effect(2.0)], TimelineTime::ZERO, tt(6, 25));
    let now = tt(1, 25);
    let target = tt(3, 25);
    let request = temporal_request(
        now,
        1,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_temporal(&program, &request).expect("positive execution");
    let nodes = wire_nodes(execution.graph());
    assert_eq!(nodes.len(), 1);
    let grade = nodes[0].1;
    assert_eq!(nodes[0].2, Some(tt(2, 25)), "frame 1 -> target frame 3");
    let (output, requests) =
        run_temporal(&execution, all_frames(), 64 * 1024).expect("positive run");
    assert_eq!(sorted_request_times(&requests), [now, target]);
    assert_eq!(
        requests.len(),
        2,
        "current and target source reads are deduplicated"
    );
    assert_full_frame_requests(&requests);

    let current = labelled_frame(1.0);
    let neighbor = labelled_frame(3.0);
    let expected = direct_frame_offset(&current, &neighbor, &grade);
    assert_eq!(output.tile().pixels(), expected.as_slice());
    // Output band pixels are the target frame's raw band pixels: the effect is
    // not applied recursively at the target instant (that would read frame 5).
    for row in BAND_ROWS {
        for column in 0..WIDTH {
            assert_eq!(output.tile().pixels()[row * WIDTH + column][0], 3.0);
        }
    }
    for row in OUTSIDE_ROWS {
        for column in 0..WIDTH {
            assert_eq!(
                output.tile().pixels()[row * WIDTH + column],
                current[row * WIDTH + column]
            );
        }
    }
    // The neighbour really is the target frame, never the current frame.
    let from_current_only = direct_frame_offset(&current, &current, &grade);
    assert_ne!(output.tile().pixels(), from_current_only.as_slice());

    // Negative offset: frame 4 with offset -3 targets frame 1.
    let negative_program =
        prepare_program(&[frame_offset_effect(-3.0)], TimelineTime::ZERO, tt(6, 25));
    let now = tt(4, 25);
    let target = tt(1, 25);
    let request = temporal_request(
        now,
        2,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_temporal(&negative_program, &request).expect("negative execution");
    let grade = wire_nodes(execution.graph())[0].1;
    assert_eq!(wire_nodes(execution.graph())[0].2, Some(tt(-3, 25)));
    let (output, requests) = run_temporal(
        &execution,
        WireProvider::new([(now, labelled_frame(4.0)), (target, labelled_frame(1.0))]),
        64 * 1024,
    )
    .expect("negative run");
    assert_eq!(sorted_request_times(&requests), [target, now]);
    let expected = direct_frame_offset(&labelled_frame(4.0), &labelled_frame(1.0), &grade);
    assert_eq!(output.tile().pixels(), expected.as_slice());
    for row in BAND_ROWS {
        for column in 0..WIDTH {
            assert_eq!(output.tile().pixels()[row * WIDTH + column][0], 1.0);
        }
    }
}

#[test]
fn res07_v2_frame_offset_clamps_edges_holds_first_last_and_zero_shift_is_identity() {
    let duration = tt(6, 25);
    let program = prepare_program(&[frame_offset_effect(-3.0)], TimelineTime::ZERO, duration);
    // First frame with a negative offset: target frame 0 == current frame ->
    // Some(0), one current-only provider request, bit-identical identity.
    let now = TimelineTime::ZERO;
    let request = temporal_request(
        now,
        3,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_temporal(&program, &request).expect("first-frame execution");
    assert_eq!(wire_nodes(execution.graph())[0].2, Some(TimelineTime::ZERO));
    let (output, requests) = run_temporal(
        &execution,
        WireProvider::new([(now, labelled_frame(0.0))]),
        64 * 1024,
    )
    .expect("first-frame run");
    assert_eq!(
        sorted_request_times(&requests),
        [now],
        "clamped identity reads current only"
    );
    assert_eq!(output.tile().pixels(), labelled_frame(0.0).as_slice());

    // Frame 1 with offset -3 clamps the target to the first frame (hold).
    let now = tt(1, 25);
    let request = temporal_request(
        now,
        4,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_temporal(&program, &request).expect("first hold execution");
    assert_eq!(wire_nodes(execution.graph())[0].2, Some(tt(-1, 25)));
    let (output, requests) = run_temporal(
        &execution,
        WireProvider::new([
            (now, labelled_frame(1.0)),
            (TimelineTime::ZERO, labelled_frame(0.0)),
        ]),
        64 * 1024,
    )
    .expect("first hold run");
    assert_eq!(sorted_request_times(&requests), [TimelineTime::ZERO, now]);
    for row in BAND_ROWS {
        assert_eq!(output.tile().pixels()[row * WIDTH][0], 0.0);
    }
    for row in OUTSIDE_ROWS {
        assert_eq!(output.tile().pixels()[row * WIDTH][0], 1.0);
    }

    // Last frame with a positive offset: Some(0), current only.
    let positive = prepare_program(&[frame_offset_effect(3.0)], TimelineTime::ZERO, duration);
    let now = tt(5, 25);
    let request = temporal_request(
        now,
        5,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_temporal(&positive, &request).expect("last-frame execution");
    assert_eq!(wire_nodes(execution.graph())[0].2, Some(TimelineTime::ZERO));
    let (output, requests) = run_temporal(
        &execution,
        WireProvider::new([(now, labelled_frame(5.0))]),
        64 * 1024,
    )
    .expect("last-frame run");
    assert_eq!(sorted_request_times(&requests), [now]);
    assert_eq!(output.tile().pixels(), labelled_frame(5.0).as_slice());

    // Frame 4 with offset +3 clamps to the last frame 5 (hold).
    let now = tt(4, 25);
    let request = temporal_request(
        now,
        6,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_temporal(&positive, &request).expect("last hold execution");
    assert_eq!(wire_nodes(execution.graph())[0].2, Some(tt(1, 25)));
    let (output, requests) = run_temporal(
        &execution,
        WireProvider::new([(now, labelled_frame(4.0)), (tt(5, 25), labelled_frame(5.0))]),
        64 * 1024,
    )
    .expect("last hold run");
    assert_eq!(sorted_request_times(&requests), [now, tt(5, 25)]);
    for row in BAND_ROWS {
        assert_eq!(output.tile().pixels()[row * WIDTH][0], 5.0);
    }
}

#[test]
fn res07_v2_frame_offset_subframe_and_short_clip_semantics() {
    // Sub-frame t = 1.5 frames; offset +2 -> target frame 3's grid instant.
    let program = prepare_program(&[frame_offset_effect(2.0)], TimelineTime::ZERO, tt(6, 25));
    let now = tt(3, 50);
    let target = tt(3, 25);
    let request = temporal_request(
        now,
        7,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_temporal(&program, &request).expect("subframe execution");
    assert_eq!(wire_nodes(execution.graph())[0].2, Some(tt(3, 50)));
    let (output, requests) = run_temporal(
        &execution,
        WireProvider::new([(now, labelled_frame(1.0)), (target, labelled_frame(3.0))]),
        64 * 1024,
    )
    .expect("subframe run");
    assert_eq!(sorted_request_times(&requests), [now, target]);
    for row in BAND_ROWS {
        assert_eq!(output.tile().pixels()[row * WIDTH][0], 3.0);
    }
    for row in OUTSIDE_ROWS {
        assert_eq!(output.tile().pixels()[row * WIDTH][0], 1.0);
    }

    // One-frame clip: last frame is 0, so every offset clamps to current.
    let one_frame = prepare_program(&[frame_offset_effect(5.0)], TimelineTime::ZERO, tt(1, 25));
    let request = temporal_request(
        TimelineTime::ZERO,
        8,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_temporal(&one_frame, &request).expect("one-frame execution");
    assert_eq!(wire_nodes(execution.graph())[0].2, Some(TimelineTime::ZERO));
    assert_eq!(
        execution.graph().primary_temporal_input_extent().expect("extent"),
        finite_extent(tt(1, 25))
    );
    let (output, requests) = run_temporal(
        &execution,
        WireProvider::new([(TimelineTime::ZERO, labelled_frame(0.0))]),
        64 * 1024,
    )
    .expect("one-frame run");
    assert_eq!(sorted_request_times(&requests), [TimelineTime::ZERO]);
    assert_eq!(output.tile().pixels(), labelled_frame(0.0).as_slice());

    // Sub-frame owner shorter than one frame: last=0, every offset is identity.
    let subframe_owner =
        prepare_program(&[frame_offset_effect(5.0)], TimelineTime::ZERO, tt(1, 100));
    let request = temporal_request(
        TimelineTime::ZERO,
        9,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_temporal(&subframe_owner, &request).expect("subframe owner execution");
    assert_eq!(wire_nodes(execution.graph())[0].2, Some(TimelineTime::ZERO));
    assert_eq!(
        execution.graph().primary_temporal_input_extent().expect("extent"),
        finite_extent(tt(1, 100))
    );
    let (output, requests) = run_temporal(
        &execution,
        WireProvider::new([(TimelineTime::ZERO, labelled_frame(0.0))]),
        64 * 1024,
    )
    .expect("subframe owner run");
    assert_eq!(sorted_request_times(&requests), [TimelineTime::ZERO]);
    assert_eq!(output.tile().pixels(), labelled_frame(0.0).as_slice());
}

#[test]
fn res07_v2_frame_offset_fractional_fps_requests_the_exact_target_instant() {
    let fps = Rational::new(30_000, 1001);
    let fd = TimelineTime::new(fps.den, fps.num).unwrap();
    let start = tt(7, 2);
    let duration = TimelineTime::new(6 * fps.den, fps.num).unwrap();
    let effect = frame_offset_effect(2.0);
    let program = prepare_program_with_fps(&[effect], fps, start, duration);
    let now = start.checked_add(fd).unwrap();
    let target = now.checked_add(fd).unwrap().checked_add(fd).unwrap();
    let request = temporal_request(
        now,
        10,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_temporal(&program, &request).expect("ntsc execution");
    let (_, grade, shift) = wire_nodes(execution.graph())[0];
    assert_eq!(
        shift,
        Some(TimelineTime::new(2 * fps.den, fps.num).unwrap())
    );
    assert_eq!(
        now.checked_add(shift.unwrap()).unwrap(),
        target,
        "target is the exact 29.97 grid instant"
    );
    let (output, requests) = run_temporal(
        &execution,
        WireProvider::new([(now, labelled_frame(1.0)), (target, labelled_frame(3.0))]),
        64 * 1024,
    )
    .expect("ntsc run");
    assert_eq!(sorted_request_times(&requests), [now, target]);
    let expected = direct_frame_offset(&labelled_frame(1.0), &labelled_frame(3.0), &grade);
    assert_eq!(output.tile().pixels(), expected.as_slice());
}

#[test]
fn res07_v2_animated_frame_offset_zero_shift_executes_as_identity_temporal_node() {
    let start = tt(0, 1);
    let duration = tt(6, 25);
    let mut animated = band_effect("frame_offset");
    let path = EffectType::SimpleWireRemoval.property_path("frame_offset");
    for (time, value) in [(start, -2.0_f32), (tt(1, 25), 2.0), (tt(3, 25), -2.0)] {
        animated
            .properties
            .set_keyframe(&path, Keyframe::linear(time, float(value)))
            .expect("animated frame offset keyframe");
    }
    let program = prepare_program(&[animated], start, duration);
    // Frame 2 evaluates to offset 0, yet the animated style still emits a
    // temporal node with Some(0): preparing temporal execution must succeed.
    let now = tt(2, 25);
    let request = temporal_request(
        now,
        11,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_temporal(&program, &request).expect("animated zero execution");
    let plan = execution.plan_gpu_execution().unwrap();
    assert_eq!(plan.leaves().len(), 1);
    assert!(
        matches!(plan.steps().last().unwrap().operation(),crate::TemporalGpuStepOperation::TemporalHold{input:crate::TemporalGpuValue::Source(time)} if *time==now)
    );
    let nodes = wire_nodes(execution.graph());
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].2, Some(TimelineTime::ZERO));
    let (output, requests) = run_temporal(
        &execution,
        WireProvider::new([(now, labelled_frame(2.0))]),
        64 * 1024,
    )
    .expect("animated zero run");
    assert_eq!(sorted_request_times(&requests), [now]);
    assert_eq!(output.tile().pixels(), labelled_frame(2.0).as_slice());
}

#[test]
fn res07_v2_frame_offset_uses_upstream_effect_at_target_time_and_demand_only_fails_closed() {
    let start = TimelineTime::ZERO;
    let duration = tt(6, 25);
    let now = tt(1, 25);
    let target = tt(2, 25);
    let mut prefix = EffectNode::with_defaults(EffectType::BrightnessContrast);
    let brightness_path = EffectType::BrightnessContrast.property_path("brightness");
    prefix
        .properties
        .set_keyframe(&brightness_path, Keyframe::linear(start, float(0.25)))
        .expect("prefix start keyframe");
    prefix
        .properties
        .set_keyframe(&brightness_path, Keyframe::linear(target, float(0.75)))
        .expect("prefix target keyframe");
    let effect = frame_offset_effect(1.0);
    let prefix_program = prepare_program(std::slice::from_ref(&prefix), start, duration);
    let raw_now = labelled_frame(1.0);
    let raw_target = labelled_frame(2.0);
    let upstream_now = evaluate_prefix(&prefix_program, now, &raw_now);
    let upstream_target = evaluate_prefix(&prefix_program, target, &raw_target);
    assert_ne!(
        upstream_now, raw_now,
        "keyframed prefix changes current pixels"
    );
    assert_ne!(
        upstream_target, raw_target,
        "keyframed prefix changes target pixels"
    );

    let combined = prepare_program(&[prefix, effect], start, duration);
    let request = temporal_request(
        now,
        12,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_temporal(&combined, &request).expect("upstream execution");
    let nodes = wire_nodes(execution.graph());
    assert_eq!(nodes.len(), 1);
    let grade = nodes[0].1;
    assert_eq!(nodes[0].2, Some(tt(1, 25)), "frame 1 -> target frame 2");
    let (output, requests) = run_temporal(
        &execution,
        WireProvider::new([(now, raw_now.clone()), (target, raw_target.clone())]),
        64 * 1024,
    )
    .expect("upstream run");
    assert_eq!(sorted_request_times(&requests), [now, target]);
    let expected = direct_frame_offset(&upstream_now, &upstream_target, &grade);
    assert_eq!(output.tile().pixels(), expected.as_slice());
    // The neighbour is the upstream effect evaluated at the target time, not the
    // raw target media frame and not the upstream current frame.
    let raw_neighbor = direct_frame_offset(&upstream_now, &raw_target, &grade);
    assert_ne!(output.tile().pixels(), raw_neighbor.as_slice());
    assert_ne!(output.tile().pixels(), upstream_now.as_slice());

    // Demand-only collection has no exact-time evaluator. A temporal node with
    // upstream Effects fails closed instead of applying current parameters to a
    // historical/forward frame. (Stage 0 works because it only needs Source.)
    let root = combined.evaluate(now).expect("combined root graph");
    let error = collect_temporal_frame_demands(&root, &request)
        .expect_err("demand-only with upstream effects must fail closed");
    match error {
        EffectTemporalExecutionError::UnsupportedTemporalShape { reason } => assert!(
            reason.contains("upstream Effects") || reason.contains("exact-time graph evaluator"),
            "{reason}"
        ),
        other => panic!("expected UnsupportedTemporalShape, got {other:?}"),
    }

    // Stage 0 demand-only works and sees exactly current + target.
    let stage_zero = prepare_program(&[frame_offset_effect(1.0)], start, duration);
    let root = stage_zero.evaluate(now).expect("stage 0 root graph");
    let demands = collect_temporal_frame_demands(&root, &request).expect("stage 0 demands");
    assert_eq!(sorted_request_times(demands.requests()), [now, target]);
    assert_full_frame_requests(demands.requests());
}

#[test]
fn res07_v2_frame_offset_gpu_preserves_exact_sample_budget_is_two_frames_and_partial_roi_works() {
    let program = prepare_program(&[frame_offset_effect(2.0)], TimelineTime::ZERO, tt(6, 25));
    let now = tt(1, 25);
    let target = tt(3, 25);
    let request = temporal_request(
        now,
        13,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_temporal(&program, &request).expect("GPU schedule execution");
    let (node_id, grade, shift) = wire_nodes(execution.graph())[0];
    assert_eq!(shift, Some(tt(2, 25)));

    let plan = execution.plan_gpu_execution().expect("device schedule");
    assert_eq!(plan.leaves().len(), 2);
    assert_eq!(plan.steps().len(), 1);
    let step = &plan.steps()[0];
    assert!(matches!(step.value(),crate::TemporalGpuValue::Graph{node_id:id,..} if id==node_id));
    let crate::TemporalGpuStepOperation::Auxiliary { input, auxiliary, pass } = step.operation()
    else {
        panic!("missing stage sample")
    };
    assert_eq!(*input, crate::TemporalGpuValue::Source(now));
    assert_eq!(*auxiliary, crate::TemporalGpuValue::Source(target));
    assert_eq!(pass.auxiliary_slot(), Some(None));
    assert!(matches!(*pass,crate::EffectGpuSpatialPass::SimpleWireRemoval{grade:g} if g==grade));

    // In-place scalar peak is current + target = two complete frames.
    let required = 2 * FRAME_BYTES;
    let (output, requests) =
        run_temporal(&execution, all_frames(), required).expect("exact two-frame budget succeeds");
    assert_eq!(output.provider_requests(), 2);
    assert_eq!(output.peak_working_bytes(), required);
    let expected = direct_frame_offset(&labelled_frame(1.0), &labelled_frame(3.0), &grade);
    assert_eq!(output.tile().pixels(), expected.as_slice());
    assert_eq!(sorted_request_times(&requests), [now, target]);

    let error = run_temporal(&execution, all_frames(), required - 1)
        .expect_err("one byte short must fail closed");
    match error {
        EffectTemporalExecutionError::WorkingSetBudgetExceeded { required_bytes, budget_bytes } => {
            assert_eq!(budget_bytes, required - 1);
            assert!(required_bytes > budget_bytes);
        }
        other => panic!("expected typed working-set refusal, got {other:?}"),
    }

    // Partial output ROI still samples complete frames and returns the requested
    // region of the same exact full-frame result.
    let roi = EffectPixelRoi::new(2, 1, 4, 3);
    let partial_request = temporal_request(now, 14, roi, ExecutionCancellationToken::new());
    let partial = prepare_temporal(&program, &partial_request).expect("partial execution");
    assert_eq!(partial.request().output_roi(), roi);
    assert!(matches!(
        partial.plan_gpu_execution(),
        Err(EffectTemporalGpuPlanBlocker::PartialRoi)
    ));
    let partial_grade = wire_nodes(partial.graph())[0].1;
    let (partial_output, partial_requests) =
        run_temporal(&partial, all_frames(), 64 * 1024).expect("partial output execution");
    assert_eq!(partial_output.tile().roi(), roi);
    assert_eq!(partial_output.tile().pixels().len(), 4 * 3);
    assert_eq!(partial_requests.len(), 2);
    assert_full_frame_requests(&partial_requests);
    let full_expected =
        direct_frame_offset(&labelled_frame(1.0), &labelled_frame(3.0), &partial_grade);
    let mut expected_roi = Vec::new();
    for y in roi.y()..roi.y() + roi.height() {
        for x in roi.x()..roi.x() + roi.width() {
            expected_roi.push(full_expected[(y * WIDTH as u32 + x) as usize]);
        }
    }
    assert_eq!(partial_output.tile().pixels(), expected_roi.as_slice());
}

#[test]
fn res07_v2_temporal_prefix_keeps_spatial_repairs_at_both_exact_instants() {
    let program = prepare_program(
        &[band_effect("displace"), frame_offset_effect(-2.)],
        TimelineTime::ZERO,
        tt(6, 25),
    );
    let now = tt(3, 25);
    let target = tt(1, 25);
    let request = temporal_request(
        now,
        18,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_temporal(&program, &request).unwrap();
    let schedule = execution.plan_gpu_execution().unwrap();
    assert_eq!(schedule.steps().len(), 3);
    let prefix = |time| {
        schedule
            .steps()
            .iter()
            .find_map(|step| match step.operation() {
                crate::TemporalGpuStepOperation::Spatial {
                    input: crate::TemporalGpuValue::Source(t),
                    ..
                } if *t == time => Some(step.value()),
                _ => None,
            })
            .expect("frozen spatial prefix")
    };
    let crate::TemporalGpuStepOperation::Auxiliary { input, auxiliary, .. } =
        schedule.steps().last().unwrap().operation()
    else {
        panic!("missing offset step")
    };
    assert_eq!(*input, prefix(now));
    assert_eq!(*auxiliary, prefix(target));
    let (output, requests) = run_temporal(&execution, all_frames(), 64 * 1024).unwrap();
    assert_eq!(sorted_request_times(&requests), [target, now]);
    let nodes = wire_nodes(execution.graph());
    let repaired = |tag| direct_spatial(&labelled_frame(tag), nodes[0].1);
    assert_eq!(
        output.tile().pixels(),
        direct_frame_offset(&repaired(3.), &repaired(1.), &nodes[1].1).as_slice()
    );
}

#[test]
fn res07_v2_frame_offset_cancel_missing_source_and_stacked_upstream_are_typed() {
    let program = prepare_program(&[frame_offset_effect(2.0)], TimelineTime::ZERO, tt(6, 25));
    let now = tt(1, 25);
    let target = tt(3, 25);

    let cancellation = ExecutionCancellationToken::new();
    cancellation.cancel();
    let canceled = temporal_request(now, 15, extent().full_frame_roi(), cancellation);
    assert!(matches!(
        prepare_temporal(&program, &canceled),
        Err(EffectTemporalExecutionError::Canceled)
    ));

    let request = temporal_request(
        now,
        16,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_temporal(&program, &request).expect("typed failure execution");
    // A target frame absent from the provider fails closed as a missing input;
    // the effect never invents or substitutes a frame.
    let missing = run_temporal(
        &execution,
        WireProvider::new([(now, labelled_frame(1.0))]),
        64 * 1024,
    );
    assert!(matches!(
        missing,
        Err(EffectTemporalExecutionError::Provider(
            EffectTemporalFrameProviderError::Unavailable { .. }
        ))
    ));

    // A single canceled provider read also propagates as Provider(Canceled).
    let canceled_token = ExecutionCancellationToken::new();
    canceled_token.cancel();
    let canceled_request = temporal_request(now, 17, extent().full_frame_roi(), canceled_token);
    assert!(matches!(
        prepare_temporal(&program, &canceled_request),
        Err(EffectTemporalExecutionError::Canceled)
    ));

    // Stacked upstream effect at target: the neighbour is the upstream output at
    // the exact target time, and the current trace only requests current+target.
    let mut prefix = EffectNode::with_defaults(EffectType::BrightnessContrast);
    let path = EffectType::BrightnessContrast.property_path("brightness");
    prefix
        .properties
        .set_keyframe(&path, Keyframe::linear(TimelineTime::ZERO, float(0.1)))
        .expect("prefix first keyframe");
    prefix
        .properties
        .set_keyframe(&path, Keyframe::linear(target, float(0.9)))
        .expect("prefix target keyframe");
    let prefix_program =
        prepare_program(std::slice::from_ref(&prefix), TimelineTime::ZERO, tt(6, 25));
    let raw_now = labelled_frame(1.0);
    let raw_target = labelled_frame(3.0);
    let upstream_now = evaluate_prefix(&prefix_program, now, &raw_now);
    let upstream_target = evaluate_prefix(&prefix_program, target, &raw_target);
    let combined = prepare_program(
        &[prefix, frame_offset_effect(2.0)],
        TimelineTime::ZERO,
        tt(6, 25),
    );
    let request = temporal_request(
        now,
        18,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_temporal(&combined, &request).expect("stacked execution");
    let grade = wire_nodes(execution.graph())[0].1;
    let (output, requests) = run_temporal(
        &execution,
        WireProvider::new([(now, raw_now), (target, raw_target)]),
        64 * 1024,
    )
    .expect("stacked run");
    assert_eq!(sorted_request_times(&requests), [now, target]);
    let expected = direct_frame_offset(&upstream_now, &upstream_target, &grade);
    assert_eq!(output.tile().pixels(), expected.as_slice());
}
