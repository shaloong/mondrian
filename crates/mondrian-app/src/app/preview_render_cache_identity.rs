//! Canonical Preview Adapter identities for persistent working-frame reuse.
//!
//! This Module exhaustively projects resolved Preview elements and media
//! sources into versioned bytes. Execution providers, scheduling state,
//! Program Output, monitor transforms, and Viewer presentation are excluded.

use mondrian_core::timeline_data::{TimelineClipEndpointContext, TimelineClipExecutionRef};
use mondrian_core::{ColorEngine, Resolution, VisualSourceReference, WorkingColorSpace};
use mondrian_effects::{CompiledEffectGraph, EffectCachePolicy};
use mondrian_media::{PreviewDecodeRepresentation, PreviewSourceColorContract};
use mondrian_renderer::{
    PreparedVisualInstanceStep, PreparedVisualNestedSample,
    ResolvedVisualNodeMaterializationIdentity, SourceFramePreparationIntent,
    TimelineSolidColorLayer,
};
use serde::Serialize;

use super::preview_access_mode::{MediaPreviewKey, PreviewPictureSource};
use super::preview_auxiliary::PreviewAuxiliaryEvidence;
use super::preview_viewer_plan::{ResolvedPreviewElement, ResolvedPreviewTransitionInput};

/// Canonical encoding failure. Supported semantic projections contain no maps
/// or non-finite JSON numbers, so any error fails cache admission closed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum PreviewRenderCacheIdentityError {
    #[error("canonical Preview render-cache identity encoding failed: {0}")]
    Encoding(#[from] serde_json::Error),
    #[error("resolved media frame has no canonical persistent source identity")]
    MissingMediaSource,
    #[error("registered Transition inputs are resolved inside the live invocation")]
    InvocationInputs,
    #[error("Clean Plate requires a resolved window identity")]
    UnresolvedCleanPlate,
    #[error("Time displacement requires the resolved sparse inputs")]
    UnresolvedTimeDisplacement,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "quality", rename_all = "snake_case")]
enum CanonicalRepresentation {
    Full,
    Reduced { divisor: u32 },
    Proxy { extent: Resolution },
}

#[derive(Serialize)]
#[serde(tag = "route", rename_all = "snake_case")]
enum CanonicalPreparation<'a> {
    ColorManaged {
        working_color_space: WorkingColorSpace,
        tone_map: bool,
        engine: &'a ColorEngine,
    },
    DataTexture {
        working_color_space: WorkingColorSpace,
    },
}

#[derive(Serialize)]
struct CanonicalMediaSource<'a> {
    schema: u16,
    path: String,
    fingerprint: mondrian_media::MediaFileFingerprint,
    video_stream_index: u32,
    original_picture: Option<PreviewPictureSource>,
    physical_source_extent: Resolution,
    source_sample: mondrian_core::SourceSampleTarget,
    representation: CanonicalRepresentation,
    source_color: PreviewSourceColorContract,
    camera_raw: Option<mondrian_media::CameraRawDecodeIntent>,
    logical_source_extent: Resolution,
    sample_aspect_ratio: mondrian_core::SampleAspectRatio,
    orientation: mondrian_core::PictureOrientation,
    alpha_interpretation: mondrian_core::timeline_data::AlphaInterpretation,
    preparation: CanonicalPreparation<'a>,
}

/// Provider-independent source identity used only by persistent Render Cache.
pub(crate) fn canonical_media_source_fingerprint(
    key: &MediaPreviewKey,
) -> Result<[u8; 32], PreviewRenderCacheIdentityError> {
    let source = key.decode.source();
    let representation = canonical_representation(key.decode.representation());
    let preparation = match &key.preparation_intent {
        SourceFramePreparationIntent::ColorManaged(transform) => {
            CanonicalPreparation::ColorManaged {
                working_color_space: transform.working_color_space,
                tone_map: transform.tone_map,
                engine: &transform.engine,
            }
        }
        SourceFramePreparationIntent::DataTexture { working_color_space } => {
            CanonicalPreparation::DataTexture { working_color_space: *working_color_space }
        }
    };
    let projection = CanonicalMediaSource {
        schema: 2,
        path: source.path().to_string_lossy().into_owned(),
        fingerprint: source.fingerprint(),
        video_stream_index: source.video_stream_index(),
        original_picture: key.original_picture,
        physical_source_extent: source.source_extent(),
        source_sample: key.decode.source_sample(),
        representation,
        source_color: key.decode.source_color(),
        camera_raw: key.decode.camera_raw(),
        logical_source_extent: key.source_resolution,
        sample_aspect_ratio: key.picture_geometry.sample_aspect_ratio(),
        orientation: key.picture_geometry.orientation(),
        alpha_interpretation: key.alpha_interpretation,
        preparation,
    };
    let bytes = serde_json::to_vec(&projection)?;
    Ok(sha256_domain(
        b"mondrian.preview.canonical-media-source.v2",
        &bytes,
    ))
}

