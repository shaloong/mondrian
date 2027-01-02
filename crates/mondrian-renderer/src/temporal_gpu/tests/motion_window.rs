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
    prepare(effect)
}
fn deblur_program(
    duration: i64,
    method: &str,
    strength: f32,
    sensitivity: f32,
) -> PreparedEffectProgram {
    let kind = EffectType::MotionDeblur;
    let mut effect = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
    for (key, value) in [
        ("duration", PropertyValue::Int(duration)),
        ("method", PropertyValue::Enum(method.to_owned())),
        ("strength", PropertyValue::Float(strength)),
        ("sensitivity", PropertyValue::Float(sensitivity)),
    ] {
        effect
            .set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
            .unwrap();
    }
    prepare(effect)
}
fn prepare(effect: mondrian_effects::EffectNode) -> PreparedEffectProgram {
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

fn reconstruction_frame(offset: i64, cut: bool) -> Vec<[f32; 4]> {
    let travel = if offset < 0 { 2 } else { 3 };
    let shifted = (0..WIDTH * HEIGHT)
        .map(|i| {
            if cut && offset != 0 {
                return [0.; 4];
            }
            let x = (i % WIDTH).wrapping_sub((offset * travel) as u32);
            let y = i / WIDTH;
            let mut z = x.wrapping_mul(0x9e3779b9) ^ y.wrapping_mul(0x85ebca6b);
            z = (z ^ (z >> 16)).wrapping_mul(0x7feb352d);
            z = (z ^ (z >> 15)).wrapping_mul(0x846ca68b);
            let v = ((z ^ (z >> 16)) & 255) as f32 / 255.;
            [
                v * 2. - 0.3,
                v,
                v * 1.5,
                if y < 3 {
                    0.
                } else if y < 7 {
                    0.01
                } else {
                    0.625
                },
            ]
        })
        .collect::<Vec<_>>();
    if offset != 0 {
        return shifted;
    }
    let mut out = shifted.clone();
    for (i, taps) in shifted.windows(3).enumerate() {
        if i % (WIDTH as usize) < WIDTH as usize - 2 {
            for k in 0..3 {
                out[i + 1][k] = taps[1][k] * 0.50 + (taps[0][k] + taps[2][k]) * 0.25;
            }
        }
    }
    out
}

fn hardware() -> HeterogeneousGpuContinuationRuntime {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("motion filtering needs a physical device");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    HeterogeneousGpuContinuationRuntime::new(
        context,
        GpuColorFrameWgpuResourcePoolOptions::default(),
    )
    .unwrap()
}

#[test]
fn device_motion_blur_integrates_real_frames_and_respects_scene_boundaries() {
    let mut runtime = hardware();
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
        Case {
            name: "motion_blur",
            case,
            n,
            count,
            cut,
            image,
            program: program(control, samples, angle),
        }
        .compare(&mut runtime);
    }
}

#[test]
fn device_motion_deblur_reconstructs_detail_and_preserves_coverage() {
    let mut runtime = hardware();
    for (case, (duration, method, strength, sensitivity, n, count, cut)) in [
        (1, "standard", 100., 50., 20, 3, false),
        (2, "high_quality", 80., 40., 20, 5, false),
        (3, "high_quality", 200., 100., 20, 7, false),
        (3, "standard", 100., 50., 0, 4, false),
        (1, "high_quality", 100., 50., 39, 2, false),
        (3, "standard", 100., 50., 20, 7, true),
    ]
    .into_iter()
    .enumerate()
    {
        Case {
            name: "motion_deblur",
            case,
            n,
            count,
            cut,
            image: reconstruction_frame,
            program: deblur_program(duration, method, strength, sensitivity),
        }
        .compare(&mut runtime);
    }
}

