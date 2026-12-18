//! Sequence-owned visual transitions between two strong Clip endpoints.

use crate::{clip::Clip, sequence::Sequence};
use mondrian_core::{
    automation::PropertyBag, AssetId, AuthoringFootprint, AuthoringFootprintCollector,
    AuthoringFootprintError, ClipId, SequenceId, TimelineTime, TimelineTimeRange,
    VideoTransitionId,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Definition selected for a two-input visual transition.
///
/// Built-ins and external definitions share one persistent shape. A missing definition remains
/// recoverable author intent; execution must report it as unavailable rather
/// than substituting another transition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum VideoTransitionType {
    /// Scene-linear two-input cross dissolve.
    CrossDissolve,
    /// External transition definition selected by its stable registry key.
    /// The serde tag preserves the existing project wire representation.
    #[serde(rename = "plugin")]
    External { definition_id: String },
}

impl AuthoringFootprint for VideoTransitionType {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        match self {
            Self::CrossDissolve => Ok(()),
            Self::External { definition_id } => collector.collect(definition_id),
        }
    }
}

impl VideoTransitionType {
    /// Stable definition key used by registries, diagnostics, and fingerprints.
    pub fn definition_id(&self) -> &str {
        match self {
            Self::CrossDissolve => "mondrian.video_transition.cross_dissolve",
            Self::External { definition_id } => definition_id,
        }
    }
}

/// One explicit two-input visual transition owned by a Sequence.
///
/// Track membership is intentionally derived from the two strong Clip
/// endpoints. Persisting a third `track_id` authority would permit a
/// contradictory author state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoTransition {
    /// Stable instance identity.
    pub id: VideoTransitionId,
    /// Earlier editorial Clip endpoint.
    pub left: ClipId,
    /// Later editorial Clip endpoint.
    pub right: ClipId,
    /// Sole authoritative half-open Sequence-time interval.
    pub sequence_range: TimelineTimeRange,
    /// Built-in or externally registered transition definition.
    pub transition_type: VideoTransitionType,
    /// Definition-described, exactly timed parameter state.
    pub properties: PropertyBag,
    /// Definition-specific non-parameter payload.
    pub params: serde_json::Value,
    /// Disabled instances remain editable but do not affect rendering.
    pub is_enabled: bool,
}

impl AuthoringFootprint for VideoTransition {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        let Self {
            id: _,
            left: _,
            right: _,
            sequence_range: _,
            transition_type,
            properties,
            params,
            is_enabled: _,
        } = self;
        collector.collect(transition_type)?;
        collector.collect(properties)?;
        collector.collect(params)
    }
}

/// Exact source intervals required to evaluate both Transition inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoTransitionSourceDemand {
    /// Source interval requested from the left endpoint.
    pub left: TimelineTimeRange,
    /// Source interval requested from the right endpoint.
    pub right: TimelineTimeRange,
}

/// Authoritative picture-source extent supplied at an execution-admission seam.
///
/// `Still` is an atemporal single-picture source and can be held for arbitrary
/// before/after handle demand without fabricating a duration. A time-varying
/// source instead supplies its exact half-open source-time range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "range", rename_all = "snake_case")]
pub enum PictureSourceExtent {
    /// One physical picture that may be held indefinitely.
    Still,
    /// Exact half-open extent of a time-varying picture source.
    TimelineRange(TimelineTimeRange),
}

impl PictureSourceExtent {
    /// Exact source-supported portion of a requested Sequence-time window.
    ///
    /// The constant Clip map is monotone; its inverse image is one interval.
    /// Reverse sampling retains strict-predecessor ownership, including after
    /// interpretation-grid lowering. A valid hold or Still covers the whole
    /// requested window. `None` proves no source sample in this window; absent
    /// source evidence must remain unknown at the caller, not become an empty
    /// extent. Errors preserve invalid/unrepresentable mappings.
    ///
    /// This does not clip to visible placement, evaluate Clip effects or describe
    /// a complete endpoint/lower-stack composite's image domain.
    pub fn clip_coverage(
        self,
        clip: &Clip,
        requested: TimelineTimeRange,
    ) -> mondrian_core::Result<Option<TimelineTimeRange>> {
        use mondrian_core::{FrameRounding, SourceSampleTarget, SourceSamplingBoundary};

        clip.validate_time_state()?;
        // These public ranges can arrive through deserialization or struct
        // literals, independently of their validating constructor.
        let requested = TimelineTimeRange::new(requested.start, requested.duration)?;
        if requested.is_empty() {
            return Ok(None);
        }
        let requested_end = requested.end()?;
        let Self::TimelineRange(available) = self else {
            return Ok(Some(requested));
        };
        let available = TimelineTimeRange::new(available.start, available.duration)?;
        if available.is_empty() {
            return Ok(None);
        }
        let available_end = available.end()?;
        let before = |sample: SourceSampleTarget| {
            sample.time() < available.start
                || (sample.time() == available.start
                    && sample.boundary() == SourceSamplingBoundary::StrictPredecessor)
        };
        let after = |sample: SourceSampleTarget| {
            sample.time() > available_end
                || (sample.time() == available_end
                    && sample.boundary() == SourceSamplingBoundary::Covering)
        };
        let interpret = |sample| -> mondrian_core::Result<SourceSampleTarget> {
            clip.media_interpretation()
                .map_or(Ok(sample), |i| i.resolve_source_sample(sample))
        };
        if clip.source_time_scale().numerator() == 0 {
            let sample = interpret(clip.source_time_map().sample(TimelineTime::ZERO)?)?;
            return Ok((!before(sample) && !after(sample)).then_some(requested));
        }

        let demand = source_demand_for_clip(clip, requested.start, requested_end)?;
        let first = interpret(SourceSampleTarget::covering(demand.start))?;
        let last = interpret(SourceSampleTarget::strict_predecessor(demand.end()?))?;
        if after(first) || before(last) {
            return Ok(None);
        }
        if !before(first) && !after(last) {
            return Ok(Some(requested));
        }
        // A covering interpreted sample n/r is inside [a,b) exactly when
        // ceil(a*r) <= n < ceil(b*r). Snap only the edges that actually cut this
        // window: a remote physical bound may exceed grid-index arithmetic even
        // though every requested sample and the relevant boundary are valid.
        let boundary = |time: TimelineTime| -> mondrian_core::Result<TimelineTime> {
            let Some(rate) = clip.media_interpretation().and_then(|i| i.frame_rate_override) else {
                return Ok(time);
            };
            Ok(TimelineTime::from_frame_position(
                time.to_frame_position(rate, FrameRounding::Ceil)?,
            )?)
        };
        let source_start = if before(first) {
            boundary(available.start)?
        } else {
            demand.start
        };
        let source_end = if after(last) {
            boundary(available_end)?
        } else {
            demand.end()?
        };
        if source_start >= source_end {
            return Ok(None);
        }
        let a = clip.source_to_timeline_time(source_start)?;
        let b = clip.source_to_timeline_time(source_end)?;
        let start = a.min(b).max(requested.start);
        let end = a.max(b).min(requested_end);
        if start >= end {
            return Ok(None);
        }
        Ok(Some(TimelineTimeRange::new(
            start,
            end.checked_sub(start)?,
        )?))
    }
}