fn canonical_representation(
    representation: PreviewDecodeRepresentation,
) -> CanonicalRepresentation {
    match representation {
        PreviewDecodeRepresentation::NativeCpu
        | PreviewDecodeRepresentation::CompactCpuYuv
        | PreviewDecodeRepresentation::NativeSurface => CanonicalRepresentation::Full,
        PreviewDecodeRepresentation::Reduced { divisor }
        | PreviewDecodeRepresentation::ReducedCompactCpuYuv { divisor } => {
            CanonicalRepresentation::Reduced { divisor: divisor.get() }
        }
        PreviewDecodeRepresentation::Proxy(extent) => CanonicalRepresentation::Proxy { extent },
    }
}

/// Exhaustive materialization identity for one resolved Preview node.
pub(crate) fn canonical_resolved_node_materialization(
    elements: &[ResolvedPreviewElement],
) -> Result<ResolvedVisualNodeMaterializationIdentity, PreviewRenderCacheIdentityError> {
    let mut bytes = CanonicalBytes::new(b"mondrian.preview.resolved-node.v1");
    bytes.u64(elements.len() as u64);
    for element in elements {
        match element {
            ResolvedPreviewElement::WithAuxiliary { element, inputs } => {
                let projected = inputs.iter().any(|input| input.projection_context.is_some());
                let visual = inputs
                    .iter()
                    .flat_map(|input| &input.sources)
                    .any(|source| matches!(source.evidence, PreviewAuxiliaryEvidence::Visual(_)));
                let scoped_notices = inputs
                    .iter()
                    .filter_map(|input| input.projection_context.as_ref())
                    .any(|context| {
                        context.notices.iter().any(|notice| {
                            matches!(
                                notice.fallback.reference(),
                                VisualSourceReference::Clip { .. }
                                    | VisualSourceReference::Sequence { .. }
                            ) || notice.path.iter().any(|step| {
                                matches!(step, PreparedVisualInstanceStep::Auxiliary(_))
                            })
                        })
                    });
                bytes.u8(match (visual, projected, scoped_notices) {
                    (false, _, true) => 10,
                    (true, _, true) => 11,
                    (false, false, false) => 5,
                    (false, true, false) => 7,
                    (true, false, false) => 8,
                    (true, true, false) => 9,
                });
                bytes.u64(inputs.len() as u64);
                for input in inputs {
                    if projected {
                        bytes.u8(u8::from(input.projection_context.is_some()));
                        if let Some(context) = &input.projection_context {
                            bytes.u64(context.notices.len() as u64);
                            for notice in &context.notices {
                                bytes.json(&notice.sequence_id)?;
                                bytes.json(&notice.time)?;
                                canonical_auxiliary_placement(&mut bytes, notice.placement)?;
                                if scoped_notices {
                                    canonical_auxiliary_instance_path(&mut bytes, &notice.path)?;
                                }
                                bytes.u64(notice.stage_index as u64);
                                bytes.json(&notice.location)?;
                                bytes.json(&notice.fallback.effect_id())?;
                                bytes.json(notice.fallback.parameter_id())?;
                                bytes.json(&notice.fallback.reference())?;
                                bytes.u8(match notice.fallback.cause() {
                                    mondrian_effects::AuxiliaryPreviewFallbackCause::Unbound => 0,
                                    mondrian_effects::AuxiliaryPreviewFallbackCause::Unavailable => 1,
                                });
                            }
                            bytes.u64(context.unavailable_queries.len() as u64);
                            for query in &context.unavailable_queries {
                                bytes.json(&query.reference)?;
                                bytes.json(&query.sequence_time)?;
                                bytes.json(&query.target_resolution)?;
                            }
                        }
                    }
                    bytes.fixed(&input.graph.semantic_fingerprint());
                    bytes.u32(input.primary_extent.width());
                    bytes.u32(input.primary_extent.height());
                    bytes.json(&input.primary_sampling)?;
                    bytes.u64(input.sources.len() as u64);
                    for source in &input.sources {
                        bytes.u32(source.slot);
                        let time = match &source.evidence {
                            PreviewAuxiliaryEvidence::Asset(asset) => {
                                if visual {
                                    bytes.u8(0);
                                }
                                bytes.json(&asset.request.reference)?;
                                bytes.json(&asset.request.sequence_time)?;
                                bytes.json(&asset.request.target_resolution)?;
                                bytes.fixed(&canonical_media_source_fingerprint(
                                    &asset.plan.validated_key,
                                )?);
                                asset.plan.time
                            }
                            PreviewAuxiliaryEvidence::Visual(source) => {
                                bytes.u8(1);
                                match source.address {
                                    mondrian_renderer::PreparedVisualAuxiliaryAddress::Authored(reference) => bytes.json(&reference)?,
                                    mondrian_renderer::PreparedVisualAuxiliaryAddress::InputHistory(offset) => bytes.json(&("effect_input_history", offset))?,
                                    mondrian_renderer::PreparedVisualAuxiliaryAddress::GrainSample(picture) => encode_fixed_grain_picture(&mut bytes, picture)?,
                                    mondrian_renderer::PreparedVisualAuxiliaryAddress::TimeDisplacement => bytes.json("time_displacement")?,
                mondrian_renderer::PreparedVisualAuxiliaryAddress::CleanPlate => bytes.json("clean_plate_window")?,
                                    mondrian_renderer::PreparedVisualAuxiliaryAddress::DataPlane(kind) => encode_data_plane(&mut bytes, kind),
                                }
                                bytes.json(&source.sequence_id)?;
                                bytes.u64(source.revision.get());
                                bytes.u32(source.domain.0.width());
                                bytes.u32(source.domain.0.height());
                                bytes.json(&source.domain.1)?;
                                bytes.json(&source.working_color_space)?;
                                source.time
                            }
                        };
                        bytes.json(&time.requested_time)?;
                        bytes.json(&time.source_sample)?;
                        bytes.u8(u8::from(time.out_of_range));
                        if let Some(frame) = &source.frame {
                            bytes.u8(1);
                            bytes.fixed(
                                &frame
                                    .render_cache_source_fingerprint()
                                    .ok_or(PreviewRenderCacheIdentityError::MissingMediaSource)?,
                            );
                            bytes.u32(frame.width());
                            bytes.u32(frame.height());
                        } else {
                            bytes.u8(0);
                        }
                    }
                }
                bytes.fixed(
                    &canonical_resolved_node_materialization(std::slice::from_ref(element))?
                        .digest(),
                );
            }
            ResolvedPreviewElement::RegisteredTransition { .. } => {
                return Err(PreviewRenderCacheIdentityError::InvocationInputs);
            }
            ResolvedPreviewElement::SolidColor(layer) => {
                bytes.u8(0);
                encode_solid(layer, &mut bytes)?;
            }
            ResolvedPreviewElement::HeterogeneousSolidColor { layer, prepared_route: _ } => {
                bytes.u8(1);
                encode_solid(layer, &mut bytes)?;
            }
            ResolvedPreviewElement::Adjustment(adjustment) => {
                bytes.u8(2);
                bytes.f32(adjustment.opacity);
                bytes.json(&adjustment.blend_policy)?;
                encode_effect(&adjustment.effect_graph, adjustment.frame_seed, &mut bytes)?;
            }
            ResolvedPreviewElement::Media {
                frame,
                opacity,
                blend_mode,
                transform,
                effect_graph,
                prepared_effect_route: _,
                frame_seed,
            } => {
                bytes.u8(3);
                bytes.fixed(
                    &frame
                        .render_cache_source_fingerprint()
                        .ok_or(PreviewRenderCacheIdentityError::MissingMediaSource)?,
                );
                bytes.u32(frame.width());
                bytes.u32(frame.height());
                bytes.u32(frame.logical_resolution().width);
                bytes.u32(frame.logical_resolution().height);
                bytes.f32(*opacity);
                bytes.json(blend_mode)?;
                encode_transform(*transform, &mut bytes);
                encode_effect(effect_graph, *frame_seed, &mut bytes)?;
            }
            ResolvedPreviewElement::CrossDissolve { left, right, progress } => {
                bytes.u8(4);
                encode_transition(left, &mut bytes)?;
                encode_transition(right, &mut bytes)?;
                bytes.f32(*progress);
            }
        }
    }
    Ok(ResolvedVisualNodeMaterializationIdentity::from_canonical_bytes(&bytes.finish()))
}

