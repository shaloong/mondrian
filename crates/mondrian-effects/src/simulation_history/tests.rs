use super::*;
use crate::{
    instantiate_effect_node, lower_effect_graph_to_gpu_pipeline, AuxiliaryPolicy,
    AuxiliaryResolution, CompiledEffectGraph, EffectColorDomain, EffectFloatFrameView,
    EffectFrameContext, EffectGpuSpatialPass, EffectGpuStage, EffectNode, EffectProjectGeometry,
    EffectType, EffectValueFormat, EffectWorkingPrecision, LutPreparationCache,
    PreparedEffectProgram,
};
use mondrian_core::{
    AssetId, ColorFrameAlpha, ImageSampling, PropertyValue, Rational, SampleAspectRatio,
    TimelineTimeRange, VisualSourceRetime, WorkingColorSpace,
};
use std::sync::Arc;

fn time(n: i64, d: i64) -> TimelineTime {
    TimelineTime::new(n, d).unwrap()
}
fn origin() -> TimelineTime {
    time(1, 3)
}
fn at(tick: i64) -> TimelineTime {
    origin().checked_add(time(tick, 120)).unwrap()
}
fn root(i: u8) -> SimulationOccurrence {
    SimulationOccurrence([i; 32])
}

fn node() -> EffectNode {
    let kind = EffectType::WaveWorld;
    let mut node = instantiate_effect_node(kind.clone()).unwrap();
    for (key, value) in [
        ("resolution", PropertyValue::Float(20.)),
        ("speed", PropertyValue::Float(10.)),
        ("wave_strength", PropertyValue::Float(1.)),
        ("preroll", PropertyValue::Float(0.05)),
        (
            "ground",
            PropertyValue::VisualSource(VisualSourceReference::Asset {
                asset_id: AssetId::new(),
                retime: VisualSourceRetime { time_offset: time(-1, 24), ..Default::default() },
            }),
        ),
    ] {
        node.set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
            .unwrap();
    }
    node
}

fn program(nodes: &[EffectNode]) -> PreparedEffectProgram {
    let frame = EffectFrameContext::new(
        Rational::new(24000, 1001),
        EffectProjectGeometry::new(256, 256, SampleAspectRatio::SQUARE).unwrap(),
        TimelineTimeRange::new(origin(), time(10, 1)).unwrap(),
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

fn field(graph: &CompiledEffectGraph) -> Vec<f32> {
    let pipeline = lower_effect_graph_to_gpu_pipeline(graph).unwrap();
    let [EffectGpuStage::Spatial {
        pass: EffectGpuSpatialPass::WaveWorld { grade, .. },
        ..
    }] = pipeline.stages()
    else {
        panic!("wave stage")
    };
    grade.heights().to_vec()
}

struct Reader {
    reads: Vec<SimulationSample>,
    blocked_until: TimelineTime,
    revision: Option<SimulationRevision>,
    missing: Option<usize>,
    cancel: bool,
    transform: [f32; 6],
    pixels: [[f32; 4]; 6],
}
impl Reader {
    fn new() -> Self {
        Self {
            reads: Vec::new(),
            blocked_until: at(8),
            revision: Some(SimulationRevision([1; 32])),
            missing: None,
            cancel: false,
            transform: crate::IDENTITY_AFFINE,
            pixels: [[0.; 4]; 6],
        }
    }
}
impl SimulationHistoryReader for Reader {
    type Error = &'static str;
    fn revision(&mut self, _: SimulationSource) -> Result<Option<SimulationRevision>, Self::Error> {
        Ok(self.revision)
    }
    fn check(&mut self) -> Result<(), Self::Error> {
        if self.cancel {
            Err("cancelled")
        } else {
            Ok(())
        }
    }
    fn read(&mut self, sample: SimulationSample) -> Result<AuxiliaryFloatFrame<'_>, Self::Error> {
        self.reads.push(sample);
        if self.missing == Some(sample.source.stage_index) {
            return Err("missing");
        }
        self.pixels.fill(if sample.time < self.blocked_until {
            [1.; 4]
        } else {
            [500., 99., -2., 0.]
        });
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        );
        Ok(AuxiliaryFloatFrame {
            frame: EffectFloatFrameView::new(
                EffectFrameExtent::new(2, 3),
                format,
                ImageSampling::UNIT_SQUARE,
                &self.pixels,
            ),
            policy: AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
            transform: self.transform,
        })
    }
}

