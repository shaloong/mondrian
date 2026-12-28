//! Property schemas and graph factories for color selection.

use super::*;

pub(super) static HUE_SATURATION_LIGHTNESS: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "hue",
            "HSL",
            "色相",
            PropertyValue::Float(0.0),
            Some(-180.0),
            Some(180.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "saturation",
            "HSL",
            "饱和度",
            PropertyValue::Float(1.0),
            Some(0.0),
            Some(2.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "lightness",
            "HSL",
            "明度",
            PropertyValue::Float(0.0),
            Some(-1.0),
            Some(1.0),
            Some(0.01),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let hue_id = builtin_parameter_id(effect_type, "hue");
        let saturation_id = builtin_parameter_id(effect_type, "saturation");
        let lightness_id = builtin_parameter_id(effect_type, "lightness");
        Arc::new(move |effect, context, graph| {
            let grade = crate::HslGrade::new(
                effect.evaluate_f32_parameter(&hue_id, context.time, 0.0),
                effect.evaluate_f32_parameter(&saturation_id, context.time, 1.0),
                effect.evaluate_f32_parameter(&lightness_id, context.time, 0.0),
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::HueSaturationLightness { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static HUE_SATURATION: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_enum_property(
            properties,
            effect_type,
            "band",
            "色相饱和度",
            "通道控制",
            "master",
            crate::HueBand::ALL
                .into_iter()
                .map(|band| {
                    ParameterEnumOption::new(
                        band.key(),
                        band.label(),
                        format!("builtin.hue_saturation.band.{}", band.key()),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "hue",
            "色相饱和度",
            "色相",
            PropertyValue::Float(0.0),
            Some(-180.0),
            Some(180.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "saturation",
            "色相饱和度",
            "饱和度",
            PropertyValue::Float(0.0),
            Some(-100.0),
            Some(100.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "lightness",
            "色相饱和度",
            "亮度",
            PropertyValue::Float(0.0),
            Some(-100.0),
            Some(100.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "colorize",
            "色相饱和度",
            "彩色化",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "tint_hue",
            "色相饱和度",
            "着色色相",
            PropertyValue::Float(0.0),
            Some(-180.0),
            Some(180.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "tint_saturation",
            "色相饱和度",
            "着色饱和度",
            PropertyValue::Float(25.0),
            Some(0.0),
            Some(100.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "tint_lightness",
            "色相饱和度",
            "着色亮度",
            PropertyValue::Float(0.0),
            Some(-100.0),
            Some(100.0),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let band_id = builtin_parameter_id(effect_type, "band");
        let hue_id = builtin_parameter_id(effect_type, "hue");
        let saturation_id = builtin_parameter_id(effect_type, "saturation");
        let lightness_id = builtin_parameter_id(effect_type, "lightness");
        let colorize_id = builtin_parameter_id(effect_type, "colorize");
        let tint_hue_id = builtin_parameter_id(effect_type, "tint_hue");
        let tint_saturation_id = builtin_parameter_id(effect_type, "tint_saturation");
        let tint_lightness_id = builtin_parameter_id(effect_type, "tint_lightness");
        Arc::new(move |effect, context, graph| {
            let band_key =
                effect.evaluate_enum_parameter(&band_id, context.time).ok_or_else(|| {
                    EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "hue/saturation band is not authored".to_owned(),
                    }
                })?;
            let band = crate::HueBand::from_key(&band_key).ok_or_else(|| {
                EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: format!("unknown hue/saturation band `{band_key}`"),
                }
            })?;
            let grade = crate::HueSaturationGrade::new(
                band,
                effect.evaluate_f32_parameter(&hue_id, context.time, 0.0),
                effect.evaluate_f32_parameter(&saturation_id, context.time, 0.0),
                effect.evaluate_f32_parameter(&lightness_id, context.time, 0.0),
                effect.evaluate_f32_parameter(&colorize_id, context.time, 0.0),
                effect.evaluate_f32_parameter(&tint_hue_id, context.time, 0.0),
                effect.evaluate_f32_parameter(&tint_saturation_id, context.time, 25.0),
                effect.evaluate_f32_parameter(&tint_lightness_id, context.time, 0.0),
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::HueSaturation { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static BLACK_AND_WHITE: Builtin = Builtin {
    define: |properties, effect_type| {
        for (parameter, label, default) in [
            ("red", "红色", 40.0),
            ("yellow", "黄色", 60.0),
            ("green", "绿色", 40.0),
            ("cyan", "青色", 60.0),
            ("blue", "蓝色", 20.0),
            ("magenta", "洋红", 80.0),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "黑白",
                label,
                PropertyValue::Float(default),
                Some(crate::BLACK_WHITE_WEIGHT_MIN as f64),
                Some(crate::BLACK_WHITE_WEIGHT_MAX as f64),
                Some(1.0),
            );
        }
        define_builtin_property(
            properties,
            effect_type,
            "tint_amount",
            "黑白",
            "淡色",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "tint_color",
            "黑白",
            "色调颜色",
            PropertyValue::Color(Color { r: 0.88, g: 0.83, b: 0.70, a: 1.0 }),
            None,
            None,
            None,
        );
    },
    factory: Factory::Frame(|effect_type| {
        let weights = [
            builtin_parameter_id(effect_type, "red"),
            builtin_parameter_id(effect_type, "yellow"),
            builtin_parameter_id(effect_type, "green"),
            builtin_parameter_id(effect_type, "cyan"),
            builtin_parameter_id(effect_type, "blue"),
            builtin_parameter_id(effect_type, "magenta"),
        ];
        let defaults = [40.0, 60.0, 40.0, 60.0, 20.0, 80.0];
        let tint_amount_id = builtin_parameter_id(effect_type, "tint_amount");
        let tint_color_id = builtin_parameter_id(effect_type, "tint_color");
        Arc::new(move |effect, context, graph| {
            let mut authored = [0.0; crate::BLACK_WHITE_HUE_STOPS];
            for (index, weight_id) in weights.iter().enumerate() {
                authored[index] =
                    effect.evaluate_f32_parameter(weight_id, context.time, defaults[index]);
            }
            let Some(PropertyValue::Color(color)) =
                effect.evaluate_parameter(&tint_color_id, context.time)
            else {
                return Err(EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: "black and white requires a tint color".to_owned(),
                });
            };
            let rgba = color.to_rgba();
            let grade = crate::BlackAndWhiteGrade::new(
                authored,
                effect.evaluate_f32_parameter(&tint_amount_id, context.time, 0.0),
                [rgba.r, rgba.g, rgba.b],
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            graph.append_unary(EffectRenderOp::BlackAndWhite { grade });
            Ok(())
        })
    }),
};

pub(super) static LEAVE_COLOR: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "amount",
            "保留颜色",
            "脱色量",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(100.0),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "colour",
            "保留颜色",
            "要保留的颜色",
            PropertyValue::Color(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "tolerance",
            "保留颜色",
            "容差",
            PropertyValue::Float(15.0),
            Some(0.0),
            Some(100.0),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "edge_softness",
            "保留颜色",
            "边缘柔和度",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(100.0),
            Some(0.1),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "match",
            "保留颜色",
            "匹配颜色",
            crate::LeaveColorMatch::Rgb.as_key(),
            crate::LeaveColorMatch::ALL
                .into_iter()
                .map(|criterion| {
                    ParameterEnumOption::new(
                        criterion.as_key(),
                        criterion.label(),
                        format!("mondrian.effect.leave_color.match.{}", criterion.as_key()),
                    )
                })
                .collect(),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let amount_id = builtin_parameter_id(effect_type, "amount");
        let colour_id = builtin_parameter_id(effect_type, "colour");
        let tolerance_id = builtin_parameter_id(effect_type, "tolerance");
        let softness_id = builtin_parameter_id(effect_type, "edge_softness");
        let match_id = builtin_parameter_id(effect_type, "match");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let match_mode = match effect.evaluate_parameter(&match_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::LeaveColorMatch::from_key(&key)
                    .ok_or_else(|| {
                        invalid(format!("leave color match {key} is not a declared option"))
                    })?,
                Some(_) => {
                    return Err(invalid(
                        "leave color match must be an enumeration".to_owned(),
                    ));
                }
                None => crate::LeaveColorMatch::Rgb,
            };
            let colour = match effect.evaluate_parameter(&colour_id, context.time) {
                Some(PropertyValue::Color(color)) => [color.r, color.g, color.b],
                Some(_) => {
                    return Err(invalid(
                        "leave color kept colour must be a colour".to_owned(),
                    ));
                }
                None => [1.0, 0.0, 0.0],
            };
            let grade = crate::LeaveColorGrade::new(
                effect.evaluate_f32_parameter(&amount_id, context.time, 0.0),
                colour,
                effect.evaluate_f32_parameter(&tolerance_id, context.time, 15.0),
                effect.evaluate_f32_parameter(&softness_id, context.time, 0.0),
                match_mode,
            )
            .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::LeaveColor { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static CHANGE_TO_COLOR: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "from",
            "定向改色",
            "自",
            PropertyValue::Color(Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "to",
            "定向改色",
            "至",
            PropertyValue::Color(Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }),
            None,
            None,
            None,
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "change",
            "定向改色",
            "更改",
            crate::ChangeToColorChange::Hue.as_key(),
            crate::ChangeToColorChange::ALL
                .into_iter()
                .map(|change| {
                    ParameterEnumOption::new(
                        change.as_key(),
                        change.label(),
                        format!("mondrian.effect.change_to_color.change.{}", change.as_key()),
                    )
                })
                .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "change_by",
            "定向改色",
            "更改方式",
            crate::ChangeToColorBy::Relative.as_key(),
            crate::ChangeToColorBy::ALL
                .into_iter()
                .map(|by| {
                    ParameterEnumOption::new(
                        by.as_key(),
                        by.label(),
                        format!("mondrian.effect.change_to_color.change_by.{}", by.as_key()),
                    )
                })
                .collect(),
        );
        for (parameter, name, default) in [
            ("hue", "色相", 0.1_f32),
            ("lightness", "亮度", 1.0),
            ("saturation", "饱和度", 1.0),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "定向改色",
                name,
                PropertyValue::Float(default),
                Some(f64::from(crate::CHANGE_TO_COLOR_MIN_AMOUNT)),
                Some(f64::from(crate::CHANGE_TO_COLOR_MAX_AMOUNT)),
                Some(0.01),
            );
        }
        for (parameter, name, default) in [
            ("softness", "柔和度", 0.5_f32),
            ("view_matte", "查看校正遮罩", 0.0),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "定向改色",
                name,
                PropertyValue::Float(default),
                Some(f64::from(crate::CHANGE_TO_COLOR_MIN_UNIT)),
                Some(f64::from(crate::CHANGE_TO_COLOR_MAX_UNIT)),
                Some(0.01),
            );
        }
    },
    factory: Factory::Frame(|effect_type| {
        let from_id = builtin_parameter_id(effect_type, "from");
        let to_id = builtin_parameter_id(effect_type, "to");
        let change_id = builtin_parameter_id(effect_type, "change");
        let by_id = builtin_parameter_id(effect_type, "change_by");
        let hue_id = builtin_parameter_id(effect_type, "hue");
        let lightness_id = builtin_parameter_id(effect_type, "lightness");
        let saturation_id = builtin_parameter_id(effect_type, "saturation");
        let softness_id = builtin_parameter_id(effect_type, "softness");
        let view_id = builtin_parameter_id(effect_type, "view_matte");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let from = match effect.evaluate_parameter(&from_id, context.time) {
                Some(PropertyValue::Color(color)) => [color.r, color.g, color.b],
                Some(_) => {
                    return Err(invalid(
                        "change to color source must be a colour".to_owned(),
                    ));
                }
                None => [1.0, 1.0, 1.0],
            };
            let to = match effect.evaluate_parameter(&to_id, context.time) {
                Some(PropertyValue::Color(color)) => [color.r, color.g, color.b],
                Some(_) => {
                    return Err(invalid(
                        "change to color target must be a colour".to_owned(),
                    ));
                }
                None => [1.0, 1.0, 1.0],
            };
            let change = match effect.evaluate_parameter(&change_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::ChangeToColorChange::from_key(&key)
                    .ok_or_else(|| {
                        invalid(format!(
                            "change to color change {key} is not a declared option"
                        ))
                    })?,
                Some(_) => {
                    return Err(invalid(
                        "change to color change must be an enumeration".to_owned(),
                    ));
                }
                None => crate::ChangeToColorChange::Hue,
            };
            let by = match effect.evaluate_parameter(&by_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::ChangeToColorBy::from_key(&key)
                    .ok_or_else(|| {
                        invalid(format!(
                            "change to color change by {key} is not a declared option"
                        ))
                    })?,
                Some(_) => {
                    return Err(invalid(
                        "change to color change by must be an enumeration".to_owned(),
                    ));
                }
                None => crate::ChangeToColorBy::Relative,
            };
            let grade = crate::ChangeToColorGrade::new(
                from,
                to,
                change,
                by,
                effect.evaluate_f32_parameter(&hue_id, context.time, 0.1),
                effect.evaluate_f32_parameter(&lightness_id, context.time, 1.0),
                effect.evaluate_f32_parameter(&saturation_id, context.time, 1.0),
                effect.evaluate_f32_parameter(&softness_id, context.time, 0.5),
                effect.evaluate_f32_parameter(&view_id, context.time, 0.0),
            )
            .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::ChangeToColor { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static SELECTIVE_COLOR: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_enum_property(
            properties,
            effect_type,
            "method",
            "可选颜色",
            "方法",
            crate::SelectiveColorMethod::Relative.as_key(),
            crate::SelectiveColorMethod::ALL
                .iter()
                .map(|method| {
                    let key = method.as_key();
                    ParameterEnumOption::new(
                        key,
                        method.label(),
                        format!("mondrian.effect.selective_color.method.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "colors",
            "可选颜色",
            "颜色",
            crate::SelectiveColorRange::Reds.as_key(),
            crate::SelectiveColorRange::ALL
                .iter()
                .map(|range| {
                    let key = range.as_key();
                    ParameterEnumOption::new(
                        key,
                        range.label(),
                        format!("mondrian.effect.selective_color.colors.{key}"),
                    )
                })
                .collect(),
        );
        let channels = [
            ("cyan", "青色"),
            ("magenta", "洋红色"),
            ("yellow", "黄色"),
            ("black", "黑色"),
        ];
        for (channel, label) in channels {
            define_builtin_property(
                properties,
                effect_type,
                &format!("trim_{channel}"),
                "可选颜色",
                label,
                PropertyValue::Float(0.0),
                Some(f64::from(crate::SELECTIVE_COLOR_SLIDER_MIN)),
                Some(f64::from(crate::SELECTIVE_COLOR_SLIDER_MAX)),
                Some(1.0),
            );
        }
        for range in crate::SelectiveColorRange::ALL {
            for (channel, channel_label) in channels {
                define_builtin_property(
                    properties,
                    effect_type,
                    &format!("{}_{channel}", range.as_key()),
                    "可选颜色",
                    &format!("{}·{channel_label}", range.label()),
                    PropertyValue::Float(0.0),
                    Some(f64::from(crate::SELECTIVE_COLOR_SLIDER_MIN)),
                    Some(f64::from(crate::SELECTIVE_COLOR_SLIDER_MAX)),
                    Some(1.0),
                );
            }
        }
    },
    factory: Factory::Frame(|effect_type| {
        let method_id = builtin_parameter_id(effect_type, "method");
        let colors_id = builtin_parameter_id(effect_type, "colors");
        let trim_ids = ["trim_cyan", "trim_magenta", "trim_yellow", "trim_black"]
            .map(|parameter| builtin_parameter_id(effect_type, parameter));
        let mut range_ids = Vec::with_capacity(
            crate::selective_color::RANGE_COUNT * crate::selective_color::CHANNEL_COUNT,
        );
        for range in crate::SelectiveColorRange::ALL {
            for channel in ["cyan", "magenta", "yellow", "black"] {
                range_ids.push(builtin_parameter_id(
                    effect_type,
                    &format!("{}_{channel}", range.as_key()),
                ));
            }
        }
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let method = match effect.evaluate_parameter(&method_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::SelectiveColorMethod::from_key(&key)
                    .ok_or_else(|| {
                        invalid(format!(
                            "selective color method {key} is not a declared option"
                        ))
                    })?,
                Some(_) => {
                    return Err(invalid(
                        "selective color method must be an enumeration".to_owned(),
                    ));
                }
                None => crate::SelectiveColorMethod::Relative,
            };
            let range = match effect.evaluate_parameter(&colors_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::SelectiveColorRange::from_key(&key)
                    .ok_or_else(|| {
                        invalid(format!(
                            "selective color colors {key} is not a declared option"
                        ))
                    })?,
                Some(_) => {
                    return Err(invalid(
                        "selective color colors must be an enumeration".to_owned(),
                    ));
                }
                None => crate::SelectiveColorRange::Reds,
            };
            let trim = trim_ids
                .each_ref()
                .map(|id| effect.evaluate_f32_parameter(id, context.time, 0.0));
            let mut deltas = [[0.0f32; crate::selective_color::CHANNEL_COUNT];
                crate::selective_color::RANGE_COUNT];
            for (index, id) in range_ids.iter().enumerate() {
                deltas[index / crate::selective_color::CHANNEL_COUNT]
                    [index % crate::selective_color::CHANNEL_COUNT] =
                    effect.evaluate_f32_parameter(id, context.time, 0.0);
            }
            let grade =
                crate::SelectiveColorGrade::new(method.as_menu(), range.as_menu(), trim, deltas)
                    .map_err(|error| invalid(error.to_string()))?;
            // All forty sliders at zero is the identity, so no node is
            // appended.
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::SelectiveColor { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static COLOR_COMPRESSOR: Builtin = Builtin {
    define: |properties, effect_type| {
        // COL-23: a new effect with one current schema and no legacy or
        // inert rows. Six Float workbook controls in workbook order under
        // the new 色彩压缩 group; all unitless, animatable, hard range
        // 0..=1, UI step 0.001, with a white target and all compressions
        // off (exact identity) by default. No enum options.
        const GROUP: &str = "色彩压缩";
        let defaults = crate::ColorCompressorParameters::default();
        for (parameter, label, default) in [
            ("target_red", "目标色彩 Red", defaults.target_red),
            ("target_green", "目标色彩 Green", defaults.target_green),
            ("target_blue", "目标色彩 Blue", defaults.target_blue),
            ("hue_compression", "压缩色相", defaults.hue_compression),
            (
                "saturation_compression",
                "压缩饱和度",
                defaults.saturation_compression,
            ),
            (
                "luminance_compression",
                "压缩亮度",
                defaults.luminance_compression,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                GROUP,
                label,
                PropertyValue::Float(default),
                Some(f64::from(crate::COLOR_COMPRESSOR_MIN_VALUE)),
                Some(f64::from(crate::COLOR_COMPRESSOR_MAX_VALUE)),
                Some(0.001),
            );
        }
    },
    factory: Factory::Frame(|_| {
        Arc::new(move |effect, context, graph| {
            let grade =
                crate::color_compressor::color_compressor_grade_from_node(effect, context.time)
                    .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: error.to_string(),
                    })?;
            // COL-23: the exact identity (all strengths zero, or an achromatic
            // target with only hue compression) emits no op. Any active grade
            // is one scalar CPU point op; there is no fallback or legacy path.
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::ColorCompressor { grade });
            }
            Ok(())
        })
    }),
};
