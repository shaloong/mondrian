//! Decoded Viewer media payload and lazy CPU working-frame adaptation.
//!
//! The payload retains either working CPU pixels, a source-domain GPU-capable
//! frame, or an opaque native decoder surface. Conversion is centralized here
//! so schedulers and presentation code cannot invent a second color path.

use std::sync::Arc;

use mondrian_core::types::{ColorSpace, Resolution};
use mondrian_core::{compose_picture_affine, ResolvedPictureGeometry};
use mondrian_media::PreviewDecodeTemporalSelection;
use mondrian_media::{
    CpuYuvFrame, DecodedFrameResidency, DecodedGpuFrameHandleKind, DecodedVideoSampling,
    DecodedVideoSurfaceFormat, PreviewDecodeDiagnostics, PreviewNativeDecodedFrame,
};
use mondrian_playback::FramePresentationQuality;
use mondrian_renderer::CpuSourceColorFrame;
use mondrian_renderer::{
    color::RenderColorStageDiagnostics, project_affine_to_sampled_extents,
    CachedPreparedSourceFrame, CpuColorFrame, PreparedSourceFrame, PreparedSourceFrameExecution,
    RenderColorTransformError, RenderCpuColorExecutionSession, RenderInputTransform,
    ViewerGpuCpuYuvSource, ViewerGpuMediaSource, ViewerGpuNativeSource,
};

use super::preview_execution::{PreviewDecodeExecutionSummary, PreviewSemanticIdentity};
use super::preview_media_task::{media_preview_frame_identity, MediaPreviewDecodedFrameEvidence};

use super::preview_media_residency::PreviewMediaResidencyGuard;

#[derive(Debug, Clone)]
pub(crate) struct PreviewTemporalPicture {
    pub(crate) device: Arc<mondrian_renderer::temporal_gpu::ViewerTemporalPicture>,
    pub(crate) lease: Arc<mondrian_playback::ViewerFrameWorkLease>,
}

#[derive(Debug, Clone)]
pub(crate) struct MediaPreviewFrame {
    payload: MediaPreviewPayload,
    temporal_picture: Option<PreviewTemporalPicture>,
    native_plane: Option<mondrian_playback::ViewerFrameResourceLease>,
    /// Complete key admitted with this allocation; no later Asset lookup may
    /// replace its file/stream, RAW, picture or input-color interpretation.
    source_key: Option<Arc<super::preview_access_mode::MediaPreviewKey>>,
    sampled_resolution: Resolution,
    logical_resolution: Resolution,
    source_to_display_affine: [f32; 6],
    identity: PreviewSemanticIdentity,
    render_cache_source_fingerprint: Option<Arc<[u8; 32]>>,
    cross_call_reusable: bool,
    presentation_quality: FramePresentationQuality,
    decode_execution: PreviewDecodeExecutionSummary,
    decoded_picture: Option<Arc<DecodedPicture>>,
    residency_resource: Option<mondrian_playback::MediaFrameResourceLease>,
    residency_protection: Option<mondrian_playback::MediaFrameProtectionLease>,
}

#[derive(Debug, Clone, Copy)]
struct DecodedPicture {
    evidence: MediaPreviewDecodedFrameEvidence,
    selection: PreviewDecodeTemporalSelection,
}

#[derive(Debug, Clone)]
enum MediaPreviewPayload {
    Working(CpuColorFrame),
    Source(Box<MediaPreviewGpuSourceFrame>),
    CpuYuv(MediaPreviewCpuYuvSourceFrame),
    Native(MediaPreviewNativeSourceFrame),
}

impl MediaPreviewFrame {
    pub(crate) fn temporal_picture(&self) -> Option<&PreviewTemporalPicture> {
        self.temporal_picture.as_ref()
    }

    pub(crate) fn with_temporal_picture(mut self, picture: Option<PreviewTemporalPicture>) -> Self {
        self.temporal_picture = picture;
        self
    }

    pub(super) fn has_native_plane_lease(&self) -> bool {
        self.native_plane.is_some()
    }

    pub(super) fn with_native_plane_lease(
        mut self,
        lease: mondrian_playback::ViewerFrameResourceLease,
    ) -> Self {
        self.native_plane = Some(lease);
        self
    }

    pub(crate) fn with_source_key(
        mut self,
        key: super::preview_access_mode::MediaPreviewKey,
    ) -> Self {
        self.source_key = Some(Arc::new(key));
        self
    }

    pub(crate) fn source_key(&self) -> Option<&super::preview_access_mode::MediaPreviewKey> {
        self.source_key.as_deref()
    }

