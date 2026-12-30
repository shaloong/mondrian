//! Property schemas and graph factories for blurs.

use super::*;

pub(super) static GAUSSIAN_BLUR: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "radius",
            "模糊",
            "模糊半径",
            PropertyValue::Float(12.0),
            Some(0.0),
            Some(GAUSSIAN_BLUR_AUTHOR_MAX_RADIUS_PIXELS as f64),
            Some(0.1),
        );
        let directions = crate::BoxBlurDirection::ALL
            .into_iter()
            .map(|direction| {
                ParameterEnumOption::new(
                    direction.key(),
                    direction.label(),
                    format!("builtin.gaussian_blur.direction.{}", direction.key()),
                )
            })
            .collect();
        define_builtin_enum_property(
            properties,
            effect_type,
            "direction",
            "模糊",
            "模糊方向",
            "horizontal_and_vertical",
            directions,
        );
        define_builtin_property(
            properties,
            effect_type,
            "repeat_edge_pixels",
            "模糊",
            "重复边缘像素",
            PropertyValue::Float(1.0),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let radius_id = builtin_parameter_id(effect_type, "radius");
        let direction_id = builtin_parameter_id(effect_type, "direction");
        let repeat_edge_pixels_id = builtin_parameter_id(effect_type, "repeat_edge_pixels");
        Arc::new(move |effect, context, graph| {
            let radius = effect.evaluate_f32_parameter(&radius_id, context.time, 0.0);
            let maximum = GAUSSIAN_BLUR_AUTHOR_MAX_RADIUS_PIXELS as f32;
            if !radius.is_finite() || !(0.0..=maximum).contains(&radius) {
                return Err(EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: format!(
                        "gaussian blur radius {radius} is outside finite 0..={maximum}"
                    ),
                });
            }
            let direction = match effect.evaluate_parameter(&direction_id, context.time) {
                Some(PropertyValue::Enum(direction_key)) => {
                    crate::BoxBlurDirection::from_key(&direction_key).ok_or_else(|| {
                        EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: format!("unknown gaussian blur direction `{direction_key}`"),
                        }
                    })?
                }
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "gaussian blur direction must be an option".to_owned(),
                    });
                }
                None => crate::BoxBlurDirection::HorizontalAndVertical,
            };
            let repeat_edge_pixels =
                match effect.evaluate_parameter(&repeat_edge_pixels_id, context.time) {
                    Some(PropertyValue::Float(repeat_edge_pixels)) => repeat_edge_pixels,
                    Some(_) => {
                        return Err(EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: "gaussian blur repeat edge pixels must be a number".to_owned(),
                        });
                    }
                    None => 1.0,
                };
            if !repeat_edge_pixels.is_finite() || !(0.0..=1.0).contains(&repeat_edge_pixels) {
                return Err(EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: format!(
                        "gaussian blur repeat edge pixels {repeat_edge_pixels} is outside 0..=1"
                    ),
                });
            }
            let grade = crate::GaussianBlurGrade::new(radius, direction, repeat_edge_pixels)
                .map_err(|_| EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: "gaussian blur controls are invalid after validation".to_owned(),
                })?;
            if grade.kernel().is_identity() {
                return Ok(());
            }
            if grade.is_legacy_default() {
                graph.append_unary(EffectRenderOp::GaussianBlur { radius });
            } else {
                graph.append_unary(EffectRenderOp::GaussianBlurControlled { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static SHARPEN: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "amount",
            "锐化",
            "锐化量",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(f64::from(crate::SHARPEN_MAX_PERCENT)),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let amount_id = builtin_parameter_id(effect_type, "amount");
        Arc::new(move |effect, context, graph| {
            let amount = effect.evaluate_f32_parameter(&amount_id, context.time, 0.0);
            // Older stacks and their curves were saved as linear gain,
            // including the original saturation above 2. Apply it after sampling.
            let legacy = uses_legacy_sharpen_gain(effect);
            let maximum = if legacy {
                4.
            } else {
                crate::SHARPEN_MAX_PERCENT
            };
            if !(0.0..=maximum).contains(&amount) {
                return Err(EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: format!("sharpen amount {amount} is outside 0..={maximum}"),
                });
            }
            let gain = if legacy {
                if amount <= 1e-4 {
                    return Ok(());
                }
                amount.min(2.)
            } else {
                amount / 100.
            };
            if gain > 0. {
                graph.append_unary(EffectRenderOp::Sharpen { amount: gain });
            }
            Ok(())
        })
    }),
};

