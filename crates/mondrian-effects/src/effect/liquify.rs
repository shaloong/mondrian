use super::{
    builtin_parameter_id, define_builtin_enum_property, define_builtin_property,
    EffectGraphBuildError, EffectGraphBuilder,
};
use crate::{
    liquify::{LiquifyFrame, LiquifyStrokes},
    EffectRenderOp, EffectType,
};
use glam::Vec2;
use mondrian_core::automation::{ParameterEnumOption, ParameterUnit, PropertyBag, PropertyValue};
use std::sync::Arc;

const BRUSH: &str = "液化笔刷";
const MESH: &str = "扭曲网格";

fn options(
    bag: &mut PropertyBag,
    kind: &EffectType,
    key: &str,
    group: &str,
    label: &str,
    default: &str,
    entries: &[(&str, &str)],
) {
    let options = entries
        .iter()
        .map(|&(value, text)| {
            ParameterEnumOption::new(
                value,
                text,
                format!("mondrian.effect.liquify.{key}.{value}"),
            )
        })
        .collect();
    define_builtin_enum_property(bag, kind, key, group, label, default, options);
}

pub(super) fn define_properties(bag: &mut PropertyBag, kind: &EffectType) {
    options(
        bag,
        kind,
        "tool",
        BRUSH,
        "工具",
        "warp",
        &[
            ("warp", "推拉"),
            ("turbulence", "湍流"),
            ("twirl_clockwise", "顺时针旋转"),
            ("twirl_counterclockwise", "逆时针旋转"),
            ("pucker", "收缩"),
            ("bloat", "膨胀"),
            ("shift", "侧推"),
            ("reflection", "反射"),
            ("clone", "仿制变形"),
            ("reconstruct", "重建"),
        ],
    );
    define_builtin_property(
        bag,
        kind,
        "diameter",
        BRUSH,
        "画笔大小",
        PropertyValue::Float(64.),
        Some(1.),
        Some(600.),
        Some(0.1),
    );
    define_builtin_property(
        bag,
        kind,
        "pressure",
        BRUSH,
        "画笔压力",
        PropertyValue::Float(50.),
        Some(1.),
        Some(100.),
        Some(0.1),
    );
    define_builtin_property(
        bag,
        kind,
        "freeze_mask",
        BRUSH,
        "冻结区域蒙版",
        PropertyValue::MaskReference(None),
        None,
        None,
        None,
    );
    define_builtin_property(
        bag,
        kind,
        "jitter",
        BRUSH,
        "湍流抖动",
        PropertyValue::Float(70.),
        Some(1.),
        Some(100.),
        Some(0.1),
    );
    define_builtin_property(
        bag,
        kind,
        "clone_source",
        BRUSH,
        "仿制源（归一化坐标）",
        PropertyValue::Vec2(Vec2::splat(0.5)),
        None,
        None,
        None,
    );
    define_builtin_property(
        bag,
        kind,
        "clone_offset",
        BRUSH,
        "保持仿制偏移",
        PropertyValue::Bool(false),
        None,
        None,
        None,
    );
    options(
        bag,
        kind,
        "reconstruction",
        BRUSH,
        "重建模式",
        "revert",
        &[
            ("revert", "还原"),
            ("displace", "位移"),
            ("similarity", "旋转与等比缩放"),
            ("affine", "仿射"),
        ],
    );
    define_builtin_property(
        bag,
        kind,
        "show_mesh",
        MESH,
        "显示网格",
        PropertyValue::Bool(false),
        None,
        None,
        None,
    );
    options(
        bag,
        kind,
        "mesh_size",
        MESH,
        "网格大小",
        "medium",
        &[("small", "小"), ("medium", "中"), ("large", "大")],
    );
    options(
        bag,
        kind,
        "mesh_color",
        MESH,
        "网格颜色",
        "white",
        &[
            ("red", "红"),
            ("green", "绿"),
            ("blue", "蓝"),
            ("cyan", "青"),
            ("magenta", "洋红"),
            ("yellow", "黄"),
            ("white", "白"),
        ],
    );
    define_builtin_property(
        bag,
        kind,
        "mesh_offset",
        MESH,
        "扭曲网格位移",
        PropertyValue::Vec2(Vec2::ZERO),
        None,
        None,
        None,
    );
    define_builtin_property(
        bag,
        kind,
        "amount",
        MESH,
        "扭曲百分比",
        PropertyValue::Float(100.),
        Some(0.),
        Some(200.),
        Some(0.1),
    );
}