    pub(crate) fn from_working(
        frame: CpuColorFrame,
        logical_resolution: Resolution,
        identity: PreviewSemanticIdentity,
        presentation_quality: FramePresentationQuality,
        decode_execution: PreviewDecodeExecutionSummary,
    ) -> Self {
        let descriptor = frame.descriptor();
        Self {
            payload: MediaPreviewPayload::Working(frame),
            temporal_picture: None,
            native_plane: None,
            source_key: None,
            sampled_resolution: Resolution { width: descriptor.width, height: descriptor.height },
            logical_resolution,
            source_to_display_affine: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            identity,
            render_cache_source_fingerprint: Some(Arc::new(identity.semantic_fingerprint())),
            cross_call_reusable: true,
            presentation_quality,
            decode_execution,
            decoded_picture: None,
            residency_resource: None,
            residency_protection: None,
        }
    }

    pub(crate) fn from_source(
        source: MediaPreviewGpuSourceFrame,
        logical_resolution: Resolution,
        identity: PreviewSemanticIdentity,
        presentation_quality: FramePresentationQuality,
        decode_execution: PreviewDecodeExecutionSummary,
    ) -> Self {
        let (width, height) = source.prepared_source.source().extent();
        Self {
            payload: MediaPreviewPayload::Source(Box::new(source)),
            temporal_picture: None,
            native_plane: None,
            source_key: None,
            sampled_resolution: Resolution { width, height },
            logical_resolution,
            source_to_display_affine: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            identity,
            render_cache_source_fingerprint: Some(Arc::new(identity.semantic_fingerprint())),
            cross_call_reusable: true,
            presentation_quality,
            decode_execution,
            decoded_picture: None,
            residency_resource: None,
            residency_protection: None,
        }
    }

    pub(crate) fn from_native(
        source: MediaPreviewNativeSourceFrame,
        sampled_resolution: Resolution,
        logical_resolution: Resolution,
        identity: PreviewSemanticIdentity,
        presentation_quality: FramePresentationQuality,
        decode_execution: PreviewDecodeExecutionSummary,
    ) -> Self {
        Self {
            payload: MediaPreviewPayload::Native(source),
            temporal_picture: None,
            native_plane: None,
            source_key: None,
            sampled_resolution,
            logical_resolution,
            source_to_display_affine: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            identity,
            render_cache_source_fingerprint: Some(Arc::new(identity.semantic_fingerprint())),
            cross_call_reusable: true,
            presentation_quality,
            decode_execution,
            decoded_picture: None,
            residency_resource: None,
            residency_protection: None,
        }
    }

    pub(crate) fn from_cpu_yuv(
        source: MediaPreviewCpuYuvSourceFrame,
        sampled_resolution: Resolution,
        logical_resolution: Resolution,
        identity: PreviewSemanticIdentity,
        presentation_quality: FramePresentationQuality,
        decode_execution: PreviewDecodeExecutionSummary,
    ) -> Self {
        Self {
            payload: MediaPreviewPayload::CpuYuv(source),
            temporal_picture: None,
            native_plane: None,
            source_key: None,
            sampled_resolution,
            logical_resolution,
            source_to_display_affine: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            identity,
            render_cache_source_fingerprint: Some(Arc::new(identity.semantic_fingerprint())),
            cross_call_reusable: true,
            presentation_quality,
            decode_execution,
            decoded_picture: None,
            residency_resource: None,
            residency_protection: None,
        }
    }
    pub(crate) fn with_decoded_picture(
        mut self,
        evidence: MediaPreviewDecodedFrameEvidence,
        diagnostics: &PreviewDecodeDiagnostics,
    ) -> Self {
        self.decoded_picture = diagnostics
            .temporal_selection()
            .map(|selection| Arc::new(DecodedPicture { evidence, selection }));
        self
    }

    /// Exact decoder extent lookup without cloning pixels, surfaces or leases.
    pub(crate) fn decoded_target_selection(
        &self,
        target: mondrian_core::SourceSampleTarget,
    ) -> Option<PreviewDecodeTemporalSelection> {
        if !self.cross_call_reusable || self.presentation_quality != FramePresentationQuality::Ready
        {
            return None;
        }
        self.decoded_picture.as_ref()?.selection.covering_target(target)
    }

