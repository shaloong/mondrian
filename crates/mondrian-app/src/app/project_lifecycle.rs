#[cfg(any(test, feature = "validation"))]
use super::endurance_machine_plan::{
    EnduranceMachineFileBinding, PreparedCommercialEnduranceMachinePlan,
};
use super::project_library_generation::{
    collect_retired_project_libraries, protected_project_library_paths,
    retained_project_runtime_lease, sweep_orphaned_project_libraries,
    ProjectLibraryGenerationCandidate, RetiredProjectLibraryGeneration,
};
use super::project_open::{
    available_package_import_destination, claim_or_reuse_runtime, PreparedProductProjectOpen,
    ProjectArchiveInstallPolicy, ProjectOpenPreparation, ProjectOpenTicket,
};
#[cfg(test)]
use super::project_persistence::PERSISTENCE_QUEUE_CAPACITY;
use super::project_persistence::{
    ProjectPersistenceCompletion, ProjectPersistencePauseTicket, ProjectPersistencePauseToken,
    ProjectPersistenceRequestId,
};
#[cfg(test)]
use super::project_recovery::recovery_manifest_path;
use super::project_recovery::{
    cleanup_recovery_runtime_artifacts, copy_recovery_selection_under_lease,
    preflight_recovery_selection, reconcile_recovery_after_manual_save,
};
#[cfg(test)]
use super::project_runtime::project_runtime_roots_for_path_for_test;
use super::project_runtime::{
    lease_existing_project_runtime, lease_existing_project_runtime_sharing_logical_authority,
    ProjectRuntimeLease,
};
use super::*;
#[cfg(any(test, feature = "validation"))]
use crate::app::AppMessage;
use anyhow::Context;
#[cfg(test)]
use mondrian_project::load_project_archive;
#[cfg(any(test, feature = "validation"))]
use mondrian_project::LoadedProjectArchive;
use mondrian_project::{
    PreparedProjectArchive, ProjectArchivePublication, ProjectArchiveReadBudget, ProjectDocument,
};
#[cfg(all(windows, any(test, feature = "validation")))]
use sha2::{Digest, Sha256};
#[cfg(all(windows, any(test, feature = "validation")))]
use std::io::{Read, Seek, SeekFrom};

#[derive(Debug, Clone, PartialEq, Eq)]
enum PersistenceCompletionDisposition {
    Applied,
    AppliedWithRecoveryWarning { reason: String },
    SatisfiedByNewerPublication,
    IgnoredSupersededDestination,
    IgnoredStaleSession,
}

/// Latest actionable failure, kept apart from transient status hints and toasts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SaveRecovery {
    session: AuthoringSessionId,
    pub(crate) autosave: bool,
    pub(crate) category: ProjectPersistenceFailureCategory,
    pub(crate) choose_path: bool,
}

/// Unforgeable receipt for one exact machine-plan Project installation.
///
/// Downstream endurance fixture admission must revalidate this receipt against
/// the live App session. A Project edit, navigation replacement, or Session
/// handoff therefore invalidates the receipt instead of silently qualifying a
/// different author snapshot.
#[cfg(any(test, feature = "validation"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedEnduranceProjectFixture {
    machine_plan_sha256: String,
    project_path: PathBuf,
    project_archive_sha256: String,
    project_id: ProjectId,
    document_revision: u64,
    asset_library_revision: u64,
    root_sequence_id: SequenceId,
    root_sequence_revision: mondrian_core::SequenceRevision,
    authoring_session_id: AuthoringSessionId,
    author_generation: u64,
}

#[cfg(any(test, feature = "validation"))]
impl PreparedEnduranceProjectFixture {
    /// SHA-256 of the exact prepared machine plan that authorized installation.
    pub fn machine_plan_sha256(&self) -> &str {
        &self.machine_plan_sha256
    }

    /// Canonical Project archive path admitted from the machine plan.
    pub fn project_path(&self) -> &Path {
        &self.project_path
    }

    /// Approved Project archive content identity.
    pub fn project_archive_sha256(&self) -> &str {
        &self.project_archive_sha256
    }

    /// Project identity installed into the App session.
    pub const fn project_id(&self) -> ProjectId {
        self.project_id
    }

    /// Exact Project document revision installed from the archive.
    pub const fn document_revision(&self) -> u64 {
        self.document_revision
    }

    /// Exact live Asset Library revision extracted from the archive.
    pub const fn asset_library_revision(&self) -> u64 {
        self.asset_library_revision
    }

    /// Root Sequence selected by the machine plan.
    pub const fn root_sequence_id(&self) -> SequenceId {
        self.root_sequence_id
    }

    /// Exact root Sequence author revision.
    pub const fn root_sequence_revision(&self) -> mondrian_core::SequenceRevision {
        self.root_sequence_revision
    }

    /// Process-local Authoring Session identity that owns the fixture.
    pub const fn authoring_session_id(&self) -> AuthoringSessionId {
        self.authoring_session_id
    }

    /// Author generation at exact installation; later edits invalidate it.
    pub const fn author_generation(&self) -> u64 {
        self.author_generation
    }
}

/// One App-owned handoff; candidates never become a second authoring authority.
pub(super) struct PendingProjectOpen {
    source_session_id: Option<AuthoringSessionId>,
    phase: PendingProjectOpenPhase,
    close_after_cancel: bool,
}

enum PendingProjectOpenPhase {
    Quiescing {
        path: PathBuf,
        ticket: ProjectPersistencePauseTicket,
    },
    Preparing {
        ticket: ProjectOpenTicket,
        handoff: Option<ProjectPersistencePauseToken>,
    },
}

enum ProjectOpenPoll {
    Pending,
    Opened,
    Rejected(String),
    Closed,
    ClosedWithTeardownFailure(String),
    Faulted(String),
}

/// One exact Session's close, ordered through Audio before persistence.
pub(super) struct PendingProjectClose {
    session_id: AuthoringSessionId,
    native_settlement_deadline: Instant,
    phase: PendingProjectClosePhase,
    required_manual_save: Option<ProjectPersistenceRequestId>,
}

#[derive(Clone)]
enum ProjectCloseNativeSettlement {
    Editor(super::native_audio_editor::ProjectNativeEditorClose),
    Author {
        previous_ticket: mondrian_media::AudioPcmSourceCloseTicket,
        poll_queued: bool,
    },
}

enum PendingProjectClosePhase {
    SettlingNative(ProjectCloseNativeSettlement),
    AwaitingAudio(mondrian_media::AudioPcmSourceCloseTicket),
    Quiescing(ProjectPersistencePauseTicket),
}

/// Retained fail-closed authority after Project Session Handoff failure.
pub(super) struct ProjectCloseFault {
    session_id: AuthoringSessionId,
    reason: String,
}

/// Result of one bounded Project-close lifecycle poll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProjectClosePoll {
    /// No asynchronous close operation exists.
    Inactive,
    /// Earlier Audio or persistence work still owns its serial barrier.
    Pending,
    /// The exact Session was quiesced, retired, and removed from AppState.
    Closed,
    /// The Project was closed but Reference Output release was not proven.
    ClosedWithTeardownFailure(String),
    /// Native author obligations remain. The Source and editable Session stay
    /// installed; no persistence pause has been admitted.
    AudioRejected(String),
    /// A required manual save was not durable, so admission was resumed and
    /// the still-open Project may be corrected or retried.
    SaveRejected(String),
    /// Ownership could not be proven; author state is retained fail-closed.
    Faulted(String),
}

fn autosave_archive_leaf(saved_at_unix_ms: u64, generation: u64) -> String {
    format!(
        "project-{saved_at_unix_ms}-g{}-{}.autosave.mdp",
        generation,
        uuid::Uuid::new_v4()
    )
}

pub(crate) struct ConfirmedProjectSaveAs {
    pub(super) target_file: PathBuf,
    publication: ProjectArchivePublication,
}

impl AppState {
    /// Admit Open without doing archive or runtime filesystem work on the UI thread.
    pub(crate) fn request_project_open(&mut self, path: PathBuf) -> anyhow::Result<()> {
        if path.as_os_str().is_empty() {
            anyhow::bail!("项目路径不能为空");
        }
        if self.project_lifecycle_blocks_actions() {
            anyhow::bail!("Project lifecycle already owns an unfinished handoff");
        }
        let source_session_id = self.authoring.as_ref().map(AuthoringSession::session_id);
        let phase = match source_session_id {
            Some(session_id) => {
                let ticket = self.begin_project_lifecycle_pause(session_id)?;
                PendingProjectOpenPhase::Quiescing { path, ticket }
            }
            None => {
                let ticket = self.submit_project_open_preparation(path)?;
                PendingProjectOpenPhase::Preparing { ticket, handoff: None }
            }
        };
        self.pending_project_open = Some(PendingProjectOpen {
            source_session_id,
            phase,
            close_after_cancel: false,
        });
        self.set_status_hint(AppMessage::new("status-open-preparing"), false);
        Ok(())
    }

    fn begin_project_lifecycle_pause(
        &mut self,
        session_id: AuthoringSessionId,
    ) -> anyhow::Result<ProjectPersistencePauseTicket> {
        self.prepare_project_audio_handoff()?;
        self.begin_project_persistence_pause(session_id)
    }

    fn submit_project_open_preparation(
        &mut self,
        path: PathBuf,
    ) -> anyhow::Result<ProjectOpenTicket> {
        let runtime_leases = self.project_open_runtime_leases();
        let protected_libraries = runtime_leases
            .iter()
            .flat_map(|lease| {
                protected_project_library_paths(
                    self.authoring.as_ref().map(AuthoringSession::asset_library),
                    lease.runtime_root(),
                    &self.retired_project_libraries,
                )
            })
            .collect();
        let preparation = ProjectOpenPreparation { path, runtime_leases, protected_libraries };
        self.project_persistence.prepare_open(preparation).map_err(anyhow::Error::msg)
    }

    pub(crate) fn has_pending_project_open(&self) -> bool {
        self.pending_project_open.is_some()
    }

    /// Poll bounded completion delivery; actual Session installation remains here.
    pub(crate) fn poll_project_open(&mut self) -> Option<Result<(), String>> {
        if self
            .pending_project_open
            .as_ref()
            .is_none_or(|pending| pending.close_after_cancel)
        {
            return None;
        }
        match self.poll_pending_project_open() {
            ProjectOpenPoll::Pending => None,
            ProjectOpenPoll::Opened => Some(Ok(())),
            ProjectOpenPoll::Rejected(reason) | ProjectOpenPoll::Faulted(reason) => {
                Some(Err(reason))
            }
            ProjectOpenPoll::Closed => Some(Err("Open was cancelled by Project close".to_owned())),
            ProjectOpenPoll::ClosedWithTeardownFailure(reason) => Some(Err(reason)),
        }
    }

