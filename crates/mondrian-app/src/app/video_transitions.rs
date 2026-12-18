//! Product authoring boundary for visual Transitions.
//!
//! This module owns source-handle admission and atomic AppState transactions.
//! Timeline persistence owns edit geometry; media/nested adapters own real
//! source extents; the renderer consumes only an already-admitted author plan.

use crate::app::AppMessage;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use mondrian_core::{
    ClipId, FramePosition, MondrianError, Rational, SequenceId, SequenceRevision, TimelineTime,
    TimelineTimeRange, VideoTransitionId,
};
use mondrian_editor_state::AuthoringSessionId;
use mondrian_timeline::{clip::Clip, VideoTransition, VideoTransitionType};
use parking_lot::Mutex;

use super::product_action::{VideoTransitionCreateRegisteredPayload, VideoTransitionHandlePolicy};
use super::AppState;

mod parameters;
pub(super) use parameters::editable_transition;

/// Result of one committed visual-Transition edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct VideoTransitionEditOutcome {
    /// Stable Transition identity.
    pub(super) transition_id: VideoTransitionId,
    /// Whether canonical author state changed.
    pub(super) changed: bool,
}

/// Current external source-handle state for one authored visual Transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoTransitionHandleState {
    /// Both endpoint sources can satisfy the complete authored range.
    Available,
    /// Sources resolved, but at least one lacks the authored handle interval.
    Insufficient,
    /// A recoverable external dependency could not be resolved exactly.
    Unresolved { reason: String },
    /// The in-memory author graph violates a structural Transition invariant.
    ///
    /// Validated production transactions cannot create this state. It remains
    /// explicit so recovery, diagnostics, and forged test fixtures never
    /// misreport corrupt author structure as an offline media dependency.
    InvalidAuthorState { reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VideoTransitionHandleDiagnosticsKey {
    authoring_session_id: AuthoringSessionId,
    author_generation: u64,
    sequence_id: SequenceId,
    sequence_revision: SequenceRevision,
    asset_library_instance: usize,
    asset_library_revision: u64,
}

#[derive(Debug)]
struct CachedVideoTransitionHandleDiagnostics {
    key: VideoTransitionHandleDiagnosticsKey,
    states: Arc<HashMap<VideoTransitionId, VideoTransitionHandleState>>,
}

/// Process-local memoization for immutable Transition-handle observations.
///
/// This cache is an Implementation detail of the visual-Transition Module. It
/// never becomes author state and publishes a result only when both author and
/// Asset Library revisions remain stable across preparation.
#[derive(Debug, Default)]
pub(super) struct VideoTransitionHandleDiagnosticsCache {
    entry: Mutex<Option<CachedVideoTransitionHandleDiagnostics>>,
}

impl VideoTransitionHandleDiagnosticsCache {
    fn get(
        &self,
        key: VideoTransitionHandleDiagnosticsKey,
    ) -> Option<Arc<HashMap<VideoTransitionId, VideoTransitionHandleState>>> {
        self.entry
            .lock()
            .as_ref()
            .and_then(|entry| (entry.key == key).then(|| Arc::clone(&entry.states)))
    }

    fn publish(
        &self,
        key: VideoTransitionHandleDiagnosticsKey,
        states: Arc<HashMap<VideoTransitionId, VideoTransitionHandleState>>,
    ) {
        *self.entry.lock() = Some(CachedVideoTransitionHandleDiagnostics { key, states });
    }

    #[cfg(test)]
    pub(super) fn clear(&self) {
        *self.entry.lock() = None;
    }
}

impl AppState {
    /// Revalidate only Transitions affected by a retime when their current
    /// external source extents are resolvable.
    ///
    /// Unresolved media remains recoverable author intent. A resolved but
    /// insufficient handle range rejects the author transaction.
    pub(crate) fn resolved_retimed_transition_source_extents(
        &self,
        sequence: &mondrian_timeline::sequence::Sequence,
        retimed_clip_ids: &[ClipId],
    ) -> mondrian_core::Result<HashMap<ClipId, Option<TimelineTimeRange>>> {
        let retimed = retimed_clip_ids.iter().copied().collect::<HashSet<_>>();
        let mut extents = HashMap::new();
        for transition in sequence.video_transitions.iter().filter(|transition| {
            transition.is_enabled
                && (retimed.contains(&transition.left) || retimed.contains(&transition.right))
        }) {
            let (_, _, left, right) =
                transition_endpoints(sequence, transition.left, transition.right)?;
            let Ok(left_extent) = self.transition_source_extent(left) else {
                continue;
            };
            let Ok(right_extent) = self.transition_source_extent(right) else {
                continue;
            };
            extents.insert(left.id, left_extent);
            extents.insert(right.id, right_extent);
        }
        Ok(extents)
    }
}

pub(super) fn validate_retimed_transition_handles_with_extents(
    sequence: &mondrian_timeline::sequence::Sequence,
    retimed_clip_ids: &[ClipId],
    source_extents: &HashMap<ClipId, Option<TimelineTimeRange>>,
) -> mondrian_core::Result<()> {
    let retimed = retimed_clip_ids.iter().copied().collect::<HashSet<_>>();
    for transition in sequence.video_transitions.iter().filter(|transition| {
        transition.is_enabled
            && (retimed.contains(&transition.left) || retimed.contains(&transition.right))
    }) {
        let (_, _, left, right) =
            transition_endpoints(sequence, transition.left, transition.right)?;
        let (Some(left_extent), Some(right_extent)) =
            (source_extents.get(&left.id), source_extents.get(&right.id))
        else {
            continue;
        };
        if !handles_satisfy(transition, left, right, *left_extent, *right_extent)? {
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "clip_retime_transition_handles".to_owned(),
                reason: format!(
                    "retime would exceed the resolved source handles of Transition {}",
                    transition.id
                ),
            });
        }
    }
    Ok(())
}

