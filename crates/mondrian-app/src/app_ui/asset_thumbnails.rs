//! Shallow Window Adapter for UI-independent asset-thumbnail execution.

use std::sync::Arc;

use mondrian_assets::AssetRecord;
use mondrian_timeline::sequence::ProgramColorContext;
use mondrian_ui_core::RasterImageColorSpace;
use mondrian_ui_widgets::RasterImage;

use crate::app::thumbnail_service::{
    AssetFileStatus, AssetProxyStatus, AssetSourceDemand, AssetThumbnailService,
    ThumbnailDiagnostics, ThumbnailFailure, ThumbnailFailureReason, ThumbnailLookupState,
    ThumbnailRasterColorSpace,
};
use crate::app_ui::panels::{AssetThumbnailSource, AssetThumbnailState};

/// Window-facing Adapter over the production thumbnail service.
pub struct AssetThumbnailAdapter {
    service: Arc<AssetThumbnailService>,
}

impl AssetThumbnailAdapter {
    /// Create a Window Adapter with one production service instance.
    pub fn new() -> Self {
        let adapter = Self::prepare();
        adapter.start_in_place();
        adapter
    }

    /// Prepare the complete Adapter before starting its native worker.
    pub(crate) fn prepare() -> Self {
        Self { service: AssetThumbnailService::prepare() }
    }

    /// Install the actual native worker into the already-owned Adapter.
    pub(crate) fn start_in_place(&self) {
        self.service.start_in_place();
    }

    /// Forward the Project-owned engine plus Project future-Sequence defaults.
    pub fn set_color_context(&self, context: Option<ProgramColorContext>) {
        self.service.set_color_context(context);
    }

    /// Apply one product resource decision at the Thumbnail execution Seam.
    pub(crate) fn apply_resource_decision(
        &self,
        decision: &crate::app::execution_resource_coordination::ThumbnailExecutionDecision,
    ) {
        self.service.set_resource_policy(
            decision.automatic_admission_enabled,
            decision.dispatch_enabled,
            decision.cache_budget_bytes,
        );
    }

    /// Pump a bounded number of service completions.
    pub fn poll_finished(&self) -> bool {
        self.service.poll_finished()
    }

    /// Snapshot UI-independent execution evidence.
    pub fn diagnostics(&self) -> ThumbnailDiagnostics {
        self.service.diagnostics()
    }

    /// Revoke native work and publication before the Host joins any UI worker.
    pub fn begin_shutdown(&self) {
        self.service.begin_shutdown();
    }

    /// Consume the underlying worker using the shared Host deadline.
    pub fn shutdown_until(
        &self,
        deadline: std::time::Instant,
    ) -> Result<
        crate::app::thumbnail_service::ThumbnailShutdownEvidence,
        crate::app::thumbnail_service::ThumbnailShutdownUnavailable,
    > {
        self.service.shutdown_until(deadline)
    }
}

impl Default for AssetThumbnailAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl AssetThumbnailSource for AssetThumbnailAdapter {
    fn reconcile_file_sources(&self, demands: &[AssetSourceDemand<'_>]) {
        self.service.reconcile_file_sources(demands);
    }

    fn source_status(&self, asset: &AssetRecord) -> AssetFileStatus {
        self.service.source_status(asset)
    }

    fn proxy_status(&self, asset: &AssetRecord) -> AssetProxyStatus {
        self.service.proxy_status(asset)
    }

    fn thumbnail_for_asset(&self, asset: &AssetRecord) -> AssetThumbnailState {
        match self.service.thumbnail_for_asset(asset) {
            ThumbnailLookupState::Unavailable => AssetThumbnailState::Unavailable,
            ThumbnailLookupState::Loading => AssetThumbnailState::Loading,
            ThumbnailLookupState::Failed(failure) => AssetThumbnailState::Failed(failure),
            ThumbnailLookupState::Ready(frame) => {
                let color_space = match frame.color_space {
                    ThumbnailRasterColorSpace::Srgb => RasterImageColorSpace::Srgb,
                };
                match RasterImage::new(
                    frame.resource_key,
                    frame.width,
                    frame.height,
                    color_space,
                    frame.rgba,
                ) {
                    Some(image) => match frame.sample_fallback {
                        Some(fallback) => {
                            AssetThumbnailState::Degraded { image, failure: fallback.failure }
                        }
                        None => AssetThumbnailState::Ready(image),
                    },
                    None => AssetThumbnailState::Failed(ThumbnailFailure::new(
                        ThumbnailFailureReason::InvalidRasterPayload,
                        "production thumbnail frame failed Window raster validation",
                    )),
                }
            }
        }
    }
}
