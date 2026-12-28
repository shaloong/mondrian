use super::*;
use crate::app::preview_frame_store::{MediaWorkReservationAdmission, PreviewFrameStoreAdapter};

use mondrian_core::{
    effect_data::{EffectNode, EffectType},
    ExecutionCancellationToken, FramePosition, ImageSampling, Rational, Resolution,
    SourceSampleTarget, TimeScale, TimelineTime, WorkingColorSpace,
};
use mondrian_effects::{
    EffectCachePolicy, EffectColorDomainContract, EffectDefinition, EffectExecutionContinuity,
    EffectExecutionContract, EffectExecutionModes, EffectFrameExtent, EffectRoiPropagation,
    EffectTemporalExecutionRequest, EffectTemporalFrameProvider,
};
use mondrian_renderer::{
    PreparedVisualProgram, TimelineEvaluationRequest, TimelineFrameExecutionRequest,
    TimelineRenderPlanElement,
};

#[path = "preview_processor_named_sources_tests.rs"]
mod named;

#[test]
fn source_transport_retries_the_same_request_until_disconnect() {
    let fixture = source_scope_fixture();
    let work = PreviewProcessorSourceWork::from_bindings(
        fixture.policy,
        [(fixture.original, fixture.key.clone())],
    );
    let scope = PreviewProcessorFeedbackScope {
        key: None,
        generation: 1,
        epoch: mondrian_playback::PlaybackEngine::default().snapshot().epoch,
    };
    let mut addresses = Vec::new();
    let mut publish = |request: Box<PreviewProcessorSourceRequest>| {
        assert!(request.is_active());
        addresses.push(std::ptr::from_ref(request.as_ref()));
        if addresses.len() < 3 {
            Err(mpsc::TrySendError::Full(request))
        } else {
            Err(mpsc::TrySendError::Disconnected(request))
        }
    };
    let result = PreviewProcessorSourceClient::new(scope, &work, &mut publish).fetch(
        vec![fixture.key],
        None,
        &mut EffectProcessorControl::uncancelled(),
    );
    assert!(matches!(
        result,
        Err(EffectTemporalExecutionError::CustomProcessor(
            mondrian_effects::EffectExecutionError::InputUnavailable { ref reason }
        )) if reason.contains("transport disconnected")
    ));
    assert_eq!(addresses.len(), 3);
    assert!(addresses.iter().all(|&address| address == addresses[0]));
}

#[test]
fn expired_media_and_title_waits_refuse_before_transport_publication() {
    let fixture = source_scope_fixture();
    let work = PreviewProcessorSourceWork::from_bindings(
        fixture.policy,
        [(fixture.original.clone(), fixture.key.clone())],
    );
    let published = std::cell::Cell::new(0);
    let mut publish = |request: Box<PreviewProcessorSourceRequest>| {
        published.set(published.get() + 1);
        Err(mpsc::TrySendError::Disconnected(request))
    };
    let epoch = mondrian_playback::PlaybackEngine::default().snapshot().epoch;
    let mut client = PreviewProcessorSourceClient::new(
        PreviewProcessorFeedbackScope { key: None, generation: 1, epoch },
        &work,
        &mut publish,
    );
    let media = client.fetch(
        vec![fixture.key.clone()],
        Some(Instant::now()),
        &mut EffectProcessorControl::uncancelled(),
    );
    assert!(matches!(media, Err(EffectTemporalExecutionError::Canceled)));
    let size = Resolution { width: 1, height: 1 };
    let request = PreviewTitleRasterRequest {
        title: mondrian_core::BasicTitle::new(
            "Expired",
            mondrian_core::default_basic_title_font_family(),
        )
        .unwrap()
        .evaluate(TimelineTime::ZERO)
        .unwrap(),
        author_resolution: size,
        sampled_resolution: size,
        title_safe_margin: 0.2,
        sample_aspect_ratio: mondrian_core::SampleAspectRatio::SQUARE,
        working_color_space: WorkingColorSpace::LinearRec709,
    };
    let title = client.fetch_title(
        request,
        Some(Instant::now()),
        &mut EffectProcessorControl::uncancelled(),
    );
    assert!(matches!(title, Err(EffectTemporalExecutionError::Canceled)));
    assert_eq!(
        published.get(),
        0,
        "expired input cannot start or wait for a producer"
    );
}

#[test]
fn source_wait_canceled_in_a_media_poll_admits_no_further_work_or_reply() {
    use super::super::preview_timeline_execution::PreviewTimelineMediaWait;

    let fixture = source_scope_fixture();
    let mut next = fixture.key.clone();
    next.decode = next
        .decode
        .at_source_sample(SourceSampleTarget::covering(
            TimelineTime::new(1, 1).unwrap(),
        ))
        .unwrap();
    let epoch = mondrian_playback::PlaybackEngine::default().snapshot().epoch;

    for outcome in [
        PreviewTimelineMediaFrame::Pending { wait: PreviewTimelineMediaWait::Producer },
        PreviewTimelineMediaFrame::Unavailable {
            reason: PreviewUnavailability::failed(
                PreviewOutputStage::MediaDecode,
                "producer failed during cancellation",
            ),
        },
    ] {
        let active = Arc::new(AtomicBool::new(true));
        let mut owner = Some(SourceWaitOwner(Arc::clone(&active)));
        let mut outcome = Some(outcome);
        let (reply, receiver) = mpsc::sync_channel(1);
        let mut request = PreviewProcessorSourceRequest {
            scope: PreviewProcessorFeedbackScope { key: None, generation: 1, epoch },
            policy: fixture.policy,
            demand: PreviewProcessorSourceDemand::Media {
                keys: vec![fixture.key.clone(), next.clone()],
                ready: vec![None, None],
                reply,
            },
            active,
            retry_admission: false,
        };
        assert!(request.poll(
            |key, _| {
                assert_eq!(
                    key, &fixture.key,
                    "an expired batch must not admit its next input"
                );
                drop(owner.take().unwrap());
                outcome.take().unwrap()
            },
            |_| panic!("media control must not dispatch a title"),
            |_| panic!("media control must not request title geometry"),
        ));
        assert!(!request.is_active());
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
    }
}

#[test]
fn source_wait_publishes_the_earliest_owner_deadline() {
    let fixture = source_scope_fixture();
    let mut policy = fixture.policy;
    let first = Instant::now() + Duration::from_secs(60);
    let later = first + Duration::from_secs(1);
    let epoch = mondrian_playback::PlaybackEngine::default().snapshot().epoch;
    let mut observed = Vec::new();
    for (preview, fetch, invocation) in [
        (Some(first), Some(later), Some(later)),
        (Some(later), Some(first), Some(later)),
        (Some(later), Some(later), Some(first)),
        (None, None, Some(first)),
        (None, None, None),
    ] {
        policy.deadline = preview;
        let work = PreviewProcessorSourceWork::from_bindings(
            policy,
            [(fixture.original.clone(), fixture.key.clone())],
        );
        let mut publish = |request: Box<PreviewProcessorSourceRequest>| {
            observed.push(request.policy.deadline);
            Err(mpsc::TrySendError::Disconnected(request))
        };
        let mut client = PreviewProcessorSourceClient::new(
            PreviewProcessorFeedbackScope { key: None, generation: 1, epoch },
            &work,
            &mut publish,
        );
        let mut control = EffectProcessorControl::uncancelled();
        control.bind_observation(mondrian_effects::EffectProcessorObservation {
            sink: None,
            deadline: invocation,
        });
        assert!(matches!(
            client.fetch(vec![fixture.key.clone()], fetch, &mut control),
            Err(EffectTemporalExecutionError::CustomProcessor(
                mondrian_effects::EffectExecutionError::InputUnavailable { .. }
            ))
        ));
    }
    assert_eq!(
        observed,
        [Some(first), Some(first), Some(first), Some(first), None]
    );
}