impl AppState {
    /// Lightweight selection admission for UI projections.
    ///
    /// Author mutations still revalidate the complete Transition contract at
    /// dispatch; this path performs no media or filesystem work.
    pub(super) fn video_transition_selection_available(
        &self,
        transition_id: VideoTransitionId,
    ) -> bool {
        self.active_sequence().is_some_and(|sequence| {
            sequence
                .video_transitions
                .iter()
                .any(|transition| transition.id == transition_id)
        })
    }

    /// Lightweight adjacent-edit admission for product surfaces.
    pub(super) fn video_transition_creation_available(
        &self,
        left_id: ClipId,
        right_id: ClipId,
    ) -> bool {
        let Some(sequence) = self.active_sequence() else {
            return false;
        };
        let Ok((_, locked, left, right)) = transition_endpoints(sequence, left_id, right_id) else {
            return false;
        };
        !locked
            && !sequence
                .video_transitions
                .iter()
                .any(|transition| transition.left == left_id && transition.right == right_id)
            && default_video_transition_range(left, right, sequence.settings.frame_rate).is_ok()
    }

    /// Observe registry metadata and author geometry only. Native processing and
    /// external source-handle resolution remain outside product availability.
    pub(super) fn registered_video_transition_creation_available(
        &self,
        payload: &VideoTransitionCreateRegisteredPayload,
    ) -> bool {
        let Some(sequence) = self.active_sequence() else {
            return false;
        };
        let Ok((_, locked, left, right)) =
            transition_endpoints(sequence, payload.left_clip_id, payload.right_clip_id)
        else {
            return false;
        };
        !locked
            && !sequence
                .video_transitions
                .iter()
                .any(|transition| transition.left == left.id && transition.right == right.id)
            && VideoTransition::cross_dissolve(left.id, right.id, payload.requested_range)
                .source_demand(left, right)
                .is_ok()
            && mondrian_effects::effect_definition_by_key(&payload.definition_key)
                .is_some_and(|definition| definition.supports_video_transition_evaluation())
    }

    /// Lightweight exact-range admission for product surfaces.
    pub(super) fn video_transition_range_edit_available(
        &self,
        transition_id: VideoTransitionId,
        requested_range: TimelineTimeRange,
    ) -> bool {
        let Some(sequence) = self.active_sequence() else {
            return false;
        };
        let Some(transition) = sequence
            .video_transitions
            .iter()
            .find(|transition| transition.id == transition_id)
        else {
            return false;
        };
        let Ok((_, locked, _, _)) =
            transition_endpoints(sequence, transition.left, transition.right)
        else {
            return false;
        };
        if locked || transition.sequence_range == requested_range {
            return false;
        }
        let mut candidate = transition.clone();
        candidate.sequence_range = requested_range;
        candidate.validate_definition_state().is_ok()
    }

    /// Lightweight removal admission for product surfaces.
    pub(super) fn video_transition_removal_available(
        &self,
        transition_id: VideoTransitionId,
    ) -> bool {
        let Some(sequence) = self.active_sequence() else {
            return false;
        };
        let Some(transition) = sequence
            .video_transitions
            .iter()
            .find(|transition| transition.id == transition_id)
        else {
            return false;
        };
        transition_endpoints(sequence, transition.left, transition.right)
            .is_ok_and(|(_, locked, _, _)| !locked)
    }

    /// Resolve current source-handle evidence for one authored Transition.
    ///
    /// This observation never repairs author state or changes the Transition
    /// range. Product surfaces use it for fail-closed diagnostics after relink
    /// or nested-Sequence edits change recoverable dependencies.
    pub fn video_transition_handle_state(
        &self,
        transition_id: VideoTransitionId,
    ) -> mondrian_core::Result<VideoTransitionHandleState> {
        let sequence = self.active_sequence().ok_or_else(no_active_sequence)?;
        sequence
            .video_transitions
            .iter()
            .find(|transition| transition.id == transition_id)
            .ok_or_else(|| transition_not_found(transition_id))?;
        self.video_transition_handle_states()
            .get(&transition_id)
            .cloned()
            .ok_or_else(|| transition_not_found(transition_id))
    }

    /// Prepare one immutable handle-diagnostics snapshot for the active
    /// Sequence rather than resolving every Transition independently from UI.
    ///
    /// The cache identity includes the open author lifetime, Project author
    /// generation, active Sequence revision, and exact Asset Library instance
    /// and revision. Nested-Sequence edits therefore invalidate the snapshot
    /// even when the active Sequence itself did not change.
    pub(crate) fn video_transition_handle_states(
        &self,
    ) -> Arc<HashMap<VideoTransitionId, VideoTransitionHandleState>> {
        // A library mutation can occur through another retained Arc. Retry a
        // bounded number of times and publish only a revision-stable result.
        for _ in 0..2 {
            let key_before = self.video_transition_handle_diagnostics_key();
            if let Some(key) = key_before
                && let Some(states) = self.video_transition_handle_diagnostics.get(key)
            {
                return states;
            }

            let states = Arc::new(self.prepare_video_transition_handle_states());
            let key_after = self.video_transition_handle_diagnostics_key();
            if let (Some(before), Some(after)) = (key_before, key_after) {
                if before == after {
                    self.video_transition_handle_diagnostics.publish(after, Arc::clone(&states));
                    return states;
                }
            } else if key_before.is_none() && key_after.is_none() {
                return states;
            }
        }

        // Diagnostics are advisory. Under continuous external library churn,
        // return a fresh uncached observation rather than blocking the UI.
        Arc::new(self.prepare_video_transition_handle_states())
    }

