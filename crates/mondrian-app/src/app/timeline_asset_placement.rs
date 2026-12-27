//! Product Adapter for direct Asset placement on the active Timeline.
//!
//! The Widget supplies stable Asset/Track identity plus an explicitly gridded
//! coordinate. This Module resolves current Track media kind, lowers time once,
//! prepares the current Asset binding, and owns status plus execution routing.

use super::clip_source::{asset_audio_component_duration, asset_picture_duration};
use super::media_import::MediaImportPreparedCandidate;
use super::product_action::{TimelineDropAssetPayload, TimelineDropFilePayload};
use super::timeline_insert::AssetPlacementPicture;
use super::timeline_position::lower_exact_sequence_frame;
use super::AppState;
use super::{apply_sequence_track_conflicts_for_focus_group, Clip};
use crate::app::AppMessage;
use mondrian_assets::{AssetKind, AssetRecord};
use mondrian_core::types::{AssetId, AudioSourceComponentId, ClipId, ClipLinkGroupId, TrackId};
use mondrian_core::{FramePosition, MondrianError, TimelineTime, TimelineTimeRange};
use mondrian_timeline::{ClipOverlapMode, Sequence, TrackType};
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlacementTrackKind {
    Video,
    Audio,
}

#[derive(Debug)]
struct PreparedAssetPlacement {
    frame: i64,
    track_kind: PlacementTrackKind,
    source: PreparedAssetClipSource,
}

/// Source selection for new Clip occurrences. The selected interval is in
/// physical source time and does not change with the destination frame grid.
#[derive(Clone, Copy, Debug)]
pub(super) enum AssetPlacementRange {
    Whole { visual_duration: TimelineTime },
    Selected(TimelineTimeRange),
}

/// One immutable placement candidate derived from an admitted Asset. File
/// duration and picture facts are shared by insert, overwrite and staged drop.
#[derive(Debug)]
pub(super) struct PreparedAssetClipSource {
    asset_id: AssetId,
    name: String,
    kind: AssetKind,
    source_in: TimelineTime,
    video_duration: Option<TimelineTime>,
    audio_duration: Option<TimelineTime>,
    picture: Option<AssetPlacementPicture>,
}

impl PreparedAssetClipSource {
    pub(super) fn new(
        asset: &AssetRecord,
        range: AssetPlacementRange,
        video: bool,
        audio: bool,
    ) -> mondrian_core::Result<Self> {
        if !video && !audio {
            return Err(placement_error("placement requires a target component"));
        }
        let source_in = match range {
            AssetPlacementRange::Whole { .. } => TimelineTime::ZERO,
            AssetPlacementRange::Selected(range) => {
                if range.start.is_negative() || range.duration <= TimelineTime::ZERO {
                    return Err(placement_error(
                        "selected source interval must be positive and nonnegative",
                    ));
                }
                range.start
            }
        };
        let is_timeless = matches!(
            asset.kind,
            AssetKind::StillImage | AssetKind::AdjustmentLayer | AssetKind::SolidColor
        );
        if is_timeless && !source_in.is_zero() {
            return Err(placement_error(
                "still or generated content has no nonzero source in",
            ));
        }
        let duration_for = |available: Option<TimelineTime>,
                            timeless: bool|
         -> mondrian_core::Result<TimelineTime> {
            let duration = match range {
                AssetPlacementRange::Whole { visual_duration } if timeless => visual_duration,
                AssetPlacementRange::Whole { .. } => available.ok_or_else(|| {
                    placement_error("selected source component has no admitted duration")
                })?,
                AssetPlacementRange::Selected(range) => {
                    if !timeless {
                        let available = available.ok_or_else(|| {
                            placement_error("selected source component has no admitted duration")
                        })?;
                        if range.end()? > available {
                            return Err(placement_error(format!("source interval exceeds the admitted component duration of {available}")));
                        }
                    }
                    range.duration
                }
            };
            if duration <= TimelineTime::ZERO {
                return Err(placement_error("source duration must be positive"));
            }
            Ok(duration)
        };
        let video_duration = if video {
            if asset.kind == AssetKind::Audio {
                return Err(MondrianError::UnsupportedFormat {
                    format: "audio-only Asset has no picture".to_owned(),
                });
            }
            let available = if is_timeless {
                None
            } else {
                asset_picture_duration(asset)?
            };
            Some(duration_for(available, is_timeless)?)
        } else {
            None
        };
        let audio_duration = if audio {
            if is_timeless {
                return Err(MondrianError::UnsupportedFormat {
                    format: "still or generated content has no audio component".to_owned(),
                });
            }
            if asset.media_probe().is_some_and(|probe| probe.primary_audio().is_none()) {
                return Err(MondrianError::UnsupportedFormat {
                    format: "Asset has no selected audio stream".to_owned(),
                });
            }
            Some(duration_for(
                asset_audio_component_duration(asset, AudioSourceComponentId::primary())?,
                false,
            )?)
        } else {
            None
        };
        let picture = if video {
            asset_picture_geometry(asset)?
        } else {
            None
        };
        Ok(Self {
            asset_id: asset.id,
            name: asset.name.clone(),
            kind: asset.kind.clone(),
            source_in,
            video_duration,
            audio_duration,
            picture,
        })
    }