fn canonical_auxiliary_placement(
    bytes: &mut CanonicalBytes,
    placement: Option<TimelineClipExecutionRef>,
) -> Result<(), PreviewRenderCacheIdentityError> {
    let Some(placement) = placement else {
        bytes.u8(0);
        return Ok(());
    };
    bytes.u8(1);
    bytes.json(&placement.sequence_id)?;
    bytes.json(&placement.clip_id)?;
    bytes.json(&placement.clip_time)?;
    match placement.endpoint {
        TimelineClipEndpointContext::Ordinary => bytes.u8(0),
        TimelineClipEndpointContext::TransitionLeft { transition_id } => {
            bytes.u8(1);
            bytes.json(&transition_id)?;
        }
        TimelineClipEndpointContext::TransitionRight { transition_id } => {
            bytes.u8(2);
            bytes.json(&transition_id)?;
        }
    }
    Ok(())
}

fn canonical_auxiliary_instance_path(
    bytes: &mut CanonicalBytes,
    path: &[PreparedVisualInstanceStep],
) -> Result<(), PreviewRenderCacheIdentityError> {
    bytes.u64(path.len() as u64);
    for step in path {
        match step {
            PreparedVisualInstanceStep::Nested(step) => {
                bytes.u8(0);
                canonical_auxiliary_placement(bytes, Some(step.placement))?;
                match step.sample {
                    PreparedVisualNestedSample::Current => bytes.u8(0),
                    PreparedVisualNestedSample::Temporal(request) => {
                        bytes.u8(1);
                        bytes.json(&request.time())?;
                        bytes.u32(request.frame_extent().width());
                        bytes.u32(request.frame_extent().height());
                        bytes.json(&request.sampling())?;
                    }
                    PreparedVisualNestedSample::ProcessorInput => bytes.u8(2),
                }
            }
            PreparedVisualInstanceStep::Auxiliary(key) => {
                bytes.u8(1);
                canonical_auxiliary_placement(bytes, key.placement)?;
                bytes.u64(key.stage_index as u64);
                bytes.u32(key.slot);
                match key.address {
                    mondrian_renderer::PreparedVisualAuxiliaryAddress::Authored(reference) => {
                        bytes.json(&reference)?;
                    }
                    mondrian_renderer::PreparedVisualAuxiliaryAddress::InputHistory(offset) => {
                        bytes.json(&("effect_input_history", offset))?;
                    }
                    mondrian_renderer::PreparedVisualAuxiliaryAddress::GrainSample(picture) => {
                        encode_fixed_grain_picture(bytes, picture)?;
                    }
                    mondrian_renderer::PreparedVisualAuxiliaryAddress::DataPlane(kind) => {
                        encode_data_plane(bytes, kind);
                    }
                    mondrian_renderer::PreparedVisualAuxiliaryAddress::TimeDisplacement => {
                        return Err(PreviewRenderCacheIdentityError::UnresolvedTimeDisplacement);
                    }
                    mondrian_renderer::PreparedVisualAuxiliaryAddress::CleanPlate => {
                        return Err(PreviewRenderCacheIdentityError::UnresolvedCleanPlate);
                    }
                }
            }
        }
    }
    Ok(())
}

