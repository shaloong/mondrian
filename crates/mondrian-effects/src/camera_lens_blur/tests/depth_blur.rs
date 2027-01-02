use super::*;
use crate::{
    compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
    AuxiliaryRole, EffectExecutionModes, EffectGpuSpatialPass, EffectGpuStage, EffectGraphNodeKind,
    EffectNode, EffectRenderOp, EffectRoiPropagation, EffectType,
};
use mondrian_core::{Rational, SampleAspectRatio};

fn source(reference: VisualSourceReference) -> EffectNode {
    let mut node = instantiate_effect_node(EffectType::DepthBlur).unwrap();
    set(
        &mut node,
        "depth_map",
        PropertyValue::VisualSource(reference),
    );
    node
}
fn set(node: &mut EffectNode, key: &str, value: PropertyValue) {
    node.set_static_value_by_parameter(&EffectType::DepthBlur.parameter_id(key).unwrap(), value)
        .unwrap();
}
fn compiled(node: &EffectNode) -> std::sync::Arc<crate::CompiledEffectGraph> {
    compile_clip_effect_graph(
        std::slice::from_ref(node),
        &[],
        TimelineTime::ZERO,
        WorkingColorSpace::LinearRec709,
    )
    .unwrap()
}

#[test]
fn depth_blur_validates_controls_and_bounds_the_sharp_band() {
    let p = DepthBlurParameters {
        focal_point: 0.5,
        depth_of_field: 0.5,
        radius_x: 12.,
        ..Default::default()
    };
    let grade = DepthBlurGrade::new(p).unwrap();
    let response = grade.kernel.depth.unwrap();
    for (z, expected) in [
        (-8., 6.),
        (0.125, 3.),
        (0.25, 0.),
        (0.5, 0.),
        (0.75, 0.),
        (0.875, 3.),
        (1.5, 6.),
    ] {
        assert_eq!(response.radius(z, p.focal_point, p.radius_x), expected);
    }
    for bad in [
        DepthBlurParameters { radius_x: -0.1, ..p },
        DepthBlurParameters { radius_y: 501., ..p },
        DepthBlurParameters { focal_point: f32::NAN, ..p },
        DepthBlurParameters { depth_of_field: 1.001, ..p },
        DepthBlurParameters { z_scale: f32::INFINITY, ..p },
        DepthBlurParameters { luminance: [0., 1., f32::NAN], ..p },
    ] {
        assert_eq!(DepthBlurGrade::new(bad).unwrap_err(), DepthBlurError::Range);
    }
    for inactive in [
        DepthBlurParameters { radius_x: 0., ..p },
        DepthBlurParameters { z_scale: 0., ..p },
        DepthBlurParameters { depth_of_field: 1., ..p },
    ] {
        assert!(DepthBlurGrade::new(inactive).unwrap().is_identity());
    }
}

