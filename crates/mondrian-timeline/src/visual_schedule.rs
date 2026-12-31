//! Immutable, revision-bound visual execution schedule.
//!
//! Authoring keeps `Track -> Clip` placement as the sole source of truth. This
//! module compiles that validated state into interval indexes so repeated
//! Preview and Export evaluation does not scan every placement on every frame.

use crate::clip::{Clip, ClipSourceTimeMap};
use crate::sequence::{
    flat_video_transition_definition_snapshot, flatten_visual_clip_with_effect_snapshots,
    flatten_visual_transition_with_effect_snapshots, validate_video_transition, Sequence,
};
use crate::track::Track;
use crate::video_transition::VideoTransition;
use mondrian_core::timeline_data::{
    ClipContent, FlatActiveClip, FlatVideoTransitionDefinitionSnapshot, FlatVisualItem,
    RenderPlanSource, TimelineClipEndpointContext, TimelineClipExecutionRef,
};
use mondrian_core::{
    AssetId, AudioSourceComponentId, ClipId, MondrianError, Rational, Result, SequenceId,
    SequenceRevision, SourceSampleTarget, SourceSamplingBoundary, TimelineTime, TimelineTimeRange,
    TitleAssetMetadata, TitleSoundTimecodeSample, TrackId, VideoTransitionId, VisualSourceRetime,
    VisualSourceTimeError, VisualSourceTimeSample, WorkingColorSpace,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Stable identity of one prepared visual author snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct PreparedVisualScheduleKey {
    sequence_id: SequenceId,
    revision: SequenceRevision,
}

impl PreparedVisualScheduleKey {
    const fn for_sequence(sequence: &Sequence) -> Self {
        Self {
            sequence_id: sequence.id,
            revision: sequence.revision,
        }
    }
}

/// Static facts recorded when one Sequence visual schedule is prepared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreparedVisualScheduleDiagnostics {
    /// Sequence whose author state was compiled.
    pub sequence_id: SequenceId,
    /// Exact conservative author revision compiled by this schedule.
    pub revision: SequenceRevision,
    /// Video Tracks retained in authored order.
    pub video_tracks: usize,
    /// Enabled Clip placement intervals admitted to the schedule.
    pub clip_intervals: usize,
    /// Enabled visual Transition intervals admitted to the schedule.
    pub transition_intervals: usize,
    /// Merged visible-Track activity intervals admitted to the global index.
    pub track_activity_intervals: usize,
}

/// Work performed by one exact-time interval query.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PreparedVisualScheduleQueryDiagnostics {
    /// Visible authored Tracks selected by the global activity index.
    pub queried_tracks: usize,
    /// Global Track-activity interval-tree nodes visited.
    pub visited_track_activity_nodes: usize,
    /// Global Track-activity interval records inspected.
    pub inspected_track_activity_entries: usize,
    /// Interval-tree nodes visited across Clip and Transition indexes.
    ///
    /// This aggregate includes the global Track-activity query.
    pub visited_interval_nodes: usize,
    /// Interval records inspected across Clip and Transition indexes.
    ///
    /// This aggregate includes the global Track-activity query.
    pub inspected_interval_entries: usize,
    /// Ordered visual items emitted for render-plan construction.
    pub emitted_items: usize,
}

/// One visible prepared Clip occurrence whose execution interval intersects a
/// requested inclusive Sequence-time window.
///
/// This is range-level dependency evidence, not a second render plan. The
/// canonical schedule owns visibility, mute, disabled-Clip, Transition
/// endpoint, placement, and Clip-local-time interpretation.
#[derive(Debug, Clone)]
pub struct PreparedVisualScheduleRangeClip {
    /// Stable Clip/Transition-endpoint execution identity.
    pub placement: TimelineClipExecutionRef,
    /// Immutable payload selected by the prepared author revision.
    pub content: ClipContent,
    /// First Clip-local time conservatively reachable in the requested window.
    pub first_clip_time: TimelineTime,
    /// Last Clip-local time conservatively reachable in the requested window.
    pub last_clip_time: TimelineTime,
    /// First Sequence-local time in the intersected dependency window.
    pub first_sequence_time: TimelineTime,
    /// Last Sequence-local time in the intersected dependency window.
    pub last_sequence_time: TimelineTime,
}

/// Proven direct source interval for one otherwise identity visual range.
///
/// This is author-semantic evidence only. A delivery Adapter must still prove
/// physical source revision, codec, packet, raster, cadence, signal, and color
/// compatibility before reusing encoded essence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreparedVisualSourceIdentity {
    /// Sole file-backed media identity covering the requested range.
    pub asset_id: AssetId,
    /// Exact half-open source-local interval selected by the 1x placement.
    pub source_range: TimelineTimeRange,
}

impl PreparedVisualScheduleQueryDiagnostics {
    fn accumulate(&mut self, query: IntervalQueryDiagnostics) {
        self.visited_interval_nodes =
            self.visited_interval_nodes.saturating_add(query.visited_nodes);
        self.inspected_interval_entries =
            self.inspected_interval_entries.saturating_add(query.inspected_entries);
    }
}

/// Immutable Sequence visual execution index shared by Preview and Export.
///
/// The schedule retains video Tracks and visual Transitions, plus compact
/// audio placement facts for Tracks requested by Sound Timecode titles.
/// Dynamic Clip properties are evaluated only after interval selection.
pub struct PreparedVisualSchedule {
    key: PreparedVisualScheduleKey,
    time_base: Rational,
    resolution: mondrian_core::Resolution,
    timeline_display: mondrian_core::TimelineDisplaySettings,
    working_color_space: WorkingColorSpace,
    auto_tone_map_media: bool,
    sound_timecode_tracks: Vec<PreparedSoundTimecodeTrack>,
    tracks: Vec<PreparedVisualTrack>,
    active_tracks: IntervalIndex<usize>,
    clip_locations: HashMap<ClipId, PreparedVisualClipLocation>,
    diagnostics: PreparedVisualScheduleDiagnostics,
}

#[derive(Debug, Clone, Copy)]
struct PreparedVisualClipLocation {
    track_index: usize,
    clip_index: usize,
    effect_sequence_range: TimelineTimeRange,
}

/// Frozen source definitions reachable before a set of Adjustment occurrences.
/// An exact requested time selects the actual contributors later.
#[derive(Default)]
pub struct PreparedAdjustmentSourceInventory<'a> {
    /// Ordinary Clip producers and Transition endpoints.
    pub clips: Vec<(ClipId, &'a ClipContent)>,
    /// Enabled Transitions that can contribute to the prefix.
    pub transition_ids: Vec<VideoTransitionId>,
}

impl PreparedVisualSchedule {
    /// Enabled source definitions on visible, unmuted Tracks. This is a static
    /// metadata catalog, not an evaluation, source-time map or availability
    /// claim. Source capture can retain future/history recipes without a
    /// second author traversal or admitting any image work.
    pub fn source_clips(&self) -> impl Iterator<Item = (ClipId, &ClipContent)> {
        self.tracks
            .iter()
            .filter(|track| track.track.is_visible && !track.track.is_muted)
            .flat_map(|track| track.track.clips.iter().filter(|clip| !clip.is_disabled))
            .map(|clip| (clip.id, &clip.content))
    }

    /// Enabled named picture dependencies in discovery order. The roots are
    /// selected by the caller's visual plan. Source contribution visibility
    /// does not participate in the walk.
    pub fn image_dependencies(
        &self,
        roots: impl IntoIterator<Item = ClipId>,
    ) -> Vec<(ClipId, &ClipContent)> {
        let mut pending: Vec<_> = roots.into_iter().collect();
        let mut targets = HashSet::new();
        let mut sources = Vec::new();
        let mut index = 0;
        while let Some(&owner) = pending.get(index) {
            index += 1;
            for id in self.clip_image_targets(owner) {
                if targets.insert(id) {
                    let clip = self.indexed_clip(id).expect("validated picture dependency");
                    pending.push(id);
                    sources.push((id, &clip.content));
                }
            }
        }
        sources
    }