fn encode_transition(
    input: &ResolvedPreviewTransitionInput,
    bytes: &mut CanonicalBytes,
) -> Result<(), PreviewRenderCacheIdentityError> {
    match input {
        ResolvedPreviewTransitionInput::Transparent => bytes.u8(0),
        ResolvedPreviewTransitionInput::SolidColor(layer) => {
            bytes.u8(1);
            encode_solid(layer, bytes)?;
        }
        ResolvedPreviewTransitionInput::HeterogeneousSolidColor { layer, prepared_route: _ } => {
            bytes.u8(2);
            encode_solid(layer, bytes)?;
        }
        ResolvedPreviewTransitionInput::Media {
            frame,
            opacity,
            blend_mode,
            transform,
            effect_graph,
            prepared_effect_route: _,
            frame_seed,
        } => {
            bytes.u8(3);
            bytes.fixed(
                &frame
                    .render_cache_source_fingerprint()
                    .ok_or(PreviewRenderCacheIdentityError::MissingMediaSource)?,
            );
            bytes.u32(frame.width());
            bytes.u32(frame.height());
            bytes.u32(frame.logical_resolution().width);
            bytes.u32(frame.logical_resolution().height);
            bytes.f32(*opacity);
            bytes.json(blend_mode)?;
            encode_transform(*transform, bytes);
            encode_effect(effect_graph, *frame_seed, bytes)?;
        }
    }
    Ok(())
}