    pub(super) fn linked_group(&self) -> Option<ClipLinkGroupId> {
        (self.video_duration.is_some() && self.audio_duration.is_some()).then(ClipLinkGroupId::new)
    }

    pub(super) fn video_clip(
        &self,
        sequence: &Sequence,
        position: TimelineTime,
        group: Option<ClipLinkGroupId>,
    ) -> mondrian_core::Result<Clip> {
        let duration = self
            .video_duration
            .ok_or_else(|| placement_error("no prepared picture source"))?;
        let mut clip = super::timeline_insert::create_asset_clip(
            self.kind.clone(),
            self.asset_id,
            position,
            duration,
        )?;
        clip.set_source_origin(self.source_in)?;
        // Anchor authored time to the selected source window at initial
        // placement. Subsequent Slip/retime keeps author time independent.
        clip.clip_time_in = self.source_in;
        clip.label = Some(self.name.clone());
        clip.link_group = group;
        if let Some(picture) = self.picture {
            picture.apply(sequence, &mut clip)?;
        }
        Ok(clip)
    }

    pub(super) fn audio_clip(
        &self,
        sequence: &mut Sequence,
        position: TimelineTime,
        group: Option<ClipLinkGroupId>,
    ) -> mondrian_core::Result<Clip> {
        let duration =
            self.audio_duration.ok_or_else(|| placement_error("no prepared audio source"))?;
        let mut clip = Clip::new(self.asset_id, position, duration)?;
        clip.set_source_origin(self.source_in)?;
        clip.clip_time_in = self.source_in;
        clip.label = Some(self.name.clone());
        clip.link_group = group;
        sequence
            .attach_default_media_audio_component(&mut clip, AudioSourceComponentId::primary())?;
        // Reserve time before the chosen in-edge in the new local automation
        // and processing scopes. Extending this Clip can restore source
        // handles while all existing authored samples retain their coordinate.
        clip.audio_components[0].local_time_in = self.source_in;
        clip.audio_components[0].processing.scope_in = self.source_in;
        Ok(clip)
    }
}

impl AppState {
    /// Whether an external file can be queued for this Track without changing
    /// the Asset Library or authoring state.
    pub fn can_queue_file_on_timeline(&self, payload: &TimelineDropFilePayload) -> bool {
        !payload.path.as_os_str().is_empty()
            && self.asset_library_handle().is_some()
            && self.active_sequence().is_some_and(|sequence| {
                resolve_placement_target(sequence, payload.target_track_id, payload.position)
                    .is_ok()
            })
    }