    /// Direct picture dependencies. Saved connections
    /// of disabled effects remain validated but do not request images.
    fn clip_image_targets(&self, owner: ClipId) -> impl Iterator<Item = ClipId> + '_ {
        self.clip_locations.get(&owner).into_iter().flat_map(|location| {
            let track = &self.tracks[location.track_index];
            let clip = &track.track.clips[location.clip_index];
            let effects = &track.clip_effects[location.clip_index];
            clip.effect_image_inputs
                .iter()
                .filter(|row| effects.iter().any(|e| e.id == row.effect_id && e.is_enabled))
                .flat_map(|row| &row.inputs)
                .filter_map(|input| match input.source {
                    crate::EffectImageInputSource::Upstream => None,
                    crate::EffectImageInputSource::ClipImage { clip_id } => Some(clip_id),
                })
        })
    }

    fn indexed_clip(&self, id: ClipId) -> Option<&crate::Clip> {
        let location = self.clip_locations.get(&id)?;
        Some(&self.tracks[location.track_index].track.clips[location.clip_index])
    }

    fn picture_clip(&self, id: ClipId) -> Result<&crate::Clip> {
        self.indexed_clip(id)
            .filter(|clip| !matches!(clip.content, ClipContent::AdjustmentLayer { .. }))
            .ok_or_else(|| {
                schedule_error(self.key.sequence_id, format!("missing picture Clip {id}"))
            })
    }

    /// Project the source's original nominal placement to its consumer's
    /// Clip author clock. This range does not gate historical source samples.
    pub fn clip_image_nominal_range(
        &self,
        owner: ClipId,
        target: ClipId,
    ) -> Result<TimelineTimeRange> {
        let source = self.picture_clip(target)?;
        let owner = self.indexed_clip(owner).ok_or_else(|| {
            schedule_error(
                self.key.sequence_id,
                format!("missing image consumer Clip {owner}"),
            )
        })?;
        Ok(TimelineTimeRange::new(
            owner.timeline_to_clip_time(source.position)?,
            source.duration,
        )?)
    }

    /// Select the bare source at exact Sequence time, even if it would not
    /// contribute to the composition at that instant.
    pub fn picture_clip_placement(
        &self,
        id: ClipId,
        sequence_time: TimelineTime,
    ) -> Result<TimelineClipExecutionRef> {
        Ok(TimelineClipExecutionRef {
            sequence_id: self.key.sequence_id,
            sequence_revision: self.key.revision,
            clip_id: id,
            clip_time: self.picture_clip(id)?.timeline_to_clip_time(sequence_time)?,
            endpoint: TimelineClipEndpointContext::Ordinary,
        })
    }

    /// Enabled Transition definitions on visible, unmuted Tracks, in Track order.
    /// Preparation borrows the same frozen author allocations as frame queries;
    /// no second PropertyBag or lookup index is created.
    pub fn video_transition_definitions(
        &self,
    ) -> impl Iterator<
        Item = (
            VideoTransitionId,
            &Arc<FlatVideoTransitionDefinitionSnapshot>,
        ),
    > {
        self.tracks
            .iter()
            .filter(|track| track.track.is_visible && !track.track.is_muted)
            .flat_map(|track| track.transitions.iter())
            .map(|transition| (transition.transition_id, &transition.definition))
    }

    fn transition_location(
        &self,
        transition_id: VideoTransitionId,
    ) -> Result<(usize, &PreparedVisualTransition)> {
        self.tracks
            .iter()
            .enumerate()
            .filter(|(_, track)| track.track.is_visible && !track.track.is_muted)
            .find_map(|(index, track)| {
                track
                    .transitions
                    .iter()
                    .find(|transition| transition.transition_id == transition_id)
                    .map(|transition| (index, transition))
            })
            .ok_or_else(|| {
                schedule_error(
                    self.key.sequence_id,
                    format!(
                        "Transition {transition_id} is absent from this prepared visual source"
                    ),
                )
            })
    }

    /// Original source definitions potentially used by either endpoint or its
    /// historical lower stack. Reading these facts maps no Clip clock, evaluates
    /// no Effect and admits no source image. Consumers may freeze physical
    /// recipes; availability and exact samples remain demand-time decisions.
    pub fn transition_source_clips(
        &self,
        transition_id: VideoTransitionId,
    ) -> Result<impl Iterator<Item = (ClipId, &ClipContent)>> {
        let (boundary, transition) = self.transition_location(transition_id)?;
        let track = &self.tracks[boundary].track;
        let endpoints = [transition.left_index, transition.right_index];
        Ok(self.tracks[..boundary]
            .iter()
            .filter(|track| track.track.is_visible && !track.track.is_muted)
            .flat_map(|track| track.track.clips.iter().filter(|clip| !clip.is_disabled))
            .chain(endpoints.into_iter().map(move |index| &track.clips[index]))
            .map(|clip| (clip.id, &clip.content)))
    }

    /// Original Transition's lower-Track boundary at an independent Sequence
    /// time. Neither endpoint value/clock is required to select this stack.
    pub fn flat_visual_items_below_transition_at(
        &self,
        transition_id: VideoTransitionId,
        time: TimelineTime,
    ) -> Result<Vec<FlatVisualItem>> {
        let (boundary, _) = self.transition_location(transition_id)?;
        self.flat_visual_items_before(time, boundary, None).map(|(items, _)| items)
    }

    /// Original nominal output interval of an enabled Transition on a visible,
    /// unmuted Track. This reads only author topology; it does not project either
    /// endpoint's clock, evaluate its Effects or determine image availability.
    pub fn video_transition_range(
        &self,
        transition_id: VideoTransitionId,
    ) -> Result<TimelineTimeRange> {
        Ok(self.transition_location(transition_id)?.1.sequence_range)
    }

    /// Select one original Transition placement at exact Sequence time.
    /// The ID selects topology independently from the Transition active at that
    /// time. This observes frozen author mappings only, not source availability,
    /// effect execution or pixels. Only the selected slot's clock is mapped.
    pub fn transition_input_placement_at(
        &self,
        transition_id: VideoTransitionId,
        slot: u16,
        time: TimelineTime,
    ) -> Result<TimelineClipExecutionRef> {
        let (track_index, transition) = self.transition_location(transition_id)?;
        let track = &self.tracks[track_index];
        let (index, endpoint) = match slot {
            0 => (
                transition.left_index,
                TimelineClipEndpointContext::TransitionLeft { transition_id },
            ),
            1 => (
                transition.right_index,
                TimelineClipEndpointContext::TransitionRight { transition_id },
            ),
            _ => {
                return Err(schedule_error(
                    self.key.sequence_id,
                    "Transition input slot is not left or right",
                ))
            }
        };
        let clip = &track.track.clips[index];
        Ok(TimelineClipExecutionRef {
            sequence_id: self.key.sequence_id,
            sequence_revision: self.key.revision,
            clip_id: clip.id,
            clip_time: clip.timeline_to_clip_time(time)?,
            endpoint,
        })
    }

    /// Nominal output envelopes of the two complete Timeline input producers.
    /// Each input is the original endpoint over its lower Track stack. Its
    /// advertised interval follows that endpoint's authored Effect output uses,
    /// including enabled Transitions, in the Sequence clock. The lower stack or
    /// hidden endpoint handles may still supply images outside this metadata.
    /// Neither endpoint clock nor physical media availability is queried here.
    pub fn transition_input_nominal_ranges(
        &self,
        transition_id: VideoTransitionId,
    ) -> Result<[TimelineTimeRange; 2]> {
        let (track_index, transition) = self.transition_location(transition_id)?;
        let track = &self.tracks[track_index];
        Ok(
            [transition.left_index, transition.right_index].map(|index| {
                let id = track.track.clips[index].id;
                self.clip_locations[&id].effect_sequence_range
            }),
        )
    }

    /// Compile one validated Sequence revision into immutable interval indexes.
    pub fn compile(sequence: &Sequence) -> Result<Self> {
        if sequence
            .video_tracks
            .iter()
            .chain(&sequence.audio_tracks)
            .flat_map(|track| &track.clips)
            .any(|clip| !clip.effect_image_inputs.is_empty())
        {
            sequence
                .validate_effect_image_inputs()
                .map_err(|error| schedule_error(sequence.id, error.to_string()))?;
        }
        let mut tracks = sequence
            .video_tracks
            .iter()
            .enumerate()
            .map(|(track_index, track)| {
                PreparedVisualTrack::compile(sequence.id, track_index, track)
            })
            .collect::<Result<Vec<_>>>()?;

        for transition in &sequence.video_transitions {
            validate_video_transition(&sequence.video_tracks, transition)?;
            let (track_index, left_index, right_index) =
                locate_transition_endpoints(&sequence.video_tracks, transition).ok_or_else(
                    || {
                        schedule_error(
                            sequence.id,
                            format!(
                                "visual Transition {} endpoints disappeared during preparation",
                                transition.id
                            ),
                        )
                    },
                )?;
            tracks[track_index].add_transition(transition, left_index, right_index)?;
        }
        for track in &mut tracks {
            track.finish_transitions();
        }
        let mut active_track_entries = Vec::new();
        for (track_index, track) in tracks.iter().enumerate() {
            active_track_entries.extend(
                track
                    .merged_activity_intervals()?
                    .into_iter()
                    .map(|(start, end)| IntervalEntry { start, end, value: track_index }),
            );
        }
        let active_tracks = IntervalIndex::new(active_track_entries);
        let track_activity_intervals = active_tracks.len();
        let mut clip_locations = HashMap::new();
        for (prepared_track_index, prepared) in tracks.iter().enumerate() {
            for (clip_index, clip) in prepared.track.clips.iter().enumerate() {
                let location = PreparedVisualClipLocation {
                    track_index: prepared_track_index,
                    clip_index,
                    effect_sequence_range: TimelineTimeRange::new(clip.position, clip.duration)?,
                };
                if clip_locations.insert(clip.id, location).is_some() {
                    return Err(schedule_error(
                        sequence.id,
                        format!("Clip identity {} occurs more than once", clip.id),
                    ));
                }
            }
        }
        // Freeze every authored direct use in the existing Clip index. A
        // Transition evaluates its original endpoints outside visible trims;
        // its native Effect duration must be stable across all those frames.
        for prepared in &tracks {
            for transition in &prepared.transitions {
                let end = transition.sequence_range.end()?;
                for index in [transition.left_index, transition.right_index] {
                    let location = clip_locations
                        .get_mut(&prepared.track.clips[index].id)
                        .expect("validated Transition endpoint is indexed");
                    let start =
                        location.effect_sequence_range.start.min(transition.sequence_range.start);
                    let end = location.effect_sequence_range.end()?.max(end);
                    location.effect_sequence_range =
                        TimelineTimeRange::new(start, end.checked_sub(start)?)?;
                }
            }
        }

        let clip_intervals = tracks.iter().map(|track| track.clip_intervals.len()).sum::<usize>();
        let transition_intervals =
            tracks.iter().map(|track| track.transition_intervals.len()).sum::<usize>();
        Ok(Self {
            key: PreparedVisualScheduleKey::for_sequence(sequence),
            time_base: sequence.time_base(),
            resolution: sequence.settings.resolution,
            timeline_display: sequence.settings.timeline_display,
            working_color_space: sequence.settings.color.working_color_space,
            auto_tone_map_media: sequence.settings.color.input.auto_tone_map_media,
            active_tracks,
            clip_locations,
            sound_timecode_tracks: sequence
                .sound_timecode_tracks()
                .map(PreparedSoundTimecodeTrack::compile)
                .collect::<Result<_>>()?,
            diagnostics: PreparedVisualScheduleDiagnostics {
                sequence_id: sequence.id,
                revision: sequence.revision,
                video_tracks: tracks.len(),
                clip_intervals,
                transition_intervals,
                track_activity_intervals,
            },
            tracks,
        })
    }

    /// Sequence identity compiled by this schedule.
    pub const fn sequence_id(&self) -> SequenceId {
        self.key.sequence_id
    }

    /// Exact author revision compiled by this schedule.
    pub const fn revision(&self) -> SequenceRevision {
        self.key.revision
    }

    /// Sound metadata evidence reachable on the selected audio Track(s) over
    /// one inclusive Sequence window, or all placements for unbounded history.
    /// No audio essence is needed.
    pub fn sound_timecode_dependencies(
        &self,
        track_id: Option<TrackId>,
        window: Option<(TimelineTime, TimelineTime)>,
    ) -> impl Iterator<Item = (AssetId, AudioSourceComponentId)> + '_ {
        self.sound_timecode_tracks
            .iter()
            .filter(move |track| track_id.is_none_or(|id| track.id == id))
            .flat_map(move |track| {
                let indices = match window {
                    Some((first, last)) => track.intervals.query_range(first, last).values,
                    None => (0..track.clips.len()).collect(),
                };
                indices.into_iter().flat_map(|index| {
                    let clip = &track.clips[index];
                    clip.components.iter().copied().map(|id| (clip.asset, id))
                })
            })
    }

    /// Conservative heap estimate for the compact audio title index.
    pub fn sound_timecode_retained_bytes(&self) -> usize {
        self.sound_timecode_tracks.iter().fold(0usize, |bytes, track| {
            bytes
                .saturating_add(std::mem::size_of::<PreparedSoundTimecodeTrack>() + 64)
                .saturating_add(track.clips.iter().fold(0usize, |bytes, clip| {
                    bytes
                        .saturating_add(std::mem::size_of::<PreparedSoundTimecodeClip>() + 256)
                        .saturating_add(std::mem::size_of_val(clip.components.as_ref()))
                }))
        })
    }

    /// Return immutable preparation facts.
    pub const fn diagnostics(&self) -> PreparedVisualScheduleDiagnostics {
        self.diagnostics
    }

    /// Stable Clip-author-time envelope of its placement and enabled authored
    /// Transition endpoint uses. This is the host-owned Effect output duration,
    /// not visibility, physical media bounds or complete input-image availability.
    /// Reading it does not admit a render or change the original source map.
    pub fn clip_effect_evaluation_range(&self, clip_id: ClipId) -> Result<TimelineTimeRange> {
        let location = self.clip_locations.get(&clip_id).ok_or_else(|| {
            schedule_error(
                self.key.sequence_id,
                format!("Clip {clip_id} is absent from this schedule"),
            )
        })?;
        let clip = &self.tracks[location.track_index].track.clips[location.clip_index];
        TimelineTimeRange::new(
            clip.timeline_to_clip_time(location.effect_sequence_range.start)?,
            location.effect_sequence_range.duration,
        )
        .map_err(Into::into)
    }

    /// Map one exact signed temporal Clip-local Effect request through the sole
    /// prepared placement/retime authority.
    ///
    /// This method deliberately does not clamp to the visible placement. A
    /// finite temporal Effect may use valid hidden source handles before a
    /// trimmed in-edge or after a trimmed out-edge. Media interpretation grids are applied by the concrete
    /// media Adapter after this exact author-domain result.
    pub fn sample_clip_source(
        &self,
        placement: TimelineClipExecutionRef,
        requested_clip_time: TimelineTime,
    ) -> Result<mondrian_core::SourceSampleTarget> {
        let sequence_time = self.clip_to_sequence_time(placement, requested_clip_time)?;
        let (track_index, clip_index) = self.clip_location(placement)?;
        self.tracks[track_index].track.clips[clip_index].timeline_to_source_sample(sequence_time)
    }

    /// Read source semantics from this exact prepared placement, including a
    /// validated Transition endpoint. Temporal consumers must not reopen the
    /// mutable author Clip or accept source facts from an unrelated render plan.
    pub fn clip_content(&self, placement: TimelineClipExecutionRef) -> Result<&ClipContent> {
        let (track_index, clip_index) = self.clip_location(placement)?;
        Ok(&self.tracks[track_index].track.clips[clip_index].content)
    }

    /// Frozen author stack for pre-raster source sampling at arbitrary clip times.
    pub fn clip_effect_stack(
        &self,
        placement: TimelineClipExecutionRef,
    ) -> Result<&[mondrian_core::effect_data::EffectNode]> {
        let (track_index, clip_index) = self.clip_location(placement)?;
        Ok(&self.tracks[track_index].clip_effects[clip_index])
    }

    /// Visible, half-open Clip author range. Transition handles do not change
    /// the trim origin used by consumers that select windows on the Clip grid.
    pub fn clip_effect_input_author_range(
        &self,
        placement: TimelineClipExecutionRef,
    ) -> Result<TimelineTimeRange> {
        let (track_index, clip_index) = self.clip_location(placement)?;
        let clip = &self.tracks[track_index].track.clips[clip_index];
        Ok(TimelineTimeRange::new(clip.clip_time_in, clip.duration)?)
    }

    /// Prove a same-Sequence picture Clip dependency in strict compositor order.
    ///
    /// Ordinary clips use the schedule's track and sorted clip indexes. A
    /// Transition is emitted before ordinary clips on its track, so either
    /// endpoint may only reference an earlier track.
    pub fn admit_auxiliary_clip(
        &self,
        consumer: TimelineClipExecutionRef,
        source_id: ClipId,
    ) -> std::result::Result<PreparedAuxiliaryClipPlacement, AuxiliaryClipAdmissionError> {
        self.admit_auxiliary_clip_source(source_id, Some(consumer))
    }

    /// Prove an independent Clip source for the final Timeline Grade.
    pub fn admit_auxiliary_clip_for_grade(
        &self,
        source_id: ClipId,
    ) -> std::result::Result<PreparedAuxiliaryClipPlacement, AuxiliaryClipAdmissionError> {
        self.admit_auxiliary_clip_source(source_id, None)
    }

    fn admit_auxiliary_clip_source(
        &self,
        source_id: ClipId,
        consumer: Option<TimelineClipExecutionRef>,
    ) -> std::result::Result<PreparedAuxiliaryClipPlacement, AuxiliaryClipAdmissionError> {
        let consumer = consumer
            .map(|placement| self.clip_location(placement).map(|location| (placement, location)))
            .transpose()
            .map_err(AuxiliaryClipAdmissionError::InvalidConsumer)?;
        let source = self
            .clip_locations
            .get(&source_id)
            .map(|location| (location.track_index, location.clip_index))
            .ok_or(AuxiliaryClipAdmissionError::Unavailable { clip_id: source_id })?;
        if let Some((consumer, consumer_location)) = consumer {
            let earlier = match consumer.endpoint {
                TimelineClipEndpointContext::Ordinary => source < consumer_location,
                TimelineClipEndpointContext::TransitionLeft { .. }
                | TimelineClipEndpointContext::TransitionRight { .. } => {
                    source.0 < consumer_location.0
                }
            };
            if !earlier {
                return Err(AuxiliaryClipAdmissionError::NotEarlier {
                    clip_id: source_id,
                    consumer_id: consumer.clip_id,
                });
            }
        }
        let track = &self.tracks[source.0].track;
        let clip = &track.clips[source.1];
        if clip.is_disabled || !track.is_visible || track.is_muted {
            return Err(AuxiliaryClipAdmissionError::Unavailable { clip_id: source_id });
        }
        if matches!(clip.content, ClipContent::AdjustmentLayer { .. }) {
            return Err(AuxiliaryClipAdmissionError::NotIndependent { clip_id: source_id });
        }
        let available = TimelineTimeRange::new(clip.position, clip.duration).map_err(|error| {
            AuxiliaryClipAdmissionError::InvalidRange { clip_id: source_id, error }
        })?;
        Ok(PreparedAuxiliaryClipPlacement {
            placement: TimelineClipExecutionRef {
                sequence_id: self.key.sequence_id,
                sequence_revision: self.key.revision,
                clip_id: source_id,
                clip_time: clip.clip_time_in,
                endpoint: TimelineClipEndpointContext::Ordinary,
            },
            available,
        })
    }

    /// Evaluate an admitted source at the consumer's retimed Sequence instant.
    /// The source keeps its own Clip-local processing and media retime.
    pub fn evaluate_auxiliary_clip(
        &self,
        consumer: TimelineClipExecutionRef,
        source_id: ClipId,
        retime: VisualSourceRetime,
    ) -> std::result::Result<PreparedAuxiliaryClipSample, AuxiliaryClipAdmissionError> {
        self.evaluate_auxiliary_clip_at(consumer, source_id, retime, consumer.clip_time)
    }

    /// Preserve the admitted placement, including its Transition endpoint,
    /// while sampling a historical instant in the consumer's author clock.
    pub fn evaluate_auxiliary_clip_at(
        &self,
        consumer: TimelineClipExecutionRef,
        source_id: ClipId,
        retime: VisualSourceRetime,
        consumer_time: TimelineTime,
    ) -> std::result::Result<PreparedAuxiliaryClipSample, AuxiliaryClipAdmissionError> {
        let admitted = self.admit_auxiliary_clip(consumer, source_id)?;
        let sequence_time = self
            .clip_to_sequence_time(consumer, consumer_time)
            .map_err(AuxiliaryClipAdmissionError::InvalidConsumer)?;
        self.evaluate_admitted_auxiliary_clip(admitted, sequence_time, retime)
    }

    /// Sample an independent picture Clip for the final Timeline Grade.
    /// The grade follows all tracks and supplies its own Sequence instant.
    pub fn evaluate_auxiliary_clip_for_grade(
        &self,
        sequence_time: TimelineTime,
        source_id: ClipId,
        retime: VisualSourceRetime,
    ) -> std::result::Result<PreparedAuxiliaryClipSample, AuxiliaryClipAdmissionError> {
        let admitted = self.admit_auxiliary_clip_for_grade(source_id)?;
        self.evaluate_admitted_auxiliary_clip(admitted, sequence_time, retime)
    }

    /// Sample the original picture of an exact Clip occurrence at another time.
    ///
    /// The renderer still has to prove which part of the Effect stack enters
    /// the consumer. This address cannot be used as an authored Clip reference.
    pub fn sample_clip_effect_input(
        &self,
        placement: TimelineClipExecutionRef,
        retime: VisualSourceRetime,
    ) -> std::result::Result<PreparedAuxiliaryClipSample, AuxiliaryClipAdmissionError> {
        let admitted = self.admit_clip_effect_input(placement)?;
        let sequence_time = self
            .clip_to_sequence_time(placement, placement.clip_time)
            .map_err(AuxiliaryClipAdmissionError::InvalidConsumer)?;
        self.evaluate_admitted_auxiliary_clip(admitted, sequence_time, retime)
    }

    /// Prove the exact interval available to a historical input of this Clip.
    pub fn admit_clip_effect_input(
        &self,
        placement: TimelineClipExecutionRef,
    ) -> std::result::Result<PreparedAuxiliaryClipPlacement, AuxiliaryClipAdmissionError> {
        let (track_index, clip_index) = self
            .clip_location(placement)
            .map_err(AuxiliaryClipAdmissionError::InvalidConsumer)?;
        let track = &self.tracks[track_index];
        let clip = &track.track.clips[clip_index];
        if clip.is_disabled || !track.track.is_visible || track.track.is_muted {
            return Err(AuxiliaryClipAdmissionError::Unavailable { clip_id: clip.id });
        }
        if matches!(clip.content, ClipContent::AdjustmentLayer { .. }) {
            return Err(AuxiliaryClipAdmissionError::NotIndependent { clip_id: clip.id });
        }
        let mut start = clip.position;
        let mut end = clip.end_position().map_err(AuxiliaryClipAdmissionError::Evaluation)?;
        if let TimelineClipEndpointContext::TransitionLeft { transition_id }
        | TimelineClipEndpointContext::TransitionRight { transition_id } = placement.endpoint
        {
            let transition = track
                .transitions
                .iter()
                .find(|transition| transition.transition_id == transition_id)
                .expect("the placement was validated against this transition");
            start = start.min(transition.sequence_range.start);
            end = end.max(transition.sequence_range.end().map_err(VisualSourceTimeError::from)?);
        }
        let available = end
            .checked_sub(start)
            .and_then(|duration| TimelineTimeRange::new(start, duration))
            .map_err(|error| AuxiliaryClipAdmissionError::InvalidRange {
                clip_id: clip.id,
                error,
            })?;
        Ok(PreparedAuxiliaryClipPlacement { placement, available })
    }

    fn evaluate_admitted_auxiliary_clip(
        &self,
        admitted: PreparedAuxiliaryClipPlacement,
        sequence_time: TimelineTime,
        retime: VisualSourceRetime,
    ) -> std::result::Result<PreparedAuxiliaryClipSample, AuxiliaryClipAdmissionError> {
        let time = retime.sample(sequence_time, admitted.available)?;
        let mut placement = admitted.placement;
        let Some(target) = time.source_sample else {
            return Ok(PreparedAuxiliaryClipSample { placement, time, source: None });
        };
        let frame_rate = Rational::new(self.time_base.den, self.time_base.num);
        let sample_time = admitted.sample_time(target, frame_rate)?;
        let (track_index, clip_index) =
            self.clip_location(placement).map_err(AuxiliaryClipAdmissionError::Evaluation)?;
        let track = &self.tracks[track_index];
        let source = flatten_visual_clip_with_effect_snapshots(
            &track.track.clips[clip_index],
            &track.track,
            track.track_index,
            track.track.evaluate_opacity(sample_time).clamp(0.0, 1.0),
            sample_time,
            Arc::clone(&track.clip_effects[clip_index]),
            Arc::clone(&track.clip_masks[clip_index]),
        )
        .map_err(AuxiliaryClipAdmissionError::Evaluation)?;
        placement.clip_time = source.clip_time;
        Ok(PreparedAuxiliaryClipSample { placement, time, source: Some(source) })
    }

    /// Borrow image connection intent from the same frozen author snapshot as
    /// source-time mapping. Slot order still belongs to the compiled Definition.
    pub fn clip_effect_image_inputs(
        &self,
        placement: TimelineClipExecutionRef,
        effect_id: mondrian_core::EffectId,
    ) -> Result<Option<&[crate::EffectImageInput]>> {
        let (track, clip) = self.clip_location(placement)?;
        Ok(self.tracks[track].track.clips[clip].image_inputs_for_effect(effect_id))
    }

    /// Check immutable connection intent independently of parameter time.
    pub fn clip_has_declared_upstream_input(
        &self,
        placement: TimelineClipExecutionRef,
    ) -> Result<bool> {
        let (track, clip) = self.clip_location(placement)?;
        let prepared = &self.tracks[track];
        Ok(
            prepared.track.clips[clip].effect_image_inputs.iter().any(|row| {
                row.inputs
                    .iter()
                    .any(|input| input.source == crate::EffectImageInputSource::Upstream)
                    && prepared.clip_effects[clip]
                        .iter()
                        .any(|effect| effect.id == row.effect_id && effect.is_enabled)
            }),
        )
    }

    /// Evaluate one frozen placement at exact Sequence-local author time.
    ///
    /// The supplied reference selects the original Clip and exact Transition
    /// side even outside their visible intervals. Clip animation and source
    /// retime use their existing independent mappings; neither is inferred from
    /// a native plugin's current image or normalized Transition progress.
    /// This plans author state only: it does not decode, render, or admit pixels.
    pub fn clip_at_sequence_time(
        &self,
        placement: TimelineClipExecutionRef,
        sequence_time: TimelineTime,
    ) -> Result<FlatActiveClip> {
        let (track_index, clip_index) = self.clip_location(placement)?;
        let prepared = &self.tracks[track_index];
        flatten_visual_clip_with_effect_snapshots(
            &prepared.track.clips[clip_index],
            &prepared.track,
            prepared.track_index,
            prepared.track.evaluate_opacity(sequence_time).clamp(0.0, 1.0),
            sequence_time,
            Arc::clone(&prepared.clip_effects[clip_index]),
            Arc::clone(&prepared.clip_masks[clip_index]),
        )
    }

    /// Map one exact Clip-local Effect instant back into the owning Sequence
    /// author-time domain without applying source retime.
    ///
    /// Temporal Effect parameter evaluation and frame-seed derivation use
    /// this mapping; media sampling continues through [`Self::sample_clip_source`].
    pub fn clip_to_sequence_time(
        &self,
        placement: TimelineClipExecutionRef,
        requested_clip_time: TimelineTime,
    ) -> Result<TimelineTime> {
        let (track_index, clip_index) = self.clip_location(placement)?;
        self.tracks[track_index].track.clips[clip_index].clip_to_timeline_time(requested_clip_time)
    }

    fn clip_location(&self, placement: TimelineClipExecutionRef) -> Result<(usize, usize)> {
        if placement.sequence_id != self.key.sequence_id
            || placement.sequence_revision != self.key.revision
        {
            return Err(schedule_error(
                self.key.sequence_id,
                format!(
                    "Clip {} execution reference belongs to Sequence {} revision {:?}, expected revision {:?}",
                    placement.clip_id,
                    placement.sequence_id,
                    placement.sequence_revision,
                    self.key.revision
                ),
            ));
        }
        let location = self.clip_locations.get(&placement.clip_id).copied().ok_or_else(|| {
            schedule_error(
                self.key.sequence_id,
                format!(
                    "Clip {} is absent from prepared revision {:?}",
                    placement.clip_id, self.key.revision
                ),
            )
        })?;
        let (track_index, clip_index) = (location.track_index, location.clip_index);
        let prepared = &self.tracks[track_index];
        validate_endpoint_context(
            self.key.sequence_id,
            prepared,
            clip_index,
            placement.endpoint,
        )?;
        Ok((track_index, clip_index))
    }

    /// Evaluate the ordered visual program and report interval-query work.
    pub fn flat_visual_items_at_with_diagnostics(
        &self,
        time: TimelineTime,
    ) -> Result<(Vec<FlatVisualItem>, PreparedVisualScheduleQueryDiagnostics)> {
        self.flat_visual_items_before(time, self.tracks.len(), None)
    }

    /// Evaluate the incoming canvas below one frozen placement's Track.
    ///
    /// The strong reference selects the boundary even outside its active
    /// interval. The entire selected Track and every higher Track are excluded,
    /// so a later Transition on that Track cannot become a temporal dependency
    /// of the original endpoint. This selects author work, not pixels or a
    /// full-Sequence grade.
    pub fn flat_visual_items_below_clip_at(
        &self,
        placement: TimelineClipExecutionRef,
        time: TimelineTime,
    ) -> Result<Vec<FlatVisualItem>> {
        let (track_index, _) = self.clip_location(placement)?;
        self.flat_visual_items_before(time, track_index, None).map(|(items, _)| items)
    }

    /// Select the canvas entering the original Adjustment occurrence at an
    /// independent Sequence time. The boundary holds outside its visible trim.
    /// The owning Track contributes any active Transition and earlier Clips in
    /// the same order as the ordinary frame query.
    pub fn flat_visual_items_before_adjustment_at(
        &self,
        placement: TimelineClipExecutionRef,
        time: TimelineTime,
    ) -> Result<Vec<FlatVisualItem>> {
        let (track_index, clip_index) = self.adjustment_location(placement)?;
        self.flat_visual_items_before(time, track_index, Some(clip_index))
            .map(|(items, _)| items)
    }

    /// Source definitions from the union of possible ordered prefixes. Ordinary
    /// Clip boundaries nest, so one latest occurrence covers the whole union.
    /// Any enabled Transition on its Track is emitted before the ordinary Clips.
    pub fn adjustment_source_inventory(
        &self,
        adjustments: impl IntoIterator<Item = TimelineClipExecutionRef>,
    ) -> Result<PreparedAdjustmentSourceInventory<'_>> {
        let mut boundary = None;
        for placement in adjustments {
            boundary = boundary.max(Some(self.adjustment_location(placement)?));
        }
        let mut inventory = PreparedAdjustmentSourceInventory::default();
        let Some((track_index, clip_index)) = boundary else {
            return Ok(inventory);
        };
        for prepared in self.tracks[..=track_index]
            .iter()
            .filter(|p| p.track.is_visible && !p.track.is_muted)
        {
            let clips = &prepared.track.clips;
            let limit = if prepared.track_index == track_index {
                clip_index
            } else {
                clips.len()
            };
            inventory.clips.extend(
                clips[..limit]
                    .iter()
                    .filter(|clip| !clip.is_disabled)
                    .map(|clip| (clip.id, &clip.content)),
            );
            for transition in &prepared.transitions {
                inventory.transition_ids.push(transition.transition_id);
                for index in [transition.left_index, transition.right_index] {
                    let clip = &clips[index];
                    inventory.clips.push((clip.id, &clip.content));
                }
            }
        }
        Ok(inventory)
    }

    fn adjustment_location(&self, placement: TimelineClipExecutionRef) -> Result<(usize, usize)> {
        let (track_index, clip_index) = self.clip_location(placement)?;
        if placement.endpoint != TimelineClipEndpointContext::Ordinary
            || !matches!(
                self.tracks[track_index].track.clips[clip_index].content,
                ClipContent::AdjustmentLayer { .. }
            )
        {
            return Err(schedule_error(
                self.key.sequence_id,
                format!(
                    "Clip {} does not select an ordinary Adjustment",
                    placement.clip_id
                ),
            ));
        }
        Ok((track_index, clip_index))
    }

    fn flat_visual_items_before(
        &self,
        time: TimelineTime,
        boundary_track: usize,
        boundary_clip: Option<usize>,
    ) -> Result<(Vec<FlatVisualItem>, PreparedVisualScheduleQueryDiagnostics)> {
        let mut items = Vec::new();
        let mut diagnostics = PreparedVisualScheduleQueryDiagnostics::default();
        let mut active_tracks = self.active_tracks.query(time);
        diagnostics.visited_track_activity_nodes = active_tracks.diagnostics.visited_nodes;
        diagnostics.inspected_track_activity_entries = active_tracks.diagnostics.inspected_entries;
        diagnostics.accumulate(active_tracks.diagnostics);
        active_tracks.values.retain(|&track_index| {
            track_index < boundary_track
                || (track_index == boundary_track && boundary_clip.is_some())
        });
        active_tracks.values.sort_unstable();
        active_tracks.values.dedup();
        diagnostics.queried_tracks = active_tracks.values.len();
        for track_index in active_tracks.values {
            let prepared = &self.tracks[track_index];
            debug_assert!(prepared.track.is_visible && !prepared.track.is_muted);
            let track_opacity = prepared.track.evaluate_opacity(time).clamp(0.0, 1.0);
            let transition_query = prepared.transition_intervals.query(time);
            diagnostics.accumulate(transition_query.diagnostics);
            if transition_query.values.len() > 1 {
                return Err(schedule_error(
                    self.key.sequence_id,
                    format!(
                        "multiple visual Transitions are active on Track {}",
                        prepared.track.id
                    ),
                ));
            }
            let active_transition =
                transition_query.values.first().map(|index| &prepared.transitions[*index]);
            let replaced_endpoints =
                active_transition.map(|transition| (transition.left_index, transition.right_index));
            if let Some(transition) = active_transition {
                items.push(flatten_visual_transition_with_effect_snapshots(
                    transition.transition_id,
                    transition.sequence_range,
                    Arc::clone(&transition.definition),
                    &prepared.track.clips[transition.left_index],
                    &prepared.track.clips[transition.right_index],
                    &prepared.track,
                    prepared.track_index,
                    track_opacity,
                    time,
                    Arc::clone(&prepared.clip_effects[transition.left_index]),
                    Arc::clone(&prepared.clip_masks[transition.left_index]),
                    Arc::clone(&prepared.clip_effects[transition.right_index]),
                    Arc::clone(&prepared.clip_masks[transition.right_index]),
                )?);
            }

            let mut clip_query = prepared.clip_intervals.query(time);
            diagnostics.accumulate(clip_query.diagnostics);
            if track_index == boundary_track
                && let Some(limit) = boundary_clip
            {
                clip_query.values.retain(|&clip_index| clip_index < limit);
            }
            clip_query.values.sort_unstable();
            for clip_index in clip_query.values {
                if replaced_endpoints
                    .is_some_and(|(left, right)| clip_index == left || clip_index == right)
                {
                    continue;
                }
                items.push(FlatVisualItem::Clip(
                    flatten_visual_clip_with_effect_snapshots(
                        &prepared.track.clips[clip_index],
                        &prepared.track,
                        prepared.track_index,
                        track_opacity,
                        time,
                        Arc::clone(&prepared.clip_effects[clip_index]),
                        Arc::clone(&prepared.clip_masks[clip_index]),
                    )?,
                ));
            }
        }
        diagnostics.emitted_items = items.len();
        Ok((items, diagnostics))
    }

    /// Collect visible Clip dependency intervals intersecting one inclusive
    /// Sequence-time window without enumerating its frames.
    ///
    /// Ordinary Clip intervals and active Transition endpoint intervals are
    /// queried from the same immutable indexes used by frame evaluation.
    /// Callers may conservatively merge duplicate endpoint/ordinary evidence.
    pub fn range_clips(
        &self,
        first: TimelineTime,
        last: TimelineTime,
    ) -> Result<Vec<PreparedVisualScheduleRangeClip>> {
        if last < first {
            return Err(schedule_error(
                self.key.sequence_id,
                "visual dependency window ends before it starts",
            ));
        }
        let mut result = Vec::new();
        let mut active_tracks = self.active_tracks.query_range(first, last).values;
        active_tracks.sort_unstable();
        active_tracks.dedup();
        for track_index in active_tracks {
            let prepared = &self.tracks[track_index];
            debug_assert!(prepared.track.is_visible && !prepared.track.is_muted);

            let mut clip_indexes = prepared.clip_intervals.query_range(first, last).values;
            clip_indexes.sort_unstable();
            clip_indexes.dedup();
            for clip_index in clip_indexes {
                let clip = &prepared.track.clips[clip_index];
                prepared.push_range_clip(
                    self.key,
                    clip_index,
                    TimelineClipEndpointContext::Ordinary,
                    first.max(clip.position),
                    last.min(clip.end_position()?),
                    &mut result,
                )?;
            }

            let mut transition_indexes =
                prepared.transition_intervals.query_range(first, last).values;
            transition_indexes.sort_unstable();
            transition_indexes.dedup();
            for transition_index in transition_indexes {
                let transition = &prepared.transitions[transition_index];
                let transition_end = transition.sequence_range.end()?;
                let overlap_first = first.max(transition.sequence_range.start);
                let overlap_last = last.min(transition_end);
                prepared.push_range_clip(
                    self.key,
                    transition.left_index,
                    TimelineClipEndpointContext::TransitionLeft {
                        transition_id: transition.transition_id,
                    },
                    overlap_first,
                    overlap_last,
                    &mut result,
                )?;
                prepared.push_range_clip(
                    self.key,
                    transition.right_index,
                    TimelineClipEndpointContext::TransitionRight {
                        transition_id: transition.transition_id,
                    },
                    overlap_first,
                    overlap_last,
                    &mut result,
                )?;
            }
        }
        Ok(result)
    }

    /// Prove that one half-open visual range is a direct source identity.
    ///
    /// The proof fails closed for gaps, overlaps, Transitions, generated or
    /// nested content, retiming, interpretation overrides, non-identity
    /// Transform/Opacity/Blend state, enabled Effects, and active clip coverage.
    pub fn source_identity(
        &self,
        range: TimelineTimeRange,
    ) -> Result<Option<PreparedVisualSourceIdentity>> {
        if range.is_empty() {
            return Ok(None);
        }
        let range_end = range.end()?;
        let mut selected: Option<(&PreparedVisualTrack, usize)> = None;

        for track in self
            .tracks
            .iter()
            .filter(|track| track.track.is_visible && !track.track.is_muted)
        {
            if track.transitions.iter().any(|transition| {
                transition.sequence_range.start < range_end
                    && transition.sequence_range.end().is_ok_and(|end| end > range.start)
            }) {
                return Ok(None);
            }
            for (clip_index, clip) in track.track.clips.iter().enumerate() {
                if clip.is_disabled {
                    continue;
                }
                let clip_end = clip.end_position()?;
                if clip.position >= range_end || clip_end <= range.start {
                    continue;
                }
                if selected.replace((track, clip_index)).is_some() {
                    return Ok(None);
                }
            }
        }

        let Some((track, clip_index)) = selected else {
            return Ok(None);
        };
        let clip = &track.track.clips[clip_index];
        if clip.position > range.start || clip.end_position()? < range_end {
            return Ok(None);
        }
        let ClipContent::Media { asset_id, interpretation } = &clip.content else {
            return Ok(None);
        };
        if interpretation != &Default::default()
            || clip.source_time_scale() != mondrian_core::TimeScale::ONE
            || !clip.transform.is_static_identity()
            || clip.blend_mode.unwrap_or(track.track.blend_mode) != mondrian_core::BlendMode::Normal
            || track.track.blend_mode != mondrian_core::BlendMode::Normal
            || track.track.opacity.is_animated()
            || track.track.opacity.static_value()
                != &mondrian_core::automation::PropertyValue::Float(1.0)
            || track.clip_effects[clip_index].iter().any(|effect| effect.is_enabled)
            || track.clip_masks[clip_index].iter().any(|mask| mask.applies_clip_coverage())
        {
            return Ok(None);
        }
        let source_start = clip.timeline_to_source_time(range.start)?;
        Ok(Some(PreparedVisualSourceIdentity {
            asset_id: *asset_id,
            source_range: TimelineTimeRange::new(source_start, range.duration)?,
        }))
    }
}

