//! Property schemas and graph factories for grading.

use super::*;

pub(super) static BASIC_CORRECTION: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_enum_property(
            properties,
            effect_type,
            "exposure_channels",
            "Exposure",
            "通道",
            "master",
            vec![
                ParameterEnumOption::new(
                    "master",
                    "主通道",
                    "builtin.basic_correction.exposure_channels.master",
                ),
                ParameterEnumOption::new(
                    "individual_channels",
                    "单个通道",
                    "builtin.basic_correction.exposure_channels.individual_channels",
                ),
            ],
        );
        for (group, prefix) in [
            ("Master", "master"),
            ("Red", "red"),
            ("Green", "green"),
            ("Blue", "blue"),
        ] {
            let (exposure_name, offset_name, gamma_name) = match prefix {
                "master" => ("曝光度", "偏移", "灰度系数校正"),
                "red" => ("红色曝光度", "红色偏移", "红色灰度系数校正"),
                "green" => ("绿色曝光度", "绿色偏移", "绿色灰度系数校正"),
                "blue" => ("蓝色曝光度", "蓝色偏移", "蓝色灰度系数校正"),
                _ => unreachable!(),
            };
            define_builtin_property(
                properties,
                effect_type,
                &format!("{prefix}_exposure"),
                group,
                exposure_name,
                PropertyValue::Float(0.0),
                Some(-100.0),
                Some(100.0),
                Some(0.01),
            );
            define_builtin_property(
                properties,
                effect_type,
                &format!("{prefix}_offset"),
                group,
                offset_name,
                PropertyValue::Float(0.0),
                Some(-2.0),
                Some(2.0),
                Some(0.01),
            );
            define_builtin_property(
                properties,
                effect_type,
                &format!("{prefix}_gamma"),
                group,
                gamma_name,
                PropertyValue::Float(1.0),
                Some(0.1),
                Some(10.0),
                Some(0.01),
            );
        }
        let bypass_path = effect_type.property_path("bypass_linear_light");
        let mut bypass =
            PropertyDescriptor::new(bypass_path, "不使用线性光转换", PropertyValue::Bool(false))
                .with_parameter_id(builtin_parameter_id(effect_type, "bypass_linear_light"))
                .with_animatable(false);
        bypass.ui_metadata = AnimatablePropertyUiMetadata {
            group_name: Some("Exposure".to_owned()),
            supports_spatial: false,
            initially_disabled: false,
            hidden_in_inspector: false,
            display_order: Some(properties.iter().count() as u32),
            parametric_channel_labels: None,
            parametric_background: None,
        };
        properties.define(bypass);
    },
    factory: Factory::Frame(|_| {
        Arc::new(move |effect, context, graph| {
            let grade = crate::exposure_grade_from_node(effect, context.time).map_err(|error| {
                EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: error.to_string(),
                }
            })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::ExposureGrade { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static WHITE_BALANCE: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "temperature",
            "白平衡",
            "色温",
            PropertyValue::Float(6500.0),
            Some(1000.0),
            Some(20_000.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "tint",
            "白平衡",
            "色调",
            PropertyValue::Float(0.0),
            Some(-150.0),
            Some(150.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "strength",
            "白平衡",
            "强度",
            PropertyValue::Float(100.0),
            Some(0.0),
            Some(100.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "sample_color",
            "白平衡",
            "吸管取样",
            PropertyValue::Color(Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }),
            None,
            None,
            None,
        );
    },
    factory: Factory::Frame(|_| {
        Arc::new(move |effect, context, graph| {
            let grade = white_balance_parameters(effect, context.working_color_space, context.time)
                .map_err(|reason| EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason,
                })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::WhiteBalanceWorkbook { grade });
            }
            Ok(())
        })
    }),
};

/// Sampling and invalidation share the same frozen cube. Frame evaluators
/// never consult the file system, including when the authored path changes.
#[derive(Clone)]
struct FrozenCube {
    lut: Arc<PreparedLut3D>,
    domain: EffectColorDomain,
    path: std::path::PathBuf,
}

impl FrozenCube {
    fn prepare(
        effect: &EffectNode,
        resources: EffectPreparationContext<'_>,
        processing_space_id: &ParameterId,
        path_id: &ParameterId,
    ) -> Result<Self, EffectGraphBuildError> {
        let processing_key = effect
            .evaluate_enum_parameter(processing_space_id, TimelineTime::ZERO)
            .ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: "LUT processing space must be an enumeration".to_owned(),
            })?;
        let Some(processing_domain) = lut_processing_domain(&processing_key) else {
            return Err(EffectGraphBuildError::ResourceUnavailable {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                parameter_id: processing_space_id.clone(),
                recovery: EffectResourceRecovery::AuthorEdit,
                reason: "LUT processing color space is unassigned".to_owned(),
            });
        };
        let Some(ParameterResourceReference::ExternalFile { path }) =
            effect.evaluate_resource_parameter(path_id, TimelineTime::ZERO)
        else {
            return Err(EffectGraphBuildError::ResourceUnavailable {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                parameter_id: path_id.clone(),
                recovery: EffectResourceRecovery::AuthorEdit,
                reason: "resource is not bound to an external LUT file".to_string(),
            });
        };
        let path = path.into_native_path().map_err(|error| {
            EffectGraphBuildError::ResourceUnavailable {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                parameter_id: path_id.clone(),
                recovery: EffectResourceRecovery::AuthorEdit,
                reason: error.to_string(),
            }
        })?;
        if !path.is_absolute() {
            return Err(EffectGraphBuildError::ResourceUnavailable {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                parameter_id: path_id.clone(),
                recovery: EffectResourceRecovery::AuthorEdit,
                reason: "LUT resource has no absolute Project directory owner".into(),
            });
        }
        let prepared_lut = resources.prepare_cube_lut(&path).map_err(|error| {
            EffectGraphBuildError::ResourceUnavailable {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                parameter_id: path_id.clone(),
                recovery: EffectResourceRecovery::ExternalChange,
                reason: format!("{}: {error}", path.display()),
            }
        })?;

        Ok(Self { lut: prepared_lut, domain: processing_domain, path })
    }

    fn append(
        &self,
        graph: &mut crate::EffectGraphBuilderState,
        intensity: f32,
        options: crate::Lut3DOptions,
    ) {
        graph.append_unary_in_domain(
            EffectRenderOp::Lut3D { lut: Arc::clone(&self.lut), intensity, options },
            EffectColorDomainContract::preserving(self.domain),
        );
    }

    fn bind(self, evaluator: EffectGraphBuilder) -> PreparedEffectEvaluator {
        PreparedEffectEvaluator::new(evaluator)
            .with_retained_resource_bytes(self.lut.retained_bytes_estimate())
            .with_dependency(EffectResourceDependency::CubeLut {
                path: self.path,
                semantic_fingerprint: *self.lut.semantic_fingerprint(),
            })
    }
}