    /// Queue isolated media probing after the pointer has committed a valid
    /// Track/body target. No library mutation happens until the probe returns.
    pub fn queue_file_on_timeline(
        &mut self,
        payload: TimelineDropFilePayload,
    ) -> mondrian_core::Result<()> {
        if !self.can_queue_file_on_timeline(&payload) {
            return Err(placement_error("文件或目标轨道不可用"));
        }
        let admission =
            self.media_import.admit_deferred_file(payload.path.clone()).map_err(|error| {
                self.set_status_hint(
                    AppMessage::new("status-drop-failed").with_message(
                        "reason",
                        super::media_import::media_import_admission_message(&error),
                    ),
                    true,
                );
                placement_error(format!("无法排队探测外部文件：{error}"))
            })?;
        self.pending_timeline_file_drops.insert(admission.batch_id, payload);
        let _ = self.refresh_internal_execution_resource_decision();
        self.set_status_hint(AppMessage::new("status-drop-probing"), false);
        Ok(())
    }

    pub(super) fn commit_staged_file_drop(
        &mut self,
        payload: TimelineDropFilePayload,
        candidate: MediaImportPreparedCandidate,
    ) -> mondrian_core::Result<AssetId> {
        let sequence = self.active_sequence().ok_or_else(|| placement_error("当前无序列"))?;
        let sequence_id = sequence.id;
        let (frame, track_kind) =
            resolve_placement_target(sequence, payload.target_track_id, payload.position)?;
        let visual_duration = self.default_visual_placement_drag_duration()?;
        let library = self.asset_library_handle().ok_or_else(|| placement_error("素材库未连接"))?;
        let probe = candidate.into_probe_candidate()?;
        let authoring = std::cell::RefCell::new(
            self.authoring.as_mut().ok_or_else(|| placement_error("当前没有打开的项目"))?,
        );
        let (asset_id, (clip_id, start_frame, commit)) = library.commit_media_probe_with_install(
            probe,
            None,
            |asset| {
                let source = prepare_whole_asset(asset, track_kind, visual_duration)?;
                let ((clip_id, start_frame), prepared) =
                    authoring.borrow_mut().prepare_sequence_edit(
                        sequence_id,
                        "导入文件并添加片段",
                        |sequence| {
                            apply_asset_placement(
                                sequence,
                                &source,
                                track_kind,
                                payload.target_track_id,
                                frame,
                                ClipOverlapMode::Overwrite,
                            )
                        },
                    )?;
                let prepared = prepared.ok_or_else(|| placement_error("轨道放置没有产生编辑"))?;
                Ok((clip_id, start_frame, prepared))
            },
            |(clip_id, start_frame, prepared)| {
                let commit = authoring.borrow_mut().install_prepared_sequence_edit(prepared);
                (clip_id, start_frame, commit)
            },
        )?;
        self.consume_authoring_commit(commit)?;
        self.event_bus
            .publish(mondrian_core::events::AppEvent::AssetImported { asset_id });
        self.event_bus
            .publish(mondrian_core::events::AppEvent::ClipAdded { sequence_id, clip_id });
        self.reconcile_playhead_after_committed_authoring_change(
            start_frame,
            "drop_external_file_to_track",
        );
        let _ = self.configure_imported_asset(asset_id);
        self.set_status_hint(AppMessage::new("status-drop-placed"), false);
        Ok(asset_id)
    }
    /// Whether one direct Asset placement is coherent with current author state.
    pub fn can_place_asset_on_timeline(&self, payload: TimelineDropAssetPayload) -> bool {
        self.prepare_timeline_asset_placement(payload).is_ok()
    }

    /// Place one Asset on the authoritative current Track at exact frame time.
    pub fn place_asset_on_timeline(
        &mut self,
        payload: TimelineDropAssetPayload,
    ) -> mondrian_core::Result<()> {
        let prepared = match self.prepare_timeline_asset_placement(payload) {
            Ok(prepared) => prepared,
            Err(error) => {
                self.set_status_hint(
                    AppMessage::new("status-placement-failed")
                        .with_text("error", error.to_string()),
                    true,
                );
                return Err(error);
            }
        };

        let result = self.commit_asset_placement(
            prepared,
            payload.target_track_id,
            ClipOverlapMode::Overwrite,
        );

        match result {
            Ok(_) => {
                self.set_status_hint(AppMessage::new("status-asset-placed"), false);
                Ok(())
            }
            Err(error) => {
                self.set_status_hint(
                    AppMessage::new("status-placement-failed")
                        .with_text("error", error.to_string()),
                    true,
                );
                Err(error)
            }
        }
    }

