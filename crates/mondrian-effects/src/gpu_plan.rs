//! Backend-neutral lowering for GPU working-space effect execution.
//!
//! The plan deliberately contains no graphics API objects. It is the contract
//! between effect graph compilation and renderer backends that execute fused
//! point operations over typed floating-point color-domain pixels.

use crate::{
    graph::EffectGraphIdentity, CompiledEffectGraph, CompiledEffectStageBinding, EffectColorDomain,
    EffectExecutionAdmissionError, EffectExecutionContract, EffectExecutionEnvelope,
    EffectExecutionModes, EffectGraphNodeId, EffectGraphNodeKind, EffectProcessingBackend,
    EffectRenderOp, EffectWorkingPrecision,
};
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
};

/// Maximum number of point operations fused into one GPU pass.
pub const MAX_FUSED_GPU_EFFECT_OPS: usize = 16;
const GPU_PLAN_CACHE_ENTRY_OVERHEAD_BYTES: usize = 256;

/// One pointwise operation executable by a working-space GPU backend.
#[derive(Debug, Clone, PartialEq)]
pub enum EffectGpuPointOp {
    /// Exposure, contrast, and saturation adjustment.
    ColorAdjust {
        exposure: f32,
        contrast: f32,
        saturation: f32,
        /// CIE Y coefficients for the authored Sequence working space.
        luminance_coefficients: [f32; 3],
    },
    /// Exposure/offset/gamma grade for the additive Basic Correction dialect.
    ExposureGrade {
        grade: crate::ExposureGrade,
    },
    /// Working-space Bradford white-balance matrix.
    WhiteBalance {
        grade: crate::WhiteBalanceGrade,
    },
    /// Lift/Gamma/Gain/Offset primary correction.
    Primaries {
        grade: crate::PrimariesGrade,
    },
    /// Sampled six-zone scene-linear HDR correction.
    HdrGrading {
        grade: Arc<crate::PreparedHdrGrading>,
    },
    /// ASC CDL v1.2 no-clamp correction.
    AscCdl {
        grade: crate::AscCdlGrade,
    },
    /// ACES 1.3 Reference Gamut Compression.
    GamutCompression {
        grade: crate::GamutCompressionGrade,
    },
    /// Independent HSL compression toward a target color.
    ColorCompressor {
        grade: crate::ColorCompressorGrade,
    },
    /// Per-pixel tone and gamut mapping in the working color space.
    GamutMapping {
        grade: crate::GamutMappingGrade,
    },
    /// Scene-linear highlight chroma reconstruction.
    HighlightRecovery {
        grade: crate::HighlightRecoveryGrade,
    },
    /// Immutable sampled RGB/YRGB and secondary curves.
    ColorCurves {
        curves: Arc<crate::PreparedColorCurves>,
    },
    /// Focal falloff with luminance-based highlight protection.
    VignetteControlled {
        grade: crate::VignetteGrade,
    },
    /// Source-relative radial vignette.
    Vignette {
        intensity: f32,
        feather: f32,
    },
    /// Deterministic monochromatic grain.
    Grain {
        amount: f32,
    },
    /// Inward edge feather without resampling or changing layer geometry.
    CropFeather {
        grade: crate::CropGrade,
    },
    /// Hard source-frame crop using normalized edge insets.
    Crop {
        left: f32,
        top: f32,
        right: f32,
        bottom: f32,
    },
    /// Packed channel-scope inversion with an optional original-image blend.
    ///
    /// `color_mask` and `flags` are the exact flat encoding produced by
    /// [`crate::InvertChannels::gpu_scope`]; `blend_with_original` retains that
    /// fraction of the source pixel (1.0 is the identity).
    Invert {
        color_mask: u32,
        flags: u32,
        blend_with_original: f32,
    },
    /// Unbounded scene-linear rotation, midpoint saturation and additive lightness.
    HueSaturationLightness {
        grade: crate::HslGrade,
    },
    /// Hue, saturation, and lightness adjustment scoped to one authored hue band.
    ///
    /// The grade is carried whole and backends read exact controls through
    /// [`crate::HueSaturationGrade::gpu_controls`], so no backend re-derives them.
    HueSaturation {
        grade: crate::HueSaturationGrade,
    },
    /// Hue-keyed black and white conversion.
    ///
    /// The grade is carried whole and backends read exact controls through
    /// [`crate::BlackAndWhiteGrade::gpu_controls`], so no backend re-derives them.
    /// [`crate::ThresholdGrade`]: the level plus the working-space luminance
    /// coefficients, so no backend re-derives them.
    /// [`crate::PosterizeGrade`]: the level count each channel is snapped to.
    Posterize {
        levels: f32,
    },
    /// Duotone remap carried whole; backends read exact controls through
    /// [`crate::TintGrade::gpu_controls`], so no backend re-derives them.
    Tint {
        grade: crate::TintGrade,
    },
    /// Vibrance: saturation scale weighted by the pixel's own saturation, packed
    /// by [`crate::VibranceGrade::gpu_controls`].
    Vibrance {
        grade: crate::VibranceGrade,
    },
    /// Tritone: a three-colour luminance ramp packed by
    /// [`crate::TritoneGrade::gpu_controls`].
    Tritone {
        grade: crate::TritoneGrade,
    },
    /// Film grain keyed off the integer pixel position.
    Noise {
        grade: crate::NoiseGrade,
    },
    /// Extract: one authored channel mapped through a black and a white point.
    Extract {
        grade: crate::ExtractGrade,
    },
    /// Brightness and contrast: one gain and one offset in the working domain.
    BrightnessContrast {
        grade: crate::BrightnessContrastGrade,
    },
    /// Levels: per-channel input and output points around a gamma.
    Levels {
        grade: crate::LevelsGrade,
    },
    /// Ramp: a two-colour linear or radial gradient over the frame.
    Ramp {
        grade: crate::RampGrade,
    },
    /// Arithmetic: combines the RGB channels with a constant per channel.
    Arithmetic {
        grade: crate::ArithmeticGrade,
    },
    /// Leave color: keeps one authored colour and decolours everything else.
    LeaveColor {
        grade: crate::LeaveColorGrade,
    },
    /// Change to colour: moves one authored colour family towards another.
    ChangeToColor {
        grade: crate::ChangeToColorGrade,
    },
    /// Broadcast safe: pulls the signal back inside the authored IRE amplitude.
    BroadcastSafe {
        grade: crate::BroadcastSafeGrade,
    },
    /// HDR tone mapping: compresses scene-linear values onto the display range.
    HdrToneMapping {
        grade: crate::HdrToneMappingGrade,
    },
    /// Test signals: generates a calibration frame from the pixel position alone.
    TestSignals {
        grade: crate::TestSignalsGrade,
    },
    /// Four-color gradient: blends four authored colours by inverse distance.
    FourColorGradient {
        grade: crate::FourColorGradientGrade,
    },
    /// Checkerboard: paints a pixel-local checker grid with feathered edges.
    Checkerboard {
        grade: crate::CheckerboardGrade,
    },
    /// Cell pattern: paints a pixel-local Worley cell field.
    CellPattern {
        grade: crate::CellPatternGrade,
    },
    /// Fractal: paints an escape-time set with oversampling and a palette.
    Fractal {
        grade: crate::FractalGrade,
    },
    /// Remove color matting: recovers a straight-alpha sample from its matte.
    RemoveColorMatting {
        grade: crate::RemoveColorMattingGrade,
    },
    /// Photo filter: tints the frame with a photographic gel.
    PhotoFilter {
        grade: crate::PhotoFilterGrade,
    },
    /// JPEG damage: quantises and mosaics the frame on an 8-pixel block grid.
    JpegDamage {
        grade: crate::JpegDamageGrade,
    },
    /// Colour map: maps a phase derived from the pixel onto a cyclic palette.
    Colorama {
        grade: crate::ColoramaGrade,
    },
    /// Channel combiner: rewrites the RGBA slots from a source template.
    ChannelCombiner {
        grade: crate::ChannelCombinerGrade,
    },
    /// Grid: paints pixel-local grid lines with feathered edges.
    Grid {
        grade: crate::GridGrade,
    },
    /// Circle and ellipse: paints a pixel-local soft-edged circle.
    CircleEllipse {
        grade: crate::CircleEllipseGrade,
    },
    /// Circle and ellipse v2: homothetic ellipse field on fused point kind 64.
    CircleEllipseV2 {
        grade: crate::CircleEllipseV2Grade,
    },
    /// Fill: paints the whole layer with one colour behind an inset feather ramp.
    Fill {
        grade: crate::FillGrade,
    },
    /// Color balance: shifts the shadow, midtone, and highlight colours apart.
    ColorBalance {
        grade: crate::ColorBalanceGrade,
    },
    /// Spill suppressor: neutralises the backdrop colour that bounced onto the
    /// subject.
    SpillSuppressor {
        grade: crate::SpillSuppressorGrade,
    },
    Threshold {
        level: f32,
        luminance_coefficients: [f32; 3],
    },
    BlackAndWhite {
        grade: crate::BlackAndWhiteGrade,
    },
    /// Channel rewiring with the four packed source tags and the CIE Y
    /// coefficients resolved on the CPU, so the shader never re-derives them.
    ShiftChannels {
        grade: crate::ShiftChannelsGrade,
    },
    ChannelMixer {
        grade: crate::ChannelMixerGrade,
    },
    /// Prepared creative 3D LUT sampled in its explicitly authored processing domain.
    ///
    /// The backend-neutral plan retains the immutable semantic payload only;
    /// device upload, residency, and binding remain renderer-owned.
    Lut3D {
        /// Immutable parsed cube with a precomputed complete semantic fingerprint.
        lut: Arc<crate::PreparedLut3D>,
        /// Blend from the unbounded source RGB to the domain-clamped LUT sample.
        intensity: f32,
        /// Use a square-root coordinate for a cube baked on a quadratic input grid.
        sqrt_input: bool,
        /// Additive authored interpolation, input-domain, and inversion controls.
        options: crate::Lut3DOptions,
    },
    /// CRT scanlines: a coordinate-driven band pattern carried whole, so the
    /// shader reads the exact packed controls and never re-derives them.
    Scanlines {
        grade: crate::ScanlinesGrade,
    },
    /// Light leak: the packed streak controls are carried whole, so the
    /// shader never re-derives the tint or the envelope.
    LightLeak {
        grade: crate::LightLeakGrade,
    },
    /// Color difference key: the packed key colour, partial mattes and mask
    /// controls are carried whole, so the shader never re-derives them.
    ColorDifferenceKey {
        grade: crate::ColorDifferenceKeyGrade,
    },
    /// Cineon converter: the packed direction, points, gamma and highlight
    /// roll-off are carried whole, so the shader never re-derives them.
    CineonConverter {
        grade: crate::CineonConverterGrade,
    },
    /// Chromatic adaptation: the packed cone response matrix and the transfer
    /// tag are carried whole, so the shader never re-derives them.
    ChromaticAdaptation {
        grade: crate::ChromaticAdaptationGrade,
    },
    /// Star burst: the lattice and the star shape are packed into the point
    /// uniform, and the grade carries the integer hash seed.
    StarBurst {
        grade: crate::StarBurstGrade,
    },
    /// Colour space transform: the composed matrix and the transfer tags fill
    /// the point uniform, so the shader never rebuilds the primaries.
    ColorSpaceTransform {
        grade: crate::ColorSpaceTransformGrade,
    },
    /// ACES transform: the packed ACES version, transforms, exposure and tone
    /// controls fill the point uniform, so the shader never rebuilds them.
    AcesTransform {
        grade: crate::AcesTransformGrade,
    },
    /// Light sweep: the beam geometry, intensities, tint and reception mode fill
    /// the point uniform, so the shader never rebuilds them.
    LightSweep {
        grade: crate::LightSweepGrade,
    },
    /// Beam: the endpoints, thicknesses, falloff, tint and highlight fill the
    /// point uniform, so the shader never rebuilds them.
    Beam {
        grade: crate::BeamGrade,
    },
    /// Composite the source over a generated solid.
    SolidComposite {
        grade: crate::SolidCompositeGrade,
    },
    /// Extract the primary channels without sampling an auxiliary raster.
    Calculations {
        grade: crate::CalculationsGrade,
    },
    /// Assign locally authored channels in the fused point pass.
    SetChannels {
        grade: crate::SetChannelsGrade,
    },
    /// Shape: the six packed geometry, outline, mode and colour cells fill the
    /// point uniform, so the shader never rebuilds them.
    Shape {
        grade: crate::ShapeGrade,
    },
    /// Strobe: the flash colour, weight, mode and operator fill the point
    /// uniform; the schedule has already been resolved on the CPU.
    Strobe {
        grade: crate::StrobeGrade,
    },
}

