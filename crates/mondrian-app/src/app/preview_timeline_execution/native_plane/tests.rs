use std::path::Path;

use super::*;
use crate::app::preview_access_mode::{
    MediaPreviewRequestIntent, PreviewMediaWorkPolicy, PreviewPictureSource,
};
use crate::app::preview_frame_store::{PreviewFrameStoreAdapter, PreviewFrameStoreAdapterConfig};
use crate::app::preview_processor_feedback::PreviewProcessorFeedbackScope;
use crate::app::preview_processor_sources::{
    PreviewProcessorSourceClient, PreviewProcessorSourceRequest,
};
use mondrian_core::{ColorFrameAlpha, MediaFileFingerprint, PropertyValue, TimelineTime};
use mondrian_effects::{instantiate_effect_node, EffectProcessorControl, EffectType};
use mondrian_media::{
    PreviewDecodeKey, PreviewDecodeRepresentation, PreviewDecodeSource, PreviewSourceColorContract,
};
use mondrian_renderer::GpuVisualAuxiliaryPicture;

#[path = "../../../../../mondrian-media/tests/support/native_plane.rs"]
mod fixture;

const SIZE: Resolution = Resolution {
    width: fixture::WIDTH as u32,
    height: fixture::HEIGHT as u32,
};
const SAMPLES: usize = fixture::WIDTH * fixture::HEIGHT;

fn sequence(kind: EffectType, temporal: bool) -> Sequence {
    let mut sequence = Sequence::new("Native plane preview");
    sequence.settings.resolution = SIZE;
    let mut clip = mondrian_timeline::Clip::new(
        AssetId::new(),
        TimelineTime::ZERO,
        TimelineTime::new(2, 1).unwrap(),
    )
    .unwrap();
    let mut effect = instantiate_effect_node(kind.clone()).unwrap();
    let mut set = |key: &str, value: PropertyValue| {
        effect
            .set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
            .unwrap();
    };
    if kind == EffectType::DepthMatte {
        set("depth", PropertyValue::Float(5.0));
    } else if kind == EffectType::DepthBlur {
        // A depth matte creates a hard coverage edge at the Z transition.
        // Both effects must observe the same raw plane even on temporal taps.
        let mut matte = instantiate_effect_node(EffectType::DepthMatte).unwrap();
        matte
            .set_static_value_by_parameter(
                &EffectType::DepthMatte.parameter_id("depth").unwrap(),
                PropertyValue::Float(5.),
            )
            .unwrap();
        clip.add_effect_node(matte);
        set("depth_source", PropertyValue::Enum("native_z".into()));
        set("source_z_focus", PropertyValue::Float(2.));
        set("radius_x", PropertyValue::Float(4.));
    } else if kind == EffectType::MultiIdMatte {
        set("id_list", PropertyValue::Text("wall,0x3f800002".into()));
    } else if kind == EffectType::Fog3D {
        set("start_depth", PropertyValue::Float(2.0));
        set("end_depth", PropertyValue::Float(8.0));
    } else {
        set("channel", PropertyValue::Enum("object".into()));
        set("id", PropertyValue::Int(7));
        set("use_coverage", PropertyValue::Bool(true));
    }
    clip.add_effect_node(effect);
    if temporal {
        clip.add_effect_node(super::super::tests::temporal_blend_effect(
            TimelineTime::new(1, 24).unwrap(),
        ));
    }
    sequence.video_tracks[0].add_clip(clip).unwrap();
    sequence
}