#[test]
fn temporal_simulation_history_reuses_forward_ticks_but_never_a_foreign_invocation() {
    let mut echo = instantiate_effect_node(EffectType::Echo).unwrap();
    echo.set_static_value_by_parameter(
        &EffectType::Echo.parameter_id("echo_time").unwrap(),
        PropertyValue::Float(-0.1),
    )
    .unwrap();
    let program = program(&[node(), echo]);
    let extent = EffectFrameExtent::new(256, 256);
    let request = crate::EffectTemporalExecutionRequest::new(
        7,
        crate::EffectExecutionContinuity::Discontinuous,
        at(24),
        extent,
        ImageSampling::UNIT_SQUARE,
        extent.full_frame_roi(),
        mondrian_core::ExecutionCancellationToken::new(),
    );
    let execution = crate::prepare_temporal_frame_execution(&program, &request, |_| Ok(1)).unwrap();
    let mut budget = SimulationHistoryBudget::new(1 << 24);
    let mut reader = Reader::new();
    reader.missing = Some(0);
    assert!(execution.bind_simulation_history(root(1), &mut budget, &mut reader).is_err());
    assert_eq!(budget.remaining(), 1 << 24);
    reader.missing = None;
    reader.reads.clear();
    let first = execution.bind_simulation_history(root(1), &mut budget, &mut reader).unwrap();
    assert_eq!(
        reader.reads.iter().map(|s| s.time).collect::<Vec<_>>(),
        (0..24).map(at).collect::<Vec<_>>()
    );
    let after = budget.remaining();
    assert!(matches!(
        first.bind_simulation_history(root(2), &mut budget, &mut reader),
        Err(SimulationHistoryError::Binding)
    ));
    assert_eq!(budget.remaining(), after);
    reader.reads.clear();
    execution.bind_simulation_history(root(2), &mut budget, &mut reader).unwrap();
    assert!(!reader.reads.is_empty());
    assert!(reader.reads.iter().all(|s| s.source.occurrence == root(2)));
}

#[test]
fn wave_world_history_is_scoped_to_exact_root_and_retimed_consumer() {
    let p = program(&[node()]);
    let graph = p.evaluate(at(12)).unwrap();
    assert!(graph.needs_simulation_history());
    let mut budget = SimulationHistoryBudget::new(1 << 20);
    let dry = field(&graph);
    let mut reader = Reader::new();
    let first = graph.bind_simulation_history(root(1), &mut budget, &mut reader).unwrap();
    assert!(!first.needs_simulation_history());
    assert_ne!(dry, field(&first));
    assert!(field(&first).iter().any(|v| v.abs() > 1e-5));
    assert_eq!(reader.reads.len(), 12);
    for (i, r) in reader.reads.iter().enumerate() {
        assert_eq!(r.time, at(i as i64));
        assert_eq!(r.field_extent, EffectFrameExtent::new(20, 20));
        assert_eq!(r.source.origin, origin());
        assert_eq!(r.source.now, at(12));
        assert_eq!(r.source.occurrence, root(1));
        assert_eq!(r.source.slot, 0);
        assert_eq!(
            r.source.reference.retime().unwrap().time_offset,
            time(-1, 24)
        );
        assert!((96..(1 << 20)).contains(&r.available_bytes));
    }
    reader.reads.clear();
    let first_balance = budget.remaining();
    assert!(first_balance < 1 << 20);
    let hit = graph.bind_simulation_history(root(1), &mut budget, &mut reader).unwrap();
    assert!(reader.reads.is_empty());
    assert_eq!(first.identity(), hit.identity());
    assert!(matches!(
        first.bind_simulation_history(root(2), &mut budget, &mut reader),
        Err(SimulationHistoryError::Binding)
    ));
    reader.blocked_until = origin();
    let second = graph.bind_simulation_history(root(2), &mut budget, &mut reader).unwrap();
    assert_eq!(reader.reads.len(), 12);
    assert_eq!(field(&second), dry);
    assert!(reader.reads[0].available_bytes < first_balance);
    assert_ne!(first.identity(), second.identity());
    reader.revision = Some(SimulationRevision([2; 32]));
    let edited = graph.bind_simulation_history(root(1), &mut budget, &mut reader).unwrap();
    assert_eq!(field(&edited), dry);
    assert_eq!(field(&graph), dry);
}

