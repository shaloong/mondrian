//! Revision-bound visual execution preparation.
//!
//! [`PreparedVisualSchedule`] owns placement indexing. This Module adds the
//! resource-bound Effect programs required to lower those selected placements
//! without resolving definitions, parsing LUTs, or compiling static graph
//! topology on every frame. It does not own Preview/Export scheduling, media
//! decode, GPU residency, or nested-Sequence recursion.

use crate::basic_title::BasicTitleFontQuery;
use mondrian_core::timeline_data::{
    ClipContent, FlatActiveClip, FlatVisualItem, RenderPlanSource, TimelineClipEndpointContext,
    TimelineClipExecutionRef,
};
use mondrian_core::{
    AssetId, AuthoringList, ClipId, ColorEngine, FramePosition, FrameRounding, GradeDefinitionId,
    GradeGraphNodeId, MondrianError, Rational, Resolution, Result, SequenceId, SequenceRevision,
    TimelineTime, VideoTransitionId, VisualSourceRetime,
};
use mondrian_effects::stabilization::StabilizationRecord;
use mondrian_effects::{
    effect_definition, effect_registry_revision, CompiledEffectGraph, EffectExecutionEnvelope,
    EffectExecutionSession, EffectFrameContext, EffectGraphBuildError,
    EffectImageInputNominalRange, EffectPreparationContext, EffectProcessorInputClock,
    EffectProcessorSharedInput, EffectProjectGeometry, EffectStageOrigin,
    EffectTemporalExecutionRequest, EffectTemporalSpan, EffectVisualSourceWindow,
    LutPreparationCache, LutPreparationCacheConfig, PreparedEffectImageInputs,
    PreparedEffectProgram, PreparedEffectTemporalExecution, PreparedGradeGraph,
};
use mondrian_timeline::scene_light::{SceneLight, SceneLightSample};
use mondrian_timeline::visual_schedule::PreparedAuxiliaryClipSample;
use mondrian_timeline::{Clip, EffectImageInputSource, PreparedVisualSchedule, Sequence};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

mod transitions;
use transitions::PreparedVisualTransition;
pub use transitions::TimelineRegisteredTransitionPlan;

/// Default number of immutable Sequence execution programs retained by one
/// Preview or Export consumer.
pub const DEFAULT_PREPARED_VISUAL_PROGRAM_CACHE_CAPACITY: usize = 64;
/// Default conservative logical bytes retained by one visual-program cache.
pub const DEFAULT_PREPARED_VISUAL_PROGRAM_CACHE_BYTES: usize = 64 * 1024 * 1024;
const MAX_VISUAL_DEFINITION_BIND_RETRIES: usize = 32;

/// Scope of one authored grade assignment in the visual program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PreparedGradeAssignmentScope {
    /// Grade applied before a group's clips.
    GroupPreClip,
    /// Grade assigned directly to a clip.
    Clip,
    /// Grade applied after a group's clips.
    GroupPostClip,
    /// Grade assigned to the timeline output.
    Timeline,
}

/// Authored consumer location validated against a compiled stage's owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PreparedAuxiliaryConsumerLocation {
    /// Effect in the owning clip's effect stack.
    ClipEffect,
    /// Node in one specific grade assignment.
    Grade {
        /// Assignment in this placement's processing order.
        scope: PreparedGradeAssignmentScope,
        /// Sequence-owned shared definition.
        definition: GradeDefinitionId,
        /// Node that owns the effect in the active grade graph.
        node: GradeGraphNodeId,
    },
}

#[derive(Debug, Clone, Copy)]
struct ClipGradeAssignments {
    pre: Option<GradeDefinitionId>,
    clip: Option<GradeDefinitionId>,
    post: Option<GradeDefinitionId>,
}

impl ClipGradeAssignments {
    fn after(self) -> impl Iterator<Item = (PreparedGradeAssignmentScope, GradeDefinitionId)> {
        [
            (PreparedGradeAssignmentScope::Clip, self.clip),
            (PreparedGradeAssignmentScope::GroupPostClip, self.post),
        ]
        .into_iter()
        .filter_map(|(scope, id)| Some((scope, id?)))
    }
}

type PreparedClipGradeSegments = (
    Vec<PreparedGradeGraph>,
    Vec<PreparedGradeGraph>,
    ClipGradeAssignments,
);
type PreparedGradeBlocker = (Arc<str>, PreparedVisualBlockerRetry);

fn prepare_clip_image_inputs(
    schedule: &PreparedVisualSchedule,
    clip: &Clip,
    previous: Option<&PreparedEffectProgram>,
    range: mondrian_core::TimelineTimeRange,
) -> std::result::Result<Vec<PreparedEffectImageInputs>, EffectGraphBuildError> {
    clip.effects
        .iter()
        .filter(|effect| effect.is_enabled)
        .filter_map(|effect| clip.image_inputs_for_effect(effect.id).map(|inputs| (effect, inputs)))
        .map(|(effect, inputs)| {
            let definition = effect_definition(&effect.effect_type).ok_or_else(|| {
                EffectGraphBuildError::DefinitionUnavailable {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                }
            })?;
            let ports = inputs
                .iter()
                .map(|input| {
                    let nominal_range = match input.source {
                        EffectImageInputSource::Upstream => range,
                        EffectImageInputSource::ClipImage { clip_id } => schedule
                            .clip_image_nominal_range(clip.id, clip_id)
                            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                                effect_key: effect.effect_type.key(),
                                effect_id: effect.id,
                                reason: error.to_string(),
                            })?,
                    };
                    Ok(mondrian_effects::EffectImageInputPort {
                        name: input.port.clone(),
                        nominal_range: EffectImageInputNominalRange::Finite(nominal_range),
                    })
                })
                .collect::<std::result::Result<Vec<_>, EffectGraphBuildError>>()?;
            definition.prepare_image_inputs(
                effect,
                &ports,
                EffectProcessorInputClock::Clip,
                previous.and_then(|program| program.image_input_layout(effect.id)),
            )
        })
        .collect()
}

fn matches_clip_image_ranges(
    schedule: &PreparedVisualSchedule,
    clip: &Clip,
    program: &PreparedEffectProgram,
) -> bool {
    clip.effects.iter().filter(|effect| effect.is_enabled).all(|effect| {
        clip.image_inputs_for_effect(effect.id).into_iter().flatten().all(|input| {
            let EffectImageInputSource::ClipImage { clip_id } = input.source else {
                return true;
            };
            let Ok(range) = schedule.clip_image_nominal_range(clip.id, clip_id) else {
                return false;
            };
            program.image_input_layout(effect.id).is_some_and(|layout| {
                layout.ports().iter().any(|port| {
                    port.name == input.port
                        && port.nominal_range == EffectImageInputNominalRange::Finite(range)
                })
            })
        })
    })
}

fn prepared_clip_grade_segments(
    sequence: &Sequence,
    clip: &Clip,
    grades: &HashMap<GradeDefinitionId, PreparedSharedGrade>,
) -> std::result::Result<PreparedClipGradeSegments, PreparedGradeBlocker> {
    let group = clip
        .grade_group
        .and_then(|id| sequence.grade_groups.iter().find(|group| group.id == id));
    let assignments = ClipGradeAssignments {
        pre: group.and_then(|group| group.pre_clip_grade),
        clip: clip.grade,
        post: group.and_then(|group| group.post_clip_grade),
    };
    let resolve = |id| match grades.get(&id) {
        Some(PreparedSharedGrade::Ready(grade)) => Ok(grade.clone()),
        Some(PreparedSharedGrade::Blocked { reason, retry }) => Err((Arc::clone(reason), *retry)),
        None => Err((
            Arc::from(format!("missing grade definition {id}")),
            PreparedVisualBlockerRetry::AuthorOrDefinitionChange,
        )),
    };
    Ok((
        assignments
            .pre
            .into_iter()
            .map(resolve)
            .collect::<std::result::Result<Vec<_>, _>>()?,
        assignments
            .after()
            .map(|(_, id)| resolve(id))
            .collect::<std::result::Result<Vec<_>, _>>()?,
        assignments,
    ))
}

fn validate_clip_analysis_records(
    clip: &Clip,
    rate: mondrian_core::Rational,
) -> std::result::Result<Option<Arc<crate::clip_motion::AnalysisEvidence>>, String> {
    use crate::{
        clip_motion::{AnalysisEvidence, ClipAnalysisRecord},
        point_tracking::PointTrackRecord,
    };
    use mondrian_effects::{
        tracking::{motion::MotionRequest, trajectories::TrackRequest},
        EffectType,
    };
    let mut proof = None;
    // A source PlanarTracker never draws. Only transfer needs its current
    // source schedule. Baked meshes have no source dependency.
    for effect in clip.effects.iter().filter(|effect| effect.is_enabled) {
        if effect.effect_type == EffectType::CameraTracker
            && !mondrian_effects::tracking::camera::CameraRequest::render_points(effect)
                .map_err(|e| e.to_string())?
        {
            continue;
        }
        let evidence = match effect.effect_type {
            EffectType::CameraTracker
            | EffectType::RollingShutterRepair
            | EffectType::SphericalStabilizer
            | EffectType::AutoReframe => {
                let Some(record) =
                    ClipAnalysisRecord::from_effect(effect).map_err(|e| e.to_string())?
                else {
                    continue;
                };
                let request = MotionRequest::from_effect(effect).map_err(|e| e.to_string())?;
                record
                    .validate_clip(clip, rate, &request)
                    .map_err(|e| format!("motion analysis effect {}: {e}", effect.id))?;
                record.replay_evidence()
            }
            EffectType::PointTracker
                if TrackRequest::show_tracks(effect).map_err(|e| e.to_string())? =>
            {
                let Some(record) =
                    PointTrackRecord::from_effect(effect).map_err(|e| e.to_string())?
                else {
                    continue;
                };
                let request = TrackRequest::from_effect(effect).map_err(|e| e.to_string())?;
                record
                    .validate_clip(clip, rate, &request)
                    .map_err(|e| format!("point tracking effect {}: {e}", effect.id))?;
                record.replay_evidence()
            }
            _ => continue,
        };
        AnalysisEvidence::merge(&mut proof, evidence)
            .map_err(|e| format!("conflicting clip analysis effect {}: {e}", effect.id))?;
    }
    for effect in clip.effects.iter().filter(|effect| {
        effect.is_enabled && effect.effect_type == mondrian_effects::EffectType::Stabilizer
    }) {
        let Some(record) =
            StabilizationRecord::from_effect(effect).map_err(|error| error.to_string())?
        else {
            continue;
        };
        crate::stabilization::stabilization_analysis_for_clip(
            &record,
            clip,
            record.source(),
            record.settings(),
            rate,
        )
        .map_err(|error| format!("stabilization effect {}: {error}", effect.id))?;
        AnalysisEvidence::merge(&mut proof, AnalysisEvidence::stabilization(&record))
            .map_err(|e| format!("conflicting stabilization effect {}: {e}", effect.id))?;
    }
    Ok(proof.map(Arc::new))
}

fn hierarchical_clip_author_fingerprint(
    sequence: &Sequence,
    clip: &Clip,
    working_color_space: mondrian_core::WorkingColorSpace,
) -> std::result::Result<[u8; 32], String> {
    let group = clip
        .grade_group
        .and_then(|id| sequence.grade_groups.iter().find(|group| group.id == id));
    let definition_ids = group
        .into_iter()
        .filter_map(|group| group.pre_clip_grade)
        .chain(clip.grade)
        .chain(group.into_iter().filter_map(|group| group.post_clip_grade))
        .collect::<Vec<_>>();
    let definitions = definition_ids
        .iter()
        .filter_map(|id| sequence.grade_definition(*id))
        .collect::<Vec<_>>();
    let canonical = serde_json::to_vec(&(
        &clip.effects,
        &clip.effect_image_inputs,
        &clip.masks,
        clip.grade,
        clip.grade_group,
        group,
        definitions,
        working_color_space,
    ))
    .map_err(|error| error.to_string())?;
    let mut hasher = Sha256::new();
    hasher.update(b"mondrian.hierarchical-clip-author-fingerprint.v1");
    hasher.update((canonical.len() as u64).to_le_bytes());
    hasher.update(canonical);
    Ok(hasher.finalize().into())
}

pub(crate) fn visual_frame_seed(sequence_time: TimelineTime, time_base: Rational) -> i64 {
    let frame_rate = Rational::new(time_base.den, time_base.num);
    if let Ok(position) = sequence_time.to_frame_position(frame_rate, FrameRounding::Nearest)
        && TimelineTime::from_frame_position(position).ok() == Some(sequence_time)
    {
        return position.frame;
    }
    let mut hasher = Sha256::new();
    hasher.update(b"mondrian.visual-off-grid-frame-seed.v1");
    hasher.update(sequence_time.numerator().to_le_bytes());
    hasher.update(sequence_time.denominator().to_le_bytes());
    // Preserve the existing off-grid identity; only frame-grid conversion
    // needs the reciprocal rate rather than seconds-per-frame.
    hasher.update(time_base.num.to_le_bytes());
    hasher.update(time_base.den.to_le_bytes());
    let digest = hasher.finalize();
    i64::from_le_bytes([
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
    ])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PreparedVisualProgramKey {
    sequence_id: SequenceId,
    sequence_revision: SequenceRevision,
    effect_registry_revision: u64,
    visual_author_fingerprint: [u8; 32],
    color_engine_identity: [u8; 32],
    auxiliary_preview: bool,
    auxiliary_source_view: [u8; 32],
}

/// Process-local identity of one validated, immutable Project author snapshot.
///
/// The App constructs this value from its monotonic author generation after
/// rotating the owning cache at every Authoring Session change. Reusing an
/// identity for mutated author state violates the authoring-session contract;
/// raw or deserialized Sequences must use the checked visual-program
/// Interfaces instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PreparedVisualAuthorSnapshotIdentity {
    author_generation: u64,
}

impl PreparedVisualAuthorSnapshotIdentity {
    /// Bind one exact validated authoring generation.
    pub const fn new(author_generation: u64) -> Self {
        Self { author_generation }
    }

    /// Monotonic author generation captured with the snapshot.
    pub const fn author_generation(self) -> u64 {
        self.author_generation
    }
}

impl PreparedVisualProgramKey {
    fn for_sequence_with_author_fingerprint(
        sequence: &Sequence,
        visual_author_fingerprint: [u8; 32],
        color_engine_identity: [u8; 32],
        auxiliary_preview: bool,
    ) -> Self {
        Self {
            sequence_id: sequence.id,
            sequence_revision: sequence.revision,
            effect_registry_revision: effect_registry_revision(),
            visual_author_fingerprint,
            color_engine_identity,
            auxiliary_preview,
            auxiliary_source_view: [0; 32],
        }
    }
}

/// Failure to encode the versioned conservative visual-author identity.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("Sequence {sequence_id} visual author fingerprint could not be encoded: {reason}")]
pub struct PreparedVisualAuthorFingerprintError {
    /// Sequence whose visual author projection could not be encoded.
    pub sequence_id: SequenceId,
    /// Canonical encoding diagnostic.
    pub reason: String,
}

/// Compute the versioned conservative identity of all Sequence author state
/// that can affect prepared picture execution.
///
/// The projection includes the exact video Track/Clip and Transition
/// containers plus frame geometry, evaluation rate, pixel interpretation,
/// color workflow, authored Preview raster scale, Basic Title safe-area
/// settings, and the ordered scene lights. It deliberately
/// includes complete video Track records so a newly introduced visual field
/// cannot silently evade snapshot validation. It also binds the displayed
/// sequence clock and audio Tracks selected for Sound Timecode titles.
pub fn prepared_visual_author_fingerprint(
    sequence: &Sequence,
) -> std::result::Result<[u8; 32], PreparedVisualAuthorFingerprintError> {
    let canonical = serde_json::to_vec(&(
        sequence.settings.resolution,
        sequence.settings.frame_rate,
        sequence.settings.pixel_aspect_ratio,
        sequence.settings.field_order,
        &sequence.settings.color,
        sequence.settings.preview.resolution_scale,
        sequence.settings.title_safe_margin,
        sequence.settings.timeline_display,
        &sequence.video_tracks,
        sequence.sound_timecode_tracks().collect::<Vec<_>>(),
        &sequence.video_transitions,
        &sequence.grade_definitions,
        &sequence.grade_groups,
        sequence.timeline_grade,
        &sequence.scene_lights,
    ))
    .map_err(|error| PreparedVisualAuthorFingerprintError {
        sequence_id: sequence.id,
        reason: error.to_string(),
    })?;
    let mut hasher = Sha256::new();
    hasher.update(b"mondrian.prepared-visual-author-fingerprint.v6");
    hasher.update((canonical.len() as u64).to_le_bytes());
    hasher.update(canonical);
    // Preserve existing identity for legacy sequences. A long camera solve
    // must not require a second, fully serialized copy of the sample list.
    if !sequence.scene_camera.is_default() {
        struct CameraDigest<'a>(&'a mut Sha256);
        impl std::io::Write for CameraDigest<'_> {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.update(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        hasher.update(b"mondrian.active-camera.v1");
        let mut writer = std::io::BufWriter::new(CameraDigest(&mut hasher));
        serde_json::to_writer(&mut writer, &sequence.scene_camera).map_err(|error| {
            PreparedVisualAuthorFingerprintError {
                sequence_id: sequence.id,
                reason: error.to_string(),
            }
        })?;
        // CameraDigest is infallible. Drop flushes the final buffered bytes.
        drop(writer);
    }
    Ok(hasher.finalize().into())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ScopedPreparedVisualProgramKey {
    scope_generation: u64,
    program: PreparedVisualProgramKey,
}

impl ScopedPreparedVisualProgramKey {
    const fn new(scope_generation: u64, program: PreparedVisualProgramKey) -> Self {
        Self { scope_generation, program }
    }
}

#[derive(Debug, Clone)]
enum PreparedClipEffects {
    Ready {
        analysis: Option<Arc<crate::clip_motion::AnalysisEvidence>>,
        // Index into the frozen schedule. Avoid copying animated properties.
        geometry_prefix_len: usize,
        program: PreparedEffectProgram,
        author_fingerprint: [u8; 32],
        grade_assignments: ClipGradeAssignments,
    },
    Blocked {
        reason: Arc<str>,
        retry: PreparedVisualBlockerRetry,
    },
}

#[derive(Debug, Clone)]
enum PreparedSharedGrade {
    Ready(PreparedGradeGraph),
    Blocked {
        reason: Arc<str>,
        retry: PreparedVisualBlockerRetry,
    },
}

#[derive(Debug, Clone)]
enum PreparedTimelineGrade {
    None,
    Ready(PreparedEffectProgram),
    Blocked {
        reason: Arc<str>,
        retry: PreparedVisualBlockerRetry,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreparedVisualBlockerRetry {
    ExternalChange,
    AuthorOrDefinitionChange,
}

/// One effect-preparation failure retained without blocking unrelated frames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedVisualEffectBlocker {
    /// Clip whose visible execution cannot currently be prepared.
    pub clip_id: ClipId,
    /// Stable diagnostic suitable for Preview unavailability or Export
    /// preflight evidence.
    pub reason: Arc<str>,
}

/// One visual Transition preparation failure retained until its authored
/// interval is reachable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedVisualTransitionBlocker {
    /// Transition whose definition cannot currently execute.
    pub transition_id: VideoTransitionId,
    /// Stable fail-closed diagnostic.
    pub reason: Arc<str>,
}

/// One nested Sequence sample proven reachable from an admitted visual frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PreparedVisualNestedDemand {
    /// Child Sequence selected by the nested Clip.
    pub sequence_id: SequenceId,
    /// Exact child-local time emitted by the canonical Clip source-time map.
    pub source_sample: mondrian_core::SourceSampleTarget,
}

/// Status-only reachability result for one prepared visual frame.
///
/// The result contains no pixels or Effect graph evaluation. Export uses it to
/// preflight exactly the requested root frames and their nested closure before
/// creating an encoder process.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreparedVisualFrameReachability {
    /// Nested Sequence samples required by visible ordinary or Transition
    /// endpoint Clips at this frame.
    pub nested_demands: Vec<PreparedVisualNestedDemand>,
}

/// One child-Sequence dependency window retained by range-level preflight.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PreparedVisualNestedRange {
    /// Inclusive child-local time bounds conservatively reached by the parent
    /// placement and its finite temporal Effect extent.
    Bounded {
        /// Earliest reachable child-local coordinate.
        first: TimelineTime,
        /// Latest reachable child-local coordinate.
        last: TimelineTime,
    },
    /// An unbounded temporal Effect makes every child interval potentially
    /// reachable.
    WholeSequence,
}

/// One nested Sequence selected by immutable range-level visual preflight.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PreparedVisualNestedRangeDemand {
    /// Child Sequence selected by the nested Clip.
    pub sequence_id: SequenceId,
    /// Conservative child-local dependency window.
    pub range: PreparedVisualNestedRange,
}

/// One frozen auxiliary address over the selected consumer's Timeline window.
pub(crate) struct PreparedAuxiliaryRangeDependency {
    pub(crate) placement: Option<TimelineClipExecutionRef>,
    pub(crate) reference: mondrian_core::VisualSourceReference,
    pub(crate) first: TimelineTime,
    pub(crate) last: TimelineTime,
}

/// Exact historical entering value of one Definition in a prepared Clip.
#[derive(Debug, Clone)]
pub struct PreparedClipEffectInputSample {
    sample: PreparedAuxiliaryClipSample,
    input: mondrian_effects::PreparedEffectInput,
    graph: Arc<CompiledEffectGraph>,
    frame_seed: i64,
    execution_grid: Rational,
}

impl PreparedClipEffectInputSample {
    pub(crate) fn visit_stack_input_sources(
        &self,
        visit: impl FnMut(mondrian_core::VisualSourceReference),
    ) -> Result<()> {
        self.input.visit_stack_input_sources(visit).map_err(|error| {
            MondrianError::EffectGraphEvaluationFailed { reason: error.to_string() }
        })
    }

    pub(crate) fn clean_plate_occlusion(
        &self,
    ) -> Option<mondrian_effects::clean_plate::CleanPlateOcclusion<'_>> {
        self.input.clean_plate_occlusion()
    }

    /// The original picture address, source time and boundary decision.
    pub const fn sample(&self) -> &PreparedAuxiliaryClipSample {
        &self.sample
    }

    /// The prefix to run on the picture's actual grid.
    pub const fn graph(&self) -> &Arc<CompiledEffectGraph> {
        &self.graph
    }

    /// Seed on the caller's exact Sequence grid.
    pub const fn frame_seed(&self) -> i64 {
        self.frame_seed
    }

    pub(crate) const fn execution_grid(&self) -> Rational {
        self.execution_grid
    }

    /// Author-stage identity within the certified Clip program.
    pub fn origin(&self) -> EffectStageOrigin {
        self.input.origin()
    }

    pub(crate) fn prepare_temporal_program(
        &self,
        program: &PreparedVisualProgram,
        request: &EffectTemporalExecutionRequest,
        grid: Rational,
        mut bind: impl FnMut(
            TimelineTime,
            Arc<CompiledEffectGraph>,
        ) -> std::result::Result<Arc<CompiledEffectGraph>, String>,
    ) -> Result<mondrian_effects::PreparedEffectTemporalProgram> {
        let placement = self.sample.placement();
        let mut lighting = crate::timeline_render_plan::FrameSceneLighting::default();
        self.input
            .prepare_frame_program_with_binding(
                request,
                |time| program.temporal_frame_seed_on_grid(placement, time, grid),
                |time, graph| {
                    let graph = lighting
                        .bind_temporal(program, placement, request, time, graph)
                        .map_err(|error| error.to_string())?;
                    bind(time, graph)
                },
            )
            .map_err(|error| program.temporal_preparation_error(placement.clip_id, error))
    }

    /// Evaluate the same historical prefix in the source view used by this node.
    pub fn with_program(&self, program: &PreparedVisualProgram) -> Result<Self> {
        let placement = self.sample.placement();
        program.schedule().clip_content(placement)?;
        let input =
            program
                .clip_effect_program(placement)?
                .rebind_input(&self.input)
                .ok_or_else(|| MondrianError::EffectGraphEvaluationFailed {
                    reason: "historical input belongs to another prepared Clip program".into(),
                })?;
        let time = program.schedule().clip_to_sequence_time(placement, placement.clip_time)?;
        let graph = input.evaluate(placement.clip_time).map_err(|error| {
            MondrianError::EffectGraphEvaluationFailed { reason: error.to_string() }
        })?;
        let graph = crate::timeline_render_plan::FrameSceneLighting::default()
            .bind(program, &graph, time)?;
        Ok(Self { input, graph, ..self.clone() })
    }
}

/// Immutable media dependency evidence for one inclusive Sequence window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreparedVisualRangeReachability {
    /// File-backed media assets that can contribute directly.
    pub media_asset_ids: Vec<AssetId>,
    /// Enabled visual Transitions reachable directly or through an ordered input.
    ///
    /// External source-handle Adapters use this typed demand without repeating
    /// Track/Clip range interpretation.
    pub transition_ids: Vec<VideoTransitionId>,
    /// Static font queries selected by reachable Basic Title Clips and
    /// Transition endpoints.
    pub basic_title_font_queries: Vec<BasicTitleFontQuery>,
    /// Stable audio Component identities required only for title labels.
    pub sound_timecode_components: Vec<(AssetId, mondrian_core::AudioSourceComponentId)>,
    /// Nested Sequence windows that can contribute transitively.
    pub nested_demands: Vec<PreparedVisualNestedRangeDemand>,
}

/// Static evidence produced while preparing one Sequence revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreparedVisualProgramDiagnostics {
    /// Sequence whose visual execution state was prepared.
    pub sequence_id: SequenceId,
    /// Exact conservative author revision.
    pub sequence_revision: SequenceRevision,
    /// Exact process-local Effect definition registry revision.
    pub effect_registry_revision: u64,
    /// Contributing or referenced Clip occurrences with prepared Effect programs.
    pub prepared_clips: usize,
    /// Prepared Clip programs reused unchanged from the preceding author
    /// revision.
    pub reused_clips: usize,
    /// Contributing or referenced Clip occurrences retained as fail-closed blockers.
    pub blocked_clips: usize,
    /// Visible, enabled visual Transitions ready for ordered visual execution.
    pub prepared_transitions: usize,
    /// Visible, enabled visual Transitions retained as fail-closed blockers.
    pub blocked_transitions: usize,
}

/// Immutable Sequence canvas facts required by frame materialization.
///
/// These values are frozen with the same author fingerprint and Definition
/// registry revision as the Program. Preview and Export materializers consume
/// this contract instead of reopening the authoring [`Sequence`] by identity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PreparedVisualMaterializationContract {
    author_resolution: Resolution,
    sample_aspect_ratio: mondrian_core::SampleAspectRatio,
    authored_preview_resolution_scale: f32,
    title_safe_margin: f32,
}

impl PreparedVisualMaterializationContract {
    /// Exact sample shape of this frozen Sequence owner.
    pub const fn sample_aspect_ratio(self) -> mondrian_core::SampleAspectRatio {
        self.sample_aspect_ratio
    }

    /// Sampling of this owner canvas at its actual materialized extent.
    pub fn image_sampling(
        self,
        sampled: Resolution,
    ) -> std::result::Result<mondrian_core::ImageSampling, mondrian_core::ImageSamplingError> {
        mondrian_core::ImageSampling::from_full_raster(
            self.sample_aspect_ratio,
            self.author_resolution,
            sampled,
        )
    }

    /// Sequence's authored logical raster.
    pub const fn author_resolution(self) -> Resolution {
        self.author_resolution
    }

    /// Sequence-authored Preview raster scale before runtime normalization.
    pub const fn authored_preview_resolution_scale(self) -> f32 {
        self.authored_preview_resolution_scale
    }

