//! Camera selection and transfer are explicit. Execution tiling, phase
//! count and range checks are internal invariants.
use super::*;
use crate::ambient_occlusion::{
    camera::{Camera, CameraRequest, Eye, Intrinsics},
    AmbientOcclusionGrade, Kernel, Settings, MAX_RADIUS, MAX_SAMPLES,
};

#[cfg(test)]
mod tests;

pub(super) static AMBIENT_OCCLUSION: Builtin = Builtin {
    define: |bag, kind| {
        for (key, label, default, choices) in [
            (
                "camera",
                "相机投影",
                "file",
                &[("file", "原片矩阵"), ("manual", "手动内参")][..],
            ),
            (
                "eye",
                "视角",
                "default",
                &[("default", "默认视角"), ("left", "左眼"), ("right", "右眼")][..],
            ),
            (
                "kernel",
                "采样分布",
                "uniform",
                &[("uniform", "均匀"), ("near", "靠近中心")][..],
            ),
            (
                "output",
                "输出模式",
                "multiply",
                &[("multiply", "叠加到原片"), ("visibility", "可见度图")][..],
            ),
        ] {
            define_builtin_enum_property(
                bag,
                kind,
                key,
                "通道",
                label,
                default,
                choices
                    .iter()
                    .map(|&(id, name)| {
                        ParameterEnumOption::new(
                            id,
                            name,
                            format!("mondrian.effect.ambient_occlusion.{key}.{id}"),
                        )
                    })
                    .collect(),
            );
        }
        for (name, label, value, min, max, step) in [
            ("focal_x", "手动水平焦距", 1000., 0.001, 1e9, 0.1),
            ("focal_y", "手动垂直焦距", 1000., 0.001, 1e9, 0.1),
            ("center_x", "手动主点 X", 960., -1e6, 1e6, 0.1),
            ("center_y", "手动主点 Y", 540., -1e6, 1e6, 0.1),
            ("radius", "遮蔽半径", 5., 0., f64::from(MAX_RADIUS), 0.01),
            ("gamma", "伽马", 1., f64::from(0.1_f32), 10., 0.01),
            ("lift", "提升", 0., 0., 1., 0.01),
            ("tint_red", "红色遮蔽强度", 1., 0., 1., 0.01),
            ("tint_green", "绿色遮蔽强度", 1., 0., 1., 0.01),
            ("tint_blue", "蓝色遮蔽强度", 1., 0., 1., 0.01),
        ] {
            define_builtin_property(
                bag,
                kind,
                name,
                "通道",
                label,
                PropertyValue::Float(value),
                Some(min),
                Some(max),
                Some(step),
            );
        }
        define_builtin_property(
            bag,
            kind,
            "samples",
            "通道",
            "采样数量",
            PropertyValue::Int(2000),
            Some(1.),
            Some(f64::from(MAX_SAMPLES)),
            Some(1.),
        );
    },
    factory: Factory::Frame(build),
};

fn build(kind: &EffectType) -> EffectGraphBuilder {
    let [camera, eye, fx, fy, cx, cy, kernel, radius, samples, gamma, lift, r, g, b, output] = [
        "camera",
        "eye",
        "focal_x",
        "focal_y",
        "center_x",
        "center_y",
        "kernel",
        "radius",
        "samples",
        "gamma",
        "lift",
        "tint_red",
        "tint_green",
        "tint_blue",
        "output",
    ]
    .map(|key| builtin_parameter_id(kind, key));
    Arc::new(move |effect, context, graph| {
        let invalid = |reason| EffectGraphBuildError::InvalidAuthorState {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            reason,
        };
        let number = |key: &ParameterId| match effect.evaluate_parameter(key, context.time) {
            Some(PropertyValue::Float(v)) if v.is_finite() => Ok(v),
            _ => Err(invalid(format!("expected finite value for {key}"))),
        };
        let sample_count = match effect.evaluate_parameter(&samples, context.time) {
            Some(PropertyValue::Int(n)) => u32::try_from(n).ok(),
            _ => None,
        }
        .ok_or_else(|| invalid("invalid occlusion sample count".into()))?;
        let camera = match effect.evaluate_enum_parameter(&camera, context.time).as_deref() {
            Some("file") => Camera::FromFile,
            Some("manual") => Camera::Manual(
                Intrinsics::new(number(&fx)?, number(&fy)?, number(&cx)?, number(&cy)?)
                    .map_err(|e| invalid(e.to_string()))?,
            ),
            _ => return Err(invalid("unknown depth camera".into())),
        };
        let eye = match effect.evaluate_enum_parameter(&eye, context.time).as_deref() {
            Some("default") => Eye::Default,
            Some("left") => Eye::Left,
            Some("right") => Eye::Right,
            _ => return Err(invalid("unknown depth view".into())),
        };
        let composite = match effect.evaluate_enum_parameter(&output, context.time).as_deref() {
            Some("multiply") => true,
            Some("visibility") => false,
            _ => return Err(invalid("unknown occlusion output".into())),
        };
        let kernel = match effect.evaluate_enum_parameter(&kernel, context.time).as_deref() {
            Some("uniform") => Kernel::Uniform,
            Some("near") => Kernel::Near,
            _ => return Err(invalid("unknown occlusion kernel".into())),
        };
        let settings = Settings {
            camera: CameraRequest { camera, eye, composite },
            kernel,
            radius: number(&radius)?,
            samples: sample_count,
            gamma: number(&gamma)?,
            lift: number(&lift)?,
            tint: [number(&r)?, number(&g)?, number(&b)?],
        };
        graph.append_ambient_occlusion(
            AmbientOcclusionGrade::new(settings).map_err(|e| invalid(e.to_string()))?,
        )
    })
}
