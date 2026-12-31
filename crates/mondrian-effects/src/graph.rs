use crate::{
    CustomEffectProcessorBinding, EffectCachePolicy, EffectColorDomain, EffectColorDomainContract,
    EffectDeterminism, EffectExecutionContract, EffectExecutionContractViolation,
    EffectExecutionDemand, EffectExecutionDemandError, EffectExecutionEnvelope,
    EffectExecutionEnvironment, EffectExecutionModes, EffectFrameExtent, EffectGraphTopology,
    EffectLinearStagePlacement, EffectLinearStagePlacementError, EffectPixelRoi,
    EffectProcessingBackend, EffectRenderOp, EffectRenderPlan, EffectResourceLifetime,
    EffectRoiPropagation, EffectStateModel, EffectTemporalInputExtent, EffectWorkingPrecision,
};
use mondrian_core::{mask_data::MaskComponent, types::BlendMode, MaskId, TimelineTime};
use serde::{Deserialize, Serialize};
mod simulation_history;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, OnceLock},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EffectGraphNodeId(pub u32);

pub type EffectGraphValue = EffectGraphNodeId;

/// Slot sentinel for a declared auxiliary input that no host raster can fill.
///
/// A graph that declares this slot is refused at compile time rather than
/// materializing an empty second input at execution time.
pub const UNBOUND_AUXILIARY_SLOT: u32 = u32::MAX;

/// Declared participation of one auxiliary image in an effect.
///
/// The role selects requirement tiers and the default sampling policy, but it
/// never selects a pixel formula. An operation that reads a
/// [`AuxiliaryRole::Map`] interprets the auxiliary channels itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuxiliaryRole {
    /// Coverage-only second input, such as an image or garbage matte.
    Matte,
    /// Non-color sample data, such as a displacement or depth map.
    Map,
    /// A complete picture composited as a layer.
    Layer,
    /// A picture projected once onto the primary grid before analysis or reconstruction.
    RegisteredLayer,
}

impl AuxiliaryRole {
    /// Stable code used by the graph identity byte stream.
    pub const fn identity_code(self) -> u8 {
        match self {
            Self::Matte => 0,
            Self::Map => 1,
            Self::Layer => 2,
            Self::RegisteredLayer => 3,
        }
    }

    /// Registration is shared by host demand accounting and materialization.
    pub const fn registers_on_primary(self) -> bool {
        match self {
            Self::Matte | Self::RegisteredLayer => true,
            Self::Map | Self::Layer => false,
        }
    }

    /// Most conservative sampling default for this role.
    pub const fn default_sampling(self) -> AuxiliarySampling {
        match self {
            Self::Matte | Self::Layer => AuxiliarySampling::PRIMARY_GRID_LINEAR_CLAMP,
            Self::Map | Self::RegisteredLayer => AuxiliarySampling::PRIMARY_GRID_NEAREST_CLAMP,
        }
    }

    /// ROI tier this role demands from its consumer.
    pub const fn roi_requirement(self) -> EffectRoiPropagation {
        match self {
            Self::Matte | Self::Layer => EffectRoiPropagation::PixelLocal,
            Self::Map | Self::RegisteredLayer => EffectRoiPropagation::FullFrame,
        }
    }
}

/// Reconstruction filter used when sampling the auxiliary raster.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuxiliaryFilter {
    /// Take the single nearest texel.
    Nearest,
    /// Blend the four neighbouring texel centres bilinearly.
    Linear,
}

impl AuxiliaryFilter {
    /// Stable code used by the graph identity byte stream.
    pub const fn identity_code(self) -> u8 {
        match self {
            Self::Nearest => 0,
            Self::Linear => 1,
        }
    }
}

/// Behavior when a sample position falls outside the auxiliary extent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuxiliaryOutOfBounds {
    /// Clamp the sampled position to the nearest border texel.
    Clamp,
    /// Return fully transparent black.
    Transparent,
}

impl AuxiliaryOutOfBounds {
    /// Stable code used by the graph identity byte stream.
    pub const fn identity_code(self) -> u8 {
        match self {
            Self::Clamp => 0,
            Self::Transparent => 1,
        }
    }
}

/// Mapping from a primary pixel centre to auxiliary pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuxiliaryCoordinateMapping {
    /// The host registered the auxiliary on the primary pixel grid.
    PrimaryGrid,
    /// Apply the execution frame's affine transform to the primary centre.
    FrameTransform,
}

impl AuxiliaryCoordinateMapping {
    /// Stable code used by the graph identity byte stream.
    pub const fn identity_code(self) -> u8 {
        match self {
            Self::PrimaryGrid => 0,
            Self::FrameTransform => 1,
        }
    }
}

/// Complete sampling declaration of one auxiliary input.
///
/// The sampler in [`crate::auxiliary`] is the single implementation of these
/// semantics; a future GPU pass must mirror that module, not redefine it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuxiliarySampling {
    /// Coordinate mapping applied before filtering.
    pub mapping: AuxiliaryCoordinateMapping,
    /// Reconstruction filter.
    pub filter: AuxiliaryFilter,
    /// Out-of-extent behavior.
    pub out_of_bounds: AuxiliaryOutOfBounds,
}

impl AuxiliarySampling {
    /// Registered, smoothed, clamped reading (matte and layer default).
    pub const PRIMARY_GRID_LINEAR_CLAMP: Self = Self {
        mapping: AuxiliaryCoordinateMapping::PrimaryGrid,
        filter: AuxiliaryFilter::Linear,
        out_of_bounds: AuxiliaryOutOfBounds::Clamp,
    };

    /// Apply the delivery affine before bilinear reconstruction.
    pub const FRAME_TRANSFORM_LINEAR_CLAMP: Self = Self {
        mapping: AuxiliaryCoordinateMapping::FrameTransform,
        filter: AuxiliaryFilter::Linear,
        out_of_bounds: AuxiliaryOutOfBounds::Clamp,
    };

    /// Registered, exact-texel, clamped reading (map default).
    pub const PRIMARY_GRID_NEAREST_CLAMP: Self = Self {
        mapping: AuxiliaryCoordinateMapping::PrimaryGrid,
        filter: AuxiliaryFilter::Nearest,
        out_of_bounds: AuxiliaryOutOfBounds::Clamp,
    };

    /// Construct an explicit sampling declaration.
    pub const fn new(
        mapping: AuxiliaryCoordinateMapping,
        filter: AuxiliaryFilter,
        out_of_bounds: AuxiliaryOutOfBounds,
    ) -> Self {
        Self { mapping, filter, out_of_bounds }
    }

    /// Stable codes `(mapping, filter, out_of_bounds)` for the identity stream.
    pub const fn identity_codes(self) -> (u8, u8, u8) {
        (
            self.mapping.identity_code(),
            self.filter.identity_code(),
            self.out_of_bounds.identity_code(),
        )
    }
}

/// One required auxiliary input of a compiled graph.
///
/// Collected while compiling so executors can request exactly the raster set a
/// graph samples, without re-deriving it from frame-varying nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AuxiliaryInputSpec {
    slot: u32,
    format: crate::EffectValueFormat,
    alpha: mondrian_core::ColorFrameAlphaFormats,
    domain: EffectColorDomainContract,
    role: AuxiliaryRole,
    sampling: AuxiliarySampling,
    required: bool,
    time_offset: TimelineTime,
}

impl AuxiliaryInputSpec {
    /// Declare one required host auxiliary input.
    pub const fn new(
        slot: u32,
        format: crate::EffectValueFormat,
        alpha: mondrian_core::ColorFrameAlphaFormats,
        domain: EffectColorDomainContract,
        role: AuxiliaryRole,
        sampling: AuxiliarySampling,
        required: bool,
    ) -> Self {
        Self {
            slot,
            format,
            alpha,
            domain,
            role,
            sampling,
            required,
            time_offset: TimelineTime::ZERO,
        }
    }

    /// Constant sequence-time offset the host must resolve for this slot.
    pub const fn time_offset(self) -> TimelineTime {
        self.time_offset
    }

    /// Retain the external producer's authored retime in the host query.
    pub const fn with_time_offset(mut self, time_offset: TimelineTime) -> Self {
        self.time_offset = time_offset;
        self
    }

    /// Host slot this raster is bound to.
    pub const fn slot(self) -> u32 {
        self.slot
    }

    /// Declared sample format of the delivered raster.
    pub const fn format(self) -> crate::EffectValueFormat {
        self.format
    }

    /// Declared alpha formats the host may supply.
    pub const fn alpha(self) -> mondrian_core::ColorFrameAlphaFormats {
        self.alpha
    }

    /// Processing-domain contract the host must convert the raster to.
    pub const fn domain(self) -> EffectColorDomainContract {
        self.domain
    }

    /// Declared role of the raster.
    pub const fn role(self) -> AuxiliaryRole {
        self.role
    }

    /// Declared sampling of the raster.
    pub const fn sampling(self) -> AuxiliarySampling {
        self.sampling
    }

    /// Whether execution refuses to run without this raster.
    pub const fn required(self) -> bool {
        self.required
    }
}

/// Structural auxiliary-input failure, detected while compiling a graph.
///
/// These errors are deliberately separate from
/// [`crate::EffectGraphBuildError`]: they describe an ill-formed graph rather
/// than a failed definition, and every one of them fails closed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EffectGraphError {
    /// An external producer's exact format contradicts its preserved domain or alpha set.
    #[error("external auxiliary node {node:?} has inconsistent format metadata")]
    InvalidAuxiliaryFormat {
        /// Invalid producer node.
        node: EffectGraphNodeId,
    },
    /// A declared slot can never be filled by a host raster.
    #[error("auxiliary input slot {slot} is unbound")]
    MissingAuxiliaryInput {
        /// Declared slot.
        slot: u32,
    },
    /// A slot is declared by an ExternalInput node but no AuxiliaryEffect reads it.
    #[error("auxiliary input slot {slot} is declared but never sampled")]
    EmptyAuxiliaryInput {
        /// Declared slot.
        slot: u32,
    },
    /// One node uses its own primary value as its auxiliary input.
    #[error("graph node {node:?} uses itself as its auxiliary input")]
    SelfAuxiliaryInput {
        /// Offending node.
        node: EffectGraphNodeId,
    },
    /// A layer matte must use a picture and extract coverage independently of the primary alpha.
    #[error("graph node {node:?} uses an invalid layer matte kernel")]
    InvalidLayerMatte {
        /// Offending node.
        node: EffectGraphNodeId,
    },
    /// Two ExternalInput nodes declare the same slot.
    #[error("auxiliary input slot {slot} is declared more than once")]
    DuplicateAuxiliarySlot {
        /// Duplicated slot.
        slot: u32,
    },
    /// The same slot is sampled with incompatible role or sampling declarations.
    #[error("auxiliary input slot {slot} is sampled with conflicting role or sampling")]
    ConflictingAuxiliaryInput {
        /// Conflicted slot.
        slot: u32,
    },
    /// An auxiliary branch is not produced by an ExternalInput node.
    #[error("graph node {node:?} does not read an ExternalInput node as its auxiliary input")]
    NonExternalAuxiliaryInput {
        /// Offending node.
        node: EffectGraphNodeId,
    },
    /// The spatial kernel does not have one valid source choice per cell.
    #[error("graph node {node:?} has invalid Video Collage sources")]
    InvalidVideoCollageSources { node: EffectGraphNodeId },
    /// A multi-image operation is missing its ordered external port list.
    #[error("graph node {node:?} has invalid multi-source inputs")]
    InvalidMultiSourceInputs { node: EffectGraphNodeId },
}

/// How two AlphaMask planes are combined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MaskCombineMode {
    /// Existing coverage-stack operation used by authored Clip masks.
    Coverage(crate::mask::MaskOp),
    /// Screen, giving `a + b - a × b`.
    Screen,
    /// Multiply, giving `a × b`.
    Multiply,
}

impl From<crate::mask::MaskOp> for MaskCombineMode {
    fn from(op: crate::mask::MaskOp) -> Self {
        Self::Coverage(op)
    }
}

#[derive(Debug, Clone)]
pub enum EffectGraphNodeKind {
    Source,
    /// Image producer without an eager graph input. Named images belong to
    /// the original invocation's source service, not a dummy entering image.
    CustomSource {
        op: EffectRenderOp,
        domain_contract: EffectColorDomainContract,
    },
    UnaryEffect {
        input: EffectGraphNodeId,
        op: EffectRenderOp,
    },
    /// Unary operation with an explicit non-default processing-domain contract.
    DomainEffect {
        input: EffectGraphNodeId,
        op: EffectRenderOp,
        domain_contract: EffectColorDomainContract,
    },
    Blend {
        base: EffectGraphNodeId,
        overlay: EffectGraphNodeId,
        blend_mode: BlendMode,
        opacity: f32,
    },
    Mask {
        input: EffectGraphNodeId,
        mask: EffectGraphNodeId,
        invert: bool,
        mask_op: crate::mask::MaskOp,
    },
    /// Synthetic source node that rasterizes a mask shape into an alpha buffer.
    MaskSource {
        shape: crate::mask::MaskShape,
        feather: f32,
        expansion: f32,
        opacity: f32,
        /// Whether coverage is inverted at the AlphaMask producer boundary.
        ///
        /// Keeping inversion on the matte value lets the same prepared window
        /// feed mask combination and grade-matte mixing without smuggling the
        /// operation through picture alpha.
        invert: bool,
    },
    /// Combine two AlphaMask-domain values without interpreting either as RGB.
    MaskCombine {
        left: EffectGraphNodeId,
        right: EffectGraphNodeId,
        mask_op: MaskCombineMode,
    },
    /// Mix an ungraded base and graded result through one AlphaMask value.
    ///
    /// RGB is interpolated in the current working domain and coverage alpha is
    /// retained from `base`; a Power Window therefore cannot accidentally
    /// become Clip transparency.
    MatteMix {
        base: EffectGraphNodeId,
        graded: EffectGraphNodeId,
        matte: EffectGraphNodeId,
        /// Scale applied to the matte coverage when mixing picture RGB.
        amount: f32,
    },
    /// Observe the processed RGB inside a source-pixel window, preserving original alpha.
    PreviewWindow {
        original: EffectGraphNodeId,
        processed: EffectGraphNodeId,
        window: crate::EffectPreviewWindow,
    },
    /// Outline measured windows on the exact picture used for grain calibration.
    GrainSampleBoxes {
        input: EffectGraphNodeId,
        placement: crate::grain_calibration::GrainSampleBoxPlacement,
    },
    /// Ordered N-input visual compositing node.
    ///
    /// Inputs are evaluated in stored order through the shared compiled graph
    /// and execution path.
    MultiInput {
        inputs: Vec<EffectGraphNodeId>,
        blend_mode: BlendMode,
        opacity: f32,
    },
    /// Zero-input producer for this layer's auxiliary (second) image.
    ///
    /// The host binds `slot` to one raster and materializes it in `format`.
    /// `domain` declares the processing domain the host must convert the
    /// raster to; the graph never inserts a second domain conversion for it.
    /// `time_offset` is the exact constant retime of that raster relative to
    /// the primary frame; runtime- and curve-driven retimes are not
    /// representable in v1.
    ExternalInput {
        /// Host binding slot within the compiled graph.
        slot: u32,
        /// Declared sample format of the delivered raster.
        format: crate::EffectValueFormat,
        /// Alpha formats the host may supply.
        alpha: mondrian_core::ColorFrameAlphaFormats,
        /// Processing-domain contract the host must deliver.
        domain: EffectColorDomainContract,
        /// Exact constant retime of the auxiliary raster.
        time_offset: TimelineTime,
    },
    /// Apply one operation to a primary branch while reading an auxiliary branch.
    ///
    /// `op` runs on `input`; the kernel samples `auxiliary` through `sampling`
    /// and `role`. The auxiliary branch is normally the value of an
    /// [`EffectGraphNodeKind::ExternalInput`] node.
    AuxiliaryEffect {
        /// Primary picture branch.
        input: EffectGraphNodeId,
        /// Auxiliary picture branch.
        auxiliary: EffectGraphNodeId,
        /// Operation applied to the primary branch.
        op: EffectRenderOp,
        /// Declared participation of the auxiliary branch.
        role: AuxiliaryRole,
        /// Declared sampling of the auxiliary branch.
        sampling: AuxiliarySampling,
        /// Emit a separate AlphaMask on the primary grid using the Set Matte kernel.
        output_matte: bool,
    },
    /// A primary canvas and ordered optional external images on their own grids.
    MultiSource {
        input: EffectGraphNodeId,
        sources: Arc<[Option<EffectGraphNodeId>]>,
        effect: crate::MultiSourceEffect,
    },
}

#[derive(Debug, Clone)]
pub struct EffectGraphNode {
    pub id: EffectGraphNodeId,
    pub kind: EffectGraphNodeKind,
}

impl EffectGraphNode {
    /// Validate the entering grid before calculating output reservations.
    /// Packing is a property of the stage, not of the clip's original size.
    pub(crate) fn checked_output_bounds(
        &self,
        input: crate::EffectRasterBounds,
    ) -> Result<crate::EffectRasterBounds, crate::EffectFloatFrameError> {
        if let EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::VrConverter { grade }, ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::VrConverter { grade }, ..
        } = &self.kind
            && !input.extent().is_empty()
            && !grade.accepts_input(input.extent())
        {
            return Err(crate::EffectFloatFrameError::GridExtentMismatch {
                expected: grade.minimum_input_extent(),
                actual: input.extent(),
            });
        }
        input
            .checked_apply(self.raster_change())
            .ok_or(crate::EffectFloatFrameError::ExtentOverflow)
    }

    pub(crate) fn raster_change(&self) -> crate::EffectRasterChange {
        use crate::EffectRasterChange::{Outset, Preserve};
        match &self.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::GrowBounds { grade }, ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::GrowBounds { grade }, ..
            } => Outset(grade.output_outset()),
            EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Magnify { grade }, .. }
            | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Magnify { grade }, .. } => {
                grade.raster_change()
            }
            EffectGraphNodeKind::AuxiliaryEffect {
                op: EffectRenderOp::DisplacementMap { grade },
                ..
            } => Outset(grade.output_outset()),
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::DetailPreservingUpscale { grade },
                ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::DetailPreservingUpscale { grade },
                ..
            } => crate::EffectRasterChange::Upscale(grade.scale()),
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::VrConverter { grade }, ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::VrConverter { grade }, ..
            } => crate::EffectRasterChange::Regrid(grade.output_extent()),
            _ => Preserve,
        }
    }

    pub fn input_ids(&self) -> Vec<EffectGraphNodeId> {
        match self.kind {
            EffectGraphNodeKind::Source | EffectGraphNodeKind::CustomSource { .. } => Vec::new(),
            EffectGraphNodeKind::UnaryEffect { input, .. }
            | EffectGraphNodeKind::DomainEffect { input, .. } => vec![input],
            EffectGraphNodeKind::Blend { base, overlay, .. } => vec![base, overlay],
            EffectGraphNodeKind::Mask { input, mask, .. } => vec![input, mask],
            EffectGraphNodeKind::MaskSource { .. } => Vec::new(),
            EffectGraphNodeKind::MaskCombine { left, right, .. } => vec![left, right],
            EffectGraphNodeKind::MatteMix { base, graded, matte, .. } => vec![base, graded, matte],
            EffectGraphNodeKind::PreviewWindow { original, processed, .. } => {
                vec![original, processed]
            }
            EffectGraphNodeKind::GrainSampleBoxes { input, .. } => vec![input],
            EffectGraphNodeKind::MultiInput { ref inputs, .. } => inputs.clone(),
            EffectGraphNodeKind::ExternalInput { .. } => Vec::new(),
            EffectGraphNodeKind::AuxiliaryEffect { input, auxiliary, .. } => {
                vec![input, auxiliary]
            }
            EffectGraphNodeKind::MultiSource { input, ref sources, .. } => {
                std::iter::once(input).chain(sources.iter().flatten().copied()).collect()
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct EffectRenderGraph {
    pub nodes: Vec<EffectGraphNode>,
    pub output: Option<EffectGraphNodeId>,
}

/// Complete process-local semantic identity for one bound effect graph.
///
/// The canonical bytes are equality authority. A derived `u64` is exposed only
/// for compact diagnostics; it never proves graph equivalence.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct EffectGraphIdentity {
    canonical: Arc<[u8]>,
    semantic_fingerprint: [u8; 32],
}

impl EffectGraphIdentity {
    fn from_graph(graph: &EffectRenderGraph) -> Self {
        use std::hash::{Hash, Hasher};

        let mut writer = EffectGraphIdentityWriter::default();
        writer.write(b"mondrian.effect-graph-identity.v1");
        graph.output.hash(&mut writer);
        graph.nodes.len().hash(&mut writer);
        for node in &graph.nodes {
            node.id.hash(&mut writer);
            match &node.kind {
                EffectGraphNodeKind::Source => {
                    0u8.hash(&mut writer);
                }
                EffectGraphNodeKind::CustomSource { op, domain_contract } => {
                    // Version source-containing identities for staging selected
                    // from the source declaration rather than external alpha.
                    // Ordinary image-processing graph identities stay unchanged.
                    12u8.hash(&mut writer);
                    domain_contract.hash(&mut writer);
                    hash_render_op(op, &mut writer);
                }
                EffectGraphNodeKind::UnaryEffect { input, op } => {
                    1u8.hash(&mut writer);
                    input.hash(&mut writer);
                    hash_render_op(op, &mut writer);
                }
                EffectGraphNodeKind::DomainEffect { input, op, domain_contract } => {
                    8u8.hash(&mut writer);
                    input.hash(&mut writer);
                    domain_contract.hash(&mut writer);
                    hash_render_op(op, &mut writer);
                }
                EffectGraphNodeKind::Blend { base, overlay, blend_mode, opacity } => {
                    2u8.hash(&mut writer);
                    base.hash(&mut writer);
                    overlay.hash(&mut writer);
                    blend_mode.hash(&mut writer);
                    opacity.to_bits().hash(&mut writer);
                }
                EffectGraphNodeKind::Mask { input, mask, invert, mask_op } => {
                    3u8.hash(&mut writer);
                    input.hash(&mut writer);
                    mask.hash(&mut writer);
                    invert.hash(&mut writer);
                    mask_op.hash(&mut writer);
                }
                EffectGraphNodeKind::MaskSource { shape, feather, expansion, opacity, invert } => {
                    6u8.hash(&mut writer);
                    shape_variant_hash(shape, &mut writer);
                    feather.to_bits().hash(&mut writer);
                    expansion.to_bits().hash(&mut writer);
                    opacity.to_bits().hash(&mut writer);
                    invert.hash(&mut writer);
                }
                EffectGraphNodeKind::MaskCombine { left, right, mask_op } => {
                    9u8.hash(&mut writer);
                    left.hash(&mut writer);
                    right.hash(&mut writer);
                    mask_op.hash(&mut writer);
                }
                EffectGraphNodeKind::MatteMix { base, graded, matte, amount } => {
                    10u8.hash(&mut writer);
                    base.hash(&mut writer);
                    graded.hash(&mut writer);
                    matte.hash(&mut writer);
                    amount.to_bits().hash(&mut writer);
                }
                EffectGraphNodeKind::PreviewWindow { original, processed, window } => {
                    17u8.hash(&mut writer);
                    original.hash(&mut writer);
                    processed.hash(&mut writer);
                    window.hash_controls(&mut writer);
                }
                EffectGraphNodeKind::GrainSampleBoxes { input, placement } => {
                    18u8.hash(&mut writer);
                    input.hash(&mut writer);
                    placement.hash_controls(&mut writer);
                }
                EffectGraphNodeKind::MultiInput { inputs, blend_mode, opacity } => {
                    7u8.hash(&mut writer);
                    inputs.hash(&mut writer);
                    blend_mode.hash(&mut writer);
                    opacity.to_bits().hash(&mut writer);
                }
                EffectGraphNodeKind::ExternalInput { slot, format, alpha, domain, time_offset } => {
                    13u8.hash(&mut writer);
                    slot.hash(&mut writer);
                    working_precision_identity_code(format.precision()).hash(&mut writer);
                    format.domain().hash(&mut writer);
                    format.alpha().identity_code().hash(&mut writer);
                    alpha.identity_code().hash(&mut writer);
                    domain.hash(&mut writer);
                    time_offset.numerator().hash(&mut writer);
                    time_offset.denominator().hash(&mut writer);
                }
                EffectGraphNodeKind::AuxiliaryEffect {
                    input,
                    auxiliary,
                    op,
                    role,
                    sampling,
                    output_matte,
                } => {
                    (if *output_matte { 16u8 } else { 14u8 }).hash(&mut writer);
                    input.hash(&mut writer);
                    auxiliary.hash(&mut writer);
                    hash_render_op(op, &mut writer);
                    role.identity_code().hash(&mut writer);
                    let (mapping, filter, out_of_bounds) = sampling.identity_codes();
                    mapping.hash(&mut writer);
                    filter.hash(&mut writer);
                    out_of_bounds.hash(&mut writer);
                }
                EffectGraphNodeKind::MultiSource { input, sources, effect } => {
                    15u8.hash(&mut writer);
                    input.hash(&mut writer);
                    sources.hash(&mut writer);
                    hash_render_op(&effect.render_op(), &mut writer);
                }
            }
        }
        let canonical = writer.finish_bytes();
        let semantic_fingerprint = Sha256::digest(canonical.as_ref()).into();
        Self { canonical, semantic_fingerprint }
    }

    fn diagnostic_hash(&self) -> u64 {
        u64::from_le_bytes([
            self.semantic_fingerprint[0],
            self.semantic_fingerprint[1],
            self.semantic_fingerprint[2],
            self.semantic_fingerprint[3],
            self.semantic_fingerprint[4],
            self.semantic_fingerprint[5],
            self.semantic_fingerprint[6],
            self.semantic_fingerprint[7],
        ])
    }

    /// Conservative bytes retained when an owner keeps one identity as a
    /// cache key. The canonical allocation is counted in full even when an
    /// `Arc` is shared with the compiled graph, because the cache key can
    /// extend that allocation's lifetime independently.
    pub(crate) fn retained_bytes_estimate(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.canonical.len())
            .saturating_add(std::mem::size_of::<usize>().saturating_mul(2))
    }
}

/// Prefix-preserving adapter that turns the existing signature field writer
/// into a complete equality identity. Length-prefixing every `Hasher::write`
/// call prevents two different field boundaries from producing the same byte
/// stream.
#[derive(Default)]
struct EffectGraphIdentityWriter {
    bytes: Vec<u8>,
}

impl EffectGraphIdentityWriter {
    fn finish_bytes(self) -> Arc<[u8]> {
        self.bytes.into()
    }
}

impl std::hash::Hasher for EffectGraphIdentityWriter {
    fn finish(&self) -> u64 {
        let fingerprint: [u8; 32] = Sha256::digest(&self.bytes).into();
        u64::from_le_bytes([
            fingerprint[0],
            fingerprint[1],
            fingerprint[2],
            fingerprint[3],
            fingerprint[4],
            fingerprint[5],
            fingerprint[6],
            fingerprint[7],
        ])
    }

    fn write(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        self.bytes.extend_from_slice(bytes);
    }
}

impl EffectRenderGraph {
    pub fn identity() -> Self {
        let source = EffectGraphNodeId(0);
        Self {
            nodes: vec![EffectGraphNode { id: source, kind: EffectGraphNodeKind::Source }],
            output: Some(source),
        }
    }

    pub fn is_identity(&self) -> bool {
        self.nodes.len() == 1
            && matches!(
                self.nodes.first().map(|node| &node.kind),
                Some(EffectGraphNodeKind::Source)
            )
    }

    pub fn node(&self, id: EffectGraphNodeId) -> Option<&EffectGraphNode> {
        self.nodes.iter().find(|node| node.id == id)
    }

    /// Return a compact diagnostic hash.
    ///
    /// Matching values do not establish semantic equality.
    pub fn signature_hash(&self) -> u64 {
        self.semantic_identity().diagnostic_hash()
    }

    fn semantic_identity(&self) -> EffectGraphIdentity {
        EffectGraphIdentity::from_graph(self)
    }

    pub(crate) fn retained_bytes_estimate(&self) -> usize {
        let node_heap_bytes = self
            .nodes
            .iter()
            .map(|node| match &node.kind {
                EffectGraphNodeKind::UnaryEffect { op, .. }
                | EffectGraphNodeKind::DomainEffect { op, .. }
                | EffectGraphNodeKind::CustomSource { op, .. } => {
                    render_op_retained_bytes_estimate(op)
                }
                EffectGraphNodeKind::MaskSource {
                    shape: mondrian_core::mask_data::MaskShape::Path { points, .. },
                    ..
                } => points
                    .capacity()
                    .saturating_mul(std::mem::size_of::<mondrian_core::mask_data::BezierPoint>()),
                EffectGraphNodeKind::MultiInput { inputs, .. } => {
                    inputs.capacity().saturating_mul(std::mem::size_of::<EffectGraphNodeId>())
                }
                EffectGraphNodeKind::AuxiliaryEffect { op, .. } => {
                    render_op_retained_bytes_estimate(op)
                }
                EffectGraphNodeKind::MultiSource { sources, effect, .. } => {
                    std::mem::size_of_val(sources.as_ref())
                        .saturating_add(render_op_retained_bytes_estimate(&effect.render_op()))
                }
                EffectGraphNodeKind::GrainSampleBoxes { placement, .. } => {
                    placement.boxes().map_or(0, |boxes| boxes.retained_bytes())
                }
                EffectGraphNodeKind::ExternalInput { .. }
                | EffectGraphNodeKind::Source
                | EffectGraphNodeKind::Blend { .. }
                | EffectGraphNodeKind::Mask { .. }
                | EffectGraphNodeKind::MaskCombine { .. }
                | EffectGraphNodeKind::MatteMix { .. }
                | EffectGraphNodeKind::PreviewWindow { .. }
                | EffectGraphNodeKind::MaskSource { .. } => 0,
            })
            .fold(0_usize, usize::saturating_add);
        std::mem::size_of::<Self>()
            .saturating_add(
                self.nodes.capacity().saturating_mul(std::mem::size_of::<EffectGraphNode>()),
            )
            .saturating_add(node_heap_bytes)
    }
}

fn render_op_retained_bytes_estimate(op: &EffectRenderOp) -> usize {
    match op {
        EffectRenderOp::Lut3D { lut, .. } | EffectRenderOp::ColorProfileConverter { lut, .. } => {
            lut.retained_bytes_estimate()
        }
        EffectRenderOp::WaveWorld { grade } => grade.retained_bytes(),
        EffectRenderOp::StabilizationWarp { warp } => {
            warp.reprojection.as_deref().map_or(0, std::mem::size_of_val)
        }
        EffectRenderOp::Caustics { grade } => std::mem::size_of_val(grade.as_ref()),
        EffectRenderOp::Foam { grade } => grade.retained_bytes(),
        EffectRenderOp::CardField { grade } => std::mem::size_of_val(grade.as_ref()),
        EffectRenderOp::Shatter { grade } => grade.retained_bytes(),
        EffectRenderOp::Qualifier { qualifier } => qualifier.retained_bytes_estimate(),
        EffectRenderOp::QualifierKeyer { keyer } => keyer.retained_bytes_estimate(),
        EffectRenderOp::HdrGrading { grade } => grade.retained_bytes_estimate(),
        EffectRenderOp::MultiIdMatte { selection, .. } => selection.retained_bytes(),
        EffectRenderOp::MotionWarp { grade } => grade.retained_bytes(),
        EffectRenderOp::MotionInterpolate { grade } => grade.retained_bytes(),
        EffectRenderOp::PointTrails { grade } => grade.retained_bytes(),
        EffectRenderOp::Glass { lighting: Some(lighting), .. } => lighting.retained_bytes(),
        EffectRenderOp::ParticleSystem { particles, paths, .. } => {
            std::mem::size_of::<EffectRenderOp>()
                .saturating_add(std::mem::size_of_val(particles.as_ref()))
                .saturating_add(paths.as_ref().map_or(0, |p| p.retained_bytes()))
        }
        EffectRenderOp::Custom { key, params, cache_key, processor, .. } => {
            let params_bytes = serde_json::to_vec(params).map_or(512, |bytes| bytes.len().max(512));
            std::mem::size_of::<EffectRenderOp>()
                .saturating_add(key.capacity())
                .saturating_add(params_bytes)
                .saturating_add(cache_key.as_ref().map_or(0, String::capacity))
                .saturating_add(processor.as_ref().map_or(0, |binding| {
                    512_usize.saturating_add(binding.binary_parameters_retained_bytes())
                }))
        }
        _ => std::mem::size_of::<EffectRenderOp>(),
    }
}

/// Stable code for one working precision inside the identity byte stream.
fn working_precision_identity_code(precision: crate::EffectWorkingPrecision) -> u8 {
    match precision {
        crate::EffectWorkingPrecision::NormalizedU8 => 0,
        crate::EffectWorkingPrecision::Float16 => 1,
        crate::EffectWorkingPrecision::Float32 => 2,
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct EffectExecutionSchedule {
    pub(crate) ordered_nodes: Vec<EffectGraphNodeId>,
}

/// Frozen author address for one host raster, kept outside the pixel graph.
/// Prepared Definition ownership seals the Effect/parameter provenance; the
/// host resolves this reference and supplies the raster to the matching slot.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AuxiliarySourceBinding {
    producer: EffectGraphNodeId,
    slot: u32,
    effect_id: mondrian_core::EffectId,
    parameter_id: mondrian_core::ParameterId,
    authored_reference: mondrian_core::VisualSourceReference,
    reference: mondrian_core::VisualSourceReference,
}

impl AuxiliarySourceBinding {
    /// ExternalInput producer owned by the consuming Definition stage.
    pub const fn producer(&self) -> EffectGraphNodeId {
        self.producer
    }
    /// Raster slot to populate before executing the compiled graph.
    pub const fn slot(&self) -> u32 {
        self.slot
    }
    /// Frozen author instance that selected this source.
    pub const fn effect_id(&self) -> mondrian_core::EffectId {
        self.effect_id
    }
    /// Definition-stable source parameter, independent of its UI path.
    pub const fn parameter_id(&self) -> &mondrian_core::ParameterId {
        &self.parameter_id
    }
    /// Source address and effective exact retiming, without decoded resources.
    pub const fn reference(&self) -> mondrian_core::VisualSourceReference {
        self.reference
    }

    pub(crate) const fn authored_reference(&self) -> mondrian_core::VisualSourceReference {
        self.authored_reference
    }

    pub(crate) fn remapped(&self, producer: EffectGraphNodeId, slot: u32) -> Self {
        Self { producer, slot, ..self.clone() }
    }
}

/// A host raster from another time on this Definition's entering edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EffectInputHistoryBinding {
    producer: EffectGraphNodeId,
    slot: u32,
    offset: TimelineTime,
}

impl EffectInputHistoryBinding {
    /// ExternalInput producer owned by the consuming stage.
    pub const fn producer(self) -> EffectGraphNodeId {
        self.producer
    }

    /// Required raster slot in the compiled graph.
    pub const fn slot(self) -> u32 {
        self.slot
    }

    /// Exact offset from the consumer's author time.
    pub const fn offset(self) -> TimelineTime {
        self.offset
    }

    pub(crate) const fn remapped(self, producer: EffectGraphNodeId, slot: u32) -> Self {
        Self { producer, slot, ..self }
    }
}

/// A short-lived invocation may outlive its borrow of the graph (for example
/// when temporal evaluation resumes). Pin the existing table, not a copy of
/// the stage's contracts, proofs and auxiliary metadata. Only the compiled
/// graph can pair an index with the table in which it was validated.
#[derive(Clone)]
pub(crate) struct ProcessorInputStage {
    stages: Arc<[CompiledEffectStageBinding]>,
    index: usize,
}

impl ProcessorInputStage {
    pub(crate) fn binding(&self) -> &CompiledEffectStageBinding {
        &self.stages[self.index]
    }
}

/// A sealed built-in may continue on the device after its CPU mask leaves
/// have been rasterized. This does not change the whole-stage contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum NativeMaskPipeline {
    Fill,
    ObjectRemoval,
}

