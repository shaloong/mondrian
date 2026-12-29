//! Property schemas and graph factories for transforms.

use super::*;

pub(super) static CROP: Builtin = Builtin {
    define: |properties, effect_type| {
        for (parameter, label) in [
            ("left", "左侧"),
            ("top", "顶部"),
            ("right", "右侧"),
            ("bottom", "底部"),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "裁切",
                label,
                PropertyValue::Float(0.0),
                Some(0.0),
                Some(100.0),
                Some(0.1),
            );
        }
        define_builtin_property(
            properties,
            effect_type,
            "zoom",
            "裁切",
            "缩放",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "feather",
            "裁切",
            "羽化边缘",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(crate::CROP_AUTHOR_MAX_FEATHER_PIXELS as f64),
            Some(0.1),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let left_id = builtin_parameter_id(effect_type, "left");
        let top_id = builtin_parameter_id(effect_type, "top");
        let right_id = builtin_parameter_id(effect_type, "right");
        let bottom_id = builtin_parameter_id(effect_type, "bottom");
        let zoom_id = builtin_parameter_id(effect_type, "zoom");
        let feather_id = builtin_parameter_id(effect_type, "feather");
        Arc::new(move |effect, context, graph| {
            let left = effect.evaluate_f32_parameter(&left_id, context.time, 0.0) / 100.0;
            let top = effect.evaluate_f32_parameter(&top_id, context.time, 0.0) / 100.0;
            let right = effect.evaluate_f32_parameter(&right_id, context.time, 0.0) / 100.0;
            let bottom = effect.evaluate_f32_parameter(&bottom_id, context.time, 0.0) / 100.0;
            // A missing zoom toggle is the legacy off state; any other
            // non-boolean author value is rejected by author-state
            // validation before this builder runs.
            let zoom = matches!(
                effect.evaluate_parameter(&zoom_id, context.time),
                Some(PropertyValue::Bool(true))
            );
            let feather = match effect.evaluate_parameter(&feather_id, context.time) {
                Some(PropertyValue::Float(feather)) => feather,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "crop edge feather must be a number".to_owned(),
                    });
                }
                None => 0.0,
            };
            let grade = crate::CropGrade::new(left, top, right, bottom, zoom, feather).map_err(
                |error| EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: error.to_string(),
                },
            )?;
            if !zoom && feather == 0.0 {
                if [left, top, right, bottom].into_iter().any(|inset| inset > 1.0e-6) {
                    graph.append_unary(EffectRenderOp::Crop { left, top, right, bottom });
                }
            } else {
                graph.append_unary(EffectRenderOp::CropControlled { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static OFFSET: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "shift_x",
            "偏移",
            "水平偏移",
            PropertyValue::Float(0.0),
            Some(-(crate::OFFSET_MAX_SHIFT_PIXELS as f64)),
            Some(crate::OFFSET_MAX_SHIFT_PIXELS as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "shift_y",
            "偏移",
            "垂直偏移",
            PropertyValue::Float(0.0),
            Some(-(crate::OFFSET_MAX_SHIFT_PIXELS as f64)),
            Some(crate::OFFSET_MAX_SHIFT_PIXELS as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "blend_with_original",
            "偏移",
            "与原始图像混合",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(crate::OFFSET_MAX_BLEND_PERCENT as f64),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let shift_x_id = builtin_parameter_id(effect_type, "shift_x");
        let shift_y_id = builtin_parameter_id(effect_type, "shift_y");
        let blend_id = builtin_parameter_id(effect_type, "blend_with_original");
        Arc::new(move |effect, context, graph| {
            let shift_x = effect.evaluate_f32_parameter(&shift_x_id, context.time, 0.0);
            let shift_y = effect.evaluate_f32_parameter(&shift_y_id, context.time, 0.0);
            let blend = effect.evaluate_f32_parameter(&blend_id, context.time, 0.0) / 100.0;
            let grade = crate::OffsetGrade::new([shift_x, shift_y], blend);
            let Ok(grade) = grade else {
                return Err(EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: "offset shift or blend is outside the declared range".to_owned(),
                });
            };
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Offset { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static MIRROR: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "centre_x",
            "镜像",
            "反射中心 X",
            PropertyValue::Float(128.0),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "centre_y",
            "镜像",
            "反射中心 Y",
            PropertyValue::Float(128.0),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "angle",
            "镜像",
            "反射角度",
            PropertyValue::Float(0.0),
            None,
            None,
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let centre_x_id = builtin_parameter_id(effect_type, "centre_x");
        let centre_y_id = builtin_parameter_id(effect_type, "centre_y");
        let angle_id = builtin_parameter_id(effect_type, "angle");
        Arc::new(move |effect, context, graph| {
            let grade = crate::MirrorGrade::new(
                effect.evaluate_f32_parameter(&angle_id, context.time, 0.0),
                [
                    effect.evaluate_f32_parameter(&centre_x_id, context.time, 128.0),
                    effect.evaluate_f32_parameter(&centre_y_id, context.time, 128.0),
                ],
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            // The mirror has no blend term: whether a pixel is reflected
            // depends on the frame geometry, so the node is always kept.
            graph.append_unary(EffectRenderOp::Mirror { grade });
            Ok(())
        })
    }),
};

// This describes the coordinate system of authored values, including future
// keyframes. Legacy instances have absolute coordinates even at (128, 128).
const FLIP_GRID: &str = "flip_reference_grid_v1";

pub(super) fn initialize_flip(
    effect: &mut EffectNode,
    geometry: EffectProjectGeometry,
) -> Result<(), EffectDefinitionError> {
    let grid = [geometry.width(), geometry.height()];
    let invalid = |reason| EffectDefinitionError::InvalidProjectProperties {
        effect_key: effect.effect_type.key(),
        reason,
    };
    let midpoint =
        crate::FlipGrade::reference_centre(grid).map_err(|error| invalid(error.to_string()))?;
    for (key, centre) in ["centre_x", "centre_y"].into_iter().zip(midpoint) {
        effect
            .properties
            .set_static_value(
                &effect.effect_type.property_path(key),
                PropertyValue::Float(centre),
            )
            .map_err(|error| invalid(error.to_string()))?;
    }
    effect.params[FLIP_GRID] = serde_json::json!(grid);
    Ok(())
}

pub(super) static FLIP: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_enum_property(
            properties,
            effect_type,
            "axis",
            "翻转",
            "轴向",
            "horizontal",
            vec![
                ParameterEnumOption::new(
                    "horizontal",
                    "水平",
                    "mondrian.effect.flip.axis.horizontal",
                ),
                ParameterEnumOption::new("vertical", "垂直", "mondrian.effect.flip.axis.vertical"),
                ParameterEnumOption::new("both", "两者", "mondrian.effect.flip.axis.both"),
            ],
        );
        define_builtin_property(
            properties,
            effect_type,
            "centre_x",
            "翻转",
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
            "翻转",
            "中心 Y",
            PropertyValue::Float(128.0),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "blend_with_original",
            "翻转",
            "混合",
            PropertyValue::Float(100.0),
            Some(0.0),
            Some(crate::FLIP_MAX_BLEND_PERCENT as f64),
            Some(0.1),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let axis_id = builtin_parameter_id(effect_type, "axis");
        let centre_x_id = builtin_parameter_id(effect_type, "centre_x");
        let centre_y_id = builtin_parameter_id(effect_type, "centre_y");
        let blend_id = builtin_parameter_id(effect_type, "blend_with_original");
        Arc::new(move |effect, context, graph| {
            let axis = match effect.evaluate_parameter(&axis_id, context.time) {
                Some(PropertyValue::Enum(key)) => match crate::FlipAxis::from_key(&key) {
                    Some(axis) => axis,
                    None => {
                        return Err(EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key().to_string(),
                            effect_id: effect.id,
                            reason: format!("flip axis {key} is not a declared option"),
                        })
                    }
                },
                None => crate::FlipAxis::Horizontal,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key().to_string(),
                        effect_id: effect.id,
                        reason: "flip axis must be an enum".to_string(),
                    })
                }
            };
            let invalid = |reason| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let mut grade = crate::FlipGrade::new(
                axis,
                [
                    effect.evaluate_f32_parameter(&centre_x_id, context.time, 128.0),
                    effect.evaluate_f32_parameter(&centre_y_id, context.time, 128.0),
                ],
                effect.evaluate_f32_parameter(&blend_id, context.time, 100.0),
            )
            .map_err(|error| invalid(error.to_string()))?;
            if let Some(value) = effect.params.get(FLIP_GRID) {
                let grid = <[u32; 2] as serde::Deserialize>::deserialize(value)
                    .map_err(|error| invalid(format!("invalid flip reference grid: {error}")))?;
                grade =
                    grade.with_reference_grid(grid).map_err(|error| invalid(error.to_string()))?;
            }
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Flip { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static TRANSFORM: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "anchor_x",
            "变换",
            "定位点 X",
            PropertyValue::Float(0.0),
            Some(-(crate::TRANSFORM_MAX_CENTRE_PIXELS as f64)),
            Some(crate::TRANSFORM_MAX_CENTRE_PIXELS as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "anchor_y",
            "变换",
            "定位点 Y",
            PropertyValue::Float(0.0),
            Some(-(crate::TRANSFORM_MAX_CENTRE_PIXELS as f64)),
            Some(crate::TRANSFORM_MAX_CENTRE_PIXELS as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "position_x",
            "变换",
            "位置 X",
            PropertyValue::Float(0.0),
            Some(-(crate::TRANSFORM_MAX_CENTRE_PIXELS as f64)),
            Some(crate::TRANSFORM_MAX_CENTRE_PIXELS as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "position_y",
            "变换",
            "位置 Y",
            PropertyValue::Float(0.0),
            Some(-(crate::TRANSFORM_MAX_CENTRE_PIXELS as f64)),
            Some(crate::TRANSFORM_MAX_CENTRE_PIXELS as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "uniform_scale",
            "变换",
            "统一缩放",
            PropertyValue::Float(100.0),
            Some(crate::TRANSFORM_MIN_SCALE_PERCENT as f64),
            Some(crate::TRANSFORM_MAX_SCALE_PERCENT as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "scale_width",
            "变换",
            "宽度缩放",
            PropertyValue::Float(100.0),
            Some(crate::TRANSFORM_MIN_SCALE_PERCENT as f64),
            Some(crate::TRANSFORM_MAX_SCALE_PERCENT as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "scale_height",
            "变换",
            "高度缩放",
            PropertyValue::Float(100.0),
            Some(crate::TRANSFORM_MIN_SCALE_PERCENT as f64),
            Some(crate::TRANSFORM_MAX_SCALE_PERCENT as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "skew",
            "变换",
            "倾斜",
            PropertyValue::Float(0.0),
            Some(crate::TRANSFORM_MIN_SKEW_DEGREES as f64),
            Some(crate::TRANSFORM_MAX_SKEW_DEGREES as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "skew_axis",
            "变换",
            "倾斜轴",
            PropertyValue::Float(0.0),
            Some(-(crate::TRANSFORM_MAX_AXIS_DEGREES as f64)),
            Some(crate::TRANSFORM_MAX_AXIS_DEGREES as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "rotation",
            "变换",
            "旋转",
            PropertyValue::Float(0.0),
            Some(-(crate::TRANSFORM_MAX_ROTATION_DEGREES as f64)),
            Some(crate::TRANSFORM_MAX_ROTATION_DEGREES as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "opacity",
            "变换",
            "不透明度",
            PropertyValue::Float(100.0),
            Some(0.0),
            Some(100.0),
            Some(0.1),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "use_composition_shutter",
            "变换",
            "使用合成快门角度（暂保留：运动模糊需要逐帧速度）",
            "off",
            vec![
                ParameterEnumOption::new(
                    "off",
                    "关闭",
                    "mondrian.effect.transform.use_composition_shutter.off",
                ),
                ParameterEnumOption::new(
                    "on",
                    "开启",
                    "mondrian.effect.transform.use_composition_shutter.on",
                ),
            ],
        );
        define_builtin_property(
            properties,
            effect_type,
            "shutter_angle",
            "变换",
            "快门角度（暂保留：运动模糊需要逐帧速度）",
            PropertyValue::Float(180.0),
            Some(0.0),
            Some(crate::TRANSFORM_MAX_SHUTTER_DEGREES as f64),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "sampling",
            "变换",
            "采样",
            crate::TransformSampling::Low.as_key(),
            vec![
                ParameterEnumOption::new("low", "低", "mondrian.effect.transform.sampling.low"),
                ParameterEnumOption::new(
                    "normal",
                    "标准",
                    "mondrian.effect.transform.sampling.normal",
                ),
                ParameterEnumOption::new("high", "高", "mondrian.effect.transform.sampling.high"),
            ],
        );
    },
    factory: Factory::Frame(|effect_type| {
        let anchor_x_id = builtin_parameter_id(effect_type, "anchor_x");
        let anchor_y_id = builtin_parameter_id(effect_type, "anchor_y");
        let position_x_id = builtin_parameter_id(effect_type, "position_x");
        let position_y_id = builtin_parameter_id(effect_type, "position_y");
        let uniform_scale_id = builtin_parameter_id(effect_type, "uniform_scale");
        let scale_width_id = builtin_parameter_id(effect_type, "scale_width");
        let scale_height_id = builtin_parameter_id(effect_type, "scale_height");
        let skew_id = builtin_parameter_id(effect_type, "skew");
        let skew_axis_id = builtin_parameter_id(effect_type, "skew_axis");
        let rotation_id = builtin_parameter_id(effect_type, "rotation");
        let opacity_id = builtin_parameter_id(effect_type, "opacity");
        let shutter_id = builtin_parameter_id(effect_type, "use_composition_shutter");
        let shutter_angle_id = builtin_parameter_id(effect_type, "shutter_angle");
        let sampling_id = builtin_parameter_id(effect_type, "sampling");
        Arc::new(move |effect, context, graph| {
            let use_composition_shutter = match effect.evaluate_parameter(&shutter_id, context.time)
            {
                Some(PropertyValue::Enum(key)) => match key.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => {
                        return Err(EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: format!(
                                "transform use composition shutter {key} is not a declared option"
                            ),
                        })
                    }
                },
                None => false,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "transform use composition shutter must be an enum option"
                            .to_string(),
                    })
                }
            };
            let sampling = match effect.evaluate_parameter(&sampling_id, context.time) {
                Some(PropertyValue::Enum(key)) => match crate::TransformSampling::from_key(&key) {
                    Some(sampling) => sampling,
                    None => {
                        return Err(EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: format!("transform sampling {key} is not a declared option"),
                        })
                    }
                },
                None => crate::TransformSampling::Low,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "transform sampling must be an enum option".to_string(),
                    })
                }
            };
            let grade = crate::TransformGrade::new(
                [
                    effect.evaluate_f32_parameter(&anchor_x_id, context.time, 0.0),
                    effect.evaluate_f32_parameter(&anchor_y_id, context.time, 0.0),
                ],
                [
                    effect.evaluate_f32_parameter(&position_x_id, context.time, 0.0),
                    effect.evaluate_f32_parameter(&position_y_id, context.time, 0.0),
                ],
                effect.evaluate_f32_parameter(&uniform_scale_id, context.time, 100.0),
                effect.evaluate_f32_parameter(&scale_width_id, context.time, 100.0),
                effect.evaluate_f32_parameter(&scale_height_id, context.time, 100.0),
                effect.evaluate_f32_parameter(&skew_id, context.time, 0.0),
                effect.evaluate_f32_parameter(&skew_axis_id, context.time, 0.0),
                effect.evaluate_f32_parameter(&rotation_id, context.time, 0.0),
                effect.evaluate_f32_parameter(&opacity_id, context.time, 100.0),
                use_composition_shutter,
                effect.evaluate_f32_parameter(&shutter_angle_id, context.time, 180.0),
                sampling,
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Transform { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static CORNER_PIN: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "top_left_x",
            "边角定位",
            "左上 X",
            PropertyValue::Float(0.0),
            Some(crate::CORNER_PIN_MIN_COORDINATE as f64),
            Some(crate::CORNER_PIN_MAX_COORDINATE as f64),
            Some(0.001),
        );
        define_builtin_property(
            properties,
            effect_type,
            "top_left_y",
            "边角定位",
            "左上 Y",
            PropertyValue::Float(0.0),
            Some(crate::CORNER_PIN_MIN_COORDINATE as f64),
            Some(crate::CORNER_PIN_MAX_COORDINATE as f64),
            Some(0.001),
        );
        define_builtin_property(
            properties,
            effect_type,
            "top_right_x",
            "边角定位",
            "右上 X",
            PropertyValue::Float(1.0),
            Some(crate::CORNER_PIN_MIN_COORDINATE as f64),
            Some(crate::CORNER_PIN_MAX_COORDINATE as f64),
            Some(0.001),
        );
        define_builtin_property(
            properties,
            effect_type,
            "top_right_y",
            "边角定位",
            "右上 Y",
            PropertyValue::Float(0.0),
            Some(crate::CORNER_PIN_MIN_COORDINATE as f64),
            Some(crate::CORNER_PIN_MAX_COORDINATE as f64),
            Some(0.001),
        );
        define_builtin_property(
            properties,
            effect_type,
            "bottom_left_x",
            "边角定位",
            "左下 X",
            PropertyValue::Float(0.0),
            Some(crate::CORNER_PIN_MIN_COORDINATE as f64),
            Some(crate::CORNER_PIN_MAX_COORDINATE as f64),
            Some(0.001),
        );
        define_builtin_property(
            properties,
            effect_type,
            "bottom_left_y",
            "边角定位",
            "左下 Y",
            PropertyValue::Float(1.0),
            Some(crate::CORNER_PIN_MIN_COORDINATE as f64),
            Some(crate::CORNER_PIN_MAX_COORDINATE as f64),
            Some(0.001),
        );
        define_builtin_property(
            properties,
            effect_type,
            "bottom_right_x",
            "边角定位",
            "右下 X",
            PropertyValue::Float(1.0),
            Some(crate::CORNER_PIN_MIN_COORDINATE as f64),
            Some(crate::CORNER_PIN_MAX_COORDINATE as f64),
            Some(0.001),
        );
        define_builtin_property(
            properties,
            effect_type,
            "bottom_right_y",
            "边角定位",
            "右下 Y",
            PropertyValue::Float(1.0),
            Some(crate::CORNER_PIN_MIN_COORDINATE as f64),
            Some(crate::CORNER_PIN_MAX_COORDINATE as f64),
            Some(0.001),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let top_left_x_id = builtin_parameter_id(effect_type, "top_left_x");
        let top_left_y_id = builtin_parameter_id(effect_type, "top_left_y");
        let top_right_x_id = builtin_parameter_id(effect_type, "top_right_x");
        let top_right_y_id = builtin_parameter_id(effect_type, "top_right_y");
        let bottom_left_x_id = builtin_parameter_id(effect_type, "bottom_left_x");
        let bottom_left_y_id = builtin_parameter_id(effect_type, "bottom_left_y");
        let bottom_right_x_id = builtin_parameter_id(effect_type, "bottom_right_x");
        let bottom_right_y_id = builtin_parameter_id(effect_type, "bottom_right_y");
        Arc::new(move |effect, context, graph| {
            let grade = crate::CornerPinGrade::new(
                [
                    effect.evaluate_f32_parameter(&top_left_x_id, context.time, 0.0),
                    effect.evaluate_f32_parameter(&top_left_y_id, context.time, 0.0),
                ],
                [
                    effect.evaluate_f32_parameter(&top_right_x_id, context.time, 1.0),
                    effect.evaluate_f32_parameter(&top_right_y_id, context.time, 0.0),
                ],
                [
                    effect.evaluate_f32_parameter(&bottom_left_x_id, context.time, 0.0),
                    effect.evaluate_f32_parameter(&bottom_left_y_id, context.time, 1.0),
                ],
                [
                    effect.evaluate_f32_parameter(&bottom_right_x_id, context.time, 1.0),
                    effect.evaluate_f32_parameter(&bottom_right_y_id, context.time, 1.0),
                ],
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::CornerPin { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static VIDEO_COLLAGE: Builtin = Builtin {
    define: define_video_collage_properties,
    factory: Factory::Frame(|_| video_collage_graph_builder()),
};

pub(super) static BASIC_3D: Builtin = Builtin {
    define: |properties, effect_type| {
        let angle = f64::from(crate::BASIC_3D_MAX_ANGLE);
        let distance = f64::from(crate::BASIC_3D_MAX_DISTANCE);
        for (parameter, label, min, max, step) in [
            ("swivel", "旋转", -angle, angle, 0.1),
            ("tilt", "倾斜", -angle, angle, 0.1),
            ("distance", "与图像的距离", -distance, distance, 1.0),
            ("specular", "镜面高光", 0.0, 1.0, 0.01),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "基本 3D",
                label,
                PropertyValue::Float(0.0),
                Some(min),
                Some(max),
                Some(step),
            );
        }
    },
    factory: Factory::Frame(|effect_type| {
        let swivel = builtin_parameter_id(effect_type, "swivel");
        let tilt = builtin_parameter_id(effect_type, "tilt");
        let distance = builtin_parameter_id(effect_type, "distance");
        let specular = builtin_parameter_id(effect_type, "specular");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let number =
                |id: &ParameterId, field: &str| match effect.evaluate_parameter(id, context.time) {
                    Some(PropertyValue::Float(value)) => Ok(value),
                    Some(PropertyValue::Int(value)) => Ok(value as f32),
                    Some(_) => Err(invalid(format!("{field} must be a number"))),
                    None => Ok(0.0),
                };
            let grade = crate::Basic3DGrade::new(
                number(&swivel, "swivel")?,
                number(&tilt, "tilt")?,
                number(&distance, "distance")?,
                number(&specular, "specular")?,
            )
            .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Basic3D { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static CAMERA_VIEW: Builtin = Builtin {
    define: |properties, effect_type| {
        let angle = crate::CAMERA_VIEW_MAX_ANGLE;
        let angle_range = [-angle, angle];
        for (parameter, label, default, [min, max], step) in [
            ("longitude", "经度", 0.0, angle_range, 0.1),
            ("latitude", "纬度", 0.0, angle_range, 0.1),
            ("roll", "滚动", 0.0, angle_range, 0.1),
            (
                "focal_length",
                "焦距",
                crate::CAMERA_VIEW_DEFAULT_FOCAL,
                crate::CAMERA_VIEW_FOCAL_RANGE,
                1.0,
            ),
            (
                "distance",
                "距离",
                crate::CAMERA_VIEW_DEFAULT_DISTANCE,
                crate::CAMERA_VIEW_DISTANCE_RANGE,
                0.01,
            ),
            (
                "zoom",
                "缩放",
                crate::CAMERA_VIEW_DEFAULT_ZOOM,
                crate::CAMERA_VIEW_ZOOM_RANGE,
                0.1,
            ),
            ("fill_alpha", "填充 Alpha 颜色", 1.0, [0.0, 1.0], 0.01),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "摄像机视图",
                label,
                PropertyValue::Float(default),
                Some(f64::from(min)),
                Some(f64::from(max)),
                Some(step),
            );
        }
        let [r, g, b, a] = crate::CAMERA_VIEW_DEFAULT_FILL;
        define_builtin_property(
            properties,
            effect_type,
            "fill_color",
            "摄像机视图",
            "填充颜色",
            PropertyValue::Color(Color { r, g, b, a }),
            None,
            None,
            None,
        );
    },
    factory: Factory::Frame(|effect_type| {
        let longitude = builtin_parameter_id(effect_type, "longitude");
        let latitude = builtin_parameter_id(effect_type, "latitude");
        let roll = builtin_parameter_id(effect_type, "roll");
        let focal_length = builtin_parameter_id(effect_type, "focal_length");
        let distance = builtin_parameter_id(effect_type, "distance");
        let zoom = builtin_parameter_id(effect_type, "zoom");
        let fill_color = builtin_parameter_id(effect_type, "fill_color");
        let fill_alpha = builtin_parameter_id(effect_type, "fill_alpha");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let number = |id: &ParameterId, field: &str, default| match effect
                .evaluate_parameter(id, context.time)
            {
                Some(PropertyValue::Float(value)) => Ok(value),
                Some(PropertyValue::Int(value)) => Ok(value as f32),
                Some(_) => Err(invalid(format!("{field} must be a number"))),
                None => Ok(default),
            };
            let color = match effect.evaluate_parameter(&fill_color, context.time) {
                Some(PropertyValue::Color(color)) => [color.r, color.g, color.b, color.a],
                Some(_) => return Err(invalid("fill_color must be a color".into())),
                None => crate::CAMERA_VIEW_DEFAULT_FILL,
            };
            let grade = crate::CameraViewGrade::new(
                [
                    number(&longitude, "longitude", 0.0)?,
                    number(&latitude, "latitude", 0.0)?,
                    number(&roll, "roll", 0.0)?,
                ],
                number(
                    &focal_length,
                    "focal_length",
                    crate::CAMERA_VIEW_DEFAULT_FOCAL,
                )?,
                number(&distance, "distance", crate::CAMERA_VIEW_DEFAULT_DISTANCE)?,
                number(&zoom, "zoom", crate::CAMERA_VIEW_DEFAULT_ZOOM)?,
                color,
                number(&fill_alpha, "fill_alpha", 1.0)?,
            )
            .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::CameraView { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static BLANKING_FILL: Builtin = Builtin {
    define: define_blanking_fill_properties,
    factory: Factory::Frame(blanking_fill_graph_builder),
};

pub(super) static PICTURE_IN_PICTURE: Builtin = Builtin {
    define: |properties, effect_type| {
        const GROUP: &str = "画中画";
        define_builtin_property(
            properties,
            effect_type,
            "content",
            GROUP,
            "内容",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(2.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "scale",
            GROUP,
            "缩放",
            PropertyValue::Float(crate::PIP_DEFAULT_SCALE),
            Some(0.01),
            Some(20.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "pan_x",
            GROUP,
            "平移",
            PropertyValue::Float(crate::PIP_DEFAULT_PAN_X),
            Some(-1.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "pan_y",
            GROUP,
            "竖移",
            PropertyValue::Float(crate::PIP_DEFAULT_PAN_Y),
            Some(-1.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "anti_alias",
            GROUP,
            "柔化",
            PropertyValue::Float(crate::PIP_DEFAULT_ANTI_ALIAS),
            Some(0.0),
            Some(16.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "anchor",
            GROUP,
            "位置",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(8.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "lock_aspect",
            GROUP,
            "Lock Aspect Ratio",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "width",
            GROUP,
            "宽度",
            PropertyValue::Float(crate::PIP_DEFAULT_WIDTH),
            Some(0.01),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "height",
            GROUP,
            "高度",
            PropertyValue::Float(crate::PIP_DEFAULT_HEIGHT),
            Some(0.01),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "aspect_ratio",
            GROUP,
            "Aspect Ratio",
            PropertyValue::Float(crate::PIP_DEFAULT_ASPECT_RATIO),
            Some(0.05),
            Some(20.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "style",
            GROUP,
            "样式",
            PropertyValue::Float(1.0),
            Some(1.0),
            Some(2.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "rounding",
            GROUP,
            "圆角",
            PropertyValue::Float(crate::PIP_DEFAULT_ROUNDING),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "rotation",
            GROUP,
            "旋转",
            PropertyValue::Float(crate::PIP_DEFAULT_ROTATION),
            Some(-180.0),
            Some(180.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "opacity",
            GROUP,
            "不透明度",
            PropertyValue::Float(crate::PIP_DEFAULT_OPACITY),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "border",
            GROUP,
            "边框",
            PropertyValue::Float(crate::PIP_DEFAULT_BORDER),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "border_width",
            GROUP,
            "边框宽度",
            PropertyValue::Float(crate::PIP_DEFAULT_BORDER_WIDTH),
            Some(-0.5),
            Some(0.5),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "border_red",
            GROUP,
            "边框颜色 Red",
            PropertyValue::Float(crate::PIP_DEFAULT_BORDER_RED),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "border_green",
            GROUP,
            "边框颜色 Green",
            PropertyValue::Float(crate::PIP_DEFAULT_BORDER_GREEN),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "border_blue",
            GROUP,
            "边框颜色 Blue",
            PropertyValue::Float(crate::PIP_DEFAULT_BORDER_BLUE),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "border_opacity",
            GROUP,
            "边框不透明度",
            PropertyValue::Float(crate::PIP_DEFAULT_BORDER_OPACITY),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "fill_matching",
            GROUP,
            "填充与边框一致",
            PropertyValue::Float(crate::PIP_DEFAULT_FILL_MATCHING),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "fill",
            GROUP,
            "填充",
            PropertyValue::Float(crate::PIP_DEFAULT_FILL),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "fill_red",
            GROUP,
            "填充颜色 Red",
            PropertyValue::Float(crate::PIP_DEFAULT_FILL_RED),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "fill_green",
            GROUP,
            "填充颜色 Green",
            PropertyValue::Float(crate::PIP_DEFAULT_FILL_GREEN),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "fill_blue",
            GROUP,
            "填充颜色 Blue",
            PropertyValue::Float(crate::PIP_DEFAULT_FILL_BLUE),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "fill_opacity",
            GROUP,
            "填充不透明度",
            PropertyValue::Float(crate::PIP_DEFAULT_FILL_OPACITY),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "shadow",
            GROUP,
            "下拉阴影",
            PropertyValue::Float(crate::PIP_DEFAULT_SHADOW),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "shadow_strength",
            GROUP,
            "强度",
            PropertyValue::Float(crate::PIP_DEFAULT_SHADOW_STRENGTH),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "shadow_red",
            GROUP,
            "颜色 Red",
            PropertyValue::Float(crate::PIP_DEFAULT_SHADOW_RED),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "shadow_green",
            GROUP,
            "颜色 Green",
            PropertyValue::Float(crate::PIP_DEFAULT_SHADOW_GREEN),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "shadow_blue",
            GROUP,
            "颜色 Blue",
            PropertyValue::Float(crate::PIP_DEFAULT_SHADOW_BLUE),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "shadow_angle",
            GROUP,
            "投影角度",
            PropertyValue::Float(crate::PIP_DEFAULT_SHADOW_ANGLE),
            Some(-180.0),
            Some(180.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "shadow_distance",
            GROUP,
            "投影距离",
            PropertyValue::Float(crate::PIP_DEFAULT_SHADOW_DISTANCE),
            Some(-0.5),
            Some(0.5),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "shadow_zoom",
            GROUP,
            "扩展",
            PropertyValue::Float(crate::PIP_DEFAULT_SHADOW_ZOOM),
            Some(0.0),
            Some(5.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "shadow_blur",
            GROUP,
            "模糊",
            PropertyValue::Float(crate::PIP_DEFAULT_SHADOW_BLUR),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let content_id = builtin_parameter_id(effect_type, "content");
        let scale_id = builtin_parameter_id(effect_type, "scale");
        let pan_x_id = builtin_parameter_id(effect_type, "pan_x");
        let pan_y_id = builtin_parameter_id(effect_type, "pan_y");
        let anti_alias_id = builtin_parameter_id(effect_type, "anti_alias");
        let anchor_id = builtin_parameter_id(effect_type, "anchor");
        let lock_aspect_id = builtin_parameter_id(effect_type, "lock_aspect");
        let width_id = builtin_parameter_id(effect_type, "width");
        let height_id = builtin_parameter_id(effect_type, "height");
        let aspect_ratio_id = builtin_parameter_id(effect_type, "aspect_ratio");
        let style_id = builtin_parameter_id(effect_type, "style");
        let rounding_id = builtin_parameter_id(effect_type, "rounding");
        let rotation_id = builtin_parameter_id(effect_type, "rotation");
        let opacity_id = builtin_parameter_id(effect_type, "opacity");
        let border_id = builtin_parameter_id(effect_type, "border");
        let border_width_id = builtin_parameter_id(effect_type, "border_width");
        let border_red_id = builtin_parameter_id(effect_type, "border_red");
        let border_green_id = builtin_parameter_id(effect_type, "border_green");
        let border_blue_id = builtin_parameter_id(effect_type, "border_blue");
        let border_opacity_id = builtin_parameter_id(effect_type, "border_opacity");
        let fill_matching_id = builtin_parameter_id(effect_type, "fill_matching");
        let fill_id = builtin_parameter_id(effect_type, "fill");
        let fill_red_id = builtin_parameter_id(effect_type, "fill_red");
        let fill_green_id = builtin_parameter_id(effect_type, "fill_green");
        let fill_blue_id = builtin_parameter_id(effect_type, "fill_blue");
        let fill_opacity_id = builtin_parameter_id(effect_type, "fill_opacity");
        let shadow_id = builtin_parameter_id(effect_type, "shadow");
        let shadow_strength_id = builtin_parameter_id(effect_type, "shadow_strength");
        let shadow_red_id = builtin_parameter_id(effect_type, "shadow_red");
        let shadow_green_id = builtin_parameter_id(effect_type, "shadow_green");
        let shadow_blue_id = builtin_parameter_id(effect_type, "shadow_blue");
        let shadow_angle_id = builtin_parameter_id(effect_type, "shadow_angle");
        let shadow_distance_id = builtin_parameter_id(effect_type, "shadow_distance");
        let shadow_zoom_id = builtin_parameter_id(effect_type, "shadow_zoom");
        let shadow_blur_id = builtin_parameter_id(effect_type, "shadow_blur");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let defaults = crate::PictureInPictureParameters::default();
            let mut parameters = defaults;
            let numeric = |id: &ParameterId, default: f32| {
                effect.evaluate_f32_parameter(id, context.time, default)
            };
            // The four menu-shaped controls are authored as numbers, so the
            // builder rounds them onto their enum codes and rejects anything
            // that falls outside the authored range.
            let code = |value: f32, name: &str, minimum: u8, maximum: u8| {
                let rounded = value.round();
                if !(f32::from(minimum)..=f32::from(maximum)).contains(&rounded) {
                    return Err(invalid(format!(
                        "画中画的参数 {name} 必须是 {minimum} 到 {maximum} 之间的整数"
                    )));
                }
                Ok(rounded as u8)
            };
            let content = code(numeric(&content_id, 0.0), "内容", 0, 2)?;
            parameters.content = crate::PictureInPictureContent::from_code(content)
                .ok_or_else(|| invalid("画中画的内容必须是 0、1 或 2".to_string()))?;
            let anchor = code(numeric(&anchor_id, 0.0), "位置", 0, 8)?;
            parameters.anchor = crate::PictureInPictureAnchor::from_code(anchor)
                .ok_or_else(|| invalid("画中画的位置必须是 0 到 8".to_string()))?;
            let style = code(numeric(&style_id, 1.0), "样式", 1, 2)?;
            parameters.style = crate::PictureInPictureStyle::from_code(style)
                .ok_or_else(|| invalid("画中画的样式必须是 1 或 2".to_string()))?;
            parameters.lock_aspect =
                code(numeric(&lock_aspect_id, 0.0), "Lock Aspect Ratio", 0, 1)? != 0;
            parameters.scale = numeric(&scale_id, defaults.scale);
            parameters.pan_x = numeric(&pan_x_id, defaults.pan_x);
            parameters.pan_y = numeric(&pan_y_id, defaults.pan_y);
            parameters.anti_alias = numeric(&anti_alias_id, defaults.anti_alias);
            parameters.width = numeric(&width_id, defaults.width);
            parameters.height = numeric(&height_id, defaults.height);
            parameters.aspect_ratio = numeric(&aspect_ratio_id, defaults.aspect_ratio);
            parameters.rounding = numeric(&rounding_id, defaults.rounding);
            parameters.rotation = numeric(&rotation_id, defaults.rotation);
            parameters.opacity = numeric(&opacity_id, defaults.opacity);
            parameters.border = numeric(&border_id, defaults.border);
            parameters.border_width = numeric(&border_width_id, defaults.border_width);
            parameters.border_red = numeric(&border_red_id, defaults.border_red);
            parameters.border_green = numeric(&border_green_id, defaults.border_green);
            parameters.border_blue = numeric(&border_blue_id, defaults.border_blue);
            parameters.border_opacity = numeric(&border_opacity_id, defaults.border_opacity);
            parameters.fill_matching = numeric(&fill_matching_id, defaults.fill_matching);
            parameters.fill = numeric(&fill_id, defaults.fill);
            parameters.fill_red = numeric(&fill_red_id, defaults.fill_red);
            parameters.fill_green = numeric(&fill_green_id, defaults.fill_green);
            parameters.fill_blue = numeric(&fill_blue_id, defaults.fill_blue);
            parameters.fill_opacity = numeric(&fill_opacity_id, defaults.fill_opacity);
            parameters.shadow = numeric(&shadow_id, defaults.shadow);
            parameters.shadow_strength = numeric(&shadow_strength_id, defaults.shadow_strength);
            parameters.shadow_red = numeric(&shadow_red_id, defaults.shadow_red);
            parameters.shadow_green = numeric(&shadow_green_id, defaults.shadow_green);
            parameters.shadow_blue = numeric(&shadow_blue_id, defaults.shadow_blue);
            parameters.shadow_angle = numeric(&shadow_angle_id, defaults.shadow_angle);
            parameters.shadow_distance = numeric(&shadow_distance_id, defaults.shadow_distance);
            parameters.shadow_zoom = numeric(&shadow_zoom_id, defaults.shadow_zoom);
            parameters.shadow_blur = numeric(&shadow_blur_id, defaults.shadow_blur);
            let grade = crate::PictureInPictureGrade::new(parameters).map_err(|error| {
                invalid(format!("画中画的参数 {} 必须是数值", error.parameter()))
            })?;
            // The kernel resolves the window size, the centre and the shadow
            // from the frame size when it runs, so the builder never reads the
            // frame and the stored grade stays frame-relative.
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::PictureInPicture { grade });
            }
            Ok(())
        })
    }),
};
