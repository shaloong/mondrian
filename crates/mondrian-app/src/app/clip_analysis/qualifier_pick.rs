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
use mondrian_renderer::effect_sampling::{EffectInputProbe, ProbeMedia};
use serde::{Deserialize, Serialize};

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
    pub(crate) operation: Operation,
}

pub(super) struct SampleJob {
    pub(super) cancellation: ExecutionCancellationToken,
    pub(super) worker: JoinHandle<std::result::Result<[f32; 3], String>>,
    pick: Pick,
    publication: crate::app::StatusPublicationId,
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
                if effect.evaluate_parameter(&parameter("use_hue")?, author)?
                    == PropertyValue::Bool(true) =>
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
            || (!pick.target.three_d && pick.operation != Operation::Replace)
            || !pick.position.iter().all(|v| (0.0..1.0).contains(v))
        {
            return Err(failure("unavailable qualifier target"));
        }
        let sequence = self.active_sequence().ok_or_else(|| failure("missing sequence"))?;
        let clip = sequence.find_clip(pick.target.clip).ok_or_else(|| failure("missing clip"))?;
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
        let request = EffectInputProbe {
            clip: pick.target.clip,
            effect: pick.target.effect,
            sequence_time: pick.target.time,
            position: pick.position,
            media,
            color,
            grant: self.execution_resource_decision().preview.cpu_composite_working_set,
        };
        let snapshot = sequence.clone();
        let cancellation = ExecutionCancellationToken::new();
        let token = cancellation.clone();
        let worker = std::thread::Builder::new()
            .name("mondrian-qualifier-sample".into())
            .spawn(move || request.sample(&snapshot, &token))
            .map_err(failure)?;
        self.set_status_hint(AppMessage::new("viewer-qualifier-sampling"), false);
        self.clip_analysis.sample = Some(SampleJob {
            cancellation,
            worker,
            pick,
            publication: self.status_publication_id(),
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
        if let Err(error) = result
            .and_then(|rgb| self.publish_qualifier_pick(job.pick, rgb).map_err(|e| e.to_string()))
        {
            self.set_status_hint(
                AppMessage::new("viewer-qualifier-failed").with_text("err", error),
                true,
            );
        }
        true
    }

    fn publish_qualifier_pick(&mut self, pick: Pick, rgb: [f32; 3]) -> Result<()> {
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
        let (id, value) = if pick.target.three_d {
            let id = EffectType::Qualifier.parameter_id("samples").map_err(failure)?;
            let author = clip.timeline_to_clip_time(pick.target.time)?;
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
            samples.push(QualifierSample::new(rgb, op));
            (
                id,
                PropertyValue::QualifierSamples(QualifierSampleSet::new(samples).map_err(failure)?),
            )
        } else {
            let hue = mondrian_effects::qualifier_keyer::sampled_hue_degrees(rgb)
                .ok_or_else(|| failure("neutral pixel has no hue"))?;
            (
                EffectType::Qualifier.parameter_id("hue_center").map_err(failure)?,
                PropertyValue::Float(hue),
            )
        };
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
            operation: Operation::Replace,
        };
        (state, pick)
    }

    fn value(state: &AppState, pick: Pick, key: &str) -> PropertyValue {
        state.active_sequence().unwrap().find_clip(pick.target.clip).unwrap().effects[0]
            .evaluate_parameter(
                &EffectType::Qualifier.parameter_id(key).unwrap(),
                TimelineTime::ZERO,
            )
            .unwrap()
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
        assert!(state.publish_qualifier_pick(pick, [1., 0., 0.]).is_err());
        assert!(state.undo_timeline().unwrap());
        assert_eq!(value(&state, pick, "hue_center"), initial);
    }

    #[test]
    fn qualifier_pick_replaces_and_excludes_without_clamping_unrepresentable_samples() {
        let (mut state, mut pick) = fixture(true);
        assert!(state.publish_qualifier_pick(pick, [2., 1., 1.]).is_err());
        state.publish_qualifier_pick(pick, [0., 0., 1.]).unwrap();
        pick.target = state.qualifier_pick_target().unwrap();
        pick.operation = Operation::Exclude;
        state.publish_qualifier_pick(pick, [0., 1., 0.]).unwrap();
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
