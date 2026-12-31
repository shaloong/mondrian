use super::*;
use mondrian_effects::{
    AuxiliaryFilter, AuxiliaryRole, DepthBlurGrade, DepthBlurParameters, EffectRenderOp,
    LensMapChannel,
};

#[test]
fn spatial_chain_depth_blur_matches_independent_depth_channels_and_axis_locks() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("physical GPU required for depth map parity");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    let cases = [
        LensMapChannel::Luminance,
        LensMapChannel::Red,
        LensMapChannel::Green,
        LensMapChannel::Blue,
        LensMapChannel::Alpha,
    ]
    .into_iter()
    .enumerate()
    .flat_map(|(i, map_channel)| {
        [AuxiliaryFilter::Nearest, AuxiliaryFilter::Linear]
            .into_iter()
            .map(move |map_filter| {
                let grade = DepthBlurGrade::new(DepthBlurParameters {
                    radius_x: if i == 2 { 0. } else { 8. },
                    radius_y: if i == 3 { 0. } else { 5. },
                    lock_xy: i == 0,
                    map_channel,
                    map_filter,
                    focal_point: 0.4,
                    depth_of_field: 0.12,
                    z_scale: 350.,
                    ..Default::default()
                })
                .unwrap();
                let policy = grade.auxiliary_sampling();
                (
                    EffectRenderOp::DepthBlur { grade },
                    policy,
                    [0.83, 0.12, 0.08, -0.07, 0.89, 0.05],
                )
            })
    });
    assert_auxiliary_texture_cases(&context, AuxiliaryRole::Map, cases);
}

#[test]
fn spatial_chain_depth_blur_source_z_uses_camera_units_and_missing_sample_validity() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("physical GPU required for camera Z parity");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    // The 7x5 destination's central row is exactly on the boundary
    // between the two native rows. No filtering of invalid Z is allowed.
    let grid = [
        [2., 0., 0., 1.],
        [8., 0., 0., 1.],
        [0.; 4],
        [7., 0., 0., 1.],
        [9.25, 0., 0., 1.],
        [2400., 0., 0., 1.],
    ];
    let channel = mondrian_effects::data_plane::DepthChannel::new("camera", "near.Z").unwrap();
    let cases = [
        (8., 2., 4., None),
        (2400., 0., 0., None),
        (2., 0.5, 6., None),
        (8., 2., 4., Some(channel)),
    ]
    .into_iter()
    .map(|(focus, width, radius_y, selector)| {
        let params = DepthBlurParameters {
            radius_x: 6.,
            radius_y,
            lock_xy: false,
            ..Default::default()
        };
        let grade = DepthBlurGrade::from_source_z(params, focus, width, selector).unwrap();
        let policy = grade.auxiliary_sampling();
        (
            EffectRenderOp::DepthBlur { grade },
            policy,
            mondrian_effects::IDENTITY_AFFINE,
        )
    });
    assert_auxiliary_texture_grid(&context, AuxiliaryRole::Map, grid, cases);
}

#[test]
fn spatial_chain_depth_blur_accounts_for_only_sampled_levels_and_bound_storage() {
    use mondrian_core::{
        AssetId, ImageSampling, PropertyValue, TimelineTime, VisualSourceReference,
    };
    use mondrian_effects::{
        compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
        EffectType,
    };
    let kind = EffectType::DepthBlur;
    let mut node = instantiate_effect_node(kind.clone()).unwrap();
    for (key, value) in [
        (
            "depth_map",
            PropertyValue::VisualSource(VisualSourceReference::Asset {
                asset_id: AssetId::new(),
                retime: Default::default(),
            }),
        ),
        ("radius_x", PropertyValue::Float(80.)),
        ("lock_xy", PropertyValue::Bool(false)),
    ] {
        node.set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
            .unwrap();
    }
    for (radius_y, draws, bytes) in [(0., 2, 141_559_808), (50., 14, 188743344)] {
        node.set_static_value_by_parameter(
            &kind.parameter_id("radius_y").unwrap(),
            PropertyValue::Float(radius_y),
        )
        .unwrap();
        let graph = compile_clip_effect_graph(
            std::slice::from_ref(&node),
            &[],
            TimelineTime::ZERO,
            WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        let plan = lower_effect_graph_to_gpu_pipeline(&graph)
            .unwrap()
            .with_image_sampling(ImageSampling::UNIT_SQUARE);
        let dci = gpu_spatial_chain_plan_with_auxiliary(&plan, 4096, 2160, &[0]).unwrap();
        assert_eq!(dci.spatial_passes, draws);
        assert_eq!(dci.point_stages, 0);
        assert_eq!(dci.scratch_texture_request(), 0);
        assert_eq!(dci.scratch_bytes, bytes);
        assert!(matches!(
            gpu_spatial_chain_plan_with_auxiliary(&plan, 8192, 2160, &[0]),
            Err(crate::GpuSpatialChainBlocker::ScratchBudgetExceeded { .. })
        ));
    }
}
