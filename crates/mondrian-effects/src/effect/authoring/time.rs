//! Property schemas and graph factories for time.

use super::*;

pub(super) static MOTION_DEBLUR: Builtin = Builtin {
    define: |properties, effect_type| {
        crate::effect::flow::define(properties, effect_type, "运动去模糊");
        define_builtin_property(
            properties,
            effect_type,
            "duration",
            "运动去模糊",
            "模糊持续时间（单侧帧数）",
            PropertyValue::Int(1),
            Some(1.),
            Some(3.),
            Some(1.),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "method",
            "运动去模糊",
            "去模糊方法",
            "standard",
            [("standard", "标准"), ("high_quality", "高质量")]
                .into_iter()
                .map(|(key, label)| {
                    ParameterEnumOption::new(
                        key,
                        label,
                        format!("mondrian.effect.motion_deblur.method.{key}"),
                    )
                })
                .collect(),
        );
        for (key, label, default, max) in [
            ("strength", "强度", 100., 200.),
            ("sensitivity", "抖动敏感度", 50., 100.),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                key,
                "运动去模糊",
                label,
                PropertyValue::Float(default),
                Some(0.),
                Some(max),
                Some(0.1),
            );
        }
    },
    factory: Factory::Frame(|kind| {
        let [duration, method, strength, sensitivity] =
            ["duration", "method", "strength", "sensitivity"]
                .map(|key| builtin_parameter_id(kind, key));
        Arc::new(move |effect, context, graph| {
            use crate::motion_deblur::{Deblur, Method, MotionDeblurGrade};
            let invalid = |reason: &str| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: reason.into(),
            };
            let float = |key, default| match effect.evaluate_parameter(key, context.time) {
                Some(PropertyValue::Float(v)) => Ok(v),
                None => Ok(default),
                _ => Err(invalid("expected a percentage for motion deblur")),
            };
            let controls = Deblur {
                duration: match effect.evaluate_parameter(&duration, context.time) {
                    Some(PropertyValue::Int(n)) => n,
                    None => 1,
                    _ => return Err(invalid("duration must be a whole number of frames")),
                },
                method: match effect.evaluate_parameter(&method, context.time) {
                    Some(PropertyValue::Enum(key)) if key == "high_quality" => Method::HighQuality,
                    Some(PropertyValue::Enum(key)) if key == "standard" => Method::Standard,
                    None => Method::Standard,
                    _ => return Err(invalid("unknown motion deblur method")),
                },
                strength: float(&strength, 100.)?,
                sensitivity: float(&sensitivity, 50.)?,
            };
            if controls.strength == 0. || controls.sensitivity == 0. {
                return Ok(());
            }
            let frame = context
                .frame_context
                .ok_or_else(|| invalid("motion deblur requires the owner frame grid"))?;
            if let Some(grade) = MotionDeblurGrade::new(
                controls,
                frame,
                context.time,
                context.working_color_space.luminance_coefficients(),
            )
            .map_err(invalid)?
            {
                graph.append_unary(EffectRenderOp::MotionDeblur {
                    grade: Arc::new(grade.with_algorithm(crate::effect::flow::algorithm(effect)?)),
                });
            }
            Ok(())
        })
    }),
};