fn original_key(path: &Path, request: PreviewTimelineMediaRequest) -> MediaPreviewKey {
    let fingerprint = MediaFileFingerprint::capture(path);
    let color = PreviewSourceColorContract::new(
        ColorSpace::LinearRec709,
        mondrian_media::DecodedVideoRangeContract::OverrideFull,
    );
    let mut key = MediaPreviewKey::test_cpu(
        path.to_owned(),
        fingerprint,
        TimelineTime::ZERO,
        SIZE,
        color,
    );
    key.asset_id = request.asset_id;
    key.original_picture = Some(PreviewPictureSource {
        fingerprint,
        video_stream_index: 0,
        extent: Some(mondrian_timeline::PictureSourceExtent::Still),
    });
    key.decode = PreviewDecodeKey::new(
        PreviewDecodeSource::from_frozen_cpu_stream(path.to_owned(), fingerprint, 0, SIZE)
            .unwrap()
            .with_still_image_source(),
        request.source_sample,
        PreviewDecodeRepresentation::NativeCpu,
        color,
    )
    .unwrap();
    assert_eq!(
        key.source_sample(),
        mondrian_core::SourceSampleTarget::covering(TimelineTime::ZERO)
    );
    key
}

fn original_frame(path: &Path, request: PreviewTimelineMediaRequest) -> PreviewTimelineMediaFrame {
    let color_space = request.input_color.working_color_space;
    let key = original_key(path, request);
    PreviewTimelineMediaFrame::Ready(
        MediaPreviewFrame::from_working(
            CpuColorFrame::working(WorkingRgbaF32Frame {
                width: SIZE.width,
                height: SIZE.height,
                data: vec![[0.8, 0.2, 0.1, 1.]; SAMPLES],
                sampling: ImageSampling::UNIT_SQUARE,
                alpha: ColorFrameAlpha::StraightCoverage,
                color_space,
            }),
            SIZE,
            PreviewSemanticIdentity::from_test_fingerprint([71; 32]),
            FramePresentationQuality::Ready,
            PreviewDecodeExecutionSummary::default(),
        )
        .with_source_key(key),
    )
}

fn run(
    path: &Path,
    sequence: &Sequence,
    store: &RefCell<PreviewFrameStoreAdapter>,
) -> PreviewTimelineResolution {
    run_with_inspection(path, sequence, store, |_, _| {})
}

