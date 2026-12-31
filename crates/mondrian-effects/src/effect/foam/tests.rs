use super::*;
use crate::{
    compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
    EffectColorDomain, EffectExecutionSession, EffectFloatFrameView, EffectFrameContext,
    EffectFrameExtent, EffectGpuSpatialPass, EffectGpuStage, EffectProcessorControl,
    EffectProjectGeometry, EffectValueFormat, EffectWorkingPrecision, LutPreparationCache,
    PreparedEffectProgram,
};
use mondrian_core::{
    automation::{InterpolationType, Keyframe, PropertyMutation},
    AssetId, ColorFrameAlpha, ImageSampling, PropertyHost, Rational, SampleAspectRatio,
    TimelineTimeRange, VisualSourceRetime, WorkingColorSpace,
};

fn time(n: i64, d: i64) -> TimelineTime {
    TimelineTime::new(n, d).unwrap()
}
fn set(node: &mut EffectNode, key: &str, value: PropertyValue) {
    node.set_static_value_by_parameter(&EffectType::Foam.parameter_id(key).unwrap(), value)
        .unwrap();
}
fn prepared(effect: &EffectNode, origin: TimelineTime) -> PreparedEffectProgram {
    let frame = EffectFrameContext::new(
        Rational::new(24000, 1001),
        EffectProjectGeometry::new(256, 256, SampleAspectRatio::SQUARE).unwrap(),
        TimelineTimeRange::new(origin, time(30, 1)).unwrap(),
    )
    .unwrap();
    PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        std::slice::from_ref(effect),
        &[],
        &[],
        &[],
        WorkingColorSpace::LinearRec709,
        frame,
        &LutPreparationCache::uncached(),
    )
    .unwrap()
}

fn stage(program: &PreparedEffectProgram, at: TimelineTime) -> Arc<FoamGrade> {
    let graph = program.evaluate(at).unwrap();
    let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    assert!(pipeline.requires_image_sampling());
    let [EffectGpuStage::Spatial {
        pass: EffectGpuSpatialPass::Foam { grade, slots, .. },
        ..
    }] = pipeline.stages()
    else {
        panic!("foam lost spatial lowering")
    };
    assert_eq!(slots.as_ref(), &[None; 3]);
    Arc::clone(grade)
}

#[test]
fn foam_automation_replays_births_across_nonzero_owner_time_and_reload() {
    let mut node = instantiate_effect_node(EffectType::Foam).unwrap();
    assert_eq!(node.properties.iter().count(), 35);
    let origin = time(1, 3);
    for (key, after) in [("rate", 2.), ("wind_angle", -45.), ("stickiness", 0.)] {
        let value = node
            .properties
            .property(&EffectType::Foam.property_path(key))
            .unwrap()
            .descriptor
            .schema
            .default_value
            .clone();
        for (at, v) in [(origin, value), (time(4, 3), PropertyValue::Float(after))] {
            node.apply_property_mutation(PropertyMutation::SetKeyframe {
                path: EffectType::Foam.property_path(key),
                keyframe: Keyframe::from_preset(at, v, InterpolationType::Linear),
            })
            .unwrap();
        }
    }
    let reopened: EffectNode = serde_json::from_slice(&serde_json::to_vec(&node).unwrap()).unwrap();
    let program = prepared(&node, origin);
    assert_eq!(stage(&program, origin).bubble_count(), 1);
    assert_ne!(
        stage(&program, time(4, 3)),
        stage(
            &prepared(&instantiate_effect_node(EffectType::Foam).unwrap(), origin),
            time(4, 3)
        )
    );
    for at in [time(4, 3), time(7, 6), origin, time(11, 8)] {
        assert_eq!(stage(&program, at), stage(&prepared(&reopened, origin), at));
    }
}

#[test]
fn foam_graph_keeps_roles_retimes_and_shared_pictures_distinct() {
    let mut node = instantiate_effect_node(EffectType::Foam).unwrap();
    let id = AssetId::new();
    for (key, n) in [("texture_layer", -1), ("environment", -1), ("flow_map", -1)] {
        set(
            &mut node,
            key,
            PropertyValue::VisualSource(VisualSourceReference::Asset {
                asset_id: id,
                retime: VisualSourceRetime { time_offset: time(n, 30), ..Default::default() },
            }),
        );
    }
    let graph = compile_clip_effect_graph(
        &[node.clone()],
        &[],
        TimelineTime::ONE,
        WorkingColorSpace::AcesCg,
    )
    .unwrap();
    assert_eq!(graph.auxiliary_inputs().len(), 2);
    let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    let [EffectGpuStage::Spatial { pass: EffectGpuSpatialPass::Foam { slots, .. }, .. }] =
        pipeline.stages()
    else {
        panic!("expected foam")
    };
    assert!(slots.iter().all(Option::is_some));
    assert_eq!(slots[0], slots[1]);
    assert_ne!(slots[0], slots[2]);
    set(
        &mut node,
        "environment",
        PropertyValue::VisualSource(VisualSourceReference::Asset {
            asset_id: id,
            retime: VisualSourceRetime { time_offset: time(1, 30), ..Default::default() },
        }),
    );
    let graph =
        compile_clip_effect_graph(&[node], &[], TimelineTime::ONE, WorkingColorSpace::AcesCg)
            .unwrap();
    assert_eq!(graph.auxiliary_inputs().len(), 3);
}

#[test]
fn foam_graph_emits_coverage_on_empty_primary_and_zero_rate_is_identity() {
    let mut node = instantiate_effect_node(EffectType::Foam).unwrap();
    let pixels = vec![[0.; 4]; 128 * 64];
    let view = EffectFloatFrameView::new(
        EffectFrameExtent::new(128, 64),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        ImageSampling::UNIT_SQUARE,
        &pixels,
    );
    for rate in [1., 0.] {
        set(&mut node, "rate", PropertyValue::Float(rate));
        let graph = compile_clip_effect_graph(
            std::slice::from_ref(&node),
            &[],
            TimelineTime::ONE,
            WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        let result = EffectExecutionSession::default()
            .apply_compiled_rgba_f32_with_auxiliary(
                view,
                &graph,
                0,
                &[],
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        assert_eq!(result.pixels().iter().any(|p| p[3] > 0.), rate > 0.);
        if rate == 0. {
            assert_eq!(result.pixels(), pixels.as_slice());
        }
    }
}
