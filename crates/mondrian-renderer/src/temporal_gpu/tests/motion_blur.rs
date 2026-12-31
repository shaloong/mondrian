use super::*;
use mondrian_core::{Rational, SampleAspectRatio, TimelineTimeRange};
use mondrian_effects::{EffectFrameContext, EffectProjectGeometry, LutPreparationCache};

const WIDTH: u32 = 65;
const HEIGHT: u32 = 49;
const SPACE: WorkingColorSpace = WorkingColorSpace::LinearRec2020;
fn tt(n: i64) -> TimelineTime {
    TimelineTime::new(n, 25).unwrap()
}

fn program(control: i64, samples: i64, angle: f32) -> PreparedEffectProgram {
    let kind = EffectType::MotionBlur;
    let mut effect = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
    for (key, value) in [
        ("shutter_control", PropertyValue::Int(control)),
        ("shutter_samples", PropertyValue::Int(samples)),
        ("shutter_angle", PropertyValue::Float(angle)),
        ("vector_detail", PropertyValue::Int(67)),
    ] {
        effect
            .set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
            .unwrap();
    }
    let context = EffectFrameContext::new(
        Rational::FPS_25,
        EffectProjectGeometry::new(WIDTH, HEIGHT, SampleAspectRatio::SQUARE).unwrap(),
        TimelineTimeRange::new(tt(0), tt(40)).unwrap(),
    )
    .unwrap();
    PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        &[effect],
        &[],
        &[],
        &[],
        SPACE,
        context,
        &LutPreparationCache::uncached(),
    )
    .unwrap()
}
fn image(offset: i64, cut: bool) -> Vec<[f32; 4]> {
    (0..WIDTH * HEIGHT)
        .map(|n| {
            if cut && offset != 0 {
                return [0.; 4];
            }
            let travel = if offset < 0 { 2.25 } else { 4.125 };
            let x = (n % WIDTH) as f32 - travel * offset as f32;
            let y = (n / WIDTH) as f32;
            let z = 0.5
                + 0.18 * (x * 0.67 + y * 0.15).sin()
                + 0.15 * (x * 0.19 - y * 0.47).sin()
                + 0.1 * (x * 0.32 + y * 0.29).cos()
                + 0.08 * (x * 0.89 - y * 0.76).cos();
            [
                z * 2. - 0.5,
                z,
                z * 3.,
                if x < 4. {
                    0.
                } else if x < 13. {
                    0.4
                } else {
                    1.
                },
            ]
        })
        .collect()
}

#[test]
fn device_motion_blur_integrates_real_frames_and_respects_scene_boundaries() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("motion blur needs a physical device");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    let mut runtime = HeterogeneousGpuContinuationRuntime::new(
        context,
        GpuColorFrameWgpuResourcePoolOptions::default(),
    )
    .unwrap();
    for (case, (control, samples, angle, n, count, cut)) in [
        (1, 5, 180., 20, 3, false),
        (1, 5, 180., 0, 2, false),
        (1, 5, 180., 39, 2, false),
        (1, 256, 5000., 20, 15, false),
        (2, 256, 5000., 20, 15, false),
        (2, 65, 180., 20, 2, false),
        (1, 2, 5000., 20, 9, true),
        (1, 5, 180., 20, 3, true),
    ]
    .into_iter()
    .enumerate()
    {
        let extent = EffectFrameExtent::new(WIDTH, HEIGHT);
        let request = EffectTemporalExecutionRequest::new(
            1,
            EffectExecutionContinuity::Discontinuous,
            tt(n),
            extent,
            ImageSampling::UNIT_SQUARE,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        );
        let execution =
            prepare_temporal_frame_execution(&program(control, samples, angle), &request, |_| {
                Ok(1)
            })
            .unwrap();
        let schedule = execution.plan_gpu_execution().unwrap();
        assert_eq!(schedule.leaves().len(), count);
        assert_eq!(schedule.steps().len(), 1);
        let step = schedule.steps()[0].operation();
        let TemporalGpuStepOperation::MotionBlur { inputs, grade } = step else {
            panic!("motion blur was not scheduled")
        };
        assert_eq!(inputs.len(), count);
        let plan =
            crate::motion_blur_gpu::Plan::new([WIDTH, HEIGHT], grade, &wgpu::Limits::default())
                .unwrap();
        let demand = estimate_temporal_demand(&schedule, &EmptyMatte, &[None], |_| false).unwrap();
        assert_eq!(demand.textures, count as u64 + 1 + plan.textures);
        assert_eq!(
            demand.bytes,
            (count as u64 + 1) * u64::from(WIDTH * HEIGHT) * 16 + plan.bytes
        );
        let demands = execution.demands();
        let tiles = demands.requests().iter().copied().map(|r| {
            let delta = r.time().checked_sub(tt(n)).unwrap();
            let offset = delta.numerator() * 25 / delta.denominator();
            assert_eq!(tt(offset), delta);
            (
                r,
                EffectFrameTileF32::new(
                    r.time(),
                    extent,
                    r.sampling(),
                    r.input_roi().region(),
                    1,
                    image(offset, cut),
                )
                .unwrap(),
            )
        });
        let mut frames = PreparedTemporalFrameSet::prepare(
            EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([case as u8 + 1; 32]),
            demands.clone(),
            tiles,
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
                SPACE,
                Instant::now() + Duration::from_secs(90),
                &ExecutionCancellationToken::new(),
            )
            .unwrap();
        assert_eq!(
            (gpu.uploads(), gpu.dispatches(), gpu.readbacks()),
            (count, 1, 1)
        );
        assert_eq!(gpu.output().peak_working_bytes() as u64, demand.bytes);
        let expected = cpu.tile().pixels();
        let original = image(0, cut);
        if cut {
            assert_eq!(expected, original);
        } else {
            assert!(
                max_channel_difference(expected, &original) > 0.01,
                "case {case} must move visible pixels"
            );
        }
        let actual = gpu.output().tile().pixels();
        assert_eq!(expected.len(), actual.len());
        for (index, (a, b)) in expected.iter().zip(actual).enumerate() {
            assert!(
                (0..4).all(|i| (a[i] - b[i]).abs() <= PARITY_TOLERANCE),
                "case {case} pixel {index}: {a:?} vs {b:?}"
            );
        }
    }
}