#[test]
fn depth_blur_locked_axes_preserve_serialized_y_and_exact_map_time() {
    let retime = VisualSourceRetime {
        time_offset: TimelineTime::new(-1, 4).unwrap(),
        ..Default::default()
    };
    for reference in [
        VisualSourceReference::Asset { asset_id: AssetId::new(), retime },
        VisualSourceReference::Clip { clip_id: ClipId::new(), retime },
        VisualSourceReference::Sequence { sequence_id: SequenceId::new(), retime },
    ] {
        let mut node = source(reference);
        assert_eq!(node.properties.iter().count(), 14);
        set(&mut node, "radius_x", PropertyValue::Float(5.));
        set(&mut node, "radius_y", PropertyValue::Float(20.));
        set(
            &mut node,
            "map_filter",
            PropertyValue::Enum("nearest".into()),
        );
        let serialized = serde_json::to_vec(&node).unwrap();
        let mut restored: EffectNode = serde_json::from_slice(&serialized).unwrap();
        for lock in [true, false, true] {
            set(&mut restored, "lock_xy", PropertyValue::Bool(lock));
            let graph = compiled(&restored);
            let contract = graph.stage_bindings()[0].contract();
            assert_eq!(
                contract.execution_modes,
                EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
            );
            assert_eq!(contract.roi_propagation, EffectRoiPropagation::FullFrame);
            let [input] = graph.auxiliary_inputs() else {
                panic!("expected exactly one depth map")
            };
            assert_eq!(input.role(), AuxiliaryRole::Map);
            assert_eq!(input.sampling().filter, AuxiliaryFilter::Nearest);
            assert_eq!(input.time_offset(), retime.time_offset);
            assert_eq!(
                graph.auxiliary_source_binding(0).unwrap().reference(),
                reference
            );
            let op = graph
                .graph()
                .nodes
                .iter()
                .find_map(|node| match &node.kind {
                    EffectGraphNodeKind::AuxiliaryEffect { op, .. } => Some(op),
                    _ => None,
                })
                .unwrap();
            assert!(matches!(op, EffectRenderOp::DepthBlur { .. }));
            assert_eq!(op.shape_tag(), 206);
            let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
            let [EffectGpuStage::Spatial {
                pass:
                    EffectGpuSpatialPass::CameraLensBlur {
                        grade,
                        external_slot: Some(0),
                        auxiliary: Some(policy),
                        ..
                    },
                ..
            }] = pipeline.stages()
            else {
                panic!("expected a depth-bound aperture pass")
            };
            assert_eq!(*policy, input.sampling());
            assert_eq!(
                grade.depth.unwrap().axes,
                if lock { [1., 1.] } else { [0.25, 1.] }
            );
            assert_eq!(grade.parameters.radius, if lock { 5. } else { 20. });
        }
    }
}

#[test]
fn depth_blur_rejects_missing_and_conflicting_map_declarations() {
    use crate::{EffectColorDomainContract, EffectGraphBuilderState, EffectGraphError};
    let grade = DepthBlurGrade::new(Default::default()).unwrap();
    let sampling = grade.auxiliary_sampling();
    let op = EffectRenderOp::DepthBlur { grade };
    let reject = |b: EffectGraphBuilderState| {
        assert!(matches!(
            crate::graph::validate_auxiliary_graph(&b.finish()),
            Err(EffectGraphError::InvalidAuxiliaryFormat { .. })
        ));
    };
    let mut graph = EffectGraphBuilderState::new();
    graph.append_unary(op.clone());
    reject(graph);
    for (role, policy) in [
        (AuxiliaryRole::Layer, sampling),
        (
            AuxiliaryRole::Map,
            AuxiliarySampling { filter: AuxiliaryFilter::Nearest, ..sampling },
        ),
    ] {
        let mut graph = EffectGraphBuilderState::new();
        let format = view(EffectFrameExtent::new(1, 1), &[[0.; 4]]).format();
        let map = graph.append_external_input(4, format, EffectColorDomainContract::SCENE_LINEAR);
        let output =
            graph.add_auxiliary_effect(graph.current_output(), map, op.clone(), role, policy);
        graph.set_current_output(output);
        reject(graph);
    }
}

#[test]
fn depth_blur_unbound_and_disabled_are_identities_but_missing_assets_are_observable() {
    let unbound = source(VisualSourceReference::Unbound);
    assert!(lower_effect_graph_to_gpu_pipeline(&compiled(&unbound))
        .unwrap()
        .stages()
        .is_empty());
    let reference = VisualSourceReference::Asset {
        asset_id: AssetId::new(),
        retime: Default::default(),
    };
    let mut node = source(reference);
    let strict = compiled(&node);
    let pixels = [[2., -1., 1., 0.01]];
    let frame = view(EffectFrameExtent::new(1, 1), &pixels);
    assert!(matches!(
        crate::apply_compiled_effect_graph_rgba_f32(frame, &strict, 0),
        Err(crate::EffectFloatExecutionError::AuxiliaryInput(
            crate::EffectExecutionError::AuxiliaryFrameMissing { slot: 0 }
        ))
    ));
    let program = crate::PreparedEffectProgram::prepare_for_auxiliary_preview(
        std::slice::from_ref(&node),
        &[],
        WorkingColorSpace::LinearRec709,
    )
    .unwrap();
    let preview = program.evaluate_auxiliary_preview(TimelineTime::ZERO, &[reference]).unwrap();
    let feedback = preview.auxiliary_preview_fallbacks().next().unwrap();
    assert_eq!(feedback.effect_id(), node.id);
    assert_eq!(feedback.reference(), reference);
    set(&mut node, "z_scale", PropertyValue::Float(0.));
    assert!(compiled(&node).auxiliary_inputs().is_empty());
}

