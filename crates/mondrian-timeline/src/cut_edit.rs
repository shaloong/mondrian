//! Validated exact cut edits: Split, Roll, Slip, Slide, and edge Trim.
//!
//! These algorithms are the only production authority for their author
//! semantics. Product Adapters lower frame-grid pointer gestures to exact
//! [`TimelineTime`] at their own seam before calling; every operation runs
//! against a detached authoring candidate inside one Author Transaction and
//! never observes playback, persistence, or media execution state.
//!
//! Roll and Slide carry a caller-declared `minimum_duration` gesture policy
//! so the domain stays free of frame-grid assumptions while the product can
//! keep gestures from creating slivers shorter than one Sequence frame.

use crate::clip::TrimEdge;
use crate::clip_fragment::split_clip_at;
use crate::{Clip, Sequence, Track};
use mondrian_core::{ClipId, MondrianError, TimelineTime, TrackId};
use std::collections::{HashMap, HashSet, VecDeque};

mod edge_motion;
use edge_motion::{prepare_motion_replacements, resolve_common_motion, EdgeMotion};
pub use edge_motion::{prepare_trimmed_clip_at_time, trim_edge_delta_bounds, CutSourceExtent};

/// Deterministic request to split one Clip at an exact Sequence time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplitEditRequest {
    /// Clip to split.
    pub clip_id: ClipId,
    /// Exact split boundary; must be strictly inside the Clip placement.
    pub at: TimelineTime,
}

/// Structural evidence of one executed Split.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplitEditOutcome {
    /// Track that owned the split Clip.
    pub track_id: TrackId,
    /// Whether the split Clip lives on a video Track.
    pub is_video_track: bool,
    /// Stable identity retained by the left fragment.
    pub left_clip_id: ClipId,
    /// Fresh identity assigned to the right fragment.
    ///
    /// The right fragment's link group is always cleared; grouping the right
    /// fragments of a multi-member Split is the caller's editorial decision.
    pub right_clip_id: ClipId,
}

/// Which boundary of the selected Clip owns the Roll request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RollEditBoundary {
    /// Pick the available adjacent cut nearest the requested playhead.
    Nearest,
    /// Preserve the exact edge captured by a pointer gesture.
    Edge(TrimEdge),
}

/// Deterministic request to roll one cut between two adjacent Clips.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RollEditRequest {
    /// Clip adjacent to the cut.
    pub clip_id: ClipId,
    /// Boundary selection remains fixed for the lifetime of an explicit edge gesture.
    pub boundary: RollEditBoundary,
    /// Requested cut position, clamped to the executable boundary window.
    pub target: TimelineTime,
    /// Positive minimum duration each side of the cut must retain.
    pub minimum_duration: TimelineTime,
}

/// Structural evidence of one executed Roll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RollEditOutcome {
    /// Clip left of the rolled cut.
    pub left_clip_id: ClipId,
    /// Clip right of the rolled cut.
    pub right_clip_id: ClipId,
    /// Cut position before the edit.
    pub previous_cut: TimelineTime,
    /// Cut position after the edit.
    pub new_cut: TimelineTime,
}

/// Deterministic request to slip one Clip's source window in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlipEditRequest {
    /// Clip to slip.
    pub clip_id: ClipId,
    /// Signed source-origin displacement in exact author time.
    pub delta: TimelineTime,
    /// Total source extent when the caller can prove one (bounded media);
    /// `None` admits an unbounded positive slip.
    pub estimated_total_source_extent: Option<TimelineTime>,
}

/// Structural evidence of one executed Slip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlipEditOutcome {
    /// Slipped Clip.
    pub clip_id: ClipId,
    /// Source origin before the edit.
    pub previous_source_origin: TimelineTime,
    /// Source origin after the edit.
    pub new_source_origin: TimelineTime,
}

/// Structural evidence of one executed Slide.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlideEditOutcome {
    /// Slid Clip.
    pub clip_id: ClipId,
    /// Placement before the edit.
    pub previous_position: TimelineTime,
    /// Placement after the edit.
    pub new_position: TimelineTime,
}

/// Fail-closed Split/Roll/Slip/Slide validation or execution failure.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CutEditError {
    /// The addressed Clip does not exist in the Sequence.
    #[error("Clip {clip_id} does not exist in the Sequence")]
    UnknownClip {
        /// Addressed Clip.
        clip_id: ClipId,
    },
    /// The owning Track is locked.
    #[error("Track {track_id} is locked")]
    LockedTrack {
        /// Owning Track.
        track_id: TrackId,
    },
    /// The boundary is not strictly inside the Clip placement.
    #[error("Split boundary must be strictly inside the Clip placement")]
    SplitOutOfRange,
    /// Slip target carries no bounded source window (Adjustment Layer).
    #[error("Adjustment Layer Clips have no slip source window")]
    AdjustmentLayerSlip,
    /// The request violates a structural precondition (non-positive minimum
    /// duration, non-adjacent neighbours, or an Adjustment Layer target).
    #[error("cut edit rejected: {reason}")]
    InvalidRequest {
        /// Concrete machine-readable reason.
        reason: String,
    },
    /// Exact-time arithmetic overflowed.
    #[error("cut edit time arithmetic overflowed")]
    TimeOverflow,
}

/// One located Clip slot inside a Sequence.
#[derive(Debug, Clone, Copy)]
struct ClipSlot {
    is_video_track: bool,
    track_index: usize,
    clip_index: usize,
}

fn locate_clip(sequence: &Sequence, clip_id: ClipId) -> Option<ClipSlot> {
    for (track_index, track) in sequence.video_tracks.iter().enumerate() {
        if let Some(clip_index) = track.clips.iter().position(|clip| clip.id == clip_id) {
            return Some(ClipSlot { is_video_track: true, track_index, clip_index });
        }
    }
    for (track_index, track) in sequence.audio_tracks.iter().enumerate() {
        if let Some(clip_index) = track.clips.iter().position(|clip| clip.id == clip_id) {
            return Some(ClipSlot { is_video_track: false, track_index, clip_index });
        }
    }
    None
}

fn track_mut<'a>(sequence: &'a mut Sequence, slot: &ClipSlot) -> &'a mut Track {
    if slot.is_video_track {
        &mut sequence.video_tracks[slot.track_index]
    } else {
        &mut sequence.audio_tracks[slot.track_index]
    }
}

fn track_ref<'a>(sequence: &'a Sequence, slot: &ClipSlot) -> &'a Track {
    if slot.is_video_track {
        &sequence.video_tracks[slot.track_index]
    } else {
        &sequence.audio_tracks[slot.track_index]
    }
}

