//! Property schemas and graph factories for paint and stroke.

use super::*;

pub(super) static EYEDROPPER_FILL: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "sample_x",
            "吸管填充",
            "采样点 X",
            PropertyValue::Float(128.0),
            Some(-f64::from(crate::EYEDROPPER_MAX_COORDINATE)),
            Some(f64::from(crate::EYEDROPPER_MAX_COORDINATE)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "sample_y",
            "吸管填充",
            "采样点 Y",
            PropertyValue::Float(128.0),
            Some(-f64::from(crate::EYEDROPPER_MAX_COORDINATE)),
            Some(f64::from(crate::EYEDROPPER_MAX_COORDINATE)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "sample_radius",
            "吸管填充",
            "采样半径",
            PropertyValue::Float(10.0),
            Some(f64::from(crate::EYEDROPPER_MIN_RADIUS)),
            Some(f64::from(crate::EYEDROPPER_MAX_RADIUS)),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "average_mode",
            "吸管填充",
            "取色方式",
            crate::AverageMode::Mean.as_key(),
            crate::AverageMode::ALL
                .iter()
                .map(|mode| {
                    let key = mode.as_key();
                    ParameterEnumOption::new(
                        key,
                        mode.label(),
                        format!("mondrian.effect.eyedropper_fill.average_mode.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "preserve_alpha",
            "吸管填充",
            "保持原始 Alpha",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "blend_with_original",
            "吸管填充",
            "与原始图像混合",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let sample_x_id = builtin_parameter_id(effect_type, "sample_x");
        let sample_y_id = builtin_parameter_id(effect_type, "sample_y");
        let sample_radius_id = builtin_parameter_id(effect_type, "sample_radius");
        let average_mode_id = builtin_parameter_id(effect_type, "average_mode");
        let preserve_alpha_id = builtin_parameter_id(effect_type, "preserve_alpha");
        let blend_with_original_id = builtin_parameter_id(effect_type, "blend_with_original");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let mode = match effect.evaluate_parameter(&average_mode_id, context.time) {
                Some(PropertyValue::Enum(key)) => key,
                Some(_) => {
                    return Err(invalid(
                        "eyedropper fill average mode must be an enumeration".to_owned(),
                    ));
                }
                None => crate::AverageMode::Mean.as_key().to_owned(),
            };
            let preserve_alpha = match effect.evaluate_parameter(&preserve_alpha_id, context.time) {
                Some(PropertyValue::Bool(value)) => value,
                Some(_) => {
                    return Err(invalid(
                        "eyedropper fill preserve alpha must be a boolean".to_owned(),
                    ));
                }
                None => false,
            };
            let grade = crate::EyedropperFillGrade::from_authored(
                [
                    effect.evaluate_f32_parameter(&sample_x_id, context.time, 128.0),
                    effect.evaluate_f32_parameter(&sample_y_id, context.time, 128.0),
                ],
                effect.evaluate_f32_parameter(&sample_radius_id, context.time, 10.0),
                &mode,
                preserve_alpha,
                effect.evaluate_f32_parameter(&blend_with_original_id, context.time, 0.0),
                context.working_color_space,
            )
            .map_err(|error| invalid(error.to_string()))?;
            let grade = match reference_grid(effect, EYEDROPPER_GRID)? {
                Some(grid) => grade
                    .with_reference_grid(grid)
                    .ok_or_else(|| invalid("invalid eyedropper reference grid".to_owned()))?,
                None => grade,
            };
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::EyedropperFill { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static STROKE: Builtin = Builtin {
    define: |properties, effect_type| {
        // Lazy parameter: the schema exposes it and the graph builder
        // reads it, but it never reaches the grade, the uniform or the
        // cache key.
        define_builtin_property(
            properties,
            effect_type,
            "path",
            "描边",
            "路径",
            PropertyValue::Float(0.0),
            None,
            None,
            None,
        );
        // Lazy parameter: see `path`.
        define_builtin_property(
            properties,
            effect_type,
            "all_masks",
            "描边",
            "所有蒙版",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        // Lazy parameter: see `path`.
        define_builtin_property(
            properties,
            effect_type,
            "sequential_stroke",
            "描边",
            "连续描边",
            PropertyValue::Float(1.0),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "color",
            "描边",
            "颜色",
            PropertyValue::Color(Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "brush_size",
            "描边",
            "画笔大小",
            PropertyValue::Float(crate::STROKE_DEFAULT_BRUSH_SIZE),
            Some(0.0),
            Some(f64::from(crate::STROKE_MAX_BRUSH_SIZE)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "brush_hardness",
            "描边",
            "画笔硬度",
            PropertyValue::Float(crate::STROKE_DEFAULT_BRUSH_HARDNESS),
            Some(0.0),
            Some(f64::from(crate::STROKE_MAX_BRUSH_HARDNESS)),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "opacity",
            "描边",
            "不透明度",
            PropertyValue::Float(crate::STROKE_DEFAULT_OPACITY),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        // Lazy parameter: see `path`.
        define_builtin_property(
            properties,
            effect_type,
            "start",
            "描边",
            "起点",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(100.0),
            Some(1.0),
        );
        // Lazy parameter: see `path`.
        define_builtin_property(
            properties,
            effect_type,
            "end",
            "描边",
            "终点",
            PropertyValue::Float(100.0),
            Some(0.0),
            Some(100.0),
            Some(1.0),
        );
        // Lazy parameter: see `path`.
        define_builtin_property(
            properties,
            effect_type,
            "spacing",
            "描边",
            "间距",
            PropertyValue::Float(15.0),
            Some(0.0),
            Some(100.0),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "paint_style",
            "描边",
            "描边样式",
            "on_original",
            crate::StrokePaintStyle::ALL
                .iter()
                .map(|style| {
                    ParameterEnumOption::new(
                        style.key(),
                        style.display_label(),
                        format!(
                            "mondrian.effect.stroke.paint_style.{}",
                            style.label_suffix()
                        ),
                    )
                })
                .collect(),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let path_id = builtin_parameter_id(effect_type, "path");
        let all_masks_id = builtin_parameter_id(effect_type, "all_masks");
        let sequential_stroke_id = builtin_parameter_id(effect_type, "sequential_stroke");
        let colour_id = builtin_parameter_id(effect_type, "color");
        let brush_size_id = builtin_parameter_id(effect_type, "brush_size");
        let brush_hardness_id = builtin_parameter_id(effect_type, "brush_hardness");
        let opacity_id = builtin_parameter_id(effect_type, "opacity");
        let start_id = builtin_parameter_id(effect_type, "start");
        let end_id = builtin_parameter_id(effect_type, "end");
        let spacing_id = builtin_parameter_id(effect_type, "spacing");
        let paint_style_id = builtin_parameter_id(effect_type, "paint_style");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            // Lazy path-layout parameters (design §0.8): evaluate them so
            // animations on them stay well-formed, then drop them. They
            // deliberately do not reach the grade, the uniform or the
            // effect cache key.
            for (parameter_id, fallback) in [
                (&path_id, 0.0),
                (&all_masks_id, 0.0),
                (&sequential_stroke_id, 1.0),
                (&start_id, 0.0),
                (&end_id, 100.0),
                (&spacing_id, 15.0),
            ] {
                let value = effect.evaluate_f32_parameter(parameter_id, context.time, fallback);
                let _ = value;
            }
            let colour = match effect.evaluate_parameter(&colour_id, context.time) {
                Some(PropertyValue::Color(color)) => [color.r, color.g, color.b],
                Some(_) => {
                    return Err(invalid("stroke colour must be a colour".to_owned()));
                }
                None => crate::STROKE_DEFAULT_COLOR,
            };
            let paint_style = match effect.evaluate_parameter(&paint_style_id, context.time) {
                Some(PropertyValue::Enum(key)) => crate::StrokePaintStyle::from_key(&key)
                    .ok_or_else(|| {
                        invalid(format!("stroke paint style {key} is not a declared option"))
                    })?,
                Some(_) => {
                    return Err(invalid(
                        "stroke paint style must be an enumeration".to_owned(),
                    ));
                }
                None => crate::StrokePaintStyle::OnOriginal,
            };
            let grade = crate::StrokeGrade::new(
                paint_style,
                colour,
                effect.evaluate_f32_parameter(
                    &brush_size_id,
                    context.time,
                    crate::STROKE_DEFAULT_BRUSH_SIZE,
                ),
                effect.evaluate_f32_parameter(
                    &brush_hardness_id,
                    context.time,
                    crate::STROKE_DEFAULT_BRUSH_HARDNESS,
                ),
                effect.evaluate_f32_parameter(
                    &opacity_id,
                    context.time,
                    crate::STROKE_DEFAULT_OPACITY,
                ),
            )
            .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Stroke { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static MASK_PATH_STROKE: Builtin = Builtin {
    define: |properties, effect_type| {
        let group = "蒙版路径描边";
        let controls = crate::mask_path_stroke::MaskPathStrokeControls::default();
        let [r, g, b] = crate::STROKE_DEFAULT_COLOR;
        for (key, label, value, range) in [
            ("path", "蒙版路径", PropertyValue::MaskReference(None), None),
            ("all_masks", "所有蒙版", PropertyValue::Bool(false), None),
            (
                "sequential_stroke",
                "按顺序描边",
                PropertyValue::Bool(controls.sequential()),
                None,
            ),
            (
                "color",
                "颜色",
                PropertyValue::Color(Color { r, g, b, a: 1.0 }),
                None,
            ),
            (
                "brush_size",
                "画笔大小",
                PropertyValue::Float(crate::STROKE_DEFAULT_BRUSH_SIZE),
                Some((0.0, f64::from(crate::STROKE_MAX_BRUSH_SIZE), 1.0)),
            ),
            (
                "brush_hardness",
                "画笔硬度",
                PropertyValue::Float(crate::STROKE_DEFAULT_BRUSH_HARDNESS),
                Some((0.0, f64::from(crate::STROKE_MAX_BRUSH_HARDNESS), 0.01)),
            ),
            (
                "opacity",
                "不透明度",
                PropertyValue::Float(crate::STROKE_DEFAULT_OPACITY),
                Some((0.0, 1.0, 0.01)),
            ),
            (
                "start",
                "起点",
                PropertyValue::Float(controls.start_percent()),
                Some((0.0, 100.0, 1.0)),
            ),
            (
                "end",
                "终点",
                PropertyValue::Float(controls.end_percent()),
                Some((0.0, 100.0, 1.0)),
            ),
            (
                "spacing",
                "间距",
                PropertyValue::Float(controls.spacing_percent()),
                Some((0.0, 100.0, 1.0)),
            ),
        ] {
            let (min, max, step) = range.map_or((None, None, None), |(min, max, step)| {
                (Some(min), Some(max), Some(step))
            });
            define_builtin_property(
                properties,
                effect_type,
                key,
                group,
                label,
                value,
                min,
                max,
                step,
            );
        }
        define_builtin_enum_property(
            properties,
            effect_type,
            "paint_style",
            group,
            "描边样式",
            crate::StrokePaintStyle::OnOriginal.key(),
            crate::StrokePaintStyle::ALL
                .iter()
                .map(|style| {
                    ParameterEnumOption::new(
                        style.key(),
                        style.display_label(),
                        format!(
                            "mondrian.effect.stroke.paint_style.{}",
                            style.label_suffix()
                        ),
                    )
                })
                .collect(),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let [path, all_masks, sequential, color, size, hardness, opacity, start, end, spacing, paint_style] =
            [
                "path",
                "all_masks",
                "sequential_stroke",
                "color",
                "brush_size",
                "brush_hardness",
                "opacity",
                "start",
                "end",
                "spacing",
                "paint_style",
            ]
            .map(|key| builtin_parameter_id(effect_type, key));
        Arc::new(move |effect, context, graph| {
            use crate::mask_path_stroke::MaskPathStrokeControls;

            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let boolean = |id: &ParameterId| match effect.evaluate_parameter(id, context.time) {
                Some(PropertyValue::Bool(value)) => Ok(value),
                _ => Err(invalid(format!("{id} must be a boolean"))),
            };
            // All Masks overrides Path, including a missing or disabled selection.
            let shapes = if boolean(&all_masks)? {
                let masks = graph
                    .resolve_all_enabled_effect_masks()
                    .map_err(|error| invalid(error.to_string()))?;
                if masks.is_empty() {
                    return Err(invalid(
                        "All Masks requires at least one enabled clip mask".into(),
                    ));
                }
                masks.into_iter().map(|mask| mask.shape.clone()).collect()
            } else {
                let path = effect
                    .evaluate_mask_reference_parameter(&path)
                    .ok_or_else(|| invalid("Path must be a static clip mask reference".into()))?;
                let Some(path) = path else {
                    return Ok(());
                };
                let mask =
                    graph.resolve_effect_mask(path).map_err(|error| invalid(error.to_string()))?;
                vec![mask.shape.clone()]
            };
            let float = |id: &ParameterId, fallback| {
                effect.evaluate_f32_parameter(id, context.time, fallback)
            };
            let color = match effect.evaluate_parameter(&color, context.time) {
                Some(PropertyValue::Color(color)) => [color.r, color.g, color.b],
                _ => return Err(invalid("stroke color must be a color".into())),
            };
            let paint_style = effect
                .evaluate_enum_parameter(&paint_style, context.time)
                .and_then(|key| crate::StrokePaintStyle::from_key(&key))
                .ok_or_else(|| invalid("stroke paint style is not a declared option".into()))?;
            let grade = crate::StrokeGrade::new(
                paint_style,
                color,
                float(&size, crate::STROKE_DEFAULT_BRUSH_SIZE),
                float(&hardness, crate::STROKE_DEFAULT_BRUSH_HARDNESS),
                float(&opacity, crate::STROKE_DEFAULT_OPACITY),
            )
            .map_err(|error| invalid(error.to_string()))?;
            let defaults = MaskPathStrokeControls::default();
            let controls = MaskPathStrokeControls::new(
                boolean(&sequential)?,
                float(&start, defaults.start_percent()),
                float(&end, defaults.end_percent()),
                float(&spacing, defaults.spacing_percent()),
            )
            .map_err(|error| invalid(error.to_string()))?;
            let geometry = crate::MaskPathStrokeGeometry::new(shapes, grade, controls);
            if !geometry.is_identity() {
                graph.append_unary(EffectRenderOp::MaskPathStroke { geometry: Arc::new(geometry) });
            }
            Ok(())
        })
    }),
};

pub(super) static CONTOUR_LIGHTS: Builtin = Builtin {
    define: |properties, effect_type| {
        let group = "勾画";
        macro_rules! float_property {
            ($key:literal, $label:literal, $value:expr, $min:expr, $max:expr, $step:expr) => {
                define_builtin_property(
                    properties,
                    effect_type,
                    $key,
                    group,
                    $label,
                    PropertyValue::Double($value),
                    $min,
                    $max,
                    $step,
                );
            };
        }
        macro_rules! option_property {
            ($key:literal, $label:literal, $default:expr, $options:expr) => {
                define_builtin_enum_property(
                    properties,
                    effect_type,
                    $key,
                    group,
                    $label,
                    $default,
                    $options
                        .iter()
                        .map(|option: &crate::ContourLightsOption| {
                            ParameterEnumOption::new(
                                option.code.to_string(),
                                option.zh.to_string(),
                                format!("mondrian.effect.contour_lights.{}.{}", $key, option.code),
                            )
                        })
                        .collect(),
                );
            };
        }
        option_property!(
            "stroke",
            "轮廓来源",
            crate::CONTOUR_LIGHTS_DEFAULT_STROKE,
            crate::CONTOUR_LIGHTS_STROKE_OPTIONS
        );
        define_builtin_property(
            properties,
            effect_type,
            "input_layer",
            group,
            "输入图层",
            PropertyValue::VisualSource(mondrian_core::VisualSourceReference::Unbound),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "invert_input",
            group,
            "反转输入",
            PropertyValue::Bool(crate::CONTOUR_LIGHTS_DEFAULT_INVERT_INPUT),
            None,
            None,
            None,
        );
        option_property!(
            "if_layer_size_differs",
            "如果图层大小不同",
            crate::CONTOUR_LIGHTS_DEFAULT_IF_LAYER_SIZE_DIFFERS,
            crate::CONTOUR_LIGHTS_SIZE_OPTIONS
        );
        option_property!(
            "channel",
            "通道",
            crate::CONTOUR_LIGHTS_DEFAULT_CHANNEL,
            crate::CONTOUR_LIGHTS_CHANNEL_OPTIONS
        );
        float_property!(
            "threshold",
            "阈值",
            crate::CONTOUR_LIGHTS_DEFAULT_THRESHOLD,
            Some(crate::CONTOUR_LIGHTS_MIN_THRESHOLD),
            Some(crate::CONTOUR_LIGHTS_MAX_THRESHOLD),
            Some(1.0)
        );
        float_property!(
            "preblur",
            "预模糊",
            crate::CONTOUR_LIGHTS_DEFAULT_PREBLUR,
            Some(0.0),
            Some(crate::CONTOUR_LIGHTS_MAX_PREBLUR),
            Some(0.1)
        );
        float_property!(
            "tolerance",
            "容差",
            crate::CONTOUR_LIGHTS_DEFAULT_TOLERANCE,
            Some(0.0),
            Some(crate::CONTOUR_LIGHTS_MAX_TOLERANCE),
            Some(0.01)
        );
        option_property!(
            "render",
            "渲染",
            crate::CONTOUR_LIGHTS_DEFAULT_RENDER,
            crate::CONTOUR_LIGHTS_RENDER_OPTIONS
        );
        define_builtin_property(
            properties,
            effect_type,
            "selected_contour",
            group,
            "选定轮廓",
            PropertyValue::Int(i64::from(crate::CONTOUR_LIGHTS_DEFAULT_SELECTED_CONTOUR)),
            Some(1.0),
            Some(f64::from(crate::CONTOUR_LIGHTS_MAX_SELECTED_CONTOUR)),
            Some(1.0),
        );
        option_property!(
            "if_shorter_contour",
            "短轮廓处理",
            crate::CONTOUR_LIGHTS_DEFAULT_IF_SHORTER_CONTOUR,
            crate::CONTOUR_LIGHTS_SHORTER_OPTIONS
        );
        float_property!("path", "路径相位", 0.0, None, None, Some(0.01));
        define_builtin_property(
            properties,
            effect_type,
            "segments",
            group,
            "片段",
            PropertyValue::Int(i64::from(crate::CONTOUR_LIGHTS_DEFAULT_SEGMENTS)),
            Some(1.0),
            Some(f64::from(crate::CONTOUR_LIGHTS_MAX_SEGMENTS)),
            Some(1.0),
        );
        float_property!(
            "length",
            "长度",
            crate::CONTOUR_LIGHTS_DEFAULT_LENGTH,
            Some(0.0),
            Some(1.0),
            Some(0.01)
        );
        option_property!(
            "segment_distribution",
            "片段分布",
            crate::CONTOUR_LIGHTS_DEFAULT_SEGMENT_DISTRIBUTION,
            crate::CONTOUR_LIGHTS_DISTRIBUTION_OPTIONS
        );
        float_property!("rotation", "旋转", 0.0, None, None, Some(1.0));
        float_property!(
            "random_phase",
            "随机相位",
            crate::CONTOUR_LIGHTS_DEFAULT_RANDOM_PHASE,
            Some(0.0),
            Some(crate::CONTOUR_LIGHTS_MAX_RANDOM_PHASE),
            Some(0.01)
        );
        define_builtin_property(
            properties,
            effect_type,
            "random_seed",
            group,
            "随机种子",
            PropertyValue::Int(i64::from(crate::CONTOUR_LIGHTS_DEFAULT_RANDOM_SEED)),
            Some(1.0),
            Some(f64::from(crate::CONTOUR_LIGHTS_MAX_RANDOM_SEED)),
            Some(1.0),
        );
        option_property!(
            "blend_mode",
            "混合模式",
            crate::CONTOUR_LIGHTS_DEFAULT_BLEND_MODE,
            crate::CONTOUR_LIGHTS_BLEND_OPTIONS
        );
        define_builtin_property(
            properties,
            effect_type,
            "color",
            group,
            "颜色",
            PropertyValue::Color(Color {
                r: crate::CONTOUR_LIGHTS_DEFAULT_COLOR[0],
                g: crate::CONTOUR_LIGHTS_DEFAULT_COLOR[1],
                b: crate::CONTOUR_LIGHTS_DEFAULT_COLOR[2],
                a: 1.0,
            }),
            None,
            None,
            None,
        );
        float_property!(
            "width",
            "宽度",
            crate::CONTOUR_LIGHTS_DEFAULT_WIDTH,
            Some(crate::CONTOUR_LIGHTS_MIN_WIDTH),
            Some(crate::CONTOUR_LIGHTS_MAX_WIDTH),
            Some(0.1)
        );
        float_property!(
            "hardness",
            "硬度",
            crate::CONTOUR_LIGHTS_DEFAULT_HARDNESS,
            Some(0.0),
            Some(crate::CONTOUR_LIGHTS_MAX_HARDNESS),
            Some(0.01)
        );
        float_property!(
            "start_opacity",
            "起始点不透明度",
            crate::CONTOUR_LIGHTS_DEFAULT_START_OPACITY,
            Some(0.0),
            Some(1.0),
            Some(0.01)
        );
        float_property!(
            "mid_opacity",
            "中点不透明度",
            crate::CONTOUR_LIGHTS_DEFAULT_MID_OPACITY,
            Some(-1.0),
            Some(1.0),
            Some(0.01)
        );
        float_property!(
            "mid_position",
            "中点位置",
            crate::CONTOUR_LIGHTS_DEFAULT_MID_POSITION,
            Some(crate::CONTOUR_LIGHTS_MIN_MID_POSITION),
            Some(crate::CONTOUR_LIGHTS_MAX_MID_POSITION),
            Some(0.01)
        );
        float_property!(
            "end_opacity",
            "结束点不透明度",
            crate::CONTOUR_LIGHTS_DEFAULT_END_OPACITY,
            Some(0.0),
            Some(1.0),
            Some(0.01)
        );
    },
    factory: Factory::Frame(|effect_type| {
        let ids = [
            "stroke",
            "input_layer",
            "invert_input",
            "if_layer_size_differs",
            "channel",
            "threshold",
            "preblur",
            "tolerance",
            "render",
            "selected_contour",
            "if_shorter_contour",
            "path",
            "segments",
            "length",
            "segment_distribution",
            "rotation",
            "random_phase",
            "random_seed",
            "blend_mode",
            "color",
            "width",
            "hardness",
            "start_opacity",
            "mid_opacity",
            "mid_position",
            "end_opacity",
        ]
        .map(|key| builtin_parameter_id(effect_type, key));
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let value = |id: &ParameterId| effect.evaluate_parameter(id, context.time);
            let number = |id: &ParameterId,
                          name: &str,
                          fallback: f64|
             -> Result<f64, EffectGraphBuildError> {
                match value(id) {
                    Some(PropertyValue::Double(value)) => Ok(value),
                    Some(_) => Err(invalid(format!("ContourLights {name} must be a number"))),
                    None => Ok(fallback),
                }
            };
            let integer = |id: &ParameterId,
                           name: &str,
                           fallback: u32|
             -> Result<u32, EffectGraphBuildError> {
                match value(id) {
                    Some(PropertyValue::Int(value)) => u32::try_from(value)
                        .map_err(|_| invalid(format!("ContourLights {name} is out of range"))),
                    Some(_) => Err(invalid(format!("ContourLights {name} must be an integer"))),
                    None => Ok(fallback),
                }
            };
            let boolean = |id: &ParameterId,
                           name: &str,
                           fallback: bool|
             -> Result<bool, EffectGraphBuildError> {
                match value(id) {
                    Some(PropertyValue::Bool(value)) => Ok(value),
                    Some(_) => Err(invalid(format!("ContourLights {name} must be a boolean"))),
                    None => Ok(fallback),
                }
            };
            let enum_key = |id: &ParameterId,
                            name: &str,
                            fallback: &str|
             -> Result<String, EffectGraphBuildError> {
                match value(id) {
                    Some(PropertyValue::Enum(key)) => Ok(key),
                    Some(_) => Err(invalid(format!(
                        "ContourLights {name} must be an option key"
                    ))),
                    None => Ok(fallback.to_owned()),
                }
            };
            let option_error =
                |name: &str| invalid(format!("ContourLights {name} is not a declared option"));
            let stroke_key = enum_key(&ids[0], "stroke", crate::CONTOUR_LIGHTS_DEFAULT_STROKE)?;
            let stroke = crate::ContourLightsStrokeSource::from_key(&stroke_key)
                .ok_or_else(|| option_error("stroke"))?;
            let Some(input_layer) = effect.evaluate_visual_source_parameter(&ids[1]) else {
                return Err(invalid(
                    "ContourLights input_layer must be a visual source reference".to_owned(),
                ));
            };
            let invert_input = boolean(
                &ids[2],
                "invert_input",
                crate::CONTOUR_LIGHTS_DEFAULT_INVERT_INPUT,
            )?;
            let size_fit_key = enum_key(
                &ids[3],
                "if_layer_size_differs",
                crate::CONTOUR_LIGHTS_DEFAULT_IF_LAYER_SIZE_DIFFERS,
            )?;
            let if_layer_size_differs = crate::ContourLightsSizeFit::from_key(&size_fit_key)
                .ok_or_else(|| option_error("if_layer_size_differs"))?;
            let channel_key = enum_key(&ids[4], "channel", crate::CONTOUR_LIGHTS_DEFAULT_CHANNEL)?;
            let channel = crate::ContourLightsChannel::from_key(&channel_key)
                .ok_or_else(|| option_error("channel"))?;
            let threshold = number(
                &ids[5],
                "threshold",
                crate::CONTOUR_LIGHTS_DEFAULT_THRESHOLD,
            )?;
            let preblur = number(&ids[6], "preblur", crate::CONTOUR_LIGHTS_DEFAULT_PREBLUR)?;
            let tolerance = number(
                &ids[7],
                "tolerance",
                crate::CONTOUR_LIGHTS_DEFAULT_TOLERANCE,
            )?;
            let render_key = enum_key(&ids[8], "render", crate::CONTOUR_LIGHTS_DEFAULT_RENDER)?;
            let render = crate::ContourLightsRender::from_key(&render_key)
                .ok_or_else(|| option_error("render"))?;
            let selected_contour = integer(
                &ids[9],
                "selected_contour",
                crate::CONTOUR_LIGHTS_DEFAULT_SELECTED_CONTOUR,
            )?;
            let short_rule_key = enum_key(
                &ids[10],
                "if_shorter_contour",
                crate::CONTOUR_LIGHTS_DEFAULT_IF_SHORTER_CONTOUR,
            )?;
            let if_shorter_contour = crate::ContourLightsShortRule::from_key(&short_rule_key)
                .ok_or_else(|| option_error("if_shorter_contour"))?;
            let path = number(&ids[11], "path", 0.0)?;
            let segments = integer(&ids[12], "segments", crate::CONTOUR_LIGHTS_DEFAULT_SEGMENTS)?;
            let length = number(&ids[13], "length", crate::CONTOUR_LIGHTS_DEFAULT_LENGTH)?;
            let distribution_key = enum_key(
                &ids[14],
                "segment_distribution",
                crate::CONTOUR_LIGHTS_DEFAULT_SEGMENT_DISTRIBUTION,
            )?;
            let segment_distribution =
                crate::ContourLightsDistribution::from_key(&distribution_key)
                    .ok_or_else(|| option_error("segment_distribution"))?;
            let rotation = number(&ids[15], "rotation", 0.0)?;
            let random_phase = number(
                &ids[16],
                "random_phase",
                crate::CONTOUR_LIGHTS_DEFAULT_RANDOM_PHASE,
            )?;
            let random_seed = integer(
                &ids[17],
                "random_seed",
                crate::CONTOUR_LIGHTS_DEFAULT_RANDOM_SEED,
            )?;
            let blend_key = enum_key(
                &ids[18],
                "blend_mode",
                crate::CONTOUR_LIGHTS_DEFAULT_BLEND_MODE,
            )?;
            let blend_mode = crate::ContourLightsBlend::from_key(&blend_key)
                .ok_or_else(|| option_error("blend_mode"))?;
            let ink_rgb = match value(&ids[19]) {
                Some(PropertyValue::Color(color)) => [color.r, color.g, color.b],
                Some(_) => return Err(invalid("ContourLights color must be a color".to_owned())),
                None => crate::CONTOUR_LIGHTS_DEFAULT_COLOR,
            };
            let width = number(&ids[20], "width", crate::CONTOUR_LIGHTS_DEFAULT_WIDTH)?;
            let hardness = number(&ids[21], "hardness", crate::CONTOUR_LIGHTS_DEFAULT_HARDNESS)?;
            let start_opacity = number(
                &ids[22],
                "start_opacity",
                crate::CONTOUR_LIGHTS_DEFAULT_START_OPACITY,
            )?;
            let mid_opacity = number(
                &ids[23],
                "mid_opacity",
                crate::CONTOUR_LIGHTS_DEFAULT_MID_OPACITY,
            )?;
            let mid_position = number(
                &ids[24],
                "mid_position",
                crate::CONTOUR_LIGHTS_DEFAULT_MID_POSITION,
            )?;
            let end_opacity = number(
                &ids[25],
                "end_opacity",
                crate::CONTOUR_LIGHTS_DEFAULT_END_OPACITY,
            )?;
            let grade = crate::ContourLightsGrade::new(crate::ContourLightsParameters {
                contours: crate::ContourLightsContours {
                    stroke,
                    input_layer,
                    invert_input,
                    if_layer_size_differs,
                    channel,
                    threshold,
                    preblur,
                    tolerance,
                    render,
                    selected_contour,
                    if_shorter_contour,
                },
                dashes: crate::ContourLightsDashes {
                    path,
                    segments,
                    length,
                    segment_distribution,
                    rotation,
                    random_phase,
                    random_seed,
                },
                ink: crate::ContourLightsInk {
                    blend_mode,
                    ink_rgb,
                    width,
                    hardness,
                    start_opacity,
                    mid_opacity,
                    mid_position,
                    end_opacity,
                },
            })
            .map_err(|error| invalid(format!("ContourLights: {error}")))?;
            match stroke {
                crate::ContourLightsStrokeSource::ImageContours => {
                    if grade.is_identity() {
                        return Ok(());
                    }
                    if matches!(input_layer, mondrian_core::VisualSourceReference::Unbound) {
                        graph.append_unary(EffectRenderOp::ContourLights {
                            grade,
                            masks: Vec::new().into(),
                        });
                        return Ok(());
                    }
                    // The bound source is an auxiliary layer, never a
                    // replacement for the primary canvas. The graph maps
                    // it to primary size before this zero-copy kernel.
                    let auxiliary = graph.append_visual_source_input(
                        effect,
                        &ids[1],
                        crate::EffectValueFormat::new(
                            crate::EffectWorkingPrecision::Float32,
                            EffectColorDomain::SceneLinearRgb,
                            mondrian_core::ColorFrameAlpha::StraightCoverage,
                        ),
                        EffectColorDomainContract::SCENE_LINEAR,
                    )?;
                    let sampling = match if_layer_size_differs {
                        crate::ContourLightsSizeFit::Stretch => {
                            crate::AuxiliarySampling::FRAME_TRANSFORM_LINEAR_CLAMP
                        }
                        crate::ContourLightsSizeFit::CenterCrop => crate::AuxiliarySampling::new(
                            crate::AuxiliaryCoordinateMapping::FrameTransform,
                            crate::AuxiliaryFilter::Linear,
                            crate::AuxiliaryOutOfBounds::Transparent,
                        ),
                    };
                    let output = graph.add_auxiliary_effect(
                        graph.current_output(),
                        auxiliary,
                        EffectRenderOp::ContourLights { grade, masks: Vec::new().into() },
                        crate::AuxiliaryRole::Layer,
                        sampling,
                    );
                    graph.set_current_output(output);
                    Ok(())
                }
                crate::ContourLightsStrokeSource::MaskPaths => {
                    // Mask paths are the flattened shape geometry in clip
                    // author order. Mask paint attributes (invert, ghost,
                    // feather, expansion, opacity) are never consulted.
                    let masks = graph
                        .resolve_all_enabled_effect_masks()
                        .map_err(|error| invalid(error.to_string()))?;
                    if masks.is_empty() || grade.is_identity() {
                        return Ok(());
                    }
                    let shapes: Arc<[crate::mask::MaskShape]> =
                        masks.into_iter().map(|mask| mask.shape.clone()).collect::<Vec<_>>().into();
                    graph.append_unary(EffectRenderOp::ContourLights { grade, masks: shapes });
                    Ok(())
                }
            }
        })
    }),
};

pub(super) static SCRIBBLE: Builtin = Builtin {
    define: |properties, _| scribble::define_properties(properties),
    factory: Factory::Frame(|_| scribble::graph_builder()),
};

pub(super) static WRITE_ON: Builtin = Builtin {
    define: |properties, _| write_on::define_properties(properties),
    factory: Factory::Prepared(|_| Arc::new(|effect, _, _| write_on::prepare(effect))),
};

pub(super) static FILL: Builtin = Builtin {
    define: |properties, effect_type| {
        // One-based index into the clip's original authored mask list;
        // zero keeps the existing unmasked fill path.
        define_builtin_property(
            properties,
            effect_type,
            "fill_mask",
            "填充",
            "填充蒙版",
            PropertyValue::Float(crate::FILL_DEFAULT_FILL_MASK),
            None,
            None,
            None,
        );
        // Numeric checkbox retained for project compatibility.
        define_builtin_property(
            properties,
            effect_type,
            "all_masks",
            "填充",
            "所有蒙版",
            PropertyValue::Float(crate::FILL_DEFAULT_ALL_MASKS),
            Some(0.0),
            Some(crate::FILL_MAX_ALL_MASKS as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "color",
            "填充",
            "颜色",
            PropertyValue::Color(Color {
                r: crate::FILL_DEFAULT_COLOR[0],
                g: crate::FILL_DEFAULT_COLOR[1],
                b: crate::FILL_DEFAULT_COLOR[2],
                a: 1.0,
            }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "invert",
            "填充",
            "反转",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "feather_x",
            "填充",
            "水平羽化",
            PropertyValue::Float(crate::FILL_DEFAULT_FEATHER),
            Some(0.0),
            Some(crate::FILL_MAX_FEATHER as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "feather_y",
            "填充",
            "垂直羽化",
            PropertyValue::Float(crate::FILL_DEFAULT_FEATHER),
            Some(0.0),
            Some(crate::FILL_MAX_FEATHER as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "opacity",
            "填充",
            "不透明度",
            PropertyValue::Float(crate::FILL_DEFAULT_OPACITY),
            Some(0.0),
            Some(crate::FILL_MAX_OPACITY as f64),
            Some(0.01),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let fill_mask_id = builtin_parameter_id(effect_type, "fill_mask");
        let all_masks_id = builtin_parameter_id(effect_type, "all_masks");
        let colour_id = builtin_parameter_id(effect_type, "color");
        let invert_id = builtin_parameter_id(effect_type, "invert");
        let feather_x_id = builtin_parameter_id(effect_type, "feather_x");
        let feather_y_id = builtin_parameter_id(effect_type, "feather_y");
        let opacity_id = builtin_parameter_id(effect_type, "opacity");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let fill_mask = effect.evaluate_f32_parameter(
                &fill_mask_id,
                context.time,
                crate::FILL_DEFAULT_FILL_MASK,
            );
            if !fill_mask.is_finite() || fill_mask < 0.0 || fill_mask.fract() != 0.0 {
                return Err(invalid(
                    "fill mask must be a nonnegative integer index".to_owned(),
                ));
            }
            let all_masks = effect.evaluate_f32_parameter(
                &all_masks_id,
                context.time,
                crate::FILL_DEFAULT_ALL_MASKS,
            );
            if !all_masks.is_finite() || !(0.0..=crate::FILL_MAX_ALL_MASKS).contains(&all_masks) {
                return Err(invalid(
                    "fill all-masks toggle must be within [0, 1]".to_owned(),
                ));
            }
            let colour = match effect.evaluate_parameter(&colour_id, context.time) {
                Some(PropertyValue::Color(color)) => [color.r, color.g, color.b],
                Some(_) => {
                    return Err(invalid("fill colour must be a colour".to_owned()));
                }
                None => crate::FILL_DEFAULT_COLOR,
            };
            let invert = match effect.evaluate_parameter(&invert_id, context.time) {
                Some(PropertyValue::Bool(invert)) => invert,
                Some(_) => {
                    return Err(invalid("fill invert must be a boolean".to_owned()));
                }
                None => false,
            };
            let grade = crate::FillGrade::new(
                effect.evaluate_f32_parameter(
                    &feather_x_id,
                    context.time,
                    crate::FILL_DEFAULT_FEATHER,
                ),
                effect.evaluate_f32_parameter(
                    &feather_y_id,
                    context.time,
                    crate::FILL_DEFAULT_FEATHER,
                ),
                invert,
                colour,
                effect.evaluate_f32_parameter(
                    &opacity_id,
                    context.time,
                    crate::FILL_DEFAULT_OPACITY,
                ),
            )
            .map_err(|error| invalid(error.to_string()))?;
            if fill_mask > 0.0 || all_masks >= 0.5 {
                let selected = if all_masks >= 0.5 {
                    graph.active_auxiliary_masks().cloned().collect::<Vec<_>>()
                } else {
                    graph
                        .auxiliary_mask_at(fill_mask as usize - 1)
                        .cloned()
                        .into_iter()
                        .collect::<Vec<_>>()
                };
                if selected.is_empty() {
                    return Err(invalid(
                        "fill mask reference is missing or disabled".to_owned(),
                    ));
                }
                let input = graph.current_output();
                let mut matte = None;
                for mask in selected {
                    let source = graph.add_mask_source_with_invert(
                        mask.shape,
                        mask.feather,
                        mask.expansion,
                        mask.opacity,
                        mask.invert,
                    );
                    matte = Some(match matte {
                        None => source,
                        Some(left) => graph.add_mask_combine(left, source, mask.mask_op),
                    });
                }
                let output = graph.add_auxiliary_effect_with_role(
                    input,
                    matte.expect("selected masks are nonempty"),
                    EffectRenderOp::Fill { grade },
                    crate::AuxiliaryRole::Matte,
                );
                graph.set_current_output(output);
            } else if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Fill { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static PAINT_BUCKET: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "fill_point",
            "油漆桶",
            "填充点",
            PropertyValue::Vec2(glam::Vec2::new(
                crate::PAINT_BUCKET_DEFAULT_FILL_POINT[0],
                crate::PAINT_BUCKET_DEFAULT_FILL_POINT[1],
            )),
            None,
            None,
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "fill_selector",
            "油漆桶",
            "填充选择器",
            &crate::PAINT_BUCKET_DEFAULT_FILL_SELECTOR.to_string(),
            crate::PAINT_BUCKET_FILL_SELECTOR_OPTIONS
                .iter()
                .map(|option| {
                    ParameterEnumOption::new(
                        option.code.to_string(),
                        option.zh.to_string(),
                        format!("mondrian.effect.paint_bucket.fill_selector.{}", option.code),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "tolerance",
            "油漆桶",
            "容差",
            PropertyValue::Float(crate::PAINT_BUCKET_DEFAULT_TOLERANCE),
            Some(crate::PAINT_BUCKET_MIN_TOLERANCE as f64),
            Some(crate::PAINT_BUCKET_MAX_TOLERANCE as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "view_threshold",
            "油漆桶",
            "蒙版预览强度",
            PropertyValue::Float(crate::PAINT_BUCKET_DEFAULT_VIEW_THRESHOLD),
            Some(crate::PAINT_BUCKET_MIN_VIEW_THRESHOLD as f64),
            Some(crate::PAINT_BUCKET_MAX_VIEW_THRESHOLD as f64),
            Some(0.01),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "stroke",
            "油漆桶",
            "描边",
            &crate::PAINT_BUCKET_DEFAULT_STROKE.to_string(),
            crate::PAINT_BUCKET_STROKE_OPTIONS
                .iter()
                .map(|option| {
                    ParameterEnumOption::new(
                        option.code.to_string(),
                        option.zh.to_string(),
                        format!("mondrian.effect.paint_bucket.stroke.{}", option.code),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "context",
            "油漆桶",
            "边缘半径",
            PropertyValue::Float(crate::PAINT_BUCKET_DEFAULT_CONTEXT),
            Some(crate::PAINT_BUCKET_MIN_CONTEXT as f64),
            Some(crate::PAINT_BUCKET_MAX_CONTEXT as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "invert_fill",
            "油漆桶",
            "反转填充",
            PropertyValue::Float(crate::PAINT_BUCKET_DEFAULT_INVERT_FILL),
            Some(crate::PAINT_BUCKET_MIN_INVERT_FILL as f64),
            Some(crate::PAINT_BUCKET_MAX_INVERT_FILL as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "color",
            "油漆桶",
            "颜色",
            PropertyValue::Color(Color {
                r: crate::PAINT_BUCKET_DEFAULT_COLOR[0],
                g: crate::PAINT_BUCKET_DEFAULT_COLOR[1],
                b: crate::PAINT_BUCKET_DEFAULT_COLOR[2],
                a: crate::PAINT_BUCKET_DEFAULT_COLOR[3],
            }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "opacity",
            "油漆桶",
            "不透明度",
            PropertyValue::Float(crate::PAINT_BUCKET_DEFAULT_OPACITY),
            Some(crate::PAINT_BUCKET_MIN_OPACITY as f64),
            Some(crate::PAINT_BUCKET_MAX_OPACITY as f64),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "blend_mode",
            "油漆桶",
            "混合模式",
            &crate::PAINT_BUCKET_DEFAULT_BLEND_MODE.to_string(),
            crate::PAINT_BUCKET_BLEND_MODE_OPTIONS
                .iter()
                .map(|option| {
                    ParameterEnumOption::new(
                        option.code.to_string(),
                        option.zh.to_string(),
                        format!("mondrian.effect.paint_bucket.blend_mode.{}", option.code),
                    )
                })
                .collect(),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let fill_point_id = builtin_parameter_id(effect_type, "fill_point");
        let fill_selector_id = builtin_parameter_id(effect_type, "fill_selector");
        let tolerance_id = builtin_parameter_id(effect_type, "tolerance");
        let view_threshold_id = builtin_parameter_id(effect_type, "view_threshold");
        let stroke_id = builtin_parameter_id(effect_type, "stroke");
        let context_id = builtin_parameter_id(effect_type, "context");
        let invert_fill_id = builtin_parameter_id(effect_type, "invert_fill");
        let color_id = builtin_parameter_id(effect_type, "color");
        let opacity_id = builtin_parameter_id(effect_type, "opacity");
        let blend_mode_id = builtin_parameter_id(effect_type, "blend_mode");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let number = |id: &ParameterId,
                          name: &str,
                          fallback: f32|
             -> Result<f32, EffectGraphBuildError> {
                match effect.evaluate_parameter(id, context.time) {
                    Some(PropertyValue::Float(value)) => Ok(value),
                    Some(_) => Err(invalid(format!("paint bucket {name} must be a number"))),
                    None => Ok(fallback),
                }
            };
            let option = |id: &ParameterId,
                          name: &str,
                          fallback: u8,
                          parse: fn(&str) -> Option<u8>|
             -> Result<u8, EffectGraphBuildError> {
                match effect.evaluate_parameter(id, context.time) {
                    Some(PropertyValue::Enum(key)) => parse(&key).ok_or_else(|| {
                        invalid(format!("paint bucket {name} has an unknown option code"))
                    }),
                    Some(_) => Err(invalid(format!(
                        "paint bucket {name} must be an enumeration"
                    ))),
                    None => Ok(fallback),
                }
            };
            let fill_point = match effect.evaluate_parameter(&fill_point_id, context.time) {
                Some(PropertyValue::Vec2(point)) => [point.x, point.y],
                Some(_) => {
                    return Err(invalid(
                        "paint bucket fill_point must be a 2D point".to_owned(),
                    ));
                }
                None => crate::PAINT_BUCKET_DEFAULT_FILL_POINT,
            };
            let color = match effect.evaluate_parameter(&color_id, context.time) {
                Some(PropertyValue::Color(color)) => [color.r, color.g, color.b, color.a],
                Some(_) => {
                    return Err(invalid("paint bucket color must be a color".to_owned()));
                }
                None => crate::PAINT_BUCKET_DEFAULT_COLOR,
            };
            let grade = crate::PaintBucketGrade::new(
                fill_point,
                option(
                    &fill_selector_id,
                    "fill_selector",
                    crate::PAINT_BUCKET_DEFAULT_FILL_SELECTOR,
                    crate::paint_bucket_fill_selector_from_key,
                )?,
                number(
                    &tolerance_id,
                    "tolerance",
                    crate::PAINT_BUCKET_DEFAULT_TOLERANCE,
                )?,
                number(
                    &view_threshold_id,
                    "view_threshold",
                    crate::PAINT_BUCKET_DEFAULT_VIEW_THRESHOLD,
                )?,
                option(
                    &stroke_id,
                    "stroke",
                    crate::PAINT_BUCKET_DEFAULT_STROKE,
                    crate::paint_bucket_stroke_from_key,
                )?,
                number(&context_id, "context", crate::PAINT_BUCKET_DEFAULT_CONTEXT)?,
                number(
                    &invert_fill_id,
                    "invert_fill",
                    crate::PAINT_BUCKET_DEFAULT_INVERT_FILL,
                )?,
                color,
                number(&opacity_id, "opacity", crate::PAINT_BUCKET_DEFAULT_OPACITY)?,
                option(
                    &blend_mode_id,
                    "blend_mode",
                    crate::PAINT_BUCKET_DEFAULT_BLEND_MODE,
                    crate::paint_bucket_blend_mode_from_key,
                )?,
            )
            .map_err(|error| invalid(format!("paint bucket: {error}")))?;
            graph.append_unary(EffectRenderOp::PaintBucket { grade });
            Ok(())
        })
    }),
};

pub(super) static PAINT: Builtin = Builtin {
    define: paint::define_properties,
    factory: Factory::Frame(|_| paint::graph_builder()),
};