#[test]
fn device_translation_refinement_reaches_both_motion_consumers() {
    let mut runtime = hardware();
    for (kind, name, source) in [
        (
            EffectType::MotionBlur,
            "motion_blur",
            image as fn(i64, bool) -> Vec<[f32; 4]>,
        ),
        (
            EffectType::MotionDeblur,
            "motion_deblur",
            reconstruction_frame,
        ),
    ] {
        let mut effect = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
        effect
            .set_static_value_by_parameter(
                &kind.parameter_id("flow_algorithm").unwrap(),
                PropertyValue::Enum("translation_lk".into()),
            )
            .unwrap();
        Case {
            name,
            case: 0,
            n: 20,
            count: 3,
            cut: false,
            image: source,
            program: prepare(effect),
        }
        .compare(&mut runtime);
    }
}

#[test]
fn device_timewarp_shutter_reuses_motion_pairs_and_integrates_exact_and_mixed_taps() {
    let mut runtime = hardware();
    for (case, (method, algorithm, samples, angle, phase, count)) in [
        ("pixel_motion", "pyramidal", 4, 720., 180., 4),
        ("pixel_motion", "translation_lk", 5, 900., 0., 3),
        ("frame_mix", "pyramidal", 65, 900., 0., 5),
        ("whole_frames", "pyramidal", 65, 900., 0., 4),
    ]
    .into_iter()
    .enumerate()
    {
        let kind = EffectType::Timewarp;
        let mut effect = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
        for (key, value) in [
            ("method", PropertyValue::Enum(method.into())),
            ("speed", PropertyValue::Float(100.)),
            ("flow_algorithm", PropertyValue::Enum(algorithm.into())),
            ("vector_detail", PropertyValue::Int(65)),
            ("global_smoothing", PropertyValue::Float(800.)),
            ("local_smoothing", PropertyValue::Float(2000.)),
            ("smoothing_iterations", PropertyValue::Int(3)),
            ("motion_blur", PropertyValue::Bool(true)),
            ("shutter_control", PropertyValue::Int(1)),
            ("shutter_angle", PropertyValue::Float(angle)),
            ("shutter_phase", PropertyValue::Float(phase)),
            ("shutter_samples", PropertyValue::Int(samples)),
        ] {
            effect
                .set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
                .unwrap();
        }
        Case {
            name: "motion_interpolate",
            case,
            n: 20,
            count,
            cut: false,
            image,
            program: prepare(effect),
        }
        .compare(&mut runtime);
    }
}

#[test]
fn device_timewarp_interpolates_the_selected_pair_for_both_solvers() {
    let mut runtime = hardware();
    for (case, (algorithm, position, cut)) in [
        ("pyramidal", 3.5, false),
        ("translation_lk", 20.25, false),
        ("pyramidal", 20.25, true),
        ("translation_lk", 31.75, false),
        ("pyramidal", 3.5, false),
        ("translation_lk", 20.25, false),
        ("pyramidal", 20.25, false),
        ("translation_lk", 20.25, false),
        ("pyramidal", 3.5, false),
        ("pyramidal", 20., false),
        ("translation_lk", 39., false),
        ("pyramidal", 20.25, false),
    ]
    .into_iter()
    .enumerate()
    {
        let kind = EffectType::Timewarp;
        let mut effect = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
        for (key, value) in [
            ("adjust_by", PropertyValue::Enum("source_frame".into())),
            ("source_frame", PropertyValue::Float(position)),
            ("method", PropertyValue::Enum("pixel_motion".into())),
            ("flow_algorithm", PropertyValue::Enum(algorithm.into())),
        ] {
            effect
                .set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
                .unwrap();
        }
        if case >= 9 {
            effect
                .set_static_value_by_parameter(
                    &kind.parameter_id("flow_view").unwrap(),
                    PropertyValue::Enum(["forward", "backward", "confidence"][case - 9].into()),
                )
                .unwrap();
        }
        if (6..9).contains(&case) {
            for (key, value) in [
                ("block_size", PropertyValue::Int([17, 4, 1000][case - 6])),
                ("adapt_brightness", PropertyValue::Bool(case != 8)),
            ] {
                effect
                    .set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
                    .unwrap();
            }
        }
        if matches!(case, 4 | 5) {
            for (key, value) in [
                ("one_sided", PropertyValue::Bool(case == 4)),
                ("warp_left", PropertyValue::Float(23.)),
                ("warp_right", PropertyValue::Float(90.)),
                ("warp_bottom", PropertyValue::Float(11.)),
                ("warp_top", PropertyValue::Float(80.)),
                (
                    "error_threshold",
                    PropertyValue::Float(if case == 4 { 1.25 } else { 0.75 }),
                ),
                ("warp_filter", PropertyValue::Enum("nearest".into())),
            ] {
                effect
                    .set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
                    .unwrap();
            }
        }
        if case == 1 || case == 3 {
            for key in ["red_weight", "green_weight", "blue_weight"] {
                let value = if case == 1 && key == "green_weight" {
                    100.
                } else {
                    0.
                };
                effect
                    .set_static_value_by_parameter(
                        &kind.parameter_id(key).unwrap(),
                        PropertyValue::Float(value),
                    )
                    .unwrap();
            }
        }
        Case {
            name: "motion_interpolate",
            case,
            n: 20,
            count: 2,
            cut,
            image,
            program: prepare(effect),
        }
        .compare(&mut runtime);
    }
}

