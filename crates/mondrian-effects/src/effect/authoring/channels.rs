//! Property schemas and graph factories for channels.

use super::*;

pub(super) static INVERT: Builtin = Builtin {
    define: |properties, effect_type| {
        let channels = crate::InvertChannels::ALL
            .into_iter()
            .map(|scope| {
                ParameterEnumOption::new(
                    scope.key(),
                    scope.label(),
                    format!("builtin.invert.channels.{}", scope.key()),
                )
            })
            .collect();
        define_builtin_enum_property(
            properties,
            effect_type,
            "channels",
            "反转",
            "通道",
            "rgb",
            channels,
        );
        define_builtin_property(
            properties,
            effect_type,
            "blend_with_original",
            "反转",
            "与原始图像混合",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(100.0),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let channels_id = builtin_parameter_id(effect_type, "channels");
        let blend_id = builtin_parameter_id(effect_type, "blend_with_original");
        Arc::new(move |effect, context, graph| {
            let channels_key = effect
                .evaluate_enum_parameter(&channels_id, context.time)
                .ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: "invert channel scope is not authored".to_owned(),
                })?;
            let channels = crate::InvertChannels::from_key(&channels_key).ok_or_else(|| {
                EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: format!("unknown invert channel scope `{channels_key}`"),
                }
            })?;
            let blend_with_original =
                effect.evaluate_f32_parameter(&blend_id, context.time, 0.0) / 100.0;
            if blend_with_original < 1.0 - 1.0e-6 {
                graph.append_unary(EffectRenderOp::Invert { channels, blend_with_original });
            }
            Ok(())
        })
    }),
};

pub(super) static SHIFT_CHANNELS: Builtin = Builtin {
    define: |properties, effect_type| {
        for (parameter, label, default) in [
            ("red", "红色取自", "red"),
            ("green", "绿色取自", "green"),
            ("blue", "蓝色取自", "blue"),
            ("alpha", "Alpha 取自", "alpha"),
        ] {
            define_builtin_enum_property(
                properties,
                effect_type,
                parameter,
                "转换通道",
                label,
                default,
                crate::ChannelSource::ALL
                    .into_iter()
                    .map(|source| {
                        ParameterEnumOption::new(
                            source.key(),
                            source.label(),
                            format!("builtin.shift_channels.{parameter}.{}", source.key()),
                        )
                    })
                    .collect(),
            );
        }
    },
    factory: Factory::Frame(|effect_type| {
        let ids = [
            builtin_parameter_id(effect_type, "red"),
            builtin_parameter_id(effect_type, "green"),
            builtin_parameter_id(effect_type, "blue"),
            builtin_parameter_id(effect_type, "alpha"),
        ];
        Arc::new(move |effect, context, graph| {
            let mut outputs = [crate::ChannelSource::Red; 4];
            for (index, id) in ids.iter().enumerate() {
                let key = effect.evaluate_enum_parameter(id, context.time).ok_or_else(|| {
                    EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "shift channels source is not authored".to_owned(),
                    }
                })?;
                outputs[index] = crate::ChannelSource::from_key(&key).ok_or_else(|| {
                    EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: format!("unknown shift channels source `{key}`"),
                    }
                })?;
            }
            let grade = crate::ShiftChannelsGrade::new(
                outputs[0],
                outputs[1],
                outputs[2],
                outputs[3],
                context.working_color_space.luminance_coefficients(),
            );
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::ShiftChannels { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static ARITHMETIC: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_enum_property(
            properties,
            effect_type,
            "operator",
            "通道",
            "运算符",
            crate::ArithmeticOperator::And.as_key(),
            crate::ArithmeticOperator::ALL
                .into_iter()
                .map(|operator| {
                    ParameterEnumOption::new(
                        operator.as_key(),
                        operator.label(),
                        format!("mondrian.effect.arithmetic.operator.{}", operator.as_key()),
                    )
                })
                .collect(),
        );
        for (parameter, name) in [("red", "红色值"), ("green", "绿色值"), ("blue", "蓝色值")]
        {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "通道",
                name,
                PropertyValue::Float(0.0),
                Some(f64::from(crate::ARITHMETIC_MIN_VALUE)),
                Some(f64::from(crate::ARITHMETIC_MAX_VALUE)),
                Some(1.0),
            );
        }
        define_builtin_property(
            properties,
            effect_type,
            "clipping",
            "通道",
            "剪切",
            PropertyValue::Int(1),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let operator_id = builtin_parameter_id(effect_type, "operator");
        let red_id = builtin_parameter_id(effect_type, "red");
        let green_id = builtin_parameter_id(effect_type, "green");
        let blue_id = builtin_parameter_id(effect_type, "blue");
        let clipping_id = builtin_parameter_id(effect_type, "clipping");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let operator = match effect.evaluate_parameter(&operator_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::ArithmeticOperator::from_key(&key)
                    .ok_or_else(|| {
                        invalid(format!(
                            "arithmetic operator {key} is not a declared option"
                        ))
                    })?,
                Some(_) => {
                    return Err(invalid(
                        "arithmetic operator must be an enumeration".to_owned(),
                    ));
                }
                None => crate::ArithmeticOperator::And,
            };
            let clipping = match effect.evaluate_parameter(&clipping_id, context.time) {
                Some(PropertyValue::Int(value)) => value >= 1,
                Some(_) => {
                    return Err(invalid(
                        "arithmetic clipping must be an integer toggle".to_owned(),
                    ));
                }
                None => true,
            };
            let grade = crate::ArithmeticGrade::new(
                operator,
                effect.evaluate_f32_parameter(&red_id, context.time, 0.0),
                effect.evaluate_f32_parameter(&green_id, context.time, 0.0),
                effect.evaluate_f32_parameter(&blue_id, context.time, 0.0),
                clipping,
            )
            .map_err(|error| invalid(error.to_string()))?;
            graph.append_unary(EffectRenderOp::Arithmetic { grade });
            Ok(())
        })
    }),
};

