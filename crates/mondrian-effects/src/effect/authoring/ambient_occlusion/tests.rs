use super::*;
use crate::{
    compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
    AuxiliaryFloatFrame, AuxiliaryFloatInput, AuxiliaryPolicy, AuxiliaryResolution, AuxiliaryRole,
    AuxiliarySampling, EffectExecutionSession, EffectFloatFrameView, EffectFrameExtent,
    EffectGpuSpatialPass, EffectGpuStage, EffectProcessorControl, EffectValueFormat,
    EffectWorkingPrecision,
};
use mondrian_core::{
    automation::{Keyframe, PropertyHost, PropertyMutation},
    ColorFrameAlpha, ImageSampling, TimelineTime, WorkingColorSpace,
};

fn set(node: &mut EffectNode, key: &str, value: PropertyValue) {
    node.set_static_value_by_parameter(&node.effect_type.parameter_id(key).unwrap(), value)
        .unwrap();
}

fn view(pixels: &[[f32; 4]]) -> EffectFloatFrameView<'_> {
    EffectFloatFrameView::new(
        EffectFrameExtent::new(8, 6),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        ImageSampling::UNIT_SQUARE,
        pixels,
    )
}

#[test]
fn ambient_occlusion_graph_routes_the_camera_and_preserves_or_authors_coverage() {
    let mut node = instantiate_effect_node(EffectType::AmbientOcclusion).unwrap();
    assert_eq!(node.properties.iter().count(), 15);
    let p = Intrinsics::new(8., 6., 4., 3.).unwrap();
    let rays = (0..48)
        .map(|i| {
            p.sample(
                i % 8,
                i / 8,
                if i == 0 {
                    0.
                } else if i % 8 < 4 {
                    4.
                } else {
                    5.
                },
            )
        })
        .collect::<Vec<_>>();
    let input = [[-0.75, 0.8, 3., 0.125]; 48];
    let mut identities = std::collections::HashSet::new();
    for (composite, eye) in [(true, Eye::Default), (false, Eye::Right)] {
        let camera = if composite {
            Camera::FromFile
        } else {
            set(&mut node, "camera", PropertyValue::Enum("manual".into()));
            set(&mut node, "eye", PropertyValue::Enum("right".into()));
            set(
                &mut node,
                "output",
                PropertyValue::Enum("visibility".into()),
            );
            for (name, value) in [
                ("focal_x", 8.),
                ("focal_y", 6.),
                ("center_x", 4.),
                ("center_y", 3.),
            ] {
                set(&mut node, name, PropertyValue::Float(value));
            }
            Camera::Manual(p)
        };
        let graph = compile_clip_effect_graph(
            std::slice::from_ref(&node),
            &[],
            TimelineTime::ZERO,
            WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        assert!(graph.uses_source_grid_observation());
        assert_eq!(
            graph.image_scale_requirement(),
            crate::EffectImageScaleRequirement::Unit
        );
        let [slot] = graph.auxiliary_inputs() else {
            panic!("expected one depth input");
        };
        assert!(slot.required());
        assert_eq!(slot.role(), AuxiliaryRole::Map);
        assert_eq!(
            slot.sampling(),
            AuxiliarySampling::PRIMARY_GRID_NEAREST_CLAMP
        );
        let plane = graph.data_plane_binding(slot.slot()).unwrap().1;
        assert_eq!(
            plane,
            crate::data_plane::PlaneKind::Occlusion(CameraRequest { camera, eye, composite })
        );
        assert!(identities.insert(plane.identity_bytes().collect::<Vec<_>>()));
        let plan = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let [EffectGpuStage::Spatial {
            pass: EffectGpuSpatialPass::AmbientOcclusion { grade, external_slot },
            ..
        }] = plan.stages()
        else {
            panic!("missing occlusion dispatch");
        };
        assert_eq!(grade.settings().samples, 2000);
        assert_eq!(grade.settings().radius, 5.);
        assert_eq!(*external_slot, Some(slot.slot()));
        let run = |inputs: &[AuxiliaryFloatInput<'_>]| {
            EffectExecutionSession::default().apply_compiled_rgba_f32_with_auxiliary(
                view(&input),
                &graph,
                0,
                inputs,
                &mut EffectProcessorControl::uncancelled(),
            )
        };
        assert!(run(&[]).is_err());
        let output = run(&[AuxiliaryFloatInput {
            slot: slot.slot(),
            raster: AuxiliaryFloatFrame::new(
                view(&rays),
                AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
            ),
        }])
        .unwrap();
        assert_eq!(
            output.pixels()[0],
            if composite { input[0] } else { [0.; 4] }
        );
        let q = output.pixels()[28];
        assert_eq!(q[3], if composite { 0.125 } else { 1. });
        if composite {
            assert!(q[0] > -0.75 && q[0] < 0. && q[2] > 1. && q[2] < 3.);
        } else {
            assert!(q[0] > 0. && q[0] < 1.);
        }
    }
}

#[test]
fn ambient_occlusion_animated_radius_preserves_original_depth_identity() {
    let mut node = instantiate_effect_node(EffectType::AmbientOcclusion).unwrap();
    for (i, v) in [(0, 1.), (8, 3.)] {
        node.apply_property_mutation(PropertyMutation::SetKeyframe {
            path: node.effect_type.property_path("radius"),
            keyframe: Keyframe::linear(TimelineTime::new(i, 24).unwrap(), PropertyValue::Float(v)),
        })
        .unwrap();
    }
    for frame in [0, 4, 8] {
        let graph = compile_clip_effect_graph(
            std::slice::from_ref(&node),
            &[],
            TimelineTime::new(frame, 24).unwrap(),
            WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        let plan = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let [EffectGpuStage::Spatial {
            pass: EffectGpuSpatialPass::AmbientOcclusion { grade, .. },
            ..
        }] = plan.stages()
        else {
            panic!("missing occlusion dispatch");
        };
        assert_eq!(grade.settings().radius, 1. + frame as f32 * 0.25);
        assert_eq!(
            grade.settings().camera,
            CameraRequest {
                camera: Camera::FromFile,
                eye: Eye::Default,
                composite: true
            }
        );
    }
}
