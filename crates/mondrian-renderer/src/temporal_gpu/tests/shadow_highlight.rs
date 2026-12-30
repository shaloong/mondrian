use super::*;
use mondrian_core::{automation::Keyframe, Rational, SampleAspectRatio, TimelineTimeRange};
use mondrian_effects::{
    EffectFrameContext, EffectGpuSpatialPass, EffectProjectGeometry, LutPreparationCache,
};

const W: u32 = 69;
const H: u32 = 37;
fn time(index: i64) -> TimelineTime {
    TimelineTime::new(25 + index, 25).unwrap()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Case {
    First,
    Last,
    Single,
    Manual,
    NoCuts,
    Barrier,
    Cut,
    Empty,
    Prefix,
    Identity,
}

impl Case {
    fn samples(self) -> &'static [i64] {
        match self {
            Self::First => &[0, 1, 6],
            Self::Last => &[18, 23, 24],
            Self::Single | Self::Manual => &[10],
            _ => &[4, 9, 10, 11, 16],
        }
    }
    fn center(self) -> i64 {
        match self {
            Self::First => 0,
            Self::Last => 24,
            _ => 10,
        }
    }
}

fn program(case: Case, space: WorkingColorSpace) -> PreparedEffectProgram {
    let kind = EffectType::HighlightRecovery;
    let mut effect = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
    for (name, value) in [
        ("auto_amounts", PropertyValue::Bool(true)),
        ("temporal_smoothing", PropertyValue::Float(0.5)),
        (
            "scene_detection",
            PropertyValue::Float(match case {
                Case::Cut => 0.01,
                Case::Barrier => 1.,
                _ => 0.,
            }),
        ),
        ("shadow_radius", PropertyValue::Float(100.)),
        ("highlight_radius", PropertyValue::Float(1.5)),
        ("shadow_tonal_width", PropertyValue::Float(75.)),
        ("highlight_tonal_width", PropertyValue::Float(80.)),
        ("black_clip", PropertyValue::Float(7.)),
        ("white_clip", PropertyValue::Float(7.)),
        ("color_correction", PropertyValue::Float(-40.)),
        ("midtone_contrast", PropertyValue::Float(35.)),
    ] {
        effect
            .set_static_value_by_parameter(&kind.parameter_id(name).unwrap(), value)
            .unwrap();
    }
    let mut effects = Vec::new();
    let scalar = PropertyValue::Float;
    let mut animate = |parameter: &str, first, now| {
        for (t, v) in [(time(0), first), (time(10), now)] {
            effect
                .properties
                .set_keyframe(&kind.property_path(parameter), Keyframe::linear(t, v))
                .unwrap();
        }
    };
    match case {
        Case::Single => animate("temporal_smoothing", scalar(0.5), scalar(0.)),
        Case::Identity => animate("blend_with_original", scalar(0.), scalar(100.)),
        Case::Manual => {
            for (index, automatic) in [(0, true), (10, false)] {
                effect
                    .properties
                    .set_keyframe(
                        &kind.property_path("auto_amounts"),
                        Keyframe::from_preset(
                            time(index),
                            PropertyValue::Bool(automatic),
                            mondrian_core::automation::InterpolationType::Hold,
                        ),
                    )
                    .unwrap();
            }
        }
        Case::Prefix => {
            let kind = EffectType::BrightnessContrast;
            let mut prefix = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
            for (index, value) in [(0, -0.18), (24, 0.25)] {
                prefix
                    .properties
                    .set_keyframe(
                        &kind.property_path("brightness"),
                        Keyframe::linear(time(index), scalar(value)),
                    )
                    .unwrap();
            }
            effects.push(prefix);
        }
        _ => {}
    }
    effects.push(effect);
    let geometry = EffectProjectGeometry::new(W, H, SampleAspectRatio::SQUARE).unwrap();
    let context = EffectFrameContext::new(
        Rational::FPS_25,
        geometry,
        TimelineTimeRange::new(time(0), TimelineTime::ONE).unwrap(),
    )
    .unwrap();
    PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        &effects,
        &[],
        &[],
        &[],
        space,
        context,
        &LutPreparationCache::uncached(),
    )
    .unwrap()
}

fn pixels(case: Case, t: i64) -> Vec<[f32; 4]> {
    if (case == Case::Empty && t == case.center()) || (case == Case::Barrier && (t == 9 || t == 11))
    {
        return vec![[0.75, 0.5, 0.25, 0.]; (W * H) as usize];
    }
    if t != case.center() {
        let v = if t % 2 == 0 { 0.08 } else { 0.94 };
        return vec![[v, v, v, 0.8]; (W * H) as usize];
    }
    (0..W * H)
        .map(|i| match i % 101 {
            0 => [2.5, -0.125, 1.25, 0.00001],
            1 => [-0.1, -0.3, 0., 1.],
            2 => [0.8, 0.8, 0.1, 0.],
            _ => {
                let v = ((i * 17) % 113) as f32 / 112.;
                [v, v * 0.63, v * 0.5, 0.75]
            }
        })
        .collect()
}