/// Immutable renderer-facing GPU plan for a compiled effect graph.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledEffectGpuPlan {
    operations: Vec<EffectGpuPointOp>,
    node_ids: Arc<[EffectGraphNodeId]>,
    graph_signature: u64,
    graph_fingerprint: [u8; 32],
    source_value: EffectGraphNodeId,
    output_value: EffectGraphNodeId,
    processing_domain: EffectColorDomain,
}

impl CompiledEffectGpuPlan {
    /// Ordered point operations to execute for each source pixel.
    pub fn operations(&self) -> &[EffectGpuPointOp] {
        &self.operations
    }

    /// Exact graph nodes represented by this plan, in execution order.
    pub fn node_ids(&self) -> &[EffectGraphNodeId] {
        &self.node_ids
    }

    /// Signature of the compiled source graph represented by this plan.
    pub fn graph_signature(&self) -> u64 {
        self.graph_signature
    }

    /// Complete pixel-semantic graph fingerprint represented by this plan.
    pub const fn graph_fingerprint(&self) -> [u8; 32] {
        self.graph_fingerprint
    }

    /// Existing graph value consumed by the first GPU operation.
    pub const fn source_value(&self) -> EffectGraphNodeId {
        self.source_value
    }

    /// Graph value produced by the final GPU operation.
    pub const fn output_value(&self) -> EffectGraphNodeId {
        self.output_value
    }

    /// Exact color domain in which the point operations must execute.
    pub fn processing_domain(&self) -> EffectColorDomain {
        self.processing_domain
    }

    /// Whether this plan performs no pixel changes.
    pub fn is_identity(&self) -> bool {
        self.operations.is_empty()
    }
}

/// Stable reason a compiled graph cannot use the fused GPU point path.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EffectGpuPlanBlocker {
    /// The definition-bound program cannot enter this single-frame GPU path.
    #[error(transparent)]
    ExecutionContract(#[from] EffectExecutionAdmissionError),
    /// One selected graph node does not admit the concrete GPU Float32 mode.
    #[error("effect node {node_id:?} does not admit GPU Float32 execution: {admitted:?}")]
    NodeExecutionModeNotAdmitted {
        /// Node rejected by its implementation/Definition intersection.
        node_id: EffectGraphNodeId,
        /// Exact modes retained on the compiled graph.
        admitted: EffectExecutionModes,
    },
    /// The compiled transition graph is not one supported preserving RGB domain.
    #[error("effect graph has unsupported GPU color-domain plan with {transitions} transitions")]
    UnsupportedColorDomainPlan {
        /// Number of explicit RGB-domain transitions in the compiled graph.
        transitions: usize,
    },
    /// A GPU point operation changes its processing domain.
    #[error("effect node {node_id:?} changes GPU processing domain from {input:?} to {output:?}")]
    NonPreservingColorDomain {
        /// Node containing the non-preserving operation.
        node_id: EffectGraphNodeId,
        /// Required input domain.
        input: EffectColorDomain,
        /// Produced output domain.
        output: EffectColorDomain,
    },
    /// One fused point pass cannot execute operations declared in different domains.
    #[error("effect graph mixes GPU processing domains {first:?} and {next:?}")]
    MixedProcessingDomains {
        /// First processing domain in the chain.
        first: EffectColorDomain,
        /// Conflicting later processing domain.
        next: EffectColorDomain,
    },
    /// Data or alpha domains crossed a color edge and cannot be converted.
    #[error("effect graph contains {blockers} invalid color-domain edges")]
    ColorDomainBlocked {
        /// Number of fail-closed domain blockers.
        blockers: usize,
    },
    /// A graph node is not part of a single-source unary chain.
    #[error("effect node {node_id:?} has unsupported GPU topology {kind}")]
    UnsupportedTopology {
        /// Node that introduced the unsupported topology.
        node_id: EffectGraphNodeId,
        /// Stable topology label for diagnostics.
        kind: &'static str,
    },
    /// A unary render operation has no fused working-space implementation.
    #[error("effect node {node_id:?} uses unsupported GPU operation {op}")]
    UnsupportedOperation {
        /// Node containing the operation.
        node_id: EffectGraphNodeId,
        /// Stable operation label for diagnostics.
        op: &'static str,
    },
    /// The graph chain is malformed or does not follow its compiled schedule.
    #[error("effect node {node_id:?} does not consume the preceding GPU chain output")]
    DisconnectedChain {
        /// First disconnected node.
        node_id: EffectGraphNodeId,
    },
    /// The fused pass capacity would be exceeded.
    #[error("effect graph requires {actual} fused operations; maximum is {maximum}")]
    TooManyOperations {
        /// Requested operation count.
        actual: usize,
        /// Backend contract limit.
        maximum: usize,
    },
    /// The graph has no declared output.
    #[error("effect graph has no output node")]
    MissingOutput,
}

/// Lower a compiled graph into a backend-neutral fused GPU point plan.
pub fn lower_effect_graph_to_gpu_plan(
    compiled: &CompiledEffectGraph,
) -> Result<CompiledEffectGpuPlan, EffectGpuPlanBlocker> {
    validate_gpu_execution_contract(compiled)?;
    let nodes = compiled
        .schedule()
        .ordered_nodes
        .iter()
        .copied()
        .filter(|node_id| {
            !matches!(
                compiled.graph().node(*node_id).map(|node| &node.kind),
                Some(EffectGraphNodeKind::Source)
            )
        })
        .collect::<Vec<_>>();
    lower_effect_graph_nodes_to_gpu_plan_inner(compiled, &nodes, true)
}

/// Lower an exact tail of graph values into one fused GPU point plan.
///
/// Unlike whole-graph lowering, this Interface admits each selected node from
/// the exact implementation/Definition mode intersection retained by
/// [`CompiledEffectGraph`]. It is therefore suitable for a CPU-prefix/GPU-tail
/// execution route without pretending that the complete Effect Execution
/// Envelope is homogeneous.
///
/// The selected nodes must form the complete unary tail ending at the compiled
/// graph output. Color-domain transitions are rejected: a future
/// heterogeneous color Adapter must represent those transitions as ordinary
/// graph-value dispatches rather than hiding them inside this point plan.
pub fn lower_effect_graph_nodes_to_gpu_plan(
    compiled: &CompiledEffectGraph,
    node_ids: &[EffectGraphNodeId],
) -> Result<CompiledEffectGpuPlan, EffectGpuPlanBlocker> {
    lower_effect_graph_nodes_to_gpu_plan_inner(compiled, node_ids, false)
}

