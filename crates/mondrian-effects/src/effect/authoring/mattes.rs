//! Property schemas and graph factories for mattes.

use super::*;

pub(super) static QUALIFIER: Builtin = Builtin {
    define: |properties, effect_type| {
        // KEY-14 Stage A/B: fresh nodes are the additive HSL Keyer v2 bag.
        // All 19 legacy keys are retained verbatim by identity for KEY-02
        // Color Range authoring and matte-preview; the 22 new keys follow
        // in workbook order. Old 19-key bags are frozen by
        // `legacy_qualifier_properties` and never reach this schema.
        define_builtin_enum_property(
            properties,
            effect_type,
            "mode",
            "Qualifier",
            "选择模式",
            "hsl",
            vec![
                ParameterEnumOption::new("hsl", "HSL", "mondrian.effect.qualifier.mode.hsl"),
                ParameterEnumOption::new(
                    "three_dimensional",
                    "3D",
                    "mondrian.effect.qualifier.mode.three_dimensional",
                ),
            ],
        );
        define_builtin_property(
            properties,
            effect_type,
            "samples",
            "Qualifier · 3D",
            "采样颜色",
            PropertyValue::QualifierSamples(
                mondrian_core::automation::QualifierSampleSet::green_screen(),
            ),
            None,
            None,
            None,
        );
        for (parameter, label, default, minimum, maximum, step) in [
            ("hue_center", "色相中心", 120.0, 0.0, 360.0, 1.0),
            ("hue_width", "色相宽度", 80.0, 0.0, 360.0, 1.0),
            ("hue_softness", "色相柔化", 20.0, 0.0, 180.0, 1.0),
            ("saturation_low", "饱和度低", 0.2, 0.0, 1.0, 0.01),
            ("saturation_high", "饱和度高", 1.0, 0.0, 1.0, 0.01),
            ("saturation_softness", "饱和度柔化", 0.1, 0.0, 1.0, 0.01),
            ("luminance_low", "亮度低", 0.0, 0.0, 1.0, 0.01),
            ("luminance_high", "亮度高", 1.0, 0.0, 1.0, 0.01),
            ("luminance_softness", "亮度柔化", 0.1, 0.0, 1.0, 0.01),
            ("three_d_tolerance", "3D 容差", 0.12, 0.0, 2.0, 0.01),
            ("three_d_softness", "3D 柔化", 0.08, 0.0, 2.0, 0.01),
            (
                "blur_radius",
                "模糊半径",
                0.0,
                0.0,
                f64::from(crate::qualifier_keyer::MAX_QUALIFIER_KEYER_BLUR_RADIUS),
                0.1,
            ),
            ("clean_black", "净化黑场", 0.0, 0.0, 0.49, 0.01),
            ("clean_white", "净化白场", 0.0, 0.0, 0.49, 0.01),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "Qualifier",
                label,
                PropertyValue::Float(default as f32),
                Some(minimum),
                Some(maximum),
                Some(step),
            );
        }
        define_builtin_property(
            properties,
            effect_type,
            "denoise_radius",
            "Qualifier · Matte",
            "降噪",
            PropertyValue::Int(0),
            Some(0.0),
            Some(crate::MAX_QUALIFIER_DENOISE_RADIUS as f64),
            Some(1.0),
        );
        for (parameter, label, default) in [
            ("invert", "反向", true),
            ("matte_preview", "Matte 预览", false),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "Qualifier · Matte",
                label,
                PropertyValue::Bool(default),
                None,
                None,
                None,
            );
        }

        // --- KEY-14 Stage-A/B workbook properties (workbook order) ---
        for (parameter, label) in [
            ("use_hue", "使用色相"),
            ("use_saturation", "使用饱和度"),
            ("use_luminance", "使用亮度"),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "HSL Keyer",
                label,
                PropertyValue::Bool(true),
                None,
                None,
                None,
            );
        }
        // Stage-B row 10: the pre-selection 3x3 box blend.
        define_builtin_property(
            properties,
            effect_type,
            "pre_filter",
            "HSL Keyer · Finesse",
            "选色前平滑",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        for (parameter, label, default, minimum, maximum, step) in [
            ("black_clip", "黑场裁切", 0.0, 0.0, 100.0, 1.0),
            ("white_clip", "白场裁切", 100.0, 0.0, 100.0, 1.0),
            ("in_out_ratio", "内/外比例", 0.0, -100.0, 100.0, 1.0),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "HSL Keyer · Finesse",
                label,
                PropertyValue::Float(default),
                Some(minimum),
                Some(maximum),
                Some(step),
            );
        }
        // Option captions are part of the stored 39/41-key schema. Keep their
        // frozen values here and localize the operation names in the catalogs.
        define_builtin_enum_property(
            properties,
            effect_type,
            "morph_operation",
            "HSL Keyer · Finesse",
            "形态学操作",
            "closing",
            vec![
                ParameterEnumOption::new(
                    "shrink",
                    "收缩",
                    "builtin.qualifier.morph_operation.shrink",
                ),
                ParameterEnumOption::new("grow", "扩展", "builtin.qualifier.morph_operation.grow"),
                ParameterEnumOption::new(
                    "opening",
                    "开放",
                    "builtin.qualifier.morph_operation.opening",
                ),
                ParameterEnumOption::new(
                    "closing",
                    "闭合",
                    "builtin.qualifier.morph_operation.closing",
                ),
            ],
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "morph_shape",
            "HSL Keyer · Finesse",
            "结构元素形状",
            "circle",
            vec![
                ParameterEnumOption::new("circle", "圆形", "builtin.qualifier.morph_shape.circle"),
                ParameterEnumOption::new("square", "方形", "builtin.qualifier.morph_shape.square"),
                ParameterEnumOption::new(
                    "diamond",
                    "菱形",
                    "builtin.qualifier.morph_shape.diamond",
                ),
            ],
        );
        define_builtin_property(
            properties,
            effect_type,
            "morph_radius",
            "HSL Keyer · Finesse",
            "形态学半径",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(f64::from(
                crate::qualifier_keyer::MAX_QUALIFIER_KEYER_MORPH_RADIUS,
            )),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "morph_iterations",
            "HSL Keyer · Finesse",
            "半径倍数",
            PropertyValue::Int(1),
            Some(1.0),
            Some(f64::from(
                crate::qualifier_keyer::MAX_QUALIFIER_KEYER_MORPH_ITERATIONS,
            )),
            Some(1.0),
        );
        for (parameter, label, default) in [
            ("shadow", "阴影", 1.0),
            ("midtone", "中间调", 1.0),
            ("highlight", "高光", 1.0),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "HSL Keyer · Finesse",
                label,
                PropertyValue::Float(default),
                Some(0.0),
                Some(2.0),
                Some(0.01),
            );
        }
        // Stage-B row 26: the post-tone joint-bilateral matte blend.
        define_builtin_property(
            properties,
            effect_type,
            "post_filter",
            "HSL Keyer · Finesse",
            "蒙版保边平滑",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "garbage_matte_shape",
            "HSL Keyer · Garbage Matte",
            "蒙版形状",
            "none",
            vec![
                ParameterEnumOption::new(
                    "none",
                    "无",
                    "builtin.qualifier.garbage_matte_shape.none",
                ),
                ParameterEnumOption::new(
                    "rectangle",
                    "矩形",
                    "builtin.qualifier.garbage_matte_shape.rectangle",
                ),
                ParameterEnumOption::new(
                    "ellipse",
                    "椭圆",
                    "builtin.qualifier.garbage_matte_shape.ellipse",
                ),
            ],
        );
        define_builtin_property(
            properties,
            effect_type,
            "garbage_matte_softness",
            "HSL Keyer · Garbage Matte",
            "边缘柔化",
            PropertyValue::Float(0.35),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "garbage_matte_invert",
            "HSL Keyer · Garbage Matte",
            "反向",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "garbage_matte_center",
            "HSL Keyer · Garbage Matte",
            "中心",
            PropertyValue::Vec2(glam::Vec2::new(0.5, 0.5)),
            Some(0.0),
            Some(1.0),
            None,
        );
        for (parameter, label, default) in [
            ("garbage_matte_width", "边框宽度", 0.75),
            ("garbage_matte_height", "边框高度", 0.75),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "HSL Keyer · Garbage Matte",
                label,
                PropertyValue::Float(default),
                Some(0.0),
                Some(2.0),
                Some(0.01),
            );
        }
        define_builtin_property(
            properties,
            effect_type,
            "garbage_matte_rotation",
            "HSL Keyer · Garbage Matte",
            "旋转",
            PropertyValue::Float(0.0),
            Some(-180.0),
            Some(180.0),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let mode_id = builtin_parameter_id(effect_type, "mode");
        let samples_id = builtin_parameter_id(effect_type, "samples");
        let hue_center_id = builtin_parameter_id(effect_type, "hue_center");
        let hue_width_id = builtin_parameter_id(effect_type, "hue_width");
        let hue_softness_id = builtin_parameter_id(effect_type, "hue_softness");
        let saturation_low_id = builtin_parameter_id(effect_type, "saturation_low");
        let saturation_high_id = builtin_parameter_id(effect_type, "saturation_high");
        let saturation_softness_id = builtin_parameter_id(effect_type, "saturation_softness");
        let luminance_low_id = builtin_parameter_id(effect_type, "luminance_low");
        let luminance_high_id = builtin_parameter_id(effect_type, "luminance_high");
        let luminance_softness_id = builtin_parameter_id(effect_type, "luminance_softness");
        let tolerance_id = builtin_parameter_id(effect_type, "three_d_tolerance");
        let three_d_softness_id = builtin_parameter_id(effect_type, "three_d_softness");
        let denoise_radius_id = builtin_parameter_id(effect_type, "denoise_radius");
        let blur_radius_id = builtin_parameter_id(effect_type, "blur_radius");
        let clean_black_id = builtin_parameter_id(effect_type, "clean_black");
        let clean_white_id = builtin_parameter_id(effect_type, "clean_white");
        let invert_id = builtin_parameter_id(effect_type, "invert");
        let matte_preview_id = builtin_parameter_id(effect_type, "matte_preview");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            if crate::qualifier_keyer::qualifier_keyer_dialect(effect).map_err(&invalid)?
                == crate::qualifier_keyer::QualifierKeyerDialect::HslKeyer
            {
                let prepared = crate::qualifier_keyer::qualifier_keyer_parameters(
                    effect,
                    context.time,
                    context.working_color_space,
                )
                .map_err(&invalid)?;
                let matte_preview = prepared.matte_preview();
                let source = graph.current_output();
                let matte = graph.append_unary_in_domain(
                    EffectRenderOp::QualifierKeyer { keyer: Arc::new(prepared) },
                    EffectColorDomainContract {
                        input: EffectColorDomain::SceneLinearRgb,
                        output: EffectColorDomain::AlphaMask,
                    },
                );
                // The fresh invert is folded into the matte before finesse,
                // so neither the preview nor the Mask may apply it again.
                let output = if matte_preview {
                    graph.append_unary_in_domain(
                        EffectRenderOp::MattePreview { invert: false },
                        EffectColorDomainContract {
                            input: EffectColorDomain::AlphaMask,
                            output: EffectColorDomain::SceneLinearRgb,
                        },
                    )
                } else {
                    graph.add_mask(source, matte, false, crate::MaskOp::Add)
                };
                graph.set_current_output(output);
                return Ok(());
            }
            let samples = effect
                .evaluate_qualifier_samples_parameter(&samples_id, context.time)
                .unwrap_or_else(mondrian_core::automation::QualifierSampleSet::green_screen);
            let mode = match effect.evaluate_enum_parameter(&mode_id, context.time).as_deref() {
                Some("three_dimensional") => crate::QualifierMode::ThreeDimensional,
                _ => crate::QualifierMode::Hsl,
            };
            let denoise_radius = match effect.evaluate_parameter(&denoise_radius_id, context.time) {
                Some(PropertyValue::Int(value)) => {
                    value.clamp(0, i64::from(crate::MAX_QUALIFIER_DENOISE_RADIUS)) as u32
                }
                _ => 0,
            };
            let prepared = crate::PreparedQualifier::new(
                crate::QualifierAuthoring {
                    mode,
                    hue_center_degrees: effect.evaluate_f32_parameter(
                        &hue_center_id,
                        context.time,
                        120.0,
                    ),
                    hue_width_degrees: effect.evaluate_f32_parameter(
                        &hue_width_id,
                        context.time,
                        80.0,
                    ),
                    hue_softness_degrees: effect.evaluate_f32_parameter(
                        &hue_softness_id,
                        context.time,
                        20.0,
                    ),
                    saturation_low: effect.evaluate_f32_parameter(
                        &saturation_low_id,
                        context.time,
                        0.2,
                    ),
                    saturation_high: effect.evaluate_f32_parameter(
                        &saturation_high_id,
                        context.time,
                        1.0,
                    ),
                    saturation_softness: effect.evaluate_f32_parameter(
                        &saturation_softness_id,
                        context.time,
                        0.1,
                    ),
                    luminance_low: effect.evaluate_f32_parameter(
                        &luminance_low_id,
                        context.time,
                        0.0,
                    ),
                    luminance_high: effect.evaluate_f32_parameter(
                        &luminance_high_id,
                        context.time,
                        1.0,
                    ),
                    luminance_softness: effect.evaluate_f32_parameter(
                        &luminance_softness_id,
                        context.time,
                        0.1,
                    ),
                    samples: (mode == crate::QualifierMode::ThreeDimensional).then_some(&samples),
                    three_d_tolerance: effect.evaluate_f32_parameter(
                        &tolerance_id,
                        context.time,
                        0.12,
                    ),
                    three_d_softness: effect.evaluate_f32_parameter(
                        &three_d_softness_id,
                        context.time,
                        0.08,
                    ),
                    denoise_radius,
                    blur_radius: effect.evaluate_f32_parameter(&blur_radius_id, context.time, 0.0),
                    clean_black: effect.evaluate_f32_parameter(&clean_black_id, context.time, 0.0),
                    clean_white: effect.evaluate_f32_parameter(&clean_white_id, context.time, 0.0),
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
            let matte_preview = matches!(
                effect.evaluate_parameter(&matte_preview_id, context.time),
                Some(PropertyValue::Bool(true))
            );
            let source = graph.current_output();
            let matte = graph.append_unary_in_domain(
                EffectRenderOp::Qualifier { qualifier: Arc::new(prepared) },
                EffectColorDomainContract {
                    input: EffectColorDomain::SceneLinearRgb,
                    output: EffectColorDomain::AlphaMask,
                },
            );
            let output = if matte_preview {
                graph.append_unary_in_domain(
                    EffectRenderOp::MattePreview { invert },
                    EffectColorDomainContract {
                        input: EffectColorDomain::AlphaMask,
                        output: EffectColorDomain::SceneLinearRgb,
                    },
                )
            } else {
                graph.add_mask(source, matte, invert, crate::MaskOp::Add)
            };
            graph.set_current_output(output);
            Ok(())
        })
    }),
};

