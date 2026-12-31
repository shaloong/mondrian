use super::*;
use crate::{
    instantiate_effect_node, lower_effect_graph_to_gpu_pipeline, AuxiliaryFloatInput,
    AuxiliaryPolicy, AuxiliaryResolution, AuxiliaryRole, EffectColorDomain, EffectExecutionSession,
    EffectGpuSpatialPass, EffectGpuStage, EffectNode, EffectProcessorControl, EffectType,
    EffectValueFormat, EffectWorkingPrecision, PreparedEffectProgram,
};
use mondrian_core::{
    AssetId, ColorFrameAlpha, PropertyValue, VisualSourceReference, VisualSourceRetime,
    WorkingColorSpace,
};

fn node() -> EffectNode {
    let mut node = instantiate_effect_node(EffectType::ParticleSystem).unwrap();
    for (key, value) in [
        ("rate", 1.),
        ("speed", 0.),
        ("size", 8.),
        ("size_random", 0.),
    ] {
        node.set_static_value_by_parameter(
            &node.effect_type.parameter_id(key).unwrap(),
            PropertyValue::Float(value),
        )
        .unwrap();
    }
    node
}

fn prepare(node: EffectNode) -> PreparedEffectProgram {
    PreparedEffectProgram::prepare(&[node], &[], WorkingColorSpace::LinearRec709).unwrap()
}

#[test]
fn particle_texture_requires_a_source_control_and_preserves_unbound_local_rendering() {
    let fresh = node();
    assert_eq!(fresh.properties.iter().count(), 23);
    for key in ["texture_layer", "emitter_mask", "rate"] {
        let mut incomplete = fresh.clone();
        incomplete
            .properties
            .remove_property(&incomplete.effect_type.property_path(key))
            .unwrap();
        let reopened = serde_json::from_slice(&serde_json::to_vec(&incomplete).unwrap()).unwrap();
        assert!(matches!(
            PreparedEffectProgram::prepare(&[reopened], &[], WorkingColorSpace::LinearRec709),
            Err(crate::EffectGraphBuildError::InvalidAuthorState { .. })
        ));
    }
    let reopened = serde_json::from_slice(&serde_json::to_vec(&fresh).unwrap()).unwrap();
    let current = prepare(fresh).evaluate(TimelineTime::ONE).unwrap();
    let replay = prepare(reopened).evaluate(TimelineTime::ONE).unwrap();
    assert_eq!(current.identity(), replay.identity());
    assert!(current.auxiliary_inputs().is_empty());
    let pipeline = lower_effect_graph_to_gpu_pipeline(&current).unwrap();
    assert!(matches!(
        pipeline.stages(),
        [EffectGpuStage::Spatial {
            pass: EffectGpuSpatialPass::ParticleSystem { texture: None, .. },
            ..
        }]
    ));
}

#[test]
fn particle_texture_graph_uses_the_layer_at_its_own_time_and_samples_associated_hdr() {
    let mut node = node();
    let time_offset = TimelineTime::new(-1, 24).unwrap();
    node.set_static_value_by_parameter(
        &node.effect_type.parameter_id("texture_layer").unwrap(),
        PropertyValue::VisualSource(VisualSourceReference::Asset {
            asset_id: AssetId::new(),
            retime: VisualSourceRetime { time_offset, ..Default::default() },
        }),
    )
    .unwrap();
    let program = prepare(node);
    let graph = program.evaluate(TimelineTime::ONE).unwrap();
    assert_eq!(graph.auxiliary_inputs().len(), 1);
    let port = &graph.auxiliary_inputs()[0];
    assert_eq!(port.role(), AuxiliaryRole::Layer);
    assert_eq!(port.time_offset(), time_offset);
    assert!(!graph.requires_primary_temporal_execution());
    let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    assert!(matches!(
        pipeline.stages(),
        [EffectGpuStage::Spatial {
            pass: EffectGpuSpatialPass::ParticleSystem { texture: Some(0), .. },
            ..
        }]
    ));
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    let background = [[0.; 4]; 81];
    let pixels = [[8., 77., 18., 0.], [2., 0.25, -0.5, 1.]];
    let source = EffectFloatFrameView::new(
        EffectFrameExtent::new(9, 9),
        format,
        ImageSampling::UNIT_SQUARE,
        &background,
    );
    let mut input = AuxiliaryFloatInput {
        slot: 0,
        raster: AuxiliaryFloatFrame::new(
            EffectFloatFrameView::new(
                EffectFrameExtent::new(2, 1),
                format,
                ImageSampling::UNIT_SQUARE,
                &pixels,
            ),
            AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
        ),
    };
    let render = |inputs: &[AuxiliaryFloatInput<'_>]| {
        EffectExecutionSession::default().apply_compiled_rgba_f32_with_auxiliary(
            source,
            &graph,
            0,
            inputs,
            &mut EffectProcessorControl::uncancelled(),
        )
    };
    assert!(render(&[]).is_err());
    let first = render(std::slice::from_ref(&input)).unwrap();
    assert_eq!(first.pixels()[40], [2., 0.25, -0.5, 0.5]);
    assert_eq!(first.pixels()[38], [0.; 4]);
    assert_eq!(first.pixels()[42], [2., 0.25, -0.5, 1.]);
    input.raster.transform = [-1., 0., 1., 0., 1., 0.];
    let flipped = render(&[input]).unwrap();
    assert_eq!(flipped.pixels()[38], first.pixels()[42]);
    assert_eq!(flipped.pixels()[42], first.pixels()[38]);
}

#[test]
fn particle_texture_rejects_a_concentrated_candidate_overload_before_sampling() {
    let particle = Particle {
        birth: TimelineTime::ZERO,
        anchor: [0.5; 2],
        offset: [0.; 2],
        radius: 1.,
        orientation: [1., 0.],
        color: [1.; 4],
        brush: None,
        wave: None,
    };
    let raster = ParticleRaster::prepare(
        &vec![particle; MAX_SAMPLES_PER_PIXEL as usize + 1],
        EffectFrameExtent::new(1, 1),
        ImageSampling::UNIT_SQUARE,
    )
    .unwrap();
    assert!(matches!(
        raster.textured_tile_index(PARTICLE_BRUSH_INDEX_BYTES, || Ok::<_, ()>(())),
        Err(ControlledParticleError::Particle(
            ParticleError::TextureBudget
        ))
    ));
}
