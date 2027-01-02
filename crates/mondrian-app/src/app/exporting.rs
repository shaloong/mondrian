//! Timeline export orchestration shared by all UI frontends.

mod ancillary;
pub use ancillary::ImportedAncillaryProgram;
mod regulatory_pse;
pub use regulatory_pse::ImportedRegulatoryPseConfiguration;

use super::*;
use crate::app::AppMessage;
use mondrian_core::{JobId, MondrianError, Result};
use mondrian_export::delivery::resolve_export_delivery;
use mondrian_export::prepare_timeline_export_dependencies_in_color_environment;
use mondrian_export::preset::{
    BuiltinExportPreset, Container, ExportAudioProgramSelection, ExportConfig,
    ExportMediaDependency, ExportOutputPolicy, ExportPreset, ImageSequenceFormat,
    TimelineExportRange, TimelineExportSnapshot,
};
use mondrian_export::queue::{
    ExportAdmissionError, ExportCancelOutcome, ExportJobSnapshot, ExportQueueDiagnostics,
    JobStatus, RenderJob,
};
use serde::{Deserialize, Serialize};

/// Request to enqueue a timeline export job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimelineExportRequest {
    /// Preset used for codec/container defaults.
    pub preset: ExportPreset,
    /// Optional sequence id; falls back to the active sequence when absent.
    pub sequence_id: Option<SequenceId>,
    /// Timeline range to render.
    pub range: TimelineExportRange,
    /// Output media-file path or image-sequence directory path.
    pub output_path: PathBuf,
    /// Final namespace policy frozen at admission.
    pub output_policy: ExportOutputPolicy,
    /// Optional broadcaster-specific QC profile frozen with the request.
    #[serde(default)]
    pub broadcast_qc: Option<mondrian_broadcast::BroadcastQcProfile>,
    /// Explicit fixed-version external PSE analyzer and externally approved profile.
    #[serde(default)]
    pub regulatory_pse: Option<mondrian_export::RegulatoryPseProviderConfig>,
    /// Optional canonical ANC program frozen with the exact export selection.
    #[serde(default)]
    pub frozen_ancillary: Option<mondrian_broadcast::FrozenAncillaryProgram>,
}

/// UI-stable draft state for timeline export panels.
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineExportDraft {
    /// Stable built-in preset used as the reset point for the editable draft.
    pub selected_builtin_preset: BuiltinExportPreset,
    /// Fully materialized, user-editable delivery contract.
    ///
    /// This remains app-session draft state. An admitted job receives an
    /// immutable clone and never reads this value again.
    pub preset: ExportPreset,
    /// Selected sequence; `None` means use the active/default sequence.
    pub selected_sequence_id: Option<SequenceId>,
    /// Timeline range to render.
    pub range: TimelineExportRange,
    /// User-entered output file path.
    pub output_path: String,
    /// One-shot authority bound to the requesting Project session and destination.
    replacement_authorization: Option<ExportReplacementAuthorization>,
    // Actual admission conflict, never permission to replace a file.
    existing_output_session: Option<AuthoringSessionId>,
    /// Validated immutable ANC selected explicitly for this export draft.
    pub ancillary: Option<ImportedAncillaryProgram>,
    /// Explicit external PSE installation and matching regulatory QC profile.
    pub regulatory_pse: Option<ImportedRegulatoryPseConfiguration>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExportReplacementAuthorization {
    session_id: AuthoringSessionId,
    output_path: String,
}

impl Default for TimelineExportDraft {
    fn default() -> Self {
        let selected_builtin_preset = BuiltinExportPreset::default();
        Self {
            selected_builtin_preset,
            preset: selected_builtin_preset.preset(),
            selected_sequence_id: None,
            range: TimelineExportRange::SequenceInOut,
            output_path: String::new(),
            replacement_authorization: None,
            existing_output_session: None,
            ancillary: None,
            regulatory_pse: None,
        }
    }
}

impl TimelineExportDraft {
    /// Replacement is available only for an explicitly entered direct-file route.
    pub fn can_replace_output(&self) -> bool {
        !self.output_path.trim().is_empty() && self.preset.supports_replace_existing()
    }
}

/// One built-in delivery configuration. Labels belong to each frontend.
#[derive(Debug, Clone)]
pub struct ExportPresetOption {
    /// Stable product identity; UI order is presentation only.
    pub id: BuiltinExportPreset,
    pub preset: ExportPreset,
}

/// Built-in export presets shared by app UI panels.
pub fn builtin_export_presets() -> Vec<ExportPresetOption> {
    BuiltinExportPreset::ALL
        .into_iter()
        .map(|builtin| ExportPresetOption { id: builtin, preset: builtin.preset() })
        .collect()
}

/// File or directory suffix implied by an export artifact.
pub fn export_preset_extension(preset: &ExportPreset) -> &'static str {
    if let Some(delivery) = preset.professional_delivery() {
        return match delivery.profile {
            mondrian_export::ProfessionalDeliveryProfile::ImfAppProResRdd45_1080p25 => "imf",
            mondrian_export::ProfessionalDeliveryProfile::As11X9NabaHd720p5994 => "mxf",
            mondrian_export::ProfessionalDeliveryProfile::SmpteDcp2kFlat24 => "dcp",
        };
    }
    if preset.audio_stem_format().is_some() {
        return "wavstems";
    }
    if let Some(format) = preset.image_sequence_format() {
        return match format {
            ImageSequenceFormat::Png8 | ImageSequenceFormat::Png16 => "pngseq",
            ImageSequenceFormat::OpenExrHalf | ImageSequenceFormat::OpenExrFloat => "exrseq",
            ImageSequenceFormat::Dpx16 => "dpxseq",
            ImageSequenceFormat::Tiff16 | ImageSequenceFormat::TiffFloat => "tiffseq",
        };
    }
    match preset.media_file().map(|media| media.container) {
        Some(Container::Mp4) => "mp4",
        Some(Container::Mov) => "mov",
        Some(Container::Mkv) => "mkv",
        Some(Container::Gif) => "gif",
        Some(Container::Mxf) => "mxf",
        Some(Container::Webm) => "webm",
        None => "export",
    }
}

impl AppState {
    /// Reset the editable export draft to one stable built-in preset.
    ///
    /// Returns whether the preset identity, materialized settings, or a
    /// container-following output extension changed.
    pub fn set_export_draft_builtin_preset(&mut self, preset: BuiltinExportPreset) -> bool {
        let next = preset.preset();
        let changed =
            self.export_draft.selected_builtin_preset != preset || self.export_draft.preset != next;
        let extension_changed = self.rewrite_export_draft_extension_for(&next);
        self.export_draft.selected_builtin_preset = preset;
        self.export_draft.preset = next;
        if extension_changed || !self.export_draft.can_replace_output() {
            self.export_draft.existing_output_session = None;
            self.export_draft.replacement_authorization = None;
        }
        changed || extension_changed
    }

    /// Replace the draft's materialized delivery settings.
    ///
    /// Syntactic editing stays permissive so a user can move between legal
    /// configurations without hidden auto-correction. The panel and queue both
    /// call `resolve_export_delivery` and fail closed until the complete
    /// combination is valid. Returns whether settings or a
    /// container-following output extension changed.
    pub fn set_export_draft_preset(&mut self, preset: ExportPreset) -> bool {
        let changed = self.export_draft.preset != preset;
        let extension_changed = self.rewrite_export_draft_extension_for(&preset);
        self.export_draft.preset = preset;
        if extension_changed || !self.export_draft.can_replace_output() {
            self.export_draft.existing_output_session = None;
            self.export_draft.replacement_authorization = None;
        }
        changed || extension_changed
    }

