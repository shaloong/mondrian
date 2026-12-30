use super::*;
use mondrian_core::{automation::Keyframe, Rational, SampleAspectRatio, TimelineTimeRange};
use mondrian_effects::{
    DeflickerStabilize, EffectFrameContext, EffectProjectGeometry, LutPreparationCache,
};

const WIDTH: u32 = 320;
const HEIGHT: u32 = 101;
const SPACE: WorkingColorSpace = WorkingColorSpace::LinearRec2020;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum Case {
    First,
    Weighted,
    Animated,
    Missing,
    Equal,
    FlatChannel,
    ExtremeGain,
    CurveLower,
    CurveUpper,
}

fn program(
    mode: DeflickerStabilize,
    case: Case,
    start: TimelineTime,
    now: TimelineTime,
) -> PreparedEffectProgram {
    let kind = EffectType::Deflicker;
    let mut effect = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
    for (key, value) in [
        ("stabilize", PropertyValue::Enum(mode.key().to_owned())),
        (
            "black_point",
            PropertyValue::Vec2(glam::Vec2::new(50., 50.)),
        ),
        ("midpoint", PropertyValue::Vec2(glam::Vec2::new(159., 50.))),
        (
            "white_point",
            PropertyValue::Vec2(glam::Vec2::new(269., 50.)),
        ),
        ("sample_size", PropertyValue::Float(50.)),
    ] {
        effect
            .set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
            .unwrap();
    }
    let mut effects = Vec::new();
    if case == Case::Animated {
        let mut prefix =
            mondrian_effects::instantiate_effect_node(EffectType::BrightnessContrast).unwrap();
        for (time, gain, x, radius) in [(start, 0.04, 24.25, 2.5), (now, 0.01, 73.75, 1.25)] {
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
                    &kind.property_path("black_point"),
                    Keyframe::linear(time, PropertyValue::Vec2(glam::Vec2::new(x, 50.))),
                )
                .unwrap();
            effect
                .properties
                .set_keyframe(
                    &kind.property_path("sample_size"),
                    Keyframe::linear(time, PropertyValue::Float(radius)),
                )
                .unwrap();
        }
        effects.push(prefix);
    }
    effects.push(effect);
    let geometry = EffectProjectGeometry::new(WIDTH, HEIGHT, SampleAspectRatio::SQUARE).unwrap();
    let context = EffectFrameContext::new(
        Rational::FPS_25,
        geometry,
        TimelineTimeRange::new(start, TimelineTime::ONE).unwrap(),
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

fn source(case: Case, reference: bool) -> Vec<[f32; 4]> {
    let mut pixels = Vec::with_capacity((WIDTH * HEIGHT) as usize);
    let levels = match (case, reference) {
        (Case::CurveLower, false) | (Case::CurveUpper, true) => [0., 0.0625, 1.],
        (Case::CurveLower, true) | (Case::CurveUpper, false) => [0., 0.5, 1.],
        (Case::ExtremeGain, true) => [0.75, 0.8, 0.875],
        (Case::Equal, _) | (_, false) => [0.125, 0.375, 0.875],
        (_, true) => [0.25, 0.625, 0.8125],
    };
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let anchor = usize::from(x >= 109) + usize::from(x >= 219);
            let mut v = levels[anchor];
            let mut alpha = 1.;
            if case == Case::Weighted {
                alpha = ((3 * x + 5 * y) % 13) as f32 / 12.;
                v += (alpha - 0.5) * if reference { 0.11 } else { -0.08 };
            }
            if case == Case::Animated && x < 100 && (reference != (x < 50)) {
                v = 0.75;
            }
            if case == Case::Missing && reference && anchor == 0 {
                alpha = 0.;
            }
            let blue = if case == Case::FlatChannel { 0.25 } else { v };
            pixels.push([v, v, blue, alpha]);
        }
    }
    // Probes between the anchor windows. An identity must leave extended
    // values untouched even when some, but not all, anchors are usable.
    pixels[102] = [0.40, 0.55, 0.72, 1. / 65535.];
    pixels[103] = [4., 0.3, -1., 0.];
    pixels[104] = [1.4, -0.2, 0.4, 0.5];
    pixels
}