/// External picture identity whose extent a Transition endpoint needs.
///
/// Generated Clip content is defined by its placement and never crosses this
/// resolver seam.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PictureSourceRef {
    /// File-backed media selected by stable Asset identity.
    MediaAsset(AssetId),
    /// Child Sequence output selected by stable Sequence identity.
    NestedSequence(SequenceId),
}

/// Side of one two-input visual Transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoTransitionEndpointSide {
    /// Earlier editorial endpoint.
    Left,
    /// Later editorial endpoint.
    Right,
}

impl std::fmt::Display for VideoTransitionEndpointSide {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Left => "left",
            Self::Right => "right",
        })
    }
}

/// Failure while validating renderer-selected Transition handles against one
/// immutable set of picture-source extent facts.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VideoTransitionSourceHandleValidationError {
    /// Selected identity is absent from the owner Sequence.
    #[error(
        "selected video Transition {transition_id} does not exist in owner Sequence {sequence_id}"
    )]
    MissingTransition {
        /// Owner Sequence.
        sequence_id: SequenceId,
        /// Renderer-selected Transition.
        transition_id: VideoTransitionId,
    },
    /// Selected identity refers to disabled author state.
    #[error(
        "selected video Transition {transition_id} is disabled in owner Sequence {sequence_id}"
    )]
    DisabledTransition {
        /// Owner Sequence.
        sequence_id: SequenceId,
        /// Renderer-selected Transition.
        transition_id: VideoTransitionId,
    },
    /// Strong endpoint, edit geometry, definition, or exact time mapping is
    /// invalid.
    #[error("video Transition {transition_id} cannot validate source handles: {reason}")]
    InvalidTransition {
        /// Transition being validated.
        transition_id: VideoTransitionId,
        /// Exact validation failure.
        reason: String,
    },
    /// The caller did not provide the selected external source's exact extent.
    #[error(
        "video Transition {transition_id} {endpoint} endpoint has no resolved picture extent for {picture_source:?}"
    )]
    MissingPictureExtent {
        /// Transition being validated.
        transition_id: VideoTransitionId,
        /// Endpoint side.
        endpoint: VideoTransitionEndpointSide,
        /// Unresolved source identity.
        picture_source: PictureSourceRef,
    },
    /// A resolver returned an extent shape that contradicts the source domain.
    #[error(
        "video Transition {transition_id} {endpoint} endpoint has invalid picture extent for {picture_source:?}: {reason}"
    )]
    InvalidPictureExtent {
        /// Transition being validated.
        transition_id: VideoTransitionId,
        /// Endpoint side.
        endpoint: VideoTransitionEndpointSide,
        /// Source whose extent is contradictory.
        picture_source: PictureSourceRef,
        /// Exact contradiction.
        reason: String,
    },
    /// The exact time-varying extent cannot satisfy the unclamped source
    /// demand. A still source never reaches this variant because it is
    /// indefinitely holdable.
    #[error(
        "video Transition {transition_id} {endpoint} endpoint demand {demand:?} exceeds picture extent {available:?} for {picture_source:?}"
    )]
    InsufficientSourceHandles {
        /// Transition being validated.
        transition_id: VideoTransitionId,
        /// Endpoint side.
        endpoint: VideoTransitionEndpointSide,
        /// Exact unclamped endpoint demand.
        demand: TimelineTimeRange,
        /// Exact resolved availability.
        available: PictureSourceExtent,
        /// Source that supplied the availability.
        picture_source: PictureSourceRef,
    },
}

