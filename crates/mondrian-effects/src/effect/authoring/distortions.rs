//! Property schemas and graph factories for distortions.

use super::*;

pub(super) static TWIRL: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "angle",
            "旋转扭曲",
            "角度",
            PropertyValue::Float(0.0),
            Some(-f64::from(crate::TWIRL_MAX_ANGLE_DEGREES)),
            Some(f64::from(crate::TWIRL_MAX_ANGLE_DEGREES)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "radius",
            "旋转扭曲",
            "旋转扭曲半径",
            PropertyValue::Float(30.0),
            Some(crate::TWIRL_MIN_RADIUS_PERCENT as f64),
            Some(crate::TWIRL_MAX_RADIUS_PERCENT as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "centre_x",
            "旋转扭曲",
            "中心 X",
            PropertyValue::Float(128.0),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "centre_y",
            "旋转扭曲",
            "中心 Y",
            PropertyValue::Float(128.0),
            None,
            None,
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let angle_id = builtin_parameter_id(effect_type, "angle");
        let radius_id = builtin_parameter_id(effect_type, "radius");
        let centre_x_id = builtin_parameter_id(effect_type, "centre_x");
        let centre_y_id = builtin_parameter_id(effect_type, "centre_y");
        Arc::new(move |effect, context, graph| {
            let angle = effect.evaluate_f32_parameter(&angle_id, context.time, 0.0);
            let radius = effect.evaluate_f32_parameter(&radius_id, context.time, 30.0);
            let centre_x = effect.evaluate_f32_parameter(&centre_x_id, context.time, 128.0);
            let centre_y = effect.evaluate_f32_parameter(&centre_y_id, context.time, 128.0);
            let grade = crate::TwirlGrade::new(angle, radius, [centre_x, centre_y]);
            let Ok(mut grade) = grade else {
                return Err(EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: "twirl angle, radius or centre is outside the declared range"
                        .to_owned(),
                });
            };
            if let Some(grid) = reference_grid(effect, TWIRL_GRID)? {
                grade = grade.with_reference_grid(grid).map_err(|_| {
                    EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "twirl reference grid requires two positive dimensions".to_owned(),
                    }
                })?;
            }
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Twirl { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static SPHERIZE: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "radius",
            "球面化",
            "半径",
            PropertyValue::Float(0.0),
            Some(crate::SPHERIZE_MIN_RADIUS_PIXELS as f64),
            Some(crate::SPHERIZE_MAX_RADIUS_PIXELS as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "centre_x",
            "球面化",
            "中心 X",
            PropertyValue::Float(128.0),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "centre_y",
            "球面化",
            "中心 Y",
            PropertyValue::Float(128.0),
            None,
            None,
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let radius_id = builtin_parameter_id(effect_type, "radius");
        let centre_x_id = builtin_parameter_id(effect_type, "centre_x");
        let centre_y_id = builtin_parameter_id(effect_type, "centre_y");
        Arc::new(move |effect, context, graph| {
            let radius = effect.evaluate_f32_parameter(&radius_id, context.time, 0.0);
            let centre_x = effect.evaluate_f32_parameter(&centre_x_id, context.time, 128.0);
            let centre_y = effect.evaluate_f32_parameter(&centre_y_id, context.time, 128.0);
            let grade = crate::SpherizeGrade::new(radius, [centre_x, centre_y]);
            let Ok(mut grade) = grade else {
                return Err(EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: "spherize radius or centre is outside the declared range".to_owned(),
                });
            };
            if let Some(grid) = reference_grid(effect, SPHERIZE_GRID)? {
                grade = grade.with_reference_grid(grid).map_err(|_| {
                    EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "spherize reference grid requires two positive dimensions"
                            .to_owned(),
                    }
                })?;
            }
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Spherize { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static POLAR_COORDINATES: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_enum_property(
            properties,
            effect_type,
            "conversion",
            "极坐标",
            "转换类型",
            "rect_to_polar",
            vec![
                ParameterEnumOption::new(
                    "rect_to_polar",
                    "直角坐标转极坐标",
                    "mondrian.effect.polar_coordinates.conversion.rect_to_polar",
                ),
                ParameterEnumOption::new(
                    "polar_to_rect",
                    "极坐标转直角坐标",
                    "mondrian.effect.polar_coordinates.conversion.polar_to_rect",
                ),
            ],
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "interpolation",
            "极坐标",
            "插值",
            "bilinear",
            vec![
                ParameterEnumOption::new(
                    "nearest",
                    "最近像素",
                    "mondrian.effect.polar_coordinates.interpolation.nearest",
                ),
                ParameterEnumOption::new(
                    "bilinear",
                    "双线性",
                    "mondrian.effect.polar_coordinates.interpolation.bilinear",
                ),
            ],
        );
    },
    factory: Factory::Frame(|effect_type| {
        let conversion_id = builtin_parameter_id(effect_type, "conversion");
        let interpolation_id = builtin_parameter_id(effect_type, "interpolation");
        Arc::new(move |effect, context, graph| {
            let conversion = match effect.evaluate_parameter(&conversion_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::PolarConversion::from_key(&key)
                    .ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: format!(
                            "polar coordinates conversion {key} is not a declared option"
                        ),
                    })?,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "polar coordinates conversion must be an enumeration".to_owned(),
                    })
                }
                None => crate::PolarConversion::RectToPolar,
            };
            let interpolation = match effect.evaluate_parameter(&interpolation_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::PolarInterpolation::from_key(&key)
                    .ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: format!(
                            "polar coordinates interpolation {key} is not a declared option"
                        ),
                    })?,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "polar coordinates interpolation must be an enumeration".to_owned(),
                    })
                }
                None => crate::PolarInterpolation::Bilinear,
            };
            // Both directions always reinterpret the frame, so the node is
            // always kept instead of being dropped as an identity.
            graph.append_unary(EffectRenderOp::PolarCoordinates {
                grade: crate::PolarCoordinatesGrade::new(conversion, interpolation),
            });
            Ok(())
        })
    }),
};