/// Admitted source placement and its half-open Sequence-time interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreparedAuxiliaryClipPlacement {
    placement: TimelineClipExecutionRef,
    available: TimelineTimeRange,
}

/// Exact result of sampling an independent auxiliary Clip.
#[derive(Debug, Clone)]
pub struct PreparedAuxiliaryClipSample {
    placement: TimelineClipExecutionRef,
    time: VisualSourceTimeSample,
    source: Option<FlatActiveClip>,
}

impl PreparedAuxiliaryClipSample {
    /// Canonical source Clip placement and selected author time.
    pub const fn placement(&self) -> TimelineClipExecutionRef {
        self.placement
    }

    /// Exact request and boundary decision before lowering onto the visual grid.
    pub const fn time(&self) -> VisualSourceTimeSample {
        self.time
    }

    /// Frozen visual input. None is an explicit transparent boundary result.
    pub const fn source(&self) -> Option<&FlatActiveClip> {
        self.source.as_ref()
    }
}

impl PreparedAuxiliaryClipPlacement {
    /// Canonical placement with the Clip-local author time at its in-edge.
    pub const fn placement(self) -> TimelineClipExecutionRef {
        self.placement
    }

    /// Visible placement interval before auxiliary retime is applied.
    pub const fn available(self) -> TimelineTimeRange {
        self.available
    }

