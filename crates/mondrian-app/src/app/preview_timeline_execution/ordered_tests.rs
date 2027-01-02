//! End-to-end ordered admission without a native plug-in or a GPU.
use super::*;
use crate::app::preview_access_mode::{MediaPreviewRequestIntent, PreviewMediaWorkPolicy};
use crate::app::preview_frame_store::{PreviewFrameStoreAdapter, PreviewFrameStoreAdapterConfig};
use crate::app::preview_processor_feedback::PreviewProcessorFeedbackScope;
use crate::app::preview_processor_sources::{
    PreviewProcessorSourceClient, PreviewProcessorSourceRequest, PreviewProcessorSourceWork,
};
use mondrian_core::{ImageSampling, Rational, TimelineTime};
use mondrian_effects::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug, Clone)]
struct OrderedIdentity(Arc<AtomicUsize>);

impl EffectFloatProcessorFactory for OrderedIdentity {
    fn supports_image_output(&self) -> bool {
        true
    }
    fn alpha_contract(&self) -> EffectAlphaContract {
        EffectAlphaContract::IDENTITY
    }
    fn feedback_budget_bytes(&self) -> usize {
        0
    }
    fn storage(
        &self,
        _: EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<EffectFloatProcessorStorage> {
        EffectFloatProcessorStorage::new(1024, 64)
    }
    fn prepare(
        &self,
        _: EffectFloatProcessorPreparation,
        _: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        Ok(Box::new(self.clone()))
    }
}

impl EffectFloatProcessorInstance for OrderedIdentity {
    fn process(
        &mut self,
        _: &mut EffectFloatFrame,
        _: &serde_json::Value,
        _: i64,
        _: &mut EffectProcessorControl<'_>,
        _: &mut EffectProcessorResources<'_>,
    ) -> Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        panic!("ordered render requires a complete image")
    }

    fn produce_image(
        &mut self,
        _: EffectFloatProcessorPreparation,
        input: Option<EffectFloatImageInput<'_>>,
        _: ImageSampling,
        _: EffectProcessorInputRegion,
        _: &serde_json::Value,
        _: i64,
        _: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> Result<
        (EffectFloatImageOutput, Option<EffectProcessorFeedback>),
        EffectProcessorInvocationError,
    > {
        let input = input.expect("ordered primary");
        let layout = input.layout();
        resources
            .acquire_image_output(layout.pixel_bytes(), layout.pixel_bytes())
            .unwrap();
        let mut output = EffectFloatImage::from_frame(
            input.frame().unwrap().to_owned().unwrap(),
            layout.raster().unwrap().1,
        )
        .unwrap();
        if let Some(support) = layout.support() {
            output = output.with_support(support).unwrap();
        }
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok((EffectFloatImageOutput::Complete(output), None))
    }
}

fn require_ordered(sequence: &mut Sequence) -> Arc<AtomicUsize> {
    let calls = Arc::new(AtomicUsize::new(0));
    let key = format!("test.ordered.aux.{}", mondrian_core::EffectId::new());
    register_effect_definition(
        EffectDefinition::new(
            &key,
            "Ordered identity",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            state_model: EffectStateModel::StatefulSequential,
            resource_lifetime: EffectResourceLifetime::ContinuitySession,
            roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
            ..EffectExecutionContract::IDENTITY
        })
        .with_custom_float_processor_factory(
            Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
            None,
            EffectCachePolicy::Deterministic,
            Arc::new(OrderedIdentity(calls.clone())),
        ),
    )
    .unwrap();
    sequence.video_tracks[0].clips[0]
        .add_effect_node(instantiate_effect_node(EffectType::External(key)).unwrap());
    calls
}

fn ordered_fixture(
    sequence: &Sequence,
    children: &[Sequence],
    asset: Option<&mondrian_assets::AssetRecord>,
    budget: usize,
) -> (PreviewTimelineResolution, Vec<TimelineTime>, usize) {
    ordered_fixture_at(sequence, children, asset, budget, Run::Settled(1))
}