fn bit(value: bool) -> f32 {
    u8::from(value) as f32
}
struct WarpLayers;
impl EffectTemporalAuxiliaryProvider for WarpLayers {
    fn source_identity(&self) -> EffectTemporalSourceIdentity {
        EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([93; 32])
    }
    fn retained_coverage_bytes(&self) -> usize {
        0
    }
    fn auxiliary_image(
        &self,
        time: TimelineTime,
        slot: u32,
    ) -> Option<(EffectFrameExtent, ImageSampling, EffectValueFormat)> {
        assert!(time == tt(3) || time == tt(4));
        (slot < 2).then_some((
            EffectFrameExtent::new(WIDTH, HEIGHT),
            ImageSampling::UNIT_SQUARE,
            EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                ColorFrameAlpha::StraightCoverage,
            ),
        ))
    }
    fn copy_auxiliary(
        &mut self,
        request: EffectTemporalAuxiliaryRequest,
        _: &ExecutionCancellationToken,
        destination: &mut Vec<[f32; 4]>,
    ) -> Result<(), EffectTemporalFrameProviderError> {
        destination.clear();
        let next = bit(request.context_time() == tt(4));
        for _ in 0..HEIGHT {
            for x in 0..WIDTH {
                destination.push(if request.slot() == 0 {
                    [
                        2. + next,
                        if (x + 2 * u32::from(next == 0.)) % 8 < 4 {
                            1.
                        } else {
                            0.
                        },
                        -0.5,
                        1.,
                    ]
                } else {
                    [if x < 16 { 0. } else { 0.75 + 0.25 * next }, 0., 0., 1.]
                });
            }
        }
        Ok(())
    }
}

