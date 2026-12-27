//! Layout action for nodes visited by execution.rs's original scalar schedule.
//! No graph traversal, processor bank, source clock, cache or pixel owner lives here.
use super::*;
use crate::processor_residency::FloatProcessorExecution;
use crate::{EffectFloatImageLayout as Layout, EffectValueFormat};
use image_values::{ScalarImageBuffers, ScalarImageInput, ScalarImageJoin};

pub(super) fn transition(
    compiled: &CompiledEffectGraph,
    consumer: Option<EffectGraphNodeId>,
    input: EffectGraphNodeId,
    layout: Layout,
) -> Result<Layout, EffectFloatExecutionError> {
    if let Some(format) =
        image_domain_transition_format(compiled, consumer, input, layout.format())?
    {
        image_values::with_format(image_values::tightened_layout(layout)?, format)
    } else {
        Ok(layout)
    }
}

fn admit_alpha(
    binding: &crate::CustomEffectProcessorBinding,
    mut layout: Layout,
) -> Result<Layout, EffectFloatExecutionError> {
    if !binding.alpha_contract().inputs().contains(layout.format().alpha()) {
        layout = image_values::coverage_layout(image_values::tightened_layout(layout)?)?;
    }
    if !binding.alpha_contract().inputs().contains(layout.format().alpha()) {
        return Err(crate::EffectFloatFrameError::ConsumerNotAdmitted {
            consumer: crate::EffectAlphaConsumer::StraightCoverageOperation,
            alpha: layout.format().alpha(),
        }
        .into());
    }
    Ok(layout)
}

