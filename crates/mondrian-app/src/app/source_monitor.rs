//! Transient source inspection uses the same Sequence and Playback contracts
//! as the Program Viewer. Its derived graph is never an Authoring document.
use super::product_action::{
    TimelineInOutPointKind, TimelineInsertAssetPayload, ViewerSourceCommand,
};
use super::timeline_asset_placement::{
    apply_asset_range_on_tracks, AssetPlacementRange, PreparedAssetClipSource,
};
use super::timeline_insert::{validate_asset_target_tracks, validate_insert_tracks};
use super::timeline_targeting::TimelineEditTargetSnapshot;
use super::AppState;
use mondrian_assets::{AssetKind, AssetRecord};
use mondrian_core::{
    events::AppEvent, AssetId, FramePosition, FrameRounding, MondrianError, Rational, Resolution,
    TimelineTime, TimelineTimeRange, TrackId,
};
use mondrian_editor_state::AuthoringSessionId;
use mondrian_playback::{
    MonotonicTimestamp, PlaybackEngine, PlaybackPolicy, PlaybackTimelineBinding,
};
use mondrian_timeline::sequence::{
    EditingMode, FieldOrder, PixelAspectRatio, Sequence, SequenceCollection, SequenceSettings,
};
use mondrian_timeline::{
    ClipOverlapMode, InsertAutomationPolicy, InsertTimelineStatePolicy, InsertTransitionPolicy,
};
use std::time::Instant;

#[derive(Clone)]
pub(super) struct SourceMonitor {
    owner: AuthoringSessionId,
    asset: AssetRecord,
    presenting: bool,
    invalidated: bool,
    scrub_origin: Option<(mondrian_core::AuthoringGestureId, i64)>,
    pub(super) sequences: SequenceCollection,
    // The other monitor is parked while AppState owns the one active transport.
    parked_transport: PlaybackEngine,
}

/// Direct source placement uses current Program Target and Sync-Lock controls.
#[derive(Debug)]
pub(crate) struct SourceEditProjection {
    pub(crate) target_names: Vec<String>,
    pub(crate) insert_enabled: bool,
    pub(crate) overwrite_enabled: bool,
}

struct SourceEditPlan {
    asset_id: AssetId,
    at: TimelineTime,
    range: TimelineTimeRange,
    video: Option<TrackId>,
    audio: Option<TrackId>,
    ripple_tracks: Vec<TrackId>,
}

impl SourceEditPlan {
    fn prepare(&self, asset: &AssetRecord) -> mondrian_core::Result<PreparedAssetClipSource> {
        PreparedAssetClipSource::new(
            asset,
            AssetPlacementRange::Selected(self.range),
            self.video.is_some(),
            self.audio.is_some(),
        )
    }

    fn insert_payload(&self) -> TimelineInsertAssetPayload {
        TimelineInsertAssetPayload {
            asset_id: self.asset_id,
            at: self.at,
            source_in: self.range.start,
            duration: self.range.duration,
            video_target_track_id: self.video,
            audio_target_track_id: self.audio,
            ripple_track_ids: self.ripple_tracks.clone(),
            automation_policy: InsertAutomationPolicy::FollowEditorialContent,
            transition_policy: InsertTransitionPolicy::RejectAffected,
            timeline_state_policy: InsertTimelineStatePolicy::FollowEdit,
        }
    }
}

fn source_error(reason: impl std::fmt::Display) -> MondrianError {
    MondrianError::ActionNotExecuted {
        action: "source_monitor".into(),
        reason: reason.to_string(),
    }
}

fn source_record_is_supported(asset: &AssetRecord) -> bool {
    matches!(
        asset.kind,
        AssetKind::Video | AssetKind::StillImage | AssetKind::Audio
    ) && !asset.membership.is_retired()
        && asset.media_probe().is_some()
}

