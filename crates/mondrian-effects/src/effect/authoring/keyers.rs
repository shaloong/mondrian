//! Property schemas and graph factories for keyers.

use super::*;

pub(super) static CHROMA_KEY: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "key_color",
            "抠像",
            "抠像颜色",
            PropertyValue::Color(Color::from_hex(0x00FF00)),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "similarity",
            "抠像",
            "相似度",
            PropertyValue::Float(0.2),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "blend",
            "抠像",
            "边缘混合",
            PropertyValue::Float(0.1),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "threshold",
            "抠像",
            "阈值",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(255.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "cutoff",
            "抠像",
            "屏蔽度",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(255.0),
            Some(1.0),
        );
        let smoothing = crate::ChromaKeySmoothing::ALL
            .into_iter()
            .map(|level| {
                let (label, message_id) = match level {
                    crate::ChromaKeySmoothing::None => ("无", "builtin.chroma_key.smoothing.none"),
                    crate::ChromaKeySmoothing::Low => ("弱", "builtin.chroma_key.smoothing.low"),
                    crate::ChromaKeySmoothing::High => ("强", "builtin.chroma_key.smoothing.high"),
                };
                ParameterEnumOption::new(level.key(), label, message_id)
            })
            .collect();
        define_builtin_enum_property(
            properties,
            effect_type,
            "smoothing",
            "抠像",
            "平滑",
            "none",
            smoothing,
        );
    },
    factory: Factory::Frame(|effect_type| {
        let color_id = builtin_parameter_id(effect_type, "key_color");
        let similarity_id = builtin_parameter_id(effect_type, "similarity");
        let blend_id = builtin_parameter_id(effect_type, "blend");
        let invert_id = builtin_parameter_id(effect_type, "invert");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            if chroma_key_dialect(effect).map_err(&invalid)? == ChromaKeyDialect::Workbook {
                let keyer =
                    chroma_key_workbook_parameters(effect, context.time).map_err(&invalid)?;
                let source = graph.current_output();
                let selection = graph.append_unary_in_domain(
                    EffectRenderOp::ChromaKeyWorkbook { keyer },
                    EffectColorDomainContract {
                        input: EffectColorDomain::SceneLinearRgb,
                        output: EffectColorDomain::AlphaMask,
                    },
                );
                let smoothed =
                    graph.append_matte_feather(keyer.smoothing_feather_radius()).map_err(|_| {
                        invalid(format!(
                            "invalid Chroma Key smoothing radius {}",
                            keyer.smoothing_feather_radius()
                        ))
                    })?;
                let output = graph.add_mask(source, smoothed, true, crate::MaskOp::Add);
                let _ = selection;
                graph.set_current_output(output);
                return Ok(());
            }
            let Some(PropertyValue::Color(color)) =
                effect.evaluate_parameter(&color_id, context.time)
            else {
                return Err(EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: "Chroma Key requires a color parameter".to_owned(),
                });
            };
            let keyer = crate::PreparedChromaKey::new(
                color,
                effect.evaluate_f32_parameter(&similarity_id, context.time, 0.2),
                effect.evaluate_f32_parameter(&blend_id, context.time, 0.1),
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            let keep_key_color = matches!(
                effect.evaluate_parameter(&invert_id, context.time),
                Some(PropertyValue::Bool(true))
            );
            let source = graph.current_output();
            let matte = graph.append_unary_in_domain(
                EffectRenderOp::ChromaKey { keyer },
                EffectColorDomainContract {
                    input: EffectColorDomain::SceneLinearRgb,
                    output: EffectColorDomain::AlphaMask,
                },
            );
            let output = graph.add_mask(source, matte, !keep_key_color, crate::MaskOp::Add);
            graph.set_current_output(output);
            Ok(())
        })
    }),
};

