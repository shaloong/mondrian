use super::*;
use crate::{prepare_visual_range_closure, PreparedVisualNestedRange, TimelineEvaluationRequest};
use mondrian_core::{
    AssetId, Color, ColorFrameAlpha, ImageSampling, ProjectColorEnvironment, PropertyValue,
};
use mondrian_effects::{
    instantiate_effect_node,
    simulation_history::{
        SimulationHistoryBudget, SimulationHistoryReader, SimulationRevision, SimulationSource,
    },
    AuxiliaryFloatFrame, AuxiliaryPolicy, AuxiliaryResolution, EffectColorDomain,
    EffectFloatFrameView, EffectFrameExtent, EffectType, EffectValueFormat, EffectWorkingPrecision,
};
use mondrian_timeline::Clip;

fn evaluate(
    program: &Arc<PreparedVisualProgram>,
    call: PreparedVisualFrameInvocation<'_>,
) -> Result<PreparedVisualFrameEvaluation<()>, String> {
    assert!(matches!(call.target, PreparedVisualFrameTarget::Sequence));
    let plan = crate::evaluate_prepared_visual_program(
        program,
        TimelineEvaluationRequest::export(call.position),
    )
    .map_err(|e| e.to_string())?;
    let extent = EffectFrameExtent::new(call.resolution.width, call.resolution.height);
    let prepared = crate::timeline_temporal::prepare_timeline_temporal_execution(
        program,
        &plan,
        7,
        mondrian_effects::EffectExecutionContinuity::Discontinuous,
        extent,
        extent.full_frame_roi(),
        mondrian_core::ExecutionCancellationToken::new(),
    )
    .map_err(|e| e.to_string())?;
    Ok(PreparedVisualFrameEvaluation::new(prepared, ()))
}

struct SolidReader<'a> {
    consumer: SimulationConsumer<'a>,
    frames: Vec<i64>,
    pixel: [[f32; 4]; 1],
}

impl SimulationHistoryReader for SolidReader<'_> {
    type Error = String;
    fn revision(&mut self, _: SimulationSource) -> Result<Option<SimulationRevision>, String> {
        Ok(None)
    }
    fn check(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn read(&mut self, request: SimulationSample) -> Result<AuxiliaryFloatFrame<'_>, String> {
        if self.frames.is_empty() {
            let mut wrong = request;
            wrong.source.occurrence = SimulationOccurrence([99; 32]);
            assert!(self.consumer.prepare(wrong, evaluate).is_err());
            wrong = request;
            wrong.source.origin = TimelineTime::new(-1, 1).unwrap();
            assert!(self.consumer.prepare(wrong, evaluate).is_err());
        }
        let PreparedSimulationPicture::Frame { closure, time } =
            self.consumer.prepare(request, evaluate).map_err(|e| e.to_string())?
        else {
            panic!("sampleable child")
        };
        assert_eq!(closure.len(), 1);
        let node = closure.node(closure.root()).unwrap();
        let expected = request.time.checked_add(TimelineTime::new(6, 25).unwrap()).unwrap();
        assert_eq!(
            time.source_sample,
            Some(SourceSampleTarget::covering(expected))
        );
        // The sixth 120 Hz tick lands at 0.29 s, exactly field 29. It
        // belongs to frame 14 but must retain the exact field timestamp.
        let frame = expected.to_frame_position(Rational::new(50, 1), FrameRounding::Floor).unwrap();
        let position = if expected == TimelineTime::new(29, 100).unwrap() {
            expected.to_frame_position(Rational::new(100, 1), FrameRounding::Floor).unwrap()
        } else {
            frame
        };
        assert_eq!(node.position(), position);
        assert_eq!(
            node.execution_resolution(),
            Resolution { width: 21, height: 13 }
        );
        assert!(matches!(
            node.instance_path(),
            [PreparedVisualInstanceStep::Auxiliary(_)]
        ));
        self.frames.push(frame.frame);
        let [TimelineRenderPlanElement::SolidColor(solid)] =
            node.evaluation().plan().elements.as_slice()
        else {
            panic!("solid child")
        };
        let color = solid.color;
        assert_eq!(
            color,
            if frame.frame < 15 {
                Color::WHITE
            } else {
                Color::BLACK
            }
        );
        self.pixel[0] = [color.r, color.g, color.b, color.a];
        Ok(AuxiliaryFloatFrame::new(
            EffectFloatFrameView::new(
                EffectFrameExtent::new(1, 1),
                EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    ColorFrameAlpha::StraightCoverage,
                ),
                ImageSampling::UNIT_SQUARE,
                &self.pixel,
            ),
            AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
        ))
    }
}

