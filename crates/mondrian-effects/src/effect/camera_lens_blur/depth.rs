//! Authoring controls for a depth image or an original camera Z plane.
use super::*;
use crate::{AuxiliaryFilter, DepthBlurGrade, DepthBlurParameters};

const GROUP: &str = "深度模糊";
#[derive(Clone, Copy, PartialEq, Eq)]
enum DepthSource {
    Visual,
    Automatic,
    Named,
}

const SOURCES: OptionSet<DepthSource> = &[
    ("visual", "深度图", DepthSource::Visual),
    ("native_z", "原片 Z 通道", DepthSource::Automatic),
    ("named_z", "按名称选择原片 Z", DepthSource::Named),
];

pub(crate) const DEPTH_SOURCE_KEYS: [&str; 5] = [
    "depth_source",
    "source_z_focus",
    "source_z_width",
    "source_z_part",
    "source_z_channel",
];

/// The non-animated topology switch controls both source collection and
/// lowering. Schema validation requires an explicit choice before execution.
pub(crate) fn uses_source_z(effect: &EffectNode) -> bool {
    effect.effect_type == EffectType::DepthBlur
        && read_menu(
            effect,
            TimelineTime::ZERO,
            &builtin_parameter_id(&effect.effect_type, DEPTH_SOURCE_KEYS[0]),
            SOURCES,
        )
        .is_ok_and(|s| s != DepthSource::Visual)
}

const FILTERS: OptionSet<AuxiliaryFilter> = &[
    ("linear", "双线性", AuxiliaryFilter::Linear),
    ("nearest", "最近邻", AuxiliaryFilter::Nearest),
];

const NUMBERS: [(&str, &str, f32, f32, f64); 5] = [
    ("radius_x", "水平模糊半径", 1., 500., 0.1),
    ("radius_y", "垂直模糊半径", 1., 500., 0.1),
    ("focal_point", "焦平面", 0., 1., 0.01),
    ("depth_of_field", "对焦范围宽度", 0., 1., 0.01),
    ("z_scale", "深度缩放", 200., 1000., 1.),
];

pub(in crate::effect) fn define_properties(bag: &mut PropertyBag, kind: &EffectType) {
    let [mode, focus, width, part, channel] = DEPTH_SOURCE_KEYS;
    menu(bag, kind, mode, GROUP, "深度来源", "visual", SOURCES);
    for (key, label, default) in [
        (part, "原片部件名（可留空）", ""),
        (channel, "原片 Z 通道名（如 near.Z）", "Z"),
    ] {
        define_builtin_property(
            bag,
            kind,
            key,
            GROUP,
            label,
            PropertyValue::Text(default.to_owned()),
            None,
            None,
            None,
        );
    }
    define_builtin_property(
        bag,
        kind,
        "depth_map",
        GROUP,
        "深度图",
        PropertyValue::VisualSource(VisualSourceReference::Unbound),
        None,
        None,
        None,
    );
    menu(
        bag,
        kind,
        "map_channel",
        GROUP,
        "深度通道",
        "luminance",
        CHANNELS,
    );
    menu(
        bag,
        kind,
        "map_filter",
        GROUP,
        "深度图采样",
        "linear",
        FILTERS,
    );
    define_builtin_property(
        bag,
        kind,
        "lock_xy",
        GROUP,
        "锁定横纵半径",
        PropertyValue::Bool(true),
        None,
        None,
        None,
    );
    for (key, label) in [(focus, "原片 Z 焦平面"), (width, "原片 Z 对焦范围宽度")] {
        define_builtin_property(
            bag,
            kind,
            key,
            GROUP,
            label,
            PropertyValue::Float(0.),
            Some(0.),
            Some(f64::from(f32::MAX)),
            Some(0.01),
        );
    }
    for (key, label, default, maximum, step) in NUMBERS {
        define_builtin_property(
            bag,
            kind,
            key,
            GROUP,
            label,
            PropertyValue::Float(default),
            Some(0.),
            Some(f64::from(maximum)),
            Some(step),
        );
    }
}

pub(in crate::effect) fn graph_builder(kind: &EffectType) -> EffectGraphBuilder {
    let numbers = NUMBERS.map(|(key, _, default, _, _)| (builtin_parameter_id(kind, key), default));
    let [mode, z_focus, z_width, part, z_channel] =
        DEPTH_SOURCE_KEYS.map(|key| builtin_parameter_id(kind, key));
    let [map, channel, filter, lock] = ["depth_map", "map_channel", "map_filter", "lock_xy"]
        .map(|key| builtin_parameter_id(kind, key));
    Arc::new(move |effect, context, graph| {
        let time = context.time;
        let [radius_x, radius_y, focal_point, depth_of_field, z_scale] = std::array::from_fn(|i| {
            let (id, default) = &numbers[i];
            effect.evaluate_f32_parameter(id, time, *default)
        });
        let Some(PropertyValue::Bool(lock_xy)) = effect.evaluate_parameter(&lock, time) else {
            return Err(invalid(effect, "invalid depth blur axis lock"));
        };
        let params = DepthBlurParameters {
            radius_x,
            radius_y,
            lock_xy,
            z_scale,
            focal_point,
            depth_of_field,
            map_channel: read_menu(effect, time, &channel, CHANNELS)?,
            map_filter: read_menu(effect, time, &filter, FILTERS)?,
            luminance: context.working_color_space.luminance_coefficients(),
        };
        let source_mode = read_menu(effect, TimelineTime::ZERO, &mode, SOURCES)?;
        let grade = if source_mode != DepthSource::Visual {
            let source_channel = if source_mode == DepthSource::Named {
                let read = |id| match effect.evaluate_parameter(id, TimelineTime::ZERO) {
                    Some(PropertyValue::Text(text)) => Ok(text),
                    _ => Err(invalid(effect, "invalid source Z selector")),
                };
                Some(
                    crate::data_plane::DepthChannel::new(&read(&part)?, &read(&z_channel)?)
                        .map_err(|e| invalid(effect, e.to_string()))?,
                )
            } else {
                None
            };
            DepthBlurGrade::from_source_z(
                params,
                effect.evaluate_f32_parameter(&z_focus, time, 0.),
                effect.evaluate_f32_parameter(&z_width, time, 0.),
                source_channel,
            )
        } else {
            DepthBlurGrade::new(params)
        }
        .map_err(|e| invalid(effect, e.to_string()))?;
        if grade.is_identity() {
            return Ok(());
        }
        if grade.uses_source_z() {
            return graph.append_source_z_blur(grade);
        }
        let reference = effect
            .evaluate_visual_source_parameter(&map)
            .ok_or_else(|| invalid(effect, "invalid depth map source"))?;
        if reference == VisualSourceReference::Unbound {
            return Ok(());
        }
        let sampling = grade.auxiliary_sampling();
        append_map(
            graph,
            effect,
            &map,
            EffectRenderOp::DepthBlur { grade },
            sampling,
        )
    })
}
