//! The cross-crate tracer pins a CPU blur and two fused, frame-seeded GPU operations.
//! Build graph primitives so the tracer does not depend on any authoring layout.

use super::tracer_effects::{
    compile_reference_render_graph, CompiledEffectGraph, EffectGraphBuilderState, EffectRenderOp,
    ExposureChannels, ExposureGrade, ExposureStage,
};
use std::sync::Arc;

pub(crate) fn blur_exposure_grain(amount: f32) -> Arc<CompiledEffectGraph> {
    let neutral = ExposureStage::new(0., 0., 1.).unwrap();
    let grade = ExposureGrade::new(
        ExposureChannels::Master,
        ExposureStage::new(0.25, 0., 1.).unwrap(),
        neutral,
        neutral,
        neutral,
        false,
    )
    .unwrap();
    let mut builder = EffectGraphBuilderState::new();
    builder.append_unary(EffectRenderOp::GaussianBlur { radius: 12. });
    builder.append_unary(EffectRenderOp::ExposureGrade { grade });
    builder.append_unary(EffectRenderOp::Grain { amount });
    let graph = compile_reference_render_graph(builder.finish()).expect("heterogeneous tracer");
    assert_eq!(graph.stage_bindings().len(), 3);
    assert!(graph.output_cache_policy().requires_frame_seed());
    graph
}
