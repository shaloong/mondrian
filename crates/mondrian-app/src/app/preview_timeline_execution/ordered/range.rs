//! Pinned source authority for discontinuous worker reads. A session shares
//! programs and immutable source descriptors, never accumulated frame pixels.
use super::*;
use std::{collections::BTreeSet, sync::OnceLock};

pub(in crate::app::preview_timeline_execution) struct SparseRange {
    owner: OrderedPreview,
    sources: OnceLock<OrderedPreviewSources>,
}

impl SparseRange {
    pub(in crate::app::preview_timeline_execution) fn capture(
        graph: PreviewTimelineGraph<'_>,
        request: &PreviewTimelineFrameRequest<'_>,
    ) -> Result<Self, PreviewTimelineAbort> {
        Ok(Self {
            owner: OrderedPreview::capture(graph, request, request.frame.max(0))?,
            sources: OnceLock::new(),
        })
    }
    pub(in crate::app::preview_timeline_execution) fn freeze(
        &self,
        capture: impl FnOnce(&BTreeSet<AssetId>) -> Result<OrderedPreviewSources, PreviewUnavailability>,
    ) -> Result<(), PreviewUnavailability> {
        if self.sources.get().is_none() {
            self.sources
                .set(capture(self.owner.media_assets())?)
                .map_err(|_| unavailable("sparse stage sources were captured twice"))?;
        }
        Ok(())
    }
    pub(in crate::app::preview_timeline_execution) fn session(&self) -> RangeSession<'_> {
        RangeSession {
            owner: &self.owner,
            sources: self.sources.get(),
            active: &[],
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::app::preview_timeline_execution) struct RangeSession<'a> {
    pub(super) owner: &'a OrderedPreview,
    pub(super) sources: Option<&'a OrderedPreviewSources>,
    pub(super) active: &'a [(
        SequenceId,
        mondrian_core::ClipId,
        mondrian_effects::EffectStageOrigin,
    )],
}
