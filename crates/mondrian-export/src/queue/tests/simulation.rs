//! Exercise a real moving Asset through the frozen execution snapshot.
use super::*;
use mondrian_core::VisualSourceReference;
use mondrian_effects::{instantiate_effect_node, EffectType};
use mondrian_timeline::PictureSourceExtent;

#[test]
fn export_simulation_asset_replay_observes_budget_cancellation_and_exact_source() {
    verify_simulation_replay(SimulationFixture::Asset);
}

#[test]
fn export_temporal_simulation_asset_replay_binds_the_sampled_prefix_before_execution() {
    verify_simulation_replay(SimulationFixture::Temporal);
}

#[test]
fn export_simulation_replay_renders_clip_sequence_and_asset_on_the_same_graph() {
    verify_simulation_replay(SimulationFixture::Mixed);
}

#[derive(Clone, Copy, PartialEq)]
enum SimulationFixture {
    Asset,
    Temporal,
    Mixed,
}

fn verify_simulation_replay(case: SimulationFixture) {
    mondrian_core::ensure_mondrian_default_ocio_loaded().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("water.mp4");
    std::fs::write(
        &path,
        include_bytes!("../../../../../tests/fixtures/small/h264-bframes.mp4"),
    )
    .unwrap();
    let probe = mondrian_media::probe_media_info(&path).unwrap();
    let stream = probe.primary_video().unwrap();
    let end = stream.exact_duration.unwrap_or_else(|| {
        TimelineTime::new(
            i64::try_from(stream.duration.unwrap().as_nanos()).unwrap(),
            1_000_000_000,
        )
        .unwrap()
    });
    let mut media = test_media_dependency(
        path,
        Some(ColorSpace::Rec709),
        AssetMediaInterpretation::default(),
        None,
    );
    media.source_video_stream = Some(stream.clone());
    media.video_stream_index = Some(stream.index);
    media.source_resolution = Some(Resolution { width: stream.width, height: stream.height });
    media.picture = Some(stream.picture);
    media.picture_source_extent = Some(PictureSourceExtent::TimelineRange(
        mondrian_core::TimelineTimeRange::new(TimelineTime::ZERO, end).unwrap(),
    ));
    let asset = AssetId::new();
    let mut sequence = Sequence::new("simulation");
    sequence.settings.frame_rate = Rational::new(25, 1);
    sequence.settings.resolution = Resolution { width: 64, height: 64 };
    let mut clip = Clip::new_solid_color(
        AssetId::new(),
        mondrian_core::Color::BLACK,
        TimelineTime::ZERO,
        TimelineTime::ONE,
    )
    .unwrap();
    let kind = EffectType::WaveWorld;
    let mut water = instantiate_effect_node(kind.clone()).unwrap();
    water
        .set_static_value_by_parameter(
            &kind.parameter_id("ground").unwrap(),
            PropertyValue::VisualSource(VisualSourceReference::Asset {
                asset_id: asset,
                retime: Default::default(),
            }),
        )
        .unwrap();
    water
        .set_static_value_by_parameter(
            &kind.parameter_id("wave_strength").unwrap(),
            PropertyValue::Float(1.),
        )
        .unwrap();
    let mut children = Vec::new();
    if case == SimulationFixture::Mixed {
        let mut child = Sequence::new("moving terrain");
        child.settings.frame_rate = Rational::new(50, 1);
        child.settings.resolution = Resolution { width: 32, height: 16 };
        for (start, color) in [
            (0, mondrian_core::Color::WHITE),
            (1, mondrian_core::Color::BLACK),
        ] {
            child.video_tracks[0]
                .add_clip(
                    Clip::new_solid_color(
                        AssetId::new(),
                        color,
                        TimelineTime::new(start, 25).unwrap(),
                        TimelineTime::new(1, 25).unwrap(),
                    )
                    .unwrap(),
                )
                .unwrap();
        }
        let terrain = PropertyValue::VisualSource(VisualSourceReference::Sequence {
            sequence_id: child.id,
            retime: Default::default(),
        });
        children.push(child);
        water
            .set_static_value_by_parameter(&kind.parameter_id("ground").unwrap(), terrain.clone())
            .unwrap();
        let mut foam = instantiate_effect_node(EffectType::Foam).unwrap();
        foam.set_static_value_by_parameter(
            &EffectType::Foam.parameter_id("flow_map").unwrap(),
            terrain,
        )
        .unwrap();
        clip.add_effect_node(foam);

        // This earlier independent Clip is outside the selected display cell.
        // The two historical Shatter ports must use different source transports.
        let independent = Clip::new_solid_color(
            AssetId::new(),
            mondrian_core::Color::WHITE,
            TimelineTime::new(1, 2).unwrap(),
            TimelineTime::new(1, 2).unwrap(),
        )
        .unwrap();
        let mut fracture = instantiate_effect_node(EffectType::Shatter).unwrap();
        for (key, value) in [
            ("pattern", PropertyValue::Enum("custom".into())),
            ("repeats", PropertyValue::Int(2)),
            (
                "custom_map",
                PropertyValue::VisualSource(VisualSourceReference::Asset {
                    asset_id: asset,
                    retime: Default::default(),
                }),
            ),
            (
                "gradient_layer",
                PropertyValue::VisualSource(VisualSourceReference::Clip {
                    clip_id: independent.id,
                    retime: Default::default(),
                }),
            ),
        ] {
            fracture
                .set_static_value_by_parameter(
                    &EffectType::Shatter.parameter_id(key).unwrap(),
                    value,
                )
                .unwrap();
        }
        clip.add_effect_node(fracture);
        sequence.video_tracks[0].add_clip(independent).unwrap();
    }
    clip.add_effect_node(water);
    if case == SimulationFixture::Temporal {
        let mut echo = instantiate_effect_node(EffectType::Echo).unwrap();
        echo.set_static_value_by_parameter(
            &EffectType::Echo.parameter_id("echo_time").unwrap(),
            PropertyValue::Float(-0.04),
        )
        .unwrap();
        clip.add_effect_node(echo);
    }
    sequence.video_tracks[usize::from(case == SimulationFixture::Mixed)]
        .add_clip(clip)
        .unwrap();
    let mut timeline = TimelineExportSnapshot::unprepared(
        Default::default(),
        sequence,
        children,
        HashMap::from([(asset, media)]),
        TimelineExportRange::EntireSequence,
    );
    let mut session = captured_visual_session_for_test(&mut timeline);
    let cancel = ExecutionCancellationToken::new();
    let owner = &timeline.sequence;
    let closure = prepare_export_visual_frame_closure(
        &timeline,
        &mut session,
        &cancel,
        owner,
        FramePosition::new(2, owner.time_base()),
        owner.settings.resolution,
        owner.settings.root_program_color_context(&timeline.color_environment).unwrap(),
        TimelineVisualExecutionIntent::Export,
        None,
        None,
    )
    .unwrap();
    let mut context = ExportFrameRenderContext {
        media: &timeline.media,
        color_environment: &timeline.color_environment,
        alpha_mode: ExportAlphaMode::Preserve,
        delivery_pixels: ExportDeliveryPixelContract::unmodified(
            ExportFrameContract::FloatMasterRgba32,
        ),
        input_color_counts: None,
        stage_diagnostics: None,
        composite_diagnostics: None,
        export_diagnostics: None,
        visual_session: &mut session,
        cancellation: &cancel,
    };
    assert!(closure.node(closure.root()).unwrap().needs_simulation_history());
    assert_eq!(
        closure.node(closure.root()).unwrap().needs_visual_simulation_history(),
        case == SimulationFixture::Mixed
    );
    if case == SimulationFixture::Temporal {
        let batch = &closure.node(closure.root()).unwrap().evaluation().temporal_batches()[0];
        assert_eq!(batch.auxiliary_demands().demands().len(), 2);
        assert!(batch.execution().needs_simulation_history());
    }
    let grant = context.visual_session.composite_scratch.cpu_working_set_diagnostics().grant;
    context.visual_session.composite_scratch.reconfigure_cpu_working_set(
        mondrian_renderer::TimelineCpuWorkingSetGrant { max_active_bytes: 1, ..grant },
    );
    assert!(auxiliary::bind_simulations(&timeline, &closure, &mut context).is_err());
    context.visual_session.composite_scratch.reconfigure_cpu_working_set(grant);
    let mut first = None;
    execute_export_visual_frame_closure(
        &timeline,
        &mut context,
        &closure,
        SequenceRenderTarget::Working(&mut first),
    )
    .unwrap();
    let first = first.unwrap();
    assert_eq!(first.rgba_f32().data.len(), 64 * 64);
    assert!(first.rgba_f32().data.iter().flatten().all(|v| v.is_finite()));
    assert_eq!(
        context
            .visual_session
            .composite_scratch
            .cpu_working_set_diagnostics()
            .grant
            .max_active_bytes,
        grant.max_active_bytes
    );
    let (bound, held) =
        auxiliary::bind_simulations(&timeline, &closure, &mut context).unwrap().unwrap();
    assert!(held > 0);
    assert!(!bound.node(bound.root()).unwrap().needs_simulation_history());
    assert!(closure.node(closure.root()).unwrap().needs_simulation_history());
    if case == SimulationFixture::Temporal {
        let batch = &bound.node(bound.root()).unwrap().evaluation().temporal_batches()[0];
        for frame in [1, 2] {
            let local_time = TimelineTime::new(frame, 25).unwrap();
            let graph = batch.execution().graph_at(local_time).expect("frozen sample");
            assert!(!graph.needs_simulation_history());
        }
    }
    let mut second = None;
    execute_bound_visual_frame(
        &timeline,
        &mut context,
        &bound,
        SequenceRenderTarget::Working(&mut second),
    )
    .unwrap();
    assert_eq!(second.unwrap().rgba_f32().data, first.rgba_f32().data);
    let missing = HashMap::new();
    context.media = &missing;
    assert!(auxiliary::bind_simulations(&timeline, &closure, &mut context).is_err());
    context.media = &timeline.media;
    cancel.cancel();
    assert!(auxiliary::bind_simulations(&timeline, &closure, &mut context).is_err());
}
