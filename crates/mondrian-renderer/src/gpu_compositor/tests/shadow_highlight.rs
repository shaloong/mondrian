use super::*;
use mondrian_core::{PropertyValue, TimelineTime};
use mondrian_effects::{
    compile_clip_effect_graph, lower_effect_graph_to_gpu_pipeline, EffectNode, EffectNodeExt,
    EffectType,
};

fn node(auto: bool, inactive_time_control: bool) -> EffectNode {
    let kind = EffectType::HighlightRecovery;
    let mut effect = EffectNode::with_defaults(kind.clone());
    // Exercise both static routing decisions: positive smoothing with
    // automatic amounts off, and scene cuts without smoothing.
    if inactive_time_control {
        let key = if auto {
            "scene_detection"
        } else {
            "temporal_smoothing"
        };
        effect
            .set_static_value_by_parameter(
                &kind.parameter_id(key).unwrap(),
                PropertyValue::Float(0.9),
            )
            .unwrap();
    }
    for (parameter, value) in [
        ("auto_amounts", PropertyValue::Bool(auto)),
        ("black_clip", PropertyValue::Float(14.)),
        ("white_clip", PropertyValue::Float(7.)),
        ("shadow_amount", PropertyValue::Float(93.)),
        ("shadow_tonal_width", PropertyValue::Float(90.)),
        ("shadow_radius", PropertyValue::Float(100.)),
        ("highlight_amount", PropertyValue::Float(83.)),
        ("highlight_tonal_width", PropertyValue::Float(70.)),
        ("highlight_radius", PropertyValue::Float(4.5)),
        ("color_correction", PropertyValue::Float(85.)),
        ("midtone_contrast", PropertyValue::Float(-40.)),
    ] {
        effect
            .set_static_value_by_parameter(&kind.parameter_id(parameter).unwrap(), value)
            .unwrap();
    }
    effect
}

#[test]
fn spatial_chain_shadow_highlight_preserves_manual_and_automatic_static_grades() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("physical GPU required");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    for (auto, inactive) in [(false, true), (true, true), (false, false), (true, false)] {
        let graph = compile_clip_effect_graph(
            &[node(auto, inactive)],
            &[],
            TimelineTime::ZERO,
            WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        let draws = if auto { 5 } else { 4 };
        super::spatial_parity::compare_compiled(
            &context,
            EffectFrameExtent::new(259, 73),
            &graph,
            draws,
            true,
            |dci| {
                assert_eq!(dci.spatial_passes, draws);
                assert_eq!(dci.scratch_bytes, 141_578_720);
                assert_eq!(dci.scratch_texture_demand(), Some(1));
                assert_eq!(dci.point_stages, 0);
            },
        );
    }
}

#[test]
fn spatial_chain_shadow_highlight_accounts_for_private_planes_and_limits() {
    let graph = compile_clip_effect_graph(
        &[node(true, false)],
        &[],
        TimelineTime::ZERO,
        WorkingColorSpace::LinearRec709,
    )
    .unwrap();
    let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    assert!(matches!(
        crate::spatial_driver::gpu_spatial_chain_plan(&pipeline, 4096, 3072),
        Err(
            crate::spatial_driver::GpuSpatialChainBlocker::ScratchBudgetExceeded {
                required_bytes: 604_000_736,
                ..
            }
        )
    ));
    let g = mondrian_effects::ShadowHighlightGrade::new(
        mondrian_effects::ShadowHighlightParameters {
            auto_amounts: true,
            temporal_smoothing: 1.,
            ..Default::default()
        },
        WorkingColorSpace::LinearRec709,
    )
    .unwrap();
    let extent = EffectFrameExtent::new(4096, 2160);
    let limits = wgpu::Limits::default();
    let plan = |n, l| crate::shadow_highlight_gpu::budget(&g, extent, n, l);
    let full = plan(5, &limits).unwrap();
    assert_eq!(
        (full.bytes, full.textures, full.draws),
        (141_579_296, 1, 14)
    );
    assert!(plan(0, &limits).is_none());
    assert!(plan(6, &limits).is_none());
    for small in [
        wgpu::Limits {
            max_storage_buffer_binding_size: 20_735,
            ..limits.clone()
        },
        wgpu::Limits {
            max_compute_workgroup_storage_size: 14_623,
            ..limits.clone()
        },
        wgpu::Limits {
            max_sampled_textures_per_shader_stage: 1,
            ..limits.clone()
        },
        wgpu::Limits {
            max_compute_workgroups_per_dimension: 269,
            ..limits.clone()
        },
    ] {
        assert!(crate::shadow_highlight_gpu::budget(&g, extent, 5, &small).is_none());
    }
}