#[test]
fn wave_world_history_replays_a_pinned_sequence_on_its_own_grid_before_the_selected_range() {
    let mut child = Sequence::new("ground");
    child.settings.frame_rate = Rational::new(50, 1);
    child.settings.resolution = Resolution { width: 21, height: 13 };
    for (start, color) in [(0, Color::WHITE), (15, Color::BLACK)] {
        child.video_tracks[0]
            .add_clip(
                Clip::new_solid_color(
                    AssetId::new(),
                    color,
                    TimelineTime::new(start, 50).unwrap(),
                    TimelineTime::new(15, 50).unwrap(),
                )
                .unwrap(),
            )
            .unwrap();
    }
    let mut root = Sequence::new("waves");
    root.settings.frame_rate = Rational::new(25, 1);
    root.settings.resolution = Resolution { width: 256, height: 256 };
    let mut clip = Clip::new_solid_color(
        AssetId::new(),
        Color::BLACK,
        TimelineTime::new(1, 5).unwrap(),
        TimelineTime::ONE,
    )
    .unwrap();
    let kind = EffectType::WaveWorld;
    let mut effect = instantiate_effect_node(kind.clone()).unwrap();
    effect
        .set_static_value_by_parameter(
            &kind.parameter_id("ground").unwrap(),
            PropertyValue::VisualSource(VisualSourceReference::Sequence {
                sequence_id: child.id,
                retime: VisualSourceRetime {
                    time_offset: TimelineTime::new(1, 25).unwrap(),
                    ..Default::default()
                },
            }),
        )
        .unwrap();
    effect
        .set_static_value_by_parameter(
            &kind.parameter_id("wave_strength").unwrap(),
            PropertyValue::Float(1.),
        )
        .unwrap();
    clip.add_effect_node(effect);
    root.video_tracks[0].add_clip(clip).unwrap();
    let now = TimelineTime::new(8, 25).unwrap();
    let range = prepare_visual_range_closure(
        &root,
        &[child],
        PreparedVisualNestedRange::Bounded { first: now, last: now },
        |s| PreparedVisualProgram::prepare(s).map(Arc::new).map_err(|e| e.to_string()),
    )
    .unwrap();
    let policy = PreparedVisualChildCanvasPolicy::Authored;
    let closure = range
        .prepare_frame_for_targets(
            FramePosition::new(8, root.time_base()),
            root.settings.resolution,
            root.settings
                .root_program_color_context(&ProjectColorEnvironment::default())
                .unwrap(),
            policy,
            evaluate,
        )
        .unwrap();
    let owner = closure.node(closure.root()).unwrap();
    let [TimelineRenderPlanElement::SolidColor(layer)] =
        owner.evaluation().plan().elements.as_slice()
    else {
        panic!("wave owner")
    };
    let graph = &layer.effect_graph;
    let occurrence = SimulationOccurrence([27; 32]);
    assert!(owner.needs_visual_simulation_history());
    let source = graph.simulation_sources(occurrence).next().unwrap();
    let mut input = SimulationVisualInput {
        owner,
        placement: Some(layer.placement),
        graph,
        request: SimulationSample {
            source,
            time: source.origin,
            field_extent: EffectFrameExtent::new(20, 20),
            available_bytes: 21 * 13 * 32 - 1,
        },
    };
    let grid = child_grid(&input, &range, policy);
    assert!(input.working_bytes(grid, true).is_err());
    input.request.available_bytes += 1;
    assert_eq!(input.working_bytes(grid, true).unwrap(), 21 * 13 * 32);
    let mut scratch = crate::TimelineCompositeScratch::default();
    let mut control = mondrian_effects::EffectProcessorControl::uncancelled();
    let transparent = input
        .register(
            None,
            grid,
            ImageSampling::UNIT_SQUARE,
            scratch.color_execution_mut(),
            &mut control,
        )
        .unwrap();
    assert_eq!(transparent.rgba_f32().data, vec![[0.; 4]; 21 * 13]);
    assert!(input
        .register(
            Some((transparent, owner.color_context().engine().clone())),
            Resolution { width: 20, height: 13 },
            ImageSampling::UNIT_SQUARE,
            scratch.color_execution_mut(),
            &mut control,
        )
        .is_err());
    assert!(SimulationConsumer::new(&range, owner, None, graph, occurrence, policy).is_err());
    let consumer = SimulationConsumer::new(
        &range,
        owner,
        Some(layer.placement),
        graph,
        occurrence,
        policy,
    )
    .unwrap();
    let mut reader = SolidReader { consumer, frames: Vec::new(), pixel: [[0.; 4]] };
    let bound = graph
        .bind_simulation_history(
            occurrence,
            &mut SimulationHistoryBudget::new(1 << 20),
            &mut reader,
        )
        .unwrap();
    assert!(!bound.needs_simulation_history());
    assert_eq!(reader.frames.len(), 15);
    assert_eq!(reader.frames.first(), Some(&12));
    assert_eq!(reader.frames.last(), Some(&17));
    assert!(reader.frames.contains(&15));
}

