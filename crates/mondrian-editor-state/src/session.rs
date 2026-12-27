//! Canonical project authoring session.
//!
//! This Module owns the sole mutable `ProjectDocument`, project-wide Undo/Redo,
//! editor navigation, and the generation relation between authoring and durable
//! persistence. UI and execution Adapters receive read-only or immutable snapshots.

use crate::history::{
    AuthoringHistory, AuthoringHistoryRecordOutcome, PreparedAuthoringHistoryRecord,
    PreparedAuthoringHistoryRestore,
};
use mondrian_assets::AssetLibrary;
use mondrian_core::{
    AssetId, MondrianError, ProjectId, ProjectMeta, Result, SequenceId, SequenceRevision,
};
use mondrian_project::{
    PreparedProjectSequenceReplacement, ProjectAuthoringValidationCertificate, ProjectDocument,
};
use mondrian_timeline::Sequence;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use uuid::Uuid;

/// Process-local identity of one open authoring lifetime.
///
/// Project identity is intentionally insufficient: closing and reopening the
/// same Project must reject completions produced by the previous in-memory
/// session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct AuthoringSessionId(Uuid);

impl AuthoringSessionId {
    fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl std::fmt::Display for AuthoringSessionId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
    }
}

/// Monotonic identity of one committed in-memory author state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AuthorGeneration(u64);

impl AuthorGeneration {
    /// First valid author generation in an open session.
    pub const INITIAL: Self = Self(1);

    /// Return the numeric generation for diagnostics and persistence manifests.
    pub const fn get(self) -> u64 {
        self.0
    }

    fn next(self) -> Result<Self> {
        self.0.checked_add(1).map(Self).ok_or_else(|| {
            session_error("advance_author_generation", "author generation exhausted")
        })
    }
}

/// Immutable input to a persistence request.
#[derive(Clone)]
pub struct AuthoringSnapshot {
    /// Open-session identity that owns this snapshot.
    pub session_id: AuthoringSessionId,
    /// Exact author generation represented by this snapshot.
    pub generation: AuthorGeneration,
    /// Exact SQLite connection revision captured with the author document.
    pub asset_library_revision: u64,
    /// Validated canonical project document.
    pub document: ProjectDocument,
    /// Project asset library whose SQLite state must be snapshotted consistently.
    pub asset_library: Arc<AssetLibrary>,
}

/// Result of one committed authoring transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthoringCommit {
    /// New canonical author generation.
    pub generation: AuthorGeneration,
    /// Sequence identities whose execution snapshots must be invalidated.
    pub changed_sequence_ids: Vec<SequenceId>,
    /// Whether the transaction changed project-wide semantics or collection structure.
    pub project_wide: bool,
    /// Whether the transaction was retained by the bounded Undo history.
    pub undo_retained: bool,
}

/// Fully validated Sequence edit awaiting an external publication boundary.
///
/// The owning Session must retain exclusive authoring authority between
/// preparation and installation. This lets a dependent SQLite transaction
/// commit after all authoring failures have been resolved but before the new
/// author state becomes visible.
pub struct PreparedSequenceEdit {
    session_id: AuthoringSessionId,
    expected_generation: AuthorGeneration,
    sequence_id: SequenceId,
    installed_revision: SequenceRevision,
    next_generation: AuthorGeneration,
    replacement: PreparedProjectSequenceReplacement,
    history: PreparedAuthoringHistoryRecord,
    group: Option<AuthoringHistoryGroup>,
}

impl PreparedSequenceEdit {
    /// Borrow the complete validated candidate collection for cold publication checks.
    ///
    /// The original ticket retains the candidate and its installation boundary.
    /// This view grants no installation authority and is intended for non-RT callers.
    pub fn candidate_sequences(&self) -> &[Sequence] {
        self.replacement.candidate_sequences()
    }
}