pub(super) static LUMA_KEY: Builtin = Builtin {
    define: |properties, effect_type| {
        let key_types = crate::LumaKeyType::ALL
            .into_iter()
            .map(|key_type| {
                let (label, message_id) = match key_type {
                    crate::LumaKeyType::Brighter => ("更亮", "builtin.luma_key.key_type.brighter"),
                    crate::LumaKeyType::Darker => ("更暗", "builtin.luma_key.key_type.darker"),
                    crate::LumaKeyType::Similar => ("相近", "builtin.luma_key.key_type.similar"),
                    crate::LumaKeyType::Dissimilar => {
                        ("不相似", "builtin.luma_key.key_type.dissimilar")
                    }
                };
                ParameterEnumOption::new(key_type.key(), label, message_id)
            })
            .collect();
        define_builtin_enum_property(
            properties,
            effect_type,
            "key_type",
            "亮度键",
            "键控类型",
            "darker",
            key_types,
        );
        define_builtin_property(
            properties,
            effect_type,
            "threshold_levels",
            "亮度键",
            "阈值",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(255.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "tolerance_levels",
            "亮度键",
            "容差",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(255.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "edge_thin",
            "亮度键",
            "薄化边缘",
            PropertyValue::Float(0.0),
            Some(-5.0),
            Some(5.0),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "edge_feather",
            "亮度键",
            "羽化边缘",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(100.0),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let threshold_id = builtin_parameter_id(effect_type, "threshold");
        let softness_id = builtin_parameter_id(effect_type, "softness");
        let invert_id = builtin_parameter_id(effect_type, "invert");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            if luma_key_dialect(effect).map_err(&invalid)? == LumaKeyDialect::Workbook {
                let (prepared, feather) =
                    luma_key_workbook_parameters(effect, context.time).map_err(&invalid)?;
                let source = graph.current_output();
                let _matte = graph.append_unary_in_domain(
                    EffectRenderOp::LumaKeyMatte { prepared },
                    EffectColorDomainContract {
                        input: EffectColorDomain::SceneLinearRgb,
                        output: EffectColorDomain::AlphaMask,
                    },
                );
                let feathered = graph.append_matte_feather(feather).map_err(|_| {
                        invalid(format!(
                            "invalid Luma Key edge_feather {feather}: expected a finite value in [0, 100]"
                        ))
                    })?;
                let output = graph.add_mask(source, feathered, false, crate::MaskOp::Add);
                graph.set_current_output(output);
                return Ok(());
            }
            let threshold = effect.evaluate_f32_parameter(&threshold_id, context.time, 0.5);
            let softness = effect.evaluate_f32_parameter(&softness_id, context.time, 0.1);
            let qualifier = crate::PreparedQualifier::new(
                crate::QualifierAuthoring {
                    mode: crate::QualifierMode::Hsl,
                    hue_center_degrees: 0.0,
                    hue_width_degrees: 360.0,
                    hue_softness_degrees: 0.0,
                    saturation_low: 0.0,
                    saturation_high: 1.0,
                    saturation_softness: 0.0,
                    luminance_low: threshold,
                    luminance_high: 1.0,
                    luminance_softness: softness,
                    samples: None,
                    three_d_tolerance: 0.0,
                    three_d_softness: 0.0,
                    denoise_radius: 0,
                    blur_radius: 0.0,
                    clean_black: 0.0,
                    clean_white: 0.0,
                },
                context.working_color_space,
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            let invert = matches!(
                effect.evaluate_parameter(&invert_id, context.time),
                Some(PropertyValue::Bool(true))
            );
            let source = graph.current_output();
            let matte = graph.append_unary_in_domain(
                EffectRenderOp::Qualifier { qualifier: Arc::new(qualifier) },
                EffectColorDomainContract {
                    input: EffectColorDomain::SceneLinearRgb,
                    output: EffectColorDomain::AlphaMask,
                },
            );
            let output = graph.add_mask(source, matte, invert, crate::MaskOp::Add);
            graph.set_current_output(output);
            Ok(())
        })
    }),
};

pub(super) static LINEAR_COLOR_KEY: Builtin =
    Builtin {
        define: |properties, effect_type| {
            define_builtin_property(
                properties,
                effect_type,
                "key_colour",
                "线性颜色键",
                "主色",
                PropertyValue::Color(Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 }),
                None,
                None,
                None,
            );
            define_builtin_enum_property(
                properties,
                effect_type,
                "match_colours",
                "线性颜色键",
                "匹配颜色",
                "rgb",
                vec![
                    ParameterEnumOption::new(
                        "rgb",
                        "RGB",
                        "mondrian.effect.linear_color_key.match.rgb",
                    ),
                    ParameterEnumOption::new(
                        "green",
                        "绿色",
                        "mondrian.effect.linear_color_key.match.green",
                    ),
                    ParameterEnumOption::new(
                        "blue",
                        "蓝色",
                        "mondrian.effect.linear_color_key.match.blue",
                    ),
                    ParameterEnumOption::new(
                        "chroma",
                        "色度",
                        "mondrian.effect.linear_color_key.match.chroma",
                    ),
                ],
            );
            define_builtin_property(
                properties,
                effect_type,
                "tolerance",
                "线性颜色键",
                "匹配容差",
                PropertyValue::Float(0.0),
                Some(0.0),
                Some(100.0),
                Some(0.1),
            );
            define_builtin_property(
                properties,
                effect_type,
                "softness",
                "线性颜色键",
                "匹配柔和度",
                PropertyValue::Float(0.0),
                Some(0.0),
                Some(100.0),
                Some(0.1),
            );
            define_builtin_enum_property(
                properties,
                effect_type,
                "operation",
                "线性颜色键",
                "主要操作",
                "key_colours",
                vec![
                    ParameterEnumOption::new(
                        "key_colours",
                        "去除颜色",
                        "mondrian.effect.linear_color_key.operation.key",
                    ),
                    ParameterEnumOption::new(
                        "keep_colours",
                        "保留颜色",
                        "mondrian.effect.linear_color_key.operation.keep",
                    ),
                ],
            );
        },
        factory: Factory::Frame(|effect_type| {
            let key_id = builtin_parameter_id(effect_type, "key_colour");
            let match_id = builtin_parameter_id(effect_type, "match_colours");
            let tolerance_id = builtin_parameter_id(effect_type, "tolerance");
            let softness_id = builtin_parameter_id(effect_type, "softness");
            let operation_id = builtin_parameter_id(effect_type, "operation");
            Arc::new(move |effect, context, graph| {
                let key = match effect.evaluate_parameter(&key_id, context.time) {
                    Some(PropertyValue::Color(colour)) => [colour.r, colour.g, colour.b],
                    Some(_) => {
                        return Err(EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: "linear colour key key colour must be a colour".to_string(),
                        })
                    }
                    None => [0.0, 1.0, 0.0],
                };
                let match_colours = match effect.evaluate_parameter(&match_id, context.time) {
                    Some(PropertyValue::Enum(key)) => crate::MatchColours::from_key(&key)
                        .ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: format!(
                                "linear colour key match {key} is not a declared option"
                            ),
                        })?,
                    Some(_) => {
                        return Err(EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: "linear colour key match must be an option".to_string(),
                        })
                    }
                    None => crate::MatchColours::Rgb,
                };
                let operation = match effect.evaluate_parameter(&operation_id, context.time) {
                    Some(PropertyValue::Enum(key)) => crate::KeyOperation::from_key(&key)
                        .ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: format!(
                                "linear colour key operation {key} is not a declared option"
                            ),
                        })?,
                    Some(_) => {
                        return Err(EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: "linear colour key operation must be an option".to_string(),
                        })
                    }
                    None => crate::KeyOperation::KeyColours,
                };
                let grade = crate::LinearColorKeyGrade::new(
                    key,
                    match_colours,
                    effect.evaluate_f32_parameter(&tolerance_id, context.time, 0.0) / 100.0,
                    effect.evaluate_f32_parameter(&softness_id, context.time, 0.0) / 100.0,
                    operation,
                )
                .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: error.to_string(),
                })?;
                graph.append_unary(EffectRenderOp::LinearColorKey { grade });
                Ok(())
            })
        }),
    };