pub(super) static MINIMAX: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_enum_property(
            properties,
            effect_type,
            "operation",
            "最小/最大",
            "操作",
            crate::MinimaxOperation::Minimum.as_key(),
            crate::MinimaxOperation::ALL
                .iter()
                .map(|operation| {
                    ParameterEnumOption::new(
                        operation.as_key(),
                        operation.label(),
                        format!("mondrian.effect.minimax.operation.{}", operation.as_key()),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "radius",
            "最小/最大",
            "半径",
            PropertyValue::Float(crate::MINIMAX_DEFAULT_RADIUS),
            Some(0.0),
            Some(f64::from(crate::MINIMAX_MAX_RADIUS)),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "channel",
            "最小/最大",
            "通道",
            crate::MinimaxChannel::Red.as_key(),
            crate::MinimaxChannel::ALL
                .iter()
                .map(|channel| {
                    ParameterEnumOption::new(
                        channel.as_key(),
                        channel.label(),
                        format!("mondrian.effect.minimax.channel.{}", channel.as_key()),
                    )
                })
                .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "direction",
            "最小/最大",
            "方向",
            crate::MinimaxDirection::Horizontal.as_key(),
            crate::MinimaxDirection::ALL
                .iter()
                .map(|direction| {
                    ParameterEnumOption::new(
                        direction.as_key(),
                        direction.label(),
                        format!("mondrian.effect.minimax.direction.{}", direction.as_key()),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "dont_shrink_edges",
            "最小/最大",
            "不要收缩边缘",
            PropertyValue::Float(crate::MINIMAX_DEFAULT_DONT_SHRINK_EDGES),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let operation_id = builtin_parameter_id(effect_type, "operation");
        let radius_id = builtin_parameter_id(effect_type, "radius");
        let channel_id = builtin_parameter_id(effect_type, "channel");
        let direction_id = builtin_parameter_id(effect_type, "direction");
        let dont_shrink_edges_id = builtin_parameter_id(effect_type, "dont_shrink_edges");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let operation = match effect.evaluate_parameter(&operation_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::MinimaxOperation::from_key(&key)
                    .ok_or_else(|| {
                        invalid(format!("minimax operation {key} is not a declared option"))
                    })?,
                Some(_) => {
                    return Err(invalid(
                        "minimax operation must be an enumeration".to_owned(),
                    ));
                }
                None => crate::MinimaxOperation::Minimum,
            };
            let channel = match effect.evaluate_parameter(&channel_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::MinimaxChannel::from_key(&key)
                    .ok_or_else(|| {
                        invalid(format!("minimax channel {key} is not a declared option"))
                    })?,
                Some(_) => {
                    return Err(invalid("minimax channel must be an enumeration".to_owned()));
                }
                None => crate::MinimaxChannel::Red,
            };
            let direction = match effect.evaluate_parameter(&direction_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::MinimaxDirection::from_key(&key)
                    .ok_or_else(|| {
                        invalid(format!("minimax direction {key} is not a declared option"))
                    })?,
                Some(_) => {
                    return Err(invalid(
                        "minimax direction must be an enumeration".to_owned(),
                    ));
                }
                None => crate::MinimaxDirection::Horizontal,
            };
            let radius = effect.evaluate_f32_parameter(
                &radius_id,
                context.time,
                crate::MINIMAX_DEFAULT_RADIUS,
            );
            let dont_shrink_edges = effect.evaluate_f32_parameter(
                &dont_shrink_edges_id,
                context.time,
                crate::MINIMAX_DEFAULT_DONT_SHRINK_EDGES,
            );
            let grade =
                crate::MinimaxGrade::new(radius, operation, channel, direction, dont_shrink_edges)
                    .map_err(|error| invalid(error.to_string()))?;
            // A zero radius is the identity, so no node is appended.
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Minimax { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static REMOVE_COLOR_MATTING: Builtin = Builtin {
    define: |properties, effect_type| {
        // The default is the exact identity: a black background over which
        // nothing was composited, with the clip on. Both parameters sit in
        // one group because they only make sense together.
        define_builtin_property(
            properties,
            effect_type,
            "background_color",
            "移除颜色遮罩",
            "背景颜色",
            PropertyValue::Color(Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "clip",
            "移除颜色遮罩",
            "剪切",
            PropertyValue::Bool(true),
            None,
            None,
            None,
        );
    },
    factory: Factory::Frame(|effect_type| {
        let background_color_id = builtin_parameter_id(effect_type, "background_color");
        let clip_id = builtin_parameter_id(effect_type, "clip");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            // The colour widget writes all four channels, so the alpha has
            // to be carried through even though the formula reads rgb only.
            let background_color =
                match effect.evaluate_parameter(&background_color_id, context.time) {
                    Some(PropertyValue::Color(color)) => [color.r, color.g, color.b, color.a],
                    Some(_) => {
                        return Err(invalid(
                            crate::RemoveColorMattingError::BackgroundColor.to_string(),
                        ));
                    }
                    None => [0.0, 0.0, 0.0, 1.0],
                };
            let clip = match effect.evaluate_parameter(&clip_id, context.time) {
                Some(PropertyValue::Bool(value)) => value,
                Some(_) => {
                    return Err(invalid(crate::RemoveColorMattingError::Clip.to_string()));
                }
                None => true,
            };
            let grade = crate::RemoveColorMattingGrade::new(background_color, clip)
                .map_err(|error| invalid(error.to_string()))?;
            // A black background with the clip on is the default and maps
            // every in-range sample to itself, so the node is elided.
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::RemoveColorMatting { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static GROW_BOUNDS: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "pixels",
            "范围扩散",
            "像素",
            PropertyValue::Float(10.0),
            Some(0.0),
            Some(f64::from(crate::GROW_BOUNDS_MAX_PIXELS)),
            Some(1.0),
        )
    },
    factory: Factory::Frame(|effect_type| {
        let pixels = builtin_parameter_id(effect_type, "pixels");
        Arc::new(move |effect, context, graph| {
            let value = effect.evaluate_f32_parameter(&pixels, context.time, 10.0);
            let grade = crate::GrowBoundsGrade::new(value).map_err(|error| {
                EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: error.to_string(),
                }
            })?;
            if grade.output_outset() != [0, 0] {
                graph.append_unary(EffectRenderOp::GrowBounds { grade });
            }
            Ok(())
        })
    }),
};