#[test]
fn shadow_highlight_uses_chronological_stage_inputs_and_one_root_readback() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("physical GPU required");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::IntegratedGpu | wgpu::DeviceType::DiscreteGpu
    ));
    let mut runtime = HeterogeneousGpuContinuationRuntime::new(
        context,
        GpuColorFrameWgpuResourcePoolOptions::default(),
    )
    .unwrap();
    for space in [
        WorkingColorSpace::LinearRec709,
        WorkingColorSpace::LinearRec2020,
        WorkingColorSpace::AcesCg,
        WorkingColorSpace::LinearP3D65,
    ] {
        let mut single = Vec::new();
        for case in [
            Case::Single,
            Case::First,
            Case::Last,
            Case::Manual,
            Case::NoCuts,
            Case::Barrier,
            Case::Cut,
            Case::Empty,
            Case::Prefix,
            Case::Identity,
        ] {
            let actual = compare(&mut runtime, space, case);
            match case {
                Case::Single => single = actual,
                Case::NoCuts => assert!(max_channel_difference(&single, &actual) > 0.01),
                Case::Barrier | Case::Cut => assert_eq!(actual, single),
                _ => {}
            }
        }
    }
}

fn compare(
    runtime: &mut HeterogeneousGpuContinuationRuntime,
    space: WorkingColorSpace,
    case: Case,
) -> Vec<[f32; 4]> {
    let extent = EffectFrameExtent::new(W, H);
    let request = EffectTemporalExecutionRequest::new(
        1,
        EffectExecutionContinuity::Discontinuous,
        time(case.center()),
        extent,
        ImageSampling::UNIT_SQUARE,
        extent.full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution =
        prepare_temporal_frame_execution(&program(case, space), &request, |_| Ok(1)).unwrap();
    let schedule = execution.plan_gpu_execution().unwrap();
    let TemporalGpuStepOperation::Histogram {
        inputs,
        current,
        pass: EffectGpuSpatialPass::ShadowHighlight { grade },
    } = schedule.steps().last().unwrap().operation()
    else {
        panic!("expected histogram schedule for {case:?}")
    };
    let samples = case.samples().len();
    assert_eq!(schedule.leaves().len(), samples);
    assert_eq!(inputs.len(), samples);
    assert_eq!(case.samples()[*current], case.center());
    assert_eq!(grade.parameters().auto_amounts, case != Case::Manual);
    for (&t, &value) in case.samples().iter().zip(inputs.iter()) {
        if case == Case::Prefix {
            assert!(matches!(value, TemporalGpuValue::Graph { .. }));
        } else {
            assert_eq!(value, TemporalGpuValue::Source(time(t)));
        }
    }
    let chains = schedule
        .steps()
        .iter()
        .map(|step| temporal_spatial_chain(extent, step.operation()).unwrap())
        .collect::<Vec<_>>();
    let demand = estimate_temporal_demand(&schedule, &EmptyMatte, &chains, |_| false).unwrap();
    let count = (samples + schedule.steps().len() + 1) as u64;
    assert_eq!(demand.textures, count);
    assert_eq!(
        demand.bytes,
        count * u64::from(W * H) * 16 + 20_736 + 64 * samples as u64 + 80 * (samples as u64 + 1)
    );
    let demands = execution.demands();
    let resolved = demands.requests().iter().copied().map(|req| {
        let t = case
            .samples()
            .iter()
            .copied()
            .find(|i| time(*i) == req.time())
            .expect("exact source instant");
        assert_eq!(req.input_roi().region(), extent.full_frame_roi());
        let tile = EffectFrameTileF32::new(
            req.time(),
            extent,
            req.sampling(),
            req.input_roi().region(),
            1,
            pixels(case, t),
        )
        .unwrap();
        (req, tile)
    });
    let mut frames = PreparedTemporalFrameSet::prepare(
        EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([0x14; 32]),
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
    let deadline = Instant::now() + Duration::from_secs(90);
    if case == Case::Single {
        let token = ExecutionCancellationToken::new();
        token.cancel();
        assert!(matches!(
            runtime.execute_temporal_schedule(
                &schedule,
                &mut frames.clone(),
                &mut EmptyMatte,
                space,
                deadline,
                &token
            ),
            Err(TemporalGpuExecutionError::Cancelled)
        ));
    }
    let gpu = runtime
        .execute_temporal_schedule(
            &schedule,
            &mut frames,
            &mut EmptyMatte,
            space,
            deadline,
            &ExecutionCancellationToken::new(),
        )
        .unwrap();
    assert_eq!(
        (gpu.uploads(), gpu.dispatches(), gpu.readbacks()),
        (samples, schedule.steps().len(), 1)
    );
    assert_eq!(gpu.output().peak_working_bytes() as u64, demand.bytes);
    let expected = cpu.tile().pixels();
    let actual = gpu.output().tile().pixels();
    assert_eq!(actual.len(), expected.len());
    if matches!(case, Case::Identity | Case::Empty) {
        assert_eq!(actual, pixels(case, case.center()));
    } else {
        assert!(max_channel_difference(expected, &pixels(case, case.center())) > 0.01);
    }
    for (i, (a, b)) in actual.iter().zip(expected).enumerate() {
        assert_eq!(a[3], b[3]);
        assert!(
            (0..3).all(|c| (a[c] - b[c]).abs() <= PARITY_TOLERANCE),
            "{space:?} {case:?} {i}: {a:?} vs {b:?}"
        );
    }
    actual.to_vec()
}
