//! Authoring and graph lowering for Camera Lens Blur.

pub(super) mod depth;

use super::{
    builtin_parameter_id, define_builtin_enum_property, define_builtin_property,
    EffectColorDomainContract, EffectGraphBuildError, EffectGraphBuilder,
};
use crate::{
    AuxiliaryRole, CameraLensBlurGrade, CameraLensBlurParameters, EffectColorDomain, EffectNode,
    EffectRenderOp, EffectType, EffectValueFormat, EffectWorkingPrecision, LensMapChannel,
    LensMapPlacement,
};
use mondrian_core::{
    automation::{ParameterEnumOption, PropertyBag, PropertyValue},
    ColorFrameAlpha, ParameterId, TimelineTime, VisualSourceReference,
};
use std::sync::Arc;

const IRIS: &str = "光圈属性";
const MAP: &str = "模糊图";
const HIGHLIGHTS: &str = "散景高光";
const BOUNDARY: &str = "景深模糊";

type OptionSet<T> = &'static [(&'static str, &'static str, T)];

const SHAPES: OptionSet<u8> = &[
    ("triangle", "三角形", 3),
    ("square", "正方形", 4),
    ("pentagon", "五边形", 5),
    ("hexagon", "六边形", 6),
    ("heptagon", "七边形", 7),
    ("octagon", "八边形", 8),
    ("nonagon", "九边形", 9),
    ("decagon", "十边形", 10),
];

const CHANNELS: OptionSet<LensMapChannel> = &[
    ("luminance", "亮度", LensMapChannel::Luminance),
    ("red", "红色", LensMapChannel::Red),
    ("green", "绿色", LensMapChannel::Green),
    ("blue", "蓝色", LensMapChannel::Blue),
    ("alpha", "Alpha", LensMapChannel::Alpha),
];

const PLACEMENTS: OptionSet<LensMapPlacement> = &[
    ("center_map", "居中", LensMapPlacement::CenterMap),
    ("stretch_to_fit", "拉伸铺满", LensMapPlacement::StretchToFit),
];

#[derive(Clone, Copy)]
struct Scalar {
    key: &'static str,
    group: &'static str,
    label: &'static str,
    default: f32,
    limits: Option<(f32, f32)>,
    step: f64,
}

const SCALARS: [Scalar; 9] = [
    Scalar {
        key: "radius",
        group: IRIS,
        label: "模糊半径",
        default: 5.0,
        limits: Some((0.0, 500.0)),
        step: 0.1,
    },
    Scalar {
        key: "roundness",
        group: IRIS,
        label: "圆度",
        default: 0.0,
        limits: Some((0.0, 100.0)),
        step: 0.1,
    },
    Scalar {
        key: "aspect_ratio",
        group: IRIS,
        label: "长宽比",
        default: 1.0,
        limits: Some((0.01, 100.0)),
        step: 0.01,
    },
    Scalar {
        key: "rotation",
        group: IRIS,
        label: "旋转",
        default: 0.0,
        limits: None,
        step: 0.1,
    },
    Scalar {
        key: "diffraction_fringe",
        group: IRIS,
        label: "衍射条纹",
        default: 100.0,
        limits: Some((0.0, 500.0)),
        step: 0.1,
    },
    Scalar {
        key: "focal_distance",
        group: MAP,
        label: "模糊焦距",
        default: 0.0,
        limits: Some((0.0, 1.0)),
        step: 0.01,
    },
    Scalar {
        key: "gain",
        group: HIGHLIGHTS,
        label: "增益",
        default: 0.0,
        limits: Some((0.0, 100.0)),
        step: 0.1,
    },
    Scalar {
        key: "threshold",
        group: HIGHLIGHTS,
        label: "阈值",
        default: 0.8,
        limits: Some((0.0, 1.0)),
        step: 0.01,
    },
    Scalar {
        key: "saturation",
        group: HIGHLIGHTS,
        label: "饱和度",
        default: 0.0,
        limits: Some((0.0, 100.0)),
        step: 0.1,
    },
];

fn menu<T>(
    bag: &mut PropertyBag,
    kind: &EffectType,
    key: &str,
    group: &str,
    label: &str,
    default: &str,
    choices: OptionSet<T>,
) {
    define_builtin_enum_property(
        bag,
        kind,
        key,
        group,
        label,
        default,
        choices
            .iter()
            .map(|&(option, label, _)| {
                ParameterEnumOption::new(
                    option,
                    label,
                    format!(
                        "mondrian.effect.{}.{key}.{option}",
                        kind.property_namespace()
                    ),
                )
            })
            .collect(),
    );
}