    fn rewrite_export_draft_extension_for(&mut self, next: &ExportPreset) -> bool {
        let previous_extension = export_preset_extension(&self.export_draft.preset);
        let next_extension = export_preset_extension(next);
        if previous_extension == next_extension || self.export_draft.output_path.trim().is_empty() {
            return false;
        }
        let mut path = PathBuf::from(&self.export_draft.output_path);
        let follows_previous_container = path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case(previous_extension));
        if follows_previous_container {
            path.set_extension(next_extension);
            self.export_draft.output_path = path.to_string_lossy().into_owned();
            true
        } else {
            false
        }
    }

    /// Update the export draft Sequence, returning whether it changed.
    pub fn set_export_draft_sequence_id(&mut self, sequence_id: Option<SequenceId>) -> bool {
        if self.export_draft.selected_sequence_id == sequence_id {
            return false;
        }
        self.export_draft.selected_sequence_id = sequence_id;
        true
    }

    /// Update the export draft Timeline range, returning whether it changed.
    pub fn set_export_draft_range(&mut self, range: TimelineExportRange) -> bool {
        if self.export_draft.range == range {
            return false;
        }
        self.export_draft.range = range;
        true
    }

    /// Update the export draft output path, returning whether it changed.
    pub fn set_export_draft_output_path(&mut self, output_path: impl Into<String>) -> bool {
        let output_path = output_path.into();
        if self.export_draft.output_path == output_path {
            return false;
        }
        self.export_draft.output_path = output_path;
        self.export_draft.replacement_authorization = None;
        self.export_draft.existing_output_session = None;
        if self
            .status_hint()
            .is_some_and(|(message, error)| *error && message.id == "status-export-blocked")
        {
            self.clear_status_hint();
        }
        true
    }

    /// Whether the current author session and output draft admit replacement.
    pub fn can_replace_export_output(&self) -> bool {
        self.authoring_session_id().is_some() && self.export_draft.can_replace_output()
    }

    // Only reveal replacement after the queue rejects this exact draft. Never
    // stat a possibly remote destination while projecting UI or playing back.
    pub(crate) fn export_draft_hit_existing_output(&self) -> bool {
        self.can_replace_export_output()
            && self.export_draft.existing_output_session == self.authoring_session_id()
    }

    /// An old project/session or destination cannot authorize a new submission.
    pub fn export_draft_output_policy(&self) -> ExportOutputPolicy {
        let valid = self.export_draft.replacement_authorization.as_ref().is_some_and(|approval| {
            Some(approval.session_id) == self.authoring_session_id()
                && approval.output_path == self.export_draft.output_path
                && self.export_draft.can_replace_output()
        });
        if valid {
            ExportOutputPolicy::OverwriteExisting
        } else {
            ExportOutputPolicy::CreateNew
        }
    }

    /// Explicit approval of replacement for one submission in the current Project.
    pub fn set_export_draft_output_policy(&mut self, policy: ExportOutputPolicy) -> bool {
        if self.export_draft_output_policy() == policy {
            return false;
        }
        if policy == ExportOutputPolicy::CreateNew {
            self.export_draft.replacement_authorization = None;
            return true;
        }
        let Some(session_id) = self.authoring_session_id() else {
            return false;
        };
        if !self.export_draft.can_replace_output() {
            return false;
        }
        self.export_draft.replacement_authorization = Some(ExportReplacementAuthorization {
            session_id,
            output_path: self.export_draft.output_path.clone(),
        });
        true
    }

    /// Build and enqueue a render job from a timeline export request.
    pub fn enqueue_timeline_export(&mut self, request: TimelineExportRequest) -> Result<JobId> {
        let draft_destination =
            request.output_path == std::path::Path::new(self.export_draft.output_path.trim());
        let failure = if draft_destination {
            "status-export-blocked"
        } else {
            "status-export-failed"
        };
        if draft_destination {
            self.export_draft.existing_output_session = None;
        }
        let config = match self.build_timeline_export_config(request) {
            Ok(config) => config,
            Err(reason) => {
                self.set_status_hint(
                    AppMessage::new(failure).with_text("reason", reason.clone()),
                    true,
                );
                return Err(export_error("enqueue_timeline_export", reason));
            }
        };
        let output_path = config.output_path.display().to_string();
        // The worker can freeze the attempt's grant as soon as enqueue wakes it.
        // Apply the current projection before publication, then account for the
        // new queued demand after enqueue.
        let _ = self.refresh_internal_execution_resource_decision();
        let job_id = self.render_queue.enqueue(RenderJob::new(config)).map_err(|error| {
            if draft_destination
                && matches!(error, ExportAdmissionError::OutputAlreadyExists { .. })
            {
                self.export_draft.existing_output_session = self.authoring_session_id();
            }
            let reason = error.to_string();
            self.set_status_hint(
                AppMessage::new(failure).with_message("reason", export_admission_reason(&error)),
                true,
            );
            export_error("enqueue_timeline_export", reason)
        })?;
        let _ = self.refresh_internal_execution_resource_decision();
        self.set_status_hint(AppMessage::new("status-export-queued"), false);
        tracing::info!(%job_id, "导出任务已加入队列: {output_path}");
        Ok(job_id)
    }

    fn export_authoring_block(&self) -> Option<&'static str> {
        // Preview can consume draft controls while their originating native
        // interaction still owns the decision to commit or cancel.
        if self.native_viewer_parameter_gesture().is_some() {
            return Some("请先结束或取消 OpenFX 监视器参数编辑，再导出");
        }
        if self
            .authoring
            .as_ref()
            .is_some_and(|session| session.has_pending_native_authoring())
        {
            return Some("请等待原生音频插件确认当前参数与状态，再导出");
        }
        None
    }

    pub(crate) fn build_timeline_export_config(
        &self,
        request: TimelineExportRequest,
    ) -> std::result::Result<ExportConfig, String> {
        if let Some(reason) = self.export_authoring_block() {
            return Err(reason.to_owned());
        }
        if request.output_path.as_os_str().is_empty() {
            return Err("请指定输出路径".to_owned());
        }
        let sequences = self.export_sequences_snapshot();
        let sequence = match request.sequence_id {
            Some(sequence_id) => {
                sequences.iter().find(|sequence| sequence.id == sequence_id).cloned()
            }
            None => self.active_sequence().cloned(),
        }
        .ok_or_else(|| "当前无序列".to_owned())?;
        resolve_export_delivery(
            &request.preset,
            &sequence.settings,
            self.project_color_environment(),
        )
        .map_err(|error| error.to_string())?;
        let audio_selection = request.preset.audio_program_selection();
        let timeline = capture_timeline_export_snapshot_with_audio_selection(
            self,
            sequence,
            sequences,
            request.range,
            audio_selection,
        )?;
        Ok(ExportConfig {
            preset: request.preset,
            timeline: Box::new(timeline),
            output_path: request.output_path,
            output_policy: request.output_policy,
            smart_render: mondrian_export::ExportSmartRenderPolicy::Automatic,
            broadcast_qc: request.broadcast_qc,
            regulatory_pse: request.regulatory_pse,
            frozen_ancillary: request.frozen_ancillary,
            approved_bmx: None,
        })
    }

    /// Retry the original frozen export input through ordinary queue admission.
    pub fn retry_export_job(
        &mut self,
        job_id: JobId,
        output_path: Option<PathBuf>,
    ) -> Result<JobId> {
        let _ = self.refresh_internal_execution_resource_decision();
        let result = self.render_queue.retry(job_id, output_path).map_err(|error| {
            let reason = error.to_string();
            self.set_status_hint(
                AppMessage::new("status-export-failed")
                    .with_message("reason", export_admission_reason(&error)),
                true,
            );
            export_error("retry_export_job", reason)
        });
        let _ = self.refresh_internal_execution_resource_decision();
        if result.is_ok() {
            self.set_status_hint(AppMessage::new("status-export-queued"), false);
        }
        result
    }

    /// Lightweight export snapshots for UI and Headless observers.
    pub fn export_jobs_snapshot(&self) -> Vec<ExportJobSnapshot> {
        self.render_queue.list_jobs()
    }

    /// Sample status-bar progress independently of retained export history.
    pub(crate) fn unfinished_export_progress(
        &self,
    ) -> Option<mondrian_export::queue::UnfinishedExportProgress> {
        self.render_queue.unfinished_progress()
    }

    /// Request cancellation without exposing queue internals to UI actions.
    pub fn cancel_export_job(&self, job_id: JobId) -> ExportCancelOutcome {
        let outcome = self.render_queue.cancel(job_id);
        let _ = self.refresh_internal_execution_resource_decision();
        outcome
    }

    /// Remove retained terminal export evidence after explicit user cleanup.
    ///
    /// Returns the exact number of terminal snapshots removed.
    pub fn clear_terminal_export_history(&self) -> usize {
        self.render_queue.clear_terminal_history()
    }

    /// Snapshot bounded offline export execution evidence.
    pub fn export_queue_diagnostics(&self) -> ExportQueueDiagnostics {
        self.render_queue.diagnostics()
    }

    /// Capture the phase-owned Export queue in its linearized endurance form.
    #[cfg(any(test, feature = "validation"))]
    pub(crate) fn export_endurance_snapshot(
        &self,
        observed_at_us: u64,
    ) -> mondrian_export::ExportEnduranceSnapshot {
        self.render_queue.endurance_snapshot(observed_at_us)
    }

    /// Observe retained job-snapshot changes without consuming shared evidence.
    ///
    /// Queue policy and execution-yield diagnostics are intentionally excluded:
    /// they must not dirty the editor model or schedule unrelated Preview work.
    pub fn poll_export_queue(&mut self) -> bool {
        let revision = self.render_queue.jobs_revision();
        if revision == self.export_jobs_observed_revision {
            return false;
        }
        self.export_jobs_observed_revision = revision;
        let jobs = self.export_jobs_snapshot();
        self.observe_export_terminal_jobs(&jobs);
        let _ = self.refresh_internal_execution_resource_decision();
        true
    }

    fn observe_export_terminal_jobs(&mut self, jobs: &[ExportJobSnapshot]) {
        let current_ids = jobs.iter().map(|job| (job.id, job.generation)).collect::<HashSet<_>>();
        self.export_terminal_notifications_seen.retain(|id| current_ids.contains(id));
        for job in jobs {
            if !job.status.is_terminal()
                || !self.export_terminal_notifications_seen.insert((job.id, job.generation))
            {
                continue;
            }
            let key = format!("export:{}:{}", job.id, job.generation);
            match &job.status {
                JobStatus::Completed => {
                    let path = job
                        .output_path
                        .file_name()
                        .unwrap_or(job.output_path.as_os_str())
                        .to_string_lossy()
                        .into_owned();
                    self.set_status_hint(
                        AppMessage::new("status-export-complete").with_text("path", path.clone()),
                        false,
                    );
                    self.notifications.publish(
                        key,
                        super::notifications::AppNotificationSeverity::Success,
                        super::AppMessage::new("notification-export-complete")
                            .with_text("path", path),
                    );
                }
                JobStatus::Failed(failure) => {
                    self.set_status_hint(
                        AppMessage::new("status-export-failed")
                            .with_text("reason", failure.to_string()),
                        true,
                    );
                    self.notifications.publish(
                        key,
                        super::notifications::AppNotificationSeverity::Error,
                        super::AppMessage::new("notification-export-failed")
                            .with_text("reason", failure.detail.clone()),
                    );
                }
                JobStatus::Cancelled => {
                    self.set_status_hint(AppMessage::new("status-export-canceled"), false)
                }
                JobStatus::Pending | JobStatus::Running { .. } | JobStatus::Cancelling { .. } => {}
            }
        }
    }
}