// Inspect the actual worker inputs independently of the resulting Viewer
// layer. The source-grid program consumes these planes before that layer
// exists, including when there is just one sample time.
fn run_with_inspection(
    path: &Path,
    sequence: &Sequence,
    store: &RefCell<PreviewFrameStoreAdapter>,
    mut inspect: impl FnMut(&PreparedPreviewTimelineWork, &mut PreviewProcessorSourceClient<'_>),
) -> PreviewTimelineResolution {
    let context = sequence.settings.root_program_color_context(&Default::default()).unwrap();
    let mut dispatch = |work: Arc<PreparedPreviewTimelineWork>| {
        assert!(
            work.needs_visual_worker(),
            "native I/O must never run in UI resolution"
        );

        let policy = PreviewMediaWorkPolicy {
            intent: MediaPreviewRequestIntent::Prefetch,
            access_mode: mondrian_media::PreviewDecodeAccessMode::RandomAccessStillFrame,
            deadline: None,
            demand_identity: None,
            direction: mondrian_media::PreviewPlaybackDirection::Forward,
        };
        let sources = work
            .processor_sources(policy, |request| Ok(original_key(path, request)))
            .unwrap();
        let scope = PreviewProcessorFeedbackScope {
            key: None,
            generation: 42,
            epoch: mondrian_playback::PlaybackEngine::default().snapshot().epoch,
        };
        let mut publish = |mut request: Box<PreviewProcessorSourceRequest>| {
            assert!(request.poll_with_store(
                store,
                |_, _| panic!("already admitted original"),
                |_| panic!("no title"),
                |_| panic!("no title metadata"),
            ));
            Ok(())
        };
        let mut client = PreviewProcessorSourceClient::new(scope, &sources, &mut publish);
        inspect(&work, &mut client);
        if let Err(reason) = work.admit_auxiliary_working_set(&mut store.borrow_mut()) {
            return PreviewTimelineWorkPoll::Finished(PreviewTimelineResolution::Unavailable {
                reason,
            });
        }
        work.validate_auxiliary_working_set().unwrap();
        let result = work.execute(
            &RefCell::new(TimelineCompositeScratch::default()),
            &mut EffectProcessorControl::uncancelled(),
            Some(&mut client),
            &mut None,
        );
        PreviewTimelineWorkPoll::Finished(result)
    };
    resolve_preview_timeline_with_graph(
        PreviewTimelineFrameRequest::new(
            sequence,
            &[],
            4,
            SIZE,
            PreviewResolutionScale::Full,
            context,
        ),
        PreviewTimelineSourceAdapters::new(
            &mut |request| original_frame(path, request),
            &mut |_| panic!("no title"),
        )
        .with_execution(&mut dispatch),
        PreviewTimelineGraph {
            programs: &RefCell::new(PreparedVisualProgramCache::default()),
            scratch: &RefCell::new(TimelineCompositeScratch::default()),
            generation: 42,
            cancellation: &ExecutionCancellationToken::new(),
            author_snapshot: None,
            dependency_observer: None,
            heterogeneous_graph_budget: standalone_preview_heterogeneous_graph_budget(),
        },
        None,
    )
}

fn store(bytes: usize) -> RefCell<PreviewFrameStoreAdapter> {
    RefCell::new(PreviewFrameStoreAdapter::new(
        PreviewFrameStoreAdapterConfig { viewer_byte_budget: bytes, ..Default::default() },
    ))
}

fn read_planes(
    work: &PreparedPreviewTimelineWork,
    client: &mut PreviewProcessorSourceClient<'_>,
) -> ResolvedNodeAuxiliaries {
    let node = work.closure.node(work.closure.root()).unwrap();
    let mut planes = ResolvedNodeAuxiliaries::new();
    PlaneReader {
        sources: &work.sources,
        scratch: &RefCell::new(TimelineCompositeScratch::default()),
        client,
        control: &mut EffectProcessorControl::uncancelled(),
    }
    .read_into(node, slots(node).unwrap(), 0, &mut planes)
    .unwrap_or_else(|_| panic!("native plane registration failed"));
    planes
}

fn registered_layer(
    path: &Path,
    work: &PreparedPreviewTimelineWork,
    client: &mut PreviewProcessorSourceClient<'_>,
) -> ResolvedPreviewElement {
    use crate::app::preview_auxiliary::{
        PreviewAuxiliaryEvidence, ResolvedPreviewAuxiliaryInputs, ResolvedPreviewAuxiliarySource,
    };
    let node = work.closure.node(work.closure.root()).unwrap();
    let mut planes = read_planes(work, client);
    assert_eq!(planes.len(), 1);
    let mut binding = None;
    node.evaluation()
        .visit_temporal_auxiliary_demands(
            |key, graph, _| {
                assert!(binding.replace((key, Arc::clone(graph))).is_none());
                Ok::<_, ()>(())
            },
            |_| (),
        )
        .unwrap();
    let (key, graph) = binding.unwrap();
    let plane = planes.remove(&key).unwrap();
    let PreviewTimelineMediaFrame::Ready(frame) = original_frame(path, request(node, key).unwrap())
    else {
        unreachable!()
    };
    let (primary_extent, primary_sampling) = frame.cpu_image_domain().unwrap();
    let evidence = ResolvedAuxiliaryVisualEvidence {
        address: key.address,
        sequence_id: node.sequence_id(),
        revision: node.sequence_revision(),
        time: mondrian_core::VisualSourceTimeSample {
            requested_time: node.time(),
            source_sample: Some(mondrian_core::SourceSampleTarget::covering(node.time())),
            out_of_range: false,
        },
        domain: plane.cpu_image_domain().unwrap(),
        working_color_space: node.color_context().working_color_space(),
    };
    ResolvedPreviewElement::WithAuxiliary {
        element: Box::new(ResolvedPreviewElement::Media {
            frame,
            opacity: 1.,
            blend_mode: mondrian_core::types::BlendMode::Normal,
            transform: [1., 0., 0., 0., 1., 0.],
            effect_graph: Arc::clone(&graph),
            prepared_effect_route: None,
            frame_seed: 0,
        }),
        inputs: Box::new([ResolvedPreviewAuxiliaryInputs {
            graph,
            side: mondrian_renderer::TimelineAuxiliarySide::Element,
            primary_extent,
            primary_sampling,
            sources: Box::new([ResolvedPreviewAuxiliarySource {
                slot: key.slot,
                evidence: PreviewAuxiliaryEvidence::Visual(Box::new(evidence)),
                frame: Some(plane),
            }]),
            projection_context: None,
        }]),
    }
}

#[test]
fn native_plane_preview_registers_the_same_raw_values_for_cpu_and_gpu_and_pins_capacity() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("still.exr");
    fixture::write_picture(&path, true);
    for (effect, alpha, right) in [
        (EffectType::DepthMatte, 1.0, [8.0, 0.0, 0.0, 1.0]),
        (EffectType::IdMatte, 0.25, [7.0, 1.0, 0.25, 1.0]),
    ] {
        let seq = sequence(effect, false);
        let store = store(1 << 20);
        let result = run_with_inspection(&path, &seq, &store, |work, client| {
            assert_eq!(work.auxiliary_preparation_bytes, SAMPLES * 16);
            let layers = [registered_layer(&path, work, client)];
            assert_eq!(
                store.borrow().diagnostics().viewer_aggregate_reserved_bytes,
                SAMPLES * 16
            );
            let mut scratch = TimelineCompositeScratch::default();
            let prepared = crate::app::preview_auxiliary::prepare_viewer_auxiliary_rasters(
                &layers,
                &mut scratch,
            )
            .unwrap();
            let cpu = prepared[0].inputs();
            let gpu = prepared[0].gpu_inputs();
            let GpuVisualAuxiliaryPicture::Cpu(frame) = &gpu[0].picture else {
                panic!("expected original data")
            };
            assert_eq!(frame.rgba_f32().data[fixture::WIDTH - 1], right);
            assert!(std::ptr::eq(
                frame.rgba_f32().data.as_slice(),
                cpu[0].raster.frame.pixels()
            ));
            let guards = crate::app::preview_viewer_plan::resolved_preview_media_residency(&layers);
            drop(cpu);
            drop(gpu);
            drop(prepared);
            drop(layers);
            assert_eq!(
                store.borrow().diagnostics().viewer_aggregate_reserved_bytes,
                SAMPLES * 16
            );
            drop(guards);
            assert_eq!(
                store.borrow().diagnostics().viewer_aggregate_reserved_bytes,
                0
            );
        });
        let PreviewTimelineResolution::Ready(output) = result else {
            panic!("{result:?}");
        };
        let layers = &output.plan.elements;
        assert!(matches!(
            layers.as_slice(),
            [ResolvedPreviewElement::Media { .. }]
        ));
        assert_eq!(
            store.borrow().diagnostics().viewer_aggregate_reserved_bytes,
            0
        );
        let mut scratch = TimelineCompositeScratch::default();
        let converted = crate::app::preview_cpu_execution::composite_resolved_preview_working(
            SIZE.width,
            SIZE.height,
            layers,
            &output.plan.color_context,
            output.plan.sampling,
            &mut scratch,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        let pixels = &converted.frame.rgba_f32().data;
        assert!((pixels[0][3] - alpha).abs() < 1e-6);
        assert_eq!(pixels[fixture::WIDTH - 1][3], 0.0);
    }
}

#[test]
fn native_plane_preview_rejects_missing_channels_and_short_grants_and_invalidates_native_cache() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("still.exr");
    let seq = sequence(EffectType::DepthMatte, false);
    fixture::write_picture(&path, false);
    let ample = store(1 << 20);
    assert!(matches!(
        run(&path, &seq, &ample),
        PreviewTimelineResolution::Unavailable { .. }
    ));
    fixture::write_picture(&path, true);
    let source = NativePlaneSource {
        path: path.clone(),
        revision: MediaFileFingerprint::capture(&path),
        encoded: [SIZE.width, SIZE.height],
        video_stream: 0,
    };
    let plan = source.plan(PlaneKind::Depth).unwrap();
    let catalog = source.catalog_bytes().unwrap();
    assert!(catalog > 0);
    // The scheduled source-grid input owns a temporal pixel copy while
    // the directory and decoding reservation are still live.
    let required = SAMPLES * 16 + catalog + plan.working_set_bytes();
    for bytes in [catalog - 1, plan.working_set_bytes() - 1, required - 1] {
        let tight = store(bytes);
        assert!(matches!(
            run(&path, &seq, &tight),
            PreviewTimelineResolution::Unavailable { .. }
        ));
        assert_eq!(
            tight.borrow().diagnostics().viewer_aggregate_reserved_bytes,
            0
        );
    }
    let exact = store(required);
    let first = run(&path, &seq, &exact);
    let PreviewTimelineResolution::Ready(first) = first else {
        panic!("{first:?}");
    };
    std::fs::rename(&path, dir.path().join("previous.exr")).unwrap();
    fixture::write_picture(&path, true);
    let second = run(&path, &seq, &ample);
    let PreviewTimelineResolution::Ready(second) = second else {
        panic!("{second:?}");
    };
    assert_ne!(first.plan.cache_key, second.plan.cache_key);
}