    fn video_transition_handle_diagnostics_key(
        &self,
    ) -> Option<VideoTransitionHandleDiagnosticsKey> {
        let sequence = self.active_sequence()?;
        let authoring_session_id = self.authoring_session_id()?;
        let library = self.asset_library_handle()?;
        let asset_library_revision = library.database_revision().ok()?;
        Some(VideoTransitionHandleDiagnosticsKey {
            authoring_session_id,
            author_generation: self.project_author_generation(),
            sequence_id: sequence.id,
            sequence_revision: sequence.revision,
            asset_library_instance: Arc::as_ptr(&library) as usize,
            asset_library_revision,
        })
    }

    fn prepare_video_transition_handle_states(
        &self,
    ) -> HashMap<VideoTransitionId, VideoTransitionHandleState> {
        let Some(sequence) = self.active_sequence() else {
            return HashMap::new();
        };
        sequence
            .video_transitions
            .iter()
            .map(|transition| {
                let state = self.evaluate_video_transition_handle_state(sequence, transition);
                (transition.id, state)
            })
            .collect()
    }

    fn evaluate_video_transition_handle_state(
        &self,
        sequence: &mondrian_timeline::sequence::Sequence,
        transition: &VideoTransition,
    ) -> VideoTransitionHandleState {
        let (_, _, left, right) =
            match transition_endpoints(sequence, transition.left, transition.right) {
                Ok(endpoints) => endpoints,
                Err(error) => {
                    return VideoTransitionHandleState::InvalidAuthorState {
                        reason: error.to_string(),
                    };
                }
            };
        if left.is_adjustment_layer() || right.is_adjustment_layer() {
            return VideoTransitionHandleState::InvalidAuthorState {
                reason: "Adjustment Layer cannot be a Transition endpoint".to_owned(),
            };
        }
        let extents = self.transition_source_extent(left).and_then(|left_extent| {
            self.transition_source_extent(right)
                .map(|right_extent| (left_extent, right_extent))
        });
        let (left_extent, right_extent) = match extents {
            Ok(extents) => extents,
            Err(error) => {
                return VideoTransitionHandleState::Unresolved { reason: error.to_string() };
            }
        };
        match handles_satisfy(transition, left, right, left_extent, right_extent) {
            Ok(true) => VideoTransitionHandleState::Available,
            Ok(false) => VideoTransitionHandleState::Insufficient,
            Err(error) => {
                VideoTransitionHandleState::InvalidAuthorState { reason: error.to_string() }
            }
        }
    }

    /// Create a centered, approximately one-second Cross Dissolve on the
    /// Sequence frame grid.
    ///
    /// The default is clamped only by endpoint placement geometry. Real source
    /// handles remain authoritative and are admitted with the fail-closed
    /// `Reject` policy; the UI must request shortening explicitly.
    pub(super) fn create_default_cross_dissolve(
        &mut self,
        left_id: ClipId,
        right_id: ClipId,
        handle_policy: VideoTransitionHandlePolicy,
    ) -> mondrian_core::Result<VideoTransitionEditOutcome> {
        let requested_range = self.default_video_transition_creation_range(left_id, right_id)?;
        self.create_cross_dissolve(left_id, right_id, requested_range, handle_policy)
    }

    /// Query the shared product default against the owning Sequence clock and
    /// ordered edit. UI projections never derive a second range/time policy.
    pub(crate) fn default_video_transition_creation_range(
        &self,
        left_id: ClipId,
        right_id: ClipId,
    ) -> mondrian_core::Result<TimelineTimeRange> {
        let sequence = self.active_sequence().ok_or_else(no_active_sequence)?;
        let (_, _, left, right) = transition_endpoints(sequence, left_id, right_id)?;
        default_video_transition_range(left, right, sequence.settings.frame_rate)
    }

    /// Create one Cross Dissolve between an ordered adjacent Clip pair.
    ///
    /// The entire operation, including an explicitly requested shortening, is
    /// one validated author transaction and therefore one Undo step.
    fn create_cross_dissolve(
        &mut self,
        left_id: ClipId,
        right_id: ClipId,
        requested_range: TimelineTimeRange,
        handle_policy: VideoTransitionHandlePolicy,
    ) -> mondrian_core::Result<VideoTransitionEditOutcome> {
        self.create_video_transition(
            VideoTransition::cross_dissolve(left_id, right_id, requested_range),
            handle_policy,
            "创建交叉溶解",
        )
    }

