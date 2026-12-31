//! The input model is explicit. Width refers to the packed output frame.
use super::*;
use crate::{VrConverterGrade, VrFrameLayout, VrProjection};

pub(super) static VR_CONVERTER: Builtin = Builtin {
    define: |bag, kind| {
        let group = "VR 转换器";
        let option = |name: &str, key: &str, label: &str| {
            ParameterEnumOption::new(
                key,
                label,
                format!("mondrian.effect.vr_converter.{name}.{key}"),
            )
        };
        for (name, label, default) in [
            (
                "input_projection",
                "输入投影",
                VrProjection::Equirectangular,
            ),
            ("output_projection", "输出投影", VrProjection::Cube),
        ] {
            define_builtin_enum_property(
                bag,
                kind,
                name,
                group,
                label,
                default.key(),
                VrProjection::ALL
                    .into_iter()
                    .map(|p| option(name, p.key(), p.label()))
                    .collect(),
            );
        }
        define_builtin_enum_property(
            bag,
            kind,
            "layout",
            group,
            "双眼布局",
            VrFrameLayout::Monoscopic.key(),
            VrFrameLayout::ALL
                .into_iter()
                .map(|p| option("layout", p.key(), p.label()))
                .collect(),
        );
        define_builtin_property(
            bag,
            kind,
            "output_width",
            group,
            "输出帧宽度",
            PropertyValue::Int(256),
            Some(256.),
            Some(16384.),
            Some(1.),
        );
        define_builtin_property(
            bag,
            kind,
            "fov",
            group,
            "鱼眼视角",
            PropertyValue::Float(180.),
            Some(0.01),
            Some(360.),
            Some(1.),
        );
        for (name, label) in [
            ("tilt_x", "倾斜 (X 轴)"),
            ("pan_y", "平移 (Y 轴)"),
            ("roll_z", "滚动 (Z 轴)"),
        ] {
            define_builtin_property(
                bag,
                kind,
                name,
                group,
                label,
                PropertyValue::Float(0.),
                None,
                None,
                Some(1.),
            );
        }
        define_builtin_property(
            bag,
            kind,
            "invert",
            group,
            "反旋转",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
    },
    factory: Factory::Frame(build),
};

fn build(kind: &EffectType) -> EffectGraphBuilder {
    let [input, output, layout, width, fov, tilt, pan, roll, invert] = [
        "input_projection",
        "output_projection",
        "layout",
        "output_width",
        "fov",
        "tilt_x",
        "pan_y",
        "roll_z",
        "invert",
    ]
    .map(|p| builtin_parameter_id(kind, p));
    Arc::new(move |effect, context, graph| {
        let invalid = |reason| EffectGraphBuildError::InvalidAuthorState {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            reason,
        };
        let projection = |id: &ParameterId| {
            let projection = effect.evaluate_enum_parameter(id, context.time);
            VrProjection::ALL
                .into_iter()
                .find(|p| Some(p.key()) == projection.as_deref())
                .ok_or_else(|| invalid(format!("unknown projection for {id}")))
        };
        let layout = effect
            .evaluate_enum_parameter(&layout, context.time)
            .as_deref()
            .and_then(VrFrameLayout::from_key)
            .ok_or_else(|| invalid("unknown eye layout".into()))?;
        let width = match effect.evaluate_parameter(&width, context.time) {
            Some(PropertyValue::Int(n)) => u32::try_from(n).ok(),
            _ => None,
        }
        .ok_or_else(|| invalid("invalid packed output width".into()))?;
        let invert = match effect.evaluate_parameter(&invert, context.time) {
            Some(PropertyValue::Bool(v)) => v,
            _ => return Err(invalid("invalid rotation direction".into())),
        };
        let number = |id: &ParameterId| match effect.evaluate_parameter(id, context.time) {
            Some(PropertyValue::Float(v)) if v.is_finite() => Ok(v),
            _ => Err(invalid(format!("expected a finite angle for {id}"))),
        };
        let grade = VrConverterGrade::new(
            projection(&input)?,
            projection(&output)?,
            layout,
            width,
            number(&fov)?,
            [number(&tilt)?, number(&pan)?, number(&roll)?],
            invert,
        )
        .map_err(|e| invalid(e.to_string()))?;
        graph.append_unary(EffectRenderOp::VrConverter { grade });
        Ok(())
    })
}

#[cfg(test)]
mod tests;