#[test]
fn retired_source_wait_does_not_consume_queued_producer_reply() {
    let fixture = source_scope_fixture();
    let work = PreviewProcessorSourceWork::from_bindings(
        fixture.policy,
        [(fixture.original, fixture.key.clone())],
    );
    let pending = std::cell::RefCell::new(None);
    let mut publish = |request: Box<PreviewProcessorSourceRequest>| {
        assert!(pending.replace(Some(request)).is_none());
        Ok(())
    };
    let epoch = mondrian_playback::PlaybackEngine::default().snapshot().epoch;
    let mut client = PreviewProcessorSourceClient::new(
        PreviewProcessorFeedbackScope { key: None, generation: 1, epoch },
        &work,
        &mut publish,
    );
    let mut retired = false;
    let mut checkpoint = || {
        if retired {
            return Some(mondrian_effects::EffectProcessorStopReason::Canceled);
        }
        if let Some(request) = pending.borrow_mut().take() {
            let PreviewProcessorSourceDemand::Media { reply, .. } = request.demand else {
                panic!("expected a media dependency");
            };
            reply
                .try_send(Err(PreviewUnavailability::failed(
                    PreviewOutputStage::MediaDecode,
                    "producer failed after the last live checkpoint",
                )))
                .unwrap();
            // Retire after the current checkpoint has observed a live owner,
            // with the reply ready for the waiting invocation.
            retired = true;
        }
        None
    };
    let result = client.fetch(
        vec![fixture.key],
        None,
        &mut EffectProcessorControl::new(&mut checkpoint),
    );
    assert!(retired, "the producer must have replied");
    assert!(matches!(
        result,
        Err(EffectTemporalExecutionError::Canceled)
    ));
}

struct SourceScopeFixture {
    _file: tempfile::NamedTempFile,
    sequence: mondrian_timeline::Sequence,
    program: Arc<PreparedVisualProgram>,
    owner: TimelineFrameExecutionRequest,
    media: mondrian_renderer::TimelineMediaPlan,
    original: Arc<PreparedTimelineClipInputPlan>,
    key: MediaPreviewKey,
    policy: PreviewMediaWorkPolicy,
}

fn source_scope_fixture() -> SourceScopeFixture {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), b"frozen source identity").unwrap();
    let path = file.path().canonicalize().unwrap();
    let resolution = Resolution { width: 1, height: 1 };
    let mut key = MediaPreviewKey::test_cpu(
        path.clone(),
        mondrian_media::MediaFileFingerprint::capture(&path),
        TimelineTime::new(2, 1).unwrap(),
        resolution,
        mondrian_media::PreviewSourceColorContract::automatic(
            mondrian_core::ColorSpace::Rec709,
            mondrian_media::DecodedVideoRange::Full,
        ),
    );
    key.original_picture = Some(crate::app::preview_access_mode::PreviewPictureSource {
        fingerprint: mondrian_media::MediaFileFingerprint::capture(&path),
        video_stream_index: 7,
        extent: Some(mondrian_timeline::PictureSourceExtent::TimelineRange(
            mondrian_core::TimelineTimeRange::new(
                TimelineTime::ZERO,
                TimelineTime::new(7, 3).unwrap(),
            )
            .unwrap(),
        )),
    });
    key.decode = key
        .decode
        .at_source_sample(SourceSampleTarget::strict_predecessor(
            TimelineTime::new(2, 1).unwrap(),
        ))
        .unwrap();
    let kind = EffectType::External(format!(
        "test.preview-source-origin.{}",
        mondrian_core::EffectId::new()
    ));
    mondrian_effects::register_effect_definition(
        EffectDefinition::new(
            kind.key(),
            "Waiting source consumer",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
            ..EffectExecutionContract::IDENTITY
        })
        .with_custom_float_render_backend(
            Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
            None,
            EffectCachePolicy::Deterministic,
            Arc::new(|_, _, _| panic!("source preparation cannot execute the waiting processor")),
        ),
    )
    .unwrap();
    let mut clip = mondrian_timeline::Clip::new(
        key.asset_id,
        TimelineTime::new(1, 2).unwrap(),
        TimelineTime::new(1, 1).unwrap(),
    )
    .unwrap();
    clip.clip_time_in = TimelineTime::ZERO;
    clip.set_constant_source_time_map(
        TimelineTime::new(2, 1).unwrap(),
        TimeScale::new(-2, 1).unwrap(),
    )
    .unwrap();
    clip.add_effect_node(EffectNode::new(kind));
    let mut track = mondrian_timeline::Track::new_video("Original source");
    track.add_clip(clip).unwrap();
    let mut sequence = mondrian_timeline::Sequence::new("Historical input origin");
    sequence.settings.frame_rate = Rational::new(16, 1);
    sequence.settings.resolution = resolution;
    sequence.settings.color.working_color_space = WorkingColorSpace::LinearRec709;
    sequence.settings.color.input.auto_tone_map_media = false;
    sequence.video_tracks.clear();
    sequence.video_tracks.push(track);
    let program = Arc::new(PreparedVisualProgram::prepare(&sequence).unwrap());
    let evaluation = TimelineEvaluationRequest::export(FramePosition::new(8, Rational::new(1, 16)));
    let plan = mondrian_renderer::evaluate_prepared_visual_program(&program, evaluation).unwrap();
    let TimelineRenderPlanElement::Media(media) = &plan.elements[0] else {
        panic!("file-backed Clip")
    };
    let extent = EffectFrameExtent::new(resolution.width, resolution.height);
    let cancel = ExecutionCancellationToken::new();
    let owner = TimelineFrameExecutionRequest::new(
        evaluation,
        7,
        EffectExecutionContinuity::Discontinuous,
        extent,
        extent.full_frame_roi(),
        cancel.clone(),
    );
    let original = Arc::new(program.clip_processor_input_plan(media.placement, &owner).unwrap());
    let policy = PreviewMediaWorkPolicy {
        intent: super::super::preview_access_mode::MediaPreviewRequestIntent::Prefetch,
        access_mode: mondrian_media::PreviewDecodeAccessMode::RandomAccessStillFrame,
        deadline: Some(Instant::now() + Duration::from_secs(30)),
        demand_identity: None,
        direction: mondrian_media::PreviewPlaybackDirection::Forward,
    };
    SourceScopeFixture {
        _file: file,
        sequence,
        program,
        owner,
        media: media.clone(),
        original,
        key,
        policy,
    }
}

