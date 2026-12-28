//! Property schemas and graph factories for layer operations.

use super::*;

pub(super) static CHANNEL_COMBINER: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "use_second_layer",
            "第二图层",
            "使用第二图层",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "source_layer",
            "第二图层",
            "旧版源图层槽位",
            PropertyValue::Int(6),
            Some(1.0),
            Some(19.0),
            Some(1.0),
        );
        for (parameter, name, default, channels) in [
            (
                "from",
                "自",
                crate::ChannelCombinerChannel::Alpha,
                &crate::ChannelCombinerChannel::SOURCE_ALL[..],
            ),
            (
                "to",
                "至",
                crate::ChannelCombinerChannel::RedGreen,
                &crate::ChannelCombinerChannel::DESTINATION_ALL[..],
            ),
        ] {
            let options = channels
                .iter()
                .map(|channel| {
                    let key = channel.key();
                    ParameterEnumOption::new(
                        key,
                        channel.label(),
                        format!("mondrian.effect.channel_combiner.{parameter}.{key}"),
                    )
                })
                .collect();
            define_builtin_enum_property(
                properties,
                effect_type,
                parameter,
                "通道合成器",
                name,
                default.key(),
                options,
            );
        }
        define_builtin_property(
            properties,
            effect_type,
            "invert",
            "通道合成器",
            "反转",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "solid_alpha",
            "通道合成器",
            "纯色 Alpha",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        properties.define(EffectNode::channel_combiner_second_layer_source_descriptor());
    },
    factory: Factory::Frame(|effect_type| {
        let use_second_layer_id = builtin_parameter_id(effect_type, "use_second_layer");
        let source_layer_id = builtin_parameter_id(effect_type, "source_layer");
        let second_layer_source_id = builtin_parameter_id(effect_type, "second_layer_source");
        let from_id = builtin_parameter_id(effect_type, "from");
        let to_id = builtin_parameter_id(effect_type, "to");
        let invert_id = builtin_parameter_id(effect_type, "invert");
        let solid_alpha_id = builtin_parameter_id(effect_type, "solid_alpha");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let use_second_layer =
                match effect.evaluate_parameter(&use_second_layer_id, context.time) {
                    Some(PropertyValue::Bool(value)) => value,
                    Some(_) => {
                        return Err(invalid(
                            crate::ChannelCombinerError::SecondLayer.to_string(),
                        ));
                    }
                    None => false,
                };
            // Keep validating legacy values. An ordinal never identifies a
            // source in the current project.
            let source_layer = match effect.evaluate_parameter(&source_layer_id, context.time) {
                Some(PropertyValue::Int(value)) => value,
                Some(_) => {
                    return Err(invalid(
                        crate::ChannelCombinerError::SourceLayer.to_string(),
                    ));
                }
                None => 6,
            };
            if !(1..=19).contains(&source_layer) {
                return Err(invalid(
                    crate::ChannelCombinerError::SourceLayer.to_string(),
                ));
            }
            let source = effect
                .evaluate_enum_parameter(&from_id, context.time)
                .and_then(|key| {
                    crate::ChannelCombinerChannel::SOURCE_ALL
                        .iter()
                        .copied()
                        .find(|channel| channel.key() == key)
                })
                .ok_or_else(|| invalid(crate::ChannelCombinerError::SourceChannel.to_string()))?;
            let destination = effect
                .evaluate_enum_parameter(&to_id, context.time)
                .and_then(|key| {
                    crate::ChannelCombinerChannel::DESTINATION_ALL
                        .iter()
                        .copied()
                        .find(|channel| channel.key() == key)
                })
                .ok_or_else(|| {
                    invalid(crate::ChannelCombinerError::DestinationChannel.to_string())
                })?;
            let invert = match effect.evaluate_parameter(&invert_id, context.time) {
                Some(PropertyValue::Bool(value)) => value,
                Some(_) => false,
                None => false,
            };
            let solid_alpha = match effect.evaluate_parameter(&solid_alpha_id, context.time) {
                Some(PropertyValue::Float(value)) => value,
                Some(_) => {
                    return Err(invalid(crate::ChannelCombinerError::SolidAlpha.to_string()));
                }
                None => 0.0,
            };
            let grade = crate::ChannelCombinerGrade::new(
                source,
                destination,
                invert,
                solid_alpha,
                context.working_color_space.luminance_coefficients(),
            )
            .map_err(|error| invalid(error.to_string()))?;
            if use_second_layer {
                let auxiliary = graph.append_visual_source_input(
                    effect,
                    &second_layer_source_id,
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    EffectColorDomainContract::SCENE_LINEAR,
                )?;
                let output = graph.add_auxiliary_effect_with_role(
                    graph.current_output(),
                    auxiliary,
                    EffectRenderOp::ChannelCombiner { grade },
                    crate::AuxiliaryRole::Layer,
                );
                graph.set_current_output(output);
            } else if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::ChannelCombiner { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static BLEND: Builtin = Builtin {
    define: |properties, effect_type| {
        const GROUP: &str = "混合";
        define_builtin_property(
            properties,
            effect_type,
            "layer",
            GROUP,
            "与图层混合",
            PropertyValue::Int(crate::blend::DEFAULT_LAYER as i64),
            Some(crate::BLEND_MIN_LAYER as f64),
            Some(crate::BLEND_MAX_LAYER as f64),
            Some(1.0),
        );
        let modes = crate::BlendMode::ALL
            .into_iter()
            .map(|mode| {
                ParameterEnumOption::new(
                    mode.as_key(),
                    mode.label(),
                    format!("mondrian.effect.blend.mode.{}", mode.as_key()),
                )
            })
            .collect();
        define_builtin_enum_property(
            properties,
            effect_type,
            "mode",
            GROUP,
            "模式",
            crate::BlendMode::ColorOnly.as_key(),
            modes,
        );
        define_builtin_property(
            properties,
            effect_type,
            "blend_with_original",
            GROUP,
            "与原始图像混合",
            PropertyValue::Float(crate::DEFAULT_BLEND_WITH_ORIGINAL),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        let size_modes = crate::BlendSizeMode::ALL
            .into_iter()
            .map(|mode| {
                ParameterEnumOption::new(
                    mode.as_key(),
                    mode.label(),
                    format!("mondrian.effect.blend.size_mode.{}", mode.as_key()),
                )
            })
            .collect();
        define_builtin_enum_property(
            properties,
            effect_type,
            "size_mode",
            GROUP,
            "如果图层大小不同",
            crate::BlendSizeMode::Stretch.as_key(),
            size_modes,
        );
    },
    factory: Factory::Frame(|effect_type| {
        let layer_id = builtin_parameter_id(effect_type, "layer");
        let mode_id = builtin_parameter_id(effect_type, "mode");
        let blend_with_original_id = builtin_parameter_id(effect_type, "blend_with_original");
        let size_mode_id = builtin_parameter_id(effect_type, "size_mode");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let layer = match effect.evaluate_parameter(&layer_id, context.time) {
                Some(PropertyValue::Int(value))
                    if (crate::BLEND_MIN_LAYER as i64..=crate::BLEND_MAX_LAYER as i64)
                        .contains(&value) =>
                {
                    value as u32
                }
                Some(_) => {
                    return Err(invalid(format!(
                        "混合的图层参数必须是 {} 到 {} 之间的整数",
                        crate::BLEND_MIN_LAYER,
                        crate::BLEND_MAX_LAYER
                    )));
                }
                None => crate::blend::DEFAULT_LAYER,
            };
            let mode = effect
                .evaluate_enum_parameter(&mode_id, context.time)
                .and_then(|key| crate::BlendMode::from_key(&key))
                .unwrap_or(crate::BlendMode::ColorOnly);
            let size_mode = effect
                .evaluate_enum_parameter(&size_mode_id, context.time)
                .and_then(|key| crate::BlendSizeMode::from_key(&key))
                .unwrap_or(crate::BlendSizeMode::Stretch);
            let blend_with_original =
                match effect.evaluate_parameter(&blend_with_original_id, context.time) {
                    Some(PropertyValue::Float(value)) => value,
                    Some(_) => {
                        return Err(invalid("混合的与原始图像混合参数必须是数值".to_string()));
                    }
                    None => crate::DEFAULT_BLEND_WITH_ORIGINAL,
                };
            let grade = crate::BlendGrade::new(layer, mode, blend_with_original, size_mode)
                .map_err(|error| invalid(format!("混合的参数 {} 超出范围", error.parameter())))?;
            // Layer 0 means "no second layer" and a full mix with the
            // original is the identity, so neither needs a graph node.
            if grade.layer() == crate::BLEND_MIN_LAYER
                || grade.blend_with_original() >= crate::DEFAULT_BLEND_WITH_ORIGINAL
            {
                return Ok(());
            }
            let auxiliary = graph.append_external_input(
                grade.layer(),
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                EffectColorDomainContract::SCENE_LINEAR,
            );
            // The centre-crop window can address pixels the layer does not
            // cover, and those must read as transparent instead of
            // repeating the border texel; the plain stretch keeps the
            // clamped border.
            let sampling = match size_mode {
                crate::BlendSizeMode::Stretch => {
                    crate::AuxiliarySampling::FRAME_TRANSFORM_LINEAR_CLAMP
                }
                crate::BlendSizeMode::CenterCrop => crate::AuxiliarySampling::new(
                    crate::AuxiliaryCoordinateMapping::FrameTransform,
                    crate::AuxiliaryFilter::Linear,
                    crate::AuxiliaryOutOfBounds::Transparent,
                ),
            };
            let output = graph.add_auxiliary_effect(
                graph.current_output(),
                auxiliary,
                EffectRenderOp::Blend { grade },
                crate::AuxiliaryRole::Layer,
                sampling,
            );
            graph.set_current_output(output);
            Ok(())
        })
    }),
};

pub(super) static COMPOUND_ARITHMETIC: Builtin = Builtin {
    define: |properties, effect_type| {
        const GROUP: &str = "复合运算";
        define_builtin_property(
            properties,
            effect_type,
            "layer",
            GROUP,
            "第二个源图层",
            PropertyValue::Int(crate::COMPOUND_DEFAULT_LAYER as i64),
            Some(crate::COMPOUND_MIN_LAYER as f64),
            Some(crate::COMPOUND_MAX_LAYER as f64),
            Some(1.0),
        );
        let operators = crate::CompoundOperator::ALL
            .into_iter()
            .map(|operator| {
                ParameterEnumOption::new(
                    operator.as_key(),
                    operator.label(),
                    format!(
                        "mondrian.effect.compound_arithmetic.operator.{}",
                        operator.as_key()
                    ),
                )
            })
            .collect();
        define_builtin_enum_property(
            properties,
            effect_type,
            "operator",
            GROUP,
            "运算符",
            crate::CompoundOperator::Copy.as_key(),
            operators,
        );
        let channels = crate::CompoundChannels::ALL
            .into_iter()
            .map(|mode| {
                ParameterEnumOption::new(
                    mode.as_key(),
                    mode.label(),
                    format!(
                        "mondrian.effect.compound_arithmetic.channels.{}",
                        mode.as_key()
                    ),
                )
            })
            .collect();
        define_builtin_enum_property(
            properties,
            effect_type,
            "channels",
            GROUP,
            "在通道上运算",
            crate::CompoundChannels::Rgb.as_key(),
            channels,
        );
        let overflows = crate::CompoundOverflow::ALL
            .into_iter()
            .map(|rule| {
                ParameterEnumOption::new(
                    rule.as_key(),
                    rule.label(),
                    format!(
                        "mondrian.effect.compound_arithmetic.overflow.{}",
                        rule.as_key()
                    ),
                )
            })
            .collect();
        define_builtin_enum_property(
            properties,
            effect_type,
            "overflow",
            GROUP,
            "溢出特性",
            crate::CompoundOverflow::Clip.as_key(),
            overflows,
        );
        let stretches = crate::CompoundStretch::ALL
            .into_iter()
            .map(|fit| {
                ParameterEnumOption::new(
                    fit.as_key(),
                    fit.label(),
                    format!(
                        "mondrian.effect.compound_arithmetic.stretch.{}",
                        fit.as_key()
                    ),
                )
            })
            .collect();
        define_builtin_enum_property(
            properties,
            effect_type,
            "stretch",
            GROUP,
            "伸缩第二个源以适合",
            crate::CompoundStretch::Stretch.as_key(),
            stretches,
        );
        define_builtin_property(
            properties,
            effect_type,
            "blend_with_original",
            GROUP,
            "与原始图像混合",
            PropertyValue::Float(crate::COMPOUND_DEFAULT_BLEND_WITH_ORIGINAL),
            Some(0.0),
            Some(100.0),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let layer_id = builtin_parameter_id(effect_type, "layer");
        let operator_id = builtin_parameter_id(effect_type, "operator");
        let channels_id = builtin_parameter_id(effect_type, "channels");
        let overflow_id = builtin_parameter_id(effect_type, "overflow");
        let stretch_id = builtin_parameter_id(effect_type, "stretch");
        let blend_with_original_id = builtin_parameter_id(effect_type, "blend_with_original");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let layer = match effect.evaluate_parameter(&layer_id, context.time) {
                Some(PropertyValue::Int(value))
                    if (crate::COMPOUND_MIN_LAYER as i64..=crate::COMPOUND_MAX_LAYER as i64)
                        .contains(&value) =>
                {
                    value as u32
                }
                Some(_) => {
                    return Err(invalid(format!(
                        "复合运算的第二个源图层必须在 {} 到 {} 之间",
                        crate::COMPOUND_MIN_LAYER,
                        crate::COMPOUND_MAX_LAYER
                    )));
                }
                None => crate::COMPOUND_DEFAULT_LAYER,
            };
            let operator = effect
                .evaluate_enum_parameter(&operator_id, context.time)
                .and_then(|key| crate::CompoundOperator::from_key(&key))
                .unwrap_or(crate::CompoundOperator::Copy);
            let channels = effect
                .evaluate_enum_parameter(&channels_id, context.time)
                .and_then(|key| crate::CompoundChannels::from_key(&key))
                .unwrap_or(crate::CompoundChannels::Rgb);
            let overflow = effect
                .evaluate_enum_parameter(&overflow_id, context.time)
                .and_then(|key| crate::CompoundOverflow::from_key(&key))
                .unwrap_or(crate::CompoundOverflow::Clip);
            let stretch = effect
                .evaluate_enum_parameter(&stretch_id, context.time)
                .and_then(|key| crate::CompoundStretch::from_key(&key))
                .unwrap_or(crate::CompoundStretch::Stretch);
            let blend_with_original =
                match effect.evaluate_parameter(&blend_with_original_id, context.time) {
                    Some(PropertyValue::Float(value)) => value,
                    Some(_) => {
                        return Err(invalid(
                            "复合运算的与原始图像混合参数必须是数值".to_string(),
                        ));
                    }
                    None => crate::COMPOUND_DEFAULT_BLEND_WITH_ORIGINAL,
                };
            let grade = crate::CompoundArithmeticGrade::new(
                layer,
                operator,
                channels,
                overflow,
                stretch,
                blend_with_original,
            )
            .map_err(|error| invalid(format!("复合运算的参数 {} 超出范围", error.parameter())))?;
            // Layer 0 means "no second layer" and the documented maximum mix
            // with the original is the identity, so neither needs a node.
            if grade.layer() == crate::COMPOUND_MIN_LAYER || grade.blend_with_original() >= 100.0 {
                return Ok(());
            }
            let auxiliary = graph.append_external_input(
                layer,
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                EffectColorDomainContract::SCENE_LINEAR,
            );
            // Both fits read the layer on this frame's own grid; the size
            // ratio lives in the kernel's reference uv, so no delivery
            // affine may be applied a second time.
            let sampling = crate::AuxiliarySampling::new(
                crate::AuxiliaryCoordinateMapping::PrimaryGrid,
                crate::AuxiliaryFilter::Linear,
                crate::AuxiliaryOutOfBounds::Transparent,
            );
            let output = graph.add_auxiliary_effect(
                graph.current_output(),
                auxiliary,
                EffectRenderOp::CompoundArithmetic { grade },
                crate::AuxiliaryRole::Layer,
                sampling,
            );
            graph.set_current_output(output);
            Ok(())
        })
    }),
};