#[test]
fn native_plane_preview_shares_the_directory_until_both_outputs_are_leased() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shared.exr");
    fixture::write_picture(&path, true);
    let mut seq = sequence(EffectType::DepthMatte, false);
    let id = sequence(EffectType::IdMatte, false);
    seq.video_tracks[0].clips[0].add_effect_node(id.video_tracks[0].clips[0].effects[0].clone());
    let source = NativePlaneSource {
        path: path.clone(),
        revision: MediaFileFingerprint::capture(&path),
        encoded: [SIZE.width, SIZE.height],
        video_stream: 0,
    };
    let catalog = source.catalog_bytes().unwrap();
    let largest = source.plan(PlaneKind::ObjectId { coverage: true }).unwrap().working_set_bytes();
    let retained = 2 * SAMPLES * 16;
    let required = retained + catalog + SAMPLES * 16 + largest;
    let short = store(required - 1);
    assert!(matches!(
        run(&path, &seq, &short),
        PreviewTimelineResolution::Unavailable { .. }
    ));
    assert_eq!(
        short.borrow().diagnostics().viewer_aggregate_reserved_bytes,
        0
    );
    let exact = store(required);
    let ready = run_with_inspection(&path, &seq, &exact, |work, client| {
        assert_eq!(work.auxiliary_preparation_bytes, retained);
        let planes = read_planes(work, client);
        assert_eq!(planes.len(), 2);
        assert_eq!(
            exact.borrow().diagnostics().viewer_aggregate_reserved_bytes,
            retained
        );
    });
    assert!(
        matches!(&ready, PreviewTimelineResolution::Ready(_)),
        "{ready:?}"
    );
    assert_eq!(
        exact.borrow().diagnostics().viewer_aggregate_reserved_bytes,
        0
    );
    drop(ready);
    assert_eq!(
        exact.borrow().diagnostics().viewer_aggregate_reserved_bytes,
        0
    );
}