impl SourceMonitor {
    fn new(
        owner: AuthoringSessionId,
        asset: &AssetRecord,
        mut settings: SequenceSettings,
        now: MonotonicTimestamp,
    ) -> mondrian_core::Result<Self> {
        if !source_record_is_supported(asset) {
            return Err(source_error("source requires an admitted file Asset"));
        }
        let probe = asset.media_probe().expect("admitted Asset");
        let video = matches!(asset.kind, AssetKind::Video | AssetKind::StillImage);
        let audio = probe.primary_audio().is_some() && asset.kind != AssetKind::StillImage;
        settings.editing_mode = EditingMode::Custom;
        settings.pixel_aspect_ratio = PixelAspectRatio::Square;
        settings.field_order = FieldOrder::Progressive;
        settings.timeline_display = Default::default();
        if video {
            let stream =
                probe.primary_video().ok_or_else(|| source_error("missing picture stream"))?;
            let geometry = mondrian_core::ResolvedPictureGeometry::resolve(
                Resolution { width: stream.width, height: stream.height },
                stream.picture,
                None,
                None,
            )
            .map_err(source_error)?;
            let [width, height] = geometry.display_extent();
            // Preserve display geometry as far as the Sequence raster limits
            // allow, including stills smaller than the minimum canvas.
            let scale = (SequenceSettings::MAX_WIDTH as f64 / width)
                .min(SequenceSettings::MAX_HEIGHT as f64 / height)
                .min(1.0);
            settings.resolution = Resolution {
                width: (width * scale).round().clamp(
                    SequenceSettings::MIN_WIDTH as f64,
                    SequenceSettings::MAX_WIDTH as f64,
                ) as u32,
                height: (height * scale).round().clamp(
                    SequenceSettings::MIN_HEIGHT as f64,
                    SequenceSettings::MAX_HEIGHT as f64,
                ) as u32,
            };
            if asset.kind == AssetKind::Video
                && Rational::SEQUENCE_FRAME_RATES.contains(&stream.frame_rate)
            {
                settings.frame_rate = stream.frame_rate;
            }
        }

        let source = PreparedAssetClipSource::new(
            asset,
            AssetPlacementRange::Whole {
                visual_duration: TimelineTime::new(
                    super::DEFAULT_VISUAL_PLACEMENT_DURATION_SECS,
                    1,
                )?,
            },
            video,
            audio,
        )?;
        let mut sequence = Sequence::with_settings(asset.name.clone(), settings)?;
        let group = source.linked_group();
        if video {
            let clip = source.video_clip(&sequence, TimelineTime::ZERO, group)?;
            sequence.video_tracks[0].add_clip(clip)?;
        }
        if audio {
            let clip = source.audio_clip(&mut sequence, TimelineTime::ZERO, group)?;
            sequence.audio_tracks[0].add_clip(clip)?;
        }
        let transport = PlaybackEngine::new(sequence.time_base(), PlaybackPolicy::default())
            .map_err(source_error)?;
        let mut source = Self {
            owner,
            asset: asset.clone(),
            presenting: false,
            invalidated: false,
            scrub_origin: None,
            sequences: SequenceCollection::new(sequence),
            parked_transport: transport,
        };
        source.seek_parked_source(0, now)?;
        Ok(source)
    }

    fn matches_record(&self, record: &AssetRecord) -> bool {
        !self.invalidated
            && source_record_is_supported(record)
            && self.asset.id == record.id
            && self.asset.kind == record.kind
            && self.asset.source_fingerprint() == record.source_fingerprint()
            && self.asset.audio_components == record.audio_components
            && self.asset.interpretation == record.interpretation
    }

    pub(super) fn sequence(&self) -> &Sequence {
        self.sequences.active().expect("source owns its root")
    }

    fn seek_parked_source(
        &mut self,
        frame: i64,
        now: MonotonicTimestamp,
    ) -> mondrian_core::Result<()> {
        let sequence = self.sequence();
        let last = sequence.last_content_frame()?;
        let binding = PlaybackTimelineBinding::new(
            Some(sequence.id),
            sequence.revision.get(),
            sequence.time_base(),
            last,
        )
        .map_err(source_error)?;
        let position = FramePosition::new(frame.clamp(0, last), sequence.time_base());
        self.parked_transport
            .seek_timeline(binding, position, now)
            .map_err(source_error)?;
        Ok(())
    }

    fn selection_bounds(&self) -> mondrian_core::Result<(TimelineTime, TimelineTime)> {
        let sequence = self.sequence();
        let start = sequence.in_point();
        // An unmarked A/V selection defaults to the common physical extent.
        // Explicit Out can choose a longer component by targeting it alone.
        let end = if let Some(end) = sequence.out_point() {
            end
        } else {
            let mut end = sequence.total_duration()?;
            for clip in sequence
                .video_tracks
                .iter()
                .chain(&sequence.audio_tracks)
                .flat_map(|track| track.clips.iter())
            {
                end = end.min(clip.end_position()?);
            }
            end.max(start)
        };
        Ok((start, end))
    }