#[test]
fn depth_blur_zero_axis_and_zero_coverage_never_leak_between_rows() {
    let extent = EffectFrameExtent::new(33, 19);
    let mut pixels = vec![[9., -2., 0.3, 0.]; 33 * 19];
    pixels[9 * 33 + 16] = [3., -0.25, 0.7, 1e-5];
    let input = view(extent, &pixels);
    let external = [[1., 0., 0., 0.]];
    let map = AuxiliaryFloatFrame::new(
        view(EffectFrameExtent::new(1, 1), &external),
        AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
    );
    for horizontal in [true, false] {
        let p = DepthBlurParameters {
            radius_x: if horizontal { 30. } else { 0. },
            radius_y: if horizontal { 0. } else { 30. },
            lock_xy: false,
            map_channel: LensMapChannel::Red,
            ..Default::default()
        };
        let grade = DepthBlurGrade::new(p).unwrap();
        assert_eq!(grade.kernel.mip_levels(extent), 1);
        let result = depth_blur_frame_f32(input, map, &grade).unwrap();
        let mut spread = 0;
        for (i, px) in result.pixels().iter().enumerate() {
            if px[3] > 0. {
                assert!(if horizontal {
                    i / 33 == 9
                } else {
                    i % 33 == 16
                });
                for (actual, expected) in px[..3].iter().zip([3., -0.25, 0.7]) {
                    assert!((*actual - expected).abs() < 1e-4);
                }
                spread += 1;
            } else {
                assert_eq!(*px, [0.; 4]);
            }
        }
        assert!(spread > 1);
        let focused =
            DepthBlurGrade::new(DepthBlurParameters { map_channel: LensMapChannel::Alpha, ..p })
                .unwrap();
        assert_eq!(
            depth_blur_frame_f32(input, map, &focused).unwrap().pixels(),
            pixels
        );
    }
}

#[test]
fn depth_blur_uniform_matches_lens_layout_and_scales_non_square_pixels() {
    let extent = EffectFrameExtent::new(37, 19);
    let stage = EffectRasterBounds::from_extent(extent);
    let sampling = ImageSampling::new(
        SampleAspectRatio::new(2, 1).unwrap(),
        [Rational::new(3, 4), Rational::new(1, 2)],
    )
    .unwrap();
    let grade = DepthBlurGrade::new(DepthBlurParameters {
        radius_x: 12.,
        radius_y: 6.,
        lock_xy: false,
        depth_of_field: 0.25,
        ..Default::default()
    })
    .unwrap();
    let grid = LensFocusMapGrid {
        extent: EffectFrameExtent::new(17, 13),
        sampling: ImageSampling::UNIT_SQUARE,
        transform: [1., 0., 0., 0., 1., 0.],
        policy: grade.auxiliary_sampling(),
    };
    let controls = grade.kernel.gpu_controls(extent, stage, sampling, Some(grid));
    assert_eq!(std::mem::size_of_val(&controls.cells), 128);
    assert_eq!(controls.cells[3].map(f32::from_bits), [0.375, 0.25, 1., 0.]);
    assert_eq!(controls.cells[2].map(f32::from_bits), [12., 0., 0.125, 1.]);
    assert_eq!(f32::from_bits(controls.cells[1][3]), 2.);
    assert_eq!(controls.taps.len(), 16);
    let lens = CameraLensBlurGrade::new(CameraLensBlurParameters { invert: true, ..parameters() })
        .unwrap();
    let visual = lens.gpu_controls(extent, stage, sampling, Some(grid));
    assert_eq!(visual.cells[1][3], 0);
    assert_eq!(visual.cells[2][2], 1f32.to_bits());
}

