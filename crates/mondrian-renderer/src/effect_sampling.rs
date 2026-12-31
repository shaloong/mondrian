//! Offline point probes on a certified Clip stage's input raster. No display
//! transform, downstream effects, Clip matte or other composited layer enters
//! the measurement. Independent frames use the direct source path. A host
//! owning a complete frame adapter can resolve historical and multi-input
//! prefixes from the same certified program.

use crate::{
    clip_motion::AnalysisMediaInput,
    media_analysis::{analysis_request, source_sample},
    PreparedVisualProgramCache, RenderCpuColorExecutionSession, TimelineCompositeScratch,
    TimelineCpuWorkingSetGrant, TimelineEffectColorRuntime,
};
use mondrian_core::{
    timeline_data::{TimelineClipEndpointContext, TimelineClipExecutionRef},
    ClipId, EffectId, ExecutionCancellationToken, ImageSampling, MediaFileFingerprint, Rational,
    ResolvedPictureGeometry, TimelineTime, VisualSourceRetime,
};
use mondrian_effects::{EffectProcessorControl, EffectProcessorStopReason};
use mondrian_media::PreviewDecodeSessionContext;
use mondrian_timeline::{sequence::MediaInputColorContext, Sequence};
use std::path::PathBuf;
use std::sync::Arc;

/// Immutable original source and interpretation for a file-backed Clip.
pub struct ProbeMedia {
    pub input: AnalysisMediaInput,
    pub picture: ResolvedPictureGeometry,
    pub path: PathBuf,
}

/// Owned by the cancellable Clip analysis worker. Coordinates refer to the
/// original encoded grid before applying display orientation or placement.
pub struct EffectInputProbe {
    pub clip: ClipId,
    pub effect: EffectId,
    pub sequence_time: TimelineTime,
    pub position: [f32; 2],
    pub media: Option<ProbeMedia>,
    pub color: MediaInputColorContext,
    pub grant: TimelineCpuWorkingSetGrant,
}

/// A certified prefix needing host-owned sources. The host receives the
/// exact same prepared program, grid, media evidence and cancellation that
/// passed the direct path's admission.
pub struct PreparedProbeInput<'a> {
    /// Unmodified owner sequence.
    pub sequence: &'a Sequence,
    /// Consumer, original media and working-set authority.
    pub request: &'a EffectInputProbe,
    /// Exact, source-local stage to materialize.
    pub input: &'a crate::PreparedClipEffectInputSample,
    /// Original encoded grid before display orientation.
    pub raster: mondrian_core::Resolution,
    /// Cancellation shared with the analysis owner.
    pub cancellation: &'a ExecutionCancellationToken,
    program: Arc<crate::PreparedVisualProgram>,
}

impl PreparedProbeInput<'_> {
    /// Freeze the selected stage's dependencies without asking the selected
    /// effect, any downstream effect or unrelated layers for pictures.
    pub fn dependencies(
        &self,
        sequences: &[Sequence],
    ) -> Result<crate::PreparedVisualRangeClosure, String> {
        let mut cache = PreparedVisualProgramCache::new(sequences.len().max(1));
        cache.bind_project_color_engine(&self.request.color.engine);
        crate::prepared_visual_range_closure::prepare_stage_input_range(
            self.sequence,
            sequences,
            self.request.sequence_time,
            self.input,
            |sequence| {
                if self.cancellation.is_canceled() {
                    return Err("sampling canceled".into());
                }
                let program = if sequence.id == self.sequence.id {
                    Arc::clone(&self.program)
                } else {
                    cache.prepare(sequence).map_err(|e| e.to_string())?
                };
                crate::PreparedVisualProgramBinding::checked(sequence, program)
                    .map_err(|e| e.to_string())
            },
        )
        .map_err(|e| e.to_string())
    }
}

impl EffectInputProbe {
    /// Decode one full-resolution original and evaluate the entering value.
    pub fn sample(
        &self,
        sequence: &Sequence,
        token: &ExecutionCancellationToken,
    ) -> Result<[f32; 3], String> {
        self.sample_segment(sequence, token, self.position)?
            .into_iter()
            .next()
            .ok_or("empty probe".into())
    }