fn encode_solid(
    layer: &TimelineSolidColorLayer,
    bytes: &mut CanonicalBytes,
) -> Result<(), PreviewRenderCacheIdentityError> {
    bytes.f32(layer.color.r);
    bytes.f32(layer.color.g);
    bytes.f32(layer.color.b);
    bytes.f32(layer.color.a);
    bytes.f32(layer.opacity);
    bytes.json(&layer.blend_mode)?;
    encode_transform(layer.transform, bytes);
    encode_effect(&layer.effect_graph, layer.frame_seed, bytes)
}

fn encode_transform(transform: [f32; 6], bytes: &mut CanonicalBytes) {
    for value in transform {
        bytes.f32(value);
    }
}

fn encode_effect(
    graph: &CompiledEffectGraph,
    frame_seed: i64,
    bytes: &mut CanonicalBytes,
) -> Result<(), PreviewRenderCacheIdentityError> {
    bytes.fixed(&graph.semantic_fingerprint());
    let policy = graph.output_cache_policy();
    bytes.json(&policy)?;
    if policy == EffectCachePolicy::FrameDependent {
        bytes.i64(frame_seed);
    }
    Ok(())
}

fn encode_data_plane(bytes: &mut CanonicalBytes, kind: mondrian_effects::data_plane::PlaneKind) {
    bytes.field(b"native-plane-v1");
    for value in kind.identity_bytes() {
        bytes.u8(value);
    }
}

fn encode_fixed_grain_picture(
    bytes: &mut CanonicalBytes,
    picture: mondrian_effects::grain_calibration::GrainSamplePicture,
) -> Result<(), PreviewRenderCacheIdentityError> {
    bytes.json(&("fixed_grain_picture", picture.target, picture.fingerprint))?;
    bytes.u32(picture.video_stream_index);
    bytes.u32(picture.extent.width());
    bytes.u32(picture.extent.height());
    bytes.json(&picture.sampling)
}

struct CanonicalBytes(Vec<u8>);

impl CanonicalBytes {
    fn new(domain: &[u8]) -> Self {
        let mut bytes = Self(Vec::new());
        bytes.field(domain);
        bytes
    }

    fn finish(self) -> Vec<u8> {
        self.0
    }

    fn field(&mut self, value: &[u8]) {
        self.0.extend_from_slice(&(value.len() as u64).to_le_bytes());
        self.0.extend_from_slice(value);
    }

    fn fixed(&mut self, value: &[u8; 32]) {
        self.0.extend_from_slice(value);
    }

    fn u8(&mut self, value: u8) {
        self.0.push(value);
    }

    fn u32(&mut self, value: u32) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    fn i64(&mut self, value: i64) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    fn f32(&mut self, value: f32) {
        self.u32(value.to_bits());
    }

    fn json<T: Serialize + ?Sized>(
        &mut self,
        value: &T,
    ) -> Result<(), PreviewRenderCacheIdentityError> {
        self.field(&serde_json::to_vec(value)?);
        Ok(())
    }
}