impl NativeMaskPipeline {
    fn admits(self, kind: &EffectGraphNodeKind) -> bool {
        match (self, kind) {
            (_, EffectGraphNodeKind::MaskCombine { .. })
            | (
                Self::Fill,
                EffectGraphNodeKind::AuxiliaryEffect {
                    op: EffectRenderOp::Fill { .. },
                    role: AuxiliaryRole::Matte,
                    ..
                },
            )
            | (
                Self::ObjectRemoval,
                EffectGraphNodeKind::AuxiliaryEffect {
                    op: EffectRenderOp::CleanPlate { .. },
                    role: AuxiliaryRole::Layer,
                    ..
                },
            )
            | (Self::ObjectRemoval, EffectGraphNodeKind::MatteMix { .. }) => true,
            (
                Self::ObjectRemoval,
                EffectGraphNodeKind::DomainEffect { op, domain_contract, .. },
            ) => crate::box_blur::MatteFeatherKernel::for_graph_op(op, *domain_contract).is_some(),
            _ => false,
        }
    }
}

/// Frozen Definition ownership and host-reference evidence for one graph stage.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CompiledEffectStageBinding {
    stage_index: usize,
    contract: EffectExecutionContract,
    input_value: EffectGraphValue,
    output_value: EffectGraphValue,
    emitted_nodes: Arc<[EffectGraphNodeId]>,
    origin: Option<EffectStageOrigin>,
    origin_proof: Option<Arc<()>>,
    auxiliary_sources: Arc<[AuxiliarySourceBinding]>,
    input_history: Arc<[EffectInputHistoryBinding]>,
    auxiliary_preview_fallback: Option<crate::AuxiliaryPreviewFallback>,
    native_mask_pipeline: Option<NativeMaskPipeline>,
    primary_history_is_explicit: bool,
    pub(crate) sequential_sample:
        Option<Arc<(crate::EffectFrameContext, mondrian_core::TimelineTime)>>,
}

/// Authored position of a stage in the program that compiled it. A shared grade
/// may appear more than once in one program, so its assignment is significant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EffectStageOrigin {
    /// Clip stack position.
    Stack {
        /// Index in the authored stack.
        index: usize,
    },
    /// Stage compiled within a standalone grade graph.
    GradeLocal {
        /// Owning node in that graph.
        node: mondrian_core::GradeGraphNodeId,
    },
    /// Grade assignment before the Clip stack.
    BeforeGrade {
        /// Index in the program's ordered pre-Clip assignments.
        assignment: usize,
        /// Owning node in the assigned graph.
        node: mondrian_core::GradeGraphNodeId,
    },
    /// Grade assignment after the Clip stack.
    AfterGrade {
        /// Index in the program's ordered post-stack assignments.
        assignment: usize,
        /// Owning node in the assigned graph.
        node: mondrian_core::GradeGraphNodeId,
    },
}

impl CompiledEffectStageBinding {
    pub(crate) fn new(
        stage_index: usize,
        contract: EffectExecutionContract,
        input_value: EffectGraphValue,
        output_value: EffectGraphValue,
        emitted_nodes: impl Into<Arc<[EffectGraphNodeId]>>,
    ) -> Self {
        Self {
            stage_index,
            contract,
            input_value,
            output_value,
            emitted_nodes: emitted_nodes.into(),
            origin: None,
            origin_proof: None,
            auxiliary_sources: Arc::from([]),
            input_history: Arc::from([]),
            auxiliary_preview_fallback: None,
            native_mask_pipeline: None,
            primary_history_is_explicit: false,
            sequential_sample: None,
        }
    }

    pub(crate) fn with_origin(mut self, origin: Option<EffectStageOrigin>) -> Self {
        self.origin = origin;
        self.origin_proof = None;
        self
    }

    pub(crate) fn with_auxiliary_sources(mut self, sources: Arc<[AuxiliarySourceBinding]>) -> Self {
        self.auxiliary_sources = sources;
        self
    }

    pub(crate) fn with_input_history(mut self, history: Arc<[EffectInputHistoryBinding]>) -> Self {
        self.input_history = history;
        self
    }

    pub(crate) fn with_native_mask_pipeline(
        mut self,
        pipeline: Option<NativeMaskPipeline>,
    ) -> Self {
        self.native_mask_pipeline = pipeline;
        self
    }

    pub(crate) fn native_mask_pipeline(&self) -> Option<NativeMaskPipeline> {
        self.native_mask_pipeline
    }

    pub(crate) fn with_explicit_primary_history(mut self, explicit: bool) -> Self {
        self.primary_history_is_explicit = explicit;
        self
    }

    pub(crate) fn primary_history_is_explicit(&self) -> bool {
        self.primary_history_is_explicit
    }

    /// Explicit host addresses attached to ExternalInput values emitted by this stage.
    pub fn auxiliary_sources(&self) -> &[AuxiliarySourceBinding] {
        &self.auxiliary_sources
    }

    /// Historical inputs that must be bound against this exact stage's entering edge.
    pub fn input_history(&self) -> &[EffectInputHistoryBinding] {
        &self.input_history
    }

    /// Explicit advisory for an identity stage admitted only by Preview policy.
    pub fn auxiliary_preview_fallback(&self) -> Option<&crate::AuxiliaryPreviewFallback> {
        self.auxiliary_preview_fallback.as_ref()
    }

    pub(crate) fn with_auxiliary_preview_fallback(
        mut self,
        fallback: Option<crate::AuxiliaryPreviewFallback>,
    ) -> Self {
        self.auxiliary_preview_fallback = fallback;
        self
    }

    pub(crate) fn origin(&self) -> Option<EffectStageOrigin> {
        self.origin
    }

    pub(crate) fn sealed_origin(&self) -> Option<(EffectStageOrigin, &Arc<()>)> {
        Some((self.origin?, self.origin_proof.as_ref()?))
    }

    pub(crate) fn seal_origin(&mut self, proof: &Arc<()>) {
        self.origin_proof = self.origin.map(|_| Arc::clone(proof));
    }

    pub(crate) fn reuse_origin(&mut self, original: &Self) {
        debug_assert_eq!(self.origin(), original.origin());
        self.origin_proof = original.origin_proof.clone();
    }

    pub(crate) fn shares_origin(&self, other: &Self) -> bool {
        self.origin.is_some()
            && self.origin == other.origin
            && matches!((&self.origin_proof, &other.origin_proof), (Some(a), Some(b)) if Arc::ptr_eq(a, b))
    }

    /// Conservative controlled immutable metadata, including shared backing.
    pub(crate) fn heap_bytes_estimate(&self) -> usize {
        self.emitted_nodes
            .len()
            .saturating_mul(std::mem::size_of::<EffectGraphNodeId>())
            .saturating_add(
                self.auxiliary_sources
                    .len()
                    .saturating_mul(std::mem::size_of::<AuxiliarySourceBinding>()),
            )
            .saturating_add(
                self.auxiliary_sources
                    .iter()
                    .map(|source| source.parameter_id.storage_owner().capacity())
                    .fold(0usize, usize::saturating_add),
            )
            .saturating_add(
                self.input_history
                    .len()
                    .saturating_mul(std::mem::size_of::<EffectInputHistoryBinding>()),
            )
            .saturating_add(if self.origin_proof.is_some() {
                2 * std::mem::size_of::<usize>()
            } else {
                0
            })
            .saturating_add(self.sequential_sample.as_deref().map_or(0, |sample| {
                std::mem::size_of_val(sample) + 2 * std::mem::size_of::<usize>()
            }))
    }

    /// Definition-stage index in [`EffectExecutionEnvelope::stages`].
    pub const fn stage_index(&self) -> usize {
        self.stage_index
    }

    /// Exact Definition-owned execution contract.
    pub const fn contract(&self) -> EffectExecutionContract {
        self.contract
    }

    /// Graph value entering the Definition evaluator.
    pub const fn input_value(&self) -> EffectGraphValue {
        self.input_value
    }

    /// Graph value selected when the Definition evaluator completed.
    pub const fn output_value(&self) -> EffectGraphValue {
        self.output_value
    }

    /// Every node emitted by this stage, including reachable internal branch
    /// values. Empty means the evaluated Definition was an identity.
    pub fn emitted_nodes(&self) -> &[EffectGraphNodeId] {
        &self.emitted_nodes
    }
}

#[derive(Debug, Clone)]
pub struct CompiledEffectGraph {
    graph: EffectRenderGraph,
    identity: EffectGraphIdentity,
    schedule: EffectExecutionSchedule,
    node_use_counts: HashMap<EffectGraphNodeId, usize>,
    node_profiles: HashMap<EffectGraphNodeId, CompiledEffectNodeProfile>,
    output_cache_policy: EffectCachePolicy,
    estimated_cost: u32,
    output_cache_enabled: bool,
    signature_hash: u64,
    /// Required host auxiliary rasters, in declaration order.
    auxiliary_inputs: Arc<[AuxiliaryInputSpec]>,
    /// Explicit domain transitions and blockers required by this graph.
    domain_plan: CompiledEffectDomainPlan,
    /// Definition-bound or conservatively implementation-derived execution
    /// requirements. Every executable graph carries this single planning
    /// authority.
    execution_envelope: EffectExecutionEnvelope,
    /// Exact Definition-stage ownership of emitted graph values.
    stage_bindings: Arc<[CompiledEffectStageBinding]>,
    /// Exact modes implemented and Definition-admitted for each reachable
    /// executable node.
    node_execution_modes: HashMap<EffectGraphNodeId, EffectExecutionModes>,
    /// Exact implementation/provider association admission retained by the sole IR.
    node_alpha_contracts: HashMap<EffectGraphNodeId, crate::EffectAlphaContract>,
    /// Aggregate of frozen providers in the reachable execution schedule.
    image_scale_requirement: crate::EffectImageScaleRequirement,
}

enum StageAuxiliary<'a> {
    Weighted(
        crate::data_plane::PlaneKind,
        &'a std::sync::Arc<crate::data_plane::multi_id::MultiIdList>,
    ),
    TimeResult(crate::time_displacement::TimeDisplacementGrade, u32),
    Plate(crate::clean_plate::CleanPlateGrade),
    Plane(crate::data_plane::PlaneKind),
}

impl EffectRenderOp {
    /// All consumers of original numeric planes observe the source grid,
    /// regardless of which spatial kernel processes the plane.
    fn stage_plane(&self) -> Option<StageAuxiliary<'_>> {
        let plane = match self {
            Self::MultiIdMatte { grade, selection } => {
                return Some(StageAuxiliary::Weighted(grade.plane(), selection));
            }
            Self::DataMatte { grade } => grade.plane(),
            Self::ChannelExtract { grade } => grade.plane(),
            Self::AmbientOcclusion { grade } => grade.plane(),
            Self::FieldDepth { .. } => crate::data_plane::PlaneKind::Depth,
            Self::DepthBlur { grade } => grade.source_plane()?,
            _ => return None,
        };
        Some(StageAuxiliary::Plane(plane))
    }
}

impl CompiledEffectGraph {
    /// Test execution on independent CPU owners using the reachable IR.
    /// Planned temporal inputs are allowed. Their graphs and resources are
    /// admitted separately by the visual closure that resolves them.
    pub fn permits_independent_cpu_owners(&self) -> bool {
        !self.execution_envelope.requires_continuity_session()
            && self
                .execution_envelope
                .admit_execution_mode(
                    EffectProcessingBackend::Cpu,
                    EffectWorkingPrecision::Float32,
                )
                .is_ok()
            && self.schedule.ordered_nodes.iter().all(|id| {
                self.graph.node(*id).is_some_and(|node| match &node.kind {
                    EffectGraphNodeKind::CustomSource {
                        op: EffectRenderOp::Custom { processor, .. },
                        ..
                    }
                    | EffectGraphNodeKind::UnaryEffect {
                        op: EffectRenderOp::Custom { processor, .. },
                        ..
                    }
                    | EffectGraphNodeKind::DomainEffect {
                        op: EffectRenderOp::Custom { processor, .. },
                        ..
                    } => processor
                        .as_ref()
                        .is_some_and(CustomEffectProcessorBinding::permits_independent_cpu_owners),
                    _ => true,
                })
            })
    }

    /// Whether a reachable provider has an independently sized image output.
    /// A viewport consumer must use the complete-image action for this graph;
    /// this is not a GPU or temporal execution capability claim.
    pub fn has_image_output_processors(&self) -> bool {
        self.schedule.ordered_nodes.iter().any(|id| {
            matches!(self.graph.node(*id).map(|node| &node.kind),
                Some(EffectGraphNodeKind::CustomSource {
                    op: EffectRenderOp::Custom { processor: Some(binding), .. }, ..
                } | EffectGraphNodeKind::UnaryEffect {
                    op: EffectRenderOp::Custom { processor: Some(binding), .. }, ..
                } | EffectGraphNodeKind::DomainEffect {
                    op: EffectRenderOp::Custom { processor: Some(binding), .. }, ..
                }) if binding.supports_image_output())
        })
    }

    /// Immutable render graph owned by this compiled IR.
    pub const fn graph(&self) -> &EffectRenderGraph {
        &self.graph
    }

