//! Actual compiled graph, raw compute output and final visible composition.
use super::*;
use crate::data_plane_gpu::plan;
use mondrian_core::ImageSampling;
use mondrian_effects::{
    compile_reference_render_graph,
    data_plane::{ChannelExtractGrade, DataMatteGrade, DataPlaneOperation, PlaneKind},
    field_depth::FieldDepthGrade,
    lower_effect_graph_to_gpu_pipeline, AuxiliaryFloatFrame, AuxiliaryFloatInput, AuxiliaryRole,
    EffectColorDomainContract, EffectExecutionSession, EffectFrameExtent, EffectGpuStage,
    EffectGraphBuilderState, EffectProcessorControl, EffectRenderOp, EffectValueFormat,
    EffectWorkingPrecision, IDENTITY_AFFINE,
};

#[test]
fn data_matte_4k_budget_charges_only_the_filtered_plane_and_uniform() {
    let extent = EffectFrameExtent::new(4096, 2160);
    let kind = PlaneKind::ObjectId { coverage: true };
    for (grade, draws, bytes) in [
        (DataMatteGrade::depth(2., 100., true).unwrap(), 1, 36),
        (DataMatteGrade::id(kind, 6, 0., true).unwrap(), 1, 36),
        (
            DataMatteGrade::id(kind, 6, 0.125, false).unwrap(),
            2,
            35_389_472,
        ),
        (
            DataMatteGrade::id(kind, 6, 32000., true).unwrap(),
            2,
            35_389_472,
        ),
    ] {
        let p = plan(grade, extent).unwrap();
        assert_eq!(p.draws, draws);
        assert_eq!(p.draw_pixels, 4096 * 2160 * u64::from(draws));
        assert_eq!(p.private_textures, 0);
        assert_eq!(p.scratch_bytes, bytes);
        assert_eq!(p.working_bytes(extent), 283_115_520 + bytes);
        assert_eq!(p.largest_storage_binding, bytes - 32);
        assert!(plan(grade, EffectFrameExtent::new(8193, 1)).is_err());
    }
}

#[test]
fn spatial_chain_channel_extract_all_channels_and_antialias_are_resident() {
    let mut grades = Vec::new();
    for kind in [
        PlaneKind::Depth,
        PlaneKind::TextureUv,
        PlaneKind::SurfaceNormal,
        PlaneKind::Coverage,
        PlaneKind::BackgroundRgb,
        PlaneKind::MaterialId { coverage: false },
        PlaneKind::ObjectId { coverage: false },
        PlaneKind::Velocity,
    ] {
        for aa in [false, true] {
            let grade = ChannelExtractGrade::new(kind, 5., -2., aa, aa, !aa).unwrap();
            let budget = plan(grade, EffectFrameExtent::new(4096, 2160)).unwrap();
            assert_eq!(
                (budget.draws, budget.scratch_bytes, budget.private_textures),
                (1, 36, 0)
            );
            assert_eq!(
                budget.working_bytes(EffectFrameExtent::new(4096, 2160)),
                283_115_556
            );
            grades.push(DataPlaneOperation::Extract(grade));
        }
    }
    grades.push(DataPlaneOperation::Extract(
        ChannelExtractGrade::new(PlaneKind::Depth, 0., 0., false, true, true).unwrap(),
    ));
    grades.push(DataPlaneOperation::Extract(
        ChannelExtractGrade::new(PlaneKind::Depth, -f32::MAX, f32::MAX, true, false, false)
            .unwrap(),
    ));
    check_data_plane(
        |i| match i % 12 {
            0 => [0.; 4],
            1 => [-1., -0.5, 1., 1.],
            2 => [0., 0., 0., 1.],
            3 => [1., 0., 0., 1.],
            4 => [0.125, 0., 0., 1.],
            5 => [65535., 65535., 1., 1.],
            6 => [7., 0., 0., 1.],
            7 => [7., 1., 0., 1.],
            8 => [12.5, -4., 0., 1.],
            9 => [0.125, 0.75, 0., 1.],
            10 => [5., 0., 0., 1.],
            _ => [0.8, 0.3, 0.4, 1.],
        },
        &grades,
    );
}

