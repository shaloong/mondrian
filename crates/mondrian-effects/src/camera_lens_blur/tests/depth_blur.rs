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
    let response = grade.0.depth.unwrap();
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
        assert_eq!(node.properties.iter().count(), 9);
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
        assert_eq!(grade.0.mip_levels(extent), 1);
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
fn depth_blur_uniform_keeps_legacy_layout_and_scales_non_square_pixels() {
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
    let controls = grade.0.gpu_controls(extent, stage, sampling, Some(grid));
    assert_eq!(std::mem::size_of_val(&controls.cells), 128);
    assert_eq!(controls.cells[3].map(f32::from_bits), [0.375, 0.25, 1., 0.]);
    assert_eq!(controls.cells[2].map(f32::from_bits), [12., 0., 0.125, 1.]);
    assert_eq!(f32::from_bits(controls.cells[1][3]), 2.);
    assert_eq!(controls.taps.len(), 16);
    let lens = CameraLensBlurGrade::new(CameraLensBlurParameters { invert: true, ..parameters() })
        .unwrap();
    let legacy = lens.gpu_controls(extent, stage, sampling, Some(grid));
    assert_eq!(legacy.cells[1][3], 0);
    assert_eq!(legacy.cells[2][2], 1f32.to_bits());
}
