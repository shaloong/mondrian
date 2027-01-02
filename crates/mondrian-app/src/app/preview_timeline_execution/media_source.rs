//! Lower a prepared Clip demand to one physical media request. Both the
//! interactive Adapter and the ordered worker bind the original Asset here.
//! Neither cache observation nor proxy scheduling belongs in this module.

use super::{
    AlphaInterpretation, AssetId, ColorSpace, PreviewOutputStage, PreviewUnavailability,
    Resolution, TimelineMediaPlan,
};
use crate::app::preview_hardware_admission::PreviewHardwareDecodeAdmissionState;
use crate::app::preview_media_source::{
    resolve_preview_media_source, PreviewMediaSourceOutcome, PreviewMediaSourceRequest,
};
use crate::app::proxy_generation::resolve_asset_proxy_color_contract;
use mondrian_assets::AssetRecord;
use mondrian_effects::tracking::AnalysisSource;
use mondrian_media::{PreviewRepresentationQuality, ProxyConfig};
use mondrian_renderer::clip_motion::{AnalysisEvidence, ClipAnalysisInput};
use mondrian_timeline::sequence::MediaInputColorContext;
use std::sync::Arc;

/// Authored motion is a placement constraint even on a frame with no
/// rendered motion pass. Older stabilization and raw graphs bind revisions.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum AnalysisBinding {
    Revision(AnalysisSource),
    Measured(Arc<AnalysisEvidence>),
}

impl From<AnalysisSource> for AnalysisBinding {
    fn from(source: AnalysisSource) -> Self {
        Self::Revision(source)
    }
}

/// Complete media-layer request emitted while materializing a prepared node.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct PreviewTimelineMediaRequest {
    pub(crate) analysis_sources: Vec<AnalysisBinding>,
    /// Frozen requirement of the original reachable Clip graph.
    pub(crate) image_scale_requirement: mondrian_effects::EffectImageScaleRequirement,
    pub(crate) asset_id: AssetId,
    pub(crate) color_space_override: Option<ColorSpace>,
    pub(crate) alpha_interpretation: AlphaInterpretation,
    pub(crate) picture_overrides: mondrian_core::PictureInterpretationOverrides,
    /// Exact source-local decode target. The media Adapter alone lowers this
    /// value into an FFmpeg stream PTS.
    pub(crate) source_sample: mondrian_core::SourceSampleTarget,
    pub(crate) target_resolution: Resolution,
    pub(crate) input_color: MediaInputColorContext,
    /// Temporal execution, renderer-owned CPU prefixes and the existing nested
    /// CPU compositor require a working-memory result. Root full-GPU graphs
    /// retain the native/source-domain path.
    pub(crate) cpu_working_required: bool,
}

/// Consumer policy is independent of the original Clip's graph requirements.
/// Ordered execution uses one immutable source throughout the interval.
pub(in crate::app) enum TimelineMediaAccess {
    Ordered,
    Viewer {
        prefer_proxy: bool,
        request_missing_proxy_generation: bool,
        force_cpu: bool,
    },
}

impl PreviewTimelineMediaRequest {
    pub(in crate::app) fn from_temporal(
        source: &mondrian_renderer::TimelineTemporalSource,
        target_resolution: Resolution,
        color_context: &mondrian_timeline::sequence::ProgramColorContext,
        image_scale_requirement: mondrian_effects::EffectImageScaleRequirement,
    ) -> Option<Self> {
        let mondrian_renderer::TimelineTemporalSource::Media {
            analysis,
            asset_id,
            source_sample,
            color_space_override,
            alpha_interpretation,
            picture_overrides,
            auto_tone_map,
        } = source
        else {
            return None;
        };
        Some(Self {
            analysis_sources: analysis.iter().cloned().map(AnalysisBinding::Measured).collect(),
            image_scale_requirement,
            asset_id: *asset_id,
            color_space_override: *color_space_override,
            alpha_interpretation: *alpha_interpretation,
            picture_overrides: *picture_overrides,
            source_sample: *source_sample,
            target_resolution,
            input_color: color_context.media_input(*auto_tone_map),
            cpu_working_required: true,
        })
    }

