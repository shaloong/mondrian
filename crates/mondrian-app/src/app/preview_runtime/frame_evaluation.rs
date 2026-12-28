//! Terminal frame-evaluation contract shared by every Preview consumer.
//!
//! This Module defines the boundary that keeps
//!
//! ```text
//! "what does this frame look like"
//! ```
//!
//! separate from
//!
//! ```text
//! "why are we computing it now, what is its deadline, is it a successor"
//! ```
//!
//! A [`FrameEvaluationKey`] contains only factors that change the resolved
//! picture. Scheduling state (epoch, playing, seek source, deadlines,
//! successor/current role) lives in [`PreviewExecutionIntent`] and never
//! enters the key, so the same evaluation can be reused across a
//! successor-to-current promotion or a play/pause transition. Media
//! asynchrony is carried as typed [`EvaluationDependency`]s and drives a
//! [`EvaluationState`] machine instead of a boolean memo.
//!
//! The long-term rule enforced here is:
//!
//! > One semantic frame evaluation has exactly one authoritative producer;
//! > GPU production, CPU production, presentation arbitration, and headless
//! > consumers only consume [`ResolvedFrameEvaluation`].
//!
//! P6 commit 1 declares the interface types with behavior unchanged; the
//! coordinator that produces them is wired in by later commits. Remove this
//! module-level expect once every type below is constructed by the runtime.
#![expect(
    dead_code,
    reason = "P6 commit 1: interface types; wired in by later commits"
)]

use std::sync::Arc;

use mondrian_core::display_contract::DisplayOutputIdentity;
use mondrian_core::types::{ColorSpace, SequenceId};
use mondrian_core::SequenceRevision;
use mondrian_playback::PreviewResolutionScale;
use mondrian_render_cache::TimelineRenderCacheIdentity;
use mondrian_timeline::sequence::ProgramColorContext;

use crate::app::preview_access_mode::{MediaPreviewKey, MediaPreviewRequestPriority};
use crate::app::preview_execution::PreviewOutputKey;
use crate::app::preview_runtime::PreviewAuthoringSnapshot;
use crate::app::preview_viewer_plan::{ResolvedPreviewElement, ResolvedPreviewTransitionInput};

/// What changes the resolved picture for one timeline frame.
///
/// Everything in this key must be a factor of [`ResolvedFrameEvaluation`]
/// content. Scheduling state is intentionally absent: `playing`, seek
/// source, epochs, deadlines, and request priority never appear here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrameEvaluationKey {
    pub(crate) sequence_id: SequenceId,
    pub(crate) sequence_revision: SequenceRevision,
    /// Project author generation; an authoring mutation changes the picture.
    pub(crate) author_generation: u64,
    /// Exact timeline frame being evaluated.
    pub(crate) frame: i64,
    /// Output extent in logical pixels.
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// Source representation selected for this consumer from runtime quality.
    pub(crate) runtime_scale: PreviewResolutionScale,
    /// Nested canvases and proxy eligibility also differ at equal root extents.
    pub(crate) raster_requirement: crate::app::preview_quality::PreviewRasterRequirement,
    /// Display color space that shapes the monitor adaptation boundary.
    pub(crate) display_color_space: ColorSpace,
    /// Display output contract identity, when one is attached.
    pub(crate) display_contract_identity: Option<DisplayOutputIdentity>,
}

/// Immutable input for one frame evaluation.
///
/// `authoring` is currently a borrowed snapshot; a future refactor may
/// promote it to `Arc<AuthoringSnapshot>` so one evaluation observes one
/// world state without borrowing mutable authoring during resolve.
pub(crate) struct FrameEvaluationRequest<'a> {
    pub(crate) key: FrameEvaluationKey,
    pub(crate) authoring: &'a PreviewAuthoringSnapshot<'a>,
}

/// Execution intent attached to one frame request.
///
/// This is scheduling and consumer identity, never frame content. Two
/// requests with the same [`FrameEvaluationKey`] but different intents
/// share one evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PreviewExecutionIntent {
    pub(crate) mode: PreviewMode,
    pub(crate) role: PreviewRole,
    pub(crate) priority: MediaPreviewRequestPriority,
}

