use super::*;
use crate::app::preview_access_mode::{
    MediaPreviewKey, MediaPreviewRequestIntent, PreviewMediaWorkPolicy,
};
use crate::app::preview_processor_feedback::PreviewProcessorFeedbackScope;
use crate::app::preview_processor_sources::{
    PreviewProcessorSourceClient, PreviewProcessorSourceRequest,
};
use mondrian_core::ImageSampling;
use mondrian_effects::{EffectProcessorControl, EffectTemporalFrameProvider};
use std::time::{Duration, Instant};

#[test]
fn prepared_source_work_keeps_other_clip_recipes_across_closure_frames() {
    ensure_mondrian_default_ocio_loaded().unwrap();
    let resolution = Resolution { width: 1, height: 1 };
    let fps = Rational::new(16, 1);
    let step = TimelineTime::new(1, 16).unwrap();
    let files = [
        tempfile::NamedTempFile::new().unwrap(),
        tempfile::NamedTempFile::new().unwrap(),
    ];
    let assets = [AssetId::new(), AssetId::new()];
    let paths = files.each_ref().map(|file| file.path().canonicalize().unwrap());
    let fingerprints =
        paths.each_ref().map(|path| mondrian_media::MediaFileFingerprint::capture(path));
    let mut child = Sequence::new("Frozen source frames");
    child.settings.frame_rate = fps;
    child.settings.resolution = resolution;
    child.settings.preview.resolution_scale = 1.0;
    child.settings.color.input.auto_tone_map_media = false;
    child.video_tracks.clear();
    let mut track = mondrian_timeline::Track::new_video("Source cuts");
    for (index, asset) in assets.into_iter().enumerate() {
        let mut clip = Clip::new(
            asset,
            tt(index as i64 * 2, child.time_base()),
            tt(2, child.time_base()),
        )
        .unwrap();
        clip.clip_time_in = TimelineTime::ZERO;
        if index == 0 {
            // Temporal source work is required, but no plugin input callback is.
            clip.add_effect_node(temporal_blend_effect(step));
        }
        track.add_clip(clip).unwrap();
    }
    child.video_tracks.push(track);
    let mut parent = Sequence::new("Original prepared job");
    parent.settings.frame_rate = fps;
    parent.settings.resolution = resolution;
    parent.settings.preview.resolution_scale = 1.0;
    parent.settings.color.input.auto_tone_map_media = false;
    parent.video_tracks.clear();
    let mut track = mondrian_timeline::Track::new_video("Nested time dependency");
    let mut nested = Clip::new_nested_sequence(
        child.id,
        TimelineTime::ZERO,
        tt(4, parent.time_base()),
        None,
    )
    .unwrap();
    nested.add_effect_node(temporal_blend_effect(step));
    track.add_clip(nested).unwrap();
    parent.video_tracks.push(track);
    let color = color_context(&parent);
    let working_space = color.working_color_space();
    let preparation_intent: mondrian_renderer::SourceFramePreparationIntent =
        mondrian_renderer::RenderInputTransform::to_working(
            working_space,
            false,
            color.engine().clone(),
        )
        .into();
    let programs = RefCell::new(PreparedVisualProgramCache::default());
    let scratch = RefCell::new(TimelineCompositeScratch::default());
    let cancellation = ExecutionCancellationToken::new();
    let graph = PreviewTimelineGraph {
        programs: &programs,
        scratch: &scratch,
        dependency_observer: None,
        generation: 81,
        cancellation: &cancellation,
        author_snapshot: None,
        heterogeneous_graph_budget: standalone_preview_heterogeneous_graph_budget(),
    };
    let frame = |key: MediaPreviewKey| {
        let index = assets.iter().position(|asset| *asset == key.asset_id).unwrap();
        let value = if index == 0 { -0.5 } else { 2.0 };
        MediaPreviewFrame::from_working(
            CpuColorFrame::working(WorkingRgbaF32Frame {
                width: resolution.width,
                height: resolution.height,
                sampling: ImageSampling::UNIT_SQUARE,
                data: vec![[value, 0.25, 1.5, 1.0]],
                alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                color_space: working_space,
            }),
            resolution,
            PreviewSemanticIdentityBuilder::new(b"frozen-job-source").finish_identity(),
            FramePresentationQuality::Ready,
            PreviewDecodeExecutionSummary::from_path(
                mondrian_media::PreviewDecodeExecutionPath::SoftwareCpu,
            ),
        )
    };
    let original_extent = Some(mondrian_timeline::PictureSourceExtent::TimelineRange(
        mondrian_core::TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::new(7, 3).unwrap())
            .unwrap(),
    ));
    let live_extent = std::cell::Cell::new(original_extent);
    let mut media = |request: PreviewTimelineMediaRequest| {
        let index = assets.iter().position(|asset| *asset == request.asset_id).unwrap();
        let mut key = MediaPreviewKey::test_cpu(
            paths[index].clone(),
            fingerprints[index],
            request.source_sample.time(),
            resolution,
            mondrian_media::PreviewSourceColorContract::automatic(
                mondrian_core::ColorSpace::Rec709,
                mondrian_media::DecodedVideoRange::Full,
            ),
        );
        key.asset_id = request.asset_id;
        key.original_picture = Some(crate::app::preview_access_mode::PreviewPictureSource {
            fingerprint: fingerprints[index],
            video_stream_index: 7 + index as u32,
            extent: live_extent.get(),
        });
        key.preparation_intent = preparation_intent.clone();
        key.decode = key.decode.at_source_sample(request.source_sample).unwrap();
        let image = frame(key.clone());
        // Older ordinary inputs may lack a key. The current child frame must
        // still be admitted by the canonical closure, not another binding.
        PreviewTimelineMediaFrame::Ready(if index == 0 {
            image.with_source_key(key)
        } else {
            image
        })
    };
    let mut captured = None;
    let mut execute = |work| {
        captured = Some(work);
        PreviewTimelineWorkPoll::Pending
    };
    let pending = resolve_preview_timeline_with_graph(
        PreviewTimelineFrameRequest::new(
            &parent,
            std::slice::from_ref(&child),
            2,
            resolution,
            PreviewResolutionScale::Full,
            color_context(&parent),
        ),
        PreviewTimelineSourceAdapters::new(&mut media, &mut |_| panic!("no title"))
            .with_execution(&mut execute),
        graph,
        None,
    );
    assert!(matches!(pending, PreviewTimelineResolution::Pending { .. }));
    let work: Arc<PreparedPreviewTimelineWork> = captured.unwrap();
    // Simulate a later probe update while this original job is suspended.
    live_extent.set(None);
    let historical = work
        .closure
        .nodes()
        .iter()
        .find(|node| {
            node.program().sequence_id() == child.id
                && node.evaluation().execution_request().evaluation().position.frame == 1
        })
        .unwrap();
    let current = work
        .closure
        .nodes()
        .iter()
        .find(|node| {
            node.program().sequence_id() == child.id
                && node.evaluation().execution_request().evaluation().position.frame == 2
        })
        .unwrap();
    let batch = &historical.evaluation().temporal_batches()[0];
    assert!(!batch.graph().requires_processor_input_service());
    let at = step;
    let input = historical
        .program()
        .clip_processor_input_plan_at(
            batch.placement(),
            current.evaluation().execution_request(),
            at,
        )
        .unwrap();
    let policy = PreviewMediaWorkPolicy {
        intent: MediaPreviewRequestIntent::Prefetch,
        access_mode: mondrian_media::PreviewDecodeAccessMode::RandomAccessStillFrame,
        deadline: Some(Instant::now() + Duration::from_secs(30)),
        demand_identity: None,
        direction: mondrian_media::PreviewPlaybackDirection::Forward,
    };
    let sources = work
        .processor_sources(policy, |_| panic!("no registered source recipe"))
        .unwrap();
    let mut updated_policy = policy;
    updated_policy.deadline = policy.deadline.map(|at| at + std::time::Duration::from_secs(1));
    let resumed = work
        .processor_sources(updated_policy, |_| {
            panic!("resubmission cannot reopen source facts")
        })
        .unwrap();
    assert!(sources.shares_frozen_recipes(&resumed));
    assert_eq!(sources.deadline(), policy.deadline);
    assert_eq!(resumed.deadline(), updated_policy.deadline);
    let owner = current.evaluation().execution_request();
    let mut absent_evaluation = *owner.evaluation();
    absent_evaluation.position.frame += 10;
    let absent_frame = TimelineFrameExecutionRequest::new(
        absent_evaluation,
        owner.generation(),
        owner.continuity(),
        owner.frame_extent(),
        owner.output_roi(),
        owner.cancellation().clone(),
    );
    let foreign_extent = mondrian_effects::EffectFrameExtent::new(
        owner.frame_extent().width() + 1,
        owner.frame_extent().height(),
    );
    let foreign_raster = TimelineFrameExecutionRequest::new(
        *owner.evaluation(),
        owner.generation(),
        owner.continuity(),
        foreign_extent,
        foreign_extent.full_frame_roi(),
        owner.cancellation().clone(),
    );
    let foreign_program =
        Arc::new(mondrian_renderer::PreparedVisualProgram::prepare(&child).unwrap());
    let foreign_inputs = [
        foreign_program
            .clip_processor_input_plan_at(batch.placement(), owner, at)
            .unwrap(),
        historical
            .program()
            .clip_processor_input_plan_at(batch.placement(), &absent_frame, at)
            .unwrap(),
        historical
            .program()
            .clip_processor_input_plan_at(batch.placement(), &foreign_raster, at)
            .unwrap(),
    ];
    let scope = PreviewProcessorFeedbackScope {
        key: None,
        generation: 81,
        epoch: mondrian_playback::PlaybackEngine::default().snapshot().epoch,
    };
    let mut keys = Vec::new();
    #[expect(
        clippy::result_large_err,
        reason = "Production backpressure returns the original request and leases without a rejection allocation"
    )]
    let mut publish = |mut request: PreviewProcessorSourceRequest| {
        assert!(request.poll(
            |key, _| {
                assert_eq!(
                    key.asset_id, assets[0],
                    "history must use the other Clip's original recipe"
                );
                assert_eq!(key.decode.source().path(), paths[0]);
                let picture = key.original_picture.expect("original frozen temporal evidence");
                assert_eq!(picture.fingerprint, fingerprints[0]);
                assert_eq!(picture.video_stream_index, 7);
                assert_eq!(picture.extent, original_extent);
                keys.push(key.clone());
                PreviewTimelineMediaFrame::Ready(frame(key.clone()).with_source_key(key.clone()))
            },
            |_| panic!("media control must not dispatch a title"),
            |_| panic!("pixel fixture must not request title geometry"),
        ));
        Ok(())
    };
    let mut resolved = {
        let mut client = PreviewProcessorSourceClient::new(scope, &sources, &mut publish);
        for foreign in &foreign_inputs {
            let mut admissions = 0;
            let error = client
                .resolve(
                    foreign,
                    batch,
                    None,
                    working_space,
                    &mut |_| {
                        admissions += 1;
                        Ok(())
                    },
                    &mut EffectProcessorControl::uncancelled(),
                )
                .expect_err("frame outside the original closure must refuse before producer work");
            assert!(error.to_string().contains("input frame is outside the original prepared job"));
            assert_eq!(admissions, 0);
        }
        client
            .resolve(
                &input,
                batch,
                None,
                working_space,
                &mut |_| Ok(()),
                &mut EffectProcessorControl::uncancelled(),
            )
            .expect("original prepared job must retain the historical Clip's frozen source recipe")
    };
    for request in resolved.requests().to_vec() {
        let mut pixels = Vec::new();
        resolved.copy_frame(request, &cancellation, &mut pixels).unwrap();
        assert_eq!(pixels, vec![[-0.5, 0.25, 1.5, 1.0]]);
    }
    assert_eq!(keys.len(), batch.source_demands().len());

    // Completing root materialization must retain the same immutable recipes
    // for its later CPU consumer. Current pixels cannot recover other Clip
    // history or child definitions after the prepared task has returned.
    let forwarded = {
        #[expect(
            clippy::result_large_err,
            reason = "Keep the original source-request ownership/backpressure type without a rejection allocation"
        )]
        let mut ready_publish = |_| panic!("prepared source readiness must not reopen inputs");
        let mut client = PreviewProcessorSourceClient::new(scope, &sources, &mut ready_publish);
        let mut blocked = None;
        match work.execute(
            &scratch,
            &mut EffectProcessorControl::uncancelled(),
            Some(&mut client),
            &mut blocked,
        ) {
            PreviewTimelineResolution::Ready(ready) => ready
                .plan
                .processor_sources
                .expect("root readiness retains the original source recipe"),
            result => panic!("original prepared execution must complete: {result:?}"),
        }
    };
    assert!(forwarded.shares_frozen_recipes(&sources));
    let forwarded = forwarded.with_policy(updated_policy);
    assert_eq!(forwarded.deadline(), updated_policy.deadline);
    #[expect(
        clippy::result_large_err,
        reason = "Keep the original source-request ownership/backpressure type without a rejection allocation"
    )]
    let mut no_new_work = |_| panic!("validating a frozen recipe must not dispatch work");
    let client = PreviewProcessorSourceClient::new(scope, &forwarded, &mut no_new_work);
    let root = work.closure.node(work.closure.root()).unwrap();
    assert!(client.snapshot_for_node(root).is_ok());
}