pub(super) static LUT_3D: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_enum_property(
            properties,
            effect_type,
            "processing_space",
            "LUT",
            "处理色彩空间",
            "unassigned",
            lut_processing_space_options(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "path",
            "LUT",
            "LUT 文件",
            PropertyValue::Resource(ParameterResourceReference::Unbound),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "intensity",
            "LUT",
            "LUT 强度",
            PropertyValue::Float(1.0),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "interpolation",
            "LUT",
            "插值方式",
            "tetrahedral",
            vec![
                ParameterEnumOption::new(
                    "trilinear",
                    "三线性",
                    "builtin.lut_3d.interpolation.trilinear",
                ),
                ParameterEnumOption::new(
                    "tetrahedral",
                    "四面体",
                    "builtin.lut_3d.interpolation.tetrahedral",
                ),
            ],
        );
        define_builtin_property(
            properties,
            effect_type,
            "invert",
            "LUT",
            "反转",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "input_range",
            "LUT",
            "输入范围",
            "auto",
            vec![
                ParameterEnumOption::new("auto", "自动", "builtin.lut_3d.input_range.auto"),
                ParameterEnumOption::new("full", "全范围", "builtin.lut_3d.input_range.full"),
                ParameterEnumOption::new("video", "视频范围", "builtin.lut_3d.input_range.video"),
            ],
        );
    },
    factory: Factory::Prepared(|effect_type| {
        let processing_space_id = builtin_parameter_id(effect_type, "processing_space");
        let path_id = builtin_parameter_id(effect_type, "path");
        let intensity_id = builtin_parameter_id(effect_type, "intensity");
        let interpolation_id = builtin_parameter_id(effect_type, "interpolation");
        let invert_id = builtin_parameter_id(effect_type, "invert");
        let input_range_id = builtin_parameter_id(effect_type, "input_range");
        Arc::new(move |effect, _working_color_space, resources| {
            let cube = FrozenCube::prepare(effect, resources, &processing_space_id, &path_id)?;
            let evaluator_cube = cube.clone();
            let evaluator_intensity_id = intensity_id.clone();
            let evaluator_interpolation_id = interpolation_id.clone();
            let evaluator_invert_id = invert_id.clone();
            let evaluator_input_range_id = input_range_id.clone();
            let evaluator: EffectGraphBuilder = Arc::new(move |effect, context, graph| {
                let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason,
                };
                let interpolation =
                    match effect.evaluate_parameter(&evaluator_interpolation_id, context.time) {
                        Some(PropertyValue::Enum(key)) => crate::LutInterpolation::from_key(&key)
                            .ok_or_else(|| {
                            invalid(format!("LUT interpolation {key} is not a declared option"))
                        })?,
                        _ => {
                            return Err(invalid(
                                "LUT interpolation must be an enumeration".to_owned(),
                            ));
                        }
                    };
                let invert = match effect.evaluate_parameter(&evaluator_invert_id, context.time) {
                    Some(PropertyValue::Bool(value)) => value,
                    _ => return Err(invalid("LUT invert must be a boolean".to_owned())),
                };
                let input_range = match effect
                    .evaluate_parameter(&evaluator_input_range_id, context.time)
                {
                    Some(PropertyValue::Enum(key)) => crate::LutInputRange::from_key(&key)
                        .ok_or_else(|| {
                            invalid(format!("LUT input range {key} is not a declared option"))
                        })?,
                    _ => {
                        return Err(invalid("LUT input range must be an enumeration".to_owned()));
                    }
                };
                let Some(PropertyValue::Float(intensity)) =
                    effect.evaluate_parameter(&evaluator_intensity_id, context.time)
                else {
                    return Err(invalid("LUT intensity must be numeric".to_owned()));
                };
                if intensity > 1.0e-4 {
                    evaluator_cube.append(
                        graph,
                        intensity,
                        crate::Lut3DOptions { interpolation, invert, input_range },
                    );
                }
                Ok(())
            });
            Ok(cube.bind(evaluator))
        })
    }),
};

