//! Canonical recursive dependency closure for one prepared visual range.
//!
//! [`crate::PreparedVisualProgram`] owns one Sequence revision's interval and
//! Effect interpretation. This Module composes those immutable Programs across
//! nested Sequence ranges so Preview lookahead and Export capture share one
//! recursion, cycle/depth, Transition, retime, temporal-extent, and media
//! reachability implementation.

use crate::prepared_visual_program::PreparedAuxiliaryRangeDependency;
use crate::{
    prepared_visual_frame_closure::prepare_visual_frame_closure_from_programs, BasicTitleFontQuery,
    PreparedClipEffectInputSample, PreparedVisualChildCanvasPolicy, PreparedVisualFrameClosure,
    PreparedVisualFrameClosureError, PreparedVisualFrameEvaluation, PreparedVisualFrameInvocation,
    PreparedVisualNestedRange, PreparedVisualProgram, PreparedVisualProgramBinding,
};
use mondrian_core::{
    AssetId, AudioSourceComponentId, ClipId, FramePosition, Resolution, SequenceId,
    SequenceRevision, SourceSampleTarget, TimelineTime, TimelineTimeRange, VideoTransitionId,
    VisualSourceBoundary, VisualSourceReference, VisualSourceRetime, VisualSourceTimeError,
};
use mondrian_timeline::{
    sequence::{ProgramColorContext, MAX_NESTED_SEQUENCE_RENDER_DEPTH},
    Sequence,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

/// Immutable recursive dependency closure for one inclusive root range.
#[derive(Debug, Clone)]
pub struct PreparedVisualRangeClosure {
    root_sequence_id: SequenceId,
    first: TimelineTime,
    last: TimelineTime,
    effect_registry_revision: u64,
    sequence_ids: BTreeSet<SequenceId>,
    programs: BTreeMap<SequenceId, Arc<PreparedVisualProgram>>,
    media_asset_ids: BTreeSet<AssetId>,
    sound_timecode_components: BTreeSet<(AssetId, AudioSourceComponentId)>,
    transition_ids: BTreeMap<SequenceId, BTreeSet<VideoTransitionId>>,
    basic_title_font_queries: BTreeSet<BasicTitleFontQuery>,
}

impl PreparedVisualRangeClosure {
    /// Prepare one root sample using only the Programs selected for this range.
    /// Source availability and stateful frame order are admitted by the consumer.
    pub fn prepare_frame<T>(
        &self,
        position: FramePosition,
        resolution: Resolution,
        color: ProgramColorContext,
        child_canvas_policy: PreparedVisualChildCanvasPolicy,
        mut evaluate: impl FnMut(
            &Arc<PreparedVisualProgram>,
            FramePosition,
            Resolution,
            &ProgramColorContext,
            f32,
        ) -> Result<PreparedVisualFrameEvaluation<T>, String>,
    ) -> Result<PreparedVisualFrameClosure<T>, PreparedVisualFrameClosureError> {
        self.prepare_frame_for_targets(
            position,
            resolution,
            color,
            child_canvas_policy,
            |program, invocation| {
                evaluate(
                    program,
                    invocation.position,
                    invocation.resolution,
                    invocation.color_context,
                    invocation.preview_resolution_scale,
                )
            },
        )
    }

    /// Prepare a range sample while retaining the precise target of every
    /// invocation, including standalone Clips and historical Effect inputs.
    pub fn prepare_frame_for_targets<T>(
        &self,
        position: FramePosition,
        resolution: Resolution,
        color: ProgramColorContext,
        child_canvas_policy: PreparedVisualChildCanvasPolicy,
        evaluate: impl FnMut(
            &Arc<PreparedVisualProgram>,
            PreparedVisualFrameInvocation<'_>,
        ) -> Result<PreparedVisualFrameEvaluation<T>, String>,
    ) -> Result<PreparedVisualFrameClosure<T>, PreparedVisualFrameClosureError> {
        let time = TimelineTime::from_frame_position(position).map_err(|error| {
            PreparedVisualFrameClosureError::FrameTimeProjection {
                sequence_id: self.root_sequence_id,
                frame: position.frame,
                reason: error.to_string(),
            }
        })?;
        if time < self.first || time > self.last {
            return Err(PreparedVisualFrameClosureError::Evaluation {
                sequence_id: self.root_sequence_id,
                frame: position.frame,
                reason: "root sample is outside the admitted visual range".to_owned(),
            });
        }
        prepare_visual_frame_closure_from_programs(
            self.root_sequence_id(),
            position,
            resolution,
            color,
            child_canvas_policy,
            None,
            |id| Ok(self.program(id).cloned()),
            evaluate,
        )
    }

    /// Materialize an admitted reference prefix against this range's pinned
    /// Programs. The Clip proof supplies its own owner, grid and sample time.
    pub fn prepare_clip_effect_input<T>(
        &self,
        input: &PreparedClipEffectInputSample,
        resolution: Resolution,
        color: ProgramColorContext,
        child_canvas_policy: PreparedVisualChildCanvasPolicy,
        evaluate: impl FnMut(
            &Arc<PreparedVisualProgram>,
            PreparedVisualFrameInvocation<'_>,
        ) -> Result<PreparedVisualFrameEvaluation<T>, String>,
    ) -> Result<PreparedVisualFrameClosure<T>, PreparedVisualFrameClosureError> {
        prepare_visual_frame_closure_from_programs(
            input.sample().placement().sequence_id,
            FramePosition::new(0, input.execution_grid()),
            resolution,
            color,
            child_canvas_policy,
            Some(input),
            |id| Ok(self.program(id).cloned()),
            evaluate,
        )
    }

    /// Root Sequence whose requested range produced this closure.
    pub const fn root_sequence_id(&self) -> SequenceId {
        self.root_sequence_id
    }

    /// Inclusive root bounds on the supplied Evaluation Grid.
    pub fn frame_bounds(
        &self,
        time_base: mondrian_core::Rational,
    ) -> Result<std::ops::RangeInclusive<i64>, mondrian_core::TimelineTimeError> {
        let frame_rate = mondrian_core::Rational::new(time_base.den, time_base.num);
        let first = self.first.to_frame_position(frame_rate, mondrian_core::FrameRounding::Ceil)?;
        let last = self.last.to_frame_position(frame_rate, mondrian_core::FrameRounding::Floor)?;
        Ok(first.frame..=last.frame)
    }

    /// Merge the root schedule's occupied intervals on the evaluation grid.
    /// Includes the selected sample even on an empty canvas. Windows are
    /// conservative: exact frame preparation still resolves transition sides,
    /// dynamic visibility and each nested placement's sampled child.
    pub fn occupied_frame_windows(
        &self,
        selected: FramePosition,
    ) -> Result<Vec<std::ops::RangeInclusive<i64>>, PreparedVisualRangeClosureError> {
        use mondrian_core::FrameRounding;
        let error = |reason| PreparedVisualRangeClosureError::Dependency {
            sequence_id: self.root_sequence_id,
            reason,
        };
        let grid = selected.time_base;
        let rate = mondrian_core::Rational::new(grid.den, grid.num);
        let frame_bounds = self.frame_bounds(grid).map_err(|err| error(err.to_string()))?;
        if !frame_bounds.contains(&selected.frame) {
            return Err(error(
                "selected sample is outside the prepared visual range".to_owned(),
            ));
        }
        let mut windows = vec![(selected.frame, selected.frame)];
        let root = self.program(self.root_sequence_id).expect("frozen root Program");
        for (first, last) in root
            .occupied_visual_windows(self.first, self.last)
            .map_err(|err| error(err.to_string()))?
        {
            let first = first
                .to_frame_position(rate, FrameRounding::Ceil)
                .map_err(|err| error(err.to_string()))?
                .frame;
            let last = last
                .to_frame_position(rate, FrameRounding::Floor)
                .map_err(|err| error(err.to_string()))?
                .frame;
            if first <= last {
                windows.push((first, last));
            }
        }
        windows.sort_unstable();
        let mut merged: Vec<std::ops::RangeInclusive<i64>> = Vec::with_capacity(windows.len());
        for (first, last) in windows {
            if let Some(previous) = merged.last_mut()
                && first <= previous.end().saturating_add(1)
            {
                *previous = *previous.start()..=last.max(*previous.end());
                continue;
            }
            merged.push(first..=last);
        }
        Ok(merged)
    }

    /// Exact Effect-definition registry revision shared by every Program.
    pub const fn effect_registry_revision(&self) -> u64 {
        self.effect_registry_revision
    }

    /// Root and selected nested Sequence identities.
    pub fn sequence_ids(&self) -> &BTreeSet<SequenceId> {
        &self.sequence_ids
    }

    /// Exact immutable Program selected for one Sequence identity.
    pub fn program(&self, sequence_id: SequenceId) -> Option<&Arc<PreparedVisualProgram>> {
        self.programs.get(&sequence_id)
    }

    /// Programs selected by this closure in stable Sequence-identity order.
    pub fn programs(
        &self,
    ) -> impl ExactSizeIterator<Item = (&SequenceId, &Arc<PreparedVisualProgram>)> {
        self.programs.iter()
    }

    /// File-backed picture media identities reachable in the requested range.
    pub fn media_asset_ids(&self) -> &BTreeSet<AssetId> {
        &self.media_asset_ids
    }

    /// Asset and audio component pairs required to resolve sound timecode in this range.
    pub fn sound_timecode_components(&self) -> &BTreeSet<(AssetId, AudioSourceComponentId)> {
        &self.sound_timecode_components
    }

    /// Selected Transition identities grouped by their owning Sequence.
    pub fn transition_ids(&self) -> &BTreeMap<SequenceId, BTreeSet<VideoTransitionId>> {
        &self.transition_ids
    }

    /// Static Basic Title font queries reachable in this closure.
    pub fn basic_title_font_queries(&self) -> &BTreeSet<BasicTitleFontQuery> {
        &self.basic_title_font_queries
    }

    /// Whether at least one file-backed picture source can contribute.
    pub fn has_media_dependencies(&self) -> bool {
        !self.media_asset_ids.is_empty()
    }
}

/// Failure to prepare one recursive visual range dependency closure.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PreparedVisualRangeClosureError {
    /// The source must be frozen in the selected Sequence's export range.
    #[error(
        "auxiliary Clip {clip_id} in Sequence {sequence_id} samples {source_first}..={source_last} outside the export range {first}..={last}"
    )]
    AuxiliaryClipOutsideRange {
        /// Owning Sequence.
        sequence_id: SequenceId,
        /// Authored standalone source.
        clip_id: ClipId,
        /// Earliest selected export instant.
        first: TimelineTime,
        /// Latest selected export instant.
        last: TimelineTime,
        /// Earliest demanded source instant in the same Sequence.
        source_first: TimelineTime,
        /// Latest demanded source instant in the same Sequence.
        source_last: TimelineTime,
    },
    /// No Sequence snapshot exists for the frozen auxiliary address.
    #[error("Sequence {parent_sequence_id} visual range references missing auxiliary Sequence {sequence_id}")]
    MissingAuxiliarySequence {
        /// Owner of the auxiliary address.
        parent_sequence_id: SequenceId,
        /// Referenced Sequence.
        sequence_id: SequenceId,
    },
    /// Candidate input contains the same Sequence identity more than once.
    #[error("visual range candidates contain duplicate Sequence {sequence_id}")]
    DuplicateSequenceIdentity {
        /// Repeated identity.
        sequence_id: SequenceId,
    },
    /// A selected nested placement has no immutable Sequence candidate.
    #[error(
        "Sequence {parent_sequence_id} visual range references missing nested Sequence {nested_sequence_id}"
    )]
    MissingNestedSequence {
        /// Sequence that owns the placement.
        parent_sequence_id: SequenceId,
        /// Missing child identity.
        nested_sequence_id: SequenceId,
    },
    /// Selected nested placements form a recursive graph.
    #[error("visual range closure contains a nested Sequence cycle: {path:?}")]
    NestedCycle {
        /// Closed cycle path, including the repeated final identity.
        path: Vec<SequenceId>,
    },
    /// Selected nesting exceeds the shared renderer contract.
    #[error("visual range closure exceeds nested depth {maximum} at Sequence {sequence_id}")]
    NestedDepthExceeded {
        /// Sequence that crossed the limit.
        sequence_id: SequenceId,
        /// Shared maximum nesting depth.
        maximum: usize,
    },
    /// Whole-Sequence range resolution failed.
    #[error("failed to resolve visual range for Sequence {sequence_id}: {reason}")]
    Range {
        /// Sequence whose range failed.
        sequence_id: SequenceId,
        /// Exact lower-level diagnostic.
        reason: String,
    },
    /// One immutable Program could not be prepared.
    #[error("failed to prepare visual Program for Sequence {sequence_id}: {reason}")]
    Program {
        /// Sequence whose Program failed.
        sequence_id: SequenceId,
        /// Exact lower-level diagnostic.
        reason: String,
    },
    /// A resolver returned a Program for another author snapshot.
    #[error(
        "visual Program identity mismatch for Sequence {expected_sequence_id}: expected revision {expected_revision:?}, observed Sequence {actual_sequence_id} revision {actual_revision:?}"
    )]
    ProgramIdentityMismatch {
        /// Requested Sequence.
        expected_sequence_id: SequenceId,
        /// Requested author revision.
        expected_revision: SequenceRevision,
        /// Returned Program Sequence.
        actual_sequence_id: SequenceId,
        /// Returned Program revision.
        actual_revision: SequenceRevision,
    },
    /// The candidate Sequence visual projection could not be fingerprinted.
    #[error("failed to fingerprint visual author state for Sequence {sequence_id}: {reason}")]
    AuthorFingerprint {
        /// Sequence whose projection failed.
        sequence_id: SequenceId,
        /// Canonical encoding diagnostic.
        reason: String,
    },
    /// A resolver returned a Program prepared from different visual author
    /// content despite matching identity/revision metadata.
    #[error(
        "visual Program author fingerprint mismatch for Sequence {sequence_id}: expected {expected:?}, observed {actual:?}"
    )]
    ProgramAuthorFingerprintMismatch {
        /// Sequence whose frozen author state did not match.
        sequence_id: SequenceId,
        /// Fingerprint recomputed from the supplied immutable author snapshot.
        expected: [u8; 32],
        /// Fingerprint bound into the prepared Program.
        actual: [u8; 32],
    },
    /// One closure attempted to combine Programs prepared from different
    /// definition registries.
    #[error(
        "visual range Programs span Effect registry revisions {expected} and {actual} at Sequence {sequence_id}"
    )]
    EffectRegistryRevisionMismatch {
        /// Revision pinned by the first Program.
        expected: u64,
        /// Revision observed on the conflicting Program.
        actual: u64,
        /// Sequence whose Program conflicted.
        sequence_id: SequenceId,
    },
    /// A prepared Program rejected the exact selected range.
    #[error("visual dependency query failed for Sequence {sequence_id}: {reason}")]
    Dependency {
        /// Sequence whose dependency query failed.
        sequence_id: SequenceId,
        /// Exact lower-level diagnostic.
        reason: String,
    },
    /// Preview lookahead supplied a negative root frame.
    #[error("visual media lookahead requires nonnegative frames, observed {frame}")]
    NegativeFrame {
        /// Invalid frame.
        frame: i64,
    },
    /// Root frame/time projection failed.
    #[error("failed to project root frame {frame} into Timeline Time: {reason}")]
    FrameTimeProjection {
        /// Root frame.
        frame: i64,
        /// Exact lower-level diagnostic.
        reason: String,
    },
}