    /// Sequence-local Basic Title safe-area margin.
    pub const fn title_safe_margin(self) -> f32 {
        self.title_safe_margin
    }
}

/// Immutable visual execution program shared by Preview and Export.
///
/// Preparation failures are retained per Clip or Transition. Interactive
/// Preview therefore remains usable on unrelated timeline regions, while
/// Export composes [`Self::preflight_frame`] across its selected root range and
/// nested reachability closure before admitting encoder execution.
#[derive(Clone)]
pub struct PreparedVisualProgram {
    key: PreparedVisualProgramKey,
    color_engine: Arc<ColorEngine>,
    materialization: PreparedVisualMaterializationContract,
    nested_color: mondrian_timeline::sequence::NestedProgramColorContract,
    sequence_duration: TimelineTime,
    schedule: Arc<PreparedVisualSchedule>,
    clip_effects: HashMap<ClipId, PreparedClipEffects>,
    timeline_grade: PreparedTimelineGrade,
    timeline_grade_definition: Option<GradeDefinitionId>,
    scene_lights: AuthoringList<SceneLight>,
    scene_camera: mondrian_timeline::scene_camera::SceneCamera,
    transitions: HashMap<VideoTransitionId, PreparedVisualTransition>,
    diagnostics: PreparedVisualProgramDiagnostics,
    retained_bytes_estimate: usize,
    auxiliary_source_view_retained_bytes: usize,
}

impl std::fmt::Debug for PreparedVisualProgram {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PreparedVisualProgram")
            .field("key", &self.key)
            .field("materialization", &self.materialization)
            .field("clip_effect_count", &self.clip_effects.len())
            .field("transition_count", &self.transitions.len())
            .field("diagnostics", &self.diagnostics)
            .finish_non_exhaustive()
    }
}

impl PreparedVisualProgram {
    /// Prepare placement indexes and every visible, enabled Clip Effect program.
    ///
    /// A concurrent Effect-definition registry mutation fails atomically;
    /// preparation retries against the next exact registry revision before a
    /// persistent mutation storm is reported fail-closed.
    pub fn prepare(sequence: &Sequence) -> std::result::Result<Self, PreparedVisualProgramError> {
        Self::prepare_with_auxiliary_policy(sequence, false)
    }

    /// Prepare a Preview-only program that diagnoses missing auxiliary inputs
    /// while preserving the other consuming definitions. Export must use
    /// [`Self::prepare`]; this policy is part of the immutable program key.
    pub fn prepare_for_auxiliary_preview(
        sequence: &Sequence,
    ) -> std::result::Result<Self, PreparedVisualProgramError> {
        Self::prepare_with_auxiliary_policy(sequence, true)
    }

    fn prepare_with_auxiliary_policy(
        sequence: &Sequence,
        auxiliary_preview: bool,
    ) -> std::result::Result<Self, PreparedVisualProgramError> {
        let lut_cache = LutPreparationCache::uncached();
        let color_engine = Arc::new(ColorEngine::mondrian_standard());
        let color_engine_identity = crate::ocio_gpu::effect_color_engine_identity(&color_engine);
        let visual_author_fingerprint = prepared_visual_author_fingerprint(sequence)?;
        let mut retries = 0;
        loop {
            let key = PreparedVisualProgramKey::for_sequence_with_author_fingerprint(
                sequence,
                visual_author_fingerprint,
                color_engine_identity,
                auxiliary_preview,
            );
            match Self::prepare_reusing_with_key(sequence, None, &lut_cache, &color_engine, key) {
                Err(PreparedVisualProgramError::EffectRegistryChanged { .. })
                    if retries + 1 < MAX_VISUAL_DEFINITION_BIND_RETRIES =>
                {
                    retries += 1;
                }
                result => return result,
            }
        }
    }

    fn prepare_reusing_with_key(
        sequence: &Sequence,
        previous: Option<&Self>,
        lut_cache: &LutPreparationCache,
        color_engine: &Arc<ColorEngine>,
        key: PreparedVisualProgramKey,
    ) -> std::result::Result<Self, PreparedVisualProgramError> {
        let schedule = Arc::new(PreparedVisualSchedule::compile(sequence).map_err(|error| {
            PreparedVisualProgramError::Schedule {
                sequence_id: sequence.id,
                reason: error.to_string(),
            }
        })?);
        let mut clip_effects = HashMap::new();
        let mut prepared_clips = 0;
        let mut reused_clips = 0;
        let mut blocked_clips = 0;
        let mut transitions = HashMap::new();
        let mut prepared_transitions = 0;
        let mut blocked_transitions = 0;
        let working_color_space = sequence.settings.color.working_color_space;
        let resources =
            EffectPreparationContext::with_project_color_engine(lut_cache, color_engine);
        let pixel_aspect_ratio =
            sequence.settings.pixel_aspect_ratio.exact_ratio().ok_or_else(|| {
                PreparedVisualProgramError::Schedule {
                    sequence_id: sequence.id,
                    reason: "sequence pixel aspect ratio is unavailable".to_owned(),
                }
            })?;
        let prepared_grades = sequence
            .grade_definitions
            .iter()
            .map(|definition| {
                let prepared = definition
                    .active()
                    .ok_or_else(|| "active grade version does not exist".to_owned())
                    .and_then(|version| {
                        PreparedGradeGraph::prepare_with_resources(
                            &version.graph,
                            working_color_space,
                            resources,
                            key.auxiliary_preview,
                        )
                        .map_err(|error| error.to_string())
                    });
                let prepared = match prepared {
                    Ok(grade) => PreparedSharedGrade::Ready(grade),
                    Err(reason) => PreparedSharedGrade::Blocked {
                        reason: Arc::from(reason),
                        retry: PreparedVisualBlockerRetry::AuthorOrDefinitionChange,
                    },
                };
                (definition.id, prepared)
            })
            .collect::<HashMap<_, _>>();
        let identity_author_fingerprint =
            clip_effect_author_fingerprint(&[], &[], working_color_space).map_err(|reason| {
                PreparedVisualProgramError::IdentityProgram { sequence_id: sequence.id, reason }
            })?;
        let prepare_program =
            |effects: &[mondrian_effects::EffectNode],
             masks: &[mondrian_effects::MaskComponent],
             before: &[PreparedGradeGraph],
             after: &[PreparedGradeGraph],
             frame_context: Option<EffectFrameContext>| {
                PreparedEffectProgram::prepare_hierarchical_with_resources(
                    effects,
                    masks,
                    before,
                    after,
                    working_color_space,
                    frame_context,
                    resources,
                    key.auxiliary_preview,
                )
            };
        let shared_identity = prepare_program(&[], &[], &[], &[], None).map_err(|error| {
            PreparedVisualProgramError::IdentityProgram {
                sequence_id: sequence.id,
                reason: error.to_string(),
            }
        })?;

        let timeline_grade = match sequence.timeline_grade {
            None => PreparedTimelineGrade::None,
            Some(definition_id) => match prepared_grades.get(&definition_id) {
                Some(PreparedSharedGrade::Ready(grade)) => {
                    match prepare_program(&[], &[], &[], std::slice::from_ref(grade), None) {
                        Ok(program) => PreparedTimelineGrade::Ready(program),
                        Err(error) => PreparedTimelineGrade::Blocked {
                            reason: Arc::from(error.to_string()),
                            retry: if error.dependency_refresh_retryable() {
                                PreparedVisualBlockerRetry::ExternalChange
                            } else {
                                PreparedVisualBlockerRetry::AuthorOrDefinitionChange
                            },
                        },
                    }
                }
                Some(PreparedSharedGrade::Blocked { reason, retry }) => {
                    PreparedTimelineGrade::Blocked { reason: Arc::clone(reason), retry: *retry }
                }
                None => PreparedTimelineGrade::Blocked {
                    reason: Arc::from(format!(
                        "timeline references missing grade definition {definition_id}"
                    )),
                    retry: PreparedVisualBlockerRetry::AuthorOrDefinitionChange,
                },
            },
        };

        let image_sources = schedule
            .image_dependencies(schedule.source_clips().map(|(id, _)| id))
            .into_iter()
            .map(|(id, _)| id)
            .collect::<std::collections::HashSet<_>>();
        for track in &sequence.video_tracks {
            for clip in track.clips.iter().filter(|clip| {
                (track.is_visible && !track.is_muted && !clip.is_disabled)
                    || image_sources.contains(&clip.id)
            }) {
                let (grade_before, grade_after, grade_assignments) =
                    match prepared_clip_grade_segments(sequence, clip, &prepared_grades) {
                        Ok(segments) => segments,
                        Err((reason, retry)) => {
                            blocked_clips += 1;
                            clip_effects
                                .insert(clip.id, PreparedClipEffects::Blocked { reason, retry });
                            continue;
                        }
                    };
                let has_processing = clip.effects.iter().any(|effect| effect.is_enabled)
                    || clip.masks.iter().any(|mask| mask.applies_clip_coverage())
                    || !grade_before.is_empty()
                    || !grade_after.is_empty();
                let frame_context = if has_processing {
                    let context = schedule
                        .clip_effect_evaluation_range(clip.id)
                        .map_err(|error| error.to_string())
                        .and_then(|range| {
                            let geometry = EffectProjectGeometry::new(
                                sequence.settings.resolution.width,
                                sequence.settings.resolution.height,
                                pixel_aspect_ratio,
                            )
                            .map_err(|error| error.to_string())?;
                            EffectFrameContext::new(sequence.settings.frame_rate, geometry, range)
                                .map_err(|error| error.to_string())
                        });
                    match context {
                        Ok(context) => Some(context),
                        Err(reason) => {
                            blocked_clips += 1;
                            clip_effects.insert(
                                clip.id,
                                PreparedClipEffects::Blocked {
                                    reason: Arc::from(reason),
                                    retry: PreparedVisualBlockerRetry::AuthorOrDefinitionChange,
                                },
                            );
                            continue;
                        }
                    }
                } else {
                    None
                };
                let validation = clip
                    .title_geometry_prefix_len()
                    .map_err(|error| error.to_string())
                    .and_then(|count| {
                        mondrian_effects::effect::vector_motion::validate_stack(
                            &clip.effects[..count],
                        )
                        .map_err(|error| error.to_string())?;
                        let analysis =
                            validate_clip_analysis_records(clip, sequence.settings.frame_rate)?;
                        Ok((count, analysis))
                    });
                let (geometry_prefix_len, analysis) = match validation {
                    Ok(stages) => stages,
                    Err(reason) => {
                        blocked_clips += 1;
                        clip_effects.insert(
                            clip.id,
                            PreparedClipEffects::Blocked {
                                reason: Arc::from(reason),
                                retry: PreparedVisualBlockerRetry::AuthorOrDefinitionChange,
                            },
                        );
                        continue;
                    }
                };
                let author_fingerprint = if has_processing {
                    hierarchical_clip_author_fingerprint(sequence, clip, working_color_space)
                        .map_err(|reason| PreparedVisualProgramError::AuthorFingerprint {
                            sequence_id: sequence.id,
                            clip_id: clip.id,
                            reason,
                        })?
                } else {
                    identity_author_fingerprint
                };
                let reusable = previous
                    .filter(|program| {
                        program.key.auxiliary_preview == key.auxiliary_preview
                            && program.key.auxiliary_source_view == key.auxiliary_source_view
                            && program.key.color_engine_identity == key.color_engine_identity
                    })
                    .and_then(|program| program.clip_effects.get(&clip.id))
                    .and_then(|effects| match effects {
                        PreparedClipEffects::Ready {
                            program,
                            author_fingerprint: previous_fingerprint,
                            ..
                        } if *previous_fingerprint == author_fingerprint
                            && program.frame_context() == frame_context
                            && !program.has_external_dependencies()
                            && matches_clip_image_ranges(&schedule, clip, program) =>
                        {
                            Some(program.clone())
                        }
                        PreparedClipEffects::Ready { .. } | PreparedClipEffects::Blocked { .. } => {
                            None
                        }
                    });
                let result = if let Some(program) = reusable {
                    reused_clips += 1;
                    Ok(program)
                } else if let Some(frame_context) = frame_context {
                    let previous = previous
                        .and_then(|program| program.clip_effects.get(&clip.id))
                        .and_then(|effects| match effects {
                            PreparedClipEffects::Ready { program, .. } => Some(program),
                            PreparedClipEffects::Blocked { .. } => None,
                        });
                    prepare_clip_image_inputs(
                        &schedule,
                        clip,
                        previous,
                        frame_context.available_range(),
                    )
                    .and_then(|inputs| {
                        let resources = resources.with_image_inputs(&inputs);
                        PreparedEffectProgram::prepare_hierarchical_with_resources(
                            &clip.effects[geometry_prefix_len..],
                            &clip.masks,
                            &grade_before,
                            &grade_after,
                            working_color_space,
                            Some(frame_context),
                            resources,
                            key.auxiliary_preview,
                        )
                    })
                } else {
                    Ok(shared_identity.clone())
                };
                let prepared = match result {
                    Ok(program) => {
                        prepared_clips += 1;
                        PreparedClipEffects::Ready {
                            program,
                            analysis,
                            geometry_prefix_len,
                            author_fingerprint,
                            grade_assignments,
                        }
                    }
                    Err(error) => {
                        blocked_clips += 1;
                        let retry = if error.dependency_refresh_retryable() {
                            PreparedVisualBlockerRetry::ExternalChange
                        } else {
                            PreparedVisualBlockerRetry::AuthorOrDefinitionChange
                        };
                        PreparedClipEffects::Blocked { reason: Arc::from(error.to_string()), retry }
                    }
                };
                if clip_effects.insert(clip.id, prepared).is_some() {
                    return Err(PreparedVisualProgramError::DuplicateClipId {
                        sequence_id: sequence.id,
                        clip_id: clip.id,
                    });
                }
            }
        }

        let transition_geometry = EffectProjectGeometry::new(
            sequence.settings.resolution.width,
            sequence.settings.resolution.height,
            pixel_aspect_ratio,
        )
        .map_err(|error| error.to_string());
        for (transition_id, author) in schedule.video_transition_definitions() {
            let prepared = PreparedVisualTransition::prepare(
                transition_id,
                Arc::clone(author),
                transition_geometry.clone(),
            );
            if prepared.blocker().is_some() {
                blocked_transitions += 1;
            } else {
                prepared_transitions += 1;
            }
            if transitions.insert(transition_id, prepared).is_some() {
                return Err(PreparedVisualProgramError::DuplicateTransitionId {
                    sequence_id: sequence.id,
                    transition_id,
                });
            }
        }

        let final_registry_revision = effect_registry_revision();
        if final_registry_revision != key.effect_registry_revision {
            return Err(PreparedVisualProgramError::EffectRegistryChanged {
                sequence_id: sequence.id,
                before: key.effect_registry_revision,
                after: final_registry_revision,
            });
        }

        let retained_bytes_estimate = prepared_visual_program_retained_bytes_estimate(
            sequence,
            schedule.diagnostics(),
            &clip_effects,
            &transitions,
        )
        .saturating_add(schedule.sound_timecode_retained_bytes());
        Ok(Self {
            key,
            color_engine: Arc::clone(color_engine),
            materialization: PreparedVisualMaterializationContract {
                author_resolution: sequence.settings.resolution,
                sample_aspect_ratio: pixel_aspect_ratio,
                authored_preview_resolution_scale: sequence.settings.preview.resolution_scale,
                title_safe_margin: sequence.settings.title_safe_margin,
            },
            nested_color: sequence.settings.nested_color_contract(),
            sequence_duration: sequence.total_duration().map_err(|error| {
                PreparedVisualProgramError::Schedule {
                    sequence_id: sequence.id,
                    reason: error.to_string(),
                }
            })?,
            schedule,
            clip_effects,
            timeline_grade,
            timeline_grade_definition: sequence.timeline_grade,
            scene_lights: sequence.scene_lights.clone(),
            scene_camera: sequence.scene_camera.clone(),
            transitions,
            diagnostics: PreparedVisualProgramDiagnostics {
                sequence_id: sequence.id,
                sequence_revision: sequence.revision,
                effect_registry_revision: key.effect_registry_revision,
                prepared_clips,
                reused_clips,
                blocked_clips,
                prepared_transitions,
                blocked_transitions,
            },
            retained_bytes_estimate,
            auxiliary_source_view_retained_bytes: 0,
        })
    }

    /// Freeze the angular projection at this Sequence time. Object positions
    /// and ground-plane estimates have no parallax at infinity.
    pub(crate) fn scene_camera_at(
        &self,
        time: TimelineTime,
    ) -> Result<mondrian_effects::environment_map::EnvironmentCamera> {
        let sample = self.scene_camera.sample_at(time);
        mondrian_effects::environment_map::EnvironmentCamera::from_world_from_camera(
            sample.world_from_camera(),
            sample.horizontal_fov,
        )
        .ok_or_else(|| MondrianError::EffectGraphEvaluationFailed {
            reason: format!("Invalid camera at {time:?}"),
        })
    }

    /// Resolve primary frames and historical source taps through the same
    /// geometry stack, with each tap's own exact clip-local time.
    pub(crate) fn title_geometry(
        &self,
        placement: TimelineClipExecutionRef,
        time: TimelineTime,
    ) -> Result<mondrian_core::VectorGroupTransform> {
        let Some(PreparedClipEffects::Ready { geometry_prefix_len, .. }) =
            self.clip_effects.get(&placement.clip_id)
        else {
            return Err(MondrianError::EffectGraphEvaluationFailed {
                reason: format!("Title {} has no prepared geometry", placement.clip_id),
            });
        };
        if *geometry_prefix_len == 0 {
            return Ok(mondrian_core::VectorGroupTransform::IDENTITY);
        }
        let stack = self.schedule().clip_effect_stack(placement)?;
        let prefix = stack.get(..*geometry_prefix_len).ok_or_else(|| {
            MondrianError::EffectGraphEvaluationFailed {
                reason: format!(
                    "Title {} has an inconsistent geometry prefix",
                    placement.clip_id
                ),
            }
        })?;
        mondrian_effects::effect::vector_motion::evaluate(
            prefix,
            time,
            self.materialization.author_resolution(),
            self.materialization.sample_aspect_ratio(),
        )
        .map_err(|error| MondrianError::EffectGraphEvaluationFailed { reason: error.to_string() })
    }

    /// The project color engine under which this immutable program was prepared.
    pub fn color_engine(&self) -> &ColorEngine {
        &self.color_engine
    }

    /// Placement schedule owned by this exact execution program.
    pub fn schedule(&self) -> &PreparedVisualSchedule {
        &self.schedule
    }

    /// Whether missing auxiliary inputs may be substituted during Preview.
    pub const fn auxiliary_preview_enabled(&self) -> bool {
        self.key.auxiliary_preview
    }

    pub(crate) fn is_auxiliary_preview_view_of(&self, original: &Self) -> bool {
        let mut selected_key = self.key;
        let mut original_key = original.key;
        selected_key.auxiliary_source_view = [0; 32];
        original_key.auxiliary_source_view = [0; 32];
        self.auxiliary_preview_enabled()
            && original.auxiliary_preview_enabled()
            && selected_key == original_key
            && self.materialization == original.materialization
            && Arc::ptr_eq(&self.schedule, &original.schedule)
    }

    /// Derive one immutable Preview source-fact view from this exact author and
    /// evaluator snapshot. Keep it with the node through ordinary evaluation,
    /// temporal expansion, and processor-input binding. Source decisions must
    /// hold across every sample prepared through this view, not just one failed
    /// decode time. The resident base cache is never changed.
    pub fn with_auxiliary_preview_unavailable_sources(
        &self,
        unavailable: &[mondrian_core::VisualSourceReference],
    ) -> Result<Self> {
        self.with_auxiliary_preview_unavailable_sources_by_consumer(unavailable, &[])
    }