#[derive(Clone, Copy)]
enum Run {
    Settled(i64),
    PlaybackPair,
}

fn ordered_fixture_at(
    sequence: &Sequence,
    children: &[Sequence],
    asset: Option<&mondrian_assets::AssetRecord>,
    budget: usize,
    run: Run,
) -> (PreviewTimelineResolution, Vec<TimelineTime>, usize) {
    let color = sequence.settings.root_program_color_context(&Default::default()).unwrap();
    let grid = sequence.settings.resolution;
    let bytes = grid.width as usize * grid.height as usize * 16;
    let store = RefCell::new(PreviewFrameStoreAdapter::new(
        PreviewFrameStoreAdapterConfig { viewer_byte_budget: budget, ..Default::default() },
    ));
    let policy = PreviewMediaWorkPolicy {
        intent: MediaPreviewRequestIntent::Prefetch,
        access_mode: mondrian_media::PreviewDecodeAccessMode::RandomAccessStillFrame,
        deadline: None,
        demand_identity: None,
        direction: mondrian_media::PreviewPlaybackDirection::Forward,
    };
    let mut requested = Vec::new();
    let mut entered = 0;
    let mut playback = None;
    let scratch = RefCell::new(TimelineCompositeScratch::default());
    let programs = RefCell::new(PreparedVisualProgramCache::for_auxiliary_preview());
    let cancellation = ExecutionCancellationToken::new();
    let mut dispatch = |work: Arc<PreparedPreviewTimelineWork>| {
        entered += 1;
        let ids = work.ordered_media_assets().expect("must reach the ordered range worker");
        let mut assets = HashMap::new();
        if let Some(asset) = asset {
            assert!(ids.contains(&asset.id));
            assets.insert(asset.id, asset.clone());
        }
        let inputs = OrderedPreviewSources::new(
            assets,
            PreviewHardwareDecodeAdmissionState::default(),
            Default::default(),
            mondrian_media::PreviewRepresentationQuality::Full,
            Default::default(),
            store.borrow_mut().reserve_working_result(bytes).unwrap(),
        );
        let sources = PreviewProcessorSourceWork::from_node_bindings(policy, []);
        let scope = PreviewProcessorFeedbackScope {
            key: None,
            generation: 42,
            epoch: mondrian_playback::PlaybackEngine::default().snapshot().epoch,
        };
        let mut publish = |mut request: Box<PreviewProcessorSourceRequest>| {
            assert!(request.poll_with_store(
                &store,
                |key, _| {
                    assert_eq!(key.asset_id, asset.unwrap().id);
                    let time = key.source_sample().time();
                    requested.push(time);
                    let alpha = if time == TimelineTime::ZERO {
                        0.25
                    } else {
                        0.75
                    };
                    PreviewTimelineMediaFrame::Ready(
                        MediaPreviewFrame::from_working(
                            CpuColorFrame::working(WorkingRgbaF32Frame {
                                width: 4,
                                height: 2,
                                sampling: ImageSampling::UNIT_SQUARE,
                                alpha: ColorFrameAlpha::StraightCoverage,
                                color_space: color.working_color_space(),
                                data: vec![[0.0, 0.0, 0.0, alpha]; 8],
                            }),
                            Resolution { width: 4, height: 2 },
                            PreviewSemanticIdentity::from_test_fingerprint(
                                [requested.len() as u8; 32],
                            ),
                            FramePresentationQuality::Ready,
                            PreviewDecodeExecutionSummary::default(),
                        )
                        .with_source_key(key.clone()),
                    )
                },
                |_| panic!("no title"),
                |_| panic!("no title metadata")
            ));
            Ok(())
        };
        let mut client = PreviewProcessorSourceClient::new(scope, &sources, &mut publish);
        let result = work.execute_ordered(
            &inputs,
            &scratch,
            &mut EffectProcessorControl::uncancelled(),
            &mut client,
            &mut None,
            matches!(run, Run::PlaybackPair).then_some(&mut playback),
        );
        if matches!(run, Run::PlaybackPair) && entered == 1 {
            assert!(
                playback.is_some() && scratch.borrow().has_sequential_render(),
                "{result:?}"
            );
        } else {
            assert!(playback.is_none() && !scratch.borrow().has_sequential_render());
        }
        PreviewTimelineWorkPoll::Finished(result)
    };
    let mut resolve = |target| {
        resolve_preview_timeline_with_graph(
            PreviewTimelineFrameRequest::new(
                sequence,
                children,
                target,
                grid,
                PreviewResolutionScale::Full,
                color.clone(),
            )
            .with_ordered(true),
            PreviewTimelineSourceAdapters::new(&mut |_| panic!("no inline decode"), &mut |_| {
                panic!("no inline title")
            })
            .with_execution(&mut dispatch),
            PreviewTimelineGraph {
                programs: &programs,
                scratch: &RefCell::new(TimelineCompositeScratch::default()),
                dependency_observer: None,
                generation: 42,
                cancellation: &cancellation,
                author_snapshot: None,
                heterogeneous_graph_budget: standalone_preview_heterogeneous_graph_budget(),
            },
            None,
        )
    };
    let (result, expected) = match run {
        Run::Settled(frame) => (resolve(frame), 1),
        Run::PlaybackPair => {
            let first = resolve(0);
            let PreviewTimelineResolution::Ready(first) = first else {
                panic!("{first:?}");
            };
            assert_eq!(
                first.ordered_projection.unwrap().unavailable_queries[0].sequence_time,
                TimelineTime::ZERO
            );
            (resolve(1), 2)
        }
    };
    assert_eq!(entered, expected, "ordered dispatch skipped: {result:?}");
    let live = store.borrow().diagnostics().viewer_aggregate_reserved_bytes;
    (result, requested, live)
}