    fn prepare_timeline_asset_placement(
        &self,
        payload: TimelineDropAssetPayload,
    ) -> mondrian_core::Result<PreparedAssetPlacement> {
        let sequence = self.active_sequence().ok_or_else(|| placement_error("当前无序列"))?;
        let (frame, track_kind) =
            resolve_placement_target(sequence, payload.target_track_id, payload.position)?;
        let asset = self
            .asset_library_handle()
            .ok_or_else(|| placement_error("素材库未连接"))?
            .get_asset(payload.asset_id)?
            .ok_or_else(|| MondrianError::AssetNotFound {
                asset_id: payload.asset_id.to_string(),
            })?;
        let source = prepare_whole_asset(
            &asset,
            track_kind,
            self.default_visual_placement_drag_duration()?,
        )?;
        Ok(PreparedAssetPlacement { frame, track_kind, source })
    }
    /// Existing direct drag entry points use the same prepared source as a
    /// newly released Asset payload. Refresh the file-backed Asset revision
    /// rather than trusting timing from the pointer-down snapshot.
    pub(super) fn drop_prepared_dragging_asset(
        &mut self,
        target_track_id: TrackId,
        frame: i64,
        is_video: bool,
        overlap_mode: ClipOverlapMode,
    ) -> mondrian_core::Result<ClipId> {
        let dragging = self.dragging_asset.clone().ok_or(MondrianError::Cancelled)?;
        let sequence = self.active_sequence().ok_or_else(|| placement_error("当前无序列"))?;
        let (frame, track_kind) = resolve_placement_target(
            sequence,
            target_track_id,
            FramePosition::new(frame.max(0), sequence.time_base()),
        )?;
        if (track_kind == PlacementTrackKind::Video) != is_video {
            return Err(placement_error("target Track media kind changed"));
        }
        let asset = self
            .asset_library_handle()
            .ok_or_else(|| placement_error("素材库未连接"))?
            .get_asset(dragging.asset_id)?
            .ok_or_else(|| MondrianError::AssetNotFound {
                asset_id: dragging.asset_id.to_string(),
            })?;
        let mut source = prepare_whole_asset(&asset, track_kind, dragging.duration)?;
        source.name = dragging.name;
        self.commit_asset_placement(
            PreparedAssetPlacement { frame, track_kind, source },
            target_track_id,
            overlap_mode,
        )
    }

    fn commit_asset_placement(
        &mut self,
        prepared: PreparedAssetPlacement,
        track_id: TrackId,
        overlap_mode: ClipOverlapMode,
    ) -> mondrian_core::Result<ClipId> {
        let (sequence_id, (clip_id, start_frame)) =
            self.commit_active_sequence_edit("添加素材片段", |sequence| {
                Ok((
                    sequence.id,
                    apply_asset_placement(
                        sequence,
                        &prepared.source,
                        prepared.track_kind,
                        track_id,
                        prepared.frame,
                        overlap_mode,
                    )?,
                ))
            })?;
        self.event_bus
            .publish(mondrian_core::events::AppEvent::ClipAdded { sequence_id, clip_id });
        self.reconcile_playhead_after_committed_authoring_change(
            start_frame,
            "drop_asset_to_track",
        );
        self.clear_dragging_asset();
        Ok(clip_id)
    }
}