    /// Derive a source view for one exact frame instance. Scoped decisions
    /// identify a Clip's effect stack, or the Timeline Grade with no Clip.
    /// A host resolves these facts against the placement and instance path
    /// before constructing the immutable view.
    pub fn with_auxiliary_preview_unavailable_sources_by_consumer(
        &self,
        unavailable: &[mondrian_core::VisualSourceReference],
        scoped: &[(Option<ClipId>, mondrian_core::VisualSourceReference)],
    ) -> Result<Self> {
        if !self.auxiliary_preview_enabled() {
            return Err(MondrianError::EffectGraphEvaluationFailed {
                reason: "auxiliary Preview source views require a Preview program".to_owned(),
            });
        }
        let mut canonical = unavailable
            .iter()
            .map(serde_json::to_vec)
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|error| MondrianError::EffectGraphEvaluationFailed {
                reason: error.to_string(),
            })?;
        canonical.sort_unstable();
        canonical.dedup();
        let mut canonical_scoped = scoped
            .iter()
            .map(serde_json::to_vec)
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|error| MondrianError::EffectGraphEvaluationFailed {
                reason: error.to_string(),
            })?;
        canonical_scoped.sort_unstable();
        canonical_scoped.dedup();
        let fingerprint = if canonical.is_empty() && canonical_scoped.is_empty() {
            [0; 32]
        } else {
            let mut hasher = Sha256::new();
            hasher.update(b"mondrian.visual-auxiliary-source-view.v1");
            for bytes in canonical {
                hasher.update((bytes.len() as u64).to_le_bytes());
                hasher.update(bytes);
            }
            if !canonical_scoped.is_empty() {
                hasher.update(0u64.to_le_bytes());
                for bytes in canonical_scoped {
                    hasher.update((bytes.len() as u64).to_le_bytes());
                    hasher.update(bytes);
                }
            }
            hasher.finalize().into()
        };
        if self.key.auxiliary_source_view == fingerprint {
            return Ok(self.clone());
        }
        let mut view = self.clone();
        view.key.auxiliary_source_view = fingerprint;
        let local_sources = |clip_id| {
            unavailable
                .iter()
                .copied()
                .chain(scoped.iter().filter_map(move |(consumer, source)| {
                    (*consumer == clip_id).then_some(*source)
                }))
                .collect::<Vec<_>>()
        };
        for (clip_id, effects) in &mut view.clip_effects {
            if let PreparedClipEffects::Ready { program, .. } = effects {
                *program = program
                    .with_auxiliary_preview_unavailable_sources(&local_sources(Some(*clip_id)))
                    .map_err(|error| MondrianError::EffectGraphEvaluationFailed {
                        reason: format!("Clip {clip_id} auxiliary source view failed: {error}"),
                    })?;
            }
        }
        if let PreparedTimelineGrade::Ready(program) = &mut view.timeline_grade {
            *program = program
                .with_auxiliary_preview_unavailable_sources(&local_sources(None))
                .map_err(|error| MondrianError::EffectGraphEvaluationFailed {
                    reason: format!("Timeline Grade auxiliary source view failed: {error}"),
                })?;
        }
        // Charge the retained base snapshot plus all derived program payloads.
        // Shared author/resource Arcs are deliberately charged conservatively;
        // this attempt cannot borrow another cache owner's metadata grant.
        view.auxiliary_source_view_retained_bytes =
            PreparedEffectProgram::retained_bytes_estimate_for_owner(
                view.clip_effects
                    .values()
                    .filter_map(|effects| match effects {
                        PreparedClipEffects::Ready { program, .. } => Some(program),
                        PreparedClipEffects::Blocked { .. } => None,
                    })
                    .chain(match &view.timeline_grade {
                        PreparedTimelineGrade::Ready(program) => Some(program),
                        PreparedTimelineGrade::None | PreparedTimelineGrade::Blocked { .. } => None,
                    }),
            );
        view.retained_bytes_estimate = self
            .retained_bytes_estimate
            .saturating_sub(self.auxiliary_source_view_retained_bytes)
            .saturating_add(view.auxiliary_source_view_retained_bytes);
        Ok(view)
    }

    pub(crate) fn ensure_strict_auxiliary_policy(&self) -> Result<()> {
        if self.auxiliary_preview_enabled() {
            return Err(MondrianError::EffectGraphEvaluationFailed {
                reason: "Export cannot use an auxiliary Preview program".to_owned(),
            });
        }
        Ok(())
    }

    /// Exact Sequence identity.
    pub const fn sequence_id(&self) -> SequenceId {
        self.key.sequence_id
    }

    /// Exact conservative author revision.
    pub const fn sequence_revision(&self) -> SequenceRevision {
        self.key.sequence_revision
    }

    pub(crate) const fn key(&self) -> PreparedVisualProgramKey {
        self.key
    }

    /// Exact frame time base of the prepared Sequence Evaluation Grid.
    pub fn evaluation_time_base(&self) -> Rational {
        self.schedule.source_time_base()
    }

    /// Exact total duration of the authored Sequence snapshot.
    pub const fn total_duration(&self) -> TimelineTime {
        self.sequence_duration
    }

    /// Static canvas/title facts frozen with this Program.
    pub const fn materialization_contract(&self) -> PreparedVisualMaterializationContract {
        self.materialization
    }

    /// Derive child color from frozen author facts and the original parent.
    pub fn nested_render_color_context(
        &self,
        parent: &mondrian_timeline::sequence::ProgramColorContext,
        processing: mondrian_core::timeline_data::NestedColorProcessing,
    ) -> std::result::Result<
        mondrian_timeline::sequence::ProgramColorContext,
        mondrian_timeline::sequence::ProgramColorContextError,
    > {
        self.nested_color.resolve(parent, processing)
    }

    /// Resolve one exact Clip-local temporal request through the immutable
    /// placement and retime snapshot owned by this program.
    pub fn sample_clip_source(
        &self,
        placement: TimelineClipExecutionRef,
        requested_clip_time: TimelineTime,
    ) -> Result<mondrian_core::SourceSampleTarget> {
        self.schedule.sample_clip_source(placement, requested_clip_time)
    }

    /// Resolve the entering graph of a proven Clip stage and its picture
    /// source at the same exact, boundary-adjusted author time.
    pub fn prepare_clip_effect_input_sample(
        &self,
        placement: TimelineClipExecutionRef,
        stage: &mondrian_effects::CompiledEffectStageBinding,
        retime: VisualSourceRetime,
        grid: Rational,
    ) -> Result<Option<PreparedClipEffectInputSample>> {
        let failed = |reason| MondrianError::EffectGraphEvaluationFailed { reason };
        let sample = self
            .schedule
            .sample_clip_effect_input(placement, retime)
            .map_err(|error| failed(error.to_string()))?;
        let input = self.clip_effect_stage_input(placement, stage)?;
        if sample.source().is_none() {
            return Ok(None);
        }
        let selected = sample.placement();
        let sequence_time = self.schedule.clip_to_sequence_time(selected, selected.clip_time)?;
        let graph =
            input.evaluate(selected.clip_time).map_err(|error| failed(error.to_string()))?;
        let graph = crate::timeline_render_plan::FrameSceneLighting::default().bind(
            self,
            &graph,
            sequence_time,
        )?;
        Ok(Some(PreparedClipEffectInputSample {
            sample,
            input,
            graph,
            frame_seed: visual_frame_seed(sequence_time, grid),
            execution_grid: grid,
        }))
    }

    pub(crate) fn clip_effect_stage_input(
        &self,
        placement: TimelineClipExecutionRef,
        stage: &mondrian_effects::CompiledEffectStageBinding,
    ) -> Result<mondrian_effects::PreparedEffectInput> {
        self.clip_effect_program(placement)?.input_for_stage(stage).ok_or_else(|| {
            MondrianError::EffectGraphEvaluationFailed {
                reason: format!(
                    "Clip {} has no entering value for this Effect stage",
                    placement.clip_id
                ),
            }
        })
    }

    /// Freeze one Clip's exact time-expanded Effect execution through the
    /// immutable program and placement snapshot owned here.
    pub(crate) fn prepare_clip_temporal_execution(
        &self,
        placement: TimelineClipExecutionRef,
        request: &EffectTemporalExecutionRequest,
        grid: Rational,
    ) -> Result<PreparedEffectTemporalExecution> {
        self.prepare_clip_temporal_program(placement, request, grid, None)?
            .bind_image_domain(request)
            .map_err(|error| self.temporal_preparation_error(placement.clip_id, error))
    }

    /// Freeze time dependencies before a Media pixel domain is available.
    pub(crate) fn prepare_clip_temporal_program(
        &self,
        placement: TimelineClipExecutionRef,
        request: &EffectTemporalExecutionRequest,
        grid: Rational,
        session: Option<&mut EffectExecutionSession>,
    ) -> Result<mondrian_effects::PreparedEffectTemporalProgram> {
        self.prepare_clip_media_frame_program(
            placement,
            request,
            grid,
            session,
            false,
            |_, graph| Ok(graph),
        )
    }

    /// Freeze time dependencies before a Media pixel domain is available.
    pub(crate) fn prepare_clip_media_frame_program(
        &self,
        placement: TimelineClipExecutionRef,
        request: &EffectTemporalExecutionRequest,
        grid: Rational,
        session: Option<&mut EffectExecutionSession>,
        observes_source_grid: bool,
        mut bind_graph: impl FnMut(
            TimelineTime,
            Arc<mondrian_effects::CompiledEffectGraph>,
        ) -> std::result::Result<
            Arc<mondrian_effects::CompiledEffectGraph>,
            String,
        >,
    ) -> Result<mondrian_effects::PreparedEffectTemporalProgram> {
        let effect_program = self.temporal_effect_program(placement, request)?;
        let seed = |clip_time| self.temporal_frame_seed_on_grid(placement, clip_time, grid);
        let mut lighting = crate::timeline_render_plan::FrameSceneLighting::default();
        let bind = |time, graph| {
            let graph = lighting
                .bind_temporal(self, placement, request, time, graph)
                .map_err(|error| error.to_string())?;
            bind_graph(time, graph)
        };
        // A one-shot caller has the same binding obligations as a resident
        // Session. In both cases host values must precede tap expansion.
        let mut local;
        let session = match session {
            Some(session) => session,
            None => {
                local = EffectExecutionSession::default();
                &mut local
            }
        };
        let prepared = if observes_source_grid {
            session.prepare_source_frame_program_with_binding(effect_program, request, seed, bind)
        } else {
            session.prepare_temporal_frame_program_with_binding(effect_program, request, seed, bind)
        };
        prepared.map_err(|error| self.temporal_preparation_error(placement.clip_id, error))
    }

    /// Freeze one Clip's time-expanded execution while sharing bounded dynamic
    /// topology residency with this consumer's ordinary frame evaluation.
    pub(crate) fn prepare_clip_temporal_execution_with_session(
        &self,
        placement: TimelineClipExecutionRef,
        request: &EffectTemporalExecutionRequest,
        grid: Rational,
        session: &mut EffectExecutionSession,
    ) -> Result<PreparedEffectTemporalExecution> {
        self.prepare_clip_temporal_program(placement, request, grid, Some(session))?
            .bind_image_domain(request)
            .map_err(|error| self.temporal_preparation_error(placement.clip_id, error))
    }

    pub(crate) fn prepare_clip_processor_input_execution(
        &self,
        placement: TimelineClipExecutionRef,
        graph: &CompiledEffectGraph,
        node: mondrian_effects::EffectGraphNodeId,
        request: &EffectTemporalExecutionRequest,
    ) -> Result<PreparedEffectTemporalExecution> {
        let (program, request) = self.prepare_clip_input_program(
            placement,
            request,
            self.evaluation_time_base(),
            |program| program.input_for_processor(graph, node),
        )?;
        program
            .bind_image_domain(&request)
            .map_err(|error| self.temporal_preparation_error(placement.clip_id, error))
    }

    /// Resolve an actual host slot through its exact compiled occurrence and
    /// the original schedule's frozen author row. IDs alone are not provenance.
    pub(crate) fn clip_named_image_source(
        &self,
        placement: TimelineClipExecutionRef,
        binding: &mondrian_effects::EffectProcessorNamedInputBinding,
        slot: u16,
    ) -> Result<(EffectImageInputSource, EffectProcessorSharedInput)> {
        let unavailable = || MondrianError::EffectGraphEvaluationFailed {
            reason: "named image input has no matching frozen Clip source".into(),
        };
        let program = self.clip_effect_program(placement)?;
        if binding.clock() != EffectProcessorInputClock::Clip
            || program.input_for_named_processor(binding).is_none()
            || slot >= binding.slot_count().get()
        {
            return Err(unavailable());
        }
        let mondrian_effects::EffectProcessorOccurrenceId::Effect(effect_id) =
            binding.occurrence_id()
        else {
            return Err(unavailable());
        };
        let layout = program.image_input_layout(effect_id).ok_or_else(unavailable)?;
        if layout.ports().len() != usize::from(binding.slot_count().get()) {
            return Err(unavailable());
        }
        let port = &layout.ports()[usize::from(slot)].name;
        let inputs = self
            .schedule
            .clip_effect_image_inputs(placement, effect_id)?
            .ok_or_else(unavailable)?;
        let source =
            inputs.iter().find(|input| &input.port == port).ok_or_else(unavailable)?.source;
        let shared = match source {
            EffectImageInputSource::Upstream => EffectProcessorSharedInput::Common,
            EffectImageInputSource::ClipImage { .. } => {
                // Same authored picture in several ports has one producer value.
                let representative = layout
                    .ports()
                    .iter()
                    .position(|port| {
                        inputs.iter().any(|input| input.port == port.name && input.source == source)
                    })
                    .ok_or_else(unavailable)?;
                EffectProcessorSharedInput::Slot(
                    u16::try_from(representative).map_err(|_| unavailable())?,
                )
            }
        };
        Ok((source, shared))
    }

    /// Raw Clip dependency, including explicit Upstream connections hidden
    /// behind NoImage named nodes. Walk the original evaluated IR/stage links;
    /// this neither executes a second graph nor re-evaluates author parameters.
    pub(crate) fn clip_requires_source_image(
        &self,
        placement: TimelineClipExecutionRef,
        graph: &CompiledEffectGraph,
    ) -> Result<bool> {
        self.schedule.clip_content(placement)?;
        if graph.requires_source_image() {
            return Ok(true);
        }
        if !graph.requires_processor_input_service() {
            return Ok(false);
        }
        let program = self.clip_effect_program(placement)?;
        let nodes = graph
            .graph()
            .nodes
            .iter()
            .map(|node| (node.id, node))
            .collect::<HashMap<_, _>>();
        let mut pending = graph.graph().output.into_iter().collect::<Vec<_>>();
        let mut visited = std::collections::HashSet::new();
        let invalid = || MondrianError::EffectGraphEvaluationFailed {
            reason: "Clip source dependency has no original compiler address".into(),
        };
        while let Some(id) = pending.pop() {
            if !visited.insert(id) {
                continue;
            }
            let node = nodes.get(&id).ok_or_else(invalid)?;
            if matches!(node.kind, mondrian_effects::EffectGraphNodeKind::Source) {
                return Ok(true);
            }
            pending.extend(node.input_ids());
            if let mondrian_effects::EffectGraphNodeKind::CustomSource {
                op: mondrian_effects::EffectRenderOp::Custom { processor: Some(processor), .. },
                ..
            } = &node.kind
                && let Some(binding) = processor.named_inputs()
            {
                for slot in 0..binding.slot_count().get() {
                    if self.clip_named_image_source(placement, binding, slot)?.0
                        == EffectImageInputSource::Upstream
                    {
                        pending.push(
                            program
                                .input_value_for_named_processor(graph, id)
                                .ok_or_else(invalid)?,
                        );
                        break;
                    }
                }
            }
        }
        Ok(false)
    }

    fn prepare_clip_input_program(
        &self,
        placement: TimelineClipExecutionRef,
        request: &EffectTemporalExecutionRequest,
        grid: Rational,
        select: impl FnOnce(&PreparedEffectProgram) -> Option<mondrian_effects::PreparedEffectInput>,
    ) -> Result<(
        mondrian_effects::PreparedEffectTemporalProgram,
        EffectTemporalExecutionRequest,
    )> {
        self.schedule.clip_content(placement)?;
        let program = self.clip_effect_program(placement)?;
        let input = select(program).ok_or_else(|| MondrianError::EffectGraphEvaluationFailed {
            reason: format!(
                "Clip {} processor has no direct input in this prepared program",
                placement.clip_id
            ),
        })?;
        // The original source admission supplies actual input extent/sampling.
        // A Clip processor runs before placement compositing: neither density
        // nor Source PAR can be inferred from the Sequence/project canvas.
        let request = request.clone().with_output_frame_seed(
            self.temporal_frame_seed_on_grid(placement, request.output_time(), grid)
                .map_err(|reason| MondrianError::EffectGraphEvaluationFailed { reason })?,
        );
        let mut lighting = crate::timeline_render_plan::FrameSceneLighting::default();
        input
            .prepare_frame_program_with_binding(
                &request,
                |time| self.temporal_frame_seed_on_grid(placement, time, grid),
                |time, graph| {
                    lighting
                        .bind_temporal(self, placement, &request, time, graph)
                        .map_err(|error| error.to_string())
                },
            )
            .map(|program| (program, request))
            .map_err(|error| self.temporal_preparation_error(placement.clip_id, error))
    }

    fn temporal_effect_program(
        &self,
        placement: TimelineClipExecutionRef,
        request: &EffectTemporalExecutionRequest,
    ) -> Result<&PreparedEffectProgram> {
        if request.output_time() != placement.clip_time {
            return Err(MondrianError::EffectGraphEvaluationFailed {
                reason: format!(
                    "Clip {} temporal request time {:?} does not match prepared placement time {:?}",
                    placement.clip_id,
                    request.output_time(),
                    placement.clip_time
                ),
            });
        }
        self.clip_effect_program(placement)
    }

    pub(crate) fn clip_effect_program(
        &self,
        placement: TimelineClipExecutionRef,
    ) -> Result<&PreparedEffectProgram> {
        let effect_program = match self.clip_effects.get(&placement.clip_id) {
            Some(PreparedClipEffects::Ready { program, .. }) => program,
            Some(PreparedClipEffects::Blocked { reason, .. }) => {
                return Err(MondrianError::EffectGraphEvaluationFailed {
                    reason: format!(
                        "Clip {} Effect preparation failed: {reason}",
                        placement.clip_id
                    ),
                });
            }
            None => {
                return Err(MondrianError::EffectGraphEvaluationFailed {
                    reason: format!(
                        "Clip {} is absent from prepared Sequence {} revision {:?}",
                        placement.clip_id, self.key.sequence_id, self.key.sequence_revision
                    ),
                });
            }
        };
        Ok(effect_program)
    }

    /// Find the authored target of a Preview advisory for this exact placement
    /// or for the Timeline Grade when the placement is absent.
    pub fn auxiliary_consumer_location(
        &self,
        placement: Option<TimelineClipExecutionRef>,
        stage: &mondrian_effects::CompiledEffectStageBinding,
    ) -> Option<PreparedAuxiliaryConsumerLocation> {
        stage.auxiliary_preview_fallback()?;
        let (scope, definition, node) = if let Some(placement) = placement {
            self.schedule.clip_content(placement).ok()?;
            let PreparedClipEffects::Ready { program, grade_assignments, .. } =
                self.clip_effects.get(&placement.clip_id)?
            else {
                return None;
            };
            match program.stage_origin(stage)? {
                EffectStageOrigin::Stack { .. } => {
                    return Some(PreparedAuxiliaryConsumerLocation::ClipEffect)
                }
                EffectStageOrigin::BeforeGrade { assignment: 0, node } => (
                    PreparedGradeAssignmentScope::GroupPreClip,
                    grade_assignments.pre?,
                    node,
                ),
                EffectStageOrigin::AfterGrade { assignment, node } => {
                    let (scope, definition) = grade_assignments.after().nth(assignment)?;
                    (scope, definition, node)
                }
                EffectStageOrigin::GradeLocal { .. } | EffectStageOrigin::BeforeGrade { .. } => {
                    return None
                }
            }
        } else {
            let PreparedTimelineGrade::Ready(program) = &self.timeline_grade else {
                return None;
            };
            let EffectStageOrigin::AfterGrade { assignment: 0, node } =
                program.stage_origin(stage)?
            else {
                return None;
            };
            (
                PreparedGradeAssignmentScope::Timeline,
                self.timeline_grade_definition?,
                node,
            )
        };
        Some(PreparedAuxiliaryConsumerLocation::Grade { scope, definition, node })
    }

    pub(crate) fn temporal_frame_seed_on_grid(
        &self,
        placement: TimelineClipExecutionRef,
        clip_time: TimelineTime,
        grid: Rational,
    ) -> std::result::Result<i64, String> {
        let sequence_time = self
            .schedule
            .clip_to_sequence_time(placement, clip_time)
            .map_err(|error| error.to_string())?;
        Ok(visual_frame_seed(sequence_time, grid))
    }

    fn temporal_preparation_error(
        &self,
        clip_id: ClipId,
        error: mondrian_effects::EffectTemporalExecutionError,
    ) -> MondrianError {
        MondrianError::EffectGraphEvaluationFailed {
            reason: format!(
                "Clip {} temporal Effect preparation failed: {error}",
                clip_id
            ),
        }
    }

    /// Exact Effect-definition registry revision.
    pub const fn effect_registry_revision(&self) -> u64 {
        self.key.effect_registry_revision
    }

    /// Versioned conservative identity of the exact visual author projection
    /// compiled by this Program.
    pub const fn visual_author_fingerprint(&self) -> [u8; 32] {
        self.key.visual_author_fingerprint
    }

    /// Static preparation evidence.
    pub const fn diagnostics(&self) -> PreparedVisualProgramDiagnostics {
        self.diagnostics
    }

    /// Conservative logical bytes charged to a visual-program residency grant.
    ///
    /// This is deliberately an admission estimate rather than allocator
    /// telemetry. Shared `Arc` payloads may be counted more than once so the
    /// estimate cannot silently authorize an unbounded long-program cache.
    pub const fn retained_bytes_estimate(&self) -> usize {
        self.retained_bytes_estimate
    }

    /// Original input evidence shared by direct, historical and processor reads.
    pub fn clip_analysis_evidence(
        &self,
        clip_id: ClipId,
    ) -> Option<Arc<crate::clip_motion::AnalysisEvidence>> {
        match self.clip_effects.get(&clip_id) {
            Some(PreparedClipEffects::Ready { analysis, .. }) => analysis.clone(),
            _ => None,
        }
    }

    /// Per-Clip ordered execution envelope when that Clip prepared
    /// successfully.
    pub fn clip_execution_envelope(&self, clip_id: ClipId) -> Option<&EffectExecutionEnvelope> {
        match self.clip_effects.get(&clip_id) {
            Some(PreparedClipEffects::Ready { program, .. }) => Some(program.execution_envelope()),
            Some(PreparedClipEffects::Blocked { .. }) | None => None,
        }
    }

    /// Return all fail-closed Clip blockers in deterministic Clip-ID order.
    pub fn blockers(&self) -> Vec<PreparedVisualEffectBlocker> {
        let mut blockers = self
            .clip_effects
            .iter()
            .filter_map(|(clip_id, program)| match program {
                PreparedClipEffects::Ready { .. } => None,
                PreparedClipEffects::Blocked { reason, .. } => Some(PreparedVisualEffectBlocker {
                    clip_id: *clip_id,
                    reason: Arc::clone(reason),
                }),
            })
            .collect::<Vec<_>>();
        blockers.sort_by_key(|blocker| blocker.clip_id.to_string());
        blockers
    }

    /// Return all fail-closed Transition blockers in deterministic identity
    /// order.
    pub fn transition_blockers(&self) -> Vec<PreparedVisualTransitionBlocker> {
        let mut blockers = self
            .transitions
            .iter()
            .filter_map(|(transition_id, transition)| {
                transition.blocker().map(|reason| PreparedVisualTransitionBlocker {
                    transition_id: *transition_id,
                    reason: Arc::clone(reason),
                })
            })
            .collect::<Vec<_>>();
        blockers.sort_by_key(|blocker| blocker.transition_id.to_string());
        blockers
    }

    /// Conservatively fail closed if any visible Clip or Transition in the
    /// complete Sequence could not be prepared.
    ///
    /// Export must use [`Self::preflight_frame`] over its selected range
    /// instead. This whole-Sequence diagnostic is retained for callers that
    /// deliberately need a conservative readiness summary.
    pub fn preflight(&self) -> Result<()> {
        self.ensure_strict_auxiliary_policy()?;
        self.ensure_timeline_grade_ready()?;
        if let Some(blocker) = self.blockers().into_iter().next() {
            return Err(MondrianError::EffectGraphEvaluationFailed {
                reason: format!(
                    "Clip {} visual Effect preparation failed: {}",
                    blocker.clip_id, blocker.reason
                ),
            });
        }
        if let Some(blocker) = self.transition_blockers().into_iter().next() {
            return Err(transition_blocker_error(
                blocker.transition_id,
                blocker.reason.as_ref(),
            ));
        }
        Ok(())
    }

    /// Preflight only visual work reachable at one exact Sequence frame.
    ///
    /// This checks active Clip Effect and Transition-definition blockers
    /// without evaluating pixels or dynamic Effect graphs. The returned nested
    /// demands preserve exact child-local time so an Export Adapter can recurse
    /// on each referenced child Sequence's own Evaluation Grid.
    pub fn preflight_frame(&self, timeline_frame: i64) -> Result<PreparedVisualFrameReachability> {
        let time = TimelineTime::from_frame_position(FramePosition::new(
            timeline_frame,
            self.schedule.source_time_base(),
        ))?;
        self.preflight_time(time)
    }

    /// Preflight only visual work reachable at one exact Sequence-local time.
    pub fn preflight_time(&self, time: TimelineTime) -> Result<PreparedVisualFrameReachability> {
        self.ensure_strict_auxiliary_policy()?;
        self.ensure_timeline_grade_ready()?;
        let items = self.schedule.flat_visual_items_at(time)?;
        let mut reachability = PreparedVisualFrameReachability::default();
        for item in &items {
            match item {
                FlatVisualItem::Clip(clip) => {
                    self.preflight_clip(clip, &mut reachability)?;
                }
                FlatVisualItem::Transition(transition) => {
                    self.ensure_transition_ready(transition.transition_id)?;
                    if let Some((left, right)) = transition.inputs.evaluated() {
                        self.preflight_clip(left, &mut reachability)?;
                        self.preflight_clip(right, &mut reachability)?;
                    }
                }
            }
        }
        Ok(reachability)
    }

    /// Time windows in which this Program can emit a visible placement.
    /// Includes transition endpoints and nested placements. A Timeline Grade
    /// alone cannot create content or advance an ordered image processor.
    pub(crate) fn occupied_visual_windows(
        &self,
        first: TimelineTime,
        last: TimelineTime,
    ) -> Result<Vec<(TimelineTime, TimelineTime)>> {
        Ok(self
            .schedule
            .range_clips(first, last)?
            .into_iter()
            .map(|clip| (clip.first_sequence_time, clip.last_sequence_time))
            .collect())
    }

    /// Preflight immutable media dependencies over one inclusive Sequence-time
    /// window without enumerating frames.
    ///
    /// Visibility, mute, disabled placement, Transition endpoint, and retime
    /// semantics come exclusively from the prepared schedule. Finite temporal
    /// Effect extent expands nested child demands; an unbounded extent
    /// deliberately promotes the child to whole-Sequence reachability. A
    /// blocked Effect program is likewise treated as unbounded here; executable
    /// visual preflight reports that independent blocker at its normal seam.
    pub fn preflight_range_dependencies(
        &self,
        first: TimelineTime,
        last: TimelineTime,
    ) -> Result<PreparedVisualRangeReachability> {
        let clips = self.schedule.range_clips(first, last)?;
        let mut reachability = PreparedVisualRangeReachability::default();
        let history = self.adjustment_source_inventory(clips.iter().filter_map(|clip| {
            matches!(clip.content, ClipContent::AdjustmentLayer { .. }).then_some(clip.placement)
        }))?;
        let roots = clips
            .iter()
            .map(|clip| clip.placement.clip_id)
            .chain(history.clips.iter().map(|(id, _)| *id));
        let pictures = self.schedule.image_dependencies(roots);
        // A named host fetch chooses its exact time at invocation. Only the
        // potential ordered prefix and its authored picture edges are frozen.
        for (_, content) in pictures.into_iter().chain(history.clips) {
            record_range_source(content, &mut reachability)?;
            if let ClipContent::NestedSequence { sequence_id, .. } = content {
                reachability.nested_demands.push(PreparedVisualNestedRangeDemand {
                    sequence_id: *sequence_id,
                    range: PreparedVisualNestedRange::WholeSequence,
                });
            }
        }
        reachability.transition_ids.extend(history.transition_ids);
        for clip in clips {
            match clip.placement.endpoint {
                TimelineClipEndpointContext::TransitionLeft { transition_id }
                | TimelineClipEndpointContext::TransitionRight { transition_id } => {
                    reachability.transition_ids.push(transition_id);
                }
                TimelineClipEndpointContext::Ordinary => {}
            }
            record_range_source(&clip.content, &mut reachability)?;
            if let ClipContent::BasicTitle { title } = &clip.content
                && let Some(lines) = title.metadata_lines()?
            {
                let mut sound = lines
                    .into_iter()
                    .filter(|line| {
                        line.enabled
                            && line.field == mondrian_core::TitleMetadataField::SoundTimecode
                    })
                    .peekable();
                if sound.peek().is_some() {
                    let window = self.sound_timecode_window(&clip)?;
                    for line in sound {
                        reachability.sound_timecode_components.extend(
                            self.schedule.sound_timecode_dependencies(line.track_id, window),
                        );
                    }
                }
            }
            let ClipContent::NestedSequence { sequence_id, .. } = clip.content else {
                continue;
            };
            let temporal = self
                .clip_execution_envelope(clip.placement.clip_id)
                .map(|envelope| envelope.aggregate().temporal_input)
                .unwrap_or(mondrian_effects::EffectTemporalInputExtent::UNBOUNDED);
            if matches!(temporal.past, EffectTemporalSpan::Unbounded)
                || matches!(temporal.future, EffectTemporalSpan::Unbounded)
            {
                reachability.nested_demands.push(PreparedVisualNestedRangeDemand {
                    sequence_id,
                    range: PreparedVisualNestedRange::WholeSequence,
                });
                continue;
            }
            let mut first_clip_time = clip.first_clip_time.min(clip.last_clip_time);
            let mut last_clip_time = clip.first_clip_time.max(clip.last_clip_time);
            if let EffectTemporalSpan::Finite(past) = temporal.past {
                first_clip_time = first_clip_time.checked_sub(past)?;
            }
            if let EffectTemporalSpan::Finite(future) = temporal.future {
                last_clip_time = last_clip_time.checked_add(future)?;
            }
            if let Some((history_first, history_last)) = self.clip_input_history_window(&clip)? {
                let primary = self.clip_effect_program(clip.placement)?;
                if !primary
                    .evaluate(TimelineTime::ZERO)
                    .map_err(|error| MondrianError::EffectGraphEvaluationFailed {
                        reason: error.to_string(),
                    })?
                    .requires_primary_temporal_execution()
                {
                    first_clip_time = clip.first_clip_time.min(history_first);
                    last_clip_time = clip.last_clip_time.max(history_last);
                }
            }
            let first_source = self.sample_clip_source(clip.placement, first_clip_time)?;
            let last_source = self.sample_clip_source(clip.placement, last_clip_time)?;
            reachability.nested_demands.push(PreparedVisualNestedRangeDemand {
                sequence_id,
                range: PreparedVisualNestedRange::Bounded {
                    first: first_source.time().min(last_source.time()),
                    last: first_source.time().max(last_source.time()),
                },
            });
        }
        reachability.media_asset_ids.sort_unstable_by_key(ToString::to_string);
        reachability.media_asset_ids.dedup();
        reachability.transition_ids.sort_unstable_by_key(ToString::to_string);
        reachability.transition_ids.dedup();
        reachability.basic_title_font_queries.sort();
        reachability.basic_title_font_queries.dedup();
        reachability.sound_timecode_components.sort_unstable();
        reachability.sound_timecode_components.dedup();
        reachability.nested_demands.sort_unstable_by_key(|demand| {
            (
                demand.sequence_id.to_string(),
                match demand.range {
                    PreparedVisualNestedRange::Bounded { first, last } => {
                        format!("0:{first:?}:{last:?}")
                    }
                    PreparedVisualNestedRange::WholeSequence => "1".to_owned(),
                },
            )
        });
        reachability.nested_demands.dedup();
        Ok(reachability)
    }

    pub(crate) fn auxiliary_range_dependencies(
        &self,
        first: TimelineTime,
        last: TimelineTime,
    ) -> Result<Vec<PreparedAuxiliaryRangeDependency>> {
        let mut dependencies = Vec::new();
        for clip in self.schedule.range_clips(first, last)? {
            let Some(PreparedClipEffects::Ready { program, .. }) =
                self.clip_effects.get(&clip.placement.clip_id)
            else {
                continue;
            };
            // A schedule overlap can end at the exclusive Clip boundary.
            // Such an endpoint is a valid audit bound but never a pixel
            // sample. Mixed subframe phases also lack a common shutter grid.
            // Retain the conservative history in both cases.
            let selected = if let Some(frame) = program.frame_context() {
                let range = frame.available_range();
                let (a, b) = (clip.first_clip_time, clip.last_clip_time);
                let span = b.checked_sub(a)?;
                let rate = frame.frame_rate();
                (range.contains(a)?
                    && range.contains(b)?
                    && (a == b
                        || span.to_frame_position(rate, FrameRounding::Floor)?.frame
                            == span.to_frame_position(rate, FrameRounding::Ceil)?.frame))
                    .then_some((a, b))
            } else {
                None
            };
            let mut references = Vec::new();
            program
                .visit_visual_source_windows_in_range(
                    selected,
                    |reference, offset, temporal, window, selected| {
                        let dependency = (reference, offset, temporal, window, selected);
                        if !references.contains(&dependency) {
                            references.push(dependency);
                        }
                    },
                )
                .map_err(|error| MondrianError::EffectGraphEvaluationFailed {
                    reason: error.to_string(),
                })?;
            if references.is_empty() {
                continue;
            }
            let lower = if references.iter().any(|(_, offset, _, _, _)| offset.is_negative()) {
                Some(
                    self.schedule
                        .admit_clip_effect_input(clip.placement)
                        .map_err(|error| MondrianError::EffectGraphEvaluationFailed {
                            reason: error.to_string(),
                        })?
                        .available()
                        .start,
                )
            } else {
                None
            };
            for (reference, offset, temporal, window, selected) in references {
                let (first, last) = selected.unwrap_or((clip.first_clip_time, clip.last_clip_time));
                let a = self.schedule.clip_to_sequence_time(clip.placement, first)?;
                let b = self.schedule.clip_to_sequence_time(clip.placement, last)?;
                let (mut earliest, mut latest) = (a.min(b), a.max(b));
                let maximum_samples = match window {
                    EffectVisualSourceWindow::Selected => None,
                    EffectVisualSourceWindow::ClipStart(count) => Some(count as i64),
                    EffectVisualSourceWindow::WholeClip => Some(i64::MAX),
                    EffectVisualSourceWindow::ContinuousClip => {
                        // A displacement sample can lie between the last
                        // owner-grid frame and the exclusive Clip end. Keep a
                        // conservative *dependency* bound without decoding
                        // that endpoint or walking the intervening frames.
                        let range = self.schedule.clip_effect_input_author_range(clip.placement)?;
                        let first =
                            self.schedule.clip_to_sequence_time(clip.placement, range.start)?;
                        let end =
                            self.schedule.clip_to_sequence_time(clip.placement, range.end()?)?;
                        earliest = earliest.min(first);
                        latest = latest.max(end);
                        None
                    }
                };
                if let Some(maximum_samples) = maximum_samples {
                    // An unconstrained absolute retime may read a transition
                    // handle. Prefix windows still start at the visible trim.
                    let range = match (window, selected, program.frame_context()) {
                        (EffectVisualSourceWindow::WholeClip, None, Some(frame)) => {
                            frame.available_range()
                        }
                        _ => self.schedule.clip_effect_input_author_range(clip.placement)?,
                    };
                    let base = self.evaluation_time_base();
                    let rate = Rational::new(base.den, base.num);
                    let count = range
                        .duration
                        .to_frame_position(rate, FrameRounding::Ceil)?
                        .frame
                        .min(maximum_samples);
                    if count > 0 {
                        let last_offset =
                            TimelineTime::from_frame_position(FramePosition::new(count - 1, base))?;
                        let first =
                            self.schedule.clip_to_sequence_time(clip.placement, range.start)?;
                        let last = self.schedule.clip_to_sequence_time(
                            clip.placement,
                            range.start.checked_add(last_offset)?,
                        )?;
                        earliest = earliest.min(first);
                        latest = latest.max(last);
                    }
                }
                let clamped_first = match lower {
                    Some(lower) if offset.is_negative() => earliest.checked_add(offset)?.max(lower),
                    _ => earliest,
                };
                let first = match temporal.past {
                    EffectTemporalSpan::Finite(past) => clamped_first.checked_sub(past)?,
                    _ => clamped_first,
                };
                let last = match temporal.future {
                    EffectTemporalSpan::Finite(future) => latest.checked_add(future)?,
                    _ => latest,
                };
                dependencies.push(PreparedAuxiliaryRangeDependency {
                    placement: Some(clip.placement),
                    reference,
                    first,
                    last,
                });
            }
        }
        if let PreparedTimelineGrade::Ready(program) = &self.timeline_grade {
            program
                .visit_visual_source_windows_in_range(
                    Some((first, last)),
                    |reference, _, _, window, selected| {
                        let (mut first, last) = selected.unwrap_or((first, last));
                        if window == EffectVisualSourceWindow::ContinuousClip {
                            first = first.min(TimelineTime::ZERO);
                        }
                        dependencies.push(PreparedAuxiliaryRangeDependency {
                            placement: None,
                            reference,
                            first,
                            last,
                        });
                    },
                )
                .map_err(|error| MondrianError::EffectGraphEvaluationFailed {
                    reason: error.to_string(),
                })?;
        }
        Ok(dependencies)
    }

    fn sound_timecode_window(
        &self,
        clip: &mondrian_timeline::visual_schedule::PreparedVisualScheduleRangeClip,
    ) -> Result<Option<(TimelineTime, TimelineTime)>> {
        let temporal = self
            .clip_execution_envelope(clip.placement.clip_id)
            .map(|envelope| envelope.aggregate().temporal_input)
            .unwrap_or(mondrian_effects::EffectTemporalInputExtent::UNBOUNDED);
        if matches!(temporal.past, EffectTemporalSpan::Unbounded)
            || matches!(temporal.future, EffectTemporalSpan::Unbounded)
        {
            return Ok(None);
        }
        let mut first = clip.first_clip_time;
        let mut last = clip.last_clip_time;
        if let EffectTemporalSpan::Finite(past) = temporal.past {
            first = first.checked_sub(past)?;
        }
        if let EffectTemporalSpan::Finite(future) = temporal.future {
            last = last.checked_add(future)?;
        }
        if let Some((history_first, history_last)) = self.clip_input_history_window(clip)? {
            first = first.min(history_first);
            last = last.max(history_last);
        }
        Ok(Some((
            self.schedule.clip_to_sequence_time(clip.placement, first)?,
            self.schedule.clip_to_sequence_time(clip.placement, last)?,
        )))
    }

    fn clip_input_history_window(
        &self,
        clip: &mondrian_timeline::visual_schedule::PreparedVisualScheduleRangeClip,
    ) -> Result<Option<(TimelineTime, TimelineTime)>> {
        let Some(PreparedClipEffects::Ready { program, .. }) =
            self.clip_effects.get(&clip.placement.clip_id)
        else {
            return Ok(None);
        };
        let history = program.input_history_extent().map_err(|error| {
            MondrianError::EffectGraphEvaluationFailed { reason: error.to_string() }
        })?;
        let EffectTemporalSpan::Finite(past) = history.past else {
            return Ok(None);
        };
        let placement =
            TimelineClipExecutionRef { clip_time: clip.first_clip_time, ..clip.placement };
        let sample = self
            .schedule
            .sample_clip_effect_input(
                placement,
                VisualSourceRetime {
                    time_offset: TimelineTime::ZERO.checked_sub(past)?,
                    ..Default::default()
                },
            )
            .map_err(|error| MondrianError::EffectGraphEvaluationFailed {
                reason: error.to_string(),
            })?;
        Ok(Some((sample.placement().clip_time, clip.last_clip_time)))
    }

    /// Freeze active light values at the consumer's exact Sequence time.
    /// The owning program supplies the correct clock for nested Sequences.
    pub fn scene_lights_at(&self, sequence_time: TimelineTime) -> Result<Vec<SceneLightSample>> {
        let mut samples = Vec::new();
        for light in &self.scene_lights {
            let sample = light.sample(sequence_time).map_err(|error| {
                MondrianError::EffectGraphEvaluationFailed {
                    reason: format!(
                        "Sequence {} light {}: {error}",
                        self.key.sequence_id, light.id
                    ),
                }
            })?;
            samples.extend(sample);
        }
        Ok(samples)
    }

    /// Conservative runtime recipe inventory for selected Adjustments. A
    /// declared Upstream port survives parameter-dependent graph selection.
    /// Ordinary input-service stages can also request the entering canvas.
    pub fn adjustment_source_inventory(
        &self,
        adjustments: impl IntoIterator<Item = TimelineClipExecutionRef>,
    ) -> Result<mondrian_timeline::visual_schedule::PreparedAdjustmentSourceInventory<'_>> {
        let mut selected = Vec::new();
        for placement in adjustments {
            let Some(PreparedClipEffects::Ready { program, .. }) =
                self.clip_effects.get(&placement.clip_id)
            else {
                continue;
            };
            if self.schedule.clip_has_declared_upstream_input(placement)? {
                selected.push(placement);
                continue;
            }
            let graph = program.evaluate(TimelineTime::ZERO).map_err(|error| {
                MondrianError::EffectGraphEvaluationFailed { reason: error.to_string() }
            })?;
            if graph.requires_processor_input_service() && graph.requires_source_image() {
                selected.push(placement);
            }
        }
        self.schedule.adjustment_source_inventory(selected)
    }

    pub(crate) fn evaluate_clip_effects(
        &self,
        clip_id: ClipId,
        clip_time: TimelineTime,
    ) -> Result<Arc<CompiledEffectGraph>> {
        match self.clip_effects.get(&clip_id) {
            Some(PreparedClipEffects::Ready { program, .. }) => program
                .evaluate(clip_time)
                .map_err(|error| MondrianError::EffectGraphEvaluationFailed {
                    reason: format!("Clip {clip_id} Effect evaluation failed: {error}"),
                }),
            Some(PreparedClipEffects::Blocked { reason, .. }) => {
                Err(MondrianError::EffectGraphEvaluationFailed {
                    reason: format!("Clip {clip_id} Effect preparation failed: {reason}"),
                })
            }
            None => Err(MondrianError::EffectGraphEvaluationFailed {
                reason: format!(
                    "Clip {clip_id} is absent from prepared Sequence {} revision {:?}",
                    self.key.sequence_id, self.key.sequence_revision
                ),
            }),
        }
    }

    pub(crate) fn evaluate_clip_effects_with_session(
        &self,
        clip_id: ClipId,
        clip_time: TimelineTime,
        session: &mut EffectExecutionSession,
    ) -> Result<Arc<CompiledEffectGraph>> {
        match self.clip_effects.get(&clip_id) {
            Some(PreparedClipEffects::Ready { program, .. }) => program
                .evaluate_with_session(clip_time, session)
                .map_err(|error| MondrianError::EffectGraphEvaluationFailed {
                    reason: format!("Clip {clip_id} Effect evaluation failed: {error}"),
                }),
            Some(PreparedClipEffects::Blocked { reason, .. }) => {
                Err(MondrianError::EffectGraphEvaluationFailed {
                    reason: format!("Clip {clip_id} Effect preparation failed: {reason}"),
                })
            }
            None => Err(MondrianError::EffectGraphEvaluationFailed {
                reason: format!(
                    "Clip {clip_id} is absent from prepared Sequence {} revision {:?}",
                    self.key.sequence_id, self.key.sequence_revision
                ),
            }),
        }
    }

    pub(crate) fn evaluate_clip_effects_for_auxiliary_preview(
        &self,
        clip_id: ClipId,
        clip_time: TimelineTime,
        unavailable: &[mondrian_core::VisualSourceReference],
    ) -> Result<Arc<CompiledEffectGraph>> {
        match self.clip_effects.get(&clip_id) {
            Some(PreparedClipEffects::Ready { program, .. }) => program
                .evaluate_auxiliary_preview(clip_time, unavailable)
                .map_err(|error| MondrianError::EffectGraphEvaluationFailed {
                    reason: format!("Clip {clip_id} auxiliary Preview evaluation failed: {error}"),
                }),
            Some(PreparedClipEffects::Blocked { .. }) | None => {
                self.evaluate_clip_effects(clip_id, clip_time)
            }
        }
    }

    pub(crate) fn evaluate_timeline_grade(
        &self,
        sequence_time: TimelineTime,
    ) -> Result<Option<Arc<CompiledEffectGraph>>> {
        match &self.timeline_grade {
            PreparedTimelineGrade::None => Ok(None),
            PreparedTimelineGrade::Ready(program) => program
                .evaluate(sequence_time)
                .map(Some)
                .map_err(|error| MondrianError::EffectGraphEvaluationFailed {
                    reason: format!("Timeline Grade evaluation failed: {error}"),
                }),
            PreparedTimelineGrade::Blocked { reason, .. } => {
                Err(MondrianError::EffectGraphEvaluationFailed {
                    reason: format!("Timeline Grade preparation failed: {reason}"),
                })
            }
        }
    }

    pub(crate) fn evaluate_timeline_grade_with_session(
        &self,
        sequence_time: TimelineTime,
        session: &mut EffectExecutionSession,
    ) -> Result<Option<Arc<CompiledEffectGraph>>> {
        match &self.timeline_grade {
            PreparedTimelineGrade::None => Ok(None),
            PreparedTimelineGrade::Ready(program) => program
                .evaluate_with_session(sequence_time, session)
                .map(Some)
                .map_err(|error| MondrianError::EffectGraphEvaluationFailed {
                    reason: format!("Timeline Grade evaluation failed: {error}"),
                }),
            PreparedTimelineGrade::Blocked { reason, .. } => {
                Err(MondrianError::EffectGraphEvaluationFailed {
                    reason: format!("Timeline Grade preparation failed: {reason}"),
                })
            }
        }
    }

    pub(crate) fn evaluate_timeline_grade_for_auxiliary_preview(
        &self,
        sequence_time: TimelineTime,
        unavailable: &[mondrian_core::VisualSourceReference],
    ) -> Result<Option<Arc<CompiledEffectGraph>>> {
        match &self.timeline_grade {
            PreparedTimelineGrade::Ready(program) => program
                .evaluate_auxiliary_preview(sequence_time, unavailable)
                .map(Some)
                .map_err(|error| MondrianError::EffectGraphEvaluationFailed {
                    reason: format!("Timeline Grade auxiliary Preview evaluation failed: {error}"),
                }),
            PreparedTimelineGrade::None | PreparedTimelineGrade::Blocked { .. } => {
                self.evaluate_timeline_grade(sequence_time)
            }
        }
    }

    fn ensure_timeline_grade_ready(&self) -> Result<()> {
        match &self.timeline_grade {
            PreparedTimelineGrade::None | PreparedTimelineGrade::Ready(_) => Ok(()),
            PreparedTimelineGrade::Blocked { reason, .. } => {
                Err(MondrianError::EffectGraphEvaluationFailed {
                    reason: format!("Timeline Grade preparation failed: {reason}"),
                })
            }
        }
    }

    pub(crate) fn ensure_transition_ready(&self, transition_id: VideoTransitionId) -> Result<()> {
        match self.transitions.get(&transition_id) {
            Some(PreparedVisualTransition::Ready) => Ok(()),
            Some(transition) => {
                let reason = transition.blocker().expect("only built-in Transition is ready");
                Err(transition_blocker_error(transition_id, reason))
            }
            None => Err(MondrianError::WorkflowStepFailed {
                step_id: "compile_video_transition".to_owned(),
                reason: format!(
                    "video Transition {transition_id} is absent from prepared Sequence {} revision {:?}",
                    self.key.sequence_id, self.key.sequence_revision
                ),
            }),
        }
    }

    fn preflight_clip(
        &self,
        clip: &FlatActiveClip,
        reachability: &mut PreparedVisualFrameReachability,
    ) -> Result<()> {
        if clip.is_disabled || clip.opacity.clamp(0.0, 1.0) <= 0.0 {
            return Ok(());
        }
        self.ensure_clip_ready(clip.clip_id)?;
        if let ClipContent::NestedSequence { sequence_id, .. } = &clip.content {
            reachability.nested_demands.push(PreparedVisualNestedDemand {
                sequence_id: *sequence_id,
                source_sample: clip.source_sample,
            });
        }
        Ok(())
    }

    fn ensure_clip_ready(&self, clip_id: ClipId) -> Result<()> {
        match self.clip_effects.get(&clip_id) {
            Some(PreparedClipEffects::Ready { .. }) => Ok(()),
            Some(PreparedClipEffects::Blocked { reason, .. }) => {
                Err(MondrianError::EffectGraphEvaluationFailed {
                    reason: format!("Clip {clip_id} Effect preparation failed: {reason}"),
                })
            }
            None => Err(MondrianError::EffectGraphEvaluationFailed {
                reason: format!(
                    "Clip {clip_id} is absent from prepared Sequence {} revision {:?}",
                    self.key.sequence_id, self.key.sequence_revision
                ),
            }),
        }
    }

    /// Report whether a low-frequency dependency observer should evict and
    /// rebuild this immutable program.
    ///
    /// This method may inspect prepared external resources and is therefore
    /// intended for a file-watch/manual-refresh Adapter, never per-frame
    /// evaluation. A definition-registry revision change, an
    /// external-change-retryable Clip blocker, or a stale prepared resource
    /// requests refresh. Author-edit and definition blockers wait for those
    /// explicit state changes instead of causing background rebuild churn.
    pub fn dependency_refresh_required(
        &self,
    ) -> std::result::Result<bool, PreparedVisualProgramDependencyError> {
        if effect_registry_revision() != self.key.effect_registry_revision {
            return Ok(true);
        }
        match &self.timeline_grade {
            PreparedTimelineGrade::Ready(program) => {
                if !program.dependencies_are_current().map_err(|error| {
                    PreparedVisualProgramDependencyError {
                        sequence_id: self.key.sequence_id,
                        clip_id: None,
                        reason: format!("Timeline Grade: {error}"),
                    }
                })? {
                    return Ok(true);
                }
            }
            PreparedTimelineGrade::Blocked {
                retry: PreparedVisualBlockerRetry::ExternalChange,
                ..
            } => return Ok(true),
            PreparedTimelineGrade::None
            | PreparedTimelineGrade::Blocked {
                retry: PreparedVisualBlockerRetry::AuthorOrDefinitionChange,
                ..
            } => {}
        }
        for (clip_id, effects) in &self.clip_effects {
            match effects {
                PreparedClipEffects::Ready { program, .. } => {
                    if !program.dependencies_are_current().map_err(|error| {
                        PreparedVisualProgramDependencyError {
                            sequence_id: self.key.sequence_id,
                            clip_id: Some(*clip_id),
                            reason: format!("Clip {clip_id}: {error}"),
                        }
                    })? {
                        return Ok(true);
                    }
                }
                PreparedClipEffects::Blocked {
                    retry: PreparedVisualBlockerRetry::ExternalChange,
                    ..
                } => return Ok(true),
                PreparedClipEffects::Blocked {
                    retry: PreparedVisualBlockerRetry::AuthorOrDefinitionChange,
                    ..
                } => {}
            }
        }
        Ok(false)
    }

    fn dependencies_are_current(
        &self,
    ) -> std::result::Result<bool, PreparedVisualProgramDependencyError> {
        self.dependency_refresh_required().map(|required| !required)
    }
}