    fn placement_targets(
        &self,
        program: &Sequence,
        scope: &TimelineEditTargetSnapshot,
    ) -> (Option<TrackId>, Option<TrackId>) {
        let first_target = |tracks: &[mondrian_timeline::Track]| {
            tracks
                .iter()
                .find(|track| scope.content_tracks.contains(&track.id))
                .map(|track| track.id)
        };
        let video = self
            .sequence()
            .video_tracks
            .iter()
            .any(|track| !track.clips.is_empty())
            .then(|| first_target(&program.video_tracks))
            .flatten();
        let audio = self
            .sequence()
            .audio_tracks
            .iter()
            .any(|track| !track.clips.is_empty())
            .then(|| first_target(&program.audio_tracks))
            .flatten();
        (video, audio)
    }

    fn edit_plan(
        &self,
        program: &Sequence,
        frame: i64,
        scope: TimelineEditTargetSnapshot,
    ) -> mondrian_core::Result<SourceEditPlan> {
        let (video, audio) = self.placement_targets(program, &scope);
        let (start, end) = self.selection_bounds()?;
        let duration = end.checked_sub(start)?;
        if duration <= TimelineTime::ZERO {
            return Err(source_error("source selection must be positive"));
        }
        let source_in = if self.asset.kind == AssetKind::StillImage {
            TimelineTime::ZERO
        } else {
            start
        };
        Ok(SourceEditPlan {
            asset_id: self.asset.id,
            at: TimelineTime::from_frame_position(FramePosition::new(frame, program.time_base()))?,
            range: TimelineTimeRange::new(source_in, duration)?,
            video,
            audio,
            ripple_tracks: scope.ripple_tracks.into_iter().collect(),
        })
    }

    fn mark(
        &mut self,
        position: FramePosition,
        point: TimelineInOutPointKind,
    ) -> mondrian_core::Result<()> {
        let sequence = self.sequences.active_mut().expect("source owns its root");
        match point {
            TimelineInOutPointKind::In => {
                sequence.mark_in(TimelineTime::from_frame_position(position)?)
            }
            TimelineInOutPointKind::Out => {
                let next = FramePosition::new(
                    position
                        .frame
                        .checked_add(1)
                        .ok_or_else(|| source_error("source frame overflow"))?,
                    position.time_base,
                );
                sequence.mark_out(
                    TimelineTime::from_frame_position(next)?.min(sequence.total_duration()?),
                );
            }
        }
        Ok(())
    }
}

impl AppState {
    fn retained_source_monitor(&self) -> Option<&SourceMonitor> {
        self.source_monitor
            .as_ref()
            .filter(|source| self.authoring_session_id() == Some(source.owner))
    }

    pub(super) fn source_monitor(&self) -> Option<&SourceMonitor> {
        self.retained_source_monitor().filter(|source| source.presenting)
    }

    pub(super) fn program_transport_engine(&self) -> &PlaybackEngine {
        self.source_monitor()
            .map_or(&self.playback_engine, |source| &source.parked_transport)
    }

    pub(crate) fn source_transport_available(&self) -> bool {
        self.source_monitor().is_none_or(|source| !source.invalidated)
    }

    pub(super) fn viewer_sequences(&self) -> &[Sequence] {
        self.source_monitor().map_or_else(
            || self.sequences(),
            |source| source.sequences.sequences.as_slice(),
        )
    }

    /// Reconcile the inactive Program transport without changing Source audio,
    /// presentation authority or its independent playhead.
    pub(super) fn reconcile_parked_program_transport(
        &mut self,
        frame: Option<i64>,
        observed_at: Instant,
    ) -> mondrian_core::Result<bool> {
        let Some(source) = self.source_monitor() else {
            return Ok(false);
        };
        let Some(program) = self.active_sequence() else {
            return Ok(false);
        };
        let end = program.last_content_frame()?;
        let before = source.parked_transport.snapshot();
        let binding = PlaybackTimelineBinding::new(
            Some(program.id),
            program.revision.get(),
            program.time_base(),
            end,
        )
        .map_err(source_error)?;
        let mut parked = source.parked_transport.clone();
        let now = self
            .playback_timestamp_for_observation(observed_at)
            .map_err(source_error)?
            .max(parked.monotonic_high_water());
        if frame.is_some()
            || parked.sequence_id() != Some(program.id)
            || before.position.time_base != program.time_base()
            || before.position.frame > end
        {
            let desired = frame.unwrap_or(before.position.frame.min(end)).max(0);
            parked
                .seek_timeline(
                    binding,
                    FramePosition::new(desired, program.time_base()),
                    now,
                )
                .map_err(source_error)?;
        } else {
            parked.revise_timeline(binding, now).map_err(source_error)?;
        }
        self.source_monitor.as_mut().expect("validated source").parked_transport = parked;
        Ok(true)
    }

