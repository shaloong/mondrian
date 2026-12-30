use super::*;
use crate::{
    card_dance_gpu::CardDanceGpu,
    multi_source_gpu::{MultiSourceJob, SourceRaster},
};
use mondrian_core::ImageSampling;
use mondrian_effects::{
    card_dance::{
        card_dance_frame_f32, CardDanceGrade, CardDanceParameters, CardDanceSource, CardDriver,
        CardLight, CardOrder, CardProjection,
    },
    EffectFrameExtent, EffectGpuSpatialPass, IDENTITY_AFFINE,
};
use std::sync::Arc;

fn physical_device() -> Arc<crate::GpuContext> {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("physical GPU for card projection");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    context
}

fn compare(expected: &[[f32; 4]], actual: &[[f32; 4]]) {
    assert_eq!(expected.len(), actual.len());
    for (index, (cpu, gpu)) in expected.iter().zip(actual).enumerate() {
        assert!(
            (0..4).all(|i| (cpu[i] - gpu[i]).abs() <= 1e-4),
            "card pixel {index}, {cpu:?} vs {gpu:?}"
        );
    }
    eprintln!(
        "Card Dance max error {:e}",
        max_spatial_float_error(expected, actual)
    );
}

#[test]
fn spatial_chain_card_dance_orders_three_roles_with_independent_grids_and_retimes() {
    use mondrian_core::{
        AssetId, PropertyValue, Rational, SampleAspectRatio, TimelineTime, VisualSourceReference,
        VisualSourceRetime, WorkingRgbaF32Frame,
    };
    use mondrian_effects::{
        compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
        AuxiliaryFloatFrame, AuxiliaryFloatInput, EffectExecutionSession, EffectProcessorControl,
        EffectType,
    };
    let context = physical_device();
    let working_color_space = WorkingColorSpace::LinearRec709;
    let source_sampling = ImageSampling::new(
        SampleAspectRatio::new(4, 3).unwrap(),
        [Rational::new(1, 2); 2],
    )
    .unwrap();
    let frame = |width, height, sampling: ImageSampling, hue: usize| {
        let data = (0..width * height)
            .map(|index| {
                let mut pixel = [0.1, -0.2, 0.35, (index % 5) as f32 * 0.25];
                pixel[hue] = 0.3 + index as f32 * 0.11;
                pixel
            })
            .collect();
        CpuColorFrame::working(WorkingRgbaF32Frame {
            width,
            height,
            sampling,
            alpha: ColorFrameAlpha::StraightCoverage,
            color_space: working_color_space,
            data,
        })
    };
    let primary = frame(19, 11, source_sampling, 2);
    let a = frame(5, 3, ImageSampling::UNIT_SQUARE, 0);
    let b = frame(3, 7, source_sampling, 1);
    let transform = [0.85, 0.1, -0.05, -0.1, 0.95, 0.15];
    let policy = AuxiliaryPolicy::new(AuxiliaryResolution::Authored);
    let back = frame(7, 9, ImageSampling::UNIT_SQUARE, 1);
    let bindings = [
        (1, &a, IDENTITY_AFFINE),
        (2, &b, transform),
        (0, &back, [1., 0., 0.05, 0., 0.8, 0.12]),
    ];
    let inputs = bindings.map(|(slot, frame, transform)| AuxiliaryFloatInput {
        slot,
        raster: AuxiliaryFloatFrame {
            frame: crate::timeline_auxiliary_frame_view(frame),
            policy,
            transform,
        },
    });

    let kind = EffectType::CardDance;
    let mut node = instantiate_effect_node(kind.clone()).unwrap();
    let mut set = |key: &str, value| {
        node.set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
            .unwrap()
    };
    for role in CardDanceSource::ALL {
        set(
            role.key(),
            PropertyValue::VisualSource(VisualSourceReference::Asset {
                asset_id: AssetId::new(),
                retime: VisualSourceRetime {
                    time_offset: TimelineTime::new(role as i64 - 1, 12).unwrap(),
                    ..Default::default()
                },
            }),
        );
    }
    set("columns", PropertyValue::Int(4));
    set("rows", PropertyValue::Int(3));
    set(
        "rotation_y_driver",
        PropertyValue::Enum("gradient_1_red".into()),
    );
    set("rotation_y_multiplier", PropertyValue::Float(175.));
    set(
        "position_z_driver",
        PropertyValue::Enum("gradient_2_green".into()),
    );
    set("position_z_multiplier", PropertyValue::Float(-0.75));
    let graph =
        compile_clip_effect_graph(&[node], &[], TimelineTime::ONE, working_color_space).unwrap();
    assert_eq!(graph.auxiliary_inputs().len(), 3);
    let pipeline = lower_effect_graph_to_gpu_pipeline(&graph)
        .unwrap()
        .with_image_sampling(source_sampling);
    let reference = EffectExecutionSession::default()
        .apply_compiled_rgba_f32_with_auxiliary(
            crate::timeline_auxiliary_frame_view(&primary),
            &graph,
            0,
            &inputs,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
    assert_eq!(reference.extent(), EffectFrameExtent::new(19, 11));
    assert_eq!(reference.sampling(), source_sampling);
    assert!(reference
        .pixels()
        .iter()
        .zip(crate::timeline_auxiliary_frame_view(&primary).pixels())
        .any(|(a, b)| (a[1] - b[1]).abs() > 0.1));
    let mut ids = GpuColorFrameIdAllocator::new(1).unwrap();
    let mut table = GpuColorFrameResourceTable::new();
    let handles = bindings.map(|(_, frame, _)| {
        let upload = GpuColorFrameUploadPlan::from_cpu_color_frame(
            ids.allocate().unwrap(),
            frame,
            product_gpu_working_texture_format(),
            "card-dance-fixture",
        )
        .unwrap();
        let resource = GpuColorFrameUploader::upload(&context.device, &context.queue, &upload);
        let handle = resource.handle().clone();
        table.insert(resource).unwrap();
        handle
    });
    let gpu_bindings: [_; 3] = std::array::from_fn(|index| {
        let (slot, frame, transform) = bindings[index];
        GpuSpatialAuxiliaryRaster {
            slot,
            frame: &handles[index],
            policy,
            transform,
            sampling: frame.rgba_f32().sampling,
        }
    });
    let layers = [GpuCompositeSpatialLayer {
        layer: spatial_test_layer(&primary),
        spatial_plan: Some(&pipeline),
    }];
    let request = || GpuCompositeSpatialRequest {
        width: 19,
        height: 11,
        working_color_space,
        layers: &layers,
    };
    let mut encoder = context.device.create_command_encoder(&Default::default());
    let compositor = GpuFrameCompositor::new(&context.device).unwrap();
    assert!(matches!(
        gpu_spatial_chain_plan_with_auxiliary(&pipeline, 19, 11, &[0, 1]),
        Err(crate::GpuSpatialChainBlocker::MissingAuxiliaryInput { slot: 2 })
    ));
    let record = compositor
        .record_with_auxiliary_spatial_effect_chains(
            &context.device,
            &context.queue,
            &mut encoder,
            &mut ids,
            &mut table,
            None,
            request(),
            &[&gpu_bindings],
        )
        .unwrap();
    assert_eq!(record.diagnostics.spatial_effect_passes, 2);
    assert_eq!(record.diagnostics.spatial_scratch_textures_peak, 0);
    assert_eq!(record.diagnostics.cpu_fallback_composites, 0);
    let actual = readback_composite_output(&context, encoder, &mut table, &record.output, 19, 11);
    compare(reference.pixels(), &actual);
}

fn stage(p: CardDanceParameters) -> EffectGpuSpatialPass {
    EffectGpuSpatialPass::CardDance {
        grade: Arc::new(CardDanceGrade::new(p).unwrap()),
        slots: Arc::from([Some(0), Some(1), Some(2)]),
        sampling: Some(ImageSampling::UNIT_SQUARE),
    }
}

#[test]
fn card_dance_staging_charges_the_hierarchy_and_refuses_unbounded_peeling() {
    let mut p = CardDanceParameters::default();
    let extent = EffectFrameExtent::new(4096, 2160);
    let identity = crate::card_dance_gpu::plan(&stage(p), extent).unwrap();
    assert_eq!(identity.scratch_bytes, 512 + 4 + 96);
    assert_eq!(identity.draws, 1);
    p.axes[3].driver = CardDriver::Luminance1;
    let plan = crate::card_dance_gpu::plan(&stage(p), extent).unwrap();
    assert_eq!(plan.draws, 2);
    assert_eq!(plan.draw_pixels, 4 * 4096 * 2160 + 9 * 12);
    assert_eq!(
        plan.scratch_bytes,
        512 + CardDanceGrade::new(p).unwrap().scratch_bytes(extent).unwrap() as u64
    );
    assert!(plan.working_bytes(extent) < 512 * 1024 * 1024);
    p.rows = 1000;
    p.columns = 1000;
    p.axes[6].offset = -1000.;
    assert!(crate::card_dance_gpu::plan(&stage(p), extent).is_err());
}

#[test]
fn card_dance_raw_projection_matches_coverage_depth_light_and_extreme_flips() {
    use mondrian_effects::{
        AuxiliaryFloatFrame, EffectColorDomain, EffectFloatFrameView, EffectValueFormat,
        EffectWorkingPrecision,
    };
    let context = physical_device();
    let gpu = CardDanceGpu::new(&context.device);
    let (w, h) = (37, 23);
    let source: Vec<_> = (0..w * h)
        .map(|i| {
            [
                (i % 17) as f32 * 0.25,
                -0.4,
                0.75,
                if i % 3 == 0 { 0. } else { 1e-5 },
            ]
        })
        .collect();
    let primary_texture = key_cleaner_upload(&context, &source, w, h);
    let back = [[0.35, 1.25, -1., 0.5]; 15];
    let left = [[0., 1., 0.1, 0.], [0.9, 0.3, 1., 0.8], [1., 0., 0.45, 1.]];
    let right = [[1., 0.35, 0.6, 1.], [0., 0., 1., 0.25]];
    let inputs = [
        (5, 3, back.as_slice()),
        (3, 1, left.as_slice()),
        (1, 2, right.as_slice()),
    ];
    let textures = inputs.map(|(x, y, px)| key_cleaner_upload(&context, px, x, y));
    let output = context.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("card_dance.raw"),
        size: primary_texture.size(),
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba32Float,
        usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let sampling = ImageSampling::UNIT_SQUARE;
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    let view = |x, y, pixels| {
        EffectFloatFrameView::new(EffectFrameExtent::new(x, y), format, sampling, pixels)
    };
    let transforms = [
        IDENTITY_AFFINE,
        [0.75, 0.1, 0.1, 0., 1., 0.],
        [1., 0., 0., 0., 0.9, 0.05],
    ];
    let cpu_inputs: [_; 3] = std::array::from_fn(|i| {
        let (x, y, pixels) = inputs[i];
        Some(AuxiliaryFloatFrame {
            frame: view(x, y, pixels),
            transform: transforms[i],
            policy: AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
        })
    });
    let sources: [_; 3] = std::array::from_fn(|i| {
        Some(SourceRaster {
            texture: &textures[i],
            sampling,
            transform: transforms[i],
        })
    });
    for case in 0..6 {
        let mut p = CardDanceParameters { rows: 3, columns: 4, ..Default::default() };
        match case {
            0 => {}
            1 => p.axes[4].offset = 180.,
            2 => {
                p.camera.projection = CardProjection::Orthographic;
                p.axes[6].offset = -1.5;
                p.axes[7].offset = 1.5;
            }
            3 => {
                p.camera.projection = CardProjection::CornerPin;
                p.camera.corners = [[10., 20.], [246., 10.], [15., 250.], [224., 224.]];
                p.camera.auto_focal = true;
                p.axes[3].driver = CardDriver::Luminance1;
                p.axes[2].driver = CardDriver::Alpha2;
            }
            4 => {
                p.rotation_order = CardOrder::Cba;
                p.transform_order = CardOrder::Bca;
                for (axis, driver) in p.axes.iter_mut().zip([
                    CardDriver::Blue2,
                    CardDriver::Alpha1,
                    CardDriver::Green2,
                    CardDriver::Red1,
                    CardDriver::Luminance2,
                    CardDriver::Green1,
                    CardDriver::Blue1,
                    CardDriver::Red2,
                ]) {
                    axis.driver = driver;
                }
                p.axes[4].multiplier = 270.;
                p.lighting.kind = CardLight::Point;
                p.lighting.specular = 0.5;
                p.lighting.sharpness = 3.25;
                p.camera.rotation = [12., -10., 3.];
            }
            _ => {
                p.axes[4].offset = -1800.;
                p.axes[2].offset = -1000.;
            }
        }
        let pass = stage(p);
        let reference = card_dance_frame_f32(
            view(w, h, &source),
            &cpu_inputs,
            &CardDanceGrade::new(p).unwrap(),
        )
        .unwrap();
        if case == 0 {
            assert_eq!(reference, source)
        } else if case == 5 {
            assert!(reference.iter().all(|v| *v == [0.; 4]))
        } else {
            assert!(reference.iter().any(|px| px[3] > 0.));
            assert_ne!(reference, source);
        }
        let mut encoder = context.device.create_command_encoder(&Default::default());
        gpu.record(MultiSourceJob {
            device: &context.device,
            encoder: &mut encoder,
            pass: &pass,
            primary: &primary_texture,
            output: &output,
            sources: &sources,
        })
        .unwrap();
        context.queue.submit(Some(encoder.finish()));
        let actual = key_cleaner_readback(&context, &output, w, h);
        compare(&reference, &actual);
    }
}