fn simulation_sequence(asset: &mondrian_assets::AssetRecord) -> Sequence {
    let kind = EffectType::WaveWorld;
    let mut effect = instantiate_effect_node(kind.clone()).unwrap();
    effect
        .set_static_value_by_parameter(
            &kind.parameter_id("ground").unwrap(),
            mondrian_core::PropertyValue::VisualSource(VisualSourceReference::Asset {
                asset_id: asset.id,
                retime: Default::default(),
            }),
        )
        .unwrap();
    effect
        .set_static_value_by_parameter(
            &kind.parameter_id("wave_strength").unwrap(),
            mondrian_core::PropertyValue::Float(1.),
        )
        .unwrap();
    let mut sequence = auxiliary_sequence_with_effect(effect);
    sequence.settings.frame_rate = Rational::new(24, 1);
    sequence
}

#[test]
fn preview_worker_binds_simulation_assets_before_resolving_the_root_route() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    verify_preview_simulation_worker(SimulationFixture::Asset);
}

#[test]
fn preview_worker_binds_temporal_simulation_assets_on_each_admitted_tap_clock() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    verify_preview_simulation_worker(SimulationFixture::Temporal);
}

#[test]
fn preview_worker_renders_simulation_sequence_history_at_each_source_instant() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    verify_preview_simulation_worker(SimulationFixture::Sequence);
}

#[derive(Clone, Copy, PartialEq)]
enum SimulationFixture {
    Asset,
    Temporal,
    Sequence,
}

