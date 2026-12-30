use super::*;
use mondrian_effects::{
    compile_reference_render_graph, lower_effect_graph_to_gpu_pipeline, EffectGraphBuilderState,
    EffectRenderOp, FilmGrainBlendMode, FilmGrainGrade, FilmGrainParameters, FilmGrainPreset,
    GrowBoundsGrade,
};

#[test]
fn spatial_chain_film_grain_matches_the_frozen_lattice_at_high_coordinates() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for Film Grain");
    let adapter = context.adapter.get_info();
    assert!(
        matches!(
            adapter.device_type,
            wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
        ),
        "{adapter:?}"
    );
    eprintln!("Film Grain {adapter:?}");
    for (index, blend_mode) in FilmGrainBlendMode::ALL.into_iter().enumerate() {
        let monochrome = index % 2 == 1;
        let (width, height) = if monochrome { (19, 8192) } else { (8192, 13) };
        let grade = FilmGrainGrade::new_with_preset(
            FilmGrainParameters {
                intensity: 10.0,
                grain_size: 0.137,
                aspect_ratio: if monochrome { 9.33 } else { 0.071 },
                softness: 8.25,
                red_size: 0.35,
                green_size: 2.125,
                blue_size: 0.564,
                monochrome,
                red_strength: 1.3,
                green_strength: 0.72,
                blue_strength: 2.1,
                tint_color: [0.2, 0.92, 0.5],
                tint_amount: 62.,
                saturation: 1.45,
                blend_mode,
                red_midtones: 0.23,
                blue_shadows: 0.65,
                green_highlights: 1.8,
                shadows: 1.3,
                midtones: 0.69,
                highlights: 1.4,
                midpoint: [0., 1., 0.5, 0.19, 0.75][index],
                animation_smoothly: if index == 0 { 0. } else { 0.85 },
                random_seed: 9964.75,
                ..Default::default()
            },
            FilmGrainPreset::ALL[index * 3],
            -5.375,
        )
        .unwrap();
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(width, height),
            EffectRenderOp::FilmGrain { grade },
            1,
            true,
            |dci| {
                assert_eq!(dci.spatial_passes, 1);
                assert_eq!(dci.scratch_bytes, if monochrome { 50_176 } else { 150_272 });
            },
        );
    }
}

#[test]
fn spatial_chain_film_grain_uses_expanded_bounds_and_original_seed_space() {
    let mut builder = EffectGraphBuilderState::new();
    builder.append_unary(EffectRenderOp::GrowBounds { grade: GrowBoundsGrade::new(3.).unwrap() });
    builder.append_unary(EffectRenderOp::FilmGrain { grade: FilmGrainGrade::default() });
    let graph = compile_reference_render_graph(builder.finish()).unwrap();
    let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    let plan = crate::spatial_driver::gpu_spatial_chain_plan(&pipeline, 53, 39).unwrap();
    assert_eq!(plan.output_bounds.origin(), [-3, -3]);
    assert!(matches!(
        plan.stages.last().unwrap().spatial_pass(),
        Some(EffectGpuSpatialPass::FilmGrain { origin: [-3, -3], .. })
    ));
    assert_eq!(plan.spatial_passes, 2);
}