fn locked_error(track: &Track) -> CutEditError {
    CutEditError::LockedTrack { track_id: track.id }
}

fn overflow<T, E>(result: Result<T, E>) -> Result<T, CutEditError> {
    result.map_err(|_| CutEditError::TimeOverflow)
}

/// Whether one exact Split can execute against current author state.
pub fn assess_split_edit(
    sequence: &Sequence,
    request: &SplitEditRequest,
) -> Result<(), CutEditError> {
    let Some(slot) = locate_clip(sequence, request.clip_id) else {
        return Err(CutEditError::UnknownClip { clip_id: request.clip_id });
    };
    let track = track_ref(sequence, &slot);
    if track.is_locked {
        return Err(locked_error(track));
    }
    let clip = &track.clips[slot.clip_index];
    let end = overflow(clip.end_position())?;
    if request.at <= clip.position || request.at >= end {
        return Err(CutEditError::SplitOutOfRange);
    }
    Ok(())
}

/// Split one Clip at an exact Sequence time.
///
/// The left fragment retains the incoming identity; the right fragment
/// receives fresh placement-local identities, cleared inner edge fades, and a
/// cleared link group. Track membership, order, and all other Clips are
/// unchanged.
pub fn apply_split_edit(
    sequence: &mut Sequence,
    request: &SplitEditRequest,
) -> Result<SplitEditOutcome, CutEditError> {
    assess_split_edit(sequence, request)?;
    let slot = locate_clip(sequence, request.clip_id).expect("assessment located the Clip");
    let track = track_mut(sequence, &slot);
    let clip = track.clips.remove(slot.clip_index);
    let (left, mut right) =
        split_clip_at(clip, request.at).map_err(|_| CutEditError::SplitOutOfRange)?;
    right.link_group = None;
    let outcome = SplitEditOutcome {
        track_id: track.id,
        is_video_track: slot.is_video_track,
        left_clip_id: left.id,
        right_clip_id: right.id,
    };
    track.clips.insert(slot.clip_index, right);
    track.clips.insert(slot.clip_index, left);
    Ok(outcome)
}

/// Fully prepared Roll replacements and the originally addressed cut.
#[derive(Debug)]
pub struct PreparedRollEdit {
    /// Structural evidence for the addressed cut.
    pub outcome: RollEditOutcome,
    /// Atomic replacement set, including all participating linked Clips.
    pub replacements: Vec<Clip>,
}

fn adjacent_clip(
    track: &Track,
    clip_index: usize,
    edge: TrimEdge,
) -> Result<Option<&Clip>, CutEditError> {
    let clip = &track.clips[clip_index];
    let neighbor = match edge {
        TrimEdge::In => clip_index.checked_sub(1).and_then(|i| track.clips.get(i)),
        TrimEdge::Out => track.clips.get(clip_index + 1),
    };
    let Some(neighbor) = neighbor else {
        return Ok(None);
    };
    let adjacent = match edge {
        TrimEdge::In => overflow(neighbor.end_position())? == clip.position,
        TrimEdge::Out => overflow(clip.end_position())? == neighbor.position,
    };
    Ok(adjacent.then_some(neighbor))
}

fn opposite_edge(edge: TrimEdge) -> TrimEdge {
    match edge {
        TrimEdge::In => TrimEdge::Out,
        TrimEdge::Out => TrimEdge::In,
    }
}

fn edge_time(clip: &Clip, edge: TrimEdge) -> Result<TimelineTime, CutEditError> {
    match edge {
        TrimEdge::In => Ok(clip.position),
        TrimEdge::Out => overflow(clip.end_position()),
    }
}

struct RollMotionPlan {
    left_clip_id: ClipId,
    right_clip_id: ClipId,
    cut: TimelineTime,
    motions: HashMap<ClipId, EdgeMotion>,
}

fn roll_motion(
    sequence: &Sequence,
    request: &RollEditRequest,
) -> Result<Option<RollMotionPlan>, CutEditError> {
    if request.minimum_duration <= TimelineTime::ZERO {
        return Err(CutEditError::InvalidRequest {
            reason: "roll minimum duration must be positive".to_owned(),
        });
    }
    let slot = locate_clip(sequence, request.clip_id)
        .ok_or(CutEditError::UnknownClip { clip_id: request.clip_id })?;
    let track = track_ref(sequence, &slot);
    if track.is_locked {
        return Err(locked_error(track));
    }
    let clip = &track.clips[slot.clip_index];
    let mut nearest = None;
    let edges: &[TrimEdge] = match &request.boundary {
        RollEditBoundary::Nearest => &[TrimEdge::In, TrimEdge::Out],
        RollEditBoundary::Edge(edge) => std::slice::from_ref(edge),
    };
    for &edge in edges {
        let Some(neighbor) = adjacent_clip(track, slot.clip_index, edge)? else {
            continue;
        };
        let time = edge_time(clip, edge)?;
        let distance = if request.target >= time {
            overflow(request.target.checked_sub(time))?
        } else {
            overflow(time.checked_sub(request.target))?
        };
        if nearest.is_none_or(|(best, _, _, _)| distance < best) {
            nearest = Some((distance, edge, time, neighbor.id));
        }
    }
    let Some((_, edge, cut, neighbor)) = nearest else {
        return Ok(None);
    };
    if request.target == cut {
        return Ok(None);
    }

    // A cut and its complete linked endpoints form one motion. Each endpoint
    // discovers the adjacent clip on its own Track and propagates the matching
    // edge to that Clip's link group. The visited edge set bounds the closure.
    let mut pending = VecDeque::from([(clip.id, edge)]);
    let mut motions = HashMap::<ClipId, EdgeMotion>::new();
    let mut linked_edges = HashSet::new();
    while let Some((clip_id, edge)) = pending.pop_front() {
        if !motions.entry(clip_id).or_default().insert_edge(edge) {
            continue;
        }
        let slot = locate_clip(sequence, clip_id).ok_or(CutEditError::UnknownClip { clip_id })?;
        let track = track_ref(sequence, &slot);
        if track.is_locked {
            return Err(locked_error(track));
        }
        let Some(neighbor) = adjacent_clip(track, slot.clip_index, edge)? else {
            // The linked cut cannot be rolled as one intact selection.
            return Ok(None);
        };
        pending.push_back((neighbor.id, opposite_edge(edge)));
        if let Some(group) = track.clips[slot.clip_index].link_group
            && linked_edges.insert((group, edge == TrimEdge::In))
        {
            for member in sequence
                .video_tracks
                .iter()
                .chain(&sequence.audio_tracks)
                .flat_map(|track| &track.clips)
                .filter(|clip| clip.link_group == Some(group))
            {
                pending.push_back((member.id, edge));
            }
        }
    }

    let (left_clip_id, right_clip_id) = match edge {
        TrimEdge::In => (neighbor, clip.id),
        TrimEdge::Out => (clip.id, neighbor),
    };
    Ok(Some(RollMotionPlan {
        left_clip_id,
        right_clip_id,
        cut,
        motions,
    }))
}

