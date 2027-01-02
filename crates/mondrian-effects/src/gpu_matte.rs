//! Per-node device selection. Feathering and applying a mask are separate graph
//! operations. An image pipeline may fuse a closed selection/mask pair.
use crate::{EffectColorDomain, EffectColorDomainContract, EffectRenderOp};

/// Immutable parameters for a straight scene-linear input and AlphaMask output.
#[derive(Clone, Debug, PartialEq)]
pub enum GpuMatteSelection {
    /// The original chromaticity selection, independent of source coverage.
    ChromaKey(crate::PreparedChromaKey),
    /// Coverage-aware chromaticity selection with a retained shadow floor.
    ChromaKeyWorkbook(crate::PreparedChromaKeyWorkbook),
    /// Validated 39- or 41-control keyer. The legacy dialect has a separate dispatch.
    QualifierKeyer(std::sync::Arc<crate::PreparedQualifierKeyer>),
    /// Luminance eligibility and signed edge thinning.
    LumaKey(crate::LumaKeyMattePrepared),
}

impl GpuMatteSelection {
    pub(crate) fn for_graph_op(
        op: &EffectRenderOp,
        domain: EffectColorDomainContract,
    ) -> Option<Self> {
        if domain.input != EffectColorDomain::SceneLinearRgb
            || domain.output != EffectColorDomain::AlphaMask
        {
            return None;
        }
        match op {
            EffectRenderOp::ChromaKey { keyer } => Some(Self::ChromaKey(*keyer)),
            EffectRenderOp::ChromaKeyWorkbook { keyer } => Some(Self::ChromaKeyWorkbook(*keyer)),
            EffectRenderOp::QualifierKeyer { keyer } => Some(Self::QualifierKeyer(keyer.clone())),
            EffectRenderOp::LumaKeyMatte { prepared } => Some(Self::LumaKey(*prepared)),
            _ => None,
        }
    }

    /// Pixel support of the selection. Graph feather is additive to this halo.
    pub fn required_input_halo_pixels(&self) -> u32 {
        match self {
            Self::ChromaKey(_) | Self::ChromaKeyWorkbook(_) => 0,
            Self::QualifierKeyer(keyer) => keyer.input_halo(),
            Self::LumaKey(prepared) => prepared.required_input_halo_pixels(),
        }
    }

    /// Device passes for the producer alone. The graph owns all refinements.
    pub fn gpu_pass_count(&self) -> u32 {
        match self {
            Self::QualifierKeyer(keyer) => keyer.gpu_pass_count(),
            Self::ChromaKey(_) | Self::ChromaKeyWorkbook(_) | Self::LumaKey(_) => 1,
        }
    }

    /// Whether a closed consumer must expand the matte into opaque gray.
    pub fn previews_matte(&self) -> bool {
        matches!(self,Self::QualifierKeyer(keyer) if keyer.matte_preview())
    }

    /// Private device bytes outside of the source and destination images.
    pub fn scratch_bytes(&self, pixels: u64) -> u64 {
        if let Self::QualifierKeyer(keyer) = self {
            return keyer
                .gpu_plane_bytes(pixels)
                .into_iter()
                .fold(self.gpu_controls_size(), u64::saturating_add);
        }
        self.gpu_controls_size()
    }

    /// Uniform bytes uploaded by the producer.
    pub fn gpu_controls_size(&self) -> u64 {
        match self {
            Self::ChromaKey(_) | Self::ChromaKeyWorkbook(_) => {
                std::mem::size_of::<[[f32; 4]; 3]>() as u64
            }
            Self::LumaKey(_) => 32,
            Self::QualifierKeyer(keyer) => keyer.gpu_controls_size(),
        }
    }
}
