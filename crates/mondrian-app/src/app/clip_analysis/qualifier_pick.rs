//! Viewer point requests carry coordinates, never an RGB measurement. Only the
//! analysis owner may publish a sampled value, through normal parameter writes.

use super::{
    failure, AnalysisMediaInput, AppState, ClipId, EffectId, EffectType,
    ExecutionCancellationToken, JoinHandle, Result, SequenceId,
};
use crate::app::{
    ui_actions::{
        visual_effect_set_parameter_value_action, ParameterValueWrite,
        VisualEffectSetParameterValuePayload,
    },
    AppMessage,
};
use mondrian_core::{
    automation::{QualifierSample, QualifierSampleOperation, QualifierSampleSet},
    PropertyValue, TimelineTime,
};
use mondrian_editor_state::AuthoringSessionId;
use mondrian_effects::qualifier_keyer::sampling::{Band, HueRange, RangeEdit, Selection};
use mondrian_renderer::effect_sampling::{EffectInputProbe, ProbeMedia};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Weak};

pub(crate) const ACTION: &str = "viewer_qualifier_sample";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Target {
    session: AuthoringSessionId,
    generation: u64,
    sequence: SequenceId,
    clip: ClipId,
    effect: EffectId,
    pub(crate) three_d: bool,
    time: TimelineTime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Operation {
    Replace,
    Include,
    Exclude,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pick {
    pub(crate) target: Target,
    pub(crate) position: [f32; 2],
    pub(crate) end: [f32; 2],
    pub(crate) operation: Operation,
}

pub(super) struct SampleJob {
    pub(super) cancellation: ExecutionCancellationToken,
    pub(super) worker: JoinHandle<std::result::Result<Vec<[f32; 3]>, String>>,
    pick: Pick,
    publication: crate::app::StatusPublicationId,
    library: Option<(Weak<mondrian_assets::AssetLibrary>, u64)>,
}

impl AppState {
    pub(crate) fn qualifier_pick_target(&self) -> Option<Target> {
        if self.is_playing() || self.project_lifecycle_blocks_actions() {
            return None;
        }
        let selected = self.primary_selected_effect()?;
        let sequence = self.active_sequence()?;
        let track =
            sequence.video_tracks.iter().find(|track| track.id == selected.clip.track_id)?;
        let clip = track.clips.iter().find(|clip| clip.id == selected.clip.clip_id)?;
        let time = self.current_timeline_time().ok()?.unwrap_or(sequence.playhead);
        if track.is_locked
            || track.is_muted
            || !track.is_visible
            || clip.is_disabled
            || !clip.contains(time).ok()?
            || !(clip.is_solid_color() || clip.media_asset_id().is_some())
        {
            return None;
        }
        let effect = clip.effects.iter().find(|effect| {
            effect.id == selected.effect_id
                && effect.is_enabled
                && effect.effect_type == EffectType::Qualifier
        })?;
        let author = clip.timeline_to_clip_time(time).ok()?;
        let parameter = |key| EffectType::Qualifier.parameter_id(key).ok();
        let three_d = match effect.evaluate_enum_parameter(&parameter("mode")?, author)?.as_str() {
            "three_dimensional" => true,
            "hsl"
                if ["use_hue", "use_saturation", "use_luminance"].into_iter().any(|key| {
                    parameter(key).and_then(|id| effect.evaluate_parameter(&id, author))
                        == Some(PropertyValue::Bool(true))
                }) =>
            {
                false
            }
            _ => return None,
        };
        Some(Target {
            session: self.authoring_session_id()?,
            generation: self.project_author_generation(),
            sequence: sequence.id,
            clip: clip.id,
            effect: effect.id,
            three_d,
            time,
        })
    }

    pub(crate) fn start_qualifier_pick(&mut self, pick: Pick) -> Result<()> {
        if !self.can_start_clip_analysis()
            || self.qualifier_pick_target() != Some(pick.target)
            || (pick.target.three_d && pick.position != pick.end)
            || !pick.position.iter().chain(&pick.end).all(|v| (0.0..1.0).contains(v))
        {
            return Err(failure("unavailable qualifier target"));
        }
        let sequence = self.active_sequence().ok_or_else(|| failure("missing sequence"))?;
        let clip = sequence.find_clip(pick.target.clip).ok_or_else(|| failure("missing clip"))?;
        let library = self.asset_library_handle();
        let library_revision = library
            .as_ref()
            .map(|db| db.database_revision().map(|revision| (Arc::downgrade(db), revision)))
            .transpose()
            .map_err(failure)?;
        let color = sequence
            .settings
            .root_program_color_context(self.project_color_environment())
            .map_err(failure)?
            .media_input(sequence.settings.color.input.auto_tone_map_media);
        let media = if clip.is_solid_color() {
            None
        } else {
            let source = self.tracking_media_source(clip, &color).map_err(failure)?;
            Some(ProbeMedia {
                input: AnalysisMediaInput {
                    source: source.source,
                    color: source.color,
                    alpha: source.alpha,
                    engine: color.engine.clone(),
                    working_space: color.working_color_space,
                    tone_map: color.input_tone_map,
                },
                picture: source.picture.map_err(failure)?,
                path: source.path,
            })
        };
        let resources = self.execution_resource_decision();
        let mut policy = resources.export.resource_policy;
        policy.effect_working_bytes = policy
            .effect_working_bytes
            .min(resources.preview.effect_cache.max_working_bytes);
        let request = EffectInputProbe {
            clip: pick.target.clip,
            effect: pick.target.effect,
            sequence_time: pick.target.time,
            position: pick.position,
            media,
            color,
            grant: resources.preview.cpu_composite_working_set,
        };
        // AuthoringList is copy-on-write. The background worker takes only
        // the reachable immutable programs if the prefix needs other sources.
        let sequences = self
            .authoring
            .as_ref()
            .ok_or_else(|| failure("missing project"))?
            .document()
            .sequences
            .sequences
            .clone();
        let environment = self.project_color_environment().clone();
        let cancellation = ExecutionCancellationToken::new();
        let token = cancellation.clone();
        let worker = std::thread::Builder::new()
            .name("mondrian-qualifier-sample".into())
            .spawn(move || {
                let owner = sequences
                    .iter()
                    .find(|s| s.id == pick.target.sequence)
                    .ok_or("missing probe sequence")?;
                request.sample_segment_with(owner, &token, pick.end, |input| {
                    mondrian_export::queue::render_probe_input(
                        input,
                        sequences.as_slice(),
                        &environment,
                        policy,
                        pick.target.generation,
                        |ids, sound| {
                            let demands =
                                ids.iter().copied().map(|id| (id, Default::default())).collect();
                            crate::app::exporting::resolve_offline_picture_sources(
                                library.as_deref(),
                                &demands,
                                sound,
                            )
                        },
                    )
                })
            })
            .map_err(failure)?;
        self.set_status_hint(AppMessage::new("viewer-qualifier-sampling"), false);
        self.clip_analysis.sample = Some(SampleJob {
            cancellation,
            worker,
            pick,
            publication: self.status_publication_id(),
            library: library_revision,
        });
        Ok(())
    }

    pub(super) fn poll_qualifier_pick(&mut self) -> bool {
        let Some(job) = self.clip_analysis.sample.as_ref() else {
            return false;
        };
        let stale = self.qualifier_pick_target() != Some(job.pick.target);
        if stale {
            job.cancellation.cancel();
        }
        if !job.worker.is_finished() {
            return false;
        }
        let job = self.clip_analysis.sample.take().expect("polled sample");
        if self.status_publication_id() == job.publication {
            self.clear_status_hint();
        }
        let result = job.worker.join().unwrap_or_else(|_| Err("sampling worker terminated".into()));
        if stale || job.cancellation.is_canceled() {
            return true;
        }
        // An Asset mutation can rotate physical bindings independently of
        // author generation. Check the original connection once at publication.
        if let Some((original, revision)) = job.library {
            let current = self.asset_library_handle();
            if !current.is_some_and(|db| {
                original.ptr_eq(&Arc::downgrade(&db))
                    && db.database_revision().ok() == Some(revision)
            }) {
                self.set_status_hint(
                    AppMessage::new("viewer-qualifier-failed")
                        .with_text("err", "asset library changed during sampling"),
                    true,
                );
                return true;
            }
        }
        if let Err(error) = result
            .and_then(|rgb| self.publish_qualifier_pick(job.pick, &rgb).map_err(|e| e.to_string()))
        {
            self.set_status_hint(
                AppMessage::new("viewer-qualifier-failed").with_text("err", error),
                true,
            );
        }
        true
    }

    fn publish_qualifier_pick(&mut self, pick: Pick, colors: &[[f32; 3]]) -> Result<()> {
        if self.qualifier_pick_target() != Some(pick.target) {
            return Err(failure("stale sample"));
        }
        let clip = self
            .active_sequence()
            .and_then(|s| s.find_clip(pick.target.clip))
            .ok_or_else(|| failure("missing clip"))?;
        let effect = clip
            .effects
            .iter()
            .find(|effect| effect.id == pick.target.effect)
            .ok_or_else(|| failure("missing effect"))?;
        let author = clip.timeline_to_clip_time(pick.target.time)?;
        if !pick.target.three_d {
            let space = self
                .active_sequence()
                .ok_or_else(|| failure("missing sequence"))?
                .settings
                .root_program_color_context(self.project_color_environment())
                .map_err(failure)?
                .working_color_space();
            let writes = hsl_writes(effect, author, colors, space, pick.operation)?;
            if !writes.is_empty() {
                self.set_effect_parameter_values_described(
                    clip.id,
                    effect.id,
                    &writes,
                    "采样键控范围",
                )?;
            }
            return Ok(());
        }
        let [rgb] = colors else {
            return Err(failure("3D selection requires a single sample"));
        };
        let id = EffectType::Qualifier.parameter_id("samples").map_err(failure)?;
        let Some(PropertyValue::QualifierSamples(existing)) =
            effect.evaluate_parameter(&id, author)
        else {
            return Err(failure("invalid sample list"));
        };
        let mut samples = if pick.operation == Operation::Replace {
            Vec::new()
        } else {
            existing.samples().to_vec()
        };
        let op = if pick.operation == Operation::Exclude {
            QualifierSampleOperation::Exclude
        } else {
            QualifierSampleOperation::Include
        };
        samples.push(QualifierSample::new(*rgb, op));
        let value =
            PropertyValue::QualifierSamples(QualifierSampleSet::new(samples).map_err(failure)?);
        let parameter = effect
            .properties
            .unique_address_for_parameter_id(&id)
            .ok_or_else(|| failure("missing sample property"))?;
        self.dispatch_action(visual_effect_set_parameter_value_action(
            VisualEffectSetParameterValuePayload {
                clip_id: clip.id,
                effect_id: effect.id,
                write: ParameterValueWrite::Value { parameter, value },
            },
        ))?;
        Ok(())
    }
}

fn hsl_writes(
    effect: &mondrian_effects::EffectNode,
    author: TimelineTime,
    colors: &[[f32; 3]],
    space: mondrian_core::WorkingColorSpace,
    operation: Operation,
) -> Result<Vec<ParameterValueWrite>> {
    let read = |key: &str| {
        EffectType::Qualifier
            .parameter_id(key)
            .ok()
            .and_then(|id| effect.evaluate_parameter(&id, author))
    };
    let enabled = |key: &str| read(key) == Some(PropertyValue::Bool(true));
    let number = |key: &str| match read(key) {
        Some(PropertyValue::Float(value)) if value.is_finite() => Ok(value),
        _ => Err(failure(format!("invalid selection parameter {key}"))),
    };
    let band = |key: &str, low: &str, high: &str, softness: &str| -> Result<Option<Band>> {
        if !enabled(key) {
            return Ok(None);
        }
        Ok(Some(Band {
            low: number(low)?,
            high: number(high)?,
            softness: number(softness)?,
        }))
    };
    let selection = Selection {
        hue: if enabled("use_hue") {
            Some(HueRange {
                center: number("hue_center")?,
                width: number("hue_width")?,
                softness: number("hue_softness")?,
            })
        } else {
            None
        },
        saturation: band(
            "use_saturation",
            "saturation_low",
            "saturation_high",
            "saturation_softness",
        )?,
        luminance: band(
            "use_luminance",
            "luminance_low",
            "luminance_high",
            "luminance_softness",
        )?,
    };
    let mode = match operation {
        Operation::Replace => RangeEdit::Replace,
        Operation::Include => RangeEdit::Include,
        Operation::Exclude => RangeEdit::Exclude,
    };
    let updated = selection.edited(mode, colors, space).map_err(failure)?;
    let mut writes = Vec::new();
    let mut write = |key: &str, value: f32| -> Result<()> {
        if number(key)? == value {
            return Ok(());
        }
        let id = EffectType::Qualifier.parameter_id(key).map_err(failure)?;
        let parameter = effect
            .properties
            .unique_address_for_parameter_id(&id)
            .ok_or_else(|| failure("missing selection property"))?;
        writes.push(ParameterValueWrite::Value { parameter, value: PropertyValue::Float(value) });
        Ok(())
    };
    if let Some(hue) = updated.hue {
        write("hue_center", hue.center)?;
        write("hue_width", hue.width)?;
    }
    if let Some(s) = updated.saturation {
        write("saturation_low", s.low)?;
        write("saturation_high", s.high)?;
    }
    if let Some(l) = updated.luminance {
        write("luminance_low", l.low)?;
        write("luminance_high", l.high)?;
    }
    Ok(writes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::{AssetId, Color};
    use mondrian_timeline::{Clip, Sequence};

    fn fixture(three_d: bool) -> (AppState, Pick) {
        let mut state = AppState::new();
        let mut sequence = Sequence::new("Sampling");
        let mut clip = Clip::new_solid_color(
            AssetId::new(),
            Color { r: 0., g: 0., b: 1., a: 1. },
            TimelineTime::ZERO,
            TimelineTime::new(1, 1).unwrap(),
        )
        .unwrap();
        let mut effect = mondrian_effects::instantiate_effect_node(EffectType::Qualifier).unwrap();
        if three_d {
            effect
                .set_static_value_by_parameter(
                    &EffectType::Qualifier.parameter_id("mode").unwrap(),
                    PropertyValue::Enum("three_dimensional".into()),
                )
                .unwrap();
        }
        let (clip_id, effect_id) = (clip.id, effect.id);
        clip.add_effect_node(effect);
        sequence.video_tracks[0].add_clip(clip).unwrap();
        state.test_set_sequence(Some(sequence));
        state.select_effect_by_id(clip_id, effect_id).unwrap();
        let pick = Pick {
            target: state.qualifier_pick_target().unwrap(),
            position: [0.5; 2],
            end: [0.5; 2],
            operation: Operation::Replace,
        };
        (state, pick)
    }

    fn value(state: &AppState, pick: Pick, key: &str) -> PropertyValue {
        state
            .active_sequence()
            .unwrap()
            .find_clip(pick.target.clip)
            .unwrap()
            .effects
            .iter()
            .find(|effect| effect.id == pick.target.effect)
            .unwrap()
            .evaluate_parameter(
                &EffectType::Qualifier.parameter_id(key).unwrap(),
                TimelineTime::ZERO,
            )
            .unwrap()
    }

    #[test]
    fn qualifier_pick_worker_uses_a_clip_matte_before_the_key_and_ignores_later_effects() {
        let mut state = AppState::new();
        let mut sequence = Sequence::new("Auxiliary probe");
        sequence.settings.resolution = mondrian_core::Resolution { width: 16, height: 16 };
        let solid = |color| {
            Clip::new_solid_color(AssetId::new(), color, TimelineTime::ZERO, TimelineTime::ONE)
                .unwrap()
        };
        let source = solid(Color::WHITE);
        let mut matte = mondrian_effects::instantiate_effect_node(EffectType::SetMatte).unwrap();
        matte
            .set_static_value_by_parameter(
                &EffectType::SetMatte.parameter_id("matte_source").unwrap(),
                PropertyValue::VisualSource(mondrian_core::VisualSourceReference::Clip {
                    clip_id: source.id,
                    retime: Default::default(),
                }),
            )
            .unwrap();
        let mut clip = solid(Color { r: 0., g: 0., b: 1., a: 1. });
        clip.add_effect_node(matte);
        clip.add_effect_node(
            mondrian_effects::instantiate_effect_node(EffectType::Invert).unwrap(),
        );
        let key = mondrian_effects::instantiate_effect_node(EffectType::Qualifier).unwrap();
        let (clip_id, effect_id) = (clip.id, key.id);
        clip.add_effect_node(key);
        clip.add_effect_node(
            mondrian_effects::instantiate_effect_node(EffectType::Invert).unwrap(),
        );
        sequence.video_tracks[0].add_clip(source).unwrap();
        sequence.video_tracks[1].add_clip(clip).unwrap();
        state.test_set_sequence(Some(sequence));
        state.select_effect_by_id(clip_id, effect_id).unwrap();
        let pick = Pick {
            target: state.qualifier_pick_target().unwrap(),
            position: [0.5; 2],
            end: [0.5; 2],
            operation: Operation::Replace,
        };
        let before = value(&state, pick, "hue_center");
        state.start_qualifier_pick(pick).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !state.poll_clip_analysis() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(value(&state, pick, "hue_center"), PropertyValue::Float(60.));
        assert!(state.undo_timeline().unwrap());
        assert_eq!(value(&state, pick, "hue_center"), before);
    }

    #[test]
    fn qualifier_pick_worker_samples_blue_before_the_key_and_rejects_stale_writes() {
        let (mut state, pick) = fixture(false);
        let initial = value(&state, pick, "hue_center");
        state.start_qualifier_pick(pick).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !state.poll_clip_analysis() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(
            value(&state, pick, "hue_center"),
            PropertyValue::Float(240.)
        );
        assert!(state.publish_qualifier_pick(pick, &[[1., 0., 0.]]).is_err());
        assert!(state.undo_timeline().unwrap());
        assert_eq!(value(&state, pick, "hue_center"), initial);
    }

    #[test]
    fn qualifier_pick_segment_commits_one_range_edit_and_preserves_softness() {
        let (mut state, mut pick) = fixture(false);
        let keys = [
            "hue_center",
            "hue_width",
            "saturation_low",
            "saturation_high",
            "luminance_low",
            "luminance_high",
        ];
        let initial = keys.map(|key| value(&state, pick, key));
        let feather = value(&state, pick, "hue_softness");
        state.publish_qualifier_pick(pick, &[[1., 0.1, 0.], [1., 0., 0.1]]).unwrap();
        let red = keys.map(|key| value(&state, pick, key));
        assert!(matches!(red[1], PropertyValue::Float(width) if width<40.));
        assert_ne!(red[2], initial[2]);
        assert_ne!(red[5], initial[5]);
        assert_eq!(value(&state, pick, "hue_softness"), feather);
        pick.target = state.qualifier_pick_target().unwrap();
        pick.operation = Operation::Include;
        state.publish_qualifier_pick(pick, &[[0., 1., 0.]]).unwrap();
        assert!(matches!(value(&state,pick,"hue_width"),PropertyValue::Float(width) if width>120.));
        assert!(state.undo_timeline().unwrap());
        assert_eq!(keys.map(|key| value(&state, pick, key)), red);
        assert!(state.undo_timeline().unwrap());
        assert_eq!(keys.map(|key| value(&state, pick, key)), initial);
    }

    #[test]
    fn qualifier_pick_replaces_and_excludes_without_clamping_unrepresentable_samples() {
        let (mut state, mut pick) = fixture(true);
        assert!(state.publish_qualifier_pick(pick, &[[2., 1., 1.]]).is_err());
        state.publish_qualifier_pick(pick, &[[0., 0., 1.]]).unwrap();
        pick.target = state.qualifier_pick_target().unwrap();
        pick.operation = Operation::Exclude;
        state.publish_qualifier_pick(pick, &[[0., 1., 0.]]).unwrap();
        let PropertyValue::QualifierSamples(set) = value(&state, pick, "samples") else {
            panic!("missing samples")
        };
        assert_eq!(
            set.samples(),
            &[
                QualifierSample::new([0., 0., 1.], QualifierSampleOperation::Include),
                QualifierSample::new([0., 1., 0.], QualifierSampleOperation::Exclude),
            ]
        );
    }
}
