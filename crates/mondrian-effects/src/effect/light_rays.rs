//! Author controls and graph builder for the native Light Rays effect.

use super::{
    builtin_parameter_id, define_builtin_enum_property, define_builtin_property,
    EffectGraphBuildError, EffectGraphBuilder,
};
use crate::light_rays::{
    LightRaysAppearance, LightRaysComposite, LightRaysGrade, LightRaysOutput, LightRaysParameters,
};
use crate::light_rays_field::{LightRaysAlpha, LightRaysSource, LightRaysSourceControls};
use crate::light_rays_trace::{
    LightRaysDirection, LightRaysDropoff, LightRaysNoise, LightRaysTrace,
};
use crate::{EffectNode, EffectRenderOp, EffectType};
use glam::Vec2;
use mondrian_core::{
    automation::{ParameterEnumOption, PropertyBag, PropertyValue},
    ParameterId, TimelineTime,
};
use std::sync::Arc;

type Menu<T> = (
    &'static str,
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str, T)],
);

const SOURCE_GROUP: &str = "射光源";
const SHAPE_GROUP: &str = "射线形状";
const APPEARANCE_GROUP: &str = "射光外观";
const COMPOSITE_GROUP: &str = "射光合成";

const SOURCE: Menu<LightRaysSource> = (
    "source",
    SOURCE_GROUP,
    "光源",
    &[
        ("bright_regions", "高亮区域", LightRaysSource::BrightRegions),
        ("edges", "边缘", LightRaysSource::Edges),
    ],
);
const ALPHA: Menu<LightRaysAlpha> = (
    "input_alpha",
    SOURCE_GROUP,
    "输入 Alpha",
    &[
        ("mask_sources", "限制光源", LightRaysAlpha::MasksSources),
        ("usual", "常规", LightRaysAlpha::Usual),
        (
            "mask_sources_and_output",
            "限制光源及输出",
            LightRaysAlpha::MasksSourcesAndOutput,
        ),
        ("as_source", "作为光源", LightRaysAlpha::IsSource),
    ],
);
const DIRECTION: Menu<LightRaysDirection> = (
    "direction",
    SHAPE_GROUP,
    "方向模式",
    &[
        ("radial", "径向", LightRaysDirection::Radial),
        ("directional", "定向", LightRaysDirection::Directional),
    ],
);
const DROPOFF: Menu<LightRaysDropoff> = (
    "dropoff",
    SHAPE_GROUP,
    "衰减",
    &[
        ("soft_window", "柔窗", LightRaysDropoff::SoftWindow),
        ("sliding_window", "滑动窗", LightRaysDropoff::SlidingWindow),
        ("exponential", "指数衰减", LightRaysDropoff::Exponential),
        (
            "limited_exponential",
            "有限指数衰减",
            LightRaysDropoff::LimitedExponential,
        ),
    ],
);
const OUTPUT: Menu<LightRaysOutput> = (
    "output",
    COMPOSITE_GROUP,
    "输出",
    &[
        ("final_image", "最终图像", LightRaysOutput::FinalImage),
        ("sources", "光源", LightRaysOutput::Sources),
        ("rays_alone", "仅射光", LightRaysOutput::RaysAlone),
    ],
);
const COMPOSITE: Menu<LightRaysComposite> = (
    "composite",
    COMPOSITE_GROUP,
    "合成模式",
    &[
        ("add", "相加", LightRaysComposite::Add),
        ("screen", "滤色", LightRaysComposite::Screen),
        ("normal", "正常", LightRaysComposite::Normal),
    ],
);

#[derive(Clone, Copy)]
struct Scalar {
    key: &'static str,
    label: &'static str,
    default: f32,
    range: Option<(f32, f32)>,
    step: f64,
}

const fn slider(
    key: &'static str,
    label: &'static str,
    default: f32,
    min: f32,
    max: f32,
) -> Scalar {
    Scalar {
        key,
        label,
        default,
        range: Some((min, max)),
        step: 0.01,
    }
}

const fn angle(key: &'static str, label: &'static str, default: f32) -> Scalar {
    Scalar { key, label, default, range: None, step: 0.1 }
}