    /// Sample both endpoints and up to 254 regularly spaced interior pixels
    /// from a single prefix evaluation, independent of pointer event cadence.
    pub fn sample_segment(
        &self,
        sequence: &Sequence,
        token: &ExecutionCancellationToken,
        end: [f32; 2],
    ) -> Result<Vec<[f32; 3]>, String> {
        self.sample_segment_with(sequence, token, end, |_| {
            Err("the effect input needs a frame source adapter".into())
        })
    }

    /// Delegate only prefixes requiring additional picture sources. Both
    /// routes share identity checks, pixel addressing and alpha handling.
    pub fn sample_segment_with(
        &self,
        sequence: &Sequence,
        token: &ExecutionCancellationToken,
        end: [f32; 2],
        render: impl FnOnce(PreparedProbeInput<'_>) -> Result<crate::CpuColorFrame, String>,
    ) -> Result<Vec<[f32; 3]>, String> {
        if token.is_canceled() || !self.position.iter().chain(&end).all(|v| (0.0..1.0).contains(v))
        {
            return Err("unavailable sample position".into());
        }
        let clip = sequence.find_clip(self.clip).ok_or("missing Clip")?;
        let clip_time =
            clip.timeline_to_clip_time(self.sequence_time).map_err(|e| e.to_string())?;
        let placement = TimelineClipExecutionRef {
            sequence_id: sequence.id,
            sequence_revision: sequence.revision,
            clip_id: self.clip,
            clip_time,
            endpoint: TimelineClipEndpointContext::Ordinary,
        };
        let mut programs = PreparedVisualProgramCache::new(1);
        programs.bind_project_color_engine(&self.color.engine);
        let program = programs.prepare(sequence).map_err(|e| e.to_string())?;
        let effects = program.clip_effect_program(placement).map_err(|e| e.to_string())?;
        let stage = effects.stack_stage(self.effect).ok_or("unavailable effect stage")?;
        let input = program
            .prepare_clip_effect_input_sample(
                placement,
                stage,
                VisualSourceRetime::default(),
                sequence.time_base(),
            )
            .map_err(|e| e.to_string())?
            .ok_or("missing source sample")?;
        let graph = input.graph();
        if input.sample().placement().clip_time != clip_time {
            return Err("the effect input changed sample time".into());
        }
        if graph.requires_processor_input_service() {
            return Err("the effect input requires a processor source service".into());
        }
        let (raster, par) = if let Some(media) = &self.media {
            (
                media.picture.encoded_resolution(),
                media.picture.sample_aspect_ratio(),
            )
        } else {
            (
                sequence.settings.resolution,
                sequence
                    .settings
                    .pixel_aspect_ratio
                    .exact_ratio()
                    .ok_or("unknown pixel aspect")?,
            )
        };
        let sampling =
            ImageSampling::new(par, [Rational::new(1, 1); 2]).map_err(|e| e.to_string())?;
        let required = u64::from(raster.width)
            .checked_mul(u64::from(raster.height))
            .and_then(|n| n.checked_mul(16))
            .ok_or("invalid source size")?;
        if required > self.grant.max_active_bytes || token.is_canceled() {
            return Err("source unavailable within sampling budget".into());
        }
        let space = self.color.working_color_space;
        if let Some(media) = &self.media {
            let path = &media.path;
            let media = &media.input;
            if Some(media.source.asset) != clip.media_asset_id()
                || media.working_space != space
                || media.engine != self.color.engine
                || media.tone_map != self.color.input_tone_map
                || MediaFileFingerprint::capture(path) != media.source.media
            {
                return Err("media interpretation or revision changed".into());
            }
        } else if !clip.is_solid_color() {
            return Err("missing original source interpretation".into());
        }
        let frame = if graph.requires_primary_temporal_execution()
            || graph.grain_calibration_requests().next().is_some()
            || !graph.auxiliary_inputs().is_empty()
        {
            render(PreparedProbeInput {
                sequence,
                request: self,
                input: &input,
                raster,
                cancellation: token,
                program,
            })?
        } else {
            let mut scratch = TimelineCompositeScratch::default();
            scratch.reconfigure_cpu_working_set(self.grant);
            let mut check = || token.is_canceled().then_some(EffectProcessorStopReason::Canceled);
            let mut control = EffectProcessorControl::new(&mut check);
            let source = if let Some(media) = &self.media {
                let path = &media.path;
                let media = &media.input;
                let sample = source_sample(clip, self.sequence_time).map_err(|e| e.to_string())?;
                let request = analysis_request(path, media.source, sample, media.color, None);
                media
                    .decode_working(
                        request,
                        clip_time,
                        sampling,
                        &mut PreviewDecodeSessionContext::new(),
                        &mut RenderCpuColorExecutionSession::default(),
                        token,
                    )
                    .map_err(|e| e.to_string())?
            } else {
                let color = clip.content.solid_color().ok_or("unsupported Clip source")?;
                scratch
                    .materialize_effect_input_solid(raster, sampling, color, space, &mut control)
                    .map_err(|e| e.to_string())?
            };
            scratch
                .execute_clip_effect_input(
                    &source,
                    graph,
                    input.frame_seed(),
                    clip.transform.evaluate_affine(clip_time),
                    TimelineEffectColorRuntime::new(&self.color.engine, space, sampling),
                    &mut control,
                )
                .map_err(|e| e.to_string())?
        };
        if self.media.as_ref().is_some_and(|media| {
            MediaFileFingerprint::capture(&media.path) != media.input.source.media
        }) {
            return Err("source changed during sampling".into());
        }
        let pixels = frame.rgba_f32();
        if pixels.width != raster.width
            || pixels.height != raster.height
            || pixels.color_space != space
        {
            return Err("effect input changed raster geometry or working space".into());
        }
        let grid = |[x, y]: [f32; 2]| {
            [
                (f64::from(x) * f64::from(pixels.width)) as usize,
                (f64::from(y) * f64::from(pixels.height)) as usize,
            ]
        };
        let [x0, y0] = grid(self.position);
        let [x1, y1] = grid(end);
        let steps = x0.abs_diff(x1).max(y0.abs_diff(y1)).min(255);
        let mut colors = Vec::with_capacity(steps + 1);
        for index in 0..=steps {
            if token.is_canceled() {
                return Err("sampling canceled".into());
            }
            let interpolate = |a: usize, b: usize| {
                if steps == 0 {
                    a
                } else {
                    ((a as u64 * (steps - index) as u64
                        + b as u64 * index as u64
                        + steps as u64 / 2)
                        / steps as u64) as usize
                }
            };
            let (x, y) = (interpolate(x0, x1), interpolate(y0, y1));
            let &[r, g, b, a] =
                pixels.data.get(y * pixels.width as usize + x).ok_or("missing sample")?;
            if !a.is_finite() {
                return Err("invalid source coverage".into());
            }
            if a <= 0. {
                continue;
            }
            let color = if pixels.alpha.is_premultiplied() {
                [r / a, g / a, b / a]
            } else {
                [r, g, b]
            };
            if !color.into_iter().all(f32::is_finite) {
                return Err("nonfinite input pixel".into());
            }
            colors.push(color);
        }
        if colors.is_empty() {
            return Err("transparent input pixel".into());
        }
        Ok(colors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::{AssetId, Color};
    use mondrian_effects::{instantiate_effect_node, EffectType};
    use mondrian_timeline::Clip;

    #[test]
    fn qualifier_probe_decodes_original_media_and_observes_only_the_upstream_invert() {
        use mondrian_core::{timeline_data::AlphaInterpretation, ColorSpace, Resolution};
        use mondrian_effects::tracking::AnalysisSource;
        use mondrian_media::{DecodedVideoRangeContract, PreviewSourceColorContract};

        let dir = tempfile::tempdir().unwrap();
        let (path, [width, height]) = crate::media_analysis::translation_fixture(dir.path());
        let mut sequence = Sequence::new("Media picker");
        sequence.settings.frame_rate = Rational::new(10, 1);
        let mut clip = Clip::new(
            AssetId::new(),
            TimelineTime::ZERO,
            TimelineTime::new(4, 10).unwrap(),
        )
        .unwrap();
        let invert = instantiate_effect_node(EffectType::Invert).unwrap();
        let original = invert.id;
        clip.add_effect_node(invert);
        let effect = instantiate_effect_node(EffectType::Qualifier).unwrap();
        let id = effect.id;
        clip.add_effect_node(effect);
        clip.add_effect_node(instantiate_effect_node(EffectType::Invert).unwrap());
        let color = sequence
            .settings
            .root_program_color_context(&Default::default())
            .unwrap()
            .media_input(false);
        let media = ProbeMedia {
            input: AnalysisMediaInput {
                source: AnalysisSource {
                    asset: clip.media_asset_id().unwrap(),
                    video_stream: 0,
                    media: MediaFileFingerprint::capture(&path),
                },
                color: PreviewSourceColorContract::new(
                    ColorSpace::Rec709,
                    DecodedVideoRangeContract::OverrideLimited,
                ),
                alpha: AlphaInterpretation::Auto,
                engine: color.engine.clone(),
                working_space: color.working_color_space,
                tone_map: false,
            },
            path,
            picture: ResolvedPictureGeometry::square(Resolution { width, height }).unwrap(),
        };
        let probe = EffectInputProbe {
            clip: clip.id,
            effect: id,
            sequence_time: TimelineTime::new(1, 10).unwrap(),
            position: [0.25, 0.75],
            media: Some(media),
            color,
            grant: TimelineCpuWorkingSetGrant::unbounded(),
        };
        sequence.video_tracks[0].add_clip(clip).unwrap();
        let token = ExecutionCancellationToken::new();
        let after = probe.sample(&sequence, &token).unwrap();
        let segment = probe.sample_segment(&sequence, &token, [0.75, 0.25]).unwrap();
        assert!(segment.len() > 1 && segment.len() <= 256);
        assert_eq!(segment[0], after);
        assert!(probe.sample_segment(&sequence, &token, [1., 0.25]).is_err());
        sequence.video_tracks[0].clips[0].set_effect_enabled(original, false).unwrap();
        let before = probe.sample(&sequence, &token).unwrap();
        for (inverted, plain) in after.into_iter().zip(before) {
            assert!((inverted + plain - 1.).abs() < 1e-5, "{inverted} {plain}");
        }
        assert_ne!(before, after);
    }

    #[test]
    fn qualifier_probe_measures_the_named_stage_before_matte_and_downstream_color() {
        let mut sequence = Sequence::new("Input probe");
        let mut clip = Clip::new_solid_color(
            AssetId::new(),
            Color::BLACK,
            TimelineTime::ZERO,
            TimelineTime::new(1, 1).unwrap(),
        )
        .unwrap();
        let mut disabled = instantiate_effect_node(EffectType::Invert).unwrap();
        disabled.is_enabled = false;
        clip.add_effect_node(disabled);
        clip.add_effect_node(instantiate_effect_node(EffectType::Invert).unwrap());
        let effect = instantiate_effect_node(EffectType::Qualifier).unwrap();
        let id = effect.id;
        clip.add_effect_node(effect);
        clip.add_effect_node(instantiate_effect_node(EffectType::Invert).unwrap());
        let clip_id = clip.id;
        sequence.video_tracks[0].add_clip(clip).unwrap();
        let color = sequence
            .settings
            .root_program_color_context(&Default::default())
            .unwrap()
            .media_input(false);
        let mut probe = EffectInputProbe {
            clip: clip_id,
            effect: id,
            sequence_time: TimelineTime::ZERO,
            position: [0.5; 2],
            media: None,
            color,
            grant: TimelineCpuWorkingSetGrant::unbounded(),
        };
        let token = ExecutionCancellationToken::new();
        let rgb = probe
            .sample_segment_with(&sequence, &token, probe.position, |_| {
                panic!("an independent input must not open an offline session")
            })
            .unwrap()[0];
        assert!(rgb.iter().all(|v| (*v - 1.).abs() < 1e-5), "{rgb:?}");
        probe.position[0] = 1.;
        assert!(probe.sample(&sequence, &token).is_err());
        probe.position = [0.; 2];
        probe.grant.max_active_bytes = 1;
        assert!(probe.sample(&sequence, &token).is_err());
        token.cancel();
        assert!(probe.sample(&sequence, &token).is_err());
    }
}