    /// The Store and a worker borrowing an already-resolved input must agree
    /// on both the physical decode recipe and the exact presentation interval.
    pub(crate) fn covers_decoded_key(
        &self,
        key: &super::preview_access_mode::MediaPreviewKey,
    ) -> bool {
        let Some(original) = self.source_key() else {
            return false;
        };
        if original.asset_id != key.asset_id
            || !original.decode.same_configuration(&key.decode)
            || self.decoded_target_selection(key.source_sample()).is_none()
        {
            return false;
        }
        let mut retargeted = original.clone();
        retargeted.decode = key.decode.clone();
        retargeted == *key
    }

    /// A later decode can prove the end of an interval that was unknown when
    /// the job acquired its first input. Share only the raw color conversion.
    /// Keep both original reservations and every time-dependent graph step.
    pub(super) fn confirms_resolved_input(&self, input: &Self) -> bool {
        let (Some(decoded), Some(prior), Some(key), Some(target)) = (
            self.decoded_picture.as_deref(),
            input.decoded_picture.as_deref(),
            input.source_key(),
            self.source_key(),
        ) else {
            return false;
        };
        if decoded.selection.requested_pts == decoded.selection.selected_pts
            || prior.selection.requested_pts != prior.selection.selected_pts
            || prior.selection.selected_pts != decoded.selection.selected_pts
            || prior.selection.selection_clock != decoded.selection.selection_clock
            || decoded.evidence != prior.evidence
            || prior.selection.extent_source
                != mondrian_media::PreviewTemporalExtentSource::FrameDuration
            || self.residency_resource.is_none()
            || input.residency_resource.is_none()
            || input.decoded_target_selection(key.source_sample()) != Some(prior.selection)
            || self.decoded_target_selection(target.source_sample()) != Some(decoded.selection)
            || !self.covers_decoded_key(key)
        {
            return false;
        }
        let (MediaPreviewPayload::Source(a), MediaPreviewPayload::Source(b)) =
            (&self.payload, &input.payload)
        else {
            return false;
        };
        let (
            PreparedSourceFrame::ColorManaged {
                source: new,
                transform: new_transform,
                sampling: new_sampling,
            },
            PreparedSourceFrame::ColorManaged {
                source: old,
                transform: old_transform,
                sampling: old_sampling,
            },
        ) = (a.prepared_source.source(), b.prepared_source.source())
        else {
            return false;
        };
        // PTS alone is not an allocation identity. Compare the decoded samples
        // bit for bit, including alpha and signed zero, on the CPU worker.
        fn samples(frame: &CpuSourceColorFrame) -> &[u8] {
            match frame {
                CpuSourceColorFrame::EncodedRgba8(rgba) => rgba.rgba(),
                CpuSourceColorFrame::EncodedUnorm16(rgba) => bytemuck::cast_slice(rgba.rgba()),
                CpuSourceColorFrame::EncodedFloat(rgba) => {
                    bytemuck::cast_slice(&rgba.rgba_f32().data)
                }
                CpuSourceColorFrame::LinearFloat(rgba) => bytemuck::cast_slice(rgba.data()),
            }
        }
        new_sampling == old_sampling
            && new_transform == old_transform
            && new.descriptor() == old.descriptor()
            && std::mem::discriminant(new.as_ref()) == std::mem::discriminant(old.as_ref())
            && (Arc::ptr_eq(new, old) || samples(new) == samples(old))
    }

    /// Borrow only a Store-owned CPU input. Its original demand may differ
    /// from this one, so carry the allocation but reacquire Current protection.
    pub(crate) fn borrow_decoded_target(
        &self,
        key: &super::preview_access_mode::MediaPreviewKey,
        intent: super::preview_access_mode::MediaPreviewRequestIntent,
    ) -> Option<Self> {
        use super::preview_access_mode::MediaPreviewRequestIntent;
        self.residency_resource.as_ref()?;
        if self.requires_gpu_for_working_pixels() || !self.covers_decoded_key(key) {
            return None;
        }
        let mut frame = self.for_decoded_target(key)?;
        frame.residency_protection = None;
        match intent {
            MediaPreviewRequestIntent::Current(id)
            | MediaPreviewRequestIntent::CurrentReference(id) => frame.protect_for_demand(id).ok(),
            MediaPreviewRequestIntent::Prefetch => Some(frame),
        }
    }

    /// Reuse one picture only for a decoder-proved exact covering target.
    /// The decoded payload and its Store allocation remain shared by clones.
    pub(crate) fn for_decoded_target(
        &self,
        key: &super::preview_access_mode::MediaPreviewKey,
    ) -> Option<Self> {
        let selection = self.decoded_target_selection(key.source_sample())?;
        let evidence = self.decoded_picture.as_ref()?.evidence;
        let mut frame = self.clone();
        frame.decoded_picture = Some(Arc::new(DecodedPicture { evidence, selection }));
        frame.identity = media_preview_frame_identity(key, evidence);
        frame.source_key = Some(Arc::new(key.clone()));
        frame.render_cache_source_fingerprint = Some(Arc::new(
            super::preview_render_cache_identity::canonical_media_source_fingerprint(key).ok()?,
        ));
        Some(frame)
    }