pub(super) static EXTRACT: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_enum_property(
            properties,
            effect_type,
            "channel",
            "提取",
            "通道",
            "luma",
            vec![
                ParameterEnumOption::new("luma", "亮度", "mondrian.effect.extract.channel.luma"),
                ParameterEnumOption::new("red", "红色", "mondrian.effect.extract.channel.red"),
                ParameterEnumOption::new("green", "绿色", "mondrian.effect.extract.channel.green"),
                ParameterEnumOption::new("blue", "蓝色", "mondrian.effect.extract.channel.blue"),
                ParameterEnumOption::new("alpha", "Alpha", "mondrian.effect.extract.channel.alpha"),
            ],
        );
        for (parameter, caption, default) in [
            ("black_point", "黑场", 0.0_f64),
            ("white_point", "白场", 255.0_f64),
            ("black_softness", "黑色柔和度", 0.0_f64),
            ("white_softness", "白色柔和度", 0.0_f64),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "提取",
                caption,
                PropertyValue::Float(default as f32),
                Some(0.0),
                Some(crate::EXTRACT_AUTHOR_MAX_LEVEL as f64),
                Some(1.0),
            );
        }
        define_builtin_enum_property(
            properties,
            effect_type,
            "invert",
            "提取",
            "反转",
            "off",
            vec![
                ParameterEnumOption::new("off", "关", "mondrian.effect.extract.invert.off"),
                ParameterEnumOption::new("on", "开", "mondrian.effect.extract.invert.on"),
            ],
        );
    },
    factory: Factory::Frame(|effect_type| {
        let channel_id = builtin_parameter_id(effect_type, "channel");
        let black_id = builtin_parameter_id(effect_type, "black_point");
        let white_id = builtin_parameter_id(effect_type, "white_point");
        let black_softness_id = builtin_parameter_id(effect_type, "black_softness");
        let white_softness_id = builtin_parameter_id(effect_type, "white_softness");
        let invert_id = builtin_parameter_id(effect_type, "invert");
        Arc::new(move |effect, context, graph| {
            let channel = match effect.evaluate_parameter(&channel_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::ExtractChannel::from_key(&key)
                    .ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: format!("extract channel {key} is not a declared option"),
                    })?,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "extract channel must be an option".to_string(),
                    })
                }
                None => crate::ExtractChannel::Luma,
            };
            let invert = match effect.evaluate_parameter(&invert_id, context.time) {
                Some(PropertyValue::Enum(key)) => key == "on",
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "extract invert must be an option".to_string(),
                    })
                }
                None => false,
            };
            let level = crate::EXTRACT_AUTHOR_MAX_LEVEL;
            let grade = crate::ExtractGrade::for_space(
                channel,
                effect.evaluate_f32_parameter(&black_id, context.time, 0.0) / level,
                effect.evaluate_f32_parameter(&white_id, context.time, level) / level,
                effect.evaluate_f32_parameter(&black_softness_id, context.time, 0.0) / level,
                effect.evaluate_f32_parameter(&white_softness_id, context.time, 0.0) / level,
                invert,
                context.working_color_space,
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            graph.append_unary(EffectRenderOp::Extract { grade });
            Ok(())
        })
    }),
};