fn sha256_domain(domain: &[u8], bytes: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    hasher.update((domain.len() as u64).to_le_bytes());
    hasher.update(domain);
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
    hasher.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::{ColorEngine, ColorSpace, TimelineTime};
    use mondrian_media::{DecodedVideoRange, PreviewSourceColorContract};
    use std::num::NonZeroU32;

    fn media_key(seed: u64) -> MediaPreviewKey {
        MediaPreviewKey::test_cpu(
            std::path::PathBuf::from(format!("canonical-source-{seed}.mov")),
            MediaPreviewKey::test_fingerprint(seed),
            TimelineTime::new(7, 24).expect("time"),
            Resolution { width: 1920, height: 1080 },
            PreviewSourceColorContract::automatic(ColorSpace::Rec709, DecodedVideoRange::Limited),
        )
    }

    #[test]
    fn execution_backend_does_not_rotate_persistent_source_identity() {
        let cpu = media_key(7);
        let mut gpu = cpu.clone();
        gpu.preparation_intent = mondrian_renderer::RenderInputTransform::to_working_gpu(
            WorkingColorSpace::LinearRec709,
            false,
            ColorEngine::mondrian_standard(),
        )
        .into();

        assert_eq!(
            canonical_media_source_fingerprint(&cpu).expect("CPU identity"),
            canonical_media_source_fingerprint(&gpu).expect("GPU identity")
        );
    }

    #[test]
    fn source_revision_rotates_persistent_source_identity() {
        assert_ne!(
            canonical_media_source_fingerprint(&media_key(11)).expect("first identity"),
            canonical_media_source_fingerprint(&media_key(12)).expect("second identity")
        );
    }

    #[test]
    fn original_picture_evidence_rotates_cache_identity_without_changing_proxy_decode() {
        let proxy = media_key(13);
        let picture = PreviewPictureSource {
            fingerprint: MediaPreviewKey::test_fingerprint(17),
            video_stream_index: 7,
            extent: Some(mondrian_timeline::PictureSourceExtent::TimelineRange(
                mondrian_core::TimelineTimeRange::new(
                    TimelineTime::ZERO,
                    TimelineTime::new(1, 3).unwrap(),
                )
                .unwrap(),
            )),
        };
        let mut exact = proxy.clone();
        exact.original_picture = Some(picture);
        let expected = canonical_media_source_fingerprint(&exact).unwrap();
        for original_picture in [
            None,
            Some(PreviewPictureSource { extent: None, ..picture }),
            Some(PreviewPictureSource {
                extent: Some(mondrian_timeline::PictureSourceExtent::Still),
                ..picture
            }),
            Some(PreviewPictureSource {
                extent: Some(mondrian_timeline::PictureSourceExtent::TimelineRange(
                    mondrian_core::TimelineTimeRange::new(
                        TimelineTime::ZERO,
                        TimelineTime::new(2, 3).unwrap(),
                    )
                    .unwrap(),
                )),
                ..picture
            }),
            Some(PreviewPictureSource { video_stream_index: 8, ..picture }),
            Some(PreviewPictureSource {
                fingerprint: MediaPreviewKey::test_fingerprint(18),
                ..picture
            }),
        ] {
            let mut changed = proxy.clone();
            changed.original_picture = original_picture;
            assert_eq!(changed.decode, exact.decode);
            assert_ne!(changed, exact);
            assert_ne!(
                canonical_media_source_fingerprint(&changed).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn representation_projection_normalizes_provider_but_preserves_quality() {
        assert_eq!(
            canonical_representation(PreviewDecodeRepresentation::NativeCpu),
            canonical_representation(PreviewDecodeRepresentation::NativeSurface)
        );
        assert_eq!(
            canonical_representation(PreviewDecodeRepresentation::CompactCpuYuv),
            CanonicalRepresentation::Full
        );
        let divisor = NonZeroU32::new(2).expect("nonzero");
        assert_eq!(
            canonical_representation(PreviewDecodeRepresentation::Reduced { divisor }),
            canonical_representation(PreviewDecodeRepresentation::ReducedCompactCpuYuv { divisor })
        );
        assert_ne!(
            canonical_representation(PreviewDecodeRepresentation::NativeCpu),
            canonical_representation(PreviewDecodeRepresentation::Reduced { divisor })
        );
    }
}