    pub(super) fn create_registered_video_transition(
        &mut self,
        payload: VideoTransitionCreateRegisteredPayload,
    ) -> mondrian_core::Result<VideoTransitionEditOutcome> {
        let sequence = self.active_sequence().ok_or_else(no_active_sequence)?;
        let geometry = super::animation_state::effect_project_geometry(
            &sequence.settings,
            "video_transition_create_registered",
        )?;
        let author = mondrian_effects::instantiate_video_transition_definition(
            &payload.definition_key,
            Some(geometry),
        )
        .map_err(|error| MondrianError::WorkflowStepFailed {
            step_id: "video_transition_create_registered".to_owned(),
            reason: error.to_string(),
        })?;
        self.create_video_transition(
            VideoTransition {
                id: VideoTransitionId::new(),
                left: payload.left_clip_id,
                right: payload.right_clip_id,
                sequence_range: payload.requested_range,
                transition_type: VideoTransitionType::External {
                    definition_id: payload.definition_key,
                },
                properties: author.properties,
                params: author.params,
                is_enabled: true,
            },
            payload.handle_policy,
            "创建注册转场",
        )
    }

    /// Every Transition kind shares source-handle admission, author validation,
    /// commit/rollback and the existing history boundary.
    fn create_video_transition(
        &mut self,
        mut transition: VideoTransition,
        handle_policy: VideoTransitionHandlePolicy,
        description: &str,
    ) -> mondrian_core::Result<VideoTransitionEditOutcome> {
        let (applied_range, was_shortened) = {
            let sequence = self.active_sequence().ok_or_else(no_active_sequence)?;
            let (track_id, track_locked, left, right) =
                transition_endpoints(sequence, transition.left, transition.right)?;
            if track_locked {
                return Err(MondrianError::TrackLocked { track_id: track_id.to_string() });
            }
            let left_extent = self.transition_source_extent(left)?;
            let right_extent = self.transition_source_extent(right)?;
            admit_transition_range(
                left,
                right,
                transition.sequence_range,
                left_extent,
                right_extent,
                handle_policy,
            )?
        };
        transition.sequence_range = applied_range;
        let transition_id = transition.id;
        let _sequence_id = self.commit_active_sequence_edit(description, |sequence| {
            sequence.video_transitions.push(transition);
            sequence.validate_author_identities()?;
            Ok(sequence.id)
        })?;
        if was_shortened {
            self.set_status_hint(AppMessage::new("status-transition-shortened"), false);
        }
        Ok(VideoTransitionEditOutcome { transition_id, changed: true })
    }

    /// Change one Transition range after re-running exact source-handle admission.
    pub(super) fn set_video_transition_range(
        &mut self,
        transition_id: VideoTransitionId,
        requested_range: TimelineTimeRange,
        handle_policy: VideoTransitionHandlePolicy,
    ) -> mondrian_core::Result<VideoTransitionEditOutcome> {
        let (applied_range, was_shortened, current_range) = {
            let sequence = self.active_sequence().ok_or_else(no_active_sequence)?;
            let transition = sequence
                .video_transitions
                .iter()
                .find(|transition| transition.id == transition_id)
                .ok_or_else(|| transition_not_found(transition_id))?;
            let (_, track_locked, left, right) =
                transition_endpoints(sequence, transition.left, transition.right)?;
            if track_locked {
                return Err(MondrianError::WorkflowStepFailed {
                    step_id: "set_video_transition_range".to_owned(),
                    reason: "Transition endpoint Track is locked".to_owned(),
                });
            }
            let left_extent = self.transition_source_extent(left)?;
            let right_extent = self.transition_source_extent(right)?;
            let (applied_range, was_shortened) = admit_transition_range(
                left,
                right,
                requested_range,
                left_extent,
                right_extent,
                handle_policy,
            )?;
            (applied_range, was_shortened, transition.sequence_range)
        };
        if applied_range == current_range {
            return Ok(VideoTransitionEditOutcome { transition_id, changed: false });
        }
        let _sequence_id = self.commit_active_sequence_edit("调整视频转场", |sequence| {
            let transition = sequence
                .video_transitions
                .iter_mut()
                .find(|transition| transition.id == transition_id)
                .ok_or_else(|| transition_not_found(transition_id))?;
            transition.sequence_range = applied_range;
            sequence.validate_author_identities()?;
            Ok(sequence.id)
        })?;
        if was_shortened {
            self.set_status_hint(AppMessage::new("status-transition-shortened"), false);
        }
        Ok(VideoTransitionEditOutcome { transition_id, changed: true })
    }

    /// Delete one visual Transition as a single author transaction.
    pub(super) fn remove_video_transition(
        &mut self,
        transition_id: VideoTransitionId,
    ) -> mondrian_core::Result<()> {
        {
            let sequence = self.active_sequence().ok_or_else(no_active_sequence)?;
            let transition = sequence
                .video_transitions
                .iter()
                .find(|transition| transition.id == transition_id)
                .ok_or_else(|| transition_not_found(transition_id))?;
            let (_, track_locked, _, _) =
                transition_endpoints(sequence, transition.left, transition.right)?;
            if track_locked {
                return Err(MondrianError::WorkflowStepFailed {
                    step_id: "remove_video_transition".to_owned(),
                    reason: "Transition endpoint Track is locked".to_owned(),
                });
            }
        }
        let _sequence_id = self.commit_active_sequence_edit("删除视频转场", |sequence| {
            let index = sequence
                .video_transitions
                .iter()
                .position(|transition| transition.id == transition_id)
                .ok_or_else(|| transition_not_found(transition_id))?;
            sequence.video_transitions.remove(index);
            Ok(sequence.id)
        })?;
        Ok(())
    }

