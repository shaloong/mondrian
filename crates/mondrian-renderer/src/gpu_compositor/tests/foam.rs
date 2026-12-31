use super::surface_scene::{compare, compare_graph, physical_device};
use super::*;
use crate::{
    foam_gpu::FoamGpu,
    multi_source_gpu::{MultiSourceJob, SourceRaster},
};
use mondrian_core::{AssetId, ImageSampling, PropertyValue, TimelineTime, VisualSourceReference};
use mondrian_effects::{
    compile_clip_effect_graph, foam_frame_f32, instantiate_effect_node,
    lower_effect_graph_to_gpu_pipeline, EffectFrameExtent, EffectGpuSpatialPass, EffectGpuStage,
    EffectNode, EffectType, IDENTITY_AFFINE,
};

const PORTS: [&str; 3] = ["texture_layer", "environment", "flow_map"];
use mondrian_effects::simulation_history::{
    SimulationHistoryBudget, SimulationHistoryReader, SimulationOccurrence, SimulationRevision,
    SimulationSample, SimulationSource,
};

struct Flow<'a> {
    raster: mondrian_effects::AuxiliaryFloatFrame<'a>,
    reads: i64,
}
impl SimulationHistoryReader for Flow<'_> {
    type Error = std::convert::Infallible;
    fn revision(&mut self, _: SimulationSource) -> Result<Option<SimulationRevision>, Self::Error> {
        Ok(None)
    }
    fn check(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
    fn read(
        &mut self,
        request: SimulationSample,
    ) -> Result<mondrian_effects::AuxiliaryFloatFrame<'_>, Self::Error> {
        assert_eq!(request.time, TimelineTime::new(self.reads, 60).unwrap());
        self.reads += 1;
        let mut map = self.raster;
        if request.time < TimelineTime::new(1, 4).unwrap() {
            map.transform = [1., 0., 0., 0., -1., 1.];
        }
        Ok(map)
    }
}
fn set(node: &mut EffectNode, key: &str, value: PropertyValue) {
    node.set_static_value_by_parameter(&EffectType::Foam.parameter_id(key).unwrap(), value)
        .unwrap();
}
fn tune(node: &mut EffectNode) {
    set(node, "composite_size", PropertyValue::Float(4.));
    set(node, "reflection", PropertyValue::Float(0.85));
    set(node, "orientation", PropertyValue::Enum("velocity".into()));
}
fn stage(node: &EffectNode) -> EffectGpuSpatialPass {
    stage_with_flow(node, None)
}
fn stage_with_flow(
    node: &EffectNode,
    flow: Option<mondrian_effects::AuxiliaryFloatFrame<'_>>,
) -> EffectGpuSpatialPass {
    let graph = compile_clip_effect_graph(
        std::slice::from_ref(node),
        &[],
        TimelineTime::new(37, 30).unwrap(),
        WorkingColorSpace::AcesCg,
    )
    .unwrap();
    let graph = if let Some(raster) = flow {
        let mut reader = Flow { raster, reads: 0 };
        let resolved = graph
            .bind_simulation_history(
                SimulationOccurrence([2; 32]),
                &mut SimulationHistoryBudget::new(4 << 20),
                &mut reader,
            )
            .unwrap();
        assert_eq!(reader.reads, 74);
        assert!(!resolved.needs_simulation_history());
        resolved
    } else {
        graph
    };
    let pipeline = lower_effect_graph_to_gpu_pipeline(&graph)
        .unwrap()
        .with_image_sampling(ImageSampling::UNIT_SQUARE);
    let [EffectGpuStage::Spatial { pass, .. }] = pipeline.stages() else {
        panic!("expected a spatial stage")
    };
    pass.clone()
}

#[test]
fn spatial_chain_foam_preserves_non_square_grid_and_three_live_retimes() {
    compare_graph(EffectType::Foam, PORTS, 1, tune);
}

