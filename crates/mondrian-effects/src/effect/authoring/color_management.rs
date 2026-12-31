//! Property schemas and graph factories for color management.

use super::*;

pub(super) static GAMUT_COMPRESSION: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_enum_property(
            properties,
            effect_type,
            "current_gamut",
            "色域限制器",
            "当前色域",
            crate::GamutLimiterGamut::DEFAULT.as_key(),
            crate::GamutLimiterGamut::ALL
                .into_iter()
                .map(|gamut| {
                    let key = gamut.as_key();
                    ParameterEnumOption::new(
                        key,
                        gamut.caption(),
                        format!("builtin.gamut_compression.current_gamut.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "current_gamma",
            "色域限制器",
            "当前伽马",
            crate::GamutTransfer::DEFAULT.as_key(),
            crate::GamutTransfer::ALL
                .into_iter()
                .map(|gamma| {
                    let key = gamma.as_key();
                    ParameterEnumOption::new(
                        key,
                        gamma.caption(),
                        format!("builtin.gamut_compression.current_gamma.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "limiting_gamut",
            "色域限制器",
            "限制色域到",
            crate::GamutLimiterGamut::DEFAULT.as_key(),
            crate::GamutLimiterGamut::ALL
                .into_iter()
                .map(|gamut| {
                    let key = gamut.as_key();
                    ParameterEnumOption::new(
                        key,
                        gamut.caption(),
                        format!("builtin.gamut_compression.limiting_gamut.{key}"),
                    )
                })
                .collect(),
        );
    },
    factory: Factory::Frame(|_| {
        Arc::new(|effect, context, graph| {
            let grade = crate::gamut_limiter_grade_from_node(
                effect,
                context.time,
                context.working_color_space,
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            graph.append_unary(EffectRenderOp::GamutLimiter { grade });
            Ok(())
        })
    }),
};

pub(super) static HIGHLIGHT_RECOVERY: Builtin = Builtin {
    define: |properties, effect_type| {
        const GROUP: &str = "阴影/高光";
        let defaults = crate::ShadowHighlightParameters::default();
        define_builtin_property(
            properties,
            effect_type,
            "auto_amounts",
            GROUP,
            "自动数量",
            PropertyValue::Bool(defaults.auto_amounts),
            None,
            None,
            None,
        );
        for (parameter, label, default, minimum, maximum, step) in [
            (
                "shadow_amount",
                "阴影数量",
                defaults.shadow_amount,
                0.0,
                crate::SHADOW_HIGHLIGHT_MAX_SHADOW_AMOUNT,
                0.1,
            ),
            (
                "highlight_amount",
                "高光数量",
                defaults.highlight_amount,
                0.0,
                crate::SHADOW_HIGHLIGHT_MAX_HIGHLIGHT_AMOUNT,
                0.1,
            ),
            (
                "shadow_tonal_width",
                "阴影色调宽度",
                defaults.shadow_tonal_width,
                0.0,
                crate::SHADOW_HIGHLIGHT_MAX_SHADOW_TONAL_WIDTH,
                0.1,
            ),
            (
                "shadow_radius",
                "阴影半径",
                defaults.shadow_radius,
                0.0,
                crate::SHADOW_HIGHLIGHT_MAX_SHADOW_RADIUS,
                1.0,
            ),
            (
                "highlight_tonal_width",
                "高光色调宽度",
                defaults.highlight_tonal_width,
                0.0,
                crate::SHADOW_HIGHLIGHT_MAX_HIGHLIGHT_TONAL_WIDTH,
                0.1,
            ),
            (
                "highlight_radius",
                "高光半径",
                defaults.highlight_radius,
                0.0,
                crate::SHADOW_HIGHLIGHT_MAX_HIGHLIGHT_RADIUS,
                1.0,
            ),
            (
                "color_correction",
                "颜色校正",
                defaults.color_correction,
                crate::SHADOW_HIGHLIGHT_MIN_COLOR_CORRECTION,
                crate::SHADOW_HIGHLIGHT_MAX_COLOR_CORRECTION,
                1.0,
            ),
            (
                "midtone_contrast",
                "中间调对比度",
                defaults.midtone_contrast,
                crate::SHADOW_HIGHLIGHT_MIN_MIDTONE_CONTRAST,
                crate::SHADOW_HIGHLIGHT_MAX_MIDTONE_CONTRAST,
                1.0,
            ),
            (
                "black_clip",
                "修剪黑色",
                defaults.black_clip,
                0.0,
                crate::SHADOW_HIGHLIGHT_MAX_BLACK_CLIP,
                0.01,
            ),
            (
                "white_clip",
                "修剪白色",
                defaults.white_clip,
                0.0,
                crate::SHADOW_HIGHLIGHT_MAX_WHITE_CLIP,
                0.01,
            ),
            (
                "blend_with_original",
                "与原始图像混合",
                defaults.blend_with_original,
                0.0,
                crate::SHADOW_HIGHLIGHT_MAX_BLEND_WITH_ORIGINAL,
                0.1,
            ),
            (
                "temporal_smoothing",
                "时域平滑（秒）",
                defaults.temporal_smoothing,
                crate::SHADOW_HIGHLIGHT_MIN_TEMPORAL_SMOOTHING,
                crate::SHADOW_HIGHLIGHT_MAX_TEMPORAL_SMOOTHING,
                0.01,
            ),
            (
                "scene_detection",
                "场景切换阈值",
                defaults.scene_detection,
                crate::SHADOW_HIGHLIGHT_MIN_SCENE_DETECTION,
                crate::SHADOW_HIGHLIGHT_MAX_SCENE_DETECTION,
                0.01,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                GROUP,
                label,
                PropertyValue::Float(default),
                Some(f64::from(minimum)),
                Some(f64::from(maximum)),
                Some(step),
            );
        }
    },
    factory: Factory::Frame(|_| {
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let grade = crate::shadow_highlight::shadow_highlight_grade_from_node(
                effect,
                context.time,
                context.working_color_space,
            )
            .map_err(|e| invalid(e.to_string()))?;
            // Preserve the same node across animation. If smoothing is inactive
            // at this time, its one-sample window uses only the current frame.
            if crate::shadow_highlight::shadow_highlight_is_temporal_capable(effect) {
                let frame = context.frame_context.ok_or_else(|| {
                    invalid(
                        "shadow/highlight temporal smoothing requires the sequence frame grid"
                            .to_owned(),
                    )
                })?;
                // Temporal smoothing only acts with Auto Amounts:
                // auto=false resolves an inert one-sample window
                // and requests no neighbour. Scene detection is a
                // modifier of that active smoothing window.
                let smoothing = if grade.parameters().auto_amounts {
                    grade.temporal_smoothing_seconds()
                } else {
                    0.0
                };
                let plan = crate::plan_auto_correct_temporal(frame, context.time, smoothing)
                    .map_err(|error| {
                        invalid(format!(
                            "shadow/highlight temporal window is invalid: {error}"
                        ))
                    })?;
                graph.append_unary(EffectRenderOp::ShadowHighlightTemporal { grade, plan });
            } else if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::ShadowHighlight { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static BROADCAST_SAFE: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_enum_property(
            properties,
            effect_type,
            "locale",
            "广播安全",
            "广播区域设置",
            crate::BroadcastLocale::Ntsc.as_key(),
            crate::BroadcastLocale::ALL
                .into_iter()
                .map(|locale| {
                    ParameterEnumOption::new(
                        locale.as_key(),
                        locale.label(),
                        format!("mondrian.effect.broadcast_safe.locale.{}", locale.as_key()),
                    )
                })
                .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "mode",
            "广播安全",
            "确保颜色安全的方式",
            crate::BroadcastSafeMode::ReduceLuminance.as_key(),
            crate::BroadcastSafeMode::ALL
                .into_iter()
                .map(|mode| {
                    ParameterEnumOption::new(
                        mode.as_key(),
                        mode.label(),
                        format!("mondrian.effect.broadcast_safe.mode.{}", mode.as_key()),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "ire",
            "广播安全",
            "最大信号振幅 (IRE)",
            PropertyValue::Float(110.0),
            Some(90.0),
            Some(120.0),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let locale_id = builtin_parameter_id(effect_type, "locale");
        let mode_id = builtin_parameter_id(effect_type, "mode");
        let ire_id = builtin_parameter_id(effect_type, "ire");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let locale = match effect.evaluate_parameter(&locale_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::BroadcastLocale::from_key(&key)
                    .ok_or_else(|| {
                        invalid(format!(
                            "broadcast safe locale {key} is not a declared option"
                        ))
                    })?,
                Some(_) => {
                    return Err(invalid(
                        "broadcast safe locale must be an enumeration".to_owned(),
                    ));
                }
                None => crate::BroadcastLocale::Ntsc,
            };
            let mode = match effect.evaluate_parameter(&mode_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::BroadcastSafeMode::from_key(&key)
                    .ok_or_else(|| {
                        invalid(format!(
                            "broadcast safe mode {key} is not a declared option"
                        ))
                    })?,
                Some(_) => {
                    return Err(invalid(
                        "broadcast safe mode must be an enumeration".to_owned(),
                    ));
                }
                None => crate::BroadcastSafeMode::ReduceLuminance,
            };
            let grade = crate::BroadcastSafeGrade::new(
                locale,
                mode,
                effect.evaluate_f32_parameter(&ire_id, context.time, 110.0),
            )
            .map_err(|error| invalid(error.to_string()))?;
            graph.append_unary(EffectRenderOp::BroadcastSafe { grade });
            Ok(())
        })
    }),
};

pub(super) static HDR_TONE_MAPPING: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_enum_property(
            properties,
            effect_type,
            "mode",
            "HDR 色调映射",
            "色调映射方式",
            crate::ToneMapMode::Reinhard.as_key(),
            crate::ToneMapMode::ALL
                .into_iter()
                .map(|mode| {
                    ParameterEnumOption::new(
                        mode.as_key(),
                        mode.label(),
                        format!("mondrian.effect.hdr_tone_mapping.mode.{}", mode.as_key()),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "gain",
            "HDR 色调映射",
            "曝光增益",
            PropertyValue::Float(1.0),
            Some(f64::from(crate::HDR_TONE_MAPPING_MIN_GAIN)),
            Some(f64::from(crate::HDR_TONE_MAPPING_MAX_GAIN)),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "gamma",
            "HDR 色调映射",
            "显示 Gamma",
            PropertyValue::Float(1.0),
            Some(f64::from(crate::HDR_TONE_MAPPING_MIN_GAMMA)),
            Some(f64::from(crate::HDR_TONE_MAPPING_MAX_GAMMA)),
            Some(0.01),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let mode_id = builtin_parameter_id(effect_type, "mode");
        let gain_id = builtin_parameter_id(effect_type, "gain");
        let gamma_id = builtin_parameter_id(effect_type, "gamma");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let mode = match effect.evaluate_parameter(&mode_id, context.time) {
                Some(PropertyValue::Enum(key)) => {
                    crate::ToneMapMode::from_key(&key).ok_or_else(|| {
                        invalid(format!(
                            "hdr tone mapping mode {key} is not a declared option"
                        ))
                    })?
                }
                Some(_) => {
                    return Err(invalid(
                        "hdr tone mapping mode must be an enumeration".to_owned(),
                    ));
                }
                None => crate::ToneMapMode::Reinhard,
            };
            let grade = crate::HdrToneMappingGrade::new(
                mode,
                effect.evaluate_f32_parameter(&gain_id, context.time, 1.0),
                effect.evaluate_f32_parameter(&gamma_id, context.time, 1.0),
            )
            .map_err(|error| invalid(error.to_string()))?;
            // Tone mapping has no identity configuration: both curves
            // compress every positive value, even at the documented
            // defaults, so the operation is always appended.
            graph.append_unary(EffectRenderOp::HdrToneMapping { grade });
            Ok(())
        })
    }),
};

pub(super) static CINEON_CONVERTER: Builtin = Builtin {
    define: |properties, effect_type| {
        use crate::CineonFilmCalibration as Film;

        define_builtin_enum_property(
            properties,
            effect_type,
            "conversion",
            "对数转换",
            "转换类型",
            "log_to_linear",
            [
                ("log_to_linear", "Log to linear"),
                ("linear_to_log", "Linear to log"),
                ("linear_to_linear", "Linear to linear"),
                ("film_log_to_linear", "Calibrated film log to linear"),
                ("linear_to_film_log", "Linear to calibrated film log"),
            ]
            .into_iter()
            .map(|(key, caption)| {
                ParameterEnumOption::new(
                    key,
                    caption,
                    format!("builtin.cineon_converter.conversion.{key}"),
                )
            })
            .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "black_point",
            "对数转换",
            "10 位黑场",
            PropertyValue::Int(crate::CINEON_CONVERTER_DEFAULT_BLACK_POINT as i64),
            Some(crate::CINEON_CONVERTER_MIN_BLACK_POINT as f64),
            Some(crate::CINEON_CONVERTER_MAX_BLACK_POINT as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "internal_black",
            "对数转换",
            "内部黑场",
            PropertyValue::Float(crate::CINEON_CONVERTER_DEFAULT_INTERNAL_BLACK),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "white_point",
            "对数转换",
            "10 位白场",
            PropertyValue::Int(crate::CINEON_CONVERTER_DEFAULT_WHITE_POINT as i64),
            Some(crate::CINEON_CONVERTER_MIN_WHITE_POINT as f64),
            Some(crate::CINEON_CONVERTER_MAX_WHITE_POINT as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "internal_white",
            "对数转换",
            "内部白场",
            PropertyValue::Float(crate::CINEON_CONVERTER_DEFAULT_INTERNAL_WHITE),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "gamma",
            "对数转换",
            "灰度系数",
            PropertyValue::Float(crate::CINEON_CONVERTER_DEFAULT_GAMMA),
            Some(crate::CINEON_CONVERTER_MIN_GAMMA as f64),
            Some(crate::CINEON_CONVERTER_MAX_GAMMA as f64),
            Some(0.001),
        );
        define_builtin_property(
            properties,
            effect_type,
            "highlight",
            "对数转换",
            "高光滤除",
            PropertyValue::Float(crate::CINEON_CONVERTER_DEFAULT_HIGHLIGHT),
            Some(crate::CINEON_CONVERTER_MIN_HIGHLIGHT as f64),
            Some(crate::CINEON_CONVERTER_MAX_HIGHLIGHT as f64),
            Some(1.0),
        );
        let film = Film::default();
        for (keys, labels, values, low, high, step) in [
            (
                Film::LAD_KEYS,
                ["红色 LAD 码值", "绿色 LAD 码值", "蓝色 LAD 码值"],
                film.lad,
                0.,
                crate::CINEON_CONVERTER_MAX_WHITE_POINT,
                1.,
            ),
            (
                Film::MIDDLE_GRAY_KEYS,
                ["红色线性中灰", "绿色线性中灰", "蓝色线性中灰"],
                film.middle_gray,
                Film::MIN_GRAY,
                1.,
                0.001,
            ),
            (
                Film::GAMMA_KEYS,
                ["红色胶片伽马", "绿色胶片伽马", "蓝色胶片伽马"],
                film.gamma,
                Film::MIN_GAMMA,
                Film::MAX_GAMMA,
                0.01,
            ),
        ] {
            for channel in 0..3 {
                define_builtin_property(
                    properties,
                    effect_type,
                    keys[channel],
                    "胶片标定",
                    labels[channel],
                    PropertyValue::Float(values[channel]),
                    Some(f64::from(low)),
                    Some(f64::from(high)),
                    Some(step),
                );
            }
        }
    },
    factory: Factory::Frame(|effect_type| {
        let conversion_id = builtin_parameter_id(effect_type, "conversion");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let number = |parameter: &str| {
                let id = builtin_parameter_id(&effect.effect_type, parameter);
                match effect.evaluate_parameter(&id, context.time) {
                    Some(PropertyValue::Float(value)) => Ok(value),
                    Some(PropertyValue::Int(value)) => Ok(value as f32),
                    _ => Err(invalid(format!("对数转换的参数 {parameter} 必须是数值"))),
                }
            };
            let Some(PropertyValue::Enum(key)) =
                effect.evaluate_parameter(&conversion_id, context.time)
            else {
                return Err(invalid("对数转换的转换类型必须是菜单项".to_string()));
            };
            use crate::CineonFilmCalibration as Film;
            let rgb = |[r, g, b]: [&str; 3]| -> Result<_, EffectGraphBuildError> {
                Ok([number(r)?, number(g)?, number(b)?])
            };
            let parameters = crate::CineonConverterParameters {
                conversion: crate::CineonConversion::from_key(&key)
                    .ok_or_else(|| invalid(format!("对数转换的转换类型没有对应的菜单项 {key}")))?,
                black_point: number("black_point")?,
                internal_black: number("internal_black")?,
                white_point: number("white_point")?,
                internal_white: number("internal_white")?,
                gamma: number("gamma")?,
                highlight: number("highlight")?,
                film: Film {
                    lad: rgb(Film::LAD_KEYS)?,
                    middle_gray: rgb(Film::MIDDLE_GRAY_KEYS)?,
                    gamma: rgb(Film::GAMMA_KEYS)?,
                },
            };
            let grade = crate::CineonConverterGrade::new(parameters)
                .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::CineonConverter { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static CHROMATIC_ADAPTATION: Builtin = Builtin {
    define: |properties, effect_type| {
        // The eighteen authored values mirror the specified adaptation:
        // the transform, one white point per side (weight, naming mode,
        // preset or Kelvin or chromaticity) and the working colour space
        // and gamma the frame is decoded from.
        define_builtin_enum_property(
            properties,
            effect_type,
            "method",
            "色度适应",
            "方法",
            "cat02",
            [
                ("bradford", "Bradford"),
                ("cat02", "CAT02"),
                ("von_kries", "Von Kries"),
                ("xyz_scaling", "XYZ scaling"),
            ]
            .into_iter()
            .map(|(key, caption)| {
                ParameterEnumOption::new(
                    key,
                    caption,
                    format!("builtin.chromatic_adaptation.method.{key}"),
                )
            })
            .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "source_weight",
            "色度适应",
            "光源",
            PropertyValue::Float(crate::CHROMATIC_ADAPTATION_DEFAULT_SOURCE_WEIGHT),
            Some(crate::CHROMATIC_ADAPTATION_MIN_WEIGHT as f64),
            Some(crate::CHROMATIC_ADAPTATION_MAX_WEIGHT as f64),
            Some(0.01),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "source_mode",
            "色度适应",
            "光源类型",
            "preset",
            [
                ("preset", "Preset"),
                ("kelvin", "Kelvin"),
                ("chromatic", "Chromaticity"),
            ]
            .into_iter()
            .map(|(key, caption)| {
                ParameterEnumOption::new(
                    key,
                    caption,
                    format!("builtin.chromatic_adaptation.source_mode.{key}"),
                )
            })
            .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "source_preset",
            "色度适应",
            "标准光源",
            "d65",
            [
                ("d50", "D50"),
                ("d55", "D55"),
                ("d65", "D65"),
                ("d75", "D75"),
                ("a", "A"),
                ("c", "C"),
                ("e", "E"),
            ]
            .into_iter()
            .map(|(key, caption)| {
                ParameterEnumOption::new(
                    key,
                    caption,
                    format!("builtin.chromatic_adaptation.source_preset.{key}"),
                )
            })
            .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "source_kelvin",
            "色度适应",
            "开尔文",
            PropertyValue::Float(crate::CHROMATIC_ADAPTATION_DEFAULT_SOURCE_KELVIN),
            Some(crate::CHROMATIC_ADAPTATION_MIN_KELVIN as f64),
            Some(crate::CHROMATIC_ADAPTATION_MAX_KELVIN as f64),
            Some(10.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "source_tint",
            "色度适应",
            "色调",
            PropertyValue::Float(crate::CHROMATIC_ADAPTATION_DEFAULT_TINT),
            Some(crate::CHROMATIC_ADAPTATION_MIN_TINT as f64),
            Some(crate::CHROMATIC_ADAPTATION_MAX_TINT as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "source_x",
            "色度适应",
            "x",
            PropertyValue::Float(crate::CHROMATIC_ADAPTATION_DEFAULT_SOURCE_X),
            Some(crate::CHROMATIC_ADAPTATION_MIN_CHROMATICITY as f64),
            Some(crate::CHROMATIC_ADAPTATION_MAX_CHROMATICITY as f64),
            Some(0.001),
        );
        define_builtin_property(
            properties,
            effect_type,
            "source_y",
            "色度适应",
            "y",
            PropertyValue::Float(crate::CHROMATIC_ADAPTATION_DEFAULT_SOURCE_Y),
            Some(crate::CHROMATIC_ADAPTATION_MIN_CHROMATICITY as f64),
            Some(crate::CHROMATIC_ADAPTATION_MAX_CHROMATICITY as f64),
            Some(0.001),
        );
        define_builtin_property(
            properties,
            effect_type,
            "target_weight",
            "色度适应",
            "目标光源",
            PropertyValue::Float(crate::CHROMATIC_ADAPTATION_DEFAULT_TARGET_WEIGHT),
            Some(crate::CHROMATIC_ADAPTATION_MIN_WEIGHT as f64),
            Some(crate::CHROMATIC_ADAPTATION_MAX_WEIGHT as f64),
            Some(0.01),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "target_mode",
            "色度适应",
            "光源类型",
            "preset",
            [
                ("preset", "Preset"),
                ("kelvin", "Kelvin"),
                ("chromatic", "Chromaticity"),
            ]
            .into_iter()
            .map(|(key, caption)| {
                ParameterEnumOption::new(
                    key,
                    caption,
                    format!("builtin.chromatic_adaptation.target_mode.{key}"),
                )
            })
            .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "target_preset",
            "色度适应",
            "标准光源",
            "d65",
            [
                ("d50", "D50"),
                ("d55", "D55"),
                ("d65", "D65"),
                ("d75", "D75"),
                ("a", "A"),
                ("c", "C"),
                ("e", "E"),
            ]
            .into_iter()
            .map(|(key, caption)| {
                ParameterEnumOption::new(
                    key,
                    caption,
                    format!("builtin.chromatic_adaptation.target_preset.{key}"),
                )
            })
            .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "target_kelvin",
            "色度适应",
            "开尔文",
            PropertyValue::Float(crate::CHROMATIC_ADAPTATION_DEFAULT_TARGET_KELVIN),
            Some(crate::CHROMATIC_ADAPTATION_MIN_KELVIN as f64),
            Some(crate::CHROMATIC_ADAPTATION_MAX_KELVIN as f64),
            Some(10.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "target_tint",
            "色度适应",
            "色调",
            PropertyValue::Float(crate::CHROMATIC_ADAPTATION_DEFAULT_TINT),
            Some(crate::CHROMATIC_ADAPTATION_MIN_TINT as f64),
            Some(crate::CHROMATIC_ADAPTATION_MAX_TINT as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "target_x",
            "色度适应",
            "x",
            PropertyValue::Float(crate::CHROMATIC_ADAPTATION_DEFAULT_TARGET_X),
            Some(crate::CHROMATIC_ADAPTATION_MIN_CHROMATICITY as f64),
            Some(crate::CHROMATIC_ADAPTATION_MAX_CHROMATICITY as f64),
            Some(0.001),
        );
        define_builtin_property(
            properties,
            effect_type,
            "target_y",
            "色度适应",
            "y",
            PropertyValue::Float(crate::CHROMATIC_ADAPTATION_DEFAULT_TARGET_Y),
            Some(crate::CHROMATIC_ADAPTATION_MIN_CHROMATICITY as f64),
            Some(crate::CHROMATIC_ADAPTATION_MAX_CHROMATICITY as f64),
            Some(0.001),
        );
        define_builtin_property(
            properties,
            effect_type,
            "use_colour_space",
            "色度适应",
            "当前色彩空间和伽马",
            PropertyValue::Bool(crate::CHROMATIC_ADAPTATION_DEFAULT_USE_COLOUR_SPACE),
            None,
            None,
            None,
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "colour_space",
            "色度适应",
            "色彩空间",
            "rec709",
            [
                ("rec709", "Rec.709"),
                ("p3d65", "P3 D65"),
                ("rec2020", "Rec.2020"),
            ]
            .into_iter()
            .map(|(key, caption)| {
                ParameterEnumOption::new(
                    key,
                    caption,
                    format!("builtin.chromatic_adaptation.colour_space.{key}"),
                )
            })
            .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "gamma",
            "色度适应",
            "伽马",
            "linear",
            [
                ("linear", "Linear"),
                ("srgb", "sRGB"),
                ("rec709", "Rec.709"),
                ("gamma_2_2", "Gamma 2.2"),
                ("gamma_2_4", "Gamma 2.4"),
            ]
            .into_iter()
            .map(|(key, caption)| {
                ParameterEnumOption::new(
                    key,
                    caption,
                    format!("builtin.chromatic_adaptation.gamma.{key}"),
                )
            })
            .collect(),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let method_id = builtin_parameter_id(effect_type, "method");
        let source_mode_id = builtin_parameter_id(effect_type, "source_mode");
        let source_preset_id = builtin_parameter_id(effect_type, "source_preset");
        let target_mode_id = builtin_parameter_id(effect_type, "target_mode");
        let target_preset_id = builtin_parameter_id(effect_type, "target_preset");
        let space_id = builtin_parameter_id(effect_type, "colour_space");
        let gamma_id = builtin_parameter_id(effect_type, "gamma");
        let use_space_id = builtin_parameter_id(effect_type, "use_colour_space");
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
                    Some(_) => Err(invalid(format!("色度适应的参数 {parameter} 必须是数值"))),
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
                        None => Err(invalid(format!("色度适应的{name}没有对应的菜单项 {key}"))),
                    },
                    Some(_) => Err(invalid(format!("色度适应的{name}必须是菜单项"))),
                    None => Ok(None),
                }
            }
            let defaults = crate::ChromaticAdaptationParameters::default();
            let mut parameters = defaults;
            if let Some(method) = read_enum(
                effect,
                context,
                &invalid,
                &method_id,
                "方法",
                crate::ChromaticAdaptationMethod::from_key,
            )? {
                parameters.method = method;
            }
            if let Some(mode) = read_enum(
                effect,
                context,
                &invalid,
                &source_mode_id,
                "光源类型",
                crate::IlluminantMode::from_key,
            )? {
                parameters.source_mode = mode;
            }
            if let Some(preset) = read_enum(
                effect,
                context,
                &invalid,
                &source_preset_id,
                "标准光源",
                crate::StandardIlluminant::from_key,
            )? {
                parameters.source_preset = preset;
            }
            if let Some(mode) = read_enum(
                effect,
                context,
                &invalid,
                &target_mode_id,
                "光源类型",
                crate::IlluminantMode::from_key,
            )? {
                parameters.target_mode = mode;
            }
            if let Some(preset) = read_enum(
                effect,
                context,
                &invalid,
                &target_preset_id,
                "标准光源",
                crate::StandardIlluminant::from_key,
            )? {
                parameters.target_preset = preset;
            }
            if let Some(space) = read_enum(
                effect,
                context,
                &invalid,
                &space_id,
                "色彩空间",
                crate::ChromaticAdaptationSpace::from_key,
            )? {
                parameters.colour_space = space;
            }
            if let Some(gamma) = read_enum(
                effect,
                context,
                &invalid,
                &gamma_id,
                "伽马",
                crate::ChromaticAdaptationGamma::from_key,
            )? {
                parameters.gamma = gamma;
            }
            match effect.evaluate_parameter(&use_space_id, context.time) {
                Some(PropertyValue::Bool(value)) => parameters.use_colour_space = value,
                Some(_) => {
                    return Err(invalid(
                        "色度适应的当前色彩空间和伽马必须是开关".to_string(),
                    ))
                }
                None => {}
            }
            for (parameter, fallback) in [
                ("source_weight", defaults.source_weight),
                ("source_kelvin", defaults.source_kelvin),
                ("source_tint", defaults.source_tint),
                ("source_x", defaults.source_x),
                ("source_y", defaults.source_y),
                ("target_weight", defaults.target_weight),
                ("target_kelvin", defaults.target_kelvin),
                ("target_tint", defaults.target_tint),
                ("target_x", defaults.target_x),
                ("target_y", defaults.target_y),
            ] {
                let value = read(effect, context, &invalid, parameter, fallback)?;
                match parameter {
                    "source_weight" => parameters.source_weight = value,
                    "source_kelvin" => parameters.source_kelvin = value,
                    "source_tint" => parameters.source_tint = value,
                    "source_x" => parameters.source_x = value,
                    "source_y" => parameters.source_y = value,
                    "target_weight" => parameters.target_weight = value,
                    "target_kelvin" => parameters.target_kelvin = value,
                    "target_tint" => parameters.target_tint = value,
                    "target_x" => parameters.target_x = value,
                    "target_y" => parameters.target_y = value,
                    _ => {}
                }
            }
            let grade = crate::ChromaticAdaptationGrade::new(parameters)
                .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::ChromaticAdaptation { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static COLOR_SPACE_TRANSFORM: Builtin = Builtin {
    define: |properties, effect_type| {
        use crate::color_space_transform::{PiecewiseTransfer, CUSTOM_INPUT_XY, PRIMARY_RANGE};
        // Custom primaries and transfer belong to the same source profile.
        // Swap reverses both along with their respective preset endpoints.
        define_builtin_enum_property(
            properties,
            effect_type,
            "input_color_space",
            "色彩空间转换",
            "输入色彩空间",
            "rec709",
            [
                ("rec709", "Rec.709"),
                ("srgb", "sRGB"),
                ("p3d65", "P3 D65"),
                ("p3dci", "P3 DCI"),
                ("rec2020", "Rec.2020"),
                ("aces_ap1", "ACES AP1"),
                ("aces_ap0", "ACES AP0"),
                ("custom", "自定义 RGB 基色与白点"),
            ]
            .into_iter()
            .map(|(key, caption)| {
                ParameterEnumOption::new(
                    key,
                    caption,
                    format!("builtin.color_space_transform.input_color_space.{key}"),
                )
            })
            .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "input_gamma",
            "色彩空间转换",
            "输入伽马",
            "linear",
            [
                ("linear", "Linear"),
                ("srgb", "sRGB"),
                ("rec709", "Rec.709"),
                ("gamma_2_2", "Gamma 2.2"),
                ("gamma_2_4", "Gamma 2.4"),
                ("gamma_2_6", "Gamma 2.6"),
                ("custom", "自定义分段曲线"),
            ]
            .into_iter()
            .map(|(key, caption)| {
                ParameterEnumOption::new(
                    key,
                    caption,
                    format!("builtin.color_space_transform.input_gamma.{key}"),
                )
            })
            .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "output_color_space",
            "色彩空间转换",
            "输出色彩空间",
            "rec709",
            [
                ("rec709", "Rec.709"),
                ("srgb", "sRGB"),
                ("p3d65", "P3 D65"),
                ("p3dci", "P3 DCI"),
                ("rec2020", "Rec.2020"),
                ("aces_ap1", "ACES AP1"),
                ("aces_ap0", "ACES AP0"),
            ]
            .into_iter()
            .map(|(key, caption)| {
                ParameterEnumOption::new(
                    key,
                    caption,
                    format!("builtin.color_space_transform.output_color_space.{key}"),
                )
            })
            .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "output_gamma",
            "色彩空间转换",
            "输出伽马",
            "linear",
            [
                ("linear", "Linear"),
                ("srgb", "sRGB"),
                ("rec709", "Rec.709"),
                ("gamma_2_2", "Gamma 2.2"),
                ("gamma_2_4", "Gamma 2.4"),
                ("gamma_2_6", "Gamma 2.6"),
            ]
            .into_iter()
            .map(|(key, caption)| {
                ParameterEnumOption::new(
                    key,
                    caption,
                    format!("builtin.color_space_transform.output_gamma.{key}"),
                )
            })
            .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "tone_mapping_method",
            "色彩空间转换",
            "色调映射方式",
            "none",
            [
                ("none", "None"),
                ("reinhard", "Reinhard"),
                ("hable", "Hable"),
                ("aces", "ACES"),
            ]
            .into_iter()
            .map(|(key, caption)| {
                ParameterEnumOption::new(
                    key,
                    caption,
                    format!("builtin.color_space_transform.tone_mapping_method.{key}"),
                )
            })
            .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "gamut_mapping_method",
            "色彩空间转换",
            "色域映射方式",
            "none",
            [
                ("none", "None"),
                ("clip", "Clip"),
                ("desaturate", "Desaturate"),
            ]
            .into_iter()
            .map(|(key, caption)| {
                ParameterEnumOption::new(
                    key,
                    caption,
                    format!("builtin.color_space_transform.gamut_mapping_method.{key}"),
                )
            })
            .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "color_space_transform",
            "色彩空间转换",
            "色彩空间转换",
            PropertyValue::Float(1.0),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "swap",
            "色彩空间转换",
            "交换",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "tone_mapping",
            "色彩空间转换",
            "色调映射",
            PropertyValue::Float(1.0),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "use_custom_max_input",
            "色彩空间转换",
            "使用自定义最大输入",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "max_input_nits",
            "色彩空间转换",
            "最大输入（尼特）",
            PropertyValue::Float(100.0),
            Some(1.0),
            Some(10000.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "use_custom_max_output",
            "色彩空间转换",
            "使用自定义最大输出",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "max_output_nits",
            "色彩空间转换",
            "最大输出（尼特）",
            PropertyValue::Float(100.0),
            Some(1.0),
            Some(10000.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "adaptation",
            "色彩空间转换",
            "适配",
            PropertyValue::Float(9.0),
            Some(0.0),
            Some(100.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "saturation_rolloff_start",
            "色彩空间转换",
            "饱和度过渡开始（尼特）",
            PropertyValue::Float(100.0),
            Some(1.0),
            Some(10000.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "saturation_rolloff_limit",
            "色彩空间转换",
            "饱和度过渡限制（尼特）",
            PropertyValue::Float(10000.0),
            Some(1.0),
            Some(10000.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "gamut_mapping",
            "色彩空间转换",
            "色域映射",
            PropertyValue::Float(1.0),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "saturation_knee",
            "色彩空间转换",
            "饱和度拐点",
            PropertyValue::Float(0.9),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "saturation_max",
            "色彩空间转换",
            "饱和度最大值",
            PropertyValue::Float(1.0),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "advanced",
            "色彩空间转换",
            "高级",
            PropertyValue::Float(1.0),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "use_hdr_standard_conversions",
            "色彩空间转换",
            "使用 HDR 标准转换",
            PropertyValue::Float(1.0),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "use_hdr_diffuse_white",
            "色彩空间转换",
            "使用 HDR 203 尼特漫反射白",
            PropertyValue::Float(1.0),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "apply_forward_ootf",
            "色彩空间转换",
            "应用正向OOTF",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "apply_inverse_ootf",
            "色彩空间转换",
            "应用反向OOTF",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "use_white_point_adaptation",
            "色彩空间转换",
            "使用白点自适应",
            PropertyValue::Float(1.0),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        let [red, green, blue, white] = CUSTOM_INPUT_XY;
        let curve = PiecewiseTransfer::default();
        let xy = PRIMARY_RANGE;
        for (key, label, value, (min, max), step) in [
            ("custom_red_x", "红基色 x", red[0], xy, 0.0001),
            ("custom_red_y", "红基色 y", red[1], xy, 0.0001),
            ("custom_green_x", "绿基色 x", green[0], xy, 0.0001),
            ("custom_green_y", "绿基色 y", green[1], xy, 0.0001),
            ("custom_blue_x", "蓝基色 x", blue[0], xy, 0.0001),
            ("custom_blue_y", "蓝基色 y", blue[1], xy, 0.0001),
            ("custom_white_x", "白点 x", white[0], (0., 1.), 0.000001),
            ("custom_white_y", "白点 y", white[1], (0., 1.), 0.000001),
            (
                "custom_gamma",
                "曲线伽马",
                curve.gamma,
                PiecewiseTransfer::GAMMA,
                0.01,
            ),
            (
                "custom_slope",
                "线性斜率",
                curve.slope,
                PiecewiseTransfer::SLOPE,
                0.01,
            ),
            (
                "custom_limit",
                "线性段上限",
                curve.limit,
                PiecewiseTransfer::LIMIT,
                0.0000001,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                key,
                "自定义输入特性",
                label,
                PropertyValue::Float(value),
                Some(f64::from(min)),
                Some(f64::from(max)),
                Some(step),
            );
        }
    },
    factory: Factory::Frame(|effect_type| {
        let input_space_id = builtin_parameter_id(effect_type, "input_color_space");
        let input_gamma_id = builtin_parameter_id(effect_type, "input_gamma");
        let output_space_id = builtin_parameter_id(effect_type, "output_color_space");
        let output_gamma_id = builtin_parameter_id(effect_type, "output_gamma");
        let tone_method_id = builtin_parameter_id(effect_type, "tone_mapping_method");
        let gamut_method_id = builtin_parameter_id(effect_type, "gamut_mapping_method");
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
                    Some(_) => Err(invalid(format!(
                        "色彩空间转换的参数 {parameter} 必须是数值"
                    ))),
                    None => Ok(fallback),
                }
            }
            fn read_enum<T: Copy>(
                effect: &EffectNode,
                context: EffectEvalContext,
                invalid: &dyn Fn(String) -> EffectGraphBuildError,
                id: &ParameterId,
                name: &str,
                from_key: impl Fn(&str) -> Option<T>,
            ) -> Result<Option<T>, EffectGraphBuildError> {
                match effect.evaluate_parameter(id, context.time) {
                    Some(PropertyValue::Enum(key)) => match from_key(&key) {
                        Some(value) => Ok(Some(value)),
                        None => Err(invalid(format!(
                            "色彩空间转换的{name}没有对应的菜单项 {key}"
                        ))),
                    },
                    Some(_) => Err(invalid(format!("色彩空间转换的{name}必须是菜单项"))),
                    None => Ok(None),
                }
            }
            // A custom source is an explicit menu choice. Decode only the
            // selected component so an inactive edit cannot invalidate a preset.
            #[derive(Clone, Copy)]
            enum SourceSelection<T> {
                Preset(T),
                Custom,
            }
            impl<T> SourceSelection<T> {
                fn parse(key: &str, preset: fn(&str) -> Option<T>) -> Option<Self> {
                    if key == "custom" {
                        Some(Self::Custom)
                    } else {
                        preset(key).map(Self::Preset)
                    }
                }
            }
            use crate::color_space_transform::{
                PiecewiseTransfer, RgbPrimaries, RgbTransfer, CUSTOM_INPUT_XY,
            };
            let defaults = crate::ColorSpaceTransformParameters::default();
            let mut parameters = defaults;
            let field = |key, value| read(effect, context, &invalid, key, value);
            if let Some(value) = read_enum(
                effect,
                context,
                &invalid,
                &input_space_id,
                "输入色彩空间",
                |key| SourceSelection::parse(key, crate::ColorSpaceTransformSpace::from_key),
            )? {
                parameters.input_color_space = match value {
                    SourceSelection::Preset(preset) => preset.into(),
                    SourceSelection::Custom => {
                        let [red, green, blue, white] = CUSTOM_INPUT_XY;
                        RgbPrimaries::Custom(mondrian_core::RgbChromaticities::from_xy([
                            [
                                field("custom_red_x", red[0])?,
                                field("custom_red_y", red[1])?,
                            ],
                            [
                                field("custom_green_x", green[0])?,
                                field("custom_green_y", green[1])?,
                            ],
                            [
                                field("custom_blue_x", blue[0])?,
                                field("custom_blue_y", blue[1])?,
                            ],
                            [
                                field("custom_white_x", white[0])?,
                                field("custom_white_y", white[1])?,
                            ],
                        ]))
                    }
                };
            }
            if let Some(value) = read_enum(
                effect,
                context,
                &invalid,
                &input_gamma_id,
                "输入伽马",
                |key| SourceSelection::parse(key, crate::ColorSpaceTransformGamma::from_key),
            )? {
                parameters.input_gamma = match value {
                    SourceSelection::Preset(preset) => preset.into(),
                    SourceSelection::Custom => {
                        let curve = PiecewiseTransfer::default();
                        RgbTransfer::Custom(PiecewiseTransfer {
                            gamma: field("custom_gamma", curve.gamma)?,
                            slope: field("custom_slope", curve.slope)?,
                            limit: field("custom_limit", curve.limit)?,
                        })
                    }
                };
            }
            if let Some(value) = read_enum(
                effect,
                context,
                &invalid,
                &output_space_id,
                "输出色彩空间",
                crate::ColorSpaceTransformSpace::from_key,
            )? {
                parameters.output_color_space = value;
            }
            if let Some(value) = read_enum(
                effect,
                context,
                &invalid,
                &output_gamma_id,
                "输出伽马",
                crate::ColorSpaceTransformGamma::from_key,
            )? {
                parameters.output_gamma = value;
            }
            if let Some(value) = read_enum(
                effect,
                context,
                &invalid,
                &tone_method_id,
                "色调映射方式",
                crate::ColorSpaceTransformToneMapping::from_key,
            )? {
                parameters.tone_mapping_method = value;
            }
            if let Some(value) = read_enum(
                effect,
                context,
                &invalid,
                &gamut_method_id,
                "色域映射方式",
                crate::ColorSpaceTransformGamutMapping::from_key,
            )? {
                parameters.gamut_mapping_method = value;
            }
            for (parameter, fallback) in [
                ("color_space_transform", defaults.color_space_transform),
                ("swap", defaults.swap),
                ("tone_mapping", defaults.tone_mapping),
                ("use_custom_max_input", defaults.use_custom_max_input),
                ("max_input_nits", defaults.max_input_nits),
                ("use_custom_max_output", defaults.use_custom_max_output),
                ("max_output_nits", defaults.max_output_nits),
                ("adaptation", defaults.adaptation),
                (
                    "saturation_rolloff_start",
                    defaults.saturation_rolloff_start,
                ),
                (
                    "saturation_rolloff_limit",
                    defaults.saturation_rolloff_limit,
                ),
                ("gamut_mapping", defaults.gamut_mapping),
                ("saturation_knee", defaults.saturation_knee),
                ("saturation_max", defaults.saturation_max),
                ("advanced", defaults.advanced),
                (
                    "use_hdr_standard_conversions",
                    defaults.use_hdr_standard_conversions,
                ),
                ("use_hdr_diffuse_white", defaults.use_hdr_diffuse_white),
                ("apply_forward_ootf", defaults.apply_forward_ootf),
                ("apply_inverse_ootf", defaults.apply_inverse_ootf),
                (
                    "use_white_point_adaptation",
                    defaults.use_white_point_adaptation,
                ),
            ] {
                let value = read(effect, context, &invalid, parameter, fallback)?;
                match parameter {
                    "color_space_transform" => parameters.color_space_transform = value,
                    "swap" => parameters.swap = value,
                    "tone_mapping" => parameters.tone_mapping = value,
                    "use_custom_max_input" => parameters.use_custom_max_input = value,
                    "max_input_nits" => parameters.max_input_nits = value,
                    "use_custom_max_output" => parameters.use_custom_max_output = value,
                    "max_output_nits" => parameters.max_output_nits = value,
                    "adaptation" => parameters.adaptation = value,
                    "saturation_rolloff_start" => parameters.saturation_rolloff_start = value,
                    "saturation_rolloff_limit" => parameters.saturation_rolloff_limit = value,
                    "gamut_mapping" => parameters.gamut_mapping = value,
                    "saturation_knee" => parameters.saturation_knee = value,
                    "saturation_max" => parameters.saturation_max = value,
                    "advanced" => parameters.advanced = value,
                    "use_hdr_standard_conversions" => {
                        parameters.use_hdr_standard_conversions = value
                    }
                    "use_hdr_diffuse_white" => parameters.use_hdr_diffuse_white = value,
                    "apply_forward_ootf" => parameters.apply_forward_ootf = value,
                    "apply_inverse_ootf" => parameters.apply_inverse_ootf = value,
                    "use_white_point_adaptation" => parameters.use_white_point_adaptation = value,
                    _ => {}
                }
            }
            let grade = crate::ColorSpaceTransformGrade::new(parameters)
                .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::ColorSpaceTransform { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static ACES_TRANSFORM: Builtin = Builtin {
    define: |properties, effect_type| {
        // The fifteen authored values mirror the specified transform: the
        // master switch, the ACES release, the input and output transforms,
        // the exposure index, then the mid grey, gamut compression and tone
        // curve controls.
        define_builtin_property(
            properties,
            effect_type,
            "aces_transform",
            "ACES 转换",
            "ACES转换",
            PropertyValue::Float(crate::ACES_TRANSFORM_DEFAULT_TRANSFORM),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "aces_version",
            "ACES 转换",
            "ACES版本",
            crate::AcesVersion::DEFAULT.as_key(),
            crate::AcesVersion::ALL
                .into_iter()
                .map(|version| {
                    let caption = match version {
                        crate::AcesVersion::Aces10 => "ACES 1.0",
                        crate::AcesVersion::Aces11 => "ACES 1.1",
                        crate::AcesVersion::Aces20 => "ACES 2.0",
                    };
                    ParameterEnumOption::new(
                        version.as_key(),
                        caption,
                        format!("builtin.aces_transform.aces_version.{}", version.as_key()),
                    )
                })
                .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "input_transform",
            "ACES 转换",
            "输入转换",
            crate::AcesInputTransform::DEFAULT.as_key(),
            crate::AcesInputTransform::ALL
                .into_iter()
                .map(|transform| {
                    let caption = match transform {
                        crate::AcesInputTransform::None => "None",
                        crate::AcesInputTransform::Srgb => "sRGB",
                        crate::AcesInputTransform::Rec709 => "Rec.709",
                        crate::AcesInputTransform::Acescc => "ACEScc",
                        crate::AcesInputTransform::Acescct => "ACEScct",
                    };
                    ParameterEnumOption::new(
                        transform.as_key(),
                        caption,
                        format!(
                            "builtin.aces_transform.input_transform.{}",
                            transform.as_key()
                        ),
                    )
                })
                .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "exposure_index",
            "ACES 转换",
            "曝光系数",
            crate::AcesExposureIndex::DEFAULT.as_key(),
            crate::AcesExposureIndex::ALL
                .into_iter()
                .map(|index| {
                    ParameterEnumOption::new(
                        index.as_key(),
                        index.as_key(),
                        format!("builtin.aces_transform.exposure_index.{}", index.as_key()),
                    )
                })
                .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "output_transform",
            "ACES 转换",
            "输出转换",
            crate::AcesOutputTransform::DEFAULT.as_key(),
            crate::AcesOutputTransform::ALL
                .into_iter()
                .map(|transform| {
                    let caption = match transform {
                        crate::AcesOutputTransform::Rec709 => "Rec.709",
                        crate::AcesOutputTransform::Srgb => "sRGB",
                        crate::AcesOutputTransform::P3D65 => "P3 D65",
                        crate::AcesOutputTransform::Rec2020 => "Rec.2020",
                    };
                    ParameterEnumOption::new(
                        transform.as_key(),
                        caption,
                        format!(
                            "builtin.aces_transform.output_transform.{}",
                            transform.as_key()
                        ),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "output_mid_gray",
            "ACES 转换",
            "输出中灰",
            PropertyValue::Float(crate::ACES_TRANSFORM_DEFAULT_OUTPUT_MID_GRAY),
            Some(crate::ACES_TRANSFORM_MIN_MID_GRAY as f64),
            Some(crate::ACES_TRANSFORM_MAX_MID_GRAY as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "gamut_compress",
            "ACES 转换",
            "色域压缩",
            PropertyValue::Float(crate::ACES_TRANSFORM_DEFAULT_GAMUT_COMPRESS),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "gamut_compress_type",
            "ACES 转换",
            "色域压缩类型",
            crate::AcesGamutCompression::DEFAULT.as_key(),
            crate::AcesGamutCompression::ALL
                .into_iter()
                .map(|compression| {
                    let caption = match compression {
                        crate::AcesGamutCompression::None => "None",
                        crate::AcesGamutCompression::Aces => "ACES",
                        crate::AcesGamutCompression::Clip => "Clip",
                    };
                    ParameterEnumOption::new(
                        compression.as_key(),
                        caption,
                        format!(
                            "builtin.aces_transform.gamut_compress_type.{}",
                            compression.as_key()
                        ),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "cyan_limit",
            "ACES 转换",
            "青色极限",
            PropertyValue::Float(crate::ACES_TRANSFORM_DEFAULT_CYAN_LIMIT),
            Some(crate::ACES_TRANSFORM_MIN_LIMIT as f64),
            Some(crate::ACES_TRANSFORM_MAX_LIMIT as f64),
            Some(0.001),
        );
        define_builtin_property(
            properties,
            effect_type,
            "magenta_limit",
            "ACES 转换",
            "品色极限",
            PropertyValue::Float(crate::ACES_TRANSFORM_DEFAULT_MAGENTA_LIMIT),
            Some(crate::ACES_TRANSFORM_MIN_LIMIT as f64),
            Some(crate::ACES_TRANSFORM_MAX_LIMIT as f64),
            Some(0.001),
        );
        define_builtin_property(
            properties,
            effect_type,
            "yellow_limit",
            "ACES 转换",
            "黄色极限",
            PropertyValue::Float(crate::ACES_TRANSFORM_DEFAULT_YELLOW_LIMIT),
            Some(crate::ACES_TRANSFORM_MIN_LIMIT as f64),
            Some(crate::ACES_TRANSFORM_MAX_LIMIT as f64),
            Some(0.001),
        );
        define_builtin_property(
            properties,
            effect_type,
            "cyan_threshold",
            "ACES 转换",
            "青色阈值",
            PropertyValue::Float(crate::ACES_TRANSFORM_DEFAULT_CYAN_THRESHOLD),
            Some(crate::ACES_TRANSFORM_MIN_THRESHOLD as f64),
            Some(crate::ACES_TRANSFORM_MAX_THRESHOLD as f64),
            Some(0.001),
        );
        define_builtin_property(
            properties,
            effect_type,
            "magenta_threshold",
            "ACES 转换",
            "品色阈值",
            PropertyValue::Float(crate::ACES_TRANSFORM_DEFAULT_MAGENTA_THRESHOLD),
            Some(crate::ACES_TRANSFORM_MIN_THRESHOLD as f64),
            Some(crate::ACES_TRANSFORM_MAX_THRESHOLD as f64),
            Some(0.001),
        );
        define_builtin_property(
            properties,
            effect_type,
            "yellow_threshold",
            "ACES 转换",
            "黄色阈值",
            PropertyValue::Float(crate::ACES_TRANSFORM_DEFAULT_YELLOW_THRESHOLD),
            Some(crate::ACES_TRANSFORM_MIN_THRESHOLD as f64),
            Some(crate::ACES_TRANSFORM_MAX_THRESHOLD as f64),
            Some(0.001),
        );
        define_builtin_property(
            properties,
            effect_type,
            "rolloff",
            "ACES 转换",
            "滚降",
            PropertyValue::Float(crate::ACES_TRANSFORM_DEFAULT_ROLLOFF),
            Some(crate::ACES_TRANSFORM_MIN_ROLLOFF as f64),
            Some(crate::ACES_TRANSFORM_MAX_ROLLOFF as f64),
            Some(0.01),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let version_id = builtin_parameter_id(effect_type, "aces_version");
        let input_transform_id = builtin_parameter_id(effect_type, "input_transform");
        let exposure_index_id = builtin_parameter_id(effect_type, "exposure_index");
        let output_transform_id = builtin_parameter_id(effect_type, "output_transform");
        let gamut_compress_type_id = builtin_parameter_id(effect_type, "gamut_compress_type");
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
                    Some(_) => Err(invalid(format!("ACES 转换的参数 {parameter} 必须是数值"))),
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
                        None => Err(invalid(format!("ACES 转换的{name}没有对应的菜单项 {key}"))),
                    },
                    Some(_) => Err(invalid(format!("ACES 转换的{name}必须是菜单项"))),
                    None => Ok(None),
                }
            }
            let defaults = crate::AcesTransformParameters::default();
            let mut parameters = defaults;
            if let Some(value) = read_enum(
                effect,
                context,
                &invalid,
                &version_id,
                "ACES版本",
                crate::AcesVersion::from_key,
            )? {
                parameters.aces_version = value;
            }
            if let Some(value) = read_enum(
                effect,
                context,
                &invalid,
                &input_transform_id,
                "输入转换",
                crate::AcesInputTransform::from_key,
            )? {
                parameters.input_transform = value;
            }
            if let Some(value) = read_enum(
                effect,
                context,
                &invalid,
                &exposure_index_id,
                "曝光系数",
                crate::AcesExposureIndex::from_key,
            )? {
                parameters.exposure_index = value;
            }
            if let Some(value) = read_enum(
                effect,
                context,
                &invalid,
                &output_transform_id,
                "输出转换",
                crate::AcesOutputTransform::from_key,
            )? {
                parameters.output_transform = value;
            }
            if let Some(value) = read_enum(
                effect,
                context,
                &invalid,
                &gamut_compress_type_id,
                "色域压缩类型",
                crate::AcesGamutCompression::from_key,
            )? {
                parameters.gamut_compress_type = value;
            }
            for (parameter, fallback) in [
                ("aces_transform", defaults.aces_transform),
                ("output_mid_gray", defaults.output_mid_gray),
                ("gamut_compress", defaults.gamut_compress),
                ("cyan_limit", defaults.cyan_limit),
                ("magenta_limit", defaults.magenta_limit),
                ("yellow_limit", defaults.yellow_limit),
                ("cyan_threshold", defaults.cyan_threshold),
                ("magenta_threshold", defaults.magenta_threshold),
                ("yellow_threshold", defaults.yellow_threshold),
                ("rolloff", defaults.rolloff),
            ] {
                let value = read(effect, context, &invalid, parameter, fallback)?;
                match parameter {
                    "aces_transform" => parameters.aces_transform = value,
                    "output_mid_gray" => parameters.output_mid_gray = value,
                    "gamut_compress" => parameters.gamut_compress = value,
                    "cyan_limit" => parameters.cyan_limit = value,
                    "magenta_limit" => parameters.magenta_limit = value,
                    "yellow_limit" => parameters.yellow_limit = value,
                    "cyan_threshold" => parameters.cyan_threshold = value,
                    "magenta_threshold" => parameters.magenta_threshold = value,
                    "yellow_threshold" => parameters.yellow_threshold = value,
                    "rolloff" => parameters.rolloff = value,
                    _ => {}
                }
            }
            let grade = crate::AcesTransformGrade::new(parameters)
                .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::AcesTransform { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static OCIO_COLOR_SPACE_TRANSFORM: Builtin = Builtin {
    define: |properties, effect_type| {
        use crate::ocio_color_space_transform::{OcioTransformMode, CDL_ROWS};
        use mondrian_core::OcioSceneCdl;
        let group = "OCIO 色彩配置转换";
        define_builtin_enum_property(
            properties,
            effect_type,
            "mode",
            group,
            "变换模式",
            OcioTransformMode::Convert.key(),
            OcioTransformMode::ALL
                .into_iter()
                .map(|mode| {
                    let key = mode.key();
                    ParameterEnumOption::new(
                        key,
                        mode.caption(),
                        format!("builtin.ocio_color_space_transform.mode.{key}"),
                    )
                })
                .collect(),
        );
        for (parameter, label) in [
            ("input_color_space", "输入色彩空间"),
            ("output_color_space", "输出色彩空间"),
            ("display", "输入显示器"),
            ("view", "输入视图"),
            ("look", "外观"),
            ("file", "项目查找表"),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                group,
                label,
                PropertyValue::Text(String::new()),
                None,
                None,
                None,
            );
        }
        for (index, (parameter, label)) in CDL_ROWS.into_iter().enumerate() {
            let (min, max) = OcioSceneCdl::LIMITS[index];
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                group,
                label,
                PropertyValue::Float(OcioSceneCdl::IDENTITY[index]),
                Some(f64::from(min)),
                Some(f64::from(max)),
                Some(0.01),
            );
        }
    },
    factory: Factory::Prepared(|_| Arc::new(crate::ocio_color_space_transform::prepare)),
};

pub(super) static COLOR_PROFILE_CONVERTER: Builtin = Builtin {
    define: |properties, effect_type| {
        let group = "配置文件转换";
        for (profile, profile_label, linearize, linearize_label) in [
            (
                "input_profile",
                "输入配置文件",
                "linearize_input",
                "线性化输入配置文件",
            ),
            (
                "output_profile",
                "输出配置文件",
                "linearize_output",
                "线性化输出配置文件",
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                profile,
                group,
                profile_label,
                PropertyValue::Resource(ParameterResourceReference::Unbound),
                None,
                None,
                None,
            );
            define_builtin_property(
                properties,
                effect_type,
                linearize,
                group,
                linearize_label,
                PropertyValue::Bool(false),
                None,
                None,
                None,
            );
        }
        define_builtin_enum_property(
            properties,
            effect_type,
            "intent",
            group,
            "意图",
            "relative_colorimetric",
            [
                ("perceptual", "感知"),
                ("relative_colorimetric", "相对色度"),
                ("saturation", "饱和度"),
                ("absolute_colorimetric", "绝对色度"),
            ]
            .into_iter()
            .map(|(key, label)| {
                ParameterEnumOption::new(
                    key,
                    label,
                    format!("mondrian.effect.color_profile_converter.intent.{key}"),
                )
            })
            .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "black_point_compensation",
            group,
            "黑场补偿",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "scene_compensation",
            group,
            "场景参考配置文件补偿",
            "automatic",
            [
                ("automatic", "自动"),
                ("enabled", "开启"),
                ("disabled", "关闭"),
            ]
            .into_iter()
            .map(|(key, label)| {
                ParameterEnumOption::new(
                    key,
                    label,
                    format!("mondrian.effect.color_profile_converter.scene_compensation.{key}"),
                )
            })
            .collect(),
        );
    },
    factory: Factory::Prepared(|_| Arc::new(crate::color_profile_converter::prepare)),
};

pub(super) static GAMUT_MAPPING: Builtin = Builtin {
    define: |properties, effect_type| {
        // Four static menus and ten animated values. The seven original
        // gamma choices remain a frozen prefix of the extended menu.
        const GROUP: &str = "色域映射";
        let defaults = crate::GamutMappingParameters::documented_defaults();
        define_builtin_enum_property(
            properties,
            effect_type,
            "gamma",
            GROUP,
            "伽马",
            crate::GamutTransfer::DEFAULT.as_key(),
            crate::GamutTransfer::ALL
                .into_iter()
                .map(|gamma| {
                    let key = gamma.as_key();
                    ParameterEnumOption::new(
                        key,
                        gamma.caption(),
                        format!("builtin.gamut_mapping.gamma.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "tone_mapping_method",
            GROUP,
            "色调映射方式",
            crate::GamutMappingToneMapping::DEFAULT.as_key(),
            crate::GamutMappingToneMapping::ALL
                .into_iter()
                .map(|method| {
                    let key = method.as_key();
                    ParameterEnumOption::new(
                        key,
                        method.caption(),
                        format!("builtin.gamut_mapping.tone_mapping_method.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "max_input_luminance",
            GROUP,
            "最大输入亮度",
            PropertyValue::Float(defaults.max_input_luminance),
            Some(f64::from(crate::GAMUT_MAPPING_MIN_NITS)),
            Some(f64::from(crate::GAMUT_MAPPING_MAX_NITS)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "max_output_luminance",
            GROUP,
            "最大输出亮度",
            PropertyValue::Float(defaults.max_output_luminance),
            Some(f64::from(crate::GAMUT_MAPPING_MIN_NITS)),
            Some(f64::from(crate::GAMUT_MAPPING_MAX_NITS)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "average_input_luminance",
            GROUP,
            "平均输入亮度",
            PropertyValue::Float(defaults.average_input_luminance),
            Some(f64::from(crate::GAMUT_MAPPING_MIN_AVERAGE_INPUT_LUMINANCE)),
            Some(f64::from(crate::GAMUT_MAPPING_MAX_AVERAGE_INPUT_LUMINANCE)),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "dynamic_range",
            GROUP,
            "动态范围",
            crate::GamutMappingDynamicRange::DEFAULT.as_key(),
            crate::GamutMappingDynamicRange::ALL
                .into_iter()
                .map(|range| {
                    let key = range.as_key();
                    ParameterEnumOption::new(
                        key,
                        range.caption(),
                        format!("builtin.gamut_mapping.dynamic_range.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "saturation_rolloff_start",
            GROUP,
            "饱和度过渡开始（尼特）",
            PropertyValue::Float(defaults.saturation_rolloff_start),
            Some(f64::from(crate::GAMUT_MAPPING_MIN_NITS)),
            Some(f64::from(crate::GAMUT_MAPPING_MAX_NITS)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "saturation_rolloff_limit",
            GROUP,
            "饱和度过渡限制（尼特）",
            PropertyValue::Float(defaults.saturation_rolloff_limit),
            Some(f64::from(crate::GAMUT_MAPPING_MIN_NITS)),
            Some(f64::from(crate::GAMUT_MAPPING_MAX_NITS)),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "gamut_mapping_method",
            GROUP,
            "色域映射方式",
            crate::GamutMappingMethod::DEFAULT.as_key(),
            crate::GamutMappingMethod::ALL
                .into_iter()
                .map(|method| {
                    let key = method.as_key();
                    ParameterEnumOption::new(
                        key,
                        method.caption(),
                        format!("builtin.gamut_mapping.gamut_mapping_method.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "saturation_knee",
            GROUP,
            "饱和度拐点",
            PropertyValue::Float(defaults.saturation_knee),
            Some(f64::from(crate::GAMUT_MAPPING_MIN_NORMALIZED)),
            Some(f64::from(crate::GAMUT_MAPPING_MAX_NORMALIZED)),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "saturation_max",
            GROUP,
            "饱和度最大值",
            PropertyValue::Float(defaults.saturation_max),
            Some(f64::from(crate::GAMUT_MAPPING_MIN_NORMALIZED)),
            Some(f64::from(crate::GAMUT_MAPPING_MAX_NORMALIZED)),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "advanced",
            GROUP,
            "高级",
            PropertyValue::Float(defaults.advanced),
            Some(f64::from(crate::GAMUT_MAPPING_MIN_NORMALIZED)),
            Some(f64::from(crate::GAMUT_MAPPING_MAX_NORMALIZED)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "apply_forward_ootf",
            GROUP,
            "应用正向OOTF",
            PropertyValue::Float(defaults.apply_forward_ootf),
            Some(f64::from(crate::GAMUT_MAPPING_MIN_NORMALIZED)),
            Some(f64::from(crate::GAMUT_MAPPING_MAX_NORMALIZED)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "apply_inverse_ootf",
            GROUP,
            "应用反向OOTF",
            PropertyValue::Float(defaults.apply_inverse_ootf),
            Some(f64::from(crate::GAMUT_MAPPING_MIN_NORMALIZED)),
            Some(f64::from(crate::GAMUT_MAPPING_MAX_NORMALIZED)),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|_| {
        Arc::new(move |effect, context, graph| {
            let grade = crate::gamut_mapping_effect::gamut_mapping_grade_from_node(
                effect,
                context.time,
                context.working_color_space,
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            // CMT-07: the exact identity (Linear gamma, tone None, gamut None
            // and no effective OOTF) emits no op. Any other grade is one scalar
            // CPU point op; there is no fallback or legacy path.
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::GamutMapping { grade });
            }
            Ok(())
        })
    }),
};