    fn transition_source_extent(
        &self,
        clip: &Clip,
    ) -> mondrian_core::Result<Option<TimelineTimeRange>> {
        match &clip.content {
            mondrian_core::timeline_data::ClipContent::SolidColor { .. }
            | mondrian_core::timeline_data::ClipContent::BasicTitle { .. } => Ok(None),
            mondrian_core::timeline_data::ClipContent::AdjustmentLayer { .. } => {
                Err(MondrianError::WorkflowStepFailed {
                    step_id: "video_transition_source_extent".to_owned(),
                    reason: "Adjustment Layer cannot be a Transition endpoint".to_owned(),
                })
            }
            mondrian_core::timeline_data::ClipContent::NestedSequence { sequence_id, .. } => {
                let child = self.sequence_by_id(*sequence_id).ok_or_else(|| {
                    MondrianError::WorkflowStepFailed {
                        step_id: "video_transition_source_extent".to_owned(),
                        reason: format!("nested Sequence does not exist: {sequence_id}"),
                    }
                })?;
                Ok(Some(TimelineTimeRange::new(
                    TimelineTime::ZERO,
                    child.total_duration()?,
                )?))
            }
            mondrian_core::timeline_data::ClipContent::Media { asset_id, .. } => {
                let library =
                    self.asset_library().ok_or_else(|| MondrianError::WorkflowStepFailed {
                        step_id: "video_transition_source_extent".to_owned(),
                        reason: "素材库未连接".to_owned(),
                    })?;
                let asset = library.get_asset(*asset_id)?.ok_or_else(|| {
                    MondrianError::WorkflowStepFailed {
                        step_id: "video_transition_source_extent".to_owned(),
                        reason: format!("Transition source asset does not exist: {asset_id}"),
                    }
                })?;
                let Some(video) = asset.media_probe().and_then(|probe| probe.primary_video())
                else {
                    return Err(MondrianError::WorkflowStepFailed {
                        step_id: "video_transition_source_extent".to_owned(),
                        reason: format!(
                            "Transition source has no coherent video probe: {asset_id}"
                        ),
                    });
                };
                if video.total_frames == Some(1) {
                    return Ok(None);
                }
                let Some(duration) = video.duration.filter(|duration| !duration.is_zero()) else {
                    return Err(MondrianError::WorkflowStepFailed {
                        step_id: "video_transition_source_extent".to_owned(),
                        reason: format!("Transition video-stream duration is unknown: {asset_id}"),
                    });
                };
                Ok(Some(TimelineTimeRange::new(
                    TimelineTime::ZERO,
                    timeline_time_from_duration(duration)?,
                )?))
            }
        }
    }
}

fn default_video_transition_range(
    left: &Clip,
    right: &Clip,
    frame_rate: Rational,
) -> mondrian_core::Result<TimelineTimeRange> {
    if frame_rate.num <= 0 || frame_rate.den <= 0 {
        return Err(MondrianError::WorkflowStepFailed {
            step_id: "default_video_transition_range".to_owned(),
            reason: "Sequence frame rate must be positive".to_owned(),
        });
    }
    let rounded_frames_per_second =
        frame_rate.num.checked_add(frame_rate.den / 2).ok_or_else(|| {
            MondrianError::WorkflowStepFailed {
                step_id: "default_video_transition_range".to_owned(),
                reason: "Sequence frame rate exceeds the default-duration range".to_owned(),
            }
        })? / frame_rate.den;
    let total_frames = rounded_frames_per_second.max(1);
    let outgoing_frames = total_frames / 2;
    let incoming_frames = total_frames - outgoing_frames;
    let time_base = Rational::new(frame_rate.den, frame_rate.num);
    let outgoing =
        TimelineTime::from_frame_position(FramePosition::new(outgoing_frames, time_base))?;
    let incoming =
        TimelineTime::from_frame_position(FramePosition::new(incoming_frames, time_base))?;
    let cut = left.end_position()?;
    if right.position != cut {
        return Err(MondrianError::WorkflowStepFailed {
            step_id: "default_video_transition_range".to_owned(),
            reason: "Transition endpoints do not share one exact edit".to_owned(),
        });
    }
    let start = cut.checked_sub(outgoing)?.max(left.position);
    let end = cut.checked_add(incoming)?.min(right.end_position()?);
    if end <= start {
        return Err(MondrianError::WorkflowStepFailed {
            step_id: "default_video_transition_range".to_owned(),
            reason: "adjacent Clips cannot contain a non-empty Transition".to_owned(),
        });
    }
    TimelineTimeRange::new(start, end.checked_sub(start)?).map_err(Into::into)
}

fn transition_endpoints(
    sequence: &mondrian_timeline::sequence::Sequence,
    left_id: ClipId,
    right_id: ClipId,
) -> mondrian_core::Result<(mondrian_core::TrackId, bool, &Clip, &Clip)> {
    for track in &sequence.video_tracks {
        let Some(left_index) = track.clips.iter().position(|clip| clip.id == left_id) else {
            continue;
        };
        let Some(right_index) = track.clips.iter().position(|clip| clip.id == right_id) else {
            break;
        };
        if left_index.checked_add(1) != Some(right_index) {
            break;
        }
        return Ok((
            track.id,
            track.is_locked,
            &track.clips[left_index],
            &track.clips[right_index],
        ));
    }
    Err(MondrianError::WorkflowStepFailed {
        step_id: "video_transition_endpoints".to_owned(),
        reason: "Transition endpoints must be an ordered adjacent pair on one video Track"
            .to_owned(),
    })
}