/// A no-I/O structural availability assessment. Actual execution must supply
/// validated finite media facts and can clamp more tightly.
pub fn assess_roll_edit(
    sequence: &Sequence,
    request: &RollEditRequest,
) -> Result<bool, CutEditError> {
    let Some(plan) = roll_motion(sequence, request)? else {
        return Ok(false);
    };
    let requested = overflow(request.target.checked_sub(plan.cut))?;
    Ok(!resolve_common_motion(
        sequence,
        &plan.motions,
        requested,
        request.minimum_duration,
        |_, _| Ok(CutSourceExtent::Timeless),
    )?
    .is_zero())
}

/// Prepare an exact source-bounded Roll from the original author state.
/// The source resolver is invoked only for Clips whose source window grows.
pub fn prepare_roll_edit(
    sequence: &Sequence,
    request: &RollEditRequest,
    resolve: impl FnMut(&Clip, bool) -> Result<CutSourceExtent, CutEditError>,
) -> Result<Option<PreparedRollEdit>, CutEditError> {
    let Some(plan) = roll_motion(sequence, request)? else {
        return Ok(None);
    };
    let requested = overflow(request.target.checked_sub(plan.cut))?;
    let delta = resolve_common_motion(
        sequence,
        &plan.motions,
        requested,
        request.minimum_duration,
        resolve,
    )?;
    if delta.is_zero() {
        return Ok(None);
    }
    let outcome = RollEditOutcome {
        left_clip_id: plan.left_clip_id,
        right_clip_id: plan.right_clip_id,
        previous_cut: plan.cut,
        new_cut: overflow(plan.cut.checked_add(delta))?,
    };
    let replacements = prepare_motion_replacements(sequence, &plan.motions, delta)?;
    Ok(Some(PreparedRollEdit { outcome, replacements }))
}

/// Whether one exact Slip can execute and would move the source window.
pub fn assess_slip_edit(
    sequence: &Sequence,
    request: &SlipEditRequest,
) -> Result<bool, CutEditError> {
    let Some(slot) = locate_clip(sequence, request.clip_id) else {
        return Err(CutEditError::UnknownClip { clip_id: request.clip_id });
    };
    let track = track_ref(sequence, &slot);
    if track.is_locked {
        return Ok(false);
    }
    let clip = &track.clips[slot.clip_index];
    Ok(slip_target_origin(clip, request)?.is_some_and(|origin| origin != clip.source_origin()))
}

fn slip_target_origin(
    clip: &Clip,
    request: &SlipEditRequest,
) -> Result<Option<TimelineTime>, CutEditError> {
    if clip.is_adjustment_layer() {
        return Err(CutEditError::AdjustmentLayerSlip);
    }
    if clip.media_asset_id().is_none() && !clip.is_nested_sequence() {
        return Err(CutEditError::InvalidRequest {
            reason: "generated content has no time-varying source window to slip".to_owned(),
        });
    }
    if clip.duration <= TimelineTime::ZERO {
        return Err(CutEditError::InvalidRequest {
            reason: "Clip placement duration is not positive".to_owned(),
        });
    }
    let origin = clip.source_origin();
    let terminal = overflow(clip.source_terminal_boundary())?;
    let signed_span = overflow(terminal.checked_sub(origin))?;

    // The visible in-edge is the first sampled source coordinate, not the
    // lower endpoint for a reverse map. Both endpoints move by the same delta.
    let minimum_origin =
        overflow(TimelineTime::ZERO.checked_sub(signed_span.min(TimelineTime::ZERO)))?;
    let maximum_origin = request
        .estimated_total_source_extent
        .map(|extent| overflow(extent.checked_sub(signed_span.max(TimelineTime::ZERO))))
        .transpose()?;
    if origin < minimum_origin
        || maximum_origin.is_some_and(|maximum| origin > maximum || maximum < minimum_origin)
    {
        return Err(CutEditError::InvalidRequest {
            reason: "Clip source window exceeds its admitted source extent".to_owned(),
        });
    }

    let proposed = overflow(origin.checked_add(request.delta))?.max(minimum_origin);
    let new_origin = maximum_origin.map_or(proposed, |maximum| proposed.min(maximum));

    if clip.source_time_scale().numerator() == 0 {
        // A hold owns a sample, not a positive source interval. The exclusive
        // endpoint depends on its existing boundary policy. Without a source
        // sample grid there is no author-time value to guess just inside it.
        let contains_sample = |value: TimelineTime| match clip.source_sampling_boundary() {
            mondrian_core::SourceSamplingBoundary::Covering => {
                maximum_origin.is_none_or(|maximum| value < maximum)
            }
            mondrian_core::SourceSamplingBoundary::StrictPredecessor => !value.is_zero(),
        };
        if !contains_sample(origin) {
            return Err(CutEditError::InvalidRequest {
                reason: "held sample is outside its admitted source extent".to_owned(),
            });
        }
        if !contains_sample(new_origin) {
            return Ok(None);
        }
    }
    Ok((new_origin != origin).then_some(new_origin))
}

/// Slip one Clip's source window without moving its placement.
pub fn apply_slip_edit(
    sequence: &mut Sequence,
    request: &SlipEditRequest,
) -> Result<Option<SlipEditOutcome>, CutEditError> {
    Ok(apply_slip_edits(sequence, std::slice::from_ref(request))?.pop())
}