#[test]
fn native_plane_preview_temporal_multi_id_matte_binds_the_selected_names_and_hashes() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("weights.exr");
    fixture::write_weighted_picture(&path);
    let seq = sequence(EffectType::MultiIdMatte, true);
    let result = run(&path, &seq, &store(1 << 20));
    let PreviewTimelineResolution::Ready(output) = result else {
        panic!("{result:?}");
    };
    let [ResolvedPreviewElement::Media { frame, .. }] = output.plan.elements.as_slice() else {
        panic!("expected a temporal output");
    };
    let working = frame.working_frame().unwrap();
    let pixels = &working.frame.rgba_f32().data;
    assert!((pixels[0][3] - 0.625).abs() < 1e-6);
    assert!((pixels[fixture::WIDTH - 1][3] - 0.125).abs() < 1e-6);
}

#[test]
fn native_plane_preview_depth_blur_named_z_never_substitutes_the_cached_automatic_plane() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("named.exr");
    fixture::write_picture(&path, true);
    let mut seq = sequence(EffectType::DepthBlur, true);
    let store = store(1 << 20);
    let set = |seq: &mut Sequence, key: &str, value| {
        let node = seq.video_tracks[0].clips[0]
            .effects
            .iter_mut()
            .find(|node| node.effect_type == EffectType::DepthBlur)
            .unwrap();
        node.set_static_value_by_parameter(
            &EffectType::DepthBlur.parameter_id(key).unwrap(),
            value,
        )
        .unwrap();
    };
    assert!(matches!(
        run(&path, &seq, &store),
        PreviewTimelineResolution::Ready(_)
    ));
    set(
        &mut seq,
        "depth_source",
        PropertyValue::Enum("named_z".into()),
    );
    assert!(matches!(
        run(&path, &seq, &store),
        PreviewTimelineResolution::Ready(_)
    ));
    set(
        &mut seq,
        "source_z_channel",
        PropertyValue::Text("missing.Z".into()),
    );
    assert!(matches!(
        run(&path, &seq, &store),
        PreviewTimelineResolution::Unavailable { .. }
    ));
}

