//! Full-graph device checks with deliberately different grids for all roles.
use super::*;
use crate::multi_source_gpu::{resolve_sources, MultiSourceGpu, MultiSourceJob};
use mondrian_core::{
    ImageSampling, Rational, SampleAspectRatio, SceneLightFalloff, SceneLightSample,
    SceneLightSource,
};
use mondrian_effects::{
    caustics::{CausticsParameters, Fit, Light, Repeat},
    compile_reference_render_graph, lower_effect_graph_to_gpu_pipeline, AuxiliaryFloatFrame,
    AuxiliaryFloatInput, CausticsGrade, EffectColorDomainContract, EffectExecutionSession,
    EffectFrameExtent, EffectGpuStage, EffectGraphBuilderState, EffectProcessorControl,
    EffectValueFormat, EffectWorkingPrecision, MultiSourceEffect, SceneLighting, SceneProjection,
    IDENTITY_AFFINE,
};

fn caustics_pipeline(
    p: CausticsParameters,
) -> std::sync::Arc<mondrian_effects::CompiledEffectGraph> {
    let mut builder = EffectGraphBuilderState::new();
    let sources = [9, 3, 5].map(|slot| {
        Some(builder.append_external_input(
            slot,
            EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                ColorFrameAlpha::StraightCoverage,
            ),
            EffectColorDomainContract::SCENE_LINEAR,
        ))
    });
    builder.append_multi_source(
        MultiSourceEffect::Caustics(std::sync::Arc::new(CausticsGrade::new(p).unwrap())),
        sources,
    );
    compile_reference_render_graph(builder.finish()).unwrap()
}

#[test]
fn caustics_4k_resource_plan_reuses_integer_storage_and_rejects_oversized_frames() {
    for (height, strength, dispatches, bytes) in [
        (0., 1., 1, 392),
        (1., 0., 4, 70_779_264),
        (1., 1., 5, 70_779_264),
    ] {
        let graph = caustics_pipeline(CausticsParameters {
            wave_height: height,
            caustics_strength: strength,
            ..Default::default()
        });
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph)
            .unwrap()
            .with_image_sampling(ImageSampling::UNIT_SQUARE);
        let [EffectGpuStage::Spatial { pass, .. }] = pipeline.stages() else {
            panic!("expected one multi-source step");
        };
        let extent = EffectFrameExtent::new(4096, 2160);
        let plan = crate::caustics_gpu::plan(pass, extent).unwrap();
        assert_eq!(plan.draws, dispatches);
        assert_eq!(plan.private_textures, 0);
        assert_eq!(plan.scratch_bytes, bytes);
        assert_eq!(plan.working_bytes(extent), bytes + 4096 * 2160 * 32);
        assert!(crate::caustics_gpu::plan(pass, EffectFrameExtent::new(8192, 4097)).is_err());
    }
}

#[test]
fn caustics_device_admission_needs_the_scene_and_projection_before_allocating() {
    let base = CausticsGrade::new(CausticsParameters {
        light_type: Light::FirstSequence,
        ..Default::default()
    })
    .unwrap();
    let admit = |grade: CausticsGrade| {
        crate::caustics_gpu::plan(
            &mondrian_effects::EffectGpuSpatialPass::Caustics {
                grade: std::sync::Arc::new(grade),
                slots: vec![None; 3].into(),
                sampling: Some(ImageSampling::UNIT_SQUARE),
            },
            EffectFrameExtent::new(1, 1),
        )
    };
    use crate::spatial_pass_gpu::EffectSpatialGpuError;
    use mondrian_effects::CausticsError;
    assert!(matches!(
        admit(base.clone()),
        Err(EffectSpatialGpuError::Caustics(
            CausticsError::MissingSceneLights
        ))
    ));
    let sample = SceneLightSample {
        source: SceneLightSource::Point {
            position: [1., 1., 1.],
            falloff: SceneLightFalloff::None,
        },
        ..Default::default()
    };
    let projected = base.with_scene_lighting(std::sync::Arc::new(
        SceneLighting::freeze(&[sample]).unwrap(),
    ));
    assert!(matches!(
        admit(projected),
        Err(EffectSpatialGpuError::Caustics(
            CausticsError::MissingProjection
        ))
    ));
    assert_eq!(
        admit(base.with_scene_lighting(std::sync::Arc::new(SceneLighting::freeze(&[]).unwrap())))
            .unwrap()
            .draws,
        1
    );
}

