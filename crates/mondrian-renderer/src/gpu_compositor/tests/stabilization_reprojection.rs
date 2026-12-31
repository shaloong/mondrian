use super::*;
use mondrian_core::{
    mask_data::MaskTrackingSettings, AssetId, ImageSampling, MediaFileChangeStamp,
    MediaFileFingerprint, MediaFileObjectIdentity, PropertyValue, SourceSampleTarget, TimelineTime,
};
use mondrian_effects::{
    instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
    stabilization::{StabilizationAnalyzer, StabilizationRecord, StabilizationSource},
    AuxiliaryFloatFrame, AuxiliaryFloatInput, EffectExecutionSession, EffectFrameExtent,
    EffectGpuStage, EffectProcessorControl, EffectType, PreparedEffectProgram, TrackingFrame,
};

// Two different displacements in the same shot, both supported by inliers.
// The median captures the pan. The residual field must retain the difference.
fn jitter() -> StabilizationRecord {
    let source = StabilizationSource {
        asset: AssetId::new(),
        video_stream: 0,
        media: MediaFileFingerprint {
            len: Some(514),
            modified_secs: Some(31),
            modified_nanos: Some(3),
            object_identity: Some(MediaFileObjectIdentity::Unix { device: 1, inode: 2 }),
            change_stamp: Some(MediaFileChangeStamp::Unix { seconds: 42, nanoseconds: 0 }),
        },
    };
    let settings = MaskTrackingSettings { search_radius: 12, ..Default::default() };
    let mut tracker = StabilizationAnalyzer::new(settings).unwrap();
    let times = [0, 1, 2].map(|i| TimelineTime::new(i, 30).unwrap());
    for (i, time) in times.into_iter().enumerate() {
        let luma = (0..160u32 * 120)
            .map(|k| {
                let y = k / 160;
                let shift = if i == 1 { 7 + u32::from(y < 54) } else { 0 };
                let x = (k % 160).wrapping_sub(shift);
                let h = x.wrapping_mul(0x9e37_79b9) ^ y.wrapping_mul(0x85eb_ca6b);
                f32::from((h ^ (h >> 16)).wrapping_mul(0x7feb_352d) as u16) / 65535.
            })
            .collect();
        tracker
            .push_frame(
                time,
                TrackingFrame::new(160, 120, luma).unwrap(),
                false,
                || false,
            )
            .unwrap();
    }
    StabilizationRecord::new(
        source,
        [1; 32],
        mondrian_core::Rational::FPS_30,
        settings,
        times.into_iter().map(SourceSampleTarget::covering).collect(),
        tracker.finish(TimelineTime::new(3, 30).unwrap()).unwrap(),
    )
    .unwrap()
}

