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
        assert_eq!(
            node.frame(),
            expected
                .to_frame_position(Rational::new(50, 1), FrameRounding::Floor)
                .unwrap()
                .frame
        );
        assert_eq!(
            node.execution_resolution(),
            Resolution { width: 21, height: 13 }
        );
        assert!(matches!(
            node.instance_path(),
            [PreparedVisualInstanceStep::Auxiliary(_)]
        ));
        self.frames.push(node.frame());
        let [TimelineRenderPlanElement::SolidColor(solid)] =
            node.evaluation().plan().elements.as_slice()
        else {
            panic!("solid child")
        };
        let color = solid.color;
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
