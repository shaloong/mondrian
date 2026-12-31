//! Exercise original named channels through the frozen export program.
use super::*;
use mondrian_effects::{instantiate_effect_node, EffectNode, EffectType};
use mondrian_renderer::SpatialChainPreference;
use mondrian_timeline::PictureSourceExtent;

#[path = "../../../../mondrian-media/tests/support/native_plane.rs"]
mod fixture;

fn depth() -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::DepthMatte).unwrap();
    effect
        .set_static_value_by_parameter(
            &EffectType::DepthMatte.parameter_id("depth").unwrap(),
            PropertyValue::Float(4.),
        )
        .unwrap();
    effect
}

fn id(channel: &str, coverage: bool) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::IdMatte).unwrap();
    for (key, value) in [
        ("channel", PropertyValue::Enum(channel.into())),
        ("id", PropertyValue::Int(7)),
        ("use_coverage", PropertyValue::Bool(coverage)),
    ] {
        effect
            .set_static_value_by_parameter(&EffectType::IdMatte.parameter_id(key).unwrap(), value)
            .unwrap();
    }
    effect
}

struct Original {
    _dir: tempfile::TempDir,
    timeline: TimelineExportSnapshot,
    session: ExportVisualRenderSession,
}

impl Original {
    fn new(effects: impl IntoIterator<Item = EffectNode>, include_depth: bool) -> Self {
        Self::from_picture(effects, |path| fixture::write_picture(path, include_depth))
    }

    fn from_picture(
        effects: impl IntoIterator<Item = EffectNode>,
        write: impl FnOnce(&std::path::Path),
    ) -> Self {
        mondrian_core::ensure_mondrian_default_ocio_loaded().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("picture.exr");
        write(&path);
        let stream = mondrian_media::probe_media_info(&path)
            .unwrap()
            .primary_video()
            .unwrap()
            .clone();
        let resolution = Resolution { width: stream.width, height: stream.height };
        assert_eq!(
            resolution,
            Resolution {
                width: fixture::WIDTH as u32,
                height: fixture::HEIGHT as u32
            }
        );
        let mut dependency =
            test_media_dependency(path, None, AssetMediaInterpretation::default(), None);
        dependency.source_resolution = Some(resolution);
        dependency.picture = Some(stream.picture);
        dependency.video_stream_index = Some(stream.index);
        dependency.source_video_stream = Some(stream);
        let asset = AssetId::new();
        let mut sequence = Sequence::new("Original planes");
        sequence.settings.resolution = resolution;
        sequence.settings.frame_rate = Rational::new(24, 1);
        let mut clip = Clip::new(asset, TimelineTime::ZERO, TimelineTime::ONE).unwrap();
        let interpretation = clip.media_interpretation_mut().unwrap();
        interpretation.alpha = AlphaInterpretation::Straight;
        interpretation.color_space_override = Some(ColorSpace::LinearRec709);
        for effect in effects {
            clip.add_effect_node(effect);
        }
        sequence.video_tracks[0].add_clip(clip).unwrap();
        let mut timeline = TimelineExportSnapshot::unprepared(
            mondrian_core::ProjectColorEnvironment::default(),
            sequence,
            vec![],
            HashMap::from([(asset, dependency)]),
            TimelineExportRange::EntireSequence,
        );
        let session = captured_visual_session_for_test(&mut timeline);
        Self { _dir: dir, timeline, session }
    }

    fn prepare(&mut self, frame: i64) -> Result<PreparedExportVisualClosure, String> {
        let sequence = &self.timeline.sequence;
        let context = sequence
            .settings
            .root_program_color_context(&self.timeline.color_environment)
            .unwrap();
        prepare_export_visual_frame_closure(
            &self.timeline,
            &mut self.session,
            &ExecutionCancellationToken::new(),
            sequence,
            FramePosition::new(frame, sequence.time_base()),
            sequence.settings.resolution,
            context,
            TimelineVisualExecutionIntent::Export,
            None,
            None,
        )
    }