pub(super) fn define_properties(bag: &mut PropertyBag, kind: &EffectType) {
    menu(bag, kind, "shape", IRIS, "形状", "hexagon", SHAPES);
    menu(bag, kind, "map_channel", MAP, "通道", "luminance", CHANNELS);
    menu(
        bag,
        kind,
        "placement",
        MAP,
        "放置",
        "center_map",
        PLACEMENTS,
    );
    for scalar in SCALARS {
        let (min, max) = scalar.limits.map_or((None, None), |(min, max)| {
            (Some(f64::from(min)), Some(f64::from(max)))
        });
        define_builtin_property(
            bag,
            kind,
            scalar.key,
            scalar.group,
            scalar.label,
            PropertyValue::Float(scalar.default),
            min,
            max,
            Some(scalar.step),
        );
    }
    for (key, group, label, value) in [
        (
            "blur_map",
            MAP,
            "模糊图层",
            PropertyValue::VisualSource(VisualSourceReference::Unbound),
        ),
        ("invert", MAP, "反转模糊图", PropertyValue::Bool(false)),
        (
            "repeat_edges",
            BOUNDARY,
            "重复边缘像素",
            PropertyValue::Bool(true),
        ),
        (
            "use_linear",
            BOUNDARY,
            "使用线性工作空间",
            PropertyValue::Bool(false),
        ),
    ] {
        define_builtin_property(bag, kind, key, group, label, value, None, None, None);
    }
}

fn invalid(effect: &EffectNode, reason: impl Into<String>) -> EffectGraphBuildError {
    EffectGraphBuildError::InvalidAuthorState {
        effect_key: effect.effect_type.key(),
        effect_id: effect.id,
        reason: reason.into(),
    }
}

fn read_menu<T: Copy>(
    effect: &EffectNode,
    time: TimelineTime,
    id: &ParameterId,
    choices: OptionSet<T>,
) -> Result<T, EffectGraphBuildError> {
    let chosen = effect.evaluate_enum_parameter(id, time);
    choices
        .iter()
        .find_map(|&(key, _, value)| (chosen.as_deref() == Some(key)).then_some(value))
        .ok_or_else(|| invalid(effect, format!("invalid lens map parameter {id}")))
}

fn append_map(
    graph: &mut crate::EffectGraphBuilderState,
    effect: &EffectNode,
    map: &ParameterId,
    op: EffectRenderOp,
    sampling: crate::AuxiliarySampling,
) -> Result<(), EffectGraphBuildError> {
    let producer = graph.append_visual_source_input(
        effect,
        map,
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        EffectColorDomainContract::SCENE_LINEAR,
    )?;
    let output = graph.add_auxiliary_effect(
        graph.current_output(),
        producer,
        op,
        AuxiliaryRole::Map,
        sampling,
    );
    graph.set_current_output(output);
    Ok(())
}

pub(super) fn graph_builder(kind: &EffectType) -> EffectGraphBuilder {
    let numbers = SCALARS.map(|scalar| (builtin_parameter_id(kind, scalar.key), scalar.default));
    let [shape, channel, placement, map, invert, repeat, linear] = [
        "shape",
        "map_channel",
        "placement",
        "blur_map",
        "invert",
        "repeat_edges",
        "use_linear",
    ]
    .map(|key| builtin_parameter_id(kind, key));
    Arc::new(move |effect, context, graph| {
        let time = context.time;
        let [radius, roundness, aspect, rotation, fringe, focus, gain, threshold, saturation] =
            std::array::from_fn(|i| {
                let (id, default) = &numbers[i];
                effect.evaluate_f32_parameter(id, time, *default)
            });
        let flag = |id| effect.evaluate_parameter(id, time) == Some(PropertyValue::Bool(true));
        let grade = CameraLensBlurGrade::new(CameraLensBlurParameters {
            radius,
            blades: read_menu(effect, time, &shape, SHAPES)?,
            roundness: 0.01 * roundness,
            aspect,
            rotation,
            fringe,
            focus,
            map_channel: read_menu(effect, time, &channel, CHANNELS)?,
            map_placement: read_menu(effect, time, &placement, PLACEMENTS)?,
            invert: flag(&invert),
            repeat_edges: flag(&repeat),
            linear: flag(&linear),
            gain: 0.01 * gain,
            threshold,
            saturation: 0.01 * saturation,
            luminance: context.working_color_space.luminance_coefficients(),
        })
        .map_err(|error| invalid(effect, error.to_string()))?;
        if grade.is_identity() {
            return Ok(());
        }
        let sampling = grade.auxiliary_sampling();
        let op = EffectRenderOp::CameraLensBlur { grade: Arc::new(grade) };
        match effect.evaluate_visual_source_parameter(&map) {
            Some(VisualSourceReference::Unbound) => {
                graph.append_unary(op);
            }
            Some(_) => append_map(graph, effect, &map, op, sampling)?,
            None => return Err(invalid(effect, "invalid Camera Lens Blur source")),
        }
        Ok(())
    })
}