#[test]
fn spatial_chain_depth_matte_matches_raw_and_visible_output() {
    check_data_matte(
        |i| match i % 8 {
            0 => [0.; 4],
            k => [[0., 0., 0.5, 1., 1.25, 1.5, 2., 3.][k as usize], 0., 0., 1.],
        },
        &[
            DataMatteGrade::depth(1., 0., false).unwrap(),
            DataMatteGrade::depth(1., 0.75, true).unwrap(),
            DataMatteGrade::depth(0., f32::MAX, true).unwrap(),
        ],
    );
}

#[test]
fn spatial_chain_id_matte_matches_raw_and_visible_output() {
    let obj = PlaneKind::ObjectId { coverage: false };
    let mat = PlaneKind::MaterialId { coverage: true };
    check_data_matte(
        |i| match i % 7 {
            0 => [0.; 4],
            1 => [32000., 0., 0., 1.],
            2 => [32000., 0., 0.125, 1.],
            3 => [32000., 0., 1., 1.],
            4 => [32000., 1., 1., 1.],
            5 => [32000., 65535., 0.25, 1.],
            _ => [91., 0., 1., 1.],
        },
        &[
            DataMatteGrade::id(obj, 32000, 0., false).unwrap(),
            DataMatteGrade::id(mat, 32000, 0., true).unwrap(),
            DataMatteGrade::id(mat, 32000, 1.5, false).unwrap(),
            DataMatteGrade::id(obj, 32000, 32000., true).unwrap(),
        ],
    );
}

#[test]
fn field_depth_4k_budget_includes_two_reduction_buffers() {
    let grade = FieldDepthGrade::new(5., 1000., 2., 60.).unwrap();
    let full = EffectFrameExtent::new(4096, 2160);
    let operation = DataPlaneOperation::FieldDepth(grade);
    let p = plan(operation, full).unwrap();
    assert_eq!(p.draws, 2);
    assert_eq!(p.scratch_bytes, 188_749_488);
    assert_eq!(p.largest_storage_binding, 94_374_656);
    assert_eq!(p.working_bytes(full), 471_865_008);
    assert_eq!(p.private_textures, 0);
    assert!(plan(operation, EffectFrameExtent::new(8192, 8192)).is_err());
}

#[test]
fn spatial_chain_field_depth_blends_near_and_far_bands_on_the_original_grid() {
    check_data_plane(
        |i| match i % 11 {
            0 => [0.; 4],
            1 | 2 => [5., 0., 0., 1.],
            3 => [0., 0., 0., 1.],
            _ => [((i * 47) % 173) as f32 / 13., 0., 0., 1.],
        },
        &[1., 2.125, 5.5, 1000.].map(|radius| {
            DataPlaneOperation::FieldDepth(FieldDepthGrade::new(5., radius, 0.25, 71.).unwrap())
        }),
    );
}

fn check_data_matte(sample: impl Fn(u32) -> [f32; 4], grades: &[DataMatteGrade]) {
    let operations = grades.iter().copied().map(DataPlaneOperation::Matte).collect::<Vec<_>>();
    check_data_plane(sample, &operations);
}

fn multi_id_selection() -> mondrian_effects::data_plane::multi_id::MultiIdList {
    mondrian_effects::data_plane::multi_id::MultiIdList::parse("floor,0x01020304")
        .unwrap()
        .unwrap()
}

#[test]
fn spatial_chain_multi_id_matte_combines_weighted_selection_without_hidden_fallback() {
    use mondrian_effects::data_plane::multi_id::{IdChannel, IdMode, MultiIdMatteGrade};
    let mut grades = Vec::new();
    for (i, (channel, preserve, show, radius)) in [
        (IdChannel::Rgba, true, false, 0.),
        (IdChannel::Rgba, false, false, 0.),
        (IdChannel::Red, true, false, 1.75),
        (IdChannel::Green, true, false, -20.),
        (IdChannel::Blue, false, false, 20.),
        (IdChannel::Rgba, true, true, -0.25),
        (IdChannel::Rgba, false, true, 3.5),
        (IdChannel::Rgba, true, true, 0.),
    ]
    .into_iter()
    .enumerate()
    {
        let mode = if i % 2 == 0 {
            IdMode::Object
        } else {
            IdMode::Material
        };
        let op = DataPlaneOperation::MultiId(
            MultiIdMatteGrade::new(mode, &multi_id_selection(), channel, preserve, show, radius)
                .unwrap(),
        );
        let extent = EffectFrameExtent::new(4096, 2160);
        let p = plan(op, extent).unwrap();
        assert_eq!(p.draws, if radius == 0. { 1 } else { 2 });
        assert_eq!(p.private_textures, 0);
        assert_eq!(p.scratch_bytes, if radius == 0. { 36 } else { 35_389_472 });
        assert_eq!(p.working_bytes(extent), 283_115_520 + p.scratch_bytes);
        grades.push(op);
    }
    check_data_plane(
        |i| match i % 11 {
            0 => [0.; 4],
            1 => [0.5, 0., 0., 1.],
            _ => [((i * 37) % 101) as f32 / 100., 0., 0., 1.],
        },
        &grades,
    );
}

