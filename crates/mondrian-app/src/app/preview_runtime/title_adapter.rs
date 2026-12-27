//! Production Adapter between Timeline title demands and the background raster task.

use super::*;
use crate::app::preview_timeline_execution::{
    PreviewTimelineTitleFrame, PreviewTimelineTitleRequest,
};
use crate::app::preview_title_task::{
    PreviewTitleRasterFailure, PreviewTitleRasterOutcome, PreviewTitleRasterRequest,
};

impl<O: Clone> PreviewProductionRuntime<O> {
    pub(super) fn title_frame_for_plan(
        &self,
        request: PreviewTimelineTitleRequest,
    ) -> PreviewTimelineTitleFrame {
        let outcome = self.title_task.borrow_mut().resolve(PreviewTitleRasterRequest {
            title: request.title,
            author_resolution: request.author_resolution,
            sample_aspect_ratio: request.sample_aspect_ratio,
            title_safe_margin: request.title_safe_margin,
            sampled_resolution: request.target_resolution,
            working_color_space: request.working_color_space,
        });
        let frame: PreviewTimelineTitleFrame = outcome.into();
        if matches!(&frame, PreviewTimelineTitleFrame::Pending) {
            self.execution.borrow_mut().set_pending(true);
        }
        frame
    }
}

// Outcome classification is shared; only a foreground Timeline request may
// mark the current candidate pending. Source waits retain their own authority.
impl From<PreviewTitleRasterOutcome> for PreviewTimelineTitleFrame {
    fn from(outcome: PreviewTitleRasterOutcome) -> Self {
        match outcome {
            PreviewTitleRasterOutcome::Ready(frame) => PreviewTimelineTitleFrame::Ready(frame),
            PreviewTitleRasterOutcome::Pending => PreviewTimelineTitleFrame::Pending,
            PreviewTitleRasterOutcome::Unavailable(failure) => {
                PreviewTimelineTitleFrame::Unavailable { reason: failure.into() }
            }
        }
    }
}

impl From<PreviewTitleRasterFailure> for PreviewUnavailability {
    fn from(failure: PreviewTitleRasterFailure) -> Self {
        match failure {
            PreviewTitleRasterFailure::Raster(error) => {
                Self::blocked(PreviewOutputStage::GeneratedSource, error.to_string())
            }
            PreviewTitleRasterFailure::Worker(detail) => {
                Self::failed(PreviewOutputStage::GeneratedSource, detail)
            }
        }
    }
}