/// Run a non-ordered Preview through the worker's actual source transport.
/// Even a solid owner can depend on a historical visual sequence. The inline
/// executor has neither the frozen range nor a client for those reads.
pub(super) fn resolve_solid_worker(
    request: PreviewTimelineFrameRequest<'_>,
    programs: PreparedVisualProgramCache,
    resolver: &mut PreviewAuxiliaryAssetResolver<'_>,
    frame_at: impl Fn(TimelineTime) -> PreviewTimelineMediaFrame,
    capture: impl Fn(
        &std::collections::BTreeSet<AssetId>,
    ) -> HashMap<AssetId, mondrian_assets::AssetRecord>,
) -> (PreviewTimelineResolution, Vec<TimelineTime>) {
    let store = RefCell::new(PreviewFrameStoreAdapter::new(
        PreviewFrameStoreAdapterConfig { viewer_byte_budget: 1 << 22, ..Default::default() },
    ));
    let mut ticks = Vec::new();
    let mut dispatch = |work: Arc<PreparedPreviewTimelineWork>| {
        assert!(work.needs_visual_worker());
        assert!(work.ordered_media_assets().is_none());
        work.freeze_sparse_sources(|ids| {
            Ok(OrderedPreviewSources::new(
                capture(ids),
                PreviewHardwareDecodeAdmissionState::default(),
                Default::default(),
                mondrian_media::PreviewRepresentationQuality::Full,
                Default::default(),
                None,
            ))
        })
        .unwrap();
        let sources = work
            .processor_sources(
                PreviewMediaWorkPolicy {
                    intent: MediaPreviewRequestIntent::Prefetch,
                    access_mode: mondrian_media::PreviewDecodeAccessMode::RandomAccessStillFrame,
                    deadline: None,
                    demand_identity: None,
                    direction: mondrian_media::PreviewPlaybackDirection::Forward,
                },
                |_| panic!("solid owner has no deferred media recipes"),
            )
            .unwrap();
        let scope = PreviewProcessorFeedbackScope {
            key: None,
            generation: 42,
            epoch: mondrian_playback::PlaybackEngine::default().snapshot().epoch,
        };
        let mut publish = |mut request: Box<PreviewProcessorSourceRequest>| {
            assert!(request.poll_with_store(
                &store,
                |key, _| {
                    ticks.push(key.source_sample().time());
                    frame_at(key.source_sample().time())
                },
                |_| panic!("no title"),
                |_| panic!("no title metadata")
            ));
            Ok(())
        };
        work.admit_auxiliary_working_set(&mut store.borrow_mut()).unwrap();
        work.validate_auxiliary_working_set().unwrap();
        let mut client = PreviewProcessorSourceClient::new(scope, &sources, &mut publish);
        PreviewTimelineWorkPoll::Finished(work.execute(
            &RefCell::new(TimelineCompositeScratch::default()),
            &mut EffectProcessorControl::uncancelled(),
            Some(&mut client),
            &mut None,
        ))
    };
    let result = resolve_preview_timeline_with_graph(
        request,
        PreviewTimelineSourceAdapters::new(
            &mut |media: PreviewTimelineMediaRequest| frame_at(media.source_sample.time()),
            &mut |_| panic!("no title"),
        )
        .with_auxiliary_assets(resolver)
        .with_execution(&mut dispatch),
        PreviewTimelineGraph {
            programs: &RefCell::new(programs),
            scratch: &RefCell::new(TimelineCompositeScratch::default()),
            generation: 42,
            cancellation: &ExecutionCancellationToken::new(),
            author_snapshot: None,
            dependency_observer: None,
            heterogeneous_graph_budget: standalone_preview_heterogeneous_graph_budget(),
        },
        None,
    );
    (result, ticks)
}