    pub(crate) fn reserved_cpu_bytes(&self) -> usize {
        match &self.payload {
            MediaPreviewPayload::Working(frame) => {
                std::mem::size_of_val(frame.rgba_f32().data.as_slice())
            }
            MediaPreviewPayload::Source(source) => {
                let working_reservation = (self.sampled_resolution.width as usize)
                    .saturating_mul(self.sampled_resolution.height as usize)
                    .saturating_mul(4)
                    .saturating_mul(std::mem::size_of::<f32>());
                source
                    .prepared_source
                    .source()
                    .retained_bytes()
                    .saturating_add(working_reservation)
            }
            MediaPreviewPayload::CpuYuv(source) => source.frame.retained_bytes(),
            MediaPreviewPayload::Native(_) => 0,
        }
    }

    /// Bind resolved source picture geometry before Clip-local authoring transforms.
    pub(crate) fn with_picture_geometry(mut self, geometry: ResolvedPictureGeometry) -> Self {
        self.source_to_display_affine = geometry.source_to_display_affine();
        self
    }

    /// Preserve the already-resolved source mapping when Effects replace pixels.
    pub(crate) fn source_to_display_affine(&self) -> [f32; 6] {
        self.source_to_display_affine
    }

    pub(crate) fn with_source_to_display_affine(mut self, affine: [f32; 6]) -> Self {
        self.source_to_display_affine = affine;
        self
    }

    pub(crate) fn decoder_resource_units(&self) -> usize {
        usize::from(matches!(self.payload, MediaPreviewPayload::Native(_)))
    }

    /// Whether this clone retains a Store allocation or a native decoder owner.
    pub(crate) fn retains_media_residency(&self) -> bool {
        self.residency_resource.is_some()
            || self.residency_protection.is_some()
            || self.temporal_picture.is_some()
            || self.native_plane.is_some()
            || self.decoder_resource_units() != 0
    }

    /// Attach the Store-owned physical allocation shared by every frame clone.
    pub(crate) fn with_residency_resource(
        mut self,
        resource: mondrian_playback::MediaFrameResourceLease,
    ) -> Self {
        self.residency_resource = Some(resource);
        self
    }

    /// Protect the existing allocation without creating another physical charge.
    pub(crate) fn protect_for_demand(
        self,
        demand_id: mondrian_playback::MediaWorkDemandId,
    ) -> Result<Self, mondrian_playback::MediaFrameProtectionError> {
        let resource = self
            .residency_resource
            .as_ref()
            .expect("Store fetch retains its physical allocation");
        let protection = resource.try_protect(demand_id)?;
        Ok(self.with_residency_protection(protection))
    }

    /// Strip caller-held residency before this payload enters Store ownership.
    ///
    /// The Store retains its allocation lease separately and reattaches a
    /// clone on fetch. Keeping a lease inside the cached payload would make the
    /// Store appear permanently non-exclusive and defeat bounded eviction.
    pub(crate) fn into_unbound_store_payload(mut self) -> Self {
        self.residency_resource = None;
        self.residency_protection = None;
        self
    }

    /// Attach Store-owned protection while this frame participates in a
    /// current Viewer candidate or GPU continuation.
    pub(crate) fn with_residency_protection(
        mut self,
        protection: mondrian_playback::MediaFrameProtectionLease,
    ) -> Self {
        self.residency_protection = Some(protection);
        self
    }

    /// Retain physical residency without granting speculation Current protection.
    pub(crate) fn residency_guard(&self) -> Option<PreviewMediaResidencyGuard> {
        let temporal_lease =
            self.temporal_picture.as_ref().map(|picture| Arc::clone(&picture.lease));
        if self.residency_resource.is_none()
            && self.residency_protection.is_none()
            && temporal_lease.is_none()
            && self.native_plane.is_none()
        {
            return None;
        }
        Some(
            PreviewMediaResidencyGuard::from_leases(
                self.residency_resource.clone(),
                self.residency_protection.clone(),
                temporal_lease,
            )
            .with_native_plane(self.native_plane.clone()),
        )
    }

    pub(crate) fn width(&self) -> u32 {
        self.sampled_resolution.width
    }