/// Prepare the sole recursive visual dependency closure for one inclusive
/// root Sequence range.
///
/// `prepare_program` may use a consumer-owned bounded cache or a frozen Export
/// Program bundle. The closure pins the first observed Effect registry
/// revision and rejects a mixed set atomically.
pub fn prepare_visual_range_closure(
    root_sequence: &Sequence,
    sequences: &[Sequence],
    root_range: PreparedVisualNestedRange,
    mut prepare_program: impl FnMut(&Sequence) -> Result<Arc<PreparedVisualProgram>, String>,
) -> Result<PreparedVisualRangeClosure, PreparedVisualRangeClosureError> {
    prepare_bound_visual_range_closure(root_sequence, sequences, root_range, |sequence| {
        let program = prepare_program(sequence)?;
        PreparedVisualProgramBinding::checked(sequence, program).map_err(|error| error.to_string())
    })
}

/// Prepare one recursive dependency closure from Programs already certified
/// against an immutable author snapshot.
pub fn prepare_bound_visual_range_closure(
    root_sequence: &Sequence,
    sequences: &[Sequence],
    root_range: PreparedVisualNestedRange,
    prepare_program: impl FnMut(&Sequence) -> Result<PreparedVisualProgramBinding, String>,
) -> Result<PreparedVisualRangeClosure, PreparedVisualRangeClosureError> {
    let mut programs = PinnedProgramResolver::new(prepare_program);
    prepare_visual_range_closure_with_resolver(
        root_sequence,
        sequences,
        root_range,
        &mut programs,
        RangeScope::Sequence,
    )
}