pub(super) static CALCULATIONS: Builtin = Builtin {
    define: calculations::define_properties,
    factory: Factory::Frame(calculations::graph_builder),
};

pub(super) static SET_CHANNELS: Builtin = Builtin {
    define: set_channels::define_properties,
    factory: Factory::Frame(set_channels::graph_builder),
};

pub(super) static ANAGLYPH_STEREO: Builtin = Builtin {
    define: anaglyph_stereo::define_properties,
    factory: Factory::Frame(anaglyph_stereo::graph_builder),
};

pub(super) static SOLID_COMPOSITE: Builtin = Builtin {
    define: |properties, effect_type| {
        const GROUP: &str = "固态层合成";
        for (key, label) in [
            ("source_opacity", "源不透明度"),
            ("opacity", "纯色不透明度"),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                key,
                GROUP,
                label,
                PropertyValue::Float(100.0),
                Some(0.0),
                Some(100.0),
                Some(0.1),
            );
        }
        define_builtin_property(
            properties,
            effect_type,
            "color",
            GROUP,
            "纯色",
            PropertyValue::Color(mondrian_core::Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }),
            None,
            None,
            None,
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "blend_mode",
            GROUP,
            "混合模式",
            "normal",
            crate::solid_composite::MODES
                .iter()
                .map(|(key, label, _)| {
                    ParameterEnumOption::new(
                        *key,
                        *label,
                        format!("mondrian.effect.solid_composite.blend_mode.{key}"),
                    )
                })
                .collect(),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let source_id = builtin_parameter_id(effect_type, "source_opacity");
        let opacity_id = builtin_parameter_id(effect_type, "opacity");
        let color_id = builtin_parameter_id(effect_type, "color");
        let mode_id = builtin_parameter_id(effect_type, "blend_mode");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let source_opacity = effect.evaluate_f32_parameter(&source_id, context.time, 100.0);
            let opacity = effect.evaluate_f32_parameter(&opacity_id, context.time, 100.0);
            let color = match effect.evaluate_parameter(&color_id, context.time) {
                Some(PropertyValue::Color(c)) => [c.r, c.g, c.b, c.a],
                None => [1.0; 4],
                Some(_) => return Err(invalid("Solid Composite requires an RGBA color".into())),
            };
            let mode = effect
                .evaluate_enum_parameter(&mode_id, context.time)
                .unwrap_or_else(|| "normal".into());
            let grade = crate::SolidCompositeGrade::new(source_opacity, color, opacity, &mode)
                .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::SolidComposite { grade });
            }
            Ok(())
        })
    }),
};
