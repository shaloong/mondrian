//! Property schemas and graph factories for generators.

use super::*;

pub(super) static RAMP: Builtin =
    Builtin {
        define: |properties, effect_type| {
            for (parameter, name, value) in [
                ("start", "渐变起点", [128.0f32, 0.0]),
                ("end", "渐变终点", [128.0, 256.0]),
            ] {
                define_builtin_property(
                    properties,
                    effect_type,
                    parameter,
                    "渐变",
                    name,
                    PropertyValue::Vec2(glam::Vec2::new(value[0], value[1])),
                    Some(-(crate::RAMP_MAX_CENTRE_PIXELS as f64)),
                    Some(crate::RAMP_MAX_CENTRE_PIXELS as f64),
                    Some(1.0),
                );
            }
            for (parameter, name, value) in [
                ("start_color", "起始颜色", [0.0f32, 0.0, 0.0]),
                ("end_color", "结束颜色", [1.0, 1.0, 1.0]),
            ] {
                define_builtin_property(
                    properties,
                    effect_type,
                    parameter,
                    "渐变",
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
                "shape",
                "渐变",
                "渐变形状",
                "linear",
                vec![
                    ParameterEnumOption::new("linear", "线性", "mondrian.effect.ramp.shape.linear"),
                    ParameterEnumOption::new("radial", "径向", "mondrian.effect.ramp.shape.radial"),
                ],
            );
            define_builtin_property(
                properties,
                effect_type,
                "scatter",
                "渐变",
                "渐变散射",
                PropertyValue::Float(0.0),
                Some(0.0),
                Some(crate::RAMP_MAX_SCATTER as f64),
                Some(1.0),
            );
            define_builtin_property(
                properties,
                effect_type,
                "blend_with_original",
                "渐变",
                "与原始图像混合",
                PropertyValue::Float(0.0),
                Some(0.0),
                Some(crate::RAMP_MAX_BLEND as f64),
                Some(0.01),
            );
        },
        factory: Factory::Frame(|effect_type| {
            let start_id = builtin_parameter_id(effect_type, "start");
            let start_color_id = builtin_parameter_id(effect_type, "start_color");
            let end_id = builtin_parameter_id(effect_type, "end");
            let end_color_id = builtin_parameter_id(effect_type, "end_color");
            let shape_id = builtin_parameter_id(effect_type, "shape");
            let scatter_id = builtin_parameter_id(effect_type, "scatter");
            let blend_id = builtin_parameter_id(effect_type, "blend_with_original");
            Arc::new(move |effect, context, graph| {
                let point = |parameter_id: &ParameterId,
                             name: &str,
                             fallback: [f32; 2]|
                 -> Result<[f32; 2], EffectGraphBuildError> {
                    match effect.evaluate_parameter(parameter_id, context.time) {
                        Some(PropertyValue::Vec2(point)) => Ok([point.x, point.y]),
                        Some(PropertyValue::DoubleVec2(point)) => {
                            Ok([point[0] as f32, point[1] as f32])
                        }
                        Some(_) => Err(EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: format!("ramp {name} must be a point"),
                        }),
                        None => Ok(fallback),
                    }
                };
                let colour = |parameter_id: &ParameterId,
                              name: &str,
                              fallback: [f32; 3]|
                 -> Result<[f32; 3], EffectGraphBuildError> {
                    match effect.evaluate_parameter(parameter_id, context.time) {
                        Some(PropertyValue::Color(color)) => Ok([color.r, color.g, color.b]),
                        Some(_) => Err(EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: format!("ramp {name} must be a colour"),
                        }),
                        None => Ok(fallback),
                    }
                };
                let shape =
                    match effect.evaluate_parameter(&shape_id, context.time) {
                        Some(PropertyValue::Enum(key)) => crate::RampShape::from_key(&key)
                            .ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
                                effect_key: effect.effect_type.key(),
                                effect_id: effect.id,
                                reason: format!("ramp shape {key} is not a declared option"),
                            })?,
                        Some(_) => {
                            return Err(EffectGraphBuildError::InvalidAuthorState {
                                effect_key: effect.effect_type.key(),
                                effect_id: effect.id,
                                reason: "ramp shape must be an enum option".to_string(),
                            })
                        }
                        None => crate::RampShape::Linear,
                    };
                let grade = crate::RampGrade::new(
                    point(&start_id, "start", [128.0, 0.0])?,
                    colour(&start_color_id, "start colour", [0.0, 0.0, 0.0])?,
                    point(&end_id, "end", [128.0, 256.0])?,
                    colour(&end_color_id, "end colour", [1.0, 1.0, 1.0])?,
                    shape,
                    effect.evaluate_f32_parameter(&scatter_id, context.time, 0.0),
                    effect.evaluate_f32_parameter(&blend_id, context.time, 0.0),
                )
                .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: error.to_string(),
                })?;
                if !grade.is_identity() {
                    graph.append_unary(EffectRenderOp::Ramp { grade });
                }
                Ok(())
            })
        }),
    };