pub(super) static BOX_BLUR: Builtin = Builtin {
    define: |properties, effect_type| {
        let directions = crate::BoxBlurDirection::ALL
            .into_iter()
            .map(|direction| {
                ParameterEnumOption::new(
                    direction.key(),
                    direction.label(),
                    format!("builtin.box_blur.direction.{}", direction.key()),
                )
            })
            .collect();
        define_builtin_property(
            properties,
            effect_type,
            "radius",
            "方框模糊",
            "模糊半径",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(crate::BOX_BLUR_AUTHOR_MAX_RADIUS_PIXELS as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "iterations",
            "方框模糊",
            "迭代",
            PropertyValue::Int(3),
            Some(crate::box_blur::BOX_BLUR_AUTHOR_MIN_ITERATIONS as f64),
            Some(crate::box_blur::BOX_BLUR_AUTHOR_MAX_ITERATIONS as f64),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "direction",
            "方框模糊",
            "模糊方向",
            "horizontal_and_vertical",
            directions,
        );
        define_builtin_property(
            properties,
            effect_type,
            "repeat_edge_pixels",
            "方框模糊",
            "重复边缘像素",
            PropertyValue::Bool(true),
            None,
            None,
            None,
        );
    },
    factory: Factory::Frame(|effect_type| {
        let radius_id = builtin_parameter_id(effect_type, "radius");
        let iterations_id = builtin_parameter_id(effect_type, "iterations");
        let direction_id = builtin_parameter_id(effect_type, "direction");
        let repeat_edge_pixels_id = builtin_parameter_id(effect_type, "repeat_edge_pixels");
        Arc::new(move |effect, context, graph| {
            let radius = effect.evaluate_f32_parameter(&radius_id, context.time, 0.0);
            if (0.0..=f32::EPSILON).contains(&radius) {
                return Ok(());
            }
            let Some(radius) = crate::box_blur::valid_box_blur_radius(radius) else {
                return Err(EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: format!(
                        "box blur radius {radius} is outside 0..={}",
                        crate::BOX_BLUR_AUTHOR_MAX_RADIUS_PIXELS
                    ),
                });
            };
            let iterations = match effect.evaluate_parameter(&iterations_id, context.time) {
                Some(PropertyValue::Int(iterations)) => iterations,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "box blur iterations must be an integer".to_owned(),
                    });
                }
                None => 3,
            };
            if !(crate::box_blur::BOX_BLUR_AUTHOR_MIN_ITERATIONS
                ..=crate::box_blur::BOX_BLUR_AUTHOR_MAX_ITERATIONS)
                .contains(&iterations)
            {
                return Err(EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: format!("box blur iterations {iterations} is outside 1..=50"),
                });
            }
            let direction_key = effect
                .evaluate_enum_parameter(&direction_id, context.time)
                .ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: "box blur direction is not authored".to_owned(),
                })?;
            let direction = crate::BoxBlurDirection::from_key(&direction_key).ok_or_else(|| {
                EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: format!("unknown box blur direction `{direction_key}`"),
                }
            })?;
            let repeat_edge_pixels =
                match effect.evaluate_parameter(&repeat_edge_pixels_id, context.time) {
                    Some(PropertyValue::Bool(repeat_edge_pixels)) => repeat_edge_pixels,
                    Some(_) => {
                        return Err(EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: "box blur repeat edge pixels must be a boolean".to_owned(),
                        });
                    }
                    None => true,
                };
            graph.append_unary(EffectRenderOp::BoxBlur {
                radius,
                iterations: iterations as u32,
                direction,
                repeat_edge_pixels,
            });
            Ok(())
        })
    }),
};

pub(super) static UNSHARP_MASK: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "amount",
            "钝化蒙版",
            "数量",
            PropertyValue::Float(50.0),
            Some(0.0),
            Some(crate::unsharp_mask::UNSHARP_MASK_AUTHOR_MAX_AMOUNT_PERCENT as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "radius",
            "钝化蒙版",
            "半径",
            PropertyValue::Float(1.0),
            Some(crate::unsharp_mask::UNSHARP_MASK_AUTHOR_MIN_RADIUS_PIXELS as f64),
            Some(crate::unsharp_mask::UNSHARP_MASK_AUTHOR_MAX_RADIUS_PIXELS as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "threshold",
            "钝化蒙版",
            "阈值",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let amount_id = builtin_parameter_id(effect_type, "amount");
        let radius_id = builtin_parameter_id(effect_type, "radius");
        let threshold_id = builtin_parameter_id(effect_type, "threshold");
        Arc::new(move |effect, context, graph| {
            let gain = crate::unsharp_mask::unsharp_mask_gain(effect.evaluate_f32_parameter(
                &amount_id,
                context.time,
                50.0,
            ));
            if gain <= crate::unsharp_mask::MIN_EFFECTIVE_GAIN {
                return Ok(());
            }
            let radius = effect.evaluate_f32_parameter(&radius_id, context.time, 1.0);
            let Some(radius) = crate::unsharp_mask::valid_unsharp_mask_radius(radius) else {
                return Err(EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: format!(
                        "unsharp mask radius {radius} is outside {}..={}",
                        crate::unsharp_mask::UNSHARP_MASK_AUTHOR_MIN_RADIUS_PIXELS,
                        crate::unsharp_mask::UNSHARP_MASK_AUTHOR_MAX_RADIUS_PIXELS
                    ),
                });
            };
            let threshold = effect.evaluate_f32_parameter(&threshold_id, context.time, 0.0);
            if !threshold.is_finite() || !(0.0..=1.0).contains(&threshold) {
                return Err(EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: format!("unsharp mask threshold {threshold} is outside 0..=1"),
                });
            }
            graph.append_unary(EffectRenderOp::UnsharpMask { gain, radius, threshold });
            Ok(())
        })
    }),
};

pub(super) static DIRECTIONAL_BLUR: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "length",
            "方向模糊",
            "模糊长度",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(crate::DIRECTIONAL_BLUR_AUTHOR_MAX_LENGTH_PIXELS as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "direction",
            "方向模糊",
            "方向",
            PropertyValue::Float(0.0),
            None,
            None,
            None,
        );
    },
    factory: Factory::Frame(|effect_type| {
        let length_id = builtin_parameter_id(effect_type, "length");
        let direction_id = builtin_parameter_id(effect_type, "direction");
        Arc::new(move |effect, context, graph| {
            let length = effect.evaluate_f32_parameter(&length_id, context.time, 0.0);
            if crate::directional_blur::valid_directional_blur_length(length).is_none() {
                return Err(EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: format!(
                        "directional blur length {length} is outside 0..={}",
                        crate::DIRECTIONAL_BLUR_AUTHOR_MAX_LENGTH_PIXELS
                    ),
                });
            }
            let direction_degrees = effect.evaluate_f32_parameter(&direction_id, context.time, 0.0);
            if !direction_degrees.is_finite() {
                return Err(EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: format!(
                        "directional blur direction {direction_degrees} is not a finite angle"
                    ),
                });
            }
            if length > crate::directional_blur::LENGTH_EPSILON {
                graph.append_unary(EffectRenderOp::DirectionalBlur { length, direction_degrees });
            }
            Ok(())
        })
    }),
};

