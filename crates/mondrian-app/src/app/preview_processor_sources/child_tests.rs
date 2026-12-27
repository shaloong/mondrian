//! Frozen definitions are required by late Clip sources as well as Transitions.
use super::*;
use mondrian_core::{
    AssetId, Color, FramePosition, ProjectColorEnvironment, Rational, Resolution, TimelineTime,
    TimelineTimeRange,
};
use mondrian_effects::*;
use mondrian_timeline::{Clip, Sequence, VideoTransition};

#[derive(Debug)]
struct SourceDeclaration(bool);

impl EffectFloatProcessorFactory for SourceDeclaration {
    fn requires_input_service(&self) -> bool {
        self.0
    }
    fn alpha_contract(&self) -> EffectAlphaContract {
        EffectAlphaContract::STRAIGHT_COVERAGE
    }
    fn feedback_budget_bytes(&self) -> usize {
        0
    }
    fn storage(
        &self,
        _: EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<EffectFloatProcessorStorage> {
        EffectFloatProcessorStorage::new(0, 0)
    }
    fn prepare(
        &self,
        _: EffectFloatProcessorPreparation,
        _: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        panic!("capturing child definitions must not enter processor preparation or DSP")
    }
}

#[test]
fn clip_and_builtin_transition_sources_capture_only_required_frozen_child_definitions() {
    mondrian_core::ensure_mondrian_default_ocio_loaded().unwrap();
    for transition in [false, true] {
        for service in [false, true] {
            let mut child = Sequence::new("Original child definition");
            child.settings.frame_rate = Rational::new(3, 1);
            child.settings.resolution = Resolution { width: 7, height: 3 };
            child.video_tracks[0]
                .add_clip(
                    Clip::new_solid_color(
                        AssetId::new(),
                        Color { r: 0.5, g: 0.25, b: 2.0, a: 1.0 },
                        TimelineTime::ZERO,
                        TimelineTime::new(5, 1).unwrap(),
                    )
                    .unwrap(),
                )
                .unwrap();
            let mut root = Sequence::new("Late Clip source owner");
            root.settings.frame_rate = Rational::new(5, 1);
            root.settings.resolution = Resolution { width: 13, height: 5 };
            let kind =
                EffectType::External(format!("test.clip-source-declaration.{}", AssetId::new()));
            register_effect_definition(
                EffectDefinition::new(
                    kind.key(),
                    "Source declaration",
                    Default::default(),
                    EffectColorDomainContract::SCENE_LINEAR,
                )
                .with_execution_contract(EffectExecutionContract {
                    execution_modes: EffectExecutionModes::CPU_F32,
                    determinism: EffectDeterminism::Nondeterministic,
                    roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
                    ..EffectExecutionContract::IDENTITY
                })
                .with_custom_float_processor_factory(
                    Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
                    None,
                    EffectCachePolicy::Uncacheable,
                    Arc::new(SourceDeclaration(service)),
                ),
            )
            .unwrap();
            let mut clips = Vec::new();
            for index in 0..if transition { 2 } else { 1 } {
                let mut clip = Clip::new_nested_sequence(
                    child.id,
                    TimelineTime::new(index * 2, 1).unwrap(),
                    TimelineTime::new(if transition { 2 } else { 4 }, 1).unwrap(),
                    None,
                )
                .unwrap();
                clip.add_effect_node(EffectNode::new(kind.clone()));
                clips.push(clip.id);
                root.video_tracks[0].add_clip(clip).unwrap();
            }
            if transition {
                root.video_transitions.push(VideoTransition::cross_dissolve(
                    clips[0],
                    clips[1],
                    TimelineTimeRange::new(
                        TimelineTime::new(3, 2).unwrap(),
                        TimelineTime::new(1, 1).unwrap(),
                    )
                    .unwrap(),
                ));
            }
            let root_program = Arc::new(PreparedVisualProgram::prepare(&root).unwrap());
            let child_program = Arc::new(PreparedVisualProgram::prepare(&child).unwrap());
            let closure = mondrian_renderer::prepare_visual_frame_closure(
                mondrian_renderer::PreparedVisualFrameClosureRequest {
                    root_sequence: &root,
                    sequences: std::slice::from_ref(&child),
                    root_position: FramePosition::new(
                        if transition { 10 } else { 2 },
                        root.time_base(),
                    ),
                    root_resolution: root.settings.resolution,
                    root_color_context: root
                        .settings
                        .root_program_color_context(&ProjectColorEnvironment::default())
                        .unwrap(),
                    child_canvas_policy: PreparedVisualChildCanvasPolicy::Authored,
                },
                |sequence| {
                    Ok(if sequence.id == child.id {
                        child_program.clone()
                    } else {
                        root_program.clone()
                    })
                },
                |program, position, resolution, _, _| {
                    let extent = EffectFrameExtent::new(resolution.width, resolution.height);
                    let frame = mondrian_renderer::prepare_timeline_frame_execution_uncached(
                        program,
                        mondrian_renderer::TimelineFrameExecutionRequest::new(
                            mondrian_renderer::TimelineEvaluationRequest::preview(position, 1.0),
                            1,
                            EffectExecutionContinuity::Discontinuous,
                            extent,
                            extent.full_frame_roi(),
                            mondrian_core::ExecutionCancellationToken::new(),
                        ),
                    )
                    .map_err(|error| error.to_string())?;
                    Ok(mondrian_renderer::PreparedVisualFrameEvaluation::new(
                        frame,
                        (),
                    ))
                },
            )
            .unwrap();
            let definitions = PreviewProcessorSourceDefinitions::capture(
                &closure,
                PreparedVisualChildCanvasPolicy::Authored,
                |_| panic!("the original closure already owns the child Program"),
            )
            .unwrap();
            if service {
                let definitions = definitions.expect("late Clip source retains child definitions");
                assert!(Arc::ptr_eq(
                    &definitions.program(child.id).unwrap().unwrap(),
                    &child_program
                ));
                assert!(definitions.domains.iter().any(|domain| {
                    Arc::ptr_eq(&domain.program, &child_program)
                        && domain.resolution == child.settings.resolution
                }));
            } else {
                assert!(
                    definitions.is_none(),
                    "fully planned children need no late definition inventory"
                );
            }
        }
    }
}