/// Slip a selection unit atomically by a common exact source displacement.
///
/// Every request supplies the same desired displacement and its own source
/// extent. A member reaching a boundary constrains the displacement of the
/// whole selection. Locked or invalid members reject the edit before any
/// replacement is published.
pub fn apply_slip_edits(
    sequence: &mut Sequence,
    requests: &[SlipEditRequest],
) -> Result<Vec<SlipEditOutcome>, CutEditError> {
    let Some(first) = requests.first() else {
        return Ok(Vec::new());
    };
    let requested_delta = first.delta;
    let mut effective_delta = requested_delta;
    let mut seen = std::collections::HashSet::new();
    let mut slots = Vec::with_capacity(requests.len());
    for request in requests {
        if request.delta != requested_delta || !seen.insert(request.clip_id) {
            return Err(CutEditError::InvalidRequest {
                reason: "Slip selection must contain unique Clips and one source displacement"
                    .to_owned(),
            });
        }
        let slot = locate_clip(sequence, request.clip_id)
            .ok_or(CutEditError::UnknownClip { clip_id: request.clip_id })?;
        let track = track_ref(sequence, &slot);
        if track.is_locked {
            return Err(locked_error(track));
        }
        let clip = &track.clips[slot.clip_index];
        let origin = clip.source_origin();
        let target = slip_target_origin(clip, request)?.unwrap_or(origin);
        let allowed_delta = overflow(target.checked_sub(origin))?;
        effective_delta = if requested_delta.is_negative() {
            effective_delta.max(allowed_delta)
        } else {
            effective_delta.min(allowed_delta)
        };
        slots.push((slot, origin));
    }
    if effective_delta.is_zero() {
        return Ok(Vec::new());
    }

    let mut replacements = Vec::with_capacity(slots.len());
    for (slot, previous_source_origin) in slots {
        let mut clip = track_ref(sequence, &slot).clips[slot.clip_index].clone();
        let new_source_origin = overflow(previous_source_origin.checked_add(effective_delta))?;
        overflow(clip.set_source_origin(new_source_origin))?;
        let outcome = SlipEditOutcome {
            clip_id: clip.id,
            previous_source_origin,
            new_source_origin,
        };
        replacements.push((slot, clip, outcome));
    }
    let mut outcomes = Vec::with_capacity(replacements.len());
    for (slot, clip, outcome) in replacements {
        track_mut(sequence, &slot).clips[slot.clip_index] = clip;
        outcomes.push(outcome);
    }
    Ok(outcomes)
}

/// Fully prepared group Slide replacements, in canonical Sequence order.
#[derive(Debug)]
pub struct PreparedSlideEdit {
    /// Structural evidence for each selected placement.
    pub outcomes: Vec<SlideEditOutcome>,
    /// Atomic replacement set including adjacent source-anchored Clips.
    pub replacements: Vec<Clip>,
}

fn slide_motion(
    sequence: &Sequence,
    clip_ids: &[ClipId],
) -> Result<Option<HashMap<ClipId, EdgeMotion>>, CutEditError> {
    let mut selected = clip_ids.iter().copied().collect::<HashSet<_>>();
    let known = sequence
        .video_tracks
        .iter()
        .chain(&sequence.audio_tracks)
        .flat_map(|track| &track.clips)
        .filter(|clip| selected.contains(&clip.id))
        .map(|clip| clip.id)
        .collect::<HashSet<_>>();
    if let Some(clip_id) = selected.difference(&known).next() {
        return Err(CutEditError::UnknownClip { clip_id: *clip_id });
    }
    crate::expand_clip_selection_units(sequence, &mut selected);
    let mut motions = HashMap::<ClipId, EdgeMotion>::new();
    for track in sequence.video_tracks.iter().chain(&sequence.audio_tracks) {
        for (index, clip) in track.clips.iter().enumerate() {
            if !selected.contains(&clip.id) {
                continue;
            }
            if track.is_locked {
                return Err(locked_error(track));
            }
            motions.insert(
                clip.id,
                EdgeMotion { in_edge: true, out_edge: true, translate: true },
            );
            for edge in [TrimEdge::In, TrimEdge::Out] {
                let Some(neighbor) = adjacent_clip(track, index, edge)? else {
                    return Ok(None);
                };
                if !selected.contains(&neighbor.id) {
                    // Adjacent selected Clips form one run. An unselected
                    // interval between two runs can receive both edge motions.
                    motions.entry(neighbor.id).or_default().insert_edge(opposite_edge(edge));
                }
            }
        }
    }

    // Adjusting a linked neighbour on only one Track would break its edit
    // synchronization. All members must receive the same neighbour motion.
    // This also rejects a neighbour which is itself a selected placement.
    let mut linked_motions = HashMap::new();
    for clip in sequence
        .video_tracks
        .iter()
        .chain(&sequence.audio_tracks)
        .flat_map(|track| &track.clips)
    {
        if let (Some(group), Some(motion)) = (clip.link_group, motions.get(&clip.id).copied())
            && let Some(previous) = linked_motions.insert(group, motion)
            && previous != motion
        {
            return Ok(None);
        }
    }
    for clip in sequence
        .video_tracks
        .iter()
        .chain(&sequence.audio_tracks)
        .flat_map(|track| &track.clips)
    {
        if let Some(expected) = clip.link_group.and_then(|group| linked_motions.get(&group))
            && motions.get(&clip.id) != Some(expected)
        {
            return Ok(None);
        }
    }

    Ok((!motions.is_empty()).then_some(motions))
}

/// No-I/O structural assessment for a group Slide.
pub fn assess_slide_edit(
    sequence: &Sequence,
    clip_ids: &[ClipId],
    delta: TimelineTime,
    minimum_duration: TimelineTime,
) -> Result<bool, CutEditError> {
    let Some(motions) = slide_motion(sequence, clip_ids)? else {
        return Ok(false);
    };
    Ok(
        !resolve_common_motion(sequence, &motions, delta, minimum_duration, |_, _| {
            Ok(CutSourceExtent::Timeless)
        })?
        .is_zero(),
    )
}

/// Prepare a group Slide with one admitted displacement for all selected
/// Clips and their adjacent neighbours. Identity and source map of each
/// selected placement are retained.
pub fn prepare_slide_edit(
    sequence: &Sequence,
    clip_ids: &[ClipId],
    requested: TimelineTime,
    minimum_duration: TimelineTime,
    resolve: impl FnMut(&Clip, bool) -> Result<CutSourceExtent, CutEditError>,
) -> Result<Option<PreparedSlideEdit>, CutEditError> {
    let Some(motions) = slide_motion(sequence, clip_ids)? else {
        return Ok(None);
    };
    let delta = resolve_common_motion(sequence, &motions, requested, minimum_duration, resolve)?;
    if delta.is_zero() {
        return Ok(None);
    }
    let replacements = prepare_motion_replacements(sequence, &motions, delta)?;
    let mut outcomes = Vec::new();
    for clip in &replacements {
        if motions[&clip.id].translate {
            outcomes.push(SlideEditOutcome {
                clip_id: clip.id,
                previous_position: overflow(clip.position.checked_sub(delta))?,
                new_position: clip.position,
            });
        }
    }
    Ok(Some(PreparedSlideEdit { outcomes, replacements }))
}

