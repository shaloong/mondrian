//! Deep Product Adapter for edits whose operands are the current Clip selection.
//!
//! Widgets emit only a closed editorial intent. This Module resolves current
//! selection/playhead state, performs read-only admission with the same deep
//! Timeline helpers used by execution, and owns transaction plus selection
//! reconciliation. It never persists selection as author state.

use super::product_action::{TimelineSelectionEdit, TimelineTrimPayloadEdge};
use super::selection::resolve_clip_selection;
use crate::app::AppMessage;

use super::AppState;
use mondrian_core::{ClipId, FramePosition, MondrianError, TimelineTime};
use mondrian_timeline::{
    apply_clip_link_edit, assess_clip_link_edit, assess_roll_edit, assess_slide_edit,
    assess_slip_edit, clip::TrimEdge, expand_clip_selection_units, ClipLinkEditKind,
    ClipLinkEditRequest, RollEditBoundary, RollEditRequest, SlipEditRequest,
};

impl AppState {
    /// Whether one selection-scoped editorial intent can change current state.
    pub fn can_apply_timeline_selection_edit(&self, edit: TimelineSelectionEdit) -> bool {
        match edit {
            TimelineSelectionEdit::LinkClips => {
                self.can_edit_selected_clip_links(ClipLinkEditKind::Link)
            }
            TimelineSelectionEdit::UnlinkClips => {
                self.can_edit_selected_clip_links(ClipLinkEditKind::Unlink)
            }
            TimelineSelectionEdit::TrimClipsToPlayhead { edge } => {
                self.prepare_selected_clip_trim(edge).is_ok()
            }
            TimelineSelectionEdit::RollCutToPlayhead => self.prepare_selected_roll().is_ok(),
            TimelineSelectionEdit::SlipClipsByFrames { delta_frames } => {
                self.can_slip_selected_clips(delta_frames)
            }
            TimelineSelectionEdit::SlideClipsByFrames { delta_frames } => {
                self.can_slide_selected_clips(delta_frames)
            }
            TimelineSelectionEdit::SetClipsEnabled { enabled } => {
                self.prepare_selected_clips_enabled(enabled).is_ok()
            }
        }
    }

    /// Apply one selection-scoped editorial intent through its owning Interface.
    pub fn apply_timeline_selection_edit(
        &mut self,
        edit: TimelineSelectionEdit,
    ) -> mondrian_core::Result<()> {
        match edit {
            TimelineSelectionEdit::LinkClips => {
                self.edit_selected_clip_links(ClipLinkEditKind::Link)
            }
            TimelineSelectionEdit::UnlinkClips => {
                self.edit_selected_clip_links(ClipLinkEditKind::Unlink)
            }
            TimelineSelectionEdit::TrimClipsToPlayhead { edge } => {
                self.trim_selected_clips_to_playhead(edge)
            }
            TimelineSelectionEdit::RollCutToPlayhead => self.roll_selected_cut_to_playhead(),
            TimelineSelectionEdit::SlipClipsByFrames { delta_frames } => {
                self.slip_selected_clips(delta_frames)
            }
            TimelineSelectionEdit::SlideClipsByFrames { delta_frames } => {
                self.slide_selected_clips(delta_frames)
            }
            TimelineSelectionEdit::SetClipsEnabled { enabled } => {
                self.set_selected_clips_enabled(enabled)
            }
        }
    }

    fn selected_clip_ids_for_edit(&self) -> Vec<ClipId> {
        let mut clip_ids = Vec::new();
        for selection in self.selected_clips() {
            if !clip_ids.contains(&selection.clip_id) {
                clip_ids.push(selection.clip_id);
            }
        }
        clip_ids
    }

    fn can_edit_selected_clip_links(&self, kind: ClipLinkEditKind) -> bool {
        let Some(sequence) = self.active_sequence() else {
            return false;
        };
        let request = ClipLinkEditRequest::new(kind, self.selected_clip_ids_for_edit());
        assess_clip_link_edit(sequence, &request).is_ok_and(|assessment| assessment.would_change)
    }

