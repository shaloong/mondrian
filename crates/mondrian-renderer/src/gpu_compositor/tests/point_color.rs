//! Full graph and compositor parity for working-space color grades.
use super::*;
use mondrian_effects::{
    apply_compiled_effect_graph_rgba_f32, compile_reference_render_graph,
    lower_effect_graph_to_gpu_plan, EffectColorDomain, EffectFloatFrameView, EffectFrameExtent,
    EffectGraphBuilderState, EffectRenderOp, EffectValueFormat, EffectWorkingPrecision,
    GamutMappingDynamicRange, GamutMappingGamma, GamutMappingGrade, GamutMappingMethod,
    GamutMappingParameters, GamutMappingToneMapping,
};

const SPACES: [WorkingColorSpace; 4] = [
    WorkingColorSpace::LinearRec709,
    WorkingColorSpace::LinearRec2020,
    WorkingColorSpace::LinearP3D65,
    WorkingColorSpace::AcesCg,
];

fn compare_grade(
    context: &PointParityContext,
    space: WorkingColorSpace,
    op: EffectRenderOp,
) -> f32 {
    let mut data = color_space_transform_test_pixels(12, 8);
    data.extend([
        [0.0; 4],
        [0.0, 0.0, 0.0, 1.0],
        [0.18, 0.18, 0.18, 0.5],
        [0.002, 0.001, 0.0, 0.75],
        [-0.2, -0.3, -0.1, 1.0],
        [1.6, 0.7, -0.1, 0.25],
        [0.0, 0.95, 0.1, 0.5],
        [0.6, 0.0, 1.2, 1.0],
        [0.01, 0.7, 0.9, 1.0],
        [1.0, 1.0, 1.0, 1.0],
        [2.5, 1.5, 0.5, 0.8],
        [0.7, 0.2, 0.04, 1.0],
        // Opposite hues, wrap-around and barely chromatic inputs.
        [1.0, 0.0, 0.0, 1.0],
        [0.0, 1.0, 1.0, 1.0],
        [0.0, 1.0, 0.0, 1.0],
        [1.0, 0.0, 1.0, 1.0],
        [0.0, 0.0, 1.0, 1.0],
        [1.0, 1.0, 0.0, 1.0],
        [1.0, 0.0, 0.1, 0.5],
        [1.0, 0.1, 0.0, 0.5],
        [0.25, 0.25000024, 0.25, 1.0],
        [0.25, 0.25, 0.25000024, 1.0],
        [0.875, 0.75, 0.875, 1.0],
        [0.25, 0.5, 0.75, 1.0],
    ]);
    let (width, height) = (12, 10);
    let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
    let alpha = mondrian_core::ColorFrameAlpha::StraightCoverage;
    let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
        sampling,
        alpha,
        width,
        height,
        color_space: space,
        data,
    });
    let mut builder = EffectGraphBuilderState::new();
    builder.append_unary(op.clone());
    let graph = compile_reference_render_graph(builder.finish()).expect("valid point graph");
    let plan = lower_effect_graph_to_gpu_plan(&graph).expect("GPU point plan");
    assert_eq!(plan.operations().len(), 1);
    let input = &frame.rgba_f32().data;
    let expected = apply_compiled_effect_graph_rgba_f32(
        EffectFloatFrameView::new(
            EffectFrameExtent::new(width, height),
            EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                alpha,
            ),
            sampling,
            input,
        ),
        &graph,
        0,
    )
    .expect("CPU float reference");
    let layer = GpuCompositeLayer {
        source: GpuCompositeLayerSource::CpuFrame(&frame),
        opacity: 1.0,
        blend_policy: mondrian_effects::EffectPassBlendPolicy::Blend(BlendMode::Normal),
        transform: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
        effect_plan: Some(&plan),
        frame_seed: 0,
    };
    let (actual, diagnostics) =
        readback_test_composite_with_diagnostics(context, &[layer], width, height, space);
    assert_eq!(diagnostics.execution.fused_point_operations, 1);
    assert_eq!(diagnostics.cpu_fallback_composites, 0);
    assert_eq!(expected.pixels().len(), input.len());
    assert_eq!(actual.len(), input.len());
    let mut peak = 0.0_f32;
    let mut change = 0.0_f32;
    for (i, (cpu, gpu)) in expected.pixels().iter().zip(&actual).enumerate() {
        // The readback includes source-over. In particular a feathered edge
        // can store straight color at zero coverage before composition.
        let cpu = mondrian_effects::blend_rgba_f32_pixel([0.; 4], *cpu, 1., BlendMode::Normal);
        for c in 0..4 {
            let error = (gpu[c] - cpu[c]).abs();
            let tolerance = if c == 3 { 1e-6 } else { 1e-4 };
            assert!(
                error <= tolerance,
                "{op:?} in {space:?} pixel {i} channel {c}: {:?} -> CPU {cpu:?}, GPU {gpu:?}",
                input[i]
            );
            peak = peak.max(error);
            change = change.max((cpu[c] - input[i][c]).abs());
        }
    }
    assert!(change > 1e-3, "inert fixture for {op:?}");
    peak
}