impl PreviewExecutionIntent {
    pub(crate) const fn current(mode: PreviewMode) -> Self {
        Self {
            mode,
            role: PreviewRole::Current,
            priority: MediaPreviewRequestPriority::Current,
        }
    }

    pub(crate) const fn successor(mode: PreviewMode) -> Self {
        Self {
            mode,
            role: PreviewRole::Successor,
            priority: MediaPreviewRequestPriority::Prefetch,
        }
    }
}

/// Consumer class that requested the frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewMode {
    Playback,
    Scrub,
    Still,
    Headless,
}

/// Whether the request is the visible current frame or speculative
/// immediate-successor preparation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewRole {
    Current,
    Successor,
}

/// One complete authoritative evaluation request.
pub(crate) struct PreviewFrameRequest<'a> {
    pub(crate) evaluation: FrameEvaluationRequest<'a>,
    pub(crate) intent: PreviewExecutionIntent,
}

/// Outcome of one frame evaluation lookup/resolve attempt.
///
/// [`EvaluationState`] is the coordinator-shaped view used once dependency
/// tracking lands; [`FrameResolutionOutcome`] is the resolver-shaped view
/// that preserves every branch of today's single resolve call so consumers
/// keep their branch-local side effects while sharing the evaluation
/// construction.
pub(crate) enum FrameResolutionOutcome {
    /// A fully resolved, immutable evaluation is available.
    Ready(Arc<ResolvedFrameEvaluation>),
    /// The frame resolves to the transparent canvas.
    Empty,
    /// Resolution is blocked on one concrete dependency.
    Pending(crate::app::preview_timeline_execution::PreviewTimelinePendingDependency),
    /// Resolution failed closed with a typed reason.
    Unavailable(crate::app::preview_unavailability::PreviewUnavailability),
}

/// Outcome of one evaluation lookup/resolve attempt.
pub(crate) enum EvaluationState {
    /// A fully resolved, immutable evaluation is available.
    Ready(Arc<ResolvedFrameEvaluation>),
    /// Resolution is blocked on concrete dependencies. Re-resolve is
    /// deferred until one of them is invalidated; repeated acquires with
    /// unchanged dependencies must not re-resolve.
    Waiting(Arc<[EvaluationDependency]>),
    /// Resolution failed closed with a typed reason.
    Unavailable(EvaluationUnavailableReason),
}

/// Typed dependency of one frame evaluation.
///
/// Media dependencies retain the complete physical request identity. This
/// keeps completion of one source sample, proxy, color interpretation, or
/// hardware-preparation intent from invalidating another sample of the same
/// Asset.
#[derive(Debug, Clone)]
pub(crate) enum EvaluationDependency {
    /// Exact media work has an admitted queued/in-flight producer. Transient
    /// admission deferrals are deliberately never represented here.
    MediaProducer(MediaPreviewKey),
    /// A fixed original-media sample whose profile affects the frame.
    GrainSource(MediaPreviewKey),
    CleanPlate(Arc<crate::app::preview_timeline_execution::CleanPlateSourceEvidence>),
    OrderedProjection(Arc<crate::app::preview_timeline_execution::auxiliary_projection::PreviewAuxiliaryProjectionContext>),
}

impl PartialEq for EvaluationDependency {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::MediaProducer(a), Self::MediaProducer(b))
            | (Self::GrainSource(a), Self::GrainSource(b)) => a == b,
            (Self::CleanPlate(a), Self::CleanPlate(b)) => Arc::ptr_eq(a, b),
            (Self::OrderedProjection(a), Self::OrderedProjection(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}
impl Eq for EvaluationDependency {}

impl EvaluationDependency {
    pub(super) const fn media_key(&self) -> Option<&MediaPreviewKey> {
        match self {
            Self::MediaProducer(key) | Self::GrainSource(key) => Some(key),
            Self::CleanPlate(_) | Self::OrderedProjection(_) => None,
        }
    }
}

/// Typed reason why evaluation could not produce a plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EvaluationUnavailableReason {
    NoActiveSequence,
    TimelineUnavailable,
}