pub(super) static LENS_DISTORTION: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "fov",
            "镜头畸变",
            "视场 (FOV)",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(180.0),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "centre_x",
            "镜头畸变",
            "视图中心 X",
            PropertyValue::Float(128.0),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "centre_y",
            "镜头畸变",
            "视图中心 Y",
            PropertyValue::Float(128.0),
            None,
            None,
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "invert",
            "镜头畸变",
            "反转镜头扭曲",
            "off",
            vec![
                ParameterEnumOption::new(
                    "off",
                    "关闭",
                    "mondrian.effect.lens_distortion.invert.off",
                ),
                ParameterEnumOption::new("on", "开启", "mondrian.effect.lens_distortion.invert.on"),
            ],
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "fov_direction",
            "镜头畸变",
            "FOV 方向",
            "diagonal",
            vec![
                ParameterEnumOption::new(
                    "horizontal",
                    "水平",
                    "mondrian.effect.lens_distortion.direction.horizontal",
                ),
                ParameterEnumOption::new(
                    "vertical",
                    "垂直",
                    "mondrian.effect.lens_distortion.direction.vertical",
                ),
                ParameterEnumOption::new(
                    "diagonal",
                    "对角线",
                    "mondrian.effect.lens_distortion.direction.diagonal",
                ),
            ],
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "best_pixels",
            "镜头畸变",
            "最佳像素",
            "off",
            vec![
                ParameterEnumOption::new(
                    "off",
                    "关闭",
                    "mondrian.effect.lens_distortion.best_pixels.off",
                ),
                ParameterEnumOption::new(
                    "on",
                    "开启",
                    "mondrian.effect.lens_distortion.best_pixels.on",
                ),
            ],
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "resize",
            "镜头畸变",
            "调整大小",
            "none",
            vec![
                ParameterEnumOption::new(
                    "none",
                    "不变",
                    "mondrian.effect.lens_distortion.resize.none",
                ),
                ParameterEnumOption::new(
                    "expand",
                    "扩大",
                    "mondrian.effect.lens_distortion.resize.expand",
                ),
                ParameterEnumOption::new(
                    "contract",
                    "收缩",
                    "mondrian.effect.lens_distortion.resize.contract",
                ),
                ParameterEnumOption::new(
                    "auto",
                    "自动",
                    "mondrian.effect.lens_distortion.resize.auto",
                ),
            ],
        );
    },
    factory: Factory::Frame(|effect_type| {
        let fov_id = builtin_parameter_id(effect_type, "fov");
        let centre_x_id = builtin_parameter_id(effect_type, "centre_x");
        let centre_y_id = builtin_parameter_id(effect_type, "centre_y");
        let invert_id = builtin_parameter_id(effect_type, "invert");
        let direction_id = builtin_parameter_id(effect_type, "fov_direction");
        let best_pixels_id = builtin_parameter_id(effect_type, "best_pixels");
        let resize_id = builtin_parameter_id(effect_type, "resize");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key().to_string(),
                effect_id: effect.id,
                reason,
            };
            let toggle = |parameter_id: &ParameterId, name: &str, fallback: bool| {
                let Some(value) = effect.evaluate_parameter(parameter_id, context.time) else {
                    return Ok(fallback);
                };
                match value {
                    PropertyValue::Enum(key) => match key.as_str() {
                        "on" => Ok(true),
                        "off" => Ok(false),
                        _ => Err(EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: format!(
                                "lens distortion {name} {key} is not a declared option"
                            ),
                        }),
                    },
                    _ => Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: format!("lens distortion {name} must be an enum option"),
                    }),
                }
            };
            let invert = toggle(&invert_id, "invert", false)?;
            let best_pixels = toggle(&best_pixels_id, "best pixels", false)?;
            let direction = match effect.evaluate_parameter(&direction_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::LensDistortionDirection::from_key(&key)
                    .ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: format!("lens distortion direction {key} is not a declared option"),
                    })?,
                None => crate::LensDistortionDirection::Diagonal,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "lens distortion direction must be an enum option".to_string(),
                    })
                }
            };
            let resize = match effect.evaluate_parameter(&resize_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::LensDistortionResize::from_key(&key)
                    .ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: format!("lens distortion resize {key} is not a declared option"),
                    })?,
                None => crate::LensDistortionResize::None,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "lens distortion resize must be an enum option".to_string(),
                    })
                }
            };
            let mut grade = crate::LensDistortionGrade::new(
                effect.evaluate_f32_parameter(&fov_id, context.time, 0.0),
                invert,
                direction,
                [
                    effect.evaluate_f32_parameter(&centre_x_id, context.time, 128.0),
                    effect.evaluate_f32_parameter(&centre_y_id, context.time, 128.0),
                ],
                best_pixels,
                resize,
            )
            .map_err(|error| invalid(error.to_string()))?;
            if let Some(grid) = reference_grid(effect, LENS_GRID)? {
                grade =
                    grade.with_reference_grid(grid).map_err(|error| invalid(error.to_string()))?;
            }
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::LensDistortion { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static RIPPLE: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "radius",
            "波纹",
            "半径",
            PropertyValue::Float(0.0),
            Some(crate::RIPPLE_MIN_RADIUS_PERCENT as f64),
            Some(crate::RIPPLE_MAX_RADIUS_PERCENT as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "centre_x",
            "波纹",
            "波纹中心 X",
            PropertyValue::Float(128.0),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "centre_y",
            "波纹",
            "波纹中心 Y",
            PropertyValue::Float(128.0),
            None,
            None,
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "wave_type",
            "波纹",
            "波形类型",
            crate::RippleType::Asymmetric.as_key(),
            vec![
                ParameterEnumOption::new(
                    "asymmetric",
                    "非对称",
                    "mondrian.effect.ripple.wave_type.asymmetric",
                ),
                ParameterEnumOption::new(
                    "symmetric",
                    "对称",
                    "mondrian.effect.ripple.wave_type.symmetric",
                ),
            ],
        );
        define_builtin_property(
            properties,
            effect_type,
            "wave_speed",
            "波纹",
            "波速（周/秒）",
            PropertyValue::Float(1.0),
            Some(-(crate::RIPPLE_MAX_WAVE_SPEED as f64)),
            Some(crate::RIPPLE_MAX_WAVE_SPEED as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "wave_width",
            "波纹",
            "波长",
            PropertyValue::Float(20.0),
            Some(crate::RIPPLE_MIN_WAVE_WIDTH as f64),
            Some(crate::RIPPLE_MAX_WAVE_WIDTH as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "wave_height",
            "波纹",
            "波高",
            PropertyValue::Float(20.0),
            Some(0.0),
            Some(crate::RIPPLE_MAX_WAVE_HEIGHT as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "phase",
            "波纹",
            "波纹相位（周）",
            PropertyValue::Float(0.0),
            None,
            None,
            Some(0.01),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let radius_id = builtin_parameter_id(effect_type, "radius");
        let centre_x_id = builtin_parameter_id(effect_type, "centre_x");
        let centre_y_id = builtin_parameter_id(effect_type, "centre_y");
        let wave_type_id = builtin_parameter_id(effect_type, "wave_type");
        let wave_speed_id = builtin_parameter_id(effect_type, "wave_speed");
        let wave_width_id = builtin_parameter_id(effect_type, "wave_width");
        let wave_height_id = builtin_parameter_id(effect_type, "wave_height");
        let phase_id = builtin_parameter_id(effect_type, "phase");
        Arc::new(move |effect, context, graph| {
            let wave_type = match effect.evaluate_parameter(&wave_type_id, context.time) {
                Some(PropertyValue::Enum(key)) => match crate::RippleType::from_key(&key) {
                    Some(wave_type) => wave_type,
                    None => {
                        return Err(EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key().to_string(),
                            effect_id: effect.id,
                            reason: format!("ripple wave type {key} is not a declared option"),
                        })
                    }
                },
                None => crate::RippleType::Asymmetric,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key().to_string(),
                        effect_id: effect.id,
                        reason: "ripple wave type must be an enum".to_string(),
                    })
                }
            };
            let wave_speed = crate::validate_wave_speed(effect.evaluate_f32_parameter(
                &wave_speed_id,
                context.time,
                1.0,
            ))
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key().to_string(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            // The wave speed is measured in turns per second, so the frame
            // time is folded into the phase here instead of in the kernel.
            let phase = crate::ripple_phase_turns(
                effect.evaluate_f32_parameter(&phase_id, context.time, 0.0),
                wave_speed,
                context.time.to_f64(),
            );
            let mut grade = crate::RippleGrade::new(
                effect.evaluate_f32_parameter(&radius_id, context.time, 0.0),
                [
                    effect.evaluate_f32_parameter(&centre_x_id, context.time, 128.0),
                    effect.evaluate_f32_parameter(&centre_y_id, context.time, 128.0),
                ],
                wave_type,
                effect.evaluate_f32_parameter(&wave_width_id, context.time, 20.0),
                effect.evaluate_f32_parameter(&wave_height_id, context.time, 20.0),
                phase as f32,
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key().to_string(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            if let Some(grid) = reference_grid(effect, RIPPLE_GRID)? {
                grade = grade.with_reference_grid(grid).ok_or_else(|| {
                    EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "invalid ripple reference grid".to_owned(),
                    }
                })?;
            }
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Ripple { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static WAVE_WARP: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_enum_property(
            properties,
            effect_type,
            "wave_type",
            "波形变形",
            "波浪类型",
            crate::WaveType::Sine.as_key(),
            vec![
                ParameterEnumOption::new(
                    "sine",
                    "正弦",
                    "mondrian.effect.wave_warp.wave_type.sine",
                ),
                ParameterEnumOption::new(
                    "square",
                    "方形",
                    "mondrian.effect.wave_warp.wave_type.square",
                ),
                ParameterEnumOption::new(
                    "triangle",
                    "三角形",
                    "mondrian.effect.wave_warp.wave_type.triangle",
                ),
                ParameterEnumOption::new(
                    "sawtooth",
                    "锯齿波",
                    "mondrian.effect.wave_warp.wave_type.sawtooth",
                ),
                ParameterEnumOption::new(
                    "circle",
                    "圆形",
                    "mondrian.effect.wave_warp.wave_type.circle",
                ),
                ParameterEnumOption::new(
                    "semicircle",
                    "半圆形",
                    "mondrian.effect.wave_warp.wave_type.semicircle",
                ),
                ParameterEnumOption::new(
                    "non_circle",
                    "非圆形",
                    "mondrian.effect.wave_warp.wave_type.non_circle",
                ),
                ParameterEnumOption::new(
                    "noise",
                    "噪声",
                    "mondrian.effect.wave_warp.wave_type.noise",
                ),
                ParameterEnumOption::new(
                    "smooth_noise",
                    "平滑噪声",
                    "mondrian.effect.wave_warp.wave_type.smooth_noise",
                ),
            ],
        );
        define_builtin_property(
            properties,
            effect_type,
            "wave_height",
            "波形变形",
            "波形高度",
            PropertyValue::Float(10.0),
            Some(crate::WAVE_WARP_MIN_HEIGHT as f64),
            Some(crate::WAVE_WARP_MAX_HEIGHT as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "wave_width",
            "波形变形",
            "波形宽度",
            PropertyValue::Float(40.0),
            Some(crate::WAVE_WARP_MIN_WIDTH as f64),
            Some(crate::WAVE_WARP_MAX_WIDTH as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "direction",
            "波形变形",
            "方向",
            PropertyValue::Float(90.0),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "wave_speed",
            "波形变形",
            "波形速度",
            PropertyValue::Float(1.0),
            Some(-(crate::WAVE_WARP_MAX_SPEED as f64)),
            Some(crate::WAVE_WARP_MAX_SPEED as f64),
            Some(0.1),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "pin",
            "波形变形",
            "固定",
            crate::WavePin::None.as_key(),
            vec![
                ParameterEnumOption::new("none", "无", "mondrian.effect.wave_warp.pin.none"),
                ParameterEnumOption::new(
                    "all_edges",
                    "所有边缘",
                    "mondrian.effect.wave_warp.pin.all_edges",
                ),
                ParameterEnumOption::new("center", "中心", "mondrian.effect.wave_warp.pin.center"),
                ParameterEnumOption::new(
                    "left_edge",
                    "左边缘",
                    "mondrian.effect.wave_warp.pin.left_edge",
                ),
                ParameterEnumOption::new(
                    "top_edge",
                    "上边缘",
                    "mondrian.effect.wave_warp.pin.top_edge",
                ),
                ParameterEnumOption::new(
                    "right_edge",
                    "右边缘",
                    "mondrian.effect.wave_warp.pin.right_edge",
                ),
                ParameterEnumOption::new(
                    "bottom_edge",
                    "下边缘",
                    "mondrian.effect.wave_warp.pin.bottom_edge",
                ),
                ParameterEnumOption::new(
                    "horizontal_edges",
                    "水平边缘",
                    "mondrian.effect.wave_warp.pin.horizontal_edges",
                ),
                ParameterEnumOption::new(
                    "vertical_edges",
                    "垂直边缘",
                    "mondrian.effect.wave_warp.pin.vertical_edges",
                ),
            ],
        );
        define_builtin_property(
            properties,
            effect_type,
            "phase",
            "波形变形",
            "相位",
            PropertyValue::Float(0.0),
            Some(-(crate::WAVE_WARP_MAX_PHASE_DEGREES as f64)),
            Some(crate::WAVE_WARP_MAX_PHASE_DEGREES as f64),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "quality",
            "波形变形",
            "消除锯齿（最佳品质）",
            crate::WaveQuality::Low.as_key(),
            vec![
                ParameterEnumOption::new("low", "低", "mondrian.effect.wave_warp.quality.low"),
                ParameterEnumOption::new(
                    "normal",
                    "标准",
                    "mondrian.effect.wave_warp.quality.normal",
                ),
                ParameterEnumOption::new("high", "高", "mondrian.effect.wave_warp.quality.high"),
            ],
        );
    },
    factory: Factory::Frame(|effect_type| {
        let wave_type_id = builtin_parameter_id(effect_type, "wave_type");
        let wave_height_id = builtin_parameter_id(effect_type, "wave_height");
        let wave_width_id = builtin_parameter_id(effect_type, "wave_width");
        let direction_id = builtin_parameter_id(effect_type, "direction");
        let wave_speed_id = builtin_parameter_id(effect_type, "wave_speed");
        let pin_id = builtin_parameter_id(effect_type, "pin");
        let phase_id = builtin_parameter_id(effect_type, "phase");
        let quality_id = builtin_parameter_id(effect_type, "quality");
        Arc::new(move |effect, context, graph| {
            let wave_type = match effect.evaluate_parameter(&wave_type_id, context.time) {
                Some(PropertyValue::Enum(key)) => match crate::WaveType::from_key(&key) {
                    Some(wave_type) => wave_type,
                    None => {
                        return Err(EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key().to_string(),
                            effect_id: effect.id,
                            reason: format!("wave warp wave type {key} is not a declared option"),
                        })
                    }
                },
                None => crate::WaveType::Sine,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key().to_string(),
                        effect_id: effect.id,
                        reason: "wave warp wave type must be an enum".to_string(),
                    })
                }
            };
            let pin = match effect.evaluate_parameter(&pin_id, context.time) {
                Some(PropertyValue::Enum(key)) => match crate::WavePin::from_key(&key) {
                    Some(pin) => pin,
                    None => {
                        return Err(EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key().to_string(),
                            effect_id: effect.id,
                            reason: format!("wave warp pin {key} is not a declared option"),
                        })
                    }
                },
                None => crate::WavePin::None,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key().to_string(),
                        effect_id: effect.id,
                        reason: "wave warp pin must be an enum".to_string(),
                    })
                }
            };
            let quality = match effect.evaluate_parameter(&quality_id, context.time) {
                Some(PropertyValue::Enum(key)) => match crate::WaveQuality::from_key(&key) {
                    Some(quality) => quality,
                    None => {
                        return Err(EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key().to_string(),
                            effect_id: effect.id,
                            reason: format!("wave warp quality {key} is not a declared option"),
                        })
                    }
                },
                None => crate::WaveQuality::Low,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key().to_string(),
                        effect_id: effect.id,
                        reason: "wave warp quality must be an enum".to_string(),
                    })
                }
            };
            let wave_speed = crate::validate_wave_warp_speed(effect.evaluate_f32_parameter(
                &wave_speed_id,
                context.time,
                1.0,
            ))
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key().to_string(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            let phase = crate::wave_warp::travelling_phase(
                effect.evaluate_f32_parameter(&phase_id, context.time, 0.0),
                wave_speed,
                context.time.to_f64(),
            );
            let grade = crate::WaveWarpGrade::new(
                wave_type,
                effect.evaluate_f32_parameter(&wave_height_id, context.time, 10.0),
                effect.evaluate_f32_parameter(&wave_width_id, context.time, 40.0),
                effect.evaluate_f32_parameter(&direction_id, context.time, 90.0),
                phase,
                pin,
                quality,
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key().to_string(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::WaveWarp { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static BULGE: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "radius_x",
            "凸出",
            "水平半径",
            PropertyValue::Float(50.0),
            Some(crate::BULGE_MIN_RADIUS_PIXELS as f64),
            Some(crate::BULGE_MAX_RADIUS_PIXELS as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "radius_y",
            "凸出",
            "垂直半径",
            PropertyValue::Float(50.0),
            Some(crate::BULGE_MIN_RADIUS_PIXELS as f64),
            Some(crate::BULGE_MAX_RADIUS_PIXELS as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "centre_x",
            "凸出",
            "中心 X",
            PropertyValue::Float(128.0),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "centre_y",
            "凸出",
            "中心 Y",
            PropertyValue::Float(128.0),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "height",
            "凸出",
            "凸出高度",
            PropertyValue::Float(1.0),
            Some(crate::BULGE_MIN_HEIGHT as f64),
            Some(crate::BULGE_MAX_HEIGHT as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "taper_radius",
            "凸出",
            "锥形半径",
            PropertyValue::Float(0.0),
            Some(crate::BULGE_MIN_TAPER_PIXELS as f64),
            Some(crate::BULGE_MAX_TAPER_PIXELS as f64),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "antialias",
            "凸出",
            "消除锯齿",
            "off",
            vec![
                ParameterEnumOption::new("off", "关闭", "mondrian.effect.bulge.antialias.off"),
                ParameterEnumOption::new("on", "开启", "mondrian.effect.bulge.antialias.on"),
            ],
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "pinned",
            "凸出",
            "固定",
            "off",
            vec![
                ParameterEnumOption::new("off", "关闭", "mondrian.effect.bulge.pinned.off"),
                ParameterEnumOption::new("on", "开启", "mondrian.effect.bulge.pinned.on"),
            ],
        );
    },
    factory: Factory::Frame(|effect_type| {
        let radius_x_id = builtin_parameter_id(effect_type, "radius_x");
        let radius_y_id = builtin_parameter_id(effect_type, "radius_y");
        let centre_x_id = builtin_parameter_id(effect_type, "centre_x");
        let centre_y_id = builtin_parameter_id(effect_type, "centre_y");
        let height_id = builtin_parameter_id(effect_type, "height");
        let taper_id = builtin_parameter_id(effect_type, "taper_radius");
        let antialias_id = builtin_parameter_id(effect_type, "antialias");
        let pinned_id = builtin_parameter_id(effect_type, "pinned");
        Arc::new(move |effect, context, graph| {
            let toggle = |parameter_id: &ParameterId, name: &str| {
                let Some(value) = effect.evaluate_parameter(parameter_id, context.time) else {
                    return Ok(false);
                };
                match value {
                    PropertyValue::Enum(key) => Ok(key == "on"),
                    _ => Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key().to_string(),
                        effect_id: effect.id,
                        reason: format!("bulge {name} must be a declared option"),
                    }),
                }
            };
            let grade = crate::BulgeGrade::new(
                [
                    effect.evaluate_f32_parameter(&radius_x_id, context.time, 50.0),
                    effect.evaluate_f32_parameter(&radius_y_id, context.time, 50.0),
                ],
                [
                    effect.evaluate_f32_parameter(&centre_x_id, context.time, 128.0),
                    effect.evaluate_f32_parameter(&centre_y_id, context.time, 128.0),
                ],
                effect.evaluate_f32_parameter(&height_id, context.time, 1.0),
                effect.evaluate_f32_parameter(&taper_id, context.time, 0.0),
                toggle(&antialias_id, "antialias")?,
                toggle(&pinned_id, "pinned")?,
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key().to_string(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Bulge { grade });
            }
            Ok(())
        })
    }),
};

const SPLIT_OPENING: &str = "split_opening_v1";
const SPLIT_ACTUAL: &str = "actual";

pub(super) fn initialize_split(
    effect: &mut EffectNode,
    geometry: Option<EffectProjectGeometry>,
) -> Result<(), EffectDefinitionError> {
    let Some(grid) = geometry else {
        effect.params[SPLIT_OPENING] = serde_json::json!(SPLIT_ACTUAL);
        return Ok(());
    };
    let invalid = |reason| EffectDefinitionError::InvalidProjectProperties {
        effect_key: effect.effect_type.key(),
        reason,
    };
    for (key, coord) in [
        ("point_a_x", grid.width() as f32 * 0.25 - 0.5),
        ("point_b_x", grid.width() as f32 * 0.75 - 0.5),
        ("point_a_y", grid.height() as f32 * 0.5 - 0.5),
        ("point_b_y", grid.height() as f32 * 0.5 - 0.5),
    ] {
        if coord.abs() > crate::SPLIT_MAX_COORDINATE {
            return Err(invalid("project exceeds split coordinate range".to_owned()));
        }
        effect
            .properties
            .set_static_value(
                &effect.effect_type.property_path(key),
                PropertyValue::Float(coord),
            )
            .map_err(|error| invalid(error.to_string()))?;
    }
    effect.params[SPLIT_OPENING] = serde_json::json!([grid.width(), grid.height()]);
    Ok(())
}

pub(super) static SPLIT: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "point_a_x",
            "分离",
            "分离线起点 X",
            PropertyValue::Float(64.0),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "point_a_y",
            "分离",
            "分离线起点 Y",
            PropertyValue::Float(128.0),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "point_b_x",
            "分离",
            "分离线终点 X",
            PropertyValue::Float(192.0),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "point_b_y",
            "分离",
            "分离线终点 Y",
            PropertyValue::Float(128.0),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "split",
            "分离",
            "分离量",
            PropertyValue::Float(0.0),
            Some(crate::SPLIT_MIN_PIXELS as f64),
            Some(crate::SPLIT_MAX_PIXELS as f64),
            Some(0.1),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let point_a_x_id = builtin_parameter_id(effect_type, "point_a_x");
        let point_a_y_id = builtin_parameter_id(effect_type, "point_a_y");
        let point_b_x_id = builtin_parameter_id(effect_type, "point_b_x");
        let point_b_y_id = builtin_parameter_id(effect_type, "point_b_y");
        let split_id = builtin_parameter_id(effect_type, "split");
        Arc::new(move |effect, context, graph| {
            let point_a = [
                effect.evaluate_f32_parameter(&point_a_x_id, context.time, 64.0),
                effect.evaluate_f32_parameter(&point_a_y_id, context.time, 128.0),
            ];
            let point_b = [
                effect.evaluate_f32_parameter(&point_b_x_id, context.time, 192.0),
                effect.evaluate_f32_parameter(&point_b_y_id, context.time, 128.0),
            ];
            let split = effect.evaluate_f32_parameter(&split_id, context.time, 0.0);
            let invalid = |reason| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let grade = match effect.params.get(SPLIT_OPENING) {
                None => crate::SplitGrade::new(point_a, point_b, split),
                Some(value) if value.as_str() == Some(SPLIT_ACTUAL) => {
                    crate::SplitGrade::opening(point_a, point_b, split)
                }
                Some(_) => {
                    let grid = reference_grid(effect, SPLIT_OPENING)?
                        .filter(|grid| !grid.contains(&0))
                        .ok_or_else(|| {
                            invalid("split requires a positive reference grid".to_owned())
                        })?;
                    crate::SplitGrade::opening(point_a, point_b, split)
                        .and_then(|g| g.with_reference_grid(grid))
                }
            }
            .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Split { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static TURBULENT_DISPLACE: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_enum_property(
            properties,
            effect_type,
            "displacement",
            "湍流置换",
            "置换",
            crate::DisplacementType::Turbulent.as_key(),
            vec![
                ParameterEnumOption::new(
                    "turbulent",
                    "湍流",
                    "mondrian.effect.turbulent_displace.displacement.turbulent",
                ),
                ParameterEnumOption::new(
                    "bulge",
                    "凸出",
                    "mondrian.effect.turbulent_displace.displacement.bulge",
                ),
                ParameterEnumOption::new(
                    "twist",
                    "扭转",
                    "mondrian.effect.turbulent_displace.displacement.twist",
                ),
                ParameterEnumOption::new(
                    "turbulent_smoother",
                    "湍流较平滑",
                    "mondrian.effect.turbulent_displace.displacement.turbulent_smoother",
                ),
                ParameterEnumOption::new(
                    "bulge_smoother",
                    "凸出较平滑",
                    "mondrian.effect.turbulent_displace.displacement.bulge_smoother",
                ),
                ParameterEnumOption::new(
                    "twist_smoother",
                    "扭转较平滑",
                    "mondrian.effect.turbulent_displace.displacement.twist_smoother",
                ),
                ParameterEnumOption::new(
                    "vertical",
                    "垂直置换",
                    "mondrian.effect.turbulent_displace.displacement.vertical",
                ),
                ParameterEnumOption::new(
                    "horizontal",
                    "水平置换",
                    "mondrian.effect.turbulent_displace.displacement.horizontal",
                ),
                ParameterEnumOption::new(
                    "cross",
                    "交叉置换",
                    "mondrian.effect.turbulent_displace.displacement.cross",
                ),
            ],
        );
        define_builtin_property(
            properties,
            effect_type,
            "amount",
            "湍流置换",
            "数量",
            PropertyValue::Float(50.0),
            Some(crate::TURBULENT_MIN_AMOUNT as f64),
            Some(crate::TURBULENT_MAX_AMOUNT as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "size",
            "湍流置换",
            "大小",
            PropertyValue::Float(100.0),
            Some(crate::TURBULENT_MIN_SIZE as f64),
            Some(crate::TURBULENT_MAX_SIZE as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "offset_x",
            "湍流置换",
            "偏移 X",
            PropertyValue::Float(128.0),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "offset_y",
            "湍流置换",
            "偏移 Y",
            PropertyValue::Float(128.0),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "complexity",
            "湍流置换",
            "复杂度",
            PropertyValue::Int(1),
            Some(crate::TURBULENT_MIN_COMPLEXITY as f64),
            Some(crate::TURBULENT_MAX_COMPLEXITY as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "evolution",
            "湍流置换",
            "演化",
            PropertyValue::Float(0.0),
            None,
            None,
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "cycle_evolution",
            "湍流置换",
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
            "湍流置换",
            "循环",
            PropertyValue::Int(1),
            Some(crate::TURBULENT_MIN_CYCLE as f64),
            Some(crate::TURBULENT_MAX_CYCLE as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "random_seed",
            "湍流置换",
            "随机种子",
            PropertyValue::Int(0),
            Some(0.0),
            Some(crate::TURBULENT_MAX_RANDOM_SEED as f64),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "pin",
            "湍流置换",
            "固定",
            crate::DisplacePin::None.as_key(),
            vec![
                ParameterEnumOption::new(
                    "none",
                    "无",
                    "mondrian.effect.turbulent_displace.pin.none",
                ),
                ParameterEnumOption::new(
                    "all_edges",
                    "所有边缘",
                    "mondrian.effect.turbulent_displace.pin.all_edges",
                ),
                ParameterEnumOption::new(
                    "center",
                    "中心",
                    "mondrian.effect.turbulent_displace.pin.center",
                ),
                ParameterEnumOption::new(
                    "left_edge",
                    "左侧边缘",
                    "mondrian.effect.turbulent_displace.pin.left_edge",
                ),
                ParameterEnumOption::new(
                    "top_edge",
                    "顶部边缘",
                    "mondrian.effect.turbulent_displace.pin.top_edge",
                ),
                ParameterEnumOption::new(
                    "right_edge",
                    "右侧边缘",
                    "mondrian.effect.turbulent_displace.pin.right_edge",
                ),
                ParameterEnumOption::new(
                    "bottom_edge",
                    "底部边缘",
                    "mondrian.effect.turbulent_displace.pin.bottom_edge",
                ),
                ParameterEnumOption::new(
                    "horizontal_edges",
                    "水平边缘",
                    "mondrian.effect.turbulent_displace.pin.horizontal_edges",
                ),
                ParameterEnumOption::new(
                    "vertical_edges",
                    "垂直边缘",
                    "mondrian.effect.turbulent_displace.pin.vertical_edges",
                ),
            ],
        );
        define_builtin_property(
            properties,
            effect_type,
            "resize_layer",
            "湍流置换",
            "调整图层大小",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "antialias",
            "湍流置换",
            "抗锯齿",
            crate::DisplaceAntialias::Low.as_key(),
            vec![
                ParameterEnumOption::new(
                    "low",
                    "低",
                    "mondrian.effect.turbulent_displace.antialias.low",
                ),
                ParameterEnumOption::new(
                    "high",
                    "高",
                    "mondrian.effect.turbulent_displace.antialias.high",
                ),
            ],
        );
    },
    factory: Factory::Frame(|effect_type| {
        let displacement_id = builtin_parameter_id(effect_type, "displacement");
        let amount_id = builtin_parameter_id(effect_type, "amount");
        let size_id = builtin_parameter_id(effect_type, "size");
        let offset_x_id = builtin_parameter_id(effect_type, "offset_x");
        let offset_y_id = builtin_parameter_id(effect_type, "offset_y");
        let complexity_id = builtin_parameter_id(effect_type, "complexity");
        let evolution_id = builtin_parameter_id(effect_type, "evolution");
        let cycle_evolution_id = builtin_parameter_id(effect_type, "cycle_evolution");
        let cycle_id = builtin_parameter_id(effect_type, "cycle");
        let random_seed_id = builtin_parameter_id(effect_type, "random_seed");
        let pin_id = builtin_parameter_id(effect_type, "pin");
        let resize_layer_id = builtin_parameter_id(effect_type, "resize_layer");
        let antialias_id = builtin_parameter_id(effect_type, "antialias");
        Arc::new(move |effect, context, graph| {
            let displacement = match effect.evaluate_parameter(&displacement_id, context.time) {
                Some(PropertyValue::Enum(key)) => match crate::DisplacementType::from_key(&key) {
                    Some(displacement) => displacement,
                    None => {
                        return Err(EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: format!(
                                "turbulent displace displacement {key} is not a declared option"
                            ),
                        })
                    }
                },
                None => crate::DisplacementType::Turbulent,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "turbulent displace displacement must be an enum".to_string(),
                    })
                }
            };
            let pin = match effect.evaluate_parameter(&pin_id, context.time) {
                Some(PropertyValue::Enum(key)) => match crate::DisplacePin::from_key(&key) {
                    Some(pin) => pin,
                    None => {
                        return Err(EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: format!(
                                "turbulent displace pin {key} is not a declared option"
                            ),
                        })
                    }
                },
                None => crate::DisplacePin::None,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "turbulent displace pin must be an enum".to_string(),
                    })
                }
            };
            let antialias = match effect.evaluate_parameter(&antialias_id, context.time) {
                Some(PropertyValue::Enum(key)) => match crate::DisplaceAntialias::from_key(&key) {
                    Some(antialias) => antialias,
                    None => {
                        return Err(EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: format!(
                                "turbulent displace antialias {key} is not a declared option"
                            ),
                        })
                    }
                },
                None => crate::DisplaceAntialias::Low,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "turbulent displace antialias must be an enum".to_string(),
                    })
                }
            };
            let complexity = match effect.evaluate_parameter(&complexity_id, context.time) {
                Some(PropertyValue::Int(value)) => {
                    u32::try_from(value).map_err(|_| EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "turbulent displace complexity must be a non-negative integer"
                            .to_string(),
                    })?
                }
                None => crate::TURBULENT_MIN_COMPLEXITY,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "turbulent displace complexity must be an integer".to_string(),
                    })
                }
            };
            let cycle = match effect.evaluate_parameter(&cycle_id, context.time) {
                Some(PropertyValue::Int(value)) => {
                    u32::try_from(value).map_err(|_| EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "turbulent displace cycle must be a non-negative integer"
                            .to_string(),
                    })?
                }
                None => crate::TURBULENT_MIN_CYCLE,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "turbulent displace cycle must be an integer".to_string(),
                    })
                }
            };
            let random_seed = match effect.evaluate_parameter(&random_seed_id, context.time) {
                Some(PropertyValue::Int(value)) => {
                    u32::try_from(value).map_err(|_| EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "turbulent displace random seed must be a non-negative integer"
                            .to_string(),
                    })?
                }
                None => 0,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "turbulent displace random seed must be an integer".to_string(),
                    })
                }
            };
            let cycle_evolution = match effect.evaluate_parameter(&cycle_evolution_id, context.time)
            {
                Some(PropertyValue::Bool(value)) => value,
                None => false,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "turbulent displace cycle evolution must be a boolean".to_string(),
                    })
                }
            };
            let grade = crate::TurbulentDisplaceGrade::new(
                displacement,
                effect.evaluate_f32_parameter(&amount_id, context.time, 50.0),
                effect.evaluate_f32_parameter(&size_id, context.time, 100.0),
                [
                    effect.evaluate_f32_parameter(&offset_x_id, context.time, 128.0),
                    effect.evaluate_f32_parameter(&offset_y_id, context.time, 128.0),
                ],
                complexity,
                effect.evaluate_f32_parameter(&evolution_id, context.time, 0.0),
                cycle_evolution,
                cycle,
                random_seed,
                pin,
                effect.evaluate_f32_parameter(&resize_layer_id, context.time, 0.0),
                antialias,
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::TurbulentDisplace { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static DENT: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_enum_property(
            properties,
            effect_type,
            "kind",
            "凹痕",
            "凹痕类型",
            crate::DentKind::Dent.as_key(),
            crate::DentKind::ALL
                .iter()
                .map(|kind| {
                    let key = kind.as_key();
                    ParameterEnumOption::new(
                        key,
                        kind.label(),
                        format!("mondrian.effect.dent.kind.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "centre_x",
            "凹痕",
            "位置 X",
            PropertyValue::Float(crate::DENT_DEFAULT_CENTRE_PIXELS),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "centre_y",
            "凹痕",
            "位置 Y",
            PropertyValue::Float(crate::DENT_DEFAULT_CENTRE_PIXELS),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "size",
            "凹痕",
            "大小",
            PropertyValue::Float(crate::DENT_DEFAULT_SIZE_FRACTION),
            Some(f64::from(crate::DENT_MIN_SIZE_FRACTION)),
            Some(f64::from(crate::DENT_MAX_SIZE_FRACTION)),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "strength",
            "凹痕",
            "强度",
            PropertyValue::Float(crate::DENT_DEFAULT_STRENGTH),
            Some(f64::from(crate::DENT_MIN_STRENGTH)),
            Some(f64::from(crate::DENT_MAX_STRENGTH)),
            Some(0.01),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "edge",
            "凹痕",
            "边缘处理",
            crate::DentEdge::Smooth.as_key(),
            crate::DentEdge::ALL
                .iter()
                .map(|edge| {
                    let key = edge.as_key();
                    ParameterEnumOption::new(
                        key,
                        edge.label(),
                        format!("mondrian.effect.dent.edge.{key}"),
                    )
                })
                .collect(),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let kind_id = builtin_parameter_id(effect_type, "kind");
        let centre_x_id = builtin_parameter_id(effect_type, "centre_x");
        let centre_y_id = builtin_parameter_id(effect_type, "centre_y");
        let size_id = builtin_parameter_id(effect_type, "size");
        let strength_id = builtin_parameter_id(effect_type, "strength");
        let edge_id = builtin_parameter_id(effect_type, "edge");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let kind = match effect.evaluate_parameter(&kind_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::DentKind::from_key(&key)
                    .ok_or_else(|| invalid(format!("dent kind {key} is not a declared option")))?,
                Some(_) => {
                    return Err(invalid("dent kind must be an enumeration".to_owned()));
                }
                None => crate::DentKind::Dent,
            };
            let edge = match effect.evaluate_parameter(&edge_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::DentEdge::from_key(&key)
                    .ok_or_else(|| invalid(format!("dent edge {key} is not a declared option")))?,
                Some(_) => {
                    return Err(invalid("dent edge must be an enumeration".to_owned()));
                }
                None => crate::DentEdge::Smooth,
            };
            let centre_x = effect.evaluate_f32_parameter(
                &centre_x_id,
                context.time,
                crate::DENT_DEFAULT_CENTRE_PIXELS,
            );
            let centre_y = effect.evaluate_f32_parameter(
                &centre_y_id,
                context.time,
                crate::DENT_DEFAULT_CENTRE_PIXELS,
            );
            let size = effect.evaluate_f32_parameter(
                &size_id,
                context.time,
                crate::DENT_DEFAULT_SIZE_FRACTION,
            );
            let strength = effect.evaluate_f32_parameter(
                &strength_id,
                context.time,
                crate::DENT_DEFAULT_STRENGTH,
            );
            let grade = crate::DentGrade::new(size, strength, [centre_x, centre_y], kind, edge)
                .map_err(|error| invalid(error.to_string()))?;
            // A zero strength or a zero size is the identity, so no node is appended.
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Dent { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static WARP: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_enum_property(
            properties,
            effect_type,
            "style",
            "弯曲",
            "变形样式",
            crate::WarpStyle::Arc.as_key(),
            crate::WarpStyle::ALL
                .iter()
                .map(|style| {
                    let key = style.as_key();
                    ParameterEnumOption::new(
                        key,
                        style.label(),
                        format!("mondrian.effect.warp.style.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "axis",
            "弯曲",
            "变形轴",
            crate::WarpAxis::Horizontal.as_key(),
            crate::WarpAxis::ALL
                .iter()
                .map(|axis| {
                    let key = axis.as_key();
                    ParameterEnumOption::new(
                        key,
                        axis.label(),
                        format!("mondrian.effect.warp.axis.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "bend",
            "弯曲",
            "弯曲",
            PropertyValue::Float(crate::WARP_DEFAULT_BEND),
            Some(f64::from(crate::WARP_MIN_BEND)),
            Some(f64::from(crate::WARP_MAX_BEND)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "horizontal_distortion",
            "弯曲",
            "水平扭曲",
            PropertyValue::Float(crate::WARP_DEFAULT_DISTORTION),
            Some(f64::from(crate::WARP_MIN_DISTORTION)),
            Some(f64::from(crate::WARP_MAX_DISTORTION)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "vertical_distortion",
            "弯曲",
            "垂直扭曲",
            PropertyValue::Float(crate::WARP_DEFAULT_DISTORTION),
            Some(f64::from(crate::WARP_MIN_DISTORTION)),
            Some(f64::from(crate::WARP_MAX_DISTORTION)),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let style_id = builtin_parameter_id(effect_type, "style");
        let axis_id = builtin_parameter_id(effect_type, "axis");
        let bend_id = builtin_parameter_id(effect_type, "bend");
        let horizontal_distortion_id = builtin_parameter_id(effect_type, "horizontal_distortion");
        let vertical_distortion_id = builtin_parameter_id(effect_type, "vertical_distortion");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let style = match effect.evaluate_parameter(&style_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::WarpStyle::from_key(&key)
                    .ok_or_else(|| invalid(format!("warp style {key} is not a declared option")))?,
                Some(_) => {
                    return Err(invalid("warp style must be an enumeration".to_owned()));
                }
                None => crate::WARP_DEFAULT_STYLE,
            };
            let axis = match effect.evaluate_parameter(&axis_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::WarpAxis::from_key(&key)
                    .ok_or_else(|| invalid(format!("warp axis {key} is not a declared option")))?,
                Some(_) => {
                    return Err(invalid("warp axis must be an enumeration".to_owned()));
                }
                None => crate::WARP_DEFAULT_AXIS,
            };
            let bend =
                effect.evaluate_f32_parameter(&bend_id, context.time, crate::WARP_DEFAULT_BEND);
            let horizontal_distortion = effect.evaluate_f32_parameter(
                &horizontal_distortion_id,
                context.time,
                crate::WARP_DEFAULT_DISTORTION,
            );
            let vertical_distortion = effect.evaluate_f32_parameter(
                &vertical_distortion_id,
                context.time,
                crate::WARP_DEFAULT_DISTORTION,
            );
            let grade = crate::WarpGrade::new(
                bend,
                horizontal_distortion,
                vertical_distortion,
                style,
                axis,
            )
            .map_err(|error| invalid(error.to_string()))?;
            // Zero controls are the identity, so no node is appended.
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Warp { grade });
            }
            Ok(())
        })
    }),
};