fn child_grid(
    input: &SimulationVisualInput<'_, ()>,
    range: &crate::PreparedVisualRangeClosure,
    policy: PreparedVisualChildCanvasPolicy,
) -> Resolution {
    let PreparedSimulationPicture::Frame { closure, .. } =
        input.prepare(range, policy, evaluate).unwrap()
    else {
        panic!("pinned child")
    };
    closure.node(closure.root()).unwrap().execution_resolution()
}

struct MapReader {
    frame: crate::CpuColorFrame,
    times: Vec<TimelineTime>,
    admissions: Vec<TimelineTime>,
    picture_live: bool,
    denied: Option<TimelineTime>,
    available: bool,
    canceled: bool,
    revision: u64,
}

impl SimulationPictureHost<()> for MapReader {
    type Error = String;
    fn invalid(reason: String) -> String {
        reason
    }
    fn check(&mut self) -> Result<(), String> {
        if self.canceled {
            Err("canceled".into())
        } else {
            Ok(())
        }
    }
    fn revision(
        &mut self,
        _: &PreparedVisualFrameNode<()>,
        reference: VisualSourceReference,
        admission_time: TimelineTime,
    ) -> Result<Option<SimulationRevision>, String> {
        assert!(!self.picture_live, "prior tap retained a working picture");
        self.admissions.push(admission_time);
        if !self.available || self.denied == Some(admission_time) {
            return Err("missing Asset".into());
        }
        Ok(Some(asset_simulation_revision((reference, self.revision))))
    }
    fn load(
        &mut self,
        _: &PreparedVisualFrameNode<()>,
        _: VisualSourceReference,
        admission_time: TimelineTime,
        sequence_time: TimelineTime,
        available: usize,
    ) -> Result<&crate::CpuColorFrame, String> {
        assert_eq!(self.admissions.last(), Some(&admission_time));
        assert!(available > 16);
        self.times.push(sequence_time);
        self.picture_live = true;
        Ok(&self.frame)
    }
    fn load_visual(
        &mut self,
        _: SimulationVisualInput<'_, ()>,
    ) -> Result<&crate::CpuColorFrame, String> {
        Err("unexpected non-Asset source".into())
    }
    fn release(&mut self) {
        self.picture_live = false;
    }
}

#[derive(Clone, Copy, PartialEq)]
enum EchoOrder {
    None,
    BeforeSimulation,
    AfterSimulation,
}

