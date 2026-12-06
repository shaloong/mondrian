use std::sync::Arc;

use mondrian_core::automation::{ParameterEnumOption, PropertyBag, PropertyValue};

use super::{
    builtin_parameter_id, define_builtin_enum_property, define_builtin_property,
    EffectGraphBuildError, EffectGraphBuilder,
};
use crate::dead_pixel_fixer::{DeadPixelGrade, RepairPatches, DEFAULT_TOLERANCE};
use crate::{EffectRenderOp, EffectType};

const GROUP: &str = "坏点修复";

pub(super) fn define_properties(properties: &mut PropertyBag, kind: &EffectType) {
    define_builtin_property(
        properties,
        kind,
        "automatic",
        GROUP,
        "自动检测",
        PropertyValue::Bool(true),
        None,
        None,
        None,
    );
    for (key, label, default, min, max, step) in [
        ("tolerance", "检测容差", DEFAULT_TOLERANCE, 0.0, 1.0, 0.001),
        ("patch_size", "新补丁大小", 10.0, 1.0, 500.0, 0.5),
        ("patch_feather", "补丁柔边", 0.0, 0.0, 100.0, 0.5),
    ] {
        define_builtin_property(
            properties,
            kind,
            key,
            GROUP,
            label,
            PropertyValue::Float(default),
            Some(min),
            Some(max),
            Some(step),
        );
    }
    for (key, label, options) in [
        (
            "patch_shape",
            "绘制模式",
            [("ellipse", "椭圆"), ("rectangle", "矩形")],
        ),
        (
            "patch_fill",
            "填充方式",
            [("grid", "邻域网格"), ("clone", "克隆")],
        ),
        (
            "output",
            "输出模式",
            [("final", "成片"), ("mask", "修复范围")],
        ),
    ] {
        define_builtin_enum_property(
            properties,
            kind,
            key,
            GROUP,
            label,
            options[0].0,
            options
                .into_iter()
                .map(|(option, text)| {
                    ParameterEnumOption::new(
                        option,
                        text,
                        format!("mondrian.effect.dead_pixel_fixer.{key}.{option}"),
                    )
                })
                .collect(),
        );
    }
    define_builtin_property(
        properties,
        kind,
        "show_patches",
        GROUP,
        "显示补丁",
        PropertyValue::Bool(true),
        None,
        None,
        None,
    );
    define_builtin_enum_property(
        properties,
        kind,
        "patch_action",
        GROUP,
        "Viewer 补丁操作",
        "add",
        [
            ("add", "添加"),
            ("move", "移动"),
            ("update", "应用设置"),
            ("toggle", "启用或禁用"),
            ("delete", "删除"),
        ]
        .into_iter()
        .map(|(option, label)| {
            ParameterEnumOption::new(
                option,
                label,
                format!("mondrian.effect.dead_pixel_fixer.patch_action.{option}"),
            )
        })
        .collect(),
    );
}

pub(super) fn graph_builder(kind: &EffectType) -> EffectGraphBuilder {
    let [automatic, tolerance, output] =
        ["automatic", "tolerance", "output"].map(|key| builtin_parameter_id(kind, key));
    Arc::new(move |effect, context, graph| {
        let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            reason,
        };
        let time = context.time;
        let automatic = match effect.evaluate_parameter(&automatic, time) {
            Some(PropertyValue::Bool(value)) => value,
            _ => {
                return Err(invalid(
                    "invalid dead pixel automatic detection toggle".into(),
                ))
            }
        };
        let tolerance = effect.evaluate_f32_parameter(&tolerance, time, DEFAULT_TOLERANCE);
        let mask = effect.evaluate_enum_parameter(&output, time).as_deref() == Some("mask");
        let patches = RepairPatches::from_params(&effect.params)
            .map_err(|error| invalid(error.to_string()))?;
        let grade = DeadPixelGrade::new(automatic, tolerance, mask, &patches)
            .map_err(|error| invalid(error.to_string()))?;
        if !grade.is_identity() {
            graph.append_unary(EffectRenderOp::DeadPixelFixer { grade: Arc::new(grade) });
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
        EffectColorDomain, EffectExecutionSession, EffectFloatFrameView, EffectFrameExtent,
        EffectGpuSpatialPass, EffectGpuStage, EffectImageScaleRequirement, EffectProcessorControl,
        EffectValueFormat, EffectWorkingPrecision,
    };
    use mondrian_core::{ColorFrameAlpha, ImageSampling, TimelineTime, WorkingColorSpace};

    #[test]
    fn graph_requests_native_pixels_and_lowers_the_automatic_repair_to_one_pass() {
        let kind = EffectType::DeadPixelFixer;
        let mut effect = instantiate_effect_node(kind.clone()).unwrap();
        assert_eq!(effect.properties.iter().count(), 9);
        let compile = |effect| {
            compile_clip_effect_graph(
                &[effect],
                &[],
                TimelineTime::ZERO,
                WorkingColorSpace::LinearRec709,
            )
            .unwrap()
        };
        let graph = compile(effect.clone());
        assert_eq!(
            graph.image_scale_requirement(),
            EffectImageScaleRequirement::Unit
        );
        assert!(matches!(
            lower_effect_graph_to_gpu_pipeline(&graph).unwrap().stages(),
            [EffectGpuStage::Spatial {
                pass: EffectGpuSpatialPass::DeadPixelFixer { .. },
                ..
            }],
        ));
        effect
            .set_static_value_by_parameter(
                &kind.parameter_id("automatic").unwrap(),
                PropertyValue::Bool(false),
            )
            .unwrap();
        effect
            .set_static_value_by_parameter(
                &kind.parameter_id("output").unwrap(),
                PropertyValue::Enum("mask".into()),
            )
            .unwrap();
        assert_eq!(
            compile(effect).image_scale_requirement(),
            EffectImageScaleRequirement::Any
        );
    }

    #[test]
    fn compiled_graph_repairs_float_channels_without_requantizing_other_pixels() {
        let graph = compile_clip_effect_graph(
            &[instantiate_effect_node(EffectType::DeadPixelFixer).unwrap()],
            &[],
            TimelineTime::ZERO,
            WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        let mut pixels = [[0.23456, -2.0, 4.0, 1.0]; 9];
        pixels[4] = [0.98765, -2.04, 64.0, 0.41];
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        );
        let extent = EffectFrameExtent::new(3, 3);
        let input = EffectFloatFrameView::new(extent, format, ImageSampling::UNIT_SQUARE, &pixels);
        let result = EffectExecutionSession::default()
            .apply_compiled_rgba_f32_with_auxiliary(
                input,
                &graph,
                0,
                &[],
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        assert_eq!(result.pixels()[4], [0.23456, -2.04, 4.0, 0.41]);
        assert_eq!(result.pixels()[0], pixels[0]);
    }
}