#[cfg(any(test, feature = "validation"))]
pub(crate) fn capture_timeline_export_snapshot(
    state: &AppState,
    sequence: mondrian_timeline::sequence::Sequence,
    sequences: Vec<mondrian_timeline::sequence::Sequence>,
    range: TimelineExportRange,
    include_audio: bool,
) -> std::result::Result<TimelineExportSnapshot, String> {
    capture_timeline_export_snapshot_with_audio_selection(
        state,
        sequence,
        sequences,
        range,
        if include_audio {
            ExportAudioProgramSelection::Primary
        } else {
            ExportAudioProgramSelection::Disabled
        },
    )
}

pub(crate) fn capture_timeline_export_snapshot_with_audio_selection(
    state: &AppState,
    sequence: mondrian_timeline::sequence::Sequence,
    sequences: Vec<mondrian_timeline::sequence::Sequence>,
    range: TimelineExportRange,
    audio_selection: ExportAudioProgramSelection,
) -> std::result::Result<TimelineExportSnapshot, String> {
    let dependencies = prepare_timeline_export_dependencies_in_color_environment(
        &sequence,
        &sequences,
        state.project_color_environment(),
        range,
        audio_selection,
    )
    .map_err(|error| error.to_string())?;

    let sources = resolve_offline_picture_sources(
        state.asset_library(),
        dependencies.media_components(),
        dependencies.execution_snapshot().visual().sound_timecode_components(),
    )?;
    let nested_sequences = sequences
        .into_iter()
        .filter(|candidate| {
            candidate.id != sequence.id && dependencies.sequence_ids().contains(&candidate.id)
        })
        .collect();

    let mut snapshot = TimelineExportSnapshot::captured(
        state.project_color_environment().clone(),
        sequence,
        nested_sequences,
        sources.media,
        range,
        dependencies.execution_snapshot().clone(),
    );
    snapshot.sound_timecodes = sources.sound_timecodes;
    Ok(snapshot)
}

/// Freeze only the original picture records and recording-clock metadata
/// demanded by the caller's immutable visual programs.
pub(super) fn resolve_offline_picture_sources(
    library: Option<&AssetLibrary>,
    media_demands: &std::collections::BTreeMap<
        AssetId,
        std::collections::BTreeSet<AudioSourceComponentId>,
    >,
    requested: &std::collections::BTreeSet<(AssetId, AudioSourceComponentId)>,
) -> std::result::Result<mondrian_export::queue::OfflinePictureSources, String> {
    let mut sources = mondrian_export::queue::OfflinePictureSources {
        media: resolve_export_media_dependencies(library, media_demands)?,
        sound_timecodes: HashMap::new(),
    };
    if !requested.is_empty()
        && let Some(library) = library
    {
        let mut assets = HashMap::new();
        for &(asset_id, component_id) in requested {
            let record = match assets.entry(asset_id) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let record = library.get_asset(asset_id).map_err(|error| error.to_string())?;
                    entry.insert(record.filter(|record| {
                        record.file_path().is_some_and(|path| {
                            Some(mondrian_media::MediaFileFingerprint::capture(path))
                                == record.source_fingerprint()
                        })
                    }))
                }
            };
            if let Some(timecode) = record
                .as_ref()
                .and_then(|record| record.admitted_audio_source_timecode(component_id))
            {
                sources
                    .sound_timecodes
                    .entry(asset_id)
                    .or_default()
                    .insert(component_id, timecode);
            }
        }
    }
    Ok(sources)
}

fn resolve_export_media_dependencies(
    library: Option<&AssetLibrary>,
    media_demands: &std::collections::BTreeMap<
        AssetId,
        std::collections::BTreeSet<AudioSourceComponentId>,
    >,
) -> std::result::Result<HashMap<AssetId, ExportMediaDependency>, String> {
    if media_demands.is_empty() {
        return Ok(HashMap::new());
    }
    let library = library.ok_or_else(|| "素材库未连接".to_string())?;

    let mut media = HashMap::new();
    for (asset_id, component_ids) in media_demands {
        let asset = library
            .get_asset(*asset_id)
            .map_err(|err| format!("读取素材 {} 失败: {}", asset_id, err))?
            .ok_or_else(|| format!("素材不存在: {}", asset_id))?;

        if matches!(
            &asset.kind,
            AssetKind::AdjustmentLayer | AssetKind::SolidColor
        ) {
            continue;
        }

        let path = asset
            .file_path()
            .ok_or_else(|| format!("素材 {asset_id} 不是可导出的文件媒体源"))?
            .to_path_buf();
        let media_probe = asset
            .media_probe()
            .ok_or_else(|| format!("素材 {asset_id} 缺少与当前素材库状态一致的媒体探测结果"))?;
        let admitted_fingerprint = asset
            .source_fingerprint()
            .ok_or_else(|| format!("素材 {asset_id} 缺少已准入的文件修订标识"))?;
        let source_fingerprint = mondrian_media::MediaFileFingerprint::capture(&path);
        if !source_fingerprint.authorizes_reuse() {
            return Err(format!(
                "素材 {} 缺少完整的文件修订证据，无法安全导出",
                path.display()
            ));
        }
        if source_fingerprint != admitted_fingerprint {
            return Err(format!(
                "素材 {asset_id} 的文件修订已变化，必须重新探测后才能导出"
            ));
        }
        let primary_video = media_probe.primary_video();
        let color_diagnostic = primary_video.map(mondrian_media::VideoColorDiagnostic::from_stream);
        let mut audio_components = HashMap::new();
        for component_id in component_ids {
            let stream = asset
                .audio_components
                .resolve_current(*component_id, media_probe, source_fingerprint)
                .map_err(|error| {
                    format!("素材 {asset_id} 的音频 Component {component_id} 无法绑定: {error}")
                })?;
            let selection =
                mondrian_media::AudioSourceSelection::from_stream(stream, source_fingerprint);
            audio_components.insert(*component_id, selection);
        }
        media.insert(
            *asset_id,
            ExportMediaDependency {
                path,
                source_asset_name: Some(asset.name.clone()),
                source_fingerprint,
                source_container: media_probe.container.clone(),
                source_video_stream: primary_video.cloned(),
                video_stream_index: primary_video.map(|video| video.index),
                picture_source_extent: primary_video.and_then(|video| {
                    export_picture_source_extent(&asset.kind, video.duration, video.exact_duration)
                }),
                source_resolution: primary_video
                    .map(|video| Resolution { width: video.width, height: video.height }),
                picture: primary_video.map(|video| video.picture),
                audio_components,
                interpretation: asset.interpretation,
                color_diagnostic,
            },
        );
    }

    Ok(media)
}

pub(super) fn export_picture_source_extent(
    asset_kind: &AssetKind,
    stream_duration: Option<std::time::Duration>,
    exact_duration: Option<mondrian_core::TimelineTime>,
) -> Option<mondrian_timeline::PictureSourceExtent> {
    if matches!(asset_kind, AssetKind::StillImage) {
        return Some(mondrian_timeline::PictureSourceExtent::Still);
    }
    if !matches!(asset_kind, AssetKind::Video) {
        return None;
    }
    let duration = match exact_duration {
        Some(duration) if duration > mondrian_core::TimelineTime::ZERO => duration,
        Some(_) => return None,
        None => {
            // Older snapshots retain their conservative nanosecond handle
            // bound. This compatibility path is not evidence of the complete
            // produced-image domain; fresh probes carry exact stream time.
            let duration = stream_duration.filter(|duration| !duration.is_zero())?;
            let nanoseconds = i64::try_from(duration.as_nanos()).ok()?;
            mondrian_core::TimelineTime::new(nanoseconds, 1_000_000_000).ok()?
        }
    };
    let range =
        mondrian_core::TimelineTimeRange::new(mondrian_core::TimelineTime::ZERO, duration).ok()?;
    Some(mondrian_timeline::PictureSourceExtent::TimelineRange(range))
}