pub(crate) fn record_range_source(
    content: &ClipContent,
    reachability: &mut PreparedVisualRangeReachability,
) -> Result<()> {
    if let Some(asset_id) = content.media_asset_id() {
        reachability.media_asset_ids.push(asset_id);
    }
    if let ClipContent::BasicTitle { title } = content {
        title.validate_author_state()?;
        reachability.basic_title_font_queries.push(BasicTitleFontQuery::from_title(
            &title.evaluate(TimelineTime::ZERO)?,
        ));
    }
    Ok(())
}

/// Immutable proof that one prepared Program was checked against one exact
/// validated author snapshot.
///
/// Frame and range closure builders consume this binding instead of hashing
/// the complete Sequence author payload on every query. Only
/// [`PreparedVisualProgramCache::bind_author_snapshot`] and the checked
/// constructor can create a binding.
#[derive(Debug, Clone)]
pub struct PreparedVisualProgramBinding {
    author_snapshot: Option<PreparedVisualAuthorSnapshotIdentity>,
    program: Arc<PreparedVisualProgram>,
}

impl PreparedVisualProgramBinding {
    /// Validate a raw or independently assembled Sequence against a Program
    /// and create an unscoped binding.
    ///
    /// Production Preview should normally obtain bindings from
    /// [`PreparedVisualProgramCache::bind_author_snapshot`]. This checked
    /// Interface remains available for Export capture and scalar references
    /// that do not possess validated author-generation authority.
    pub fn checked(
        sequence: &Sequence,
        program: Arc<PreparedVisualProgram>,
    ) -> std::result::Result<Self, PreparedVisualProgramBindingError> {
        validate_program_identity(sequence, &program, true)?;
        Ok(Self { author_snapshot: None, program })
    }

    fn from_prepared(
        author_snapshot: PreparedVisualAuthorSnapshotIdentity,
        sequence: &Sequence,
        program: Arc<PreparedVisualProgram>,
    ) -> std::result::Result<Self, PreparedVisualProgramBindingError> {
        // The cache admits a Program prepared at one coherent registry revision.
        // A later registration cannot revoke its immutable definitions between
        // preparation and binding. The next cache lookup and dependency observer
        // still detect the new revision, just as they do after a cache hit.
        validate_program_identity(sequence, &program, false)?;
        Ok(Self { author_snapshot: Some(author_snapshot), program })
    }

    /// Validated immutable author snapshot that owns this binding.
    pub const fn author_snapshot(&self) -> Option<PreparedVisualAuthorSnapshotIdentity> {
        self.author_snapshot
    }

    /// Exact prepared Program retained by the binding.
    pub const fn program(&self) -> &Arc<PreparedVisualProgram> {
        &self.program
    }

    pub(crate) fn validate_for_sequence(
        &self,
        sequence: &Sequence,
    ) -> std::result::Result<(), PreparedVisualProgramBindingError> {
        validate_program_identity(sequence, &self.program, false)
    }
}

/// Failure to bind or consume an exact prepared visual Program.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("Sequence {sequence_id} prepared visual Program binding is invalid: {reason}")]
pub struct PreparedVisualProgramBindingError {
    /// Sequence expected by the binding consumer.
    pub sequence_id: SequenceId,
    /// Stable identity or author-state mismatch diagnostic.
    pub reason: String,
}

fn validate_program_identity(
    sequence: &Sequence,
    program: &PreparedVisualProgram,
    validate_author_fingerprint: bool,
) -> std::result::Result<(), PreparedVisualProgramBindingError> {
    if program.sequence_id() != sequence.id || program.sequence_revision() != sequence.revision {
        return Err(PreparedVisualProgramBindingError {
            sequence_id: sequence.id,
            reason: format!(
                "expected identity/revision {} {:?}, received {} {:?}",
                sequence.id,
                sequence.revision,
                program.sequence_id(),
                program.sequence_revision()
            ),
        });
    }
    if validate_author_fingerprint {
        let expected = prepared_visual_author_fingerprint(sequence).map_err(|error| {
            PreparedVisualProgramBindingError {
                sequence_id: sequence.id,
                reason: error.to_string(),
            }
        })?;
        if program.visual_author_fingerprint() != expected {
            return Err(PreparedVisualProgramBindingError {
                sequence_id: sequence.id,
                reason: "conservative visual-author fingerprint does not match".to_owned(),
            });
        }
    }
    Ok(())
}

fn transition_blocker_error(
    transition_id: VideoTransitionId,
    reason: impl std::fmt::Display,
) -> MondrianError {
    MondrianError::WorkflowStepFailed {
        step_id: "compile_video_transition".to_owned(),
        reason: format!("video Transition {transition_id} {reason}"),
    }
}

fn prepared_visual_program_retained_bytes_estimate(
    sequence: &Sequence,
    schedule: mondrian_timeline::PreparedVisualScheduleDiagnostics,
    clip_effects: &HashMap<ClipId, PreparedClipEffects>,
    transitions: &HashMap<VideoTransitionId, PreparedVisualTransition>,
) -> usize {
    // The schedule retains Track and Transition author data through COW
    // handles. Measure their heap allocations once for this owner; the
    // compact schedule indexes and executable programs are charged below.
    let mut author = mondrian_core::AuthoringFootprintCollector::new();
    let author_payload_bytes = author
        .collect(&sequence.video_tracks)
        .and_then(|()| author.collect(&sequence.video_transitions))
        .and_then(|()| author.collect(&sequence.scene_lights))
        .and_then(|()| author.collect(&sequence.scene_camera))
        .map_or(usize::MAX, |()| {
            usize::try_from(author.finish().total_bytes()).unwrap_or(usize::MAX)
        });
    let mut retained = std::mem::size_of::<PreparedVisualProgram>()
        .saturating_add(author_payload_bytes)
        .saturating_add(
            schedule
                .video_tracks
                .saturating_mul(std::mem::size_of::<usize>().saturating_mul(24)),
        )
        .saturating_add(
            schedule
                .clip_intervals
                .saturating_mul(std::mem::size_of::<usize>().saturating_mul(32)),
        )
        .saturating_add(
            schedule
                .transition_intervals
                .saturating_mul(std::mem::size_of::<usize>().saturating_mul(24)),
        );
    retained = retained.saturating_add(PreparedEffectProgram::retained_bytes_estimate_for_owner(
        clip_effects.values().filter_map(|prepared| match prepared {
            PreparedClipEffects::Ready { program, .. } => Some(program),
            PreparedClipEffects::Blocked { .. } => None,
        }),
    ));
    for prepared in clip_effects.values() {
        retained = retained.saturating_add(match prepared {
            PreparedClipEffects::Ready { author_fingerprint, analysis, .. } => author_fingerprint
                .len()
                .saturating_add(analysis.as_deref().map_or(0, std::mem::size_of_val))
                .saturating_add(std::mem::size_of::<PreparedClipEffects>()),
            PreparedClipEffects::Blocked { reason, .. } => {
                reason.len().saturating_add(std::mem::size_of::<PreparedClipEffects>())
            }
        });
    }
    for transition in transitions.values() {
        retained = retained.saturating_add(transition.retained_bytes_estimate());
    }
    retained
}

fn clip_effect_author_fingerprint(
    effects: &[mondrian_core::effect_data::EffectNode],
    masks: &[mondrian_core::mask_data::MaskComponent],
    working_color_space: mondrian_core::WorkingColorSpace,
) -> std::result::Result<[u8; 32], String> {
    let canonical = serde_json::to_vec(&(effects, masks, working_color_space))
        .map_err(|error| error.to_string())?;
    let mut hasher = Sha256::new();
    hasher.update(b"mondrian.visual-effect-author-fingerprint.v1");
    hasher.update((canonical.len() as u64).to_le_bytes());
    hasher.update(canonical);
    Ok(hasher.finalize().into())
}

/// Failure to build one immutable visual execution program.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PreparedVisualProgramError {
    /// The conservative visual author projection could not be encoded.
    #[error(transparent)]
    VisualAuthorFingerprint(#[from] PreparedVisualAuthorFingerprintError),
    /// Placement schedule preparation failed.
    #[error("Sequence {sequence_id} visual schedule preparation failed: {reason}")]
    Schedule {
        /// Sequence that failed.
        sequence_id: SequenceId,
        /// Underlying validated timeline error.
        reason: String,
    },
    /// The renderer could not create its shared source-only identity program.
    #[error("Sequence {sequence_id} identity Effect program preparation failed: {reason}")]
    IdentityProgram {
        /// Sequence that failed.
        sequence_id: SequenceId,
        /// Effect preparation diagnostic.
        reason: String,
    },
    /// Author state violated globally unique Clip identity.
    #[error("Sequence {sequence_id} contains duplicate Clip ID {clip_id}")]
    DuplicateClipId {
        /// Sequence that failed.
        sequence_id: SequenceId,
        /// Repeated Clip identity.
        clip_id: ClipId,
    },
    /// Author state violated globally unique visual Transition identity.
    #[error("Sequence {sequence_id} contains duplicate visual Transition ID {transition_id}")]
    DuplicateTransitionId {
        /// Sequence that failed.
        sequence_id: SequenceId,
        /// Repeated Transition identity.
        transition_id: VideoTransitionId,
    },
    /// Complete Effect/Mask author semantics could not be canonically encoded.
    #[error("Sequence {sequence_id} Clip {clip_id} Effect author fingerprint failed: {reason}")]
    AuthorFingerprint {
        /// Sequence that failed.
        sequence_id: SequenceId,
        /// Clip whose author state could not be encoded.
        clip_id: ClipId,
        /// Canonical encoding diagnostic.
        reason: String,
    },
    /// Definitions changed while immutable programs were being bound.
    #[error(
        "Sequence {sequence_id} Effect registry changed during preparation ({before} -> {after})"
    )]
    EffectRegistryChanged {
        /// Sequence that failed.
        sequence_id: SequenceId,
        /// Revision sampled before preparation.
        before: u64,
        /// Revision sampled after preparation.
        after: u64,
    },
}

/// Failure to bind one validated immutable author snapshot to resident visual
/// execution state.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PreparedVisualProgramBindError {
    /// Program preparation failed.
    #[error(transparent)]
    Preparation(#[from] PreparedVisualProgramError),
    /// The resulting Program did not match the supplied author snapshot.
    #[error(transparent)]
    Binding(#[from] PreparedVisualProgramBindingError),
    /// The exact Program exceeded the cache's active residency grant.
    ///
    /// The failure is retained for the same author snapshot, Sequence
    /// revision, and Effect registry revision so a frame loop cannot repeatedly
    /// compile an unadmittable Program.
    #[error(
        "Sequence {sequence_id} prepared visual Program requires {required_bytes} bytes, exceeding the {maximum_bytes}-byte residency grant"
    )]
    ResidencyRejected {
        /// Sequence whose mandatory Program could not be retained.
        sequence_id: SequenceId,
        /// Conservative stable Program charge.
        required_bytes: usize,
        /// Current Program-cache byte grant.
        maximum_bytes: usize,
    },
}

/// Explicit low-frequency dependency revalidation failure.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("Sequence {sequence_id} visual dependency revalidation failed: {reason}")]
pub struct PreparedVisualProgramDependencyError {
    /// Prepared Sequence.
    pub sequence_id: SequenceId,
    /// Clip that owns the resource, or `None` for the Timeline Grade.
    pub clip_id: Option<ClipId>,
    /// Resource Adapter diagnostic.
    pub reason: String,
}