pub(super) static COLOR_WHEEL: Builtin = Builtin {
    define: |properties, effect_type| {
        use crate::three_way_color::{
            THREE_WAY_COLOR_GROUP_BALANCE as BALANCE,
            THREE_WAY_COLOR_GROUP_HIGHLIGHTS as HIGHLIGHTS, THREE_WAY_COLOR_GROUP_LEVELS as LEVELS,
            THREE_WAY_COLOR_GROUP_MASTER as MASTER, THREE_WAY_COLOR_GROUP_MIDTONES as MIDTONES,
            THREE_WAY_COLOR_GROUP_PREVIEW as PREVIEW, THREE_WAY_COLOR_GROUP_SECONDARY as SECONDARY,
            THREE_WAY_COLOR_GROUP_SHADOWS as SHADOWS,
            THREE_WAY_COLOR_GROUP_TONE_RANGE as TONE_RANGE, THREE_WAY_COLOR_REFERENCE_GRAY as GRAY,
        };
        for (parameter, label, color) in [
            (
                "black_balance",
                "黑平衡",
                Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 },
            ),
            (
                "gray_balance",
                "灰平衡",
                Color { r: GRAY, g: GRAY, b: GRAY, a: 1.0 },
            ),
            (
                "white_balance",
                "白平衡",
                Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 },
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                BALANCE,
                label,
                PropertyValue::Color(color),
                None,
                None,
                None,
            );
        }
        for (parameter, label, default, minimum, maximum, step) in [
            ("shadow_threshold", "阴影阈值", 64.0, 0.0, 255.0, 1.0),
            ("shadow_softness", "阴影柔和度", 10.0, 0.0, 255.0, 1.0),
            ("highlight_threshold", "高光阈值", 192.0, 0.0, 253.0, 1.0),
            ("highlight_softness", "高光柔和度", 10.0, 0.0, 255.0, 1.0),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                TONE_RANGE,
                label,
                PropertyValue::Float(default),
                Some(minimum),
                Some(maximum),
                Some(step),
            );
        }
        // The master wheel precedes the input/output levels in workbook
        // order; the three tonal wheel blocks follow them.
        for (parameter, label, default, minimum, maximum, step) in [
            ("master_hue_angle", "色相角度", 0.0, -180.0, 180.0, 0.1),
            (
                "master_balance_magnitude",
                "平衡数量级",
                0.0,
                0.0,
                100.0,
                0.1,
            ),
            ("master_balance_gain", "平衡增益", 50.0, 1.0, 100.0, 0.1),
            ("master_balance_angle", "平衡角度", 0.0, 0.0, 360.0, 0.1),
            ("master_saturation", "饱和度", 100.0, 0.0, 200.0, 0.1),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                MASTER,
                label,
                PropertyValue::Float(default),
                Some(minimum),
                Some(maximum),
                Some(step),
            );
        }
        // Input/output levels and their three picker rows interleave in
        // workbook order; the colors are independent Color properties.
        define_builtin_property(
            properties,
            effect_type,
            "input_black_level",
            LEVELS,
            "输入黑色阶",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(253.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "input_black_picker",
            LEVELS,
            "输入黑色拾色器",
            PropertyValue::Color(Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "input_gray_level",
            LEVELS,
            "输入灰色阶",
            PropertyValue::Float(1.0),
            Some(0.1),
            Some(9.97),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "input_gray_picker",
            LEVELS,
            "输入灰色拾色器",
            PropertyValue::Color(Color { r: GRAY, g: GRAY, b: GRAY, a: 1.0 }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "input_white_level",
            LEVELS,
            "输入白色阶",
            PropertyValue::Float(255.0),
            Some(2.0),
            Some(255.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "input_white_picker",
            LEVELS,
            "输入白色拾色器",
            PropertyValue::Color(Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "output_black_level",
            LEVELS,
            "输出黑色阶",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(253.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "output_white_level",
            LEVELS,
            "输出白色阶",
            PropertyValue::Float(255.0),
            Some(2.0),
            Some(255.0),
            Some(1.0),
        );
        for (prefix, group) in [
            ("shadow", SHADOWS),
            ("midtone", MIDTONES),
            ("highlight", HIGHLIGHTS),
        ] {
            for (suffix, label, default, minimum, maximum, step) in [
                ("hue_angle", "色相角度", 0.0, -180.0, 180.0, 0.1),
                ("balance_magnitude", "平衡数量级", 0.0, 0.0, 100.0, 0.1),
                ("balance_gain", "平衡增益", 50.0, 1.0, 100.0, 0.1),
                ("balance_angle", "平衡角度", 0.0, 0.0, 360.0, 0.1),
                ("saturation", "饱和度", 100.0, 0.0, 200.0, 0.1),
            ] {
                define_builtin_property(
                    properties,
                    effect_type,
                    &format!("{prefix}_{suffix}"),
                    group,
                    label,
                    PropertyValue::Float(default),
                    Some(minimum),
                    Some(maximum),
                    Some(step),
                );
            }
        }
        // Stage B secondary colour correction: twelve hue/saturation/
        // luminance range rows (all 0..100, step 0.1, unitless percentages
        // of a turn / of the normalized feature), then soften, edge
        // thinning and the three-option invert menu.
        for (parameter, label, default, minimum, maximum, step) in [
            ("hue_start_threshold", "色相·起始阈值", 0.0, 0.0, 100.0, 0.1),
            (
                "hue_start_softness",
                "色相·起始柔和度",
                0.0,
                0.0,
                100.0,
                0.1,
            ),
            ("hue_end_threshold", "色相·结尾阈值", 100.0, 0.0, 100.0, 0.1),
            ("hue_end_softness", "色相·结尾柔和度", 0.0, 0.0, 100.0, 0.1),
            (
                "saturation_start_threshold",
                "饱和度·起始阈值",
                0.0,
                0.0,
                100.0,
                0.1,
            ),
            (
                "saturation_start_softness",
                "饱和度·起始柔和度",
                0.0,
                0.0,
                100.0,
                0.1,
            ),
            (
                "saturation_end_threshold",
                "饱和度·结尾阈值",
                100.0,
                0.0,
                100.0,
                0.1,
            ),
            (
                "saturation_end_softness",
                "饱和度·结尾柔和度",
                0.0,
                0.0,
                100.0,
                0.1,
            ),
            (
                "luminance_start_threshold",
                "亮度·起始阈值",
                0.0,
                0.0,
                100.0,
                0.1,
            ),
            (
                "luminance_start_softness",
                "亮度·起始柔和度",
                0.0,
                0.0,
                100.0,
                0.1,
            ),
            (
                "luminance_end_threshold",
                "亮度·结尾阈值",
                100.0,
                0.0,
                100.0,
                0.1,
            ),
            (
                "luminance_end_softness",
                "亮度·结尾柔和度",
                0.0,
                0.0,
                100.0,
                0.1,
            ),
            ("soften", "柔化", 0.0, 0.0, 50.0, 1.0),
            ("edge_thinning", "薄化边缘", 0.0, -100.0, 100.0, 1.0),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                SECONDARY,
                label,
                PropertyValue::Float(default),
                Some(minimum),
                Some(maximum),
                Some(step),
            );
        }
        define_builtin_enum_property(
            properties,
            effect_type,
            "invert",
            SECONDARY,
            "反转",
            "none",
            vec![
                ParameterEnumOption::new("none", "无", "builtin.color_wheel.invert.none"),
                ParameterEnumOption::new(
                    "invert_limit_color",
                    "细化前反转选区",
                    "builtin.color_wheel.invert.invert_limit_color",
                ),
                ParameterEnumOption::new(
                    "invert_mask",
                    "细化后反转蒙版",
                    "builtin.color_wheel.invert.invert_mask",
                ),
            ],
        );
        define_builtin_property(
            properties,
            effect_type,
            "split_view",
            PREVIEW,
            "显示拆分视图",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "split_layout",
            PREVIEW,
            "拆分布局",
            "vertical",
            vec![
                ParameterEnumOption::new(
                    "vertical",
                    "左右（左侧调色）",
                    "builtin.color_wheel.split_layout.vertical",
                ),
                ParameterEnumOption::new(
                    "horizontal",
                    "上下（上侧调色）",
                    "builtin.color_wheel.split_layout.horizontal",
                ),
            ],
        );
        define_builtin_property(
            properties,
            effect_type,
            "split_percent",
            PREVIEW,
            "调色区域占比",
            PropertyValue::Float(50.),
            Some(0.),
            Some(100.),
            Some(0.1),
        );
        // A shot match writes these two controls. They remain editable and
        // feed both the secondary selection and the three-way correction.
        for (name, label, value, minimum, maximum) in [
            ("gain", "RGB 增益", glam::Vec3::ONE, 0., 4.),
            ("offset", "RGB 偏移", glam::Vec3::ZERO, -2., 2.),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                name,
                crate::three_way_color::THREE_WAY_COLOR_GROUP_INPUT,
                label,
                PropertyValue::Vec3(value),
                Some(minimum),
                Some(maximum),
                Some(0.001),
            );
        }
    },
    factory: Factory::Frame(|_| {
        Arc::new(move |effect, context, graph| {
            let (input, grade) = crate::three_way_color::compile_grade(
                effect,
                context.time,
                context.working_color_space,
                graph.auxiliary_preview_enabled(),
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            if !input.is_identity() {
                graph.append_unary(EffectRenderOp::Primaries { grade: input });
            }
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::ThreeWayColor { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static HDR_GRADING: Builtin = Builtin {
    define: |properties, effect_type| {
        for (parameter, label, value, minimum, maximum, step) in [
            ("global_exposure", "曝光", 0.0, -8.0, 8.0, 0.01),
            ("global_saturation", "饱和度", 1.0, 0.0, 4.0, 0.01),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "HDR · Global",
                label,
                PropertyValue::Float(value),
                Some(minimum),
                Some(maximum),
                Some(step),
            );
        }
        define_builtin_property(
            properties,
            effect_type,
            "global_balance",
            "HDR · Global",
            "色彩平衡",
            PropertyValue::Vec3(glam::Vec3::ZERO),
            Some(-1.0),
            Some(1.0),
            Some(0.001),
        );
        for zone in crate::HdrGradingZone::ALL {
            let prefix = zone.parameter_prefix();
            let group = format!("HDR · {}", hdr_zone_display_name(zone));
            for (suffix, label, value, minimum, maximum, step) in [
                (
                    "center",
                    "中心",
                    zone.default_center_stops(),
                    -16.0,
                    16.0,
                    0.1,
                ),
                ("width", "范围", zone.default_width_stops(), 0.25, 12.0, 0.1),
                ("exposure", "曝光", 0.0, -8.0, 8.0, 0.01),
                ("saturation", "饱和度", 1.0, 0.0, 4.0, 0.01),
            ] {
                define_builtin_property(
                    properties,
                    effect_type,
                    &format!("{prefix}_{suffix}"),
                    &group,
                    label,
                    PropertyValue::Float(value),
                    Some(minimum),
                    Some(maximum),
                    Some(step),
                );
            }
            define_builtin_property(
                properties,
                effect_type,
                &format!("{prefix}_balance"),
                &group,
                "色彩平衡",
                PropertyValue::Vec3(glam::Vec3::ZERO),
                Some(-1.0),
                Some(1.0),
                Some(0.001),
            );
        }
    },
    factory: Factory::Frame(|effect_type| {
        let global_exposure_id = builtin_parameter_id(effect_type, "global_exposure");
        let global_saturation_id = builtin_parameter_id(effect_type, "global_saturation");
        let global_balance_id = builtin_parameter_id(effect_type, "global_balance");
        let zone_ids = crate::HdrGradingZone::ALL.map(|zone| {
            let prefix = zone.parameter_prefix();
            [
                builtin_parameter_id(effect_type, &format!("{prefix}_center")),
                builtin_parameter_id(effect_type, &format!("{prefix}_width")),
                builtin_parameter_id(effect_type, &format!("{prefix}_exposure")),
                builtin_parameter_id(effect_type, &format!("{prefix}_saturation")),
                builtin_parameter_id(effect_type, &format!("{prefix}_balance")),
            ]
        });
        Arc::new(move |effect, context, graph| {
            let zones = std::array::from_fn(|index| {
                let zone = crate::HdrGradingZone::ALL[index];
                let ids = &zone_ids[index];
                crate::HdrZoneControl {
                    center_stops: effect.evaluate_f32_parameter(
                        &ids[0],
                        context.time,
                        zone.default_center_stops(),
                    ),
                    width_stops: effect.evaluate_f32_parameter(
                        &ids[1],
                        context.time,
                        zone.default_width_stops(),
                    ),
                    exposure_stops: effect.evaluate_f32_parameter(&ids[2], context.time, 0.0),
                    saturation: effect.evaluate_f32_parameter(&ids[3], context.time, 1.0),
                    balance: effect
                        .evaluate_vec3_parameter(&ids[4], context.time, glam::Vec3::ZERO)
                        .to_array(),
                }
            });
            let authoring = crate::HdrGradingAuthoring {
                global_exposure_stops: effect.evaluate_f32_parameter(
                    &global_exposure_id,
                    context.time,
                    0.0,
                ),
                global_saturation: effect.evaluate_f32_parameter(
                    &global_saturation_id,
                    context.time,
                    1.0,
                ),
                global_balance: effect
                    .evaluate_vec3_parameter(&global_balance_id, context.time, glam::Vec3::ZERO)
                    .to_array(),
                zones,
            };
            let grade = Arc::new(
                crate::PreparedHdrGrading::new(authoring, context.working_color_space).map_err(
                    |error| EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: error.to_string(),
                    },
                )?,
            );
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::HdrGrading { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static ASC_CDL: Builtin = Builtin {
    define: |properties, effect_type| {
        for (parameter, label, default, min, max) in [
            ("slope", "Slope", glam::Vec3::ONE, 0.0, 4.0),
            ("offset", "Offset", glam::Vec3::ZERO, -2.0, 2.0),
            ("power", "Power", glam::Vec3::ONE, 0.01, 4.0),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "ASC CDL",
                label,
                PropertyValue::Vec3(default),
                Some(min),
                Some(max),
                Some(0.001),
            );
        }
        define_builtin_property(
            properties,
            effect_type,
            "saturation",
            "ASC CDL",
            "Saturation",
            PropertyValue::Float(1.0),
            Some(0.0),
            Some(4.0),
            Some(0.01),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let slope_id = builtin_parameter_id(effect_type, "slope");
        let offset_id = builtin_parameter_id(effect_type, "offset");
        let power_id = builtin_parameter_id(effect_type, "power");
        let saturation_id = builtin_parameter_id(effect_type, "saturation");
        Arc::new(move |effect, context, graph| {
            let slope = effect
                .evaluate_vec3_parameter(&slope_id, context.time, glam::Vec3::ONE)
                .to_array();
            let offset = effect
                .evaluate_vec3_parameter(&offset_id, context.time, glam::Vec3::ZERO)
                .to_array();
            let power = effect
                .evaluate_vec3_parameter(&power_id, context.time, glam::Vec3::ONE)
                .to_array();
            let saturation = effect.evaluate_f32_parameter(&saturation_id, context.time, 1.0);
            let grade =
                crate::AscCdlGrade::new(slope, offset, power, saturation).map_err(|error| {
                    EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: error.to_string(),
                    }
                })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::AscCdl { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static CURVES: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_enum_property(
            properties,
            effect_type,
            "mode",
            "曲线",
            "Master 模式",
            "rgb",
            vec![
                ParameterEnumOption::new("rgb", "RGB", "mondrian.effect.curves.mode.rgb"),
                ParameterEnumOption::new("yrgb", "YRGB", "mondrian.effect.curves.mode.yrgb"),
            ],
        );
        for (parameter, label, neutral_delta) in [
            ("master", "Master", false),
            ("red", "Red", false),
            ("green", "Green", false),
            ("blue", "Blue", false),
            ("hue_vs_hue", "Hue vs Hue", true),
            ("hue_vs_saturation", "Hue vs Saturation", true),
            ("hue_vs_luma", "Hue vs Luma", true),
            ("luma_vs_saturation", "Luma vs Saturation", true),
            ("saturation_vs_saturation", "Saturation vs Saturation", true),
            ("saturation_vs_luma", "Saturation vs Luma", true),
        ] {
            define_builtin_curve_property(
                properties,
                effect_type,
                parameter,
                "曲线",
                label,
                if neutral_delta {
                    NormalizedCurve::flat(0.5).expect("valid neutral curve")
                } else {
                    NormalizedCurve::identity()
                },
            );
        }
    },
    factory: Factory::Frame(|effect_type| {
        let mode_id = builtin_parameter_id(effect_type, "mode");
        let ids = [
            "master",
            "red",
            "green",
            "blue",
            "hue_vs_hue",
            "hue_vs_saturation",
            "hue_vs_luma",
            "luma_vs_saturation",
            "saturation_vs_saturation",
            "saturation_vs_luma",
        ]
        .map(|parameter| builtin_parameter_id(effect_type, parameter));
        Arc::new(move |effect, context, graph| {
            let identity = NormalizedCurve::identity();
            let neutral = NormalizedCurve::flat(0.5).map_err(|error| {
                EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: error.to_string(),
                }
            })?;
            let values = std::array::from_fn::<_, 10, _>(|index| {
                effect.evaluate_curve_parameter(&ids[index], context.time).unwrap_or_else(|| {
                    if index < 4 {
                        identity.clone()
                    } else {
                        neutral.clone()
                    }
                })
            });
            let mode = match effect.evaluate_enum_parameter(&mode_id, context.time).as_deref() {
                Some("yrgb") => crate::ColorCurvesMode::YRgb,
                _ => crate::ColorCurvesMode::Rgb,
            };
            let curves = Arc::new(crate::PreparedColorCurves::new(
                crate::ColorCurvesAuthoring {
                    mode,
                    master: &values[0],
                    red: &values[1],
                    green: &values[2],
                    blue: &values[3],
                    hue_vs_hue: &values[4],
                    hue_vs_saturation: &values[5],
                    hue_vs_luma: &values[6],
                    luma_vs_saturation: &values[7],
                    saturation_vs_saturation: &values[8],
                    saturation_vs_luma: &values[9],
                },
                context.working_color_space,
            ));
            if !curves.is_identity() {
                graph.append_unary(EffectRenderOp::ColorCurves { curves });
            }
            Ok(())
        })
    }),
};

pub(super) static LEVELS: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_enum_property(
            properties,
            effect_type,
            "channel",
            "色阶",
            "通道",
            "rgb",
            vec![
                ParameterEnumOption::new("rgb", "RGB", "mondrian.effect.levels.channel.rgb"),
                ParameterEnumOption::new("red", "红色", "mondrian.effect.levels.channel.red"),
                ParameterEnumOption::new("green", "绿色", "mondrian.effect.levels.channel.green"),
                ParameterEnumOption::new("blue", "蓝色", "mondrian.effect.levels.channel.blue"),
                ParameterEnumOption::new("alpha", "Alpha", "mondrian.effect.levels.channel.alpha"),
            ],
        );
        for (parameter, name, value) in [
            ("input_black", "输入黑色", 0.0),
            ("input_white", "输入白色", 1.0),
            ("output_black", "输出黑色", 0.0),
            ("output_white", "输出白色", 1.0),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "色阶",
                name,
                PropertyValue::Float(value),
                Some(crate::LEVELS_MIN_LEVEL as f64),
                Some(crate::LEVELS_MAX_LEVEL as f64),
                Some(0.01),
            );
        }
        define_builtin_property(
            properties,
            effect_type,
            "gamma",
            "色阶",
            "灰度系数",
            PropertyValue::Float(1.0),
            Some(crate::LEVELS_MIN_GAMMA as f64),
            Some(crate::LEVELS_MAX_GAMMA as f64),
            Some(0.01),
        );
        for (parameter, name) in [
            ("clip_output_black", "剪切以输出黑色"),
            ("clip_output_white", "剪切以输出白色"),
        ] {
            define_builtin_enum_property(
                properties,
                effect_type,
                parameter,
                "色阶",
                name,
                "off",
                vec![
                    ParameterEnumOption::new(
                        "off",
                        "关闭",
                        format!("mondrian.effect.levels.{parameter}.off"),
                    ),
                    ParameterEnumOption::new(
                        "clamp_output",
                        "限制到输出范围",
                        format!("mondrian.effect.levels.{parameter}.clamp_output"),
                    ),
                    ParameterEnumOption::new(
                        "clamp_display",
                        "限制到显示范围",
                        format!("mondrian.effect.levels.{parameter}.clamp_display"),
                    ),
                ],
            );
        }
    },
    factory: Factory::Frame(|effect_type| {
        let channel_id = builtin_parameter_id(effect_type, "channel");
        let input_black_id = builtin_parameter_id(effect_type, "input_black");
        let input_white_id = builtin_parameter_id(effect_type, "input_white");
        let gamma_id = builtin_parameter_id(effect_type, "gamma");
        let output_black_id = builtin_parameter_id(effect_type, "output_black");
        let output_white_id = builtin_parameter_id(effect_type, "output_white");
        let clip_output_black_id = builtin_parameter_id(effect_type, "clip_output_black");
        let clip_output_white_id = builtin_parameter_id(effect_type, "clip_output_white");
        Arc::new(move |effect, context, graph| {
            let channel =
                match effect.evaluate_parameter(&channel_id, context.time) {
                    Some(PropertyValue::Enum(key)) => crate::LevelsChannel::from_key(&key)
                        .ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: format!("levels channel {key} is not a declared option"),
                        })?,
                    Some(_) => {
                        return Err(EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: "levels channel must be an option".to_string(),
                        })
                    }
                    None => crate::LevelsChannel::Rgb,
                };
            let clip_output_black =
                match effect.evaluate_parameter(&clip_output_black_id, context.time) {
                    Some(PropertyValue::Enum(key)) => crate::LevelsClip::from_key(&key)
                        .ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: format!(
                                "levels clip output black {key} is not a declared option"
                            ),
                        })?,
                    Some(_) => {
                        return Err(EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: "levels clip output black must be an option".to_string(),
                        })
                    }
                    None => crate::LevelsClip::Off,
                };
            let clip_output_white =
                match effect.evaluate_parameter(&clip_output_white_id, context.time) {
                    Some(PropertyValue::Enum(key)) => crate::LevelsClip::from_key(&key)
                        .ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: format!(
                                "levels clip output white {key} is not a declared option"
                            ),
                        })?,
                    Some(_) => {
                        return Err(EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: "levels clip output white must be an option".to_string(),
                        })
                    }
                    None => crate::LevelsClip::Off,
                };
            let grade = crate::LevelsGrade::new(
                effect.evaluate_f32_parameter(&input_black_id, context.time, 0.0),
                effect.evaluate_f32_parameter(&input_white_id, context.time, 1.0),
                effect.evaluate_f32_parameter(&gamma_id, context.time, 1.0),
                effect.evaluate_f32_parameter(&output_black_id, context.time, 0.0),
                effect.evaluate_f32_parameter(&output_white_id, context.time, 1.0),
                channel,
                clip_output_black,
                clip_output_white,
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Levels { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static AUTO_CORRECT: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "temporal_smoothing",
            "自动校正",
            "时域平滑（秒）",
            PropertyValue::Float(crate::AUTO_CORRECT_DEFAULT_TEMPORAL_SMOOTHING),
            Some(crate::AUTO_CORRECT_MIN_TEMPORAL_SMOOTHING as f64),
            Some(crate::AUTO_CORRECT_MAX_TEMPORAL_SMOOTHING as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "scene_detection",
            "自动校正",
            "场景切换阈值",
            PropertyValue::Float(crate::AUTO_CORRECT_DEFAULT_SCENE_DETECTION),
            Some(crate::AUTO_CORRECT_MIN_SCENE_DETECTION as f64),
            Some(crate::AUTO_CORRECT_MAX_SCENE_DETECTION as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "trim_black",
            "自动校正",
            "修剪黑色",
            PropertyValue::Float(crate::AUTO_CORRECT_DEFAULT_TRIM_BLACK),
            Some(crate::AUTO_CORRECT_MIN_TRIM_BLACK as f64),
            Some(crate::AUTO_CORRECT_MAX_TRIM_BLACK as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "trim_white",
            "自动校正",
            "修剪白色",
            PropertyValue::Float(crate::AUTO_CORRECT_DEFAULT_TRIM_WHITE),
            Some(crate::AUTO_CORRECT_MIN_TRIM_WHITE as f64),
            Some(crate::AUTO_CORRECT_MAX_TRIM_WHITE as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "neutral_midtones",
            "自动校正",
            "对齐中性中间调",
            PropertyValue::Float(crate::AUTO_CORRECT_DEFAULT_NEUTRAL_MIDTONES),
            Some(crate::AUTO_CORRECT_MIN_NEUTRAL_MIDTONES as f64),
            Some(crate::AUTO_CORRECT_MAX_NEUTRAL_MIDTONES as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "blend_with_original",
            "自动校正",
            "与原始图像混合",
            PropertyValue::Float(crate::AUTO_CORRECT_DEFAULT_BLEND_WITH_ORIGINAL),
            Some(crate::AUTO_CORRECT_MIN_BLEND_WITH_ORIGINAL as f64),
            Some(crate::AUTO_CORRECT_MAX_BLEND_WITH_ORIGINAL as f64),
            Some(0.1),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let temporal_smoothing_id = builtin_parameter_id(effect_type, "temporal_smoothing");
        let scene_detection_id = builtin_parameter_id(effect_type, "scene_detection");
        let trim_black_id = builtin_parameter_id(effect_type, "trim_black");
        let trim_white_id = builtin_parameter_id(effect_type, "trim_white");
        let neutral_midtones_id = builtin_parameter_id(effect_type, "neutral_midtones");
        let blend_with_original_id = builtin_parameter_id(effect_type, "blend_with_original");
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
                    Some(_) => Err(invalid(format!("auto correct {name} must be a number"))),
                    None => Ok(fallback),
                }
            };
            let grade = crate::AutoCorrectGrade::new(
                number(
                    &temporal_smoothing_id,
                    "temporal_smoothing",
                    crate::AUTO_CORRECT_DEFAULT_TEMPORAL_SMOOTHING,
                )?,
                number(
                    &scene_detection_id,
                    "scene_detection",
                    crate::AUTO_CORRECT_DEFAULT_SCENE_DETECTION,
                )?,
                number(
                    &trim_black_id,
                    "trim_black",
                    crate::AUTO_CORRECT_DEFAULT_TRIM_BLACK,
                )?,
                number(
                    &trim_white_id,
                    "trim_white",
                    crate::AUTO_CORRECT_DEFAULT_TRIM_WHITE,
                )?,
                number(
                    &neutral_midtones_id,
                    "neutral_midtones",
                    crate::AUTO_CORRECT_DEFAULT_NEUTRAL_MIDTONES,
                )?,
                number(
                    &blend_with_original_id,
                    "blend_with_original",
                    crate::AUTO_CORRECT_DEFAULT_BLEND_WITH_ORIGINAL,
                )?,
            )
            .map_err(|error| invalid(error.to_string()))?;
            let smoothing_animated =
                crate::auto_correct::parameter_is_animated(effect, &temporal_smoothing_id);
            let blend_animated =
                crate::auto_correct::parameter_is_animated(effect, &blend_with_original_id);
            let identity_forever = !blend_animated
                && grade.blend_with_original() == crate::AUTO_CORRECT_MAX_BLEND_WITH_ORIGINAL;
            let temporal_capable = !identity_forever
                && (smoothing_animated || grade.temporal_smoothing_seconds() > 0.0);
            if temporal_capable {
                // The declared temporal contract always owns a node, even
                // at an instant where smoothing resolves to zero, the
                // window collapses to the current frame, or an animated
                // blend currently happens to be 100.
                let frame = context.frame_context.ok_or_else(|| {
                    invalid(
                        "auto correct temporal smoothing requires the sequence frame grid"
                            .to_owned(),
                    )
                })?;
                let plan = crate::plan_auto_correct_temporal(
                    frame,
                    context.time,
                    grade.temporal_smoothing_seconds(),
                )
                .map_err(|error| invalid(error.to_string()))?;
                graph.append_unary(EffectRenderOp::AutoCorrectTemporal { grade, plan });
            } else if !grade.is_identity() {
                // Zero-smoothing static grades, including scene-only state
                // (inert without a history), stay on the existing op.
                graph.append_unary(EffectRenderOp::AutoCorrect { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static INTEGRATED_COLOR: Builtin = Builtin {
    define: |properties, effect_type| {
        const GROUP: &str = crate::integrated_color::INTEGRATED_COLOR_GROUP_BASIC;
        define_builtin_property(
            properties,
            effect_type,
            "basic_enabled",
            GROUP,
            "启用基本校正",
            PropertyValue::Bool(true),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "input_lut",
            GROUP,
            "输入 LUT",
            PropertyValue::Resource(ParameterResourceReference::Unbound),
            None,
            None,
            None,
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "input_lut_space",
            GROUP,
            "输入 LUT 处理空间",
            "scene_linear",
            lut_processing_space_options(),
        );
        let defaults = crate::IntegratedColorParameters::documented_defaults();
        define_builtin_property(
            properties,
            effect_type,
            "high_dynamic_range",
            GROUP,
            "高动态范围",
            PropertyValue::Bool(defaults.high_dynamic_range),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "basic_hdr_white",
            GROUP,
            "基本校正·HDR 白色",
            PropertyValue::Float(defaults.basic_hdr_white),
            Some(f64::from(
                crate::integrated_color::INTEGRATED_COLOR_MIN_HDR_WHITE,
            )),
            Some(f64::from(
                crate::integrated_color::INTEGRATED_COLOR_MAX_HDR_WHITE,
            )),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "white_balance",
            GROUP,
            "白平衡",
            PropertyValue::Color(Color {
                r: defaults.white_balance[0],
                g: defaults.white_balance[1],
                b: defaults.white_balance[2],
                a: defaults.white_balance[3],
            }),
            None,
            None,
            None,
        );
        for (parameter, label, default, minimum, maximum, step) in [
            (
                "temperature",
                "颜色·色温",
                defaults.temperature,
                crate::integrated_color::INTEGRATED_COLOR_MIN_TEMPERATURE,
                crate::integrated_color::INTEGRATED_COLOR_MAX_TEMPERATURE,
                0.1,
            ),
            (
                "tint",
                "颜色·色调",
                defaults.tint,
                crate::integrated_color::INTEGRATED_COLOR_MIN_TEMPERATURE,
                crate::integrated_color::INTEGRATED_COLOR_MAX_TEMPERATURE,
                0.1,
            ),
            (
                "basic_saturation",
                "颜色·饱和度",
                defaults.basic_saturation,
                crate::integrated_color::INTEGRATED_COLOR_MIN_SATURATION,
                crate::integrated_color::INTEGRATED_COLOR_MAX_SATURATION,
                0.1,
            ),
            (
                "exposure",
                "曝光度",
                defaults.exposure,
                crate::integrated_color::INTEGRATED_COLOR_MIN_EXPOSURE,
                crate::integrated_color::INTEGRATED_COLOR_MAX_EXPOSURE,
                0.01,
            ),
            (
                "contrast",
                "亮度·对比度",
                defaults.contrast,
                crate::integrated_color::INTEGRATED_COLOR_MIN_TONE,
                crate::integrated_color::INTEGRATED_COLOR_MAX_TONE,
                0.1,
            ),
            (
                "highlights",
                "高光",
                defaults.highlights,
                crate::integrated_color::INTEGRATED_COLOR_MIN_TONE,
                crate::integrated_color::INTEGRATED_COLOR_MAX_TONE,
                0.1,
            ),
            (
                "shadows",
                "阴影",
                defaults.shadows,
                crate::integrated_color::INTEGRATED_COLOR_MIN_TONE,
                crate::integrated_color::INTEGRATED_COLOR_MAX_TONE,
                0.1,
            ),
            (
                "whites",
                "白色",
                defaults.whites,
                crate::integrated_color::INTEGRATED_COLOR_MIN_TONE,
                crate::integrated_color::INTEGRATED_COLOR_MAX_TONE,
                0.1,
            ),
            (
                "blacks",
                "黑色",
                defaults.blacks,
                crate::integrated_color::INTEGRATED_COLOR_MIN_TONE,
                crate::integrated_color::INTEGRATED_COLOR_MAX_TONE,
                0.1,
            ),
            (
                "hdr_specular",
                "HDR 高光",
                defaults.hdr_specular,
                crate::integrated_color::INTEGRATED_COLOR_MIN_TONE,
                crate::integrated_color::INTEGRATED_COLOR_MAX_TONE,
                0.1,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                GROUP,
                label,
                PropertyValue::Float(default),
                Some(f64::from(minimum)),
                Some(f64::from(maximum)),
                Some(step),
            );
        }
        define_builtin_property(
            properties,
            effect_type,
            "auto_balance",
            GROUP,
            "自动色阶",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "auto_balance_strength",
            GROUP,
            "自动色阶强度",
            PropertyValue::Float(50.0),
            Some(0.0),
            Some(100.0),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "face_detection",
            GROUP,
            "人脸优先测光",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "face_model",
            GROUP,
            "人脸检测模型",
            crate::face_detection::FaceModel::YuNet2023.key(),
            crate::face_detection::FaceModel::ALL
                .into_iter()
                .map(|model| {
                    ParameterEnumOption::new(
                        model.key(),
                        model.label(),
                        format!("builtin.integrated_color.face_model.{}", model.key()),
                    )
                })
                .collect(),
        );
        const CREATIVE_GROUP: &str = crate::integrated_color::INTEGRATED_COLOR_GROUP_CREATIVE;
        define_builtin_property(
            properties,
            effect_type,
            "creative_enabled",
            CREATIVE_GROUP,
            "启用创意调色",
            PropertyValue::Bool(true),
            None,
            None,
            None,
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "look",
            CREATIVE_GROUP,
            "Look",
            "none",
            vec![
                ParameterEnumOption::new("none", "无", "builtin.integrated_color.look.none"),
                ParameterEnumOption::new(
                    "warm_film",
                    "暖调胶片",
                    "builtin.integrated_color.look.warm_film",
                ),
                ParameterEnumOption::new(
                    "cool_film",
                    "冷调胶片",
                    "builtin.integrated_color.look.cool_film",
                ),
                ParameterEnumOption::new(
                    "faded_matte",
                    "褪色哑光",
                    "builtin.integrated_color.look.faded_matte",
                ),
                ParameterEnumOption::new(
                    "high_contrast",
                    "高对比",
                    "builtin.integrated_color.look.high_contrast",
                ),
                ParameterEnumOption::new(
                    "bleach_bypass",
                    "漂白旁路",
                    "builtin.integrated_color.look.bleach_bypass",
                ),
                ParameterEnumOption::new(
                    "monochrome",
                    "单色",
                    "builtin.integrated_color.look.monochrome",
                ),
                ParameterEnumOption::new(
                    "teal_orange",
                    "青橙",
                    "builtin.integrated_color.look.teal_orange",
                ),
            ],
        );
        for (parameter, label, default, minimum, maximum, step) in [
            (
                "look_intensity",
                "创意·强度",
                defaults.look_intensity,
                crate::integrated_color::INTEGRATED_COLOR_MIN_LOOK_INTENSITY,
                crate::integrated_color::INTEGRATED_COLOR_MAX_LOOK_INTENSITY,
                0.1,
            ),
            (
                "faded_film",
                "淡化胶片",
                defaults.faded_film,
                crate::integrated_color::INTEGRATED_COLOR_MIN_FADED_FILM,
                crate::integrated_color::INTEGRATED_COLOR_MAX_FADED_FILM,
                0.1,
            ),
            (
                "creative_sharpen",
                "调整·锐化",
                defaults.creative_sharpen,
                crate::integrated_color::INTEGRATED_COLOR_MIN_CREATIVE_SHARPEN,
                crate::integrated_color::INTEGRATED_COLOR_MAX_CREATIVE_SHARPEN,
                0.1,
            ),
            (
                "vibrance",
                "自然饱和度",
                defaults.vibrance,
                crate::integrated_color::INTEGRATED_COLOR_MIN_VIBRANCE,
                crate::integrated_color::INTEGRATED_COLOR_MAX_VIBRANCE,
                0.1,
            ),
            (
                "creative_saturation",
                "调整·饱和度",
                defaults.creative_saturation,
                crate::integrated_color::INTEGRATED_COLOR_MIN_CREATIVE_SATURATION,
                crate::integrated_color::INTEGRATED_COLOR_MAX_CREATIVE_SATURATION,
                0.1,
            ),
            (
                "tint_balance",
                "色调平衡",
                defaults.tint_balance,
                crate::integrated_color::INTEGRATED_COLOR_MIN_TINT_BALANCE,
                crate::integrated_color::INTEGRATED_COLOR_MAX_TINT_BALANCE,
                0.1,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                CREATIVE_GROUP,
                label,
                PropertyValue::Float(default),
                Some(f64::from(minimum)),
                Some(f64::from(maximum)),
                Some(step),
            );
        }
        define_builtin_property(
            properties,
            effect_type,
            "curves_enabled",
            "曲线",
            "启用曲线",
            PropertyValue::Bool(true),
            None,
            None,
            None,
        );
        for (key, label) in [
            ("hue_vs_saturation", "色相对饱和度"),
            ("hue_vs_hue", "色相对色相"),
            ("hue_vs_luma", "色相对亮度"),
            ("luma_vs_saturation", "亮度对饱和度"),
            ("saturation_vs_saturation", "饱和度对饱和度"),
        ] {
            define_builtin_curve_property(
                properties,
                effect_type,
                key,
                "曲线",
                label,
                NormalizedCurve::flat(0.5).expect("neutral secondary curve"),
            );
        }
        const WHEELS: &str = crate::integrated_color::INTEGRATED_COLOR_GROUP_WHEELS;
        define_builtin_property(
            properties,
            effect_type,
            "wheels_enabled",
            WHEELS,
            "启用 HDR 色轮",
            PropertyValue::Bool(true),
            None,
            None,
            None,
        );
        for (key, label, maximum) in [
            (
                "wheels_hdr_white",
                "色轮·HDR 白色",
                crate::integrated_color::INTEGRATED_COLOR_MAX_HDR_WHITE,
            ),
            (
                "hdr_range",
                "白场以上过渡范围",
                crate::integrated_color::wheels::MAX_RANGE_NITS,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                key,
                WHEELS,
                label,
                PropertyValue::Float(crate::integrated_color::INTEGRATED_COLOR_DEFAULT_HDR_WHITE),
                Some(f64::from(
                    crate::integrated_color::INTEGRATED_COLOR_MIN_HDR_WHITE,
                )),
                Some(f64::from(maximum)),
                Some(1.0),
            );
        }
        let limit = f64::from(crate::integrated_color::wheels::MAX_WHEEL_EV);
        for ((wheel, exposure), (color_label, exposure_label)) in
            crate::integrated_color::wheels::WHEEL_KEYS.into_iter().zip([
                ("阴影色轮", "阴影曝光"),
                ("中间调色轮", "中间调曝光"),
                ("高光色轮", "高光曝光"),
                ("镜面高光色轮", "镜面高光曝光"),
            ])
        {
            define_builtin_property(
                properties,
                effect_type,
                wheel,
                WHEELS,
                color_label,
                PropertyValue::Color(Color::WHITE),
                None,
                None,
                None,
            );
            define_builtin_property(
                properties,
                effect_type,
                exposure,
                WHEELS,
                exposure_label,
                PropertyValue::Float(0.),
                Some(-limit),
                Some(limit),
                Some(0.01),
            );
        }
        const HSL_GROUP: &str = crate::integrated_color::INTEGRATED_COLOR_GROUP_HSL;
        define_builtin_property(
            properties,
            effect_type,
            "hsl_enabled",
            HSL_GROUP,
            "启用 HSL 辅助",
            PropertyValue::Bool(true),
            None,
            None,
            None,
        );
        for (parameter, label, default) in [
            ("hsl_set_color", "设置颜色", defaults.hsl_set_color),
            ("hsl_add_color", "添加颜色", defaults.hsl_add_color),
            ("hsl_remove_color", "移除颜色", defaults.hsl_remove_color),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                HSL_GROUP,
                label,
                PropertyValue::Color(Color {
                    r: default[0],
                    g: default[1],
                    b: default[2],
                    a: default[3],
                }),
                None,
                None,
                None,
            );
        }
        for (parameter, label, default) in [
            ("hsl_show_mask", "显示蒙版", defaults.hsl_show_mask),
            ("hsl_invert_mask", "反转蒙版", defaults.hsl_invert_mask),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                HSL_GROUP,
                label,
                PropertyValue::Bool(default),
                None,
                None,
                None,
            );
        }
        for (parameter, label, default, minimum, maximum, step) in [
            (
                "hsl_denoise",
                "蒙版降噪",
                defaults.hsl_denoise,
                crate::integrated_color::INTEGRATED_COLOR_MIN_HSL_DENOISE,
                crate::integrated_color::INTEGRATED_COLOR_MAX_HSL_DENOISE,
                0.1,
            ),
            (
                "hsl_blur",
                "蒙版模糊",
                defaults.hsl_blur,
                crate::integrated_color::INTEGRATED_COLOR_MIN_HSL_BLUR,
                crate::integrated_color::INTEGRATED_COLOR_MAX_HSL_BLUR,
                0.1,
            ),
            (
                "hsl_correction_temperature",
                "更正·色温",
                defaults.hsl_correction_temperature,
                crate::integrated_color::INTEGRATED_COLOR_MIN_TEMPERATURE,
                crate::integrated_color::INTEGRATED_COLOR_MAX_TEMPERATURE,
                0.1,
            ),
            (
                "hsl_correction_tint",
                "更正·色调",
                defaults.hsl_correction_tint,
                crate::integrated_color::INTEGRATED_COLOR_MIN_TEMPERATURE,
                crate::integrated_color::INTEGRATED_COLOR_MAX_TEMPERATURE,
                0.1,
            ),
            (
                "hsl_correction_contrast",
                "更正·对比度",
                defaults.hsl_correction_contrast,
                crate::integrated_color::INTEGRATED_COLOR_MIN_TONE,
                crate::integrated_color::INTEGRATED_COLOR_MAX_TONE,
                0.1,
            ),
            (
                "hsl_correction_sharpen",
                "更正·锐化",
                defaults.hsl_correction_sharpen,
                crate::integrated_color::INTEGRATED_COLOR_MIN_CREATIVE_SHARPEN,
                crate::integrated_color::INTEGRATED_COLOR_MAX_CREATIVE_SHARPEN,
                0.1,
            ),
            (
                "hsl_correction_saturation",
                "更正·饱和度",
                defaults.hsl_correction_saturation,
                crate::integrated_color::INTEGRATED_COLOR_MIN_SATURATION,
                crate::integrated_color::INTEGRATED_COLOR_MAX_SATURATION,
                0.1,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                HSL_GROUP,
                label,
                PropertyValue::Float(default),
                Some(f64::from(minimum)),
                Some(f64::from(maximum)),
                Some(step),
            );
        }
        const VIGNETTE_GROUP: &str = crate::integrated_color::INTEGRATED_COLOR_GROUP_VIGNETTE;
        define_builtin_property(
            properties,
            effect_type,
            "vignette_enabled",
            VIGNETTE_GROUP,
            "启用晕影",
            PropertyValue::Bool(true),
            None,
            None,
            None,
        );
        for (parameter, label, default, minimum, maximum, step) in [
            (
                "vignette_amount",
                "数量",
                defaults.vignette_amount,
                crate::integrated_color::INTEGRATED_COLOR_MIN_VIGNETTE_AMOUNT,
                crate::integrated_color::INTEGRATED_COLOR_MAX_VIGNETTE_AMOUNT,
                0.01,
            ),
            (
                "vignette_midpoint",
                "中点",
                defaults.vignette_midpoint,
                crate::integrated_color::INTEGRATED_COLOR_MIN_VIGNETTE_MIDPOINT,
                crate::integrated_color::INTEGRATED_COLOR_MAX_VIGNETTE_MIDPOINT,
                0.1,
            ),
            (
                "vignette_roundness",
                "圆度",
                defaults.vignette_roundness,
                crate::integrated_color::INTEGRATED_COLOR_MIN_VIGNETTE_ROUNDNESS,
                crate::integrated_color::INTEGRATED_COLOR_MAX_VIGNETTE_ROUNDNESS,
                0.1,
            ),
            (
                "vignette_feather",
                "羽化",
                defaults.vignette_feather,
                crate::integrated_color::INTEGRATED_COLOR_MIN_VIGNETTE_FEATHER,
                crate::integrated_color::INTEGRATED_COLOR_MAX_VIGNETTE_FEATHER,
                0.1,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                VIGNETTE_GROUP,
                label,
                PropertyValue::Float(default),
                Some(f64::from(minimum)),
                Some(f64::from(maximum)),
                Some(step),
            );
        }
    },
    factory: Factory::Prepared(|kind| {
        let path_id = builtin_parameter_id(kind, "input_lut");
        let space_id = builtin_parameter_id(kind, "input_lut_space");
        let basic_id = builtin_parameter_id(kind, "basic_enabled");
        let balance_id = builtin_parameter_id(kind, "auto_balance");
        let strength_id = builtin_parameter_id(kind, "auto_balance_strength");
        let detect_id = builtin_parameter_id(kind, "face_detection");
        let model_id = builtin_parameter_id(kind, "face_model");
        Arc::new(move |effect, _, resources| {
            let toggle = |id: &mondrian_core::ParameterId| match effect
                .evaluate_parameter(id, TimelineTime::ZERO)
            {
                Some(PropertyValue::Bool(active)) => Ok(active),
                _ => Err(EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: format!("expected static switch {}", id.as_str()),
                }),
            };
            let basic = toggle(&basic_id)?;
            let balance = toggle(&balance_id)? && basic;
            let detect = toggle(&detect_id)?;
            let model = match effect.evaluate_parameter(&model_id, TimelineTime::ZERO) {
                Some(PropertyValue::Enum(key)) => crate::face_detection::FaceModel::from_key(&key),
                _ => None,
            }
            .ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: "expected a supported face_model".into(),
            })?;
            let cube = match effect.evaluate_resource_parameter(&path_id, TimelineTime::ZERO) {
                Some(ParameterResourceReference::Unbound) => None,
                _ if !basic => None,
                _ => Some(FrozenCube::prepare(effect, resources, &space_id, &path_id)?),
            };
            let input = cube.clone();
            let strength_id = strength_id.clone();
            let evaluator: EffectGraphBuilder = Arc::new(move |effect, context, graph| {
                if let Some(cube) = &input {
                    cube.append(graph, 1.0, crate::Lut3DOptions::default());
                }
                // Measure after input normalization and before manual controls.
                // AutoCorrect owns histogram bounds, scratch and transparent samples.
                if balance {
                    let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason,
                    };
                    let Some(PropertyValue::Float(strength)) =
                        effect.evaluate_parameter(&strength_id, context.time)
                    else {
                        return Err(invalid("expected auto_balance_strength percentage".into()));
                    };
                    let grade = crate::AutoCorrectGrade::with_strength_percent(strength)
                        .map_err(|error| invalid(error.to_string()))?;
                    if !grade.is_identity() {
                        let grade = if detect {
                            grade.with_face_metering(crate::face_detection::FaceProfile::new(
                                model,
                                context.working_color_space,
                            ))
                        } else {
                            grade
                        };
                        graph.append_unary(EffectRenderOp::AutoCorrect { grade });
                    }
                }
                let stages = crate::integrated_color::integrated_stages(
                    effect,
                    context.time,
                    context.working_color_space,
                )
                .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: error.to_string(),
                })?;
                if let Some(grade) = stages.before {
                    graph.append_unary(EffectRenderOp::IntegratedColor { grade });
                }
                if let Some(curves) = stages.curves {
                    graph.append_unary(EffectRenderOp::ColorCurves { curves: Arc::new(curves) });
                }
                if let Some(grade) = stages.wheels {
                    graph.append_unary(EffectRenderOp::HdrGrading { grade: Arc::new(grade) });
                }
                if let Some(grade) = stages.after {
                    graph.append_unary(EffectRenderOp::IntegratedColor { grade });
                }
                Ok(())
            });
            Ok(match cube {
                Some(cube) => cube.bind(evaluator),
                None => PreparedEffectEvaluator::new(evaluator),
            })
        })
    }),
};