pub(super) static KEYLIGHT: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "screen_color",
            "抠像",
            "屏幕色",
            PropertyValue::Color(Color {
                r: crate::KEYLIGHT_DEFAULT_SCREEN_COLOR[0],
                g: crate::KEYLIGHT_DEFAULT_SCREEN_COLOR[1],
                b: crate::KEYLIGHT_DEFAULT_SCREEN_COLOR[2],
                a: 1.0,
            }),
            None,
            None,
            None,
        );
        for (parameter, name, value, minimum, maximum, step) in [
            (
                "screen_gain",
                "屏幕增益",
                crate::KEYLIGHT_DEFAULT_SCREEN_GAIN,
                0.0,
                crate::KEYLIGHT_AUTHOR_MAX_SCREEN_GAIN as f64,
                0.01,
            ),
            (
                "screen_balance",
                "屏幕平衡",
                crate::KEYLIGHT_DEFAULT_SCREEN_BALANCE,
                0.0,
                1.0,
                0.01,
            ),
            (
                "despill",
                "去溢色",
                crate::KEYLIGHT_DEFAULT_DESPILL,
                0.0,
                crate::KEYLIGHT_AUTHOR_MAX_DESPILL as f64,
                0.01,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "抠像",
                name,
                PropertyValue::Float(value),
                Some(minimum),
                Some(maximum),
                Some(step),
            );
        }
        define_builtin_property(
            properties,
            effect_type,
            "despill_bias",
            "抠像",
            "去溢色偏差",
            PropertyValue::Color(Color {
                r: crate::KEYLIGHT_DEFAULT_DESPILL_BIAS[0],
                g: crate::KEYLIGHT_DEFAULT_DESPILL_BIAS[1],
                b: crate::KEYLIGHT_DEFAULT_DESPILL_BIAS[2],
                a: 1.0,
            }),
            None,
            None,
            None,
        );
        for (parameter, name, value, minimum, maximum, step) in [
            (
                "inner_matte",
                "内部遮罩",
                crate::KEYLIGHT_DEFAULT_INNER_MATTE,
                0.0,
                crate::KEYLIGHT_AUTHOR_MAX_MATTE_PERCENT as f64,
                0.1,
            ),
            (
                "outer_matte",
                "外部遮罩",
                crate::KEYLIGHT_DEFAULT_OUTER_MATTE,
                0.0,
                crate::KEYLIGHT_AUTHOR_MAX_MATTE_PERCENT as f64,
                0.1,
            ),
            (
                "preblur",
                "预模糊",
                crate::KEYLIGHT_DEFAULT_PREBLUR_PIXELS,
                0.0,
                crate::KEYLIGHT_AUTHOR_MAX_PREBLUR_PIXELS as f64,
                0.1,
            ),
            (
                "edge_shrink",
                "边缘收缩",
                crate::KEYLIGHT_DEFAULT_EDGE_SHRINK_PIXELS,
                0.0,
                crate::KEYLIGHT_AUTHOR_MAX_EDGE_SHRINK_PIXELS as f64,
                1.0,
            ),
            (
                "edge_feather",
                "边缘羽化",
                crate::KEYLIGHT_DEFAULT_EDGE_FEATHER_PIXELS,
                0.0,
                crate::KEYLIGHT_AUTHOR_MAX_EDGE_FEATHER_PIXELS as f64,
                0.1,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "抠像",
                name,
                PropertyValue::Float(value),
                Some(minimum),
                Some(maximum),
                Some(step),
            );
        }
        define_builtin_enum_property(
            properties,
            effect_type,
            "display",
            "抠像",
            "显示",
            crate::KeylightDisplay::Final.key(),
            vec![
                ParameterEnumOption::new("final", "最终", "mondrian.effect.keylight.display.final"),
                ParameterEnumOption::new("matte", "遮罩", "mondrian.effect.keylight.display.matte"),
                ParameterEnumOption::new(
                    "foreground",
                    "前景",
                    "mondrian.effect.keylight.display.foreground",
                ),
                ParameterEnumOption::new(
                    "background",
                    "背景",
                    "mondrian.effect.keylight.display.background",
                ),
            ],
        );
    },
    factory: Factory::Frame(|effect_type| {
        let screen_color_id = builtin_parameter_id(effect_type, "screen_color");
        let screen_gain_id = builtin_parameter_id(effect_type, "screen_gain");
        let screen_balance_id = builtin_parameter_id(effect_type, "screen_balance");
        let despill_id = builtin_parameter_id(effect_type, "despill");
        let despill_bias_id = builtin_parameter_id(effect_type, "despill_bias");
        let inner_matte_id = builtin_parameter_id(effect_type, "inner_matte");
        let outer_matte_id = builtin_parameter_id(effect_type, "outer_matte");
        let preblur_id = builtin_parameter_id(effect_type, "preblur");
        let edge_shrink_id = builtin_parameter_id(effect_type, "edge_shrink");
        let edge_feather_id = builtin_parameter_id(effect_type, "edge_feather");
        let display_id = builtin_parameter_id(effect_type, "display");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let colour = |parameter_id: &ParameterId,
                          name: &str,
                          fallback: [f32; 3]|
             -> Result<[f32; 3], EffectGraphBuildError> {
                match effect.evaluate_parameter(parameter_id, context.time) {
                    Some(PropertyValue::Color(colour)) => Ok([colour.r, colour.g, colour.b]),
                    Some(_) => Err(invalid(format!("keylight {name} must be a colour"))),
                    None => Ok(fallback),
                }
            };
            let display = match effect.evaluate_parameter(&display_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::KeylightDisplay::from_key(&key)
                    .ok_or_else(|| {
                        invalid(format!("keylight display {key} is not a declared option"))
                    })?,
                Some(_) => return Err(invalid("keylight display must be an enum".to_owned())),
                None => crate::KeylightDisplay::Final,
            };
            let grade = crate::KeylightGrade::new(
                colour(
                    &screen_color_id,
                    "screen colour",
                    crate::KEYLIGHT_DEFAULT_SCREEN_COLOR,
                )?,
                effect.evaluate_f32_parameter(
                    &screen_gain_id,
                    context.time,
                    crate::KEYLIGHT_DEFAULT_SCREEN_GAIN,
                ),
                effect.evaluate_f32_parameter(
                    &screen_balance_id,
                    context.time,
                    crate::KEYLIGHT_DEFAULT_SCREEN_BALANCE,
                ),
                effect.evaluate_f32_parameter(
                    &despill_id,
                    context.time,
                    crate::KEYLIGHT_DEFAULT_DESPILL,
                ),
                colour(
                    &despill_bias_id,
                    "despill bias",
                    crate::KEYLIGHT_DEFAULT_DESPILL_BIAS,
                )?,
                effect.evaluate_f32_parameter(
                    &inner_matte_id,
                    context.time,
                    crate::KEYLIGHT_DEFAULT_INNER_MATTE,
                ),
                effect.evaluate_f32_parameter(
                    &outer_matte_id,
                    context.time,
                    crate::KEYLIGHT_DEFAULT_OUTER_MATTE,
                ),
                effect.evaluate_f32_parameter(
                    &preblur_id,
                    context.time,
                    crate::KEYLIGHT_DEFAULT_PREBLUR_PIXELS,
                ),
                effect.evaluate_f32_parameter(
                    &edge_shrink_id,
                    context.time,
                    crate::KEYLIGHT_DEFAULT_EDGE_SHRINK_PIXELS,
                ),
                effect.evaluate_f32_parameter(
                    &edge_feather_id,
                    context.time,
                    crate::KEYLIGHT_DEFAULT_EDGE_FEATHER_PIXELS,
                ),
                display,
            )
            .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Keylight { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static MATTE_REFINE: Builtin = Builtin {
    define: |properties, effect_type| {
        for (parameter, name, value, minimum, maximum, step) in [
            (
                "edge_detail",
                "计算边缘细节",
                crate::MATTE_REFINE_DEFAULT_EDGE_DETAIL,
                0.0,
                crate::MATTE_REFINE_AUTHOR_MAX_EDGE_DETAIL as f64,
                0.01,
            ),
            (
                "other_edge_radius",
                "其他边缘半径",
                crate::MATTE_REFINE_DEFAULT_OTHER_EDGE_RADIUS_PIXELS,
                0.0,
                crate::MATTE_REFINE_AUTHOR_MAX_OTHER_EDGE_RADIUS_PIXELS as f64,
                1.0,
            ),
            (
                "view_edge_region",
                "查看边缘区域",
                crate::MATTE_REFINE_DEFAULT_VIEW_EDGE_REGION,
                0.0,
                crate::MATTE_REFINE_AUTHOR_MAX_VIEW as f64,
                0.01,
            ),
            (
                "smooth",
                "平滑",
                crate::MATTE_REFINE_DEFAULT_SMOOTH_PIXELS,
                0.0,
                crate::MATTE_REFINE_AUTHOR_MAX_SMOOTH_PIXELS as f64,
                0.1,
            ),
            (
                "feather",
                "羽化",
                crate::MATTE_REFINE_DEFAULT_FEATHER_PIXELS,
                0.0,
                crate::MATTE_REFINE_AUTHOR_MAX_FEATHER_PIXELS as f64,
                0.1,
            ),
            (
                "contrast",
                "对比度",
                crate::MATTE_REFINE_DEFAULT_CONTRAST,
                0.0,
                crate::MATTE_REFINE_AUTHOR_MAX_CONTRAST as f64,
                0.1,
            ),
            (
                "shift_edge",
                "移动边缘",
                crate::MATTE_REFINE_DEFAULT_SHIFT_EDGE_PIXELS,
                -(crate::MATTE_REFINE_AUTHOR_MAX_SHIFT_EDGE_PIXELS as f64),
                crate::MATTE_REFINE_AUTHOR_MAX_SHIFT_EDGE_PIXELS as f64,
                1.0,
            ),
            (
                "clean_amount",
                "数量",
                crate::MATTE_REFINE_DEFAULT_CLEAN_AMOUNT,
                0.0,
                crate::MATTE_REFINE_AUTHOR_MAX_CLEAN_AMOUNT as f64,
                0.1,
            ),
            (
                "expand_radius",
                "增大半径",
                crate::MATTE_REFINE_DEFAULT_EXPAND_RADIUS_PIXELS,
                0.0,
                crate::MATTE_REFINE_AUTHOR_MAX_EXPAND_RADIUS_PIXELS as f64,
                1.0,
            ),
            (
                "view_map",
                "查看地图",
                crate::MATTE_REFINE_DEFAULT_VIEW_MAP,
                0.0,
                crate::MATTE_REFINE_AUTHOR_MAX_VIEW as f64,
                0.01,
            ),
            (
                "tremor_reduction",
                "震颤减少",
                crate::MATTE_REFINE_DEFAULT_TREMOR_REDUCTION,
                1.0,
                crate::MATTE_REFINE_AUTHOR_MAX_TREMOR_REDUCTION as f64,
                1.0,
            ),
            (
                "tremor_amount",
                "减少震颤",
                crate::MATTE_REFINE_DEFAULT_TREMOR_AMOUNT,
                0.0,
                crate::MATTE_REFINE_AUTHOR_MAX_TREMOR_AMOUNT as f64,
                0.1,
            ),
            (
                "more_motion_blur",
                "更多运动模糊",
                crate::MATTE_REFINE_DEFAULT_MORE_MOTION_BLUR,
                0.0,
                crate::MATTE_REFINE_AUTHOR_MAX_MORE_MOTION_BLUR as f64,
                0.01,
            ),
            (
                "per_frame_samples",
                "每帧样本",
                crate::MATTE_REFINE_DEFAULT_PER_FRAME_SAMPLES,
                2.0,
                crate::MATTE_REFINE_AUTHOR_MAX_PER_FRAME_SAMPLES as f64,
                1.0,
            ),
            (
                "shutter_angle_degrees",
                "快门角度",
                crate::MATTE_REFINE_DEFAULT_SHUTTER_ANGLE_DEGREES,
                1.0,
                crate::MATTE_REFINE_AUTHOR_MAX_SHUTTER_ANGLE_DEGREES as f64,
                1.0,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "遮罩精修",
                name,
                PropertyValue::Float(value),
                Some(minimum),
                Some(maximum),
                Some(step),
            );
        }
        for (parameter, name, value) in [
            (
                "better_quality",
                "较高品质",
                crate::MATTE_REFINE_DEFAULT_BETTER_QUALITY,
            ),
            (
                "clean_edge_color",
                "净化边缘颜色",
                crate::MATTE_REFINE_DEFAULT_CLEAN_EDGE_COLOR,
            ),
            (
                "extend_smooth",
                "扩展平滑的地方",
                crate::MATTE_REFINE_DEFAULT_EXTEND_SMOOTH,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "遮罩精修",
                name,
                PropertyValue::Bool(value),
                None,
                None,
                None,
            );
        }
    },
    factory: Factory::Frame(|effect_type| {
        let edge_detail_id = builtin_parameter_id(effect_type, "edge_detail");
        let other_edge_radius_id = builtin_parameter_id(effect_type, "other_edge_radius");
        let view_edge_region_id = builtin_parameter_id(effect_type, "view_edge_region");
        let smooth_id = builtin_parameter_id(effect_type, "smooth");
        let feather_id = builtin_parameter_id(effect_type, "feather");
        let contrast_id = builtin_parameter_id(effect_type, "contrast");
        let shift_edge_id = builtin_parameter_id(effect_type, "shift_edge");
        let better_quality_id = builtin_parameter_id(effect_type, "better_quality");
        let clean_edge_color_id = builtin_parameter_id(effect_type, "clean_edge_color");
        let clean_amount_id = builtin_parameter_id(effect_type, "clean_amount");
        let extend_smooth_id = builtin_parameter_id(effect_type, "extend_smooth");
        let expand_radius_id = builtin_parameter_id(effect_type, "expand_radius");
        let view_map_id = builtin_parameter_id(effect_type, "view_map");
        let tremor_reduction_id = builtin_parameter_id(effect_type, "tremor_reduction");
        let tremor_amount_id = builtin_parameter_id(effect_type, "tremor_amount");
        let more_motion_blur_id = builtin_parameter_id(effect_type, "more_motion_blur");
        let per_frame_samples_id = builtin_parameter_id(effect_type, "per_frame_samples");
        let shutter_angle_degrees_id = builtin_parameter_id(effect_type, "shutter_angle_degrees");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let flag = |parameter_id: &ParameterId,
                        name: &str,
                        fallback: bool|
             -> Result<bool, EffectGraphBuildError> {
                match effect.evaluate_parameter(parameter_id, context.time) {
                    Some(PropertyValue::Bool(value)) => Ok(value),
                    Some(_) => Err(invalid(format!("matte refine {name} must be a boolean"))),
                    None => Ok(fallback),
                }
            };
            let numeric = |parameter_id: &ParameterId, fallback: f32| {
                effect.evaluate_f32_parameter(parameter_id, context.time, fallback)
            };
            let grade = crate::MatteRefineGrade::new(crate::MatteRefineParameters {
                edge_detail: numeric(&edge_detail_id, crate::MATTE_REFINE_DEFAULT_EDGE_DETAIL),
                other_edge_radius: numeric(
                    &other_edge_radius_id,
                    crate::MATTE_REFINE_DEFAULT_OTHER_EDGE_RADIUS_PIXELS,
                ),
                view_edge_region: numeric(
                    &view_edge_region_id,
                    crate::MATTE_REFINE_DEFAULT_VIEW_EDGE_REGION,
                ),
                smooth: numeric(&smooth_id, crate::MATTE_REFINE_DEFAULT_SMOOTH_PIXELS),
                feather: numeric(&feather_id, crate::MATTE_REFINE_DEFAULT_FEATHER_PIXELS),
                contrast: numeric(&contrast_id, crate::MATTE_REFINE_DEFAULT_CONTRAST),
                shift_edge: numeric(
                    &shift_edge_id,
                    crate::MATTE_REFINE_DEFAULT_SHIFT_EDGE_PIXELS,
                ),
                better_quality: flag(
                    &better_quality_id,
                    "better quality",
                    crate::MATTE_REFINE_DEFAULT_BETTER_QUALITY,
                )?,
                clean_edge_color: flag(
                    &clean_edge_color_id,
                    "clean edge colour",
                    crate::MATTE_REFINE_DEFAULT_CLEAN_EDGE_COLOR,
                )?,
                clean_amount: numeric(&clean_amount_id, crate::MATTE_REFINE_DEFAULT_CLEAN_AMOUNT),
                extend_smooth: flag(
                    &extend_smooth_id,
                    "extend smooth",
                    crate::MATTE_REFINE_DEFAULT_EXTEND_SMOOTH,
                )?,
                expand_radius: numeric(
                    &expand_radius_id,
                    crate::MATTE_REFINE_DEFAULT_EXPAND_RADIUS_PIXELS,
                ),
                view_map: numeric(&view_map_id, crate::MATTE_REFINE_DEFAULT_VIEW_MAP),
                tremor_reduction: numeric(
                    &tremor_reduction_id,
                    crate::MATTE_REFINE_DEFAULT_TREMOR_REDUCTION,
                ),
                tremor_amount: numeric(
                    &tremor_amount_id,
                    crate::MATTE_REFINE_DEFAULT_TREMOR_AMOUNT,
                ),
                more_motion_blur: numeric(
                    &more_motion_blur_id,
                    crate::MATTE_REFINE_DEFAULT_MORE_MOTION_BLUR,
                ),
                per_frame_samples: numeric(
                    &per_frame_samples_id,
                    crate::MATTE_REFINE_DEFAULT_PER_FRAME_SAMPLES,
                ),
                shutter_angle_degrees: numeric(
                    &shutter_angle_degrees_id,
                    crate::MATTE_REFINE_DEFAULT_SHUTTER_ANGLE_DEGREES,
                ),
            })
            .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::MatteRefine { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static CHOKER: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "choke",
            "阻塞收缩",
            "阻塞遮罩",
            PropertyValue::Float(crate::CHOKER_DEFAULT_CHOKE_PIXELS),
            Some(-f64::from(crate::CHOKER_AUTHOR_MAX_CHOKE_PIXELS)),
            Some(f64::from(crate::CHOKER_AUTHOR_MAX_CHOKE_PIXELS)),
            Some(0.1),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let choke_id = builtin_parameter_id(effect_type, "choke");
        Arc::new(move |effect, context, graph| {
            let choke = effect.evaluate_f32_parameter(
                &choke_id,
                context.time,
                crate::CHOKER_DEFAULT_CHOKE_PIXELS,
            );
            let Ok(grade) = crate::ChokerGrade::new(choke) else {
                return Err(EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: "choker choke is outside the authored -100..=100 pixel range"
                        .to_owned(),
                });
            };
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Choker { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static KEY_CLEANER: Builtin = Builtin {
    define: |properties, effect_type| {
        for (parameter, name, value, minimum, maximum, step) in [
            (
                "other_edge_radius",
                "其他边缘半径",
                crate::KEY_CLEANER_DEFAULT_EDGE_RADIUS_PIXELS,
                0.0_f64,
                f64::from(crate::KEY_CLEANER_AUTHOR_MAX_EDGE_RADIUS_PIXELS),
                1.0_f64,
            ),
            (
                "reduce_chatter",
                "减少震颤",
                crate::KEY_CLEANER_DEFAULT_REDUCE_CHATTER,
                0.0_f64,
                1.0_f64,
                0.01_f64,
            ),
            (
                "alpha_contrast",
                "Alpha 对比度",
                crate::KEY_CLEANER_DEFAULT_ALPHA_CONTRAST,
                0.0_f64,
                100.0_f64,
                0.1_f64,
            ),
            (
                "strength",
                "强度",
                crate::KEY_CLEANER_DEFAULT_STRENGTH,
                0.0_f64,
                100.0_f64,
                0.1_f64,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "键控清理",
                name,
                PropertyValue::Float(value),
                Some(minimum),
                Some(maximum),
                Some(step),
            );
        }
    },
    factory: Factory::Frame(|effect_type| {
        let edge_radius_id = builtin_parameter_id(effect_type, "other_edge_radius");
        let reduce_chatter_id = builtin_parameter_id(effect_type, "reduce_chatter");
        let alpha_contrast_id = builtin_parameter_id(effect_type, "alpha_contrast");
        let strength_id = builtin_parameter_id(effect_type, "strength");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let edge_radius = effect.evaluate_f32_parameter(
                &edge_radius_id,
                context.time,
                crate::KEY_CLEANER_DEFAULT_EDGE_RADIUS_PIXELS,
            );
            let reduce_chatter = effect.evaluate_f32_parameter(
                &reduce_chatter_id,
                context.time,
                crate::KEY_CLEANER_DEFAULT_REDUCE_CHATTER,
            );
            let alpha_contrast = effect.evaluate_f32_parameter(
                &alpha_contrast_id,
                context.time,
                crate::KEY_CLEANER_DEFAULT_ALPHA_CONTRAST,
            );
            let strength = effect.evaluate_f32_parameter(
                &strength_id,
                context.time,
                crate::KEY_CLEANER_DEFAULT_STRENGTH,
            );
            let grade =
                crate::KeyCleanerGrade::new(edge_radius, reduce_chatter, alpha_contrast, strength)
                    .map_err(|error| invalid(error.to_string()))?;
            // Zero strength, or a zero radius with no chatter and no
            // contrast, is the identity, so no node is appended.
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::KeyCleaner { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static SET_MATTE: Builtin = Builtin {
    define: |properties, effect_type| {
        let group = "通道";
        define_builtin_property(
            properties,
            effect_type,
            "matte_source",
            group,
            "从图层获取遮罩",
            PropertyValue::VisualSource(mondrian_core::VisualSourceReference::Unbound),
            None,
            None,
            None,
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "channel",
            group,
            "用于遮罩",
            "alpha",
            crate::SetMatteChannel::OPTIONS
                .iter()
                .map(|(key, label, _)| {
                    ParameterEnumOption::new(
                        *key,
                        *label,
                        format!("mondrian.effect.set_matte.channel.{key}"),
                    )
                })
                .collect(),
        );
        for (key, label, default) in [
            ("invert", "反转遮罩", false),
            ("stretch", "拉伸遮罩以适合", true),
            ("combine", "将遮罩与原始图像合成", true),
            ("premultiply", "预乘遮罩图层", true),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                key,
                group,
                label,
                PropertyValue::Bool(default),
                None,
                None,
                None,
            );
        }
    },
    factory: Factory::Frame(|effect_type| {
        let source = builtin_parameter_id(effect_type, "matte_source");
        let channel = builtin_parameter_id(effect_type, "channel");
        let invert = builtin_parameter_id(effect_type, "invert");
        let stretch = builtin_parameter_id(effect_type, "stretch");
        let combine = builtin_parameter_id(effect_type, "combine");
        let premultiply = builtin_parameter_id(effect_type, "premultiply");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let toggle = |id: &ParameterId| match effect.evaluate_parameter(id, context.time) {
                Some(PropertyValue::Bool(value)) => Ok(value),
                _ => Err(invalid(format!("invalid Set Matte toggle {id}"))),
            };
            let grade = crate::SetMatteGrade {
                channel: effect
                    .evaluate_enum_parameter(&channel, context.time)
                    .as_deref()
                    .and_then(crate::SetMatteChannel::from_key)
                    .ok_or_else(|| invalid("invalid Set Matte channel".to_owned()))?,
                invert: toggle(&invert)?,
                stretch: toggle(&stretch)?,
                combine: toggle(&combine)?,
                premultiply: toggle(&premultiply)?,
            };
            let op = EffectRenderOp::SetMatte { grade };
            match effect.evaluate_visual_source_parameter(&source) {
                Some(mondrian_core::VisualSourceReference::Unbound) => {
                    graph.append_unary(op);
                }
                Some(_) => {
                    let auxiliary = graph.append_visual_source_input(
                        effect,
                        &source,
                        crate::EffectValueFormat::new(
                            crate::EffectWorkingPrecision::Float32,
                            EffectColorDomain::SceneLinearRgb,
                            mondrian_core::ColorFrameAlpha::StraightCoverage,
                        ),
                        EffectColorDomainContract::SCENE_LINEAR,
                    )?;
                    let output = graph.add_auxiliary_effect(
                        graph.current_output(),
                        auxiliary,
                        op,
                        crate::AuxiliaryRole::Layer,
                        grade.sampling(),
                    );
                    graph.set_current_output(output);
                }
                None => return Err(invalid("invalid Set Matte source".to_owned())),
            }
            Ok(())
        })
    }),
};

pub(super) static CLEAN_PLATE: Builtin = Builtin {
    define: clean_plate::define_properties,
    factory: Factory::Frame(clean_plate::graph_builder),
};

#[cfg(test)]
mod data_matte_tests;

pub(super) static DEPTH_MATTE: Builtin = Builtin {
    define: |properties, kind| {
        for (key, label) in [("depth", "深度阈值"), ("feather", "深度羽化")] {
            define_builtin_property(
                properties,
                kind,
                key,
                "通道",
                label,
                PropertyValue::Float(0.),
                None,
                None,
                None,
            );
        }
        define_matte_switch(properties, kind, "invert", "反转遮罩");
    },
    factory: Factory::Frame(data_matte_builder),
};

pub(super) static ID_MATTE: Builtin = Builtin {
    define: |properties, kind| {
        define_builtin_enum_property(
            properties,
            kind,
            "channel",
            "通道",
            "ID 通道",
            "material",
            vec![
                ParameterEnumOption::new(
                    "object",
                    "对象 ID",
                    "mondrian.effect.id_matte.channel.object",
                ),
                ParameterEnumOption::new(
                    "material",
                    "材质 ID",
                    "mondrian.effect.id_matte.channel.material",
                ),
            ],
        );
        define_builtin_property(
            properties,
            kind,
            "id",
            "通道",
            "选取 ID",
            PropertyValue::Int(0),
            Some(0.),
            Some(32000.),
            Some(1.),
        );
        define_builtin_property(
            properties,
            kind,
            "feather",
            "通道",
            "羽化半径",
            PropertyValue::Float(0.),
            Some(0.),
            Some(32000.),
            Some(0.1),
        );
        define_matte_switch(properties, kind, "invert", "反转遮罩");
        define_matte_switch(properties, kind, "use_coverage", "使用覆盖率");
    },
    factory: Factory::Frame(data_matte_builder),
};

fn define_matte_switch(properties: &mut PropertyBag, kind: &EffectType, key: &str, label: &str) {
    define_builtin_property(
        properties,
        kind,
        key,
        "通道",
        label,
        PropertyValue::Bool(false),
        None,
        None,
        None,
    );
}

fn data_matte_builder(kind: &EffectType) -> EffectGraphBuilder {
    use crate::data_plane::{DataMatteGrade, PlaneKind};
    enum Selection {
        Depth(ParameterId),
        Id {
            channel: ParameterId,
            id: ParameterId,
            coverage: ParameterId,
        },
    }
    let key = |name| builtin_parameter_id(kind, name);
    let selection = match kind {
        EffectType::DepthMatte => Selection::Depth(key("depth")),
        EffectType::IdMatte => Selection::Id {
            channel: key("channel"),
            id: key("id"),
            coverage: key("use_coverage"),
        },
        _ => unreachable!("data matte factory registered for a different type"),
    };
    let invert = key("invert");
    let feather = key("feather");
    Arc::new(move |effect, context, graph| {
        let invalid = |reason| EffectGraphBuildError::InvalidAuthorState {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            reason,
        };
        let number = |key: &ParameterId| match effect.evaluate_parameter(key, context.time) {
            Some(PropertyValue::Float(value)) => Ok(value),
            _ => Err(invalid(format!("expected a float for {key}"))),
        };
        let toggle = |key: &ParameterId| match effect.evaluate_parameter(key, context.time) {
            Some(PropertyValue::Bool(value)) => Ok(value),
            _ => Err(invalid(format!("expected a toggle for {key}"))),
        };
        let feather = number(&feather)?;
        let invert = toggle(&invert)?;
        let grade = match &selection {
            Selection::Depth(depth) => DataMatteGrade::depth(number(depth)?, feather, invert),
            Selection::Id { channel, id, coverage } => {
                let coverage = toggle(coverage)?;
                let plane = match effect.evaluate_enum_parameter(channel, context.time).as_deref() {
                    Some("object") => PlaneKind::ObjectId { coverage },
                    Some("material") => PlaneKind::MaterialId { coverage },
                    _ => {
                        return Err(invalid(format!(
                            "expected an object or material channel for {channel}"
                        )))
                    }
                };
                let Some(PropertyValue::Int(selected)) =
                    effect.evaluate_parameter(id, context.time)
                else {
                    return Err(invalid(format!("expected an integer for {id}")));
                };
                let selected =
                    u32::try_from(selected).map_err(|_| invalid(format!("invalid ID for {id}")))?;
                DataMatteGrade::id(plane, selected, feather, invert)
            }
        }
        .map_err(|error| invalid(error.to_string()))?;
        graph.append_data_matte(grade)
    })
}

#[cfg(test)]
mod field_depth_tests;

pub(super) static FIELD_DEPTH: Builtin = Builtin {
    define: |properties, kind| {
        for (key, label, default, high) in [
            ("focal_plane", "焦平面", 0., None),
            ("max_radius", "最大半径", 0., Some(1000.)),
            ("focal_plane_thickness", "焦平面厚度", 0., Some(10000.)),
            ("focal_bias", "焦点偏移", 50., Some(100.)),
        ] {
            define_builtin_property(
                properties,
                kind,
                key,
                "模糊",
                label,
                PropertyValue::Float(default),
                high.map(|_| 0.),
                high,
                Some(0.1),
            );
        }
    },
    factory: Factory::Frame(|kind| {
        let [focus, radius, thickness, bias] = [
            "focal_plane",
            "max_radius",
            "focal_plane_thickness",
            "focal_bias",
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
                _ => Err(invalid(format!("expected a numeric value for {key}"))),
            };
            let grade = crate::field_depth::FieldDepthGrade::new(
                number(&focus)?,
                number(&radius)?,
                number(&thickness)?,
                number(&bias)?,
            )
            .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_field_depth(grade)?;
            }
            Ok(())
        })
    }),
};