/// Current and cumulative evidence for one bounded visual-program cache.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct PreparedVisualProgramCacheDiagnostics {
    /// Current retained programs.
    pub entries: usize,
    /// Configured maximum retained programs.
    pub max_entries: usize,
    /// Conservative logical bytes retained by current programs.
    pub retained_bytes: usize,
    /// Configured conservative logical byte budget.
    pub max_retained_bytes: usize,
    /// Exact Sequence/definition revision hits.
    pub hits: u64,
    /// Successfully prepared cache misses.
    pub misses: u64,
    /// Programs evicted by capacity, revision, or explicit invalidation.
    pub evictions: u64,
    /// Prepared programs returned to the caller but not retained because one
    /// program exceeded the current grant or retention was disabled.
    pub rejected_residency: u64,
    /// Authoring/Open-lifetime scope rotations.
    pub scope_rotations: u64,
    /// Exact validated author-snapshot binding hits that avoided canonical
    /// author serialization and Program-cache lookup.
    pub author_snapshot_binding_hits: u64,
    /// Exact validated author-snapshot binding misses.
    pub author_snapshot_binding_misses: u64,
    /// Author-snapshot changes that retired the prior hot binding set.
    pub author_snapshot_binding_rotations: u64,
    /// Canonical visual-author fingerprints computed by this cache.
    pub author_fingerprint_evaluations: u64,
    /// Repeated exact-snapshot preparation failures served without retrying
    /// preparation on the frame path.
    pub author_snapshot_failure_hits: u64,
}

/// Entry and conservative logical-byte grant for one visual-program owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreparedVisualProgramCacheConfig {
    /// Maximum exact Sequence/definition revisions retained. The separate
    /// negative cache is also bounded by this many small diagnostic records.
    pub max_entries: usize,
    /// Maximum aggregate conservative logical bytes retained.
    pub max_retained_bytes: usize,
    /// Owner-local prepared LUT entry/byte grant.
    pub lut_cache: LutPreparationCacheConfig,
}

impl PreparedVisualProgramCacheConfig {
    /// Construct an explicit two-dimensional residency grant.
    pub const fn new(max_entries: usize, max_retained_bytes: usize) -> Self {
        Self {
            max_entries,
            max_retained_bytes,
            lut_cache: LutPreparationCacheConfig::new(8, 64 * 1024 * 1024),
        }
    }

    /// Replace the owner-local LUT preparation grant.
    pub const fn with_lut_cache(mut self, lut_cache: LutPreparationCacheConfig) -> Self {
        self.lut_cache = lut_cache;
        self
    }
}

impl Default for PreparedVisualProgramCacheConfig {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_PREPARED_VISUAL_PROGRAM_CACHE_CAPACITY,
            max_retained_bytes: DEFAULT_PREPARED_VISUAL_PROGRAM_CACHE_BYTES,
            lut_cache: LutPreparationCacheConfig::new(8, 64 * 1024 * 1024),
        }
    }
}

#[derive(Debug, Clone)]
struct AuthorSnapshotProgramBinding {
    key: ScopedPreparedVisualProgramKey,
    binding: PreparedVisualProgramBinding,
}

#[derive(Debug, Clone)]
struct AuthorSnapshotBindingFailure {
    sequence_revision: SequenceRevision,
    effect_registry_revision: u64,
    error: PreparedVisualProgramBindError,
}

/// Consumer-owned, bounded cache of immutable visual execution programs.
///
/// Raw [`Self::prepare`] lookups validate the Sequence revision, its versioned
/// visual-author fingerprint, and the Effect-registry revision. Validated
/// author-snapshot bindings compute that fingerprint only on the first lookup
/// for each Sequence in a generation, then validate immutable snapshot,
/// revision, registry, cache scope, and resident Program identity in constant
/// time. Revisions remain meaningful only inside one caller-defined
/// Authoring/Open lifetime. A long-lived consumer must call
/// [`Self::rotate_scope`] before evaluating another authoring lifetime, even
/// when durable Project, Sequence, Track, and Clip IDs happen to match.
///
/// External files are revalidated only through
/// [`Self::revalidate_dependencies`], which is intentionally a low-frequency
/// file-watch/manual-refresh Seam and must not run once per frame.
pub struct PreparedVisualProgramCache {
    config: PreparedVisualProgramCacheConfig,
    auxiliary_preview: bool,
    lut_cache: LutPreparationCache,
    color_engine: Arc<ColorEngine>,
    color_engine_identity: [u8; 32],
    retained_bytes: usize,
    scope_generation: u64,
    entries: HashMap<ScopedPreparedVisualProgramKey, Arc<PreparedVisualProgram>>,
    recency: VecDeque<ScopedPreparedVisualProgramKey>,
    hits: u64,
    misses: u64,
    evictions: u64,
    rejected_residency: u64,
    scope_rotations: u64,
    author_snapshot: Option<PreparedVisualAuthorSnapshotIdentity>,
    author_snapshot_bindings: HashMap<SequenceId, AuthorSnapshotProgramBinding>,
    // Most recent first. Failure traffic must not evict a usable program.
    author_snapshot_failures: VecDeque<(SequenceId, AuthorSnapshotBindingFailure)>,
    author_snapshot_binding_hits: u64,
    author_snapshot_binding_misses: u64,
    author_snapshot_binding_rotations: u64,
    author_fingerprint_evaluations: u64,
    author_snapshot_failure_hits: u64,
}

impl PreparedVisualProgramCache {
    /// Construct a bounded cache with the default byte grant.
    pub fn new(capacity: usize) -> Self {
        Self::with_config(PreparedVisualProgramCacheConfig {
            max_entries: capacity,
            ..PreparedVisualProgramCacheConfig::default()
        })
    }

    /// Construct a cache from an explicit entry-and-byte grant.
    pub fn with_config(config: PreparedVisualProgramCacheConfig) -> Self {
        Self::with_auxiliary_policy(config, false)
    }

    /// Construct an isolated Preview cache. Its policy cannot be changed by
    /// reconfiguration, author-snapshot binding, or dependency refresh.
    pub fn for_auxiliary_preview() -> Self {
        Self::with_auxiliary_preview_config(PreparedVisualProgramCacheConfig::default())
    }

    /// Preview cache with an explicit entry-and-byte grant.
    pub fn with_auxiliary_preview_config(config: PreparedVisualProgramCacheConfig) -> Self {
        Self::with_auxiliary_policy(config, true)
    }

    fn with_auxiliary_policy(
        config: PreparedVisualProgramCacheConfig,
        auxiliary_preview: bool,
    ) -> Self {
        let color_engine = Arc::new(ColorEngine::mondrian_standard());
        let color_engine_identity = crate::ocio_gpu::effect_color_engine_identity(&color_engine);
        Self {
            config,
            auxiliary_preview,
            lut_cache: LutPreparationCache::new(config.lut_cache),
            color_engine,
            color_engine_identity,
            retained_bytes: 0,
            scope_generation: 0,
            entries: HashMap::new(),
            recency: VecDeque::new(),
            hits: 0,
            misses: 0,
            evictions: 0,
            rejected_residency: 0,
            scope_rotations: 0,
            author_snapshot: None,
            author_snapshot_bindings: HashMap::new(),
            author_snapshot_failures: VecDeque::new(),
            author_snapshot_binding_hits: 0,
            author_snapshot_binding_misses: 0,
            author_snapshot_binding_rotations: 0,
            author_fingerprint_evaluations: 0,
            author_snapshot_failure_hits: 0,
        }
    }

    /// Scope subsequent program preparation to the exact project engine.
    /// A changed engine retires resident bindings and negative admissions.
    pub fn bind_project_color_engine(&mut self, color_engine: &ColorEngine) {
        if self.color_engine.as_ref() == color_engine {
            return;
        }
        self.rotate_scope();
        self.color_engine_identity = crate::ocio_gpu::effect_color_engine_identity(color_engine);
        self.color_engine = Arc::new(color_engine.clone());
    }

    /// Apply a new grant online, trim residency, and retire grant-bound
    /// negative admission evidence.
    pub fn reconfigure(&mut self, config: PreparedVisualProgramCacheConfig) {
        if self.config == config {
            return;
        }
        self.config = config;
        self.lut_cache.reconfigure(config.lut_cache);
        self.trim_to_config();
        self.author_snapshot_failures.retain(|(_, failure)| {
            !matches!(
                &failure.error,
                PreparedVisualProgramBindError::ResidencyRejected { .. }
            )
        });
        self.author_snapshot_failures.truncate(config.max_entries);
    }

    /// Start a fresh Authoring/Open lifetime and retire every prior program.
    ///
    /// Scope rotation and residency retirement are one cache operation. The
    /// scoped address also prevents old entries from authorizing a hit if the
    /// clearing implementation is changed later.
    pub fn rotate_scope(&mut self) {
        self.scope_generation = self.scope_generation.wrapping_add(1);
        self.scope_rotations = self.scope_rotations.saturating_add(1);
        self.evictions = self.evictions.saturating_add(self.entries.len() as u64);
        self.entries.clear();
        self.recency.clear();
        self.retained_bytes = 0;
        self.lut_cache.clear();
        self.author_snapshot = None;
        self.author_snapshot_bindings.clear();
        self.author_snapshot_failures.clear();
    }

    /// Bind one exact validated author snapshot to a resident Program.
    ///
    /// The first request in an author generation performs the conservative
    /// fingerprint and ordinary Program-cache admission. Later current-frame,
    /// prefetch, and range queries reuse this binding without serializing the
    /// complete Sequence again. Sequence revision, Effect-registry revision,
    /// cache scope, and exact resident Program identity are still checked on
    /// every hit.
    pub fn bind_author_snapshot(
        &mut self,
        author_snapshot: PreparedVisualAuthorSnapshotIdentity,
        sequence: &Sequence,
    ) -> std::result::Result<PreparedVisualProgramBinding, PreparedVisualProgramBindError> {
        self.activate_author_snapshot(author_snapshot);
        let registry_revision = effect_registry_revision();

        if let Some(cached) = self.author_snapshot_bindings.get(&sequence.id).cloned() {
            let exact_resident = cached.key.scope_generation == self.scope_generation
                && cached.key.program.sequence_revision == sequence.revision
                && cached.key.program.effect_registry_revision == registry_revision
                && self
                    .entries
                    .get(&cached.key)
                    .is_some_and(|resident| Arc::ptr_eq(resident, cached.binding.program()))
                && cached.binding.author_snapshot() == Some(author_snapshot)
                && cached.binding.validate_for_sequence(sequence).is_ok();
            if exact_resident {
                self.author_snapshot_binding_hits =
                    self.author_snapshot_binding_hits.saturating_add(1);
                self.touch(cached.key);
                return Ok(cached.binding);
            }
            self.author_snapshot_bindings.remove(&sequence.id);
        }

        if let Some(index) =
            self.author_snapshot_failures.iter().position(|(id, _)| *id == sequence.id)
            && let Some((id, failure)) = self.author_snapshot_failures.remove(index)
            && failure.sequence_revision == sequence.revision
            && failure.effect_registry_revision == registry_revision
        {
            self.author_snapshot_failure_hits = self.author_snapshot_failure_hits.saturating_add(1);
            let error = failure.error.clone();
            self.author_snapshot_failures.push_front((id, failure));
            return Err(error);
        }
        self.author_snapshot_binding_misses = self.author_snapshot_binding_misses.saturating_add(1);

        let program = match self.prepare(sequence) {
            Ok(program) => program,
            Err(error) => {
                let error = PreparedVisualProgramBindError::Preparation(error);
                self.retain_author_snapshot_failure(
                    sequence.id,
                    sequence.revision,
                    registry_revision,
                    error.clone(),
                );
                return Err(error);
            }
        };
        let key = ScopedPreparedVisualProgramKey::new(self.scope_generation, program.key);
        if !self.entries.get(&key).is_some_and(|resident| Arc::ptr_eq(resident, &program)) {
            let error = PreparedVisualProgramBindError::ResidencyRejected {
                sequence_id: sequence.id,
                required_bytes: program.retained_bytes_estimate(),
                maximum_bytes: self.config.max_retained_bytes,
            };
            self.retain_author_snapshot_failure(
                sequence.id,
                sequence.revision,
                registry_revision,
                error.clone(),
            );
            return Err(error);
        }
        let binding =
            PreparedVisualProgramBinding::from_prepared(author_snapshot, sequence, program)?;
        self.author_snapshot_bindings.insert(
            sequence.id,
            AuthorSnapshotProgramBinding { key, binding: binding.clone() },
        );
        Ok(binding)
    }

    /// Return the exact prepared program for current author and definition
    /// revisions. Preparation failure leaves all prior entries intact.
    pub fn prepare(
        &mut self,
        sequence: &Sequence,
    ) -> std::result::Result<Arc<PreparedVisualProgram>, PreparedVisualProgramError> {
        self.author_fingerprint_evaluations = self.author_fingerprint_evaluations.saturating_add(1);
        let visual_author_fingerprint = prepared_visual_author_fingerprint(sequence)?;
        let mut retries = 0;
        loop {
            match self.prepare_once(sequence, visual_author_fingerprint) {
                Err(PreparedVisualProgramError::EffectRegistryChanged { .. })
                    if retries + 1 < MAX_VISUAL_DEFINITION_BIND_RETRIES =>
                {
                    retries += 1;
                }
                result => return result,
            }
        }
    }

    fn prepare_once(
        &mut self,
        sequence: &Sequence,
        visual_author_fingerprint: [u8; 32],
    ) -> std::result::Result<Arc<PreparedVisualProgram>, PreparedVisualProgramError> {
        let program_key = PreparedVisualProgramKey::for_sequence_with_author_fingerprint(
            sequence,
            visual_author_fingerprint,
            self.color_engine_identity,
            self.auxiliary_preview,
        );
        let key = ScopedPreparedVisualProgramKey::new(self.scope_generation, program_key);
        if let Some(program) = self.entries.get(&key).cloned() {
            self.hits = self.hits.saturating_add(1);
            self.touch(key);
            return Ok(program);
        }

        let previous = self
            .entries
            .iter()
            .find(|(candidate_key, candidate)| {
                candidate_key.scope_generation == self.scope_generation
                    && candidate.sequence_id() == sequence.id
                    && candidate.effect_registry_revision() == program_key.effect_registry_revision
                    && candidate.key.auxiliary_preview == program_key.auxiliary_preview
                    && candidate.key.auxiliary_source_view == program_key.auxiliary_source_view
                    && candidate.key.color_engine_identity == program_key.color_engine_identity
            })
            .map(|(_, candidate)| candidate)
            .cloned();
        let program = Arc::new(PreparedVisualProgram::prepare_reusing_with_key(
            sequence,
            previous.as_deref(),
            &self.lut_cache,
            &self.color_engine,
            program_key,
        )?);
        let prepared_key = ScopedPreparedVisualProgramKey::new(self.scope_generation, program.key);
        self.misses = self.misses.saturating_add(1);
        self.evict_obsolete_revisions(prepared_key);
        let program_bytes = program.retained_bytes_estimate();
        if self.config.max_entries == 0 || program_bytes > self.config.max_retained_bytes {
            self.rejected_residency = self.rejected_residency.saturating_add(1);
            return Ok(program);
        }
        self.trim_for_incoming(program_bytes);
        self.entries.insert(prepared_key, Arc::clone(&program));
        self.recency.push_back(prepared_key);
        self.retained_bytes = self.retained_bytes.saturating_add(program_bytes);
        Ok(program)
    }

    /// Explicitly revalidate immutable external resources for one Sequence.
    ///
    /// Stale programs are evicted and rebuilt on the next request. Unreadable
    /// resources also evict the program before returning diagnostic evidence.
    pub fn revalidate_dependencies(
        &mut self,
        sequence_id: SequenceId,
    ) -> std::result::Result<bool, PreparedVisualProgramDependencyError> {
        let keys = self
            .entries
            .keys()
            .copied()
            .filter(|key| key.program.sequence_id == sequence_id)
            .collect::<Vec<_>>();
        let mut all_current = true;
        for key in keys {
            let Some(program) = self.entries.get(&key) else {
                continue;
            };
            let current = program.dependencies_are_current();
            match current {
                Ok(true) => {}
                Ok(false) => {
                    all_current = false;
                    self.remove(key);
                }
                Err(error) => {
                    self.remove(key);
                    return Err(error);
                }
            }
        }
        Ok(all_current)
    }

    /// Drop every revision for one Sequence.
    pub fn invalidate_sequence(&mut self, sequence_id: SequenceId) {
        self.author_snapshot_bindings.remove(&sequence_id);
        self.author_snapshot_failures.retain(|(id, _)| *id != sequence_id);
        let keys = self
            .entries
            .keys()
            .copied()
            .filter(|key| key.program.sequence_id == sequence_id)
            .collect::<Vec<_>>();
        for key in keys {
            self.remove(key);
        }
    }

    /// Drop all retained programs while preserving cumulative evidence.
    pub fn clear(&mut self) {
        self.evictions = self.evictions.saturating_add(self.entries.len() as u64);
        self.entries.clear();
        self.recency.clear();
        self.retained_bytes = 0;
        self.lut_cache.clear();
        self.author_snapshot_bindings.clear();
        self.author_snapshot_failures.clear();
    }

    /// Return bounded residency and reuse evidence.
    pub fn diagnostics(&self) -> PreparedVisualProgramCacheDiagnostics {
        PreparedVisualProgramCacheDiagnostics {
            entries: self.entries.len(),
            max_entries: self.config.max_entries,
            retained_bytes: self.retained_bytes,
            max_retained_bytes: self.config.max_retained_bytes,
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
            rejected_residency: self.rejected_residency,
            scope_rotations: self.scope_rotations,
            author_snapshot_binding_hits: self.author_snapshot_binding_hits,
            author_snapshot_binding_misses: self.author_snapshot_binding_misses,
            author_snapshot_binding_rotations: self.author_snapshot_binding_rotations,
            author_fingerprint_evaluations: self.author_fingerprint_evaluations,
            author_snapshot_failure_hits: self.author_snapshot_failure_hits,
        }
    }

    fn activate_author_snapshot(&mut self, author_snapshot: PreparedVisualAuthorSnapshotIdentity) {
        if self.author_snapshot == Some(author_snapshot) {
            return;
        }
        if self.author_snapshot.is_some() {
            self.author_snapshot_binding_rotations =
                self.author_snapshot_binding_rotations.saturating_add(1);
        }
        self.author_snapshot = Some(author_snapshot);
        self.author_snapshot_bindings.clear();
        self.author_snapshot_failures.clear();
    }

    fn retain_author_snapshot_failure(
        &mut self,
        sequence_id: SequenceId,
        sequence_revision: SequenceRevision,
        effect_registry_revision: u64,
        error: PreparedVisualProgramBindError,
    ) {
        if self.config.max_entries == 0 {
            return;
        }
        self.author_snapshot_failures.truncate(self.config.max_entries - 1);
        self.author_snapshot_failures.push_front((
            sequence_id,
            AuthorSnapshotBindingFailure { sequence_revision, effect_registry_revision, error },
        ));
    }

    fn touch(&mut self, key: ScopedPreparedVisualProgramKey) {
        self.recency.retain(|candidate| *candidate != key);
        self.recency.push_back(key);
    }

    fn remove(&mut self, key: ScopedPreparedVisualProgramKey) {
        self.author_snapshot_bindings.retain(|_, binding| binding.key != key);
        if let Some(program) = self.entries.remove(&key) {
            self.retained_bytes =
                self.retained_bytes.saturating_sub(program.retained_bytes_estimate());
            self.evictions = self.evictions.saturating_add(1);
        }
        self.recency.retain(|candidate| *candidate != key);
    }

    fn trim_for_incoming(&mut self, incoming_bytes: usize) {
        while self.entries.len() >= self.config.max_entries
            || self.retained_bytes.saturating_add(incoming_bytes) > self.config.max_retained_bytes
        {
            let Some(stale) = self.recency.front().copied() else {
                break;
            };
            self.remove(stale);
        }
    }

    fn trim_to_config(&mut self) {
        while self.entries.len() > self.config.max_entries
            || self.retained_bytes > self.config.max_retained_bytes
        {
            let Some(stale) = self.recency.front().copied() else {
                break;
            };
            self.remove(stale);
        }
    }

    fn evict_obsolete_revisions(&mut self, current: ScopedPreparedVisualProgramKey) {
        let stale = self
            .entries
            .keys()
            .copied()
            .filter(|candidate| {
                candidate.scope_generation == current.scope_generation
                    && candidate.program.sequence_id == current.program.sequence_id
                    && *candidate != current
            })
            .collect::<Vec<_>>();
        for key in stale {
            self.remove(key);
        }
    }
}

impl Default for PreparedVisualProgramCache {
    fn default() -> Self {
        Self::new(DEFAULT_PREPARED_VISUAL_PROGRAM_CACHE_CAPACITY)
    }
}