    fn render(
        &mut self,
        closure: &PreparedExportVisualClosure,
        target: SequenceRenderTarget<'_>,
        gpu: bool,
    ) -> Result<(), String> {
        self.session.resource_policy.opportunistic_gpu_acceleration = gpu;
        self.session.composite_scratch.set_spatial_chain_preference(if gpu {
            SpatialChainPreference::ForceGpu
        } else {
            SpatialChainPreference::ForceCpu
        });
        let cancel = ExecutionCancellationToken::new();
        let mut context = ExportFrameRenderContext {
            media: &self.timeline.media,
            color_environment: &self.timeline.color_environment,
            alpha_mode: ExportAlphaMode::Preserve,
            delivery_pixels: ExportDeliveryPixelContract::unmodified(
                ExportFrameContract::EncodedRgba8Unorm,
            ),
            input_color_counts: None,
            stage_diagnostics: None,
            composite_diagnostics: None,
            export_diagnostics: None,
            visual_session: &mut self.session,
            cancellation: &cancel,
        };
        let result =
            execute_export_visual_frame_closure(&self.timeline, &mut context, closure, target);
        assert!(self.session.frozen_auxiliary.is_empty());
        result
    }

    fn working(&mut self, closure: &PreparedExportVisualClosure) -> CpuColorFrame {
        let mut output = None;
        self.render(closure, SequenceRenderTarget::Working(&mut output), false).unwrap();
        output.unwrap()
    }
}

fn planes(closure: &PreparedExportVisualClosure) -> &super::super::data_planes::Plan {
    &closure.node(closure.root()).unwrap().evaluation().payload().planes
}

#[test]
fn export_native_multi_id_matte_freezes_distinct_selections_and_deduplicates_equivalent_lists() {
    let effect = |text: &str| {
        let mut op = instantiate_effect_node(EffectType::MultiIdMatte).unwrap();
        op.set_static_value_by_parameter(
            &EffectType::MultiIdMatte.parameter_id("id_list").unwrap(),
            PropertyValue::Text(text.into()),
        )
        .unwrap();
        op
    };
    let mut original = Original::from_picture(
        [
            effect("wall,0x3f800002"),
            effect("3F800002, wall, wall"),
            effect("tile"),
        ],
        fixture::write_weighted_picture,
    );
    let closure = original.prepare(0).unwrap();
    assert_eq!(
        planes(&closure).retained_bytes,
        (2 * fixture::WIDTH * fixture::HEIGHT * 16) as u64
    );
    let output = original.working(&closure);
    assert_eq!(output.rgba_f32().data[5][3], 0.25);
    assert_eq!(output.rgba_f32().data[24][3], 0.125);
    let mut missing = Original::from_picture([effect("missing")], fixture::write_weighted_picture);
    assert!(missing.prepare(0).is_err());
}

#[test]
fn export_native_planes_select_independent_channels_and_preserve_integer_identity() {
    for (effect, expected) in [
        (depth(), [1., 0., 1., 0.]),
        (id("object", true), [0.25, 0., 0.25, 0.]),
        (id("object", false), [1., 0., 1., 0.]),
        (id("material", false), [0., 0., 1., 1.]),
    ] {
        let mut original = Original::new([effect], true);
        let closure = original.prepare(0).unwrap();
        let output = original.working(&closure);
        let frame = output.rgba_f32();
        assert_eq!((frame.width, frame.height), (32, 24));
        for ((x, y), alpha) in [(5, 4), (24, 4), (5, 19), (24, 19)].into_iter().zip(expected) {
            let pixel = frame.data[y * fixture::WIDTH + x];
            assert_eq!(pixel[3], alpha, "pixel {x},{y}");
            if alpha > 0. {
                assert!(
                    pixel[0] > pixel[1] && pixel[1] > pixel[2],
                    "original color {pixel:?}"
                );
            }
        }
    }
}