#[derive(Debug)]
struct NamedRecipeDeclaration;
impl mondrian_effects::EffectFloatProcessorFactory for NamedRecipeDeclaration {
    fn feedback_budget_bytes(&self) -> usize {
        0
    }
    fn input_role(&self) -> mondrian_effects::EffectFloatProcessorInputRole {
        mondrian_effects::EffectFloatProcessorInputRole::NamedImages(
            std::num::NonZeroU16::new(2).unwrap(),
        )
    }
    fn occurrence_kind(&self) -> mondrian_effects::EffectProcessorOccurrenceKind {
        mondrian_effects::EffectProcessorOccurrenceKind::VideoTransition
    }
    fn requires_input_service(&self) -> bool {
        true
    }
    fn alpha_contract(&self) -> mondrian_effects::EffectAlphaContract {
        mondrian_effects::EffectAlphaContract::NATIVE_FLOAT
    }
    fn storage(
        &self,
        _: mondrian_effects::EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<mondrian_effects::EffectFloatProcessorStorage> {
        mondrian_effects::EffectFloatProcessorStorage::new(
            std::mem::size_of::<Self>(),
            std::mem::size_of::<Self>(),
        )
    }
    fn prepare(
        &self,
        _: mondrian_effects::EffectFloatProcessorPreparation,
        _: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn mondrian_effects::EffectFloatProcessorInstance>> {
        panic!("source metadata cannot prepare a processor or run DSP")
    }
}

#[test]
fn node_scoped_source_consumer_keeps_duplicate_instances_and_refuses_foreign_nodes() {
    use mondrian_core::ProjectColorEnvironment;
    use mondrian_effects::EffectGraphExecutionBudget;
    use mondrian_renderer::{
        PreparedVisualChildCanvasPolicy, PreparedVisualFrameClosureRequest,
        PreparedVisualFrameEvaluation, TimelineCompositeScratch, TimelineProcessorSources,
    };
    use mondrian_timeline::{Clip, Sequence, Track};

    let raw = source_scope_fixture();
    let mut root = Sequence::new("duplicate original source nodes");
    root.settings.frame_rate = Rational::new(16, 1);
    root.settings.resolution = raw.sequence.settings.resolution;
    root.video_tracks.clear();
    let color = root
        .settings
        .root_program_color_context(&ProjectColorEnvironment::default())
        .unwrap();
    let mut child = raw.sequence.clone();
    child.settings.color.working_color_space = color.working_color_space();
    let position = FramePosition::new(8, root.time_base());
    for label in ["first original instance", "second original instance"] {
        let mut track = Track::new_video(label);
        track
            .add_clip(
                Clip::new_nested_sequence(
                    child.id,
                    TimelineTime::ZERO,
                    TimelineTime::new(2, 1).unwrap(),
                    None,
                )
                .unwrap(),
            )
            .unwrap();
        root.video_tracks.push(track);
    }
    let programs = [&root, &child]
        .into_iter()
        .map(|sequence| {
            (
                sequence.id,
                Arc::new(PreparedVisualProgram::prepare(sequence).unwrap()),
            )
        })
        .collect::<std::collections::HashMap<_, _>>();
    let mut scratch = TimelineCompositeScratch::default();
    let closure = mondrian_renderer::prepare_visual_frame_closure(
        PreparedVisualFrameClosureRequest {
            root_sequence: &root,
            sequences: std::slice::from_ref(&child),
            root_position: position,
            root_resolution: root.settings.resolution,
            root_color_context: color,
            child_canvas_policy: PreparedVisualChildCanvasPolicy::Authored,
        },
        |sequence| Ok(programs[&sequence.id].clone()),
        |program, position, resolution, _, _| {
            let extent = EffectFrameExtent::new(resolution.width, resolution.height);
            let owner = TimelineFrameExecutionRequest::new(
                TimelineEvaluationRequest::analysis(position),
                raw.owner.generation(),
                raw.owner.continuity(),
                extent,
                extent.full_frame_roi(),
                raw.owner.cancellation().clone(),
            );
            let frame = scratch
                .prepare_timeline_frame_execution(program, owner)
                .map_err(|e| e.to_string())?;
            Ok(PreparedVisualFrameEvaluation::new(frame, ()))
        },
    )
    .unwrap()
    .try_map_payload(|node, _| {
        PreparedTimelinePreviewEffectRoutes::prepare(
            node.evaluation().plan(),
            node.evaluation().execution_request().frame_extent(),
            EffectGraphExecutionBudget::new(0, 0, 0, 0, 0),
            &mut scratch,
            |_| None,
        )
    })
    .unwrap();
    let closure = Arc::new(closure);
    let nodes = closure
        .nodes()
        .iter()
        .filter(|node| node.sequence_id() == child.id)
        .collect::<Vec<_>>();
    assert_eq!(nodes.len(), root.video_tracks.len());
    assert!(Arc::ptr_eq(nodes[0].program(), nodes[1].program()));
    let plans = nodes
        .iter()
        .map(|node| {
            let TimelineRenderPlanElement::Media(media) = &node.evaluation().plan().elements[0]
            else {
                panic!("original Media")
            };
            Arc::new(
                node.program()
                    .clip_processor_input_plan(
                        media.placement,
                        node.evaluation().execution_request(),
                    )
                    .unwrap(),
            )
        })
        .collect::<Vec<_>>();
    assert!(
        plans[0].shares_frame_origin(&plans[1]),
        "semantic frame membership alone cannot select an instance"
    );
    let mut first = raw.key.clone();
    first.preparation_intent = mondrian_renderer::RenderInputTransform::to_working(
        nodes[0].color_context().working_color_space(),
        false,
        nodes[0].color_context().engine().clone(),
    )
    .into();
    let mut second = first.clone();
    let picture = second.original_picture.as_mut().unwrap();
    picture.video_stream_index = picture.video_stream_index.checked_add(1).unwrap();
    let keys = [first, second];
    let work = PreviewProcessorSourceWork::from_node_bindings(
        raw.policy,
        nodes
            .iter()
            .zip(&plans)
            .zip(&keys)
            .map(|((node, plan), key)| (node.id(), plan.clone(), key.clone())),
    )
    .with_visual_closure(closure.clone());
    let source = plans[0].current_source().unwrap();
    assert!(
        work.source_key(&plans[0], &source).unwrap_err().contains("ambiguous"),
        "an unscoped caller must still refuse conflicting original facts"
    );
    let mut published = Vec::new();
    let mut publish = |mut request: Box<PreviewProcessorSourceRequest>| {
        let PreviewProcessorSourceDemand::Media { keys: requested_keys, .. } = &request.demand
        else {
            panic!("original media control requires media demand")
        };
        assert_eq!(requested_keys.len(), 1);
        let index = keys
            .iter()
            .position(|key| *key == requested_keys[0])
            .expect("one original node's physical facts");
        published.push(index);
        let node = nodes[index];
        let pixel = if index == 0 {
            [2., 0.25, -1., 1.]
        } else {
            [-1., 3., 0.5, 1.]
        };
        let resolution = node.execution_resolution();
        assert!(request.poll(
            |_, _| PreviewTimelineMediaFrame::Ready(
                MediaPreviewFrame::from_working(
                    CpuColorFrame::working(mondrian_core::WorkingRgbaF32Frame {
                        width: resolution.width,
                        height: resolution.height,
                        sampling: ImageSampling::UNIT_SQUARE,
                        data: vec![pixel; (resolution.width * resolution.height) as usize],
                        alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                        color_space: node.color_context().working_color_space()
                    }),
                    resolution,
                    crate::app::preview_execution::PreviewSemanticIdentityBuilder::new(
                        b"node-source-control"
                    )
                    .finish_identity(),
                    mondrian_playback::FramePresentationQuality::Ready,
                    crate::app::preview_execution::PreviewDecodeExecutionSummary::default()
                )
                .with_source_key(keys[index].clone())
            ),
            |_| panic!("media control must not dispatch a title"),
            |_| panic!("pixel fixture must not request title geometry"),
        ));
        Ok(())
    };
    let scope = PreviewProcessorFeedbackScope {
        key: None,
        generation: raw.owner.generation(),
        epoch: mondrian_playback::PlaybackEngine::default().snapshot().epoch,
    };
    {
        let mut client = PreviewProcessorSourceClient::new(scope, &work, &mut publish);
        for (index, (node, plan)) in nodes.iter().zip(&plans).enumerate() {
            let TimelineRenderPlanElement::Media(media) = &node.evaluation().plan().elements[0]
            else {
                unreachable!()
            };
            let owner = node.evaluation().execution_request();
            let request = EffectTemporalExecutionRequest::new(
                owner.generation(),
                owner.continuity(),
                plan.placement().clip_time,
                owner.frame_extent(),
                ImageSampling::UNIT_SQUARE,
                owner.output_roi(),
                owner.cancellation().clone(),
            );
            let batch = node
                .program()
                .prepare_clip_processor_input(
                    plan.placement(),
                    &media.effect_graph,
                    media.effect_graph.stage_bindings()[0].emitted_nodes()[0],
                    &request,
                )
                .unwrap();
            let mut owner = PreviewTimelineProcessorSources::new(
                &mut client,
                Some(node),
                scratch.cpu_visual_execution_lease(),
            );
            let mut frames = owner
                .resolve_clip(
                    plan,
                    &batch,
                    None,
                    node.color_context().working_color_space(),
                    &mut |_| Ok(()),
                    &mut EffectProcessorControl::uncancelled(),
                )
                .unwrap();
            let mut pixels = Vec::new();
            frames
                .copy_frame(frames.requests()[0], raw.owner.cancellation(), &mut pixels)
                .unwrap();
            assert!(pixels.iter().all(|pixel| *pixel
                == if index == 0 {
                    [2., 0.25, -1., 1.]
                } else {
                    [-1., 3., 0.5, 1.]
                }));
            let foreign = (**node).clone();
            let mut foreign_owner = PreviewTimelineProcessorSources::new(
                &mut client,
                Some(&foreign),
                scratch.cpu_visual_execution_lease(),
            );
            let Err(error) = foreign_owner.resolve_clip(
                plan,
                &batch,
                None,
                node.color_context().working_color_space(),
                &mut |_| Ok(()),
                &mut EffectProcessorControl::uncancelled(),
            ) else {
                panic!("foreign node reached the source producer")
            };
            assert!(error.to_string().contains("outside the original Preview closure"));
        }
    }
    assert_eq!(published, vec![0, 1]);
}

#[test]
fn declared_transition_recipes_freeze_original_sources_without_mapping_current_endpoints() {
    use mondrian_core::{AssetId, ProjectColorEnvironment, TimelineTimeRange};
    use mondrian_effects::{EffectExtensionContract, EffectGraphExecutionBudget};
    use mondrian_renderer::{
        PreparedTimelinePreviewEffectRoutes, PreparedVisualChildCanvasPolicy,
        PreparedVisualFrameClosureRequest, PreparedVisualFrameEvaluation, TimelineCompositeScratch,
    };
    use mondrian_timeline::{Clip, Sequence, Track, VideoTransition, VideoTransitionType};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let raw = source_scope_fixture();
    let unit_file = tempfile::NamedTempFile::new().unwrap();
    let unit_path = unit_file.path().canonicalize().unwrap();
    let mut unit_key = MediaPreviewKey::test_cpu(
        unit_path.clone(),
        mondrian_media::MediaFileFingerprint::capture(&unit_path),
        TimelineTime::ZERO,
        raw.key.source_resolution,
        mondrian_media::PreviewSourceColorContract::automatic(
            mondrian_core::ColorSpace::Rec709,
            mondrian_media::DecodedVideoRange::Full,
        ),
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let definition = format!("test.preview.declared-source.{}", AssetId::new());
    mondrian_effects::register_effect_definition(
        EffectDefinition::new(
            &definition,
            "Declared source boundary",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: mondrian_effects::EffectDeterminism::Nondeterministic,
            roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
            ..EffectExecutionContract::IDENTITY
        })
        .with_video_transition_processor_factory(
            Arc::new(move |_, _| {
                seen.fetch_add(1, Ordering::SeqCst);
                Ok(serde_json::json!({}))
            }),
            Arc::new(NamedRecipeDeclaration),
            0,
        )
        .with_extension_contract(EffectExtensionContract::new("owned-recipe-control")),
    )
    .unwrap();

    let mut sequence = Sequence::new("Original lazy source recipes");
    sequence.settings.frame_rate = Rational::new(7, 1);
    sequence.settings.resolution = raw.key.source_resolution;
    sequence.settings.color.input.auto_tone_map_media = false;
    sequence.video_tracks.clear();
    let grid = sequence.time_base();
    let tt = |frame| TimelineTime::from_frame_position(FramePosition::new(frame, grid)).unwrap();
    let left_asset = AssetId::new();
    let right_asset = AssetId::new();
    let lower_asset = AssetId::new();
    let mut left = Clip::new(left_asset, tt(0), tt(10)).unwrap();
    left.clip_time_in = tt(i64::MAX - 10);
    let mut right = Clip::new(right_asset, tt(10), tt(10)).unwrap();
    right
        .set_constant_source_time_map(tt(40), TimeScale::new(-2, 1).unwrap())
        .unwrap();
    let right_id = right.id;
    let mut transition = VideoTransition::cross_dissolve(
        left.id,
        right.id,
        TimelineTimeRange::new(tt(8), tt(4)).unwrap(),
    );
    transition.transition_type = VideoTransitionType::External { definition_id: definition };
    let transition_id = transition.id;
    let mut main = Track::new_video("Original occurrence");
    main.add_clip(left).unwrap();
    main.add_clip(right).unwrap();
    // These are real source definitions, but never members of this input.
    main.add_clip(Clip::new(AssetId::new(), tt(30), tt(10)).unwrap()).unwrap();
    let mut lower = Track::new_video("Potential historical prefix");
    let lower_clip = Clip::new(lower_asset, tt(100), tt(10)).unwrap();
    let lower_id = lower_clip.id;
    lower.add_clip(lower_clip).unwrap();
    let mut upper = Track::new_video("Outside input boundary");
    upper.add_clip(Clip::new(AssetId::new(), tt(0), tt(20)).unwrap()).unwrap();
    sequence.video_tracks.extend([lower, main, upper]);
    sequence.video_transitions.push(transition);
    let color_context = sequence
        .settings
        .root_program_color_context(&ProjectColorEnvironment::default())
        .unwrap();

    let program = Arc::new(PreparedVisualProgram::prepare(&sequence).unwrap());
    let mut scratch = TimelineCompositeScratch::default();
    let extent = EffectFrameExtent::new(
        sequence.settings.resolution.width,
        sequence.settings.resolution.height,
    );
    let closure = mondrian_renderer::prepare_visual_frame_closure(
        PreparedVisualFrameClosureRequest {
            root_sequence: &sequence,
            sequences: &[],
            root_position: FramePosition::new(11, grid),
            root_resolution: sequence.settings.resolution,
            root_color_context: color_context.clone(),
            child_canvas_policy: PreparedVisualChildCanvasPolicy::Authored,
        },
        |_| Ok(program.clone()),
        |program, position, _, _, _| {
            let owner = TimelineFrameExecutionRequest::new(
                TimelineEvaluationRequest::analysis(position),
                raw.owner.generation(),
                raw.owner.continuity(),
                extent,
                extent.full_frame_roi(),
                raw.owner.cancellation().clone(),
            );
            let frame = scratch
                .prepare_timeline_frame_execution(program, owner)
                .map_err(|e| e.to_string())?;
            Ok(PreparedVisualFrameEvaluation::new(frame, ()))
        },
    )
    .unwrap();
    let closure = Arc::new(
        closure
            .try_map_payload(|node, _| {
                PreparedTimelinePreviewEffectRoutes::prepare(
                    node.evaluation().plan(),
                    extent,
                    EffectGraphExecutionBudget::new(0, 0, 0, 0, 0),
                    &mut scratch,
                    |_| None,
                )
            })
            .unwrap(),
    );
    let root = closure.node(closure.root()).unwrap();
    let owner = root.evaluation().execution_request();
    let binding = program
        .video_transition_evaluator(transition_id)
        .unwrap()
        .binding()
        .named_inputs()
        .unwrap();
    assert!(program.transition_input_placement_at(binding, 0, tt(11)).is_err());
    let position = program.transition_input_placement_at(binding, 1, tt(7)).unwrap();
    let requested = program.clip_processor_input_plan_at(position, owner, tt(7)).unwrap();
    assert_eq!(requested.placement().clip_id, right_id);
    let source = requested.current_source().unwrap();
    let TimelineTemporalSource::Media { source_sample, .. } = source else {
        panic!("raw source")
    };
    let mut ready_key = raw.key.clone();
    ready_key.asset_id = right_asset;
    ready_key.preparation_intent = mondrian_renderer::RenderInputTransform::to_working(
        color_context.working_color_space(),
        false,
        color_context.engine().clone(),
    )
    .into();
    unit_key.asset_id = right_asset;
    unit_key.preparation_intent = ready_key.preparation_intent.clone();
    let mut work = PreviewProcessorSourceWork::from_bindings(
        raw.policy,
        [(Arc::new(requested.clone()), ready_key.clone())],
    )
    .with_visual_closure(closure.clone());
    let before = calls.load(Ordering::SeqCst);
    let mut captured = Vec::new();
    work.freeze_processor_sources(|request| {
        captured.push((request.asset_id, request.image_scale_requirement));
        assert_eq!(
            request.source_sample.time(),
            TimelineTime::ZERO,
            "only a rebindable recipe is captured"
        );
        assert!(request.cpu_working_required);
        if request.asset_id == lower_asset {
            return Err(PreviewUnavailability::blocked(
                PreviewOutputStage::MediaResolution,
                "original raw recipe unavailable",
            ));
        }
        let mut key = if request.image_scale_requirement
            == mondrian_effects::EffectImageScaleRequirement::Unit
        {
            unit_key.clone()
        } else {
            ready_key.clone()
        };
        key.asset_id = request.asset_id;
        Ok(key)
    })
    .unwrap();
    assert_eq!(
        calls.load(Ordering::SeqCst),
        before,
        "capture cannot reevaluate parameters or prepare DSP"
    );
    assert_eq!(
        captured.len(),
        6,
        "two scale contracts for each original endpoint and potential lower Clip"
    );
    assert_eq!(
        captured
            .iter()
            .map(|(asset, _)| *asset)
            .collect::<std::collections::HashSet<_>>(),
        [left_asset, right_asset, lower_asset].into_iter().collect()
    );
    let key = work.source_key(&requested, &source).unwrap();
    assert_eq!(
        key.source_sample(),
        source_sample,
        "exact time and sampling boundary survive recipe rebinding"
    );
    assert_eq!(key.decode.source().path(), ready_key.decode.source().path());
    let key = work
        .source_key_for_scale(
            &requested,
            &source,
            mondrian_effects::EffectImageScaleRequirement::Unit,
        )
        .unwrap();
    assert_eq!(key.decode.source().path(), unit_path);
    assert_eq!(key.source_sample(), source_sample);
    // Repeated source capture cannot grow this original job's recipe set.
    work.freeze_processor_sources(|_| panic!("already frozen")).unwrap();

    let future = mondrian_renderer::evaluate_prepared_visual_program(
        &program,
        TimelineEvaluationRequest::analysis(FramePosition::new(100, grid)),
    )
    .unwrap();
    let TimelineRenderPlanElement::Media(lower) = &future.elements[0] else {
        panic!("original lower Track")
    };
    assert_eq!(lower.placement.clip_id, lower_id);
    let unavailable =
        program.clip_processor_input_plan_at(lower.placement, owner, tt(100)).unwrap();
    assert!(work
        .source_key(&unavailable, &unavailable.current_source().unwrap())
        .unwrap_err()
        .contains("original raw recipe unavailable"));
    let foreign_owner = TimelineFrameExecutionRequest::new(
        TimelineEvaluationRequest::analysis(FramePosition::new(12, grid)),
        owner.generation(),
        owner.continuity(),
        extent,
        extent.full_frame_roi(),
        owner.cancellation().clone(),
    );
    let foreign = program.clip_processor_input_plan_at(position, &foreign_owner, tt(7)).unwrap();
    assert!(work
        .source_key(&foreign, &source)
        .unwrap_err()
        .contains("outside the original prepared job"));
}

#[test]
fn processor_source_reuses_frozen_decode_origin_for_exact_historical_clip_scope() {
    let SourceScopeFixture {
        _file,
        sequence,
        program,
        owner,
        media,
        original,
        key,
        policy,
    } = source_scope_fixture();
    let resolution = sequence.settings.resolution;
    let extent = owner.frame_extent();
    let cancel = owner.cancellation().clone();
    let work = PreviewProcessorSourceWork::from_bindings(policy, [(original.clone(), key.clone())]);
    for (time, expected_source, pixel) in [
        (
            TimelineTime::new(1, 2).unwrap(),
            SourceSampleTarget::strict_predecessor(TimelineTime::new(2, 1).unwrap()),
            [2., 0.25, -1., 1.],
        ),
        (
            TimelineTime::new(23, 48).unwrap(),
            SourceSampleTarget::strict_predecessor(TimelineTime::new(49, 24).unwrap()),
            [49. / 24., 0.5, -2., 1.],
        ),
    ] {
        let at = program.schedule().clip_at_sequence_time(media.placement, time).unwrap();
        let placement = mondrian_core::timeline_data::TimelineClipExecutionRef {
            clip_time: at.clip_time,
            ..media.placement
        };
        let input = program.clip_processor_input_plan_at(placement, &owner, time).unwrap();
        assert!(input.shares_source_origin(&original));
        assert_eq!(
            input.matches_semantics(&original),
            time == TimelineTime::new(1, 2).unwrap()
        );
        let request = EffectTemporalExecutionRequest::new(
            owner.generation(),
            owner.continuity(),
            at.clip_time,
            extent,
            ImageSampling::UNIT_SQUARE,
            extent.full_frame_roi(),
            cancel.clone(),
        );
        let batch = program
            .prepare_clip_processor_input(
                placement,
                &media.effect_graph,
                media.effect_graph.stage_bindings()[0].emitted_nodes()[0],
                &request,
            )
            .unwrap();
        assert_eq!(batch.source_demands().len(), 1);
        let scope = PreviewProcessorFeedbackScope {
            key: None,
            generation: owner.generation(),
            epoch: mondrian_playback::PlaybackEngine::default().snapshot().epoch,
        };
        let mut published = Vec::new();
        let mut publish = |mut request: Box<PreviewProcessorSourceRequest>| {
            let PreviewProcessorSourceDemand::Media { keys: requested_keys, .. } = &request.demand
            else {
                panic!("original media control requires media demand")
            };
            assert_eq!(request.scope.generation, owner.generation());
            assert_eq!(requested_keys.len(), 1);
            assert_eq!(requested_keys[0].source_sample(), expected_source);
            let mut expected_key = key.clone();
            expected_key.decode = key.decode.at_source_sample(expected_source).unwrap();
            assert_eq!(
                requested_keys[0], expected_key,
                "only exact source sample changes"
            );
            published.push(requested_keys[0].clone());
            assert!(request.poll(
                |_, _| PreviewTimelineMediaFrame::Ready(
                    MediaPreviewFrame::from_working(
                        CpuColorFrame::working(mondrian_core::WorkingRgbaF32Frame {
                            width: resolution.width,
                            height: resolution.height,
                            sampling: ImageSampling::UNIT_SQUARE,
                            data: vec![pixel],
                            alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                            color_space: WorkingColorSpace::LinearRec709,
                        }),
                        resolution,
                        crate::app::preview_execution::PreviewSemanticIdentityBuilder::new(
                            b"exact-source-origin"
                        )
                        .finish_identity(),
                        mondrian_playback::FramePresentationQuality::Ready,
                        crate::app::preview_execution::PreviewDecodeExecutionSummary::from_path(
                            mondrian_media::PreviewDecodeExecutionPath::SoftwareCpu
                        ),
                    )
                    .with_source_key(expected_key.clone())
                ),
                |_| panic!("media control must not dispatch a title"),
                |_| panic!("pixel fixture must not request title geometry"),
            ));
            Ok(())
        };
        let mut admitted = 0;
        let mut frames = {
            let mut client = PreviewProcessorSourceClient::new(scope, &work, &mut publish);
            client
                .resolve(
                    &input,
                    &batch,
                    None,
                    WorkingColorSpace::LinearRec709,
                    &mut |bytes| {
                        admitted = admitted.max(bytes);
                        Ok(())
                    },
                    &mut EffectProcessorControl::uncancelled(),
                )
                .expect("same frozen producer must resolve an exact historical Clip scope")
        };
        assert!(admitted >= frames.retained_coverage_bytes());
        let mut pixels = Vec::new();
        frames.copy_frame(frames.requests()[0], &cancel, &mut pixels).unwrap();
        assert_eq!(pixels, vec![pixel]);
        assert_eq!(published.len(), 1);
    }
}

#[test]
fn processor_source_origin_refuses_foreign_jobs_and_conflicting_decode_recipes() {
    let SourceScopeFixture {
        _file,
        sequence,
        program,
        owner,
        media,
        original,
        key,
        policy,
    } = source_scope_fixture();
    let resolution = sequence.settings.resolution;
    let work = PreviewProcessorSourceWork::from_bindings(policy, [(original.clone(), key.clone())]);
    let time = original.sequence_time();
    let other_program = Arc::new(PreparedVisualProgram::prepare(&sequence).unwrap());
    let other_evaluation = TimelineFrameExecutionRequest::new(
        TimelineEvaluationRequest::export(FramePosition::new(9, Rational::new(1, 16))),
        owner.generation(),
        owner.continuity(),
        owner.frame_extent(),
        owner.output_roi(),
        owner.cancellation().clone(),
    );
    let other_extent = EffectFrameExtent::new(resolution.width + 1, resolution.height);
    let other_raster = TimelineFrameExecutionRequest::new(
        *owner.evaluation(),
        owner.generation(),
        owner.continuity(),
        other_extent,
        other_extent.full_frame_roi(),
        owner.cancellation().clone(),
    );
    for foreign in [
        other_program
            .clip_processor_input_plan_at(media.placement, &owner, time)
            .unwrap(),
        program
            .clip_processor_input_plan_at(media.placement, &other_evaluation, time)
            .unwrap(),
        program
            .clip_processor_input_plan_at(media.placement, &other_raster, time)
            .unwrap(),
    ] {
        assert!(!foreign.matches_semantics(&original));
        assert!(!foreign.shares_source_origin(&original));
        assert!(work.source_key(&foreign, &foreign.current_source().unwrap()).is_err());
    }
    let mut changed_source = original.current_source().unwrap();
    let TimelineTemporalSource::Media { auto_tone_map, .. } = &mut changed_source else {
        panic!("original media configuration")
    };
    *auto_tone_map = !*auto_tone_map;
    assert!(
        work.source_key(&original, &changed_source).is_err(),
        "origin is not permission to change the frozen raw interpretation"
    );

    let historical_time = TimelineTime::new(23, 48).unwrap();
    let historical_clip = program
        .schedule()
        .clip_at_sequence_time(media.placement, historical_time)
        .unwrap();
    let historical = Arc::new(
        program
            .clip_processor_input_plan_at(
                mondrian_core::timeline_data::TimelineClipExecutionRef {
                    clip_time: historical_clip.clip_time,
                    ..media.placement
                },
                &owner,
                historical_time,
            )
            .unwrap(),
    );
    let historical_source = historical.current_source().unwrap();
    let TimelineTemporalSource::Media { source_sample, .. } = historical_source else {
        panic!("historical media")
    };
    let mut historical_key = key.clone();
    historical_key.decode = key.decode.at_source_sample(source_sample).unwrap();
    let aliases = PreviewProcessorSourceWork::from_bindings(
        policy,
        [
            (original.clone(), key.clone()),
            (historical.clone(), historical_key.clone()),
            (original.clone(), key.clone()),
        ],
    );
    assert_eq!(
        aliases.bindings.len(),
        2,
        "only the exact duplicate binding retires"
    );
    assert_eq!(
        aliases.source_key(&historical, &historical_source).unwrap(),
        historical_key,
        "different image instants may prove the same physical decode recipe"
    );

    let other_file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(other_file.path(), b"different frozen source revision").unwrap();
    let other_path = other_file.path().canonicalize().unwrap();
    let mut other_key = MediaPreviewKey::test_cpu(
        other_path.clone(),
        mondrian_media::MediaFileFingerprint::capture(&other_path),
        TimelineTime::new(2, 1).unwrap(),
        resolution,
        mondrian_media::PreviewSourceColorContract::automatic(
            mondrian_core::ColorSpace::Rec709,
            mondrian_media::DecodedVideoRange::Full,
        ),
    );
    other_key.asset_id = key.asset_id;
    other_key.decode = other_key.decode.at_source_sample(key.source_sample()).unwrap();
    let request = EffectTemporalExecutionRequest::new(
        owner.generation(),
        owner.continuity(),
        media.placement.clip_time,
        owner.frame_extent(),
        ImageSampling::UNIT_SQUARE,
        owner.output_roi(),
        owner.cancellation().clone(),
    );
    let batch = program
        .prepare_clip_processor_input(
            media.placement,
            &media.effect_graph,
            media.effect_graph.stage_bindings()[0].emitted_nodes()[0],
            &request,
        )
        .unwrap();
    let mut changed_extent = key.clone();
    changed_extent.original_picture.as_mut().unwrap().extent =
        Some(mondrian_timeline::PictureSourceExtent::Still);
    let mut unknown_extent = key.clone();
    unknown_extent.original_picture.as_mut().unwrap().extent = None;
    for other_key in [other_key, changed_extent, unknown_extent] {
        for keys in [[key.clone(), other_key.clone()], [other_key, key.clone()]] {
            let conflicting = PreviewProcessorSourceWork::from_bindings(
                policy,
                keys.into_iter().map(|key| (original.clone(), key)),
            );
            assert_eq!(
                conflicting.bindings.len(),
                2,
                "a conflicting recipe cannot be deduplicated away"
            );
            let scope = PreviewProcessorFeedbackScope {
                key: None,
                generation: owner.generation(),
                epoch: mondrian_playback::PlaybackEngine::default().snapshot().epoch,
            };
            let mut publish = |_| panic!("ambiguous source cannot publish decoder work");
            let mut client = PreviewProcessorSourceClient::new(scope, &conflicting, &mut publish);
            let error = client
                .resolve(
                    &original,
                    &batch,
                    None,
                    WorkingColorSpace::LinearRec709,
                    &mut |_| panic!("ambiguous source cannot admit source tiles"),
                    &mut EffectProcessorControl::uncancelled(),
                )
                .unwrap_err();
            assert!(
                matches!(error, EffectTemporalExecutionError::CustomProcessor(
            mondrian_effects::EffectExecutionError::InputUnavailable { ref reason }
        ) if reason.contains("ambiguous")),
                "wrong refusal: {error:?}"
            );
        }
    }
}

#[test]
fn processor_source_partial_ready_retains_one_store_lease_and_releases_on_cancellation() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), b"source identity").unwrap();
    let path = file.path().canonicalize().unwrap();
    let mut key = MediaPreviewKey::test_cpu(
        path.clone(),
        mondrian_media::MediaFileFingerprint::capture(&path),
        mondrian_core::TimelineTime::ZERO,
        mondrian_core::Resolution { width: 1, height: 1 },
        mondrian_media::PreviewSourceColorContract::automatic(
            mondrian_core::ColorSpace::Rec709,
            mondrian_media::DecodedVideoRange::Full,
        ),
    );
    key.original_picture = Some(crate::app::preview_access_mode::PreviewPictureSource {
        fingerprint: mondrian_media::MediaFileFingerprint::capture(&path),
        video_stream_index: 0,
        extent: Some(mondrian_timeline::PictureSourceExtent::TimelineRange(
            mondrian_core::TimelineTimeRange::new(
                TimelineTime::ZERO,
                TimelineTime::new(2, 1).unwrap(),
            )
            .unwrap(),
        )),
    });
    let mut next = key.clone();
    next.decode = key
        .decode
        .at_source_sample(mondrian_core::SourceSampleTarget::covering(
            mondrian_core::TimelineTime::new(1, 1).unwrap(),
        ))
        .unwrap();
    let frame = MediaPreviewFrame::from_working(
        CpuColorFrame::working(mondrian_core::WorkingRgbaF32Frame {
            width: 1,
            height: 1,
            sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
            data: vec![[0.25, 0.5, 2.0, 1.0]],
            alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
            color_space: mondrian_core::WorkingColorSpace::LinearRec709,
        }),
        mondrian_core::Resolution { width: 1, height: 1 },
        crate::app::preview_execution::PreviewSemanticIdentityBuilder::new(b"source-partial-ready")
            .finish_identity(),
        mondrian_playback::FramePresentationQuality::Ready,
        crate::app::preview_execution::PreviewDecodeExecutionSummary::from_path(
            mondrian_media::PreviewDecodeExecutionPath::SoftwareCpu,
        ),
    );
    let bytes = frame.reserved_cpu_bytes();
    let mut store = PreviewFrameStoreAdapter::default();
    let MediaWorkReservationAdmission::Reserved(lease) = store
        .reserve_media_work(
            &key,
            mondrian_playback::MediaWorkReservationIntent::Prefetch,
            bytes,
            0,
        )
        .unwrap()
    else {
        panic!("original physical Store reservation")
    };
    assert!(store.insert_media_frame(key.clone(), frame, lease).is_admitted());
    let mut changed_evidence = key.clone();
    changed_evidence.original_picture.as_mut().unwrap().extent = None;
    assert!(
        store.media_frame(&changed_evidence).is_none(),
        "resident pixels cannot stand in for another original-source contract"
    );
    let epoch = mondrian_playback::PlaybackEngine::default().snapshot().epoch;
    let active = Arc::new(AtomicBool::new(true));
    let owner = SourceWaitOwner(active.clone());
    let (reply, receiver) = mpsc::sync_channel(1);
    let mut request = PreviewProcessorSourceRequest {
        scope: PreviewProcessorFeedbackScope { key: None, generation: 1, epoch },
        policy: PreviewMediaWorkPolicy {
            intent: super::super::preview_access_mode::MediaPreviewRequestIntent::Prefetch,
            access_mode: mondrian_media::PreviewDecodeAccessMode::RandomAccessStillFrame,
            deadline: None,
            demand_identity: None,
            direction: mondrian_media::PreviewPlaybackDirection::Forward,
        },
        demand: PreviewProcessorSourceDemand::Media {
            keys: vec![key.clone(), next],
            ready: vec![None, None],
            reply,
        },
        active,
        retry_admission: false,
    };
    let mut first_fetches = 0;
    assert!(
        !request.poll(
            |requested, _| {
                if requested == &key {
                    first_fetches += 1;
                    let ready = store.media_frame(&key).unwrap();
                    assert_eq!(
                        ready.source_key(),
                        Some(requested),
                        "the original time evidence must survive Store delivery"
                    );
                    PreviewTimelineMediaFrame::Ready(ready)
                } else {
                    PreviewTimelineMediaFrame::Pending {
                wait: super::super::preview_timeline_execution::PreviewTimelineMediaWait::Producer,
            }
                }
            },
            |_| panic!("media control must not dispatch a title"),
            |_| panic!("pixel fixture must not request title geometry"),
        )
    );
    store.clear_media_frames();
    assert_eq!(store.diagnostics().media_aggregate_reserved_bytes, bytes);
    assert!(!request.needs_admission_retry());
    assert!(!request.poll(
        |requested, _| {
            assert_ne!(requested, &key, "Ready dependency must not be reacquired");
            PreviewTimelineMediaFrame::Pending {
            wait:
                super::super::preview_timeline_execution::PreviewTimelineMediaWait::RetryAdmission,
        }
        },
        |_| panic!("media control must not dispatch a title"),
        |_| panic!("pixel fixture must not request title geometry"),
    ));
    assert!(request.needs_admission_retry());
    assert_eq!(first_fetches, 1);
    drop(owner);
    assert!(request.poll(
        |_, _| panic!("canceled request must not admit more work"),
        |_| panic!("media control must not dispatch a title"),
        |_| panic!("pixel fixture must not request title geometry"),
    ));
    drop(request);
    assert!(receiver.try_recv().is_err());
    assert_eq!(store.diagnostics().media_aggregate_reserved_bytes, 0);
}