pub(super) static SPILL_SUPPRESSOR: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_enum_property(
            properties,
            effect_type,
            "method",
            "溢色抑制",
            "方法",
            crate::SpillSuppressorMethod::FinalResult.as_key(),
            crate::SpillSuppressorMethod::ALL
                .iter()
                .map(|method| {
                    ParameterEnumOption::new(
                        method.as_key(),
                        method.label(),
                        format!(
                            "mondrian.effect.spill_suppressor.method.{}",
                            method.as_key()
                        ),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "key_colour",
            "溢色抑制",
            "抠像颜色",
            PropertyValue::Color(Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 }),
            None,
            None,
            None,
        );
        for (parameter, name, default) in [
            ("suppression", "抑制", crate::SPILL_SUPPRESSOR_DEFAULT),
            (
                "tolerance",
                "容差",
                crate::SPILL_SUPPRESSOR_DEFAULT_TOLERANCE,
            ),
            (
                "desaturation",
                "降低饱和度",
                crate::SPILL_SUPPRESSOR_DEFAULT_DESATURATION,
            ),
            (
                "spill_range",
                "溢出范围",
                crate::SPILL_SUPPRESSOR_DEFAULT_RANGE,
            ),
            (
                "colour_correction",
                "溢出颜色校正",
                crate::SPILL_SUPPRESSOR_DEFAULT_COLOUR_CORRECTION,
            ),
            (
                "luminance_correction",
                "亮度校正",
                crate::SPILL_SUPPRESSOR_DEFAULT_LUMINANCE_CORRECTION,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "溢色抑制",
                name,
                PropertyValue::Float(default),
                Some(f64::from(crate::SPILL_SUPPRESSOR_MIN_AMOUNT)),
                Some(f64::from(crate::SPILL_SUPPRESSOR_MAX_AMOUNT)),
                Some(1.0),
            );
        }
    },
    factory: Factory::Frame(|effect_type| {
        let method_id = builtin_parameter_id(effect_type, "method");
        let suppression_id = builtin_parameter_id(effect_type, "suppression");
        let key_id = builtin_parameter_id(effect_type, "key_colour");
        let tolerance_id = builtin_parameter_id(effect_type, "tolerance");
        let desaturation_id = builtin_parameter_id(effect_type, "desaturation");
        let spill_range_id = builtin_parameter_id(effect_type, "spill_range");
        let colour_correction_id = builtin_parameter_id(effect_type, "colour_correction");
        let luminance_correction_id = builtin_parameter_id(effect_type, "luminance_correction");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let method = match effect.evaluate_parameter(&method_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::SpillSuppressorMethod::from_key(&key)
                    .ok_or_else(|| {
                        invalid(format!(
                            "spill suppressor method {key} is not a declared option"
                        ))
                    })?,
                Some(_) => {
                    return Err(invalid(
                        "spill suppressor method must be an enumeration".to_owned(),
                    ));
                }
                None => crate::SpillSuppressorMethod::FinalResult,
            };
            let key = match effect.evaluate_parameter(&key_id, context.time) {
                Some(PropertyValue::Color(colour)) => [colour.r, colour.g, colour.b],
                Some(_) => {
                    return Err(invalid(
                        "spill suppressor key colour must be a colour".to_owned(),
                    ));
                }
                None => [0.0, 1.0, 0.0],
            };
            let suppression = effect.evaluate_f32_parameter(
                &suppression_id,
                context.time,
                crate::SPILL_SUPPRESSOR_DEFAULT,
            );
            let tolerance = effect.evaluate_f32_parameter(
                &tolerance_id,
                context.time,
                crate::SPILL_SUPPRESSOR_DEFAULT_TOLERANCE,
            );
            let desaturation = effect.evaluate_f32_parameter(
                &desaturation_id,
                context.time,
                crate::SPILL_SUPPRESSOR_DEFAULT_DESATURATION,
            );
            let spill_range = effect.evaluate_f32_parameter(
                &spill_range_id,
                context.time,
                crate::SPILL_SUPPRESSOR_DEFAULT_RANGE,
            );
            let colour_correction = effect.evaluate_f32_parameter(
                &colour_correction_id,
                context.time,
                crate::SPILL_SUPPRESSOR_DEFAULT_COLOUR_CORRECTION,
            );
            let luminance_correction = effect.evaluate_f32_parameter(
                &luminance_correction_id,
                context.time,
                crate::SPILL_SUPPRESSOR_DEFAULT_LUMINANCE_CORRECTION,
            );
            let grade = crate::SpillSuppressorGrade::new(
                method,
                suppression,
                key,
                tolerance,
                desaturation,
                spill_range,
                colour_correction,
                luminance_correction,
            )
            .map_err(|error| invalid(error.to_string()))?;
            // Zero suppression is the identity, so no node is appended.
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::SpillSuppressor { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static COLOR_DIFFERENCE_KEY: Builtin = Builtin {
    define: |properties, effect_type| {
        // The fifteen authored values mirror the specified key: the key
        // colour and accuracy, the two partial mattes with their own
        // windows and outside values, and the three mask levels.
        define_builtin_property(
            properties,
            effect_type,
            "key_colour",
            "颜色差值键",
            "主色",
            PropertyValue::Color(Color {
                r: crate::COLOR_DIFFERENCE_KEY_DEFAULT_KEY_COLOUR[0],
                g: crate::COLOR_DIFFERENCE_KEY_DEFAULT_KEY_COLOUR[1],
                b: crate::COLOR_DIFFERENCE_KEY_DEFAULT_KEY_COLOUR[2],
                a: 1.0,
            }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "accuracy",
            "颜色差值键",
            "颜色匹配准确度",
            PropertyValue::Float(crate::COLOR_DIFFERENCE_KEY_DEFAULT_ACCURACY),
            Some(crate::COLOR_DIFFERENCE_KEY_MIN_ACCURACY as f64),
            Some(crate::COLOR_DIFFERENCE_KEY_MAX_ACCURACY as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "black_a",
            "颜色差值键",
            "黑色区域的 A 部分",
            PropertyValue::Float(crate::COLOR_DIFFERENCE_KEY_DEFAULT_BLACK),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "white_a",
            "颜色差值键",
            "白色区域的 A 部分",
            PropertyValue::Float(crate::COLOR_DIFFERENCE_KEY_DEFAULT_WHITE),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "gamma_a",
            "颜色差值键",
            "A 部分的灰度系数",
            PropertyValue::Float(crate::COLOR_DIFFERENCE_KEY_DEFAULT_GAMMA),
            Some(crate::COLOR_DIFFERENCE_KEY_MIN_GAMMA as f64),
            Some(crate::COLOR_DIFFERENCE_KEY_MAX_GAMMA as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "black_outside_a",
            "颜色差值键",
            "黑色区域外的 A 部分",
            PropertyValue::Float(crate::COLOR_DIFFERENCE_KEY_DEFAULT_BLACK),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "white_outside_a",
            "颜色差值键",
            "白色区域外的 A 部分",
            PropertyValue::Float(crate::COLOR_DIFFERENCE_KEY_DEFAULT_WHITE),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "black_b",
            "颜色差值键",
            "黑色的部分 B",
            PropertyValue::Float(crate::COLOR_DIFFERENCE_KEY_DEFAULT_OPEN_BLACK_B),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "white_b",
            "颜色差值键",
            "白色区域中的 B 部分",
            PropertyValue::Float(crate::COLOR_DIFFERENCE_KEY_DEFAULT_OPEN_WHITE_B),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "gamma_b",
            "颜色差值键",
            "B 部分的灰度系数",
            PropertyValue::Float(crate::COLOR_DIFFERENCE_KEY_DEFAULT_GAMMA),
            Some(crate::COLOR_DIFFERENCE_KEY_MIN_GAMMA as f64),
            Some(crate::COLOR_DIFFERENCE_KEY_MAX_GAMMA as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "black_outside_b",
            "颜色差值键",
            "黑色区域外的 B 部分",
            PropertyValue::Float(crate::COLOR_DIFFERENCE_KEY_DEFAULT_OPEN_OUTSIDE_B),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "white_outside_b",
            "颜色差值键",
            "白色区域外的 B 部分",
            PropertyValue::Float(crate::COLOR_DIFFERENCE_KEY_DEFAULT_OPEN_OUTSIDE_B),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "black_mask",
            "颜色差值键",
            "黑色遮罩",
            PropertyValue::Float(crate::COLOR_DIFFERENCE_KEY_DEFAULT_BLACK_MASK),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "white_mask",
            "颜色差值键",
            "白色遮罩",
            PropertyValue::Float(crate::COLOR_DIFFERENCE_KEY_DEFAULT_WHITE_MASK),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "mask_gamma",
            "颜色差值键",
            "遮罩灰度系数",
            PropertyValue::Float(crate::COLOR_DIFFERENCE_KEY_DEFAULT_GAMMA),
            Some(crate::COLOR_DIFFERENCE_KEY_MIN_GAMMA as f64),
            Some(crate::COLOR_DIFFERENCE_KEY_MAX_GAMMA as f64),
            Some(0.1),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let key_id = builtin_parameter_id(effect_type, "key_colour");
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
                    Some(_) => Err(invalid(format!("颜色差值键的参数 {parameter} 必须是数值"))),
                    None => Ok(fallback),
                }
            }
            let defaults = crate::ColorDifferenceKeyParameters::default();
            let mut parameters = defaults;
            match effect.evaluate_parameter(&key_id, context.time) {
                Some(PropertyValue::Color(color)) => {
                    parameters.key_colour = [color.r, color.g, color.b];
                }
                Some(_) => return Err(invalid("颜色差值键的主色必须是颜色值".to_string())),
                None => {}
            }
            for (parameter, fallback) in [
                ("accuracy", defaults.accuracy),
                ("black_a", defaults.black_a),
                ("white_a", defaults.white_a),
                ("gamma_a", defaults.gamma_a),
                ("black_outside_a", defaults.black_outside_a),
                ("white_outside_a", defaults.white_outside_a),
                ("black_b", defaults.black_b),
                ("white_b", defaults.white_b),
                ("gamma_b", defaults.gamma_b),
                ("black_outside_b", defaults.black_outside_b),
                ("white_outside_b", defaults.white_outside_b),
                ("black_mask", defaults.black_mask),
                ("white_mask", defaults.white_mask),
                ("mask_gamma", defaults.mask_gamma),
            ] {
                let value = read(effect, context, &invalid, parameter, fallback)?;
                match parameter {
                    "accuracy" => parameters.accuracy = value,
                    "black_a" => parameters.black_a = value,
                    "white_a" => parameters.white_a = value,
                    "gamma_a" => parameters.gamma_a = value,
                    "black_outside_a" => parameters.black_outside_a = value,
                    "white_outside_a" => parameters.white_outside_a = value,
                    "black_b" => parameters.black_b = value,
                    "white_b" => parameters.white_b = value,
                    "gamma_b" => parameters.gamma_b = value,
                    "black_outside_b" => parameters.black_outside_b = value,
                    "white_outside_b" => parameters.white_outside_b = value,
                    "black_mask" => parameters.black_mask = value,
                    "white_mask" => parameters.white_mask = value,
                    "mask_gamma" => parameters.mask_gamma = value,
                    _ => {}
                }
            }
            let grade = crate::ColorDifferenceKeyGrade::new(parameters)
                .map_err(|error| invalid(error.to_string()))?;
            graph.append_unary(EffectRenderOp::ColorDifferenceKey { grade });
            Ok(())
        })
    }),
};

pub(super) static DIFFERENCE_MATTE: Builtin = Builtin {
    define: |properties, effect_type| {
        const GROUP: &str = "差值遮罩";
        define_builtin_property(
            properties,
            effect_type,
            "layer",
            GROUP,
            "参考图层",
            PropertyValue::Int(crate::DEFAULT_LAYER as i64),
            Some(crate::MIN_LAYER as f64),
            Some(crate::MAX_LAYER as f64),
            Some(1.0),
        );
        let size_modes = crate::DifferenceMatteSizeMode::ALL
            .into_iter()
            .map(|mode| {
                ParameterEnumOption::new(
                    mode.as_key(),
                    mode.label(),
                    format!(
                        "mondrian.effect.difference_matte.size_mode.{}",
                        mode.as_key()
                    ),
                )
            })
            .collect();
        define_builtin_enum_property(
            properties,
            effect_type,
            "size_mode",
            GROUP,
            "适配方式",
            crate::DifferenceMatteSizeMode::Stretch.as_key(),
            size_modes,
        );
        define_builtin_property(
            properties,
            effect_type,
            "tolerance",
            GROUP,
            "容差",
            PropertyValue::Float(crate::difference_matte::DEFAULT_TOLERANCE),
            Some(crate::MIN_TOLERANCE as f64),
            Some(crate::MAX_TOLERANCE as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "softness",
            GROUP,
            "柔和度",
            PropertyValue::Float(0.0),
            Some(crate::MIN_SOFTNESS as f64),
            Some(crate::MAX_SOFTNESS as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "blur",
            GROUP,
            "模糊",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(crate::DIFFERENCE_MATTE_MAX_BLUR_PIXELS as f64),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let layer_id = builtin_parameter_id(effect_type, "layer");
        let size_mode_id = builtin_parameter_id(effect_type, "size_mode");
        let tolerance_id = builtin_parameter_id(effect_type, "tolerance");
        let softness_id = builtin_parameter_id(effect_type, "softness");
        let blur_id = builtin_parameter_id(effect_type, "blur");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let layer = match effect.evaluate_parameter(&layer_id, context.time) {
                Some(PropertyValue::Int(value)) if (1..=19).contains(&value) => value as u32,
                Some(_) => {
                    return Err(invalid(format!(
                        "差值遮罩的图层参数必须是 {} 到 {} 之间的整数",
                        crate::MIN_LAYER,
                        crate::MAX_LAYER
                    )));
                }
                None => crate::DEFAULT_LAYER,
            };
            let size_mode = effect
                .evaluate_enum_parameter(&size_mode_id, context.time)
                .and_then(|key| crate::DifferenceMatteSizeMode::from_key(&key))
                .unwrap_or(crate::DifferenceMatteSizeMode::Stretch);
            let tolerance = match effect.evaluate_parameter(&tolerance_id, context.time) {
                Some(PropertyValue::Float(value)) => value,
                Some(_) => {
                    return Err(invalid("差值遮罩的容差参数必须是数值".to_string()));
                }
                None => crate::difference_matte::DEFAULT_TOLERANCE,
            };
            let softness = match effect.evaluate_parameter(&softness_id, context.time) {
                Some(PropertyValue::Float(value)) => value,
                Some(_) => {
                    return Err(invalid("差值遮罩的柔和度参数必须是数值".to_string()));
                }
                None => 0.0,
            };
            let blur = match effect.evaluate_parameter(&blur_id, context.time) {
                Some(PropertyValue::Float(value)) => value,
                Some(_) => {
                    return Err(invalid("差值遮罩的模糊参数必须是数值".to_string()));
                }
                None => 0.0,
            };
            let grade =
                crate::DifferenceMatteGrade::new(layer, size_mode, tolerance, softness, blur)
                    .map_err(|error| {
                        invalid(format!("差值遮罩的参数 {} 超出范围", error.parameter()))
                    })?;
            let auxiliary = graph.append_external_input(
                layer,
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                EffectColorDomainContract::SCENE_LINEAR,
            );
            // The centre-crop window can address pixels the reference does
            // not cover, and those must read as transparent instead of
            // repeating the border texel; the plain stretch keeps the
            // clamped border.
            let sampling = match size_mode {
                crate::DifferenceMatteSizeMode::Stretch => {
                    crate::AuxiliarySampling::FRAME_TRANSFORM_LINEAR_CLAMP
                }
                crate::DifferenceMatteSizeMode::CenterCrop => crate::AuxiliarySampling::new(
                    crate::AuxiliaryCoordinateMapping::FrameTransform,
                    crate::AuxiliaryFilter::Linear,
                    crate::AuxiliaryOutOfBounds::Transparent,
                ),
            };
            let output = graph.add_auxiliary_effect(
                graph.current_output(),
                auxiliary,
                EffectRenderOp::DifferenceMatte { grade },
                crate::AuxiliaryRole::Layer,
                sampling,
            );
            graph.set_current_output(output);
            Ok(())
        })
    }),
};

pub(super) static INNER_OUTER_KEY: Builtin = Builtin {
    define: |properties, effect_type| {
        const GROUP: &str = "内部/外部键";
        for (parameter, name, value) in [
            (
                "foreground_colour",
                "前景色",
                crate::KEY_INNER_OUTER_DEFAULT_FOREGROUND_COLOUR,
            ),
            (
                "background_colour",
                "背景色",
                crate::KEY_INNER_OUTER_DEFAULT_BACKGROUND_COLOUR,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                GROUP,
                name,
                PropertyValue::Color(Color { r: value[0], g: value[1], b: value[2], a: 1.0 }),
                None,
                None,
                None,
            );
        }
        for (parameter, name, value) in [
            (
                "foreground_point",
                "前景取样点",
                crate::KEY_INNER_OUTER_DEFAULT_FOREGROUND_POINT,
            ),
            (
                "background_point",
                "背景取样点",
                crate::KEY_INNER_OUTER_DEFAULT_BACKGROUND_POINT,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                GROUP,
                name,
                PropertyValue::Vec2(glam::Vec2::new(value[0], value[1])),
                Some(0.0),
                Some(1.0),
                Some(0.01),
            );
        }
        define_builtin_enum_property(
            properties,
            effect_type,
            "matte_source",
            GROUP,
            "遮罩来源",
            "foreground",
            vec![
                ParameterEnumOption::new(
                    "foreground",
                    "前景",
                    "mondrian.effect.inner_outer_key.matte_source.foreground",
                ),
                ParameterEnumOption::new(
                    "background",
                    "背景",
                    "mondrian.effect.inner_outer_key.matte_source.background",
                ),
            ],
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "colour_purity",
            GROUP,
            "颜色纯度",
            "loose",
            vec![
                ParameterEnumOption::new(
                    "loose",
                    "宽松",
                    "mondrian.effect.inner_outer_key.colour_purity.loose",
                ),
                ParameterEnumOption::new(
                    "standard",
                    "标准",
                    "mondrian.effect.inner_outer_key.colour_purity.standard",
                ),
                ParameterEnumOption::new(
                    "strict",
                    "严格",
                    "mondrian.effect.inner_outer_key.colour_purity.strict",
                ),
            ],
        );
        define_builtin_property(
            properties,
            effect_type,
            "choke",
            GROUP,
            "收缩扩张",
            PropertyValue::Float(crate::KEY_INNER_OUTER_DEFAULT_CHOKE_PIXELS),
            Some(crate::KEY_INNER_OUTER_MIN_CHOKE_PIXELS as f64),
            Some(crate::KEY_INNER_OUTER_MAX_CHOKE_PIXELS as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "feather",
            GROUP,
            "边缘羽化",
            PropertyValue::Float(crate::KEY_INNER_OUTER_DEFAULT_FEATHER_PIXELS),
            Some(0.0),
            Some(crate::KEY_INNER_OUTER_MAX_FEATHER_PIXELS as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "despill",
            GROUP,
            "去溢色",
            PropertyValue::Int(i64::from(crate::KEY_INNER_OUTER_DEFAULT_DESPILL)),
            Some(0.0),
            Some(crate::KEY_INNER_OUTER_MAX_DESPILL as f64),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let foreground_colour_id = builtin_parameter_id(effect_type, "foreground_colour");
        let background_colour_id = builtin_parameter_id(effect_type, "background_colour");
        let foreground_point_id = builtin_parameter_id(effect_type, "foreground_point");
        let background_point_id = builtin_parameter_id(effect_type, "background_point");
        let matte_source_id = builtin_parameter_id(effect_type, "matte_source");
        let colour_purity_id = builtin_parameter_id(effect_type, "colour_purity");
        let choke_id = builtin_parameter_id(effect_type, "choke");
        let feather_id = builtin_parameter_id(effect_type, "feather");
        let despill_id = builtin_parameter_id(effect_type, "despill");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let defaults = crate::InnerOuterKeyParameters::default();
            let mut parameters = defaults;
            let colour = |parameter_id: &ParameterId,
                          name: &str,
                          fallback: [f32; 3]|
             -> Result<[f32; 3], EffectGraphBuildError> {
                match effect.evaluate_parameter(parameter_id, context.time) {
                    Some(PropertyValue::Color(color)) => Ok([color.r, color.g, color.b]),
                    Some(_) => Err(invalid(format!("内部/外部键的{name}必须是颜色值"))),
                    None => Ok(fallback),
                }
            };
            // The two sampling points are authored in normalised frame
            // coordinates; a point outside 0..1 makes the estimate fall
            // back to the authored colour, which the schema keeps
            // unreachable by limiting the control to 0..1.
            let point = |parameter_id: &ParameterId,
                         name: &str,
                         fallback: [f32; 2]|
             -> Result<[f32; 2], EffectGraphBuildError> {
                match effect.evaluate_parameter(parameter_id, context.time) {
                    Some(PropertyValue::Vec2(point)) => Ok([point.x, point.y]),
                    Some(PropertyValue::DoubleVec2(point)) => {
                        Ok([point[0] as f32, point[1] as f32])
                    }
                    Some(_) => Err(invalid(format!("内部/外部键的{name}必须是坐标点"))),
                    None => Ok(fallback),
                }
            };
            let enumeration = |parameter_id: &ParameterId,
                               name: &str|
             -> Result<Option<String>, EffectGraphBuildError> {
                match effect.evaluate_parameter(parameter_id, context.time) {
                    Some(PropertyValue::Enum(key)) => Ok(Some(key)),
                    Some(_) => Err(invalid(format!("内部/外部键的{name}必须是菜单项"))),
                    None => Ok(None),
                }
            };
            parameters.foreground_colour =
                colour(&foreground_colour_id, "前景色", defaults.foreground_colour)?;
            parameters.background_colour =
                colour(&background_colour_id, "背景色", defaults.background_colour)?;
            parameters.foreground_point = point(
                &foreground_point_id,
                "前景取样点",
                defaults.foreground_point,
            )?;
            parameters.background_point = point(
                &background_point_id,
                "背景取样点",
                defaults.background_point,
            )?;
            if let Some(key) = enumeration(&matte_source_id, "遮罩来源")? {
                parameters.matte_source = crate::MatteSource::from_key(&key).ok_or_else(|| {
                    invalid(format!("内部/外部键的遮罩来源没有对应的菜单项 {key}"))
                })?;
            }
            if let Some(key) = enumeration(&colour_purity_id, "颜色纯度")? {
                parameters.colour_purity =
                    crate::ColourPurity::from_key(&key).ok_or_else(|| {
                        invalid(format!("内部/外部键的颜色纯度没有对应的菜单项 {key}"))
                    })?;
            }
            parameters.choke =
                effect.evaluate_f32_parameter(&choke_id, context.time, defaults.choke);
            parameters.feather =
                effect.evaluate_f32_parameter(&feather_id, context.time, defaults.feather);
            let despill = effect
                .evaluate_f32_parameter(
                    &despill_id,
                    context.time,
                    f32::from(defaults.despill.as_code()),
                )
                .round();
            parameters.despill =
                crate::DespillStrength::from_code(u8::try_from(despill as i64).map_err(|_| {
                    invalid("内部/外部键的去溢色必须是 0 到 2 之间的整数".to_string())
                })?)
                .ok_or_else(|| invalid("内部/外部键的去溢色必须是 0、1 或 2".to_string()))?;
            let grade = crate::InnerOuterKeyGrade::new(parameters).map_err(|error| {
                invalid(format!(
                    "内部/外部键的参数 {} 超出文档范围",
                    error.parameter()
                ))
            })?;
            // The default parameters already key the screen colour, so the
            // node is always appended: the effect has no identity case.
            debug_assert!(!grade.is_identity());
            graph.append_unary(EffectRenderOp::InnerOuterKey { grade });
            Ok(())
        })
    }),
};

pub(super) static SIMPLE_WIRE_REMOVAL: Builtin = Builtin {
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
                "简易祛线",
                name,
                PropertyValue::Float(default),
                Some(f64::from(-crate::SIMPLE_WIRE_REMOVAL_MAX_COORDINATE)),
                Some(f64::from(crate::SIMPLE_WIRE_REMOVAL_MAX_COORDINATE)),
                Some(1.0),
            );
        }
        define_builtin_enum_property(
            properties,
            effect_type,
            "removal_style",
            "简易祛线",
            "移除样式",
            crate::SimpleWireRemovalStyle::Displace.as_key(),
            crate::SimpleWireRemovalStyle::ALL
                .into_iter()
                .map(|style| {
                    ParameterEnumOption::new(
                        style.as_key(),
                        style.label(),
                        format!(
                            "mondrian.effect.simple_wire_removal.removal_style.{}",
                            style.as_key()
                        ),
                    )
                })
                .collect(),
        );
        for (parameter, label, default, minimum, maximum, step) in [
            (
                "thickness",
                "厚度",
                crate::SIMPLE_WIRE_REMOVAL_DEFAULT_THICKNESS,
                0.0,
                f64::from(crate::SIMPLE_WIRE_REMOVAL_MAX_THICKNESS),
                1.0,
            ),
            (
                "slope",
                "斜率",
                crate::SIMPLE_WIRE_REMOVAL_DEFAULT_SLOPE,
                0.0,
                1.0,
                0.01,
            ),
            (
                "mirror_blend",
                "镜像混合（仅置换类）",
                crate::SIMPLE_WIRE_REMOVAL_DEFAULT_MIRROR_BLEND,
                0.0,
                1.0,
                0.01,
            ),
            (
                "frame_offset",
                "帧偏移（仅帧偏移样式）",
                crate::SIMPLE_WIRE_REMOVAL_DEFAULT_FRAME_OFFSET,
                f64::from(-crate::SIMPLE_WIRE_REMOVAL_MAX_FRAME_OFFSET),
                f64::from(crate::SIMPLE_WIRE_REMOVAL_MAX_FRAME_OFFSET),
                1.0,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "简易祛线",
                label,
                PropertyValue::Float(default),
                Some(minimum),
                Some(maximum),
                Some(step),
            );
        }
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
            let float = |id: &mondrian_core::ParameterId,
                         name: &'static str,
                         fallback: f32|
             -> Result<f32, EffectGraphBuildError> {
                match effect.evaluate_parameter(id, context.time) {
                    Some(PropertyValue::Float(value)) => Ok(value),
                    Some(_) => Err(invalid(format!(
                        "simple wire removal {name} must be a float"
                    ))),
                    None => Ok(fallback),
                }
            };
            let point_a = [
                float(
                    &point_a_x_id,
                    "point_a_x",
                    crate::SIMPLE_WIRE_REMOVAL_DEFAULT_POINT_A[0],
                )?,
                float(
                    &point_a_y_id,
                    "point_a_y",
                    crate::SIMPLE_WIRE_REMOVAL_DEFAULT_POINT_A[1],
                )?,
            ];
            let point_b = [
                float(
                    &point_b_x_id,
                    "point_b_x",
                    crate::SIMPLE_WIRE_REMOVAL_DEFAULT_POINT_B[0],
                )?,
                float(
                    &point_b_y_id,
                    "point_b_y",
                    crate::SIMPLE_WIRE_REMOVAL_DEFAULT_POINT_B[1],
                )?,
            ];
            let style = match effect.evaluate_parameter(&style_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::SimpleWireRemovalStyle::from_key(&key)
                    .ok_or_else(|| {
                        invalid(format!(
                            "simple wire removal style {key} is not a declared option"
                        ))
                    })?,
                Some(_) => {
                    return Err(invalid(
                        "simple wire removal style must be an enumeration".to_owned(),
                    ));
                }
                None => crate::SimpleWireRemovalStyle::default(),
            };
            let thickness = float(
                &thickness_id,
                "thickness",
                crate::SIMPLE_WIRE_REMOVAL_DEFAULT_THICKNESS,
            )?;
            let slope = float(&slope_id, "slope", crate::SIMPLE_WIRE_REMOVAL_DEFAULT_SLOPE)?;
            let mirror_blend = float(
                &mirror_blend_id,
                "mirror_blend",
                crate::SIMPLE_WIRE_REMOVAL_DEFAULT_MIRROR_BLEND,
            )?;
            // The authored offset is validated for every style: inert
            // controls still round-trip and fail closed, they are just
            // canonicalised out of the op identity for other styles.
            let raw_frame_offset = float(
                &frame_offset_id,
                "frame_offset",
                crate::SIMPLE_WIRE_REMOVAL_DEFAULT_FRAME_OFFSET,
            )?;
            if !raw_frame_offset.is_finite() {
                return Err(invalid(
                    "simple wire removal frame offset must be finite".to_owned(),
                ));
            }
            let rounded = raw_frame_offset.round();
            if rounded < -(crate::SIMPLE_WIRE_REMOVAL_MAX_FRAME_OFFSET as f32)
                || rounded > crate::SIMPLE_WIRE_REMOVAL_MAX_FRAME_OFFSET as f32
            {
                return Err(invalid(
                    "simple wire removal frame offset is outside the declared range".to_owned(),
                ));
            }
            let frame_offset = rounded as i32;
            let grade = crate::SimpleWireRemovalGrade::new(
                point_a,
                point_b,
                style,
                thickness,
                slope,
                mirror_blend,
                frame_offset,
            )
            .map_err(|error| invalid(error.to_string()))?;
            let grade = match reference_grid(effect, SIMPLE_WIRE_GRID)? {
                Some(grid) => grade.with_reference_grid(grid).ok_or_else(|| {
                    invalid("simple wire removal requires a non-empty reference grid".into())
                })?,
                None => grade,
            };
            if style.uses_frame_offset() {
                // Frame Offset always owns a frame grid, even for a static
                // zero offset that will compile to a pass-through.
                let frame = context.frame_context.ok_or_else(|| {
                    invalid("simple wire removal frame offset requires frame context".to_owned())
                })?;
                let extent = crate::simple_wire_removal::author_time_extent(effect, Some(frame));
                if extent == crate::EffectTemporalInputExtent::UNBOUNDED {
                    return Err(invalid(
                        "simple wire removal frame offset cannot declare a finite temporal extent"
                            .to_owned(),
                    ));
                }
                if extent != crate::EffectTemporalInputExtent::CURRENT_FRAME {
                    // Emit even when the clamped target equals the current
                    // frame (`Some(0)`) or this frame's geometry is the
                    // identity: the declared finite temporal contract must
                    // always own a temporal node.
                    let frame_shift = crate::simple_wire_removal::frame_offset_shift(
                        frame,
                        context.time,
                        frame_offset,
                    )
                    .map_err(|error| invalid(error.to_string()))?;
                    graph.append_unary(EffectRenderOp::SimpleWireRemoval {
                        grade,
                        frame_shift: Some(frame_shift),
                    });
                }
            } else if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::SimpleWireRemoval { grade, frame_shift: None });
            }
            Ok(())
        })
    }),
};
