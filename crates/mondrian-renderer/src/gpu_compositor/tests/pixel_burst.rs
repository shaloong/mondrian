use super::*;
use mondrian_core::{PropertyValue, Rational, SampleAspectRatio, TimelineTime, TimelineTimeRange};
use mondrian_effects::{
    lower_effect_graph_to_gpu_pipeline, EffectFrameContext, EffectNode, EffectNodeExt,
    EffectProjectGeometry, EffectType, LutPreparationCache, PreparedEffectProgram,
};

fn explosion(object: u8, spacing: f64) -> PreparedEffectProgram {
    let kind = EffectType::PixelBurst;
    let mut node = EffectNode::with_defaults(kind.clone());
    for (name, value) in [
        ("force", PropertyValue::Double(-80.)),
        ("gravity", PropertyValue::Double(0.02)),
        ("spinning", PropertyValue::Double(-377.)),
        ("grid_spacing", PropertyValue::Double(spacing)),
        ("force_center", PropertyValue::DoubleVec2([21.5, 17.5])),
        ("object", PropertyValue::Enum(object.to_string())),
    ] {
        node.set_static_value_by_parameter(&kind.parameter_id(name).unwrap(), value)
            .unwrap();
    }
    PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        &[node],
        &[],
        &[],
        &[],
        WorkingColorSpace::LinearRec709,
        EffectFrameContext::new(
            Rational::FPS_25,
            EffectProjectGeometry::new(47, 39, SampleAspectRatio::SQUARE).unwrap(),
            TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::new(1, 1).unwrap()).unwrap(),
        )
        .unwrap(),
        &LutPreparationCache::uncached(),
    )
    .unwrap()
}

#[test]
fn spatial_chain_pixel_burst_tracks_ordered_overlaps_and_partial_edges() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("physical GPU required");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    for (object, spacing, time) in [
        (1, 25., 0),
        (2, 13., 3),
        (3, 7.125, 5),
        (4, 11., 1),
        (5, 9.5, 2),
    ] {
        let graph = explosion(object, spacing)
            .evaluate(TimelineTime::new(time, 25).unwrap())
            .unwrap();
        super::spatial_parity::compare_compiled(
            &context,
            EffectFrameExtent::new(47, 39),
            &graph,
            1,
            true,
            |dci| {
                assert_eq!(dci.spatial_passes, 1);
                assert_eq!(dci.point_stages, 0);
                assert_eq!(dci.scratch_texture_demand(), Some(0));
                let packet = &dci.pixel_burst_packets[&0];
                assert_eq!(dci.scratch_bytes, packet.upload_bytes());
                if time == 0 {
                    assert_eq!(packet.upload_bytes(), 176);
                } else {
                    assert!(packet.upload_bytes() > 176);
                    assert!(packet.coverage_work().1 > 0);
                }
            },
        );
    }
}

#[test]
fn spatial_chain_pixel_burst_rejects_oversize_rasters_before_geometry_build() {
    let graph = explosion(2, 1.).evaluate(TimelineTime::new(1, 25).unwrap()).unwrap();
    let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    assert!(matches!(
        crate::spatial_driver::gpu_spatial_chain_plan(&pipeline, 8192, 4096),
        Err(
            crate::spatial_driver::GpuSpatialChainBlocker::ScratchBudgetExceeded {
                required_bytes: 1_073_741_824,
                ..
            }
        )
    ));
}