enum RangeScope<'a> {
    Sequence,
    Lookahead,
    StageInput(&'a PreparedClipEffectInputSample),
}

/// Pin the root author program and the independent pictures feeding this
/// prefix. Never use a visible composite's media inventory for a stage read.
pub(crate) fn prepare_stage_input_range(
    root: &Sequence,
    sequences: &[Sequence],
    time: TimelineTime,
    input: &PreparedClipEffectInputSample,
    prepare: impl FnMut(&Sequence) -> Result<PreparedVisualProgramBinding, String>,
) -> Result<PreparedVisualRangeClosure, PreparedVisualRangeClosureError> {
    prepare_visual_range_closure_with_resolver(
        root,
        sequences,
        PreparedVisualNestedRange::Bounded { first: time, last: time },
        &mut PinnedProgramResolver::new(prepare),
        RangeScope::StageInput(input),
    )
}

/// Find the earliest root frame after `after_frame` and no later than
/// `horizon_frame` whose canonical recursive visual closure can demand
/// file-backed picture media.
///
/// Prefix queries use the same prepared range closure as Export. A binary
/// search therefore handles Transition endpoints, nested blank leaders,
/// retime, and finite temporal extent without scanning author Tracks/Clips or
/// enumerating every frame in the lookahead window.
pub fn next_prepared_visual_media_demand_frame(
    root_sequence: &Sequence,
    sequences: &[Sequence],
    after_frame: i64,
    horizon_frame: i64,
    mut prepare_program: impl FnMut(&Sequence) -> Result<Arc<PreparedVisualProgram>, String>,
) -> Result<Option<i64>, PreparedVisualRangeClosureError> {
    next_bound_prepared_visual_media_demand_frame(
        root_sequence,
        sequences,
        after_frame,
        horizon_frame,
        |sequence| {
            let program = prepare_program(sequence)?;
            PreparedVisualProgramBinding::checked(sequence, program)
                .map_err(|error| error.to_string())
        },
    )
}

/// Find the earliest media-demand frame using author-certified Program
/// bindings without reserializing the Sequence on prefix queries.
pub fn next_bound_prepared_visual_media_demand_frame(
    root_sequence: &Sequence,
    sequences: &[Sequence],
    after_frame: i64,
    horizon_frame: i64,
    prepare_program: impl FnMut(&Sequence) -> Result<PreparedVisualProgramBinding, String>,
) -> Result<Option<i64>, PreparedVisualRangeClosureError> {
    if after_frame < 0 {
        return Err(PreparedVisualRangeClosureError::NegativeFrame { frame: after_frame });
    }
    if horizon_frame < 0 {
        return Err(PreparedVisualRangeClosureError::NegativeFrame { frame: horizon_frame });
    }
    let Some(first_frame) = after_frame.checked_add(1) else {
        return Ok(None);
    };
    if first_frame > horizon_frame {
        return Ok(None);
    }

    let first_time = root_frame_time(root_sequence, first_frame)?;
    let mut programs = PinnedProgramResolver::new(prepare_program);
    let mut low = first_frame;
    let mut high = horizon_frame;
    if !prefix_has_media(root_sequence, sequences, first_time, high, &mut programs)? {
        return Ok(None);
    }

    while low < high {
        let middle = frame_midpoint(low, high);
        if prefix_has_media(root_sequence, sequences, first_time, middle, &mut programs)? {
            high = middle;
        } else {
            low = middle.saturating_add(1);
        }
    }
    Ok(Some(low))
}

/// Find the earliest root frame after `after_frame` whose canonical recursive
/// visual closure introduces a media Asset outside `current_asset_ids`.
///
/// The predicate is evaluated over inclusive prefixes, so it stays monotonic
/// and can use binary search. This lets realtime consumers discover a cold
/// source transition without evaluating every intervening frame. Exact media
/// request lowering and source-fingerprint validation remain consumer-owned at
/// the returned frame.
pub fn next_bound_prepared_visual_new_asset_frame(
    root_sequence: &Sequence,
    sequences: &[Sequence],
    after_frame: i64,
    horizon_frame: i64,
    current_asset_ids: &BTreeSet<AssetId>,
    prepare_program: impl FnMut(&Sequence) -> Result<PreparedVisualProgramBinding, String>,
) -> Result<Option<i64>, PreparedVisualRangeClosureError> {
    if after_frame < 0 {
        return Err(PreparedVisualRangeClosureError::NegativeFrame { frame: after_frame });
    }
    if horizon_frame < 0 {
        return Err(PreparedVisualRangeClosureError::NegativeFrame { frame: horizon_frame });
    }
    let Some(first_frame) = after_frame.checked_add(1) else {
        return Ok(None);
    };
    if first_frame > horizon_frame {
        return Ok(None);
    }

    let first_time = root_frame_time(root_sequence, first_frame)?;
    let mut programs = PinnedProgramResolver::new(prepare_program);
    let mut low = first_frame;
    let mut high = horizon_frame;
    if !prefix_has_new_media_asset(
        root_sequence,
        sequences,
        first_time,
        high,
        current_asset_ids,
        &mut programs,
    )? {
        return Ok(None);
    }

    while low < high {
        let middle = frame_midpoint(low, high);
        if prefix_has_new_media_asset(
            root_sequence,
            sequences,
            first_time,
            middle,
            current_asset_ids,
            &mut programs,
        )? {
            high = middle;
        } else {
            low = middle.saturating_add(1);
        }
    }
    Ok(Some(low))
}