fn verify_preview_simulation_worker(case: SimulationFixture) {
    let (_root, asset) = asset_fixture(Some(Duration::from_secs(2)));
    let mut sequence = simulation_sequence(&asset);
    let mut children = Vec::new();
    if case == SimulationFixture::Sequence {
        // The displayed picture reads frame 5. Only actual child traversal
        // can request the masked source on the five earlier 120 Hz ticks.
        let mut child = auxiliary_matte_sequence(asset.id);
        child.settings.frame_rate = Rational::new(120, 1);
        sequence.video_tracks[0].clips[0].effects[0]
            .set_static_value_by_parameter(
                &EffectType::WaveWorld.parameter_id("ground").unwrap(),
                mondrian_core::PropertyValue::VisualSource(VisualSourceReference::Sequence {
                    sequence_id: child.id,
                    retime: Default::default(),
                }),
            )
            .unwrap();
        children.push(child);
    }
    if case == SimulationFixture::Temporal {
        let mut echo = instantiate_effect_node(EffectType::Echo).unwrap();
        echo.set_static_value_by_parameter(
            &EffectType::Echo.parameter_id("echo_time").unwrap(),
            mondrian_core::PropertyValue::Float(-1.0 / 32.0),
        )
        .unwrap();
        sequence.video_tracks[0].clips[0].add_effect_node(echo);
    }
    let mut admitted = Vec::new();
    let grid = sequence.settings.resolution;
    let color = sequence.settings.root_program_color_context(&Default::default()).unwrap();
    let frame_at = |time| {
        let mut intent = request(&asset, time, VisualSourceBoundary::Clamp);
        intent.target_resolution = grid;
        intent.input_color = color.media_input(false);
        ready(&planned(&asset, &intent), 8)
    };
    let (result, ticks) = resolve_solid_worker(
        PreviewTimelineFrameRequest::new(
            &sequence,
            &children,
            1,
            grid,
            PreviewResolutionScale::Full,
            color.clone(),
        ),
        PreparedVisualProgramCache::default(),
        &mut |intent| {
            admitted.push(intent.sequence_time);
            Ok(planned(&asset, intent))
        },
        frame_at,
        |ids| {
            assert!(case == SimulationFixture::Sequence);
            assert!(ids.contains(&asset.id));
            HashMap::from([(asset.id, asset.clone())])
        },
    );
    let PreviewTimelineResolution::Ready(output) = result else {
        panic!("{result:?}")
    };
    if case == SimulationFixture::Temporal {
        assert!(admitted.contains(&TimelineTime::new(1, 24).unwrap()));
        assert!(admitted.contains(&TimelineTime::new(1, 96).unwrap()));
        for tick in 0..5 {
            assert!(ticks.contains(&TimelineTime::new(tick, 120).unwrap()));
        }
        let pixels = crate::app::preview_cpu_execution::composite_resolved_preview_working(
            grid.width,
            grid.height,
            &output.plan.elements,
            &output.plan.color_context,
            output.plan.sampling,
            &mut TimelineCompositeScratch::default(),
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap()
        .frame;
        assert_eq!(pixels.rgba_f32().data.len(), 3);
        assert!(pixels.rgba_f32().data.iter().flatten().all(|v| v.is_finite()));
        return;
    }
    assert_eq!(
        ticks,
        (0..5).map(|tick| TimelineTime::new(tick, 120).unwrap()).collect::<Vec<_>>()
    );
    let ResolvedPreviewElement::WithAuxiliary { inputs, .. } = &output.plan.elements[0] else {
        panic!("simulation must retain the present Asset for shading");
    };
    assert!(!inputs[0].graph.needs_simulation_history());
}

#[test]
fn ordered_worker_replays_simulation_assets_at_subframe_times_and_releases_transport() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let (_root, asset) = asset_fixture(Some(Duration::from_secs(2)));
    let mut sequence = simulation_sequence(&asset);
    let calls = require_ordered(&mut sequence);
    let (result, requested, live) = ordered_fixture(&sequence, &[], Some(&asset), 1 << 22);
    let PreviewTimelineResolution::Ready(output) = result else {
        panic!("{result:?}")
    };
    // A settled seek finishes the full occupied sequential window, even
    // when the selected display frame is #1. This Clip lasts two seconds
    // at 24 fps. Only playback pauses the traversal at the selected frame.
    assert_eq!(calls.load(Ordering::SeqCst), 48);
    for frame in 0..48 {
        assert!(
            requested.contains(&TimelineTime::new(frame, 24).unwrap()),
            "missing display sample {frame}"
        );
    }
    // Requests between output frames cannot come from ordinary current inputs.
    let ticks = requested
        .into_iter()
        .filter(|&time| time > TimelineTime::ZERO && time < TimelineTime::new(1, 24).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        ticks,
        (1..5).map(|tick| TimelineTime::new(tick, 120).unwrap()).collect::<Vec<_>>()
    );
    assert_eq!(live, 3 * 16 + output.ordered_projection.unwrap().bytes);
}