/// Lower one exact compiled unary graph node into a backend-neutral GPU point
/// plan.
///
/// This Interface is used by graph-value GPU DAG execution, where a node can
/// sit on a branch and therefore is not necessarily part of the unique tail
/// ending at the graph output. The returned plan preserves the semantic input
/// and output value identities from the unique [`CompiledEffectGraph`]; it
/// does not create another graph or infer connectivity.
pub fn lower_effect_graph_node_to_gpu_point_plan(
    compiled: &CompiledEffectGraph,
    node_id: EffectGraphNodeId,
) -> Result<CompiledEffectGpuPlan, EffectGpuPlanBlocker> {
    if !compiled.domain_plan().blockers.is_empty() {
        return Err(EffectGpuPlanBlocker::ColorDomainBlocked {
            blockers: compiled.domain_plan().blockers.len(),
        });
    }
    if !compiled.domain_plan().transitions.is_empty() {
        return Err(EffectGpuPlanBlocker::UnsupportedColorDomainPlan {
            transitions: compiled.domain_plan().transitions.len(),
        });
    }
    let node = compiled
        .graph()
        .node(node_id)
        .ok_or(EffectGpuPlanBlocker::DisconnectedChain { node_id })?;
    let admitted = compiled.node_execution_modes(node_id).unwrap_or(EffectExecutionModes::NONE);
    if !admitted.contains(
        EffectProcessingBackend::Gpu,
        EffectWorkingPrecision::Float32,
    ) {
        return Err(EffectGpuPlanBlocker::NodeExecutionModeNotAdmitted { node_id, admitted });
    }
    let (source_value, op, processing_domain) = match &node.kind {
        EffectGraphNodeKind::UnaryEffect { input, op } => (
            *input,
            lower_point_op(node_id, op)?,
            EffectColorDomain::SceneLinearRgb,
        ),
        EffectGraphNodeKind::DomainEffect { input, op, domain_contract } => {
            if domain_contract.input != domain_contract.output {
                return Err(EffectGpuPlanBlocker::NonPreservingColorDomain {
                    node_id,
                    input: domain_contract.input,
                    output: domain_contract.output,
                });
            }
            (*input, lower_point_op(node_id, op)?, domain_contract.input)
        }
        kind => {
            return Err(EffectGpuPlanBlocker::UnsupportedTopology {
                node_id,
                kind: node_kind_name(kind),
            });
        }
    };
    Ok(CompiledEffectGpuPlan {
        operations: vec![op],
        node_ids: Arc::from([node_id]),
        graph_signature: compiled.signature_hash(),
        graph_fingerprint: compiled.semantic_fingerprint(),
        source_value,
        output_value: node_id,
        processing_domain,
    })
}

fn lower_effect_graph_nodes_to_gpu_plan_inner(
    compiled: &CompiledEffectGraph,
    node_ids: &[EffectGraphNodeId],
    allow_whole_graph_domain_boundaries: bool,
) -> Result<CompiledEffectGpuPlan, EffectGpuPlanBlocker> {
    let output = compiled.graph().output.ok_or(EffectGpuPlanBlocker::MissingOutput)?;
    if !compiled.domain_plan().blockers.is_empty() {
        return Err(EffectGpuPlanBlocker::ColorDomainBlocked {
            blockers: compiled.domain_plan().blockers.len(),
        });
    }
    if !allow_whole_graph_domain_boundaries && !compiled.domain_plan().transitions.is_empty() {
        return Err(EffectGpuPlanBlocker::UnsupportedColorDomainPlan {
            transitions: compiled.domain_plan().transitions.len(),
        });
    }

    let scheduled_values = compiled
        .schedule()
        .ordered_nodes
        .iter()
        .copied()
        .filter(|node_id| {
            !matches!(
                compiled.graph().node(*node_id).map(|node| &node.kind),
                Some(EffectGraphNodeKind::Source)
            )
        })
        .collect::<Vec<_>>();
    if node_ids.len() > scheduled_values.len()
        || &scheduled_values[scheduled_values.len().saturating_sub(node_ids.len())..] != node_ids
    {
        return Err(EffectGpuPlanBlocker::DisconnectedChain {
            node_id: node_ids.first().copied().unwrap_or(output),
        });
    }

    let mut source_value = output;
    let mut previous = None;
    let mut operations = Vec::new();
    let mut processing_domain = None;
    for (index, node_id) in node_ids.iter().enumerate() {
        let Some(node) = compiled.graph().node(*node_id) else {
            return Err(EffectGpuPlanBlocker::DisconnectedChain { node_id: *node_id });
        };
        let admitted =
            compiled.node_execution_modes(*node_id).unwrap_or(EffectExecutionModes::NONE);
        if !admitted.contains(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32,
        ) {
            return Err(EffectGpuPlanBlocker::NodeExecutionModeNotAdmitted {
                node_id: *node_id,
                admitted,
            });
        }
        match &node.kind {
            EffectGraphNodeKind::UnaryEffect { input, op } => {
                if index == 0 {
                    source_value = *input;
                    previous = Some(*input);
                }
                if Some(*input) != previous {
                    return Err(EffectGpuPlanBlocker::DisconnectedChain { node_id: *node_id });
                }
                merge_processing_domain(&mut processing_domain, EffectColorDomain::SceneLinearRgb)?;
                operations.push(lower_point_op(*node_id, op)?);
                if operations.len() > MAX_FUSED_GPU_EFFECT_OPS {
                    return Err(EffectGpuPlanBlocker::TooManyOperations {
                        actual: operations.len(),
                        maximum: MAX_FUSED_GPU_EFFECT_OPS,
                    });
                }
            }
            EffectGraphNodeKind::DomainEffect { input, op, domain_contract } => {
                if index == 0 {
                    source_value = *input;
                    previous = Some(*input);
                }
                if Some(*input) != previous {
                    return Err(EffectGpuPlanBlocker::DisconnectedChain { node_id: *node_id });
                }
                if domain_contract.input != domain_contract.output {
                    return Err(EffectGpuPlanBlocker::NonPreservingColorDomain {
                        node_id: *node_id,
                        input: domain_contract.input,
                        output: domain_contract.output,
                    });
                }
                merge_processing_domain(&mut processing_domain, domain_contract.input)?;
                operations.push(lower_point_op(*node_id, op)?);
                if operations.len() > MAX_FUSED_GPU_EFFECT_OPS {
                    return Err(EffectGpuPlanBlocker::TooManyOperations {
                        actual: operations.len(),
                        maximum: MAX_FUSED_GPU_EFFECT_OPS,
                    });
                }
            }
            kind => {
                return Err(EffectGpuPlanBlocker::UnsupportedTopology {
                    node_id: *node_id,
                    kind: node_kind_name(kind),
                });
            }
        }
        previous = Some(*node_id);
    }
    if node_ids.is_empty() {
        let identity_source = compiled
            .schedule()
            .ordered_nodes
            .iter()
            .copied()
            .find(|node_id| {
                matches!(
                    compiled.graph().node(*node_id).map(|node| &node.kind),
                    Some(EffectGraphNodeKind::Source)
                )
            })
            .ok_or(EffectGpuPlanBlocker::DisconnectedChain { node_id: output })?;
        if identity_source != output {
            return Err(EffectGpuPlanBlocker::DisconnectedChain { node_id: output });
        }
        source_value = identity_source;
        previous = Some(identity_source);
    }
    if previous != Some(output) {
        return Err(EffectGpuPlanBlocker::DisconnectedChain { node_id: output });
    }
    let processing_domain = processing_domain.unwrap_or(EffectColorDomain::SceneLinearRgb);
    let transitions_match = if !allow_whole_graph_domain_boundaries
        || processing_domain == EffectColorDomain::SceneLinearRgb
    {
        compiled.domain_plan().transitions.is_empty()
    } else {
        compiled.domain_plan().transitions.len() == 2
            && compiled.domain_plan().transitions.iter().any(|transition| {
                transition.from == EffectColorDomain::SceneLinearRgb
                    && transition.to == processing_domain
            })
            && compiled.domain_plan().transitions.iter().any(|transition| {
                transition.from == processing_domain
                    && transition.to == EffectColorDomain::SceneLinearRgb
            })
    };
    if !transitions_match {
        return Err(EffectGpuPlanBlocker::UnsupportedColorDomainPlan {
            transitions: compiled.domain_plan().transitions.len(),
        });
    }
    Ok(CompiledEffectGpuPlan {
        operations,
        node_ids: Arc::from(node_ids),
        graph_signature: compiled.signature_hash(),
        graph_fingerprint: compiled.semantic_fingerprint(),
        source_value,
        output_value: output,
        processing_domain,
    })
}

pub(crate) fn merge_processing_domain(
    current: &mut Option<EffectColorDomain>,
    next: EffectColorDomain,
) -> Result<(), EffectGpuPlanBlocker> {
    match *current {
        Some(first) if first != next => {
            Err(EffectGpuPlanBlocker::MixedProcessingDomains { first, next })
        }
        Some(_) => Ok(()),
        None => {
            *current = Some(next);
            Ok(())
        }
    }
}

/// Return a Session-owned cached GPU plan for a compiled effect graph.
///
/// Both successful plans and deterministic lowering blockers are cached by the
/// compiled graph identity, preventing repeated plan allocation and repeated
/// blocker traversal during one Preview or Export lifetime. The compact graph
/// signature remains diagnostic metadata and is never equality authority.
///
/// The caller must supply its exclusive execution Session. There is no
/// process-global GPU-plan cache.
pub fn get_or_lower_effect_graph_to_gpu_plan(
    session: &mut crate::execution_session::EffectExecutionSession,
    compiled: &CompiledEffectGraph,
) -> Result<Arc<CompiledEffectGpuPlan>, EffectGpuPlanBlocker> {
    session.get_or_lower_gpu_plan(compiled)
}

fn validate_gpu_execution_contract(
    compiled: &CompiledEffectGraph,
) -> Result<(), EffectGpuPlanBlocker> {
    compiled.execution_envelope().admit_single_frame_backend(
        EffectProcessingBackend::Gpu,
        EffectWorkingPrecision::Float32,
    )?;
    Ok(())
}