/// Validate renderer-selected visual Transition handles against immutable
/// picture-source extent facts.
///
/// `selected` remains authoritative for range reachability: unrelated
/// Transitions and sources are not inspected. The resolver must project one
/// internally consistent dependency capture; this function performs no Asset
/// Library, filesystem, FFmpeg, registry, or live Project access.
pub fn validate_selected_video_transition_source_handles(
    owner: &Sequence,
    selected: &BTreeSet<VideoTransitionId>,
    mut resolve: impl FnMut(PictureSourceRef) -> Option<PictureSourceExtent>,
) -> Result<(), VideoTransitionSourceHandleValidationError> {
    for transition_id in selected {
        let transition = owner
            .video_transitions
            .iter()
            .find(|transition| transition.id == *transition_id)
            .ok_or(
                VideoTransitionSourceHandleValidationError::MissingTransition {
                    sequence_id: owner.id,
                    transition_id: *transition_id,
                },
            )?;
        if !transition.is_enabled {
            return Err(
                VideoTransitionSourceHandleValidationError::DisabledTransition {
                    sequence_id: owner.id,
                    transition_id: *transition_id,
                },
            );
        }
        crate::sequence::validate_video_transition(&owner.video_tracks, transition).map_err(
            |error| VideoTransitionSourceHandleValidationError::InvalidTransition {
                transition_id: *transition_id,
                reason: error.to_string(),
            },
        )?;
        let (left, right) = transition_endpoint_clips(owner, transition).ok_or_else(|| {
            VideoTransitionSourceHandleValidationError::InvalidTransition {
                transition_id: *transition_id,
                reason: "validated strong endpoints could not be resolved".to_owned(),
            }
        })?;
        let demand = transition.source_demand(left, right).map_err(|error| {
            VideoTransitionSourceHandleValidationError::InvalidTransition {
                transition_id: *transition_id,
                reason: error.to_string(),
            }
        })?;
        validate_endpoint_source_handles(
            transition,
            VideoTransitionEndpointSide::Left,
            left,
            demand.left,
            &mut resolve,
        )?;
        validate_endpoint_source_handles(
            transition,
            VideoTransitionEndpointSide::Right,
            right,
            demand.right,
            &mut resolve,
        )?;
    }
    Ok(())
}

impl VideoTransition {
    /// Construct an enabled Cross Dissolve with no definition-specific payload.
    pub fn cross_dissolve(left: ClipId, right: ClipId, sequence_range: TimelineTimeRange) -> Self {
        Self {
            id: VideoTransitionId::new(),
            left,
            right,
            sequence_range,
            transition_type: VideoTransitionType::CrossDissolve,
            properties: PropertyBag::default(),
            params: serde_json::Value::Object(serde_json::Map::new()),
            is_enabled: true,
        }
    }

    /// Validate definition-local state independently of endpoint geometry.
    pub fn validate_definition_state(&self) -> mondrian_core::Result<()> {
        if self.left == self.right {
            return Err(invalid_transition(self.id, "endpoints must be distinct"));
        }
        if self.sequence_range.is_empty() {
            return Err(invalid_transition(self.id, "range must not be empty"));
        }
        if self.transition_type.definition_id().trim().is_empty() {
            return Err(invalid_transition(
                self.id,
                "definition identity must not be blank",
            ));
        }
        self.properties.validate()?;
        Ok(())
    }

    /// Project the Sequence-time Transition interval into both endpoint source
    /// domains without clamping to the visible Clip ranges.
    ///
    /// The media/nested-source adapter must compare this demand with probed
    /// source extents before admitting execution. This separation prevents the
    /// timeline model from guessing external media duration.
    pub fn source_demand(
        &self,
        left: &Clip,
        right: &Clip,
    ) -> mondrian_core::Result<VideoTransitionSourceDemand> {
        let end = self.sequence_range.end()?;
        Ok(VideoTransitionSourceDemand {
            left: source_demand_for_clip(left, self.sequence_range.start, end)?,
            right: source_demand_for_clip(right, self.sequence_range.start, end)?,
        })
    }

    /// Reject source extents that cannot satisfy the exact two-input demand.
    pub fn validate_source_extents(
        &self,
        left: &Clip,
        right: &Clip,
        left_available: TimelineTimeRange,
        right_available: TimelineTimeRange,
    ) -> mondrian_core::Result<()> {
        // Preserve source-demand arithmetic validation before either admission.
        self.source_demand(left, right)?;
        if PictureSourceExtent::TimelineRange(left_available)
            .clip_coverage(left, self.sequence_range)?
            != Some(self.sequence_range)
        {
            return Err(invalid_transition(
                self.id,
                "left endpoint has insufficient source handles",
            ));
        }
        if PictureSourceExtent::TimelineRange(right_available)
            .clip_coverage(right, self.sequence_range)?
            != Some(self.sequence_range)
        {
            return Err(invalid_transition(
                self.id,
                "right endpoint has insufficient source handles",
            ));
        }
        Ok(())
    }

    /// Fork the transition instance and property identities for duplication.
    pub(crate) fn fork_author_identities(&mut self) {
        self.id = VideoTransitionId::new();
        self.properties.fork_author_identities();
    }
}

fn source_demand_for_clip(
    clip: &Clip,
    start: TimelineTime,
    end: TimelineTime,
) -> mondrian_core::Result<TimelineTimeRange> {
    let source_start = clip.timeline_to_source_time(start)?;
    let source_end = clip.timeline_to_source_time(end)?;
    let start = source_start.min(source_end);
    TimelineTimeRange::new(start, source_start.max(source_end).checked_sub(start)?)
        .map_err(Into::into)
}

fn transition_endpoint_clips<'a>(
    owner: &'a Sequence,
    transition: &VideoTransition,
) -> Option<(&'a Clip, &'a Clip)> {
    owner.video_tracks.iter().find_map(|track| {
        let left = track.clips.iter().find(|clip| clip.id == transition.left)?;
        let right = track.clips.iter().find(|clip| clip.id == transition.right)?;
        Some((left, right))
    })
}