pub(super) static RADIAL_BLUR: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "amount",
            "径向模糊",
            "数量",
            PropertyValue::Float(10.0),
            Some(0.0),
            Some(1000.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "centre_x",
            "径向模糊",
            "中心位置 X",
            PropertyValue::Float(128.0),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "centre_y",
            "径向模糊",
            "中心位置 Y",
            PropertyValue::Float(128.0),
            None,
            None,
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "mode",
            "径向模糊",
            "类型",
            "spin",
            vec![
                ParameterEnumOption::new("spin", "旋转", "builtin.radial_blur.mode.spin"),
                ParameterEnumOption::new("zoom", "推拉", "builtin.radial_blur.mode.zoom"),
            ],
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "antialiasing",
            "径向模糊",
            "消除锯齿（最佳品质）",
            "fast",
            vec![
                ParameterEnumOption::new("fast", "快速", "builtin.radial_blur.antialiasing.fast"),
                ParameterEnumOption::new(
                    "best",
                    "最佳品质",
                    "builtin.radial_blur.antialiasing.best",
                ),
            ],
        );
        define_builtin_property(
            properties,
            effect_type,
            "seed",
            "径向模糊",
            "随机植入",
            PropertyValue::Int(0),
            Some(0.0),
            Some(10000.0),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let amount_id = builtin_parameter_id(effect_type, "amount");
        let centre_x_id = builtin_parameter_id(effect_type, "centre_x");
        let centre_y_id = builtin_parameter_id(effect_type, "centre_y");
        let mode_id = builtin_parameter_id(effect_type, "mode");
        let antialiasing_id = builtin_parameter_id(effect_type, "antialiasing");
        let seed_id = builtin_parameter_id(effect_type, "seed");
        Arc::new(move |effect, context, graph| {
            let mode = match effect.evaluate_parameter(&mode_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::RadialBlurMode::from_key(&key)
                    .ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: format!("radial blur type {key} is not a declared option"),
                    })?,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "radial blur type must be an enumeration".to_owned(),
                    })
                }
                None => crate::RadialBlurMode::Spin,
            };
            let antialiasing = match effect.evaluate_parameter(&antialiasing_id, context.time) {
                Some(PropertyValue::Enum(key)) => match key.as_str() {
                    "fast" => false,
                    "best" => true,
                    other => {
                        return Err(EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: format!(
                                "radial blur antialiasing {other} is not a declared option"
                            ),
                        })
                    }
                },
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "radial blur antialiasing must be an enumeration".to_owned(),
                    })
                }
                None => false,
            };
            let seed = match effect.evaluate_parameter(&seed_id, context.time) {
                Some(PropertyValue::Int(value)) => {
                    u32::try_from(value).map_err(|_| EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "radial blur seed must be a non-negative integer".to_owned(),
                    })?
                }
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "radial blur seed must be an integer".to_owned(),
                    })
                }
                None => 0,
            };
            let mut grade = crate::RadialBlurGrade::new(
                effect.evaluate_f32_parameter(&amount_id, context.time, 10.0),
                [
                    effect.evaluate_f32_parameter(&centre_x_id, context.time, 128.0),
                    effect.evaluate_f32_parameter(&centre_y_id, context.time, 128.0),
                ],
                mode,
                antialiasing,
                seed,
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            if let Some(grid) = reference_grid(effect, RADIAL_GRID)? {
                grade = grade.with_reference_grid(grid).map_err(|error| {
                    EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: error.to_string(),
                    }
                })?;
            }
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::RadialBlur { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static CONVOLUTION: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "cell_1",
            "卷积核",
            "1 - L1",
            PropertyValue::Float(0.0),
            Some(crate::CONVOLUTION_MIN_CELL as f64),
            Some(crate::CONVOLUTION_MAX_CELL as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "cell_2",
            "卷积核",
            "2 - L1",
            PropertyValue::Float(0.0),
            Some(crate::CONVOLUTION_MIN_CELL as f64),
            Some(crate::CONVOLUTION_MAX_CELL as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "cell_3",
            "卷积核",
            "3 - L1",
            PropertyValue::Float(0.0),
            Some(crate::CONVOLUTION_MIN_CELL as f64),
            Some(crate::CONVOLUTION_MAX_CELL as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "cell_4",
            "卷积核",
            "1 - L2",
            PropertyValue::Float(0.0),
            Some(crate::CONVOLUTION_MIN_CELL as f64),
            Some(crate::CONVOLUTION_MAX_CELL as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "cell_5",
            "卷积核",
            "2 - L2",
            PropertyValue::Float(1.0),
            Some(crate::CONVOLUTION_MIN_CELL as f64),
            Some(crate::CONVOLUTION_MAX_CELL as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "cell_6",
            "卷积核",
            "3 - L2",
            PropertyValue::Float(0.0),
            Some(crate::CONVOLUTION_MIN_CELL as f64),
            Some(crate::CONVOLUTION_MAX_CELL as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "cell_7",
            "卷积核",
            "1 - L3",
            PropertyValue::Float(0.0),
            Some(crate::CONVOLUTION_MIN_CELL as f64),
            Some(crate::CONVOLUTION_MAX_CELL as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "cell_8",
            "卷积核",
            "2 - L3",
            PropertyValue::Float(0.0),
            Some(crate::CONVOLUTION_MIN_CELL as f64),
            Some(crate::CONVOLUTION_MAX_CELL as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "cell_9",
            "卷积核",
            "3 - L3",
            PropertyValue::Float(0.0),
            Some(crate::CONVOLUTION_MIN_CELL as f64),
            Some(crate::CONVOLUTION_MAX_CELL as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "absolute_values",
            "卷积核",
            "绝对值",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "blend_with_original",
            "卷积核",
            "与原图像混合",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(100.0),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let cell_1_id = builtin_parameter_id(effect_type, "cell_1");
        let cell_2_id = builtin_parameter_id(effect_type, "cell_2");
        let cell_3_id = builtin_parameter_id(effect_type, "cell_3");
        let cell_4_id = builtin_parameter_id(effect_type, "cell_4");
        let cell_5_id = builtin_parameter_id(effect_type, "cell_5");
        let cell_6_id = builtin_parameter_id(effect_type, "cell_6");
        let cell_7_id = builtin_parameter_id(effect_type, "cell_7");
        let cell_8_id = builtin_parameter_id(effect_type, "cell_8");
        let cell_9_id = builtin_parameter_id(effect_type, "cell_9");
        let absolute_values_id = builtin_parameter_id(effect_type, "absolute_values");
        let blend_id = builtin_parameter_id(effect_type, "blend_with_original");
        Arc::new(move |effect, context, graph| {
            let absolute_values = match effect.evaluate_parameter(&absolute_values_id, context.time)
            {
                Some(PropertyValue::Bool(value)) => value,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "convolution absolute values must be a boolean".to_owned(),
                    })
                }
                None => false,
            };
            let blend = match effect.evaluate_parameter(&blend_id, context.time) {
                Some(PropertyValue::Float(value)) => value / 100.0,
                Some(PropertyValue::Int(value)) => (value as f32) / 100.0,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "convolution blend must be a number".to_owned(),
                    })
                }
                None => 0.0,
            };
            let grade = crate::ConvolutionGrade::new(
                [
                    effect.evaluate_f32_parameter(&cell_1_id, context.time, 0.0),
                    effect.evaluate_f32_parameter(&cell_2_id, context.time, 0.0),
                    effect.evaluate_f32_parameter(&cell_3_id, context.time, 0.0),
                    effect.evaluate_f32_parameter(&cell_4_id, context.time, 0.0),
                    effect.evaluate_f32_parameter(&cell_5_id, context.time, 1.0),
                    effect.evaluate_f32_parameter(&cell_6_id, context.time, 0.0),
                    effect.evaluate_f32_parameter(&cell_7_id, context.time, 0.0),
                    effect.evaluate_f32_parameter(&cell_8_id, context.time, 0.0),
                    effect.evaluate_f32_parameter(&cell_9_id, context.time, 0.0),
                ],
                absolute_values,
                blend,
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Convolution { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static CHANNEL_BLUR: Builtin = Builtin {
    define: |properties, effect_type| {
        for (parameter, name) in [
            ("red_blur", "红色模糊度"),
            ("green_blur", "绿色模糊度"),
            ("blue_blur", "蓝色模糊度"),
            ("alpha_blur", "Alpha 模糊度"),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "通道模糊",
                name,
                PropertyValue::Float(crate::CHANNEL_BLUR_DEFAULT_AMOUNT),
                Some(0.0),
                Some(f64::from(crate::CHANNEL_BLUR_MAX_RADIUS)),
                Some(1.0),
            );
        }
        define_builtin_property(
            properties,
            effect_type,
            "edge_behavior",
            "通道模糊",
            "边缘特性",
            PropertyValue::Float(crate::CHANNEL_BLUR_DEFAULT_EDGE_BEHAVIOR),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "direction",
            "通道模糊",
            "方向",
            crate::ChannelBlurDirection::Both.as_key(),
            crate::ChannelBlurDirection::ALL
                .iter()
                .map(|direction| {
                    ParameterEnumOption::new(
                        direction.as_key(),
                        direction.label(),
                        format!(
                            "mondrian.effect.channel_blur.direction.{}",
                            direction.as_key()
                        ),
                    )
                })
                .collect(),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let red_id = builtin_parameter_id(effect_type, "red_blur");
        let green_id = builtin_parameter_id(effect_type, "green_blur");
        let blue_id = builtin_parameter_id(effect_type, "blue_blur");
        let alpha_id = builtin_parameter_id(effect_type, "alpha_blur");
        let edge_behavior_id = builtin_parameter_id(effect_type, "edge_behavior");
        let direction_id = builtin_parameter_id(effect_type, "direction");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let red = effect.evaluate_f32_parameter(
                &red_id,
                context.time,
                crate::CHANNEL_BLUR_DEFAULT_AMOUNT,
            );
            let green = effect.evaluate_f32_parameter(
                &green_id,
                context.time,
                crate::CHANNEL_BLUR_DEFAULT_AMOUNT,
            );
            let blue = effect.evaluate_f32_parameter(
                &blue_id,
                context.time,
                crate::CHANNEL_BLUR_DEFAULT_AMOUNT,
            );
            let alpha = effect.evaluate_f32_parameter(
                &alpha_id,
                context.time,
                crate::CHANNEL_BLUR_DEFAULT_AMOUNT,
            );
            let edge_behavior = effect.evaluate_f32_parameter(
                &edge_behavior_id,
                context.time,
                crate::CHANNEL_BLUR_DEFAULT_EDGE_BEHAVIOR,
            );
            let direction = match effect.evaluate_parameter(&direction_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::ChannelBlurDirection::from_key(&key)
                    .ok_or_else(|| {
                        invalid(format!(
                            "channel blur direction {key} is not a declared option"
                        ))
                    })?,
                Some(_) => {
                    return Err(invalid(
                        "channel blur direction must be an enumeration".to_owned(),
                    ));
                }
                None => crate::ChannelBlurDirection::Both,
            };
            let grade =
                crate::ChannelBlurGrade::new(red, green, blue, alpha, edge_behavior, direction)
                    .map_err(|error| invalid(error.to_string()))?;
            // Four zero radii are the identity, so no node is appended.
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::ChannelBlur { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static MEDIAN: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "radius",
            "中间值",
            "半径",
            PropertyValue::Float(crate::MEDIAN_DEFAULT_RADIUS),
            Some(0.0),
            Some(f64::from(crate::MEDIAN_MAX_RADIUS)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "operate_on_alpha",
            "中间值",
            "在 Alpha 通道上运算",
            PropertyValue::Float(crate::MEDIAN_DEFAULT_OPERATE_ON_ALPHA),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let radius_id = builtin_parameter_id(effect_type, "radius");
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
                crate::MEDIAN_DEFAULT_RADIUS,
            );
            let operate_on_alpha = effect.evaluate_f32_parameter(
                &operate_on_alpha_id,
                context.time,
                crate::MEDIAN_DEFAULT_OPERATE_ON_ALPHA,
            );
            let grade = crate::MedianGrade::new(radius, operate_on_alpha)
                .map_err(|error| invalid(error.to_string()))?;
            // A zero radius is the identity, so no node is appended.
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Median { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static BILATERAL_BLUR: Builtin = Builtin {
    define: |properties, effect_type| {
        for (key, label, default, maximum) in [
            ("radius", "半径", 25.0, crate::BILATERAL_MAX_RADIUS),
            ("threshold", "阈值", 3.0, crate::BILATERAL_MAX_THRESHOLD),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                key,
                "双向模糊",
                label,
                PropertyValue::Float(default),
                Some(0.0),
                Some(f64::from(maximum)),
                Some(0.1),
            );
        }
        define_builtin_property(
            properties,
            effect_type,
            "colorize",
            "双向模糊",
            "彩色化",
            PropertyValue::Bool(true),
            None,
            None,
            None,
        );
    },
    factory: Factory::Frame(|effect_type| {
        let radius = builtin_parameter_id(effect_type, "radius");
        let threshold = builtin_parameter_id(effect_type, "threshold");
        let colorize = builtin_parameter_id(effect_type, "colorize");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let colorize = match effect.evaluate_parameter(&colorize, context.time) {
                Some(PropertyValue::Bool(value)) => value,
                None => true,
                Some(_) => return Err(invalid("bilateral blur colorize must be a boolean".into())),
            };
            let grade = crate::BilateralBlurGrade::new(
                effect.evaluate_f32_parameter(&radius, context.time, 25.0),
                effect.evaluate_f32_parameter(&threshold, context.time, 3.0),
                colorize,
                context.working_color_space,
            )
            .map_err(|error| invalid(error.to_string()))?;
            if grade.filters_neighbors() || !grade.colorize() {
                graph.append_unary(EffectRenderOp::BilateralBlur { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static SMART_BLUR: Builtin = Builtin {
    define: |properties, effect_type| {
        // The documented default (radius 3 at threshold 25 %) already
        // softens the frame, and even the 0.1 radius floor keeps changing
        // pixels, so the builder always appends the node.
        define_builtin_property(
            properties,
            effect_type,
            "radius",
            "智能模糊",
            "半径",
            PropertyValue::Float(crate::SMART_BLUR_DEFAULT_RADIUS_PIXELS),
            Some(crate::SMART_BLUR_AUTHOR_MIN_RADIUS_PIXELS as f64),
            Some(crate::SMART_BLUR_AUTHOR_MAX_RADIUS_PIXELS as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "threshold",
            "智能模糊",
            "阈值",
            PropertyValue::Float(crate::SMART_BLUR_DEFAULT_THRESHOLD),
            Some(crate::SMART_BLUR_MIN_THRESHOLD as f64),
            Some(crate::SMART_BLUR_MAX_THRESHOLD as f64),
            Some(0.1),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "mode",
            "智能模糊",
            "模式",
            crate::SmartBlurGrade::documented_defaults().mode().as_key(),
            crate::SmartBlurMode::ALL
                .iter()
                .map(|mode| {
                    let key = mode.as_key();
                    ParameterEnumOption::new(
                        key,
                        mode.label(),
                        format!("mondrian.effect.smart_blur.mode.{key}"),
                    )
                })
                .collect(),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let radius_id = builtin_parameter_id(effect_type, "radius");
        let threshold_id = builtin_parameter_id(effect_type, "threshold");
        let mode_id = builtin_parameter_id(effect_type, "mode");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let number = |id: &ParameterId, fallback: f32| -> Result<f32, EffectGraphBuildError> {
                match effect.evaluate_parameter(id, context.time) {
                    Some(PropertyValue::Float(value)) => Ok(value),
                    Some(PropertyValue::Int(value)) => Ok(value as f32),
                    Some(_) => Err(invalid("智能模糊的半径与阈值必须是数值".to_string())),
                    None => Ok(fallback),
                }
            };
            let radius = number(&radius_id, crate::SMART_BLUR_DEFAULT_RADIUS_PIXELS)?;
            let threshold = number(&threshold_id, crate::SMART_BLUR_DEFAULT_THRESHOLD)?;
            let mode = match effect.evaluate_enum_parameter(&mode_id, context.time) {
                Some(key) => crate::SmartBlurMode::from_key(&key)
                    .ok_or_else(|| invalid("智能模糊的模式未知".to_string()))?,
                None => crate::SmartBlurGrade::documented_defaults().mode(),
            };
            let grade = crate::SmartBlurGrade::new(radius, threshold, mode)
                .map_err(|error| invalid(error.to_string()))?;
            // The floor radius still changes pixels, so there is no identity
            // configuration to elide.
            graph.append_unary(EffectRenderOp::SmartBlur { grade });
            Ok(())
        })
    }),
};

pub(super) static ZOOM_BLUR: Builtin = Builtin {
    define: |properties, effect_type| {
        // The eighteen authored values mirror the kernel: the smoothing,
        // the zoom amount, the blur type, the centre exclusion, the
        // per-channel strengths, the legacy and current centres, the
        // quality, the border rule and the inert group toggles.
        const GROUP: &str = "缩放模糊";
        define_builtin_property(
            properties,
            effect_type,
            "smoothness",
            GROUP,
            "平滑强度",
            PropertyValue::Float(crate::ZOOM_BLUR_DEFAULT_SMOOTHNESS),
            Some(0.0),
            Some(crate::ZOOM_BLUR_MAX_SMOOTHNESS as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "zoom",
            GROUP,
            "缩放数量",
            PropertyValue::Float(crate::ZOOM_BLUR_DEFAULT_ZOOM),
            Some(0.0),
            Some(crate::ZOOM_BLUR_MAX_ZOOM as f64),
            Some(0.01),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "blur_type",
            GROUP,
            "模糊类型",
            crate::ZoomBlurType::DEFAULT.as_key(),
            crate::ZoomBlurType::ALL
                .iter()
                .map(|blur_type| {
                    ParameterEnumOption::new(
                        blur_type.as_key(),
                        blur_type.label(),
                        format!("builtin.zoom_blur.blur_type.{}", blur_type.as_key()),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "centre_exclusion",
            GROUP,
            "排除中心区域",
            PropertyValue::Float(crate::ZOOM_BLUR_DEFAULT_CENTRE_EXCLUSION),
            Some(0.0),
            Some(crate::ZOOM_BLUR_MAX_CENTRE_EXCLUSION as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "channel_adjust",
            GROUP,
            "通道调整",
            PropertyValue::Bool(true),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "relative_red",
            GROUP,
            "红色",
            PropertyValue::Float(crate::ZOOM_BLUR_DEFAULT_CHANNEL_GAIN),
            Some(0.0),
            Some(crate::ZOOM_BLUR_MAX_CHANNEL_GAIN as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "relative_green",
            GROUP,
            "绿色",
            PropertyValue::Float(crate::ZOOM_BLUR_DEFAULT_CHANNEL_GAIN),
            Some(0.0),
            Some(crate::ZOOM_BLUR_MAX_CHANNEL_GAIN as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "relative_blue",
            GROUP,
            "蓝色",
            PropertyValue::Float(crate::ZOOM_BLUR_DEFAULT_CHANNEL_GAIN),
            Some(0.0),
            Some(crate::ZOOM_BLUR_MAX_CHANNEL_GAIN as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "relative_alpha",
            GROUP,
            "Alpha",
            PropertyValue::Float(crate::ZOOM_BLUR_DEFAULT_CHANNEL_GAIN),
            Some(0.0),
            Some(crate::ZOOM_BLUR_MAX_CHANNEL_GAIN as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "center_position",
            GROUP,
            "中心位置",
            PropertyValue::Bool(true),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "x_position",
            GROUP,
            "X 位置",
            PropertyValue::Float(crate::ZOOM_BLUR_DEFAULT_CENTRE[0]),
            Some(-1.0),
            Some(2.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "y_position",
            GROUP,
            "Y 位置",
            PropertyValue::Float(crate::ZOOM_BLUR_DEFAULT_CENTRE[1]),
            Some(-1.0),
            Some(2.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "position",
            GROUP,
            "位置",
            PropertyValue::Vec2(glam::Vec2::new(
                crate::ZOOM_BLUR_DEFAULT_CENTRE[0],
                crate::ZOOM_BLUR_DEFAULT_CENTRE[1],
            )),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "advanced_controls",
            GROUP,
            "高级控制",
            PropertyValue::Bool(true),
            None,
            None,
            None,
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "quality",
            GROUP,
            "质量",
            crate::ZoomBlurQuality::DEFAULT.as_key(),
            crate::ZoomBlurQuality::ALL
                .iter()
                .map(|quality| {
                    ParameterEnumOption::new(
                        quality.as_key(),
                        quality.label(),
                        format!("builtin.zoom_blur.quality.{}", quality.as_key()),
                    )
                })
                .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "border_type",
            GROUP,
            "边界类型",
            crate::ZoomBlurBorder::DEFAULT.as_key(),
            crate::ZoomBlurBorder::ALL
                .iter()
                .map(|border| {
                    ParameterEnumOption::new(
                        border.as_key(),
                        border.label(),
                        format!("builtin.zoom_blur.border_type.{}", border.as_key()),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "follow_sizing",
            GROUP,
            "跟随大小调整而移动",
            PropertyValue::Bool(true),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "blur_alpha",
            GROUP,
            "模糊Alpha",
            PropertyValue::Bool(true),
            None,
            None,
            None,
        );
    },
    factory: Factory::Frame(|effect_type| {
        let position_id = builtin_parameter_id(effect_type, "position");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            fn read_number(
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
                    Some(_) => Err(invalid(format!("缩放模糊的参数 {parameter} 必须是数值"))),
                    None => Ok(fallback),
                }
            }
            fn read_menu<T: Copy>(
                effect: &EffectNode,
                context: EffectEvalContext,
                invalid: &dyn Fn(String) -> EffectGraphBuildError,
                parameter: &str,
                name: &str,
                from_key: fn(&str) -> Option<T>,
            ) -> Result<Option<T>, EffectGraphBuildError> {
                let id = builtin_parameter_id(&effect.effect_type, parameter);
                match effect.evaluate_parameter(&id, context.time) {
                    Some(PropertyValue::Enum(key)) => match from_key(&key) {
                        Some(value) => Ok(Some(value)),
                        None => Err(invalid(format!("缩放模糊的{name}没有对应的菜单项 {key}"))),
                    },
                    Some(_) => Err(invalid(format!("缩放模糊的{name}必须是菜单项"))),
                    None => Ok(None),
                }
            }
            fn read_toggle(
                effect: &EffectNode,
                context: EffectEvalContext,
                invalid: &dyn Fn(String) -> EffectGraphBuildError,
                parameter: &str,
                name: &str,
                fallback: bool,
            ) -> Result<bool, EffectGraphBuildError> {
                let id = builtin_parameter_id(&effect.effect_type, parameter);
                match effect.evaluate_parameter(&id, context.time) {
                    Some(PropertyValue::Bool(value)) => Ok(value),
                    None => Ok(fallback),
                    Some(_) => Err(invalid(format!("缩放模糊的{name}必须是布尔值"))),
                }
            }
            let defaults = crate::ZoomBlurParameters::default();
            let mut parameters = defaults;
            parameters.smoothness =
                read_number(effect, context, &invalid, "smoothness", defaults.smoothness)?;
            parameters.zoom = read_number(effect, context, &invalid, "zoom", defaults.zoom)?;
            if let Some(value) = read_menu(
                effect,
                context,
                &invalid,
                "blur_type",
                "模糊类型",
                crate::ZoomBlurType::from_key,
            )? {
                parameters.blur_type = value;
            }
            parameters.centre_exclusion = read_number(
                effect,
                context,
                &invalid,
                "centre_exclusion",
                defaults.centre_exclusion,
            )?;
            parameters.channel_adjust = read_toggle(
                effect,
                context,
                &invalid,
                "channel_adjust",
                "通道调整",
                defaults.channel_adjust,
            )?;
            parameters.relative_red = read_number(
                effect,
                context,
                &invalid,
                "relative_red",
                defaults.relative_red,
            )?;
            parameters.relative_green = read_number(
                effect,
                context,
                &invalid,
                "relative_green",
                defaults.relative_green,
            )?;
            parameters.relative_blue = read_number(
                effect,
                context,
                &invalid,
                "relative_blue",
                defaults.relative_blue,
            )?;
            parameters.relative_alpha = read_number(
                effect,
                context,
                &invalid,
                "relative_alpha",
                defaults.relative_alpha,
            )?;
            parameters.centre_group = read_toggle(
                effect,
                context,
                &invalid,
                "center_position",
                "中心位置",
                defaults.centre_group,
            )?;
            parameters.x_position =
                read_number(effect, context, &invalid, "x_position", defaults.x_position)?;
            parameters.y_position =
                read_number(effect, context, &invalid, "y_position", defaults.y_position)?;
            match effect.evaluate_parameter(&position_id, context.time) {
                Some(PropertyValue::Vec2(position)) => {
                    parameters.position = [position.x, position.y];
                }
                Some(_) => return Err(invalid("缩放模糊的位置必须是二维坐标".to_string())),
                None => {}
            }
            parameters.advanced_controls = read_toggle(
                effect,
                context,
                &invalid,
                "advanced_controls",
                "高级控制",
                defaults.advanced_controls,
            )?;
            if let Some(value) = read_menu(
                effect,
                context,
                &invalid,
                "quality",
                "质量",
                crate::ZoomBlurQuality::from_key,
            )? {
                parameters.quality = value;
            }
            if let Some(value) = read_menu(
                effect,
                context,
                &invalid,
                "border_type",
                "边界类型",
                crate::ZoomBlurBorder::from_key,
            )? {
                parameters.border_type = value;
            }
            parameters.follow_sizing = read_toggle(
                effect,
                context,
                &invalid,
                "follow_sizing",
                "跟随大小调整而移动",
                defaults.follow_sizing,
            )?;
            parameters.blur_alpha = read_toggle(
                effect,
                context,
                &invalid,
                "blur_alpha",
                "模糊Alpha",
                defaults.blur_alpha,
            )?;
            let grade = crate::ZoomBlurGrade::new(parameters).map_err(|error| {
                invalid(format!("缩放模糊的参数 {} 必须是数值", error.parameter()))
            })?;
            // The kernel resolves the centre from the frame size when it
            // runs, so the builder never reads the frame and the stored
            // grade stays frame-relative.
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::ZoomBlur { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static VECTOR_BLUR: Builtin = Builtin {
    define: vector_blur::define_properties,
    factory: Factory::Frame(vector_blur::graph_builder),
};

pub(super) static CAMERA_LENS_BLUR: Builtin = Builtin {
    define: camera_lens_blur::define_properties,
    factory: Factory::Frame(camera_lens_blur::graph_builder),
};

pub(super) static DEPTH_BLUR: Builtin = Builtin {
    define: camera_lens_blur::depth::define_properties,
    factory: Factory::Frame(camera_lens_blur::depth::graph_builder),
};

pub(super) static COMPOUND_BLUR: Builtin = Builtin {
    define: |properties, effect_type| {
        const GROUP: &str = "复合模糊";
        define_builtin_property(
            properties,
            effect_type,
            "blur_layer",
            GROUP,
            "模糊图层",
            PropertyValue::Int(crate::COMPOUND_BLUR_DEFAULT_LAYER as i64),
            Some(crate::COMPOUND_BLUR_MIN_LAYER as f64),
            Some(crate::COMPOUND_BLUR_MAX_LAYER as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "max_blur",
            GROUP,
            "最大模糊",
            PropertyValue::Float(crate::COMPOUND_BLUR_DEFAULT_MAX_BLUR),
            Some(0.0),
            Some(crate::COMPOUND_BLUR_MAX_BLUR_PIXELS as f64),
            Some(1.0),
        );
        let size_modes = crate::CompoundBlurSizeMode::ALL
            .into_iter()
            .map(|mode| {
                ParameterEnumOption::new(
                    mode.as_key(),
                    mode.label(),
                    format!("mondrian.effect.compound_blur.size_mode.{}", mode.as_key()),
                )
            })
            .collect();
        define_builtin_enum_property(
            properties,
            effect_type,
            "size_mode",
            GROUP,
            "如果图层大小不同",
            crate::CompoundBlurSizeMode::Stretch.as_key(),
            size_modes,
        );
        define_builtin_property(
            properties,
            effect_type,
            "invert_blur",
            GROUP,
            "反转模糊",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
    },
    factory: Factory::Frame(|effect_type| {
        let blur_layer_id = builtin_parameter_id(effect_type, "blur_layer");
        let max_blur_id = builtin_parameter_id(effect_type, "max_blur");
        let size_mode_id = builtin_parameter_id(effect_type, "size_mode");
        let invert_blur_id = builtin_parameter_id(effect_type, "invert_blur");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let blur_layer = match effect.evaluate_parameter(&blur_layer_id, context.time) {
                Some(PropertyValue::Int(value))
                    if (crate::COMPOUND_BLUR_MIN_LAYER as i64
                        ..=crate::COMPOUND_BLUR_MAX_LAYER as i64)
                        .contains(&value) =>
                {
                    value as u32
                }
                Some(_) => {
                    return Err(invalid(format!(
                        "复合模糊的模糊图层必须在 {} 到 {} 之间",
                        crate::COMPOUND_BLUR_MIN_LAYER,
                        crate::COMPOUND_BLUR_MAX_LAYER
                    )));
                }
                None => crate::COMPOUND_BLUR_DEFAULT_LAYER,
            };
            let max_blur = match effect.evaluate_parameter(&max_blur_id, context.time) {
                Some(PropertyValue::Float(value)) => value,
                Some(_) => {
                    return Err(invalid("复合模糊的最大模糊参数必须是数值".to_string()));
                }
                None => crate::COMPOUND_BLUR_DEFAULT_MAX_BLUR,
            };
            let size_mode = effect
                .evaluate_enum_parameter(&size_mode_id, context.time)
                .and_then(|key| crate::CompoundBlurSizeMode::from_key(&key))
                .unwrap_or(crate::CompoundBlurSizeMode::Stretch);
            let invert_blur = match effect.evaluate_parameter(&invert_blur_id, context.time) {
                Some(PropertyValue::Bool(value)) => value,
                Some(_) => {
                    return Err(invalid("复合模糊的反转模糊参数必须是开关".to_string()));
                }
                None => false,
            };
            let grade = crate::CompoundBlurGrade::new(blur_layer, max_blur, size_mode, invert_blur)
                .map_err(|error| {
                    invalid(format!("复合模糊的参数 {} 超出范围", error.parameter()))
                })?;
            // Layer 0 means "no radius map" and a non-positive maximum radius
            // is a pixel-for-pixel identity, so neither needs a node.
            if grade.is_identity() {
                return Ok(());
            }
            let auxiliary = graph.append_external_input(
                blur_layer,
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                EffectColorDomainContract::SCENE_LINEAR,
            );
            // The sampler only ever reads the primary grid: the fit ratio
            // lives in the kernel's reference uv, so no delivery affine may
            // be applied a second time.
            let sampling = match size_mode {
                crate::CompoundBlurSizeMode::Stretch => {
                    crate::AuxiliarySampling::PRIMARY_GRID_LINEAR_CLAMP
                }
                crate::CompoundBlurSizeMode::CenterCrop => crate::AuxiliarySampling::new(
                    crate::AuxiliaryCoordinateMapping::PrimaryGrid,
                    crate::AuxiliaryFilter::Linear,
                    crate::AuxiliaryOutOfBounds::Transparent,
                ),
            };
            let output = graph.add_auxiliary_effect(
                graph.current_output(),
                auxiliary,
                EffectRenderOp::CompoundBlur { grade },
                crate::AuxiliaryRole::Map,
                sampling,
            );
            graph.set_current_output(output);
            Ok(())
        })
    }),
};