#[derive(Debug, Clone)]
struct CachedEffectGpuPlan {
    result: Result<Arc<CompiledEffectGpuPlan>, EffectGpuPlanBlocker>,
    retained_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct EffectGpuPlanCacheKey {
    graph_identity: EffectGraphIdentity,
    execution_envelope: EffectExecutionEnvelope,
    stage_bindings: Arc<[CompiledEffectStageBinding]>,
}

impl EffectGpuPlanCacheKey {
    fn from_compiled(compiled: &CompiledEffectGraph) -> Self {
        Self {
            graph_identity: compiled.identity().clone(),
            execution_envelope: compiled.execution_envelope().clone(),
            // Snapshot/author placement authorizes upstream input selection,
            // not GPU lowering. Keep execution evidence in this semantic key
            // without splitting equivalent plans by their author positions.
            stage_bindings: compiled
                .stage_bindings()
                .iter()
                .cloned()
                .map(|binding| binding.with_origin(None))
                .collect(),
        }
    }

    fn retained_bytes_estimate(&self) -> usize {
        self.graph_identity
            .retained_bytes_estimate()
            .saturating_add(std::mem::size_of::<EffectExecutionEnvelope>())
            .saturating_add(
                self.execution_envelope
                    .stages()
                    .len()
                    .saturating_mul(std::mem::size_of::<EffectExecutionContract>()),
            )
            .saturating_add(
                self.stage_bindings
                    .len()
                    .saturating_mul(std::mem::size_of::<CompiledEffectStageBinding>()),
            )
            .saturating_add(
                self.stage_bindings
                    .iter()
                    .map(CompiledEffectStageBinding::heap_bytes_estimate)
                    .fold(0_usize, usize::saturating_add),
            )
            .saturating_add(std::mem::size_of::<usize>().saturating_mul(3))
    }
}

/// Bounded GPU-plan residency owned by one [`crate::EffectExecutionSession`].
#[derive(Debug)]
pub(crate) struct EffectGpuPlanCache {
    max_entries: usize,
    max_bytes: usize,
    total_bytes: usize,
    entries: HashMap<EffectGpuPlanCacheKey, CachedEffectGpuPlan>,
    lru: VecDeque<EffectGpuPlanCacheKey>,
}

impl EffectGpuPlanCache {
    pub(crate) fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            max_entries,
            max_bytes,
            total_bytes: 0,
            entries: HashMap::new(),
            lru: VecDeque::new(),
        }
    }

    pub(crate) fn get_or_lower(
        &mut self,
        compiled: &CompiledEffectGraph,
    ) -> Result<Arc<CompiledEffectGpuPlan>, EffectGpuPlanBlocker> {
        let key = EffectGpuPlanCacheKey::from_compiled(compiled);
        if let Some(result) = self.entries.get(&key).map(|entry| entry.result.clone()) {
            self.touch(&key);
            return result;
        }

        let lowered = lower_effect_graph_to_gpu_plan(compiled).map(Arc::new);
        self.insert(key, lowered.clone());
        lowered
    }

    fn insert(
        &mut self,
        key: EffectGpuPlanCacheKey,
        result: Result<Arc<CompiledEffectGpuPlan>, EffectGpuPlanBlocker>,
    ) {
        let retained_bytes = gpu_plan_cache_entry_bytes(&key, &result);
        if self.max_entries == 0 || retained_bytes > self.max_bytes {
            return;
        }
        if let Some(previous) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(previous.retained_bytes);
            self.remove_from_lru(&key);
        }
        self.total_bytes = self.total_bytes.saturating_add(retained_bytes);
        self.entries.insert(key.clone(), CachedEffectGpuPlan { result, retained_bytes });
        self.touch(&key);
        self.trim();
    }

    pub(crate) fn reconfigure(&mut self, max_entries: usize, max_bytes: usize) {
        self.max_entries = max_entries;
        self.max_bytes = max_bytes;
        self.trim();
    }

    pub(crate) fn entries(&self) -> usize {
        self.entries.len()
    }

    pub(crate) const fn bytes(&self) -> usize {
        self.total_bytes
    }

    fn trim(&mut self) {
        while self.entries.len() > self.max_entries || self.total_bytes > self.max_bytes {
            if let Some(evicted) = self.lru.pop_front() {
                if let Some(entry) = self.entries.remove(&evicted) {
                    self.total_bytes = self.total_bytes.saturating_sub(entry.retained_bytes);
                }
            } else {
                break;
            }
        }
    }

    fn touch(&mut self, key: &EffectGpuPlanCacheKey) {
        self.remove_from_lru(key);
        self.lru.push_back(key.clone());
    }

    fn remove_from_lru(&mut self, key: &EffectGpuPlanCacheKey) {
        if let Some(index) = self.lru.iter().position(|entry| entry == key) {
            self.lru.remove(index);
        }
    }
}

fn gpu_plan_cache_entry_bytes(
    key: &EffectGpuPlanCacheKey,
    result: &Result<Arc<CompiledEffectGpuPlan>, EffectGpuPlanBlocker>,
) -> usize {
    let result_bytes = match result {
        Ok(plan) => std::mem::size_of::<CompiledEffectGpuPlan>()
            .saturating_add(
                plan.operations
                    .capacity()
                    .saturating_mul(std::mem::size_of::<EffectGpuPointOp>()),
            )
            .saturating_add(
                plan.node_ids.len().saturating_mul(std::mem::size_of::<EffectGraphNodeId>()),
            )
            .saturating_add(plan.operations.iter().fold(0_usize, |total, operation| {
                let retained = match operation {
                    EffectGpuPointOp::Lut3D { lut, .. } => lut.retained_bytes_estimate(),
                    EffectGpuPointOp::HdrGrading { grade } => grade.retained_bytes_estimate(),
                    _ => 0,
                };
                total.saturating_add(retained)
            }))
            .saturating_add(std::mem::size_of::<usize>().saturating_mul(2)),
        Err(_) => std::mem::size_of::<EffectGpuPlanBlocker>(),
    };
    GPU_PLAN_CACHE_ENTRY_OVERHEAD_BYTES
        .saturating_add(key.retained_bytes_estimate())
        .saturating_add(result_bytes)
}