    /// Select Program and publish its independently retained coordinate. Only
    /// the current monitor owns the actual device and Preview work.
    pub(super) fn return_to_program_at(
        &mut self,
        frame: i64,
        seek_source: super::TimelineSeekSource,
    ) -> mondrian_core::Result<()> {
        if frame < 0 {
            return Err(source_error("Program frame must be nonnegative"));
        }
        let Some(source) = self.source_monitor() else {
            return self.seek_viewer(frame, seek_source);
        };
        let program = self.active_sequence().ok_or_else(|| source_error("no active Program"))?;
        let binding = PlaybackTimelineBinding::new(
            Some(program.id),
            program.revision.get(),
            program.time_base(),
            program.last_content_frame()?,
        )
        .map_err(source_error)?;
        let position = FramePosition::new(frame, program.time_base());
        let mut parked = source.parked_transport.clone();
        self.prepare_viewer_transport_switch()?;
        let observed_at = Instant::now();
        let now = self
            .playback_timestamp_for_observation(observed_at)
            .map_err(source_error)?
            .max(parked.monotonic_high_water())
            .max(self.playback_engine.monotonic_high_water());
        parked.seek_timeline(binding, position, now).map_err(source_error)?;
        let source = self.source_monitor.as_mut().expect("validated source");
        source.parked_transport = std::mem::replace(&mut self.playback_engine, parked);
        source.presenting = false;
        source.scrub_origin = None;
        self.publish_viewer_transport_switch(seek_source);
        Ok(())
    }

    pub(crate) fn source_monitor_id(&self) -> Option<mondrian_core::SequenceId> {
        self.source_monitor().map(|source| source.sequence().id)
    }

    pub(crate) fn source_selection_bounds(&self) -> Option<(TimelineTime, TimelineTime)> {
        self.source_monitor()
            .filter(|source| !source.invalidated)?
            .selection_bounds()
            .ok()
    }

    pub(crate) fn source_edit_projection(&self) -> Option<SourceEditProjection> {
        let source = self.source_monitor().filter(|source| !source.invalidated)?;
        let program = self.active_sequence()?;
        let scope = self.timeline_edit_targets(program);
        let (video, audio) = source.placement_targets(program, &scope);
        let target_names = [video, audio]
            .into_iter()
            .flatten()
            .filter_map(|id| {
                program
                    .video_tracks
                    .iter()
                    .chain(&program.audio_tracks)
                    .find(|track| track.id == id)
                    .map(|track| track.name.clone())
            })
            .collect();
        let plan = source.edit_plan(program, self.current_frame(), scope).and_then(|plan| {
            validate_asset_target_tracks(program, plan.video, plan.audio)?;
            plan.prepare(&source.asset)?;
            Ok(plan)
        });
        let overwrite_enabled = plan.is_ok();
        let insert_enabled = plan
            .as_ref()
            .is_ok_and(|plan| validate_insert_tracks(program, &plan.insert_payload()).is_ok());
        Some(SourceEditProjection { target_names, insert_enabled, overwrite_enabled })
    }

    pub(crate) fn viewer_sequence(&self) -> Option<&Sequence> {
        self.source_monitor()
            .map(SourceMonitor::sequence)
            .or_else(|| self.active_sequence())
    }

    pub(crate) fn viewer_frame(&self) -> i64 {
        self.playback_engine.snapshot().position.frame
    }

    pub(super) fn invalidate_source_monitor_for_asset(&mut self, asset: AssetId) {
        let Some(source) = self.retained_source_monitor().filter(|source| source.asset.id == asset)
        else {
            return;
        };
        if source.presenting
            && let Err(error) =
                self.return_to_program_at(self.current_frame(), super::TimelineSeekSource::Settled)
        {
            self.fail_invalidated_source_switch(&error);
            self.source_monitor.as_mut().expect("retained source").invalidated = true;
            return;
        }
        self.source_monitor = None;
    }

    pub(super) fn can_open_source_monitor(&self, asset: AssetId) -> bool {
        self.active_sequence().is_some()
            && self
                .asset_library()
                .and_then(|library| library.get_asset(asset).ok().flatten())
                .is_some_and(|asset| source_record_is_supported(&asset))
    }