    fn reachable_analysis_sources(
        &self,
        include_tracking: bool,
    ) -> impl Iterator<Item = crate::tracking::AnalysisSource> + '_ {
        self.schedule
            .ordered_nodes
            .iter()
            .filter_map(move |id| match &self.graph.node(*id)?.kind {
                EffectGraphNodeKind::UnaryEffect { op, .. }
                | EffectGraphNodeKind::DomainEffect { op, .. } => match op {
                    EffectRenderOp::MotionWarp { grade } if include_tracking => grade.source(),
                    EffectRenderOp::PointTrails { grade } if include_tracking => grade.source(),
                    EffectRenderOp::StabilizationWarp { warp } => warp.source(),
                    _ => None,
                },
                EffectGraphNodeKind::MultiSource {
                    effect: crate::MultiSourceEffect::Stabilization(grade),
                    ..
                } => grade.source(),
                _ => None,
            })
    }

    /// Original media admitted for each reachable authored stabilization warp.
    pub fn stabilization_sources(
        &self,
    ) -> impl Iterator<Item = crate::stabilization::StabilizationSource> + '_ {
        self.reachable_analysis_sources(false)
    }

    /// Original media used by measured point tracks and stabilization warps.
    pub fn analysis_sources(&self) -> impl Iterator<Item = crate::tracking::AnalysisSource> + '_ {
        self.reachable_analysis_sources(true)
    }
    /// A camera is consumed by either a single-source panorama or an
    /// environment chart supplied through a visual source port.
    pub fn requires_scene_camera(&self) -> bool {
        self.schedule.ordered_nodes.iter().any(|id| {
            self.graph.node(*id).is_some_and(|node| {
                matches!(
                    node.kind,
                    EffectGraphNodeKind::UnaryEffect {
                        op: EffectRenderOp::EnvironmentMap { .. },
                        ..
                    } | EffectGraphNodeKind::DomainEffect {
                        op: EffectRenderOp::EnvironmentMap { .. },
                        ..
                    } | EffectGraphNodeKind::AuxiliaryEffect {
                        op: EffectRenderOp::EnvironmentMap { .. },
                        ..
                    }
                )
            })
        })
    }

    /// Rebind only directional consumers. Producer addresses and prepared
    /// lifetime decisions stay attached to the original stage.
    pub fn bind_scene_camera(
        self: &Arc<Self>,
        camera: crate::environment_map::EnvironmentCamera,
    ) -> Arc<Self> {
        if !self.requires_scene_camera() {
            return Arc::clone(self);
        }
        let mut graph = self.graph.clone();
        for node in &mut graph.nodes {
            if let EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::EnvironmentMap { grade },
                ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::EnvironmentMap { grade },
                ..
            }
            | EffectGraphNodeKind::AuxiliaryEffect {
                op: EffectRenderOp::EnvironmentMap { grade },
                ..
            } = &mut node.kind
            {
                *grade = Arc::new(grade.with_camera(camera));
            }
        }
        self.with_bound_graph(graph)
    }

    /// Whether a reachable operation consumes Sequence lighting.
    pub fn requires_scene_lighting(&self) -> bool {
        self.scene_dependencies().next().is_some()
    }

    /// Whether any frozen light needs physical coordinates. Ambient light
    /// and empty scenes can be evaluated before raster placement is known.
    pub fn requires_scene_projection(&self) -> bool {
        self.scene_dependencies().any(|uses_geometry| uses_geometry)
    }

    // One item for each reachable consumer, describing its geometric dependency.
    fn scene_dependencies(&self) -> impl Iterator<Item = bool> + '_ {
        self.schedule
            .ordered_nodes
            .iter()
            .filter_map(|id| match &self.graph.node(*id)?.kind {
                EffectGraphNodeKind::UnaryEffect { op, .. }
                | EffectGraphNodeKind::DomainEffect { op, .. }
                | EffectGraphNodeKind::AuxiliaryEffect { op, .. } => match op {
                    EffectRenderOp::Glass { grade, lighting, .. }
                        if grade.uses_composition_lights() =>
                    {
                        Some(lighting.as_ref().is_some_and(|scene| scene.light_count() > 0))
                    }
                    _ => None,
                },
                EffectGraphNodeKind::MultiSource {
                    effect: crate::MultiSourceEffect::Caustics(grade),
                    ..
                } if grade.uses_composition_lights() => Some(grade.requires_projection()),
                _ => None,
            })
    }

    /// Compatibility entry point for hosts that already bind Glass.
    pub fn bind_glass_lighting(
        self: &Arc<Self>,
        lighting: Option<&Arc<crate::GlassSceneLighting>>,
        projection: Option<crate::GlassProjection>,
    ) -> Arc<Self> {
        self.bind_scene_lighting(lighting, projection)
    }

    /// Bind the owning Sequence's frozen lights and/or actual layer geometry.
    /// Keep stage and auxiliary addresses intact, rebuilding pixel identity
    /// from the subset of the scene each effect actually consumes.
    pub fn bind_scene_lighting(
        self: &Arc<Self>,
        lighting: Option<&Arc<crate::SceneLighting>>,
        projection: Option<crate::SceneProjection>,
    ) -> Arc<Self> {
        if !self.requires_scene_lighting() {
            return Arc::clone(self);
        }
        let mut graph = self.graph.clone();
        for node in &mut graph.nodes {
            match &mut node.kind {
                EffectGraphNodeKind::UnaryEffect { op, .. }
                | EffectGraphNodeKind::DomainEffect { op, .. }
                | EffectGraphNodeKind::AuxiliaryEffect { op, .. } => {
                    if let EffectRenderOp::Glass { grade, lighting: bound, projection: geometry } =
                        op
                        && grade.uses_composition_lights()
                    {
                        if let Some(lighting) = lighting {
                            *bound = Some(Arc::clone(lighting));
                        }
                        if let Some(projection) = projection {
                            *geometry = Some(projection);
                        }
                    }
                }
                EffectGraphNodeKind::MultiSource {
                    effect: crate::MultiSourceEffect::Caustics(grade),
                    ..
                } if grade.uses_composition_lights() => {
                    if let Some(lighting) = lighting {
                        *grade = Arc::new(grade.with_scene_lighting(Arc::clone(lighting)));
                    }
                    if projection.is_some() {
                        *grade = Arc::new(grade.with_projection(projection));
                    }
                }
                _ => {}
            }
        }
        self.with_bound_graph(graph)
    }

    /// Pending fixed-source analysis on reachable nodes. The host may resolve
    /// one profile for a request shared by several stages.
    pub fn grain_calibration_requests(
        &self,
    ) -> impl Iterator<Item = crate::grain_calibration::GrainCalibrationRequest> + '_ {
        self.schedule
            .ordered_nodes
            .iter()
            .filter_map(|id| match &self.graph.node(*id)?.kind {
                EffectGraphNodeKind::UnaryEffect { op, .. }
                | EffectGraphNodeKind::DomainEffect { op, .. } => match op {
                    EffectRenderOp::TemporalGrain { grade } => grade.calibration(),
                    EffectRenderOp::SpatialGrain { grade } => grade.calibration(),
                    EffectRenderOp::FilmGrain { grade } => grade.calibration(),
                    _ => None,
                },
                EffectGraphNodeKind::GrainSampleBoxes { placement, .. } => placement.request(),
                _ => None,
            })
    }

    /// Freeze calibration and the admitted signed taps before expanding time.
    ///
    /// A missing profile disables both grain filters. Only taps from the
    /// authored window can survive admission, and the validated graph's stage
    /// topology and conservative execution envelope remain valid.
    pub fn bind_grain_calibration(
        self: &Arc<Self>,
        mut resolve: impl FnMut(
            crate::grain_calibration::GrainCalibrationRequest,
        ) -> Result<Option<[f32; 3]>, String>,
        admit_offset: impl FnMut(mondrian_core::TimelineTime) -> Result<bool, String>,
    ) -> Result<Arc<Self>, String> {
        self.bind_grain_calibration_inner(|request| Ok((resolve(request)?, None)), admit_offset)
    }

    /// Bind filters and source observations from the same admitted media sample.
    pub fn bind_grain_calibration_from_media(
        self: &Arc<Self>,
        mut resolve: impl FnMut(
            crate::grain_calibration::GrainCalibrationRequest,
        ) -> Result<
            Option<crate::grain_calibration::GrainCalibrationObservation>,
            String,
        >,
        admit_offset: impl FnMut(mondrian_core::TimelineTime) -> Result<bool, String>,
    ) -> Result<Arc<Self>, String> {
        self.bind_grain_calibration_inner(
            |request| {
                let observation = resolve(request)?;
                let sigma = observation
                    .as_ref()
                    .and_then(|value| value.profile.as_ref())
                    .map(|profile| profile.sigma);
                Ok((sigma, observation))
            },
            admit_offset,
        )
    }

    fn bind_grain_calibration_inner(
        self: &Arc<Self>,
        mut resolve: impl FnMut(
            crate::grain_calibration::GrainCalibrationRequest,
        ) -> Result<
            (
                Option<[f32; 3]>,
                Option<crate::grain_calibration::GrainCalibrationObservation>,
            ),
            String,
        >,
        mut admit_offset: impl FnMut(mondrian_core::TimelineTime) -> Result<bool, String>,
    ) -> Result<Arc<Self>, String> {
        use crate::grain_calibration::{GrainSampleBoxPlacement, GrainSampleBoxes};
        if self.grain_calibration_requests().next().is_none() {
            return Ok(Arc::clone(self));
        }
        let mut profiles = HashMap::new();
        for request in self.grain_calibration_requests() {
            if let std::collections::hash_map::Entry::Vacant(entry) = profiles.entry(request) {
                entry.insert(resolve(request)?);
            }
        }
        let mut graph = self.graph.clone();
        for node in &mut graph.nodes {
            if let EffectGraphNodeKind::GrainSampleBoxes { placement, .. } = &mut node.kind
                && let GrainSampleBoxPlacement::Pending { request, color } = placement
                && let Some((_, observation)) = profiles.get(request)
            {
                let observation = observation.as_ref().ok_or_else(|| {
                    format!(
                        "grain sample display requires admitted source frame {}",
                        request.frame_index()
                    )
                })?;
                let windows =
                    observation.profile.as_ref().map_or(&[][..], |profile| &profile.windows);
                let boxes = GrainSampleBoxes::new(observation.picture.extent, windows, *color)
                    .ok_or_else(|| {
                        "grain sample windows do not match the admitted picture".to_owned()
                    })?;
                *placement = GrainSampleBoxPlacement::Bound {
                    boxes: Arc::new(boxes),
                    picture: observation.picture,
                };
                continue;
            }
            let (EffectGraphNodeKind::UnaryEffect { op, .. }
            | EffectGraphNodeKind::DomainEffect { op, .. }) = &mut node.kind
            else {
                continue;
            };
            match op {
                EffectRenderOp::TemporalGrain { grade } => {
                    if let Some((sigma, _)) = grade.calibration().and_then(|key| profiles.get(&key))
                    {
                        *grade = grade.bind_calibration(*sigma, &mut admit_offset)?;
                    }
                }
                EffectRenderOp::SpatialGrain { grade } => {
                    if let Some((sigma, _)) = grade.calibration().and_then(|key| profiles.get(&key))
                    {
                        *grade = grade
                            .bind_calibration(sigma.unwrap_or([0.0; 3]))
                            .map_err(|error| error.to_string())?;
                    }
                }
                EffectRenderOp::FilmGrain { grade } => {
                    if let Some((sigma, observation)) =
                        grade.calibration().and_then(|key| profiles.get(&key))
                    {
                        if sigma.is_some() && observation.is_none() {
                            return Err(
                                "source grain matching requires a measured texture profile"
                                    .to_owned(),
                            );
                        }
                        grade.bind_calibration(observation.as_ref())?;
                    }
                }
                _ => {}
            }
        }
        Ok(self.with_bound_graph(graph))
    }

    /// Return the admitted fixed picture and its Definition stage for one slot.
    pub fn grain_sample_picture(
        &self,
        slot: u32,
    ) -> Option<(usize, crate::grain_calibration::GrainSamplePicture)> {
        use crate::grain_calibration::GrainSampleBoxPlacement;
        self.schedule.ordered_nodes.iter().find_map(|id| {
            let EffectGraphNodeKind::GrainSampleBoxes {
                input,
                placement: GrainSampleBoxPlacement::Bound { picture, .. },
            } = &self.graph.node(*id)?.kind else { return None };
            if !matches!(&self.graph.node(*input)?.kind, EffectGraphNodeKind::ExternalInput { slot: candidate, .. } if *candidate == slot) {
                return None;
            }
            self.stage_bindings.iter().find(|stage| stage.emitted_nodes().contains(id))
                .map(|stage| (stage.stage_index(), *picture))
        })
    }

    fn with_bound_graph(&self, graph: EffectRenderGraph) -> Arc<Self> {
        let mut compiled = self.clone();
        let identity = graph.semantic_identity();
        compiled.signature_hash = identity.diagnostic_hash();
        compiled.identity = identity;
        compiled.node_profiles = compile_effect_node_profiles(&graph, &self.schedule)
            .expect("binding render values preserves the validated graph schedule");
        constrain_cache_profiles_by_execution_envelope(
            &mut compiled.node_profiles,
            &self.execution_envelope,
        );
        compiled.graph = graph;
        Arc::new(compiled)
    }

    /// Whether this frozen output can observe the original entering image.
    /// Inspect the reachable IR, not individual provider roles. This says
    /// nothing about temporal availability or native prefix Source services.
    pub fn requires_source_image(&self) -> bool {
        self.schedule.ordered_nodes.iter().any(|id| {
            self.graph
                .node(*id)
                .is_some_and(|node| matches!(node.kind, EffectGraphNodeKind::Source))
        })
    }

    /// Whether a reachable direct-input or compiler-bound named processor needs
    /// the original host source service. Declaration metadata alone grants none.
    pub fn requires_processor_input_service(&self) -> bool {
        self.schedule.ordered_nodes.iter().any(|node| {
            self.graph.node(*node).is_some_and(|graph_node| match &graph_node.kind {
                EffectGraphNodeKind::CustomSource {
                    op: EffectRenderOp::Custom { processor: Some(binding), .. },
                    ..
                } => binding.checked_named_inputs().is_some(),
                EffectGraphNodeKind::UnaryEffect {
                    op: EffectRenderOp::Custom { processor: Some(binding), .. },
                    ..
                }
                | EffectGraphNodeKind::DomainEffect {
                    op: EffectRenderOp::Custom { processor: Some(binding), .. },
                    ..
                } => {
                    self.processor_input_stage(*node).is_some() && binding.requires_input_service()
                }
                _ => false,
            })
        })
    }

    /// Select only a Custom node that directly consumes its Definition input.
    pub(crate) fn processor_input_stage(
        &self,
        node: EffectGraphNodeId,
    ) -> Option<&CompiledEffectStageBinding> {
        self.processor_input_index(node).map(|index| &self.stage_bindings[index])
    }

    pub(crate) fn pin_processor_input_stage(
        &self,
        node: EffectGraphNodeId,
    ) -> Option<ProcessorInputStage> {
        let index = self.processor_input_index(node)?;
        Some(ProcessorInputStage { stages: Arc::clone(&self.stage_bindings), index })
    }

    fn processor_input_index(&self, node: EffectGraphNodeId) -> Option<usize> {
        let input = match &self.graph.node(node)?.kind {
            EffectGraphNodeKind::UnaryEffect { input, op: EffectRenderOp::Custom { .. } }
            | EffectGraphNodeKind::DomainEffect {
                input, op: EffectRenderOp::Custom { .. }, ..
            } => *input,
            _ => return None,
        };
        self.stage_bindings
            .iter()
            .position(|stage| stage.emitted_nodes().contains(&node) && stage.input_value() == input)
    }

    pub(crate) const fn identity(&self) -> &EffectGraphIdentity {
        &self.identity
    }

    /// Return the complete strong semantic fingerprint used by cross-Module
    /// execution and presentation identities.
    ///
    /// Effects-owned cache equality still compares the complete canonical
    /// identity; this fingerprint is for typed keys that must cross crate or
    /// registration seams.
    pub const fn semantic_fingerprint(&self) -> [u8; 32] {
        self.identity.semantic_fingerprint
    }

    /// Immutable topological execution schedule used by effects-owned
    /// executors and backend planners.
    pub(crate) const fn schedule(&self) -> &EffectExecutionSchedule {
        &self.schedule
    }

    /// Remaining-use template used for execution-buffer liveness.
    pub const fn node_use_counts(&self) -> &HashMap<EffectGraphNodeId, usize> {
        &self.node_use_counts
    }

    /// Immutable per-node subtree and cache profiles.
    pub const fn node_profiles(&self) -> &HashMap<EffectGraphNodeId, CompiledEffectNodeProfile> {
        &self.node_profiles
    }

    /// Conservative cross-call reuse contract for the complete output.
    pub const fn output_cache_policy(&self) -> EffectCachePolicy {
        self.output_cache_policy
    }

    /// Render-scale restriction of the reachable frozen providers.
    /// Dead or disabled effects do not contribute to this requirement.
    pub const fn image_scale_requirement(&self) -> crate::EffectImageScaleRequirement {
        self.image_scale_requirement
    }

    /// Compiler-estimated relative output cost.
    pub const fn estimated_cost(&self) -> u32 {
        self.estimated_cost
    }

    /// Whether the complete output is eligible for the effects-owned cache.
    pub const fn output_cache_enabled(&self) -> bool {
        self.output_cache_enabled
    }

    /// Compact diagnostic hash for this immutable graph.
    ///
    /// Matching values do not establish semantic equality.
    pub const fn signature_hash(&self) -> u64 {
        self.signature_hash
    }

    /// Complete set of external auxiliary slots required from the caller.
    ///
    /// Slots are in declaration order. Graph-local producers require no slots.
    /// Callers must supply exactly these slots to
    /// [`crate::EffectExecutionSession::apply_compiled_rgba_f32_with_auxiliary`].
    pub fn auxiliary_inputs(&self) -> &[AuxiliaryInputSpec] {
        &self.auxiliary_inputs
    }

    /// Whether an executed node samples a second raster, including a graph-local value.
    pub fn has_auxiliary_effects(&self) -> bool {
        self.graph.nodes.iter().any(|node| {
            matches!(
                node.kind,
                EffectGraphNodeKind::AuxiliaryEffect { .. }
                    | EffectGraphNodeKind::MultiSource { .. }
            ) && self.schedule.ordered_nodes.contains(&node.id)
        })
    }

    /// Whether a reachable operation changes the primary raster extent.
    pub fn has_raster_growth(&self) -> bool {
        self.schedule
            .ordered_nodes
            .iter()
            .any(|id| self.graph.node(*id).is_some_and(|node| !node.raster_change().is_identity()))
    }

    /// Resolve output dimensions and layer origin before allocating any pixels.
    /// Growth is currently admitted on a primary chain with sampled host edges.
    pub fn output_raster_bounds(
        &self,
        primary: crate::EffectFrameExtent,
    ) -> Result<crate::EffectRasterBounds, crate::EffectFloatExecutionError> {
        let mut bounds = crate::EffectRasterBounds::from_extent(primary);
        if !self.has_raster_growth() || primary.is_empty() {
            return Ok(bounds);
        }
        let mut previous = None;
        for id in &self.schedule.ordered_nodes {
            let node = self
                .graph
                .node(*id)
                .ok_or(crate::EffectFloatExecutionError::MissingOutput { node_id: *id })?;
            match &node.kind {
                EffectGraphNodeKind::Source if previous.is_none() => {}
                EffectGraphNodeKind::ExternalInput { .. }
                    if self.external_auxiliary_is_read_only(*id) =>
                {
                    continue
                }
                EffectGraphNodeKind::UnaryEffect { input, op }
                | EffectGraphNodeKind::DomainEffect { input, op, .. }
                    if Some(*input) == previous && !matches!(op, EffectRenderOp::Custom { .. }) => {
                }
                EffectGraphNodeKind::AuxiliaryEffect { input, auxiliary, .. }
                    if Some(*input) == previous
                        && matches!(
                            self.graph.node(*auxiliary).map(|node| &node.kind),
                            Some(EffectGraphNodeKind::ExternalInput { .. })
                        )
                        && self.external_auxiliary_is_read_only(*auxiliary) => {}
                EffectGraphNodeKind::MultiSource { input, sources, .. }
                    if Some(*input) == previous
                        && sources
                            .iter()
                            .flatten()
                            .all(|id| self.external_auxiliary_is_read_only(*id)) => {}
                _ => {
                    return Err(crate::EffectFloatExecutionError::UnsupportedNode {
                        node_id: *id,
                        reason: crate::EffectFloatUnsupportedReason::UnsupportedGraphNode {
                            kind: "raster_growth_requires_a_primary_chain",
                        },
                    })
                }
            }
            bounds = node.checked_output_bounds(bounds)?;
            previous = Some(*id);
        }
        Ok(bounds)
    }

    /// Prove that an external producer is only sampled, with no owning use or conversion.
    pub(crate) fn external_auxiliary_is_read_only(&self, producer: EffectGraphNodeId) -> bool {
        self.graph.output != Some(producer)
            && !self.domain_plan.transitions.iter().any(|edge| edge.input == producer)
            && self.graph.nodes.iter().all(|node| {
                matches!(node.kind, EffectGraphNodeKind::AuxiliaryEffect { input, auxiliary, .. }
                    if auxiliary == producer && input != producer)
                    || matches!(&node.kind, EffectGraphNodeKind::MultiSource { input, sources, .. }
                        if *input != producer && sources.contains(&Some(producer)))
                    || !node.input_ids().contains(&producer)
                    || !self.schedule.ordered_nodes.contains(&node.id)
            })
    }

    /// Preview identity substitutions retained for host badges and cache admission.
    /// Export callers must refuse graphs containing any such substitution.
    pub fn auxiliary_preview_fallbacks(
        &self,
    ) -> impl Iterator<Item = &crate::AuxiliaryPreviewFallback> {
        self.stage_bindings
            .iter()
            .filter_map(|stage| stage.auxiliary_preview_fallback())
    }

    /// Frozen author reference for one host slot, when prepared through a Definition.
    /// Raw reference graphs may leave this absent and bind their rasters explicitly.
    pub fn auxiliary_source_binding(&self, slot: u32) -> Option<&AuxiliarySourceBinding> {
        self.stage_bindings
            .iter()
            .flat_map(|stage| stage.auxiliary_sources.iter())
            .find(|source| source.slot == slot)
    }

    /// Author references remain separate from the pixel graph's semantic identity.
    /// Preview/Export must include these and resolved raster identities in host cache keys.
    pub fn auxiliary_source_bindings(&self) -> impl Iterator<Item = &AuxiliarySourceBinding> {
        self.stage_bindings.iter().flat_map(|stage| stage.auxiliary_sources.iter())
    }

    /// Exact consuming stage and offset for one historical input slot.
    pub fn input_history_binding(
        &self,
        slot: u32,
    ) -> Option<(&CompiledEffectStageBinding, EffectInputHistoryBinding)> {
        self.stage_bindings.iter().find_map(|stage| {
            let binding = stage.input_history.iter().find(|binding| binding.slot == slot)?;
            Some((stage, *binding))
        })
    }

    /// Return the Definition stage and exact evaluated controls for a reduced plate slot.
    /// The window's reference pictures are owned by the host and do not occupy graph slots.
    pub fn clean_plate_binding(
        &self,
        slot: u32,
    ) -> Option<(
        &CompiledEffectStageBinding,
        crate::clean_plate::CleanPlateGrade,
    )> {
        match self.stage_auxiliary(slot)? {
            (stage, StageAuxiliary::Plate(grade)) => Some((stage, grade)),
            _ => None,
        }
    }

    /// Return the exact original-media plane required by this stage-owned slot.
    pub fn data_plane_binding(
        &self,
        slot: u32,
    ) -> Option<(&CompiledEffectStageBinding, crate::data_plane::PlaneKind)> {
        match self.stage_auxiliary(slot)? {
            (stage, StageAuxiliary::Plane(kind) | StageAuxiliary::Weighted(kind, _)) => {
                Some((stage, kind))
            }
            _ => None,
        }
    }

    /// Only the worker that binds the original file needs these names. The
    /// portable key already contains the canonical selection fingerprint.
    pub fn multi_id_selection(
        &self,
        slot: u32,
    ) -> Option<&std::sync::Arc<crate::data_plane::multi_id::MultiIdList>> {
        match self.stage_auxiliary(slot)? {
            (_, StageAuxiliary::Weighted(_, selection)) => Some(selection),
            _ => None,
        }
    }

    /// Resolve the result slot to its exact stage and map. The map slot
    /// itself remains an authored visual source, with its own retiming.
    pub fn time_displacement_binding(
        &self,
        slot: u32,
    ) -> Option<(
        &CompiledEffectStageBinding,
        crate::time_displacement::TimeDisplacementGrade,
        u32,
    )> {
        match self.stage_auxiliary(slot)? {
            (stage, StageAuxiliary::TimeResult(grade, map)) => Some((stage, grade, map)),
            _ => None,
        }
    }

    fn stage_auxiliary(
        &self,
        slot: u32,
    ) -> Option<(&CompiledEffectStageBinding, StageAuxiliary<'_>)> {
        let owns = |source| {
            matches!(self.graph.node(source).map(|node| &node.kind),
            Some(EffectGraphNodeKind::ExternalInput { slot:candidate,.. }) if *candidate==slot)
        };
        self.schedule.ordered_nodes.iter().find_map(|id| {
            let binding = match &self.graph.node(*id)?.kind {
                EffectGraphNodeKind::AuxiliaryEffect { auxiliary, op, .. } if owns(*auxiliary) => {
                    match op {
                        EffectRenderOp::CleanPlate { grade } => StageAuxiliary::Plate(*grade),
                        _ => op.stage_plane()?,
                    }
                }
                EffectGraphNodeKind::MultiSource {
                    sources,
                    effect: crate::MultiSourceEffect::TimeDisplacement(grade),
                    ..
                } => {
                    let [Some(map), Some(result)] = sources.as_ref() else {
                        return None;
                    };
                    if !owns(*result) {
                        return None;
                    }
                    let EffectGraphNodeKind::ExternalInput { slot: map_slot, .. } =
                        &self.graph.node(*map)?.kind
                    else {
                        return None;
                    };
                    StageAuxiliary::TimeResult(*grade, *map_slot)
                }
                EffectGraphNodeKind::MultiSource { sources, effect, .. } => {
                    sources.iter().zip(effect.ports()).find_map(|(source, port)| match port {
                        crate::multi_source::MultiSourcePort::Native(plane)
                            if source.is_some_and(owns) =>
                        {
                            Some(StageAuxiliary::Plane(plane))
                        }
                        _ => None,
                    })?
                }
                _ => return None,
            };
            self.stage_bindings
                .iter()
                .find(|stage| stage.emitted_nodes().contains(id))
                .map(|stage| (stage, binding))
        })
    }

    /// Whether primary history/temporal execution remains necessary after the
    /// caller resolves the external auxiliary rasters. A closed native stage
    /// can declare an unbounded auxiliary retime without requesting primary
    /// Echo history. Opaque processors retain their declared temporal debt.
    pub fn requires_primary_temporal_execution(&self) -> bool {
        self.stage_bindings
            .iter()
            .any(|stage| self.stage_requires_primary_history(stage))
    }

    /// Whether a reachable observation must run on the original media grid.
    pub fn uses_source_grid_observation(&self) -> bool {
        self.schedule.ordered_nodes.iter().any(|id| {
            self.graph.node(*id).is_some_and(|node| {
                matches!(
                    node.kind,
                    EffectGraphNodeKind::PreviewWindow { .. }
                        | EffectGraphNodeKind::GrainSampleBoxes { .. }
                        | EffectGraphNodeKind::UnaryEffect {
                            op: EffectRenderOp::VrConverter { .. },
                            ..
                        }
                        | EffectGraphNodeKind::DomainEffect {
                            op: EffectRenderOp::VrConverter { .. },
                            ..
                        }
                        | EffectGraphNodeKind::MultiSource {
                            effect: crate::MultiSourceEffect::Fog3D(_),
                            ..
                        }
                ) || matches!(&node.kind, EffectGraphNodeKind::AuxiliaryEffect { op, .. } if op.stage_plane().is_some())
            })
        })
    }

    /// Bound the primary pictures required independently of authored auxiliary retimes.
    pub fn primary_temporal_input_extent(
        &self,
    ) -> Result<EffectTemporalInputExtent, crate::EffectExecutionContractError> {
        self.stage_bindings
            .iter()
            .filter(|stage| self.stage_requires_primary_history(stage))
            .try_fold(EffectTemporalInputExtent::CURRENT_FRAME, |extent, stage| {
                extent.accumulate(stage.contract.temporal_input)
            })
    }

    fn stage_requires_primary_history(&self, stage: &CompiledEffectStageBinding) -> bool {
        let mut external = false;
        let mut closed_current = true;
        let mut temporal_kernel = false;
        for id in stage.emitted_nodes() {
            let Some(node) = self.graph.node(*id) else {
                return true;
            };
            match &node.kind {
                EffectGraphNodeKind::ExternalInput { .. } => external = true,
                EffectGraphNodeKind::UnaryEffect { op, .. }
                | EffectGraphNodeKind::DomainEffect { op, .. }
                | EffectGraphNodeKind::CustomSource { op, .. }
                | EffectGraphNodeKind::AuxiliaryEffect { op, .. } => {
                    temporal_kernel |= matches!(
                        op,
                        EffectRenderOp::TemporalFrameBlend { .. }
                            | EffectRenderOp::TemporalFrameResample { .. }
                            | EffectRenderOp::TemporalGrain { .. }
                            | EffectRenderOp::MotionBlur { .. }
                            | EffectRenderOp::MotionDeblur { .. }
                            | EffectRenderOp::MotionInterpolate { .. }
                            | EffectRenderOp::Deflicker { .. }
                            | EffectRenderOp::AutoCorrectTemporal { .. }
                            | EffectRenderOp::ShadowHighlightTemporal { .. }
                            | EffectRenderOp::SimpleWireRemoval { frame_shift: Some(_), .. }
                    );
                    closed_current &= !matches!(
                        op,
                        EffectRenderOp::Custom { .. }
                            | EffectRenderOp::TemporalFrameBlend { .. }
                            | EffectRenderOp::TemporalFrameResample { .. }
                            | EffectRenderOp::TemporalGrain { .. }
                            | EffectRenderOp::MotionBlur { .. }
                            | EffectRenderOp::MotionDeblur { .. }
                            | EffectRenderOp::MotionInterpolate { .. }
                            | EffectRenderOp::Deflicker { .. }
                            | EffectRenderOp::AutoCorrectTemporal { .. }
                            | EffectRenderOp::ShadowHighlightTemporal { .. }
                            | EffectRenderOp::SimpleWireRemoval { frame_shift: Some(_), .. }
                    ) && raw_render_op_execution_requirements(op).temporal_input
                        == EffectTemporalInputExtent::CURRENT_FRAME;
                }
                EffectGraphNodeKind::MultiSource {
                    effect: crate::MultiSourceEffect::GuidedMotion(_),
                    ..
                } => temporal_kernel = true,
                EffectGraphNodeKind::Source
                | EffectGraphNodeKind::Blend { .. }
                | EffectGraphNodeKind::Mask { .. }
                | EffectGraphNodeKind::MaskSource { .. }
                | EffectGraphNodeKind::MaskCombine { .. }
                | EffectGraphNodeKind::MatteMix { .. }
                | EffectGraphNodeKind::PreviewWindow { .. }
                | EffectGraphNodeKind::GrainSampleBoxes { .. }
                | EffectGraphNodeKind::MultiSource { .. }
                | EffectGraphNodeKind::MultiInput { .. } => {}
            }
        }
        temporal_kernel
            || (stage.contract.temporal_input != EffectTemporalInputExtent::CURRENT_FRAME
                && !((external || stage.primary_history_is_explicit) && closed_current))
    }

    /// Admit the backend after external source time has been resolved by the
    /// host. This does not change the Definition contracts or lend any raster:
    /// executors must still validate every required binding before provider work.
    /// Exact mode and continuity refusals are never discharged here.
    pub fn admit_single_frame_backend_with_resolved_auxiliary(
        &self,
        backend: crate::EffectProcessingBackend,
        precision: crate::EffectWorkingPrecision,
    ) -> Result<(), crate::EffectExecutionAdmissionError> {
        self.resolve_auxiliary_time(
            self.execution_envelope.admit_single_frame_backend(backend, precision),
        )
    }

    /// Complete-image admission checks mode and continuity independently.
    /// Only a time demand proved to belong to host-resolved inputs may be
    /// discharged. Binding validation still runs before invoking providers.
    pub(crate) fn admit_resolved_frame_input(
        &self,
    ) -> Result<(), crate::EffectExecutionAdmissionError> {
        self.resolve_auxiliary_time(self.execution_envelope.admit_current_frame_input())
    }

    fn resolve_auxiliary_time(
        &self,
        admission: Result<(), crate::EffectExecutionAdmissionError>,
    ) -> Result<(), crate::EffectExecutionAdmissionError> {
        match admission {
            Err(crate::EffectExecutionAdmissionError::TemporalInputRequired { .. })
                if !self.requires_primary_temporal_execution() =>
            {
                Ok(())
            }
            result => result,
        }
    }

    /// Explicit processing-domain transitions and blockers.
    pub const fn domain_plan(&self) -> &CompiledEffectDomainPlan {
        &self.domain_plan
    }

    /// Complete definition-bound execution evidence for this immutable graph.
    pub const fn execution_envelope(&self) -> &EffectExecutionEnvelope {
        &self.execution_envelope
    }

    /// Exact Definition-stage ownership retained by this compiled graph.
    pub fn stage_bindings(&self) -> &[CompiledEffectStageBinding] {
        &self.stage_bindings
    }

    /// Exact modes admitted for a node, including native heterogeneous work
    /// proved by its owning Definition stage.
    pub fn node_execution_modes(&self, node_id: EffectGraphNodeId) -> Option<EffectExecutionModes> {
        self.node_execution_modes.get(&node_id).copied()
    }

    /// Complete provider alpha declaration for one reachable compiled value.
    pub fn node_alpha_contract(
        &self,
        node: EffectGraphNodeId,
    ) -> Option<crate::EffectAlphaContract> {
        self.node_alpha_contracts.get(&node).copied()
    }

    pub(crate) fn retained_bytes_estimate(&self) -> usize {
        let binding_nodes = self
            .stage_bindings
            .iter()
            .map(CompiledEffectStageBinding::heap_bytes_estimate)
            .fold(0_usize, usize::saturating_add);
        std::mem::size_of::<Self>()
            .saturating_add(self.graph.retained_bytes_estimate())
            .saturating_add(self.identity.retained_bytes_estimate())
            .saturating_add(
                self.auxiliary_inputs
                    .len()
                    .saturating_mul(std::mem::size_of::<AuxiliaryInputSpec>()),
            )
            .saturating_add(
                self.schedule
                    .ordered_nodes
                    .capacity()
                    .saturating_mul(std::mem::size_of::<EffectGraphNodeId>()),
            )
            .saturating_add(
                self.node_use_counts
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(EffectGraphNodeId, usize)>()),
            )
            .saturating_add(
                self.node_profiles.capacity().saturating_mul(std::mem::size_of::<(
                    EffectGraphNodeId,
                    CompiledEffectNodeProfile,
                )>()),
            )
            .saturating_add(
                self.domain_plan
                    .node_output_domains
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(EffectGraphNodeId, EffectColorDomain)>()),
            )
            .saturating_add(
                self.domain_plan
                    .transitions
                    .capacity()
                    .saturating_mul(std::mem::size_of::<EffectDomainTransition>()),
            )
            .saturating_add(
                self.domain_plan
                    .blockers
                    .capacity()
                    .saturating_mul(std::mem::size_of::<EffectDomainBlocker>()),
            )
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
            .saturating_add(binding_nodes)
            .saturating_add(self.node_alpha_contracts.capacity().saturating_mul(
                std::mem::size_of::<(EffectGraphNodeId, crate::EffectAlphaContract)>(),
            ))
            .saturating_add(
                self.node_execution_modes
                    .capacity()
                    .saturating_mul(
                        std::mem::size_of::<(EffectGraphNodeId, EffectExecutionModes)>(),
                    ),
            )
    }

    /// Derive checked temporal, spatial, state, resource, and precision demand
    /// for one exact output request.
    pub fn plan_execution_demand(
        &self,
        output_time: TimelineTime,
        frame_extent: EffectFrameExtent,
        output_roi: EffectPixelRoi,
    ) -> Result<EffectExecutionDemand, EffectExecutionDemandError> {
        self.execution_envelope
            .plan_execution_demand(output_time, frame_extent, output_roi)
    }

    /// Propose a deterministic lane placement for a definition-level linear
    /// chain. General DAGs require a graph-value-aware planner and fail closed.
    pub fn plan_linear_stage_placement(
        &self,
        environment: &EffectExecutionEnvironment,
    ) -> Result<EffectLinearStagePlacement, EffectLinearStagePlacementError> {
        self.execution_envelope.plan_linear_stage_placement(environment)
    }
}

/// Static graph shape prepared independently from frame-varying operation
/// parameters.
///
/// A matching frame graph can reuse its dependency schedule, use counts, and
/// color-domain plan. Dynamic values still receive fresh cache signatures and
/// node profiles, but cannot force the static graph compiler to repeat work.
#[derive(Debug, Clone)]
pub struct PreparedEffectGraphTopology {
    shape: EffectGraphShape,
    structural_signature: u64,
    schedule: EffectExecutionSchedule,
    node_use_counts: HashMap<EffectGraphNodeId, usize>,
    domain_plan: CompiledEffectDomainPlan,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct EffectGraphShape {
    output: EffectGraphNodeId,
    nodes: Vec<EffectGraphNodeShape>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum EffectGraphNodeShape {
    CustomSource {
        id: EffectGraphNodeId,
        domain_contract: EffectColorDomainContract,
    },
    Source {
        id: EffectGraphNodeId,
    },
    Unary {
        id: EffectGraphNodeId,
        input: EffectGraphNodeId,
    },
    Domain {
        id: EffectGraphNodeId,
        input: EffectGraphNodeId,
        domain_contract: EffectColorDomainContract,
    },
    Blend {
        id: EffectGraphNodeId,
        base: EffectGraphNodeId,
        overlay: EffectGraphNodeId,
    },
    Mask {
        id: EffectGraphNodeId,
        input: EffectGraphNodeId,
        mask: EffectGraphNodeId,
    },
    MaskSource {
        id: EffectGraphNodeId,
    },
    MaskCombine {
        id: EffectGraphNodeId,
        left: EffectGraphNodeId,
        right: EffectGraphNodeId,
    },
    MatteMix {
        id: EffectGraphNodeId,
        base: EffectGraphNodeId,
        graded: EffectGraphNodeId,
        matte: EffectGraphNodeId,
    },
    PreviewWindow {
        id: EffectGraphNodeId,
        original: EffectGraphNodeId,
        processed: EffectGraphNodeId,
    },
    GrainSampleBoxes {
        id: EffectGraphNodeId,
        input: EffectGraphNodeId,
    },
    MultiInput {
        id: EffectGraphNodeId,
        inputs: Vec<EffectGraphNodeId>,
    },
    ExternalInput {
        id: EffectGraphNodeId,
    },
    Auxiliary {
        id: EffectGraphNodeId,
        input: EffectGraphNodeId,
        auxiliary: EffectGraphNodeId,
    },
    MultiSource {
        id: EffectGraphNodeId,
        input: EffectGraphNodeId,
        sources: Arc<[Option<EffectGraphNodeId>]>,
    },
    LayerMatte {
        id: EffectGraphNodeId,
        input: EffectGraphNodeId,
        auxiliary: EffectGraphNodeId,
    },
}

impl PreparedEffectGraphTopology {
    /// Structural signature excluding every frame-varying operation value.
    pub const fn structural_signature(&self) -> u64 {
        self.structural_signature
    }

    pub(crate) fn retained_bytes_estimate(&self) -> usize {
        let shape_inputs = self
            .shape
            .nodes
            .iter()
            .map(|node| match node {
                EffectGraphNodeShape::MultiInput { inputs, .. } => {
                    inputs.capacity().saturating_mul(std::mem::size_of::<EffectGraphNodeId>())
                }
                EffectGraphNodeShape::MultiSource { sources, .. } => {
                    std::mem::size_of_val(sources.as_ref())
                }
                _ => 0,
            })
            .fold(0_usize, usize::saturating_add);
        std::mem::size_of::<Self>()
            .saturating_add(
                self.shape
                    .nodes
                    .capacity()
                    .saturating_mul(std::mem::size_of::<EffectGraphNodeShape>()),
            )
            .saturating_add(shape_inputs)
            .saturating_add(
                self.schedule
                    .ordered_nodes
                    .capacity()
                    .saturating_mul(std::mem::size_of::<EffectGraphNodeId>()),
            )
            .saturating_add(
                self.node_use_counts
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(EffectGraphNodeId, usize)>()),
            )
            .saturating_add(
                self.domain_plan
                    .node_output_domains
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(EffectGraphNodeId, EffectColorDomain)>()),
            )
            .saturating_add(
                self.domain_plan
                    .transitions
                    .capacity()
                    .saturating_mul(std::mem::size_of::<EffectDomainTransition>()),
            )
            .saturating_add(
                self.domain_plan
                    .blockers
                    .capacity()
                    .saturating_mul(std::mem::size_of::<EffectDomainBlocker>()),
            )
    }

    /// Whether a frame graph has exactly this node, edge, output, and processing
    /// domain shape.
    pub fn matches(&self, graph: &EffectRenderGraph) -> bool {
        effect_graph_shape(graph).is_some_and(|shape| shape == self.shape)
    }

    /// Bind frame-varying operations to this prepared topology.
    pub fn bind(&self, graph: EffectRenderGraph) -> Option<Arc<CompiledEffectGraph>> {
        self.bind_inner(graph, None)
    }

    /// Bind frame-varying operations, Definition contracts, and exact emitted
    /// node/value ownership into one production IR.
    pub(crate) fn bind_with_execution_bindings(
        &self,
        graph: EffectRenderGraph,
        execution_envelope: EffectExecutionEnvelope,
        stage_bindings: impl Into<Arc<[CompiledEffectStageBinding]>>,
    ) -> Option<Arc<CompiledEffectGraph>> {
        self.bind_inner(graph, Some((execution_envelope, stage_bindings.into())))
    }

    fn bind_inner(
        &self,
        graph: EffectRenderGraph,
        execution_evidence: Option<(EffectExecutionEnvelope, Arc<[CompiledEffectStageBinding]>)>,
    ) -> Option<Arc<CompiledEffectGraph>> {
        if !self.matches(&graph) {
            return None;
        }
        if !reachable_custom_processor_snapshots_are_complete(&graph, &self.schedule) {
            return None;
        }
        let auxiliary_inputs = collect_auxiliary_inputs(&graph).ok()?;
        let (execution_envelope, stage_bindings) = execution_evidence
            .or_else(|| implementation_execution_evidence(&graph, &self.schedule))?;
        let node_execution_modes = compile_node_execution_modes(
            &graph,
            &self.schedule,
            &execution_envelope,
            &stage_bindings,
        )?;
        let mut node_profiles = compile_effect_node_profiles(&graph, &self.schedule)?;
        constrain_cache_profiles_by_execution_envelope(&mut node_profiles, &execution_envelope);
        let (output_cache_policy, estimated_cost, output_cache_enabled) =
            compiled_effect_graph_cache_profile(&graph, &node_profiles)?;
        let (node_alpha_contracts, image_scale_requirement) =
            compile_node_alpha_contracts(&graph, &self.schedule)?;
        let identity = graph.semantic_identity();
        Some(Arc::new(CompiledEffectGraph {
            signature_hash: identity.diagnostic_hash(),
            identity,
            graph,
            schedule: self.schedule.clone(),
            node_use_counts: self.node_use_counts.clone(),
            node_profiles,
            output_cache_policy,
            estimated_cost,
            output_cache_enabled,
            domain_plan: self.domain_plan.clone(),
            auxiliary_inputs,
            execution_envelope,
            stage_bindings,
            node_execution_modes,
            node_alpha_contracts,
            image_scale_requirement,
        }))
    }
}

/// One color-domain conversion edge required before a consumer or after output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EffectDomainTransition {
    /// Consumer node, or `None` when returning the graph output to scene-linear.
    pub consumer: Option<EffectGraphNodeId>,
    /// Producer node whose output is converted.
    pub input: EffectGraphNodeId,
    /// Producer domain.
    pub from: EffectColorDomain,
    /// Consumer/final-output domain.
    pub to: EffectColorDomain,
}

/// Why a graph edge cannot be converted by color management.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectDomainBlockerKind {
    /// Color transforms cannot reinterpret data or alpha/mask payloads.
    NonRgbDomainTransition,
    /// A mask input did not produce an alpha/mask payload.
    MaskInputIsNotAlpha,
}

/// One fail-closed effect-domain planning blocker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EffectDomainBlocker {
    /// Consumer node that rejected the edge, or `None` for final output.
    pub consumer: Option<EffectGraphNodeId>,
    /// Producer node on the blocked edge.
    pub input: EffectGraphNodeId,
    /// Actual producer domain.
    pub from: EffectColorDomain,
    /// Required consumer domain.
    pub to: EffectColorDomain,
    /// Stable blocker category.
    pub kind: EffectDomainBlockerKind,
}

/// Compiled color-domain contract for an effect graph.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CompiledEffectDomainPlan {
    /// Domain produced by each reachable graph node before final normalization.
    pub node_output_domains: HashMap<EffectGraphNodeId, EffectColorDomain>,
    /// Legal RGB conversions that the renderer must resolve through OCIO.
    pub transitions: Vec<EffectDomainTransition>,
    /// Invalid data/alpha crossings that must fail closed.
    pub blockers: Vec<EffectDomainBlocker>,
}

impl CompiledEffectDomainPlan {
    /// Whether execution needs one or more OCIO domain conversions.
    pub fn requires_conversion(&self) -> bool {
        !self.transitions.is_empty()
    }