pub(crate) fn lower_point_op(
    node_id: EffectGraphNodeId,
    op: &EffectRenderOp,
) -> Result<EffectGpuPointOp, EffectGpuPlanBlocker> {
    match op {
        EffectRenderOp::ColorAdjust {
            exposure,
            contrast,
            saturation,
            working_color_space,
        } => Ok(EffectGpuPointOp::ColorAdjust {
            exposure: *exposure,
            contrast: *contrast,
            saturation: *saturation,
            luminance_coefficients: working_color_space.luminance_coefficients(),
        }),
        EffectRenderOp::ExposureGrade { grade } => {
            Ok(EffectGpuPointOp::ExposureGrade { grade: *grade })
        }
        EffectRenderOp::WhiteBalance { grade } => {
            Ok(EffectGpuPointOp::WhiteBalance { grade: *grade })
        }
        EffectRenderOp::WhiteBalanceWorkbook { grade } => {
            Ok(EffectGpuPointOp::WhiteBalance { grade: grade.correction() })
        }
        EffectRenderOp::Primaries { grade } => Ok(EffectGpuPointOp::Primaries { grade: *grade }),
        EffectRenderOp::HdrGrading { grade } => {
            Ok(EffectGpuPointOp::HdrGrading { grade: Arc::clone(grade) })
        }
        EffectRenderOp::AscCdl { grade } => Ok(EffectGpuPointOp::AscCdl { grade: *grade }),
        EffectRenderOp::GamutCompression { grade } => {
            Ok(EffectGpuPointOp::GamutCompression { grade: *grade })
        }
        EffectRenderOp::ColorCompressor { grade } => {
            Ok(EffectGpuPointOp::ColorCompressor { grade: *grade })
        }
        EffectRenderOp::GamutMapping { grade } => {
            Ok(EffectGpuPointOp::GamutMapping { grade: *grade })
        }
        EffectRenderOp::HighlightRecovery { grade } => {
            Ok(EffectGpuPointOp::HighlightRecovery { grade: *grade })
        }
        EffectRenderOp::ColorCurves { curves } => {
            Ok(EffectGpuPointOp::ColorCurves { curves: Arc::clone(curves) })
        }
        EffectRenderOp::Vignette { intensity, feather } => {
            Ok(EffectGpuPointOp::Vignette { intensity: *intensity, feather: *feather })
        }
        EffectRenderOp::VignetteControlled { grade } => {
            Ok(EffectGpuPointOp::VignetteControlled { grade: grade.grade() })
        }
        EffectRenderOp::Grain { amount } => Ok(EffectGpuPointOp::Grain { amount: *amount }),
        EffectRenderOp::CropControlled { grade } if !grade.zoom() => {
            Ok(EffectGpuPointOp::CropFeather { grade: *grade })
        }
        EffectRenderOp::Crop { left, top, right, bottom } => Ok(EffectGpuPointOp::Crop {
            left: *left,
            top: *top,
            right: *right,
            bottom: *bottom,
        }),
        EffectRenderOp::Lut3D { lut, intensity, options } => Ok(EffectGpuPointOp::Lut3D {
            lut: Arc::clone(lut),
            intensity: *intensity,
            sqrt_input: false,
            options: *options,
        }),
        EffectRenderOp::ColorProfileConverter { lut, sqrt_input } => Ok(EffectGpuPointOp::Lut3D {
            lut: Arc::clone(lut),
            intensity: 1.0,
            sqrt_input: *sqrt_input,
            options: crate::Lut3DOptions::default(),
        }),
        EffectRenderOp::HueSaturationLightness { grade } => {
            Ok(EffectGpuPointOp::HueSaturationLightness { grade: *grade })
        }
        EffectRenderOp::HueSaturation { grade } => {
            Ok(EffectGpuPointOp::HueSaturation { grade: *grade })
        }
        EffectRenderOp::Posterize { grade } => {
            Ok(EffectGpuPointOp::Posterize { levels: grade.levels() as f32 })
        }
        EffectRenderOp::Noise { grade } => Ok(EffectGpuPointOp::Noise { grade: *grade }),
        EffectRenderOp::Extract { grade } => Ok(EffectGpuPointOp::Extract { grade: *grade }),
        EffectRenderOp::BrightnessContrast { grade } => {
            Ok(EffectGpuPointOp::BrightnessContrast { grade: *grade })
        }
        EffectRenderOp::Levels { grade } => Ok(EffectGpuPointOp::Levels { grade: *grade }),
        EffectRenderOp::Ramp { grade } => Ok(EffectGpuPointOp::Ramp { grade: *grade }),
        EffectRenderOp::Arithmetic { grade } => Ok(EffectGpuPointOp::Arithmetic { grade: *grade }),
        EffectRenderOp::LeaveColor { grade } => Ok(EffectGpuPointOp::LeaveColor { grade: *grade }),
        EffectRenderOp::ChangeToColor { grade } => {
            Ok(EffectGpuPointOp::ChangeToColor { grade: *grade })
        }
        EffectRenderOp::BroadcastSafe { grade } => {
            Ok(EffectGpuPointOp::BroadcastSafe { grade: *grade })
        }
        EffectRenderOp::HdrToneMapping { grade } => {
            Ok(EffectGpuPointOp::HdrToneMapping { grade: *grade })
        }
        EffectRenderOp::TestSignals { grade } => {
            Ok(EffectGpuPointOp::TestSignals { grade: *grade })
        }
        EffectRenderOp::FourColorGradient { grade } => {
            Ok(EffectGpuPointOp::FourColorGradient { grade: *grade })
        }
        EffectRenderOp::Checkerboard { grade } => {
            Ok(EffectGpuPointOp::Checkerboard { grade: *grade })
        }
        EffectRenderOp::CellPattern { grade } => {
            Ok(EffectGpuPointOp::CellPattern { grade: *grade })
        }
        EffectRenderOp::Fractal { grade } => Ok(EffectGpuPointOp::Fractal { grade: *grade }),
        EffectRenderOp::RemoveColorMatting { grade } => {
            Ok(EffectGpuPointOp::RemoveColorMatting { grade: *grade })
        }
        EffectRenderOp::PhotoFilter { grade } => {
            Ok(EffectGpuPointOp::PhotoFilter { grade: *grade })
        }
        EffectRenderOp::JpegDamage { grade } => Ok(EffectGpuPointOp::JpegDamage { grade: *grade }),
        EffectRenderOp::Colorama { grade } => Ok(EffectGpuPointOp::Colorama { grade: *grade }),
        EffectRenderOp::ChannelCombiner { grade } => {
            Ok(EffectGpuPointOp::ChannelCombiner { grade: *grade })
        }
        EffectRenderOp::Scanlines { grade } => Ok(EffectGpuPointOp::Scanlines { grade: *grade }),
        EffectRenderOp::LightLeak { grade } => Ok(EffectGpuPointOp::LightLeak { grade: *grade }),
        EffectRenderOp::ColorDifferenceKey { grade } => {
            Ok(EffectGpuPointOp::ColorDifferenceKey { grade: *grade })
        }
        EffectRenderOp::CineonConverter { grade } => {
            Ok(EffectGpuPointOp::CineonConverter { grade: *grade })
        }
        EffectRenderOp::ChromaticAdaptation { grade } => {
            Ok(EffectGpuPointOp::ChromaticAdaptation { grade: *grade })
        }
        EffectRenderOp::StarBurst { grade } => Ok(EffectGpuPointOp::StarBurst { grade: *grade }),
        EffectRenderOp::ColorSpaceTransform { grade } => {
            Ok(EffectGpuPointOp::ColorSpaceTransform { grade: *grade })
        }
        EffectRenderOp::AcesTransform { grade } => {
            Ok(EffectGpuPointOp::AcesTransform { grade: *grade })
        }
        EffectRenderOp::LightSweep { grade } => Ok(EffectGpuPointOp::LightSweep { grade: *grade }),
        EffectRenderOp::Shape { grade } => Ok(EffectGpuPointOp::Shape { grade: *grade }),
        EffectRenderOp::SolidComposite { grade } => {
            Ok(EffectGpuPointOp::SolidComposite { grade: *grade })
        }
        EffectRenderOp::SetChannels { grade } => {
            Ok(EffectGpuPointOp::SetChannels { grade: *grade })
        }
        EffectRenderOp::Calculations { grade } => {
            Ok(EffectGpuPointOp::Calculations { grade: *grade })
        }
        EffectRenderOp::Beam { grade } => Ok(EffectGpuPointOp::Beam { grade: *grade }),
        EffectRenderOp::Strobe { grade } => Ok(EffectGpuPointOp::Strobe { grade: *grade }),
        EffectRenderOp::Grid { grade } => Ok(EffectGpuPointOp::Grid { grade: *grade }),
        EffectRenderOp::CircleEllipse { grade } => {
            Ok(EffectGpuPointOp::CircleEllipse { grade: *grade })
        }
        EffectRenderOp::CircleEllipseV2 { grade } => {
            Ok(EffectGpuPointOp::CircleEllipseV2 { grade: *grade })
        }
        EffectRenderOp::Fill { grade } => Ok(EffectGpuPointOp::Fill { grade: *grade }),
        EffectRenderOp::ColorBalance { grade } => {
            Ok(EffectGpuPointOp::ColorBalance { grade: *grade })
        }
        EffectRenderOp::SpillSuppressor { grade } => {
            Ok(EffectGpuPointOp::SpillSuppressor { grade: *grade })
        }
        EffectRenderOp::Threshold { grade } => Ok(EffectGpuPointOp::Threshold {
            level: grade.level(),
            luminance_coefficients: grade.luminance_coefficients(),
        }),
        EffectRenderOp::Tint { grade } => Ok(EffectGpuPointOp::Tint { grade: *grade }),
        EffectRenderOp::Vibrance { grade } => Ok(EffectGpuPointOp::Vibrance { grade: *grade }),
        EffectRenderOp::Tritone { grade } => Ok(EffectGpuPointOp::Tritone { grade: *grade }),
        EffectRenderOp::BlackAndWhite { grade } => {
            Ok(EffectGpuPointOp::BlackAndWhite { grade: *grade })
        }
        EffectRenderOp::ChannelMixer { grade } => {
            Ok(EffectGpuPointOp::ChannelMixer { grade: *grade })
        }
        EffectRenderOp::ShiftChannels { grade } => {
            Ok(EffectGpuPointOp::ShiftChannels { grade: *grade })
        }
        EffectRenderOp::Invert { channels, blend_with_original } => {
            let (color_mask, flags) = channels.gpu_scope();
            Ok(EffectGpuPointOp::Invert {
                color_mask,
                flags,
                blend_with_original: *blend_with_original,
            })
        }
        unsupported => Err(EffectGpuPlanBlocker::UnsupportedOperation {
            node_id,
            op: operation_name(unsupported),
        }),
    }
}

pub(crate) fn node_kind_name(kind: &EffectGraphNodeKind) -> &'static str {
    match kind {
        EffectGraphNodeKind::Source => "source",
        EffectGraphNodeKind::CustomSource { .. } => "custom_source",
        EffectGraphNodeKind::UnaryEffect { .. } => "unary",
        EffectGraphNodeKind::DomainEffect { .. } => "domain_effect",
        EffectGraphNodeKind::Blend { .. } => "blend",
        EffectGraphNodeKind::Mask { .. } => "mask",
        EffectGraphNodeKind::MaskSource { .. } => "mask_source",
        EffectGraphNodeKind::MaskCombine { .. } => "mask_combine",
        EffectGraphNodeKind::MatteMix { .. } => "matte_mix",
        EffectGraphNodeKind::PreviewWindow { .. } => "preview_window",
        EffectGraphNodeKind::GrainSampleBoxes { .. } => "grain_sample_boxes",
        EffectGraphNodeKind::MultiInput { .. } => "multi_input",
        EffectGraphNodeKind::ExternalInput { .. } => "external_input",
        EffectGraphNodeKind::AuxiliaryEffect { .. } => "auxiliary_effect",
        EffectGraphNodeKind::VideoCollage { .. } => "video_collage",
    }
}