fn resolve_placement_target(
    sequence: &mondrian_timeline::Sequence,
    target_track_id: TrackId,
    position: FramePosition,
) -> mondrian_core::Result<(i64, PlacementTrackKind)> {
    let frame = lower_exact_sequence_frame(sequence, position, "timeline_place_asset")?;

    let track = sequence
        .video_tracks
        .iter()
        .chain(&sequence.audio_tracks)
        .find(|track| track.id == target_track_id)
        .ok_or_else(|| MondrianError::TrackNotFound { track_id: target_track_id.to_string() })?;
    if track.is_locked {
        return Err(MondrianError::TrackLocked { track_id: track.id.to_string() });
    }
    let kind = match track.track_type {
        TrackType::Video => PlacementTrackKind::Video,
        TrackType::Audio => PlacementTrackKind::Audio,
        TrackType::Subtitle => {
            return Err(MondrianError::UnsupportedFormat {
                format: "Asset placement on Subtitle Tracks is not supported".to_owned(),
            });
        }
    };
    Ok((frame, kind))
}

fn prepare_whole_asset(
    asset: &AssetRecord,
    track_kind: PlacementTrackKind,
    visual_duration: TimelineTime,
) -> mondrian_core::Result<PreparedAssetClipSource> {
    let video = track_kind == PlacementTrackKind::Video;
    let audio = !video
        || (asset.kind == AssetKind::Video
            && asset.media_probe().is_some_and(|probe| probe.has_audio));
    PreparedAssetClipSource::new(
        asset,
        AssetPlacementRange::Whole { visual_duration },
        video,
        audio,
    )
}

fn asset_picture_geometry(
    asset: &AssetRecord,
) -> mondrian_core::Result<Option<AssetPlacementPicture>> {
    if !matches!(asset.kind, AssetKind::Video | AssetKind::StillImage) {
        return Ok(None);
    }
    let video = asset
        .media_probe()
        .and_then(|probe| probe.primary_video())
        .ok_or_else(|| placement_error("素材没有可执行的视频流"))?;
    AssetPlacementPicture::resolve(video)
        .map(Some)
        .map_err(|error| placement_error(format!("素材图片解释不受支持：{error}")))
}

fn staged_time(frame: i64, sequence: &Sequence) -> mondrian_core::Result<TimelineTime> {
    Ok(TimelineTime::from_frame_position(FramePosition::new(
        frame,
        sequence.time_base(),
    ))?)
}

fn apply_asset_placement(
    sequence: &mut Sequence,
    source: &PreparedAssetClipSource,
    track_kind: PlacementTrackKind,
    track_id: TrackId,
    frame: i64,
    overlap_mode: ClipOverlapMode,
) -> mondrian_core::Result<(ClipId, i64)> {
    let start_frame = frame.max(0);
    let position = staged_time(start_frame, sequence)?;
    let (video_target, audio_target) = match track_kind {
        PlacementTrackKind::Video => {
            let audio_target = if source.audio_duration.is_some() {
                let index = sequence
                    .video_tracks
                    .iter()
                    .position(|track| track.id == track_id)
                    .ok_or_else(|| MondrianError::TrackNotFound {
                        track_id: track_id.to_string(),
                    })?;
                sequence.ensure_audio_track_index(index);
                Some(sequence.audio_tracks[index].id)
            } else {
                None
            };
            (Some(track_id), audio_target)
        }
        PlacementTrackKind::Audio => (None, Some(track_id)),
    };
    let ids = apply_asset_range_on_tracks(
        sequence,
        source,
        position,
        video_target,
        audio_target,
        overlap_mode,
    )?;
    Ok((ids[0], start_frame))
}