    /// Lower one target within this Clip interval using the same strict
    /// predecessor rule as standalone Clip materialization.
    pub fn sample_time(
        self,
        target: SourceSampleTarget,
        frame_rate: Rational,
    ) -> std::result::Result<TimelineTime, VisualSourceTimeError> {
        Ok(project_clip_sample_time(
            target,
            frame_rate,
            self.available.start,
        )?)
    }
}

pub(crate) fn project_clip_sample_time(
    target: SourceSampleTarget,
    frame_rate: Rational,
    in_edge: TimelineTime,
) -> Result<TimelineTime, mondrian_core::TimelineTimeError> {
    Ok(match target.boundary() {
        SourceSamplingBoundary::Covering => target.time(),
        SourceSamplingBoundary::StrictPredecessor => {
            let position = target.to_frame_position(frame_rate)?;
            // A Clip can be shorter than a grid cell and retain its in-edge.
            TimelineTime::from_frame_position(position)?.max(in_edge)
        }
    })
}

/// Reason a Clip reference cannot be resolved against this visual schedule.
#[derive(Debug, thiserror::Error)]
pub enum AuxiliaryClipAdmissionError {
    /// The consumer has an invalid or stale placement proof.
    #[error("invalid auxiliary consumer placement: {0}")]
    InvalidConsumer(MondrianError),
    /// The source is absent or currently disabled, hidden, or muted.
    #[error("auxiliary Clip {clip_id} is unavailable")]
    Unavailable {
        /// Authored source Clip identity.
        clip_id: ClipId,
    },
    /// Source must be strictly earlier than the consumer.
    #[error("auxiliary Clip {clip_id} must precede its consumer {consumer_id}")]
    NotEarlier {
        /// Authored source Clip identity.
        clip_id: ClipId,
        /// Exact consumer Clip identity.
        consumer_id: ClipId,
    },
    /// An adjustment layer has no independent picture output.
    #[error("auxiliary Clip {clip_id} has no independent picture output")]
    NotIndependent {
        /// Authored source Clip identity.
        clip_id: ClipId,
    },
    /// Source's frozen interval is not representable.
    #[error("invalid auxiliary Clip {clip_id} interval: {error}")]
    InvalidRange {
        /// Authored source Clip identity.
        clip_id: ClipId,
        /// Exact time contract failure.
        error: mondrian_core::TimelineTimeError,
    },
    /// The authored source retime or exact grid projection is invalid.
    #[error(transparent)]
    Time(#[from] VisualSourceTimeError),
    /// The frozen source failed visual evaluation.
    #[error("auxiliary Clip evaluation failed: {0}")]
    Evaluation(MondrianError),
}

impl PreparedVisualSchedule {
    fn first_title_source_at<'a, T>(
        &'a self,
        time: TimelineTime,
        track_id: Option<TrackId>,
        mut sample: impl FnMut(&'a Clip) -> Result<Option<T>>,
    ) -> Result<Option<T>> {
        let mut track_indices = self.active_tracks.query(time).values;
        track_indices.sort_unstable();
        for index in track_indices.into_iter().rev() {
            let prepared = &self.tracks[index];
            if !prepared.track.is_visible
                || prepared.track.is_muted
                || track_id.is_some_and(|id| prepared.track.id != id)
            {
                continue;
            }
            // Use Clip placement intervals directly. A dissolve uses both endpoint
            // pictures but editorial metadata follows the half-open cut.
            let mut clips = prepared.clip_intervals.query(time).values;
            clips.sort_unstable();
            for clip in clips.into_iter().rev() {
                if let Some(value) = sample(&prepared.track.clips[clip])? {
                    return Ok(Some(value));
                }
            }
        }
        Ok(None)
    }
}

impl RenderPlanSource for PreparedVisualSchedule {
    fn source_resolution(&self) -> mondrian_core::Resolution {
        self.resolution
    }

    fn title_clip_info_at<'a>(
        &'a self,
        time: TimelineTime,
        info: mondrian_core::TitleClipInfo,
        title_assets: Option<&'a mondrian_core::TitleAssetMetadata>,
    ) -> Result<Option<&'a str>> {
        self.first_title_source_at(time, info.track_id, |clip| {
            Ok(clip.clip_info_label(info.field, title_assets))
        })
    }

    fn metadata_source_timecode_at(
        &self,
        time: TimelineTime,
        track: Option<TrackId>,
    ) -> Result<Option<mondrian_core::TitleMediaTimecodeSample>> {
        self.first_title_source_at(time, track, |clip| {
            clip.sample_metadata_source_timecode(
                time,
                Rational::new(self.time_base.den, self.time_base.num),
            )
        })
    }

    fn metadata_sound_timecode_at(
        &self,
        time: TimelineTime,
        track_id: Option<TrackId>,
        title_assets: &TitleAssetMetadata,
    ) -> Result<Option<TitleSoundTimecodeSample>> {
        for track in self
            .sound_timecode_tracks
            .iter()
            .filter(|track| track_id.is_none_or(|id| track.id == id))
        {
            let mut clips = track.intervals.query(time).values;
            clips.sort_unstable();
            for index in clips.into_iter().rev() {
                let clip = &track.clips[index];
                if let Some(asset) = title_assets.get(&clip.asset)
                    && let Some(recording) =
                        clip.components.iter().find_map(|id| asset.sound_timecodes.get(id))
                {
                    return Ok(Some(TitleSoundTimecodeSample {
                        recording: *recording,
                        source: clip.source_map.sample(time.checked_sub(clip.position)?)?,
                    }));
                }
            }
        }
        Ok(None)
    }

    fn source_timeline_display(&self) -> mondrian_core::TimelineDisplaySettings {
        self.timeline_display
    }

    fn sample_title_media_timecode(
        &self,
        clip_id: ClipId,
        sequence_time: TimelineTime,
        retime: VisualSourceRetime,
    ) -> Result<Option<mondrian_core::TitleMediaTimecodeSample>> {
        let location = self.clip_locations.get(&clip_id).ok_or_else(|| {
            crate::clip::title_media_source_error(clip_id, "Clip is not in this Sequence")
        })?;
        self.tracks[location.track_index].track.clips[location.clip_index]
            .sample_title_media_timecode(
                sequence_time,
                Rational::new(self.time_base.den, self.time_base.num),
                retime,
            )
    }

    fn flat_visual_items_at(&self, time: TimelineTime) -> Result<Vec<FlatVisualItem>> {
        self.flat_visual_items_at_with_diagnostics(time).map(|(items, _)| items)
    }

    fn source_sequence_id(&self) -> SequenceId {
        self.key.sequence_id
    }

    fn source_sequence_revision(&self) -> SequenceRevision {
        self.key.revision
    }

    fn source_time_base(&self) -> Rational {
        self.time_base
    }

    fn source_working_color_space(&self) -> WorkingColorSpace {
        self.working_color_space
    }

    fn auto_tone_map_media(&self) -> bool {
        self.auto_tone_map_media
    }
}

struct PreparedSoundTimecodeClip {
    position: TimelineTime,
    asset: AssetId,
    source_map: ClipSourceTimeMap,
    components: Box<[AudioSourceComponentId]>,
}

struct PreparedSoundTimecodeTrack {
    id: TrackId,
    clips: Vec<PreparedSoundTimecodeClip>,
    intervals: IntervalIndex<usize>,
}

impl PreparedSoundTimecodeTrack {
    fn compile(track: &Track) -> Result<Self> {
        let mut clips = Vec::new();
        let mut intervals = Vec::new();
        for clip in track.clips.iter().filter(|clip| !clip.is_disabled) {
            let Some(asset) = clip.content.media_asset_id() else {
                continue;
            };
            let components: Box<[_]> = clip.sound_timecode_components().collect();
            if components.is_empty() {
                continue;
            }
            intervals.push(IntervalEntry {
                start: clip.position,
                end: clip.end_position()?,
                value: clips.len(),
            });
            clips.push(PreparedSoundTimecodeClip {
                position: clip.position,
                asset,
                source_map: clip.source_time_map().clone(),
                components,
            });
        }
        Ok(Self {
            id: track.id,
            clips,
            intervals: IntervalIndex::new(intervals),
        })
    }
}

struct PreparedVisualTrack {
    track_index: usize,
    track: Track,
    clip_effects: Vec<Arc<[mondrian_core::effect_data::EffectNode]>>,
    clip_masks: Vec<Arc<[mondrian_core::mask_data::MaskComponent]>>,
    clip_intervals: IntervalIndex<usize>,
    transitions: Vec<PreparedVisualTransition>,
    transition_intervals: IntervalIndex<usize>,
}

impl PreparedVisualTrack {
    fn compile(sequence_id: SequenceId, track_index: usize, track: &Track) -> Result<Self> {
        let mut intervals = Vec::with_capacity(track.clips.len());
        for (clip_index, clip) in track.clips.iter().enumerate() {
            clip.validate_time_state().map_err(|error| {
                schedule_error(
                    sequence_id,
                    format!("Clip {} has invalid time state: {error}", clip.id),
                )
            })?;
            let end = clip.end_position()?;
            if end <= clip.position {
                return Err(schedule_error(
                    sequence_id,
                    format!(
                        "Clip {} has an empty or reversed placement interval",
                        clip.id
                    ),
                ));
            }
            if !clip.is_disabled {
                intervals.push(IntervalEntry { start: clip.position, end, value: clip_index });
            }
        }
        let mut track = track.clone();
        let mut clip_effects = Vec::with_capacity(track.clips.len());
        let mut clip_masks = Vec::with_capacity(track.clips.len());
        for clip in &mut track.clips {
            clip_effects.push(Arc::from(std::mem::take(&mut clip.effects).into_vec()));
            clip_masks.push(Arc::from(std::mem::take(&mut clip.masks).into_vec()));
        }
        Ok(Self {
            track_index,
            track,
            clip_effects,
            clip_masks,
            clip_intervals: IntervalIndex::new(intervals),
            transitions: Vec::new(),
            transition_intervals: IntervalIndex::default(),
        })
    }

    fn add_transition(
        &mut self,
        transition: &VideoTransition,
        left_index: usize,
        right_index: usize,
    ) -> Result<()> {
        if !transition.is_enabled {
            return Ok(());
        }
        let end = transition.sequence_range.end()?;
        let index = self.transitions.len();
        self.transitions.push(PreparedVisualTransition {
            transition_id: transition.id,
            sequence_range: transition.sequence_range,
            definition: flat_video_transition_definition_snapshot(transition),
            left_index,
            right_index,
        });
        self.transition_intervals.pending.push(IntervalEntry {
            start: transition.sequence_range.start,
            end,
            value: index,
        });
        Ok(())
    }

    fn finish_transitions(&mut self) {
        self.transition_intervals.rebuild();
    }

    fn merged_activity_intervals(&self) -> Result<Vec<(TimelineTime, TimelineTime)>> {
        if !self.track.is_visible || self.track.is_muted {
            return Ok(Vec::new());
        }
        let mut intervals =
            Vec::with_capacity(self.track.clips.len().saturating_add(self.transitions.len()));
        for clip in self.track.clips.iter().filter(|clip| !clip.is_disabled) {
            intervals.push((clip.position, clip.end_position()?));
        }
        for transition in &self.transitions {
            intervals.push((
                transition.sequence_range.start,
                transition.sequence_range.end()?,
            ));
        }
        intervals.sort_unstable_by_key(|(start, end)| (*start, *end));

        let mut merged = Vec::with_capacity(intervals.len());
        for (next_start, next_end) in intervals {
            if let Some((_, current_end)) = merged.last_mut()
                && next_start <= *current_end
            {
                *current_end = (*current_end).max(next_end);
                continue;
            }
            merged.push((next_start, next_end));
        }
        Ok(merged)
    }

    fn push_range_clip(
        &self,
        key: PreparedVisualScheduleKey,
        clip_index: usize,
        endpoint: TimelineClipEndpointContext,
        requested_first: TimelineTime,
        requested_last: TimelineTime,
        result: &mut Vec<PreparedVisualScheduleRangeClip>,
    ) -> Result<()> {
        let clip = &self.track.clips[clip_index];
        result.push(PreparedVisualScheduleRangeClip {
            placement: TimelineClipExecutionRef {
                sequence_id: key.sequence_id,
                sequence_revision: key.revision,
                clip_id: clip.id,
                clip_time: clip.timeline_to_clip_time(requested_first)?,
                endpoint,
            },
            content: clip.content.clone(),
            first_clip_time: clip.timeline_to_clip_time(requested_first)?,
            last_clip_time: clip.timeline_to_clip_time(requested_last)?,
            first_sequence_time: requested_first,
            last_sequence_time: requested_last,
        });
        Ok(())
    }
}

struct PreparedVisualTransition {
    transition_id: VideoTransitionId,
    sequence_range: TimelineTimeRange,
    definition: Arc<FlatVideoTransitionDefinitionSnapshot>,
    left_index: usize,
    right_index: usize,
}

fn validate_endpoint_context(
    sequence_id: SequenceId,
    track: &PreparedVisualTrack,
    clip_index: usize,
    endpoint: TimelineClipEndpointContext,
) -> Result<()> {
    let valid = match endpoint {
        TimelineClipEndpointContext::Ordinary => true,
        TimelineClipEndpointContext::TransitionLeft { transition_id } => {
            track.transitions.iter().any(|transition| {
                transition.transition_id == transition_id && transition.left_index == clip_index
            })
        }
        TimelineClipEndpointContext::TransitionRight { transition_id } => {
            track.transitions.iter().any(|transition| {
                transition.transition_id == transition_id && transition.right_index == clip_index
            })
        }
    };
    if valid {
        Ok(())
    } else {
        Err(schedule_error(
            sequence_id,
            "Clip execution reference does not match its Transition endpoint",
        ))
    }
}

fn locate_transition_endpoints(
    tracks: &[Track],
    transition: &VideoTransition,
) -> Option<(usize, usize, usize)> {
    tracks.iter().enumerate().find_map(|(track_index, track)| {
        let left_index = track.clips.iter().position(|clip| clip.id == transition.left)?;
        let right_index = track.clips.iter().position(|clip| clip.id == transition.right)?;
        Some((track_index, left_index, right_index))
    })
}

fn schedule_error(sequence_id: SequenceId, reason: impl Into<String>) -> MondrianError {
    MondrianError::WorkflowStepFailed {
        step_id: "prepare_visual_schedule".to_owned(),
        reason: format!("Sequence {sequence_id}: {}", reason.into()),
    }
}

#[derive(Clone, Copy)]
struct IntervalEntry<T> {
    start: TimelineTime,
    end: TimelineTime,
    value: T,
}

struct IntervalIndex<T> {
    root: Option<Box<IntervalNode<T>>>,
    len: usize,
    pending: Vec<IntervalEntry<T>>,
}

impl<T> Default for IntervalIndex<T> {
    fn default() -> Self {
        Self { root: None, len: 0, pending: Vec::new() }
    }
}

impl<T: Copy> IntervalIndex<T> {
    fn new(entries: Vec<IntervalEntry<T>>) -> Self {
        let len = entries.len();
        Self {
            root: IntervalNode::build(entries),
            len,
            pending: Vec::new(),
        }
    }

    fn len(&self) -> usize {
        self.len
    }

    fn rebuild(&mut self) {
        let entries = std::mem::take(&mut self.pending);
        self.len = entries.len();
        self.root = IntervalNode::build(entries);
    }

    fn query(&self, time: TimelineTime) -> IntervalQuery<T> {
        let mut values = Vec::new();
        let mut diagnostics = IntervalQueryDiagnostics::default();
        if let Some(root) = &self.root {
            root.query(time, &mut values, &mut diagnostics);
        }
        IntervalQuery { values, diagnostics }
    }