    /// Headless validation waits for the same product intent and exact result;
    /// it may not interpret queue admission as successful Project installation.
    #[cfg(any(test, feature = "validation"))]
    pub(crate) fn wait_for_project_open(&mut self) -> anyhow::Result<()> {
        if !self.has_pending_project_open() {
            anyhow::bail!("no admitted Project open to await");
        }
        let deadline = Instant::now() + Duration::from_secs(300);
        loop {
            if let Some(result) = self.poll_project_open() {
                return result.map_err(anyhow::Error::msg);
            }
            if Instant::now() >= deadline {
                anyhow::bail!("Project open exceeded the validation wait deadline");
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn finish_project_open_error(
        &mut self,
        source_session_id: Option<AuthoringSessionId>,
        mut handoff: Option<ProjectPersistencePauseToken>,
        reason: String,
    ) -> ProjectOpenPoll {
        if let Err(resume_error) = self.resume_project_session_handoff(&mut handoff) {
            let reason = format!("{reason}; failed to resume Project admission: {resume_error}");
            if let Some(session_id) = source_session_id {
                self.retain_project_close_fault(session_id, reason.clone());
            }
            self.set_status_hint(
                AppMessage::new("status-open-failed").with_text("reason", reason.clone()),
                true,
            );
            return ProjectOpenPoll::Faulted(reason);
        }
        self.set_status_hint(
            AppMessage::new("status-open-failed").with_text("reason", reason.clone()),
            true,
        );
        ProjectOpenPoll::Rejected(reason)
    }

    fn finish_cancelled_project_open(
        &mut self,
        mut handoff: Option<ProjectPersistencePauseToken>,
    ) -> ProjectOpenPoll {
        if let Err(error) = self.validate_project_audio_detached() {
            return self.finish_project_open_error(
                self.authoring.as_ref().map(AuthoringSession::session_id),
                handoff,
                error.to_string(),
            );
        }
        if let Err(reason) = self.retire_project_session_handoff(&mut handoff) {
            if let Some(session_id) = self.authoring.as_ref().map(AuthoringSession::session_id) {
                self.retain_project_close_fault(session_id, reason.clone());
            }
            return ProjectOpenPoll::Faulted(reason);
        }
        self.retain_current_project_library_generation();
        match self.finalize_project_close_state() {
            Ok(()) => ProjectOpenPoll::Closed,
            Err(error) => ProjectOpenPoll::ClosedWithTeardownFailure(error.to_string()),
        }
    }

    fn poll_pending_project_open(&mut self) -> ProjectOpenPoll {
        let Some(mut pending) = self.pending_project_open.take() else {
            return ProjectOpenPoll::Rejected("no pending Project open".to_owned());
        };
        if self.authoring.as_ref().map(AuthoringSession::session_id) != pending.source_session_id {
            if let PendingProjectOpenPhase::Quiescing { ticket, .. } = &pending.phase {
                self.project_persistence.poison_pause_ticket(ticket);
            }
            let reason =
                "active Authoring Session changed while Project open was preparing".to_owned();
            if let Some(session_id) = pending.source_session_id {
                self.retain_project_close_fault(session_id, reason.clone());
            }
            self.set_status_hint(
                AppMessage::new("status-open-failed").with_text("reason", reason.clone()),
                true,
            );
            return ProjectOpenPoll::Faulted(reason);
        }
        match pending.phase {
            PendingProjectOpenPhase::Quiescing { path, ticket } => {
                match self.project_persistence.poll_pause_and_quiesce(&ticket) {
                    Ok(None) => {
                        pending.phase = PendingProjectOpenPhase::Quiescing { path, ticket };
                        self.pending_project_open = Some(pending);
                        ProjectOpenPoll::Pending
                    }
                    Ok(Some(token)) => {
                        self.drain_quiesced_project_persistence_completions();
                        if pending.close_after_cancel {
                            return self.finish_cancelled_project_open(Some(token));
                        }
                        match self.submit_project_open_preparation(path) {
                            Ok(ticket) => {
                                pending.phase = PendingProjectOpenPhase::Preparing {
                                    ticket,
                                    handoff: Some(token),
                                };
                                self.pending_project_open = Some(pending);
                                ProjectOpenPoll::Pending
                            }
                            Err(error) => self.finish_project_open_error(
                                pending.source_session_id,
                                Some(token),
                                error.to_string(),
                            ),
                        }
                    }
                    Err(reason) => {
                        if let Some(session_id) = pending.source_session_id {
                            self.retain_project_close_fault(session_id, reason.clone());
                        }
                        self.set_status_hint(
                            AppMessage::new("status-open-failed")
                                .with_text("reason", reason.clone()),
                            true,
                        );
                        ProjectOpenPoll::Faulted(reason)
                    }
                }
            }
            PendingProjectOpenPhase::Preparing { ticket, mut handoff } => {
                match ticket.poll() {
                    Ok(None) => {
                        pending.phase = PendingProjectOpenPhase::Preparing { ticket, handoff };
                        self.pending_project_open = Some(pending);
                        ProjectOpenPoll::Pending
                    }
                    Ok(Some(result)) => {
                        if pending.close_after_cancel {
                            // A completed candidate must be destroyed before the
                            // terminal close receipt is reported, even if cancel
                            // arrived after the worker's last cancellation check.
                            drop(result);
                            return self.finish_cancelled_project_open(handoff);
                        }
                        let result = result.map_err(anyhow::Error::msg).and_then(|candidate| {
                            self.install_prepared_project_open(candidate, &mut handoff)
                        });
                        match result {
                            Ok(()) => {
                                self.set_status_hint(AppMessage::new("status-opened"), false);
                                ProjectOpenPoll::Opened
                            }
                            Err(error) => self.finish_project_open_error(
                                pending.source_session_id,
                                handoff,
                                error.to_string(),
                            ),
                        }
                    }
                    Err(reason) => {
                        self.finish_project_open_error(pending.source_session_id, handoff, reason)
                    }
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn autosave_manifest_path(runtime_root: &Path) -> PathBuf {
        recovery_manifest_path(runtime_root)
    }

    fn claim_or_reuse_project_runtime(
        &mut self,
        project_file: &Path,
        project_id: ProjectId,
    ) -> Result<Arc<ProjectRuntimeLease>, String> {
        collect_retired_project_libraries(&mut self.retired_project_libraries);
        claim_or_reuse_runtime(
            &self.project_open_runtime_leases(),
            project_file,
            project_id,
        )
    }

    fn project_open_runtime_leases(&self) -> Vec<Arc<ProjectRuntimeLease>> {
        self.project_runtime_lease
            .iter()
            .cloned()
            .chain(super::project_library_generation::retained_runtime_leases(
                &self.retired_project_libraries,
            ))
            .collect()
    }

    fn lease_or_reuse_existing_runtime(
        &mut self,
        runtime_root: &Path,
        project_id: ProjectId,
        publication_target: &Path,
    ) -> Result<Arc<ProjectRuntimeLease>, String> {
        if let Some(lease) = self.project_runtime_lease.as_ref().filter(|lease| {
            lease.runtime_root() == runtime_root && lease.project_id() == project_id
        }) {
            lease.validate()?;
            lease.retain_publication_target(publication_target)?;
            return Ok(Arc::clone(lease));
        }
        collect_retired_project_libraries(&mut self.retired_project_libraries);
        if let Some(lease) = retained_project_runtime_lease(
            &self.retired_project_libraries,
            project_id,
            Some(runtime_root),
        ) {
            lease.validate()?;
            lease.retain_publication_target(publication_target)?;
            return Ok(lease);
        }
        let shared_logical_authority = self
            .project_runtime_lease
            .as_ref()
            .filter(|lease| lease.project_id() == project_id)
            .map(Arc::clone)
            .or_else(|| {
                retained_project_runtime_lease(&self.retired_project_libraries, project_id, None)
            });
        match shared_logical_authority {
            Some(authority) => lease_existing_project_runtime_sharing_logical_authority(
                runtime_root,
                project_id,
                publication_target,
                &authority,
            ),
            None => lease_existing_project_runtime(runtime_root, project_id, publication_target),
        }
    }

    fn ensure_open_project_runtime_lease(&mut self) -> anyhow::Result<Arc<ProjectRuntimeLease>> {
        let (runtime_root, project_id, project_file) = {
            let session =
                self.authoring.as_ref().ok_or_else(|| anyhow::anyhow!("当前没有打开的项目"))?;
            (
                session.runtime_root().to_path_buf(),
                session.project_id(),
                session.project_file().to_path_buf(),
            )
        };
        let lease = self
            .lease_or_reuse_existing_runtime(&runtime_root, project_id, &project_file)
            .map_err(anyhow::Error::msg)?;
        self.project_runtime_lease = Some(Arc::clone(&lease));
        Ok(lease)
    }

    fn prepare_project_library_generation(
        &mut self,
        runtime_lease: Arc<ProjectRuntimeLease>,
    ) -> anyhow::Result<ProjectLibraryGenerationCandidate> {
        collect_retired_project_libraries(&mut self.retired_project_libraries);
        let protected = protected_project_library_paths(
            self.authoring.as_ref().map(AuthoringSession::asset_library),
            runtime_lease.runtime_root(),
            &self.retired_project_libraries,
        );
        sweep_orphaned_project_libraries(&runtime_lease, protected).map_err(anyhow::Error::msg)?;
        ProjectLibraryGenerationCandidate::create(runtime_lease).map_err(anyhow::Error::msg)
    }

    fn retain_current_project_library_generation(&mut self) {
        let Some(session) = self.authoring.as_ref() else {
            return;
        };
        let Some(runtime_lease) = self.project_runtime_lease.as_ref() else {
            return;
        };
        if runtime_lease.runtime_root() != session.runtime_root()
            || runtime_lease.project_id() != session.project_id()
        {
            return;
        }
        if let Some(retired) = RetiredProjectLibraryGeneration::capture(
            Arc::clone(runtime_lease),
            session.asset_library(),
        ) {
            self.retired_project_libraries.push(retired);
        }
    }

    fn retire_uninstalled_project_session(
        &mut self,
        session: AuthoringSession,
        runtime_lease: Arc<ProjectRuntimeLease>,
    ) -> Result<(), String> {
        let session_id = session.session_id();
        let admission_result = self
            .project_persistence
            .pause_and_quiesce(session_id)
            .and_then(|token| self.project_persistence.retire(token));
        let retired =
            RetiredProjectLibraryGeneration::capture(runtime_lease, session.asset_library());
        drop(session);
        if let Some(retired) = retired {
            self.retired_project_libraries.push(retired);
        }
        collect_retired_project_libraries(&mut self.retired_project_libraries);
        admission_result
    }

    fn discard_prepared_project_session_after_error(
        &mut self,
        session: AuthoringSession,
        runtime_lease: Arc<ProjectRuntimeLease>,
        error: anyhow::Error,
    ) -> anyhow::Error {
        match self.retire_uninstalled_project_session(session, runtime_lease) {
            Ok(()) => error,
            Err(cleanup_error) => anyhow::anyhow!(
                "{error:#}; additionally failed to retire the prepared Project persistence generation: {cleanup_error}"
            ),
        }
    }

    fn begin_project_session_handoff(
        &mut self,
    ) -> anyhow::Result<Option<ProjectPersistencePauseToken>> {
        if self.project_lifecycle_blocks_actions() {
            anyhow::bail!("Project lifecycle already owns an unfinished handoff");
        }
        let Some(session_id) = self.authoring.as_ref().map(AuthoringSession::session_id) else {
            return Ok(None);
        };
        let token = self
            .project_persistence
            .pause_and_quiesce(session_id)
            .map_err(anyhow::Error::msg)?;
        self.drain_quiesced_project_persistence_completions();
        Ok(Some(token))
    }

    fn drain_quiesced_project_persistence_completions(&mut self) {
        loop {
            let completions = self.project_persistence.poll_completions();
            if completions.is_empty() {
                break;
            }
            for completion in completions {
                if let Err(error) = self.apply_persistence_completion(completion) {
                    self.set_status_hint(
                        AppMessage::new("status-persistence-failed")
                            .with_text("error", error.to_string()),
                        true,
                    );
                }
            }
        }
    }

    fn resume_project_session_handoff(
        &mut self,
        handoff: &mut Option<ProjectPersistencePauseToken>,
    ) -> Result<(), String> {
        let Some(token) = handoff.take() else {
            return Ok(());
        };
        self.project_persistence.resume(token)
    }

    fn retire_project_session_handoff(
        &mut self,
        handoff: &mut Option<ProjectPersistencePauseToken>,
    ) -> Result<(), String> {
        let Some(token) = handoff.as_ref().copied() else {
            return Ok(());
        };
        self.project_persistence.retire(token)?;
        *handoff = None;
        Ok(())
    }

    fn resume_handoff_after_error(
        &mut self,
        mut handoff: Option<ProjectPersistencePauseToken>,
        error: anyhow::Error,
    ) -> anyhow::Error {
        match self.resume_project_session_handoff(&mut handoff) {
            Ok(()) => error,
            Err(resume_error) => anyhow::anyhow!(
                "{error:#}; additionally failed to resume the previous Project persistence generation: {resume_error}"
            ),
        }
    }

    /// Start closing the current Project without waiting for durable work on
    /// the caller's thread.
    ///
    /// `Ok(false)` means no Project was open. Once admitted, the exact
    /// Authoring Session remains installed only as a read-only projection
    /// source until [`Self::poll_project_close`] observes the FIFO barrier.
    pub fn begin_project_close(&mut self) -> anyhow::Result<bool> {
        self.begin_project_close_with_requirement(None)
    }

    /// Start Project close and require one exact already-admitted manual save
    /// to become the applied durable baseline before the Session may retire.
    pub(crate) fn begin_project_close_after_save(
        &mut self,
        request_id: ProjectPersistenceRequestId,
    ) -> anyhow::Result<bool> {
        self.begin_project_close_with_requirement(Some(request_id))
    }

    fn begin_project_close_with_requirement(
        &mut self,
        required_manual_save: Option<ProjectPersistenceRequestId>,
    ) -> anyhow::Result<bool> {
        if let Some(fault) = &self.project_close_fault {
            anyhow::bail!(
                "Project lifecycle is fail-closed after an earlier persistence handoff failure: {}",
                fault.reason
            );
        }
        if self.pending_project_close.is_some() {
            anyhow::bail!("Project close is already waiting for lifecycle quiescence");
        }
        if let Some(pending) = &mut self.pending_project_open {
            if required_manual_save.is_some() {
                anyhow::bail!("Save-before-close cannot replace a pending Open handoff");
            }
            pending.close_after_cancel = true;
            if let PendingProjectOpenPhase::Preparing { ticket, .. } = &pending.phase {
                ticket.cancel();
            }
            self.set_status_hint(AppMessage::new("status-open-cancel-closing"), false);
            return Ok(true);
        }
        let Some(session_id) = self.authoring.as_ref().map(AuthoringSession::session_id) else {
            return Ok(false);
        };
        let native_settlement_deadline = Instant::now() + std::time::Duration::from_secs(5);
        let phase = if let Some(editor) = self.begin_project_native_editor_close()? {
            PendingProjectClosePhase::SettlingNative(ProjectCloseNativeSettlement::Editor(editor))
        } else {
            self.begin_project_close_audio_phase(session_id)?
        };
        self.pending_project_close = Some(PendingProjectClose {
            session_id,
            native_settlement_deadline,
            phase,
            required_manual_save,
        });
        self.set_status_hint(AppMessage::new("status-closing"), false);
        Ok(true)
    }

    fn begin_project_close_audio_phase(
        &mut self,
        session_id: AuthoringSessionId,
    ) -> anyhow::Result<PendingProjectClosePhase> {
        Ok(match self.begin_project_audio_close()? {
            Some(ticket) => PendingProjectClosePhase::AwaitingAudio(ticket),
            None => PendingProjectClosePhase::Quiescing(
                self.begin_project_persistence_pause(session_id)?,
            ),
        })
    }

    fn begin_project_persistence_pause(
        &mut self,
        session_id: AuthoringSessionId,
    ) -> anyhow::Result<ProjectPersistencePauseTicket> {
        self.project_persistence.begin_pause_and_quiesce(session_id).map_err(|reason| {
            self.retain_project_close_fault(session_id, reason.clone());
            anyhow::Error::msg(reason)
        })
    }

    pub(super) fn project_close_awaiting_audio(&self) -> bool {
        self.pending_project_close.as_ref().is_some_and(|pending| {
            matches!(
                pending.phase,
                PendingProjectClosePhase::SettlingNative(_)
                    | PendingProjectClosePhase::AwaitingAudio(_)
            )
        })
    }

    #[cfg(test)]
    pub(super) fn project_audio_close_status_for_test(
        &self,
    ) -> Option<
        Result<mondrian_media::AudioPcmSourceCloseStatus<'_>, mondrian_media::AudioPlaybackError>,
    > {
        let PendingProjectClosePhase::AwaitingAudio(ticket) =
            &self.pending_project_close.as_ref()?.phase
        else {
            return None;
        };
        Some(self.audio_playback.source_close_status(ticket))
    }

    fn reject_project_audio_close(
        &mut self,
        session_id: AuthoringSessionId,
        ticket: &mondrian_media::AudioPcmSourceCloseTicket,
        reason: String,
    ) -> ProjectClosePoll {
        if let Err(error) = self.audio_playback.cancel_source_close(ticket) {
            let reason = format!("{reason}; failed to cancel audio close admission: {error}");
            self.retain_project_close_fault(session_id, reason.clone());
            self.set_status_hint(
                AppMessage::new("status-close-failed").with_text("reason", reason.clone()),
                true,
            );
            return ProjectClosePoll::Faulted(reason);
        }
        if !self.project_audio_source_is_current() {
            let reason = format!(
                "{reason}; original audio Source ownership could not be proven during close admission"
            );
            self.retain_project_close_fault(session_id, reason.clone());
            self.set_status_hint(
                AppMessage::new("status-close-failed").with_text("reason", reason.clone()),
                true,
            );
            return ProjectClosePoll::Faulted(reason);
        }
        self.set_status_hint(
            AppMessage::new("status-close-failed").with_text("reason", reason.clone()),
            true,
        );
        ProjectClosePoll::AudioRejected(reason)
    }

    /// Synchronous callers drive the same admitted operation and one absolute
    /// deadline, rather than starting a second persistence wait after Audio.
    pub(super) fn close_project_until(&mut self, deadline: Instant) -> anyhow::Result<()> {
        if !self.begin_project_close()? {
            anyhow::bail!("no Project was open for close");
        }
        loop {
            match self.poll_project_close() {
                ProjectClosePoll::Pending if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                ProjectClosePoll::Pending => {
                    // Preserve the admitted ticket/Session for bounded cleanup;
                    // a caller timeout never certifies ownership retirement.
                    anyhow::bail!("Project close exceeded its shared handoff deadline");
                }
                ProjectClosePoll::Closed => return Ok(()),
                ProjectClosePoll::Inactive => {
                    anyhow::bail!("Project close became inactive before completion")
                }
                ProjectClosePoll::AudioRejected(reason)
                | ProjectClosePoll::SaveRejected(reason)
                | ProjectClosePoll::Faulted(reason)
                | ProjectClosePoll::ClosedWithTeardownFailure(reason) => anyhow::bail!(reason),
            }
        }
    }

    /// Whether the current Project is frozen behind an Open/Close handoff
    /// or a fail-closed ownership fault.
    pub fn project_lifecycle_blocks_actions(&self) -> bool {
        self.pending_project_open.is_some()
            || self.pending_project_close.is_some()
            || self.project_close_fault.is_some()
    }

    /// Whether a failed handoff awaits an explicit user-authorized detach.
    pub(crate) fn has_project_close_fault(&self) -> bool {
        self.project_close_fault.is_some()
    }

    /// Abandon a failed Project handoff without claiming persistence quiescence.
    ///
    /// The worker retains its own payload/lease ownership. Retiring admission
    /// makes every eventual completion stale before author state is removed.
    pub(crate) fn force_close_project_after_fault(&mut self) -> anyhow::Result<()> {
        let fault = self
            .project_close_fault
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Project close has no retained lifecycle fault"))?;
        if self.authoring.as_ref().map(AuthoringSession::session_id) != Some(fault.session_id) {
            anyhow::bail!("failed Project close authority belongs to another Authoring Session");
        }
        self.prepare_project_audio_handoff()?;
        let fault = self.project_close_fault.take().expect("validated lifecycle fault");
        if let Err(reason) = self.project_persistence.abandon_session(fault.session_id) {
            self.project_close_fault = Some(fault);
            anyhow::bail!(reason);
        }
        self.retain_current_project_library_generation();
        self.finalize_project_close_state()
            .map_err(|error| anyhow::anyhow!(error.to_string()))
    }

    fn retain_project_close_fault(&mut self, session_id: AuthoringSessionId, reason: String) {
        self.project_persistence.poison_session_after_lifecycle_failure(session_id);
        self.project_close_fault = Some(ProjectCloseFault { session_id, reason });
    }

    /// Poll the asynchronous Project-close handoff once without blocking.
    pub(crate) fn poll_project_close(&mut self) -> ProjectClosePoll {
        if self
            .pending_project_open
            .as_ref()
            .is_some_and(|pending| pending.close_after_cancel)
        {
            return match self.poll_pending_project_open() {
                ProjectOpenPoll::Pending => ProjectClosePoll::Pending,
                ProjectOpenPoll::Closed => ProjectClosePoll::Closed,
                ProjectOpenPoll::ClosedWithTeardownFailure(reason) => {
                    ProjectClosePoll::ClosedWithTeardownFailure(reason)
                }
                ProjectOpenPoll::Faulted(reason) => ProjectClosePoll::Faulted(reason),
                ProjectOpenPoll::Opened => ProjectClosePoll::Faulted(
                    "cancelled Open unexpectedly installed a Session".to_owned(),
                ),
                ProjectOpenPoll::Rejected(reason) => ProjectClosePoll::SaveRejected(reason),
            };
        }
        let Some(mut pending) = self.pending_project_close.take() else {
            return ProjectClosePoll::Inactive;
        };
        if self.authoring.as_ref().map(AuthoringSession::session_id) != Some(pending.session_id) {
            let mut reason =
                "active Authoring Session changed while Project close was quiescing".to_owned();
            match &pending.phase {
                PendingProjectClosePhase::SettlingNative(_) => {}
                PendingProjectClosePhase::Quiescing(ticket) => {
                    self.project_persistence.poison_pause_ticket(ticket)
                }
                PendingProjectClosePhase::AwaitingAudio(ticket) => {
                    if let Err(error) = self.audio_playback.cancel_source_close(ticket) {
                        reason.push_str(&format!(
                            "; failed to cancel old audio close admission: {error}"
                        ));
                    }
                }
            }
            self.retain_project_close_fault(pending.session_id, reason.clone());
            self.set_status_hint(
                AppMessage::new("status-close-failed").with_text("reason", reason.clone()),
                true,
            );
            return ProjectClosePoll::Faulted(reason);
        }

        if let PendingProjectClosePhase::SettlingNative(settlement) = &pending.phase {
            // Retain the lifecycle gate during the ordinary native author
            // transaction. The phase remains owned by this one Close.
            let mut settlement = settlement.clone();
            self.pending_project_close = Some(pending);
            let settled = match &mut settlement {
                ProjectCloseNativeSettlement::Editor(editor) => {
                    self.poll_native_editor_before_project_close(editor)
                }
                ProjectCloseNativeSettlement::Author { previous_ticket, poll_queued } => {
                    self.poll_project_close_author_drain(previous_ticket, poll_queued)
                }
            };
            pending = self.pending_project_close.take().expect("native settlement phase");
            let failure = match settled {
                Ok(true) => match self.begin_project_close_audio_phase(pending.session_id) {
                    Ok(phase) => {
                        pending.phase = phase;
                        self.pending_project_close = Some(pending);
                        return ProjectClosePoll::Pending;
                    }
                    Err(error) => error.to_string(),
                },
                Ok(false) if Instant::now() < pending.native_settlement_deadline => {
                    pending.phase = PendingProjectClosePhase::SettlingNative(settlement);
                    self.pending_project_close = Some(pending);
                    return ProjectClosePoll::Pending;
                }
                Ok(false) => {
                    "Native editor or final author work did not settle before Project close".into()
                }
                Err(error) => error.to_string(),
            };
            self.set_status_hint(
                AppMessage::new("status-close-failed").with_text("reason", failure.clone()),
                true,
            );
            return if self.project_close_fault.is_some() {
                ProjectClosePoll::Faulted(failure)
            } else {
                ProjectClosePoll::AudioRejected(failure)
            };
        }

        if let PendingProjectClosePhase::AwaitingAudio(ticket) = &pending.phase {
            if let Err(error) = self.poll_project_audio_close_queue() {
                return self.reject_project_audio_close(
                    pending.session_id,
                    ticket,
                    error.to_string(),
                );
            }
            match self.audio_playback.source_close_status(ticket) {
                Ok(mondrian_media::AudioPcmSourceCloseStatus::Pending) => {
                    self.pending_project_close = Some(pending);
                    return ProjectClosePoll::Pending;
                }
                Ok(mondrian_media::AudioPcmSourceCloseStatus::PendingCallbacks) => {
                    let reason =
                        "Native author callbacks did not settle before Project close".to_owned();
                    if Instant::now() >= pending.native_settlement_deadline {
                        return self.reject_project_audio_close(pending.session_id, ticket, reason);
                    }
                    let previous_ticket = ticket.clone();
                    if let Err(error) = self.audio_playback.cancel_source_close(ticket) {
                        let reason =
                            format!("failed to release close admission for author drain: {error}");
                        self.retain_project_close_fault(pending.session_id, reason.clone());
                        self.set_status_hint(
                            AppMessage::new("status-close-failed")
                                .with_text("reason", reason.clone()),
                            true,
                        );
                        return ProjectClosePoll::Faulted(reason);
                    }
                    pending.phase = PendingProjectClosePhase::SettlingNative(
                        ProjectCloseNativeSettlement::Author {
                            previous_ticket,
                            poll_queued: false,
                        },
                    );
                    self.pending_project_close = Some(pending);
                    return ProjectClosePoll::Pending;
                }
                Ok(mondrian_media::AudioPcmSourceCloseStatus::Refused(error)) => {
                    let reason = error.to_string();
                    return self.reject_project_audio_close(pending.session_id, ticket, reason);
                }
                Ok(mondrian_media::AudioPcmSourceCloseStatus::Closed) => {}
                Err(error) => {
                    return self.reject_project_audio_close(
                        pending.session_id,
                        ticket,
                        error.to_string(),
                    );
                }
            }
            if let Err(error) = self.finish_project_audio_close(ticket) {
                return self.reject_project_audio_close(
                    pending.session_id,
                    ticket,
                    error.to_string(),
                );
            }
            let ticket = match self.begin_project_persistence_pause(pending.session_id) {
                Ok(ticket) => ticket,
                Err(error) => return ProjectClosePoll::Faulted(error.to_string()),
            };
            pending.phase = PendingProjectClosePhase::Quiescing(ticket);
        }
        let PendingProjectClosePhase::Quiescing(ticket) = &pending.phase else {
            unreachable!("audio close completed before persistence admission")
        };
        match self.project_persistence.poll_pause_and_quiesce(ticket) {
            Ok(None) => {
                self.pending_project_close = Some(pending);
                ProjectClosePoll::Pending
            }
            Ok(Some(token)) => {
                // The barrier proves all earlier requests have destroyed their
                // heavy payloads and queued any scalar completion. Apply those
                // completions while the exact Session generation is still the
                // current authority, then retire it permanently.
                self.drain_quiesced_project_persistence_completions();
                if let Some(required_request) = pending.required_manual_save {
                    let save_is_durable =
                        self.manual_project_file_applied_request.as_ref().is_some_and(
                            |(_, applied_request)| *applied_request == required_request,
                        ) && self.authoring.as_ref().is_some_and(|session| !session.is_dirty());
                    if !save_is_durable {
                        let reason = format!(
                            "required manual save request {} did not establish the durable baseline; Project remains open",
                            required_request.get()
                        );
                        if let Err(resume_error) = self.project_persistence.resume(token) {
                            let combined = format!(
                                "{reason}; additionally failed to resume persistence admission: {resume_error}"
                            );
                            self.retain_project_close_fault(pending.session_id, combined.clone());
                            self.set_status_hint(
                                AppMessage::new("status-close-failed")
                                    .with_text("reason", combined.to_string()),
                                true,
                            );
                            return ProjectClosePoll::Faulted(combined);
                        }
                        self.set_status_hint(
                            AppMessage::new("status-close-save-canceled")
                                .with_text("reason", reason.clone()),
                            true,
                        );
                        return ProjectClosePoll::SaveRejected(reason);
                    }
                }
                if let Err(reason) = self.project_persistence.retire(token) {
                    self.retain_project_close_fault(pending.session_id, reason.clone());
                    self.set_status_hint(
                        AppMessage::new("status-close-failed").with_text("reason", reason.clone()),
                        true,
                    );
                    return ProjectClosePoll::Faulted(reason);
                }
                self.retain_current_project_library_generation();
                match self.finalize_project_close_state() {
                    Ok(()) => ProjectClosePoll::Closed,
                    Err(error) => ProjectClosePoll::ClosedWithTeardownFailure(error.to_string()),
                }
            }
            Err(reason) => {
                self.retain_project_close_fault(pending.session_id, reason.clone());
                self.set_status_hint(
                    AppMessage::new("status-close-failed").with_text("reason", reason.clone()),
                    true,
                );
                ProjectClosePoll::Faulted(reason)
            }
        }
    }

    pub(super) fn collect_released_project_libraries(&mut self) {
        collect_retired_project_libraries(&mut self.retired_project_libraries);
    }

    #[cfg(test)]
    pub(crate) fn test_fail_next_save(&mut self, kind: std::io::ErrorKind) {
        self.project_persistence.fail_next_worker_io_for_test(kind);
    }

    #[cfg(test)]
    pub(crate) fn test_poison_project_persistence_admission(&mut self) {
        let session_id = self
            .authoring
            .as_ref()
            .expect("test requires an open Authoring Session")
            .session_id();
        self.project_persistence.poison_session_admission_for_test(session_id);
    }

    pub fn open_project_from_autosave_snapshot(
        &mut self,
        candidate: CrashRecoveryCandidate,
    ) -> anyhow::Result<()> {
        let mut handoff = self.begin_project_session_handoff()?;
        let result = self.open_project_from_autosave_snapshot_in_handoff(candidate, &mut handoff);
        match result {
            Ok(()) => Ok(()),
            Err(error) => Err(self.resume_handoff_after_error(handoff, error)),
        }
    }

    fn open_project_from_autosave_snapshot_in_handoff(
        &mut self,
        candidate: CrashRecoveryCandidate,
        handoff: &mut Option<ProjectPersistencePauseToken>,
    ) -> anyhow::Result<()> {
        if !candidate.autosave_file.exists() {
            anyhow::bail!("未找到自动保存文件：{}", candidate.autosave_file.display());
        }
        let selection = preflight_recovery_selection(&candidate).map_err(anyhow::Error::msg)?;
        let runtime_lease = self
            .lease_or_reuse_existing_runtime(
                &selection.runtime_root,
                selection.project_id,
                &candidate.project_file,
            )
            .map_err(anyhow::Error::msg)?;
        let cleanup =
            cleanup_recovery_runtime_artifacts(&runtime_lease).map_err(anyhow::Error::msg)?;
        if cleanup.removed_staging_count > 0 || cleanup.removed_unreferenced_snapshot_count > 0 {
            tracing::info!(
                runtime_root = %runtime_lease.runtime_root().display(),
                removed_staging = cleanup.removed_staging_count,
                removed_unreferenced_snapshots = cleanup.removed_unreferenced_snapshot_count,
                "removed abandoned Project recovery artifacts"
            );
        }

        let staged = runtime_lease.runtime_root().join(format!(
            ".recovery-open-{}.staging.mdp",
            uuid::Uuid::new_v4()
        ));
        let mut verified_archive =
            copy_recovery_selection_under_lease(&selection, &runtime_lease, &staged)
                .map_err(anyhow::Error::msg)?;
        let prepared = PreparedProjectArchive::from_open_file(
            verified_archive.file_mut().map_err(anyhow::Error::msg)?,
            ProjectArchiveReadBudget::default(),
        )?;
        self.open_prepared_project_archive_in_runtime(
            candidate.project_file,
            prepared,
            ProjectArchiveInstallPolicy::RecoveredProduct,
            None,
            runtime_lease,
            handoff,
        )?;

        // A recovered snapshot is intentionally dirty until the user explicitly
        // saves it. Keep all recovery points until that durable save succeeds.
        Ok(())
    }

    pub fn has_open_project(&self) -> bool {
        self.authoring.is_some()
    }

    /// Whether the open authoring Session has been durably published at least once.
    pub fn has_saved_project(&self) -> bool {
        self.authoring.as_ref().is_some_and(AuthoringSession::has_durable_baseline)
    }

    pub(crate) fn has_unsaved_project_changes(&self) -> bool {
        self.authoring.as_ref().is_some_and(AuthoringSession::is_dirty)
    }

    fn open_project_archive(
        &mut self,
        project_file: PathBuf,
        archive_file: &Path,
        handoff: &mut Option<ProjectPersistencePauseToken>,
    ) -> anyhow::Result<()> {
        let mut archive_handle = fs::File::open(archive_file)?;
        self.open_project_archive_from_open_file(
            project_file,
            &mut archive_handle,
            ProjectArchiveInstallPolicy::CanonicalProduct,
            None,
            handoff,
        )
    }

    fn open_project_archive_from_open_file(
        &mut self,
        project_file: PathBuf,
        archive_handle: &mut fs::File,
        install_policy: ProjectArchiveInstallPolicy,
        package_bindings: Option<&std::collections::BTreeMap<mondrian_core::NativePath, PathBuf>>,
        handoff: &mut Option<ProjectPersistencePauseToken>,
    ) -> anyhow::Result<()> {
        let prepared = PreparedProjectArchive::from_open_file(
            archive_handle,
            ProjectArchiveReadBudget::default(),
        )?;
        if self.active_sequence().is_some() {
            self.stop().map_err(|error| anyhow::anyhow!(error.to_string()))?;
        }
        let runtime_lease = self
            .claim_or_reuse_project_runtime(&project_file, prepared.project_id())
            .map_err(anyhow::Error::msg)?;
        let cleanup =
            cleanup_recovery_runtime_artifacts(&runtime_lease).map_err(anyhow::Error::msg)?;
        if cleanup.removed_staging_count > 0 || cleanup.removed_unreferenced_snapshot_count > 0 {
            tracing::info!(
                runtime_root = %runtime_lease.runtime_root().display(),
                removed_staging = cleanup.removed_staging_count,
                removed_unreferenced_snapshots = cleanup.removed_unreferenced_snapshot_count,
                "removed abandoned Project recovery artifacts"
            );
        }
        self.open_prepared_project_archive_in_runtime(
            project_file,
            prepared,
            install_policy,
            package_bindings,
            runtime_lease,
            handoff,
        )
    }

    fn open_prepared_project_archive_in_runtime(
        &mut self,
        project_file: PathBuf,
        prepared: PreparedProjectArchive<'_>,
        install_policy: ProjectArchiveInstallPolicy,
        package_bindings: Option<&std::collections::BTreeMap<mondrian_core::NativePath, PathBuf>>,
        runtime_lease: Arc<ProjectRuntimeLease>,
        handoff: &mut Option<ProjectPersistencePauseToken>,
    ) -> anyhow::Result<()> {
        let library_generation =
            self.prepare_project_library_generation(Arc::clone(&runtime_lease))?;
        let candidate = PreparedProductProjectOpen::prepare(
            project_file,
            prepared,
            install_policy,
            package_bindings,
            runtime_lease,
            library_generation,
        )?;
        self.install_prepared_project_open(candidate, handoff)
    }

    fn install_prepared_project_open(
        &mut self,
        candidate: PreparedProductProjectOpen,
        handoff: &mut Option<ProjectPersistencePauseToken>,
    ) -> anyhow::Result<()> {
        let install_policy = candidate.install_policy;
        let project_file = candidate.project_file.clone();
        let runtime_root = candidate.runtime_lease.runtime_root().to_path_buf();
        let loaded = candidate.loaded;
        // Keep candidate rollback ownership until Session construction and the
        // exact old persistence generation's retirement have both succeeded.
        let asset_library = Arc::clone(&candidate.asset_library);
        let session = if install_policy.opens_canonical_project() {
            AuthoringSession::open_saved(
                loaded.document,
                project_file.clone(),
                runtime_root.clone(),
                asset_library,
            )
        } else {
            AuthoringSession::new_unsaved(
                loaded.document,
                project_file.clone(),
                runtime_root.clone(),
                asset_library,
            )
        }
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
        let portable_destination =
            if matches!(install_policy, ProjectArchiveInstallPolicy::PortableImport) {
                Some(
                    ManualProjectFileDestination::initial_create(
                        session.session_id(),
                        project_file.clone(),
                    )
                    .map_err(anyhow::Error::msg)?,
                )
            } else {
                None
            };
        let project_id = session.project_id();
        self.retire_project_session_handoff(handoff).map_err(anyhow::Error::msg)?;
        self.retain_current_project_library_generation();
        self.clear_timeline_targeting();
        // Commit filesystem ownership before the live Arc escapes into App
        // state. A panic after this point can leave only an owner-recognized
        // orphan for the next sweep; it can never delete an installed SQLite
        // directory out from under a live Session.
        candidate.library_generation.commit();
        self.source_monitor = None;
        self.authoring = Some(session);
        self.gallery_comparison = None;
        self.audio_monitoring.reset();
        self.synchronize_audio_idle_warmup_binding();
        self.project_runtime_lease = Some(candidate.runtime_lease);
        self.manual_project_file_destination = portable_destination;
        self.manual_project_file_applied_request = None;
        self.autosave_in_flight_request = None;
        self.visual_tracking.cancel_all();
        self.clip_analysis.cancel_all();
        self.proxy_generation.bind_project(Some(project_id));
        self.media_import.bind_project(Some(project_id));
        self.media_import_batches.clear();
        self.pending_timeline_file_drops.clear();
        self.media_asset_mutations.bind_project(Some(project_id));
        self.settle_preview_access_source();
        self.dragging_asset = None;
        if install_policy.repairs_minimum_tracks() {
            self.ensure_minimum_tracks();
        }
        Ok(())
    }

    /// Install the exact Project fixture bound by a commercial endurance machine plan.
    ///
    /// The archive namespace is resolved once. Its retained file object is
    /// hashed, rewound, parsed, and extracted without reopening the path.
    /// Unlike ordinary product open, this path never repairs author state.
    #[cfg(any(test, feature = "validation"))]
    pub fn open_endurance_project_fixture(
        &mut self,
        machine_plan: &PreparedCommercialEnduranceMachinePlan,
    ) -> anyhow::Result<PreparedEnduranceProjectFixture> {
        let project = &machine_plan.plan().project;
        self.open_endurance_project_fixture_binding(&project.project, project.sequence_id)?;
        let session = self
            .authoring
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("exact endurance Project install created no Session"))?;
        let sequence = session.active_sequence().ok_or_else(|| {
            anyhow::anyhow!("exact endurance Project install created no active Sequence")
        })?;
        Ok(PreparedEnduranceProjectFixture {
            machine_plan_sha256: machine_plan.sha256().to_owned(),
            project_path: session.project_file().to_path_buf(),
            project_archive_sha256: project.project.sha256.clone(),
            project_id: session.project_id(),
            document_revision: session.document().document_revision,
            asset_library_revision: session.asset_library().database_revision()?,
            root_sequence_id: sequence.id,
            root_sequence_revision: sequence.revision,
            authoring_session_id: session.session_id(),
            author_generation: session.author_generation().get(),
        })
    }

    #[cfg(any(test, feature = "validation"))]
    fn open_endurance_project_fixture_binding(
        &mut self,
        binding: &EnduranceMachineFileBinding,
        expected_sequence_id: SequenceId,
    ) -> anyhow::Result<()> {
        #[cfg(not(windows))]
        {
            let _ = (binding, expected_sequence_id);
            anyhow::bail!(
                "exact endurance Project install requires a qualified native immutable-object Adapter on this platform"
            );
        }

        #[cfg(windows)]
        {
            if !binding.path.is_absolute()
                || binding.path.components().any(|component| {
                    matches!(
                        component,
                        std::path::Component::CurDir | std::path::Component::ParentDir
                    )
                })
                || binding.sha256.len() != 64
                || !binding
                    .sha256
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
            {
                anyhow::bail!("endurance Project binding is not canonical");
            }

            let mut handoff = self.begin_project_session_handoff()?;
            let result = (|| {
                let link = fs::symlink_metadata(&binding.path)?;
                if link.file_type().is_symlink() || !link.file_type().is_file() {
                    anyhow::bail!("endurance Project binding is not a direct regular file");
                }
                let canonical = mondrian_assets::canonical_native_path(&binding.path)?;
                if canonical != binding.path {
                    anyhow::bail!("endurance Project path is not canonical");
                }
                let mut archive_handle = open_endurance_project_read_handle(&canonical)?;
                let observed_sha256 = hash_endurance_project_open_file(&mut archive_handle)?;
                if observed_sha256 != binding.sha256 {
                    anyhow::bail!("endurance Project archive differs from its machine-plan digest");
                }
                self.open_project_archive_from_open_file(
                    canonical,
                    &mut archive_handle,
                    ProjectArchiveInstallPolicy::ExactEnduranceFixture { expected_sequence_id },
                    None,
                    &mut handoff,
                )
            })();
            match result {
                Ok(()) => Ok(()),
                Err(error) => Err(self.resume_handoff_after_error(handoff, error)),
            }
        }
    }

    pub fn open_project_file(&mut self, project_file: PathBuf) -> anyhow::Result<()> {
        let mut handoff = self.begin_project_session_handoff()?;
        let result =
            self.open_project_archive(project_file.clone(), project_file.as_path(), &mut handoff);
        match result {
            Ok(()) => Ok(()),
            Err(error) => Err(self.resume_handoff_after_error(handoff, error)),
        }
    }

    /// Open a verified portable package as an unsaved editable Project.
    ///
    /// The first Save creates a sibling `.mdp` and never overwrites the package.
    pub fn open_portable_project_package(&mut self, package_root: PathBuf) -> anyhow::Result<()> {
        let manifest = super::project_packaging::verify_portable_project_package(&package_root)?;
        let package_root = mondrian_assets::canonical_native_path(&package_root)?;
        let bindings = super::project_packaging::package_source_bindings(&package_root, &manifest)?;
        let project_file = available_package_import_destination(&package_root)?;
        let mut handoff = self.begin_project_session_handoff()?;
        let result = (|| {
            let mut archive = fs::File::open(package_root.join("project.mdp"))?;
            self.open_project_archive_from_open_file(
                project_file,
                &mut archive,
                ProjectArchiveInstallPolicy::PortableImport,
                Some(&bindings),
                &mut handoff,
            )
        })();
        match result {
            Ok(()) => Ok(()),
            Err(error) => Err(self.resume_handoff_after_error(handoff, error)),
        }
    }

    pub(crate) fn save_recovery(&self) -> Option<SaveRecovery> {
        self.save_recovery
            .filter(|issue| self.authoring_session_id() == Some(issue.session))
    }

    pub(crate) fn save_retry_available(&self) -> bool {
        self.save_recovery().is_some_and(|issue| !issue.choose_path)
            && !self.project_lifecycle_blocks_actions()
            && self.project_persistence.pending_requests() == 0
            && self.autosave_in_flight_request.is_none()
    }

    pub(super) fn note_save_failure(
        &mut self,
        autosave: bool,
        choose_path: bool,
        category: ProjectPersistenceFailureCategory,
    ) {
        if autosave && self.save_recovery().is_some_and(|issue| !issue.autosave) {
            return;
        }
        self.save_recovery = self.authoring_session_id().map(|session| SaveRecovery {
            session,
            autosave,
            category,
            choose_path,
        });
    }

    pub(super) fn retry_autosave(&mut self) -> mondrian_core::Result<()> {
        if !self.save_retry_available() || !self.save_recovery().is_some_and(|issue| issue.autosave)
        {
            return Err(mondrian_core::MondrianError::ActionNotExecuted {
                action: "retry_autosave".to_owned(),
                reason: "没有需要重试的自动保存".to_owned(),
            });
        }
        self.submit_autosave(10, 7).map_err(mondrian_core::MondrianError::Other)?;
        Ok(())
    }

    /// Enqueue a manual save and return without waiting for filesystem I/O.
    pub fn request_project_save(&mut self) -> anyhow::Result<ProjectPersistenceRequestId> {
        self.submit_project_save(None)
    }

    /// Enqueue Save As and return without waiting for filesystem I/O.
    ///
    /// The supplied path is a user-confirmed file-dialog or Headless target.
    /// An absent entry retains create-only intent through final publication;
    /// an entry that already existed when the user confirmed the target may be
    /// replaced. A later race can therefore never turn a new-target choice
    /// into an implicit overwrite.
    pub fn request_project_save_as(
        &mut self,
        target_file: PathBuf,
    ) -> anyhow::Result<ProjectPersistenceRequestId> {
        self.submit_confirmed_project_save_as(Self::confirm_project_save_as(target_file)?)
    }

    pub(crate) fn confirm_project_save_as(
        target_file: PathBuf,
    ) -> anyhow::Result<ConfirmedProjectSaveAs> {
        let target_file = super::ensure_project_extension(target_file);
        let publication = match fs::symlink_metadata(&target_file) {
            Ok(_) => ProjectArchivePublication::ReplaceExisting,
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    || error.kind() == std::io::ErrorKind::NotADirectory =>
            {
                ProjectArchivePublication::CreateNew
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("无法检查另存为目标：{}", target_file.display()));
            }
        };
        Ok(ConfirmedProjectSaveAs { target_file, publication })
    }

    pub(crate) fn submit_confirmed_project_save_as(
        &mut self,
        target: ConfirmedProjectSaveAs,
    ) -> anyhow::Result<ProjectPersistenceRequestId> {
        self.submit_project_save(Some((target.target_file, target.publication)))
    }

    fn submit_project_save(
        &mut self,
        target: Option<(PathBuf, ProjectArchivePublication)>,
    ) -> anyhow::Result<ProjectPersistenceRequestId> {
        self.cancel_native_viewer_parameter_gesture()?;
        let runtime_lease = self.ensure_open_project_runtime_lease()?;
        let session =
            self.authoring.as_ref().ok_or_else(|| anyhow::anyhow!("当前没有打开的项目"))?;
        let snapshot = session.snapshot().map_err(|error| anyhow::anyhow!(error.to_string()))?;
        let current_project_file = session.project_file().to_path_buf();
        let destination = match self
            .manual_project_file_destination
            .as_ref()
            .filter(|destination| destination.session_id() == snapshot.session_id)
        {
            Some(current) => match target {
                Some((target_file, publication)) => current.retarget(target_file, publication),
                None => Ok(current.clone()),
            },
            None => match target {
                Some((target_file, ProjectArchivePublication::CreateNew)) => {
                    ManualProjectFileDestination::initial_create(snapshot.session_id, target_file)
                }
                Some((target_file, ProjectArchivePublication::ReplaceExisting)) => {
                    ManualProjectFileDestination::initial(snapshot.session_id, target_file)
                }
                None => {
                    ManualProjectFileDestination::initial(snapshot.session_id, current_project_file)
                }
            },
        }
        .map_err(anyhow::Error::msg)?;
        let request_id = self
            .project_persistence
            .submit(
                snapshot,
                ProjectPersistencePurpose::Manual { destination: destination.clone() },
                runtime_lease,
            )
            .map_err(anyhow::Error::msg)?;
        // The destination becomes current only after the exact request was
        // admitted. Queue rejection must not redirect a later ordinary Save.
        if self.manual_project_file_destination.as_ref() != Some(&destination) {
            self.manual_project_file_applied_request = None;
        }
        self.manual_project_file_destination = Some(destination);
        Ok(request_id)
    }

    fn submit_autosave(
        &mut self,
        max_recovery_points: usize,
        retention_days: u32,
    ) -> anyhow::Result<(ProjectPersistenceRequestId, PathBuf)> {
        anyhow::ensure!(
            self.native_viewer_parameter_gesture().is_none(),
            "cannot autosave a provisional OpenFX Viewer edit"
        );
        let runtime_lease = self.ensure_open_project_runtime_lease()?;
        let session = self
            .authoring
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("当前无可自动保存的项目"))?;
        let snapshot = session.snapshot().map_err(|error| anyhow::anyhow!(error.to_string()))?;
        let project_file = session.project_file().to_path_buf();
        let runtime_root = runtime_lease.runtime_root().to_path_buf();
        let saved_at_unix_ms = unix_now_ms();
        let autosave_file = runtime_root.join("autosave").join(autosave_archive_leaf(
            saved_at_unix_ms,
            snapshot.generation.get(),
        ));
        let request_id = self
            .project_persistence
            .submit(
                snapshot,
                ProjectPersistencePurpose::Autosave {
                    destination: AutosaveArchiveDestination::new(
                        autosave_file.clone(),
                        project_file,
                    )
                    .map_err(anyhow::Error::msg)?,
                    max_recovery_points: max_recovery_points.max(1),
                    retention_days: retention_days.max(1),
                    saved_at_unix_ms,
                },
                runtime_lease,
            )
            .map_err(anyhow::Error::msg)?;
        self.autosave_in_flight_request = Some(request_id);
        self.autosave_last_requested_at = Instant::now();
        Ok((request_id, autosave_file))
    }

    /// Poll durable persistence and schedule due autosaves.
    pub fn poll_project_persistence(&mut self) -> bool {
        let retired_before = self.retired_project_libraries.len();
        collect_retired_project_libraries(&mut self.retired_project_libraries);
        let completions = self.project_persistence.poll_completions();
        let mut changed = self.retired_project_libraries.len() != retired_before;
        for completion in completions {
            changed = true;
            let notification_key = format!("manual_save:{}", completion.request_id.get());
            let autosave_notification_key = format!("autosave:{}", completion.request_id.get());
            let purpose = completion.purpose.clone();
            let result = self.apply_persistence_completion(completion);
            match (purpose, result) {
                (
                    ProjectPersistencePurpose::Manual { .. },
                    Ok(PersistenceCompletionDisposition::Applied),
                ) => {
                    self.set_status_hint(AppMessage::new("status-saved"), false);
                    self.notifications.publish(
                        notification_key,
                        super::notifications::AppNotificationSeverity::Success,
                        super::AppMessage::new("notification-save-complete"),
                    );
                }
                (
                    ProjectPersistencePurpose::Manual { .. },
                    Ok(PersistenceCompletionDisposition::AppliedWithRecoveryWarning { reason }),
                ) => {
                    self.set_status_hint(
                        AppMessage::new("status-saved-cleanup-failed")
                            .with_text("reason", reason.clone()),
                        true,
                    );
                    self.notifications.publish(
                        notification_key,
                        super::notifications::AppNotificationSeverity::Warning,
                        super::AppMessage::new("notification-save-warning")
                            .with_text("reason", reason),
                    );
                }
                (
                    ProjectPersistencePurpose::Autosave { .. },
                    Ok(PersistenceCompletionDisposition::Applied),
                )
                | (_, Ok(PersistenceCompletionDisposition::SatisfiedByNewerPublication))
                | (_, Ok(PersistenceCompletionDisposition::IgnoredSupersededDestination))
                | (_, Ok(PersistenceCompletionDisposition::IgnoredStaleSession)) => {}
                (
                    ProjectPersistencePurpose::Autosave { .. },
                    Ok(PersistenceCompletionDisposition::AppliedWithRecoveryWarning { reason }),
                ) => {
                    self.set_status_hint(
                        AppMessage::new("status-autosaved-cleanup-failed")
                            .with_text("reason", reason.clone()),
                        true,
                    );
                    self.notifications.publish(
                        autosave_notification_key,
                        super::notifications::AppNotificationSeverity::Warning,
                        super::AppMessage::new("notification-autosave-warning")
                            .with_text("reason", reason),
                    );
                }
                (ProjectPersistencePurpose::Manual { .. }, Err(error)) => {
                    self.set_status_hint(
                        AppMessage::new("status-save-failed").with_text("error", error.to_string()),
                        true,
                    );
                    self.notifications.publish(
                        notification_key,
                        super::notifications::AppNotificationSeverity::Error,
                        super::AppMessage::new("notification-save-failed")
                            .with_text("reason", error.to_string()),
                    );
                }
                (ProjectPersistencePurpose::Autosave { .. }, Err(error)) => {
                    self.set_status_hint(
                        AppMessage::new("status-autosave-failed")
                            .with_text("error", error.to_string()),
                        true,
                    );
                    self.notifications.publish(
                        autosave_notification_key,
                        super::notifications::AppNotificationSeverity::Error,
                        super::AppMessage::new("notification-autosave-failed")
                            .with_text("reason", error.to_string()),
                    );
                }
            }
        }
        if !self.project_lifecycle_blocks_actions() && self.maybe_request_autosave() {
            changed = true;
        }
        changed
    }

    fn apply_persistence_completion(
        &mut self,
        completion: ProjectPersistenceCompletion,
    ) -> Result<PersistenceCompletionDisposition, String> {
        let autosave = matches!(
            &completion.purpose,
            ProjectPersistencePurpose::Autosave { .. }
        );
        let category = completion
            .failure
            .as_ref()
            .map(|failure| failure.category)
            .unwrap_or(ProjectPersistenceFailureCategory::Internal);
        let result = self.apply_persistence_result(completion);
        match &result {
            Err(_) => self.note_save_failure(
                autosave,
                !autosave && category == ProjectPersistenceFailureCategory::TargetConflict,
                category,
            ),
            Ok(
                PersistenceCompletionDisposition::Applied
                | PersistenceCompletionDisposition::AppliedWithRecoveryWarning { .. }
                | PersistenceCompletionDisposition::SatisfiedByNewerPublication,
            ) if !autosave || self.save_recovery().is_some_and(|issue| issue.autosave) => {
                if autosave
                    && self.save_recovery().is_some()
                    && self.status_hint().is_some_and(|(message, _)| {
                        message.id == "status-autosave-failed"
                            || message.id == "status-autosave-start-failed"
                    })
                {
                    self.set_status_hint(AppMessage::new("save-recovery-restored"), false);
                }
                self.save_recovery = None;
            }
            _ => {}
        }
        result
    }

    fn apply_persistence_result(
        &mut self,
        completion: ProjectPersistenceCompletion,
    ) -> Result<PersistenceCompletionDisposition, String> {
        if self.autosave_in_flight_request == Some(completion.request_id) {
            self.autosave_in_flight_request = None;
        }
        if !self.project_persistence.accepts_completion(&completion) {
            return Ok(PersistenceCompletionDisposition::IgnoredStaleSession);
        }
        let same_session = self
            .authoring
            .as_ref()
            .is_some_and(|session| session.session_id() == completion.session_id);
        if !same_session {
            return Ok(PersistenceCompletionDisposition::IgnoredStaleSession);
        }
        let Some(active_lease) = self.project_runtime_lease.as_ref() else {
            return Err("open Project Session has no runtime lease".to_owned());
        };
        if active_lease.id() != completion.runtime_lease_id {
            return Err(
                "persistence completion carries a different Project runtime lease identity"
                    .to_owned(),
            );
        }
        if let ProjectPersistencePurpose::Manual { destination } = &completion.purpose {
            if destination.session_id() != completion.session_id {
                return Err(
                    "manual persistence completion has an inconsistent destination binding"
                        .to_owned(),
                );
            }
            if self.manual_project_file_destination.as_ref() != Some(destination) {
                return Ok(PersistenceCompletionDisposition::IgnoredSupersededDestination);
            }
            let Some(session) = self.authoring.as_ref() else {
                return Ok(PersistenceCompletionDisposition::IgnoredStaleSession);
            };
            let covered_by_applied_request = self
                .manual_project_file_applied_request
                .as_ref()
                .is_some_and(|(applied_destination, applied_request_id)| {
                    applied_destination == destination
                        && applied_request_id.get() >= completion.request_id.get()
                });
            if covered_by_applied_request
                && session.project_file() == destination.project_file()
                && session.manual_save_baseline_covers(
                    completion.generation,
                    completion.asset_library_revision,
                )
            {
                let current_project_file = session.project_file().to_path_buf();
                let retire_all = !session.is_dirty();
                if let Err(reason) = reconcile_recovery_after_manual_save(
                    active_lease,
                    &current_project_file,
                    retire_all,
                ) {
                    let reason = reason.to_string();
                    return Ok(
                        PersistenceCompletionDisposition::AppliedWithRecoveryWarning { reason },
                    );
                }
                return Ok(PersistenceCompletionDisposition::SatisfiedByNewerPublication);
            }
        }
        let publication_context = completion.publication_failure.as_ref().map(|failure| {
            format!(
                "publication phase={:?}, state={:?}: {}",
                failure.phase, failure.kind, failure.reason
            )
        });
        let failure_context = completion.failure.as_ref().map(|failure| {
            format!(
                "failure category={:?}: {}",
                failure.category, failure.reason
            )
        });
        if completion.result.is_ok() && (publication_context.is_some() || failure_context.is_some())
        {
            return Err(
                "successful persistence completion carries contradictory terminal-failure evidence"
                    .to_owned(),
            );
        }
        let persisted = completion.result.map_err(|reason| {
            [failure_context, publication_context]
                .into_iter()
                .flatten()
                .fold(reason, |message, context| format!("{message}; {context}"))
        })?;
        if persisted.asset_library_revision != completion.asset_library_revision {
            return Err(
                "persistence completion result does not match its captured Asset Library revision"
                    .to_owned(),
            );
        }
        let Some(session) = self.authoring.as_mut() else {
            return Ok(PersistenceCompletionDisposition::IgnoredStaleSession);
        };
        let mut applied_manual_destination = None;
        let recovery_reconciliation = match completion.purpose {
            ProjectPersistencePurpose::Manual { destination } => {
                session
                    .mark_saved(
                        completion.generation,
                        persisted.document_revision,
                        persisted.asset_library_revision,
                        persisted.meta,
                        Some(destination.project_file().to_path_buf()),
                    )
                    .map_err(|error| error.to_string())?;
                applied_manual_destination = Some(destination.clone());
                let current_project_file = session.project_file().to_path_buf();
                let retire_all = !session.is_dirty();
                Some((current_project_file, retire_all))
            }
            ProjectPersistencePurpose::Autosave { .. } => {
                session
                    .mark_autosaved(completion.generation, persisted.asset_library_revision)
                    .map_err(|error| error.to_string())?;
                (session.has_durable_baseline() && !session.is_dirty())
                    .then(|| (session.project_file().to_path_buf(), true))
            }
        };
        if let Some(destination) = applied_manual_destination {
            let retain_newer_receipt = self
                .manual_project_file_applied_request
                .as_ref()
                .is_some_and(|(applied_destination, applied_request_id)| {
                    applied_destination == &destination
                        && applied_request_id.get() > completion.request_id.get()
                });
            if !retain_newer_receipt {
                self.manual_project_file_applied_request =
                    Some((destination, completion.request_id));
            }
        }
        if let Some((current_project_file, retire_all)) = recovery_reconciliation
            && let Err(reason) = reconcile_recovery_after_manual_save(
                active_lease,
                &current_project_file,
                retire_all,
            )
        {
            tracing::warn!(
                project_id = %active_lease.project_id(),
                runtime_root = %active_lease.runtime_root().display(),
                %reason,
                "manual Project save succeeded but recovery authority reconciliation failed"
            );
            return Ok(
                PersistenceCompletionDisposition::AppliedWithRecoveryWarning {
                    reason: reason.to_string(),
                },
            );
        }
        Ok(PersistenceCompletionDisposition::Applied)
    }

    fn maybe_request_autosave(&mut self) -> bool {
        if self.native_viewer_parameter_gesture().is_some() {
            return false;
        }
        let Some(session) = self.authoring.as_ref() else {
            return false;
        };
        let interval = session.document().settings.auto_save_interval;
        if interval == 0
            || !session.is_dirty()
            || session.is_current_autosaved()
            || self.autosave_in_flight_request.is_some()
            || self.autosave_last_requested_at.elapsed()
                < std::time::Duration::from_secs(u64::from(interval))
        {
            return false;
        }
        match self.submit_autosave(10, 7) {
            Ok(_) => true,
            Err(error) => {
                // An admission failure must not retry on every event-loop tick.
                self.autosave_last_requested_at = Instant::now();
                self.note_save_failure(
                    true,
                    false,
                    ProjectPersistenceFailureCategory::RequestRejected,
                );
                self.set_status_hint(
                    AppMessage::new("status-autosave-start-failed")
                        .with_text("error", error.to_string()),
                    true,
                );
                true
            }
        }
    }

    pub(crate) fn wait_for_persistence_request(
        &mut self,
        request_id: ProjectPersistenceRequestId,
    ) -> anyhow::Result<()> {
        self.wait_for_persistence_request_until(
            request_id,
            Instant::now() + std::time::Duration::from_secs(300),
        )
    }

    /// Await the ordinary persistence authority against a caller-owned deadline.
    pub(crate) fn wait_for_persistence_request_until(
        &mut self,
        request_id: ProjectPersistenceRequestId,
        deadline: Instant,
    ) -> anyhow::Result<()> {
        let completion = self.wait_for_persistence_completion_until(request_id, deadline)?;
        let result =
            match self.apply_persistence_completion(completion).map_err(anyhow::Error::msg)? {
                PersistenceCompletionDisposition::Applied => Ok(()),
                PersistenceCompletionDisposition::AppliedWithRecoveryWarning { reason } => {
                    self.set_status_hint(
                        AppMessage::new("status-saved-cleanup-failed")
                            .with_text("reason", reason.clone()),
                        true,
                    );
                    Ok(())
                }
                PersistenceCompletionDisposition::SatisfiedByNewerPublication => Ok(()),
                PersistenceCompletionDisposition::IgnoredSupersededDestination => {
                    anyhow::bail!("项目耐久保存目标在完成前已被较新的 Save As 请求取代")
                }
                PersistenceCompletionDisposition::IgnoredStaleSession => {
                    anyhow::bail!("项目持久化完成不再属于当前会话代际")
                }
            };
        anyhow::ensure!(
            Instant::now() < deadline,
            "project persistence completed after its original deadline"
        );
        result
    }

    fn wait_for_persistence_completion(
        &mut self,
        request_id: ProjectPersistenceRequestId,
    ) -> anyhow::Result<ProjectPersistenceCompletion> {
        self.wait_for_persistence_completion_until(
            request_id,
            Instant::now() + std::time::Duration::from_secs(300),
        )
    }

    fn wait_for_persistence_completion_until(
        &mut self,
        request_id: ProjectPersistenceRequestId,
        deadline: Instant,
    ) -> anyhow::Result<ProjectPersistenceCompletion> {
        loop {
            anyhow::ensure!(
                Instant::now() < deadline,
                "project persistence deadline elapsed before polling"
            );
            let mut requested = None;
            for completion in self.project_persistence.poll_completions() {
                if completion.request_id == request_id {
                    requested = Some(completion);
                } else {
                    self.apply_persistence_completion(completion).map_err(anyhow::Error::msg)?;
                }
            }
            if let Some(completion) = requested {
                return Ok(completion);
            }
            if Instant::now() >= deadline {
                anyhow::bail!("等待项目耐久保存超时");
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    pub fn write_autosave_snapshot(
        &mut self,
        max_recovery_points: usize,
        retention_days: u32,
    ) -> anyhow::Result<PathBuf> {
        let (request_id, autosave_file) =
            self.submit_autosave(max_recovery_points, retention_days)?;
        self.wait_for_persistence_request(request_id)?;
        Ok(autosave_file)
    }

    pub fn save_project_file_as(&mut self, target_file: PathBuf) -> anyhow::Result<()> {
        let request_id = self.request_project_save_as(target_file)?;
        self.wait_for_persistence_request(request_id)
    }

    pub fn save_project_file(&mut self) -> anyhow::Result<()> {
        let request_id = self.request_project_save()?;
        self.wait_for_persistence_request(request_id)
    }

    pub fn ensure_minimum_tracks(&mut self) {
        let needs_tracks = self.active_sequence().is_some_and(|sequence| {
            sequence.video_tracks.is_empty() || sequence.audio_tracks.is_empty()
        });
        if !needs_tracks {
            return;
        }
        let _ = self.commit_active_sequence_edit("补齐基础轨道", |sequence| {
            if sequence.video_tracks.is_empty() {
                sequence.video_tracks.push(mondrian_timeline::track::Track::new_video("V1"));
            }
            if sequence.audio_tracks.is_empty() {
                sequence.add_audio_track();
            }
            sequence.normalize_track_names();
            Ok(())
        });
    }

    pub fn create_new_project_at(
        &mut self,
        project_file: PathBuf,
        name: &str,
        width: u32,
        height: u32,
        frame_rate: Rational,
    ) -> anyhow::Result<()> {
        let settings = SequenceSettings {
            resolution: Resolution { width, height },
            frame_rate,
            ..SequenceSettings::default()
        };
        self.create_new_project_with_settings_at(
            project_file,
            name,
            settings,
            mondrian_core::ProjectColorEnvironment::default(),
            ProjectSettings::default(),
        )
    }

    pub fn create_new_project_with_settings_at(
        &mut self,
        project_file: PathBuf,
        name: &str,
        settings: SequenceSettings,
        color_environment: mondrian_core::ProjectColorEnvironment,
        project_settings: ProjectSettings,
    ) -> anyhow::Result<()> {
        let mut handoff = self.begin_project_session_handoff()?;
        let result = self.create_new_project_with_settings_at_in_handoff(
            project_file,
            name,
            settings,
            color_environment,
            project_settings,
            &mut handoff,
        );
        match result {
            Ok(()) => Ok(()),
            Err(error) => Err(self.resume_handoff_after_error(handoff, error)),
        }
    }

    fn create_new_project_with_settings_at_in_handoff(
        &mut self,
        project_file: PathBuf,
        name: &str,
        settings: SequenceSettings,
        color_environment: mondrian_core::ProjectColorEnvironment,
        project_settings: ProjectSettings,
        handoff: &mut Option<ProjectPersistencePauseToken>,
    ) -> anyhow::Result<()> {
        if project_file.exists() {
            anyhow::bail!("项目文件已存在：{}", project_file.display());
        }
        settings.validate_with_color_environment(&color_environment)?;
        color_environment.engine().ensure_loaded().map_err(anyhow::Error::msg)?;

        if let Some(parent) = project_file.parent() {
            fs::create_dir_all(parent)?;
        }

        let mut sequence = Sequence::with_settings(name, settings.clone())
            .map_err(|error| anyhow::anyhow!(error.to_string()))?;
        sequence.playhead = TimelineTime::ZERO;

        let document = ProjectDocument::new(
            name,
            SequenceCollection::new(sequence),
            color_environment,
            settings,
            project_settings,
        );
        if self.active_sequence().is_some() {
            self.stop().map_err(|error| anyhow::anyhow!(error.to_string()))?;
        }
        let runtime_lease = self
            .claim_or_reuse_project_runtime(&project_file, document.project_id)
            .map_err(anyhow::Error::msg)?;
        runtime_lease.validate().map_err(anyhow::Error::msg)?;
        let runtime_root = runtime_lease.runtime_root().to_path_buf();
        let mut library_generation =
            self.prepare_project_library_generation(Arc::clone(&runtime_lease))?;
        let library = library_generation.open()?;
        let mut session =
            AuthoringSession::new_unsaved(document, project_file, runtime_root, library)
                .map_err(|error| anyhow::anyhow!(error.to_string()))?;
        let project_id = session.project_id();
        let session_id = session.session_id();
        let destination = ManualProjectFileDestination::initial_create(
            session_id,
            session.project_file().to_path_buf(),
        )
        .map_err(anyhow::Error::msg)?;
        let snapshot = session.snapshot().map_err(|error| anyhow::anyhow!(error.to_string()))?;
        let expected_generation = snapshot.generation;
        let expected_asset_library_revision = snapshot.asset_library_revision;
        // The persistence worker may now receive a shared library Arc.
        // Disable candidate-drop deletion before submission; every failure
        // below retires it through weak lifetime evidence instead.
        library_generation.commit();
        let request_id = match self.project_persistence.submit(
            snapshot,
            ProjectPersistencePurpose::Manual { destination: destination.clone() },
            Arc::clone(&runtime_lease),
        ) {
            Ok(request_id) => request_id,
            Err(error) => {
                let error = self.discard_prepared_project_session_after_error(
                    session,
                    runtime_lease,
                    anyhow::Error::msg(error),
                );
                return Err(error);
            }
        };
        let completion = match self.wait_for_persistence_completion(request_id) {
            Ok(completion) => completion,
            Err(error) => {
                let error = self.discard_prepared_project_session_after_error(
                    session,
                    runtime_lease,
                    error,
                );
                return Err(error);
            }
        };
        let completion_is_exact = self.project_persistence.accepts_completion(&completion)
            && completion.session_id == session_id
            && completion.runtime_lease_id == runtime_lease.id()
            && completion.generation == expected_generation
            && completion.asset_library_revision == expected_asset_library_revision
            && matches!(
                &completion.purpose,
                ProjectPersistencePurpose::Manual {
                    destination: completed_destination
                } if completed_destination == &destination
            );
        if !completion_is_exact {
            let error = self.discard_prepared_project_session_after_error(
                session,
                runtime_lease,
                anyhow::anyhow!(
                    "initial Project publication returned inconsistent Session evidence"
                ),
            );
            return Err(error);
        }
        let persisted = match completion.result {
            Ok(persisted) => persisted,
            Err(error) => {
                let error = self.discard_prepared_project_session_after_error(
                    session,
                    runtime_lease,
                    anyhow::Error::msg(error),
                );
                return Err(error);
            }
        };
        if persisted.asset_library_revision != expected_asset_library_revision {
            let error = self.discard_prepared_project_session_after_error(
                session,
                runtime_lease,
                anyhow::anyhow!(
                    "initial Project publication returned a mismatched Asset Library revision"
                ),
            );
            return Err(error);
        }
        if let Err(error) = session.mark_saved(
            completion.generation,
            persisted.document_revision,
            persisted.asset_library_revision,
            persisted.meta,
            Some(destination.project_file().to_path_buf()),
        ) {
            let error = self.discard_prepared_project_session_after_error(
                session,
                runtime_lease,
                anyhow::anyhow!(error.to_string()),
            );
            return Err(error);
        }
        if let Err(error) = self.retire_project_session_handoff(handoff) {
            let error = self.discard_prepared_project_session_after_error(
                session,
                runtime_lease,
                anyhow::Error::msg(error),
            );
            return Err(error);
        }
        self.retain_current_project_library_generation();
        self.clear_timeline_targeting();
        self.source_monitor = None;
        self.authoring = Some(session);
        self.gallery_comparison = None;
        self.audio_monitoring.reset();
        self.synchronize_audio_idle_warmup_binding();
        self.project_runtime_lease = Some(runtime_lease);
        let replacement_destination = destination.replacement_binding();
        self.manual_project_file_destination = Some(replacement_destination.clone());
        self.manual_project_file_applied_request = Some((replacement_destination, request_id));
        self.autosave_in_flight_request = None;
        self.visual_tracking.cancel_all();
        self.clip_analysis.cancel_all();
        self.proxy_generation.bind_project(Some(project_id));
        self.media_import.bind_project(Some(project_id));
        self.media_import_batches.clear();
        self.pending_timeline_file_drops.clear();
        self.media_asset_mutations.bind_project(Some(project_id));
        self.settle_preview_access_source();
        Ok(())
    }

    pub fn save_project(&mut self) -> anyhow::Result<()> {
        self.save_project_file()
    }

    /// Atomically replace the complete template copied into future Sequences.
    ///
    /// Existing Sequences are independent author aggregates and are never
    /// mutated by changing this Project template.
    pub fn update_new_sequence_defaults(
        &mut self,
        settings: SequenceSettings,
    ) -> mondrian_core::Result<()> {
        let Some(session) = self.authoring.as_ref() else {
            return Err(mondrian_core::MondrianError::WorkflowStepFailed {
                step_id: "update_new_sequence_defaults".to_owned(),
                reason: "当前没有打开的项目".to_owned(),
            });
        };
        if session.document().new_sequence_defaults == settings {
            return Ok(());
        }
        settings.validate_with_color_environment(&session.document().color_environment)?;
        let before = session.document().clone();
        let mut after = before.clone();
        after.new_sequence_defaults = settings;
        self.commit_project_snapshot_command("修改新建序列默认设置", before, after)?;
        Ok(())
    }

    /// Atomically replace the Project-wide color engine.
    ///
    /// Every existing Sequence and the future-Sequence template must be valid
    /// in the proposed environment. The transaction is rejected as a whole
    /// rather than silently rewriting working or output spaces.
    pub fn update_project_color_environment(
        &mut self,
        color_environment: mondrian_core::ProjectColorEnvironment,
    ) -> mondrian_core::Result<()> {
        self.update_project_settings(
            Some(color_environment),
            self.project_settings().proxy_enabled,
        )
    }

    pub(super) fn update_project_settings(
        &mut self,
        color_environment: Option<mondrian_core::ProjectColorEnvironment>,
        proxy_enabled: bool,
    ) -> mondrian_core::Result<()> {
        let Some(session) = self.authoring.as_mut() else {
            return Err(mondrian_core::MondrianError::WorkflowStepFailed {
                step_id: "update_project_color_environment".to_owned(),
                reason: "当前没有打开的项目".to_owned(),
            });
        };
        let document = session.document();
        let color_change = color_environment.filter(|next| *next != document.color_environment);
        if color_change.is_none() && document.settings.proxy_enabled == proxy_enabled {
            return Ok(());
        }
        if let Some(environment) = &color_change {
            environment.engine().ensure_loaded().map_err(|reason| {
                mondrian_core::MondrianError::WorkflowStepFailed {
                    step_id: "update_project_color_environment".to_owned(),
                    reason,
                }
            })?;
            document.new_sequence_defaults.validate_with_color_environment(environment)?;
            for sequence in &document.sequences.sequences {
                sequence.settings.validate_with_color_environment(environment)?;
            }
        }
        let before = document.clone();
        let mut after = before.clone();
        if let Some(environment) = color_change {
            after.color_environment = environment;
        }
        after.settings.proxy_enabled = proxy_enabled;
        self.stop()?;
        self.commit_project_snapshot_command("修改项目设置", before, after)?;
        self.settle_preview_access_source();
        Ok(())
    }
}

#[cfg(any(test, feature = "validation"))]
pub(super) fn validate_exact_endurance_project(
    loaded: &LoadedProjectArchive,
    expected_sequence_id: SequenceId,
) -> anyhow::Result<()> {
    if loaded.source_document_schema_version != mondrian_project::PROJECT_DOCUMENT_SCHEMA_VERSION {
        anyhow::bail!(
            "endurance Project document schema v{} does not match required v{}",
            loaded.source_document_schema_version,
            mondrian_project::PROJECT_DOCUMENT_SCHEMA_VERSION
        );
    }
    if loaded.library_schema_version != mondrian_assets::ASSET_LIBRARY_SCHEMA_VERSION {
        anyhow::bail!(
            "endurance Project Asset Library schema v{} does not match required v{}",
            loaded.library_schema_version,
            mondrian_assets::ASSET_LIBRARY_SCHEMA_VERSION
        );
    }
    let sequence = loaded
        .document
        .sequences
        .active()
        .filter(|sequence| sequence.id == expected_sequence_id)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "endurance Project active Sequence does not match machine plan: expected {expected_sequence_id}"
            )
        })?;
    if sequence.video_tracks.is_empty() || sequence.audio_tracks.is_empty() {
        anyhow::bail!(
            "endurance Project active Sequence {expected_sequence_id} requires authored video and audio Tracks"
        );
    }
    Ok(())
}

#[cfg(all(windows, any(test, feature = "validation")))]
fn hash_endurance_project_open_file(file: &mut fs::File) -> anyhow::Result<String> {
    let maximum = ProjectArchiveReadBudget::DEFAULT.max_archive_bytes;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > maximum {
        anyhow::bail!("endurance Project archive exceeds its fixed admission budget");
    }
    file.seek(SeekFrom::Start(0))?;
    let mut digest = Sha256::new();
    let mut observed = 0_u64;
    let mut buffer = [0_u8; 128 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        observed = observed
            .checked_add(u64::try_from(read).map_err(|_| {
                anyhow::anyhow!("endurance Project read length does not fit in u64")
            })?)
            .ok_or_else(|| anyhow::anyhow!("endurance Project read length overflowed u64"))?;
        if observed > maximum {
            anyhow::bail!("endurance Project archive exceeds its fixed admission budget");
        }
        digest.update(&buffer[..read]);
    }
    if observed != metadata.len() {
        anyhow::bail!("endurance Project archive changed while it was hashed");
    }
    file.seek(SeekFrom::Start(0))?;
    Ok(format!("{:x}", digest.finalize()))
}

#[cfg(all(windows, any(test, feature = "validation")))]
fn open_endurance_project_read_handle(path: &Path) -> std::io::Result<fs::File> {
    super::project_runtime::open_direct_read_file(path, "endurance Project archive")
        .map_err(std::io::Error::other)
}

#[cfg(test)]
mod persistence_lifecycle_tests {
    use super::super::project_runtime::project_runtime_root_for_project;
    use super::*;
    use crate::app::project_runtime::{
        claim_project_runtime_lease_for_test, test_project_runtime_namespace,
        TEST_PROJECT_RUNTIME_NAMESPACE_ENV,
    };
    use mondrian_project::save_project_archive;
    use std::collections::BTreeSet;
    use std::collections::HashMap;
    use std::process::Command;
    use std::time::{Duration, Instant};

    #[test]
    fn project_manifest_and_asset_library_schema_versions_match() {
        assert_eq!(
            mondrian_project::PROJECT_LIBRARY_SCHEMA_VERSION,
            mondrian_assets::ASSET_LIBRARY_SCHEMA_VERSION,
            "the App composition root may not publish a manifest for a different embedded-library schema"
        );
    }

    #[test]
    fn autosave_archive_names_remain_unique_with_identical_time_and_generation() {
        let saved_at_unix_ms = 1_900_000_000_123_u64;
        let generation = 1;
        let first = autosave_archive_leaf(saved_at_unix_ms, generation);
        let second = autosave_archive_leaf(saved_at_unix_ms, generation);

        assert_ne!(
            first, second,
            "same-millisecond autosaves must never claim the same archive object"
        );
        assert!(first.starts_with("project-1900000000123-g1-"));
        assert!(first.ends_with(".autosave.mdp"));
        assert!(second.starts_with("project-1900000000123-g1-"));
        assert!(second.ends_with(".autosave.mdp"));
    }

    fn unique_root(_name: &str) -> PathBuf {
        static NEXT_ROOT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        std::env::temp_dir().join(format!(
            "mpl-{}-{}-{}",
            std::process::id(),
            unix_now_ms(),
            NEXT_ROOT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ))
    }

    #[cfg(windows)]
    fn endurance_file_binding(path: &Path) -> EnduranceMachineFileBinding {
        let path = mondrian_assets::canonical_native_path(path).expect("canonical fixture path");
        let bytes = fs::read(&path).expect("read fixture bytes");
        EnduranceMachineFileBinding {
            path,
            sha256: format!("{:x}", Sha256::digest(bytes)),
        }
    }

    #[cfg(windows)]
    fn prepared_endurance_machine_plan(
        root: &Path,
        project: &EnduranceMachineFileBinding,
        sequence_id: SequenceId,
    ) -> PreparedCommercialEnduranceMachinePlan {
        let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("workspace root");
        let profile: mondrian_platform::EnduranceQualificationProfile = serde_json::from_slice(
            &fs::read(
                workspace_root.join("tests/validation/commercial-endurance-qualification.json"),
            )
            .expect("read endurance profile"),
        )
        .expect("parse endurance profile");
        let plan_path = root.join("machine-plan.json");
        crate::app::endurance_machine_plan::write_test_machine_plan(&plan_path, root, &profile, 24);
        let mut value: serde_json::Value =
            serde_json::from_slice(&fs::read(&plan_path).expect("read machine plan"))
                .expect("parse machine plan");
        value["project"]["project"]["path"] =
            serde_json::to_value(&project.path).expect("serialize Project path");
        value["project"]["project"]["sha256"] = serde_json::json!(project.sha256);
        value["project"]["sequence_id"] =
            serde_json::to_value(sequence_id).expect("serialize Sequence ID");
        for export in value["exports"].as_array_mut().expect("Export plan array") {
            export["sequence_id"] =
                serde_json::to_value(sequence_id).expect("serialize Export Sequence ID");
        }
        fs::write(
            &plan_path,
            serde_json::to_vec_pretty(&value).expect("serialize prepared machine plan"),
        )
        .expect("write prepared machine plan");
        PreparedCommercialEnduranceMachinePlan::load(&plan_path, &profile, 24)
            .expect("load prepared machine plan")
    }

    fn test_state(root: &Path) -> AppState {
        let document = ProjectDocument::new(
            "Persistence Lifecycle",
            SequenceCollection::new(Sequence::new("Sequence")),
            mondrian_core::ProjectColorEnvironment::default(),
            SequenceSettings::default(),
            ProjectSettings::default(),
        );
        let project_file = root.join("project.mdp");
        let lease = claim_project_runtime_lease_for_test(
            &root.join("runtime-roots"),
            &project_file,
            document.project_id,
        )
        .expect("claim runtime owner");
        let runtime_root = lease.runtime_root().to_path_buf();
        let library = AssetLibrary::open(runtime_root.join("library")).expect("asset library");
        let session = AuthoringSession::new_unsaved(document, project_file, runtime_root, library)
            .expect("authoring session");
        let mut state = AppState::new();
        state.authoring = Some(session);
        state.project_runtime_lease = Some(lease);
        state
    }

    #[test]
    fn lifecycle_and_proxy_status_messages_resolve_with_opaque_details() {
        use crate::app_ui::localization::{AppUiLocale, Localizer};

        let detail = "status-open-failed / native.detail 用户🙂";
        let messages = [
            AppMessage::new("status-open-preparing"),
            AppMessage::new("status-open-cancel-closing"),
            AppMessage::new("status-opened"),
            AppMessage::new("status-open-failed").with_text("reason", detail),
            AppMessage::new("status-proxy-binding-failed").with_text("error", detail),
        ];
        for locale in [AppUiLocale::ZhCn, AppUiLocale::EnUs, AppUiLocale::Pseudo] {
            let localizer = Localizer::new(locale).expect("status catalog");
            for message in &messages {
                let text = localizer.message(message);
                assert_ne!(text, message.id, "unresolved status for {locale:?}");
                assert!(!text.is_empty());
                if !message.args.is_empty() {
                    assert!(text.contains(detail), "opaque status detail lost: {text}");
                }
            }
        }
    }

    #[test]
    fn exact_endurance_project_policy_rejects_document_or_library_migration() {
        let sequence = Sequence::new("Current Exact Sequence");
        let sequence_id = sequence.id;
        let document = ProjectDocument::new(
            "Exact Schema Policy",
            SequenceCollection::new(sequence),
            mondrian_core::ProjectColorEnvironment::default(),
            SequenceSettings::default(),
            ProjectSettings::default(),
        );
        let migrated_document = LoadedProjectArchive {
            document: document.clone(),
            source_document_schema_version: mondrian_project::PROJECT_DOCUMENT_SCHEMA_VERSION - 1,
            library_schema_version: mondrian_assets::ASSET_LIBRARY_SCHEMA_VERSION,
        };
        assert!(
            validate_exact_endurance_project(&migrated_document, sequence_id)
                .expect_err("migrated Project document must not qualify as exact")
                .to_string()
                .contains("document schema")
        );

        let migrated_library = LoadedProjectArchive {
            document,
            source_document_schema_version: mondrian_project::PROJECT_DOCUMENT_SCHEMA_VERSION,
            library_schema_version: mondrian_assets::ASSET_LIBRARY_SCHEMA_VERSION - 1,
        };
        assert!(
            validate_exact_endurance_project(&migrated_library, sequence_id)
                .expect_err("migrated Asset Library must not qualify as exact")
                .to_string()
                .contains("Asset Library schema")
        );
    }

    #[cfg(windows)]
    #[test]
    fn endurance_project_fixture_open_preserves_exact_author_state() {
        let root = unique_root("exact-endurance-project");
        let project_file = root.join("project.mdp");
        let mut authored = AppState::new();
        authored
            .create_new_project_at(
                project_file.clone(),
                "Exact Endurance Project",
                1920,
                1080,
                Rational::new(25, 1),
            )
            .expect("create exact Project fixture");
        let sequence_id = authored.active_sequence().expect("active Sequence").id;
        authored
            .rename_sequence(sequence_id, "Qualified Sequence")
            .expect("advance the authored Sequence revision");
        authored.save_project_file().expect("save authored fixture");
        let document_revision = authored
            .authoring
            .as_ref()
            .expect("authored session")
            .document()
            .document_revision;
        let sequence_revision = authored.active_sequence().expect("active Sequence").revision;
        let runtime_root = authored
            .authoring
            .as_ref()
            .expect("authored session")
            .runtime_root()
            .to_path_buf();
        authored.close_project().expect("close fixture authoring Session");
        drop(authored);

        let binding = endurance_file_binding(&project_file);
        let machine_plan = prepared_endurance_machine_plan(&root, &binding, sequence_id);
        let archive_before = fs::read(&binding.path).expect("read archive before exact open");
        let mut rejected = AppState::new();
        let mut wrong_digest = binding.clone();
        wrong_digest.sha256 = "0".repeat(64);
        assert!(rejected
            .open_endurance_project_fixture_binding(&wrong_digest, sequence_id)
            .expect_err("wrong Project digest must fail closed")
            .to_string()
            .contains("differs from its machine-plan digest"));
        assert!(!rejected.has_open_project());
        assert!(rejected
            .open_endurance_project_fixture_binding(&binding, SequenceId::new())
            .expect_err("wrong active Sequence must fail closed")
            .to_string()
            .contains("active Sequence does not match machine plan"));
        assert!(!rejected.has_open_project());
        drop(rejected);

        let mut opened = AppState::new();
        opened
            .open_endurance_project_fixture(&machine_plan)
            .expect("install exact endurance Project fixture");

        let session = opened.authoring.as_ref().expect("exact fixture Session");
        let sequence = session.active_sequence().expect("exact active Sequence");
        assert_eq!(sequence.id, sequence_id);
        assert_eq!(sequence.name, "Qualified Sequence");
        assert_eq!(sequence.revision, sequence_revision);
        assert_eq!(session.document().document_revision, document_revision);
        assert_eq!(session.author_generation().get(), 1);
        assert_eq!(
            session.saved_generation().map(|generation| generation.get()),
            Some(1)
        );
        assert!(!session.is_dirty());
        let history = session.history().diagnostics();
        assert_eq!(history.undo_entries, 0);
        assert_eq!(history.redo_entries, 0);
        assert_eq!(
            fs::read(&binding.path).expect("read archive after exact open"),
            archive_before
        );

        opened.close_project().expect("close exact fixture Session");
        drop(opened);
        let _ = fs::remove_dir_all(runtime_root);
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[test]
    fn endurance_project_fixture_rejects_missing_tracks_without_repair() {
        let root = unique_root("invalid-endurance-project");
        fs::create_dir_all(&root).expect("create fixture root");
        let mut sequence = Sequence::new("Missing Audio Track");
        let expected_sequence_id = sequence.id;
        sequence.audio_tracks.clear();
        sequence.audio_program =
            mondrian_timeline::audio::AudioProgram::for_tracks(std::iter::empty::<TrackId>());
        let document = ProjectDocument::new(
            "Invalid Endurance Project",
            SequenceCollection::new(sequence),
            mondrian_core::ProjectColorEnvironment::default(),
            SequenceSettings::default(),
            ProjectSettings::default(),
        );
        let fixture_library_root = root.join("fixture-library");
        let fixture_library =
            AssetLibrary::open(fixture_library_root.clone()).expect("create fixture library");
        let fixture_file = root.join("missing-track.mdp");
        save_project_archive(&document, &fixture_library.database_path(), &fixture_file)
            .expect("save structurally valid missing-Track fixture");
        drop(fixture_library);
        let binding = endurance_file_binding(&fixture_file);
        let archive_before = fs::read(&binding.path).expect("read invalid archive before open");

        let old_root = root.join("old-session");
        let mut state = test_state(&old_root);
        let old_session_id = state.authoring.as_ref().expect("old Session").session_id();
        let error = state
            .open_endurance_project_fixture_binding(&binding, expected_sequence_id)
            .expect_err("missing authored Track must fail closed");
        assert!(error.to_string().contains("requires authored video and audio Tracks"));
        assert_eq!(
            state.authoring.as_ref().expect("old Session remains").session_id(),
            old_session_id
        );
        assert_eq!(
            fs::read(&binding.path).expect("read invalid archive after rejection"),
            archive_before
        );
        let old_sequence_id = state.active_sequence().expect("old Sequence remains").id;
        state
            .rename_sequence(old_sequence_id, "Persistence Resumed")
            .expect("failed fixture install resumes authoring admission");
        state
            .save_project_file()
            .expect("failed fixture install resumes persistence admission");

        state.close_project().expect("close retained old Session");
        drop(state);
        let _ = fs::remove_dir_all(fixture_library_root);
        let _ = fs::remove_dir_all(old_root);
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[test]
    fn endurance_project_read_handle_excludes_writer_and_delete_sharing() {
        let root = unique_root("endurance-project-read-sharing");
        fs::create_dir_all(&root).expect("create sharing root");
        let path = root.join("fixture.mdp");
        fs::write(&path, b"fixture").expect("create sharing fixture");
        let retained = open_endurance_project_read_handle(&path).expect("retain exact file object");

        assert!(fs::OpenOptions::new().write(true).open(&path).is_err());
        assert!(fs::remove_file(&path).is_err());

        drop(retained);
        fs::remove_file(&path).expect("sharing exclusion ends with retained handle");
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[test]
    fn endurance_project_fixture_waits_for_in_flight_save_before_opening_source() {
        let root = unique_root("endurance-project-in-flight-save");
        let project_file = root.join("project.mdp");
        let mut state = AppState::new();
        state
            .create_new_project_at(
                project_file.clone(),
                "In Flight Save",
                1920,
                1080,
                Rational::new(25, 1),
            )
            .expect("create Project");
        let sequence_id = state.active_sequence().expect("active Sequence").id;
        let stale_binding = endurance_file_binding(&project_file);
        let session_id = state.authoring.as_ref().expect("Session").session_id();
        let runtime_root = state.authoring.as_ref().expect("Session").runtime_root().to_path_buf();
        state
            .rename_sequence(sequence_id, "Saved Before Exact Open")
            .expect("create changed save payload");
        let gate = state.project_persistence.gate_next_request();
        state.request_project_save().expect("admit gated save");
        gate.wait_until_running();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            gate.release();
        });

        let error = state
            .open_endurance_project_fixture_binding(&stale_binding, sequence_id)
            .expect_err("completed earlier save must invalidate the stale Project digest");
        release.join().expect("release gated save");
        assert!(error.to_string().contains("differs from its machine-plan digest"));
        assert_eq!(
            state.authoring.as_ref().expect("Session remains").session_id(),
            session_id
        );
        assert_eq!(
            state.active_sequence().expect("active Sequence remains").name,
            "Saved Before Exact Open"
        );
        state
            .save_project_file()
            .expect("failed exact open resumes persistence admission");

        state.close_project().expect("close retained Session");
        drop(state);
        let _ = fs::remove_dir_all(runtime_root);
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(not(windows))]
    #[test]
    fn endurance_project_fixture_install_fails_closed_without_native_object_authority() {
        let binding = EnduranceMachineFileBinding {
            path: PathBuf::from("/tmp/endurance-project.mdp"),
            sha256: "0".repeat(64),
        };
        let error = AppState::new()
            .open_endurance_project_fixture_binding(&binding, SequenceId::new())
            .expect_err("unqualified native object authority must fail closed");
        assert!(error.to_string().contains("immutable-object Adapter"));
    }

    #[test]
    fn app_project_close_keeps_the_caller_responsive_and_freezes_author_actions() {
        let root = unique_root("nonblocking-app-close");
        let mut state = test_state(&root);
        let gate = state.project_persistence.gate_next_request();
        state.request_project_save().expect("admit slow save");
        gate.wait_until_running();

        let started = Instant::now();
        assert!(state.begin_project_close().expect("begin asynchronous close"));
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "Project close initiation must never wait for durable publication"
        );
        assert!(state.has_open_project());
        assert!(state.project_lifecycle_blocks_actions());
        assert!(matches!(
            state.poll_project_close(),
            ProjectClosePoll::Pending
        ));
        let action_error = state
            .dispatch_action(mondrian_editor_state::Action::DeselectAll)
            .expect_err("author actions must remain frozen during close");
        assert!(action_error.to_string().contains("安全关闭"));

        gate.release();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match state.poll_project_close() {
                ProjectClosePoll::Pending => {
                    assert!(Instant::now() < deadline, "Project close timed out");
                    std::thread::yield_now();
                }
                ProjectClosePoll::Closed => break,
                unexpected => panic!("unexpected Project close result: {unexpected:?}"),
            }
        }
        assert!(!state.has_open_project());
        assert!(!state.project_lifecycle_blocks_actions());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn save_before_close_never_retires_the_project_when_required_publication_fails() {
        let root = unique_root("required-save-close-failure");
        let mut state = test_state(&root);
        let original_path = state.current_project_path().expect("Project path").to_path_buf();
        let target = root.join("new-save-as-target.mdp");
        let competing_bytes = b"must survive failed save-before-close";
        let gate = state.project_persistence.gate_next_request();
        let required_save =
            state.request_project_save_as(target.clone()).expect("admit required Save As");
        gate.wait_until_running();
        assert!(state
            .begin_project_close_after_save(required_save)
            .expect("begin save-before-close"));
        fs::write(&target, competing_bytes).expect("create competing destination");
        gate.release();

        let deadline = Instant::now() + Duration::from_secs(10);
        let failure = loop {
            match state.poll_project_close() {
                ProjectClosePoll::Pending => {
                    assert!(Instant::now() < deadline, "Project close timed out");
                    std::thread::yield_now();
                }
                ProjectClosePoll::SaveRejected(reason) => break reason,
                unexpected => panic!("unexpected Project close result: {unexpected:?}"),
            }
        };
        assert!(failure.contains("did not establish the durable baseline"));
        assert!(
            state.has_open_project(),
            "failed required save keeps Project open"
        );
        assert!(!state.project_lifecycle_blocks_actions());
        assert_eq!(state.current_project_path(), Some(original_path.as_path()));
        assert_eq!(
            fs::read(&target).expect("competing file survives"),
            competing_bytes
        );

        fs::remove_file(&target).expect("remove competing target");
        let retry = state
            .request_project_save()
            .expect("resumed persistence admission accepts retry");
        state
            .wait_for_persistence_request(retry)
            .expect("retry establishes the retained Save As destination");
        assert_eq!(state.current_project_path(), Some(target.as_path()));
        state.close_project().expect("close retried Project");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn save_before_close_keeps_author_changes_after_the_saved_snapshot() {
        let root = unique_root("required-save-close-late-edit");
        let mut state = test_state(&root);
        let gate = state.project_persistence.gate_next_request();
        let required_save = state.request_project_save().expect("capture manual Save");
        gate.wait_until_running();
        assert!(state.begin_project_close_after_save(required_save).unwrap());

        // The same authoring transaction used by final native editor delivery
        // can advance the Session after a manual Save has captured its input.
        state
            .authoring
            .as_mut()
            .unwrap()
            .edit_active_sequence("settle editor", |sequence| {
                sequence.name = "Final editor values".into();
                Ok(())
            })
            .unwrap();
        gate.release();

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match state.poll_project_close() {
                ProjectClosePoll::Pending => {
                    assert!(Instant::now() < deadline, "save-before-close timed out");
                    std::thread::yield_now();
                }
                ProjectClosePoll::SaveRejected(_) => break,
                result => panic!("newer unsaved authoring must keep the Project open: {result:?}"),
            }
        }
        assert!(state.authoring.as_ref().unwrap().is_dirty());
        assert_eq!(state.active_sequence().unwrap().name, "Final editor values");
        assert!(!state.project_lifecycle_blocks_actions());
        state.close_project().expect("admit an explicit discard-close");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn queue_rejected_save_as_acquires_no_target_authority_and_close_drains_admitted_work() {
        let root = unique_root("queue-rejected-save-as");
        let mut state = test_state(&root);
        let original = state.current_project_path().expect("Project path").to_path_buf();
        let rejected_target = root.join("rejected-save-as.mdp");
        let gate = state.project_persistence.gate_next_request();
        let first = state.request_project_save().expect("admit active save");
        gate.wait_until_running();

        let mut admitted = vec![first];
        for _ in 0..PERSISTENCE_QUEUE_CAPACITY {
            admitted.push(state.request_project_save().expect("fill bounded save queue"));
        }
        let rejection = state
            .request_project_save_as(rejected_target.clone())
            .expect_err("Save As beyond the bounded queue must be rejected");
        assert!(rejection.to_string().contains("queue is full"));
        assert_eq!(
            state
                .manual_project_file_destination
                .as_ref()
                .expect("admitted manual destination")
                .project_file(),
            original
        );

        let competing_project = ProjectId::new();
        let competing_lease = claim_project_runtime_lease_for_test(
            &root.join("runtime-roots"),
            &rejected_target,
            competing_project,
        )
        .expect("a rejected Save As must not retain publication-target authority");
        drop(competing_lease);

        let required = *admitted.last().expect("at least one admitted save");
        assert!(state
            .begin_project_close_after_save(required)
            .expect("begin close behind the admitted queue"));
        gate.release();

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match state.poll_project_close() {
                ProjectClosePoll::Pending => {
                    assert!(Instant::now() < deadline, "Project close timed out");
                    std::thread::yield_now();
                }
                ProjectClosePoll::Closed => break,
                unexpected => panic!("unexpected saturated-queue close result: {unexpected:?}"),
            }
        }
        assert!(original.is_file());
        assert!(!rejected_target.exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn explicit_force_close_retires_a_faulted_session_without_accepting_completion() {
        let root = unique_root("force-close-faulted-handoff");
        let mut state = test_state(&root);
        assert!(state.begin_project_close().expect("begin Project close"));
        state.test_poison_project_persistence_admission();

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match state.poll_project_close() {
                ProjectClosePoll::Pending => {
                    assert!(Instant::now() < deadline, "faulted close timed out");
                    std::thread::yield_now();
                }
                ProjectClosePoll::Faulted(reason) => {
                    assert!(reason.contains("changed during quiescence"));
                    break;
                }
                unexpected => panic!("unexpected faulted close result: {unexpected:?}"),
            }
        }
        assert!(state.has_open_project());
        assert!(state.has_project_close_fault());
        state
            .force_close_project_after_fault()
            .expect("explicit force close abandons poisoned Session");
        assert!(!state.has_open_project());
        assert!(!state.project_lifecycle_blocks_actions());
        let _ = fs::remove_dir_all(root);
    }

    fn wait_for_completions(
        state: &AppState,
        request_ids: &[ProjectPersistenceRequestId],
    ) -> HashMap<u64, ProjectPersistenceCompletion> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut completions = HashMap::new();
        while completions.len() < request_ids.len() {
            for completion in state.project_persistence.poll_completions() {
                if request_ids.contains(&completion.request_id) {
                    completions.insert(completion.request_id.get(), completion);
                }
            }
            assert!(
                Instant::now() < deadline,
                "persistence requests did not complete"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        completions
    }

    fn library_generation_roots(runtime_root: &Path) -> BTreeSet<PathBuf> {
        fs::read_dir(runtime_root)
            .expect("read runtime root")
            .map(|entry| entry.expect("runtime entry").path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("library-generation-"))
            })
            .collect()
    }

    fn discovered_candidate(project_file: &Path, autosave_file: &Path) -> CrashRecoveryCandidate {
        let canonical_autosave = mondrian_assets::canonical_native_path(autosave_file).ok();
        discover_crash_recovery_candidates()
            .into_iter()
            .find(|candidate| {
                candidate.project_file == project_file
                    && canonical_autosave.as_ref().is_some_and(|published| {
                        mondrian_assets::canonical_native_path(&candidate.autosave_file)
                            .ok()
                            .as_ref()
                            == Some(published)
                    })
            })
            .expect("exact recovery candidate")
    }

    const CRASH_HELPER_MODE_ENV: &str = "MONDRIAN_TEST_RECOVERY_CRASH_HELPER";
    const CRASH_HELPER_PROJECT_ENV: &str = "MONDRIAN_TEST_RECOVERY_CRASH_PROJECT";
    const CRASH_HELPER_STAGE_ENV: &str = "MONDRIAN_TEST_RECOVERY_CRASH_STAGE";
    const CRASH_HELPER_PREVIOUS_NAME_ENV: &str = "MONDRIAN_TEST_RECOVERY_PREVIOUS_NAME";
    const CRASH_HELPER_TEST: &str = concat!(
        "app::project_lifecycle::persistence_lifecycle_tests::",
        "recovery_crash_writer_subprocess_helper"
    );

    fn recovery_candidates_for_project(project_file: &Path) -> Vec<CrashRecoveryCandidate> {
        discover_crash_recovery_candidates()
            .into_iter()
            .filter(|candidate| candidate.project_file == project_file)
            .collect()
    }

    fn run_recovery_crash_writer(project_file: &Path, stage: u32, previous_name: Option<&str>) {
        let mut command = Command::new(std::env::current_exe().expect("current test binary"));
        command
            .arg(CRASH_HELPER_TEST)
            .arg("--exact")
            .arg("--ignored")
            .arg("--nocapture")
            .env(CRASH_HELPER_MODE_ENV, "1")
            .env(CRASH_HELPER_PROJECT_ENV, project_file)
            .env(CRASH_HELPER_STAGE_ENV, stage.to_string())
            .env(
                TEST_PROJECT_RUNTIME_NAMESPACE_ENV,
                test_project_runtime_namespace().expect("parent test runtime namespace"),
            );
        if let Some(previous_name) = previous_name {
            command.env(CRASH_HELPER_PREVIOUS_NAME_ENV, previous_name);
        } else {
            command.env_remove(CRASH_HELPER_PREVIOUS_NAME_ENV);
        }
        let status = command.status().expect("launch crash-writer subprocess");
        assert!(
            !status.success(),
            "crash-writer subprocess returned normally instead of terminating abnormally"
        );
        assert!(
            !recovery_candidates_for_project(project_file).is_empty(),
            "abnormal termination did not leave a discoverable Recovery Authority"
        );
    }

    #[test]
    #[ignore = "subprocess crash/recovery qualification; intentionally aborts three child processes"]
    fn repeated_process_crashes_preserve_latest_recovery_and_final_save_retires_authority() {
        let root = unique_root("repeated-process-crash-recovery");
        fs::create_dir_all(&root).expect("create crash qualification root");
        let project_file = root.join("repeated-crash.mdp");

        run_recovery_crash_writer(&project_file, 1, None);
        run_recovery_crash_writer(&project_file, 2, Some("Crash Stage 1"));
        run_recovery_crash_writer(&project_file, 3, Some("Crash Stage 2"));

        let candidate = recovery_candidates_for_project(&project_file)
            .into_iter()
            .next()
            .expect("latest recovery candidate");
        let mut recovered = AppState::new();
        recovered
            .open_project_from_autosave_snapshot(candidate)
            .expect("recover after repeated abnormal termination");
        assert_eq!(
            recovered.active_sequence().map(|sequence| sequence.name.as_str()),
            Some("Crash Stage 3")
        );
        assert!(recovered.has_unsaved_project_changes());
        let runtime_root = recovered
            .authoring
            .as_ref()
            .expect("recovered session")
            .runtime_root()
            .to_path_buf();

        recovered
            .save_project_file()
            .expect("cover repeated-crash recovery with a durable manual save");
        assert!(
            recovery_candidates_for_project(&project_file).is_empty(),
            "covering manual save must retire every repeated-crash recovery point"
        );
        recovered.close_project().expect("close recovered Project");
        let _ = fs::remove_dir_all(runtime_root);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    #[ignore = "child entrypoint for repeated process-crash qualification"]
    fn recovery_crash_writer_subprocess_helper() {
        if std::env::var_os(CRASH_HELPER_MODE_ENV).as_deref() != Some(std::ffi::OsStr::new("1")) {
            return;
        }
        let project_file = PathBuf::from(
            std::env::var_os(CRASH_HELPER_PROJECT_ENV).expect("crash helper Project path"),
        );
        let stage = std::env::var(CRASH_HELPER_STAGE_ENV)
            .expect("crash helper stage")
            .parse::<u32>()
            .expect("numeric crash helper stage");
        let mut state = AppState::new();
        if stage == 1 {
            state
                .create_new_project_at(
                    project_file.clone(),
                    "Repeated Crash Recovery",
                    1920,
                    1080,
                    Rational::new(25, 1),
                )
                .expect("create crash qualification Project");
        } else {
            let candidate = recovery_candidates_for_project(&project_file)
                .into_iter()
                .next()
                .expect("crash helper recovery candidate");
            state
                .open_project_from_autosave_snapshot(candidate)
                .expect("crash helper recovery open");
            let previous_name = std::env::var(CRASH_HELPER_PREVIOUS_NAME_ENV)
                .expect("previous recovered Sequence name");
            assert_eq!(
                state.active_sequence().map(|sequence| sequence.name.as_str()),
                Some(previous_name.as_str()),
                "each crash cycle must resume the preceding durable Recovery Authority"
            );
        }
        let sequence_id = state.active_sequence().expect("active Sequence").id;
        state
            .rename_sequence(sequence_id, format!("Crash Stage {stage}"))
            .expect("commit crash-stage edit");
        state
            .write_autosave_snapshot(8, 30)
            .expect("durably publish crash-stage recovery point");

        std::process::abort();
    }

    fn finish_requested_project_open(state: &mut AppState) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while state.has_pending_project_open() {
            state.poll_project_open();
            assert!(Instant::now() < deadline, "Open completion timed out");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn requested_open_keeps_old_session_until_worker_completes() {
        let root = unique_root("async-open");
        let mut state = test_state(&root);
        state.save_project_file().expect("save original");
        let old = state.authoring.as_ref().expect("old Session");
        let session_id = old.session_id();
        let project_file = old.project_file().to_path_buf();
        let old_library = Arc::clone(old.asset_library());
        let old_root = old_library.database_path().parent().expect("library root").to_path_buf();
        let lease_id = state.project_runtime_lease.as_ref().expect("lease").id();
        let gate = state.project_persistence.gate_next_request();
        state.request_project_open(project_file).expect("admit Open");
        let deadline = Instant::now() + Duration::from_secs(10);
        while matches!(
            state.pending_project_open.as_ref().map(|open| &open.phase),
            Some(PendingProjectOpenPhase::Quiescing { .. })
        ) {
            state.poll_project_open();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        gate.wait_until_running();
        assert!(
            state.poll_project_open().is_none(),
            "gated filesystem work must not block App polling"
        );
        assert_eq!(
            state.authoring.as_ref().expect("unchanged Session").session_id(),
            session_id
        );
        assert!(state.project_lifecycle_blocks_actions());
        assert!(state.dispatch_action(mondrian_editor_state::Action::Play).is_err());
        assert!(state.open_project_file(root.join("other.mdp")).is_err());
        gate.release();
        finish_requested_project_open(&mut state);
        assert_ne!(
            state.authoring.as_ref().expect("installed Session").session_id(),
            session_id
        );
        assert_eq!(
            state.project_runtime_lease.as_ref().expect("same lease").id(),
            lease_id
        );
        assert!(old_root.is_dir(), "external old library must remain named");
        assert!(!state.project_lifecycle_blocks_actions());
        drop(old_library);
        state.collect_released_project_libraries();
        assert!(!old_root.exists());
        state.close_project().expect("close Project");
        drop(state);
        fs::remove_dir_all(&root).expect("remove owned test root");
    }

    #[test]
    fn requested_open_failure_resumes_old_generation_and_preserves_history() {
        let root = unique_root("async-open-failure");
        let mut state = test_state(&root);
        state.save_project_file().expect("save original");
        let old = state.authoring.as_ref().expect("Session");
        let session_id = old.session_id();
        let runtime = old.runtime_root().to_path_buf();
        let project_file = old.project_file().to_path_buf();
        let sequence = old.active_sequence().expect("sequence").id;
        state.rename_sequence(sequence, "Retained undo".to_owned()).expect("edit");
        let history = state.authoring_history().expect("history").diagnostics();
        let generations = library_generation_roots(&runtime);
        let invalid = root.join("invalid.mdp");
        let invalid_library = root.join("invalid.db");
        fs::write(&invalid_library, b"not a SQLite database").expect("invalid SQLite");
        save_project_archive(
            state.authoring.as_ref().expect("Session").document(),
            &invalid_library,
            &invalid,
        )
        .expect("archive with invalid embedded database");
        state.request_project_open(invalid).expect("admit validation");
        finish_requested_project_open(&mut state);
        let current = state.authoring.as_ref().expect("original retained");
        assert_eq!(current.session_id(), session_id);
        assert_eq!(current.project_file(), project_file);
        assert_eq!(
            state.authoring_history().expect("history").diagnostics(),
            history
        );
        assert_eq!(library_generation_roots(&runtime), generations);
        assert!(state.status_hint.as_ref().is_some_and(|(_, error)| *error));
        assert!(!state.project_lifecycle_blocks_actions());
        state.save_project_file().expect("exact persistence admission resumed");
        state.close_project().expect("close");
        drop(state);
        fs::remove_dir_all(&root).expect("remove owned test root");
    }

    #[test]
    fn requested_open_waits_for_save_barrier_and_can_close_without_installing() {
        let root = unique_root("async-open-save-barrier");
        let mut state = test_state(&root);
        state.save_project_file().expect("save baseline");
        let session = state.authoring.as_ref().expect("Session");
        let project_file = session.project_file().to_path_buf();
        let sequence = session.active_sequence().expect("sequence").id;
        state.rename_sequence(sequence, "Saved before Open".to_owned()).expect("edit");
        let gate = state.project_persistence.gate_next_request();
        state.request_project_save().expect("admit save");
        gate.wait_until_running();
        state.request_project_open(project_file.clone()).expect("admit Open");
        assert!(
            state.poll_project_open().is_none(),
            "Open may not bypass pending save"
        );
        assert!(state.begin_project_close().expect("cancel Open and close"));
        assert_eq!(state.poll_project_close(), ProjectClosePoll::Pending);
        gate.release();
        let receipt = state.shutdown_for_endurance(Instant::now() + Duration::from_secs(10));
        assert!(receipt.project.all_resources_released(), "{receipt:?}");
        assert!(receipt.project.pending_open_was_active);
        assert!(
            receipt.project_persistence.lifecycle_closed(),
            "{receipt:?}"
        );
        let loaded = load_project_archive(&project_file, &root.join("verify"))
            .expect("independently reopen durable save");
        assert_eq!(
            loaded.document.sequences.active().expect("sequence").name,
            "Saved before Open"
        );
        fs::remove_dir_all(&root).expect("remove owned test root");
    }

    #[test]
    fn requested_open_failed_barrier_admission_keeps_old_session_frozen() {
        let root = unique_root("async-open-barrier-fault");
        let mut state = test_state(&root);
        let old = state.authoring.as_ref().expect("Session");
        let path = old.project_file().to_path_buf();
        let session_id = old.session_id();
        state.test_poison_project_persistence_admission();
        assert!(state.request_project_open(path).is_err());
        assert!(state.has_project_close_fault());
        assert!(state.project_lifecycle_blocks_actions());
        assert!(!state.has_pending_project_open());
        assert_eq!(
            state.authoring.as_ref().expect("old Session").session_id(),
            session_id
        );
        assert!(state.dispatch_action(mondrian_editor_state::Action::Play).is_err());
        state
            .force_close_project_after_fault()
            .expect("explicit authorized fault detach");
        let receipt = state.shutdown_for_endurance(Instant::now() + Duration::from_secs(10));
        assert!(receipt.project.all_resources_released(), "{receipt:?}");
        assert!(
            receipt.project_persistence.lifecycle_closed(),
            "{receipt:?}"
        );
        fs::remove_dir_all(&root).expect("remove owned test root");
    }

    #[test]
    fn requested_cold_open_cancel_keeps_worker_ownership_until_return() {
        let root = unique_root("async-cold-open-cancel");
        fs::create_dir_all(&root).expect("test root");
        let mut state = AppState::new();
        let gate = state.project_persistence.gate_next_request();
        state.request_project_open(root.join("not-read.mdp")).expect("admit Open");
        gate.wait_until_running();
        assert!(state.begin_project_close().expect("cancel cold Open"));
        assert_eq!(state.poll_project_close(), ProjectClosePoll::Pending);
        assert!(state.has_pending_project_open());
        assert!(!state.has_open_project());
        assert_eq!(
            state.project_persistence.endurance_runtime_facts().owned_resources,
            1
        );
        gate.release();
        let receipt = state.shutdown_for_endurance(Instant::now() + Duration::from_secs(10));
        assert!(receipt.project.pending_open_was_active);
        assert!(receipt.project.pending_open_released);
        assert!(receipt.project.all_resources_released(), "{receipt:?}");
        assert!(
            receipt.project_persistence.lifecycle_closed(),
            "{receipt:?}"
        );
        assert_eq!(receipt.project_persistence.cumulative_failures, 0);
        fs::remove_dir_all(&root).expect("remove owned test root");
    }

    #[test]
    fn requested_open_cancel_drops_completed_candidate_before_close_receipt() {
        let root = unique_root("async-open-completed-cancel");
        let mut state = test_state(&root);
        state.save_project_file().expect("save");
        let old = state.authoring.as_ref().expect("Session");
        let path = old.project_file().to_path_buf();
        let runtime = old.runtime_root().to_path_buf();
        state.request_project_open(path).expect("admit Open");
        let deadline = Instant::now() + Duration::from_secs(10);
        while matches!(
            state.pending_project_open.as_ref().map(|open| &open.phase),
            Some(PendingProjectOpenPhase::Quiescing { .. })
        ) {
            state.poll_project_open();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        // Wait on owner facts without consuming the result. The candidate is
        // now in the capacity-one result channel rather than worker execution.
        while state.project_persistence.endurance_runtime_facts().owned_resources != 0 {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            runtime.join("library").is_dir(),
            "old SQLite must remain named"
        );
        assert_eq!(library_generation_roots(&runtime).len(), 1);
        let snapshot = state.background_endurance_snapshot().expect("owner snapshot");
        assert!(snapshot.infrastructure.owned_resource_units >= 1);
        assert!(state.begin_project_close().expect("cancel completed Open"));
        assert_eq!(state.poll_project_close(), ProjectClosePoll::Closed);
        assert!(!state.has_open_project());
        assert!(!state.has_pending_project_open());
        assert!(library_generation_roots(&runtime).is_empty());
        let receipt = state.shutdown_for_endurance(Instant::now() + Duration::from_secs(10));
        assert!(receipt.project.all_resources_released(), "{receipt:?}");
        assert!(
            receipt.project_persistence.lifecycle_closed(),
            "{receipt:?}"
        );
        fs::remove_dir_all(&root).expect("remove owned test root");
    }

    #[test]
    fn same_project_reopen_keeps_retired_library_until_the_last_arc_drops() {
        let root = unique_root("same-project-reopen");
        let mut state = test_state(&root);
        state.save_project_file().expect("establish saved archive");
        let project_file = state.authoring.as_ref().expect("session").project_file().to_path_buf();
        let runtime_root = state.authoring.as_ref().expect("session").runtime_root().to_path_buf();
        let lease_id = state.project_runtime_lease.as_ref().expect("lease").id();
        let old_library = Arc::clone(state.authoring.as_ref().expect("session").asset_library());
        let old_library_root =
            old_library.database_path().parent().expect("library root").to_path_buf();

        state.open_project_file(project_file).expect("reopen the same Project");

        let new_library_root = state
            .authoring
            .as_ref()
            .expect("reopened session")
            .asset_library()
            .database_path()
            .parent()
            .expect("new library root")
            .to_path_buf();
        assert_ne!(new_library_root, old_library_root);
        assert_eq!(
            state.project_runtime_lease.as_ref().expect("reused lease").id(),
            lease_id
        );
        assert_eq!(
            state.authoring.as_ref().expect("reopened session").runtime_root(),
            runtime_root
        );

        state.collect_released_project_libraries();
        assert!(old_library_root.is_dir());
        drop(old_library);
        state.collect_released_project_libraries();
        assert!(!old_library_root.exists());
        assert!(new_library_root.is_dir());

        state.close_project().expect("close project");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn failed_library_candidate_resumes_previous_session_and_persistence_generation() {
        let root = unique_root("failed-library-candidate");
        let mut state = test_state(&root);
        state.save_project_file().expect("establish saved archive");
        let sequence_id = state.active_sequence().expect("active Sequence").id;
        state
            .rename_sequence(sequence_id, "Undoable Name")
            .expect("create authoring history");
        let original_session_id = state.authoring.as_ref().expect("session").session_id();
        let original_project_file =
            state.authoring.as_ref().expect("session").project_file().to_path_buf();
        let original_history = state.authoring_history().expect("history").diagnostics();
        let runtime_root = state.authoring.as_ref().expect("session").runtime_root().to_path_buf();
        let generations_before = library_generation_roots(&runtime_root);

        let invalid_library = root.join("invalid-library.db");
        fs::write(&invalid_library, b"not a SQLite database").expect("invalid library fixture");
        let invalid_archive = root.join("invalid-library.mdp");
        save_project_archive(
            state.authoring.as_ref().expect("session").document(),
            &invalid_library,
            &invalid_archive,
        )
        .expect("package structurally valid archive");

        let error = state
            .open_project_file(invalid_archive)
            .expect_err("invalid embedded SQLite must reject the candidate");
        assert!(!error.to_string().is_empty());
        let session = state.authoring.as_ref().expect("original session remains");
        assert_eq!(session.session_id(), original_session_id);
        assert_eq!(session.project_file(), original_project_file);
        assert_eq!(
            session.active_sequence().expect("active Sequence").name,
            "Undoable Name"
        );
        assert_eq!(
            state.authoring_history().expect("history").diagnostics(),
            original_history
        );
        assert_eq!(
            library_generation_roots(&runtime_root),
            generations_before,
            "failed candidate must leave no untracked immutable generation"
        );

        state
            .save_project_file()
            .expect("resumed persistence generation accepts a later save");
        state.close_project().expect("close project");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn closed_project_can_be_reopened_immediately_without_a_runtime_lease_race() {
        let root = unique_root("close-immediate-reopen");
        let project_file = root.join("project.mdp");
        let mut first = AppState::new();
        first
            .create_new_project_at(
                project_file.clone(),
                "Immediate Reopen",
                1920,
                1080,
                Rational::new(25, 1),
            )
            .expect("create project");
        let project_id = first.authoring.as_ref().expect("session").project_id();
        let first_session_id = first.authoring.as_ref().expect("session").session_id();
        let runtime_root = first.authoring.as_ref().expect("session").runtime_root().to_path_buf();

        first.close_project().expect("close project");
        let mut second = AppState::new();
        second
            .open_project_file(project_file)
            .expect("immediate reopen in a fresh AppState");
        let reopened = second.authoring.as_ref().expect("reopened session");
        assert_eq!(reopened.project_id(), project_id);
        assert_eq!(reopened.runtime_root(), runtime_root);
        assert_ne!(reopened.session_id(), first_session_id);

        second.close_project().expect("close reopened project");
        drop(second);
        drop(first);
        let _ = fs::remove_dir_all(&runtime_root);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn ordinary_open_of_a_same_id_copy_uses_its_own_path_paired_runtime_root() {
        let root = unique_root("same-id-copy-open");
        let source_file = root.join("source.mdp");
        let copy_file = root.join("copy.mdp");
        let mut state = AppState::new();
        state
            .create_new_project_at(
                source_file.clone(),
                "Source",
                1920,
                1080,
                Rational::new(25, 1),
            )
            .expect("create source Project");
        let project_id = state.authoring.as_ref().expect("source session").project_id();
        let source_runtime =
            state.authoring.as_ref().expect("source session").runtime_root().to_path_buf();
        let retained_source_library =
            Arc::clone(state.authoring.as_ref().expect("source session").asset_library());
        fs::copy(&source_file, &copy_file).expect("copy Project archive with the same ProjectId");

        state
            .open_project_file(copy_file.clone())
            .expect("open same-ID filesystem copy in the coordinated process");

        let opened = state.authoring.as_ref().expect("copy session");
        let copy_runtime = opened.runtime_root().to_path_buf();
        assert_eq!(opened.project_id(), project_id);
        assert_eq!(opened.project_file(), copy_file);
        assert_ne!(copy_runtime, source_runtime);
        let expected_copy_runtime = mondrian_assets::canonical_native_path(
            &project_runtime_root_for_project(&copy_file, project_id)
                .expect("derive copy paired root"),
        )
        .expect("canonical copy paired root");
        assert_eq!(copy_runtime, expected_copy_runtime);
        assert!(
            retained_source_library.database_path().is_file(),
            "the retired source generation remains immutable while external Arcs exist"
        );

        state.close_project().expect("close copy");
        drop(retained_source_library);
        drop(state);
        let mut reopened = AppState::new();
        reopened
            .open_project_file(copy_file)
            .expect("logical authority releases after every coordinated root lease drops");
        assert_eq!(
            reopened.authoring.as_ref().expect("reopened copy").runtime_root(),
            copy_runtime
        );
        reopened.close_project().expect("close reopened copy");

        let _ = fs::remove_dir_all(source_runtime);
        let _ = fs::remove_dir_all(copy_runtime);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn failed_initial_publication_leaves_the_previous_project_fully_active() {
        let root = unique_root("atomic-project-create");
        let mut state = test_state(&root);
        state.save_project_file().expect("establish old baseline");
        let sequence_id = state.active_sequence().expect("active Sequence").id;
        state
            .rename_sequence(sequence_id, "Previous Project State")
            .expect("create old history");
        let old_session_id = state.authoring.as_ref().expect("old session").session_id();
        let old_project_file =
            state.authoring.as_ref().expect("old session").project_file().to_path_buf();
        let old_lease_id = state.project_runtime_lease.as_ref().expect("old lease").id();
        let old_history = state.authoring_history().expect("old history").diagnostics();
        let new_project_file = root.join("new-project.mdp");
        state
            .project_persistence
            .fail_next_submission_for_test("injected initial publication failure");

        let error = state
            .create_new_project_at(
                new_project_file.clone(),
                "Must Not Install",
                1920,
                1080,
                Rational::new(25, 1),
            )
            .expect_err("failed first publication must abort Project replacement");

        assert!(error.to_string().contains("injected initial publication failure"));
        let session = state.authoring.as_ref().expect("old session remains");
        assert_eq!(session.session_id(), old_session_id);
        assert_eq!(session.project_file(), old_project_file);
        assert_eq!(
            session.active_sequence().expect("active Sequence").name,
            "Previous Project State"
        );
        assert_eq!(
            state.project_runtime_lease.as_ref().expect("old lease").id(),
            old_lease_id
        );
        assert_eq!(
            state.authoring_history().expect("old history").diagnostics(),
            old_history
        );
        assert!(!new_project_file.exists());
        let candidate_runtime_roots = project_runtime_roots_for_path_for_test(&new_project_file)
            .expect("enumerate prepared runtime payloads");
        assert!(!candidate_runtime_roots.is_empty());
        for runtime_root in &candidate_runtime_roots {
            assert!(
                library_generation_roots(runtime_root).is_empty(),
                "failed prepared Session must not retain a library generation"
            );
        }
        state
            .save_project_file()
            .expect("old persistence admission was resumed exactly");

        state.close_project().expect("close old project");
        for runtime_root in candidate_runtime_roots {
            let _ = fs::remove_dir_all(runtime_root);
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn concurrent_entry_creation_cannot_be_overwritten_by_initial_project_publication() {
        let root = unique_root("atomic-project-create-race");
        let mut state = test_state(&root);
        state.save_project_file().expect("establish old baseline");
        let sequence_id = state.active_sequence().expect("active Sequence").id;
        state
            .rename_sequence(sequence_id, "Previous Project State")
            .expect("create old history");
        let old_session_id = state.authoring.as_ref().expect("old session").session_id();
        let old_project_file =
            state.authoring.as_ref().expect("old session").project_file().to_path_buf();
        let old_lease_id = state.project_runtime_lease.as_ref().expect("old lease").id();
        let old_history = state.authoring_history().expect("old history").diagnostics();
        let new_project_file = root.join("concurrently-created.mdp");
        let external_bytes = b"external directory entry must survive".to_vec();
        let gate = state.project_persistence.gate_next_request();
        let racer_target = new_project_file.clone();
        let racer_bytes = external_bytes.clone();
        let racer = std::thread::spawn(move || {
            gate.wait_until_running();
            fs::write(&racer_target, racer_bytes).expect("create competing directory entry");
            gate.release();
        });

        let error = state
            .create_new_project_at(
                new_project_file.clone(),
                "Must Not Replace",
                1920,
                1080,
                Rational::new(25, 1),
            )
            .expect_err("create-only publication must reject the competing entry");
        racer.join().expect("competing publisher");

        assert!(
            !error.to_string().is_empty(),
            "publication rejection must preserve a diagnostic"
        );
        assert_eq!(
            fs::read(&new_project_file).expect("read competing entry"),
            external_bytes,
            "the final publication operation must never replace a newly created entry"
        );
        let session = state.authoring.as_ref().expect("old session remains");
        assert_eq!(session.session_id(), old_session_id);
        assert_eq!(session.project_file(), old_project_file);
        assert_eq!(
            session.active_sequence().expect("active Sequence").name,
            "Previous Project State"
        );
        assert_eq!(
            state.project_runtime_lease.as_ref().expect("old lease").id(),
            old_lease_id
        );
        assert_eq!(
            state.authoring_history().expect("old history").diagnostics(),
            old_history
        );
        let candidate_runtime_roots = project_runtime_roots_for_path_for_test(&new_project_file)
            .expect("enumerate prepared runtime payloads");
        assert!(!candidate_runtime_roots.is_empty());
        for runtime_root in &candidate_runtime_roots {
            assert!(
                library_generation_roots(runtime_root).is_empty(),
                "rejected publication must not retain a library generation"
            );
        }
        state
            .save_project_file()
            .expect("old persistence generation resumes after rejection");

        state.close_project().expect("close old project");
        let _ = fs::remove_file(new_project_file);
        for runtime_root in candidate_runtime_roots {
            let _ = fs::remove_dir_all(runtime_root);
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn save_as_establishment_blocks_following_saves_from_overwriting_a_competing_entry() {
        let root = unique_root("save-as-establishment-race");
        let mut state = test_state(&root);
        let original_project_file =
            state.authoring.as_ref().expect("session").project_file().to_path_buf();
        let target = root.join("new-canonical.mdp");
        let external_bytes = b"competing Save As entry must survive".to_vec();
        let gate = state.project_persistence.gate_next_request();

        let establish_id = state
            .request_project_save_as(target.clone())
            .expect("admit Save As establishment");
        let following_id =
            state.request_project_save().expect("admit ordinary Save behind establishment");
        let racer_target = target.clone();
        let racer_bytes = external_bytes.clone();
        let racer = std::thread::spawn(move || {
            gate.wait_until_running();
            fs::write(&racer_target, racer_bytes).expect("create competing entry");
            gate.release();
        });
        let mut completions = wait_for_completions(&state, &[establish_id, following_id]);
        racer.join().expect("competing publisher");

        assert!(
            completions
                .remove(&establish_id.get())
                .expect("establishment completion")
                .result
                .is_err(),
            "the establishment request must reject the competing entry"
        );
        assert!(
            completions
                .remove(&following_id.get())
                .expect("following Save completion")
                .result
                .is_err(),
            "a dependent Save must not downgrade failed establishment to replacement"
        );
        assert_eq!(
            fs::read(&target).expect("read competing entry"),
            external_bytes
        );
        assert_eq!(
            state.authoring.as_ref().expect("session").project_file(),
            original_project_file
        );

        fs::remove_file(&target).expect("remove competing entry");
        let retry_id =
            state.request_project_save().expect("retry retained create-only destination");
        state
            .wait_for_persistence_request(retry_id)
            .expect("retry establishes the destination after it becomes free");
        assert_eq!(
            state.authoring.as_ref().expect("session").project_file(),
            target
        );

        state.close_project().expect("close project");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn failed_autosave_releases_the_scheduler_for_retry() {
        let root = unique_root("retry");
        let mut state = test_state(&root);
        let runtime_root = state.authoring.as_ref().expect("session").runtime_root().to_path_buf();
        fs::write(runtime_root.join("autosave"), b"blocks-directory")
            .expect("blocking autosave path");

        state.submit_autosave(2, 7).expect("admit failing autosave");
        let deadline = Instant::now() + Duration::from_secs(10);
        while state.autosave_in_flight_request.is_some() {
            state.poll_project_persistence();
            assert!(
                Instant::now() < deadline,
                "failed autosave did not complete"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!state.authoring.as_ref().expect("session").is_current_autosaved());
        assert!(state.notifications.iter().any(|notification| {
            notification.message.id == "notification-autosave-failed"
                && notification.severity == super::notifications::AppNotificationSeverity::Error
        }));

        fs::remove_file(runtime_root.join("autosave")).expect("remove blocker");
        assert!(state.save_recovery().is_some_and(|issue| issue.autosave));
        state
            .dispatch_action(crate::app::ui_actions::project_retry_autosave_action())
            .expect("retry autosave");
        let deadline = Instant::now() + Duration::from_secs(10);
        while state.autosave_in_flight_request.is_some() {
            state.poll_project_persistence();
            assert!(Instant::now() < deadline, "retry autosave did not complete");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(state.authoring.as_ref().expect("session").is_current_autosaved());
        assert!(state.save_recovery().is_none());
        assert!(
            state.has_unsaved_project_changes(),
            "retrying autosave must leave manual edits dirty"
        );
        state.close_project().expect("close project");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn polled_manual_save_emits_one_terminal_notification() {
        let root = unique_root("manual-notification");
        let mut state = test_state(&root);
        state.request_project_save().expect("submit manual save");
        let deadline = Instant::now() + Duration::from_secs(10);
        while state
            .notifications
            .iter()
            .all(|notification| notification.message.id != "notification-save-complete")
        {
            state.poll_project_persistence();
            assert!(Instant::now() < deadline, "manual save did not complete");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            state
                .notifications
                .iter()
                .filter(|notification| notification.message.id == "notification-save-complete")
                .count(),
            1
        );
        state.poll_project_persistence();
        assert_eq!(
            state
                .notifications
                .iter()
                .filter(|notification| notification.message.id == "notification-save-complete")
                .count(),
            1
        );
        state.close_project().expect("close project");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn current_manual_save_durably_retires_recovery_points() {
        let root = unique_root("retire-current");
        let mut state = test_state(&root);
        let runtime_root = state.authoring.as_ref().expect("session").runtime_root().to_path_buf();

        let autosave = state.write_autosave_snapshot(4, 7).expect("write autosave");
        assert!(autosave.is_file());
        assert!(AppState::autosave_manifest_path(&runtime_root).is_file());

        state.save_project_file().expect("manual save");
        assert!(!state.has_unsaved_project_changes());
        assert!(
            !autosave.exists(),
            "current manual save must retire covered recovery archive"
        );
        let manifest: serde_json::Value = serde_json::from_slice(
            &fs::read(AppState::autosave_manifest_path(&runtime_root)).expect("retired manifest"),
        )
        .expect("valid retired manifest");
        assert_eq!(
            manifest["snapshots"].as_array().map(Vec::len),
            Some(0),
            "retirement must first publish an empty canonical manifest"
        );
        state.close_project().expect("close project");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn storage_exhaustion_keeps_project_open_and_preserves_recovery_authority() {
        let root = unique_root("retain-recovery-on-storage-exhaustion");
        let mut state = test_state(&root);
        let runtime_root = state.authoring.as_ref().expect("session").runtime_root().to_path_buf();
        let autosave = state.write_autosave_snapshot(4, 7).expect("write autosave");
        let manifest_path = AppState::autosave_manifest_path(&runtime_root);
        let manifest_before = fs::read(&manifest_path).expect("recovery manifest");
        state
            .project_persistence
            .fail_next_worker_io_for_test(std::io::ErrorKind::StorageFull);

        let request = state.request_project_save().expect("submit manual save");
        let error = state
            .wait_for_persistence_request(request)
            .expect_err("storage exhaustion must fail manual save");

        assert!(error.to_string().contains("StorageExhausted"));
        assert!(state.has_open_project());
        assert!(state.has_unsaved_project_changes());
        assert!(autosave.is_file());
        assert_eq!(
            fs::read(&manifest_path).expect("preserved recovery manifest"),
            manifest_before,
            "failed manual save must not rewrite or retire Recovery Authority"
        );
        assert_eq!(
            state.save_recovery().unwrap().category,
            ProjectPersistenceFailureCategory::StorageExhausted
        );
        assert!(state.save_retry_available());
        let request = state.request_project_save().expect("retry on same target");
        state.wait_for_persistence_request(request).expect("retry");
        assert!(state.save_recovery().is_none());
        assert!(!state.has_unsaved_project_changes());
        state.close_project().expect("close project");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn stale_manual_completion_cannot_retire_newer_recovery_authority() {
        let root = unique_root("retain-on-stale-save");
        let mut state = test_state(&root);
        let runtime_root = state.authoring.as_ref().expect("session").runtime_root().to_path_buf();
        let autosave = state.write_autosave_snapshot(4, 7).expect("write autosave");
        let request_id = state.request_project_save().expect("submit manual save");

        state
            .authoring
            .as_mut()
            .expect("session")
            .edit_active_sequence("edit-after-save-snapshot", |sequence| {
                sequence.name = "Newer Author State".to_owned();
                Ok(())
            })
            .expect("commit newer author state");
        state.wait_for_persistence_request(request_id).expect("wait stale manual save");

        assert!(state.has_unsaved_project_changes());
        assert!(
            autosave.is_file(),
            "a stale manual completion must not remove recovery authority"
        );
        let manifest: serde_json::Value = serde_json::from_slice(
            &fs::read(AppState::autosave_manifest_path(&runtime_root)).expect("recovery manifest"),
        )
        .expect("valid recovery manifest");
        assert_eq!(manifest["snapshots"].as_array().map(Vec::len), Some(1));
        state.close_project().expect("close project");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn stale_save_as_rebinds_recovery_without_moving_the_live_runtime() {
        let root = unique_root("rebind-stale-save-as");
        let target = root.join("save-as.mdp");
        let mut state = AppState::new();
        state
            .create_new_project_at(
                root.join("project.mdp"),
                "Recovery Rebind",
                1920,
                1080,
                Rational::new(25, 1),
            )
            .expect("create production-lifecycle Project");
        let sequence_id = state.active_sequence().expect("active Sequence").id;
        state
            .rename_sequence(sequence_id, "Dirty Before Recovery")
            .expect("create recoverable author state");
        let runtime_root = state.authoring.as_ref().expect("session").runtime_root().to_path_buf();
        let first_autosave = state.write_autosave_snapshot(4, 7).expect("first autosave");
        let request_id = state.request_project_save_as(target.clone()).expect("submit save as");

        state
            .authoring
            .as_mut()
            .expect("session")
            .edit_active_sequence("edit-after-save-as-snapshot", |sequence| {
                sequence.name = "Unsaved After Save As".to_owned();
                Ok(())
            })
            .expect("commit newer author state");
        state.wait_for_persistence_request(request_id).expect("wait stale save as");

        let session = state.authoring.as_ref().expect("session");
        assert_eq!(session.project_file(), target);
        assert_eq!(session.runtime_root(), runtime_root);
        assert!(session.is_dirty());
        let manifest_path = AppState::autosave_manifest_path(&runtime_root);
        let rebound: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest_path).expect("rebound manifest"))
                .expect("valid rebound manifest");
        assert_eq!(rebound["project_file"], target.to_string_lossy().as_ref());
        assert_eq!(rebound["snapshots"].as_array().map(Vec::len), Some(1));
        assert!(first_autosave.is_file());

        let second_autosave = state.write_autosave_snapshot(4, 7).expect("second autosave");
        assert!(second_autosave.is_file());
        let candidate = discovered_candidate(&target, &second_autosave);
        let mut blocked = AppState::new();
        let contention = blocked
            .open_project_from_autosave_snapshot(candidate.clone())
            .expect_err("a live Project Session must exclude recovery in another AppState");
        assert!(contention.to_string().contains("already leased"));
        state.close_project().expect("close project");

        let mut recovered = AppState::new();
        recovered
            .open_project_from_autosave_snapshot(candidate)
            .expect("recover through rebound authority");
        let recovered_session = recovered.authoring.as_ref().expect("recovered session");
        assert_eq!(recovered_session.runtime_root(), runtime_root);
        assert!(recovered_session.is_dirty());

        recovered.save_project_file().expect("save recovered project");
        assert!(!first_autosave.exists());
        assert!(!second_autosave.exists());
        let retired: serde_json::Value =
            serde_json::from_slice(&fs::read(manifest_path).expect("retired manifest"))
                .expect("valid retired manifest");
        assert_eq!(retired["project_file"], target.to_string_lossy().as_ref());
        assert_eq!(retired["snapshots"].as_array().map(Vec::len), Some(0));
        recovered.close_project().expect("close recovered project");
        let _ = fs::remove_dir_all(runtime_root);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn save_admitted_during_save_as_targets_the_new_destination_and_cleans_exactly_that_file() {
        let root = unique_root("save-during-save-as");
        let target = root.join("new-canonical.mdp");
        let mut state = test_state(&root);
        let old_project_file =
            state.authoring.as_ref().expect("session").project_file().to_path_buf();
        let autosave = state.write_autosave_snapshot(4, 7).expect("recovery point");
        let save_as_id = state.request_project_save_as(target.clone()).expect("admit Save As");

        state
            .authoring
            .as_mut()
            .expect("session")
            .edit_active_sequence("edit-while-save-as-is-in-flight", |sequence| {
                sequence.name = "Saved Only At New Destination".to_owned();
                Ok(())
            })
            .expect("commit interleaved edit");
        let save_id = state.request_project_save().expect("admit following Save");

        let mut completions = wait_for_completions(&state, &[save_as_id, save_id]);
        let save_as_completion = completions.remove(&save_as_id.get()).expect("Save As completion");
        let save_completion = completions.remove(&save_id.get()).expect("Save completion");
        let (save_as_destination, save_destination) =
            match (&save_as_completion.purpose, &save_completion.purpose) {
                (
                    ProjectPersistencePurpose::Manual { destination: save_as_destination },
                    ProjectPersistencePurpose::Manual { destination: save_destination },
                ) => (save_as_destination, save_destination),
                _ => panic!("both requests must be manual publications"),
            };
        assert_eq!(save_as_destination, save_destination);
        assert_eq!(save_destination.project_file(), target);

        assert_eq!(
            state
                .apply_persistence_completion(save_as_completion)
                .expect("apply Save As completion"),
            PersistenceCompletionDisposition::Applied
        );
        assert!(state.has_unsaved_project_changes());
        assert!(autosave.is_file(), "stale Save As may only rebind recovery");
        assert_eq!(
            state.authoring.as_ref().expect("session").project_file(),
            target
        );

        assert_eq!(
            state
                .apply_persistence_completion(save_completion)
                .expect("apply covering Save completion"),
            PersistenceCompletionDisposition::Applied
        );
        assert!(!state.has_unsaved_project_changes());
        assert!(
            !autosave.exists(),
            "only the completion that covers the interleaved edit may retire recovery"
        );
        assert!(
            !old_project_file.exists(),
            "the following Save must never publish the newer snapshot to the pre-Save-As path"
        );

        let extracted = root.join("verify-new-canonical");
        let loaded = load_project_archive(&target, &extracted).expect("open new canonical archive");
        assert_eq!(
            loaded.document.sequences.active().expect("active Sequence").name,
            "Saved Only At New Destination"
        );
        state.close_project().expect("close project");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn reverse_completion_application_cannot_regress_a_newer_same_destination_save() {
        let root = unique_root("reverse-save-completions");
        let target = root.join("new-canonical.mdp");
        let mut state = test_state(&root);
        let save_as_id = state.request_project_save_as(target.clone()).expect("admit Save As");
        state
            .authoring
            .as_mut()
            .expect("session")
            .edit_active_sequence("edit-before-following-save", |sequence| {
                sequence.name = "Newer Same Destination".to_owned();
                Ok(())
            })
            .expect("commit newer state");
        let save_id = state.request_project_save().expect("admit following Save");
        let mut completions = wait_for_completions(&state, &[save_as_id, save_id]);
        let older = completions.remove(&save_as_id.get()).expect("older completion");
        let newer = completions.remove(&save_id.get()).expect("newer completion");

        assert_eq!(
            state.apply_persistence_completion(newer).expect("apply newer completion first"),
            PersistenceCompletionDisposition::Applied
        );
        assert_eq!(
            state
                .apply_persistence_completion(older)
                .expect("older completion is already covered"),
            PersistenceCompletionDisposition::SatisfiedByNewerPublication
        );
        let session = state.authoring.as_ref().expect("session");
        assert_eq!(session.project_file(), target);
        assert!(!session.is_dirty());
        assert_eq!(
            session.active_sequence().expect("active Sequence").name,
            "Newer Same Destination"
        );
        state.close_project().expect("close project");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn failed_save_as_keeps_its_admitted_destination_for_an_ordinary_save_retry() {
        let root = unique_root("failed-save-as-retry");
        let blocked_parent = root.join("blocked-parent");
        fs::create_dir_all(&root).expect("create test root");
        fs::write(&blocked_parent, b"not-a-directory").expect("create path blocker");
        let target = blocked_parent.join("new-canonical.mdp");
        let mut state = test_state(&root);
        let original = state.authoring.as_ref().expect("session").project_file().to_path_buf();

        let failed_id =
            state.request_project_save_as(target.clone()).expect("admit failing Save As");
        let failure = state
            .wait_for_persistence_request(failed_id)
            .expect_err("blocked destination must fail");
        assert!(!failure.to_string().is_empty());
        assert_eq!(
            state.authoring.as_ref().expect("session").project_file(),
            original
        );
        let admitted = state
            .manual_project_file_destination
            .as_ref()
            .expect("admitted destination")
            .clone();
        assert_eq!(admitted.project_file(), target);

        fs::remove_file(&blocked_parent).expect("remove path blocker");
        fs::create_dir_all(&blocked_parent).expect("create destination directory");
        let retry_id = state.request_project_save().expect("ordinary Save retries Save As target");
        let mut completions = wait_for_completions(&state, &[retry_id]);
        let retry = completions.remove(&retry_id.get()).expect("retry completion");
        let ProjectPersistencePurpose::Manual { destination } = &retry.purpose else {
            panic!("retry must be a manual publication");
        };
        assert_eq!(destination, &admitted);
        assert_eq!(destination.project_file(), target);
        assert_eq!(
            state.apply_persistence_completion(retry).expect("apply retry completion"),
            PersistenceCompletionDisposition::Applied
        );
        assert_eq!(
            state.authoring.as_ref().expect("session").project_file(),
            target
        );
        assert!(!state.has_unsaved_project_changes());
        state.close_project().expect("close project");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn an_existing_baseline_cannot_hide_a_newer_manual_request_failure() {
        let root = unique_root("newer-manual-failure");
        let mut state = test_state(&root);
        state.save_project_file().expect("establish manual baseline");
        let request_id = state.request_project_save().expect("admit newer Save");
        let mut completions = wait_for_completions(&state, &[request_id]);
        let mut completion = completions.remove(&request_id.get()).expect("newer Save completion");
        completion.result = Err("modeled later publication failure".to_owned());

        let error = state
            .apply_persistence_completion(completion)
            .expect_err("an older applied receipt cannot satisfy a newer request");

        assert!(error.contains("modeled later publication failure"));
        assert!(!state.has_unsaved_project_changes());
        state.close_project().expect("close project");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn superseded_destination_failure_cannot_rebind_or_dirty_the_current_destination() {
        let root = unique_root("superseded-save-as");
        let first_target = root.join("first-target.mdp");
        let final_target = root.join("final-target.mdp");
        let mut state = test_state(&root);
        let first_id = state.request_project_save_as(first_target.clone()).expect("first Save As");
        let final_id = state.request_project_save_as(final_target.clone()).expect("final Save As");
        let mut completions = wait_for_completions(&state, &[first_id, final_id]);
        let mut first = completions.remove(&first_id.get()).expect("first completion");
        let final_completion = completions.remove(&final_id.get()).expect("final completion");

        assert_eq!(
            state
                .apply_persistence_completion(final_completion)
                .expect("apply final destination"),
            PersistenceCompletionDisposition::Applied
        );
        first.result = Err("obsolete destination failed".to_owned());
        assert_eq!(
            state
                .apply_persistence_completion(first)
                .expect("obsolete failure is non-authoritative"),
            PersistenceCompletionDisposition::IgnoredSupersededDestination
        );
        let session = state.authoring.as_ref().expect("session");
        assert_eq!(session.project_file(), final_target);
        assert!(!session.is_dirty());
        assert!(
            first_target.is_file(),
            "completed obsolete artifact remains an ordinary copy"
        );
        state.close_project().expect("close project");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn completion_from_a_closed_session_cannot_clean_or_rebind_a_reopen() {
        let root = unique_root("stale-session");
        let mut state = test_state(&root);
        let old_document = state.authoring.as_ref().expect("old session").document().clone();
        let old_library =
            Arc::clone(state.authoring.as_ref().expect("old session").asset_library());
        let target = root.join("save-as.mdp");
        let request_id = state.request_project_save_as(target.clone()).expect("submit save as");

        let deadline = Instant::now() + Duration::from_secs(10);
        let completion = loop {
            if let Some(completion) = state
                .project_persistence
                .poll_completions()
                .into_iter()
                .find(|completion| completion.request_id == request_id)
            {
                break completion;
            }
            assert!(Instant::now() < deadline, "save-as did not complete");
            std::thread::sleep(Duration::from_millis(1));
        };
        completion.result.as_ref().expect("old save succeeded");
        let mut stale_failure = completion.clone();
        stale_failure.result = Err("old session write failed".to_owned());

        let reopened = AuthoringSession::new_unsaved(
            old_document,
            root.join("project.mdp"),
            root.join("runtime-reopened"),
            old_library,
        )
        .expect("reopened session");
        let reopened_id = reopened.session_id();
        state.authoring = Some(reopened);
        assert_eq!(
            state.apply_persistence_completion(stale_failure).expect("ignore stale failure"),
            PersistenceCompletionDisposition::IgnoredStaleSession
        );
        assert_eq!(
            state.apply_persistence_completion(completion).expect("ignore stale success"),
            PersistenceCompletionDisposition::IgnoredStaleSession
        );

        let current = state.authoring.as_ref().expect("current session");
        assert_eq!(current.session_id(), reopened_id);
        assert_eq!(current.project_file(), root.join("project.mdp"));
        assert!(current.is_dirty());
    }
}