    pub(crate) fn height(&self) -> u32 {
        self.sampled_resolution.height
    }

    /// The selected CPU image plane; querying it does not convert or copy pixels.
    pub(crate) fn cpu_image_domain(
        &self,
    ) -> Option<(
        mondrian_effects::EffectFrameExtent,
        mondrian_core::ImageSampling,
    )> {
        let (width, height, sampling) = match &self.payload {
            MediaPreviewPayload::Working(frame) => {
                let payload = frame.rgba_f32();
                (payload.width, payload.height, payload.sampling)
            }
            MediaPreviewPayload::Source(source) => {
                let (width, height) = source.prepared_source.source().extent();
                (width, height, source.prepared_source.source().sampling())
            }
            MediaPreviewPayload::CpuYuv(_) | MediaPreviewPayload::Native(_) => return None,
        };
        Some((
            mondrian_effects::EffectFrameExtent::new(width, height),
            sampling,
        ))
    }

    pub(crate) fn logical_resolution(&self) -> Resolution {
        self.logical_resolution
    }

    /// Sampling of the exact picture grid materialized for spatial effects.
    pub(crate) fn spatial_image_sampling(&self) -> Option<mondrian_core::ImageSampling> {
        if let Some((_, sampling)) = self.cpu_image_domain() {
            return Some(sampling);
        }
        self.source_key()?.picture_geometry.image_sampling(self.sampled_resolution).ok()
    }

    /// Actual sample geometry for spatial and auxiliary planning, including native inputs.
    pub(crate) fn spatial_image_domain(
        &self,
    ) -> Option<(
        mondrian_effects::EffectFrameExtent,
        mondrian_core::ImageSampling,
    )> {
        self.cpu_image_domain().or_else(|| {
            Some((
                mondrian_effects::EffectFrameExtent::new(self.width(), self.height()),
                self.spatial_image_sampling()?,
            ))
        })
    }

    /// Complete semantic identity of the decoded or generated source frame.
    pub(crate) fn identity(&self) -> PreviewSemanticIdentity {
        self.identity
    }

    /// Canonical provider-independent source identity for persistent working-frame reuse.
    pub(crate) fn render_cache_source_fingerprint(&self) -> Option<[u8; 32]> {
        self.render_cache_source_fingerprint.as_deref().copied()
    }

    /// Attach source-Adapter canonical identity without changing Viewer identity.
    pub(crate) fn with_render_cache_source_fingerprint(
        mut self,
        fingerprint: Option<[u8; 32]>,
    ) -> Self {
        self.render_cache_source_fingerprint = fingerprint.map(Arc::new);
        self
    }

    /// Approximate scrub pictures cannot satisfy a later exact source sample.
    pub(crate) const fn permits_cross_call_reuse(&self) -> bool {
        self.cross_call_reusable
            && matches!(self.presentation_quality, FramePresentationQuality::Ready)
    }

    /// Restrict this frame to one concrete execution when an upstream nested
    /// plan contains stateful or explicitly uncacheable work.
    pub(crate) fn with_cross_call_reuse(mut self, reusable: bool) -> Self {
        self.cross_call_reusable = reusable;
        self
    }

    pub(crate) fn working_payload(&self) -> Option<CpuColorFrame> {
        match &self.payload {
            MediaPreviewPayload::Working(frame) => Some(frame.clone()),
            MediaPreviewPayload::Source(source) => {
                source.prepared_source.source().data_texture_frame()
            }
            MediaPreviewPayload::CpuYuv(_) | MediaPreviewPayload::Native(_) => None,
        }
    }

    /// Borrow decoded pixels and their original color transform for worker-side conversion.
    pub(crate) fn prepared_cpu_source(&self) -> Option<CachedPreparedSourceFrame> {
        match &self.payload {
            MediaPreviewPayload::Source(source) => Some(source.prepared_source.clone()),
            _ => None,
        }
    }

    pub(crate) fn working_color_space(&self) -> Option<mondrian_core::WorkingColorSpace> {
        match &self.payload {
            MediaPreviewPayload::Working(frame) => frame.descriptor().color_space.working(),
            MediaPreviewPayload::Source(source) => {
                Some(source.prepared_source.source().working_color_space())
            }
            MediaPreviewPayload::CpuYuv(source) => Some(source.input_transform.working_color_space),
            MediaPreviewPayload::Native(source) => Some(source.input_transform.working_color_space),
        }
    }

    /// Whether the CPU working payload represents an explicit non-color
    /// DataTexture bypass rather than color-managed working pixels.
    pub(crate) fn is_data_texture(&self) -> bool {
        matches!(
            &self.payload,
            MediaPreviewPayload::Source(source) if source.prepared_source.source().is_data_texture()
        )
    }