pub(super) fn parameter_unit(key: &str) -> ParameterUnit {
    match key {
        "diameter" | "mesh_offset" => ParameterUnit::Pixels,
        "pressure" | "jitter" | "amount" => ParameterUnit::Percent,
        "clone_source" => ParameterUnit::Normalized,
        _ => ParameterUnit::Unitless,
    }
}

pub(super) fn graph_builder() -> EffectGraphBuilder {
    let [amount, offset, mask] = ["amount", "mesh_offset", "freeze_mask"]
        .map(|key| builtin_parameter_id(&EffectType::Liquify, key));
    Arc::new(move |effect, context, graph| {
        let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            reason,
        };
        let strokes =
            LiquifyStrokes::from_params(&effect.params).map_err(|e| invalid(e.to_string()))?;
        let percent = effect.evaluate_f32_parameter(&amount, context.time, 100.);
        let Some(PropertyValue::Vec2(translation)) =
            effect.evaluate_parameter(&offset, context.time)
        else {
            return Err(invalid("invalid distortion mesh offset".into()));
        };
        let id = effect
            .evaluate_mask_reference_parameter(&mask)
            .ok_or_else(|| invalid("expected static freeze mask reference".into()))?;
        let freeze = id
            .map(|id| graph.resolve_effect_mask(id).cloned())
            .transpose()
            .map_err(|e| invalid(e.to_string()))?;
        let grade = LiquifyFrame::new(strokes, freeze, translation.to_array(), percent)
            .map_err(|e| invalid(e.to_string()))?;
        if !grade.is_identity() {
            graph.append_unary(EffectRenderOp::Liquify { grade: Arc::new(grade) });
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        compile_clip_effect_graph, instantiate_effect_node,
        liquify::{LiquifyBrush, LiquifyStroke},
        lower_effect_graph_to_gpu_pipeline, EffectColorDomain, EffectExecutionSession,
        EffectFloatFrameView, EffectFrameExtent, EffectGpuSpatialPass, EffectGpuStage,
        EffectProcessorControl, EffectValueFormat, EffectWorkingPrecision, PreparedEffectProgram,
    };
    use mondrian_core::{ColorFrameAlpha, ImageSampling, TimelineTime, WorkingColorSpace};

    const WARP_EXTENT: EffectFrameExtent = EffectFrameExtent::new(81, 41);

    fn warp_input_pixels() -> Vec<[f32; 4]> {
        (0..(WARP_EXTENT.width() * WARP_EXTENT.height()))
            .map(|i| {
                [
                    (i % WARP_EXTENT.width() + 1) as f32,
                    (i / WARP_EXTENT.width()) as f32,
                    0.,
                    1.,
                ]
            })
            .collect()
    }

    fn authored_warp_effect() -> (crate::EffectNode, crate::EffectType) {
        let kind = EffectType::Liquify;
        let mut effect = instantiate_effect_node(kind.clone()).unwrap();
        let strokes = LiquifyStrokes::try_from(vec![LiquifyStroke {
            brush: LiquifyBrush {
                diameter: 18.,
                pressure: 100.,
                ..Default::default()
            },
            normalized_path: vec![[0.2, 0.5], [0.7, 0.5]],
        }])
        .unwrap();
        strokes.store_in_params(&mut effect.params).unwrap();
        (effect, kind)
    }

    fn render_liquify_warp(
        graph: &crate::CompiledEffectGraph,
        pixels: &[[f32; 4]],
    ) -> Vec<[f32; 4]> {
        let pipeline = lower_effect_graph_to_gpu_pipeline(graph).unwrap();
        let [EffectGpuStage::Spatial {
            pass: EffectGpuSpatialPass::Liquify { grade, .. }, ..
        }] = pipeline.stages()
        else {
            panic!("missing displacement pass")
        };
        grade
            .render_cpu(
                pixels,
                WARP_EXTENT,
                crate::EffectRasterBounds::from_extent(WARP_EXTENT),
                ImageSampling::UNIT_SQUARE,
                &mut || Ok::<_, crate::liquify::LiquifyError>(()),
            )
            .unwrap()
    }

    #[test]
    fn freeze_rasterizes_authored_mask_coverage_and_follows_shape_animation() {
        use crate::{MaskComponent, MaskEvaluation, MaskShape, MaskShapeInterpolation};
        use mondrian_core::mask_data::MaskParticipation;
        let (mut effect, kind) = authored_warp_effect();
        let rectangle = |x: f32| MaskShape::Rectangle {
            x,
            y: 0.,
            width: 0.2,
            height: 1.,
            corner_radius: 0.,
        };
        let mut mask = MaskComponent::new(
            "Freeze".into(),
            MaskEvaluation { shape: rectangle(0.25), ..Default::default() },
        );
        mask.participation = MaskParticipation::EffectOnly;
        let pixels = warp_input_pixels();
        let unfrozen_graph = compile_clip_effect_graph(
            std::slice::from_ref(&effect),
            &[],
            TimelineTime::ZERO,
            WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        let unfrozen = render_liquify_warp(&unfrozen_graph, &pixels);
        effect
            .set_static_value_by_parameter(
                &kind.parameter_id("freeze_mask").unwrap(),
                PropertyValue::MaskReference(Some(mask.id)),
            )
            .unwrap();
        let render = |masks: &[MaskComponent]| {
            let graph = compile_clip_effect_graph(
                std::slice::from_ref(&effect),
                masks,
                TimelineTime::ZERO,
                WorkingColorSpace::LinearRec709,
            )
            .unwrap();
            render_liquify_warp(&graph, &pixels)
        };
        let hard = render(std::slice::from_ref(&mask));
        let inside = 20 * 81 + 34;
        let edge = 20 * 81 + 39;
        assert_ne!(unfrozen[inside], pixels[inside]);
        assert_eq!(hard[inside], pixels[inside]);

        mask.properties.set_static_value("feather", PropertyValue::Float(10.)).unwrap();
        let feathered = render(std::slice::from_ref(&mask));
        assert_ne!(feathered[inside], pixels[inside]);
        assert_ne!(feathered[inside], hard[inside]);
        mask.properties.set_static_value("feather", PropertyValue::Float(0.)).unwrap();
        mask.properties.set_static_value("expansion", PropertyValue::Float(5.)).unwrap();
        let expanded = render(std::slice::from_ref(&mask));
        assert_eq!(expanded[inside], pixels[inside]);
        assert_eq!(expanded[edge], pixels[edge]);
        mask.properties.set_static_value("expansion", PropertyValue::Float(0.)).unwrap();
        mask.properties.set_static_value("opacity", PropertyValue::Float(0.5)).unwrap();
        let half = render(std::slice::from_ref(&mask));
        let full_delta = (unfrozen[inside][0] - pixels[inside][0]).abs();
        let half_delta = (half[inside][0] - pixels[inside][0]).abs();
        assert!(half_delta > full_delta * 0.2 && half_delta < full_delta * 0.8);
        mask.properties.set_static_value("opacity", PropertyValue::Float(1.)).unwrap();
        mask.properties.set_static_value("invert", PropertyValue::Bool(true)).unwrap();
        let inverted = render(std::slice::from_ref(&mask));
        let outside_inside_brush = 20 * 81 + 18;
        assert_ne!(unfrozen[outside_inside_brush], pixels[outside_inside_brush]);
        assert_eq!(inverted[outside_inside_brush], pixels[outside_inside_brush]);
        assert_ne!(inverted[inside], pixels[inside]);
        mask.properties.set_static_value("invert", PropertyValue::Bool(false)).unwrap();

        mask.set_shape_animation_enabled(true, TimelineTime::ZERO).unwrap();
        let later = TimelineTime::new(1, 1).unwrap();
        mask.write_shape(later, rectangle(0.55), MaskShapeInterpolation::Linear)
            .unwrap();
        let program = PreparedEffectProgram::prepare(
            std::slice::from_ref(&effect),
            std::slice::from_ref(&mask),
            WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        let first = render_liquify_warp(&program.evaluate(TimelineTime::ZERO).unwrap(), &pixels);
        let end = render_liquify_warp(&program.evaluate(later).unwrap(), &pixels);
        let moved_inside = 20 * 81 + 50;
        assert_ne!(first[moved_inside], pixels[moved_inside]);
        assert_eq!(first[inside], pixels[inside]);
        assert_ne!(end[inside], pixels[inside]);
        assert_eq!(end[moved_inside], pixels[moved_inside]);
    }

    #[test]
    fn freeze_resolves_an_effect_only_mask_and_view_controls_do_not_change_render_identity() {
        use crate::{MaskComponent, MaskEvaluation, MaskShape};
        let mut mask = MaskComponent::new(
            "Freeze".into(),
            MaskEvaluation {
                shape: MaskShape::Rectangle {
                    x: 0.,
                    y: 0.,
                    width: 0.5,
                    height: 1.,
                    corner_radius: 0.,
                },
                ..Default::default()
            },
        );
        mask.participation = mondrian_core::mask_data::MaskParticipation::EffectOnly;
        let kind = EffectType::Liquify;
        let mut effect = instantiate_effect_node(kind.clone()).unwrap();
        let strokes = LiquifyStrokes::try_from(vec![LiquifyStroke {
            brush: LiquifyBrush {
                diameter: 18.,
                pressure: 100.,
                ..Default::default()
            },
            normalized_path: vec![[0.2, 0.5], [0.7, 0.5]],
        }])
        .unwrap();
        strokes.store_in_params(&mut effect.params).unwrap();
        let compile = |effect: &crate::EffectNode, masks: &[MaskComponent]| {
            compile_clip_effect_graph(
                std::slice::from_ref(effect),
                masks,
                TimelineTime::ZERO,
                WorkingColorSpace::LinearRec709,
            )
        };
        let initial = compile(&effect, &[]).unwrap();
        effect
            .set_static_value_by_parameter(
                &kind.parameter_id("freeze_mask").unwrap(),
                PropertyValue::MaskReference(Some(mask.id)),
            )
            .unwrap();
        assert!(compile(&effect, &[]).is_err());
        let graph = compile(&effect, std::slice::from_ref(&mask)).unwrap();
        assert_ne!(
            initial.graph().signature_hash(),
            graph.graph().signature_hash()
        );
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let [EffectGpuStage::Spatial {
            pass: EffectGpuSpatialPass::Liquify { grade, .. }, ..
        }] = pipeline.stages()
        else {
            panic!("missing displacement pass")
        };
        let extent = EffectFrameExtent::new(41, 21);
        let bounds = crate::EffectRasterBounds::from_extent(extent);
        let pixels: Vec<_> = (0..861).map(|i| [(i % 41) as f32, 0., 0., 1.]).collect();
        let out = grade
            .render_cpu(
                &pixels,
                extent,
                bounds,
                ImageSampling::UNIT_SQUARE,
                &mut || Ok::<_, crate::liquify::LiquifyError>(()),
            )
            .unwrap();
        assert_eq!(out[425], pixels[425]);
        assert!(out[438][0] < pixels[438][0]);
        for (key, value) in [
            ("show_mesh", PropertyValue::Bool(true)),
            ("mesh_size", PropertyValue::Enum("large".into())),
            ("mesh_color", PropertyValue::Enum("cyan".into())),
        ] {
            effect
                .set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
                .unwrap();
        }
        assert_eq!(
            graph.graph().signature_hash(),
            compile(&effect, &[mask]).unwrap().graph().signature_hash()
        );
    }

    #[test]
    fn authored_warp_executes_and_lowers_to_one_pass_with_identity_bypass() {
        let kind = EffectType::Liquify;
        let mut effect = instantiate_effect_node(kind.clone()).unwrap();
        assert_eq!(effect.properties.iter().count(), 13);
        let compile = |effect| {
            compile_clip_effect_graph(
                &[effect],
                &[],
                TimelineTime::ZERO,
                WorkingColorSpace::LinearRec709,
            )
            .unwrap()
        };
        assert!(lower_effect_graph_to_gpu_pipeline(&compile(effect.clone()))
            .unwrap()
            .stages()
            .is_empty());
        let mut strokes = LiquifyStrokes::default();
        strokes
            .append(LiquifyStroke {
                brush: LiquifyBrush { diameter: 8., pressure: 100., ..Default::default() },
                normalized_path: vec![[0.3, 0.5], [0.5, 0.5]],
            })
            .unwrap();
        strokes.store_in_params(&mut effect.params).unwrap();
        let graph = compile(effect.clone());
        assert!(matches!(
            lower_effect_graph_to_gpu_pipeline(&graph).unwrap().stages(),
            [EffectGpuStage::Spatial { pass: EffectGpuSpatialPass::Liquify { .. }, .. }]
        ));
        let pixels: Vec<_> = (0..225).map(|i| [(i % 15) as f32, -2., 4., 0.5]).collect();
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        );
        let extent = EffectFrameExtent::new(15, 15);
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
        assert!(result.pixels()[112][0] < 6.);
        assert_eq!(&result.pixels()[112][1..], &pixels[112][1..]);
        assert_eq!(result.pixels()[0], pixels[0]);
        effect
            .set_static_value_by_parameter(
                &kind.parameter_id("amount").unwrap(),
                PropertyValue::Float(0.),
            )
            .unwrap();
        assert!(lower_effect_graph_to_gpu_pipeline(&compile(effect))
            .unwrap()
            .stages()
            .is_empty());
    }
}