    pub(super) fn open_source_monitor(&mut self, asset: AssetId) -> mondrian_core::Result<()> {
        let owner = self.authoring_session_id().ok_or_else(|| source_error("no open Project"))?;
        let settings = self
            .active_sequence()
            .ok_or_else(|| source_error("no active Sequence"))?
            .settings
            .clone();
        let record = self
            .asset_library()
            .ok_or_else(|| source_error("no Asset Library"))?
            .get_asset(asset)?
            .ok_or_else(|| MondrianError::AssetNotFound { asset_id: asset.to_string() })?;
        let same_source = self
            .retained_source_monitor()
            .is_some_and(|source| source.matches_record(&record));
        if same_source && self.source_monitor().is_some() {
            let source = self.source_monitor.as_mut().expect("validated source");
            source.sequences.active_mut().expect("source owns its root").name = record.name.clone();
            source.asset = record;
            return Ok(());
        }
        let now = self.playback_timestamp_for_observation(Instant::now()).map_err(source_error)?;
        let candidate = if same_source {
            None
        } else {
            Some(SourceMonitor::new(owner, &record, settings, now)?)
        };
        self.prepare_viewer_transport_switch()?;
        let now = self
            .playback_timestamp_for_observation(Instant::now())
            .map_err(source_error)?
            .max(self.playback_engine.monotonic_high_water());
        let mut source = if let Some(candidate) = candidate {
            candidate
        } else {
            self.retained_source_monitor().expect("validated retained source").clone()
        };
        // Source creation and a remembered source both remain paused while
        // parked. Renew authority on the shared process-monotonic observation.
        let frame = source.parked_transport.snapshot().position.frame;
        let now = now.max(source.parked_transport.monotonic_high_water());
        source.seek_parked_source(frame, now)?;
        source.sequences.active_mut().expect("source owns its root").name = record.name.clone();
        source.asset = record;
        std::mem::swap(&mut source.parked_transport, &mut self.playback_engine);
        if let Some(old) = self.source_monitor.take().filter(|old| old.presenting) {
            source.parked_transport = old.parked_transport;
        }
        source.presenting = true;
        self.source_monitor = Some(source);
        self.publish_viewer_transport_switch(super::TimelineSeekSource::Settled);
        Ok(())
    }

    pub(super) fn set_source_preview_scale(&mut self, scale: f32) -> mondrian_core::Result<()> {
        if !self.source_transport_available() {
            return Err(source_error("source changed; reopen the Asset"));
        }
        // Resolution changes renew the current picture authority without
        // restarting the shared Audio Source or moving either playhead.
        self.revise_viewer_transport_binding_at(Instant::now())?;
        let source =
            self.source_monitor.as_mut().ok_or_else(|| source_error("no source monitor"))?;
        source
            .sequences
            .active_mut()
            .expect("source owns its root")
            .settings
            .preview
            .resolution_scale = scale;
        Ok(())
    }

    fn commit_source_edit(
        &mut self,
        record: &AssetRecord,
        command: ViewerSourceCommand,
    ) -> mondrian_core::Result<()> {
        let source = self.source_monitor().ok_or_else(|| source_error("no source monitor"))?;
        let program = self.active_sequence().ok_or_else(|| source_error("no active Program"))?;
        let plan = source.edit_plan(
            program,
            self.current_frame(),
            self.timeline_edit_targets(program),
        )?;
        if command == ViewerSourceCommand::Insert {
            self.insert_asset_from_ui(plan.insert_payload())?;
            return Ok(());
        }

        // Resolve and validate the same explicit Track targets before entering
        // the author transaction. All focus Clips and conflicts commit together.
        validate_asset_target_tracks(program, plan.video, plan.audio)?;
        let prepared = plan.prepare(record)?;
        let next_frame = plan
            .at
            .checked_add(plan.range.duration)?
            .to_frame_position(program.settings.frame_rate, FrameRounding::Nearest)?
            .frame;
        let (sequence_id, ids) =
            self.commit_active_sequence_edit("覆盖编辑", move |sequence| {
                let ids = apply_asset_range_on_tracks(
                    sequence,
                    &prepared,
                    plan.at,
                    plan.video,
                    plan.audio,
                    ClipOverlapMode::Overwrite,
                )?;
                Ok((sequence.id, ids))
            })?;
        for clip_id in ids {
            self.event_bus.publish(AppEvent::ClipAdded { sequence_id, clip_id });
        }
        self.reconcile_playhead_after_committed_authoring_change(next_frame, "source_overwrite");
        Ok(())
    }