#[test]
fn timewarp_samples_an_independent_picture_and_motion_mask_on_the_device() {
    use mondrian_core::{SequenceId, VisualSourceReference};
    let mut runtime = hardware();
    let kind = EffectType::Timewarp;
    let mut effect = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
    let layer = || {
        PropertyValue::VisualSource(VisualSourceReference::Sequence {
            sequence_id: SequenceId::new(),
            retime: Default::default(),
        })
    };
    for (k, v) in [
        ("adjust_by", PropertyValue::Enum("source_frame".into())),
        ("source_frame", PropertyValue::Float(3.5)),
        ("method", PropertyValue::Enum("pixel_motion".into())),
        ("warp_source", layer()),
        ("mask_source", layer()),
        ("mask_channel", PropertyValue::Enum("red".into())),
    ] {
        effect.set_static_value_by_parameter(&kind.parameter_id(k).unwrap(), v).unwrap();
    }
    let render = |runtime: &mut HeterogeneousGpuContinuationRuntime, effect, case| {
        Case {
            name: "motion_interpolate",
            case,
            n: 20,
            count: 6,
            cut: false,
            image,
            program: prepare(effect),
        }
        .compare_layers(runtime, &mut WarpLayers)
    };
    let pixels = render(&mut runtime, effect.clone(), 40);
    // No motion is permitted in the masked-out strip, including transparent guide pixels.
    for row in pixels.chunks_exact(WIDTH as usize) {
        for (x, px) in row[..16].iter().enumerate() {
            let green = (bit((x + 2) % 8 < 4) + bit(x % 8 < 4)) * 0.5;
            assert_eq!(*px, [2.5, green, -0.5, 1.]);
        }
    }
    assert!(pixels
        .chunks_exact(WIDTH as usize)
        .any(|row| row.iter().enumerate().skip(16).any(|(x, p)| {
            let simple = (bit((x + 2) % 8 < 4) + bit(x % 8 < 4)) * 0.5;
            (simple - p[1]).abs() > 0.01
        })));

    // Both masks are pure red. In luma mode the deviation from an unwarped
    // mix must be scaled by Rec.2020 Y, even when guide weights differ.
    effect
        .set_static_value_by_parameter(
            &kind.parameter_id("mask_channel").unwrap(),
            PropertyValue::Enum("luma".into()),
        )
        .unwrap();
    let luma = render(&mut runtime, effect, 41);
    let red_y = SPACE.luminance_coefficients()[0];
    for (i, (red, masked)) in pixels.iter().zip(&luma).enumerate() {
        let x = i % WIDTH as usize;
        let simple = (bit((x + 2) % 8 < 4) + bit(x % 8 < 4)) * 0.5;
        let expected = simple + red_y * (red[1] - simple);
        assert!(
            (masked[1] - expected).abs() <= PARITY_TOLERANCE,
            "pixel {i}"
        );
    }
}

struct Case {
    name: &'static str,
    case: usize,
    n: i64,
    count: usize,
    cut: bool,
    image: fn(i64, bool) -> Vec<[f32; 4]>,
    program: PreparedEffectProgram,
}
impl Case {
    fn compare(self, runtime: &mut HeterogeneousGpuContinuationRuntime) {
        self.compare_layers(runtime, &mut EmptyMatte);
    }
    fn compare_layers(
        self,
        runtime: &mut HeterogeneousGpuContinuationRuntime,
        layers: &mut dyn EffectTemporalAuxiliaryProvider,
    ) -> Vec<[f32; 4]> {
        let Self { name, case, n, count, cut, image, program } = self;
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
        let execution = prepare_temporal_frame_execution(&program, &request, |_| Ok(1)).unwrap();
        let schedule = execution.plan_gpu_execution().unwrap();
        assert_eq!(schedule.leaves().len(), count);
        assert_eq!(schedule.steps().len(), 1);
        let step = schedule.steps()[0].operation();
        let TemporalGpuStepOperation::Motion { inputs, grade } = step else {
            panic!("motion filtering was not scheduled")
        };
        assert_eq!(inputs.len(), count);
        assert_eq!(grade.filter().name(), name);
        let plan =
            crate::motion_gpu::Plan::new([WIDTH, HEIGHT], grade.filter(), &wgpu::Limits::default())
                .unwrap();
        let demand = estimate_temporal_demand(&schedule, layers, &[None], |_| false).unwrap();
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
                layers,
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        let gpu = runtime
            .execute_temporal_schedule(
                &schedule,
                &mut frames,
                layers,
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
        if name == "motion_deblur" {
            assert!(expected.iter().zip(&original).all(|(a, b)| a[3] == b[3]));
        }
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
        eprintln!(
            "{name} case {case} maximum absolute RGBA error {:.9e}",
            max_channel_difference(expected, actual)
        );
        for (index, (a, b)) in expected.iter().zip(actual).enumerate() {
            assert!(
                (0..4).all(|i| (a[i] - b[i]).abs() <= PARITY_TOLERANCE),
                "case {case} pixel {index}: {a:?} vs {b:?}"
            );
        }
        actual.to_vec()
    }
}