#[tokio::test]
async fn gpu_white_balance_matches_the_prepared_correction_in_every_working_space() {
    let gpu = crate::GpuContext::new().await.expect("GPU required for white balance parity");
    let context = PointParityContext::new(gpu);
    let mut peak = 0.0_f32;
    for space in SPACES {
        for (kelvin, tint, strength, sample) in [
            (1000., -150., 100., [1.; 3]),
            (20000., 150., 100., [1.; 3]),
            (6500., 0., 100., [0.25, 0.45, 0.31]),
            (4300., -13., 37.5, [0.8, 1., 0.52]),
            (9800., 72., 81., [2., 1.7, 1.3]),
        ] {
            let grade = mondrian_effects::WhiteBalanceWorkbookGrade::new(
                kelvin, tint, strength, sample, space,
            )
            .unwrap();
            peak = peak.max(compare_grade(
                &context,
                space,
                EffectRenderOp::WhiteBalanceWorkbook { grade },
            ));
        }
        let grade = mondrian_effects::WhiteBalanceGrade::new(0.4, -0.2, space).unwrap();
        peak = peak.max(compare_grade(
            &context,
            space,
            EffectRenderOp::WhiteBalance { grade },
        ));
    }
    eprintln!("White balance peak absolute RGBA error: {peak:e}");
}

#[tokio::test]
async fn gpu_crop_feather_matches_the_cpu_kernel() {
    let gpu = crate::GpuContext::new().await.expect("GPU required for crop parity");
    let context = PointParityContext::new(gpu);
    let mut peak = 0.0_f32;
    for (insets, feather) in [
        ([0.; 4], 3.),
        ([0.125, 0.17, 0.21, 0.24], 2.25),
        ([0.13, 0., 0.01, 0.08], 100.),
        ([0.8, 0., 0.4, 0.], 1.),
    ] {
        let [left, top, right, bottom] = insets;
        let grade =
            mondrian_effects::CropGrade::new(left, top, right, bottom, false, feather).unwrap();
        peak = peak.max(compare_grade(
            &context,
            WorkingColorSpace::LinearRec709,
            EffectRenderOp::CropControlled { grade },
        ));
    }
    eprintln!("Crop feather peak absolute RGBA error: {peak:e}");
}

#[tokio::test]
async fn gpu_controlled_vignette_matches_the_cpu_kernel() {
    use mondrian_effects::VignetteGrade;

    let gpu = crate::GpuContext::new().await.expect("GPU required for vignette parity");
    let context = PointParityContext::new(gpu);
    let mut peak = 0.0_f32;
    for (amount, angle, x, y, pin) in [
        (100., 45., 128., 128., 0.),
        (100., 45., 128., 128., 100.),
        (160., 73., 173., 65., 61.),
        (-200., 50., 0., 256., 100.),
        (1000., 120., 256., 0., 50.),
        (-1000., 120., 256., 0., 0.),
    ] {
        let grade = VignetteGrade::new(amount, angle, x, y, pin)
            .unwrap()
            .for_frame(1920, 1080)
            .unwrap();
        peak = peak.max(compare_grade(
            &context,
            WorkingColorSpace::LinearRec709,
            EffectRenderOp::VignetteControlled { grade },
        ));
    }
    eprintln!("Controlled vignette peak absolute RGBA error: {peak:e}");
}

#[tokio::test]
async fn gpu_color_compressor_matches_the_cpu_kernel() {
    use mondrian_effects::{ColorCompressorGrade, ColorCompressorParameters};

    let gpu = crate::GpuContext::new().await.expect("GPU required for fused point parity");
    let context = PointParityContext::new(gpu);
    let mut peak = 0.0_f32;
    for (rgb, axes) in [
        ([1.0, 0.0, 0.0], [0.5, 0.0, 0.0]),
        ([0.0, 1.0, 1.0], [0.5, 0.0, 0.0]),
        ([1.0, 0.0, 0.1], [0.75, 0.0, 0.0]),
        ([1.0, 0.1, 0.0], [0.75, 0.0, 0.0]),
        ([0.25; 3], [0.0, 1.0, 0.0]),
        ([0.6; 3], [0.0, 1.0, 1.0]),
        ([0.6; 3], [0.9, 0.3, 0.7]),
        ([0.3, 0.9, 0.1], [0.0, 0.9, 0.0]),
        ([0.1, 0.2, 0.8], [0.0, 0.0, 0.6]),
        ([0.2, 0.4, 0.9], [1.0; 3]),
        ([0.7, 0.5, 0.1], [0.25, 0.5, 0.75]),
    ] {
        let grade = ColorCompressorGrade::new(ColorCompressorParameters {
            target_red: rgb[0],
            target_green: rgb[1],
            target_blue: rgb[2],
            hue_compression: axes[0],
            saturation_compression: axes[1],
            luminance_compression: axes[2],
        })
        .expect("valid color grade");
        peak = peak.max(compare_grade(
            &context,
            WorkingColorSpace::LinearRec709,
            EffectRenderOp::ColorCompressor { grade },
        ));
    }
    eprintln!("Color compressor peak absolute RGBA error: {peak:e}");
}