#[test]
fn processor_source_frozen_waves_retire_before_the_next_reference() {
    use crate::app::preview_access_mode::MediaPreviewRequestIntent;
    use crate::app::preview_frame_store::PreviewFrameStoreAdapterConfig;

    fn test_frame() -> MediaPreviewFrame {
        MediaPreviewFrame::from_working(
            CpuColorFrame::working(mondrian_core::WorkingRgbaF32Frame {
                width: 1,
                height: 1,
                sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
                data: vec![[0.25, 0.5, 2.0, 1.0]],
                alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                color_space: mondrian_core::WorkingColorSpace::LinearRec709,
            }),
            mondrian_core::Resolution { width: 1, height: 1 },
            crate::app::preview_execution::PreviewSemanticIdentityBuilder::new(
                b"source-frozen-waves",
            )
            .finish_identity(),
            mondrian_playback::FramePresentationQuality::Ready,
            crate::app::preview_execution::PreviewDecodeExecutionSummary::from_path(
                mondrian_media::PreviewDecodeExecutionPath::SoftwareCpu,
            ),
        )
    }

    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), b"source identity").unwrap();
    let path = file.path().canonicalize().unwrap();
    let key = MediaPreviewKey::test_cpu(
        path.clone(),
        mondrian_media::MediaFileFingerprint::capture(&path),
        mondrian_core::TimelineTime::ZERO,
        mondrian_core::Resolution { width: 1, height: 1 },
        mondrian_media::PreviewSourceColorContract::automatic(
            mondrian_core::ColorSpace::Rec709,
            mondrian_media::DecodedVideoRange::Full,
        ),
    );
    let mut next = key.clone();
    next.decode = key
        .decode
        .at_source_sample(mondrian_core::SourceSampleTarget::covering(
            mondrian_core::TimelineTime::new(1, 1).unwrap(),
        ))
        .unwrap();
    let keys = [key, next];
    let bytes = test_frame().reserved_cpu_bytes();
    let store = std::cell::RefCell::new(PreviewFrameStoreAdapter::new(
        PreviewFrameStoreAdapterConfig {
            current_media_working_set_entry_limit: 1,
            ..Default::default()
        },
    ));
    let epoch = mondrian_playback::PlaybackEngine::default().snapshot().epoch;
    let demand = mondrian_playback::MediaWorkDemandId::for_preview_generation(epoch, 1, 0);
    let policy = PreviewMediaWorkPolicy {
        intent: MediaPreviewRequestIntent::Current(demand),
        access_mode: mondrian_media::PreviewDecodeAccessMode::RandomAccessStillFrame,
        deadline: None,
        demand_identity: None,
        direction: mondrian_media::PreviewPlaybackDirection::Forward,
    };
    let work = PreviewProcessorSourceWork::from_bindings(
        policy,
        [] as [(Arc<PreparedTimelineClipInputPlan>, MediaPreviewKey); 0],
    );
    let mut publish = |mut request: Box<PreviewProcessorSourceRequest>| {
        let mut store = store.borrow_mut();
        let key = {
            let PreviewProcessorSourceDemand::Media { keys, .. } = &request.demand else {
                panic!("frozen wave must publish a media demand");
            };
            assert_eq!(keys.len(), 1);
            keys[0].clone()
        };
        assert_eq!(
            request.policy.intent,
            MediaPreviewRequestIntent::CurrentReference(demand)
        );
        let MediaWorkReservationAdmission::Reserved(lease) = store
            .reserve_media_work(&key, request.policy.intent.media_work_intent(), bytes, 0)
            .unwrap()
        else {
            panic!("reference reserves one exact frame")
        };
        assert!(store.insert_media_frame(key.clone(), test_frame(), lease).is_admitted());
        assert!(request.poll(
            |requested, _| {
                PreviewTimelineMediaFrame::Ready(
                    store.protected_media_frame(requested, demand).unwrap().unwrap(),
                )
            },
            |_| panic!("frozen reference must not request a title"),
            |_| panic!("frozen reference must not request title geometry"),
        ));
        Ok(())
    };
    let scope = PreviewProcessorFeedbackScope { key: None, generation: 1, epoch };
    let mut client = PreviewProcessorSourceClient::new(scope, &work, &mut publish);
    let mut control = EffectProcessorControl::uncancelled();
    for key in &keys {
        let frames = client
            .fetch_reference_frames(std::slice::from_ref(key), None, &mut control)
            .unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].source_key(), Some(key));
        drop(frames);
    }
    assert_eq!(
        store.borrow().diagnostics().media_aggregate_reserved_bytes,
        2 * bytes
    );
    assert_eq!(
        store.borrow().diagnostics().media_current_working_set_entry_high_water,
        1
    );
    assert!(store.borrow_mut().media_frame(&keys[0]).is_some());
    let mut publish_wrong_sample = |mut request: Box<PreviewProcessorSourceRequest>| {
        assert!(request.poll(
            |_, _| {
                PreviewTimelineMediaFrame::Ready(test_frame().with_source_key(keys[0].clone()))
            },
            |_| panic!("frozen reference must not request a title"),
            |_| panic!("frozen reference must not request title geometry"),
        ));
        Ok(())
    };
    let mut client = PreviewProcessorSourceClient::new(scope, &work, &mut publish_wrong_sample);
    let rejected = client.fetch_reference_frames(&keys[1..], None, &mut control);
    assert!(
        rejected.is_err(),
        "another sample must not enter the reference wave"
    );
}
