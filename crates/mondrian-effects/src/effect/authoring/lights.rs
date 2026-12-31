//! Property schemas and graph factories for lights.

use super::*;

pub(super) static DROP_SHADOW: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "color",
            "投影",
            "阴影颜色",
            PropertyValue::Color(mondrian_core::Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "opacity",
            "投影",
            "不透明度",
            PropertyValue::Float(127.5),
            Some(0.0),
            Some(crate::DROP_SHADOW_AUTHOR_MAX_OPACITY as f64),
            Some(0.5),
        );
        define_builtin_property(
            properties,
            effect_type,
            "direction",
            "投影",
            "方向",
            PropertyValue::Float(135.0),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "distance",
            "投影",
            "距离",
            PropertyValue::Float(5.0),
            Some(0.0),
            Some(crate::DROP_SHADOW_AUTHOR_MAX_DISTANCE_PIXELS as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "softness",
            "投影",
            "柔和度",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(crate::DROP_SHADOW_AUTHOR_MAX_SOFTNESS_PIXELS as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "shadow_only",
            "投影",
            "仅阴影",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
    },
    factory: Factory::Frame(|effect_type| {
        let color_id = builtin_parameter_id(effect_type, "color");
        let opacity_id = builtin_parameter_id(effect_type, "opacity");
        let direction_id = builtin_parameter_id(effect_type, "direction");
        let distance_id = builtin_parameter_id(effect_type, "distance");
        let softness_id = builtin_parameter_id(effect_type, "softness");
        let shadow_only_id = builtin_parameter_id(effect_type, "shadow_only");
        Arc::new(move |effect, context, graph| {
            let Some(PropertyValue::Color(color)) =
                effect.evaluate_parameter(&color_id, context.time)
            else {
                return Err(EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: "drop shadow requires a shadow color".to_owned(),
                });
            };
            let opacity = effect.evaluate_f32_parameter(&opacity_id, context.time, 127.5);
            let direction = effect.evaluate_f32_parameter(&direction_id, context.time, 135.0);
            let distance = effect.evaluate_f32_parameter(&distance_id, context.time, 5.0);
            let softness = effect.evaluate_f32_parameter(&softness_id, context.time, 0.0);
            let shadow_only = match effect.evaluate_parameter(&shadow_only_id, context.time) {
                Some(PropertyValue::Bool(value)) => value,
                None => false,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "drop shadow shadow_only must be a boolean".to_owned(),
                    });
                }
            };
            let grade = crate::DropShadowGrade::new(
                color,
                opacity,
                direction,
                distance,
                softness,
                shadow_only,
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::DropShadow { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static LENS_FLARE: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "centre_x",
            "镜头光晕",
            "中心 X",
            PropertyValue::Float(102.4),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "centre_y",
            "镜头光晕",
            "中心 Y",
            PropertyValue::Float(102.4),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "brightness",
            "镜头光晕",
            "光晕亮度",
            PropertyValue::Float(100.0),
            Some(0.0),
            Some(f64::from(crate::LENS_FLARE_MAX_BRIGHTNESS_PERCENT)),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "blend_with_original",
            "镜头光晕",
            "与原始图像混合",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(100.0),
            Some(0.1),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "lens_type",
            "镜头光晕",
            "镜头类型",
            "zoom_50_300",
            vec![
                ParameterEnumOption::new(
                    "zoom_50_300",
                    "50-300mm 变焦",
                    "mondrian.effect.lens_flare.lens_type.zoom_50_300",
                ),
                ParameterEnumOption::new(
                    "prime_35",
                    "35mm 定焦",
                    "mondrian.effect.lens_flare.lens_type.prime_35",
                ),
                ParameterEnumOption::new(
                    "prime_105",
                    "105mm 定焦",
                    "mondrian.effect.lens_flare.lens_type.prime_105",
                ),
            ],
        );
    },
    factory: Factory::Frame(|effect_type| {
        let centre_x_id = builtin_parameter_id(effect_type, "centre_x");
        let centre_y_id = builtin_parameter_id(effect_type, "centre_y");
        let brightness_id = builtin_parameter_id(effect_type, "brightness");
        let blend_id = builtin_parameter_id(effect_type, "blend_with_original");
        let lens_id = builtin_parameter_id(effect_type, "lens_type");
        Arc::new(move |effect, context, graph| {
            let lens =
                match effect.evaluate_parameter(&lens_id, context.time) {
                    Some(PropertyValue::Enum(key)) => crate::LensFlareType::from_key(&key)
                        .ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: format!("lens flare type {key} is not a declared option"),
                        })?,
                    Some(_) => {
                        return Err(EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: "lens flare type must be an enum option".to_string(),
                        })
                    }
                    None => crate::LensFlareType::Zoom50To300,
                };
            let mut grade = crate::LensFlareGrade::new(
                effect.evaluate_f32_parameter(&brightness_id, context.time, 100.0),
                effect.evaluate_f32_parameter(&blend_id, context.time, 0.0) / 100.0,
                [
                    effect.evaluate_f32_parameter(&centre_x_id, context.time, 102.4),
                    effect.evaluate_f32_parameter(&centre_y_id, context.time, 102.4),
                ],
                lens,
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            if let Some(grid) = reference_grid(effect, FLARE_GRID)? {
                grade = grade.with_reference_grid(grid).map_err(|_| {
                    EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "lens flare reference grid requires positive dimensions".to_owned(),
                    }
                })?;
            }
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::LensFlare { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static GLOW: Builtin = Builtin {
    define: |properties, effect_type| {
        for (parameter, name, value, minimum, maximum, step) in [
            (
                "threshold",
                "阈值",
                crate::GLOW_DEFAULT_THRESHOLD,
                0.0,
                crate::GLOW_AUTHOR_MAX_THRESHOLD,
                1.0,
            ),
            (
                "radius",
                "半径",
                crate::GLOW_DEFAULT_RADIUS_PIXELS,
                0.0,
                crate::GLOW_AUTHOR_MAX_RADIUS_PIXELS,
                0.1,
            ),
            (
                "strength",
                "强度",
                crate::GLOW_DEFAULT_STRENGTH,
                0.0,
                crate::GLOW_AUTHOR_MAX_STRENGTH,
                1.0,
            ),
            (
                "composite_original",
                "合成原始项目",
                crate::GlowComposite::OnTop.as_menu() as f32,
                1.0,
                3.0,
                1.0,
            ),
            (
                "operation",
                "发光操作",
                crate::GlowOperation::Screen.as_menu() as f32,
                1.0,
                25.0,
                1.0,
            ),
            (
                "colors",
                "发光颜色",
                crate::GlowColors::Original.as_menu() as f32,
                1.0,
                3.0,
                1.0,
            ),
            (
                "color_loops",
                "颜色循环",
                crate::GLOW_DEFAULT_COLOR_LOOPS,
                crate::GLOW_AUTHOR_MIN_COLOR_LOOPS,
                crate::GLOW_AUTHOR_MAX_COLOR_LOOPS,
                0.01,
            ),
            (
                "midpoint",
                "A/B 中点",
                crate::GLOW_DEFAULT_MIDPOINT,
                crate::GLOW_AUTHOR_MIN_MIDPOINT,
                crate::GLOW_AUTHOR_MAX_MIDPOINT,
                0.001,
            ),
            (
                "dimensions",
                "发光维度",
                crate::GlowDimensions::Both.as_menu() as f32,
                1.0,
                3.0,
                1.0,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "发光",
                name,
                PropertyValue::Float(value),
                Some(f64::from(minimum)),
                Some(f64::from(maximum)),
                Some(step),
            );
        }
        define_builtin_property(
            properties,
            effect_type,
            "color_phase",
            "发光",
            "色彩相位",
            PropertyValue::Float(crate::GLOW_DEFAULT_COLOR_PHASE),
            None,
            None,
            Some(1.0),
        );
        for (parameter, name, value) in [
            ("color_a", "颜色 A", [1.0f32, 1.0, 1.0]),
            ("color_b", "颜色 B", [0.0f32, 0.0, 0.0]),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "发光",
                name,
                PropertyValue::Color(Color { r: value[0], g: value[1], b: value[2], a: 1.0 }),
                None,
                None,
                None,
            );
        }
        define_builtin_enum_property(
            properties,
            effect_type,
            "based_on",
            "发光",
            "发光基于",
            "color",
            vec![
                ParameterEnumOption::new(
                    "color",
                    "颜色通道",
                    "mondrian.effect.glow.based_on.color",
                ),
                ParameterEnumOption::new(
                    "alpha",
                    "Alpha 通道",
                    "mondrian.effect.glow.based_on.alpha",
                ),
            ],
        );
    },
    factory: Factory::Frame(|effect_type| {
        let based_on_id = builtin_parameter_id(effect_type, "based_on");
        let threshold_id = builtin_parameter_id(effect_type, "threshold");
        let radius_id = builtin_parameter_id(effect_type, "radius");
        let strength_id = builtin_parameter_id(effect_type, "strength");
        let composite_id = builtin_parameter_id(effect_type, "composite_original");
        let operation_id = builtin_parameter_id(effect_type, "operation");
        let colors_id = builtin_parameter_id(effect_type, "colors");
        let color_loops_id = builtin_parameter_id(effect_type, "color_loops");
        let color_phase_id = builtin_parameter_id(effect_type, "color_phase");
        let midpoint_id = builtin_parameter_id(effect_type, "midpoint");
        let color_a_id = builtin_parameter_id(effect_type, "color_a");
        let color_b_id = builtin_parameter_id(effect_type, "color_b");
        let dimensions_id = builtin_parameter_id(effect_type, "dimensions");
        Arc::new(move |effect, context, graph| {
            let based_on = match effect.evaluate_parameter(&based_on_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::GlowBasedOn::from_key(&key)
                    .filter(|mode| *mode != crate::GlowBasedOn::ColorAndAlpha),
                _ => None,
            }
            .ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: "glow based on must be color or alpha".to_owned(),
            })?;
            let menu = |parameter_id: &ParameterId, fallback: u32| -> u32 {
                let value = effect.evaluate_f32_parameter(
                    parameter_id,
                    context.time,
                    f32::from(fallback as u16),
                );
                // An animated value lands on the nearest menu entry; the
                // `from_menu` parsers below fail closed outside the authored
                // range.
                value.round().max(0.0) as u32
            };
            let composite = crate::GlowComposite::from_menu(menu(
                &composite_id,
                crate::GlowComposite::OnTop.as_menu(),
            ))
            .ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: "glow composite original is outside the authored 1..=3 menu".to_string(),
            })?;
            let operation = crate::GlowOperation::from_menu(menu(
                &operation_id,
                crate::GlowOperation::Screen.as_menu(),
            ))
            .ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: "glow operation is outside the authored 1..=25 menu".to_string(),
            })?;
            let colors = crate::GlowColors::from_menu(menu(
                &colors_id,
                crate::GlowColors::Original.as_menu(),
            ))
            .ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: "glow colours is outside the authored 1..=3 menu".to_string(),
            })?;
            let dimensions = crate::GlowDimensions::from_menu(menu(
                &dimensions_id,
                crate::GlowDimensions::Both.as_menu(),
            ))
            .ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: "glow dimensions is outside the authored 1..=3 menu".to_string(),
            })?;
            let colour = |parameter_id: &ParameterId,
                          name: &str,
                          fallback: [f32; 3]|
             -> Result<[f32; 3], EffectGraphBuildError> {
                match effect.evaluate_parameter(parameter_id, context.time) {
                    Some(PropertyValue::Color(color)) => Ok([color.r, color.g, color.b]),
                    Some(_) => Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: format!("glow {name} must be a colour"),
                    }),
                    None => Ok(fallback),
                }
            };
            let grade = crate::GlowGrade::for_space(
                crate::GlowParameters {
                    based_on,
                    threshold: effect.evaluate_f32_parameter(
                        &threshold_id,
                        context.time,
                        crate::GLOW_DEFAULT_THRESHOLD,
                    ),
                    radius: effect.evaluate_f32_parameter(
                        &radius_id,
                        context.time,
                        crate::GLOW_DEFAULT_RADIUS_PIXELS,
                    ),
                    strength: effect.evaluate_f32_parameter(
                        &strength_id,
                        context.time,
                        crate::GLOW_DEFAULT_STRENGTH,
                    ),
                    composite_original: composite,
                    operation,
                    colors,
                    color_loops: effect.evaluate_f32_parameter(
                        &color_loops_id,
                        context.time,
                        crate::GLOW_DEFAULT_COLOR_LOOPS,
                    ),
                    color_phase: effect.evaluate_f32_parameter(
                        &color_phase_id,
                        context.time,
                        crate::GLOW_DEFAULT_COLOR_PHASE,
                    ),
                    midpoint: effect.evaluate_f32_parameter(
                        &midpoint_id,
                        context.time,
                        crate::GLOW_DEFAULT_MIDPOINT,
                    ),
                    color_a: colour(&color_a_id, "colour A", [1.0, 1.0, 1.0])?,
                    color_b: colour(&color_b_id, "colour B", [0.0, 0.0, 0.0])?,
                    dimensions,
                },
                context.working_color_space,
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Glow { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static HIGHLIGHT: Builtin = Builtin {
    define: |properties, effect_type| {
        // The fourteen authored values mirror Resolve Fusion's Highlight:
        // the threshold window and curve that choose the bright pixels, the
        // streak ray (count, length, angle), the per-channel tint, the merge
        // switch and the mask that is declared but not yet consumed.
        define_builtin_property(
            properties,
            effect_type,
            "alpha_scale",
            "高光提取",
            "Alpha比例",
            PropertyValue::Float(crate::HIGHLIGHT_DEFAULT_ALPHA_SCALE),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "low",
            "高光提取",
            "低",
            PropertyValue::Float(crate::HIGHLIGHT_DEFAULT_LOW),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "merge_over",
            "高光提取",
            "向上合并",
            PropertyValue::Float(1.0),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "curve",
            "高光提取",
            "曲线",
            PropertyValue::Float(crate::HIGHLIGHT_DEFAULT_CURVE),
            Some(crate::HIGHLIGHT_MIN_CURVE as f64),
            Some(crate::HIGHLIGHT_MAX_CURVE as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "points",
            "高光提取",
            "点的数量",
            PropertyValue::Float(crate::HIGHLIGHT_DEFAULT_POINTS as f32),
            Some(crate::HIGHLIGHT_MIN_POINTS as f64),
            Some(crate::HIGHLIGHT_MAX_POINTS as f64),
            Some(1.0),
        );
        for (parameter, label) in [
            ("red_scale", "红色比例"),
            ("green_scale", "绿色比例"),
            ("blue_scale", "蓝色比例"),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "高光提取",
                label,
                PropertyValue::Float(1.0),
                Some(0.0),
                Some(crate::HIGHLIGHT_MAX_SCALE as f64),
                Some(0.01),
            );
        }
        define_builtin_property(
            properties,
            effect_type,
            "angle",
            "高光提取",
            "角度",
            PropertyValue::Float(crate::HIGHLIGHT_DEFAULT_ANGLE_DEGREES),
            Some(-180.0),
            Some(180.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "length",
            "高光提取",
            "长度",
            PropertyValue::Float(crate::HIGHLIGHT_DEFAULT_LENGTH),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "colour_scale",
            "高光提取",
            "颜色比例",
            PropertyValue::Float(crate::HIGHLIGHT_DEFAULT_COLOUR_SCALE),
            Some(0.0),
            Some(crate::HIGHLIGHT_MAX_SCALE as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "high",
            "高光提取",
            "高",
            PropertyValue::Float(crate::HIGHLIGHT_DEFAULT_HIGH),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "highlight_mask",
            "高光提取",
            "高光遮罩",
            PropertyValue::MaskReference(None),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "mask_layer",
            "高光提取",
            "高光遮罩 Layering",
            PropertyValue::Int(1),
            Some(1.0),
            Some(19.0),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let mask_id = builtin_parameter_id(effect_type, "highlight_mask");
        let mask_layer_id = builtin_parameter_id(effect_type, "mask_layer");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            fn read(
                effect: &EffectNode,
                context: EffectEvalContext,
                invalid: &dyn Fn(String) -> EffectGraphBuildError,
                parameter: &str,
                fallback: f32,
            ) -> Result<f32, EffectGraphBuildError> {
                let id = builtin_parameter_id(&effect.effect_type, parameter);
                match effect.evaluate_parameter(&id, context.time) {
                    Some(PropertyValue::Float(value)) => Ok(value),
                    Some(PropertyValue::Int(value)) => Ok(value as f32),
                    Some(_) => Err(invalid(format!("高光提取的 {parameter} 必须是数值"))),
                    None => Ok(fallback),
                }
            }
            // A bound mask would have to gate the streak through the mask
            // path; that path is not part of this slice, so authoring one
            // fails closed instead of silently ignoring it.
            if matches!(
                effect.evaluate_mask_reference_parameter(&mask_id),
                Some(Some(_))
            ) {
                return Err(invalid("高光提取的高光遮罩尚未支持".to_owned()));
            }
            // The layer selector is inert until the mask path lands, but an
            // out-of-range value is still an authoring mistake.
            if let Some(value) = effect.evaluate_parameter(&mask_layer_id, context.time) {
                match value {
                    PropertyValue::Int(layer) if (1..=19).contains(&layer) => {}
                    _ => {
                        return Err(invalid(
                            "高光提取的高光遮罩 Layering 必须是 1 到 19 的整数".to_owned(),
                        ));
                    }
                }
            }
            let defaults = crate::HighlightParameters::default();
            let mut parameters = defaults;
            parameters.alpha_scale = read(
                effect,
                context,
                &invalid,
                "alpha_scale",
                defaults.alpha_scale,
            )?;
            parameters.low = read(effect, context, &invalid, "low", defaults.low)?;
            parameters.high = read(effect, context, &invalid, "high", defaults.high)?;
            parameters.merge_over =
                read(effect, context, &invalid, "merge_over", defaults.merge_over)?;
            parameters.curve = read(effect, context, &invalid, "curve", defaults.curve)?;
            parameters.points = read(effect, context, &invalid, "points", defaults.points)?;
            parameters.red_scale =
                read(effect, context, &invalid, "red_scale", defaults.red_scale)?;
            parameters.green_scale = read(
                effect,
                context,
                &invalid,
                "green_scale",
                defaults.green_scale,
            )?;
            parameters.blue_scale =
                read(effect, context, &invalid, "blue_scale", defaults.blue_scale)?;
            parameters.angle_degrees =
                read(effect, context, &invalid, "angle", defaults.angle_degrees)?;
            parameters.length = read(effect, context, &invalid, "length", defaults.length)?;
            parameters.colour_scale = read(
                effect,
                context,
                &invalid,
                "colour_scale",
                defaults.colour_scale,
            )?;
            let grade = crate::HighlightGrade::new(parameters)
                .map_err(|error| invalid(error.to_string()))?;
            // A zero alpha scale with no merge is the identity, so no node
            // is appended.
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Highlight { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static LIGHT_SWEEP: Builtin = Builtin {
    define: |properties, effect_type| {
        // The nine authored values mirror the kernel: the beam centre and
        // direction, the falloff shape, the beam and edge measures, the
        // light tint and the reception mode.
        define_builtin_property(
            properties,
            effect_type,
            "centre",
            "扫光",
            "中心",
            PropertyValue::Vec2(glam::Vec2::new(
                crate::LIGHT_SWEEP_DEFAULT_CENTRE[0],
                crate::LIGHT_SWEEP_DEFAULT_CENTRE[1],
            )),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "direction",
            "扫光",
            "方向",
            PropertyValue::Float(crate::LIGHT_SWEEP_DEFAULT_DIRECTION),
            Some(-180.0),
            Some(180.0),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "shape",
            "扫光",
            "形状",
            crate::LightSweepShape::Soft.as_key(),
            crate::LightSweepShape::ALL
                .iter()
                .map(|shape| {
                    ParameterEnumOption::new(
                        shape.as_key(),
                        shape.label(),
                        format!("builtin.light_sweep.shape.{}", shape.as_key()),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "width",
            "扫光",
            "宽度",
            PropertyValue::Float(crate::LIGHT_SWEEP_DEFAULT_WIDTH),
            Some(crate::LIGHT_SWEEP_MIN_WIDTH as f64),
            Some(crate::LIGHT_SWEEP_MAX_WIDTH as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "sweep_intensity",
            "扫光",
            "扫光强度",
            PropertyValue::Float(crate::LIGHT_SWEEP_DEFAULT_SWEEP_INTENSITY),
            Some(crate::LIGHT_SWEEP_MIN_INTENSITY as f64),
            Some(crate::LIGHT_SWEEP_MAX_INTENSITY as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "edge_intensity",
            "扫光",
            "边缘强度",
            PropertyValue::Float(crate::LIGHT_SWEEP_DEFAULT_EDGE_INTENSITY),
            Some(crate::LIGHT_SWEEP_MIN_INTENSITY as f64),
            Some(crate::LIGHT_SWEEP_MAX_INTENSITY as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "edge_thickness",
            "扫光",
            "边缘厚度",
            PropertyValue::Float(crate::LIGHT_SWEEP_DEFAULT_EDGE_THICKNESS),
            Some(0.0),
            Some(crate::LIGHT_SWEEP_MAX_EDGE_THICKNESS as f64),
            Some(0.5),
        );
        define_builtin_property(
            properties,
            effect_type,
            "light_color",
            "扫光",
            "光照颜色",
            PropertyValue::Color(Color {
                r: crate::LIGHT_SWEEP_DEFAULT_LIGHT_COLOR[0],
                g: crate::LIGHT_SWEEP_DEFAULT_LIGHT_COLOR[1],
                b: crate::LIGHT_SWEEP_DEFAULT_LIGHT_COLOR[2],
                a: 1.0,
            }),
            None,
            None,
            None,
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "reception",
            "扫光",
            "光接收",
            crate::LightSweepReception::Screen.as_key(),
            crate::LightSweepReception::ALL
                .iter()
                .map(|reception| {
                    ParameterEnumOption::new(
                        reception.as_key(),
                        reception.label(),
                        format!("builtin.light_sweep.reception.{}", reception.as_key()),
                    )
                })
                .collect(),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let centre_id = builtin_parameter_id(effect_type, "centre");
        let shape_id = builtin_parameter_id(effect_type, "shape");
        let light_color_id = builtin_parameter_id(effect_type, "light_color");
        let reception_id = builtin_parameter_id(effect_type, "reception");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            fn read(
                effect: &EffectNode,
                context: EffectEvalContext,
                invalid: &dyn Fn(String) -> EffectGraphBuildError,
                parameter: &str,
                fallback: f32,
            ) -> Result<f32, EffectGraphBuildError> {
                let id = builtin_parameter_id(&effect.effect_type, parameter);
                match effect.evaluate_parameter(&id, context.time) {
                    Some(PropertyValue::Float(value)) => Ok(value),
                    Some(PropertyValue::Int(value)) => Ok(value as f32),
                    Some(_) => Err(invalid(format!("扫光的参数 {parameter} 必须是数值"))),
                    None => Ok(fallback),
                }
            }
            fn read_enum<T: Copy>(
                effect: &EffectNode,
                context: EffectEvalContext,
                invalid: &dyn Fn(String) -> EffectGraphBuildError,
                id: &ParameterId,
                name: &str,
                from_key: fn(&str) -> Option<T>,
            ) -> Result<Option<T>, EffectGraphBuildError> {
                match effect.evaluate_parameter(id, context.time) {
                    Some(PropertyValue::Enum(key)) => match from_key(&key) {
                        Some(value) => Ok(Some(value)),
                        None => Err(invalid(format!("扫光的{name}没有对应的菜单项 {key}"))),
                    },
                    Some(_) => Err(invalid(format!("扫光的{name}必须是菜单项"))),
                    None => Ok(None),
                }
            }
            let defaults = crate::LightSweepParameters::default();
            let mut parameters = defaults;
            match effect.evaluate_parameter(&centre_id, context.time) {
                Some(PropertyValue::Vec2(centre)) => {
                    parameters.centre = [centre.x, centre.y];
                }
                Some(_) => return Err(invalid("扫光的中心必须是二维坐标".to_string())),
                None => {}
            }
            parameters.direction =
                read(effect, context, &invalid, "direction", defaults.direction)?;
            if let Some(value) = read_enum(
                effect,
                context,
                &invalid,
                &shape_id,
                "形状",
                crate::LightSweepShape::from_key,
            )? {
                parameters.shape = value;
            }
            parameters.width = read(effect, context, &invalid, "width", defaults.width)?;
            parameters.sweep_intensity = read(
                effect,
                context,
                &invalid,
                "sweep_intensity",
                defaults.sweep_intensity,
            )?;
            parameters.edge_intensity = read(
                effect,
                context,
                &invalid,
                "edge_intensity",
                defaults.edge_intensity,
            )?;
            parameters.edge_thickness = read(
                effect,
                context,
                &invalid,
                "edge_thickness",
                defaults.edge_thickness,
            )?;
            match effect.evaluate_parameter(&light_color_id, context.time) {
                Some(PropertyValue::Color(color)) => {
                    parameters.light_color = [color.r, color.g, color.b];
                }
                Some(_) => return Err(invalid("扫光的光照颜色必须是颜色值".to_string())),
                None => {}
            }
            if let Some(value) = read_enum(
                effect,
                context,
                &invalid,
                &reception_id,
                "光接收",
                crate::LightSweepReception::from_key,
            )? {
                parameters.reception = value;
            }
            let grade = crate::LightSweepGrade::new(parameters)
                .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::LightSweep { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static RADIAL_SHADOW: Builtin = Builtin {
    define: |properties, effect_type| {
        // The nine authored values mirror the kernel: the shadow colour
        // and opacity, the point light, the projection distance, the
        // softness, the render mode, the colour influence and the two
        // toggles.
        const GROUP: &str = "径向阴影";
        define_builtin_property(
            properties,
            effect_type,
            "shadow_color",
            GROUP,
            "阴影颜色",
            PropertyValue::Color(Color {
                r: crate::RADIAL_SHADOW_DEFAULT_COLOR[0],
                g: crate::RADIAL_SHADOW_DEFAULT_COLOR[1],
                b: crate::RADIAL_SHADOW_DEFAULT_COLOR[2],
                a: 1.0,
            }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "opacity",
            GROUP,
            "不透明度",
            PropertyValue::Float(crate::RADIAL_SHADOW_DEFAULT_OPACITY),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "light",
            GROUP,
            "光源",
            PropertyValue::Vec2(glam::Vec2::new(
                crate::RADIAL_SHADOW_DEFAULT_LIGHT[0],
                crate::RADIAL_SHADOW_DEFAULT_LIGHT[1],
            )),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "projection_distance",
            GROUP,
            "投影距离",
            PropertyValue::Float(crate::RADIAL_SHADOW_DEFAULT_PROJECTION_DISTANCE),
            Some(0.0),
            Some(crate::RADIAL_SHADOW_MAX_PROJECTION_DISTANCE as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "softness",
            GROUP,
            "柔和度",
            PropertyValue::Float(crate::RADIAL_SHADOW_DEFAULT_SOFTNESS),
            Some(0.0),
            Some(crate::RADIAL_SHADOW_MAX_SOFTNESS as f64),
            Some(0.1),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "render",
            GROUP,
            "渲染",
            crate::RadialShadowRender::Regular.as_key(),
            crate::RadialShadowRender::ALL
                .iter()
                .map(|render| {
                    ParameterEnumOption::new(
                        render.as_key(),
                        render.label(),
                        format!("builtin.radial_shadow.render.{}", render.as_key()),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "color_influence",
            GROUP,
            "颜色影响",
            PropertyValue::Float(crate::RADIAL_SHADOW_DEFAULT_COLOR_INFLUENCE),
            Some(0.0),
            Some(crate::RADIAL_SHADOW_MAX_COLOR_INFLUENCE as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "shadow_only",
            GROUP,
            "仅阴影",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "resize_layer",
            GROUP,
            "调整图层大小",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
    },
    factory: Factory::Frame(|effect_type| {
        let shadow_color_id = builtin_parameter_id(effect_type, "shadow_color");
        let opacity_id = builtin_parameter_id(effect_type, "opacity");
        let light_id = builtin_parameter_id(effect_type, "light");
        let projection_distance_id = builtin_parameter_id(effect_type, "projection_distance");
        let softness_id = builtin_parameter_id(effect_type, "softness");
        let render_id = builtin_parameter_id(effect_type, "render");
        let color_influence_id = builtin_parameter_id(effect_type, "color_influence");
        let shadow_only_id = builtin_parameter_id(effect_type, "shadow_only");
        let resize_layer_id = builtin_parameter_id(effect_type, "resize_layer");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let defaults = crate::RadialShadowParameters::default();
            let mut parameters = defaults;
            match effect.evaluate_parameter(&shadow_color_id, context.time) {
                Some(PropertyValue::Color(color)) => {
                    parameters.shadow_color = [color.r, color.g, color.b];
                }
                Some(_) => return Err(invalid("径向阴影的阴影颜色必须是颜色值".to_string())),
                None => {}
            }
            parameters.opacity =
                effect.evaluate_f32_parameter(&opacity_id, context.time, defaults.opacity);
            match effect.evaluate_parameter(&light_id, context.time) {
                Some(PropertyValue::Vec2(light)) => {
                    parameters.light = [light.x, light.y];
                }
                Some(_) => return Err(invalid("径向阴影的光源必须是二维坐标".to_string())),
                None => {}
            }
            parameters.projection_distance = effect.evaluate_f32_parameter(
                &projection_distance_id,
                context.time,
                defaults.projection_distance,
            );
            parameters.softness =
                effect.evaluate_f32_parameter(&softness_id, context.time, defaults.softness);
            match effect.evaluate_parameter(&render_id, context.time) {
                Some(PropertyValue::Enum(key)) => {
                    parameters.render = crate::RadialShadowRender::from_key(&key)
                        .ok_or_else(|| invalid(format!("径向阴影的渲染没有对应的菜单项 {key}")))?;
                }
                Some(_) => return Err(invalid("径向阴影的渲染必须是菜单项".to_string())),
                None => {}
            }
            parameters.color_influence = effect.evaluate_f32_parameter(
                &color_influence_id,
                context.time,
                defaults.color_influence,
            );
            let read_toggle =
                |id: &ParameterId, name: &str| match effect.evaluate_parameter(id, context.time) {
                    Some(PropertyValue::Bool(value)) => Ok(value),
                    None => Ok(false),
                    Some(_) => Err(invalid(format!("径向阴影的{name}必须是布尔值"))),
                };
            parameters.shadow_only = read_toggle(&shadow_only_id, "仅阴影")?;
            parameters.resize_layer = read_toggle(&resize_layer_id, "调整图层大小")?;
            let grade = crate::RadialShadowGrade::new(parameters).map_err(|error| {
                if error.parameter() == "shadow_color" {
                    invalid("径向阴影的阴影颜色必须是颜色值".to_string())
                } else {
                    invalid(format!("径向阴影的参数 {} 必须是数值", error.parameter()))
                }
            })?;
            // The kernel resolves the light position and the softness radius
            // from the frame size when it runs, so the builder never reads
            // the frame and the stored grade stays frame-relative.
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::RadialShadow { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static LIGHT_RAYS: Builtin = Builtin {
    define: light_rays::define_properties,
    factory: Factory::Frame(light_rays::graph_builder),
};

pub(super) static LIGHTING_EFFECTS: Builtin = Builtin {
    define: lighting_effects::define_properties,
    factory: Factory::Frame(lighting_effects::graph_builder),
};

pub(super) static BEAM: Builtin = Builtin {
    define: |properties, effect_type| {
        // The eleven authored values mirror the kernel: the two endpoints,
        // the visible length and highlight phase, the two end thicknesses,
        // the falloff, the two tint colours, the perspective scale and the
        // compositing weight.
        define_builtin_property(
            properties,
            effect_type,
            "start",
            "光束",
            "起始点",
            PropertyValue::Vec2(glam::Vec2::new(
                crate::BEAM_DEFAULT_START[0],
                crate::BEAM_DEFAULT_START[1],
            )),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "end",
            "光束",
            "结束点",
            PropertyValue::Vec2(glam::Vec2::new(
                crate::BEAM_DEFAULT_END[0],
                crate::BEAM_DEFAULT_END[1],
            )),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "length",
            "光束",
            "长度",
            PropertyValue::Float(crate::BEAM_DEFAULT_LENGTH),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "time",
            "光束",
            "时间",
            PropertyValue::Float(crate::BEAM_DEFAULT_TIME),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "thickness_start",
            "光束",
            "起始厚度",
            PropertyValue::Float(crate::BEAM_DEFAULT_THICKNESS),
            Some(0.0),
            Some(crate::BEAM_MAX_THICKNESS as f64),
            Some(0.5),
        );
        define_builtin_property(
            properties,
            effect_type,
            "thickness_end",
            "光束",
            "结束厚度",
            PropertyValue::Float(crate::BEAM_DEFAULT_THICKNESS),
            Some(0.0),
            Some(crate::BEAM_MAX_THICKNESS as f64),
            Some(0.5),
        );
        define_builtin_property(
            properties,
            effect_type,
            "softness",
            "光束",
            "柔和度",
            PropertyValue::Float(crate::BEAM_DEFAULT_SOFTNESS),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "inside_color",
            "光束",
            "内部颜色",
            PropertyValue::Color(Color {
                r: crate::BEAM_DEFAULT_INSIDE_COLOUR[0],
                g: crate::BEAM_DEFAULT_INSIDE_COLOUR[1],
                b: crate::BEAM_DEFAULT_INSIDE_COLOUR[2],
                a: 1.0,
            }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "outside_color",
            "光束",
            "外部颜色",
            PropertyValue::Color(Color {
                r: crate::BEAM_DEFAULT_OUTSIDE_COLOUR[0],
                g: crate::BEAM_DEFAULT_OUTSIDE_COLOUR[1],
                b: crate::BEAM_DEFAULT_OUTSIDE_COLOUR[2],
                a: 1.0,
            }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "perspective",
            "光束",
            "3D 透视",
            PropertyValue::Float(crate::BEAM_DEFAULT_PERSPECTIVE),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "composite",
            "光束",
            "在原始图像上合成",
            PropertyValue::Float(crate::BEAM_DEFAULT_COMPOSITE),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let start_id = builtin_parameter_id(effect_type, "start");
        let end_id = builtin_parameter_id(effect_type, "end");
        let inside_color_id = builtin_parameter_id(effect_type, "inside_color");
        let outside_color_id = builtin_parameter_id(effect_type, "outside_color");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            fn read(
                effect: &EffectNode,
                context: EffectEvalContext,
                invalid: &dyn Fn(String) -> EffectGraphBuildError,
                parameter: &str,
                fallback: f32,
            ) -> Result<f32, EffectGraphBuildError> {
                let id = builtin_parameter_id(&effect.effect_type, parameter);
                match effect.evaluate_parameter(&id, context.time) {
                    Some(PropertyValue::Float(value)) => Ok(value),
                    Some(PropertyValue::Int(value)) => Ok(value as f32),
                    Some(_) => Err(invalid(format!("光束的参数 {parameter} 必须是数值"))),
                    None => Ok(fallback),
                }
            }
            let defaults = crate::BeamParameters::default();
            let mut parameters = defaults;
            match effect.evaluate_parameter(&start_id, context.time) {
                Some(PropertyValue::Vec2(point)) => {
                    parameters.start = [point.x, point.y];
                }
                Some(_) => return Err(invalid("光束的起始点必须是二维坐标".to_string())),
                None => {}
            }
            match effect.evaluate_parameter(&end_id, context.time) {
                Some(PropertyValue::Vec2(point)) => {
                    parameters.end = [point.x, point.y];
                }
                Some(_) => return Err(invalid("光束的结束点必须是二维坐标".to_string())),
                None => {}
            }
            parameters.length = read(effect, context, &invalid, "length", defaults.length)?;
            parameters.time = read(effect, context, &invalid, "time", defaults.time)?;
            parameters.thickness_start = read(
                effect,
                context,
                &invalid,
                "thickness_start",
                defaults.thickness_start,
            )?;
            parameters.thickness_end = read(
                effect,
                context,
                &invalid,
                "thickness_end",
                defaults.thickness_end,
            )?;
            parameters.softness = read(effect, context, &invalid, "softness", defaults.softness)?;
            match effect.evaluate_parameter(&inside_color_id, context.time) {
                Some(PropertyValue::Color(color)) => {
                    parameters.inside_color = [color.r, color.g, color.b];
                }
                Some(_) => return Err(invalid("光束的内部颜色必须是颜色值".to_string())),
                None => {}
            }
            match effect.evaluate_parameter(&outside_color_id, context.time) {
                Some(PropertyValue::Color(color)) => {
                    parameters.outside_color = [color.r, color.g, color.b];
                }
                Some(_) => return Err(invalid("光束的外部颜色必须是颜色值".to_string())),
                None => {}
            }
            parameters.perspective = read(
                effect,
                context,
                &invalid,
                "perspective",
                defaults.perspective,
            )?;
            parameters.composite =
                read(effect, context, &invalid, "composite", defaults.composite)?;
            let grade =
                crate::BeamGrade::new(parameters).map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Beam { grade });
            }
            Ok(())
        })
    }),
};