    fn query_range(&self, first: TimelineTime, last: TimelineTime) -> IntervalQuery<T> {
        let mut values = Vec::new();
        let mut diagnostics = IntervalQueryDiagnostics::default();
        if let Some(root) = &self.root {
            root.query_range(first, last, &mut values, &mut diagnostics);
        }
        IntervalQuery { values, diagnostics }
    }
}

struct IntervalNode<T> {
    center: TimelineTime,
    crossing_by_start: Vec<IntervalEntry<T>>,
    crossing_by_end: Vec<IntervalEntry<T>>,
    left: Option<Box<IntervalNode<T>>>,
    right: Option<Box<IntervalNode<T>>>,
}

impl<T: Copy> IntervalNode<T> {
    fn build(entries: Vec<IntervalEntry<T>>) -> Option<Box<Self>> {
        if entries.is_empty() {
            return None;
        }
        let mut starts = entries.iter().map(|entry| entry.start).collect::<Vec<_>>();
        starts.sort_unstable();
        let center = starts[starts.len() / 2];
        let mut left = Vec::new();
        let mut right = Vec::new();
        let mut crossing = Vec::new();
        for entry in entries {
            if entry.end <= center {
                left.push(entry);
            } else if entry.start > center {
                right.push(entry);
            } else {
                crossing.push(entry);
            }
        }
        debug_assert!(
            !crossing.is_empty(),
            "median-start interval partition must retain at least one crossing"
        );
        crossing.sort_unstable_by_key(|entry| (entry.start, entry.end));
        let mut crossing_by_end = crossing.clone();
        crossing_by_end.sort_unstable_by(|left, right| {
            right.end.cmp(&left.end).then_with(|| left.start.cmp(&right.start))
        });
        Some(Box::new(Self {
            center,
            crossing_by_start: crossing,
            crossing_by_end,
            left: Self::build(left),
            right: Self::build(right),
        }))
    }

    fn query(
        &self,
        time: TimelineTime,
        values: &mut Vec<T>,
        diagnostics: &mut IntervalQueryDiagnostics,
    ) {
        diagnostics.visited_nodes = diagnostics.visited_nodes.saturating_add(1);
        if time < self.center {
            for entry in &self.crossing_by_start {
                diagnostics.inspected_entries = diagnostics.inspected_entries.saturating_add(1);
                if entry.start > time {
                    break;
                }
                values.push(entry.value);
            }
            if let Some(left) = &self.left {
                left.query(time, values, diagnostics);
            }
        } else {
            for entry in &self.crossing_by_end {
                diagnostics.inspected_entries = diagnostics.inspected_entries.saturating_add(1);
                if entry.end <= time {
                    break;
                }
                values.push(entry.value);
            }
            if let Some(right) = &self.right {
                right.query(time, values, diagnostics);
            }
        }
    }