/// Install an admitted source on explicitly addressed Tracks, resolving
/// overlap and linked placement as one Sequence candidate.
pub(super) fn apply_asset_range_on_tracks(
    sequence: &mut Sequence,
    source: &PreparedAssetClipSource,
    position: TimelineTime,
    video_target: Option<TrackId>,
    audio_target: Option<TrackId>,
    overlap_mode: ClipOverlapMode,
) -> mondrian_core::Result<Vec<ClipId>> {
    if video_target.is_none() && audio_target.is_none() {
        return Err(placement_error("placement requires a target Track"));
    }
    let group = source.linked_group();
    let mut ids = Vec::with_capacity(2);
    if let Some(id) = video_target {
        let clip = source.video_clip(sequence, position, group)?;
        ids.push(clip.id);
        sequence
            .video_track_mut(id)
            .ok_or_else(|| MondrianError::TrackNotFound { track_id: id.to_string() })?
            .add_clip(clip)?;
    }
    if let Some(id) = audio_target {
        let clip = source.audio_clip(sequence, position, group)?;
        ids.push(clip.id);
        sequence
            .audio_track_mut(id)
            .ok_or_else(|| MondrianError::TrackNotFound { track_id: id.to_string() })?
            .add_clip(clip)?;
    }
    let focus_ids = ids.iter().copied().collect::<HashSet<_>>();
    apply_sequence_track_conflicts_for_focus_group(sequence, &focus_ids, overlap_mode)?;
    sequence.compact_structural_references();
    Ok(ids)
}