fn prefix_has_media<Prepare>(
    root_sequence: &Sequence,
    sequences: &[Sequence],
    first_time: TimelineTime,
    last_frame: i64,
    programs: &mut PinnedProgramResolver<Prepare>,
) -> Result<bool, PreparedVisualRangeClosureError>
where
    Prepare: FnMut(&Sequence) -> Result<PreparedVisualProgramBinding, String>,
{
    let last_time = root_frame_time(root_sequence, last_frame)?;
    let closure = prepare_visual_range_closure_with_resolver(
        root_sequence,
        sequences,
        PreparedVisualNestedRange::Bounded { first: first_time, last: last_time },
        programs,
        RangeScope::Lookahead,
    )?;
    Ok(closure.has_media_dependencies())
}

fn prefix_has_new_media_asset<Prepare>(
    root_sequence: &Sequence,
    sequences: &[Sequence],
    first_time: TimelineTime,
    last_frame: i64,
    current_asset_ids: &BTreeSet<AssetId>,
    programs: &mut PinnedProgramResolver<Prepare>,
) -> Result<bool, PreparedVisualRangeClosureError>
where
    Prepare: FnMut(&Sequence) -> Result<PreparedVisualProgramBinding, String>,
{
    let last_time = root_frame_time(root_sequence, last_frame)?;
    let closure = prepare_visual_range_closure_with_resolver(
        root_sequence,
        sequences,
        PreparedVisualNestedRange::Bounded { first: first_time, last: last_time },
        programs,
        RangeScope::Lookahead,
    )?;
    Ok(closure
        .media_asset_ids()
        .iter()
        .any(|asset_id| !current_asset_ids.contains(asset_id)))
}

fn root_frame_time(
    root_sequence: &Sequence,
    frame: i64,
) -> Result<TimelineTime, PreparedVisualRangeClosureError> {
    TimelineTime::from_frame_position(FramePosition::new(frame, root_sequence.time_base())).map_err(
        |error| PreparedVisualRangeClosureError::FrameTimeProjection {
            frame,
            reason: error.to_string(),
        },
    )
}

fn frame_midpoint(low: i64, high: i64) -> i64 {
    low + (high - low) / 2
}

fn prepare_visual_range_closure_with_resolver<Prepare>(
    root_sequence: &Sequence,
    sequences: &[Sequence],
    root_range: PreparedVisualNestedRange,
    programs: &mut PinnedProgramResolver<Prepare>,
    scope: RangeScope<'_>,
) -> Result<PreparedVisualRangeClosure, PreparedVisualRangeClosureError>
where
    Prepare: FnMut(&Sequence) -> Result<PreparedVisualProgramBinding, String>,
{
    let sequence_index = sequence_index(root_sequence, sequences)?;
    let (first, last) = visual_range_bounds(root_sequence, root_range)?;
    let mut builder = PreparedVisualRangeClosureBuilder {
        sequence_index,
        programs,
        active_path: Vec::new(),
        selected_sequence_ids: BTreeSet::new(),
        media_asset_ids: BTreeSet::new(),
        sound_timecode_components: BTreeSet::new(),
        transition_ids: BTreeMap::new(),
        basic_title_font_queries: BTreeSet::new(),
        strict_auxiliary: !matches!(scope, RangeScope::Lookahead),
    };
    match scope {
        RangeScope::StageInput(input) => builder.visit_stage_input(root_sequence, input)?,
        RangeScope::Sequence | RangeScope::Lookahead => {
            builder.visit(root_sequence, root_range, 0)?
        }
    }
    let effect_registry_revision =
        builder.programs.effect_registry_revision().ok_or_else(|| {
            PreparedVisualRangeClosureError::Program {
                sequence_id: root_sequence.id,
                reason: "recursive closure completed without a root visual Program".to_owned(),
            }
        })?;
    let selected_sequence_ids = builder.selected_sequence_ids;
    let mut selected_programs = BTreeMap::new();
    for sequence_id in &selected_sequence_ids {
        let program = builder.programs.program(*sequence_id).ok_or_else(|| {
            PreparedVisualRangeClosureError::Program {
                sequence_id: *sequence_id,
                reason: "selected recursive Sequence has no pinned visual Program".to_owned(),
            }
        })?;
        selected_programs.insert(*sequence_id, Arc::clone(program));
    }
    Ok(PreparedVisualRangeClosure {
        root_sequence_id: root_sequence.id,
        first,
        last,
        effect_registry_revision,
        sequence_ids: selected_sequence_ids,
        programs: selected_programs,
        media_asset_ids: builder.media_asset_ids,
        sound_timecode_components: builder.sound_timecode_components,
        transition_ids: builder.transition_ids,
        basic_title_font_queries: builder.basic_title_font_queries,
    })
}

fn sequence_index<'a>(
    root_sequence: &'a Sequence,
    sequences: &'a [Sequence],
) -> Result<HashMap<SequenceId, &'a Sequence>, PreparedVisualRangeClosureError> {
    let mut index = HashMap::with_capacity(sequences.len().saturating_add(1));
    for sequence in sequences {
        if sequence.id == root_sequence.id && sequence != root_sequence {
            return Err(PreparedVisualRangeClosureError::DuplicateSequenceIdentity {
                sequence_id: sequence.id,
            });
        }
        let canonical = if sequence.id == root_sequence.id {
            root_sequence
        } else {
            sequence
        };
        if index.insert(sequence.id, canonical).is_some() {
            return Err(PreparedVisualRangeClosureError::DuplicateSequenceIdentity {
                sequence_id: sequence.id,
            });
        }
    }
    index.entry(root_sequence.id).or_insert(root_sequence);
    Ok(index)
}

struct PinnedProgramResolver<Prepare> {
    prepare: Prepare,
    effect_registry_revision: Option<u64>,
    programs: BTreeMap<SequenceId, Arc<PreparedVisualProgram>>,
}

