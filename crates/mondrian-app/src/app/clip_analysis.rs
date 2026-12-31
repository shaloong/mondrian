//! One cancellable worker slot for Clip effects measuring original media.
//! The worker owns only immutable requests and a private decoder. The host
//! verifies the result against the current media and edit before publication.

use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    thread::JoinHandle,
    time::Instant,
};

use mondrian_core::{
    ClipId, EffectId, ExecutionCancellationToken, MediaFileFingerprint, MondrianError, Rational,
    Result, SequenceId,
};
use mondrian_editor_state::AuthoringSessionId;
use mondrian_effects::tracking::baked_mesh::BakedMesh;
use mondrian_effects::{stabilization::StabilizationRecord, EffectNode, EffectType};
use mondrian_media::{PreviewDecodeSessionContext, PreviewSourceColorContract};
use mondrian_renderer::{
    clip_motion::{AnalysisMediaInput, ClipAnalysisCapture, ClipAnalysisRecord},
    point_tracking::{PointCapture, PointTrackRecord},
    stabilization::ClipStabilizationCapture,
};
use mondrian_timeline::{sequence::MediaInputColorContext, Clip, Sequence};

use super::{endurance_shutdown::join_workers_until, visual_tracking::TrackingMedia, AppState};

mod camera;
mod motion;
mod planar;
mod points;
pub(crate) mod qualifier_pick;
#[cfg(test)]
mod tests;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ClipAnalysisStatus {
    Required,
    Saved,
    Analyzing { completed: usize, total: usize },
    Canceling,
    Canceled,
    Failed(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Stabilization,
    Points,
    Planar,
    Rolling,
    Spherical,
    Camera,
    Reframe,
}

impl Kind {
    fn effect_type(self) -> EffectType {
        match self {
            Self::Stabilization => EffectType::Stabilizer,
            Self::Points => EffectType::PointTracker,
            Self::Planar => EffectType::PlanarTracker,
            Self::Rolling => EffectType::RollingShutterRepair,
            Self::Spherical => EffectType::SphericalStabilizer,
            Self::Camera => EffectType::CameraTracker,
            Self::Reframe => EffectType::AutoReframe,
        }
    }

    fn worker_name(self) -> &'static str {
        match self {
            Self::Stabilization => "mondrian-clip-stabilization",
            Self::Points => "mondrian-point-tracking",
            Self::Planar => "mondrian-planar-tracking",
            Self::Rolling => "mondrian-rolling-shutter",
            Self::Spherical => "mondrian-spherical-stabilization",
            Self::Camera => "mondrian-camera-tracker",
            Self::Reframe => "mondrian-reframe",
        }
    }

    fn edit_description(self) -> &'static str {
        match self {
            Self::Stabilization => "应用画面稳定分析",
            Self::Points => "保存点跟踪分析",
            Self::Planar => "保存平面跟踪分析",
            Self::Rolling => "保存果冻效应修复分析",
            Self::Spherical => "保存球面稳定分析",
            Self::Camera => "保存三维相机分析",
            Self::Reframe => "保存自动改幅分析",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Target {
    pub(super) clip: ClipId,
    pub(super) effect: EffectId,
    pub(super) kind: Kind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Owner {
    session: AuthoringSessionId,
    sequence: SequenceId,
    target: Target,
}

struct AnalysisJob {
    owner: Owner,
    frame_rate: Rational,
    source_color: PreviewSourceColorContract,
    cancellation: ExecutionCancellationToken,
    progress: Arc<AtomicUsize>,
    completed: usize,
    total: usize,
    worker: JoinHandle<std::result::Result<AnalysisRecord, String>>,
}

enum Capture {
    Stabilization(Box<ClipStabilizationCapture>),
    Points(Box<PointCapture>),
    Motion(Box<ClipAnalysisCapture>),
}

enum AnalysisRecord {
    Stabilization(Box<StabilizationRecord>),
    Points(Box<PointTrackRecord>),
    Motion(Box<ClipAnalysisRecord>),
}

#[derive(Default)]
pub(super) struct ClipAnalysisService {
    active: Option<AnalysisJob>,
    sample: Option<qualifier_pick::SampleJob>,
    last: Option<(Owner, ClipAnalysisStatus)>,
}

impl ClipAnalysisService {
    pub(super) fn cancel_all(&mut self) {
        if let Some(job) = &self.sample {
            job.cancellation.cancel();
        }
        if let Some(job) = &self.active {
            job.cancellation.cancel();
        }
        self.last = None;
    }

    pub(super) fn finish_shutdown(&mut self, deadline: Instant) -> std::result::Result<(), String> {
        self.cancel_all();
        if let Some(job) = self.sample.take() {
            let joined = join_workers_until(&mut vec![job.worker], deadline);
            if !joined.all_workers_returned_normally() {
                return Err(
                    "Input sampling worker panicked or exceeded the shutdown deadline".into(),
                );
            }
        }
        if let Some(job) = self.active.take() {
            let joined = join_workers_until(&mut vec![job.worker], deadline);
            if !joined.all_workers_returned_normally() {
                return Err(
                    "Clip analysis worker panicked or exceeded the shutdown deadline".into(),
                );
            }
        }
        Ok(())
    }
}

impl Drop for ClipAnalysisService {
    fn drop(&mut self) {
        self.cancel_all();
    }
}

pub(super) fn failure(reason: impl ToString) -> MondrianError {
    MondrianError::WorkflowStepFailed {
        step_id: "clip_analysis".to_owned(),
        reason: reason.to_string(),
    }
}

pub(super) struct AnalysisInput<'a> {
    pub(super) clip: &'a Clip,
    pub(super) effect: &'a EffectNode,
    pub(super) frame_rate: Rational,
    pub(super) media: TrackingMedia,
    color: MediaInputColorContext,
}

impl AnalysisInput<'_> {
    pub(super) fn media_input(&self) -> AnalysisMediaInput {
        AnalysisMediaInput {
            source: self.media.source,
            color: self.media.color,
            alpha: self.media.alpha,
            engine: self.color.engine.clone(),
            working_space: self.color.working_color_space,
            tone_map: self.color.input_tone_map,
        }
    }

    fn verify_file(&self) -> Result<()> {
        if MediaFileFingerprint::capture(&self.media.path) != self.media.source.media {
            return Err(failure("source file changed since it was admitted"));
        }
        Ok(())
    }
}

impl AppState {
    pub(crate) fn can_start_clip_analysis(&self) -> bool {
        !self.is_playing()
            && self.clip_analysis.active.is_none()
            && self.clip_analysis.sample.is_none()
    }

