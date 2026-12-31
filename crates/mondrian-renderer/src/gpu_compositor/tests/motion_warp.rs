use super::*;
use crate::{
    motion_warp_gpu::MotionWarpGpu,
    spatial_driver::{
        gpu_spatial_chain_plan, GpuSpatialChainBlocker, GpuSpatialStagePlan,
        GPU_SPATIAL_SCRATCH_BUDGET_BYTES,
    },
};
use mondrian_core::ImageSampling;
use mondrian_effects::{
    apply_compiled_effect_graph_rgba_f32, compile_reference_render_graph,
    lower_effect_graph_to_gpu_pipeline, tracking::rolling::RollingMesh, EffectFloatFrameView,
    EffectFrameExtent, EffectGpuSpatialPass, EffectGpuStage, EffectGraphBuilderState,
    EffectRenderOp, EffectValueFormat, EffectWorkingPrecision, MotionWarpGrade,
};

fn fractional_field() -> MotionWarpGrade {
    let offsets = (0..65 * 65)
        .map(|index| {
            let y = (index / 65) as f32 / 64. - 0.5;
            let x = (index % 65) as f32 / 64. - 0.5;
            [y * (0.017 + x * 0.013), x * (0.011 + y * 0.014)]
        })
        .collect();
    MotionWarpGrade::rolling(RollingMesh { size: [65; 2], offsets }).unwrap()
}

#[tokio::test]
async fn spatial_chain_motion_warp_planar_tracker_matches_surface_and_mirror() {
    let mut curve = std::array::from_fn(|i| [(i % 3) as f64 * 0.5, (i / 3) as f64 * 0.5]);
    curve[0] = [-0.063, 0.107];
    curve[4] = [0.713, 0.341];
    curve[5] = [1.05, 0.683];
    curve[7] = [0.465, 1.116];
    let surface = MotionWarpGrade::surface(curve).unwrap();
    let mirror = MotionWarpGrade::surface(curve.map(|[x, y]| [1. - x, y])).unwrap();
    assert_eq!(surface.gpu_payload_bytes(), 120);
    check_maps([("surface", 4097, 35, surface), ("mirror", 103, 59, mirror)]).await;
}

#[tokio::test]
async fn spatial_chain_motion_warp_rolling_shutter_repair_matches_fractional_field() {
    let field = fractional_field();
    assert_eq!(field.gpu_payload_bytes(), 33_848);
    check_maps([("field", 4097, 35, field)]).await;
}

#[tokio::test]
async fn spatial_chain_motion_warp_auto_reframe_matches_crop_and_fractional_edge() {
    let crop = MotionWarpGrade::reframe([0.012, 0.106, 0.837, 0.905], [0.063, 0.08, 0.907, 0.977])
        .unwrap();
    assert_eq!(crop.gpu_payload_bytes(), 56);
    check_maps([
        ("crop", 4097, 35, crop),
        // Subpixel crop translated close to a fractional source edge.
        (
            "crop-edge",
            4097,
            35,
            MotionWarpGrade::reframe(
                [0.000125, 0.081875, 0.989125, 0.905],
                [0.024375, 0.032, 0.9899375, 0.998875],
            )
            .unwrap(),
        ),
    ])
    .await;
}

#[tokio::test]
async fn spatial_chain_motion_warp_spherical_stabilizer_wraps_the_seam_and_poles() {
    use mondrian_effects::motion_warp::SphericalCrop;
    let turn = |yaw: f64, pitch: f64, crop| {
        let (s, c) = yaw.sin_cos();
        let (t, r) = pitch.sin_cos();
        MotionWarpGrade::sphere([[c, s * t, s * r], [0., r, -t], [-s, c * t, c * r]], crop).unwrap()
    };
    check_maps([
        (
            "sphere-wrap",
            4097,
            35,
            turn(0.171, 0., SphericalCrop::None),
        ),
        (
            "sphere-pole",
            411,
            211,
            turn(-1.42, std::f64::consts::FRAC_PI_2, SphericalCrop::None),
        ),
        (
            "sphere-auto",
            319,
            167,
            turn(2.85, 0.23, SphericalCrop::Automatic),
        ),
        (
            "sphere-fixed",
            91,
            151,
            turn(0.03, -0.57, SphericalCrop::Fixed),
        ),
    ])
    .await;
}

