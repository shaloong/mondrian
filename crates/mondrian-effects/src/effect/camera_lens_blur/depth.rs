//! Authoring controls for an independent scalar depth image.
use super::*;
use crate::{AuxiliaryFilter, DepthBlurGrade, DepthBlurParameters};

const GROUP: &str = "深度模糊";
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
        let grade = DepthBlurGrade::new(DepthBlurParameters {
            radius_x,
            radius_y,
            lock_xy,
            z_scale,
            focal_point,
            depth_of_field,
            map_channel: read_menu(effect, time, &channel, CHANNELS)?,
            map_filter: read_menu(effect, time, &filter, FILTERS)?,
            luminance: context.working_color_space.luminance_coefficients(),
        })
        .map_err(|e| invalid(effect, e.to_string()))?;
        let reference = effect
            .evaluate_visual_source_parameter(&map)
            .ok_or_else(|| invalid(effect, "invalid depth map source"))?;
        if grade.is_identity() || reference == VisualSourceReference::Unbound {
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