#[test]
fn export_native_plane_budget_cancellation_and_changed_source_fail_before_output() {
    let mut original = Original::new([depth(), depth(), id("object", true)], true);
    let closure = original.prepare(0).unwrap();
    let plan = planes(&closure);
    let output_bytes = (2 * fixture::WIDTH * fixture::HEIGHT * 16) as u64;
    assert_eq!(
        plan.retained_bytes, output_bytes,
        "repeated depth shares a decode"
    );
    assert!(plan.peak_bytes > plan.retained_bytes);
    let source = original.timeline.media.values().next().unwrap();
    let catalog =
        mondrian_media::named_plane::PlaneCatalog::measure(&source.path, source.source_fingerprint)
            .unwrap() as u64;
    assert_eq!(
        super::super::data_planes::catalog_bytes(&closure).unwrap(),
        catalog,
        "different selections of the same still must share one directory"
    );
    let required = super::super::data_planes::active_bytes(&closure).unwrap();
    assert_eq!(
        required,
        closure.conservative_cpu_materialization_active_bytes().unwrap()
            + plan.peak_bytes
            + catalog
    );
    let mut grant = original.session.composite_scratch.cpu_working_set_diagnostics().grant;
    let full = grant;
    for limit in [catalog - 1, required - 1] {
        grant.max_active_bytes = limit;
        original.session.composite_scratch.reconfigure_cpu_working_set(grant);
        assert!(original.prepare(0).is_err_and(|message| message.contains("native plane")));
    }
    original.session.composite_scratch.reconfigure_cpu_working_set(full);
    let cancel = ExecutionCancellationToken::new();
    cancel.cancel();
    let mut frames = auxiliary::FrozenFrames::new();
    assert!(plan.materialize(&mut frames, WorkingColorSpace::LinearRec709, &cancel).is_err());
    assert!(frames.is_empty());
    let path = &original.timeline.media.values().next().unwrap().path;
    fixture::write_picture(path, false);
    let mut output = None;
    assert!(original
        .render(&closure, SequenceRenderTarget::Working(&mut output), false)
        .is_err());
    assert!(output.is_none());
}

#[test]
fn export_native_plane_preflight_rejects_missing_channels_and_inconsistent_media() {
    assert!(Original::new([depth()], false)
        .prepare(0)
        .is_err_and(|message| message.contains("native")));
    let mut original = Original::new([depth()], true);
    let (&asset, dependency) = original.timeline.media.iter().next().unwrap();
    let valid = dependency.clone();
    for mutate in [
        |dependency: &mut crate::preset::ExportMediaDependency| {
            dependency.source_fingerprint = MediaFileFingerprint::default()
        },
        |dependency: &mut crate::preset::ExportMediaDependency| {
            dependency.video_stream_index = Some(1)
        },
        |dependency: &mut crate::preset::ExportMediaDependency| {
            dependency.source_resolution.as_mut().unwrap().width -= 1
        },
        |dependency: &mut crate::preset::ExportMediaDependency| {
            dependency.picture_source_extent = None
        },
    ] {
        let mut invalid = valid.clone();
        mutate(&mut invalid);
        original.timeline.media.insert(asset, invalid);
        assert!(original.prepare(0).is_err());
    }
    assert_eq!(
        valid.picture_source_extent,
        Some(PictureSourceExtent::Still)
    );
}

#[test]
fn export_native_plane_still_picture_decode_keys_canonicalize_only_proven_stills() {
    use super::super::source_preparation::{
        prepare_export_picture_decode, ExportPictureDecodeSource,
    };
    use mondrian_core::{SourceSampleTarget, TimelineTimeRange};
    let original = Original::new([depth()], true);
    let timeline = &original.timeline;
    let color = timeline
        .sequence
        .settings
        .root_program_color_context(&timeline.color_environment)
        .unwrap();
    let (&asset_id, dependency) = timeline.media.iter().next().unwrap();
    let decode = |extent, source_sample| {
        let mut record = dependency.clone();
        record.picture_source_extent = extent;
        let media = HashMap::from([(asset_id, record)]);
        let (key, request) = prepare_export_picture_decode(
            &media,
            ExportPictureDecodeSource {
                asset_id,
                source_sample,
                alpha_interpretation: AlphaInterpretation::Straight,
                color_space_override: Some(ColorSpace::LinearRec709),
                auto_tone_map: false,
                pixel_aspect_ratio_override: None,
                field_order_override: None,
                unit: true,
            },
            Some(timeline.sequence.settings.resolution),
            &color,
            None,
            ExportDecodedSourceRoute::CpuWorking,
        )
        .unwrap();
        assert_eq!(key.source_sample, request.source_sample);
        key
    };
    let zero = SourceSampleTarget::covering(TimelineTime::ZERO);
    let time = TimelineTime::new(4, 24).unwrap();
    let reverse = SourceSampleTarget::strict_predecessor(time);
    let still = Some(PictureSourceExtent::Still);
    let origin = decode(still, zero);
    assert_eq!(origin.source_sample, zero);
    for sample in [
        SourceSampleTarget::covering(time),
        reverse,
        SourceSampleTarget::strict_predecessor(TimelineTime::ZERO),
        SourceSampleTarget::covering(TimelineTime::new(-1, 24).unwrap()),
    ] {
        assert_eq!(decode(still, sample), origin);
    }
    let range = TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::ONE).unwrap();
    for extent in [Some(PictureSourceExtent::TimelineRange(range)), None] {
        let key = decode(extent, reverse);
        assert_eq!(key.source_sample, reverse);
        assert_ne!(key, decode(extent, SourceSampleTarget::covering(time)));
        assert_ne!(key, decode(extent, zero));
    }
}

