//! Commit a Viewer brush gesture to a selected Clip effect as one author edit.

use mondrian_core::automation::PropertyValue;
use mondrian_core::effect_data::{EffectNode, EffectType};
use mondrian_core::{ClipId, EffectId, MondrianError, Result, SequenceId, TimelineTime};
use mondrian_editor_state::{Action, AuthoringSessionId};
use mondrian_effects::paint::{
    PaintBlendMode, PaintOptions, PaintStroke, PaintStrokes, PaintToolKind, StrokeDuration,
};
use serde::{Deserialize, Serialize};

use super::ui_actions::APP_SHELL_NAMESPACE;
use super::AppState;

const ACTION: &str = "commit_paint_stroke";

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PaintCapture {
    session: AuthoringSessionId,
    sequence: SequenceId,
    pub(crate) clip: ClipId,
    effect: EffectId,
    begin: TimelineTime,
    duration: Option<StrokeDuration>,
    options: PaintOptions,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PaintStrokeAction {
    capture: PaintCapture,
    path: Vec<[f32; 2]>,
}

impl PaintCapture {
    pub(crate) fn needs_out_point(self) -> bool {
        self.duration.is_none()
    }

    pub(crate) fn action(self, path: Vec<[f32; 2]>) -> Action {
        Action::Custom {
            namespace: APP_SHELL_NAMESPACE.into(),
            name: ACTION.into(),
            payload: serde_json::json!(PaintStrokeAction { capture: self, path }),
        }
    }
}

impl PaintStrokeAction {
    pub(super) fn decode(action: &Action) -> Result<Option<Self>> {
        match action {
            Action::Custom { namespace, name, payload }
                if namespace == APP_SHELL_NAMESPACE && name == ACTION =>
            {
                serde_json::from_value(payload.clone()).map(Some).map_err(error)
            }
            _ => Ok(None),
        }
    }
}

impl AppState {
    pub(crate) fn selected_paint_capture(&self) -> Option<PaintCapture> {
        let selection = self.primary_selected_effect()?;
        let sequence = self.active_sequence()?;
        if self.is_playing()
            || !selection.clip.is_video_track
            || self.primary_selected_mask().is_some()
            || self.primary_selected_clip()? != selection.clip
        {
            return None;
        }
        let track =
            sequence.video_tracks.iter().find(|track| track.id == selection.clip.track_id)?;
        if track.is_locked || track.is_muted || !track.is_visible {
            return None;
        }
        let clip = track.clips.iter().find(|clip| clip.id == selection.clip.clip_id)?;
        let time = self.current_timeline_time().ok()?.unwrap_or(sequence.playhead);
        if clip.is_disabled || !clip.contains(time).ok()? {
            return None;
        }
        let effect = clip.effects.iter().find(|effect| {
            effect.id == selection.effect_id
                && effect.effect_type == EffectType::Paint
                && effect.is_enabled
        })?;
        let begin = clip.clamped_visual_author_time(time).ok()?;
        let rate = sequence.settings.frame_rate;
        let frame = TimelineTime::new(rate.den, rate.num).ok()?;
        let duration_parameter = EffectType::Paint.parameter_id("duration").ok()?;
        let duration = match effect.evaluate_parameter(&duration_parameter, begin)? {
            PropertyValue::Enum(mode) => match mode.as_str() {
                "single_frame" => Some(StrokeDuration::single_frame(begin, frame).ok()?),
                "clip_end" => Some(StrokeDuration::UntilClipEnd),
                "custom" => sequence
                    .out_point()
                    .and_then(|out| clip.clamped_visual_author_time(out).ok())
                    .filter(|&end| end > begin)
                    .map(StrokeDuration::Custom),
                _ => return None,
            },
            _ => return None,
        };

        Some(PaintCapture {
            session: self.authoring_session_id()?,
            sequence: sequence.id,
            clip: clip.id,
            effect: effect.id,
            begin,
            duration,
            options: paint_options(effect, begin)?,
        })
    }

    pub(super) fn commit_paint_stroke(&mut self, action: PaintStrokeAction) -> Result<()> {
        let PaintStrokeAction { capture, path } = action;
        if self.selected_paint_capture() != Some(capture) {
            return Err(error("选中的绘画效果、时间或笔刷设置已变化"));
        }
        let duration = capture
            .duration
            .ok_or_else(|| error("请在落笔帧之后设置序列出点，作为自定义笔触的结束"))?;
        self.commit_sequence_edit(capture.sequence, "绘制笔触", |sequence| {
            let effect = sequence
                .video_tracks
                .iter_mut()
                .flat_map(|track| track.clips.iter_mut())
                .find(|clip| clip.id == capture.clip)
                .and_then(|clip| clip.effects.iter_mut().find(|effect| effect.id == capture.effect))
                .ok_or_else(|| error("选中的绘画效果已移除"))?;
            let mut strokes = PaintStrokes::from_params(&effect.params).map_err(error)?;
            strokes
                .append(PaintStroke {
                    id: strokes.next_identity().map_err(error)?,
                    begin: capture.begin,
                    duration,
                    options: capture.options,
                    normalized_path: path,
                })
                .map_err(error)?;
            strokes.store_in_params(&mut effect.params).map_err(error)
        })
    }
}

fn paint_options(effect: &EffectNode, time: TimelineTime) -> Option<PaintOptions> {
    let evaluate =
        |key| effect.evaluate_parameter(&EffectType::Paint.parameter_id(key).ok()?, time);
    let number = |key| evaluate(key)?.as_f32();
    let tool = match evaluate("tool")? {
        PropertyValue::Enum(key) => match key.as_str() {
            "brush" => PaintToolKind::Brush,
            "clone" => PaintToolKind::Clone,
            "eraser" => PaintToolKind::Eraser,
            "smudge" => PaintToolKind::Smudge,
            _ => return None,
        },
        _ => return None,
    };
    let blend = match evaluate("blend")? {
        PropertyValue::Enum(key) => match key.as_str() {
            "normal" => PaintBlendMode::Normal,
            "add" => PaintBlendMode::Add,
            "multiply" => PaintBlendMode::Multiply,
            "screen" => PaintBlendMode::Screen,
            _ => return None,
        },
        _ => return None,
    };
    let PropertyValue::Color(color) = evaluate("color")? else {
        return None;
    };
    let PropertyValue::Vec2(offset) = evaluate("clone_offset")? else {
        return None;
    };
    Some(PaintOptions {
        tool,
        diameter: number("diameter")?,
        hardness: number("hardness")?,
        opacity: number("opacity")?,
        flow: number("flow")?,
        color: [color.r, color.g, color.b, color.a],
        spacing: number("spacing")?,
        smoothing: number("smoothing")?,
        clone_offset: offset.to_array(),
        blend,
    })
}

fn error(reason: impl ToString) -> MondrianError {
    MondrianError::WorkflowStepFailed { step_id: ACTION.into(), reason: reason.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::{AssetId, Rational};
    use mondrian_timeline::{clip::Clip, sequence::Sequence};

    fn tt(frame: i64) -> TimelineTime {
        TimelineTime::new(frame, 25).unwrap()
    }

    fn fixture(duration: &str, out: Option<TimelineTime>) -> (AppState, ClipId, EffectId) {
        let mut sequence = Sequence::new("Paint authoring");
        sequence.settings.frame_rate = Rational::new(25, 1);
        sequence.playhead = tt(15);
        if let Some(out) = out {
            sequence.mark_out(out);
        }
        let mut clip = Clip::new(AssetId::new(), tt(10), tt(20)).unwrap();
        let clip_id = clip.id;
        let mut effect = mondrian_effects::instantiate_effect_node(EffectType::Paint).unwrap();
        effect
            .set_static_value_by_parameter(
                &EffectType::Paint.parameter_id("duration").unwrap(),
                PropertyValue::Enum(duration.to_owned()),
            )
            .unwrap();
        let effect_id = effect.id;
        clip.effects.push(effect);
        sequence.video_tracks[0].add_clip(clip).unwrap();
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        state.seek(15).unwrap();
        state.select_effect_by_id(clip_id, effect_id).unwrap();
        (state, clip_id, effect_id)
    }

    fn strokes(state: &AppState) -> PaintStrokes {
        let clip = &state.active_sequence().unwrap().video_tracks[0].clips[0];
        PaintStrokes::from_params(&clip.effects[0].params).unwrap()
    }

    #[test]
    fn paint_authoring_commits_one_ordered_stroke_and_undo_redo_restores_its_pixels() {
        let (mut state, _, _) = fixture("single_frame", None);
        let capture = state.selected_paint_capture().unwrap();
        assert_eq!(capture.begin, tt(5));
        let path = vec![[0.25, 0.4], [0.6, 0.6]];
        state.dispatch_action(capture.action(path.clone())).unwrap();
        let frozen = strokes(&state);
        let stroke = frozen.visible_at(tt(5)).next().unwrap();
        assert_eq!(stroke.normalized_path, path);
        assert_eq!(stroke.options, PaintOptions::default());
        assert_eq!(frozen.visible_at(tt(6)).count(), 0);
        state.dispatch_action(Action::Undo).unwrap();
        assert_eq!(strokes(&state).visible_at(tt(5)).count(), 0);
        state.dispatch_action(Action::Redo).unwrap();
        assert_eq!(strokes(&state), frozen);
    }

    #[test]
    fn paint_authoring_rejects_stale_gestures_and_preserves_the_existing_document() {
        let (mut state, _, _) = fixture("clip_end", None);
        let capture = state.selected_paint_capture().unwrap();
        state.seek(16).unwrap();
        assert!(state.dispatch_action(capture.action(vec![[0.5, 0.5]])).is_err());
        assert_eq!(strokes(&state).visible_at(tt(30)).count(), 0);
        let capture = state.selected_paint_capture().unwrap();
        state.dispatch_action(Action::DeselectAll).unwrap();
        assert!(state.dispatch_action(capture.action(vec![[0.5, 0.5]])).is_err());
        assert_eq!(strokes(&state).visible_at(tt(30)).count(), 0);
    }

    #[test]
    fn paint_authoring_uses_the_sequence_out_point_as_the_custom_exclusive_end() {
        let (mut state, _, _) = fixture("custom", Some(tt(22)));
        let capture = state.selected_paint_capture().unwrap();
        state.dispatch_action(capture.action(vec![[0.5, 0.5]])).unwrap();
        let frozen = strokes(&state);
        assert_eq!(frozen.visible_at(tt(11)).count(), 1);
        assert_eq!(frozen.visible_at(tt(12)).count(), 0);
        let (mut state, _, _) = fixture("custom", None);
        let capture = state.selected_paint_capture().unwrap();
        assert!(state.dispatch_action(capture.action(vec![[0.5, 0.5]])).is_err());
        assert_eq!(strokes(&state).visible_at(tt(5)).count(), 0);
    }
}