/// Reject a statically unavailable variable-output query before any provider
/// runs. Legacy fixed-size negotiated alpha is resolved when its actual input
/// layout is known; an empty legacy input never invokes its pixel processor.
pub(super) fn validate_queries(
    compiled: &CompiledEffectGraph,
) -> Result<(), EffectFloatExecutionError> {
    for id in &compiled.schedule().ordered_nodes {
        let node = compiled
            .graph()
            .node(*id)
            .ok_or(EffectFloatExecutionError::MissingOutput { node_id: *id })?;
        if let EffectGraphNodeKind::CustomSource { op, .. }
        | EffectGraphNodeKind::UnaryEffect { op, .. }
        | EffectGraphNodeKind::DomainEffect { op, .. } = &node.kind
            && let EffectRenderOp::Custom { key, processor: Some(binding), .. } = op
            && binding.supports_image_output()
            && !binding.supports_image_layout()
        {
            return Err(EffectFloatExecutionError::CustomProcessor(
                EffectExecutionError::ProcessorImageLayoutUnavailable { key: key.clone() },
            ));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn custom(
    node: &crate::EffectGraphNode,
    op: &EffectRenderOp,
    input: Option<Layout>,
    fixed: Layout,
    extent: crate::EffectFrameExtent,
    compiled: &CompiledEffectGraph,
    seed: i64,
    buffers: &ScalarImageBuffers,
    scope: &mut FloatProcessorExecution<'_>,
    peak: &mut usize,
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<Layout, EffectFloatExecutionError> {
    let EffectRenderOp::Custom { key, processor: Some(binding), .. } = op else {
        return Err(unsupported_float_graph_node(
            node.id,
            "missing_processor_binding",
        ));
    };
    if !binding.factory_contract_matches()
        || input.is_some()
            != (binding.input_role() == crate::EffectFloatProcessorInputRole::SingleImage)
    {
        return Err(EffectFloatExecutionError::CustomProcessor(
            EffectExecutionError::CustomProcessorUnavailable { key: key.clone() },
        ));
    }
    let variable = binding.supports_image_output();
    let input = input
        .map(|layout| {
            if variable {
                admit_alpha(binding, layout)
            } else {
                Ok(layout)
            }
        })
        .transpose()?;
    let fixed = if variable {
        fixed
    } else if let Some(layout) = input {
        let layout = image_values::tightened_layout(layout)?;
        if layout.raster().is_none() {
            return Ok(layout);
        }
        admit_alpha(binding, layout)?
    } else {
        fixed
    };
    if !variable {
        let alpha = match binding.alpha_contract().output() {
            crate::EffectAlphaOutputContract::Preserve => Some(fixed.format().alpha()),
            crate::EffectAlphaOutputContract::Fixed(alpha) => Some(alpha),
            crate::EffectAlphaOutputContract::Negotiated(_) => None,
        };
        if let Some(alpha) = alpha {
            return image_values::with_format(fixed, fixed.format().with_alpha(alpha));
        }
    }
    if !binding.supports_image_layout() {
        return Err(EffectFloatExecutionError::CustomProcessor(
            EffectExecutionError::ProcessorImageLayoutUnavailable { key: key.clone() },
        ));
    }
    let entering = if variable {
        input
    } else {
        input.map(|_| fixed)
    };
    let requested = entering.unwrap_or(fixed);
    let extent = if variable {
        extent
    } else {
        fixed.raster().expect("legacy processing has a nonempty window").0
    };
    let held = buffers.bytes();
    let (value, processor_bytes) = scope
        .invoke_image(
            compiled,
            node.id,
            entering.map(crate::EffectFloatImageInput::Layout),
            extent,
            requested.format(),
            requested.sampling(),
            seed,
            None,
            None,
            held,
            control,
        )
        .map_err(EffectFloatExecutionError::CustomProcessor)?;
    *peak = (*peak).max(
        held.saturating_add(scope.feedback_bytes(control))
            .saturating_add(processor_bytes),
    );
    let actual = value.into_layout();
    if variable {
        return Ok(actual);
    }
    // The legacy Process contract fixes its raster and the scalar kernel retains
    // its input support. Only the negotiated representation is relevant to this
    // fixed-window path; a provider's complete allocation policy cannot change it.
    image_values::with_format(fixed, actual.format())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn node_layout(
    node: &crate::EffectGraphNode,
    input: Option<ScalarImageInput<'_>>,
    extent: crate::EffectFrameExtent,
    format: EffectValueFormat,
    sampling: mondrian_core::ImageSampling,
    compiled: &CompiledEffectGraph,
    seed: i64,
    buffers: &mut ScalarImageBuffers,
    uses: &mut HashMap<EffectGraphNodeId, usize>,
    scope: &mut FloatProcessorExecution<'_>,
    peak: &mut usize,
    auxiliary: &[crate::AuxiliaryFloatInput<'_>],
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<Layout, EffectFloatExecutionError> {
    match &node.kind {
        EffectGraphNodeKind::Source => input
            .ok_or_else(|| {
                unsupported_float_graph_node(node.id, "external_source_requires_layout")
            })?
            .layout(),
        EffectGraphNodeKind::CustomSource { op, domain_contract } => {
            let requested = source_staging_format(compiled, node.id, format, input.is_some())?
                .with_domain(domain_contract.output);
            let fixed = Layout::new(Some((extent, [0, 0])), requested, sampling)?.with_support(
                image_values::rectangular_support(extent, [0, 0], extent, sampling)?,
            )?;
            custom(
                node, op, None, fixed, extent, compiled, seed, buffers, scope, peak, control,
            )
        }
        EffectGraphNodeKind::UnaryEffect { input, op }
        | EffectGraphNodeKind::DomainEffect { input, op, .. } => {
            let source = buffers.take_layout(uses, *input, scope, peak, control)?;
            let source = transition(compiled, Some(node.id), *input, source)?;
            if matches!(op, EffectRenderOp::Custom { .. }) {
                custom(
                    node,
                    op,
                    Some(source),
                    source,
                    extent,
                    compiled,
                    seed,
                    buffers,
                    scope,
                    peak,
                    control,
                )
            } else {
                let source = image_values::tightened_layout(source)?;
                image_values::with_format(
                    source,
                    source.format().with_alpha(mondrian_core::ColorFrameAlpha::StraightCoverage),
                )
            }
        }
        EffectGraphNodeKind::MaskSource { .. } => {
            let format = EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::AlphaMask,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            );
            Ok(
                Layout::new(Some((extent, [0, 0])), format, sampling)?.with_support(
                    image_values::rectangular_support(extent, [0, 0], extent, sampling)?,
                )?,
            )
        }
        EffectGraphNodeKind::MultiInput { inputs, blend_mode, opacity } => {
            let first = inputs
                .first()
                .ok_or_else(|| unsupported_float_graph_node(node.id, "multi_input_empty"))?;
            let mut result = buffers.take_layout(uses, *first, scope, peak, control)?;
            for id in &inputs[1..] {
                let overlay = buffers.take_layout(uses, *id, scope, peak, control)?;
                let overlay = transition(compiled, Some(node.id), *id, overlay)?;
                result = image_values::join_layout(
                    result,
                    std::iter::once(overlay),
                    &ScalarImageJoin::Blend { opacity: *opacity, mode: *blend_mode, seed },
                    control,
                )?;
            }
            Ok(result)
        }
        EffectGraphNodeKind::Blend { .. }
        | EffectGraphNodeKind::Mask { .. }
        | EffectGraphNodeKind::MaskCombine { .. }
        | EffectGraphNodeKind::MatteMix { .. } => {
            let blend = matches!(node.kind, EffectGraphNodeKind::Blend { .. });
            let mut inputs = Vec::new();
            inputs.try_reserve_exact(node.input_ids().len()).map_err(|_| {
                crate::EffectFloatFrameError::AllocationUnavailable {
                    required_bytes: node.input_ids().len() * std::mem::size_of::<Layout>(),
                }
            })?;
            for id in node.input_ids() {
                let mut image = buffers.take_layout(uses, id, scope, peak, control)?;
                if image_domain_transition_reads_pixels(compiled, Some(node.id), id) || !blend {
                    image = image_values::tightened_layout(image)?;
                }
                if matches!(node.kind, EffectGraphNodeKind::Blend { overlay, .. } if overlay == id)
                {
                    image = transition(compiled, Some(node.id), id, image)?;
                }
                if !blend {
                    image = image_values::coverage_layout(image)?;
                }
                inputs.push(image);
            }
            let kind = match &node.kind {
                EffectGraphNodeKind::Blend { blend_mode, opacity, .. } => {
                    ScalarImageJoin::Blend { opacity: *opacity, mode: *blend_mode, seed }
                }
                EffectGraphNodeKind::Mask { invert, mask_op, .. } => {
                    ScalarImageJoin::Mask { invert: *invert, op: *mask_op }
                }
                EffectGraphNodeKind::MaskCombine { mask_op, .. } => {
                    ScalarImageJoin::Masks(*mask_op)
                }
                EffectGraphNodeKind::MatteMix { amount, .. } => {
                    ScalarImageJoin::Matte { amount: *amount }
                }
                _ => unreachable!(),
            };
            image_values::join_layout(inputs[0], inputs[1..].iter().copied(), &kind, control)
        }
        EffectGraphNodeKind::ExternalInput { slot, .. } => {
            let binding = auxiliary
                .iter()
                .find(|binding| binding.slot == *slot)
                .ok_or(EffectFloatExecutionError::AuxiliaryInput(
                    crate::EffectExecutionError::AuxiliaryFrameMissing { slot: *slot },
                ))?;
            let frame = binding.raster.frame;
            Ok(Layout::new(
                Some((frame.extent(), [0, 0])),
                frame.format(),
                frame.sampling(),
            )?)
        }
        EffectGraphNodeKind::PreviewWindow { original, processed, .. } => {
            let mut image = buffers.take_layout(uses, *original, scope, peak, control)?;
            let _ = buffers.take_layout(uses, *processed, scope, peak, control)?;
            if image_domain_transition_reads_pixels(compiled, Some(node.id), *original) {
                image = image_values::tightened_layout(image)?;
                image = transition(compiled, Some(node.id), *original, image)?;
            }
            let image = image_values::tightened_layout(image)?;
            image_values::coverage_layout(image)
        }
        EffectGraphNodeKind::GrainSampleBoxes { input, .. } => {
            let mut image = buffers.take_layout(uses, *input, scope, peak, control)?;
            if image_domain_transition_reads_pixels(compiled, Some(node.id), *input) {
                image = image_values::tightened_layout(image)?;
                image = transition(compiled, Some(node.id), *input, image)?;
            }
            let image = image_values::tightened_layout(image)?;
            image_values::coverage_layout(image)
        }
        EffectGraphNodeKind::AuxiliaryEffect { input, op, output_matte, .. } => {
            let mut image = buffers.take_layout(uses, *input, scope, peak, control)?;
            if image_domain_transition_reads_pixels(compiled, Some(node.id), *input) {
                image = image_values::tightened_layout(image)?;
                image = transition(compiled, Some(node.id), *input, image)?;
            }
            let image = image_values::tightened_layout(image)?;
            if *output_matte && matches!(op, EffectRenderOp::SetMatte { .. }) {
                let coverage = image_values::coverage_layout(image)?;
                image_values::with_format(
                    coverage,
                    coverage.format().with_domain(crate::EffectColorDomain::AlphaMask),
                )
            } else if !matches!(
                op,
                EffectRenderOp::Glass { .. }
                    | EffectRenderOp::VectorBlur { .. }
                    | EffectRenderOp::CameraLensBlur { .. }
                    | EffectRenderOp::LightingEffects { .. }
                    | EffectRenderOp::Vegas { .. }
            ) {
                image_values::coverage_layout(image)
            } else {
                Ok(image)
            }
        }
        EffectGraphNodeKind::VideoCollage { input, .. } => {
            let mut image = buffers.take_layout(uses, *input, scope, peak, control)?;
            if image_domain_transition_reads_pixels(compiled, Some(node.id), *input) {
                image = image_values::tightened_layout(image)?;
                image = transition(compiled, Some(node.id), *input, image)?;
            }
            let image = image_values::tightened_layout(image)?;
            image_values::coverage_layout(image)
        }
    }
}
