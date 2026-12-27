//! Product Adapter for Asset-backed professional Insert Edit.

use super::product_action::TimelineInsertAssetPayload;
use super::timeline_asset_placement::{AssetPlacementRange, PreparedAssetClipSource};
use super::AppState;
use mondrian_assets::AssetKind;
use mondrian_core::timeline_data::EditorialSourceIdentity;
use mondrian_core::{
    events::AppEvent, FramePosition, FrameRounding, MondrianError, PictureInterpretationError,
    Resolution, ResolvedPictureGeometry, SmpteTimecodeReference, TimelineTime, TimelineTimeRange,
    VideoStreamInfo,
};
use mondrian_timeline::{
    apply_insert_edit, Clip, InsertEditOutcome, InsertEditPlacement, InsertEditRequest,
    InsertTimelineStatePolicy,
};
use std::collections::BTreeSet;

/// Product default content color for newly authored Solid Color clips.
pub(crate) const DEFAULT_SOLID_COLOR_CLIP_COLOR: mondrian_core::Color =
    mondrian_core::Color::from_hex(0x808080);

impl AppState {
    /// Whether one exact Asset Insert can execute against current author state.
    pub fn can_insert_asset_from_product_action(
        &self,
        payload: &TimelineInsertAssetPayload,
    ) -> bool {
        self.prepare_insert_asset(payload).is_ok()
    }

    /// Insert one Asset source selection through explicit target/ripple scope.
    ///
    /// The Product payload already carries exact canonical author time. Scope
    /// registration, structural editing, validation, revision advancement, and
    /// Undo publication form one Author Transaction.
    pub fn insert_asset_from_ui(
        &mut self,
        payload: TimelineInsertAssetPayload,
    ) -> mondrian_core::Result<InsertEditOutcome> {
        let source = self.prepare_insert_asset(&payload)?;

        let timeline_state_policy = payload.timeline_state_policy;
        let insert_at = payload.at;
        let duration = payload.duration;
        let (playhead_time_before, frame_rate) = {
            let sequence = self.active_sequence().ok_or_else(|| insert_error("当前无序列"))?;
            (
                TimelineTime::from_frame_position(FramePosition::new(
                    self.current_frame(),
                    sequence.time_base(),
                ))?,
                sequence.settings.frame_rate,
            )
        };
        let (sequence_id, outcome) =
            self.commit_active_sequence_edit("插入编辑", move |sequence| {
                let at = payload.at;
                let duration = payload.duration;
                let mut placements = Vec::with_capacity(2);
                let link_group = source.linked_group();
                if let Some(track_id) = payload.video_target_track_id {
                    placements.push(InsertEditPlacement {
                        track_id,
                        offset: TimelineTime::ZERO,
                        clip: source.video_clip(sequence, TimelineTime::ZERO, link_group)?,
                    });
                }
                if let Some(track_id) = payload.audio_target_track_id {
                    placements.push(InsertEditPlacement {
                        track_id,
                        offset: TimelineTime::ZERO,
                        clip: source.audio_clip(sequence, TimelineTime::ZERO, link_group)?,
                    });
                }

                let request = InsertEditRequest {
                    at,
                    duration,
                    placements,
                    ripple_tracks: payload.ripple_track_ids.into_iter().collect::<BTreeSet<_>>(),
                    automation_policy: payload.automation_policy,
                    transition_policy: payload.transition_policy,
                    timeline_state_policy: payload.timeline_state_policy,
                };
                let outcome = apply_insert_edit(sequence, &request)
                    .map_err(|error| insert_error(error.to_string()))?;
                Ok((sequence.id, outcome))
            })?;

        for clip_id in &outcome.inserted_clip_ids {
            self.event_bus.publish(AppEvent::ClipAdded { sequence_id, clip_id: *clip_id });
        }
        if timeline_state_policy == InsertTimelineStatePolicy::FollowEdit
            && playhead_time_before >= insert_at
        {
            let next = playhead_time_before.checked_add(duration)?;
            let frame = next.to_frame_position(frame_rate, FrameRounding::Nearest)?.frame.max(0);
            self.reconcile_playhead_after_committed_authoring_change(frame, "timeline_insert");
        }
        Ok(outcome)
    }

