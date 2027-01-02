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

const SPACE: WorkingColorSpace = WorkingColorSpace::LinearRec709;

fn set(effect: &mut EffectNode, key: &str, value: PropertyValue) {
    effect
        .set_static_value_by_parameter(&effect.effect_type.parameter_id(key).unwrap(), value)
        .unwrap();
}

fn view(pixels: &[[f32; 4]]) -> EffectFloatFrameView<'_> {
    EffectFloatFrameView::new(
        EffectFrameExtent::new(pixels.len() as u32, 1),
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
fn channel_extract_binds_all_typed_planes_and_authors_coverage_over_transparency() {
    let mut node = instantiate_effect_node(EffectType::ChannelExtract).unwrap();
    assert_eq!(node.properties.iter().count(), 6);
    let input = [[0.; 4]; 2];
    let mut ids = Vec::new();
    for (key, _, kind) in CHANNELS {
        set(&mut node, "channel", PropertyValue::Enum(key.into()));
        set(&mut node, "clamp_output", PropertyValue::Bool(false));
        let graph =
            compile_clip_effect_graph(std::slice::from_ref(&node), &[], TimelineTime::ZERO, SPACE)
                .unwrap();
        assert!(graph.uses_source_grid_observation());
        assert_eq!(
            graph.image_scale_requirement(),
            crate::EffectImageScaleRequirement::Unit
        );
        let [slot] = graph.auxiliary_inputs() else {
            panic!("one native plane required");
        };
        assert!(slot.required());
        assert_eq!(slot.time_offset(), TimelineTime::ZERO);
        assert_eq!(slot.role(), AuxiliaryRole::Map);
        assert_eq!(
            slot.sampling(),
            AuxiliarySampling::PRIMARY_GRID_NEAREST_CLAMP
        );
        assert_eq!(graph.data_plane_binding(slot.slot()).unwrap().1, kind);
        let gpu = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let [EffectGpuStage::Spatial {
            pass: EffectGpuSpatialPass::ChannelExtract { grade, external_slot },
            ..
        }] = gpu.stages()
        else {
            panic!("missing extraction stage");
        };
        assert_eq!(*external_slot, Some(slot.slot()));
        assert_eq!(grade.plane(), kind);
        let (raw, expected) = match kind {
            PlaneKind::MultiId { .. } => panic!("unexpected weighted ID stream"),
            PlaneKind::FogDepth | PlaneKind::Occlusion(_) => {
                panic!("unexpected derived depth plane")
            }
            PlaneKind::Depth | PlaneKind::NamedDepth(_) => {
                ([1250., 0., 0., 1.], Some([0.75, 0.75, 0.75, 1.]))
            }
            PlaneKind::ObjectId { .. } => ([7., 1., 1., 1.], None),
            PlaneKind::MaterialId { .. } => ([7., 0., 1., 1.], None),
            PlaneKind::TextureUv => ([-0.25, 1.5, 0., 1.], Some([-0.25, 1.5, 0., 1.])),
            PlaneKind::SurfaceNormal => ([-1., 0., 1., 1.], Some([0., 0.5, 1., 1.])),
            PlaneKind::Coverage => ([0.25, 0., 0., 1.], Some([0.25, 0.25, 0.25, 1.])),
            PlaneKind::BackgroundRgb => ([4., -0.5, 0.125, 1.], Some([4., -0.5, 0.125, 1.])),
            PlaneKind::Velocity => ([1., -1., 0., 1.], Some([0.75, 0., 0., 1.])),
        };
        let samples = [raw, [0.; 4]];
        let bindings = [AuxiliaryFloatInput {
            slot: slot.slot(),
            raster: AuxiliaryFloatFrame::new(
                view(&samples),
                AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
            ),
        }];
        let execute = |bindings: &[AuxiliaryFloatInput<'_>]| {
            EffectExecutionSession::default().apply_compiled_rgba_f32_with_auxiliary(
                view(&input),
                &graph,
                0,
                bindings,
                &mut EffectProcessorControl::uncancelled(),
            )
        };
        assert!(execute(&[]).is_err());
        let result = execute(&bindings).unwrap();
        assert_eq!(result.pixels()[1], [0.; 4]);
        if let Some(expected) = expected {
            assert_eq!(result.pixels()[0], expected);
        } else {
            ids.push(result.pixels()[0]);
        }
    }
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
}

#[test]
fn channel_extract_defaults_and_animated_black_point_reach_the_compiled_graph() {
    let mut node = instantiate_effect_node(EffectType::ChannelExtract).unwrap();
    let check = |node: &EffectNode, frame, black| {
        let graph = compile_clip_effect_graph(
            std::slice::from_ref(node),
            &[],
            TimelineTime::new(frame, 24).unwrap(),
            SPACE,
        )
        .unwrap();
        let gpu = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let [EffectGpuStage::Spatial {
            pass: EffectGpuSpatialPass::ChannelExtract { grade, .. },
            ..
        }] = gpu.stages()
        else {
            panic!("missing extraction stage");
        };
        assert_eq!(
            *grade,
            ChannelExtractGrade::new(PlaneKind::Depth, black, 0., false, true, false).unwrap()
        );
    };
    check(&node, 0, 5000.);
    for (i, value) in [(0, 100.), (8, 300.)] {
        node.apply_property_mutation(PropertyMutation::SetKeyframe {
            path: node.effect_type.property_path("black_point"),
            keyframe: Keyframe::linear(
                TimelineTime::new(i, 24).unwrap(),
                PropertyValue::Float(value),
            ),
        })
        .unwrap();
    }
    check(&node, 4, 200.);
}