pub(super) static FRACTAL_NOISE: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_enum_property(
            properties,
            effect_type,
            "fractal_type",
            "分形噪波",
            "分形类型",
            crate::FractalType::Basic.as_key(),
            vec![
                ParameterEnumOption::new(
                    "basic",
                    "基本",
                    "mondrian.effect.fractal_noise.fractal_type.basic",
                ),
                ParameterEnumOption::new(
                    "turbulent_smooth",
                    "湍流较平滑",
                    "mondrian.effect.fractal_noise.fractal_type.turbulent_smooth",
                ),
                ParameterEnumOption::new(
                    "turbulent_sharp",
                    "湍流锐利",
                    "mondrian.effect.fractal_noise.fractal_type.turbulent_sharp",
                ),
                ParameterEnumOption::new(
                    "turbulent_basic",
                    "湍流基本",
                    "mondrian.effect.fractal_noise.fractal_type.turbulent_basic",
                ),
                ParameterEnumOption::new(
                    "max",
                    "最大值",
                    "mondrian.effect.fractal_noise.fractal_type.max",
                ),
                ParameterEnumOption::new(
                    "swirly",
                    "旋转",
                    "mondrian.effect.fractal_noise.fractal_type.swirly",
                ),
                ParameterEnumOption::new(
                    "rock",
                    "岩石",
                    "mondrian.effect.fractal_noise.fractal_type.rock",
                ),
                ParameterEnumOption::new(
                    "threads",
                    "线条",
                    "mondrian.effect.fractal_noise.fractal_type.threads",
                ),
                ParameterEnumOption::new(
                    "multiply",
                    "相乘",
                    "mondrian.effect.fractal_noise.fractal_type.multiply",
                ),
            ],
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "noise_type",
            "分形噪波",
            "噪波类型",
            crate::FractalNoiseType::SoftLinear.as_key(),
            vec![
                ParameterEnumOption::new(
                    "soft_linear",
                    "较平滑",
                    "mondrian.effect.fractal_noise.noise_type.soft_linear",
                ),
                ParameterEnumOption::new(
                    "linear",
                    "线性",
                    "mondrian.effect.fractal_noise.noise_type.linear",
                ),
                ParameterEnumOption::new(
                    "spline",
                    "样条",
                    "mondrian.effect.fractal_noise.noise_type.spline",
                ),
            ],
        );
        define_builtin_property(
            properties,
            effect_type,
            "invert",
            "分形噪波",
            "反转",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        for (parameter, name, value, minimum, maximum, step) in [
            ("contrast", "对比度", 100.0, 0.0, 400.0, 1.0),
            ("brightness", "亮度", 0.0, -100.0, 100.0, 1.0),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "分形噪波",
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
            "overflow",
            "分形噪波",
            "溢出",
            crate::FractalOverflow::Clip.as_key(),
            vec![
                ParameterEnumOption::new(
                    "clip",
                    "裁剪",
                    "mondrian.effect.fractal_noise.overflow.clip",
                ),
                ParameterEnumOption::new(
                    "soft_clamp",
                    "柔和限幅",
                    "mondrian.effect.fractal_noise.overflow.soft_clamp",
                ),
                ParameterEnumOption::new(
                    "wrap",
                    "环绕",
                    "mondrian.effect.fractal_noise.overflow.wrap",
                ),
            ],
        );
        define_builtin_property(
            properties,
            effect_type,
            "rotation",
            "分形噪波",
            "旋转",
            PropertyValue::Float(0.0),
            Some(-(crate::FRACTAL_MAX_ROTATION_DEGREES as f64)),
            Some(crate::FRACTAL_MAX_ROTATION_DEGREES as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "uniform_scale",
            "分形噪波",
            "等比缩放",
            PropertyValue::Bool(true),
            None,
            None,
            None,
        );
        for (parameter, name, value, minimum, maximum, step) in [
            ("scale", "缩放", 100.0, 1.0, 1_000.0, 1.0),
            ("scale_width", "缩放宽度", 100.0, 1.0, 1_000.0, 1.0),
            ("scale_height", "缩放高度", 100.0, 1.0, 1_000.0, 1.0),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "分形噪波",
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
            "offset_turbulence",
            "分形噪波",
            "湍流偏移",
            PropertyValue::Vec2(glam::Vec2::new(0.0, 0.0)),
            Some(-(crate::FRACTAL_MAX_OFFSET_PIXELS as f64)),
            Some(crate::FRACTAL_MAX_OFFSET_PIXELS as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "perspective_offset",
            "分形噪波",
            "透视偏移",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "complexity",
            "分形噪波",
            "复杂度",
            PropertyValue::Int(6),
            Some(crate::FRACTAL_MIN_COMPLEXITY as f64),
            Some(crate::FRACTAL_MAX_COMPLEXITY as f64),
            Some(1.0),
        );
        for (parameter, name, value, minimum, maximum, step) in [
            ("sub_influence", "次级影响", 50.0, 0.0, 100.0, 1.0),
            ("sub_scale", "次级缩放", 50.0, 0.0, 1_000.0, 1.0),
            ("sub_rotation", "次级旋转", 0.0, -360_000.0, 360_000.0, 0.1),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "分形噪波",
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
            "sub_offset",
            "分形噪波",
            "次级偏移",
            PropertyValue::Vec2(glam::Vec2::new(0.0, 0.0)),
            Some(-(crate::FRACTAL_MAX_OFFSET_PIXELS as f64)),
            Some(crate::FRACTAL_MAX_OFFSET_PIXELS as f64),
            Some(1.0),
        );
        for (parameter, name, value, minimum, maximum, step) in [
            ("centre_auxiliary", "中心辅助", 0.0, -5.0, 5.0, 0.01),
            ("evolution", "演化", 0.0, -360_000.0, 360_000.0, 0.01),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "分形噪波",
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
            "cycle_evolution",
            "分形噪波",
            "循环演化",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "cycle",
            "分形噪波",
            "循环",
            PropertyValue::Int(1),
            Some(crate::FRACTAL_MIN_CYCLE as f64),
            Some(crate::FRACTAL_MAX_CYCLE as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "random_seed",
            "分形噪波",
            "随机种子",
            PropertyValue::Int(0),
            Some(0.0),
            Some(crate::FRACTAL_MAX_RANDOM_SEED as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "opacity",
            "分形噪波",
            "不透明度",
            PropertyValue::Float(100.0),
            Some(crate::FRACTAL_MIN_OPACITY as f64),
            Some(crate::FRACTAL_MAX_OPACITY as f64),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "blend_mode",
            "分形噪波",
            "混合模式",
            crate::fractal_noise::blend_mode_key(mondrian_core::BlendMode::Normal),
            mondrian_core::display_labels::blend_mode_options()
                .iter()
                .filter_map(|option| {
                    let mode = option.mode?;
                    let key = crate::fractal_noise::blend_mode_key(mode);
                    Some(ParameterEnumOption::new(
                        key,
                        option.label,
                        format!("mondrian.effect.fractal_noise.blend_mode.{key}"),
                    ))
                })
                .collect(),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let fractal_type_id = builtin_parameter_id(effect_type, "fractal_type");
        let noise_type_id = builtin_parameter_id(effect_type, "noise_type");
        let invert_id = builtin_parameter_id(effect_type, "invert");
        let contrast_id = builtin_parameter_id(effect_type, "contrast");
        let brightness_id = builtin_parameter_id(effect_type, "brightness");
        let overflow_id = builtin_parameter_id(effect_type, "overflow");
        let rotation_id = builtin_parameter_id(effect_type, "rotation");
        let uniform_scale_id = builtin_parameter_id(effect_type, "uniform_scale");
        let scale_id = builtin_parameter_id(effect_type, "scale");
        let scale_width_id = builtin_parameter_id(effect_type, "scale_width");
        let scale_height_id = builtin_parameter_id(effect_type, "scale_height");
        let offset_turbulence_id = builtin_parameter_id(effect_type, "offset_turbulence");
        let perspective_offset_id = builtin_parameter_id(effect_type, "perspective_offset");
        let complexity_id = builtin_parameter_id(effect_type, "complexity");
        let sub_influence_id = builtin_parameter_id(effect_type, "sub_influence");
        let sub_scale_id = builtin_parameter_id(effect_type, "sub_scale");
        let sub_rotation_id = builtin_parameter_id(effect_type, "sub_rotation");
        let sub_offset_id = builtin_parameter_id(effect_type, "sub_offset");
        let centre_auxiliary_id = builtin_parameter_id(effect_type, "centre_auxiliary");
        let evolution_id = builtin_parameter_id(effect_type, "evolution");
        let cycle_evolution_id = builtin_parameter_id(effect_type, "cycle_evolution");
        let cycle_id = builtin_parameter_id(effect_type, "cycle");
        let random_seed_id = builtin_parameter_id(effect_type, "random_seed");
        let opacity_id = builtin_parameter_id(effect_type, "opacity");
        let blend_mode_id = builtin_parameter_id(effect_type, "blend_mode");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let enumeration = |parameter_id: &ParameterId,
                               name: &str|
             -> Result<Option<String>, EffectGraphBuildError> {
                match effect.evaluate_parameter(parameter_id, context.time) {
                    Some(PropertyValue::Enum(key)) => Ok(Some(key)),
                    Some(_) => Err(invalid(format!("fractal noise {name} must be an enum"))),
                    None => Ok(None),
                }
            };
            let boolean = |parameter_id: &ParameterId,
                           name: &str,
                           fallback: bool|
             -> Result<bool, EffectGraphBuildError> {
                match effect.evaluate_parameter(parameter_id, context.time) {
                    Some(PropertyValue::Bool(value)) => Ok(value),
                    Some(_) => Err(invalid(format!("fractal noise {name} must be a boolean"))),
                    None => Ok(fallback),
                }
            };
            let integer = |parameter_id: &ParameterId,
                           name: &str,
                           fallback: u32|
             -> Result<u32, EffectGraphBuildError> {
                match effect.evaluate_parameter(parameter_id, context.time) {
                    Some(PropertyValue::Int(value)) => u32::try_from(value).map_err(|_| {
                        invalid(format!(
                            "fractal noise {name} must be a non-negative integer"
                        ))
                    }),
                    Some(_) => Err(invalid(format!("fractal noise {name} must be an integer"))),
                    None => Ok(fallback),
                }
            };
            let point = |parameter_id: &ParameterId,
                         name: &str,
                         fallback: [f32; 2]|
             -> Result<[f32; 2], EffectGraphBuildError> {
                match effect.evaluate_parameter(parameter_id, context.time) {
                    Some(PropertyValue::Vec2(point)) => Ok([point.x, point.y]),
                    Some(PropertyValue::DoubleVec2(point)) => {
                        Ok([point[0] as f32, point[1] as f32])
                    }
                    Some(_) => Err(invalid(format!("fractal noise {name} must be a point"))),
                    None => Ok(fallback),
                }
            };
            let fractal_type = match enumeration(&fractal_type_id, "fractal type")? {
                Some(key) => crate::FractalType::from_key(&key).ok_or_else(|| {
                    invalid(format!(
                        "fractal noise fractal type {key} is not a declared option"
                    ))
                })?,
                None => crate::FractalType::Basic,
            };
            let noise_type = match enumeration(&noise_type_id, "noise type")? {
                Some(key) => crate::FractalNoiseType::from_key(&key).ok_or_else(|| {
                    invalid(format!(
                        "fractal noise noise type {key} is not a declared option"
                    ))
                })?,
                None => crate::FractalNoiseType::SoftLinear,
            };
            let overflow = match enumeration(&overflow_id, "overflow")? {
                Some(key) => crate::FractalOverflow::from_key(&key).ok_or_else(|| {
                    invalid(format!(
                        "fractal noise overflow {key} is not a declared option"
                    ))
                })?,
                None => crate::FractalOverflow::Clip,
            };
            let blend_mode = match enumeration(&blend_mode_id, "blend mode")? {
                Some(key) => crate::fractal_noise::blend_mode_from_key(&key).ok_or_else(|| {
                    invalid(format!(
                        "fractal noise blend mode {key} is not a declared option"
                    ))
                })?,
                None => mondrian_core::BlendMode::Normal,
            };
            let grade = crate::FractalNoiseGrade::new(crate::FractalNoiseParameters {
                fractal_type,
                noise_type,
                invert: boolean(&invert_id, "invert", false)?,
                contrast: effect.evaluate_f32_parameter(&contrast_id, context.time, 100.0),
                brightness: effect.evaluate_f32_parameter(&brightness_id, context.time, 0.0),
                overflow,
                rotation: effect.evaluate_f32_parameter(&rotation_id, context.time, 0.0),
                uniform_scale: boolean(&uniform_scale_id, "uniform scale", true)?,
                scale: effect.evaluate_f32_parameter(&scale_id, context.time, 100.0),
                scale_width: effect.evaluate_f32_parameter(&scale_width_id, context.time, 100.0),
                scale_height: effect.evaluate_f32_parameter(&scale_height_id, context.time, 100.0),
                offset_turbulence: point(&offset_turbulence_id, "offset turbulence", [0.0, 0.0])?,
                perspective_offset: boolean(&perspective_offset_id, "perspective offset", false)?,
                complexity: integer(&complexity_id, "complexity", 6)?,
                sub_influence: effect.evaluate_f32_parameter(&sub_influence_id, context.time, 50.0),
                sub_scale: effect.evaluate_f32_parameter(&sub_scale_id, context.time, 50.0),
                sub_rotation: effect.evaluate_f32_parameter(&sub_rotation_id, context.time, 0.0),
                sub_offset: point(&sub_offset_id, "sub offset", [0.0, 0.0])?,
                centre_auxiliary: effect.evaluate_f32_parameter(
                    &centre_auxiliary_id,
                    context.time,
                    0.0,
                ),
                evolution: effect.evaluate_f32_parameter(&evolution_id, context.time, 0.0),
                cycle_evolution: boolean(&cycle_evolution_id, "cycle evolution", false)?,
                cycle: integer(&cycle_id, "cycle", 1)?,
                random_seed: integer(&random_seed_id, "random seed", 0)?,
                opacity: effect.evaluate_f32_parameter(&opacity_id, context.time, 100.0),
                blend_mode,
            })
            .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::FractalNoise { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static TEST_SIGNALS: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_enum_property(
            properties,
            effect_type,
            "pattern",
            "测试信号",
            "测试图案",
            crate::TestSignalsPattern::Bars.as_key(),
            crate::TestSignalsPattern::ALL
                .into_iter()
                .map(|pattern| {
                    ParameterEnumOption::new(
                        pattern.as_key(),
                        pattern.label(),
                        format!("mondrian.effect.test_signals.pattern.{}", pattern.as_key()),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "intensity",
            "测试信号",
            "图案强度",
            PropertyValue::Float(crate::TEST_SIGNALS_DEFAULT_INTENSITY),
            Some(f64::from(crate::TEST_SIGNALS_MIN_INTENSITY)),
            Some(f64::from(crate::TEST_SIGNALS_MAX_INTENSITY)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "display_labels",
            "测试信号",
            "显示校准标记",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "safe_frames",
            "测试信号",
            "显示安全框",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
    },
    factory: Factory::Frame(|effect_type| {
        let pattern_id = builtin_parameter_id(effect_type, "pattern");
        let intensity_id = builtin_parameter_id(effect_type, "intensity");
        let display_labels_id = builtin_parameter_id(effect_type, "display_labels");
        let safe_frames_id = builtin_parameter_id(effect_type, "safe_frames");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let pattern = match effect.evaluate_parameter(&pattern_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::TestSignalsPattern::from_key(&key)
                    .ok_or_else(|| {
                        invalid(format!(
                            "test signals pattern {key} is not a declared option"
                        ))
                    })?,
                Some(_) => {
                    return Err(invalid(
                        "test signals pattern must be an enumeration".to_owned(),
                    ));
                }
                None => crate::TestSignalsPattern::Bars,
            };
            let intensity = effect.evaluate_f32_parameter(
                &intensity_id,
                context.time,
                crate::TEST_SIGNALS_DEFAULT_INTENSITY,
            );
            let display_labels = match effect.evaluate_parameter(&display_labels_id, context.time) {
                Some(PropertyValue::Bool(value)) => value,
                Some(_) => {
                    return Err(invalid(
                        "test signals display labels must be a switch".to_owned(),
                    ));
                }
                None => false,
            };
            let safe_frames = match effect.evaluate_parameter(&safe_frames_id, context.time) {
                Some(PropertyValue::Bool(value)) => value,
                Some(_) => {
                    return Err(invalid(
                        "test signals safe frames must be a switch".to_owned(),
                    ));
                }
                None => false,
            };
            let grade =
                crate::TestSignalsGrade::new(pattern, intensity, display_labels, safe_frames)
                    .map_err(|error| invalid(error.to_string()))?;
            // A generator replaces the frame even at intensity 0, so the
            // op is appended unconditionally.
            graph.append_unary(EffectRenderOp::TestSignals { grade });
            Ok(())
        })
    }),
};

pub(super) static FOUR_COLOR_GRADIENT: Builtin = Builtin {
    define: |properties, effect_type| {
        for (corner, point, colour) in [
            (1, [25.6f32, 25.6], [1.0f32, 1.0, 0.0]),
            (2, [230.4, 25.6], [0.0, 1.0, 0.0]),
            (3, [25.6, 230.4], [1.0, 0.0, 1.0]),
            (4, [230.4, 230.4], [0.0, 0.0, 1.0]),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                &format!("point_{corner}"),
                "四色渐变",
                &format!("点 {corner}"),
                PropertyValue::Vec2(glam::Vec2::new(point[0], point[1])),
                Some(-(crate::FOUR_COLOR_GRADIENT_MAX_POINT as f64)),
                Some(crate::FOUR_COLOR_GRADIENT_MAX_POINT as f64),
                Some(1.0),
            );
            define_builtin_property(
                properties,
                effect_type,
                &format!("color_{corner}"),
                "四色渐变",
                &format!("颜色 {corner}"),
                PropertyValue::Color(Color { r: colour[0], g: colour[1], b: colour[2], a: 1.0 }),
                None,
                None,
                None,
            );
        }
        define_builtin_property(
            properties,
            effect_type,
            "blend",
            "四色渐变",
            "混合",
            PropertyValue::Float(crate::FOUR_COLOR_GRADIENT_DEFAULT_BLEND),
            Some(f64::from(crate::FOUR_COLOR_GRADIENT_MIN_BLEND)),
            Some(f64::from(crate::FOUR_COLOR_GRADIENT_MAX_BLEND)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "dither",
            "四色渐变",
            "抖动",
            PropertyValue::Float(0.0),
            Some(f64::from(crate::FOUR_COLOR_GRADIENT_MIN_DITHER)),
            Some(f64::from(crate::FOUR_COLOR_GRADIENT_MAX_DITHER)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "opacity",
            "四色渐变",
            "不透明度",
            PropertyValue::Float(crate::FOUR_COLOR_GRADIENT_DEFAULT_OPACITY),
            Some(f64::from(crate::FOUR_COLOR_GRADIENT_MIN_OPACITY)),
            Some(f64::from(crate::FOUR_COLOR_GRADIENT_MAX_OPACITY)),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "blend_mode",
            "四色渐变",
            "混合模式",
            "normal",
            mondrian_core::display_labels::blend_mode_options()
                .iter()
                .filter_map(|option| {
                    let mode = option.mode?;
                    if matches!(mode, mondrian_core::BlendMode::Dissolve) {
                        return None;
                    }
                    let key = crate::fractal_noise::blend_mode_key(mode);
                    Some(ParameterEnumOption::new(
                        key,
                        option.label,
                        format!("mondrian.effect.four_color_gradient.blend_mode.{key}"),
                    ))
                })
                .collect(),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let point_ids = [
            builtin_parameter_id(effect_type, "point_1"),
            builtin_parameter_id(effect_type, "point_2"),
            builtin_parameter_id(effect_type, "point_3"),
            builtin_parameter_id(effect_type, "point_4"),
        ];
        let colour_ids = [
            builtin_parameter_id(effect_type, "color_1"),
            builtin_parameter_id(effect_type, "color_2"),
            builtin_parameter_id(effect_type, "color_3"),
            builtin_parameter_id(effect_type, "color_4"),
        ];
        let blend_id = builtin_parameter_id(effect_type, "blend");
        let dither_id = builtin_parameter_id(effect_type, "dither");
        let opacity_id = builtin_parameter_id(effect_type, "opacity");
        let blend_mode_id = builtin_parameter_id(effect_type, "blend_mode");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let point = |parameter_id: &ParameterId,
                         name: &str,
                         fallback: [f32; 2]|
             -> Result<[f32; 2], EffectGraphBuildError> {
                match effect.evaluate_parameter(parameter_id, context.time) {
                    Some(PropertyValue::Vec2(point)) => Ok([point.x, point.y]),
                    Some(PropertyValue::DoubleVec2(point)) => {
                        Ok([point[0] as f32, point[1] as f32])
                    }
                    Some(_) => Err(invalid(format!(
                        "four color gradient {name} must be a point"
                    ))),
                    None => Ok(fallback),
                }
            };
            let colour = |parameter_id: &ParameterId,
                          name: &str,
                          fallback: [f32; 3]|
             -> Result<[f32; 3], EffectGraphBuildError> {
                match effect.evaluate_parameter(parameter_id, context.time) {
                    Some(PropertyValue::Color(color)) => Ok([color.r, color.g, color.b]),
                    Some(_) => Err(invalid(format!(
                        "four color gradient {name} must be a colour"
                    ))),
                    None => Ok(fallback),
                }
            };
            let blend_mode = match effect.evaluate_parameter(&blend_mode_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::fractal_noise::blend_mode_from_key(&key)
                    .ok_or_else(|| {
                    invalid(format!(
                        "four color gradient blend mode {key} is not a declared option"
                    ))
                })?,
                Some(_) => {
                    return Err(invalid(
                        "four color gradient blend mode must be an enumeration".to_owned(),
                    ));
                }
                None => mondrian_core::BlendMode::Normal,
            };
            let grade = crate::FourColorGradientGrade::new(
                [
                    point(&point_ids[0], "point 1", [25.6, 25.6])?,
                    point(&point_ids[1], "point 2", [230.4, 25.6])?,
                    point(&point_ids[2], "point 3", [25.6, 230.4])?,
                    point(&point_ids[3], "point 4", [230.4, 230.4])?,
                ],
                [
                    colour(&colour_ids[0], "colour 1", [1.0, 1.0, 0.0])?,
                    colour(&colour_ids[1], "colour 2", [0.0, 1.0, 0.0])?,
                    colour(&colour_ids[2], "colour 3", [1.0, 0.0, 1.0])?,
                    colour(&colour_ids[3], "colour 4", [0.0, 0.0, 1.0])?,
                ],
                effect.evaluate_f32_parameter(
                    &blend_id,
                    context.time,
                    crate::FOUR_COLOR_GRADIENT_DEFAULT_BLEND,
                ),
                effect.evaluate_f32_parameter(&dither_id, context.time, 0.0),
                effect.evaluate_f32_parameter(
                    &opacity_id,
                    context.time,
                    crate::FOUR_COLOR_GRADIENT_DEFAULT_OPACITY,
                ),
                blend_mode,
            )
            .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::FourColorGradient { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static CHECKERBOARD: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "anchor",
            "棋盘",
            "锚点",
            PropertyValue::Vec2(glam::Vec2::new(
                crate::CHECKERBOARD_DEFAULT_ANCHOR[0],
                crate::CHECKERBOARD_DEFAULT_ANCHOR[1],
            )),
            Some(-f64::from(crate::CHECKERBOARD_MAX_COORDINATE)),
            Some(f64::from(crate::CHECKERBOARD_MAX_COORDINATE)),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "size_from",
            "棋盘",
            "大小依据",
            crate::CHECKERBOARD_DEFAULT_SIZE_FROM.as_key(),
            crate::CheckerboardSizeFrom::ALL
                .iter()
                .map(|mode| {
                    let key = mode.as_key();
                    ParameterEnumOption::new(
                        key,
                        mode.label(),
                        format!("mondrian.effect.checkerboard.size_from.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "corner",
            "棋盘",
            "边角",
            PropertyValue::Vec2(glam::Vec2::new(
                crate::CHECKERBOARD_DEFAULT_CORNER[0],
                crate::CHECKERBOARD_DEFAULT_CORNER[1],
            )),
            Some(-f64::from(crate::CHECKERBOARD_MAX_COORDINATE)),
            Some(f64::from(crate::CHECKERBOARD_MAX_COORDINATE)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "width",
            "棋盘",
            "宽度",
            PropertyValue::Float(crate::CHECKERBOARD_DEFAULT_WIDTH),
            Some(f64::from(crate::CHECKERBOARD_MIN_WIDTH)),
            Some(f64::from(crate::CHECKERBOARD_MAX_WIDTH)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "height",
            "棋盘",
            "高度",
            PropertyValue::Float(crate::CHECKERBOARD_DEFAULT_HEIGHT),
            Some(f64::from(crate::CHECKERBOARD_MIN_WIDTH)),
            Some(f64::from(crate::CHECKERBOARD_MAX_WIDTH)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "feather_width",
            "棋盘",
            "羽化·宽度",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(f64::from(crate::CHECKERBOARD_MAX_FEATHER)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "feather_height",
            "棋盘",
            "羽化·高度",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(f64::from(crate::CHECKERBOARD_MAX_FEATHER)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "color",
            "棋盘",
            "颜色",
            PropertyValue::Color(Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "opacity",
            "棋盘",
            "不透明度",
            PropertyValue::Float(crate::CHECKERBOARD_DEFAULT_OPACITY),
            Some(0.0),
            Some(f64::from(crate::CHECKERBOARD_DEFAULT_OPACITY)),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "blend_mode",
            "棋盘",
            "混合模式",
            "normal",
            mondrian_core::display_labels::blend_mode_options()
                .iter()
                .filter_map(|option| {
                    let mode = option.mode?;
                    if matches!(mode, mondrian_core::BlendMode::Dissolve) {
                        return None;
                    }
                    let key = crate::fractal_noise::blend_mode_key(mode);
                    Some(ParameterEnumOption::new(
                        key,
                        option.label,
                        format!("mondrian.effect.checkerboard.blend_mode.{key}"),
                    ))
                })
                .collect(),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let anchor_id = builtin_parameter_id(effect_type, "anchor");
        let size_from_id = builtin_parameter_id(effect_type, "size_from");
        let corner_id = builtin_parameter_id(effect_type, "corner");
        let width_id = builtin_parameter_id(effect_type, "width");
        let height_id = builtin_parameter_id(effect_type, "height");
        let feather_width_id = builtin_parameter_id(effect_type, "feather_width");
        let feather_height_id = builtin_parameter_id(effect_type, "feather_height");
        let colour_id = builtin_parameter_id(effect_type, "color");
        let opacity_id = builtin_parameter_id(effect_type, "opacity");
        let blend_mode_id = builtin_parameter_id(effect_type, "blend_mode");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let point = |parameter_id: &ParameterId,
                         name: &str,
                         fallback: [f32; 2]|
             -> Result<[f32; 2], EffectGraphBuildError> {
                match effect.evaluate_parameter(parameter_id, context.time) {
                    Some(PropertyValue::Vec2(point)) => Ok([point.x, point.y]),
                    Some(PropertyValue::DoubleVec2(point)) => {
                        Ok([point[0] as f32, point[1] as f32])
                    }
                    Some(_) => Err(invalid(format!("checkerboard {name} must be a point"))),
                    None => Ok(fallback),
                }
            };
            let size_from = match effect.evaluate_parameter(&size_from_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::CheckerboardSizeFrom::from_key(&key)
                    .ok_or_else(|| {
                        invalid(format!(
                            "checkerboard size from {key} is not a declared option"
                        ))
                    })?,
                Some(_) => {
                    return Err(invalid(
                        "checkerboard size from must be an enumeration".to_owned(),
                    ));
                }
                None => crate::CHECKERBOARD_DEFAULT_SIZE_FROM,
            };
            let colour = match effect.evaluate_parameter(&colour_id, context.time) {
                Some(PropertyValue::Color(color)) => [color.r, color.g, color.b],
                Some(_) => {
                    return Err(invalid("checkerboard colour must be a colour".to_owned()));
                }
                None => [1.0, 1.0, 1.0],
            };
            let blend_mode = match effect.evaluate_parameter(&blend_mode_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::fractal_noise::blend_mode_from_key(&key)
                    .ok_or_else(|| {
                    invalid(format!(
                        "checkerboard blend mode {key} is not a declared option"
                    ))
                })?,
                Some(_) => {
                    return Err(invalid(
                        "checkerboard blend mode must be an enumeration".to_owned(),
                    ));
                }
                None => mondrian_core::BlendMode::Normal,
            };
            let width = effect.evaluate_f32_parameter(
                &width_id,
                context.time,
                crate::CHECKERBOARD_DEFAULT_WIDTH,
            );
            let height = effect.evaluate_f32_parameter(
                &height_id,
                context.time,
                crate::CHECKERBOARD_DEFAULT_HEIGHT,
            );
            if width < crate::CHECKERBOARD_MIN_WIDTH || height < crate::CHECKERBOARD_MIN_WIDTH {
                return Err(invalid(format!(
                    "checkerboard width and height must be at least {} pixels",
                    crate::CHECKERBOARD_MIN_WIDTH
                )));
            }
            let grade = crate::CheckerboardGrade::new(
                point(&anchor_id, "anchor", crate::CHECKERBOARD_DEFAULT_ANCHOR)?,
                size_from,
                point(&corner_id, "corner", crate::CHECKERBOARD_DEFAULT_CORNER)?,
                width,
                height,
                effect.evaluate_f32_parameter(&feather_width_id, context.time, 0.0),
                effect.evaluate_f32_parameter(&feather_height_id, context.time, 0.0),
                colour,
                effect.evaluate_f32_parameter(
                    &opacity_id,
                    context.time,
                    crate::CHECKERBOARD_DEFAULT_OPACITY,
                ),
                blend_mode,
            )
            .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Checkerboard { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static GRID: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "anchor",
            "网格",
            "锚点",
            PropertyValue::Vec2(glam::Vec2::new(
                crate::GRID_DEFAULT_ANCHOR[0],
                crate::GRID_DEFAULT_ANCHOR[1],
            )),
            Some(-f64::from(crate::GRID_MAX_COORDINATE)),
            Some(f64::from(crate::GRID_MAX_COORDINATE)),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "size_from",
            "网格",
            "大小依据",
            crate::GRID_DEFAULT_SIZE_FROM.as_key(),
            crate::GridSizeFrom::ALL
                .iter()
                .map(|mode| {
                    let key = mode.as_key();
                    ParameterEnumOption::new(
                        key,
                        mode.label(),
                        format!("mondrian.effect.grid.size_from.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "corner",
            "网格",
            "边角",
            PropertyValue::Vec2(glam::Vec2::new(
                crate::GRID_DEFAULT_CORNER[0],
                crate::GRID_DEFAULT_CORNER[1],
            )),
            Some(-f64::from(crate::GRID_MAX_COORDINATE)),
            Some(f64::from(crate::GRID_MAX_COORDINATE)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "width",
            "网格",
            "宽度",
            PropertyValue::Float(crate::GRID_DEFAULT_WIDTH),
            Some(f64::from(crate::GRID_MIN_WIDTH)),
            Some(f64::from(crate::GRID_MAX_WIDTH)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "height",
            "网格",
            "高度",
            PropertyValue::Float(crate::GRID_DEFAULT_HEIGHT),
            Some(f64::from(crate::GRID_MIN_WIDTH)),
            Some(f64::from(crate::GRID_MAX_WIDTH)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "border",
            "网格",
            "边界",
            PropertyValue::Float(crate::GRID_DEFAULT_BORDER),
            Some(0.0),
            Some(f64::from(crate::GRID_MAX_BORDER)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "feather_width",
            "网格",
            "羽化·宽度",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(f64::from(crate::GRID_MAX_FEATHER)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "feather_height",
            "网格",
            "羽化·高度",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(f64::from(crate::GRID_MAX_FEATHER)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "invert",
            "网格",
            "反转网格",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "color",
            "网格",
            "颜色",
            PropertyValue::Color(Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "opacity",
            "网格",
            "不透明度",
            PropertyValue::Float(crate::GRID_DEFAULT_OPACITY),
            Some(0.0),
            Some(f64::from(crate::GRID_DEFAULT_OPACITY)),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "blend_mode",
            "网格",
            "混合模式",
            "normal",
            mondrian_core::display_labels::blend_mode_options()
                .iter()
                .filter_map(|option| {
                    let mode = option.mode?;
                    if matches!(mode, mondrian_core::BlendMode::Dissolve) {
                        return None;
                    }
                    let key = crate::fractal_noise::blend_mode_key(mode);
                    Some(ParameterEnumOption::new(
                        key,
                        option.label,
                        format!("mondrian.effect.grid.blend_mode.{key}"),
                    ))
                })
                .collect(),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let anchor_id = builtin_parameter_id(effect_type, "anchor");
        let size_from_id = builtin_parameter_id(effect_type, "size_from");
        let corner_id = builtin_parameter_id(effect_type, "corner");
        let width_id = builtin_parameter_id(effect_type, "width");
        let height_id = builtin_parameter_id(effect_type, "height");
        let border_id = builtin_parameter_id(effect_type, "border");
        let feather_width_id = builtin_parameter_id(effect_type, "feather_width");
        let feather_height_id = builtin_parameter_id(effect_type, "feather_height");
        let invert_id = builtin_parameter_id(effect_type, "invert");
        let colour_id = builtin_parameter_id(effect_type, "color");
        let opacity_id = builtin_parameter_id(effect_type, "opacity");
        let blend_mode_id = builtin_parameter_id(effect_type, "blend_mode");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let point = |parameter_id: &ParameterId,
                         name: &str,
                         fallback: [f32; 2]|
             -> Result<[f32; 2], EffectGraphBuildError> {
                match effect.evaluate_parameter(parameter_id, context.time) {
                    Some(PropertyValue::Vec2(point)) => Ok([point.x, point.y]),
                    Some(PropertyValue::DoubleVec2(point)) => {
                        Ok([point[0] as f32, point[1] as f32])
                    }
                    Some(_) => Err(invalid(format!("grid {name} must be a point"))),
                    None => Ok(fallback),
                }
            };
            let size_from = match effect.evaluate_parameter(&size_from_id, context.time) {
                Some(PropertyValue::Enum(key)) => {
                    crate::GridSizeFrom::from_key(&key).ok_or_else(|| {
                        invalid(format!("grid size from {key} is not a declared option"))
                    })?
                }
                Some(_) => {
                    return Err(invalid("grid size from must be an enumeration".to_owned()));
                }
                None => crate::GRID_DEFAULT_SIZE_FROM,
            };
            let invert = match effect.evaluate_parameter(&invert_id, context.time) {
                Some(PropertyValue::Bool(value)) => value,
                Some(_) => {
                    return Err(invalid("grid invert must be a boolean".to_owned()));
                }
                None => false,
            };
            let colour = match effect.evaluate_parameter(&colour_id, context.time) {
                Some(PropertyValue::Color(color)) => [color.r, color.g, color.b],
                Some(_) => {
                    return Err(invalid("grid colour must be a colour".to_owned()));
                }
                None => [1.0, 1.0, 1.0],
            };
            let blend_mode = match effect.evaluate_parameter(&blend_mode_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::fractal_noise::blend_mode_from_key(&key)
                    .ok_or_else(|| {
                    invalid(format!("grid blend mode {key} is not a declared option"))
                })?,
                Some(_) => {
                    return Err(invalid("grid blend mode must be an enumeration".to_owned()));
                }
                None => mondrian_core::BlendMode::Normal,
            };
            let width =
                effect.evaluate_f32_parameter(&width_id, context.time, crate::GRID_DEFAULT_WIDTH);
            let height =
                effect.evaluate_f32_parameter(&height_id, context.time, crate::GRID_DEFAULT_HEIGHT);
            if width < crate::GRID_MIN_WIDTH || height < crate::GRID_MIN_WIDTH {
                return Err(invalid(format!(
                    "grid width and height must be at least {} pixels",
                    crate::GRID_MIN_WIDTH
                )));
            }
            let grade = crate::GridGrade::new(
                point(&anchor_id, "anchor", crate::GRID_DEFAULT_ANCHOR)?,
                size_from,
                point(&corner_id, "corner", crate::GRID_DEFAULT_CORNER)?,
                width,
                height,
                effect.evaluate_f32_parameter(&border_id, context.time, crate::GRID_DEFAULT_BORDER),
                effect.evaluate_f32_parameter(&feather_width_id, context.time, 0.0),
                effect.evaluate_f32_parameter(&feather_height_id, context.time, 0.0),
                invert,
                colour,
                effect.evaluate_f32_parameter(
                    &opacity_id,
                    context.time,
                    crate::GRID_DEFAULT_OPACITY,
                ),
                blend_mode,
            )
            .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Grid { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static CIRCLE_ELLIPSE: Builtin = Builtin {
    define: |properties, effect_type| {
        // Fresh nodes author the additive v2 dialect: two semi-axes, the
        // five-mode Edge menu and the active Contextual Slider. Legacy
        // stored bags keep `legacy_circle_ellipse_properties`.
        define_builtin_property(
            properties,
            effect_type,
            "center",
            "圆形与椭圆",
            "中心",
            PropertyValue::Vec2(glam::Vec2::new(
                crate::CIRCLE_ELLIPSE_V2_DEFAULT_CENTER[0],
                crate::CIRCLE_ELLIPSE_V2_DEFAULT_CENTER[1],
            )),
            Some(-f64::from(crate::CIRCLE_ELLIPSE_V2_MAX_COORDINATE)),
            Some(f64::from(crate::CIRCLE_ELLIPSE_V2_MAX_COORDINATE)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "radius",
            "圆形与椭圆",
            "半径",
            PropertyValue::Float(crate::CIRCLE_ELLIPSE_V2_DEFAULT_RADIUS),
            Some(-f64::from(crate::CIRCLE_ELLIPSE_V2_MAX_RADIUS)),
            Some(f64::from(crate::CIRCLE_ELLIPSE_V2_MAX_RADIUS)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "radius_y",
            "圆形与椭圆",
            "半径 Y",
            PropertyValue::Float(crate::CIRCLE_ELLIPSE_V2_DEFAULT_RADIUS_Y),
            Some(-f64::from(crate::CIRCLE_ELLIPSE_V2_MAX_RADIUS)),
            Some(f64::from(crate::CIRCLE_ELLIPSE_V2_MAX_RADIUS)),
            Some(1.0),
        );
        let edge_modes = crate::CircleEllipseEdgeMode::ALL
            .into_iter()
            .map(|mode| {
                ParameterEnumOption::new(mode.key(), mode.display_name(), mode.message_id())
            })
            .collect();
        define_builtin_enum_property(
            properties,
            effect_type,
            "edge_mode",
            "圆形与椭圆",
            "边缘",
            crate::CircleEllipseEdgeMode::None.key(),
            edge_modes,
        );
        // Active parameter: the value of the selected Edge mode, in pixels
        // or percent of the X semi-axis. The v2 grade canonicalises it to
        // zero in `none`, so editing it in solid mode changes neither
        // pixels nor the uniform or the effect-cache hash.
        define_builtin_property(
            properties,
            effect_type,
            "context_slider",
            "圆形与椭圆",
            "上下文滑块",
            PropertyValue::Float(crate::CIRCLE_ELLIPSE_V2_DEFAULT_CONTEXT_SLIDER),
            Some(0.0),
            Some(f64::from(crate::CIRCLE_ELLIPSE_V2_MAX_CONTEXT_SLIDER)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "feather_outer",
            "圆形与椭圆",
            "外侧羽化",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(f64::from(crate::CIRCLE_ELLIPSE_V2_MAX_FEATHER)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "feather_inner",
            "圆形与椭圆",
            "内侧羽化",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(f64::from(crate::CIRCLE_ELLIPSE_V2_MAX_FEATHER)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "invert",
            "圆形与椭圆",
            "反转",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "color",
            "圆形与椭圆",
            "颜色",
            PropertyValue::Color(Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "opacity",
            "圆形与椭圆",
            "不透明度",
            PropertyValue::Float(crate::CIRCLE_ELLIPSE_V2_DEFAULT_OPACITY),
            Some(0.0),
            Some(f64::from(crate::CIRCLE_ELLIPSE_V2_DEFAULT_OPACITY)),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "blend_mode",
            "圆形与椭圆",
            "混合模式",
            "normal",
            mondrian_core::display_labels::blend_mode_options()
                .iter()
                .filter_map(|option| {
                    let mode = option.mode?;
                    if matches!(mode, mondrian_core::BlendMode::Dissolve) {
                        return None;
                    }
                    let key = crate::fractal_noise::blend_mode_key(mode);
                    Some(ParameterEnumOption::new(
                        key,
                        option.label,
                        format!("mondrian.effect.circle_ellipse.blend_mode.{key}"),
                    ))
                })
                .collect(),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let center_id = builtin_parameter_id(effect_type, "center");
        let radius_id = builtin_parameter_id(effect_type, "radius");
        let edge_id = builtin_parameter_id(effect_type, "edge");
        let context_slider_id = builtin_parameter_id(effect_type, "context_slider");
        let feather_outer_id = builtin_parameter_id(effect_type, "feather_outer");
        let feather_inner_id = builtin_parameter_id(effect_type, "feather_inner");
        let invert_id = builtin_parameter_id(effect_type, "invert");
        let colour_id = builtin_parameter_id(effect_type, "color");
        let opacity_id = builtin_parameter_id(effect_type, "opacity");
        let blend_mode_id = builtin_parameter_id(effect_type, "blend_mode");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            // Additive dialect: v2-exclusive keys select the homothetic
            // ellipse generator; a legacy bag falls through to the frozen
            // v1 builder below.
            if circle_ellipse_dialect(effect).map_err(&invalid)? == CircleEllipseDialect::V2 {
                let grade = circle_ellipse_v2_parameters(effect, &context).map_err(&invalid)?;
                if !grade.is_identity() {
                    graph.append_unary(EffectRenderOp::CircleEllipseV2 { grade });
                }
                return Ok(());
            }
            let point = |parameter_id: &ParameterId,
                         name: &str,
                         fallback: [f32; 2]|
             -> Result<[f32; 2], EffectGraphBuildError> {
                match effect.evaluate_parameter(parameter_id, context.time) {
                    Some(PropertyValue::Vec2(point)) => Ok([point.x, point.y]),
                    Some(PropertyValue::DoubleVec2(point)) => {
                        Ok([point[0] as f32, point[1] as f32])
                    }
                    Some(_) => Err(invalid(format!("circle {name} must be a point"))),
                    None => Ok(fallback),
                }
            };
            let invert = match effect.evaluate_parameter(&invert_id, context.time) {
                Some(PropertyValue::Bool(value)) => value,
                Some(_) => {
                    return Err(invalid("circle invert must be a boolean".to_owned()));
                }
                None => false,
            };
            let colour = match effect.evaluate_parameter(&colour_id, context.time) {
                Some(PropertyValue::Color(color)) => [color.r, color.g, color.b],
                Some(_) => {
                    return Err(invalid("circle colour must be a colour".to_owned()));
                }
                None => [1.0, 1.0, 1.0],
            };
            let blend_mode = match effect.evaluate_parameter(&blend_mode_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::fractal_noise::blend_mode_from_key(&key)
                    .ok_or_else(|| {
                    invalid(format!("circle blend mode {key} is not a declared option"))
                })?,
                Some(_) => {
                    return Err(invalid(
                        "circle blend mode must be an enumeration".to_owned(),
                    ));
                }
                None => mondrian_core::BlendMode::Normal,
            };
            // Lazy context slider (design R3): read it so animations on the
            // parameter stay well-formed, then drop it. It deliberately does
            // not reach the grade, the uniform or the effect cache key.
            let context_slider = effect.evaluate_f32_parameter(
                &context_slider_id,
                context.time,
                crate::CIRCLE_ELLIPSE_DEFAULT_CONTEXT_SLIDER,
            );
            debug_assert!(
                (0.0..=crate::CIRCLE_ELLIPSE_MAX_CONTEXT_SLIDER).contains(&context_slider),
                "circle context slider left its authoring range"
            );
            let _ = context_slider;
            let grade = crate::CircleEllipseGrade::new(
                point(&center_id, "centre", crate::CIRCLE_ELLIPSE_DEFAULT_CENTER)?,
                effect.evaluate_f32_parameter(
                    &radius_id,
                    context.time,
                    crate::CIRCLE_ELLIPSE_DEFAULT_RADIUS,
                ),
                effect.evaluate_f32_parameter(
                    &edge_id,
                    context.time,
                    crate::CIRCLE_ELLIPSE_DEFAULT_EDGE,
                ),
                effect.evaluate_f32_parameter(&feather_outer_id, context.time, 0.0),
                effect.evaluate_f32_parameter(&feather_inner_id, context.time, 0.0),
                invert,
                colour,
                effect.evaluate_f32_parameter(
                    &opacity_id,
                    context.time,
                    crate::CIRCLE_ELLIPSE_DEFAULT_OPACITY,
                ),
                blend_mode,
            )
            .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::CircleEllipse { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static CELL_PATTERN: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_enum_property(
            properties,
            effect_type,
            "pattern",
            "单元格图案",
            "单元格图案",
            crate::CELL_PATTERN_DEFAULT_PATTERN.as_key(),
            crate::CellPatternType::ALL
                .iter()
                .map(|cell_type| {
                    let key = cell_type.as_key();
                    ParameterEnumOption::new(
                        key,
                        cell_type.label(),
                        format!("mondrian.effect.cell_pattern.pattern.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "invert",
            "单元格图案",
            "反转",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "contrast",
            "单元格图案",
            "对比度",
            PropertyValue::Float(100.0),
            Some(0.0),
            Some(f64::from(crate::CELL_PATTERN_MAX_CONTRAST)),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "overflow",
            "单元格图案",
            "溢出",
            crate::CELL_PATTERN_DEFAULT_OVERFLOW.as_key(),
            crate::CellPatternOverflow::ALL
                .iter()
                .map(|overflow| {
                    let key = overflow.as_key();
                    ParameterEnumOption::new(
                        key,
                        overflow.label(),
                        format!("mondrian.effect.cell_pattern.overflow.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "disperse",
            "单元格图案",
            "分散",
            PropertyValue::Float(1.0),
            Some(0.0),
            Some(f64::from(crate::CELL_PATTERN_MAX_DISPERSE)),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "size",
            "单元格图案",
            "大小",
            PropertyValue::Float(crate::CELL_PATTERN_DEFAULT_SIZE),
            Some(f64::from(crate::CELL_PATTERN_MIN_SIZE)),
            Some(f64::from(crate::CELL_PATTERN_MAX_SIZE)),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "offset",
            "单元格图案",
            "偏移",
            PropertyValue::Vec2(glam::Vec2::new(
                crate::CELL_PATTERN_DEFAULT_OFFSET[0],
                crate::CELL_PATTERN_DEFAULT_OFFSET[1],
            )),
            Some(-f64::from(crate::CELL_PATTERN_MAX_COORDINATE)),
            Some(f64::from(crate::CELL_PATTERN_MAX_COORDINATE)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "tiling",
            "单元格图案",
            "启用平铺",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "cells_horizontal",
            "单元格图案",
            "水平单元格",
            PropertyValue::Float(4.0),
            Some(1.0),
            Some(f64::from(crate::CELL_PATTERN_MAX_CELLS)),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "cells_vertical",
            "单元格图案",
            "垂直单元格",
            PropertyValue::Float(4.0),
            Some(1.0),
            Some(f64::from(crate::CELL_PATTERN_MAX_CELLS)),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "evolution",
            "单元格图案",
            "演化",
            PropertyValue::Float(0.0),
            Some(-f64::from(crate::CELL_PATTERN_MAX_EVOLUTION)),
            Some(f64::from(crate::CELL_PATTERN_MAX_EVOLUTION)),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "cycle_evolution",
            "单元格图案",
            "循环演化",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "cycle_revolutions",
            "单元格图案",
            "循环（旋转次数）",
            PropertyValue::Float(1.0),
            Some(1.0),
            Some(f64::from(crate::CELL_PATTERN_MAX_CYCLE_REVOLUTIONS)),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "seed",
            "单元格图案",
            "随机植入",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(f64::from(crate::CELL_PATTERN_MAX_SEED)),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let pattern_id = builtin_parameter_id(effect_type, "pattern");
        let invert_id = builtin_parameter_id(effect_type, "invert");
        let contrast_id = builtin_parameter_id(effect_type, "contrast");
        let overflow_id = builtin_parameter_id(effect_type, "overflow");
        let disperse_id = builtin_parameter_id(effect_type, "disperse");
        let size_id = builtin_parameter_id(effect_type, "size");
        let offset_id = builtin_parameter_id(effect_type, "offset");
        let tiling_id = builtin_parameter_id(effect_type, "tiling");
        let cells_horizontal_id = builtin_parameter_id(effect_type, "cells_horizontal");
        let cells_vertical_id = builtin_parameter_id(effect_type, "cells_vertical");
        let evolution_id = builtin_parameter_id(effect_type, "evolution");
        let cycle_evolution_id = builtin_parameter_id(effect_type, "cycle_evolution");
        let cycle_revolutions_id = builtin_parameter_id(effect_type, "cycle_revolutions");
        let seed_id = builtin_parameter_id(effect_type, "seed");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let point = |parameter_id: &ParameterId,
                         name: &str,
                         fallback: [f32; 2]|
             -> Result<[f32; 2], EffectGraphBuildError> {
                match effect.evaluate_parameter(parameter_id, context.time) {
                    Some(PropertyValue::Vec2(point)) => Ok([point.x, point.y]),
                    Some(PropertyValue::DoubleVec2(point)) => {
                        Ok([point[0] as f32, point[1] as f32])
                    }
                    Some(_) => Err(invalid(format!("cell pattern {name} must be a point"))),
                    None => Ok(fallback),
                }
            };
            let flag =
                |parameter_id: &ParameterId, name: &str| -> Result<bool, EffectGraphBuildError> {
                    match effect.evaluate_parameter(parameter_id, context.time) {
                        Some(PropertyValue::Bool(value)) => Ok(value),
                        Some(_) => Err(invalid(format!("cell pattern {name} must be a boolean"))),
                        None => Ok(false),
                    }
                };
            let pattern = match effect.evaluate_parameter(&pattern_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::CellPatternType::from_key(&key)
                    .ok_or_else(|| {
                        invalid(format!("cell pattern type {key} is not a declared option"))
                    })?,
                Some(_) => {
                    return Err(invalid(
                        "cell pattern type must be an enumeration".to_owned(),
                    ));
                }
                None => crate::CELL_PATTERN_DEFAULT_PATTERN,
            };
            let overflow = match effect.evaluate_parameter(&overflow_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::CellPatternOverflow::from_key(&key)
                    .ok_or_else(|| {
                        invalid(format!(
                            "cell pattern overflow {key} is not a declared option"
                        ))
                    })?,
                Some(_) => {
                    return Err(invalid(
                        "cell pattern overflow must be an enumeration".to_owned(),
                    ));
                }
                None => crate::CELL_PATTERN_DEFAULT_OVERFLOW,
            };
            let grade = crate::CellPatternGrade::new(crate::CellPatternParameters {
                pattern,
                invert: flag(&invert_id, "invert")?,
                contrast: effect.evaluate_f32_parameter(&contrast_id, context.time, 100.0),
                overflow,
                disperse: effect.evaluate_f32_parameter(&disperse_id, context.time, 1.0),
                size: effect.evaluate_f32_parameter(
                    &size_id,
                    context.time,
                    crate::CELL_PATTERN_DEFAULT_SIZE,
                ),
                offset: point(&offset_id, "offset", crate::CELL_PATTERN_DEFAULT_OFFSET)?,
                tiling: flag(&tiling_id, "tiling")?,
                cells_horizontal: effect.evaluate_f32_parameter(
                    &cells_horizontal_id,
                    context.time,
                    4.0,
                ),
                cells_vertical: effect.evaluate_f32_parameter(
                    &cells_vertical_id,
                    context.time,
                    4.0,
                ),
                evolution: effect.evaluate_f32_parameter(&evolution_id, context.time, 0.0),
                cycle_evolution: flag(&cycle_evolution_id, "cycle evolution")?,
                cycle_revolutions: effect.evaluate_f32_parameter(
                    &cycle_revolutions_id,
                    context.time,
                    1.0,
                ),
                seed: effect.evaluate_f32_parameter(&seed_id, context.time, 0.0),
            })
            .map_err(|error| invalid(error.to_string()))?;
            // A cell pattern always paints, so there is no identity check.
            graph.append_unary(EffectRenderOp::CellPattern { grade });
            Ok(())
        })
    }),
};

pub(super) static FRACTAL: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_enum_property(
            properties,
            effect_type,
            "set_choice",
            "分形",
            "设置选项",
            crate::FractalSetChoice::Mandelbrot.key(),
            crate::FractalSetChoice::ALL
                .iter()
                .map(|choice| {
                    ParameterEnumOption::new(
                        choice.key(),
                        choice.display_label(),
                        format!(
                            "mondrian.effect.fractal.set_choice.{}",
                            choice.label_suffix()
                        ),
                    )
                })
                .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "equation",
            "分形",
            "等式",
            crate::FractalEquation::Power2.key(),
            crate::FractalEquation::ALL
                .iter()
                .map(|equation| {
                    ParameterEnumOption::new(
                        equation.key(),
                        equation.display_label(),
                        format!(
                            "mondrian.effect.fractal.equation.{}",
                            equation.label_suffix()
                        ),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "mandelbrot_x",
            "曼德布罗特",
            "曼德布罗特·X（真实的）",
            PropertyValue::Float(crate::FRACTAL_DEFAULT_MANDELBROT_X),
            None,
            None,
            Some(0.001),
        );
        define_builtin_property(
            properties,
            effect_type,
            "mandelbrot_y",
            "曼德布罗特",
            "曼德布罗特·Y（虚构的）",
            PropertyValue::Float(crate::FRACTAL_DEFAULT_MANDELBROT_Y),
            None,
            None,
            Some(0.001),
        );
        define_builtin_property(
            properties,
            effect_type,
            "mandelbrot_magnification",
            "曼德布罗特",
            "曼德布罗特·放大率",
            PropertyValue::Float(crate::FRACTAL_DEFAULT_MANDELBROT_MAGNIFICATION),
            Some(-29.0),
            Some(100.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "mandelbrot_escape_limit",
            "曼德布罗特",
            "曼德布罗特·扩展限制",
            PropertyValue::Float(crate::FRACTAL_DEFAULT_ESCAPE_LIMIT),
            Some(1.0),
            Some(1_000_000.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "julia_x",
            "朱莉娅",
            "朱莉娅·X（真实的）",
            PropertyValue::Float(crate::FRACTAL_DEFAULT_JULIA_X),
            None,
            None,
            Some(0.001),
        );
        define_builtin_property(
            properties,
            effect_type,
            "julia_y",
            "朱莉娅",
            "朱莉娅·Y（虚构的）",
            PropertyValue::Float(crate::FRACTAL_DEFAULT_JULIA_Y),
            None,
            None,
            Some(0.001),
        );
        define_builtin_property(
            properties,
            effect_type,
            "julia_magnification",
            "朱莉娅",
            "朱莉娅·放大率",
            PropertyValue::Float(crate::FRACTAL_DEFAULT_JULIA_MAGNIFICATION),
            Some(-29.0),
            Some(100.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "julia_escape_limit",
            "朱莉娅",
            "朱莉娅·扩展限制",
            PropertyValue::Float(crate::FRACTAL_DEFAULT_ESCAPE_LIMIT),
            Some(1.0),
            Some(1_000_000.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "post_inversion_offset_x",
            "反转后偏移",
            "反转后偏移·X（真实的）",
            PropertyValue::Float(crate::FRACTAL_DEFAULT_POST_INVERSION_OFFSET[0]),
            None,
            None,
            Some(0.001),
        );
        define_builtin_property(
            properties,
            effect_type,
            "post_inversion_offset_y",
            "反转后偏移",
            "反转后偏移·Y（虚构的）",
            PropertyValue::Float(crate::FRACTAL_DEFAULT_POST_INVERSION_OFFSET[1]),
            None,
            None,
            Some(0.001),
        );
        define_builtin_property(
            properties,
            effect_type,
            "overlay",
            "颜色",
            "叠加",
            PropertyValue::Float(crate::FRACTAL_DEFAULT_OVERLAY),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "transparency",
            "颜色",
            "透明度",
            PropertyValue::Float(crate::FRACTAL_DEFAULT_TRANSPARENCY),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "palette",
            "颜色",
            "调板",
            crate::FractalPalette::LightnessGradient.key(),
            crate::FractalPalette::ALL
                .iter()
                .map(|palette| {
                    ParameterEnumOption::new(
                        palette.key(),
                        palette.display_label(),
                        format!("mondrian.effect.fractal.palette.{}", palette.label_suffix()),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "hue",
            "颜色",
            "色相",
            PropertyValue::Float(crate::FRACTAL_DEFAULT_HUE),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "cycle_steps",
            "颜色",
            "循环步骤",
            PropertyValue::Float(crate::FRACTAL_DEFAULT_CYCLE_STEPS),
            Some(1.0),
            Some(32_768.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "cycle_offset",
            "颜色",
            "循环位移",
            PropertyValue::Float(crate::FRACTAL_DEFAULT_CYCLE_OFFSET),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "edge_highlight",
            "高品质",
            "边缘高亮（强制 LQ）",
            PropertyValue::Float(crate::FRACTAL_DEFAULT_EDGE_HIGHLIGHT),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "oversample_method",
            "高品质",
            "过采样方法",
            crate::FractalOversampleMethod::EdgeDetect.key(),
            crate::FractalOversampleMethod::ALL
                .iter()
                .map(|method| {
                    ParameterEnumOption::new(
                        method.key(),
                        method.display_label(),
                        format!(
                            "mondrian.effect.fractal.oversample_method.{}",
                            method.label_suffix()
                        ),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "oversample_factor",
            "高品质",
            "过采样因素",
            PropertyValue::Float(crate::FRACTAL_DEFAULT_OVERSAMPLE_FACTOR),
            Some(2.0),
            Some(16.0),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let set_choice_id = builtin_parameter_id(effect_type, "set_choice");
        let equation_id = builtin_parameter_id(effect_type, "equation");
        let mandelbrot_x_id = builtin_parameter_id(effect_type, "mandelbrot_x");
        let mandelbrot_y_id = builtin_parameter_id(effect_type, "mandelbrot_y");
        let mandelbrot_magnification_id =
            builtin_parameter_id(effect_type, "mandelbrot_magnification");
        let mandelbrot_escape_limit_id =
            builtin_parameter_id(effect_type, "mandelbrot_escape_limit");
        let julia_x_id = builtin_parameter_id(effect_type, "julia_x");
        let julia_y_id = builtin_parameter_id(effect_type, "julia_y");
        let julia_magnification_id = builtin_parameter_id(effect_type, "julia_magnification");
        let julia_escape_limit_id = builtin_parameter_id(effect_type, "julia_escape_limit");
        let post_inversion_offset_x_id =
            builtin_parameter_id(effect_type, "post_inversion_offset_x");
        let post_inversion_offset_y_id =
            builtin_parameter_id(effect_type, "post_inversion_offset_y");
        let overlay_id = builtin_parameter_id(effect_type, "overlay");
        let transparency_id = builtin_parameter_id(effect_type, "transparency");
        let palette_id = builtin_parameter_id(effect_type, "palette");
        let hue_id = builtin_parameter_id(effect_type, "hue");
        let cycle_steps_id = builtin_parameter_id(effect_type, "cycle_steps");
        let cycle_offset_id = builtin_parameter_id(effect_type, "cycle_offset");
        let edge_highlight_id = builtin_parameter_id(effect_type, "edge_highlight");
        let oversample_method_id = builtin_parameter_id(effect_type, "oversample_method");
        let oversample_factor_id = builtin_parameter_id(effect_type, "oversample_factor");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let set_choice = match effect.evaluate_parameter(&set_choice_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::FractalSetChoice::from_key(&key)
                    .ok_or_else(|| {
                        invalid(format!("fractal set choice {key} is not a declared option"))
                    })?,
                Some(_) => {
                    return Err(invalid(
                        "fractal set choice must be an enumeration".to_owned(),
                    ));
                }
                None => crate::FractalSetChoice::Mandelbrot,
            };
            let equation = match effect.evaluate_parameter(&equation_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::FractalEquation::from_key(&key)
                    .ok_or_else(|| {
                        invalid(format!("fractal equation {key} is not a declared option"))
                    })?,
                Some(_) => {
                    return Err(invalid(
                        "fractal equation must be an enumeration".to_owned(),
                    ));
                }
                None => crate::FractalEquation::Power2,
            };
            let palette = match effect.evaluate_parameter(&palette_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::FractalPalette::from_key(&key)
                    .ok_or_else(|| {
                        invalid(format!("fractal palette {key} is not a declared option"))
                    })?,
                Some(_) => {
                    return Err(invalid("fractal palette must be an enumeration".to_owned()));
                }
                None => crate::FractalPalette::LightnessGradient,
            };
            let oversample_method = match effect
                .evaluate_parameter(&oversample_method_id, context.time)
            {
                Some(PropertyValue::Enum(key)) => crate::FractalOversampleMethod::from_key(&key)
                    .ok_or_else(|| {
                        invalid(format!(
                            "fractal oversample method {key} is not a declared option"
                        ))
                    })?,
                Some(_) => {
                    return Err(invalid(
                        "fractal oversample method must be an enumeration".to_owned(),
                    ));
                }
                None => crate::FractalOversampleMethod::EdgeDetect,
            };
            let grade = crate::FractalGrade::new(crate::FractalParameters {
                set_choice,
                equation,
                mandelbrot: crate::FractalView {
                    center: [
                        effect.evaluate_f32_parameter(
                            &mandelbrot_x_id,
                            context.time,
                            crate::FRACTAL_DEFAULT_MANDELBROT_X,
                        ),
                        effect.evaluate_f32_parameter(
                            &mandelbrot_y_id,
                            context.time,
                            crate::FRACTAL_DEFAULT_MANDELBROT_Y,
                        ),
                    ],
                    magnification: effect.evaluate_f32_parameter(
                        &mandelbrot_magnification_id,
                        context.time,
                        crate::FRACTAL_DEFAULT_MANDELBROT_MAGNIFICATION,
                    ),
                    escape_limit: effect.evaluate_f32_parameter(
                        &mandelbrot_escape_limit_id,
                        context.time,
                        crate::FRACTAL_DEFAULT_ESCAPE_LIMIT,
                    ),
                },
                julia: crate::FractalView {
                    center: [
                        effect.evaluate_f32_parameter(
                            &julia_x_id,
                            context.time,
                            crate::FRACTAL_DEFAULT_JULIA_X,
                        ),
                        effect.evaluate_f32_parameter(
                            &julia_y_id,
                            context.time,
                            crate::FRACTAL_DEFAULT_JULIA_Y,
                        ),
                    ],
                    magnification: effect.evaluate_f32_parameter(
                        &julia_magnification_id,
                        context.time,
                        crate::FRACTAL_DEFAULT_JULIA_MAGNIFICATION,
                    ),
                    escape_limit: effect.evaluate_f32_parameter(
                        &julia_escape_limit_id,
                        context.time,
                        crate::FRACTAL_DEFAULT_ESCAPE_LIMIT,
                    ),
                },
                post_inversion_offset: [
                    effect.evaluate_f32_parameter(
                        &post_inversion_offset_x_id,
                        context.time,
                        crate::FRACTAL_DEFAULT_POST_INVERSION_OFFSET[0],
                    ),
                    effect.evaluate_f32_parameter(
                        &post_inversion_offset_y_id,
                        context.time,
                        crate::FRACTAL_DEFAULT_POST_INVERSION_OFFSET[1],
                    ),
                ],
                overlay: effect.evaluate_f32_parameter(
                    &overlay_id,
                    context.time,
                    crate::FRACTAL_DEFAULT_OVERLAY,
                ),
                transparency: effect.evaluate_f32_parameter(
                    &transparency_id,
                    context.time,
                    crate::FRACTAL_DEFAULT_TRANSPARENCY,
                ),
                palette,
                hue: effect.evaluate_f32_parameter(
                    &hue_id,
                    context.time,
                    crate::FRACTAL_DEFAULT_HUE,
                ),
                cycle_steps: effect.evaluate_f32_parameter(
                    &cycle_steps_id,
                    context.time,
                    crate::FRACTAL_DEFAULT_CYCLE_STEPS,
                ),
                cycle_offset: effect.evaluate_f32_parameter(
                    &cycle_offset_id,
                    context.time,
                    crate::FRACTAL_DEFAULT_CYCLE_OFFSET,
                ),
                edge_highlight: effect.evaluate_f32_parameter(
                    &edge_highlight_id,
                    context.time,
                    crate::FRACTAL_DEFAULT_EDGE_HIGHLIGHT,
                ),
                oversample_method,
                oversample_factor: effect.evaluate_f32_parameter(
                    &oversample_factor_id,
                    context.time,
                    crate::FRACTAL_DEFAULT_OVERSAMPLE_FACTOR,
                ),
            })
            .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Fractal { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static SHAPE: Builtin = Builtin {
    define: |properties, effect_type| {
        const GROUP: &str = "形状";
        // The fourteen authored values mirror the kernel: the outline and
        // its box, the corner, vertex and star controls, the fill and the
        // stroke, the transform, and the boolean mode against the source.
        define_builtin_enum_property(
            properties,
            effect_type,
            "shape_type",
            GROUP,
            "形状类型",
            crate::ShapeKind::Rectangle.as_key(),
            crate::ShapeKind::ALL
                .iter()
                .map(|kind| {
                    ParameterEnumOption::new(
                        kind.as_key(),
                        kind.label(),
                        format!("mondrian.effect.shape.shape_type.{}", kind.as_key()),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "size",
            GROUP,
            "大小",
            PropertyValue::Vec2(glam::Vec2::new(
                crate::SHAPE_DEFAULT_SIZE[0],
                crate::SHAPE_DEFAULT_SIZE[1],
            )),
            Some(f64::from(crate::SHAPE_MIN_SIZE)),
            Some(f64::from(crate::SHAPE_MAX_SIZE)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "position",
            GROUP,
            "位置",
            PropertyValue::Vec2(glam::Vec2::new(
                crate::SHAPE_DEFAULT_POSITION[0],
                crate::SHAPE_DEFAULT_POSITION[1],
            )),
            Some(f64::from(crate::SHAPE_MIN_POSITION)),
            Some(f64::from(crate::SHAPE_MAX_POSITION)),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "corner_radius",
            GROUP,
            "圆角",
            PropertyValue::Float(crate::SHAPE_DEFAULT_CORNER_RADIUS),
            Some(f64::from(crate::SHAPE_MIN_CORNER_RADIUS)),
            Some(f64::from(crate::SHAPE_MAX_CORNER_RADIUS)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "vertices",
            GROUP,
            "顶点数",
            PropertyValue::Float(crate::SHAPE_DEFAULT_VERTICES),
            Some(f64::from(crate::SHAPE_MIN_VERTICES)),
            Some(f64::from(crate::SHAPE_MAX_VERTICES)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "inner_ratio",
            GROUP,
            "内径比",
            PropertyValue::Float(crate::SHAPE_DEFAULT_INNER_RATIO),
            Some(f64::from(crate::SHAPE_MIN_INNER_RATIO)),
            Some(f64::from(crate::SHAPE_MAX_INNER_RATIO)),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "fill_colour",
            GROUP,
            "填充颜色",
            PropertyValue::Color(Color {
                r: crate::SHAPE_DEFAULT_FILL_COLOUR[0],
                g: crate::SHAPE_DEFAULT_FILL_COLOUR[1],
                b: crate::SHAPE_DEFAULT_FILL_COLOUR[2],
                a: crate::SHAPE_DEFAULT_FILL_COLOUR[3],
            }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "fill_opacity",
            GROUP,
            "填充不透明度",
            PropertyValue::Float(crate::SHAPE_DEFAULT_FILL_OPACITY),
            Some(f64::from(crate::SHAPE_MIN_OPACITY)),
            Some(f64::from(crate::SHAPE_MAX_OPACITY)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "stroke_width",
            GROUP,
            "描边宽度",
            PropertyValue::Float(crate::SHAPE_DEFAULT_STROKE_WIDTH),
            Some(f64::from(crate::SHAPE_MIN_STROKE_WIDTH)),
            Some(f64::from(crate::SHAPE_MAX_STROKE_WIDTH)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "stroke_colour",
            GROUP,
            "描边颜色",
            PropertyValue::Color(Color {
                r: crate::SHAPE_DEFAULT_STROKE_COLOUR[0],
                g: crate::SHAPE_DEFAULT_STROKE_COLOUR[1],
                b: crate::SHAPE_DEFAULT_STROKE_COLOUR[2],
                a: crate::SHAPE_DEFAULT_STROKE_COLOUR[3],
            }),
            None,
            None,
            None,
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "stroke_position",
            GROUP,
            "描边位置",
            crate::ShapeStrokePosition::Centred.as_key(),
            crate::ShapeStrokePosition::ALL
                .iter()
                .map(|position| {
                    ParameterEnumOption::new(
                        position.as_key(),
                        position.label(),
                        format!(
                            "mondrian.effect.shape.stroke_position.{}",
                            position.as_key()
                        ),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "rotation",
            GROUP,
            "旋转",
            PropertyValue::Float(crate::SHAPE_DEFAULT_ROTATION),
            Some(-f64::from(crate::SHAPE_MAX_ROTATION)),
            Some(f64::from(crate::SHAPE_MAX_ROTATION)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "opacity",
            GROUP,
            "不透明度",
            PropertyValue::Float(crate::SHAPE_DEFAULT_OPACITY),
            Some(f64::from(crate::SHAPE_MIN_OPACITY)),
            Some(f64::from(crate::SHAPE_MAX_OPACITY)),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "boolean_mode",
            GROUP,
            "布尔模式",
            crate::ShapeBooleanMode::Add.as_key(),
            crate::ShapeBooleanMode::ALL
                .iter()
                .map(|mode| {
                    ParameterEnumOption::new(
                        mode.as_key(),
                        mode.label(),
                        format!("mondrian.effect.shape.boolean_mode.{}", mode.as_key()),
                    )
                })
                .collect(),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let size_id = builtin_parameter_id(effect_type, "size");
        let position_id = builtin_parameter_id(effect_type, "position");
        let shape_type_id = builtin_parameter_id(effect_type, "shape_type");
        let fill_colour_id = builtin_parameter_id(effect_type, "fill_colour");
        let stroke_colour_id = builtin_parameter_id(effect_type, "stroke_colour");
        let stroke_position_id = builtin_parameter_id(effect_type, "stroke_position");
        let boolean_mode_id = builtin_parameter_id(effect_type, "boolean_mode");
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
                    Some(_) => Err(invalid(format!("形状的参数 {parameter} 必须是数值"))),
                    None => Ok(fallback),
                }
            }
            fn read_vec2(
                effect: &EffectNode,
                context: EffectEvalContext,
                invalid: &dyn Fn(String) -> EffectGraphBuildError,
                id: &ParameterId,
                name: &str,
                fallback: [f32; 2],
            ) -> Result<[f32; 2], EffectGraphBuildError> {
                match effect.evaluate_parameter(id, context.time) {
                    Some(PropertyValue::Vec2(value)) => Ok([value.x, value.y]),
                    Some(_) => Err(invalid(format!("形状的{name}必须是二维坐标"))),
                    None => Ok(fallback),
                }
            }
            fn read_colour(
                effect: &EffectNode,
                context: EffectEvalContext,
                invalid: &dyn Fn(String) -> EffectGraphBuildError,
                id: &ParameterId,
                name: &str,
                fallback: [f32; 4],
            ) -> Result<[f32; 4], EffectGraphBuildError> {
                match effect.evaluate_parameter(id, context.time) {
                    Some(PropertyValue::Color(value)) => Ok([value.r, value.g, value.b, value.a]),
                    Some(_) => Err(invalid(format!("形状的{name}必须是颜色值"))),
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
                        None => Err(invalid(format!("形状的{name}没有对应的菜单项 {key}"))),
                    },
                    Some(_) => Err(invalid(format!("形状的{name}必须是菜单项"))),
                    None => Ok(None),
                }
            }
            let defaults = crate::ShapeParameters::default();
            let mut parameters = defaults;
            parameters.size =
                read_vec2(effect, context, &invalid, &size_id, "大小", defaults.size)?;
            parameters.position = read_vec2(
                effect,
                context,
                &invalid,
                &position_id,
                "位置",
                defaults.position,
            )?;
            if let Some(value) = read_enum(
                effect,
                context,
                &invalid,
                &shape_type_id,
                "形状类型",
                crate::ShapeKind::from_key,
            )? {
                parameters.shape_type = value;
            }
            parameters.corner_radius = read(
                effect,
                context,
                &invalid,
                "corner_radius",
                defaults.corner_radius,
            )?;
            parameters.vertices = read(effect, context, &invalid, "vertices", defaults.vertices)?;
            parameters.inner_ratio = read(
                effect,
                context,
                &invalid,
                "inner_ratio",
                defaults.inner_ratio,
            )?;
            parameters.fill_colour = read_colour(
                effect,
                context,
                &invalid,
                &fill_colour_id,
                "填充颜色",
                defaults.fill_colour,
            )?;
            parameters.fill_opacity = read(
                effect,
                context,
                &invalid,
                "fill_opacity",
                defaults.fill_opacity,
            )?;
            parameters.stroke_width = read(
                effect,
                context,
                &invalid,
                "stroke_width",
                defaults.stroke_width,
            )?;
            parameters.stroke_colour = read_colour(
                effect,
                context,
                &invalid,
                &stroke_colour_id,
                "描边颜色",
                defaults.stroke_colour,
            )?;
            if let Some(value) = read_enum(
                effect,
                context,
                &invalid,
                &stroke_position_id,
                "描边位置",
                crate::ShapeStrokePosition::from_key,
            )? {
                parameters.stroke_position = value;
            }
            parameters.rotation = read(effect, context, &invalid, "rotation", defaults.rotation)?;
            parameters.opacity = read(effect, context, &invalid, "opacity", defaults.opacity)?;
            if let Some(value) = read_enum(
                effect,
                context,
                &invalid,
                &boolean_mode_id,
                "布尔模式",
                crate::ShapeBooleanMode::from_key,
            )? {
                parameters.boolean_mode = value;
            }
            let grade = crate::ShapeGrade::new(parameters).map_err(|error| {
                invalid(format!("形状的参数 {} 超出文档范围", error.parameter()))
            })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Shape { grade });
            }
            Ok(())
        })
    }),
};