fn simulation_fixture(
    kind: EffectType,
    order: EchoOrder,
) -> (PreparedVisualFrameClosure<()>, MapReader) {
    let mut root = Sequence::new("water");
    root.settings.frame_rate = Rational::new(24, 1);
    root.settings.resolution = Resolution { width: 256, height: 256 };
    let mut clip = Clip::new_solid_color(
        AssetId::new(),
        Color::BLACK,
        TimelineTime::new(1, 4).unwrap(),
        TimelineTime::ONE,
    )
    .unwrap();
    let port = match kind {
        EffectType::WaveWorld => "ground",
        EffectType::Foam => "flow_map",
        EffectType::Shatter => "gradient_layer",
        _ => panic!("unexpected simulation"),
    };
    let mut effect = instantiate_effect_node(kind.clone()).unwrap();
    let asset = AssetId::new();
    effect
        .set_static_value_by_parameter(
            &kind.parameter_id(port).unwrap(),
            PropertyValue::VisualSource(VisualSourceReference::Asset {
                asset_id: asset,
                retime: VisualSourceRetime {
                    time_offset: TimelineTime::new(1, 8).unwrap(),
                    ..Default::default()
                },
            }),
        )
        .unwrap();
    let echo = || {
        let mut echo = instantiate_effect_node(EffectType::Echo).unwrap();
        echo.set_static_value_by_parameter(
            &EffectType::Echo.parameter_id("echo_time").unwrap(),
            PropertyValue::Float(-1.0 / 32.0),
        )
        .unwrap();
        echo
    };
    if order == EchoOrder::BeforeSimulation {
        // With a raw Source as stage zero, Echo reads directly from the
        // producer and creates no sampled graph. Force a real prefix here.
        clip.add_effect_node(instantiate_effect_node(EffectType::Invert).unwrap());
        clip.add_effect_node(echo());
    }
    clip.add_effect_node(effect);
    if order == EchoOrder::AfterSimulation {
        clip.add_effect_node(echo());
    }
    root.video_tracks[0].add_clip(clip).unwrap();
    let now = TimelineTime::new(7, 24).unwrap();
    let range = prepare_visual_range_closure(
        &root,
        &[],
        PreparedVisualNestedRange::Bounded { first: now, last: now },
        |s| PreparedVisualProgram::prepare(s).map(Arc::new).map_err(|e| e.to_string()),
    )
    .unwrap();
    let color = root
        .settings
        .root_program_color_context(&ProjectColorEnvironment::default())
        .unwrap();
    let closure = range
        .prepare_frame_for_targets(
            FramePosition::new(7, root.time_base()),
            root.settings.resolution,
            color.clone(),
            PreparedVisualChildCanvasPolicy::Authored,
            evaluate,
        )
        .unwrap();
    let reader = MapReader {
        frame: crate::CpuColorFrame::working(mondrian_core::WorkingRgbaF32Frame {
            width: 1,
            height: 1,
            sampling: ImageSampling::UNIT_SQUARE,
            alpha: ColorFrameAlpha::StraightCoverage,
            color_space: color.working_color_space(),
            data: vec![[1.; 4]],
        }),
        times: Vec::new(),
        admissions: Vec::new(),
        picture_live: false,
        denied: None,
        available: true,
        canceled: false,
        revision: 0,
    };
    (closure, reader)
}

#[test]
fn simulation_asset_binding_uses_clip_clock_and_revalidates_before_checkpoint_reuse() {
    let (closure, mut reader) = simulation_fixture(EffectType::WaveWorld, EchoOrder::None);
    let bind = |reader: &mut MapReader| closure.bind_simulations(1 << 22, reader);
    assert!(closure.bind_simulations(1, &mut reader).is_err());
    assert!(reader.times.is_empty());
    let (bound, held) = bind(&mut reader).unwrap().unwrap();
    assert!(held > 0);
    assert!(!bound.node(bound.root()).unwrap().needs_simulation_history());
    assert!(closure.node(closure.root()).unwrap().needs_simulation_history());
    // The adapter, not the graph, applies the extra 1/8 s authored offset.
    let times = (30..35).map(|tick| TimelineTime::new(tick, 120).unwrap()).collect::<Vec<_>>();
    assert_eq!(reader.times, times);
    reader.times.clear();
    bind(&mut reader).unwrap().unwrap();
    assert!(reader.times.is_empty());
    reader.available = false;
    assert_eq!(bind(&mut reader).unwrap_err(), "missing Asset");
    reader.available = true;
    reader.canceled = true;
    assert_eq!(bind(&mut reader).unwrap_err(), "canceled");
    reader.canceled = false;
    reader.revision += 1;
    bind(&mut reader).unwrap().unwrap();
    assert_eq!(reader.times, times);
}