const SOURCE_SCALARS: [Scalar; 2] = [
    slider("threshold", "源阈值", 0.4, 0.0, 16.0),
    slider("alpha_threshold", "Alpha 阈值", 0.5, 0.0, 1.0),
];
const SHAPE_SCALARS: [Scalar; 6] = [
    angle("angle", "角度", -30.0),
    slider("length", "长度", 0.75, 0.0, 4.0),
    slider("length_red", "红光相对长度", 1.0, 0.0, 4.0),
    slider("length_green", "绿光相对长度", 1.0, 0.0, 4.0),
    slider("length_blue", "蓝光相对长度", 1.0, 0.0, 4.0),
    slider("soften", "柔化", 0.05, 0.0, 1.0),
];
const APPEARANCE_SCALARS: [Scalar; 6] = [
    slider("brightness", "亮度", 0.3, 0.0, 8.0),
    slider("gamma", "伽马", 1.0, 0.05, 8.0),
    slider("saturation", "饱和度", 1.0, 0.0, 4.0),
    slider("color_red", "红色着色", 1.0, 0.0, 8.0),
    slider("color_green", "绿色着色", 1.0, 0.0, 8.0),
    slider("color_blue", "蓝色着色", 1.0, 0.0, 8.0),
];
const RECOVERY: Scalar = slider("recovery", "光源还原", 0.0, 0.0, 1.0);

#[derive(Clone, Copy)]
struct NoiseGroup {
    group: &'static str,
    enabled_key: &'static str,
    enabled_label: &'static str,
    scalars: [Scalar; 6],
}

const SHIMMER: NoiseGroup = NoiseGroup {
    group: "微光闪烁",
    enabled_key: "shimmer_enabled",
    enabled_label: "启用微光闪烁",
    scalars: [
        slider("shimmer_strength", "强度", 0.5, 0.0, 1.0),
        slider("shimmer_detail", "细节", 0.5, 0.0, 1.0),
        slider("shimmer_scale", "缩放", 0.092, 0.0, 4.0),
        slider("shimmer_hv_ratio", "横纵比例", 0.0, -1.0, 1.0),
        angle("shimmer_evolution", "演变", 0.0),
        slider("shimmer_seethe", "涌动", 0.2, -8.0, 8.0),
    ],
};

const ATMOSPHERE: NoiseGroup = NoiseGroup {
    group: "大气效果",
    enabled_key: "atmosphere_enabled",
    enabled_label: "启用大气效果",
    scalars: [
        slider("atmosphere_strength", "强度", 0.25, 0.0, 1.0),
        slider("atmosphere_detail", "细节", 0.55, 0.0, 1.0),
        slider("atmosphere_scale", "缩放", 0.6, 0.0, 4.0),
        slider("atmosphere_hv_ratio", "横纵比例", 0.0, -1.0, 1.0),
        angle("atmosphere_evolution", "演变", 0.0),
        slider("atmosphere_seethe", "涌动", 0.3, -8.0, 8.0),
    ],
};

fn define_menu<T>(bag: &mut PropertyBag, kind: &EffectType, (key, group, label, items): Menu<T>) {
    define_builtin_enum_property(
        bag,
        kind,
        key,
        group,
        label,
        items[0].0,
        items
            .iter()
            .map(|&(option, label, _)| {
                ParameterEnumOption::new(
                    option,
                    label,
                    format!("mondrian.effect.light_rays.{key}.{option}"),
                )
            })
            .collect(),
    );
}

fn define_scalars(bag: &mut PropertyBag, kind: &EffectType, group: &str, controls: &[Scalar]) {
    for scalar in controls {
        let (min, max) = scalar.range.map_or((None, None), |(min, max)| {
            (Some(f64::from(min)), Some(f64::from(max)))
        });
        define_builtin_property(
            bag,
            kind,
            scalar.key,
            group,
            scalar.label,
            PropertyValue::Float(scalar.default),
            min,
            max,
            Some(scalar.step),
        );
    }
}

