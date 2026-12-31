//! Property schemas and graph factories for simulation.

use super::*;

pub(super) static CAUSTICS: Builtin = Builtin {
    define: caustics::define_properties,
    factory: Factory::Frame(caustics::graph_builder),
};

pub(super) static SHATTER: Builtin = Builtin {
    define: shatter::define_properties,
    factory: Factory::Prepared(|_| Arc::new(|effect, _, _| shatter::prepare(effect))),
};
pub(super) static FOAM: Builtin = Builtin {
    define: foam::define_properties,
    factory: Factory::Prepared(|_| Arc::new(|effect, _, _| foam::prepare(effect))),
};

pub(super) static CARD_FIELD: Builtin = Builtin {
    define: card_field::define_properties,
    factory: Factory::Frame(card_field::graph_builder),
};

pub(super) static RADIO_WAVES: Builtin = Builtin {
    define: |properties, _| radio_waves::define_properties(properties),
    factory: Factory::Prepared(|_| Arc::new(|effect, _, _| radio_waves::prepare(effect))),
};

pub(super) static PARTICLE_SYSTEM: Builtin = Builtin {
    define: define_particle_properties,
    factory: Factory::Frame(|_| crate::particle_system::graph_builder()),
};

pub(super) static STAR_BURST: Builtin = Builtin {
    define: |properties, effect_type| {
        // The seven authored values mirror the star field: the lattice and
        // the star size, the shading and scatter of the stars, then the
        // motion seed and the blend with the source.
        define_builtin_property(
            properties,
            effect_type,
            "grid_spacing",
            "星空",
            "网格间距",
            PropertyValue::Float(crate::STAR_BURST_DEFAULT_GRID_SPACING),
            Some(crate::STAR_BURST_MIN_GRID_SPACING as f64),
            Some(crate::STAR_BURST_MAX_GRID_SPACING as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "size",
            "星空",
            "尺寸",
            PropertyValue::Float(crate::STAR_BURST_DEFAULT_SIZE),
            Some(crate::STAR_BURST_MIN_SIZE as f64),
            Some(crate::STAR_BURST_MAX_SIZE as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "shading",
            "星空",
            "明暗",
            PropertyValue::Float(crate::STAR_BURST_DEFAULT_SHADING),
            Some(crate::STAR_BURST_MIN_SHADING as f64),
            Some(crate::STAR_BURST_MAX_SHADING as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "scatter",
            "星空",
            "散布",
            PropertyValue::Float(crate::STAR_BURST_DEFAULT_SCATTER),
            Some(crate::STAR_BURST_MIN_SCATTER as f64),
            Some(crate::STAR_BURST_MAX_SCATTER as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "speed",
            "星空",
            "速度",
            PropertyValue::Float(crate::STAR_BURST_DEFAULT_SPEED),
            Some(crate::STAR_BURST_MIN_SPEED as f64),
            Some(crate::STAR_BURST_MAX_SPEED as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "phase",
            "星空",
            "相位",
            PropertyValue::Float(crate::STAR_BURST_DEFAULT_PHASE),
            Some(crate::STAR_BURST_MIN_PHASE as f64),
            Some(crate::STAR_BURST_MAX_PHASE as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "blend",
            "星空",
            "与原图像混合",
            PropertyValue::Float(crate::STAR_BURST_DEFAULT_BLEND),
            Some(crate::STAR_BURST_MIN_BLEND as f64),
            Some(crate::STAR_BURST_MAX_BLEND as f64),
            Some(0.01),
        );
    },
    factory: Factory::Frame(|_| {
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
                    Some(_) => Err(invalid(format!("星空的参数 {parameter} 必须是数值"))),
                    None => Ok(fallback),
                }
            }
            let defaults = crate::StarBurstParameters::default();
            let mut parameters = defaults;
            for (parameter, fallback) in [
                ("grid_spacing", defaults.grid_spacing),
                ("size", defaults.size),
                ("shading", defaults.shading),
                ("scatter", defaults.scatter),
                ("speed", defaults.speed),
                ("phase", defaults.phase),
                ("blend", defaults.blend),
            ] {
                let value = read(effect, context, &invalid, parameter, fallback)?;
                match parameter {
                    "grid_spacing" => parameters.grid_spacing = value,
                    "size" => parameters.size = value,
                    "shading" => parameters.shading = value,
                    "scatter" => parameters.scatter = value,
                    "speed" => parameters.speed = value,
                    "phase" => parameters.phase = value,
                    "blend" => parameters.blend = value,
                    _ => {}
                }
            }
            let grade = crate::StarBurstGrade::new(parameters)
                .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::StarBurst { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static PIXEL_BURST: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "force",
            "像素爆散",
            "初速度（像素/秒）",
            PropertyValue::Double(crate::PIXEL_BURST_DEFAULT_FORCE),
            Some(crate::PIXEL_BURST_MIN_FORCE),
            Some(crate::PIXEL_BURST_MAX_FORCE),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "gravity",
            "像素爆散",
            "重力加速度（像素/帧²）",
            PropertyValue::Double(crate::PIXEL_BURST_DEFAULT_GRAVITY),
            Some(crate::PIXEL_BURST_MIN_GRAVITY),
            Some(crate::PIXEL_BURST_MAX_GRAVITY),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "spinning",
            "像素爆散",
            "旋转速度（度/秒）",
            PropertyValue::Double(crate::PIXEL_BURST_DEFAULT_SPINNING),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "force_center",
            "像素爆散",
            "力中心",
            PropertyValue::DoubleVec2(crate::PIXEL_BURST_DEFAULT_FORCE_CENTER),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "direction_randomness",
            "像素爆散",
            "方向随机性",
            PropertyValue::Double(crate::PIXEL_BURST_DEFAULT_DIRECTION_RANDOMNESS),
            Some(crate::PIXEL_BURST_MIN_DIRECTION_RANDOMNESS),
            Some(crate::PIXEL_BURST_MAX_DIRECTION_RANDOMNESS),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "speed_randomness",
            "像素爆散",
            "速度随机性",
            PropertyValue::Double(crate::PIXEL_BURST_DEFAULT_SPEED_RANDOMNESS),
            Some(crate::PIXEL_BURST_MIN_SPEED_RANDOMNESS),
            Some(crate::PIXEL_BURST_MAX_SPEED_RANDOMNESS),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "grid_spacing",
            "像素爆散",
            "网格间距",
            PropertyValue::Double(crate::PIXEL_BURST_DEFAULT_GRID_SPACING),
            Some(crate::PIXEL_BURST_MIN_GRID_SPACING),
            Some(crate::PIXEL_BURST_MAX_GRID_SPACING),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "object",
            "像素爆散",
            "碎片形状",
            &crate::PIXEL_BURST_DEFAULT_OBJECT.to_string(),
            crate::PIXEL_BURST_OBJECT_OPTIONS
                .iter()
                .map(|option| {
                    ParameterEnumOption::new(
                        option.code.to_string(),
                        option.zh.to_string(),
                        format!("mondrian.effect.pixel_burst.object.{}", option.code),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "start_time",
            "像素爆散",
            "开始时间（秒）",
            PropertyValue::Double(crate::PIXEL_BURST_DEFAULT_START_TIME),
            Some(crate::PIXEL_BURST_MIN_START_TIME),
            Some(crate::PIXEL_BURST_MAX_START_TIME),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let force_id = builtin_parameter_id(effect_type, "force");
        let gravity_id = builtin_parameter_id(effect_type, "gravity");
        let spinning_id = builtin_parameter_id(effect_type, "spinning");
        let force_center_id = builtin_parameter_id(effect_type, "force_center");
        let direction_randomness_id = builtin_parameter_id(effect_type, "direction_randomness");
        let speed_randomness_id = builtin_parameter_id(effect_type, "speed_randomness");
        let grid_spacing_id = builtin_parameter_id(effect_type, "grid_spacing");
        let object_id = builtin_parameter_id(effect_type, "object");
        let start_time_id = builtin_parameter_id(effect_type, "start_time");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let number = |id: &ParameterId,
                          name: &str,
                          fallback: f64|
             -> Result<f64, EffectGraphBuildError> {
                match effect.evaluate_parameter(id, context.time) {
                    Some(PropertyValue::Double(value)) => Ok(value),
                    Some(_) => Err(invalid(format!("pixel burst {name} must be a number"))),
                    None => Ok(fallback),
                }
            };
            let point = |id: &ParameterId,
                         name: &str,
                         fallback: [f64; 2]|
             -> Result<[f64; 2], EffectGraphBuildError> {
                match effect.evaluate_parameter(id, context.time) {
                    Some(PropertyValue::DoubleVec2(value)) => Ok(value),
                    Some(_) => Err(invalid(format!("pixel burst {name} must be a 2D vector"))),
                    None => Ok(fallback),
                }
            };
            let option = |id: &ParameterId, name: &str| -> Result<u8, EffectGraphBuildError> {
                match effect.evaluate_parameter(id, context.time) {
                    Some(PropertyValue::Enum(key)) => crate::pixel_burst_object_from_key(&key)
                        .map(crate::PixelBurstObject::code)
                        .ok_or_else(|| {
                            invalid(format!("pixel burst {name} has an unknown option code"))
                        }),
                    Some(_) => Err(invalid(format!(
                        "pixel burst {name} must be an enumeration"
                    ))),
                    None => Ok(crate::PIXEL_BURST_DEFAULT_OBJECT),
                }
            };
            let frame_context = context.frame_context.ok_or_else(|| {
                invalid("pixel burst requires frame context for its frame_rate".to_owned())
            })?;
            let frame_rate = frame_context.frame_rate().to_f64();
            let time_seconds = context.time.to_f64();
            let grade = crate::PixelBurstGrade::new(
                number(&force_id, "force", crate::PIXEL_BURST_DEFAULT_FORCE)?,
                number(&gravity_id, "gravity", crate::PIXEL_BURST_DEFAULT_GRAVITY)?,
                number(
                    &spinning_id,
                    "spinning",
                    crate::PIXEL_BURST_DEFAULT_SPINNING,
                )?,
                point(
                    &force_center_id,
                    "force_center",
                    crate::PIXEL_BURST_DEFAULT_FORCE_CENTER,
                )?,
                number(
                    &direction_randomness_id,
                    "direction_randomness",
                    crate::PIXEL_BURST_DEFAULT_DIRECTION_RANDOMNESS,
                )?,
                number(
                    &speed_randomness_id,
                    "speed_randomness",
                    crate::PIXEL_BURST_DEFAULT_SPEED_RANDOMNESS,
                )?,
                number(
                    &grid_spacing_id,
                    "grid_spacing",
                    crate::PIXEL_BURST_DEFAULT_GRID_SPACING,
                )?,
                option(&object_id, "object")?,
                number(
                    &start_time_id,
                    "start_time",
                    crate::PIXEL_BURST_DEFAULT_START_TIME,
                )?,
                time_seconds,
                frame_rate,
            )
            .map_err(|error| invalid(format!("pixel burst: {error}")))?;
            graph.append_unary(EffectRenderOp::PixelBurst { grade });
            Ok(())
        })
    }),
};

pub(super) static SPHERE_GRID: Builtin = Builtin {
    define: |properties, effect_type| {
        let group = "球阵";
        define_builtin_property(
            properties,
            effect_type,
            "grid_spacing",
            group,
            "网格间距",
            PropertyValue::Double(crate::SPHERE_GRID_DEFAULT_GRID_SPACING),
            Some(crate::SPHERE_GRID_MIN_GRID_SPACING),
            Some(crate::SPHERE_GRID_MAX_GRID_SPACING),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "ball_size",
            group,
            "球体大小",
            PropertyValue::Double(crate::SPHERE_GRID_DEFAULT_BALL_SIZE),
            Some(crate::SPHERE_GRID_MIN_BALL_SIZE),
            Some(crate::SPHERE_GRID_MAX_BALL_SIZE),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "coloring",
            group,
            "纹理采样",
            "2",
            crate::SPHERE_GRID_COLORING_OPTIONS
                .iter()
                .map(|option| {
                    ParameterEnumOption::new(
                        option.code.to_string(),
                        option.zh.to_string(),
                        format!("mondrian.effect.sphere_grid.coloring.{}", option.code),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "shading",
            group,
            "凹凸强度",
            PropertyValue::Double(crate::SPHERE_GRID_DEFAULT_SHADING),
            Some(crate::SPHERE_GRID_MIN_SHADING),
            Some(crate::SPHERE_GRID_MAX_SHADING),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "scatter",
            group,
            "散布半径",
            PropertyValue::Double(crate::SPHERE_GRID_DEFAULT_SCATTER),
            Some(crate::SPHERE_GRID_MIN_SCATTER),
            Some(crate::SPHERE_GRID_MAX_SCATTER),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "scatter_motion",
            group,
            "散布角度",
            PropertyValue::Double(crate::SPHERE_GRID_DEFAULT_SCATTER_MOTION),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "displace",
            group,
            "径向位移",
            PropertyValue::Double(crate::SPHERE_GRID_DEFAULT_DISPLACE),
            Some(crate::SPHERE_GRID_MIN_DISPLACE),
            Some(crate::SPHERE_GRID_MAX_DISPLACE),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "displace_property",
            group,
            "位移依据",
            "4",
            crate::SPHERE_GRID_DISPLACE_PROPERTY_OPTIONS
                .iter()
                .map(|option| {
                    ParameterEnumOption::new(
                        option.code.to_string(),
                        option.zh.to_string(),
                        format!(
                            "mondrian.effect.sphere_grid.displace_property.{}",
                            option.code
                        ),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "twist_angle",
            group,
            "扭转角度",
            PropertyValue::Double(crate::SPHERE_GRID_DEFAULT_TWIST_ANGLE),
            None,
            None,
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "twist_property",
            group,
            "扭转依据",
            "1",
            crate::SPHERE_GRID_TWIST_PROPERTY_OPTIONS
                .iter()
                .map(|option| {
                    ParameterEnumOption::new(
                        option.code.to_string(),
                        option.zh.to_string(),
                        format!("mondrian.effect.sphere_grid.twist_property.{}", option.code),
                    )
                })
                .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "rotation_axis",
            group,
            "旋转轴",
            "1",
            crate::SPHERE_GRID_ROTATION_AXIS_OPTIONS
                .iter()
                .map(|option| {
                    ParameterEnumOption::new(
                        option.code.to_string(),
                        option.zh.to_string(),
                        format!("mondrian.effect.sphere_grid.rotation_axis.{}", option.code),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "rotation",
            group,
            "旋转角度",
            PropertyValue::Double(crate::SPHERE_GRID_DEFAULT_ROTATION),
            None,
            None,
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let grid_spacing_id = builtin_parameter_id(effect_type, "grid_spacing");
        let ball_size_id = builtin_parameter_id(effect_type, "ball_size");
        let coloring_id = builtin_parameter_id(effect_type, "coloring");
        let shading_id = builtin_parameter_id(effect_type, "shading");
        let scatter_id = builtin_parameter_id(effect_type, "scatter");
        let scatter_motion_id = builtin_parameter_id(effect_type, "scatter_motion");
        let displace_id = builtin_parameter_id(effect_type, "displace");
        let displace_property_id = builtin_parameter_id(effect_type, "displace_property");
        let twist_angle_id = builtin_parameter_id(effect_type, "twist_angle");
        let twist_property_id = builtin_parameter_id(effect_type, "twist_property");
        let rotation_axis_id = builtin_parameter_id(effect_type, "rotation_axis");
        let rotation_id = builtin_parameter_id(effect_type, "rotation");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let number = |id: &ParameterId,
                          name: &str,
                          fallback: f64|
             -> Result<f64, EffectGraphBuildError> {
                match effect.evaluate_parameter(id, context.time) {
                    Some(PropertyValue::Double(value)) => Ok(value),
                    Some(_) => Err(invalid(format!("sphere grid {name} must be a number"))),
                    None => Ok(fallback),
                }
            };
            let option = |id: &ParameterId,
                          name: &str,
                          fallback: u8|
             -> Result<u8, EffectGraphBuildError> {
                match effect.evaluate_parameter(id, context.time) {
                    Some(PropertyValue::Enum(key)) => match name {
                        "coloring" => crate::SphereGridColoring::from_key(&key)
                            .map(crate::SphereGridColoring::code),
                        "displace_property" => crate::SphereGridDisplaceProperty::from_key(&key)
                            .map(crate::SphereGridDisplaceProperty::code),
                        "twist_property" => crate::SphereGridTwistProperty::from_key(&key)
                            .map(crate::SphereGridTwistProperty::code),
                        _ => crate::SphereGridRotationAxis::from_key(&key)
                            .map(crate::SphereGridRotationAxis::code),
                    }
                    .ok_or_else(|| {
                        invalid(format!("sphere grid {name} has an unknown option code"))
                    }),
                    Some(_) => Err(invalid(format!(
                        "sphere grid {name} must be an enumeration"
                    ))),
                    None => Ok(fallback),
                }
            };
            let grade = crate::SphereGridGrade::new(
                number(
                    &grid_spacing_id,
                    "grid_spacing",
                    crate::SPHERE_GRID_DEFAULT_GRID_SPACING,
                )?,
                number(
                    &ball_size_id,
                    "ball_size",
                    crate::SPHERE_GRID_DEFAULT_BALL_SIZE,
                )?,
                option(
                    &coloring_id,
                    "coloring",
                    crate::SPHERE_GRID_DEFAULT_COLORING,
                )?,
                number(&shading_id, "shading", crate::SPHERE_GRID_DEFAULT_SHADING)?,
                number(&scatter_id, "scatter", crate::SPHERE_GRID_DEFAULT_SCATTER)?,
                number(
                    &scatter_motion_id,
                    "scatter_motion",
                    crate::SPHERE_GRID_DEFAULT_SCATTER_MOTION,
                )?,
                number(
                    &displace_id,
                    "displace",
                    crate::SPHERE_GRID_DEFAULT_DISPLACE,
                )?,
                option(
                    &displace_property_id,
                    "displace_property",
                    crate::SPHERE_GRID_DEFAULT_DISPLACE_PROPERTY,
                )?,
                number(
                    &twist_angle_id,
                    "twist_angle",
                    crate::SPHERE_GRID_DEFAULT_TWIST_ANGLE,
                )?,
                option(
                    &twist_property_id,
                    "twist_property",
                    crate::SPHERE_GRID_DEFAULT_TWIST_PROPERTY,
                )?,
                option(
                    &rotation_axis_id,
                    "rotation_axis",
                    crate::SPHERE_GRID_DEFAULT_ROTATION_AXIS,
                )?,
                number(
                    &rotation_id,
                    "rotation",
                    crate::SPHERE_GRID_DEFAULT_ROTATION,
                )?,
            )
            .map_err(|error| invalid(format!("sphere grid: {error}")))?;
            graph.append_unary(EffectRenderOp::SphereGrid { grade });
            Ok(())
        })
    }),
};

pub(super) static PLASMA: Builtin = Builtin {
    define: |properties, effect_type| {
        let colors = "颜色";
        let circles = "等离子圆形";
        for (parameter, name, default) in [
            (
                "alpha_phase",
                "Alpha 相位",
                crate::PLASMA_DEFAULT_ALPHA_PHASE,
            ),
            ("phase", "相位", crate::PLASMA_DEFAULT_PHASE),
            ("red_phase", "红相位", crate::PLASMA_DEFAULT_RED_PHASE),
            ("green_phase", "绿相位", crate::PLASMA_DEFAULT_GREEN_PHASE),
            ("blue_phase", "蓝相位", crate::PLASMA_DEFAULT_BLUE_PHASE),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                colors,
                name,
                PropertyValue::Double(default),
                None,
                None,
                Some(0.01),
            );
        }
        // Animation belongs to phase itself. Animating speed would require
        // integrating a rate curve rather than evaluating it at the shutter.
        define_builtin_property(
            properties,
            effect_type,
            "phase_speed",
            colors,
            "相位速度（周期/秒）",
            PropertyValue::Double(crate::plasma::PLASMA_DEFAULT_PHASE_SPEED),
            Some(-crate::plasma::PLASMA_PHASE_SPEED_LIMIT),
            Some(crate::plasma::PLASMA_PHASE_SPEED_LIMIT),
            Some(0.001),
        );
        for (index, center, type_default) in [
            (1, crate::PLASMA_DEFAULT_CIRCLE_1_CENTER, "1"),
            (2, crate::PLASMA_DEFAULT_CIRCLE_2_CENTER, "2"),
            (3, crate::PLASMA_DEFAULT_CIRCLE_3_CENTER, "2"),
            (4, crate::PLASMA_DEFAULT_CIRCLE_4_CENTER, "2"),
        ] {
            define_builtin_plasma_center_property(
                properties,
                effect_type,
                &format!("circle_{index}_center"),
                circles,
                &format!("圆形 {index} 中心"),
                center,
            );
            define_builtin_property(
                properties,
                effect_type,
                &format!("circle_{index}"),
                circles,
                &format!("圆形 {index}"),
                PropertyValue::Double(crate::PLASMA_DEFAULT_CIRCLE_WEIGHT),
                Some(crate::PLASMA_MIN_CIRCLE_WEIGHT),
                Some(crate::PLASMA_MAX_CIRCLE_WEIGHT),
                Some(0.01),
            );
            define_builtin_property(
                properties,
                effect_type,
                &format!("circle_{index}_scale"),
                circles,
                &format!("圆形 {index} 缩放"),
                PropertyValue::Double(crate::PLASMA_DEFAULT_CIRCLE_SCALE),
                Some(crate::PLASMA_MIN_SCALE),
                Some(crate::PLASMA_MAX_SCALE),
                Some(0.01),
            );
            define_builtin_enum_property(
                properties,
                effect_type,
                &format!("circle_{index}_type"),
                circles,
                &format!("圆形 {index} 类型"),
                type_default,
                plasma_enum_options(
                    &crate::PLASMA_CIRCLE_TYPE_OPTIONS,
                    &format!("circle_{index}_type"),
                ),
            );
        }
        define_builtin_property(
            properties,
            effect_type,
            "scale",
            circles,
            "缩放",
            PropertyValue::Double(crate::PLASMA_DEFAULT_SCALE),
            Some(crate::PLASMA_MIN_SCALE),
            Some(crate::PLASMA_MAX_SCALE),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "depth",
            circles,
            "深度",
            PropertyValue::Int(crate::PLASMA_DEFAULT_DEPTH),
            Some(crate::PLASMA_MIN_DEPTH as f64),
            Some(crate::PLASMA_MAX_DEPTH as f64),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "operation",
            circles,
            "运算",
            "0",
            plasma_enum_options(&crate::PLASMA_OPERATION_OPTIONS, "operation"),
        );
        let aperture = crate::GeneratorAperture::default();
        let [width, height] = aperture.dimensions();
        let group = "生成画幅";
        define_builtin_property(
            properties,
            effect_type,
            "fixed_aperture",
            group,
            "固定画幅",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        for (key, label, value) in [
            ("aperture_width", "画幅宽度", width),
            ("aperture_height", "画幅高度", height),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                key,
                group,
                label,
                PropertyValue::Int(i64::from(value)),
                Some(1.),
                Some(f64::from(crate::GeneratorAperture::MAX_DIMENSION)),
                Some(1.),
            );
        }
        let (min, max) = crate::GeneratorAperture::PIXEL_ASPECT;
        define_builtin_property(
            properties,
            effect_type,
            "pixel_aspect",
            group,
            "像素宽高比",
            PropertyValue::Double(aperture.pixel_aspect()),
            Some(min),
            Some(max),
            Some(0.0001),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let alpha_phase_id = builtin_parameter_id(effect_type, "alpha_phase");
        let phase_id = builtin_parameter_id(effect_type, "phase");
        let speed_id = builtin_parameter_id(effect_type, "phase_speed");
        let fixed_id = builtin_parameter_id(effect_type, "fixed_aperture");
        let width_id = builtin_parameter_id(effect_type, "aperture_width");
        let height_id = builtin_parameter_id(effect_type, "aperture_height");
        let pixel_aspect_id = builtin_parameter_id(effect_type, "pixel_aspect");
        let red_phase_id = builtin_parameter_id(effect_type, "red_phase");
        let green_phase_id = builtin_parameter_id(effect_type, "green_phase");
        let blue_phase_id = builtin_parameter_id(effect_type, "blue_phase");
        let circle_1_center_id = builtin_parameter_id(effect_type, "circle_1_center");
        let circle_1_id = builtin_parameter_id(effect_type, "circle_1");
        let circle_1_scale_id = builtin_parameter_id(effect_type, "circle_1_scale");
        let circle_1_type_id = builtin_parameter_id(effect_type, "circle_1_type");
        let circle_2_center_id = builtin_parameter_id(effect_type, "circle_2_center");
        let circle_2_id = builtin_parameter_id(effect_type, "circle_2");
        let circle_2_scale_id = builtin_parameter_id(effect_type, "circle_2_scale");
        let circle_2_type_id = builtin_parameter_id(effect_type, "circle_2_type");
        let circle_3_center_id = builtin_parameter_id(effect_type, "circle_3_center");
        let circle_3_id = builtin_parameter_id(effect_type, "circle_3");
        let circle_3_scale_id = builtin_parameter_id(effect_type, "circle_3_scale");
        let circle_3_type_id = builtin_parameter_id(effect_type, "circle_3_type");
        let circle_4_center_id = builtin_parameter_id(effect_type, "circle_4_center");
        let circle_4_id = builtin_parameter_id(effect_type, "circle_4");
        let circle_4_scale_id = builtin_parameter_id(effect_type, "circle_4_scale");
        let circle_4_type_id = builtin_parameter_id(effect_type, "circle_4_type");
        let scale_id = builtin_parameter_id(effect_type, "scale");
        let depth_id = builtin_parameter_id(effect_type, "depth");
        let operation_id = builtin_parameter_id(effect_type, "operation");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let number = |id: &ParameterId,
                          name: &str,
                          fallback: f64|
             -> Result<f64, EffectGraphBuildError> {
                match effect.evaluate_parameter(id, context.time) {
                    Some(PropertyValue::Double(value)) => Ok(value),
                    Some(_) => Err(invalid(format!("plasma {name} must be a number"))),
                    None => Ok(fallback),
                }
            };
            let center = |id: &ParameterId,
                          name: &str,
                          fallback: [f64; 3]|
             -> Result<[f64; 3], EffectGraphBuildError> {
                match effect.evaluate_parameter(id, context.time) {
                    Some(PropertyValue::DoubleVec3(value)) => Ok(value),
                    Some(_) => Err(invalid(format!("plasma {name} must be a 3D vector"))),
                    None => Ok(fallback),
                }
            };
            let option =
                |id: &ParameterId, name: &str, fallback: u8| -> Result<u8, EffectGraphBuildError> {
                    match effect.evaluate_parameter(id, context.time) {
                        Some(PropertyValue::Enum(key)) => {
                            let code = match name {
                                "circle_1_type" | "circle_2_type" | "circle_3_type"
                                | "circle_4_type" => crate::PlasmaCircleType::from_key(&key)
                                    .map(crate::PlasmaCircleType::code),
                                _ => crate::PlasmaOperation::from_key(&key)
                                    .map(crate::PlasmaOperation::code),
                            };
                            code.ok_or_else(|| {
                                invalid(format!("plasma {name} has an unknown option key"))
                            })
                        }
                        Some(_) => Err(invalid(format!("plasma {name} must be an enumeration"))),
                        None => Ok(fallback),
                    }
                };
            let depth = match effect.evaluate_parameter(&depth_id, context.time) {
                Some(PropertyValue::Int(value)) => value,
                Some(_) => {
                    return Err(invalid("plasma depth must be an integer".to_owned()));
                }
                None => crate::PLASMA_DEFAULT_DEPTH,
            };
            let Some(PropertyValue::Double(speed)) =
                effect.evaluate_parameter(&speed_id, TimelineTime::ZERO)
            else {
                return Err(invalid(
                    "plasma phase_speed must be a static number".to_owned(),
                ));
            };
            let aperture = match effect.evaluate_parameter(&fixed_id, TimelineTime::ZERO) {
                Some(PropertyValue::Bool(false)) => None,
                Some(PropertyValue::Bool(true)) => {
                    let dimension = |id: &ParameterId, key: &str| match effect
                        .evaluate_parameter(id, TimelineTime::ZERO)
                    {
                        Some(PropertyValue::Int(value)) => u32::try_from(value)
                            .map_err(|_| invalid(format!("plasma {key} is out of range"))),
                        _ => Err(invalid(format!("plasma {key} must be an integer"))),
                    };
                    let Some(PropertyValue::Double(par)) =
                        effect.evaluate_parameter(&pixel_aspect_id, TimelineTime::ZERO)
                    else {
                        return Err(invalid("plasma pixel_aspect must be a number".to_owned()));
                    };
                    Some(
                        crate::GeneratorAperture::new(
                            dimension(&width_id, "aperture_width")?,
                            dimension(&height_id, "aperture_height")?,
                            par,
                        )
                        .map_err(|e| invalid(e.to_string()))?,
                    )
                }
                _ => return Err(invalid("plasma fixed_aperture must be boolean".to_owned())),
            };
            let params = crate::PlasmaParameters {
                aperture,
                alpha_phase: number(
                    &alpha_phase_id,
                    "alpha_phase",
                    crate::PLASMA_DEFAULT_ALPHA_PHASE,
                )?,
                phase: number(&phase_id, "phase", crate::PLASMA_DEFAULT_PHASE)?,
                red_phase: number(&red_phase_id, "red_phase", crate::PLASMA_DEFAULT_RED_PHASE)?,
                green_phase: number(
                    &green_phase_id,
                    "green_phase",
                    crate::PLASMA_DEFAULT_GREEN_PHASE,
                )?,
                blue_phase: number(
                    &blue_phase_id,
                    "blue_phase",
                    crate::PLASMA_DEFAULT_BLUE_PHASE,
                )?,
                circles: [
                    crate::PlasmaCircleParameters {
                        center: center(
                            &circle_1_center_id,
                            "circle_1_center",
                            crate::PLASMA_DEFAULT_CIRCLE_1_CENTER,
                        )?,
                        weight: number(
                            &circle_1_id,
                            "circle_1",
                            crate::PLASMA_DEFAULT_CIRCLE_WEIGHT,
                        )?,
                        scale: number(
                            &circle_1_scale_id,
                            "circle_1_scale",
                            crate::PLASMA_DEFAULT_CIRCLE_SCALE,
                        )?,
                        profile: option(
                            &circle_1_type_id,
                            "circle_1_type",
                            crate::PLASMA_DEFAULT_CIRCLE_1_TYPE,
                        )?,
                    },
                    crate::PlasmaCircleParameters {
                        center: center(
                            &circle_2_center_id,
                            "circle_2_center",
                            crate::PLASMA_DEFAULT_CIRCLE_2_CENTER,
                        )?,
                        weight: number(
                            &circle_2_id,
                            "circle_2",
                            crate::PLASMA_DEFAULT_CIRCLE_WEIGHT,
                        )?,
                        scale: number(
                            &circle_2_scale_id,
                            "circle_2_scale",
                            crate::PLASMA_DEFAULT_CIRCLE_SCALE,
                        )?,
                        profile: option(
                            &circle_2_type_id,
                            "circle_2_type",
                            crate::PLASMA_DEFAULT_CIRCLE_2_TYPE,
                        )?,
                    },
                    crate::PlasmaCircleParameters {
                        center: center(
                            &circle_3_center_id,
                            "circle_3_center",
                            crate::PLASMA_DEFAULT_CIRCLE_3_CENTER,
                        )?,
                        weight: number(
                            &circle_3_id,
                            "circle_3",
                            crate::PLASMA_DEFAULT_CIRCLE_WEIGHT,
                        )?,
                        scale: number(
                            &circle_3_scale_id,
                            "circle_3_scale",
                            crate::PLASMA_DEFAULT_CIRCLE_SCALE,
                        )?,
                        profile: option(
                            &circle_3_type_id,
                            "circle_3_type",
                            crate::PLASMA_DEFAULT_CIRCLE_3_TYPE,
                        )?,
                    },
                    crate::PlasmaCircleParameters {
                        center: center(
                            &circle_4_center_id,
                            "circle_4_center",
                            crate::PLASMA_DEFAULT_CIRCLE_4_CENTER,
                        )?,
                        weight: number(
                            &circle_4_id,
                            "circle_4",
                            crate::PLASMA_DEFAULT_CIRCLE_WEIGHT,
                        )?,
                        scale: number(
                            &circle_4_scale_id,
                            "circle_4_scale",
                            crate::PLASMA_DEFAULT_CIRCLE_SCALE,
                        )?,
                        profile: option(
                            &circle_4_type_id,
                            "circle_4_type",
                            crate::PLASMA_DEFAULT_CIRCLE_4_TYPE,
                        )?,
                    },
                ],
                scale: number(&scale_id, "scale", crate::PLASMA_DEFAULT_SCALE)?,
                depth,
                operation: option(&operation_id, "operation", crate::PLASMA_DEFAULT_OPERATION)?,
            };
            let grade = crate::PlasmaGrade::at_time(params, speed, context.time)
                .map_err(|error| invalid(format!("plasma: {error}")))?;
            graph.append_unary(EffectRenderOp::Plasma { grade });
            Ok(())
        })
    }),
};

pub(super) static ADVANCED_LIGHTNING: Builtin = Builtin {
    define: advanced_lightning::define_properties,
    factory: Factory::Frame(advanced_lightning::graph_builder),
};