async fn check_maps(cases: impl IntoIterator<Item = (&'static str, u32, u32, MotionWarpGrade)>) {
    let gpu = crate::GpuContext::new_without_float32_filterable_for_test()
        .await
        .expect("hardware adapter for motion resampling");
    assert!(matches!(
        gpu.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    let executor = MotionWarpGpu::new(&gpu.device);
    let sampling = ImageSampling::UNIT_SQUARE;
    let space = WorkingColorSpace::LinearRec709;
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    for (label, width, height, g) in cases {
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(EffectRenderOp::MotionWarp { grade: std::sync::Arc::new(g) });
        let graph = compile_reference_render_graph(builder.finish()).unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let [EffectGpuStage::Spatial {
            pass: EffectGpuSpatialPass::MotionWarp { grade }, ..
        }] = pipeline.stages()
        else {
            panic!("one motion pass expected")
        };
        let plan = gpu_spatial_chain_plan(&pipeline, 4096, 2160).unwrap();
        assert_eq!(plan.spatial_passes, 1);
        assert_eq!(plan.scratch_texture_request(), 0);
        assert_eq!(plan.scratch_bytes, grade.gpu_payload_bytes());
        assert_eq!(plan.scratch_texture_demand(), Some(0));
        assert!(matches!(
            plan.stages.as_slice(),
            [GpuSpatialStagePlan::Spatial {
                scratch_textures: 0,
                draw_passes: 1,
                draw_pixels: 8_847_360,
                horizontal_halo: u32::MAX,
                vertical_halo: u32::MAX,
                ..
            }]
        ));
        // A pair of 4096² RGBA32F textures consumes the entire budget.
        // Even the smallest control and vertex payload must be charged.
        let extra = grade.gpu_payload_bytes();
        assert!(matches!(
            gpu_spatial_chain_plan(&pipeline, 4096, 4096),
            Err(GpuSpatialChainBlocker::ScratchBudgetExceeded { required_bytes, budget_bytes })
                if budget_bytes == GPU_SPATIAL_SCRATCH_BUDGET_BYTES
                    && required_bytes == 536_870_912 + extra
        ));
        let extent = EffectFrameExtent::new(width, height);
        let pixels = (0..width * height)
            .map(|i| {
                let x = (i % width) as f32;
                let y = (i / width) as f32;
                let a = [0., 0., 1e-7, 0.33, 1.][(i % 5) as usize];
                [
                    (x * 0.57).sin() * 2.,
                    (y * 0.39).cos() * 1.75,
                    (x * 0.17 + y * 0.66).sin(),
                    a,
                ]
            })
            .collect::<Vec<_>>();
        let cpu = apply_compiled_effect_graph_rgba_f32(
            EffectFloatFrameView::new(extent, format, sampling, &pixels),
            &graph,
            0,
        )
        .unwrap();
        assert!(cpu.pixels().iter().any(|p| p[3] > 0.5));
        assert!(max_spatial_float_error(cpu.pixels(), &pixels) > 0.1);
        let source = key_cleaner_upload(&gpu, &pixels, width, height);
        let destination = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("mondrian.motion-warp.readback"),
            size: source.size(),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba32Float,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let mut encoder =
            gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        executor
            .record(&gpu.device, &mut encoder, &source, &destination, grade)
            .unwrap();
        gpu.queue.submit(Some(encoder.finish()));
        let raw = key_cleaner_readback(&gpu, &destination, width, height);
        let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
            width,
            height,
            sampling,
            alpha: ColorFrameAlpha::StraightCoverage,
            color_space: space,
            data: pixels,
        });
        let (image, diag) = readback_spatial_test_composite_with_diagnostics(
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
        assert_eq!(diag.spatial_scratch_bytes_peak, extra);
        assert_eq!(diag.cpu_fallback_composites, 0);
        let composed = cpu
            .pixels()
            .iter()
            .map(|&p| mondrian_effects::blend_rgba_f32_pixel([0.; 4], p, 1., BlendMode::Normal))
            .collect::<Vec<_>>();
        for (phase, expected, actual) in [
            ("raw", cpu.pixels(), raw),
            ("composite", composed.as_slice(), image),
        ] {
            assert_eq!(expected.len(), actual.len());
            assert!(expected.iter().chain(actual.iter()).flatten().all(|x| x.is_finite()));
            let error = max_spatial_float_error(expected, &actual);
            eprintln!("Motion {label} {phase} max error {error:e}");
            if error > 1e-4 {
                let index = expected
                    .iter()
                    .zip(&actual)
                    .position(|(a, b)| (0..4).any(|i| (a[i] - b[i]).abs() > 1e-4))
                    .unwrap();
                panic!(
                    "{label} {phase} texel {index}: CPU {:?}, GPU {:?}",
                    expected[index], actual[index]
                );
            }
        }
    }
}