#[test]
fn depth_blur_requires_complete_source_descriptors_even_in_visual_mode() {
    use mondrian_core::automation::{Keyframe, PropertyHost, PropertyMutation};
    let reference = VisualSourceReference::Asset {
        asset_id: AssetId::new(),
        retime: VisualSourceRetime {
            time_offset: TimelineTime::new(-1, 3).unwrap(),
            ..Default::default()
        },
    };
    let mut node = source(reference);
    for (frame, value) in [(0, 0.25), (4, 0.75)] {
        node.apply_property_mutation(PropertyMutation::SetKeyframe {
            path: node.effect_type.property_path("focal_point"),
            keyframe: Keyframe::linear(
                TimelineTime::new(frame, 25).unwrap(),
                PropertyValue::Float(value),
            ),
        })
        .unwrap();
    }
    let restored: EffectNode = serde_json::from_slice(&serde_json::to_vec(&node).unwrap()).unwrap();
    assert_eq!(restored, node);
    for frame in [0, 2, 4] {
        let compile = |n| {
            compile_clip_effect_graph(
                std::slice::from_ref(n),
                &[],
                TimelineTime::new(frame, 25).unwrap(),
                WorkingColorSpace::LinearRec709,
            )
            .unwrap()
        };
        let visual = compile(&restored);
        assert_eq!(visual.signature_hash(), compile(&node).signature_hash());
        assert!(!visual.uses_source_grid_observation());
        assert_eq!(
            visual.auxiliary_source_binding(0).unwrap().reference(),
            reference
        );
        assert!(visual.data_plane_binding(0).is_none());
    }
    let rejected = |n: &EffectNode| {
        assert!(crate::PreparedEffectProgram::prepare(
            std::slice::from_ref(n),
            &[],
            WorkingColorSpace::LinearRec709,
        )
        .is_err())
    };
    let mut partial = restored.clone();
    for key in crate::effect::DEPTH_SOURCE_KEYS {
        partial
            .properties
            .remove_property(&node.effect_type.property_path(key))
            .unwrap();
        rejected(&partial);
    }
    let mut changed = restored;
    let mut descriptor = changed
        .properties
        .property(&changed.effect_type.property_path("radius_y"))
        .unwrap()
        .clone();
    descriptor.descriptor.schema.is_animatable = false;
    changed.properties.upsert(descriptor);
    rejected(&changed);
}

fn original_z() -> EffectNode {
    let mut node = source(VisualSourceReference::Unbound);
    set(
        &mut node,
        "depth_source",
        PropertyValue::Enum("native_z".into()),
    );
    set(&mut node, "radius_x", PropertyValue::Float(4.));
    set(&mut node, "source_z_focus", PropertyValue::Float(8.));
    set(&mut node, "source_z_width", PropertyValue::Float(2.));
    node
}

#[test]
fn depth_blur_named_z_changes_frozen_demand_and_graph_identity_without_affecting_visual_mode() {
    use crate::data_plane::{DepthChannel, PlaneKind};
    let mut node = original_z();
    let automatic = compiled(&node);
    set(
        &mut node,
        "source_z_channel",
        PropertyValue::Text("near.Z".into()),
    );
    set(
        &mut node,
        "source_z_part",
        PropertyValue::Text("camera".into()),
    );
    assert_eq!(compiled(&node).signature_hash(), automatic.signature_hash());
    set(
        &mut node,
        "depth_source",
        PropertyValue::Enum("named_z".into()),
    );
    set(
        &mut node,
        "depth_map",
        PropertyValue::VisualSource(VisualSourceReference::Clip {
            clip_id: ClipId::new(),
            retime: Default::default(),
        }),
    );
    let restored: EffectNode = serde_json::from_slice(&serde_json::to_vec(&node).unwrap()).unwrap();
    assert_eq!(restored, node);
    let selected = compiled(&restored);
    let (_, plane) = selected.data_plane_binding(0).unwrap();
    assert_eq!(
        plane,
        PlaneKind::NamedDepth(DepthChannel::new("camera", "near.Z").unwrap())
    );
    assert!(selected.uses_source_grid_observation());
    assert!(selected.auxiliary_source_binding(0).is_none());
    assert_ne!(selected.signature_hash(), automatic.signature_hash());
    assert!(
        matches!(lower_effect_graph_to_gpu_pipeline(&selected).unwrap().stages(),[EffectGpuStage::Spatial{
        pass:EffectGpuSpatialPass::CameraLensBlur{grade,external_slot:Some(_),..},..
    }] if grade.uses_source_z())
    );
    set(
        &mut node,
        "source_z_part",
        PropertyValue::Text("other".into()),
    );
    assert_ne!(selected.signature_hash(), compiled(&node).signature_hash());
    set(
        &mut node,
        "source_z_channel",
        PropertyValue::Text("near.N.Z".into()),
    );
    assert!(compile_clip_effect_graph(
        std::slice::from_ref(&node),
        &[],
        TimelineTime::ZERO,
        WorkingColorSpace::LinearRec709
    )
    .is_err());
    set(
        &mut node,
        "depth_source",
        PropertyValue::Enum("visual".into()),
    );
    let visual = compiled(&node);
    assert!(visual.data_plane_binding(0).is_none());
    assert!(visual.auxiliary_source_binding(0).is_some());
    set(
        &mut node,
        "source_z_channel",
        PropertyValue::Text("other.Z".into()),
    );
    assert_eq!(visual.signature_hash(), compiled(&node).signature_hash());
}