#[cfg(test)]
pub(crate) fn with_stable_effect_registry<T>(mut operation: impl FnMut() -> Option<T>) -> T {
    for _ in 0..64 {
        let before = effect_registry_revision();
        let Some(result) = operation() else {
            continue;
        };
        if effect_registry_revision() == before {
            return result;
        }
    }
    panic!("Effect registry did not stabilize during cache test")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::timeline_render_plan::evaluate_timeline_render_plan;
    use crate::{
        admit_timeline_render_plan_for_cpu_compositor, evaluate_prepared_visual_program,
        TimelineEvaluationRequest, TimelineRenderPlan, TimelineRenderPlanElement,
    };
    use mondrian_core::automation::{ParameterResourceReference, PropertyValue};
    use mondrian_core::{AssetId, Color, FramePosition, Rational, TimelineTimeRange};
    use mondrian_effects::{
        effect_registry_revision, register_effect_definition, EffectColorDomainContract,
        EffectDefinition, EffectDeterminism, EffectExecutionContract, EffectExecutionModes,
        EffectGraphTopology, EffectNode, EffectNodeExt, EffectResourceLifetime,
        EffectRoiPropagation, EffectStateModel, EffectTemporalInputExtent, EffectTemporalSpan,
        EffectType,
    };
    use mondrian_timeline::{Clip, Track, VideoTransition, VideoTransitionType};
    #[path = "registered_transitions.rs"]
    mod registered_transitions;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn tt(frame: i64, rate: Rational) -> TimelineTime {
        TimelineTime::from_frame_position(FramePosition::new(frame, rate)).expect("valid test time")
    }

    fn fp(sequence: &Sequence, frame: i64) -> FramePosition {
        FramePosition::new(frame, sequence.time_base())
    }

    pub(crate) fn prepare_stable(sequence: &Sequence) -> PreparedVisualProgram {
        for _ in 0..32 {
            match PreparedVisualProgram::prepare(sequence) {
                Ok(program) => return program,
                Err(PreparedVisualProgramError::EffectRegistryChanged { .. }) => {}
                Err(error) => panic!("visual preparation failed: {error}"),
            }
        }
        panic!("Effect registry did not stabilize during test")
    }

    #[test]
    fn effect_only_mask_uses_identity_without_consumers_and_prepares_masked_fill() {
        use mondrian_core::mask_data::{MaskComponent, MaskEvaluation, MaskParticipation};

        let mut sequence = single_solid_sequence(None);
        let mut mask = MaskComponent::new("Geometry".into(), MaskEvaluation::default());
        mask.participation = MaskParticipation::EffectOnly;
        let clip = &mut sequence.video_tracks[0].clips[0];
        let clip_id = clip.id;
        clip.add_mask_component(mask);

        let prepared = prepare_stable(&sequence);
        let PreparedClipEffects::Ready { program, .. } = &prepared.clip_effects[&clip_id] else {
            panic!("geometry alone must admit the clip");
        };
        assert!(program.frame_context().is_none());
        assert_eq!(
            program.evaluate(TimelineTime::ZERO).unwrap().graph().nodes.len(),
            1
        );

        let mut fill: EffectNode = EffectNodeExt::with_defaults(EffectType::Fill);
        let parameter = EffectType::Fill.parameter_id("fill_mask").unwrap();
        fill.set_static_value_by_parameter(&parameter, PropertyValue::Float(1.0))
            .unwrap();
        sequence.video_tracks[0].clips[0].add_effect_node(fill);
        let prepared = prepare_stable(&sequence);
        let PreparedClipEffects::Ready { program, .. } = &prepared.clip_effects[&clip_id] else {
            panic!("Fill must read the geometry-only mask");
        };
        assert!(program.frame_context().is_some());
        let graph = program.evaluate(TimelineTime::ZERO).unwrap();
        assert!(graph.graph().nodes.iter().any(|node| matches!(
            node.kind,
            mondrian_effects::EffectGraphNodeKind::MaskSource { .. }
        )));
        assert!(!graph.graph().nodes.iter().any(|node| matches!(
            node.kind,
            mondrian_effects::EffectGraphNodeKind::MatteMix { .. }
        )));
    }

    #[test]
    fn auxiliary_preview_policy_stays_isolated_across_cache_binding_and_reconfiguration() {
        let sequence = single_solid_sequence(None);
        let mut strict = PreparedVisualProgramCache::default();
        let mut preview = PreparedVisualProgramCache::for_auxiliary_preview();
        let snapshot = PreparedVisualAuthorSnapshotIdentity::new(31);
        let strict_binding =
            with_stable_effect_registry(|| strict.bind_author_snapshot(snapshot, &sequence).ok());
        let preview_binding =
            with_stable_effect_registry(|| preview.bind_author_snapshot(snapshot, &sequence).ok());
        assert!(!strict_binding.program().auxiliary_preview_enabled());
        assert!(preview_binding.program().auxiliary_preview_enabled());
        assert_ne!(strict_binding.program().key, preview_binding.program().key);
        preview.reconfigure(PreparedVisualProgramCacheConfig::new(8, 128 * 1024 * 1024));
        preview.rotate_scope();
        let rebound =
            with_stable_effect_registry(|| preview.bind_author_snapshot(snapshot, &sequence).ok());
        assert!(rebound.program().auxiliary_preview_enabled());
        assert!(!Arc::ptr_eq(preview_binding.program(), rebound.program()));
        strict_binding.program().preflight_frame(0).unwrap();
        assert!(rebound.program().preflight_frame(0).is_err());
    }

    #[test]
    fn three_way_color_viewer_split_is_isolated_from_export_and_reference_output() {
        let ty = EffectType::ColorWheel;
        let mut effect = EffectNode::with_defaults(ty.clone());
        for (key, value) in [
            ("output_black_level", PropertyValue::Float(64.)),
            ("split_view", PropertyValue::Bool(true)),
        ] {
            effect
                .set_static_value_by_parameter(&ty.parameter_id(key).unwrap(), value)
                .unwrap();
        }
        let sequence = single_solid_sequence(Some(effect));
        let snapshot = PreparedVisualAuthorSnapshotIdentity::new(32);
        let mut strict = PreparedVisualProgramCache::default();
        let mut preview = PreparedVisualProgramCache::for_auxiliary_preview();
        let strict =
            with_stable_effect_registry(|| strict.bind_author_snapshot(snapshot, &sequence).ok());
        let preview =
            with_stable_effect_registry(|| preview.bind_author_snapshot(snapshot, &sequence).ok());
        let position = fp(&sequence, 1);
        let viewer = TimelineEvaluationRequest::preview(position, 1.);
        let controls = |program: &PreparedVisualProgram, request| {
            let plan = evaluate_prepared_visual_program(program, request).unwrap();
            let TimelineRenderPlanElement::SolidColor(solid) = &plan.elements[0] else {
                panic!("expected the graded solid");
            };
            let pipeline =
                mondrian_effects::lower_effect_graph_to_gpu_pipeline(&solid.effect_graph).unwrap();
            let [mondrian_effects::EffectGpuStage::Spatial {
                pass: mondrian_effects::EffectGpuSpatialPass::ThreeWayColor { grade },
                ..
            }] = pipeline.stages()
            else {
                panic!("expected a single spatial grade");
            };
            grade.gpu_controls()
        };
        let split = controls(preview.program(), viewer);
        assert_eq!([split[9][3], split[11][3]], [0.5, 0.]);
        let mut full = split;
        full[9][3] = 0.;
        for request in [
            TimelineEvaluationRequest::export(position),
            TimelineEvaluationRequest::reference_output(position),
        ] {
            assert!(evaluate_prepared_visual_program(preview.program(), request).is_err());
            assert_eq!(controls(strict.program(), request), full);
        }
        assert_eq!(controls(preview.program(), viewer), split);
    }

    #[test]
    fn auxiliary_preview_program_is_refused_by_export_even_without_missing_inputs() {
        let sequence = single_solid_sequence(None);
        let program = with_stable_effect_registry(|| {
            PreparedVisualProgram::prepare_for_auxiliary_preview(&sequence).ok()
        });
        let position = fp(&sequence, 0);
        evaluate_prepared_visual_program(
            &program,
            TimelineEvaluationRequest::preview(position, 1.0),
        )
        .expect("Preview can execute its isolated policy");
        for request in [
            TimelineEvaluationRequest::export(position),
            TimelineEvaluationRequest::reference_output(position),
        ] {
            let error = evaluate_prepared_visual_program(&program, request).unwrap_err();
            assert!(error.to_string().contains("auxiliary Preview program"));
            let mut scratch = crate::TimelineCompositeScratch::default();
            assert!(scratch.evaluate_prepared_visual_program(&program, request).is_err());
        }
        assert!(program.preflight().is_err());
    }

    pub(crate) fn auxiliary_preview_matte(
        reference: mondrian_core::VisualSourceReference,
    ) -> EffectNode {
        use mondrian_core::{ColorFrameAlpha, PropertyBag, PropertyDescriptor};
        use mondrian_effects::*;
        let kind = EffectType::External(format!(
            "test.visual.auxiliary.{}",
            mondrian_core::EffectId::new()
        ));
        let parameter = kind.parameter_id("source").unwrap();
        let mut properties = PropertyBag::default();
        properties.define(
            PropertyDescriptor::new(
                "source",
                "Picture source",
                PropertyValue::VisualSource(reference),
            )
            .with_parameter_id(parameter.clone()),
        );
        let mut contract = cpu_float_contract();
        if let Some(retime) = reference.retime().filter(|retime| !retime.time_offset.is_zero()) {
            let offset = retime.time_offset;
            if offset.is_negative() {
                contract.temporal_input.past =
                    EffectTemporalSpan::Finite(TimelineTime::ZERO.checked_sub(offset).unwrap());
            } else {
                contract.temporal_input.future = EffectTemporalSpan::Finite(offset);
            }
        }
        register_effect_definition(
            EffectDefinition::new(
                kind.key(),
                "Preview matte",
                properties,
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(contract)
            .with_branching_graph_builder(Arc::new(move |effect, _, builder| {
                let input = builder.current_output();
                let auxiliary = builder.append_visual_source_input(
                    effect,
                    &parameter,
                    EffectValueFormat::new(
                        EffectWorkingPrecision::Float32,
                        EffectColorDomain::SceneLinearRgb,
                        ColorFrameAlpha::StraightCoverage,
                    ),
                    EffectColorDomainContract::SCENE_LINEAR,
                )?;
                let output = builder.add_auxiliary_effect_with_role(
                    input,
                    auxiliary,
                    EffectRenderOp::Fill {
                        grade: FillGrade::new(0.0, 0.0, false, [1.0, 0.0, 0.0], 1.0).unwrap(),
                    },
                    AuxiliaryRole::Matte,
                );
                builder.set_current_output(output);
                Ok(())
            })),
        )
        .unwrap();
        instantiate_effect_node(kind).unwrap()
    }

    #[test]
    fn auxiliary_preview_re_evaluates_frozen_consumers_and_restores_the_original_graph() {
        use mondrian_core::{VisualSourceReference, VisualSourceRetime};
        use mondrian_effects::AuxiliaryPreviewFallbackCause;
        let missing = VisualSourceReference::Asset {
            asset_id: AssetId::new(),
            retime: VisualSourceRetime::default(),
        };
        let available = VisualSourceReference::Asset {
            asset_id: AssetId::new(),
            retime: VisualSourceRetime::default(),
        };
        let first = auxiliary_preview_matte(missing);
        let second = auxiliary_preview_matte(available);
        let mut sequence = single_solid_sequence(Some(first.clone()));
        sequence.video_tracks[0].clips[0].add_effect_node(second);
        let author = serde_json::to_value(&sequence).unwrap();
        let preview = with_stable_effect_registry(|| {
            PreparedVisualProgram::prepare_for_auxiliary_preview(&sequence).ok()
        });
        let strict = prepare_stable(&sequence);
        let request = TimelineEvaluationRequest::preview(fp(&sequence, 1), 1.0);
        let evaluate = |refs: &[VisualSourceReference]| {
            crate::evaluate_prepared_visual_program_for_auxiliary_preview(&preview, request, refs)
                .unwrap()
        };
        let original = evaluate(&[]);
        let degraded = evaluate(&[missing]);
        let restored = evaluate(&[]);
        let graph = |plan: &TimelineRenderPlan| match &plan.elements[0] {
            TimelineRenderPlanElement::SolidColor(solid) => Arc::clone(&solid.effect_graph),
            other => panic!("expected solid, got {other:?}"),
        };
        assert_eq!(graph(&original).auxiliary_inputs().len(), 2);
        assert_eq!(graph(&degraded).auxiliary_inputs().len(), 1);
        assert_eq!(
            graph(&degraded).auxiliary_source_bindings().next().unwrap().reference(),
            available
        );
        let degraded_graph = graph(&degraded);
        let notices = degraded_graph.auxiliary_preview_fallbacks().collect::<Vec<_>>();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].effect_id(), first.id);
        assert_eq!(
            notices[0].cause(),
            AuxiliaryPreviewFallbackCause::Unavailable
        );
        assert_eq!(
            graph(&original).semantic_fingerprint(),
            graph(&restored).semantic_fingerprint()
        );
        assert!(graph(&restored).auxiliary_preview_fallbacks().next().is_none());
        assert!(
            crate::evaluate_prepared_visual_program_for_auxiliary_preview(
                &strict,
                request,
                &[missing]
            )
            .is_err()
        );
        assert_eq!(serde_json::to_value(&sequence).unwrap(), author);
    }

    #[test]
    fn auxiliary_preview_unbound_source_is_diagnosed_before_frame_preparation() {
        let effect = auxiliary_preview_matte(mondrian_core::VisualSourceReference::Unbound);
        let sequence = single_solid_sequence(Some(effect.clone()));
        let strict = prepare_stable(&sequence);
        assert_eq!(strict.blockers().len(), 1);
        let preview = with_stable_effect_registry(|| {
            PreparedVisualProgram::prepare_for_auxiliary_preview(&sequence).ok()
        });
        assert!(preview.blockers().is_empty());
        let mut scratch = crate::TimelineCompositeScratch::default();
        let plan = scratch
            .evaluate_prepared_visual_program(
                &preview,
                TimelineEvaluationRequest::preview(fp(&sequence, 0), 1.0),
            )
            .unwrap();
        let TimelineRenderPlanElement::SolidColor(solid) = &plan.elements[0] else {
            panic!("solid");
        };
        assert!(solid.effect_graph.graph().is_identity());
        assert_eq!(
            solid.effect_graph.auxiliary_preview_fallbacks().next().unwrap().effect_id(),
            effect.id
        );
    }

    #[test]
    fn auxiliary_preview_source_views_keep_matching_prefix_owners_and_leave_the_cache_intact() {
        use mondrian_core::{VisualSourceReference, VisualSourceRetime};
        // Both cache lookups must observe the same definition revision.
        let _registry = mondrian_effects::effect::isolated_effect_registry();
        let missing = VisualSourceReference::Asset {
            asset_id: AssetId::new(),
            retime: VisualSourceRetime::default(),
        };
        let available = VisualSourceReference::Asset {
            asset_id: AssetId::new(),
            retime: VisualSourceRetime::default(),
        };
        let mut sequence = single_solid_sequence(Some(auxiliary_preview_matte(missing)));
        sequence.video_tracks[0].clips[0].add_effect_node(auxiliary_preview_matte(available));
        let mut cache = PreparedVisualProgramCache::for_auxiliary_preview();
        let base = with_stable_effect_registry(|| cache.prepare(&sequence).ok());
        let view = base.with_auxiliary_preview_unavailable_sources(&[missing]).unwrap();
        let repeated =
            view.with_auxiliary_preview_unavailable_sources(&[missing, missing]).unwrap();
        assert_eq!(repeated.key, view.key);
        assert_eq!(
            repeated.retained_bytes_estimate(),
            view.retained_bytes_estimate()
        );
        assert_ne!(view.key, base.key);
        assert!(view.retained_bytes_estimate() > base.retained_bytes_estimate());
        let changed = view.with_auxiliary_preview_unavailable_sources(&[available]).unwrap();
        let roundtrip = changed.with_auxiliary_preview_unavailable_sources(&[missing]).unwrap();
        assert_eq!(roundtrip.key, view.key);
        assert_eq!(
            roundtrip.retained_bytes_estimate(),
            view.retained_bytes_estimate()
        );
        let request = TimelineEvaluationRequest::preview(fp(&sequence, 1), 1.0);
        let mut scratch = crate::TimelineCompositeScratch::default();
        let plan = scratch.evaluate_prepared_visual_program(&view, request).unwrap();
        let TimelineRenderPlanElement::SolidColor(solid) = &plan.elements[0] else {
            panic!("solid");
        };
        assert_eq!(solid.effect_graph.auxiliary_inputs().len(), 1);
        assert_eq!(solid.effect_graph.auxiliary_preview_fallbacks().count(), 1);
        let clip_id = solid.placement.clip_id;
        let PreparedClipEffects::Ready { program: selected, .. } = &view.clip_effects[&clip_id]
        else {
            panic!("selected program");
        };
        let PreparedClipEffects::Ready { program: original, .. } = &base.clip_effects[&clip_id]
        else {
            panic!("base program");
        };
        let stage = &solid.effect_graph.stage_bindings()[1];
        assert!(original.input_for_stage(stage).is_none());
        let prefix = selected.input_for_stage(stage).unwrap().evaluate(TimelineTime::ONE).unwrap();
        assert!(prefix.graph().is_identity());
        assert!(prefix.auxiliary_inputs().is_empty());
        assert_eq!(prefix.auxiliary_preview_fallbacks().count(), 1);
        let restored = view.with_auxiliary_preview_unavailable_sources(&[]).unwrap();
        let restored_again = repeated.with_auxiliary_preview_unavailable_sources(&[]).unwrap();
        assert_eq!(restored.key, base.key);
        assert_eq!(
            restored.retained_bytes_estimate(),
            restored_again.retained_bytes_estimate()
        );
        let plan = evaluate_prepared_visual_program(&restored, request).unwrap();
        let TimelineRenderPlanElement::SolidColor(solid) = &plan.elements[0] else {
            panic!("restored solid");
        };
        assert_eq!(solid.effect_graph.auxiliary_inputs().len(), 2);
        assert!(solid.effect_graph.auxiliary_preview_fallbacks().next().is_none());
        let resident = with_stable_effect_registry(|| cache.prepare(&sequence).ok());
        assert!(Arc::ptr_eq(&base, &resident));
        assert!(view.preflight_frame(1).is_err());
        assert!(prepare_stable(&sequence)
            .with_auxiliary_preview_unavailable_sources(&[])
            .is_err());
    }

    #[test]
    fn author_snapshot_binding_preserves_program_captured_before_registry_update() {
        let sequence = single_solid_sequence(None);
        let snapshot = PreparedVisualAuthorSnapshotIdentity::new(19);
        let mut cache = PreparedVisualProgramCache::new(4);
        let program = with_stable_effect_registry(|| cache.prepare(&sequence).ok());
        let captured_revision = program.effect_registry_revision();

        let _ = identity_effect_with_contract("binding registry race", cpu_float_contract());
        assert_ne!(effect_registry_revision(), captured_revision);
        let binding =
            PreparedVisualProgramBinding::from_prepared(snapshot, &sequence, Arc::clone(&program))
                .expect(
                    "registration after preparation cannot revoke the captured immutable Program",
                );
        assert!(Arc::ptr_eq(binding.program(), &program));
        assert_eq!(binding.author_snapshot(), Some(snapshot));
        binding.validate_for_sequence(&sequence).expect("same author identity");
        assert!(program.dependency_refresh_required().expect("dependency check"));

        let next =
            with_stable_effect_registry(|| cache.bind_author_snapshot(snapshot, &sequence).ok());
        assert_ne!(next.program().effect_registry_revision(), captured_revision);
        assert!(!Arc::ptr_eq(next.program(), &program));
    }

    #[test]
    fn program_freezes_materialization_contract_with_author_fingerprint() {
        let mut sequence = Sequence::new("materialization contract");
        sequence.settings.resolution = Resolution { width: 4096, height: 1716 };
        sequence.settings.preview.resolution_scale = 0.375;
        sequence.settings.title_safe_margin = 0.1375;

        let program = prepare_stable(&sequence);
        let contract = program.materialization_contract();

        assert_eq!(contract.author_resolution(), sequence.settings.resolution);
        assert_eq!(
            contract.authored_preview_resolution_scale().to_bits(),
            sequence.settings.preview.resolution_scale.to_bits()
        );
        assert_eq!(
            contract.title_safe_margin().to_bits(),
            sequence.settings.title_safe_margin.to_bits()
        );

        let mut changed = sequence.clone();
        changed.settings.preview.resolution_scale = 0.5;
        assert_ne!(
            prepared_visual_author_fingerprint(&changed).expect("changed fingerprint"),
            program.visual_author_fingerprint(),
            "authored Preview scale is part of the exact Program identity"
        );
    }

    #[test]
    fn scene_lights_freeze_in_author_order_at_the_programs_own_time() {
        use mondrian_core::{ExactAutomationCurve, ExactAutomationKeyframe};
        use mondrian_timeline::scene_light::SceneLightParameter;

        let mut child = Sequence::new("Child");
        let mut key = SceneLight::new("Key", SceneLightSample::default());
        let intensity = SceneLightParameter::Intensity;
        let mut curve = ExactAutomationCurve::new(intensity.parameter_id(), 100.0).unwrap();
        curve
            .set_keyframe(ExactAutomationKeyframe::linear(TimelineTime::ZERO, 25.0))
            .unwrap();
        curve
            .set_keyframe(ExactAutomationKeyframe::linear(TimelineTime::ONE, 75.0))
            .unwrap();
        key.automation.insert(intensity, curve);
        let fill = SceneLight::new(
            "Fill",
            SceneLightSample {
                color: [0.25, 0.5, 0.75],
                ..SceneLightSample::default()
            },
        );
        let mut hidden = fill.clone();
        hidden.id = mondrian_core::SceneLightId::new();
        hidden.enabled = false;
        child.scene_lights = [key, hidden, fill.clone()].into();

        let mut cache = PreparedVisualProgramCache::new(4);
        let original = cache.prepare(&child).unwrap();
        let parent = cache.prepare(&Sequence::new("Parent")).unwrap();
        let half = TimelineTime::new(1, 2).unwrap();
        assert!(parent.scene_lights_at(half).unwrap().is_empty());
        let samples = original.scene_lights_at(half).unwrap();
        assert_eq!(samples.len(), 2);
        assert_eq!(samples[0].intensity_percent, 50.0);
        assert_eq!(samples[1], fill.values);
        assert_eq!(
            original.scene_lights_at(TimelineTime::ONE).unwrap()[0].intensity_percent,
            75.0
        );
        assert_eq!(original.scene_lights_at(half).unwrap(), samples);

        child.scene_lights[0].name = "Renamed key".into();
        let renamed = cache.prepare(&child).unwrap();
        assert_eq!(renamed.scene_lights_at(half).unwrap(), samples);
        child.scene_lights[0].automation.clear();
        let edited = cache.prepare(&child).unwrap();
        assert_ne!(
            edited.visual_author_fingerprint(),
            renamed.visual_author_fingerprint()
        );
        assert_eq!(
            edited.scene_lights_at(half).unwrap()[0].intensity_percent,
            100.0
        );
        assert_eq!(original.scene_lights_at(half).unwrap(), samples);
    }

    #[test]
    fn visual_author_fingerprint_prevents_same_revision_false_reuse() {
        let mut sequence = Sequence::new("fingerprinted");
        sequence.video_tracks.clear();
        sequence.video_tracks.push(Track::new_video("V1"));
        let original_fingerprint =
            prepared_visual_author_fingerprint(&sequence).expect("original fingerprint");
        assert_eq!(
            prepare_stable(&sequence).visual_author_fingerprint(),
            original_fingerprint
        );
        assert_eq!(
            prepared_visual_author_fingerprint(&sequence.clone()).expect("clone fingerprint"),
            original_fingerprint,
            "copy-on-write allocation identity must not enter semantic identity"
        );

        let mut changed = sequence.clone();
        changed.video_tracks[0].is_visible = false;
        let changed_fingerprint =
            prepared_visual_author_fingerprint(&changed).expect("changed fingerprint");
        assert_ne!(changed_fingerprint, original_fingerprint);
        assert_eq!(changed.revision, sequence.revision);

        let mut cache = PreparedVisualProgramCache::new(4);
        let original = cache.prepare(&sequence).expect("original Program");
        let replacement = cache.prepare(&changed).expect("changed Program");
        assert!(!Arc::ptr_eq(&original, &replacement));
        assert_eq!(cache.diagnostics().entries, 1);
    }

    #[test]
    fn basic_title_text_limit_is_enforced_before_selected_range_preflight() {
        let mut sequence = Sequence::new("selected title at text limit");
        sequence.video_tracks.clear();
        let rate = sequence.time_base();
        let mut track = Track::new_video("V1");
        track
            .add_clip(
                Clip::new_basic_title(
                    "x".repeat(mondrian_core::BASIC_TITLE_MAX_TEXT_BYTES),
                    "Mondrian Test Face",
                    TimelineTime::ZERO,
                    tt(5, rate),
                )
                .expect("title"),
            )
            .expect("add title");
        sequence.video_tracks.push(track);

        let mut encoded = serde_json::to_value(&sequence).expect("serialize Sequence");
        let decoded: Sequence = serde_json::from_value(encoded.clone()).expect("exact byte limit");
        let reachability = prepare_stable(&decoded)
            .preflight_range_dependencies(TimelineTime::ZERO, tt(5, rate))
            .expect("selected title at byte limit");
        assert_eq!(reachability.basic_title_font_queries.len(), 1);

        encoded["video_tracks"][0]["clips"][0]["content"]["title"]["properties"]["properties"]
            [mondrian_core::BasicTitle::TEXT_PATH]["static_value"]["Text"] =
            serde_json::Value::String(
                "x".repeat(mondrian_core::BASIC_TITLE_MAX_TEXT_BYTES.saturating_add(1)),
            );
        let error = serde_json::from_value::<Sequence>(encoded)
            .expect_err("invalid title must never enter a prepared visual program");
        assert!(error.to_string().contains("UTF-8 bytes"));
    }

    fn single_solid_sequence(effect: Option<EffectNode>) -> Sequence {
        let mut sequence = Sequence::new("prepared visual program");
        sequence.video_tracks.clear();
        let rate = sequence.time_base();
        let mut track = Track::new_video("V1");
        let mut clip =
            Clip::new_solid_color(AssetId::new(), Color::BLACK, tt(0, rate), tt(20, rate))
                .expect("solid Clip");
        if let Some(effect) = effect {
            clip.add_effect_node(effect);
        }
        track.add_clip(clip).expect("add solid Clip");
        sequence.video_tracks.push(track);
        sequence
    }

    #[test]
    fn image_connections_are_not_ignored_or_reused_as_fixed_input_programs() {
        let effect = identity_effect_with_contract("image-connections", cpu_float_contract());
        let effect_id = effect.id;
        let mut sequence = single_solid_sequence(Some(effect));
        let clip_id = sequence.video_tracks[0].clips[0].id;
        let mut cache = PreparedVisualProgramCache::default();
        let ordinary = cache.prepare(&sequence).unwrap();
        assert!(ordinary.blockers().is_empty());
        let before = hierarchical_clip_author_fingerprint(
            &sequence,
            &sequence.video_tracks[0].clips[0],
            sequence.settings.color.working_color_space,
        )
        .unwrap();
        sequence.video_tracks[0].clips[0]
            .set_effect_image_inputs(effect_id, Some(vec![]))
            .unwrap();
        let after = hierarchical_clip_author_fingerprint(
            &sequence,
            &sequence.video_tracks[0].clips[0],
            sequence.settings.color.working_color_space,
        )
        .unwrap();
        assert_ne!(before, after);
        // Same revision deliberately exercises the checked author fingerprint,
        // not an accidentally bumped revision in a test fixture.
        let bound = cache.prepare(&sequence).unwrap();
        assert!(!Arc::ptr_eq(&ordinary, &bound));
        let blockers = bound.blockers();
        assert_eq!(blockers.len(), 1);
        assert_eq!(blockers[0].clip_id, clip_id);
        assert!(blockers[0].reason.contains("does not declare compiler-selected image inputs"));
        sequence.video_tracks[0].clips[0].effects[0].is_enabled = false;
        assert!(
            cache.prepare(&sequence).unwrap().blockers().is_empty(),
            "disabled effect bypasses its unbound inputs"
        );
        sequence.video_tracks[0].clips[0].effects[0].is_enabled = true;
        sequence.video_tracks[0].clips[0]
            .set_effect_image_inputs(effect_id, None)
            .unwrap();
        assert!(cache.prepare(&sequence).unwrap().blockers().is_empty());
    }

    fn cpu_float_contract() -> EffectExecutionContract {
        EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Deterministic,
            state_model: EffectStateModel::Stateless,
            temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
            roi_propagation: EffectRoiPropagation::PixelLocal,
            resource_lifetime: EffectResourceLifetime::Frame,
            topology: EffectGraphTopology::LinearChain,
        }
    }

    fn identity_effect_with_contract(label: &str, contract: EffectExecutionContract) -> EffectNode {
        static NEXT_DEFINITION: AtomicU64 = AtomicU64::new(1);
        let suffix = NEXT_DEFINITION.fetch_add(1, Ordering::Relaxed);
        let effect_type = EffectType::External(format!("test.visual.preflight.{label}.{suffix}"));
        register_effect_definition(
            EffectDefinition::new(
                effect_type.key(),
                "Visual preflight identity",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(contract)
            .with_graph_builder(Arc::new(|_, _, _| Ok(()))),
        )
        .expect("register visual preflight definition");
        EffectNode::new(effect_type)
    }

    fn first_effect_signature(plan: &TimelineRenderPlan) -> u64 {
        match &plan.elements[0] {
            TimelineRenderPlanElement::SolidColor(solid) => solid.effect_graph.signature_hash(),
            other => panic!("expected solid plan, got {other:?}"),
        }
    }

    #[test]
    fn historical_clip_effect_input_uses_the_bound_prefix_and_retimed_source() {
        use mondrian_core::{Keyframe, SourceSampleTarget, TimeScale, VisualSourceBoundary};

        let mut sequence = Sequence::new("historical Effect input");
        let grid = sequence.time_base();
        let time = |frame| tt(frame, grid);
        let mut clip = Clip::new(AssetId::new(), time(10), time(20)).unwrap();
        clip.clip_time_in = time(3);
        clip.set_constant_source_time_map(time(100), TimeScale::new(-3, 2).unwrap())
            .unwrap();
        let mut animated = EffectNode::with_defaults(EffectType::BasicCorrection);
        let exposure = EffectType::BasicCorrection.property_path("master_exposure");
        animated
            .properties
            .set_keyframe(
                &exposure,
                Keyframe::linear(time(3), PropertyValue::Float(1.0)),
            )
            .unwrap();
        animated
            .properties
            .set_keyframe(
                &exposure,
                Keyframe::linear(time(9), PropertyValue::Float(3.0)),
            )
            .unwrap();
        clip.add_effect_node(animated.clone());
        clip.add_effect_node(EffectNode::with_defaults(EffectType::VideoCollage));
        clip.add_effect_node(EffectNode::with_defaults(EffectType::Invert));
        let clip_id = clip.id;
        sequence.video_tracks[0].add_clip(clip).unwrap();

        let program = prepare_stable(&sequence);
        let placement = TimelineClipExecutionRef {
            sequence_id: sequence.id,
            sequence_revision: sequence.revision,
            clip_id,
            clip_time: time(9),
            endpoint: TimelineClipEndpointContext::Ordinary,
        };
        let current = program.evaluate_clip_effects(clip_id, placement.clip_time).unwrap();
        let stage = &current.stage_bindings()[1];
        let history = |frames| {
            program
                .prepare_clip_effect_input_sample(
                    placement,
                    stage,
                    VisualSourceRetime { time_offset: time(frames), ..Default::default() },
                    grid,
                )
                .unwrap()
                .unwrap()
        };
        let earlier = history(-3);
        let at_start = history(-20);
        assert_eq!(earlier.sample().time().requested_time, time(13));
        assert_eq!(earlier.sample().placement().clip_time, time(6));
        assert_eq!(earlier.frame_seed(), 13);
        assert_eq!(
            earlier.sample().source().unwrap().source_sample,
            SourceSampleTarget::strict_predecessor(tt(191, Rational::new(grid.num, grid.den * 2)))
        );
        assert!(at_start.sample().time().out_of_range);
        assert_eq!(at_start.sample().placement().clip_time, time(3));
        assert_eq!(at_start.frame_seed(), 10);
        assert_eq!(earlier.graph().stage_bindings().len(), 1);
        let expected = PreparedEffectProgram::prepare(
            &[animated],
            &[],
            sequence.settings.color.working_color_space,
        )
        .unwrap()
        .evaluate(time(6))
        .unwrap();
        assert_eq!(
            earlier.graph().semantic_fingerprint(),
            expected.semantic_fingerprint()
        );
        assert_ne!(
            earlier.graph().semantic_fingerprint(),
            at_start.graph().semantic_fingerprint()
        );
        assert_eq!(
            history(-3).graph().semantic_fingerprint(),
            earlier.graph().semantic_fingerprint()
        );
        let foreign = prepare_stable(&sequence);
        assert!(foreign
            .prepare_clip_effect_input_sample(placement, stage, VisualSourceRetime::default(), grid)
            .is_err());
        assert!(program
            .prepare_clip_effect_input_sample(
                placement,
                stage,
                VisualSourceRetime {
                    time_offset: time(-20),
                    mode: VisualSourceBoundary::Transparent
                },
                grid,
            )
            .unwrap()
            .is_none());
    }

    #[test]
    fn prepared_and_direct_paths_match_animated_effect_semantics() {
        let sequence =
            single_solid_sequence(Some(EffectNode::with_defaults(EffectType::GaussianBlur)));
        let program = prepare_stable(&sequence);

        for frame in [0, 1, 7, 19] {
            let request = TimelineEvaluationRequest::export(fp(&sequence, frame));
            let direct =
                evaluate_timeline_render_plan(&sequence, request).expect("direct evaluation");
            let prepared =
                evaluate_prepared_visual_program(&program, request).expect("prepared evaluation");
            assert_eq!(prepared.elements.len(), direct.elements.len());
            assert_eq!(
                first_effect_signature(&prepared),
                first_effect_signature(&direct),
                "frame={frame}"
            );
            assert_eq!(prepared.diagnostics, direct.diagnostics);
        }
    }

    #[test]
    fn dynamic_preflight_rejects_identity_shaped_state_temporal_and_backend_obligations() {
        let stateful = EffectExecutionContract {
            state_model: EffectStateModel::StatefulSequential,
            resource_lifetime: EffectResourceLifetime::ContinuitySession,
            ..cpu_float_contract()
        };
        let temporal = EffectExecutionContract {
            temporal_input: EffectTemporalInputExtent {
                past: EffectTemporalSpan::Finite(
                    TimelineTime::new(1, 1).expect("positive temporal extent"),
                ),
                future: EffectTemporalSpan::None,
            },
            ..cpu_float_contract()
        };
        let gpu_only = EffectExecutionContract {
            execution_modes: EffectExecutionModes::GPU_F32,
            ..cpu_float_contract()
        };

        for (label, contract) in [
            ("stateful", stateful),
            ("temporal", temporal),
            ("gpu_only", gpu_only),
        ] {
            let sequence =
                single_solid_sequence(Some(identity_effect_with_contract(label, contract)));
            let program = prepare_stable(&sequence);
            let plan = evaluate_prepared_visual_program(
                &program,
                TimelineEvaluationRequest::export(fp(&sequence, 0)),
            )
            .expect("dynamic identity graph evaluates");
            let TimelineRenderPlanElement::SolidColor(solid) = &plan.elements[0] else {
                panic!("expected solid plan");
            };
            assert!(
                solid.effect_graph.graph().is_identity(),
                "the regression requires an identity-shaped graph"
            );
            assert!(
                admit_timeline_render_plan_for_cpu_compositor(&plan).is_err(),
                "{label} execution obligations must fail before pixel execution"
            );
        }
    }

    #[test]
    fn dynamic_preflight_admits_legal_identity_passthrough() {
        let sequence = single_solid_sequence(None);
        let program = prepare_stable(&sequence);
        let plan = evaluate_prepared_visual_program(
            &program,
            TimelineEvaluationRequest::export(fp(&sequence, 0)),
        )
        .expect("identity plan");
        let admission =
            admit_timeline_render_plan_for_cpu_compositor(&plan).expect("legal identity admission");
        assert_eq!(admission.effect_graphs, 1);
        assert_eq!(
            admission.precision,
            crate::TimelineCpuCompositePrecision::Float32
        );
    }

    #[test]
    fn dynamic_preview_preflight_rejects_encoded_working_fallback() {
        let contract = EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_U8,
            ..cpu_float_contract()
        };
        let sequence = single_solid_sequence(Some(identity_effect_with_contract(
            "encoded_only",
            contract,
        )));
        let program = prepare_stable(&sequence);
        let plan = evaluate_prepared_visual_program(
            &program,
            TimelineEvaluationRequest::preview(fp(&sequence, 0), 1.0),
        )
        .expect("encoded-only Preview identity plan");
        assert!(matches!(
            admit_timeline_render_plan_for_cpu_compositor(&plan),
            Err(crate::TimelineCompositeError::FloatEffect {
                reason: mondrian_effects::EffectFloatExecutionError::ExecutionContract(
                    mondrian_effects::EffectExecutionAdmissionError::ExecutionModeNotAdmitted {
                        backend: mondrian_effects::EffectProcessingBackend::Cpu,
                        precision: mondrian_effects::EffectWorkingPrecision::Float32,
                        ..
                    }
                )
            })
        ));
    }

    #[test]
    fn dynamic_preflight_rejects_mixed_cpu_precisions_without_a_transfer_route() {
        let float_effect = identity_effect_with_contract("mixed_float", cpu_float_contract());
        let encoded_effect = identity_effect_with_contract(
            "mixed_encoded",
            EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_U8,
                ..cpu_float_contract()
            },
        );
        let mut sequence = single_solid_sequence(Some(float_effect));
        let rate = sequence.time_base();
        let mut second_track = Track::new_video("V2");
        let mut second_clip =
            Clip::new_solid_color(AssetId::new(), Color::WHITE, tt(0, rate), tt(20, rate))
                .expect("second solid Clip");
        second_clip.add_effect_node(encoded_effect);
        second_track.add_clip(second_clip).expect("add second solid Clip");
        sequence.video_tracks.push(second_track);

        let program = prepare_stable(&sequence);
        let plan = evaluate_prepared_visual_program(
            &program,
            TimelineEvaluationRequest::export(fp(&sequence, 0)),
        )
        .expect("mixed precision identity plan");
        assert!(
            admit_timeline_render_plan_for_cpu_compositor(&plan).is_err(),
            "the transfer-free compositor must reject a graph set with no common exact mode"
        );
    }

    #[test]
    fn blocked_later_clip_does_not_disable_unrelated_preview_region() {
        let mut sequence = single_solid_sequence(None);
        let rate = sequence.time_base();
        let blocked_effect =
            EffectNode::new(EffectType::External("missing.preview.effect".to_owned()));
        let mut blocked =
            Clip::new_solid_color(AssetId::new(), Color::WHITE, tt(20, rate), tt(20, rate))
                .expect("blocked Clip");
        let blocked_id = blocked.id;
        blocked.add_effect_node(blocked_effect);
        sequence.video_tracks[0].add_clip(blocked).expect("add blocked Clip");

        let program = prepare_stable(&sequence);
        assert_eq!(program.diagnostics().blocked_clips, 1);
        assert!(
            !program.dependency_refresh_required().expect("blocked Clip refresh evidence"),
            "missing definitions wait for a registry revision instead of file polling"
        );
        assert!(program.preflight().is_err());
        assert!(evaluate_prepared_visual_program(
            &program,
            TimelineEvaluationRequest::preview(fp(&sequence, 5), 1.0),
        )
        .is_ok());
        let error = evaluate_prepared_visual_program(
            &program,
            TimelineEvaluationRequest::preview(fp(&sequence, 25), 1.0),
        )
        .expect_err("active blocked Clip must fail closed");
        assert!(error.to_string().contains(&blocked_id.to_string()));
    }

    #[test]
    fn negative_preflight_time_is_not_silently_clamped_to_frame_zero() {
        let blocked_effect =
            EffectNode::new(EffectType::External("missing.frame-zero.effect".to_owned()));
        let program = prepare_stable(&single_solid_sequence(Some(blocked_effect)));

        assert!(
            program.preflight_frame(-1).is_ok(),
            "negative Sequence time is an empty interval before the frame-zero Clip"
        );
        assert!(
            program.preflight_frame(0).is_err(),
            "the blocker must still be reached at its actual frame-zero placement"
        );
    }

    #[test]
    fn unavailable_transition_is_prepared_but_blocks_only_its_active_interval() {
        let mut sequence = Sequence::new("prepared Transition blocker");
        sequence.video_tracks.clear();
        let rate = sequence.time_base();
        let mut track = Track::new_video("V1");
        let left = Clip::new_solid_color(AssetId::new(), Color::BLACK, tt(0, rate), tt(10, rate))
            .expect("left Clip");
        let right = Clip::new_solid_color(AssetId::new(), Color::WHITE, tt(10, rate), tt(10, rate))
            .expect("right Clip");
        let (left_id, right_id) = (left.id, right.id);
        track.add_clip(left).expect("add left");
        track.add_clip(right).expect("add right");
        sequence.video_tracks.push(track);
        let mut transition = VideoTransition::cross_dissolve(
            left_id,
            right_id,
            TimelineTimeRange::new(tt(8, rate), tt(4, rate)).expect("Transition range"),
        );
        transition.transition_type = VideoTransitionType::External {
            definition_id: "vendor.missing.transition".to_owned(),
        };
        let transition_id = transition.id;
        sequence.video_transitions.push(transition);

        let program = prepare_stable(&sequence);
        assert_eq!(program.diagnostics().prepared_transitions, 0);
        assert_eq!(program.diagnostics().blocked_transitions, 1);
        assert_eq!(
            program.transition_blockers()[0].transition_id,
            transition_id
        );
        assert!(program.preflight().is_err());
        assert!(program.preflight_frame(5).is_ok());

        let error = program
            .preflight_frame(9)
            .expect_err("reachable unavailable Transition must fail closed");
        assert!(error.to_string().contains(&transition_id.to_string()));
        assert!(evaluate_prepared_visual_program(
            &program,
            TimelineEvaluationRequest::preview(fp(&sequence, 5), 1.0),
        )
        .is_ok());
        let error = evaluate_prepared_visual_program(
            &program,
            TimelineEvaluationRequest::preview(fp(&sequence, 9), 1.0),
        )
        .expect_err("active unavailable Transition must fail closed");
        assert!(error.to_string().contains(&transition_id.to_string()));
    }

    #[test]
    fn range_dependencies_include_transition_endpoint_handles() {
        let mut sequence = Sequence::new("Transition dependency handles");
        sequence.video_tracks.clear();
        let rate = sequence.time_base();
        let left_asset = AssetId::new();
        let right_asset = AssetId::new();
        let mut track = Track::new_video("V1");
        let left = Clip::new(left_asset, tt(0, rate), tt(10, rate)).expect("left media Clip");
        let right = Clip::new(right_asset, tt(10, rate), tt(10, rate)).expect("right media Clip");
        let (left_id, right_id) = (left.id, right.id);
        track.add_clip(left).expect("add left");
        track.add_clip(right).expect("add right");
        sequence.video_tracks.push(track);
        let transition = VideoTransition::cross_dissolve(
            left_id,
            right_id,
            TimelineTimeRange::new(tt(8, rate), tt(4, rate)).expect("Transition range"),
        );
        let transition_id = transition.id;
        sequence.video_transitions.push(transition);

        let dependencies = prepare_stable(&sequence)
            .preflight_range_dependencies(tt(10, rate), tt(10, rate))
            .expect("preflight Transition instant");

        let mut expected = vec![left_asset, right_asset];
        expected.sort_unstable_by_key(|asset_id| asset_id.to_string());
        assert_eq!(dependencies.media_asset_ids, expected);
        assert_eq!(dependencies.transition_ids, vec![transition_id]);
    }

    #[test]
    fn time_displacement_deduplicates_exact_prefix_samples_and_rejects_partial_frames() {
        use crate::{
            time_displacement_host::PreparedDisplacementDemand, CpuColorFrame,
            PreparedVisualAuxiliaryKey,
        };
        use mondrian_core::{ColorFrameAlpha, ImageSampling, TimeScale, WorkingRgbaF32Frame};

        let mut sequence = Sequence::new("Sparse retimed pictures");
        sequence.settings.frame_rate = Rational::new(8, 1);
        let grid = sequence.time_base();
        let time = |frame| tt(frame, grid);
        let mut clip = Clip::new(AssetId::new(), time(0), time(8)).unwrap();
        clip.set_constant_source_time_map(time(16), TimeScale::new(-1, 1).unwrap())
            .unwrap();
        let kind = EffectType::TimeDisplacement;
        let mut shift = EffectNode::with_defaults(kind.clone());
        for (parameter, value) in [
            (
                "map_source",
                PropertyValue::VisualSource(mondrian_core::VisualSourceReference::Asset {
                    asset_id: AssetId::new(),
                    retime: Default::default(),
                }),
            ),
            ("max_displacement_time", PropertyValue::Float(0.25)),
            ("time_resolution", PropertyValue::Float(8.)),
        ] {
            shift
                .set_static_value_by_parameter(&kind.parameter_id(parameter).unwrap(), value)
                .unwrap();
        }
        clip.add_effect_node(EffectNode::with_defaults(EffectType::Invert));
        clip.add_effect_node(shift);
        clip.add_effect_node(EffectNode::with_defaults(EffectType::Invert));
        let clip_id = clip.id;
        sequence.video_tracks[0].add_clip(clip).unwrap();
        let program = prepare_stable(&sequence);
        let placement = TimelineClipExecutionRef {
            sequence_id: sequence.id,
            sequence_revision: sequence.revision,
            clip_id,
            clip_time: time(4),
            endpoint: TimelineClipEndpointContext::Ordinary,
        };
        let graph = program.evaluate_clip_effects(clip_id, time(4)).unwrap();
        let key = graph
            .auxiliary_inputs()
            .iter()
            .find_map(|spec| {
                graph.time_displacement_binding(spec.slot()).and_then(|_| {
                    PreparedVisualAuxiliaryKey::for_slot(&graph, Some(placement), spec.slot())
                })
            })
            .unwrap();
        let demand = PreparedDisplacementDemand::new(&program, &graph, key, grid).unwrap();
        let space = sequence.settings.color.working_color_space;
        let frame = |values: [f32; 4]| {
            CpuColorFrame::working(WorkingRgbaF32Frame {
                width: 4,
                height: 1,
                color_space: space,
                alpha: ColorFrameAlpha::Opaque,
                sampling: ImageSampling::UNIT_SQUARE,
                data: values.map(|v| [v, v, v, 1.]).to_vec(),
            })
        };
        let map = frame([1., 0., 1., 0.5]);
        let sampled = std::cell::RefCell::new(Vec::new());
        let render = |input: &PreparedClipEffectInputSample, _held: u64| {
            assert_eq!(input.graph().stage_bindings().len(), 1);
            let clip_time = input.sample().placement().clip_time;
            let n = [2, 4, 6].into_iter().find(|&n| time(n) == clip_time).unwrap();
            assert_eq!(
                input.sample().source().unwrap().source_sample,
                mondrian_core::SourceSampleTarget::strict_predecessor(time(16 - n))
            );
            sampled.borrow_mut().push(n);
            Ok(frame([n as f32; 4]))
        };
        let output = demand.render_cpu(&program, &map, space, 1 << 20, || false, render).unwrap();
        sampled.borrow_mut().sort_unstable();
        assert_eq!(*sampled.borrow(), [2, 4, 6]);
        assert_eq!(
            output.rgba_f32().data.iter().map(|p| p[0]).collect::<Vec<_>>(),
            [6., 2., 6., 4.]
        );
        sampled.borrow_mut().clear();
        assert!(demand.render_cpu(&program, &map, space, 1, || false, render).is_err());
        assert_eq!(*sampled.borrow(), [4]);
        sampled.borrow_mut().clear();
        assert!(demand
            .render_cpu(
                &program,
                &map,
                space,
                1 << 20,
                || !sampled.borrow().is_empty(),
                render
            )
            .is_err());
        assert_eq!(*sampled.borrow(), [4]);
    }
    #[test]
    fn time_displacement_audits_the_final_partial_cell_only_for_upstream_references() {
        use mondrian_core::{PropertyValue, VisualSourceReference};
        let mut sequence = Sequence::new("Subframe dependency");
        let base = sequence.time_base();
        let quarter = Rational::new(base.num, base.den * 4);
        let mut clip = Clip::new(AssetId::new(), tt(41, quarter), tt(22, quarter)).unwrap();
        clip.clip_time_in = tt(17, quarter);
        let selected = tt(11, base);
        let mut references = Vec::new();
        for (kind, param) in [
            (EffectType::SetMatte, "matte_source"),
            (EffectType::TimeDisplacement, "map_source"),
            (EffectType::SetMatte, "matte_source"),
        ] {
            let source = VisualSourceReference::Sequence {
                sequence_id: SequenceId::new(),
                retime: Default::default(),
            };
            let mut effect = EffectNode::with_defaults(kind.clone());
            effect
                .set_static_value_by_parameter(
                    &kind.parameter_id(param).unwrap(),
                    PropertyValue::VisualSource(source),
                )
                .unwrap();
            clip.add_effect_node(effect);
            references.push(source);
        }
        sequence.video_tracks[0].add_clip(clip).unwrap();
        let dependencies = prepare_stable(&sequence)
            .auxiliary_range_dependencies(selected, selected)
            .unwrap();
        assert_eq!(dependencies.len(), 3);
        for (index, reference) in references.into_iter().enumerate() {
            let d = dependencies
                .iter()
                .find(|dependency| dependency.reference == reference)
                .unwrap();
            let expected = if index == 0 {
                (tt(41, quarter), tt(63, quarter))
            } else {
                (selected, selected)
            };
            assert_eq!((d.first, d.last), expected);
        }
    }

    #[test]
    fn timewarp_motion_history_audits_only_upstream_dependencies_with_exact_trim() {
        use mondrian_core::VisualSourceReference;
        for (selected, speed, angle, strength, expected) in [
            (11, 100., 0., 0., (11, 11)),
            (11, 100., 180., 100., (10, 14)),
            (21, 100., 180., 100., (18, 21)),
            (11, -100., 180., 100., (17, 21)),
        ] {
            let mut sequence = Sequence::new("Motion history");
            let base = sequence.time_base();
            let mut clip = Clip::new(AssetId::new(), tt(10, base), tt(12, base)).unwrap();
            clip.clip_time_in = tt(5, base);
            let matte = || {
                let source = VisualSourceReference::Sequence {
                    sequence_id: SequenceId::new(),
                    retime: Default::default(),
                };
                let mut node = EffectNode::with_defaults(EffectType::SetMatte);
                node.set_static_value_by_parameter(
                    &EffectType::SetMatte.parameter_id("matte_source").unwrap(),
                    PropertyValue::VisualSource(source),
                )
                .unwrap();
                (node, source)
            };
            let (prefix, before) = matte();
            let (suffix, after) = matte();
            clip.add_effect_node(prefix);
            for (kind, values) in [
                (
                    EffectType::MotionDeblur,
                    vec![
                        ("duration", PropertyValue::Int(2)),
                        ("strength", PropertyValue::Float(strength)),
                    ],
                ),
                (
                    EffectType::MotionBlur,
                    vec![("shutter_angle", PropertyValue::Float(angle))],
                ),
                (
                    EffectType::Timewarp,
                    vec![("speed", PropertyValue::Float(speed))],
                ),
            ] {
                let mut node = EffectNode::with_defaults(kind.clone());
                for (key, value) in values {
                    node.set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
                        .unwrap();
                }
                clip.add_effect_node(node);
            }
            clip.add_effect_node(suffix);
            sequence.video_tracks[0].add_clip(clip).unwrap();
            let selected = tt(selected, base);
            let dependencies = prepare_stable(&sequence)
                .auxiliary_range_dependencies(selected, selected)
                .unwrap();
            assert_eq!(dependencies.len(), 2);
            let bounds = |reference| {
                let dependency =
                    dependencies.iter().find(|entry| entry.reference == reference).unwrap();
                (dependency.first, dependency.last)
            };
            assert_eq!(bounds(before), (tt(expected.0, base), tt(expected.1, base)));
            assert_eq!(bounds(after), (selected, selected));

            // A multi-clip export may include a half-open edit point in
            // its audit range. It must not be submitted to a pixel sampler.
            let full = prepare_stable(&sequence)
                .auxiliary_range_dependencies(TimelineTime::ZERO, tt(30, base))
                .unwrap();
            assert_eq!(full.len(), 2);
            for reference in [before, after] {
                let dependency = full.iter().find(|entry| entry.reference == reference).unwrap();
                assert!(dependency.first <= tt(10, base));
                assert!(dependency.last >= tt(21, base));
            }
        }
    }

    #[test]
    fn clean_plate_range_dependencies_expand_only_its_upstream_sources() {
        use mondrian_core::{PropertyValue, VisualSourceReference};

        let before = VisualSourceReference::Sequence {
            sequence_id: SequenceId::new(),
            retime: Default::default(),
        };
        let after = VisualSourceReference::Sequence {
            sequence_id: SequenceId::new(),
            retime: Default::default(),
        };
        let matte = |source| {
            let mut effect = EffectNode::with_defaults(EffectType::SetMatte);
            effect
                .set_static_value_by_parameter(
                    &EffectType::SetMatte.parameter_id("matte_source").unwrap(),
                    PropertyValue::VisualSource(source),
                )
                .unwrap();
            effect
        };
        for (alignment, last_quarter) in [("frozen", 45), ("stable", 61), ("following", 61)] {
            let mut sequence = Sequence::new("Clean Plate dependencies");
            let base = sequence.time_base();
            let quarter = Rational::new(base.num, base.den * 4);
            let mut clip = Clip::new(AssetId::new(), tt(41, quarter), tt(22, quarter)).unwrap();
            clip.clip_time_in = tt(17, quarter);
            let kind = EffectType::CleanPlate;
            let mut plate = EffectNode::with_defaults(kind.clone());
            for (parameter, value) in [
                ("alignment", PropertyValue::Enum(alignment.into())),
                ("reference_count", PropertyValue::Int(2)),
            ] {
                plate
                    .set_static_value_by_parameter(&kind.parameter_id(parameter).unwrap(), value)
                    .unwrap();
            }
            clip.add_effect_node(matte(before));
            clip.add_effect_node(plate);
            clip.add_effect_node(matte(after));
            sequence.video_tracks[0].add_clip(clip).unwrap();
            let selected = tt(11, base);
            let dependencies = prepare_stable(&sequence)
                .auxiliary_range_dependencies(selected, selected)
                .unwrap();
            assert_eq!(dependencies.len(), 2);
            let window = |reference| {
                let dependency =
                    dependencies.iter().find(|entry| entry.reference == reference).unwrap();
                (dependency.first, dependency.last)
            };
            assert_eq!(window(before), (tt(41, quarter), tt(last_quarter, quarter)));
            assert_eq!(window(after), (selected, selected));
        }
    }

    #[test]
    fn range_dependencies_expand_nested_window_by_finite_temporal_extent() {
        let mut sequence = Sequence::new("nested temporal dependency");
        sequence.video_tracks.clear();
        let rate = sequence.time_base();
        let nested_id = SequenceId::new();
        let temporal = EffectExecutionContract {
            temporal_input: EffectTemporalInputExtent {
                past: EffectTemporalSpan::Finite(tt(2, rate)),
                future: EffectTemporalSpan::None,
            },
            ..cpu_float_contract()
        };
        let mut nested_clip = Clip::new_nested_sequence(
            nested_id,
            tt(0, rate),
            tt(20, rate),
            Some("nested".to_owned()),
        )
        .expect("nested Clip");
        nested_clip.add_effect_node(identity_effect_with_contract("nested_history", temporal));
        let mut track = Track::new_video("V1");
        track.add_clip(nested_clip).expect("add nested Clip");
        sequence.video_tracks.push(track);

        let dependencies = prepare_stable(&sequence)
            .preflight_range_dependencies(tt(5, rate), tt(5, rate))
            .expect("preflight nested temporal instant");

        assert_eq!(
            dependencies.nested_demands,
            vec![PreparedVisualNestedRangeDemand {
                sequence_id: nested_id,
                range: PreparedVisualNestedRange::Bounded { first: tt(3, rate), last: tt(5, rate) },
            }]
        );
    }

    #[test]
    fn sound_timecode_keeps_earlier_audio_components_for_title_history() {
        use mondrian_core::{
            AudioSourceComponentId, PropertyHost, PropertyMutation, TITLE_METADATA_LINE_PATHS,
        };

        let mut sequence = Sequence::new("Sound timecode temporal closure");
        let grid = sequence.time_base();
        let track = sequence.audio_tracks[0].id;
        let component = AudioSourceComponentId::primary();
        let past_asset = AssetId::new();
        let current_asset = AssetId::new();
        for (asset, start, duration) in [(past_asset, 1, 2), (current_asset, 3, 5)] {
            sequence
                .add_media_audio_clip(
                    track,
                    Clip::new(asset, tt(start, grid), tt(duration, grid)).unwrap(),
                    component,
                )
                .unwrap();
        }
        let mut title =
            Clip::new_metadata_burn_in_title("Segoe UI", tt(0, grid), tt(8, grid)).unwrap();
        title
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: TITLE_METADATA_LINE_PATHS[0].field.into(),
                value: PropertyValue::Enum("sound_timecode".into()),
            })
            .unwrap();
        sequence.video_tracks[0].add_clip(title).unwrap();
        let selected = tt(4, grid);
        let dependencies = |sequence: &Sequence| {
            prepare_stable(sequence)
                .preflight_range_dependencies(selected, selected)
                .unwrap()
                .sound_timecode_components
        };
        assert_eq!(dependencies(&sequence), vec![(current_asset, component)]);
        sequence.video_tracks[0].clips[0].add_effect_node(identity_effect_with_contract(
            "sound_title_history",
            EffectExecutionContract {
                temporal_input: EffectTemporalInputExtent {
                    past: EffectTemporalSpan::Finite(tt(3, grid)),
                    future: EffectTemporalSpan::None,
                },
                ..cpu_float_contract()
            },
        ));
        let mut expected = vec![(past_asset, component), (current_asset, component)];
        expected.sort_unstable();
        assert_eq!(dependencies(&sequence), expected);
    }

    #[test]
    fn shared_clip_effect_payload_is_charged_once_per_visual_program() {
        let mut sequence = single_solid_sequence(None);
        let mut second = sequence.video_tracks[0].clips[0].clone();
        second.id = ClipId::new();
        second.position = sequence.video_tracks[0].clips[0].end_position().unwrap();
        sequence.video_tracks[0].add_clip(second).unwrap();
        let mut prepared = prepare_stable(&sequence);
        let shared_bytes = prepared.retained_bytes_estimate();
        let independent =
            PreparedEffectProgram::prepare(&[], &[], sequence.settings.color.working_color_space)
                .unwrap();
        let additional_allocation = independent
            .retained_bytes_estimate()
            .saturating_sub(std::mem::size_of::<PreparedEffectProgram>());
        let PreparedClipEffects::Ready { program, .. } =
            prepared.clip_effects.values_mut().next().unwrap()
        else {
            panic!("identity program must be ready");
        };
        *program = independent;
        let independent_bytes = prepared_visual_program_retained_bytes_estimate(
            &sequence,
            prepared.schedule.diagnostics(),
            &prepared.clip_effects,
            &prepared.transitions,
        );
        assert!(additional_allocation > 0);
        assert_eq!(independent_bytes, shared_bytes + additional_allocation);
    }

    #[test]
    fn visual_author_residency_charges_the_shared_binary_allocation() {
        use mondrian_core::{automation::PropertyDescriptor, ParameterBytes};

        let make_sequence = |bytes| {
            let mut effect = EffectNode::new(EffectType::External("disabled-binary".into()));
            effect.is_enabled = false;
            effect.properties.define(PropertyDescriptor::new(
                "payload",
                "Payload",
                PropertyValue::Bytes(ParameterBytes::new(bytes).unwrap()),
            ));
            single_solid_sequence(Some(effect))
        };
        let baseline = prepare_stable(&make_sequence(Vec::new())).retained_bytes_estimate();
        let payload_bytes = 1024 * 1024;
        let with_payload =
            prepare_stable(&make_sequence(vec![0x17; payload_bytes])).retained_bytes_estimate();

        // The default and instance properties share the same immutable value
        // in the schedule. Its allocation is charged once, at decoded size.
        assert_eq!(with_payload - baseline, payload_bytes);
    }

    #[test]
    fn author_snapshot_binding_fingerprints_once_per_generation() {
        let sequence = single_solid_sequence(None);
        let (first, reused, second, first_diagnostics, second_diagnostics) =
            with_stable_effect_registry(|| {
                let mut cache = PreparedVisualProgramCache::new(4);
                let first_snapshot = PreparedVisualAuthorSnapshotIdentity::new(7);
                let first = cache.bind_author_snapshot(first_snapshot, &sequence).ok()?;
                let reused = cache.bind_author_snapshot(first_snapshot, &sequence).ok()?;
                let first_diagnostics = cache.diagnostics();
                let second = cache
                    .bind_author_snapshot(PreparedVisualAuthorSnapshotIdentity::new(8), &sequence)
                    .ok()?;
                let second_diagnostics = cache.diagnostics();
                Some((first, reused, second, first_diagnostics, second_diagnostics))
            });
        assert!(Arc::ptr_eq(first.program(), reused.program()));

        assert_eq!(first_diagnostics.author_fingerprint_evaluations, 1);
        assert_eq!(first_diagnostics.author_snapshot_binding_misses, 1);
        assert_eq!(first_diagnostics.author_snapshot_binding_hits, 1);
        assert_eq!(first_diagnostics.rejected_residency, 0);

        assert!(Arc::ptr_eq(first.program(), second.program()));
        assert_eq!(second_diagnostics.author_fingerprint_evaluations, 2);
        assert_eq!(second_diagnostics.author_snapshot_binding_rotations, 1);
    }

    #[test]
    fn author_snapshot_binding_negative_caches_residency_rejection() {
        let sequence = single_solid_sequence(None);
        let (first, second, diagnostics) = with_stable_effect_registry(|| {
            let mut cache = PreparedVisualProgramCache::with_config(
                PreparedVisualProgramCacheConfig::new(4, 0),
            );
            let snapshot = PreparedVisualAuthorSnapshotIdentity::new(11);
            let first = cache.bind_author_snapshot(snapshot, &sequence).err()?;
            let second = cache.bind_author_snapshot(snapshot, &sequence).err()?;
            Some((first, second, cache.diagnostics()))
        });
        assert_eq!(first, second);
        assert_eq!(diagnostics.author_fingerprint_evaluations, 1);
        assert_eq!(diagnostics.author_snapshot_failure_hits, 1);
        assert_eq!(diagnostics.rejected_residency, 1);
    }

    #[test]
    fn long_author_snapshot_bounds_failure_residency_and_reuses_hot_failures() {
        let hot = single_solid_sequence(None);
        let snapshot = PreparedVisualAuthorSnapshotIdentity::new(11);
        let mut cache =
            PreparedVisualProgramCache::with_config(PreparedVisualProgramCacheConfig::new(4, 0));
        for _ in 0..128 {
            for sequence in [&hot, &single_solid_sequence(None)] {
                assert!(matches!(
                    cache.bind_author_snapshot(snapshot, sequence),
                    Err(PreparedVisualProgramBindError::ResidencyRejected { .. })
                ));
            }
            assert!(cache.author_snapshot_failures.len() <= 4);
        }
        assert_eq!(cache.author_snapshot_failures.len(), 4);
        assert_eq!(cache.author_snapshot_failures[1].0, hot.id);
        cache.invalidate_sequence(hot.id);
        assert_eq!(cache.author_snapshot_failures.len(), 3);
        cache.reconfigure(PreparedVisualProgramCacheConfig::new(0, 0));
        assert!(cache.bind_author_snapshot(snapshot, &hot).is_err());
        assert!(cache.author_snapshot_failures.is_empty());
    }

    #[test]
    fn author_snapshot_residency_rejection_is_revalidated_after_reconfigure() {
        let sequence = single_solid_sequence(None);
        let (required_bytes, first_error, binding, diagnostics) =
            with_stable_effect_registry(|| {
                let required_bytes =
                    PreparedVisualProgram::prepare(&sequence).ok()?.retained_bytes_estimate();
                if required_bytes == 0 {
                    return None;
                }
                let snapshot = PreparedVisualAuthorSnapshotIdentity::new(12);
                let mut cache = PreparedVisualProgramCache::with_config(
                    PreparedVisualProgramCacheConfig::new(4, required_bytes.saturating_sub(1)),
                );

                let first_error = cache.bind_author_snapshot(snapshot, &sequence).err()?;
                cache.reconfigure(PreparedVisualProgramCacheConfig::new(4, required_bytes));
                let binding = cache.bind_author_snapshot(snapshot, &sequence).ok()?;

                Some((required_bytes, first_error, binding, cache.diagnostics()))
            });

        assert_eq!(
            first_error,
            PreparedVisualProgramBindError::ResidencyRejected {
                sequence_id: sequence.id,
                required_bytes,
                maximum_bytes: required_bytes.saturating_sub(1),
            }
        );
        assert_eq!(
            binding.author_snapshot(),
            Some(PreparedVisualAuthorSnapshotIdentity::new(12))
        );
        assert_eq!(diagnostics.entries, 1);
        assert_eq!(diagnostics.retained_bytes, required_bytes);
        assert_eq!(diagnostics.author_snapshot_binding_misses, 2);
        assert_eq!(diagnostics.author_fingerprint_evaluations, 2);
        assert_eq!(diagnostics.author_snapshot_failure_hits, 0);
        assert_eq!(diagnostics.rejected_residency, 1);
    }

    #[test]
    fn keyers_remain_reachable_and_execute_in_export_plan() {
        let mut luma_key = EffectNode::with_defaults(EffectType::LumaKey);
        luma_key
            .set_static_value_by_parameter(
                &EffectType::LumaKey
                    .parameter_id("threshold_levels")
                    .expect("threshold parameter ID"),
                mondrian_core::automation::PropertyValue::Float(255.0),
            )
            .expect("author Luma Key threshold");
        for (effect_type, effect, keyed_pixel) in [
            (
                EffectType::ChromaKey,
                EffectNode::with_defaults(EffectType::ChromaKey),
                [0.0, 1.0, 0.0, 0.5],
            ),
            (EffectType::LumaKey, luma_key, [0.0, 0.0, 0.0, 0.5]),
        ] {
            let sequence = single_solid_sequence(Some(effect));
            let program = prepare_stable(&sequence);
            let plan = evaluate_prepared_visual_program(
                &program,
                TimelineEvaluationRequest::export(fp(&sequence, 0)),
            )
            .expect("keyer must remain in the export plan");
            admit_timeline_render_plan_for_cpu_compositor(&plan)
                .expect("keyer export plan must admit exact Float32 execution");
            let [TimelineRenderPlanElement::SolidColor(solid)] = plan.elements.as_slice() else {
                panic!("keyer must remain attached to the solid Clip");
            };
            let output = mondrian_effects::apply_compiled_effect_graph_rgba_f32(
                mondrian_effects::EffectFloatFrameView::new(
                    mondrian_effects::EffectFrameExtent::new(1, 1),
                    mondrian_effects::EffectValueFormat::new(
                        mondrian_effects::EffectWorkingPrecision::Float32,
                        mondrian_effects::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &[keyed_pixel],
                ),
                &solid.effect_graph,
                solid.frame_seed,
            )
            .expect("keyer must execute in the exported graph");
            assert!(
                output[0][3] <= 1.0e-6,
                "{} must remove its keyed pixel: {:?}",
                effect_type.key(),
                output[0]
            );
        }
    }

    #[test]
    fn cache_reuses_exact_revision_and_evicts_obsolete_program() {
        let (first, reused, second, diagnostics) = with_stable_effect_registry(|| {
            let mut sequence = single_solid_sequence(None);
            let mut cache = PreparedVisualProgramCache::new(4);
            let first = match cache.prepare(&sequence) {
                Ok(program) => program,
                Err(PreparedVisualProgramError::EffectRegistryChanged { .. }) => return None,
                Err(error) => panic!("first program failed: {error}"),
            };
            let reused = match cache.prepare(&sequence) {
                Ok(program) => program,
                Err(PreparedVisualProgramError::EffectRegistryChanged { .. }) => return None,
                Err(error) => panic!("reused program failed: {error}"),
            };

            sequence.revision = sequence.revision.checked_next().expect("next revision");
            let second = match cache.prepare(&sequence) {
                Ok(program) => program,
                Err(PreparedVisualProgramError::EffectRegistryChanged { .. }) => return None,
                Err(error) => panic!("replacement program failed: {error}"),
            };
            Some((first, reused, second, cache.diagnostics()))
        });
        assert!(Arc::ptr_eq(&first, &reused));
        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(diagnostics.entries, 1);
        assert_eq!(diagnostics.hits, 1);
        assert_eq!(diagnostics.misses, 2);
        assert_eq!(diagnostics.evictions, 1);
    }

    #[test]
    fn cache_rejects_oversized_residency_and_online_reconfigure_admits_next_build() {
        let sequence = single_solid_sequence(None);
        let reference = prepare_stable(&sequence);
        let required_bytes = reference.retained_bytes_estimate();
        assert!(required_bytes > 0);
        let mut cache = PreparedVisualProgramCache::with_config(
            PreparedVisualProgramCacheConfig::new(4, required_bytes.saturating_sub(1)),
        );

        let unretained = cache.prepare(&sequence).expect("oversized program remains usable");
        assert_eq!(unretained.retained_bytes_estimate(), required_bytes);
        assert_eq!(cache.diagnostics().entries, 0);
        assert_eq!(cache.diagnostics().retained_bytes, 0);
        assert_eq!(cache.diagnostics().rejected_residency, 1);

        cache.reconfigure(PreparedVisualProgramCacheConfig::new(4, required_bytes));
        let retained = cache.prepare(&sequence).expect("program fits updated grant");
        assert_eq!(retained.retained_bytes_estimate(), required_bytes);
        assert_eq!(cache.diagnostics().entries, 1);
        assert_eq!(cache.diagnostics().retained_bytes, required_bytes);
    }

    #[test]
    fn cache_scope_rotation_rejects_same_ids_and_revision_from_another_author_lifetime() {
        fn prepare_once(
            cache: &mut PreparedVisualProgramCache,
            sequence: &Sequence,
        ) -> Option<Arc<PreparedVisualProgram>> {
            match cache.prepare(sequence) {
                Ok(program) => Some(program),
                Err(PreparedVisualProgramError::EffectRegistryChanged { .. }) => None,
                Err(error) => panic!("unexpected visual preparation failure: {error}"),
            }
        }

        let first_sequence = single_solid_sequence(None);
        let mut second_sequence = first_sequence.clone();
        let ClipContent::SolidColor { color, .. } =
            &mut second_sequence.video_tracks[0].clips[0].content
        else {
            panic!("test fixture must remain a Solid Color Clip");
        };
        *color = Color::WHITE;

        assert_eq!(first_sequence.id, second_sequence.id);
        assert_eq!(first_sequence.revision, second_sequence.revision);
        assert_eq!(
            first_sequence.video_tracks[0].id,
            second_sequence.video_tracks[0].id
        );
        assert_eq!(
            first_sequence.video_tracks[0].clips[0].id,
            second_sequence.video_tracks[0].clips[0].id
        );

        let mut cache = PreparedVisualProgramCache::new(4);
        let first = (0..64)
            .find_map(|_| {
                let first = prepare_once(&mut cache, &first_sequence)?;
                let exact_reuse = prepare_once(&mut cache, &first_sequence)?;
                Arc::ptr_eq(&first, &exact_reuse).then_some(first)
            })
            .expect("Effect registry must stabilize for same-scope reuse");

        cache.rotate_scope();
        let second = (0..64)
            .find_map(|_| prepare_once(&mut cache, &second_sequence))
            .expect("Effect registry must stabilize for second author lifetime");
        assert!(
            !Arc::ptr_eq(&first, &second),
            "durable IDs and revisions cannot authorize cross-session reuse"
        );
        let plan = evaluate_prepared_visual_program(
            &second,
            TimelineEvaluationRequest::export(fp(&second_sequence, 0)),
        )
        .expect("second author plan");
        let TimelineRenderPlanElement::SolidColor(solid) = &plan.elements[0] else {
            panic!("second author plan must remain a Solid Color");
        };
        assert_eq!(solid.color, Color::WHITE);

        let diagnostics = cache.diagnostics();
        assert_eq!(diagnostics.entries, 1);
        assert!(diagnostics.hits >= 1);
        assert!(diagnostics.misses >= 2);
        assert!(diagnostics.evictions >= 1);
        assert_eq!(diagnostics.scope_rotations, 1);
    }

    #[test]
    fn new_sequence_revision_reuses_only_exact_clip_effect_author_fingerprints() {
        let (placement_only, effect_changed) = with_stable_effect_registry(|| {
            let mut sequence =
                single_solid_sequence(Some(EffectNode::with_defaults(EffectType::GaussianBlur)));
            let rate = sequence.time_base();
            sequence.video_tracks[0]
                .add_clip(
                    Clip::new_solid_color(AssetId::new(), Color::WHITE, tt(30, rate), tt(10, rate))
                        .expect("second Clip"),
                )
                .expect("add second Clip");
            let mut cache = PreparedVisualProgramCache::new(4);
            let prepare = |cache: &mut PreparedVisualProgramCache, sequence: &Sequence| match cache
                .prepare(sequence)
            {
                Ok(program) => Some(program),
                Err(PreparedVisualProgramError::EffectRegistryChanged { .. }) => None,
                Err(error) => panic!("unexpected visual preparation failure: {error}"),
            };
            prepare(&mut cache, &sequence)?;

            sequence.video_tracks[0].clips[0].position = tt(1, rate);
            sequence.revision = sequence.revision.checked_next().expect("placement revision");
            let placement_only = prepare(&mut cache, &sequence)?.diagnostics();

            sequence.video_tracks[0].clips[0].effects[0].is_enabled = false;
            sequence.revision = sequence.revision.checked_next().expect("Effect revision");
            let effect_changed = prepare(&mut cache, &sequence)?.diagnostics();
            Some((placement_only, effect_changed))
        });
        assert_eq!(placement_only.prepared_clips, 2);
        assert_eq!(placement_only.reused_clips, 2);
        assert_eq!(effect_changed.prepared_clips, 2);
        assert_eq!(effect_changed.reused_clips, 1);
    }

    #[test]
    fn transition_window_changes_reprepare_only_affected_clip_contexts() {
        let rate = Rational::new(16, 1);
        let at = |frame| TimelineTime::new(frame, rate.num).unwrap();
        let range = |program: &PreparedVisualProgram, clip_id: mondrian_core::ClipId| match program
            .clip_effects
            .get(&clip_id)
            .unwrap()
        {
            PreparedClipEffects::Ready { program, .. } => {
                program.frame_context().unwrap().available_range()
            }
            PreparedClipEffects::Blocked { reason, .. } => panic!("blocked Clip: {reason}"),
        };
        let (before, extended, restored, frozen_before, reused) =
            with_stable_effect_registry(|| {
                let mut sequence = Sequence::new("Stable native owner windows");
                sequence.settings.frame_rate = rate;
                sequence.video_tracks.clear();
                let mut track = Track::new_video("Cuts");
                for start in [0, 8, 16] {
                    let mut clip =
                        Clip::new_solid_color(AssetId::new(), Color::WHITE, at(start), at(8))
                            .unwrap();
                    clip.add_effect_node(EffectNode::with_defaults(EffectType::GaussianBlur));
                    track.add_clip(clip).unwrap();
                }
                let ids = [track.clips[0].id, track.clips[1].id, track.clips[2].id];
                sequence.video_tracks.push(track);
                let mut cache = PreparedVisualProgramCache::new(4);
                let prepare =
                    |cache: &mut PreparedVisualProgramCache, sequence: &Sequence| match cache
                        .prepare(sequence)
                    {
                        Ok(program) => Some(program),
                        Err(PreparedVisualProgramError::EffectRegistryChanged { .. }) => None,
                        Err(error) => panic!("unexpected preparation error: {error}"),
                    };
                let first = prepare(&mut cache, &sequence)?;
                let before = ids.map(|id| range(&first, id));
                sequence.video_transitions.push(VideoTransition::cross_dissolve(
                    ids[0],
                    ids[1],
                    TimelineTimeRange::new(at(6), at(4)).unwrap(),
                ));
                sequence.revision = sequence.revision.checked_next().unwrap();
                let changed = prepare(&mut cache, &sequence)?;
                let extended = ids.map(|id| range(&changed, id));
                sequence.video_transitions[0].is_enabled = false;
                sequence.revision = sequence.revision.checked_next().unwrap();
                let disabled = prepare(&mut cache, &sequence)?;
                Some((
                    before,
                    extended,
                    ids.map(|id| range(&disabled, id)),
                    ids.map(|id| range(&first, id)),
                    [
                        changed.diagnostics().reused_clips,
                        disabled.diagnostics().reused_clips,
                    ],
                ))
            });
        let visible = TimelineTimeRange::new(at(0), at(8)).unwrap();
        assert_eq!(before, [visible; 3]);
        assert_eq!(
            extended,
            [
                TimelineTimeRange::new(at(0), at(10)).unwrap(),
                TimelineTimeRange::new(at(-2), at(10)).unwrap(),
                visible
            ]
        );
        assert_eq!(restored, before);
        assert_eq!(frozen_before, before);
        assert_eq!(
            reused,
            [1, 1],
            "unrelated Clip must keep its compiled context"
        );
    }

    #[test]
    fn changed_frame_grid_reprepares_clip_effect_even_when_author_stack_matches() {
        let mut sequence =
            single_solid_sequence(Some(EffectNode::with_defaults(EffectType::GaussianBlur)));
        let clip_id = sequence.video_tracks[0].clips[0].id;
        let mut cache = PreparedVisualProgramCache::new(4);
        let first = cache.prepare(&sequence).expect("initial program");
        let first_context = match first.clip_effects.get(&clip_id).expect("clip program") {
            PreparedClipEffects::Ready { program, .. } => {
                program.frame_context().expect("frame context")
            }
            PreparedClipEffects::Blocked { reason, .. } => panic!("blocked clip: {reason}"),
        };
        assert_eq!(first_context.frame_rate(), sequence.settings.frame_rate);

        sequence.settings.frame_rate = Rational::FPS_30;
        sequence.revision = sequence.revision.checked_next().expect("frame rate revision");
        let changed_rate = cache.prepare(&sequence).expect("new frame rate program");
        assert_eq!(changed_rate.diagnostics().reused_clips, 0);
        let rate_context = match changed_rate.clip_effects.get(&clip_id).expect("clip program") {
            PreparedClipEffects::Ready { program, .. } => {
                program.frame_context().expect("frame context")
            }
            PreparedClipEffects::Blocked { reason, .. } => panic!("blocked clip: {reason}"),
        };
        assert_eq!(rate_context.frame_rate(), Rational::FPS_30);

        sequence.settings.pixel_aspect_ratio =
            mondrian_core::timeline_data::PixelAspectRatio::HdAnamorphic1080;
        sequence.revision = sequence.revision.checked_next().expect("sample aspect revision");
        let changed_aspect = cache.prepare(&sequence).expect("new sample aspect program");
        assert_eq!(changed_aspect.diagnostics().reused_clips, 0);
        let aspect_context = match changed_aspect.clip_effects.get(&clip_id).expect("clip program")
        {
            PreparedClipEffects::Ready { program, .. } => {
                program.frame_context().expect("frame context")
            }
            PreparedClipEffects::Blocked { reason, .. } => panic!("blocked clip: {reason}"),
        };
        assert_eq!(aspect_context.pixel_aspect_ratio().to_f64(), 4.0 / 3.0);

        sequence.settings.resolution = Resolution { width: 10, height: 7 };
        sequence.revision = sequence.revision.checked_next().expect("project window revision");
        let changed_window = cache.prepare(&sequence).expect("new project window program");
        assert_eq!(changed_window.diagnostics().reused_clips, 0);
        let window_context = match changed_window.clip_effects.get(&clip_id).expect("clip program")
        {
            PreparedClipEffects::Ready { program, .. } => program.frame_context().expect("context"),
            PreparedClipEffects::Blocked { reason, .. } => panic!("blocked clip: {reason}"),
        };
        assert_eq!(window_context.project_geometry().width(), 10);
        assert_eq!(window_context.project_geometry().height(), 7);
        assert_eq!(window_context.frame_rate(), aspect_context.frame_rate());
        assert_eq!(
            window_context.pixel_aspect_ratio(),
            aspect_context.pixel_aspect_ratio()
        );
        sequence.revision = sequence.revision.checked_next().expect("unchanged window revision");
        let unchanged_window = cache.prepare(&sequence).expect("same project window program");
        assert_eq!(unchanged_window.diagnostics().reused_clips, 1);
    }

    #[test]
    fn dependency_refresh_retries_external_change_but_not_author_edit() {
        let author_edit_refresh = with_stable_effect_registry(|| {
            let author_edit = prepare_stable(&single_solid_sequence(Some(
                EffectNode::with_defaults(EffectType::Lut3D),
            )));
            assert_eq!(author_edit.diagnostics().blocked_clips, 1);
            Some(author_edit.dependency_refresh_required().expect("author-edit blocker evidence"))
        });
        assert!(!author_edit_refresh);

        let mut missing_file = EffectNode::with_defaults(EffectType::Lut3D);
        let path_id = EffectType::Lut3D.parameter_id("path").expect("path parameter ID");
        let processing_space_id = EffectType::Lut3D
            .parameter_id("processing_space")
            .expect("processing-space parameter ID");
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let missing_path = std::env::temp_dir().join(format!("mondrian-missing-lut-{unique}.cube"));
        missing_file
            .set_static_value_by_parameter(
                &processing_space_id,
                PropertyValue::Enum("scene_linear".to_owned()),
            )
            .expect("set LUT processing space");
        missing_file
            .set_static_value_by_parameter(
                &path_id,
                PropertyValue::Resource(ParameterResourceReference::ExternalFile {
                    path: missing_path.into(),
                }),
            )
            .expect("set missing LUT path");
        let external_change = prepare_stable(&single_solid_sequence(Some(missing_file)));
        assert_eq!(external_change.diagnostics().blocked_clips, 1);
        assert!(external_change
            .dependency_refresh_required()
            .expect("external-change blocker evidence"));
    }

    #[test]
    fn new_sequence_revision_reprepares_external_resource_effects() {
        let reused_clips = with_stable_effect_registry(|| {
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos();
            let path = std::env::temp_dir().join(format!("mondrian-visual-program-{unique}.cube"));
            std::fs::write(
                &path,
                "LUT_3D_SIZE 2
0 0 0
1 0 0
0 1 0
1 1 0
0 0 1
1 0 1
0 1 1
1 1 1
",
            )
            .expect("write LUT");

            let mut effect = EffectNode::with_defaults(EffectType::Lut3D);
            let path_id = EffectType::Lut3D.parameter_id("path").expect("path parameter ID");
            let processing_space_id = EffectType::Lut3D
                .parameter_id("processing_space")
                .expect("processing-space parameter ID");
            effect
                .set_static_value_by_parameter(
                    &processing_space_id,
                    PropertyValue::Enum("scene_linear".to_owned()),
                )
                .expect("set LUT processing space");
            effect
                .set_static_value_by_parameter(
                    &path_id,
                    PropertyValue::Resource(ParameterResourceReference::ExternalFile {
                        path: path.clone().into(),
                    }),
                )
                .expect("set LUT path");
            let mut sequence = single_solid_sequence(Some(effect));
            let mut cache = PreparedVisualProgramCache::new(4);
            let first = match cache.prepare(&sequence) {
                Ok(program) => program,
                Err(PreparedVisualProgramError::EffectRegistryChanged { .. }) => {
                    std::fs::remove_file(path).expect("remove superseded LUT");
                    return None;
                }
                Err(error) => panic!("initial resource program failed: {error}"),
            };
            assert_eq!(first.diagnostics().blocked_clips, 0);
            let refresh_required = first.dependency_refresh_required().expect("current dependency");
            if effect_registry_revision() != first.effect_registry_revision() {
                std::fs::remove_file(path).expect("remove superseded LUT");
                return None;
            }
            assert!(!refresh_required);

            sequence.video_tracks[0].clips[0].position = tt(1, sequence.time_base());
            sequence.revision = sequence.revision.checked_next().expect("placement revision");
            let replacement = match cache.prepare(&sequence) {
                Ok(program) => program,
                Err(PreparedVisualProgramError::EffectRegistryChanged { .. }) => {
                    std::fs::remove_file(path).expect("remove superseded LUT");
                    return None;
                }
                Err(error) => panic!("replacement resource program failed: {error}"),
            };
            let reused_clips = replacement.diagnostics().reused_clips;

            std::fs::remove_file(path).expect("remove LUT");
            Some(reused_clips)
        });
        assert_eq!(reused_clips, 0);
    }

    #[test]
    fn failed_replacement_leaves_last_valid_program_resident() {
        let (replacement, diagnostics, first_revision) = with_stable_effect_registry(|| {
            let mut sequence = single_solid_sequence(None);
            let mut cache = PreparedVisualProgramCache::new(4);
            let first = match cache.prepare(&sequence) {
                Ok(program) => program,
                Err(PreparedVisualProgramError::EffectRegistryChanged { .. }) => return None,
                Err(error) => panic!("first program failed: {error}"),
            };

            sequence.revision = sequence.revision.checked_next().expect("next revision");
            let duplicate = sequence.video_tracks[0].clips[0].clone();
            sequence.video_tracks[0].clips.push(duplicate);
            let replacement = cache.prepare(&sequence);
            Some((replacement, cache.diagnostics(), first.sequence_revision()))
        });
        assert!(matches!(
            replacement,
            Err(PreparedVisualProgramError::Schedule { ref reason, .. })
                if reason.contains("occurs more than once")
        ));
        assert_eq!(diagnostics.entries, 1);
        assert_eq!(diagnostics.misses, 1);
        assert_eq!(diagnostics.evictions, 0);
        assert_eq!(first_revision, SequenceRevision::INITIAL);
    }

    #[test]
    fn explicit_clear_records_every_retired_program() {
        let sequence = single_solid_sequence(None);
        let mut cache = PreparedVisualProgramCache::new(4);
        cache.prepare(&sequence).expect("resident program");

        cache.clear();

        let diagnostics = cache.diagnostics();
        assert_eq!(diagnostics.entries, 0);
        assert_eq!(diagnostics.evictions, 1);
    }

    #[test]
    fn project_color_engine_rebind_prepares_resources_and_retires_cached_snapshot() {
        let effect_type = EffectType::External("test.visual.project-color-engine".to_owned());
        let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
        let observed_by_preparer = Arc::clone(&observed);
        register_effect_definition(
            EffectDefinition::new(
                effect_type.key(),
                "Project color fixture",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(cpu_float_contract())
            .with_prepared_graph_builder(Arc::new(
                move |_, working_space, resources| {
                    let engine =
                        resources.color_engine().expect("project engine for effect preparation");
                    let space = mondrian_core::ocio_color_space_identity_name(working_space.into());
                    let processor =
                        mondrian_core::OcioNamedColorSpaceTransform::prepare(engine, space, space)
                            .expect("resolve the named processor in the bound project config");
                    observed_by_preparer.lock().unwrap().push(processor.identity().0.clone());
                    Ok(mondrian_effects::PreparedEffectEvaluator::new(Arc::new(
                        |_, _, _| Ok(()),
                    )))
                },
            )),
        )
        .expect("register project color fixture");
        let sequence = single_solid_sequence(Some(EffectNode::new(effect_type)));
        let default_engine = ColorEngine::mondrian_standard();
        let legacy_engine = ColorEngine::MondrianStandard {
            package: mondrian_core::MondrianStandardPackageIdentity::V2,
        };
        let (first, second) = with_stable_effect_registry(|| {
            let mut cache = PreparedVisualProgramCache::new(4);
            let snapshot = PreparedVisualAuthorSnapshotIdentity::new(11);
            let first = cache.bind_author_snapshot(snapshot, &sequence).ok()?;
            cache.bind_project_color_engine(&default_engine);
            let reused = cache.bind_author_snapshot(snapshot, &sequence).ok()?;
            assert!(Arc::ptr_eq(first.program(), reused.program()));
            cache.bind_project_color_engine(&legacy_engine);
            let second = cache.bind_author_snapshot(snapshot, &sequence).ok()?;
            let raw = cache.prepare(&sequence).ok()?;
            assert!(Arc::ptr_eq(second.program(), &raw));
            Some((first, second))
        });
        assert_eq!(first.program().color_engine(), &default_engine);
        assert_eq!(second.program().color_engine(), &legacy_engine);
        assert_ne!(
            first.program().key().color_engine_identity,
            second.program().key().color_engine_identity
        );
        let observed = observed.lock().unwrap();
        assert!(observed.contains(&default_engine));
        assert!(observed.contains(&legacy_engine));
    }
}