/// Convert a domain cut-edit failure into the shared error vocabulary.
impl From<CutEditError> for MondrianError {
    fn from(error: CutEditError) -> Self {
        match error {
            CutEditError::UnknownClip { clip_id } => {
                MondrianError::ClipNotFound { clip_id: clip_id.to_string() }
            }
            CutEditError::LockedTrack { track_id } => {
                MondrianError::TrackLocked { track_id: track_id.to_string() }
            }
            other => MondrianError::WorkflowStepFailed {
                step_id: "cut_edit".to_owned(),
                reason: other.to_string(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::{AssetId, FramePosition, Rational};

    fn at(tb: Rational, frame: i64) -> TimelineTime {
        TimelineTime::from_frame_position(FramePosition::new(frame, tb)).expect("test time")
    }

    fn clip_at(tb: Rational, frame: i64, frames: i64) -> Clip {
        Clip::new(AssetId::new(), at(tb, frame), at(tb, frames)).expect("test Clip")
    }

    fn sequence_with_clips(placements: &[(i64, i64)]) -> (Sequence, Vec<ClipId>) {
        let mut sequence = Sequence::new("cut-edit-tests");
        let tb = sequence.time_base();
        let mut ids = Vec::new();
        for (frame, frames) in placements {
            let clip = clip_at(tb, *frame, *frames);
            ids.push(clip.id);
            sequence.video_tracks[0].clips.push(clip);
        }
        (sequence, ids)
    }

    #[test]
    fn split_divides_placement_with_exact_fragments() {
        let (mut sequence, ids) = sequence_with_clips(&[(10, 20)]);
        let tb = sequence.time_base();
        let clip_id = ids[0];
        let outcome =
            apply_split_edit(&mut sequence, &SplitEditRequest { clip_id, at: at(tb, 14) })
                .expect("split");

        assert_eq!(outcome.left_clip_id, clip_id);
        assert_ne!(outcome.right_clip_id, clip_id);
        let track = &sequence.video_tracks[0];
        assert_eq!(track.clips.len(), 2);
        let left = &track.clips[0];
        let right = &track.clips[1];
        assert_eq!(left.duration, at(tb, 4));
        assert_eq!(right.position, at(tb, 14));
        assert_eq!(right.duration, at(tb, 16));
        assert_eq!(right.link_group, None);
        assert_eq!(
            right.source_origin(),
            at(tb, 4),
            "right fragment starts at the cut"
        );
    }

    #[test]
    fn split_rejects_out_of_range_locked_and_unknown() {
        let (mut sequence, ids) = sequence_with_clips(&[(10, 20)]);
        let tb = sequence.time_base();
        let clip_id = ids[0];
        assert!(matches!(
            apply_split_edit(&mut sequence, &SplitEditRequest { clip_id, at: at(tb, 30) }),
            Err(CutEditError::SplitOutOfRange)
        ));
        assert!(matches!(
            apply_split_edit(&mut sequence, &SplitEditRequest { clip_id, at: at(tb, 10) }),
            Err(CutEditError::SplitOutOfRange)
        ));
        assert!(matches!(
            apply_split_edit(
                &mut sequence,
                &SplitEditRequest { clip_id: ClipId::new(), at: at(tb, 12) },
            ),
            Err(CutEditError::UnknownClip { .. })
        ));

        sequence.video_tracks[0].is_locked = true;
        assert!(matches!(
            apply_split_edit(&mut sequence, &SplitEditRequest { clip_id, at: at(tb, 12) }),
            Err(CutEditError::LockedTrack { .. })
        ));
    }

    fn apply_roll_edit(
        sequence: &mut Sequence,
        request: &RollEditRequest,
    ) -> Result<Option<RollEditOutcome>, CutEditError> {
        let extent = at(sequence.time_base(), 100);
        let Some(prepared) = prepare_roll_edit(sequence, request, |_, _| {
            Ok(CutSourceExtent::Finite(extent))
        })?
        else {
            return Ok(None);
        };
        overflow(sequence.apply_bulk_trim(prepared.replacements))?;
        Ok(Some(prepared.outcome))
    }

    fn slide_test(
        sequence: &mut Sequence,
        id: ClipId,
        delta: TimelineTime,
        minimum: TimelineTime,
    ) -> Result<Option<SlideEditOutcome>, CutEditError> {
        let extent = at(sequence.time_base(), 100);
        let Some(mut prepared) = prepare_slide_edit(sequence, &[id], delta, minimum, |_, _| {
            Ok(CutSourceExtent::Finite(extent))
        })?
        else {
            return Ok(None);
        };
        overflow(sequence.apply_bulk_trim(prepared.replacements))?;
        Ok(prepared.outcomes.pop())
    }

    #[test]
    fn roll_moves_the_cut_and_shifts_the_right_source_window() {
        let (mut sequence, ids) = sequence_with_clips(&[(0, 10), (10, 10)]);
        let tb = sequence.time_base();
        let outcome = apply_roll_edit(
            &mut sequence,
            &RollEditRequest {
                clip_id: ids[1],
                boundary: RollEditBoundary::Nearest,
                target: at(tb, 14),
                minimum_duration: at(tb, 1),
            },
        )
        .expect("roll")
        .expect("cut moved");

        assert_eq!(outcome.previous_cut, at(tb, 10));
        assert_eq!(outcome.new_cut, at(tb, 14));
        let track = &sequence.video_tracks[0];
        assert_eq!(track.clips[0].duration, at(tb, 14));
        assert_eq!(track.clips[1].position, at(tb, 14));
        assert_eq!(track.clips[1].duration, at(tb, 6));
        assert_eq!(track.clips[1].source_origin(), at(tb, 4));
    }

    #[test]
    fn explicit_roll_edge_remains_fixed_when_pointer_passes_the_other_cut() {
        let (mut sequence, ids) = sequence_with_clips(&[(0, 10), (10, 10), (20, 10)]);
        let tb = sequence.time_base();
        let outcome = apply_roll_edit(
            &mut sequence,
            &RollEditRequest {
                clip_id: ids[1],
                boundary: RollEditBoundary::Edge(TrimEdge::In),
                target: at(tb, 23),
                minimum_duration: at(tb, 1),
            },
        )
        .expect("roll")
        .expect("captured cut moved");
        assert_eq!(
            (outcome.left_clip_id, outcome.right_clip_id),
            (ids[0], ids[1])
        );
        assert_eq!(outcome.previous_cut, at(tb, 10));
        assert_eq!(outcome.new_cut, at(tb, 19));
        assert_eq!(sequence.video_tracks[0].clips[2].position, at(tb, 20));
    }

    #[test]
    fn roll_clamps_to_minimum_duration_and_source_availability() {
        let (mut sequence, ids) = sequence_with_clips(&[(0, 10), (10, 10)]);
        let tb = sequence.time_base();
        // Right Clip starts two frames into its source: the cut can move left
        // by at most two frames.
        sequence.video_tracks[0].clips[1].set_source_origin(at(tb, 2)).expect("origin");

        let too_far_left = apply_roll_edit(
            &mut sequence,
            &RollEditRequest {
                clip_id: ids[0],
                boundary: RollEditBoundary::Nearest,
                target: at(tb, 5),
                minimum_duration: at(tb, 1),
            },
        )
        .expect("roll")
        .expect("clamped move");
        assert_eq!(too_far_left.new_cut, at(tb, 8));

        let too_far_right = apply_roll_edit(
            &mut sequence,
            &RollEditRequest {
                clip_id: ids[0],
                boundary: RollEditBoundary::Nearest,
                target: at(tb, 30),
                minimum_duration: at(tb, 1),
            },
        )
        .expect("roll")
        .expect("clamped move");
        assert_eq!(too_far_right.new_cut, at(tb, 19));
    }

    #[test]
    fn roll_without_adjacency_is_a_no_op() {
        let (mut sequence, ids) = sequence_with_clips(&[(0, 10), (15, 10)]);
        let tb = sequence.time_base();
        let outcome = apply_roll_edit(
            &mut sequence,
            &RollEditRequest {
                clip_id: ids[0],
                boundary: RollEditBoundary::Nearest,
                target: at(tb, 12),
                minimum_duration: at(tb, 1),
            },
        )
        .expect("roll");
        assert!(outcome.is_none());
    }

    #[test]
    fn slip_shifts_source_origin_within_the_proven_extent() {
        let (mut sequence, ids) = sequence_with_clips(&[(10, 10)]);
        let tb = sequence.time_base();
        let outcome = apply_slip_edit(
            &mut sequence,
            &SlipEditRequest {
                clip_id: ids[0],
                delta: at(tb, 3),
                estimated_total_source_extent: Some(at(tb, 20)),
            },
        )
        .expect("slip")
        .expect("window moved");
        assert_eq!(outcome.previous_source_origin, TimelineTime::ZERO);
        assert_eq!(outcome.new_source_origin, at(tb, 3));

        // The Clip spans 10 frames of a 20-frame source: origin clamps at 10.
        let clamped = apply_slip_edit(
            &mut sequence,
            &SlipEditRequest {
                clip_id: ids[0],
                delta: at(tb, 50),
                estimated_total_source_extent: Some(at(tb, 20)),
            },
        )
        .expect("slip")
        .expect("clamped move");
        assert_eq!(clamped.new_source_origin, at(tb, 10));

        // Negative slips clamp at zero.
        let negative = TimelineTime::ZERO.checked_sub(at(tb, 99)).expect("negative");
        let back = apply_slip_edit(
            &mut sequence,
            &SlipEditRequest {
                clip_id: ids[0],
                delta: negative,
                estimated_total_source_extent: Some(at(tb, 20)),
            },
        )
        .expect("slip")
        .expect("clamped move");
        assert_eq!(back.new_source_origin, TimelineTime::ZERO);
    }

    #[test]
    fn reverse_and_held_slip_respect_source_sampling_boundaries() {
        use mondrian_core::TimeScale;
        let (mut sequence, ids) = sequence_with_clips(&[(0, 10)]);
        let tb = sequence.time_base();
        sequence.video_tracks[0].clips[0]
            .set_constant_source_time_map(at(tb, 15), TimeScale::NEGATIVE_ONE)
            .unwrap();
        let request = |delta| SlipEditRequest {
            clip_id: ids[0],
            delta: at(tb, delta),
            estimated_total_source_extent: Some(at(tb, 20)),
        };
        let back = apply_slip_edit(&mut sequence, &request(-99)).unwrap().unwrap();
        assert_eq!(back.new_source_origin, at(tb, 10));
        assert_eq!(
            sequence.video_tracks[0].clips[0].source_terminal_boundary().unwrap(),
            TimelineTime::ZERO
        );
        let front = apply_slip_edit(&mut sequence, &request(99)).unwrap().unwrap();
        assert_eq!(front.new_source_origin, at(tb, 20));
        assert_eq!(
            sequence.video_tracks[0].clips[0].source_terminal_boundary().unwrap(),
            at(tb, 10)
        );

        sequence.video_tracks[0].clips[0]
            .set_constant_source_time_map(at(tb, 8), TimeScale::ZERO)
            .unwrap();
        let hold = apply_slip_edit(&mut sequence, &request(3)).unwrap().unwrap();
        assert_eq!(hold.new_source_origin, at(tb, 11));
        assert!(apply_slip_edit(&mut sequence, &request(99)).unwrap().is_none());
        assert_eq!(
            sequence.video_tracks[0].clips[0].source_origin(),
            at(tb, 11)
        );
    }

    #[test]
    fn slip_selection_uses_one_admitted_displacement_and_rejects_bad_members_atomically() {
        let (mut sequence, ids) = sequence_with_clips(&[(0, 10), (10, 10)]);
        let tb = sequence.time_base();
        sequence.video_tracks[0].clips[0].set_source_origin(at(tb, 2)).unwrap();
        sequence.video_tracks[0].clips[1].set_source_origin(at(tb, 7)).unwrap();
        let requests: Vec<_> = ids
            .iter()
            .map(|id| SlipEditRequest {
                clip_id: *id,
                delta: at(tb, -5),
                estimated_total_source_extent: Some(at(tb, 20)),
            })
            .collect();
        let outcomes = apply_slip_edits(&mut sequence, &requests).unwrap();
        assert_eq!(outcomes.len(), 2);
        for outcome in &outcomes {
            assert_eq!(
                outcome.new_source_origin.checked_sub(outcome.previous_source_origin).unwrap(),
                at(tb, -2)
            );
        }
        assert_eq!(
            sequence.video_tracks[0].clips[0].source_origin(),
            TimelineTime::ZERO
        );
        assert_eq!(sequence.video_tracks[0].clips[1].source_origin(), at(tb, 5));
        let before = sequence.video_tracks[0].clips.clone();
        let mut invalid = requests;
        invalid[1].clip_id = ClipId::new();
        assert!(apply_slip_edits(&mut sequence, &invalid).is_err());
        assert_eq!(sequence.video_tracks[0].clips, before);
    }

    #[test]
    fn slip_rejects_adjustment_layers() {
        let mut sequence = Sequence::new("slip-adjustment");
        let tb = sequence.time_base();
        let clip = Clip::new_adjustment_layer(AssetId::new(), at(tb, 0), at(tb, 10))
            .expect("adjustment Clip");
        let clip_id = clip.id;
        sequence.video_tracks[0].clips.push(clip);
        assert!(matches!(
            apply_slip_edit(
                &mut sequence,
                &SlipEditRequest {
                    clip_id,
                    delta: at(tb, 1),
                    estimated_total_source_extent: None,
                },
            ),
            Err(CutEditError::AdjustmentLayerSlip)
        ));
    }

    #[test]
    fn slide_moves_between_exactly_adjacent_neighbours() {
        let (mut sequence, ids) = sequence_with_clips(&[(0, 10), (10, 10), (20, 10)]);
        let tb = sequence.time_base();
        let outcome = slide_test(&mut sequence, ids[1], at(tb, 4), at(tb, 1))
            .expect("slide")
            .expect("moved");
        assert_eq!(outcome.previous_position, at(tb, 10));
        assert_eq!(outcome.new_position, at(tb, 14));
        let track = &sequence.video_tracks[0];
        assert_eq!(track.clips[0].duration, at(tb, 14));
        assert_eq!(track.clips[1].position, at(tb, 14));
        assert_eq!(track.clips[1].duration, at(tb, 10));
        assert_eq!(track.clips[2].position, at(tb, 24));
        assert_eq!(track.clips[2].duration, at(tb, 6));
        assert_eq!(track.clips[2].source_origin(), at(tb, 4));
    }

    #[test]
    fn linked_roll_uses_one_delta_and_a_locked_link_rejects_the_whole_cut() {
        use mondrian_core::{AudioSourceComponentId, ClipLinkGroupId};
        let (mut sequence, ids) = sequence_with_clips(&[(0, 10), (10, 10)]);
        let tb = sequence.time_base();
        let audio_track = sequence.audio_tracks[0].id;
        let mut audio_ids = Vec::new();
        for (index, id) in ids.iter().enumerate() {
            let video = &mut sequence.video_tracks[0].clips[index];
            let group = ClipLinkGroupId::new();
            video.link_group = Some(group);
            assert_eq!(video.id, *id);
            let mut audio = Clip::new(
                video.media_asset_id().unwrap(),
                video.position,
                video.duration,
            )
            .unwrap();
            audio.link_group = Some(group);
            audio_ids.push(audio.id);
            sequence
                .add_media_audio_clip(audio_track, audio, AudioSourceComponentId::primary())
                .unwrap();
        }
        let request = RollEditRequest {
            clip_id: ids[0],
            boundary: RollEditBoundary::Nearest,
            target: at(tb, 15),
            minimum_duration: at(tb, 1),
        };
        let prepared = prepare_roll_edit(&sequence, &request, |_, is_video| {
            Ok(CutSourceExtent::Finite(at(
                tb,
                if is_video { 30 } else { 12 },
            )))
        })
        .unwrap()
        .unwrap();
        assert_eq!(prepared.outcome.new_cut, at(tb, 12));
        sequence.apply_bulk_trim(prepared.replacements).unwrap();
        assert_eq!(sequence.find_clip(ids[1]).unwrap().position, at(tb, 12));
        assert_eq!(
            sequence.find_clip(audio_ids[1]).unwrap().position,
            at(tb, 12)
        );
        assert_eq!(
            sequence.find_clip(audio_ids[1]).unwrap().audio_components[0].local_time_in,
            at(tb, 2)
        );
        sequence.audio_tracks[0].is_locked = true;
        let before = sequence.clone();
        let next = RollEditRequest { target: at(tb, 13), ..request };
        assert!(matches!(
            prepare_roll_edit(&sequence, &next, |_, _| Ok(CutSourceExtent::Finite(at(
                tb, 30
            )))),
            Err(CutEditError::LockedTrack { .. })
        ));
        assert_eq!(sequence, before);
    }

    #[test]
    fn roll_admits_both_exact_source_handles_for_reversed_and_fast_clips() {
        use mondrian_core::TimeScale;
        let (mut sequence, ids) = sequence_with_clips(&[(0, 10), (10, 10)]);
        let tb = sequence.time_base();
        let left = &mut sequence.video_tracks[0].clips[0];
        left.set_constant_source_time_map(at(tb, 12), TimeScale::NEGATIVE_ONE).unwrap();
        let right = &mut sequence.video_tracks[0].clips[1];
        right
            .set_constant_source_time_map(at(tb, 4), TimeScale::new(2, 1).unwrap())
            .unwrap();

        let request = RollEditRequest {
            clip_id: ids[0],
            boundary: RollEditBoundary::Nearest,
            target: at(tb, 18),
            minimum_duration: at(tb, 1),
        };
        let prepared = prepare_roll_edit(&sequence, &request, |_, _| {
            Ok(CutSourceExtent::Finite(at(tb, 30)))
        })
        .unwrap()
        .unwrap();
        assert_eq!(prepared.outcome.new_cut, at(tb, 12));
        sequence.apply_bulk_trim(prepared.replacements).unwrap();
        assert_eq!(
            sequence.find_clip(ids[0]).unwrap().source_terminal_boundary().unwrap(),
            TimelineTime::ZERO
        );
        assert_eq!(
            sequence.find_clip(ids[1]).unwrap().source_origin(),
            at(tb, 8)
        );

        let request = RollEditRequest { target: at(tb, 0), ..request };
        let prepared = prepare_roll_edit(&sequence, &request, |_, _| {
            Ok(CutSourceExtent::Finite(at(tb, 30)))
        })
        .unwrap()
        .unwrap();
        assert_eq!(prepared.outcome.new_cut, at(tb, 8));
        sequence.apply_bulk_trim(prepared.replacements).unwrap();
        assert_eq!(
            sequence.find_clip(ids[1]).unwrap().source_origin(),
            TimelineTime::ZERO
        );
    }

    #[test]
    fn slide_moves_contiguous_selection_and_respects_a_shared_source_limit() {
        let (mut sequence, ids) = sequence_with_clips(&[(0, 10), (10, 10), (20, 10), (30, 10)]);
        let tb = sequence.time_base();
        let prepared = prepare_slide_edit(
            &sequence,
            &[ids[2], ids[1]],
            at(tb, 8),
            at(tb, 1),
            |_, _| Ok(CutSourceExtent::Finite(at(tb, 13))),
        )
        .unwrap()
        .unwrap();
        assert_eq!(prepared.outcomes.len(), 2);
        for outcome in &prepared.outcomes {
            assert_eq!(
                outcome.new_position.checked_sub(outcome.previous_position).unwrap(),
                at(tb, 3)
            );
        }
        sequence.apply_bulk_trim(prepared.replacements).unwrap();
        let first = sequence.find_clip(ids[1]).unwrap();
        let second = sequence.find_clip(ids[2]).unwrap();
        assert_eq!(first.position, at(tb, 13));
        assert_eq!(first.end_position().unwrap(), second.position);
        assert_eq!(second.duration, at(tb, 10));
        assert_eq!(second.source_origin(), TimelineTime::ZERO);
        assert_eq!(
            sequence.find_clip(ids[3]).unwrap().source_origin(),
            at(tb, 3)
        );
    }

    #[test]
    fn slide_separated_runs_shift_both_edges_of_the_shared_neighbour() {
        let (mut sequence, ids) =
            sequence_with_clips(&[(0, 10), (10, 10), (20, 10), (30, 10), (40, 10)]);
        let tb = sequence.time_base();
        let prepared = prepare_slide_edit(
            &sequence,
            &[ids[1], ids[3]],
            at(tb, 4),
            at(tb, 1),
            |_, _| Ok(CutSourceExtent::Finite(at(tb, 30))),
        )
        .unwrap()
        .unwrap();
        sequence.apply_bulk_trim(prepared.replacements).unwrap();
        let shared = sequence.find_clip(ids[2]).unwrap();
        assert_eq!(shared.position, at(tb, 24));
        assert_eq!(shared.duration, at(tb, 10));
        assert_eq!(shared.source_origin(), at(tb, 4));
    }

    #[test]
    fn slide_requires_adjacent_neighbours() {
        let (mut sequence, ids) = sequence_with_clips(&[(0, 10), (12, 10), (24, 10)]);
        let tb = sequence.time_base();
        let outcome = slide_test(&mut sequence, ids[1], at(tb, 2), at(tb, 1)).expect("slide");
        assert!(outcome.is_none());
    }

    #[test]
    fn trim_in_edge_advances_source_and_clip_time() {
        let (sequence, ids) = sequence_with_clips(&[(10, 20)]);
        let tb = sequence.time_base();
        let original = sequence.find_clip(ids[0]).expect("Clip").clone();
        let updated = prepare_trimmed_clip_at_time(
            &original,
            TrimEdge::In,
            at(tb, 15),
            at(tb, 1),
            CutSourceExtent::ExistingWindow,
        )
        .expect("trim")
        .expect("changed");
        assert_eq!(updated.position, at(tb, 15));
        assert_eq!(updated.duration, at(tb, 15));
        assert_eq!(updated.source_origin(), at(tb, 5));
        assert_eq!(updated.id, original.id, "trim retains Clip identity");
    }

    #[test]
    fn trim_extends_only_within_exact_source_handles_for_both_playback_directions() {
        use mondrian_core::TimeScale;
        let (sequence, ids) = sequence_with_clips(&[(10, 10)]);
        let tb = sequence.time_base();
        let mut clip = sequence.find_clip(ids[0]).unwrap().clone();
        let extent = CutSourceExtent::Finite(at(tb, 30));
        clip.set_constant_source_time_map(at(tb, 8), TimeScale::new(2, 1).unwrap())
            .unwrap();
        let start = prepare_trimmed_clip_at_time(&clip, TrimEdge::In, at(tb, 0), at(tb, 1), extent)
            .unwrap()
            .unwrap();
        assert_eq!(start.position, at(tb, 6));
        assert_eq!(start.source_origin(), TimelineTime::ZERO);
        assert_eq!(
            start.source_terminal_boundary().unwrap(),
            clip.source_terminal_boundary().unwrap()
        );
        let end = prepare_trimmed_clip_at_time(&clip, TrimEdge::Out, at(tb, 40), at(tb, 1), extent)
            .unwrap()
            .unwrap();
        assert_eq!(end.end_position().unwrap(), at(tb, 21));
        assert_eq!(end.source_terminal_boundary().unwrap(), at(tb, 30));
        clip.set_constant_source_time_map(at(tb, 25), TimeScale::NEGATIVE_ONE).unwrap();
        let start = prepare_trimmed_clip_at_time(&clip, TrimEdge::In, at(tb, 0), at(tb, 1), extent)
            .unwrap()
            .unwrap();
        assert_eq!(start.position, at(tb, 5));
        assert_eq!(start.source_origin(), at(tb, 30));
        let end =
            prepare_trimmed_clip_at_time(&clip, TrimEdge::Out, at(tb, 100), at(tb, 1), extent)
                .unwrap()
                .unwrap();
        assert_eq!(end.end_position().unwrap(), at(tb, 35));
        assert_eq!(end.source_terminal_boundary().unwrap(), TimelineTime::ZERO);
        assert!(prepare_trimmed_clip_at_time(
            &clip,
            TrimEdge::In,
            at(tb, 0),
            at(tb, 1),
            CutSourceExtent::ExistingWindow
        )
        .unwrap()
        .is_none());
    }

    #[test]
    fn trim_out_edge_rejects_slivers_and_no_ops() {
        let (sequence, ids) = sequence_with_clips(&[(10, 20)]);
        let tb = sequence.time_base();
        let original = sequence.find_clip(ids[0]).expect("Clip").clone();
        let same = prepare_trimmed_clip_at_time(
            &original,
            TrimEdge::Out,
            at(tb, 30),
            at(tb, 1),
            CutSourceExtent::ExistingWindow,
        )
        .expect("trim");
        assert!(same.is_none());

        let sliver = prepare_trimmed_clip_at_time(
            &original,
            TrimEdge::In,
            at(tb, 29),
            at(tb, 5),
            CutSourceExtent::ExistingWindow,
        )
        .expect("trim")
        .expect("clamped to the minimum");
        assert_eq!(sliver.duration, at(tb, 5));
    }
}
