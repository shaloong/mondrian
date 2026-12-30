//! Per-node device selection. Feathering and applying a mask are separate graph
//! operations. An image pipeline may fuse a closed selection/mask pair.
use crate::{EffectColorDomain, EffectColorDomainContract, EffectRenderOp};

/// Immutable parameters for a straight scene-linear input and AlphaMask output.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GpuMatteSelection {
    /// The original chromaticity selection, independent of source coverage.
    ChromaKey(crate::PreparedChromaKey),
    /// Coverage-aware chromaticity selection with a retained shadow floor.
    ChromaKeyWorkbook(crate::PreparedChromaKeyWorkbook),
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
            _ => None,
        }
    }

    /// Pixel support of the selection. Graph feather is additive to this halo.
    pub fn required_input_halo_pixels(&self) -> u32 {
        match self {
            Self::ChromaKey(_) | Self::ChromaKeyWorkbook(_) => 0,
        }
    }

    /// Device passes for the producer alone. The graph owns all refinements.
    pub const fn gpu_pass_count(&self) -> u32 {
        1
    }

    /// Uniform bytes uploaded by the producer.
    pub const fn gpu_controls_size(&self) -> u64 {
        match self {
            Self::ChromaKey(_) | Self::ChromaKeyWorkbook(_) => {
                std::mem::size_of::<[[f32; 4]; 3]>() as u64
            }
        }
    }
}