    fn query_range(
        &self,
        first: TimelineTime,
        last: TimelineTime,
        values: &mut Vec<T>,
        diagnostics: &mut IntervalQueryDiagnostics,
    ) {
        diagnostics.visited_nodes = diagnostics.visited_nodes.saturating_add(1);
        for entry in &self.crossing_by_start {
            diagnostics.inspected_entries = diagnostics.inspected_entries.saturating_add(1);
            if entry.start > last {
                break;
            }
            if entry.end > first {
                values.push(entry.value);
            }
        }
        if first < self.center
            && let Some(left) = &self.left
        {
            left.query_range(first, last, values, diagnostics);
        }
        if last > self.center
            && let Some(right) = &self.right
        {
            right.query_range(first, last, values, diagnostics);
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct IntervalQueryDiagnostics {
    visited_nodes: usize,
    inspected_entries: usize,
}

struct IntervalQuery<T> {
    values: Vec<T>,
    diagnostics: IntervalQueryDiagnostics,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{clip::Transform2D, Clip, Track};
    use glam::Vec2;
    use mondrian_core::automation::{
        AnimatedProperty, Keyframe, PropertyDescriptor, PropertyValue,
    };
    use mondrian_core::effect_data::{EffectNode, EffectType};
    use mondrian_core::mask_data::{MaskComponent, MaskEvaluation, MaskShape, MASK_PROP_OPACITY};
    use mondrian_core::timeline_data::{
        FlatActiveClip, FlatVideoTransitionDefinition, FlatVisualItem,
    };
    use mondrian_core::{
        AnimationTrackId, AssetId, BlendMode, ClipId, Color, EffectId, KeyframeId, MaskId,
        ParameterId, SequenceId, TimeScale, TimelineTimeRange, TrackId, VideoTransitionId,
    };
    use serde_json::{json, Value};
    use std::collections::BTreeSet;
    use uuid::Uuid;

    fn tt(frame: i64) -> TimelineTime {
        TimelineTime::new(frame, 25).expect("valid test time")
    }

    #[test]
    fn clip_effect_window_includes_both_endpoint_uses_in_author_time() {
        let rate = Rational::new(16, 1);
        let at = |frame| TimelineTime::new(frame, rate.num).unwrap();
        let mut sequence = Sequence::new("Effect output windows");
        sequence.settings.frame_rate = rate;
        sequence.video_tracks.clear();
        let mut track = Track::new_video("Cuts");
        for (start, author_start) in [(20, 3), (28, 7), (36, 11)] {
            let mut clip =
                Clip::new_solid_color(AssetId::new(), Color::WHITE, at(start), at(8)).unwrap();
            clip.clip_time_in = at(author_start);
            track.add_clip(clip).unwrap();
        }
        let ids = [track.clips[0].id, track.clips[1].id, track.clips[2].id];
        // Source retime must not leak into the independent visual author clock.
        track.clips[1]
            .set_constant_source_time_map(at(100), TimeScale::new(-3, 2).unwrap())
            .unwrap();
        sequence.video_tracks.push(track);
        sequence.video_transitions.push(VideoTransition::cross_dissolve(
            ids[0],
            ids[1],
            TimelineTimeRange::new(at(26), at(4)).unwrap(),
        ));
        sequence.video_transitions.push(VideoTransition::cross_dissolve(
            ids[1],
            ids[2],
            TimelineTimeRange::new(at(34), at(4)).unwrap(),
        ));
        let frozen = PreparedVisualSchedule::compile(&sequence).unwrap();
        for (id, first, duration) in [(ids[0], 3, 10), (ids[1], 5, 12), (ids[2], 9, 10)] {
            assert_eq!(
                frozen.clip_effect_evaluation_range(id).unwrap(),
                TimelineTimeRange::new(at(first), at(duration)).unwrap()
            );
        }
        assert!(frozen.clip_effect_evaluation_range(ClipId::new()).is_err());
        // The envelope is metadata, not a second membership or source map.
        let items = frozen.flat_visual_items_at(at(19)).unwrap();
        assert!(items.is_empty());
        sequence.video_transitions[1].is_enabled = false;
        let changed = PreparedVisualSchedule::compile(&sequence).unwrap();
        assert_eq!(
            changed.clip_effect_evaluation_range(ids[1]).unwrap(),
            TimelineTimeRange::new(at(5), at(10)).unwrap()
        );
        assert_eq!(
            frozen.clip_effect_evaluation_range(ids[1]).unwrap(),
            TimelineTimeRange::new(at(5), at(12)).unwrap(),
            "original schedule must retain its frozen window"
        );
    }

    #[derive(Debug, PartialEq, Eq)]
    enum VisualSignature {
        Clip {
            clip_id: mondrian_core::ClipId,
            clip_time: TimelineTime,
            source_sample: mondrian_core::SourceSampleTarget,
            opacity: u32,
            track_index: usize,
        },
        Transition {
            transition_id: mondrian_core::VideoTransitionId,
            left: mondrian_core::ClipId,
            right: mondrian_core::ClipId,
            elapsed: TimelineTime,
            duration: TimelineTime,
        },
    }

    fn signatures(items: Vec<FlatVisualItem>) -> Vec<VisualSignature> {
        items
            .into_iter()
            .map(|item| match item {
                FlatVisualItem::Clip(clip) => VisualSignature::Clip {
                    clip_id: clip.clip_id,
                    clip_time: clip.clip_time,
                    source_sample: clip.source_sample,
                    opacity: clip.opacity.to_bits(),
                    track_index: clip.track_index,
                },
                FlatVisualItem::Transition(transition) => VisualSignature::Transition {
                    transition_id: transition.transition_id,
                    left: transition.inputs.clip_ids()[0],
                    right: transition.inputs.clip_ids()[1],
                    elapsed: transition.progress.elapsed,
                    duration: transition.progress.duration,
                },
            })
            .collect()
    }

    #[derive(Debug, PartialEq, Eq)]
    struct CanonicalVisualFingerprint(Value);

    fn flat_clip_fingerprint(clip: &FlatActiveClip) -> Value {
        json!({
            "clip_id": clip.clip_id,
            "content": &clip.content,
            "is_disabled": clip.is_disabled,
            "effects": clip.effects.as_ref(),
            "masks": clip.masks.as_ref(),
            "clip_time": clip.clip_time,
            "source_sample": clip.source_sample,
            "transform_matrix_bits": clip.transform_matrix.map(f32::to_bits),
            "opacity_bits": clip.opacity.to_bits(),
            "blend_mode": clip.blend_mode,
            "track_index": clip.track_index,
        })
    }

    fn canonical_visual_fingerprint(items: &[FlatVisualItem]) -> CanonicalVisualFingerprint {
        let items = items
            .iter()
            .map(|item| match item {
                FlatVisualItem::Clip(clip) => json!({
                    "kind": "clip",
                    "clip": flat_clip_fingerprint(clip),
                }),
                FlatVisualItem::Transition(transition) => {
                    let definition = match &transition.definition.definition {
                        FlatVideoTransitionDefinition::CrossDissolve => json!({
                            "kind": "cross_dissolve",
                        }),
                        FlatVideoTransitionDefinition::External { definition_id } => json!({
                            "kind": "external",
                            "definition_id": definition_id,
                        }),
                    };
                    let (state, left, right) = match &transition.inputs {
                        mondrian_core::timeline_data::FlatVideoTransitionInputs::Evaluated {
                            left,
                            right,
                        } => (
                            "evaluated",
                            flat_clip_fingerprint(left),
                            flat_clip_fingerprint(right),
                        ),
                        mondrian_core::timeline_data::FlatVideoTransitionInputs::Deferred {
                            left,
                            right,
                        } => ("deferred", json!(left), json!(right)),
                    };
                    json!({
                        "kind": "transition",
                        "transition_id": transition.transition_id,
                        "input_state": state,
                        "definition": definition,
                        "properties": &transition.definition.properties,
                        "params": &transition.definition.params,
                        "left": left,
                        "right": right,
                        "progress": {
                            "elapsed": transition.progress.elapsed,
                            "duration": transition.progress.duration,
                        },
                    })
                }
            })
            .collect::<Vec<_>>();
        CanonicalVisualFingerprint(json!({
            "schema": "mondrian.test.flat-visual-fingerprint.v1",
            "items": items,
        }))
    }

    fn fixed_keyframe(id: u128, frame: i64, value: PropertyValue) -> Keyframe<PropertyValue> {
        let mut keyframe = Keyframe::linear(tt(frame), value);
        keyframe.id = KeyframeId(Uuid::from_u128(id));
        keyframe
    }

    fn solid_clip(id: u128, asset: u128, color: u32, start: i64, duration: i64) -> Clip {
        let mut clip = Clip::new_solid_color(
            AssetId(Uuid::from_u128(asset)),
            Color::from_hex(color),
            tt(start),
            tt(duration),
        )
        .expect("valid deterministic solid Clip");
        clip.id = ClipId(Uuid::from_u128(id));
        clip
    }

    #[test]
    fn auxiliary_clip_uses_frozen_compositor_order_and_half_open_placement() {
        use mondrian_core::{SourceSampleTarget, VisualSourceBoundary};

        let mut sequence = Sequence::new("auxiliary ordering");
        sequence.settings.frame_rate = Rational::FPS_25;
        let source = solid_clip(901, 910, 0x11_22_33, 2, 8);
        let consumer = solid_clip(902, 911, 0x55_66_77, 0, 20);
        let source_id = source.id;
        let consumer_id = consumer.id;
        sequence.video_tracks.clear();
        let mut earlier = Track::new_video("V1 source");
        earlier.add_clip(source).unwrap();
        let mut later = Track::new_video("V2 consumer");
        later.add_clip(consumer).unwrap();
        sequence.video_tracks.push(earlier);
        sequence.video_tracks.push(later);

        let owner = TimelineClipExecutionRef {
            sequence_id: sequence.id,
            sequence_revision: sequence.revision,
            clip_id: consumer_id,
            clip_time: tt(5),
            endpoint: TimelineClipEndpointContext::Ordinary,
        };
        let original = PreparedVisualSchedule::compile(&sequence).unwrap();
        let admitted = original.admit_auxiliary_clip(owner, source_id).unwrap();
        assert_eq!(admitted.placement().clip_id, source_id);
        assert_eq!(
            admitted.available(),
            TimelineTimeRange::new(tt(2), tt(8)).unwrap()
        );
        assert_eq!(
            VisualSourceRetime::default()
                .sample(tt(10), admitted.available())
                .unwrap()
                .source_sample,
            Some(SourceSampleTarget::strict_predecessor(tt(10))),
        );
        let interior = original
            .evaluate_auxiliary_clip(
                owner,
                source_id,
                VisualSourceRetime {
                    time_offset: tt(1),
                    mode: VisualSourceBoundary::Clamp,
                },
            )
            .unwrap();
        assert_eq!(interior.time.requested_time, tt(6));
        assert_eq!(interior.placement.clip_time, tt(4));
        assert_eq!(
            interior.source.unwrap().source_sample,
            SourceSampleTarget::covering(tt(4))
        );

        // Historical solvers sample a second clock. Never replace the owner
        // placement or round its exact instant before applying source retime.
        let at = tt(3).checked_add(TimelineTime::new(1, 120).unwrap()).unwrap();
        let historical = original
            .evaluate_auxiliary_clip_at(
                owner,
                source_id,
                VisualSourceRetime {
                    time_offset: tt(1),
                    mode: VisualSourceBoundary::Clamp,
                },
                at,
            )
            .unwrap();
        assert_eq!(
            historical.time.requested_time,
            at.checked_add(tt(1)).unwrap()
        );
        assert_eq!(historical.placement.clip_id, source_id);
        assert_eq!(owner.clip_time, tt(5));
        let before = original
            .evaluate_auxiliary_clip_at(
                owner,
                source_id,
                VisualSourceRetime {
                    time_offset: TimelineTime::ZERO,
                    mode: VisualSourceBoundary::Transparent,
                },
                TimelineTime::ZERO,
            )
            .unwrap();
        assert!(before.source.is_none());

        let edge = VisualSourceRetime {
            time_offset: tt(5),
            mode: VisualSourceBoundary::Clamp,
        };
        let clamped = original.evaluate_auxiliary_clip(owner, source_id, edge).unwrap();
        assert!(clamped.time.out_of_range);
        assert_eq!(clamped.placement.clip_time, tt(7));
        let transparent = original
            .evaluate_auxiliary_clip(
                owner,
                source_id,
                VisualSourceRetime { mode: VisualSourceBoundary::Transparent, ..edge },
            )
            .unwrap();
        assert!(transparent.time.out_of_range);
        assert!(transparent.source.is_none());
        assert!(matches!(
            original.admit_auxiliary_clip(owner, consumer_id),
            Err(AuxiliaryClipAdmissionError::NotEarlier { .. })
        ));
        sequence.video_tracks.swap(0, 1);
        sequence.revision = sequence.revision.checked_next().unwrap();
        let moved = PreparedVisualSchedule::compile(&sequence).unwrap();
        assert!(matches!(
            moved.evaluate_auxiliary_clip_at(owner, source_id, VisualSourceRetime::default(), at),
            Err(AuxiliaryClipAdmissionError::InvalidConsumer(_))
        ));
        assert!(matches!(
            moved.admit_auxiliary_clip(owner, source_id),
            Err(AuxiliaryClipAdmissionError::InvalidConsumer(_))
        ));
        let moved_owner =
            TimelineClipExecutionRef { sequence_revision: sequence.revision, ..owner };
        assert!(matches!(
            moved.admit_auxiliary_clip(moved_owner, source_id),
            Err(AuxiliaryClipAdmissionError::NotEarlier { .. })
        ));
        assert_eq!(
            original.admit_auxiliary_clip(owner, source_id).unwrap(),
            admitted
        );
    }

    fn rich_visual_sequence() -> Sequence {
        let mut sequence = Sequence::new("prepared visual differential reference");
        sequence.id = SequenceId(Uuid::from_u128(1));
        sequence.video_tracks.clear();

        let mut main = Track::new_video("V1 main");
        main.id = TrackId(Uuid::from_u128(10));
        main.blend_mode = BlendMode::Multiply;
        for keyframe in [
            fixed_keyframe(4_000, 0, PropertyValue::Float(1.0)),
            fixed_keyframe(4_001, 20, PropertyValue::Float(0.45)),
            fixed_keyframe(4_002, 48, PropertyValue::Float(0.8)),
        ] {
            main.opacity.set_exact_keyframe(keyframe).expect("track opacity keyframe");
        }

        let mut left = solid_clip(100, 1_000, 0x18_36_5f, 0, 12);
        left.set_source_origin(tt(100)).expect("left source origin");
        left.transform.set_position(Vec2::new(320.0, 180.0));
        left.transform.set_scale(Vec2::new(0.75, 1.25));
        left.transform.set_anchor_point(Vec2::new(32.0, 16.0));
        for keyframe in [
            fixed_keyframe(4_100, 0, PropertyValue::Float(-12.0)),
            fixed_keyframe(4_101, 12, PropertyValue::Float(33.0)),
        ] {
            left.transform
                .apply_property_mutation(mondrian_core::automation::PropertyMutation::SetKeyframe {
                    path: Transform2D::ROTATION_PATH.to_owned(),
                    keyframe,
                })
                .expect("rotation keyframe");
        }
        for keyframe in [
            fixed_keyframe(4_102, 0, PropertyValue::Float(0.2)),
            fixed_keyframe(4_103, 12, PropertyValue::Float(0.9)),
        ] {
            left.transform
                .apply_property_mutation(mondrian_core::automation::PropertyMutation::SetKeyframe {
                    path: Transform2D::OPACITY_PATH.to_owned(),
                    keyframe,
                })
                .expect("Clip opacity keyframe");
        }
        left.blend_mode = Some(BlendMode::Screen);

        let mut blur = EffectNode::new(EffectType::GaussianBlur);
        blur.id = EffectId(Uuid::from_u128(2_000));
        blur.params = json!({"quality": "high", "edge_mode": "mirror"});
        let mut radius = AnimatedProperty::from_descriptor(
            PropertyDescriptor::new("radius", "Radius", PropertyValue::Float(2.0))
                .with_parameter_id(ParameterId::new_static(
                    "mondrian.effect.gaussian_blur.radius",
                )),
        );
        radius.track_id = AnimationTrackId(Uuid::from_u128(2_100));
        radius
            .set_exact_keyframe(fixed_keyframe(4_200, 0, PropertyValue::Float(2.0)))
            .expect("blur start keyframe");
        radius
            .set_exact_keyframe(fixed_keyframe(4_201, 9, PropertyValue::Float(18.0)))
            .expect("blur end keyframe");
        blur.properties.upsert(radius);
        left.add_effect_node(blur);

        let mut disabled_effect = EffectNode::new(EffectType::Sharpen);
        disabled_effect.id = EffectId(Uuid::from_u128(2_001));
        disabled_effect.params = json!({"amount": 0.375, "threshold": 0.125});
        disabled_effect.is_enabled = false;
        left.add_effect_node(disabled_effect);

        let mut mask = MaskComponent::new(
            "Animated isolation".to_owned(),
            MaskEvaluation {
                shape: MaskShape::Rectangle {
                    x: 0.1,
                    y: 0.2,
                    width: 0.6,
                    height: 0.5,
                    corner_radius: 0.05,
                },
                feather: 12.0,
                opacity: 0.8,
                expansion: 3.0,
                invert: false,
                mask_op: mondrian_core::mask_data::MaskOp::Intersect,
            },
        );
        mask.id = MaskId(Uuid::from_u128(3_000));
        let stable_mask_properties = mask
            .properties
            .iter()
            .enumerate()
            .map(|(index, (_, property))| {
                let mut property = property.clone();
                property.track_id = AnimationTrackId(Uuid::from_u128(3_100 + index as u128));
                property
            })
            .collect::<Vec<_>>();
        for property in stable_mask_properties {
            mask.properties.upsert(property);
        }
        mask.properties
            .set_keyframe(
                MASK_PROP_OPACITY,
                fixed_keyframe(4_300, 0, PropertyValue::Float(0.8)),
            )
            .expect("mask start opacity");
        mask.properties
            .set_keyframe(
                MASK_PROP_OPACITY,
                fixed_keyframe(4_301, 8, PropertyValue::Float(0.35)),
            )
            .expect("mask end opacity");
        mask.shape_animation_enabled = true;
        mask.shape_keyframes.push(mondrian_core::mask_data::MaskShapeKeyframe::new(
            tt(8),
            MaskShape::Ellipse {
                center: Vec2::new(0.55, 0.45),
                radii: Vec2::new(0.25, 0.3),
            },
            mondrian_core::mask_data::MaskShapeInterpolation::Linear,
        ));
        mask.shape_keyframes[0].interpolation =
            mondrian_core::mask_data::MaskShapeInterpolation::Linear;
        left.masks.push(mask);
        let left_id = left.id;

        let mut right = solid_clip(101, 1_001, 0xc0_3a_54, 12, 12);
        right
            .set_constant_source_time_map(
                tt(200),
                TimeScale::new(2, 1).expect("valid double-speed map"),
            )
            .expect("right source map");
        right.transform.set_position(Vec2::new(640.0, 360.0));
        let right_id = right.id;

        let mut overlap_left = solid_clip(102, 1_002, 0x2a_9d_8f, 30, 12);
        overlap_left
            .set_constant_source_time_map(
                tt(400),
                TimeScale::new(-1, 1).expect("valid reverse source map"),
            )
            .expect("reverse source map");
        overlap_left.blend_mode = Some(BlendMode::Overlay);
        let overlap_right = solid_clip(103, 1_003, 0xe9_c4_6a, 36, 12);

        let mut disabled = solid_clip(104, 1_004, 0xff_00_ff, 50, 8);
        disabled.is_disabled = true;
        disabled.add_effect_node(EffectNode::new(EffectType::ChromaticAberration));
        let tail = solid_clip(105, 1_005, 0x78_56_a7, 60, 4);

        for clip in [left, right, overlap_left, overlap_right, disabled, tail] {
            main.add_clip(clip).expect("add main-track Clip");
        }

        let mut overlay = Track::new_video("V2 overlaps");
        overlay.id = TrackId(Uuid::from_u128(11));
        overlay.blend_mode = BlendMode::SoftLight;
        overlay
            .opacity
            .set_static_value(PropertyValue::Float(0.65))
            .expect("overlay opacity");
        for clip in [
            solid_clip(200, 1_100, 0x26_48_53, 4, 14),
            solid_clip(201, 1_101, 0xe7_6f_51, 8, 6),
            solid_clip(202, 1_102, 0x2a_9d_8f, 25, 4),
        ] {
            overlay.add_clip(clip).expect("add overlapping overlay Clip");
        }

        let mut sparse = Track::new_video("V3 sparse index load");
        sparse.id = TrackId(Uuid::from_u128(12));
        for index in 0..256_u128 {
            sparse
                .add_clip(solid_clip(
                    10_000 + index,
                    20_000 + index,
                    0x11_22_33,
                    100 + i64::try_from(index).expect("small index") * 10,
                    1,
                ))
                .expect("add sparse Clip");
        }

        let mut muted = Track::new_video("V4 muted");
        muted.id = TrackId(Uuid::from_u128(13));
        muted.is_muted = true;
        muted
            .add_clip(solid_clip(300, 1_200, 0xff_ff_ff, -10, 3_010))
            .expect("add muted Clip");

        sequence.video_tracks.extend([main, overlay, sparse, muted]);
        let mut transition = VideoTransition::cross_dissolve(
            left_id,
            right_id,
            TimelineTimeRange::new(tt(10), tt(4)).expect("legal Transition range"),
        );
        transition.id = VideoTransitionId(Uuid::from_u128(5_000));
        transition.params = json!({"curve": "scene_linear", "mix_bias": 0.125});
        sequence.video_transitions.push(transition);
        sequence
    }

    fn insert_boundary_neighborhood(samples: &mut BTreeSet<TimelineTime>, boundary: TimelineTime) {
        samples.insert(boundary.checked_sub(tt(1)).expect("bounded test time"));
        samples.insert(boundary);
        samples.insert(boundary.checked_add(tt(1)).expect("bounded test time"));
    }

    fn visual_boundary_samples(sequence: &Sequence) -> Vec<TimelineTime> {
        let mut boundaries = BTreeSet::new();
        for track in &sequence.video_tracks {
            boundaries.extend(track.opacity.keyframe_times());
            for clip in &track.clips {
                boundaries.insert(clip.position);
                boundaries.insert(clip.end_position().expect("valid Clip end"));
                for (_, property) in clip.transform.to_property_bag().iter() {
                    for clip_time in property.keyframe_times() {
                        boundaries.insert(
                            clip.clip_to_timeline_time(clip_time)
                                .expect("valid transform Sequence time"),
                        );
                    }
                }
                for effect in &clip.effects {
                    for (_, property) in effect.properties.iter() {
                        for clip_time in property.keyframe_times() {
                            boundaries.insert(
                                clip.clip_to_timeline_time(clip_time)
                                    .expect("valid effect Sequence time"),
                            );
                        }
                    }
                }
                for mask in &clip.masks {
                    for shape_key in &mask.shape_keyframes {
                        boundaries.insert(
                            clip.clip_to_timeline_time(shape_key.time)
                                .expect("valid mask shape Sequence time"),
                        );
                    }
                    for (_, property) in mask.properties.iter() {
                        for clip_time in property.keyframe_times() {
                            boundaries.insert(
                                clip.clip_to_timeline_time(clip_time)
                                    .expect("valid mask property Sequence time"),
                            );
                        }
                    }
                }
            }
        }
        for transition in &sequence.video_transitions {
            boundaries.insert(transition.sequence_range.start);
            boundaries.insert(transition.sequence_range.end().expect("valid Transition end"));
        }

        let mut samples = BTreeSet::new();
        for boundary in boundaries {
            insert_boundary_neighborhood(&mut samples, boundary);
        }
        samples.extend([tt(12), tt(24), tt(37), tt(54)]);
        samples.into_iter().collect()
    }

    fn transition_sequence() -> Sequence {
        let mut sequence = Sequence::new("prepared visual schedule parity");
        sequence.video_tracks.clear();
        let mut track = Track::new_video("V1");
        let left =
            Clip::new_solid_color(AssetId::new(), Color::BLACK, tt(0), tt(10)).expect("left Clip");
        let right = Clip::new_solid_color(AssetId::new(), Color::WHITE, tt(10), tt(10))
            .expect("right Clip");
        let left_id = left.id;
        let right_id = right.id;
        track.add_clip(left).expect("add left");
        track.add_clip(right).expect("add right");
        sequence.video_tracks.push(track);
        sequence.video_transitions.push(VideoTransition::cross_dissolve(
            left_id,
            right_id,
            TimelineTimeRange::new(tt(8), tt(4)).expect("transition range"),
        ));
        sequence
    }

    #[test]
    fn preparation_rejects_deserialized_source_terminal_overflow() {
        let clip =
            Clip::new(AssetId::new(), TimelineTime::ZERO, TimelineTime::ONE).expect("valid Clip");
        let clip_id = clip.id;
        let mut encoded = serde_json::to_value(clip).expect("serialize Clip");
        encoded["source_time_map"]["source_origin"]["numerator"] =
            serde_json::Value::from(i64::MAX);
        let invalid: Clip = serde_json::from_value(encoded).expect("deserialize invalid Clip");
        let mut track = Track::new_video("V1");
        track.add_clip(invalid).expect("place invalid Clip");
        let mut sequence = Sequence::new("invalid source terminal");
        sequence.video_tracks.clear();
        sequence.video_tracks.push(track);

        let error = match PreparedVisualSchedule::compile(&sequence) {
            Ok(_) => panic!("overflow must fail preparation"),
            Err(error) => error,
        };
        let message = error.to_string();
        assert!(message.contains(&clip_id.to_string()));
        assert!(message.contains("invalid time state"));
    }

    #[test]
    fn prepared_schedule_matches_sequence_semantics_across_transition_edges() {
        let sequence = transition_sequence();
        let schedule = PreparedVisualSchedule::compile(&sequence).expect("prepare schedule");
        for time in [
            tt(0),
            tt(7),
            tt(8),
            tt(9),
            tt(10),
            tt(11),
            tt(12),
            tt(19),
            tt(20),
        ] {
            let direct = RenderPlanSource::flat_visual_items_at(&sequence, time)
                .expect("direct Sequence evaluation");
            let prepared = RenderPlanSource::flat_visual_items_at(&schedule, time)
                .expect("prepared evaluation");
            assert_eq!(signatures(prepared), signatures(direct), "time={time:?}");
        }
    }

    #[test]
    fn repeated_transition_queries_share_prepared_definition_state() {
        let sequence = transition_sequence();
        let schedule = PreparedVisualSchedule::compile(&sequence).expect("prepare schedule");
        let first = schedule
            .flat_visual_items_at(tt(8))
            .expect("first Transition query")
            .into_iter()
            .find_map(|item| match item {
                FlatVisualItem::Transition(transition) => Some(transition.definition),
                FlatVisualItem::Clip(_) => None,
            })
            .expect("first Transition");
        let second = schedule
            .flat_visual_items_at(tt(9))
            .expect("second Transition query")
            .into_iter()
            .find_map(|item| match item {
                FlatVisualItem::Transition(transition) => Some(transition.definition),
                FlatVisualItem::Clip(_) => None,
            })
            .expect("second Transition");

        assert!(Arc::ptr_eq(&first, &second));
        let (id, author) = schedule.video_transition_definitions().next().unwrap();
        assert_eq!(id, sequence.video_transitions[0].id);
        assert!(Arc::ptr_eq(&first, author));
    }

    #[test]
    fn transition_definition_preparation_follows_original_visibility_and_enablement() {
        let mut sequence = transition_sequence();
        sequence.video_tracks[0].is_visible = false;
        assert_eq!(
            PreparedVisualSchedule::compile(&sequence)
                .unwrap()
                .video_transition_definitions()
                .count(),
            0
        );
        sequence.video_tracks[0].is_visible = true;
        sequence.video_tracks[0].is_muted = true;
        assert_eq!(
            PreparedVisualSchedule::compile(&sequence)
                .unwrap()
                .video_transition_definitions()
                .count(),
            0
        );
        sequence.video_tracks[0].is_muted = false;
        sequence.video_transitions[0].is_enabled = false;
        assert_eq!(
            PreparedVisualSchedule::compile(&sequence)
                .unwrap()
                .video_transition_definitions()
                .count(),
            0
        );
    }

    #[test]
    fn canonical_temporal_sampling_covers_forward_reverse_and_hold_maps() {
        for (scale, expected) in [
            (
                TimeScale::new(2, 1).expect("forward"),
                mondrian_core::SourceSampleTarget::covering(tt(104)),
            ),
            (
                TimeScale::new(-1, 1).expect("reverse"),
                mondrian_core::SourceSampleTarget::strict_predecessor(tt(98)),
            ),
            (
                TimeScale::new(0, 1).expect("hold"),
                mondrian_core::SourceSampleTarget::covering(tt(100)),
            ),
        ] {
            let mut sequence = Sequence::new("temporal retime sample");
            sequence.video_tracks.clear();
            let mut track = Track::new_video("V1");
            let mut clip = Clip::new(AssetId::new(), tt(10), tt(20)).expect("media Clip");
            clip.clip_time_in = tt(3);
            clip.set_constant_source_time_map(tt(100), scale).expect("source map");
            let clip_id = clip.id;
            track.add_clip(clip).expect("add Clip");
            sequence.video_tracks.push(track);
            let schedule = PreparedVisualSchedule::compile(&sequence).expect("schedule");
            let placement = TimelineClipExecutionRef {
                sequence_id: sequence.id,
                sequence_revision: sequence.revision,
                clip_id,
                clip_time: tt(3),
                endpoint: TimelineClipEndpointContext::Ordinary,
            };
            assert_eq!(
                schedule.sample_clip_source(placement, tt(5)).expect("historical source sample"),
                expected
            );
        }
    }

    #[test]
    fn transition_endpoint_sampling_is_bound_to_exact_side_and_identity() {
        let sequence = transition_sequence();
        let transition = &sequence.video_transitions[0];
        let schedule = PreparedVisualSchedule::compile(&sequence).expect("schedule");
        let left = TimelineClipExecutionRef {
            sequence_id: sequence.id,
            sequence_revision: sequence.revision,
            clip_id: transition.left,
            clip_time: tt(9),
            endpoint: TimelineClipEndpointContext::TransitionLeft { transition_id: transition.id },
        };
        assert!(schedule.sample_clip_source(left, tt(8)).is_ok());
        let wrong_side = TimelineClipExecutionRef {
            endpoint: TimelineClipEndpointContext::TransitionRight { transition_id: transition.id },
            ..left
        };
        assert!(schedule.sample_clip_source(wrong_side, tt(8)).is_err());
        let wrong_revision = TimelineClipExecutionRef {
            sequence_revision: sequence.revision.checked_next().expect("revision"),
            ..left
        };
        assert!(schedule.sample_clip_source(wrong_revision, tt(8)).is_err());
    }

    #[test]
    fn endpoint_snapshots_keep_sequence_clip_and_source_clocks_independent() {
        let t = |n| TimelineTime::new(n, 1).expect("exact author time");
        let mut sequence = Sequence::new("frozen endpoint clocks");
        sequence.video_tracks.clear();
        let mut track = Track::new_video("V1");
        track.blend_mode = BlendMode::Screen;
        for (time, value) in [(t(17), 0.25), (t(27), 0.75)] {
            track
                .opacity
                .set_exact_keyframe(Keyframe::linear(time, PropertyValue::Float(value)))
                .expect("Sequence opacity");
        }
        let mut left = Clip::new(AssetId::new(), t(17), t(10)).expect("left");
        left.clip_time_in = t(3);
        left.set_constant_source_time_map(t(100), TimeScale::new(3, 2).expect("forward"))
            .expect("left source map");
        for (time, opacity, position) in [
            (t(3), 0.25, Vec2::ZERO),
            (t(13), 0.75, Vec2::new(10.0, 20.0)),
        ] {
            for (path, value) in [
                (
                    crate::clip::Transform2D::OPACITY_PATH,
                    PropertyValue::Float(opacity),
                ),
                (
                    crate::clip::Transform2D::POSITION_PATH,
                    PropertyValue::Vec2(position),
                ),
            ] {
                left.transform
                    .apply_property_mutation(
                        mondrian_core::automation::PropertyMutation::SetKeyframe {
                            path: path.to_owned(),
                            keyframe: Keyframe::linear(time, value),
                        },
                    )
                    .expect("Clip animation");
            }
        }
        left.add_effect_node(EffectNode::new(EffectType::GaussianBlur));
        let mut right = Clip::new(AssetId::new(), t(27), t(10)).expect("right");
        right.clip_time_in = t(11);
        right
            .set_constant_source_time_map(t(300), TimeScale::new(-1, 2).expect("reverse"))
            .expect("right source map");
        let (left_id, right_id) = (left.id, right.id);
        track.add_clip(left).expect("place left");
        track.add_clip(right).expect("place right");
        sequence.video_tracks.push(track);
        sequence.video_transitions.push(VideoTransition::cross_dissolve(
            left_id,
            right_id,
            TimelineTimeRange::new(t(25), t(4)).expect("Transition"),
        ));
        let transition_id = sequence.video_transitions[0].id;
        let schedule = PreparedVisualSchedule::compile(&sequence).expect("schedule");
        let left_ref = TimelineClipExecutionRef {
            sequence_id: sequence.id,
            sequence_revision: sequence.revision,
            clip_id: left_id,
            clip_time: t(12),
            endpoint: TimelineClipEndpointContext::TransitionLeft { transition_id },
        };
        let right_ref = TimelineClipExecutionRef {
            clip_id: right_id,
            clip_time: t(10),
            endpoint: TimelineClipEndpointContext::TransitionRight { transition_id },
            ..left_ref
        };
        // Sequence22 precedes the consumer's interval and the right placement.
        let a = schedule.clip_at_sequence_time(left_ref, t(22)).expect("left snapshot");
        let b = schedule.clip_at_sequence_time(right_ref, t(22)).expect("right snapshot");
        assert_eq!(a.clip_time, t(8));
        assert_eq!(b.clip_time, t(6));
        assert_eq!(
            a.source_sample,
            mondrian_core::SourceSampleTarget::covering(TimelineTime::new(215, 2).expect("source"))
        );
        assert_eq!(
            b.source_sample,
            mondrian_core::SourceSampleTarget::strict_predecessor(
                TimelineTime::new(605, 2).expect("source")
            )
        );
        assert_eq!(a.opacity, 0.25);
        assert_eq!(a.blend_mode, BlendMode::Screen);
        assert_eq!(a.transform_matrix, [1.0, 0.0, 5.0, 0.0, 1.0, 10.0]);
        let late = schedule.clip_at_sequence_time(left_ref, t(32)).expect("hidden after edge");
        assert_eq!(late.clip_time, t(18));
        assert_eq!(
            late.source_sample,
            mondrian_core::SourceSampleTarget::covering(TimelineTime::new(245, 2).expect("source"))
        );
        assert!(Arc::ptr_eq(&a.effects, &late.effects));
        sequence.video_tracks[0].clips[0].transform.set_position(Vec2::splat(999.0));
        sequence.video_tracks[0].clips[0]
            .set_source_origin(t(900))
            .expect("live author edit");
        sequence.video_tracks[0].clips[0]
            .add_effect_node(EffectNode::new(EffectType::GaussianBlur));
        let retained = schedule.clip_at_sequence_time(left_ref, t(22)).expect("frozen snapshot");
        assert_eq!(flat_clip_fingerprint(&retained), flat_clip_fingerprint(&a));
        assert!(Arc::ptr_eq(&a.effects, &retained.effects));
    }

    #[test]
    fn incoming_prefix_stays_below_original_track_at_hidden_endpoint_times() {
        let t = |n| TimelineTime::new(n, 1).expect("explicit author seconds");
        let mut sequence = Sequence::new("incoming Track boundary");
        sequence.video_tracks.clear();
        for (label, color) in [
            ("lower", Color::BLACK),
            ("consumer", Color::WHITE),
            ("upper", Color::WHITE),
        ] {
            let mut track = Track::new_video(label);
            for start in if label == "consumer" {
                vec![0, 10, 20]
            } else {
                vec![0]
            } {
                track
                    .add_clip(
                        Clip::new_solid_color(
                            AssetId::new(),
                            color,
                            t(start),
                            t(if label == "consumer" { 10 } else { 60 }),
                        )
                        .unwrap(),
                    )
                    .unwrap();
            }
            sequence.video_tracks.push(track);
        }
        let clips = &sequence.video_tracks[1].clips;
        let ids = [clips[0].id, clips[1].id, clips[2].id];
        for (left, right, start) in [(ids[0], ids[1], 8), (ids[1], ids[2], 18)] {
            sequence.video_transitions.push(VideoTransition::cross_dissolve(
                left,
                right,
                TimelineTimeRange::new(t(start), t(4)).unwrap(),
            ));
        }
        let reference = TimelineClipExecutionRef {
            sequence_id: sequence.id,
            sequence_revision: sequence.revision,
            clip_id: ids[0],
            clip_time: t(9),
            endpoint: TimelineClipEndpointContext::TransitionLeft {
                transition_id: sequence.video_transitions[0].id,
            },
        };
        let lower = sequence.video_tracks[0].clips[0].id;
        let schedule = PreparedVisualSchedule::compile(&sequence).unwrap();
        for time in [t(-1), t(4), t(9), t(19), t(21)] {
            let pair = [0, 1].map(|slot| {
                schedule
                    .transition_input_placement_at(sequence.video_transitions[0].id, slot, time)
                    .unwrap()
            });
            assert_eq!(pair[0].clip_id, ids[0]);
            assert_eq!(pair[1].clip_id, ids[1]);
            assert_eq!(pair[0].clip_time, time);
            assert_eq!(pair[1].clip_time, time.checked_sub(t(10)).unwrap());
            assert!(matches!(pair[0].endpoint,
                TimelineClipEndpointContext::TransitionLeft { transition_id }
                    if transition_id == sequence.video_transitions[0].id));
            assert!(matches!(pair[1].endpoint,
                TimelineClipEndpointContext::TransitionRight { transition_id }
                    if transition_id == sequence.video_transitions[0].id));
            for selected in pair {
                assert_eq!(selected.sequence_id, reference.sequence_id);
                assert_eq!(selected.sequence_revision, reference.sequence_revision);
                assert_eq!(
                    schedule.clip_to_sequence_time(selected, selected.clip_time).unwrap(),
                    time
                );
            }
            let prefix = schedule.flat_visual_items_below_clip_at(reference, time).unwrap();
            if time < TimelineTime::ZERO {
                assert!(prefix.is_empty());
            } else {
                assert!(matches!(prefix.as_slice(), [FlatVisualItem::Clip(clip)]
                    if clip.clip_id == lower && clip.track_index == 0 && clip.clip_time == time));
            }
        }
        // The ordinary query really selects B at the later requested time.
        assert!(schedule
            .flat_visual_items_at(t(19))
            .unwrap()
            .iter()
            .any(|item| matches!(item, FlatVisualItem::Transition(value)
                if value.transition_id == sequence.video_transitions[1].id)));
        sequence.video_tracks[0].clips[0].is_disabled = true;
        assert!(schedule
            .transition_input_placement_at(VideoTransitionId::new(), 0, t(19))
            .is_err());
        assert!(schedule
            .transition_input_placement_at(sequence.video_transitions[0].id, 2, t(19))
            .is_err());
        // Another endpoint's unrepresentable clock must not invalidate the
        // selected slot. Both visible author intervals remain representable.
        sequence.video_tracks[1].clips[1].clip_time_in = t(i64::MAX - 50);
        let independent = PreparedVisualSchedule::compile(&sequence).unwrap();
        let id = sequence.video_transitions[0].id;
        let selected = independent.transition_input_placement_at(id, 0, t(100)).unwrap();
        assert_eq!((selected.clip_id, selected.clip_time), (ids[0], t(100)));
        assert!(independent.transition_input_placement_at(id, 1, t(100)).is_err());
        assert_eq!(
            independent.video_transition_range(id).unwrap(),
            sequence.video_transitions[0].sequence_range,
            "nominal output metadata does not map either endpoint clock",
        );
        assert!(independent.video_transition_range(VideoTransitionId::new()).is_err());

        assert_eq!(
            schedule.flat_visual_items_below_clip_at(reference, t(21)).unwrap().len(),
            1
        );
        for invalid in [
            TimelineClipExecutionRef { sequence_id: SequenceId::new(), ..reference },
            TimelineClipExecutionRef {
                sequence_revision: sequence.revision.checked_next().unwrap(),
                ..reference
            },
            TimelineClipExecutionRef {
                endpoint: TimelineClipEndpointContext::TransitionRight {
                    transition_id: sequence.video_transitions[0].id,
                },
                ..reference
            },
        ] {
            assert!(schedule.flat_visual_items_below_clip_at(invalid, t(19)).is_err());
        }
    }

    #[test]
    fn adjustment_prefix_follows_compositor_order_even_outside_its_trim() {
        let rate = Rational::new(24, 1);
        let at = |frame| TimelineTime::new(frame, rate.num).unwrap();
        let half = |half_frame| TimelineTime::new(half_frame, 2 * rate.num).unwrap();
        let solid = |start, duration| {
            Clip::new_solid_color(AssetId::new(), Color::WHITE, at(start), at(duration)).unwrap()
        };
        let mut sequence = Sequence::new("Ordered Adjustment backdrop");
        sequence.settings.frame_rate = rate;
        let mut bottom = Track::new_video("Bottom");
        let lower = solid(0, 20);
        let lower_id = lower.id;
        bottom.add_clip(lower).unwrap();

        let mut middle = Track::new_video("Adjustment");
        let [left, right, earlier, later] = [solid(0, 6), solid(6, 6), solid(7, 9), solid(10, 10)];
        let (left_id, right_id, earlier_id) = (left.id, right.id, earlier.id);
        let mut adjustment = Clip::new_adjustment_layer(AssetId::new(), at(9), at(4)).unwrap();
        adjustment.clip_time_in = at(2);
        let adjustment_id = adjustment.id;
        for clip in [left, right, earlier, adjustment, later] {
            middle.add_clip(clip).unwrap();
        }
        let mut top = Track::new_video("Above");
        top.add_clip(solid(0, 20)).unwrap();
        sequence.video_tracks = vec![bottom, middle, top].into();
        let transition = VideoTransition::cross_dissolve(
            left_id,
            right_id,
            TimelineTimeRange::new(at(5), at(5)).unwrap(),
        );
        let transition_id = transition.id;
        sequence.video_transitions.push(transition);
        let schedule = PreparedVisualSchedule::compile(&sequence).unwrap();
        let placement = TimelineClipExecutionRef {
            sequence_id: sequence.id,
            sequence_revision: sequence.revision,
            clip_id: adjustment_id,
            clip_time: half(5),
            endpoint: TimelineClipEndpointContext::Ordinary,
        };
        assert_eq!(
            schedule.clip_to_sequence_time(placement, placement.clip_time).unwrap(),
            half(19)
        );
        for time in [half(17), half(19)] {
            let prefix = schedule.flat_visual_items_before_adjustment_at(placement, time).unwrap();
            assert!(matches!(prefix.as_slice(),
                [FlatVisualItem::Clip(lower), FlatVisualItem::Transition(fade), FlatVisualItem::Clip(earlier)]
                    if lower.clip_id == lower_id && fade.transition_id == transition_id
                        && earlier.clip_id == earlier_id && earlier.clip_time == time.checked_sub(at(7)).unwrap()
            ));
        }
        let prefix = schedule.flat_visual_items_before_adjustment_at(placement, half(23)).unwrap();
        assert!(matches!(prefix.as_slice(),
            [FlatVisualItem::Clip(lower), FlatVisualItem::Clip(right), FlatVisualItem::Clip(earlier)]
                if lower.clip_id == lower_id && right.clip_id == right_id && earlier.clip_id == earlier_id
        ));
        let prefix = schedule.flat_visual_items_before_adjustment_at(placement, half(27)).unwrap();
        assert!(
            matches!(prefix.as_slice(), [FlatVisualItem::Clip(lower), FlatVisualItem::Clip(earlier)]
            if lower.clip_id == lower_id && earlier.clip_id == earlier_id)
        );
        let non_adjustment = TimelineClipExecutionRef { clip_id: earlier_id, ..placement };
        assert!(schedule
            .flat_visual_items_before_adjustment_at(non_adjustment, half(19))
            .is_err());
        let inventory = schedule.adjustment_source_inventory([placement]).unwrap();
        assert_eq!(inventory.transition_ids, [transition_id]);
        assert_eq!(
            inventory.clips.into_iter().map(|(id, _)| id).collect::<BTreeSet<_>>(),
            BTreeSet::from([lower_id, left_id, right_id, earlier_id]),
        );
    }

    #[test]
    fn endpoint_snapshots_reject_other_owners_before_resolving_author_state() {
        let sequence = transition_sequence();
        let transition = &sequence.video_transitions[0];
        let schedule = PreparedVisualSchedule::compile(&sequence).expect("schedule");
        let valid = TimelineClipExecutionRef {
            sequence_id: sequence.id,
            sequence_revision: sequence.revision,
            clip_id: transition.left,
            clip_time: tt(9),
            endpoint: TimelineClipEndpointContext::TransitionLeft { transition_id: transition.id },
        };
        for invalid in [
            TimelineClipExecutionRef { sequence_id: SequenceId::new(), ..valid },
            TimelineClipExecutionRef {
                sequence_revision: sequence.revision.checked_next().expect("revision"),
                ..valid
            },
            TimelineClipExecutionRef { clip_id: ClipId::new(), ..valid },
            TimelineClipExecutionRef {
                endpoint: TimelineClipEndpointContext::TransitionLeft {
                    transition_id: VideoTransitionId::new(),
                },
                ..valid
            },
            TimelineClipExecutionRef {
                endpoint: TimelineClipEndpointContext::TransitionRight {
                    transition_id: transition.id,
                },
                ..valid
            },
        ] {
            assert!(
                schedule.clip_at_sequence_time(invalid, tt(-2)).is_err(),
                "{invalid:?}"
            );
        }
        assert!(schedule.clip_at_sequence_time(valid, tt(-2)).is_ok());
    }

    #[test]
    fn temporal_sampling_preserves_negative_clip_owner_time() {
        let mut sequence = Sequence::new("signed Clip time");
        sequence.video_tracks.clear();
        let mut track = Track::new_video("V1");
        let mut clip = Clip::new(AssetId::new(), tt(10), tt(20)).expect("media Clip");
        clip.clip_time_in = tt(-4);
        clip.set_constant_source_time_map(tt(100), TimeScale::new(2, 1).expect("forward"))
            .expect("source map");
        let clip_id = clip.id;
        track.add_clip(clip).expect("add Clip");
        sequence.video_tracks.push(track);
        let schedule = PreparedVisualSchedule::compile(&sequence).expect("schedule");
        let placement = TimelineClipExecutionRef {
            sequence_id: sequence.id,
            sequence_revision: sequence.revision,
            clip_id,
            clip_time: tt(-4),
            endpoint: TimelineClipEndpointContext::Ordinary,
        };
        assert_eq!(
            schedule.sample_clip_source(placement, tt(-5)).expect("hidden signed sample"),
            mondrian_core::SourceSampleTarget::covering(tt(98))
        );
    }

    #[test]
    fn repeated_queries_share_prepared_effect_snapshots() {
        let mut sequence = Sequence::new("shared prepared effect snapshots");
        sequence.video_tracks.clear();
        let mut track = Track::new_video("V1");
        let mut clip =
            Clip::new_solid_color(AssetId::new(), Color::BLACK, tt(0), tt(10)).expect("Clip");
        clip.add_effect_node(EffectNode::new(EffectType::GaussianBlur));
        track.add_clip(clip).expect("add Clip");
        sequence.video_tracks.push(track);

        let schedule = PreparedVisualSchedule::compile(&sequence).expect("prepare schedule");
        assert!(schedule.tracks[0].track.clips[0].effects.is_empty());
        assert!(schedule.tracks[0].track.clips[0].masks.is_empty());
        let first = schedule.flat_visual_items_at(tt(1)).expect("first prepared query");
        let second = schedule.flat_visual_items_at(tt(2)).expect("second prepared query");

        let FlatVisualItem::Clip(first) = &first[0] else {
            panic!("expected Clip");
        };
        let FlatVisualItem::Clip(second) = &second[0] else {
            panic!("expected Clip");
        };
        assert!(Arc::ptr_eq(&first.effects, &second.effects));
        assert_eq!(first.effects.len(), 1);
    }

    #[test]
    fn rich_prepared_schedule_matches_the_complete_scalar_visual_contract() {
        const MAX_VISITED_INTERVAL_NODES_PER_QUERY: usize = 32;
        const MAX_INSPECTED_INTERVAL_ENTRIES_PER_QUERY: usize = 32;

        let sequence = rich_visual_sequence();
        let sample_times = visual_boundary_samples(&sequence);
        let schedule = PreparedVisualSchedule::compile(&sequence).expect("prepare rich schedule");

        assert!(
            sample_times.len() > 1_000,
            "every authored boundary and both adjacent frames must be sampled"
        );
        assert_eq!(
            schedule.diagnostics(),
            PreparedVisualScheduleDiagnostics {
                sequence_id: sequence.id,
                revision: sequence.revision,
                video_tracks: 4,
                clip_intervals: 265,
                transition_intervals: 1,
                track_activity_intervals: 261,
            }
        );

        for time in sample_times {
            let scalar = RenderPlanSource::flat_visual_items_at(&sequence, time)
                .expect("scalar Sequence evaluation");
            let (prepared, diagnostics) = schedule
                .flat_visual_items_at_with_diagnostics(time)
                .expect("Prepared Visual Schedule evaluation");

            assert_eq!(
                canonical_visual_fingerprint(&prepared),
                canonical_visual_fingerprint(&scalar),
                "complete visual contract diverged at {time:?}"
            );
            assert_eq!(diagnostics.emitted_items, prepared.len(), "time={time:?}");
            assert!(
                diagnostics.visited_interval_nodes <= MAX_VISITED_INTERVAL_NODES_PER_QUERY,
                "time={time:?}: visited {} interval nodes",
                diagnostics.visited_interval_nodes
            );
            assert!(
                diagnostics.inspected_interval_entries <= MAX_INSPECTED_INTERVAL_ENTRIES_PER_QUERY,
                "time={time:?}: inspected {} interval entries",
                diagnostics.inspected_interval_entries
            );

            if time == tt(12) {
                assert!(
                    prepared.iter().any(|item| matches!(item, FlatVisualItem::Transition(_))),
                    "the legal two-input Transition must replace its endpoints"
                );
            }
            if time == tt(24) || time == tt(54) {
                assert!(
                    prepared.is_empty(),
                    "gaps, disabled Clips, and muted Tracks must not emit visual work at {time:?}"
                );
            }
            if time == tt(37) {
                assert_eq!(
                    prepared.iter().filter(|item| matches!(item, FlatVisualItem::Clip(_))).count(),
                    2,
                    "the same-Track overlap must preserve both active placements"
                );
            }
        }
    }

    #[test]
    fn sparse_large_schedule_query_inspects_only_a_bounded_interval_path() {
        let mut sequence = Sequence::new("sparse large schedule");
        sequence.video_tracks.clear();
        let mut track = Track::new_video("V1");
        for index in 0..10_000_i64 {
            track
                .add_clip(
                    Clip::new_solid_color(AssetId::new(), Color::BLACK, tt(index * 10), tt(1))
                        .expect("sparse Clip"),
                )
                .expect("add sparse Clip");
        }
        sequence.video_tracks.push(track);

        let schedule = PreparedVisualSchedule::compile(&sequence).expect("prepare large schedule");
        let (items, diagnostics) = schedule
            .flat_visual_items_at_with_diagnostics(tt(9_000 * 10))
            .expect("query large schedule");

        assert_eq!(items.len(), 1);
        assert!(
            diagnostics.inspected_interval_entries < 128,
            "sparse query inspected {} entries",
            diagnostics.inspected_interval_entries
        );
        assert!(diagnostics.visited_interval_nodes < 64);
    }

    #[test]
    fn global_activity_index_does_not_query_one_thousand_empty_tracks() {
        let mut sequence = Sequence::new("many empty Tracks");
        sequence.video_tracks =
            (0..1_000).map(|index| Track::new_video(format!("empty {index}"))).collect();
        let mut active = Track::new_video("active");
        active
            .add_clip(
                Clip::new_solid_color(AssetId::new(), Color::BLACK, tt(100), tt(10))
                    .expect("active Clip"),
            )
            .expect("add active Clip");
        sequence.video_tracks.push(active);

        let schedule = PreparedVisualSchedule::compile(&sequence).expect("prepare schedule");
        let (items, diagnostics) = schedule
            .flat_visual_items_at_with_diagnostics(tt(105))
            .expect("query active Track");

        assert_eq!(schedule.diagnostics().video_tracks, 1_001);
        assert_eq!(schedule.diagnostics().track_activity_intervals, 1);
        assert_eq!(items.len(), 1);
        assert_eq!(diagnostics.queried_tracks, 1);
        assert_eq!(diagnostics.visited_track_activity_nodes, 1);
        assert_eq!(diagnostics.inspected_track_activity_entries, 1);
    }

    #[test]
    fn activity_intervals_merge_adjacency_but_preserve_real_gaps() {
        let mut sequence = Sequence::new("half-open Track activity");
        sequence.video_tracks.clear();
        let mut track = Track::new_video("V1");
        for (start, duration) in [(0, 10), (10, 10), (30, 10)] {
            track
                .add_clip(
                    Clip::new_solid_color(AssetId::new(), Color::BLACK, tt(start), tt(duration))
                        .expect("Clip"),
                )
                .expect("add Clip");
        }
        sequence.video_tracks.push(track);

        let schedule = PreparedVisualSchedule::compile(&sequence).expect("prepare schedule");
        assert_eq!(schedule.diagnostics().track_activity_intervals, 2);
        let at_adjacent_boundary =
            schedule.flat_visual_items_at(tt(10)).expect("query adjacent boundary");
        assert_eq!(at_adjacent_boundary.len(), 1);
        let FlatVisualItem::Clip(clip) = &at_adjacent_boundary[0] else {
            panic!("expected Clip");
        };
        assert_eq!(clip.clip_time, tt(0));

        for gap_time in [tt(20), tt(29)] {
            let (items, diagnostics) = schedule
                .flat_visual_items_at_with_diagnostics(gap_time)
                .expect("query real gap");
            assert!(items.is_empty());
            assert_eq!(diagnostics.queried_tracks, 0);
        }
        assert_eq!(
            schedule.flat_visual_items_at(tt(30)).expect("query next interval").len(),
            1
        );
    }

    #[test]
    fn disabled_hidden_and_muted_content_do_not_create_track_activity() {
        let mut sequence = transition_sequence();
        for clip in &mut sequence.video_tracks[0].clips {
            clip.is_disabled = true;
        }

        let mut disabled = Track::new_video("disabled");
        let mut disabled_clip =
            Clip::new_solid_color(AssetId::new(), Color::BLACK, tt(8), tt(4)).expect("Clip");
        disabled_clip.is_disabled = true;
        disabled.add_clip(disabled_clip).expect("add disabled Clip");

        let mut hidden = Track::new_video("hidden");
        hidden.is_visible = false;
        hidden
            .add_clip(
                Clip::new_solid_color(AssetId::new(), Color::BLACK, tt(8), tt(4)).expect("Clip"),
            )
            .expect("add hidden Clip");

        let mut muted = Track::new_video("muted");
        muted.is_muted = true;
        muted
            .add_clip(
                Clip::new_solid_color(AssetId::new(), Color::BLACK, tt(8), tt(4)).expect("Clip"),
            )
            .expect("add muted Clip");
        sequence.video_tracks.extend([disabled, hidden, muted]);

        let schedule = PreparedVisualSchedule::compile(&sequence).expect("prepare schedule");
        assert_eq!(
            schedule.diagnostics().track_activity_intervals,
            1,
            "the enabled Transition alone keeps its visible Track active"
        );
        let (items, diagnostics) = schedule
            .flat_visual_items_at_with_diagnostics(tt(9))
            .expect("query Transition-only activity");
        assert_eq!(diagnostics.queried_tracks, 1);
        assert_eq!(items.len(), 1);
        assert!(matches!(items[0], FlatVisualItem::Transition(_)));
    }

    #[test]
    fn active_track_query_restores_authored_track_order() {
        let mut sequence = Sequence::new("authored Track order");
        sequence.video_tracks.clear();
        for index in 0..3 {
            let mut track = Track::new_video(format!("V{index}"));
            if index != 1 {
                track
                    .add_clip(
                        Clip::new_solid_color(
                            AssetId::new(),
                            Color::BLACK,
                            tt(0),
                            tt(if index == 0 { 100 } else { 10 }),
                        )
                        .expect("Clip"),
                    )
                    .expect("add Clip");
            }
            sequence.video_tracks.push(track);
        }
        let schedule = PreparedVisualSchedule::compile(&sequence).expect("prepare schedule");
        let items = schedule.flat_visual_items_at(tt(5)).expect("query Tracks");
        let track_indices = items
            .into_iter()
            .map(|item| match item {
                FlatVisualItem::Clip(clip) => clip.track_index,
                FlatVisualItem::Transition(_) => unreachable!("test has no Transitions"),
            })
            .collect::<Vec<_>>();
        assert_eq!(track_indices, [0, 2]);
    }

    fn source_identity_sequence() -> (Sequence, AssetId) {
        let mut sequence = Sequence::new("source identity");
        sequence.video_tracks.clear();
        let asset_id = AssetId::new();
        let mut track = Track::new_video("V1");
        track
            .add_clip(Clip::new(asset_id, tt(10), tt(100)).expect("media Clip"))
            .expect("add media Clip");
        sequence.video_tracks.push(track);
        (sequence, asset_id)
    }

    #[test]
    fn source_identity_proves_one_continuous_unprocessed_media_range() {
        let (mut sequence, asset_id) = source_identity_sequence();
        let mut disabled = EffectNode::new(EffectType::GaussianBlur);
        disabled.is_enabled = false;
        sequence.video_tracks[0].clips[0].effects.push(disabled);
        let schedule = PreparedVisualSchedule::compile(&sequence).expect("prepare schedule");

        assert_eq!(
            schedule
                .source_identity(TimelineTimeRange::new(tt(20), tt(40)).expect("range"))
                .expect("identity query"),
            Some(PreparedVisualSourceIdentity {
                asset_id,
                source_range: TimelineTimeRange::new(tt(10), tt(40)).expect("source range"),
            })
        );
    }

    #[test]
    fn source_identity_allows_effect_only_mask_geometry_without_a_consumer() {
        use mondrian_core::mask_data::MaskParticipation;
        let (mut sequence, _) = source_identity_sequence();
        let range = TimelineTimeRange::new(tt(20), tt(40)).unwrap();
        let identity = |sequence: &Sequence| {
            PreparedVisualSchedule::compile(sequence)
                .unwrap()
                .source_identity(range)
                .unwrap()
        };
        let unprocessed = identity(&sequence).expect("source identity");
        let mut mask = MaskComponent::new("Geometry".into(), MaskEvaluation::default());
        mask.participation = MaskParticipation::EffectOnly;
        let mask_id = sequence.video_tracks[0].clips[0].add_mask_component(mask);
        assert_eq!(identity(&sequence), Some(unprocessed));

        let clip = &mut sequence.video_tracks[0].clips[0];
        assert!(clip.set_mask_participation(mask_id, MaskParticipation::ClipCoverage).unwrap());
        assert_eq!(identity(&sequence), None);
        sequence.video_tracks[0].clips[0].set_mask_enabled(mask_id, false).unwrap();
        assert_eq!(identity(&sequence), Some(unprocessed));
    }

    #[test]
    fn source_identity_rejects_gaps_overlaps_and_processing() {
        let (sequence, _) = source_identity_sequence();
        let range = TimelineTimeRange::new(tt(20), tt(40)).expect("range");

        let mut gap = sequence.clone();
        gap.video_tracks[0].clips[0].duration = tt(25);
        assert_eq!(
            PreparedVisualSchedule::compile(&gap)
                .expect("gap schedule")
                .source_identity(range)
                .expect("gap query"),
            None
        );

        let mut overlap = sequence.clone();
        overlap.video_tracks[0]
            .add_clip(Clip::new(AssetId::new(), tt(30), tt(5)).expect("overlap Clip"))
            .expect("add overlap");
        assert_eq!(
            PreparedVisualSchedule::compile(&overlap)
                .expect("overlap schedule")
                .source_identity(range)
                .expect("overlap query"),
            None
        );

        let mut processed = sequence;
        processed.video_tracks[0].clips[0]
            .effects
            .push(EffectNode::new(EffectType::GaussianBlur));
        assert_eq!(
            PreparedVisualSchedule::compile(&processed)
                .expect("processed schedule")
                .source_identity(range)
                .expect("processed query"),
            None
        );
    }

    #[test]
    fn source_identity_rejects_retime_and_transform_animation() {
        let (sequence, _) = source_identity_sequence();
        let range = TimelineTimeRange::new(tt(20), tt(40)).expect("range");

        let mut retimed = sequence.clone();
        retimed.video_tracks[0].clips[0]
            .set_constant_source_time_map(
                TimelineTime::ZERO,
                TimeScale::new(2, 1).expect("double speed"),
            )
            .expect("retime");
        assert_eq!(
            PreparedVisualSchedule::compile(&retimed)
                .expect("retimed schedule")
                .source_identity(range)
                .expect("retimed query"),
            None
        );

        let mut animated = sequence;
        animated.video_tracks[0].clips[0]
            .transform
            .apply_property_mutation(mondrian_core::automation::PropertyMutation::SetKeyframe {
                path: Transform2D::POSITION_PATH.to_owned(),
                keyframe: fixed_keyframe(90_000, 0, PropertyValue::Vec2(Vec2::ZERO)),
            })
            .expect("identity-valued keyframe");
        assert_eq!(
            PreparedVisualSchedule::compile(&animated)
                .expect("animated schedule")
                .source_identity(range)
                .expect("animated query"),
            None
        );
    }

    #[test]
    fn prepared_activity_index_matches_scalar_evaluation_on_every_frame() {
        let sequence = rich_visual_sequence();
        let schedule = PreparedVisualSchedule::compile(&sequence).expect("prepare rich schedule");

        for frame in -1..=3_011 {
            let time = tt(frame);
            let scalar = RenderPlanSource::flat_visual_items_at(&sequence, time)
                .expect("scalar Sequence evaluation");
            let prepared =
                schedule.flat_visual_items_at(time).expect("prepared Sequence evaluation");
            assert_eq!(
                canonical_visual_fingerprint(&prepared),
                canonical_visual_fingerprint(&scalar),
                "complete per-frame visual contract diverged at frame {frame}"
            );
        }
    }
}