    fn analysis_owner(&self, target: Target) -> Option<Owner> {
        Some(Owner {
            session: self.authoring_session_id()?,
            sequence: self.active_sequence()?.id,
            target,
        })
    }

    pub(super) fn clip_analysis_status(
        &self,
        target: Target,
        has_analysis: bool,
    ) -> ClipAnalysisStatus {
        if let Some(owner) = self.analysis_owner(target) {
            if let Some(job) = self.clip_analysis.active.as_ref().filter(|job| job.owner == owner) {
                return if job.cancellation.is_canceled() {
                    ClipAnalysisStatus::Canceling
                } else {
                    ClipAnalysisStatus::Analyzing { completed: job.completed, total: job.total }
                };
            }
            if let Some((_, status)) =
                self.clip_analysis.last.as_ref().filter(|(last, _)| *last == owner)
            {
                return status.clone();
            }
        }
        if has_analysis {
            ClipAnalysisStatus::Saved
        } else {
            ClipAnalysisStatus::Required
        }
    }

    fn analysis_input<'a>(
        &self,
        sequence: &'a Sequence,
        target: Target,
        write_source: bool,
    ) -> Result<AnalysisInput<'a>> {
        let clip = sequence
            .video_tracks
            .iter()
            .filter(|track| !write_source || !track.is_locked)
            .flat_map(|track| &track.clips)
            .find(|clip| clip.id == target.clip)
            .ok_or_else(|| failure("video Clip is locked or no longer exists"))?;
        let effect = clip
            .effects
            .iter()
            .find(|effect| {
                effect.id == target.effect && effect.effect_type == target.kind.effect_type()
            })
            .ok_or_else(|| failure("analysis effect no longer belongs to the Clip"))?;
        if BakedMesh::is_baked(effect) {
            return Err(failure("A baked mesh cannot be used as an analysis source"));
        }
        let color = sequence
            .settings
            .root_program_color_context(self.project_color_environment())
            .map_err(failure)?
            .media_input(sequence.settings.color.input.auto_tone_map_media);
        let media = self.tracking_media_source(clip, &color).map_err(failure)?;
        Ok(AnalysisInput {
            clip,
            effect,
            frame_rate: sequence.settings.frame_rate,
            media,
            color,
        })
    }

    pub(super) fn start_clip_analysis(&mut self, target: Target) -> Result<()> {
        if !self.can_start_clip_analysis() {
            return Err(failure(
                "stop playback or wait for the current Clip analysis",
            ));
        }
        let owner = self.analysis_owner(target).ok_or_else(|| failure("no active Sequence"))?;
        let sequence = self.active_sequence().ok_or_else(|| failure("no active Sequence"))?;
        let input = self.analysis_input(sequence, target, true)?;
        let capture = match target.kind {
            Kind::Stabilization => Capture::Stabilization(Box::new(input.stabilization_capture()?)),
            Kind::Points => Capture::Points(Box::new(input.point_capture()?)),
            Kind::Camera | Kind::Planar | Kind::Rolling | Kind::Spherical | Kind::Reframe => {
                Capture::Motion(Box::new(input.motion_capture()?))
            }
        };
        let total = match &capture {
            Capture::Stabilization(capture) => capture.len(),
            Capture::Points(capture) => capture.frame_count(),
            Capture::Motion(capture) => capture.frame_count(),
        };
        let cancellation = ExecutionCancellationToken::new();
        let progress = Arc::new(AtomicUsize::new(0));
        let token = cancellation.clone();
        let counter = Arc::clone(&progress);
        let TrackingMedia { path, color, .. } = input.media;
        let frame_rate = input.frame_rate;
        let worker = std::thread::Builder::new()
            .name(target.kind.worker_name().to_owned())
            .spawn(move || {
                let mut decoder = PreviewDecodeSessionContext::new();
                let report = |completed, _| counter.store(completed, Ordering::Relaxed);
                match capture {
                    Capture::Stabilization(capture) => capture
                        .analyze_media(&path, &mut decoder, &token, report)
                        .map(|record| AnalysisRecord::Stabilization(Box::new(record)))
                        .map_err(|error| error.to_string()),
                    Capture::Points(capture) => capture
                        .analyze_media(&path, &mut decoder, &token, report)
                        .map(|record| AnalysisRecord::Points(Box::new(record)))
                        .map_err(|error| error.to_string()),
                    Capture::Motion(capture) => capture
                        .analyze_media(&path, &mut decoder, &token, report)
                        .map(|record| AnalysisRecord::Motion(Box::new(record)))
                        .map_err(|error| error.to_string()),
                }
            })
            .map_err(failure)?;
        self.clip_analysis.last = None;
        self.clip_analysis.active = Some(AnalysisJob {
            owner,
            frame_rate,
            source_color: color,
            cancellation,
            progress,
            completed: 0,
            total,
            worker,
        });
        Ok(())
    }

    pub(super) fn cancel_clip_analysis(&mut self, target: Target) -> Result<()> {
        let owner = self.analysis_owner(target);
        let job = self
            .clip_analysis
            .active
            .as_ref()
            .filter(|job| Some(job.owner) == owner && !job.cancellation.is_canceled())
            .ok_or_else(|| failure("this Clip effect has no active analysis"))?;
        job.cancellation.cancel();
        Ok(())
    }

    /// Cancellation wins even if the worker has finished between two UI polls.
    pub(crate) fn poll_clip_analysis(&mut self) -> bool {
        if self.clip_analysis.sample.is_some() {
            return self.poll_qualifier_pick();
        }
        let Some(job) = &mut self.clip_analysis.active else {
            return false;
        };
        if !job.worker.is_finished() {
            let completed = job.progress.load(Ordering::Relaxed).min(job.total);
            return std::mem::replace(&mut job.completed, completed) != completed;
        }
        let job = self.clip_analysis.active.take().expect("polled active analysis");
        let outcome = job
            .worker
            .join()
            .unwrap_or_else(|_| Err("Clip analysis worker terminated".into()));
        if self.authoring_session_id() != Some(job.owner.session) {
            return true;
        }
        let status = if job.cancellation.is_canceled() {
            Some(ClipAnalysisStatus::Canceled)
        } else {
            outcome
                .and_then(|record| {
                    self.publish_clip_analysis(job.owner, job.frame_rate, job.source_color, record)
                        .map_err(|error| error.to_string())
                })
                .err()
                .map(ClipAnalysisStatus::Failed)
        };
        self.clip_analysis.last = status.map(|status| (job.owner, status));
        true
    }

    fn publish_clip_analysis(
        &mut self,
        owner: Owner,
        frame_rate: Rational,
        source_color: PreviewSourceColorContract,
        record: AnalysisRecord,
    ) -> Result<()> {
        let sequence = self
            .sequences()
            .iter()
            .find(|sequence| sequence.id == owner.sequence)
            .ok_or_else(|| failure("Sequence was removed during analysis"))?;
        let input = self.analysis_input(sequence, owner.target, true)?;
        if input.frame_rate != frame_rate || input.media.color != source_color {
            return Err(failure(
                "frame rate or source color interpretation changed during analysis",
            ));
        }
        input.verify_file()?;
        match &record {
            AnalysisRecord::Stabilization(record) => input.validate_stabilization(record)?,
            AnalysisRecord::Points(record) => {
                record.validate_for(&input.point_capture()?).map_err(failure)?;
            }
            AnalysisRecord::Motion(record) => {
                record.validate_for(&input.motion_capture()?).map_err(failure)?;
            }
        }
        let target = owner.target;
        self.commit_sequence_edit(owner.sequence, target.kind.edit_description(), |sequence| {
            let effect = sequence
                .video_tracks
                .iter_mut()
                .filter(|track| !track.is_locked)
                .flat_map(|track| &mut track.clips)
                .find(|clip| clip.id == target.clip)
                .and_then(|clip| {
                    clip.effects.iter_mut().find(|effect| {
                        effect.id == target.effect
                            && effect.effect_type == target.kind.effect_type()
                    })
                })
                .ok_or_else(|| failure("analysis effect was removed during analysis"))?;
            match record {
                AnalysisRecord::Stabilization(record) => {
                    record.store_in_effect(effect).map_err(failure)
                }
                AnalysisRecord::Points(record) => record.store_in_effect(effect).map_err(failure),
                AnalysisRecord::Motion(record) => record.store_in_effect(effect).map_err(failure),
            }
        })
    }
}
