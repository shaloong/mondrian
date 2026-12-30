//! Spatial effects with an ordered list of optional, independently sampled images.
//!
//! The primary value always determines the output grid. A missing port has
//! kernel-defined semantics. A present port must resolve to an external leaf,
//! even when other ports reference the same leaf.

use crate::{
    AuxiliaryFloatFrame, EffectFloatFrameError, EffectFloatFrameView, EffectGpuSpatialPass,
    EffectGraphError, EffectGraphNodeId, EffectRenderOp,
};
use std::sync::Arc;

/// Only operations with a multi-source kernel can inhabit this graph node.
/// The underlying render operation owns its existing semantic identity and cost.
#[derive(Debug, Clone, PartialEq)]
pub enum MultiSourceEffect {
    /// One optional image per cell, in row-major order.
    VideoCollage(crate::VideoCollageGrade),
}

impl MultiSourceEffect {
    pub(crate) fn render_op(&self) -> EffectRenderOp {
        match self {
            Self::VideoCollage(grade) => EffectRenderOp::VideoCollage { grade: *grade },
        }
    }

    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::VideoCollage(_) => "video_collage",
        }
    }

    pub(crate) fn primary_raster_requirement(&self) -> &'static str {
        match self {
            Self::VideoCollage(_) => "video_collage_requires_primary_raster",
        }
    }

    pub(crate) fn full_grid_requirement(&self) -> &'static str {
        match self {
            Self::VideoCollage(_) => "video collage requires the full input grid",
        }
    }

    pub(crate) fn source_count(&self) -> usize {
        match self {
            Self::VideoCollage(grade) => grade.tile_count(),
        }
    }

    pub(crate) fn invalid_sources(&self, node: EffectGraphNodeId) -> EffectGraphError {
        match self {
            Self::VideoCollage(_) => EffectGraphError::InvalidVideoCollageSources { node },
        }
    }

    pub(crate) fn apply_controlled<E>(
        &self,
        primary: EffectFloatFrameView<'_>,
        sources: &[Option<AuxiliaryFloatFrame<'_>>],
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Vec<[f32; 4]>, E>
    where
        E: From<crate::VideoCollageError> + From<EffectFloatFrameError>,
    {
        match self {
            Self::VideoCollage(grade) => crate::video_collage::apply_video_collage_controlled(
                primary, sources, *grade, checkpoint,
            ),
        }
    }

    /// Static and temporal plans use the same pass, differing only in how a
    /// graph leaf resolves to its host slot and when image sampling is bound.
    pub(crate) fn gpu_pass<E>(
        &self,
        sources: &[Option<EffectGraphNodeId>],
        resolve: impl FnMut(EffectGraphNodeId) -> Result<u32, E>,
    ) -> Result<EffectGpuSpatialPass, E> {
        let slots = Arc::from(resolve_sources(sources, resolve)?);
        Ok(match self {
            Self::VideoCollage(grade) => {
                EffectGpuSpatialPass::VideoCollage { grade: *grade, slots, sampling: None }
            }
        })
    }
}

/// Resolve a port list in order, preserving holes and repeated references.
/// Callers deduplicate storage or leases, never the kernel's logical ports.
pub(crate) fn resolve_sources<T, E>(
    sources: &[Option<EffectGraphNodeId>],
    mut resolve: impl FnMut(EffectGraphNodeId) -> Result<T, E>,
) -> Result<Vec<Option<T>>, E> {
    sources.iter().map(|id| id.map(&mut resolve).transpose()).collect()
}
