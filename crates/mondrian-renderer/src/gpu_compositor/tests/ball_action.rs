use super::*;
use mondrian_core::{PropertyValue, TimelineTime};
use mondrian_effects::{
    compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
    BallActionGrade, CompiledEffectGraph, EffectType,
};

fn authored(grade: BallActionGrade) -> std::sync::Arc<CompiledEffectGraph> {
    let kind = EffectType::BallAction;
    let mut node = instantiate_effect_node(kind.clone()).unwrap();
    let option = |v: u8| PropertyValue::Enum(v.to_string());
    for (id, value) in [
        ("grid_spacing", PropertyValue::Double(grade.grid_spacing())),
        ("ball_size", PropertyValue::Double(grade.ball_size())),
        ("coloring", option(grade.coloring().code())),
        ("shading", PropertyValue::Double(grade.shading())),
        ("scatter", PropertyValue::Double(grade.scatter())),
        (
            "scatter_motion",
            PropertyValue::Double(grade.scatter_motion()),
        ),
        ("displace", PropertyValue::Double(grade.displace())),
        (
            "displace_property",
            option(grade.displace_property().code()),
        ),
        ("twist_angle", PropertyValue::Double(grade.twist_angle())),
        ("twist_property", option(grade.twist_property().code())),
        ("rotation_axis", option(grade.rotation_axis().code())),
        ("rotation", PropertyValue::Double(grade.rotation())),
    ] {
        node.set_static_value_by_parameter(&kind.parameter_id(id).unwrap(), value)
            .unwrap();
    }
    let graph = compile_clip_effect_graph(
        &[node],
        &[],
        TimelineTime::ZERO,
        WorkingColorSpace::LinearRec709,
    )
    .unwrap();
    let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    assert!(
        matches!(pipeline.stages(),[EffectGpuStage::Spatial{pass:EffectGpuSpatialPass::BallAction{grade:actual},..}]if *actual==grade)
    );
    graph
}

#[test]
fn ball_action_admission_bounds_work_and_charges_all_grid_storage() {
    use crate::spatial_driver::{gpu_spatial_chain_plan, GpuSpatialChainBlocker};
    let make = |size, shift, angle| {
        let grade =
            BallActionGrade::new(1., size, 2, 0., 0., 0., shift, 5, angle, 11, 2, 0.).unwrap();
        lower_effect_graph_to_gpu_pipeline(&authored(grade)).unwrap()
    };
    let dense = make(100., 32., 0.);
    // Every source cell may project into one bucket in this small frame.
    assert!(gpu_spatial_chain_plan(&dense, 45, 45).is_ok());
    assert!(matches!(
        gpu_spatial_chain_plan(&dense, 46, 46),
        Err(GpuSpatialChainBlocker::UnsupportedPass { .. })
    ));
    let large = make(2000., 0., 0.);
    assert!(gpu_spatial_chain_plan(&large, 19, 29).is_ok());
    assert!(matches!(
        gpu_spatial_chain_plan(&large, 4096, 2160),
        Err(GpuSpatialChainBlocker::UnsupportedPass { .. })
    ));
    let unit = make(100., 4., 180.);
    let dci = gpu_spatial_chain_plan(&unit, 4096, 2160).unwrap();
    assert_eq!(dci.spatial_passes, 2);
    // 20 bytes/cell, 4 bytes/bucket and a single uniform. At unit
    // pitch every texture lookup is a constant so no twist is stored.
    assert_eq!(dci.scratch_bytes, 180_898_208);
    assert_eq!(dci.scratch_texture_request(), 0);
    assert!(matches!(gpu_spatial_chain_plan(&unit,4096,3072),
        Err(GpuSpatialChainBlocker::ScratchBudgetExceeded{required_bytes,..})
        if required_bytes == 4096*3072*52+4*1368*1026+224));
}

#[test]
fn spatial_chain_ball_action_runs_authored_graphs_without_cpu_fallback() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for projected disks");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    let cases = [
        (BallActionGrade::default(), 1, 1_036, true),
        (
            BallActionGrade::new(5., 0., 1, 80., 3., 50., 2., 5, 180., 4, 2, 45.).unwrap(),
            1,
            244,
            false,
        ),
        (
            BallActionGrade::new(5., 100., 1, 80., 0., 50., 0., 5, 180., 4, 2, 45.).unwrap(),
            2,
            2_840_552,
            true,
        ),
        (
            BallActionGrade::new(3.5, 148., 3, 84., -4.75, 23., 5.1, 6, 170.3, 11, 7, -13.75)
                .unwrap(),
            2,
            20_994_680,
            true,
        ),
        (
            BallActionGrade::new(1., 100., 2, 80., 3., 50., 2., 5, 180., 4, 2, 45.).unwrap(),
            2,
            180_898_208,
            true,
        ),
    ];
    for (grade, draws, bytes, visible) in cases {
        super::spatial_parity::compare_compiled(
            &context,
            EffectFrameExtent::new(37, 29),
            &authored(grade),
            draws,
            visible,
            |plan| {
                assert_eq!(plan.spatial_passes, draws);
                assert_eq!(plan.scratch_bytes, bytes);
            },
        );
    }
}