#[test]
fn ordered_worker_reads_each_auxiliary_asset_sample_on_its_actual_grid() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let (_root, asset) = asset_fixture(Some(Duration::from_secs(2)));
    let mut sequence = auxiliary_matte_sequence(asset.id);
    sequence.settings.frame_rate = Rational::new(1, 1);
    let calls = require_ordered(&mut sequence);
    let (result, requested, live) = ordered_fixture(&sequence, &[], Some(&asset), 1024 * 1024);
    let PreviewTimelineResolution::Ready(output) = result else {
        panic!("{result:?}");
    };
    assert_eq!(
        requested,
        [TimelineTime::ZERO, TimelineTime::new(1, 1).unwrap()]
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let pixels = output.plan.working.as_ref().unwrap().rgba_f32();
    for pixel in &pixels.data {
        assert!(
            (pixel[0] - 0.75).abs() < 1e-6 && (pixel[3] - 1.0).abs() < 1e-6,
            "{pixel:?}"
        );
    }
    let evidence = output.ordered_projection.unwrap();
    assert_eq!(evidence.available_queries.len(), 1);
    assert_eq!(evidence.available_queries[0].0.sequence_time, requested[1]);
    assert_eq!(
        live,
        3 * 16 + evidence.bytes,
        "temporary registrations must retire"
    );
}

#[test]
fn ordered_worker_refuses_unfunded_auxiliary_pixels_before_dsp() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let (_root, asset) = asset_fixture(Some(Duration::from_secs(2)));
    let mut sequence = auxiliary_matte_sequence(asset.id);
    sequence.settings.frame_rate = Rational::new(1, 1);
    let calls = require_ordered(&mut sequence);
    let (result, _, live) = ordered_fixture(&sequence, &[], Some(&asset), 3 * 16);
    let PreviewTimelineResolution::Unavailable { reason } = result else {
        panic!("{result:?}");
    };
    assert!(
        reason.detail().contains("auxiliary working pixels"),
        "{reason:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(live, 0);
}