fn placement_error(reason: impl Into<String>) -> MondrianError {
    MondrianError::WorkflowStepFailed {
        step_id: "timeline_place_asset".to_owned(),
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prepared_png(path: &std::path::Path) -> MediaImportPreparedCandidate {
        image::RgbaImage::from_pixel(2, 2, image::Rgba([127, 31, 63, 255]))
            .save(path)
            .expect("write actual PNG");
        let path = path.canonicalize().expect("canonical PNG");
        MediaImportPreparedCandidate {
            source_fingerprint: mondrian_core::MediaFileFingerprint::capture(&path),
            info: mondrian_media::probe_media_info(&path).expect("probe PNG"),
            canonical_path: path,
            folder_id: None,
        }
    }

    #[test]
    fn external_png_drop_commits_one_asset_and_one_still_clip() {
        let root = tempfile::tempdir().expect("fixture directory");
        let library =
            mondrian_assets::AssetLibrary::open(root.path().join("library")).expect("library");
        let mut sequence = Sequence::new("drop");
        let track_id = sequence.add_video_track();
        let time_base = sequence.time_base();
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        state.test_set_asset_library(Some(std::sync::Arc::clone(&library)));
        let candidate = prepared_png(&root.path().join("still.png"));
        let old_revision = library.database_revision().expect("old revision");
        let asset_id = state
            .commit_staged_file_drop(
                TimelineDropFilePayload {
                    path: candidate.canonical_path.clone(),
                    target_track_id: track_id,
                    position: FramePosition::new(12, time_base),
                },
                candidate,
            )
            .expect("atomic placement");

        assert_eq!(library.list_assets().expect("assets").len(), 1);
        let sequence = state.active_sequence().expect("active sequence");
        let target = sequence
            .video_tracks
            .iter()
            .find(|track| track.id == track_id)
            .expect("target track");
        assert_eq!(target.clips.len(), 1);
        assert_eq!(target.clips[0].library_asset_id(), Some(asset_id));
        assert_eq!(
            target.clips[0].position,
            TimelineTime::from_frame_position(FramePosition::new(12, time_base)).expect("time")
        );
        assert!(state.can_undo_action());
        assert!(library
            .snapshot_database(old_revision, &root.path().join("old-save.db"))
            .is_err());
    }

    #[test]
    fn native_media_timecode_survives_file_drop_and_reaches_the_render_plan() {
        use mondrian_core::{Rational, TitleTimecode, TitleTimecodeSource, VisualSourceReference};
        use mondrian_renderer::{
            evaluate_prepared_visual_program, PreparedVisualProgram, TimelineEvaluationRequest,
            TimelineRenderPlanElement,
        };

        let root = tempfile::tempdir().expect("timecode fixture directory");
        let path = root.path().join("camera.mov");
        let output = mondrian_media::ffmpeg_command()
            .expect("admit timecode fixture command")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=gray:s=64x64:r=30000/1001",
                "-frames:v",
                "5",
                "-c:v",
                "mpeg4",
                "-timecode",
                "01:00:59;29",
            ])
            .arg(&path)
            .output()
            .expect("create drop-frame MOV");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let path = path.canonicalize().expect("canonical fixture");
        let candidate = MediaImportPreparedCandidate {
            source_fingerprint: mondrian_core::MediaFileFingerprint::capture(&path),
            info: mondrian_media::probe_media_info(&path).expect("probe camera file"),
            canonical_path: path.clone(),
            folder_id: None,
        };

        let library =
            mondrian_assets::AssetLibrary::open(root.path().join("library")).expect("library");
        let mut sequence = Sequence::new("Camera timecode");
        sequence.settings.frame_rate = Rational::FPS_2997;
        let track_id = sequence.video_tracks[0].id;
        let grid = sequence.time_base();
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        state.test_set_asset_library(Some(std::sync::Arc::clone(&library)));
        let asset_id = state
            .commit_staged_file_drop(
                TimelineDropFilePayload {
                    path,
                    target_track_id: track_id,
                    position: FramePosition::new(0, grid),
                },
                candidate,
            )
            .expect("commit Asset and Clip");
        let asset = library.get_asset(asset_id).unwrap().expect("persisted Asset");
        let clock = asset.media_probe().unwrap().primary_video().unwrap().source_timecode;
        let mut sequence = state.active_sequence().unwrap().clone();
        let clip = &sequence.video_tracks[0].clips[0];
        assert!(clock.is_some());
        assert_eq!(
            clip.media_interpretation()
                .unwrap()
                .editorial_source
                .as_ref()
                .unwrap()
                .source_timecode(),
            clock,
        );
        let title = Clip::new_timecode_title(
            TitleTimecode {
                source: TitleTimecodeSource::Media {
                    reference: VisualSourceReference::Clip {
                        clip_id: clip.id,
                        retime: Default::default(),
                    },
                },
                ..TitleTimecode::default()
            },
            mondrian_core::default_basic_title_font_family(),
            TimelineTime::ZERO,
            clip.duration,
        )
        .unwrap();
        sequence.video_tracks[1].add_clip(title).unwrap();
        let prepared = PreparedVisualProgram::prepare(&sequence).unwrap();
        for (frame, expected) in [(0, "01:00:59;29"), (1, "01:01:00;02")] {
            let plan = evaluate_prepared_visual_program(
                &prepared,
                TimelineEvaluationRequest::export(FramePosition::new(frame, grid)),
            )
            .unwrap();
            let Some(TimelineRenderPlanElement::BasicTitle(title)) = plan.elements.last() else {
                panic!("expected the media timecode title");
            };
            assert_eq!(title.title.text, expected);
        }
    }

    #[test]
    fn incompatible_external_drop_rolls_back_library_and_authoring() {
        let root = tempfile::tempdir().expect("fixture directory");
        let library =
            mondrian_assets::AssetLibrary::open(root.path().join("library")).expect("library");
        let mut sequence = Sequence::new("drop");
        let track_id = sequence.add_audio_track();
        let time_base = sequence.time_base();
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        state.test_set_asset_library(Some(std::sync::Arc::clone(&library)));
        let candidate = prepared_png(&root.path().join("still.png"));
        let generation = state.project_author_generation();
        let result = state.commit_staged_file_drop(
            TimelineDropFilePayload {
                path: candidate.canonical_path.clone(),
                target_track_id: track_id,
                position: FramePosition::new(12, time_base),
            },
            candidate,
        );
        assert!(result.is_err());
        assert!(library.list_assets().expect("assets after rejection").is_empty());
        assert!(state
            .active_sequence()
            .expect("sequence")
            .audio_tracks
            .iter()
            .find(|track| track.id == track_id)
            .expect("target track")
            .clips
            .is_empty());
        assert_eq!(state.project_author_generation(), generation);
    }

    #[test]
    fn locked_track_rejects_prepared_file_without_importing_it() {
        let root = tempfile::tempdir().expect("fixture directory");
        let library =
            mondrian_assets::AssetLibrary::open(root.path().join("library")).expect("library");
        let mut sequence = Sequence::new("drop");
        let track_id = sequence.add_video_track();
        sequence.video_track_mut(track_id).expect("target").is_locked = true;
        let time_base = sequence.time_base();
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        state.test_set_asset_library(Some(std::sync::Arc::clone(&library)));
        let candidate = prepared_png(&root.path().join("still.png"));

        assert!(state
            .commit_staged_file_drop(
                TimelineDropFilePayload {
                    path: candidate.canonical_path.clone(),
                    target_track_id: track_id,
                    position: FramePosition::new(12, time_base),
                },
                candidate
            )
            .is_err());
        assert!(library.list_assets().expect("assets").is_empty());
        assert!(state
            .active_sequence()
            .expect("sequence")
            .video_tracks
            .iter()
            .find(|track| track.id == track_id)
            .expect("target")
            .clips
            .is_empty());
    }

    #[test]
    fn changed_source_after_probe_rejects_drop_without_importing_it() {
        let root = tempfile::tempdir().expect("fixture directory");
        let library =
            mondrian_assets::AssetLibrary::open(root.path().join("library")).expect("library");
        let mut sequence = Sequence::new("drop");
        let track_id = sequence.add_video_track();
        let time_base = sequence.time_base();
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        state.test_set_asset_library(Some(std::sync::Arc::clone(&library)));
        let candidate = prepared_png(&root.path().join("still.png"));
        std::fs::write(&candidate.canonical_path, b"changed after probe").expect("change source");

        assert!(state
            .commit_staged_file_drop(
                TimelineDropFilePayload {
                    path: candidate.canonical_path.clone(),
                    target_track_id: track_id,
                    position: FramePosition::new(12, time_base),
                },
                candidate
            )
            .is_err());
        assert!(library.list_assets().expect("assets").is_empty());
        assert!(state
            .active_sequence()
            .expect("sequence")
            .video_tracks
            .iter()
            .find(|track| track.id == track_id)
            .expect("target")
            .clips
            .is_empty());
    }

    #[test]
    fn zero_duration_png_remains_placeable_without_inventing_video_duration() {
        let root = tempfile::tempdir().expect("fixture directory");
        let path = root.path().join("still.png");
        image::RgbaImage::from_pixel(2, 2, image::Rgba([127, 31, 63, 0]))
            .save(&path)
            .expect("write actual PNG");
        let path = path.canonicalize().expect("canonical fixture");
        let mut probe = mondrian_media::probe_media_info(&path).expect("probe actual PNG");
        assert_eq!(
            probe.primary_video().and_then(|video| video.total_frames),
            Some(1)
        );
        // Demuxers may report a nominal one-frame duration for a still. This
        // placement regression specifically exercises an admitted zero-duration
        // snapshot, independent of that FFmpeg-version-dependent estimate.
        probe.duration = std::time::Duration::ZERO;
        probe.video_streams[0].duration = None;
        probe.video_streams[0].exact_duration = None;
        let fingerprint = mondrian_media::MediaFileFingerprint::capture(&path);
        let candidate = mondrian_assets::AssetMediaProbeCandidate::new(path, fingerprint, probe)
            .expect("admitted picture probe");
        let library = mondrian_assets::AssetLibrary::open(root.path().join("library"))
            .expect("fixture library");
        let id = library.commit_media_probe(candidate, None).expect("commit actual probe");
        let mut asset = library.get_asset(id).expect("read asset").expect("committed asset");
        assert_eq!(asset.kind, AssetKind::StillImage);
        assert!(prepare_whole_asset(&asset, PlacementTrackKind::Video, TimelineTime::ONE).is_ok());
        assert!(prepare_whole_asset(&asset, PlacementTrackKind::Audio, TimelineTime::ONE).is_err());
        asset.kind = AssetKind::Video;
        assert!(prepare_whole_asset(&asset, PlacementTrackKind::Video, TimelineTime::ONE).is_err());
    }
}
