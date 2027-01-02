//! Property schemas and graph factories for textures.

use super::*;

pub(super) static BRUSH_STROKES: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "angle",
            "画笔描边",
            "描边方向",
            PropertyValue::Float(135.0),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "size",
            "画笔描边",
            "画笔大小",
            PropertyValue::Float(2.0),
            Some(0.0),
            Some(crate::BRUSH_STROKES_MAX_SIZE as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "length",
            "画笔描边",
            "画笔长度",
            PropertyValue::Float(5.0),
            Some(0.0),
            Some(crate::BRUSH_STROKES_MAX_LENGTH as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "density",
            "画笔描边",
            "画笔密度",
            PropertyValue::Float(1.0),
            Some(0.0),
            Some(crate::BRUSH_STROKES_MAX_DENSITY as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "randomness",
            "画笔描边",
            "随机性",
            PropertyValue::Float(1.0),
            Some(0.0),
            Some(crate::BRUSH_STROKES_MAX_RANDOMNESS as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "surface",
            "画笔描边",
            "画笔表面",
            PropertyValue::Int(1),
            Some(1.0),
            Some(crate::BRUSH_STROKES_SURFACE_COUNT as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "blend_with_original",
            "画笔描边",
            "与原始图像混合",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let angle_id = builtin_parameter_id(effect_type, "angle");
        let size_id = builtin_parameter_id(effect_type, "size");
        let length_id = builtin_parameter_id(effect_type, "length");
        let density_id = builtin_parameter_id(effect_type, "density");
        let randomness_id = builtin_parameter_id(effect_type, "randomness");
        let surface_id = builtin_parameter_id(effect_type, "surface");
        let blend_id = builtin_parameter_id(effect_type, "blend_with_original");
        Arc::new(move |effect, context, graph| {
            let surface = match effect.evaluate_parameter(&surface_id, context.time) {
                Some(PropertyValue::Int(value)) => {
                    u32::try_from(value).map_err(|_| EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "brush strokes surface must be a positive integer".to_owned(),
                    })?
                }
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "brush strokes surface must be an integer".to_owned(),
                    })
                }
                None => 1,
            };
            let grade = crate::BrushStrokesGrade::new(
                effect.evaluate_f32_parameter(&angle_id, context.time, 135.0),
                effect.evaluate_f32_parameter(&size_id, context.time, 2.0),
                effect.evaluate_f32_parameter(&length_id, context.time, 5.0),
                effect.evaluate_f32_parameter(&density_id, context.time, 1.0),
                effect.evaluate_f32_parameter(&randomness_id, context.time, 1.0),
                surface,
                effect.evaluate_f32_parameter(&blend_id, context.time, 0.0),
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::BrushStrokes { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static ROUGHEN_EDGES: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_enum_property(
            properties,
            effect_type,
            "edge_type",
            "粗糙边缘",
            "边缘类型",
            crate::RoughenEdgesType::Roughen.as_key(),
            crate::RoughenEdgesType::ALL
                .iter()
                .map(|edge_type| {
                    let key = edge_type.as_key();
                    ParameterEnumOption::new(
                        key,
                        edge_type.label(),
                        format!("mondrian.effect.roughen_edges.edge_type.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "edge_color",
            "粗糙边缘",
            "边缘颜色",
            PropertyValue::Color(Color { r: 0.6, g: 0.2, b: 0.0, a: 1.0 }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "border",
            "粗糙边缘",
            "边界",
            PropertyValue::Float(8.0),
            Some(f64::from(crate::ROUGHEN_EDGES_MIN_BORDER)),
            Some(f64::from(crate::ROUGHEN_EDGES_MAX_BORDER)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "sharpness",
            "粗糙边缘",
            "边缘锐度",
            PropertyValue::Float(1.0),
            Some(f64::from(crate::ROUGHEN_EDGES_MIN_SHARPNESS)),
            Some(f64::from(crate::ROUGHEN_EDGES_MAX_SHARPNESS)),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "influence",
            "粗糙边缘",
            "分形影响",
            PropertyValue::Float(1.0),
            Some(f64::from(crate::ROUGHEN_EDGES_MIN_INFLUENCE)),
            Some(f64::from(crate::ROUGHEN_EDGES_MAX_INFLUENCE)),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "scale",
            "粗糙边缘",
            "比例",
            PropertyValue::Float(100.0),
            Some(f64::from(crate::ROUGHEN_EDGES_MIN_SCALE)),
            Some(f64::from(crate::ROUGHEN_EDGES_MAX_SCALE)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "stretch",
            "粗糙边缘",
            "伸缩宽度或高度",
            PropertyValue::Float(0.0),
            Some(f64::from(crate::ROUGHEN_EDGES_MIN_STRETCH)),
            Some(f64::from(crate::ROUGHEN_EDGES_MAX_STRETCH)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "offset",
            "粗糙边缘",
            "偏移（湍流）",
            PropertyValue::Vec2(glam::Vec2::new(0.0, 0.0)),
            Some(-f64::from(crate::ROUGHEN_EDGES_MAX_OFFSET_PIXELS)),
            Some(f64::from(crate::ROUGHEN_EDGES_MAX_OFFSET_PIXELS)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "complexity",
            "粗糙边缘",
            "复杂度",
            PropertyValue::Int(2),
            Some(f64::from(crate::ROUGHEN_EDGES_MIN_COMPLEXITY)),
            Some(f64::from(crate::ROUGHEN_EDGES_MAX_COMPLEXITY)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "evolution",
            "粗糙边缘",
            "演化",
            PropertyValue::Float(0.0),
            Some(-f64::from(crate::ROUGHEN_EDGES_MAX_EVOLUTION_DEGREES)),
            Some(f64::from(crate::ROUGHEN_EDGES_MAX_EVOLUTION_DEGREES)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "cycle_evolution",
            "粗糙边缘",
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
            "粗糙边缘",
            "循环（旋转次数）",
            PropertyValue::Int(1),
            Some(f64::from(crate::ROUGHEN_EDGES_MIN_CYCLE)),
            Some(f64::from(crate::ROUGHEN_EDGES_MAX_CYCLE)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "random_seed",
            "粗糙边缘",
            "随机植入",
            PropertyValue::Int(0),
            Some(0.0),
            Some(f64::from(crate::ROUGHEN_EDGES_MAX_RANDOM_SEED)),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let edge_type_id = builtin_parameter_id(effect_type, "edge_type");
        let edge_color_id = builtin_parameter_id(effect_type, "edge_color");
        let border_id = builtin_parameter_id(effect_type, "border");
        let sharpness_id = builtin_parameter_id(effect_type, "sharpness");
        let influence_id = builtin_parameter_id(effect_type, "influence");
        let scale_id = builtin_parameter_id(effect_type, "scale");
        let stretch_id = builtin_parameter_id(effect_type, "stretch");
        let offset_id = builtin_parameter_id(effect_type, "offset");
        let complexity_id = builtin_parameter_id(effect_type, "complexity");
        let evolution_id = builtin_parameter_id(effect_type, "evolution");
        let cycle_evolution_id = builtin_parameter_id(effect_type, "cycle_evolution");
        let cycle_id = builtin_parameter_id(effect_type, "cycle");
        let random_seed_id = builtin_parameter_id(effect_type, "random_seed");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let count = |parameter_id: &ParameterId,
                         name: &str,
                         fallback: u32|
             -> Result<u32, EffectGraphBuildError> {
                match effect.evaluate_parameter(parameter_id, context.time) {
                    Some(PropertyValue::Int(value)) => u32::try_from(value).map_err(|_| {
                        invalid(format!(
                            "roughen edges {name} must be a non-negative integer"
                        ))
                    }),
                    Some(_) => Err(invalid(format!("roughen edges {name} must be an integer"))),
                    None => Ok(fallback),
                }
            };
            let edge_type = match effect.evaluate_parameter(&edge_type_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::RoughenEdgesType::from_key(&key)
                    .ok_or_else(|| {
                        invalid(format!(
                            "roughen edges edge type {key} is not a declared option"
                        ))
                    })?
                    .as_menu(),
                Some(_) => {
                    return Err(invalid(
                        "roughen edges edge type must be an enumeration".to_owned(),
                    ));
                }
                None => crate::RoughenEdgesType::Roughen.as_menu(),
            };
            let edge_color = match effect.evaluate_parameter(&edge_color_id, context.time) {
                Some(PropertyValue::Color(color)) => [color.r, color.g, color.b],
                Some(PropertyValue::DoubleRgb(color)) => {
                    [color[0] as f32, color[1] as f32, color[2] as f32]
                }
                Some(_) => {
                    return Err(invalid(
                        "roughen edges edge colour must be a colour".to_owned(),
                    ));
                }
                None => [0.6, 0.2, 0.0],
            };
            let offset = match effect.evaluate_parameter(&offset_id, context.time) {
                Some(PropertyValue::Vec2(point)) => [point.x, point.y],
                Some(PropertyValue::DoubleVec2(point)) => [point[0] as f32, point[1] as f32],
                Some(_) => {
                    return Err(invalid("roughen edges offset must be a point".to_owned()));
                }
                None => [0.0, 0.0],
            };
            let cycle_evolution = match effect.evaluate_parameter(&cycle_evolution_id, context.time)
            {
                Some(PropertyValue::Bool(value)) => value,
                Some(_) => {
                    return Err(invalid(
                        "roughen edges cycle evolution must be a boolean".to_owned(),
                    ));
                }
                None => false,
            };
            let grade = crate::RoughenEdgesGrade::new(
                edge_type,
                edge_color,
                effect.evaluate_f32_parameter(&border_id, context.time, 8.0),
                effect.evaluate_f32_parameter(&sharpness_id, context.time, 1.0),
                effect.evaluate_f32_parameter(&influence_id, context.time, 1.0),
                effect.evaluate_f32_parameter(&scale_id, context.time, 100.0),
                effect.evaluate_f32_parameter(&stretch_id, context.time, 0.0),
                offset,
                count(
                    &complexity_id,
                    "complexity",
                    crate::ROUGHEN_EDGES_MIN_COMPLEXITY,
                )?,
                effect.evaluate_f32_parameter(&evolution_id, context.time, 0.0),
                cycle_evolution,
                count(&cycle_id, "cycle", crate::ROUGHEN_EDGES_MIN_CYCLE)?,
                count(&random_seed_id, "random seed", 0)?,
            )
            .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::RoughenEdges { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static GLASS: Builtin = Builtin {
    define: define_glass_properties,
    factory: Factory::Frame(glass_graph_builder),
};

pub(super) static WATERCOLOR: Builtin = Builtin {
    define: |properties, effect_type| {
        // The two authored values match Resolve's Watercolour: a guide
        // channel and a smoothness that widens the window and the guide
        // tolerance together. The floor smoothness of zero is a byte
        // identity, so the builder can elide the node.
        define_builtin_enum_property(
            properties,
            effect_type,
            "channel",
            "水彩",
            "通道",
            crate::WatercolorChannel::Luminance.as_key(),
            crate::WatercolorChannel::ALL
                .iter()
                .map(|channel| {
                    let key = channel.as_key();
                    ParameterEnumOption::new(
                        key,
                        channel.label(),
                        format!("mondrian.effect.watercolor.channel.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "smoothness",
            "水彩",
            "平滑度",
            PropertyValue::Float(crate::WATERCOLOR_DEFAULT_SMOOTHNESS),
            Some(crate::WATERCOLOR_MIN_SMOOTHNESS as f64),
            Some(crate::WATERCOLOR_MAX_SMOOTHNESS as f64),
            Some(0.01),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let channel_id = builtin_parameter_id(effect_type, "channel");
        let smoothness_id = builtin_parameter_id(effect_type, "smoothness");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let channel = match effect.evaluate_enum_parameter(&channel_id, context.time) {
                Some(key) => crate::WatercolorChannel::from_key(&key)
                    .ok_or_else(|| invalid("水彩的通道未知".to_string()))?,
                None => crate::WatercolorGrade::documented_defaults().channel(),
            };
            let smoothness = match effect.evaluate_parameter(&smoothness_id, context.time) {
                Some(PropertyValue::Float(value)) => value,
                Some(PropertyValue::Int(value)) => value as f32,
                Some(_) => return Err(invalid("水彩的平滑度必须是数值".to_string())),
                None => crate::WATERCOLOR_DEFAULT_SMOOTHNESS,
            };
            let grade = crate::WatercolorGrade::new(channel, smoothness)
                .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Watercolor { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static ABSTRACTION: Builtin = Builtin {
    define: |properties, effect_type| {
        // The eleven authored values mirror ResolveFX Abstraction: the
        // pre-blur, the quantisation grid and the edge overlay. Every
        // value is a normalised control, so the ranges stay inside 0..1
        // except for the step count, the iteration count and the edge
        // strength.
        define_builtin_property(
            properties,
            effect_type,
            "blur",
            "抽象画",
            "预模糊",
            PropertyValue::Float(crate::ABSTRACTION_DEFAULT_BLUR),
            Some(crate::ABSTRACTION_MIN_BLUR as f64),
            Some(crate::ABSTRACTION_MAX_BLUR as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "smoothness",
            "抽象画",
            "抽象强度",
            PropertyValue::Float(crate::ABSTRACTION_DEFAULT_SMOOTHNESS),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "iterations",
            "抽象画",
            "重复抽象",
            PropertyValue::Float(crate::ABSTRACTION_DEFAULT_ITERATIONS as f32),
            Some(crate::ABSTRACTION_MIN_ITERATIONS as f64),
            Some(crate::ABSTRACTION_MAX_ITERATIONS as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "quantize_control",
            "抽象画",
            "量化控制",
            PropertyValue::Float(crate::ABSTRACTION_DEFAULT_QUANTIZE_CONTROL),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "quantize",
            "抽象画",
            "量化",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "bins",
            "抽象画",
            "步数",
            PropertyValue::Float(crate::ABSTRACTION_DEFAULT_BINS as f32),
            Some(crate::ABSTRACTION_MIN_BINS as f64),
            Some(crate::ABSTRACTION_MAX_BINS as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "softness",
            "抽象画",
            "柔化",
            PropertyValue::Float(crate::ABSTRACTION_DEFAULT_SOFTNESS),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "edge_control",
            "抽象画",
            "绘制边缘控制",
            PropertyValue::Float(crate::ABSTRACTION_DEFAULT_EDGE_CONTROL),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "draw_edges",
            "抽象画",
            "绘制边缘",
            PropertyValue::Float(1.0),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "edge_strength",
            "抽象画",
            "边缘强度",
            PropertyValue::Float(crate::ABSTRACTION_DEFAULT_EDGE_STRENGTH),
            Some(0.0),
            Some(crate::ABSTRACTION_MAX_EDGE_STRENGTH as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "edge_threshold",
            "抽象画",
            "边缘阈值",
            PropertyValue::Float(crate::ABSTRACTION_DEFAULT_EDGE_THRESHOLD),
            Some(0.0),
            Some(1.0),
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
                    Some(_) => Err(invalid(format!("抽象画的参数 {parameter} 必须是数值"))),
                    None => Ok(fallback),
                }
            }
            let defaults = crate::AbstractionParameters::default();
            let mut parameters = defaults;
            parameters.blur = read(effect, context, &invalid, "blur", defaults.blur)?;
            parameters.smoothness =
                read(effect, context, &invalid, "smoothness", defaults.smoothness)?;
            parameters.iterations =
                read(effect, context, &invalid, "iterations", defaults.iterations)?;
            parameters.quantize_control = read(
                effect,
                context,
                &invalid,
                "quantize_control",
                defaults.quantize_control,
            )?;
            parameters.quantize = read(effect, context, &invalid, "quantize", defaults.quantize)?;
            parameters.bins = read(effect, context, &invalid, "bins", defaults.bins)?;
            parameters.softness = read(effect, context, &invalid, "softness", defaults.softness)?;
            parameters.edge_control = read(
                effect,
                context,
                &invalid,
                "edge_control",
                defaults.edge_control,
            )?;
            parameters.draw_edges =
                read(effect, context, &invalid, "draw_edges", defaults.draw_edges)?;
            parameters.edge_strength = read(
                effect,
                context,
                &invalid,
                "edge_strength",
                defaults.edge_strength,
            )?;
            parameters.edge_threshold = read(
                effect,
                context,
                &invalid,
                "edge_threshold",
                defaults.edge_threshold,
            )?;
            let grade = crate::AbstractionGrade::new(parameters)
                .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Abstraction { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static CARTOON: Builtin = Builtin {
    define: |properties, effect_type| {
        // The twelve authored values mirror the kernel: the render mode,
        // the shade pre-blur and its thresholds, the posterisation steps
        // and softening, and the ink edge controls.
        define_builtin_enum_property(
            properties,
            effect_type,
            "render",
            "卡通",
            "渲染",
            crate::CartoonRender::DEFAULT.as_key(),
            crate::CartoonRender::ALL
                .iter()
                .map(|render| {
                    ParameterEnumOption::new(
                        render.as_key(),
                        render.label(),
                        format!("builtin.cartoon.render.{}", render.as_key()),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "detail_radius",
            "卡通",
            "细节半径",
            PropertyValue::Float(crate::CARTOON_DEFAULT_DETAIL_RADIUS),
            Some(crate::CARTOON_MIN_DETAIL_RADIUS as f64),
            Some(crate::CARTOON_MAX_DETAIL_RADIUS as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "detail_threshold",
            "卡通",
            "细节阈值",
            PropertyValue::Float(crate::CARTOON_DEFAULT_DETAIL_THRESHOLD),
            Some(crate::CARTOON_MIN_DETAIL_THRESHOLD as f64),
            Some(crate::CARTOON_MAX_DETAIL_THRESHOLD as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "shadow_steps",
            "卡通",
            "阴影步骤",
            PropertyValue::Float(crate::CARTOON_DEFAULT_SHADOW_STEPS as f32),
            Some(crate::CARTOON_MIN_SHADOW_STEPS as f64),
            Some(crate::CARTOON_MAX_SHADOW_STEPS as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "shadow_smoothness",
            "卡通",
            "阴影平滑度",
            PropertyValue::Float(crate::CARTOON_DEFAULT_SHADOW_SMOOTHNESS),
            Some(crate::CARTOON_MIN_SHADOW_SMOOTHNESS as f64),
            Some(crate::CARTOON_MAX_SHADOW_SMOOTHNESS as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "threshold",
            "卡通",
            "阈值",
            PropertyValue::Float(crate::CARTOON_DEFAULT_THRESHOLD),
            Some(crate::CARTOON_MIN_THRESHOLD as f64),
            Some(crate::CARTOON_MAX_THRESHOLD as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "width",
            "卡通",
            "宽度",
            PropertyValue::Float(crate::CARTOON_DEFAULT_WIDTH),
            Some(crate::CARTOON_MIN_WIDTH as f64),
            Some(crate::CARTOON_MAX_WIDTH as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "softness",
            "卡通",
            "柔和度",
            PropertyValue::Float(crate::CARTOON_DEFAULT_SOFTNESS),
            Some(crate::CARTOON_MIN_SOFTNESS as f64),
            Some(crate::CARTOON_MAX_SOFTNESS as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "opacity",
            "卡通",
            "不透明度",
            PropertyValue::Float(crate::CARTOON_DEFAULT_OPACITY),
            Some(crate::CARTOON_MIN_OPACITY as f64),
            Some(crate::CARTOON_MAX_OPACITY as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "edge_enhance",
            "卡通",
            "边缘增强",
            PropertyValue::Float(crate::CARTOON_DEFAULT_EDGE_ENHANCE),
            Some(crate::CARTOON_MIN_EDGE_ENHANCE as f64),
            Some(crate::CARTOON_MAX_EDGE_ENHANCE as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "edge_black_level",
            "卡通",
            "边缘黑色阶",
            PropertyValue::Float(crate::CARTOON_DEFAULT_EDGE_BLACK_LEVEL),
            Some(crate::CARTOON_MIN_EDGE_BLACK_LEVEL as f64),
            Some(crate::CARTOON_MAX_EDGE_BLACK_LEVEL as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "edge_contrast",
            "卡通",
            "边缘对比度",
            PropertyValue::Float(crate::CARTOON_DEFAULT_EDGE_CONTRAST),
            Some(crate::CARTOON_MIN_EDGE_CONTRAST as f64),
            Some(crate::CARTOON_MAX_EDGE_CONTRAST as f64),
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
                    Some(_) => Err(invalid(format!("卡通的参数 {parameter} 必须是数值"))),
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
                        None => Err(invalid(format!("卡通的{name}没有对应的菜单项 {key}"))),
                    },
                    Some(_) => Err(invalid(format!("卡通的{name}必须是菜单项"))),
                    None => Ok(None),
                }
            }
            let render_id = builtin_parameter_id(&effect.effect_type, "render");
            let defaults = crate::CartoonParameters::default();
            let mut parameters = defaults;
            if let Some(value) = read_enum(
                effect,
                context,
                &invalid,
                &render_id,
                "渲染",
                crate::CartoonRender::from_key,
            )? {
                parameters.render = value;
            }
            parameters.detail_radius = read(
                effect,
                context,
                &invalid,
                "detail_radius",
                defaults.detail_radius,
            )?;
            parameters.detail_threshold = read(
                effect,
                context,
                &invalid,
                "detail_threshold",
                defaults.detail_threshold,
            )?;
            parameters.shadow_steps = read(
                effect,
                context,
                &invalid,
                "shadow_steps",
                defaults.shadow_steps,
            )?;
            parameters.shadow_smoothness = read(
                effect,
                context,
                &invalid,
                "shadow_smoothness",
                defaults.shadow_smoothness,
            )?;
            parameters.threshold =
                read(effect, context, &invalid, "threshold", defaults.threshold)?;
            parameters.width = read(effect, context, &invalid, "width", defaults.width)?;
            parameters.softness = read(effect, context, &invalid, "softness", defaults.softness)?;
            parameters.opacity = read(effect, context, &invalid, "opacity", defaults.opacity)?;
            parameters.edge_enhance = read(
                effect,
                context,
                &invalid,
                "edge_enhance",
                defaults.edge_enhance,
            )?;
            parameters.edge_black_level = read(
                effect,
                context,
                &invalid,
                "edge_black_level",
                defaults.edge_black_level,
            )?;
            parameters.edge_contrast = read(
                effect,
                context,
                &invalid,
                "edge_contrast",
                defaults.edge_contrast,
            )?;
            let grade =
                crate::CartoonGrade::new(parameters).map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Cartoon { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static FILM_LOOK: Builtin = Builtin {
    define: |properties, effect_type| {
        // The eight authored values mirror the kernel: the stock, the
        // strength, the grain, the halation, the glow, the tint, the
        // contrast and the fade.
        const GROUP: &str = "胶片外观";
        define_builtin_enum_property(
            properties,
            effect_type,
            "stock",
            GROUP,
            "胶片型号",
            crate::FilmStock::KodakPortra.as_key(),
            crate::FilmStock::ALL
                .iter()
                .map(|stock| {
                    ParameterEnumOption::new(
                        stock.as_key(),
                        stock.label(),
                        format!("builtin.film_look.stock.{}", stock.as_key()),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "strength",
            GROUP,
            "强度",
            PropertyValue::Float(crate::FILM_LOOK_DEFAULT_STRENGTH),
            Some(crate::FILM_LOOK_MIN_STRENGTH as f64),
            Some(crate::FILM_LOOK_MAX_STRENGTH as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "grain",
            GROUP,
            "颗粒",
            PropertyValue::Float(crate::FILM_LOOK_DEFAULT_GRAIN),
            Some(crate::FILM_LOOK_MIN_AMOUNT as f64),
            Some(crate::FILM_LOOK_MAX_AMOUNT as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "halation",
            GROUP,
            "Halation",
            PropertyValue::Float(crate::FILM_LOOK_DEFAULT_HALATION),
            Some(crate::FILM_LOOK_MIN_AMOUNT as f64),
            Some(crate::FILM_LOOK_MAX_AMOUNT as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "glow",
            GROUP,
            "光晕",
            PropertyValue::Float(crate::FILM_LOOK_DEFAULT_GLOW),
            Some(crate::FILM_LOOK_MIN_AMOUNT as f64),
            Some(crate::FILM_LOOK_MAX_AMOUNT as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "tint",
            GROUP,
            "色偏",
            PropertyValue::Color(Color {
                r: crate::FILM_LOOK_DEFAULT_TINT[0],
                g: crate::FILM_LOOK_DEFAULT_TINT[1],
                b: crate::FILM_LOOK_DEFAULT_TINT[2],
                a: 1.0,
            }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "contrast",
            GROUP,
            "对比",
            PropertyValue::Float(crate::FILM_LOOK_DEFAULT_CONTRAST),
            Some(crate::FILM_LOOK_MIN_CONTRAST as f64),
            Some(crate::FILM_LOOK_MAX_CONTRAST as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "fade",
            GROUP,
            "褪色",
            PropertyValue::Float(crate::FILM_LOOK_DEFAULT_FADE),
            Some(crate::FILM_LOOK_MIN_FADE as f64),
            Some(crate::FILM_LOOK_MAX_FADE as f64),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let stock_id = builtin_parameter_id(effect_type, "stock");
        let strength_id = builtin_parameter_id(effect_type, "strength");
        let grain_id = builtin_parameter_id(effect_type, "grain");
        let halation_id = builtin_parameter_id(effect_type, "halation");
        let glow_id = builtin_parameter_id(effect_type, "glow");
        let tint_id = builtin_parameter_id(effect_type, "tint");
        let contrast_id = builtin_parameter_id(effect_type, "contrast");
        let fade_id = builtin_parameter_id(effect_type, "fade");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let defaults = crate::FilmLookParameters::default();
            let mut parameters = defaults;
            match effect.evaluate_parameter(&stock_id, context.time) {
                Some(PropertyValue::Enum(key)) => {
                    parameters.stock = crate::FilmStock::from_key(&key).ok_or_else(|| {
                        invalid(format!("胶片外观的胶片型号没有对应的菜单项 {key}"))
                    })?;
                }
                Some(_) => return Err(invalid("胶片外观的胶片型号必须是菜单项".to_string())),
                None => {}
            }
            parameters.strength =
                effect.evaluate_f32_parameter(&strength_id, context.time, defaults.strength);
            parameters.grain =
                effect.evaluate_f32_parameter(&grain_id, context.time, defaults.grain);
            parameters.halation =
                effect.evaluate_f32_parameter(&halation_id, context.time, defaults.halation);
            parameters.glow = effect.evaluate_f32_parameter(&glow_id, context.time, defaults.glow);
            match effect.evaluate_parameter(&tint_id, context.time) {
                Some(PropertyValue::Color(color)) => {
                    parameters.tint = [color.r, color.g, color.b];
                }
                Some(_) => return Err(invalid("胶片外观的色偏必须是颜色值".to_string())),
                None => {}
            }
            parameters.contrast =
                effect.evaluate_f32_parameter(&contrast_id, context.time, defaults.contrast);
            parameters.fade = effect.evaluate_f32_parameter(&fade_id, context.time, defaults.fade);
            let grade = crate::FilmLookGrade::new(parameters).map_err(|error| {
                if error.parameter() == "tint" {
                    invalid("胶片外观的色偏必须是颜色值".to_string())
                } else {
                    invalid(format!("胶片外观的参数 {} 必须是数值", error.parameter()))
                }
            })?;
            // A zero strength leaves the layer untouched, so the effect
            // contributes nothing to the graph.
            if grade.is_identity() {
                return Ok(());
            }
            // Grain is the only time-varying component, seeded from the
            // frame coordinate of the owning sequence when one is known.
            let frame_coordinate = context
                .frame_context
                .map(|frames| frames.frame_coordinate(context.time))
                .unwrap_or_else(|| context.time.to_f64() * 24.0);
            let grade = grade.at_frame(frame_coordinate);
            graph.append_unary(EffectRenderOp::FilmLook { grade });
            Ok(())
        })
    }),
};

pub(super) static TEXTURIZE: Builtin = Builtin {
    define: |properties, effect_type| {
        const GROUP: &str = "纹理化";
        define_builtin_property(
            properties,
            effect_type,
            "texture_layer",
            GROUP,
            "纹理图层",
            PropertyValue::Int(crate::TEXTURIZE_DEFAULT_LAYER as i64),
            Some(crate::TEXTURIZE_MIN_LAYER as f64),
            Some(crate::TEXTURIZE_MAX_LAYER as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "light_direction",
            GROUP,
            "灯光方向",
            PropertyValue::Float(crate::TEXTURIZE_DEFAULT_LIGHT_DIRECTION),
            Some(crate::TEXTURIZE_MIN_LIGHT_DIRECTION as f64),
            Some(crate::TEXTURIZE_MAX_LIGHT_DIRECTION as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "texture_contrast",
            GROUP,
            "纹理对比度",
            PropertyValue::Float(crate::TEXTURIZE_DEFAULT_CONTRAST),
            Some(crate::TEXTURIZE_MIN_CONTRAST as f64),
            Some(crate::TEXTURIZE_MAX_CONTRAST as f64),
            Some(0.01),
        );
        let placements = crate::TexturizePlacement::ALL
            .into_iter()
            .map(|placement| {
                ParameterEnumOption::new(
                    placement.as_key(),
                    placement.label(),
                    format!("mondrian.effect.texturize.placement.{}", placement.as_key()),
                )
            })
            .collect();
        define_builtin_enum_property(
            properties,
            effect_type,
            "texture_placement",
            GROUP,
            "纹理位置",
            crate::TexturizePlacement::Tile.as_key(),
            placements,
        );
    },
    factory: Factory::Frame(|effect_type| {
        let texture_layer_id = builtin_parameter_id(effect_type, "texture_layer");
        let light_direction_id = builtin_parameter_id(effect_type, "light_direction");
        let texture_contrast_id = builtin_parameter_id(effect_type, "texture_contrast");
        let texture_placement_id = builtin_parameter_id(effect_type, "texture_placement");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let texture_layer = match effect.evaluate_parameter(&texture_layer_id, context.time) {
                Some(PropertyValue::Int(value))
                    if (crate::TEXTURIZE_MIN_LAYER as i64..=crate::TEXTURIZE_MAX_LAYER as i64)
                        .contains(&value) =>
                {
                    value as u32
                }
                Some(_) => {
                    return Err(invalid(format!(
                        "纹理化的纹理图层必须在 {} 到 {} 之间",
                        crate::TEXTURIZE_MIN_LAYER,
                        crate::TEXTURIZE_MAX_LAYER
                    )));
                }
                None => crate::TEXTURIZE_DEFAULT_LAYER,
            };
            let light_direction = match effect.evaluate_parameter(&light_direction_id, context.time)
            {
                Some(PropertyValue::Float(value)) => value,
                Some(_) => {
                    return Err(invalid("纹理化的灯光方向参数必须是数值".to_string()));
                }
                None => crate::TEXTURIZE_DEFAULT_LIGHT_DIRECTION,
            };
            if !light_direction.is_finite()
                || !(crate::TEXTURIZE_MIN_LIGHT_DIRECTION..=crate::TEXTURIZE_MAX_LIGHT_DIRECTION)
                    .contains(&light_direction)
            {
                return Err(invalid(format!(
                    "纹理化的灯光方向必须在 {} 到 {} 度之间",
                    crate::TEXTURIZE_MIN_LIGHT_DIRECTION,
                    crate::TEXTURIZE_MAX_LIGHT_DIRECTION
                )));
            }
            let texture_contrast =
                match effect.evaluate_parameter(&texture_contrast_id, context.time) {
                    Some(PropertyValue::Float(value)) => value,
                    Some(_) => {
                        return Err(invalid("纹理化的纹理对比度参数必须是数值".to_string()));
                    }
                    None => crate::TEXTURIZE_DEFAULT_CONTRAST,
                };
            if !texture_contrast.is_finite()
                || !(crate::TEXTURIZE_MIN_CONTRAST..=crate::TEXTURIZE_MAX_CONTRAST)
                    .contains(&texture_contrast)
            {
                return Err(invalid(format!(
                    "纹理化的纹理对比度必须在 {} 到 {} 之间",
                    crate::TEXTURIZE_MIN_CONTRAST,
                    crate::TEXTURIZE_MAX_CONTRAST
                )));
            }
            let texture_placement = effect
                .evaluate_enum_parameter(&texture_placement_id, context.time)
                .and_then(|key| crate::TexturizePlacement::from_key(&key))
                .unwrap_or(crate::TexturizePlacement::Tile);
            let grade = crate::TexturizeGrade::new(
                texture_layer,
                light_direction,
                texture_contrast,
                texture_placement,
            )
            .map_err(|error| invalid(format!("纹理化的参数 {} 超出范围", error.parameter())))?;
            // Layer 0 means "no height map" and zero contrast is a
            // pixel-for-pixel identity, so neither needs a node.
            if grade.is_identity() {
                return Ok(());
            }
            let auxiliary = graph.append_external_input(
                texture_layer,
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                EffectColorDomainContract::SCENE_LINEAR,
            );
            // The placement transform lives in the kernel's reference uv, so
            // the sampler only ever reads the primary grid.
            let sampling = crate::AuxiliarySampling::PRIMARY_GRID_LINEAR_CLAMP;
            let output = graph.add_auxiliary_effect(
                graph.current_output(),
                auxiliary,
                EffectRenderOp::Texturize { grade },
                crate::AuxiliaryRole::Map,
                sampling,
            );
            graph.set_current_output(output);
            Ok(())
        })
    }),
};