fn admit_transition_range(
    left: &Clip,
    right: &Clip,
    requested: TimelineTimeRange,
    left_extent: Option<TimelineTimeRange>,
    right_extent: Option<TimelineTimeRange>,
    policy: VideoTransitionHandlePolicy,
) -> mondrian_core::Result<(TimelineTimeRange, bool)> {
    let requested_transition = VideoTransition::cross_dissolve(left.id, right.id, requested);
    requested_transition.validate_definition_state()?;
    if handles_satisfy(
        &requested_transition,
        left,
        right,
        left_extent,
        right_extent,
    )? {
        return Ok((requested, false));
    }
    if policy == VideoTransitionHandlePolicy::Reject {
        return Err(MondrianError::WorkflowStepFailed {
            step_id: "video_transition_handle_admission".to_owned(),
            reason: "requested Transition range exceeds available source handles".to_owned(),
        });
    }

    let mut admitted = requested;
    for (clip, extent) in [(left, left_extent), (right, right_extent)] {
        let Some(extent) = extent else {
            continue;
        };
        let Some(allowed) = source_extent_in_sequence_time(clip, extent)? else {
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "video_transition_handle_admission".to_owned(),
                reason: "Transition endpoint has no usable source sample".to_owned(),
            });
        };
        admitted = intersect_ranges(admitted, allowed)?.ok_or_else(|| {
            MondrianError::WorkflowStepFailed {
                step_id: "video_transition_handle_admission".to_owned(),
                reason: "available source handles cannot produce a non-empty Transition".to_owned(),
            }
        })?;
    }
    let cut = left.end_position()?;
    if admitted.start > cut || admitted.end()? < cut {
        return Err(MondrianError::WorkflowStepFailed {
            step_id: "video_transition_handle_admission".to_owned(),
            reason: "shortening source handles would move the Transition away from its edit"
                .to_owned(),
        });
    }
    let admitted_transition = VideoTransition::cross_dissolve(left.id, right.id, admitted);
    if !handles_satisfy(&admitted_transition, left, right, left_extent, right_extent)? {
        return Err(MondrianError::WorkflowStepFailed {
            step_id: "video_transition_handle_admission".to_owned(),
            reason: "shortened Transition still exceeds source handles".to_owned(),
        });
    }
    Ok((admitted, admitted != requested))
}

fn handles_satisfy(
    transition: &VideoTransition,
    left: &Clip,
    right: &Clip,
    left_extent: Option<TimelineTimeRange>,
    right_extent: Option<TimelineTimeRange>,
) -> mondrian_core::Result<bool> {
    let demand = transition.source_demand(left, right)?;
    let left_extent = left_extent.unwrap_or(expand_empty_demand(demand.left)?);
    let right_extent = right_extent.unwrap_or(expand_empty_demand(demand.right)?);
    Ok(transition
        .validate_source_extents(left, right, left_extent, right_extent)
        .is_ok())
}

fn expand_empty_demand(demand: TimelineTimeRange) -> mondrian_core::Result<TimelineTimeRange> {
    if demand.is_empty() {
        Ok(TimelineTimeRange::new(demand.start, TimelineTime::ONE)?)
    } else {
        Ok(demand)
    }
}

fn source_extent_in_sequence_time(
    clip: &Clip,
    extent: TimelineTimeRange,
) -> mondrian_core::Result<Option<TimelineTimeRange>> {
    if clip.source_time_scale().numerator() == 0 {
        let end = extent.end()?;
        let admitted = match clip.source_sampling_boundary() {
            mondrian_core::SourceSamplingBoundary::Covering => {
                clip.source_origin() >= extent.start && clip.source_origin() < end
            }
            mondrian_core::SourceSamplingBoundary::StrictPredecessor => {
                clip.source_origin() > extent.start && clip.source_origin() <= end
            }
        };
        return Ok(admitted.then_some(TimelineTimeRange::new(clip.position, clip.duration)?));
    }
    let first = clip.source_to_timeline_time(extent.start)?;
    let second = clip.source_to_timeline_time(extent.end()?)?;
    let start = first.min(second);
    let end = first.max(second);
    if end <= start {
        return Ok(None);
    }
    Ok(Some(TimelineTimeRange::new(
        start,
        end.checked_sub(start)?,
    )?))
}

fn intersect_ranges(
    left: TimelineTimeRange,
    right: TimelineTimeRange,
) -> mondrian_core::Result<Option<TimelineTimeRange>> {
    let start = left.start.max(right.start);
    let end = left.end()?.min(right.end()?);
    if end <= start {
        return Ok(None);
    }
    Ok(Some(TimelineTimeRange::new(
        start,
        end.checked_sub(start)?,
    )?))
}

fn timeline_time_from_duration(duration: Duration) -> mondrian_core::Result<TimelineTime> {
    let nanos = duration.as_nanos();
    let numerator = i64::try_from(nanos).map_err(|_| MondrianError::WorkflowStepFailed {
        step_id: "video_transition_source_extent".to_owned(),
        reason: "source duration exceeds exact Timeline Time range".to_owned(),
    })?;
    Ok(TimelineTime::new(numerator, 1_000_000_000)?)
}

fn no_active_sequence() -> MondrianError {
    MondrianError::WorkflowStepFailed {
        step_id: "video_transition_authoring".to_owned(),
        reason: "当前无项目".to_owned(),
    }
}

fn transition_not_found(id: VideoTransitionId) -> MondrianError {
    MondrianError::WorkflowStepFailed {
        step_id: "video_transition_authoring".to_owned(),
        reason: format!("video Transition does not exist: {id}"),
    }
}