    fn edit_selected_clip_links(&mut self, kind: ClipLinkEditKind) -> mondrian_core::Result<()> {
        let primary_clip_id = self.selected_clips().first().map(|selection| selection.clip_id);
        let request = ClipLinkEditRequest::new(kind, self.selected_clip_ids_for_edit());
        let assessment = self
            .active_sequence()
            .ok_or_else(|| selection_edit_error("当前无序列"))
            .and_then(|sequence| {
            assess_clip_link_edit(sequence, &request)
                .map_err(|error| selection_edit_error(error.to_string()))
        })?;
        if !assessment.would_change {
            return Err(selection_not_executed("当前选择不会改变 Clip Link Group"));
        }

        let description = match kind {
            ClipLinkEditKind::Link => "链接剪辑",
            ClipLinkEditKind::Unlink => "取消链接剪辑",
        };
        let outcome = self.commit_active_sequence_edit(description, |sequence| {
            apply_clip_link_edit(sequence, &request)
                .map_err(|error| selection_edit_error(error.to_string()))
        })?;
        let mut selections = self
            .active_sequence()
            .map(|sequence| {
                outcome
                    .affected_clip_ids
                    .iter()
                    .filter_map(|clip_id| resolve_clip_selection(sequence, *clip_id))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if let Some(primary_clip_id) = primary_clip_id
            && let Some(index) =
                selections.iter().position(|selection| selection.clip_id == primary_clip_id)
        {
            selections.swap(0, index);
        }
        self.replace_clip_selection(selections);
        self.set_status_hint(
            match kind {
                ClipLinkEditKind::Link => AppMessage::new("status-clips-linked"),
                ClipLinkEditKind::Unlink => AppMessage::new("status-clips-unlinked"),
            },
            false,
        );
        Ok(())
    }

    fn prepare_selected_clip_trim(
        &self,
        edge: TimelineTrimPayloadEdge,
    ) -> mondrian_core::Result<(Vec<ClipId>, TrimEdge, i64)> {
        let clip_ids = self.selected_clip_ids_for_edit();
        if clip_ids.is_empty() {
            return Err(selection_not_executed("当前没有片段选择"));
        }
        let target_frame = match edge {
            TimelineTrimPayloadEdge::In => self.current_frame(),
            TimelineTrimPayloadEdge::Out => self.current_frame().saturating_add(1),
        };
        let trim_edge = match edge {
            TimelineTrimPayloadEdge::In => TrimEdge::In,
            TimelineTrimPayloadEdge::Out => TrimEdge::Out,
        };
        self.assess_trim_clips_to_frame(&clip_ids, trim_edge, target_frame)
            .map_err(|error| selection_not_executed(error.to_string()))?;
        Ok((clip_ids, trim_edge, target_frame))
    }

    fn trim_selected_clips_to_playhead(
        &mut self,
        edge: TimelineTrimPayloadEdge,
    ) -> mondrian_core::Result<()> {
        let (clip_ids, trim_edge, target_frame) = self.prepare_selected_clip_trim(edge)?;
        let changed = self.trim_clips_bulk_to_frame(&clip_ids, trim_edge, target_frame)?;
        if changed == 0 {
            return Err(selection_not_executed("修剪没有改变任何 Clip"));
        }
        Ok(())
    }

    fn prepare_selected_roll(&self) -> mondrian_core::Result<(ClipId, i64)> {
        let clip_ids = self.selected_clip_ids_for_edit();
        let Some(clip_id) = clip_ids.first() else {
            return Err(selection_not_executed("滚动编辑要求选择一个剪辑或链接组"));
        };
        let target_frame = self.current_frame();
        let sequence = self.active_sequence().ok_or_else(|| selection_edit_error("当前无序列"))?;
        let unit = mondrian_timeline::clip_selection_unit(sequence, *clip_id)
            .ok_or_else(|| selection_not_executed("剪辑已经不存在"))?;
        if clip_ids.iter().any(|id| !unit.contains(id)) {
            return Err(selection_not_executed("滚动编辑要求选择一个剪辑或链接组"));
        }
        let time_base = sequence.time_base();
        let target =
            TimelineTime::from_frame_position(FramePosition::new(target_frame, time_base))?;
        let minimum_duration = TimelineTime::from_frame_position(FramePosition::new(1, time_base))?;
        let movable = assess_roll_edit(
            sequence,
            &RollEditRequest {
                clip_id: *clip_id,
                boundary: RollEditBoundary::Nearest,
                target,
                minimum_duration,
            },
        )
        .map_err(mondrian_core::MondrianError::from)?;
        if !movable {
            return Err(selection_not_executed(
                "未找到可滚动切点，或播放头不在可滚动范围",
            ));
        }
        Ok((*clip_id, target_frame))
    }

    fn roll_selected_cut_to_playhead(&mut self) -> mondrian_core::Result<()> {
        let (clip_id, target_frame) = self.prepare_selected_roll()?;
        if !self.roll_cut_to_frame(clip_id, target_frame)? {
            return Err(selection_not_executed("滚动编辑没有改变切点"));
        }
        Ok(())
    }

    fn can_slip_selected_clips(&self, delta_frames: i64) -> bool {
        self.can_slip_clips(&self.selected_clip_ids_for_edit(), delta_frames)
    }

    pub(super) fn can_slip_clips(&self, ids: &[ClipId], delta_frames: i64) -> bool {
        let Some(sequence) = self.active_sequence() else {
            return false;
        };
        let Ok(delta) = TimelineTime::from_frame_position(FramePosition::new(
            delta_frames,
            sequence.time_base(),
        )) else {
            return false;
        };
        let mut targets: std::collections::HashSet<_> = ids.iter().copied().collect();
        expand_clip_selection_units(sequence, &mut targets);
        // UI availability is structural and does not perform Asset Library I/O.
        // Execution captures the proven finite extents before the transaction.
        !targets.is_empty()
            && targets.into_iter().all(|clip_id| {
                assess_slip_edit(
                    sequence,
                    &SlipEditRequest {
                        clip_id,
                        delta,
                        estimated_total_source_extent: None,
                    },
                )
                .unwrap_or(false)
            })
    }

    fn slip_selected_clips(&mut self, delta_frames: i64) -> mondrian_core::Result<()> {
        let selected = self.selected_clip_ids_for_edit();
        if self.slip_clips_bulk_by_frames(&selected, delta_frames)? == 0 {
            return Err(selection_not_executed("所选剪辑的源窗口不能继续滑移"));
        }
        Ok(())
    }

    fn can_slide_selected_clips(&self, delta_frames: i64) -> bool {
        self.can_slide_clips(&self.selected_clip_ids_for_edit(), delta_frames)
    }

    pub(super) fn can_slide_clips(&self, ids: &[ClipId], delta_frames: i64) -> bool {
        let Some(sequence) = self.active_sequence() else {
            return false;
        };
        if ids.is_empty() {
            return false;
        }
        let time_base = sequence.time_base();
        let Ok(delta) =
            TimelineTime::from_frame_position(FramePosition::new(delta_frames, time_base))
        else {
            return false;
        };
        let Ok(minimum) = TimelineTime::from_frame_position(FramePosition::new(1, time_base))
        else {
            return false;
        };
        assess_slide_edit(sequence, ids, delta, minimum).unwrap_or(false)
    }

    fn slide_selected_clips(&mut self, delta_frames: i64) -> mondrian_core::Result<()> {
        let selected = self.selected_clip_ids_for_edit();
        if self.slide_clips_bulk_by_frames(&selected, delta_frames)? == 0 {
            return Err(selection_not_executed("所选剪辑无法在相邻剪辑间继续滑动"));
        }
        Ok(())
    }

    fn prepare_selected_clips_enabled(&self, enabled: bool) -> mondrian_core::Result<Vec<ClipId>> {
        let clip_ids = self.selected_clip_ids_for_edit();
        if clip_ids.is_empty() {
            return Err(selection_not_executed("当前没有可修改的 Clip 选择"));
        }
        let sequence = self.active_sequence().ok_or_else(|| selection_edit_error("当前无序列"))?;
        let mut would_change = false;
        for clip_id in &clip_ids {
            let location = sequence
                .clip_track_location(*clip_id)
                .ok_or_else(|| selection_edit_error(format!("Clip 不存在: {clip_id}")))?;
            if location.is_locked {
                return Err(selection_not_executed("选择包含锁定 Track 上的 Clip"));
            }
            let clip = sequence
                .find_clip(*clip_id)
                .ok_or_else(|| selection_edit_error(format!("Clip 不存在: {clip_id}")))?;
            would_change |= clip.is_disabled == enabled;
        }
        if !would_change {
            return Err(selection_not_executed("所选 Clip 已具有请求的启用状态"));
        }
        Ok(clip_ids)
    }

    fn set_selected_clips_enabled(&mut self, enabled: bool) -> mondrian_core::Result<()> {
        let clip_ids = self.prepare_selected_clips_enabled(enabled)?;
        self.commit_active_sequence_edit("切换片段启用状态", |sequence| {
            for clip_id in &clip_ids {
                let location = sequence
                    .clip_track_location(*clip_id)
                    .ok_or_else(|| selection_edit_error(format!("Clip 不存在: {clip_id}")))?;
                if location.is_locked {
                    return Err(selection_edit_error("选择包含锁定 Track 上的 Clip"));
                }
            }
            let changed = clip_ids
                .iter()
                .filter(|clip_id| sequence.set_clip_disabled(**clip_id, !enabled))
                .count();
            if changed == 0 {
                return Err(selection_not_executed("所选 Clip 已具有请求的启用状态"));
            }
            Ok(())
        })
    }
}

fn selection_not_executed(reason: impl Into<String>) -> MondrianError {
    MondrianError::ActionNotExecuted {
        action: "timeline_edit_selection".to_owned(),
        reason: reason.into(),
    }
}

fn selection_edit_error(reason: impl Into<String>) -> MondrianError {
    MondrianError::WorkflowStepFailed {
        step_id: "timeline_edit_selection".to_owned(),
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::product_action::TimelineTrimPayloadEdge;
    use crate::app::ui_actions::{
        timeline_roll_selected_cut_to_playhead_action, timeline_set_selected_clips_enabled_action,
        timeline_slide_selected_clips_action, timeline_slip_selected_clips_action,
        timeline_trim_selected_clips_to_playhead_action,
    };
    use crate::app::SelectedClipRef;
    use mondrian_core::{
        AssetId, AudioSourceComponentId, ClipLinkGroupId, FramePosition, Rational, TimelineTime,
    };
    use mondrian_timeline::{Clip, Sequence};

    fn tt(frame: i64, time_base: Rational) -> TimelineTime {
        TimelineTime::from_frame_position(FramePosition::new(frame, time_base)).expect("test time")
    }

    #[test]
    fn selected_enabled_edit_changes_mixed_state_once_and_rejects_repeat() {
        let mut sequence = Sequence::new("selection enabled");
        let time_base = sequence.time_base();
        let track_id = sequence.video_tracks[0].id;
        let first = Clip::new(AssetId::new(), tt(0, time_base), tt(10, time_base)).expect("clip");
        let first_id = first.id;
        let mut second =
            Clip::new(AssetId::new(), tt(20, time_base), tt(10, time_base)).expect("clip");
        let second_id = second.id;
        second.is_disabled = true;
        sequence.video_tracks[0].add_clip(first).expect("first");
        sequence.video_tracks[0].add_clip(second).expect("second");

        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        state.selection.selected_clips = vec![
            SelectedClipRef { track_id, is_video_track: true, clip_id: first_id },
            SelectedClipRef { track_id, is_video_track: true, clip_id: second_id },
        ];

        let generation = state.project_author_generation();
        state
            .dispatch_action(timeline_set_selected_clips_enabled_action(true))
            .expect("enable mixed selection");
        assert_eq!(state.project_author_generation(), generation + 1);
        let sequence = state.active_sequence().expect("sequence");
        assert!(sequence.video_tracks[0].clips.iter().all(|clip| !clip.is_disabled));

        let generation = state.project_author_generation();
        let error = state
            .dispatch_action(timeline_set_selected_clips_enabled_action(true))
            .expect_err("repeated enabled state is a no-op");
        assert!(matches!(error, MondrianError::ActionNotExecuted { .. }));
        assert_eq!(state.project_author_generation(), generation);
    }

    #[test]
    fn linked_trim_admission_includes_unselected_locked_members() {
        let mut sequence = Sequence::new("linked trim");
        let time_base = sequence.time_base();
        let video_track_id = sequence.video_tracks[0].id;
        let group = ClipLinkGroupId::new();
        let mut video =
            Clip::new(AssetId::new(), tt(0, time_base), tt(20, time_base)).expect("video");
        let video_id = video.id;
        video.link_group = Some(group);
        let mut audio =
            Clip::new(AssetId::new(), tt(0, time_base), tt(20, time_base)).expect("audio");
        audio.link_group = Some(group);
        sequence.video_tracks[0].add_clip(video).expect("video");
        sequence.audio_tracks[0].add_clip(audio).expect("audio");
        sequence.audio_tracks[0].is_locked = true;

        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        state.selection.selected_clips = vec![SelectedClipRef {
            track_id: video_track_id,
            is_video_track: true,
            clip_id: video_id,
        }];
        state.seek(5).expect("seek");
        let edit = TimelineSelectionEdit::TrimClipsToPlayhead { edge: TimelineTrimPayloadEdge::In };
        assert!(!state.can_apply_timeline_selection_edit(edit));

        let generation = state.project_author_generation();
        let error = state
            .dispatch_action(timeline_trim_selected_clips_to_playhead_action(
                TimelineTrimPayloadEdge::In,
            ))
            .expect_err("locked linked member blocks complete edit");
        assert!(matches!(error, MondrianError::ActionNotExecuted { .. }));
        assert_eq!(state.project_author_generation(), generation);
        assert_eq!(
            state.active_sequence().expect("sequence").video_tracks[0].clips[0].position,
            TimelineTime::ZERO
        );
    }

    #[test]
    fn linked_selection_trim_uses_primary_clip_as_exact_group_anchor() {
        let mut sequence = Sequence::new("offset linked trim");
        let time_base = sequence.time_base();
        let video_track_id = sequence.video_tracks[0].id;
        let audio_track_id = sequence.audio_tracks[0].id;
        let sample_offset = TimelineTime::new(1, 48_000).expect("sample offset");
        let group = ClipLinkGroupId::new();
        let asset_id = AssetId::new();
        let mut video = Clip::new(asset_id, TimelineTime::ZERO, tt(20, time_base)).expect("video");
        let video_id = video.id;
        video.link_group = Some(group);
        let mut audio = Clip::new(asset_id, sample_offset, tt(20, time_base)).expect("audio");
        let audio_id = audio.id;
        audio.link_group = Some(group);
        sequence.video_tracks[0].add_clip(video).expect("video");
        sequence
            .add_media_audio_clip(audio_track_id, audio, AudioSourceComponentId::primary())
            .expect("audio");

        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        state.selection.selected_clips = vec![
            SelectedClipRef {
                track_id: video_track_id,
                is_video_track: true,
                clip_id: video_id,
            },
            SelectedClipRef {
                track_id: audio_track_id,
                is_video_track: false,
                clip_id: audio_id,
            },
        ];
        state.seek(5).expect("seek");

        let edit = TimelineSelectionEdit::TrimClipsToPlayhead { edge: TimelineTrimPayloadEdge::In };
        assert!(state.can_apply_timeline_selection_edit(edit));
        state
            .dispatch_action(timeline_trim_selected_clips_to_playhead_action(
                TimelineTrimPayloadEdge::In,
            ))
            .expect("trim linked selection");

        let sequence = state.active_sequence().expect("sequence");
        let video = sequence.find_clip(video_id).expect("video");
        let audio = sequence.find_clip(audio_id).expect("audio");
        assert_eq!(video.position, tt(5, time_base));
        assert_eq!(
            audio.position,
            tt(5, time_base).checked_add(sample_offset).expect("audio in")
        );
        assert_eq!(video.duration, tt(15, time_base));
        assert_eq!(audio.duration, tt(15, time_base));
        assert_eq!(video.clip_time_in, tt(5, time_base));
        assert_eq!(audio.clip_time_in, tt(5, time_base));
        assert_eq!(video.source_origin(), tt(5, time_base));
        assert_eq!(audio.source_origin(), tt(5, time_base));
        assert_eq!(audio.audio_components[0].local_time_in, tt(5, time_base));
        assert_eq!(
            audio.audio_components[0].processing.scope_in,
            tt(5, time_base)
        );

        assert!(state.undo_timeline().expect("undo linked selection Trim"));
        let sequence = state.active_sequence().expect("sequence after Undo");
        assert_eq!(
            sequence.find_clip(video_id).expect("video").position,
            TimelineTime::ZERO
        );
        assert_eq!(
            sequence.find_clip(audio_id).expect("audio").position,
            sample_offset
        );
        assert!(!state.can_undo_action());
    }

    #[test]
    fn source_slip_action_reaches_the_author_transaction_and_undo() {
        let mut sequence = Sequence::new("slip command");
        let tb = sequence.time_base();
        let track_id = sequence.video_tracks[0].id;
        let mut clip = Clip::new(AssetId::new(), tt(5, tb), tt(10, tb)).unwrap();
        clip.set_source_origin(tt(4, tb)).unwrap();
        let clip_id = clip.id;
        sequence.video_tracks[0].add_clip(clip).unwrap();
        let mut state = AppState::new();
        let directory = tempfile::tempdir().unwrap();
        state.test_set_sequence(Some(sequence));
        state.test_set_asset_library(Some(
            mondrian_assets::AssetLibrary::open(directory.path().join("library")).unwrap(),
        ));
        state.selection.selected_clips =
            vec![SelectedClipRef { track_id, is_video_track: true, clip_id }];
        let edit = TimelineSelectionEdit::SlipClipsByFrames { delta_frames: -1 };
        assert!(state.can_apply_timeline_selection_edit(edit));
        let generation = state.project_author_generation();
        state.dispatch_action(timeline_slip_selected_clips_action(-1)).unwrap();
        assert_eq!(state.project_author_generation(), generation + 1);
        let clip = state.active_sequence().unwrap().find_clip(clip_id).unwrap();
        assert_eq!(clip.source_origin(), tt(3, tb));
        assert_eq!(clip.position, tt(5, tb));
        assert_eq!(clip.duration, tt(10, tb));
        assert!(state.undo_timeline().unwrap());
        assert_eq!(
            state.active_sequence().unwrap().find_clip(clip_id).unwrap().source_origin(),
            tt(4, tb)
        );
        state.test_set_asset_library(None);
    }

    #[test]
    fn slide_action_moves_placement_and_neighbor_edges_in_one_author_transaction() {
        let mut sequence = Sequence::new("slide command");
        let tb = sequence.time_base();
        let track_id = sequence.video_tracks[0].id;
        let mut ids = Vec::new();
        for start in [0, 10, 20] {
            let clip = Clip::new_solid_color(
                AssetId::new(),
                mondrian_core::Color::BLACK,
                tt(start, tb),
                tt(10, tb),
            )
            .unwrap();
            ids.push(clip.id);
            sequence.video_tracks[0].add_clip(clip).unwrap();
        }
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        state.selection.selected_clips =
            vec![SelectedClipRef { track_id, is_video_track: true, clip_id: ids[1] }];
        let edit = TimelineSelectionEdit::SlideClipsByFrames { delta_frames: 2 };
        assert!(state.can_apply_timeline_selection_edit(edit));
        let generation = state.project_author_generation();
        state.dispatch_action(timeline_slide_selected_clips_action(2)).unwrap();
        assert_eq!(state.project_author_generation(), generation + 1);
        let clips = &state.active_sequence().unwrap().video_tracks[0].clips;
        assert_eq!(clips[0].end_position().unwrap(), tt(12, tb));
        assert_eq!(clips[1].position, tt(12, tb));
        assert_eq!(clips[1].source_origin(), TimelineTime::ZERO);
        assert_eq!(clips[2].position, tt(22, tb));
        assert!(state.undo_timeline().unwrap());
        assert_eq!(
            state.active_sequence().unwrap().find_clip(ids[1]).unwrap().position,
            tt(10, tb)
        );
    }

    #[test]
    fn roll_admission_uses_the_same_resolved_cut_as_execution() {
        let mut sequence = Sequence::new("roll");
        let time_base = sequence.time_base();
        let track_id = sequence.video_tracks[0].id;
        let first = Clip::new_solid_color(
            AssetId::new(),
            mondrian_core::Color::BLACK,
            tt(0, time_base),
            tt(20, time_base),
        )
        .expect("first");
        let first_id = first.id;
        let second =
            Clip::new(AssetId::new(), tt(20, time_base), tt(20, time_base)).expect("second");
        sequence.video_tracks[0].add_clip(first).expect("first");
        sequence.video_tracks[0].add_clip(second).expect("second");
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        state.selection.selected_clips =
            vec![SelectedClipRef { track_id, is_video_track: true, clip_id: first_id }];

        state.seek(20).expect("seek current cut");
        assert!(!state.can_apply_timeline_selection_edit(TimelineSelectionEdit::RollCutToPlayhead));
        state.seek(25).expect("seek changed cut");
        assert!(state.can_apply_timeline_selection_edit(TimelineSelectionEdit::RollCutToPlayhead));
        state
            .dispatch_action(timeline_roll_selected_cut_to_playhead_action())
            .expect("roll admitted cut");
        assert_eq!(
            state.active_sequence().expect("sequence").video_tracks[0].clips[0].duration,
            tt(25, time_base)
        );
    }
}
