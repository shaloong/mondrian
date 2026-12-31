use super::surface_scene::{compare_composition, physical_device};
use super::*;
use mondrian_core::{
    AssetId, ImageSampling, PropertyValue, TimelineTime, VisualSourceReference, VisualSourceRetime,
    WorkingRgbaF32Frame,
};
use mondrian_effects::{
    compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
    shatter::{Impact, Partition, Pattern},
    AuxiliaryFloatFrame, AuxiliaryFloatInput, EffectExecutionSession, EffectFrameExtent,
    EffectGpuSpatialPass, EffectProcessorControl, EffectType, ShatterGrade, ShatterSource,
    IDENTITY_AFFINE,
};

use mondrian_effects::simulation_history::{
    SimulationHistoryBudget, SimulationHistoryReader, SimulationOccurrence, SimulationRevision,
    SimulationSample, SimulationSource,
};

struct DrivingMaps<'a> {
    custom: AuxiliaryFloatFrame<'a>,
    gradient: AuxiliaryFloatFrame<'a>,
}
impl SimulationHistoryReader for DrivingMaps<'_> {
    type Error = std::convert::Infallible;
    fn revision(&mut self, _: SimulationSource) -> Result<Option<SimulationRevision>, Self::Error> {
        Ok(None)
    }
    fn check(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
    fn read(&mut self, request: SimulationSample) -> Result<AuxiliaryFloatFrame<'_>, Self::Error> {
        let mut map = match request.source.slot {
            0 => self.custom,
            1 => self.gradient,
            _ => panic!("material requested by fracture history"),
        };
        if request.time == TimelineTime::ZERO {
            map.transform = [-1., 0., 1., 0., 1., 0.];
        }
        Ok(map)
    }
}

fn stage(pattern: Pattern, n: u32, t: f64) -> EffectGpuSpatialPass {
    let grid = Partition::new(pattern, n, 0., [128.; 2]).unwrap();
    let grade = ShatterGrade::new(
        grid,
        Default::default(),
        &[Impact { age: t, ..Default::default() }],
    )
    .unwrap();
    EffectGpuSpatialPass::Shatter {
        grade: std::sync::Arc::new(grade),
        slots: vec![Some(0), None, None, None, None].into(),
        sampling: Some(ImageSampling::UNIT_SQUARE),
    }
}

#[test]
fn shatter_budget_accounts_for_all_workspaces_and_bounds_projection_density() {
    let extent = EffectFrameExtent::new(4096, 2160);
    let plan = |pattern, n, age| crate::shatter_gpu::plan(&stage(pattern, n, age), extent);
    let direct = plan(Pattern::Bricks, 10, 0.).unwrap();
    assert_eq!(direct.draws, 1);
    assert_eq!(direct.scratch_bytes, 4 + 80 + 80 + 20 + 64 + 512);
    let custom = plan(Pattern::Custom, 10, 0.1).unwrap();
    assert_eq!(custom.draws, 5);
    assert_eq!(custom.private_textures, 0);
    let mut heads = 0;
    let mut side = 8u32;
    loop {
        let columns = extent.width().div_ceil(side);
        let rows = extent.height().div_ceil(side);
        heads += u64::from(columns) * u64::from(rows);
        if columns == 1 && rows == 1 {
            break;
        }
        side *= 2;
    }
    assert_eq!(
        custom.scratch_bytes,
        4 * heads + (80 + 80 + 20) * 400 + 64 + 512
    );
    assert_eq!(
        custom.working_bytes(extent),
        4096 * 2160 * 32 + custom.scratch_bytes
    );
    assert!(plan(Pattern::Custom, 200, 0.2).is_err());
}