    fn control_source_scrub(
        &mut self,
        gesture: mondrian_core::AuthoringGestureId,
        phase: super::product_action::ViewerSourceScrubPhase,
    ) -> mondrian_core::Result<()> {
        use super::product_action::ViewerSourceScrubPhase as Phase;
        use super::TimelineSeekSource;
        let source = self.source_monitor().ok_or_else(|| source_error("no source monitor"))?;
        let last = source.sequence().last_content_frame()?;
        let origin = self.viewer_frame();
        match phase {
            Phase::Begin { frame } => {
                self.seek_viewer(frame.clamp(0, last), TimelineSeekSource::PointerDrag)?;
                self.source_monitor.as_mut().expect("validated source").scrub_origin =
                    Some((gesture, origin));
                Ok(())
            }
            phase => {
                let (_, origin) = source
                    .scrub_origin
                    .filter(|(id, _)| *id == gesture)
                    .ok_or_else(|| source_error("source scrub interaction changed"))?;
                let (frame, seek_source) = match phase {
                    Phase::Update { frame } => (frame, TimelineSeekSource::PointerDrag),
                    Phase::Finish { frame } => (frame, TimelineSeekSource::Settled),
                    Phase::Cancel => (origin, TimelineSeekSource::Settled),
                    Phase::Begin { .. } => unreachable!("handled above"),
                };
                self.seek_viewer(frame.clamp(0, last), seek_source)?;
                if seek_source == TimelineSeekSource::Settled {
                    self.source_monitor.as_mut().expect("validated source").scrub_origin = None;
                }
                Ok(())
            }
        }
    }

    pub(super) fn control_source_monitor(
        &mut self,
        target: mondrian_core::SequenceId,
        command: ViewerSourceCommand,
    ) -> mondrian_core::Result<()> {
        let source = self
            .source_monitor()
            .filter(|source| source.sequence().id == target)
            .ok_or_else(|| source_error("source monitor changed"))?;
        if command == ViewerSourceCommand::ReturnProgram {
            return self
                .return_to_program_at(self.current_frame(), super::TimelineSeekSource::Settled);
        }
        if source.invalidated {
            return Err(source_error("source changed; reopen the Asset"));
        }
        if matches!(
            command,
            ViewerSourceCommand::Insert | ViewerSourceCommand::Overwrite
        ) {
            let record = self
                .asset_library()
                .ok_or_else(|| source_error("no Asset Library"))?
                .get_asset(source.asset.id)?
                .ok_or_else(|| source_error("source Asset unavailable"))?;
            if !source.matches_record(&record) {
                return Err(source_error("source changed; reopen the Asset"));
            }
            return self.commit_source_edit(&record, command);
        }
        if let ViewerSourceCommand::Scrub { gesture, phase } = command {
            return self.control_source_scrub(gesture, phase);
        }
        let position = self.playback_engine.snapshot().position;
        let last = source.sequence().last_content_frame()?;
        let frame = match command {
            ViewerSourceCommand::Seek { frame } => frame,
            ViewerSourceCommand::StepBack => position.frame.saturating_sub(1),
            ViewerSourceCommand::StepForward => position.frame.saturating_add(1),
            ViewerSourceCommand::JumpStart => 0,
            ViewerSourceCommand::JumpEnd => last,
            ViewerSourceCommand::TogglePlayback => {
                return if self.is_playing() {
                    self.pause()
                } else {
                    self.play()
                };
            }
            ViewerSourceCommand::MarkIn | ViewerSourceCommand::MarkOut => {
                let point = if command == ViewerSourceCommand::MarkIn {
                    TimelineInOutPointKind::In
                } else {
                    TimelineInOutPointKind::Out
                };
                return self
                    .source_monitor
                    .as_mut()
                    .expect("validated source")
                    .mark(position, point);
            }
            ViewerSourceCommand::ClearMarks => {
                self.source_monitor
                    .as_mut()
                    .expect("validated source")
                    .sequences
                    .active_mut()
                    .expect("source owns its root")
                    .clear_in_out();
                return Ok(());
            }
            ViewerSourceCommand::ReturnProgram
            | ViewerSourceCommand::Insert
            | ViewerSourceCommand::Overwrite
            | ViewerSourceCommand::Scrub { .. } => unreachable!("handled above"),
        };
        self.source_monitor.as_mut().expect("validated source").scrub_origin = None;
        self.seek_viewer(frame.clamp(0, last), super::TimelineSeekSource::Settled)
    }
}
