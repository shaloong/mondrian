use super::*;
use mondrian_core::{automation::Keyframe, Rational, SampleAspectRatio, TimelineTimeRange};
use mondrian_effects::{EffectFrameContext, EffectProjectGeometry, LutPreparationCache};

const WIDTH: u32 = 25;
const HEIGHT: u32 = 5;
const SPACE: WorkingColorSpace = WorkingColorSpace::LinearRec2020;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Case {
    Singleton,
    Pair,
    First,
    Penultimate,
    AnimatedPrefix,
    BlankBarrier,
    Below,
    Above,
}

fn program(case: Case, start: TimelineTime, now: TimelineTime) -> PreparedEffectProgram {
    let kind = EffectType::AutoCorrect;
    let mut effect = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
    let threshold = match case {
        // A displacement of 85 bins in all three channels scores exactly 1/3.
        Case::Below => (1.0f32 / 3.).next_down(),
        Case::Above => 1.0f32 / 3.,
        Case::BlankBarrier => 1.,
        _ => 0.,
    };
    for (key, value) in [
        ("temporal_smoothing", 0.5),
        ("scene_detection", threshold),
        ("trim_black", 7.),
        ("trim_white", 0.1),
    ] {
        effect
            .set_static_value_by_parameter(
                &kind.parameter_id(key).unwrap(),
                PropertyValue::Float(value),
            )
            .unwrap();
    }
    let mut effects = Vec::new();
    if case == Case::AnimatedPrefix {
        let mut prefix =
            mondrian_effects::instantiate_effect_node(EffectType::BrightnessContrast).unwrap();
        for (time, gain, strength) in [(start, 0.04, 0.), (now, 0.01, 1.)] {
            prefix
                .properties
                .set_keyframe(
                    &EffectType::BrightnessContrast.property_path("brightness"),
                    Keyframe::linear(time, PropertyValue::Float(gain)),
                )
                .unwrap();
            effect
                .properties
                .set_keyframe(
                    &kind.property_path("neutral_midtones"),
                    Keyframe::linear(time, PropertyValue::Float(strength)),
                )
                .unwrap();
        }
        effects.push(prefix);
    }
    effects.push(effect);
    let duration = match case {
        Case::Singleton => 1,
        Case::Pair => 2,
        _ => 25,
    };
    let geometry = EffectProjectGeometry::new(WIDTH, HEIGHT, SampleAspectRatio::SQUARE).unwrap();
    let context = EffectFrameContext::new(
        Rational::FPS_25,
        geometry,
        TimelineTimeRange::new(start, TimelineTime::new(duration, 25).unwrap()).unwrap(),
    )
    .unwrap();
    PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        &effects,
        &[],
        &[],
        &[],
        SPACE,
        context,
        &LutPreparationCache::uncached(),
    )
    .unwrap()
}

fn pixels(case: Case, offset: i64) -> Vec<[f32; 4]> {
    // Exactly 100 eligible pixels. The CPU trim target ceil(100*(7/100))
    // in binary64 is eight, whereas a rounded binary32 calculation gives seven.
    (0..WIDTH * HEIGHT)
        .map(|i| {
            if i >= 100 || (case == Case::BlankBarrier && offset.abs() == 1) {
                return [4., -1., 0.123, 0.];
            }
            let a = if i % 7 == 0 { 1. / 65535. } else { 0.5 };
            if matches!(case, Case::Below | Case::Above) {
                let v = if offset == 0 { 50. / 255. } else { 135. / 255. };
                return [v, v, v, a];
            }
            let r = if i < 7 {
                0.
            } else {
                0.25 + i as f32 * 0.005 + offset as f32 * 0.02
            };
            [r, 0.8 - i as f32 * 0.002, 0.21 + (i % 13) as f32 * 0.04, a]
        })
        .collect()
}