#[test]
fn device_deflicker_uses_frozen_start_and_reduces_only_the_required_anchors() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("physical GPU required for deflicker");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    let mut runtime = HeterogeneousGpuContinuationRuntime::new(
        context,
        GpuColorFrameWgpuResourcePoolOptions::default(),
    )
    .unwrap();
    for mode in DeflickerStabilize::ALL {
        for case in [
            Case::First,
            Case::Weighted,
            Case::Missing,
            Case::Equal,
            Case::ExtremeGain,
        ] {
            compare(&mut runtime, mode, case);
        }
    }
    compare(&mut runtime, DeflickerStabilize::Levels, Case::Animated);
    compare(&mut runtime, DeflickerStabilize::Levels, Case::FlatChannel);
    compare(&mut runtime, DeflickerStabilize::Curves, Case::FlatChannel);
    for case in [Case::CurveLower, Case::CurveUpper] {
        compare(&mut runtime, DeflickerStabilize::Curves, case);
    }
}

fn compare(
    runtime: &mut HeterogeneousGpuContinuationRuntime,
    mode: DeflickerStabilize,
    case: Case,
) {
    let start = TimelineTime::new(250, 25).unwrap();
    let first = case == Case::First;
    let now = if first {
        start
    } else {
        TimelineTime::new(261, 25).unwrap()
    };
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
        prepare_temporal_frame_execution(&program(mode, case, start, now), &request, |_| Ok(1))
            .unwrap();
    let schedule = execution.plan_gpu_execution().unwrap();
    let samples = if first { 1 } else { 2 };
    assert_eq!(schedule.leaves().len(), samples);
    let last = schedule.steps().last().unwrap().operation();
    if first {
        assert!(matches!(
            last,
            TemporalGpuStepOperation::TemporalHold { .. }
        ));
    } else {
        assert!(matches!(last, TemporalGpuStepOperation::Deflicker { .. }));
    }
    let chains = schedule
        .steps()
        .iter()
        .map(|step| temporal_spatial_chain(extent, step.operation()).unwrap())
        .collect::<Vec<_>>();
    let demand = estimate_temporal_demand(&schedule, &EmptyMatte, &chains, |_| false).unwrap();
    assert_eq!(demand.textures, (samples + schedule.steps().len()) as u64);
    assert_eq!(
        demand.bytes,
        demand.textures * u64::from(WIDTH * HEIGHT) * 16 + if first { 0 } else { 256 }
    );

    let demands = execution.demands();
    let resolved = demands.requests().iter().copied().map(|request| {
        assert!(request.time() == now || request.time() == start);
        let tile = EffectFrameTileF32::new(
            request.time(),
            extent,
            request.sampling(),
            request.input_roi().region(),
            1,
            source(case, request.time() == start),
        )
        .unwrap();
        (request, tile)
    });
    let mut frames = PreparedTemporalFrameSet::prepare(
        EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([0x59; 32]),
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
            SPACE,
            Instant::now() + Duration::from_secs(90),
            &ExecutionCancellationToken::new(),
        )
        .unwrap();
    assert_eq!(gpu.uploads(), samples);
    assert_eq!(gpu.dispatches(), schedule.steps().len());
    assert_eq!(
        gpu.readbacks(),
        1,
        "only the completed root may cross to the host"
    );
    assert_eq!(gpu.output().peak_working_bytes() as u64, demand.bytes);
    let expected = cpu.tile().pixels();
    let actual = gpu.output().tile().pixels();
    assert_eq!(expected.len(), actual.len());
    if matches!(
        case,
        Case::Weighted | Case::Animated | Case::CurveLower | Case::CurveUpper
    ) {
        assert!(max_channel_difference(expected, &source(case, false)) > 0.1);
    } else {
        assert_eq!(expected, source(case, first));
        assert_eq!(actual, expected);
    }
    for (index, (a, b)) in actual.iter().zip(expected).enumerate() {
        assert_eq!(a[3], b[3]);
        assert!(
            (0..3).all(|i| (a[i] - b[i]).abs() <= PARITY_TOLERANCE),
            "{mode:?} {case:?} at {index}: {a:?} vs {b:?}"
        );
    }
    eprintln!(
        "deflicker {mode:?} {case:?}: {:e}",
        max_channel_difference(actual, expected)
    );
}