#[test]
fn wave_world_history_never_publishes_failed_siblings_or_unknown_revisions() {
    let g = program(&[node(), node()]).evaluate(at(3)).unwrap();
    let mut r = Reader::new();
    let err = g
        .bind_simulation_history(root(1), &mut SimulationHistoryBudget::new(1), &mut r)
        .unwrap_err();
    assert!(matches!(err, SimulationHistoryError::Budget));
    assert!(r.reads.is_empty());
    let mut budget = SimulationHistoryBudget::new(1 << 20);
    r.missing = Some(1);
    let err = g.bind_simulation_history(root(1), &mut budget, &mut r).unwrap_err();
    assert!(
        matches!(err,SimulationHistoryError::Source{source_key,error:"missing",time} if source_key.stage_index==1 && time==origin())
    );
    assert_eq!(budget.remaining(), 1 << 20);
    r.missing = None;
    r.cancel = true;
    assert!(matches!(
        g.bind_simulation_history(root(1), &mut budget, &mut r),
        Err(SimulationHistoryError::Source { error: "cancelled", .. })
    ));
    r.cancel = false;
    r.transform[0] = f32::NAN;
    assert!(matches!(
        g.bind_simulation_history(root(1), &mut budget, &mut r),
        Err(SimulationHistoryError::Picture { .. })
    ));
    r.transform = crate::IDENTITY_AFFINE;
    r.reads.clear();
    g.bind_simulation_history(root(1), &mut budget, &mut r).unwrap();
    assert_eq!(r.reads.len(), 6);
    assert!(r.reads[0].available_bytes > r.reads[3].available_bytes);
    r.revision = None;
    for _ in 0..2 {
        r.reads.clear();
        g.bind_simulation_history(root(1), &mut budget, &mut r).unwrap();
        assert_eq!(r.reads.len(), 6);
    }
}

#[test]
fn wave_world_history_matches_cold_seek_after_fractional_shutters_and_reverse_playback() {
    let p = program(&[node()]);
    let mut budget = SimulationHistoryBudget::new(1 << 20);
    let mut warm = Reader::new();
    for tick in [19, 41, 14, 63, 30, 63] {
        let t = origin().checked_add(time(tick, 240)).unwrap();
        let g = p.evaluate(t).unwrap();
        let actual = g.bind_simulation_history(root(1), &mut budget, &mut warm).unwrap();
        let mut cold = Reader::new();
        cold.revision = None;
        let expected = g.bind_simulation_history(root(1), &mut budget, &mut cold).unwrap();
        assert_eq!(field(&actual), field(&expected));
    }
    let mut windows = Vec::new();
    p.visit_visual_source_windows_in_range(Some((at(8), at(9))), |_, _, _, _, selected| {
        windows.push(selected)
    })
    .unwrap();
    assert_eq!(windows, vec![Some((origin(), at(9)))]);
    let empty = program(&[]).evaluate(at(1)).unwrap();
    assert!(Arc::ptr_eq(
        &empty,
        &empty
            .bind_simulation_history(root(3), &mut SimulationHistoryBudget::new(0), &mut warm)
            .unwrap()
    ));
}