pub(super) static MOTION_BLUR: Builtin = Builtin {
    define: |properties, effect_type| {
        crate::effect::flow::define(properties, effect_type, "运动模糊");
        for (key, label, default, min, max, step) in [
            (
                "shutter_control",
                "快门控制（1 居中，2 尾随）",
                PropertyValue::Int(1),
                1.,
                2.,
                1.,
            ),
            (
                "shutter_angle",
                "快门角度",
                PropertyValue::Float(180.),
                0.,
                5000.,
                0.1,
            ),
            (
                "shutter_samples",
                "快门采样",
                PropertyValue::Int(5),
                1.,
                256.,
                1.,
            ),
            (
                "vector_detail",
                "矢量详细信息",
                PropertyValue::Int(20),
                5.,
                100.,
                1.,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                key,
                "运动模糊",
                label,
                default,
                Some(min),
                Some(max),
                Some(step),
            );
        }
    },
    factory: Factory::Frame(|kind| {
        let [control, angle, samples, detail] = [
            "shutter_control",
            "shutter_angle",
            "shutter_samples",
            "vector_detail",
        ]
        .map(|key| builtin_parameter_id(kind, key));
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: &str| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: reason.into(),
            };
            let integer = |id, default| match effect.evaluate_parameter(id, context.time) {
                Some(PropertyValue::Int(v)) => Ok(v),
                None => Ok(default),
                _ => Err(invalid("motion blur requires integral shutter settings")),
            };
            let shutter = crate::motion_blur::Shutter {
                control: integer(&control, 1)?,
                angle: match effect.evaluate_parameter(&angle, context.time) {
                    Some(PropertyValue::Float(v)) => v,
                    None => 180.,
                    _ => return Err(invalid("shutter angle must be a float")),
                },
                samples: integer(&samples, 5)?,
                detail: integer(&detail, 20)?,
            };
            if shutter.angle == 0. || shutter.samples == 1 {
                return Ok(());
            }
            let frame = context
                .frame_context
                .ok_or_else(|| invalid("motion blur requires the owner frame grid"))?;
            if let Some(grade) = crate::motion_blur::MotionBlurGrade::new(
                shutter,
                frame,
                context.time,
                context.working_color_space.luminance_coefficients(),
            )
            .map_err(invalid)?
            {
                graph.append_unary(EffectRenderOp::MotionBlur {
                    grade: Arc::new(grade.with_algorithm(crate::effect::flow::algorithm(effect)?)),
                });
            }
            Ok(())
        })
    }),
};

pub(super) static ECHO: Builtin = Builtin {
    define: |properties, effect_type| {
        for (parameter, name, value, minimum, maximum, step) in [
            (
                "echo_time",
                "残影时间",
                crate::ECHO_DEFAULT_TIME_SECONDS,
                -f64::from(crate::ECHO_MAX_TIME_SECONDS),
                f64::from(crate::ECHO_MAX_TIME_SECONDS),
                0.0001,
            ),
            (
                "echo_count",
                "数量",
                crate::ECHO_DEFAULT_COUNT as f32,
                0.0,
                f64::from(crate::ECHO_MAX_TAPS),
                1.0,
            ),
            (
                "starting_intensity",
                "起始强度",
                crate::ECHO_DEFAULT_STARTING_INTENSITY,
                0.0,
                1.0,
                0.01,
            ),
            (
                "decay",
                "衰减",
                crate::ECHO_DEFAULT_DECAY_PERCENT,
                0.0,
                f64::from(crate::ECHO_MAX_DECAY_PERCENT),
                0.1,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "残影",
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
            "operator",
            "残影",
            "运算符",
            crate::EchoOperator::Add.as_key(),
            crate::EchoOperator::ALL
                .into_iter()
                .map(|operator| {
                    ParameterEnumOption::new(
                        operator.as_key(),
                        operator.label(),
                        format!("mondrian.effect.echo.operator.{}", operator.as_key()),
                    )
                })
                .collect(),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let echo_time_id = builtin_parameter_id(effect_type, "echo_time");
        let echo_count_id = builtin_parameter_id(effect_type, "echo_count");
        let starting_intensity_id = builtin_parameter_id(effect_type, "starting_intensity");
        let decay_id = builtin_parameter_id(effect_type, "decay");
        let operator_id = builtin_parameter_id(effect_type, "operator");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let operator = match effect.evaluate_parameter(&operator_id, context.time) {
                Some(PropertyValue::Enum(key)) => {
                    crate::EchoOperator::from_key(&key).ok_or_else(|| {
                        invalid(format!("echo operator {key} is not a declared option"))
                    })?
                }
                Some(_) => return Err(invalid("echo operator must be an enum".to_owned())),
                None => crate::EchoOperator::Add,
            };
            let authored_count = effect.evaluate_f32_parameter(
                &echo_count_id,
                context.time,
                crate::ECHO_DEFAULT_COUNT as f32,
            );
            let count = if authored_count.is_finite() && authored_count > 0.0 {
                authored_count.round() as u32
            } else {
                0
            };
            let grade = crate::EchoGrade::new(
                effect.evaluate_f32_parameter(
                    &echo_time_id,
                    context.time,
                    crate::ECHO_DEFAULT_TIME_SECONDS,
                ),
                count,
                effect.evaluate_f32_parameter(
                    &starting_intensity_id,
                    context.time,
                    crate::ECHO_DEFAULT_STARTING_INTENSITY,
                ),
                effect.evaluate_f32_parameter(
                    &decay_id,
                    context.time,
                    crate::ECHO_DEFAULT_DECAY_PERCENT,
                ),
                operator,
            )
            .map_err(|error| invalid(error.to_string()))?;
            let taps = grade.taps();
            if taps.is_empty() {
                return Ok(());
            }
            let source = graph.current_output();
            let mut accumulated = source;
            for tap in taps {
                let sampled = graph.add_unary_from(
                    source,
                    EffectRenderOp::TemporalFrameBlend { sample_offset: tap.offset(), mix: 1.0 },
                );
                accumulated =
                    graph.add_blend(accumulated, sampled, operator.blend_mode(), tap.weight());
            }
            graph.set_current_output(accumulated);
            Ok(())
        })
    }),
};