fn export_admission_reason(error: &ExportAdmissionError) -> AppMessage {
    match error {
        ExportAdmissionError::OutputAlreadyExists { path } => {
            AppMessage::new("export-admission-output-exists")
                .with_text("path", path.display().to_string())
        }
        ExportAdmissionError::OutputPathBusy { path } => {
            AppMessage::new("export-admission-output-busy")
                .with_text("path", path.display().to_string())
        }
        ExportAdmissionError::InvalidOutputPath { path } => {
            AppMessage::new("export-admission-output-invalid")
                .with_text("path", path.display().to_string())
        }
        ExportAdmissionError::CapacityExceeded { capacity } => {
            AppMessage::new("export-admission-capacity").with_count("capacity", *capacity)
        }
        ExportAdmissionError::RetryUnavailable { job_id } => {
            AppMessage::new("export-admission-retry-unavailable")
                .with_text("job", job_id.to_string())
        }
        ExportAdmissionError::QueueShutdown => AppMessage::new("export-admission-queue-shutdown"),
        ExportAdmissionError::GenerationExhausted => {
            AppMessage::new("export-admission-generation-exhausted")
        }
        ExportAdmissionError::InvalidDelivery { detail } => {
            AppMessage::new("export-admission-invalid-delivery").with_text("detail", detail.clone())
        }
        ExportAdmissionError::WorkerUnavailable { detail } => {
            AppMessage::new("export-admission-worker-unavailable")
                .with_text("detail", detail.clone())
        }
        ExportAdmissionError::RegulatoryPseNotRun { reason } => {
            AppMessage::new("export-admission-pse-not-run")
                .with_text("detail", format!("{reason:?}"))
        }
    }
}

