use super::*;
use mondrian_core::{Rational, SampleAspectRatio};
use mondrian_effects::{
    EffectFrameTileF32, EffectGpuSpatialPass, EffectGpuStage, FilmGrainPreset,
    PreparedTemporalFrameSet,
};

#[test]
fn device_film_grain_preserves_authored_mask_feather_and_preview_in_one_schedule() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("real adapter required for Film Grain");
    let adapter = context.adapter.get_info();
    assert!(
        matches!(
            adapter.device_type,
            wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
        ),
        "{adapter:?}"
    );
    let mut runtime = HeterogeneousGpuContinuationRuntime::new(
        context,
        GpuColorFrameWgpuResourcePoolOptions::default(),
    )
    .unwrap();
    let extent = EffectFrameExtent::new(79, 57);
    let sampling = ImageSampling::new(
        SampleAspectRatio::new(4, 3).unwrap(),
        [Rational::new(1, 2), Rational::new(2, 3)],
    )
    .unwrap();
    let now = TimelineTime::new(11, 32).unwrap();
    let color_space = WorkingColorSpace::LinearRec709;
    let identity = EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([0x4b; 32]);
    let pixels: Vec<_> = (0..extent.width() * extent.height())
        .map(|i| {
            let (x, y) = ((i % extent.width()) as usize, (i / extent.width()) as usize);
            let mut pixel =
                current_source_pixel(x, y, extent.width() as usize, extent.height() as usize);
            pixel[3] = match i % 7 {
                0 => 0.,
                1 => 0.00001,
                _ => 0.625,
            };
            pixel
        })
        .collect();
    for (combine, projection, view) in [
        ("multiply", "center", "final"),
        ("screen", "stretch", "preview"),
    ] {
        let mut effect = mondrian_effects::instantiate_effect_node(EffectType::Grain).unwrap();
        let preset = FilmGrainPreset::ALL[6];
        for (id, value) in [
            ("preset", PropertyValue::Enum(preset.as_key().into())),
            ("view", PropertyValue::Enum(view.into())),
            ("preview_center", PropertyValue::Vec2([76.0, 40.0].into())),
            ("preview_width", PropertyValue::Float(70.)),
            ("preview_height", PropertyValue::Float(52.)),
            ("intensity", PropertyValue::Float(8.0)),
            ("animation_smoothly", PropertyValue::Float(0.75)),
            ("random_seed", PropertyValue::Float(253.)),
            ("blue_midtones", PropertyValue::Float(0.4)),
            ("blend_amount", PropertyValue::Float(85.0)),
            ("match_mode", PropertyValue::Enum("rgb".into())),
            ("match_tolerance", PropertyValue::Float(0.12)),
            ("match_softness", PropertyValue::Float(0.26)),
            ("matte_combination", PropertyValue::Enum(combine.into())),
            ("matte_size", PropertyValue::Enum(projection.into())),
            ("matte_blur", PropertyValue::Float(2.25)),
            (
                "matte_source",
                PropertyValue::VisualSource(VisualSourceReference::Asset {
                    asset_id: AssetId::new(),
                    retime: Default::default(),
                }),
            ),
        ] {
            effect
                .set_static_value_by_parameter(&EffectType::Grain.parameter_id(id).unwrap(), value)
                .unwrap();
        }
        // Hold the input at 5/16 s. The grain and its mask still belong to
        // the presentation instant (8.25 frames), not to the held image.
        let mut hold =
            mondrian_effects::instantiate_effect_node(EffectType::PosterizeTime).unwrap();
        hold.set_static_value_by_parameter(
            &EffectType::PosterizeTime.parameter_id("frame_rate").unwrap(),
            PropertyValue::Float(16.),
        )
        .unwrap();
        let program = PreparedEffectProgram::prepare(&[hold, effect], &[], color_space).unwrap();
        let request = EffectTemporalExecutionRequest::new(
            15,
            EffectExecutionContinuity::Discontinuous,
            now,
            extent,
            sampling,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        );
        let prepared = prepare_temporal_frame_execution(&program, &request, |_| Ok(913)).unwrap();
        let held = TimelineTime::new(5, 16).unwrap();
        let sources = prepared.demands().requests();
        assert_eq!(sources.len(), 2);
        assert!(sources.iter().any(|source| source.time() == now));
        assert!(sources.iter().any(|source| source.time() == held));
        let schedule = prepared.plan_gpu_execution().unwrap();
        assert_eq!(schedule.leaves().len(), 3);
        let mut kernels = Vec::new();
        for step in schedule.steps() {
            kernels.push(match step.operation() {
                TemporalGpuStepOperation::Spatial { plan, .. } => {
                    let [EffectGpuStage::Spatial {
                        pass: EffectGpuSpatialPass::FilmGrain { grade, .. },
                        ..
                    }] = plan.stages()
                    else {
                        panic!("one dedicated grain stage")
                    };
                    assert_eq!(grade.seed(), 253);
                    assert_eq!(grade.sample_index(), 8);
                    assert_eq!(grade.blend_weight(), 0.1875);
                    assert_eq!(grade.preset(), preset);
                    "grain"
                }
                TemporalGpuStepOperation::TemporalBlend { input, sample, mix } => {
                    assert_eq!(*input, TemporalGpuValue::Source(now));
                    assert_eq!(*sample, TemporalGpuValue::Source(held));
                    assert_eq!(*mix, 1.);
                    "hold"
                }
                TemporalGpuStepOperation::Qualifier { .. } => "match",
                TemporalGpuStepOperation::Auxiliary {
                    pass: EffectGpuSpatialPass::SetMatte { .. },
                    ..
                } => "mask",
                TemporalGpuStepOperation::MaskCombine { .. } => "combine",
                TemporalGpuStepOperation::MatteFeather { .. } => "feather",
                TemporalGpuStepOperation::MatteMix { .. } => "mix",
                TemporalGpuStepOperation::PreviewWindow { .. } => "preview",
                other => panic!("unexpected step {other:?}"),
            });
        }
        let mut expected_steps = vec![
            "combine", "feather", "grain", "hold", "mask", "match", "mix",
        ];
        if view == "preview" {
            expected_steps.push("preview");
        }
        kernels.sort_unstable();
        assert_eq!(kernels, expected_steps);
        let mut frames = PreparedTemporalFrameSet::prepare(
            identity,
            prepared.demands().clone(),
            prepared.demands().requests().iter().copied().map(|sample| {
                (
                    sample,
                    EffectFrameTileF32::new(
                        sample.time(),
                        extent,
                        sampling,
                        extent.full_frame_roi(),
                        913,
                        if sample.time() == held {
                            pixels.clone()
                        } else {
                            vec![[0., 0., 0., 1.]; pixels.len()]
                        },
                    )
                    .unwrap(),
                )
            }),
        )
        .unwrap();
        let masks = || GradientMatte {
            extent: EffectFrameExtent::new(23, 19),
            historical: TimelineTime::ZERO,
            copies: 0,
        };
        let cpu = EffectExecutionSession::default()
            .execute_prepared_temporal_f32_with_auxiliary(
                &prepared,
                &mut frames,
                &mut masks(),
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        let mut layer = masks();
        let gpu = runtime
            .execute_temporal_schedule(
                &schedule,
                &mut frames,
                &mut layer,
                color_space,
                Instant::now() + Duration::from_secs(120),
                request.cancellation(),
            )
            .unwrap();
        assert_eq!(layer.copies, 1);
        assert_eq!(gpu.uploads(), 3);
        assert_eq!(gpu.dispatches(), schedule.steps().len());
        assert_eq!(gpu.readbacks(), 1);
        let actual = gpu.output().tile().pixels();
        let reference = cpu.tile().pixels();
        assert_eq!(actual.len(), pixels.len());
        assert_eq!(reference.len(), pixels.len());
        let mut visible = 0;
        for (i, (source, (a, b))) in pixels.iter().zip(actual.iter().zip(reference)).enumerate() {
            assert_eq!(a[3], source[3]);
            if source[3] == 0.00001 && (a[0] - source[0]).abs() > 0.001 {
                visible += 1;
            }
            for c in 0..4 {
                assert!(
                    (a[c] - b[c]).abs() <= PARITY_TOLERANCE,
                    "{view} pixel {i}: {a:?} vs {b:?}"
                );
            }
        }
        assert!(visible > 0);
        eprintln!(
            "Film Grain {combine}/{view} {adapter:?}, maximum error {:.9e}",
            max_channel_difference(actual, reference)
        );
    }
}
