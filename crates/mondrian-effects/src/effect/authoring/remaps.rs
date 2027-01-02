//! Property schemas and graph factories for remaps.

use super::*;

pub(super) static GRID_WARP: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "row_count",
            "网格变形",
            "行数",
            PropertyValue::Int(crate::GRID_WARP_DEFAULT_AXIS),
            Some(crate::GRID_WARP_MIN_AXIS as f64),
            Some(crate::GRID_WARP_MAX_AXIS as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "column_count",
            "网格变形",
            "列数",
            PropertyValue::Int(crate::GRID_WARP_DEFAULT_AXIS),
            Some(crate::GRID_WARP_MIN_AXIS as f64),
            Some(crate::GRID_WARP_MAX_AXIS as f64),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "quality",
            "网格变形",
            "品质",
            &crate::GRID_WARP_DEFAULT_QUALITY.to_string(),
            (crate::GRID_WARP_QUALITY_MIN..=crate::GRID_WARP_QUALITY_MAX)
                .map(|quality| {
                    ParameterEnumOption::new(
                        quality.to_string(),
                        quality.to_string(),
                        format!("mondrian.effect.grid_warp.quality.{quality}"),
                    )
                })
                .collect(),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let row_count_id = builtin_parameter_id(effect_type, "row_count");
        let column_count_id = builtin_parameter_id(effect_type, "column_count");
        let quality_id = builtin_parameter_id(effect_type, "quality");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let read_axis = |id: &ParameterId, name: &str| -> Result<u32, EffectGraphBuildError> {
                match effect.evaluate_parameter(id, context.time) {
                    Some(PropertyValue::Int(value)) => u32::try_from(value)
                        .map_err(|_| invalid(format!("{name} must be a positive integer"))),
                    Some(_) => Err(invalid(format!("{name} must be an integer"))),
                    None => Ok(crate::GRID_WARP_DEFAULT_AXIS as u32),
                }
            };
            let quality = match effect.evaluate_parameter(&quality_id, context.time) {
                Some(PropertyValue::Enum(key)) => key.parse::<u32>().map_err(|_| {
                    invalid(format!("grid warp quality {key} is not a declared option"))
                })?,
                Some(_) => {
                    return Err(invalid(
                        "grid warp quality must be an enumeration".to_owned(),
                    ));
                }
                None => crate::GRID_WARP_DEFAULT_QUALITY,
            };
            let columns = read_axis(&column_count_id, "grid warp column count")?;
            let rows = read_axis(&row_count_id, "grid warp row count")?;
            let grade = crate::GridWarpGrade::new(columns, rows, quality)
                .map_err(|error| invalid(error.to_string()))?;
            // Two-or-fewer cells on either axis are the identity, so no
            // node is appended.
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::GridWarp { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static MAGNIFY: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_enum_property(
            properties,
            effect_type,
            "shape",
            "放大",
            "形状",
            "circle",
            vec![
                ParameterEnumOption::new("circle", "圆形", "mondrian.effect.magnify.shape.circle"),
                ParameterEnumOption::new("square", "方形", "mondrian.effect.magnify.shape.square"),
            ],
        );
        define_builtin_property(
            properties,
            effect_type,
            "centre_x",
            "放大",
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
            "放大",
            "中心 Y",
            PropertyValue::Float(128.0),
            None,
            None,
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "magnification",
            "放大",
            "放大率",
            PropertyValue::Float(150.0),
            Some(100.0),
            Some(20_000.0),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "link",
            "放大",
            "链接",
            "independent",
            vec![
                ParameterEnumOption::new(
                    "independent",
                    "独立",
                    "mondrian.effect.magnify.link.independent",
                ),
                ParameterEnumOption::new(
                    "follow_magnification",
                    "跟随放大率",
                    "mondrian.effect.magnify.link.follow_magnification",
                ),
                ParameterEnumOption::new(
                    "inverse_magnification",
                    "反向跟随",
                    "mondrian.effect.magnify.link.inverse_magnification",
                ),
            ],
        );
        define_builtin_property(
            properties,
            effect_type,
            "size",
            "放大",
            "大小",
            PropertyValue::Float(100.0),
            Some(crate::MAGNIFY_MIN_DIAMETER_PIXELS as f64),
            Some(crate::MAGNIFY_MAX_DIAMETER_PIXELS as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "feather",
            "放大",
            "羽化",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(crate::MAGNIFY_MAX_FEATHER_PIXELS as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "opacity",
            "放大",
            "不透明度",
            PropertyValue::Float(100.0),
            Some(0.0),
            Some(100.0),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "scaling",
            "放大",
            "缩放",
            "bilinear",
            vec![
                ParameterEnumOption::new(
                    "bilinear",
                    "双线性",
                    "mondrian.effect.magnify.scaling.bilinear",
                ),
                ParameterEnumOption::new(
                    "supersample_2",
                    "2×2 超采样",
                    "mondrian.effect.magnify.scaling.supersample_2",
                ),
                ParameterEnumOption::new(
                    "supersample_4",
                    "4×4 超采样",
                    "mondrian.effect.magnify.scaling.supersample_4",
                ),
            ],
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "blend_mode",
            "放大",
            "混合模式",
            crate::fractal_noise::blend_mode_key(mondrian_core::BlendMode::Normal),
            mondrian_core::display_labels::blend_mode_options()
                .iter()
                .filter_map(|option| {
                    let mode = option.mode?;
                    if !crate::magnify::is_declared_blend_mode(mode) {
                        return None;
                    }
                    let key = crate::fractal_noise::blend_mode_key(mode);
                    Some(ParameterEnumOption::new(
                        key,
                        option.label,
                        format!("mondrian.effect.magnify.blend_mode.{key}"),
                    ))
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "resize_layer",
            "放大",
            "图层外扩比例",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let shape_id = builtin_parameter_id(effect_type, "shape");
        let centre_x_id = builtin_parameter_id(effect_type, "centre_x");
        let centre_y_id = builtin_parameter_id(effect_type, "centre_y");
        let magnification_id = builtin_parameter_id(effect_type, "magnification");
        let link_id = builtin_parameter_id(effect_type, "link");
        let size_id = builtin_parameter_id(effect_type, "size");
        let feather_id = builtin_parameter_id(effect_type, "feather");
        let opacity_id = builtin_parameter_id(effect_type, "opacity");
        let scaling_id = builtin_parameter_id(effect_type, "scaling");
        let blend_mode_id = builtin_parameter_id(effect_type, "blend_mode");
        let resize_id = builtin_parameter_id(effect_type, "resize_layer");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let enumeration = |parameter_id: &ParameterId,
                               label: &str|
             -> Result<Option<String>, EffectGraphBuildError> {
                match effect.evaluate_parameter(parameter_id, context.time) {
                    Some(PropertyValue::Enum(key)) => Ok(Some(key)),
                    Some(_) => Err(invalid(format!("magnify {label} must be an enumeration"))),
                    None => Ok(None),
                }
            };
            let shape = match enumeration(&shape_id, "shape")? {
                Some(key) => crate::MagnifyShape::from_key(&key).ok_or_else(|| {
                    invalid(format!("magnify shape {key} is not a declared option"))
                })?,
                None => crate::MagnifyShape::Circle,
            };
            let link = match enumeration(&link_id, "link")? {
                Some(key) => crate::MagnifyLink::from_key(&key).ok_or_else(|| {
                    invalid(format!("magnify link {key} is not a declared option"))
                })?,
                None => crate::MagnifyLink::Independent,
            };
            let scaling = match enumeration(&scaling_id, "scaling")? {
                Some(key) => crate::MagnifyScaling::from_key(&key).ok_or_else(|| {
                    invalid(format!("magnify scaling {key} is not a declared option"))
                })?,
                None => crate::MagnifyScaling::Bilinear,
            };
            let blend_mode = match enumeration(&blend_mode_id, "blend mode")? {
                Some(key) => {
                    let mode =
                        crate::fractal_noise::blend_mode_from_key(&key).ok_or_else(|| {
                            invalid(format!("magnify blend mode {key} is not a declared option"))
                        })?;
                    if !crate::magnify::is_declared_blend_mode(mode) {
                        return Err(invalid(format!(
                            "magnify blend mode {key} is not one of the declared lens modes"
                        )));
                    }
                    mode
                }
                None => mondrian_core::BlendMode::Normal,
            };
            let centre_x = effect.evaluate_f32_parameter(&centre_x_id, context.time, 128.0);
            let centre_y = effect.evaluate_f32_parameter(&centre_y_id, context.time, 128.0);
            if !centre_x.is_finite() || !centre_y.is_finite() {
                return Err(invalid("magnify centre must be a finite point".to_owned()));
            }
            let magnification_percent =
                effect.evaluate_f32_parameter(&magnification_id, context.time, 150.0);
            if !(100.0..=20_000.0).contains(&magnification_percent) {
                return Err(invalid(format!(
                    "magnify magnification {magnification_percent} is outside 100..=20000"
                )));
            }
            let magnification = magnification_percent / 100.0;
            let size = effect.evaluate_f32_parameter(&size_id, context.time, 100.0);
            if !(crate::MAGNIFY_MIN_DIAMETER_PIXELS..=crate::MAGNIFY_MAX_DIAMETER_PIXELS)
                .contains(&size)
            {
                return Err(invalid(format!(
                    "magnify size {size} is outside {}..={}",
                    crate::MAGNIFY_MIN_DIAMETER_PIXELS,
                    crate::MAGNIFY_MAX_DIAMETER_PIXELS
                )));
            }
            let feather = effect.evaluate_f32_parameter(&feather_id, context.time, 0.0);
            if !(0.0..=crate::MAGNIFY_MAX_FEATHER_PIXELS).contains(&feather) {
                return Err(invalid(format!(
                    "magnify feather {feather} is outside 0..={}",
                    crate::MAGNIFY_MAX_FEATHER_PIXELS
                )));
            }
            let opacity = effect.evaluate_f32_parameter(&opacity_id, context.time, 100.0);
            if !(0.0..=100.0).contains(&opacity) {
                return Err(invalid(format!(
                    "magnify opacity {opacity} is outside 0..=100"
                )));
            }
            let grade = crate::MagnifyGrade::new(
                [centre_x, centre_y],
                link.diameter_for(size, magnification),
                magnification,
                feather,
                opacity / 100.0,
                shape,
                scaling,
                blend_mode,
            );
            let mut grade = grade
                .and_then(|grade| {
                    grade.with_layer_resize(effect.evaluate_f32_parameter(
                        &resize_id,
                        context.time,
                        0.0,
                    ))
                })
                .map_err(|error| invalid(error.to_string()))?;
            if let Some(grid) = reference_grid(effect, MAGNIFY_GRID)? {
                grade =
                    grade.with_reference_grid(grid).map_err(|error| invalid(error.to_string()))?;
            }
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Magnify { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static BEZIER_WARP: Builtin = Builtin {
    define: |properties, effect_type| {
        // Dump order: the twelve points run clockwise from the top-left
        // corner, two tangents between each pair of corners; the grade
        // stores them in exactly this order.
        const POINTS: [(&str, &str); 24] = [
            ("vertex-top-left-x", "上左顶点 X"),
            ("vertex-top-left-y", "上左顶点 Y"),
            ("top-handle-left-x", "上左切点 X"),
            ("top-handle-left-y", "上左切点 Y"),
            ("top-handle-right-x", "上右切点 X"),
            ("top-handle-right-y", "上右切点 Y"),
            ("vertex-top-right-x", "右上顶点 X"),
            ("vertex-top-right-y", "右上顶点 Y"),
            ("right-handle-top-x", "右上切点 X"),
            ("right-handle-top-y", "右上切点 Y"),
            ("right-handle-bottom-x", "右下切点 X"),
            ("right-handle-bottom-y", "右下切点 Y"),
            ("vertex-bottom-right-x", "下右顶点 X"),
            ("vertex-bottom-right-y", "下右顶点 Y"),
            ("bottom-handle-right-x", "下右切点 X"),
            ("bottom-handle-right-y", "下右切点 Y"),
            ("bottom-handle-left-x", "下左切点 X"),
            ("bottom-handle-left-y", "下左切点 Y"),
            ("vertex-bottom-left-x", "左下顶点 X"),
            ("vertex-bottom-left-y", "左下顶点 Y"),
            ("left-handle-bottom-x", "左下切点 X"),
            ("left-handle-bottom-y", "左下切点 Y"),
            ("left-handle-top-x", "左上切点 X"),
            ("left-handle-top-y", "左上切点 Y"),
        ];
        for (index, (parameter, name)) in POINTS.into_iter().enumerate() {
            let point = crate::bezier_warp::BEZIER_WARP_DEFAULT_REFERENCE_POINTS[index / 2];
            let default = if index % 2 == 0 { point[0] } else { point[1] };
            // The reference box is advisory: an author may drag a point past
            // it (the kernel only rejects coordinates beyond four boxes), so
            // these stay unitless, unbounded, and stepped by whole reference
            // pixels.
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "贝塞尔曲线变形",
                name,
                PropertyValue::Float(default),
                None,
                None,
                Some(1.0),
            );
        }
        define_builtin_enum_property(
            properties,
            effect_type,
            "quality",
            "贝塞尔曲线变形",
            "品质",
            &crate::BEZIER_WARP_DEFAULT_QUALITY.to_string(),
            (crate::BEZIER_WARP_MIN_QUALITY..=crate::BEZIER_WARP_MAX_QUALITY)
                .map(|quality| {
                    ParameterEnumOption::new(
                        quality.to_string(),
                        quality.to_string(),
                        format!("mondrian.effect.bezier_warp.quality.{quality}"),
                    )
                })
                .collect(),
        );
    },
    factory: Factory::Frame(|effect_type| {
        // Twelve points, each authored as an x/y pair, in dump order.
        const POINTS: [&str; 12] = [
            "vertex-top-left",
            "top-handle-left",
            "top-handle-right",
            "vertex-top-right",
            "right-handle-top",
            "right-handle-bottom",
            "vertex-bottom-right",
            "bottom-handle-right",
            "bottom-handle-left",
            "vertex-bottom-left",
            "left-handle-bottom",
            "left-handle-top",
        ];
        let mut point_ids = Vec::with_capacity(24);
        for point in POINTS {
            point_ids.push(builtin_parameter_id(effect_type, &format!("{point}-x")));
            point_ids.push(builtin_parameter_id(effect_type, &format!("{point}-y")));
        }
        let quality_id = builtin_parameter_id(effect_type, "quality");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let quality = match effect.evaluate_parameter(&quality_id, context.time) {
                Some(PropertyValue::Enum(key)) => key.parse::<u32>().map_err(|_| {
                    invalid(format!(
                        "bezier warp quality {key} is not a declared option"
                    ))
                })?,
                Some(_) => {
                    return Err(invalid(
                        "bezier warp quality must be an enumeration".to_owned(),
                    ));
                }
                None => crate::BEZIER_WARP_DEFAULT_QUALITY,
            };
            let mut points = [[0.0_f32; 2]; 12];
            for (index, id) in point_ids.iter().enumerate() {
                let fallback =
                    crate::bezier_warp::BEZIER_WARP_DEFAULT_REFERENCE_POINTS[index / 2][index % 2];
                points[index / 2][index % 2] =
                    effect.evaluate_f32_parameter(id, context.time, fallback);
            }
            let grade = crate::BezierWarpGrade::from_reference_points(points, quality)
                .map_err(|error| invalid(error.to_string()))?;
            // The untouched default patch is the identity, so no node is
            // appended.
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::BezierWarp { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static VR_ROTATE_SPHERE: Builtin = Builtin {
    define: |properties, effect_type| {
        // Display order is the author-visible order: the VR bookkeeping
        // first, then the frame layout, then the field of view, then the
        // three rotation angles and finally the direction switch.
        define_builtin_property(
            properties,
            effect_type,
            "auto_vr",
            "VR 旋转球面",
            "自动 VR 属性",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "frame_layout",
            "VR 旋转球面",
            "帧布局",
            crate::VrFrameLayout::Monoscopic.key(),
            crate::VrFrameLayout::ALL
                .into_iter()
                .map(|layout| {
                    ParameterEnumOption::new(
                        layout.key(),
                        layout.label(),
                        format!(
                            "mondrian.effect.vr_rotate_sphere.frame_layout.{}",
                            layout.key()
                        ),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "horizontal_fov",
            "VR 旋转球面",
            "水平视角",
            PropertyValue::Float(360.0),
            Some(f64::from(crate::VR_ROTATE_SPHERE_MIN_FOV_DEGREES)),
            Some(f64::from(
                crate::VR_ROTATE_SPHERE_MAX_HORIZONTAL_FOV_DEGREES,
            )),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "vertical_fov",
            "VR 旋转球面",
            "垂直视角",
            PropertyValue::Float(180.0),
            Some(f64::from(crate::VR_ROTATE_SPHERE_MIN_FOV_DEGREES)),
            Some(f64::from(crate::VR_ROTATE_SPHERE_MAX_VERTICAL_FOV_DEGREES)),
            Some(1.0),
        );
        for (parameter, name) in [
            ("tilt_x", "倾斜 (X 轴)"),
            ("pan_y", "平移 (Y 轴)"),
            ("roll_z", "滚动 (Z 轴)"),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "VR 旋转球面",
                name,
                PropertyValue::Float(0.0),
                None,
                None,
                Some(1.0),
            );
        }
        define_builtin_property(
            properties,
            effect_type,
            "invert",
            "VR 旋转球面",
            "反旋转",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
    },
    factory: Factory::Frame(|effect_type| {
        let auto_vr_id = builtin_parameter_id(effect_type, "auto_vr");
        let frame_layout_id = builtin_parameter_id(effect_type, "frame_layout");
        let horizontal_fov_id = builtin_parameter_id(effect_type, "horizontal_fov");
        let vertical_fov_id = builtin_parameter_id(effect_type, "vertical_fov");
        let tilt_x_id = builtin_parameter_id(effect_type, "tilt_x");
        let pan_y_id = builtin_parameter_id(effect_type, "pan_y");
        let roll_z_id = builtin_parameter_id(effect_type, "roll_z");
        let invert_id = builtin_parameter_id(effect_type, "invert");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            // The VR flag is lazy: it is read so that a change is authored
            // and serialized, then intentionally discarded, because it
            // describes the authoring workflow rather than the projection.
            let auto_vr = match effect.evaluate_parameter(&auto_vr_id, context.time) {
                Some(PropertyValue::Bool(value)) => value,
                Some(_) => {
                    return Err(invalid(
                        "vr rotate sphere auto vr must be a boolean".to_owned(),
                    ));
                }
                None => false,
            };
            let _ = auto_vr;
            let layout = match effect.evaluate_parameter(&frame_layout_id, context.time) {
                Some(PropertyValue::Enum(key)) => {
                    crate::VrFrameLayout::from_key(&key).ok_or_else(|| {
                        invalid(format!(
                            "vr rotate sphere frame layout {key} is not a declared option"
                        ))
                    })?
                }
                Some(_) => {
                    return Err(invalid(
                        "vr rotate sphere frame layout must be an enumeration".to_owned(),
                    ));
                }
                None => crate::VrFrameLayout::Monoscopic,
            };
            let horizontal_fov = effect.evaluate_f32_parameter(
                &horizontal_fov_id,
                context.time,
                crate::VR_ROTATE_SPHERE_MAX_HORIZONTAL_FOV_DEGREES,
            );
            let vertical_fov = effect.evaluate_f32_parameter(
                &vertical_fov_id,
                context.time,
                crate::VR_ROTATE_SPHERE_MAX_VERTICAL_FOV_DEGREES,
            );
            let tilt_x = effect.evaluate_f32_parameter(&tilt_x_id, context.time, 0.0);
            let pan_y = effect.evaluate_f32_parameter(&pan_y_id, context.time, 0.0);
            let roll_z = effect.evaluate_f32_parameter(&roll_z_id, context.time, 0.0);
            let invert = match effect.evaluate_parameter(&invert_id, context.time) {
                Some(PropertyValue::Bool(value)) => value,
                Some(_) => {
                    return Err(invalid(
                        "vr rotate sphere invert must be a boolean".to_owned(),
                    ));
                }
                None => false,
            };
            let grade = crate::VrRotateSphereGrade::new(
                f64::from(horizontal_fov),
                f64::from(vertical_fov),
                f64::from(tilt_x),
                f64::from(pan_y),
                f64::from(roll_z),
                layout,
                invert,
            )
            .map_err(|error| invalid(error.to_string()))?;
            // Zero rotation is the identity, so no node is appended.
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::VrRotateSphere { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static VR_SPHERE_TO_PLANE: Builtin = Builtin {
    define: |properties, effect_type| {
        // The field of view comes first, then the three projection tilt
        // angles, then the direction switch. The output always exists:
        // there is no identity camera for a perspective projection.
        define_builtin_property(
            properties,
            effect_type,
            "horizontal_fov",
            "VR 球面到平面",
            "水平视角",
            PropertyValue::Float(90.0),
            Some(f64::from(crate::VR_SPHERE_TO_PLANE_MIN_FOV_DEGREES)),
            Some(f64::from(crate::VR_SPHERE_TO_PLANE_MAX_FOV_DEGREES)),
            Some(1.0),
        );
        for (parameter, name) in [
            ("projection_tilt_x", "投影倾斜 (X 轴)"),
            ("projection_tilt_y", "投影倾斜 (Y 轴)"),
            ("projection_tilt_z", "投影倾斜 (Z 轴)"),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "VR 球面到平面",
                name,
                PropertyValue::Float(0.0),
                None,
                None,
                Some(1.0),
            );
        }
        define_builtin_property(
            properties,
            effect_type,
            "invert",
            "VR 球面到平面",
            "反旋转",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
    },
    factory: Factory::Frame(|effect_type| {
        let horizontal_fov_id = builtin_parameter_id(effect_type, "horizontal_fov");
        let projection_tilt_x_id = builtin_parameter_id(effect_type, "projection_tilt_x");
        let projection_tilt_y_id = builtin_parameter_id(effect_type, "projection_tilt_y");
        let projection_tilt_z_id = builtin_parameter_id(effect_type, "projection_tilt_z");
        let invert_id = builtin_parameter_id(effect_type, "invert");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let horizontal_fov = effect.evaluate_f32_parameter(
                &horizontal_fov_id,
                context.time,
                crate::VR_SPHERE_TO_PLANE_DEFAULT_FOV_DEGREES,
            );
            let tilt_x = effect.evaluate_f32_parameter(&projection_tilt_x_id, context.time, 0.0);
            let tilt_y = effect.evaluate_f32_parameter(&projection_tilt_y_id, context.time, 0.0);
            let tilt_z = effect.evaluate_f32_parameter(&projection_tilt_z_id, context.time, 0.0);
            let invert = match effect.evaluate_parameter(&invert_id, context.time) {
                Some(PropertyValue::Bool(value)) => value,
                Some(_) => {
                    return Err(invalid(
                        "vr sphere to plane invert must be a boolean".to_owned(),
                    ));
                }
                None => false,
            };
            let grade = crate::VrSphereToPlaneGrade::new(
                f64::from(horizontal_fov),
                f64::from(tilt_x),
                f64::from(tilt_y),
                f64::from(tilt_z),
                invert,
            )
            .map_err(|error| invalid(error.to_string()))?;
            // A perspective projection always has a lens, so the pass is
            // appended even for the default view: there is no identity.
            graph.append_unary(EffectRenderOp::VrSphereToPlane { grade });
            Ok(())
        })
    }),
};

pub(super) static VR_PROJECT_2D: Builtin = Builtin {
    define: |properties, effect_type| {
        // Display order is the author-visible order: the VR bookkeeping,
        // the frame layout, the two fields of view, the patch scale and
        // disparity, the feather, then the source pose and the projection
        // pose.
        define_builtin_property(
            properties,
            effect_type,
            "auto_vr",
            "VR 平面到球面",
            "自动 VR 属性",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "frame_layout",
            "VR 平面到球面",
            "帧布局",
            crate::VrFrameLayout::Monoscopic.key(),
            crate::VrFrameLayout::ALL
                .into_iter()
                .map(|layout| {
                    ParameterEnumOption::new(
                        layout.key(),
                        layout.label(),
                        format!(
                            "mondrian.effect.vr_project_2d.frame_layout.{}",
                            layout.key()
                        ),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "horizontal_fov",
            "VR 平面到球面",
            "水平视角",
            PropertyValue::Float(360.0),
            Some(f64::from(crate::VR_PROJECT_2D_MIN_HORIZONTAL_FOV_DEGREES)),
            Some(f64::from(crate::VR_PROJECT_2D_MAX_HORIZONTAL_FOV_DEGREES)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "vertical_fov",
            "VR 平面到球面",
            "垂直视角",
            PropertyValue::Float(180.0),
            Some(f64::from(crate::VR_PROJECT_2D_MIN_VERTICAL_FOV_DEGREES)),
            Some(f64::from(crate::VR_PROJECT_2D_MAX_VERTICAL_FOV_DEGREES)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "scale",
            "VR 平面到球面",
            "缩放 (度)",
            PropertyValue::Float(60.0),
            Some(f64::from(crate::VR_PROJECT_2D_MIN_SCALE_DEGREES)),
            Some(f64::from(crate::VR_PROJECT_2D_MAX_SCALE_DEGREES)),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "stereo_disparity",
            "VR 平面到球面",
            "立体视差 (度)",
            PropertyValue::Float(0.0),
            Some(f64::from(crate::VR_PROJECT_2D_MIN_STEREO_DISPARITY_DEGREES)),
            Some(f64::from(crate::VR_PROJECT_2D_MAX_STEREO_DISPARITY_DEGREES)),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "feather",
            "VR 平面到球面",
            "羽化",
            PropertyValue::Float(10.0),
            Some(f64::from(crate::VR_PROJECT_2D_MIN_FEATHER_PERCENT)),
            Some(f64::from(crate::VR_PROJECT_2D_MAX_FEATHER_PERCENT)),
            Some(1.0),
        );
        for (parameter, name) in [
            ("source_tilt_x", "源倾斜 (X 轴)"),
            ("source_pan_y", "源平移 (Y 轴)"),
            ("source_roll_z", "源滚动 (Z 轴)"),
            ("projection_tilt_x", "投影倾斜 (X 轴)"),
            ("projection_pan_y", "投影平移 (Y 轴)"),
            ("projection_roll_z", "投影滚动 (Z 轴)"),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "VR 平面到球面",
                name,
                PropertyValue::Float(0.0),
                None,
                None,
                Some(1.0),
            );
        }
    },
    factory: Factory::Frame(|effect_type| {
        let auto_vr_id = builtin_parameter_id(effect_type, "auto_vr");
        let frame_layout_id = builtin_parameter_id(effect_type, "frame_layout");
        let horizontal_fov_id = builtin_parameter_id(effect_type, "horizontal_fov");
        let vertical_fov_id = builtin_parameter_id(effect_type, "vertical_fov");
        let scale_id = builtin_parameter_id(effect_type, "scale");
        let stereo_disparity_id = builtin_parameter_id(effect_type, "stereo_disparity");
        let feather_id = builtin_parameter_id(effect_type, "feather");
        let source_tilt_x_id = builtin_parameter_id(effect_type, "source_tilt_x");
        let source_pan_y_id = builtin_parameter_id(effect_type, "source_pan_y");
        let source_roll_z_id = builtin_parameter_id(effect_type, "source_roll_z");
        let projection_tilt_x_id = builtin_parameter_id(effect_type, "projection_tilt_x");
        let projection_pan_y_id = builtin_parameter_id(effect_type, "projection_pan_y");
        let projection_roll_z_id = builtin_parameter_id(effect_type, "projection_roll_z");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            // The VR flag is lazy: it is read so that a change is authored
            // and serialized, then intentionally discarded, because it
            // describes the authoring workflow rather than the projection.
            let auto_vr = match effect.evaluate_parameter(&auto_vr_id, context.time) {
                Some(PropertyValue::Bool(value)) => value,
                Some(_) => {
                    return Err(invalid(
                        "vr project 2d auto vr must be a boolean".to_owned(),
                    ));
                }
                None => false,
            };
            let _ = auto_vr;
            let layout = match effect.evaluate_parameter(&frame_layout_id, context.time) {
                Some(PropertyValue::Enum(key)) => {
                    crate::VrFrameLayout::from_key(&key).ok_or_else(|| {
                        invalid(format!(
                            "vr project 2d frame layout {key} is not a declared option"
                        ))
                    })?
                }
                Some(_) => {
                    return Err(invalid(
                        "vr project 2d frame layout must be an enumeration".to_owned(),
                    ));
                }
                None => crate::VrFrameLayout::Monoscopic,
            };
            let horizontal_fov = effect.evaluate_f32_parameter(
                &horizontal_fov_id,
                context.time,
                crate::VR_PROJECT_2D_DEFAULT_HORIZONTAL_FOV_DEGREES,
            );
            let vertical_fov = effect.evaluate_f32_parameter(
                &vertical_fov_id,
                context.time,
                crate::VR_PROJECT_2D_DEFAULT_VERTICAL_FOV_DEGREES,
            );
            let scale = effect.evaluate_f32_parameter(
                &scale_id,
                context.time,
                crate::VR_PROJECT_2D_DEFAULT_SCALE_DEGREES,
            );
            let stereo_disparity = effect.evaluate_f32_parameter(
                &stereo_disparity_id,
                context.time,
                crate::VR_PROJECT_2D_DEFAULT_STEREO_DISPARITY_DEGREES,
            );
            let feather = effect.evaluate_f32_parameter(
                &feather_id,
                context.time,
                crate::VR_PROJECT_2D_DEFAULT_FEATHER_PERCENT,
            );
            let source_tilt_x = effect.evaluate_f32_parameter(&source_tilt_x_id, context.time, 0.0);
            let source_pan_y = effect.evaluate_f32_parameter(&source_pan_y_id, context.time, 0.0);
            let source_roll_z = effect.evaluate_f32_parameter(&source_roll_z_id, context.time, 0.0);
            let projection_tilt_x =
                effect.evaluate_f32_parameter(&projection_tilt_x_id, context.time, 0.0);
            let projection_pan_y =
                effect.evaluate_f32_parameter(&projection_pan_y_id, context.time, 0.0);
            let projection_roll_z =
                effect.evaluate_f32_parameter(&projection_roll_z_id, context.time, 0.0);
            let grade = crate::VrProject2DGrade::new(
                f64::from(horizontal_fov),
                f64::from(vertical_fov),
                f64::from(scale),
                f64::from(stereo_disparity),
                f64::from(feather),
                f64::from(source_tilt_x),
                f64::from(source_pan_y),
                f64::from(source_roll_z),
                f64::from(projection_tilt_x),
                f64::from(projection_pan_y),
                f64::from(projection_roll_z),
                layout,
            )
            .map_err(|error| invalid(error.to_string()))?;
            // A 60 degree card at the centre is the normal result, so the
            // pass is appended even for the default parameters: there is no
            // identity.
            graph.append_unary(EffectRenderOp::VrProject2D { grade });
            Ok(())
        })
    }),
};

pub(super) static DISPLACEMENT_MAP: Builtin = Builtin {
    define: |properties, effect_type| {
        use crate::{DisplacementMapBehavior, DisplacementMapChannel};
        let group = "置换图";
        define_builtin_property(
            properties,
            effect_type,
            "map_source",
            group,
            "置换图层",
            PropertyValue::VisualSource(mondrian_core::VisualSourceReference::Unbound),
            None,
            None,
            None,
        );
        for (channel, channel_label, default, amount, amount_label) in [
            (
                "horizontal_channel",
                "用于水平置换",
                DisplacementMapChannel::Red,
                "horizontal_amount",
                "最大水平置换",
            ),
            (
                "vertical_channel",
                "用于垂直置换",
                DisplacementMapChannel::Green,
                "vertical_amount",
                "最大垂直置换",
            ),
        ] {
            let options = DisplacementMapChannel::ALL
                .into_iter()
                .map(|choice| {
                    let key = choice.as_key();
                    ParameterEnumOption::new(
                        key,
                        key,
                        format!("mondrian.effect.displacement_map.{channel}.{key}"),
                    )
                })
                .collect();
            define_builtin_enum_property(
                properties,
                effect_type,
                channel,
                group,
                channel_label,
                default.as_key(),
                options,
            );
            let limit = f64::from(crate::DISPLACEMENT_MAP_MAX_PIXELS);
            define_builtin_property(
                properties,
                effect_type,
                amount,
                group,
                amount_label,
                PropertyValue::Float(5.0),
                Some(-limit),
                Some(limit),
                Some(0.1),
            );
        }
        let behavior = DisplacementMapBehavior::ALL
            .into_iter()
            .map(|choice| {
                let key = choice.as_key();
                ParameterEnumOption::new(
                    key,
                    key,
                    format!("mondrian.effect.displacement_map.map_behavior.{key}"),
                )
            })
            .collect();
        define_builtin_enum_property(
            properties,
            effect_type,
            "map_behavior",
            group,
            "置换图特性",
            DisplacementMapBehavior::Center.as_key(),
            behavior,
        );
        for (key, label, default) in [
            ("wrap", "环绕像素", false),
            ("expand_output", "扩展输出", true),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                key,
                group,
                label,
                PropertyValue::Bool(default),
                None,
                None,
                None,
            );
        }
    },
    factory: Factory::Frame(|effect_type| {
        use crate::{DisplacementMapBehavior, DisplacementMapChannel, DisplacementMapGrade};
        let source = builtin_parameter_id(effect_type, "map_source");
        let horizontal = builtin_parameter_id(effect_type, "horizontal_channel");
        let vertical = builtin_parameter_id(effect_type, "vertical_channel");
        let amount_x = builtin_parameter_id(effect_type, "horizontal_amount");
        let amount_y = builtin_parameter_id(effect_type, "vertical_amount");
        let behavior = builtin_parameter_id(effect_type, "map_behavior");
        let wrap = builtin_parameter_id(effect_type, "wrap");
        let expand = builtin_parameter_id(effect_type, "expand_output");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let channel = |id: &ParameterId| {
                effect
                    .evaluate_enum_parameter(id, context.time)
                    .as_deref()
                    .and_then(DisplacementMapChannel::from_key)
                    .ok_or_else(|| invalid(format!("invalid displacement channel {id}")))
            };
            let toggle = |id: &ParameterId| match effect.evaluate_parameter(id, context.time) {
                Some(PropertyValue::Bool(value)) => Ok(value),
                _ => Err(invalid(format!("invalid displacement toggle {id}"))),
            };
            let map_behavior = effect
                .evaluate_enum_parameter(&behavior, context.time)
                .as_deref()
                .and_then(DisplacementMapBehavior::from_key)
                .ok_or_else(|| invalid("invalid displacement map layout".into()))?;
            let grade = DisplacementMapGrade::new(
                [
                    effect.evaluate_f32_parameter(&amount_x, context.time, 5.0),
                    effect.evaluate_f32_parameter(&amount_y, context.time, 5.0),
                ],
                [channel(&horizontal)?, channel(&vertical)?],
                map_behavior,
                toggle(&wrap)?,
                toggle(&expand)?,
            )
            .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                let auxiliary = graph.append_visual_source_input(
                    effect,
                    &source,
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    EffectColorDomainContract::SCENE_LINEAR,
                )?;
                let output = graph.add_auxiliary_effect(
                    graph.current_output(),
                    auxiliary,
                    EffectRenderOp::DisplacementMap { grade },
                    crate::AuxiliaryRole::Map,
                    crate::AuxiliarySampling::PRIMARY_GRID_LINEAR_CLAMP,
                );
                graph.set_current_output(output);
            }
            Ok(())
        })
    }),
};

pub(super) static SMEAR: Builtin = Builtin {
    define: |properties, effect_type| {
        let group = "漩涡条纹";
        for (key, label, default, range) in [
            (
                "source_mask",
                "源蒙版",
                PropertyValue::MaskReference(None),
                None,
            ),
            (
                "boundary_mask",
                "边界蒙版",
                PropertyValue::MaskReference(None),
                None,
            ),
            (
                "mask_offset",
                "蒙版位移",
                PropertyValue::Vec2(glam::Vec2::new(0.55, 0.5)),
                None,
            ),
            ("mask_rotation", "蒙版旋转", PropertyValue::Float(0.0), None),
            (
                "mask_scale",
                "蒙版缩放",
                PropertyValue::Float(1.0),
                Some((f64::from(0.1_f32), 2.0, 0.01)),
            ),
            (
                "percent",
                "百分比",
                PropertyValue::Float(0.0),
                Some((0.0, 100.0, 1.0)),
            ),
            (
                "elasticity",
                "弹性",
                PropertyValue::Int(1),
                Some((1.0, 9.0, 1.0)),
            ),
            (
                "calculation_density",
                "计算密度",
                PropertyValue::Int(2),
                Some((1.0, 3.0, 1.0)),
            ),
        ] {
            let (minimum, maximum, step) = range.map_or((None, None, None), |(min, max, step)| {
                (Some(min), Some(max), Some(step))
            });
            define_builtin_property(
                properties,
                effect_type,
                key,
                group,
                label,
                default,
                minimum,
                maximum,
                step,
            );
        }
    },
    factory: Factory::Frame(|effect_type| {
        let [source, boundary, offset, rotation, scale, percent, elasticity, density] = [
            "source_mask",
            "boundary_mask",
            "mask_offset",
            "mask_rotation",
            "mask_scale",
            "percent",
            "elasticity",
            "calculation_density",
        ]
        .map(|key| builtin_parameter_id(effect_type, key));
        Arc::new(move |effect, context, graph| {
            let invalid = |reason| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let strength = effect.evaluate_f32_parameter(&percent, context.time, 0.0);
            if strength == 0.0 {
                return Ok(());
            }
            let (Some(source), Some(boundary)) = (
                effect.evaluate_mask_reference_parameter(&source).flatten(),
                effect.evaluate_mask_reference_parameter(&boundary).flatten(),
            ) else {
                return Ok(());
            };
            let source = graph.resolve_effect_mask(source).map_err(|e| invalid(e.to_string()))?;
            let boundary =
                graph.resolve_effect_mask(boundary).map_err(|e| invalid(e.to_string()))?;
            let target = match effect.evaluate_parameter(&offset, context.time) {
                Some(PropertyValue::Vec2(value)) => value.to_array().map(f64::from),
                None => [f64::from(0.55_f32), 0.5],
                _ => return Err(invalid("mask offset must be a point".into())),
            };
            let integer = |id, default| match effect.evaluate_parameter(id, context.time) {
                Some(PropertyValue::Int(value)) => u32::try_from(value).unwrap_or(0),
                None => default,
                _ => 0,
            };
            let grade = crate::mask_deformation::MaskDeformation::new(
                &source.shape,
                &boundary.shape,
                crate::mask_deformation::MaskDeformationControls {
                    target,
                    angle_degrees: f64::from(effect.evaluate_f32_parameter(
                        &rotation,
                        context.time,
                        0.0,
                    )),
                    scale: f64::from(effect.evaluate_f32_parameter(&scale, context.time, 1.0)),
                    strength: f64::from(strength) / 100.0,
                    elasticity: integer(&elasticity, 1),
                    density: integer(&density, 2),
                },
            )
            .map_err(|e| invalid(e.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Smear { grade: Arc::new(grade) });
            }
            Ok(())
        })
    }),
};

pub(super) static RESHAPE: Builtin = Builtin {
    define: |properties, effect_type| {
        for (key, label, default, range) in [
            (
                "source_mask",
                "源蒙版",
                PropertyValue::MaskReference(None),
                None,
            ),
            (
                "destination_mask",
                "目标蒙版",
                PropertyValue::MaskReference(None),
                None,
            ),
            (
                "boundary_mask",
                "边界蒙版",
                PropertyValue::MaskReference(None),
                None,
            ),
            (
                "percent",
                "百分比",
                PropertyValue::Float(0.0),
                Some((0.0, 100.0)),
            ),
            (
                "elasticity",
                "弹性",
                PropertyValue::Int(1),
                Some((1.0, 9.0)),
            ),
            (
                "calculation_density",
                "计算密度",
                PropertyValue::Int(1),
                Some((1.0, 3.0)),
            ),
            (
                "correspondence_points",
                "对应点",
                PropertyValue::MaskCorrespondencePoints(Default::default()),
                None,
            ),
        ] {
            let (minimum, maximum, step) = range.map_or((None, None, None), |(min, max)| {
                (Some(min), Some(max), Some(1.0))
            });
            define_builtin_property(
                properties,
                effect_type,
                key,
                "改变形状",
                label,
                default,
                minimum,
                maximum,
                step,
            );
        }
    },
    factory: Factory::Frame(|effect_type| {
        let [source, destination, boundary, percent, elasticity, density, points] = [
            "source_mask",
            "destination_mask",
            "boundary_mask",
            "percent",
            "elasticity",
            "calculation_density",
            "correspondence_points",
        ]
        .map(|key| builtin_parameter_id(effect_type, key));
        Arc::new(move |effect, context, graph| {
            let invalid = |reason| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let strength = effect.evaluate_f32_parameter(&percent, context.time, 0.0);
            if strength == 0.0 {
                return Ok(());
            }
            let (Some(source), Some(destination)) = (
                effect.evaluate_mask_reference_parameter(&source).flatten(),
                effect.evaluate_mask_reference_parameter(&destination).flatten(),
            ) else {
                return Ok(());
            };
            let resolve = |id| graph.resolve_effect_mask(id).map_err(|e| invalid(e.to_string()));
            let source = resolve(source)?;
            let destination = resolve(destination)?;
            let boundary = effect
                .evaluate_mask_reference_parameter(&boundary)
                .flatten()
                .map(resolve)
                .transpose()?;
            let points = match effect.evaluate_parameter(&points, context.time) {
                Some(PropertyValue::MaskCorrespondencePoints(value)) => value,
                _ => return Err(invalid("correspondence points require a point list".into())),
            };
            let integer = |id| match effect.evaluate_parameter(id, context.time) {
                Some(PropertyValue::Int(value)) => u32::try_from(value).unwrap_or(0),
                None => 1,
                _ => 0,
            };
            let grade = crate::mask_deformation::MaskDeformation::reshape(
                &source.shape,
                &destination.shape,
                boundary.as_ref().map(|mask| &mask.shape),
                &points,
                f64::from(strength) / 100.0,
                integer(&elasticity),
                integer(&density),
            )
            .map_err(|e| invalid(e.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Reshape { grade: Arc::new(grade) });
            }
            Ok(())
        })
    }),
};

pub(super) static PAGE_TURN: Builtin = Builtin {
    define: |properties, effect_type| {
        // The nine authored values mirror the kernel: the corner controls,
        // the fold position, direction and radius, the light direction, the
        // render mode, the back page offset and opacity, and the paper
        // colour.
        const GROUP: &str = "翻页";
        define_builtin_enum_property(
            properties,
            effect_type,
            "controls",
            GROUP,
            "控制",
            crate::PageTurnControls::DEFAULT.as_key(),
            crate::PageTurnControls::ALL
                .iter()
                .map(|controls| {
                    ParameterEnumOption::new(
                        controls.as_key(),
                        controls.label(),
                        format!("builtin.page_turn.controls.{}", controls.as_key()),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "fold_position",
            GROUP,
            "折角位置",
            PropertyValue::Vec2(glam::Vec2::new(
                crate::PAGE_TURN_DEFAULT_FOLD_POSITION[0],
                crate::PAGE_TURN_DEFAULT_FOLD_POSITION[1],
            )),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "fold_direction",
            GROUP,
            "折角方向",
            PropertyValue::Float(crate::PAGE_TURN_DEFAULT_FOLD_DIRECTION),
            Some(crate::PAGE_TURN_MIN_FOLD_DIRECTION as f64),
            Some(crate::PAGE_TURN_MAX_FOLD_DIRECTION as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "fold_radius",
            GROUP,
            "折角半径",
            PropertyValue::Float(crate::PAGE_TURN_DEFAULT_FOLD_RADIUS),
            Some(crate::PAGE_TURN_MIN_FOLD_RADIUS as f64),
            Some(crate::PAGE_TURN_MAX_FOLD_RADIUS as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "light_direction",
            GROUP,
            "光照方向",
            PropertyValue::Float(crate::PAGE_TURN_DEFAULT_LIGHT_DIRECTION),
            Some(crate::PAGE_TURN_MIN_LIGHT_DIRECTION as f64),
            Some(crate::PAGE_TURN_MAX_LIGHT_DIRECTION as f64),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "render",
            GROUP,
            "渲染",
            crate::PageTurnRender::DEFAULT.as_key(),
            crate::PageTurnRender::ALL
                .iter()
                .map(|render| {
                    ParameterEnumOption::new(
                        render.as_key(),
                        render.label(),
                        format!("builtin.page_turn.render.{}", render.as_key()),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "back_page",
            GROUP,
            "背页",
            PropertyValue::Float(crate::PAGE_TURN_DEFAULT_BACK_PAGE),
            Some(crate::PAGE_TURN_MIN_BACK_PAGE as f64),
            Some(crate::PAGE_TURN_MAX_BACK_PAGE as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "back_opacity",
            GROUP,
            "背页不透明度",
            PropertyValue::Float(crate::PAGE_TURN_DEFAULT_BACK_OPACITY),
            Some(crate::PAGE_TURN_MIN_BACK_OPACITY as f64),
            Some(crate::PAGE_TURN_MAX_BACK_OPACITY as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "paper_colour",
            GROUP,
            "纸张颜色",
            PropertyValue::Color(Color {
                r: crate::PAGE_TURN_DEFAULT_PAPER_COLOUR[0],
                g: crate::PAGE_TURN_DEFAULT_PAPER_COLOUR[1],
                b: crate::PAGE_TURN_DEFAULT_PAPER_COLOUR[2],
                a: 1.0,
            }),
            None,
            None,
            None,
        );
    },
    factory: Factory::Frame(|effect_type| {
        let fold_position_id = builtin_parameter_id(effect_type, "fold_position");
        let paper_colour_id = builtin_parameter_id(effect_type, "paper_colour");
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
                    Some(_) => Err(invalid(format!("翻页的参数 {parameter} 必须是数值"))),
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
                        None => Err(invalid(format!("翻页的{name}没有对应的菜单项 {key}"))),
                    },
                    Some(_) => Err(invalid(format!("翻页的{name}必须是菜单项"))),
                    None => Ok(None),
                }
            }
            let defaults = crate::PageTurnParameters::default();
            let mut parameters = defaults;
            if let Some(value) = read_menu(
                effect,
                context,
                &invalid,
                "controls",
                "控制",
                crate::PageTurnControls::from_key,
            )? {
                parameters.controls = value;
            }
            match effect.evaluate_parameter(&fold_position_id, context.time) {
                Some(PropertyValue::Vec2(position)) => {
                    parameters.fold_position = [position.x, position.y];
                }
                Some(_) => return Err(invalid("翻页的折角位置必须是二维坐标".to_string())),
                None => {}
            }
            parameters.fold_direction = read_number(
                effect,
                context,
                &invalid,
                "fold_direction",
                defaults.fold_direction,
            )?;
            parameters.fold_radius = read_number(
                effect,
                context,
                &invalid,
                "fold_radius",
                defaults.fold_radius,
            )?;
            parameters.light_direction = read_number(
                effect,
                context,
                &invalid,
                "light_direction",
                defaults.light_direction,
            )?;
            if let Some(value) = read_menu(
                effect,
                context,
                &invalid,
                "render",
                "渲染",
                crate::PageTurnRender::from_key,
            )? {
                parameters.render = value;
            }
            parameters.back_page =
                read_number(effect, context, &invalid, "back_page", defaults.back_page)?;
            parameters.back_opacity = read_number(
                effect,
                context,
                &invalid,
                "back_opacity",
                defaults.back_opacity,
            )?;
            match effect.evaluate_parameter(&paper_colour_id, context.time) {
                Some(PropertyValue::Color(colour)) => {
                    parameters.paper_colour = [colour.r, colour.g, colour.b];
                }
                Some(_) => return Err(invalid("翻页的纸张颜色必须是颜色值".to_string())),
                None => {}
            }
            let grade = crate::PageTurnGrade::new(parameters)
                .map_err(|error| invalid(format!("翻页的参数 {} 必须是数值", error.parameter())))?;
            // The fold, the shading and the back page always change the
            // frame, so the grade is never the identity and the spatial
            // node is always built.
            graph.append_unary(EffectRenderOp::PageTurn { grade });
            Ok(())
        })
    }),
};

pub(super) static LIQUIFY: Builtin = Builtin {
    define: liquify::define_properties,
    factory: Factory::Frame(|_| liquify::graph_builder()),
};