impl<Prepare> PinnedProgramResolver<Prepare>
where
    Prepare: FnMut(&Sequence) -> Result<PreparedVisualProgramBinding, String>,
{
    fn new(prepare: Prepare) -> Self {
        Self {
            prepare,
            effect_registry_revision: None,
            programs: BTreeMap::new(),
        }
    }

    fn resolve(
        &mut self,
        sequence: &Sequence,
    ) -> Result<Arc<PreparedVisualProgram>, PreparedVisualRangeClosureError> {
        if let Some(program) = self.programs.get(&sequence.id) {
            if program.sequence_revision() != sequence.revision {
                return Err(PreparedVisualRangeClosureError::ProgramIdentityMismatch {
                    expected_sequence_id: sequence.id,
                    expected_revision: sequence.revision,
                    actual_sequence_id: program.sequence_id(),
                    actual_revision: program.sequence_revision(),
                });
            }
            return Ok(Arc::clone(program));
        }
        let binding = (self.prepare)(sequence).map_err(|reason| {
            PreparedVisualRangeClosureError::Program { sequence_id: sequence.id, reason }
        })?;
        binding.validate_for_sequence(sequence).map_err(|error| {
            PreparedVisualRangeClosureError::Program {
                sequence_id: sequence.id,
                reason: error.to_string(),
            }
        })?;
        let program = Arc::clone(binding.program());
        if program.sequence_id() != sequence.id || program.sequence_revision() != sequence.revision
        {
            return Err(PreparedVisualRangeClosureError::ProgramIdentityMismatch {
                expected_sequence_id: sequence.id,
                expected_revision: sequence.revision,
                actual_sequence_id: program.sequence_id(),
                actual_revision: program.sequence_revision(),
            });
        }
        let revision = program.effect_registry_revision();
        if let Some(expected) = self.effect_registry_revision {
            if revision != expected {
                return Err(
                    PreparedVisualRangeClosureError::EffectRegistryRevisionMismatch {
                        expected,
                        actual: revision,
                        sequence_id: sequence.id,
                    },
                );
            }
        } else {
            self.effect_registry_revision = Some(revision);
        }
        self.programs.insert(sequence.id, Arc::clone(&program));
        Ok(program)
    }

    const fn effect_registry_revision(&self) -> Option<u64> {
        self.effect_registry_revision
    }

    fn program(&self, sequence_id: SequenceId) -> Option<&Arc<PreparedVisualProgram>> {
        self.programs.get(&sequence_id)
    }
}

struct PreparedVisualRangeClosureBuilder<'a, 'programs, Prepare> {
    sequence_index: HashMap<SequenceId, &'a Sequence>,
    programs: &'programs mut PinnedProgramResolver<Prepare>,
    active_path: Vec<SequenceId>,
    selected_sequence_ids: BTreeSet<SequenceId>,
    media_asset_ids: BTreeSet<AssetId>,
    sound_timecode_components: BTreeSet<(AssetId, AudioSourceComponentId)>,
    transition_ids: BTreeMap<SequenceId, BTreeSet<VideoTransitionId>>,
    basic_title_font_queries: BTreeSet<BasicTitleFontQuery>,
    strict_auxiliary: bool,
}

impl<Prepare> PreparedVisualRangeClosureBuilder<'_, '_, Prepare>
where
    Prepare: FnMut(&Sequence) -> Result<PreparedVisualProgramBinding, String>,
{
    fn visit(
        &mut self,
        sequence: &Sequence,
        requested_range: PreparedVisualNestedRange,
        depth: usize,
    ) -> Result<(), PreparedVisualRangeClosureError> {
        if depth > MAX_NESTED_SEQUENCE_RENDER_DEPTH {
            return Err(PreparedVisualRangeClosureError::NestedDepthExceeded {
                sequence_id: sequence.id,
                maximum: MAX_NESTED_SEQUENCE_RENDER_DEPTH,
            });
        }
        if let Some(cycle_start) =
            self.active_path.iter().position(|candidate| *candidate == sequence.id)
        {
            let mut path = self.active_path[cycle_start..].to_vec();
            path.push(sequence.id);
            return Err(PreparedVisualRangeClosureError::NestedCycle { path });
        }
        self.active_path.push(sequence.id);
        let result = (|| {
            self.selected_sequence_ids.insert(sequence.id);
            let program = self.programs.resolve(sequence)?;
            let (first, last) = visual_range_bounds(sequence, requested_range)?;
            let reachability =
                program.preflight_range_dependencies(first, last).map_err(|error| {
                    PreparedVisualRangeClosureError::Dependency {
                        sequence_id: sequence.id,
                        reason: error.to_string(),
                    }
                })?;
            self.media_asset_ids.extend(reachability.media_asset_ids);
            self.sound_timecode_components.extend(reachability.sound_timecode_components);
            if !reachability.transition_ids.is_empty() {
                self.transition_ids
                    .entry(sequence.id)
                    .or_default()
                    .extend(reachability.transition_ids);
            }
            self.basic_title_font_queries.extend(reachability.basic_title_font_queries);
            for demand in reachability.nested_demands {
                let child = self.sequence_index.get(&demand.sequence_id).copied().ok_or(
                    PreparedVisualRangeClosureError::MissingNestedSequence {
                        parent_sequence_id: sequence.id,
                        nested_sequence_id: demand.sequence_id,
                    },
                )?;
                self.visit(child, demand.range, depth.saturating_add(1))?;
            }
            if self.strict_auxiliary {
                let dependencies =
                    program.auxiliary_range_dependencies(first, last).map_err(|error| {
                        PreparedVisualRangeClosureError::Dependency {
                            sequence_id: sequence.id,
                            reason: error.to_string(),
                        }
                    })?;
                for dependency in dependencies {
                    self.visit_auxiliary(sequence, &program, dependency, (first, last), depth)?;
                }
            }
            Ok(())
        })();
        self.active_path.pop();
        result
    }

    /// A stage may request arbitrary shutter times. Pin complete child
    /// programs, but only for pictures actually referenced before this stage.
    /// A Clip reference includes the source Clip's complete effects. It must
    /// move strictly earlier in the same prepared schedule.
    fn visit_stage_input(
        &mut self,
        sequence: &Sequence,
        input: &PreparedClipEffectInputSample,
    ) -> Result<(), PreparedVisualRangeClosureError> {
        use mondrian_core::timeline_data::ClipContent;
        let invalid = |reason| PreparedVisualRangeClosureError::Dependency {
            sequence_id: sequence.id,
            reason,
        };
        self.active_path.push(sequence.id);
        self.selected_sequence_ids.insert(sequence.id);
        let program = self.programs.resolve(sequence)?;
        let schedule = program.schedule();
        let root = input.sample().placement();
        let mut pending = vec![root];
        let mut seen = std::collections::HashSet::new();
        let mut nested = BTreeSet::new();
        let mut pictures = crate::PreparedVisualRangeReachability::default();
        while let Some(placement) = pending.pop() {
            if !seen.insert(placement.clip_id) {
                continue;
            }
            let content = schedule.clip_content(placement).map_err(|e| invalid(e.to_string()))?;
            crate::prepared_visual_program::record_range_source(content, &mut pictures)
                .map_err(|e| invalid(e.to_string()))?;
            match content {
                ClipContent::NestedSequence { sequence_id, .. } => {
                    nested.insert(*sequence_id);
                }
                ClipContent::BasicTitle { title } => {
                    for line in title
                        .metadata_lines()
                        .map_err(|e| invalid(e.to_string()))?
                        .into_iter()
                        .flatten()
                    {
                        if line.enabled
                            && line.field == mondrian_core::TitleMetadataField::SoundTimecode
                        {
                            self.sound_timecode_components
                                .extend(schedule.sound_timecode_dependencies(line.track_id, None));
                        }
                    }
                }
                _ => {}
            }
            let mut references = Vec::new();
            if placement == root {
                input
                    .visit_stack_input_sources(|source| references.push(source))
                    .map_err(|e| invalid(e.to_string()))?;
            } else {
                program
                    .clip_effect_program(placement)
                    .map_err(|e| invalid(e.to_string()))?
                    .visit_authored_visual_sources(|source| references.push(source))
                    .map_err(|e| invalid(e.to_string()))?;
            }
            for source in references {
                match source {
                    VisualSourceReference::Asset { asset_id, .. } => {
                        self.media_asset_ids.insert(asset_id);
                    }
                    VisualSourceReference::Clip { clip_id, .. } => {
                        let proof = schedule
                            .admit_auxiliary_clip(placement, clip_id)
                            .map_err(|e| invalid(e.to_string()))?;
                        pending.push(proof.placement());
                    }
                    VisualSourceReference::Sequence { sequence_id, .. } => {
                        nested.insert(sequence_id);
                    }
                    VisualSourceReference::Unbound => {}
                }
            }
        }
        self.media_asset_ids.extend(pictures.media_asset_ids);
        self.basic_title_font_queries.extend(pictures.basic_title_font_queries);
        for sequence_id in nested {
            let child = self.sequence_index.get(&sequence_id).copied().ok_or(
                PreparedVisualRangeClosureError::MissingAuxiliarySequence {
                    parent_sequence_id: sequence.id,
                    sequence_id,
                },
            )?;
            self.visit(child, PreparedVisualNestedRange::WholeSequence, 1)?;
        }
        self.active_path.pop();
        Ok(())
    }

    fn visit_auxiliary(
        &mut self,
        sequence: &Sequence,
        program: &PreparedVisualProgram,
        dependency: PreparedAuxiliaryRangeDependency,
        authorized: (TimelineTime, TimelineTime),
        depth: usize,
    ) -> Result<(), PreparedVisualRangeClosureError> {
        let invalid = |reason| PreparedVisualRangeClosureError::Dependency {
            sequence_id: sequence.id,
            reason,
        };
        let consumer = (dependency.first, dependency.last);
        match dependency.reference {
            VisualSourceReference::Asset { asset_id, .. } => {
                self.media_asset_ids.insert(asset_id);
            }
            VisualSourceReference::Clip { clip_id, retime } => {
                let schedule = program.schedule();
                use mondrian_timeline::visual_schedule::AuxiliaryClipAdmissionError as ClipError;
                let proof = match dependency.placement {
                    Some(placement) => schedule.admit_auxiliary_clip(placement, clip_id),
                    None => schedule.admit_auxiliary_clip_for_grade(clip_id),
                };
                let proof = match proof {
                    Ok(proof) => proof,
                    // Preview projects these three recorder-proven absences at
                    // the consumer. Strict programs still reject every failure.
                    Err(
                        ClipError::Unavailable { .. }
                        | ClipError::NotEarlier { .. }
                        | ClipError::NotIndependent { .. },
                    ) if program.auxiliary_preview_enabled() => return Ok(()),
                    Err(error) => return Err(invalid(error.to_string())),
                };
                if let Some((first, last)) =
                    project_auxiliary_window(retime, consumer, proof.available())
                        .map_err(|error| invalid(error.to_string()))?
                {
                    let rate = sequence.settings.frame_rate;
                    let source_first = proof
                        .sample_time(first, rate)
                        .map_err(|error| invalid(error.to_string()))?;
                    let source_last = proof
                        .sample_time(last, rate)
                        .map_err(|error| invalid(error.to_string()))?;
                    if source_first < authorized.0 || source_last > authorized.1 {
                        return Err(PreparedVisualRangeClosureError::AuxiliaryClipOutsideRange {
                            sequence_id: sequence.id,
                            clip_id,
                            first: authorized.0,
                            last: authorized.1,
                            source_first,
                            source_last,
                        });
                    }
                }
            }
            VisualSourceReference::Sequence { sequence_id, retime } => {
                let Some(child) = self.sequence_index.get(&sequence_id).copied() else {
                    if program.auxiliary_preview_enabled() {
                        return Ok(());
                    }
                    return Err(PreparedVisualRangeClosureError::MissingAuxiliarySequence {
                        parent_sequence_id: sequence.id,
                        sequence_id,
                    });
                };
                let duration =
                    child.total_duration().map_err(|error| invalid(error.to_string()))?;
                let available = TimelineTimeRange::new(TimelineTime::ZERO, duration)
                    .map_err(|error| invalid(error.to_string()))?;
                if let Some((first, last)) = project_auxiliary_window(retime, consumer, available)
                    .map_err(|error| invalid(error.to_string()))?
                {
                    let bounds = |target: SourceSampleTarget| {
                        let position =
                            crate::prepared_visual_frame_closure::auxiliary_sequence_position(
                                target, child,
                            )
                            .map_err(invalid)?;
                        TimelineTime::from_frame_position(position)
                            .map_err(|error| invalid(error.to_string()))
                    };
                    self.visit(
                        child,
                        PreparedVisualNestedRange::Bounded {
                            first: bounds(first)?,
                            last: bounds(last)?,
                        },
                        depth.saturating_add(1),
                    )?;
                } else {
                    // Transparent still needs an immutable source identity and
                    // its execution-grid contract, though no child pixels run.
                    self.programs.resolve(child)?;
                    self.selected_sequence_ids.insert(sequence_id);
                }
            }
            VisualSourceReference::Unbound => {}
        }
        Ok(())
    }
}