#[test]
fn spatial_chain_shatter_projects_connected_pieces_and_three_independent_materials() {
    let context = physical_device();
    let space = WorkingColorSpace::LinearRec709;
    let frame = |width, height, f: fn(u32) -> [f32; 4]| {
        CpuColorFrame::working(WorkingRgbaF32Frame {
            width,
            height,
            sampling: ImageSampling::UNIT_SQUARE,
            alpha: ColorFrameAlpha::StraightCoverage,
            color_space: space,
            data: (0..width * height).map(f).collect(),
        })
    };
    let primary = frame(35, 21, |i| [0.3, -0.125, i as f32 / 300., 1.]);
    let labels = frame(8, 8, |i| {
        if (i / 8 + i % 8) % 5 == 0 {
            [1.; 4]
        } else {
            [((i % 8) / 3) as f32 * 0.5, 0., 0., 1.]
        }
    });
    let gradient = frame(5, 3, |i| [i as f32 / 15., 0.5, 0., 1.]);
    let front = frame(11, 7, |i| [1.5, i as f32 * 0.02, 0., (i % 4) as f32 / 3.]);
    let side = frame(9, 7, |i| [-0.3, 1., i as f32 / 34., 1.]);
    let back = frame(2, 3, |_| [0.1, -0.3, 2., 0.8]);
    let transform = [0.85, 0.1, -0.05, -0.1, 0.95, 0.15];
    let bindings = [
        (2, &front, transform),
        (0, &labels, IDENTITY_AFFINE),
        (4, &back, IDENTITY_AFFINE),
        (3, &side, transform),
        (1, &gradient, IDENTITY_AFFINE),
    ];
    let inputs = bindings.map(|(slot, frame, transform)| AuxiliaryFloatInput {
        slot,
        raster: AuxiliaryFloatFrame {
            frame: crate::timeline_auxiliary_frame_view(frame),
            policy: AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
            transform,
        },
    });
    for (pattern, camera, draws) in [
        ("custom", "perspective", 5),
        ("fracture", "orthographic", 2),
        ("bricks", "corner_pin", 2),
    ] {
        let kind = EffectType::Shatter;
        let mut node = instantiate_effect_node(kind.clone()).unwrap();
        let mut set = |key: &str, value| {
            node.set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
                .unwrap()
        };
        for role in ShatterSource::ALL {
            set(
                role.key(),
                PropertyValue::VisualSource(VisualSourceReference::Asset {
                    asset_id: AssetId::new(),
                    retime: VisualSourceRetime {
                        time_offset: TimelineTime::new(role as i64 - 2, 24).unwrap(),
                        ..Default::default()
                    },
                }),
            );
        }
        set("render", PropertyValue::Enum("all".into()));
        set("pattern", PropertyValue::Enum(pattern.into()));
        set("camera_system", PropertyValue::Enum(camera.into()));
        set(
            "camera_y",
            PropertyValue::Float(if camera == "corner_pin" { 145. } else { 14. }),
        );
        set("light_type", PropertyValue::Enum("point".into()));
        set("specular", PropertyValue::Float(0.6));
        set("fixed_white", PropertyValue::Bool(true));
        set("repeats", PropertyValue::Int(4));
        set("threshold", PropertyValue::Float(50.));
        set("rotation_speed", PropertyValue::Float(0.8));
        set("force_1_radius", PropertyValue::Float(0.72));
        set("force_2_radius", PropertyValue::Float(0.33));
        set("force_2_strength", PropertyValue::Float(-2.));
        for key in ["front_mode", "side_mode", "back_mode"] {
            set(key, PropertyValue::Enum("layer".into()));
        }
        let now = TimelineTime::new(2, 25).unwrap();
        let graph =
            compile_clip_effect_graph(std::slice::from_ref(&node), &[], now, space).unwrap();
        use mondrian_core::{Rational, SampleAspectRatio, TimelineTimeRange};
        use mondrian_effects::{
            EffectFrameContext, EffectProjectGeometry, LutPreparationCache, PreparedEffectProgram,
        };
        let frame = EffectFrameContext::new(
            Rational::new(25, 1),
            EffectProjectGeometry::new(35, 21, SampleAspectRatio::SQUARE).unwrap(),
            TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::ONE).unwrap(),
        )
        .unwrap();
        let dynamic = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
            &[node],
            &[],
            &[],
            &[],
            space,
            frame,
            &LutPreparationCache::uncached(),
        )
        .unwrap()
        .evaluate(now)
        .unwrap();
        let mut maps = DrivingMaps {
            custom: inputs[1].raster,
            gradient: inputs[4].raster,
        };
        let bound = dynamic
            .bind_simulation_history(
                SimulationOccurrence([19; 32]),
                &mut SimulationHistoryBudget::new(16 << 20),
                &mut maps,
            )
            .unwrap();
        assert!(!bound.needs_simulation_history());
        for (graph, draws) in [(graph, draws), (bound, 2)] {
            assert_eq!(graph.auxiliary_inputs().len(), 5);
            let pipeline = lower_effect_graph_to_gpu_pipeline(&graph)
                .unwrap()
                .with_image_sampling(ImageSampling::UNIT_SQUARE);
            let source = crate::timeline_auxiliary_frame_view(&primary);
            let reference = EffectExecutionSession::default()
                .apply_compiled_rgba_f32_with_auxiliary(
                    source,
                    &graph,
                    0,
                    &inputs,
                    &mut EffectProcessorControl::uncancelled(),
                )
                .unwrap();
            assert!(reference.pixels().iter().any(|p| p[3] > 0.25));
            assert!(reference
                .pixels()
                .iter()
                .zip(source.pixels())
                .any(|(a, b)| (a[1] - b[1]).abs() > 0.1));
            compare_composition(
                &context,
                &primary,
                &pipeline,
                bindings,
                reference.pixels(),
                draws,
            );
        }
    }
}