/// Explicit editor navigation operation for a Sequence target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceNavigationIntent {
    /// Select a top-level editing target and discard any nested return path.
    ReplaceRoot,
    /// Enter a nested Sequence and retain the current target as its parent.
    EnterNested,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AuthoringHistoryGroup {
    pub(crate) gesture: mondrian_core::AuthoringGestureId,
    pub(crate) started_generation: AuthorGeneration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SequenceGestureKind {
    Interactive,
    NativeStatePending,
}

#[derive(Debug, Clone, Copy)]
struct SequenceGesture {
    group: AuthoringHistoryGroup,
    sequence: SequenceId,
    expected_generation: AuthorGeneration,
    kind: SequenceGestureKind,
}

/// Sole mutable authority for one open project's authored state.
pub struct AuthoringSession {
    session_id: AuthoringSessionId,
    document: ProjectDocument,
    project_file: PathBuf,
    runtime_root: PathBuf,
    asset_library: Arc<AssetLibrary>,
    navigation_stack: Vec<SequenceId>,
    history: AuthoringHistory,
    sequence_gesture: Option<SequenceGesture>,
    authoring_validation: ProjectAuthoringValidationCertificate,
    #[cfg(any(test, feature = "test-support"))]
    authoring_validation_fixture_dirty: bool,
    sequence_revision_high_water: std::collections::BTreeMap<SequenceId, SequenceRevision>,
    author_generation: AuthorGeneration,

    execution_snapshot_owner: crate::author_execution_snapshot::AuthorExecutionSnapshotOwner,
    saved_generation: Option<AuthorGeneration>,
    saved_asset_library_revision: Option<u64>,
    autosaved_generation: Option<AuthorGeneration>,
    autosaved_asset_library_revision: Option<u64>,
}

impl Drop for AuthoringSession {
    fn drop(&mut self) {
        // Revoke before document/history/asset owners begin field teardown.
        // Merely relying on the gate field's late Drop would leave permission
        // visible while an actual Session was already partially destroyed.
        self.execution_snapshot_owner.revoke();
    }
}

impl AuthoringSession {
    /// Whether a native gesture still lacks a coherent final control-side state.
    /// Persistence and ordinary authoring must settle or explicitly cancel it.
    pub fn has_pending_native_authoring(&self) -> bool {
        self.sequence_gesture
            .is_some_and(|gesture| gesture.kind == SequenceGestureKind::NativeStatePending)
    }

    fn require_native_authoring_settled(&self, step: &str) -> Result<()> {
        if self.has_pending_native_authoring() {
            return Err(session_error(step, "native author state is incomplete; settle its control-side boundary or explicitly cancel it"));
        }
        Ok(())
    }

    pub(crate) fn native_sequence_gesture_is_current(
        &self,
        gesture: mondrian_core::AuthoringGestureId,
        sequence: SequenceId,
    ) -> bool {
        self.sequence_gesture_is_current(gesture, sequence)
            && self
                .sequence_gesture
                .is_some_and(|active| active.kind == SequenceGestureKind::NativeStatePending)
    }

    pub(crate) fn begin_native_sequence_gesture(
        &mut self,
        gesture: mondrian_core::AuthoringGestureId,
        sequence: SequenceId,
    ) -> Result<()> {
        self.begin_sequence_gesture(gesture, sequence)?;
        let active = self.sequence_gesture.as_mut().ok_or_else(|| {
            session_error(
                "begin_native_sequence_gesture",
                "new native author group is absent",
            )
        })?;
        active.kind = SequenceGestureKind::NativeStatePending;
        Ok(())
    }

    pub(crate) fn edit_native_sequence_gesture<T>(
        &mut self,
        gesture: mondrian_core::AuthoringGestureId,
        sequence: SequenceId,
        description: impl Into<String>,
        edit: impl FnOnce(&mut Sequence) -> Result<T>,
    ) -> Result<(T, Option<AuthoringCommit>)> {
        if self.sequence_gesture.is_none_or(|active| {
            active.group.gesture != gesture
                || active.kind != SequenceGestureKind::NativeStatePending
        }) {
            return Err(session_error(
                "edit_native_sequence_gesture",
                "native author group is stale or has a different kind",
            ));
        }
        self.edit_sequence_gesture_candidate(gesture, sequence, description, edit, false)
    }

    pub(crate) fn finish_native_sequence_gesture(
        &mut self,
        gesture: mondrian_core::AuthoringGestureId,
    ) -> Result<bool> {
        if self.sequence_gesture.is_none_or(|active| {
            active.group.gesture != gesture
                || active.kind != SequenceGestureKind::NativeStatePending
        }) {
            return Err(session_error(
                "finish_native_sequence_gesture",
                "native author group is stale or has a different kind",
            ));
        }
        self.finish_admitted_sequence_gesture(gesture)
    }
    // Terminal batches share this sole native group. Unlike an interactive
    // action, a background first prefix must not implicitly finish another UI group.
    pub(crate) fn begin_native_terminal_sequence_gesture(
        &mut self,
        gesture: mondrian_core::AuthoringGestureId,
        sequence: SequenceId,
    ) -> Result<()> {
        if self.sequence_gesture.is_some() {
            return Err(session_error(
                "begin_native_terminal_sequence_gesture",
                "another author group is active",
            ));
        }
        self.begin_native_sequence_gesture(gesture, sequence)
    }

    pub(crate) fn prepare_native_sequence_candidate(
        &mut self,
        gesture: mondrian_core::AuthoringGestureId,
        sequence: SequenceId,
        before: Sequence,
        after: Sequence,
    ) -> Result<Option<PreparedSequenceEdit>> {
        if !self.native_sequence_gesture_is_current(gesture, sequence)
            || before.id != sequence
            || after.id != sequence
        {
            return Err(session_error(
                "prepare_native_sequence_candidate",
                "native author group is stale",
            ));
        }
        let group = self.sequence_gesture.map(|active| active.group);
        self.prepare_sequence_candidate("Edit native audio processors", before, after, group)
    }

    // The generic public install assumes synchronous exclusive Session custody.
    // A terminal ticket crosses an asynchronous boundary and must re-admit first.
    pub(crate) fn admit_prepared_native_sequence_candidate(
        &self,
        gesture: mondrian_core::AuthoringGestureId,
        sequence: SequenceId,
        expected_generation: AuthorGeneration,
        before: &Sequence,
        prepared: Option<&PreparedSequenceEdit>,
    ) -> Result<()> {
        if !self.native_sequence_gesture_is_current(gesture, sequence)
            || self.author_generation != expected_generation
            || before.id != sequence
        {
            return Err(session_error(
                "commit_native_sequence_candidate",
                "native author group or generation changed",
            ));
        }
        let current = self.sequence(sequence).ok_or_else(|| {
            session_error(
                "commit_native_sequence_candidate",
                "native author Sequence is absent",
            )
        })?;
        if current.revision != before.revision || !current.author_state_eq_ignoring_revision(before)
        {
            return Err(session_error(
                "commit_native_sequence_candidate",
                "native author before/current changed",
            ));
        }
        if let Some(prepared) = prepared
            && (prepared.session_id != self.session_id
                || prepared.expected_generation != expected_generation
                || prepared.sequence_id != sequence
                || prepared.group != self.sequence_gesture.map(|active| active.group))
        {
            return Err(session_error(
                "commit_native_sequence_candidate",
                "prepared native edit belongs to another group",
            ));
        }
        Ok(())
    }

    /// Open a validated document whose current generation is already durably saved.
    pub fn open_saved(
        document: ProjectDocument,
        project_file: PathBuf,
        runtime_root: PathBuf,
        asset_library: Arc<AssetLibrary>,
    ) -> Result<Self> {
        Self::new(document, project_file, runtime_root, asset_library, true)
    }

    /// Create a validated new document that has not yet been durably published.
    pub fn new_unsaved(
        document: ProjectDocument,
        project_file: PathBuf,
        runtime_root: PathBuf,
        asset_library: Arc<AssetLibrary>,
    ) -> Result<Self> {
        Self::new(document, project_file, runtime_root, asset_library, false)
    }

    fn new(
        document: ProjectDocument,
        project_file: PathBuf,
        runtime_root: PathBuf,
        asset_library: Arc<AssetLibrary>,
        saved: bool,
    ) -> Result<Self> {
        let authoring_validation =
            document.prepare_authoring_validation_certificate().map_err(|error| {
                session_context_error("prepare_authoring_validation_certificate", error)
            })?;
        if project_file.as_os_str().is_empty() {
            return Err(session_error(
                "open_authoring_session",
                "project file path is empty",
            ));
        }
        let generation = AuthorGeneration::INITIAL;
        let asset_library_revision = asset_library.database_revision()?;
        let sequence_revision_high_water = sequence_revisions(&document);
        Ok(Self {
            session_id: AuthoringSessionId::new(),
            document,
            project_file,
            runtime_root,
            asset_library,
            navigation_stack: Vec::new(),
            history: AuthoringHistory::default(),
            sequence_gesture: None,
            authoring_validation,
            #[cfg(any(test, feature = "test-support"))]
            authoring_validation_fixture_dirty: false,
            sequence_revision_high_water,
            author_generation: generation,
            execution_snapshot_owner:
                crate::author_execution_snapshot::AuthorExecutionSnapshotOwner::new(generation),
            saved_generation: saved.then_some(generation),
            saved_asset_library_revision: saved.then_some(asset_library_revision),
            autosaved_generation: None,
            autosaved_asset_library_revision: None,
        })
    }

    /// Canonical read-only project document.
    pub fn document(&self) -> &ProjectDocument {
        &self.document
    }

    /// Direct mutable access reserved for test-fixture construction.
    ///
    /// Production authoring must use the closure or snapshot transaction APIs;
    /// mutating this value directly bypasses validation, generation, and history.
    /// The next test transaction fully rebuilds the opaque Project authoring
    /// validation certificate before it evaluates a candidate.
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-support"))]
    pub fn document_mut_for_test_fixture(&mut self) -> &mut ProjectDocument {
        self.authoring_validation_fixture_dirty = true;
        &mut self.document
    }

    /// Current project identity.
    pub fn project_id(&self) -> ProjectId {
        self.document.project_id
    }

    /// Identity of this specific open authoring lifetime.
    pub fn session_id(&self) -> AuthoringSessionId {
        self.session_id
    }

    /// Current project file path.
    pub fn project_file(&self) -> &Path {
        &self.project_file
    }

    /// Whether this Session has a successfully published durable baseline.
    pub const fn has_durable_baseline(&self) -> bool {
        self.saved_generation.is_some()
    }

    /// Runtime root containing the extracted asset-library state and recovery data.
    pub fn runtime_root(&self) -> &Path {
        &self.runtime_root
    }

    /// Project asset-library authority.
    pub fn asset_library(&self) -> &Arc<AssetLibrary> {
        &self.asset_library
    }

    /// Active Sequence from the canonical collection.
    pub fn active_sequence(&self) -> Option<&Sequence> {
        self.document.sequences.active()
    }

    /// Sequence lookup in the canonical collection.
    pub fn sequence(&self, id: SequenceId) -> Option<&Sequence> {
        self.document.sequences.sequence(id)
    }

    /// Current Sequence navigation stack.
    pub fn navigation_stack(&self) -> &[SequenceId] {
        &self.navigation_stack
    }

    /// Switch the editor's active Sequence without changing authored media semantics.
    pub fn switch_active_sequence(
        &mut self,
        id: SequenceId,
        intent: SequenceNavigationIntent,
    ) -> Result<()> {
        self.require_native_authoring_settled("switch_active_sequence")?;
        let current = self.document.sequences.active_sequence_id;
        if self.document.sequences.sequence(id).is_none() {
            return self.document.sequences.set_active(id);
        }
        let should_push = intent == SequenceNavigationIntent::EnterNested && current != id;
        if should_push {
            self.navigation_stack.try_reserve(1).map_err(|error| {
                session_error(
                    "switch_active_sequence",
                    format!("could not reserve Sequence navigation state: {error}"),
                )
            })?;
        }
        self.document.sequences.set_active(id)?;
        match intent {
            SequenceNavigationIntent::ReplaceRoot => self.navigation_stack.clear(),
            SequenceNavigationIntent::EnterNested if should_push => {
                self.navigation_stack.push(current);
            }
            SequenceNavigationIntent::EnterNested => {}
        }
        Ok(())
    }

    /// Return to the previously visited parent Sequence.
    pub fn return_to_parent_sequence(&mut self) -> Result<bool> {
        self.require_native_authoring_settled("return_to_parent_sequence")?;
        let Some(parent) = self.navigation_stack.last().copied() else {
            return Ok(false);
        };
        self.document.sequences.set_active(parent)?;
        self.navigation_stack.pop();
        Ok(true)
    }

    /// Replace navigation state after structural operations remove Sequences.
    pub fn retain_navigation_sequences(&mut self) {
        retain_navigation_sequences(&mut self.navigation_stack, &self.document);
    }

    /// Read-only execution admission for this actual canonical generation.
    /// No execution adapter can mint or advance an AuthorGeneration.
    pub fn execution_snapshot(&self) -> crate::AuthorExecutionSnapshot {
        self.execution_snapshot_owner.snapshot(self.author_generation)
    }

    /// Current author generation.
    pub fn author_generation(&self) -> AuthorGeneration {
        self.author_generation
    }

    /// Generation last published by an explicit manual save.
    pub fn saved_generation(&self) -> Option<AuthorGeneration> {
        self.saved_generation
    }

    /// Whether the current manual durable baseline covers this exact snapshot
    /// or a newer snapshot from the same open Authoring Session.
    ///
    /// Persistence completion may be delivered after a later request for the
    /// same canonical file was already applied. Callers use this monotonic
    /// query to treat that older completion as satisfied without regressing
    /// metadata or surfacing an obsolete failure.
    pub fn manual_save_baseline_covers(
        &self,
        generation: AuthorGeneration,
        asset_library_revision: u64,
    ) -> bool {
        match self.saved_generation {
            Some(saved_generation) if saved_generation > generation => true,
            Some(saved_generation) if saved_generation == generation => self
                .saved_asset_library_revision
                .is_some_and(|saved_revision| saved_revision >= asset_library_revision),
            Some(_) | None => false,
        }
    }

    /// Generation last published as an autosave recovery point.
    pub fn autosaved_generation(&self) -> Option<AuthorGeneration> {
        self.autosaved_generation
    }

    /// Whether the newest author document and asset database are both covered
    /// by the latest recovery point.
    pub fn is_current_autosaved(&self) -> bool {
        self.asset_library.database_revision().is_ok_and(|revision| {
            self.autosaved_generation == Some(self.author_generation)
                && self.autosaved_asset_library_revision == Some(revision)
        })
    }

    /// Whether committed author state is newer than the last successful manual save.
    pub fn is_dirty(&self) -> bool {
        self.asset_library.database_revision().map_or(true, |revision| {
            self.saved_generation != Some(self.author_generation)
                || self.saved_asset_library_revision != Some(revision)
        })
    }

    /// Bounded project-wide Undo/Redo history.
    pub fn history(&self) -> &AuthoringHistory {
        &self.history
    }

    /// Snapshot the current state for background persistence.
    pub fn snapshot(&self) -> Result<AuthoringSnapshot> {
        self.require_native_authoring_settled("snapshot")?;
        Ok(AuthoringSnapshot {
            session_id: self.session_id,
            generation: self.author_generation,
            asset_library_revision: self.asset_library.database_revision()?,
            document: self.document.clone(),
            asset_library: Arc::clone(&self.asset_library),
        })
    }

    /// Test-only compatibility seam for verifying forged snapshot rejection.
    ///
    /// Production code must enter through [`Self::edit_sequence`], which
    /// creates the candidate from canonical state while holding this Session's
    /// exclusive transaction authority.
    #[cfg(test)]
    fn commit_sequence_snapshot(
        &mut self,
        description: impl Into<String>,
        before: Sequence,
        after: Sequence,
    ) -> Result<AuthoringCommit> {
        let current = self.document.sequences.sequence(before.id).ok_or_else(|| {
            session_error(
                "commit_sequence_snapshot",
                format!("target Sequence does not exist: {}", before.id),
            )
        })?;
        if current.revision != before.revision {
            return Err(session_error(
                "commit_sequence_snapshot",
                format!(
                    "Sequence {} changed outside the transaction (expected revision {}, current {})",
                    before.id,
                    before.revision.get(),
                    current.revision.get()
                ),
            ));
        }
        if current != &before {
            return Err(session_error(
                "commit_sequence_snapshot",
                format!(
                    "Sequence {} content changed outside the transaction",
                    before.id
                ),
            ));
        }
        self.commit_sequence_candidate(description, before, after)?.ok_or_else(|| {
            session_error(
                "commit_sequence_snapshot",
                "snapshot pair contains no authored change",
            )
        })
    }

    fn commit_sequence_candidate(
        &mut self,
        description: impl Into<String>,
        before: Sequence,
        after: Sequence,
    ) -> Result<Option<AuthoringCommit>> {
        self.prepare_sequence_candidate(description, before, after, None)
            .map(|prepared| prepared.map(|prepared| self.install_prepared_sequence_edit(prepared)))
    }

    fn prepare_sequence_candidate(
        &mut self,
        description: impl Into<String>,
        before: Sequence,
        mut after: Sequence,
        group: Option<AuthoringHistoryGroup>,
    ) -> Result<Option<PreparedSequenceEdit>> {
        if group.is_none() {
            self.require_native_authoring_settled("prepare_sequence_candidate")?;
        }
        self.refresh_test_fixture_authoring_validation()?;
        if before.id != after.id {
            return Err(session_error(
                "commit_sequence_edit",
                format!(
                    "Sequence identity changed from {} to {}",
                    before.id, after.id
                ),
            ));
        }
        let current = self.document.sequences.sequence(before.id).ok_or_else(|| {
            session_error(
                "commit_sequence_edit",
                format!("Sequence {} changed outside the transaction", before.id),
            )
        })?;
        if current.revision != before.revision
            || !current.author_state_eq_ignoring_revision(&before)
        {
            return Err(session_error(
                "commit_sequence_edit",
                format!("Sequence {} changed outside the transaction", before.id),
            ));
        }
        // Sequence revision is Session authority. A closure cannot smuggle a
        // revision into canonical authored content.
        after.revision = before.revision;
        if before.author_state_eq_ignoring_revision(&after) {
            return Ok(None);
        }
        let next_generation = self.author_generation.next()?;
        after.revision = next_session_sequence_revision(
            &self.sequence_revision_high_water,
            before.id,
            before.revision,
        )?;
        let installed_revision = after.revision;
        let prepared_replacement = self
            .authoring_validation
            .prepare_sequence_replacement(&self.document, after)
            .map_err(|error| session_context_error("validate_sequence_replacement", error))?;
        let description = description.into();
        let prepared_history = if let Some(group) = group {
            self.history.prepare_sequence_group_record(
                description,
                &before,
                prepared_replacement.replacement(),
                group,
            )?
        } else {
            self.history.prepare_sequence_record(
                description,
                &before,
                prepared_replacement.replacement(),
            )?
        };

        if let Some(active) = self.sequence_gesture
            && active.kind == SequenceGestureKind::NativeStatePending
            && Some(active.group) == group
            && !prepared_history.retains_pending_group(active.group)
        {
            return Err(session_error(
                "prepare_native_author_edit",
                "native group cannot retain its bounded reversible origin",
            ));
        }
        Ok(Some(PreparedSequenceEdit {
            session_id: self.session_id,
            expected_generation: self.author_generation,
            sequence_id: before.id,
            installed_revision,
            next_generation,
            replacement: prepared_replacement,
            history: prepared_history,
            group,
        }))
    }

    /// Install a previously prepared edit after its dependent publication has
    /// committed. No validation, allocation, or other fallible work remains.
    pub fn install_prepared_sequence_edit(
        &mut self,
        prepared: PreparedSequenceEdit,
    ) -> AuthoringCommit {
        debug_assert_eq!(self.session_id, prepared.session_id);
        debug_assert_eq!(self.author_generation, prepared.expected_generation);
        let ready_history = self.history.ready_record_exclusive(prepared.history);
        let (mut document, authoring_validation) = prepared.replacement.into_installation();
        // An in-flight save may complete while a native candidate waits for
        // publication. Its revision and timestamp are persistence evidence,
        // outside the prepared author certificate and Sequence History.
        document.document_revision = self.document.document_revision;
        document.meta.updated_at = self.document.meta.updated_at;
        #[cfg(test)]
        observe_author_publication_attempt(self);
        let mut publication = self.execution_snapshot_owner.begin_publication();
        let retired_history = self.history.install_ready_record_exclusive(ready_history);
        let retired_document = std::mem::replace(&mut self.document, document);
        let retired_validation =
            std::mem::replace(&mut self.authoring_validation, authoring_validation);
        self.sequence_revision_high_water
            .insert(prepared.sequence_id, prepared.installed_revision);
        publication.publish(&mut self.author_generation, prepared.next_generation);
        if let Some(gesture) = self.sequence_gesture.as_mut()
            && Some(gesture.group) == prepared.group
            && self.history.pending_group_is(gesture.group)
        {
            gesture.expected_generation = self.author_generation;
        } else {
            self.sequence_gesture = None;
        }
        drop(publication);
        drop((retired_document, retired_validation));
        let outcome = retired_history.finish();
        sequence_commit(self.author_generation, prepared.sequence_id, outcome)
    }

    /// Prepare a Sequence mutation without publishing its authoring effects.
    pub fn prepare_sequence_edit<T>(
        &mut self,
        sequence_id: SequenceId,
        description: impl Into<String>,
        edit: impl FnOnce(&mut Sequence) -> Result<T>,
    ) -> Result<(T, Option<PreparedSequenceEdit>)> {
        self.require_native_authoring_settled("prepare_sequence_edit")?;
        let before = self.sequence(sequence_id).cloned().ok_or_else(|| {
            session_error(
                "prepare_sequence_edit",
                format!("target Sequence does not exist: {sequence_id}"),
            )
        })?;
        let mut after = before.clone();
        let value = edit(&mut after)?;
        let prepared = self.prepare_sequence_candidate(description, before, after, None)?;
        Ok((value, prepared))
    }

    /// Record a complete project-level before/after transaction atomically.
    pub fn commit_project_snapshot(
        &mut self,
        description: impl Into<String>,
        before: ProjectDocument,
        mut after: ProjectDocument,
    ) -> Result<Option<AuthoringCommit>> {
        self.require_native_authoring_settled("commit_project_snapshot")?;
        self.refresh_test_fixture_authoring_validation()?;
        if before.project_id != self.document.project_id || after.project_id != before.project_id {
            return Err(session_error(
                "commit_project_snapshot",
                "Project identity changed during the authoring transaction",
            ));
        }
        if before != self.document {
            return Err(session_error(
                "commit_project_snapshot",
                "Project changed outside the transaction",
            ));
        }

        let changed_sequence_ids = changed_sequence_ids(&before, &after)?;
        let changed_sequence_ids_set =
            changed_sequence_ids.iter().copied().collect::<std::collections::BTreeSet<_>>();
        let before_sequences = before
            .sequences
            .sequences
            .iter()
            .map(|sequence| (sequence.id, sequence))
            .collect::<std::collections::BTreeMap<_, _>>();
        for sequence in &mut after.sequences.sequences {
            sequence.revision = match before_sequences.get(&sequence.id).copied() {
                Some(previous) if changed_sequence_ids_set.contains(&sequence.id) => {
                    next_session_sequence_revision(
                        &self.sequence_revision_high_water,
                        sequence.id,
                        previous.revision,
                    )?
                }
                // Sequence revisions are Session authority. A Project
                // transaction may supply an arbitrary candidate revision, but
                // unchanged content can never smuggle that value into the
                // canonical document.
                Some(previous) => previous.revision,
                None => match self.sequence_revision_high_water.get(&sequence.id).copied() {
                    Some(previous) => next_sequence_revision(previous)?,
                    None => SequenceRevision::INITIAL,
                },
            };
        }
        let next_revision_high_water =
            revision_high_water_after_document(&self.sequence_revision_high_water, &after);
        after.document_revision = self.document.document_revision;
        // Save completion owns persistence evidence. Authoring transactions
        // cannot forge or roll back the last durably published timestamp.
        after.meta.updated_at = self.document.meta.updated_at;
        let current_active_sequence_id = self.document.sequences.active_sequence_id;
        if after.sequences.sequence(current_active_sequence_id).is_some() {
            after.sequences.active_sequence_id = current_active_sequence_id;
        }
        let authored_noop = after == self.document;
        if authored_noop {
            return Ok(None);
        }
        let next_authoring_validation = self
            .authoring_validation
            .prepare_project_replacement(&self.document, &after)
            .map_err(|error| session_context_error("validate_project_replacement", error))?;
        let next_generation = self.author_generation.next()?;
        let prepared = self.history.prepare_project_record(
            description,
            &changed_sequence_ids,
            &before,
            &after,
        )?;
        let ready_history = self.history.ready_record_exclusive(prepared);
        #[cfg(test)]
        observe_author_publication_attempt(self);
        let mut publication = self.execution_snapshot_owner.begin_publication();
        let retired_history = self.history.install_ready_record_exclusive(ready_history);
        let retired_document = std::mem::replace(&mut self.document, after);
        let retired_validation =
            std::mem::replace(&mut self.authoring_validation, next_authoring_validation);
        let retired_high_water = std::mem::replace(
            &mut self.sequence_revision_high_water,
            next_revision_high_water,
        );
        retain_navigation_sequences(&mut self.navigation_stack, &self.document);
        publication.publish(&mut self.author_generation, next_generation);
        drop(publication);
        drop((retired_document, retired_validation, retired_high_water));
        let outcome = retired_history.finish();
        Ok(Some(AuthoringCommit {
            generation: self.author_generation,
            changed_sequence_ids,
            project_wide: true,
            undo_retained: outcome.retained,
        }))
    }

    /// Execute one trusted mutation against a cloned Sequence and commit only
    /// after complete replacement validation.
    ///
    /// The canonical Sequence is the sole candidate source. A no-op returns no
    /// commit, does not advance generations, and creates no Undo entry.
    pub fn edit_sequence<T>(
        &mut self,
        sequence_id: SequenceId,
        description: impl Into<String>,
        edit: impl FnOnce(&mut Sequence) -> Result<T>,
    ) -> Result<(T, Option<AuthoringCommit>)> {
        self.require_native_authoring_settled("edit_sequence")?;
        let before = self.sequence(sequence_id).cloned().ok_or_else(|| {
            session_error(
                "edit_sequence",
                format!("target Sequence does not exist: {sequence_id}"),
            )
        })?;
        let mut after = before.clone();
        let value = edit(&mut after)?;
        let commit = self.commit_sequence_candidate(description, before, after)?;
        Ok((value, commit))
    }

    /// Open a continuous edit without creating history or advancing author state.
    /// Every live update remains a validated commit with a fresh author generation.
    pub fn begin_sequence_gesture(
        &mut self,
        gesture: mondrian_core::AuthoringGestureId,
        sequence: SequenceId,
    ) -> Result<()> {
        self.require_native_authoring_settled("begin_sequence_gesture")?;
        if self.sequence(sequence).is_none() {
            return Err(session_error(
                "begin_sequence_gesture",
                "gesture Sequence does not exist",
            ));
        }
        if let Some(active) = self.sequence_gesture {
            self.end_sequence_gesture(active.group.gesture)?;
        }
        self.sequence_gesture = Some(SequenceGesture {
            group: AuthoringHistoryGroup {
                gesture,
                started_generation: self.author_generation,
            },
            sequence,
            expected_generation: self.author_generation,

            kind: SequenceGestureKind::Interactive,
        });
        Ok(())
    }

    /// Whether an interaction still owns the current author generation and Sequence.
    pub fn sequence_gesture_is_current(
        &self,
        gesture: mondrian_core::AuthoringGestureId,
        sequence: SequenceId,
    ) -> bool {
        self.sequence_gesture.is_some_and(|active| {
            active.group.gesture == gesture
                && active.sequence == sequence
                && active.expected_generation == self.author_generation
        })
    }

    /// Seal an interaction; delayed finishes cannot terminate a newer interaction.
    pub fn end_sequence_gesture(
        &mut self,
        gesture: mondrian_core::AuthoringGestureId,
    ) -> Result<bool> {
        self.require_native_authoring_settled("end_sequence_gesture")?;
        self.finish_admitted_sequence_gesture(gesture)
    }

    fn finish_admitted_sequence_gesture(
        &mut self,
        gesture: mondrian_core::AuthoringGestureId,
    ) -> Result<bool> {
        let Some(active) = self.sequence_gesture.filter(|active| active.group.gesture == gesture)
        else {
            return Ok(false);
        };
        if active.expected_generation == self.author_generation {
            self.history.finish_pending_group(active.group)?;
        }
        self.sequence_gesture = None;
        Ok(true)
    }

    /// Cancel a current interaction through validated canonical restoration.
    ///
    /// Original Undo/Redo branches remain intact. A stale or foreign identity
    /// cannot restore content or close a newer interaction.
    pub fn cancel_sequence_gesture(
        &mut self,
        gesture: mondrian_core::AuthoringGestureId,
    ) -> Result<Option<AuthoringCommit>> {
        let Some(active) = self.sequence_gesture.filter(|active| {
            active.group.gesture == gesture && active.expected_generation == self.author_generation
        }) else {
            return Ok(None);
        };
        let Some((restore, history)) =
            self.history.prepare_pending_cancel(active.group, &self.document)?
        else {
            self.sequence_gesture = None;
            return Ok(None);
        };
        let PreparedAuthoringHistoryRestore::Sequence { mut sequence, .. } = restore else {
            return Err(session_error(
                "cancel_sequence_gesture",
                "interaction restore is not a Sequence",
            ));
        };
        let current = self.sequence(active.sequence).ok_or_else(|| {
            session_error(
                "cancel_sequence_gesture",
                "interaction owner no longer exists",
            )
        })?;
        if current.author_state_eq_ignoring_revision(&sequence) {
            self.history.commit_prepared_record(history)?;
            self.sequence_gesture = None;
            return Ok(None);
        }
        let next_generation = self.author_generation.next()?;
        sequence.revision = next_session_sequence_revision(
            &self.sequence_revision_high_water,
            sequence.id,
            current.revision,
        )?;
        let revision = sequence.revision;
        let replacement = self
            .authoring_validation
            .prepare_sequence_replacement(&self.document, sequence)
            .map_err(|error| session_context_error("validate_gesture_cancellation", error))?;
        let ready_history = self.history.ready_record_exclusive(history);
        let (document, validation) = replacement.into_installation();
        #[cfg(test)]
        observe_author_publication_attempt(self);
        let mut publication = self.execution_snapshot_owner.begin_publication();
        let retired_history = self.history.install_ready_record_exclusive(ready_history);
        let retired_document = std::mem::replace(&mut self.document, document);
        let retired_validation = std::mem::replace(&mut self.authoring_validation, validation);
        self.sequence_revision_high_water.insert(active.sequence, revision);
        publication.publish(&mut self.author_generation, next_generation);
        self.sequence_gesture = None;
        drop(publication);
        drop((retired_document, retired_validation));
        retired_history.finish();
        Ok(Some(AuthoringCommit {
            generation: next_generation,
            changed_sequence_ids: vec![active.sequence],
            project_wide: false,
            undo_retained: true,
        }))
    }

    /// Commit a live update into one bounded interaction restore point.
    /// Unrelated author commits invalidate the lease instead of joining its history.
    pub fn edit_sequence_in_gesture<T>(
        &mut self,
        gesture: mondrian_core::AuthoringGestureId,
        sequence_id: SequenceId,
        description: impl Into<String>,
        edit: impl FnOnce(&mut Sequence) -> Result<T>,
    ) -> Result<(T, Option<AuthoringCommit>)> {
        self.require_native_authoring_settled("edit_sequence_in_gesture")?;
        self.edit_sequence_gesture_candidate(gesture, sequence_id, description, edit, false)
    }

    /// Apply an absolute interaction target to its original author snapshot.
    ///
    /// The existing bounded history restore point supplies the candidate; no
    /// second origin is retained. Validation, author generations, stale leases,
    /// cancellation and Undo/Redo follow the same live-commit contract.
    pub fn edit_sequence_from_gesture_origin<T>(
        &mut self,
        gesture: mondrian_core::AuthoringGestureId,
        sequence_id: SequenceId,
        description: impl Into<String>,
        edit: impl FnOnce(&mut Sequence) -> Result<T>,
    ) -> Result<(T, Option<AuthoringCommit>)> {
        self.require_native_authoring_settled("edit_sequence_from_gesture_origin")?;
        self.edit_sequence_gesture_candidate(gesture, sequence_id, description, edit, true)
    }

    fn edit_sequence_gesture_candidate<T>(
        &mut self,
        gesture: mondrian_core::AuthoringGestureId,
        sequence_id: SequenceId,
        description: impl Into<String>,
        edit: impl FnOnce(&mut Sequence) -> Result<T>,
        from_origin: bool,
    ) -> Result<(T, Option<AuthoringCommit>)> {
        if !self.sequence_gesture_is_current(gesture, sequence_id) {
            return Err(session_error(
                "edit_sequence_in_gesture",
                "authoring gesture is stale or has a different owner",
            ));
        }
        let group = self.sequence_gesture.map(|active| active.group);
        let before = self
            .sequence(sequence_id)
            .cloned()
            .ok_or_else(|| session_error("edit_sequence_in_gesture", "Sequence does not exist"))?;
        let mut after = if from_origin {
            match group {
                Some(group) => self
                    .history
                    .pending_sequence_origin(group, sequence_id)?
                    .cloned()
                    .unwrap_or_else(|| before.clone()),
                None => before.clone(),
            }
        } else {
            before.clone()
        };
        let value = edit(&mut after)?;
        let commit = self
            .prepare_sequence_candidate(description, before, after, group)?
            .map(|prepared| self.install_prepared_sequence_edit(prepared));
        Ok((value, commit))
    }

    /// Execute one mutation against the active Sequence.
    pub fn edit_active_sequence<T>(
        &mut self,
        description: impl Into<String>,
        edit: impl FnOnce(&mut Sequence) -> Result<T>,
    ) -> Result<(T, Option<AuthoringCommit>)> {
        let sequence_id = self
            .active_sequence()
            .map(|sequence| sequence.id)
            .ok_or_else(|| session_error("edit_active_sequence", "no active Sequence"))?;
        self.edit_sequence(sequence_id, description, edit)
    }

    /// Undo the newest project-wide authoring transaction.
    pub fn undo(&mut self) -> Result<Option<AuthoringCommit>> {
        self.require_native_authoring_settled("undo")?;
        self.refresh_test_fixture_authoring_validation()?;
        if !self.history.can_undo() {
            return Ok(None);
        }
        let next_generation = self.author_generation.next()?;
        let Some(restore) = self.history.prepare_undo(&self.document)? else {
            return Ok(None);
        };
        let (document, validation, high_water, changed_sequence_ids, project_wide) = match restore {
            PreparedAuthoringHistoryRestore::Sequence { mut sequence, application } => {
                let sequence_id = sequence.id;
                let target_index = self
                    .document
                    .sequences
                    .sequences
                    .iter()
                    .position(|candidate| candidate.id == sequence.id)
                    .ok_or_else(|| {
                        session_error(
                            "prepare_authoring_undo",
                            format!("target Sequence no longer exists: {}", sequence.id),
                        )
                    })?;
                sequence.revision = next_session_sequence_revision(
                    &self.sequence_revision_high_water,
                    sequence.id,
                    self.document.sequences.sequences[target_index].revision,
                )?;
                let installed_revision = sequence.revision;
                let prepared_replacement = self
                    .authoring_validation
                    .prepare_sequence_replacement(&self.document, sequence)
                    .map_err(|error| {
                        session_context_error("validate_sequence_replacement", error)
                    })?;
                let (document, validation) = prepared_replacement.into_installation();
                (
                    document,
                    validation,
                    PreparedRevisionPublication::Sequence(sequence_id, installed_revision),
                    application.affected_sequence_ids,
                    application.project_wide,
                )
            }
            PreparedAuthoringHistoryRestore::Project { mut document, application } => {
                preserve_editor_navigation(&self.document, &mut document);
                let (changed_sequence_ids, next_revision_high_water) = prepare_restored_project(
                    &self.document,
                    &mut document,
                    &self.sequence_revision_high_water,
                    "prepare_authoring_undo",
                    &application.affected_sequence_ids,
                )?;
                let next_authoring_validation = self
                    .authoring_validation
                    .prepare_project_replacement(&self.document, &document)
                    .map_err(|error| {
                        session_context_error("validate_project_replacement", error)
                    })?;
                (
                    document,
                    next_authoring_validation,
                    PreparedRevisionPublication::Project(next_revision_high_water),
                    changed_sequence_ids,
                    application.project_wide,
                )
            }
        };
        let prepared_history = self.history.prepare_undo_record()?;
        let ready_history = self.history.ready_record_exclusive(prepared_history);
        #[cfg(test)]
        observe_author_publication_attempt(self);
        let mut publication = self.execution_snapshot_owner.begin_publication();
        let retired_history = self.history.install_ready_record_exclusive(ready_history);
        let retired_document = std::mem::replace(&mut self.document, document);
        let retired_validation = std::mem::replace(&mut self.authoring_validation, validation);
        let retired_high_water = match high_water {
            PreparedRevisionPublication::Sequence(id, revision) => {
                self.sequence_revision_high_water.insert(id, revision);
                None
            }
            PreparedRevisionPublication::Project(next) => {
                retain_navigation_sequences(&mut self.navigation_stack, &self.document);
                Some(std::mem::replace(
                    &mut self.sequence_revision_high_water,
                    next,
                ))
            }
        };
        publication.publish(&mut self.author_generation, next_generation);
        drop(publication);
        drop((retired_document, retired_validation, retired_high_water));
        retired_history.finish();
        Ok(Some(AuthoringCommit {
            generation: self.author_generation,
            changed_sequence_ids,
            project_wide,
            undo_retained: true,
        }))
    }

    /// Redo the newest undone project-wide authoring transaction.
    pub fn redo(&mut self) -> Result<Option<AuthoringCommit>> {
        self.require_native_authoring_settled("redo")?;
        self.refresh_test_fixture_authoring_validation()?;
        if !self.history.can_redo() {
            return Ok(None);
        }
        let next_generation = self.author_generation.next()?;
        let Some(restore) = self.history.prepare_redo(&self.document)? else {
            return Ok(None);
        };
        let (document, validation, high_water, changed_sequence_ids, project_wide) = match restore {
            PreparedAuthoringHistoryRestore::Sequence { mut sequence, application } => {
                let sequence_id = sequence.id;
                let target_index = self
                    .document
                    .sequences
                    .sequences
                    .iter()
                    .position(|candidate| candidate.id == sequence.id)
                    .ok_or_else(|| {
                        session_error(
                            "prepare_authoring_redo",
                            format!("target Sequence no longer exists: {}", sequence.id),
                        )
                    })?;
                sequence.revision = next_session_sequence_revision(
                    &self.sequence_revision_high_water,
                    sequence.id,
                    self.document.sequences.sequences[target_index].revision,
                )?;
                let installed_revision = sequence.revision;
                let prepared_replacement = self
                    .authoring_validation
                    .prepare_sequence_replacement(&self.document, sequence)
                    .map_err(|error| {
                        session_context_error("validate_sequence_replacement", error)
                    })?;
                let (document, validation) = prepared_replacement.into_installation();
                (
                    document,
                    validation,
                    PreparedRevisionPublication::Sequence(sequence_id, installed_revision),
                    application.affected_sequence_ids,
                    application.project_wide,
                )
            }
            PreparedAuthoringHistoryRestore::Project { mut document, application } => {
                preserve_editor_navigation(&self.document, &mut document);
                let (changed_sequence_ids, next_revision_high_water) = prepare_restored_project(
                    &self.document,
                    &mut document,
                    &self.sequence_revision_high_water,
                    "prepare_authoring_redo",
                    &application.affected_sequence_ids,
                )?;
                let next_authoring_validation = self
                    .authoring_validation
                    .prepare_project_replacement(&self.document, &document)
                    .map_err(|error| {
                        session_context_error("validate_project_replacement", error)
                    })?;
                (
                    document,
                    next_authoring_validation,
                    PreparedRevisionPublication::Project(next_revision_high_water),
                    changed_sequence_ids,
                    application.project_wide,
                )
            }
        };
        let prepared_history = self.history.prepare_redo_record()?;
        let ready_history = self.history.ready_record_exclusive(prepared_history);
        #[cfg(test)]
        observe_author_publication_attempt(self);
        let mut publication = self.execution_snapshot_owner.begin_publication();
        let retired_history = self.history.install_ready_record_exclusive(ready_history);
        let retired_document = std::mem::replace(&mut self.document, document);
        let retired_validation = std::mem::replace(&mut self.authoring_validation, validation);
        let retired_high_water = match high_water {
            PreparedRevisionPublication::Sequence(id, revision) => {
                self.sequence_revision_high_water.insert(id, revision);
                None
            }
            PreparedRevisionPublication::Project(next) => {
                retain_navigation_sequences(&mut self.navigation_stack, &self.document);
                Some(std::mem::replace(
                    &mut self.sequence_revision_high_water,
                    next,
                ))
            }
        };
        publication.publish(&mut self.author_generation, next_generation);
        drop(publication);
        drop((retired_document, retired_validation, retired_high_water));
        retired_history.finish();
        Ok(Some(AuthoringCommit {
            generation: self.author_generation,
            changed_sequence_ids,
            project_wide,
            undo_retained: true,
        }))
    }

    fn refresh_test_fixture_authoring_validation(&mut self) -> Result<()> {
        #[cfg(any(test, feature = "test-support"))]
        if self.authoring_validation_fixture_dirty {
            let next_validation =
                self.document.prepare_authoring_validation_certificate().map_err(|error| {
                    session_context_error("refresh_test_fixture_authoring_validation", error)
                })?;
            self.authoring_validation = next_validation;
            self.sequence_revision_high_water = revision_high_water_after_document(
                &self.sequence_revision_high_water,
                &self.document,
            );
            self.authoring_validation_fixture_dirty = false;
        }
        Ok(())
    }

    /// Mark a completed manual save without hiding edits committed after its snapshot.
    pub fn mark_saved(
        &mut self,
        generation: AuthorGeneration,
        document_revision: u64,
        asset_library_revision: u64,
        persisted_meta: ProjectMeta,
        project_file: Option<PathBuf>,
    ) -> Result<()> {
        if generation > self.author_generation {
            return Err(session_error(
                "mark_project_saved",
                "save generation is from the future",
            ));
        }
        let current_asset_library_revision = self.asset_library.database_revision()?;
        let completion_matches_current_state = generation == self.author_generation
            && asset_library_revision == current_asset_library_revision;
        if completion_matches_current_state
            && !persisted_meta.author_state_eq_ignoring_updated_at(&self.document.meta)
        {
            return Err(session_error(
                "mark_project_saved",
                "persistence completion attempted to change authored Project metadata",
            ));
        }
        self.document.document_revision = self.document.document_revision.max(document_revision);
        if completion_matches_current_state {
            // A successful publication owns only its timestamp evidence.
            // User-authored metadata remains transaction and History authority.
            self.document.meta.updated_at = persisted_meta.updated_at;
        }
        if snapshot_is_newer(
            self.saved_generation,
            self.saved_asset_library_revision,
            generation,
            asset_library_revision,
        ) {
            self.saved_generation = Some(generation);
            self.saved_asset_library_revision = Some(asset_library_revision);
        }
        if let Some(project_file) = project_file {
            self.project_file = project_file;
        }
        Ok(())
    }

    /// Mark a completed autosave recovery point.
    pub fn mark_autosaved(
        &mut self,
        generation: AuthorGeneration,
        asset_library_revision: u64,
    ) -> Result<()> {
        if generation > self.author_generation {
            return Err(session_error(
                "mark_project_autosaved",
                "autosave generation is from the future",
            ));
        }
        if snapshot_is_newer(
            self.autosaved_generation,
            self.autosaved_asset_library_revision,
            generation,
            asset_library_revision,
        ) {
            self.autosaved_generation = Some(generation);
            self.autosaved_asset_library_revision = Some(asset_library_revision);
        }
        Ok(())
    }

    /// Whether one asset is explicitly using proxy playback in the author model.
    pub fn is_asset_proxy_mode(&self, asset_id: AssetId) -> bool {
        self.document.proxy_mode_assets.contains(&asset_id)
    }

    /// Change explicit proxy mode as a project authoring transaction.
    pub fn set_asset_proxy_mode(
        &mut self,
        asset_id: AssetId,
        enabled: bool,
    ) -> Result<Option<AuthoringCommit>> {
        if self.document.proxy_mode_assets.contains(&asset_id) == enabled {
            return Ok(None);
        }
        let before = self.document.clone();
        let mut after = before.clone();
        let changed = if enabled {
            after.proxy_mode_assets.insert(asset_id)
        } else {
            after.proxy_mode_assets.remove(&asset_id)
        };
        debug_assert!(changed);
        self.commit_project_snapshot("切换素材代理模式", before, after)
    }
}

fn snapshot_is_newer(
    current_generation: Option<AuthorGeneration>,
    current_asset_revision: Option<u64>,
    candidate_generation: AuthorGeneration,
    candidate_asset_revision: u64,
) -> bool {
    match current_generation {
        None => true,
        Some(current) if candidate_generation > current => true,
        Some(current) if candidate_generation == current => {
            current_asset_revision.is_none_or(|revision| candidate_asset_revision > revision)
        }
        Some(_) => false,
    }
}

fn sequence_commit(
    generation: AuthorGeneration,
    sequence_id: SequenceId,
    outcome: AuthoringHistoryRecordOutcome,
) -> AuthoringCommit {
    AuthoringCommit {
        generation,
        changed_sequence_ids: vec![sequence_id],
        project_wide: false,
        undo_retained: outcome.retained,
    }
}

fn next_sequence_revision(revision: SequenceRevision) -> Result<SequenceRevision> {
    revision.checked_next().ok_or_else(|| {
        session_error(
            "advance_sequence_revision",
            format!("Sequence author revision {} is exhausted", revision.get()),
        )
    })
}

fn changed_sequence_ids(
    before: &ProjectDocument,
    after: &ProjectDocument,
) -> Result<Vec<SequenceId>> {
    let before_sequences = before
        .sequences
        .sequences
        .iter()
        .map(|sequence| (sequence.id, sequence))
        .collect::<std::collections::BTreeMap<_, _>>();
    let after_sequences = after
        .sequences
        .sequences
        .iter()
        .map(|sequence| (sequence.id, sequence))
        .collect::<std::collections::BTreeMap<_, _>>();
    let ids = before_sequences
        .keys()
        .chain(after_sequences.keys())
        .copied()
        .collect::<std::collections::BTreeSet<_>>();
    let mut changed = Vec::new();
    for id in ids {
        let differs = match (before_sequences.get(&id), after_sequences.get(&id)) {
            (Some(before), Some(after)) => !before.author_state_eq_ignoring_revision(after),
            _ => true,
        };
        if differs {
            changed.push(id);
        }
    }
    Ok(changed)
}

fn sequence_revisions(
    document: &ProjectDocument,
) -> std::collections::BTreeMap<SequenceId, SequenceRevision> {
    document
        .sequences
        .sequences
        .iter()
        .map(|sequence| (sequence.id, sequence.revision))
        .collect()
}

fn next_session_sequence_revision(
    high_water: &std::collections::BTreeMap<SequenceId, SequenceRevision>,
    sequence_id: SequenceId,
    live_revision: SequenceRevision,
) -> Result<SequenceRevision> {
    let base = high_water
        .get(&sequence_id)
        .copied()
        .unwrap_or(live_revision)
        .max(live_revision);
    next_sequence_revision(base)
}

fn revision_high_water_after_document(
    previous: &std::collections::BTreeMap<SequenceId, SequenceRevision>,
    document: &ProjectDocument,
) -> std::collections::BTreeMap<SequenceId, SequenceRevision> {
    let mut next = previous.clone();
    for sequence in &document.sequences.sequences {
        next.entry(sequence.id)
            .and_modify(|revision| *revision = (*revision).max(sequence.revision))
            .or_insert(sequence.revision);
    }
    next
}

fn preserve_editor_navigation(current: &ProjectDocument, restored: &mut ProjectDocument) {
    let current_active = current.sequences.active_sequence_id;
    if restored.sequences.sequence(current_active).is_some() {
        restored.sequences.active_sequence_id = current_active;
    }
}

fn prepare_restored_project(
    current: &ProjectDocument,
    restored: &mut ProjectDocument,
    high_water: &std::collections::BTreeMap<SequenceId, SequenceRevision>,
    step_id: &str,
    expected_affected_sequence_ids: &[SequenceId],
) -> Result<(
    Vec<SequenceId>,
    std::collections::BTreeMap<SequenceId, SequenceRevision>,
)> {
    let (changed_sequence_ids, next_revision_high_water) =
        normalize_restored_project_revisions(current, restored, high_water)?;
    if changed_sequence_ids != expected_affected_sequence_ids {
        return Err(session_error(
            step_id,
            "Project History affected-Sequence evidence does not match restored content",
        ));
    }
    Ok((changed_sequence_ids, next_revision_high_water))
}

fn normalize_restored_project_revisions(
    current: &ProjectDocument,
    restored: &mut ProjectDocument,
    high_water: &std::collections::BTreeMap<SequenceId, SequenceRevision>,
) -> Result<(
    Vec<SequenceId>,
    std::collections::BTreeMap<SequenceId, SequenceRevision>,
)> {
    let changed_sequence_ids = changed_sequence_ids(current, restored)?;
    let changed = changed_sequence_ids.iter().copied().collect::<std::collections::BTreeSet<_>>();
    let current_sequences = current
        .sequences
        .sequences
        .iter()
        .map(|sequence| (sequence.id, sequence))
        .collect::<std::collections::BTreeMap<_, _>>();

    for sequence in &mut restored.sequences.sequences {
        sequence.revision = match current_sequences.get(&sequence.id).copied() {
            Some(live) if changed.contains(&sequence.id) => {
                next_session_sequence_revision(high_water, sequence.id, live.revision)?
            }
            Some(live) => live.revision,
            None => {
                let base = high_water
                    .get(&sequence.id)
                    .copied()
                    .unwrap_or(sequence.revision)
                    .max(sequence.revision);
                next_sequence_revision(base)?
            }
        };
    }

    let next_high_water = revision_high_water_after_document(high_water, restored);
    Ok((changed_sequence_ids, next_high_water))
}

fn session_error(step_id: &str, reason: impl Into<String>) -> MondrianError {
    MondrianError::WorkflowStepFailed { step_id: step_id.to_owned(), reason: reason.into() }
}

fn session_context_error(step_id: &str, error: impl std::fmt::Display) -> MondrianError {
    session_error(step_id, format!("{error:#}"))
}

// Validation prepares the entire structural revision replacement before the
// execution writer; ordinary Sequence replacement changes one existing key.
enum PreparedRevisionPublication {
    Sequence(SequenceId, SequenceRevision),
    Project(std::collections::BTreeMap<SequenceId, SequenceRevision>),
}

fn retain_navigation_sequences(navigation: &mut Vec<SequenceId>, document: &ProjectDocument) {
    navigation.retain(|id| document.sequences.sequence(*id).is_some());
    let active = document.sequences.active_sequence_id;
    while navigation.last().copied() == Some(active) {
        navigation.pop();
    }
}

// Test-only observation at the real execution gate attempt. The probe cannot
// mutate the Session and runs before acquiring its publication write guard.
#[cfg(test)]
type AuthorPublicationProbe = Box<dyn FnOnce(&AuthoringSession)>;

#[cfg(test)]
std::thread_local! {
    static AUTHOR_PUBLICATION_PROBE: std::cell::RefCell<Option<AuthorPublicationProbe>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn observe_author_publication_attempt(session: &AuthoringSession) {
    let probe = AUTHOR_PUBLICATION_PROBE.with(|slot| slot.borrow_mut().take());
    if let Some(probe) = probe {
        probe(session);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::{ProgramOutputId, ProjectColorEnvironment, ProjectSettings, TimelineTime};
    use mondrian_timeline::{AudioRouteDestination, Clip, SequenceCollection, SequenceSettings};

    fn insert_note_model_fixture(sequence: &mut Sequence) -> mondrian_timeline::AudioNoteLane {
        use mondrian_core::{AudioNoteId, AudioNoteLaneId, AuthoringList};
        use mondrian_timeline::{
            AudioNote, AudioNoteLane, AudioNoteTarget, AudioProcessorInstance,
        };
        let track_id = sequence.audio_tracks[0].id;
        let processor =
            AudioProcessorInstance::built_in(mondrian_timeline::BUILTIN_GAIN_DEFINITION_ID, 1);
        let processor_id = processor.id;
        sequence
            .audio_program
            .track_channels
            .get_mut(&track_id)
            .expect("channel")
            .strip
            .pre_fader
            .processors
            .push(processor);
        let lane = AudioNoteLane {
            schema_version: 1,
            id: AudioNoteLaneId::new(),
            target: AudioNoteTarget {
                track_id,
                processor_id,
                input_port_key: "  notes.音符  ".to_owned(),
            },
            notes: AuthoringList::from(vec![AudioNote {
                id: AudioNoteId::new(),
                start: TimelineTime::new(1001, 30000).expect("start"),
                end: TimelineTime::new(2002, 30000).expect("end"),
                channel: 3,
                key: 60,
                on_velocity: -0.0,
                off_velocity: 0.5,
                initial_pressure: None,
                pressure_points: None,
                initial_tuning: None,
                parameter_modulations: None,
                tuning_points: None,
            }]),
        };
        sequence.audio_program.note_lanes.push(lane.clone());
        lane
    }

    #[test]
    fn note_model_session_commit_noop_undo_redo_preserves_score_identity() {
        let mut session = session_with_two_sequences(true);
        let id = session.active_sequence().expect("active").id;
        let generation = session.author_generation();
        let revision = session.sequence(id).expect("origin").revision;
        let (lane, commit) = session
            .edit_sequence(id, "Add score", |sequence| {
                Ok(insert_note_model_fixture(sequence))
            })
            .expect("validated score transaction");
        assert!(commit.expect("actual author change").undo_retained);
        assert!(session.author_generation() > generation);
        assert!(session.sequence(id).expect("committed").revision > revision);
        assert_eq!(
            session
                .snapshot()
                .expect("new execution snapshot")
                .document
                .sequences
                .sequence(id)
                .expect("snapshot Sequence")
                .audio_program
                .note_lanes[0],
            lane
        );

        session
            .edit_sequence(id, "Change note", |sequence| {
                sequence.audio_program.note_lanes[0].notes[0].on_velocity = 0.25;
                Ok(())
            })
            .expect("same-ID value edit");
        let generation = session.author_generation();
        let history = session.history.diagnostics();
        let (_, noop) = session
            .edit_sequence(id, "Same value", |sequence| {
                sequence.audio_program.note_lanes[0].notes[0].on_velocity = 0.25;
                Ok(())
            })
            .expect("no-op");
        assert!(noop.is_none());
        assert_eq!(session.author_generation(), generation);
        assert_eq!(session.history.diagnostics(), history);
        session.undo().expect("Undo note value").expect("retained value edit");
        let restored = &session.sequence(id).expect("restored").audio_program.note_lanes[0];
        assert_eq!(restored.id, lane.id);
        assert_eq!(restored.notes[0].id, lane.notes[0].id);
        assert_eq!(
            restored.notes[0].on_velocity.to_bits(),
            (-0.0_f64).to_bits()
        );
        session.redo().expect("Redo value").expect("retained value edit");
        let restored = &session.sequence(id).expect("redone").audio_program.note_lanes[0];
        assert_eq!(restored.id, lane.id);
        assert_eq!(restored.target, lane.target);
        assert_eq!(restored.notes[0].id, lane.notes[0].id);
        assert_eq!(restored.notes[0].on_velocity, 0.25);
        session.undo().expect("Undo value again");
        session.undo().expect("Undo score insertion");
        assert!(session.sequence(id).expect("origin").audio_program.note_lanes.is_empty());
        session.redo().expect("Redo score insertion");
        assert_eq!(
            session.sequence(id).expect("score restored").audio_program.note_lanes[0],
            lane
        );
    }

    #[test]
    fn note_model_invalid_lone_removal_is_atomic_and_combined_removal_commits() {
        let mut session = session_with_two_sequences(false);
        let id = session.active_sequence().expect("active").id;
        let (lane, _) = session
            .edit_sequence(id, "Add score", |sequence| {
                Ok(insert_note_model_fixture(sequence))
            })
            .expect("seed score");
        let before = session.document().clone();
        let generation = session.author_generation();
        let history = session.history.diagnostics();
        assert!(session
            .edit_sequence(id, "Invalid processor removal", |sequence| {
                sequence
                    .audio_program
                    .track_channels
                    .get_mut(&lane.target.track_id)
                    .expect("channel")
                    .strip
                    .pre_fader
                    .processors
                    .clear();
                Ok(())
            })
            .is_err());
        assert_eq!(session.document(), &before);
        assert_eq!(session.author_generation(), generation);
        assert_eq!(session.history.diagnostics(), history);
        let (_, commit) = session
            .edit_sequence(id, "Remove processor and score", |sequence| {
                sequence
                    .audio_program
                    .track_channels
                    .get_mut(&lane.target.track_id)
                    .expect("channel")
                    .strip
                    .pre_fader
                    .processors
                    .clear();
                sequence.audio_program.note_lanes.clear();
                Ok(())
            })
            .expect("atomic strong-reference removal");
        assert!(commit.is_some());
        assert!(session.sequence(id).expect("removed").audio_program.note_lanes.is_empty());
        session.undo().expect("Undo both");
        assert_eq!(
            session.sequence(id).expect("restored").audio_program.note_lanes[0],
            lane
        );
    }

    #[test]
    fn note_model_existing_rack_inspection_blocks_locked_score_edit_without_commit() {
        use mondrian_timeline::{
            inspect_audio_processor_rack, AudioChannelStripOwner, AudioChannelStripRack,
            AudioProcessorRackAddress,
        };
        let mut session = session_with_two_sequences(false);
        let id = session.active_sequence().expect("active").id;
        let (lane, _) = session
            .edit_sequence(id, "Add score", |sequence| {
                Ok(insert_note_model_fixture(sequence))
            })
            .expect("seed");
        session
            .edit_sequence(id, "Lock Track", |sequence| {
                sequence.audio_tracks[0].is_locked = true;
                Ok(())
            })
            .expect("lock intent");
        let before = session.document().clone();
        let generation = session.author_generation();
        let history = session.history.diagnostics();
        let result = session.edit_sequence(id, "Edit locked score", |sequence| {
            let address = AudioProcessorRackAddress::ChannelStrip {
                owner: AudioChannelStripOwner::Track { track_id: lane.target.track_id },
                rack: AudioChannelStripRack::PreFader,
            };
            let inspection = inspect_audio_processor_rack(sequence, &address)
                .map_err(|error| session_error("note_model_edit", error.to_string()))?;
            if let Some(blocker) = inspection.edit_blocker() {
                return Err(session_error("note_model_edit", blocker.to_string()));
            }
            sequence.audio_program.note_lanes[0].notes[0].key = 61;
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(session.document(), &before);
        assert_eq!(session.author_generation(), generation);
        assert_eq!(session.history.diagnostics(), history);
    }

    #[test]
    fn note_model_pending_score_budget_failure_preserves_document_origin_and_history() {
        let mut session = session_with_two_sequences(false);
        let id = session.active_sequence().expect("active").id;
        session
            .edit_sequence(id, "Add score", |sequence| {
                insert_note_model_fixture(sequence);
                Ok(())
            })
            .expect("seed");
        let gesture = mondrian_core::AuthoringGestureId::new();
        session.begin_sequence_gesture(gesture, id).expect("calibrate");
        session
            .edit_sequence_in_gesture(gesture, id, "one note value", |sequence| {
                sequence.audio_program.note_lanes[0].notes[0].key = 61;
                Ok(())
            })
            .expect("calibrate score charge");
        let charge = session.history.diagnostics().pending_retained_bytes;
        assert!(charge > 0);
        session.cancel_sequence_gesture(gesture).expect("restore origin");
        session.history = AuthoringHistory::with_budget(
            crate::history::AuthoringHistoryBudget::new(1, 1024 * 1024, charge),
        );
        session.begin_sequence_gesture(gesture, id).expect("bounded gesture");
        session
            .edit_sequence_in_gesture(gesture, id, "one note value", |sequence| {
                sequence.audio_program.note_lanes[0].notes[0].key = 61;
                Ok(())
            })
            .expect("same pending charge fits");
        let before = session.document().clone();
        let generation = session.author_generation();
        let history = session.history.diagnostics();
        assert!(session
            .edit_sequence_in_gesture(gesture, id, "oversized score", |sequence| {
                let notes = &mut sequence.audio_program.note_lanes[0].notes;
                let template = notes[0].clone();
                for _ in 0..2048 {
                    let mut note = template.clone();
                    note.id = mondrian_core::AudioNoteId::new();
                    notes.push(note);
                }
                Ok(())
            })
            .is_err());
        assert_eq!(session.document(), &before);
        assert_eq!(session.author_generation(), generation);
        assert_eq!(session.history.diagnostics(), history);
        assert!(session.sequence_gesture_is_current(gesture, id));
        session.cancel_sequence_gesture(gesture).expect("cancel retained score origin");
        assert_eq!(
            session.sequence(id).expect("origin").audio_program.note_lanes[0].notes[0].key,
            60
        );
    }

    #[test]
    fn net_zero_gesture_preserves_the_original_redo_branch_and_charge() {
        let mut session = session_with_two_sequences(false);
        session.history =
            AuthoringHistory::with_budget(crate::history::AuthoringHistoryBudget::new(
                1,
                1024 * 1024,
                crate::history::DEFAULT_AUTHORING_HISTORY_PENDING_BYTES,
            ));
        let id = session.active_sequence().expect("Sequence").id;
        session
            .edit_sequence(id, "original branch", |sequence| {
                sequence.name = "original branch".into();
                Ok(())
            })
            .expect("author branch");
        session.undo().expect("Undo branch");
        let original = session.sequence(id).expect("origin").clone();
        let before = session.history.diagnostics();
        assert_eq!(before.redo_entries, 1);
        let gesture = mondrian_core::AuthoringGestureId::new();
        session.begin_sequence_gesture(gesture, id).expect("begin");
        session
            .edit_sequence_in_gesture(gesture, id, "temporary", |sequence| {
                sequence.name = "temporary".into();
                Ok(())
            })
            .expect("live");
        assert!(
            !session.history.can_redo(),
            "a staged non-zero edit hides the original branch"
        );
        assert_eq!(
            session.history.diagnostics().redo_entries,
            1,
            "the original branch must remain owned until the gesture is accepted"
        );
        session
            .edit_sequence_in_gesture(gesture, id, "return to origin", |sequence| {
                sequence.name = original.name.clone();
                Ok(())
            })
            .expect("return");
        session.end_sequence_gesture(gesture).expect("finish");
        assert_eq!(
            session.history.diagnostics(),
            before,
            "a net-zero interaction must preserve complete Undo/Redo, charge and counters"
        );
        session.redo().expect("original Redo");
        assert_eq!(
            session.sequence(id).expect("redone branch").name,
            "original branch"
        );
    }

    #[test]
    fn interrupted_zero_gesture_is_not_an_undo_step() {
        assert_zero_gesture_interruption(&[0]);
    }

    #[test]
    fn zero_gesture_is_removed_by_same_other_sequence_and_project_commands() {
        assert_zero_gesture_interruption(&[1, 2, 3]);
    }

    fn assert_zero_gesture_interruption(next_commands: &[u8]) {
        for &next_command in next_commands {
            let mut session = session_with_two_sequences(false);
            let id = session.active_sequence().expect("Sequence").id;
            session
                .edit_sequence(id, "baseline", |sequence| {
                    sequence.name = "baseline".into();
                    Ok(())
                })
                .expect("baseline");
            let gesture = mondrian_core::AuthoringGestureId::new();
            session.begin_sequence_gesture(gesture, id).expect("begin");
            for name in ["temporary", "baseline"] {
                session
                    .edit_sequence_in_gesture(gesture, id, "drag", |sequence| {
                        sequence.name = name.into();
                        Ok(())
                    })
                    .expect("live update");
            }
            if next_command == 0 {
                assert_eq!(
                    session.history.undo_description(),
                    Some("baseline"),
                    "an active net-zero drag must not obscure the real Undo command"
                );
            } else if next_command == 3 {
                let before = session.document().clone();
                let mut after = before.clone();
                after.meta.name = "new project name".into();
                session
                    .commit_project_snapshot("project rename", before, after)
                    .expect("project edit");
            } else {
                let target = if next_command == 1 {
                    id
                } else {
                    session.document().sequences.sequences[1].id
                };
                session
                    .edit_sequence(target, "next edit", |sequence| {
                        sequence.name = "next edit".into();
                        Ok(())
                    })
                    .expect("next edit");
            }
            if next_command != 0 {
                assert_eq!(
                    session.history.diagnostics().undo_entries,
                    2,
                    "an intervening author command must atomically remove the net-zero drag"
                );
                assert!(session.undo().expect("Undo next command").is_some());
                assert_eq!(session.sequence(id).expect("baseline").name, "baseline");
            }
            assert!(session.undo().expect("Undo baseline").is_some());
            assert_eq!(
                session.sequence(id).expect("original").name,
                "Primary",
                "Undo must skip the net-zero gesture"
            );
            assert!(!session.sequence_gesture_is_current(gesture, id));
            assert_eq!(session.history.diagnostics().undo_entries, 0);
            assert_eq!(
                session.history.diagnostics().redo_entries,
                if next_command == 0 { 1 } else { 2 }
            );
            assert!(session.redo().expect("Redo baseline").is_some());
            assert_eq!(
                session.sequence(id).expect("redone baseline").name,
                "baseline"
            );
        }
    }

    #[test]
    fn zero_gesture_cleanup_waits_for_validated_author_installation() {
        let mut session = session_with_two_sequences(false);
        let id = session.active_sequence().expect("Sequence").id;
        let gesture = mondrian_core::AuthoringGestureId::new();
        session.begin_sequence_gesture(gesture, id).expect("begin");
        for name in ["temporary", "Primary"] {
            session
                .edit_sequence_in_gesture(gesture, id, "drag", |sequence| {
                    sequence.name = name.into();
                    Ok(())
                })
                .expect("live");
        }
        let document = session.document().clone();
        let history = session.history.diagnostics();
        let generation = session.author_generation();
        assert!(session
            .edit_sequence(id, "failed", |_| {
                Err::<(), _>(session_error("injected", "failure"))
            })
            .is_err());
        for install in [false, true] {
            let (_, prepared) = session
                .prepare_sequence_edit(id, "new command", |sequence| {
                    sequence.name = "installed".into();
                    Ok(())
                })
                .expect("prepare");
            assert_eq!(session.document(), &document);
            assert_eq!(session.history.diagnostics(), history);
            assert_eq!(session.author_generation(), generation);
            assert!(session.sequence_gesture_is_current(gesture, id));
            if install {
                session.install_prepared_sequence_edit(prepared.expect("changed"));
            }
        }
        assert_eq!(session.history.diagnostics().undo_entries, 1);
        assert!(!session.sequence_gesture_is_current(gesture, id));
        session.undo().expect("Undo only real command");
        assert_eq!(session.sequence(id).expect("original").name, "Primary");
        assert_eq!(session.history.diagnostics().undo_entries, 0);
    }

    #[test]
    fn gesture_cancellation_survives_disabled_or_oversize_undo_retention() {
        for max_entries in [0, 1] {
            for cancel in [false, true] {
                let mut session = session_with_two_sequences(false);
                session.history =
                    AuthoringHistory::with_budget(crate::history::AuthoringHistoryBudget::new(
                        max_entries,
                        if max_entries == 0 { 1024 * 1024 } else { 0 },
                        1024 * 1024,
                    ));
                let id = session.active_sequence().expect("Sequence").id;
                let original = session.sequence(id).expect("origin").clone();
                let before = session.history.diagnostics();
                let gesture = mondrian_core::AuthoringGestureId::new();
                session.begin_sequence_gesture(gesture, id).expect("begin");
                for name in ["first", "second"] {
                    let commit = session
                        .edit_sequence_in_gesture(gesture, id, "drag", |sequence| {
                            sequence.name = name.into();
                            Ok(())
                        })
                        .expect("live change")
                        .1
                        .expect("commit");
                    assert!(!commit.undo_retained);
                    assert!(!session.history.can_undo());
                    assert_eq!(session.history.diagnostics().pending_entries, 1);
                    assert!(session.history.diagnostics().pending_retained_bytes <= 1024 * 1024);
                    assert!(session.sequence_gesture_is_current(gesture, id));
                }
                if cancel {
                    assert!(session.cancel_sequence_gesture(gesture).expect("cancel").is_some());
                    assert!(session
                        .sequence(id)
                        .expect("origin restored")
                        .author_state_eq_ignoring_revision(&original));
                    assert_eq!(session.history.diagnostics(), before);
                } else {
                    session.end_sequence_gesture(gesture).expect("accept unretained edit");
                    assert_eq!(session.sequence(id).expect("accepted").name, "second");
                    let history = session.history.diagnostics();
                    assert_eq!(history.pending_entries, 0);
                    assert_eq!(history.pending_retained_bytes, 0);
                    assert_eq!(history.retained_bytes, 0);
                    assert_eq!(
                        history.retention_disabled_entries,
                        u64::from(max_entries == 0)
                    );
                    assert_eq!(
                        history.oversize_dropped_entries,
                        u64::from(max_entries != 0)
                    );
                }
                assert!(!session.history.can_undo());
            }
        }
    }

    #[test]
    fn gesture_cancel_restores_exact_origin_and_original_redo_after_many_live_commits() {
        let mut session = session_with_two_sequences(false);
        session.history = AuthoringHistory::with_budget(
            crate::history::AuthoringHistoryBudget::new(1, 1024 * 1024, 1024 * 1024),
        );
        let id = session.active_sequence().expect("Sequence").id;
        session
            .edit_sequence(id, "original branch", |sequence| {
                sequence.name = "original branch".into();
                Ok(())
            })
            .expect("branch");
        session.undo().expect("Undo branch");
        let original = session.sequence(id).expect("origin").clone();
        let before = session.history.diagnostics();
        let gesture = mondrian_core::AuthoringGestureId::new();
        session.begin_sequence_gesture(gesture, id).expect("begin");
        for index in 0..100 {
            session
                .edit_sequence_in_gesture(gesture, id, "drag", |sequence| {
                    sequence.name = format!("live {index}");
                    Ok(())
                })
                .expect("live");
            let history = session.history.diagnostics();
            assert_eq!(history.pending_entries, 1);
            assert_eq!(history.redo_entries, 1);
            assert_eq!(history.retained_bytes, before.retained_bytes);
            assert_eq!(
                history.budget_evicted_entries,
                before.budget_evicted_entries
            );
        }
        let generation = session.author_generation();
        let revision = session.sequence(id).expect("live").revision;
        let commit = session
            .cancel_sequence_gesture(gesture)
            .expect("cancel")
            .expect("restore commit");
        assert!(commit.generation > generation);
        assert!(session.sequence(id).expect("restored").revision > revision);
        assert!(session
            .sequence(id)
            .expect("restored")
            .author_state_eq_ignoring_revision(&original));
        assert_eq!(session.history.diagnostics(), before);
        assert!(!session.sequence_gesture_is_current(gesture, id));
        session.redo().expect("original Redo");
        assert_eq!(
            session.sequence(id).expect("original branch").name,
            "original branch"
        );
    }

    #[test]
    fn gesture_cancel_keeps_late_live_save_completion_from_marking_origin_clean() {
        let mut session = session_with_two_sequences(true);
        let id = session.active_sequence().expect("Sequence").id;
        let origin = session.sequence(id).expect("origin").clone();
        let gesture = mondrian_core::AuthoringGestureId::new();
        session.begin_sequence_gesture(gesture, id).expect("begin");
        session
            .edit_sequence_in_gesture(gesture, id, "drag", |sequence| {
                sequence.name = "live snapshot".into();
                Ok(())
            })
            .expect("live");
        let snapshot = session.snapshot().expect("live snapshot");
        session.cancel_sequence_gesture(gesture).expect("cancel");
        session
            .mark_saved(
                snapshot.generation,
                snapshot.document.document_revision + 1,
                snapshot.asset_library_revision,
                snapshot.document.meta,
                None,
            )
            .expect("late save completion");
        assert!(session.is_dirty());
        assert!(session
            .sequence(id)
            .expect("restored")
            .author_state_eq_ignoring_revision(&origin));
        assert!(session.author_generation() > snapshot.generation);
        assert!(!session.is_current_autosaved());
        let restored = session.snapshot().expect("restored snapshot");
        session
            .mark_saved(
                restored.generation,
                restored.document.document_revision + 1,
                restored.asset_library_revision,
                restored.document.meta,
                None,
            )
            .expect("save restored origin");
        assert!(!session.is_dirty());
    }

    #[test]
    fn gesture_pending_budget_failure_is_atomic_and_keeps_the_origin_for_retry_or_cancel() {
        let mut session = session_with_two_sequences(false);
        let id = session.active_sequence().expect("Sequence").id;
        let gesture = mondrian_core::AuthoringGestureId::new();
        session.begin_sequence_gesture(gesture, id).expect("calibrate");
        session
            .edit_sequence_in_gesture(gesture, id, "drag", |sequence| {
                sequence.name = "first".into();
                Ok(())
            })
            .expect("calibrate");
        let charge = session.history.diagnostics().pending_retained_bytes;
        session.cancel_sequence_gesture(gesture).expect("cancel calibration");
        session.history = AuthoringHistory::with_budget(
            crate::history::AuthoringHistoryBudget::new(1, 1024 * 1024, charge),
        );
        session.begin_sequence_gesture(gesture, id).expect("begin bounded");
        session
            .edit_sequence_in_gesture(gesture, id, "drag", |sequence| {
                sequence.name = "first".into();
                Ok(())
            })
            .expect("exact pending capacity fits");
        let before = session.document().clone();
        let history = session.history.diagnostics();
        let generation = session.author_generation();
        assert!(session
            .edit_sequence_in_gesture(gesture, id, "oversize", |sequence| {
                sequence.name = "x".repeat(charge * 2);
                Ok(())
            })
            .is_err());
        assert_eq!(session.document(), &before);
        assert_eq!(session.history.diagnostics(), history);
        assert_eq!(session.author_generation(), generation);
        assert!(session.sequence_gesture_is_current(gesture, id));
        session.cancel_sequence_gesture(gesture).expect("cancel retained origin");
        assert_eq!(session.sequence(id).expect("origin").name, "Primary");
        assert_eq!(session.history.diagnostics().pending_retained_bytes, 0);
        session.history = AuthoringHistory::with_budget(
            crate::history::AuthoringHistoryBudget::new(1, 1024 * 1024, 0),
        );
        session.begin_sequence_gesture(gesture, id).expect("begin zero capacity");
        let before = session.document().clone();
        let history = session.history.diagnostics();
        assert!(session
            .edit_sequence_in_gesture(gesture, id, "rejected", |sequence| {
                sequence.name = "rejected".into();
                Ok(())
            })
            .is_err());
        assert_eq!(session.document(), &before);
        assert_eq!(session.history.diagnostics(), history);
        assert!(session.cancel_sequence_gesture(gesture).expect("no-op cancel").is_none());
    }

    #[test]
    fn gesture_cancel_cannot_overwrite_interleaved_author_or_close_a_newer_gesture() {
        let mut session = session_with_two_sequences(false);
        let id = session.active_sequence().expect("Sequence").id;
        let old = mondrian_core::AuthoringGestureId::new();
        session.begin_sequence_gesture(old, id).expect("begin old");
        session
            .edit_sequence_in_gesture(old, id, "old", |sequence| {
                sequence.name = "old".into();
                Ok(())
            })
            .expect("old change");
        session
            .edit_sequence(id, "interleaved", |sequence| {
                sequence.name = "interleaved".into();
                Ok(())
            })
            .expect("interleaved");
        let generation = session.author_generation();
        let history = session.history.diagnostics();
        assert!(session.cancel_sequence_gesture(old).expect("stale cancel").is_none());
        assert_eq!(
            session.sequence(id).expect("newer author").name,
            "interleaved"
        );
        assert_eq!(session.author_generation(), generation);
        assert_eq!(session.history.diagnostics(), history);
        let new = mondrian_core::AuthoringGestureId::new();
        session.begin_sequence_gesture(new, id).expect("new gesture");
        session
            .edit_sequence_in_gesture(new, id, "new", |sequence| {
                sequence.name = "new".into();
                Ok(())
            })
            .expect("new change");
        assert!(session.cancel_sequence_gesture(old).expect("foreign cancel").is_none());
        assert!(session.sequence_gesture_is_current(new, id));
        session.cancel_sequence_gesture(new).expect("new cancel");
        assert_eq!(
            session.sequence(id).expect("new origin").name,
            "interleaved"
        );
        session.undo().expect("Undo interleaved");
        assert_eq!(session.sequence(id).expect("old accepted edit").name, "old");
        session.undo().expect("Undo old");
        assert_eq!(session.sequence(id).expect("original").name, "Primary");
    }

    #[test]
    fn continuous_gesture_commits_live_and_restores_the_entire_bounded_drag() {
        let mut session = session_with_two_sequences(false);
        session.history =
            AuthoringHistory::with_budget(crate::history::AuthoringHistoryBudget::new(
                1,
                1024 * 1024,
                crate::history::DEFAULT_AUTHORING_HISTORY_PENDING_BYTES,
            ));
        let original = session.active_sequence().expect("Sequence").clone();
        let id = original.id;
        let gesture = mondrian_core::AuthoringGestureId::new();
        session.begin_sequence_gesture(gesture, id).expect("begin");
        let mut generation = session.author_generation();
        for index in 0..100 {
            let (_, commit) = session
                .edit_sequence_in_gesture(gesture, id, "drag", |sequence| {
                    sequence.name = format!("Live {index}");
                    Ok(())
                })
                .expect("validated live update");
            assert!(commit.expect("real change").undo_retained);
            assert!(session.author_generation() > generation);
            generation = session.author_generation();
            assert_eq!(
                session.sequence(id).expect("live").name,
                format!("Live {index}")
            );
            assert_eq!(session.history.diagnostics().undo_entries, 1);
            assert_eq!(session.history.diagnostics().budget_evicted_entries, 0);
        }
        assert!(session.end_sequence_gesture(gesture).expect("finish"));
        assert!(!session.sequence_gesture_is_current(gesture, id));
        assert!(session.undo().expect("Undo").is_some());
        assert!(session
            .sequence(id)
            .expect("restored")
            .author_state_eq_ignoring_revision(&original));
        assert!(session.redo().expect("Redo").is_some());
        assert_eq!(session.sequence(id).expect("redone").name, "Live 99");
    }

    #[test]
    fn gesture_noops_failures_stale_updates_and_reused_tokens_do_not_merge_other_commands() {
        let mut session = session_with_two_sequences(false);
        let id = session.active_sequence().expect("Sequence").id;
        let gesture = mondrian_core::AuthoringGestureId::new();
        session.begin_sequence_gesture(gesture, id).expect("begin");
        let generation = session.author_generation();
        assert!(session
            .edit_sequence_in_gesture(gesture, id, "noop", |_| Ok(()))
            .expect("noop")
            .1
            .is_none());
        assert_eq!(session.author_generation(), generation);
        assert!(!session.history.can_undo());
        let error = session.edit_sequence_in_gesture(gesture, id, "failed", |sequence| {
            sequence.name = "must not install".into();
            Err::<(), _>(session_error("injected", "failure"))
        });
        assert!(error.is_err());
        assert_eq!(session.author_generation(), generation);
        session
            .edit_sequence_in_gesture(gesture, id, "first", |sequence| {
                sequence.name = "first".into();
                Ok(())
            })
            .expect("first");
        session
            .edit_sequence(id, "unrelated", |sequence| {
                sequence.name = "unrelated".into();
                Ok(())
            })
            .expect("ordinary command");
        let generation = session.author_generation();
        let history = session.history.diagnostics();
        assert!(session
            .edit_sequence_in_gesture(gesture, id, "stale", |sequence| {
                sequence.name = "stale".into();
                Ok(())
            })
            .is_err());
        assert_eq!(session.author_generation(), generation);
        assert_eq!(session.history.diagnostics(), history);
        session
            .begin_sequence_gesture(gesture, id)
            .expect("new scope even with reused input token");
        session
            .edit_sequence_in_gesture(gesture, id, "second", |sequence| {
                sequence.name = "second".into();
                Ok(())
            })
            .expect("second");
        assert!(!session
            .end_sequence_gesture(mondrian_core::AuthoringGestureId::new())
            .expect("late foreign finish"));
        assert!(session.sequence_gesture_is_current(gesture, id));
        assert!(session.end_sequence_gesture(gesture).expect("finish"));
        assert_eq!(session.history.diagnostics().undo_entries, 3);
        session.undo().expect("Undo second");
        assert_eq!(session.sequence(id).expect("Sequence").name, "unrelated");
        session.undo().expect("Undo unrelated");
        assert_eq!(session.sequence(id).expect("Sequence").name, "first");
        session.undo().expect("Undo first");
        assert_eq!(session.sequence(id).expect("Sequence").name, "Primary");
    }

    #[test]
    fn finishing_zero_gesture_elides_its_history_and_charge_without_author_mutation() {
        let mut session = session_with_two_sequences(false);
        let id = session.active_sequence().expect("Sequence").id;
        session
            .edit_sequence(id, "ordinary", |sequence| {
                sequence.name = "baseline".into();
                Ok(())
            })
            .expect("baseline");
        let history = session.history.diagnostics();
        let gesture = mondrian_core::AuthoringGestureId::new();
        session.begin_sequence_gesture(gesture, id).expect("begin");
        for name in ["temporary", "baseline"] {
            session
                .edit_sequence_in_gesture(gesture, id, "drag", |sequence| {
                    sequence.name = name.into();
                    Ok(())
                })
                .expect("update");
        }
        assert_eq!(
            session.history.diagnostics().undo_entries,
            history.undo_entries
        );
        assert_eq!(session.history.diagnostics().pending_entries, 1);
        let generation = session.author_generation();
        session.end_sequence_gesture(gesture).expect("finish");
        assert_eq!(session.author_generation(), generation);
        assert_eq!(
            session.history.diagnostics().undo_entries,
            history.undo_entries
        );
        assert_eq!(
            session.history.diagnostics().retained_bytes,
            history.retained_bytes
        );
        session.undo().expect("Undo ordinary");
        assert_eq!(session.sequence(id).expect("Sequence").name, "Primary");
    }

    #[derive(Clone, Copy, Debug)]
    enum AuthorPublicationCase {
        PreparedSequence,
        Project,
        Cancel,
        Undo,
        Redo,
    }

    #[derive(Debug, PartialEq)]
    struct AuthorPublicationObservation {
        document: ProjectDocument,
        generation: AuthorGeneration,
        history: crate::history::AuthoringHistoryDiagnostics,
        high_water: std::collections::BTreeMap<SequenceId, SequenceRevision>,
        navigation: Vec<SequenceId>,
        gesture: Option<(
            AuthoringHistoryGroup,
            SequenceId,
            AuthorGeneration,
            SequenceGestureKind,
        )>,
    }

    impl AuthorPublicationObservation {
        fn capture(session: &AuthoringSession) -> Self {
            Self {
                document: session.document().clone(),
                generation: session.author_generation(),
                history: session.history().diagnostics(),
                high_water: session.sequence_revision_high_water.clone(),
                navigation: session.navigation_stack.clone(),
                gesture: session
                    .sequence_gesture
                    .map(|g| (g.group, g.sequence, g.expected_generation, g.kind)),
            }
        }
    }

    fn assert_author_publication_waits_before_canonical_mutation(case: AuthorPublicationCase) {
        use std::sync::mpsc::sync_channel;
        use std::time::Duration;
        let (ready_tx, ready_rx) = sync_channel(0);
        let (start_tx, start_rx) = sync_channel(0);
        let (probe_tx, probe_rx) = sync_channel(0);
        let (done_tx, done_rx) = sync_channel(0);
        let (release_tx, release_rx) = sync_channel(0);
        let worker = std::thread::spawn(move || {
            let mut session = session_with_two_sequences(false);
            let id = session.active_sequence().expect("actual Sequence").id;
            let mut prepared = None;
            let mut project = None;
            let mut gesture = None;
            match case {
                AuthorPublicationCase::PreparedSequence => {
                    prepared = session
                        .prepare_sequence_edit(id, "prepared rename", |s| {
                            s.name = "Published".into();
                            Ok(())
                        })
                        .expect("validated real edit")
                        .1;
                }
                AuthorPublicationCase::Project => {
                    let before = session.document().clone();
                    let mut after = before.clone();
                    after.meta.name = "Published project".into();
                    project = Some((before, after));
                }
                AuthorPublicationCase::Cancel => {
                    let token = mondrian_core::AuthoringGestureId::new();
                    session.begin_sequence_gesture(token, id).expect("real gesture");
                    session
                        .edit_sequence_in_gesture(token, id, "live", |s| {
                            s.name = "Unconfirmed".into();
                            Ok(())
                        })
                        .expect("actual live author edit");
                    gesture = Some(token);
                }
                AuthorPublicationCase::Undo | AuthorPublicationCase::Redo => {
                    session
                        .edit_sequence(id, "rename", |s| {
                            s.name = "Published".into();
                            Ok(())
                        })
                        .expect("actual reversible edit");
                    if matches!(case, AuthorPublicationCase::Redo) {
                        session.undo().expect("prepare actual Redo branch").expect("restored");
                    }
                }
            }
            let before = AuthorPublicationObservation::capture(&session);
            ready_tx
                .send((session.execution_snapshot(), before))
                .expect("send real author baseline");
            start_rx.recv().expect("execution install now owns real read guard");
            AUTHOR_PUBLICATION_PROBE.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move |actual| {
                    probe_tx
                        .send(AuthorPublicationObservation::capture(actual))
                        .expect("report actual gate-attempt state");
                }));
            });
            match case {
                AuthorPublicationCase::PreparedSequence => {
                    session.install_prepared_sequence_edit(prepared.expect("actual prepared edit"));
                }
                AuthorPublicationCase::Project => {
                    let (before, after) = project.expect("exact Project candidate");
                    session
                        .commit_project_snapshot("project", before, after)
                        .expect("canonical Project edit")
                        .expect("changed");
                }
                AuthorPublicationCase::Cancel => {
                    session
                        .cancel_sequence_gesture(gesture.expect("exact gesture"))
                        .expect("canonical cancellation")
                        .expect("restored");
                }
                AuthorPublicationCase::Undo => {
                    session.undo().expect("canonical Undo").expect("restored");
                }
                AuthorPublicationCase::Redo => {
                    session.redo().expect("canonical Redo").expect("restored");
                }
            }
            let after = AuthorPublicationObservation::capture(&session);
            let current_admitted = session.execution_snapshot().enter_commit().is_ok();
            done_tx
                .send((after, current_admitted))
                .expect("publish complete actual author outcome");
            release_rx
                .recv()
                .expect("old snapshot admission checked while Session remains live");
        });
        let (snapshot, before) = ready_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("actual prepared Session ready");
        let execution =
            snapshot.enter_commit().expect("real current execution installation admitted");
        start_tx
            .send(())
            .expect("start canonical publication while install is admitted");
        let at_attempt = probe_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("reach real publication gate");
        drop(execution);
        let (after, current_admitted) = done_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("author publication completes after execution guard leaves");
        let old_superseded = matches!(
            snapshot.enter_commit(),
            Err(crate::AuthorExecutionAdmissionError::Superseded)
        );
        release_tx.send(()).expect("allow Session retirement");
        worker.join().expect("actual author worker joined");
        assert_eq!(at_attempt, before, "{case:?}: an admitted execution install must block before ANY canonical document/history/revision/gesture publication");
        assert!(
            current_admitted && old_superseded,
            "complete publication must issue only the new canonical generation"
        );
        assert_eq!(after.generation.get(), before.generation.get() + 1);
        let name = after
            .document
            .sequences
            .sequence(after.document.sequences.active_sequence_id)
            .expect("actual installed Sequence")
            .name
            .as_str();
        match case {
            AuthorPublicationCase::PreparedSequence => {
                assert_eq!(name, "Published");
                assert_eq!(
                    (after.history.undo_entries, after.history.redo_entries),
                    (1, 0)
                );
            }
            AuthorPublicationCase::Project => {
                assert_eq!(after.document.meta.name, "Published project");
                assert_eq!(
                    (after.history.undo_entries, after.history.redo_entries),
                    (1, 0)
                );
            }
            AuthorPublicationCase::Cancel => {
                assert_eq!(name, "Primary");
                assert_eq!(
                    (
                        after.history.undo_entries,
                        after.history.redo_entries,
                        after.history.pending_entries
                    ),
                    (0, 0, 0)
                );
            }
            AuthorPublicationCase::Undo => {
                assert_eq!(name, "Primary");
                assert_eq!(
                    (after.history.undo_entries, after.history.redo_entries),
                    (0, 1)
                );
            }
            AuthorPublicationCase::Redo => {
                assert_eq!(name, "Published");
                assert_eq!(
                    (after.history.undo_entries, after.history.redo_entries),
                    (1, 0)
                );
            }
        }
    }

    #[test]
    fn author_publication_serialization_prepared_sequence_blocks_before_document_and_history() {
        assert_author_publication_waits_before_canonical_mutation(
            AuthorPublicationCase::PreparedSequence,
        );
    }

    #[test]
    fn author_publication_serialization_project_blocks_before_document_and_history() {
        assert_author_publication_waits_before_canonical_mutation(AuthorPublicationCase::Project);
    }

    #[test]
    fn author_publication_serialization_cancel_blocks_before_restoration_and_history() {
        assert_author_publication_waits_before_canonical_mutation(AuthorPublicationCase::Cancel);
    }

    #[test]
    fn author_publication_serialization_undo_blocks_before_restoration_and_cursor() {
        assert_author_publication_waits_before_canonical_mutation(AuthorPublicationCase::Undo);
    }

    #[test]
    fn author_publication_serialization_redo_blocks_before_restoration_and_cursor() {
        assert_author_publication_waits_before_canonical_mutation(AuthorPublicationCase::Redo);
    }

    #[test]
    fn author_execution_fence_all_five_real_publication_paths_revoke_prior_generation() {
        use crate::AuthorExecutionAdmissionError::Superseded;
        let mut session = session_with_two_sequences(false);
        let id = session.active_sequence().expect("actual author Sequence").id;
        let initial = session.execution_snapshot();
        let (_, prepared) = session
            .prepare_sequence_edit(id, "prepared rename", |sequence| {
                sequence.name = "Renamed".into();
                Ok(())
            })
            .expect("canonical prepared edit");
        assert!(
            initial.enter_commit().is_ok(),
            "preparation itself is not publication"
        );
        session.install_prepared_sequence_edit(prepared.expect("real authored change"));
        assert!(matches!(initial.enter_commit(), Err(Superseded)));

        let before_project = session.execution_snapshot();
        let before = session.document().clone();
        let mut after = before.clone();
        after.meta.name = "Changed project".into();
        session
            .commit_project_snapshot("project edit", before, after)
            .expect("canonical project commit")
            .expect("changed");
        assert!(matches!(before_project.enter_commit(), Err(Superseded)));

        let gesture = mondrian_core::AuthoringGestureId::new();
        session.begin_sequence_gesture(gesture, id).expect("actual author gesture");
        session
            .edit_sequence_in_gesture(gesture, id, "live", |sequence| {
                sequence.name = "Live".into();
                Ok(())
            })
            .expect("actual live author update");
        let before_cancel = session.execution_snapshot();
        session
            .cancel_sequence_gesture(gesture)
            .expect("canonical cancel restoration")
            .expect("restored");
        assert!(matches!(before_cancel.enter_commit(), Err(Superseded)));

        let before_undo = session.execution_snapshot();
        session.undo().expect("canonical Undo").expect("actual previous record");
        assert!(matches!(before_undo.enter_commit(), Err(Superseded)));
        let before_redo = session.execution_snapshot();
        session.redo().expect("canonical Redo").expect("actual redo record");
        assert!(matches!(before_redo.enter_commit(), Err(Superseded)));
        assert_eq!(
            session.execution_snapshot().generation(),
            session.author_generation()
        );
        assert!(session.execution_snapshot().enter_commit().is_ok());
    }

    #[test]
    fn author_execution_fence_noop_failure_and_discard_keep_current_generation() {
        let mut session = session_with_two_sequences(false);
        let id = session.active_sequence().expect("actual Sequence").id;
        let snapshot = session.execution_snapshot();
        let generation = session.author_generation();
        session.edit_sequence(id, "noop", |_| Ok(())).expect("canonical no-op");
        assert!(session
            .edit_sequence::<()>(id, "invalid", |_| Err(session_error(
                "owned_test",
                "refused"
            )))
            .is_err());
        let (_, prepared) = session
            .prepare_sequence_edit(id, "discard", |sequence| {
                sequence.name = "Unpublished".into();
                Ok(())
            })
            .expect("canonical preparation");
        drop(prepared);
        assert_eq!(session.author_generation(), generation);
        assert!(snapshot.enter_commit().is_ok());
    }

    #[test]
    fn author_execution_fence_close_and_reopen_do_not_revalidate_same_numeric_generation() {
        let first = session_with_two_sequences(false);
        let snapshot = first.execution_snapshot();
        let generation = first.author_generation();
        drop(first);
        assert!(matches!(
            snapshot.enter_commit(),
            Err(crate::AuthorExecutionAdmissionError::SessionClosed)
        ));
        let second = session_with_two_sequences(false);
        assert_eq!(
            second.author_generation(),
            generation,
            "same number is not the same author lifetime"
        );
        assert!(second.execution_snapshot().enter_commit().is_ok());
        assert!(matches!(
            snapshot.enter_commit(),
            Err(crate::AuthorExecutionAdmissionError::SessionClosed)
        ));
    }

    #[test]
    fn author_execution_fence_save_observation_does_not_advance_author_permission() {
        let session = session_with_two_sequences(true);
        let execution = session.execution_snapshot();
        let persisted = session.snapshot().expect("real immutable persistence snapshot");
        assert_eq!(persisted.generation, execution.generation());
        assert!(
            execution.enter_commit().is_ok(),
            "snapshot/save input is not an author commit"
        );
    }
    fn session_with_two_sequences(saved: bool) -> AuthoringSession {
        let root = tempfile::tempdir().expect("runtime tempdir").keep();
        let library = AssetLibrary::open(root.join("library")).expect("asset library");
        let primary = Sequence::new("Primary");
        let secondary = Sequence::new("Secondary");
        let mut sequences = SequenceCollection::new(primary);
        sequences.add_sequence(secondary).expect("secondary Sequence");
        let document = ProjectDocument::new(
            "Project",
            sequences,
            ProjectColorEnvironment::default(),
            SequenceSettings::default(),
            ProjectSettings::default(),
        );
        let project_file = root.join("project.mdp");
        if saved {
            AuthoringSession::open_saved(document, project_file, root, library)
                .expect("saved session")
        } else {
            AuthoringSession::new_unsaved(document, project_file, root, library)
                .expect("unsaved session")
        }
    }

    #[test]
    fn scene_light_creation_and_removal_use_project_undo_redo() {
        use mondrian_timeline::scene_light::{SceneLight, SceneLightSample};

        let mut session = session_with_two_sequences(true);
        let light = SceneLight::new("Fill", SceneLightSample::default());
        let (_, added) = session
            .edit_active_sequence("Add scene light", |sequence| {
                sequence.scene_lights.push(light.clone());
                Ok(())
            })
            .unwrap();
        assert!(added.is_some());
        assert_eq!(
            session.active_sequence().unwrap().scene_lights.as_slice(),
            std::slice::from_ref(&light)
        );
        session.undo().unwrap().unwrap();
        assert!(session.active_sequence().unwrap().scene_lights.is_empty());
        session.redo().unwrap().unwrap();
        let (_, removed) = session
            .edit_active_sequence("Remove scene light", |sequence| {
                sequence.scene_lights.retain(|candidate| candidate.id != light.id);
                Ok(())
            })
            .unwrap();
        assert!(removed.is_some());
        assert!(session.active_sequence().unwrap().scene_lights.is_empty());
        session.undo().unwrap().unwrap();
        assert_eq!(
            session.active_sequence().unwrap().scene_lights.as_slice(),
            &[light]
        );
    }

    #[test]
    fn prepared_sequence_edit_is_invisible_until_install_and_discardable() {
        let mut session = session_with_two_sequences(true);
        let sequence_id = session.active_sequence().expect("active").id;
        let generation = session.author_generation();
        let (_, discarded) = session
            .prepare_sequence_edit(sequence_id, "rename", |sequence| {
                sequence.name = "Prepared".to_owned();
                Ok(())
            })
            .expect("prepare");
        assert!(discarded.is_some());
        let candidates = discarded.as_ref().expect("prepared edit").candidate_sequences();
        assert_eq!(
            candidates.iter().find(|sequence| sequence.id == sequence_id).unwrap().name,
            "Prepared"
        );
        let unchanged = session
            .document()
            .sequences
            .sequences
            .iter()
            .find(|sequence| sequence.id != sequence_id)
            .expect("other actual Sequence");
        assert_eq!(
            candidates.iter().find(|sequence| sequence.id == unchanged.id),
            Some(unchanged),
            "the same ticket includes the unchanged dependency candidates"
        );
        assert_eq!(session.active_sequence().expect("active").name, "Primary");
        assert_eq!(session.author_generation(), generation);
        assert!(!session.history().can_undo());
        drop(discarded);
        assert_eq!(session.active_sequence().expect("active").name, "Primary");

        let (_, prepared) = session
            .prepare_sequence_edit(sequence_id, "rename", |sequence| {
                sequence.name = "Prepared".to_owned();
                Ok(())
            })
            .expect("prepare again");
        let commit = session.install_prepared_sequence_edit(prepared.expect("changed edit"));
        assert_eq!(commit.changed_sequence_ids, vec![sequence_id]);
        assert_eq!(session.active_sequence().expect("active").name, "Prepared");
        assert!(session.history().can_undo());
    }

    fn session_with_nested_audio_binding(
    ) -> (AuthoringSession, SequenceId, SequenceId, ProgramOutputId) {
        let root = tempfile::tempdir().expect("runtime tempdir").keep();
        let library = AssetLibrary::open(root.join("library")).expect("asset library");
        let child = Sequence::new("Child");
        let child_id = child.id;
        let child_output_id = child.audio_program.outputs[0].id;
        let mut parent = Sequence::new("Parent");
        let parent_id = parent.id;
        let nested = Clip::new_nested_sequence(
            child_id,
            TimelineTime::ZERO,
            TimelineTime::ONE,
            Some("Child".to_owned()),
        )
        .expect("nested Clip");
        parent
            .add_nested_audio_clip(parent.audio_tracks[0].id, nested, child_output_id)
            .expect("nested output binding");
        let mut sequences = SequenceCollection::new(parent);
        sequences.add_sequence(child).expect("child Sequence");
        let document = ProjectDocument::new(
            "Nested Project",
            sequences,
            ProjectColorEnvironment::default(),
            SequenceSettings::default(),
            ProjectSettings::default(),
        );
        let session =
            AuthoringSession::open_saved(document, root.join("project.mdp"), root, library)
                .expect("nested session");
        (session, parent_id, child_id, child_output_id)
    }

    fn replace_main_output_identity(sequence: &mut Sequence) {
        let previous = sequence.audio_program.outputs[0].id;
        let replacement = ProgramOutputId::new();
        sequence.audio_program.outputs[0].id = replacement;
        for route in &mut sequence.audio_program.routes {
            if route.destination == AudioRouteDestination::Output(previous) {
                route.destination = AudioRouteDestination::Output(replacement);
            }
        }
    }

    #[test]
    fn dependency_validation_failure_changes_no_session_authority() {
        let mut session = session_with_two_sequences(true);
        let sequence_id = session.document().sequences.default_sequence_id;
        let document_before = session.document().clone();
        let history_before = session.history().diagnostics();
        let generation_before = session.author_generation();

        let error = session
            .edit_sequence(sequence_id, "invalid nested edge", |sequence| {
                sequence.video_tracks[0].add_clip(
                    Clip::new_nested_sequence(
                        SequenceId::new(),
                        TimelineTime::ZERO,
                        TimelineTime::ONE,
                        None,
                    )
                    .expect("nested Clip"),
                )?;
                Ok(())
            })
            .expect_err("unknown child Sequence must fail");

        assert!(error.to_string().contains("嵌套序列不存在"));
        assert_eq!(session.document(), &document_before);
        assert_eq!(session.history().diagnostics(), history_before);
        assert_eq!(session.author_generation(), generation_before);
        session
            .edit_sequence(sequence_id, "valid edit after rejection", |sequence| {
                sequence.name = "Still Valid".to_owned();
                Ok(())
            })
            .expect("failed preparation must leave the certificate installable")
            .1
            .expect("valid edit commits");
    }

    #[test]
    fn stale_validation_certificate_fails_before_document_or_history_commit() {
        let mut session = session_with_two_sequences(true);
        let target_id = session.document().sequences.default_sequence_id;
        let other_id = session
            .document()
            .sequences
            .sequences
            .iter()
            .find(|sequence| sequence.id != target_id)
            .expect("other Sequence")
            .id;
        session
            .document
            .sequences
            .sequence_mut(other_id)
            .expect("other Sequence")
            .revision = SequenceRevision::new(2).expect("revision");
        let document_before = session.document().clone();
        let history_before = session.history().diagnostics();
        let generation_before = session.author_generation();

        let error = session
            .edit_sequence(target_id, "rename with stale certificate", |sequence| {
                sequence.name = "Renamed".to_owned();
                Ok(())
            })
            .expect_err("stale certificate must fail closed");

        assert!(error.to_string().contains("author baseline"));
        assert_eq!(session.document(), &document_before);
        assert_eq!(session.history().diagnostics(), history_before);
        assert_eq!(session.author_generation(), generation_before);
    }

    #[test]
    fn sequence_undo_and_redo_install_validation_certificate_atomically() {
        let (mut session, parent_id, child_id, _) = session_with_nested_audio_binding();

        session
            .edit_sequence(parent_id, "remove nested binding", |parent| {
                parent.audio_tracks[0].clips.clear();
                Ok(())
            })
            .expect("remove nested binding")
            .1
            .expect("committed removal");
        session.undo().expect("Undo").expect("restored binding");

        let history_before_failed_edit = session.history().diagnostics();
        session
            .edit_sequence(child_id, "remove bound output", |child| {
                replace_main_output_identity(child);
                Ok(())
            })
            .expect_err("Undo-restored inbound obligation must reject output removal");
        assert_eq!(session.history().diagnostics(), history_before_failed_edit);

        session.redo().expect("Redo").expect("removed binding again");
        session
            .edit_sequence(child_id, "replace unbound output", |child| {
                replace_main_output_identity(child);
                Ok(())
            })
            .expect("Redo-installed certificate must have removed the inbound obligation")
            .1
            .expect("output replacement commit");
    }

    #[test]
    fn structural_project_redo_rebuilds_the_validation_certificate() {
        let mut session = session_with_two_sequences(true);
        let parent_id = session.document().sequences.default_sequence_id;
        let child = Sequence::new("Added Child");
        let child_id = child.id;
        let before = session.document().clone();
        let mut after = before.clone();
        after.sequences.add_sequence(child).expect("add child candidate");
        session
            .commit_project_snapshot("add child Sequence", before, after)
            .expect("Project transaction")
            .expect("Project commit");

        session.undo().expect("Undo add").expect("removed child");
        assert!(session.sequence(child_id).is_none());
        session.redo().expect("Redo add").expect("restored child");

        session
            .edit_sequence(parent_id, "nest restored child", |parent| {
                parent.video_tracks[0].add_clip(
                    Clip::new_nested_sequence(
                        child_id,
                        TimelineTime::ZERO,
                        TimelineTime::ONE,
                        None,
                    )
                    .expect("nested Clip"),
                )?;
                Ok(())
            })
            .expect("rebuilt certificate must admit the restored child")
            .1
            .expect("nested edge commit");
    }

    #[test]
    fn asset_only_edits_participate_in_dirty_and_save_identity() {
        let mut session = session_with_two_sequences(true);
        let generation = session.author_generation();
        let initial_revision =
            session.asset_library().database_revision().expect("initial library revision");
        assert!(!session.is_dirty());
        assert!(session.manual_save_baseline_covers(generation, initial_revision));

        session
            .asset_library()
            .create_adjustment_layer_asset(Some("Adjustment"))
            .expect("asset edit");
        assert_eq!(session.author_generation(), generation);
        assert!(session.is_dirty());

        let snapshot = session.snapshot().expect("snapshot");
        assert!(
            !session
                .manual_save_baseline_covers(snapshot.generation, snapshot.asset_library_revision),
            "the previous baseline may not cover a same-generation Asset Library edit"
        );
        session
            .mark_saved(
                snapshot.generation,
                snapshot.document.document_revision + 1,
                snapshot.asset_library_revision,
                snapshot.document.meta,
                None,
            )
            .expect("mark saved");
        assert!(!session.is_dirty());
        assert!(session
            .manual_save_baseline_covers(snapshot.generation, snapshot.asset_library_revision));
    }

    #[test]
    fn large_proxy_set_detaches_once_and_history_reuses_immutable_allocations() {
        let mut session = session_with_two_sequences(true);
        session.document.proxy_mode_assets.extend((0..4_096).map(|_| AssetId::new()));
        let before_allocation = session.document.proxy_mode_assets.allocation_id();
        let added = AssetId::new();

        let commit = session
            .set_asset_proxy_mode(added, true)
            .expect("enable proxy mode")
            .expect("proxy mode commit");
        let after_allocation = session.document.proxy_mode_assets.allocation_id();

        assert!(commit.project_wide);
        assert_ne!(after_allocation, before_allocation);
        assert!(session.is_asset_proxy_mode(added));
        assert!(session.set_asset_proxy_mode(added, true).expect("repeat proxy mode").is_none());
        assert_eq!(
            session.document.proxy_mode_assets.allocation_id(),
            after_allocation
        );

        session.undo().expect("undo proxy mode").expect("undo commit");
        assert_eq!(
            session.document.proxy_mode_assets.allocation_id(),
            before_allocation
        );
        assert!(!session.is_asset_proxy_mode(added));

        session.redo().expect("redo proxy mode").expect("redo commit");
        assert_eq!(
            session.document.proxy_mode_assets.allocation_id(),
            after_allocation
        );
        assert!(session.is_asset_proxy_mode(added));
    }

    #[test]
    fn stale_save_completion_cannot_hide_or_overwrite_newer_author_state() {
        let mut session = session_with_two_sequences(true);
        let stale = session.snapshot().expect("stale snapshot");
        let before = session.document().clone();
        let mut after = before.clone();
        after.meta.name = "New name".to_owned();
        session
            .commit_project_snapshot("rename project", before, after)
            .expect("rename transaction")
            .expect("rename commit");

        session
            .mark_saved(
                stale.generation,
                stale.document.document_revision + 1,
                stale.asset_library_revision,
                stale.document.meta,
                None,
            )
            .expect("stale completion");

        assert_eq!(session.document().meta.name, "New name");
        assert!(session.is_dirty());
    }

    #[test]
    fn current_save_completion_cannot_forge_authored_project_metadata() {
        let mut session = session_with_two_sequences(true);
        let snapshot = session.snapshot().expect("current snapshot");
        let before_document = session.document().clone();
        let before_history = session.history().diagnostics();
        let mut forged_meta = snapshot.document.meta.clone();
        forged_meta.name = "Persistence-forged name".to_owned();

        let error = session
            .mark_saved(
                snapshot.generation,
                snapshot.document.document_revision + 1,
                snapshot.asset_library_revision,
                forged_meta,
                None,
            )
            .expect_err("persistence may not mutate authored metadata");

        assert!(error.to_string().contains("authored Project metadata"));
        assert_eq!(session.document(), &before_document);
        assert_eq!(session.history().diagnostics(), before_history);
    }

    #[test]
    fn project_wide_undo_survives_active_sequence_navigation() {
        let mut session = session_with_two_sequences(true);
        let primary_id = session.document().sequences.default_sequence_id;
        let secondary_id = session
            .document()
            .sequences
            .sequences
            .iter()
            .find(|sequence| sequence.id != primary_id)
            .expect("secondary")
            .id;
        session
            .edit_active_sequence("rename Sequence", |sequence| {
                sequence.name = "Renamed".to_owned();
                Ok(())
            })
            .expect("rename");
        session
            .switch_active_sequence(secondary_id, SequenceNavigationIntent::EnterNested)
            .expect("switch Sequence");

        let commit = session.undo().expect("undo").expect("undo entry");

        assert_eq!(
            session.document().sequences.active_sequence_id,
            secondary_id
        );
        assert_eq!(
            session.sequence(primary_id).expect("primary").name,
            "Primary"
        );
        assert_eq!(commit.changed_sequence_ids, vec![primary_id]);
    }

    #[test]
    fn failed_navigation_changes_neither_active_sequence_nor_stack() {
        let mut session = session_with_two_sequences(true);
        let active_before = session.document().sequences.active_sequence_id;
        let stack_before = session.navigation_stack().to_vec();

        session
            .switch_active_sequence(SequenceId::new(), SequenceNavigationIntent::EnterNested)
            .expect_err("unknown Sequence must reject navigation");

        assert_eq!(
            session.document().sequences.active_sequence_id,
            active_before
        );
        assert_eq!(session.navigation_stack(), stack_before);

        let missing_parent = SequenceId::new();
        session.navigation_stack.push(missing_parent);
        let stack_with_missing_parent = session.navigation_stack().to_vec();
        session
            .return_to_parent_sequence()
            .expect_err("missing parent must reject return");
        assert_eq!(
            session.document().sequences.active_sequence_id,
            active_before
        );
        assert_eq!(session.navigation_stack(), stack_with_missing_parent);
    }

    #[test]
    fn replacing_the_root_navigation_target_discards_the_nested_return_path() {
        let mut session = session_with_two_sequences(true);
        let primary_id = session.document().sequences.default_sequence_id;
        let secondary_id = session
            .document()
            .sequences
            .sequences
            .iter()
            .find(|sequence| sequence.id != primary_id)
            .expect("secondary")
            .id;
        session
            .switch_active_sequence(secondary_id, SequenceNavigationIntent::EnterNested)
            .expect("enter nested Sequence");
        assert_eq!(session.navigation_stack(), &[primary_id]);

        session
            .switch_active_sequence(primary_id, SequenceNavigationIntent::ReplaceRoot)
            .expect("replace navigation root");

        assert_eq!(session.document().sequences.active_sequence_id, primary_id);
        assert!(session.navigation_stack().is_empty());
        assert!(!session.return_to_parent_sequence().expect("empty navigation return"));
    }

    #[test]
    fn project_history_preserves_current_navigation_when_target_still_exists() {
        let mut session = session_with_two_sequences(true);
        let secondary_id = session
            .document()
            .sequences
            .sequences
            .iter()
            .find(|sequence| sequence.id != session.document().sequences.default_sequence_id)
            .expect("secondary")
            .id;
        let before = session.document().clone();
        let mut after = before.clone();
        after.settings.auto_save_interval += 1;
        session
            .commit_project_snapshot("change Project setting", before, after)
            .expect("Project transaction")
            .expect("Project commit");
        session
            .switch_active_sequence(secondary_id, SequenceNavigationIntent::EnterNested)
            .expect("switch Sequence");

        session.undo().expect("Undo Project").expect("Project history");
        assert_eq!(
            session.document().sequences.active_sequence_id,
            secondary_id
        );
        assert_eq!(session.navigation_stack().len(), 1);

        session.redo().expect("Redo Project").expect("Project history");
        assert_eq!(
            session.document().sequences.active_sequence_id,
            secondary_id
        );
        assert_eq!(session.navigation_stack().len(), 1);
    }

    #[test]
    fn structural_navigation_fallback_removes_noop_parent_tail() {
        let mut session = session_with_two_sequences(true);
        let primary_id = session.document().sequences.default_sequence_id;
        let secondary_id = session
            .document()
            .sequences
            .sequences
            .iter()
            .find(|sequence| sequence.id != primary_id)
            .expect("secondary")
            .id;
        session
            .switch_active_sequence(secondary_id, SequenceNavigationIntent::EnterNested)
            .expect("switch Sequence");
        assert_eq!(session.navigation_stack(), &[primary_id]);

        let before = session.document().clone();
        let mut after = before.clone();
        let secondary_index = after
            .sequences
            .sequences
            .iter()
            .position(|sequence| sequence.id == secondary_id)
            .expect("secondary index");
        after.sequences.sequences.remove(secondary_index);
        after.sequences.active_sequence_id = primary_id;
        session
            .commit_project_snapshot("remove active Sequence", before, after)
            .expect("Project transaction")
            .expect("Project commit");

        assert_eq!(session.document().sequences.active_sequence_id, primary_id);
        assert!(session.navigation_stack().is_empty());
        assert!(!session.return_to_parent_sequence().expect("empty navigation return"));
    }

    #[test]
    fn project_only_settings_advance_generation_without_rewriting_sequences() {
        let mut session = session_with_two_sequences(true);
        let generation = session.author_generation();
        let revisions = session
            .document()
            .sequences
            .sequences
            .iter()
            .map(|sequence| (sequence.id, sequence.revision))
            .collect::<std::collections::BTreeMap<_, _>>();
        let before = session.document().clone();
        let mut after = before.clone();
        after.settings.auto_save_interval += 1;

        let commit = session
            .commit_project_snapshot("change Project settings", before, after)
            .expect("project transaction")
            .expect("Project commit");

        assert!(commit.project_wide);
        assert!(commit.changed_sequence_ids.is_empty());
        assert_eq!(
            commit.generation,
            generation.next().expect("next author generation")
        );
        assert_eq!(session.author_generation(), commit.generation);
        for (sequence_id, previous) in revisions {
            assert_eq!(
                session.sequence(sequence_id).expect("Sequence").revision,
                previous
            );
        }
    }

    #[test]
    fn project_candidate_without_authored_change_is_a_true_noop() {
        let mut session = session_with_two_sequences(true);
        let generation_before = session.author_generation();
        let history_before = session.history().diagnostics();
        let document_before = session.document().clone();
        let sequence_id = document_before.sequences.default_sequence_id;
        let mut forged = document_before.clone();
        forged.sequences.sequence_mut(sequence_id).expect("default Sequence").revision =
            SequenceRevision::new(u64::MAX).expect("forged revision");
        forged.document_revision = u64::MAX;
        forged.meta.updated_at += std::time::Duration::from_secs(1);
        forged.sequences.active_sequence_id = forged
            .sequences
            .sequences
            .iter()
            .find(|sequence| sequence.id != sequence_id)
            .expect("secondary")
            .id;

        let commit = session
            .commit_project_snapshot("forged no-op", document_before.clone(), forged)
            .expect("no-op detection");

        assert!(commit.is_none());
        assert_eq!(session.document(), &document_before);
        assert_eq!(session.author_generation(), generation_before);
        assert_eq!(session.history().diagnostics(), history_before);
    }

    #[test]
    fn interleaved_project_and_sequence_history_never_rolls_back_sequence_revision() {
        let mut session = session_with_two_sequences(true);
        let sequence_id = session.document().sequences.default_sequence_id;

        let project_before = session.document().clone();
        let mut project_after = project_before.clone();
        project_after.settings.auto_save_interval += 1;
        session
            .commit_project_snapshot("change Project setting", project_before, project_after)
            .expect("Project transaction")
            .expect("Project commit");

        session
            .edit_sequence(sequence_id, "rename Sequence", |sequence| {
                sequence.name = "Renamed".to_owned();
                Ok(())
            })
            .expect("Sequence transaction");
        assert_eq!(
            session.sequence(sequence_id).expect("Sequence").revision.get(),
            2
        );

        session.undo().expect("Undo Sequence").expect("Sequence history");
        let after_sequence_undo =
            session.sequence(sequence_id).expect("Sequence after Undo").revision;
        assert_eq!(after_sequence_undo.get(), 3);

        let project_undo = session.undo().expect("Undo Project").expect("Project history");
        assert!(project_undo.changed_sequence_ids.is_empty());
        assert_eq!(
            session.sequence(sequence_id).expect("Sequence after Project Undo").revision,
            after_sequence_undo,
            "Project-only History must preserve the live Sequence revision"
        );

        let project_redo = session.redo().expect("Redo Project").expect("Project history");
        assert!(project_redo.changed_sequence_ids.is_empty());
        assert_eq!(
            session.sequence(sequence_id).expect("Sequence after Project Redo").revision,
            after_sequence_undo
        );

        session.redo().expect("Redo Sequence").expect("Sequence history");
        assert_eq!(
            session.sequence(sequence_id).expect("Sequence after Redo").revision.get(),
            4
        );
        assert_eq!(
            session.sequence(sequence_id).expect("Sequence after Redo").name,
            "Renamed"
        );
    }

    #[test]
    fn repeatedly_restored_sequence_identity_uses_session_high_water_revision() {
        let mut session = session_with_two_sequences(true);
        let restored = Sequence::new("Restored");
        let restored_id = restored.id;
        let before = session.document().clone();
        let mut after = before.clone();
        after.sequences.add_sequence(restored).expect("add Sequence candidate");
        session
            .commit_project_snapshot("add Sequence", before, after)
            .expect("add Sequence transaction")
            .expect("add Sequence commit");
        assert_eq!(
            session.sequence(restored_id).expect("added Sequence").revision.get(),
            1
        );

        session.undo().expect("Undo add").expect("add history");
        assert!(session.sequence(restored_id).is_none());
        session.redo().expect("Redo add").expect("add history");
        assert_eq!(
            session.sequence(restored_id).expect("first restore").revision.get(),
            2
        );

        session.undo().expect("Undo add again").expect("add history");
        assert!(session.sequence(restored_id).is_none());
        session.redo().expect("Redo add again").expect("add history");
        assert_eq!(
            session.sequence(restored_id).expect("second restore").revision.get(),
            3
        );
    }

    #[test]
    fn project_commit_cannot_forge_revision_for_unchanged_sequence_content() {
        let mut session = session_with_two_sequences(true);
        let sequence_id = session.document().sequences.default_sequence_id;
        let previous_revision = session.sequence(sequence_id).expect("default Sequence").revision;
        let before = session.document().clone();
        let mut after = before.clone();
        after.settings.auto_save_interval += 1;
        after.sequences.sequence_mut(sequence_id).expect("default Sequence").revision =
            SequenceRevision::new(u64::MAX).expect("forged revision");

        let commit = session
            .commit_project_snapshot("Project setting with forged revision", before, after)
            .expect("Project-only transaction")
            .expect("Project commit");

        assert!(commit.project_wide);
        assert!(commit.changed_sequence_ids.is_empty());
        assert_eq!(
            session.sequence(sequence_id).expect("default Sequence").revision,
            previous_revision
        );
    }

    #[test]
    fn failed_sequence_transaction_leaves_document_generation_and_history_unchanged() {
        let mut session = session_with_two_sequences(true);
        let document_before = serde_json::to_vec(session.document()).expect("serialize document");
        let generation_before = session.author_generation();
        let history_before = session.history().diagnostics();

        let error = session
            .edit_active_sequence("failing edit", |sequence| {
                sequence.name = "must not escape".to_owned();
                Err::<(), _>(session_error("test_edit", "deliberate failure"))
            })
            .expect_err("candidate edit must fail");

        assert!(error.to_string().contains("deliberate failure"));
        assert_eq!(
            serde_json::to_vec(session.document()).expect("serialize unchanged document"),
            document_before
        );
        assert_eq!(session.author_generation(), generation_before);
        assert_eq!(session.history().diagnostics(), history_before);
    }

    #[test]
    fn failed_sequence_overlay_validation_is_atomic() {
        let mut session = session_with_two_sequences(true);
        let primary_id = session.document.sequences.default_sequence_id;
        let secondary_id = session
            .document
            .sequences
            .sequences
            .iter()
            .find(|sequence| sequence.id != primary_id)
            .expect("secondary Sequence")
            .id;
        let secondary = session
            .document_mut_for_test_fixture()
            .sequences
            .sequence_mut(secondary_id)
            .expect("secondary Sequence");
        secondary.video_tracks[0]
            .add_clip(
                mondrian_timeline::Clip::new_nested_sequence(
                    primary_id,
                    TimelineTime::ZERO,
                    TimelineTime::ONE,
                    Some("Primary".to_owned()),
                )
                .expect("valid primary placement"),
            )
            .expect("add primary placement");
        session.document().validate().expect("canonical Project before edit");

        let document_before = serde_json::to_vec(session.document()).expect("serialize document");
        let generation_before = session.author_generation();
        let history_before = session.history().diagnostics();
        let before = session.sequence(primary_id).expect("primary Sequence").clone();
        let mut after = before.clone();
        after.video_tracks[0]
            .add_clip(
                mondrian_timeline::Clip::new_nested_sequence(
                    secondary_id,
                    TimelineTime::ZERO,
                    TimelineTime::ONE,
                    Some("Secondary".to_owned()),
                )
                .expect("valid secondary placement"),
            )
            .expect("add secondary placement");

        let error = session
            .commit_sequence_snapshot("introduce nesting cycle", before, after)
            .expect_err("incremental dependency validation must reject the cycle");

        assert!(error.to_string().contains("检测到序列嵌套循环"));
        assert_eq!(
            serde_json::to_vec(session.document()).expect("serialize unchanged document"),
            document_before
        );
        assert_eq!(session.author_generation(), generation_before);
        assert_eq!(session.history().diagnostics(), history_before);
    }

    #[test]
    fn sequence_commit_and_undo_preserve_unrelated_sequence_exactly() {
        let mut session = session_with_two_sequences(true);
        let primary_id = session.document.sequences.default_sequence_id;
        let secondary_id = session
            .document
            .sequences
            .sequences
            .iter()
            .find(|sequence| sequence.id != primary_id)
            .expect("secondary Sequence")
            .id;
        let unrelated_before =
            serde_json::to_vec(session.sequence(secondary_id).expect("unrelated Sequence"))
                .expect("serialize unrelated Sequence");

        let (_, commit) = session
            .edit_active_sequence("rename primary", |sequence| {
                sequence.name = "Renamed Primary".to_owned();
                Ok(())
            })
            .expect("commit Sequence edit");

        assert_eq!(
            commit.expect("non-empty edit commit").changed_sequence_ids,
            vec![primary_id]
        );
        assert_eq!(
            serde_json::to_vec(
                session.sequence(secondary_id).expect("unrelated Sequence after commit")
            )
            .expect("serialize unrelated Sequence after commit"),
            unrelated_before
        );

        let undo = session.undo().expect("Undo request").expect("Undo entry");

        assert_eq!(undo.changed_sequence_ids, vec![primary_id]);
        assert_eq!(
            session.sequence(primary_id).expect("restored primary Sequence").name,
            "Primary"
        );
        assert_eq!(
            serde_json::to_vec(
                session.sequence(secondary_id).expect("unrelated Sequence after Undo")
            )
            .expect("serialize unrelated Sequence after Undo"),
            unrelated_before
        );
    }

    #[test]
    fn forged_same_revision_sequence_before_snapshot_is_rejected_atomically() {
        let mut session = session_with_two_sequences(true);
        let document_before = serde_json::to_vec(session.document()).expect("serialize document");
        let generation_before = session.author_generation();
        let history_before = session.history().diagnostics();
        let mut forged_before = session.active_sequence().expect("active Sequence").clone();
        forged_before.name = "state that never committed".to_owned();
        let mut after = forged_before.clone();
        after.name = "proposed edit".to_owned();

        let error = session
            .commit_sequence_snapshot("forged before snapshot", forged_before, after)
            .expect_err("same revision is insufficient without exact before content");

        assert!(error.to_string().contains("content changed outside the transaction"));
        assert_eq!(
            serde_json::to_vec(session.document()).expect("serialize unchanged document"),
            document_before
        );
        assert_eq!(session.author_generation(), generation_before);
        assert_eq!(session.history().diagnostics(), history_before);
    }

    #[test]
    fn exhausted_author_generation_rejects_sequence_commit_before_history_or_document_changes() {
        let mut session = session_with_two_sequences(true);
        session.author_generation = AuthorGeneration(u64::MAX);
        let document_before = serde_json::to_vec(session.document()).expect("serialize document");
        let history_before = session.history().diagnostics();
        let before = session.active_sequence().expect("active Sequence").clone();
        let mut after = before.clone();
        after.name = "must not commit".to_owned();

        let error = session
            .commit_sequence_snapshot("generation exhaustion", before, after)
            .expect_err("exhausted generation must reject commit");

        assert!(error.to_string().contains("author generation exhausted"));
        assert_eq!(
            serde_json::to_vec(session.document()).expect("serialize unchanged document"),
            document_before
        );
        assert_eq!(session.author_generation(), AuthorGeneration(u64::MAX));
        assert_eq!(session.history().diagnostics(), history_before);
    }

    #[test]
    fn exhausted_sequence_revision_rejects_commit_before_history_or_document_changes() {
        let mut session = session_with_two_sequences(true);
        let sequence = session.document.sequences.active_mut().expect("active Sequence");
        sequence.revision = SequenceRevision::new(u64::MAX).expect("maximum revision");
        let document_before = serde_json::to_vec(session.document()).expect("serialize document");
        let generation_before = session.author_generation();
        let history_before = session.history().diagnostics();
        let before = session.active_sequence().expect("active Sequence").clone();
        let mut after = before.clone();
        after.name = "must not commit".to_owned();

        let error = session
            .commit_sequence_snapshot("revision exhaustion", before, after)
            .expect_err("exhausted revision must reject commit");

        assert!(error.to_string().contains("author revision"));
        assert_eq!(
            serde_json::to_vec(session.document()).expect("serialize unchanged document"),
            document_before
        );
        assert_eq!(session.author_generation(), generation_before);
        assert_eq!(session.history().diagnostics(), history_before);
    }

    #[test]
    fn exhausted_author_generation_rejects_project_commit_before_history_or_document_changes() {
        let mut session = session_with_two_sequences(true);
        session.author_generation = AuthorGeneration(u64::MAX);
        let document_before = serde_json::to_vec(session.document()).expect("serialize document");
        let history_before = session.history().diagnostics();
        let before = session.document().clone();
        let mut after = before.clone();
        after.settings.auto_save_interval += 1;

        let error = session
            .commit_project_snapshot("generation exhaustion", before, after)
            .expect_err("exhausted generation must reject commit");

        assert!(error.to_string().contains("author generation exhausted"));
        assert_eq!(
            serde_json::to_vec(session.document()).expect("serialize unchanged document"),
            document_before
        );
        assert_eq!(session.author_generation(), AuthorGeneration(u64::MAX));
        assert_eq!(session.history().diagnostics(), history_before);
    }

    #[test]
    fn exhausted_sequence_revision_rejects_multi_sequence_project_commit_atomically() {
        let mut session = session_with_two_sequences(true);
        let sequence_ids = session
            .document
            .sequences
            .sequences
            .iter()
            .map(|sequence| sequence.id)
            .collect::<Vec<_>>();
        session
            .document
            .sequences
            .sequence_mut(sequence_ids[1])
            .expect("second Sequence")
            .revision = SequenceRevision::new(u64::MAX).expect("maximum revision");
        let document_before = serde_json::to_vec(session.document()).expect("serialize document");
        let generation_before = session.author_generation();
        let history_before = session.history().diagnostics();
        let before = session.document().clone();
        let mut after = before.clone();
        after.sequences.sequence_mut(sequence_ids[0]).expect("first Sequence").name =
            "First changed".to_owned();
        after.sequences.sequence_mut(sequence_ids[1]).expect("second Sequence").name =
            "Second changed".to_owned();

        let error = session
            .commit_project_snapshot("multi-Sequence revision exhaustion", before, after)
            .expect_err("one exhausted Sequence must reject the whole Project transaction");

        assert!(error.to_string().contains("author revision"));
        assert_eq!(
            serde_json::to_vec(session.document()).expect("serialize unchanged document"),
            document_before
        );
        assert_eq!(session.author_generation(), generation_before);
        assert_eq!(session.history().diagnostics(), history_before);
    }

    #[test]
    fn exhausted_author_generation_rejects_undo_without_moving_history_or_document() {
        let mut session = session_with_two_sequences(true);
        session
            .edit_active_sequence("rename", |sequence| {
                sequence.name = "Renamed".to_owned();
                Ok(())
            })
            .expect("rename");
        session.author_generation = AuthorGeneration(u64::MAX);
        let document_before = serde_json::to_vec(session.document()).expect("serialize document");
        let history_before = session.history().diagnostics();

        let error = session.undo().expect_err("exhausted generation must reject Undo");

        assert!(error.to_string().contains("author generation exhausted"));
        assert_eq!(
            serde_json::to_vec(session.document()).expect("serialize unchanged document"),
            document_before
        );
        assert_eq!(session.author_generation(), AuthorGeneration(u64::MAX));
        assert_eq!(session.history().diagnostics(), history_before);
    }

    #[test]
    fn exhausted_sequence_revision_rejects_prepared_undo_without_moving_history_or_document() {
        let mut session = session_with_two_sequences(true);
        session
            .edit_active_sequence("rename", |sequence| {
                sequence.name = "Renamed".to_owned();
                Ok(())
            })
            .expect("rename");
        session.document.sequences.active_mut().expect("active Sequence").revision =
            SequenceRevision::new(u64::MAX).expect("maximum revision");
        let document_before = serde_json::to_vec(session.document()).expect("serialize document");
        let generation_before = session.author_generation();
        let history_before = session.history().diagnostics();

        let error = session.undo().expect_err("exhausted revision must reject Undo");

        assert!(error.to_string().contains("author revision"));
        assert_eq!(
            serde_json::to_vec(session.document()).expect("serialize unchanged document"),
            document_before
        );
        assert_eq!(session.author_generation(), generation_before);
        assert_eq!(session.history().diagnostics(), history_before);
    }

    #[test]
    fn exhausted_sequence_revision_rejects_redo_without_moving_history_or_document() {
        let mut session = session_with_two_sequences(true);
        session
            .edit_active_sequence("rename", |sequence| {
                sequence.name = "Renamed".to_owned();
                Ok(())
            })
            .expect("rename");
        session.undo().expect("Undo").expect("Undo entry");
        session.document.sequences.active_mut().expect("active Sequence").revision =
            SequenceRevision::new(u64::MAX).expect("maximum revision");
        let document_before = serde_json::to_vec(session.document()).expect("serialize document");
        let generation_before = session.author_generation();
        let history_before = session.history().diagnostics();

        let error = session.redo().expect_err("exhausted revision must reject Redo");

        assert!(error.to_string().contains("author revision"));
        assert_eq!(
            serde_json::to_vec(session.document()).expect("serialize unchanged document"),
            document_before
        );
        assert_eq!(session.author_generation(), generation_before);
        assert_eq!(session.history().diagnostics(), history_before);
    }

    #[test]
    fn exhausted_high_water_rejects_project_undo_atomically() {
        let mut session = session_with_two_sequences(true);
        let sequence_id = session.document().sequences.default_sequence_id;
        let before = session.document().clone();
        let mut after = before.clone();
        after.sequences.sequence_mut(sequence_id).expect("default Sequence").name =
            "Project-renamed".to_owned();
        session
            .commit_project_snapshot("Project Sequence rename", before, after)
            .expect("Project transaction")
            .expect("Project commit");
        session.sequence_revision_high_water.insert(
            sequence_id,
            SequenceRevision::new(u64::MAX).expect("maximum revision"),
        );
        let document_before = serde_json::to_vec(session.document()).expect("serialize document");
        let generation_before = session.author_generation();
        let history_before = session.history().diagnostics();
        let high_water_before = session.sequence_revision_high_water.clone();
        let navigation_before = session.navigation_stack.clone();

        let error = session.undo().expect_err("exhausted high-water must reject Project Undo");

        assert!(error.to_string().contains("author revision"));
        assert_eq!(
            serde_json::to_vec(session.document()).expect("serialize unchanged document"),
            document_before
        );
        assert_eq!(session.author_generation(), generation_before);
        assert_eq!(session.history().diagnostics(), history_before);
        assert_eq!(session.sequence_revision_high_water, high_water_before);
        assert_eq!(session.navigation_stack, navigation_before);
    }

    #[test]
    fn exhausted_tombstone_high_water_rejects_project_redo_atomically() {
        let mut session = session_with_two_sequences(true);
        let restored = Sequence::new("Restored");
        let restored_id = restored.id;
        let before = session.document().clone();
        let mut after = before.clone();
        after.sequences.add_sequence(restored).expect("add Sequence candidate");
        session
            .commit_project_snapshot("add Sequence", before, after)
            .expect("Project transaction")
            .expect("Project commit");
        session.undo().expect("Undo add").expect("add History");
        assert!(session.sequence(restored_id).is_none());
        session.sequence_revision_high_water.insert(
            restored_id,
            SequenceRevision::new(u64::MAX).expect("maximum revision"),
        );
        let document_before = serde_json::to_vec(session.document()).expect("serialize document");
        let generation_before = session.author_generation();
        let history_before = session.history().diagnostics();
        let high_water_before = session.sequence_revision_high_water.clone();
        let navigation_before = session.navigation_stack.clone();

        let error = session.redo().expect_err("exhausted tombstone must reject Project Redo");

        assert!(error.to_string().contains("author revision"));
        assert_eq!(
            serde_json::to_vec(session.document()).expect("serialize unchanged document"),
            document_before
        );
        assert_eq!(session.author_generation(), generation_before);
        assert_eq!(session.history().diagnostics(), history_before);
        assert_eq!(session.sequence_revision_high_water, high_water_before);
        assert_eq!(session.navigation_stack, navigation_before);
    }

    #[test]
    fn native_state_gesture_refuses_unretained_commit_without_losing_boundary_or_origin() {
        for max_entries in [0, 1] {
            let mut session = session_with_two_sequences(false);
            session.history =
                AuthoringHistory::with_budget(crate::history::AuthoringHistoryBudget::new(
                    max_entries,
                    if max_entries == 0 { 1024 * 1024 } else { 0 },
                    1024 * 1024,
                ));
            let id = session.active_sequence().expect("Sequence").id;
            let original = session.document().clone();
            let generation = session.author_generation();
            let history = session.history().diagnostics();
            let gesture = mondrian_core::AuthoringGestureId::new();
            session.begin_native_sequence_gesture(gesture, id).expect("native boundary");
            assert!(session
                .edit_native_sequence_gesture(gesture, id, "native author update", |sequence| {
                    sequence.name = "Must be rejected before installation".to_owned();
                    Ok(())
                })
                .is_err());
            assert_eq!(session.document(), &original);
            assert_eq!(session.author_generation(), generation);
            assert_eq!(session.history().diagnostics(), history);
            assert!(session.has_pending_native_authoring());
            assert!(session.snapshot().is_err());
            assert!(session
                .cancel_sequence_gesture(gesture)
                .expect("cancel empty native boundary")
                .is_none());
            assert!(!session.has_pending_native_authoring());
            session.snapshot().expect("coherent origin can save");
        }
    }
}
