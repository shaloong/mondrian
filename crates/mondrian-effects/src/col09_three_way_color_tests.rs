//! COL-09 Stage A+B Three-Way Color Corrector integration tests.
//!
//! Covers input trim (hash 11 / shape 12) and the complete three-way
//! correction and comparison (hash 203 / shape 203), CPU/GPU
//! admission, hash sensitivity, effective controls, animation/placement, and
//! graph-vs-kernel parity. Kernel unit oracles live in `three_way_color.rs`.

use crate::three_way_color::{
    THREE_WAY_COLOR_GROUP_PREVIEW, THREE_WAY_COLOR_PREVIEW_PARAMETER_IDS,
};
use std::hash::Hasher;
use std::sync::Arc;

use mondrian_core::{
    automation::{Keyframe, PropertyDescriptor, PropertyValue, PropertyValueType},
    Color, ColorFrameAlpha, ImageSampling, ParameterUnit, TimelineTime, WorkingColorSpace,
};

use crate::{
    apply_compiled_effect_graph_rgba_f32, build_effect_render_graph, compile_clip_effect_graph,
    compiled_effect_graph_supports_rgba_f32, effect_definition, effect_library_types,
    instantiate_effect_node, three_way_color_parameters, EffectColorDomain, EffectDeterminism,
    EffectExecutionModes, EffectFloatFrameView, EffectFrameExtent, EffectGraphBuildError,
    EffectGraphNodeKind, EffectGraphTopology, EffectNode, EffectNodeExt, EffectProcessingBackend,
    EffectRenderGraph, EffectRenderOp, EffectRoiPropagation, EffectTemporalInputExtent, EffectType,
    EffectValueFormat, EffectWorkingPrecision, ThreeWayColorError, ThreeWayColorGrade,
    ThreeWayColorInvert, THREE_WAY_COLOR_ESTIMATED_COST, THREE_WAY_COLOR_GROUP_BALANCE,
    THREE_WAY_COLOR_GROUP_HIGHLIGHTS, THREE_WAY_COLOR_GROUP_INPUT, THREE_WAY_COLOR_GROUP_LEVELS,
    THREE_WAY_COLOR_GROUP_MASTER, THREE_WAY_COLOR_GROUP_MIDTONES, THREE_WAY_COLOR_GROUP_SECONDARY,
    THREE_WAY_COLOR_GROUP_SHADOWS, THREE_WAY_COLOR_GROUP_TONE_RANGE,
    THREE_WAY_COLOR_INPUT_PARAMETER_IDS, THREE_WAY_COLOR_PARAMETER_IDS,
    THREE_WAY_COLOR_REFERENCE_GRAY, THREE_WAY_COLOR_STAGE_A_PARAMETER_IDS,
    THREE_WAY_COLOR_STAGE_B_PARAMETER_IDS,
};

mod split;

const WS: WorkingColorSpace = WorkingColorSpace::LinearRec709;

fn tt(frame: i64) -> TimelineTime {
    TimelineTime::new(frame, 25).expect("valid test time")
}

fn parameter_id(parameter: &str) -> mondrian_core::ParameterId {
    EffectType::ColorWheel
        .parameter_id(parameter)
        .unwrap_or_else(|_| panic!("{parameter} should be a Color Wheel parameter"))
}

fn parameter_path(parameter: &str) -> String {
    EffectType::ColorWheel.property_path(parameter)
}

fn fresh(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect =
        instantiate_effect_node(EffectType::ColorWheel).expect("Color Wheel definition");
    for (parameter, value) in parameters {
        effect
            .set_static_value_by_parameter(&parameter_id(parameter), value.clone())
            .unwrap_or_else(|error| panic!("set {parameter}: {error:?}"));
    }
    effect
}

fn remove_parameter(effect: &EffectNode, parameter: &str) -> EffectNode {
    let mut document = serde_json::to_value(effect).expect("serialize Color Wheel");
    let bag = document
        .get_mut("properties")
        .and_then(|value| value.get_mut("properties"))
        .and_then(serde_json::Value::as_object_mut)
        .expect("serialized property bag");
    assert!(
        bag.remove(&parameter_path(parameter)).is_some(),
        "the test node should carry {parameter}"
    );
    serde_json::from_value(document).expect("reopen reduced node")
}

fn replace_static(
    effect: &EffectNode,
    parameter: &str,
    replacement: serde_json::Value,
) -> EffectNode {
    let mut document = serde_json::to_value(effect).expect("serialize Color Wheel");
    let bag = document
        .get_mut("properties")
        .and_then(|value| value.get_mut("properties"))
        .and_then(serde_json::Value::as_object_mut)
        .expect("serialized property bag");
    let property = bag
        .get_mut(&parameter_path(parameter))
        .and_then(serde_json::Value::as_object_mut)
        .unwrap_or_else(|| panic!("{parameter} should be serialized as a property object"));
    assert!(
        property.contains_key("static_value"),
        "{parameter} should have a static value slot"
    );
    property.insert("static_value".to_owned(), replacement);
    serde_json::from_value(document).expect("reopen tampered node")
}

fn with_unknown_property(effect: &EffectNode) -> EffectNode {
    let mut copy = effect.clone();
    copy.properties.define(
        PropertyDescriptor::new(
            "mondrian.effect.builtin.qualifier.unknown",
            "Unknown",
            PropertyValue::Float(0.0),
        )
        .with_parameter_id(EffectType::LumaKey.parameter_id("key_type").expect("foreign id")),
    );
    copy
}

fn with_duplicate_property(effect: &EffectNode, parameter: &str) -> EffectNode {
    let mut copy = effect.clone();
    let mut duplicate = copy
        .properties
        .iter()
        .find(|(_, property)| property.descriptor.parameter_id() == &parameter_id(parameter))
        .map(|(_, property)| property.clone())
        .unwrap_or_else(|| panic!("the bag should carry {parameter}"));
    duplicate.fork_author_identities();
    duplicate.descriptor.path.push_str("#duplicate");
    copy.properties.upsert(duplicate);
    copy
}

fn with_removed_control(effect: &EffectNode, name: &str) -> EffectNode {
    let mut copy = effect.clone();
    copy.properties.define(
        PropertyDescriptor::new(
            parameter_path(name),
            name,
            PropertyValue::Vec3(glam::Vec3::ONE),
        )
        .with_parameter_id(parameter_id(name)),
    );
    copy
}

fn enum_value(key: &str) -> PropertyValue {
    PropertyValue::Enum(key.to_owned())
}

fn stage_b_50_bag(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = fresh(parameters);
    for key in THREE_WAY_COLOR_PREVIEW_PARAMETER_IDS
        .into_iter()
        .chain(THREE_WAY_COLOR_INPUT_PARAMETER_IDS)
    {
        effect = remove_parameter(&effect, key);
    }
    assert_eq!(effect.properties.iter().count(), 50);
    effect
}

fn stage_a_35_bag() -> EffectNode {
    let mut effect = stage_b_50_bag(&[]);
    for parameter in THREE_WAY_COLOR_STAGE_B_PARAMETER_IDS {
        effect = remove_parameter(&effect, parameter);
    }
    assert_eq!(effect.properties.iter().count(), 35);
    effect
}

fn graph_ops(graph: &EffectRenderGraph) -> Vec<&EffectRenderOp> {
    graph
        .nodes
        .iter()
        .filter_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect { op, .. }
            | EffectGraphNodeKind::DomainEffect { op, .. } => Some(op),
            _ => None,
        })
        .collect()
}

fn assert_invalid_author(error: &EffectGraphBuildError, expected: &str) {
    match error {
        EffectGraphBuildError::InvalidAuthorState { reason, .. } => assert!(
            reason.contains(expected),
            "reason should mention {expected:?}, got {reason:?}"
        ),
        other => panic!("expected InvalidAuthorState mentioning {expected:?}, got {other:?}"),
    }
}

fn assert_build_invalid(effect: &EffectNode, expected: &str) {
    let error = build_effect_render_graph(std::slice::from_ref(effect), TimelineTime::ZERO, WS)
        .expect_err("malformed Color Wheel bag must fail closed");
    assert_invalid_author(&error, expected);
}

fn built_graph(effect: &EffectNode) -> EffectRenderGraph {
    build_effect_render_graph(std::slice::from_ref(effect), TimelineTime::ZERO, WS)
        .expect("valid Color Wheel should build")
}

fn signature_at(effect: &EffectNode, time: TimelineTime) -> u64 {
    compile_clip_effect_graph(std::slice::from_ref(effect), &[], time, WS)
        .expect("valid Color Wheel should compile")
        .signature_hash()
}

fn signature(effect: &EffectNode) -> u64 {
    signature_at(effect, tt(0))
}

fn run_frame_at(
    effect: &EffectNode,
    pixels: &[[f32; 4]],
    width: u32,
    height: u32,
    time: TimelineTime,
) -> Vec<[f32; 4]> {
    let compiled = compile_clip_effect_graph(std::slice::from_ref(effect), &[], time, WS)
        .expect("compile Color Wheel graph");
    run_compiled(&compiled, pixels, width, height)
}

fn run_compiled(
    compiled: &crate::CompiledEffectGraph,
    pixels: &[[f32; 4]],
    width: u32,
    height: u32,
) -> Vec<[f32; 4]> {
    assert!(compiled_effect_graph_supports_rgba_f32(compiled));
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    let view = EffectFloatFrameView::new(
        EffectFrameExtent::new(width, height),
        format,
        ImageSampling::UNIT_SQUARE,
        pixels,
    );
    apply_compiled_effect_graph_rgba_f32(view, compiled, 0)
        .expect("execute Color Wheel Float32 graph")
        .pixels()
        .to_vec()
}

fn run_frame(effect: &EffectNode, pixels: &[[f32; 4]], width: u32, height: u32) -> Vec<[f32; 4]> {
    run_frame_at(effect, pixels, width, height, tt(0))
}

#[derive(Default)]
struct RecordingHasher(Vec<u8>);

impl Hasher for RecordingHasher {
    fn finish(&self) -> u64 {
        0
    }

    fn write(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }
}

fn op_hash_bytes(op: &EffectRenderOp) -> Vec<u8> {
    let mut hasher = RecordingHasher::default();
    op.hash_signature(&mut hasher);
    hasher.0
}

fn grade_hash_bytes(grade: &ThreeWayColorGrade) -> Vec<u8> {
    let mut hasher = RecordingHasher::default();
    grade.hash_state(&mut hasher);
    hasher.0
}

fn shape_tag(op: &EffectRenderOp) -> u8 {
    crate::heterogeneous_execution::effect_operation_shape_tag(op)
}

fn node_grade(node: &EffectNode, time: TimelineTime) -> ThreeWayColorGrade {
    three_way_color_parameters(node, time, WS).expect("valid three-way parameters")
}

#[derive(Clone, Copy)]
enum ExpectedKind {
    Toggle,
    Rgb {
        default: glam::Vec3,
        minimum: f64,
        maximum: f64,
    },
    Color {
        default: [f32; 3],
    },
    Float {
        default: f32,
        minimum: f64,
        maximum: f64,
        step: f64,
        unit: ParameterUnit,
    },
    Enum {
        default: &'static str,
        options: &'static [(&'static str, &'static str, &'static str)],
    },
}