#[cfg(test)]
mod curve_tests;
#[cfg(test)]
mod parameter_tests;
#[cfg(test)]
mod registered_tests;

#[cfg(test)]
mod tests {
    use mondrian_core::AssetId;

    use super::*;

    fn tt(frame: i64) -> TimelineTime {
        TimelineTime::new(frame, 25).expect("test time")
    }

    #[test]
    fn default_cross_dissolve_is_centered_on_the_sequence_frame_grid() {
        let left = Clip::new(AssetId::new(), tt(0), tt(50)).expect("left");
        let right = Clip::new(AssetId::new(), tt(50), tt(50)).expect("right");

        let range =
            default_video_transition_range(&left, &right, Rational::FPS_25).expect("default range");

        assert_eq!(
            range,
            TimelineTimeRange::new(tt(38), tt(25)).expect("expected")
        );
    }

    #[test]
    fn default_cross_dissolve_clamps_only_to_clip_placement_geometry() {
        let left = Clip::new(AssetId::new(), tt(0), tt(5)).expect("left");
        let right = Clip::new(AssetId::new(), tt(5), tt(3)).expect("right");

        let range =
            default_video_transition_range(&left, &right, Rational::FPS_25).expect("default range");

        assert_eq!(
            range,
            TimelineTimeRange::new(tt(0), tt(8)).expect("expected")
        );
    }

    #[test]
    fn handle_admission_rejects_by_default_and_shortens_only_explicitly() {
        let left = Clip::new(AssetId::new(), tt(0), tt(10)).expect("left");
        let mut right = Clip::new(AssetId::new(), tt(10), tt(10)).expect("right");
        right.set_source_origin(tt(5)).expect("set source origin");
        let requested = TimelineTimeRange::new(tt(8), tt(4)).expect("requested");
        let left_extent = TimelineTimeRange::new(tt(0), tt(11)).expect("left extent");
        let right_extent = TimelineTimeRange::new(tt(4), tt(20)).expect("right extent");

        assert!(admit_transition_range(
            &left,
            &right,
            requested,
            Some(left_extent),
            Some(right_extent),
            VideoTransitionHandlePolicy::Reject,
        )
        .is_err());
        let (admitted, shortened) = admit_transition_range(
            &left,
            &right,
            requested,
            Some(left_extent),
            Some(right_extent),
            VideoTransitionHandlePolicy::ShortenToAvailable,
        )
        .expect("explicit shortening");
        assert!(shortened);
        assert_eq!(
            admitted,
            TimelineTimeRange::new(tt(9), tt(2)).expect("shortened range")
        );
    }

    #[test]
    fn app_transition_edits_are_atomic_and_undoable() {
        let mut state = AppState::default();
        state.test_ensure_authoring();
        let (sequence_id, left_id, right_id, requested) = {
            let sequence = state.active_sequence_mut_uncommitted().expect("test Sequence");
            let left = Clip::new_solid_color(
                AssetId::new(),
                mondrian_core::Color::from_rgba8(255, 0, 0, 255),
                tt(0),
                tt(10),
            )
            .expect("left");
            let right = Clip::new_solid_color(
                AssetId::new(),
                mondrian_core::Color::from_rgba8(0, 0, 255, 255),
                tt(10),
                tt(10),
            )
            .expect("right");
            let (left_id, right_id) = (left.id, right.id);
            sequence.video_tracks[0].add_clip(left).expect("left placement");
            sequence.video_tracks[0].add_clip(right).expect("right placement");
            (
                sequence.id,
                left_id,
                right_id,
                TimelineTimeRange::new(tt(8), tt(4)).expect("requested"),
            )
        };

        let created = state
            .create_cross_dissolve(
                left_id,
                right_id,
                requested,
                VideoTransitionHandlePolicy::Reject,
            )
            .expect("create Transition");
        let selected = state
            .select_video_transition_by_id(created.transition_id)
            .expect("select Transition");
        assert_eq!(selected.transition_id, created.transition_id);
        assert_eq!(
            state
                .video_transition_handle_state(created.transition_id)
                .expect("handle state"),
            VideoTransitionHandleState::Available
        );
        let first_handle_snapshot = state.video_transition_handle_states();
        let repeated_handle_snapshot = state.video_transition_handle_states();
        assert!(Arc::ptr_eq(
            &first_handle_snapshot,
            &repeated_handle_snapshot
        ));
        assert!(state.selection.selected_clips.is_empty());
        assert!(state.selection.selected_track_ids.is_empty());
        assert_eq!(
            state.sequence_by_id(sequence_id).expect("sequence").video_transitions.len(),
            1
        );
        assert!(state.undo_timeline().expect("undo create"));
        let after_undo_handle_snapshot = state.video_transition_handle_states();
        assert!(!Arc::ptr_eq(
            &first_handle_snapshot,
            &after_undo_handle_snapshot
        ));
        assert!(after_undo_handle_snapshot.is_empty());
        assert!(state
            .sequence_by_id(sequence_id)
            .expect("sequence")
            .video_transitions
            .is_empty());
        assert!(state.selected_video_transition().is_none());
        assert!(state.redo_timeline().expect("redo create"));
        state
            .select_video_transition_by_id(created.transition_id)
            .expect("select restored Transition");
        state
            .dispatch_action(mondrian_editor_state::Action::DeleteSelection)
            .expect("delete selected Transition");
        assert!(state
            .sequence_by_id(sequence_id)
            .expect("sequence")
            .video_transitions
            .is_empty());
        assert!(state.selection.selected_video_transition.is_none());
        assert!(state.undo_timeline().expect("undo delete"));
        assert_eq!(
            state.sequence_by_id(sequence_id).expect("sequence").video_transitions.len(),
            1
        );
    }

