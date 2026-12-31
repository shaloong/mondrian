use super::*;
use crate::{point_trails_gpu::PointTrailsGpu, spatial_driver::gpu_spatial_chain_plan};
use mondrian_core::{ImageSampling, Rational, SampleAspectRatio, TimelineTime};
use mondrian_effects::{
    apply_compiled_effect_graph_rgba_f32, compile_reference_render_graph,
    lower_effect_graph_to_gpu_pipeline,
    point_trails::PointTrailsGrade,
    tracking::{
        trajectories::{PointSample, PointSeeds, PointTracks, TrackRequest},
        PointLoss, PointMatch, PointTrackingSettings,
    },
    EffectFloatFrameView, EffectFrameExtent, EffectGpuSpatialPass, EffectGpuStage,
    EffectGraphBuilderState, EffectRenderOp, EffectValueFormat, EffectWorkingPrecision,
};

fn measurements() -> PointTracks {
    let request = TrackRequest {
        reference: 0,
        seeds: PointSeeds::Automatic(4),
        matching: PointTrackingSettings::default(),
    };
    let samples = (0..26)
        .map(|i| {
            let t = i as f32 / 25.;
            let measured = |position| PointMatch::Tracked {
                position,
                confidence: 1.,
                round_trip_error_px: 0.,
            };
            PointSample {
                time: TimelineTime::new(i, 25).unwrap(),
                observations: vec![
                    measured([t, 0.19 + t * 0.61]),
                    if i < 25 {
                        measured([0.38, t])
                    } else {
                        PointMatch::Lost(PointLoss::Occluded)
                    },
                    measured([1. - t, 0.73 - t * 0.46]),
                    measured([0.683, 0.813]),
                ]
                .into_boxed_slice(),
            }
        })
        .collect::<Vec<_>>();
    serde_json::from_value(
        serde_json::json!({"request":request, "raster":[256,192], "samples":samples}),
    )
    .unwrap()
}

#[tokio::test]
async fn spatial_chain_point_trails_match_raw_and_composited_tracks() {
    let tracks = measurements();
    let proxy = ImageSampling::new(
        SampleAspectRatio::new(4, 3).unwrap(),
        [Rational::new(1, 2), Rational::new(2, 3)],
    )
    .unwrap();
    // Include non-integral sampling, a half-frame immediately before a
    // loss, a clamped edge marker and a long antialiased diagonal.
    let cases = [
        (128, 96, ImageSampling::UNIT_SQUARE, 48, 0),
        (97, 63, proxy, 49, 4),
        (4097, 37, proxy, 50, 0),
    ]
    .map(|(w, h, s, t, r)| {
        let grade = PointTrailsGrade::new(&tracks, TimelineTime::new(t, 50).unwrap(), r)
            .unwrap()
            .unwrap();
        (w, h, s, t == 48, grade)
    });
    compare_tracks(cases).await;
}

#[tokio::test]
async fn spatial_chain_camera_tracker_matches_calibrated_markers_and_targets() {
    use mondrian_core::{Resolution, ResolvedPictureGeometry};
    use mondrian_effects::tracking::{
        camera::{CameraAnalysis, CameraMethod, CameraRequest, ShotType},
        PointTrackingFrame, TrackingError,
    };
    let picture = ResolvedPictureGeometry::resolve(
        Resolution { width: 160, height: 96 },
        Default::default(),
        None,
        None,
    )
    .unwrap();
    let request = CameraRequest {
        shot_type: ShotType::Slow,
        horizontal_fov: 70.,
        method: CameraMethod::Rotation,
        detailed: true,
        auto_delete: false,
    };
    let mut rgba = Vec::new();
    for i in 0..160 * 96u32 {
        let n = i.wrapping_mul(0x9e3779b9);
        let n = (n ^ (n >> 16)).wrapping_mul(0x7feb_352d);
        let n = (n ^ (n >> 15)).wrapping_mul(0x846c_a68b);
        let p = (n ^ (n >> 16)) as u8;
        rgba.extend([p, p, p, 255]);
    }
    let camera = CameraAnalysis::analyze::<TrackingError>(
        request,
        picture,
        &[TimelineTime::ZERO, TimelineTime::new(1, 24).unwrap()],
        |_| PointTrackingFrame::from_rgba8(160, 96, &rgba),
        || false,
        |_, _| {},
    )
    .unwrap();
    assert!(camera.markers(1).unwrap().len() > 32);
    let proxy = ImageSampling::new(
        SampleAspectRatio::new(4, 3).unwrap(),
        [Rational::new(1, 2), Rational::new(2, 3)],
    )
    .unwrap();
    let cases = [
        (160, 96, ImageSampling::UNIT_SQUARE, true, [100., 100.]),
        (127, 93, proxy, false, [67.5, 182.5]),
        (4097, 37, proxy, false, [0., 135.]),
    ]
    .map(|(w, h, s, transparent, sizes)| {
        let grade = PointTrailsGrade::camera(&camera, 1, !transparent, sizes).unwrap().unwrap();
        (w, h, s, transparent, grade)
    });
    compare_tracks(cases).await;
}