    #[cfg(test)]
    pub(crate) fn set_logical_resolution(&mut self, resolution: Resolution) {
        self.logical_resolution = resolution;
    }

    #[cfg(test)]
    pub(crate) fn set_presentation_quality(&mut self, quality: FramePresentationQuality) {
        self.presentation_quality = quality;
    }

    pub(crate) fn presentation_quality(&self) -> FramePresentationQuality {
        self.presentation_quality
    }

    pub(crate) fn decode_execution(&self) -> PreviewDecodeExecutionSummary {
        self.decode_execution
    }

    /// Physical PTS interval selected by the decoder for this media payload.
    #[cfg(any(test, feature = "validation"))]
    pub(crate) fn temporal_selection(&self) -> Option<PreviewDecodeTemporalSelection> {
        self.decoded_picture.as_ref().map(|picture| picture.selection)
    }

    pub(crate) fn gpu_source(&self) -> Option<ViewerGpuMediaSource> {
        let MediaPreviewPayload::Source(source) = &self.payload else {
            return None;
        };
        let (source_frame, input_transform) =
            source.prepared_source.source().color_managed_gpu_input()?;
        Some(ViewerGpuMediaSource {
            source: source_frame,
            input_transform,
            decoder_residency: source.decoder_residency,
            decoder_handle_kind: source.decoder_handle_kind,
            decoded_surface_format: source.decoded_surface_format,
            decoded_video_sampling: source.decoded_video_sampling,
        })
    }

    pub(crate) fn native_source(&self) -> Option<ViewerGpuNativeSource> {
        let MediaPreviewPayload::Native(source) = &self.payload else {
            return None;
        };
        Some(ViewerGpuNativeSource {
            source_color_space: source.source_color_space,
            input_transform: source.input_transform.clone(),
            materialization_width: self.sampled_resolution.width,
            materialization_height: self.sampled_resolution.height,
            native_frame: source.native_frame.clone(),
        })
    }

    pub(crate) fn cpu_yuv_source(&self) -> Option<ViewerGpuCpuYuvSource> {
        let MediaPreviewPayload::CpuYuv(source) = &self.payload else {
            return None;
        };
        Some(ViewerGpuCpuYuvSource {
            frame: Arc::clone(&source.frame),
            input_transform: source.input_transform.clone(),
            materialization_width: self.sampled_resolution.width,
            materialization_height: self.sampled_resolution.height,
        })
    }

    pub(crate) fn requires_gpu_for_working_pixels(&self) -> bool {
        matches!(
            self.payload,
            MediaPreviewPayload::Native(_) | MediaPreviewPayload::CpuYuv(_)
        )
    }

    #[cfg(test)]
    pub(crate) fn requires_exact_alpha_composition(&self) -> bool {
        let alpha = match &self.payload {
            MediaPreviewPayload::Working(frame) => frame.descriptor().alpha,
            MediaPreviewPayload::Source(source) => {
                let Some(frame) = source.prepared_source.source().color_managed_source() else {
                    return false;
                };
                frame.descriptor().alpha
            }
            MediaPreviewPayload::Native(_) | MediaPreviewPayload::CpuYuv(_) => return false,
        };
        !alpha.is_coverage() || !alpha.is_straight_compatible()
    }

    pub(crate) fn working_frame_with_session(
        &self,
        color_session: &mut RenderCpuColorExecutionSession,
    ) -> Result<MediaPreviewWorkingFrame, MediaPreviewWorkingFrameError> {
        match &self.payload {
            MediaPreviewPayload::Working(frame) => Ok(MediaPreviewWorkingFrame {
                frame: frame.clone(),
                color_diagnostics: None,
                stage_diagnostics: RenderColorStageDiagnostics::default(),
            }),
            MediaPreviewPayload::Native(native) => {
                Err(MediaPreviewWorkingFrameError::NativeSurfaceRequiresGpu {
                    handle_kind: native.native_frame.handle_kind(),
                    surface_format: native.native_frame.surface_format,
                })
            }
            MediaPreviewPayload::CpuYuv(_) => Err(MediaPreviewWorkingFrameError::CpuYuvRequiresGpu),
            MediaPreviewPayload::Source(source) => source
                .prepared_source
                .working_frame(color_session)
                .map_err(|source| MediaPreviewWorkingFrameError::InputColorTransform { source }),
        }
    }