    /// Whether the graph can execute directly in the scene-linear float path.
    pub fn is_direct_scene_linear(&self) -> bool {
        self.transitions.is_empty() && self.blockers.is_empty()
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct CompiledEffectNodeProfile {
    /// Compact subtree diagnostic used for profiling and compiler comparison.
    ///
    /// This value is not cache equality authority.
    pub subtree_signature: u64,
    /// Conservative cross-call reuse contract for this node output.
    pub cache_policy: EffectCachePolicy,
    /// Compiler-estimated relative execution cost.
    pub estimated_cost: u32,
    /// Whether the node is worth considering for an admitted output cache.
    pub output_cache_enabled: bool,
}

#[derive(Debug, Clone)]
pub struct EffectGraphBuilderState {
    graph: EffectRenderGraph,
    current_output: EffectGraphNodeId,
    next_id: u32,
    active_domain_contract: EffectColorDomainContract,
    auxiliary_masks: EffectMaskSamples,
    auxiliary_sources: Vec<AuxiliarySourceBinding>,
    input_history: Vec<EffectInputHistoryBinding>,
    unavailable_auxiliary_sources: Arc<[mondrian_core::VisualSourceReference]>,
    missing_auxiliary_preview_request:
        Option<crate::auxiliary_preview::MissingAuxiliaryPreviewRequest>,
    auxiliary_preview_enabled: bool,
}

#[derive(Clone, Debug, Default)]
struct EffectMaskSamples {
    tracks: Arc<[MaskComponent]>,
    current: Arc<[Option<crate::MaskEvaluation>]>,
}

impl EffectMaskSamples {
    fn resolve(&self, id: MaskId) -> Result<usize, EffectMaskReferenceError> {
        let mut matches = self.tracks.iter().enumerate().filter(|(_, mask)| mask.id == id);
        let (index, mask) = matches.next().ok_or(EffectMaskReferenceError::Missing(id))?;
        if matches.next().is_some() {
            return Err(EffectMaskReferenceError::Ambiguous(id));
        }
        mask.enabled.then_some(index).ok_or(EffectMaskReferenceError::Disabled(id))
    }
}

/// Why a clip-local mask reference could not be resolved at graph evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EffectMaskReferenceError {
    #[error("mask {0} is missing from the clip")]
    Missing(MaskId),
    #[error("mask {0} is disabled")]
    Disabled(MaskId),
    #[error("mask {0} has duplicate identities in the clip")]
    Ambiguous(MaskId),
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct EffectGraphBuilderCheckpoint {
    node_count: usize,
    current_output: EffectGraphNodeId,
    auxiliary_source_count: usize,
    input_history_count: usize,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct EffectImplementationRequirements {
    pub(crate) execution_modes: EffectExecutionModes,
    pub(crate) determinism: EffectDeterminism,
    pub(crate) temporal_input: EffectTemporalInputExtent,
    pub(crate) roi_from_effect_input: EffectRoiPropagation,
    pub(crate) resource_lifetime: EffectResourceLifetime,
}

impl EffectImplementationRequirements {
    const IDENTITY: Self = Self {
        execution_modes: EffectExecutionModes::ALL,
        determinism: EffectDeterminism::Deterministic,
        temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
        roi_from_effect_input: EffectRoiPropagation::PixelLocal,
        resource_lifetime: EffectResourceLifetime::Frame,
    };

    fn compose_node(self, node: Self) -> Self {
        Self {
            execution_modes: self.execution_modes.intersection(node.execution_modes),
            determinism: self.determinism.max(node.determinism),
            temporal_input: self
                .temporal_input
                .accumulate(node.temporal_input)
                .unwrap_or(EffectTemporalInputExtent::UNBOUNDED),
            roi_from_effect_input: compose_roi(
                self.roi_from_effect_input,
                node.roi_from_effect_input,
            ),
            resource_lifetime: self.resource_lifetime.max(node.resource_lifetime),
        }
    }

    fn merge_branches(self, other: Self) -> Self {
        Self {
            execution_modes: self.execution_modes.intersection(other.execution_modes),
            determinism: self.determinism.max(other.determinism),
            temporal_input: self.temporal_input.merge(other.temporal_input),
            roi_from_effect_input: merge_roi(
                self.roi_from_effect_input,
                other.roi_from_effect_input,
            ),
            resource_lifetime: self.resource_lifetime.max(other.resource_lifetime),
        }
    }
}

fn derive_implementation_requirements<'a>(
    nodes: impl IntoIterator<Item = &'a EffectGraphNode>,
    output: EffectGraphNodeId,
) -> EffectImplementationRequirements {
    let mut requirements = HashMap::<EffectGraphNodeId, EffectImplementationRequirements>::new();
    let requirement_for =
        |id: EffectGraphNodeId,
         requirements: &HashMap<EffectGraphNodeId, EffectImplementationRequirements>| {
            requirements
                .get(&id)
                .copied()
                .unwrap_or(EffectImplementationRequirements::IDENTITY)
        };

    for node in nodes {
        let derived = match &node.kind {
            EffectGraphNodeKind::Source => EffectImplementationRequirements::IDENTITY,
            EffectGraphNodeKind::CustomSource { op, .. } => render_op_requirements(op),
            EffectGraphNodeKind::DomainEffect { input, op, domain_contract } => {
                requirement_for(*input, &requirements)
                    .compose_node(domain_render_op_requirements(op, *domain_contract))
            }
            EffectGraphNodeKind::UnaryEffect { input, op } => {
                requirement_for(*input, &requirements).compose_node(render_op_requirements(op))
            }
            EffectGraphNodeKind::Blend { base, overlay, .. } => {
                requirement_for(*base, &requirements)
                    .merge_branches(requirement_for(*overlay, &requirements))
                    .compose_node(gpu_blend_node_requirements())
            }
            EffectGraphNodeKind::Mask { input, mask, .. } => requirement_for(*input, &requirements)
                .merge_branches(requirement_for(*mask, &requirements))
                .compose_node(gpu_mask_node_requirements()),
            EffectGraphNodeKind::MaskSource { .. } => compositing_node_requirements(),
            EffectGraphNodeKind::MaskCombine { left, right, .. } => {
                requirement_for(*left, &requirements)
                    .merge_branches(requirement_for(*right, &requirements))
                    .compose_node(gpu_mask_node_requirements())
            }
            EffectGraphNodeKind::MatteMix { base, graded, matte, .. } => {
                requirement_for(*base, &requirements)
                    .merge_branches(requirement_for(*graded, &requirements))
                    .merge_branches(requirement_for(*matte, &requirements))
                    .compose_node(gpu_blend_node_requirements())
            }
            EffectGraphNodeKind::PreviewWindow { original, processed, .. } => {
                requirement_for(*original, &requirements)
                    .merge_branches(requirement_for(*processed, &requirements))
                    .compose_node(preview_window_requirements())
            }
            EffectGraphNodeKind::GrainSampleBoxes { input, .. } => {
                requirement_for(*input, &requirements).compose_node(grain_sample_box_requirements())
            }
            EffectGraphNodeKind::MultiInput { inputs, .. } => inputs
                .iter()
                .map(|input| requirement_for(*input, &requirements))
                .reduce(EffectImplementationRequirements::merge_branches)
                .unwrap_or(EffectImplementationRequirements::IDENTITY)
                .compose_node(compositing_node_requirements()),
            EffectGraphNodeKind::ExternalInput { format, time_offset, .. } => {
                external_input_node_requirements(*format, *time_offset)
            }
            EffectGraphNodeKind::AuxiliaryEffect {
                input, auxiliary, op, role, sampling, ..
            } => requirement_for(*input, &requirements)
                .merge_branches(requirement_for(*auxiliary, &requirements))
                .compose_node(auxiliary_effect_node_requirements(op, *role, *sampling)),
            // The map is read at its own authored offset from the owner
            // instant. Only the entering picture travels through the selected
            // times. Adding the map offset to each such time invents reads.
            EffectGraphNodeKind::MultiSource {
                input,
                sources,
                effect: effect @ crate::MultiSourceEffect::TimeDisplacement(_),
            } => sources.iter().flatten().fold(
                requirement_for(*input, &requirements)
                    .compose_node(multi_source_requirements(effect)),
                |merged, id| merged.merge_branches(requirement_for(*id, &requirements)),
            ),
            EffectGraphNodeKind::MultiSource { input, sources, effect } => sources
                .iter()
                .flatten()
                .fold(requirement_for(*input, &requirements), |merged, id| {
                    merged.merge_branches(requirement_for(*id, &requirements))
                })
                .compose_node(multi_source_requirements(effect)),
        };
        requirements.insert(node.id, derived);
    }

    requirement_for(output, &requirements)
}

fn implementation_execution_evidence(
    graph: &EffectRenderGraph,
    schedule: &EffectExecutionSchedule,
) -> Option<(EffectExecutionEnvelope, Arc<[CompiledEffectStageBinding]>)> {
    if graph.is_identity() {
        return Some((EffectExecutionEnvelope::identity(), Arc::from([])));
    }
    let output = graph.output?;
    let ordered_nodes = schedule
        .ordered_nodes
        .iter()
        .map(|node_id| graph.node(*node_id))
        .collect::<Option<Vec<_>>>()?;
    let aggregate_requirements =
        derive_implementation_requirements(ordered_nodes.iter().copied(), output);
    let stage_requirements = ordered_nodes
        .iter()
        .copied()
        .filter_map(|node| {
            raw_node_implementation_requirements(node).map(|requirements| (node, requirements))
        })
        .collect::<Vec<_>>();
    let aggregate =
        implementation_contract(aggregate_requirements, EffectGraphTopology::GeneralDag);
    let stages = stage_requirements
        .iter()
        .map(|(_, requirements)| {
            implementation_contract(*requirements, EffectGraphTopology::GeneralDag)
        })
        .collect::<Vec<_>>();
    let envelope = EffectExecutionEnvelope::new(
        aggregate,
        Arc::<[EffectExecutionContract]>::from(stages.clone()),
    );
    let bindings = stage_requirements
        .into_iter()
        .enumerate()
        .map(|(stage_index, (node, _))| {
            let input_value = node.input_ids().first().copied().unwrap_or(node.id);
            CompiledEffectStageBinding::new(
                stage_index,
                stages[stage_index],
                input_value,
                node.id,
                Arc::from([node.id]),
            )
        })
        .collect::<Vec<_>>();
    Some((envelope, bindings.into()))
}

fn raw_node_implementation_requirements(
    node: &EffectGraphNode,
) -> Option<EffectImplementationRequirements> {
    match &node.kind {
        EffectGraphNodeKind::Source => None,
        EffectGraphNodeKind::DomainEffect { op, domain_contract, .. } => {
            Some(domain_render_op_requirements(op, *domain_contract))
        }
        EffectGraphNodeKind::UnaryEffect { op, .. }
        | EffectGraphNodeKind::CustomSource { op, .. } => {
            Some(raw_render_op_execution_requirements(op))
        }
        EffectGraphNodeKind::Blend { .. } => Some(gpu_blend_node_requirements()),
        EffectGraphNodeKind::MultiInput { inputs, .. } if !inputs.is_empty() => {
            Some(gpu_blend_node_requirements())
        }
        EffectGraphNodeKind::Mask { .. } => Some(gpu_mask_node_requirements()),
        EffectGraphNodeKind::MaskCombine { .. } => Some(gpu_mask_node_requirements()),
        EffectGraphNodeKind::MatteMix { .. } => Some(gpu_blend_node_requirements()),
        EffectGraphNodeKind::PreviewWindow { .. } => Some(preview_window_requirements()),
        EffectGraphNodeKind::GrainSampleBoxes { .. } => Some(grain_sample_box_requirements()),
        EffectGraphNodeKind::MaskSource { .. } | EffectGraphNodeKind::MultiInput { .. } => {
            Some(compositing_node_requirements())
        }
        EffectGraphNodeKind::ExternalInput { format, time_offset, .. } => {
            Some(external_input_node_requirements(*format, *time_offset))
        }
        EffectGraphNodeKind::AuxiliaryEffect { op, role, sampling, .. } => {
            Some(auxiliary_effect_node_requirements(op, *role, *sampling))
        }
        EffectGraphNodeKind::MultiSource { effect, .. } => Some(multi_source_requirements(effect)),
    }
}

fn compile_node_execution_modes(
    graph: &EffectRenderGraph,
    schedule: &EffectExecutionSchedule,
    envelope: &EffectExecutionEnvelope,
    bindings: &[CompiledEffectStageBinding],
) -> Option<HashMap<EffectGraphNodeId, EffectExecutionModes>> {
    if bindings.len() != envelope.stages().len() {
        return None;
    }
    let mut owner_by_node = HashMap::<EffectGraphNodeId, usize>::new();
    let mut source_slots = HashSet::new();
    for (expected_index, binding) in bindings.iter().enumerate() {
        if binding.stage_index != expected_index
            || binding.contract != envelope.stages()[expected_index]
            || graph.node(binding.input_value).is_none()
            || graph.node(binding.output_value).is_none()
            || (binding.emitted_nodes.is_empty() && binding.output_value != binding.input_value)
            || (!binding.emitted_nodes.is_empty()
                && binding.output_value != binding.input_value
                && !binding.emitted_nodes.contains(&binding.output_value))
        {
            return None;
        }
        let mut certify_source = |producer, slot, offset| {
            binding.emitted_nodes.contains(&producer)
                && source_slots.insert(slot)
                && matches!(graph.node(producer).map(|node| &node.kind),
                    Some(EffectGraphNodeKind::ExternalInput { slot: declared, time_offset, .. })
                    if *declared == slot && *time_offset == offset)
        };
        for source in binding.auxiliary_sources.iter() {
            if !certify_source(
                source.producer,
                source.slot,
                source.reference.retime()?.time_offset,
            ) {
                return None;
            }
        }
        for source in binding.input_history.iter() {
            if !source.offset.is_negative()
                || !certify_source(source.producer, source.slot, source.offset)
            {
                return None;
            }
        }
        for node_id in binding.emitted_nodes.iter().copied() {
            if matches!(
                graph.node(node_id).map(|node| &node.kind),
                None | Some(EffectGraphNodeKind::Source)
            ) || owner_by_node.insert(node_id, expected_index).is_some()
            {
                return None;
            }
        }
    }

    // A later source provider may replace a complete earlier branch. Retain
    // every Definition's sealed binding for prefix identity, and validate its
    // unique node ownership above; only reachable nodes need execution modes.
    let mut modes = HashMap::with_capacity(schedule.ordered_nodes.len());
    for node_id in schedule.ordered_nodes.iter().copied() {
        let node = graph.node(node_id)?;
        if matches!(&node.kind, EffectGraphNodeKind::Source) {
            modes.insert(node_id, EffectExecutionModes::ALL);
            continue;
        }
        let stage_index = owner_by_node.get(&node_id).copied()?;
        let implemented = raw_node_implementation_requirements(node)?.execution_modes;
        let binding = &bindings[stage_index];
        let declared = if binding.native_mask_pipeline.is_some_and(|p| p.admits(&node.kind)) {
            binding.contract.execution_modes.union(EffectExecutionModes::GPU_F32)
        } else {
            binding.contract.execution_modes
        };
        let admitted = implemented.intersection(declared);
        if admitted.is_empty() {
            return None;
        }
        modes.insert(node_id, admitted);
    }
    Some(modes)
}

fn raw_render_op_execution_requirements(op: &EffectRenderOp) -> EffectImplementationRequirements {
    render_op_requirements(op)
}

fn implementation_contract(
    requirements: EffectImplementationRequirements,
    topology: EffectGraphTopology,
) -> EffectExecutionContract {
    EffectExecutionContract {
        execution_modes: requirements.execution_modes,
        determinism: requirements.determinism,
        state_model: EffectStateModel::Stateless,
        temporal_input: requirements.temporal_input,
        roi_propagation: requirements.roi_from_effect_input,
        resource_lifetime: requirements.resource_lifetime,
        topology,
    }
}

impl Default for EffectGraphBuilderState {
    fn default() -> Self {
        let graph = EffectRenderGraph::identity();
        let current_output = graph.output.unwrap_or(EffectGraphNodeId(0));
        Self {
            graph,
            current_output,
            next_id: current_output.0 + 1,
            active_domain_contract: EffectColorDomainContract::SCENE_LINEAR,
            auxiliary_masks: EffectMaskSamples::default(),
            auxiliary_sources: Vec::new(),
            input_history: Vec::new(),
            unavailable_auxiliary_sources: Arc::from([]),
            missing_auxiliary_preview_request: None,
            auxiliary_preview_enabled: false,
        }
    }
}

impl EffectGraphBuilderState {
    pub(crate) fn set_auxiliary_preview_sources(
        &mut self,
        enabled: bool,
        unavailable: Arc<[mondrian_core::VisualSourceReference]>,
    ) {
        self.auxiliary_preview_enabled = enabled;
        self.unavailable_auxiliary_sources = unavailable;
        self.missing_auxiliary_preview_request = None;
    }

    pub(crate) fn auxiliary_preview_enabled(&self) -> bool {
        self.auxiliary_preview_enabled
    }

    pub(crate) fn clear_missing_auxiliary_preview_request(&mut self) {
        self.missing_auxiliary_preview_request = None;
    }

    pub(crate) fn missing_auxiliary_preview_request(
        &self,
    ) -> Option<&crate::auxiliary_preview::MissingAuxiliaryPreviewRequest> {
        self.missing_auxiliary_preview_request.as_ref()
    }
    pub(crate) fn set_auxiliary_masks(&mut self, tracks: Arc<[MaskComponent]>, time: TimelineTime) {
        let current =
            tracks.iter().map(|mask| mask.enabled.then(|| mask.evaluate_at(time))).collect();
        self.auxiliary_masks = EffectMaskSamples { tracks, current };
    }

    pub(crate) fn active_auxiliary_masks(&self) -> impl Iterator<Item = &crate::MaskEvaluation> {
        self.auxiliary_masks.current.iter().flatten()
    }

    /// Resolve all enabled clip-local masks in author order with strict ID checks.
    /// A disabled entry can make an enabled ID ambiguous but is never returned.
    pub(crate) fn resolve_all_enabled_effect_masks(
        &self,
    ) -> Result<Vec<&crate::MaskEvaluation>, EffectMaskReferenceError> {
        let masks = &self.auxiliary_masks;
        let mut duplicates = HashMap::with_capacity(masks.tracks.len());
        for mask in &*masks.tracks {
            duplicates
                .entry(mask.id)
                .and_modify(|duplicate| *duplicate = true)
                .or_insert(false);
        }
        masks
            .tracks
            .iter()
            .zip(&*masks.current)
            .filter_map(|(mask, current)| current.as_ref().map(|evaluation| (mask.id, evaluation)))
            .map(|(id, evaluation)| {
                if duplicates[&id] {
                    Err(EffectMaskReferenceError::Ambiguous(id))
                } else {
                    Ok(evaluation)
                }
            })
            .collect()
    }

    pub(crate) fn auxiliary_mask_at(&self, index: usize) -> Option<&crate::MaskEvaluation> {
        self.auxiliary_masks.current.get(index)?.as_ref()
    }

    /// The prepared author track is borrowed only during graph construction.
    /// Consumers freeze the values they need, never a host object or mutable cache.
    pub(crate) fn resolve_effect_mask_track(
        &self,
        id: MaskId,
    ) -> Result<&MaskComponent, EffectMaskReferenceError> {
        let index = self.auxiliary_masks.resolve(id)?;
        Ok(&self.auxiliary_masks.tracks[index])
    }

    /// Resolve an enabled clip-local mask at the exact time of this graph.
    /// Duplicate IDs fail before considering the enabled state of either mask.
    pub fn resolve_effect_mask(
        &self,
        id: MaskId,
    ) -> Result<&crate::MaskEvaluation, EffectMaskReferenceError> {
        let index = self.auxiliary_masks.resolve(id)?;
        self.auxiliary_mask_at(index).ok_or(EffectMaskReferenceError::Disabled(id))
    }

    pub fn new() -> Self {
        Self::default()
    }

    pub fn source(&self) -> EffectGraphValue {
        EffectGraphNodeId(0)
    }

    pub fn current_output(&self) -> EffectGraphValue {
        self.current_output
    }

    pub(crate) fn checkpoint(&self) -> EffectGraphBuilderCheckpoint {
        EffectGraphBuilderCheckpoint {
            node_count: self.graph.nodes.len(),
            current_output: self.current_output,
            auxiliary_source_count: self.auxiliary_sources.len(),
            input_history_count: self.input_history.len(),
        }
    }

    pub(crate) fn auxiliary_sources_since(
        &self,
        checkpoint: EffectGraphBuilderCheckpoint,
    ) -> Arc<[AuxiliarySourceBinding]> {
        self.auxiliary_sources[checkpoint.auxiliary_source_count..].to_vec().into()
    }

    pub(crate) fn input_history_since(
        &self,
        checkpoint: EffectGraphBuilderCheckpoint,
    ) -> Arc<[EffectInputHistoryBinding]> {
        self.input_history[checkpoint.input_history_count..].to_vec().into()
    }

    pub(crate) fn node_ids_since(
        &self,
        checkpoint: EffectGraphBuilderCheckpoint,
    ) -> Arc<[EffectGraphNodeId]> {
        self.graph
            .nodes
            .iter()
            .skip(checkpoint.node_count)
            .map(|node| node.id)
            .collect::<Vec<_>>()
            .into()
    }

    pub(crate) fn bind_custom_runtime_owner_since(
        &mut self,
        checkpoint: EffectGraphBuilderCheckpoint,
        effect_key: &str,
        occurrence_id: mondrian_core::EffectId,
        definition_registry_revision: u64,
        contract: Option<&crate::EffectExtensionContract>,
        project_geometry: Option<crate::EffectProjectGeometry>,
        binary_parameters: Option<&Arc<crate::effect::EffectBinaryParameters>>,
    ) {
        for node in self.graph.nodes.iter_mut().skip(checkpoint.node_count) {
            let (EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::Custom { processor, .. },
                ..
            }
            | EffectGraphNodeKind::CustomSource {
                op: EffectRenderOp::Custom { processor, .. },
                ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::Custom { processor, .. },
                ..
            }) = &mut node.kind
            else {
                continue;
            };
            if let Some(binding) = processor {
                *binding = binding
                    .with_runtime_owner(
                        effect_key,
                        occurrence_id,
                        definition_registry_revision,
                        contract,
                        project_geometry,
                    )
                    .with_binary_parameters(binary_parameters.cloned());
            }
        }
    }

    pub(crate) fn satisfies_topology_since(
        &self,
        checkpoint: EffectGraphBuilderCheckpoint,
        topology: EffectGraphTopology,
    ) -> bool {
        if topology == EffectGraphTopology::GeneralDag {
            return true;
        }
        let mut expected_input = checkpoint.current_output;
        for node in self.graph.nodes.iter().skip(checkpoint.node_count) {
            let input = match &node.kind {
                EffectGraphNodeKind::UnaryEffect { input, .. }
                | EffectGraphNodeKind::DomainEffect { input, .. } => *input,
                _ => return false,
            };
            if input != expected_input {
                return false;
            }
            expected_input = node.id;
        }
        self.current_output == expected_input
    }

    pub(crate) fn validate_execution_contract_since(
        &self,
        checkpoint: EffectGraphBuilderCheckpoint,
        declared: EffectExecutionContract,
    ) -> Result<EffectImplementationRequirements, EffectExecutionContractViolation> {
        let requirements = self.implementation_requirements_since(checkpoint);
        if !declared.execution_modes.is_subset_of(requirements.execution_modes) {
            return Err(
                EffectExecutionContractViolation::ExecutionModesTooOptimistic {
                    declared: declared.execution_modes,
                    implemented: requirements.execution_modes,
                },
            );
        }
        if declared.determinism < requirements.determinism {
            return Err(EffectExecutionContractViolation::DeterminismTooOptimistic {
                declared: declared.determinism,
                required: requirements.determinism,
            });
        }
        if !declared.temporal_input.covers(requirements.temporal_input) {
            return Err(
                EffectExecutionContractViolation::TemporalExtentTooOptimistic {
                    declared: declared.temporal_input,
                    required: requirements.temporal_input,
                },
            );
        }
        if !declared.roi_propagation.covers(requirements.roi_from_effect_input) {
            return Err(EffectExecutionContractViolation::RoiTooOptimistic {
                declared: declared.roi_propagation,
                required: requirements.roi_from_effect_input,
            });
        }
        if declared.resource_lifetime < requirements.resource_lifetime {
            return Err(EffectExecutionContractViolation::ResourceLifetimeTooShort {
                declared: declared.resource_lifetime,
                required: requirements.resource_lifetime,
            });
        }
        Ok(requirements)
    }

    /// Crop, Vignette, Luma Key and Chroma Key authoring controls select
    /// between legacy and controlled/matte implementations with distinct ROI
    /// and backend requirements, so their definition contract uses a safe
    /// envelope rather than the requirements of every emitted node. The
    /// per-node admission
    /// intersects each emitted node's requirements with the declared modes and
    /// returns that narrowed contract for the compiled stage, so a legacy node
    /// keeps its old ROI and GPU admission instead of inheriting the
    /// definition's union envelope. Other contract fields still go through the
    /// strict validator. All other definitions use the strict validator
    /// directly.
    pub(crate) fn dialect_execution_contract_since(
        &self,
        checkpoint: EffectGraphBuilderCheckpoint,
        declared: EffectExecutionContract,
    ) -> Result<EffectExecutionContract, EffectExecutionContractViolation> {
        let requirements = self.implementation_requirements_since(checkpoint);
        let admitted = declared.execution_modes.intersection(requirements.execution_modes);
        if admitted == EffectExecutionModes::NONE {
            return Err(
                EffectExecutionContractViolation::ExecutionModesTooOptimistic {
                    declared: declared.execution_modes,
                    implemented: requirements.execution_modes,
                },
            );
        }
        let narrowed = EffectExecutionContract {
            execution_modes: admitted,
            roi_propagation: requirements.roi_from_effect_input,
            ..declared
        };
        self.validate_execution_contract_since(checkpoint, narrowed)?;
        Ok(narrowed)
    }

    fn implementation_requirements_since(
        &self,
        checkpoint: EffectGraphBuilderCheckpoint,
    ) -> EffectImplementationRequirements {
        derive_implementation_requirements(
            self.graph.nodes.iter().skip(checkpoint.node_count),
            self.current_output,
        )
    }

    pub(crate) fn set_active_domain_contract(
        &mut self,
        domain_contract: EffectColorDomainContract,
    ) {
        self.active_domain_contract = domain_contract;
    }

    /// Append a genuine zero-input producer, retaining the active output domain.
    pub fn append_custom_source(&mut self, op: EffectRenderOp) -> EffectGraphNodeId {
        let id = self.alloc_id();
        self.graph.nodes.push(EffectGraphNode {
            id,
            kind: EffectGraphNodeKind::CustomSource {
                op,
                domain_contract: self.active_domain_contract,
            },
        });
        self.current_output = id;
        id
    }

    pub fn append_unary(&mut self, op: EffectRenderOp) -> EffectGraphNodeId {
        let node_id = self.add_unary_from(self.current_output, op);
        self.current_output = node_id;
        node_id
    }

    /// Append one operation with an instance-resolved processing-domain
    /// contract without mutating the definition's default contract.
    ///
    /// This is used by resource effects such as `.cube` LUTs whose files carry
    /// numeric domains but no color-space identity. The authored instance must
    /// resolve that identity explicitly before graph construction.
    pub fn append_unary_in_domain(
        &mut self,
        op: EffectRenderOp,
        domain_contract: EffectColorDomainContract,
    ) -> EffectGraphNodeId {
        let previous = self.active_domain_contract;
        self.active_domain_contract = domain_contract;
        let node_id = self.append_unary(op);
        self.active_domain_contract = previous;
        node_id
    }

    /// Feather the current AlphaMask with clamped edges and unchanged raster geometry.
    ///
    /// Radius is in output pixels. A zero radius retains the original value and identity.
    pub fn append_matte_feather(
        &mut self,
        radius: f32,
    ) -> Result<EffectGraphNodeId, crate::EffectGraphBuildError> {
        use crate::box_blur::{MatteFeatherKernel, MATTE_FEATHER_DOMAIN};
        let kernel = MatteFeatherKernel::from_authored_radius(radius)
            .ok_or(crate::EffectGraphBuildError::InvalidGraph)?;
        if kernel.box_radius() <= f32::EPSILON {
            return Ok(self.current_output);
        }
        Ok(self.append_unary_in_domain(kernel.render_op(), MATTE_FEATHER_DOMAIN))
    }

    pub fn add_unary_from(
        &mut self,
        input: EffectGraphNodeId,
        op: EffectRenderOp,
    ) -> EffectGraphNodeId {
        let id = self.alloc_id();
        let kind = if self.active_domain_contract == EffectColorDomainContract::SCENE_LINEAR {
            EffectGraphNodeKind::UnaryEffect { input, op }
        } else {
            EffectGraphNodeKind::DomainEffect {
                input,
                op,
                domain_contract: self.active_domain_contract,
            }
        };
        self.graph.nodes.push(EffectGraphNode { id, kind });
        id
    }

    pub fn add_blend(
        &mut self,
        base: EffectGraphNodeId,
        overlay: EffectGraphNodeId,
        blend_mode: BlendMode,
        opacity: f32,
    ) -> EffectGraphNodeId {
        let id = self.alloc_id();
        self.graph.nodes.push(EffectGraphNode {
            id,
            kind: EffectGraphNodeKind::Blend { base, overlay, blend_mode, opacity },
        });
        id
    }

    /// Add one ordered N-input compositing node.
    ///
    /// Compilation rejects an empty input list. A single input remains an
    /// identity-shaped operation and is lowered to an exact materialization
    /// copy when its selected execution lane requires a distinct output.
    pub fn add_multi_input(
        &mut self,
        inputs: Vec<EffectGraphNodeId>,
        blend_mode: BlendMode,
        opacity: f32,
    ) -> EffectGraphNodeId {
        let id = self.alloc_id();
        self.graph.nodes.push(EffectGraphNode {
            id,
            kind: EffectGraphNodeKind::MultiInput { inputs, blend_mode, opacity },
        });
        id
    }

    pub fn add_mask(
        &mut self,
        input: EffectGraphNodeId,
        mask: EffectGraphNodeId,
        invert: bool,
        mask_op: crate::mask::MaskOp,
    ) -> EffectGraphNodeId {
        let id = self.alloc_id();
        self.graph.nodes.push(EffectGraphNode {
            id,
            kind: EffectGraphNodeKind::Mask { input, mask, invert, mask_op },
        });
        id
    }

    /// Add one synthetic Mask raster value with no graph-value inputs.
    ///
    /// The returned alpha-domain value must be consumed by an explicit Mask
    /// or other compatible compositing node. Preparation and execution remain
    /// subject to the owning Effect stage's declared modes and resource
    /// contract.
    pub fn add_mask_source(
        &mut self,
        shape: crate::mask::MaskShape,
        feather: f32,
        expansion: f32,
        opacity: f32,
    ) -> EffectGraphNodeId {
        self.add_mask_source_with_invert(shape, feather, expansion, opacity, false)
    }

    /// Add one synthetic Mask raster whose inversion is part of the produced
    /// AlphaMask value rather than a later picture-alpha operation.
    pub fn add_mask_source_with_invert(
        &mut self,
        shape: crate::mask::MaskShape,
        feather: f32,
        expansion: f32,
        opacity: f32,
        invert: bool,
    ) -> EffectGraphNodeId {
        let id = self.alloc_id();
        self.graph.nodes.push(EffectGraphNode {
            id,
            kind: EffectGraphNodeKind::MaskSource { shape, feather, expansion, opacity, invert },
        });
        id
    }

    /// Combine two AlphaMask-domain values with canonical window-stack algebra.
    pub fn add_mask_combine(
        &mut self,
        left: EffectGraphNodeId,
        right: EffectGraphNodeId,
        mask_op: crate::mask::MaskOp,
    ) -> EffectGraphNodeId {
        self.add_mask_combine_with_mode(left, right, mask_op.into())
    }

    /// Combine two AlphaMask planes by the specified coverage or pixel algebra.
    pub fn add_mask_combine_with_mode(
        &mut self,
        left: EffectGraphNodeId,
        right: EffectGraphNodeId,
        mask_op: MaskCombineMode,
    ) -> EffectGraphNodeId {
        let id = self.alloc_id();
        self.graph.nodes.push(EffectGraphNode {
            id,
            kind: EffectGraphNodeKind::MaskCombine { left, right, mask_op },
        });
        id
    }

    /// Apply a grade matte while preserving the base picture coverage alpha.
    pub fn add_matte_mix(
        &mut self,
        base: EffectGraphNodeId,
        graded: EffectGraphNodeId,
        matte: EffectGraphNodeId,
    ) -> EffectGraphNodeId {
        self.add_matte_mix_with_amount(base, graded, matte, 1.0)
    }

    /// Mix the two pictures through a unit matte scaled by an authored unit amount.
    pub fn add_matte_mix_with_amount(
        &mut self,
        base: EffectGraphNodeId,
        graded: EffectGraphNodeId,
        matte: EffectGraphNodeId,
        amount: f32,
    ) -> EffectGraphNodeId {
        let id = self.alloc_id();
        self.graph.nodes.push(EffectGraphNode {
            id,
            kind: EffectGraphNodeKind::MatteMix { base, graded, matte, amount },
        });
        id
    }

    /// Compare two working pictures inside an authored source-pixel rectangle.
    pub fn add_preview_window(
        &mut self,
        original: EffectGraphNodeId,
        processed: EffectGraphNodeId,
        window: crate::EffectPreviewWindow,
    ) -> EffectGraphNodeId {
        let id = self.alloc_id();
        self.graph.nodes.push(EffectGraphNode {
            id,
            kind: EffectGraphNodeKind::PreviewWindow { original, processed, window },
        });
        id
    }

    /// Observe an absolute media sample instead of the Definition's entering value.
    pub fn add_fixed_grain_sample_display(
        &mut self,
        request: crate::grain_calibration::GrainCalibrationRequest,
        color: [f32; 4],
    ) -> Result<EffectGraphNodeId, crate::EffectGraphBuildError> {
        let slot = self.next_auxiliary_slot()?;
        let input = self.append_external_input(
            slot,
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            EffectColorDomainContract::SCENE_LINEAR,
        );
        let id = self.alloc_id();
        self.graph.nodes.push(EffectGraphNode {
            id,
            kind: EffectGraphNodeKind::GrainSampleBoxes {
                input,
                placement: crate::grain_calibration::GrainSampleBoxPlacement::Pending {
                    request,
                    color,
                },
            },
        });
        Ok(id)
    }

    /// Declare a host auxiliary raster for this layer.
    ///
    /// The returned value is a zero-input producer; it must be consumed by
    /// [`Self::add_auxiliary_effect`] or [`Self::append_multi_source`]. The
    /// alpha declaration is derived from `format`; use
    /// [`Self::append_external_input_with`] to widen it or to retime the raster.
    pub fn append_external_input(
        &mut self,
        slot: u32,
        format: crate::EffectValueFormat,
        domain: EffectColorDomainContract,
    ) -> EffectGraphNodeId {
        self.append_external_input_with(
            slot,
            format,
            mondrian_core::ColorFrameAlphaFormats::only(format.alpha()),
            domain,
            TimelineTime::ZERO,
        )
    }

    /// Declare a required, statically authored picture source in a prepared Definition.
    ///
    /// Slots are allocated across this builder, rather than being a local slot 0
    /// for each Effect. Prepared programs retain the source separately in stage
    /// evidence; `finish()` itself still returns only the pure pixel graph.
    pub fn append_visual_source_input(
        &mut self,
        effect: &mondrian_core::effect_data::EffectNode,
        parameter_id: &mondrian_core::ParameterId,
        format: crate::EffectValueFormat,
        domain: EffectColorDomainContract,
    ) -> Result<EffectGraphNodeId, crate::EffectGraphBuildError> {
        self.append_visual_source_input_at(effect, parameter_id, format, domain, TimelineTime::ZERO)
    }

    /// Bind a source with a native Definition's exact offset in the consumer's clock.
    pub(crate) fn append_visual_source_input_at(
        &mut self,
        effect: &mondrian_core::effect_data::EffectNode,
        parameter_id: &mondrian_core::ParameterId,
        format: crate::EffectValueFormat,
        domain: EffectColorDomainContract,
        offset: TimelineTime,
    ) -> Result<EffectGraphNodeId, crate::EffectGraphBuildError> {
        let slot = self.next_auxiliary_slot()?;
        let invalid = |reason| crate::EffectGraphBuildError::InvalidAuthorState {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            reason,
        };
        let authored_reference =
            effect.evaluate_visual_source_parameter(parameter_id).ok_or_else(|| {
                invalid(format!(
                    "visual source parameter `{parameter_id}` is absent or invalid"
                ))
            })?;
        let reference = authored_reference.checked_offset(offset).map_err(|error| {
            invalid(format!(
                "visual source parameter `{parameter_id}` cannot be retimed: {error}"
            ))
        })?;
        if format.precision() != crate::EffectWorkingPrecision::Float32
            || format.domain() != EffectColorDomain::SceneLinearRgb
            || !format.alpha().is_straight_compatible()
            || domain != EffectColorDomainContract::SCENE_LINEAR
        {
            return Err(invalid(
                "authored auxiliary sources require scene-linear Float32 independent RGB".into(),
            ));
        }
        if reference == mondrian_core::VisualSourceReference::Unbound
            || self.unavailable_auxiliary_sources.contains(&reference)
        {
            self.missing_auxiliary_preview_request =
                Some(crate::auxiliary_preview::MissingAuxiliaryPreviewRequest {
                    effect_id: effect.id,
                    parameter_id: parameter_id.clone(),
                    authored_reference,
                    reference,
                    slot,
                });
            return Err(crate::EffectGraphBuildError::MissingAuxiliaryInput {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                parameter_id: parameter_id.clone(),
                slot,
            });
        }
        let retime = reference.retime().ok_or(crate::EffectGraphBuildError::InvalidGraph)?;
        let producer = self.append_external_input_with(
            slot,
            format,
            mondrian_core::ColorFrameAlphaFormats::only(format.alpha()),
            domain,
            retime.time_offset,
        );
        self.auxiliary_sources.push(AuxiliarySourceBinding {
            producer,
            slot,
            effect_id: effect.id,
            parameter_id: parameter_id.clone(),
            authored_reference,
            reference,
        });
        Ok(producer)
    }

    /// Bind a prior sample of this Definition's entering edge as a host raster.
    pub(crate) fn append_effect_input_history(
        &mut self,
        format: crate::EffectValueFormat,
        offset: TimelineTime,
    ) -> Result<EffectGraphNodeId, crate::EffectGraphBuildError> {
        if !offset.is_negative() {
            return Err(crate::EffectGraphBuildError::InvalidGraph);
        }
        let slot = self.next_auxiliary_slot()?;
        let producer = self.append_external_input_with(
            slot,
            format,
            mondrian_core::ColorFrameAlphaFormats::only(format.alpha()),
            EffectColorDomainContract::SCENE_LINEAR,
            offset,
        );
        self.input_history.push(EffectInputHistoryBinding { producer, slot, offset });
        Ok(producer)
    }

    pub(crate) fn append_clean_plate(
        &mut self,
        grade: crate::clean_plate::CleanPlateGrade,
    ) -> Result<(), crate::EffectGraphBuildError> {
        self.append_stage_auxiliary(
            EffectRenderOp::CleanPlate { grade },
            AuxiliaryRole::Layer,
            crate::clean_plate::PLATE_SAMPLING,
        )
    }

    pub(crate) fn append_channel_extract(
        &mut self,
        grade: crate::data_plane::ChannelExtractGrade,
    ) -> Result<(), crate::EffectGraphBuildError> {
        self.append_stage_auxiliary(
            EffectRenderOp::ChannelExtract { grade },
            AuxiliaryRole::Map,
            grade.sampling(),
        )
    }

    pub(crate) fn append_ambient_occlusion(
        &mut self,
        grade: crate::ambient_occlusion::AmbientOcclusionGrade,
    ) -> Result<(), crate::EffectGraphBuildError> {
        self.append_stage_auxiliary(
            EffectRenderOp::AmbientOcclusion { grade },
            AuxiliaryRole::Map,
            grade.sampling(),
        )
    }

    pub(crate) fn append_multi_id_matte(
        &mut self,
        grade: crate::data_plane::multi_id::MultiIdMatteGrade,
        selection: crate::data_plane::multi_id::MultiIdList,
    ) -> Result<(), crate::EffectGraphBuildError> {
        self.append_stage_auxiliary(
            EffectRenderOp::MultiIdMatte { grade, selection: std::sync::Arc::new(selection) },
            AuxiliaryRole::Map,
            grade.sampling(),
        )
    }

    pub(crate) fn append_data_matte(
        &mut self,
        grade: crate::data_plane::DataMatteGrade,
    ) -> Result<(), crate::EffectGraphBuildError> {
        self.append_stage_auxiliary(
            EffectRenderOp::DataMatte { grade },
            AuxiliaryRole::Map,
            grade.sampling(),
        )
    }

    pub(crate) fn append_source_z_blur(
        &mut self,
        grade: crate::DepthBlurGrade,
    ) -> Result<(), crate::EffectGraphBuildError> {
        debug_assert!(grade.uses_source_z());
        let sampling = grade.auxiliary_sampling();
        self.append_stage_auxiliary(
            EffectRenderOp::DepthBlur { grade },
            AuxiliaryRole::Map,
            sampling,
        )
    }

    pub(crate) fn append_field_depth(
        &mut self,
        grade: crate::field_depth::FieldDepthGrade,
    ) -> Result<(), crate::EffectGraphBuildError> {
        self.append_stage_auxiliary(
            EffectRenderOp::FieldDepth { grade },
            AuxiliaryRole::Map,
            grade.sampling(),
        )
    }

    fn append_stage_auxiliary(
        &mut self,
        op: EffectRenderOp,
        role: AuxiliaryRole,
        sampling: AuxiliarySampling,
    ) -> Result<(), crate::EffectGraphBuildError> {
        let source = self.append_stage_input()?;
        self.current_output =
            self.add_auxiliary_effect(self.current_output, source, op, role, sampling);
        Ok(())
    }

    /// A sparse map may not recursively generate a second displacement
    /// demand. Every selected prefix picture must retain the same pixel grid.
    pub(crate) fn supports_time_displacement_prefix(&self) -> bool {
        self.graph.nodes.iter().all(|node| {
            node.raster_change().is_identity()
                && !matches!(
                    node.kind,
                    EffectGraphNodeKind::MultiSource {
                        effect: crate::MultiSourceEffect::TimeDisplacement(_),
                        ..
                    }
                )
        })
    }

    /// Required leaf owned by a definition, outside the authored visual references.
    pub(crate) fn append_stage_input(
        &mut self,
    ) -> Result<EffectGraphNodeId, crate::EffectGraphBuildError> {
        let slot = self.next_auxiliary_slot()?;
        let alpha = mondrian_core::ColorFrameAlpha::StraightCoverage;
        let format = crate::EffectValueFormat::new(
            crate::EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            alpha,
        );
        let source = self.append_external_input_with(
            slot,
            format,
            mondrian_core::ColorFrameAlphaFormats::only(alpha),
            EffectColorDomainContract::SCENE_LINEAR,
            TimelineTime::ZERO,
        );
        Ok(source)
    }

    fn next_auxiliary_slot(&self) -> Result<u32, crate::EffectGraphBuildError> {
        let used = self
            .graph
            .nodes
            .iter()
            .filter_map(|node| match node.kind {
                EffectGraphNodeKind::ExternalInput { slot, .. } => Some(slot),
                _ => None,
            })
            .collect::<HashSet<_>>();
        (0..=used.len())
            .filter_map(|slot| u32::try_from(slot).ok())
            .find(|slot| *slot != UNBOUND_AUXILIARY_SLOT && !used.contains(slot))
            .ok_or(crate::EffectGraphBuildError::InvalidGraph)
    }

    /// Declare a host auxiliary raster with an explicit alpha set and retime.
    pub fn append_external_input_with(
        &mut self,
        slot: u32,
        format: crate::EffectValueFormat,
        alpha: mondrian_core::ColorFrameAlphaFormats,
        domain: EffectColorDomainContract,
        time_offset: TimelineTime,
    ) -> EffectGraphNodeId {
        let id = self.alloc_id();
        self.graph.nodes.push(EffectGraphNode {
            id,
            kind: EffectGraphNodeKind::ExternalInput { slot, format, alpha, domain, time_offset },
        });
        id
    }

    /// Apply `op` to `input` while reading `auxiliary`.
    ///
    /// `auxiliary` may be an external producer or a graph-local value. It must
    /// not equal the primary input or this node's own output.
    pub fn add_auxiliary_effect(
        &mut self,
        input: EffectGraphNodeId,
        auxiliary: EffectGraphNodeId,
        op: EffectRenderOp,
        role: AuxiliaryRole,
        sampling: AuxiliarySampling,
    ) -> EffectGraphNodeId {
        let id = self.alloc_id();
        self.graph.nodes.push(EffectGraphNode {
            id,
            kind: EffectGraphNodeKind::AuxiliaryEffect {
                input,
                auxiliary,
                op,
                role,
                sampling,
                output_matte: false,
            },
        });
        id
    }

    /// Project an auxiliary picture onto the primary grid and extract a separate matte.
    ///
    /// The primary alpha does not influence this mask. Luminance is derived
    /// from associated RGB so hidden colors outside coverage stay black.
    pub fn add_layer_matte(
        &mut self,
        input: EffectGraphNodeId,
        auxiliary: EffectGraphNodeId,
        channel: crate::SetMatteChannel,
        invert: bool,
        stretch: bool,
    ) -> EffectGraphNodeId {
        let grade = crate::SetMatteGrade {
            channel,
            invert,
            stretch,
            combine: false,
            premultiply: true,
        };
        let id = self.alloc_id();
        self.graph.nodes.push(EffectGraphNode {
            id,
            kind: EffectGraphNodeKind::AuxiliaryEffect {
                input,
                auxiliary,
                op: EffectRenderOp::SetMatte { grade },
                role: AuxiliaryRole::Layer,
                sampling: grade.sampling(),
                output_matte: true,
            },
        });
        id
    }

    /// Apply `op` to `input` while reading `auxiliary` with its role defaults.
    pub fn add_auxiliary_effect_with_role(
        &mut self,
        input: EffectGraphNodeId,
        auxiliary: EffectGraphNodeId,
        op: EffectRenderOp,
        role: AuxiliaryRole,
    ) -> EffectGraphNodeId {
        self.add_auxiliary_effect(input, auxiliary, op, role, role.default_sampling())
    }

    /// Append a collage on the current canvas. Each `None` reads that canvas.
    pub fn append_video_collage(
        &mut self,
        grade: crate::VideoCollageGrade,
        sources: impl Into<Arc<[Option<EffectGraphNodeId>]>>,
    ) -> EffectGraphNodeId {
        self.append_multi_source(crate::MultiSourceEffect::VideoCollage(grade), sources)
    }

    /// Append an ordered image kernel. Every bound port must be an external leaf.
    pub fn append_multi_source(
        &mut self,
        effect: crate::MultiSourceEffect,
        sources: impl Into<Arc<[Option<EffectGraphNodeId>]>>,
    ) -> EffectGraphNodeId {
        let id = self.alloc_id();
        self.graph.nodes.push(EffectGraphNode {
            id,
            kind: EffectGraphNodeKind::MultiSource {
                input: self.current_output,
                sources: sources.into(),
                effect,
            },
        });
        self.current_output = id;
        id
    }

    pub fn set_current_output(&mut self, node_id: EffectGraphNodeId) {
        self.current_output = node_id;
    }

    pub fn blend_current_with<F>(
        &mut self,
        blend_mode: BlendMode,
        opacity: f32,
        build_overlay: F,
    ) -> EffectGraphValue
    where
        F: FnOnce(&mut Self, EffectGraphValue) -> EffectGraphValue,
    {
        let base = self.current_output;
        let overlay = build_overlay(self, base);
        let output = self.add_blend(base, overlay, blend_mode, opacity);
        self.current_output = output;
        output
    }

    pub fn mask_current_with<F>(
        &mut self,
        invert: bool,
        mask_op: crate::mask::MaskOp,
        build_mask: F,
    ) -> EffectGraphValue
    where
        F: FnOnce(&mut Self, EffectGraphValue) -> EffectGraphValue,
    {
        let input = self.current_output;
        let mask = build_mask(self, input);
        let output = self.add_mask(input, mask, invert, mask_op);
        self.current_output = output;
        output
    }

    pub fn finish(mut self) -> EffectRenderGraph {
        self.graph.output = Some(self.current_output);
        self.graph
    }

    fn alloc_id(&mut self) -> EffectGraphNodeId {
        let id = EffectGraphNodeId(self.next_id);
        self.next_id += 1;
        id
    }
}

/// A real float processor without a device implementation. Tests for negative
/// admission and transfer edges must survive new built-in GPU kernels.
#[cfg(test)]
pub(crate) fn cpu_only_test_processor() -> EffectRenderOp {
    EffectRenderOp::Custom {
        key: "test.cpu.horizontal_flip".to_owned(),
        params: serde_json::json!({}),
        cache_key: None,
        cache_policy: crate::EffectCachePolicy::Deterministic,
        processor: Some(crate::CustomEffectProcessorBinding::new_f32(Arc::new(
            |frame, _, _| {
                let width = frame.width() as usize;
                for row in frame.chunks_exact_mut(width) {
                    row.reverse();
                }
                Ok(())
            },
        ))),
    }
}

fn multi_source_requirements(
    effect: &crate::MultiSourceEffect,
) -> EffectImplementationRequirements {
    // Multi-source execution borrows full raster leaves. A particle ellipse is
    // pixel-local only in its unary form: any covered pixel can sample the layer.
    EffectImplementationRequirements {
        roi_from_effect_input: EffectRoiPropagation::FullFrame,
        ..render_op_requirements(&effect.render_op())
    }
}

pub(crate) fn render_op_requirements(op: &EffectRenderOp) -> EffectImplementationRequirements {
    let cpu_float = EffectImplementationRequirements {
        execution_modes: EffectExecutionModes::CPU_U8.union(EffectExecutionModes::CPU_F32),
        determinism: EffectDeterminism::Deterministic,
        temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
        roi_from_effect_input: EffectRoiPropagation::PixelLocal,
        resource_lifetime: EffectResourceLifetime::Frame,
    };
    match op {
        // These point grades reject normalized U8 in adjustment.rs.
        EffectRenderOp::ExposureGrade { .. }
        | EffectRenderOp::WhiteBalanceWorkbook { .. }
        | EffectRenderOp::ColorCompressor { .. }
        | EffectRenderOp::GamutLimiter { .. }
        | EffectRenderOp::GamutMapping { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::ColorAdjust { .. }
        | EffectRenderOp::WhiteBalance { .. }
        | EffectRenderOp::Primaries { .. }
        | EffectRenderOp::HdrGrading { .. }
        | EffectRenderOp::AscCdl { .. }
        | EffectRenderOp::HighlightRecovery { .. }
        | EffectRenderOp::ColorCurves { .. }
        | EffectRenderOp::MattePreview { .. }
        | EffectRenderOp::Vignette { .. }
        | EffectRenderOp::Crop { .. } => EffectImplementationRequirements {
            execution_modes: cpu_float.execution_modes.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        // Focal falloff uses a center and half-diagonal relative to the full raster.
        EffectRenderOp::VignetteControlled { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        // Zoom samples the
        // whole kept rectangle back across the output frame, so it requires a
        // full-frame ROI; the output-local edge feather can stay pixel-local.
        EffectRenderOp::CropControlled { grade } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: if grade.zoom() {
                EffectRoiPropagation::FullFrame
            } else {
                EffectRoiPropagation::PixelLocal
            },
            ..cpu_float
        },
        EffectRenderOp::HueSaturationLightness { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        // These operations produce a matte. Only the exact scene-linear to
        // AlphaMask contract admits the device kernels below. Ordinary unary
        // use must not advertise a colour-preserving GPU point operation.
        EffectRenderOp::ChromaKey { .. } | EffectRenderOp::ChromaKeyWorkbook { .. } => {
            EffectImplementationRequirements {
                execution_modes: EffectExecutionModes::CPU_F32,
                ..cpu_float
            }
        }
        EffectRenderOp::LumaKeyMatte { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32,
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::HueSaturation { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::BlackAndWhite { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::ShiftChannels { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::Invert { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::Qualifier { qualifier } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::Expand {
                horizontal_pixels: qualifier.input_halo(),
                vertical_pixels: qualifier.input_halo(),
            },
            ..cpu_float
        },
        // Like other matte producers, only the explicit color-domain
        // contract admits a GPU implementation (domain_render_op_requirements).
        EffectRenderOp::QualifierKeyer { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32,
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::GaussianBlur { radius } => EffectImplementationRequirements {
            execution_modes: cpu_float.execution_modes.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: finite_radius_roi(*radius),
            ..cpu_float
        },
        EffectRenderOp::GaussianBlurControlled { grade } => {
            let (horizontal_pixels, vertical_pixels) = grade.axis_halo();
            EffectImplementationRequirements {
                execution_modes: cpu_float.execution_modes.union(EffectExecutionModes::GPU_F32),
                roi_from_effect_input: EffectRoiPropagation::Expand {
                    horizontal_pixels,
                    vertical_pixels,
                },
                ..cpu_float
            }
        }
        EffectRenderOp::Convolution { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::Expand {
                horizontal_pixels: crate::CONVOLUTION_HALO_PIXELS,
                vertical_pixels: crate::CONVOLUTION_HALO_PIXELS,
            },
            ..cpu_float
        },
        EffectRenderOp::Spherize { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::Magnify { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::Dent { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::Warp { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::GridWarp { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::BezierWarp { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::VrRotateSphere { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::VrSphereToPlane { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::VrProject2D { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::WireRemoval { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::RoughenEdges { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        // One reduction of the input window feeds the whole output.
        EffectRenderOp::EyedropperFill { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::Twirl { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::Offset { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::FindEdges { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::Expand {
                horizontal_pixels: crate::FIND_EDGES_HALO_PIXELS,
                vertical_pixels: crate::FIND_EDGES_HALO_PIXELS,
            },
            ..cpu_float
        },
        EffectRenderOp::Posterize { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::Scatter { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::RadialBlur { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::Split { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::ColorOffset { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::Equalize { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::AutoCorrect { grade } => EffectImplementationRequirements {
            execution_modes: if grade.execution_admission().is_ok() {
                EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
            } else {
                EffectExecutionModes::CPU_F32
            },
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        // Use the resolved sample shifts here and the conservative owner
        // span at instance admission, including one-sample clamped windows.
        EffectRenderOp::AutoCorrectTemporal { plan, .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            temporal_input: plan
                .shifts()
                .iter()
                .fold(EffectTemporalInputExtent::CURRENT_FRAME, |extent, shift| {
                    extent.merge(temporal_input_extent_for_sample_offset(*shift))
                }),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::PaintBucket { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::PixelBurst { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::SphereGrid { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::Plasma { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::ContourLights { grade, .. } => EffectImplementationRequirements {
            execution_modes: match grade.stroke() {
                crate::ContourLightsStrokeSource::MaskPaths => {
                    EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
                }
                crate::ContourLightsStrokeSource::ImageContours => EffectExecutionModes::CPU_F32,
            },
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::Extract { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::BrightnessContrast { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::Levels { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::LinearColorKey { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::Bulge { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::Flip { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::Ripple { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::WaveWarp { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::Transform { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::MotionWarp { .. }
        | EffectRenderOp::PointTrails { .. }
        | EffectRenderOp::StabilizationWarp { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::CornerPin { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::TurbulentDisplace { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::Deband { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::Glow { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::FractalNoise { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::ScreenKeyer { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::MatteRefine { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::Ramp { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::Arithmetic { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::LeaveColor { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::ChangeToColor { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::BroadcastSafe { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::HdrToneMapping { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::TestSignals { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::FourColorGradient { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::Checkerboard { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::CellPattern { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::Fractal { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::RemoveColorMatting { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::PhotoFilter { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::JpegDamage { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::PaletteMap { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::ChannelCombiner { .. }
        | EffectRenderOp::SetMatte { .. }
        | EffectRenderOp::Blend { .. }
        | EffectRenderOp::CompoundArithmetic { .. }
        | EffectRenderOp::Calculations { .. }
        | EffectRenderOp::SetChannels { .. }
        | EffectRenderOp::CleanPlate { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // Both inputs are sampled at the same output coordinate, so the
            // pixel-local envelope stays exact.
            ..cpu_float
        },
        EffectRenderOp::AnaglyphStereo { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // Pair and shift modes read other source positions (and outside a
            // cropped input), so the whole frame is required.
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::CompoundBlur { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The disc taps reach up to `max_blur` pixels into the frame, so the
            // input envelope cannot be narrowed to a tile.
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::Texturize { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The height map is sampled on its own grid and the tiled placement
            // wraps, so the input envelope cannot be narrowed to a tile.
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::PictureInPicture { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The window resamples the source raster at an arbitrary scale,
            // rotation and pan, so the input envelope cannot be narrowed.
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::InnerOuterKey { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The estimate samples the frame at an authored point and the
            // separable stages read beyond any tile, so the envelope is full.
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::Grid { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::CircleEllipse { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::CircleEllipseV2 { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::Fill { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::ColorBalance { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::SpillSuppressor { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::Choker { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::Minimax { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::ChannelBlur { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::Median { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::DustScratches { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::KeyCleaner { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::FilmLook { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The grain, the halation bloom and the glow reach a fixed
            // thirteen-pixel halo, so the input tile grows by that fixed
            // envelope rather than the whole frame.
            roi_from_effect_input: EffectRoiPropagation::PixelLocal,
            ..cpu_float
        },
        EffectRenderOp::BilateralBlur { .. }
        | EffectRenderOp::SmartBlur { .. }
        | EffectRenderOp::ChromaticAberrationRemoval { .. }
        | EffectRenderOp::Basic3D { .. }
        | EffectRenderOp::CameraView { .. }
        | EffectRenderOp::BlankingFill { .. }
        | EffectRenderOp::Deinterlace { .. }
        | EffectRenderOp::Watercolor { .. }
        | EffectRenderOp::Highlight { .. }
        | EffectRenderOp::RadialShadow { .. }
        | EffectRenderOp::ZoomBlur { .. }
        | EffectRenderOp::PageTurn { .. }
        | EffectRenderOp::GrowBounds { .. }
        | EffectRenderOp::Smear { .. }
        | EffectRenderOp::Reshape { .. }
        | EffectRenderOp::VrConverter { .. }
        | EffectRenderOp::DetailPreservingUpscale { .. }
        | EffectRenderOp::VideoCollage { .. }
        | EffectRenderOp::Caustics { .. }
        | EffectRenderOp::CardField { .. }
        | EffectRenderOp::Shatter { .. }
        | EffectRenderOp::Foam { .. }
        | EffectRenderOp::WaveWorld { .. }
        | EffectRenderOp::Fog3D { .. }
        | EffectRenderOp::Glass { .. }
        | EffectRenderOp::VectorBlur { .. }
        | EffectRenderOp::LightRays { .. }
        | EffectRenderOp::CameraLensBlur { .. }
        | EffectRenderOp::DepthBlur { .. }
        | EffectRenderOp::MultiIdMatte { .. }
        | EffectRenderOp::DataMatte { .. }
        | EffectRenderOp::AmbientOcclusion { .. }
        | EffectRenderOp::ChannelExtract { .. }
        | EffectRenderOp::FieldDepth { .. }
        | EffectRenderOp::EnvironmentMap { .. }
        | EffectRenderOp::SurfaceMap { .. }
        | EffectRenderOp::LightingEffects { .. }
        | EffectRenderOp::AdvancedLightning { .. }
        | EffectRenderOp::Paint { .. }
        | EffectRenderOp::Liquify { .. }
        | EffectRenderOp::DeadPixelFixer { .. }
        | EffectRenderOp::FilmDamage { .. }
        | EffectRenderOp::DifferenceMatte { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::TimeDisplacement { grade } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            temporal_input: grade.temporal_extent(),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::DisplacementMap { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32,
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::SelectiveColor { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The kernel reads the whole sample to resolve its ink, so the
            // definition-level envelope cannot narrow the input tile.
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::MaskPathStroke { .. } | EffectRenderOp::ParticleSystem { .. } => {
            EffectImplementationRequirements {
                execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
                roi_from_effect_input: EffectRoiPropagation::PixelLocal,
                ..cpu_float
            }
        }
        EffectRenderOp::Stroke { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The band is centred on a contour the kernel finds by scanning
            // the whole frame, so the input tile cannot be narrowed.
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::LensDistortion { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::LensFlare { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::PolarCoordinates { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::Mirror { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::BrushStrokes { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::Bevel { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::Expand {
                horizontal_pixels: crate::BEVEL_HALO_PIXELS,
                vertical_pixels: crate::BEVEL_HALO_PIXELS,
            },
            ..cpu_float
        },
        EffectRenderOp::Kaleidoscope { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::MotionTile { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::Mosaic { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::Noise { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::Threshold { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::Tint { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::Vibrance { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::Tritone { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::ColorEmboss { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::Expand {
                horizontal_pixels: crate::COLOR_EMBOSS_HALO_PIXELS,
                vertical_pixels: crate::COLOR_EMBOSS_HALO_PIXELS,
            },
            ..cpu_float
        },
        EffectRenderOp::Emboss { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::Expand {
                horizontal_pixels: crate::EMBOSS_HALO_PIXELS,
                vertical_pixels: crate::EMBOSS_HALO_PIXELS,
            },
            ..cpu_float
        },
        EffectRenderOp::DropShadow { grade } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: grade.input_halo().map_or(
                EffectRoiPropagation::FullFrame,
                |(horizontal_pixels, vertical_pixels)| EffectRoiPropagation::Expand {
                    horizontal_pixels,
                    vertical_pixels,
                },
            ),
            ..cpu_float
        },
        EffectRenderOp::ChannelMixer { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::DirectionalBlur { length, .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: crate::directional_blur::directional_blur_axis_halo(*length)
                .map_or(EffectRoiPropagation::FullFrame, |(horizontal, vertical)| {
                    EffectRoiPropagation::Expand {
                        horizontal_pixels: horizontal,
                        vertical_pixels: vertical,
                    }
                }),
            ..cpu_float
        },
        EffectRenderOp::BoxBlur { radius, iterations, direction, .. } => {
            EffectImplementationRequirements {
                execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
                roi_from_effect_input: crate::box_blur::box_blur_axis_halo(
                    *radius,
                    *iterations,
                    *direction,
                )
                .map_or(
                    EffectRoiPropagation::FullFrame,
                    |(horizontal, vertical)| EffectRoiPropagation::Expand {
                        horizontal_pixels: horizontal,
                        vertical_pixels: vertical,
                    },
                ),
                ..cpu_float
            }
        }
        EffectRenderOp::Sharpen { .. } => EffectImplementationRequirements {
            execution_modes: cpu_float.execution_modes.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: finite_radius_roi(crate::effect::SHARPEN_BLUR_RADIUS_PIXELS),
            ..cpu_float
        },
        EffectRenderOp::UnsharpMask { radius, .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: crate::adjustment::gaussian_blur_input_halo(*radius).map_or(
                EffectRoiPropagation::FullFrame,
                |halo| EffectRoiPropagation::Expand {
                    horizontal_pixels: halo,
                    vertical_pixels: halo,
                },
            ),
            ..cpu_float
        },
        EffectRenderOp::ChromaticAberration { .. } => EffectImplementationRequirements {
            execution_modes: cpu_float.execution_modes.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::PrismBlur { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::Grain { .. } => EffectImplementationRequirements {
            execution_modes: cpu_float.execution_modes.union(EffectExecutionModes::GPU_F32),
            determinism: EffectDeterminism::FrameSeeded,
            ..cpu_float
        },
        // The device uses a separate pipeline for the absolute coordinate
        // tables. Both backends read only the current input pixel.
        EffectRenderOp::FilmGrain { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            determinism: EffectDeterminism::FrameSeeded,
            ..cpu_float
        },
        // Clip anchors are whole-frame statistics on both backends.
        EffectRenderOp::ShadowHighlight { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        // The op reads only its resolved window, within the wider owner span.
        EffectRenderOp::ShadowHighlightTemporal { plan, .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            temporal_input: plan
                .shifts()
                .iter()
                .fold(EffectTemporalInputExtent::CURRENT_FRAME, |extent, shift| {
                    extent.merge(temporal_input_extent_for_sample_offset(*shift))
                }),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        // All grading phases use the same complete input raster.
        EffectRenderOp::IntegratedColor { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::ThreeWayColor { .. } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::Scanlines { .. } => EffectImplementationRequirements {
            execution_modes: cpu_float.execution_modes.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::Abstraction { .. } => EffectImplementationRequirements {
            execution_modes: cpu_float.execution_modes.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::Cartoon { .. } => EffectImplementationRequirements {
            execution_modes: cpu_float.execution_modes.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::LightLeak { .. } => EffectImplementationRequirements {
            execution_modes: cpu_float.execution_modes.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::ColorDifferenceKey { .. } => EffectImplementationRequirements {
            execution_modes: cpu_float.execution_modes.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::CineonConverter { .. } => EffectImplementationRequirements {
            execution_modes: cpu_float.execution_modes.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::ChromaticAdaptation { .. } => EffectImplementationRequirements {
            execution_modes: cpu_float.execution_modes.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::StarBurst { .. } => EffectImplementationRequirements {
            execution_modes: cpu_float.execution_modes.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::ColorSpaceTransform { .. } => EffectImplementationRequirements {
            execution_modes: cpu_float.execution_modes.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::OcioColorSpaceTransform { .. } => EffectImplementationRequirements {
            execution_modes: cpu_float.execution_modes.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::AcesTransform { .. } => EffectImplementationRequirements {
            execution_modes: cpu_float.execution_modes.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::LightSweep { .. } => EffectImplementationRequirements {
            execution_modes: cpu_float.execution_modes.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::Shape { .. } | EffectRenderOp::SolidComposite { .. } => {
            EffectImplementationRequirements {
                execution_modes: cpu_float.execution_modes.union(EffectExecutionModes::GPU_F32),
                ..cpu_float
            }
        }
        EffectRenderOp::Beam { .. } => EffectImplementationRequirements {
            execution_modes: cpu_float.execution_modes.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::Strobe { .. } => EffectImplementationRequirements {
            execution_modes: cpu_float.execution_modes.union(EffectExecutionModes::GPU_F32),
            ..cpu_float
        },
        EffectRenderOp::TemporalFrameBlend { sample_offset, .. } => {
            EffectImplementationRequirements {
                // The cross-time edge itself is not a pixel operation, so no
                // single-frame GPU plan can record it: the fused point and
                // spatial lowerings refuse this operation by name. GPU Float32
                // is admitted only because the finite temporal device schedule
                // evaluates the edge on the device, while the scalar CPU
                // executor stays the semantic reference.
                execution_modes: cpu_float.execution_modes.union(EffectExecutionModes::GPU_F32),
                temporal_input: temporal_input_extent_for_sample_offset(*sample_offset),
                ..cpu_float
            }
        }
        EffectRenderOp::TemporalGrain { grade } => EffectImplementationRequirements {
            execution_modes: cpu_float.execution_modes.union(EffectExecutionModes::GPU_F32),
            temporal_input: grade.temporal_extent(),
            ..cpu_float
        },
        EffectRenderOp::MotionBlur { grade } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            temporal_input: grade.window().extent(),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::MotionDeblur { grade } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            temporal_input: grade.window().extent(),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        EffectRenderOp::MotionInterpolate { grade } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            temporal_input: grade.window().extent(),
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        // A single frozen reference uses the complete stage-entering raster
        // on both Float32 backends, even for a small requested output.
        EffectRenderOp::Deflicker { grade } => EffectImplementationRequirements {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            temporal_input: EffectTemporalInputExtent {
                past: crate::EffectTemporalSpan::Finite(grade.history_span()),
                future: crate::EffectTemporalSpan::None,
            },
            roi_from_effect_input: EffectRoiPropagation::FullFrame,
            ..cpu_float
        },
        // Spatial lowering accepts only current-frame styles. Frame Offset
        // consumes a frozen stage input in the temporal device schedule.
        EffectRenderOp::SimpleWireRemoval { grade, frame_shift } => {
            EffectImplementationRequirements {
                execution_modes: if grade.validate_frame_shift(*frame_shift).is_ok() {
                    EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
                } else {
                    EffectExecutionModes::CPU_F32
                },
                temporal_input: frame_shift.map_or(
                    EffectTemporalInputExtent::CURRENT_FRAME,
                    temporal_input_extent_for_sample_offset,
                ),
                roi_from_effect_input: EffectRoiPropagation::FullFrame,
                ..cpu_float
            }
        }
        EffectRenderOp::TemporalFrameResample { first, following, .. } => {
            EffectImplementationRequirements {
                execution_modes: cpu_float.execution_modes.union(EffectExecutionModes::GPU_F32),
                temporal_input: following.iter().fold(
                    temporal_input_extent_for_sample_offset(*first),
                    |extent, second| extent.merge(temporal_input_extent_for_sample_offset(*second)),
                ),
                ..cpu_float
            }
        }
        EffectRenderOp::SpatialGrain { grade } => EffectImplementationRequirements {
            execution_modes: cpu_float.execution_modes.union(EffectExecutionModes::GPU_F32),
            roi_from_effect_input: EffectRoiPropagation::Expand {
                horizontal_pixels: grade.halo(),
                vertical_pixels: grade.halo(),
            },
            ..cpu_float
        },
        EffectRenderOp::Lut3D { .. } | EffectRenderOp::ColorProfileConverter { .. } => {
            EffectImplementationRequirements {
                execution_modes: cpu_float.execution_modes.union(EffectExecutionModes::GPU_F32),
                resource_lifetime: EffectResourceLifetime::PreparedProgram,
                ..cpu_float
            }
        }
        EffectRenderOp::Custom { cache_policy, processor, .. } => {
            EffectImplementationRequirements {
                execution_modes: processor.as_ref().map_or(
                    EffectExecutionModes::CPU_U8,
                    crate::CustomEffectProcessorBinding::execution_modes,
                ),
                determinism: match cache_policy {
                    EffectCachePolicy::Deterministic => EffectDeterminism::Deterministic,
                    EffectCachePolicy::FrameDependent => EffectDeterminism::FrameSeeded,
                    EffectCachePolicy::Uncacheable => EffectDeterminism::Nondeterministic,
                },
                temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
                roi_from_effect_input: EffectRoiPropagation::UnknownRequiresFullFrame,
                resource_lifetime: EffectResourceLifetime::Frame,
            }
        }
    }
}

pub(crate) fn temporal_input_extent_for_sample_offset(
    sample_offset: TimelineTime,
) -> EffectTemporalInputExtent {
    if sample_offset.is_zero() {
        return EffectTemporalInputExtent::CURRENT_FRAME;
    }
    if sample_offset.is_negative() {
        return EffectTemporalInputExtent {
            past: TimelineTime::ZERO
                .checked_sub(sample_offset)
                .map(crate::EffectTemporalSpan::Finite)
                .unwrap_or(crate::EffectTemporalSpan::Unbounded),
            future: crate::EffectTemporalSpan::None,
        };
    }
    EffectTemporalInputExtent {
        past: crate::EffectTemporalSpan::None,
        future: crate::EffectTemporalSpan::Finite(sample_offset),
    }
}

/// Requirements of one zero-input host raster producer.
///
/// The host must already have retimed the raster to `time_offset`, so the node
/// itself only reads current-frame data; the retime shows up as the declared
/// temporal input extent that contract admission must cover.
fn external_input_node_requirements(
    format: crate::EffectValueFormat,
    time_offset: TimelineTime,
) -> EffectImplementationRequirements {
    EffectImplementationRequirements {
        execution_modes: external_input_execution_modes(format),
        determinism: EffectDeterminism::Deterministic,
        temporal_input: temporal_input_extent_for_sample_offset(time_offset),
        roi_from_effect_input: EffectRoiPropagation::PixelLocal,
        resource_lifetime: EffectResourceLifetime::Frame,
    }
}

fn external_input_execution_modes(format: crate::EffectValueFormat) -> EffectExecutionModes {
    match format.precision() {
        crate::EffectWorkingPrecision::NormalizedU8 => EffectExecutionModes::CPU_U8,
        crate::EffectWorkingPrecision::Float32 => {
            EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
        }
        crate::EffectWorkingPrecision::Float16 => EffectExecutionModes::NONE,
    }
}

fn domain_render_op_requirements(
    op: &EffectRenderOp,
    domain: EffectColorDomainContract,
) -> EffectImplementationRequirements {
    let mut requirements = render_op_requirements(op);
    if domain != EffectColorDomainContract::SCENE_LINEAR
        && matches!(
            op,
            EffectRenderOp::AutoCorrect { .. }
                | EffectRenderOp::AutoCorrectTemporal { .. }
                | EffectRenderOp::ShadowHighlight { .. }
                | EffectRenderOp::ShadowHighlightTemporal { .. }
                | EffectRenderOp::MotionBlur { .. }
                | EffectRenderOp::MotionDeblur { .. }
                | EffectRenderOp::MotionInterpolate { .. }
                | EffectRenderOp::ContourLights { .. }
        )
    {
        // Histogram statistics and dashed ink both operate on working RGB.
        requirements.execution_modes = EffectExecutionModes::CPU_F32;
    }
    if crate::box_blur::MatteFeatherKernel::for_graph_op(op, domain).is_some()
        || crate::GpuMatteSelection::for_graph_op(op, domain).is_some()
    {
        requirements.execution_modes =
            requirements.execution_modes.union(EffectExecutionModes::GPU_F32);
    }
    requirements
}

/// Requirements of one operation that reads a second input.
///
/// Each backend needs a dedicated auxiliary kernel. A Map still raises the ROI
/// tier to FullFrame when the operation itself is pixel-local.
fn auxiliary_effect_node_requirements(
    op: &EffectRenderOp,
    role: AuxiliaryRole,
    sampling: AuxiliarySampling,
) -> EffectImplementationRequirements {
    let mut modes = EffectExecutionModes::NONE;
    if crate::auxiliary::supports_auxiliary_f32(op) {
        modes = modes.union(EffectExecutionModes::CPU_F32);
    }
    if crate::gpu_pipeline::lower_auxiliary_spatial_pass(op, role, sampling, None, false).is_some()
    {
        modes = modes.union(EffectExecutionModes::GPU_F32);
    }
    let requirements = render_op_requirements(op);
    let execution_modes = if matches!(op, EffectRenderOp::DisplacementMap { .. }) {
        // The map-edge implementations are independent of unary admission.
        modes
    } else {
        requirements.execution_modes.intersection(modes)
    };
    EffectImplementationRequirements {
        execution_modes,
        roi_from_effect_input: merge_roi(
            requirements.roi_from_effect_input,
            role.roi_requirement(),
        ),
        ..requirements
    }
}

fn compositing_node_requirements() -> EffectImplementationRequirements {
    EffectImplementationRequirements {
        execution_modes: EffectExecutionModes::CPU_U8.union(EffectExecutionModes::CPU_F32),
        determinism: EffectDeterminism::Deterministic,
        temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
        roi_from_effect_input: EffectRoiPropagation::PixelLocal,
        resource_lifetime: EffectResourceLifetime::Frame,
    }
}

fn gpu_blend_node_requirements() -> EffectImplementationRequirements {
    EffectImplementationRequirements {
        execution_modes: compositing_node_requirements()
            .execution_modes
            .union(EffectExecutionModes::GPU_F32),
        ..compositing_node_requirements()
    }
}

fn preview_window_requirements() -> EffectImplementationRequirements {
    EffectImplementationRequirements {
        execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
        ..gpu_blend_node_requirements()
    }
}

fn grain_sample_box_requirements() -> EffectImplementationRequirements {
    EffectImplementationRequirements {
        roi_from_effect_input: EffectRoiPropagation::FullFrame,
        ..preview_window_requirements()
    }
}

fn gpu_mask_node_requirements() -> EffectImplementationRequirements {
    EffectImplementationRequirements {
        execution_modes: compositing_node_requirements()
            .execution_modes
            .union(EffectExecutionModes::GPU_F32),
        ..compositing_node_requirements()
    }
}

fn finite_radius_roi(radius: f32) -> EffectRoiPropagation {
    crate::adjustment::gaussian_blur_input_halo(radius).map_or(
        EffectRoiPropagation::UnknownRequiresFullFrame,
        |pixels| EffectRoiPropagation::Expand {
            horizontal_pixels: pixels,
            vertical_pixels: pixels,
        },
    )
}

fn compose_roi(first: EffectRoiPropagation, second: EffectRoiPropagation) -> EffectRoiPropagation {
    match (first, second) {
        (EffectRoiPropagation::UnknownRequiresFullFrame, _)
        | (_, EffectRoiPropagation::UnknownRequiresFullFrame) => {
            EffectRoiPropagation::UnknownRequiresFullFrame
        }
        (EffectRoiPropagation::FullFrame, _) | (_, EffectRoiPropagation::FullFrame) => {
            EffectRoiPropagation::FullFrame
        }
        (EffectRoiPropagation::PixelLocal, roi) | (roi, EffectRoiPropagation::PixelLocal) => roi,
        (
            EffectRoiPropagation::Expand {
                horizontal_pixels: first_horizontal,
                vertical_pixels: first_vertical,
            },
            EffectRoiPropagation::Expand {
                horizontal_pixels: second_horizontal,
                vertical_pixels: second_vertical,
            },
        ) => EffectRoiPropagation::Expand {
            horizontal_pixels: first_horizontal.saturating_add(second_horizontal),
            vertical_pixels: first_vertical.saturating_add(second_vertical),
        },
    }
}

fn merge_roi(first: EffectRoiPropagation, second: EffectRoiPropagation) -> EffectRoiPropagation {
    match (first, second) {
        (EffectRoiPropagation::UnknownRequiresFullFrame, _)
        | (_, EffectRoiPropagation::UnknownRequiresFullFrame) => {
            EffectRoiPropagation::UnknownRequiresFullFrame
        }
        (EffectRoiPropagation::FullFrame, _) | (_, EffectRoiPropagation::FullFrame) => {
            EffectRoiPropagation::FullFrame
        }
        (EffectRoiPropagation::PixelLocal, roi) | (roi, EffectRoiPropagation::PixelLocal) => roi,
        (
            EffectRoiPropagation::Expand {
                horizontal_pixels: first_horizontal,
                vertical_pixels: first_vertical,
            },
            EffectRoiPropagation::Expand {
                horizontal_pixels: second_horizontal,
                vertical_pixels: second_vertical,
            },
        ) => EffectRoiPropagation::Expand {
            horizontal_pixels: first_horizontal.max(second_horizontal),
            vertical_pixels: first_vertical.max(second_vertical),
        },
    }
}

pub(crate) fn compile_effect_render_graph(plan: &EffectRenderPlan) -> EffectRenderGraph {
    compile_effect_render_graph_in_domain(plan, EffectColorDomainContract::SCENE_LINEAR)
}

/// Compile a linear effect plan with one explicit processing-domain contract.
pub(crate) fn compile_effect_render_graph_in_domain(
    plan: &EffectRenderPlan,
    domain_contract: EffectColorDomainContract,
) -> EffectRenderGraph {
    let mut graph = EffectRenderGraph::identity();
    let mut current = graph.output.unwrap_or(EffectGraphNodeId(0));

    for (index, op) in plan.ops.iter().cloned().enumerate() {
        let node_id = EffectGraphNodeId((index + 1) as u32);
        let kind = if domain_contract == EffectColorDomainContract::SCENE_LINEAR {
            EffectGraphNodeKind::UnaryEffect { input: current, op }
        } else {
            EffectGraphNodeKind::DomainEffect { input: current, op, domain_contract }
        };
        graph.nodes.push(EffectGraphNode { id: node_id, kind });
        current = node_id;
    }

    graph.output = Some(current);
    graph
}

/// Compile the reachable effect graph into explicit color-domain edges.
///
/// The graph source and final output are scene-linear by compositor contract.
/// RGB-to-RGB edges become renderer-owned OCIO transitions. Data and alpha
/// crossings are retained as blockers so callers fail closed instead of
/// interpreting them as picture RGB.
pub(crate) fn compile_effect_domain_plan(
    graph: &EffectRenderGraph,
    schedule: &EffectExecutionSchedule,
) -> Option<CompiledEffectDomainPlan> {
    let mut plan = CompiledEffectDomainPlan::default();

    for node_id in &schedule.ordered_nodes {
        let node = graph.node(*node_id)?;
        let output_domain = match &node.kind {
            EffectGraphNodeKind::Source => EffectColorDomain::SceneLinearRgb,
            EffectGraphNodeKind::CustomSource { domain_contract, .. } => domain_contract.output,
            EffectGraphNodeKind::UnaryEffect { input, .. } => {
                let input_domain = *plan.node_output_domains.get(input)?;
                plan_domain_edge(
                    &mut plan,
                    Some(node.id),
                    *input,
                    input_domain,
                    EffectColorDomain::SceneLinearRgb,
                    EffectDomainBlockerKind::NonRgbDomainTransition,
                );
                EffectColorDomain::SceneLinearRgb
            }
            EffectGraphNodeKind::DomainEffect { input, domain_contract, .. } => {
                let input_domain = *plan.node_output_domains.get(input)?;
                plan_domain_edge(
                    &mut plan,
                    Some(node.id),
                    *input,
                    input_domain,
                    domain_contract.input,
                    EffectDomainBlockerKind::NonRgbDomainTransition,
                );
                domain_contract.output
            }
            EffectGraphNodeKind::Blend { base, overlay, .. } => {
                let base_domain = *plan.node_output_domains.get(base)?;
                let overlay_domain = *plan.node_output_domains.get(overlay)?;
                plan_domain_edge(
                    &mut plan,
                    Some(node.id),
                    *overlay,
                    overlay_domain,
                    base_domain,
                    EffectDomainBlockerKind::NonRgbDomainTransition,
                );
                base_domain
            }
            EffectGraphNodeKind::Mask { input, mask, .. } => {
                let input_domain = *plan.node_output_domains.get(input)?;
                let mask_domain = *plan.node_output_domains.get(mask)?;
                if mask_domain != EffectColorDomain::AlphaMask {
                    plan.blockers.push(EffectDomainBlocker {
                        consumer: Some(node.id),
                        input: *mask,
                        from: mask_domain,
                        to: EffectColorDomain::AlphaMask,
                        kind: EffectDomainBlockerKind::MaskInputIsNotAlpha,
                    });
                }
                input_domain
            }
            EffectGraphNodeKind::MaskSource { .. } => EffectColorDomain::AlphaMask,
            EffectGraphNodeKind::MaskCombine { left, right, .. } => {
                for input in [*left, *right] {
                    let input_domain = *plan.node_output_domains.get(&input)?;
                    if input_domain != EffectColorDomain::AlphaMask {
                        plan.blockers.push(EffectDomainBlocker {
                            consumer: Some(node.id),
                            input,
                            from: input_domain,
                            to: EffectColorDomain::AlphaMask,
                            kind: EffectDomainBlockerKind::MaskInputIsNotAlpha,
                        });
                    }
                }
                EffectColorDomain::AlphaMask
            }
            EffectGraphNodeKind::MatteMix { base, graded, matte, .. } => {
                let base_domain = *plan.node_output_domains.get(base)?;
                let graded_domain = *plan.node_output_domains.get(graded)?;
                plan_domain_edge(
                    &mut plan,
                    Some(node.id),
                    *graded,
                    graded_domain,
                    base_domain,
                    EffectDomainBlockerKind::NonRgbDomainTransition,
                );
                let matte_domain = *plan.node_output_domains.get(matte)?;
                if matte_domain != EffectColorDomain::AlphaMask {
                    plan.blockers.push(EffectDomainBlocker {
                        consumer: Some(node.id),
                        input: *matte,
                        from: matte_domain,
                        to: EffectColorDomain::AlphaMask,
                        kind: EffectDomainBlockerKind::MaskInputIsNotAlpha,
                    });
                }
                base_domain
            }
            EffectGraphNodeKind::PreviewWindow { original, processed, .. } => {
                let domain = *plan.node_output_domains.get(original)?;
                let processed_domain = *plan.node_output_domains.get(processed)?;
                plan_domain_edge(
                    &mut plan,
                    Some(node.id),
                    *processed,
                    processed_domain,
                    domain,
                    EffectDomainBlockerKind::NonRgbDomainTransition,
                );
                domain
            }
            EffectGraphNodeKind::GrainSampleBoxes { input, .. } => {
                let domain = *plan.node_output_domains.get(input)?;
                plan_domain_edge(
                    &mut plan,
                    Some(node.id),
                    *input,
                    domain,
                    EffectColorDomain::SceneLinearRgb,
                    EffectDomainBlockerKind::NonRgbDomainTransition,
                );
                EffectColorDomain::SceneLinearRgb
            }
            EffectGraphNodeKind::MultiInput { inputs, .. } => {
                let first = *inputs.first()?;
                let target_domain = *plan.node_output_domains.get(&first)?;
                for input in inputs.iter().skip(1) {
                    let input_domain = *plan.node_output_domains.get(input)?;
                    plan_domain_edge(
                        &mut plan,
                        Some(node.id),
                        *input,
                        input_domain,
                        target_domain,
                        EffectDomainBlockerKind::NonRgbDomainTransition,
                    );
                }
                target_domain
            }
            EffectGraphNodeKind::ExternalInput { domain, .. } => domain.output,
            EffectGraphNodeKind::AuxiliaryEffect {
                input, auxiliary, role, output_matte, ..
            } => {
                let input_domain = *plan.node_output_domains.get(input)?;
                let auxiliary_domain = *plan.node_output_domains.get(auxiliary)?;
                // Native auxiliary kernels have the same scene-linear contract
                // as UnaryEffect; they must not inherit a preceding display/log domain.
                let target_domain = EffectColorDomain::SceneLinearRgb;
                plan_domain_edge(
                    &mut plan,
                    Some(node.id),
                    *input,
                    input_domain,
                    target_domain,
                    EffectDomainBlockerKind::NonRgbDomainTransition,
                );
                if !(*role == AuxiliaryRole::Matte
                    && auxiliary_domain == EffectColorDomain::AlphaMask)
                {
                    plan_domain_edge(
                        &mut plan,
                        Some(node.id),
                        *auxiliary,
                        auxiliary_domain,
                        target_domain,
                        EffectDomainBlockerKind::NonRgbDomainTransition,
                    );
                }
                if *output_matte {
                    EffectColorDomain::AlphaMask
                } else {
                    target_domain
                }
            }
            EffectGraphNodeKind::MultiSource { input, sources, .. } => {
                let target = EffectColorDomain::SceneLinearRgb;
                for id in std::iter::once(input).chain(sources.iter().flatten()) {
                    let from = *plan.node_output_domains.get(id)?;
                    plan_domain_edge(
                        &mut plan,
                        Some(node.id),
                        *id,
                        from,
                        target,
                        EffectDomainBlockerKind::NonRgbDomainTransition,
                    );
                }
                target
            }
        };
        plan.node_output_domains.insert(node.id, output_domain);
    }

    let output = graph.output?;
    let output_domain = *plan.node_output_domains.get(&output)?;
    plan_domain_edge(
        &mut plan,
        None,
        output,
        output_domain,
        EffectColorDomain::SceneLinearRgb,
        EffectDomainBlockerKind::NonRgbDomainTransition,
    );
    Some(plan)
}

fn plan_domain_edge(
    plan: &mut CompiledEffectDomainPlan,
    consumer: Option<EffectGraphNodeId>,
    input: EffectGraphNodeId,
    from: EffectColorDomain,
    to: EffectColorDomain,
    blocker_kind: EffectDomainBlockerKind,
) {
    if from == to {
        return;
    }
    if from.is_rgb() && to.is_rgb() {
        plan.transitions.push(EffectDomainTransition { consumer, input, from, to });
    } else {
        plan.blockers
            .push(EffectDomainBlocker { consumer, input, from, to, kind: blocker_kind });
    }
}

fn compile_scheduled_effect_graph(plan: &EffectRenderPlan) -> Option<CompiledEffectGraph> {
    let graph = compile_effect_render_graph(plan);
    compile_scheduled_render_graph(graph)
}

#[doc(hidden)]
/// Compile one uncached reference plan with an explicit color-domain contract.
///
/// This constructor exists only for scalar/reference tests. Production
/// Preview and Export must obtain graphs from [`crate::PreparedEffectProgram`].
pub fn compile_reference_effect_graph_in_domain(
    plan: &EffectRenderPlan,
    domain_contract: EffectColorDomainContract,
) -> Option<CompiledEffectGraph> {
    let graph = compile_effect_render_graph_in_domain(plan, domain_contract);
    compile_scheduled_render_graph(graph)
}

fn compile_node_alpha_contracts(
    graph: &EffectRenderGraph,
    schedule: &EffectExecutionSchedule,
) -> Option<(
    HashMap<EffectGraphNodeId, crate::EffectAlphaContract>,
    crate::EffectImageScaleRequirement,
)> {
    let mut image_scale_requirement = crate::EffectImageScaleRequirement::Any;
    let contracts = schedule
        .ordered_nodes
        .iter()
        .map(|id| {
            let node = graph.node(*id)?;
            let contract = match &node.kind {
                EffectGraphNodeKind::Source => crate::EffectAlphaContract::IDENTITY,
                EffectGraphNodeKind::CustomSource {
                    op: EffectRenderOp::Custom { processor: Some(binding), .. },
                    ..
                } => {
                    let contract = binding.image_source_contract()?;
                    if binding.image_scale_requirement() == crate::EffectImageScaleRequirement::Unit
                    {
                        image_scale_requirement = crate::EffectImageScaleRequirement::Unit;
                    }
                    return Some((*id, contract));
                }
                EffectGraphNodeKind::CustomSource {
                    op: EffectRenderOp::FractalNoise { .. },
                    ..
                } => {
                    return Some((
                        *id,
                        crate::EffectAlphaContract::new(
                            mondrian_core::ColorFrameAlphaFormats::NONE,
                            crate::EffectAlphaOutputContract::Fixed(
                                mondrian_core::ColorFrameAlpha::StraightCoverage,
                            ),
                        ),
                    ));
                }
                EffectGraphNodeKind::CustomSource { .. } => return None,
                EffectGraphNodeKind::UnaryEffect {
                    op: EffectRenderOp::Custom { processor: Some(binding), .. },
                    ..
                }
                | EffectGraphNodeKind::DomainEffect {
                    op: EffectRenderOp::Custom { processor: Some(binding), .. },
                    ..
                } => {
                    if binding.image_scale_requirement() == crate::EffectImageScaleRequirement::Unit
                    {
                        image_scale_requirement = crate::EffectImageScaleRequirement::Unit;
                    }
                    binding.alpha_contract()
                }
                EffectGraphNodeKind::UnaryEffect {
                    op: EffectRenderOp::VrConverter { .. }, ..
                }
                | EffectGraphNodeKind::DomainEffect {
                    op: EffectRenderOp::VrConverter { .. },
                    ..
                }
                | EffectGraphNodeKind::MultiSource {
                    effect: crate::MultiSourceEffect::Fog3D(_),
                    ..
                } => {
                    image_scale_requirement = crate::EffectImageScaleRequirement::Unit;
                    crate::EffectAlphaContract::COVERAGE_OPERATION
                }
                EffectGraphNodeKind::AuxiliaryEffect { op, .. } if op.stage_plane().is_some() => {
                    image_scale_requirement = crate::EffectImageScaleRequirement::Unit;
                    crate::EffectAlphaContract::COVERAGE_OPERATION
                }
                EffectGraphNodeKind::UnaryEffect {
                    op: EffectRenderOp::DeadPixelFixer { grade },
                    ..
                }
                | EffectGraphNodeKind::DomainEffect {
                    op: EffectRenderOp::DeadPixelFixer { grade },
                    ..
                } => {
                    if grade.requires_unit_sampling() {
                        image_scale_requirement = crate::EffectImageScaleRequirement::Unit;
                    }
                    crate::EffectAlphaContract::COVERAGE_OPERATION
                }
                EffectGraphNodeKind::Blend { blend_mode: BlendMode::Normal, .. }
                | EffectGraphNodeKind::MultiInput { blend_mode: BlendMode::Normal, .. } => {
                    crate::EffectAlphaContract::NORMAL_OVER
                }
                EffectGraphNodeKind::ExternalInput { format, alpha, .. } => {
                    if !alpha.contains(format.alpha()) {
                        return None;
                    }
                    let contract = crate::EffectAlphaContract::new(
                        mondrian_core::ColorFrameAlphaFormats::NONE,
                        crate::EffectAlphaOutputContract::Negotiated(*alpha),
                    );
                    return contract.is_valid_source().then_some((*id, contract));
                }
                _ => crate::EffectAlphaContract::COVERAGE_OPERATION,
            };
            contract.is_valid().then_some((*id, contract))
        })
        .collect::<Option<HashMap<_, _>>>()?;
    Some((contracts, image_scale_requirement))
}

fn compile_scheduled_render_graph(graph: EffectRenderGraph) -> Option<CompiledEffectGraph> {
    let schedule = schedule_effect_render_graph(&graph)?;
    if !reachable_custom_processor_snapshots_are_complete(&graph, &schedule) {
        return None;
    }
    let auxiliary_inputs = collect_auxiliary_inputs(&graph).ok()?;
    let domain_plan = compile_effect_domain_plan(&graph, &schedule)?;
    let (execution_envelope, stage_bindings) =
        implementation_execution_evidence(&graph, &schedule)?;
    let node_execution_modes =
        compile_node_execution_modes(&graph, &schedule, &execution_envelope, &stage_bindings)?;
    let mut node_profiles = compile_effect_node_profiles(&graph, &schedule)?;
    constrain_cache_profiles_by_execution_envelope(&mut node_profiles, &execution_envelope);
    let (output_cache_policy, estimated_cost, output_cache_enabled) =
        compiled_effect_graph_cache_profile(&graph, &node_profiles)?;
    let (node_alpha_contracts, image_scale_requirement) =
        compile_node_alpha_contracts(&graph, &schedule)?;
    let identity = graph.semantic_identity();
    Some(CompiledEffectGraph {
        node_use_counts: effect_graph_node_use_counts(&graph),
        node_profiles,
        output_cache_policy,
        estimated_cost,
        output_cache_enabled,
        signature_hash: identity.diagnostic_hash(),
        identity,
        auxiliary_inputs,
        domain_plan,
        execution_envelope,
        stage_bindings,
        node_execution_modes,
        node_alpha_contracts,
        image_scale_requirement,
        graph,
        schedule,
    })
}

/// Refuse a graph whose auxiliary wiring cannot be satisfied at execution time.
///
/// This validates the structural contract only: every declared slot must be
/// bound, read, uniquely declared, and read with one consistent role and
/// sampling. Host availability is resolved later by the caller that owns the
/// slot bindings.
pub fn validate_auxiliary_graph(graph: &EffectRenderGraph) -> Result<(), EffectGraphError> {
    auxiliary_slot_declarations(graph).map(|_| ())
}

fn auxiliary_slot_declarations(
    graph: &EffectRenderGraph,
) -> Result<HashMap<u32, (AuxiliaryRole, AuxiliarySampling)>, EffectGraphError> {
    use std::collections::hash_map::Entry;

    let mut slots = HashMap::<u32, EffectGraphNodeId>::new();
    for node in &graph.nodes {
        if let EffectGraphNodeKind::ExternalInput { slot, format, alpha, domain, .. } = &node.kind {
            if domain.input != domain.output
                || format.domain() != domain.output
                || !alpha.contains(format.alpha())
            {
                return Err(EffectGraphError::InvalidAuxiliaryFormat { node: node.id });
            }
            if *slot == UNBOUND_AUXILIARY_SLOT {
                return Err(EffectGraphError::MissingAuxiliaryInput { slot: *slot });
            }
            if slots.insert(*slot, node.id).is_some() {
                return Err(EffectGraphError::DuplicateAuxiliarySlot { slot: *slot });
            }
        }
    }

    let mut declarations = HashMap::<u32, (AuxiliaryRole, AuxiliarySampling)>::new();
    let mut declare = |slot, role, sampling| match declarations.entry(slot) {
        Entry::Vacant(entry) => {
            entry.insert((role, sampling));
            Ok(())
        }
        Entry::Occupied(entry) if *entry.get() == (role, sampling) => Ok(()),
        Entry::Occupied(_) => Err(EffectGraphError::ConflictingAuxiliaryInput { slot }),
    };
    for node in &graph.nodes {
        match &node.kind {
            EffectGraphNodeKind::UnaryEffect { op, .. }
            | EffectGraphNodeKind::DomainEffect { op, .. }
            | EffectGraphNodeKind::CustomSource { op, .. }
            | EffectGraphNodeKind::AuxiliaryEffect { op, .. }
                if matches!(
                    op,
                    EffectRenderOp::Caustics { .. }
                        | EffectRenderOp::CardField { .. }
                        | EffectRenderOp::Shatter { .. }
                        | EffectRenderOp::Foam { .. }
                        | EffectRenderOp::TimeDisplacement { .. }
                        | EffectRenderOp::WaveWorld { .. }
                        | EffectRenderOp::Fog3D { .. }
                ) =>
            {
                return Err(EffectGraphError::InvalidMultiSourceInputs { node: node.id });
            }
            EffectGraphNodeKind::UnaryEffect {
                op:
                    EffectRenderOp::DepthBlur { .. }
                    | EffectRenderOp::MultiIdMatte { .. }
                    | EffectRenderOp::DataMatte { .. }
                    | EffectRenderOp::AmbientOcclusion { .. }
                    | EffectRenderOp::ChannelExtract { .. }
                    | EffectRenderOp::FieldDepth { .. },
                ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op:
                    EffectRenderOp::DepthBlur { .. }
                    | EffectRenderOp::MultiIdMatte { .. }
                    | EffectRenderOp::DataMatte { .. }
                    | EffectRenderOp::AmbientOcclusion { .. }
                    | EffectRenderOp::ChannelExtract { .. }
                    | EffectRenderOp::FieldDepth { .. },
                ..
            } => {
                return Err(EffectGraphError::InvalidAuxiliaryFormat { node: node.id });
            }
            EffectGraphNodeKind::AuxiliaryEffect {
                input,
                auxiliary,
                role,
                sampling,
                op,
                output_matte,
            } => {
                if *auxiliary == *input || *auxiliary == node.id {
                    return Err(EffectGraphError::SelfAuxiliaryInput { node: node.id });
                }
                if *output_matte
                    && !matches!(op, EffectRenderOp::SetMatte { grade }
                    if !grade.combine && *role == AuxiliaryRole::Layer)
                {
                    return Err(EffectGraphError::InvalidLayerMatte { node: node.id });
                }
                let auxiliary = graph
                    .node(*auxiliary)
                    .ok_or(EffectGraphError::NonExternalAuxiliaryInput { node: node.id })?;
                if let EffectRenderOp::DepthBlur { grade } = op
                    && (*role != AuxiliaryRole::Map
                        || *sampling != grade.auxiliary_sampling()
                        || !matches!(auxiliary.kind, EffectGraphNodeKind::ExternalInput {
                            format, ..
                        } if format.precision() == crate::EffectWorkingPrecision::Float32
                            && format.domain() == EffectColorDomain::SceneLinearRgb
                            && format.alpha().is_straight_compatible()))
                {
                    return Err(EffectGraphError::InvalidAuxiliaryFormat { node: node.id });
                }
                let stage_source = match op {
                    EffectRenderOp::CleanPlate { .. } => {
                        Some((AuxiliaryRole::Layer, crate::clean_plate::PLATE_SAMPLING))
                    }
                    EffectRenderOp::ChannelExtract { grade } => {
                        Some((AuxiliaryRole::Map, grade.sampling()))
                    }
                    EffectRenderOp::AmbientOcclusion { grade } => {
                        Some((AuxiliaryRole::Map, grade.sampling()))
                    }
                    EffectRenderOp::MultiIdMatte { grade, selection } => {
                        if !grade.matches(selection) {
                            return Err(EffectGraphError::InvalidAuxiliaryFormat { node: node.id });
                        }
                        Some((AuxiliaryRole::Map, grade.sampling()))
                    }
                    EffectRenderOp::DataMatte { grade } => {
                        Some((AuxiliaryRole::Map, grade.sampling()))
                    }
                    EffectRenderOp::DepthBlur { grade } if grade.uses_source_z() => {
                        Some((AuxiliaryRole::Map, grade.auxiliary_sampling()))
                    }
                    EffectRenderOp::FieldDepth { grade } => {
                        Some((AuxiliaryRole::Map, grade.sampling()))
                    }
                    _ => None,
                };
                if let Some(expected) = stage_source
                    && ((*role, *sampling) != expected
                        || !matches!(auxiliary.kind, EffectGraphNodeKind::ExternalInput {
                            format, time_offset, ..
                        } if format.precision() == crate::EffectWorkingPrecision::Float32
                            && format.domain() == EffectColorDomain::SceneLinearRgb
                            && format.alpha() == mondrian_core::ColorFrameAlpha::StraightCoverage
                            && time_offset == TimelineTime::ZERO))
                {
                    return Err(EffectGraphError::InvalidAuxiliaryFormat { node: node.id });
                }
                if let EffectGraphNodeKind::ExternalInput { slot, .. } = auxiliary.kind {
                    declare(slot, *role, *sampling)?;
                }
                // An explicit external primary view is a real raster input produced
                // outside the graph, declared by the same auxiliary effect that
                // consumes it as its owning primary operand. Hosts bind it through
                // the ordinary auxiliary slot contract.
                if let Some(EffectGraphNodeKind::ExternalInput { slot, .. }) =
                    graph.node(*input).map(|node| &node.kind)
                {
                    declare(*slot, *role, *sampling)?;
                }
            }
            EffectGraphNodeKind::MultiSource { input, sources, effect } => {
                let invalid = effect.invalid_sources(node.id);
                let ports = effect.ports();
                if let crate::MultiSourceEffect::GuidedMotion(g) = effect
                    && (g.layers == Default::default()
                        || !matches!(&**sources,[a,b] if a.is_some()==g.layers.warp && b.is_some()==g.layers.mask.is_some()))
                {
                    return Err(invalid);
                }
                if sources.len() != ports.len()
                    || matches!(
                        graph.node(*input).map(|node| &node.kind),
                        Some(EffectGraphNodeKind::ExternalInput { .. })
                    )
                {
                    return Err(invalid);
                }
                for (source, port) in sources.iter().zip(ports) {
                    use crate::multi_source::MultiSourcePort;
                    let stage_owned = matches!(
                        port,
                        MultiSourcePort::Native(_) | MultiSourcePort::TimeResult
                    );
                    let Some(source) = source else {
                        if !matches!(port, MultiSourcePort::Visual(_)) {
                            return Err(invalid);
                        }
                        continue;
                    };
                    let Some(EffectGraphNodeKind::ExternalInput {
                        slot,
                        format,
                        alpha,
                        time_offset,
                        domain,
                    }) = graph.node(*source).map(|node| &node.kind)
                    else {
                        return Err(invalid);
                    };
                    if stage_owned
                        && (*time_offset != TimelineTime::ZERO
                            || *domain != EffectColorDomainContract::SCENE_LINEAR)
                        || matches!(effect,crate::MultiSourceEffect::Stabilization(grade) if grade.history_offset()!=Some(*time_offset))
                        || matches!(
                            effect,
                            crate::MultiSourceEffect::TimeDisplacement(_)
                                | crate::MultiSourceEffect::Stabilization(_)
                        ) && (*domain != EffectColorDomainContract::SCENE_LINEAR
                            || format.alpha() != mondrian_core::ColorFrameAlpha::StraightCoverage)
                        || format.precision() != crate::EffectWorkingPrecision::Float32
                        || format.domain() != EffectColorDomain::SceneLinearRgb
                        || !format.alpha().is_straight_compatible()
                        || !alpha
                            .is_subset_of(mondrian_core::ColorFrameAlphaFormats::STRAIGHT_FLOAT)
                    {
                        return Err(invalid);
                    }
                    // The host supplies the complete transformed source. Any
                    // authored repetition is applied by the kernel itself.
                    declare(*slot, port.role(), port.sampling())?;
                }
            }
            EffectGraphNodeKind::GrainSampleBoxes { input, .. } => {
                if let Some(EffectGraphNodeKind::ExternalInput { slot, format, .. }) =
                    graph.node(*input).map(|node| &node.kind)
                {
                    if format.precision() != crate::EffectWorkingPrecision::Float32
                        || format.domain() != EffectColorDomain::SceneLinearRgb
                        || !format.alpha().is_straight_compatible()
                    {
                        return Err(EffectGraphError::InvalidAuxiliaryFormat { node: *input });
                    }
                    declare(
                        *slot,
                        AuxiliaryRole::Layer,
                        AuxiliarySampling::FRAME_TRANSFORM_LINEAR_CLAMP,
                    )?;
                }
            }
            _ => {}
        }
    }

    for slot in slots.keys() {
        if !declarations.contains_key(slot) {
            return Err(EffectGraphError::EmptyAuxiliaryInput { slot: *slot });
        }
    }
    Ok(declarations)
}

/// Collect one required input spec per declared auxiliary slot.
pub fn collect_auxiliary_inputs(
    graph: &EffectRenderGraph,
) -> Result<Arc<[AuxiliaryInputSpec]>, EffectGraphError> {
    let declarations = auxiliary_slot_declarations(graph)?;
    let mut specs = Vec::new();
    for node in &graph.nodes {
        let EffectGraphNodeKind::ExternalInput { slot, format, alpha, domain, time_offset } =
            &node.kind
        else {
            continue;
        };
        let (role, sampling) = declarations[slot];
        specs.push(
            AuxiliaryInputSpec::new(*slot, *format, *alpha, *domain, role, sampling, true)
                .with_time_offset(*time_offset),
        );
    }
    Ok(specs.into())
}

/// Return the process-wide compiled identity effect graph.
///
/// Most timeline clips have no enabled effects or masks. Keeping the identity
/// graph as a static compiled graph avoids rebuilding the same source-only
/// graph for the common no-effect path. It is the only compiled effect graph
/// with process-wide residency; prepared programs and execution sessions own
/// every non-identity topology.
pub fn identity_compiled_effect_graph() -> Option<Arc<CompiledEffectGraph>> {
    static IDENTITY: OnceLock<Option<Arc<CompiledEffectGraph>>> = OnceLock::new();
    IDENTITY
        .get_or_init(|| compile_scheduled_effect_graph(&EffectRenderPlan::default()).map(Arc::new))
        .clone()
}

#[doc(hidden)]
/// Compile one linear reference plan without retaining it globally.
///
/// This constructor exists for cross-crate scalar/reference tests. Production
/// Preview and Export must obtain graphs from
/// [`crate::PreparedEffectProgram`].
pub fn compile_reference_effect_graph(plan: &EffectRenderPlan) -> Option<Arc<CompiledEffectGraph>> {
    compile_scheduled_effect_graph(plan).map(Arc::new)
}

#[doc(hidden)]
/// Compile one raw reference graph without retaining it globally.
///
/// This constructor exists for cross-crate graph/executor tests.
/// Production Preview and Export must obtain graphs from
/// [`crate::PreparedEffectProgram`].
pub fn compile_reference_render_graph(
    graph: EffectRenderGraph,
) -> Option<Arc<CompiledEffectGraph>> {
    compile_scheduled_render_graph(graph).map(Arc::new)
}

fn reachable_custom_processor_snapshots_are_complete(
    graph: &EffectRenderGraph,
    schedule: &EffectExecutionSchedule,
) -> bool {
    schedule.ordered_nodes.iter().all(|node_id| {
        graph.node(*node_id).is_some_and(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::Custom { processor, .. },
                ..
            }
            | EffectGraphNodeKind::CustomSource {
                op: EffectRenderOp::Custom { processor, .. },
                ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::Custom { processor, .. },
                ..
            } => processor.as_ref().is_some_and(|binding| {
                let source = matches!(node.kind, EffectGraphNodeKind::CustomSource { .. });
                if source {
                    binding.image_source_contract().is_some()
                } else {
                    binding.factory_contract_matches()
                        && binding.input_role() == crate::EffectFloatProcessorInputRole::SingleImage
                }
            }),
            _ => true,
        })
    })
}

/// Prepare the static schedule, ownership counts, and color-domain plan for one
/// graph shape.
pub fn prepare_effect_graph_topology(
    graph: &EffectRenderGraph,
) -> Option<PreparedEffectGraphTopology> {
    use std::hash::{Hash, Hasher};

    let shape = effect_graph_shape(graph)?;
    let schedule = schedule_effect_render_graph(graph)?;
    let node_use_counts = effect_graph_node_use_counts(graph);
    let domain_plan = compile_effect_domain_plan(graph, &schedule)?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    shape.hash(&mut hasher);
    Some(PreparedEffectGraphTopology {
        shape,
        structural_signature: hasher.finish(),
        schedule,
        node_use_counts,
        domain_plan,
    })
}

fn effect_graph_shape(graph: &EffectRenderGraph) -> Option<EffectGraphShape> {
    let output = graph.output?;
    if graph.nodes.iter().any(|node| {
        matches!(node.kind, EffectGraphNodeKind::MatteMix { amount, .. } if !(0.0..=1.0).contains(&amount))
    }) {
        return None;
    }
    let nodes = graph
        .nodes
        .iter()
        .map(|node| match &node.kind {
            EffectGraphNodeKind::Source => EffectGraphNodeShape::Source { id: node.id },
            EffectGraphNodeKind::CustomSource { domain_contract, .. } => {
                EffectGraphNodeShape::CustomSource {
                    id: node.id,
                    domain_contract: *domain_contract,
                }
            }
            EffectGraphNodeKind::UnaryEffect { input, .. } => {
                EffectGraphNodeShape::Unary { id: node.id, input: *input }
            }
            EffectGraphNodeKind::DomainEffect { input, domain_contract, .. } => {
                EffectGraphNodeShape::Domain {
                    id: node.id,
                    input: *input,
                    domain_contract: *domain_contract,
                }
            }
            EffectGraphNodeKind::Blend { base, overlay, .. } => {
                EffectGraphNodeShape::Blend { id: node.id, base: *base, overlay: *overlay }
            }
            EffectGraphNodeKind::Mask { input, mask, .. } => {
                EffectGraphNodeShape::Mask { id: node.id, input: *input, mask: *mask }
            }
            EffectGraphNodeKind::MaskSource { .. } => {
                EffectGraphNodeShape::MaskSource { id: node.id }
            }
            EffectGraphNodeKind::MaskCombine { left, right, .. } => {
                EffectGraphNodeShape::MaskCombine { id: node.id, left: *left, right: *right }
            }
            EffectGraphNodeKind::MatteMix { base, graded, matte, .. } => {
                EffectGraphNodeShape::MatteMix {
                    id: node.id,
                    base: *base,
                    graded: *graded,
                    matte: *matte,
                }
            }
            EffectGraphNodeKind::PreviewWindow { original, processed, .. } => {
                EffectGraphNodeShape::PreviewWindow {
                    id: node.id,
                    original: *original,
                    processed: *processed,
                }
            }
            EffectGraphNodeKind::GrainSampleBoxes { input, .. } => {
                EffectGraphNodeShape::GrainSampleBoxes { id: node.id, input: *input }
            }
            EffectGraphNodeKind::MultiInput { inputs, .. } => {
                EffectGraphNodeShape::MultiInput { id: node.id, inputs: inputs.clone() }
            }
            EffectGraphNodeKind::ExternalInput { .. } => {
                EffectGraphNodeShape::ExternalInput { id: node.id }
            }
            EffectGraphNodeKind::AuxiliaryEffect {
                input, auxiliary, output_matte: true, ..
            } => EffectGraphNodeShape::LayerMatte {
                id: node.id,
                input: *input,
                auxiliary: *auxiliary,
            },
            EffectGraphNodeKind::AuxiliaryEffect { input, auxiliary, .. } => {
                EffectGraphNodeShape::Auxiliary {
                    id: node.id,
                    input: *input,
                    auxiliary: *auxiliary,
                }
            }
            EffectGraphNodeKind::MultiSource { input, sources, .. } => {
                EffectGraphNodeShape::MultiSource {
                    id: node.id,
                    input: *input,
                    sources: Arc::clone(sources),
                }
            }
        })
        .collect();
    Some(EffectGraphShape { output, nodes })
}

pub(crate) fn schedule_effect_render_graph(
    graph: &EffectRenderGraph,
) -> Option<EffectExecutionSchedule> {
    if !effect_render_graph_is_well_formed(graph) {
        return None;
    }
    let output = graph.output?;
    let mut reachable = HashSet::new();
    collect_reachable_nodes(graph, output, &mut reachable)?;

    let mut indegree = HashMap::<EffectGraphNodeId, usize>::new();
    let mut outgoing = HashMap::<EffectGraphNodeId, Vec<EffectGraphNodeId>>::new();

    for node in graph.nodes.iter().filter(|node| reachable.contains(&node.id)) {
        indegree.entry(node.id).or_insert(0);
        for input in node.input_ids() {
            if !reachable.contains(&input) {
                continue;
            }
            *indegree.entry(node.id).or_insert(0) += 1;
            outgoing.entry(input).or_default().push(node.id);
        }
    }

    let mut ready = indegree
        .iter()
        .filter_map(|(id, degree)| (*degree == 0).then_some(*id))
        .collect::<VecDeque<_>>();
    let mut ordered_nodes = Vec::with_capacity(reachable.len());

    while let Some(node_id) = ready.pop_front() {
        ordered_nodes.push(node_id);
        if let Some(children) = outgoing.get(&node_id) {
            for child in children {
                let degree = indegree.get_mut(child)?;
                *degree = degree.saturating_sub(1);
                if *degree == 0 {
                    ready.push_back(*child);
                }
            }
        }
    }

    (ordered_nodes.len() == reachable.len()).then_some(EffectExecutionSchedule { ordered_nodes })
}

pub(crate) fn effect_graph_node_use_counts(
    graph: &EffectRenderGraph,
) -> HashMap<EffectGraphNodeId, usize> {
    let Some(output) = graph.output else {
        return HashMap::new();
    };
    let mut reachable = HashSet::new();
    if collect_reachable_nodes(graph, output, &mut reachable).is_none() {
        return HashMap::new();
    }

    let mut counts = HashMap::<EffectGraphNodeId, usize>::new();
    for node in graph.nodes.iter().filter(|node| reachable.contains(&node.id)) {
        counts.entry(node.id).or_insert(0);
        for input in node.input_ids() {
            if reachable.contains(&input) {
                *counts.entry(input).or_insert(0) += 1;
            }
        }
    }
    counts
}

fn compiled_effect_graph_cache_profile(
    graph: &EffectRenderGraph,
    profiles: &HashMap<EffectGraphNodeId, CompiledEffectNodeProfile>,
) -> Option<(EffectCachePolicy, u32, bool)> {
    let profile = profiles.get(&graph.output?)?;
    Some((
        profile.cache_policy,
        profile.estimated_cost,
        profile.output_cache_enabled,
    ))
}

fn constrain_cache_profiles_by_execution_envelope(
    profiles: &mut HashMap<EffectGraphNodeId, CompiledEffectNodeProfile>,
    execution_envelope: &EffectExecutionEnvelope,
) {
    match (
        execution_envelope.requires_continuity_session(),
        execution_envelope.aggregate().determinism,
    ) {
        (false, EffectDeterminism::Deterministic) => {}
        (false, EffectDeterminism::FrameSeeded) => {
            for profile in profiles.values_mut() {
                profile.cache_policy =
                    profile.cache_policy.combine(EffectCachePolicy::FrameDependent);
            }
        }
        (true, _) | (_, EffectDeterminism::Nondeterministic) => {
            for profile in profiles.values_mut() {
                profile.cache_policy = EffectCachePolicy::Uncacheable;
                profile.output_cache_enabled = false;
            }
        }
    }
}

pub(crate) fn compile_effect_node_profiles(
    graph: &EffectRenderGraph,
    schedule: &EffectExecutionSchedule,
) -> Option<HashMap<EffectGraphNodeId, CompiledEffectNodeProfile>> {
    use std::hash::{Hash, Hasher};

    let mut profiles = HashMap::<EffectGraphNodeId, CompiledEffectNodeProfile>::new();
    let use_counts = effect_graph_node_use_counts(graph);

    for node_id in &schedule.ordered_nodes {
        let node = graph.node(*node_id)?;
        let profile = match &node.kind {
            EffectGraphNodeKind::Source => {
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                0u8.hash(&mut hasher);
                node.id.hash(&mut hasher);
                CompiledEffectNodeProfile {
                    subtree_signature: hasher.finish(),
                    cache_policy: EffectCachePolicy::Deterministic,
                    estimated_cost: 0,
                    output_cache_enabled: false,
                }
            }
            EffectGraphNodeKind::CustomSource { op, domain_contract } => {
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                11u8.hash(&mut hasher);
                domain_contract.hash(&mut hasher);
                op.hash_signature(&mut hasher);
                CompiledEffectNodeProfile {
                    subtree_signature: hasher.finish(),
                    cache_policy: EffectCachePolicy::Uncacheable,
                    estimated_cost: op.estimated_cost(),
                    output_cache_enabled: false,
                }
            }
            EffectGraphNodeKind::UnaryEffect { input, op } => {
                let input_profile = profiles.get(input)?;
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                1u8.hash(&mut hasher);
                input_profile.subtree_signature.hash(&mut hasher);
                op.hash_signature(&mut hasher);
                let cache_policy = input_profile.cache_policy.combine(op.cache_policy());
                let estimated_cost = input_profile.estimated_cost + op.estimated_cost();
                let output_cache_enabled = cache_policy.permits_cross_call_reuse()
                    && (estimated_cost >= 5
                        || (estimated_cost >= 4
                            && (use_counts.get(&node.id).copied().unwrap_or(0) > 1
                                || graph.output == Some(node.id))));
                CompiledEffectNodeProfile {
                    subtree_signature: hasher.finish(),
                    cache_policy,
                    estimated_cost,
                    output_cache_enabled,
                }
            }
            EffectGraphNodeKind::DomainEffect { input, op, domain_contract } => {
                let input_profile = profiles.get(input)?;
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                8u8.hash(&mut hasher);
                input_profile.subtree_signature.hash(&mut hasher);
                domain_contract.hash(&mut hasher);
                op.hash_signature(&mut hasher);
                let cache_policy = input_profile.cache_policy.combine(op.cache_policy());
                let estimated_cost = input_profile.estimated_cost + op.estimated_cost();
                let output_cache_enabled = cache_policy.permits_cross_call_reuse()
                    && (estimated_cost >= 5
                        || (estimated_cost >= 4
                            && (use_counts.get(&node.id).copied().unwrap_or(0) > 1
                                || graph.output == Some(node.id))));
                CompiledEffectNodeProfile {
                    subtree_signature: hasher.finish(),
                    cache_policy,
                    estimated_cost,
                    output_cache_enabled,
                }
            }
            EffectGraphNodeKind::Blend { base, overlay, blend_mode, opacity } => {
                let base_profile = profiles.get(base)?;
                let overlay_profile = profiles.get(overlay)?;
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                2u8.hash(&mut hasher);
                base_profile.subtree_signature.hash(&mut hasher);
                overlay_profile.subtree_signature.hash(&mut hasher);
                blend_mode.hash(&mut hasher);
                opacity.to_bits().hash(&mut hasher);
                let blend_policy = if *blend_mode == mondrian_core::types::BlendMode::Dissolve {
                    EffectCachePolicy::FrameDependent
                } else {
                    EffectCachePolicy::Deterministic
                };
                let cache_policy = base_profile
                    .cache_policy
                    .combine(overlay_profile.cache_policy)
                    .combine(blend_policy);
                let estimated_cost =
                    base_profile.estimated_cost + overlay_profile.estimated_cost + 2;
                let output_cache_enabled = cache_policy.permits_cross_call_reuse()
                    && (estimated_cost >= 7
                        || (estimated_cost >= 6
                            && (use_counts.get(&node.id).copied().unwrap_or(0) > 1
                                || graph.output == Some(node.id))));
                CompiledEffectNodeProfile {
                    subtree_signature: hasher.finish(),
                    cache_policy,
                    estimated_cost,
                    output_cache_enabled,
                }
            }
            EffectGraphNodeKind::Mask { input, mask, invert, mask_op } => {
                let input_profile = profiles.get(input)?;
                let mask_profile = profiles.get(mask)?;
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                3u8.hash(&mut hasher);
                input_profile.subtree_signature.hash(&mut hasher);
                mask_profile.subtree_signature.hash(&mut hasher);
                invert.hash(&mut hasher);
                mask_op.hash(&mut hasher);
                let cache_policy = input_profile.cache_policy.combine(mask_profile.cache_policy);
                let estimated_cost = input_profile.estimated_cost + mask_profile.estimated_cost + 1;
                let output_cache_enabled = cache_policy.permits_cross_call_reuse()
                    && (estimated_cost >= 6
                        || (estimated_cost >= 5
                            && (use_counts.get(&node.id).copied().unwrap_or(0) > 1
                                || graph.output == Some(node.id))));
                CompiledEffectNodeProfile {
                    subtree_signature: hasher.finish(),
                    cache_policy,
                    estimated_cost,
                    output_cache_enabled,
                }
            }
            EffectGraphNodeKind::MaskSource { shape, feather, expansion, opacity, invert } => {
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                6u8.hash(&mut hasher);
                shape_variant_hash(shape, &mut hasher);
                feather.to_bits().hash(&mut hasher);
                expansion.to_bits().hash(&mut hasher);
                opacity.to_bits().hash(&mut hasher);
                invert.hash(&mut hasher);
                CompiledEffectNodeProfile {
                    subtree_signature: hasher.finish(),
                    cache_policy: EffectCachePolicy::Deterministic,
                    estimated_cost: 4,
                    output_cache_enabled: false,
                }
            }
            EffectGraphNodeKind::MaskCombine { left, right, mask_op } => {
                let left_profile = profiles.get(left)?;
                let right_profile = profiles.get(right)?;
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                9u8.hash(&mut hasher);
                left_profile.subtree_signature.hash(&mut hasher);
                right_profile.subtree_signature.hash(&mut hasher);
                mask_op.hash(&mut hasher);
                let cache_policy = left_profile.cache_policy.combine(right_profile.cache_policy);
                let estimated_cost = left_profile.estimated_cost + right_profile.estimated_cost + 1;
                CompiledEffectNodeProfile {
                    subtree_signature: hasher.finish(),
                    cache_policy,
                    estimated_cost,
                    output_cache_enabled: false,
                }
            }
            EffectGraphNodeKind::MatteMix { base, graded, matte, amount } => {
                let base_profile = profiles.get(base)?;
                let graded_profile = profiles.get(graded)?;
                let matte_profile = profiles.get(matte)?;
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                10u8.hash(&mut hasher);
                base_profile.subtree_signature.hash(&mut hasher);
                graded_profile.subtree_signature.hash(&mut hasher);
                matte_profile.subtree_signature.hash(&mut hasher);
                amount.to_bits().hash(&mut hasher);
                let cache_policy = base_profile
                    .cache_policy
                    .combine(graded_profile.cache_policy)
                    .combine(matte_profile.cache_policy);
                let estimated_cost = base_profile
                    .estimated_cost
                    .saturating_add(graded_profile.estimated_cost)
                    .saturating_add(matte_profile.estimated_cost)
                    .saturating_add(1);
                CompiledEffectNodeProfile {
                    subtree_signature: hasher.finish(),
                    cache_policy,
                    estimated_cost,
                    output_cache_enabled: false,
                }
            }
            EffectGraphNodeKind::PreviewWindow { original, processed, window } => {
                let original = profiles.get(original)?;
                let processed = profiles.get(processed)?;
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                17u8.hash(&mut hasher);
                original.subtree_signature.hash(&mut hasher);
                processed.subtree_signature.hash(&mut hasher);
                window.hash_controls(&mut hasher);
                CompiledEffectNodeProfile {
                    subtree_signature: hasher.finish(),
                    cache_policy: original.cache_policy.combine(processed.cache_policy),
                    estimated_cost: original
                        .estimated_cost
                        .saturating_add(processed.estimated_cost)
                        .saturating_add(1),
                    output_cache_enabled: false,
                }
            }
            EffectGraphNodeKind::GrainSampleBoxes { input, placement } => {
                let source = profiles.get(input)?;
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                18u8.hash(&mut hasher);
                source.subtree_signature.hash(&mut hasher);
                placement.hash_controls(&mut hasher);
                CompiledEffectNodeProfile {
                    subtree_signature: hasher.finish(),
                    cache_policy: source.cache_policy,
                    estimated_cost: source.estimated_cost.saturating_add(1),
                    output_cache_enabled: false,
                }
            }
            EffectGraphNodeKind::MultiInput { inputs, blend_mode, opacity } => {
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                7u8.hash(&mut hasher);
                let mut cache_policy = if *blend_mode == mondrian_core::types::BlendMode::Dissolve {
                    EffectCachePolicy::FrameDependent
                } else {
                    EffectCachePolicy::Deterministic
                };
                let mut input_cost = 0u32;
                for input in inputs {
                    let profile = profiles.get(input)?;
                    profile.subtree_signature.hash(&mut hasher);
                    input_cost = input_cost.saturating_add(profile.estimated_cost);
                    cache_policy = cache_policy.combine(profile.cache_policy);
                }
                blend_mode.hash(&mut hasher);
                opacity.to_bits().hash(&mut hasher);
                let estimated_cost = input_cost + inputs.len() as u32;
                CompiledEffectNodeProfile {
                    subtree_signature: hasher.finish(),
                    cache_policy,
                    estimated_cost,
                    output_cache_enabled: cache_policy.permits_cross_call_reuse()
                        && estimated_cost >= 8,
                }
            }
            EffectGraphNodeKind::ExternalInput { slot, format, alpha, domain, time_offset } => {
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                13u8.hash(&mut hasher);
                slot.hash(&mut hasher);
                working_precision_identity_code(format.precision()).hash(&mut hasher);
                format.domain().hash(&mut hasher);
                format.alpha().identity_code().hash(&mut hasher);
                alpha.identity_code().hash(&mut hasher);
                domain.hash(&mut hasher);
                time_offset.numerator().hash(&mut hasher);
                time_offset.denominator().hash(&mut hasher);
                CompiledEffectNodeProfile {
                    subtree_signature: hasher.finish(),
                    cache_policy: EffectCachePolicy::Deterministic,
                    estimated_cost: 0,
                    output_cache_enabled: false,
                }
            }
            EffectGraphNodeKind::AuxiliaryEffect {
                input,
                auxiliary,
                op,
                role,
                sampling,
                output_matte,
            } => {
                let input_profile = profiles.get(input)?;
                let auxiliary_profile = profiles.get(auxiliary)?;
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                (if *output_matte { 16u8 } else { 14u8 }).hash(&mut hasher);
                input_profile.subtree_signature.hash(&mut hasher);
                auxiliary_profile.subtree_signature.hash(&mut hasher);
                op.hash_signature(&mut hasher);
                role.identity_code().hash(&mut hasher);
                let (mapping, filter, out_of_bounds) = sampling.identity_codes();
                mapping.hash(&mut hasher);
                filter.hash(&mut hasher);
                out_of_bounds.hash(&mut hasher);
                let cache_policy = input_profile
                    .cache_policy
                    .combine(auxiliary_profile.cache_policy)
                    .combine(op.cache_policy());
                let estimated_cost = input_profile
                    .estimated_cost
                    .saturating_add(auxiliary_profile.estimated_cost)
                    .saturating_add(op.estimated_cost())
                    .saturating_add(2);
                let output_cache_enabled = cache_policy.permits_cross_call_reuse()
                    && (estimated_cost >= 7
                        || (estimated_cost >= 6
                            && (use_counts.get(&node.id).copied().unwrap_or(0) > 1
                                || graph.output == Some(node.id))));
                CompiledEffectNodeProfile {
                    subtree_signature: hasher.finish(),
                    cache_policy,
                    estimated_cost,
                    output_cache_enabled,
                }
            }
            EffectGraphNodeKind::MultiSource { input, sources, effect } => {
                let op = effect.render_op();
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                15u8.hash(&mut hasher);
                op.hash_signature(&mut hasher);
                let primary = profiles.get(input)?;
                primary.subtree_signature.hash(&mut hasher);
                let mut cache_policy = primary.cache_policy;
                let mut estimated_cost = primary.estimated_cost.saturating_add(op.estimated_cost());
                for source in sources.iter() {
                    let profile = source.and_then(|id| profiles.get(&id));
                    profile.map(|value| value.subtree_signature).hash(&mut hasher);
                    if let Some(profile) = profile {
                        cache_policy = cache_policy.combine(profile.cache_policy);
                        estimated_cost = estimated_cost.saturating_add(profile.estimated_cost);
                    }
                }
                CompiledEffectNodeProfile {
                    subtree_signature: hasher.finish(),
                    cache_policy,
                    estimated_cost,
                    output_cache_enabled: cache_policy.permits_cross_call_reuse(),
                }
            }
        };
        profiles.insert(node.id, profile);
    }

    Some(profiles)
}

fn effect_render_graph_is_well_formed(graph: &EffectRenderGraph) -> bool {
    let mut node_ids = HashSet::with_capacity(graph.nodes.len());
    graph.nodes.iter().all(|node| {
        node_ids.insert(node.id)
            && !matches!(&node.kind, EffectGraphNodeKind::MultiInput { inputs, .. } if inputs.is_empty())
    })
}

fn collect_reachable_nodes(
    graph: &EffectRenderGraph,
    node_id: EffectGraphNodeId,
    visited: &mut HashSet<EffectGraphNodeId>,
) -> Option<()> {
    if !visited.insert(node_id) {
        return Some(());
    }
    let node = graph.node(node_id)?;
    for input in node.input_ids() {
        collect_reachable_nodes(graph, input, visited)?;
    }
    Some(())
}

fn hash_render_op(op: &EffectRenderOp, state: &mut impl std::hash::Hasher) {
    op.hash_signature(state);
}

pub(crate) fn shape_variant_hash(
    shape: &crate::mask::MaskShape,
    state: &mut impl std::hash::Hasher,
) {
    match shape {
        crate::mask::MaskShape::Rectangle { x, y, width, height, corner_radius } => {
            state.write_u8(0);
            state.write_u32(x.to_bits());
            state.write_u32(y.to_bits());
            state.write_u32(width.to_bits());
            state.write_u32(height.to_bits());
            state.write_u32(corner_radius.to_bits());
        }
        crate::mask::MaskShape::Ellipse { center, radii } => {
            state.write_u8(1);
            state.write_u32(center.x.to_bits());
            state.write_u32(center.y.to_bits());
            state.write_u32(radii.x.to_bits());
            state.write_u32(radii.y.to_bits());
        }
        crate::mask::MaskShape::Path { points, closed } => {
            state.write_u8(2);
            state.write_usize(points.len());
            for point in points {
                state.write_u32(point.position.x.to_bits());
                state.write_u32(point.position.y.to_bits());
                state.write_u32(point.control_in.x.to_bits());
                state.write_u32(point.control_in.y.to_bits());
                state.write_u32(point.control_out.x.to_bits());
                state.write_u32(point.control_out.y.to_bits());
            }
            state.write_u8(if *closed { 1 } else { 0 });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EffectProcessingBackend, EffectTemporalSpan, EffectWorkingPrecision};

    fn second_input_builder(
        slot: u32,
        role: AuxiliaryRole,
        sampling: AuxiliarySampling,
        offset: TimelineTime,
    ) -> (EffectGraphBuilderState, EffectGraphBuilderCheckpoint) {
        let mut builder = EffectGraphBuilderState::new();
        let checkpoint = builder.checkpoint();
        let format = crate::EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightCoverage,
        );
        let auxiliary = builder.append_external_input_with(
            slot,
            format,
            mondrian_core::ColorFrameAlphaFormats::only(format.alpha()),
            EffectColorDomainContract::SCENE_LINEAR,
            offset,
        );
        let output = builder.add_auxiliary_effect(
            builder.source(),
            auxiliary,
            EffectRenderOp::Fill {
                grade: crate::FillGrade::new(0.0, 0.0, false, [1.0, 0.0, 0.0], 1.0).unwrap(),
            },
            role,
            sampling,
        );
        builder.set_current_output(output);
        (builder, checkpoint)
    }

    fn second_input_contract() -> EffectExecutionContract {
        EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            roi_propagation: EffectRoiPropagation::FullFrame,
            topology: EffectGraphTopology::GeneralDag,
            ..EffectExecutionContract::IDENTITY
        }
    }

    #[test]
    fn multi_source_video_collage_keeps_existing_identity_bytes() {
        use std::hash::{Hash, Hasher};

        let grade = crate::VideoCollageGrade::new(2, 1, 4., 5., 1., [0.5; 4]).unwrap();
        let mut builder = EffectGraphBuilderState::new();
        let primary = builder.source();
        let sources: Arc<[Option<EffectGraphNodeId>]> = Arc::from([None, None]);
        let output = builder.append_video_collage(grade, Arc::clone(&sources));
        let graph = builder.finish();
        assert_eq!(graph.nodes.len(), 2);
        let mut legacy = EffectGraphIdentityWriter::default();
        legacy.write(b"mondrian.effect-graph-identity.v1");
        Some(output).hash(&mut legacy);
        2usize.hash(&mut legacy);
        primary.hash(&mut legacy);
        0u8.hash(&mut legacy);
        output.hash(&mut legacy);
        15u8.hash(&mut legacy);
        primary.hash(&mut legacy);
        sources.hash(&mut legacy);
        EffectRenderOp::VideoCollage { grade }.hash_signature(&mut legacy);
        assert_eq!(graph.semantic_identity().canonical, legacy.finish_bytes());

        let mut native = EffectGraphBuilderState::new();
        native.append_multi_source(crate::MultiSourceEffect::VideoCollage(grade), sources);
        let native = native.finish();
        assert_eq!(native.semantic_identity(), graph.semantic_identity());
        assert_eq!(
            prepare_effect_graph_topology(&graph).unwrap().structural_signature(),
            prepare_effect_graph_topology(&native).unwrap().structural_signature()
        );
    }

    #[test]
    fn multi_source_video_collage_rejects_bad_arity_and_non_external_ports() {
        let grade = crate::VideoCollageGrade::new(2, 1, 0., 0., 0., [0.; 4]).unwrap();
        for wrong_count in [true, false] {
            let mut builder = EffectGraphBuilderState::new();
            let ports = if wrong_count {
                vec![None]
            } else {
                vec![None, Some(builder.source())]
            };
            let node = builder.append_video_collage(grade, ports);
            let graph = builder.finish();
            assert_eq!(
                validate_auxiliary_graph(&graph),
                Err(EffectGraphError::InvalidVideoCollageSources { node })
            );
            assert!(compile_reference_render_graph(graph).is_none());
        }
    }

    #[test]
    fn multi_source_video_collage_preserves_holes_and_aliases_in_gpu_slot_order() {
        let grade = crate::VideoCollageGrade::new(4, 1, 0., 0., 0., [0.; 4]).unwrap();
        let mut builder = EffectGraphBuilderState::new();
        let format = crate::EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightCoverage,
        );
        let a = builder.append_external_input(4, format, EffectColorDomainContract::SCENE_LINEAR);
        let b = builder.append_external_input(2, format, EffectColorDomainContract::SCENE_LINEAR);
        builder.append_video_collage(grade, [Some(a), None, Some(b), Some(a)]);
        let mut graph = builder.finish();
        let compiled = compile_reference_render_graph(graph.clone()).unwrap();
        assert_eq!(compiled.auxiliary_inputs().len(), 2);
        let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&compiled).unwrap();
        let [crate::EffectGpuStage::Spatial { pass, .. }] = pipeline.stages() else {
            panic!("expected one spatial multi-source pass");
        };
        assert_eq!(
            pass.multi_source_slots().unwrap(),
            [Some(4), None, Some(2), Some(4)]
        );
        assert_eq!(pass.external_slots().collect::<Vec<_>>(), [4, 2, 4]);
        let EffectGraphNodeKind::MultiSource { sources, .. } =
            &mut graph.nodes.last_mut().unwrap().kind
        else {
            panic!("expected ordered external ports");
        };
        Arc::make_mut(sources).swap(0, 2);
        assert_ne!(graph.semantic_identity(), *compiled.identity());
    }

    #[test]
    fn second_input_graph_identity_is_stable() {
        let compile = |slot, sampling| {
            let (builder, _) =
                second_input_builder(slot, AuxiliaryRole::Map, sampling, TimelineTime::ZERO);
            compile_reference_render_graph(builder.finish()).expect("second-input graph")
        };
        let sampling = AuxiliaryRole::Map.default_sampling();
        let first = compile(0, sampling);
        assert_eq!(first.identity(), compile(0, sampling).identity());
        assert_ne!(first.identity(), compile(1, sampling).identity());
        let changed = AuxiliarySampling { filter: AuxiliaryFilter::Linear, ..sampling };
        assert_ne!(first.identity(), compile(0, changed).identity());
        assert_eq!(first.auxiliary_inputs().len(), 1);
    }

    #[test]
    fn an_auxiliary_effect_declared_pixel_local_fails_roi_coverage() {
        let (builder, checkpoint) = second_input_builder(
            0,
            AuxiliaryRole::Map,
            AuxiliaryRole::Map.default_sampling(),
            TimelineTime::ZERO,
        );
        let declared = EffectExecutionContract {
            roi_propagation: EffectRoiPropagation::PixelLocal,
            ..second_input_contract()
        };
        assert!(matches!(
            builder.validate_execution_contract_since(checkpoint, declared),
            Err(EffectExecutionContractViolation::RoiTooOptimistic { .. })
        ));
    }

    #[test]
    fn a_gpu_declared_auxiliary_effect_without_a_gpu_kernel_is_rejected() {
        {
            let precision = EffectWorkingPrecision::Float16;
            let format = crate::EffectValueFormat::new(
                precision,
                EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            );
            assert_eq!(
                external_input_execution_modes(format),
                EffectExecutionModes::NONE
            );
        }
        let (builder, checkpoint) = second_input_builder(
            0,
            AuxiliaryRole::Map,
            AuxiliaryRole::Map.default_sampling(),
            TimelineTime::ZERO,
        );
        let declared = EffectExecutionContract {
            execution_modes: EffectExecutionModes::GPU_F32,
            ..second_input_contract()
        };
        assert!(matches!(
            builder.validate_execution_contract_since(checkpoint, declared),
            Err(EffectExecutionContractViolation::ExecutionModesTooOptimistic { .. })
        ));
    }

    #[test]
    fn a_offset_second_input_outside_the_declared_temporal_extent_is_rejected() {
        for numerator in [-1, 1] {
            let (builder, checkpoint) = second_input_builder(
                0,
                AuxiliaryRole::Matte,
                AuxiliaryRole::Matte.default_sampling(),
                TimelineTime::new(numerator, 2).unwrap(),
            );
            assert!(matches!(
                builder.validate_execution_contract_since(checkpoint, second_input_contract()),
                Err(EffectExecutionContractViolation::TemporalExtentTooOptimistic { .. })
            ));
        }
    }

    #[test]
    fn an_empty_auxiliary_slot_is_refused_at_compile_time() {
        let (builder, _) = second_input_builder(
            UNBOUND_AUXILIARY_SLOT,
            AuxiliaryRole::Matte,
            AuxiliaryRole::Matte.default_sampling(),
            TimelineTime::ZERO,
        );
        let graph = builder.finish();
        assert!(matches!(
            validate_auxiliary_graph(&graph),
            Err(EffectGraphError::MissingAuxiliaryInput { .. })
        ));
        assert!(compile_reference_render_graph(graph).is_none());
    }

    #[test]
    fn an_auxiliary_node_cannot_use_itself_as_auxiliary() {
        let (builder, _) = second_input_builder(
            0,
            AuxiliaryRole::Matte,
            AuxiliaryRole::Matte.default_sampling(),
            TimelineTime::ZERO,
        );
        let mut graph = builder.finish();
        let node = graph.nodes.last_mut().unwrap();
        let EffectGraphNodeKind::AuxiliaryEffect { auxiliary, .. } = &mut node.kind else {
            panic!("auxiliary node")
        };
        *auxiliary = node.id;
        assert!(matches!(
            validate_auxiliary_graph(&graph),
            Err(EffectGraphError::SelfAuxiliaryInput { .. })
        ));
        assert!(compile_reference_render_graph(graph).is_none());
    }

    #[test]
    fn signed_temporal_sample_offsets_derive_exact_directional_extents() {
        let past = TimelineTime::new(-1, 2).expect("past offset");
        let past_duration = TimelineTime::new(1, 2).expect("past duration");
        let future = TimelineTime::new(3, 4).expect("future offset");

        assert_eq!(
            temporal_input_extent_for_sample_offset(past),
            EffectTemporalInputExtent {
                past: EffectTemporalSpan::Finite(past_duration),
                future: EffectTemporalSpan::None,
            }
        );
        assert_eq!(
            temporal_input_extent_for_sample_offset(TimelineTime::ZERO),
            EffectTemporalInputExtent::CURRENT_FRAME
        );
        assert_eq!(
            temporal_input_extent_for_sample_offset(future),
            EffectTemporalInputExtent {
                past: EffectTemporalSpan::None,
                future: EffectTemporalSpan::Finite(future),
            }
        );
    }

    #[test]
    fn compiled_graph_identity_distinguishes_parameters_and_topology() {
        let processor = crate::CustomEffectProcessorBinding::new(Arc::new(
            |_buffer, _width, _height, _params, _frame_seed| Ok(()),
        ));
        let custom_plan = |gain: f64| EffectRenderPlan {
            ops: vec![EffectRenderOp::Custom {
                key: "test.dynamic-params".to_owned(),
                params: serde_json::json!({ "gain": gain }),
                cache_key: Some("stable-implementation".to_owned()),
                cache_policy: EffectCachePolicy::Deterministic,
                processor: Some(processor.clone()),
            }],
        };
        let first = Arc::new(
            compile_scheduled_effect_graph(&custom_plan(0.25))
                .expect("compile first dynamic parameter graph"),
        );
        let second = Arc::new(
            compile_scheduled_effect_graph(&custom_plan(0.75))
                .expect("compile second dynamic parameter graph"),
        );
        let different_topology = Arc::new(
            compile_scheduled_effect_graph(&EffectRenderPlan {
                ops: vec![
                    EffectRenderOp::GaussianBlur { radius: 2.0 },
                    EffectRenderOp::Custom {
                        key: "test.dynamic-params".to_owned(),
                        params: serde_json::json!({ "gain": 0.25 }),
                        cache_key: Some("stable-implementation".to_owned()),
                        cache_policy: EffectCachePolicy::Deterministic,
                        processor: Some(processor),
                    },
                ],
            })
            .expect("compile different topology"),
        );

        assert_ne!(first.identity(), second.identity());
        assert_ne!(first.identity(), different_topology.identity());
        assert_ne!(second.identity(), different_topology.identity());
        assert_ne!(first.semantic_fingerprint(), second.semantic_fingerprint());
        assert_ne!(
            first.semantic_fingerprint(),
            different_topology.semantic_fingerprint()
        );
    }

    #[test]
    fn project_geometry_participates_in_complete_and_subtree_graph_identity() {
        let processor = crate::CustomEffectProcessorBinding::new(Arc::new(
            |_buffer, _width, _height, _params, _seed| Ok(()),
        ));
        let occurrence = mondrian_core::EffectId::new();
        let graph = |width| {
            let geometry = crate::EffectProjectGeometry::new(
                width,
                7,
                mondrian_core::SampleAspectRatio::new(2, 1).unwrap(),
            )
            .unwrap();
            compile_scheduled_effect_graph(&EffectRenderPlan {
                ops: vec![EffectRenderOp::Custom {
                    key: "test.project-geometry".to_owned(),
                    params: serde_json::json!({}),
                    cache_key: Some("same-provider".to_owned()),
                    cache_policy: EffectCachePolicy::Deterministic,
                    processor: Some(processor.with_runtime_owner(
                        "test.project-geometry",
                        occurrence,
                        1,
                        None,
                        Some(geometry),
                    )),
                }],
            })
            .expect("bound graph")
        };
        let first = graph(10);
        let unchanged = graph(10);
        let changed = graph(11);
        assert_eq!(first.identity(), unchanged.identity());
        assert_ne!(first.identity(), changed.identity());
        assert_ne!(first.semantic_fingerprint(), changed.semantic_fingerprint());
        let output = first.graph().output.expect("output");
        assert_ne!(
            first.node_profiles()[&output].subtree_signature,
            changed.node_profiles()[&output].subtree_signature
        );
    }

    #[test]
    fn reachable_unbound_custom_processor_is_rejected() {
        let key = "test.custom.unbound";
        let unbound_op = EffectRenderOp::Custom {
            key: key.to_owned(),
            params: serde_json::json!({}),
            cache_key: None,
            cache_policy: EffectCachePolicy::Deterministic,
            processor: None,
        };
        let rejected =
            compile_reference_effect_graph(&EffectRenderPlan { ops: vec![unbound_op.clone()] });
        assert!(
            rejected.is_none(),
            "a reachable Custom node without an implementation must fail compilation"
        );

        let mut old_unbound_buffer = vec![255, 255, 255, 255];
        let execution_error =
            crate::adjustment::apply_render_op(&mut old_unbound_buffer, 1, 1, &unbound_op, 0)
                .expect_err(
                    "an already emitted unbound operation must not perform a late registry lookup",
                );
        assert!(matches!(
            execution_error,
            crate::EffectExecutionError::CustomProcessorUnavailable { ref key }
                if key == "test.custom.unbound"
        ));
        assert!(
            compile_reference_effect_graph(&EffectRenderPlan { ops: vec![unbound_op] }).is_none(),
            "raw Custom operations cannot acquire an implementation from ambient process state"
        );
    }

    #[test]
    fn only_identity_compilation_has_process_wide_residency() {
        let plan = EffectRenderPlan {
            ops: vec![EffectRenderOp::GaussianBlur { radius: 2.0 }],
        };
        let first_reference =
            compile_reference_effect_graph(&plan).expect("compile first reference graph");
        let second_reference =
            compile_reference_effect_graph(&plan).expect("compile second reference graph");
        assert_eq!(first_reference.identity(), second_reference.identity());
        assert!(
            !Arc::ptr_eq(&first_reference, &second_reference),
            "generic reference compilation must not retain process-wide graph residency"
        );

        let first_identity = identity_compiled_effect_graph().expect("compile identity graph");
        let second_identity = identity_compiled_effect_graph().expect("reuse identity graph");
        assert!(Arc::ptr_eq(&first_identity, &second_identity));
    }

    #[test]
    fn mask_path_coordinates_are_part_of_complete_graph_identity() {
        let graph = |x: f32| EffectRenderGraph {
            nodes: vec![EffectGraphNode {
                id: EffectGraphNodeId(0),
                kind: EffectGraphNodeKind::MaskSource {
                    shape: crate::mask::MaskShape::Path {
                        points: vec![mondrian_core::mask_data::BezierPoint {
                            position: glam::Vec2::new(x, 0.25),
                            control_in: glam::Vec2::new(-0.1, 0.0),
                            control_out: glam::Vec2::new(0.1, 0.0),
                        }],
                        closed: true,
                    },
                    feather: 0.0,
                    expansion: 0.0,
                    opacity: 1.0,
                    invert: false,
                },
            }],
            output: Some(EffectGraphNodeId(0)),
        };

        assert_ne!(
            graph(0.25).semantic_identity(),
            graph(0.75).semantic_identity()
        );
    }

    #[test]
    fn display_encoded_effect_plans_explicit_round_trip_to_scene_linear() {
        let display_domain =
            EffectColorDomain::DisplayEncodedRgb { color_space: mondrian_core::ColorSpace::Rec709 };
        let plan = EffectRenderPlan {
            ops: vec![EffectRenderOp::ColorAdjust {
                exposure: 0.25,
                contrast: 1.0,
                saturation: 1.0,
                working_color_space: mondrian_core::WorkingColorSpace::LinearRec709,
            }],
        };

        let compiled = compile_reference_effect_graph_in_domain(
            &plan,
            EffectColorDomainContract::preserving(display_domain),
        )
        .expect("valid effect graph");

        assert_eq!(compiled.domain_plan.transitions.len(), 2);
        assert_eq!(
            compiled.domain_plan.transitions[0],
            EffectDomainTransition {
                consumer: Some(EffectGraphNodeId(1)),
                input: EffectGraphNodeId(0),
                from: EffectColorDomain::SceneLinearRgb,
                to: display_domain,
            }
        );
        assert_eq!(
            compiled.domain_plan.transitions[1],
            EffectDomainTransition {
                consumer: None,
                input: EffectGraphNodeId(1),
                from: display_domain,
                to: EffectColorDomain::SceneLinearRgb,
            }
        );
        assert!(compiled.domain_plan.blockers.is_empty());
    }

    #[test]
    fn compile_effect_render_graph_builds_linear_chain_from_plan() {
        let plan = EffectRenderPlan {
            ops: vec![
                EffectRenderOp::GaussianBlur { radius: 3.0 },
                EffectRenderOp::Sharpen { amount: 0.5 },
            ],
        };

        let graph = compile_effect_render_graph(&plan);
        assert_eq!(graph.nodes.len(), 3);
        assert_eq!(graph.output, Some(EffectGraphNodeId(2)));
        assert!(matches!(
            graph.node(EffectGraphNodeId(0)).map(|node| &node.kind),
            Some(EffectGraphNodeKind::Source)
        ));
        assert!(matches!(
            graph.node(EffectGraphNodeId(1)).map(|node| &node.kind),
            Some(EffectGraphNodeKind::UnaryEffect { input: EffectGraphNodeId(0), .. })
        ));
        assert!(matches!(
            graph.node(EffectGraphNodeId(2)).map(|node| &node.kind),
            Some(EffectGraphNodeKind::UnaryEffect { input: EffectGraphNodeId(1), .. })
        ));
    }

    #[test]
    fn scheduler_orders_dependencies_before_consumers() {
        let graph = compile_effect_render_graph(&EffectRenderPlan {
            ops: vec![
                EffectRenderOp::ColorAdjust {
                    exposure: 0.5,
                    contrast: 1.0,
                    saturation: 1.0,
                    working_color_space: mondrian_core::WorkingColorSpace::LinearRec709,
                },
                EffectRenderOp::Grain { amount: 0.2 },
            ],
        });

        let schedule = schedule_effect_render_graph(&graph).expect("schedule graph");
        assert_eq!(
            schedule.ordered_nodes,
            vec![
                EffectGraphNodeId(0),
                EffectGraphNodeId(1),
                EffectGraphNodeId(2)
            ]
        );
    }

    #[test]
    fn scheduler_orders_binary_dependencies_before_blend_node() {
        let graph = EffectRenderGraph {
            nodes: vec![
                EffectGraphNode {
                    id: EffectGraphNodeId(0),
                    kind: EffectGraphNodeKind::Source,
                },
                EffectGraphNode {
                    id: EffectGraphNodeId(1),
                    kind: EffectGraphNodeKind::UnaryEffect {
                        input: EffectGraphNodeId(0),
                        op: EffectRenderOp::GaussianBlur { radius: 2.0 },
                    },
                },
                EffectGraphNode {
                    id: EffectGraphNodeId(2),
                    kind: EffectGraphNodeKind::UnaryEffect {
                        input: EffectGraphNodeId(0),
                        op: EffectRenderOp::Sharpen { amount: 0.5 },
                    },
                },
                EffectGraphNode {
                    id: EffectGraphNodeId(3),
                    kind: EffectGraphNodeKind::Blend {
                        base: EffectGraphNodeId(1),
                        overlay: EffectGraphNodeId(2),
                        blend_mode: BlendMode::Overlay,
                        opacity: 0.5,
                    },
                },
            ],
            output: Some(EffectGraphNodeId(3)),
        };

        let schedule = schedule_effect_render_graph(&graph).expect("schedule graph");
        let pos = |id| {
            schedule
                .ordered_nodes
                .iter()
                .position(|node_id| *node_id == id)
                .expect("node should exist in schedule")
        };

        assert!(pos(EffectGraphNodeId(0)) < pos(EffectGraphNodeId(1)));
        assert!(pos(EffectGraphNodeId(0)) < pos(EffectGraphNodeId(2)));
        assert!(pos(EffectGraphNodeId(1)) < pos(EffectGraphNodeId(3)));
        assert!(pos(EffectGraphNodeId(2)) < pos(EffectGraphNodeId(3)));
    }

    #[test]
    fn scheduler_rejects_cycles() {
        let graph = EffectRenderGraph {
            nodes: vec![
                EffectGraphNode {
                    id: EffectGraphNodeId(0),
                    kind: EffectGraphNodeKind::UnaryEffect {
                        input: EffectGraphNodeId(1),
                        op: EffectRenderOp::GaussianBlur { radius: 2.0 },
                    },
                },
                EffectGraphNode {
                    id: EffectGraphNodeId(1),
                    kind: EffectGraphNodeKind::UnaryEffect {
                        input: EffectGraphNodeId(0),
                        op: EffectRenderOp::Sharpen { amount: 1.0 },
                    },
                },
            ],
            output: Some(EffectGraphNodeId(1)),
        };

        assert!(schedule_effect_render_graph(&graph).is_none());
    }

    #[test]
    fn scheduler_rejects_duplicate_node_ids_and_empty_multi_input() {
        let duplicate_ids = EffectRenderGraph {
            nodes: vec![
                EffectGraphNode {
                    id: EffectGraphNodeId(0),
                    kind: EffectGraphNodeKind::Source,
                },
                EffectGraphNode {
                    id: EffectGraphNodeId(0),
                    kind: EffectGraphNodeKind::Source,
                },
            ],
            output: Some(EffectGraphNodeId(0)),
        };
        let empty_multi_input = EffectRenderGraph {
            nodes: vec![EffectGraphNode {
                id: EffectGraphNodeId(0),
                kind: EffectGraphNodeKind::MultiInput {
                    inputs: Vec::new(),
                    blend_mode: BlendMode::Normal,
                    opacity: 1.0,
                },
            }],
            output: Some(EffectGraphNodeId(0)),
        };

        assert!(schedule_effect_render_graph(&duplicate_ids).is_none());
        assert!(schedule_effect_render_graph(&empty_multi_input).is_none());
        assert!(compile_reference_render_graph(duplicate_ids).is_none());
        assert!(compile_reference_render_graph(empty_multi_input).is_none());
    }

    #[test]
    fn compiled_graph_tracks_branching_use_counts() {
        let graph = EffectRenderGraph {
            nodes: vec![
                EffectGraphNode {
                    id: EffectGraphNodeId(0),
                    kind: EffectGraphNodeKind::Source,
                },
                EffectGraphNode {
                    id: EffectGraphNodeId(1),
                    kind: EffectGraphNodeKind::UnaryEffect {
                        input: EffectGraphNodeId(0),
                        op: EffectRenderOp::GaussianBlur { radius: 2.0 },
                    },
                },
                EffectGraphNode {
                    id: EffectGraphNodeId(2),
                    kind: EffectGraphNodeKind::UnaryEffect {
                        input: EffectGraphNodeId(0),
                        op: EffectRenderOp::Sharpen { amount: 0.5 },
                    },
                },
                EffectGraphNode {
                    id: EffectGraphNodeId(3),
                    kind: EffectGraphNodeKind::Blend {
                        base: EffectGraphNodeId(1),
                        overlay: EffectGraphNodeId(2),
                        blend_mode: BlendMode::Overlay,
                        opacity: 0.5,
                    },
                },
            ],
            output: Some(EffectGraphNodeId(3)),
        };

        let compiled = compile_reference_render_graph(graph).expect("compile scheduled graph");
        assert_eq!(
            compiled.node_use_counts.get(&EffectGraphNodeId(0)),
            Some(&2)
        );
        assert_eq!(
            compiled.node_use_counts.get(&EffectGraphNodeId(1)),
            Some(&1)
        );
        assert_eq!(
            compiled.node_use_counts.get(&EffectGraphNodeId(2)),
            Some(&1)
        );
        assert_eq!(
            compiled.node_use_counts.get(&EffectGraphNodeId(3)),
            Some(&0)
        );
    }

    #[test]
    fn fixed_grain_sample_graph_identity_includes_the_bound_source_revision() {
        use crate::grain_calibration::{
            GrainCalibrationObservation, GrainCalibrationRequest, GrainCalibrationSettings,
            GrainSamplePicture,
        };
        use mondrian_core::{ImageSampling, MediaFileFingerprint, SourceSampleTarget};

        let mut builder = EffectGraphBuilderState::new();
        let request = GrainCalibrationRequest::new(4, GrainCalibrationSettings::DEFAULT).unwrap();
        let output = builder.add_fixed_grain_sample_display(request, [1.0; 4]).unwrap();
        builder.set_current_output(output);
        let graph = compile_reference_render_graph(builder.finish()).unwrap();
        assert_eq!(
            graph.grain_calibration_requests().collect::<Vec<_>>(),
            [request]
        );
        let picture = GrainSamplePicture {
            target: SourceSampleTarget::covering(TimelineTime::new(4, 25).unwrap()),
            fingerprint: MediaFileFingerprint { len: Some(1234), ..Default::default() },
            video_stream_index: 0,
            extent: crate::EffectFrameExtent::new(64, 48),
            sampling: ImageSampling::UNIT_SQUARE,
        };
        let bind = |picture| {
            graph
                .bind_grain_calibration_from_media(
                    |key| {
                        assert_eq!(key, request);
                        Ok(Some(GrainCalibrationObservation { picture, profile: None }))
                    },
                    |_| Ok(true),
                )
                .unwrap()
        };
        let bound = bind(picture);
        assert_eq!(bound.grain_calibration_requests().count(), 0);
        assert_ne!(bound.semantic_fingerprint(), graph.semantic_fingerprint());
        assert_eq!(
            bound.semantic_fingerprint(),
            bind(picture).semantic_fingerprint()
        );
        let replaced = GrainSamplePicture {
            fingerprint: MediaFileFingerprint { len: Some(5678), ..picture.fingerprint },
            ..picture
        };
        assert_ne!(
            bound.semantic_fingerprint(),
            bind(replaced).semantic_fingerprint()
        );
    }

    #[test]
    fn builder_helpers_create_branching_blend_graph() {
        let mut builder = EffectGraphBuilderState::new();
        builder.blend_current_with(BlendMode::Screen, 0.35, |graph, source| {
            graph.add_unary_from(source, EffectRenderOp::GaussianBlur { radius: 6.0 })
        });
        let graph = builder.finish();

        assert_eq!(graph.output, Some(EffectGraphNodeId(2)));
        assert!(matches!(
            graph.node(EffectGraphNodeId(1)).map(|node| &node.kind),
            Some(EffectGraphNodeKind::UnaryEffect { input: EffectGraphNodeId(0), .. })
        ));
        assert!(matches!(
            graph.node(EffectGraphNodeId(2)).map(|node| &node.kind),
            Some(EffectGraphNodeKind::Blend {
                base: EffectGraphNodeId(0),
                overlay: EffectGraphNodeId(1),
                blend_mode: BlendMode::Screen,
                ..
            })
        ));
    }

    #[test]
    fn compiled_graph_marks_frame_dependent_cache_policy() {
        let compiled = compile_scheduled_effect_graph(&EffectRenderPlan {
            ops: vec![
                EffectRenderOp::GaussianBlur { radius: 2.0 },
                EffectRenderOp::Grain { amount: 0.5 },
            ],
        })
        .expect("compile scheduled graph");

        assert_eq!(
            compiled.output_cache_policy,
            EffectCachePolicy::FrameDependent
        );
        assert!(compiled.output_cache_enabled);
        assert!(compiled.estimated_cost >= 6);
    }

    #[test]
    fn multi_input_profile_hashes_compositing_contract_and_propagates_dissolve_policy() {
        let graph = |blend_mode, opacity| EffectRenderGraph {
            nodes: vec![
                EffectGraphNode {
                    id: EffectGraphNodeId(0),
                    kind: EffectGraphNodeKind::Source,
                },
                EffectGraphNode {
                    id: EffectGraphNodeId(1),
                    kind: EffectGraphNodeKind::MultiInput {
                        inputs: vec![EffectGraphNodeId(0), EffectGraphNodeId(0)],
                        blend_mode,
                        opacity,
                    },
                },
            ],
            output: Some(EffectGraphNodeId(1)),
        };
        let normal = compile_reference_render_graph(graph(BlendMode::Normal, 0.5))
            .expect("compile normal multi-input");
        let dissolve = compile_reference_render_graph(graph(BlendMode::Dissolve, 0.5))
            .expect("compile dissolve multi-input");
        let opaque = compile_reference_render_graph(graph(BlendMode::Normal, 1.0))
            .expect("compile opaque multi-input");

        assert_eq!(normal.output_cache_policy, EffectCachePolicy::Deterministic);
        assert_eq!(
            dissolve.output_cache_policy,
            EffectCachePolicy::FrameDependent
        );
        assert_ne!(
            normal.node_profiles[&EffectGraphNodeId(1)].subtree_signature,
            dissolve.node_profiles[&EffectGraphNodeId(1)].subtree_signature
        );
        assert_ne!(
            normal.node_profiles[&EffectGraphNodeId(1)].subtree_signature,
            opaque.node_profiles[&EffectGraphNodeId(1)].subtree_signature
        );
    }

    #[test]
    fn mask_source_node_has_no_dependencies() {
        let graph = EffectRenderGraph {
            nodes: vec![EffectGraphNode {
                id: EffectGraphNodeId(0),
                kind: EffectGraphNodeKind::MaskSource {
                    shape: crate::mask::MaskShape::Rectangle {
                        x: 0.0,
                        y: 0.0,
                        width: 1.0,
                        height: 1.0,
                        corner_radius: 0.0,
                    },
                    feather: 0.0,
                    expansion: 0.0,
                    opacity: 1.0,
                    invert: false,
                },
            }],
            output: Some(EffectGraphNodeId(0)),
        };

        let node = graph.node(EffectGraphNodeId(0)).unwrap();
        assert!(node.input_ids().is_empty());

        // Compile and verify profile.
        let compiled = compile_reference_render_graph(graph).expect("compile");
        let profile = compiled.node_profiles.get(&EffectGraphNodeId(0)).unwrap();
        assert_eq!(profile.cache_policy, EffectCachePolicy::Deterministic);
        assert!(!profile.output_cache_enabled);
    }

    #[test]
    fn mask_node_connected_to_mask_source_compiles() {
        let graph = EffectRenderGraph {
            nodes: vec![
                EffectGraphNode {
                    id: EffectGraphNodeId(0),
                    kind: EffectGraphNodeKind::Source,
                },
                EffectGraphNode {
                    id: EffectGraphNodeId(1),
                    kind: EffectGraphNodeKind::MaskSource {
                        shape: crate::mask::MaskShape::Ellipse {
                            center: glam::Vec2::new(0.5, 0.5),
                            radii: glam::Vec2::new(0.25, 0.25),
                        },
                        feather: 2.0,
                        expansion: 0.0,
                        opacity: 1.0,
                        invert: false,
                    },
                },
                EffectGraphNode {
                    id: EffectGraphNodeId(2),
                    kind: EffectGraphNodeKind::Mask {
                        input: EffectGraphNodeId(0),
                        mask: EffectGraphNodeId(1),
                        invert: false,
                        mask_op: crate::mask::MaskOp::Add,
                    },
                },
            ],
            output: Some(EffectGraphNodeId(2)),
        };

        let compiled = compile_reference_render_graph(graph).expect("compile");
        assert_eq!(compiled.graph.nodes.len(), 3);
        let source_modes =
            compiled.node_execution_modes(EffectGraphNodeId(1)).expect("MaskSource modes");
        assert!(source_modes.contains(
            EffectProcessingBackend::Cpu,
            EffectWorkingPrecision::Float32
        ));
        assert!(!source_modes.contains(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32
        ));
        let mask_modes = compiled.node_execution_modes(EffectGraphNodeId(2)).expect("Mask modes");
        assert!(mask_modes.contains(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32
        ));
    }
}