#[test]
fn spatial_chain_ambient_occlusion_integrates_original_rays_in_bounded_tiles() {
    use mondrian_effects::ambient_occlusion::{
        camera::{Camera, CameraRequest, Eye, Intrinsics},
        AmbientOcclusionGrade, Kernel, Settings,
    };
    let intrinsics = Intrinsics::new(86., 72., 46.25, 19.875).unwrap();
    let grades = [
        (Kernel::Uniform, true, 2000),
        (Kernel::Near, false, 4096),
        (Kernel::Near, true, 37),
    ]
    .map(|(kernel, composite, samples)| {
        DataPlaneOperation::Occlusion(
            AmbientOcclusionGrade::new(Settings {
                camera: CameraRequest {
                    camera: Camera::Manual(intrinsics),
                    eye: Eye::Default,
                    composite,
                },
                kernel,
                radius: 3.,
                samples,
                gamma: if composite { 1. } else { 1.8 },
                lift: 0.03,
                tint: [1., 0.2, 1.],
            })
            .unwrap(),
        )
    });
    check_data_plane(
        |index| {
            let (x, y) = (index % 86, index / 86);
            let z = if index % 131 == 0 {
                f32::INFINITY
            } else if (x / 8 + y / 7) % 2 == 0 {
                9.
            } else {
                10. + (x as f32) * 0.0005
            };
            intrinsics.sample(x, y, z)
        },
        &grades,
    );
}