/// Immutable, generation-independent authoritative frame plan.
///
/// `output_key` is constructed exactly once here; consumers must read it,
/// never re-hash the plan. `elements` are held as `Arc` handles; the
/// evaluation working set must stay tiny so these handles never become an
/// invisible decoded-frame cache.
pub(crate) struct ResolvedFrameEvaluation {
    /// The original frozen source recipe, without pixels or attempt authority.
    /// A consumer rebinds only its dispatch policy when scheduling late inputs.
    pub(crate) processor_sources:
        Option<crate::app::preview_processor_sources::PreviewProcessorSourceWork>,
    pub(crate) working: Option<crate::app::preview_frame_store::PreviewOwnedWorkingFrame>,
    /// Complete CPU closure estimate retained for actual CPU backend admission.
    pub(crate) cpu_materialization_active_bytes: u64,
    pub(crate) key: FrameEvaluationKey,
    pub(crate) output_key: PreviewOutputKey,
    pub(crate) elements: Arc<[ResolvedPreviewElement]>,
    pub(crate) color_context: ProgramColorContext,
    pub(crate) resolved_quality: ResolvedFrameQuality,
    pub(crate) reuse_policy: EvaluationReusePolicy,
    pub(crate) approximation: crate::app::preview_timeline_execution::PreviewEffectApproximation,
    pub(crate) dependencies: Arc<[EvaluationDependency]>,
    /// Persistent post-composite cache identity, only for reusable enabled plans.
    pub(crate) render_cache_identity: Option<TimelineRenderCacheIdentity>,
    pub(crate) sampling: mondrian_core::ImageSampling,
}

impl ResolvedFrameEvaluation {
    pub(crate) fn presentation_quality(&self) -> mondrian_playback::FramePresentationQuality {
        if self.approximation.is_interactive() {
            mondrian_playback::FramePresentationQuality::Degraded
        } else {
            crate::app::preview_viewer_plan::resolved_preview_presentation_quality(&self.elements)
        }
    }
}

/// Spatial quality of the resolved evaluation itself.
///
/// This is distinct from presentation freshness (Current/Stale/Fallback),
/// which is an arbitration result and never part of the evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResolvedFrameQuality {
    Proxy,
    Half,
    Full,
}

/// Whether the resolved plan may be cached across consumers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EvaluationReusePolicy {
    /// The plan is deterministic for its key and may be retained.
    Reusable,
    /// The plan carries transient identity and must be re-resolved.
    Transient,
}

/// One evaluation bound to its scheduling generation and execution intent.
///
/// The evaluation itself may outlive a generation: a successor evaluated
/// under generation 51 becomes the current frame under generation 52
/// without re-resolution, while its produced candidates never gain
/// presentation authority outside their own generation.
pub(crate) struct FrameEvaluationLease {
    pub(crate) generation: u64,
    pub(crate) intent: PreviewExecutionIntent,
    pub(crate) evaluation: Arc<ResolvedFrameEvaluation>,
}

/// Tiny role-aware bounded working set of resolved evaluations.
///
/// Deliberately not a general LRU: every entry pins the decoded frames its
/// elements reference, so the set must stay small (2-4 entries) and evict
/// the least recently used evaluation. Successor-to-current promotion
/// reuses the same entry because the key never contains the role.
///
/// Pending evaluations are retained as typed wait entries so repeated
/// acquires while a dependency is unresolved do not re-resolve; a completed
/// dependency releases only its exact waits while preserving prepared inputs.
pub(crate) struct EvaluationWorkingSet {
    entries: Vec<EvaluationWorkingSetEntry>,
    waiting: Vec<EvaluationWaitEntry>,
    completed: Option<CompletedEvaluationProof>,
}

/// Semantic identity of the last physically completed reusable evaluation.
/// This owns no decoded frames, GPU objects, or producer leases.
#[derive(Clone)]
pub(crate) struct CompletedEvaluationProof {
    pub(crate) key: FrameEvaluationKey,
    pub(crate) output_key: PreviewOutputKey,
    pub(crate) presentation_quality: mondrian_playback::FramePresentationQuality,
    dependencies: Arc<[EvaluationDependency]>,
}

