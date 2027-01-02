//! Property schemas and graph factories for color filters.

use super::*;

pub(super) static CHANNEL_MIXER: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "red_red",
            "通道混合器",
            "红 - 红",
            PropertyValue::Float(100.0),
            Some(crate::CHANNEL_MIXER_WEIGHT_MIN as f64),
            Some(crate::CHANNEL_MIXER_WEIGHT_MAX as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "red_green",
            "通道混合器",
            "红 - 绿",
            PropertyValue::Float(0.0),
            Some(crate::CHANNEL_MIXER_WEIGHT_MIN as f64),
            Some(crate::CHANNEL_MIXER_WEIGHT_MAX as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "red_blue",
            "通道混合器",
            "红 - 蓝",
            PropertyValue::Float(0.0),
            Some(crate::CHANNEL_MIXER_WEIGHT_MIN as f64),
            Some(crate::CHANNEL_MIXER_WEIGHT_MAX as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "red_constant",
            "通道混合器",
            "红 - 常量",
            PropertyValue::Float(0.0),
            Some(crate::CHANNEL_MIXER_WEIGHT_MIN as f64),
            Some(crate::CHANNEL_MIXER_WEIGHT_MAX as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "green_red",
            "通道混合器",
            "绿 - 红",
            PropertyValue::Float(0.0),
            Some(crate::CHANNEL_MIXER_WEIGHT_MIN as f64),
            Some(crate::CHANNEL_MIXER_WEIGHT_MAX as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "green_green",
            "通道混合器",
            "绿 - 绿",
            PropertyValue::Float(100.0),
            Some(crate::CHANNEL_MIXER_WEIGHT_MIN as f64),
            Some(crate::CHANNEL_MIXER_WEIGHT_MAX as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "green_blue",
            "通道混合器",
            "绿 - 蓝",
            PropertyValue::Float(0.0),
            Some(crate::CHANNEL_MIXER_WEIGHT_MIN as f64),
            Some(crate::CHANNEL_MIXER_WEIGHT_MAX as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "green_constant",
            "通道混合器",
            "绿 - 常量",
            PropertyValue::Float(0.0),
            Some(crate::CHANNEL_MIXER_WEIGHT_MIN as f64),
            Some(crate::CHANNEL_MIXER_WEIGHT_MAX as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "blue_red",
            "通道混合器",
            "蓝 - 红",
            PropertyValue::Float(0.0),
            Some(crate::CHANNEL_MIXER_WEIGHT_MIN as f64),
            Some(crate::CHANNEL_MIXER_WEIGHT_MAX as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "blue_green",
            "通道混合器",
            "蓝 - 绿",
            PropertyValue::Float(0.0),
            Some(crate::CHANNEL_MIXER_WEIGHT_MIN as f64),
            Some(crate::CHANNEL_MIXER_WEIGHT_MAX as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "blue_blue",
            "通道混合器",
            "蓝 - 蓝",
            PropertyValue::Float(100.0),
            Some(crate::CHANNEL_MIXER_WEIGHT_MIN as f64),
            Some(crate::CHANNEL_MIXER_WEIGHT_MAX as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "blue_constant",
            "通道混合器",
            "蓝 - 常量",
            PropertyValue::Float(0.0),
            Some(crate::CHANNEL_MIXER_WEIGHT_MIN as f64),
            Some(crate::CHANNEL_MIXER_WEIGHT_MAX as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "monochrome",
            "通道混合器",
            "单色",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "inverse",
            "通道混合器",
            "反向",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
    },
    factory: Factory::Frame(|effect_type| {
        let weights = [
            builtin_parameter_id(effect_type, "red_red"),
            builtin_parameter_id(effect_type, "red_green"),
            builtin_parameter_id(effect_type, "red_blue"),
            builtin_parameter_id(effect_type, "red_constant"),
            builtin_parameter_id(effect_type, "green_red"),
            builtin_parameter_id(effect_type, "green_green"),
            builtin_parameter_id(effect_type, "green_blue"),
            builtin_parameter_id(effect_type, "green_constant"),
            builtin_parameter_id(effect_type, "blue_red"),
            builtin_parameter_id(effect_type, "blue_green"),
            builtin_parameter_id(effect_type, "blue_blue"),
            builtin_parameter_id(effect_type, "blue_constant"),
        ];
        let defaults = [
            100.0_f32, 0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32, 100.0_f32, 0.0_f32, 0.0_f32, 0.0_f32,
            0.0_f32, 100.0_f32, 0.0_f32,
        ];
        let monochrome_id = builtin_parameter_id(effect_type, "monochrome");
        let inverse_id = builtin_parameter_id(effect_type, "inverse");
        Arc::new(move |effect, context, graph| {
            let mut authored = [0.0_f32; crate::CHANNEL_MIXER_WEIGHT_COUNT];
            for (index, weight_id) in weights.iter().enumerate() {
                authored[index] =
                    effect.evaluate_f32_parameter(weight_id, context.time, defaults[index]);
            }
            let read_toggle = |id, name| match effect.evaluate_parameter(id, context.time) {
                Some(PropertyValue::Bool(value)) => Ok(value),
                _ => Err(EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: format!("channel mixer {name} must be a boolean"),
                }),
            };
            let monochrome = read_toggle(&monochrome_id, "monochrome")?;
            let inverse = read_toggle(&inverse_id, "inverse")?;
            let grade = crate::ChannelMixerGrade::new(authored, monochrome)
                .and_then(|grade| if inverse { grade.inverse() } else { Ok(grade) })
                .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: error.to_string(),
                })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::ChannelMixer { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static TINT: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "map_black",
            "色调",
            "将黑色映射到",
            PropertyValue::Color(Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "map_white",
            "色调",
            "将白色映射到",
            PropertyValue::Color(Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "amount",
            "色调",
            "着色数量",
            PropertyValue::Float(100.0),
            Some(0.0),
            Some(100.0),
            Some(0.1),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let black_id = builtin_parameter_id(effect_type, "map_black");
        let white_id = builtin_parameter_id(effect_type, "map_white");
        let amount_id = builtin_parameter_id(effect_type, "amount");
        Arc::new(move |effect, context, graph| {
            let target = |parameter_id: &ParameterId,
                          name: &str,
                          fallback: [f32; 3]|
             -> Result<[f32; 3], EffectGraphBuildError> {
                match effect.evaluate_parameter(parameter_id, context.time) {
                    Some(PropertyValue::Color(color)) => Ok([color.r, color.g, color.b]),
                    Some(_) => Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: format!("tint {name} must be a colour"),
                    }),
                    None => Ok(fallback),
                }
            };
            let black = target(&black_id, "black target", [0.0, 0.0, 0.0])?;
            let white = target(&white_id, "white target", [1.0, 1.0, 1.0])?;
            let amount = effect.evaluate_f32_parameter(&amount_id, context.time, 100.0) / 100.0;
            let grade =
                crate::TintGrade::for_space(black, white, amount, context.working_color_space)
                    .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: error.to_string(),
                    })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Tint { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static VIBRANCE: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "vibrance",
            "自然饱和度",
            "自然饱和度",
            PropertyValue::Float(0.0),
            Some(-100.0),
            Some(100.0),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "saturation",
            "自然饱和度",
            "饱和度",
            PropertyValue::Float(0.0),
            Some(-100.0),
            Some(100.0),
            Some(0.1),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let vibrance_id = builtin_parameter_id(effect_type, "vibrance");
        let saturation_id = builtin_parameter_id(effect_type, "saturation");
        Arc::new(move |effect, context, graph| {
            let grade = crate::VibranceGrade::for_space(
                effect.evaluate_f32_parameter(&vibrance_id, context.time, 0.0) / 100.0,
                effect.evaluate_f32_parameter(&saturation_id, context.time, 0.0) / 100.0,
                context.working_color_space,
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Vibrance { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static TRITONE: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "highlights",
            "三色调",
            "高光",
            PropertyValue::Color(Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "midtones",
            "三色调",
            "中间调",
            PropertyValue::Color(Color { r: 0.5, g: 0.39, b: 0.27, a: 1.0 }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "shadows",
            "三色调",
            "阴影",
            PropertyValue::Color(Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "blend_with_original",
            "三色调",
            "与原始图像混合",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(100.0),
            Some(0.1),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let highlights_id = builtin_parameter_id(effect_type, "highlights");
        let midtones_id = builtin_parameter_id(effect_type, "midtones");
        let shadows_id = builtin_parameter_id(effect_type, "shadows");
        let blend_id = builtin_parameter_id(effect_type, "blend_with_original");
        Arc::new(move |effect, context, graph| {
            let colour = |parameter_id: &ParameterId,
                          name: &str,
                          fallback: [f32; 3]|
             -> Result<[f32; 3], EffectGraphBuildError> {
                match effect.evaluate_parameter(parameter_id, context.time) {
                    Some(PropertyValue::Color(color)) => Ok([color.r, color.g, color.b]),
                    Some(_) => Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: format!("tritone {name} must be a colour"),
                    }),
                    None => Ok(fallback),
                }
            };
            let highlights = colour(&highlights_id, "highlight", [1.0, 1.0, 1.0])?;
            let midtones = colour(&midtones_id, "midtone", [0.5, 0.39, 0.27])?;
            let shadows = colour(&shadows_id, "shadow", [0.0, 0.0, 0.0])?;
            let blend = effect.evaluate_f32_parameter(&blend_id, context.time, 0.0) / 100.0;
            let grade = crate::TritoneGrade::for_space(
                shadows,
                midtones,
                highlights,
                blend,
                context.working_color_space,
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Tritone { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static COLOR_OFFSET: Builtin = Builtin {
    define: |properties, effect_type| {
        for (parameter, caption) in [
            ("red_phase", "红色相位"),
            ("green_phase", "绿色相位"),
            ("blue_phase", "蓝色相位"),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "颜色偏移",
                caption,
                PropertyValue::Float(0.0),
                Some(-(crate::COLOR_OFFSET_MAX_PHASE_PIXELS as f64)),
                Some(crate::COLOR_OFFSET_MAX_PHASE_PIXELS as f64),
                Some(1.0),
            );
        }
        define_builtin_enum_property(
            properties,
            effect_type,
            "overflow",
            "颜色偏移",
            "溢出",
            "clamp",
            vec![
                ParameterEnumOption::new(
                    "wrap",
                    "环绕",
                    "mondrian.effect.color_offset.overflow.wrap",
                ),
                ParameterEnumOption::new(
                    "clamp",
                    "截取",
                    "mondrian.effect.color_offset.overflow.clamp",
                ),
                ParameterEnumOption::new(
                    "mirror",
                    "镜像",
                    "mondrian.effect.color_offset.overflow.mirror",
                ),
            ],
        );
    },
    factory: Factory::Frame(|effect_type| {
        let red_id = builtin_parameter_id(effect_type, "red_phase");
        let green_id = builtin_parameter_id(effect_type, "green_phase");
        let blue_id = builtin_parameter_id(effect_type, "blue_phase");
        let overflow_id = builtin_parameter_id(effect_type, "overflow");
        Arc::new(move |effect, context, graph| {
            let overflow = match effect.evaluate_parameter(&overflow_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::ColorOffsetOverflow::from_key(&key)
                    .ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: format!("colour offset overflow {key} is not a declared option"),
                    })?,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "colour offset overflow must be an option".to_string(),
                    })
                }
                None => crate::ColorOffsetOverflow::Clamp,
            };
            let grade = crate::ColorOffsetGrade::new(
                [
                    effect.evaluate_f32_parameter(&red_id, context.time, 0.0),
                    effect.evaluate_f32_parameter(&green_id, context.time, 0.0),
                    effect.evaluate_f32_parameter(&blue_id, context.time, 0.0),
                ],
                overflow,
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            use crate::color_offset::Sampling;
            let sampling = match effect.params.get(COLOR_OFFSET_SAMPLING) {
                None => Sampling::Legacy,
                Some(value) if value.as_str() == Some(COLOR_OFFSET_ACTUAL) => Sampling::Actual,
                Some(_) => {
                    let [width, _] = reference_grid(effect, COLOR_OFFSET_SAMPLING)?
                        .filter(|grid| !grid.contains(&0))
                        .ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: "colour offset requires a positive reference grid".to_owned(),
                        })?;
                    Sampling::Project(width)
                }
            };
            let grade = grade.with_sampling(sampling);
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::ColorOffset { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static BRIGHTNESS_CONTRAST: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "brightness",
            "亮度对比度",
            "亮度",
            PropertyValue::Float(0.0),
            Some(crate::BRIGHTNESS_CONTRAST_MIN_BRIGHTNESS as f64),
            Some(crate::BRIGHTNESS_CONTRAST_MAX_BRIGHTNESS as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "contrast",
            "亮度对比度",
            "对比度",
            PropertyValue::Float(0.0),
            Some(crate::BRIGHTNESS_CONTRAST_MIN_CONTRAST as f64),
            Some(crate::BRIGHTNESS_CONTRAST_MAX_CONTRAST as f64),
            Some(0.1),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "legacy",
            "亮度对比度",
            "使用旧版（支持 HDR）",
            "off",
            vec![
                ParameterEnumOption::new(
                    "off",
                    "关闭",
                    "mondrian.effect.brightness_contrast.legacy.off",
                ),
                ParameterEnumOption::new(
                    "on",
                    "开启",
                    "mondrian.effect.brightness_contrast.legacy.on",
                ),
            ],
        );
    },
    factory: Factory::Frame(|effect_type| {
        let brightness_id = builtin_parameter_id(effect_type, "brightness");
        let contrast_id = builtin_parameter_id(effect_type, "contrast");
        let legacy_id = builtin_parameter_id(effect_type, "legacy");
        Arc::new(move |effect, context, graph| {
            let legacy = match effect.evaluate_parameter(&legacy_id, context.time) {
                Some(PropertyValue::Enum(key)) => match key.as_str() {
                    "on" => true,
                    "off" => false,
                    other => {
                        return Err(EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: format!(
                                "brightness contrast legacy {other} is not a declared option"
                            ),
                        })
                    }
                },
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "brightness contrast legacy must be an option".to_string(),
                    })
                }
                None => false,
            };
            let grade = crate::BrightnessContrastGrade::new(
                effect.evaluate_f32_parameter(&brightness_id, context.time, 0.0),
                effect.evaluate_f32_parameter(&contrast_id, context.time, 0.0),
                legacy,
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::BrightnessContrast { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static COLOR_BALANCE: Builtin = Builtin {
    define: |properties, effect_type| {
        for (parameter, name) in [
            ("shadow_red", "阴影红色平衡"),
            ("shadow_green", "阴影绿色平衡"),
            ("shadow_blue", "阴影蓝色平衡"),
            ("midtone_red", "中间调红色平衡"),
            ("midtone_green", "中间调绿色平衡"),
            ("midtone_blue", "中间调蓝色平衡"),
            ("highlight_red", "高光红色平衡"),
            ("highlight_green", "高光绿色平衡"),
            ("highlight_blue", "高光蓝色平衡"),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "颜色平衡",
                name,
                PropertyValue::Float(crate::COLOR_BALANCE_DEFAULT_BALANCE),
                Some(f64::from(crate::COLOR_BALANCE_MIN_BALANCE)),
                Some(f64::from(crate::COLOR_BALANCE_MAX_BALANCE)),
                Some(1.0),
            );
        }
        define_builtin_property(
            properties,
            effect_type,
            "preserve_luminosity",
            "颜色平衡",
            "保持发光度",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
    },
    factory: Factory::Frame(|effect_type| {
        let shadow_red_id = builtin_parameter_id(effect_type, "shadow_red");
        let shadow_green_id = builtin_parameter_id(effect_type, "shadow_green");
        let shadow_blue_id = builtin_parameter_id(effect_type, "shadow_blue");
        let midtone_red_id = builtin_parameter_id(effect_type, "midtone_red");
        let midtone_green_id = builtin_parameter_id(effect_type, "midtone_green");
        let midtone_blue_id = builtin_parameter_id(effect_type, "midtone_blue");
        let highlight_red_id = builtin_parameter_id(effect_type, "highlight_red");
        let highlight_green_id = builtin_parameter_id(effect_type, "highlight_green");
        let highlight_blue_id = builtin_parameter_id(effect_type, "highlight_blue");
        let preserve_luminosity_id = builtin_parameter_id(effect_type, "preserve_luminosity");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let default = crate::COLOR_BALANCE_DEFAULT_BALANCE;
            let shadow = [
                effect.evaluate_f32_parameter(&shadow_red_id, context.time, default),
                effect.evaluate_f32_parameter(&shadow_green_id, context.time, default),
                effect.evaluate_f32_parameter(&shadow_blue_id, context.time, default),
            ];
            let midtone = [
                effect.evaluate_f32_parameter(&midtone_red_id, context.time, default),
                effect.evaluate_f32_parameter(&midtone_green_id, context.time, default),
                effect.evaluate_f32_parameter(&midtone_blue_id, context.time, default),
            ];
            let highlight = [
                effect.evaluate_f32_parameter(&highlight_red_id, context.time, default),
                effect.evaluate_f32_parameter(&highlight_green_id, context.time, default),
                effect.evaluate_f32_parameter(&highlight_blue_id, context.time, default),
            ];
            let preserve_luminosity =
                match effect.evaluate_parameter(&preserve_luminosity_id, context.time) {
                    Some(PropertyValue::Bool(value)) => value,
                    Some(_) => {
                        return Err(invalid(
                            "color balance preserve luminosity must be a switch".to_owned(),
                        ));
                    }
                    None => false,
                };
            let grade =
                crate::ColorBalanceGrade::new(shadow, midtone, highlight, preserve_luminosity)
                    .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::ColorBalance { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static PHOTO_FILTER: Builtin = Builtin {
    define: |properties, effect_type| {
        // The default is deliberately not the identity: warming 85 at 25%
        // tints the frame as soon as the effect is added, which is what the
        // filter is for. The identity is still elided by the graph builder
        // when the computed gain is exactly one.
        let default_color = crate::PHOTO_FILTER_DEFAULT_COLOR;
        define_builtin_enum_property(
            properties,
            effect_type,
            "filter",
            "照片滤镜",
            "滤镜",
            crate::PhotoFilterPreset::WarmingFilter85.as_key(),
            crate::PhotoFilterPreset::ALL
                .into_iter()
                .map(|preset| {
                    ParameterEnumOption::new(
                        preset.as_key(),
                        preset.label(),
                        format!("mondrian.effect.photo_filter.filter.{}", preset.as_key()),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "color",
            "照片滤镜",
            "颜色",
            PropertyValue::Color(Color {
                r: default_color[0],
                g: default_color[1],
                b: default_color[2],
                a: 1.0,
            }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "density",
            "照片滤镜",
            "密度",
            PropertyValue::Float(crate::PHOTO_FILTER_DEFAULT_DENSITY),
            Some(f64::from(crate::PHOTO_FILTER_MIN_DENSITY)),
            Some(f64::from(crate::PHOTO_FILTER_MAX_DENSITY)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "preserve_luminosity",
            "照片滤镜",
            "保持发光度",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
    },
    factory: Factory::Frame(|effect_type| {
        let filter_id = builtin_parameter_id(effect_type, "filter");
        let color_id = builtin_parameter_id(effect_type, "color");
        let density_id = builtin_parameter_id(effect_type, "density");
        let preserve_id = builtin_parameter_id(effect_type, "preserve_luminosity");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let preset = match effect.evaluate_parameter(&filter_id, context.time) {
                Some(PropertyValue::Enum(key)) => {
                    // Fail closed: an unknown preset is an authoring error,
                    // never a silent fallback to the default gel.
                    crate::PhotoFilterPreset::from_key(&key).ok_or_else(|| {
                        invalid(format!(
                            "photo filter preset {key} is not a declared option"
                        ))
                    })?
                }
                Some(_) => {
                    return Err(invalid(
                        "photo filter filter must be an enumeration".to_owned(),
                    ));
                }
                None => crate::PhotoFilterPreset::WarmingFilter85,
            };
            // Only `custom` reads the colour. A named preset always uses its
            // own swatch, so a stale colour value cannot change the pixels;
            // the unused parameter is deliberately not even type-checked.
            let color = match preset.swatch() {
                Some(swatch) => swatch,
                None => match effect.evaluate_parameter(&color_id, context.time) {
                    Some(PropertyValue::Color(color)) => [color.r, color.g, color.b],
                    Some(_) => {
                        return Err(invalid(crate::PhotoFilterError::Color.to_string()));
                    }
                    None => crate::PHOTO_FILTER_DEFAULT_COLOR,
                },
            };
            let density = match effect.evaluate_parameter(&density_id, context.time) {
                Some(PropertyValue::Float(value)) => value,
                Some(_) => {
                    return Err(invalid(crate::PhotoFilterError::Density.to_string()));
                }
                None => crate::PHOTO_FILTER_DEFAULT_DENSITY,
            };
            let preserve_luminosity = match effect.evaluate_parameter(&preserve_id, context.time) {
                Some(PropertyValue::Bool(value)) => value,
                Some(_) => {
                    return Err(invalid(
                        "photo filter preserve luminosity switch must be a boolean".to_owned(),
                    ));
                }
                None => false,
            };
            let grade = crate::PhotoFilterGrade::new(color, density, preserve_luminosity)
                .map_err(|error| invalid(error.to_string()))?;
            // The default parameters are *not* the identity — warming 85 at
            // 25% tints the frame — but a zero density and a white gel at
            // full density are, and those are elided so pulling the effect
            // back to nothing leaves no node behind.
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::PhotoFilter { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static PALETTE_MAP: Builtin = Builtin {
    define: |properties, effect_type| {
        // The default is hue_cycle at one repetition, which is the
        // documented colour map immediately after the effect is added.
        define_builtin_enum_property(
            properties,
            effect_type,
            "get_phase_from",
            "输入相位",
            "来源",
            crate::PALETTE_MAP_DEFAULT_PHASE_SOURCE.as_key(),
            crate::PaletteMapPhaseSource::ALL
                .iter()
                .map(|source| {
                    let key = source.as_key();
                    ParameterEnumOption::new(
                        key,
                        source.label(),
                        format!("mondrian.effect.palette_map.get_phase_from.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "add_phase",
            "输入相位",
            "添加相位",
            PropertyValue::Float(0.0),
            None,
            None,
            None,
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "add_phase_from",
            "输入相位",
            "添加来源",
            crate::PALETTE_MAP_DEFAULT_PHASE_SOURCE.as_key(),
            crate::PaletteMapPhaseSource::ALL
                .iter()
                .map(|source| {
                    let key = source.as_key();
                    ParameterEnumOption::new(
                        key,
                        source.label(),
                        format!("mondrian.effect.palette_map.add_phase_from.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "add_mode",
            "输入相位",
            "添加模式",
            crate::PaletteMapAddMode::Wrap.as_key(),
            crate::PaletteMapAddMode::ALL
                .iter()
                .map(|mode| {
                    let key = mode.as_key();
                    ParameterEnumOption::new(
                        key,
                        mode.label(),
                        format!("mondrian.effect.palette_map.add_mode.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "phase_shift",
            "输入相位",
            "相位偏移",
            PropertyValue::Float(crate::PALETTE_MAP_DEFAULT_PHASE_SHIFT),
            None,
            None,
            None,
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "preset_palette",
            "输出循环",
            "预设调色板",
            crate::PALETTE_MAP_DEFAULT_PALETTE.as_key(),
            crate::PaletteMapPalette::ALL
                .iter()
                .map(|palette| {
                    let key = palette.as_key();
                    ParameterEnumOption::new(
                        key,
                        palette.label(),
                        format!("mondrian.effect.palette_map.preset_palette.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "cycle_repetitions",
            "输出循环",
            "循环次数",
            PropertyValue::Float(crate::PALETTE_MAP_DEFAULT_REPETITIONS),
            Some(0.0),
            Some(crate::PALETTE_MAP_MAX_REPETITIONS as f64),
            Some(0.01),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "interpolate",
            "输出循环",
            "插值",
            crate::PaletteMapInterpolation::On.as_key(),
            crate::PaletteMapInterpolation::ALL
                .iter()
                .map(|mode| {
                    let key = mode.as_key();
                    ParameterEnumOption::new(
                        key,
                        mode.label(),
                        format!("mondrian.effect.palette_map.interpolate.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "modify",
            "修改",
            "修改",
            crate::PALETTE_MAP_DEFAULT_MODIFY.as_key(),
            crate::PaletteMapModify::ALL
                .iter()
                .map(|mode| {
                    let key = mode.as_key();
                    ParameterEnumOption::new(
                        key,
                        mode.label(),
                        format!("mondrian.effect.palette_map.modify.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "modify_alpha",
            "修改",
            "修改 Alpha",
            PropertyValue::Float(1.0),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "change_empty_pixels",
            "修改",
            "改变空像素",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "matching_color",
            "像素选择",
            "匹配颜色",
            PropertyValue::Color(Color {
                r: crate::PALETTE_MAP_DEFAULT_MATCH_COLOR[0],
                g: crate::PALETTE_MAP_DEFAULT_MATCH_COLOR[1],
                b: crate::PALETTE_MAP_DEFAULT_MATCH_COLOR[2],
                a: 1.0,
            }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "matching_tolerance",
            "像素选择",
            "匹配容差",
            PropertyValue::Float(crate::PALETTE_MAP_DEFAULT_TOLERANCE),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "matching_softness",
            "像素选择",
            "匹配柔化",
            PropertyValue::Float(crate::PALETTE_MAP_DEFAULT_SOFTNESS),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "matching_mode",
            "像素选择",
            "匹配模式",
            crate::PaletteMapMatchMode::Off.as_key(),
            crate::PaletteMapMatchMode::ALL
                .iter()
                .map(|mode| {
                    let key = mode.as_key();
                    ParameterEnumOption::new(
                        key,
                        mode.label(),
                        format!("mondrian.effect.palette_map.matching_mode.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "mask_layer",
            "遮罩",
            "蒙版图层",
            PropertyValue::Float(crate::PALETTE_MAP_DEFAULT_MASK_LAYER),
            None,
            None,
            None,
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "mask_mode",
            "遮罩",
            "蒙版模式",
            crate::PaletteMapMaskMode::Off.as_key(),
            crate::PaletteMapMaskMode::ALL
                .iter()
                .map(|mode| {
                    let key = mode.as_key();
                    ParameterEnumOption::new(
                        key,
                        mode.label(),
                        format!("mondrian.effect.palette_map.mask_mode.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "composite_on_layer",
            "修改",
            "合成到图层",
            PropertyValue::Float(1.0),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "blend_with_original",
            "修改",
            "与原图混合",
            PropertyValue::Float(crate::PALETTE_MAP_DEFAULT_BLEND),
            Some(0.0),
            Some(crate::PALETTE_MAP_MAX_BLEND as f64),
            Some(0.1),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let get_phase_from_id = builtin_parameter_id(effect_type, "get_phase_from");
        let add_phase_id = builtin_parameter_id(effect_type, "add_phase");
        let add_phase_from_id = builtin_parameter_id(effect_type, "add_phase_from");
        let add_mode_id = builtin_parameter_id(effect_type, "add_mode");
        let phase_shift_id = builtin_parameter_id(effect_type, "phase_shift");
        let preset_palette_id = builtin_parameter_id(effect_type, "preset_palette");
        let cycle_repetitions_id = builtin_parameter_id(effect_type, "cycle_repetitions");
        let interpolate_id = builtin_parameter_id(effect_type, "interpolate");
        let modify_id = builtin_parameter_id(effect_type, "modify");
        let modify_alpha_id = builtin_parameter_id(effect_type, "modify_alpha");
        let change_empty_pixels_id = builtin_parameter_id(effect_type, "change_empty_pixels");
        let matching_color_id = builtin_parameter_id(effect_type, "matching_color");
        let matching_tolerance_id = builtin_parameter_id(effect_type, "matching_tolerance");
        let matching_softness_id = builtin_parameter_id(effect_type, "matching_softness");
        let matching_mode_id = builtin_parameter_id(effect_type, "matching_mode");
        let mask_layer_id = builtin_parameter_id(effect_type, "mask_layer");
        let mask_mode_id = builtin_parameter_id(effect_type, "mask_mode");
        let composite_on_layer_id = builtin_parameter_id(effect_type, "composite_on_layer");
        let blend_with_original_id = builtin_parameter_id(effect_type, "blend_with_original");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let number = |id: &ParameterId,
                          name: &str,
                          fallback: f32|
             -> Result<f32, EffectGraphBuildError> {
                match effect.evaluate_parameter(id, context.time) {
                    Some(PropertyValue::Float(value)) => Ok(value),
                    Some(PropertyValue::Int(value)) => Ok(value as f32),
                    Some(_) => Err(invalid(format!("palette_map {name} must be a number"))),
                    None => Ok(fallback),
                }
            };
            let option = |id: &ParameterId,
                          name: &str,
                          fallback: &str|
             -> Result<String, EffectGraphBuildError> {
                match effect.evaluate_parameter(id, context.time) {
                    Some(PropertyValue::Enum(key)) => Ok(key),
                    Some(_) => Err(invalid(format!(
                        "palette_map {name} must be an enumeration"
                    ))),
                    None => Ok(fallback.to_owned()),
                }
            };
            let get_phase_from_key = option(
                &get_phase_from_id,
                "get phase from",
                crate::PALETTE_MAP_DEFAULT_PHASE_SOURCE.as_key(),
            )?;
            let get_phase_from = crate::PaletteMapPhaseSource::from_key(&get_phase_from_key)
                .ok_or_else(|| {
                    invalid(format!(
                        "palette_map get phase from {get_phase_from_key} is not a declared option"
                    ))
                })?;
            let add_phase_from_key = option(
                &add_phase_from_id,
                "add phase from",
                crate::PALETTE_MAP_DEFAULT_PHASE_SOURCE.as_key(),
            )?;
            let add_phase_from = crate::PaletteMapPhaseSource::from_key(&add_phase_from_key)
                .ok_or_else(|| {
                    invalid(format!(
                        "palette_map add phase from {add_phase_from_key} is not a declared option"
                    ))
                })?;
            let add_mode_key = option(
                &add_mode_id,
                "add mode",
                crate::PaletteMapAddMode::Wrap.as_key(),
            )?;
            let add_mode = crate::PaletteMapAddMode::from_key(&add_mode_key).ok_or_else(|| {
                invalid(format!(
                    "palette_map add mode {add_mode_key} is not a declared option"
                ))
            })?;
            let preset_key = option(
                &preset_palette_id,
                "preset palette",
                crate::PALETTE_MAP_DEFAULT_PALETTE.as_key(),
            )?;
            let preset_palette =
                crate::PaletteMapPalette::from_key(&preset_key).ok_or_else(|| {
                    invalid(format!(
                        "palette_map preset palette {preset_key} is not a declared option"
                    ))
                })?;
            let interpolate_key = option(
                &interpolate_id,
                "interpolate",
                crate::PaletteMapInterpolation::On.as_key(),
            )?;
            let interpolate = crate::PaletteMapInterpolation::from_key(&interpolate_key)
                .ok_or_else(|| {
                    invalid(format!(
                        "palette_map interpolate {interpolate_key} is not a declared option"
                    ))
                })?;
            let modify_key = option(
                &modify_id,
                "modify",
                crate::PALETTE_MAP_DEFAULT_MODIFY.as_key(),
            )?;
            let modify = crate::PaletteMapModify::from_key(&modify_key).ok_or_else(|| {
                invalid(format!(
                    "palette_map modify {modify_key} is not a declared option"
                ))
            })?;
            let matching_mode_key = option(
                &matching_mode_id,
                "matching mode",
                crate::PaletteMapMatchMode::Off.as_key(),
            )?;
            let matching_mode = crate::PaletteMapMatchMode::from_key(&matching_mode_key)
                .ok_or_else(|| {
                    invalid(format!(
                        "palette_map matching mode {matching_mode_key} is not a declared option"
                    ))
                })?;
            let mask_mode_key = option(
                &mask_mode_id,
                "mask mode",
                crate::PaletteMapMaskMode::Off.as_key(),
            )?;
            let mask_mode =
                crate::PaletteMapMaskMode::from_key(&mask_mode_key).ok_or_else(|| {
                    invalid(format!(
                        "palette_map mask mode {mask_mode_key} is not a declared option"
                    ))
                })?;
            let matching_color = match effect.evaluate_parameter(&matching_color_id, context.time) {
                Some(PropertyValue::Color(color)) => [color.r, color.g, color.b],
                Some(_) => {
                    return Err(invalid(
                        "palette_map matching colour must be a colour".to_owned(),
                    ));
                }
                None => crate::PALETTE_MAP_DEFAULT_MATCH_COLOR,
            };
            let settings = crate::PaletteMapSettings {
                get_phase_from,
                add_phase: number(&add_phase_id, "add phase", 0.0)?,
                add_phase_from,
                add_mode,
                phase_shift: number(
                    &phase_shift_id,
                    "phase shift",
                    crate::PALETTE_MAP_DEFAULT_PHASE_SHIFT,
                )?,
                preset_palette,
                cycle_repetitions: number(
                    &cycle_repetitions_id,
                    "cycle repetitions",
                    crate::PALETTE_MAP_DEFAULT_REPETITIONS,
                )?,
                interpolate: interpolate == crate::PaletteMapInterpolation::On,
                modify,
                modify_alpha: number(&modify_alpha_id, "modify alpha", 1.0)?,
                change_empty_pixels: number(&change_empty_pixels_id, "change empty pixels", 0.0)?,
                matching_color,
                matching_tolerance: number(
                    &matching_tolerance_id,
                    "matching tolerance",
                    crate::PALETTE_MAP_DEFAULT_TOLERANCE,
                )?,
                matching_softness: number(
                    &matching_softness_id,
                    "matching softness",
                    crate::PALETTE_MAP_DEFAULT_SOFTNESS,
                )?,
                matching_mode,
                mask_layer: number(
                    &mask_layer_id,
                    "mask layer",
                    crate::PALETTE_MAP_DEFAULT_MASK_LAYER,
                )?,
                mask_mode,
                composite_on_layer: number(&composite_on_layer_id, "composite on layer", 1.0)?,
                blend_with_original: number(
                    &blend_with_original_id,
                    "blend with original",
                    crate::PALETTE_MAP_DEFAULT_BLEND,
                )?,
            };
            let grade = crate::PaletteMapGrade::new(settings)
                .map_err(|error| invalid(error.to_string()))?;
            // The default is not the identity, so the node is appended
            // unless every control has been pulled back to a neutral value.
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::PaletteMap { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static EQUALIZE: Builtin = Builtin {
    define: |properties, effect_type| {
        let default_mode = crate::EqualizeMode::default();
        define_builtin_enum_property(
            properties,
            effect_type,
            "mode",
            "色调均化",
            "色调均化",
            default_mode.as_key(),
            crate::EqualizeMode::ALL
                .into_iter()
                .map(|mode| {
                    ParameterEnumOption::new(
                        mode.as_key(),
                        mode.label(),
                        format!("mondrian.effect.equalize.mode.{}", mode.as_key()),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "amount",
            "色调均化",
            "色调均化量",
            PropertyValue::Float(crate::EQUALIZE_DEFAULT_AMOUNT),
            Some(crate::EQUALIZE_MIN_AMOUNT as f64),
            Some(crate::EQUALIZE_MAX_AMOUNT as f64),
            Some(0.1),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let mode_id = builtin_parameter_id(effect_type, "mode");
        let amount_id = builtin_parameter_id(effect_type, "amount");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let mode = match effect.evaluate_parameter(&mode_id, context.time) {
                Some(PropertyValue::Enum(key)) => {
                    crate::EqualizeMode::from_key(&key).ok_or_else(|| {
                        invalid(format!("equalize mode `{key}` is not a declared option"))
                    })?
                }
                Some(_) => {
                    return Err(invalid("equalize mode must be an enumeration".to_owned()));
                }
                None => crate::EqualizeMode::default(),
            };
            let amount = match effect.evaluate_parameter(&amount_id, context.time) {
                Some(PropertyValue::Float(value)) => value,
                Some(_) => {
                    return Err(invalid("equalize amount must be a number".to_owned()));
                }
                None => crate::EQUALIZE_DEFAULT_AMOUNT,
            };
            let grade = crate::EqualizeGrade::new(mode, amount)
                .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Equalize { grade });
            }
            Ok(())
        })
    }),
};