fn check_data_plane(sample: impl Fn(u32) -> [f32; 4], grades: &[DataPlaneOperation]) {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("hardware required for data matte");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    let (width, height) = (137, 71);
    let (aw, ah) = (86, 43);
    let space = WorkingColorSpace::LinearRec709;
    let sampling = ImageSampling::UNIT_SQUARE;
    let frame = |width, height, data| {
        CpuColorFrame::working(WorkingRgbaF32Frame {
            width,
            height,
            sampling,
            alpha: ColorFrameAlpha::StraightCoverage,
            color_space: space,
            data,
        })
    };
    let primary = frame(
        width,
        height,
        (0..width * height)
            .map(|i| {
                [
                    (i % 37) as f32 / 21.,
                    (i % 13) as f32 / 17. - 0.7,
                    if i % 5 == 0 { 2.4 } else { 0.3 },
                    [0., 1e-5, 0.4, 1., 1., 0.75][(i % 6) as usize],
                ]
            })
            .collect(),
    );
    let aux = frame(aw, ah, (0..aw * ah).map(sample).collect());
    let policy = AuxiliaryPolicy::new(AuxiliaryResolution::Authored);
    let cpu = AuxiliaryFloatInput {
        slot: 0,
        raster: AuxiliaryFloatFrame::new(crate::timeline_auxiliary_frame_view(&aux), policy),
    };
    let device = &context.device;
    let queue = &context.queue;
    let mut ids = GpuColorFrameIdAllocator::new(1).unwrap();
    let mut table = GpuColorFrameResourceTable::new();
    let upload = GpuColorFrameUploadPlan::from_cpu_color_frame(
        ids.allocate().unwrap(),
        &aux,
        product_gpu_working_texture_format(),
        "data-matte-plane",
    )
    .unwrap();
    let resource = GpuColorFrameUploader::upload(device, queue, &upload);
    let handle = resource.handle().clone();
    table.insert(resource).unwrap();
    let compositor = GpuFrameCompositor::new(device).unwrap();
    let source = key_cleaner_upload(&context, &primary.rgba_f32().data, width, height);
    let data = key_cleaner_upload(&context, &aux.rgba_f32().data, aw, ah);
    let output = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("data-matte.raw"),
        size: source.size(),
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba32Float,
        usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    for &grade in grades {
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        );
        let mut builder = EffectGraphBuilderState::new();
        let aux = builder.append_external_input(0, format, EffectColorDomainContract::SCENE_LINEAR);
        let op = match grade {
            DataPlaneOperation::Extract(grade) => EffectRenderOp::ChannelExtract { grade },
            DataPlaneOperation::Occlusion(grade) => EffectRenderOp::AmbientOcclusion { grade },
            DataPlaneOperation::MultiId(grade) => EffectRenderOp::MultiIdMatte {
                grade,
                selection: std::sync::Arc::new(multi_id_selection()),
            },
            DataPlaneOperation::Matte(grade) => EffectRenderOp::DataMatte { grade },
            DataPlaneOperation::FieldDepth(grade) => EffectRenderOp::FieldDepth { grade },
        };
        let selected = builder.add_auxiliary_effect(
            builder.source(),
            aux,
            op,
            AuxiliaryRole::Map,
            mondrian_effects::AuxiliarySampling::PRIMARY_GRID_NEAREST_CLAMP,
        );
        builder.set_current_output(selected);
        let graph = compile_reference_render_graph(builder.finish()).unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        assert!(
            matches!(pipeline.stages(),[EffectGpuStage::Spatial{pass,..}]
            if pass.auxiliary_slot()==Some(Some(0)))
        );
        assert!(matches!(
            gpu_spatial_chain_plan_with_auxiliary(&pipeline, width, height, &[]),
            Err(crate::GpuSpatialChainBlocker::MissingAuxiliaryInput { slot: 0 })
        ));
        let draws = plan(grade, EffectFrameExtent::new(width, height)).unwrap().draws;
        let admission =
            gpu_spatial_chain_plan_with_auxiliary(&pipeline, width, height, &[0]).unwrap();
        assert_eq!(admission.spatial_passes, draws);
        let reference = EffectExecutionSession::default()
            .apply_compiled_rgba_f32_with_auxiliary(
                crate::timeline_auxiliary_frame_view(&primary),
                &graph,
                0,
                &[cpu],
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        let expected = reference.pixels();
        assert!(expected.iter().any(|p| p[3] > 0.1));
        assert!(max_spatial_float_error(expected, &primary.rgba_f32().data) > 0.1);
        let mut encoder = device.create_command_encoder(&Default::default());
        compositor
            .spatial
            .record_data_plane(device, &mut encoder, &source, &data, &output, grade)
            .unwrap();
        queue.submit(Some(encoder.finish()));
        let raw = key_cleaner_readback(&context, &output, width, height);
        assert_eq!(raw.len(), expected.len());
        assert!(raw.iter().flatten().all(|v| v.is_finite()));
        let raw_error = max_spatial_float_error(expected, &raw);
        assert!(raw_error <= 1e-4, "{grade:?} raw {raw_error:e}");
        let mut encoder = device.create_command_encoder(&Default::default());
        let layers = [GpuCompositeSpatialLayer {
            layer: spatial_test_layer(&primary),
            spatial_plan: Some(&pipeline),
        }];
        let binding = GpuSpatialAuxiliaryRaster {
            slot: 0,
            frame: &handle,
            policy,
            transform: IDENTITY_AFFINE,
            sampling,
        };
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
                &[&[binding]],
            )
            .unwrap();
        assert_eq!(record.diagnostics.spatial_effect_passes, u64::from(draws));
        assert_eq!(record.diagnostics.spatial_effect_layers, 1);
        assert_eq!(record.diagnostics.spatial_scratch_textures_peak, 0);
        assert_eq!(record.diagnostics.cpu_fallback_composites, 0);
        let actual =
            readback_composite_output(&context, encoder, &mut table, &record.output, width, height);
        let visible = expected
            .iter()
            .map(|&p| if p[3] <= 0. { [0.; 4] } else { p })
            .collect::<Vec<_>>();
        assert_eq!(actual.len(), visible.len());
        assert!(actual.iter().flatten().all(|v| v.is_finite()));
        let error = max_spatial_float_error(&visible, &actual);
        assert!(error <= 1e-4, "{grade:?} composite {error:e}");
    }
}