    pub(in crate::app) fn from_plan(
        media: &TimelineMediaPlan,
        target_resolution: Resolution,
        input_color: MediaInputColorContext,
        cpu_working_required: bool,
    ) -> Self {
        Self {
            analysis_sources: media
                .effect_graph
                .analysis_sources()
                .map(AnalysisBinding::Revision)
                .chain(media.analysis.iter().cloned().map(AnalysisBinding::Measured))
                .collect(),
            asset_id: media.asset_id,
            color_space_override: media.color_space_override,
            alpha_interpretation: media.alpha_interpretation,
            picture_overrides: mondrian_core::PictureInterpretationOverrides {
                pixel_aspect_ratio: media.pixel_aspect_ratio_override,
                field_order: media.field_order_override,
            },
            source_sample: media.source_sample,
            target_resolution,
            input_color,
            image_scale_requirement: media.effect_graph.image_scale_requirement(),
            cpu_working_required,
        }
    }

    pub(crate) fn requires_cpu_working_frame(&self) -> bool {
        self.cpu_working_required
            || self.image_scale_requirement == mondrian_effects::EffectImageScaleRequirement::Unit
    }

    pub(in crate::app) fn resolve_source(
        &self,
        asset: &AssetRecord,
        proxy_config: &ProxyConfig,
        hardware_admission: PreviewHardwareDecodeAdmissionState,
        quality: PreviewRepresentationQuality,
        access: TimelineMediaAccess,
    ) -> Result<PreviewMediaSourceOutcome, PreviewUnavailability> {
        if self.asset_id != asset.id {
            return Err(PreviewUnavailability::blocked(
                PreviewOutputStage::MediaResolution,
                "timeline media request does not match the captured asset",
            ));
        }
        // Match the original Asset before any proxy is admitted. Canonical
        // source resolution below also checks the current file against it.
        if !self.analysis_sources.is_empty() {
            let fingerprint = asset.source_fingerprint();
            let stream = asset
                .media_probe()
                .and_then(|probe| probe.primary_video())
                .map(|video| video.index);
            if self.analysis_sources.iter().any(|binding| {
                let AnalysisBinding::Revision(source) = binding else {
                    return false;
                };
                source.asset != self.asset_id
                    || fingerprint != Some(source.media)
                    || stream != Some(source.video_stream)
            }) {
                return Err(PreviewUnavailability::blocked(
                    PreviewOutputStage::MediaResolution,
                    "point tracking or stabilization analysis belongs to a different source revision or stream",
                ));
            }
        }

        let unit =
            self.image_scale_requirement == mondrian_effects::EffectImageScaleRequirement::Unit;
        let (prefer_proxy, request_missing_proxy_generation, force_cpu) = match access {
            TimelineMediaAccess::Ordered => (false, false, true),
            TimelineMediaAccess::Viewer {
                prefer_proxy,
                request_missing_proxy_generation,
                force_cpu,
            } => (
                prefer_proxy && !unit,
                request_missing_proxy_generation && !unit,
                force_cpu,
            ),
        };
        let proxy_color = if prefer_proxy {
            resolve_asset_proxy_color_contract(asset, &self.input_color).ok()
        } else {
            None
        };
        let resolved = resolve_preview_media_source(PreviewMediaSourceRequest {
            asset,
            color_space_override: self.color_space_override,
            alpha_interpretation: self.alpha_interpretation,
            picture_overrides: self.picture_overrides,
            source_sample: self.source_sample,
            input_color: &self.input_color,
            prefer_proxy,
            request_missing_proxy_generation,
            proxy_config,
            proxy_color,
            hardware_admission,
            cpu_working_required: force_cpu || self.requires_cpu_working_frame(),
            representation_quality: if unit {
                PreviewRepresentationQuality::Full
            } else {
                quality
            },
        });
        if let PreviewMediaSourceOutcome::Ready(ready) = &resolved {
            for binding in &self.analysis_sources {
                let AnalysisBinding::Measured(evidence) = binding else {
                    continue;
                };
                let key = &ready.key;
                let stale = || {
                    PreviewUnavailability::blocked(
                    PreviewOutputStage::MediaResolution,
                    "Clip motion analysis no longer matches the original media or its interpretation; analyze again",
                )
                };
                let source = key.original_picture.as_ref().ok_or_else(stale)?;
                let original = ClipAnalysisInput::resolved(
                    AnalysisSource {
                        asset: key.asset_id,
                        media: source.fingerprint,
                        video_stream: source.video_stream_index,
                    },
                    key.decode.source_color(),
                    key.alpha_interpretation,
                    &self.input_color,
                    key.picture_geometry,
                );
                evidence.validate(&original).map_err(|_| stale())?;
            }
        }
        Ok(resolved)
    }
}