    #[cfg(test)]
    pub(crate) fn working_frame(
        &self,
    ) -> Result<MediaPreviewWorkingFrame, MediaPreviewWorkingFrameError> {
        let mut session = RenderCpuColorExecutionSession::new(0);
        self.working_frame_with_session(&mut session)
    }
}

pub(crate) fn project_preview_media_transform(
    transform: [f32; 6],
    frame: &MediaPreviewFrame,
    output_authoring: Resolution,
    output_sampled: Resolution,
) -> Option<[f32; 6]> {
    let interpreted = compose_picture_affine(transform, frame.source_to_display_affine)?;
    project_affine_to_sampled_extents(
        interpreted,
        frame.logical_resolution(),
        Resolution { width: frame.width(), height: frame.height() },
        output_authoring,
        output_sampled,
    )
}

pub(crate) type MediaPreviewWorkingFrame = PreparedSourceFrameExecution;

/// Failure to adapt a decoded Preview payload into a CPU working frame.
#[derive(Debug, Clone, thiserror::Error)]
pub(crate) enum MediaPreviewWorkingFrameError {
    #[error("compact CPU YUV Preview payload requires renderer GPU materialization")]
    CpuYuvRequiresGpu,
    #[error(
        "native decoded surface ({handle_kind:?} {surface_format:?}) requires renderer native import; no CPU working fallback exists"
    )]
    NativeSurfaceRequiresGpu {
        handle_kind: DecodedGpuFrameHandleKind,
        surface_format: DecodedVideoSurfaceFormat,
    },
    #[error("lazy Preview input color transform failed: {source}")]
    InputColorTransform {
        #[source]
        source: Arc<RenderColorTransformError>,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct MediaPreviewGpuSourceFrame {
    prepared_source: CachedPreparedSourceFrame,
    pub(crate) decoder_residency: DecodedFrameResidency,
    pub(crate) decoder_handle_kind: Option<DecodedGpuFrameHandleKind>,
    pub(crate) decoded_surface_format: DecodedVideoSurfaceFormat,
    pub(crate) decoded_video_sampling: DecodedVideoSampling,
}

#[derive(Debug, Clone)]
pub(crate) struct MediaPreviewNativeSourceFrame {
    pub(crate) source_color_space: ColorSpace,
    pub(crate) input_transform: RenderInputTransform,
    pub(crate) native_frame: Arc<PreviewNativeDecodedFrame>,
}

#[derive(Debug, Clone)]
pub(crate) struct MediaPreviewCpuYuvSourceFrame {
    pub(crate) frame: Arc<CpuYuvFrame>,
    pub(crate) input_transform: RenderInputTransform,
}

impl MediaPreviewCpuYuvSourceFrame {
    pub(crate) fn from_decode(frame: CpuYuvFrame, input_transform: RenderInputTransform) -> Self {
        Self { frame: Arc::new(frame), input_transform }
    }
}

impl MediaPreviewNativeSourceFrame {
    pub(crate) fn from_native_frame(
        native_frame: PreviewNativeDecodedFrame,
        source_color_space: ColorSpace,
        input_transform: RenderInputTransform,
    ) -> Self {
        Self {
            source_color_space,
            input_transform,
            native_frame: Arc::new(native_frame),
        }
    }
}

impl MediaPreviewGpuSourceFrame {
    #[cfg(test)]
    pub(crate) fn new(
        source: impl Into<CpuSourceColorFrame>,
        input_transform: RenderInputTransform,
    ) -> Self {
        Self {
            prepared_source: CachedPreparedSourceFrame::new(
                PreparedSourceFrame::from_typed_source(
                    source,
                    input_transform,
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                ),
            ),
            decoder_residency: DecodedFrameResidency::CpuRgba,
            decoder_handle_kind: None,
            decoded_surface_format: DecodedVideoSurfaceFormat::Unknown,
            decoded_video_sampling: DecodedVideoSampling::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn new_data_texture(
        frame: CpuColorFrame,
        working_color_space: mondrian_core::WorkingColorSpace,
    ) -> Self {
        Self {
            prepared_source: CachedPreparedSourceFrame::new(PreparedSourceFrame::DataTexture {
                frame,
                working_color_space,
            }),
            decoder_residency: DecodedFrameResidency::CpuRgba,
            decoder_handle_kind: None,
            decoded_surface_format: DecodedVideoSurfaceFormat::Unknown,
            decoded_video_sampling: DecodedVideoSampling::default(),
        }
    }

    pub(crate) fn from_decode_diagnostics(
        prepared_source: PreparedSourceFrame,
        diagnostics: PreviewDecodeDiagnostics,
    ) -> Self {
        Self {
            prepared_source: CachedPreparedSourceFrame::new(prepared_source),
            decoder_residency: diagnostics.decoded_frame_residency,
            decoder_handle_kind: diagnostics.gpu_frame_handle_kind,
            decoded_surface_format: diagnostics.decoded_surface_format,
            decoded_video_sampling: diagnostics.decoded_video_sampling,
        }
    }
}

#[cfg(test)]
mod sampling_tests {
    use super::*;

    #[test]
    fn lazy_media_working_cache_preserves_actual_source_sampling() {
        let geometry = mondrian_core::ResolvedPictureGeometry::resolve(
            Resolution { width: 1921, height: 1081 },
            mondrian_core::PictureStreamMetadata {
                sample_aspect_ratio: mondrian_core::SampleAspectRatio::new(4, 3),
                orientation: mondrian_core::PictureOrientation::RotateClockwise90,
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
        let sampling = geometry.image_sampling(Resolution { width: 3, height: 5 }).unwrap();
        let encoded = mondrian_renderer::CpuEncodedColorFrame::source_rgba8(
            3,
            5,
            ColorSpace::Rec709,
            [0_u8, 0, 0, 255].repeat(15),
        );
        let transform = RenderInputTransform::to_working(
            mondrian_core::WorkingColorSpace::LinearRec709,
            false,
            mondrian_core::ColorEngine::mondrian_standard(),
        );
        let mut source = MediaPreviewGpuSourceFrame::new(encoded.clone(), transform.clone());
        source.prepared_source = CachedPreparedSourceFrame::new(
            PreparedSourceFrame::from_typed_source(encoded, transform, sampling),
        );
        let frame = MediaPreviewFrame::from_source(
            source,
            geometry.encoded_resolution(),
            PreviewSemanticIdentity::from_complete_fingerprint([19; 32]),
            FramePresentationQuality::Ready,
            PreviewDecodeExecutionSummary::default(),
        )
        .with_picture_geometry(geometry);
        assert_eq!(frame.spatial_image_sampling(), Some(sampling));
        let first = frame.working_frame().unwrap();
        let cached = frame.working_frame().unwrap();
        assert_eq!(
            first.frame.rgba_f32().sampling.sample_aspect_ratio(),
            mondrian_core::SampleAspectRatio::new(4, 3).unwrap()
        );
        assert_eq!(
            first.frame.rgba_f32().sampling.render_scale(),
            [
                mondrian_core::Rational::new(3, 1921),
                mondrian_core::Rational::new(5, 1081)
            ]
        );
        assert_eq!(cached.frame.rgba_f32().sampling, sampling);
        assert!(
            std::ptr::eq(first.frame.rgba_f32(), cached.frame.rgba_f32()),
            "the original lazy cache retains the same working value"
        );
        assert_eq!(first.frame.rgba_f32().data.len(), 15);
    }

    #[test]
    fn shared_working_frame_reports_conversion_once() {
        let (width, height) = (257, 129);
        let encoded = mondrian_renderer::CpuEncodedColorFrame::source_rgba8(
            width,
            height,
            ColorSpace::Rec709,
            [64, 128, 192, 255].repeat((width * height) as usize),
        );
        let transform = RenderInputTransform::to_working(
            mondrian_core::WorkingColorSpace::LinearRec709,
            false,
            mondrian_core::ColorEngine::mondrian_standard(),
        );
        let frame = MediaPreviewFrame::from_source(
            MediaPreviewGpuSourceFrame::new(encoded, transform),
            Resolution { width, height },
            PreviewSemanticIdentity::from_complete_fingerprint([23; 32]),
            FramePresentationQuality::Ready,
            PreviewDecodeExecutionSummary::default(),
        );
        let other = frame.clone();
        let start = std::sync::Barrier::new(2);
        let (a, b) = std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                start.wait();
                frame.working_frame().unwrap()
            });
            start.wait();
            let second = other.working_frame().unwrap();
            (first.join().unwrap(), second)
        });
        assert!(std::ptr::eq(a.frame.rgba_f32(), b.frame.rgba_f32()));
        let (converted, reused) = if a.color_diagnostics.is_some() {
            (a, b)
        } else {
            (b, a)
        };
        assert!(converted.color_diagnostics.is_some());
        assert!(converted.stage_diagnostics.cpu_input_stages > 0);
        assert!(reused.color_diagnostics.is_none());
        assert_eq!(
            reused.stage_diagnostics,
            RenderColorStageDiagnostics::default()
        );
    }
}