#[test]
fn device_auto_correct_obeys_clamped_windows_and_exact_scene_barriers() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("physical GPU required for Auto Correct");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    let mut runtime = HeterogeneousGpuContinuationRuntime::new(
        context,
        GpuColorFrameWgpuResourcePoolOptions::default(),
    )
    .unwrap();
    for (case, frame, samples, current) in [
        (Case::Singleton, 250, 1, 0),
        (Case::Pair, 251, 2, 1),
        (Case::First, 250, 3, 0),
        (Case::Penultimate, 273, 4, 2),
        (Case::AnimatedPrefix, 260, 5, 2),
        (Case::BlankBarrier, 260, 5, 2),
        (Case::Below, 260, 5, 2),
        (Case::Above, 260, 5, 2),
    ] {
        let start = TimelineTime::new(250, 25).unwrap();
        let now = TimelineTime::new(frame, 25).unwrap();
        let extent = EffectFrameExtent::new(WIDTH, HEIGHT);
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
            prepare_temporal_frame_execution(&program(case, start, now), &request, |_| Ok(1))
                .unwrap();
        let schedule = execution.plan_gpu_execution().unwrap();
        assert_eq!(schedule.leaves().len(), samples);
        let step = schedule.steps().last().unwrap().operation();
        let TemporalGpuStepOperation::Histogram { inputs, current: root, .. } = step else {
            panic!("expected histogram")
        };
        assert_eq!(inputs.len(), samples);
        assert_eq!(*root, current);
        let animated = case == Case::AnimatedPrefix;
        assert_eq!(
            schedule.steps().len(),
            if animated { samples + 1 } else { 1 }
        );
        let chains = schedule
            .steps()
            .iter()
            .map(|s| temporal_spatial_chain(extent, s.operation()).unwrap())
            .collect::<Vec<_>>();
        let demand = estimate_temporal_demand(&schedule, &EmptyMatte, &chains, |_| false).unwrap();
        assert_eq!(demand.textures, (samples + schedule.steps().len()) as u64);
        let scratch = 20736 + 64 * samples as u64 + 16 + if animated { 3096 } else { 4 };
        assert_eq!(
            demand.bytes,
            demand.textures * u64::from(WIDTH * HEIGHT) * 16 + scratch
        );
        let demands = execution.demands();
        let resolved = demands.requests().iter().copied().map(|request| {
            let delta = request.time().checked_sub(now).unwrap();
            let offset = delta.numerator() * 25 / delta.denominator();
            assert_eq!(delta, TimelineTime::new(offset, 25).unwrap());
            let tile = EffectFrameTileF32::new(
                request.time(),
                extent,
                request.sampling(),
                request.input_roi().region(),
                1,
                pixels(case, offset),
            )
            .unwrap();
            (request, tile)
        });
        let mut frames = PreparedTemporalFrameSet::prepare(
            EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([case as u8 + 1; 32]),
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
        let run = |runtime: &mut HeterogeneousGpuContinuationRuntime,
                   token: &ExecutionCancellationToken,
                   frames: &mut PreparedTemporalFrameSet| {
            runtime.execute_temporal_schedule(
                &schedule,
                frames,
                &mut EmptyMatte,
                SPACE,
                Instant::now() + Duration::from_secs(90),
                token,
            )
        };
        let token = ExecutionCancellationToken::new();
        token.cancel();
        assert!(matches!(
            run(&mut runtime, &token, &mut frames.clone()),
            Err(TemporalGpuExecutionError::Cancelled)
        ));
        let gpu = run(
            &mut runtime,
            &ExecutionCancellationToken::new(),
            &mut frames,
        )
        .unwrap();
        assert_eq!(
            (gpu.uploads(), gpu.dispatches(), gpu.readbacks()),
            (samples, schedule.steps().len(), 1)
        );
        assert_eq!(gpu.output().peak_working_bytes() as u64, demand.bytes);
        let expected = cpu.tile().pixels();
        let actual = gpu.output().tile().pixels();
        assert_eq!(expected.len(), actual.len());
        let original = pixels(case, 0);
        if case == Case::Below {
            assert_eq!(expected, original);
        } else {
            assert!(
                max_channel_difference(expected, &original) > 0.1,
                "{case:?}"
            );
        }
        for (index, (a, b)) in actual.iter().zip(expected).enumerate() {
            assert_eq!(a[3], b[3]);
            assert!(
                (0..3).all(|i| (a[i] - b[i]).abs() <= PARITY_TOLERANCE),
                "{case:?} {index}: {a:?} vs {b:?}"
            );
        }
    }
}