type ExpectedRow = (&'static str, &'static str, &'static str, ExpectedKind);

fn expected_schema() -> Vec<ExpectedRow> {
    use ParameterUnit::{Degrees, Percent, Unitless};
    let gray = THREE_WAY_COLOR_REFERENCE_GRAY;
    let mut rows: Vec<ExpectedRow> = vec![
        (
            "black_balance",
            "黑平衡",
            THREE_WAY_COLOR_GROUP_BALANCE,
            ExpectedKind::Color { default: [0.0; 3] },
        ),
        (
            "gray_balance",
            "灰平衡",
            THREE_WAY_COLOR_GROUP_BALANCE,
            ExpectedKind::Color { default: [gray; 3] },
        ),
        (
            "white_balance",
            "白平衡",
            THREE_WAY_COLOR_GROUP_BALANCE,
            ExpectedKind::Color { default: [1.0; 3] },
        ),
        (
            "shadow_threshold",
            "阴影阈值",
            THREE_WAY_COLOR_GROUP_TONE_RANGE,
            ExpectedKind::Float {
                default: 64.0,
                minimum: 0.0,
                maximum: 255.0,
                step: 1.0,
                unit: Unitless,
            },
        ),
        (
            "shadow_softness",
            "阴影柔和度",
            THREE_WAY_COLOR_GROUP_TONE_RANGE,
            ExpectedKind::Float {
                default: 10.0,
                minimum: 0.0,
                maximum: 255.0,
                step: 1.0,
                unit: Unitless,
            },
        ),
        (
            "highlight_threshold",
            "高光阈值",
            THREE_WAY_COLOR_GROUP_TONE_RANGE,
            ExpectedKind::Float {
                default: 192.0,
                minimum: 0.0,
                maximum: 253.0,
                step: 1.0,
                unit: Unitless,
            },
        ),
        (
            "highlight_softness",
            "高光柔和度",
            THREE_WAY_COLOR_GROUP_TONE_RANGE,
            ExpectedKind::Float {
                default: 10.0,
                minimum: 0.0,
                maximum: 255.0,
                step: 1.0,
                unit: Unitless,
            },
        ),
        (
            "master_hue_angle",
            "色相角度",
            THREE_WAY_COLOR_GROUP_MASTER,
            ExpectedKind::Float {
                default: 0.0,
                minimum: -180.0,
                maximum: 180.0,
                step: 0.1,
                unit: Degrees,
            },
        ),
        (
            "master_balance_magnitude",
            "平衡数量级",
            THREE_WAY_COLOR_GROUP_MASTER,
            ExpectedKind::Float {
                default: 0.0,
                minimum: 0.0,
                maximum: 100.0,
                step: 0.1,
                unit: Unitless,
            },
        ),
        (
            "master_balance_gain",
            "平衡增益",
            THREE_WAY_COLOR_GROUP_MASTER,
            ExpectedKind::Float {
                default: 50.0,
                minimum: 1.0,
                maximum: 100.0,
                step: 0.1,
                unit: Unitless,
            },
        ),
        (
            "master_balance_angle",
            "平衡角度",
            THREE_WAY_COLOR_GROUP_MASTER,
            ExpectedKind::Float {
                default: 0.0,
                minimum: 0.0,
                maximum: 360.0,
                step: 0.1,
                unit: Degrees,
            },
        ),
        (
            "master_saturation",
            "饱和度",
            THREE_WAY_COLOR_GROUP_MASTER,
            ExpectedKind::Float {
                default: 100.0,
                minimum: 0.0,
                maximum: 200.0,
                step: 0.1,
                unit: Percent,
            },
        ),
        (
            "input_black_level",
            "输入黑色阶",
            THREE_WAY_COLOR_GROUP_LEVELS,
            ExpectedKind::Float {
                default: 0.0,
                minimum: 0.0,
                maximum: 253.0,
                step: 1.0,
                unit: Unitless,
            },
        ),
        (
            "input_black_picker",
            "输入黑色拾色器",
            THREE_WAY_COLOR_GROUP_LEVELS,
            ExpectedKind::Color { default: [0.0; 3] },
        ),
        (
            "input_gray_level",
            "输入灰色阶",
            THREE_WAY_COLOR_GROUP_LEVELS,
            ExpectedKind::Float {
                default: 1.0,
                minimum: 0.1,
                maximum: 9.97,
                step: 0.01,
                unit: Unitless,
            },
        ),
        (
            "input_gray_picker",
            "输入灰色拾色器",
            THREE_WAY_COLOR_GROUP_LEVELS,
            ExpectedKind::Color { default: [gray; 3] },
        ),
        (
            "input_white_level",
            "输入白色阶",
            THREE_WAY_COLOR_GROUP_LEVELS,
            ExpectedKind::Float {
                default: 255.0,
                minimum: 2.0,
                maximum: 255.0,
                step: 1.0,
                unit: Unitless,
            },
        ),
        (
            "input_white_picker",
            "输入白色拾色器",
            THREE_WAY_COLOR_GROUP_LEVELS,
            ExpectedKind::Color { default: [1.0; 3] },
        ),
        (
            "output_black_level",
            "输出黑色阶",
            THREE_WAY_COLOR_GROUP_LEVELS,
            ExpectedKind::Float {
                default: 0.0,
                minimum: 0.0,
                maximum: 253.0,
                step: 1.0,
                unit: Unitless,
            },
        ),
        (
            "output_white_level",
            "输出白色阶",
            THREE_WAY_COLOR_GROUP_LEVELS,
            ExpectedKind::Float {
                default: 255.0,
                minimum: 2.0,
                maximum: 255.0,
                step: 1.0,
                unit: Unitless,
            },
        ),
    ];
    macro_rules! wheel_rows {
        ($prefix:literal, $group:expr) => {
            vec![
                (
                    concat!($prefix, "_hue_angle"),
                    "色相角度",
                    $group,
                    ExpectedKind::Float {
                        default: 0.0,
                        minimum: -180.0,
                        maximum: 180.0,
                        step: 0.1,
                        unit: mondrian_core::ParameterUnit::Degrees,
                    },
                ),
                (
                    concat!($prefix, "_balance_magnitude"),
                    "平衡数量级",
                    $group,
                    ExpectedKind::Float {
                        default: 0.0,
                        minimum: 0.0,
                        maximum: 100.0,
                        step: 0.1,
                        unit: mondrian_core::ParameterUnit::Unitless,
                    },
                ),
                (
                    concat!($prefix, "_balance_gain"),
                    "平衡增益",
                    $group,
                    ExpectedKind::Float {
                        default: 50.0,
                        minimum: 1.0,
                        maximum: 100.0,
                        step: 0.1,
                        unit: mondrian_core::ParameterUnit::Unitless,
                    },
                ),
                (
                    concat!($prefix, "_balance_angle"),
                    "平衡角度",
                    $group,
                    ExpectedKind::Float {
                        default: 0.0,
                        minimum: 0.0,
                        maximum: 360.0,
                        step: 0.1,
                        unit: mondrian_core::ParameterUnit::Degrees,
                    },
                ),
                (
                    concat!($prefix, "_saturation"),
                    "饱和度",
                    $group,
                    ExpectedKind::Float {
                        default: 100.0,
                        minimum: 0.0,
                        maximum: 200.0,
                        step: 0.1,
                        unit: mondrian_core::ParameterUnit::Percent,
                    },
                ),
            ]
        };
    }
    rows.extend(wheel_rows!("shadow", THREE_WAY_COLOR_GROUP_SHADOWS));
    rows.extend(wheel_rows!("midtone", THREE_WAY_COLOR_GROUP_MIDTONES));
    rows.extend(wheel_rows!("highlight", THREE_WAY_COLOR_GROUP_HIGHLIGHTS));
    let secondary = THREE_WAY_COLOR_GROUP_SECONDARY;
    for (parameter, label, default) in [
        ("hue_start_threshold", "色相·起始阈值", 0.0),
        ("hue_start_softness", "色相·起始柔和度", 0.0),
        ("hue_end_threshold", "色相·结尾阈值", 100.0),
        ("hue_end_softness", "色相·结尾柔和度", 0.0),
        ("saturation_start_threshold", "饱和度·起始阈值", 0.0),
        ("saturation_start_softness", "饱和度·起始柔和度", 0.0),
        ("saturation_end_threshold", "饱和度·结尾阈值", 100.0),
        ("saturation_end_softness", "饱和度·结尾柔和度", 0.0),
        ("luminance_start_threshold", "亮度·起始阈值", 0.0),
        ("luminance_start_softness", "亮度·起始柔和度", 0.0),
        ("luminance_end_threshold", "亮度·结尾阈值", 100.0),
        ("luminance_end_softness", "亮度·结尾柔和度", 0.0),
    ] {
        rows.push((
            parameter,
            label,
            secondary,
            ExpectedKind::Float {
                default,
                minimum: 0.0,
                maximum: 100.0,
                step: 0.1,
                unit: Unitless,
            },
        ));
    }
    rows.push((
        "soften",
        "柔化",
        secondary,
        ExpectedKind::Float {
            default: 0.0,
            minimum: 0.0,
            maximum: 50.0,
            step: 1.0,
            unit: Unitless,
        },
    ));
    rows.push((
        "edge_thinning",
        "薄化边缘",
        secondary,
        ExpectedKind::Float {
            default: 0.0,
            minimum: -100.0,
            maximum: 100.0,
            step: 1.0,
            unit: Unitless,
        },
    ));
    rows.push((
        "invert",
        "反转",
        secondary,
        ExpectedKind::Enum {
            default: "none",
            options: &[
                ("none", "无", "builtin.color_wheel.invert.none"),
                (
                    "invert_limit_color",
                    "细化前反转选区",
                    "builtin.color_wheel.invert.invert_limit_color",
                ),
                (
                    "invert_mask",
                    "细化后反转蒙版",
                    "builtin.color_wheel.invert.invert_mask",
                ),
            ],
        },
    ));
    rows.push((
        "split_view",
        "显示拆分视图",
        THREE_WAY_COLOR_GROUP_PREVIEW,
        ExpectedKind::Toggle,
    ));
    rows.push((
        "split_layout",
        "拆分布局",
        THREE_WAY_COLOR_GROUP_PREVIEW,
        ExpectedKind::Enum {
            default: "vertical",
            options: &[
                (
                    "vertical",
                    "左右（左侧调色）",
                    "builtin.color_wheel.split_layout.vertical",
                ),
                (
                    "horizontal",
                    "上下（上侧调色）",
                    "builtin.color_wheel.split_layout.horizontal",
                ),
            ],
        },
    ));
    rows.push((
        "split_percent",
        "调色区域占比",
        THREE_WAY_COLOR_GROUP_PREVIEW,
        ExpectedKind::Float {
            default: 50.,
            minimum: 0.,
            maximum: 100.,
            step: 0.1,
            unit: Percent,
        },
    ));
    rows.push((
        "gain",
        "RGB 增益",
        THREE_WAY_COLOR_GROUP_INPUT,
        ExpectedKind::Rgb { default: glam::Vec3::ONE, minimum: 0., maximum: 4. },
    ));
    rows.push((
        "offset",
        "RGB 偏移",
        THREE_WAY_COLOR_GROUP_INPUT,
        ExpectedKind::Rgb {
            default: glam::Vec3::ZERO,
            minimum: -2.,
            maximum: 2.,
        },
    ));
    rows
}

#[test]
fn fresh_schema_has_exactly_the_55_ordered_rows_defaults_ranges_steps_units_options_and_groups() {
    let effect = instantiate_effect_node(EffectType::ColorWheel).expect("Color Wheel definition");
    assert_eq!(effect.properties.iter().count(), 55);
    assert_eq!(
        EffectNode::with_defaults(EffectType::ColorWheel).properties.iter().count(),
        55
    );
    assert_eq!(
        EffectNode::new(EffectType::ColorWheel).properties.iter().count(),
        0
    );

    let expected = expected_schema();
    assert_eq!(expected.len(), 55);
    assert_eq!(
        expected.iter().map(|(key, _, _, _)| *key).collect::<Vec<_>>(),
        THREE_WAY_COLOR_PARAMETER_IDS
            .into_iter()
            .chain(THREE_WAY_COLOR_PREVIEW_PARAMETER_IDS)
            .chain(THREE_WAY_COLOR_INPUT_PARAMETER_IDS)
            .collect::<Vec<_>>()
    );

    let mut groups_in_order: Vec<&str> = Vec::new();
    let mut group_counts: Vec<(&str, usize)> = Vec::new();
    for (index, (key, label, group, kind)) in expected.iter().enumerate() {
        let path = parameter_path(key);
        let property = effect
            .properties
            .property(&path)
            .unwrap_or_else(|| panic!("fresh schema should carry {key}"));
        let descriptor = &property.descriptor;
        assert_eq!(
            descriptor.schema.parameter_id,
            parameter_id(key),
            "{key} stable id"
        );
        assert_eq!(
            descriptor.schema.parameter_id.as_str(),
            format!("mondrian.effect.builtin.color_wheel.{key}"),
            "{key} namespaced id"
        );
        assert_eq!(descriptor.display_name, *label, "{key} label");
        assert_eq!(
            descriptor.schema.message_id,
            format!("mondrian.effect.builtin.color_wheel.{key}.label"),
            "{key} message id"
        );
        assert_eq!(
            descriptor.ui_metadata.group_name.as_deref(),
            Some(*group),
            "{key} group"
        );
        assert_eq!(
            descriptor.ui_metadata.display_order,
            Some(index as u32),
            "{key} order"
        );
        assert!(
            !descriptor.ui_metadata.supports_spatial,
            "{key} is not spatial"
        );
        match kind {
            ExpectedKind::Rgb { default, minimum, maximum } => {
                assert_eq!(descriptor.schema.value_type, PropertyValueType::Vec3);
                assert_eq!(
                    descriptor.schema.default_value,
                    PropertyValue::Vec3(*default)
                );
                assert!(descriptor.schema.is_animatable);
                let channels = descriptor.schema.numeric.as_ref().unwrap();
                assert_eq!(channels.len(), 3);
                for channel in channels.iter() {
                    assert_eq!(channel.hard_range.min, *minimum);
                    assert_eq!(channel.hard_range.max, *maximum);
                    assert_eq!(channel.soft_range, channel.hard_range);
                    assert_eq!(channel.step, Some(0.001));
                }
            }
            ExpectedKind::Toggle => {
                assert_eq!(descriptor.schema.value_type, PropertyValueType::Bool);
                assert_eq!(descriptor.schema.default_value, PropertyValue::Bool(false));
                assert!(!descriptor.schema.is_animatable);
                assert!(descriptor.schema.numeric.is_none());
                assert_eq!(descriptor.schema.unit, ParameterUnit::Unitless);
            }
            ExpectedKind::Color { default } => {
                assert!(
                    descriptor.schema.enum_options.is_empty(),
                    "{key} has no menu"
                );
                assert_eq!(
                    descriptor.schema.value_type,
                    PropertyValueType::Color,
                    "{key}"
                );
                assert_eq!(
                    descriptor.schema.default_value,
                    PropertyValue::Color(Color {
                        r: default[0],
                        g: default[1],
                        b: default[2],
                        a: 1.0,
                    }),
                    "{key} color default"
                );
                assert!(descriptor.schema.is_animatable, "{key} color is animatable");
                assert!(
                    descriptor.schema.numeric.is_none(),
                    "{key} color has no numeric range"
                );
                assert_eq!(descriptor.schema.unit, ParameterUnit::Unitless, "{key}");
            }
            ExpectedKind::Float { default, minimum, maximum, step, unit } => {
                assert!(
                    descriptor.schema.enum_options.is_empty(),
                    "{key} has no menu"
                );
                assert_eq!(
                    descriptor.schema.value_type,
                    PropertyValueType::Float,
                    "{key}"
                );
                assert_eq!(
                    descriptor.schema.default_value,
                    PropertyValue::Float(*default),
                    "{key} default"
                );
                assert!(descriptor.schema.is_animatable, "{key} float is animatable");
                assert_eq!(descriptor.schema.unit, *unit, "{key} unit");
                let numeric = descriptor
                    .schema
                    .numeric
                    .as_ref()
                    .unwrap_or_else(|| panic!("{key} numeric contract"));
                assert_eq!(numeric.len(), 1, "{key} single scalar contract");
                assert_eq!(numeric[0].hard_range.min, *minimum, "{key} min");
                assert_eq!(numeric[0].hard_range.max, *maximum, "{key} max");
                assert_eq!(numeric[0].soft_range.min, *minimum, "{key} soft min");
                assert_eq!(numeric[0].soft_range.max, *maximum, "{key} soft max");
                assert_eq!(numeric[0].step, Some(*step), "{key} step");
            }
            ExpectedKind::Enum { default, options } => {
                assert_eq!(
                    descriptor.schema.value_type,
                    PropertyValueType::Enum,
                    "{key}"
                );
                assert_eq!(
                    descriptor.schema.default_value,
                    PropertyValue::Enum((*default).to_owned()),
                    "{key} enum default"
                );
                assert!(
                    !descriptor.schema.is_animatable,
                    "{key} enum is not animatable"
                );
                assert!(
                    descriptor.schema.numeric.is_none(),
                    "{key} enum has no numeric range"
                );
                assert_eq!(descriptor.schema.unit, ParameterUnit::Unitless, "{key}");
                assert_eq!(
                    descriptor.schema.enum_options.len(),
                    options.len(),
                    "{key} option count"
                );
                for (option, (key_name, display_name, message_id)) in
                    descriptor.schema.enum_options.iter().zip(options.iter())
                {
                    assert_eq!(option.key, *key_name, "{key} option key");
                    assert_eq!(option.display_name, *display_name, "{key} option label");
                    assert_eq!(option.message_id, *message_id, "{key} option message id");
                    assert_eq!(option.display_rank, None, "{key} option rank");
                }
            }
        }
        if groups_in_order.last() != Some(group) {
            groups_in_order.push(group);
            group_counts.push((group, 0));
        }
        if let Some((_, count)) = group_counts.last_mut() {
            *count += 1;
        }
    }
    assert_eq!(
        groups_in_order,
        [
            THREE_WAY_COLOR_GROUP_BALANCE,
            THREE_WAY_COLOR_GROUP_TONE_RANGE,
            THREE_WAY_COLOR_GROUP_MASTER,
            THREE_WAY_COLOR_GROUP_LEVELS,
            THREE_WAY_COLOR_GROUP_SHADOWS,
            THREE_WAY_COLOR_GROUP_MIDTONES,
            THREE_WAY_COLOR_GROUP_HIGHLIGHTS,
            THREE_WAY_COLOR_GROUP_SECONDARY,
            THREE_WAY_COLOR_GROUP_PREVIEW,
            THREE_WAY_COLOR_GROUP_INPUT,
        ]
    );
    assert_eq!(
        group_counts,
        [
            (THREE_WAY_COLOR_GROUP_BALANCE, 3),
            (THREE_WAY_COLOR_GROUP_TONE_RANGE, 4),
            (THREE_WAY_COLOR_GROUP_MASTER, 5),
            (THREE_WAY_COLOR_GROUP_LEVELS, 8),
            (THREE_WAY_COLOR_GROUP_SHADOWS, 5),
            (THREE_WAY_COLOR_GROUP_MIDTONES, 5),
            (THREE_WAY_COLOR_GROUP_HIGHLIGHTS, 5),
            (THREE_WAY_COLOR_GROUP_SECONDARY, 15),
            (THREE_WAY_COLOR_GROUP_PREVIEW, 3),
            (THREE_WAY_COLOR_GROUP_INPUT, 2),
        ]
    );
    for legacy in ["gamma", "lift"] {
        assert!(
            effect.properties.property(&parameter_path(legacy)).is_none(),
            "fresh bag must not carry legacy {legacy}"
        );
    }
    assert_eq!(
        THREE_WAY_COLOR_STAGE_A_PARAMETER_IDS
            .iter()
            .chain(THREE_WAY_COLOR_STAGE_B_PARAMETER_IDS.iter())
            .copied()
            .collect::<Vec<_>>(),
        THREE_WAY_COLOR_PARAMETER_IDS
    );
    assert_eq!(
        effect.effect_type.key(),
        "builtin.color_wheel",
        "stable builtin key"
    );
    assert_eq!(effect.effect_type.display_name(), "Primaries");
}

#[test]
fn fresh_default_is_identity_and_threshold_changes_leave_no_op_while_primary_changes_build_tag_203()
{
    let default_node = fresh(&[]);
    let graph = built_graph(&default_node);
    assert!(
        graph_ops(&graph).is_empty(),
        "fresh default must emit no op"
    );
    let pixels = [
        [0.2_f32, 0.4, 0.8, 0.5],
        [-0.25, 2.0, 3.5, 1.0],
        [0.5, 0.5, 0.5, 0.0],
        [0.2, 0.4, 0.8, 0.75],
    ];
    let output = run_frame(&default_node, &pixels, 4, 1);
    for (input, output) in pixels.iter().zip(output.iter()) {
        assert_eq!(input.map(f32::to_bits), output.map(f32::to_bits));
    }

    let compiled = compile_clip_effect_graph(std::slice::from_ref(&default_node), &[], tt(0), WS)
        .expect("compile fresh default");
    assert!(
        crate::compiled_effect_graph_supports_rgba_f32(&compiled),
        "identity v2 default still carries a Float32 stage"
    );
    let binding = &compiled.stage_bindings()[0];
    assert!(binding.emitted_nodes().is_empty());
    let contract = binding.contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
    assert_eq!(contract.roi_propagation, EffectRoiPropagation::FullFrame);
    assert_eq!(contract.determinism, EffectDeterminism::Deterministic);
    assert_eq!(
        contract.temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert_eq!(contract.topology, EffectGraphTopology::LinearChain);
    compiled
        .execution_envelope()
        .admit_single_frame_backend(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32,
        )
        .expect("GPU Float32 three-way contract");

    // Thresholds and softness alone are inert without a non-neutral wheel
    // block and do not defeat identity elision.
    let thresholds_only = fresh(&[
        ("shadow_threshold", PropertyValue::Float(90.0)),
        ("shadow_softness", PropertyValue::Float(30.0)),
        ("highlight_threshold", PropertyValue::Float(220.0)),
        ("highlight_softness", PropertyValue::Float(60.0)),
    ]);
    assert!(node_grade(&thresholds_only, tt(0)).is_identity());
    assert_eq!(signature(&thresholds_only), signature(&default_node));
    assert!(graph_ops(&built_graph(&thresholds_only)).is_empty());
    assert_eq!(run_frame(&thresholds_only, &pixels, 4, 1), output);

    // All 15 Stage B controls changed together without a non-neutral primary
    // are equally inert for pixels and do not defeat elision. Their hashes do
    // change (checked in the kernel unit tests), but the default graph stays
    // the identity.
    let secondary_only = fresh(&[
        ("hue_start_threshold", PropertyValue::Float(20.0)),
        ("hue_start_softness", PropertyValue::Float(5.0)),
        ("hue_end_threshold", PropertyValue::Float(60.0)),
        ("hue_end_softness", PropertyValue::Float(5.0)),
        ("saturation_start_threshold", PropertyValue::Float(10.0)),
        ("saturation_start_softness", PropertyValue::Float(5.0)),
        ("saturation_end_threshold", PropertyValue::Float(90.0)),
        ("saturation_end_softness", PropertyValue::Float(5.0)),
        ("luminance_start_threshold", PropertyValue::Float(10.0)),
        ("luminance_start_softness", PropertyValue::Float(5.0)),
        ("luminance_end_threshold", PropertyValue::Float(90.0)),
        ("luminance_end_softness", PropertyValue::Float(5.0)),
        ("soften", PropertyValue::Float(2.0)),
        ("edge_thinning", PropertyValue::Float(30.0)),
        ("invert", enum_value("invert_mask")),
    ]);
    assert!(node_grade(&secondary_only, tt(0)).is_identity());
    assert_eq!(signature(&secondary_only), signature(&default_node));
    assert!(graph_ops(&built_graph(&secondary_only)).is_empty());
    assert_eq!(run_frame(&secondary_only, &pixels, 4, 1), output);

    // A non-neutral primary control (here only balance gain at magnitude zero)
    // defeats elision and emits the new op even though it is visually inert.
    let gain_only = fresh(&[("master_balance_gain", PropertyValue::Float(60.0))]);
    assert!(!node_grade(&gain_only, tt(0)).is_identity());
    let gain_graph = built_graph(&gain_only);
    let gain_ops = graph_ops(&gain_graph);
    assert_eq!(gain_ops.len(), 1);
    let EffectRenderOp::ThreeWayColor { grade } = gain_ops[0] else {
        panic!("expected one ThreeWayColor op, got {:?}", gain_ops[0]);
    };
    assert_eq!(grade.parameters().master_balance_gain, 60.0);
    assert_eq!(shape_tag(gain_ops[0]), 203);
    assert_eq!(op_hash_bytes(gain_ops[0])[0], 203);
    assert_eq!(gain_ops[0].estimated_cost(), THREE_WAY_COLOR_ESTIMATED_COST);
    assert_eq!(run_frame(&gain_only, &pixels, 4, 1), output);
    assert_ne!(signature(&gain_only), signature(&default_node));

    // FullFrame covers all possible correction and mask settings at every keyframe.
    let definition = effect_definition(&EffectType::ColorWheel).expect("definition");
    let envelope = definition.execution_contract();
    assert_eq!(
        envelope.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
    assert_eq!(envelope.roi_propagation, EffectRoiPropagation::FullFrame);
    assert_eq!(envelope.topology, EffectGraphTopology::LinearChain);
    let compiled_gain = compile_clip_effect_graph(std::slice::from_ref(&gain_only), &[], tt(0), WS)
        .expect("compile non-identity three-way");
    assert_eq!(
        compiled_gain.stage_bindings()[0].contract().execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
    assert_eq!(
        compiled_gain.stage_bindings()[0].contract().roi_propagation,
        EffectRoiPropagation::FullFrame
    );
    assert!(!compiled_gain.requires_primary_temporal_execution());
}

#[test]
fn rgb_input_trim_uses_the_point_kernel_and_preserves_extended_values() {
    let trim = fresh(&[
        ("gain", PropertyValue::Vec3(glam::Vec3::splat(1.6))),
        (
            "offset",
            PropertyValue::Vec3(glam::Vec3::new(0.1, -0.05, 0.2)),
        ),
    ]);
    let graph = built_graph(&trim);
    let operations = graph_ops(&graph);
    assert_eq!(operations.len(), 1);
    assert!(matches!(operations[0], EffectRenderOp::Primaries { .. }));
    assert!(
        operations.iter().all(|op| !matches!(op, EffectRenderOp::ThreeWayColor { .. })),
        "trim bag must never emit the three-way op"
    );
    let op = operations[0];
    assert_eq!(shape_tag(op), 12, "trim shape tag 12");
    assert_eq!(op_hash_bytes(op)[0], 11, "trim hash tag 11");
    assert_eq!(op.estimated_cost(), 1);
    let EffectRenderOp::Primaries { grade } = op else {
        unreachable!()
    };
    let direct = crate::PrimariesGrade::new([0.1, -0.05, 0.2], [1.; 3], [1.; 3], [1.6, 1.6, 1.6])
        .expect("direct trim grade");
    let direct_op = EffectRenderOp::Primaries { grade: direct };
    assert_eq!(op_hash_bytes(op), op_hash_bytes(&direct_op));
    assert_eq!(grade.offset(), direct.offset());

    let compiled = compile_clip_effect_graph(std::slice::from_ref(&trim), &[], tt(0), WS)
        .expect("compile trim Primaries");
    assert!(compiled
        .execution_envelope()
        .admit_single_frame_backend(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32
        )
        .is_ok());
    let contract = compiled.stage_bindings()[0].contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
        "trim keeps the GPU-admitted lane"
    );
    // The definition admits animated secondary masks. This exact frame
    // emits only Primaries, so a tile needs no other pixels.
    let definition = effect_definition(&EffectType::ColorWheel).unwrap();
    assert_eq!(
        definition.execution_contract().roi_propagation,
        EffectRoiPropagation::FullFrame
    );
    assert_eq!(contract.roi_propagation, EffectRoiPropagation::PixelLocal);
    assert_eq!(contract.topology, EffectGraphTopology::LinearChain);

    // The fused trim must be bit-exact to Primaries for HDR and negative input.
    let pixels = [
        [-0.5_f32, 0.4, 2.1, 0.5],
        [0.9, 0.1, 0.3, 1.0],
        [0.0, 0.0, 0.0, 0.25],
    ];
    let output = run_frame(&trim, &pixels, 3, 1);
    for (index, input) in pixels.iter().enumerate() {
        assert_eq!(output[index][3], input[3], "trim alpha at {index}");
        let expected = direct.apply([input[0], input[1], input[2]]);
        for channel in 0..3 {
            assert_eq!(
                output[index][channel].to_bits(),
                expected[channel].to_bits(),
                "trim pixel {index} channel {channel}"
            );
        }
    }
    let mut placed = trim.clone();
    placed.instantiate_for_clip("Trim".to_owned());
    assert_eq!(signature(&placed), signature(&trim));
    assert_eq!(run_frame(&placed, &pixels, 3, 1), output);
    assert_ne!(signature(&trim), signature(&fresh(&[])));
    assert_ne!(
        signature(&trim),
        signature(&fresh(&[(
            "gain",
            PropertyValue::Vec3(glam::Vec3::splat(1.6))
        )]))
    );
}

#[test]
fn rgb_trim_precedes_secondary_mask_and_evaluates_in_the_clip_working_space() {
    let correction = [
        ("master_saturation", PropertyValue::Float(20.)),
        ("saturation_start_threshold", PropertyValue::Float(30.)),
        ("saturation_start_softness", PropertyValue::Float(5.)),
        ("soften", PropertyValue::Float(1.)),
    ];
    let mut combined = fresh(&correction);
    let mut trim = fresh(&[]);
    for node in [&mut combined, &mut trim] {
        for (frame, value) in [(0, glam::Vec3::ONE), (10, glam::Vec3::new(0.1, 2., 1.))] {
            node.properties
                .set_keyframe(
                    &parameter_path("gain"),
                    Keyframe::linear(tt(frame), PropertyValue::Vec3(value)),
                )
                .unwrap();
        }
    }
    let reopened: EffectNode =
        serde_json::from_slice(&serde_json::to_vec(&combined).unwrap()).unwrap();
    assert_eq!(combined, reopened);
    let pixels = stage_b_probe_frame();
    for space in [WS, WorkingColorSpace::LinearRec2020] {
        let at = |node: &EffectNode, t| {
            compile_clip_effect_graph(std::slice::from_ref(node), &[], tt(t), space).unwrap()
        };
        let original = at(&fresh(&correction), 0);
        assert_eq!(at(&reopened, 0).signature_hash(), original.signature_hash());
        for frame in [5, 10] {
            let both = at(&reopened, frame);
            let first = run_compiled(&at(&trim, frame), &pixels, 8, 5);
            let expected = run_compiled(&original, &first, 8, 5);
            assert_ne!(expected, first);
            assert_eq!(run_compiled(&both, &pixels, 8, 5), expected);
            assert_ne!(both.signature_hash(), original.signature_hash());
            both.execution_envelope()
                .admit_single_frame_backend(
                    EffectProcessingBackend::Gpu,
                    EffectWorkingPrecision::Float32,
                )
                .unwrap();
        }
    }
}

#[test]
fn partial_mixed_stale_unknown_duplicate_and_partial_stage_b_bags_fail_closed() {
    let base = fresh(&[]);
    let stage_a = stage_a_35_bag();
    for parameter in THREE_WAY_COLOR_PARAMETER_IDS
        .into_iter()
        .chain(THREE_WAY_COLOR_INPUT_PARAMETER_IDS)
        .chain(THREE_WAY_COLOR_PREVIEW_PARAMETER_IDS)
    {
        let partial = remove_parameter(&base, parameter);
        let error = build_effect_render_graph(std::slice::from_ref(&partial), tt(0), WS)
            .expect_err("partial fresh bag must fail");
        assert_invalid_author(&error, "definition declares 55 parameters");
        assert_invalid_author(&error, parameter);
        assert_eq!(partial.properties.iter().count(), 54);
    }
    for parameter in THREE_WAY_COLOR_STAGE_A_PARAMETER_IDS {
        let partial = remove_parameter(&stage_a, parameter);
        let error = build_effect_render_graph(std::slice::from_ref(&partial), tt(0), WS)
            .expect_err("partial Stage A bag must fail");
        assert_invalid_author(&error, "definition declares 55 parameters");
        assert_invalid_author(&error, parameter);
    }
    let error = build_effect_render_graph(
        std::slice::from_ref(&remove_parameter(&stage_a, "master_hue_angle")),
        tt(0),
        WS,
    )
    .expect_err("34-key bag");
    assert_invalid_author(&error, "master_hue_angle");

    for node in [&base, &stage_a] {
        assert_build_invalid(&with_removed_control(node, "lift"), "lift");
        assert_build_invalid(&with_unknown_property(node), "unexpected");
    }
    for parameter in ["master_hue_angle", "soften", "invert", "offset", "gain"] {
        let duplicate = with_duplicate_property(&base, parameter);
        let error = build_effect_render_graph(std::slice::from_ref(&duplicate), tt(0), WS)
            .expect_err("duplicate identity must fail");
        match &error {
            EffectGraphBuildError::InvalidAuthorState { reason, .. } => assert!(
                reason.contains("duplicate") || reason.contains(parameter),
                "duplicate diagnostic: {reason:?}"
            ),
            other => panic!("expected InvalidAuthorState, got {other:?}"),
        }
    }

    // A bound row with an altered schema default must be rejected.
    let mut stale_fresh = base.clone();
    let path = parameter_path("master_hue_angle");
    let mut stale_property = stale_fresh.properties.property(&path).expect("fresh row").clone();
    stale_property.descriptor.schema.default_value = PropertyValue::Float(12.0);
    stale_fresh.properties.upsert(stale_property);
    assert_build_invalid(&stale_fresh, "differs from the bound definition");
    let error = build_effect_render_graph(std::slice::from_ref(&stale_fresh), tt(0), WS)
        .expect_err("stale fresh schema must fail");
    assert_invalid_author(&error, "master_hue_angle");

    // The same stale-schema guard applies to a Stage B row.
    let mut stale_stage_b = base.clone();
    let soften_path = parameter_path("soften");
    let mut stale_soften = stale_stage_b
        .properties
        .property(&soften_path)
        .expect("fresh soften row")
        .clone();
    stale_soften.descriptor.schema.default_value = PropertyValue::Float(2.0);
    stale_stage_b.properties.upsert(stale_soften);
    assert_build_invalid(&stale_stage_b, "differs from the bound definition");
    let error = build_effect_render_graph(std::slice::from_ref(&stale_stage_b), tt(0), WS)
        .expect_err("stale Stage B schema must fail");
    assert_invalid_author(&error, "soften");

    let mut stale_trim = base.clone();
    let gain_path = parameter_path("gain");
    let mut stale_gain = stale_trim.properties.property(&gain_path).expect("trim gain").clone();
    stale_gain.descriptor.schema.default_value = PropertyValue::Vec3(glam::Vec3::splat(2.0));
    stale_trim.properties.upsert(stale_gain);
    assert_build_invalid(&stale_trim, "differs from the bound definition");
    let error = build_effect_render_graph(std::slice::from_ref(&stale_trim), tt(0), WS)
        .expect_err("stale trim schema must fail");
    assert_invalid_author(&error, "gain");

    for missing_count in 1..=14_usize {
        let removed = THREE_WAY_COLOR_STAGE_B_PARAMETER_IDS
            .iter()
            .rev()
            .take(missing_count)
            .copied()
            .collect::<Vec<_>>();
        let mut partial = base.clone();
        for parameter in &removed {
            partial = remove_parameter(&partial, parameter);
        }
        assert_eq!(partial.properties.iter().count(), 55 - missing_count);
        let error = build_effect_render_graph(std::slice::from_ref(&partial), tt(0), WS)
            .expect_err("partial secondary controls must fail");
        assert_invalid_author(&error, "definition declares 55 parameters");
        for parameter in &removed {
            assert_invalid_author(&error, parameter);
        }
        let definition = effect_definition(&EffectType::ColorWheel).expect("definition");
        let error = crate::prepared::validate_effect_schema_in_project(&partial, &definition, None)
            .expect_err("prepared validation rejects partial Stage B bags");
        assert_invalid_author(&error, removed[0]);
        assert!(
            three_way_color_parameters(&partial, tt(0), WS).is_err(),
            "compiler rejects partial Stage B bags"
        );
    }

    let definition = effect_definition(&EffectType::ColorWheel).unwrap();
    crate::prepared::validate_effect_schema_in_project(&base, &definition, None)
        .expect("complete schema");
    let error = crate::prepared::validate_effect_schema_in_project(
        &remove_parameter(&base, "input_gray_picker"),
        &definition,
        None,
    )
    .expect_err("prepared partial validation fails");
    assert_invalid_author(&error, "input_gray_picker");
    let error = crate::prepared::validate_effect_schema_in_project(
        &remove_parameter(&base, "invert"),
        &definition,
        None,
    )
    .expect_err("prepared partial Stage B validation fails");
    assert_invalid_author(&error, "invert");
    let error = crate::prepared::validate_effect_schema_in_project(
        &with_removed_control(&base, "lift"),
        &definition,
        None,
    )
    .expect_err("prepared mixed validation fails");
    assert_invalid_author(&error, "lift");
}

#[test]
fn malformed_values_types_ranges_and_nonfinite_fail_closed_naming_the_parameter() {
    let base = fresh(&[]);
    let cases: Vec<(&str, serde_json::Value, &str)> = vec![
        (
            "black_balance",
            serde_json::json!({"Float": 0.5}),
            "black_balance",
        ),
        (
            "gray_balance",
            serde_json::json!({"Vec3": [0.5, 0.5, 0.5]}),
            "gray_balance",
        ),
        (
            "white_balance",
            serde_json::json!({"Int": 1}),
            "white_balance",
        ),
        (
            "master_hue_angle",
            serde_json::json!({"Int": 30}),
            "master_hue_angle",
        ),
        (
            "master_saturation",
            serde_json::json!({"Color": {"r": 1.0, "g": 1.0, "b": 1.0, "a": 1.0}}),
            "master_saturation",
        ),
        (
            "master_balance_gain",
            serde_json::json!({"Float": 0.5}),
            "master_balance_gain",
        ),
        (
            "master_balance_gain",
            serde_json::json!({"Float": 100.5}),
            "master_balance_gain",
        ),
        (
            "master_hue_angle",
            serde_json::json!({"Float": 180.5}),
            "master_hue_angle",
        ),
        (
            "master_balance_magnitude",
            serde_json::json!({"Float": -0.1}),
            "master_balance_magnitude",
        ),
        (
            "master_balance_angle",
            serde_json::json!({"Float": 360.5}),
            "master_balance_angle",
        ),
        (
            "highlight_threshold",
            serde_json::json!({"Float": 254.0}),
            "highlight_threshold",
        ),
        (
            "highlight_threshold",
            serde_json::json!({"Float": -1.0}),
            "highlight_threshold",
        ),
        (
            "shadow_threshold",
            serde_json::json!({"Float": 256.0}),
            "shadow_threshold",
        ),
        (
            "shadow_softness",
            serde_json::json!({"Float": -0.5}),
            "shadow_softness",
        ),
        (
            "highlight_softness",
            serde_json::json!({"Float": 255.5}),
            "highlight_softness",
        ),
        (
            "input_black_level",
            serde_json::json!({"Float": 254.0}),
            "input_black_level",
        ),
        (
            "input_gray_level",
            serde_json::json!({"Float": 0.05}),
            "input_gray_level",
        ),
        (
            "input_gray_level",
            serde_json::json!({"Float": 10.0}),
            "input_gray_level",
        ),
        (
            "input_white_level",
            serde_json::json!({"Float": 1.0}),
            "input_white_level",
        ),
        (
            "input_white_level",
            serde_json::json!({"Float": 256.0}),
            "input_white_level",
        ),
        (
            "output_black_level",
            serde_json::json!({"Float": 254.0}),
            "output_black_level",
        ),
        (
            "output_white_level",
            serde_json::json!({"Float": 1.0}),
            "output_white_level",
        ),
        (
            "black_balance",
            serde_json::json!({"Color": {"r": 1.5, "g": 0.0, "b": 0.0, "a": 1.0}}),
            "black_balance",
        ),
        (
            "gray_balance",
            serde_json::json!({"Color": {"r": 0.5, "g": -0.1, "b": 0.5, "a": 1.0}}),
            "gray_balance",
        ),
        (
            "white_balance",
            serde_json::json!({"Color": {"r": 0.5, "g": 0.5, "b": 1.1, "a": 1.0}}),
            "white_balance",
        ),
        (
            "input_black_picker",
            serde_json::json!({"Color": {"r": 1.5, "g": 0.0, "b": 0.0, "a": 1.0}}),
            "input_black_picker",
        ),
        (
            "input_gray_picker",
            serde_json::json!({"Color": {"r": 0.5, "g": 0.5, "b": -0.1, "a": 1.0}}),
            "input_gray_picker",
        ),
        (
            "input_white_picker",
            serde_json::json!({"Color": {"r": 0.5, "g": 0.5, "b": 1.1, "a": 1.0}}),
            "input_white_picker",
        ),
        (
            "master_hue_angle",
            serde_json::json!({"Float": 1.0e39}),
            "master_hue_angle",
        ),
        (
            "black_balance",
            serde_json::json!({"Color": {"r": 1.0e39, "g": 0.0, "b": 0.0, "a": 1.0}}),
            "black_balance",
        ),
    ];
    for (parameter, replacement, expected) in cases {
        let tampered = replace_static(&base, parameter, replacement);
        let error = build_effect_render_graph(std::slice::from_ref(&tampered), tt(0), WS)
            .expect_err("malformed fresh control must fail closed");
        assert_invalid_author(&error, expected);
    }

    // Per-channel pickers and all four wheel blocks share the same checks.
    for parameter in [
        "shadow_hue_angle",
        "shadow_balance_magnitude",
        "shadow_balance_gain",
        "shadow_balance_angle",
        "shadow_saturation",
        "midtone_hue_angle",
        "midtone_balance_magnitude",
        "midtone_balance_gain",
        "midtone_balance_angle",
        "midtone_saturation",
        "highlight_hue_angle",
        "highlight_balance_magnitude",
        "highlight_balance_gain",
        "highlight_balance_angle",
        "highlight_saturation",
    ] {
        let tampered = replace_static(&base, parameter, serde_json::json!({"Bool": true}));
        assert_build_invalid(&tampered, parameter);
        // A single value far outside every wheel range catches missing per-row
        // bounds for all fields that accept negative range logic.
        let tampered = replace_static(&base, parameter, serde_json::json!({"Float": 1000.0}));
        assert_build_invalid(&tampered, parameter);
    }

    // Stage B ranges, soften and edge thinning are Float rows with the same
    // wrong-type, non-finite and out-of-range guarantees.
    for parameter in [
        "hue_start_threshold",
        "hue_start_softness",
        "hue_end_threshold",
        "hue_end_softness",
        "saturation_start_threshold",
        "saturation_start_softness",
        "saturation_end_threshold",
        "saturation_end_softness",
        "luminance_start_threshold",
        "luminance_start_softness",
        "luminance_end_threshold",
        "luminance_end_softness",
        "soften",
        "edge_thinning",
    ] {
        let tampered = replace_static(&base, parameter, serde_json::json!({"Bool": true}));
        assert_build_invalid(&tampered, parameter);
        let tampered = replace_static(&base, parameter, serde_json::json!({"Float": 1.0e39}));
        assert_build_invalid(&tampered, parameter);
        let tampered = replace_static(
            &base,
            parameter,
            serde_json::json!({"Color": {"r": 0.0, "g": 0.0, "b": 0.0, "a": 1.0}}),
        );
        assert_build_invalid(&tampered, parameter);
    }
    for parameter in [
        "hue_start_threshold",
        "hue_start_softness",
        "hue_end_threshold",
        "hue_end_softness",
        "saturation_start_threshold",
        "saturation_start_softness",
        "saturation_end_threshold",
        "saturation_end_softness",
        "luminance_start_threshold",
        "luminance_start_softness",
        "luminance_end_threshold",
        "luminance_end_softness",
    ] {
        let tampered = replace_static(&base, parameter, serde_json::json!({"Float": 100.5}));
        assert_build_invalid(&tampered, parameter);
        let tampered = replace_static(&base, parameter, serde_json::json!({"Float": -0.5}));
        assert_build_invalid(&tampered, parameter);
    }
    for (parameter, out_of_range) in [
        ("soften", 50.5),
        ("soften", -0.5),
        ("edge_thinning", 100.5),
        ("edge_thinning", -100.5),
    ] {
        let tampered = replace_static(&base, parameter, serde_json::json!({"Float": out_of_range}));
        assert_build_invalid(&tampered, parameter);
    }

    // Invert is an enum: a non-enum value is a wrong type, and an unknown menu
    // key fails closed naming `invert` rather than silently falling back to
    // `none`.
    let tampered = replace_static(&base, "invert", serde_json::json!({"Float": 0.0}));
    assert_build_invalid(&tampered, "invert");
    let tampered = replace_static(&base, "invert", serde_json::json!({"Bool": false}));
    assert_build_invalid(&tampered, "invert");
    let tampered = replace_static(&base, "invert", serde_json::json!({"Enum": "bogus"}));
    let error = build_effect_render_graph(std::slice::from_ref(&tampered), tt(0), WS)
        .expect_err("unknown invert option must fail closed");
    assert_invalid_author(&error, "invert");
    assert_invalid_author(&error, "bogus");
    assert!(matches!(
        three_way_color_parameters(&tampered, tt(0), WS),
        Err(ThreeWayColorError::InvalidOption { parameter: "invert", .. })
    ));
    // The three documented menu keys all compile and have distinct hashes.
    for key in ["none", "invert_limit_color", "invert_mask"] {
        let valid = replace_static(&base, "invert", serde_json::json!({"Enum": key}));
        let grade = node_grade(&valid, tt(0));
        assert_eq!(
            grade.parameters().invert,
            match key {
                "none" => ThreeWayColorInvert::None,
                "invert_limit_color" => ThreeWayColorInvert::InvertLimitColor,
                _ => ThreeWayColorInvert::InvertMask,
            }
        );
    }

    // Input trim wrong type/range still fails closed rather than defaulting.

    let tampered = replace_static(&base, "gain", serde_json::json!({"Float": 1.5}));
    assert_build_invalid(&tampered, "gain");
    let tampered = replace_static(
        &base,
        "offset",
        serde_json::json!({"Vec3": [3.0, 0.0, 0.0]}),
    );
    assert_build_invalid(&tampered, "offset");
    let tampered = replace_static(&base, "gain", serde_json::json!({"Vec3": [5.0, 1.0, 1.0]}));
    assert_build_invalid(&tampered, "gain");
}

fn color(r: f32, g: f32, b: f32) -> PropertyValue {
    PropertyValue::Color(Color { r, g, b, a: 1.0 })
}

type ControlCase = (
    &'static str,
    PropertyValue,
    Vec<(&'static str, PropertyValue)>,
);

fn effective_controls() -> Vec<ControlCase> {
    let shadows = vec![
        ("shadow_hue_angle", PropertyValue::Float(60.0), vec![]),
        (
            "shadow_balance_magnitude",
            PropertyValue::Float(50.0),
            vec![],
        ),
        (
            "shadow_balance_gain",
            PropertyValue::Float(60.0),
            vec![("shadow_balance_magnitude", PropertyValue::Float(50.0))],
        ),
        (
            "shadow_balance_angle",
            PropertyValue::Float(90.0),
            vec![("shadow_balance_magnitude", PropertyValue::Float(50.0))],
        ),
        ("shadow_saturation", PropertyValue::Float(50.0), vec![]),
    ];
    let midtones = vec![
        ("midtone_hue_angle", PropertyValue::Float(60.0), vec![]),
        (
            "midtone_balance_magnitude",
            PropertyValue::Float(50.0),
            vec![],
        ),
        (
            "midtone_balance_gain",
            PropertyValue::Float(60.0),
            vec![("midtone_balance_magnitude", PropertyValue::Float(50.0))],
        ),
        (
            "midtone_balance_angle",
            PropertyValue::Float(90.0),
            vec![("midtone_balance_magnitude", PropertyValue::Float(50.0))],
        ),
        ("midtone_saturation", PropertyValue::Float(50.0), vec![]),
    ];
    let highlights = vec![
        ("highlight_hue_angle", PropertyValue::Float(60.0), vec![]),
        (
            "highlight_balance_magnitude",
            PropertyValue::Float(50.0),
            vec![],
        ),
        (
            "highlight_balance_gain",
            PropertyValue::Float(60.0),
            vec![("highlight_balance_magnitude", PropertyValue::Float(50.0))],
        ),
        (
            "highlight_balance_angle",
            PropertyValue::Float(90.0),
            vec![("highlight_balance_magnitude", PropertyValue::Float(50.0))],
        ),
        ("highlight_saturation", PropertyValue::Float(50.0), vec![]),
    ];
    let mut cases: Vec<ControlCase> = vec![
        ("black_balance", color(0.2, 0.1, 0.05), vec![]),
        ("gray_balance", color(0.3, 0.35, 0.4), vec![]),
        ("white_balance", color(0.95, 0.9, 0.85), vec![]),
        (
            "shadow_threshold",
            PropertyValue::Float(90.0),
            vec![("shadow_saturation", PropertyValue::Float(0.0))],
        ),
        (
            "shadow_softness",
            PropertyValue::Float(30.0),
            vec![("shadow_saturation", PropertyValue::Float(0.0))],
        ),
        (
            "highlight_threshold",
            PropertyValue::Float(220.0),
            vec![("highlight_saturation", PropertyValue::Float(0.0))],
        ),
        (
            "highlight_softness",
            PropertyValue::Float(60.0),
            vec![("highlight_saturation", PropertyValue::Float(0.0))],
        ),
        ("master_hue_angle", PropertyValue::Float(60.0), vec![]),
        (
            "master_balance_magnitude",
            PropertyValue::Float(50.0),
            vec![],
        ),
        (
            "master_balance_gain",
            PropertyValue::Float(60.0),
            vec![("master_balance_magnitude", PropertyValue::Float(50.0))],
        ),
        (
            "master_balance_angle",
            PropertyValue::Float(90.0),
            vec![("master_balance_magnitude", PropertyValue::Float(50.0))],
        ),
        ("master_saturation", PropertyValue::Float(50.0), vec![]),
        ("input_black_level", PropertyValue::Float(40.0), vec![]),
        ("input_black_picker", color(0.08, 0.04, 0.02), vec![]),
        ("input_gray_level", PropertyValue::Float(1.5), vec![]),
        ("input_gray_picker", color(0.35, 0.4, 0.45), vec![]),
        ("input_white_level", PropertyValue::Float(230.0), vec![]),
        ("input_white_picker", color(0.9, 0.88, 0.8), vec![]),
        ("output_black_level", PropertyValue::Float(20.0), vec![]),
        ("output_white_level", PropertyValue::Float(230.0), vec![]),
    ];
    cases.extend(shadows);
    cases.extend(midtones);
    cases.extend(highlights);
    cases
}

/// One witness per Stage B control. Every base frame uses a desaturating
/// primary (`master_saturation = 0`) so the secondary mask is observable:
/// `m = 1` yields the grey correction, `m = 0` the original colour, and an
/// interior `m` a partial blend. The 11-pixel row spans red/yellow/bright
/// yellow-green/green/blue/cyan/magenta, low/medium/high saturation and a
/// grey; the companion ranges place a pixel inside the relevant hard or
/// feathered band.
fn stage_b_effective_controls() -> Vec<ControlCase> {
    let with_primary =
        |extra: &[(&'static str, PropertyValue)]| -> Vec<(&'static str, PropertyValue)> {
            let mut companions = vec![("master_saturation", PropertyValue::Float(0.0))];
            companions.extend_from_slice(extra);
            companions
        };
    vec![
        (
            "hue_start_threshold",
            PropertyValue::Float(25.0),
            with_primary(&[]),
        ),
        (
            "hue_start_softness",
            PropertyValue::Float(10.0),
            with_primary(&[("hue_start_threshold", PropertyValue::Float(30.0))]),
        ),
        (
            "hue_end_threshold",
            PropertyValue::Float(30.0),
            with_primary(&[]),
        ),
        (
            "hue_end_softness",
            PropertyValue::Float(10.0),
            with_primary(&[("hue_end_threshold", PropertyValue::Float(30.0))]),
        ),
        (
            "saturation_start_threshold",
            PropertyValue::Float(50.0),
            with_primary(&[]),
        ),
        (
            "saturation_start_softness",
            PropertyValue::Float(20.0),
            with_primary(&[("saturation_start_threshold", PropertyValue::Float(50.0))]),
        ),
        (
            "saturation_end_threshold",
            PropertyValue::Float(50.0),
            with_primary(&[]),
        ),
        (
            "saturation_end_softness",
            PropertyValue::Float(20.0),
            with_primary(&[("saturation_end_threshold", PropertyValue::Float(50.0))]),
        ),
        (
            "luminance_start_threshold",
            PropertyValue::Float(50.0),
            with_primary(&[]),
        ),
        (
            "luminance_start_softness",
            PropertyValue::Float(20.0),
            with_primary(&[("luminance_start_threshold", PropertyValue::Float(50.0))]),
        ),
        (
            "luminance_end_threshold",
            PropertyValue::Float(50.0),
            with_primary(&[]),
        ),
        (
            "luminance_end_softness",
            PropertyValue::Float(20.0),
            with_primary(&[("luminance_end_threshold", PropertyValue::Float(50.0))]),
        ),
        (
            "soften",
            PropertyValue::Float(1.0),
            with_primary(&[("hue_end_threshold", PropertyValue::Float(30.0))]),
        ),
        (
            "edge_thinning",
            PropertyValue::Float(100.0),
            with_primary(&[
                ("hue_end_threshold", PropertyValue::Float(30.0)),
                ("hue_end_softness", PropertyValue::Float(20.0)),
            ]),
        ),
        (
            "invert",
            enum_value("invert_limit_color"),
            with_primary(&[]),
        ),
    ]
}

fn stage_b_frame() -> [[f32; 4]; 12] {
    [
        [0.9, 0.1, 0.1, 1.0],    // red: hue 0
        [0.8, 0.7, 0.1, 1.0],    // yellow: hue 0.143, luminance 0.404
        [0.8, 1.2, 0.2, 1.0],    // bright yellow-green: hue 0.233, luminance 0.510
        [0.1, 0.8, 0.1, 1.0],    // green: hue 0.333
        [0.1, 0.2, 0.9, 1.0],    // blue: hue 0.646
        [0.1, 0.7, 0.8, 1.0],    // cyan: hue 0.524
        [0.8, 0.1, 0.7, 1.0],    // magenta: hue 0.857
        [0.4, 0.5, 0.45, 1.0],   // low saturation 0.20, hue 0.417
        [0.3, 0.5, 0.35, 1.0],   // saturation 0.40, hue 0.375
        [0.2, 0.5, 0.3, 1.0],    // saturation 0.60, hue 0.389
        [0.8, 0.8, 0.8, 1.0],    // grey: saturation 0, hue 0
        [0.03, 0.30, 0.06, 1.0], // boundary witness for soften/edge (greenish)
    ]
}

#[test]
fn every_stage_b_control_is_effective_on_pixels_and_changes_graph_hash_and_op() {
    let cases = stage_b_effective_controls();
    assert_eq!(
        cases.iter().map(|(control, _, _)| *control).collect::<Vec<_>>(),
        THREE_WAY_COLOR_STAGE_B_PARAMETER_IDS,
        "one effective case per Stage B control in workbook order"
    );
    let frame = stage_b_frame();
    for (control, value, companions) in cases {
        let mut parameters: Vec<(&str, PropertyValue)> = companions.to_vec();
        let base = fresh(&parameters);
        parameters.push((control, value));
        let variant = fresh(&parameters);

        let base_output = run_frame(&base, &frame, 12, 1);
        let variant_output = run_frame(&variant, &frame, 12, 1);
        assert_ne!(
            variant_output, base_output,
            "{control} must change at least one pixel of the effective frame"
        );

        let base_grade = node_grade(&base, tt(0));
        let variant_grade = node_grade(&variant, tt(0));
        assert_ne!(
            grade_hash_bytes(&variant_grade),
            grade_hash_bytes(&base_grade),
            "{control} must change hash_state bits"
        );
        assert_ne!(
            variant_grade.semantic_fingerprint(),
            base_grade.semantic_fingerprint(),
            "{control} must change the semantic fingerprint"
        );
        assert!(
            !variant_grade.is_identity(),
            "witness primary is non-neutral"
        );

        let base_ops = built_graph(&base);
        let variant_ops = built_graph(&variant);
        let variant_op = graph_ops(&variant_ops)
            .into_iter()
            .find(|op| matches!(op, EffectRenderOp::ThreeWayColor { .. }))
            .unwrap_or_else(|| panic!("{control} variant must emit the three-way op"));
        let base_op = graph_ops(&base_ops)
            .into_iter()
            .find(|op| matches!(op, EffectRenderOp::ThreeWayColor { .. }))
            .unwrap_or_else(|| panic!("{control} base must emit the three-way op"));
        assert_ne!(
            op_hash_bytes(variant_op),
            op_hash_bytes(base_op),
            "{control} must change the op hash payload"
        );
        assert_eq!(shape_tag(variant_op), 203);
        assert_eq!(op_hash_bytes(variant_op)[0], 203);
    }
}

#[test]
fn every_stage_a_control_is_effective_on_pixels_and_changes_graph_hash_and_op() {
    let cases = effective_controls();
    assert_eq!(
        cases.iter().map(|(control, _, _)| *control).collect::<Vec<_>>(),
        THREE_WAY_COLOR_STAGE_A_PARAMETER_IDS,
        "one effective case per Stage A control in workbook order"
    );
    let frame = [
        [0.08_f32, 0.12, 0.2, 1.0], // shadow zone
        [0.3_f32, 0.5, 0.7, 1.0],   // midtone zone
        [0.85_f32, 0.8, 0.7, 1.0],  // highlight zone
        [0.35_f32, 0.25, 0.2, 1.0], // shadow feather band
    ];
    for (control, value, companions) in cases {
        let mut parameters: Vec<(&str, PropertyValue)> = companions.to_vec();
        let base = fresh(&parameters);
        parameters.push((control, value));
        let variant = fresh(&parameters);

        let base_output = run_frame(&base, &frame, 4, 1);
        let variant_output = run_frame(&variant, &frame, 4, 1);
        assert_ne!(
            variant_output, base_output,
            "{control} must change at least one pixel of the effective frame"
        );

        let base_grade = node_grade(&base, tt(0));
        let variant_grade = node_grade(&variant, tt(0));
        assert_ne!(
            grade_hash_bytes(&variant_grade),
            grade_hash_bytes(&base_grade),
            "{control} must change hash_state bits"
        );
        assert_ne!(
            variant_grade.semantic_fingerprint(),
            base_grade.semantic_fingerprint(),
            "{control} must change the semantic fingerprint"
        );

        let base_ops = built_graph(&base);
        let variant_ops = built_graph(&variant);
        assert!(
            graph_ops(&variant_ops)
                .iter()
                .any(|op| matches!(op, EffectRenderOp::ThreeWayColor { .. })),
            "{control} variant must emit the three-way op"
        );
        if let Some(base_op) = graph_ops(&base_ops)
            .into_iter()
            .find(|op| matches!(op, EffectRenderOp::ThreeWayColor { .. }))
        {
            let variant_op = graph_ops(&variant_ops)
                .into_iter()
                .find(|op| matches!(op, EffectRenderOp::ThreeWayColor { .. }))
                .expect("variant op");
            assert_ne!(
                op_hash_bytes(variant_op),
                op_hash_bytes(base_op),
                "{control} must change the op hash payload"
            );
            assert_eq!(shape_tag(variant_op), 203);
            assert_eq!(op_hash_bytes(variant_op)[0], 203);
        }
    }
}

#[test]
fn serialization_round_trip_animation_and_exact_time_hash_and_pixels() {
    let static_node = fresh(&[
        ("black_balance", color(0.1, 0.05, 0.02)),
        ("master_hue_angle", PropertyValue::Float(30.0)),
        ("input_gray_picker", color(0.4, 0.45, 0.47)),
        ("output_black_level", PropertyValue::Float(10.0)),
        ("hue_start_threshold", PropertyValue::Float(20.0)),
        ("hue_end_softness", PropertyValue::Float(15.0)),
        ("soften", PropertyValue::Float(1.0)),
        ("edge_thinning", PropertyValue::Float(40.0)),
        ("invert", enum_value("invert_mask")),
    ]);
    let wire = serde_json::to_vec(&static_node).expect("serialize three-way node");
    let reopened: EffectNode = serde_json::from_slice(&wire).expect("reopen three-way node");
    assert_eq!(reopened.properties.iter().count(), 55);
    assert_eq!(reopened, static_node);
    assert_eq!(signature(&reopened), signature(&static_node));
    let pixels = [
        [0.2_f32, 0.4, 0.8, 0.5],
        [0.9, 0.1, 0.3, 1.0],
        [0.05, 0.06, 0.07, 0.25],
        [-0.2, 1.5, 0.4, 1.0],
    ];
    assert_eq!(
        run_frame(&reopened, &pixels, 4, 1),
        run_frame(&static_node, &pixels, 4, 1)
    );

    // A single animated primary control: master_saturation 100 -> 0 over ten
    // frames. At exact times the grade carries the interpolated value, the op
    // hash changes, and t=0 still elides to the identity with no op.
    let mut animated = fresh(&[]);
    let path = parameter_path("master_saturation");
    animated
        .properties
        .set_keyframe(&path, Keyframe::linear(tt(0), PropertyValue::Float(100.0)))
        .expect("saturation start key");
    animated
        .properties
        .set_keyframe(&path, Keyframe::linear(tt(10), PropertyValue::Float(0.0)))
        .expect("saturation end key");
    let times = [tt(0), tt(5), tt(10)];
    let grades = times.iter().map(|time| node_grade(&animated, *time)).collect::<Vec<_>>();
    assert_eq!(grades[0].parameters().master_saturation, 100.0);
    assert_eq!(grades[1].parameters().master_saturation, 50.0);
    assert_eq!(grades[2].parameters().master_saturation, 0.0);
    assert!(grades[0].is_identity());
    assert!(!grades[1].is_identity());
    assert!(!grades[2].is_identity());
    assert!(graph_ops(&built_graph(&animated)).is_empty());

    let outputs = times
        .iter()
        .map(|time| run_frame_at(&animated, &pixels, 4, 1, *time))
        .collect::<Vec<_>>();
    let signatures = times.iter().map(|time| signature_at(&animated, *time)).collect::<Vec<_>>();
    assert_ne!(signatures[0], signatures[1]);
    assert_ne!(signatures[1], signatures[2]);
    assert_ne!(outputs[0], outputs[1]);
    assert_ne!(outputs[1], outputs[2]);
    assert_eq!(outputs[0], run_frame(&fresh(&[]), &pixels, 4, 1));

    // The mid-animation output is exactly the static half-saturation grade
    // (same parameters, op hash and pixels at t=5).
    let static_half = fresh(&[("master_saturation", PropertyValue::Float(50.0))]);
    assert_eq!(outputs[1], run_frame(&static_half, &pixels, 4, 1));
    let static_half_graph = built_graph(&static_half);
    let static_op = graph_ops(&static_half_graph).into_iter().next().expect("static op");
    let animated_mid_op = EffectRenderOp::ThreeWayColor { grade: grades[1] };
    let animated_end_op = EffectRenderOp::ThreeWayColor { grade: grades[2] };
    assert_eq!(op_hash_bytes(&animated_mid_op), op_hash_bytes(static_op));
    assert_ne!(
        op_hash_bytes(&animated_mid_op),
        op_hash_bytes(&animated_end_op)
    );
    assert_eq!(shape_tag(&animated_mid_op), 203);
    assert_eq!(op_hash_bytes(&animated_mid_op)[0], 203);

    // A Stage B Float is animatable: animate soften 0 -> 2 px over ten frames
    // while the primary desaturates a hue-limited selection. Exact-time grades
    // carry interpolated softness, op hashes and pixels change, and the static
    // mid-frame grade reproduces t=5 bit-for-bit.
    let mut animated_soften = fresh(&[
        ("master_saturation", PropertyValue::Float(0.0)),
        ("hue_end_threshold", PropertyValue::Float(60.0)),
    ]);
    let soften_path = parameter_path("soften");
    animated_soften
        .properties
        .set_keyframe(
            &soften_path,
            Keyframe::linear(tt(0), PropertyValue::Float(0.0)),
        )
        .expect("soften start key");
    animated_soften
        .properties
        .set_keyframe(
            &soften_path,
            Keyframe::linear(tt(10), PropertyValue::Float(2.0)),
        )
        .expect("soften end key");
    let soften_grades =
        times.iter().map(|time| node_grade(&animated_soften, *time)).collect::<Vec<_>>();
    assert_eq!(soften_grades[0].parameters().soften, 0.0);
    assert_eq!(soften_grades[1].parameters().soften, 1.0);
    assert_eq!(soften_grades[2].parameters().soften, 2.0);
    let soften_outputs = times
        .iter()
        .map(|time| run_frame_at(&animated_soften, &pixels, 4, 1, *time))
        .collect::<Vec<_>>();
    let static_no_soften = fresh(&[
        ("master_saturation", PropertyValue::Float(0.0)),
        ("hue_end_threshold", PropertyValue::Float(60.0)),
    ]);
    assert_eq!(
        soften_outputs[0],
        run_frame(&static_no_soften, &pixels, 4, 1),
        "t=0 soften equals the same non-spatial range selection"
    );
    assert_ne!(soften_outputs[0], soften_outputs[1]);
    assert_ne!(soften_outputs[1], soften_outputs[2]);
    let static_one = fresh(&[
        ("master_saturation", PropertyValue::Float(0.0)),
        ("hue_end_threshold", PropertyValue::Float(60.0)),
        ("soften", PropertyValue::Float(1.0)),
    ]);
    assert_eq!(soften_outputs[1], run_frame(&static_one, &pixels, 4, 1));
    let static_one_op = graph_ops(&built_graph(&static_one))
        .into_iter()
        .next()
        .expect("static soften op")
        .clone();
    assert_eq!(
        op_hash_bytes(&EffectRenderOp::ThreeWayColor { grade: soften_grades[1] }),
        op_hash_bytes(&static_one_op)
    );
    // Invert is non-animatable in the fresh schema.
    assert!(
        !instantiate_effect_node(EffectType::ColorWheel)
            .expect("fresh ColorWheel")
            .properties
            .property(&parameter_path("invert"))
            .expect("invert row")
            .descriptor
            .schema
            .is_animatable
    );
}

#[test]
fn placement_namespacing_keeps_parameter_ids_signature_pixels_and_validation() {
    let unplaced = fresh(&[
        ("master_saturation", PropertyValue::Float(30.0)),
        ("master_hue_angle", PropertyValue::Float(20.0)),
        ("input_gray_picker", color(0.4, 0.45, 0.47)),
    ]);
    let mut placed = unplaced.clone();
    placed.instantiate_for_clip("三向色轮".to_owned());
    assert!(
        placed.properties.iter().all(|(stored_path, _)| {
            !stored_path.starts_with("effect.color_wheel.")
                || stored_path.contains(&placed.id.to_string())
        }),
        "clip placement must namespace authoring paths"
    );
    assert_eq!(
        placed
            .properties
            .iter()
            .filter(|(_, property)| property.descriptor.parameter_id()
                == &parameter_id("master_saturation"))
            .count(),
        1
    );
    assert_eq!(placed.properties.iter().count(), 55);
    let placed_grade = node_grade(&placed, tt(0));
    let unplaced_grade = node_grade(&unplaced, tt(0));
    assert_eq!(
        placed_grade.semantic_fingerprint(),
        unplaced_grade.semantic_fingerprint(),
        "placement must not change semantic identity"
    );
    assert_eq!(
        grade_hash_bytes(&placed_grade),
        grade_hash_bytes(&unplaced_grade)
    );
    assert_eq!(signature(&placed), signature(&unplaced));
    let pixels = [
        [0.2_f32, 0.4, 0.8, 0.5],
        [0.3, 0.5, 0.7, 1.0],
        [0.9, 0.2, 0.1, 0.25],
    ];
    assert_eq!(
        run_frame(&placed, &pixels, 3, 1),
        run_frame(&unplaced, &pixels, 3, 1)
    );
    let definition = effect_definition(&EffectType::ColorWheel).expect("definition");
    crate::prepared::validate_effect_schema_in_project(&placed, &definition, None)
        .expect("placed fresh three-way bag validates");
    crate::prepared::validate_effect_schema_in_project(&unplaced, &definition, None)
        .expect("unplaced fresh three-way bag validates");

    // Editing the placed row by definition-stable parameter id still resolves.
    let mut edited = placed.clone();
    edited
        .set_static_value_by_parameter(
            &parameter_id("master_hue_angle"),
            PropertyValue::Float(70.0),
        )
        .expect("edit placed hue angle");
    assert_ne!(signature(&edited), signature(&placed));
    assert_ne!(
        run_frame(&edited, &pixels, 3, 1),
        run_frame(&placed, &pixels, 3, 1)
    );

    let malformed = remove_parameter(&unplaced, "gain");
    let mut placed_malformed = malformed.clone();
    placed_malformed.instantiate_for_clip("Trim".to_owned());
    assert_build_invalid(&placed_malformed, "gain");
}

#[test]
fn fresh_op_tags_cost_scratch_gpu_admission_and_names_are_exact() {
    let node = fresh(&[
        ("master_hue_angle", PropertyValue::Float(30.0)),
        ("input_gray_level", PropertyValue::Float(1.4)),
    ]);
    let graph = built_graph(&node);
    let operations = graph_ops(&graph);
    assert_eq!(operations.len(), 1);
    let op = operations[0];
    assert!(matches!(op, EffectRenderOp::ThreeWayColor { .. }));
    assert_eq!(shape_tag(op), 203, "shape tag 203");
    assert_eq!(op_hash_bytes(op)[0], 203, "hash tag 203");
    assert_eq!(op.estimated_cost(), 8);
    assert_eq!(
        crate::adjustment::render_op_tile_scratch_bytes(op, 16, 9),
        0
    );
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(op), 0);
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frame_upper_bound(op),
        1
    );
    assert!(
        crate::adjustment::render_op_f32_scratch_frame_upper_bound(op)
            <= crate::THREE_WAY_COLOR_MAX_MASK_PLANES,
        "reserved two f32 planes fit the declared ceiling"
    );
    let pass = crate::gpu_pipeline::spatial_pass_for(op).expect("three-way GPU stage");
    assert_eq!(pass.name(), "three_way_color");
    assert_eq!((pass.horizontal_halo(), pass.vertical_halo()), (0, 0));
    assert!(
        matches!((&pass,op),(crate::EffectGpuSpatialPass::ThreeWayColor{grade:device},EffectRenderOp::ThreeWayColor{grade}) if device.as_ref()==grade)
    );
    assert_eq!(
        crate::execution::effect_render_op_name(op),
        "three_way_color"
    );
    assert_eq!(crate::gpu_plan::operation_name(op), "three_way_color");
    assert_eq!(
        crate::temporal_execution::render_op_name(op),
        "three_way_color"
    );
    for consumed in [
        1u8, 11, 12, 14, 15, 188, 189, 195, 196, 197, 198, 199, 200, 201, 202,
    ] {
        assert_ne!(op_hash_bytes(op)[0], consumed, "203 is the next free tag");
    }
    assert!(matches!(
        crate::gpu_plan::lower_point_op(crate::EffectGraphNodeId(0), op)
            .expect_err("three-way op requires a dedicated stage"),
        crate::EffectGpuPlanBlocker::UnsupportedOperation { op: "three_way_color", .. }
    ));
    let op_node = graph
        .nodes
        .iter()
        .find(|node| {
            matches!(
                &node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::ThreeWayColor { .. }, .. }
                    | EffectGraphNodeKind::DomainEffect {
                        op: EffectRenderOp::ThreeWayColor { .. },
                        ..
                    }
            )
        })
        .expect("ThreeWayColor graph node");
    assert_eq!(
        crate::heterogeneous_execution::cpu_node_scratch_frames(op_node)
            .expect("scratch accounting"),
        0,
        "pointwise three-way grading requires no mask storage"
    );

    // Refinement retains the original identity and adds two scalar planes.
    let spatial_node = fresh(&[
        ("master_hue_angle", PropertyValue::Float(30.0)),
        ("soften", PropertyValue::Float(2.0)),
        ("edge_thinning", PropertyValue::Float(50.0)),
        ("invert", enum_value("invert_mask")),
    ]);
    let spatial_graph = built_graph(&spatial_node);
    let spatial_op = graph_ops(&spatial_graph)[0];
    assert_eq!(shape_tag(spatial_op), 203);
    assert_eq!(op_hash_bytes(spatial_op)[0], 203);
    assert_eq!(spatial_op.estimated_cost(), THREE_WAY_COLOR_ESTIMATED_COST);
    assert_eq!(
        crate::adjustment::render_op_tile_scratch_bytes(spatial_op, 16, 9),
        0
    );
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(spatial_op),
        1
    );
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frame_upper_bound(spatial_op),
        1
    );
    let pass = crate::gpu_pipeline::spatial_pass_for(spatial_op).expect("three-way GPU stage");
    assert_eq!(pass.name(), "three_way_color");
    assert_eq!((pass.horizontal_halo(), pass.vertical_halo()), (3, 3));
    assert!(
        matches!((&pass,spatial_op),(crate::EffectGpuSpatialPass::ThreeWayColor{grade:device},EffectRenderOp::ThreeWayColor{grade}) if device.as_ref()==grade)
    );
    assert!(matches!(
        crate::gpu_plan::lower_point_op(crate::EffectGraphNodeId(0), spatial_op)
            .expect_err("spatial three-way op requires a dedicated stage"),
        crate::EffectGpuPlanBlocker::UnsupportedOperation { op: "three_way_color", .. }
    ));
    let spatial_op_node = spatial_graph
        .nodes
        .iter()
        .find(|node| {
            matches!(
                &node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::ThreeWayColor { .. }, .. }
                    | EffectGraphNodeKind::DomainEffect {
                        op: EffectRenderOp::ThreeWayColor { .. },
                        ..
                    }
            )
        })
        .expect("spatial ThreeWayColor graph node");
    assert_eq!(
        crate::heterogeneous_execution::cpu_node_scratch_frames(spatial_op_node)
            .expect("spatial scratch accounting"),
        1
    );

    let compiled = compile_clip_effect_graph(std::slice::from_ref(&node), &[], tt(0), WS)
        .expect("compile fresh three-way");
    assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
    assert!(!compiled.requires_primary_temporal_execution());
    assert!(compiled
        .execution_envelope()
        .admit_single_frame_backend(
            EffectProcessingBackend::Cpu,
            EffectWorkingPrecision::Float32
        )
        .is_ok());
    compiled
        .execution_envelope()
        .admit_single_frame_backend(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32,
        )
        .expect("GPU Float32 three-way contract");
    assert!(
        crate::lower_effect_graph_to_gpu_plan(&compiled).is_err(),
        "the fused point planner cannot execute a spatial stage"
    );
    let refined =
        compile_clip_effect_graph(&[spatial_node], &[], tt(0), WS).expect("compile secondary");
    for (graph, halo) in [(&compiled, 0), (&refined, 3)] {
        let pipeline =
            crate::lower_effect_graph_to_gpu_pipeline(graph).expect("three-way GPU pipeline");
        let [crate::EffectGpuStage::Spatial { pass, .. }] = pipeline.stages() else {
            panic!("expected one three-way spatial stage")
        };
        assert_eq!(pass.name(), "three_way_color");
        assert_eq!((pass.horizontal_halo(), pass.vertical_halo()), (halo, halo));
    }
    let contract = compiled.stage_bindings()[0].contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
    assert_eq!(contract.roi_propagation, EffectRoiPropagation::FullFrame);
    assert_eq!(contract.determinism, EffectDeterminism::Deterministic);
    assert_eq!(
        contract.temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert_eq!(contract.state_model, crate::EffectStateModel::Stateless);
    assert_eq!(
        contract.resource_lifetime,
        crate::EffectResourceLifetime::Frame
    );
    assert_eq!(contract.topology, EffectGraphTopology::LinearChain);
    // Exact op requirements used by the per-node planner.
    let requirements = crate::graph::render_op_requirements(op);
    assert_eq!(
        requirements.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
    assert_eq!(
        requirements.roi_from_effect_input,
        EffectRoiPropagation::FullFrame
    );
    assert_eq!(requirements.determinism, EffectDeterminism::Deterministic);
    assert_eq!(
        requirements.temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );

    // U8 compiled route refuses; raw RGBA8 op refuses with the op name and
    // requires_float32 without touching the destination.
    assert!(
        crate::apply_compiled_effect_graph(&[0u8; 4], 1, 1, &compiled, 0).is_err(),
        "compiled U8 route refuses the Float32 op"
    );
    let mut u8_buffer = vec![37_u8; 4];
    match crate::adjustment::apply_render_op(&mut u8_buffer, 1, 1, op, 0)
        .expect_err("three-way must refuse RGBA8")
    {
        crate::EffectExecutionError::InvalidRenderParameter { op, parameter } => {
            assert_eq!(op, "three_way_color");
            assert_eq!(parameter, "requires_float32");
        }
        other => panic!("unexpected U8 error: {other:?}"),
    }
    assert_eq!(u8_buffer, vec![37_u8; 4]);

    // The definition/universe counts keep the additive promise: 191 effects
    // (COL-01 later adds the 191st), no new EffectType here,
    // no new point kind or spatial pass.
    let builtin_effects = effect_library_types()
        .into_iter()
        .filter(|effect_type| effect_type.key().starts_with("builtin."))
        .collect::<Vec<_>>();
    assert_eq!(builtin_effects.len(), crate::EXPECTED_BUILTIN_COUNT);
    assert_eq!(
        builtin_effects.iter().filter(|kind| *kind == &EffectType::ColorWheel).count(),
        1
    );
    assert_eq!(EffectType::ColorWheel.key(), "builtin.color_wheel");
    assert_eq!(EffectType::ColorWheel.property_namespace(), "color_wheel");
    assert_eq!(EffectType::ColorWheel.display_name(), "Primaries");
    let definition = effect_definition(&EffectType::ColorWheel).expect("definition");
    assert_eq!(
        definition.execution_contract().topology,
        EffectGraphTopology::LinearChain
    );
    assert_eq!(
        definition.execution_contract().execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
    assert_eq!(
        definition.execution_contract().roi_propagation,
        EffectRoiPropagation::FullFrame
    );
}

#[test]
fn cpu_graph_kernel_parity_alpha_nonfinite_and_checkpoint_cancellation() {
    let node = fresh(&[
        ("master_hue_angle", PropertyValue::Float(37.0)),
        ("master_balance_magnitude", PropertyValue::Float(55.0)),
        ("master_balance_gain", PropertyValue::Float(73.0)),
        ("master_balance_angle", PropertyValue::Float(210.0)),
        ("master_saturation", PropertyValue::Float(130.0)),
        ("shadow_threshold", PropertyValue::Float(90.0)),
        ("shadow_softness", PropertyValue::Float(30.0)),
        ("highlight_threshold", PropertyValue::Float(190.0)),
        ("highlight_softness", PropertyValue::Float(40.0)),
        ("shadow_hue_angle", PropertyValue::Float(-40.0)),
        ("shadow_saturation", PropertyValue::Float(70.0)),
        ("midtone_balance_magnitude", PropertyValue::Float(35.0)),
        ("midtone_balance_angle", PropertyValue::Float(120.0)),
        ("midtone_saturation", PropertyValue::Float(85.0)),
        ("highlight_hue_angle", PropertyValue::Float(70.0)),
        ("highlight_saturation", PropertyValue::Float(60.0)),
        ("input_black_level", PropertyValue::Float(20.0)),
        ("input_gray_level", PropertyValue::Float(1.3)),
        ("input_gray_picker", color(0.42, 0.47, 0.5)),
        ("input_white_level", PropertyValue::Float(240.0)),
        ("output_black_level", PropertyValue::Float(12.0)),
        ("output_white_level", PropertyValue::Float(244.0)),
    ]);
    let grade = node_grade(&node, tt(0));
    let (width, height) = (9_usize, 7_usize);
    let mut pixels = Vec::with_capacity(width * height);
    for row in 0..height {
        for column in 0..width {
            let u = column as f32 / (width - 1) as f32;
            let v = row as f32 / (height - 1) as f32;
            let pixel = if (column, row) == (0, 0) {
                [0.7, 0.3, 0.2, 0.0]
            } else if (column, row) == (8, 6) {
                [1.6, 0.4, -0.2, 0.35]
            } else if (column, row) == (4, 3) {
                [-0.25, 0.1, 1.5, 1.0]
            } else {
                [
                    0.05 + 1.7 * u,
                    0.08 + 1.3 * (1.0 - v),
                    0.04 + 1.1 * ((u + v) * 0.5),
                    (0.2 + 0.8 * u).clamp(0.0, 1.0),
                ]
            };
            pixels.push(pixel);
        }
    }

    let mut kernel_pixels = pixels.clone();
    crate::apply_three_way_color_rgba_f32_controlled(
        &mut kernel_pixels,
        width,
        height,
        &grade,
        &mut || Ok::<(), ()>(()),
    )
    .expect("direct kernel");
    let graph_output = run_frame(&node, &pixels, width as u32, height as u32);
    for (index, (source, graph_pixel)) in pixels.iter().zip(graph_output.iter()).enumerate() {
        assert_eq!(
            graph_pixel.map(f32::to_bits),
            kernel_pixels[index].map(f32::to_bits),
            "graph/kernel parity at {index}"
        );
        assert_eq!(
            graph_pixel[3].to_bits(),
            source[3].to_bits(),
            "alpha at {index}"
        );
        if source[3] <= 0.0 {
            assert_eq!(graph_pixel.map(f32::to_bits), source.map(f32::to_bits));
        }
        assert!(graph_pixel[..3].iter().all(|channel| channel.is_finite()));
    }
    assert_eq!(
        graph_output[0].map(f32::to_bits),
        pixels[0].map(f32::to_bits)
    );
    assert_ne!(
        graph_output[8 * 7 - 1],
        pixels[8 * 7 - 1],
        "extended-range pixel transforms"
    );

    // Raw controlled op accepts non-finite/ineligible RGB without panicking and
    // preserves the ineligible pixels bit-for-bit, matching the direct kernel.
    let op = graph_ops(&built_graph(&node)).into_iter().next().expect("op").clone();
    let nonfinite = vec![
        [f32::NAN, 0.3, 0.2, 1.0],
        [f32::INFINITY, 0.3, 0.2, 0.6],
        [0.2, 0.3, 0.4, f32::NAN],
        [0.2, 0.3, 0.4, 0.0],
        [0.5, 0.6, 0.7, 0.5],
    ];
    let mut expected_nonfinite = nonfinite.clone();
    crate::apply_three_way_color_rgba_f32_controlled(
        &mut expected_nonfinite,
        5,
        1,
        &grade,
        &mut || Ok::<(), ()>(()),
    )
    .expect("direct kernel over nonfinite samples");
    let mut working_nonfinite = nonfinite.clone();
    let supported = crate::adjustment::apply_render_op_f32_controlled(
        &mut working_nonfinite,
        5,
        1,
        ImageSampling::UNIT_SQUARE,
        &op,
        0,
        &mut || Ok::<(), ()>(()),
    )
    .expect("controlled op accepts ineligible RGB without panicking");
    assert!(supported);
    assert_eq!(
        working_nonfinite
            .iter()
            .map(|pixel| pixel.map(f32::to_bits))
            .collect::<Vec<_>>(),
        expected_nonfinite
            .iter()
            .map(|pixel| pixel.map(f32::to_bits))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        working_nonfinite[0].map(f32::to_bits),
        nonfinite[0].map(f32::to_bits)
    );
    assert_eq!(
        working_nonfinite[1].map(f32::to_bits),
        nonfinite[1].map(f32::to_bits)
    );
    assert_eq!(
        working_nonfinite[2].map(f32::to_bits),
        nonfinite[2].map(f32::to_bits)
    );
    assert_eq!(
        working_nonfinite[3].map(f32::to_bits),
        nonfinite[3].map(f32::to_bits)
    );
    assert!(working_nonfinite[4].iter().all(|channel| channel.is_finite()));
    // The public graph view still rejects non-finite frame samples first.
    let compiled =
        compile_clip_effect_graph(std::slice::from_ref(&node), &[], tt(0), WS).expect("compile");
    let view = EffectFloatFrameView::new(
        EffectFrameExtent::new(5, 1),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        ImageSampling::UNIT_SQUARE,
        &nonfinite,
    );
    assert!(apply_compiled_effect_graph_rgba_f32(view, &compiled, 0).is_err());

    // Cooperative cancellation through the controlled op: entry succeeds, the
    // first chunk checkpoint cancels and the error propagates unchanged.
    let mut working = pixels.clone();
    let mut calls = 0_usize;
    let result = crate::adjustment::apply_render_op_f32_controlled(
        &mut working,
        width as u32,
        height as u32,
        ImageSampling::UNIT_SQUARE,
        &op,
        0,
        &mut || {
            calls += 1;
            if calls >= 2 {
                Err("cancel")
            } else {
                Ok(())
            }
        },
    );
    assert!(result.is_err(), "second checkpoint must cancel the op");
    assert_eq!(calls, 2);
}

#[test]
fn three_way_color_uses_the_image_gpu_pipeline_and_respects_the_mixed_partition() {
    use crate::{
        EffectExecutionEnvironment, EffectExecutionLane, EffectExecutionLaneId,
        EffectExecutionTransfer, EffectGraphExecutionBudget, EffectGraphExecutionRequest,
        EffectValueResidency, PreparedHeterogeneousEffectWork,
    };
    const CPU_LANE: EffectExecutionLaneId = EffectExecutionLaneId::new(1);
    const GPU_LANE: EffectExecutionLaneId = EffectExecutionLaneId::new(2);
    let environment = EffectExecutionEnvironment::new(
        Arc::from([
            EffectExecutionLane::new(
                CPU_LANE,
                EffectProcessingBackend::Cpu,
                crate::EffectWorkingPrecisions::FLOAT32,
                10,
            ),
            EffectExecutionLane::new(
                GPU_LANE,
                EffectProcessingBackend::Gpu,
                crate::EffectWorkingPrecisions::FLOAT32,
                1,
            ),
        ]),
        Arc::from([
            EffectExecutionTransfer::new(
                CPU_LANE,
                EffectWorkingPrecision::Float32,
                GPU_LANE,
                EffectWorkingPrecision::Float32,
                2,
            ),
            EffectExecutionTransfer::new(
                GPU_LANE,
                EffectWorkingPrecision::Float32,
                CPU_LANE,
                EffectWorkingPrecision::Float32,
                3,
            ),
        ]),
    )
    .expect("environment");
    let extent = EffectFrameExtent::new(3, 2);
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    let request = EffectGraphExecutionRequest::new(
        extent,
        EffectValueResidency::new(CPU_LANE, format),
        EffectValueResidency::new(GPU_LANE, format),
        EffectGraphExecutionBudget::new(
            512 * 1024 * 1024,
            512 * 1024 * 1024,
            1024 * 1024 * 1024,
            128,
            256,
        ),
    );
    let node = fresh(&[("master_saturation", PropertyValue::Float(40.0))]);
    let compiled = compile_clip_effect_graph(std::slice::from_ref(&node), &[], tt(0), WS)
        .expect("compile fresh three-way");
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&compiled).unwrap();
    let [crate::EffectGpuStage::Spatial {
        pass: crate::EffectGpuSpatialPass::ThreeWayColor { .. },
        node_id,
    }] = pipeline.stages()
    else {
        panic!("the complete image graph must lower to one device grade")
    };
    let full = compiled.plan_heterogeneous_execution(&environment, request).unwrap();
    assert!(full.steps().iter().any(|step| matches!(
        step,
        crate::EffectGraphExecutionStep::Dispatch {
            node,
            backend: EffectProcessingBackend::Gpu,
            ..
        } if node == node_id
    )));
    // The mixed executor reserves its suffix for point and graph-local
    // kernels. Ordinary image passes stay in its scalar prefix.
    let work = PreparedHeterogeneousEffectWork::prepare(compiled, &environment, request)
        .expect("fresh three-way graph prepares for the heterogeneous runtime");
    assert_eq!(work.cpu_nodes(), [*node_id]);
    assert!(work.gpu_suffix().node_ids().is_empty());
    assert!(work.gpu_suffix().steps().is_empty());
}

fn stage_b_probe_frame() -> Vec<[f32; 4]> {
    (0..40)
        .map(|index| {
            let x = index % 8;
            let y = index / 8;
            let r = 0.05 + 0.85 * ((x * 7 + y * 3) % 11) as f32 / 10.0;
            let g = 0.05 + 0.85 * ((x * 5 + y * 7 + 2) % 13) as f32 / 12.0;
            let b = 0.05 + 0.85 * ((x * 3 + y * 11 + 5) % 9) as f32 / 8.0;
            [r, g, b, 1.0]
        })
        .collect()
}

fn rich_primary_parameters() -> Vec<(&'static str, PropertyValue)> {
    vec![
        ("black_balance", color(0.05, 0.02, 0.01)),
        ("gray_balance", color(0.3, 0.35, 0.4)),
        ("white_balance", color(0.95, 0.9, 0.85)),
        ("input_black_level", PropertyValue::Float(20.0)),
        ("input_gray_level", PropertyValue::Float(1.2)),
        ("input_white_level", PropertyValue::Float(240.0)),
        ("input_gray_picker", color(0.45, 0.47, 0.5)),
        ("master_hue_angle", PropertyValue::Float(30.0)),
        ("master_balance_magnitude", PropertyValue::Float(40.0)),
        ("master_balance_angle", PropertyValue::Float(120.0)),
        ("master_saturation", PropertyValue::Float(130.0)),
        ("shadow_hue_angle", PropertyValue::Float(-30.0)),
        ("shadow_saturation", PropertyValue::Float(70.0)),
        ("midtone_balance_magnitude", PropertyValue::Float(35.0)),
        ("midtone_balance_angle", PropertyValue::Float(80.0)),
        ("highlight_saturation", PropertyValue::Float(60.0)),
        ("output_black_level", PropertyValue::Float(10.0)),
        ("output_white_level", PropertyValue::Float(240.0)),
    ]
}

fn bits_of(pixels: &[[f32; 4]]) -> Vec<[u32; 4]> {
    pixels.iter().map(|pixel| pixel.map(f32::to_bits)).collect()
}

#[test]
fn incomplete_color_wheel_layouts_are_rejected_even_after_placement_and_reopen() {
    let mut four = fresh(&[]);
    four.properties = Default::default();
    for name in ["gain", "offset", "gamma", "lift"] {
        let value = if name == "offset" {
            glam::Vec3::ZERO
        } else {
            glam::Vec3::ONE
        };
        four.properties.define(
            PropertyDescriptor::new(parameter_path(name), name, PropertyValue::Vec3(value))
                .with_parameter_id(parameter_id(name)),
        );
    }
    let mut old = fresh(&[]);
    for parameter in THREE_WAY_COLOR_INPUT_PARAMETER_IDS {
        old = remove_parameter(&old, parameter);
    }
    let definition = effect_definition(&EffectType::ColorWheel).unwrap();
    for (mut node, n) in [
        (EffectNode::new(EffectType::ColorWheel), 0),
        (four, 4),
        (stage_a_35_bag(), 35),
        (stage_b_50_bag(&[]), 50),
        (old, 53),
    ] {
        assert_eq!(node.properties.iter().count(), n);
        assert_build_invalid(&node, "definition declares 55 parameters");
        node.instantiate_for_clip("Three-way".to_owned());
        let reopened: EffectNode =
            serde_json::from_slice(&serde_json::to_vec(&node).unwrap()).unwrap();
        assert!(
            crate::prepared::validate_effect_schema_in_project(&reopened, &definition, None)
                .is_err()
        );
        assert!(three_way_color_parameters(&reopened, tt(0), WS).is_err());
        assert_build_invalid(&reopened, "missing");
    }
}
#[test]
fn stage_b_invert_limit_color_and_mask_modes_differ_after_refine_and_agree_without() {
    let with_secondary = |invert: &str, soften: f32, edge: f32| {
        fresh(&[
            ("master_saturation", PropertyValue::Float(0.0)),
            ("hue_start_threshold", PropertyValue::Float(10.0)),
            ("hue_end_threshold", PropertyValue::Float(45.0)),
            ("hue_start_softness", PropertyValue::Float(10.0)),
            ("hue_end_softness", PropertyValue::Float(20.0)),
            ("saturation_start_threshold", PropertyValue::Float(10.0)),
            ("saturation_end_threshold", PropertyValue::Float(85.0)),
            ("saturation_start_softness", PropertyValue::Float(15.0)),
            ("luminance_end_threshold", PropertyValue::Float(90.0)),
            ("luminance_start_softness", PropertyValue::Float(10.0)),
            ("soften", PropertyValue::Float(soften)),
            ("edge_thinning", PropertyValue::Float(edge)),
            ("invert", enum_value(invert)),
        ])
    };
    let frame = stage_b_probe_frame();

    // With refine (soften 2 px, edge thinning 60) the three modes are distinct.
    // invert_mask is 1 - refine(m_raw); invert_limit_color is refine(1 - m_raw).
    // Both are complement-symmetric for a box blur + unsharp, so the two
    // refined inversions differ only in f32 evaluation order on this frame;
    // the kernel unit test pins both formulas and the distinct hash/op bytes.
    let none = with_secondary("none", 2.0, 60.0);
    let limit = with_secondary("invert_limit_color", 2.0, 60.0);
    let mask = with_secondary("invert_mask", 2.0, 60.0);
    let out_none = run_frame(&none, &frame, 40, 1);
    let out_limit = run_frame(&limit, &frame, 40, 1);
    let out_mask = run_frame(&mask, &frame, 40, 1);
    assert_ne!(bits_of(&out_none), bits_of(&out_limit));
    assert_ne!(bits_of(&out_none), bits_of(&out_mask));
    assert_ne!(
        bits_of(&out_limit),
        bits_of(&out_mask),
        "with refine the two invert menu entries are not literal aliases (f32 ordering)"
    );

    let grade_none = node_grade(&none, tt(0));
    let grade_limit = node_grade(&limit, tt(0));
    let grade_mask = node_grade(&mask, tt(0));
    assert_eq!(grade_none.parameters().invert, ThreeWayColorInvert::None);
    assert_eq!(
        grade_limit.parameters().invert,
        ThreeWayColorInvert::InvertLimitColor
    );
    assert_eq!(
        grade_mask.parameters().invert,
        ThreeWayColorInvert::InvertMask
    );
    assert_eq!(grade_limit.parameters().invert.as_u8(), 1);
    assert_eq!(grade_mask.parameters().invert.as_u8(), 2);
    assert_ne!(
        grade_limit.semantic_fingerprint(),
        grade_mask.semantic_fingerprint()
    );
    let hashes = [&none, &limit, &mask].map(|node| {
        let ops = built_graph(node);
        let operations = graph_ops(&ops);
        assert_eq!(operations.len(), 1);
        assert_eq!(shape_tag(operations[0]), 203);
        assert_eq!(op_hash_bytes(operations[0])[0], 203);
        op_hash_bytes(operations[0])
    });
    assert_ne!(hashes[0], hashes[1]);
    assert_ne!(hashes[0], hashes[2]);
    assert_ne!(hashes[1], hashes[2]);

    // Without refine both invert modes collapse to the same 1 - m_raw mask
    // and are bit-identical; none differs because it keeps the selection.
    let none_flat = with_secondary("none", 0.0, 0.0);
    let limit_flat = with_secondary("invert_limit_color", 0.0, 0.0);
    let mask_flat = with_secondary("invert_mask", 0.0, 0.0);
    let out_none_flat = run_frame(&none_flat, &frame, 40, 1);
    let out_limit_flat = run_frame(&limit_flat, &frame, 40, 1);
    let out_mask_flat = run_frame(&mask_flat, &frame, 40, 1);
    assert_eq!(
        bits_of(&out_limit_flat),
        bits_of(&out_mask_flat),
        "without refine the two invert modes are numerically identical"
    );
    assert_ne!(bits_of(&out_none_flat), bits_of(&out_limit_flat));
    assert_ne!(
        node_grade(&limit_flat, tt(0)).semantic_fingerprint(),
        node_grade(&mask_flat, tt(0)).semantic_fingerprint(),
        "the two menu entries still hash differently without refine"
    );
}

#[test]
fn stage_b_mask_is_selected_from_original_x0_and_limits_all_primary_corrections() {
    // The primary desaturates green to grey. Selecting from x0 still matches
    // the original green hue, so the green pixel receives the grey correction;
    // a mask computed after correction (grey hue 0) would leave it original.
    let select_green = fresh(&[
        ("master_saturation", PropertyValue::Float(0.0)),
        ("hue_start_threshold", PropertyValue::Float(30.0)),
        ("hue_end_threshold", PropertyValue::Float(40.0)),
    ]);
    let frame = [
        [0.1_f32, 0.8, 0.1, 1.0],
        [0.8, 0.1, 0.1, 1.0],
        [0.5, 0.5, 0.5, 1.0],
    ];
    let output = run_frame(&select_green, &frame, 3, 1);
    let grey = 0.1 * WS.luminance_coefficients()[0]
        + 0.8 * WS.luminance_coefficients()[1]
        + 0.1 * WS.luminance_coefficients()[2];
    for value in &output[0][..3] {
        assert!((*value - grey).abs() <= 1.0e-6);
        assert_eq!(value.to_bits(), grey.to_bits());
    }
    for index in [1_usize, 2] {
        assert_eq!(
            output[index].map(f32::to_bits),
            frame[index].map(f32::to_bits)
        );
    }

    // A fully loaded primary (reference balance, levels + gray picker, four
    // wheel blocks, output levels): selected green pixels equal the full
    // neutral-secondary correction bit-for-bit; unselected red/blue stay
    // bit-original; alpha is untouched.
    let mut full_parameters = rich_primary_parameters();
    let full = fresh(&full_parameters);
    full_parameters.extend([
        ("hue_start_threshold", PropertyValue::Float(30.0)),
        ("hue_end_threshold", PropertyValue::Float(40.0)),
    ]);
    let selected = fresh(&full_parameters);
    let frame = [
        [0.1_f32, 0.8, 0.1, 1.0],
        [0.8, 0.1, 0.1, 1.0],
        [0.1, 0.2, 0.9, 1.0],
        [0.1, 0.8, 0.1, 1.0],
    ];
    let full_output = run_frame(&full, &frame, 4, 1);
    let selected_output = run_frame(&selected, &frame, 4, 1);
    for index in [0_usize, 3] {
        assert_eq!(
            bits_of(&selected_output[index..=index]),
            bits_of(&full_output[index..=index]),
            "selected pixel {index} receives the whole correction"
        );
        assert_eq!(
            selected_output[index][3].to_bits(),
            frame[index][3].to_bits()
        );
    }
    for index in [1_usize, 2] {
        assert_eq!(
            selected_output[index].map(f32::to_bits),
            frame[index].map(f32::to_bits),
            "unselected pixel {index} stays bit-original"
        );
    }
    // The full primary really changed the selected pixels, so the equality
    // above is not trivially the input.
    assert_ne!(bits_of(&full_output), bits_of(&frame));
}

#[test]
fn stage_b_spatial_graph_kernel_parity_alpha_nonfinite_and_checkpoint() {
    let mut parameters = rich_primary_parameters();
    parameters.extend([
        ("hue_start_threshold", PropertyValue::Float(20.0)),
        ("hue_end_threshold", PropertyValue::Float(55.0)),
        ("hue_start_softness", PropertyValue::Float(10.0)),
        ("hue_end_softness", PropertyValue::Float(25.0)),
        ("saturation_start_threshold", PropertyValue::Float(15.0)),
        ("saturation_end_threshold", PropertyValue::Float(90.0)),
        ("saturation_start_softness", PropertyValue::Float(10.0)),
        ("saturation_end_softness", PropertyValue::Float(10.0)),
        ("luminance_start_threshold", PropertyValue::Float(5.0)),
        ("luminance_start_softness", PropertyValue::Float(10.0)),
        ("luminance_end_threshold", PropertyValue::Float(95.0)),
        ("luminance_end_softness", PropertyValue::Float(5.0)),
        ("soften", PropertyValue::Float(3.0)),
        ("edge_thinning", PropertyValue::Float(-40.0)),
        ("invert", enum_value("invert_limit_color")),
    ]);
    let node = fresh(&parameters);
    let grade = node_grade(&node, tt(0));
    let (width, height) = (8_usize, 6_usize);
    let mut pixels = Vec::with_capacity(width * height);
    for row in 0..height {
        for column in 0..width {
            let u = column as f32 / (width - 1) as f32;
            let v = row as f32 / (height - 1) as f32;
            let pixel = if (column, row) == (0, 0) {
                [0.7, 0.3, 0.2, 0.0]
            } else if (column, row) == (7, 5) {
                // Extended but finite so the public graph frame contract
                // accepts it; non-finite samples are exercised through the raw
                // controlled op below (the graph view rejects them first).
                [1.8, 0.2, 0.6, 1.0]
            } else if (column, row) == (4, 3) {
                [-0.25, 0.1, 1.5, 1.0]
            } else {
                [
                    0.05 + 1.7 * u,
                    0.08 + 1.3 * (1.0 - v),
                    0.04 + 1.1 * ((u + v) * 0.5),
                    (0.2 + 0.8 * u).clamp(0.0, 1.0),
                ]
            };
            pixels.push(pixel);
        }
    }

    let mut kernel_pixels = pixels.clone();
    crate::apply_three_way_color_rgba_f32_controlled(
        &mut kernel_pixels,
        width,
        height,
        &grade,
        &mut || Ok::<(), ()>(()),
    )
    .expect("direct spatial kernel");
    let graph_output = run_frame(&node, &pixels, width as u32, height as u32);
    assert_eq!(
        bits_of(&graph_output),
        bits_of(&kernel_pixels),
        "graph and kernel must agree bit-for-bit for the spatial Stage B path"
    );
    for (index, (source, got)) in pixels.iter().zip(graph_output.iter()).enumerate() {
        assert_eq!(
            got[3].to_bits(),
            source[3].to_bits(),
            "alpha at {index} is never written"
        );
        let eligible = source[3] > 0.0 && source.iter().all(|channel| channel.is_finite());
        if !eligible {
            assert_eq!(
                got.map(f32::to_bits),
                source.map(f32::to_bits),
                "ineligible pixel {index} is bit-identical"
            );
        } else {
            assert!(got[..3].iter().all(|channel| channel.is_finite()));
        }
    }
    assert_eq!(
        graph_output[0].map(f32::to_bits),
        pixels[0].map(f32::to_bits),
        "zero-coverage pixel is untouched"
    );
    assert_ne!(
        graph_output[7 * 6 - 1].map(f32::to_bits),
        pixels[7 * 6 - 1].map(f32::to_bits),
        "extended finite pixel is transformed"
    );
    assert_ne!(
        graph_output[4 * 8 + 4],
        pixels[4 * 8 + 4],
        "extended-range eligible pixel is transformed"
    );
    assert!(
        pixels
            .iter()
            .zip(graph_output.iter())
            .filter(|(source, got)| source.map(f32::to_bits) != got.map(f32::to_bits))
            .count()
            > 0,
        "the spatial Stage B grade transforms at least one eligible pixel"
    );

    // Non-finite samples are rejected by the public graph frame view first, so
    // exercise them through the raw controlled op: ineligible pixels must be
    // bit-identical to the direct kernel and must not poison neighbours.
    let op = graph_ops(&built_graph(&node))[0].clone();
    let nonfinite = vec![
        [f32::NAN, 0.3, 0.2, 1.0],
        [f32::INFINITY, 0.3, 0.2, 0.6],
        [0.2, 0.3, 0.4, f32::NAN],
        [0.2, 0.3, 0.4, 0.0],
        [0.5, 0.6, 0.7, 0.5],
    ];
    let mut expected_nonfinite = nonfinite.clone();
    crate::apply_three_way_color_rgba_f32_controlled(
        &mut expected_nonfinite,
        5,
        1,
        &grade,
        &mut || Ok::<(), ()>(()),
    )
    .expect("direct kernel over non-finite samples");
    let mut working_nonfinite = nonfinite.clone();
    let supported = crate::adjustment::apply_render_op_f32_controlled(
        &mut working_nonfinite,
        5,
        1,
        ImageSampling::UNIT_SQUARE,
        &op,
        0,
        &mut || Ok::<(), ()>(()),
    )
    .expect("raw spatial op accepts ineligible RGB without panicking");
    assert!(supported);
    assert_eq!(
        bits_of(&working_nonfinite),
        bits_of(&expected_nonfinite),
        "raw op and direct kernel agree over non-finite samples"
    );
    for index in 0..4 {
        assert_eq!(
            working_nonfinite[index].map(f32::to_bits),
            nonfinite[index].map(f32::to_bits),
            "ineligible non-finite sample {index} is bit-identical"
        );
    }
    assert!(working_nonfinite[4][..3].iter().all(|channel| channel.is_finite()));

    // The public graph view still rejects non-finite frame samples first.
    let compiled =
        compile_clip_effect_graph(std::slice::from_ref(&node), &[], tt(0), WS).expect("compile");
    let view = EffectFloatFrameView::new(
        EffectFrameExtent::new(5, 1),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        ImageSampling::UNIT_SQUARE,
        &nonfinite,
    );
    assert!(apply_compiled_effect_graph_rgba_f32(view, &compiled, 0).is_err());

    // Entry-level cancellation through the raw op leaves the buffer untouched.
    let mut working = pixels.clone();
    let mut calls = 0_usize;
    let error = crate::adjustment::apply_render_op_f32_controlled(
        &mut working,
        width as u32,
        height as u32,
        ImageSampling::UNIT_SQUARE,
        &op,
        0,
        &mut || {
            calls += 1;
            if calls >= 1 {
                Err("cancel")
            } else {
                Ok(())
            }
        },
    )
    .expect_err("entry checkpoint must cancel");
    match error {
        crate::adjustment::ControlledRenderOpF32Error::Checkpoint(reason) => {
            assert_eq!(reason, "cancel", "cancellation reason")
        }
        other => panic!("expected a checkpoint cancellation, got {other:?}"),
    }
    assert_eq!(calls, 1);
    assert_eq!(working, pixels, "entry cancellation changes nothing");
}