#[test]
fn spatial_chain_shatter_culls_shared_walls_but_preserves_visible_cuts() {
    let context = physical_device();
    let space = WorkingColorSpace::LinearRec709;
    let frame = |width, height, data| {
        CpuColorFrame::working(WorkingRgbaF32Frame {
            width,
            height,
            sampling: ImageSampling::UNIT_SQUARE,
            alpha: ColorFrameAlpha::StraightCoverage,
            color_space: space,
            data,
        })
    };
    let primary = frame(64, 32, vec![[1., 0., 0., 0.5]; 64 * 32]);
    for cut in [false, true] {
        let mut map = vec![[1.; 4]; 8];
        if cut {
            map[6] = [0., 0., 0., 1.];
        }
        let field = frame(8, 1, map);
        let kind = EffectType::Shatter;
        let mut node = instantiate_effect_node(kind.clone()).unwrap();
        let mut set = |key: &str, value| {
            node.set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
                .unwrap()
        };
        set("pattern", PropertyValue::Enum("squares".into()));
        set("repeats", PropertyValue::Int(8));
        set(
            "render",
            PropertyValue::Enum(if cut { "fixed" } else { "all" }.into()),
        );
        set("extrusion", PropertyValue::Float(2.));
        set("light_type", PropertyValue::Enum("unlit".into()));
        set(
            "color",
            PropertyValue::Color(mondrian_core::Color { r: 0., g: 0., b: 1., a: 1. }),
        );
        set("force_1_radius", PropertyValue::Float(5.));
        set("threshold", PropertyValue::Float(25.));
        set(
            "gradient_layer",
            PropertyValue::VisualSource(VisualSourceReference::Asset {
                asset_id: AssetId::new(),
                retime: Default::default(),
            }),
        );
        let graph =
            compile_clip_effect_graph(&[node], &[], TimelineTime::new(1, 8).unwrap(), space)
                .unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph)
            .unwrap()
            .with_image_sampling(ImageSampling::UNIT_SQUARE);
        let inputs = [AuxiliaryFloatInput {
            slot: 0,
            raster: AuxiliaryFloatFrame {
                frame: crate::timeline_auxiliary_frame_view(&field),
                policy: AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
                transform: IDENTITY_AFFINE,
            },
        }];
        let cpu = EffectExecutionSession::default()
            .apply_compiled_rgba_f32_with_auxiliary(
                crate::timeline_auxiliary_frame_view(&primary),
                &graph,
                0,
                &inputs,
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        let pixels = cpu.pixels();
        assert_eq!(pixels[16 * 64 + 37], [1., 0., 0., 0.5]);
        assert_eq!(
            pixels[16 * 64 + 45],
            if cut {
                [0.5, 0., 0.5, 1.]
            } else {
                [1., 0., 0., 0.5]
            }
        );
        compare_composition(
            &context,
            &primary,
            &pipeline,
            [(0, &field, IDENTITY_AFFINE)],
            pixels,
            2,
        );
    }
}