    #[test]
    fn handle_snapshot_reports_invalid_author_structure_separately_from_offline_media() {
        let mut state = AppState::default();
        state.test_ensure_authoring();
        let transition_id = {
            let sequence = state.active_sequence_mut_uncommitted().expect("test Sequence");
            let left = Clip::new_solid_color(
                AssetId::new(),
                mondrian_core::Color::from_rgba8(255, 0, 0, 255),
                tt(0),
                tt(10),
            )
            .expect("left");
            let middle = Clip::new_solid_color(
                AssetId::new(),
                mondrian_core::Color::from_rgba8(0, 255, 0, 255),
                tt(10),
                tt(10),
            )
            .expect("middle");
            let right = Clip::new_solid_color(
                AssetId::new(),
                mondrian_core::Color::from_rgba8(0, 0, 255, 255),
                tt(20),
                tt(10),
            )
            .expect("right");
            let transition = VideoTransition::cross_dissolve(
                left.id,
                right.id,
                TimelineTimeRange::new(tt(8), tt(4)).expect("range"),
            );
            let transition_id = transition.id;
            sequence.video_tracks[0].add_clip(left).expect("left placement");
            sequence.video_tracks[0].add_clip(middle).expect("middle placement");
            sequence.video_tracks[0].add_clip(right).expect("right placement");
            sequence.video_transitions.push(transition);
            transition_id
        };

        let states = state.video_transition_handle_states();
        assert!(matches!(
            states.get(&transition_id),
            Some(VideoTransitionHandleState::InvalidAuthorState { reason })
                if reason.contains("ordered adjacent pair")
        ));
    }

    #[test]
    fn product_actions_preserve_exact_ranges_and_elide_noop_transactions() {
        use crate::app::product_action::{
            ProductAction, VideoTransitionCreateCrossDissolvePayload, VideoTransitionProductAction,
            VideoTransitionSetRangePayload, VideoTransitionTargetPayload,
        };

        let mut state = AppState::default();
        state.test_ensure_authoring();
        let (left_id, right_id) = {
            let sequence = state.active_sequence_mut_uncommitted().expect("test Sequence");
            let left = Clip::new_solid_color(
                AssetId::new(),
                mondrian_core::Color::from_rgba8(255, 0, 0, 255),
                tt(0),
                tt(10),
            )
            .expect("left");
            let right = Clip::new_solid_color(
                AssetId::new(),
                mondrian_core::Color::from_rgba8(0, 0, 255, 255),
                tt(10),
                tt(10),
            )
            .expect("right");
            let ids = (left.id, right.id);
            sequence.video_tracks[0].add_clip(left).expect("left placement");
            sequence.video_tracks[0].add_clip(right).expect("right placement");
            ids
        };

        let create =
            ProductAction::VideoTransition(VideoTransitionProductAction::CreateCrossDissolve(
                VideoTransitionCreateCrossDissolvePayload {
                    left_clip_id: left_id,
                    right_clip_id: right_id,
                    handle_policy: VideoTransitionHandlePolicy::Reject,
                },
            ));
        assert!(state.product_action_availability().allows(&create));
        state
            .dispatch_action(create.into_external_action())
            .expect("create through product seam");
        let transition_id = state
            .selected_video_transition()
            .expect("created Transition is selected")
            .transition_id;

        let exact_range = TimelineTimeRange::new(
            TimelineTime::new(7, 20).expect("subframe start"),
            TimelineTime::new(1, 10).expect("subframe duration"),
        )
        .expect("exact range");
        let set_range = ProductAction::VideoTransition(VideoTransitionProductAction::SetRange(
            VideoTransitionSetRangePayload {
                transition_id,
                requested_range: exact_range,
                handle_policy: VideoTransitionHandlePolicy::Reject,
            },
        ));
        assert!(state.product_action_availability().allows(&set_range));
        let history_before = state.authoring_history().expect("history").diagnostics().undo_entries;
        state
            .dispatch_action(set_range.clone().into_external_action())
            .expect("write exact range through product seam");
        let transition = state
            .active_sequence()
            .expect("Sequence")
            .video_transitions
            .iter()
            .find(|transition| transition.id == transition_id)
            .expect("Transition");
        assert_eq!(transition.sequence_range, exact_range);
        assert_eq!(
            state.authoring_history().expect("history").diagnostics().undo_entries,
            history_before + 1
        );

        assert!(!state.product_action_availability().allows(&set_range));
        let history_before_noop =
            state.authoring_history().expect("history").diagnostics().undo_entries;
        assert!(matches!(
            state.dispatch_action(set_range.into_external_action()),
            Err(MondrianError::ActionNotExecuted { .. })
        ));
        assert_eq!(
            state.authoring_history().expect("history").diagnostics().undo_entries,
            history_before_noop
        );

        let remove = ProductAction::VideoTransition(VideoTransitionProductAction::Remove(
            VideoTransitionTargetPayload { transition_id },
        ));
        assert!(state.product_action_availability().allows(&remove));
        state
            .dispatch_action(remove.into_external_action())
            .expect("remove through product seam");
        assert!(state.active_sequence().expect("Sequence").video_transitions.is_empty());
        assert!(state.selected_video_transition().is_none());
    }
}