#[test]
fn spatial_chain_caustics_raw_and_composite_match_for_independent_roles() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("hardware required for caustics");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    let space = WorkingColorSpace::LinearRec709;
    let sampling = ImageSampling::new(
        SampleAspectRatio::new(4, 3).unwrap(),
        [Rational::new(1, 2), Rational::new(2, 3)],
    )
    .unwrap();
    let make = |width: u32, height: u32, sampling| {
        let data = (0..width * height)
            .map(|i| {
                let bits = i.wrapping_mul(0xdef01535);
                let signal = |n: u32| ((bits >> n & 255) as f32 - 11.) / 170.;
                [
                    signal(0),
                    signal(8),
                    signal(16),
                    [0., 1e-5, 0.4, 1., 1., 0.75][(i % 6) as usize],
                ]
            })
            .collect();
        CpuColorFrame::working(WorkingRgbaF32Frame {
            width,
            height,
            sampling,
            alpha: ColorFrameAlpha::StraightCoverage,
            color_space: space,
            data,
        })
    };
    let (width, height) = (137, 131);
    let primary = make(width, height, sampling);
    let a = make(17, 11, ImageSampling::UNIT_SQUARE);
    let b = make(69, 66, sampling);
    let sky = make(7, 17, sampling);
    // The table order intentionally differs from role order.
    let bindings = [
        (5, &sky, [0.73, -0.07, 0.04, 0.05, 0.99, 0.]),
        (9, &a, [0.91, 0.05, 0.03, -0.05, 0.95, 0.1]),
        (3, &b, IDENTITY_AFFINE),
    ];
    let policy = AuxiliaryPolicy::new(AuxiliaryResolution::Authored);
    let inputs = bindings.map(|(slot, frame, transform)| AuxiliaryFloatInput {
        slot,
        raster: AuxiliaryFloatFrame {
            frame: crate::timeline_auxiliary_frame_view(frame),
            policy,
            transform,
        },
    });
    let device = &context.device;
    let queue = &context.queue;
    let mut ids = GpuColorFrameIdAllocator::new(1).unwrap();
    let mut table = GpuColorFrameResourceTable::new();
    let handles = bindings.map(|(_, frame, _)| {
        let plan = GpuColorFrameUploadPlan::from_cpu_color_frame(
            ids.allocate().unwrap(),
            frame,
            product_gpu_working_texture_format(),
            "caustics-fixture",
        )
        .unwrap();
        let resource = GpuColorFrameUploader::upload(device, queue, &plan);
        let handle = resource.handle().clone();
        table.insert(resource).unwrap();
        handle
    });
    let gpu_bindings: [_; 3] = std::array::from_fn(|i| {
        let (slot, frame, transform) = bindings[i];
        GpuSpatialAuxiliaryRaster {
            slot,
            frame: &handles[i],
            policy,
            transform,
            sampling: frame.rgba_f32().sampling,
        }
    });
    let compositor = GpuFrameCompositor::new(device).unwrap();
    let executor = MultiSourceGpu::default();
    let source = key_cleaner_upload(&context, &primary.rgba_f32().data, width, height);
    let output = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("caustics.raw"),
        size: source.size(),
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba32Float,
        usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let position = [51., 47., 80.];
    let target = [42., 58., 0.];
    let sources = [
        None,
        Some(SceneLightSource::Ambient),
        Some(SceneLightSource::Point {
            position,
            falloff: SceneLightFalloff::InverseSquareClamped { radius: 74. },
        }),
        Some(SceneLightSource::Parallel { position, target, falloff: SceneLightFalloff::None }),
        Some(SceneLightSource::Spot {
            position,
            target,
            cone_angle_degrees: 95.,
            cone_feather_percent: 41.,
            falloff: SceneLightFalloff::Smooth { radius: 60., distance: 120. },
        }),
    ];
    let sequence = sources.into_iter().map(|source| {
        let draws = if source.is_none() || source == Some(SceneLightSource::Ambient) {
            4
        } else {
            5
        };
        (
            Light::FirstSequence,
            Repeat::Mirror,
            0.8,
            0.2,
            1.5,
            draws,
            source,
        )
    });
    for (light_type, mode, depth, blur, smoothing, draws, scene_source) in [
        (Light::Point, Repeat::Once, 0.9, 1.23, 1.675, 5, None),
        (Light::Distant, Repeat::Tile, 0.43, 0., 5.25, 5, None),
        (Light::Overhead, Repeat::Mirror, 1., 0., 50., 5, None),
        (Light::Point, Repeat::Mirror, 0., 0., 1., 4, None),
    ]
    .into_iter()
    .chain(sequence)
    {
        let graph = caustics_pipeline(CausticsParameters {
            bottom_scale: -0.65,
            bottom_fit: Fit::Stretch,
            bottom_repeat: mode,
            sky_repeat: Repeat::Tile,
            sky_scale: 0.8,
            blur,
            water_depth: depth,
            wave_height: 0.75,
            sky_convergence: 3.25,
            light_position: [14.3, 22.7],
            smoothing,
            caustics_strength: 3.6,
            light_type,
            specular: 1.,
            highlight_sharpness: 45.3,
            ..Default::default()
        });
        let graph = if light_type == Light::FirstSequence {
            assert!(graph.requires_scene_lighting());
            let samples = scene_source.map(|source| SceneLightSample {
                source,
                color: [1.25, 0.8, 0.1],
                intensity_percent: 135.,
            });
            let lighting = std::sync::Arc::new(SceneLighting::freeze(samples.as_slice()).unwrap());
            let projection =
                SceneProjection::from_layer([0.83, 0.25, 14., -0.12, 1.24, -9.5], sampling)
                    .unwrap();
            graph.bind_scene_lighting(Some(&lighting), Some(projection))
        } else {
            graph
        };
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph)
            .unwrap()
            .with_image_sampling(sampling);
        let [EffectGpuStage::Spatial { pass, .. }] = pipeline.stages() else {
            panic!("expected one caustics stage");
        };
        assert_eq!(pass.external_slots().collect::<Vec<_>>(), [9, 3, 5]);
        assert!(matches!(
            gpu_spatial_chain_plan_with_auxiliary(&pipeline, width, height, &[9, 5]),
            Err(crate::GpuSpatialChainBlocker::MissingAuxiliaryInput { slot: 3 })
        ));
        let reference = EffectExecutionSession::default()
            .apply_compiled_rgba_f32_with_auxiliary(
                crate::timeline_auxiliary_frame_view(&primary),
                &graph,
                0,
                &inputs,
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        assert!(max_spatial_float_error(reference.pixels(), &primary.rgba_f32().data) > 0.1);
        assert!(reference.pixels().iter().any(|p| p[3] > 0.1));
        let mut encoder = device.create_command_encoder(&Default::default());
        let sources =
            resolve_sources(pass.multi_source_slots().unwrap(), &gpu_bindings, &table).unwrap();
        executor
            .record(MultiSourceJob {
                device,
                encoder: &mut encoder,
                pass,
                primary: &source,
                output: &output,
                sources: &sources,
            })
            .unwrap();
        queue.submit(Some(encoder.finish()));
        let raw = key_cleaner_readback(&context, &output, width, height);
        let mut encoder = device.create_command_encoder(&Default::default());
        let layers = [GpuCompositeSpatialLayer {
            layer: spatial_test_layer(&primary),
            spatial_plan: Some(&pipeline),
        }];
        let record = compositor
            .record_with_auxiliary_spatial_effect_chains(
                device,
                queue,
                &mut encoder,
                &mut ids,
                &mut table,
                None,
                GpuCompositeSpatialRequest {
                    width,
                    height,
                    working_color_space: space,
                    layers: &layers,
                },
                &[&gpu_bindings],
            )
            .unwrap();
        assert_eq!(record.diagnostics.spatial_effect_passes, draws);
        assert_eq!(record.diagnostics.spatial_scratch_textures_peak, 0);
        assert_eq!(record.diagnostics.cpu_fallback_composites, 0);
        let actual =
            readback_composite_output(&context, encoder, &mut table, &record.output, width, height);
        for (label, image) in [("raw", raw), ("composite", actual)] {
            assert!(image.iter().flatten().all(|v| v.is_finite()));
            let error = max_spatial_float_error(reference.pixels(), &image);
            eprintln!("Caustics {light_type:?} {mode:?} depth={depth} {label} max error {error:e}");
            assert!(error <= 1e-4);
        }
    }
}