fn project_auxiliary_window(
    retime: VisualSourceRetime,
    (first, last): (TimelineTime, TimelineTime),
    available: TimelineTimeRange,
) -> Result<Option<(SourceSampleTarget, SourceSampleTarget)>, VisualSourceTimeError> {
    let first = retime.sample(first, available)?;
    let last = retime.sample(last, available)?;
    if retime.mode != VisualSourceBoundary::Transparent {
        return Ok(first.source_sample.zip(last.source_sample));
    }
    // Both endpoints can be transparent even though a contiguous interval
    // between them intersects the source.
    let first_time = first.requested_time.max(available.start);
    let end = available.end()?;
    if first_time >= end || last.requested_time < first_time {
        return Ok(None);
    }
    let last = if last.requested_time < end {
        SourceSampleTarget::covering(last.requested_time)
    } else {
        SourceSampleTarget::strict_predecessor(end)
    };
    Ok(Some((SourceSampleTarget::covering(first_time), last)))
}

fn visual_range_bounds(
    sequence: &Sequence,
    range: PreparedVisualNestedRange,
) -> Result<(TimelineTime, TimelineTime), PreparedVisualRangeClosureError> {
    match range {
        PreparedVisualNestedRange::Bounded { first, last } => Ok((first, last)),
        PreparedVisualNestedRange::WholeSequence => Ok((
            TimelineTime::ZERO,
            sequence
                .total_duration()
                .map_err(|error| PreparedVisualRangeClosureError::Range {
                    sequence_id: sequence.id,
                    reason: error.to_string(),
                })?,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::{BasicTitleFontStyle, Color, Rational, TimelineTimeRange};
    use mondrian_timeline::{Clip, Track, VideoTransition};

    fn tt(frame: i64, rate: Rational) -> TimelineTime {
        TimelineTime::from_frame_position(FramePosition::new(frame, rate)).expect("test time")
    }

    fn prepare(sequence: &Sequence) -> Result<Arc<PreparedVisualProgram>, String> {
        for _ in 0..32 {
            match PreparedVisualProgram::prepare(sequence) {
                Ok(program) => return Ok(Arc::new(program)),
                Err(crate::PreparedVisualProgramError::EffectRegistryChanged { .. }) => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        Err("Effect registry did not stabilize during test".to_owned())
    }

    fn stable_range_closure(
        root: &Sequence,
        sequences: &[Sequence],
        range: PreparedVisualNestedRange,
    ) -> PreparedVisualRangeClosure {
        for _ in 0..64 {
            match prepare_visual_range_closure(root, sequences, range, prepare) {
                Ok(closure) => return closure,
                Err(PreparedVisualRangeClosureError::EffectRegistryRevisionMismatch { .. }) => {}
                Err(error) => panic!("range closure: {error}"),
            }
        }
        panic!("Effect registry did not stabilize during range-closure test")
    }

    fn stable_next_media_frame(
        root: &Sequence,
        sequences: &[Sequence],
        after: i64,
        horizon: i64,
    ) -> Option<i64> {
        for _ in 0..64 {
            match next_prepared_visual_media_demand_frame(root, sequences, after, horizon, prepare)
            {
                Ok(frame) => return frame,
                Err(PreparedVisualRangeClosureError::EffectRegistryRevisionMismatch { .. }) => {}
                Err(error) => panic!("media activation: {error}"),
            }
        }
        panic!("Effect registry did not stabilize during media-activation test")
    }

    fn stable_next_new_asset_frame(
        root: &Sequence,
        sequences: &[Sequence],
        after: i64,
        horizon: i64,
        current_asset_ids: &BTreeSet<AssetId>,
    ) -> Option<i64> {
        for _ in 0..64 {
            match next_bound_prepared_visual_new_asset_frame(
                root,
                sequences,
                after,
                horizon,
                current_asset_ids,
                |sequence| {
                    let program = prepare(sequence)?;
                    PreparedVisualProgramBinding::checked(sequence, program)
                        .map_err(|error| error.to_string())
                },
            ) {
                Ok(frame) => return frame,
                Err(PreparedVisualRangeClosureError::EffectRegistryRevisionMismatch { .. }) => {}
                Err(error) => panic!("new media Asset activation: {error}"),
            }
        }
        panic!("Effect registry did not stabilize during new-Asset activation test")
    }

    #[test]
    fn occupied_windows_keep_nested_placements_and_selected_blank_on_the_root_grid() {
        let mut root = Sequence::new("sparse root");
        let mut child = Sequence::new("offset child");
        let rate = root.time_base();
        let t = |frame| tt(frame, rate);
        child.video_tracks[0]
            .add_clip(Clip::new_solid_color(AssetId::new(), Color::BLACK, t(0), t(8)).unwrap())
            .unwrap();
        root.video_tracks[0]
            .add_clip(Clip::new_nested_sequence(child.id, t(36_000), t(4), None).unwrap())
            .unwrap();
        let mut disabled =
            Clip::new_solid_color(AssetId::new(), Color::BLACK, t(100), t(400)).unwrap();
        disabled.is_disabled = true;
        root.video_tracks[0].add_clip(disabled).unwrap();
        let range = stable_range_closure(
            &root,
            &[child],
            PreparedVisualNestedRange::Bounded { first: t(0), last: t(50_000) },
        );
        assert_eq!(
            range.occupied_frame_windows(FramePosition::new(200, rate)).unwrap(),
            [200..=200, 36_000..=36_004]
        );
        assert!(range.occupied_frame_windows(FramePosition::new(50_001, rate)).is_err());
    }

    fn prepare_export_frame(
        closure: &PreparedVisualRangeClosure,
        root: &Sequence,
        selected: FramePosition,
    ) -> PreparedVisualFrameClosure<()> {
        let mut scratch = crate::TimelineCompositeScratch::default();
        let resolution = root.settings.resolution;
        let color = root
            .settings
            .root_program_color_context(&mondrian_core::ProjectColorEnvironment::default())
            .unwrap();
        closure
            .prepare_frame(
                selected,
                resolution,
                color,
                PreparedVisualChildCanvasPolicy::Authored,
                |program, position, resolution, _, _| {
                    assert!(Arc::ptr_eq(
                        program,
                        closure.program(program.sequence_id()).unwrap()
                    ));
                    let extent = mondrian_effects::EffectFrameExtent::new(
                        resolution.width,
                        resolution.height,
                    );
                    scratch
                        .prepare_timeline_frame_execution(
                            program,
                            crate::TimelineFrameExecutionRequest::new(
                                crate::TimelineEvaluationRequest::export(position),
                                1,
                                mondrian_effects::EffectExecutionContinuity::Discontinuous,
                                extent,
                                extent.full_frame_roi(),
                                mondrian_core::ExecutionCancellationToken::new(),
                            ),
                        )
                        .map(|frame| PreparedVisualFrameEvaluation::new(frame, ()))
                        .map_err(|error| error.to_string())
                },
            )
            .unwrap()
    }

    #[test]
    fn timewarp_range_closure_keeps_exact_upstream_and_downstream_assets_for_export() {
        use mondrian_core::{PropertyValue, VisualSourceReference};
        use mondrian_effects::{EffectNode, EffectNodeExt, EffectType};
        let mut child = Sequence::new("Maps");
        let base = child.time_base();
        let assets = [AssetId::new(), AssetId::new(), AssetId::new()];
        for (frame, id) in [3, 4, 20].into_iter().zip(assets) {
            child.video_tracks[0]
                .add_clip(Clip::new(id, tt(frame, base), tt(1, base)).unwrap())
                .unwrap();
        }
        let mut root = Sequence::new("Selected export");
        let main = AssetId::new();
        let mut clip = Clip::new(main, tt(0, base), tt(24, base)).unwrap();
        let mut overlay = Sequence::new("Post-warp map");
        let current = AssetId::new();
        overlay.video_tracks[0]
            .add_clip(Clip::new(current, tt(20, base), tt(1, base)).unwrap())
            .unwrap();
        let add_matte = |clip: &mut Clip, sequence_id| {
            let mut matte = EffectNode::with_defaults(EffectType::SetMatte);
            matte
                .set_static_value_by_parameter(
                    &EffectType::SetMatte.parameter_id("matte_source").unwrap(),
                    PropertyValue::VisualSource(VisualSourceReference::Sequence {
                        sequence_id,
                        retime: Default::default(),
                    }),
                )
                .unwrap();
            clip.add_effect_node(matte);
        };
        add_matte(&mut clip, child.id);
        let mut warp = EffectNode::with_defaults(EffectType::Timewarp);
        for (key, value) in [
            ("method", PropertyValue::Enum("pixel_motion".into())),
            ("adjust_by", PropertyValue::Enum("source_frame".into())),
            ("source_frame", PropertyValue::Float(3.5)),
        ] {
            warp.set_static_value_by_parameter(
                &EffectType::Timewarp.parameter_id(key).unwrap(),
                value,
            )
            .unwrap();
        }
        clip.add_effect_node(warp);
        add_matte(&mut clip, overlay.id);
        root.video_tracks[0].add_clip(clip).unwrap();
        let selected = tt(20, base);
        let (upstream, downstream) = (child.id, overlay.id);
        let closure = stable_range_closure(
            &root,
            &[child, overlay],
            PreparedVisualNestedRange::Bounded { first: selected, last: selected },
        );
        assert_eq!(
            closure.media_asset_ids(),
            &BTreeSet::from([main, assets[0], assets[1], current])
        );

        // This is the Export frame plan before the decoder provides a
        // raster. Neither source nor pre-warp map may request frame 20.
        let frame = prepare_export_frame(&closure, &root, FramePosition::new(20, base));
        let owner = frame.node(frame.root()).unwrap();
        let [media] = owner.evaluation().temporal_media_inputs() else {
            panic!("expected exactly one temporal media producer");
        };
        let mut source_times = media.source_samples().map(|(time, _)| time).collect::<Vec<_>>();
        source_times.sort();
        assert_eq!(source_times, [tt(3, base), tt(4, base)]);
        assert_eq!(owner.auxiliary_visual_sources().len(), 3);
        let mut children = frame
            .nodes()
            .iter()
            .filter(|node| node.sequence_id() != root.id)
            .map(|node| (node.sequence_id(), node.frame()))
            .collect::<Vec<_>>();
        children.sort_by_key(|(_, frame)| *frame);
        assert_eq!(children, [(upstream, 3), (upstream, 4), (downstream, 20)]);
    }

    #[test]
    fn range_closure_collects_only_selected_nested_media_and_programs() {
        let mut child = Sequence::new("child");
        child.video_tracks.clear();
        let rate = child.time_base();
        let selected_asset = AssetId::new();
        let mut child_track = Track::new_video("child V1");
        child_track
            .add_clip(Clip::new(selected_asset, tt(6, rate), tt(4, rate)).expect("child media"))
            .expect("add child media");
        child.video_tracks.push(child_track);

        let mut root = Sequence::new("root");
        root.video_tracks.clear();
        let mut root_track = Track::new_video("root V1");
        root_track
            .add_clip(
                Clip::new_nested_sequence(
                    child.id,
                    TimelineTime::ZERO,
                    tt(20, rate),
                    Some("child".to_owned()),
                )
                .expect("nested"),
            )
            .expect("add nested");
        root_track
            .add_clip(
                Clip::new_basic_title(
                    "selected title",
                    "Mondrian Test Face",
                    tt(2, rate),
                    tt(3, rate),
                )
                .expect("title"),
            )
            .expect("add title");
        let off_range_asset = AssetId::new();
        root_track
            .add_clip(
                Clip::new(off_range_asset, tt(40, rate), tt(5, rate)).expect("off-range media"),
            )
            .expect("add off-range");
        root.video_tracks.push(root_track);

        let closure = stable_range_closure(
            &root,
            &[child.clone()],
            PreparedVisualNestedRange::Bounded { first: TimelineTime::ZERO, last: tt(20, rate) },
        );

        assert_eq!(closure.sequence_ids(), &BTreeSet::from([root.id, child.id]));
        assert_eq!(closure.media_asset_ids(), &BTreeSet::from([selected_asset]));
        assert!(closure.program(root.id).is_some());
        assert!(closure.program(child.id).is_some());
        assert!(!closure.media_asset_ids().contains(&off_range_asset));
        assert_eq!(
            closure.basic_title_font_queries(),
            &BTreeSet::from([BasicTitleFontQuery {
                family: "Mondrian Test Face".to_owned(),
                weight: 400,
                style: BasicTitleFontStyle::Normal,
            }])
        );

        let prepared = prepare_export_frame(&closure, &root, FramePosition::new(6, rate));
        let [root_node, child_node] = prepared.nodes() else {
            panic!("expected the root and its selected child");
        };
        assert_eq!(root_node.sequence_id(), root.id);
        assert_eq!(child_node.sequence_id(), child.id);
        assert_eq!(child_node.frame(), 6);
        assert!(
            child_node.evaluation().plan().elements.iter().any(|element| matches!(
                element,
                crate::TimelineRenderPlanElement::Media(media) if media.asset_id == selected_asset
            ))
        );

        let error = closure
            .prepare_frame::<()>(
                FramePosition::new(40, rate),
                root.settings.resolution,
                root_node.color_context().clone(),
                PreparedVisualChildCanvasPolicy::Authored,
                |_, _, _, _, _| panic!("outside-range sample entered the evaluator"),
            )
            .unwrap_err();
        assert!(matches!(
            error,
            PreparedVisualFrameClosureError::Evaluation { frame: 40, .. }
        ));
    }

    #[test]
    fn next_media_frame_projects_through_a_nested_blank_leader() {
        let mut child = Sequence::new("child with leader");
        child.video_tracks.clear();
        let rate = child.time_base();
        let asset_id = AssetId::new();
        let mut child_track = Track::new_video("child V1");
        child_track
            .add_clip(Clip::new(asset_id, tt(12, rate), tt(5, rate)).expect("child media"))
            .expect("add child media");
        child.video_tracks.push(child_track);

        let mut root = Sequence::new("root");
        root.video_tracks.clear();
        let mut track = Track::new_video("V1");
        track
            .add_clip(
                Clip::new_nested_sequence(
                    child.id,
                    TimelineTime::ZERO,
                    tt(30, rate),
                    Some("child".to_owned()),
                )
                .expect("nested"),
            )
            .expect("add nested");
        root.video_tracks.push(track);

        assert_eq!(stable_next_media_frame(&root, &[child], 0, 20), Some(12));
    }

    #[test]
    fn next_media_frame_observes_transition_endpoint_activation() {
        let mut sequence = Sequence::new("transition activation");
        sequence.video_tracks.clear();
        let rate = sequence.time_base();
        let mut track = Track::new_video("V1");
        let left = Clip::new_solid_color(
            AssetId::new(),
            Color::BLACK,
            TimelineTime::ZERO,
            tt(10, rate),
        )
        .expect("left");
        let left_id = left.id;
        let right = Clip::new(AssetId::new(), tt(10, rate), tt(10, rate)).expect("right media");
        let right_id = right.id;
        track.add_clip(left).expect("add left");
        track.add_clip(right).expect("add right");
        sequence.video_tracks.push(track);
        sequence.video_transitions.push(VideoTransition::cross_dissolve(
            left_id,
            right_id,
            TimelineTimeRange::new(tt(8, rate), tt(4, rate)).expect("transition range"),
        ));

        assert_eq!(stable_next_media_frame(&sequence, &[], 0, 20), Some(8));
    }

    #[test]
    fn next_new_asset_frame_skips_the_current_asset_and_finds_the_exact_cut() {
        let mut sequence = Sequence::new("alternating media");
        sequence.video_tracks.clear();
        let rate = sequence.time_base();
        let current_asset = AssetId::new();
        let next_asset = AssetId::new();
        let mut track = Track::new_video("V1");
        track
            .add_clip(
                Clip::new(current_asset, TimelineTime::ZERO, tt(48, rate)).expect("current media"),
            )
            .expect("add current media");
        track
            .add_clip(Clip::new(next_asset, tt(48, rate), tt(48, rate)).expect("next media"))
            .expect("add next media");
        sequence.video_tracks.push(track);

        assert_eq!(
            stable_next_new_asset_frame(&sequence, &[], 5, 95, &BTreeSet::from([current_asset]),),
            Some(48)
        );
        assert_eq!(
            stable_next_new_asset_frame(&sequence, &[], 5, 47, &BTreeSet::from([current_asset]),),
            None,
            "the current Asset alone cannot fabricate a cold transition"
        );
    }

    #[test]
    fn frozen_program_cannot_authorize_changed_same_revision_content() {
        let mut original = Sequence::new("original");
        original.video_tracks.clear();
        original.video_tracks.push(Track::new_video("V1"));
        let frozen = Arc::new(prepare(&original).expect("frozen Program"));

        let mut changed = original.clone();
        changed.video_tracks[0].is_visible = false;
        assert_eq!(changed.revision, original.revision);
        let error = prepare_visual_range_closure(
            &changed,
            &[],
            PreparedVisualNestedRange::WholeSequence,
            |_| Ok(Arc::clone(&frozen)),
        )
        .expect_err("same metadata cannot replace author fingerprint");

        assert!(matches!(
            error,
            PreparedVisualRangeClosureError::Program { reason, .. }
                if reason.contains("fingerprint")
        ));
    }
}
