use super::*;
use crate::{
    instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
    simulation_history::{SimulationHistoryBudget, SimulationOccurrence},
    AuxiliaryPolicy, AuxiliaryResolution, CompiledEffectGraph, EffectColorDomain,
    EffectFloatFrameView, EffectFrameContext, EffectGpuSpatialPass, EffectGpuStage, EffectNode,
    EffectProjectGeometry, EffectType, EffectValueFormat, EffectWorkingPrecision,
    LutPreparationCache, PreparedEffectProgram, IDENTITY_AFFINE,
};
use mondrian_core::{
    automation::{InterpolationType, Keyframe, PropertyMutation},
    AssetId, ColorFrameAlpha, ImageSampling, PropertyHost, PropertyValue, Rational,
    SampleAspectRatio, TimelineTimeRange, VisualSourceReference, VisualSourceRetime,
    WorkingColorSpace,
};

fn at(half_tick: i64) -> TimelineTime {
    TimelineTime::new(40 + half_tick, 120).unwrap()
}
fn picture() -> PropertyValue {
    PropertyValue::VisualSource(VisualSourceReference::Asset {
        asset_id: AssetId::new(),
        retime: VisualSourceRetime {
            time_offset: TimelineTime::new(-1, 24).unwrap(),
            ..Default::default()
        },
    })
}
fn set(node: &mut EffectNode, key: &str, value: PropertyValue) {
    let id = node.effect_type.parameter_id(key).unwrap();
    node.set_static_value_by_parameter(&id, value).unwrap();
}
fn foam() -> EffectNode {
    let mut node = instantiate_effect_node(EffectType::Foam).unwrap();
    for key in [
        "producer_x",
        "producer_y",
        "wind",
        "turbulence",
        "wobble",
        "repulsion",
        "stickiness",
    ] {
        set(&mut node, key, PropertyValue::Float(0.));
    }
    set(&mut node, "flow_map", picture());
    set(&mut node, "contrast", PropertyValue::Float(100.));
    set(
        &mut node,
        "orientation",
        PropertyValue::Enum("velocity".into()),
    );
    set(&mut node, "quality", PropertyValue::Enum("ultra".into()));
    node
}
fn program(nodes: &[EffectNode]) -> PreparedEffectProgram {
    let frame = EffectFrameContext::new(
        Rational::new(24000, 1001),
        EffectProjectGeometry::new(256, 256, SampleAspectRatio::SQUARE).unwrap(),
        TimelineTimeRange::new(at(0), TimelineTime::ONE).unwrap(),
    )
    .unwrap();
    PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        nodes,
        &[],
        &[],
        &[],
        WorkingColorSpace::LinearRec709,
        frame,
        &LutPreparationCache::uncached(),
    )
    .unwrap()
}
fn grade(graph: &CompiledEffectGraph) -> Arc<FoamGrade> {
    let pipeline = lower_effect_graph_to_gpu_pipeline(graph).unwrap();
    let [EffectGpuStage::Spatial { pass: EffectGpuSpatialPass::Foam { grade, .. }, .. }] =
        pipeline.stages()
    else {
        panic!("expected a single foam stage");
    };
    grade.clone()
}

struct Reader {
    requests: Vec<SimulationSample>,
    revision: Option<SimulationRevision>,
    until: TimelineTime,
    fail_stage: Option<usize>,
    transform: [f32; 6],
    pixels: [[f32; 4]; 2],
}
impl Reader {
    fn new() -> Self {
        Self {
            requests: Vec::new(),
            revision: Some(SimulationRevision([4; 32])),
            until: at(4),
            fail_stage: None,
            transform: IDENTITY_AFFINE,
            pixels: [[0.; 4]; 2],
        }
    }
    fn resolve(&mut self, graph: &Arc<CompiledEffectGraph>, root: u8) -> Arc<CompiledEffectGraph> {
        graph
            .bind_simulation_history(
                SimulationOccurrence([root; 32]),
                &mut SimulationHistoryBudget::new(4 << 20),
                self,
            )
            .unwrap()
    }
}
impl SimulationHistoryReader for Reader {
    type Error = &'static str;
    fn check(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
    fn revision(&mut self, _: SimulationSource) -> Result<Option<SimulationRevision>, Self::Error> {
        Ok(self.revision)
    }
    fn read(&mut self, request: SimulationSample) -> Result<AuxiliaryFloatFrame<'_>, Self::Error> {
        self.requests.push(request);
        if self.fail_stage == Some(request.source.stage_index) {
            return Err("pending");
        }
        self.pixels = if request.time < self.until {
            [[0., 0., 0., 1.], [1.; 4]]
        } else {
            [[100., 20., -1., 0.], [0.; 4]]
        };
        Ok(AuxiliaryFloatFrame {
            frame: EffectFloatFrameView::new(
                EffectFrameExtent::new(2, 1),
                EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    ColorFrameAlpha::StraightCoverage,
                ),
                ImageSampling::UNIT_SQUARE,
                &self.pixels,
            ),
            policy: AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
            transform: self.transform,
        })
    }
}

