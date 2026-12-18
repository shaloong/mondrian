//! General through public authoring, the Preview renderer and Export.
//! Output-only, explicitly disconnected and actual authored Upstream variants.
use super::{app_host, fixture};
use app_host::app::product_action::{
    ProductAction, TimelineProductAction, TimelineTrimClipsPayload, TimelineTrimPayloadEdge,
    VisualEffectProductAction, VisualEffectSetParameterValuePayload,
};
use app_host::app::AppState;
use mondrian_core::automation::{ParameterValueWrite, PropertyValue};
use mondrian_core::timeline_data::PixelAspectRatio;
use mondrian_core::{
    Color, ColorFrameAlpha, ExecutionCancellationToken, FramePosition, ImageSampling, Rational,
    Resolution, TimelineTime,
};
use mondrian_effects::{
    EffectExecutionContinuity, EffectFrameExtent, EffectProcessorControl,
    EffectTemporalExecutionError,
};
use mondrian_renderer::{
    composite_timeline_elements_color_frame, CpuColorFrame, PreparedTimelineClipInputPlan,
    PreparedVisualProgramCache, TimelineCompositeElement, TimelineCompositeOptions,
    TimelineCompositeScratch, TimelineEffectColorRuntime, TimelineEvaluationRequest,
    TimelineFrameExecutionAuthority, TimelineFrameExecutionRequest,
    TimelineProcessorInputExecution, TimelineRenderPlanElement, TimelineSolidColorLayer,
    TimelineTemporalDemandBatch,
};
use mondrian_timeline::{EffectImageInput, EffectImageInputSource};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputMode {
    OutputOnly,
    Disconnected,
    Upstream,
}

pub(super) fn run() {
    run_with_connections(InputMode::OutputOnly);
}

pub(super) fn run_disconnected() {
    run_with_connections(InputMode::Disconnected);
}

pub(super) fn run_upstream() {
    run_with_connections(InputMode::Upstream);
}