#[test]
fn spatial_chain_stabilization_reprojects_a_real_history_slot_and_local_inliers() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("physical GPU");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    let (device, queue) = (&context.device, &context.queue);
    let compositor = GpuFrameCompositor::new(device).unwrap();
    let working_color_space = WorkingColorSpace::LinearRec709;
    let sampling = ImageSampling::UNIT_SQUARE;
    let (width, height) = (73u32, 51u32);
    let frame = |width, height, f: fn(u32) -> [f32; 4]| {
        CpuColorFrame::working(WorkingRgbaF32Frame {
            width,
            height,
            data: (0..width * height).map(f).collect(),
            sampling,
            alpha: ColorFrameAlpha::StraightCoverage,
            color_space: working_color_space,
        })
    };
    let primary = frame(width, height, |i| {
        [(i % 23) as f32 * 0.07, -0.125, 0.2, 0.65]
    });
    let previous = frame(63, 41, |i| {
        if i % 5 == 0 {
            [12., 0., 7., 0.]
        } else {
            [-1., 1.25, (i % 9) as f32 * 0.18, 0.8]
        }
    });
    let transform = [0.91, 0., 0.03, 0., 0.97, 0.01];
    let policy = AuxiliaryPolicy::new(AuxiliaryResolution::Authored);
    let inputs = [AuxiliaryFloatInput {
        slot: 0,
        raster: AuxiliaryFloatFrame {
            frame: crate::timeline_auxiliary_frame_view(&previous),
            transform,
            policy,
        },
    }];
    let mut ids = GpuColorFrameIdAllocator::new(1).unwrap();
    let mut table = GpuColorFrameResourceTable::new();
    let upload = GpuColorFrameUploadPlan::from_cpu_color_frame(
        ids.allocate().unwrap(),
        &previous,
        product_gpu_working_texture_format(),
        "stabilization.previous",
    )
    .unwrap();
    let resource = GpuColorFrameUploader::upload(device, queue, &upload);
    let handle = resource.handle().clone();
    table.insert(resource).unwrap();
    let gpu = [GpuSpatialAuxiliaryRaster {
        slot: 0,
        frame: &handle,
        policy,
        transform,
        sampling,
    }];
    let record = jitter();
    for (bound, local, feather) in [(false, true, 0.), (true, false, 0.), (true, true, 4.)] {
        let mut node = instantiate_effect_node(EffectType::Stabilizer).unwrap();
        record.store_in_effect(&mut node).unwrap();
        let mode = if bound { "temporal_fill" } else { "show_edges" };
        for (name, value) in [
            ("framing", PropertyValue::Enum(mode.into())),
            ("result", PropertyValue::Enum("lock".into())),
            (
                "local_strength",
                PropertyValue::Float(if local { 100. } else { 0. }),
            ),
            ("fill_feather", PropertyValue::Float(feather)),
            ("readout", PropertyValue::Float(65.)),
        ] {
            node.set_static_value_by_parameter(
                &EffectType::Stabilizer.parameter_id(name).unwrap(),
                value,
            )
            .unwrap();
        }
        let graph = PreparedEffectProgram::prepare(&[node], &[], working_color_space)
            .unwrap()
            .evaluate(TimelineTime::new(1, 30).unwrap())
            .unwrap();
        assert_eq!(
            graph.analysis_sources().collect::<Vec<_>>(),
            [record.source()]
        );
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let [EffectGpuStage::Spatial { pass, .. }] = pipeline.stages() else {
            panic!("one reprojection pass")
        };
        let mondrian_effects::EffectGpuSpatialPass::StabilizationReprojection { grade, .. } = pass
        else {
            panic!("missing local or history warp")
        };
        assert_eq!(grade.gpu_controls()[16][2], if local { 1. } else { 0. });
        assert_eq!(pass.multi_source_slots().unwrap(), [bound.then_some(0)]);
        let budget =
            crate::multi_source_gpu::plan(pass, EffectFrameExtent::new(4096, 2160)).unwrap();
        assert_eq!(
            (budget.draws, budget.scratch_bytes, budget.private_textures),
            (1, 304, 0)
        );
        let count = usize::from(bound);
        if bound {
            assert!(gpu_spatial_chain_plan_with_auxiliary(&pipeline, width, height, &[]).is_err());
        }
        let expected = EffectExecutionSession::default()
            .apply_compiled_rgba_f32_with_auxiliary(
                crate::timeline_auxiliary_frame_view(&primary),
                &graph,
                0,
                &inputs[..count],
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        assert_eq!(expected.pixels().iter().any(|p| p[1] > 0.25), bound);
        let layers = [GpuCompositeSpatialLayer {
            layer: spatial_test_layer(&primary),
            spatial_plan: Some(&pipeline),
        }];
        let mut encoder = device.create_command_encoder(&Default::default());
        let result = compositor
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
                &[&gpu[..count]],
            )
            .unwrap();
        assert_eq!(result.diagnostics.spatial_effect_passes, 1);
        assert_eq!(result.diagnostics.cpu_fallback_composites, 0);
        let actual =
            readback_composite_output(&context, encoder, &mut table, &result.output, width, height);
        assert_eq!(expected.pixels().len(), actual.len());
        for (i, (a, b)) in expected.pixels().iter().zip(actual).enumerate() {
            assert!(
                (0..4).all(|k| (a[k] - b[k]).abs() <= 1e-4),
                "history {bound} local {local} pixel {i} {a:?} vs {b:?}"
            );
        }
    }
}