pub(super) static POSTERIZE_TIME: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "frame_rate",
            "抽帧",
            "帧速率",
            PropertyValue::Float(crate::POSTERIZE_TIME_DEFAULT_RATE as f32),
            Some(crate::POSTERIZE_TIME_MIN_RATE),
            Some(crate::POSTERIZE_TIME_MAX_RATE),
            Some(0.001),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let frame_rate_id = builtin_parameter_id(effect_type, "frame_rate");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let grade = crate::PosterizeTimeGrade::new(f64::from(effect.evaluate_f32_parameter(
                &frame_rate_id,
                context.time,
                crate::POSTERIZE_TIME_DEFAULT_RATE as f32,
            )))
            .map_err(|error| invalid(error.to_string()))?;
            let offset =
                grade.sample_offset(context.time).map_err(|error| invalid(error.to_string()))?;
            if offset.is_zero() {
                // Already on the held grid: the pass-through chain is the
                // effect, and emitting a zero-offset read would only add a
                // device dispatch that copies a frame onto itself.
                return Ok(());
            }
            let source = graph.current_output();
            let held = graph.add_unary_from(
                source,
                EffectRenderOp::TemporalFrameBlend { sample_offset: offset, mix: 1.0 },
            );
            graph.set_current_output(held);
            Ok(())
        })
    }),
};

pub(super) static TIMEWARP: Builtin = Builtin {
    define: |properties, _| timewarp::define_properties(properties),
    factory: Factory::Prepared(|_| Arc::new(|effect, _, _| timewarp::prepare(effect))),
};