fn validate_endpoint_source_handles(
    transition: &VideoTransition,
    endpoint: VideoTransitionEndpointSide,
    clip: &Clip,
    demand: TimelineTimeRange,
    resolve: &mut impl FnMut(PictureSourceRef) -> Option<PictureSourceExtent>,
) -> Result<(), VideoTransitionSourceHandleValidationError> {
    let transition_id = transition.id;
    let picture_source = match &clip.content {
        mondrian_core::timeline_data::ClipContent::Media { asset_id, .. } => {
            PictureSourceRef::MediaAsset(*asset_id)
        }
        mondrian_core::timeline_data::ClipContent::NestedSequence { sequence_id, .. } => {
            PictureSourceRef::NestedSequence(*sequence_id)
        }
        mondrian_core::timeline_data::ClipContent::SolidColor { .. }
        | mondrian_core::timeline_data::ClipContent::BasicTitle { .. } => return Ok(()),
        mondrian_core::timeline_data::ClipContent::AdjustmentLayer { .. } => {
            return Err(
                VideoTransitionSourceHandleValidationError::InvalidTransition {
                    transition_id,
                    reason: format!(
                        "{endpoint} endpoint Clip {} is an Adjustment Layer",
                        clip.id
                    ),
                },
            );
        }
    };
    let available = resolve(picture_source).ok_or(
        VideoTransitionSourceHandleValidationError::MissingPictureExtent {
            transition_id,
            endpoint,
            picture_source,
        },
    )?;
    if let PictureSourceExtent::TimelineRange(range) = available {
        if range.is_empty() {
            return Err(
                VideoTransitionSourceHandleValidationError::InvalidPictureExtent {
                    transition_id,
                    endpoint,
                    picture_source,
                    reason: "a time-varying picture extent must not be empty".to_owned(),
                },
            );
        }
        if matches!(picture_source, PictureSourceRef::NestedSequence(_))
            && range.start != TimelineTime::ZERO
        {
            return Err(
                VideoTransitionSourceHandleValidationError::InvalidPictureExtent {
                    transition_id,
                    endpoint,
                    picture_source,
                    reason: "a nested Sequence picture extent must begin at Timeline Time zero"
                        .to_owned(),
                },
            );
        }
    } else if matches!(picture_source, PictureSourceRef::NestedSequence(_)) {
        return Err(
            VideoTransitionSourceHandleValidationError::InvalidPictureExtent {
                transition_id,
                endpoint,
                picture_source,
                reason: "a nested Sequence must publish an exact Timeline range, not Still"
                    .to_owned(),
            },
        );
    }
    let coverage = available.clip_coverage(clip, transition.sequence_range).map_err(|error| {
        VideoTransitionSourceHandleValidationError::InvalidPictureExtent {
            transition_id,
            endpoint,
            picture_source,
            reason: error.to_string(),
        }
    })?;
    let satisfies = coverage == Some(transition.sequence_range);
    if satisfies {
        Ok(())
    } else {
        Err(
            VideoTransitionSourceHandleValidationError::InsufficientSourceHandles {
                transition_id,
                endpoint,
                demand,
                available,
                picture_source,
            },
        )
    }
}