#[tokio::test]
async fn gpu_gamut_mapping_matches_the_cpu_kernel() {
    let gpu = crate::GpuContext::new().await.expect("GPU required for fused point parity");
    assert!(matches!(
        gpu.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    let context = PointParityContext::new(gpu);
    let space = WorkingColorSpace::LinearRec709;
    let grade =
        GamutMappingGrade::new(GamutMappingParameters::default(), space).expect("default grade");
    let mut peak = compare_grade(&context, space, EffectRenderOp::GamutMapping { grade });
    // Cycle independently of the four working spaces. Exercise cancellation
    // and a masked single flag as well as both active directions.
    let ootf = [
        (1.0, 1.0, 0.0),
        (1.0, 0.0, 1.0),
        (1.0, 1.0, 1.0),
        (0.0, 1.0, 0.0),
        (1.0, 0.0, 0.0),
    ];
    for tone in GamutMappingToneMapping::ALL {
        for gamut in GamutMappingMethod::ALL {
            let i = usize::from(tone.as_u8()) * GamutMappingMethod::ALL.len()
                + usize::from(gamut.as_u8());
            let (advanced, apply_forward_ootf, apply_inverse_ootf) = ootf[i % ootf.len()];
            let space = SPACES[i % SPACES.len()];
            let expand =
                tone == GamutMappingToneMapping::Simple && gamut != GamutMappingMethod::None;
            let params = GamutMappingParameters {
                // Preserve every SDR combination from the original parity matrix.
                gamma: GamutMappingGamma::ALL[i % 7],
                tone_mapping_method: tone,
                gamut_mapping_method: gamut,
                dynamic_range: if expand {
                    GamutMappingDynamicRange::Expand
                } else {
                    GamutMappingDynamicRange::Compress
                },
                max_input_luminance: if expand && gamut == GamutMappingMethod::Clip {
                    100.0
                } else {
                    800.0
                },
                max_output_luminance: 200.0,
                average_input_luminance: 6.0,
                saturation_knee: 0.3,
                saturation_max: 0.65,
                saturation_rolloff_start: 80.0,
                saturation_rolloff_limit: [165.0, 80.0, 65.0][usize::from(gamut.as_u8())],
                advanced,
                apply_forward_ootf,
                apply_inverse_ootf,
            };
            let grade = GamutMappingGrade::new(params, space).expect("valid grade");
            peak = peak.max(compare_grade(
                &context,
                space,
                EffectRenderOp::GamutMapping { grade },
            ));
        }
    }
    // Exercise every appended transfer in each working space with both
    // luminance and per-channel paths, without recompiling the pipeline.
    for gamma in GamutMappingGamma::ALL.into_iter().skip(7) {
        for (i, space) in SPACES.into_iter().enumerate() {
            let params = GamutMappingParameters {
                gamma,
                tone_mapping_method: [
                    GamutMappingToneMapping::Clip,
                    GamutMappingToneMapping::LuminanceMapping,
                    GamutMappingToneMapping::Simple,
                    GamutMappingToneMapping::SaturationPreserving,
                ][i],
                gamut_mapping_method: GamutMappingMethod::ALL[i % 3],
                max_input_luminance: if gamma == GamutMappingGamma::St2084 {
                    10000.
                } else {
                    1000.
                },
                max_output_luminance: 200.,
                advanced: 1.,
                apply_forward_ootf: f32::from(i == 1),
                apply_inverse_ootf: f32::from(i == 2),
                ..Default::default()
            };
            let grade = GamutMappingGrade::new(params, space).unwrap();
            peak = peak.max(compare_grade(
                &context,
                space,
                EffectRenderOp::GamutMapping { grade },
            ));
        }
    }
    eprintln!("Gamut mapping peak absolute RGBA error: {peak:e}");
}