struct EvaluationWorkingSetEntry {
    key: FrameEvaluationKey,
    evaluation: Arc<ResolvedFrameEvaluation>,
    last_used: u64,
    gpu_output_binding: Option<(
        PreviewOutputKey,
        crate::app::preview_execution::PreviewPlaybackIntent,
    )>,
}

struct EvaluationWaitEntry {
    key: FrameEvaluationKey,
    priority: MediaPreviewRequestPriority,
    dependencies: Arc<[EvaluationDependency]>,
    pending_dependencies: Arc<[EvaluationDependency]>,
    memoized: bool,
    preparation: Option<Box<crate::app::preview_timeline_execution::PreviewTimelinePreparation>>,
    last_used: u64,
}

impl EvaluationWorkingSet {
    pub(crate) const fn capacity() -> usize {
        4
    }

    pub(crate) fn new() -> Self {
        Self {
            entries: Vec::new(),
            waiting: Vec::new(),
            completed: None,
        }
    }

    /// Drop every retained evaluation and wait entry.
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.waiting.clear();
        self.completed = None;
    }

    /// Retire producer waits when their scheduling generation is replaced.
    /// Ready semantic evaluations and independent in-flight owners remain valid.
    pub(crate) fn retire_producer_waits(&mut self) {
        self.waiting.clear();
    }

    /// Release pre-DSP inputs when active execution grants are replaced.
    /// Exact producer waits remain valid independently of the retired body.
    pub(crate) fn retire_preparation_owners(&mut self) {
        self.waiting.retain_mut(|entry| {
            entry.preparation = None;
            entry.memoized
        });
    }

    /// A transient evaluation belongs to its producing generation. Exact,
    /// reusable pictures still survive transport and Viewer-only transitions.
    pub(crate) fn retire_generation_work(&mut self) {
        self.retire_producer_waits();
        self.entries
            .retain(|entry| entry.evaluation.reuse_policy == EvaluationReusePolicy::Reusable);
    }

    /// Transport and device retirement discard generation-bound results and
    /// release decoder leases. Exact resource-free evaluations remain reusable.
    pub(crate) fn retire_transport_work(&mut self) {
        self.retire_generation_work();
        self.entries
            .retain(|entry| !entry.evaluation.elements.iter().any(element_retains_media_residency));
    }

    /// Bind a final monitor/scopes output to the exact evaluation and transport intent.
    pub(crate) fn bind_gpu_output(
        &mut self,
        key: FrameEvaluationKey,
        output_key: PreviewOutputKey,
        intent: crate::app::preview_execution::PreviewPlaybackIntent,
    ) {
        if key.sequence_id != output_key.sequence_id
            || key.width != output_key.width
            || key.height != output_key.height
            || key.frame != intent.frame
        {
            return;
        }
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.key == key) {
            entry.gpu_output_binding = Some((output_key, intent));
        }
    }

    /// Drop the exact completed evaluation's reuse owner after physical publication.
    /// Submitted frames and Frame Store entries retain independent physical leases;
    /// native decoder inputs must not pin this optional reuse cache indefinitely.
    pub(crate) fn release_completed_gpu_evaluation(
        &mut self,
        output_key: &PreviewOutputKey,
        intent: crate::app::preview_execution::PreviewPlaybackIntent,
    ) -> bool {
        let Some(index) = self.entries.iter().rposition(|entry| {
            entry
                .gpu_output_binding
                .as_ref()
                .is_some_and(|(key, bound_intent)| key == output_key && *bound_intent == intent)
        }) else {
            return false;
        };
        let entry = self.entries.remove(index);
        self.completed =
            (entry.evaluation.reuse_policy == EvaluationReusePolicy::Reusable).then(|| {
                CompletedEvaluationProof {
                    key: entry.key,
                    output_key: entry.evaluation.output_key.clone(),
                    presentation_quality: entry.evaluation.presentation_quality(),
                    dependencies: Arc::clone(&entry.evaluation.dependencies),
                }
            });
        true
    }

    /// Drop an exact ticketless preparation owner after the Adapter finishes
    /// CPU-only/GPU-object prewarming and abandons the frame before submission.
    ///
    /// Native inputs are eligible here because no renderer command references
    /// their decoder surfaces. The Frame Store remains the bounded residency
    /// authority for later exact presentation.
    #[cfg(test)]
    pub(crate) fn release_abandoned_gpu_preparation(
        &mut self,
        output_key: &PreviewOutputKey,
        intent: crate::app::preview_execution::PreviewPlaybackIntent,
    ) -> bool {
        let Some(index) = self.entries.iter().rposition(|entry| {
            entry
                .gpu_output_binding
                .as_ref()
                .is_some_and(|(key, bound_intent)| key == output_key && *bound_intent == intent)
        }) else {
            return false;
        };
        self.entries.remove(index);
        true
    }

    /// Release evaluations that pin native decoder resources.
    ///
    /// This is the decoder-family retirement half of Preview residency. It
    /// must run before the Frame Store drops its native entries so an
    /// evaluation cannot become an invisible owner outside Store budgets.
    pub(crate) fn clear_decoder_resource_entries(&mut self) {
        self.entries
            .retain(|entry| !entry.evaluation.elements.iter().any(element_pins_decoder_resource));
    }

    /// Read resource-free completion evidence for an identical picture contract.
    pub(crate) fn completed_for(
        &self,
        key: FrameEvaluationKey,
    ) -> Option<CompletedEvaluationProof> {
        self.completed.as_ref().filter(|proof| proof.key == key).cloned()
    }

    /// Return the retained evaluation for an exact key, if resident.
    pub(crate) fn get(
        &mut self,
        key: FrameEvaluationKey,
        clock: u64,
    ) -> Option<Arc<ResolvedFrameEvaluation>> {
        let entry = self.entries.iter_mut().find(|entry| entry.key == key)?;
        entry.last_used = clock;
        Some(Arc::clone(&entry.evaluation))
    }

    /// Retire one picture whose external source facts no longer authorize its
    /// retained value. Drop completion evidence and original producer interest
    /// together so neither can suppress a fresh source wave for the same key.
    pub(crate) fn invalidate_key(&mut self, key: FrameEvaluationKey) {
        self.entries.retain(|entry| entry.key != key);
        self.waiting.retain(|entry| entry.key != key);
        if self.completed.as_ref().is_some_and(|proof| proof.key == key) {
            self.completed = None;
        }
    }

    /// Return the retained wait dependencies for an exact key, if resident.
    ///
    /// Ready evaluations are scheduling-independent, but a wait is authority
    /// for an admitted producer. A speculative producer cannot keep a later
    /// visible Current request from re-resolving the same picture and either
    /// consuming its completed residency or acquiring Current work.
    pub(crate) fn waiting_for(
        &mut self,
        key: FrameEvaluationKey,
        priority: MediaPreviewRequestPriority,
    ) -> Option<Arc<[EvaluationDependency]>> {
        let index = self.waiting.iter().position(|entry| entry.key == key)?;
        if priority == MediaPreviewRequestPriority::Current
            && self.waiting[index].priority == MediaPreviewRequestPriority::Prefetch
        {
            // Re-admit a media producer at Current priority, but keep an
            // ordered Render that already owns the native cursor. The
            // resolver polls it under the new current picture's authority.
            if self.waiting[index]
                .preparation
                .as_ref()
                .is_some_and(|prepared| prepared.executing_ordered_render())
            {
                self.waiting[index].priority = priority;
            } else {
                self.waiting.remove(index);
            }
            return None;
        }
        if !self.waiting[index].memoized
            || self.waiting[index]
                .preparation
                .as_ref()
                .is_some_and(|preparation| preparation.requires_auxiliary_source_revalidation())
        {
            return None;
        }
        Some(Arc::clone(&self.waiting[index].pending_dependencies))
    }

    /// Retain one evaluation for its key, evicting the least recently used
    /// entry when the set is full.
    pub(crate) fn insert(
        &mut self,
        key: FrameEvaluationKey,
        evaluation: Arc<ResolvedFrameEvaluation>,
        clock: u64,
    ) {
        self.waiting.retain(|entry| entry.key != key);
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.key == key) {
            entry.evaluation = evaluation;
            entry.last_used = clock;
            entry.gpu_output_binding = None;
            return;
        }
        if self.entries.len() >= Self::capacity()
            && let Some(least) = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(index, _)| index)
        {
            self.entries.remove(least);
        }
        self.entries.push(EvaluationWorkingSetEntry {
            key,
            evaluation,
            last_used: clock,
            gpu_output_binding: None,
        });
        self.trim_preparation_owners();
    }

    /// Retain one unresolved wait entry for an exact key.
    pub(crate) fn insert_waiting(
        &mut self,
        key: FrameEvaluationKey,
        priority: MediaPreviewRequestPriority,
        dependencies: Arc<[EvaluationDependency]>,
    ) {
        if let Some(entry) = self.waiting.iter_mut().find(|entry| entry.key == key) {
            if priority == MediaPreviewRequestPriority::Current {
                entry.priority = priority;
            }
            entry.dependencies = dependencies;
            entry.pending_dependencies = Arc::clone(&entry.dependencies);
            entry.memoized = true;
            entry.preparation = None;
            return;
        }
        self.waiting.push(EvaluationWaitEntry {
            key,
            priority,
            pending_dependencies: Arc::clone(&dependencies),
            dependencies,
            memoized: true,
            preparation: None,
            last_used: 0,
        });
    }

    pub(crate) fn discard_incompatible_preparation(
        &mut self,
        key: FrameEvaluationKey,
        generation: u64,
        author_snapshot: Option<mondrian_renderer::PreparedVisualAuthorSnapshotIdentity>,
        budget: mondrian_effects::EffectGraphExecutionBudget,
    ) {
        self.waiting.retain(|entry| {
            entry.key != key
                || entry.preparation.as_ref().is_none_or(|prepared| {
                    prepared.compatible_scope(generation, author_snapshot, budget)
                })
        });
    }

    pub(crate) fn take_preparation(
        &mut self,
        key: FrameEvaluationKey,
    ) -> Option<(
        Box<crate::app::preview_timeline_execution::PreviewTimelinePreparation>,
        Arc<[EvaluationDependency]>,
    )> {
        let index = self
            .waiting
            .iter()
            .position(|entry| entry.key == key && entry.preparation.is_some())?;
        let entry = self.waiting.remove(index);
        Some((
            entry.preparation.expect("selected preparation owner"),
            entry.dependencies,
        ))
    }

    pub(crate) fn insert_preparing(
        &mut self,
        key: FrameEvaluationKey,
        priority: MediaPreviewRequestPriority,
        dependencies: Arc<[EvaluationDependency]>,
        pending_dependencies: Arc<[EvaluationDependency]>,
        memoized: bool,
        preparation: Box<crate::app::preview_timeline_execution::PreviewTimelinePreparation>,
        clock: u64,
    ) {
        self.waiting.retain(|entry| entry.key != key);
        self.waiting.push(EvaluationWaitEntry {
            key,
            priority,
            dependencies,
            pending_dependencies,
            memoized,
            preparation: Some(preparation),
            last_used: clock,
        });
        self.trim_preparation_owners();
    }

    /// Ready evaluations and partially prepared inputs share the original four
    /// physical owner slots. Cheap producer-wait metadata remains independent.
    fn trim_preparation_owners(&mut self) {
        while self.entries.len()
            + self.waiting.iter().filter(|entry| entry.preparation.is_some()).count()
            > Self::capacity()
        {
            let prepared = self
                .waiting
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.preparation.is_some())
                .min_by_key(|(_, entry)| {
                    (
                        entry.priority == MediaPreviewRequestPriority::Current,
                        entry.last_used,
                    )
                })
                .map(|(index, entry)| (index, entry.priority, entry.last_used));
            let ready = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(index, entry)| (index, entry.last_used));
            let evict_prepared = prepared.is_some_and(|(_, priority, clock)| {
                priority == MediaPreviewRequestPriority::Prefetch
                    || ready.is_none_or(|(_, last)| clock <= last)
            });
            if evict_prepared {
                let index = prepared.expect("selected input owner").0;
                self.waiting[index].preparation = None;
                if !self.waiting[index].memoized {
                    self.waiting.remove(index);
                }
            } else if let Some((index, _)) = ready {
                self.entries.remove(index);
            } else {
                break;
            }
        }
    }

    /// Drop exact dependents and report whether a waiting candidate became actionable.
    pub(crate) fn invalidate_for_media_key(&mut self, media_key: &MediaPreviewKey) -> bool {
        if self.completed.as_ref().is_some_and(|proof| {
            proof
                .dependencies
                .iter()
                .any(|dependency| dependency.media_key() == Some(media_key))
        }) {
            self.completed = None;
        }
        let mut released = false;
        self.waiting.retain_mut(|entry| {
            let matches = entry
                .pending_dependencies
                .iter()
                .any(|dependency| dependency.media_key() == Some(media_key));
            if !matches {
                return true;
            }
            released = true;
            if entry.preparation.is_some() {
                entry.memoized = false;
                entry.pending_dependencies = entry
                    .pending_dependencies
                    .iter()
                    .filter(|dependency| dependency.media_key() != Some(media_key))
                    .cloned()
                    .collect::<Vec<_>>()
                    .into();
                true
            } else {
                false
            }
        });
        self.entries.retain(|entry| {
            !entry
                .evaluation
                .dependencies
                .iter()
                .any(|dependency| dependency.media_key() == Some(media_key))
        });
        released
    }
}