#[test]
fn foam_flow_history_advects_position_and_orientation_after_the_map_fades() {
    let mut node = foam();
    set(&mut node, "texture_layer", picture());
    set(&mut node, "environment", picture());
    let p = program(&[node]);
    let g = p.evaluate(at(7)).unwrap();
    let original = grade(&g);
    let mut reader = Reader::new();
    let root = SimulationOccurrence([1; 32]);
    let sources = g.simulation_sources(root).collect::<Vec<_>>();
    assert_eq!(sources.len(), 1);
    assert!(g.owns_simulation_source(&sources[0]));
    assert_eq!(
        sources[0].reference.retime().unwrap().time_offset,
        TimelineTime::new(-1, 24).unwrap()
    );
    let first = reader.resolve(&g, 1);
    assert!(!first.needs_simulation_history());
    assert!(first.simulation_sources(root).next().is_none());
    assert_eq!(reader.requests.len(), 4);
    for (i, sample) in reader.requests.iter().enumerate() {
        assert_eq!(sample.source, sources[0]);
        assert_eq!(sample.time, at(2 * i as i64));
        assert_eq!(sample.field_extent, EffectFrameExtent::new(256, 256));
    }
    let moved = grade(&first);
    assert!(moved.discs[0].center.x > original.discs[0].center.x);
    assert!(moved.discs[0].orientation.x > 0.);
    assert_ne!(first.identity(), g.identity());
    assert_eq!(grade(&g), original);

    let extent = EffectFrameExtent::new(256, 256);
    let inputs = [
        None,
        None,
        Some((extent, ImageSampling::UNIT_SQUARE, IDENTITY_AFFINE)),
    ];
    let live = |grade: &FoamGrade| {
        grade.tiles(extent, ImageSampling::UNIT_SQUARE, inputs).unwrap().controls()[1][2]
    };
    assert_eq!(live(&original), 1);
    assert_eq!(live(&moved), 0);
    reader.transform = [-1., 0., 1., 0., 1., 0.];
    let opposite = reader.resolve(&g, 2);
    assert!(grade(&opposite).discs[0].center.x < 0.);
    assert_ne!(opposite.identity(), first.identity());
    reader.until = at(0);
    reader.revision = Some(SimulationRevision([5; 32]));
    let hidden = reader.resolve(&g, 1);
    assert_eq!(grade(&hidden).discs, original.discs);
    let mut windows = Vec::new();
    p.visit_visual_source_windows_in_range(Some((at(6), at(7))), |_, _, _, _, range| {
        windows.push(range)
    })
    .unwrap();
    assert_eq!(windows.len(), 3);
    assert_eq!(
        windows.iter().filter(|r| **r == Some((at(0), at(7)))).count(),
        1
    );
    assert_eq!(
        windows.iter().filter(|r| **r == Some((at(6), at(7)))).count(),
        2
    );
}

#[test]
fn foam_flow_history_fractional_seek_uses_the_same_animated_controls_as_cold_replay() {
    let mut node = foam();
    for (time, value) in [(at(0), 0.), (at(6), 100.)] {
        node.apply_property_mutation(PropertyMutation::SetKeyframe {
            path: EffectType::Foam.property_path("contrast"),
            keyframe: Keyframe::from_preset(
                time,
                PropertyValue::Float(value),
                InterpolationType::Linear,
            ),
        })
        .unwrap();
    }
    let p = program(&[node]);
    let mut warm = Reader::new();
    for tick in [9, 10, 5, 9, 16, 10] {
        let graph = p.evaluate(at(tick)).unwrap();
        let resolved = warm.resolve(&graph, 1);
        let mut reader = Reader::new();
        reader.revision = None;
        let cold = reader.resolve(&graph, 1);
        assert_eq!(grade(&resolved).discs, grade(&cold).discs);
        assert_eq!(reader.requests[0].time, at(2));
        assert!(reader.requests.iter().all(|r| r.time < at(tick)));
    }
    warm.requests.clear();
    let graph = p.evaluate(at(10)).unwrap();
    warm.resolve(&graph, 1);
    assert!(warm.requests.is_empty());
    let static_node = instantiate_effect_node(EffectType::Foam).unwrap();
    let plain = program(&[static_node]).evaluate(at(10)).unwrap();
    assert!(!plain.needs_simulation_history());
    assert!(Arc::ptr_eq(&plain, &warm.resolve(&plain, 1)));
}

#[test]
fn foam_flow_history_fails_atomically_with_a_later_wave_consumer() {
    let mut wave = instantiate_effect_node(EffectType::WaveWorld).unwrap();
    set(&mut wave, "resolution", PropertyValue::Float(20.));
    set(&mut wave, "ground", picture());
    let graph = program(&[foam(), wave]).evaluate(at(6)).unwrap();
    let mut r = Reader::new();
    let root = SimulationOccurrence([1; 32]);
    assert!(matches!(
        graph.bind_simulation_history(root, &mut SimulationHistoryBudget::new(16), &mut r),
        Err(Error::Budget)
    ));
    assert!(r.requests.is_empty());
    let mut budget = SimulationHistoryBudget::new(4 << 20);
    r.transform[1] = f32::NAN;
    assert!(matches!(
        graph.bind_simulation_history(root, &mut budget, &mut r),
        Err(Error::Picture { .. })
    ));
    r.transform = IDENTITY_AFFINE;
    r.fail_stage = Some(1);
    assert!(matches!(
        graph.bind_simulation_history(root, &mut budget, &mut r),
        Err(Error::Source { error: "pending", .. })
    ));
    assert_eq!(budget.remaining(), 4 << 20);
    r.requests.clear();
    r.fail_stage = None;
    let complete = graph.bind_simulation_history(root, &mut budget, &mut r).unwrap();
    assert!(!complete.needs_simulation_history());
    assert_eq!(
        r.requests.iter().filter(|s| s.source.stage_index == 0).count(),
        3
    );
    assert!(r.requests.iter().any(|s| s.source.stage_index == 1));
    r.requests.clear();
    r.resolve(&graph, 1);
    assert!(r.requests.is_empty());
    assert!(matches!(
        complete.bind_simulation_history(root, &mut budget, &mut r),
        Err(Error::Binding)
    ));
}