async fn compare_tracks(
    cases: impl IntoIterator<Item = (u32, u32, ImageSampling, bool, PointTrailsGrade)>,
) {
    let gpu = crate::GpuContext::new_without_float32_filterable_for_test()
        .await
        .expect("hardware adapter for point trails");
    assert!(matches!(
        gpu.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    let executor = PointTrailsGpu::new(&gpu.device);
    let space = WorkingColorSpace::LinearRec709;
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    for (width, height, sampling, transparent, grade) in cases {
        let extent = EffectFrameExtent::new(width, height);
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(EffectRenderOp::PointTrails { grade: std::sync::Arc::new(grade) });
        let graph = compile_reference_render_graph(builder.finish()).unwrap();
        let lowered = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        assert!(lowered.requires_image_sampling());
        let pipeline = lowered.with_image_sampling(sampling);
        let [EffectGpuStage::Spatial { pass, .. }] = pipeline.stages() else {
            panic!("single spatial stage expected")
        };
        let EffectGpuSpatialPass::PointTrails { grade, sampling: Some(actual_sampling) } = pass
        else {
            panic!("bound point trails expected")
        };
        assert_eq!(*actual_sampling, sampling);
        let dci = EffectFrameExtent::new(4096, 2160);
        let budget = crate::point_trails_gpu::plan(pass, dci).unwrap();
        assert_eq!(budget.draws, 1);
        assert_eq!(
            budget.scratch_bytes,
            grade.scratch_bytes(dci).unwrap() as u64 + 32
        );
        assert!(budget.scratch_bytes <= 1_117_952);
        assert!(budget.fits(&gpu.device.limits()));
        for (w, h) in [(width, height), (4096, 2160)] {
            let plan = gpu_spatial_chain_plan(&pipeline, w, h).unwrap();
            assert_eq!(plan.spatial_passes, 1);
            assert_eq!(plan.scratch_texture_request(), 0);
        }
        let pixels = (0..width * height)
            .map(|i| {
                if transparent {
                    [0.; 4]
                } else {
                    [
                        1.75,
                        -0.125,
                        0.25,
                        [0., 1e-7, 0.11, 0.4, 1.][(i % 5) as usize],
                    ]
                }
            })
            .collect::<Vec<_>>();
        let expected = apply_compiled_effect_graph_rgba_f32(
            EffectFloatFrameView::new(extent, format, sampling, &pixels),
            &graph,
            0,
        )
        .unwrap();
        assert!(expected.pixels().iter().zip(&pixels).any(|(out, src)| out[3] > src[3] + 0.5));
        assert!(expected
            .pixels()
            .iter()
            .zip(&pixels)
            .any(|(out, src)| out == src && src[3] == 0.));
        let input = key_cleaner_upload(&gpu, &pixels, width, height);
        let output = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("mondrian.point-trails.readback"),
            size: input.size(),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba32Float,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let mut encoder =
            gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        executor.record(&gpu.device, &mut encoder, &input, &output, pass).unwrap();
        gpu.queue.submit(Some(encoder.finish()));
        let raw = key_cleaner_readback(&gpu, &output, width, height);
        let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
            width,
            height,
            sampling,
            alpha: ColorFrameAlpha::StraightCoverage,
            color_space: space,
            data: pixels,
        });
        let (actual, diag) = readback_spatial_test_composite_with_diagnostics(
            &gpu,
            &[GpuCompositeSpatialLayer {
                layer: spatial_test_layer(&frame),
                spatial_plan: Some(&pipeline),
            }],
            width,
            height,
            space,
        );
        assert_eq!(diag.spatial_effect_passes, 1);
        assert_eq!(diag.spatial_scratch_textures_peak, 0);
        assert_eq!(diag.cpu_fallback_composites, 0);
        let composed = expected
            .pixels()
            .iter()
            .map(|&p| mondrian_effects::blend_rgba_f32_pixel([0.; 4], p, 1., BlendMode::Normal))
            .collect::<Vec<_>>();
        for (name, cpu, device) in [
            ("raw", expected.pixels(), raw),
            ("composite", composed.as_slice(), actual),
        ] {
            assert_eq!(cpu.len(), device.len());
            assert!(cpu.iter().chain(device.iter()).flatten().all(|x| x.is_finite()));
            let error = max_spatial_float_error(cpu, &device);
            eprintln!("Point trails {width}x{height} {name} max error {error:e}");
            assert!(error <= 1e-4);
        }
    }
}