fn element_retains_media_residency(element: &ResolvedPreviewElement) -> bool {
    match element {
        ResolvedPreviewElement::WithAuxiliary { element, inputs } => {
            element_retains_media_residency(element) || inputs.iter().any(|input| {
                input.sources.iter().any(|source| source.frame.as_ref().is_some_and(|frame| frame.retains_media_residency()))
            })
        }
        ResolvedPreviewElement::Media { frame, .. } => frame.retains_media_residency(),
        ResolvedPreviewElement::CrossDissolve { left, right, .. } => [left, right]
            .into_iter()
            .any(|input| matches!(input.as_ref(), ResolvedPreviewTransitionInput::Media { frame, .. } if frame.retains_media_residency())),
        ResolvedPreviewElement::SolidColor(_)
        | ResolvedPreviewElement::HeterogeneousSolidColor { .. }
        | ResolvedPreviewElement::RegisteredTransition { .. }
        | ResolvedPreviewElement::Adjustment(_) => false,
    }
}

fn element_pins_decoder_resource(element: &ResolvedPreviewElement) -> bool {
    match element {
        ResolvedPreviewElement::WithAuxiliary { element, inputs } => {
            element_pins_decoder_resource(element)
                || inputs.iter().any(|input| {
                    input.sources.iter().any(|source| {
                        source
                            .frame
                            .as_ref()
                            .is_some_and(|frame| frame.decoder_resource_units() != 0)
                    })
                })
        }
        ResolvedPreviewElement::Media { frame, .. } => frame.decoder_resource_units() != 0,
        ResolvedPreviewElement::CrossDissolve { left, right, .. } => {
            transition_input_pins_decoder_resource(left)
                || transition_input_pins_decoder_resource(right)
        }
        ResolvedPreviewElement::SolidColor(_)
        | ResolvedPreviewElement::HeterogeneousSolidColor { .. }
        | ResolvedPreviewElement::RegisteredTransition { .. }
        | ResolvedPreviewElement::Adjustment(_) => false,
    }
}

fn transition_input_pins_decoder_resource(input: &ResolvedPreviewTransitionInput) -> bool {
    match input {
        ResolvedPreviewTransitionInput::Media { frame, .. } => frame.decoder_resource_units() != 0,
        ResolvedPreviewTransitionInput::Transparent
        | ResolvedPreviewTransitionInput::SolidColor(_)
        | ResolvedPreviewTransitionInput::HeterogeneousSolidColor { .. } => false,
    }
}