fn simulation_batch(
    closure: &PreparedVisualFrameClosure<()>,
) -> &crate::TimelineTemporalDemandBatch {
    let [batch] = closure.node(closure.root()).unwrap().evaluation().temporal_batches() else {
        panic!("expected one extracted temporal batch");
    };
    batch
}

#[test]
fn temporal_asset_simulations_bind_every_live_tap_and_keep_the_frozen_demands() {
    let now = TimelineTime::new(1, 24).unwrap();
    let tap = TimelineTime::new(1, 96).unwrap();
    let display = TimelineTime::new(7, 24).unwrap();
    let earlier = TimelineTime::new(25, 96).unwrap();
    for kind in [EffectType::WaveWorld, EffectType::Foam, EffectType::Shatter] {
        let (closure, mut reader) = simulation_fixture(kind, EchoOrder::AfterSimulation);
        let original = simulation_batch(&closure);
        assert!(original.execution().needs_simulation_history());
        assert_eq!(original.auxiliary_demands().demands().len(), 2);
        assert!(closure.bind_simulations(1, &mut reader).is_err());
        assert!(reader.admissions.is_empty());
        reader.denied = Some(earlier);
        assert_eq!(
            closure.bind_simulations(1 << 28, &mut reader).unwrap_err(),
            "missing Asset"
        );
        assert!(original.execution().needs_simulation_history());
        reader.denied = None;
        reader.admissions.clear();
        let (bound, held) = closure.bind_simulations(1 << 28, &mut reader).unwrap().unwrap();
        assert!(held > 0);
        assert_eq!(reader.admissions, [earlier, display]);
        assert!(!reader.picture_live);
        let batch = simulation_batch(&bound);
        assert!(!batch.execution().needs_simulation_history());
        assert_eq!(batch.placement(), original.placement());
        assert!(std::ptr::eq(
            batch.source_demands(),
            original.source_demands()
        ));
        assert!(std::ptr::eq(
            batch.auxiliary_demands().demands(),
            original.auxiliary_demands().demands()
        ));
        assert!(Arc::ptr_eq(
            batch.graph(),
            batch.execution().graph_at(now).unwrap()
        ));
        for time in [now, tap] {
            let graph = batch.execution().graph_at(time).unwrap();
            let old = original.execution().graph_at(time).unwrap();
            assert!(old.needs_simulation_history());
            assert!(!graph.needs_simulation_history());
            assert_ne!(graph.semantic_fingerprint(), old.semantic_fingerprint());
        }
        assert!(bound.bind_simulations(1, &mut reader).unwrap().is_none());
        // A valid earlier tap cannot bypass the current consumer's proof,
        // even with warm simulation checkpoints for both instants.
        reader.denied = Some(display);
        assert_eq!(
            closure.bind_simulations(1 << 28, &mut reader).unwrap_err(),
            "missing Asset"
        );
        assert!(!reader.picture_live);
        assert!(original.execution().needs_simulation_history());
    }
}

#[test]
fn temporal_asset_simulations_skip_a_stage_downstream_of_the_tapped_prefix() {
    let (closure, mut reader) =
        simulation_fixture(EffectType::WaveWorld, EchoOrder::BeforeSimulation);
    let tap = TimelineTime::new(1, 96).unwrap();
    reader.denied = Some(TimelineTime::new(25, 96).unwrap());
    let (bound, _) = closure.bind_simulations(1 << 26, &mut reader).unwrap().unwrap();
    assert_eq!(reader.admissions, [TimelineTime::new(7, 24).unwrap()]);
    let batch = simulation_batch(&bound);
    assert!(!batch.execution().needs_simulation_history());
    assert_eq!(batch.auxiliary_demands().demands().len(), 1);
    assert!(Arc::ptr_eq(
        batch.execution().graph_at(tap).unwrap(),
        simulation_batch(&closure).execution().graph_at(tap).unwrap()
    ));
}