pub(super) fn define_properties(bag: &mut PropertyBag, kind: &EffectType) {
    define_menu(bag, kind, SOURCE);
    define_menu(bag, kind, ALPHA);
    define_scalars(bag, kind, SOURCE_GROUP, &SOURCE_SCALARS);
    define_menu(bag, kind, DIRECTION);
    define_builtin_property(
        bag,
        kind,
        "center",
        SHAPE_GROUP,
        "中心",
        PropertyValue::Vec2(Vec2::new(0.5, 0.95)),
        None,
        None,
        None,
    );
    define_scalars(bag, kind, SHAPE_GROUP, &SHAPE_SCALARS);
    define_menu(bag, kind, DROPOFF);
    define_scalars(bag, kind, APPEARANCE_GROUP, &APPEARANCE_SCALARS);
    for noise in [SHIMMER, ATMOSPHERE] {
        define_builtin_property(
            bag,
            kind,
            noise.enabled_key,
            noise.group,
            noise.enabled_label,
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_scalars(bag, kind, noise.group, &noise.scalars);
    }
    define_menu(bag, kind, OUTPUT);
    define_menu(bag, kind, COMPOSITE);
    define_scalars(bag, kind, COMPOSITE_GROUP, &[RECOVERY]);
}

fn invalid(effect: &EffectNode, reason: impl Into<String>) -> EffectGraphBuildError {
    EffectGraphBuildError::InvalidAuthorState {
        effect_key: effect.effect_type.key(),
        effect_id: effect.id,
        reason: reason.into(),
    }
}

fn read_menu<T: Copy>(
    effect: &EffectNode,
    time: TimelineTime,
    id: &ParameterId,
    (key, _, _, items): Menu<T>,
) -> Result<T, EffectGraphBuildError> {
    let value = effect.evaluate_enum_parameter(id, time);
    items
        .iter()
        .find_map(|&(candidate, _, entry)| (Some(candidate) == value.as_deref()).then_some(entry))
        .ok_or_else(|| invalid(effect, format!("invalid Light Rays {key}")))
}

fn scalar_ids<const N: usize>(kind: &EffectType, controls: [Scalar; N]) -> [(ParameterId, f32); N] {
    controls.map(|control| (builtin_parameter_id(kind, control.key), control.default))
}

fn read_scalars<const N: usize>(
    effect: &EffectNode,
    time: TimelineTime,
    bindings: &[(ParameterId, f32); N],
) -> [f32; N] {
    std::array::from_fn(|index| {
        let (id, default) = &bindings[index];
        effect.evaluate_f32_parameter(id, time, *default)
    })
}

struct NoiseBindings {
    enabled: ParameterId,
    scalars: [(ParameterId, f32); 6],
}

impl NoiseBindings {
    fn new(kind: &EffectType, noise: NoiseGroup) -> Self {
        Self {
            enabled: builtin_parameter_id(kind, noise.enabled_key),
            scalars: scalar_ids(kind, noise.scalars),
        }
    }

    fn evaluate(&self, effect: &EffectNode, time: TimelineTime, seconds: f64) -> LightRaysNoise {
        let enabled =
            effect.evaluate_parameter(&self.enabled, time) == Some(PropertyValue::Bool(true));
        LightRaysNoise::from_author(enabled, read_scalars(effect, time, &self.scalars), seconds)
    }
}

pub(super) fn graph_builder(kind: &EffectType) -> EffectGraphBuilder {
    let [source, alpha, direction, dropoff, output, composite, center] = [
        SOURCE.0,
        ALPHA.0,
        DIRECTION.0,
        DROPOFF.0,
        OUTPUT.0,
        COMPOSITE.0,
        "center",
    ]
    .map(|key| builtin_parameter_id(kind, key));
    let source_scalars = scalar_ids(kind, SOURCE_SCALARS);
    let shape_scalars = scalar_ids(kind, SHAPE_SCALARS);
    let appearance_scalars = scalar_ids(kind, APPEARANCE_SCALARS);
    let recovery = scalar_ids(kind, [RECOVERY]);
    let shimmer = NoiseBindings::new(kind, SHIMMER);
    let atmosphere = NoiseBindings::new(kind, ATMOSPHERE);

    Arc::new(move |effect, context, graph| {
        let time = context.time;
        let origin = context
            .frame_context
            .map_or(TimelineTime::ZERO, |frame| frame.available_range().start);
        let seconds = time
            .checked_sub(origin)
            .map_err(|err| invalid(effect, err.to_string()))?
            .to_f64();
        let Some(PropertyValue::Vec2(center)) = effect.evaluate_parameter(&center, time) else {
            return Err(invalid(effect, "invalid Light Rays center"));
        };
        let [threshold, alpha_threshold] = read_scalars(effect, time, &source_scalars);
        let [angle_degrees, length, lr, lg, lb, soften] =
            read_scalars(effect, time, &shape_scalars);
        let [brightness, gamma, saturation, red, green, blue] =
            read_scalars(effect, time, &appearance_scalars);
        let [recovery] = read_scalars(effect, time, &recovery);
        let grade = LightRaysGrade::new(LightRaysParameters {
            output: read_menu(effect, time, &output, OUTPUT)?,
            composite: read_menu(effect, time, &composite, COMPOSITE)?,
            source: LightRaysSourceControls {
                source: read_menu(effect, time, &source, SOURCE)?,
                alpha: read_menu(effect, time, &alpha, ALPHA)?,
                threshold,
                alpha_threshold,
                luminance: context.working_color_space.luminance_coefficients(),
            },
            trace: LightRaysTrace {
                direction: read_menu(effect, time, &direction, DIRECTION)?,
                dropoff: read_menu(effect, time, &dropoff, DROPOFF)?,
                center: center.to_array(),
                angle_degrees,
                length,
                channel_length: [lr, lg, lb],
                soften,
                shimmer: shimmer.evaluate(effect, time, seconds),
                atmosphere: atmosphere.evaluate(effect, time, seconds),
            },
            appearance: LightRaysAppearance {
                brightness,
                gamma,
                saturation,
                tint: [red, green, blue],
                recovery,
            },
        })
        .map_err(|err| invalid(effect, err.to_string()))?;
        if !grade.is_identity() {
            graph.append_unary(EffectRenderOp::LightRays { grade: Arc::new(grade) });
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
        CompiledEffectGraph, EffectFrameContext, EffectGpuSpatialPass, EffectGpuStage,
        EffectGraphNodeKind, EffectProjectGeometry, LutPreparationCache, PreparedEffectProgram,
    };
    use mondrian_core::{Rational, SampleAspectRatio, TimelineTimeRange, WorkingColorSpace};

    fn set(node: &mut EffectNode, name: &str, value: PropertyValue) {
        node.set_static_value_by_parameter(
            &EffectType::LightRays.parameter_id(name).unwrap(),
            value,
        )
        .unwrap();
    }

    fn grade(graph: &CompiledEffectGraph) -> LightRaysGrade {
        graph
            .graph()
            .nodes
            .iter()
            .find_map(|node| match &node.kind {
                EffectGraphNodeKind::UnaryEffect {
                    op: EffectRenderOp::LightRays { grade },
                    ..
                } => Some(**grade),
                _ => None,
            })
            .expect("Light Rays node")
    }

    #[test]
    fn light_rays_schema_lowers_current_frame_and_keeps_source_preview_when_length_is_zero() {
        let space = WorkingColorSpace::LinearRec709;
        let mut node = instantiate_effect_node(EffectType::LightRays).unwrap();
        assert_eq!(node.properties.iter().count(), 36);
        let graph =
            compile_clip_effect_graph(&[node.clone()], &[], TimelineTime::ZERO, space).unwrap();
        assert!(graph.auxiliary_inputs().is_empty());
        let settings = grade(&graph).parameters();
        assert_eq!(settings.source.alpha, LightRaysAlpha::MasksSources);
        assert_eq!(settings.trace.center, [0.5, 0.95]);
        assert_eq!(settings.trace.length, 0.75);
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        assert!(pipeline.requires_image_sampling());
        assert!(matches!(
            pipeline.stages(),
            [EffectGpuStage::Spatial {
                pass: EffectGpuSpatialPass::LightRays { sampling: None, .. },
                ..
            }]
        ));
        set(&mut node, "length", PropertyValue::Float(0.0));
        let identity =
            compile_clip_effect_graph(&[node.clone()], &[], TimelineTime::ZERO, space).unwrap();
        assert!(lower_effect_graph_to_gpu_pipeline(&identity).unwrap().stages().is_empty());
        set(&mut node, "output", PropertyValue::Enum("sources".into()));
        let preview = compile_clip_effect_graph(&[node], &[], TimelineTime::ZERO, space).unwrap();
        assert_eq!(
            grade(&preview).parameters().output,
            LightRaysOutput::Sources
        );
    }

    #[test]
    fn light_rays_freezes_noise_at_the_owners_relative_author_time() {
        let space = WorkingColorSpace::LinearRec709;
        let mut node = instantiate_effect_node(EffectType::LightRays).unwrap();
        set(&mut node, "shimmer_enabled", PropertyValue::Bool(true));
        set(&mut node, "shimmer_evolution", PropertyValue::Float(2.0));
        set(&mut node, "shimmer_seethe", PropertyValue::Float(0.5));
        let t = |n, d| TimelineTime::new(n, d).unwrap();
        let context = EffectFrameContext::new(
            Rational::new(24, 1),
            EffectProjectGeometry::new(64, 48, SampleAspectRatio::SQUARE).unwrap(),
            TimelineTimeRange::new(t(4, 3), t(6, 1)).unwrap(),
        )
        .unwrap();
        let program = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
            &[node],
            &[],
            &[],
            &[],
            space,
            context,
            &LutPreparationCache::uncached(),
        )
        .unwrap();
        let first = program.evaluate(t(4, 3)).unwrap();
        let later = program.evaluate(t(7, 3)).unwrap();
        assert_eq!(grade(&first).parameters().trace.shimmer.phase, 2.0);
        assert_eq!(grade(&later).parameters().trace.shimmer.phase, 2.5);
        assert_eq!(grade(&later).parameters().trace.atmosphere.phase, 0.0);
        assert_ne!(first.semantic_fingerprint(), later.semantic_fingerprint());
    }
}