#[test]
fn export_native_plane_temporal_demands_share_only_the_original_leaf() {
    let mut echo = instantiate_effect_node(EffectType::Echo).unwrap();
    for (key, value) in [("echo_time", -1. / 24.), ("echo_count", 2.)] {
        echo.set_static_value_by_parameter(
            &EffectType::Echo.parameter_id(key).unwrap(),
            PropertyValue::Float(value),
        )
        .unwrap();
    }
    let mut original = Original::new([depth(), echo], true);
    let closure = original.prepare(4).unwrap();
    let node = closure.node(closure.root()).unwrap();
    let mut times = std::collections::HashSet::new();
    node.evaluation()
        .visit_temporal_auxiliary_demands(
            |key, _, demand| {
                assert!(matches!(
                    key.address,
                    mondrian_renderer::PreparedVisualAuxiliaryAddress::DataPlane(_)
                ));
                assert_eq!(key.placement.unwrap().clip_time, demand.context_time());
                times.insert(demand.context_time());
                Ok::<_, String>(())
            },
            |_| "unbound demand".into(),
        )
        .unwrap();
    assert!(times.len() >= 2);
    assert_eq!(
        planes(&closure).retained_bytes,
        (fixture::WIDTH * fixture::HEIGHT * 16) as u64
    );
    let working = original.working(&closure);
    assert!(working.rgba_f32().data[5][3] > 0.);
    assert_eq!(working.rgba_f32().data[24][3], 0.);
}

#[test]
fn export_native_plane_gpu_delivery_uses_real_spatial_stages_without_retry() {
    let _gpu = GpuVisualExecutionGuard::activate();
    let mut original = Original::new([depth(), id("object", true)], true);
    let closure = original.prepare(0).unwrap();
    let mut cpu = vec![0; fixture::WIDTH * fixture::HEIGHT * 4];
    let mut gpu = cpu.clone();
    original
        .render(&closure, SequenceRenderTarget::Deliverable(&mut cpu), false)
        .unwrap();
    original
        .render(&closure, SequenceRenderTarget::Deliverable(&mut gpu), true)
        .unwrap();
    let diagnostics = original.session.visual_diagnostics();
    assert_eq!(diagnostics.gpu_visual_spatial_cpu_retries, 0);
    // Native data ports require the original source grid. Both masks run in
    // the resident schedule, before its result reaches the compositor.
    assert_eq!(diagnostics.temporal_gpu_schedules, 1);
    assert_eq!(diagnostics.temporal_gpu_dispatches, 2);
    assert_eq!(diagnostics.temporal_gpu_cpu_fallbacks, 0);
    assert_eq!(diagnostics.temporal_gpu_readbacks, 0);
    assert_eq!(diagnostics.gpu_visual_spatial_effect_layers, 0);
    assert_eq!(diagnostics.gpu_visual_nodes_completed, 1);
    assert_eq!(diagnostics.gpu_visual_output_readbacks, 1);
    assert_eq!(cpu.len(), gpu.len());
    assert_eq!(cpu[4 * 5 + 3], 64);
    assert_eq!(cpu[4 * 24 + 3], 0);
    for (index, (cpu, gpu)) in cpu.into_iter().zip(gpu).enumerate() {
        assert!(
            cpu.abs_diff(gpu) <= 1,
            "delivery byte {index}: {cpu} vs {gpu}"
        );
    }
}