pub(super) static DEFLICKER: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_enum_property(
            properties,
            effect_type,
            "stabilize",
            "去闪烁",
            "稳定",
            crate::DeflickerStabilize::Levels.key(),
            crate::DeflickerStabilize::ALL
                .into_iter()
                .map(|stabilize| {
                    let (label, message_id) = match stabilize {
                        crate::DeflickerStabilize::Brightness => {
                            ("亮度", "builtin.deflicker.stabilize.brightness")
                        }
                        crate::DeflickerStabilize::Levels => {
                            ("色阶", "builtin.deflicker.stabilize.levels")
                        }
                        crate::DeflickerStabilize::Curves => {
                            ("曲线", "builtin.deflicker.stabilize.curves")
                        }
                    };
                    ParameterEnumOption::new(stabilize.key(), label, message_id)
                })
                .collect(),
        );
        for (parameter, label, value) in [
            ("black_point", "黑场", crate::DEFLICKER_DEFAULT_BLACK_POINT),
            ("midpoint", "中点", crate::DEFLICKER_DEFAULT_MIDPOINT),
            ("white_point", "白场", crate::DEFLICKER_DEFAULT_WHITE_POINT),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "去闪烁",
                label,
                PropertyValue::Vec2(glam::Vec2::new(value[0], value[1])),
                Some(-f64::from(crate::DEFLICKER_MAX_COORDINATE)),
                Some(f64::from(crate::DEFLICKER_MAX_COORDINATE)),
                Some(1.0),
            );
        }
        define_builtin_property(
            properties,
            effect_type,
            "sample_size",
            "去闪烁",
            "采样半径",
            PropertyValue::Float(crate::DEFLICKER_DEFAULT_SAMPLE_SIZE),
            Some(f64::from(crate::DEFLICKER_MIN_SAMPLE_SIZE)),
            Some(f64::from(crate::DEFLICKER_MAX_SAMPLE_SIZE)),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let stabilize_id = builtin_parameter_id(effect_type, "stabilize");
        let black_point_id = builtin_parameter_id(effect_type, "black_point");
        let midpoint_id = builtin_parameter_id(effect_type, "midpoint");
        let white_point_id = builtin_parameter_id(effect_type, "white_point");
        let sample_size_id = builtin_parameter_id(effect_type, "sample_size");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let frame = context
                .frame_context
                .ok_or_else(|| invalid("deflicker requires the sequence frame grid".to_owned()))?;
            let range = frame.available_range();
            let in_range =
                range.contains(context.time).map_err(|error| invalid(error.to_string()))?;
            if !in_range {
                return Err(invalid(
                    "deflicker time must lie inside the clip's half-open available range"
                        .to_owned(),
                ));
            }
            let reference_offset = range
                .start
                .checked_sub(context.time)
                .map_err(|error| invalid(error.to_string()))?;
            let history_span = range.duration;
            let stabilize = match effect.evaluate_parameter(&stabilize_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::DeflickerStabilize::from_key(&key)
                    .map_err(|error| invalid(error.to_string()))?,
                Some(_) => {
                    return Err(invalid(
                        "deflicker stabilize must be an enumeration".to_owned(),
                    ));
                }
                None => crate::DeflickerStabilize::default(),
            };
            let sampling_at =
                |time: TimelineTime| -> Result<crate::DeflickerSampling, EffectGraphBuildError> {
                    let point = |id: &mondrian_core::ParameterId,
                                 parameter: &'static str,
                                 fallback: [f32; 2]|
                     -> Result<[f32; 2], EffectGraphBuildError> {
                        match effect.evaluate_parameter(id, time) {
                            Some(PropertyValue::Vec2(point)) => Ok([point.x, point.y]),
                            Some(_) => Err(invalid(format!(
                                "deflicker {parameter} must be a 2D pixel point"
                            ))),
                            None => Ok(fallback),
                        }
                    };
                    let sample_size = match effect.evaluate_parameter(&sample_size_id, time) {
                        Some(PropertyValue::Float(value)) => value,
                        Some(_) => {
                            return Err(invalid(
                                "deflicker sample_size must be a float".to_owned(),
                            ));
                        }
                        None => crate::DEFLICKER_DEFAULT_SAMPLE_SIZE,
                    };
                    crate::DeflickerSampling::new(
                        point(
                            &black_point_id,
                            "black_point",
                            crate::DEFLICKER_DEFAULT_BLACK_POINT,
                        )?,
                        point(&midpoint_id, "midpoint", crate::DEFLICKER_DEFAULT_MIDPOINT)?,
                        point(
                            &white_point_id,
                            "white_point",
                            crate::DEFLICKER_DEFAULT_WHITE_POINT,
                        )?,
                        sample_size,
                    )
                    .map_err(|error| invalid(error.to_string()))
                };
            let current = sampling_at(context.time)?;
            let reference = sampling_at(range.start)?;
            let grade = crate::DeflickerGrade::new(
                stabilize,
                current,
                reference,
                reference_offset,
                history_span,
                context.working_color_space.luminance_coefficients(),
            )
            .map_err(|error| invalid(error.to_string()))?;
            // Always append, even at the first frame where the reference
            // offset is zero: sampled evaluations must keep identical stage
            // contracts and later frames must not change the graph shape.
            graph.append_unary(EffectRenderOp::Deflicker { grade });
            Ok(())
        })
    }),
};
