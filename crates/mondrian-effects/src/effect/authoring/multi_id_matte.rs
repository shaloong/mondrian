//! Authored requests contain names and hexadecimal manifest values. The file
//! directory and selected ranks are resolved only by the native media worker.
use super::*;
use crate::data_plane::multi_id::{IdChannel, IdMode, MultiIdList, MultiIdMatteGrade};

#[cfg(test)]
mod tests;

pub(super) static MULTI_ID_MATTE: Builtin = Builtin {
    define: |bag, kind| {
        define_builtin_enum_property(
            bag,
            kind,
            "mode",
            "通道",
            "模式",
            "object",
            vec![
                ParameterEnumOption::new(
                    "object",
                    "对象",
                    "mondrian.effect.multi_id_matte.mode.object",
                ),
                ParameterEnumOption::new(
                    "material",
                    "材质",
                    "mondrian.effect.multi_id_matte.mode.material",
                ),
            ],
        );
        define_builtin_property(
            bag,
            kind,
            "id_list",
            "通道",
            "ID 列表",
            PropertyValue::Text(String::new()),
            None,
            None,
            None,
        );
        define_builtin_enum_property(
            bag,
            kind,
            "channel",
            "通道",
            "输出通道",
            "rgba",
            vec![
                ParameterEnumOption::new(
                    "rgba",
                    "RGBA",
                    "mondrian.effect.multi_id_matte.channel.rgba",
                ),
                ParameterEnumOption::new("red", "红", "mondrian.effect.multi_id_matte.channel.red"),
                ParameterEnumOption::new(
                    "green",
                    "绿",
                    "mondrian.effect.multi_id_matte.channel.green",
                ),
                ParameterEnumOption::new(
                    "blue",
                    "蓝",
                    "mondrian.effect.multi_id_matte.channel.blue",
                ),
            ],
        );
        for (key, label, default) in [
            ("preserve_edges", "保留边缘", true),
            ("show_matte", "显示遮罩", false),
        ] {
            define_builtin_property(
                bag,
                kind,
                key,
                "通道",
                label,
                PropertyValue::Bool(default),
                None,
                None,
                None,
            );
        }
        define_builtin_property(
            bag,
            kind,
            "edge_expansion",
            "通道",
            "边缘扩边",
            PropertyValue::Float(0.),
            Some(-20.),
            Some(20.),
            Some(0.1),
        );
    },
    factory: Factory::Frame(|kind| {
        let [mode, ids, channel, preserve, show, expansion] = [
            "mode",
            "id_list",
            "channel",
            "preserve_edges",
            "show_matte",
            "edge_expansion",
        ]
        .map(|key| builtin_parameter_id(kind, key));
        Arc::new(move |effect, context, graph| {
            let invalid = |reason| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let time = context.time;
            let Some(PropertyValue::Text(text)) = effect.evaluate_parameter(&ids, time) else {
                return Err(invalid(format!("expected a text list for {ids}")));
            };
            let Some(selection) = MultiIdList::parse(&text).map_err(|e| invalid(e.to_string()))?
            else {
                return Ok(());
            };
            let mode = match effect.evaluate_enum_parameter(&mode, time).as_deref() {
                Some("object") => IdMode::Object,
                Some("material") => IdMode::Material,
                _ => return Err(invalid(format!("expected an ID mode for {mode}"))),
            };
            let channel = match effect.evaluate_enum_parameter(&channel, time).as_deref() {
                Some("rgba") => IdChannel::Rgba,
                Some("red") => IdChannel::Red,
                Some("green") => IdChannel::Green,
                Some("blue") => IdChannel::Blue,
                _ => return Err(invalid(format!("expected an output channel for {channel}"))),
            };
            let toggle = |key: &ParameterId| match effect.evaluate_parameter(key, time) {
                Some(PropertyValue::Bool(v)) => Ok(v),
                _ => Err(invalid(format!("expected a toggle for {key}"))),
            };
            let Some(PropertyValue::Float(value)) = effect.evaluate_parameter(&expansion, time)
            else {
                return Err(invalid(format!("expected a pixel radius for {expansion}")));
            };
            let grade = MultiIdMatteGrade::new(
                mode,
                &selection,
                channel,
                toggle(&preserve)?,
                toggle(&show)?,
                value,
            )
            .map_err(|e| invalid(e.to_string()))?;
            graph.append_multi_id_matte(grade, selection)
        })
    }),
};
