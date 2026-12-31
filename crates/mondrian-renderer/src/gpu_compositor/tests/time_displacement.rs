use super::*;
use crate::time_displacement_gpu::{DisplacementGpuError, TimeDisplacementGpu};
use mondrian_core::{
    AssetId, ExecutionCancellationToken, ImageSampling, PropertyValue, Rational, SampleAspectRatio,
    TimelineTime, TimelineTimeRange, VisualSourceReference, VisualSourceRetime,
    WorkingRgbaF32Frame,
};
use mondrian_effects::{
    instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
    time_displacement::DisplacementPlan, AuxiliaryFloatFrame, AuxiliaryFloatInput,
    EffectExecutionSession, EffectFrameContext, EffectFrameExtent, EffectGpuStage,
    EffectProcessorControl, EffectProjectGeometry, EffectType, LutPreparationCache,
    PreparedEffectProgram, IDENTITY_AFFINE,
};

#[test]
fn spatial_chain_time_displacement_scatters_exact_pixels_then_publishes_the_real_device_result() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("physical GPU for time displacement");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    let (device, queue) = (&context.device, &context.queue);
    let compositor = GpuFrameCompositor::new(device).unwrap();
    let kernel = TimeDisplacementGpu::new(device);
    let sampling = ImageSampling::UNIT_SQUARE;
    let working_color_space = WorkingColorSpace::LinearRec709;
    let (width, height) = (73, 31);
    let extent = EffectFrameExtent::new(width, height);
    let frame = |data| {
        CpuColorFrame::working(WorkingRgbaF32Frame {
            width,
            height,
            data,
            sampling,
            alpha: ColorFrameAlpha::StraightCoverage,
            color_space: working_color_space,
        })
    };
    let map = frame(
        (0..width * height)
            .map(|i| {
                let x = (i % 7) as f32 / 6.;
                [x, x, x, 1.]
            })
            .collect(),
    );
    let primary = frame(vec![[0., 0., 0., 1.]; (width * height) as usize]);
    let policy = AuxiliaryPolicy::new(AuxiliaryResolution::Authored);
    let map_raster = AuxiliaryFloatFrame::new(crate::timeline_auxiliary_frame_view(&map), policy);
    let kind = EffectType::TimeDisplacement;
    let mut node = instantiate_effect_node(kind.clone()).unwrap();
    node.set_static_value_by_parameter(
        &kind.parameter_id("map_source").unwrap(),
        PropertyValue::VisualSource(VisualSourceReference::Asset {
            asset_id: AssetId::new(),
            retime: VisualSourceRetime::default(),
        }),
    )
    .unwrap();
    let grid = EffectFrameContext::new(
        Rational::FPS_25,
        EffectProjectGeometry::new(width, height, SampleAspectRatio::SQUARE).unwrap(),
        TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::new(4, 1).unwrap()).unwrap(),
    )
    .unwrap();
    let program = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        &[node],
        &[],
        &[],
        &[],
        working_color_space,
        grid,
        &LutPreparationCache::uncached(),
    )
    .unwrap();
    let graph = program.evaluate(TimelineTime::ONE).unwrap();
    let (_, grade, map_slot) = graph.time_displacement_binding(1).unwrap();
    assert_eq!(map_slot, 0);
    let plan = DisplacementPlan::freeze(&grade, extent, sampling, map_raster, usize::MAX, || false)
        .unwrap();
    assert_eq!(plan.samples().len(), 7);
    let pipeline = lower_effect_graph_to_gpu_pipeline(&graph)
        .unwrap()
        .with_image_sampling(sampling);
    let [EffectGpuStage::Spatial { pass, .. }] = pipeline.stages() else {
        panic!("one time selection");
    };
    assert_eq!(pass.multi_source_slots().unwrap(), [Some(0), Some(1)]);
    let publish = crate::multi_source_gpu::plan(pass, EffectFrameExtent::new(4096, 2160)).unwrap();
    assert_eq!(
        (
            publish.draws,
            publish.scratch_bytes,
            publish.private_textures
        ),
        (1, 16, 0)
    );
    assert!(gpu_spatial_chain_plan_with_auxiliary(&pipeline, width, height, &[0]).is_err());
    let budget = TimeDisplacementGpu::working_set_bytes(&plan);
    assert!(matches!(
        kernel.accumulator(device, &plan, budget - 1),
        Err(DisplacementGpuError::Budget { .. })
    ));
    let cancel = ExecutionCancellationToken::new();
    assert!(kernel.accumulator(device, &plan, budget).unwrap().finish(&cancel).is_err());
    let mut gpu = kernel.accumulator(device, &plan, budget).unwrap();
    let mut cpu = plan.cpu_accumulator(usize::MAX).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    for (sample_index, sample) in plan.samples().iter().enumerate() {
        let picture = frame(
            (0..width * height)
                .map(|i| {
                    [
                        sample_index as f32 - 2.,
                        (i % 293) as f32 / 100.,
                        -0.25,
                        [0., 0.25, 0.75, 1.][i as usize % 4],
                    ]
                })
                .collect(),
        );
        cpu.push(
            sample.time(),
            crate::timeline_auxiliary_frame_view(&picture),
            || false,
        )
        .unwrap();
        let source = key_cleaner_upload(&context, &picture.rgba_f32().data, width, height);
        gpu.push(queue, sample.time(), &source, sampling, deadline, &cancel).unwrap();
    }
    let texture = gpu.finish(&cancel).unwrap();
    let selected = frame(cpu.finish(|| false).unwrap());
    let inputs = [
        AuxiliaryFloatInput { slot: 0, raster: map_raster },
        AuxiliaryFloatInput {
            slot: 1,
            raster: AuxiliaryFloatFrame::new(
                crate::timeline_auxiliary_frame_view(&selected),
                policy,
            ),
        },
    ];
    let expected = EffectExecutionSession::default()
        .apply_compiled_rgba_f32_with_auxiliary(
            crate::timeline_auxiliary_frame_view(&primary),
            &graph,
            0,
            &inputs,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
    let raw = key_cleaner_readback(&context, &texture, width, height);
    assert_eq!(expected.pixels(), raw.as_slice());
    assert!(max_spatial_float_error(expected.pixels(), &primary.rgba_f32().data) > 0.5);
    let mut ids = GpuColorFrameIdAllocator::new(1).unwrap();
    let mut table = GpuColorFrameResourceTable::new();
    let upload = GpuColorFrameUploadPlan::from_cpu_color_frame(
        ids.allocate().unwrap(),
        &map,
        product_gpu_working_texture_format(),
        "map",
    )
    .unwrap();
    let resource = GpuColorFrameUploader::upload(device, queue, &upload);
    let map_handle = resource.handle().clone();
    table.insert(resource).unwrap();
    let result = GpuColorFrameHandle::new(
        ids.allocate().unwrap(),
        map_handle.descriptor(),
        product_gpu_working_texture_format(),
        "selected",
    )
    .unwrap();
    table
        .insert(GpuColorFrameResource::new(
            result.clone(),
            GpuColorFrameWgpuResource::from_working_texture(device, texture),
        ))
        .unwrap();
    let bindings =
        [(0, &map_handle), (1, &result)].map(|(slot, frame)| GpuSpatialAuxiliaryRaster {
            slot,
            frame,
            policy,
            transform: IDENTITY_AFFINE,
            sampling,
        });
    let layers = [GpuCompositeSpatialLayer {
        layer: spatial_test_layer(&primary),
        spatial_plan: Some(&pipeline),
    }];
    let mut encoder = device.create_command_encoder(&Default::default());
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
                working_color_space,
                layers: &layers,
            },
            &[&bindings],
        )
        .unwrap();
    assert_eq!(record.diagnostics.spatial_effect_passes, 1);
    assert_eq!(record.diagnostics.spatial_scratch_textures_peak, 0);
    assert_eq!(record.diagnostics.cpu_fallback_composites, 0);
    let actual =
        readback_composite_output(&context, encoder, &mut table, &record.output, width, height);
    assert_eq!(expected.pixels().len(), actual.len());
    for (i, (&a, &b)) in expected.pixels().iter().zip(&actual).enumerate() {
        let visible = if a[3] == 0. { [0.; 4] } else { a };
        assert!(
            (0..4).all(|c| (visible[c] - b[c]).abs() <= 1e-4),
            "pixel {i}: {a:?} vs {b:?}"
        );
    }
}
