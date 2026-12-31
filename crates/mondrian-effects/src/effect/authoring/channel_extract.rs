//! Authoring for raw, clip-bound channel visualization.
use super::*;
use crate::data_plane::{ChannelExtractGrade, PlaneKind};

const CHANNELS: [(&str, &str, PlaneKind); 8] = [
    ("depth", "深度", PlaneKind::Depth),
    ("texture_uv", "纹理坐标", PlaneKind::TextureUv),
    ("surface_normal", "表面法线", PlaneKind::SurfaceNormal),
    ("coverage", "覆盖率", PlaneKind::Coverage),
    ("background_rgb", "背景颜色", PlaneKind::BackgroundRgb),
    (
        "material_id",
        "材质 ID",
        PlaneKind::MaterialId { coverage: false },
    ),
    (
        "object_id",
        "对象 ID",
        PlaneKind::ObjectId { coverage: false },
    ),
    ("velocity", "速度", PlaneKind::Velocity),
];

pub(super) static CHANNEL_EXTRACT: Builtin = Builtin {
    define: |properties, kind| {
        define_builtin_enum_property(
            properties,
            kind,
            "channel",
            "通道",
            "3D 通道",
            "depth",
            CHANNELS
                .iter()
                .map(|&(key, label, _)| {
                    ParameterEnumOption::new(
                        key,
                        label,
                        format!("mondrian.effect.channel_extract.channel.{key}"),
                    )
                })
                .collect(),
        );
        for (name, label, value) in [
            ("black_point", "黑场", PropertyValue::Float(5000.)),
            ("white_point", "白场", PropertyValue::Float(0.)),
            ("antialias", "消除锯齿", PropertyValue::Bool(false)),
            ("clamp_output", "固定输出", PropertyValue::Bool(true)),
            ("invert_depth", "反转景深映射", PropertyValue::Bool(false)),
        ] {
            define_builtin_property(
                properties, kind, name, "通道", label, value, None, None, None,
            );
        }
    },
    factory: Factory::Frame(build),
};

fn build(kind: &EffectType) -> EffectGraphBuilder {
    let [channel, black, white, antialias, clamp, invert] = [
        "channel",
        "black_point",
        "white_point",
        "antialias",
        "clamp_output",
        "invert_depth",
    ]
    .map(|key| builtin_parameter_id(kind, key));
    Arc::new(move |effect, context, graph| {
        let invalid = |reason| EffectGraphBuildError::InvalidAuthorState {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            reason,
        };
        let number = |key: &ParameterId| match effect.evaluate_parameter(key, context.time) {
            Some(PropertyValue::Float(v)) => Ok(v),
            _ => Err(invalid(format!("expected a finite float for {key}"))),
        };
        let toggle = |key: &ParameterId| match effect.evaluate_parameter(key, context.time) {
            Some(PropertyValue::Bool(v)) => Ok(v),
            _ => Err(invalid(format!("expected a toggle for {key}"))),
        };
        let key = effect.evaluate_enum_parameter(&channel, context.time);
        let plane = CHANNELS
            .iter()
            .find(|entry| Some(entry.0) == key.as_deref())
            .map(|entry| entry.2)
            .ok_or_else(|| invalid(format!("unknown native channel {key:?}")))?;
        let grade = ChannelExtractGrade::new(
            plane,
            number(&black)?,
            number(&white)?,
            toggle(&antialias)?,
            toggle(&clamp)?,
            toggle(&invert)?,
        )
        .map_err(|err| invalid(err.to_string()))?;
        graph.append_channel_extract(grade)
    })
}

#[cfg(test)]
mod tests;