    fn prepare_insert_asset(
        &self,
        payload: &TimelineInsertAssetPayload,
    ) -> mondrian_core::Result<PreparedAssetClipSource> {
        if payload.at.is_negative()
            || payload.source_in.is_negative()
            || payload.duration <= TimelineTime::ZERO
        {
            return Err(insert_error(
                "insert/source time must be non-negative and duration must be positive",
            ));
        }
        let sequence = self.active_sequence().ok_or_else(|| insert_error("当前无序列"))?;
        validate_insert_tracks(sequence, payload)?;
        let asset = self
            .asset_library()
            .ok_or_else(|| insert_error("Asset Library is not connected"))?
            .get_asset(payload.asset_id)?
            .ok_or_else(|| MondrianError::AssetNotFound {
                asset_id: payload.asset_id.to_string(),
            })?;
        PreparedAssetClipSource::new(
            &asset,
            AssetPlacementRange::Selected(TimelineTimeRange::new(
                payload.source_in,
                payload.duration,
            )?),
            payload.video_target_track_id.is_some(),
            payload.audio_target_track_id.is_some(),
        )
    }
}

pub(super) fn validate_insert_tracks(
    sequence: &mondrian_timeline::Sequence,
    payload: &TimelineInsertAssetPayload,
) -> mondrian_core::Result<()> {
    let ripple_tracks = payload.ripple_track_ids.iter().copied().collect::<BTreeSet<_>>();
    if ripple_tracks.is_empty() {
        return Err(insert_error(
            "Insert requires an explicit non-empty ripple Track closure",
        ));
    }
    let targets = [payload.video_target_track_id, payload.audio_target_track_id]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    if targets.is_empty() || targets.iter().any(|track_id| !ripple_tracks.contains(track_id)) {
        return Err(insert_error(
            "every target Track must belong to the ripple closure",
        ));
    }
    validate_asset_target_tracks(
        sequence,
        payload.video_target_track_id,
        payload.audio_target_track_id,
    )?;
    for track_id in ripple_tracks {
        let track = sequence
            .video_tracks
            .iter()
            .chain(&sequence.audio_tracks)
            .find(|track| track.id == track_id)
            .ok_or_else(|| MondrianError::TrackNotFound { track_id: track_id.to_string() })?;
        if track.is_locked {
            return Err(MondrianError::TrackLocked { track_id: track_id.to_string() });
        }
    }
    Ok(())
}

/// Shared direct-placement Track contract for explicit Insert and Overwrite.
pub(super) fn validate_asset_target_tracks(
    sequence: &mondrian_timeline::Sequence,
    video_target: Option<mondrian_core::TrackId>,
    audio_target: Option<mondrian_core::TrackId>,
) -> mondrian_core::Result<()> {
    if video_target.is_none() && audio_target.is_none() {
        return Err(insert_error("placement requires a target Track"));
    }
    if let Some(track_id) = video_target {
        let track = sequence
            .video_tracks
            .iter()
            .find(|track| track.id == track_id)
            .ok_or_else(|| MondrianError::TrackNotFound { track_id: track_id.to_string() })?;
        if track.is_locked {
            return Err(MondrianError::TrackLocked { track_id: track_id.to_string() });
        }
    }
    if let Some(track_id) = audio_target {
        let track = sequence
            .audio_tracks
            .iter()
            .find(|track| track.id == track_id)
            .ok_or_else(|| MondrianError::TrackNotFound { track_id: track_id.to_string() })?;
        if track.is_locked {
            return Err(MondrianError::TrackLocked { track_id: track_id.to_string() });
        }
    }
    Ok(())
}

pub(super) fn create_asset_clip(
    kind: AssetKind,
    asset_id: mondrian_core::AssetId,
    position: TimelineTime,
    duration: TimelineTime,
) -> mondrian_core::Result<Clip> {
    match kind {
        AssetKind::Video => Clip::new(asset_id, position, duration),
        AssetKind::StillImage => Clip::new_still_image(asset_id, position, duration),
        AssetKind::AdjustmentLayer => Clip::new_adjustment_layer(asset_id, position, duration),
        AssetKind::SolidColor => {
            Clip::new_solid_color(asset_id, DEFAULT_SOLID_COLOR_CLIP_COLOR, position, duration)
        }
        AssetKind::Audio => Err(insert_error(
            "audio-only Assets cannot create a video placement",
        )),
    }
}

/// Picture geometry and the optional editorial clock from one Asset revision.
#[derive(Clone, Copy, Debug)]
pub(super) struct AssetPlacementPicture {
    geometry: ResolvedPictureGeometry,
    source_timecode: Option<SmpteTimecodeReference>,
}

