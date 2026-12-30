use super::*;
use mondrian_core::{Rational, SampleAspectRatio, TimelineTimeRange};
use mondrian_effects::{EffectFrameContext, EffectProjectGeometry, LutPreparationCache};

fn program(offset: f32, project_bound: bool) -> PreparedEffectProgram {
    let [width, height] = if project_bound { [14, 15] } else { [7, 5] };
    let geometry = EffectProjectGeometry::new(width, height, SampleAspectRatio::SQUARE).unwrap();
    let wire = |style: &str, a: [f32; 2], b: [f32; 2]| {
        let kind = EffectType::SimpleWireRemoval;
        let mut effect = if project_bound {
            mondrian_effects::instantiate_effect_node_with_project_geometry(kind.clone(), geometry)
                .unwrap()
        } else {
            mondrian_effects::instantiate_effect_node(kind.clone()).unwrap()
        };
        for (key, value) in [
            ("point_a_x", PropertyValue::Float(a[0])),
            ("point_a_y", PropertyValue::Float(a[1])),
            ("point_b_x", PropertyValue::Float(b[0])),
            ("point_b_y", PropertyValue::Float(b[1])),
            ("removal_style", PropertyValue::Enum(style.into())),
            ("thickness", PropertyValue::Float(4.)),
            ("slope", PropertyValue::Float(0.5)),
            ("frame_offset", PropertyValue::Float(offset)),
        ] {
            effect
                .set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
                .unwrap();
        }
        effect
    };
    let frame_context = EffectFrameContext::new(
        Rational::FPS_25,
        geometry,
        TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::ONE).unwrap(),
    )
    .unwrap();
    let effects = if project_bound {
        // Downsampling 14×15 to 7×5 maps authored y=1 to row 0 and
        // authored x=7 to x=3.25. The two strips use different scales.
        [
            wire("fade", [0., 1.], [6., 1.]),
            wire("frame_offset", [7., 13.], [7., 4.]),
        ]
    } else {
        [
            wire("fade", [0., 0.], [3., 0.]),
            wire("frame_offset", [3.25, 4.], [3.25, 1.]),
        ]
    };
    PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        &effects,
        &[],
        &[],
        &[],
        WorkingColorSpace::LinearRec709,
        frame_context,
        &LutPreparationCache::uncached(),
    )
    .unwrap()
}

#[test]
fn device_simple_wire_removal_samples_the_frozen_stage_at_the_exact_offset() {
    compare_frozen_wire(false);
}

#[test]
fn device_simple_wire_removal_grid_scales_spatial_and_temporal_strips_independently() {
    compare_frozen_wire(true);
}

fn compare_frozen_wire(project_bound: bool) {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for wire removal");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    let mut runtime = HeterogeneousGpuContinuationRuntime::new(
        context,
        GpuColorFrameWgpuResourcePoolOptions::default(),
    )
    .unwrap();
    let extent = EffectFrameExtent::new(7, 5);
    for (frame, offset, sampled) in [(8, -2., 6), (8, 120., 24), (0, -120., 0)] {
        let now = TimelineTime::new(frame, 25).unwrap();
        let time = TimelineTime::new(sampled, 25).unwrap();
        let request = EffectTemporalExecutionRequest::new(
            1,
            EffectExecutionContinuity::Discontinuous,
            now,
            extent,
            ImageSampling::UNIT_SQUARE,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        );
        let execution =
            prepare_temporal_frame_execution(&program(offset, project_bound), &request, |_| Ok(1))
                .unwrap();
        let schedule = execution.plan_gpu_execution().unwrap();
        let hold = time == now;
        let samples = if hold { 1 } else { 2 };
        assert_eq!(schedule.leaves().len(), samples);
        assert_eq!(schedule.steps().len(), samples + 1);
        assert!(schedule
            .leaves()
            .iter()
            .any(|leaf| leaf.value() == TemporalGpuValue::Source(time)));
        let last = schedule.steps().last().unwrap().operation();
        if hold {
            assert!(matches!(
                last,
                TemporalGpuStepOperation::TemporalHold { .. }
            ));
        } else {
            assert!(matches!(
                last,
                TemporalGpuStepOperation::Auxiliary {
                    input: TemporalGpuValue::Graph { .. },
                    auxiliary: TemporalGpuValue::Graph { .. },
                    pass: mondrian_effects::EffectGpuSpatialPass::SimpleWireRemoval { .. }
                }
            ));
            assert_eq!(temporal_wire_bytes(extent, last), Some(64 + 5 * 40));
        }
        let demands = execution.demands();
        let current = [-0.25, 2., 1., 0.5];
        let hidden = [4., 0.25, -0.5, 0.];
        let resolved = demands.requests().iter().copied().map(|request| {
            let mut pixels = vec![current; 35];
            if request.time() != now {
                assert_eq!(request.time(), time);
                pixels.fill([2., -1., 4., 0.75]);
                pixels[17] = hidden;
            }
            let tile = EffectFrameTileF32::new(
                request.time(),
                extent,
                request.sampling(),
                request.input_roi().region(),
                1,
                pixels,
            )
            .unwrap();
            (request, tile)
        });
        let mut frames = PreparedTemporalFrameSet::prepare(
            EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([0x91; 32]),
            demands.clone(),
            resolved,
        )
        .unwrap();
        let cpu = EffectExecutionSession::default()
            .execute_prepared_temporal_f32_with_auxiliary(
                &execution,
                &mut frames.clone(),
                &mut EmptyMatte,
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        let gpu = runtime
            .execute_temporal_schedule(
                &schedule,
                &mut frames,
                &mut EmptyMatte,
                WorkingColorSpace::LinearRec709,
                Instant::now() + Duration::from_secs(90),
                &ExecutionCancellationToken::new(),
            )
            .unwrap();
        assert_eq!(gpu.uploads(), samples);
        assert_eq!(gpu.dispatches(), samples + 1);
        assert_eq!(gpu.readbacks(), 1, "only the completed root crosses to CPU");
        let actual = gpu.output().tile().pixels();
        assert_eq!(
            actual[3], [0.; 4],
            "sampled frame must include its upstream fade"
        );
        assert_eq!(actual[17], if hold { current } else { hidden });
        assert_eq!(actual[14], current);
        if project_bound && !hold {
            // At x=4 the signed distance is 1.5 project pixels, hence
            // w=0.5 and the mixed coverage is (0.5+0.75)/2.
            assert_eq!(actual[18][3], 0.625);
            assert_eq!(actual[16], current);
            assert_eq!(actual[7], current);
        }
        assert_eq!(actual.len(), cpu.tile().pixels().len());
        for (a, b) in actual.iter().flatten().zip(cpu.tile().pixels().iter().flatten()) {
            assert!(
                (a - b).abs() <= PARITY_TOLERANCE,
                "{a} != {b}, offset {offset}"
            );
        }
        eprintln!(
            "simple_wire_removal offset {offset}: {:e}",
            max_channel_difference(actual, cpu.tile().pixels())
        );
    }
}
