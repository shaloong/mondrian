use super::*;
use crate::{
    instantiate_effect_node, lower_effect_graph_to_gpu_pipeline, AuxiliaryFloatFrame,
    AuxiliaryFloatInput, AuxiliaryPolicy, AuxiliaryRole, AuxiliarySampling, EffectExecutionSession,
    EffectFloatFrameView, EffectFrameContext, EffectFrameExtent, EffectGpuSpatialPass,
    EffectGpuStage, EffectProcessorControl, EffectProjectGeometry, EffectValueFormat,
    EffectWorkingPrecision, LutPreparationCache, PreparedEffectProgram,
};
use mondrian_core::{
    AssetId, ColorFrameAlpha, ImageSampling, Rational, SampleAspectRatio, TimelineTime,
    TimelineTimeRange, VisualSourceReference, VisualSourceRetime, WorkingColorSpace,
};

fn set(node: &mut EffectNode, key: &str, v: PropertyValue) {
    node.set_static_value_by_parameter(&node.effect_type.parameter_id(key).unwrap(), v)
        .unwrap();
}
fn bound() -> EffectNode {
    let mut node = instantiate_effect_node(EffectType::TimeDisplacement).unwrap();
    set(
        &mut node,
        "map_source",
        PropertyValue::VisualSource(VisualSourceReference::Asset {
            asset_id: AssetId::new(),
            retime: VisualSourceRetime {
                time_offset: TimelineTime::new(-121, 24).unwrap(),
                ..Default::default()
            },
        }),
    );
    node
}

fn prepare(effects: &[EffectNode]) -> Result<PreparedEffectProgram, EffectGraphBuildError> {
    let frame = EffectFrameContext::new(
        Rational::FPS_25,
        EffectProjectGeometry::new(1920, 1080, SampleAspectRatio::SQUARE).unwrap(),
        TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::new(4, 1).unwrap()).unwrap(),
    )
    .unwrap();
    PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        effects,
        &[],
        &[],
        &[],
        WorkingColorSpace::LinearRec709,
        frame,
        &LutPreparationCache::uncached(),
    )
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
fn time_displacement_graph_binds_the_owner_map_and_complete_result_only() {
    let mut node = bound();
    assert_eq!(node.properties.iter().count(), 4);
    set(&mut node, "stretch_map", PropertyValue::Bool(false));
    let program = prepare(&[node]).unwrap();
    let graph = program.evaluate(TimelineTime::ONE).unwrap();
    let [map, output] = graph.auxiliary_inputs() else {
        panic!("map and result required");
    };
    assert!(graph.time_displacement_binding(map.slot()).is_none());
    let (stage, grade, slot) = graph.time_displacement_binding(output.slot()).unwrap();
    assert_eq!(stage.stage_index(), 0);
    assert_eq!(grade.owner_time(), TimelineTime::ONE);
    assert_eq!(map.slot(), slot);
    assert_eq!(map.role(), AuxiliaryRole::Map);
    assert_eq!(map.sampling(), grade.sampling());
    assert_eq!(map.time_offset(), TimelineTime::new(-121, 24).unwrap());
    assert_eq!(output.role(), AuxiliaryRole::Layer);
    assert_eq!(
        output.sampling(),
        AuxiliarySampling::PRIMARY_GRID_NEAREST_CLAMP
    );
    assert_eq!(output.time_offset(), TimelineTime::ZERO);
    assert!(!graph.requires_primary_temporal_execution());
    assert_ne!(
        program.evaluate(TimelineTime::ZERO).unwrap().semantic_fingerprint(),
        graph.semantic_fingerprint()
    );
    let pipeline = lower_effect_graph_to_gpu_pipeline(&graph)
        .unwrap()
        .with_image_sampling(ImageSampling::UNIT_SQUARE);
    let [EffectGpuStage::Spatial {
        pass: EffectGpuSpatialPass::TimeDisplacement { slots, sampling },
        ..
    }] = pipeline.stages()
    else {
        panic!("one publish stage");
    };
    assert_eq!(slots.as_ref(), [Some(0), Some(1)]);
    assert_eq!(*sampling, Some(ImageSampling::UNIT_SQUARE));
    let primary = [[1.; 4]; 2];
    let evidence = [[0., 0., 0., 1.], [1.; 4]];
    let pixels = [[4., -0.5, 1., 0.], [-1., 0., 0.5, 0.75]];
    let mut inputs = [
        AuxiliaryFloatInput {
            slot: map.slot(),
            raster: AuxiliaryFloatFrame::new(view(&evidence), AuxiliaryPolicy::MATCH_PRIMARY),
        },
        AuxiliaryFloatInput {
            slot: output.slot(),
            raster: AuxiliaryFloatFrame::new(view(&pixels), AuxiliaryPolicy::MATCH_PRIMARY),
        },
    ];
    let execute = |sources: &[AuxiliaryFloatInput<'_>]| {
        EffectExecutionSession::default().apply_compiled_rgba_f32_with_auxiliary(
            view(&primary),
            &graph,
            0,
            sources,
            &mut EffectProcessorControl::uncancelled(),
        )
    };
    assert!(execute(&inputs[..1]).is_err());
    assert!(execute(&inputs[1..]).is_err());
    assert_eq!(execute(&inputs).unwrap().pixels(), &pixels);
    inputs[1].raster.transform[2] = 0.1;
    assert!(execute(&inputs).is_err());
}

#[test]
fn time_displacement_refuses_unbound_or_recursive_sources_and_bypasses_static_zero() {
    let mut node = instantiate_effect_node(EffectType::TimeDisplacement).unwrap();
    assert!(matches!(
        prepare(std::slice::from_ref(&node)),
        Err(EffectGraphBuildError::MissingAuxiliaryInput { .. })
    ));
    set(&mut node, "max_displacement_time", PropertyValue::Float(0.));
    let program = prepare(&[node]).unwrap();
    let graph = program.evaluate(TimelineTime::ONE).unwrap();
    assert!(graph.auxiliary_inputs().is_empty());
    assert!(!graph.requires_primary_temporal_execution());
    let graph = prepare(&[bound()]).unwrap().evaluate(TimelineTime::ONE).unwrap();
    let (_, grade, _) = graph.time_displacement_binding(1).unwrap();
    for missing in 0..2 {
        let mut builder = EffectGraphBuilderState::new();
        let mut sources = [None, None];
        sources[1 - missing] = Some(builder.append_stage_input().unwrap());
        builder.append_multi_source(crate::MultiSourceEffect::TimeDisplacement(grade), sources);
        assert!(crate::compile_reference_render_graph(builder.finish()).is_none());
    }
    assert!(prepare(&[bound(), bound()]).is_err());
    let mut bounds = instantiate_effect_node(EffectType::GrowBounds).unwrap();
    set(&mut bounds, "pixels", PropertyValue::Float(4.));
    assert!(prepare(&[bounds, bound()]).is_err());
}