pub(crate) fn operation_name(op: &EffectRenderOp) -> &'static str {
    match op {
        EffectRenderOp::ColorAdjust { .. } => "color_adjust",
        EffectRenderOp::ExposureGrade { .. } => "exposure_grade",
        EffectRenderOp::WhiteBalance { .. } => "white_balance",
        EffectRenderOp::WhiteBalanceWorkbook { .. } => "white_balance_workbook",
        EffectRenderOp::Primaries { .. } => "primaries",
        EffectRenderOp::HdrGrading { .. } => "hdr_grading",
        EffectRenderOp::AscCdl { .. } => "asc_cdl",
        EffectRenderOp::GamutCompression { .. } => "gamut_compression",
        // CMT-08 Gamut Limiter v2 is CPU-only: there is no
        // `EffectGpuPointOp::GamutLimiter` variant and no spatial pass. Lowering
        // reaches the typed `UnsupportedOperation` blocker below.
        EffectRenderOp::GamutLimiter { .. } => "gamut_limiter",
        EffectRenderOp::HighlightRecovery { .. } => "highlight_recovery",
        // COL-14 Shadow/Highlight Stage A v2 is CPU-only: there is no
        // `EffectGpuPointOp::ShadowHighlight` variant and no spatial pass.
        // Lowering reaches the typed `UnsupportedOperation` blocker below.
        EffectRenderOp::ShadowHighlight { .. } => "shadow_highlight",
        EffectRenderOp::ShadowHighlightTemporal { .. } => "shadow_highlight_temporal",
        EffectRenderOp::ColorCompressor { .. } => "color_compressor",
        EffectRenderOp::GamutMapping { .. } => "gamut_mapping",
        // COL-01 Lumetri Color is CPU-only: there is no
        // `EffectGpuPointOp::LumetriColor` variant and no spatial pass.
        // Lowering reaches the typed `UnsupportedOperation` blocker below.
        EffectRenderOp::LumetriColor { .. } => "lumetri_color",
        EffectRenderOp::ColorCurves { .. } => "color_curves",
        EffectRenderOp::HueSaturationLightness { .. } => "hue_saturation_lightness",
        EffectRenderOp::ChromaKey { .. } => "chroma_key",
        EffectRenderOp::ChromaKeyWorkbook { .. } => "chroma_key_workbook",
        EffectRenderOp::LumaKeyMatte { .. } => "luma_key_matte",
        EffectRenderOp::Qualifier { .. } => "qualifier",
        // KEY-14 Stage-A/B HSL Keyer is CPU-only: there is no
        // `EffectGpuPointOp::QualifierKeyer` variant and no spatial pass.
        // Lowering reaches the typed `UnsupportedOperation` blocker below.
        // Legacy `Qualifier` keeps its GPU lane.
        EffectRenderOp::QualifierKeyer { .. } => "qualifier_keyer",
        // COL-09 Stage A Three-Way Color is CPU-only: there is no
        // `EffectGpuPointOp::ThreeWayColor` variant and no spatial pass.
        // Lowering reaches the typed `UnsupportedOperation` blocker below.
        // Legacy `Primaries` keeps its GPU lane.
        EffectRenderOp::ThreeWayColor { .. } => "three_way_color",
        EffectRenderOp::MattePreview { .. } => "matte_preview",
        EffectRenderOp::GaussianBlur { .. } => "gaussian_blur",
        EffectRenderOp::GaussianBlurControlled { .. } => "gaussian_blur_controlled",
        EffectRenderOp::Sharpen { .. } => "sharpen",
        EffectRenderOp::Vignette { .. } => "vignette",
        EffectRenderOp::VignetteControlled { .. } => "vignette_controlled",
        EffectRenderOp::ChromaticAberration { .. } => "chromatic_aberration",
        // Prism Blur v2 is CPU-only: no GPU point lowering (there is no
        // `EffectGpuPointOp::PrismBlur` variant and no spatial pass). Lowering
        // reaches the typed `UnsupportedOperation` blocker below.
        EffectRenderOp::PrismBlur { .. } => "prism_blur",
        EffectRenderOp::Grain { .. } => "grain",
        // FLM-01 Stage A Film Grain v2 is CPU-only: there is no
        // `EffectGpuPointOp::FilmGrain` variant and no spatial pass. Lowering
        // reaches the typed `UnsupportedOperation` blocker below.
        EffectRenderOp::FilmGrain { .. } => "film_grain",
        EffectRenderOp::Invert { .. } => "invert",
        EffectRenderOp::BoxBlur { .. } => "box_blur",
        EffectRenderOp::HueSaturation { .. } => "hue_saturation",
        EffectRenderOp::BlackAndWhite { .. } => "black_and_white",
        EffectRenderOp::ShiftChannels { .. } => "shift_channels",
        EffectRenderOp::DirectionalBlur { .. } => "directional_blur",
        EffectRenderOp::ChannelMixer { .. } => "channel_mixer",
        EffectRenderOp::FindEdges { .. } => "find_edges",
        EffectRenderOp::Threshold { .. } => "threshold",
        EffectRenderOp::Mosaic { .. } => "mosaic",
        EffectRenderOp::Posterize { .. } => "posterize",
        EffectRenderOp::Tint { .. } => "tint",
        EffectRenderOp::Vibrance { .. } => "vibrance",
        EffectRenderOp::Tritone { .. } => "tritone",
        EffectRenderOp::RadialBlur { .. } => "radial_blur",
        EffectRenderOp::Mirror { .. } => "mirror",
        EffectRenderOp::PolarCoordinates { .. } => "polar_coordinates",
        EffectRenderOp::Flip { .. } => "flip",
        EffectRenderOp::Ripple { .. } => "ripple",
        EffectRenderOp::WaveWarp { .. } => "wave_warp",
        EffectRenderOp::Transform { .. } => "transform",
        EffectRenderOp::StabilizationWarp { .. } => "stabilization_warp",
        EffectRenderOp::CornerPin { .. } => "corner_pin",
        EffectRenderOp::TurbulentDisplace { .. } => "turbulent_displace",
        EffectRenderOp::Deband { .. } => "deband",
        EffectRenderOp::Glow { .. } => "glow",
        EffectRenderOp::FractalNoise { .. } => "fractal_noise",
        EffectRenderOp::Keylight { .. } => "keylight",
        EffectRenderOp::MatteRefine { .. } => "matte_refine",
        EffectRenderOp::Choker { .. } => "choker",
        EffectRenderOp::Minimax { .. } => "minimax",
        EffectRenderOp::Ramp { .. } => "ramp",
        EffectRenderOp::Arithmetic { .. } => "arithmetic",
        EffectRenderOp::LeaveColor { .. } => "leave_color",
        EffectRenderOp::ChangeToColor { .. } => "change_to_color",
        EffectRenderOp::BroadcastSafe { .. } => "broadcast_safe",
        EffectRenderOp::HdrToneMapping { .. } => "hdr_tone_mapping",
        EffectRenderOp::TestSignals { .. } => "test_signals",
        EffectRenderOp::FourColorGradient { .. } => "four_color_gradient",
        EffectRenderOp::Checkerboard { .. } => "checkerboard",
        EffectRenderOp::CellPattern { .. } => "cell_pattern",
        EffectRenderOp::Fractal { .. } => "fractal",
        EffectRenderOp::RemoveColorMatting { .. } => "remove_color_matting",
        EffectRenderOp::PhotoFilter { .. } => "photo_filter",
        EffectRenderOp::Equalize { .. } => "equalize",
        EffectRenderOp::AutoCorrect { .. } => "auto_correct",
        EffectRenderOp::AutoCorrectTemporal { .. } => "auto_correct_temporal",
        EffectRenderOp::PaintBucket { .. } => "paint_bucket",
        EffectRenderOp::PixelPolly { .. } => "pixel_polly",
        EffectRenderOp::BallAction { .. } => "ball_action",
        EffectRenderOp::Plasma { .. } => "plasma",
        EffectRenderOp::Vegas { .. } => "vegas",
        EffectRenderOp::JpegDamage { .. } => "jpeg_damage",
        EffectRenderOp::Colorama { .. } => "colorama",
        EffectRenderOp::ChannelCombiner { .. } => "channel_combiner",
        EffectRenderOp::Grid { .. } => "grid",
        EffectRenderOp::CircleEllipse { .. } => "circle_ellipse",
        EffectRenderOp::CircleEllipseV2 { .. } => "circle_ellipse_v2",
        EffectRenderOp::Fill { .. } => "fill",
        EffectRenderOp::ColorBalance { .. } => "color_balance",
        EffectRenderOp::SpillSuppressor { .. } => "spill_suppressor",
        EffectRenderOp::ChannelBlur { .. } => "channel_blur",
        EffectRenderOp::Median { .. } => "median",
        EffectRenderOp::DustScratches { .. } => "dust_scratches",
        EffectRenderOp::KeyCleaner { .. } => "key_cleaner",
        EffectRenderOp::SmartBlur { .. } => "smart_blur",
        EffectRenderOp::BilateralBlur { .. } => "bilateral_blur",
        EffectRenderOp::ChromaticAberrationRemoval { .. } => "chromatic_aberration_removal",
        EffectRenderOp::Basic3D { .. } => "basic_3d",
        EffectRenderOp::CameraView { .. } => "camera_view",
        EffectRenderOp::BlankingFill { .. } => "blanking_fill",
        EffectRenderOp::Deinterlace { .. } => "deinterlace",
        EffectRenderOp::Watercolor { .. } => "watercolor",
        EffectRenderOp::Scanlines { .. } => "scanlines",
        EffectRenderOp::Abstraction { .. } => "abstraction",
        EffectRenderOp::Cartoon { .. } => "cartoon",
        EffectRenderOp::LightLeak { .. } => "light_leak",
        EffectRenderOp::ColorDifferenceKey { .. } => "color_difference_key",
        EffectRenderOp::CineonConverter { .. } => "cineon_converter",
        EffectRenderOp::ChromaticAdaptation { .. } => "chromatic_adaptation",
        EffectRenderOp::StarBurst { .. } => "star_burst",
        EffectRenderOp::ColorSpaceTransform { .. } => "color_space_transform",
        EffectRenderOp::OcioColorSpaceTransform { .. } => "ocio_color_space_transform",
        EffectRenderOp::AcesTransform { .. } => "aces_transform",
        EffectRenderOp::LightSweep { .. } => "light_sweep",
        EffectRenderOp::Shape { .. } => "shape",
        EffectRenderOp::SolidComposite { .. } => "solid_composite",
        EffectRenderOp::Beam { .. } => "beam",
        EffectRenderOp::Strobe { .. } => "strobe",
        EffectRenderOp::Highlight { .. } => "highlight",
        EffectRenderOp::RadialShadow { .. } => "radial_shadow",
        EffectRenderOp::FilmLook { .. } => "film_look",
        EffectRenderOp::ZoomBlur { .. } => "zoom_blur",
        EffectRenderOp::PageTurn { .. } => "page_turn",
        EffectRenderOp::SetMatte { .. } => "set_matte",
        EffectRenderOp::DisplacementMap { .. } => "displacement_map",
        EffectRenderOp::GrowBounds { .. } => "grow_bounds",
        EffectRenderOp::Smear { .. } => "smear",
        EffectRenderOp::Reshape { .. } => "reshape",
        EffectRenderOp::DetailPreservingUpscale { .. } => "detail_preserving_upscale",
        EffectRenderOp::Glass { .. } => "glass",
        EffectRenderOp::VectorBlur { .. } => "vector_blur",
        EffectRenderOp::LightRays { .. } => "light_rays",
        EffectRenderOp::CameraLensBlur { .. } => "camera_lens_blur",
        EffectRenderOp::AdvancedLightning { .. } => "advanced_lightning",
        EffectRenderOp::Paint { .. } => "paint",
        EffectRenderOp::Liquify { .. } => "liquify",
        EffectRenderOp::DeadPixelFixer { .. } => "dead_pixel_fixer",
        EffectRenderOp::FilmDamage { .. } => "film_damage",
        EffectRenderOp::SurfaceMap { .. } => "surface_map",
        EffectRenderOp::LightingEffects { .. } => "lighting_effects",
        EffectRenderOp::VideoCollage { .. } => "video_collage",
        EffectRenderOp::LensDistortion { .. } => "lens_distortion",
        EffectRenderOp::LensFlare { .. } => "lens_flare",
        EffectRenderOp::Bulge { .. } => "bulge",
        EffectRenderOp::Split { .. } => "split",
        EffectRenderOp::LinearColorKey { .. } => "linear_color_key",
        EffectRenderOp::ColorOffset { .. } => "color_offset",
        EffectRenderOp::Extract { .. } => "extract",
        EffectRenderOp::BrightnessContrast { .. } => "brightness_contrast",
        EffectRenderOp::Levels { .. } => "levels",
        EffectRenderOp::Convolution { .. } => "convolution",
        EffectRenderOp::Offset { .. } => "offset",
        EffectRenderOp::Twirl { .. } => "twirl",
        EffectRenderOp::Spherize { .. } => "spherize",
        EffectRenderOp::Magnify { .. } => "magnify",
        EffectRenderOp::Dent { .. } => "dent",
        EffectRenderOp::Warp { .. } => "warp",
        EffectRenderOp::GridWarp { .. } => "grid_warp",
        EffectRenderOp::BezierWarp { .. } => "bezier_warp",
        EffectRenderOp::VrRotateSphere { .. } => "vr_rotate_sphere",
        EffectRenderOp::VrSphereToPlane { .. } => "vr_sphere_to_plane",
        EffectRenderOp::VrProject2D { .. } => "vr_project_2d",
        EffectRenderOp::WireRemoval { .. } => "wire_removal",
        EffectRenderOp::RoughenEdges { .. } => "roughen_edges",
        EffectRenderOp::EyedropperFill { .. } => "eyedropper_fill",
        EffectRenderOp::Noise { .. } => "noise",
        EffectRenderOp::MotionTile { .. } => "motion_tile",
        EffectRenderOp::Kaleidoscope { .. } => "kaleidoscope",
        EffectRenderOp::Bevel { .. } => "bevel",
        EffectRenderOp::Scatter { .. } => "scatter",
        EffectRenderOp::BrushStrokes { .. } => "brush_strokes",
        EffectRenderOp::ColorEmboss { .. } => "color_emboss",
        EffectRenderOp::Emboss { .. } => "emboss",
        EffectRenderOp::DropShadow { .. } => "drop_shadow",
        EffectRenderOp::UnsharpMask { .. } => "unsharp_mask",
        EffectRenderOp::Crop { .. } => "crop",
        EffectRenderOp::CropControlled { .. } => "crop_controlled",
        EffectRenderOp::SelectiveColor { .. } => "selective_color",
        EffectRenderOp::ParticleSystem { .. } => "particle_system",
        EffectRenderOp::MaskPathStroke { .. } => "mask_path_stroke",
        EffectRenderOp::Stroke { .. } => "stroke",
        EffectRenderOp::TemporalFrameBlend { .. } => "temporal_frame_blend",
        EffectRenderOp::TemporalFrameResample { .. } => "temporal_frame_resample",
        EffectRenderOp::TemporalGrain { .. } => "temporal_grain",
        EffectRenderOp::Deflicker { .. } => "deflicker",
        EffectRenderOp::SimpleWireRemoval { .. } => "simple_wire_removal",
        EffectRenderOp::SpatialGrain { .. } => "spatial_grain",
        EffectRenderOp::Lut3D { .. } => "lut_3d",
        EffectRenderOp::ColorProfileConverter { .. } => "color_profile_converter",
        EffectRenderOp::DifferenceMatte { .. } => "difference_matte",
        EffectRenderOp::Blend { .. } => "blend",
        EffectRenderOp::CompoundArithmetic { .. } => "compound_arithmetic",
        EffectRenderOp::Calculations { .. } => "calculations",
        EffectRenderOp::SetChannels { .. } => "set_channels",
        EffectRenderOp::AnaglyphStereo { .. } => "anaglyph_stereo",
        EffectRenderOp::CleanPlate { .. } => "clean_plate",
        EffectRenderOp::CompoundBlur { .. } => "compound_blur",
        EffectRenderOp::Texturize { .. } => "texturize",
        EffectRenderOp::PictureInPicture { .. } => "picture_in_picture",
        EffectRenderOp::InnerOuterKey { .. } => "inner_outer_key",
        EffectRenderOp::Custom { .. } => "custom",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{compile_reference_render_graph, EffectGraphBuilderState};

    #[test]
    fn lowers_ordered_point_chain() {
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(EffectRenderOp::ColorAdjust {
            exposure: 1.0,
            contrast: 1.2,
            saturation: 0.8,
            working_color_space: mondrian_core::WorkingColorSpace::LinearRec709,
        });
        builder.append_unary(EffectRenderOp::Grain { amount: 0.25 });
        builder.append_unary(EffectRenderOp::Crop {
            left: 0.25,
            top: 0.0,
            right: 0.0,
            bottom: 0.25,
        });
        let compiled = compile_reference_render_graph(builder.finish()).expect("valid graph");
        let plan = lower_effect_graph_to_gpu_plan(&compiled).expect("supported point chain");
        assert_eq!(plan.operations().len(), 3);
        assert_eq!(
            plan.operations()[2],
            EffectGpuPointOp::Crop { left: 0.25, top: 0.0, right: 0.0, bottom: 0.25 }
        );
        assert_eq!(plan.graph_signature(), compiled.signature_hash());
    }

    #[test]
    fn lowers_channel_inversion_to_the_packed_scope() {
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(EffectRenderOp::Invert {
            channels: crate::InvertChannels::GreenBlueAlpha,
            blend_with_original: 0.5,
        });
        let compiled = compile_reference_render_graph(builder.finish()).expect("valid graph");
        let plan = lower_effect_graph_to_gpu_plan(&compiled).expect("invert is pointwise");
        assert_eq!(plan.operations().len(), 1);
        assert_eq!(
            plan.operations()[0],
            EffectGpuPointOp::Invert {
                color_mask: 0b110,
                flags: crate::invert::INVERT_GPU_FLAG_ALPHA,
                blend_with_original: 0.5,
            }
        );
        assert_eq!(plan.processing_domain(), EffectColorDomain::SceneLinearRgb);
    }

    #[test]
    fn lowers_hue_saturation_bands_to_one_packed_point_op() {
        let grade = crate::HueSaturationGrade::new(
            crate::HueBand::Greens,
            -90.0,
            25.0,
            -12.0,
            0.5,
            45.0,
            60.0,
            8.0,
        )
        .expect("valid hue/saturation grade");
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(EffectRenderOp::HueSaturation { grade });
        let compiled = compile_reference_render_graph(builder.finish()).expect("valid graph");
        let plan = lower_effect_graph_to_gpu_plan(&compiled).expect("hue/saturation is pointwise");
        assert_eq!(plan.operations().len(), 1);
        assert_eq!(
            plan.operations()[0],
            EffectGpuPointOp::HueSaturation { grade }
        );
        assert_eq!(plan.processing_domain(), EffectColorDomain::SceneLinearRgb);
    }

    #[test]
    fn lowers_black_and_white_to_one_packed_point_op() {
        let grade = crate::BlackAndWhiteGrade::new(
            [40.0, 60.0, 40.0, 60.0, 20.0, 80.0],
            0.25,
            [0.88, 0.83, 0.70],
        )
        .expect("valid black and white grade");
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(EffectRenderOp::BlackAndWhite { grade });
        let compiled = compile_reference_render_graph(builder.finish()).expect("valid graph");
        let plan = lower_effect_graph_to_gpu_plan(&compiled).expect("black and white is pointwise");
        assert_eq!(plan.operations().len(), 1);
        assert_eq!(
            plan.operations()[0],
            EffectGpuPointOp::BlackAndWhite { grade }
        );
        assert_eq!(plan.processing_domain(), EffectColorDomain::SceneLinearRgb);
    }

    #[test]
    fn lowers_channel_mixer_to_one_packed_point_op() {
        let mut weights = [0.0_f32; 12];
        weights[1] = 100.0;
        weights[5] = 100.0;
        weights[10] = 100.0;
        weights[11] = 25.0;
        let grade = crate::ChannelMixerGrade::new(weights, true).expect("valid mixer");
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(EffectRenderOp::ChannelMixer { grade });
        let compiled = compile_reference_render_graph(builder.finish()).expect("valid graph");
        let plan = lower_effect_graph_to_gpu_plan(&compiled).expect("channel mixer is pointwise");

        assert_eq!(plan.operations().len(), 1);
        assert_eq!(
            plan.operations()[0],
            EffectGpuPointOp::ChannelMixer { grade }
        );
        assert_eq!(plan.processing_domain(), EffectColorDomain::SceneLinearRgb);
    }

    #[test]
    fn lowers_shift_channels_to_one_packed_point_op() {
        let grade = crate::ShiftChannelsGrade::new(
            crate::ChannelSource::Green,
            crate::ChannelSource::Red,
            crate::ChannelSource::Alpha,
            crate::ChannelSource::Luminance,
            [0.2126, 0.7152, 0.0722],
        );
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(EffectRenderOp::ShiftChannels { grade });
        let compiled = compile_reference_render_graph(builder.finish()).expect("valid graph");
        let plan = lower_effect_graph_to_gpu_plan(&compiled).expect("shift channels is pointwise");
        assert_eq!(plan.operations().len(), 1);
        assert_eq!(
            plan.operations()[0],
            EffectGpuPointOp::ShiftChannels { grade }
        );
        assert_eq!(plan.processing_domain(), EffectColorDomain::SceneLinearRgb);
    }

    #[test]
    fn lowers_creative_lut_inside_one_fused_grade_chain() {
        let lut = Arc::new(crate::PreparedLut3D::new(
            crate::Lut3D::identity(2).expect("identity LUT"),
        ));
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(EffectRenderOp::ColorAdjust {
            exposure: 0.25,
            contrast: 1.1,
            saturation: 0.9,
            working_color_space: mondrian_core::WorkingColorSpace::LinearRec709,
        });
        builder.append_unary(EffectRenderOp::Lut3D {
            lut: Arc::clone(&lut),
            intensity: 0.75,
            options: Default::default(),
        });
        builder.append_unary(EffectRenderOp::Crop { left: 0.0, top: 0.0, right: 0.1, bottom: 0.0 });
        let compiled = compile_reference_render_graph(builder.finish()).expect("valid graph");
        let plan = lower_effect_graph_to_gpu_plan(&compiled).expect("fused GPU grade chain");

        assert_eq!(plan.operations().len(), 3);
        assert!(matches!(
            &plan.operations()[1],
            EffectGpuPointOp::Lut3D { lut: lowered, intensity, sqrt_input: false, .. }
                if Arc::ptr_eq(lowered, &lut) && *intensity == 0.75
        ));
        assert_eq!(plan.node_ids().len(), 3);
        assert_eq!(plan.processing_domain(), EffectColorDomain::SceneLinearRgb);
    }

    #[test]
    fn rejects_cpu_only_spatial_operation_at_contract_admission() {
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(EffectRenderOp::ChromaticAberration { amount: 0.5 });
        let compiled = compile_reference_render_graph(builder.finish()).expect("valid graph");
        let admitted =
            crate::EffectExecutionModes::CPU_U8.union(crate::EffectExecutionModes::CPU_F32);
        assert!(matches!(
            lower_effect_graph_to_gpu_plan(&compiled),
            Err(EffectGpuPlanBlocker::ExecutionContract(
                EffectExecutionAdmissionError::ExecutionModeNotAdmitted {
                    stage_index: 0,
                    backend: EffectProcessingBackend::Gpu,
                    precision: EffectWorkingPrecision::Float32,
                    admitted: actual,
                }
            )) if actual == admitted
        ));
    }

    #[test]
    fn lowers_preserving_display_domain_with_explicit_processing_identity() {
        let display_domain = crate::EffectColorDomain::DisplayEncodedRgb {
            color_space: mondrian_core::ColorSpace::Rec709,
        };
        let compiled = crate::compile_reference_effect_graph_in_domain(
            &crate::EffectRenderPlan {
                ops: vec![EffectRenderOp::ColorAdjust {
                    exposure: 0.25,
                    contrast: 1.0,
                    saturation: 1.0,
                    working_color_space: mondrian_core::WorkingColorSpace::LinearRec709,
                }],
            },
            crate::EffectColorDomainContract::preserving(display_domain),
        )
        .expect("valid display-domain graph");

        let plan = lower_effect_graph_to_gpu_plan(&compiled)
            .expect("renderer can schedule preserving RGB domain transitions");

        assert_eq!(plan.processing_domain(), display_domain);
        assert_eq!(plan.operations().len(), 1);
    }

    #[test]
    fn rejects_non_preserving_gpu_processing_domain() {
        let input = crate::EffectColorDomain::DisplayEncodedRgb {
            color_space: mondrian_core::ColorSpace::Rec709,
        };
        let output = crate::EffectColorDomain::DisplayLinearRgb {
            color_space: mondrian_core::ColorSpace::LinearRec709,
        };
        let compiled = crate::compile_reference_effect_graph_in_domain(
            &crate::EffectRenderPlan {
                ops: vec![EffectRenderOp::ColorAdjust {
                    exposure: 0.25,
                    contrast: 1.0,
                    saturation: 1.0,
                    working_color_space: mondrian_core::WorkingColorSpace::LinearRec709,
                }],
            },
            crate::EffectColorDomainContract { input, output },
        )
        .expect("valid domain graph");

        assert!(matches!(
            lower_effect_graph_to_gpu_plan(&compiled),
            Err(EffectGpuPlanBlocker::NonPreservingColorDomain {
                input: actual_input,
                output: actual_output,
                ..
            }) if actual_input == input && actual_output == output
        ));
    }

    #[test]
    fn identity_graph_lowers_to_empty_plan() {
        let compiled = compile_reference_render_graph(crate::EffectRenderGraph::identity())
            .expect("valid identity graph");
        let plan = lower_effect_graph_to_gpu_plan(&compiled).expect("identity is GPU safe");
        assert!(plan.is_identity());
    }

    #[test]
    fn rejects_chain_beyond_fused_capacity() {
        let mut builder = EffectGraphBuilderState::new();
        for _ in 0..=MAX_FUSED_GPU_EFFECT_OPS {
            builder.append_unary(EffectRenderOp::Grain { amount: 0.1 });
        }
        let compiled = compile_reference_render_graph(builder.finish()).expect("valid graph");
        assert_eq!(
            lower_effect_graph_to_gpu_plan(&compiled),
            Err(EffectGpuPlanBlocker::TooManyOperations {
                actual: MAX_FUSED_GPU_EFFECT_OPS + 1,
                maximum: MAX_FUSED_GPU_EFFECT_OPS,
            })
        );
    }

    #[test]
    fn cached_lowering_reuses_shared_plan() {
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(EffectRenderOp::Grain { amount: 0.2 });
        let compiled = compile_reference_render_graph(builder.finish()).expect("valid graph");
        let mut session = crate::EffectExecutionSession::default();

        let first = get_or_lower_effect_graph_to_gpu_plan(&mut session, &compiled)
            .expect("supported graph");
        let second =
            get_or_lower_effect_graph_to_gpu_plan(&mut session, &compiled).expect("cached graph");

        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(session.diagnostics().gpu_plan_entries, 1);
        assert!(session.diagnostics().gpu_plan_bytes > 0);
    }

    #[test]
    fn gpu_plan_budget_and_generation_are_owner_local_barriers() {
        let graph = |amount| {
            let mut builder = EffectGraphBuilderState::new();
            builder.append_unary(EffectRenderOp::Grain { amount });
            compile_reference_render_graph(builder.finish()).expect("valid graph")
        };
        let first_graph = graph(0.1);
        let second_graph = graph(0.2);
        let mut session = crate::EffectExecutionSession::new(crate::EffectExecutionSessionConfig {
            max_gpu_plan_entries: 1,
            max_gpu_plan_bytes: 1024 * 1024,
            ..crate::EffectExecutionSessionConfig::uncached(1024)
        });

        let first = session.get_or_lower_gpu_plan(&first_graph).expect("first plan");
        session.get_or_lower_gpu_plan(&second_graph).expect("second plan");
        assert_eq!(session.diagnostics().gpu_plan_entries, 1);
        let first_after_eviction =
            session.get_or_lower_gpu_plan(&first_graph).expect("re-lowered first plan");
        assert!(!Arc::ptr_eq(&first, &first_after_eviction));

        session.bind_generation(7);
        assert_eq!(
            session.diagnostics().gpu_plan_entries,
            1,
            "generation rotation must retain frame-independent GPU-plan residency"
        );
        let generation_retained =
            session.get_or_lower_gpu_plan(&first_graph).expect("generation-retained plan");
        assert!(
            Arc::ptr_eq(&generation_retained, &first_after_eviction),
            "the retained plan is reused, not re-lowered"
        );
        session.reconfigure(crate::EffectExecutionSessionConfig {
            max_gpu_plan_entries: 0,
            max_gpu_plan_bytes: 0,
            ..crate::EffectExecutionSessionConfig::uncached(1024)
        });
        assert_eq!(session.diagnostics().gpu_plan_entries, 0);
        assert_eq!(session.diagnostics().gpu_plan_bytes, 0);
    }

    #[test]
    fn oversized_gpu_plan_is_returned_but_not_retained() {
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(EffectRenderOp::Grain { amount: 0.2 });
        let compiled = compile_reference_render_graph(builder.finish()).expect("valid graph");
        let mut session = crate::EffectExecutionSession::new(crate::EffectExecutionSessionConfig {
            max_gpu_plan_entries: 8,
            max_gpu_plan_bytes: 1,
            ..crate::EffectExecutionSessionConfig::uncached(1024)
        });

        let first = session.get_or_lower_gpu_plan(&compiled).expect("uncached oversized plan");
        let second = session
            .get_or_lower_gpu_plan(&compiled)
            .expect("second uncached oversized plan");
        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(session.diagnostics().gpu_plan_entries, 0);
    }
}