pub(crate) fn invalid_transition(
    id: VideoTransitionId,
    reason: impl Into<String>,
) -> mondrian_core::MondrianError {
    mondrian_core::MondrianError::WorkflowStepFailed {
        step_id: "validate_video_transition".to_owned(),
        reason: format!("video Transition {id}: {}", reason.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::{AssetId, FramePosition, Rational};
    use std::collections::BTreeSet;

    #[test]
    fn external_transition_preserves_project_wire_and_definition_identity() {
        let wire =
            serde_json::json!({ "type": "plugin", "definition_id": "plugin.saved.transition" });
        let definition: VideoTransitionType =
            serde_json::from_value(wire.clone()).expect("read transition");
        assert_eq!(
            definition,
            VideoTransitionType::External {
                definition_id: "plugin.saved.transition".to_owned()
            }
        );
        assert_eq!(definition.definition_id(), "plugin.saved.transition");
        assert_eq!(
            serde_json::to_value(&definition).expect("write transition"),
            wire
        );
    }

    fn tt(frame: i64) -> TimelineTime {
        TimelineTime::from_frame_position(FramePosition::new(frame, Rational::new(1, 25)))
            .expect("test time")
    }

    #[test]
    fn source_handle_validation_uses_unclamped_two_input_demands() {
        let left = Clip::new(AssetId::new(), tt(0), tt(10)).expect("left");
        let mut right = Clip::new(AssetId::new(), tt(10), tt(10)).expect("right");
        right.set_source_origin(tt(5)).expect("set source origin");
        let transition = VideoTransition::cross_dissolve(
            left.id,
            right.id,
            TimelineTimeRange::new(tt(8), tt(4)).expect("transition range"),
        );

        let demand = transition.source_demand(&left, &right).expect("source demand");
        assert_eq!(
            demand.left,
            TimelineTimeRange::new(tt(8), tt(4)).expect("left demand")
        );
        assert_eq!(
            demand.right,
            TimelineTimeRange::new(tt(3), tt(4)).expect("right demand")
        );
        assert!(transition
            .validate_source_extents(
                &left,
                &right,
                TimelineTimeRange::new(tt(0), tt(10)).expect("short left"),
                TimelineTimeRange::new(tt(0), tt(20)).expect("right source"),
            )
            .is_err());
        transition
            .validate_source_extents(
                &left,
                &right,
                TimelineTimeRange::new(tt(0), tt(20)).expect("left source"),
                TimelineTimeRange::new(tt(0), tt(20)).expect("right source"),
            )
            .expect("sufficient handles");
    }

    fn adjacent_media_transition() -> (Sequence, VideoTransitionId, AssetId, AssetId) {
        let left_asset = AssetId::new();
        let right_asset = AssetId::new();
        let mut owner = Sequence::new("picture source handles");
        let left = Clip::new(left_asset, tt(0), tt(10)).expect("left");
        let right = Clip::new(right_asset, tt(10), tt(10)).expect("right");
        let transition = VideoTransition::cross_dissolve(
            left.id,
            right.id,
            TimelineTimeRange::new(tt(8), tt(4)).expect("transition range"),
        );
        let transition_id = transition.id;
        owner.video_tracks[0].add_clip(left).expect("left");
        owner.video_tracks[0].add_clip(right).expect("right");
        owner.video_transitions.push(transition);
        (owner, transition_id, left_asset, right_asset)
    }

    #[test]
    fn picture_source_coverage_projects_exact_forward_reverse_and_interpreted_edges() {
        use mondrian_core::TimeScale;
        let at = |n, d| TimelineTime::new(n, d).unwrap();
        let range = |a: TimelineTime, b: TimelineTime| {
            TimelineTimeRange::new(a, b.checked_sub(a).unwrap()).unwrap()
        };
        let mut clip = Clip::new(AssetId::new(), at(2, 1), at(1, 32)).unwrap();
        clip.clip_time_in = at(17, 13);
        let source = PictureSourceExtent::TimelineRange(range(at(0, 1), at(1, 3)));
        let window = range(at(1, 1), at(3, 1));
        for (scale, rate, expected) in [
            (
                TimeScale::new(3, 2).unwrap(),
                None,
                range(at(17, 9), at(19, 9)),
            ),
            (
                TimeScale::new(-3, 2).unwrap(),
                None,
                range(at(17, 9), at(19, 9)),
            ),
            (
                TimeScale::new(3, 2).unwrap(),
                Some(Rational::new(4, 1)),
                range(at(17, 9), at(20, 9)),
            ),
            (
                TimeScale::new(-3, 2).unwrap(),
                Some(Rational::new(4, 1)),
                range(at(16, 9), at(19, 9)),
            ),
        ] {
            clip.set_constant_source_time_map(at(1, 6), scale).unwrap();
            clip.media_interpretation_mut().unwrap().frame_rate_override = rate;
            assert_eq!(source.clip_coverage(&clip, window).unwrap(), Some(expected));
            // A source query may extend beyond both visible Clip edges. Only
            // its own exact window clips the result, never placement duration.
            let inner = range(at(2, 1), at(25, 12));
            assert_eq!(source.clip_coverage(&clip, inner).unwrap(), Some(inner));
        }
    }

    #[test]
    fn picture_source_coverage_matches_canonical_samples_across_grids_and_holds() {
        use crate::ClipSourceTimeMap;
        use mondrian_core::{SourceSampleTarget, SourceSamplingBoundary, TimeScale};
        let at = |n, d| TimelineTime::new(n, d).unwrap();
        let range = |a: TimelineTime, b: TimelineTime| {
            TimelineTimeRange::new(a, b.checked_sub(a).unwrap()).unwrap()
        };
        let window = range(at(-2, 1), at(3, 1));
        let mut clip = Clip::new(AssetId::new(), at(1, 7), at(1, 16)).unwrap();
        for available in [range(at(1, 5), at(7, 5)), range(at(1, 5), at(3, 10))] {
            let end = available.end().unwrap();
            for map in [
                ClipSourceTimeMap::constant(at(3, 7), TimeScale::new(3, 2).unwrap()),
                ClipSourceTimeMap::constant(at(3, 7), TimeScale::new(-3, 2).unwrap()),
                ClipSourceTimeMap::hold(SourceSampleTarget::covering(available.start)),
                ClipSourceTimeMap::hold(SourceSampleTarget::strict_predecessor(available.start)),
                ClipSourceTimeMap::hold(SourceSampleTarget::covering(end)),
                ClipSourceTimeMap::hold(SourceSampleTarget::strict_predecessor(end)),
            ] {
                clip.replace_source_time_map(map).unwrap();
                for rate in [
                    None,
                    Some(Rational::new(3, 1)),
                    Some(Rational::new(30_000, 1_001)),
                ] {
                    clip.media_interpretation_mut().unwrap().frame_rate_override = rate;
                    let coverage = PictureSourceExtent::TimelineRange(available)
                        .clip_coverage(&clip, window)
                        .unwrap();
                    let mut points: Vec<_> = (-64..96).map(|n| at(n, 32)).collect();
                    if let Some(coverage) = coverage {
                        for boundary in [coverage.start, coverage.end().unwrap()] {
                            points.extend([
                                boundary.checked_sub(at(1, 10_000)).unwrap(),
                                boundary,
                                boundary.checked_add(at(1, 10_000)).unwrap(),
                            ]);
                        }
                    }
                    for time in points.into_iter().filter(|t| window.contains(*t).unwrap()) {
                        // Independent forward execution is the oracle for the
                        // inverse interval, including exact half-open edges.
                        let sample = clip
                            .media_interpretation()
                            .unwrap()
                            .resolve_source_sample(clip.timeline_to_source_sample(time).unwrap())
                            .unwrap();
                        let expected = match sample.boundary() {
                            SourceSamplingBoundary::Covering => {
                                sample.time() >= available.start && sample.time() < end
                            }
                            SourceSamplingBoundary::StrictPredecessor => {
                                sample.time() > available.start && sample.time() <= end
                            }
                        };
                        assert_eq!(
                            coverage.is_some_and(|r| r.contains(time).unwrap()),
                            expected,
                            "time {time}, source {available:?}, map {:?}, rate {rate:?}",
                            clip.source_time_map()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn picture_source_coverage_keeps_absence_distinct_from_arithmetic_failure() {
        let at = |n, d| TimelineTime::new(n, d).unwrap();
        let mut clip = Clip::new(AssetId::new(), at(0, 1), at(1, 16)).unwrap();
        clip.media_interpretation_mut().unwrap().frame_rate_override = Some(Rational::new(16, 1));
        let window = TimelineTimeRange::new(at(0, 1), at(2, 1)).unwrap();
        let wide = PictureSourceExtent::TimelineRange(
            TimelineTimeRange::new(at(1, 1), at(i64::MAX / 2, 1)).unwrap(),
        );
        assert_eq!(
            wide.clip_coverage(&clip, window).unwrap(),
            Some(TimelineTimeRange::new(at(1, 1), at(1, 1)).unwrap(),),
            "an irrelevant remote bound cannot overflow a bounded source query"
        );
        let no_grid_sample = PictureSourceExtent::TimelineRange(
            TimelineTimeRange::new(at(1, 5), at(1, 10)).unwrap(),
        );
        clip.media_interpretation_mut().unwrap().frame_rate_override = Some(Rational::new(3, 1));
        assert_eq!(no_grid_sample.clip_coverage(&clip, window).unwrap(), None);
        let empty = TimelineTimeRange::new(at(1, 7), TimelineTime::ZERO).unwrap();
        assert_eq!(wide.clip_coverage(&clip, empty).unwrap(), None);
        assert_eq!(
            PictureSourceExtent::Still.clip_coverage(&clip, window).unwrap(),
            Some(window)
        );
        let negative = TimelineTimeRange { start: at(0, 1), duration: at(-1, 1) };
        assert!(wide.clip_coverage(&clip, negative).is_err());
        assert!(PictureSourceExtent::TimelineRange(negative)
            .clip_coverage(&clip, window)
            .is_err());
        let overflow = TimelineTimeRange::new(at(i64::MAX, 1), at(1, 1)).unwrap();
        assert!(PictureSourceExtent::Still.clip_coverage(&clip, overflow).is_err());
        assert!(PictureSourceExtent::TimelineRange(overflow)
            .clip_coverage(&clip, window)
            .is_err());
        clip.media_interpretation_mut().unwrap().frame_rate_override =
            Some(Rational::new(i64::MAX, 1));
        let unrepresentable = TimelineTimeRange::new(at(2, 1), at(1, 1)).unwrap();
        assert!(
            wide.clip_coverage(&clip, unrepresentable).is_err(),
            "arithmetic failure must not be relabeled as proven absent imagery"
        );
    }

    #[test]
    fn picture_source_coverage_requires_a_canonical_clip_time_contract() {
        use crate::ClipSourceTimeMap;
        use mondrian_core::{SourceSamplingBoundary, TimeScale};
        let one = TimelineTime::new(1, 1).unwrap();
        let mut clip = Clip::new(AssetId::new(), TimelineTime::ZERO, one).unwrap();
        let original = clip.source_time_map().clone();
        let invalid = ClipSourceTimeMap::Constant {
            source_origin: TimelineTime::ZERO,
            scale: TimeScale::ONE,
            sampling_boundary: SourceSamplingBoundary::StrictPredecessor,
        };
        assert!(
            clip.replace_source_time_map(invalid).is_err(),
            "the mutation boundary must preserve a canonical time map"
        );
        assert_eq!(clip.source_time_map(), &original);
        // Loading can precede normal author-contract admission. If a future
        // loader rejects this state earlier, that also satisfies the contract.
        let mut stored = serde_json::to_value(&clip).unwrap();
        stored["source_time_map"]["sampling_boundary"] = serde_json::json!("strict_predecessor");
        let Ok(clip) = serde_json::from_value::<Clip>(stored) else {
            return;
        };
        let window = TimelineTimeRange::new(TimelineTime::ZERO, one).unwrap();
        for source in [
            PictureSourceExtent::Still,
            PictureSourceExtent::TimelineRange(window),
        ] {
            assert!(
                source.clip_coverage(&clip, window).is_err(),
                "a noncanonical map cannot produce half-open source coverage"
            );
        }
    }

    fn assert_source_handle_admission(
        source_map: crate::ClipSourceTimeMap,
        frame_rate_override: Option<Rational>,
        available: TimelineTimeRange,
        expected: bool,
    ) {
        use crate::ClipSourceTimeMap;
        use mondrian_core::{SourceSampleTarget, TimeScale};
        let rate = Rational::new(16, 1);
        let at = |frame: i64| TimelineTime::new(frame, rate.num).unwrap();
        for side in [
            VideoTransitionEndpointSide::Left,
            VideoTransitionEndpointSide::Right,
        ] {
            let mut owner = Sequence::new("Transition source sampling");
            owner.settings.frame_rate = rate;
            owner.video_tracks.clear();
            let mut track = crate::Track::new_video("V1");
            let mut left = Clip::new(AssetId::new(), at(0), at(16)).unwrap();
            let mut right = Clip::new(AssetId::new(), at(16), at(16)).unwrap();
            let middle = available
                .start
                .checked_add(
                    available.duration.checked_scale(TimeScale::new(1, 2).unwrap()).unwrap(),
                )
                .unwrap();
            for clip in [&mut left, &mut right] {
                clip.replace_source_time_map(ClipSourceTimeMap::hold(
                    SourceSampleTarget::covering(middle),
                ))
                .unwrap();
            }
            let selected_clip = if side == VideoTransitionEndpointSide::Left {
                &mut left
            } else {
                &mut right
            };
            // The calibration map uses Sequence coordinates. Preserve that
            // same demand when testing the right Clip's different placement.
            let placed_map =
                source_map.with_source_origin(source_map.map(selected_clip.position).unwrap());
            selected_clip.replace_source_time_map(placed_map).unwrap();
            selected_clip.media_interpretation_mut().unwrap().frame_rate_override =
                frame_rate_override;
            let transition = VideoTransition::cross_dissolve(
                left.id,
                right.id,
                TimelineTimeRange::new(at(12), at(8)).unwrap(),
            );
            let direct = transition.validate_source_extents(&left, &right, available, available);
            assert_eq!(
                    direct.is_ok(),
                    expected,
                    "direct {side:?}: {source_map:?}, override {frame_rate_override:?}, extent {available:?}"
                );
            let id = transition.id;
            track.add_clip(left).unwrap();
            track.add_clip(right).unwrap();
            owner.video_tracks.push(track);
            owner.video_transitions.push(transition);
            let captured = validate_selected_video_transition_source_handles(
                &owner,
                &BTreeSet::from([id]),
                |_| Some(PictureSourceExtent::TimelineRange(available)),
            );
            assert_eq!(captured.is_ok(), expected, "captured {side:?}: {source_map:?}, override {frame_rate_override:?}, extent {available:?}");
            if !expected {
                assert!(
                    matches!(captured, Err(VideoTransitionSourceHandleValidationError::InsufficientSourceHandles { endpoint, .. }) if endpoint == side)
                );
            }
        }
    }

    #[test]
    fn held_transition_handles_retain_the_original_source_sample_boundary() {
        use crate::ClipSourceTimeMap;
        use mondrian_core::SourceSampleTarget;
        let rate = Rational::new(16, 1);
        let at = |frame: i64| TimelineTime::new(frame, rate.num).unwrap();
        let available = TimelineTimeRange::new(at(10), at(16)).unwrap();
        let end = available.end().unwrap();
        for sample in [
            SourceSampleTarget::covering(available.start),
            SourceSampleTarget::strict_predecessor(available.start),
            SourceSampleTarget::covering(end),
            SourceSampleTarget::strict_predecessor(end),
            SourceSampleTarget::covering(at(18)),
            SourceSampleTarget::strict_predecessor(at(18)),
            SourceSampleTarget::covering(at(9)),
            SourceSampleTarget::strict_predecessor(at(27)),
        ] {
            // Observe the selected frame on an independent concrete source grid.
            let frame = sample.to_frame_position(rate).unwrap().frame;
            assert_source_handle_admission(
                ClipSourceTimeMap::hold(sample),
                None,
                available,
                (10..26).contains(&frame),
            );
        }
    }

    #[test]
    fn transition_handles_follow_the_interpreted_source_grid() {
        use crate::ClipSourceTimeMap;
        use mondrian_core::{SourceSampleTarget, TimeScale};
        let rate = Rational::new(16, 1);
        let at = |frame: i64| TimelineTime::new(frame, rate.num).unwrap();
        // The physical source ends inside interpretation frame 25. Requests at
        // that source end still select its existing frame after grid lowering.
        let end = TimelineTime::new(103, 64).unwrap();
        let available = TimelineTimeRange::new(at(10), end.checked_sub(at(10)).unwrap()).unwrap();
        for (map, expected) in [
            (
                ClipSourceTimeMap::hold(SourceSampleTarget::covering(end)),
                true,
            ),
            (
                ClipSourceTimeMap::hold(SourceSampleTarget::strict_predecessor(at(10))),
                false,
            ),
            (
                ClipSourceTimeMap::hold(SourceSampleTarget::strict_predecessor(at(26))),
                true,
            ),
            (
                ClipSourceTimeMap::hold(SourceSampleTarget::covering(at(26))),
                false,
            ),
            // Both directions select exactly interpretation frames [10, 26).
            (
                ClipSourceTimeMap::constant(at(-14), TimeScale::new(2, 1).unwrap()),
                true,
            ),
            (
                ClipSourceTimeMap::constant(at(50), TimeScale::new(-2, 1).unwrap()),
                true,
            ),
            (
                ClipSourceTimeMap::constant(at(-15), TimeScale::new(2, 1).unwrap()),
                false,
            ),
            (
                ClipSourceTimeMap::constant(at(51), TimeScale::new(-2, 1).unwrap()),
                false,
            ),
        ] {
            assert_source_handle_admission(map, Some(rate), available, expected);
        }
        let start = TimelineTime::new(41, 64).unwrap();
        let available = TimelineTimeRange::new(start, at(26).checked_sub(start).unwrap()).unwrap();
        // The raw coordinate is in range, but its interpreted frame starts
        // before the available source. Coordinate-only admission is unsafe.
        assert_source_handle_admission(
            ClipSourceTimeMap::hold(SourceSampleTarget::covering(start)),
            Some(rate),
            available,
            false,
        );
    }

    #[test]
    fn still_picture_extent_satisfies_both_before_and_after_handle_demand() {
        let (owner, transition_id, left_asset, right_asset) = adjacent_media_transition();
        let selected = BTreeSet::from([transition_id]);
        let transition = &owner.video_transitions[0];
        let left = &owner.video_tracks[0].clips[0];
        let right = &owner.video_tracks[0].clips[1];
        let demand = transition.source_demand(left, right).expect("source demand");
        assert_eq!(
            demand.left,
            TimelineTimeRange::new(tt(8), tt(4)).expect("left after-handle demand")
        );
        assert_eq!(
            demand.right,
            TimelineTimeRange::new(tt(-2), tt(4)).expect("right before-handle demand")
        );

        validate_selected_video_transition_source_handles(&owner, &selected, |source| {
            matches!(
                source,
                PictureSourceRef::MediaAsset(asset_id)
                    if asset_id == left_asset || asset_id == right_asset
            )
            .then_some(PictureSourceExtent::Still)
        })
        .expect("one physical still may be held for arbitrary handles");
    }

    #[test]
    fn time_varying_picture_extent_reports_the_exact_insufficient_endpoint() {
        let (owner, transition_id, left_asset, right_asset) = adjacent_media_transition();
        let selected = BTreeSet::from([transition_id]);
        let short_left = TimelineTimeRange::new(tt(0), tt(10)).expect("short left extent");
        let long = TimelineTimeRange::new(tt(0), tt(20)).expect("long extent");
        let error =
            validate_selected_video_transition_source_handles(&owner, &selected, |source| {
                match source {
                    PictureSourceRef::MediaAsset(asset_id) if asset_id == left_asset => {
                        Some(PictureSourceExtent::TimelineRange(short_left))
                    }
                    PictureSourceRef::MediaAsset(asset_id) if asset_id == right_asset => {
                        Some(PictureSourceExtent::TimelineRange(long))
                    }
                    PictureSourceRef::MediaAsset(_) | PictureSourceRef::NestedSequence(_) => None,
                }
            })
            .expect_err("left source has no post-cut handle");
        assert!(matches!(
            error,
            VideoTransitionSourceHandleValidationError::InsufficientSourceHandles {
                transition_id: actual,
                endpoint: VideoTransitionEndpointSide::Left,
                demand,
                available: PictureSourceExtent::TimelineRange(available),
                picture_source: PictureSourceRef::MediaAsset(actual_asset),
            } if actual == transition_id
                && actual_asset == left_asset
                && demand == TimelineTimeRange::new(tt(8), tt(4)).expect("left demand")
                && available == short_left
        ));

        let error =
            validate_selected_video_transition_source_handles(&owner, &selected, |source| {
                match source {
                    PictureSourceRef::MediaAsset(asset_id) if asset_id == left_asset => {
                        Some(PictureSourceExtent::TimelineRange(long))
                    }
                    PictureSourceRef::MediaAsset(asset_id) if asset_id == right_asset => {
                        Some(PictureSourceExtent::TimelineRange(long))
                    }
                    PictureSourceRef::MediaAsset(_) | PictureSourceRef::NestedSequence(_) => None,
                }
            })
            .expect_err("right source has no pre-zero handle");
        assert!(matches!(
            error,
            VideoTransitionSourceHandleValidationError::InsufficientSourceHandles {
                transition_id: actual,
                endpoint: VideoTransitionEndpointSide::Right,
                demand,
                picture_source: PictureSourceRef::MediaAsset(actual_asset),
                ..
            } if actual == transition_id
                && actual_asset == right_asset
                && demand == TimelineTimeRange::new(tt(-2), tt(4)).expect("right demand")
        ));
    }

    #[test]
    fn nested_sequence_requires_a_zero_based_time_varying_extent() {
        let left_child = SequenceId::new();
        let right_child = SequenceId::new();
        let mut owner = Sequence::new("nested source handles");
        let left = Clip::new_nested_sequence(left_child, tt(0), tt(10), None).expect("nested left");
        let mut right =
            Clip::new_nested_sequence(right_child, tt(10), tt(10), None).expect("nested right");
        right.set_source_origin(tt(2)).expect("incoming child handle");
        let transition = VideoTransition::cross_dissolve(
            left.id,
            right.id,
            TimelineTimeRange::new(tt(8), tt(4)).expect("transition range"),
        );
        let transition_id = transition.id;
        owner.video_tracks[0].add_clip(left).expect("left");
        owner.video_tracks[0].add_clip(right).expect("right");
        owner.video_transitions.push(transition);
        let selected = BTreeSet::from([transition_id]);

        let error = validate_selected_video_transition_source_handles(&owner, &selected, |_| {
            Some(PictureSourceExtent::Still)
        })
        .expect_err("nested output is a timed source even when its pixels are static");
        assert!(matches!(
            error,
            VideoTransitionSourceHandleValidationError::InvalidPictureExtent {
                endpoint: VideoTransitionEndpointSide::Left,
                picture_source: PictureSourceRef::NestedSequence(sequence_id),
                ..
            } if sequence_id == left_child
        ));

        let shifted = TimelineTimeRange::new(tt(1), tt(20)).expect("shifted child Timeline range");
        let error = validate_selected_video_transition_source_handles(&owner, &selected, |_| {
            Some(PictureSourceExtent::TimelineRange(shifted))
        })
        .expect_err("child Timeline source starts at zero");
        assert!(matches!(
            error,
            VideoTransitionSourceHandleValidationError::InvalidPictureExtent {
                endpoint: VideoTransitionEndpointSide::Left,
                picture_source: PictureSourceRef::NestedSequence(sequence_id),
                ..
            } if sequence_id == left_child
        ));

        let complete = TimelineTimeRange::new(tt(0), tt(20)).expect("complete child extent");
        validate_selected_video_transition_source_handles(&owner, &selected, |source| {
            matches!(
                source,
                PictureSourceRef::NestedSequence(sequence_id)
                    if sequence_id == left_child || sequence_id == right_child
            )
            .then_some(PictureSourceExtent::TimelineRange(complete))
        })
        .expect("both frozen child extents satisfy the transition");
    }

    #[test]
    fn selected_identity_set_is_the_only_reachability_authority() {
        let (mut owner, transition_id, _, _) = adjacent_media_transition();
        validate_selected_video_transition_source_handles(
            &owner,
            &BTreeSet::new(),
            |_| -> Option<PictureSourceExtent> {
                panic!("an unselected source must not be resolved")
            },
        )
        .expect("unselected Transition is irrelevant");

        owner.video_transitions[0].is_enabled = false;
        let error = validate_selected_video_transition_source_handles(
            &owner,
            &BTreeSet::from([transition_id]),
            |_| -> Option<PictureSourceExtent> {
                panic!("a disabled selected Transition fails before source lookup")
            },
        )
        .expect_err("renderer evidence cannot select disabled author state");
        assert!(matches!(
            error,
            VideoTransitionSourceHandleValidationError::DisabledTransition {
                sequence_id,
                transition_id: actual,
            } if sequence_id == owner.id && actual == transition_id
        ));
    }
}