impl AssetPlacementPicture {
    pub(super) fn resolve(video: &VideoStreamInfo) -> Result<Self, PictureInterpretationError> {
        Ok(Self {
            geometry: ResolvedPictureGeometry::resolve(
                Resolution { width: video.width, height: video.height },
                video.picture,
                None,
                None,
            )?,
            source_timecode: video.source_timecode,
        })
    }

    pub(super) fn apply(
        self,
        sequence: &mondrian_timeline::Sequence,
        clip: &mut Clip,
    ) -> mondrian_core::Result<()> {
        auto_fit_picture(sequence, clip, self.geometry)?;
        if let Some(interpretation) = clip.media_interpretation_mut()
            && interpretation.editorial_source.is_none()
            && let Some(timecode) = self.source_timecode
        {
            interpretation.editorial_source =
                EditorialSourceIdentity::new(None, Some(timecode), None).ok();
        }
        Ok(())
    }
}

fn auto_fit_picture(
    sequence: &mondrian_timeline::Sequence,
    clip: &mut Clip,
    picture: ResolvedPictureGeometry,
) -> mondrian_core::Result<()> {
    let [media_width, media_height] = picture.display_extent();
    if !media_width.is_finite()
        || !media_height.is_finite()
        || media_width <= 0.0
        || media_height <= 0.0
    {
        return Err(insert_error("素材显示尺寸无效"));
    }
    let sequence_width = sequence.settings.resolution.width.max(1) as f32;
    let sequence_height = sequence.settings.resolution.height.max(1) as f32;
    let media_width = media_width as f32;
    let media_height = media_height as f32;
    let fit_scale = (sequence_width / media_width).min(sequence_height / media_height);
    clip.transform
        .set_anchor_point(glam::Vec2::new(media_width * 0.5, media_height * 0.5));
    clip.transform.set_scale(glam::Vec2::new(fit_scale, fit_scale));
    clip.transform
        .set_position(glam::Vec2::new(sequence_width * 0.5, sequence_height * 0.5));
    Ok(())
}

fn insert_error(reason: impl Into<String>) -> MondrianError {
    MondrianError::WorkflowStepFailed {
        step_id: "timeline_insert_asset".to_owned(),
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::AssetId;

    #[test]
    fn auto_fit_same_sized_picture_fills_canvas_with_centered_anchor() {
        let sequence = mondrian_timeline::Sequence::new("same-sized auto fit");
        let resolution = sequence.settings.resolution;
        let mut clip = Clip::new(
            AssetId::new(),
            TimelineTime::ZERO,
            TimelineTime::new(1, 1).expect("duration"),
        )
        .expect("clip");

        auto_fit_picture(
            &sequence,
            &mut clip,
            mondrian_core::ResolvedPictureGeometry::square(resolution).expect("square picture"),
        )
        .expect("auto fit");

        let anchor = clip.transform.get_anchor_point(TimelineTime::ZERO);
        let position = clip.transform.get_position(TimelineTime::ZERO);
        let scale = clip.transform.get_scale(TimelineTime::ZERO);
        let matrix = clip.transform.evaluate_matrix(TimelineTime::ZERO);
        let expected_center = glam::Vec2::new(
            resolution.width as f32 * 0.5,
            resolution.height as f32 * 0.5,
        );
        assert_eq!(anchor, expected_center);
        assert_eq!(position, expected_center);
        assert_eq!(scale, glam::Vec2::ONE);
        assert_eq!(matrix, glam::Mat3::IDENTITY);
    }

    #[test]
    fn auto_fit_uses_display_geometry_after_sar_and_orientation() {
        let sequence = mondrian_timeline::Sequence::new("oriented auto fit");
        let mut clip = Clip::new(
            AssetId::new(),
            TimelineTime::ZERO,
            TimelineTime::new(1, 1).expect("duration"),
        )
        .expect("clip");
        let picture = mondrian_core::ResolvedPictureGeometry::resolve(
            mondrian_core::Resolution { width: 720, height: 480 },
            mondrian_core::PictureStreamMetadata {
                sample_aspect_ratio: mondrian_core::SampleAspectRatio::new(40, 33),
                orientation: mondrian_core::PictureOrientation::RotateClockwise90,
                ..Default::default()
            },
            None,
            None,
        )
        .expect("picture");

        auto_fit_picture(&sequence, &mut clip, picture).expect("auto fit");

        let [display_width, display_height] = picture.display_extent();
        let anchor = clip.transform.get_anchor_point(TimelineTime::ZERO);
        assert!((f64::from(anchor.x) - display_width * 0.5).abs() < 1.0e-4);
        assert!((f64::from(anchor.y) - display_height * 0.5).abs() < 1.0e-4);
    }
}