fn run_with_connections(mode: InputMode) {
    let app_data = std::env::var_os("MONDRIAN_OPENFX_GENERAL_APP_DATA")
        .expect("owned native lab must isolate the normal library's application data");
    assert_eq!(std::env::var_os("APPDATA"), Some(app_data.clone()));
    assert!(std::path::Path::new(&app_data).is_dir());
    let (helper, inspection, plugin, description) = fixture::selected(super::describe_public);
    assert_eq!(
        description.clips.len(),
        match mode {
            InputMode::OutputOnly => 1,
            InputMode::Disconnected => 2,
            InputMode::Upstream => 5,
        }
    );
    assert_eq!(description.clips[0].name, "Output");
    if mode == InputMode::Disconnected {
        assert_eq!(description.clips[1].name, "Source");
        assert!(description.clips[1].optional);
    }
    let kind = app_host::openfx_effect::register_selected_openfx_version(
        &helper,
        &inspection,
        &plugin,
        app_host::openfx_host::OpenFxContext::General,
    )
    .expect("production General schema admission");
    assert!(kind.key().starts_with("openfx.general."));

    let directory = tempfile::tempdir().unwrap();
    let mut state = AppState::new();
    let rate = Rational::new(30_000, 1_001);
    let grid = Rational::new(rate.den, rate.num);
    let first = 7;
    let end = first + 12;
    state
        .create_new_project_with_settings_at(
            directory.path().join("general.mdp"),
            "General source-free",
            mondrian_timeline::SequenceSettings {
                resolution: Resolution {
                    width: mondrian_timeline::SequenceSettings::MIN_WIDTH + 1,
                    height: mondrian_timeline::SequenceSettings::MIN_HEIGHT + 3,
                },
                frame_rate: rate,
                pixel_aspect_ratio: PixelAspectRatio::Square,
                ..Default::default()
            },
            mondrian_core::ProjectColorEnvironment::default(),
            mondrian_core::ProjectSettings::default(),
        )
        .unwrap();
    let track = state.active_sequence().unwrap().video_tracks[0].id;
    let clip_id = state
        .create_solid_color_on_video_track_with_color(
            track,
            Some(first),
            mondrian_timeline::ClipOverlapMode::Overwrite,
            Color { r: 0.125, g: 0.75, b: 0.5, a: 1. },
        )
        .unwrap();
    state
        .dispatch_action(
            ProductAction::Timeline(TimelineProductAction::TrimClips(TimelineTrimClipsPayload {
                clip_ids: vec![clip_id],
                edge: TimelineTrimPayloadEdge::Out,
                position: FramePosition::new(end, grid),
            }))
            .into_external_action(),
        )
        .unwrap();
    state.add_effect_to_clip(clip_id, kind).unwrap();
    let effect = state.active_sequence().unwrap().find_clip(clip_id).unwrap().effects[0].clone();
    let effect_id = effect.id;
    if mode != InputMode::OutputOnly {
        // Deliberately differs from the native descriptor's port order.
        let connections = if mode == InputMode::Upstream {
            ["Detail", "Backdrop", "Foreground"]
                .map(|port| EffectImageInput {
                    port: port.into(),
                    source: EffectImageInputSource::Upstream,
                })
                .into()
        } else {
            vec![]
        };
        let blocked = |state: &AppState| {
            let program =
                mondrian_renderer::PreparedVisualProgram::prepare(state.active_sequence().unwrap())
                    .unwrap();
            assert_eq!(
                program.blockers().len(),
                1,
                "no inferred image-input intent"
            );
        };
        blocked(&state);
        assert!(state
            .set_clip_effect_image_inputs(clip_id, effect_id, Some(connections.clone()))
            .unwrap());
        assert!(!state
            .set_clip_effect_image_inputs(clip_id, effect_id, Some(connections.clone()))
            .unwrap());
        assert!(mondrian_renderer::PreparedVisualProgram::prepare(
            state.active_sequence().unwrap()
        )
        .unwrap()
        .blockers()
        .is_empty());
        assert!(state.undo_timeline().unwrap());
        assert!(state
            .active_sequence()
            .unwrap()
            .find_clip(clip_id)
            .unwrap()
            .image_inputs_for_effect(effect_id)
            .is_none());
        blocked(&state);
        assert!(state.redo_timeline().unwrap());
        assert_eq!(
            state
                .active_sequence()
                .unwrap()
                .find_clip(clip_id)
                .unwrap()
                .image_inputs_for_effect(effect_id),
            Some(connections.as_slice())
        );
    }
    let parameter = effect
        .properties
        .iter()
        .find(|(_, property)| matches!(property.static_value(), PropertyValue::Double(_)))
        .expect("General Transition is an ordinary authored parameter")
        .1
        .address();
    let write = |state: &mut AppState, value| {
        state
            .dispatch_action(
                ProductAction::VisualEffect(VisualEffectProductAction::SetParameterValue(
                    Box::new(VisualEffectSetParameterValuePayload {
                        clip_id,
                        effect_id,
                        write: ParameterValueWrite::Value {
                            parameter: parameter.clone(),
                            value: PropertyValue::Double(value),
                        },
                    }),
                ))
                .into_external_action(),
            )
            .unwrap();
    };
    let mut scratch = TimelineCompositeScratch::default();
    let mut programs = PreparedVisualProgramCache::default();
    let render = |state: &AppState,
                  authored: f64,
                  scratch: &mut TimelineCompositeScratch,
                  programs: &mut PreparedVisualProgramCache| {
        let sequence = state.active_sequence().unwrap();
        let clip = sequence.find_clip(clip_id).unwrap();
        let before = serde_json::to_value(&clip.effects).unwrap();
        let target = sequence.settings.resolution;
        let environment = mondrian_core::ProjectColorEnvironment::default();
        let color = sequence.settings.root_program_color_context(&environment).unwrap();
        let sampling = ImageSampling::new(
            sequence.settings.pixel_aspect_ratio.exact_ratio().unwrap(),
            [Rational::new(1, 1); 2],
        )
        .unwrap();
        let range = mondrian_export::preset::TimelineExportRange::WorkArea {
            start_frame: first,
            end_frame_exclusive: end,
        };
        let dependencies =
            mondrian_export::prepare_timeline_export_dependencies(sequence, &[], range, false)
                .unwrap();
        let export = mondrian_export::preset::TimelineExportSnapshot::captured(
            environment.clone(),
            sequence.clone(),
            vec![],
            HashMap::new(),
            range,
            dependencies.execution_snapshot().clone(),
        );
        let program = programs.prepare(sequence).unwrap();
        let mut retained = None;
        let mut invocation = 0;
        for (step, frame) in [first, first + 3, first + 1, first + 3].into_iter().enumerate() {
            let evaluation =
                TimelineEvaluationRequest::preview(FramePosition::new(frame, grid), 1.);
            let plan = scratch.evaluate_prepared_visual_program(&program, evaluation).unwrap();
            let [TimelineRenderPlanElement::SolidColor(layer)] = plan.elements.as_slice() else {
                panic!("original Clip must lower into one Solid-color plan");
            };
            assert_eq!(layer.placement.clip_id, clip_id);
            assert!(!layer.effect_graph.requires_source_image());
            assert_eq!(
                layer.effect_graph.requires_processor_input_service(),
                mode == InputMode::Upstream
            );
            let extent = EffectFrameExtent::new(target.width, target.height);
            let owner = TimelineFrameExecutionRequest::new(
                evaluation,
                step as u64 + 1,
                EffectExecutionContinuity::Discontinuous,
                extent,
                extent.full_frame_roi(),
                ExecutionCancellationToken::new(),
            );
            let scope = (mode == InputMode::Upstream).then(|| {
                Arc::new(program.clip_processor_input_plan(layer.placement, &owner).unwrap())
            });
            // This is the renderer's public delivery adapter. The original
            // compiler owns the graph, placement, transform and frame clock.
            let elements = [TimelineCompositeElement::SolidColor(
                TimelineSolidColorLayer {
                    color: layer.color,
                    opacity: layer.opacity,
                    blend_mode: layer.blend_mode,
                    transform: layer.transform,
                    effect_graph: layer.effect_graph.clone(),
                    frame_seed: layer.frame_seed,
                    processor_input_plan: scope.clone(),
                },
            )];
            let mut control = EffectProcessorControl::uncancelled();
            let mut run = |control: &mut EffectProcessorControl<'_>| {
                composite_timeline_elements_color_frame(
                    target.width,
                    target.height,
                    &elements,
                    TimelineCompositeOptions::default(),
                    TimelineEffectColorRuntime::new(
                        color.engine(),
                        color.working_color_space(),
                        sampling,
                    ),
                    scratch,
                    control,
                )
            };
            let output = if let Some(scope) = &scope {
                let mut fetch =
                    |selected: &PreparedTimelineClipInputPlan,
                     batch: &TimelineTemporalDemandBatch,
                     _: Option<&CpuColorFrame>,
                     space,
                     admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
                     control: &mut EffectProcessorControl<'_>| {
                        selected.prepare_sources(
                            batch,
                            space,
                            &mut |_, _| panic!("Solid uses the original host source producer"),
                            admit,
                            control,
                        )
                    };
                let authority = TimelineFrameExecutionAuthority::new(
                    owner.generation(),
                    owner.continuity(),
                    owner.cancellation().clone(),
                );
                let mut inputs = TimelineProcessorInputExecution::new(authority, &mut fetch);
                inputs
                    .with_clip_inputs(scope, None, color.working_color_space(), &mut control, run)
                    .unwrap()
                    .unwrap()
            } else {
                run(&mut control).unwrap()
            };
            let time = clip
                .timeline_to_clip_time(
                    TimelineTime::from_frame_position(FramePosition::new(frame, grid)).unwrap(),
                )
                .unwrap()
                .to_f64()
                * rate.to_f64();
            let expected = if mode == InputMode::Upstream {
                let scale = (6. * (1. + authored)) as f32 * 0.6;
                [
                    layer.color.r * scale,
                    layer.color.g * scale,
                    layer.color.b * scale,
                    0.6,
                ]
            } else {
                [
                    (2. + authored) as f32 * 0.4,
                    (-1. + time / 16.) as f32 * 0.4,
                    3. * 0.4,
                    0.4,
                ]
            };
            let working = output.rgba_f32();
            assert_eq!(working.alpha, ColorFrameAlpha::PremultipliedFloat);
            assert_eq!(working.sampling, sampling);
            assert_eq!(working.data.len(), (target.width * target.height) as usize);
            for pixel in &working.data {
                for (actual, expected) in pixel.iter().zip(expected) {
                    assert!(
                        (actual - expected).abs() < 1e-6,
                        "{pixel:?} != {expected:?}"
                    );
                }
            }
            let feedback = control.take_feedback().unwrap();
            assert_eq!(
                feedback.iter().count(),
                1,
                "one real native instance feedback"
            );
            let receipt = feedback.iter().next().unwrap();
            assert_eq!(receipt.occurrence_id(), effect_id.into());
            let owner = (
                receipt.feedback.owner,
                receipt.feedback.snapshot.native_owner(),
            );
            assert_eq!(*retained.get_or_insert(owner), owner);
            assert!(receipt.feedback.snapshot.invocation() > invocation);
            invocation = receipt.feedback.snapshot.invocation();
            assert_eq!(
                scratch.effect_execution_diagnostics().processor_instances,
                1
            );
            if frame == first + 1 {
                let exported =
                    mondrian_export::queue::export_visual_frame_validation(&export, frame, target)
                        .unwrap();
                assert_eq!(
                    output, exported.working_frame,
                    "Preview-renderer/Export working pixels"
                );
            }
        }
        assert_eq!(serde_json::to_value(&clip.effects).unwrap(), before);
        retained.unwrap()
    };
    write(&mut state, 0.5);
    let owner = render(&state, 0.5, &mut scratch, &mut programs);
    write(&mut state, 0.875);
    assert_eq!(render(&state, 0.875, &mut scratch, &mut programs), owner);
    assert!(state.undo_timeline().unwrap());
    assert_eq!(render(&state, 0.5, &mut scratch, &mut programs), owner);
    assert!(state.redo_timeline().unwrap());
    assert_eq!(render(&state, 0.875, &mut scratch, &mut programs), owner);
    let before = serde_json::to_value(state.active_sequence().unwrap().find_clip(clip_id)).unwrap();
    let saved = directory.path().join("reopened.mdp");
    state.save_project_file_as(saved.clone()).unwrap();
    drop(scratch);
    state.close_project().unwrap();
    drop(state);
    let mut reopened = AppState::new();
    reopened.open_project_file(saved).unwrap();
    assert_eq!(
        serde_json::to_value(reopened.active_sequence().unwrap().find_clip(clip_id)).unwrap(),
        before,
    );
    let mut scratch = TimelineCompositeScratch::default();
    assert_ne!(render(&reopened, 0.875, &mut scratch, &mut programs), owner);
    drop(scratch);
    reopened.close_project().unwrap();
}