#[test]
fn native_plane_preview_depth_blur_temporal_taps_keep_the_focus_side_sharp() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("focus.exr");
    fixture::write_picture(&path, true);
    let seq = sequence(EffectType::DepthBlur, true);
    let result = run(&path, &seq, &store(1 << 20));
    let PreviewTimelineResolution::Ready(output) = result else {
        panic!("{result:?}");
    };
    let [ResolvedPreviewElement::Media { frame, .. }] = output.plan.elements.as_slice() else {
        panic!("expected a temporal result");
    };
    let working = frame.working_frame().unwrap();
    let pixels = &working.frame.rgba_f32().data;
    let edge = fixture::WIDTH * (fixture::HEIGHT / 2) + fixture::WIDTH / 2;
    assert_eq!(pixels[edge - 1][3], 1.);
    assert!(pixels[edge][3] > 0. && pixels[edge][3] < 1.);
    assert_eq!(pixels[edge + 12][3], 0.);
}

#[test]
fn native_plane_preview_fog_3d_temporal_blend_keeps_measured_depth() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fog.exr");
    fixture::write_picture(&path, true);
    let seq = sequence(EffectType::Fog3D, true);
    let result = run(&path, &seq, &store(1 << 20));
    let PreviewTimelineResolution::Ready(output) = result else {
        panic!("{result:?}");
    };
    let [ResolvedPreviewElement::Media { frame, .. }] = output.plan.elements.as_slice() else {
        panic!("expected a temporal output");
    };
    let working = frame.working_frame().unwrap();
    let pixels = &working.frame.rgba_f32().data;
    for (index, expected) in [(0, [0.8, 0.2, 0.1, 1.]), (fixture::WIDTH - 1, [1.; 4])] {
        assert!(
            (0..4).all(|c| (pixels[index][c] - expected[c]).abs() < 1e-6),
            "{index} {:?}",
            pixels[index]
        );
    }
}

#[test]
fn native_plane_preview_temporal_samples_keep_the_original_id_coverage() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("still.exr");
    fixture::write_picture(&path, true);
    let seq = sequence(EffectType::IdMatte, true);
    let result = run(&path, &seq, &store(1 << 20));
    let PreviewTimelineResolution::Ready(output) = result else {
        panic!("{result:?}");
    };
    let [ResolvedPreviewElement::Media { frame, .. }] = output.plan.elements.as_slice() else {
        panic!("temporal output was not materialized");
    };
    let working = frame.working_frame().unwrap();
    let pixels = &working.frame.rgba_f32().data;
    assert!((pixels[0][3] - 0.25).abs() < 1e-6);
    assert_eq!(pixels[fixture::WIDTH - 1][3], 0.);
}