#[test]
fn ordered_worker_projects_missing_sequence_and_renders_present_child() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let mut child = Sequence::new("animated mask");
    child.settings.resolution = Resolution { width: 3, height: 1 };
    child.settings.frame_rate = Rational::new(1, 1);
    child.video_tracks[0]
        .add_clip(
            mondrian_timeline::Clip::new_solid_color(
                AssetId::new(),
                mondrian_core::Color::WHITE,
                TimelineTime::ZERO,
                TimelineTime::new(2, 1).unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
    let mut root = auxiliary_matte_sequence(AssetId::new());
    root.settings.frame_rate = child.settings.frame_rate;
    let matte = super::projection_tests::set_matte_source(
        &mut root,
        VisualSourceReference::Sequence { sequence_id: child.id, retime: Default::default() },
    );
    let calls = require_ordered(&mut root);
    for children in [std::slice::from_ref(&child), &[][..]] {
        let (result, requests, _) = ordered_fixture(&root, children, None, 1024 * 1024);
        let PreviewTimelineResolution::Ready(output) = result else {
            panic!("{result:?}");
        };
        assert!(requests.is_empty());
        let expected = if children.is_empty() { 0.0 } else { 1.0 };
        for pixel in &output.plan.working.as_ref().unwrap().rgba_f32().data {
            assert!(
                (pixel[0] - expected).abs() < 1e-6 && (pixel[3] - 1.0).abs() < 1e-6,
                "{pixel:?}"
            );
        }
        if children.is_empty() {
            assert!(output
                .ordered_projection
                .unwrap()
                .notices
                .iter()
                .any(|notice| notice.fallback.effect_id() == matte));
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 4);
}

#[test]
fn ordered_worker_reuses_projected_processor_ownership_across_playback_turns() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let mut sequence = auxiliary_matte_sequence(AssetId::new());
    sequence.settings.frame_rate = Rational::new(1, 1);
    let calls = require_ordered(&mut sequence);
    let (result, requests, _) =
        ordered_fixture_at(&sequence, &[], None, 1024 * 1024, Run::PlaybackPair);
    let PreviewTimelineResolution::Ready(output) = result else {
        panic!("{result:?}");
    };
    assert_eq!(
        output.ordered_projection.unwrap().unavailable_queries[0].sequence_time,
        TimelineTime::ONE
    );
    assert_eq!(
        output.plan.working.unwrap().rgba_f32().data,
        [[0.0, 0.0, 0.0, 1.0]; 3]
    );
    assert!(requests.is_empty());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn ordered_worker_samples_the_original_clip_prefix_for_each_delayed_tile() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let mut sequence = super::projection_tests::historical_collage_sequence();
    let calls = require_ordered(&mut sequence);
    let (result, requests, _) =
        ordered_fixture_at(&sequence, &[], None, 1024 * 1024, Run::Settled(4));
    let PreviewTimelineResolution::Ready(output) = result else {
        panic!("{result:?}");
    };
    assert!(requests.is_empty());
    let frame = output.plan.working.unwrap();
    let pixels = &frame.rgba_f32().data;
    assert!(
        pixels[0][1] > pixels[1][1] && pixels[1][1] > pixels[2][1],
        "{pixels:?}"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        16,
        "prefixes must not advance the owner"
    );
}

#[test]
fn ordered_worker_binds_an_earlier_clip_and_reports_its_reordering() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let mut root = auxiliary_matte_sequence(AssetId::new());
    root.settings.frame_rate = Rational::new(1, 1);
    // The independent source is outside the presentation window at frame 1.
    // Its clamped picture must be read through the Clip target only.
    let source = mondrian_timeline::Clip::new_solid_color(
        AssetId::new(),
        mondrian_core::Color::WHITE,
        TimelineTime::new(3, 2).unwrap(),
        TimelineTime::new(1, 2).unwrap(),
    )
    .unwrap();
    let matte = super::projection_tests::set_matte_source(
        &mut root,
        VisualSourceReference::Clip { clip_id: source.id, retime: Default::default() },
    );
    let calls = require_ordered(&mut root);
    root.video_tracks[1].add_clip(source).unwrap();
    for valid in [true, false] {
        root.video_tracks.swap(0, 1);
        let (result, requests, _) = ordered_fixture(&root, &[], None, 1024 * 1024);
        let PreviewTimelineResolution::Ready(output) = result else {
            panic!("{result:?}");
        };
        assert!(requests.is_empty());
        let red = if valid { 1.0 } else { 0.0 };
        assert_eq!(
            output.plan.working.unwrap().rgba_f32().data,
            [[red, 0.0, 0.0, 1.0]; 3]
        );
        if !valid {
            assert!(output
                .ordered_projection
                .unwrap()
                .notices
                .iter()
                .any(|notice| notice.fallback.effect_id() == matte));
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 4);
}

#[test]
fn ordered_worker_projects_missing_assets_per_consumer_before_preflight() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let mut sequence = auxiliary_matte_sequence(AssetId::new());
    sequence.settings.frame_rate = Rational::new(1, 1);
    let consumer = sequence.video_tracks[0].clips[0].effects[0].id;
    let calls = require_ordered(&mut sequence);
    let (result, requests, _) = ordered_fixture(&sequence, &[], None, 1024 * 1024);
    let PreviewTimelineResolution::Ready(output) = result else {
        panic!("{result:?}");
    };
    assert!(requests.is_empty());
    assert_eq!(
        output.plan.working.unwrap().rgba_f32().data,
        [[0.0, 0.0, 0.0, 1.0]; 3]
    );
    assert!(output.plan.cache_key.requires_auxiliary_revalidation);
    let projection = output.ordered_projection.unwrap();
    assert_eq!(projection.unavailable_queries.len(), 1);
    assert_eq!(
        projection.unavailable_queries[0].sequence_time,
        TimelineTime::ONE
    );
    assert_eq!(projection.notices[0].fallback.effect_id(), consumer);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn ordered_worker_calibrates_an_earlier_media_clip_once_before_rendering_it() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    // The requested second has only a sequential solid. The preceding sample
    // adds media with its own fixed 24 fps calibration, absent at dispatch.
    let (_root, asset) = asset_fixture(Some(Duration::from_secs(2)));
    let mut root = Sequence::new("ordered calibration");
    root.settings.frame_rate = Rational::new(1, 1);
    root.settings.resolution = Resolution { width: 4, height: 2 };
    let solid = mondrian_timeline::Clip::new_solid_color(
        AssetId::new(),
        mondrian_core::Color::WHITE,
        TimelineTime::ZERO,
        TimelineTime::new(2, 1).unwrap(),
    )
    .unwrap();
    root.video_tracks[0].add_clip(solid).unwrap();
    let calls = require_ordered(&mut root);
    root.add_video_track();
    let mut clip = mondrian_timeline::Clip::new(
        asset.id,
        TimelineTime::ZERO,
        TimelineTime::new(1, 1).unwrap(),
    )
    .unwrap();
    clip.media_interpretation_mut().unwrap().color_space_override =
        Some(mondrian_core::ColorSpace::Rec709);
    let mut denoise = instantiate_effect_node(EffectType::Denoise).unwrap();
    denoise
        .set_static_value_by_parameter(
            &EffectType::Denoise.parameter_id("sample_frame").unwrap(),
            mondrian_core::PropertyValue::Int(4),
        )
        .unwrap();
    clip.add_effect_node(denoise);
    root.video_tracks.last_mut().unwrap().add_clip(clip).unwrap();
    let (result, requests, live) = ordered_fixture(&root, &[], Some(&asset), 1024 * 1024);
    let PreviewTimelineResolution::Ready(output) = result else {
        panic!("{result:?}");
    };
    assert_eq!(
        requests,
        [TimelineTime::new(4, 24).unwrap(), TimelineTime::ZERO]
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(output
        .plan
        .working
        .unwrap()
        .rgba_f32()
        .data
        .iter()
        .all(|p| p[0] > 0.99 && p[3] > 0.99));
    assert_eq!(live, 4 * 2 * 16);
}

#[test]
fn ordered_worker_prepares_clean_plate_references_per_sample() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let mut plate = EffectNode::with_defaults(EffectType::CleanPlate);
    plate
        .set_static_value_by_parameter(
            &EffectType::CleanPlate.parameter_id("alignment").unwrap(),
            mondrian_core::PropertyValue::Enum("frozen".into()),
        )
        .unwrap();
    let mut root = auxiliary_sequence_with_effect(plate);
    root.settings.frame_rate = Rational::new(1, 1);
    root.settings.resolution = Resolution { width: 8, height: 6 };
    root.video_tracks[0].clips[0]
        .set_solid_color(mondrian_core::Color::WHITE)
        .unwrap();
    let calls = require_ordered(&mut root);
    let (result, requests, _) = ordered_fixture(&root, &[], None, 1024 * 1024);
    let PreviewTimelineResolution::Ready(output) = result else {
        panic!("{result:?}");
    };
    assert!(requests.is_empty());
    assert!(output.ordered_plates.is_some());
    assert!(output
        .plan
        .working
        .unwrap()
        .rgba_f32()
        .data
        .iter()
        .all(|p| p[0] > 0.99 && p[3] > 0.99));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}
