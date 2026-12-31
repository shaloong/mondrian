use super::*;
use crate::simulation_history::{
    SimulationHistoryBudget, SimulationHistoryError, SimulationHistoryReader, SimulationOccurrence,
    SimulationRevision, SimulationSample, SimulationSource,
};

struct FractureMaps {
    pixels: [[f32; 4]; 16],
    reads: Vec<(u32, TimelineTime)>,
    allow_second: bool,
    fail_at: Option<TimelineTime>,
}

impl FractureMaps {
    fn new() -> Self {
        Self {
            pixels: [[0.; 4]; 16],
            reads: Vec::new(),
            allow_second: false,
            fail_at: None,
        }
    }
}

impl SimulationHistoryReader for FractureMaps {
    type Error = &'static str;
    fn revision(&mut self, _: SimulationSource) -> Result<Option<SimulationRevision>, Self::Error> {
        Ok(None)
    }
    fn check(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
    fn read(
        &mut self,
        request: SimulationSample,
    ) -> Result<crate::AuxiliaryFloatFrame<'_>, Self::Error> {
        use crate::{
            AuxiliaryFloatFrame, AuxiliaryPolicy, AuxiliaryResolution, EffectColorDomain,
            EffectFloatFrameView, EffectFrameExtent, EffectValueFormat, EffectWorkingPrecision,
        };
        use mondrian_core::{ColorFrameAlpha, ImageSampling};
        let time = request.time;
        let slot = request.source.slot;
        self.reads.push((slot, time));
        if self.fail_at == Some(time) {
            return Err("missing map");
        }
        let contact = TimelineTime::new(1, 120).unwrap();
        for (i, pixel) in self.pixels.iter_mut().enumerate() {
            *pixel = match slot {
                0 if time > contact => [0., 0., 1., 1.],
                0 if i % 4 < 2 => [1., 0., 0., 1.],
                0 if i == 15 => [0.; 4],
                0 => [1.; 4],
                1 if time == contact || (time > contact && self.allow_second) => [0., 0., 0., 1.],
                1 => [1.; 4],
                _ => panic!("material history requested"),
            };
        }
        Ok(AuxiliaryFloatFrame::new(
            EffectFloatFrameView::new(
                EffectFrameExtent::new(4, 4),
                EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    ColorFrameAlpha::StraightCoverage,
                ),
                ImageSampling::UNIT_SQUARE,
                &self.pixels,
            ),
            AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
        ))
    }
}

#[test]
fn shatter_freezes_the_first_hit_and_only_repartitions_the_remaining_sheet() {
    let mut effect = instantiate_effect_node(EffectType::Shatter).unwrap();
    for (key, value) in [
        ("pattern", PropertyValue::Enum("custom".into())),
        ("fixed_white", PropertyValue::Bool(true)),
        ("repeats", PropertyValue::Int(2)),
        ("force_1_radius", PropertyValue::Float(2.0)),
        ("threshold", PropertyValue::Float(50.0)),
        ("front_mode", PropertyValue::Enum("layer".into())),
    ] {
        set(&mut effect, key, value);
    }
    for name in ["custom_map", "gradient_layer", "front_layer"] {
        set(
            &mut effect,
            name,
            PropertyValue::VisualSource(VisualSourceReference::Asset {
                asset_id: AssetId::new(),
                retime: VisualSourceRetime::default(),
            }),
        );
    }
    // A key shorter than one tick, with unchanged force. A deduplication
    // based on force alone would lose the gradient pulse at this instant.
    let contact = TimelineTime::new(1, 120).unwrap();
    effect
        .properties
        .set_keyframe(
            &EffectType::Shatter.property_path("force_1_strength"),
            Keyframe::linear(contact, PropertyValue::Float(5.)),
        )
        .unwrap();
    let frame = EffectFrameContext::new(
        Rational::new(25, 1),
        EffectProjectGeometry::new(8, 8, SampleAspectRatio::SQUARE).unwrap(),
        TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::ONE).unwrap(),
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
    let now = TimelineTime::new(1, 20).unwrap();
    let graph = program.evaluate(now).unwrap();
    assert!(graph.needs_simulation_history());
    let root = SimulationOccurrence([7; 32]);
    let mut reader = FractureMaps::new();
    assert!(matches!(
        graph.bind_simulation_history(root, &mut SimulationHistoryBudget::new(1), &mut reader),
        Err(SimulationHistoryError::Budget)
    ));
    assert!(reader.reads.is_empty());
    reader.fail_at = Some(contact);
    let mut budget = SimulationHistoryBudget::new(2 << 20);
    assert!(
        matches!(graph.bind_simulation_history(root,&mut budget,&mut reader),Err(SimulationHistoryError::Source{time,..}) if time==contact)
    );
    assert_eq!(budget.remaining(), 2 << 20);
    let cold = |time, reader: &mut FractureMaps| {
        let input = program.evaluate(time).unwrap();
        let output = input
            .bind_simulation_history(root, &mut SimulationHistoryBudget::new(2 << 20), reader)
            .unwrap();
        assert!(!output.needs_simulation_history());
        assert_ne!(input.semantic_fingerprint(), output.semantic_fingerprint());
        let pipeline = lower_effect_graph_to_gpu_pipeline(&output).unwrap();
        let [EffectGpuStage::Spatial {
            pass: EffectGpuSpatialPass::Shatter { grade, .. }, ..
        }] = pipeline.stages()
        else {
            panic!("shatter")
        };
        (
            output.semantic_fingerprint(),
            grade.frozen_releases().unwrap().to_vec(),
        )
    };
    let mut reader = FractureMaps::new();
    let first = cold(now, &mut reader);
    assert_eq!(reader.reads.len(), 10);
    assert_eq!(reader.reads[2..4], [(0, contact), (1, contact)]);
    for (i, p) in first.1.iter().enumerate() {
        if i % 4 < 2 {
            assert!((p[1][0] - 0.25).abs() < 1e-6 && (p[1][1] - 0.5).abs() < 1e-6);
            assert_eq!(p[1][2], 0.);
            assert_eq!(p[0][3], 1.);
            assert_eq!(p[2][0], 1.);
            assert!(p[3][0] > 0.);
        } else {
            assert!((p[1][0] - 0.75).abs() < 1e-6 && (p[1][1] - 0.5).abs() < 1e-6);
            assert_eq!(p[1][2], 2.);
            assert_eq!(p[0][3], 0.);
        }
    }
    let mut later = FractureMaps::new();
    later.allow_second = true;
    let second = cold(now, &mut later);
    assert_ne!(first.0, second.0);
    assert_eq!(first.1[0], second.1[0]);
    assert_eq!(second.1[2][0][3], 1.);
    assert_eq!(second.1[2][2][0], 2.);
    assert_eq!(later.reads.len(), 6);
    assert!(cold(TimelineTime::ZERO, &mut FractureMaps::new())
        .1
        .iter()
        .all(|p| p[0][3] == 0.));
    assert_eq!(cold(now, &mut FractureMaps::new()), first);
}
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