#[test]
fn depth_blur_source_z_replaces_only_the_active_demand() {
    let mut node = original_z();
    let reference = VisualSourceReference::Clip {
        clip_id: ClipId::new(),
        retime: VisualSourceRetime {
            time_offset: TimelineTime::new(-1, 4).unwrap(),
            ..Default::default()
        },
    };
    set(
        &mut node,
        "depth_map",
        PropertyValue::VisualSource(reference),
    );
    let restored: EffectNode = serde_json::from_slice(&serde_json::to_vec(&node).unwrap()).unwrap();
    assert_eq!(restored, node);
    let program = crate::PreparedEffectProgram::prepare(
        std::slice::from_ref(&restored),
        &[],
        WorkingColorSpace::LinearRec709,
    )
    .unwrap();
    program
        .visit_visual_source_windows(|_, _, _, _| panic!("dormant image scheduled"))
        .unwrap();
    let graph = compiled(&restored);
    assert_eq!(
        graph.image_scale_requirement(),
        crate::EffectImageScaleRequirement::Unit
    );
    assert!(graph.uses_source_grid_observation());
    assert_eq!(
        graph.stage_bindings()[0].contract().temporal_input,
        crate::EffectTemporalInputExtent::CURRENT_FRAME
    );
    let [spec] = graph.auxiliary_inputs() else {
        panic!("one original Z plane required")
    };
    assert!(spec.required());
    assert_eq!(spec.time_offset(), TimelineTime::ZERO);
    assert_eq!(
        spec.sampling(),
        AuxiliarySampling::PRIMARY_GRID_NEAREST_CLAMP
    );
    assert_eq!(spec.role(), AuxiliaryRole::Map);
    assert!(graph.auxiliary_source_binding(spec.slot()).is_none());
    let (stage, plane) = graph.data_plane_binding(spec.slot()).unwrap();
    assert_eq!(plane, crate::data_plane::PlaneKind::Depth);
    assert_eq!(stage.stage_index(), 0);
    let plan = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    let [EffectGpuStage::Spatial {
        pass: EffectGpuSpatialPass::CameraLensBlur { grade, external_slot, auxiliary, .. },
        ..
    }] = plan.stages()
    else {
        panic!("expected one native camera aperture pass")
    };
    assert_eq!(*external_slot, Some(spec.slot()));
    assert_eq!(*auxiliary, Some(spec.sampling()));
    assert!(grade.uses_source_z());
    let extent = EffectFrameExtent::new(7, 3);
    let controls = grade.gpu_controls(
        extent,
        EffectRasterBounds::from_extent(extent),
        ImageSampling::UNIT_SQUARE,
        Some(LensFocusMapGrid {
            extent,
            sampling: ImageSampling::UNIT_SQUARE,
            transform: crate::IDENTITY_AFFINE,
            policy: spec.sampling(),
        }),
    );
    assert_eq!(controls.cells[2].map(f32::from_bits), [4., 8., 1., 1.]);
    assert_eq!(controls.cells[7][0], 5);
    set(&mut node, "source_z_focus", PropertyValue::Float(2400.));
    assert_ne!(compiled(&node).signature_hash(), graph.signature_hash());
    set(
        &mut node,
        "depth_source",
        PropertyValue::Enum("visual".into()),
    );
    let visual = compiled(&node);
    assert_eq!(
        visual.auxiliary_source_binding(0).unwrap().reference(),
        reference
    );
    assert_eq!(
        visual.auxiliary_inputs()[0].time_offset(),
        TimelineTime::new(-1, 4).unwrap()
    );
    assert!(!visual.uses_source_grid_observation());
    for key in ["z_scale", "radius_x"] {
        let mut disabled = original_z();
        set(&mut disabled, key, PropertyValue::Float(0.));
        assert!(compiled(&disabled).auxiliary_inputs().is_empty());
    }
}

