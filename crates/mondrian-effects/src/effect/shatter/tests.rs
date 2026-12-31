use super::*;
use crate::{
    compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
    AuxiliaryFilter, AuxiliaryRole, EffectFrameContext, EffectGpuSpatialPass, EffectGpuStage,
    EffectProjectGeometry, LutPreparationCache, PreparedEffectProgram,
};
use mondrian_core::{
    automation::Keyframe, AssetId, Rational, SampleAspectRatio, TimelineTimeRange,
    VisualSourceReference, VisualSourceRetime, WorkingColorSpace,
};

fn set(effect: &mut EffectNode, name: &str, value: PropertyValue) {
    effect
        .set_static_value_by_parameter(&EffectType::Shatter.parameter_id(name).unwrap(), value)
        .unwrap();
}

#[test]
fn shatter_five_ports_preserve_sampling_distinctions_and_retime_envelope() {
    let mut effect = instantiate_effect_node(EffectType::Shatter).unwrap();
    assert_eq!(effect.properties.iter().count(), 58);
    let space = WorkingColorSpace::LinearRec709;
    let compile = |e: &EffectNode| {
        compile_clip_effect_graph(std::slice::from_ref(e), &[], TimelineTime::ONE, space)
    };
    assert!(compile(&effect).is_ok());
    set(&mut effect, "pattern", PropertyValue::Enum("custom".into()));
    assert!(compile(&effect).is_err());
    let same = AssetId::new();
    let interval = TimelineTime::new(1, 12).unwrap();
    for port in ShatterSource::ALL {
        let time_offset = if (port as usize) < 2 {
            TimelineTime::new(-1, 12).unwrap()
        } else {
            interval
        };
        set(
            &mut effect,
            port.key(),
            PropertyValue::VisualSource(VisualSourceReference::Asset {
                asset_id: same,
                retime: VisualSourceRetime { time_offset, ..Default::default() },
            }),
        );
    }
    for name in ["front_mode", "side_mode", "back_mode"] {
        set(&mut effect, name, PropertyValue::Enum("layer".into()));
    }
    let restored: EffectNode =
        serde_json::from_slice(&serde_json::to_vec(&effect).unwrap()).unwrap();
    let graph = compile(&restored).unwrap();
    assert!(!graph.requires_primary_temporal_execution());
    let ports = graph.auxiliary_inputs();
    assert_eq!(ports.len(), 3);
    assert_eq!(ports[0].role(), AuxiliaryRole::Map);
    assert_eq!(ports[0].sampling().filter, AuxiliaryFilter::Nearest);
    assert_eq!(ports[1].role(), AuxiliaryRole::Map);
    assert_eq!(ports[1].sampling().filter, AuxiliaryFilter::Linear);
    assert_eq!(ports[2].role(), AuxiliaryRole::Layer);
    assert_eq!(ports[2].time_offset(), interval);
    let plan = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    let [EffectGpuStage::Spatial {
        pass: EffectGpuSpatialPass::Shatter { slots, grade, .. },
        ..
    }] = plan.stages()
    else {
        panic!("missing solid projection")
    };
    assert_eq!(
        slots.as_ref(),
        [Some(0), Some(1), Some(2), Some(2), Some(2)]
    );
    assert!(grade.custom());
}

#[test]
fn shatter_replays_impulses_from_the_clip_origin_even_on_a_reverse_seek() {
    let mut effect = instantiate_effect_node(EffectType::Shatter).unwrap();
    let start = TimelineTime::new(10, 1).unwrap();
    let end = TimelineTime::new(11, 1).unwrap();
    let time = TimelineTime::new(21, 2).unwrap();
    for (at, radius) in [(start, 0.), (end, 1.)] {
        effect
            .properties
            .set_keyframe(
                &EffectType::Shatter.property_path("force_1_radius"),
                Keyframe::linear(at, PropertyValue::Float(radius)),
            )
            .unwrap();
    }
    let frame = EffectFrameContext::new(
        Rational::new(24, 1),
        EffectProjectGeometry::new(192, 108, SampleAspectRatio::SQUARE).unwrap(),
        TimelineTimeRange::new(start, TimelineTime::new(3, 1).unwrap()).unwrap(),
    )
    .unwrap();
    let program = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        &[effect],
        &[],
        &[],
        &[],
        WorkingColorSpace::LinearRec709,
        frame,
        &LutPreparationCache::uncached(),
    )
    .unwrap();
    let history = |at| {
        let graph = program.evaluate(at).unwrap();
        let plan = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let [EffectGpuStage::Spatial {
            pass: EffectGpuSpatialPass::Shatter { grade, .. }, ..
        }] = plan.stages()
        else {
            panic!("expected a projected sheet")
        };
        grade.history().to_vec()
    };
    let forward = history(time);
    assert_eq!(forward.len(), 31);
    assert_eq!(forward[0][0][3], 0.);
    assert!((forward[30][0][3] - 0.5).abs() < 1e-6);
    assert_eq!(history(end).len(), 61);
    assert_eq!(history(start).len(), 1);
    assert_eq!(history(time), forward);
}