#[test]
fn foam_device_charges_both_geometry_buffers_and_rejects_out_of_range_images() {
    let node = instantiate_effect_node(EffectType::Foam).unwrap();
    let pass = stage(&node);
    let extent = EffectFrameExtent::new(4096, 2160);
    let EffectGpuSpatialPass::Foam { grade, .. } = &pass else {
        panic!("foam")
    };
    let tiles = grade.tiles(extent, ImageSampling::UNIT_SQUARE, [None; 3]).unwrap();
    let plan = crate::foam_gpu::plan(&pass, extent).unwrap();
    let expected =
        size_of_val(tiles.records()) + size_of_val(tiles.bins()) + size_of_val(tiles.controls());
    assert_eq!(plan.draws, 1);
    assert_eq!(plan.scratch_bytes, expected as u64);
    assert_eq!(plan.private_textures, 0);
    assert_eq!(
        plan.working_bytes(extent),
        4096 * 2160 * 32 + expected as u64
    );
    assert!(plan.working_bytes(extent) < crate::spatial_driver::GPU_SPATIAL_SCRATCH_BUDGET_BYTES);
    assert!(crate::foam_gpu::plan(&pass, EffectFrameExtent::new(8192, 4097)).is_err());
}

#[test]
fn foam_device_raw_parity_preserves_low_alpha_and_all_materials() {
    use mondrian_effects::{
        AuxiliaryFloatFrame, EffectColorDomain, EffectFloatFrameView, EffectValueFormat,
        EffectWorkingPrecision,
    };
    let context = physical_device();
    let gpu = FoamGpu::new(&context.device);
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
        label: Some("foam.raw"),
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
    let mut node = instantiate_effect_node(EffectType::Foam).unwrap();
    tune(&mut node);
    for (case, texture) in [
        "pearl", "glass", "soap", "mist", "ice", "amber", "emerald", "sapphire", "copper", "ink",
        "chalk", "neon", "opal", "smoke", "honey", "coral", "mercury", "ring", "solid",
        "soap", // Also compare the resolved historical flow with all current inputs present.
    ]
    .into_iter()
    .enumerate()
    {
        if case == 1 {
            for role in PORTS {
                set(
                    &mut node,
                    role,
                    PropertyValue::VisualSource(VisualSourceReference::Asset {
                        asset_id: AssetId::new(),
                        retime: Default::default(),
                    }),
                );
            }
        }
        set(&mut node, "texture", PropertyValue::Enum(texture.into()));
        set(
            &mut node,
            "orientation",
            PropertyValue::Enum(["fixed", "random", "velocity"][case % 3].into()),
        );
        set(
            &mut node,
            "blend",
            PropertyValue::Enum(["over", "add", "isolate"][case % 3].into()),
        );
        set(
            &mut node,
            "flow_fit",
            PropertyValue::Enum(if case % 2 == 0 { "center" } else { "stretch" }.into()),
        );
        let pass = if case == 19 {
            stage_with_flow(&node, cpu_inputs[2])
        } else {
            stage(&node)
        };
        let EffectGpuSpatialPass::Foam { grade, .. } = &pass else {
            panic!("expected foam")
        };
        let reference = foam_frame_f32(
            view(w, h, &source),
            if case == 0 { &[None; 3] } else { &cpu_inputs },
            grade,
        )
        .unwrap();
        if case == 19 {
            let without_warp = foam_frame_f32(
                view(w, h, &source),
                &[cpu_inputs[0], cpu_inputs[1], None],
                grade,
            )
            .unwrap();
            assert_eq!(
                reference, without_warp,
                "the bound trajectory already includes advection"
            );
        }
        assert!(reference.iter().any(|p| p[3] > 0.01), "{texture}");
        assert_ne!(reference, source);
        let mut encoder = context.device.create_command_encoder(&Default::default());
        gpu.record(MultiSourceJob {
            device: &context.device,
            encoder: &mut encoder,
            pass: &pass,
            primary: &primary_texture,
            output: &output,
            sources: if case == 0 { &[None; 3] } else { &sources },
        })
        .unwrap();
        context.queue.submit(Some(encoder.finish()));
        let actual = key_cleaner_readback(&context, &output, w, h);
        compare(&reference, &actual);
    }
}