#[test]
fn depth_blur_source_z_uses_unclamped_units_and_keeps_missing_pixels_sharp() {
    use crate::{AuxiliaryFloatInput, EffectExecutionSession, EffectProcessorControl};
    let graph = compiled(&original_z());
    let extent = EffectFrameExtent::new(7, 3);
    let mut pixels = [[0.1, 0., 0., 1.]; 21];
    for x in 0..7 {
        pixels[7 + x] = [2., -0.5, 0.25, 1.];
    }
    pixels[10] = [-2., 4., 0., 0.];
    let z = [2., 7., 8., 0., 9., 9.25, 1200.].map(|v| [v, 0., 0., f32::from(v != 0.)]);
    let plane = AuxiliaryFloatFrame::new(
        view(EffectFrameExtent::new(7, 1), &z),
        AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
    );
    let run = |slots: &[AuxiliaryFloatInput<'_>]| {
        EffectExecutionSession::default().apply_compiled_rgba_f32_with_auxiliary(
            view(extent, &pixels),
            &graph,
            0,
            slots,
            &mut EffectProcessorControl::uncancelled(),
        )
    };
    assert!(run(&[]).is_err());
    let output = run(&[AuxiliaryFloatInput { slot: 0, raster: plane }]).unwrap();
    for x in [1, 2, 3, 4] {
        for y in 0..3 {
            assert_eq!(output.pixels()[7 * y + x], pixels[7 * y + x]);
        }
    }
    for x in [0, 5, 6] {
        assert!(output.pixels()[7 + x][0] < 1.9);
    }
    let mut moved = plane;
    moved.transform[2] = 0.1;
    assert!(run(&[AuxiliaryFloatInput { slot: 0, raster: moved }]).is_err());
}

#[test]
fn depth_blur_source_z_validates_ranges_and_rejects_retimed_planes() {
    for (focus, width) in [(-1., 0.), (0., -1.), (f32::INFINITY, 0.), (0., f32::NAN)] {
        assert_eq!(
            DepthBlurGrade::from_source_z(Default::default(), focus, width, None).unwrap_err(),
            DepthBlurError::Range
        );
    }
    let grade = DepthBlurGrade::from_source_z(Default::default(), 8., 2., None).unwrap();
    let response = grade.kernel.depth.unwrap();
    assert_eq!(response.radius(9.25, 0., 4.), 2.);
    assert_eq!(response.radius(f32::MAX, 0., 4.), 4.);
    let mut graph = crate::EffectGraphBuilderState::new();
    let format = view(EffectFrameExtent::new(1, 1), &[[0.; 4]]).format();
    let map = graph.append_external_input_with(
        4,
        format,
        mondrian_core::ColorFrameAlphaFormats::STRAIGHT_FLOAT,
        crate::EffectColorDomainContract::SCENE_LINEAR,
        TimelineTime::new(1, 25).unwrap(),
    );
    let output = graph.add_auxiliary_effect(
        graph.current_output(),
        map,
        EffectRenderOp::DepthBlur { grade },
        AuxiliaryRole::Map,
        AuxiliarySampling::PRIMARY_GRID_NEAREST_CLAMP,
    );
    graph.set_current_output(output);
    assert!(matches!(
        crate::graph::validate_auxiliary_graph(&graph.finish()),
        Err(crate::EffectGraphError::InvalidAuxiliaryFormat { .. })
    ));
}
