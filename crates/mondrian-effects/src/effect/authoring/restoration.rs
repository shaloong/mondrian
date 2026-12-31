//! Property schemas and graph factories for restoration.

use super::*;

pub(super) static DEBAND: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "edge_threshold",
            "去色带",
            "边缘阈值",
            PropertyValue::Float(0.025),
            Some(0.0),
            Some(1.0),
            Some(0.001),
        );
        define_builtin_property(
            properties,
            effect_type,
            "radius",
            "去色带",
            "半径",
            PropertyValue::Float(3.0),
            Some(0.0),
            Some(100.0),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "post_optimization",
            "去色带",
            "色彩抖动",
            PropertyValue::Float(0.05),
            Some(0.0),
            Some(1.0),
            Some(0.001),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let edge_threshold_id = builtin_parameter_id(effect_type, "edge_threshold");
        let radius_id = builtin_parameter_id(effect_type, "radius");
        let post_optimization_id = builtin_parameter_id(effect_type, "post_optimization");
        Arc::new(move |effect, context, graph| {
            let grade = crate::DebandGrade::new(
                effect.evaluate_f32_parameter(&edge_threshold_id, context.time, 0.025),
                effect.evaluate_f32_parameter(&radius_id, context.time, 3.0),
                effect.evaluate_f32_parameter(&post_optimization_id, context.time, 0.05),
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Deband { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static WIRE_REMOVAL: Builtin = Builtin {
    define: |properties, effect_type| {
        for (parameter, name, default) in [
            ("point_a_x", "起点 A X", 128.0),
            ("point_a_y", "起点 A Y", 192.0),
            ("point_b_x", "终点 B X", 128.0),
            ("point_b_y", "终点 B Y", 64.0),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "祛线",
                name,
                PropertyValue::Float(default),
                Some(f64::from(-crate::WIRE_REMOVAL_MAX_COORDINATE)),
                Some(f64::from(crate::WIRE_REMOVAL_MAX_COORDINATE)),
                Some(1.0),
            );
        }
        define_builtin_enum_property(
            properties,
            effect_type,
            "removal_style",
            "祛线",
            "祛除方式",
            crate::RemovalStyle::Both.as_key(),
            crate::RemovalStyle::ALL
                .into_iter()
                .map(|style| {
                    ParameterEnumOption::new(
                        style.as_key(),
                        style.label(),
                        format!(
                            "mondrian.effect.wire_removal.removal_style.{}",
                            style.as_key()
                        ),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "thickness",
            "祛线",
            "线宽",
            PropertyValue::Float(2.0),
            Some(0.0),
            Some(f64::from(crate::WIRE_REMOVAL_MAX_THICKNESS)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "slope",
            "祛线",
            "斜率",
            PropertyValue::Float(0.5),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "mirror_blend",
            "祛线",
            "镜像混合",
            PropertyValue::Float(0.25),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "frame_offset",
            "祛线",
            "帧偏移（暂未实现）",
            PropertyValue::Float(5.0),
            Some(f64::from(-crate::WIRE_REMOVAL_MAX_FRAME_OFFSET)),
            Some(f64::from(crate::WIRE_REMOVAL_MAX_FRAME_OFFSET)),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let point_a_x_id = builtin_parameter_id(effect_type, "point_a_x");
        let point_a_y_id = builtin_parameter_id(effect_type, "point_a_y");
        let point_b_x_id = builtin_parameter_id(effect_type, "point_b_x");
        let point_b_y_id = builtin_parameter_id(effect_type, "point_b_y");
        let style_id = builtin_parameter_id(effect_type, "removal_style");
        let thickness_id = builtin_parameter_id(effect_type, "thickness");
        let slope_id = builtin_parameter_id(effect_type, "slope");
        let mirror_blend_id = builtin_parameter_id(effect_type, "mirror_blend");
        let frame_offset_id = builtin_parameter_id(effect_type, "frame_offset");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let point_a = [
                effect.evaluate_f32_parameter(&point_a_x_id, context.time, 128.0),
                effect.evaluate_f32_parameter(&point_a_y_id, context.time, 192.0),
            ];
            let point_b = [
                effect.evaluate_f32_parameter(&point_b_x_id, context.time, 128.0),
                effect.evaluate_f32_parameter(&point_b_y_id, context.time, 64.0),
            ];
            let style = match effect.evaluate_parameter(&style_id, context.time) {
                Some(PropertyValue::Enum(key)) => {
                    crate::RemovalStyle::from_key(&key).ok_or_else(|| {
                        invalid(format!("wire removal style {key} is not a declared option"))
                    })?
                }
                Some(_) => {
                    return Err(invalid(
                        "wire removal style must be an enumeration".to_owned(),
                    ));
                }
                None => crate::RemovalStyle::Both,
            };
            let thickness = effect.evaluate_f32_parameter(&thickness_id, context.time, 2.0);
            let slope = effect.evaluate_f32_parameter(&slope_id, context.time, 0.5);
            let mirror_blend = effect.evaluate_f32_parameter(&mirror_blend_id, context.time, 0.25);
            let frame_offset = effect.evaluate_f32_parameter(&frame_offset_id, context.time, 5.0);
            if !frame_offset.is_finite() {
                return Err(invalid(
                    "wire removal frame offset must be finite".to_owned(),
                ));
            }
            let frame_offset = frame_offset.round();
            if frame_offset < -(crate::WIRE_REMOVAL_MAX_FRAME_OFFSET as f32)
                || frame_offset > crate::WIRE_REMOVAL_MAX_FRAME_OFFSET as f32
            {
                return Err(invalid(
                    "wire removal frame offset is outside the declared range".to_owned(),
                ));
            }
            let grade = crate::WireRemovalGrade::new(
                point_a,
                point_b,
                style,
                thickness,
                slope,
                mirror_blend,
                frame_offset as i32,
            )
            .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::WireRemoval { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static DUST_SCRATCHES: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "radius",
            "蒙尘与划痕",
            "半径",
            PropertyValue::Float(crate::DUST_SCRATCHES_DEFAULT_RADIUS),
            Some(0.0),
            Some(f64::from(crate::DUST_SCRATCHES_MAX_RADIUS)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "threshold",
            "蒙尘与划痕",
            "阈值",
            PropertyValue::Float(crate::DUST_SCRATCHES_DEFAULT_THRESHOLD),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "operate_on_alpha",
            "蒙尘与划痕",
            "在 Alpha 通道上运算",
            PropertyValue::Float(crate::DUST_SCRATCHES_DEFAULT_OPERATE_ON_ALPHA),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let radius_id = builtin_parameter_id(effect_type, "radius");
        let threshold_id = builtin_parameter_id(effect_type, "threshold");
        let operate_on_alpha_id = builtin_parameter_id(effect_type, "operate_on_alpha");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let radius = effect.evaluate_f32_parameter(
                &radius_id,
                context.time,
                crate::DUST_SCRATCHES_DEFAULT_RADIUS,
            );
            let threshold = effect.evaluate_f32_parameter(
                &threshold_id,
                context.time,
                crate::DUST_SCRATCHES_DEFAULT_THRESHOLD,
            );
            let operate_on_alpha = effect.evaluate_f32_parameter(
                &operate_on_alpha_id,
                context.time,
                crate::DUST_SCRATCHES_DEFAULT_OPERATE_ON_ALPHA,
            );
            let grade = crate::DustScratchesGrade::new(radius, threshold, operate_on_alpha)
                .map_err(|error| invalid(error.to_string()))?;
            // A sub-pixel radius or a threshold of one is the identity, so
            // no node is appended.
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::DustScratches { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static DETAIL_PRESERVING_UPSCALE: Builtin = Builtin {
    define: |properties, effect_type| {
        let group = "超分放大";
        for (key, label, default, min, max) in [
            ("scale", "缩放", 100.0, 100.0, 30_000.0),
            ("reduce_noise", "减少杂色", 0.0, 0.0, 100.0),
            ("detail", "详细信息", 50.0, 0.0, 100.0),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                key,
                group,
                label,
                PropertyValue::Float(default),
                Some(min),
                Some(max),
                Some(0.1),
            );
        }
        define_builtin_enum_property(
            properties,
            effect_type,
            "alpha",
            group,
            "Alpha",
            "bicubic",
            [("bilinear", "双线性"), ("bicubic", "双三次")]
                .into_iter()
                .map(|(key, label)| {
                    ParameterEnumOption::new(
                        key,
                        label,
                        format!("mondrian.effect.detail_preserving_upscale.alpha.{key}"),
                    )
                })
                .collect(),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let [scale, reduce_noise, detail, alpha] = ["scale", "reduce_noise", "detail", "alpha"]
            .map(|parameter| builtin_parameter_id(effect_type, parameter));
        Arc::new(move |effect, context, graph| {
            let invalid = |reason| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let alpha = match effect.evaluate_enum_parameter(&alpha, context.time).as_deref() {
                Some("bilinear") => crate::UpscaleAlpha::Bilinear,
                Some("bicubic") | None => crate::UpscaleAlpha::Bicubic,
                Some(_) => return Err(invalid("unknown upscale alpha mode".into())),
            };
            let grade = crate::DetailPreservingUpscaleGrade::new(
                effect.evaluate_f32_parameter(&scale, context.time, 100.0),
                effect.evaluate_f32_parameter(&reduce_noise, context.time, 0.0),
                effect.evaluate_f32_parameter(&detail, context.time, 50.0),
                alpha,
            )
            .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::DetailPreservingUpscale { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static CHROMATIC_ABERRATION_REMOVAL: Builtin = Builtin {
    define: |properties, effect_type| {
        let amount = f64::from(crate::CHROMATIC_ABERRATION_REMOVAL_MAX_AMOUNT);
        let edge = f64::from(crate::CHROMATIC_ABERRATION_REMOVAL_MAX_EDGE_SCALE);
        for (parameter, label, limit, step) in [
            ("lateral", "横向色差", amount, 0.01),
            ("longitudinal", "纵向色差", amount, 0.01),
            ("edge_scale", "边缘缩放", edge, 0.1),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "色差校正",
                label,
                PropertyValue::Float(0.0),
                Some(-limit),
                Some(limit),
                Some(step),
            );
        }
        define_builtin_property(
            properties,
            effect_type,
            "centre",
            "色差校正",
            "中心",
            PropertyValue::Vec2(glam::Vec2::splat(0.5)),
            Some(0.0),
            Some(1.0),
            Some(0.001),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let lateral_id = builtin_parameter_id(effect_type, "lateral");
        let longitudinal_id = builtin_parameter_id(effect_type, "longitudinal");
        let edge_id = builtin_parameter_id(effect_type, "edge_scale");
        let centre_id = builtin_parameter_id(effect_type, "centre");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let number =
                |id: &ParameterId, field: &str| match effect.evaluate_parameter(id, context.time) {
                    Some(PropertyValue::Float(value)) => Ok(value),
                    Some(PropertyValue::Int(value)) => Ok(value as f32),
                    Some(_) => Err(invalid(format!("{field} must be a number"))),
                    None => Ok(0.0),
                };
            let centre = match effect.evaluate_parameter(&centre_id, context.time) {
                Some(PropertyValue::Vec2(value)) => value.to_array(),
                Some(PropertyValue::DoubleVec2(value)) => {
                    if !value.iter().all(|component| (0.0..=1.0).contains(component)) {
                        return Err(invalid("centre must be a finite point within 0..=1".into()));
                    }
                    value.map(|component| component as f32)
                }
                Some(_) => return Err(invalid("centre must be a point".into())),
                None => [0.5, 0.5],
            };
            let grade = crate::ChromaticAberrationRemovalGrade::new(
                number(&lateral_id, "lateral")?,
                number(&longitudinal_id, "longitudinal")?,
                number(&edge_id, "edge_scale")?,
                centre,
            )
            .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::ChromaticAberrationRemoval { grade });
            }
            Ok(())
        })
    }),
};

// Share the prepared implementation while keeping each schema independently
// registered, just like other members of the restoration family.
const CLIP_MOTION: Builtin = Builtin {
    define: clip_motion::define_properties,
    factory: Factory::Prepared(|_| Arc::new(|effect, _, _| clip_motion::prepare(effect))),
};

pub(super) static CAMERA_TRACKER: Builtin = CLIP_MOTION;
pub(super) static PLANAR_TRACKER: Builtin = CLIP_MOTION;
pub(super) static AUTO_REFRAME: Builtin = CLIP_MOTION;
pub(super) static ROLLING_SHUTTER_REPAIR: Builtin = CLIP_MOTION;
pub(super) static SPHERICAL_STABILIZER: Builtin = CLIP_MOTION;

pub(super) static POINT_TRACKER: Builtin = Builtin {
    define: |properties, _| point_tracker::define_properties(properties),
    factory: Factory::Prepared(|_| Arc::new(|effect, _, _| point_tracker::prepare(effect))),
};

pub(super) static STABILIZER: Builtin = Builtin {
    define: |properties, _| stabilizer::define_properties(properties),
    factory: Factory::Prepared(|_| Arc::new(|effect, _, _| stabilizer::prepare(effect))),
};

pub(super) static DEINTERLACE: Builtin = Builtin {
    define: |properties, effect_type| {
        // The documented default (softness 0) rebuilds every odd row from
        // the single nearest retained row, which already changes pixels, so
        // the builder always appends the node.
        define_builtin_property(
            properties,
            effect_type,
            "softness",
            "去交错",
            "柔和度",
            PropertyValue::Float(crate::DEINTERLACE_DEFAULT_SOFTNESS),
            Some(crate::DEINTERLACE_MIN_SOFTNESS as f64),
            Some(crate::DEINTERLACE_MAX_SOFTNESS as f64),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let softness_id = builtin_parameter_id(effect_type, "softness");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let softness = match effect.evaluate_parameter(&softness_id, context.time) {
                Some(PropertyValue::Float(value)) => value,
                Some(PropertyValue::Int(value)) => value as f32,
                Some(_) => return Err(invalid("去交错的柔和度必须是数值".to_string())),
                None => crate::DEINTERLACE_DEFAULT_SOFTNESS,
            };
            let grade = crate::DeinterlaceGrade::new(softness)
                .map_err(|error| invalid(error.to_string()))?;
            // Even the zero softness rebuilds the odd rows, so there is no
            // identity configuration to elide.
            graph.append_unary(EffectRenderOp::Deinterlace { grade });
            Ok(())
        })
    }),
};

pub(super) static OBJECT_REMOVAL: Builtin = Builtin {
    define: object_removal::define_properties,
    factory: Factory::Frame(object_removal::graph_builder),
};

pub(super) static DEAD_PIXEL_FIXER: Builtin = Builtin {
    define: dead_pixel_fixer::define_properties,
    factory: Factory::Frame(dead_pixel_fixer::graph_builder),
};

pub(super) static DENOISE: Builtin = Builtin {
    define: denoise::define_properties,
    factory: Factory::Frame(|_| Arc::new(denoise::build_graph)),
};