fn export_error(step_id: &'static str, reason: String) -> MondrianError {
    MondrianError::WorkflowStepFailed { step_id: step_id.to_string(), reason }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_terminal_notifications_are_once_per_attempt_and_skip_cancellation() {
        use mondrian_export::queue::{
            ExportJobDiagnostics, ExportProgress, ExportProgressDetail, ExportProgressPhase,
            ExportPublicationState,
        };

        let mut state = AppState::new();
        let job_id = JobId::new();
        let mut job = ExportJobSnapshot {
            id: job_id,
            generation: 1,
            output_path: PathBuf::from("finished.mp4"),
            output_policy: ExportOutputPolicy::CreateNew,
            preset_name: "test".to_owned(),
            status: JobStatus::Completed,
            progress: ExportProgress {
                phase: ExportProgressPhase::Validating,
                fraction: 1.0,
                detail: ExportProgressDetail::None,
            },
            publication: ExportPublicationState::Published,
            diagnostics: ExportJobDiagnostics::default(),
            created_at: jiff::Timestamp::now(),
            started_at: None,
            completed_at: Some(jiff::Timestamp::now()),
            terminal_evidence: None,
            artifact_publication: None,
            executed: true,
            can_retry: false,
        };
        state.observe_export_terminal_jobs(&[job.clone()]);
        state.observe_export_terminal_jobs(&[job.clone()]);
        assert_eq!(state.notifications.iter().count(), 1);

        job.generation = 2;
        state.observe_export_terminal_jobs(&[job.clone()]);
        assert_eq!(state.notifications.iter().count(), 2);
        job.generation = 3;
        job.status = JobStatus::Cancelled;
        state.observe_export_terminal_jobs(&[job]);
        assert_eq!(state.notifications.iter().count(), 2);
    }

    #[test]
    fn app_export_endurance_projection_matches_queue_owned_counters_and_gauges() {
        let state = AppState::new();
        let diagnostics = state.export_queue_diagnostics();
        let endurance = state.export_endurance_snapshot(17);

        assert_eq!(
            endurance.schema_version,
            mondrian_export::ExportEnduranceSnapshot::SCHEMA_VERSION
        );
        assert_eq!(endurance.observed_at_us, 17);
        assert_eq!(endurance.admissions, diagnostics.admissions);
        assert_eq!(endurance.rejections, diagnostics.rejections);
        assert_eq!(endurance.completions, diagnostics.completions);
        assert_eq!(endurance.failures, diagnostics.failures);
        assert_eq!(endurance.cancellations, diagnostics.cancellations);
        assert_eq!(endurance.rendered_frames, diagnostics.rendered_frames);
        assert_eq!(endurance.durable_artifacts, diagnostics.durable_artifacts);
        assert_eq!(endurance.pending_jobs, diagnostics.pending as u64);
        assert_eq!(
            endurance.active_jobs,
            diagnostics
                .running
                .saturating_add(diagnostics.cancelling)
                .saturating_add(diagnostics.committing) as u64
        );
        assert_eq!(
            endurance.worker_failed,
            diagnostics.worker_failure.is_some()
        );
        assert_eq!(endurance.audio_source_owners_started, 0);
        assert_eq!(endurance.audio_source_owners_closed, 0);
        assert_eq!(endurance.audio_source_owner_failures, 0);
        assert_eq!(endurance.active_audio_source_owners, 0);
    }

    fn tt(frame: i64, time_base: mondrian_core::Rational) -> mondrian_core::TimelineTime {
        let numerator = frame.checked_mul(time_base.num).expect("test time fits i64");
        mondrian_core::TimelineTime::new(numerator, time_base.den).expect("valid test time")
    }
    use mondrian_assets::AssetLibrary;
    use mondrian_core::timeline_data::{AssetMediaInterpretation, MediaColorInterpretation};
    use mondrian_core::types::ColorSpace;
    use mondrian_timeline::{clip::Clip, sequence::Sequence};

    #[test]
    fn export_picture_source_extent_preserves_fractional_stream_end() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("fractional-picture-end.mp4");
        let frames = 3_u32;
        let fps = 9_u32;
        let output = mondrian_media::ffmpeg_command()
            .unwrap()
            .args(["-nostdin", "-v", "error", "-f", "lavfi", "-i"])
            .arg(format!("color=s=16x16:r={fps}"))
            .arg("-frames:v")
            .arg(frames.to_string())
            .args(["-c:v", "libx264", "-threads", "1", "-pix_fmt", "yuv420p"])
            .arg("-video_track_timescale")
            .arg((fps * 1_000).to_string())
            .arg("-movie_timescale")
            .arg((fps * 1_000).to_string())
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        // MOV edit lists use the movie clock, not only the video-track clock.
        // Prove the file itself retains the intended end before testing the
        // host's projection; a muxer-rounded file is a different oracle.
        let raw = mondrian_media::ffprobe_command()
            .unwrap()
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=time_base,duration_ts",
                "-of",
                "json",
            ])
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            raw.status.success(),
            "{}",
            String::from_utf8_lossy(&raw.stderr)
        );
        let native: serde_json::Value = serde_json::from_slice(&raw.stdout).unwrap();
        assert_eq!(
            native["streams"][0]["duration_ts"].as_i64(),
            Some(i64::from(frames * 1_000))
        );
        let expected_time_base = format!("1/{}", fps * 1_000);
        assert_eq!(
            native["streams"][0]["time_base"].as_str(),
            Some(expected_time_base.as_str())
        );
        let probe = mondrian_media::probe_media_info(&path).unwrap();
        let video = probe.primary_video().unwrap();
        let expected_duration =
            mondrian_core::TimelineTime::new(i64::from(frames), i64::from(fps)).unwrap();
        let expected = mondrian_core::TimelineTimeRange::new(
            mondrian_core::TimelineTime::ZERO,
            expected_duration,
        )
        .unwrap();
        assert_eq!(
            export_picture_source_extent(&AssetKind::Video, video.duration, video.exact_duration),
            Some(mondrian_timeline::PictureSourceExtent::TimelineRange(
                expected
            )),
            "the actual selected stream's final image period must not be shortened to nanoseconds"
        );
        let path = path.canonicalize().unwrap();
        let fingerprint = mondrian_media::MediaFileFingerprint::capture(&path);
        let library = AssetLibrary::open(root.path().join("library")).unwrap();
        let candidate =
            mondrian_assets::AssetMediaProbeCandidate::new(path, fingerprint, probe).unwrap();
        let asset = library.commit_media_probe(candidate, None).unwrap();
        let preview_asset = library.get_asset(asset).unwrap().unwrap();
        let mut state = AppState::default();
        state.test_set_asset_library(Some(library));
        let mut sequence = Sequence::new("Exact selected stream capture");
        // The native media clock is independent of the Sequence's supported
        // evaluation grid. Keep the Sequence's valid settings, without asserting
        // or copying any incidental product frame-rate default.
        sequence.settings.resolution = Resolution { width: 16, height: 16 };
        let input_color = sequence
            .settings
            .root_program_color_context(&mondrian_core::ProjectColorEnvironment::default())
            .unwrap()
            .media_input(true);
        let proxy_config = mondrian_media::ProxyConfig {
            cache_dir: root.path().join("proxy"),
            ..Default::default()
        };
        use crate::app::preview_media_source::{
            resolve_preview_media_source, PreviewMediaSourceOutcome, PreviewMediaSourceRequest,
        };
        let PreviewMediaSourceOutcome::Ready(preview) =
            resolve_preview_media_source(PreviewMediaSourceRequest {
                asset: &preview_asset,
                color_space_override: Some(mondrian_core::ColorSpace::Rec709),
                alpha_interpretation: mondrian_core::timeline_data::AlphaInterpretation::Straight,
                picture_overrides: Default::default(),
                source_sample: mondrian_core::SourceSampleTarget::covering(
                    mondrian_core::TimelineTime::ZERO,
                ),
                input_color: &input_color,
                prefer_proxy: false,
                request_missing_proxy_generation: false,
                proxy_config: &proxy_config,
                proxy_color: None,
                hardware_admission: Default::default(),
                cpu_working_required: true,
                representation_quality: mondrian_media::PreviewRepresentationQuality::Full,
            })
        else {
            panic!("actual admitted video must resolve in Preview");
        };
        assert_eq!(
            preview.key.original_picture,
            Some(crate::app::preview_access_mode::PreviewPictureSource {
                fingerprint,
                video_stream_index: preview.key.decode.source().video_stream_index(),
                extent: Some(mondrian_timeline::PictureSourceExtent::TimelineRange(
                    expected
                )),
            },)
        );
        sequence.video_tracks.clear();
        let mut track = mondrian_timeline::Track::new_video("Source");
        let frame_time = mondrian_core::TimelineTime::new(1, i64::from(fps)).unwrap();
        let cut = frame_time.checked_scale(mondrian_core::TimeScale::new(2, 1).unwrap()).unwrap();
        let left = Clip::new(asset, mondrian_core::TimelineTime::ZERO, cut).unwrap();
        let mut right = Clip::new(asset, cut, frame_time).unwrap();
        right.set_constant_source_time_map(cut, mondrian_core::TimeScale::ONE).unwrap();
        sequence
            .video_transitions
            .push(mondrian_timeline::VideoTransition::cross_dissolve(
                left.id,
                right.id,
                mondrian_core::TimelineTimeRange::new(
                    frame_time,
                    expected_duration.checked_sub(frame_time).unwrap(),
                )
                .unwrap(),
            ));
        track.add_clip(left).unwrap();
        track.add_clip(right).unwrap();
        sequence.video_tracks.push(track);
        let snapshot = capture_timeline_export_snapshot(
            &state,
            sequence.clone(),
            vec![sequence],
            TimelineExportRange::EntireSequence,
            false,
        )
        .unwrap();
        let dependency = &snapshot.media[&asset];
        assert_eq!(dependency.source_fingerprint, fingerprint);
        assert_eq!(
            dependency.source_video_stream.as_ref().unwrap().exact_duration,
            Some(expected_duration)
        );
        assert_eq!(
            dependency.picture_source_extent,
            Some(mondrian_timeline::PictureSourceExtent::TimelineRange(
                expected
            )),
            "Asset persistence and actual frozen Export capture must retain the native boundary"
        );
        let validate = |media: &_| {
            mondrian_export::validate_timeline_export_execution_snapshot(
                &snapshot.sequence,
                &snapshot.sequences,
                &snapshot.color_environment,
                TimelineExportRange::EntireSequence,
                false,
                snapshot.prepared_execution().unwrap(),
                media,
            )
        };
        validate(&snapshot.media)
            .expect("real source extent must admit both hidden endpoint handles");
        let mut legacy_media = snapshot.media.clone();
        let dependency = legacy_media.get_mut(&asset).unwrap();
        let stream = dependency.source_video_stream.as_mut().unwrap();
        stream.exact_duration = None;
        dependency.picture_source_extent =
            export_picture_source_extent(&AssetKind::Video, stream.duration, None);
        let Some(mondrian_timeline::PictureSourceExtent::TimelineRange(legacy)) =
            dependency.picture_source_extent
        else {
            panic!("legacy conservative source bound");
        };
        assert!(
            legacy.end().unwrap() < expected.end().unwrap(),
            "fixture must expose the nanosecond projection loss"
        );
        assert!(matches!(validate(&legacy_media), Err(
            mondrian_export::TimelineExportDependencyError::TransitionSourceHandles(
                mondrian_timeline::VideoTransitionSourceHandleValidationError::InsufficientSourceHandles { .. }
            )
        )), "the same frozen closure must refuse the shorter legacy source evidence");
    }

    #[test]
    fn exact_picture_extent_owns_admission_and_invalid_evidence_cannot_fall_back() {
        use mondrian_core::{TimelineTime, TimelineTimeRange};
        let legacy = Some(std::time::Duration::from_nanos(333_333_333));
        let exact = TimelineTime::new(1, 3).unwrap();
        assert_eq!(
            export_picture_source_extent(&AssetKind::Video, legacy, Some(exact)),
            Some(mondrian_timeline::PictureSourceExtent::TimelineRange(
                TimelineTimeRange::new(TimelineTime::ZERO, exact).unwrap()
            ))
        );
        for invalid in [TimelineTime::ZERO, TimelineTime::new(-1, 3).unwrap()] {
            assert_eq!(
                export_picture_source_extent(&AssetKind::Video, legacy, Some(invalid)),
                None,
                "invalid exact facts must not be hidden by an older display duration"
            );
        }
    }

    #[test]
    fn still_authority_comes_from_asset_kind_not_one_frame_movie_count() {
        let one_frame_duration = std::time::Duration::from_millis(40);
        let movie = export_picture_source_extent(&AssetKind::Video, Some(one_frame_duration), None)
            .expect("one-frame Movie has finite picture time");
        let expected_duration = mondrian_core::TimelineTime::new(40, 1_000).expect("40 ms");
        assert_eq!(
            movie,
            mondrian_timeline::PictureSourceExtent::TimelineRange(
                mondrian_core::TimelineTimeRange::new(
                    mondrian_core::TimelineTime::ZERO,
                    expected_duration,
                )
                .expect("finite Movie extent"),
            )
        );
        assert_eq!(
            export_picture_source_extent(&AssetKind::StillImage, None, None),
            Some(mondrian_timeline::PictureSourceExtent::Still)
        );
        assert_eq!(
            export_picture_source_extent(&AssetKind::Video, None, None),
            None,
            "one-frame Movie without selected-stream duration must fail closed"
        );
    }

    fn write_minimal_wav(path: &std::path::Path) {
        write_test_wav(path, None);
    }

    fn write_test_wav(path: &std::path::Path, time_reference: Option<u64>) {
        let sample_rate = 8_000u32;
        let channels = 1u16;
        let bits_per_sample = 16u16;
        let samples = [0i16; 16];
        let data_size = (samples.len() * std::mem::size_of::<i16>()) as u32;
        let byte_rate = sample_rate * channels as u32 * bits_per_sample as u32 / 8;
        let block_align = channels * bits_per_sample / 8;
        let mut bytes = Vec::with_capacity(44 + data_size as usize);

        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_size).to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&byte_rate.to_le_bytes());
        bytes.extend_from_slice(&block_align.to_le_bytes());
        bytes.extend_from_slice(&bits_per_sample.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_size.to_le_bytes());
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        if let Some(samples) = time_reference {
            let mut bext = [0; 602];
            bext[338..346].copy_from_slice(&samples.to_le_bytes());
            let ixml = b"<BWFXML><SPEED><TIMECODE_RATE>30000/1001</TIMECODE_RATE><TIMECODE_FLAG>DF</TIMECODE_FLAG></SPEED></BWFXML>";
            for (name, chunk) in [(b"bext", bext.as_slice()), (b"iXML", ixml.as_slice())] {
                bytes.extend_from_slice(name);
                bytes.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
                bytes.extend_from_slice(chunk);
                if !chunk.len().is_multiple_of(2) {
                    bytes.push(0);
                }
            }
            let riff_size = (bytes.len() - 8) as u32;
            bytes[4..8].copy_from_slice(&riff_size.to_le_bytes());
        }

        std::fs::write(path, bytes).expect("write wav fixture");
    }

    #[test]
    fn sound_timecode_is_frozen_from_real_bwf_for_video_only_export() {
        use mondrian_core::{
            PropertyHost, PropertyMutation, PropertyValue, Rational, TimelineTime,
            TITLE_METADATA_LINE_PATHS,
        };
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("recording.wav");
        write_test_wav(&path, Some(28_800_240));
        let path = std::fs::canonicalize(path).unwrap();
        let library = AssetLibrary::open(directory.path().join("library")).unwrap();
        let probe = mondrian_media::probe_media_info(&path).unwrap();
        let candidate = mondrian_assets::AssetMediaProbeCandidate::new(
            path.clone(),
            mondrian_media::MediaFileFingerprint::capture(&path),
            probe,
        )
        .unwrap();
        let asset = library.commit_media_probe(candidate, None).unwrap();
        let component = AudioSourceComponentId::primary();
        let mut state = AppState::default();
        state.test_set_asset_library(Some(library));
        let mut sequence = Sequence::new("Audio timecode in video-only output");
        let duration = TimelineTime::new(1, 500).unwrap();
        let track = sequence.audio_tracks[0].id;
        sequence
            .add_media_audio_clip(
                track,
                Clip::new(asset, TimelineTime::ZERO, duration).unwrap(),
                component,
            )
            .unwrap();
        // An unrelated audio Clip outside the title/window must not enter the
        // recording-clock closure or require a physical export dependency.
        sequence
            .add_media_audio_clip(
                track,
                Clip::new(AssetId::new(), TimelineTime::ONE, duration).unwrap(),
                component,
            )
            .unwrap();
        let mut title = Clip::new_metadata_burn_in_title(
            mondrian_core::default_basic_title_font_family(),
            TimelineTime::ZERO,
            duration,
        )
        .unwrap();
        let line = TITLE_METADATA_LINE_PATHS[0];
        for (path, value) in [
            (line.field, PropertyValue::Enum("sound_timecode".into())),
            (line.track, PropertyValue::Text(track.to_string())),
        ] {
            title
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: path.into(),
                    value,
                })
                .unwrap();
        }
        sequence.video_tracks[0].add_clip(title).unwrap();
        let snapshot = capture_timeline_export_snapshot(
            &state,
            sequence,
            Vec::new(),
            TimelineExportRange::EntireSequence,
            false,
        )
        .unwrap();
        assert!(snapshot.media.is_empty());
        let (_, previews) = state
            .asset_library()
            .unwrap()
            .capture_title_asset_metadata(false, true)
            .unwrap();
        assert_eq!(snapshot.sound_timecodes.len(), 1);
        let recording = snapshot.sound_timecodes[&asset][&component];
        assert_eq!(recording, previews[&asset].sound_timecodes[&component]);
        assert_eq!(recording.origin(), TimelineTime::new(360_003, 100).unwrap());
        assert_eq!(recording.grid().unwrap().frame_rate(), Rational::FPS_2997);
        let restored: TimelineExportSnapshot =
            serde_json::from_slice(&serde_json::to_vec(&snapshot).unwrap()).unwrap();
        assert_eq!(restored.sound_timecodes, snapshot.sound_timecodes);
    }

    #[test]
    fn build_media_dependencies_skips_generated_library_assets() {
        let mut state = AppState::default();
        state.test_set_sequence(Some(Sequence::new("export-generated-content")));
        let temp_root = std::env::temp_dir().join(format!(
            "mondrian-export-generated-content-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time")
                .as_nanos()
        ));
        state.test_set_asset_library(Some(
            AssetLibrary::open(temp_root.clone()).expect("open library"),
        ));

        let adjustment_id =
            state.create_adjustment_layer_asset(None).expect("create adjustment asset");
        let solid_id = state.create_solid_color_asset(None).expect("create solid asset");
        {
            let seq = state.active_sequence_mut_uncommitted().expect("sequence should exist");
            let tb = seq.time_base();
            seq.video_tracks[0]
                .add_clip(
                    Clip::new_adjustment_layer(adjustment_id, tt(0, tb), tt(20, tb))
                        .expect("valid clip"),
                )
                .expect("add adjustment clip");
            seq.video_tracks[0]
                .add_clip(
                    Clip::new_solid_color(
                        solid_id,
                        mondrian_core::Color::from_hex(0x336699),
                        tt(20, tb),
                        tt(20, tb),
                    )
                    .expect("valid solid Clip"),
                )
                .expect("add solid clip");
        }

        let seq = state.active_sequence().expect("sequence should exist").clone();
        let snapshot = capture_timeline_export_snapshot(
            &state,
            seq.clone(),
            vec![seq],
            TimelineExportRange::EntireSequence,
            false,
        )
        .expect("capture export snapshot");
        assert!(snapshot.media.is_empty());

        let _ = std::fs::remove_dir_all(temp_root);
    }

    #[test]
    fn selected_range_does_not_require_off_range_or_hidden_media() {
        let state = AppState::default();
        let mut sequence = Sequence::new("selected capture");
        let time_base = sequence.time_base();
        let off_range_asset = AssetId::new();
        sequence.video_tracks[0]
            .add_clip(
                Clip::new(off_range_asset, tt(20, time_base), tt(10, time_base))
                    .expect("off-range Clip"),
            )
            .expect("add off-range Clip");
        let mut hidden = mondrian_timeline::track::Track::new_video("hidden");
        hidden.is_visible = false;
        hidden
            .add_clip(
                Clip::new(AssetId::new(), tt(0, time_base), tt(10, time_base))
                    .expect("hidden Clip"),
            )
            .expect("add hidden Clip");
        sequence.video_tracks.push(hidden);

        let snapshot = capture_timeline_export_snapshot(
            &state,
            sequence.clone(),
            vec![sequence],
            TimelineExportRange::WorkArea { start_frame: 0, end_frame_exclusive: 10 },
            false,
        )
        .expect("unselected media does not require an Asset Library");
        assert!(snapshot.media.is_empty());
    }

    #[test]
    fn selected_audio_capture_does_not_bind_muted_track_media() {
        let state = AppState::default();
        let mut sequence = Sequence::new("muted audio capture");
        let time_base = sequence.time_base();
        let track_id = sequence.audio_tracks[0].id;
        sequence
            .add_media_audio_clip(
                track_id,
                Clip::new(AssetId::new(), tt(0, time_base), tt(10, time_base)).expect("audio Clip"),
                AudioSourceComponentId::primary(),
            )
            .expect("add audio Clip");
        sequence.audio_tracks[0].is_muted = true;

        let snapshot = capture_timeline_export_snapshot(
            &state,
            sequence.clone(),
            vec![sequence],
            TimelineExportRange::WorkArea { start_frame: 0, end_frame_exclusive: 10 },
            true,
        )
        .expect("muted audio is not a physical dependency");
        assert!(snapshot.media.is_empty());
    }

    #[test]
    fn build_media_dependencies_keeps_interpretation_and_source_revision_together() {
        let mut state = AppState::default();
        state.test_set_sequence(Some(Sequence::new("export-interpretation")));
        let temp_root = std::env::temp_dir().join(format!(
            "mondrian-export-interpretation-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time")
                .as_nanos()
        ));
        let media_path = temp_root.join("tone.wav");
        std::fs::create_dir_all(&temp_root).expect("create temp root");
        write_minimal_wav(&media_path);
        let media_path = std::fs::canonicalize(media_path).expect("canonical export media fixture");
        let library = AssetLibrary::open(temp_root.join("library")).expect("open library");
        let media_info = mondrian_media::probe_media_info(&media_path).expect("probe media");
        let fingerprint = mondrian_media::MediaFileFingerprint::capture(&media_path);
        let candidate = mondrian_assets::AssetMediaProbeCandidate::new(
            media_path.clone(),
            fingerprint,
            media_info,
        )
        .expect("valid media candidate");
        let asset_id = library.commit_media_probe(candidate, None).expect("import media");
        let interpretation = AssetMediaInterpretation {
            color: MediaColorInterpretation::Override {
                color_space: ColorSpace::SonySLog3SGamut3Cine,
            },
            ..AssetMediaInterpretation::default()
        };
        library
            .set_asset_interpretation(asset_id, interpretation)
            .expect("set interpretation");
        state.test_set_asset_library(Some(library));
        {
            let seq = state.active_sequence_mut_uncommitted().expect("sequence should exist");
            let tb = seq.time_base();
            let track_id = seq.audio_tracks[0].id;
            seq.add_media_audio_clip(
                track_id,
                Clip::new(asset_id, tt(0, tb), tt(20, tb)).expect("valid clip"),
                AudioSourceComponentId::primary(),
            )
            .expect("add audio clip");
        }

        let seq = state.active_sequence().expect("sequence should exist").clone();
        let snapshot = capture_timeline_export_snapshot(
            &state,
            seq.clone(),
            vec![seq],
            TimelineExportRange::EntireSequence,
            true,
        )
        .expect("capture export snapshot");

        let dependency = snapshot.media.get(&asset_id).expect("captured dependency");
        assert_eq!(dependency.interpretation, interpretation);
        assert_eq!(
            std::fs::canonicalize(&dependency.path).expect("canonical dependency path"),
            std::fs::canonicalize(&media_path).expect("canonical fixture path")
        );
        assert_eq!(
            dependency.source_fingerprint,
            mondrian_media::MediaFileFingerprint::capture(dependency.path.as_path())
        );
        let audio_selection = dependency
            .audio_components
            .get(&AudioSourceComponentId::primary())
            .expect("frozen primary audio binding");
        assert_eq!(audio_selection.stream_index(), 0);
        assert_eq!(
            audio_selection.source_layout(),
            &mondrian_media::info::ChannelLayout::Unspecified(1)
        );

        let _ = std::fs::remove_dir_all(temp_root);
    }

    #[test]
    fn export_snapshot_freezes_exact_physical_video_stream_index() {
        const FIXTURE: &[u8] = include_bytes!("../../../../tests/fixtures/small/h264-bframes.mp4");
        let mut state = AppState::default();
        state.test_set_sequence(Some(Sequence::new("export-video-stream-binding")));
        let temp_root = std::env::temp_dir().join(format!(
            "mondrian-export-video-stream-binding-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time")
                .as_nanos()
        ));
        std::fs::create_dir_all(&temp_root).expect("create temp root");
        let media_path = temp_root.join("multi-stream-index.mp4");
        std::fs::write(&media_path, FIXTURE).expect("write synthetic video fixture");
        let media_path = std::fs::canonicalize(media_path).expect("canonical video fixture");
        let library = AssetLibrary::open(temp_root.join("library")).expect("open library");
        let mut media_info = mondrian_media::probe_media_info(&media_path).expect("probe media");
        media_info.video_streams.first_mut().expect("fixture video stream").index = 3;
        let fingerprint = mondrian_media::MediaFileFingerprint::capture(&media_path);
        let candidate =
            mondrian_assets::AssetMediaProbeCandidate::new(media_path, fingerprint, media_info)
                .expect("valid media candidate");
        let asset_id = library.commit_media_probe(candidate, None).expect("import media");
        state.test_set_asset_library(Some(library));
        {
            let sequence = state.active_sequence_mut_uncommitted().expect("sequence should exist");
            let time_base = sequence.time_base();
            sequence.video_tracks[0]
                .add_clip(Clip::new(asset_id, tt(0, time_base), tt(20, time_base)).expect("clip"))
                .expect("add video clip");
        }

        let sequence = state.active_sequence().expect("sequence should exist").clone();
        let snapshot = capture_timeline_export_snapshot(
            &state,
            sequence.clone(),
            vec![sequence],
            TimelineExportRange::EntireSequence,
            false,
        )
        .expect("capture export snapshot");
        let dependency = snapshot.media.get(&asset_id).expect("captured dependency");
        assert_eq!(dependency.video_stream_index, Some(3));

        let _ = std::fs::remove_dir_all(temp_root);
    }

    #[test]
    fn export_snapshot_contains_only_reachable_nested_sequence_closure() {
        let state = AppState::default();
        let mut parent = Sequence::new("parent");
        let child = Sequence::new("child");
        let unrelated = Sequence::new("unrelated");
        let tb = parent.time_base();
        parent.video_tracks[0]
            .add_clip(
                Clip::new_nested_sequence(
                    child.id,
                    tt(0, tb),
                    tt(12, tb),
                    Some("child".to_string()),
                )
                .expect("valid nested clip"),
            )
            .expect("add nested clip");

        let snapshot = capture_timeline_export_snapshot(
            &state,
            parent.clone(),
            vec![parent, child.clone(), unrelated],
            TimelineExportRange::EntireSequence,
            false,
        )
        .expect("capture reachable closure");

        assert_eq!(snapshot.sequences.len(), 1);
        assert_eq!(snapshot.sequences[0].id, child.id);
    }

    #[test]
    fn export_snapshot_rejects_recursive_sequence_nesting() {
        let state = AppState::default();
        let mut parent = Sequence::new("parent");
        let mut child = Sequence::new("child");
        let tb = parent.time_base();
        parent.video_tracks[0]
            .add_clip(
                Clip::new_nested_sequence(
                    child.id,
                    tt(0, tb),
                    tt(12, tb),
                    Some("child".to_string()),
                )
                .expect("valid nested clip"),
            )
            .expect("add child clip");
        child.video_tracks[0]
            .add_clip(
                Clip::new_nested_sequence(
                    parent.id,
                    tt(0, tb),
                    tt(12, tb),
                    Some("parent".to_string()),
                )
                .expect("valid nested clip"),
            )
            .expect("add parent clip");

        let error = capture_timeline_export_snapshot(
            &state,
            parent.clone(),
            vec![parent, child],
            TimelineExportRange::EntireSequence,
            false,
        )
        .expect_err("recursive nesting must fail closed");

        assert!(error.contains("cycle"));
    }

    #[test]
    #[ignore = "exercises production image export and decodes the actual retry artifact"]
    fn retry_export_action_renders_frozen_sequence_to_selected_new_location() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("cancelled.pngseq");
        let retry_output = dir.path().join("retried.pngseq");
        let mut state = AppState::new();
        state.test_set_asset_library(Some(
            AssetLibrary::open(dir.path().join("library")).unwrap(),
        ));
        let mut original = Sequence::new("frozen red");
        original.settings.resolution = Resolution { width: 16, height: 16 };
        let asset = AssetId::new();
        let tb = original.time_base();
        original.video_tracks[0]
            .add_clip(
                Clip::new_solid_color(
                    asset,
                    mondrian_core::Color::from_rgba8(255, 0, 0, 255),
                    tt(0, tb),
                    tt(2, tb),
                )
                .unwrap(),
            )
            .unwrap();
        state.test_set_sequence(Some(original));
        let config = state
            .build_timeline_export_config(TimelineExportRequest {
                preset: ExportPreset::png_sequence(),
                sequence_id: None,
                range: TimelineExportRange::EntireSequence,
                output_path: output.clone(),
                output_policy: ExportOutputPolicy::CreateNew,
                broadcast_qc: None,
                regulatory_pse: None,
                frozen_ancillary: None,
            })
            .unwrap();
        state.render_queue.set_dispatch_enabled(false);
        let original_job = state.render_queue.enqueue(RenderJob::new(config)).unwrap();
        assert_eq!(
            state.cancel_export_job(original_job),
            ExportCancelOutcome::Requested
        );
        assert!(state.render_queue.can_retry(original_job));

        let mut changed = Sequence::new("later author draft");
        changed.settings.resolution = Resolution { width: 16, height: 16 };
        let tb = changed.time_base();
        changed.video_tracks[0]
            .add_clip(
                Clip::new_solid_color(
                    AssetId::new(),
                    mondrian_core::Color::from_rgba8(0, 0, 255, 255),
                    tt(0, tb),
                    tt(2, tb),
                )
                .unwrap(),
            )
            .unwrap();
        state.test_set_sequence(Some(changed));
        let author = state.project_author_generation();
        state
            .dispatch_action(crate::app::ui_actions::export_retry_action(
                original_job,
                Some(retry_output.clone()),
            ))
            .expect("public retry action");
        let timeout = std::time::Instant::now() + std::time::Duration::from_secs(15);
        let terminal = loop {
            state.poll_export_queue();
            if let Some(job) = state
                .export_jobs_snapshot()
                .into_iter()
                .find(|job| job.id != original_job && job.status.is_terminal())
            {
                break job;
            }
            assert!(
                std::time::Instant::now() < timeout,
                "retry did not settle: {:?}",
                state.export_jobs_snapshot()
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert!(
            matches!(terminal.status, JobStatus::Completed),
            "{terminal:?}"
        );
        assert_eq!(
            terminal.publication,
            mondrian_export::queue::ExportPublicationState::Published
        );
        assert!(!terminal.can_retry);
        assert_eq!(state.project_author_generation(), author);
        assert!(!output.exists());
        assert!(retry_output.join("manifest.json").is_file());
        let frames = std::fs::read_dir(&retry_output)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "png"))
            .collect::<Vec<_>>();
        assert_eq!(frames.len(), 2);
        for frame in frames {
            let bytes = std::fs::read(frame).unwrap();
            let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
                .unwrap()
                .to_rgba8();
            assert_eq!(decoded.dimensions(), (16, 16));
            let [r, g, b, a] = decoded.get_pixel(8, 8).0;
            assert!(
                r > g && r > b && a == 255,
                "expected frozen red author input, got {:?}",
                (r, g, b, a)
            );
        }
        assert!(state
            .render_queue
            .shutdown_and_wait(std::time::Duration::from_secs(2))
            .all_resources_released());
    }

    #[test]
    fn replacement_authority_tracks_destination_and_single_file_artifact() {
        let mut state = AppState::new();
        state.set_export_draft_preset(ExportPreset::h264_aac_sdr_1080p());
        state.test_set_sequence(Some(Sequence::new("First project")));
        assert!(!state.set_export_draft_output_policy(ExportOutputPolicy::OverwriteExisting));
        assert!(state.set_export_draft_output_path("first.mp4"));
        assert!(state.set_export_draft_output_policy(ExportOutputPolicy::OverwriteExisting));
        let first = state.authoring_session_id();
        state.test_set_sequence(None);
        state.test_set_sequence(Some(Sequence::new("Second project")));
        assert_ne!(state.authoring_session_id(), first);
        assert_eq!(
            state.export_draft_output_policy(),
            ExportOutputPolicy::CreateNew
        );
        assert!(state.set_export_draft_output_policy(ExportOutputPolicy::OverwriteExisting));
        assert!(state.set_export_draft_output_path("second.mp4"));
        assert_eq!(
            state.export_draft_output_policy(),
            ExportOutputPolicy::CreateNew
        );
        assert!(state.set_export_draft_output_policy(ExportOutputPolicy::OverwriteExisting));
        assert!(state.set_export_draft_preset(ExportPreset::png_sequence()));
        assert_eq!(
            state.export_draft_output_policy(),
            ExportOutputPolicy::CreateNew
        );
        assert!(!state.export_draft.can_replace_output());
        assert!(!state.set_export_draft_output_policy(ExportOutputPolicy::OverwriteExisting));
    }

    #[test]
    #[ignore = "requires production H.264/AAC encoders and validates one-shot real file replacement"]
    fn explicit_one_shot_export_replacement_publishes_valid_media() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("replace.mp4");
        std::fs::write(&output, b"preexisting output").unwrap();
        let mut state = AppState::new();
        state.test_set_asset_library(Some(
            AssetLibrary::open(dir.path().join("library")).unwrap(),
        ));
        let mut sequence = Sequence::new("replacement stimulus");
        sequence.settings.resolution = Resolution { width: 32, height: 32 };
        let tb = sequence.time_base();
        sequence.video_tracks[0]
            .add_clip(
                Clip::new_solid_color(
                    AssetId::new(),
                    mondrian_core::Color::from_rgba8(32, 128, 220, 255),
                    tt(0, tb),
                    tt(3, tb),
                )
                .unwrap(),
            )
            .unwrap();
        state.test_set_sequence(Some(sequence));
        let mut preset = ExportPreset::h264_aac_sdr_1080p();
        preset.resolution = Some(mondrian_export::preset::Resolution { width: 32, height: 32 });
        state.set_export_draft_preset(preset);
        state.set_export_draft_range(TimelineExportRange::EntireSequence);
        state.set_export_draft_output_path(output.to_string_lossy());
        assert!(!state.export_draft_hit_existing_output());
        assert!(state.enqueue_current_export_draft().is_err());
        assert!(state.export_draft_hit_existing_output());
        assert_eq!(
            state.export_draft_output_policy(),
            ExportOutputPolicy::CreateNew
        );
        assert_eq!(std::fs::read(&output).unwrap(), b"preexisting output");
        let (message, is_error) = state.status_hint().expect("destination rejection");
        assert!(*is_error);
        let Some(crate::app::AppMessageValue::Message(reason)) = message.args.get("reason") else {
            panic!("expected a language-neutral destination rejection")
        };
        assert_eq!(reason.id, "export-admission-output-exists");
        state
            .dispatch_action(crate::app::ui_actions::export_edit_draft_action(
                crate::app::product_action::ExportDraftEdit::OutputPolicy(
                    ExportOutputPolicy::OverwriteExisting,
                ),
            ))
            .unwrap();
        let job = state.enqueue_current_export_draft().unwrap();
        assert!(!state.export_draft_hit_existing_output());
        assert_eq!(
            state.export_draft_output_policy(),
            ExportOutputPolicy::CreateNew
        );
        let timeout = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let terminal = loop {
            state.poll_export_queue();
            if let Some(job) = state
                .export_jobs_snapshot()
                .into_iter()
                .find(|snapshot| snapshot.id == job && snapshot.status.is_terminal())
            {
                break job;
            }
            assert!(
                std::time::Instant::now() < timeout,
                "replacement did not settle: {:?}",
                state.export_jobs_snapshot()
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert!(
            matches!(terminal.status, JobStatus::Completed),
            "{terminal:?}"
        );
        assert_eq!(
            terminal.output_policy,
            ExportOutputPolicy::OverwriteExisting
        );
        let artifact = std::fs::read(&output).unwrap();
        assert_ne!(artifact, b"preexisting output");
        let probe =
            mondrian_media::probe_media_info(&output).expect("read actual replacement media");
        assert!(probe.primary_video().is_some());
        assert!(
            state.enqueue_current_export_draft().is_err(),
            "authority must not survive submission"
        );
        assert_eq!(std::fs::read(&output).unwrap(), artifact);
        assert!(state
            .render_queue
            .shutdown_and_wait(std::time::Duration::from_secs(2))
            .all_resources_released());
    }

    #[test]
    fn enqueue_timeline_export_rejects_empty_output_path() {
        let mut state = AppState::default();
        state.test_set_sequence(Some(Sequence::new("empty-output")));

        let err = state
            .enqueue_timeline_export(TimelineExportRequest {
                preset: ExportPreset::h264_aac_sdr_1080p(),
                sequence_id: None,
                range: TimelineExportRange::EntireSequence,
                output_path: PathBuf::new(),
                output_policy: ExportOutputPolicy::CreateNew,
                broadcast_qc: None,
                regulatory_pse: None,
                frozen_ancillary: None,
            })
            .expect_err("empty output path should be rejected");

        assert!(matches!(err, MondrianError::WorkflowStepFailed { .. }));
        assert!(state.status_hint.as_ref().is_some_and(|(_, is_error)| *is_error));
        assert!(state.render_queue.list_jobs().is_empty());
    }

    #[test]
    fn builtin_preset_resets_the_materialized_export_draft_without_using_catalog_order() {
        let mut state = AppState::default();
        let mut customized = ExportPreset::h264_aac_sdr_1080p();
        customized.video_signal.bit_depth =
            mondrian_export::preset::ExportParameter::FollowSequence;
        state.set_export_draft_preset(customized);

        state.set_export_draft_builtin_preset(BuiltinExportPreset::HevcMain10Aac);

        assert_eq!(
            state.export_draft.selected_builtin_preset,
            BuiltinExportPreset::HevcMain10Aac
        );
        assert_eq!(
            state.export_draft.preset,
            BuiltinExportPreset::HevcMain10Aac.preset()
        );
    }

    #[test]
    fn changing_container_rewrites_only_an_extension_that_followed_the_previous_contract() {
        let mut state = AppState::default();
        state.set_export_draft_output_path("E:/renders/delivery.mp4");
        let mut mov = state.export_draft.preset.clone();
        mov.media_file_mut().expect("media preset").container = Container::Mov;

        state.set_export_draft_preset(mov.clone());

        assert_eq!(
            PathBuf::from(&state.export_draft.output_path),
            PathBuf::from("E:/renders/delivery.mov")
        );

        state.set_export_draft_output_path("E:/renders/delivery.custom");
        mov.media_file_mut().expect("media preset").container = Container::Mxf;
        state.set_export_draft_preset(mov);

        assert_eq!(state.export_draft.output_path, "E:/renders/delivery.custom");
    }

    #[test]
    fn image_master_presets_expose_representation_specific_directory_suffixes() {
        let cases = [
            (BuiltinExportPreset::Png16Sequence, "pngseq"),
            (BuiltinExportPreset::OpenExrHalfSequence, "exrseq"),
            (BuiltinExportPreset::OpenExrFloatSequence, "exrseq"),
            (BuiltinExportPreset::Dpx16Sequence, "dpxseq"),
            (BuiltinExportPreset::Tiff16Sequence, "tiffseq"),
            (BuiltinExportPreset::TiffFloatSequence, "tiffseq"),
        ];
        for (builtin, expected) in cases {
            assert_eq!(export_preset_extension(&builtin.preset()), expected);
        }
    }

    #[test]
    fn professional_delivery_presets_expose_artifact_specific_suffixes() {
        for (builtin, expected) in [
            (BuiltinExportPreset::ImfAppProResRdd45, "imf"),
            (BuiltinExportPreset::As11X9NabaHd, "mxf"),
            (BuiltinExportPreset::SmpteDcp2kFlat24, "dcp"),
        ] {
            assert_eq!(export_preset_extension(&builtin.preset()), expected);
        }
    }

    #[test]
    fn enqueue_timeline_export_rejects_missing_explicit_sequence_id() {
        let mut state = AppState::default();
        state.test_set_sequence(Some(Sequence::new("active")));
        let temp_root = std::env::temp_dir().join(format!(
            "mondrian-export-stale-sequence-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time")
                .as_nanos()
        ));
        state.test_set_asset_library(Some(
            AssetLibrary::open(temp_root.clone()).expect("open library"),
        ));

        let err = state
            .enqueue_timeline_export(TimelineExportRequest {
                preset: ExportPreset::h264_aac_sdr_1080p(),
                sequence_id: Some(SequenceId::new()),
                range: TimelineExportRange::EntireSequence,
                output_path: PathBuf::from("E:/renders/out.mp4"),
                output_policy: ExportOutputPolicy::CreateNew,
                broadcast_qc: None,
                regulatory_pse: None,
                frozen_ancillary: None,
            })
            .expect_err("stale explicit sequence id should be rejected");

        assert!(matches!(err, MondrianError::WorkflowStepFailed { .. }));
        assert!(state.status_hint.as_ref().is_some_and(|(_, is_error)| *is_error));
        assert!(state.render_queue.list_jobs().is_empty());

        let _ = std::fs::remove_dir_all(temp_root);
    }
}
