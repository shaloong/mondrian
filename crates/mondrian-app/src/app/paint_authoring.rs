//! Commit a Viewer brush gesture to a selected Clip effect as one author edit.

pub(crate) mod repair;
use repair::{RepairSession, RepairSettings, RepairTarget};

use mondrian_core::automation::PropertyValue;
use mondrian_core::effect_data::{EffectNode, EffectType};
use mondrian_core::{
    ClipId, EffectId, MondrianError, Result, SequenceId, SequenceRevision, TimelineTime,
};
use mondrian_editor_state::{Action, AuthoringSessionId};
use mondrian_effects::dead_pixel_fixer::{
    PatchFill, PatchShape, RepairAnchor, RepairPatch, RepairPatches,
};
use mondrian_effects::liquify::{
    LiquifyBrush, LiquifyStroke, LiquifyStrokes, LiquifyTool, Reconstruction,
};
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
    tool: ViewerPaintTool,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
enum ViewerPaintTool {
    Stroke {
        duration: Option<StrokeDuration>,
        options: PaintOptions,
    },
    Repair(RepairTool),
    Liquify {
        brush: LiquifyBrush,
        revision: SequenceRevision,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
enum PatchAction {
    Add,
    Move,
    Update,
    Toggle,
    Delete,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
struct RepairTool {
    action: PatchAction,
    shape: PatchShape,
    size: f32,
    feather: f32,
    clone_fill: bool,
    settings: RepairSettings,
    selected: Option<u32>,
    aligned_offset: Option<[f32; 2]>,
    follow: Option<RepairAnchor>,
    revision: SequenceRevision,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PaintStrokeAction {
    capture: PaintCapture,
    path: Vec<[f32; 2]>,
    frame_extent: [f32; 2],
    #[serde(default)]
    pick_source: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LiquifyGuides {
    pub(crate) frame: std::sync::Arc<mondrian_effects::liquify::LiquifyFrame>,
    pub(crate) divisions: u32,
    pub(crate) rgb: [u8; 3],
}

impl PaintCapture {
    pub(crate) fn needs_out_point(self) -> bool {
        matches!(self.tool, ViewerPaintTool::Stroke { duration: None, .. })
    }

    pub(crate) fn liquify_brush(self) -> Option<LiquifyBrush> {
        if let ViewerPaintTool::Liquify { brush, .. } = self.tool {
            Some(brush)
        } else {
            None
        }
    }

    pub(crate) fn liquify_guides(
        self,
        clip: &mondrian_timeline::clip::Clip,
    ) -> Option<LiquifyGuides> {
        self.liquify_brush()?;
        let effect = clip.effects.iter().find(|e| e.id == self.effect)?;
        let id = |key| EffectType::Liquify.parameter_id(key).ok();
        let value = |key| effect.evaluate_parameter(&id(key)?, self.begin);
        let selected = |key| effect.evaluate_enum_parameter(&id(key)?, self.begin);
        if value("show_mesh")? != PropertyValue::Bool(true) {
            return None;
        }
        let divisions = match selected("mesh_size")?.as_str() {
            "small" => 40,
            "medium" => 24,
            "large" => 12,
            _ => return None,
        };
        let rgb = match selected("mesh_color")?.as_str() {
            "red" => [255, 0, 0],
            "green" => [0, 255, 0],
            "blue" => [0, 0, 255],
            "cyan" => [0, 255, 255],
            "magenta" => [255, 0, 255],
            "yellow" => [255, 255, 0],
            "white" => [255; 3],
            _ => return None,
        };
        let PropertyValue::Vec2(offset) = value("mesh_offset")? else {
            return None;
        };
        let mask = match effect.evaluate_mask_reference_parameter(&id("freeze_mask")?)? {
            None => None,
            Some(id) => Some(clip.mask(id).filter(|m| m.enabled)?.evaluate_at(self.begin)),
        };
        let frame = mondrian_effects::liquify::LiquifyFrame::new(
            LiquifyStrokes::from_params(&effect.params).ok()?,
            mask,
            offset.to_array(),
            value("amount")?.as_f32()?,
        )
        .ok()?;
        Some(LiquifyGuides { frame: std::sync::Arc::new(frame), divisions, rgb })
    }

    pub(crate) fn repair_hint(self) -> Option<&'static str> {
        let ViewerPaintTool::Repair(tool) = self.tool else {
            return None;
        };
        Some(match tool.action {
            PatchAction::Add if tool.clone_fill => "viewer-dead-pixel-clone",
            PatchAction::Add => "viewer-dead-pixel-add",
            PatchAction::Move => "viewer-dead-pixel-move",
            PatchAction::Update if tool.clone_fill => "viewer-dead-pixel-update-clone",
            PatchAction::Update => "viewer-dead-pixel-update",
            PatchAction::Toggle => "viewer-dead-pixel-toggle",
            PatchAction::Delete => "viewer-dead-pixel-delete",
        })
    }

    pub(crate) fn action(self, path: Vec<[f32; 2]>, frame_extent: [f32; 2]) -> Action {
        self.stroke_action(path, frame_extent, false)
    }

    pub(crate) fn stroke_action(
        self,
        path: Vec<[f32; 2]>,
        frame_extent: [f32; 2],
        pick_source: bool,
    ) -> Action {
        Action::Custom {
            namespace: APP_SHELL_NAMESPACE.into(),
            name: ACTION.into(),
            payload: serde_json::json!(PaintStrokeAction {
                capture: self,
                path,
                frame_extent,
                pick_source
            }),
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
                && matches!(
                    effect.effect_type,
                    EffectType::Paint | EffectType::DeadPixelFixer | EffectType::Liquify
                )
                && effect.is_enabled
        })?;
        let begin = clip.clamped_visual_author_time(time).ok()?;
        let tool = if effect.effect_type == EffectType::Liquify {
            ViewerPaintTool::Liquify {
                brush: liquify_brush(effect, begin)?,
                revision: sequence.revision,
            }
        } else if effect.effect_type == EffectType::DeadPixelFixer {
            let editor = self.repair_session(RepairTarget {
                session: self.authoring_session_id()?,
                sequence: sequence.id,
                clip: clip.id,
                effect: effect.id,
            });
            ViewerPaintTool::Repair(repair_tool(effect, clip, begin, sequence.revision, editor)?)
        } else {
            ViewerPaintTool::Stroke {
                duration: paint_duration(effect, clip, sequence, begin)?,
                options: paint_options(effect, begin)?,
            }
        };
        Some(PaintCapture {
            session: self.authoring_session_id()?,
            sequence: sequence.id,
            clip: clip.id,
            effect: effect.id,
            begin,
            tool,
        })
    }

    pub(crate) fn repair_patch_guides(&self, capture: PaintCapture) -> Vec<RepairPatch> {
        let ViewerPaintTool::Repair(tool) = capture.tool else {
            return Vec::new();
        };
        if !tool.settings.show {
            return Vec::new();
        }
        self.active_sequence()
            .filter(|sequence| sequence.id == capture.sequence)
            .and_then(|sequence| {
                sequence
                    .video_tracks
                    .iter()
                    .flat_map(|track| &track.clips)
                    .find(|clip| clip.id == capture.clip)
            })
            .and_then(|clip| clip.effects.iter().find(|effect| effect.id == capture.effect))
            .and_then(|effect| RepairPatches::from_params(&effect.params).ok())
            .map_or_else(Vec::new, |patches| {
                patches.as_slice().iter().map(|patch| patch.projected(tool.follow)).collect()
            })
    }

    pub(super) fn commit_paint_stroke(&mut self, action: PaintStrokeAction) -> Result<()> {
        let PaintStrokeAction { capture, path, frame_extent, pick_source } = action;
        if pick_source && !capture.liquify_brush().is_some_and(|b| b.tool == LiquifyTool::Clone) {
            return Err(error("请先选择液化仿制工具"));
        }
        if self.selected_paint_capture() != Some(capture) {
            return Err(error("选中的效果、时间或工具设置已变化"));
        }
        let description = match capture.tool {
            ViewerPaintTool::Stroke { .. } => "绘制笔触",
            ViewerPaintTool::Repair(_) => "编辑坏点补丁",
            ViewerPaintTool::Liquify { .. } if pick_source => "选择液化仿制源",
            ViewerPaintTool::Liquify { .. } => "编辑液化笔触",
        };
        let mut edited = None;
        self.commit_sequence_edit(capture.sequence, description, |sequence| {
            let effect = sequence
                .video_tracks
                .iter_mut()
                .flat_map(|track| track.clips.iter_mut())
                .find(|clip| clip.id == capture.clip)
                .and_then(|clip| clip.effects.iter_mut().find(|effect| effect.id == capture.effect))
                .ok_or_else(|| error("选中的效果已移除"))?;
            match capture.tool {
                ViewerPaintTool::Stroke { duration, options } => {
                    let duration = duration
                        .ok_or_else(|| error("请在落笔帧之后设置序列出点，作为自定义笔触的结束"))?;
                    let mut strokes = PaintStrokes::from_params(&effect.params).map_err(error)?;
                    strokes
                        .append(PaintStroke {
                            id: strokes.next_identity().map_err(error)?,
                            begin: capture.begin,
                            duration,
                            options,
                            normalized_path: path,
                        })
                        .map_err(error)?;
                    strokes.store_in_params(&mut effect.params).map_err(error)
                }
                ViewerPaintTool::Liquify { brush, .. } => {
                    if pick_source {
                        let &point = path
                            .first()
                            .filter(|p| p.iter().all(|v| (0.0..=1.0).contains(v)))
                            .ok_or_else(|| error("仿制源必须位于画面内"))?;
                        effect
                            .properties
                            .write_value(
                                &EffectType::Liquify.property_path("clone_source"),
                                capture.begin,
                                PropertyValue::Vec2(point.into()),
                                mondrian_core::automation::InterpolationType::Linear,
                            )
                            .map_err(error)?;
                        return Ok(());
                    }
                    let mut strokes = LiquifyStrokes::from_params(&effect.params).map_err(error)?;
                    strokes
                        .append(LiquifyStroke { brush, normalized_path: path })
                        .map_err(error)?;
                    strokes.store_in_params(&mut effect.params).map_err(error)
                }
                ViewerPaintTool::Repair(tool) => {
                    edited = edit_repair_patch(effect, tool, &path, frame_extent)?;
                    Ok(())
                }
            }
        })?;
        if matches!(capture.tool, ViewerPaintTool::Repair(_)) {
            self.finish_repair_edit(capture, edited);
        }
        Ok(())
    }
}

fn paint_duration(
    effect: &EffectNode,
    clip: &mondrian_timeline::clip::Clip,
    sequence: &mondrian_timeline::sequence::Sequence,
    begin: TimelineTime,
) -> Option<Option<StrokeDuration>> {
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

    Some(duration)
}

fn liquify_brush(effect: &EffectNode, time: TimelineTime) -> Option<LiquifyBrush> {
    let parameter = |key| EffectType::Liquify.parameter_id(key).ok();
    let evaluate = |key| effect.evaluate_parameter(&parameter(key)?, time);
    let selected = |key| effect.evaluate_enum_parameter(&parameter(key)?, time);
    let tool = match selected("tool")?.as_str() {
        "warp" => LiquifyTool::Warp,
        "turbulence" => LiquifyTool::Turbulence,
        "twirl_clockwise" => LiquifyTool::TwirlClockwise,
        "twirl_counterclockwise" => LiquifyTool::TwirlCounterclockwise,
        "pucker" => LiquifyTool::Pucker,
        "bloat" => LiquifyTool::Bloat,
        "shift" => LiquifyTool::Shift,
        "reflection" => LiquifyTool::Reflection,
        "clone" => LiquifyTool::Clone,
        "reconstruct" => LiquifyTool::Reconstruct,
        _ => return None,
    };
    let reconstruction = match selected("reconstruction")?.as_str() {
        "revert" => Reconstruction::Revert,
        "displace" => Reconstruction::Displace,
        "similarity" => Reconstruction::Similarity,
        "affine" => Reconstruction::Affine,
        _ => return None,
    };
    let PropertyValue::Bool(clone_offset) = evaluate("clone_offset")? else {
        return None;
    };
    let PropertyValue::Vec2(source) = evaluate("clone_source")? else {
        return None;
    };
    Some(LiquifyBrush {
        tool,
        diameter: evaluate("diameter")?.as_f32()?,
        pressure: evaluate("pressure")?.as_f32()?,
        jitter: evaluate("jitter")?.as_f32()?,
        reconstruction,
        clone_source: source.to_array(),
        clone_offset,
    })
}

fn repair_tool(
    effect: &EffectNode,
    clip: &mondrian_timeline::clip::Clip,
    time: TimelineTime,
    revision: SequenceRevision,
    editor: RepairSession,
) -> Option<RepairTool> {
    let parameter = |key| EffectType::DeadPixelFixer.parameter_id(key).ok();
    let evaluate = |key| effect.evaluate_parameter(&parameter(key)?, time);
    let selected = |key| effect.evaluate_enum_parameter(&parameter(key)?, time);
    let action = match selected("patch_action")?.as_str() {
        "add" => PatchAction::Add,
        "move" => PatchAction::Move,
        "update" => PatchAction::Update,
        "toggle" => PatchAction::Toggle,
        "delete" => PatchAction::Delete,
        _ => return None,
    };
    let shape = match selected("patch_shape")?.as_str() {
        "ellipse" => PatchShape::Ellipse,
        "rectangle" => PatchShape::Rectangle,
        _ => return None,
    };
    let follow =
        if let Some(id) = effect.evaluate_mask_reference_parameter(&parameter("patch_follow")?)? {
            let mut matches = clip.masks.iter().filter(|mask| mask.id == id);
            let mask = matches.next()?;
            if !mask.enabled || matches.next().is_some() {
                return None;
            }
            Some(RepairAnchor::from_mask(&mask.evaluate_at(time)).ok()?)
        } else {
            None
        };
    let recent = editor.recent(revision, effect);
    let selected_id = recent.filter(|_| editor.settings.keep_selection).map(|patch| patch.id);
    let aligned_offset = recent
        .filter(|_| editor.settings.aligned_clone)
        .and_then(RepairPatch::clone_offset);
    Some(RepairTool {
        settings: editor.settings,
        selected: selected_id,
        aligned_offset,
        follow,
        action,
        shape,
        size: evaluate("patch_size")?.as_f32()?,
        feather: evaluate("patch_feather")?.as_f32()? * 0.01,
        clone_fill: selected("patch_fill")?.as_str() == "clone",
        revision,
    })
}

fn edit_repair_patch(
    effect: &mut EffectNode,
    tool: RepairTool,
    path: &[[f32; 2]],
    extent: [f32; 2],
) -> Result<Option<RepairPatch>> {
    let valid = |[x, y]: [f32; 2]| (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y);
    let (&first, &last) = path
        .first()
        .zip(path.last())
        .filter(|(a, b)| valid(**a) && valid(**b))
        .ok_or_else(|| error("坏点补丁手势须在图层范围内开始和结束"))?;
    if extent.iter().any(|value| !value.is_finite() || *value <= 0.0) {
        return Err(error("缺少修复图层的实际显示尺寸"));
    }
    let existing = RepairPatches::from_params(&effect.params).map_err(error)?;
    let mut patches = existing.as_slice().to_vec();
    let aligned_clone = |center: [f32; 2], offset: [f32; 2]| {
        let donor = std::array::from_fn(|i| center[i] + offset[i]);
        if !valid(donor) {
            return Err(error("克隆源超出图层范围，请重新拖选供体"));
        }
        Ok(PatchFill::Clone { center: donor })
    };
    let fill = |center| {
        if !tool.clone_fill {
            Ok(PatchFill::Grid)
        } else if first != last && center != last {
            Ok(PatchFill::Clone { center: last })
        } else if first == last
            && let Some(offset) = tool.aligned_offset
        {
            aligned_clone(center, offset)
        } else {
            Err(error("请从补丁位置拖到克隆源位置"))
        }
    };
    let edited = if tool.action == PatchAction::Add {
        patches.push(RepairPatch {
            id: existing.next_identity().map_err(error)?,
            center: first,
            follow_anchor: tool.follow,
            size: [tool.size; 2],
            feather: tool.feather,
            shape: tool.shape,
            fill: fill(first)?,
            enabled: true,
        });
        patches.last().copied()
    } else {
        let hits =
            |patch: &RepairPatch| patch_contains(&patch.projected(tool.follow), first, extent);
        let index = patches
            .iter()
            .position(|patch| Some(patch.id) == tool.selected && hits(patch))
            .or_else(|| patches.iter().rposition(hits))
            .ok_or_else(|| error("请在已有坏点补丁内开始手势"))?;
        let patch = &mut patches[index];
        match tool.action {
            PatchAction::Move => {
                let offset = patch.clone_offset();
                *patch = patch.projected(tool.follow);
                patch.center = std::array::from_fn(|axis| {
                    (patch.center[axis] + last[axis] - first[axis]).clamp(0.0, 1.0)
                });
                if tool.settings.aligned_clone
                    && let Some(offset) = offset
                {
                    patch.fill = aligned_clone(patch.center, offset)?;
                }
            }
            PatchAction::Update => {
                *patch = patch.projected(tool.follow);
                patch.follow_anchor = tool.follow;
                patch.size = [tool.size; 2];
                patch.shape = tool.shape;
                patch.feather = tool.feather;
                if !tool.clone_fill
                    || first != last
                    || !matches!(patch.fill, PatchFill::Clone { .. })
                {
                    patch.fill = fill(patch.center)?;
                }
            }
            PatchAction::Toggle => patch.enabled = !patch.enabled,
            PatchAction::Delete => {
                patches.remove(index);
            }
            PatchAction::Add => unreachable!("handled before patch lookup"),
        }
        if tool.action == PatchAction::Delete {
            None
        } else {
            Some(patches[index])
        }
    };
    RepairPatches::try_from(patches)
        .map_err(error)?
        .store_in_params(&mut effect.params)
        .map_err(error)?;
    Ok(edited)
}

fn patch_contains(patch: &RepairPatch, point: [f32; 2], extent: [f32; 2]) -> bool {
    let [x, y]: [f32; 2] = std::array::from_fn(|axis| {
        ((point[axis] - patch.center[axis]) * extent[axis]).abs() * 2.0 / patch.size[axis]
    });
    match patch.shape {
        PatchShape::Ellipse => x * x + y * y <= 1.0,
        PatchShape::Rectangle => x.max(y) <= 1.0,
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
        state.dispatch_action(capture.action(path.clone(), [1920.0, 1080.0])).unwrap();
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
        assert!(state
            .dispatch_action(capture.action(vec![[0.5, 0.5]], [1920.0, 1080.0]))
            .is_err());
        assert_eq!(strokes(&state).visible_at(tt(30)).count(), 0);
        let capture = state.selected_paint_capture().unwrap();
        state.dispatch_action(Action::DeselectAll).unwrap();
        assert!(state
            .dispatch_action(capture.action(vec![[0.5, 0.5]], [1920.0, 1080.0]))
            .is_err());
        assert_eq!(strokes(&state).visible_at(tt(30)).count(), 0);
    }

    #[test]
    fn paint_authoring_uses_the_sequence_out_point_as_the_custom_exclusive_end() {
        let (mut state, _, _) = fixture("custom", Some(tt(22)));
        let capture = state.selected_paint_capture().unwrap();
        state
            .dispatch_action(capture.action(vec![[0.5, 0.5]], [1920.0, 1080.0]))
            .unwrap();
        let frozen = strokes(&state);
        assert_eq!(frozen.visible_at(tt(11)).count(), 1);
        assert_eq!(frozen.visible_at(tt(12)).count(), 0);
        let (mut state, _, _) = fixture("custom", None);
        let capture = state.selected_paint_capture().unwrap();
        assert!(state
            .dispatch_action(capture.action(vec![[0.5, 0.5]], [1920.0, 1080.0]))
            .is_err());
        assert_eq!(strokes(&state).visible_at(tt(5)).count(), 0);
    }

    #[test]
    fn liquify_authoring_picks_a_source_snapshots_settings_and_undoes_one_stroke() {
        let kind = EffectType::Liquify;
        let (mut state, clip_id, _) = fixture("single_frame", None);
        let mut node = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
        let effect_id = node.id;
        node.set_static_value_by_parameter(
            &kind.parameter_id("tool").unwrap(),
            PropertyValue::Enum("clone".into()),
        )
        .unwrap();
        node.set_static_value_by_parameter(
            &kind.parameter_id("show_mesh").unwrap(),
            PropertyValue::Bool(true),
        )
        .unwrap();
        let sequence = state.active_sequence().unwrap().id;
        state
            .commit_sequence_edit(sequence, "Liquify fixture", |sequence| {
                sequence.video_tracks[0].clips[0].effects = vec![node].into();
                Ok(())
            })
            .unwrap();
        state.select_effect_by_id(clip_id, effect_id).unwrap();
        let current = |state: &AppState| {
            LiquifyStrokes::from_params(
                &state.active_sequence().unwrap().video_tracks[0].clips[0].effects[0].params,
            )
            .unwrap()
        };
        let pick = state.selected_paint_capture().unwrap();
        state
            .dispatch_action(pick.stroke_action(vec![[0.15, 0.8]], [96., 64.], true))
            .unwrap();
        assert!(current(&state).as_slice().is_empty());
        let stroke = state.selected_paint_capture().unwrap();
        let clip = &state.active_sequence().unwrap().video_tracks[0].clips[0];
        let guides = stroke.liquify_guides(clip).unwrap();
        assert_eq!(guides.rgb, [255; 3]);
        assert!(!guides.frame.viewer_grid([96., 64.], guides.divisions).unwrap().is_empty());
        assert!(state.dispatch_action(pick.action(vec![[0.5, 0.5]], [96., 64.])).is_err());
        state
            .dispatch_action(stroke.action(vec![[0.5, 0.5], [0.6, 0.5]], [96., 64.]))
            .unwrap();
        let saved = current(&state);
        assert_eq!(saved.as_slice()[0].brush.clone_source, [0.15, 0.8]);
        state.dispatch_action(Action::Undo).unwrap();
        assert!(current(&state).as_slice().is_empty());
        state.dispatch_action(Action::Redo).unwrap();
        assert_eq!(current(&state), saved);
    }

    fn repair_fixture() -> AppState {
        let kind = EffectType::DeadPixelFixer;
        let (mut state, clip_id, _) = fixture("single_frame", None);
        let node = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
        let effect_id = node.id;
        let sequence = state.active_sequence().unwrap().id;
        state
            .commit_sequence_edit(sequence, "Add repair fixture", |sequence| {
                sequence.video_tracks[0].clips[0].effects = vec![node].into();
                Ok(())
            })
            .unwrap();
        state.select_effect_by_id(clip_id, effect_id).unwrap();
        state
    }

    #[test]
    fn dead_pixel_repair_preferences_are_local_and_aligned_clones_reuse_donor_displacement() {
        use super::repair::RepairSetting;
        let mut state = repair_fixture();
        let kind = EffectType::DeadPixelFixer;
        let sequence = state.active_sequence().unwrap().id;
        let set_tool = |state: &mut AppState, key: &str, value: &str| {
            state
                .commit_sequence_edit(sequence, "Set clone mode", |sequence| {
                    let node = &mut sequence.video_tracks[0].clips[0].effects[0];
                    node.set_static_value_by_parameter(
                        &kind.parameter_id(key).unwrap(),
                        PropertyValue::Enum(value.into()),
                    )
                    .unwrap();
                    Ok(())
                })
                .unwrap();
        };
        set_tool(&mut state, "patch_fill", "clone");
        let (target, initial) = state.selected_repair_editor().unwrap();
        assert_eq!(initial, RepairSettings::default());
        let before = state.active_sequence().unwrap().revision;
        let stale = state.selected_paint_capture().unwrap();
        for setting in [
            RepairSetting::KeepSelection(true),
            RepairSetting::AlignedClone(true),
            RepairSetting::HideDuringEdit(true),
            RepairSetting::LineWidth(4),
            RepairSetting::LineWidth(9),
        ] {
            assert!(state.try_set_repair_preference(&target.action(setting)));
        }
        assert_eq!(state.active_sequence().unwrap().revision, before);
        assert_eq!(state.selected_repair_editor().unwrap().1.line_width, 4);
        assert!(state
            .dispatch_action(stale.action(vec![[0.25, 0.5], [0.5, 0.5]], [100.0; 2]))
            .is_err());
        let gesture = |state: &mut AppState, path| {
            let capture = state.selected_paint_capture().unwrap();
            state.dispatch_action(capture.action(path, [100.0; 2]))
        };
        let guides =
            |state: &AppState| state.repair_patch_guides(state.selected_paint_capture().unwrap());
        gesture(&mut state, vec![[0.25, 0.5], [0.5, 0.375]]).unwrap();
        assert_eq!(
            state.selected_paint_capture().unwrap().clone_cursor_offset(),
            Some([0.25, -0.125])
        );
        gesture(&mut state, vec![[0.5, 0.75]]).unwrap();
        assert_eq!(
            guides(&state)[1].fill,
            PatchFill::Clone { center: [0.75, 0.625] }
        );
        assert_eq!(
            state.selected_paint_capture().unwrap().selected_repair_id(),
            Some(2)
        );
        assert!(gesture(&mut state, vec![[0.875, 0.5]]).is_err());
        assert_eq!(guides(&state).len(), 2);
        set_tool(&mut state, "patch_action", "move");
        gesture(&mut state, vec![[0.5, 0.75], [0.375, 0.625]]).unwrap();
        assert_eq!(
            guides(&state)[1].fill,
            PatchFill::Clone { center: [0.625, 0.5] }
        );
        assert!(state.try_set_repair_preference(&target.action(RepairSetting::Show(false))));
        assert!(guides(&state).is_empty());
        state.dispatch_action(Action::Undo).unwrap();
        assert!(state.try_set_repair_preference(&target.action(RepairSetting::Show(true))));
        assert_eq!(guides(&state)[1].center, [0.5, 0.75]);
        state.dispatch_action(Action::Redo).unwrap();
        assert_eq!(guides(&state)[1].center, [0.375, 0.625]);
        let mut other = repair_fixture();
        assert!(other.try_set_repair_preference(&target.action(RepairSetting::LineWidth(6))));
        assert_eq!(other.selected_repair_editor().unwrap().1, initial);
    }

    #[test]
    fn dead_pixel_follow_captures_the_current_mask_and_hit_tests_the_projected_patch() {
        use mondrian_core::mask_data::{
            MaskComponent, MaskEvaluation, MaskParticipation, MaskShape, MaskShapeInterpolation,
            MaskShapeKeyframe,
        };
        let mut state = repair_fixture();
        let sequence = state.active_sequence().unwrap().id;
        let shape = |x| MaskShape::Rectangle {
            x,
            y: 0.25,
            width: 0.25,
            height: 0.5,
            corner_radius: 0.0,
        };
        let mut mask = MaskComponent::new(
            "Track".into(),
            MaskEvaluation { shape: shape(0.125), ..Default::default() },
        );
        mask.participation = MaskParticipation::EffectOnly;
        mask.shape_animation_enabled = true;
        mask.shape_keyframes[0].interpolation = MaskShapeInterpolation::Linear;
        mask.shape_keyframes.push(MaskShapeKeyframe::new(
            tt(10),
            shape(0.625),
            MaskShapeInterpolation::Linear,
        ));
        let kind = EffectType::DeadPixelFixer;
        state
            .commit_sequence_edit(sequence, "Track repair", |sequence| {
                let clip = &mut sequence.video_tracks[0].clips[0];
                clip.effects[0]
                    .set_static_value_by_parameter(
                        &kind.parameter_id("patch_follow").unwrap(),
                        PropertyValue::MaskReference(Some(mask.id)),
                    )
                    .unwrap();
                clip.add_mask_component(mask);
                Ok(())
            })
            .unwrap();
        let capture = state.selected_paint_capture().unwrap();
        assert_eq!(capture.begin, tt(5));
        state.dispatch_action(capture.action(vec![[0.375, 0.5]], [100.0; 2])).unwrap();
        state.seek(20).unwrap();
        let capture = state.selected_paint_capture().unwrap();
        assert_eq!(capture.begin, tt(10));
        assert_eq!(state.repair_patch_guides(capture)[0].center, [0.625, 0.5]);
        state
            .commit_sequence_edit(sequence, "Toggle tracked patch", |sequence| {
                sequence.video_tracks[0].clips[0].effects[0]
                    .set_static_value_by_parameter(
                        &kind.parameter_id("patch_action").unwrap(),
                        PropertyValue::Enum("toggle".into()),
                    )
                    .unwrap();
                Ok(())
            })
            .unwrap();
        let capture = state.selected_paint_capture().unwrap();
        assert!(state.dispatch_action(capture.action(vec![[0.375, 0.5]], [100.0; 2])).is_err());
        state.dispatch_action(capture.action(vec![[0.625, 0.5]], [100.0; 2])).unwrap();
        state.seek(15).unwrap();
        let patch = state.repair_patch_guides(state.selected_paint_capture().unwrap())[0];
        assert!(!patch.enabled);
        assert_eq!(patch.center, [0.375, 0.5]);
    }

    #[test]
    fn dead_pixel_patch_gestures_commit_clone_move_disable_and_delete_with_undo() {
        let kind = EffectType::DeadPixelFixer;
        let mut state = repair_fixture();
        let sequence = state.active_sequence().unwrap().id;
        let settings = |state: &mut AppState, values: &[(&str, &str)]| {
            state
                .commit_sequence_edit(sequence, "Set repair fixture", |sequence| {
                    let effect = &mut sequence.video_tracks[0].clips[0].effects[0];
                    for &(key, value) in values {
                        effect
                            .set_static_value_by_parameter(
                                &kind.parameter_id(key).unwrap(),
                                PropertyValue::Enum(value.into()),
                            )
                            .unwrap();
                    }
                    Ok(())
                })
                .unwrap();
        };
        let gesture = |state: &mut AppState, path: Vec<[f32; 2]>| {
            let capture = state.selected_paint_capture().unwrap();
            state.dispatch_action(capture.action(path, [100.0, 100.0]))
        };
        let patches = |state: &AppState| -> RepairPatches {
            let effect = &state.active_sequence().unwrap().video_tracks[0].clips[0].effects[0];
            RepairPatches::from_params(&effect.params).unwrap()
        };
        settings(&mut state, &[("patch_fill", "clone")]);
        let stale = state.selected_paint_capture().unwrap();
        assert!(gesture(&mut state, vec![[0.25, 0.5]]).is_err());
        gesture(&mut state, vec![[0.25, 0.5], [0.75, 0.5]]).unwrap();
        assert!(state
            .dispatch_action(stale.action(vec![[0.25, 0.5], [0.75, 0.5]], [100.0, 100.0],))
            .is_err());
        let stored = patches(&state);
        let [patch] = stored.as_slice() else {
            panic!("expected one patch")
        };
        assert_eq!(patch.fill, PatchFill::Clone { center: [0.75, 0.5] });
        settings(&mut state, &[("patch_action", "move")]);
        gesture(&mut state, vec![[0.25, 0.5], [0.5, 0.5]]).unwrap();
        assert_eq!(patches(&state).as_slice()[0].center, [0.5, 0.5]);
        settings(
            &mut state,
            &[("patch_action", "update"), ("patch_shape", "rectangle")],
        );
        gesture(&mut state, vec![[0.5, 0.5]]).unwrap();
        assert_eq!(
            patches(&state).as_slice()[0].fill,
            PatchFill::Clone { center: [0.75, 0.5] }
        );
        settings(
            &mut state,
            &[
                ("patch_action", "update"),
                ("patch_shape", "rectangle"),
                ("patch_fill", "grid"),
            ],
        );
        gesture(&mut state, vec![[0.5, 0.5]]).unwrap();
        assert_eq!(patches(&state).as_slice()[0].shape, PatchShape::Rectangle);
        assert_eq!(patches(&state).as_slice()[0].fill, PatchFill::Grid);
        settings(&mut state, &[("patch_action", "toggle")]);
        gesture(&mut state, vec![[0.5, 0.5]]).unwrap();
        assert!(!patches(&state).as_slice()[0].enabled);
        settings(&mut state, &[("patch_action", "delete")]);
        gesture(&mut state, vec![[0.5, 0.5]]).unwrap();
        assert!(patches(&state).as_slice().is_empty());
        state.dispatch_action(Action::Undo).unwrap();
        assert!(!patches(&state).as_slice()[0].enabled);
        state.dispatch_action(Action::Redo).unwrap();
        assert!(patches(&state).as_slice().is_empty());
    }
}
