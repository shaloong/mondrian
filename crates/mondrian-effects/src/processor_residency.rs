//! Execution-owned Float32 processor instances and bounded residency.

use crate::{
    effect::EffectBinaryParameters, sequential_render::SequentialFrame,
    EffectExecutionAdmissionError, EffectProcessorFrameOutput, EffectSequentialFrameRange,
    EffectSequentialRender, EffectSequentialRenderError, EffectSequentialRenderScope,
};
use mondrian_core::{EffectId, MondrianError, ParameterBytes, ParameterId, Result};
use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

#[path = "processor_named_inputs.rs"]
mod named_inputs;
use named_inputs::{ActiveNamedCall, ProcessorInputBinding, ProcessorInputSelection};
pub use named_inputs::{
    EffectProcessorInputClock, EffectProcessorNamedInputBinding, EffectProcessorSharedInput,
};

#[path = "processor_input_service.rs"]
mod input_service;
#[path = "processor_shared_inputs.rs"]
mod shared_inputs;
pub use input_service::{
    EffectProcessorInputImage, EffectProcessorInputPreparation,
    EffectProcessorInputPreparationContext, EffectProcessorInputPreparationWork,
    EffectProcessorInputRegion, EffectProcessorInputRequest, EffectProcessorInputService,
    EffectProcessorInputSupport, EffectProcessorInputWork, PreparedEffectProcessorInput,
    ResolvedEffectProcessorInput,
};

/// Authoritative reason the owning scheduler stopped a processor invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectProcessorStopReason {
    /// The execution owner revoked the work.
    Canceled,
    /// A new frame replaced this work within the same execution scope.
    FrameReplaced,
    /// The owning scheduler's deadline expired.
    DeadlineExpired,
}

#[derive(Clone)]
struct GpuFrontierAdmission {
    device: crate::EffectGpuFrameDevice,
    bytes: usize,
    storage: Option<Arc<dyn std::any::Any + Send + Sync>>,
}

/// Borrowed cooperative control for processor preparation and processing.
///
/// The scheduler remains the authority for cancellation and deadlines. A stop
/// is sticky for this invocation and must be returned as MondrianError::Cancelled;
/// it is not a plugin fault and must not enter runtime quarantine.
pub struct EffectProcessorControl<'a> {
    checkpoint: Option<&'a mut dyn FnMut() -> Option<EffectProcessorStopReason>>,
    stopped: Option<EffectProcessorStopReason>,
    feedback: Vec<crate::EffectProcessorFeedbackReceipt>,
    planned_feedback_bytes: usize,
    observation: crate::EffectProcessorObservation,
    start_deadline: Option<std::time::Instant>,
    current_occurrence: Option<(EffectFloatProcessorPreparation, u64)>,
    input_service: Option<&'a mut dyn EffectProcessorInputService>,
    input_binding: Option<ProcessorInputBinding>,
    active_named_call: Option<&'a ActiveNamedCall<'a>>,
    /// Immutable host source semantics, interpreted only by the installed
    /// source service. It carries no independent execution authority.
    input_scope: Option<input_service::InputScope<'a>>,
    domain_processor: Option<&'a mut crate::execution::EffectDomainProcessor<'a>>,
    interactive_preview: bool,
    native_viewer_owner: bool,
    gpu_frontier_admission: Option<GpuFrontierAdmission>,
    sequential_scope: EffectSequentialRenderScope,
    retire_completed_sequence_off_thread: bool,
    processor_parallelism: NonZeroUsize,
}

impl<'a> EffectProcessorControl<'a> {
    /// Bind the owning scheduler's cooperative checkpoint.
    pub fn new(checkpoint: &'a mut dyn FnMut() -> Option<EffectProcessorStopReason>) -> Self {
        Self {
            checkpoint: Some(checkpoint),
            stopped: None,
            feedback: Vec::new(),
            planned_feedback_bytes: 0,
            observation: crate::EffectProcessorObservation { sink: None, deadline: None },
            current_occurrence: None,
            input_service: None,
            input_binding: None,
            active_named_call: None,
            input_scope: None,
            domain_processor: None,
            interactive_preview: false,
            native_viewer_owner: false,
            start_deadline: None,
            gpu_frontier_admission: None,
            sequential_scope: EffectSequentialRenderScope::ROOT,
            retire_completed_sequence_off_thread: false,
            processor_parallelism: NonZeroUsize::MIN,
        }
    }

    /// Control for explicitly uncancelled scalar/offline references.
    pub const fn uncancelled() -> Self {
        Self {
            checkpoint: None,
            stopped: None,
            feedback: Vec::new(),
            planned_feedback_bytes: 0,
            observation: crate::EffectProcessorObservation { sink: None, deadline: None },
            current_occurrence: None,
            input_service: None,
            input_binding: None,
            active_named_call: None,
            input_scope: None,
            domain_processor: None,
            interactive_preview: false,
            native_viewer_owner: false,
            start_deadline: None,
            gpu_frontier_admission: None,
            sequential_scope: EffectSequentialRenderScope::ROOT,
            retire_completed_sequence_off_thread: false,
            processor_parallelism: NonZeroUsize::MIN,
        }
    }

    /// Let timed Playback move a finished processor to the owning Session's
    /// retirement worker after its output and final actions have been accepted.
    pub fn enable_completed_sequence_retirement(&mut self) {
        self.retire_completed_sequence_off_thread = true;
    }

    /// Allow interactive approximations in complete-image work for the
    /// current Viewer frame. Borrowed input calls have independent admission.
    pub fn enable_interactive_preview(&mut self) {
        self.interactive_preview = true;
    }

    /// Offer native output storage from the renderer consuming this prefix.
    pub fn bind_gpu_frontier_admission(
        &mut self,
        device: crate::EffectGpuFrameDevice,
        bytes: usize,
    ) {
        self.gpu_frontier_admission = Some(GpuFrontierAdmission { device, bytes, storage: None });
    }

    /// Bind the consuming renderer's actual native allocator for this owner.
    pub fn bind_gpu_frontier_storage(
        &mut self,
        device: crate::EffectGpuFrameDevice,
        bytes: usize,
        storage: Arc<dyn std::any::Any + Send + Sync>,
    ) {
        self.gpu_frontier_admission =
            Some(GpuFrontierAdmission { device, bytes, storage: Some(storage) });
    }

    fn gpu_frontier_storage(
        &self,
        device: crate::EffectGpuFrameDevice,
    ) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
        let admission = self.gpu_frontier_admission.as_ref()?;
        if self.is_processor_input_call() || device != admission.device {
            return None;
        }
        admission.storage.clone()
    }

    /// Temporarily bind the device offer for one item in a prepared graph batch.
    pub fn with_gpu_frontier_admission<T>(
        &mut self,
        device: crate::EffectGpuFrameDevice,
        bytes: usize,
        storage: Option<Arc<dyn std::any::Any + Send + Sync>>,
        execute: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let previous =
            self.gpu_frontier_admission
                .replace(GpuFrontierAdmission { device, bytes, storage });
        let result = execute(self);
        self.gpu_frontier_admission = previous;
        result
    }

    pub(crate) fn gpu_frontier_admission(&self) -> Option<(crate::EffectGpuFrameDevice, usize)> {
        if self.is_processor_input_call() {
            None
        } else {
            self.gpu_frontier_admission
                .as_ref()
                .map(|admission| (admission.device, admission.bytes))
        }
    }

    /// Bind this execution to a processor bank owned by the Viewer action
    /// worker. Every invocation sharing that bank must use the same setting.
    /// This marks the owner, including its borrowed input evaluations.
    pub fn bind_native_viewer_owner(&mut self) {
        self.native_viewer_owner = true;
    }

    /// Whether this processor's execution owner can dispatch idle Viewer actions.
    pub const fn owns_native_viewer_actions(&self) -> bool {
        self.native_viewer_owner
    }

    /// Borrow interactive admission for one current compositor node.
    pub fn with_interactive_preview_in_scope<T>(
        &mut self,
        scope: EffectSequentialRenderScope,
        run: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let previous = std::mem::replace(&mut self.interactive_preview, true);
        let previous_scope = std::mem::replace(&mut self.sequential_scope, scope);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(self)));
        self.interactive_preview = previous;
        self.sequential_scope = previous_scope;
        match result {
            Ok(value) => value,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }

    /// Whether this is the original interactive frame, outside any native
    /// processor's borrowed dependency evaluation.
    pub const fn allows_interactive_preview(&self) -> bool {
        self.interactive_preview && self.current_occurrence.is_none()
    }

    /// Lend the owning CPU executor's concurrency to its top-level processors.
    /// Borrowed input work continues within the blocked caller's lane.
    pub fn with_processor_parallelism<T>(
        &mut self,
        parallelism: NonZeroUsize,
        run: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let previous = std::mem::replace(&mut self.processor_parallelism, parallelism);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(self)));
        self.processor_parallelism = previous;
        match result {
            Ok(value) => value,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }

    /// Maximum concurrency reserved for an instance throughout this execution.
    pub const fn processor_parallelism(&self) -> NonZeroUsize {
        self.processor_parallelism
    }

    /// Bind the current visual node's stateful placement path before execution.
    pub fn bind_sequential_scope(&mut self, scope: EffectSequentialRenderScope) {
        self.sequential_scope = scope;
    }

    /// Placement path used by ordered admission and stateful residency.
    pub fn sequential_scope(&self) -> &EffectSequentialRenderScope {
        &self.sequential_scope
    }

    /// Bind the current task's observer and exact absolute deadline. The bank
    /// still owns every native instance and final retention decision.
    pub fn bind_observation(&mut self, observation: crate::EffectProcessorObservation) {
        self.observation = observation;
        self.start_deadline = None;
    }

    /// End of the normal work window. During presentation grace a retained
    /// processor can still start if its recent work fits. In-flight calls
    /// and their upstream requests keep the original completion deadline.
    pub fn bind_start_deadline(&mut self, deadline: std::time::Instant) {
        self.start_deadline = Some(deadline);
    }

    /// Exact owner deadline; the native cancel grace may never extend it.
    pub const fn deadline(&self) -> Option<std::time::Instant> {
        self.observation.deadline
    }

    /// Nominal raster reference of the actual current bank invocation. This is
    /// independent of its complete input/output allocation and the project canvas.
    /// It supplies geometry only, never a pixel lease or another source identity.
    pub fn invocation_reference_extent(&self) -> Option<crate::EffectFrameExtent> {
        self.current_occurrence
            .map(|(request, _)| crate::EffectFrameExtent::new(request.width, request.height))
    }

    pub(crate) fn is_processor_input_call(&self) -> bool {
        self.current_occurrence.is_some()
    }

    /// Publish actual progress through this current bank-bound occurrence.
    /// This callback stays on the owning execution thread, not a foreign native
    /// callback thread. It reports no pixels or retention disposition.
    pub fn observe_progress(&mut self, progress: crate::EffectProcessorLiveProgress) -> Result<()> {
        self.check()?;
        let (preparation, provider_revision) =
            self.current_occurrence.ok_or_else(|| MondrianError::WorkflowStepFailed {
                step_id: "effect_processor_progress".to_owned(),
                reason: "live progress has no executing occurrence".to_owned(),
            })?;
        if progress.owner.0.is_nil()
            || progress.native_owner == 0
            || progress.invocation == 0
            || progress.revision == 0
        {
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "effect_processor_progress".to_owned(),
                reason: "live progress has an invalid actual work identity".to_owned(),
            });
        }
        if let Some(sink) = &self.observation.sink {
            sink.observe(&crate::EffectProcessorProgressReceipt {
                preparation,
                provider_revision,
                progress,
            });
        }
        self.check()
    }

    /// Admit current actual-GUI facts from this same executing bank binding.
    /// A progress observer, author address or unbound callback cannot open a GUI.
    pub fn native_gui_admission(&self) -> crate::EffectProcessorGuiAdmission {
        let Some((preparation, revision)) = self.current_occurrence else {
            return crate::EffectProcessorGuiAdmission::CLOSED;
        };
        let Some(service) = self.observation.sink.as_ref().and_then(|sink| sink.question_service())
        else {
            return crate::EffectProcessorGuiAdmission::CLOSED;
        };
        crate::EffectProcessorGuiAdmission::new(service.gui_state(preparation, revision))
    }

    /// Factual GUI lifetime admitted through this same bank-bound occurrence.
    pub fn native_gui_presence(
        &self,
        owner: mondrian_core::EffectProcessorOwnerId,
    ) -> Option<std::sync::Weak<dyn crate::EffectProcessorGuiPresence>> {
        let (preparation, revision) = self.current_occurrence?;
        self.observation.sink.as_ref()?.question_service()?.gui_presence(
            preparation,
            revision,
            owner,
        )
    }

    /// Poll one actual bounded native Question after binding the current bank
    /// occurrence/provider. The native callback itself cannot invoke this borrow.
    pub fn observe_question(
        &mut self,
        question: &crate::EffectProcessorLiveQuestion,
    ) -> Result<crate::EffectProcessorQuestionState> {
        self.check()?;
        let (preparation, provider_revision) =
            self.current_occurrence.ok_or_else(|| MondrianError::WorkflowStepFailed {
                step_id: "effect_processor_question".to_owned(),
                reason: "Question has no executing occurrence".to_owned(),
            })?;
        if question.owner.0.is_nil()
            || question.text.kind() != crate::EffectProcessorNoticeKind::Information
        {
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "effect_processor_question".to_owned(),
                reason: "Question has invalid actual work identity or bounded text kind".to_owned(),
            });
        }
        let Some(service) = self.observation.sink.as_ref().and_then(|sink| sink.question_service())
        else {
            return Ok(crate::EffectProcessorQuestionState::Unavailable);
        };
        let receipt =
            crate::EffectProcessorQuestionView { preparation, provider_revision, question };
        let state = service.question(receipt);
        self.check()?;
        Ok(state)
    }

    /// Complete only the original current service without changing bank-owned
    /// instance retention. Cleanup also runs on stop/fault and may not mutate
    /// author state, extend a scheduler deadline or publish a raster.
    pub fn finish_question(&self, question: &crate::EffectProcessorLiveQuestion) {
        if let Some((preparation, provider_revision)) = self.current_occurrence
            && let Some(service) =
                self.observation.sink.as_ref().and_then(|sink| sink.question_service())
        {
            service.finish_question(crate::EffectProcessorQuestionView {
                preparation,
                provider_revision,
                question,
            });
        }
    }

    /// Poll the owner and preserve its exact sticky stop reason.
    pub fn checkpoint(&mut self) -> std::result::Result<(), EffectProcessorStopReason> {
        if self.stopped.is_none() {
            self.stopped = self.checkpoint.as_mut().and_then(|checkpoint| checkpoint());
            if self.stopped.is_none()
                && self
                    .observation
                    .deadline
                    .is_some_and(|deadline| std::time::Instant::now() >= deadline)
            {
                self.stopped = Some(EffectProcessorStopReason::DeadlineExpired);
            }
        }
        match self.stopped {
            Some(reason) => Err(reason),
            None => Ok(()),
        }
    }

    /// Poll before allocation, during bounded native waits and before publication.
    pub fn check(&mut self) -> Result<()> {
        self.checkpoint().map_err(|_| MondrianError::Cancelled)
    }

    /// Take bounded facts from this actual invocation; no raster or author state.
    pub fn take_feedback(
        &mut self,
    ) -> std::result::Result<crate::EffectProcessorFeedbackBatch, crate::EffectProcessorFeedbackError>
    {
        self.take_feedback_since(0)
    }

    /// Move only this execution scope's facts; preserve the caller's receipts.
    pub(crate) fn take_feedback_since(
        &mut self,
        start: usize,
    ) -> std::result::Result<crate::EffectProcessorFeedbackBatch, crate::EffectProcessorFeedbackError>
    {
        if start > self.feedback.len() {
            return Err(crate::EffectProcessorFeedbackError::Capacity);
        }
        let mut batch = crate::EffectProcessorFeedbackBatch::new();
        // Drain preserves the pre-admitted capacity even if an in-process
        // provider observes metadata during its callback. No later push grows it.
        for receipt in self.feedback.drain(start..) {
            batch.push(receipt)?;
        }
        Ok(batch)
    }

    /// Exact logical feedback currently owned by this invocation.
    pub fn feedback_retained_bytes(&self) -> usize {
        self.feedback_slot_bytes()
            + self
                .feedback
                .iter()
                .map(|receipt| {
                    receipt.retained_bytes()
                        - std::mem::size_of::<crate::EffectProcessorFeedbackReceipt>()
                })
                .sum::<usize>()
    }

    pub(crate) fn feedback_slot_bytes(&self) -> usize {
        self.feedback.capacity() * std::mem::size_of::<crate::EffectProcessorFeedbackReceipt>()
    }

    pub(crate) fn observation_storage_bytes(&self) -> usize {
        self.observation.maximum_storage_bytes()
    }

    /// Mark the current end of this control's feedback. The mark is valid
    /// until feedback preceding it is removed.
    pub fn feedback_count(&self) -> usize {
        self.feedback.len()
    }

    /// Read the receipts produced after a mark without taking their ownership.
    pub fn feedback_since(&self, start: usize) -> &[crate::EffectProcessorFeedbackReceipt] {
        self.feedback.get(start..).unwrap_or_default()
    }

    /// Retire the feedback of an unpresented frame, preserving earlier receipts.
    pub fn discard_feedback_since(
        &mut self,
        start: usize,
    ) -> std::result::Result<(), crate::EffectProcessorFeedbackError> {
        if start > self.feedback.len() {
            return Err(crate::EffectProcessorFeedbackError::Capacity);
        }
        self.feedback.truncate(start);
        Ok(())
    }

    /// Admit all compiled occurrences in one operation before its first DSP.
    /// This stores only the bounded metadata requirement, never another plan.
    pub fn admit_feedback_route(
        &mut self,
        requirements: crate::EffectProcessorFeedbackRequirements,
    ) -> std::result::Result<(), crate::EffectProcessorFeedbackError> {
        if requirements.occurrences().saturating_add(self.feedback.len())
            > crate::EFFECT_PROCESSOR_FEEDBACK_SLOTS
        {
            return Err(crate::EffectProcessorFeedbackError::Capacity);
        }
        self.planned_feedback_bytes = self.feedback_route_bytes(
            requirements.maximum_owned_bytes(),
            requirements.occurrences() != 0,
        );
        Ok(())
    }

    pub(crate) fn feedback_route_bytes(
        &self,
        additional_owned_bytes: usize,
        has_feedback: bool,
    ) -> usize {
        let slot_bytes = if has_feedback {
            crate::EFFECT_PROCESSOR_FEEDBACK_SLOTS
                * std::mem::size_of::<crate::EffectProcessorFeedbackReceipt>()
        } else {
            0
        };
        let current_slots =
            self.feedback.capacity() * std::mem::size_of::<crate::EffectProcessorFeedbackReceipt>();
        self.feedback_retained_bytes()
            .saturating_sub(current_slots)
            .saturating_add(slot_bytes.max(current_slots))
            .saturating_add(additional_owned_bytes)
            .saturating_add(self.observation.maximum_storage_bytes())
            .max(self.planned_feedback_bytes)
    }

    fn reserve_feedback(&mut self) -> std::result::Result<(), EffectProcessorHostResourceRefusal> {
        let slots = crate::EFFECT_PROCESSOR_FEEDBACK_SLOTS;
        let admitted_bytes = slots * std::mem::size_of::<crate::EffectProcessorFeedbackReceipt>();
        if self.feedback.capacity() < slots {
            self.feedback.try_reserve_exact(slots - self.feedback.len()).map_err(|_| {
                EffectProcessorHostResourceRefusal::FeedbackAllocation {
                    required_bytes: admitted_bytes,
                }
            })?;
        }
        let required_bytes = self
            .feedback
            .capacity()
            .checked_mul(std::mem::size_of::<crate::EffectProcessorFeedbackReceipt>())
            .ok_or(EffectProcessorHostResourceRefusal::FeedbackCapacity {
                required_bytes: usize::MAX,
                admitted_bytes,
            })?;
        if required_bytes > admitted_bytes {
            return Err(EffectProcessorHostResourceRefusal::FeedbackCapacity {
                required_bytes,
                admitted_bytes,
            });
        }
        Ok(())
    }

    /// Exact scheduler reason observed by this invocation, when stopped.
    pub const fn stop_reason(&self) -> Option<EffectProcessorStopReason> {
        self.stopped
    }
}

/// Author identity family accepted by a processor recipe.
/// This is separate from a live native owner and from image arity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EffectProcessorOccurrenceKind {
    /// An existing Clip, adjustment or timeline-grade Effect.
    Effect,
    /// A Sequence-owned visual Transition.
    VideoTransition,
}

/// Typed author identity of one occurrence in the existing processor bank.
/// This runtime key neither changes author state nor serializes a new ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EffectProcessorOccurrenceId {
    /// Existing Effect author identity.
    Effect(EffectId),
    /// Existing Sequence-owned Transition author identity.
    VideoTransition(mondrian_core::VideoTransitionId),
}

impl EffectProcessorOccurrenceId {
    /// Identity family, independent of the UUID payload and image role.
    pub const fn kind(self) -> EffectProcessorOccurrenceKind {
        match self {
            Self::Effect(_) => EffectProcessorOccurrenceKind::Effect,
            Self::VideoTransition(_) => EffectProcessorOccurrenceKind::VideoTransition,
        }
    }
}

impl From<EffectId> for EffectProcessorOccurrenceId {
    fn from(id: EffectId) -> Self {
        Self::Effect(id)
    }
}

impl From<mondrian_core::VideoTransitionId> for EffectProcessorOccurrenceId {
    fn from(id: mondrian_core::VideoTransitionId) -> Self {
        Self::VideoTransition(id)
    }
}

impl std::fmt::Display for EffectProcessorOccurrenceId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Effect(id) => write!(formatter, "effect:{id}"),
            Self::VideoTransition(id) => write!(formatter, "video-transition:{id}"),
        }
    }
}

/// Conservative sizing across every association admitted by the provider.
///
/// Cold admission precedes negotiation: SingleImage covers every input
/// association; NoImage/NamedImages cover every explicit output association.
/// Named source geometries are independently admitted by their actual fetches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectFloatProcessorSizing {
    /// Exact typed author occurrence.
    pub occurrence_id: EffectProcessorOccurrenceId,
    /// Raster width.
    pub width: u32,
    /// Raster height.
    pub height: u32,
    /// Input associations for SingleImage; explicit output associations otherwise.
    pub alpha_formats: crate::ColorFrameAlphaFormats,
    /// CPU concurrency lent by the execution owner, including one caller lane.
    pub parallelism: NonZeroUsize,
}

/// Whether a provider consumes an image or produces one from explicit output staging.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EffectFloatProcessorInputRole {
    /// One complete incoming image.
    SingleImage,
    /// No incoming image; format describes the output staging allocation.
    NoImage,
    /// Images are obtained through this occurrence's sealed named-input layout.
    /// The supplied frame is output staging, never a fictitious single input.
    NamedImages(std::num::NonZeroU16),
}

/// Immutable provider restriction on both canonical render-scale axes.
///
/// This does not constrain sample aspect ratio, crop, origin, or canvas coverage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EffectImageScaleRequirement {
    /// Any validated pair of render-scale axes.
    Any,
    /// Both render-scale axes must equal one.
    Unit,
}

/// Identity and exact format for one reusable processor occurrence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectFloatProcessorPreparation {
    /// Owner project coordinates, independent of input/output raster dimensions.
    /// Standalone providers may not need an owner project window.
    pub project_geometry: Option<crate::EffectProjectGeometry>,
    /// Immutable image role, checked against the factory before storage or prepare.
    pub input_role: EffectFloatProcessorInputRole,
    /// Exact input format for SingleImage, or explicit output staging otherwise.
    pub format: crate::EffectValueFormat,
    /// Exact typed author identity retained by the compiler.
    pub occurrence_id: EffectProcessorOccurrenceId,
    /// Input/output width in pixels.
    pub width: u32,
    /// Input/output height in pixels.
    pub height: u32,
}

/// Which host resource request was denied. This detail alone says nothing about
/// native state advance: the invocation error specifies whether refusal happened
/// before native work or after valid preflight. Neither disposition is a DSP fault.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EffectProcessorHostResourceRefusal {
    /// A different owner holds the plugin's exclusive native instance grant.
    #[error("exclusive native instance is in use")]
    ExclusiveInstanceInUse {
        /// Original owner of the blocking class admission.
        class_origin: mondrian_core::EffectProcessorOwnerId,
    },
    /// Immutable upstream delivery storage was refused before native actions.
    #[error("host could not admit {required_bytes} bytes for input delivery")]
    InputDelivery {
        /// Complete simultaneous controlled payload and descriptor storage.
        required_bytes: usize,
    },
    /// The actual caller could not pre-admit bounded receipt slots before DSP.
    #[error("host could not allocate {required_bytes} bytes for processor feedback")]
    FeedbackAllocation {
        /// Checked complete slot storage, before invoking a provider.
        required_bytes: usize,
    },
    /// Actual allocator capacity exceeded the explicit metadata storage policy.
    #[error("feedback capacity {required_bytes} bytes exceeds admitted {admitted_bytes} bytes")]
    FeedbackCapacity {
        /// Actual vector capacity bytes, excluding allocator usable-size.
        required_bytes: usize,
        /// Explicit complete slot-storage policy.
        admitted_bytes: usize,
    },
    /// The parent could not acquire its one complete output raster.
    #[error("host could not allocate {required_bytes} bytes for the output frame")]
    OutputAllocation {
        /// Checked byte size of the refused owned raster.
        required_bytes: usize,
    },
    /// The allocator returned a larger logical capacity than the output grant.
    #[error(
        "output storage capacity {required_bytes} bytes exceeds admitted {admitted_bytes} bytes"
    )]
    OutputCapacity {
        /// Actual Vec capacity, measured in RGBA storage bytes.
        required_bytes: usize,
        /// Output storage charged by this immutable processor request.
        admitted_bytes: usize,
    },
}

/// The resource bank's actual ownership after a recoverable invocation refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectProcessorRetention {
    /// The bank still owns the same valid instance within its optional grant.
    Retained,
    /// The instance was actually dropped; a later call must prepare again.
    Evicted,
}

/// Typed processor result, with one residency authority for host refusals.
#[derive(Debug, thiserror::Error)]
pub enum EffectProcessorInvocationError {
    /// An interactive instance declined to approximate this frame. Retire the
    /// instance and preserve the provider's availability for ordinary execution.
    #[error("processor could not approximate this interactive frame")]
    InteractiveFrameUnavailable,
    /// Input admission failed before any stateful/native action or staged pixel
    /// change. The instance remains valid; only the original bank may retain it
    /// under its working/optional limits. Stops still take precedence.
    #[error("effect input rejected before processing: {0}")]
    PreflightInputFailed(Box<crate::EffectExecutionError>),
    /// Resolving an upstream value failed during this invocation. The caller
    /// owns that failure's attribution; interrupted native state is retired,
    /// staged pixels are discarded, and this waiting provider is not blamed.
    #[error("upstream effect input failed: {0}")]
    InputFailed(Box<crate::EffectExecutionError>),
    /// A valid instance requires authored repair; this is not a native fault.
    #[error("processor is blocked by a persistent user error")]
    UserBlocked(Box<crate::EffectProcessorFeedback>),
    /// An execution/preparation invariant failed or the owner stopped.
    #[error(transparent)]
    Failed(#[from] MondrianError),
    /// No native/DSP action or staged pixel change occurred.
    #[error(transparent)]
    HostResourceRefused(EffectProcessorHostResourceRefusal),
    /// Native setup could not acquire the exclusive class. The bank discards
    /// this attempt before it can publish pixels or a reusable owner.
    #[error("exclusive native instance is in use")]
    ExclusiveInstanceInUse {
        /// Original owner of the blocking class admission.
        class_origin: mondrian_core::EffectProcessorOwnerId,
    },
    /// Native parameters/metadata may have advanced, but DSP has not run.
    /// Preserve actual feedback and let the original bank alone decide residency.
    #[error("preflight host storage refused: {refusal}")]
    PreflightResourceRefused {
        /// Actual allocation/IO refusal, distinct from a resource-bank denial.
        refusal: EffectProcessorHostResourceRefusal,
        /// Actual preflight feedback, when this provider supplies feedback.
        feedback: Option<Box<crate::EffectProcessorFeedback>>,
    },
    /// Preflight may have changed native parameters/metadata, but DSP and pixel
    /// mutation have not run. The bank decides retention of the valid instance.
    #[error("preflight transient allocation refused: {refusal}")]
    PreflightBudgetRefused {
        /// The exact refusal returned by this invocation's resource bank.
        refusal: EffectProcessorTransientMemoryRefusal,
        /// Actual preflight feedback, when the provider has a feedback service.
        feedback: Option<Box<crate::EffectProcessorFeedback>>,
    },
    /// A host allocation was refused after DSP began. Retire the interrupted
    /// instance and discard staged pixels while preserving the budget error.
    #[error("render transient allocation refused: {0}")]
    RenderBudgetRefused(EffectProcessorTransientMemoryRefusal),
}

/// Exact additional memory refused by the existing invocation ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("requires {required_bytes} transient bytes; available grant is {available_bytes}")]
pub struct EffectProcessorTransientMemoryRefusal {
    /// Complete simultaneously live additional backing, not an increment.
    pub required_bytes: usize,
    /// Remaining budget after static active storage, excluding evictable owners.
    pub available_bytes: usize,
}

/// Invocation-local borrowed access to the existing resource bank. This has no
/// independent budget, cache or retention policy. Providers must obtain a grant
/// before allocating extra backing, including inside a supervised native child,
/// and release temporary backing before returning. A complete-image action may
/// transfer explicitly admitted output backing to its caller, which must include
/// it in subsequent held-byte accounting, as with other owned graph outputs.
/// The bank charges the complete simultaneous peak; there is no second ledger.
pub struct EffectProcessorResources<'a> {
    bank: &'a mut FloatProcessorResidency,
    binary_parameters: Option<&'a EffectBinaryParameters>,
    gpu_frontier_storage: Option<Arc<dyn std::any::Any + Send + Sync>>,
    retention_limits: (usize, usize),
    active_bytes: usize,
    available_bytes: usize,
    peak_bytes: usize,
    refused: Option<EffectProcessorTransientMemoryRefusal>,
    returned_image_bytes: Option<usize>,
    active_reusable_backing: usize,
    reusable_backing_grant: usize,
    reclaim_active_backing: Option<Box<dyn FnMut() -> usize>>,
    parallelism: NonZeroUsize,
    // Already charged by the enclosing execution when this borrow began.
    shared_input_base_bytes: usize,
}

impl EffectProcessorResources<'_> {
    /// Allocation authority delegated to this invocation by the renderer.
    pub fn gpu_frontier_storage<T: std::any::Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.gpu_frontier_storage.as_ref()?.clone().downcast().ok()
    }
}

pub(crate) struct FloatProcessorParameters<'a> {
    pub(crate) json: &'a serde_json::Value,
    pub(crate) binary: Option<&'a EffectBinaryParameters>,
}

impl<'a> From<&'a serde_json::Value> for FloatProcessorParameters<'a> {
    fn from(json: &'a serde_json::Value) -> Self {
        Self { json, binary: None }
    }
}

/// Exclusive borrowed execution grant. The Session (or active invocation)
/// still owns the bank, limits and lifetime; this owns no state or cache.
pub(crate) struct FloatProcessorExecution<'a> {
    pub(crate) bank: &'a mut FloatProcessorResidency,
    pub(crate) working_bytes: usize,
    pub(crate) retention_limits: (usize, usize),
    /// Feedback already charged by an enclosing active invocation.
    pub(crate) feedback_base_bytes: usize,
}

impl FloatProcessorExecution<'_> {
    pub(crate) fn feedback_bytes(&self, control: &EffectProcessorControl<'_>) -> usize {
        control.feedback_retained_bytes().saturating_sub(self.feedback_base_bytes)
    }

    pub(crate) fn admit_working(
        &mut self,
        occupied: usize,
    ) -> std::result::Result<usize, crate::EffectFloatExecutionError> {
        self.bank.admit_working(self.working_bytes, occupied).map_err(|refusal| {
            crate::EffectFloatExecutionError::WorkingSetBudgetExceeded {
                required_bytes: refusal.required_bytes,
                budget_bytes: refusal.available_bytes,
            }
        })
    }
}

impl EffectProcessorResources<'_> {
    /// Borrow one immutable binary parameter value at this invocation's author time.
    /// A nested input evaluation receives its own invocation's values.
    pub fn binary_parameter(&self, id: &ParameterId) -> Option<&ParameterBytes> {
        self.binary_parameters?.get(id).map(|parameter| &parameter.value)
    }

    /// Prepared curve shared by invocations of the same author snapshot.
    pub fn binary_parameter_curve(
        &self,
        id: &ParameterId,
    ) -> Option<&std::sync::Arc<crate::effect::EffectBinaryCurve>> {
        self.binary_parameters?.get(id)?.curve.as_ref()
    }

    /// Maximum concurrency for the admitted action. When the action supplies
    /// a borrowed input, it uses only the lane blocked on that input.
    pub const fn parallelism(&self) -> NonZeroUsize {
        self.parallelism
    }

    /// Ceiling for optional reuse in this Session. New scratch can fall back
    /// to its ordinary invocation-local allocation when reuse is disabled.
    pub fn reusable_backing_limit(&self) -> usize {
        let (instances, bytes) = self.retention_limits;
        if instances == 0 {
            0
        } else {
            bytes
        }
    }

    /// Offer one immutable resource shared by instances in this bank. Call at
    /// action entry, before any transient allocations. A miss must never evict
    /// residents, wait for retirement or record a refusal. The bank, not the
    /// waiting processor, keeps the charge so nested input work can reclaim it.
    /// The payload must stay within the declared heap size for its lifetime.
    pub fn offer_shared_backing<T: std::any::Any + Send + Sync>(
        &mut self,
        heap_bytes: usize,
        create: impl FnOnce() -> T,
    ) {
        if self.bank.shared_backing.is_some() || self.refused.is_some() {
            return;
        }
        let Some(charge) = heap_bytes.checked_add(std::mem::size_of::<(usize, usize, T)>()) else {
            return;
        };
        let active = self.active_bytes + self.shared_input_growth();
        let spare = self
            .available_bytes
            .saturating_sub(active)
            .saturating_sub(self.bank.resident_bytes());
        let retain = self
            .reusable_backing_limit()
            .saturating_sub(self.bank.counts().1)
            .saturating_sub(self.active_bytes);
        if charge <= spare.min(retain) {
            self.bank.shared_backing = Some((charge, Arc::new(create())));
            self.peak_bytes = self.peak_bytes.max(active + self.bank.resident_bytes());
        }
    }

    /// Borrow only for the synchronous operation that needs the resource.
    /// Drop the loan before requesting memory or invoking upstream processors.
    pub fn shared_backing<T: std::any::Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.bank.shared_backing.as_ref()?.1.clone().downcast().ok()
    }

    #[allow(clippy::too_many_arguments)]
    fn read_completed_ordered_output(
        &mut self,
        graph: &crate::CompiledEffectGraph,
        extent: crate::EffectFrameExtent,
        sampling: mondrian_core::ImageSampling,
        seed: i64,
        held_bytes: usize,
        coverage: Option<crate::EffectProcessorInputRegion>,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<Option<FloatProcessorImageResult>, crate::EffectFloatExecutionError>
    {
        use crate::{EffectExecutionAdmissionError, EffectFloatExecutionError as Error};
        if !control.is_processor_input_call() {
            return Ok(None);
        }
        let classify = |error| Error::ExecutionContract(EffectExecutionAdmissionError::from(error));
        let Some(frame) = graph.ordered_image_output_frame().map_err(classify)? else {
            return Ok(None);
        };
        let plan = self.bank.sequential.as_ref().ok_or(Error::ExecutionContract(
            EffectExecutionAdmissionError::ContinuitySessionRequired,
        ))?;
        let index = plan
            .image_index_matching(frame, control.sequential_scope(), |key| {
                key.preparation.width == extent.width()
                    && key.preparation.height == extent.height()
                    && key.sampling == sampling
                    && key.seed == seed
            })
            .map_err(classify)?;
        let active = self.active_bytes + self.shared_input_growth();
        let available = self.available_bytes - active;
        let remaining =
            available.checked_sub(held_bytes).ok_or(Error::WorkingSetBudgetExceeded {
                required_bytes: held_bytes,
                budget_bytes: available,
            })?;
        let (value, peak) = FloatProcessorExecution {
            bank: self.bank,
            working_bytes: remaining,
            retention_limits: self.retention_limits,
            feedback_base_bytes: control.feedback_retained_bytes(),
        }
        .read_ordered_image(index, coverage, remaining, control)
        .map_err(Error::CustomProcessor)?;
        self.peak_bytes = self.peak_bytes.max(active + held_bytes + peak);
        if let Err(reason) = control.checkpoint() {
            return Err(Error::Stopped { reason });
        }
        Ok(Some(value))
    }

    /// Query a complete scalar prefix on this waiting invocation's original
    /// bank. `held_bytes` includes all additional caller/source backing, even
    /// though the query input itself carries metadata only. No second Session,
    /// source clock or cache authority is created.
    #[allow(clippy::too_many_arguments)]
    pub fn query_compiled_input_image_layout_f32(
        &mut self,
        input: Option<crate::EffectFloatImageLayout>,
        extent: crate::EffectFrameExtent,
        format: crate::EffectValueFormat,
        sampling: mondrian_core::ImageSampling,
        compiled: &crate::CompiledEffectGraph,
        frame_seed: i64,
        held_bytes: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<crate::EffectFloatImageLayout, crate::EffectFloatExecutionError> {
        self.query_compiled_input_image_layout_f32_with_auxiliary(
            input,
            extent,
            format,
            sampling,
            compiled,
            frame_seed,
            held_bytes,
            &[],
            control,
        )
    }

    /// Query this borrowed prefix with the actual host layout for each external slot.
    /// Admission validates declared formats and grids without reading samples,
    /// computing pixel fingerprints or provisioning a second processor bank.
    #[allow(clippy::too_many_arguments)]
    pub fn query_compiled_input_image_layout_f32_with_auxiliary(
        &mut self,
        input: Option<crate::EffectFloatImageLayout>,
        extent: crate::EffectFrameExtent,
        format: crate::EffectValueFormat,
        sampling: mondrian_core::ImageSampling,
        compiled: &crate::CompiledEffectGraph,
        frame_seed: i64,
        held_bytes: usize,
        auxiliary: &[crate::AuxiliaryFloatLayout],
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<crate::EffectFloatImageLayout, crate::EffectFloatExecutionError> {
        control.check().map_err(|_| crate::EffectFloatExecutionError::Stopped {
            reason: control.stop_reason().unwrap_or(EffectProcessorStopReason::Canceled),
        })?;
        if input.is_none()
            && let Some(value) = self.read_completed_ordered_output(
                compiled, extent, sampling, frame_seed, held_bytes, None, control,
            )?
        {
            return Ok(value.into_layout());
        }
        self.acquire_transient(held_bytes).map_err(|refusal| {
            crate::EffectFloatExecutionError::WorkingSetBudgetExceeded {
                required_bytes: refusal.required_bytes,
                budget_bytes: refusal.available_bytes,
            }
        })?;
        let held = self.active_bytes + held_bytes + self.shared_input_growth();
        let mut peak = 0;
        let result = crate::execution::query_borrowed_scalar_image_layout_on_bank(
            &mut FloatProcessorExecution {
                bank: self.bank,
                working_bytes: self.available_bytes - held,
                retention_limits: self.retention_limits,
                feedback_base_bytes: control.feedback_retained_bytes(),
            },
            input,
            extent,
            format,
            sampling,
            compiled,
            frame_seed,
            auxiliary,
            &mut peak,
            control,
        );
        self.peak_bytes = self.peak_bytes.max(held.saturating_add(peak));
        if let Some(reason) = if result.is_ok() {
            control.checkpoint().err()
        } else {
            control.stop_reason()
        } {
            return Err(crate::EffectFloatExecutionError::Stopped { reason });
        }
        result
    }

    /// Execute a complete-image prefix on this waiting invocation's original
    /// bank and compiled schedule. `held_bytes` is all additional still-live
    /// caller backing, including input not already charged by the parent.
    /// No Session, generation, clock or output-cache authority is introduced.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_compiled_input_image_f32(
        &mut self,
        input: Option<crate::EffectFloatImageView<'_>>,
        extent: crate::EffectFrameExtent,
        format: crate::EffectValueFormat,
        sampling: mondrian_core::ImageSampling,
        compiled: &crate::CompiledEffectGraph,
        frame_seed: i64,
        held_bytes: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<crate::EffectFloatImage, crate::EffectFloatExecutionError> {
        self.execute_compiled_input_image_coverage_f32(
            input,
            extent,
            format,
            sampling,
            compiled,
            frame_seed,
            crate::EffectProcessorInputRegion::FullFrame,
            held_bytes,
            control,
        )
        .map(crate::EffectFloatImageOutput::into_complete)
    }

    /// Execute a prefix with a terminal output demand on its original grid.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_compiled_input_image_coverage_f32(
        &mut self,
        input: Option<crate::EffectFloatImageView<'_>>,
        extent: crate::EffectFrameExtent,
        format: crate::EffectValueFormat,
        sampling: mondrian_core::ImageSampling,
        compiled: &crate::CompiledEffectGraph,
        frame_seed: i64,
        coverage: crate::EffectProcessorInputRegion,
        held_bytes: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<crate::EffectFloatImageOutput, crate::EffectFloatExecutionError> {
        control.check().map_err(|_| crate::EffectFloatExecutionError::Stopped {
            reason: control.stop_reason().unwrap_or(EffectProcessorStopReason::Canceled),
        })?;
        if input.is_none()
            && let Some(value) = self.read_completed_ordered_output(
                compiled,
                extent,
                sampling,
                frame_seed,
                held_bytes,
                Some(coverage),
                control,
            )?
        {
            return Ok(value.into_output());
        }
        self.acquire_transient(held_bytes).map_err(|refusal| {
            crate::EffectFloatExecutionError::WorkingSetBudgetExceeded {
                required_bytes: refusal.required_bytes,
                budget_bytes: refusal.available_bytes,
            }
        })?;
        let held = self.active_bytes + held_bytes + self.shared_input_growth();
        let mut peak = 0;
        let result = crate::execution::execute_borrowed_scalar_image_on_bank(
            &mut FloatProcessorExecution {
                bank: self.bank,
                working_bytes: self.available_bytes - held,
                retention_limits: self.retention_limits,
                feedback_base_bytes: control.feedback_retained_bytes(),
            },
            input,
            extent,
            format,
            sampling,
            compiled,
            frame_seed,
            coverage,
            &[],
            &mut peak,
            control,
        );
        self.peak_bytes = self.peak_bytes.max(held.saturating_add(peak));
        if let Some(reason) = if result.is_ok() {
            control.checkpoint().err()
        } else {
            control.stop_reason()
        } {
            return Err(crate::EffectFloatExecutionError::Stopped { reason });
        }
        result
    }

    /// Execute an image prefix from a borrowed finite viewport on this
    /// invocation's original bank. `held_bytes` includes all additional caller
    /// backing, including this input when the parent has not already charged it.
    /// The original RGB/source capabilities and stop authority remain in Control.
    pub fn execute_compiled_input_image_coverage_from_frame_f32(
        &mut self,
        input: crate::EffectFloatFrameView<'_>,
        compiled: &crate::CompiledEffectGraph,
        frame_seed: i64,
        coverage: crate::EffectProcessorInputRegion,
        held_bytes: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<crate::EffectFloatImageOutput, crate::EffectFloatExecutionError> {
        self.execute_compiled_input_image_from_raster(
            input,
            None,
            input.extent(),
            compiled,
            frame_seed,
            coverage,
            held_bytes,
            &[],
            control,
        )
    }

    /// Image-prefix execution with the invocation's already-resolved auxiliary
    /// rasters. The caller retains raster ownership and occurrence identity;
    /// this method only forwards the selection to scalar admission/execution.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_compiled_input_image_coverage_from_frame_f32_with_auxiliary(
        &mut self,
        input: crate::EffectFloatFrameView<'_>,
        compiled: &crate::CompiledEffectGraph,
        frame_seed: i64,
        coverage: crate::EffectProcessorInputRegion,
        held_bytes: usize,
        auxiliary: &[crate::AuxiliaryFloatInput<'_>],
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<crate::EffectFloatImageOutput, crate::EffectFloatExecutionError> {
        self.execute_compiled_input_image_from_raster(
            input,
            None,
            input.extent(),
            compiled,
            frame_seed,
            coverage,
            held_bytes,
            auxiliary,
            control,
        )
    }

    /// Borrow a producer-admitted raster with its original signed layout and
    /// support, independently of the invocation's nominal reference extent.
    /// Metadata must match the actual pixels. No caller-side pixel copy occurs.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_compiled_input_image_from_raster_f32(
        &mut self,
        input: crate::EffectFloatFrameView<'_>,
        layout: crate::EffectFloatImageLayout,
        nominal_extent: crate::EffectFrameExtent,
        compiled: &crate::CompiledEffectGraph,
        frame_seed: i64,
        coverage: crate::EffectProcessorInputRegion,
        held_bytes: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<crate::EffectFloatImageOutput, crate::EffectFloatExecutionError> {
        self.execute_compiled_input_image_from_raster(
            input,
            Some(layout),
            nominal_extent,
            compiled,
            frame_seed,
            coverage,
            held_bytes,
            &[],
            control,
        )
    }

    /// Raster-layout form of the auxiliary-aware image-prefix entry.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_compiled_input_image_from_raster_f32_with_auxiliary(
        &mut self,
        input: crate::EffectFloatFrameView<'_>,
        layout: crate::EffectFloatImageLayout,
        nominal_extent: crate::EffectFrameExtent,
        compiled: &crate::CompiledEffectGraph,
        frame_seed: i64,
        coverage: crate::EffectProcessorInputRegion,
        held_bytes: usize,
        auxiliary: &[crate::AuxiliaryFloatInput<'_>],
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<crate::EffectFloatImageOutput, crate::EffectFloatExecutionError> {
        self.execute_compiled_input_image_from_raster(
            input,
            Some(layout),
            nominal_extent,
            compiled,
            frame_seed,
            coverage,
            held_bytes,
            auxiliary,
            control,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_compiled_input_image_from_raster(
        &mut self,
        input: crate::EffectFloatFrameView<'_>,
        layout: Option<crate::EffectFloatImageLayout>,
        nominal_extent: crate::EffectFrameExtent,
        compiled: &crate::CompiledEffectGraph,
        frame_seed: i64,
        coverage: crate::EffectProcessorInputRegion,
        held_bytes: usize,
        auxiliary: &[crate::AuxiliaryFloatInput<'_>],
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<crate::EffectFloatImageOutput, crate::EffectFloatExecutionError> {
        control.check().map_err(|_| crate::EffectFloatExecutionError::Stopped {
            reason: control.stop_reason().unwrap_or(EffectProcessorStopReason::Canceled),
        })?;
        self.acquire_transient(held_bytes).map_err(|refusal| {
            crate::EffectFloatExecutionError::WorkingSetBudgetExceeded {
                required_bytes: refusal.required_bytes,
                budget_bytes: refusal.available_bytes,
            }
        })?;
        let held = self.active_bytes + held_bytes + self.shared_input_growth();
        let mut peak = 0;
        let result = crate::execution::execute_borrowed_scalar_image_from_frame_on_bank(
            &mut FloatProcessorExecution {
                bank: self.bank,
                working_bytes: self.available_bytes - held,
                retention_limits: self.retention_limits,
                feedback_base_bytes: control.feedback_retained_bytes(),
            },
            input,
            layout,
            nominal_extent,
            compiled,
            frame_seed,
            coverage,
            auxiliary,
            &mut peak,
            control,
        );
        self.peak_bytes = self.peak_bytes.max(held.saturating_add(peak));
        if let Some(reason) = if result.is_ok() {
            control.checkpoint().err()
        } else {
            control.stop_reason()
        } {
            return Err(crate::EffectFloatExecutionError::Stopped { reason });
        }
        result
    }

    /// Execute and blend a current-frame pass into its transferred base using
    /// this invocation's original bank/Control and inherited RGB converter.
    /// `held_bytes` is the complete extra live backing, including this base when
    /// not already charged by the parent. It is not an increment. No Session,
    /// generation change, output cache or second pass implementation is created.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_compiled_input_pass_f32_owned(
        &mut self,
        base: crate::EffectFloatFrame,
        compiled: &crate::CompiledEffectGraph,
        opacity: f32,
        blend_policy: crate::EffectPassBlendPolicy,
        frame_seed: i64,
        held_bytes: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<crate::EffectFloatFrame, crate::EffectFloatExecutionError> {
        control.check().map_err(|_| crate::EffectFloatExecutionError::Stopped {
            reason: control.stop_reason().unwrap_or(EffectProcessorStopReason::Canceled),
        })?;
        self.acquire_transient(held_bytes).map_err(|refusal| {
            crate::EffectFloatExecutionError::WorkingSetBudgetExceeded {
                required_bytes: refusal.required_bytes,
                budget_bytes: refusal.available_bytes,
            }
        })?;
        crate::execution::execute_owned_float_pass(
            base,
            compiled,
            opacity,
            blend_policy,
            frame_seed,
            control,
            |input, control| {
                self.execute_compiled_input_f32(input, compiled, frame_seed, held_bytes, control)
            },
        )
    }

    /// Pass execution that exposes the invocation's already-resolved
    /// auxiliary rasters to the same borrowed scalar graph kernel.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_compiled_input_pass_f32_owned_with_auxiliary(
        &mut self,
        base: crate::EffectFloatFrame,
        compiled: &crate::CompiledEffectGraph,
        opacity: f32,
        blend_policy: crate::EffectPassBlendPolicy,
        frame_seed: i64,
        held_bytes: usize,
        auxiliary: &[crate::AuxiliaryFloatInput<'_>],
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<crate::EffectFloatFrame, crate::EffectFloatExecutionError> {
        control.check().map_err(|_| crate::EffectFloatExecutionError::Stopped {
            reason: control.stop_reason().unwrap_or(EffectProcessorStopReason::Canceled),
        })?;
        self.acquire_transient(held_bytes).map_err(|refusal| {
            crate::EffectFloatExecutionError::WorkingSetBudgetExceeded {
                required_bytes: refusal.required_bytes,
                budget_bytes: refusal.available_bytes,
            }
        })?;
        crate::execution::execute_owned_float_pass(
            base,
            compiled,
            opacity,
            blend_policy,
            frame_seed,
            control,
            |input, control| {
                self.execute_compiled_input_f32_with_auxiliary(
                    input, compiled, frame_seed, held_bytes, auxiliary, control,
                )
            },
        )
    }

    /// Execute one admitted current-frame upstream graph through this waiting
    /// invocation's original bank. The graph remains compiler-bound; this does
    /// not turn a complete Timeline input into a Clip graph.
    ///
    /// `held_bytes` covers all additional still-live caller backing, including
    /// the borrowed input when it is not already charged by the parent. It is
    /// a complete amount, not an increment. No Session, generation change or
    /// output cache is created. Temporal graphs keep their prepared input path.
    pub fn execute_compiled_input_f32(
        &mut self,
        input: crate::EffectFloatFrameView<'_>,
        compiled: &crate::CompiledEffectGraph,
        frame_seed: i64,
        held_bytes: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<crate::EffectFloatFrame, crate::EffectFloatExecutionError> {
        self.execute_compiled_input_inner(
            Some(input),
            input.extent(),
            input.format(),
            input.sampling(),
            compiled,
            frame_seed,
            held_bytes,
            &[],
            None,
            control,
        )
    }

    /// Borrowed-graph execution with the invocation's already-resolved
    /// auxiliary rasters. Selection, ownership and occurrence matching remain
    /// with the renderer runtime; this entry only makes them visible to the
    /// existing scalar kernel without creating a Session or output cache.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_compiled_input_f32_with_auxiliary(
        &mut self,
        input: crate::EffectFloatFrameView<'_>,
        compiled: &crate::CompiledEffectGraph,
        frame_seed: i64,
        held_bytes: usize,
        auxiliary: &[crate::AuxiliaryFloatInput<'_>],
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<crate::EffectFloatFrame, crate::EffectFloatExecutionError> {
        self.execute_compiled_input_inner(
            Some(input),
            input.extent(),
            input.format(),
            input.sampling(),
            compiled,
            frame_seed,
            held_bytes,
            auxiliary,
            None,
            control,
        )
    }

    /// Generate an admitted source-free current-frame input on this invocation's
    /// original bank and Control. The target is exact: no external staging image,
    /// alpha coercion, new Session or output-cache read/publication is introduced.
    #[allow(clippy::too_many_arguments)]
    pub fn generate_compiled_input_f32(
        &mut self,
        extent: crate::EffectFrameExtent,
        format: crate::EffectValueFormat,
        sampling: mondrian_core::ImageSampling,
        compiled: &crate::CompiledEffectGraph,
        frame_seed: i64,
        held_bytes: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<crate::EffectFloatFrame, crate::EffectFloatExecutionError> {
        self.execute_compiled_input_inner(
            None,
            extent,
            format,
            sampling,
            compiled,
            frame_seed,
            held_bytes,
            &[],
            None,
            control,
        )
    }

    /// The same borrowed graph execution with the caller's explicit RGB-domain
    /// processor. Dynamic input values never read or publish a scalar cache.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_compiled_input_f32_with_domain_processor<F>(
        &mut self,
        input: crate::EffectFloatFrameView<'_>,
        compiled: &crate::CompiledEffectGraph,
        frame_seed: i64,
        held_bytes: usize,
        mut processor: F,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<crate::EffectFloatFrame, crate::EffectFloatExecutionError>
    where
        F: FnMut(&mut [[f32; 4]], crate::EffectDomainTransition) -> std::result::Result<(), String>,
    {
        self.execute_compiled_input_inner(
            Some(input),
            input.extent(),
            input.format(),
            input.sampling(),
            compiled,
            frame_seed,
            held_bytes,
            &[],
            Some(&mut processor),
            control,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_compiled_input_inner(
        &mut self,
        input: Option<crate::EffectFloatFrameView<'_>>,
        extent: crate::EffectFrameExtent,
        format: crate::EffectValueFormat,
        sampling: mondrian_core::ImageSampling,
        compiled: &crate::CompiledEffectGraph,
        frame_seed: i64,
        held_bytes: usize,
        auxiliary: &[crate::AuxiliaryFloatInput<'_>],
        processor: Option<&mut crate::execution::EffectDomainProcessor<'_>>,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<crate::EffectFloatFrame, crate::EffectFloatExecutionError> {
        if let Some(processor) = processor {
            return control.with_borrowed_domain_processor(processor, |control| {
                self.execute_compiled_input_inner(
                    input, extent, format, sampling, compiled, frame_seed, held_bytes, auxiliary,
                    None, control,
                )
            });
        }
        control.check().map_err(|_| crate::EffectFloatExecutionError::Stopped {
            reason: control.stop_reason().unwrap_or(EffectProcessorStopReason::Canceled),
        })?;
        self.acquire_transient(held_bytes).map_err(|refusal| {
            crate::EffectFloatExecutionError::WorkingSetBudgetExceeded {
                required_bytes: refusal.required_bytes,
                budget_bytes: refusal.available_bytes,
            }
        })?;
        let held = self.active_bytes + held_bytes + self.shared_input_growth();
        let mut peak = 0;
        let result = crate::execution::execute_borrowed_scalar_input_on_bank(
            &mut FloatProcessorExecution {
                bank: self.bank,
                working_bytes: self.available_bytes - held,
                retention_limits: self.retention_limits,
                feedback_base_bytes: control.feedback_retained_bytes(),
            },
            input,
            extent,
            format,
            sampling,
            compiled,
            frame_seed,
            auxiliary,
            &mut peak,
            control,
        );
        self.peak_bytes = self.peak_bytes.max(held.saturating_add(peak));
        let stopped = if result.is_ok() {
            control.checkpoint().err()
        } else {
            control.stop_reason()
        };
        if let Some(reason) = stopped {
            return Err(crate::EffectFloatExecutionError::Stopped { reason });
        }
        result
    }

    /// Resolve a prepared upstream value through this invocation's original
    /// bank and Control. `held_bytes` is all additional parent backing still
    /// live (native domains/maps/metadata), excluding provider coverage charged
    /// by the prepared execution. No generation change or output cache occurs.
    pub fn execute_prepared_input_f32(
        &mut self,
        execution: &crate::PreparedEffectTemporalExecution,
        provider: &mut dyn crate::EffectTemporalFrameProvider,
        held_bytes: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<
        crate::EffectTemporalExecutionOutput,
        crate::EffectTemporalExecutionError,
    > {
        self.execute_input_with_sources(
            execution,
            crate::temporal_execution::ScalarSources::Borrowed(provider),
            held_bytes,
            control,
        )
    }

    pub(crate) fn execute_input_with_sources(
        &mut self,
        execution: &crate::PreparedEffectTemporalExecution,
        sources: crate::temporal_execution::ScalarSources<'_>,
        held_bytes: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<
        crate::EffectTemporalExecutionOutput,
        crate::EffectTemporalExecutionError,
    > {
        crate::temporal_execution::processor_input_checkpoint(execution.request(), control)?;
        self.acquire_transient(held_bytes).map_err(|refusal| {
            crate::EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: refusal.required_bytes,
                budget_bytes: refusal.available_bytes,
            }
        })?;
        let held = self.active_bytes + held_bytes + self.shared_input_growth();
        let mut scope = FloatProcessorExecution {
            bank: self.bank,
            working_bytes: self.available_bytes - held,
            retention_limits: self.retention_limits,
            feedback_base_bytes: control.feedback_retained_bytes(),
        };
        let output = crate::temporal_execution::execute_prepared_input_on_bank(
            execution, sources, &mut scope, control,
        );
        crate::temporal_execution::processor_input_checkpoint(execution.request(), control)?;
        let output = output?;
        self.peak_bytes = self.peak_bytes.max(held + output.peak_working_bytes());
        Ok(output)
    }

    /// Admit the complete additional simultaneous peak. Optional sibling
    /// residents cannot reject an otherwise legal invocation: evict them first.
    /// An intrinsically oversized request leaves existing residents untouched.
    pub fn acquire_transient(
        &mut self,
        required_bytes: usize,
    ) -> std::result::Result<(), EffectProcessorTransientMemoryRefusal> {
        let shared = self.shared_input_growth();
        let mut available_bytes = self.available_bytes - self.active_bytes - shared;
        if required_bytes <= available_bytes + self.active_reusable_backing
            && required_bytes.saturating_add(self.bank.resident_bytes()) > available_bytes
            && let Some(reclaim) = self.reclaim_active_backing.as_mut()
        {
            let released = reclaim();
            self.release_active_reusable_backing(released);
            available_bytes += released;
        }
        if required_bytes > available_bytes {
            let refusal = EffectProcessorTransientMemoryRefusal { required_bytes, available_bytes };
            self.refused = Some(refusal);
            return Err(refusal);
        }
        let total = match self.bank.admit_working(available_bytes, required_bytes) {
            Ok(total) => total,
            Err(_) => {
                let refusal = EffectProcessorTransientMemoryRefusal {
                    required_bytes,
                    available_bytes: available_bytes.saturating_sub(self.bank.resident_bytes()),
                };
                self.refused = Some(refusal);
                return Err(refusal);
            }
        };
        self.peak_bytes = self.peak_bytes.max(total + self.active_bytes + shared);
        Ok(())
    }

    /// Authorize the total optional backing that may survive this action.
    /// `required_bytes` is the complete simultaneous transient requirement,
    /// including any new backing. Bytes already in the active grant are not
    /// charged a second time.
    pub fn acquire_reusable_backing(
        &mut self,
        backing_bytes: usize,
        required_bytes: usize,
    ) -> std::result::Result<(), EffectProcessorTransientMemoryRefusal> {
        let new_bytes = backing_bytes.saturating_sub(self.active_reusable_backing);
        self.acquire_transient(required_bytes.max(new_bytes))?;
        self.reusable_backing_grant = self.reusable_backing_grant.max(backing_bytes);
        Ok(())
    }

    /// Reserve growth for backing that can be allocated before the next
    /// upstream request. The complete simultaneous requirement includes the
    /// growth and all other invocation-local backing still held at this point.
    /// Keep the growth charged until the owner confirms release or settles.
    pub fn acquire_active_reusable_growth(
        &mut self,
        growth: usize,
        required_bytes: usize,
    ) -> std::result::Result<(), EffectProcessorTransientMemoryRefusal> {
        self.acquire_transient(required_bytes.max(growth))?;
        self.active_bytes += growth;
        self.active_reusable_backing += growth;
        self.reusable_backing_grant =
            self.reusable_backing_grant.saturating_add(growth).min(self.available_bytes);
        Ok(())
    }

    /// Allow the original owner to release optional active storage during
    /// resource admission. The callback reports only bytes actually dropped
    /// and returns zero while a native reader holds a loan.
    pub fn set_reusable_backing_reclaimer(&mut self, reclaim: impl FnMut() -> usize + 'static) {
        if self.active_reusable_backing != 0 {
            self.reclaim_active_backing = Some(Box::new(reclaim));
        }
    }

    /// Credit capacity the active owner has confirmed it already released.
    pub fn release_active_reusable_backing(&mut self, released: usize) {
        assert!(released <= self.active_reusable_backing);
        self.active_reusable_backing -= released;
        self.reusable_backing_grant -= released;
        self.active_bytes -= released;
    }

    /// Admit a complete-image result before allocation through the same ledger.
    /// `required_bytes` covers all simultaneously live extra backing, including
    /// the returned pixels, temporary maps/copies and metadata. `output_bytes`
    /// bounds only the capacity that may move to the caller. Neither is an increment.
    pub fn acquire_image_output(
        &mut self,
        output_bytes: usize,
        required_bytes: usize,
    ) -> std::result::Result<(), EffectProcessorTransientMemoryRefusal> {
        self.acquire_transient(required_bytes.max(output_bytes))?;
        self.returned_image_bytes = Some(output_bytes);
        Ok(())
    }

    /// Admit an image and optionally retain its existing transport allocation.
    /// Retention covers the total optional backing still owned at action exit.
    /// The caller includes every newly allocated byte in the transient request.
    pub fn acquire_image_output_retaining_backing(
        &mut self,
        output_bytes: usize,
        required_bytes: usize,
        retained_bytes: usize,
    ) -> std::result::Result<bool, EffectProcessorTransientMemoryRefusal> {
        self.acquire_image_output(output_bytes, required_bytes)?;
        let new_backing = retained_bytes.saturating_sub(self.active_reusable_backing);
        let retain =
            retained_bytes <= self.reusable_backing_limit() && new_backing <= required_bytes;
        if retain {
            self.reusable_backing_grant = self.reusable_backing_grant.max(retained_bytes);
        }
        Ok(retain)
    }
}

impl crate::EffectProcessorResources<'_> {
    /// The same query through the waiting invocation's borrowed bank. `held_bytes`
    /// includes all extra simultaneous caller backing, including an entering
    /// image not already charged by the parent. It is a complete amount, not an
    /// increment. No Session, clock, output cache or new native owner is created.
    #[allow(clippy::too_many_arguments)]
    pub fn query_processor_image_layout_f32(
        &mut self,
        compiled: &crate::CompiledEffectGraph,
        node_id: crate::EffectGraphNodeId,
        input: Option<crate::EffectFloatImageInput<'_>>,
        extent: crate::EffectFrameExtent,
        format: crate::EffectValueFormat,
        sampling: mondrian_core::ImageSampling,
        frame_seed: i64,
        held_bytes: usize,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> std::result::Result<crate::EffectFloatImageLayout, crate::EffectFloatExecutionError> {
        self.invoke_processor_image(
            compiled, node_id, input, extent, format, sampling, frame_seed, false, held_bytes,
            control,
        )
        .map(|value| value.into_layout())
    }

    /// Produce an actual complete image through this same borrowed bank. The
    /// caller owns its pixels and includes them in subsequent held-byte accounting.
    #[allow(clippy::too_many_arguments)]
    pub fn produce_processor_image_f32(
        &mut self,
        compiled: &crate::CompiledEffectGraph,
        node_id: crate::EffectGraphNodeId,
        input: Option<crate::EffectFloatImageInput<'_>>,
        extent: crate::EffectFrameExtent,
        format: crate::EffectValueFormat,
        sampling: mondrian_core::ImageSampling,
        frame_seed: i64,
        held_bytes: usize,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> std::result::Result<crate::EffectFloatImage, crate::EffectFloatExecutionError> {
        self.invoke_processor_image(
            compiled, node_id, input, extent, format, sampling, frame_seed, true, held_bytes,
            control,
        )
        .map(|value| value.into_image())
    }

    #[allow(clippy::too_many_arguments)]
    fn invoke_processor_image(
        &mut self,
        compiled: &crate::CompiledEffectGraph,
        node_id: crate::EffectGraphNodeId,
        input: Option<crate::EffectFloatImageInput<'_>>,
        extent: crate::EffectFrameExtent,
        format: crate::EffectValueFormat,
        sampling: mondrian_core::ImageSampling,
        frame_seed: i64,
        produce: bool,
        held_bytes: usize,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> std::result::Result<FloatProcessorImageResult, crate::EffectFloatExecutionError> {
        control.check().map_err(|_| crate::EffectFloatExecutionError::Stopped {
            reason: control.stop_reason().unwrap_or(crate::EffectProcessorStopReason::Canceled),
        })?;
        self.acquire_transient(held_bytes).map_err(|refusal| {
            crate::EffectFloatExecutionError::WorkingSetBudgetExceeded {
                required_bytes: refusal.required_bytes,
                budget_bytes: refusal.available_bytes,
            }
        })?;
        let held = self.active_bytes + held_bytes + self.shared_input_growth();
        let result = crate::processor_residency::FloatProcessorExecution {
            bank: self.bank,
            working_bytes: self.available_bytes - held,
            retention_limits: self.retention_limits,
            feedback_base_bytes: control.feedback_retained_bytes(),
        }
        .invoke_image(
            compiled,
            node_id,
            input,
            extent,
            format,
            sampling,
            frame_seed,
            produce.then_some(crate::EffectProcessorInputRegion::FullFrame),
            None,
            0,
            control,
        )
        .map_err(crate::EffectFloatExecutionError::CustomProcessor);
        if let Ok((_, peak)) = result {
            self.peak_bytes = self.peak_bytes.max(held.saturating_add(peak));
        }
        if let Some(reason) = if result.is_ok() {
            control.checkpoint().err()
        } else {
            control.stop_reason()
        } {
            return Err(crate::EffectFloatExecutionError::Stopped { reason });
        }
        result.map(|(layout, _)| layout)
    }
}

/// Exact occurrence and actual optional-residency decision for a host refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectProcessorHostResourceRefusalReceipt {
    /// Immutable compiled occurrence, extent, and input format.
    pub preparation: EffectFloatProcessorPreparation,
    /// Immutable provider recipe revision used for the bank key.
    pub provider_revision: u64,
    /// Actual bank ownership after this invocation returned.
    pub retention: EffectProcessorRetention,
    /// Denied resource; the enclosing error distinguishes native/preflight phase.
    pub refusal: EffectProcessorHostResourceRefusal,
}

impl std::fmt::Display for EffectProcessorHostResourceRefusalReceipt {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.refusal, formatter)
    }
}

impl std::error::Error for EffectProcessorHostResourceRefusalReceipt {}

/// A reusable processor owned exclusively by one execution session.
///
/// Results must be independent of prior invocations. Instances may be evicted
/// or recreated between any two frames; sequential state requires the separate
/// continuity execution contract. Drop must retire every owned native worker.
/// Legacy process output storage for NoImage stays within its admitted staging
/// allocation. Complete-image actions instead require an explicit output grant.
/// Extra temporary copies belong to the factory's active
/// peak. The post-call check prevents publication/retention, not a violating Rust
/// provider's arbitrary allocation before it returns.
pub trait EffectFloatProcessorInstance: std::any::Any + std::fmt::Debug + Send {
    /// Supervisor-issued native owner, when one belongs to this instance.
    fn native_owner_id(&self) -> Option<mondrian_core::EffectProcessorOwnerId> {
        None
    }

    /// Publish that the original bank can evict this independent idle owner.
    /// Ordered continuity and active frames never enter this state.
    fn retained_idle(&mut self, _owner_wake: Option<&std::task::Waker>) {}

    /// Claim new work on a retained instance. A requested retirement wins
    /// before reuse. The bank drops that instance on its original worker.
    fn try_resume_retained(&mut self) -> bool {
        true
    }

    /// Consume the previous successful call's non-resumable work estimate.
    /// Exclude cold preparation. One slow sample may defer only one call,
    /// even if subsequent frames also arrive during grace.
    fn take_non_resumable_work_duration(&mut self) -> Option<std::time::Duration> {
        None
    }

    /// Reusable backing outside the factory's fixed peak. Growth requires
    /// the invocation's backing grant. The bank charges it both at checkout
    /// and while idle, including backing still leased to a retained native owner.
    fn reusable_backing_bytes(&self) -> usize {
        0
    }

    /// Variable settled storage already included in the factory's active peak.
    /// The bank charges it separately while idle. Idle actions must leave this
    /// storage unchanged or retire the instance.
    fn active_peak_resident_bytes(&self) -> usize {
        0
    }

    /// Release optional backing from a settled instance without changing its
    /// native owner or author state. Any backing still leased to native work
    /// remains owned and reported by `reusable_backing_bytes`.
    /// Returns false when the idle release invalidated the owner. The bank
    /// retires it before making its charge available to another invocation.
    fn release_idle_reusable_backing(&mut self) -> bool {
        true
    }

    /// A quiescent independent instance's native publication sequence. Advance
    /// it before publishing any work or transferring invocation backing.
    /// The bank can retain the instance under its existing key and grants
    /// after a deadline or a same-scope frame replacement.
    fn idle_reuse_sequence(&self) -> Option<u64> {
        None
    }

    /// A provider-owned initialization with no frame action submitted.
    /// Generation changes discard it even if its immutable key still matches.
    fn has_pending_preparation(&self) -> bool {
        false
    }

    /// The just-stopped frame's authenticated serial, after invocation
    /// backing has been released and the result discarded. Only the matching
    /// frame stop may use this proof.
    fn settled_frame_stop_reuse_sequence(&self) -> Option<u64> {
        None
    }

    /// Whether this instance may be destroyed on the Session's retirement
    /// thread after a successful last invocation. Implementors must keep all
    /// native ownership and cleanup obligations in the moved value.
    fn supports_deferred_retirement(&self) -> bool {
        false
    }

    /// Whether this idle instance may be destroyed concurrently with preparation
    /// of its replacement at a different Viewer raster size. Requires a completed
    /// action, no outstanding leases or interactive work, and safe off-thread drop.
    fn allows_resize_retirement(&self) -> bool {
        false
    }

    /// Extra invocation backing still owned by a stopped processor that can
    /// settle on the bank's retirement worker. The static working charge is
    /// tracked separately by the bank. None keeps synchronous destruction.
    fn stopped_retirement_backing(&self, _reason: EffectProcessorStopReason) -> Option<usize> {
        None
    }

    /// Settle the stopped invocation without producing an output, issuing
    /// upstream requests or borrowing the stopped caller's Control.
    fn settle_stopped_invocation(&mut self) {}

    /// Produce complete pixels or the requested region through the same exclusive owner.
    /// Providers may fulfill a regional request with one complete invocation.
    /// Before allocating nonempty output, obtain acquire_image_output from the
    /// original resources. No output frame is retained inside this instance.
    /// Complete input retains its own allocation/support; a provider unable to
    /// consume it must refuse, never discard placement or invent a viewport.
    #[allow(clippy::too_many_arguments)]
    fn produce_image(
        &mut self,
        _request: EffectFloatProcessorPreparation,
        _input: Option<crate::EffectFloatImageInput<'_>>,
        _sampling: mondrian_core::ImageSampling,
        _coverage: crate::EffectProcessorInputRegion,
        _params: &serde_json::Value,
        _frame_seed: i64,
        _control: &mut EffectProcessorControl<'_>,
        _resources: &mut EffectProcessorResources<'_>,
    ) -> std::result::Result<
        (
            crate::EffectFloatImageOutput,
            Option<crate::EffectProcessorFeedback>,
        ),
        EffectProcessorInvocationError,
    > {
        Err(MondrianError::WorkflowStepFailed {
            step_id: "effect_processor_image_output".into(),
            reason: "provider declared an unimplemented complete-image action".into(),
        }
        .into())
    }
    /// Produce the same complete image, optionally transferring the graph's
    /// exclusive output to the renderer. The default follows the ordinary
    /// image path. Providers make the target choice before DSP.
    #[allow(clippy::too_many_arguments)]
    fn produce_gpu_frontier(
        &mut self,
        request: EffectFloatProcessorPreparation,
        input: Option<crate::EffectFloatImageInput<'_>>,
        sampling: mondrian_core::ImageSampling,
        _target: crate::EffectGpuFrontierRequest,
        params: &serde_json::Value,
        frame_seed: i64,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> std::result::Result<
        (
            crate::EffectGpuFrontierOutput,
            Option<crate::EffectProcessorFeedback>,
        ),
        EffectProcessorInvocationError,
    > {
        self.produce_image(
            request,
            input,
            sampling,
            crate::EffectProcessorInputRegion::FullFrame,
            params,
            frame_seed,
            control,
            resources,
        )
        .map(|(image, feedback)| (crate::EffectGpuFrontierOutput::Cpu(image), feedback))
    }

    /// Query the selected complete allocation on this same exclusive instance.
    /// SingleImage receives its actual viewport, complete value or producer
    /// layout, including connected empty support; other roles receive none.
    /// No output raster is allocated or rendered. Upstream image requests may
    /// still execute through the original resources and compiler-bound service.
    /// The factory must explicitly declare this optional action.
    #[allow(clippy::too_many_arguments)]
    fn query_image_layout(
        &mut self,
        _request: EffectFloatProcessorPreparation,
        _input: Option<crate::EffectFloatImageInput<'_>>,
        _sampling: mondrian_core::ImageSampling,
        _params: &serde_json::Value,
        _frame_seed: i64,
        _control: &mut EffectProcessorControl<'_>,
        _resources: &mut EffectProcessorResources<'_>,
    ) -> std::result::Result<
        (
            crate::EffectFloatImageLayout,
            Option<crate::EffectProcessorFeedback>,
        ),
        EffectProcessorInvocationError,
    > {
        Err(MondrianError::WorkflowStepFailed {
            step_id: "effect_processor_image_layout".into(),
            reason: "provider declared an unimplemented image-layout action".into(),
        }
        .into())
    }

    /// Reconcile closed GUI facts on this instance's exclusive owning worker.
    /// No render/DSP runs. The provider may grow reusable backing only within
    /// the remaining working grant. Failure retires this owner through the same bank;
    /// it does not fabricate author work or quarantine an uninvolved provider.
    fn reconcile_gui(
        &mut self,
        _remaining_working_bytes: usize,
    ) -> Result<Option<crate::EffectProcessorGuiActionFeedback>> {
        Ok(None)
    }

    /// Conservative complete temporary GUI-action metadata, excluding this
    /// instance's already charged retained storage. The bank admits this before
    /// SDK action/decoding; unsupported resource grants retire through the same
    /// bank, never quarantine a valid provider or replay DSP.
    fn gui_action_storage_bytes(&self) -> usize {
        0
    }

    /// Process the complete frame with the current authored parameters.
    ///
    /// HostResourceRefused is permitted only before changing the supplied frame
    /// or advancing processor/native state. The scheduler still owns stop
    /// precedence, and the residency bank alone decides optional retention.
    fn process(
        &mut self,
        pixels: &mut crate::EffectFloatFrame,
        params: &serde_json::Value,
        frame_seed: i64,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> std::result::Result<Option<crate::EffectProcessorFeedback>, EffectProcessorInvocationError>;
}

/// Checked conservative storage owned by one reusable processor recipe.
///
/// The caller's input, Effects staging/cache rasters and resident sibling
/// processors are charged separately by the sole execution ledger. Active peak
/// includes this instance's retained backing and its statically declared
/// temporary/returned owners. Additional invocation-local backing requires the
/// same bank's explicit transient grant before allocation.
/// Retained bytes cover only what the instance still owns between invocations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectFloatProcessorStorage {
    active_peak_bytes: usize,
    retained_bytes: usize,
}

impl EffectFloatProcessorStorage {
    /// Declare checked active and retained logical storage for one recipe.
    ///
    /// Retained storage cannot exceed the same instance's active peak. Both
    /// bounds must cover every admitted association and be deterministic for
    /// the exact sizing request and immutable provider revision.
    pub fn new(active_peak_bytes: usize, retained_bytes: usize) -> Result<Self> {
        if retained_bytes > active_peak_bytes {
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "effect_processor_storage".to_owned(),
                reason: "retained processor storage exceeds its active peak".to_owned(),
            });
        }
        Ok(Self { active_peak_bytes, retained_bytes })
    }

    /// Static logical peak during prepare or one invocation. Extra processing
    /// backing requires an invocation-local EffectProcessorResources grant.
    pub const fn active_peak_bytes(self) -> usize {
        self.active_peak_bytes
    }

    /// Maximum logical bytes still owned between invocations.
    pub const fn retained_bytes(self) -> usize {
        self.retained_bytes
    }
}

/// Immutable recipe retained by a prepared program, without shared mutable
/// native instances. Each execution session prepares its own instance.
pub trait EffectFloatProcessorFactory: std::fmt::Debug + Send + Sync {
    /// Whether distinct CPU instances may execute independent frames at once.
    /// A scheduler must still admit frame order, resources and source work.
    fn permits_independent_cpu_owners(&self) -> bool {
        false
    }

    /// Whether this factory can publish an exclusive graph value on a renderer device.
    fn supports_gpu_frontier(&self) -> bool {
        false
    }

    /// Device identity in the reusable prepare contract when the native API
    /// negotiates sharing before the processor instance is created.
    fn gpu_frontier_preparation_device(
        &self,
        _device: crate::EffectGpuFrameDevice,
    ) -> Option<crate::EffectGpuFrameDevice> {
        None
    }

    /// Immutable optional complete-image output capability, independently of
    /// layout queries. Existing fixed-viewport providers retain their contract.
    fn supports_image_output(&self) -> bool {
        false
    }
    /// Whether this processor can approximate a stateful stage at an arbitrary
    /// coordinate using an interactive instance.
    fn supports_interactive_preview(&self) -> bool {
        false
    }
    /// Immutable optional complete-allocation query capability. Unsupported
    /// queries refuse before prepare/native work and do not quarantine a provider.
    fn supports_image_layout(&self) -> bool {
        false
    }
    /// Immutable author identity family. Existing providers accept Effects.
    /// The bank refuses a different family before sizing or native work.
    fn occurrence_kind(&self) -> EffectProcessorOccurrenceKind {
        EffectProcessorOccurrenceKind::Effect
    }
    /// Request invocation-borrowed Definition or named input access. This is an adapter
    /// dependency declaration, not a third-party standard capability claim.
    /// Such output cannot use a current-image-only cache identity.
    fn requires_input_service(&self) -> bool {
        false
    }
    /// Immutable arity declaration; existing providers consume one image.
    fn input_role(&self) -> EffectFloatProcessorInputRole {
        EffectFloatProcessorInputRole::SingleImage
    }
    /// Immutable render-scale requirement retained by the compiled binding.
    fn image_scale_requirement(&self) -> EffectImageScaleRequirement {
        EffectImageScaleRequirement::Any
    }
    /// Immutable input admission and complete output negotiation declaration.
    fn alpha_contract(&self) -> crate::EffectAlphaContract;
    /// Maximum returned feedback logical bytes, zero when this provider has none.
    /// Active storage covers provider-owned and returned bounded feedback;
    /// retained storage covers only metadata that the instance still owns.
    fn feedback_budget_bytes(&self) -> usize;
    /// Checked processor-owned active and retained storage for this request.
    /// Active peak is admitted before prepare and every reused invocation;
    /// retained backing is charged between calls.
    fn storage(&self, request: EffectFloatProcessorSizing) -> Result<EffectFloatProcessorStorage>;

    /// Separate storage for independent image layout and output actions whose
    /// inputs have no fixed-viewport dependency. `None` keeps the ordinary
    /// preparation, backing and owner. A returned contract is immutable for
    /// the sizing request and is paired with `prepare_image`.
    fn image_storage(
        &self,
        _request: EffectFloatProcessorSizing,
    ) -> Result<Option<EffectFloatProcessorStorage>> {
        Ok(None)
    }

    /// Storage for the complete-image owner created by `prepare_sequential`.
    /// Providers that use the same storage in both modes can keep the default.
    fn sequential_storage(
        &self,
        request: EffectFloatProcessorSizing,
    ) -> Result<EffectFloatProcessorStorage> {
        self.storage(request)
    }

    /// Create one instance for this occurrence and exact frame extent.
    fn prepare(
        &self,
        request: EffectFloatProcessorPreparation,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<Box<dyn EffectFloatProcessorInstance>>;

    /// Create the owner described by `image_storage`. Layout queries and
    /// image renders share this owner. Changing the required backing retires
    /// the previous owner within that occurrence and execution scope.
    fn prepare_image(
        &self,
        _request: EffectFloatProcessorPreparation,
        _control: &mut EffectProcessorControl<'_>,
    ) -> Result<Box<dyn EffectFloatProcessorInstance>> {
        Err(MondrianError::WorkflowStepFailed {
            step_id: "effect_processor_image_preparation".into(),
            reason: "provider declared image storage without implementing its preparation".into(),
        })
    }

    /// Prepare a renderer-bound instance with the transport already selected
    /// for this invocation's input. Image and viewport storage retain their
    /// original admission rules.
    fn prepare_gpu_frontier(
        &self,
        request: EffectFloatProcessorPreparation,
        _device: crate::EffectGpuFrameDevice,
        complete_image_owner: bool,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<Box<dyn EffectFloatProcessorInstance>> {
        if complete_image_owner {
            self.prepare_image(request, control)
        } else {
            self.prepare(request, control)
        }
    }

    /// Prepare the single owner of a preflighted sequence. Providers with a
    /// sequence lifecycle can bind its inclusive range before the first call.
    fn prepare_sequential(
        &self,
        request: EffectFloatProcessorPreparation,
        _range: EffectSequentialFrameRange,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<Box<dyn EffectFloatProcessorInstance>> {
        self.prepare(request, control)
    }

    /// Prepare an instance for interactive complete-image work on this bank.
    /// Its history and pixels are exclusive to interactive preview.
    fn prepare_interactive_preview(
        &self,
        _request: EffectFloatProcessorPreparation,
        _control: &mut EffectProcessorControl<'_>,
    ) -> Result<Box<dyn EffectFloatProcessorInstance>> {
        Err(MondrianError::WorkflowStepFailed {
            step_id: "effect_processor_interactive_preview".into(),
            reason: "provider has no interactive preview implementation".into(),
        })
    }
}

/// Query immutable recipe sizing before any raster/instance allocation.
pub(crate) fn frame_processor_charge(
    op: &crate::EffectRenderOp,
    width: u32,
    height: u32,
    parallelism: NonZeroUsize,
) -> std::result::Result<usize, crate::EffectExecutionError> {
    let crate::EffectRenderOp::Custom { key, processor: Some(binding), .. } = op else {
        return Ok(0);
    };
    let Some(factory) = binding.float32_factory() else {
        return Ok(0);
    };
    let Some(effect_id) = binding.occurrence_id() else {
        return Err(crate::EffectExecutionError::CustomProcessorUnavailable { key: key.clone() });
    };
    if !binding.factory_contract_matches() {
        return Err(crate::EffectExecutionError::CustomProcessorUnavailable { key: key.clone() });
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        factory.storage(EffectFloatProcessorSizing {
            occurrence_id: effect_id.into(),
            width,
            height,
            parallelism,
            alpha_formats: match binding.input_role() {
                EffectFloatProcessorInputRole::SingleImage => binding.alpha_contract().inputs(),
                EffectFloatProcessorInputRole::NoImage => binding.alpha_contract().source_outputs(),
                EffectFloatProcessorInputRole::NamedImages(_) => {
                    binding.alpha_contract().source_outputs()
                }
            },
        })
    }))
    .map_err(release_known_processor_panic);
    let reason = match result {
        Ok(Ok(storage)) => return Ok(storage.active_peak_bytes()),
        Ok(Err(error)) => error.to_string(),
        Err(_) => "custom processor sizing panicked".to_owned(),
    };
    binding.record_runtime_failure(reason.clone());
    Err(crate::EffectExecutionError::CustomProcessorFailed { key: key.clone(), reason })
}

/// Distinguish resource-policy denial from processor execution faults.
#[derive(Debug, thiserror::Error)]
pub(crate) enum FloatProcessorError {
    #[error("processor could not approximate this interactive frame")]
    InteractiveFrameUnavailable,
    #[error(transparent)]
    Sequential(#[from] EffectSequentialRenderError),
    #[error("processor does not provide complete-image output")]
    ImageOutputUnavailable,
    #[error("host storage refused after preflight: {0}")]
    PreflightResourceRefused(EffectProcessorHostResourceRefusalReceipt),
    #[error("processor does not provide complete-image layout queries")]
    ImageLayoutUnavailable,
    #[error("upstream effect input failed: {0}")]
    InputFailed(Box<crate::EffectExecutionError>),
    #[error("processor feedback occurrence capacity {limit} is exhausted")]
    FeedbackCapacity { limit: usize },
    #[error("processor is blocked by a persistent user error")]
    UserBlocked(std::sync::Arc<crate::EffectProcessorFeedbackReceipt>),
    #[error("processor requires {required_bytes} bytes; available grant is {budget_bytes}")]
    Budget {
        required_bytes: usize,
        budget_bytes: usize,
    },
    #[error(transparent)]
    HostResourceRefused(EffectProcessorHostResourceRefusalReceipt),
    #[error(transparent)]
    Processor(#[from] MondrianError),
    #[error("processor changed frame extent from {expected:?} to {actual:?}")]
    OutputExtent {
        expected: crate::EffectFrameExtent,
        actual: crate::EffectFrameExtent,
    },
    #[error(transparent)]
    FrameContract(#[from] crate::EffectFloatFrameError),
}

// One completed provider admission for bank-backed and direct CPU providers.
// Extent/format/negotiation are metadata facts; sample storage uses the sole
// controlled validator and preserves the owner's exact sticky stop outcome.
pub(crate) fn validate_completed_processor_frame(
    pixels: &crate::EffectFloatFrame,
    extent: crate::EffectFrameExtent,
    format: crate::EffectValueFormat,
    sampling: mondrian_core::ImageSampling,
    contract: crate::EffectAlphaContract,
    input_role: EffectFloatProcessorInputRole,
    control: &mut EffectProcessorControl<'_>,
) -> std::result::Result<(), FloatProcessorError> {
    control.check()?;
    if pixels.extent() != extent {
        return Err(FloatProcessorError::OutputExtent {
            expected: extent,
            actual: pixels.extent(),
        });
    }
    validate_completed_processor_image_format(
        pixels.format(),
        pixels.sampling(),
        format,
        sampling,
        contract,
        input_role,
    )?;
    pixels
        .view()
        .validate_controlled(&mut || control.check().map_err(FloatProcessorError::from))
}

fn validate_completed_processor_image_format(
    actual_format: crate::EffectValueFormat,
    actual_sampling: mondrian_core::ImageSampling,
    format: crate::EffectValueFormat,
    sampling: mondrian_core::ImageSampling,
    contract: crate::EffectAlphaContract,
    input_role: EffectFloatProcessorInputRole,
) -> std::result::Result<(), FloatProcessorError> {
    if actual_format.domain() != format.domain() || actual_format.precision() != format.precision()
    {
        return Err(crate::EffectFloatFrameError::FormatMismatch {
            expected: crate::EffectValueFormat::new(
                format.precision(),
                format.domain(),
                actual_format.alpha(),
            ),
            actual: actual_format,
        }
        .into());
    }
    if actual_sampling != sampling {
        return Err(crate::EffectFloatFrameError::SamplingMismatch {
            expected: sampling,
            actual: actual_sampling,
        }
        .into());
    }
    let admitted = match input_role {
        EffectFloatProcessorInputRole::SingleImage => {
            contract.admits_output(format.alpha(), actual_format.alpha())
        }
        EffectFloatProcessorInputRole::NoImage => {
            contract.admits_source_output(actual_format.alpha())
        }
        EffectFloatProcessorInputRole::NamedImages(_) => {
            contract.admits_named_output(actual_format.alpha())
        }
    };
    if !admitted {
        return Err(crate::EffectFloatFrameError::ProcessorOutputContract {
            contract,
            input: format.alpha(),
            output: actual_format.alpha(),
        }
        .into());
    }
    Ok(())
}

// Only action-specific frame admission/publication differs. Instance keys,
// storage, feedback, stop precedence and retirement remain in the one bank call.
enum FloatProcessorAction<'a> {
    Process(&'a mut crate::EffectFloatFrame),
    ImageLayout {
        input: Option<crate::EffectFloatImageInput<'a>>,
        sampling: mondrian_core::ImageSampling,
    },
    ImageOutput {
        input: Option<crate::EffectFloatImageInput<'a>>,
        sampling: mondrian_core::ImageSampling,
        region: crate::EffectProcessorInputRegion,
        frontier: Option<crate::EffectGpuFrontierRequest>,
    },
}

pub(crate) enum FloatProcessorImageResult {
    Layout(crate::EffectFloatImageLayout),
    Output(crate::EffectFloatImageOutput),
    Device(crate::EffectGpuFrontierFrame),
}
impl FloatProcessorImageResult {
    pub(crate) fn into_layout(self) -> crate::EffectFloatImageLayout {
        match self {
            Self::Layout(layout) => layout,
            _ => unreachable!("layout action returns layout"),
        }
    }
    pub(crate) fn into_output(self) -> crate::EffectFloatImageOutput {
        match self {
            Self::Output(image) => image,
            _ => unreachable!("image action returns owned pixels"),
        }
    }

    pub(crate) fn into_image(self) -> crate::EffectFloatImage {
        self.into_output().into_complete()
    }
    pub(crate) fn into_frontier(self) -> crate::EffectGpuFrontierOutput {
        match self {
            Self::Output(image) => crate::EffectGpuFrontierOutput::Cpu(image),
            Self::Device(image) => crate::EffectGpuFrontierOutput::Device(image),
            Self::Layout(_) => unreachable!("frontier invocation produces an image"),
        }
    }
    fn layout(&self) -> crate::EffectFloatImageLayout {
        match self {
            Self::Layout(layout) => *layout,
            Self::Output(image) => image.layout(),
            Self::Device(image) => image.layout(),
        }
    }
}

impl FloatProcessorAction<'_> {
    fn admits_image_owner(&self) -> bool {
        match self {
            Self::Process(_) => false,
            Self::ImageLayout { input, .. } | Self::ImageOutput { input, .. } => {
                !matches!(input, Some(crate::EffectFloatImageInput::Viewport(_)))
            }
        }
    }

    fn sampling(&self) -> mondrian_core::ImageSampling {
        match self {
            Self::Process(pixels) => pixels.sampling(),
            Self::ImageLayout { sampling, .. } | Self::ImageOutput { sampling, .. } => *sampling,
        }
    }

    fn validate_request(
        &self,
        request: EffectFloatProcessorPreparation,
    ) -> std::result::Result<(), FloatProcessorError> {
        let mut valid = request.width != 0 && request.height != 0;
        match self {
            Self::Process(pixels) => {
                let count = (request.width as usize).checked_mul(request.height as usize);
                valid &= count == Some(pixels.len()) && request.format == pixels.format();
            }
            Self::ImageLayout { input, sampling } | Self::ImageOutput { input, sampling, .. } => {
                valid &= !matches!(
                    self,
                    Self::ImageOutput {
                        input: Some(crate::EffectFloatImageInput::Layout(_)),
                        ..
                    }
                );
                valid &= (request.input_role == EffectFloatProcessorInputRole::SingleImage)
                    == input.is_some();
                valid &= input.is_none_or(|input| {
                    input.matches_request(
                        crate::EffectFrameExtent::new(request.width, request.height),
                        request.format,
                        *sampling,
                    )
                });
            }
        }
        if !valid {
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "effect_processor_frame".to_owned(),
                reason: "processor frame extent, role or representation does not match its input"
                    .to_owned(),
            }
            .into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResourceKey {
    request: EffectFloatProcessorPreparation,
    revision: u64,
    mode: ResourceRenderMode,
    parallelism: NonZeroUsize,
    independent_image_owner: bool,
    preparation_device: Option<crate::EffectGpuFrameDevice>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ResourceRenderMode {
    Independent,
    Ordered(EffectSequentialRenderScope),
    Interactive(EffectSequentialRenderScope),
}

impl ResourceKey {
    fn is_cpu_image_growth_of(&self, old: &Self) -> bool {
        if self.mode != ResourceRenderMode::Independent
            || !self.independent_image_owner
            || self.preparation_device.is_some()
            || self.request.width < old.request.width
            || self.request.height < old.request.height
            || self == old
        {
            return false;
        }
        let mut resized = old.clone();
        resized.request.width = self.request.width;
        resized.request.height = self.request.height;
        *self == resized
    }

    fn retains_on_stop(
        &self,
        stop: Option<EffectProcessorStopReason>,
        instance: &dyn EffectFloatProcessorInstance,
    ) -> bool {
        if self.mode != ResourceRenderMode::Independent {
            return false;
        }
        matches!(
            stop,
            Some(
                EffectProcessorStopReason::DeadlineExpired
                    | EffectProcessorStopReason::FrameReplaced
            )
        ) && instance.idle_reuse_sequence().is_some()
    }

    fn is_ordered(&self) -> bool {
        matches!(self.mode, ResourceRenderMode::Ordered(_))
    }

    fn scope(&self) -> &EffectSequentialRenderScope {
        match &self.mode {
            ResourceRenderMode::Independent => &EffectSequentialRenderScope::ROOT,
            ResourceRenderMode::Ordered(scope) | ResourceRenderMode::Interactive(scope) => scope,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum FloatProcessorRenderMode<'a> {
    Independent,
    Ordered(SequentialFrame<'a>),
    InteractivePreview,
}

// Matches the product's opaque-payload abandonment policy: known string
// payloads have host-owned destructors; arbitrary plugin payloads do not. Never
// run an unknown destructor while unwinding or retiring this exclusive owner.
/// Release host-owned string panic payloads and abandon opaque plugin payloads.
/// Call this before any checkpoint or branch can drop the caught payload.
pub(crate) fn release_known_processor_panic(payload: Box<dyn std::any::Any + Send>) {
    if payload.is::<String>() || payload.is::<&'static str>() {
        drop(payload);
    } else {
        std::mem::forget(payload);
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct RetirementCharge {
    instances: usize,
    bytes: usize,
    expired: usize,
}

type RetiredProcessor = (Box<dyn EffectFloatProcessorInstance>, usize, bool);

/// A serial drain owned by the execution Session. The original grant bounds
/// the queue and the in-service item together. A submitted owner is never
/// addressable through the residency bank again.
#[derive(Debug)]
struct ProcessorRetirement {
    charge: Arc<(Mutex<RetirementCharge>, Condvar)>,
    sender: Option<mpsc::Sender<RetiredProcessor>>,
    worker: Option<JoinHandle<()>>,
}

impl ProcessorRetirement {
    fn start() -> std::io::Result<Self> {
        let charge = Arc::new((Mutex::new(RetirementCharge::default()), Condvar::new()));
        let worker_charge = Arc::clone(&charge);
        let (sender, receiver) = mpsc::channel::<RetiredProcessor>();
        let worker =
            thread::Builder::new()
                .name("mondrian-effect-retirement".into())
                .spawn(move || {
                    for (mut instance, bytes, expired) in receiver {
                        if let Err(payload) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                                if expired {
                                    instance.settle_stopped_invocation();
                                }
                                drop(instance)
                            }))
                        {
                            release_known_processor_panic(payload);
                            tracing::error!("effect processor panicked during retirement");
                        }
                        let (charge, changed) = &*worker_charge;
                        let mut charge = charge.lock().expect("retirement charge");
                        charge.instances -= 1;
                        charge.bytes -= bytes;
                        charge.expired -= usize::from(expired);
                        changed.notify_one();
                    }
                })?;
        Ok(Self { charge, sender: Some(sender), worker: Some(worker) })
    }

    fn charge(&self) -> RetirementCharge {
        *self.charge.0.lock().expect("retirement charge")
    }

    fn submit(&self, instance: Box<dyn EffectFloatProcessorInstance>, bytes: usize, expired: bool) {
        {
            let mut charge = self.charge.0.lock().expect("retirement charge");
            charge.instances += 1;
            charge.bytes += bytes;
            charge.expired += usize::from(expired);
        }
        // Only the Session submits, after admission against the charged
        // count/bytes. The worker can only release charge concurrently.
        if let Err(mpsc::SendError((instance, bytes, expired))) = self
            .sender
            .as_ref()
            .expect("live retirement sender")
            .send((instance, bytes, expired))
        {
            let mut charge = self.charge.0.lock().expect("retirement charge");
            charge.instances -= 1;
            charge.bytes -= bytes;
            charge.expired -= usize::from(expired);
            drop(charge);
            drop(instance);
        }
    }

    /// Wait only when existing resource admission would otherwise fail due to
    /// a draining owner. A caller can then retry the same admission.
    fn wait_for_release(&self) -> bool {
        let (charge, changed) = &*self.charge;
        let current = charge.lock().expect("retirement charge");
        // A presentation deadline would gain nothing from moving cleanup to
        // this worker if admission of the next frame immediately waited for it.
        if current.instances == 0 || current.expired != 0 {
            return false;
        }
        let count = current.instances;
        drop(
            changed
                .wait_while(current, |c| c.instances == count)
                .expect("retirement charge"),
        );
        true
    }
}

impl Drop for ProcessorRetirement {
    fn drop(&mut self) {
        drop(self.sender.take());
        if let Some(worker) = self.worker.take()
            && let Err(payload) = worker.join()
        {
            release_known_processor_panic(payload);
            tracing::error!("effect retirement worker panicked");
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct FloatProcessorResidency {
    entries: VecDeque<(ResourceKey, usize, Box<dyn EffectFloatProcessorInstance>)>,
    bytes: usize,
    shared_backing: Option<(usize, Arc<dyn std::any::Any + Send + Sync>)>,
    retirement: Option<ProcessorRetirement>,
    pub(crate) sequential: Option<EffectSequentialRender>,
    pub(crate) idle_owner_wake: Option<std::task::Waker>,
    // Non-evictable values for one named call and its upstream work. A nested
    // named call temporarily installs its own value owner and then restores it.
    shared_inputs: Option<shared_inputs::SharedInputs>,
}

impl FloatProcessorResidency {
    fn shared_bytes(&self) -> usize {
        self.shared_backing.as_ref().map_or(0, |(bytes, _)| *bytes)
    }

    pub(crate) fn release_shared_backing(&mut self) -> bool {
        self.shared_backing
            .take_if(|(_, value)| Arc::strong_count(value) == 1)
            .is_some()
    }

    fn resident_bytes(&self) -> usize {
        self.bytes
            .saturating_add(self.shared_bytes())
            .saturating_add(self.retirement.as_ref().map_or(0, |r| r.charge().bytes))
            .saturating_add(
                self.sequential.as_ref().map_or(0, EffectSequentialRender::retained_image_bytes),
            )
    }

    fn has_resize_headroom(
        &self,
        storage: EffectFloatProcessorStorage,
        (max_instances, max_bytes): (usize, usize),
        available_working_bytes: usize,
    ) -> bool {
        // Count the old owner until destruction completes. Do not displace a
        // sibling or depend on reclaiming its backing to prepare the replacement.
        let (instances, bytes) = self.counts();
        let feedback = crate::EFFECT_PROCESSOR_FEEDBACK_SLOTS
            * std::mem::size_of::<crate::EffectProcessorFeedbackReceipt>();
        instances == 1
            && max_instances >= 2
            && bytes.checked_add(storage.retained_bytes()).is_some_and(|n| n <= max_bytes)
            && self
                .resident_bytes()
                .checked_add(storage.active_peak_bytes())
                .and_then(|n| n.checked_add(feedback))
                .is_some_and(|n| n <= available_working_bytes)
    }

    fn retire_completed_sequence(
        &mut self,
        instance: Box<dyn EffectFloatProcessorInstance>,
        bytes: usize,
        max_instances: usize,
        max_bytes: usize,
    ) {
        self.retire_on_worker(instance, bytes, max_instances, max_bytes, false);
    }

    fn retire_on_worker(
        &mut self,
        instance: Box<dyn EffectFloatProcessorInstance>,
        bytes: usize,
        max_instances: usize,
        max_bytes: usize,
        expired: bool,
    ) {
        let (instances, charged_bytes) = self.counts();
        if instances < max_instances
            && bytes <= max_bytes.saturating_sub(charged_bytes)
            && instance.supports_deferred_retirement()
        {
            if self.retirement.is_none() {
                self.retirement = ProcessorRetirement::start().ok();
            }
            if let Some(retirement) = &self.retirement {
                retirement.submit(instance, bytes, expired);
                return;
            }
        }
        drop(instance);
    }

    pub(crate) fn admit_complete_image_graph(
        &self,
        graph: &crate::CompiledEffectGraph,
        scope: &EffectSequentialRenderScope,
    ) -> std::result::Result<(), crate::EffectExecutionAdmissionError> {
        let envelope = graph.execution_envelope();
        if envelope.requires_continuity_session()
            && let Some(plan) = &self.sequential
        {
            return plan.admit_graph(graph, scope);
        }
        // A resolved auxiliary snapshot (such as a frozen Clean Plate) may
        // discharge its temporal demand without a continuity session; primary
        // temporal kernels still require their ordered schedule.
        graph.admit_single_frame_backend_with_resolved_auxiliary(
            crate::EffectProcessingBackend::Cpu,
            crate::EffectWorkingPrecision::Float32,
        )
    }

    pub(crate) fn admit_interactive_preview_image_graph(
        &self,
        graph: &crate::CompiledEffectGraph,
    ) -> std::result::Result<(), EffectExecutionAdmissionError> {
        if graph.execution_envelope().requires_continuity_session() && self.sequential.is_some() {
            return Err(EffectSequentialRenderError::AlreadyRunning.into());
        }
        graph.admit_interactive_preview_image_graph()
    }

    pub(crate) fn admit_input_image_graph(
        &self,
        graph: &crate::CompiledEffectGraph,
        scope: &EffectSequentialRenderScope,
    ) -> std::result::Result<(), crate::EffectExecutionAdmissionError> {
        self.sequential
            .as_ref()
            .ok_or(crate::EffectExecutionAdmissionError::ContinuitySessionRequired)?
            .admit_input_graph(graph, scope)
    }

    pub(crate) fn clear(&mut self) {
        self.retire_after_stop(EffectProcessorStopReason::Canceled);
    }

    pub(crate) fn retire_after_stop(&mut self, reason: EffectProcessorStopReason) {
        self.release_shared_backing();
        self.entries
            .retain(|(key, _, instance)| key.retains_on_stop(Some(reason), instance.as_ref()));
        self.bytes = self.entries.iter().map(|(_, bytes, _)| bytes).sum();
        self.shared_inputs = None;
        if let Some(sequence) = &mut self.sequential {
            sequence.aborted = true;
            sequence.clear_images();
        }
    }

    pub(crate) fn discard_pending_preparations(&mut self) {
        self.entries.retain(|(_, bytes, instance)| {
            if instance.has_pending_preparation() {
                self.bytes -= *bytes;
                false
            } else {
                true
            }
        });
    }

    pub(crate) fn install_sequential(
        &mut self,
        plan: EffectSequentialRender,
    ) -> std::result::Result<(), EffectSequentialRenderError> {
        if self.sequential.is_some() {
            return Err(EffectSequentialRenderError::AlreadyRunning);
        }
        if !plan.is_empty() {
            self.remove_sequential_instances(&plan);
            self.sequential = Some(plan);
        }
        Ok(())
    }

    pub(crate) fn finish_sequential(
        &mut self,
    ) -> std::result::Result<(), EffectSequentialRenderError> {
        let Some(plan) = self.sequential.take() else {
            return Ok(());
        };
        self.remove_sequential_instances(&plan);
        plan.check_complete()
    }

    pub(crate) fn abort_sequential(&mut self) {
        if let Some(mut plan) = self.sequential.take() {
            self.remove_sequential_instances(&plan);
            plan.aborted = true;
            plan.clear_images();
            self.sequential = Some(plan);
        }
    }

    fn remove_sequential_instances(&mut self, plan: &EffectSequentialRender) {
        self.entries.retain(|(key, bytes, _)| {
            if plan.contains_author_occurrence(key.request.occurrence_id) {
                self.bytes -= *bytes;
                false
            } else {
                true
            }
        });
    }

    pub(crate) fn retire_occurrence_after_stop(
        &mut self,
        occurrence_id: EffectProcessorOccurrenceId,
        reason: EffectProcessorStopReason,
    ) {
        self.entries.retain(|(key, bytes, instance)| {
            let keep = key.request.occurrence_id != occurrence_id
                || key.retains_on_stop(Some(reason), instance.as_ref());
            if !keep {
                self.bytes -= *bytes;
            }
            keep
        });
    }

    pub(crate) fn retire_idle_native_owner(
        &mut self,
        occurrence: EffectProcessorOccurrenceId,
        owner: mondrian_core::EffectProcessorOwnerId,
    ) {
        if let Some(index) = self.entries.iter().position(|(key, _, instance)| {
            key.request.occurrence_id == occurrence
                && !key.is_ordered()
                && instance.native_owner_id() == Some(owner)
        }) {
            self.retire_idle_entry(index);
        }
    }

    fn retire_idle_entry(&mut self, index: usize) {
        let (_, bytes, instance) = self.entries.remove(index).expect("matched idle instance");
        self.bytes -= bytes;
        if let Err(payload) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(instance)))
        {
            release_known_processor_panic(payload);
        }
    }

    fn settled_idle_charge(
        instance: &dyn EffectFloatProcessorInstance,
        charge: usize,
        (resident_before, reusable_before): (usize, usize),
        remaining_working_bytes: usize,
    ) -> Option<usize> {
        if instance.active_peak_resident_bytes() != resident_before {
            return None;
        }
        charge
            .checked_sub(reusable_before)
            .and_then(|fixed| fixed.checked_add(instance.reusable_backing_bytes()))
            .filter(|updated| updated.saturating_sub(charge) <= remaining_working_bytes)
    }

    pub(crate) fn invoke_retained_native_idle<T: EffectFloatProcessorInstance, R>(
        &mut self,
        occurrence: EffectProcessorOccurrenceId,
        owner: mondrian_core::EffectProcessorOwnerId,
        temporary_bytes: usize,
        (available_working_bytes, max_retained_bytes): (usize, usize),
        invoke: impl FnOnce(&mut T, usize) -> Result<Option<R>>,
    ) -> Result<Option<R>> {
        let locate = |bank: &Self| {
            bank.entries.iter().position(|(key, _, instance)| {
                key.request.occurrence_id == occurrence
                    && !key.is_ordered()
                    && instance.native_owner_id() == Some(owner)
                    && (&**instance as &dyn std::any::Any).is::<T>()
            })
        };
        if locate(self).is_none() {
            return Ok(None);
        }
        while self.resident_bytes().saturating_add(temporary_bytes) > available_working_bytes
            && self.release_oldest_idle_backing()
        {}
        // Reclamation may remove another entry before this owner, or retire
        // the requested owner itself. Only the exact surviving owner may run.
        let Some(index) = locate(self) else {
            return Ok(None);
        };
        let remaining = self
            .resident_bytes()
            .checked_add(temporary_bytes)
            .and_then(|peak| available_working_bytes.checked_sub(peak))
            .ok_or_else(|| MondrianError::WorkflowStepFailed {
                step_id: "effect_idle_resource_admission".into(),
                reason: "idle native action exceeds the processor working grant".into(),
            })?;
        let retained_before = self.counts().1;
        let (_, charge, instance) = &mut self.entries[index];
        if !instance.try_resume_retained() {
            self.retire_idle_entry(index);
            return Ok(None);
        }
        let instance = &mut **instance;
        let instance = (instance as &mut dyn std::any::Any)
            .downcast_mut::<T>()
            .expect("matched the concrete provider");
        let backing_before = (
            instance.active_peak_resident_bytes(),
            instance.reusable_backing_bytes(),
        );
        let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            invoke(instance, remaining)
        })) {
            Ok(result) => result,
            Err(payload) => {
                release_known_processor_panic(payload);
                Err(MondrianError::WorkflowStepFailed {
                    step_id: "effect_idle_provider_action".into(),
                    reason: "retained native processor panicked during an idle action".into(),
                })
            }
        };
        let Some(updated_charge) =
            Self::settled_idle_charge(instance, *charge, backing_before, remaining)
        else {
            self.retire_idle_entry(index);
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "effect_idle_provider_action".to_owned(),
                reason: "idle action exceeded its admitted settled storage".into(),
            });
        };
        if result.is_err() {
            self.retire_idle_entry(index);
        } else {
            let growth = updated_charge.saturating_sub(*charge);
            if growth > 0 && retained_before.saturating_add(growth) > max_retained_bytes {
                self.retire_idle_entry(index);
                return Ok(None);
            }
            self.bytes = self.bytes - *charge + updated_charge;
            *charge = updated_charge;
            instance.retained_idle(self.idle_owner_wake.as_ref());
        }
        result
    }

    pub(crate) fn reconcile_gui(
        &mut self,
        (available_working_bytes, max_retained_bytes): (usize, usize),
    ) -> usize {
        let mut retired = 0;
        let count = self.entries.len();
        for _ in 0..count {
            let Some((key, mut bytes, mut instance)) = self.entries.pop_front() else {
                break;
            };
            if key.is_ordered() {
                self.entries.push_back((key, bytes, instance));
                continue;
            }
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if !instance.try_resume_retained() {
                    return Ok((false, None));
                }
                let metadata_bytes = instance.gui_action_storage_bytes();
                if self.resident_bytes().saturating_add(metadata_bytes) > available_working_bytes {
                    let Some(released) = Self::release_idle_backing(instance.as_mut()) else {
                        return Err(MondrianError::WorkflowStepFailed {
                            step_id: "effect_gui_resource_admission".into(),
                            reason: "releasing idle backing retired the processor".into(),
                        });
                    };
                    bytes -= released;
                    self.bytes -= released;
                    while self.resident_bytes().saturating_add(metadata_bytes)
                        > available_working_bytes
                        && self.release_oldest_idle_backing()
                    {}
                }
                let remaining = self
                    .resident_bytes()
                    .checked_add(metadata_bytes)
                    .and_then(|required| available_working_bytes.checked_sub(required))
                    .ok_or_else(|| MondrianError::WorkflowStepFailed {
                        step_id: "effect_gui_resource_admission".to_owned(),
                        reason: "idle GUI action exceeds current processor working grant"
                            .to_owned(),
                    })?;
                let backing_before = (
                    instance.active_peak_resident_bytes(),
                    instance.reusable_backing_bytes(),
                );
                let action = instance.reconcile_gui(remaining)?;
                if let Some(action) = &action {
                    let actual = action
                        .feedback
                        .snapshot
                        .retained_bytes()
                        .saturating_add(
                            std::mem::size_of::<crate::EffectProcessorGuiActionFeedback>(),
                        )
                        .saturating_add(
                            std::mem::size_of::<crate::EffectProcessorGuiActionReceipt>(),
                        );
                    if action.action_serial == 0
                        || action.feedback.owner.0.is_nil()
                        || actual > metadata_bytes
                    {
                        return Err(MondrianError::WorkflowStepFailed {
                            step_id: "effect_gui_metadata_contract".to_owned(),
                            reason: "idle GUI action violated its admitted metadata contract"
                                .to_owned(),
                        });
                    }
                }
                let charge =
                    Self::settled_idle_charge(instance.as_ref(), bytes, backing_before, remaining)
                        .filter(|charge| {
                            let growth = charge.saturating_sub(bytes);
                            growth == 0
                                || self.counts().1.saturating_add(growth) <= max_retained_bytes
                        })
                        .ok_or_else(|| MondrianError::WorkflowStepFailed {
                            step_id: "effect_gui_resource_admission".into(),
                            reason: "idle GUI action exceeded its admitted settled storage".into(),
                        })?;
                self.bytes = self.bytes - bytes + charge;
                bytes = charge;
                Ok((true, action))
            }));
            let (healthy, action) = match result {
                Ok(Ok(result)) => result,
                Ok(Err(_)) => (false, None),
                Err(payload) => {
                    release_known_processor_panic(payload);
                    (false, None)
                }
            };
            if healthy {
                let ResourceKey { request, revision, .. } = key;
                instance.retained_idle(self.idle_owner_wake.as_ref());
                self.entries.push_back((key, bytes, instance));
                if let Some(action) = action
                    && action.action_serial != 0
                    && let Some(presence) = action.presence.upgrade()
                {
                    let receipt = crate::EffectProcessorFeedbackReceipt {
                        preparation: request,
                        provider_revision: revision,
                        retention: EffectProcessorRetention::Retained,
                        frame_output: EffectProcessorFrameOutput::Diagnostic,
                        feedback: action.feedback,
                    };
                    // The instance is already retained by this same bank. No
                    // product callback decides native lifetime or DSP replay.
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        presence.observe_action(crate::EffectProcessorGuiActionReceipt {
                            action_serial: action.action_serial,
                            receipt,
                        })
                    }));
                    if let Err(payload) = result {
                        release_known_processor_panic(payload);
                    }
                }
            } else {
                self.bytes -= bytes;
                retired += 1;
                if let Err(payload) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(instance)))
                {
                    release_known_processor_panic(payload);
                }
            }
        }
        retired
    }

    pub(crate) fn trim(&mut self, max_instances: usize, max_bytes: usize) -> bool {
        if max_instances == 0 {
            self.release_shared_backing();
        }
        loop {
            let (instances, bytes) = self.counts();
            if instances <= max_instances && bytes <= max_bytes {
                return true;
            }
            if instances <= max_instances && self.release_oldest_idle_backing() {
                continue;
            }
            if !self.evict_oldest()
                && !self.retirement.as_ref().is_some_and(ProcessorRetirement::wait_for_release)
            {
                let (instances, bytes) = self.counts();
                return instances <= max_instances && bytes <= max_bytes;
            }
        }
    }

    pub(crate) fn admit_working(
        &mut self,
        budget: usize,
        occupied: usize,
    ) -> std::result::Result<usize, EffectProcessorTransientMemoryRefusal> {
        self.admit_working_with_history(budget, occupied, None)
    }

    pub(crate) fn admit_working_with_history(
        &mut self,
        budget: usize,
        occupied: usize,
        mut keep: Option<&mut usize>,
    ) -> std::result::Result<usize, EffectProcessorTransientMemoryRefusal> {
        let Some(available) = budget.checked_sub(occupied) else {
            return Err(EffectProcessorTransientMemoryRefusal {
                required_bytes: occupied,
                available_bytes: budget,
            });
        };
        loop {
            let resident = self.resident_bytes();
            if resident <= available {
                return Ok(occupied + resident);
            }
            if self.release_oldest_idle_backing() {
                continue;
            }
            if self
                .sequential
                .as_mut()
                .is_some_and(|plan| plan.evict_image(keep.as_deref_mut()))
            {
                continue;
            }
            if !self.evict_oldest()
                && !self.retirement.as_ref().is_some_and(ProcessorRetirement::wait_for_release)
            {
                let resident = self.resident_bytes();
                return if resident <= available {
                    Ok(occupied + resident)
                } else {
                    Err(EffectProcessorTransientMemoryRefusal {
                        required_bytes: occupied.saturating_add(resident),
                        available_bytes: budget,
                    })
                };
            }
        }
    }

    fn evict_oldest(&mut self) -> bool {
        let entry = if self.sequential.is_none() {
            self.entries.pop_front()
        } else {
            self.entries
                .iter()
                .position(|(key, _, _)| !key.is_ordered())
                .and_then(|index| self.entries.remove(index))
        };
        let Some((_, bytes, _)) = entry else {
            return false;
        };
        self.bytes -= bytes;
        true
    }

    fn release_idle_backing(instance: &mut dyn EffectFloatProcessorInstance) -> Option<usize> {
        let before = instance.reusable_backing_bytes();
        if before == 0 {
            return Some(0);
        }
        if !instance.release_idle_reusable_backing() {
            return None;
        }
        Some(before.saturating_sub(instance.reusable_backing_bytes()))
    }

    fn release_oldest_idle_backing(&mut self) -> bool {
        if self.release_shared_backing() {
            return true;
        }
        for index in 0..self.entries.len() {
            let (key, charge, instance) = &mut self.entries[index];
            let released = if key.is_ordered() || instance.try_resume_retained() {
                let released = Self::release_idle_backing(instance.as_mut());
                if released.is_some() && !key.is_ordered() {
                    instance.retained_idle(self.idle_owner_wake.as_ref());
                }
                released
            } else {
                None
            };
            match released {
                Some(0) => {}
                Some(released) => {
                    *charge -= released;
                    self.bytes -= released;
                    return true;
                }
                None => {
                    self.retire_idle_entry(index);
                    return true;
                }
            }
        }
        false
    }

    fn retain_completed(
        &mut self,
        key: ResourceKey,
        retained: usize,
        mut instance: Box<dyn EffectFloatProcessorInstance>,
        max_instances: usize,
        max_bytes: usize,
    ) -> EffectProcessorRetention {
        let retained = retained.saturating_add(instance.active_peak_resident_bytes());
        // Nested dependency work can add optional owners after initial
        // admission. Reapply this invocation's ceiling at its actual commit,
        // while the active instance is still held outside optional entries.
        if max_instances == 0
            || retained > max_bytes
            || !self.trim(max_instances - 1, max_bytes - retained)
        {
            self.trim(max_instances, max_bytes);
            drop(instance);
            return EffectProcessorRetention::Evicted;
        }
        let available = max_bytes - retained - self.counts().1;
        if instance.reusable_backing_bytes() > available
            && Self::release_idle_backing(instance.as_mut()).is_none()
        {
            drop(instance);
            return EffectProcessorRetention::Evicted;
        }
        let extra = instance.reusable_backing_bytes();
        if extra > available {
            // An outstanding loan cannot occupy an uncharged cache entry.
            drop(instance);
            return EffectProcessorRetention::Evicted;
        }
        let charge = retained + extra;
        if !key.is_ordered() {
            instance.retained_idle(self.idle_owner_wake.as_ref());
        }
        self.bytes += charge;
        self.entries.push_back((key, charge, instance));
        EffectProcessorRetention::Retained
    }

    pub(crate) fn counts(&self) -> (usize, usize) {
        let retiring = self
            .retirement
            .as_ref()
            .map_or_else(RetirementCharge::default, ProcessorRetirement::charge);
        (
            self.entries.len() + retiring.instances,
            self.bytes.saturating_add(retiring.bytes).saturating_add(self.shared_bytes()),
        )
    }

    // One admitted processor action borrows this original bank/Control. This
    // scope owns no raster or instance and makes no retention/fault decision;
    // those remain at the caller's admission and completion boundaries.
    #[allow(clippy::too_many_arguments)]
    fn invoke_with_resources<T>(
        &mut self,
        (request, revision): (EffectFloatProcessorPreparation, u64),
        retention_limits: (usize, usize),
        active_bytes: usize,
        available_bytes: usize,
        peak_bytes: usize,
        reusable_backing_grant: usize,
        binary_parameters: Option<&EffectBinaryParameters>,
        gpu_frontier_storage: Option<Arc<dyn std::any::Any + Send + Sync>>,
        control: &mut EffectProcessorControl<'_>,
        run: impl FnOnce(&mut EffectProcessorControl<'_>, &mut EffectProcessorResources<'_>) -> T,
    ) -> (
        T,
        usize,
        Option<EffectProcessorTransientMemoryRefusal>,
        Option<usize>,
        usize,
    ) {
        let parallelism = if control.is_processor_input_call() {
            NonZeroUsize::MIN
        } else {
            control.processor_parallelism()
        };
        let previous_occurrence = control.current_occurrence.replace((request, revision));
        let named = matches!(
            request.input_role,
            EffectFloatProcessorInputRole::NamedImages(_)
        );
        let parent_shared_inputs =
            named.then(|| self.shared_inputs.replace(shared_inputs::SharedInputs::new(control)));
        let shared_input_base_bytes = self
            .shared_inputs
            .as_ref()
            .map_or(0, shared_inputs::SharedInputs::retained_bytes);
        let (outcome, peak_bytes, refused, returned_image_bytes, reusable_backing_grant) = {
            let mut resources = EffectProcessorResources {
                bank: self,
                binary_parameters,
                gpu_frontier_storage,
                retention_limits,
                active_bytes,
                available_bytes,
                peak_bytes,
                refused: None,
                returned_image_bytes: None,
                active_reusable_backing: reusable_backing_grant,
                reusable_backing_grant,
                reclaim_active_backing: None,
                parallelism,
                shared_input_base_bytes,
            };
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if named {
                    control.with_named_processor_call(request.occurrence_id, |control| {
                        run(control, &mut resources)
                    })
                } else {
                    run(control, &mut resources)
                }
            }));
            (
                outcome,
                resources.peak_bytes,
                resources.refused,
                resources.returned_image_bytes,
                resources.reusable_backing_grant,
            )
        };
        if let Some(parent) = parent_shared_inputs {
            self.shared_inputs = parent;
        }
        control.current_occurrence = previous_occurrence;
        // Resume the original unwind only after restoring borrowed capabilities.
        // The existing outer processor isolation retains fault attribution.
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(payload) => std::panic::resume_unwind(payload),
        };
        (
            outcome,
            peak_bytes,
            refused,
            returned_image_bytes,
            reusable_backing_grant,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn process<'a>(
        &mut self,
        factory: &Arc<dyn EffectFloatProcessorFactory>,
        request: EffectFloatProcessorPreparation,
        revision: u64,
        max_instances: usize,
        max_bytes: usize,
        available_working_bytes: usize,
        pixels: &mut crate::EffectFloatFrame,
        params: impl Into<FloatProcessorParameters<'a>>,
        frame_seed: i64,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<usize, FloatProcessorError> {
        self.invoke(
            factory,
            request,
            revision,
            max_instances,
            max_bytes,
            available_working_bytes,
            FloatProcessorAction::Process(pixels),
            FloatProcessorRenderMode::Independent,
            params.into(),
            frame_seed,
            control,
        )
        .map(|(_, peak)| peak)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn query_image_layout<'a>(
        &mut self,
        factory: &Arc<dyn EffectFloatProcessorFactory>,
        request: EffectFloatProcessorPreparation,
        revision: u64,
        max_instances: usize,
        max_bytes: usize,
        available_working_bytes: usize,
        input: Option<crate::EffectFloatImageInput<'_>>,
        sampling: mondrian_core::ImageSampling,
        params: impl Into<FloatProcessorParameters<'a>>,
        frame_seed: i64,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<(crate::EffectFloatImageLayout, usize), FloatProcessorError> {
        let (layout, peak) = self.invoke(
            factory,
            request,
            revision,
            max_instances,
            max_bytes,
            available_working_bytes,
            FloatProcessorAction::ImageLayout { input, sampling },
            FloatProcessorRenderMode::Independent,
            params.into(),
            frame_seed,
            control,
        )?;
        // Only the ImageLayout action can complete this call.
        Ok((
            layout.expect("completed image action returns a value").into_layout(),
            peak,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn produce_image<'a>(
        &mut self,
        factory: &Arc<dyn EffectFloatProcessorFactory>,
        request: EffectFloatProcessorPreparation,
        revision: u64,
        max_instances: usize,
        max_bytes: usize,
        available_working_bytes: usize,
        input: Option<crate::EffectFloatImageInput<'_>>,
        sampling: mondrian_core::ImageSampling,
        region: crate::EffectProcessorInputRegion,
        frontier: Option<crate::EffectGpuFrontierRequest>,
        render_mode: FloatProcessorRenderMode<'_>,
        params: impl Into<FloatProcessorParameters<'a>>,
        frame_seed: i64,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<(FloatProcessorImageResult, usize), FloatProcessorError> {
        let (layout, peak) = self.invoke(
            factory,
            request,
            revision,
            max_instances,
            max_bytes,
            available_working_bytes,
            FloatProcessorAction::ImageOutput { input, sampling, region, frontier },
            render_mode,
            params.into(),
            frame_seed,
            control,
        )?;
        Ok((
            layout.expect("completed image action returns a value"),
            peak,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn invoke(
        &mut self,
        factory: &Arc<dyn EffectFloatProcessorFactory>,
        request: EffectFloatProcessorPreparation,
        revision: u64,
        max_instances: usize,
        max_bytes: usize,
        available_working_bytes: usize,
        mut action: FloatProcessorAction<'_>,
        render_mode: FloatProcessorRenderMode<'_>,
        params: FloatProcessorParameters<'_>,
        frame_seed: i64,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<(Option<FloatProcessorImageResult>, usize), FloatProcessorError> {
        control.check()?;
        if matches!(action, FloatProcessorAction::ImageLayout { .. })
            && !factory.supports_image_layout()
        {
            return Err(FloatProcessorError::ImageLayoutUnavailable);
        }
        if matches!(action, FloatProcessorAction::ImageOutput { .. })
            && !factory.supports_image_output()
        {
            return Err(FloatProcessorError::ImageOutputUnavailable);
        }
        action.validate_request(request)?;
        if factory.occurrence_kind() != request.occurrence_id.kind() {
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "effect_processor_occurrence".to_owned(),
                reason: "processor author identity family does not match its recipe".to_owned(),
            }
            .into());
        }
        let role = factory.input_role();
        let contract = factory.alpha_contract();
        if matches!(role, EffectFloatProcessorInputRole::NamedImages(_))
            && control.named_occurrence_is_active(request.occurrence_id)
        {
            return Err(FloatProcessorError::InputFailed(Box::new(
                crate::EffectExecutionError::ProcessorInputCycle {
                    occurrence_id: request.occurrence_id,
                },
            )));
        }
        let valid = match role {
            EffectFloatProcessorInputRole::SingleImage => contract.is_valid(),
            EffectFloatProcessorInputRole::NoImage => {
                contract.is_valid_source() && contract.admits_source_output(request.format.alpha())
            }
            EffectFloatProcessorInputRole::NamedImages(_) => {
                contract.admits_named_output(request.format.alpha())
                    && control.input_service.is_some()
                    && matches!(&control.input_binding,
                        Some(ProcessorInputBinding::Named(binding)) if binding.admits(request, 0))
            }
        };
        if request.input_role != role || !valid {
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "effect_processor_role".to_owned(),
                reason: "processor role or output declaration does not match its request"
                    .to_owned(),
            }
            .into());
        }
        let output_storage_bound = match &action {
            FloatProcessorAction::Process(pixels)
                if role != EffectFloatProcessorInputRole::SingleImage =>
            {
                Some(pixels.retained_bytes())
            }
            _ => None,
        };
        let interactive_preview =
            matches!(render_mode, FloatProcessorRenderMode::InteractivePreview);
        let sequential = match render_mode {
            FloatProcessorRenderMode::Ordered(frame) => Some(frame),
            _ => None,
        };
        let mode = match render_mode {
            FloatProcessorRenderMode::Independent => ResourceRenderMode::Independent,
            FloatProcessorRenderMode::Ordered(_) => {
                ResourceRenderMode::Ordered(control.sequential_scope().clone())
            }
            FloatProcessorRenderMode::InteractivePreview => {
                ResourceRenderMode::Interactive(control.sequential_scope().clone())
            }
        };
        let parallelism = control.processor_parallelism();
        // Query the same immutable contract on each admission. Storage and
        // preparation must agree before a resident owner can be matched.
        let sizing = EffectFloatProcessorSizing {
            occurrence_id: request.occurrence_id,
            width: request.width,
            height: request.height,
            parallelism,
            alpha_formats: match role {
                EffectFloatProcessorInputRole::SingleImage => contract.inputs(),
                EffectFloatProcessorInputRole::NoImage => contract.source_outputs(),
                EffectFloatProcessorInputRole::NamedImages(_) => contract.source_outputs(),
            },
        };
        let image_storage = if matches!(render_mode, FloatProcessorRenderMode::Independent)
            && action.admits_image_owner()
        {
            factory.image_storage(sizing)?
        } else {
            None
        };
        let independent_image_owner = image_storage.is_some();
        let preparation_device = match action {
            FloatProcessorAction::ImageOutput { frontier: Some(frontier), .. }
                if matches!(render_mode, FloatProcessorRenderMode::Independent) =>
            {
                factory.gpu_frontier_preparation_device(frontier.device())
            }
            _ => None,
        };
        let key = ResourceKey {
            request,
            revision,
            mode,
            parallelism,
            independent_image_owner,
            preparation_device,
        };
        let occurrence_id = request.occurrence_id;
        if interactive_preview && self.sequential.is_some() {
            return Err(EffectSequentialRenderError::AlreadyRunning.into());
        }
        if let Some(frame) = sequential {
            let plan = self
                .sequential
                .as_ref()
                .ok_or(EffectSequentialRenderError::Action { occurrence_id })?;
            plan.check(frame, control.sequential_scope())?;
            if frame.frame != frame.range.first()
                && !self.entries.iter().any(|entry| entry.0 == key)
            {
                return Err(EffectSequentialRenderError::BindingChanged { occurrence_id }.into());
            }
        } else if self
            .sequential
            .as_ref()
            .is_some_and(|plan| plan.contains_author_occurrence(occurrence_id))
        {
            return Err(EffectSequentialRenderError::Action { occurrence_id }.into());
        }
        self.trim(max_instances, max_bytes);
        // Incompatible preparation retires this occurrence's obsolete worker.
        let mut index = 0;
        while index < self.entries.len() {
            if self.entries[index].0.request.occurrence_id == request.occurrence_id
                && self.entries[index].0.scope() == key.scope()
                && self.entries[index].0 != key
            {
                // Preparing a larger Viewer image may overlap destruction of a
                // lone, quiescent owner. When reducing resolution under load,
                // reclaim the larger owner first, as for other binding changes.
                let defer = control.owns_native_viewer_actions()
                    && !control.is_processor_input_call()
                    && self.sequential.is_none()
                    && key.is_cpu_image_growth_of(&self.entries[index].0)
                    && factory.permits_independent_cpu_owners()
                    && self.entries[index].2.allows_resize_retirement()
                    && image_storage.is_some_and(|storage| {
                        self.has_resize_headroom(
                            storage,
                            (max_instances, max_bytes),
                            available_working_bytes,
                        )
                    });
                if let Some((_, bytes, instance)) = self.entries.remove(index) {
                    self.bytes -= bytes;
                    if defer {
                        self.retire_on_worker(instance, bytes, max_instances, max_bytes, false);
                    }
                }
            } else {
                index += 1;
            }
        }
        let storage = match (image_storage, sequential) {
            (Some(storage), _) => storage,
            (None, Some(_)) => factory.sequential_storage(sizing)?,
            (None, None) => factory.storage(sizing)?,
        };
        control.check()?;
        let active = storage.active_peak_bytes();
        let retained = storage.retained_bytes();
        if active > available_working_bytes {
            // No prepare/DSP ran. An existing valid idle owner may remain only
            // under both its optional ceiling and the current working grant.
            let _ = self.admit_working(available_working_bytes, 0);
            return Err(FloatProcessorError::Budget {
                required_bytes: active,
                budget_bytes: available_working_bytes,
            });
        }
        let cached = self
            .entries
            .iter()
            .position(|entry| entry.0 == key)
            .and_then(|index| self.entries.remove(index));
        let mut cached_instance = if let Some((_, charge, mut instance)) = cached {
            self.bytes -= charge;
            if retained
                .checked_add(instance.active_peak_resident_bytes())
                .and_then(|bytes| bytes.checked_add(instance.reusable_backing_bytes()))
                != Some(charge)
            {
                return Err(MondrianError::WorkflowStepFailed {
                    step_id: "effect_processor_storage".to_owned(),
                    reason: "immutable provider changed its retained storage declaration"
                        .to_owned(),
                }
                .into());
            }
            instance.try_resume_retained().then_some(instance)
        } else {
            None
        };
        self.admit_working(available_working_bytes, active).map_err(|refusal| {
            FloatProcessorError::Budget {
                required_bytes: refusal.required_bytes,
                budget_bytes: refusal.available_bytes,
            }
        })?;
        // Ordered owners need an actual between-frame slot until the last call.
        // An optional owner may run even when pinned siblings fill its cache.
        let needs_slot = sequential.is_some_and(|frame| frame.frame != frame.range.last());
        // Continuity already has a hard working-set admission above. Its
        // required backing cannot depend on the optional reuse byte ceiling.
        let residency_bytes = if needs_slot {
            available_working_bytes
        } else {
            max_bytes
        };
        let retain = max_instances > 0
            && retained <= residency_bytes
            && self.trim(max_instances - 1, residency_bytes - retained);
        if needs_slot && !retain {
            return Err(EffectSequentialRenderError::Residency { occurrence_id }.into());
        }
        let retain_after_refusal = |bank: &mut Self, instance| {
            if sequential.is_some() {
                drop(instance);
                EffectProcessorRetention::Evicted
            } else {
                bank.retain_completed(key.clone(), retained, instance, max_instances, max_bytes)
            }
        };
        let retain_idle_after_stop =
            |bank: &mut Self, stop, instance: Box<dyn EffectFloatProcessorInstance>| {
                if key.retains_on_stop(stop, instance.as_ref()) {
                    retain_after_refusal(bank, instance);
                }
            };
        let feedback_bound = factory.feedback_budget_bytes();
        if feedback_bound > active {
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "effect_processor_feedback".to_owned(),
                reason: "feedback bound exceeds admitted processor charge".to_owned(),
            }
            .into());
        }
        if feedback_bound != 0 && control.feedback.len() == crate::EFFECT_PROCESSOR_FEEDBACK_SLOTS {
            return Err(FloatProcessorError::FeedbackCapacity {
                limit: crate::EFFECT_PROCESSOR_FEEDBACK_SLOTS,
            });
        }
        // Zero-feedback providers retain their original small-grant path.
        // Native/feedback providers acquire every observer slot before prepare
        // or DSP; resource refusal uses this same bank's real retention policy.
        let feedback_growth = if feedback_bound != 0 {
            let prior_bytes = control.feedback.capacity()
                * std::mem::size_of::<crate::EffectProcessorFeedbackReceipt>();
            // Checkout has already removed the idle owner from the bank.
            // Neither feedback checkpoint has invoked it or advanced its serial.
            let mut check = |control: &mut EffectProcessorControl<'_>| {
                control.check().inspect_err(|_| {
                    if let Some(instance) = cached_instance.take() {
                        retain_idle_after_stop(self, control.stop_reason(), instance);
                    }
                })
            };
            check(control)?;
            let reserved = control.reserve_feedback();
            check(control)?; // Scheduler stop wins over a resource refusal.
            if let Err(refusal) = reserved {
                let retention = match cached_instance {
                    Some(instance) => retain_after_refusal(self, instance),
                    None => EffectProcessorRetention::Evicted,
                };
                return Err(FloatProcessorError::HostResourceRefused(
                    EffectProcessorHostResourceRefusalReceipt {
                        preparation: request,
                        provider_revision: revision,
                        retention,
                        refusal,
                    },
                ));
            }
            control.feedback.capacity()
                * std::mem::size_of::<crate::EffectProcessorFeedbackReceipt>()
                - prior_bytes
        } else {
            0
        };
        if self.resident_bytes().saturating_add(active).saturating_add(feedback_growth)
            > available_working_bytes
        {
            self.release_shared_backing();
        }
        let base_peak = self
            .resident_bytes()
            .checked_add(active)
            .and_then(|bytes| bytes.checked_add(feedback_growth))
            .ok_or(FloatProcessorError::Budget {
                required_bytes: usize::MAX,
                budget_bytes: available_working_bytes,
            })?;
        if base_peak > available_working_bytes {
            return Err(FloatProcessorError::Budget {
                required_bytes: base_peak,
                budget_bytes: available_working_bytes,
            });
        }
        let available_backing = available_working_bytes - base_peak;
        if let Some(instance) = cached_instance.as_mut()
            && instance.reusable_backing_bytes() > available_backing
            && Self::release_idle_backing(instance.as_mut()).is_none()
        {
            drop(cached_instance.take());
            if sequential.is_some() {
                return Err(EffectSequentialRenderError::Residency { occurrence_id }.into());
            }
        }
        let extra =
            cached_instance.as_ref().map_or(0, |instance| instance.reusable_backing_bytes());
        if extra > available_backing {
            return Err(FloatProcessorError::Budget {
                required_bytes: base_peak.saturating_add(extra),
                budget_bytes: available_working_bytes,
            });
        }
        let active = active + extra;
        let peak_bytes = base_peak + extra;
        // Eviction precedes native allocation. Resident siblings and this active
        // instance share the caller's exact remaining working grant.
        let mut instance = match (cached_instance, render_mode) {
            (Some(instance), _) => instance,
            (None, FloatProcessorRenderMode::Ordered(frame)) => {
                factory.prepare_sequential(request, frame.range, control)?
            }
            (None, FloatProcessorRenderMode::InteractivePreview) => {
                factory.prepare_interactive_preview(request, control)?
            }
            (None, FloatProcessorRenderMode::Independent) => {
                if let Some(device) = key.preparation_device {
                    factory.prepare_gpu_frontier(
                        request,
                        device,
                        key.independent_image_owner,
                        control,
                    )?
                } else if key.independent_image_owner {
                    factory.prepare_image(request, control)?
                } else {
                    factory.prepare(request, control)?
                }
            }
        };
        if instance.reusable_backing_bytes() != extra
            || instance.active_peak_resident_bytes() > storage.active_peak_bytes() - retained
        {
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "effect_processor_storage".into(),
                reason: "prepared processor does not match its reusable backing grant".into(),
            }
            .into());
        }
        let extent = match &action {
            FloatProcessorAction::Process(pixels) => Some(pixels.extent()),
            FloatProcessorAction::ImageLayout { .. } | FloatProcessorAction::ImageOutput { .. } => {
                None
            }
        };
        let format = request.format;
        let sampling = action.sampling();
        if let Err(error) = control.check() {
            retain_idle_after_stop(self, control.stop_reason(), instance);
            return Err(error.into());
        }
        let starting_sequence = instance.idle_reuse_sequence();
        // Check before handing over any input or beginning native work.
        // A nested call belongs to an already-running parent transaction.
        if let (Some(start), Some(end)) = (control.start_deadline, control.deadline())
            && !control.is_processor_input_call()
            && key.mode == ResourceRenderMode::Independent
            && starting_sequence.is_some_and(|serial| serial != 0)
            && !matches!(&action, FloatProcessorAction::ImageLayout { .. })
            && let Some(cost) = instance.take_non_resumable_work_duration()
        {
            let now = std::time::Instant::now();
            if now >= start && cost > end.saturating_duration_since(now) {
                let stop = control
                    .checkpoint()
                    .err()
                    .unwrap_or(EffectProcessorStopReason::DeadlineExpired);
                control.stopped = Some(stop);
                retain_idle_after_stop(self, Some(stop), instance);
                return Err(MondrianError::Cancelled.into());
            }
        }
        let static_active = active + feedback_growth;
        let FloatProcessorParameters { json: params, binary } = params;
        let gpu_frontier_storage = match action {
            FloatProcessorAction::ImageOutput { frontier: Some(target), .. } => {
                control.gpu_frontier_storage(target.device())
            }
            _ => None,
        };
        let (outcome, peak_bytes, refused, returned_image_bytes, reusable_backing_grant) = self
            .invoke_with_resources(
                (request, revision),
                (max_instances, max_bytes),
                static_active,
                available_working_bytes,
                peak_bytes,
                extra,
                binary,
                gpu_frontier_storage,
                control,
                |control, resources| match &mut action {
                    FloatProcessorAction::Process(pixels) => instance
                        .process(pixels, params, frame_seed, control, resources)
                        .map(|feedback| (None, feedback)),
                    FloatProcessorAction::ImageLayout { input, sampling } => instance
                        .query_image_layout(
                            request, *input, *sampling, params, frame_seed, control, resources,
                        )
                        .map(|(layout, feedback)| {
                            (Some(FloatProcessorImageResult::Layout(layout)), feedback)
                        }),
                    FloatProcessorAction::ImageOutput {
                        input,
                        sampling,
                        frontier: Some(target),
                        ..
                    } => instance
                        .produce_gpu_frontier(
                            request, *input, *sampling, *target, params, frame_seed, control,
                            resources,
                        )
                        .map(|(output, feedback)| {
                            let output = match output {
                                crate::EffectGpuFrontierOutput::Cpu(image) => {
                                    FloatProcessorImageResult::Output(image)
                                }
                                crate::EffectGpuFrontierOutput::Device(frame) => {
                                    FloatProcessorImageResult::Device(frame)
                                }
                            };
                            (Some(output), feedback)
                        }),
                    FloatProcessorAction::ImageOutput {
                        input,
                        sampling,
                        region,
                        frontier: None,
                    } => instance
                        .produce_image(
                            request, *input, *sampling, *region, params, frame_seed, control,
                            resources,
                        )
                        .map(|(image, feedback)| {
                            (Some(FloatProcessorImageResult::Output(image)), feedback)
                        }),
                },
            );
        if instance.active_peak_resident_bytes() > storage.active_peak_bytes() - retained {
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "effect_processor_storage".to_owned(),
                reason: "processor retained payload beyond the admitted active peak".into(),
            }
            .into());
        }
        if instance.reusable_backing_bytes() > reusable_backing_grant {
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "effect_processor_storage".to_owned(),
                reason: "processor retained reusable backing beyond the admitted grant".to_owned(),
            }
            .into());
        }
        // This same resource bank is the sole authority for every recoverable
        // disposition. No author/UI/native adapter keeps another instance.
        if let Err(error) = control.check() {
            let stop = control.stop_reason();
            if outcome.is_err()
                && starting_sequence.zip(instance.idle_reuse_sequence()).is_some_and(
                    |(start, idle)| {
                        idle == start
                            || (matches!(
                                stop,
                                Some(
                                    EffectProcessorStopReason::DeadlineExpired
                                        | EffectProcessorStopReason::FrameReplaced
                                )
                            ) && start.checked_add(1) == Some(idle)
                                && instance.settled_frame_stop_reuse_sequence() == Some(idle))
                    },
                )
            {
                retain_idle_after_stop(self, stop, instance);
            } else if outcome.is_err()
                && key.mode == ResourceRenderMode::Independent
                && !control.is_processor_input_call()
                && let Some(
                    reason @ (EffectProcessorStopReason::DeadlineExpired
                    | EffectProcessorStopReason::FrameReplaced),
                ) = stop
                && let Some(bytes) = instance
                    .stopped_retirement_backing(reason)
                    .and_then(|backing| active.checked_add(backing))
                && bytes <= available_working_bytes.saturating_sub(self.resident_bytes())
            {
                self.retire_on_worker(instance, bytes, max_instances, max_bytes, true);
            }
            return Err(error.into());
        }
        // This invocation already charged this actual output allocation beside
        // the provider's active peak. Check before every disposition that could
        // retain the instance or publish feedback, including claimed refusals.
        if let FloatProcessorAction::Process(pixels) = &action
            && output_storage_bound.is_some_and(|bound| pixels.retained_bytes() > bound)
        {
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "effect_processor_output_storage".to_owned(),
                reason: "source output storage exceeds the admitted staging allocation".to_owned(),
            }
            .into());
        }
        let bind = |feedback: crate::EffectProcessorFeedback, retention, frame_output| {
            crate::EffectProcessorFeedbackReceipt {
                preparation: request,
                provider_revision: revision,
                retention,
                frame_output,
                feedback,
            }
        };
        let output_bytes = match &outcome {
            Ok((Some(FloatProcessorImageResult::Output(image)), _)) => image.retained_bytes(),
            Ok((Some(FloatProcessorImageResult::Device(frame)), _)) => frame.retained_bytes(),
            _ => 0,
        };
        if output_bytes > returned_image_bytes.unwrap_or(0) {
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "effect_processor_image_output_storage".into(),
                reason: "returned image exceeds its explicit original-bank output grant".into(),
            }
            .into());
        }
        let (layout, feedback) = match outcome {
            Ok(value) => value,
            Err(EffectProcessorInvocationError::InteractiveFrameUnavailable) => {
                if interactive_preview {
                    return Err(FloatProcessorError::InteractiveFrameUnavailable);
                }
                return Err(MondrianError::WorkflowStepFailed {
                    step_id: "effect_processor_interactive_preview".into(),
                    reason: "interactive refusal outside interactive execution".into(),
                }
                .into());
            }
            Err(EffectProcessorInvocationError::PreflightInputFailed(error)) => {
                retain_after_refusal(self, instance);
                // Attribution and residency are separate. Preserve the original
                // source error without quarantining this healthy occurrence.
                return Err(FloatProcessorError::InputFailed(error));
            }
            Err(EffectProcessorInvocationError::InputFailed(error)) => {
                // The interrupted instance cannot be retained or replayed.
                // Preserve the upstream error rather than quarantining it as
                // a failure of this parent occurrence.
                return Err(FloatProcessorError::InputFailed(error));
            }
            Err(EffectProcessorInvocationError::Failed(error)) => return Err(error.into()),
            Err(EffectProcessorInvocationError::PreflightResourceRefused { refusal, feedback }) => {
                if feedback.as_ref().is_some_and(|value| {
                    value.snapshot.is_blocked() || value.snapshot.retained_bytes() > feedback_bound
                }) {
                    return Err(MondrianError::WorkflowStepFailed {
                        step_id: "effect_processor_preflight_resource".into(),
                        reason: "preflight storage refusal returned invalid feedback".into(),
                    }
                    .into());
                }
                let retention = retain_after_refusal(self, instance);
                if let Some(feedback) = feedback {
                    control.feedback.push(bind(
                        *feedback,
                        retention,
                        EffectProcessorFrameOutput::Diagnostic,
                    ));
                }
                return Err(FloatProcessorError::PreflightResourceRefused(
                    EffectProcessorHostResourceRefusalReceipt {
                        preparation: request,
                        provider_revision: revision,
                        retention,
                        refusal,
                    },
                ));
            }
            Err(EffectProcessorInvocationError::PreflightBudgetRefused { refusal, feedback }) => {
                if refused != Some(refusal)
                    || feedback.as_ref().is_some_and(|value| {
                        value.snapshot.is_blocked()
                            || value.snapshot.retained_bytes() > feedback_bound
                    })
                {
                    return Err(MondrianError::WorkflowStepFailed {
                        step_id: "effect_processor_preflight_budget".to_owned(),
                        reason: "preflight refusal does not match its resource-bank decision"
                            .to_owned(),
                    }
                    .into());
                }
                let retention = retain_after_refusal(self, instance);
                if let Some(feedback) = feedback {
                    control.feedback.push(bind(
                        *feedback,
                        retention,
                        EffectProcessorFrameOutput::Diagnostic,
                    ));
                }
                return Err(FloatProcessorError::Budget {
                    // The remaining grant already excludes active work and
                    // pinned residents. Report both sides in the caller's grant.
                    required_bytes: available_working_bytes
                        .saturating_sub(refusal.available_bytes)
                        .saturating_add(refusal.required_bytes),
                    budget_bytes: available_working_bytes,
                });
            }
            Err(EffectProcessorInvocationError::RenderBudgetRefused(refusal)) => {
                if refused != Some(refusal) {
                    return Err(MondrianError::WorkflowStepFailed {
                        step_id: "effect_processor_render_budget".into(),
                        reason: "render refusal does not match its resource-bank decision".into(),
                    }
                    .into());
                }
                return Err(FloatProcessorError::Budget {
                    required_bytes: available_working_bytes
                        .saturating_sub(refusal.available_bytes)
                        .saturating_add(refusal.required_bytes),
                    budget_bytes: available_working_bytes,
                });
            }
            Err(EffectProcessorInvocationError::HostResourceRefused(refusal)) => {
                let retention = retain_after_refusal(self, instance);
                return Err(FloatProcessorError::HostResourceRefused(
                    EffectProcessorHostResourceRefusalReceipt {
                        preparation: request,
                        provider_revision: revision,
                        retention,
                        refusal,
                    },
                ));
            }
            Err(EffectProcessorInvocationError::ExclusiveInstanceInUse { class_origin }) => {
                drop(instance);
                return Err(FloatProcessorError::HostResourceRefused(
                    EffectProcessorHostResourceRefusalReceipt {
                        preparation: request,
                        provider_revision: revision,
                        retention: EffectProcessorRetention::Evicted,
                        refusal: EffectProcessorHostResourceRefusal::ExclusiveInstanceInUse {
                            class_origin,
                        },
                    },
                ));
            }
            Err(EffectProcessorInvocationError::UserBlocked(feedback)) => {
                if !feedback.snapshot.is_blocked()
                    || feedback.snapshot.retained_bytes() > feedback_bound
                {
                    return Err(MondrianError::WorkflowStepFailed {
                        step_id: "effect_processor_feedback".to_owned(),
                        reason: "processor reported an invalid blocked disposition".to_owned(),
                    }
                    .into());
                }
                let retention = retain_after_refusal(self, instance);
                return Err(FloatProcessorError::UserBlocked(std::sync::Arc::new(bind(
                    *feedback,
                    retention,
                    EffectProcessorFrameOutput::Diagnostic,
                ))));
            }
        };
        if feedback.as_ref().is_some_and(|value| {
            value.snapshot.is_blocked() || value.snapshot.retained_bytes() > feedback_bound
        }) {
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "effect_processor_feedback".to_owned(),
                reason: "processor output feedback violates its admitted disposition or byte bound"
                    .to_owned(),
            }
            .into());
        }
        match &action {
            FloatProcessorAction::Process(pixels) => validate_completed_processor_frame(
                pixels,
                extent.expect("process has its original extent"),
                format,
                sampling,
                contract,
                role,
                control,
            )?,
            FloatProcessorAction::ImageLayout { .. } | FloatProcessorAction::ImageOutput { .. } => {
                let value = layout.as_ref().expect("completed image action returns a value");
                let layout = value.layout();
                validate_completed_processor_image_format(
                    layout.format(),
                    layout.sampling(),
                    format,
                    sampling,
                    contract,
                    role,
                )?;
                if let FloatProcessorImageResult::Device(frame) = value {
                    let requested = matches!(&action,
                        FloatProcessorAction::ImageOutput { region: crate::EffectProcessorInputRegion::FullFrame,
                            frontier: Some(request), .. } if *request == frame.request());
                    let extent = frame.request().extent();
                    let minimum_bytes = (extent.width() as usize)
                        .checked_mul(extent.height() as usize)
                        .and_then(|pixels| pixels.checked_mul(std::mem::size_of::<[f32; 4]>()));
                    if !requested
                        || layout.raster() != Some((extent, [0, 0]))
                        || frame.retained_bytes() > frame.request().max_retained_bytes()
                        || !frame.request().transfer().source_format().admits(layout.format())
                        || !minimum_bytes.is_some_and(|minimum| minimum <= frame.retained_bytes())
                    {
                        return Err(MondrianError::WorkflowStepFailed {
                            step_id: "effect_processor_image_output".into(),
                            reason:
                                "provider device frame disagrees with its exclusive graph transfer"
                                    .into(),
                        }
                        .into());
                    }
                }
                if let FloatProcessorImageResult::Output(image) = value {
                    if let crate::EffectFloatImageOutput::Region(region) = image
                        && !matches!(&action, FloatProcessorAction::ImageOutput { region: requested, .. }
                            if *requested != crate::EffectProcessorInputRegion::FullFrame && region.matches(*requested))
                    {
                        return Err(MondrianError::WorkflowStepFailed {
                            step_id: "effect_processor_image_output".into(),
                            reason: "returned regional pixels differ from the requested coverage"
                                .into(),
                        }
                        .into());
                    }
                    if let Some(frame) = image.frame() {
                        frame.view().validate_controlled(&mut || {
                            control.check().map_err(FloatProcessorError::from)
                        })?;
                    }
                }
            }
        }
        let retention = if sequential.is_some() && !needs_slot {
            let _ = Self::release_idle_backing(instance.as_mut());
            if control.retire_completed_sequence_off_thread && !control.is_processor_input_call() {
                if let Some(charge) = retained
                    .checked_add(instance.active_peak_resident_bytes())
                    .and_then(|bytes| bytes.checked_add(instance.reusable_backing_bytes()))
                {
                    self.retire_completed_sequence(instance, charge, max_instances, max_bytes);
                }
            } else {
                drop(instance);
            }
            EffectProcessorRetention::Evicted
        } else {
            self.retain_completed(key, retained, instance, max_instances, residency_bytes)
        };
        if needs_slot && retention != EffectProcessorRetention::Retained {
            return Err(EffectSequentialRenderError::Residency { occurrence_id }.into());
        }
        if let Some(frame) = sequential {
            self.sequential
                .as_mut()
                .expect("ordered invocation has a plan")
                .advance(frame, control.sequential_scope());
        }
        if let Some(feedback) = feedback {
            let frame_output = if control.is_processor_input_call()
                || matches!(action, FloatProcessorAction::ImageLayout { .. })
            {
                EffectProcessorFrameOutput::Diagnostic
            } else if matches!(layout, Some(FloatProcessorImageResult::Device(_))) {
                EffectProcessorFrameOutput::PendingDevice
            } else {
                EffectProcessorFrameOutput::Raster
            };
            control.feedback.push(bind(feedback, retention, frame_output));
        }
        Ok((layout, peak_bytes))
    }
}

#[cfg(test)]
#[path = "processor_input_tests.rs"]
mod input_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::*;
    use mondrian_core::{automation::PropertyBag, TimelineTime, WorkingColorSpace};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[test]
    fn renderer_storage_is_borrowed_only_by_the_selected_processor_invocation() {
        let pixels = coverage_frame(1, 1, vec![[0.125, 0.5, 0.75, 1.0]]);
        let request = resource_request(&pixels);
        let device = EffectGpuFrameDevice::Metal(std::num::NonZeroU64::MIN);
        let other = EffectGpuFrameDevice::Metal(std::num::NonZeroU64::new(2).unwrap());
        let renderer_storage = Arc::new(String::from("renderer storage authority"));
        let mut control = EffectProcessorControl::uncancelled();
        control.bind_gpu_frontier_storage(device, renderer_storage.len(), renderer_storage.clone());
        assert!(control.gpu_frontier_storage(other).is_none());

        let storage = control.gpu_frontier_storage(device);
        let mut bank = FloatProcessorResidency::default();
        bank.invoke_with_resources(
            (request, 1),
            (0, 0),
            0,
            0,
            0,
            0,
            None,
            storage,
            &mut control,
            |control, resources| {
                assert!(Arc::ptr_eq(
                    &resources.gpu_frontier_storage::<String>().unwrap(),
                    &renderer_storage,
                ));
                assert!(control.gpu_frontier_storage(device).is_none());
            },
        );
        assert!(control.gpu_frontier_storage(device).is_some());
    }

    #[test]
    fn borrowed_processor_input_uses_one_lane_without_changing_instance_capacity() {
        let frame = EffectFloatProcessorPreparation {
            occurrence_id: EffectId::new().into(),
            width: 1,
            height: 1,
            project_geometry: None,
            input_role: EffectFloatProcessorInputRole::SingleImage,
            format: EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightFloat,
            ),
        };
        let capacity = NonZeroUsize::new(4).unwrap();
        let mut bank = FloatProcessorResidency::default();
        let mut control = EffectProcessorControl::uncancelled();
        control.with_processor_parallelism(capacity, |control| {
            bank.invoke_with_resources(
                (frame, 1),
                (0, 0),
                0,
                0,
                0,
                0,
                None,
                None,
                control,
                |control, parent| {
                    assert_eq!(parent.parallelism(), capacity);
                    let nested = EffectFloatProcessorPreparation {
                        occurrence_id: EffectId::new().into(),
                        ..frame
                    };
                    parent.bank.invoke_with_resources(
                        (nested, 1),
                        (0, 0),
                        0,
                        0,
                        0,
                        0,
                        None,
                        None,
                        control,
                        |control, child| {
                            assert_eq!(control.processor_parallelism(), capacity);
                            assert_eq!(child.parallelism(), NonZeroUsize::MIN);
                        },
                    );
                    assert_eq!(parent.parallelism(), capacity);
                },
            );
        });
        assert_eq!(control.processor_parallelism(), NonZeroUsize::MIN);
    }

    #[test]
    fn only_raster_growth_can_overlap_independent_image_retirement() {
        let original = ResourceKey {
            request: resource_request(&coverage_frame(1, 1, vec![[0.0; 4]])),
            revision: 2,
            mode: ResourceRenderMode::Independent,
            parallelism: NonZeroUsize::MIN,
            independent_image_owner: true,
            preparation_device: None,
        };
        let mut changed = original.clone();
        assert!(!changed.is_cpu_image_growth_of(&original));
        changed.request.width = 2;
        assert!(changed.is_cpu_image_growth_of(&original));
        assert!(!original.is_cpu_image_growth_of(&changed));
        let mut taller = original.clone();
        taller.request.height = 2;
        assert!(!taller.is_cpu_image_growth_of(&changed));
        assert!(!changed.is_cpu_image_growth_of(&taller));
        changed.request.height = 2;
        assert!(changed.is_cpu_image_growth_of(&original));
        changed.revision += 1;
        assert!(!changed.is_cpu_image_growth_of(&original));
        changed.revision = original.revision;
        changed.independent_image_owner = false;
        assert!(!changed.is_cpu_image_growth_of(&original));
        changed.independent_image_owner = true;
        changed.mode = ResourceRenderMode::Ordered(EffectSequentialRenderScope::ROOT);
        assert!(!changed.is_cpu_image_growth_of(&original));
    }

    #[test]
    fn retired_processor_is_charged_until_owner_destruction_finishes() {
        assert_retirement_charge(false);
        assert_retirement_charge(true);
    }

    fn assert_retirement_charge(expired: bool) {
        #[derive(Debug)]
        struct BlockingDrop {
            started: mpsc::Sender<(thread::ThreadId, bool)>,
            release: mpsc::Receiver<()>,
            settled_expiry: bool,
        }
        impl EffectFloatProcessorInstance for BlockingDrop {
            fn supports_deferred_retirement(&self) -> bool {
                true
            }

            fn settle_stopped_invocation(&mut self) {
                self.settled_expiry = true;
            }

            fn process(
                &mut self,
                _: &mut crate::EffectFloatFrame,
                _: &serde_json::Value,
                _: i64,
                _: &mut EffectProcessorControl<'_>,
                _: &mut EffectProcessorResources<'_>,
            ) -> std::result::Result<
                Option<crate::EffectProcessorFeedback>,
                EffectProcessorInvocationError,
            > {
                unreachable!("a retired owner cannot process another frame")
            }
        }
        impl Drop for BlockingDrop {
            fn drop(&mut self) {
                let _ = self.started.send((thread::current().id(), self.settled_expiry));
                let _ = self.release.recv_timeout(std::time::Duration::from_secs(5));
            }
        }

        let caller = thread::current().id();
        let (started, entry) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let mut bank = FloatProcessorResidency::default();
        // Declare after the bank so even a failed assertion releases the
        // fixture before the bank joins its retirement worker.
        let release_gate = release;
        let bytes = 256;
        bank.retire_on_worker(
            Box::new(BlockingDrop { started, release: gate, settled_expiry: false }),
            bytes,
            1,
            bytes,
            expired,
        );
        let (worker, settled_expiry) =
            entry.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert_ne!(worker, caller);
        assert_eq!(settled_expiry, expired);
        assert_eq!(bank.counts(), (1, bytes));
        let storage = EffectFloatProcessorStorage::new(bytes, bytes / 2).unwrap();
        let retained = bytes + storage.retained_bytes();
        let working = bytes * 2
            + crate::EFFECT_PROCESSOR_FEEDBACK_SLOTS
                * std::mem::size_of::<crate::EffectProcessorFeedbackReceipt>();
        assert!(bank.has_resize_headroom(storage, (2, retained), working));
        assert!(!bank.has_resize_headroom(storage, (1, retained), working));
        assert!(!bank.has_resize_headroom(storage, (2, retained - 1), working));
        assert!(!bank.has_resize_headroom(storage, (2, retained), working - 1));
        assert_eq!(bank.admit_working(bytes * 2, bytes), Ok(bytes * 2));
        if expired {
            assert!(bank.admit_working(bytes, bytes).is_err());
        }
        release_gate.send(()).unwrap();
        if !expired {
            assert!(bank.trim(0, 0));
            assert_eq!(bank.counts(), (0, 0));
        }
    }

    fn coverage_frame(width: u32, height: u32, pixels: Vec<[f32; 4]>) -> crate::EffectFloatFrame {
        crate::EffectFloatFrame::from_pixels(
            crate::EffectFrameExtent::new(width, height),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            pixels,
        )
        .expect("complete normalized fixture")
    }

    #[test]
    fn staged_bank_scope_restores_parent_on_nested_success_refusal_panic_and_cancel() {
        #[derive(Debug)]
        struct StagedProgress {
            thread: std::thread::ThreadId,
            receipts: std::sync::Mutex<Vec<crate::EffectProcessorProgressReceipt>>,
        }
        impl crate::EffectProcessorObserver for StagedProgress {
            fn maximum_storage_bytes(&self) -> usize {
                2 * crate::EffectProcessorProgressReceipt::maximum_retained_bytes()
            }
            fn question_service(&self) -> Option<&dyn crate::EffectProcessorQuestionService> {
                None
            }
            fn observe(&self, receipt: &crate::EffectProcessorProgressReceipt) {
                assert_eq!(std::thread::current().id(), self.thread);
                let mut receipts = self.receipts.lock().unwrap();
                assert!(receipts.len() < 2);
                receipts.push(receipt.clone());
            }
        }
        for mode in ["success", "refusal", "panic", "cancel"] {
            let token = mondrian_core::ExecutionCancellationToken::new();
            let factory = Arc::new(ProbeFactory {
                cancellation: (mode == "cancel").then(|| token.clone()),
                ..ProbeFactory::default()
            });
            let recipe: Arc<dyn EffectFloatProcessorFactory> = factory.clone();
            let mut pixels = coverage_frame(1, 1, vec![[0.125, 0.25, 0.5, 1.0]]);
            let original = pixels.clone();
            let request = EffectFloatProcessorPreparation {
                occurrence_id: EffectId::new().into(),
                width: 1,
                height: 1,
                format: pixels.format(),
                project_geometry: None,
                input_role: EffectFloatProcessorInputRole::SingleImage,
            };
            let mut checkpoint =
                || token.is_canceled().then_some(EffectProcessorStopReason::Canceled);
            let mut control = EffectProcessorControl::new(&mut checkpoint);
            let sink = Arc::new(StagedProgress {
                thread: std::thread::current().id(),
                receipts: std::sync::Mutex::new(Vec::with_capacity(2)),
            });
            // The observer is caller-owned, outside the bank's remaining224B.
            control.bind_observation(crate::EffectProcessorObservation {
                sink: Some(sink.clone()),
                deadline: None,
            });
            let mut bank = FloatProcessorResidency::default();
            let outcome = bank.process(
                &recipe, request, 17, 1, 64, if mode == "refusal" { 223 } else { 224 },
                &mut pixels, &serde_json::json!({"nested":true,"transient_bytes":64,
                    "check_parent_binding":true,"nested_panic":mode=="panic","nested_cancel":mode=="cancel"}),
                0, &mut control,
            );
            assert_eq!(
                control.current_occurrence, None,
                "no stale binding after {mode}"
            );
            assert_eq!(
                factory.created.load(Ordering::SeqCst),
                1,
                "one original parent {mode}"
            );
            match mode {
                "success" => {
                    outcome.unwrap();
                    assert_eq!(pixels.pixels(), &[[0.25, 0.25, 0.5, 1.0]]);
                    assert_eq!(
                        factory.dropped.load(Ordering::SeqCst),
                        0,
                        "same parent remains valid"
                    );
                    assert_eq!(bank.counts(), (1, 64));
                    pixels = original.clone();
                    assert_eq!(bank.process(
                        &recipe, request, 17, 1, 64, 224, &mut pixels,
                        &serde_json::json!({"nested":true,"transient_bytes":64,"check_parent_binding":true}),
                        0, &mut control,
                    ).unwrap(), 224);
                    assert_eq!(control.current_occurrence, None);
                    assert_eq!(pixels.pixels(), &[[0.25, 0.25, 0.5, 1.0]]);
                    assert_eq!(
                        factory.created.load(Ordering::SeqCst),
                        1,
                        "same retained parent reused"
                    );
                    assert_eq!(factory.dropped.load(Ordering::SeqCst), 0);
                    let observed = sink.receipts.lock().unwrap();
                    assert_eq!(
                        observed.len(),
                        2,
                        "actual outer progress after each nested call"
                    );
                    for receipt in observed.iter() {
                        assert_eq!(receipt.preparation, request);
                        assert_eq!(receipt.provider_revision, 17);
                    }
                    let stale = observed[1].progress.clone();
                    drop(observed);
                    assert!(
                        control.observe_progress(stale).is_err(),
                        "no progress after root completion"
                    );
                    assert_eq!(sink.receipts.lock().unwrap().len(), 2);
                    bank.clear();
                    assert_eq!(factory.dropped.load(Ordering::SeqCst), 1);
                }
                "refusal" => {
                    assert!(matches!(
                        outcome,
                        Err(FloatProcessorError::Budget { required_bytes: 224, budget_bytes: 223 })
                    ));
                    assert_eq!(pixels, original, "no outer DSP on missing dependency");
                    assert!(!factory.reached.load(Ordering::SeqCst));
                    assert_eq!(factory.dropped.load(Ordering::SeqCst), 0);
                    assert_eq!(bank.counts(), (1, 64));
                    bank.clear();
                    assert_eq!(factory.dropped.load(Ordering::SeqCst), 1);
                }
                "panic" => {
                    assert!(matches!(
                        outcome,
                        Err(FloatProcessorError::Processor(
                            MondrianError::WorkflowStepFailed { .. }
                        ))
                    ));
                    assert_eq!(pixels, original);
                    assert_eq!(factory.dropped.load(Ordering::SeqCst), 1);
                    assert_eq!(bank.counts(), (0, 0));
                }
                "cancel" => {
                    assert!(matches!(
                        outcome,
                        Err(FloatProcessorError::Processor(MondrianError::Cancelled))
                    ));
                    assert_eq!(
                        control.stop_reason(),
                        Some(EffectProcessorStopReason::Canceled)
                    );
                    assert_eq!(pixels, original);
                    assert_eq!(factory.dropped.load(Ordering::SeqCst), 1);
                    assert_eq!(bank.counts(), (0, 0));
                }
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn staged_bank_scope_reapplies_outer_optional_count_and_byte_limits() {
        for (instances, bytes) in [(0, 0), (1, 0), (1, 64), (2, 64), (2, 128)] {
            let factory = Arc::new(ProbeFactory::default());
            let recipe: Arc<dyn EffectFloatProcessorFactory> = factory.clone();
            let mut pixels = coverage_frame(1, 1, vec![[0.125, 0.25, 0.5, 1.0]]);
            let request = EffectFloatProcessorPreparation {
                occurrence_id: EffectId::new().into(),
                width: 1,
                height: 1,
                format: pixels.format(),
                project_geometry: None,
                input_role: EffectFloatProcessorInputRole::SingleImage,
            };
            let mut bank = FloatProcessorResidency::default();
            let peak = bank
                .process(
                    &recipe,
                    request,
                    17,
                    instances,
                    bytes,
                    224,
                    &mut pixels,
                    &serde_json::json!({"nested":true,"transient_bytes":64}),
                    0,
                    &mut EffectProcessorControl::uncancelled(),
                )
                .unwrap();
            assert_eq!(peak, 224, "64 parent +64 held staging +96 nested peak");
            let retained = if instances == 0 || bytes < 64 {
                0
            } else if instances == 2 && bytes == 128 {
                2
            } else {
                1
            };
            assert_eq!(
                bank.counts(),
                (retained, retained * 64),
                "outer ceiling {instances}/{bytes}"
            );
            assert_eq!(
                factory.dropped.load(Ordering::SeqCst),
                usize::from(instances == 0 || bytes < 64)
            );
            bank.clear();
            assert_eq!(factory.dropped.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn typed_occurrences_reuse_retire_and_refuse_without_namespace_aliases() {
        const BYTES: usize = 64;
        let effect_id = EffectId::new();
        // Equal payloads deliberately stress the namespace, not ID generation.
        let transition_id = mondrian_core::VideoTransitionId(effect_id.0);
        let effect = EffectProcessorOccurrenceId::from(effect_id);
        let transition = EffectProcessorOccurrenceId::from(transition_id);
        assert_ne!(effect, transition);
        assert_ne!(effect.to_string(), transition.to_string());
        assert_eq!(
            std::collections::HashSet::from([effect, transition]).len(),
            2
        );
        let effect_factory = Arc::new(ProbeFactory {
            resident_charge: Some(BYTES),
            ..ProbeFactory::default()
        });
        let transition_factory = Arc::new(ProbeFactory {
            resident_charge: Some(BYTES),
            occurrence_kind: Some(EffectProcessorOccurrenceKind::VideoTransition),
            ..ProbeFactory::default()
        });
        let effect_recipe: Arc<dyn EffectFloatProcessorFactory> = effect_factory.clone();
        let transition_recipe: Arc<dyn EffectFloatProcessorFactory> = transition_factory.clone();
        let mut pixels = coverage_frame(1, 1, vec![[0.125, 0.25, 0.5, 1.0]]);
        let request = EffectFloatProcessorPreparation {
            occurrence_id: effect,
            project_geometry: None,
            input_role: EffectFloatProcessorInputRole::SingleImage,
            format: pixels.format(),
            width: 1,
            height: 1,
        };
        let transition_request =
            EffectFloatProcessorPreparation { occurrence_id: transition, ..request };
        let mut bank = FloatProcessorResidency::default();
        let execute = |bank: &mut FloatProcessorResidency,
                       recipe: &Arc<dyn EffectFloatProcessorFactory>,
                       request: EffectFloatProcessorPreparation,
                       pixels: &mut crate::EffectFloatFrame| {
            bank.process(
                recipe,
                request,
                1,
                2,
                2 * BYTES,
                3 * BYTES,
                pixels,
                &serde_json::Value::Null,
                0,
                &mut EffectProcessorControl::uncancelled(),
            )
        };
        for _ in 0..2 {
            execute(&mut bank, &effect_recipe, request, &mut pixels).unwrap();
            execute(
                &mut bank,
                &transition_recipe,
                transition_request,
                &mut pixels,
            )
            .unwrap();
        }
        assert_eq!(bank.counts(), (2, 2 * BYTES));
        assert_eq!(effect_factory.created.load(Ordering::SeqCst), 1);
        assert_eq!(transition_factory.created.load(Ordering::SeqCst), 1);
        // Wrong-family recipes cannot reuse or evict either healthy owner,
        // change pixels, size storage, prepare, or reach DSP.
        for (kind, foreign_request) in [
            (None, transition_request),
            (
                Some(EffectProcessorOccurrenceKind::VideoTransition),
                request,
            ),
        ] {
            let factory =
                Arc::new(ProbeFactory { occurrence_kind: kind, ..ProbeFactory::default() });
            let recipe: Arc<dyn EffectFloatProcessorFactory> = factory.clone();
            let before = pixels.clone();
            let error = execute(&mut bank, &recipe, foreign_request, &mut pixels).unwrap_err();
            assert!(matches!(error, FloatProcessorError::Processor(
                MondrianError::WorkflowStepFailed { step_id, .. }
            ) if step_id == "effect_processor_occurrence"));
            assert_eq!(pixels, before);
            assert_eq!(bank.counts(), (2, 2 * BYTES));
            assert_eq!(factory.sizing_calls.load(Ordering::SeqCst), 0);
            assert_eq!(factory.created.load(Ordering::SeqCst), 0);
            assert!(!factory.reached.load(Ordering::SeqCst));
        }
        // Raster replacement retires only this exact typed occurrence.
        let mut wider = coverage_frame(2, 1, vec![[0.125, 0.25, 0.5, 1.0]; 2]);
        execute(
            &mut bank,
            &effect_recipe,
            EffectFloatProcessorPreparation { width: 2, ..request },
            &mut wider,
        )
        .unwrap();
        assert_eq!(effect_factory.created.load(Ordering::SeqCst), 2);
        assert_eq!(effect_factory.dropped.load(Ordering::SeqCst), 1);
        assert_eq!(transition_factory.dropped.load(Ordering::SeqCst), 0);
        bank.retire_occurrence_after_stop(effect, EffectProcessorStopReason::Canceled);
        assert_eq!(bank.counts(), (1, BYTES));
        assert_eq!(effect_factory.dropped.load(Ordering::SeqCst), 2);
        execute(
            &mut bank,
            &transition_recipe,
            transition_request,
            &mut pixels,
        )
        .unwrap();
        assert_eq!(transition_factory.created.load(Ordering::SeqCst), 1);
        bank.retire_occurrence_after_stop(transition, EffectProcessorStopReason::Canceled);
        assert_eq!(bank.counts(), (0, 0));
        assert_eq!(transition_factory.dropped.load(Ordering::SeqCst), 1);
    }

    #[derive(Debug, Default)]
    struct ProbeFactory {
        created: Arc<AtomicUsize>,
        sizing_calls: AtomicUsize,
        occurrence_kind: Option<EffectProcessorOccurrenceKind>,
        dropped: Arc<AtomicUsize>,
        reached: Arc<AtomicBool>,
        cancellation: Option<mondrian_core::ExecutionCancellationToken>,
        resident_charge: Option<usize>,
        retain_prepared: bool,
    }
    #[derive(Debug)]
    struct ProbeInstance {
        dropped: Arc<AtomicUsize>,
        reached: Arc<AtomicBool>,
        cancellation: Option<mondrian_core::ExecutionCancellationToken>,
        prepared: bool,
        sequence: u64,
        settled_late: bool,
    }
    impl Drop for ProbeInstance {
        fn drop(&mut self) {
            self.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl EffectFloatProcessorFactory for ProbeFactory {
        fn occurrence_kind(&self) -> EffectProcessorOccurrenceKind {
            self.occurrence_kind.unwrap_or(EffectProcessorOccurrenceKind::Effect)
        }
        fn feedback_budget_bytes(&self) -> usize {
            0
        }
        fn alpha_contract(&self) -> crate::EffectAlphaContract {
            crate::EffectAlphaContract::COVERAGE_OPERATION
        }
        fn storage(
            &self,
            request: EffectFloatProcessorSizing,
        ) -> Result<EffectFloatProcessorStorage> {
            self.sizing_calls.fetch_add(1, Ordering::SeqCst);
            if request.width == 0 || request.height == 0 {
                return Err(MondrianError::WorkflowStepFailed {
                    step_id: "fixture_sizing".to_owned(),
                    reason: "native instance requires nonempty frames".to_owned(),
                });
            }
            let bytes = self.resident_charge.unwrap_or(64);
            EffectFloatProcessorStorage::new(bytes, bytes)
        }
        fn prepare(
            &self,
            _: EffectFloatProcessorPreparation,
            control: &mut EffectProcessorControl<'_>,
        ) -> Result<Box<dyn EffectFloatProcessorInstance>> {
            control.check()?;
            self.created.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(ProbeInstance {
                dropped: Arc::clone(&self.dropped),
                reached: Arc::clone(&self.reached),
                cancellation: self.cancellation.clone(),
                prepared: self.retain_prepared,
                sequence: 0,
                settled_late: false,
            }))
        }
    }
    impl EffectFloatProcessorInstance for ProbeInstance {
        fn idle_reuse_sequence(&self) -> Option<u64> {
            self.prepared.then_some(self.sequence)
        }

        fn has_pending_preparation(&self) -> bool {
            self.prepared && self.sequence == 0
        }

        fn settled_frame_stop_reuse_sequence(&self) -> Option<u64> {
            self.settled_late.then_some(self.sequence)
        }

        fn process(
            &mut self,
            pixels: &mut crate::EffectFloatFrame,
            params: &serde_json::Value,
            _: i64,
            control: &mut EffectProcessorControl<'_>,
            resources: &mut crate::EffectProcessorResources<'_>,
        ) -> std::result::Result<
            Option<crate::EffectProcessorFeedback>,
            crate::EffectProcessorInvocationError,
        > {
            control.check()?;
            self.prepared = false;
            self.settled_late = false;
            self.sequence += 1;
            if let Some(bytes) = params["transient_bytes"].as_u64()
                && let Err(refusal) = resources.acquire_transient(usize::try_from(bytes).unwrap())
            {
                return Err(EffectProcessorInvocationError::PreflightBudgetRefused {
                    refusal,
                    feedback: None,
                });
            }
            if params["nested"].as_bool() == Some(true) {
                // A staged native invocation will stay on this original call
                // stack while the existing bank evaluates an upstream value.
                // This probe exercises that bank contract, not temporal DSP.
                let parent = control.current_occurrence.expect("bound parent");
                let parent_drops = self.dropped.load(Ordering::SeqCst);
                let child_canceled = params["nested_cancel"].as_bool() == Some(true);
                let child = Arc::new(ProbeFactory {
                    cancellation: child_canceled.then(|| self.cancellation.clone().unwrap()),
                    ..ProbeFactory::default()
                });
                let factory: Arc<dyn EffectFloatProcessorFactory> = child.clone();
                let request = EffectFloatProcessorPreparation {
                    occurrence_id: EffectId::new().into(),
                    ..parent.0
                };
                let mut input = pixels.clone();
                let held = resources.active_bytes + 64;
                let available = resources.available_bytes.checked_sub(held).unwrap();
                let nested_params = serde_json::json!({
                    "transient_bytes": 32,
                    "panic": params["nested_panic"].as_bool() == Some(true),
                });
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    resources.bank.process(
                        &factory,
                        request,
                        43,
                        1,
                        64,
                        available,
                        &mut input,
                        &nested_params,
                        0,
                        control,
                    )
                }));
                assert_eq!(
                    self.dropped.load(Ordering::SeqCst),
                    parent_drops,
                    "nested optional eviction cannot drop the active parent"
                );
                if params["check_parent_binding"].as_bool() == Some(true) {
                    assert_eq!(
                        control.current_occurrence,
                        Some(parent),
                        "nested success/refusal/unwind must restore the original binding"
                    );
                }
                match result {
                    Ok(Ok(peak)) => {
                        assert_eq!(child.created.load(Ordering::SeqCst), 1);
                        assert_eq!(input.pixels()[0][0], pixels.pixels()[0][0] * 2.0);
                        // The future upstream evaluator must supply its still-
                        // held rasters and compose the existing bank's peak.
                        // No new resource authority is needed for that scope.
                        resources.peak_bytes = resources.peak_bytes.max(held + peak);
                        if params["check_parent_binding"].as_bool() == Some(true) {
                            control.observe_progress(crate::EffectProcessorLiveProgress {
                                owner: mondrian_core::EffectProcessorOwnerId::new(),
                                origin: EffectProcessorExecutionOrigin::InProcess,
                                native_owner: 1,
                                invocation: 1,
                                revision: 1,
                                progress: crate::EffectProcessorProgress::new(
                                    1,
                                    true,
                                    0.5,
                                    EffectProcessorNotice::new(
                                        EffectProcessorNoticeKind::Information,
                                        "Parent after dependency".to_owned(),
                                        "staged-bank".to_owned(),
                                    )
                                    .unwrap(),
                                )
                                .unwrap(),
                            })?;
                        }
                    }
                    Ok(Err(FloatProcessorError::Budget { required_bytes, budget_bytes })) => {
                        assert_eq!((required_bytes, budget_bytes), (96, 95));
                        assert!(
                            !child.reached.load(Ordering::SeqCst),
                            "refuse before child DSP"
                        );
                        assert_eq!(
                            input.pixels(),
                            pixels.pixels(),
                            "child staging is unchanged"
                        );
                        // Propagate the exact whole-chain deficit through the
                        // same bank, never render a current-frame substitute.
                        let refusal = resources.acquire_transient(64 + required_bytes).unwrap_err();
                        return Err(EffectProcessorInvocationError::PreflightBudgetRefused {
                            refusal,
                            feedback: None,
                        });
                    }
                    Ok(Err(error)) if child_canceled => {
                        assert!(matches!(
                            error,
                            FloatProcessorError::Processor(MondrianError::Cancelled)
                        ));
                        assert_eq!(child.dropped.load(Ordering::SeqCst), 1);
                        return Err(MondrianError::Cancelled.into());
                    }
                    Err(payload) => {
                        assert_eq!(child.dropped.load(Ordering::SeqCst), 1);
                        release_known_processor_panic(payload);
                        return Err(MondrianError::WorkflowStepFailed {
                            step_id: "nested_probe".to_owned(),
                            reason: "expected nested panic retired its original owner".to_owned(),
                        }
                        .into());
                    }
                    other => panic!("unexpected nested result: {other:?}"),
                }
            }
            if params["forge_transient_refusal"].as_bool() == Some(true) {
                return Err(EffectProcessorInvocationError::PreflightBudgetRefused {
                    refusal: EffectProcessorTransientMemoryRefusal {
                        required_bytes: usize::MAX,
                        available_bytes: 0,
                    },
                    feedback: None,
                });
            }
            if params["panic"].as_bool() == Some(true) {
                panic!("intentional processor panic");
            }
            if params["fail"].as_bool() == Some(true) {
                pixels[0][0] = 999.0;
                return Err(MondrianError::WorkflowStepFailed {
                    step_id: "fixture".to_owned(),
                    reason: "intentional failure".to_owned(),
                }
                .into());
            }
            if params["cancel_without_owner"].as_bool() == Some(true) {
                pixels[0][0] = 999.0;
                return Err(MondrianError::Cancelled.into());
            }
            if params["resize"].as_bool() == Some(true) {
                *pixels = crate::EffectFloatFrame::from_pixels(
                    crate::EffectFrameExtent::new(0, 0),
                    pixels.format(),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    Vec::new(),
                )
                .expect("owned malformed extent fixture");
                return Ok(None);
            }
            for pixel in pixels.pixels_mut() {
                pixel[0] *= 2.0;
            }
            self.reached.store(true, Ordering::SeqCst);
            if let Some(cancellation) = &self.cancellation {
                cancellation.cancel();
            }
            if params["complete_idle"].as_bool() == Some(true) {
                self.prepared = true;
                self.settled_late = params["prove_settlement"].as_bool() == Some(true);
                if params["check_after_publication"].as_bool() != Some(true) {
                    return Ok(None);
                }
            }
            control.check()?;
            Ok(None)
        }
    }

    fn graph(factory: Arc<ProbeFactory>) -> Arc<CompiledEffectGraph> {
        graph_with_tail(factory, false)
    }

    fn register_probe_factory(factory: Arc<ProbeFactory>) -> String {
        let key = format!("test.resident.{}", EffectId::new());
        let definition = EffectDefinition::new(
            &key,
            "Reusable probe",
            PropertyBag::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Nondeterministic,
            roi_propagation: crate::EffectRoiPropagation::UnknownRequiresFullFrame,
            ..EffectExecutionContract::IDENTITY
        })
        .with_extension_contract(
            EffectExtensionContract::new("1.0.0").with_runtime_failure_policy(
                EffectExtensionRuntimeFailurePolicy::DisableDefinition,
            ),
        )
        .with_custom_float_processor_factory(
            Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
            None,
            EffectCachePolicy::Uncacheable,
            factory,
        );
        register_effect_definition(definition).expect("register factory");
        key
    }

    fn graph_with_tail(factory: Arc<ProbeFactory>, gpu_tail: bool) -> Arc<CompiledEffectGraph> {
        let key = register_probe_factory(factory);
        let first =
            instantiate_effect_node(EffectType::External(key.clone())).expect("first occurrence");
        let second = instantiate_effect_node(EffectType::External(key)).expect("second occurrence");
        let mut effects = vec![first, second];
        if gpu_tail {
            let mut correction = EffectNode::with_defaults(EffectType::BasicCorrection);
            correction
                .set_static_value_by_parameter(
                    &EffectType::BasicCorrection
                        .parameter_id("master_exposure")
                        .expect("exposure parameter"),
                    mondrian_core::automation::PropertyValue::Float(0.5),
                )
                .expect("set GPU tail");
            effects.push(correction);
        }
        PreparedEffectProgram::prepare(&effects, &[], WorkingColorSpace::LinearRec709)
            .expect("prepare factory graph")
            .evaluate(TimelineTime::ZERO)
            .expect("compile factory graph")
    }

    #[test]
    fn empty_scalar_frames_never_query_or_prepare_native_recipes() {
        let factory = Arc::new(ProbeFactory::default());
        let graph = graph(Arc::clone(&factory));
        let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(0));
        for (width, height) in [(0, 0), (0, 2), (3, 0)] {
            assert_eq!(
                session
                    .apply_compiled_rgba_f32(
                        crate::EffectFloatFrameView::new(
                            crate::EffectFrameExtent::new(width, height),
                            crate::EffectValueFormat::new(
                                crate::EffectWorkingPrecision::Float32,
                                crate::EffectColorDomain::SceneLinearRgb,
                                mondrian_core::ColorFrameAlpha::StraightCoverage
                            ),
                            mondrian_core::ImageSampling::UNIT_SQUARE,
                            &[]
                        ),
                        &graph,
                        0,
                        &mut crate::EffectProcessorControl::uncancelled()
                    )
                    .expect("no pixels require no native instance")
                    .pixels(),
                Vec::<[f32; 4]>::new()
            );
        }
        assert_eq!(factory.created.load(Ordering::SeqCst), 0);
        assert_eq!(session.diagnostics().processor_instances, 0);
        for node in &graph.graph().nodes {
            if let EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::Custom { key, .. }, ..
            } = &node.kind
            {
                let status = effect_extension_runtime_status(key).expect("status");
                assert!(!status.disabled);
                assert_eq!(status.last_error, None);
            }
        }
    }

    #[test]
    fn compiled_factory_instances_are_owner_exclusive_and_reuse_across_frame_generations() {
        let factory = Arc::new(ProbeFactory::default());
        let graph = graph(Arc::clone(&factory));
        let mut preview = EffectExecutionSession::default();
        let mut export = EffectExecutionSession::default();
        let input = [[0.25, 0.5, 0.75, 1.0]];
        for _ in 0..2 {
            assert_eq!(
                preview
                    .apply_compiled_rgba_f32(
                        crate::EffectFloatFrameView::new(
                            crate::EffectFrameExtent::new(1, 1),
                            crate::EffectValueFormat::new(
                                crate::EffectWorkingPrecision::Float32,
                                crate::EffectColorDomain::SceneLinearRgb,
                                mondrian_core::ColorFrameAlpha::StraightCoverage
                            ),
                            mondrian_core::ImageSampling::UNIT_SQUARE,
                            &input
                        ),
                        &graph,
                        0,
                        &mut crate::EffectProcessorControl::uncancelled()
                    )
                    .expect("preview")
                    .pixels(),
                [[1.0, 0.5, 0.75, 1.0]]
            );
        }
        assert_eq!(factory.created.load(Ordering::SeqCst), 2);
        assert_eq!(preview.diagnostics().processor_instances, 2);
        assert_eq!(preview.diagnostics().processor_bytes, 128);
        export
            .apply_compiled_rgba_f32(
                crate::EffectFloatFrameView::new(
                    crate::EffectFrameExtent::new(1, 1),
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        crate::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &input,
                ),
                &graph,
                0,
                &mut crate::EffectProcessorControl::uncancelled(),
            )
            .expect("export");
        assert_eq!(factory.created.load(Ordering::SeqCst), 4);
        for (generation, seed, source) in [(1, 7, 0.5), (2, -3, -0.25), (3, 99, 1.5)] {
            preview.bind_generation(generation);
            let identity = identity_compiled_effect_graph().expect("identity graph");
            assert_eq!(
                preview
                    .apply_compiled_rgba_f32(
                        crate::EffectFloatFrameView::new(
                            crate::EffectFrameExtent::new(1, 1),
                            crate::EffectValueFormat::new(
                                crate::EffectWorkingPrecision::Float32,
                                crate::EffectColorDomain::SceneLinearRgb,
                                mondrian_core::ColorFrameAlpha::StraightCoverage
                            ),
                            mondrian_core::ImageSampling::UNIT_SQUARE,
                            &[[source, 0.5, 0.75, 1.0]]
                        ),
                        &identity,
                        seed,
                        &mut EffectProcessorControl::uncancelled()
                    )
                    .expect("other clip's identity frame")
                    .pixels(),
                [[source, 0.5, 0.75, 1.0]]
            );
            assert_eq!(
                preview
                    .apply_compiled_rgba_f32(
                        crate::EffectFloatFrameView::new(
                            crate::EffectFrameExtent::new(1, 1),
                            crate::EffectValueFormat::new(
                                crate::EffectWorkingPrecision::Float32,
                                crate::EffectColorDomain::SceneLinearRgb,
                                mondrian_core::ColorFrameAlpha::StraightCoverage
                            ),
                            mondrian_core::ImageSampling::UNIT_SQUARE,
                            &[[source, 0.5, 0.75, 1.0]]
                        ),
                        &graph,
                        seed,
                        &mut EffectProcessorControl::uncancelled()
                    )
                    .expect("changed frame")
                    .pixels(),
                [[source * 4.0, 0.5, 0.75, 1.0]]
            );
        }
        assert_eq!(factory.created.load(Ordering::SeqCst), 4);
        assert_eq!(preview.diagnostics().processor_instances, 2);
        assert_eq!(export.diagnostics().processor_instances, 2);
        assert_eq!(factory.dropped.load(Ordering::SeqCst), 0);
        preview.retire_processor_resources();
        assert_eq!(preview.diagnostics().processor_instances, 0);
        assert_eq!(factory.dropped.load(Ordering::SeqCst), 2);
        drop(export);
        assert_eq!(factory.dropped.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn factory_errors_panics_and_invalid_output_preserve_pixels_and_retire_instances() {
        let factory = Arc::new(ProbeFactory::default());
        let graph = graph(Arc::clone(&factory));
        let mut op = graph
            .graph()
            .nodes
            .iter()
            .find_map(|node| match &node.kind {
                EffectGraphNodeKind::UnaryEffect {
                    op: op @ EffectRenderOp::Custom { .. }, ..
                } => Some(op.clone()),
                _ => None,
            })
            .expect("compiled factory operation");
        let mut session = EffectExecutionSession::default();
        let original = coverage_frame(1, 1, vec![[0.25, 0.5, 0.75, 1.0]]);
        for key in ["fail", "resize", "panic", "cancel_without_owner"] {
            if let EffectRenderOp::Custom { params, .. } = &mut op {
                *params = serde_json::json!({key: true});
            }
            let mut working = original.clone();
            assert!(crate::adjustment::apply_custom_render_op_f32(
                &mut working,
                &op,
                0,
                Some(&mut session),
                16,
                &mut EffectProcessorControl::uncancelled()
            )
            .is_err());
            assert_eq!(working, original);
            assert_eq!(session.diagnostics().processor_instances, 0);
        }
        assert_eq!(factory.created.load(Ordering::SeqCst), 4);
        assert_eq!(factory.dropped.load(Ordering::SeqCst), 4);
        let EffectRenderOp::Custom { key, .. } = &op else {
            unreachable!()
        };
        assert!(effect_extension_runtime_status(key).expect("plugin status").disabled);
    }

    #[test]
    fn stopped_processors_preserve_pixels_retire_instances_and_do_not_quarantine() {
        for reason in [
            EffectProcessorStopReason::Canceled,
            EffectProcessorStopReason::DeadlineExpired,
        ] {
            // Stop at preparation, during processing, and immediately before publication.
            for stop_at in [3, 6, 8] {
                let factory = Arc::new(ProbeFactory::default());
                let graph = graph(Arc::clone(&factory));
                let op = graph
                    .graph()
                    .nodes
                    .iter()
                    .find_map(|node| match &node.kind {
                        EffectGraphNodeKind::UnaryEffect {
                            op: op @ EffectRenderOp::Custom { .. },
                            ..
                        } => Some(op),
                        _ => None,
                    })
                    .expect("compiled operation");
                let EffectRenderOp::Custom { key, .. } = op else {
                    unreachable!()
                };
                let original = coverage_frame(1, 1, vec![[0.25, 0.5, 0.75, 1.0]]);
                let mut working = original.clone();
                let mut session = EffectExecutionSession::default();
                let mut polls = 0;
                let mut checkpoint = || {
                    polls += 1;
                    (polls == stop_at).then_some(reason)
                };
                let mut control = EffectProcessorControl::new(&mut checkpoint);
                let result = crate::adjustment::apply_custom_render_op_f32(
                    &mut working,
                    op,
                    0,
                    Some(&mut session),
                    16,
                    &mut control,
                );
                assert_eq!(
                    result,
                    Err(EffectExecutionError::CustomProcessorStopped { reason })
                );
                assert_eq!(working, original);
                assert_eq!(session.diagnostics().processor_instances, 0);
                assert_eq!(
                    factory.created.load(Ordering::SeqCst),
                    factory.dropped.load(Ordering::SeqCst)
                );
                // A later checkpoint cannot resume a stopped invocation.
                assert!(control.check().is_err());
                assert_eq!(control.stop_reason(), Some(reason));
                let status = effect_extension_runtime_status(key).expect("plugin status");
                assert!(!status.disabled);
                assert_eq!(status.last_error, None);
                crate::adjustment::apply_custom_render_op_f32(
                    &mut working,
                    op,
                    0,
                    Some(&mut session),
                    16,
                    &mut EffectProcessorControl::uncancelled(),
                )
                .expect("fresh invocation after cancel");
                assert_eq!(working.pixels(), [[0.5, 0.5, 0.75, 1.0]]);
                assert_eq!(session.diagnostics().processor_instances, 1);
            }
        }
    }

    #[test]
    fn stopped_frame_retains_only_the_authorized_prepared_owner_before_its_first_invocation() {
        for (reason, change_generation) in [
            (EffectProcessorStopReason::DeadlineExpired, false),
            (EffectProcessorStopReason::FrameReplaced, false),
            (EffectProcessorStopReason::FrameReplaced, true),
            (EffectProcessorStopReason::Canceled, false),
        ] {
            let factory =
                Arc::new(ProbeFactory { retain_prepared: true, ..ProbeFactory::default() });
            let graph = graph(Arc::clone(&factory));
            let op = graph
                .graph()
                .nodes
                .iter()
                .find_map(|node| match &node.kind {
                    EffectGraphNodeKind::UnaryEffect {
                        op: op @ EffectRenderOp::Custom { .. },
                        ..
                    } => Some(op),
                    _ => None,
                })
                .expect("compiled operation");
            let mut session = EffectExecutionSession::default();
            session.bind_generation(1);
            let mut pixels = coverage_frame(1, 1, vec![[0.25, 0.5, 0.75, 1.0]]);
            let original = pixels.clone();
            let mut checkpoint = || (factory.created.load(Ordering::SeqCst) != 0).then_some(reason);
            let mut control = EffectProcessorControl::new(&mut checkpoint);
            let stopped = crate::adjustment::apply_custom_render_op_f32(
                &mut pixels,
                op,
                0,
                Some(&mut session),
                16,
                &mut control,
            );
            assert_eq!(
                stopped,
                Err(EffectExecutionError::CustomProcessorStopped { reason })
            );
            assert_eq!(pixels, original);
            assert!(control.take_feedback().unwrap().is_empty());

            assert!(matches!(
                crate::execution::finish_scalar_attempt::<()>(
                    &mut session,
                    &mut control,
                    Err(EffectFloatExecutionError::Stopped { reason }),
                ),
                Err(EffectFloatExecutionError::Stopped { reason: actual }) if actual == reason
            ));
            session.retire_processor_resources_after_stop(reason);
            if change_generation {
                session.bind_generation(2);
            }
            let retained = reason != EffectProcessorStopReason::Canceled && !change_generation;
            assert_eq!(
                session.diagnostics().processor_instances,
                usize::from(retained)
            );
            assert_eq!(
                factory.dropped.load(Ordering::SeqCst),
                usize::from(!retained)
            );
            crate::adjustment::apply_custom_render_op_f32(
                &mut pixels,
                op,
                1,
                Some(&mut session),
                16,
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
            assert_eq!(pixels.pixels(), [[0.5, 0.5, 0.75, 1.0]]);
            assert_eq!(
                factory.created.load(Ordering::SeqCst),
                1 + usize::from(!retained)
            );
            session
                .retire_processor_resources_after_stop(EffectProcessorStopReason::DeadlineExpired);
            assert_eq!(session.diagnostics().processor_instances, 0);
        }
    }

    #[test]
    fn same_generation_replacement_keeps_an_established_idle_processor() {
        let factory = Arc::new(ProbeFactory { retain_prepared: true, ..ProbeFactory::default() });
        let recipe: Arc<dyn EffectFloatProcessorFactory> = factory.clone();
        let mut bank = FloatProcessorResidency::default();
        let mut pixels = coverage_frame(1, 1, vec![[0.25, 0.5, 0.75, 1.0]]);
        let preparation = EffectFloatProcessorPreparation {
            project_geometry: None,
            input_role: EffectFloatProcessorInputRole::SingleImage,
            occurrence_id: EffectId::new().into(),
            width: pixels.width(),
            height: pixels.height(),
            format: pixels.format(),
        };
        let parameters = serde_json::json!({ "complete_idle": true });
        bank.process(
            &recipe,
            preparation,
            1,
            1,
            64,
            64,
            &mut pixels,
            &parameters,
            0,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        bank.retire_after_stop(EffectProcessorStopReason::FrameReplaced);
        assert_eq!(bank.counts(), (1, 64));
        assert_eq!(factory.dropped.load(Ordering::SeqCst), 0);
        bank.retire_after_stop(EffectProcessorStopReason::Canceled);
        assert_eq!(bank.counts(), (0, 0));
        assert_eq!(factory.dropped.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn only_a_frame_stop_can_retain_an_advanced_serial_with_settlement_proof() {
        use EffectProcessorStopReason::{Canceled, DeadlineExpired, FrameReplaced};
        for (reason, stop_after_publication, prove_settlement, retains) in [
            (DeadlineExpired, None, false, true),
            (DeadlineExpired, Some(false), false, false),
            (DeadlineExpired, Some(true), false, false),
            (DeadlineExpired, Some(true), true, true),
            (FrameReplaced, Some(true), false, false),
            (FrameReplaced, Some(true), true, true),
            (Canceled, Some(true), true, false),
        ] {
            let factory =
                Arc::new(ProbeFactory { retain_prepared: true, ..ProbeFactory::default() });
            let recipe: Arc<dyn EffectFloatProcessorFactory> = factory.clone();
            let mut checkpoint = || {
                (stop_after_publication.is_some() && factory.reached.load(Ordering::SeqCst))
                    .then_some(reason)
            };
            let mut control = EffectProcessorControl::new(&mut checkpoint);
            let mut bank = FloatProcessorResidency::default();
            let mut pixels = coverage_frame(1, 1, vec![[0.25, 0.5, 0.75, 1.0]]);
            let preparation = EffectFloatProcessorPreparation {
                project_geometry: None,
                input_role: EffectFloatProcessorInputRole::SingleImage,
                occurrence_id: EffectId::new().into(),
                width: pixels.width(),
                height: pixels.height(),
                format: pixels.format(),
            };
            let outcome = bank.process(
                &recipe,
                preparation,
                1,
                1,
                64,
                64,
                &mut pixels,
                &serde_json::json!({
                    "complete_idle": true,
                    "check_after_publication": stop_after_publication == Some(true),
                    "prove_settlement": prove_settlement,
                }),
                0,
                &mut control,
            );
            assert!(factory.reached.load(Ordering::SeqCst));
            if stop_after_publication.is_some() {
                assert!(matches!(
                    outcome,
                    Err(FloatProcessorError::Processor(MondrianError::Cancelled))
                ));
            } else {
                outcome.unwrap();
            }
            bank.retire_after_stop(reason);
            let retained = usize::from(retains);
            assert_eq!(bank.counts(), (retained, retained * 64));
            assert_eq!(factory.dropped.load(Ordering::SeqCst), 1 - retained);
        }
    }

    fn mixed_work(graph: Arc<CompiledEffectGraph>) -> PreparedHeterogeneousEffectWork {
        let cpu = EffectExecutionLaneId::new(0);
        let gpu = EffectExecutionLaneId::new(1);
        let environment = EffectExecutionEnvironment::new(
            Arc::from([
                EffectExecutionLane::new(
                    cpu,
                    EffectProcessingBackend::Cpu,
                    EffectWorkingPrecisions::FLOAT32,
                    10,
                ),
                EffectExecutionLane::new(
                    gpu,
                    EffectProcessingBackend::Gpu,
                    EffectWorkingPrecisions::FLOAT32,
                    1,
                ),
            ]),
            Arc::from([EffectExecutionTransfer::new(
                cpu,
                EffectWorkingPrecision::Float32,
                gpu,
                EffectWorkingPrecision::Float32,
                2,
            )]),
        )
        .expect("execution lanes");
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightCoverage,
        );
        PreparedHeterogeneousEffectWork::prepare(
            graph,
            &environment,
            EffectGraphExecutionRequest::new(
                EffectFrameExtent::new(1, 1),
                EffectValueResidency::new(cpu, format),
                EffectValueResidency::new(gpu, format),
                EffectGraphExecutionBudget::new(1024 * 1024, 1024 * 1024, 1024 * 1024, 128, 256),
            ),
        )
        .expect("prepare mixed route")
    }

    #[test]
    fn heterogeneous_cpu_prefix_reuses_session_owned_factory_instances() {
        let factory = Arc::new(ProbeFactory::default());
        let graph = graph_with_tail(Arc::clone(&factory), true);
        let work = mixed_work(graph);
        assert_eq!(
            work.cpu_required_working_bytes(),
            96 + 2 * crate::EffectProcessorFeedbackBatch::storage_bytes(),
            "batch admission includes the active recipe"
        );
        assert_eq!(work.cpu_nodes().len(), 2);
        assert_eq!(work.gpu_suffix().node_ids().len(), 1);
        let mut session = EffectExecutionSession::default();
        session.bind_generation(1);
        for _ in 0..2 {
            let completion = work
                .execute_cpu_prefix_uncancelled(
                    &mut session,
                    1,
                    crate::EffectFloatFrameView::new(
                        crate::EffectFrameExtent::new(1, 1),
                        crate::EffectValueFormat::new(
                            crate::EffectWorkingPrecision::Float32,
                            crate::EffectColorDomain::SceneLinearRgb,
                            mondrian_core::ColorFrameAlpha::StraightCoverage,
                        ),
                        mondrian_core::ImageSampling::UNIT_SQUARE,
                        &[[0.25, 0.5, 0.75, 1.0]],
                    ),
                    0,
                    WorkingColorSpace::LinearRec709,
                )
                .expect("execute factory CPU prefix");
            assert_eq!(
                completion.boundary_values()[0].cpu_frame().unwrap().pixels(),
                &[[1.0, 0.5, 0.75, 1.0]]
            );
        }
        assert_eq!(factory.created.load(Ordering::SeqCst), 2);
        assert_eq!(session.diagnostics().processor_instances, 2);
        for reason in [
            HeterogeneousCpuExecutionStopReason::Canceled,
            HeterogeneousCpuExecutionStopReason::DeadlineExpired,
        ] {
            factory.reached.store(false, Ordering::SeqCst);
            let mut stopped_session = EffectExecutionSession::default();
            stopped_session.bind_generation(42);
            let input = [[0.25, 0.5, 0.75, 1.0]];
            let result = work.execute_cpu_prefix_with_checkpoint(
                &mut stopped_session,
                42,
                crate::EffectFloatFrameView::new(
                    crate::EffectFrameExtent::new(1, 1),
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        crate::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &input,
                ),
                0,
                WorkingColorSpace::LinearRec709,
                || factory.reached.load(Ordering::SeqCst).then_some(reason),
            );
            assert!(matches!(result,
                Err(PreparedHeterogeneousEffectWorkError::ExecutionStopped { generation: 42, reason: observed }) if observed == reason));
            assert_eq!(input, [[0.25, 0.5, 0.75, 1.0]]);
            assert_eq!(stopped_session.diagnostics().processor_instances, 0);
        }
        // Canceled prefixes leave the definition available for a fresh generation.
        work.execute_cpu_prefix_uncancelled(
            &mut session,
            1,
            crate::EffectFloatFrameView::new(
                crate::EffectFrameExtent::new(1, 1),
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &[[0.25, 0.5, 0.75, 1.0]],
            ),
            0,
            WorkingColorSpace::LinearRec709,
        )
        .expect("fresh prefix after stops");
    }

    #[test]
    fn temporal_processor_cancellation_preserves_owner_result_and_plugin_availability() {
        let cancellation = mondrian_core::ExecutionCancellationToken::new();
        let factory = Arc::new(ProbeFactory {
            cancellation: Some(cancellation.clone()),
            ..ProbeFactory::default()
        });
        let graph = graph(Arc::clone(&factory));
        let mut session = EffectExecutionSession::default();
        let request = EffectTemporalExecutionRequest::new(
            42,
            EffectExecutionContinuity::Continuous,
            TimelineTime::ZERO,
            EffectFrameExtent::new(1, 1),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            EffectPixelRoi::new(0, 0, 1, 1),
            cancellation,
        );
        assert!(matches!(
            session.execute_temporal_f32(&graph, &request, &mut ConstantProvider),
            Err(EffectTemporalExecutionError::Canceled)
        ));
        assert!(factory.reached.load(Ordering::SeqCst));
        assert_eq!(session.diagnostics().processor_instances, 0);
        assert_eq!(factory.created.load(Ordering::SeqCst), 1);
        assert_eq!(factory.dropped.load(Ordering::SeqCst), 1);
        for node in &graph.graph().nodes {
            if let EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::Custom { key, .. }, ..
            } = &node.kind
            {
                let status = effect_extension_runtime_status(key).expect("plugin status");
                assert!(!status.disabled);
                assert_eq!(status.last_error, None);
            }
        }
    }

    struct ConstantProvider;

    impl EffectTemporalFrameProvider for ConstantProvider {
        fn source_identity(
            &self,
        ) -> Result<EffectTemporalSourceIdentity, EffectTemporalFrameProviderError> {
            Ok(EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([19; 32]))
        }

        fn retained_coverage_bytes(&self) -> usize {
            0
        }

        fn copy_frame(
            &mut self,
            request: EffectTemporalFrameRequest,
            cancellation: &mondrian_core::ExecutionCancellationToken,
            destination: &mut Vec<[f32; 4]>,
        ) -> std::result::Result<(), EffectTemporalFrameProviderError> {
            if cancellation.is_canceled() {
                return Err(EffectTemporalFrameProviderError::Canceled);
            }
            let roi = request.input_roi().region();
            *destination = vec![[0.25, 0.5, 0.75, 1.0]; (roi.width() * roi.height()) as usize];
            Ok(())
        }
    }

    #[test]
    fn temporal_execution_reuses_independent_instances_across_frame_generations() {
        let factory = Arc::new(ProbeFactory::default());
        let graph = graph(Arc::clone(&factory));
        let mut session = EffectExecutionSession::default();
        let extent = EffectFrameExtent::new(2, 3);
        for generation in [1, 1, 2] {
            let request = EffectTemporalExecutionRequest::new(
                generation,
                EffectExecutionContinuity::Continuous,
                TimelineTime::ZERO,
                extent,
                mondrian_core::ImageSampling::UNIT_SQUARE,
                EffectPixelRoi::new(0, 0, 2, 3),
                mondrian_core::ExecutionCancellationToken::new(),
            );
            let output = session
                .execute_temporal_f32(&graph, &request, &mut ConstantProvider)
                .expect("execute reusable temporal processor");
            assert_eq!(output.tile().pixels(), &[[1.0, 0.5, 0.75, 1.0]; 6]);
            assert_eq!(session.diagnostics().processor_instances, 2);
            assert_eq!(factory.created.load(Ordering::SeqCst), 2);
        }
        assert_eq!(factory.dropped.load(Ordering::SeqCst), 0);
        drop(session);
        assert_eq!(factory.dropped.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn scalar_temporal_and_mixed_routes_share_pixel_and_processor_admission() {
        for budget in [95, 96, 160] {
            for route in ["scalar", "temporal", "mixed"] {
                let factory = Arc::new(ProbeFactory::default());
                let graph = graph_with_tail(Arc::clone(&factory), route == "mixed");
                let working_budget = if route == "mixed" {
                    budget + 2 * crate::EffectProcessorFeedbackBatch::storage_bytes()
                } else {
                    budget
                };
                let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
                    max_working_bytes: working_budget,
                    ..EffectExecutionSessionConfig::default()
                });
                session.bind_generation(1);
                let input = [[0.25, 0.5, 0.75, 1.0]];
                let result = match route {
                    "scalar" => session
                        .apply_compiled_rgba_f32(
                            crate::EffectFloatFrameView::new(
                                crate::EffectFrameExtent::new(1, 1),
                                crate::EffectValueFormat::new(
                                    crate::EffectWorkingPrecision::Float32,
                                    crate::EffectColorDomain::SceneLinearRgb,
                                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                                ),
                                mondrian_core::ImageSampling::UNIT_SQUARE,
                                &input,
                            ),
                            &graph,
                            0,
                            &mut crate::EffectProcessorControl::uncancelled(),
                        )
                        .map(|frame| frame.into_parts().3)
                        .map_err(|error| format!("{error:?}")),
                    "temporal" => {
                        let request = EffectTemporalExecutionRequest::new(
                            1,
                            EffectExecutionContinuity::Continuous,
                            TimelineTime::ZERO,
                            EffectFrameExtent::new(1, 1),
                            mondrian_core::ImageSampling::UNIT_SQUARE,
                            EffectPixelRoi::new(0, 0, 1, 1),
                            mondrian_core::ExecutionCancellationToken::new(),
                        );
                        session
                            .execute_temporal_f32(&graph, &request, &mut ConstantProvider)
                            .map(|output| {
                                assert_eq!(output.peak_working_bytes(), budget);
                                output.tile().pixels().to_vec()
                            })
                            .map_err(|error| format!("{error:?}"))
                    }
                    "mixed" => mixed_work(Arc::clone(&graph))
                        .execute_cpu_prefix_uncancelled(
                            &mut session,
                            1,
                            crate::EffectFloatFrameView::new(
                                crate::EffectFrameExtent::new(1, 1),
                                crate::EffectValueFormat::new(
                                    crate::EffectWorkingPrecision::Float32,
                                    crate::EffectColorDomain::SceneLinearRgb,
                                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                                ),
                                mondrian_core::ImageSampling::UNIT_SQUARE,
                                &input,
                            ),
                            0,
                            WorkingColorSpace::LinearRec709,
                        )
                        .map(|output| {
                            output.boundary_values()[0].cpu_frame().unwrap().pixels().to_vec()
                        })
                        .map_err(|error| format!("{error:?}")),
                    _ => unreachable!(),
                };
                assert_eq!(input, [[0.25, 0.5, 0.75, 1.0]]);
                if budget == 95 {
                    assert!(result.is_err(), "{route}: {result:?}");
                    assert_eq!(factory.created.load(Ordering::SeqCst), 0);
                    for node in &graph.graph().nodes {
                        if let EffectGraphNodeKind::UnaryEffect {
                            op: EffectRenderOp::Custom { key, .. },
                            ..
                        } = &node.kind
                        {
                            assert!(
                                !effect_extension_runtime_status(key).expect("status").disabled
                            );
                        }
                    }
                } else {
                    assert_eq!(result.expect(route), [[1.0, 0.5, 0.75, 1.0]]);
                    let retained = if budget == 96 { 1 } else { 2 };
                    assert_eq!(session.diagnostics().processor_instances, retained);
                    assert_eq!(session.diagnostics().processor_bytes, retained * 64);
                    assert_eq!(factory.created.load(Ordering::SeqCst), 2);
                    assert_eq!(factory.dropped.load(Ordering::SeqCst), 2 - retained);
                }
            }
        }
    }

    #[test]
    fn later_recipe_budget_denial_precedes_all_instances_and_media_fetches() {
        struct CountingProvider(usize);
        impl EffectTemporalFrameProvider for CountingProvider {
            fn source_identity(
                &self,
            ) -> Result<EffectTemporalSourceIdentity, EffectTemporalFrameProviderError>
            {
                ConstantProvider.source_identity()
            }
            fn retained_coverage_bytes(&self) -> usize {
                0
            }
            fn copy_frame(
                &mut self,
                request: EffectTemporalFrameRequest,
                cancellation: &mondrian_core::ExecutionCancellationToken,
                destination: &mut Vec<[f32; 4]>,
            ) -> std::result::Result<(), EffectTemporalFrameProviderError> {
                self.0 += 1;
                ConstantProvider.copy_frame(request, cancellation, destination)
            }
        }
        for route in ["scalar", "temporal", "mixed"] {
            let first = Arc::new(ProbeFactory::default());
            let second = Arc::new(ProbeFactory {
                resident_charge: Some(128),
                ..ProbeFactory::default()
            });
            let keys = [
                register_probe_factory(Arc::clone(&first)),
                register_probe_factory(Arc::clone(&second)),
            ];
            let mut correction = EffectNode::with_defaults(EffectType::BasicCorrection);
            correction
                .set_static_value_by_parameter(
                    &EffectType::BasicCorrection.parameter_id("master_exposure").expect("exposure"),
                    mondrian_core::automation::PropertyValue::Float(0.5),
                )
                .expect("set GPU tail");
            let effects = [
                instantiate_effect_node(EffectType::External(keys[0].clone())).expect("first"),
                instantiate_effect_node(EffectType::External(keys[1].clone())).expect("second"),
                correction,
            ];
            let graph =
                PreparedEffectProgram::prepare(&effects, &[], WorkingColorSpace::LinearRec709)
                    .expect("prepare")
                    .evaluate(TimelineTime::ZERO)
                    .expect("compile");
            let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
                max_working_bytes: 159,
                ..EffectExecutionSessionConfig::default()
            });
            session.bind_generation(1);
            let input = [[0.25, 0.5, 0.75, 1.0]];
            let mut provider = CountingProvider(0);
            let denied = match route {
                "scalar" => session
                    .apply_compiled_rgba_f32(
                        crate::EffectFloatFrameView::new(
                            crate::EffectFrameExtent::new(1, 1),
                            crate::EffectValueFormat::new(
                                crate::EffectWorkingPrecision::Float32,
                                crate::EffectColorDomain::SceneLinearRgb,
                                mondrian_core::ColorFrameAlpha::StraightCoverage,
                            ),
                            mondrian_core::ImageSampling::UNIT_SQUARE,
                            &input,
                        ),
                        &graph,
                        0,
                        &mut crate::EffectProcessorControl::uncancelled(),
                    )
                    .is_err(),
                "temporal" => {
                    let request = EffectTemporalExecutionRequest::new(
                        1,
                        EffectExecutionContinuity::Continuous,
                        TimelineTime::ZERO,
                        EffectFrameExtent::new(1, 1),
                        mondrian_core::ImageSampling::UNIT_SQUARE,
                        EffectPixelRoi::new(0, 0, 1, 1),
                        mondrian_core::ExecutionCancellationToken::new(),
                    );
                    session.execute_temporal_f32(&graph, &request, &mut provider).is_err()
                }
                "mixed" => mixed_work(Arc::clone(&graph))
                    .execute_cpu_prefix_uncancelled(
                        &mut session,
                        1,
                        crate::EffectFloatFrameView::new(
                            crate::EffectFrameExtent::new(1, 1),
                            crate::EffectValueFormat::new(
                                crate::EffectWorkingPrecision::Float32,
                                crate::EffectColorDomain::SceneLinearRgb,
                                mondrian_core::ColorFrameAlpha::StraightCoverage,
                            ),
                            mondrian_core::ImageSampling::UNIT_SQUARE,
                            &input,
                        ),
                        0,
                        WorkingColorSpace::LinearRec709,
                    )
                    .is_err(),
                _ => unreachable!(),
            };
            assert!(denied, "{route}");
            assert_eq!(
                first.created.load(Ordering::SeqCst),
                0,
                "{route}: earlier recipe must not start"
            );
            assert_eq!(second.created.load(Ordering::SeqCst), 0, "{route}");
            assert_eq!(provider.0, 0, "{route}: media must not be fetched");
            assert_eq!(session.diagnostics().processor_instances, 0);
            for key in keys {
                let status = effect_extension_runtime_status(&key).expect("status");
                assert!(!status.disabled);
                assert_eq!(status.last_error, None);
            }
        }
    }

    #[test]
    fn working_budget_denial_preserves_definition_and_allows_reconfigured_retry() {
        let factory = Arc::new(ProbeFactory::default());
        let graph = graph(Arc::clone(&factory));
        let op = graph
            .graph()
            .nodes
            .iter()
            .find_map(|node| match &node.kind {
                EffectGraphNodeKind::UnaryEffect {
                    op: op @ EffectRenderOp::Custom { .. }, ..
                } => Some(op),
                _ => None,
            })
            .expect("operation");
        let EffectRenderOp::Custom { key, .. } = op else {
            unreachable!()
        };
        let mut config = EffectExecutionSessionConfig {
            max_working_bytes: 63,
            ..EffectExecutionSessionConfig::default()
        };
        let mut session = EffectExecutionSession::new(config);
        let original = coverage_frame(1, 1, vec![[0.25, 0.5, 0.75, 1.0]]);
        let mut pixels = original.clone();
        assert_eq!(
            crate::adjustment::apply_custom_render_op_f32(
                &mut pixels,
                op,
                0,
                Some(&mut session),
                16,
                &mut EffectProcessorControl::uncancelled()
            ),
            Err(EffectExecutionError::CustomProcessorBudgetExceeded {
                key: key.clone(),
                required_bytes: 64,
                budget_bytes: 31
            })
        );
        assert_eq!(pixels, original);
        assert_eq!(factory.created.load(Ordering::SeqCst), 0);
        let status = effect_extension_runtime_status(key).expect("runtime status");
        assert!(!status.disabled);
        assert_eq!(status.last_error, None);
        config.max_working_bytes = 128;
        session.reconfigure(config);
        crate::adjustment::apply_custom_render_op_f32(
            &mut pixels,
            op,
            0,
            Some(&mut session),
            16,
            &mut EffectProcessorControl::uncancelled(),
        )
        .expect("retry with sufficient grant");
        assert_eq!(pixels.pixels(), [[0.5, 0.5, 0.75, 1.0]]);
        assert_eq!(factory.created.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn oversized_optional_residency_bypasses_cache_and_active_charge_retires_siblings() {
        let concrete = Arc::new(ProbeFactory::default());
        let factory: Arc<dyn EffectFloatProcessorFactory> = concrete.clone();
        let mut bank = FloatProcessorResidency::default();
        let run = |bank: &mut FloatProcessorResidency, request, retention, working| {
            bank.process(
                &factory,
                request,
                1,
                8,
                retention,
                working,
                &mut coverage_frame(
                    request.width,
                    request.height,
                    vec![[0.25; 4]; request.width as usize * request.height as usize],
                ),
                &serde_json::json!({}),
                0,
                &mut EffectProcessorControl::uncancelled(),
            )
            .expect("admitted process");
        };
        let first = EffectFloatProcessorPreparation {
            project_geometry: None,
            input_role: crate::EffectFloatProcessorInputRole::SingleImage,
            format: crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            occurrence_id: EffectId::new().into(),
            width: 1,
            height: 1,
        };
        run(&mut bank, first, 63, 128);
        assert_eq!(bank.counts(), (0, 0));
        assert_eq!(concrete.created.load(Ordering::SeqCst), 1);
        assert_eq!(concrete.dropped.load(Ordering::SeqCst), 1);
        run(&mut bank, first, 256, 128);
        let second =
            EffectFloatProcessorPreparation { occurrence_id: EffectId::new().into(), ..first };
        run(&mut bank, second, 256, 128);
        assert_eq!(bank.counts(), (2, 128));
        let third =
            EffectFloatProcessorPreparation { occurrence_id: EffectId::new().into(), ..first };
        run(&mut bank, third, 256, 128);
        assert_eq!(bank.counts(), (2, 128));
        assert_eq!(concrete.dropped.load(Ordering::SeqCst), 2);
        assert!(!bank.entries.iter().any(|entry| entry.0.request == first));
        // Reuse under a smaller active grant must evict the other resident
        // before entering the cached instance, just like fresh preparation.
        run(&mut bank, third, 256, 64);
        assert_eq!(bank.counts(), (1, 64));
        assert_eq!(concrete.created.load(Ordering::SeqCst), 4);
        assert_eq!(concrete.dropped.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn residency_evicts_lru_revisions_and_uncached_instances() {
        let concrete = Arc::new(ProbeFactory::default());
        let factory: Arc<dyn EffectFloatProcessorFactory> = concrete.clone();
        let mut bank = FloatProcessorResidency::default();
        let first = EffectFloatProcessorPreparation {
            project_geometry: None,
            input_role: crate::EffectFloatProcessorInputRole::SingleImage,
            format: crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            occurrence_id: EffectId::new().into(),
            width: 1,
            height: 1,
        };
        let second =
            EffectFloatProcessorPreparation { occurrence_id: EffectId::new().into(), ..first };
        let third =
            EffectFloatProcessorPreparation { occurrence_id: EffectId::new().into(), ..first };
        let run = |bank: &mut FloatProcessorResidency, request, revision, count, bytes| {
            bank.process(
                &factory,
                request,
                revision,
                count,
                bytes,
                1024,
                &mut coverage_frame(
                    request.width,
                    request.height,
                    vec![[0.25; 4]; request.width as usize * request.height as usize],
                ),
                &serde_json::json!({}),
                0,
                &mut EffectProcessorControl::uncancelled(),
            )
            .expect("bounded processor");
        };
        run(&mut bank, first, 1, 2, 128);
        run(&mut bank, second, 1, 2, 128);
        run(&mut bank, first, 1, 2, 128);
        run(&mut bank, third, 1, 2, 128);
        assert_eq!(concrete.created.load(Ordering::SeqCst), 3);
        assert_eq!(concrete.dropped.load(Ordering::SeqCst), 1);
        assert!(bank.entries.iter().all(|entry| entry.0.request != second));
        run(&mut bank, first, 2, 2, 128);
        assert_eq!(concrete.created.load(Ordering::SeqCst), 4);
        assert_eq!(concrete.dropped.load(Ordering::SeqCst), 2);
        assert!(bank
            .entries
            .iter()
            .all(|entry| entry.0.request != first || entry.0.revision == 2));
        bank.trim(1, 64);
        assert_eq!(bank.counts(), (1, 64));
        bank.trim(0, 0);
        run(&mut bank, first, 2, 0, 0);
        assert_eq!(bank.counts(), (0, 0));
        assert_eq!(concrete.created.load(Ordering::SeqCst), 5);
        assert_eq!(concrete.dropped.load(Ordering::SeqCst), 5);
    }

    #[test]
    fn project_geometry_change_retires_same_raster_occurrence() {
        let concrete = Arc::new(ProbeFactory::default());
        let factory: Arc<dyn EffectFloatProcessorFactory> = concrete.clone();
        let mut bank = FloatProcessorResidency::default();
        let geometry = |width| {
            crate::EffectProjectGeometry::new(
                width,
                7,
                mondrian_core::SampleAspectRatio::new(2, 1).unwrap(),
            )
            .unwrap()
        };
        let request = EffectFloatProcessorPreparation {
            project_geometry: Some(geometry(10)),
            input_role: EffectFloatProcessorInputRole::SingleImage,
            format: crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            occurrence_id: EffectId::new().into(),
            width: 1,
            height: 1,
        };
        let run = |bank: &mut FloatProcessorResidency, request, seed| {
            bank.process(
                &factory,
                request,
                1,
                1,
                64,
                1024,
                &mut coverage_frame(1, 1, vec![[0.25, 0.5, 0.75, 1.0]]),
                &serde_json::json!({"gain": seed}),
                seed,
                &mut EffectProcessorControl::uncancelled(),
            )
            .expect("admitted invocation");
        };
        run(&mut bank, request, 0);
        run(&mut bank, request, 1);
        assert_eq!(concrete.created.load(Ordering::SeqCst), 1);
        assert_eq!(concrete.dropped.load(Ordering::SeqCst), 0);
        let changed =
            EffectFloatProcessorPreparation { project_geometry: Some(geometry(11)), ..request };
        run(&mut bank, changed, 2);
        assert_eq!(concrete.created.load(Ordering::SeqCst), 2);
        assert_eq!(concrete.dropped.load(Ordering::SeqCst), 1);
        assert_eq!(bank.entries.len(), 1);
        assert_eq!(bank.entries[0].0.request, changed);
        bank.trim(0, 0);
        assert_eq!(concrete.dropped.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn residency_rejects_ungranted_allocation_and_retires_errors_and_extent_changes() {
        let concrete = Arc::new(ProbeFactory::default());
        let factory: Arc<dyn EffectFloatProcessorFactory> = concrete.clone();
        let mut bank = FloatProcessorResidency::default();
        let request = EffectFloatProcessorPreparation {
            project_geometry: None,
            input_role: crate::EffectFloatProcessorInputRole::SingleImage,
            format: crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            occurrence_id: EffectId::new().into(),
            width: 1,
            height: 1,
        };
        let mut pixels = coverage_frame(1, 1, vec![[1.0; 4]]);
        assert!(bank
            .process(
                &factory,
                request,
                1,
                1,
                128,
                63,
                &mut pixels,
                &serde_json::json!({}),
                0,
                &mut EffectProcessorControl::uncancelled(),
            )
            .is_err());
        assert_eq!(concrete.created.load(Ordering::SeqCst), 0);
        bank.process(
            &factory,
            request,
            1,
            1,
            64,
            1024,
            &mut pixels,
            &serde_json::json!({}),
            0,
            &mut EffectProcessorControl::uncancelled(),
        )
        .expect("admit");
        assert!(bank
            .process(
                &factory,
                request,
                1,
                1,
                64,
                1024,
                &mut pixels,
                &serde_json::json!({"fail": true}),
                0,
                &mut EffectProcessorControl::uncancelled(),
            )
            .is_err());
        assert_eq!(bank.counts(), (0, 0));
        assert_eq!(concrete.dropped.load(Ordering::SeqCst), 1);
        pixels = coverage_frame(1, 1, vec![[1.0; 4]]);
        assert!(bank
            .process(
                &factory,
                request,
                1,
                1,
                64,
                1024,
                &mut pixels,
                &serde_json::json!({"resize": true}),
                0,
                &mut EffectProcessorControl::uncancelled(),
            )
            .is_err());
        assert_eq!(bank.counts(), (0, 0));
        pixels = coverage_frame(1, 1, vec![[1.0; 4]]);
        bank.process(
            &factory,
            request,
            1,
            1,
            64,
            1024,
            &mut pixels,
            &serde_json::json!({}),
            0,
            &mut EffectProcessorControl::uncancelled(),
        )
        .expect("recreate");
        pixels = coverage_frame(2, 1, vec![[1.0; 4]; 2]);
        let changed = EffectFloatProcessorPreparation { width: 2, ..request };
        bank.process(
            &factory,
            changed,
            1,
            1,
            64,
            1024,
            &mut pixels,
            &serde_json::json!({}),
            0,
            &mut EffectProcessorControl::uncancelled(),
        )
        .expect("changed extent");
        assert_eq!(bank.counts(), (1, 64));
        assert_eq!(concrete.dropped.load(Ordering::SeqCst), 3);
        bank.trim(0, 0);
        assert_eq!(bank.counts(), (0, 0));
    }
    #[derive(Debug, Default)]
    struct AssociationProbeFactory {
        calls: Arc<AtomicUsize>,
        created: Arc<AtomicUsize>,
        emission: Arc<AtomicBool>,
    }

    #[derive(Debug)]
    struct AssociationProbeInstance {
        calls: Arc<AtomicUsize>,
        emission: Arc<AtomicBool>,
    }

    impl EffectFloatProcessorFactory for AssociationProbeFactory {
        fn feedback_budget_bytes(&self) -> usize {
            0
        }
        fn alpha_contract(&self) -> EffectAlphaContract {
            EffectAlphaContract::NATIVE_FLOAT
        }
        fn storage(&self, _: EffectFloatProcessorSizing) -> Result<EffectFloatProcessorStorage> {
            EffectFloatProcessorStorage::new(64, 64)
        }
        fn prepare(
            &self,
            _: EffectFloatProcessorPreparation,
            control: &mut EffectProcessorControl<'_>,
        ) -> Result<Box<dyn EffectFloatProcessorInstance>> {
            control.check()?;
            self.created.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(AssociationProbeInstance {
                calls: Arc::clone(&self.calls),
                emission: Arc::clone(&self.emission),
            }))
        }
    }

    impl EffectFloatProcessorInstance for AssociationProbeInstance {
        fn process(
            &mut self,
            frame: &mut EffectFloatFrame,
            _: &serde_json::Value,
            _: i64,
            control: &mut EffectProcessorControl<'_>,
            _resources: &mut crate::EffectProcessorResources<'_>,
        ) -> std::result::Result<
            Option<crate::EffectProcessorFeedback>,
            crate::EffectProcessorInvocationError,
        > {
            control.check()?;
            self.calls.fetch_add(1, Ordering::SeqCst);
            let sample = if self.emission.load(Ordering::SeqCst) {
                [7.0, -3.0, 11.0, 0.0]
            } else {
                [0.25, 0.5, 0.75, 0.5]
            };
            frame.pixels_mut().fill(sample);
            frame.set_format_after_write(
                frame.format().with_alpha(mondrian_core::ColorFrameAlpha::PremultipliedFloat),
            );
            control.check()?;
            Ok(None)
        }
    }

    #[test]
    fn finite_coverage_frontier_refuses_emission_once_and_retains_valid_processor_state() {
        let factory = Arc::new(AssociationProbeFactory::default());
        factory.emission.store(true, Ordering::SeqCst);
        let key = format!("test.association-frontier.{}", EffectId::new());
        register_effect_definition(
            EffectDefinition::new(
                &key,
                "Association frontier",
                PropertyBag::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32,
                determinism: EffectDeterminism::Nondeterministic,
                roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
                ..EffectExecutionContract::IDENTITY
            })
            .with_extension_contract(
                EffectExtensionContract::new("1.0.0").with_runtime_failure_policy(
                    EffectExtensionRuntimeFailurePolicy::DisableDefinition,
                ),
            )
            .with_custom_float_processor_factory(
                Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
                None,
                EffectCachePolicy::Uncacheable,
                factory.clone(),
            ),
        )
        .expect("register typed probe");
        let native =
            instantiate_effect_node(EffectType::External(key.clone())).expect("native occurrence");
        let mut correction = EffectNode::with_defaults(EffectType::BasicCorrection);
        correction
            .set_static_value_by_parameter(
                &EffectType::BasicCorrection
                    .parameter_id("master_exposure")
                    .expect("exposure parameter"),
                mondrian_core::automation::PropertyValue::Float(0.5),
            )
            .expect("nonidentity GPU tail");
        let graph = PreparedEffectProgram::prepare(
            &[native, correction],
            &[],
            WorkingColorSpace::LinearRec709,
        )
        .expect("prepare providers")
        .evaluate(TimelineTime::ZERO)
        .expect("canonical compile");
        let work = mixed_work(graph);
        assert_eq!(work.cpu_nodes().len(), 1, "one actual native dispatch");
        assert_eq!(
            work.gpu_suffix().node_ids().len(),
            1,
            "one nonidentity GPU tail"
        );
        let input = coverage_frame(1, 1, vec![[0.25, 0.5, 0.75, 1.0]]);
        let mut session = EffectExecutionSession::default();
        session.bind_generation(17);
        assert!(matches!(
            work.execute_cpu_prefix_uncancelled(
                &mut session,
                17,
                input.view(),
                0,
                WorkingColorSpace::LinearRec709
            ),
            Err(PreparedHeterogeneousEffectWorkError::FrameContract(
                EffectFloatFrameError::AlphaConversion {
                    reason: EffectAlphaConversionFailure::ZeroAlphaEmission,
                    ..
                }
            ))
        ));
        assert_eq!(
            factory.calls.load(Ordering::SeqCst),
            1,
            "the failed route cannot replay a stateful provider"
        );
        assert_eq!(factory.created.load(Ordering::SeqCst), 1);
        assert_eq!(
            session.diagnostics().processor_instances,
            1,
            "valid raw native state is not a plugin failure"
        );
        let status = effect_extension_runtime_status(&key).expect("provider status");
        assert!(!status.disabled);
        assert_eq!(status.last_error, None);
        factory.emission.store(false, Ordering::SeqCst);
        let admitted = work
            .execute_cpu_prefix_uncancelled(
                &mut session,
                17,
                input.view(),
                1,
                WorkingColorSpace::LinearRec709,
            )
            .expect("ordinary native coverage materializes to the existing GPU route");
        assert_eq!(factory.calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            factory.created.load(Ordering::SeqCst),
            1,
            "same prepared native state survives route refusal"
        );
        assert_eq!(
            admitted.boundary_values()[0].cpu_frame().unwrap().pixels(),
            &[[0.5, 1.0, 1.5, 0.5]]
        );
        assert_eq!(
            admitted.boundary_values()[0].cpu_frame().unwrap().format().alpha(),
            mondrian_core::ColorFrameAlpha::StraightCoverage
        );
        assert_eq!(
            admitted.evidence().transfers()[0].alpha_admission(),
            EffectAlphaMaterializationAdmission::FiniteStraightCoverage
        );
    }

    #[derive(Debug, Default)]
    struct ResourceProbeFactory {
        created: Arc<AtomicUsize>,
        dropped: Arc<AtomicUsize>,
        dsp_calls: Arc<AtomicUsize>,
        observed_instance: Arc<AtomicUsize>,
        refuse: Arc<AtomicBool>,
        refusal_observed: Arc<AtomicBool>,
        requested_reusable: Arc<AtomicUsize>,
        requested_settled: Arc<AtomicUsize>,
        fail_idle_release: Arc<AtomicBool>,
    }

    #[derive(Debug)]
    struct ResourceProbeInstance {
        id: usize,
        dropped: Arc<AtomicUsize>,
        dsp_calls: Arc<AtomicUsize>,
        observed_instance: Arc<AtomicUsize>,
        refuse: Arc<AtomicBool>,
        refusal_observed: Arc<AtomicBool>,
        requested_reusable: Arc<AtomicUsize>,
        requested_settled: Arc<AtomicUsize>,
        fail_idle_release: Arc<AtomicBool>,
        reusable: usize,
        settled: usize,
    }

    impl Drop for ResourceProbeInstance {
        fn drop(&mut self) {
            self.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl EffectFloatProcessorFactory for ResourceProbeFactory {
        fn feedback_budget_bytes(&self) -> usize {
            0
        }
        fn alpha_contract(&self) -> EffectAlphaContract {
            EffectAlphaContract::STRAIGHT_COVERAGE
        }
        fn storage(&self, _: EffectFloatProcessorSizing) -> Result<EffectFloatProcessorStorage> {
            EffectFloatProcessorStorage::new(64, 64)
        }
        fn prepare(
            &self,
            _: EffectFloatProcessorPreparation,
            control: &mut EffectProcessorControl<'_>,
        ) -> Result<Box<dyn EffectFloatProcessorInstance>> {
            control.check()?;
            Ok(Box::new(ResourceProbeInstance {
                id: self.created.fetch_add(1, Ordering::SeqCst) + 1,
                dropped: self.dropped.clone(),
                dsp_calls: self.dsp_calls.clone(),
                observed_instance: self.observed_instance.clone(),
                refuse: self.refuse.clone(),
                refusal_observed: self.refusal_observed.clone(),
                requested_reusable: self.requested_reusable.clone(),
                requested_settled: self.requested_settled.clone(),
                fail_idle_release: self.fail_idle_release.clone(),
                reusable: 0,
                settled: 0,
            }))
        }
    }
    impl EffectFloatProcessorInstance for ResourceProbeInstance {
        fn active_peak_resident_bytes(&self) -> usize {
            self.settled
        }

        fn reusable_backing_bytes(&self) -> usize {
            self.reusable
        }

        fn release_idle_reusable_backing(&mut self) -> bool {
            if self.fail_idle_release.load(Ordering::SeqCst) {
                return false;
            }
            self.reusable = 0;
            true
        }

        fn process(
            &mut self,
            pixels: &mut EffectFloatFrame,
            _: &serde_json::Value,
            _: i64,
            control: &mut EffectProcessorControl<'_>,
            resources: &mut crate::EffectProcessorResources<'_>,
        ) -> std::result::Result<
            Option<crate::EffectProcessorFeedback>,
            crate::EffectProcessorInvocationError,
        > {
            control.check()?;
            self.observed_instance.store(self.id, Ordering::SeqCst);
            if self.refuse.load(Ordering::SeqCst) {
                self.refusal_observed.store(true, Ordering::SeqCst);
                return Err(EffectProcessorInvocationError::HostResourceRefused(
                    EffectProcessorHostResourceRefusal::OutputAllocation {
                        required_bytes: pixels.len() * 16,
                    },
                ));
            }
            let requested = self.requested_reusable.load(Ordering::SeqCst);
            if requested != 0
                && self.reusable == 0
                && resources.acquire_reusable_backing(requested, requested).is_ok()
            {
                self.reusable = requested;
            }
            self.settled = self.requested_settled.load(Ordering::SeqCst);
            self.dsp_calls.fetch_add(1, Ordering::SeqCst);
            pixels.pixels_mut()[0][0] *= 2.0;
            Ok(None)
        }
    }
    fn resource_request(frame: &EffectFloatFrame) -> EffectFloatProcessorPreparation {
        EffectFloatProcessorPreparation {
            project_geometry: None,
            input_role: crate::EffectFloatProcessorInputRole::SingleImage,
            occurrence_id: EffectId::new().into(),
            width: frame.width(),
            height: frame.height(),
            format: frame.format(),
        }
    }

    #[test]
    fn transient_admission_evicts_optional_siblings_and_counts_exact_granted_peak() {
        let provider = Arc::new(ProbeFactory::default());
        let factory: Arc<dyn EffectFloatProcessorFactory> = provider.clone();
        let mut bank = FloatProcessorResidency::default();
        let mut frame = coverage_frame(1, 1, vec![[0.25, 0.5, 0.75, 1.0]]);
        let mut control = EffectProcessorControl::uncancelled();
        let first = resource_request(&frame);
        let second = resource_request(&frame);
        assert_eq!(
            bank.process(
                &factory,
                first,
                1,
                2,
                128,
                200,
                &mut frame,
                &serde_json::json!({}),
                0,
                &mut control
            )
            .unwrap(),
            64
        );
        // Active64 + optional sibling64 leave72 immediately, but the complete
        // 136-byte request fits by evicting that optional sibling first.
        assert_eq!(
            bank.process(
                &factory,
                second,
                1,
                2,
                128,
                200,
                &mut frame,
                &serde_json::json!({"transient_bytes":136}),
                0,
                &mut control
            )
            .unwrap(),
            200
        );
        assert_eq!(bank.counts(), (1, 64));
        assert_eq!(provider.dropped.load(Ordering::SeqCst), 1);
        assert_eq!(provider.created.load(Ordering::SeqCst), 2);
        assert_eq!(
            bank.process(
                &factory,
                second,
                1,
                2,
                128,
                200,
                &mut frame,
                &serde_json::json!({"transient_bytes":32}),
                0,
                &mut control
            )
            .unwrap(),
            96
        );
        assert_eq!(
            provider.created.load(Ordering::SeqCst),
            2,
            "same owner remains reusable"
        );
    }

    #[test]
    fn transient_one_byte_short_refusal_retains_owner_without_processing_pixels() {
        let provider = Arc::new(ProbeFactory::default());
        let factory: Arc<dyn EffectFloatProcessorFactory> = provider.clone();
        let mut bank = FloatProcessorResidency::default();
        let original = coverage_frame(1, 1, vec![[0.25, 0.5, 0.75, 1.0]]);
        let request = resource_request(&original);
        let mut frame = original.clone();
        let mut control = EffectProcessorControl::uncancelled();
        let result = bank.process(
            &factory,
            request,
            1,
            1,
            64,
            200,
            &mut frame,
            &serde_json::json!({"transient_bytes":137}),
            0,
            &mut control,
        );
        assert!(matches!(
            result,
            Err(FloatProcessorError::Budget { required_bytes: 201, budget_bytes: 200 })
        ));
        assert_eq!(frame, original);
        assert_eq!(bank.counts(), (1, 64));
        assert_eq!(provider.created.load(Ordering::SeqCst), 1);
        assert_eq!(
            bank.process(
                &factory,
                request,
                1,
                1,
                64,
                200,
                &mut frame,
                &serde_json::json!({"transient_bytes":136}),
                0,
                &mut control
            )
            .unwrap(),
            200
        );
        assert_eq!(
            provider.created.load(Ordering::SeqCst),
            1,
            "preflight refusal did not quarantine/reprepare"
        );
    }

    #[test]
    fn transient_grants_do_not_escape_panics_or_forged_refusals() {
        let factory: Arc<dyn EffectFloatProcessorFactory> = Arc::new(ProbeFactory::default());
        let mut bank = FloatProcessorResidency::default();
        let mut frame = coverage_frame(1, 1, vec![[0.25, 0.5, 0.75, 1.0]]);
        let request = resource_request(&frame);
        let mut control = EffectProcessorControl::uncancelled();
        assert!(bank
            .process(
                &factory,
                request,
                1,
                1,
                64,
                100,
                &mut frame,
                &serde_json::json!({"forge_transient_refusal":true}),
                0,
                &mut control
            )
            .is_err());
        assert_eq!(bank.counts(), (0, 0));
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            bank.process(
                &factory,
                request,
                1,
                1,
                64,
                100,
                &mut frame,
                &serde_json::json!({"transient_bytes":36,"panic":true}),
                0,
                &mut control,
            )
        }));
        assert!(panic.is_err());
        assert!(control.current_occurrence.is_none());
        assert_eq!(bank.counts(), (0, 0));
        assert_eq!(
            bank.process(
                &factory,
                request,
                1,
                1,
                64,
                100,
                &mut frame,
                &serde_json::json!({"transient_bytes":36}),
                0,
                &mut control
            )
            .unwrap(),
            100
        );
    }

    #[test]
    fn host_resource_refusal_retains_exact_bank_owner_without_pixels_or_dsp_advance() {
        let provider = Arc::new(ResourceProbeFactory::default());
        provider.refuse.store(true, Ordering::SeqCst);
        let factory: Arc<dyn EffectFloatProcessorFactory> = provider.clone();
        let original = coverage_frame(1, 1, vec![[0.25, 0.5, 0.75, 1.0]]);
        let request = resource_request(&original);
        let mut frame = original.clone();
        let mut bank = FloatProcessorResidency::default();
        let result = bank.process(
            &factory,
            request,
            77,
            1,
            64,
            64,
            &mut frame,
            &serde_json::json!({}),
            0,
            &mut EffectProcessorControl::uncancelled(),
        );
        let Err(FloatProcessorError::HostResourceRefused(receipt)) = result else {
            panic!("typed pre-execution refusal required");
        };
        assert_eq!(receipt.preparation, request);
        assert_eq!(receipt.provider_revision, 77);
        assert_eq!(receipt.retention, EffectProcessorRetention::Retained);
        assert_eq!(
            receipt.refusal,
            EffectProcessorHostResourceRefusal::OutputAllocation { required_bytes: 16 }
        );
        assert_eq!(frame, original);
        assert_eq!(bank.counts(), (1, 64));
        assert_eq!(provider.dsp_calls.load(Ordering::SeqCst), 0);
        assert_eq!(provider.dropped.load(Ordering::SeqCst), 0);
        provider.refuse.store(false, Ordering::SeqCst);
        assert_eq!(
            bank.process(
                &factory,
                request,
                77,
                1,
                64,
                64,
                &mut frame,
                &serde_json::json!({"author_changed": true}),
                1,
                &mut EffectProcessorControl::uncancelled()
            )
            .expect("same owner after allocator recovery"),
            64
        );
        assert_eq!(provider.created.load(Ordering::SeqCst), 1);
        assert_eq!(provider.observed_instance.load(Ordering::SeqCst), 1);
        assert_eq!(provider.dsp_calls.load(Ordering::SeqCst), 1);
        assert_eq!(frame.pixels(), [[0.5, 0.5, 0.75, 1.0]]);
        // A changed immutable provider revision legitimately replaces the
        // instance; an old Retained receipt must not imply eternal identity.
        frame = original;
        bank.process(
            &factory,
            request,
            78,
            1,
            64,
            64,
            &mut frame,
            &serde_json::json!({}),
            2,
            &mut EffectProcessorControl::uncancelled(),
        )
        .expect("new recipe revision");
        assert_eq!(provider.created.load(Ordering::SeqCst), 2);
        assert_eq!(provider.observed_instance.load(Ordering::SeqCst), 2);
        assert_eq!(provider.dropped.load(Ordering::SeqCst), 1);
        bank.clear();
        assert_eq!(provider.dropped.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn host_resource_refusal_uses_unchanged_optional_count_and_byte_eviction_policy() {
        for (count_grant, bytes_grant) in [(0, 64), (1, 63)] {
            let provider = Arc::new(ResourceProbeFactory::default());
            provider.refuse.store(true, Ordering::SeqCst);
            let factory: Arc<dyn EffectFloatProcessorFactory> = provider.clone();
            let mut frame = coverage_frame(1, 1, vec![[0.25, 0.5, 0.75, 1.0]]);
            let original = frame.clone();
            let request = resource_request(&frame);
            let mut bank = FloatProcessorResidency::default();
            let result = bank.process(
                &factory,
                request,
                9,
                count_grant,
                bytes_grant,
                64,
                &mut frame,
                &serde_json::json!({}),
                0,
                &mut EffectProcessorControl::uncancelled(),
            );
            assert!(matches!(
                result,
                Err(FloatProcessorError::HostResourceRefused(
                    EffectProcessorHostResourceRefusalReceipt {
                        retention: EffectProcessorRetention::Evicted,
                        ..
                    }
                ))
            ));
            assert_eq!(bank.counts(), (0, 0));
            assert_eq!(frame, original);
            assert_eq!(
                provider.dropped.load(Ordering::SeqCst),
                1,
                "eviction must already be real when reported"
            );
            assert_eq!(provider.dsp_calls.load(Ordering::SeqCst), 0);
            provider.refuse.store(false, Ordering::SeqCst);
            bank.process(
                &factory,
                request,
                9,
                count_grant,
                bytes_grant,
                64,
                &mut frame,
                &serde_json::json!({}),
                1,
                &mut EffectProcessorControl::uncancelled(),
            )
            .expect("new owner under active grant");
            assert_eq!(provider.created.load(Ordering::SeqCst), 2);
            assert_eq!(provider.observed_instance.load(Ordering::SeqCst), 2);
            assert_eq!(provider.dsp_calls.load(Ordering::SeqCst), 1);
            assert_eq!(provider.dropped.load(Ordering::SeqCst), 2);
        }
    }

    #[test]
    fn host_resource_refusal_does_not_keep_an_instance_after_scheduler_stop() {
        for reason in [
            EffectProcessorStopReason::Canceled,
            EffectProcessorStopReason::DeadlineExpired,
        ] {
            let provider = Arc::new(ResourceProbeFactory::default());
            provider.refuse.store(true, Ordering::SeqCst);
            let observed = provider.refusal_observed.clone();
            let factory: Arc<dyn EffectFloatProcessorFactory> = provider.clone();
            let mut frame = coverage_frame(1, 1, vec![[0.25, 0.5, 0.75, 1.0]]);
            let original = frame.clone();
            let request = resource_request(&frame);
            let mut bank = FloatProcessorResidency::default();
            let mut checkpoint = || observed.load(Ordering::SeqCst).then_some(reason);
            let mut control = EffectProcessorControl::new(&mut checkpoint);
            let result = bank.process(
                &factory,
                request,
                7,
                1,
                64,
                64,
                &mut frame,
                &serde_json::json!({}),
                0,
                &mut control,
            );
            assert!(matches!(
                result,
                Err(FloatProcessorError::Processor(MondrianError::Cancelled))
            ));
            assert_eq!(control.stop_reason(), Some(reason));
            assert_eq!(frame, original);
            assert_eq!(bank.counts(), (0, 0));
            assert_eq!(provider.dropped.load(Ordering::SeqCst), 1);
            assert_eq!(provider.dsp_calls.load(Ordering::SeqCst), 0);
        }
    }

    fn resource_graph(
        provider: Arc<ResourceProbeFactory>,
        gpu_tail: bool,
    ) -> (Arc<CompiledEffectGraph>, String) {
        let key = format!("test.host-resource.{}", EffectId::new());
        register_effect_definition(
            EffectDefinition::new(
                &key,
                "Resource admission",
                PropertyBag::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32,
                determinism: EffectDeterminism::Nondeterministic,
                roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
                ..EffectExecutionContract::IDENTITY
            })
            .with_extension_contract(
                EffectExtensionContract::new("1.0.0").with_runtime_failure_policy(
                    EffectExtensionRuntimeFailurePolicy::DisableDefinition,
                ),
            )
            .with_custom_float_processor_factory(
                Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
                None,
                EffectCachePolicy::Uncacheable,
                provider,
            ),
        )
        .expect("registered bounded provider");
        let mut nodes =
            vec![instantiate_effect_node(EffectType::External(key.clone()))
                .expect("native occurrence")];
        if gpu_tail {
            let mut correction = EffectNode::with_defaults(EffectType::BasicCorrection);
            correction
                .set_static_value_by_parameter(
                    &EffectType::BasicCorrection.parameter_id("master_exposure").expect("exposure"),
                    mondrian_core::automation::PropertyValue::Float(0.5),
                )
                .expect("actual GPU tail");
            nodes.push(correction);
        }
        let graph = PreparedEffectProgram::prepare(&nodes, &[], WorkingColorSpace::LinearRec709)
            .expect("prepare")
            .evaluate(TimelineTime::ZERO)
            .expect("compile");
        (graph, key)
    }

    #[test]
    fn public_scalar_and_heterogeneous_graph_preserve_resource_refusal_without_quarantine_or_replay(
    ) {
        for mixed in [false, true] {
            let provider = Arc::new(ResourceProbeFactory::default());
            provider.refuse.store(true, Ordering::SeqCst);
            let (graph, key) = resource_graph(provider.clone(), mixed);
            let original = coverage_frame(1, 1, vec![[0.25, 0.5, 0.75, 1.0]]);
            let mut session = EffectExecutionSession::default();
            session.bind_generation(77);
            let receipt = if mixed {
                let result = mixed_work(graph.clone()).execute_cpu_prefix_uncancelled(
                    &mut session,
                    77,
                    original.view(),
                    0,
                    WorkingColorSpace::LinearRec709,
                );
                let Err(PreparedHeterogeneousEffectWorkError::CustomProcessor(
                    EffectExecutionError::ProcessorHostResourceRefused { key: observed, receipt },
                )) = result
                else {
                    panic!("typed heterogeneous refusal required");
                };
                assert_eq!(observed, key);
                receipt
            } else {
                let result = session.apply_compiled_rgba_f32(
                    original.view(),
                    &graph,
                    0,
                    &mut EffectProcessorControl::uncancelled(),
                );
                let Err(EffectFloatExecutionError::CustomProcessor(
                    EffectExecutionError::ProcessorHostResourceRefused { key: observed, receipt },
                )) = result
                else {
                    panic!("typed scalar refusal required");
                };
                assert_eq!(observed, key);
                receipt
            };
            assert_eq!(receipt.retention, EffectProcessorRetention::Retained);
            assert_eq!(session.diagnostics().processor_instances, 1);
            assert_eq!(provider.created.load(Ordering::SeqCst), 1);
            assert_eq!(provider.dsp_calls.load(Ordering::SeqCst), 0);
            let status = effect_extension_runtime_status(&key).expect("availability");
            assert!(!status.disabled);
            assert_eq!(status.last_error, None);
            provider.refuse.store(false, Ordering::SeqCst);
            if mixed {
                let output = mixed_work(graph)
                    .execute_cpu_prefix_uncancelled(
                        &mut session,
                        77,
                        original.view(),
                        1,
                        WorkingColorSpace::LinearRec709,
                    )
                    .expect("same owned processor resumes a new invocation");
                assert_eq!(
                    output.boundary_values()[0].cpu_frame().unwrap().pixels(),
                    [[0.5, 0.5, 0.75, 1.0]]
                );
            } else {
                let output = session
                    .apply_compiled_rgba_f32(
                        original.view(),
                        &graph,
                        1,
                        &mut EffectProcessorControl::uncancelled(),
                    )
                    .expect("same owned processor resumes a new invocation");
                assert_eq!(output.pixels(), [[0.5, 0.5, 0.75, 1.0]]);
            }
            assert_eq!(provider.created.load(Ordering::SeqCst), 1);
            assert_eq!(
                provider.dsp_calls.load(Ordering::SeqCst),
                1,
                "one fresh invocation, no automatic replay"
            );
            assert_eq!(provider.observed_instance.load(Ordering::SeqCst), 1);
            assert_eq!(original.pixels(), [[0.25, 0.5, 0.75, 1.0]]);
        }
    }
    #[derive(Debug)]
    struct StorageProbeFactory {
        active: usize,
        retained: usize,
        calls: Arc<AtomicUsize>,
        lifecycle: Arc<ResourceProbeFactory>,
    }

    impl EffectFloatProcessorFactory for StorageProbeFactory {
        fn alpha_contract(&self) -> EffectAlphaContract {
            EffectAlphaContract::IDENTITY
        }
        fn feedback_budget_bytes(&self) -> usize {
            0
        }
        fn storage(&self, _: EffectFloatProcessorSizing) -> Result<EffectFloatProcessorStorage> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            EffectFloatProcessorStorage::new(self.active, self.retained)
        }
        fn prepare(
            &self,
            request: EffectFloatProcessorPreparation,
            control: &mut EffectProcessorControl<'_>,
        ) -> Result<Box<dyn EffectFloatProcessorInstance>> {
            self.lifecycle.prepare(request, control)
        }
    }

    fn storage_provider(
        active: usize,
        retained: usize,
    ) -> (
        Arc<dyn EffectFloatProcessorFactory>,
        Arc<StorageProbeFactory>,
    ) {
        let concrete = Arc::new(StorageProbeFactory {
            active,
            retained,
            calls: Arc::new(AtomicUsize::new(0)),
            lifecycle: Arc::new(ResourceProbeFactory::default()),
        });
        (concrete.clone(), concrete)
    }

    #[allow(clippy::too_many_arguments)]
    fn storage_call(
        bank: &mut FloatProcessorResidency,
        factory: &Arc<dyn EffectFloatProcessorFactory>,
        request: EffectFloatProcessorPreparation,
        revision: u64,
        retained_ceiling: usize,
        working: usize,
        pixels: &mut EffectFloatFrame,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<usize, FloatProcessorError> {
        bank.process(
            factory,
            request,
            revision,
            4,
            retained_ceiling,
            working,
            pixels,
            &serde_json::json!({}),
            0,
            control,
        )
    }

    #[test]
    fn reusable_backing_yields_to_the_working_budget_without_replacing_the_owner() {
        let (provider, probe) = storage_provider(64, 40);
        let backing = 19;
        probe.lifecycle.requested_reusable.store(backing, Ordering::SeqCst);
        let mut bank = FloatProcessorResidency::default();
        let mut pixels = coverage_frame(1, 1, vec![[0.125, 0.5, 0.75, 1.0]]);
        let request = resource_request(&pixels);
        let mut run = |bank: &mut FloatProcessorResidency, working| {
            storage_call(
                bank,
                &provider,
                request,
                0,
                probe.retained + backing,
                working,
                &mut pixels,
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap()
        };
        let expanded = probe.active + backing;
        assert_eq!(run(&mut bank, expanded), expanded);
        assert_eq!(bank.counts(), (1, probe.retained + backing));
        assert_eq!(run(&mut bank, expanded), expanded);
        assert_eq!(run(&mut bank, probe.active), probe.active);
        assert_eq!(bank.counts(), (1, probe.retained));
        assert_eq!(probe.lifecycle.created.load(Ordering::SeqCst), 1);
        assert_eq!(probe.lifecycle.dropped.load(Ordering::SeqCst), 0);
        assert_eq!(probe.lifecycle.dsp_calls.load(Ordering::SeqCst), 3);
        assert_eq!(run(&mut bank, expanded), expanded);
        assert_eq!(bank.counts(), (1, probe.retained + backing));
        assert_eq!(
            bank.admit_working(probe.retained, 0).unwrap(),
            probe.retained
        );
        assert_eq!(bank.counts(), (1, probe.retained));
        assert_eq!(probe.lifecycle.created.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn failed_idle_release_replaces_the_retired_owner_before_processing() {
        let (provider, probe) = storage_provider(64, 40);
        let backing = 19;
        probe.lifecycle.requested_reusable.store(backing, Ordering::SeqCst);
        let mut bank = FloatProcessorResidency::default();
        let mut pixels = coverage_frame(1, 1, vec![[0.125, 0.5, 0.75, 1.0]]);
        let request = resource_request(&pixels);
        let mut run = |bank: &mut FloatProcessorResidency, working| {
            storage_call(
                bank,
                &provider,
                request,
                0,
                probe.retained + backing,
                working,
                &mut pixels,
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap()
        };
        run(&mut bank, probe.active + backing);
        assert_eq!(bank.counts(), (1, probe.retained + backing));
        probe.lifecycle.fail_idle_release.store(true, Ordering::SeqCst);
        run(&mut bank, probe.active);
        assert_eq!(bank.counts(), (1, probe.retained));
        assert_eq!(probe.lifecycle.created.load(Ordering::SeqCst), 2);
        assert_eq!(probe.lifecycle.dropped.load(Ordering::SeqCst), 1);
        assert_eq!(probe.lifecycle.observed_instance.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn settled_active_storage_is_charged_once_on_reuse_and_updates_the_idle_charge() {
        let (factory, probe) = storage_provider(64, 40);
        let payload = 19;
        let mut bank = FloatProcessorResidency::default();
        let mut frame = coverage_frame(1, 1, vec![[0.125, 0.5, 0.75, 1.0]]);
        let request = resource_request(&frame);
        let mut render = |bank: &mut FloatProcessorResidency| {
            storage_call(
                bank,
                &factory,
                request,
                0,
                probe.retained + payload,
                probe.active,
                &mut frame,
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap()
        };
        probe.lifecycle.requested_settled.store(payload, Ordering::SeqCst);
        assert_eq!(render(&mut bank), probe.active);
        assert_eq!(bank.counts(), (1, probe.retained + payload));
        assert_eq!(render(&mut bank), probe.active);
        assert_eq!(bank.counts(), (1, probe.retained + payload));
        probe.lifecycle.requested_settled.store(0, Ordering::SeqCst);
        assert_eq!(render(&mut bank), probe.active);
        assert_eq!(bank.counts(), (1, probe.retained));
        assert_eq!(probe.lifecycle.created.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn transient_admission_reclaims_only_released_active_backing() {
        let pixels = coverage_frame(1, 1, vec![[0.125, 0.5, 0.75, 1.0]]);
        let request = resource_request(&pixels);
        let mut bank = FloatProcessorResidency::default();
        let base = pixels.retained_bytes();
        let reusable = pixels.retained_bytes();
        let working = base + reusable;
        let mut control = EffectProcessorControl::uncancelled();
        let borrowed = Arc::new(AtomicBool::new(true));
        let observed = Arc::clone(&borrowed);
        let (_, peak, _, _, retained) = bank.invoke_with_resources(
            (request, 0),
            (0, 0),
            working,
            working,
            working,
            reusable,
            None,
            None,
            &mut control,
            |_, resources| {
                resources.set_reusable_backing_reclaimer(move || {
                    if observed.load(Ordering::SeqCst) {
                        0
                    } else {
                        reusable
                    }
                });
                assert!(resources.acquire_transient(reusable).is_err());
                borrowed.store(false, Ordering::SeqCst);
                assert!(resources.acquire_transient(reusable + 1).is_err());
                assert_eq!(resources.active_bytes, working);
                resources.acquire_transient(reusable).unwrap();
                assert_eq!(resources.active_bytes, base);
            },
        );
        assert_eq!(peak, working);
        assert_eq!(retained, 0);
    }

    #[test]
    fn builtin_only_frame_reclaims_shared_bytes_left_without_an_instance() {
        let input = coverage_frame(4, 1, vec![[0.25, 0.5, 0.75, 1.0]; 4]);
        let working = input.retained_bytes();
        let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
            max_processor_instances: 1,
            max_processor_bytes: working,
            ..EffectExecutionSessionConfig::uncached(working)
        });
        let mut control = EffectProcessorControl::uncancelled();
        session.processors.invoke_with_resources(
            (resource_request(&input), 0),
            (1, working),
            0,
            working,
            0,
            0,
            None,
            None,
            &mut control,
            |_, resources| resources.offer_shared_backing(0, || [0u8; 8]),
        );
        assert_eq!(session.diagnostics().processor_instances, 0);
        assert!(session.diagnostics().processor_bytes > 0);
        let output = session
            .apply_compiled_rgba_f32(
                input.view(),
                &identity_compiled_effect_graph().unwrap(),
                0,
                &mut control,
            )
            .unwrap();
        assert_eq!(output.pixels(), input.pixels());
        assert_eq!(session.diagnostics().processor_bytes, 0);
    }

    #[test]
    fn shared_backing_is_optional_and_reclaimable_inside_a_borrowed_bank() {
        let pixels = coverage_frame(1, 1, vec![[0.5; 4]]);
        let request = resource_request(&pixels);
        let active = pixels.retained_bytes();
        let payload = [7u8; 32];
        let charge = std::mem::size_of_val(&payload) + 2 * std::mem::size_of::<usize>();
        let total = active + charge;
        for (limits, working, allowed) in [
            ((0, total), total, false),
            ((1, total - 1), total, false),
            ((1, total), total - 1, false),
            ((1, total), total, true),
        ] {
            let mut bank = FloatProcessorResidency::default();
            let (_, peak, refused, _, grant) = bank.invoke_with_resources(
                (request, 0),
                limits,
                active,
                working,
                active,
                0,
                None,
                None,
                &mut EffectProcessorControl::uncancelled(),
                |_, resources| {
                    resources.offer_shared_backing(usize::MAX, || unreachable!());
                    resources.offer_shared_backing(0, || payload);
                    let loan = resources.shared_backing::<[u8; 32]>();
                    assert_eq!(loan.as_deref(), allowed.then_some(&payload));
                    assert!(resources.shared_backing::<usize>().is_none());
                    if allowed {
                        resources.offer_shared_backing(0, || unreachable!());
                        assert_eq!(resources.bank.counts(), (0, charge));
                        assert!(!resources.bank.release_shared_backing());
                        drop(loan);
                        // A nested execution sees the same bank, even while its
                        // parent is outside the queue of idle instances.
                        assert_eq!(resources.bank.admit_working(charge, charge), Ok(charge));
                        assert!(resources.shared_backing::<[u8; 32]>().is_none());
                    }
                    resources.acquire_transient(working - active).unwrap();
                },
            );
            assert_eq!((peak, refused, grant), (working, None, 0));
            assert_eq!(bank.counts(), (0, 0));
        }
    }

    #[test]
    fn newly_admitted_active_backing_limits_later_work_until_release() {
        let pixels = coverage_frame(1, 1, vec![[0.125, 0.5, 0.75, 1.0]]);
        let request = resource_request(&pixels);
        let backing = pixels.retained_bytes();
        let available = backing * 4;
        let mut bank = FloatProcessorResidency::default();
        let mut control = EffectProcessorControl::uncancelled();
        let (_, peak, _, _, grant) = bank.invoke_with_resources(
            (request, 0),
            (1, available),
            backing,
            available,
            backing,
            0,
            None,
            None,
            &mut control,
            |_, resources| {
                resources.acquire_active_reusable_growth(backing, backing * 3).unwrap();
                assert!(resources.acquire_transient(backing * 2 + 1).is_err());
                resources.acquire_transient(backing * 2).unwrap();
                resources.release_active_reusable_backing(backing);
                resources.acquire_transient(backing * 3).unwrap();
            },
        );
        assert_eq!(peak, available);
        assert_eq!(grant, 0);
    }

    #[test]
    fn image_output_admission_can_decline_optional_backing() {
        let pixels = coverage_frame(1, 1, vec![[0.125, 0.5, 0.75, 1.0]]);
        let request = resource_request(&pixels);
        let output = pixels.retained_bytes();
        let backing = output * 2;
        let working = output + backing;
        for (limit, expected_retained) in [(backing - 1, 0), (backing, backing)] {
            let mut bank = FloatProcessorResidency::default();
            let (retained, peak, refused, returned, grant) = bank.invoke_with_resources(
                (request, 0),
                (1, limit),
                0,
                working,
                0,
                0,
                None,
                None,
                &mut EffectProcessorControl::uncancelled(),
                |_, resources| {
                    resources
                        .acquire_image_output_retaining_backing(output, working, backing)
                        .unwrap()
                },
            );
            assert_eq!(retained, expected_retained != 0);
            assert_eq!(
                (peak, refused, returned, grant),
                (working, None, Some(output), expected_retained)
            );
        }
    }

    #[test]
    fn processor_storage_contract_rejects_retained_above_active_without_clamp() {
        assert!(EffectFloatProcessorStorage::new(31, 32).is_err());
        let equal =
            EffectFloatProcessorStorage::new(usize::MAX, usize::MAX).expect("checked bounds");
        assert_eq!(
            (equal.active_peak_bytes(), equal.retained_bytes()),
            (usize::MAX, usize::MAX)
        );
        let empty = EffectFloatProcessorStorage::new(0, 0).expect("zero declared owners");
        assert_eq!((empty.active_peak_bytes(), empty.retained_bytes()), (0, 0));
    }

    #[test]
    fn processor_storage_checked_peak_and_retained_sums_do_not_wrap_at_usize_limit() {
        let (large, large_probe) = storage_provider(usize::MAX, usize::MAX - 1);
        let (small, small_probe) = storage_provider(1, 1);
        let mut bank = FloatProcessorResidency::default();
        let mut pixels = coverage_frame(1, 1, vec![[0.125, 0.5, 0.75, 1.0]]);
        let first = resource_request(&pixels);
        let second = resource_request(&pixels);
        assert_eq!(
            storage_call(
                &mut bank,
                &large,
                first,
                0,
                usize::MAX,
                usize::MAX,
                &mut pixels,
                &mut EffectProcessorControl::uncancelled()
            )
            .expect("largest conservative declaration"),
            usize::MAX
        );
        assert_eq!(bank.counts(), (1, usize::MAX - 1));
        assert_eq!(
            storage_call(
                &mut bank,
                &small,
                second,
                0,
                usize::MAX,
                usize::MAX,
                &mut pixels,
                &mut EffectProcessorControl::uncancelled()
            )
            .expect("exact remaining sibling headroom"),
            usize::MAX
        );
        assert_eq!(bank.counts(), (2, usize::MAX));
        bank.trim(1, usize::MAX);
        assert_eq!(bank.counts(), (1, 1));
        assert_eq!(large_probe.lifecycle.dropped.load(Ordering::SeqCst), 1);
        bank.clear();
        assert_eq!(bank.counts(), (0, 0));
        assert_eq!(small_probe.lifecycle.dropped.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn processor_storage_uses_active_admission_and_retained_bank_on_cold_and_reused_calls() {
        let (provider, probe) = storage_provider(80, 32);
        let mut bank = FloatProcessorResidency::default();
        let mut pixels = coverage_frame(1, 1, vec![[0.25, 0.5, 0.75, 1.0]]);
        let request = resource_request(&pixels);
        assert!(matches!(
            storage_call(
                &mut bank,
                &provider,
                request,
                0,
                32,
                79,
                &mut pixels,
                &mut EffectProcessorControl::uncancelled()
            ),
            Err(FloatProcessorError::Budget { required_bytes: 80, budget_bytes: 79 })
        ));
        assert_eq!(probe.lifecycle.created.load(Ordering::SeqCst), 0);
        assert_eq!(probe.lifecycle.dsp_calls.load(Ordering::SeqCst), 0);
        assert_eq!(bank.counts(), (0, 0));
        assert_eq!(
            storage_call(
                &mut bank,
                &provider,
                request,
                0,
                32,
                80,
                &mut pixels,
                &mut EffectProcessorControl::uncancelled()
            )
            .expect("active admitted"),
            80
        );
        assert_eq!(bank.counts(), (1, 32));
        let before = pixels.pixels().to_vec();
        assert!(matches!(
            storage_call(
                &mut bank,
                &provider,
                request,
                0,
                32,
                79,
                &mut pixels,
                &mut EffectProcessorControl::uncancelled()
            ),
            Err(FloatProcessorError::Budget { required_bytes: 80, budget_bytes: 79 })
        ));
        assert_eq!(
            pixels.pixels(),
            before.as_slice(),
            "pre-DSP refusal is atomic"
        );
        assert_eq!(probe.lifecycle.dsp_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            bank.counts(),
            (1, 32),
            "valid idle owner fits both remaining ceilings"
        );
        storage_call(
            &mut bank,
            &provider,
            request,
            0,
            32,
            80,
            &mut pixels,
            &mut EffectProcessorControl::uncancelled(),
        )
        .expect("retry next authorized call");
        assert_eq!(probe.lifecycle.created.load(Ordering::SeqCst), 1);
        assert_eq!(probe.lifecycle.dsp_calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            probe.calls.load(Ordering::SeqCst),
            4,
            "reuse cannot bypass active sizing"
        );
        assert!(matches!(
            storage_call(
                &mut bank,
                &provider,
                request,
                0,
                32,
                31,
                &mut pixels,
                &mut EffectProcessorControl::uncancelled()
            ),
            Err(FloatProcessorError::Budget { .. })
        ));
        assert_eq!(
            bank.counts(),
            (0, 0),
            "retained backing cannot exceed current working grant"
        );
        assert_eq!(probe.lifecycle.dropped.load(Ordering::SeqCst), 1);
        assert_eq!(probe.lifecycle.dsp_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn processor_storage_counts_only_retained_siblings_in_exact_active_peak() {
        let (provider, probe) = storage_provider(80, 32);
        let mut bank = FloatProcessorResidency::default();
        let mut pixels = coverage_frame(1, 1, vec![[0.125, 0.5, 0.75, 1.0]]);
        let first = resource_request(&pixels);
        let second = resource_request(&pixels);
        assert_eq!(
            storage_call(
                &mut bank,
                &provider,
                first,
                0,
                64,
                112,
                &mut pixels,
                &mut EffectProcessorControl::uncancelled()
            )
            .expect("first"),
            80
        );
        assert_eq!(
            storage_call(
                &mut bank,
                &provider,
                second,
                0,
                64,
                112,
                &mut pixels,
                &mut EffectProcessorControl::uncancelled()
            )
            .expect("second"),
            112
        );
        assert_eq!(bank.counts(), (2, 64));
        assert_eq!(
            storage_call(
                &mut bank,
                &provider,
                first,
                0,
                64,
                100,
                &mut pixels,
                &mut EffectProcessorControl::uncancelled()
            )
            .expect("evict sibling before active work"),
            80
        );
        assert_eq!(bank.counts(), (1, 32));
        assert_eq!(probe.lifecycle.created.load(Ordering::SeqCst), 2);
        assert_eq!(probe.lifecycle.dropped.load(Ordering::SeqCst), 1);
        assert_eq!(probe.lifecycle.dsp_calls.load(Ordering::SeqCst), 3);
        bank.trim(4, 31);
        assert_eq!(bank.counts(), (0, 0));
        assert_eq!(probe.lifecycle.dropped.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn processor_storage_optional_undergrant_never_rejects_admitted_execution() {
        let (provider, probe) = storage_provider(80, 32);
        let mut bank = FloatProcessorResidency::default();
        let mut pixels = coverage_frame(1, 1, vec![[0.125, 0.5, 0.75, 1.0]]);
        let request = resource_request(&pixels);
        for ceiling in [31, 0] {
            assert_eq!(
                storage_call(
                    &mut bank,
                    &provider,
                    request,
                    0,
                    ceiling,
                    80,
                    &mut pixels,
                    &mut EffectProcessorControl::uncancelled()
                )
                .expect("cold active call"),
                80
            );
            assert_eq!(bank.counts(), (0, 0));
        }
        assert_eq!(probe.lifecycle.created.load(Ordering::SeqCst), 2);
        assert_eq!(probe.lifecycle.dropped.load(Ordering::SeqCst), 2);
        assert_eq!(probe.lifecycle.dsp_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn processor_storage_pre_dsp_host_refusal_uses_the_same_retained_owner_authority() {
        let (provider, probe) = storage_provider(80, 32);
        probe.lifecycle.refuse.store(true, Ordering::SeqCst);
        let mut bank = FloatProcessorResidency::default();
        let mut pixels = coverage_frame(1, 1, vec![[0.125, 0.5, 0.75, 1.0]]);
        let request = resource_request(&pixels);
        for (ceiling, expected) in [
            (32, EffectProcessorRetention::Retained),
            (31, EffectProcessorRetention::Evicted),
        ] {
            let before = pixels.pixels().to_vec();
            let receipt = match storage_call(
                &mut bank,
                &provider,
                request,
                7,
                ceiling,
                80,
                &mut pixels,
                &mut EffectProcessorControl::uncancelled(),
            ) {
                Err(FloatProcessorError::HostResourceRefused(receipt)) => receipt,
                other => panic!("expected exact host-refusal receipt: {other:?}"),
            };
            assert_eq!(receipt.preparation, request);
            assert_eq!(receipt.provider_revision, 7);
            assert_eq!(receipt.retention, expected);
            assert_eq!(pixels.pixels(), before.as_slice());
            assert_eq!(probe.lifecycle.dsp_calls.load(Ordering::SeqCst), 0);
        }
        assert_eq!(bank.counts(), (0, 0));
        assert_eq!(probe.lifecycle.created.load(Ordering::SeqCst), 2);
        assert_eq!(probe.lifecycle.dropped.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn processor_storage_stop_wins_after_refusal_and_never_retains_an_advanced_owner() {
        let (provider, probe) = storage_provider(80, 32);
        probe.lifecycle.refuse.store(true, Ordering::SeqCst);
        let mut bank = FloatProcessorResidency::default();
        let mut pixels = coverage_frame(1, 1, vec![[0.125, 0.5, 0.75, 1.0]]);
        let request = resource_request(&pixels);
        for reason in [
            EffectProcessorStopReason::Canceled,
            EffectProcessorStopReason::DeadlineExpired,
        ] {
            probe.lifecycle.refusal_observed.store(false, Ordering::SeqCst);
            let mut checkpoint =
                || probe.lifecycle.refusal_observed.load(Ordering::SeqCst).then_some(reason);
            let mut control = EffectProcessorControl::new(&mut checkpoint);
            assert!(matches!(
                storage_call(
                    &mut bank,
                    &provider,
                    request,
                    0,
                    32,
                    80,
                    &mut pixels,
                    &mut control
                ),
                Err(FloatProcessorError::Processor(MondrianError::Cancelled))
            ));
            assert_eq!(control.stop_reason(), Some(reason));
            assert_eq!(bank.counts(), (0, 0));
        }
        assert_eq!(probe.lifecycle.dsp_calls.load(Ordering::SeqCst), 0);
        assert_eq!(probe.lifecycle.created.load(Ordering::SeqCst), 2);
        assert_eq!(probe.lifecycle.dropped.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn processor_storage_retires_obsolete_extent_format_and_provider_revision() {
        let (provider, probe) = storage_provider(80, 32);
        let mut bank = FloatProcessorResidency::default();
        let mut pixels = coverage_frame(1, 1, vec![[0.125, 0.5, 0.75, 1.0]]);
        let mut request = resource_request(&pixels);
        storage_call(
            &mut bank,
            &provider,
            request,
            0,
            32,
            80,
            &mut pixels,
            &mut EffectProcessorControl::uncancelled(),
        )
        .expect("original");
        storage_call(
            &mut bank,
            &provider,
            request,
            1,
            32,
            80,
            &mut pixels,
            &mut EffectProcessorControl::uncancelled(),
        )
        .expect("new provider revision");
        pixels = coverage_frame(2, 1, vec![[0.125, 0.5, 0.75, 1.0]; 2]);
        request.width = 2;
        storage_call(
            &mut bank,
            &provider,
            request,
            1,
            32,
            80,
            &mut pixels,
            &mut EffectProcessorControl::uncancelled(),
        )
        .expect("new extent");
        pixels = EffectFloatFrame::from_pixels(
            pixels.extent(),
            pixels.format().with_alpha(mondrian_core::ColorFrameAlpha::StraightFloat),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            pixels.pixels().to_vec(),
        )
        .expect("new admitted association");
        request.format = pixels.format();
        storage_call(
            &mut bank,
            &provider,
            request,
            1,
            32,
            80,
            &mut pixels,
            &mut EffectProcessorControl::uncancelled(),
        )
        .expect("new exact format");
        assert_eq!(bank.counts(), (1, 32));
        assert_eq!(probe.lifecycle.created.load(Ordering::SeqCst), 4);
        assert_eq!(probe.lifecycle.dropped.load(Ordering::SeqCst), 3);
        bank.clear();
        assert_eq!(probe.lifecycle.dropped.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn processor_storage_whole_graph_admits_active_not_retained_before_any_prepare() {
        let (provider, probe) = storage_provider(80, 32);
        let key = format!("test.storage-admission.{}", EffectId::new());
        register_effect_definition(
            EffectDefinition::new(
                &key,
                "Storage admission",
                PropertyBag::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32,
                determinism: EffectDeterminism::Nondeterministic,
                roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
                ..EffectExecutionContract::IDENTITY
            })
            .with_custom_float_processor_factory(
                Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
                None,
                EffectCachePolicy::Uncacheable,
                provider,
            ),
        )
        .expect("register exact recipe");
        let effect = instantiate_effect_node(EffectType::External(key)).expect("author occurrence");
        let graph = PreparedEffectProgram::prepare(&[effect], &[], WorkingColorSpace::LinearRec709)
            .expect("prepare immutable program")
            .evaluate(TimelineTime::ZERO)
            .expect("compile");
        let mut config = EffectExecutionSessionConfig {
            max_processor_instances: 1,
            max_processor_bytes: 32,
            ..EffectExecutionSessionConfig::uncached(2 * 16 + 80 - 1)
        };
        let mut execution = EffectExecutionSession::new(config);
        let frame = coverage_frame(1, 1, vec![[0.125, 0.5, 0.75, 1.0]]);
        assert!(execution
            .apply_compiled_rgba_f32(
                frame.view(),
                &graph,
                0,
                &mut EffectProcessorControl::uncancelled()
            )
            .is_err());
        assert_eq!(probe.lifecycle.created.load(Ordering::SeqCst), 0);
        assert_eq!(probe.lifecycle.dsp_calls.load(Ordering::SeqCst), 0);
        config.max_working_bytes += 1;
        execution.reconfigure(config);
        let output = execution
            .apply_compiled_rgba_f32(
                frame.view(),
                &graph,
                0,
                &mut EffectProcessorControl::uncancelled(),
            )
            .expect("exact active plus Effects reservations");
        assert_eq!(output.pixels(), &[[0.25, 0.5, 0.75, 1.0]]);
        assert_eq!(execution.diagnostics().processor_bytes, 32);
        assert_eq!(probe.lifecycle.created.load(Ordering::SeqCst), 1);
        assert_eq!(probe.lifecycle.dsp_calls.load(Ordering::SeqCst), 1);
    }
}
#[cfg(test)]
mod feedback_contract_tests {
    use super::*;
    use crate::*;
    use mondrian_core::{ColorFrameAlpha, EffectProcessorOwnerId, TimelineTime, WorkingColorSpace};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[derive(Debug, Default)]
    struct FeedbackFactory {
        recent_cost: Option<std::time::Duration>,
        created: Arc<AtomicUsize>,
        dropped: Arc<AtomicUsize>,
        calls: Arc<AtomicUsize>,
        cancel: Option<Arc<AtomicBool>>,
        resumed: Option<AtomicBool>,
    }
    #[derive(Debug)]
    struct FeedbackInstance {
        last_work: Option<std::time::Duration>,
        factory: Arc<FeedbackFactory>,
        owner: EffectProcessorOwnerId,
        invocation: u64,
        resumed_idle: bool,
    }
    impl Drop for FeedbackInstance {
        fn drop(&mut self) {
            self.factory.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl EffectFloatProcessorFactory for Arc<FeedbackFactory> {
        fn alpha_contract(&self) -> EffectAlphaContract {
            EffectAlphaContract::COVERAGE_OPERATION
        }
        fn feedback_budget_bytes(&self) -> usize {
            EffectProcessorFeedbackSnapshot::maximum_retained_bytes()
        }
        fn storage(&self, _: EffectFloatProcessorSizing) -> Result<EffectFloatProcessorStorage> {
            let retained = self.feedback_budget_bytes() + 64;
            EffectFloatProcessorStorage::new(retained + 32, retained)
        }
        fn prepare(
            &self,
            _: EffectFloatProcessorPreparation,
            control: &mut EffectProcessorControl<'_>,
        ) -> Result<Box<dyn EffectFloatProcessorInstance>> {
            control.check()?;
            self.created.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(FeedbackInstance {
                last_work: None,
                factory: Arc::clone(self),
                owner: EffectProcessorOwnerId::new(),
                invocation: 0,
                resumed_idle: false,
            }))
        }
    }
    impl EffectFloatProcessorInstance for FeedbackInstance {
        fn take_non_resumable_work_duration(&mut self) -> Option<std::time::Duration> {
            self.last_work.take()
        }

        fn try_resume_retained(&mut self) -> bool {
            if let Some(signal) = &self.factory.resumed {
                self.resumed_idle = true;
                signal.store(true, Ordering::SeqCst);
            }
            true
        }

        fn idle_reuse_sequence(&self) -> Option<u64> {
            self.resumed_idle.then_some(self.invocation)
        }

        fn process(
            &mut self,
            pixels: &mut EffectFloatFrame,
            params: &serde_json::Value,
            _: i64,
            control: &mut EffectProcessorControl<'_>,
            _resources: &mut crate::EffectProcessorResources<'_>,
        ) -> std::result::Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError>
        {
            control.check()?;
            self.resumed_idle = false;
            self.last_work = self.factory.recent_cost;
            self.invocation += 1;
            self.factory.calls.fetch_add(1, Ordering::SeqCst);
            if params["live"].as_bool().unwrap_or(false) {
                control.observe_progress(crate::EffectProcessorLiveProgress {
                    owner: self.owner,
                    origin: EffectProcessorExecutionOrigin::InProcess,
                    native_owner: 1,
                    invocation: self.invocation,
                    revision: 1,
                    progress: crate::EffectProcessorProgress::new(
                        1,
                        true,
                        0.375,
                        EffectProcessorNotice::new(
                            EffectProcessorNoticeKind::Information,
                            "Graph native progress".to_owned(),
                            "live-graph".to_owned(),
                        )
                        .expect("bounded fixture label"),
                    )
                    .expect("real executing progress"),
                })?;
            }
            if params["panic_after_live"].as_bool().unwrap_or(false) {
                panic!("independent processor panic after its actual live observation");
            }
            if let Some(cancel) = &self.factory.cancel {
                cancel.store(true, Ordering::SeqCst);
            }
            let blocked = params["blocked"].as_bool().unwrap_or(false);
            let persistent = blocked.then(|| {
                EffectProcessorNotice::new(
                    EffectProcessorNoticeKind::Error,
                    "Repair the authored parameter".to_owned(),
                    "repair".to_owned(),
                )
                .expect("bounded fixture error")
            });
            let feedback = EffectProcessorFeedback {
                owner: self.owner,
                origin: EffectProcessorExecutionOrigin::InProcess,
                snapshot: EffectProcessorFeedbackSnapshot::new(
                    1,
                    self.invocation,
                    self.invocation,
                    persistent,
                    None,
                    vec![],
                )
                .expect("actual bounded fixture state"),
            };
            if blocked {
                return Err(EffectProcessorInvocationError::UserBlocked(Box::new(
                    feedback,
                )));
            }
            for pixel in pixels.pixels_mut() {
                pixel[0] *= 2.0;
            }
            Ok(Some(feedback))
        }
    }
    fn frame() -> EffectFloatFrame {
        EffectFloatFrame::from_pixels(
            EffectFrameExtent::new(1, 1),
            EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            vec![[0.25, -0.5, 1.5, 0.25]],
        )
        .expect("finite coverage fixture")
    }
    fn request(frame: &EffectFloatFrame) -> EffectFloatProcessorPreparation {
        EffectFloatProcessorPreparation {
            project_geometry: None,
            input_role: crate::EffectFloatProcessorInputRole::SingleImage,
            occurrence_id: EffectId::new().into(),
            width: 1,
            height: 1,
            format: frame.format(),
        }
    }
    fn factory(value: &Arc<FeedbackFactory>) -> Arc<dyn EffectFloatProcessorFactory> {
        Arc::new(Arc::clone(value))
    }

    #[test]
    fn child_processor_feedback_cannot_claim_parent_frame() {
        let factory = factory(&Arc::new(FeedbackFactory::default()));
        let mut image = frame();
        let parent = request(&image);
        let child =
            EffectFloatProcessorPreparation { occurrence_id: EffectId::new().into(), ..parent };
        let mut control = EffectProcessorControl::uncancelled();
        control.current_occurrence = Some((parent, 1));
        FloatProcessorResidency::default()
            .process(
                &factory,
                child,
                1,
                1,
                8 * 1024 * 1024,
                16 * 1024 * 1024,
                &mut image,
                &serde_json::json!({}),
                0,
                &mut control,
            )
            .expect("dependency completed pixels");
        assert_eq!(control.current_occurrence, Some((parent, 1)));
        let receipts = control.take_feedback().unwrap();
        let receipt = receipts.iter().next().expect("dependency retains its diagnostic feedback");
        assert_eq!(receipt.occurrence_id(), child.occurrence_id);
        assert_eq!(receipt.frame_output, EffectProcessorFrameOutput::Diagnostic);
    }

    #[test]
    fn canonical_bank_retains_or_evicts_actual_user_blocked_owner() {
        for optional_count in [1, 0] {
            let value = Arc::new(FeedbackFactory::default());
            let factory = factory(&value);
            let mut frame = frame();
            let request = request(&frame);
            let mut bank = FloatProcessorResidency::default();
            let Err(FloatProcessorError::UserBlocked(blocked)) = bank.process(
                &factory,
                request,
                1,
                optional_count,
                8 * 1024 * 1024,
                16 * 1024 * 1024,
                &mut frame,
                &serde_json::json!({"blocked":true}),
                0,
                &mut EffectProcessorControl::uncancelled(),
            ) else {
                panic!("actual typed blocked disposition");
            };
            assert_eq!(frame.pixels(), [[0.25, -0.5, 1.5, 0.25]]);
            assert_eq!(bank.counts().0, optional_count);
            assert_eq!(
                bank.counts().1,
                optional_count * (factory.feedback_budget_bytes() + 64)
            );
            assert_eq!(
                bank.counts().1,
                optional_count * (factory.feedback_budget_bytes() + 64)
            );
            assert_eq!(
                blocked.retention,
                if optional_count == 1 {
                    EffectProcessorRetention::Retained
                } else {
                    EffectProcessorRetention::Evicted
                }
            );
            assert_eq!(blocked.frame_output, EffectProcessorFrameOutput::Diagnostic);
            let mut control = EffectProcessorControl::uncancelled();
            bank.process(
                &factory,
                request,
                1,
                optional_count,
                8 * 1024 * 1024,
                16 * 1024 * 1024,
                &mut frame,
                &serde_json::json!({"blocked":false}),
                1,
                &mut control,
            )
            .expect("actual repair invokes valid owner once");
            let receipts = control.take_feedback().expect("pre-admitted slots");
            let recovered = receipts.iter().next().expect("actual recovered feedback");
            assert!(!recovered.feedback.snapshot.is_blocked());
            assert_eq!(
                bank.counts().1,
                optional_count * (factory.feedback_budget_bytes() + 64)
            );
            assert_eq!(
                bank.counts().1,
                optional_count * (factory.feedback_budget_bytes() + 64)
            );
            if optional_count == 1 {
                assert_eq!(recovered.feedback.owner, blocked.feedback.owner);
                assert_eq!(recovered.feedback.snapshot.invocation(), 2);
                assert_eq!(value.created.load(Ordering::SeqCst), 1);
            } else {
                assert_ne!(recovered.feedback.owner, blocked.feedback.owner);
                assert_eq!(recovered.feedback.snapshot.invocation(), 1);
                assert_eq!(value.created.load(Ordering::SeqCst), 2);
            }
            assert_eq!(value.calls.load(Ordering::SeqCst), 2);
            assert_eq!(frame.pixels(), [[0.5, -0.5, 1.5, 0.25]]);
            bank.clear();
            assert_eq!(
                value.created.load(Ordering::SeqCst),
                value.dropped.load(Ordering::SeqCst)
            );
        }
    }

    #[test]
    fn expired_start_window_protects_only_costly_retained_work() {
        use std::time::{Duration, Instant};

        let window = Duration::from_secs(60);
        for cost in [None, Some(Duration::ZERO), Some(window * 2)] {
            let value = Arc::new(FeedbackFactory {
                recent_cost: cost,
                resumed: Some(AtomicBool::new(false)),
                ..Default::default()
            });
            let recipe = factory(&value);
            let mut pixels = frame();
            let request = request(&pixels);
            let mut bank = FloatProcessorResidency::default();
            let mut invoke = |start| {
                let mut control = EffectProcessorControl::uncancelled();
                control.bind_observation(crate::EffectProcessorObservation {
                    sink: None,
                    deadline: Some(Instant::now() + window),
                });
                if let Some(at) = start {
                    control.bind_start_deadline(at);
                }
                let result = bank.process(
                    &recipe,
                    request,
                    1,
                    1,
                    8 << 20,
                    16 << 20,
                    &mut pixels,
                    &serde_json::json!({}),
                    0,
                    &mut control,
                );
                (result, control.stop_reason())
            };
            // No previous owner to protect on first use.
            invoke(Some(Instant::now())).0.unwrap();
            let (result, stop) = invoke(Some(Instant::now()));
            if cost.is_some_and(|duration| duration > window) {
                assert!(matches!(
                    result,
                    Err(FloatProcessorError::Processor(MondrianError::Cancelled))
                ));
                assert_eq!(stop, Some(EffectProcessorStopReason::DeadlineExpired));
                assert_eq!(value.calls.load(Ordering::SeqCst), 1);
                // Another short window must be allowed to recalibrate.
                invoke(Some(Instant::now())).0.unwrap();
                assert_eq!(value.calls.load(Ordering::SeqCst), 2);
            } else {
                result.unwrap();
                assert_eq!(stop, None);
                assert_eq!(value.calls.load(Ordering::SeqCst), 2);
            }
            invoke(Some(Instant::now() + window / 2)).0.unwrap();
            invoke(None).0.unwrap();
            assert_eq!(value.created.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn feedback_admission_stop_preserves_only_the_untouched_frame_owner() {
        use EffectProcessorStopReason::{Canceled, DeadlineExpired, FrameReplaced};
        for reason in [DeadlineExpired, FrameReplaced, Canceled] {
            for after_reserve in [false, true] {
                let value = Arc::new(FeedbackFactory {
                    resumed: Some(AtomicBool::new(false)),
                    ..Default::default()
                });
                let recipe = factory(&value);
                let mut pixels = frame();
                let request = request(&pixels);
                let mut bank = FloatProcessorResidency::default();
                let invoke =
                    |bank: &mut FloatProcessorResidency,
                     pixels: &mut EffectFloatFrame,
                     control: &mut EffectProcessorControl<'_>| {
                        bank.process(
                            &recipe,
                            request,
                            1,
                            1,
                            8 << 20,
                            16 << 20,
                            pixels,
                            &serde_json::json!({}),
                            0,
                            control,
                        )
                    };
                let mut first = EffectProcessorControl::uncancelled();
                invoke(&mut bank, &mut pixels, &mut first).unwrap();
                let owner = first.take_feedback().unwrap().iter().next().unwrap().feedback.owner;
                let charge = bank.counts();
                let original = pixels.clone();
                let mut allow_reserve = after_reserve;
                let mut checkpoint = || {
                    if !value.resumed.as_ref().unwrap().load(Ordering::SeqCst)
                        || std::mem::take(&mut allow_reserve)
                    {
                        return None;
                    }
                    Some(reason)
                };
                let mut control = EffectProcessorControl::new(&mut checkpoint);
                assert!(matches!(
                    invoke(&mut bank, &mut pixels, &mut control),
                    Err(FloatProcessorError::Processor(MondrianError::Cancelled))
                ));
                assert_eq!(control.stop_reason(), Some(reason));
                assert_eq!(control.feedback.capacity() != 0, after_reserve);
                assert!(control.feedback.is_empty());
                assert_eq!(pixels, original);
                assert_eq!(value.calls.load(Ordering::SeqCst), 1);
                let retained = reason != Canceled;
                assert_eq!(bank.counts(), if retained { charge } else { (0, 0) });
                assert_eq!(value.dropped.load(Ordering::SeqCst), usize::from(!retained));
                let mut next = EffectProcessorControl::uncancelled();
                invoke(&mut bank, &mut pixels, &mut next).unwrap();
                let next = next.take_feedback().unwrap();
                let receipt = next.iter().next().unwrap();
                assert_eq!(receipt.feedback.owner == owner, retained);
                assert_eq!(
                    receipt.feedback.snapshot.invocation(),
                    if retained { 2 } else { 1 }
                );
            }
        }
    }

    #[test]
    fn feedback_storage_refusal_precedes_dsp_and_preserves_actual_retained_owner() {
        let value = Arc::new(FeedbackFactory::default());
        let factory = factory(&value);
        let mut frame = frame();
        let request = request(&frame);
        let mut bank = FloatProcessorResidency::default();
        let mut first = EffectProcessorControl::uncancelled();
        bank.process(
            &factory,
            request,
            1,
            1,
            8 * 1024 * 1024,
            16 * 1024 * 1024,
            &mut frame,
            &serde_json::json!({}),
            0,
            &mut first,
        )
        .expect("prepare one valid owner");
        let first = first.take_feedback().expect("bounded receipt");
        let owner = first.iter().next().expect("actual owner").feedback.owner;
        let calls = value.calls.load(Ordering::SeqCst);
        let original = frame.clone();
        let mut oversized = EffectProcessorControl::uncancelled();
        oversized.feedback.reserve_exact(EFFECT_PROCESSOR_FEEDBACK_SLOTS + 1);
        let Err(FloatProcessorError::HostResourceRefused(receipt)) = bank.process(
            &factory,
            request,
            1,
            1,
            8 * 1024 * 1024,
            16 * 1024 * 1024,
            &mut frame,
            &serde_json::json!({}),
            1,
            &mut oversized,
        ) else {
            panic!("observed capacity must refuse before DSP");
        };
        assert!(matches!(
            receipt.refusal,
            EffectProcessorHostResourceRefusal::FeedbackCapacity { .. }
        ));
        assert_eq!(receipt.retention, EffectProcessorRetention::Retained);
        assert_eq!(frame, original);
        assert_eq!(value.calls.load(Ordering::SeqCst), calls);
        let mut recovered = EffectProcessorControl::uncancelled();
        bank.process(
            &factory,
            request,
            1,
            1,
            8 * 1024 * 1024,
            16 * 1024 * 1024,
            &mut frame,
            &serde_json::json!({}),
            2,
            &mut recovered,
        )
        .expect("same bank owner remains valid");
        let recovered = recovered.take_feedback().expect("bounded feedback");
        assert_eq!(
            recovered.iter().next().expect("actual receipt").feedback.owner,
            owner
        );
        assert_eq!(value.created.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn scheduler_stop_wins_over_blocked_feedback_and_retires_owner() {
        let canceled = Arc::new(AtomicBool::new(false));
        let value = Arc::new(FeedbackFactory {
            cancel: Some(Arc::clone(&canceled)),
            ..Default::default()
        });
        let factory = factory(&value);
        let mut frame = frame();
        let request = request(&frame);
        let mut bank = FloatProcessorResidency::default();
        let mut checkpoint =
            || canceled.load(Ordering::SeqCst).then_some(EffectProcessorStopReason::Canceled);
        let mut control = EffectProcessorControl::new(&mut checkpoint);
        assert!(matches!(
            bank.process(
                &factory,
                request,
                1,
                1,
                8 * 1024 * 1024,
                16 * 1024 * 1024,
                &mut frame,
                &serde_json::json!({"blocked":true}),
                0,
                &mut control
            ),
            Err(FloatProcessorError::Processor(MondrianError::Cancelled))
        ));
        assert_eq!(
            control.stop_reason(),
            Some(EffectProcessorStopReason::Canceled)
        );
        assert_eq!(bank.counts().0, 0);
        assert_eq!(value.created.load(Ordering::SeqCst), 1);
        assert_eq!(value.dropped.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn whole_scalar_graph_feedback_capacity_refuses_before_any_prepare_or_dsp() {
        let value = Arc::new(FeedbackFactory::default());
        let key = format!("test.feedback.{}", EffectId::new());
        let definition = EffectDefinition::new(
            &key,
            "Bounded feedback",
            mondrian_core::automation::PropertyBag::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Nondeterministic,
            roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
            ..EffectExecutionContract::IDENTITY
        })
        .with_extension_contract(
            EffectExtensionContract::new("1.0.0").with_runtime_failure_policy(
                EffectExtensionRuntimeFailurePolicy::DisableDefinition,
            ),
        )
        .with_custom_float_processor_factory(
            Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
            None,
            EffectCachePolicy::Uncacheable,
            factory(&value),
        );
        register_effect_definition(definition).expect("one immutable feedback provider");
        let effects: Vec<_> = (0..EFFECT_PROCESSOR_FEEDBACK_SLOTS + 1)
            .map(|_| {
                instantiate_effect_node(EffectType::External(key.clone()))
                    .expect("distinct author occurrence")
            })
            .collect();
        let graph = PreparedEffectProgram::prepare(&effects, &[], WorkingColorSpace::LinearRec709)
            .expect("canonical author program")
            .evaluate(TimelineTime::ZERO)
            .expect("compiled route");
        let mut session =
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(128 * 1024 * 1024));
        assert!(matches!(
            session.apply_compiled_rgba_f32(
                frame().view(),
                &graph,
                0,
                &mut EffectProcessorControl::uncancelled()
            ),
            Err(EffectFloatExecutionError::CustomProcessor(
                EffectExecutionError::ProcessorFeedbackCapacityExceeded {
                    limit: EFFECT_PROCESSOR_FEEDBACK_SLOTS
                }
            ))
        ));
        assert_eq!(value.created.load(Ordering::SeqCst), 0);
        assert_eq!(value.calls.load(Ordering::SeqCst), 0);
        let status = effect_extension_runtime_status(&key).expect("actual definition status");
        assert!(!status.disabled);
        assert!(status.last_error.is_none());
    }
    #[derive(Debug)]
    struct CollectProgress {
        owner_thread: std::thread::ThreadId,
        receipts: std::sync::Mutex<Vec<crate::EffectProcessorProgressReceipt>>,
        capacity_bytes: usize,
        cancel: Option<Arc<AtomicBool>>,
    }
    impl CollectProgress {
        fn new(capacity_bytes: usize, cancel: Option<Arc<AtomicBool>>) -> Self {
            Self {
                owner_thread: std::thread::current().id(),
                receipts: std::sync::Mutex::new(Vec::with_capacity(2)),
                capacity_bytes,
                cancel,
            }
        }
    }
    impl crate::EffectProcessorObserver for CollectProgress {
        fn question_service(&self) -> Option<&dyn crate::EffectProcessorQuestionService> {
            None
        }
        fn maximum_storage_bytes(&self) -> usize {
            self.capacity_bytes
        }
        fn observe(&self, receipt: &crate::EffectProcessorProgressReceipt) {
            assert_eq!(std::thread::current().id(), self.owner_thread);
            let mut observed = self.receipts.lock().expect("owned observation");
            assert!(observed.len() < 2, "test owner is bounded");
            observed.push(receipt.clone());
            if let Some(cancel) = &self.cancel {
                cancel.store(true, Ordering::SeqCst);
            }
        }
    }

    fn live_graph(value: &Arc<FeedbackFactory>) -> (String, Arc<crate::CompiledEffectGraph>) {
        let key = format!("test.live-feedback.{}", EffectId::new());
        register_effect_definition(
            EffectDefinition::new(
                &key,
                "Bounded live feedback",
                mondrian_core::automation::PropertyBag::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32,
                determinism: EffectDeterminism::Nondeterministic,
                roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
                ..EffectExecutionContract::IDENTITY
            })
            .with_extension_contract(
                EffectExtensionContract::new("1.0.0").with_runtime_failure_policy(
                    EffectExtensionRuntimeFailurePolicy::DisableDefinition,
                ),
            )
            .with_custom_float_processor_factory(
                Arc::new(|_, _| Ok(Some(serde_json::json!({"live":true})))),
                None,
                EffectCachePolicy::Uncacheable,
                factory(value),
            ),
        )
        .expect("immutable actual provider");
        let node =
            instantiate_effect_node(EffectType::External(key.clone())).expect("actual occurrence");
        let graph = PreparedEffectProgram::prepare(&[node], &[], WorkingColorSpace::LinearRec709)
            .expect("canonical prepared program")
            .evaluate(TimelineTime::ZERO)
            .expect("canonical binding");
        (key, graph)
    }

    #[test]
    fn actual_graph_live_progress_is_bound_to_same_occurrence_provider_and_terminal_owner() {
        let value = Arc::new(FeedbackFactory::default());
        let (_, graph) = live_graph(&value);
        let sink = Arc::new(CollectProgress::new(
            2 * crate::EffectProcessorProgressReceipt::maximum_retained_bytes(),
            None,
        ));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut control = EffectProcessorControl::uncancelled();
        control.bind_observation(crate::EffectProcessorObservation {
            sink: Some(sink.clone()),
            deadline: Some(deadline),
        });
        let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
            max_processor_instances: 1,
            max_processor_bytes: factory(&value).feedback_budget_bytes() + 64,
            ..EffectExecutionSessionConfig::uncached(16 * 1024 * 1024)
        });
        session
            .apply_compiled_rgba_f32(frame().view(), &graph, 0, &mut control)
            .expect("one actual native callback");
        assert!(
            control.current_occurrence.is_none(),
            "no stale borrowed invocation binding"
        );
        let receipts = control.take_feedback().expect("canonical terminal facts");
        let terminal = receipts.iter().next().expect("actual completed owner");
        assert_eq!(terminal.frame_output, EffectProcessorFrameOutput::Raster);
        let observed = sink.receipts.lock().expect("same owned consumer");
        assert_eq!(observed.len(), 1);
        let live = &observed[0];
        assert_eq!(live.preparation, terminal.preparation);
        assert_eq!(live.provider_revision, terminal.provider_revision);
        assert_eq!(live.progress.owner, terminal.feedback.owner);
        assert_eq!(
            live.progress.invocation,
            terminal.feedback.snapshot.invocation()
        );
        assert_eq!(live.progress.progress.fraction(), 0.375);
        assert_eq!(value.created.load(Ordering::SeqCst), 1);
        assert_eq!(value.calls.load(Ordering::SeqCst), 1);
        assert_eq!(session.diagnostics().processor_instances, 1);
        let stale = live.progress.clone();
        drop(observed);
        assert!(
            control.observe_progress(stale).is_err(),
            "completed actions cannot publish executing progress"
        );
        assert_eq!(sink.receipts.lock().expect("owner").len(), 1);
    }

    #[test]
    fn whole_graph_observer_capacity_refuses_before_prepare_or_dsp() {
        let value = Arc::new(FeedbackFactory::default());
        let (key, graph) = live_graph(&value);
        let sink = Arc::new(CollectProgress::new(32 * 1024 * 1024, None));
        let mut control = EffectProcessorControl::uncancelled();
        control.bind_observation(crate::EffectProcessorObservation {
            sink: Some(sink.clone()),
            deadline: None,
        });
        let mut session =
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(16 * 1024 * 1024));
        let input = frame();
        assert!(session.apply_compiled_rgba_f32(input.view(), &graph, 0, &mut control).is_err());
        assert_eq!(value.created.load(Ordering::SeqCst), 0);
        assert_eq!(value.calls.load(Ordering::SeqCst), 0);
        assert!(sink.receipts.lock().expect("consumer").is_empty());
        assert_eq!(session.diagnostics().processor_instances, 0);
        let status = effect_extension_runtime_status(&key).expect("provider");
        assert!(!status.disabled);
        assert!(status.last_error.is_none());
    }

    #[test]
    fn stop_observed_during_live_publish_retires_once_without_replay_or_quarantine() {
        let value = Arc::new(FeedbackFactory::default());
        let (key, graph) = live_graph(&value);
        let canceled = Arc::new(AtomicBool::new(false));
        let sink = Arc::new(CollectProgress::new(
            2 * crate::EffectProcessorProgressReceipt::maximum_retained_bytes(),
            Some(canceled.clone()),
        ));
        let mut checkpoint =
            || canceled.load(Ordering::SeqCst).then_some(EffectProcessorStopReason::Canceled);
        let mut control = EffectProcessorControl::new(&mut checkpoint);
        control.bind_observation(crate::EffectProcessorObservation {
            sink: Some(sink.clone()),
            deadline: None,
        });
        let input = frame();
        let original = input.clone();
        let mut session =
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(16 * 1024 * 1024));
        assert!(session.apply_compiled_rgba_f32(input.view(), &graph, 0, &mut control).is_err());
        assert_eq!(
            control.stop_reason(),
            Some(EffectProcessorStopReason::Canceled)
        );
        assert_eq!(input, original);
        assert_eq!(value.created.load(Ordering::SeqCst), 1);
        assert_eq!(value.calls.load(Ordering::SeqCst), 1);
        assert_eq!(value.dropped.load(Ordering::SeqCst), 1);
        assert_eq!(session.diagnostics().processor_instances, 0);
        assert_eq!(sink.receipts.lock().expect("consumer").len(), 1);
        let status = effect_extension_runtime_status(&key).expect("provider");
        assert!(!status.disabled);
        assert!(status.last_error.is_none());
    }

    #[test]
    fn bound_owner_deadline_is_sticky_and_never_waits_for_a_native_callback() {
        let mut control = EffectProcessorControl::uncancelled();
        control.bind_observation(crate::EffectProcessorObservation {
            sink: None,
            deadline: Some(std::time::Instant::now()),
        });
        assert_eq!(
            control.checkpoint(),
            Err(EffectProcessorStopReason::DeadlineExpired)
        );
        control.bind_observation(crate::EffectProcessorObservation::default());
        assert_eq!(
            control.checkpoint(),
            Err(EffectProcessorStopReason::DeadlineExpired)
        );
    }

    #[test]
    fn process_unwind_clears_actual_occurrence_before_existing_isolation_receives_panic() {
        let value = Arc::new(FeedbackFactory::default());
        let factory = factory(&value);
        let mut pixels = frame();
        let request = request(&pixels);
        let mut bank = FloatProcessorResidency::default();
        let sink = Arc::new(CollectProgress::new(
            2 * crate::EffectProcessorProgressReceipt::maximum_retained_bytes(),
            None,
        ));
        let mut control = EffectProcessorControl::uncancelled();
        control.bind_observation(crate::EffectProcessorObservation {
            sink: Some(sink.clone()),
            deadline: None,
        });
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            bank.process(
                &factory,
                request,
                1,
                1,
                8 * 1024 * 1024,
                16 * 1024 * 1024,
                &mut pixels,
                &serde_json::json!({"live":true,"panic_after_live":true}),
                0,
                &mut control,
            )
        }));
        assert!(
            panic.is_err(),
            "existing isolation still receives the original panic"
        );
        assert!(
            control.current_occurrence.is_none(),
            "no finished invocation binding survives unwind"
        );
        assert_eq!(value.created.load(Ordering::SeqCst), 1);
        assert_eq!(
            value.calls.load(Ordering::SeqCst),
            1,
            "no advanced DSP replay"
        );
        assert_eq!(value.dropped.load(Ordering::SeqCst), 1);
        assert_eq!(bank.counts().0, 0);
        let observed = sink.receipts.lock().expect("original live receipt");
        assert_eq!(observed.len(), 1);
        let stale = observed[0].progress.clone();
        drop(observed);
        assert!(
            control.observe_progress(stale).is_err(),
            "ended owner cannot publish later"
        );
        assert_eq!(sink.receipts.lock().expect("bounded sink").len(), 1);
    }
}

#[cfg(test)]
mod completion_boundary_tests {
    use super::*;
    use crate::*;
    use mondrian_core::ColorFrameAlpha;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[derive(Debug)]
    struct OutputProbe {
        complete: Arc<AtomicBool>,
        calls: Arc<AtomicUsize>,
        dropped: Arc<AtomicUsize>,
        mode: u8,
    }
    #[derive(Debug)]
    struct OutputProbeInstance {
        probe: Arc<OutputProbe>,
    }
    impl Drop for OutputProbeInstance {
        fn drop(&mut self) {
            self.probe.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl EffectFloatProcessorFactory for Arc<OutputProbe> {
        fn alpha_contract(&self) -> EffectAlphaContract {
            EffectAlphaContract::IDENTITY
        }
        fn feedback_budget_bytes(&self) -> usize {
            0
        }
        fn storage(&self, _: EffectFloatProcessorSizing) -> Result<EffectFloatProcessorStorage> {
            EffectFloatProcessorStorage::new(64, 32)
        }
        fn prepare(
            &self,
            _: EffectFloatProcessorPreparation,
            control: &mut EffectProcessorControl<'_>,
        ) -> Result<Box<dyn EffectFloatProcessorInstance>> {
            control.check()?;
            Ok(Box::new(OutputProbeInstance { probe: Arc::clone(self) }))
        }
    }
    impl EffectFloatProcessorInstance for OutputProbeInstance {
        fn process(
            &mut self,
            pixels: &mut EffectFloatFrame,
            _: &serde_json::Value,
            _: i64,
            control: &mut EffectProcessorControl<'_>,
            _resources: &mut crate::EffectProcessorResources<'_>,
        ) -> std::result::Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError>
        {
            control.check()?;
            self.probe.calls.fetch_add(1, Ordering::SeqCst);
            match self.probe.mode {
                1 => {
                    let last = pixels.len() - 1;
                    pixels.pixels_mut()[last][0] = f32::NAN;
                }
                2 => {
                    *pixels = EffectFloatFrame::from_pixels(
                        EffectFrameExtent::new(2, 1),
                        pixels.format(),
                        mondrian_core::ImageSampling::UNIT_SQUARE,
                        vec![[0.25, -0.5, 1.5, 0.25]; 2],
                    )
                    .expect("deliberate valid raster with forbidden changed extent");
                }
                3 => pixels
                    .set_format_after_write(pixels.format().with_domain(EffectColorDomain::Data)),
                4 => pixels.set_format_after_write(
                    pixels.format().with_alpha(ColorFrameAlpha::StraightFloat),
                ),
                _ => {
                    for sample in pixels.pixels_mut() {
                        sample[0] *= 2.0;
                    }
                }
            }
            // This marker is set only after the sole DSP call has completed.
            // The owner polls are deterministic; no wall-clock/sleep race.
            self.probe.complete.store(true, Ordering::SeqCst);
            Ok(None)
        }
    }
    fn fixture(
        mode: u8,
        width: u32,
        height: u32,
    ) -> (
        Arc<dyn EffectFloatProcessorFactory>,
        Arc<OutputProbe>,
        EffectFloatFrame,
        EffectFloatProcessorPreparation,
    ) {
        let probe = Arc::new(OutputProbe {
            complete: Arc::new(AtomicBool::new(false)),
            calls: Arc::new(AtomicUsize::new(0)),
            dropped: Arc::new(AtomicUsize::new(0)),
            mode,
        });
        let factory: Arc<dyn EffectFloatProcessorFactory> = Arc::new(Arc::clone(&probe));
        let frame = EffectFloatFrame::from_pixels(
            EffectFrameExtent::new(width, height),
            EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            vec![[0.25, -0.5, 1.5, 0.25]; width as usize * height as usize],
        )
        .expect("complete finite coverage input");
        let request = EffectFloatProcessorPreparation {
            project_geometry: None,
            input_role: crate::EffectFloatProcessorInputRole::SingleImage,
            occurrence_id: EffectId::new().into(),
            width,
            height,
            format: frame.format(),
        };
        (factory, probe, frame, request)
    }
    fn stopped_scan(reason: EffectProcessorStopReason, mode: u8) {
        let (factory, probe, mut frame, request) = fixture(mode, 256, 257);
        let mut polls = 0;
        let mut checkpoint = || {
            if !probe.complete.load(Ordering::SeqCst) {
                return None;
            }
            polls += 1;
            (polls == 4).then_some(reason)
        };
        let mut control = EffectProcessorControl::new(&mut checkpoint);
        let mut bank = FloatProcessorResidency::default();
        let result = bank.process(
            &factory,
            request,
            1,
            1,
            32,
            64,
            &mut frame,
            &serde_json::json!({}),
            0,
            &mut control,
        );
        assert!(
            matches!(
                result,
                Err(FloatProcessorError::Processor(MondrianError::Cancelled))
            ),
            "the current owner stop must win during completed-output scanning: {result:?}"
        );
        assert_eq!(control.stop_reason(), Some(reason));
        assert_eq!(
            probe.calls.load(Ordering::SeqCst),
            1,
            "an advanced DSP cannot replay"
        );
        assert_eq!(probe.dropped.load(Ordering::SeqCst), 1);
        assert_eq!(
            bank.counts(),
            (0, 0),
            "stopped completed owner cannot be retained"
        );
    }
    #[test]
    fn bank_completed_output_scanning_observes_cancel_before_publication() {
        stopped_scan(EffectProcessorStopReason::Canceled, 0);
    }
    #[test]
    fn bank_completed_output_scanning_observes_deadline_before_invalid_tail() {
        stopped_scan(EffectProcessorStopReason::DeadlineExpired, 1);
    }
    #[test]
    fn completed_processor_diagnostics_name_the_actual_contract() {
        for (mode, contract) in [(2, "extent"), (3, "format"), (4, "alpha")] {
            let (factory, probe, mut frame, request) = fixture(mode, 1, 1);
            let mut bank = FloatProcessorResidency::default();
            let error = bank
                .process(
                    &factory,
                    request,
                    1,
                    1,
                    32,
                    64,
                    &mut frame,
                    &serde_json::json!({}),
                    0,
                    &mut EffectProcessorControl::uncancelled(),
                )
                .expect_err("independently invalid actual provider contract");
            assert!(
                error.to_string().contains(contract),
                "wrong contract diagnostic: {error}"
            );
            assert!(
                !error.to_string().contains("pixel count"),
                "unrelated count explanation: {error}"
            );
            assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
            assert_eq!(probe.dropped.load(Ordering::SeqCst), 1);
            assert_eq!(bank.counts(), (0, 0));
        }
    }
    #[test]
    fn completed_output_positive_control_retains_one_true_preserving_instance() {
        let (factory, probe, mut frame, request) = fixture(0, 256, 257);
        let mut bank = FloatProcessorResidency::default();
        assert_eq!(
            bank.process(
                &factory,
                request,
                1,
                1,
                32,
                64,
                &mut frame,
                &serde_json::json!({}),
                0,
                &mut EffectProcessorControl::uncancelled()
            )
            .expect("valid complete output"),
            64
        );
        assert!(frame.pixels().iter().all(|p| *p == [0.5, -0.5, 1.5, 0.25]));
        assert_eq!(frame.alpha(), ColorFrameAlpha::StraightCoverage);
        assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
        assert_eq!(bank.counts(), (1, 32));
        bank.clear();
        assert_eq!(probe.dropped.load(Ordering::SeqCst), 1);
    }
    fn public_graph(probe: &Arc<OutputProbe>) -> (String, Arc<CompiledEffectGraph>) {
        let key = format!("test.completed-output-owner.{}", EffectId::new());
        let factory: Arc<dyn EffectFloatProcessorFactory> = Arc::new(Arc::clone(probe));
        register_effect_definition(
            EffectDefinition::new(
                &key,
                "Completed output owner",
                mondrian_core::automation::PropertyBag::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32,
                determinism: EffectDeterminism::Nondeterministic,
                roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
                ..EffectExecutionContract::IDENTITY
            })
            .with_extension_contract(
                EffectExtensionContract::new("1.0.0").with_runtime_failure_policy(
                    EffectExtensionRuntimeFailurePolicy::DisableDefinition,
                ),
            )
            .with_custom_float_processor_factory(
                Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
                None,
                EffectCachePolicy::Uncacheable,
                factory,
            ),
        )
        .expect("actual immutable provider");
        let node =
            instantiate_effect_node(EffectType::External(key.clone())).expect("author occurrence");
        let graph = PreparedEffectProgram::prepare(
            &[node],
            &[],
            mondrian_core::WorkingColorSpace::LinearRec709,
        )
        .expect("canonical prepared graph")
        .evaluate(mondrian_core::TimelineTime::ZERO)
        .expect("compiled occurrence");
        (key, graph)
    }
    #[test]
    fn whole_graph_completed_scan_stop_never_publishes_replays_or_quarantines() {
        for reason in [
            EffectProcessorStopReason::Canceled,
            EffectProcessorStopReason::DeadlineExpired,
        ] {
            // Real bank completion polls1..5; outer staged admission polls6..9.
            // Especially6..9 stop after the bank temporarily retained the owner,
            // and must retire that same owner through the existing adjustment.
            for stop_at in 1..=9 {
                let (_, probe, input, _) = fixture(0, 256, 257);
                let original = input.clone();
                let (key, graph) = public_graph(&probe);
                let mut polls = 0;
                let mut checkpoint = || {
                    if !probe.complete.load(Ordering::SeqCst) {
                        return None;
                    }
                    polls += 1;
                    if polls >= 6 {
                        assert_eq!(probe.dropped.load(Ordering::SeqCst), 0,
                            "the same completed bank owner must remain retained before the outer stop");
                    }
                    (polls == stop_at).then_some(reason)
                };
                let mut control = EffectProcessorControl::new(&mut checkpoint);
                let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
                    max_processor_instances: 1,
                    max_processor_bytes: 32,
                    ..EffectExecutionSessionConfig::uncached(16 * 1024 * 1024)
                });
                let result = session.apply_compiled_rgba_f32(input.view(), &graph, 0, &mut control);
                assert!(
                    matches!(result, Err(EffectFloatExecutionError::Stopped {
                    reason: observed }) if observed == reason),
                    "current stopped outcome at completed poll {stop_at}: {result:?}"
                );
                assert_eq!(
                    input, original,
                    "staged output cannot become authored input or published success"
                );
                assert_eq!(control.stop_reason(), Some(reason));
                assert_eq!(
                    probe.calls.load(Ordering::SeqCst),
                    1,
                    "no advanced DSP replay"
                );
                assert_eq!(
                    probe.dropped.load(Ordering::SeqCst),
                    1,
                    "one actual owner retires once"
                );
                assert_eq!(session.diagnostics().processor_instances, 0);
                let status =
                    effect_extension_runtime_status(&key).expect("registered provider status");
                assert!(
                    !status.disabled,
                    "owner stop is not an invalid provider fault"
                );
                assert!(status.last_error.is_none());
            }
        }
    }
    #[test]
    fn whole_graph_completed_output_keeps_original_precision_and_sole_resident() {
        let (_, probe, input, _) = fixture(0, 256, 257);
        let (key, graph) = public_graph(&probe);
        let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
            max_processor_instances: 1,
            max_processor_bytes: 32,
            ..EffectExecutionSessionConfig::uncached(16 * 1024 * 1024)
        });
        for frame_seed in 0..2 {
            let output = session
                .apply_compiled_rgba_f32(
                    input.view(),
                    &graph,
                    frame_seed,
                    &mut EffectProcessorControl::uncancelled(),
                )
                .expect("same valid public graph owner");
            assert_eq!(output.extent(), input.extent());
            assert_eq!(output.format(), input.format());
            assert!(output.pixels().iter().all(|p| *p == [0.5, -0.5, 1.5, 0.25]));
            assert_eq!(session.diagnostics().processor_instances, 1);
        }
        assert_eq!(
            probe.calls.load(Ordering::SeqCst),
            2,
            "uncacheable invokes exactly once per authorized frame"
        );
        assert_eq!(probe.dropped.load(Ordering::SeqCst), 0);
        let status = effect_extension_runtime_status(&key).expect("registered provider");
        assert!(!status.disabled);
        assert!(status.last_error.is_none());
        drop(session);
        assert_eq!(probe.dropped.load(Ordering::SeqCst), 1);
    }
}

#[cfg(test)]
mod gui_reconciliation_contract_tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    const RETAINED_GUI_BYTES: usize = 8;

    #[derive(Debug, Clone, Copy)]
    enum Behavior {
        Healthy,
        Failure,
        OpaquePanic,
    }
    #[derive(Debug)]
    struct Instance {
        owner: mondrian_core::EffectProcessorOwnerId,
        behavior: Behavior,
        unreleasable_backing_bytes: usize,
        reconciled: Arc<AtomicUsize>,
        dropped: Arc<AtomicUsize>,
        payload_dropped: Arc<AtomicUsize>,
        processed: Arc<AtomicUsize>,
    }
    #[derive(Debug)]
    struct OpaquePayload(Arc<AtomicUsize>);
    impl Drop for OpaquePayload {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
            panic!("foreign panic-payload destructor must never execute");
        }
    }
    impl Drop for Instance {
        fn drop(&mut self) {
            self.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl EffectFloatProcessorInstance for Instance {
        fn native_owner_id(&self) -> Option<mondrian_core::EffectProcessorOwnerId> {
            Some(self.owner)
        }

        fn reusable_backing_bytes(&self) -> usize {
            self.unreleasable_backing_bytes
        }

        fn release_idle_reusable_backing(&mut self) -> bool {
            self.unreleasable_backing_bytes == 0
        }

        fn reconcile_gui(
            &mut self,
            remaining_working_bytes: usize,
        ) -> mondrian_core::Result<Option<crate::EffectProcessorGuiActionFeedback>> {
            self.reconciled.fetch_add(1, Ordering::SeqCst);
            match self.behavior {
                Behavior::Healthy => {
                    let growth = RETAINED_GUI_BYTES.saturating_sub(self.unreleasable_backing_bytes);
                    assert!(growth <= remaining_working_bytes);
                    self.unreleasable_backing_bytes = RETAINED_GUI_BYTES;
                    Ok(None)
                }
                Behavior::Failure => Err(MondrianError::WorkflowStepFailed {
                    step_id: "owned_gui_qualification".to_owned(),
                    reason: "paired action refused".to_owned(),
                }),
                Behavior::OpaquePanic => {
                    std::panic::panic_any(OpaquePayload(self.payload_dropped.clone()))
                }
            }
        }
        fn process(
            &mut self,
            _: &mut crate::EffectFloatFrame,
            _: &serde_json::Value,
            _: i64,
            _: &mut EffectProcessorControl<'_>,
            _resources: &mut crate::EffectProcessorResources<'_>,
        ) -> std::result::Result<
            Option<crate::EffectProcessorFeedback>,
            EffectProcessorInvocationError,
        > {
            self.processed.fetch_add(1, Ordering::SeqCst);
            panic!("idle GUI reconciliation cannot render or replay native DSP");
        }
    }

    #[test]
    fn idle_gui_reconciliation_retains_same_healthy_owner_and_retires_failed_owner_once() {
        let reconciled = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicUsize::new(0));
        let payload_dropped = Arc::new(AtomicUsize::new(0));
        let processed = Arc::new(AtomicUsize::new(0));
        let mut residency = FloatProcessorResidency::default();
        let mut healthy_key = None;
        for behavior in [Behavior::Healthy, Behavior::Failure, Behavior::OpaquePanic] {
            let request = EffectFloatProcessorPreparation {
                project_geometry: None,
                input_role: crate::EffectFloatProcessorInputRole::SingleImage,
                occurrence_id: mondrian_core::EffectId::new().into(),
                width: 1,
                height: 1,
                format: crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightFloat,
                ),
            };
            let key = ResourceKey {
                request,
                revision: 7,
                mode: ResourceRenderMode::Independent,
                parallelism: NonZeroUsize::MIN,
                independent_image_owner: false,
                preparation_device: None,
            };
            if matches!(behavior, Behavior::Healthy) {
                healthy_key = Some((request.occurrence_id, key.revision));
            }
            residency.entries.push_back((
                key,
                64,
                Box::new(Instance {
                    owner: mondrian_core::EffectProcessorOwnerId::new(),
                    behavior,
                    unreleasable_backing_bytes: 0,
                    reconciled: reconciled.clone(),
                    dropped: dropped.clone(),
                    payload_dropped: payload_dropped.clone(),
                    processed: processed.clone(),
                }),
            ));
            residency.bytes += 64;
        }
        assert_eq!(residency.reconcile_gui((1024, 1024)), 2);
        assert_eq!(residency.counts(), (1, 64 + RETAINED_GUI_BYTES));
        assert_eq!(
            residency
                .entries
                .front()
                .map(|entry| (entry.0.request.occurrence_id, entry.0.revision)),
            healthy_key
        );
        assert_eq!(reconciled.load(Ordering::SeqCst), 3);
        assert_eq!(dropped.load(Ordering::SeqCst), 2);
        assert_eq!(payload_dropped.load(Ordering::SeqCst), 0);
        assert_eq!(processed.load(Ordering::SeqCst), 0);
        assert_eq!(residency.reconcile_gui((1024, 1024)), 0);
        assert_eq!(residency.counts(), (1, 64 + RETAINED_GUI_BYTES));
        assert_eq!(reconciled.load(Ordering::SeqCst), 4);
        assert_eq!(dropped.load(Ordering::SeqCst), 2);
        drop(residency);
        assert_eq!(dropped.load(Ordering::SeqCst), 3);
        assert_eq!(payload_dropped.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn idle_native_action_addresses_the_same_retained_owner_under_the_working_grant() {
        use mondrian_core::EffectProcessorOwnerId;
        let occurrence = EffectId::new().into();
        let request = EffectFloatProcessorPreparation {
            project_geometry: None,
            input_role: crate::EffectFloatProcessorInputRole::SingleImage,
            occurrence_id: occurrence,
            width: 1,
            height: 1,
            format: crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightFloat,
            ),
        };
        let mut residency = FloatProcessorResidency::default();
        let selected = EffectProcessorOwnerId::new();
        let sibling = EffectProcessorOwnerId::new();
        let ordered = EffectProcessorOwnerId::new();
        let dropped = Arc::new(AtomicUsize::new(0));
        let processed = Arc::new(AtomicUsize::new(0));
        let processed_or_retired = Arc::new(AtomicUsize::new(0));
        let bytes = 64;
        for (revision, (owner, mode)) in [
            (selected, ResourceRenderMode::Independent),
            (sibling, ResourceRenderMode::Independent),
            (
                ordered,
                ResourceRenderMode::Ordered(EffectSequentialRenderScope::ROOT),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            residency.entries.push_back((
                ResourceKey {
                    request,
                    revision: revision as u64 + 1,
                    mode,
                    parallelism: NonZeroUsize::MIN,
                    independent_image_owner: false,
                    preparation_device: None,
                },
                bytes,
                Box::new(Instance {
                    owner,
                    behavior: Behavior::Healthy,
                    unreleasable_backing_bytes: 0,
                    reconciled: processed_or_retired.clone(),
                    dropped: dropped.clone(),
                    payload_dropped: processed_or_retired.clone(),
                    processed: processed.clone(),
                }),
            ));
            residency.bytes += bytes;
        }
        let grant = residency.resident_bytes() + 16;
        let invoke =
            |instance: &mut Instance, remaining| -> Result<Option<EffectProcessorOwnerId>> {
                assert_eq!(remaining, if instance.owner == sibling { bytes } else { 0 });
                Ok(Some(instance.owner))
            };
        for unauthorized in [ordered, EffectProcessorOwnerId::new()] {
            assert_eq!(
                residency
                    .invoke_retained_native_idle(
                        occurrence,
                        unauthorized,
                        16,
                        (grant, grant),
                        invoke
                    )
                    .unwrap(),
                None
            );
        }
        assert_eq!(
            residency
                .invoke_retained_native_idle(
                    EffectId::new().into(),
                    selected,
                    16,
                    (grant, grant),
                    invoke
                )
                .unwrap(),
            None
        );
        assert!(residency
            .invoke_retained_native_idle(occurrence, selected, 17, (grant, grant), invoke)
            .is_err());
        assert_eq!(residency.counts(), (3, 3 * bytes));
        assert_eq!(dropped.load(Ordering::SeqCst), 0);
        assert_eq!(
            residency
                .invoke_retained_native_idle(occurrence, selected, 16, (grant, grant), invoke)
                .unwrap(),
            Some(selected)
        );
        assert!(residency
            .invoke_retained_native_idle::<Instance, ()>(
                occurrence,
                selected,
                16,
                (grant, grant),
                |_, _| panic!("owned action failure")
            )
            .is_err());
        assert_eq!(residency.counts(), (2, 2 * bytes));
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
        assert_eq!(
            residency
                .invoke_retained_native_idle(occurrence, sibling, 16, (grant, grant), invoke)
                .unwrap(),
            Some(sibling)
        );
        assert_eq!(
            residency
                .invoke_retained_native_idle(occurrence, selected, 16, (grant, grant), invoke)
                .unwrap(),
            None
        );
        let evicted = EffectProcessorOwnerId::new();
        for (target, expected) in [(sibling, Some(sibling)), (evicted, None)] {
            residency.entries.push_front((
                ResourceKey {
                    request,
                    revision: 7,
                    mode: ResourceRenderMode::Independent,
                    parallelism: NonZeroUsize::MIN,
                    independent_image_owner: false,
                    preparation_device: None,
                },
                bytes,
                Box::new(Instance {
                    owner: evicted,
                    behavior: Behavior::Healthy,
                    unreleasable_backing_bytes: bytes,
                    reconciled: processed_or_retired.clone(),
                    dropped: dropped.clone(),
                    payload_dropped: processed_or_retired.clone(),
                    processed: processed.clone(),
                }),
            ));
            residency.bytes += bytes;
            assert_eq!(
                residency
                    .invoke_retained_native_idle(
                        occurrence,
                        target,
                        16,
                        (2 * bytes + 16, 2 * bytes + 16),
                        |instance: &mut Instance, remaining| {
                            assert_eq!(remaining, 0);
                            Ok(Some(instance.owner))
                        },
                    )
                    .unwrap(),
                expected,
                "reclamation must preserve the original idle owner identity",
            );
        }
        assert_eq!(dropped.load(Ordering::SeqCst), 3);
        let idle_before = residency.resident_bytes();
        let headroom = bytes / 2;
        let limits = (idle_before + headroom, idle_before + headroom);
        residency
            .invoke_retained_native_idle(
                occurrence,
                sibling,
                0,
                limits,
                |instance: &mut Instance, remaining| {
                    assert_eq!(instance.owner, sibling);
                    assert_eq!(remaining, headroom);
                    instance.unreleasable_backing_bytes = headroom;
                    Ok(Some(()))
                },
            )
            .unwrap()
            .expect("the same idle owner settled its admitted growth");
        assert_eq!(residency.resident_bytes(), idle_before + headroom);
        residency
            .invoke_retained_native_idle(
                occurrence,
                sibling,
                0,
                limits,
                |instance: &mut Instance, remaining| {
                    assert_eq!(
                        remaining, 0,
                        "the retained growth reduces the next working grant"
                    );
                    instance.unreleasable_backing_bytes = 0;
                    Ok(Some(()))
                },
            )
            .unwrap()
            .expect("the original owner released its idle backing");
        assert_eq!(residency.resident_bytes(), idle_before);
        assert!(residency
            .invoke_retained_native_idle(
                occurrence,
                sibling,
                0,
                limits,
                |instance: &mut Instance, remaining| {
                    instance.unreleasable_backing_bytes = remaining + 1;
                    Ok(Some(()))
                },
            )
            .is_err());
        assert_eq!(residency.counts(), (1, bytes));
        assert_eq!(dropped.load(Ordering::SeqCst), 4);
        let replacement = EffectProcessorOwnerId::new();
        residency.entries.push_back((
            ResourceKey {
                request,
                revision: 8,
                mode: ResourceRenderMode::Independent,
                parallelism: NonZeroUsize::MIN,
                independent_image_owner: false,
                preparation_device: None,
            },
            bytes,
            Box::new(Instance {
                owner: replacement,
                behavior: Behavior::Healthy,
                unreleasable_backing_bytes: 0,
                reconciled: processed_or_retired.clone(),
                dropped: dropped.clone(),
                payload_dropped: processed_or_retired.clone(),
                processed: processed.clone(),
            }),
        ));
        residency.bytes += bytes;
        assert_eq!(
            residency
                .invoke_retained_native_idle(
                    occurrence,
                    replacement,
                    0,
                    (idle_before + headroom, idle_before),
                    |instance: &mut Instance, remaining| {
                        assert_eq!(remaining, headroom);
                        instance.unreleasable_backing_bytes = headroom;
                        Ok(Some(()))
                    },
                )
                .unwrap(),
            None,
            "an idle action can use working headroom without keeping an over-budget owner",
        );
        assert_eq!(residency.counts(), (1, bytes));
        assert_eq!(dropped.load(Ordering::SeqCst), 5);
        assert_eq!(processed.load(Ordering::SeqCst), 0);
        assert_eq!(processed_or_retired.load(Ordering::SeqCst), 0);
    }
}

#[cfg(test)]
mod source_tests {
    use super::*;
    use crate::*;
    use mondrian_core::{automation::PropertyBag, TimelineTime, WorkingColorSpace};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum SourceCapacityCase {
        Same,
        OversizedSuccess,
        OversizedHostRefusal,
        OversizedUserBlocked,
    }
    #[derive(Debug)]
    struct SourceFactory {
        calls: Arc<AtomicUsize>,
        prepared: Arc<AtomicUsize>,
        dropped: Arc<AtomicUsize>,
        capacity: SourceCapacityCase,
    }
    #[derive(Debug)]
    struct SourceInstance {
        calls: Arc<AtomicUsize>,
        dropped: Arc<AtomicUsize>,
        capacity: SourceCapacityCase,
        owner: mondrian_core::EffectProcessorOwnerId,
    }
    impl Drop for SourceInstance {
        fn drop(&mut self) {
            self.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl EffectFloatProcessorFactory for SourceFactory {
        fn input_role(&self) -> EffectFloatProcessorInputRole {
            EffectFloatProcessorInputRole::NoImage
        }
        fn alpha_contract(&self) -> EffectAlphaContract {
            EffectAlphaContract::SOURCE_FLOAT
        }
        fn feedback_budget_bytes(&self) -> usize {
            if self.capacity == SourceCapacityCase::Same {
                0
            } else {
                EffectProcessorFeedbackSnapshot::maximum_retained_bytes()
            }
        }
        fn storage(
            &self,
            request: EffectFloatProcessorSizing,
        ) -> Result<EffectFloatProcessorStorage> {
            assert_eq!(request.alpha_formats, ColorFrameAlphaFormats::FLOAT_OUTPUT);
            let retained = std::mem::size_of::<SourceInstance>();
            EffectFloatProcessorStorage::new(64 + self.feedback_budget_bytes(), retained)
        }
        fn prepare(
            &self,
            request: EffectFloatProcessorPreparation,
            _: &mut EffectProcessorControl<'_>,
        ) -> Result<Box<dyn EffectFloatProcessorInstance>> {
            assert_eq!(request.input_role, EffectFloatProcessorInputRole::NoImage);
            self.prepared.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(SourceInstance {
                calls: self.calls.clone(),
                dropped: self.dropped.clone(),
                capacity: self.capacity,
                owner: mondrian_core::EffectProcessorOwnerId::new(),
            }))
        }
    }
    impl EffectFloatProcessorInstance for SourceInstance {
        fn process(
            &mut self,
            output: &mut EffectFloatFrame,
            params: &serde_json::Value,
            _: i64,
            control: &mut EffectProcessorControl<'_>,
            _resources: &mut crate::EffectProcessorResources<'_>,
        ) -> std::result::Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError>
        {
            control.check()?;
            self.calls.fetch_add(1, Ordering::SeqCst);
            let time = params["time"].as_f64().expect("exact evaluated source time") as f32;
            for pixel in output.pixels_mut() {
                *pixel = [time, 0.25, 0.5, 0.75];
            }
            if self.capacity == SourceCapacityCase::Same {
                return Ok(None);
            }
            let original_extent = output.extent();
            let original_format = output.format();
            let admitted_bytes = output.retained_bytes();
            let admitted_capacity = admitted_bytes / std::mem::size_of::<[f32; 4]>();
            let mut oversized = Vec::new();
            oversized
                .try_reserve_exact(admitted_capacity.checked_add(31).unwrap())
                .expect("deliberate provider over-allocation");
            oversized.extend_from_slice(output.pixels());
            assert!(
                oversized.capacity() > admitted_capacity,
                "actual returned capacity, not logical len"
            );
            *output = EffectFloatFrame::from_pixels(
                original_extent,
                original_format,
                mondrian_core::ImageSampling::UNIT_SQUARE,
                oversized,
            )
            .expect("same finite extent/format/len");
            assert_eq!(output.extent(), EffectFrameExtent::new(3, 2));
            assert_eq!(output.len(), 6);
            assert!(output.retained_bytes() > admitted_bytes);
            let blocked = self.capacity == SourceCapacityCase::OversizedUserBlocked;
            let persistent = blocked.then(|| {
                EffectProcessorNotice::new(
                    EffectProcessorNoticeKind::Error,
                    "repair".to_owned(),
                    String::new(),
                )
                .unwrap()
            });
            let feedback = EffectProcessorFeedback {
                owner: self.owner,
                origin: EffectProcessorExecutionOrigin::InProcess,
                snapshot: EffectProcessorFeedbackSnapshot::new(1, 1, 1, persistent, None, vec![])
                    .unwrap(),
            };
            match self.capacity {
                SourceCapacityCase::Same => unreachable!(),
                SourceCapacityCase::OversizedSuccess => Ok(Some(feedback)),
                SourceCapacityCase::OversizedHostRefusal => {
                    Err(EffectProcessorInvocationError::HostResourceRefused(
                        EffectProcessorHostResourceRefusal::OutputCapacity {
                            required_bytes: output.retained_bytes(),
                            admitted_bytes,
                        },
                    ))
                }
                SourceCapacityCase::OversizedUserBlocked => Err(
                    EffectProcessorInvocationError::UserBlocked(Box::new(feedback)),
                ),
            }
        }
    }
    fn fixture(
        capacity: SourceCapacityCase,
    ) -> (
        Arc<AtomicUsize>,
        Arc<AtomicUsize>,
        Arc<AtomicUsize>,
        PreparedEffectProgram,
    ) {
        let calls = Arc::new(AtomicUsize::new(0));
        let prepared = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicUsize::new(0));
        let key = format!("test.source.{}", mondrian_core::EffectId::new());
        register_effect_definition(
            EffectDefinition::new(
                &key,
                "Source",
                PropertyBag::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32,
                determinism: EffectDeterminism::Nondeterministic,
                roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
                ..EffectExecutionContract::IDENTITY
            })
            .with_extension_contract(EffectExtensionContract::new("1.0.0"))
            .with_custom_float_processor_factory(
                Arc::new(|_, context| Ok(Some(serde_json::json!({"time":context.time.to_f64()})))),
                None,
                EffectCachePolicy::Uncacheable,
                Arc::new(SourceFactory {
                    calls: calls.clone(),
                    prepared: prepared.clone(),
                    dropped: dropped.clone(),
                    capacity,
                }),
            ),
        )
        .expect("source definition");
        let effect = instantiate_effect_node(EffectType::External(key)).expect("source occurrence");
        let program =
            PreparedEffectProgram::prepare(&[effect], &[], WorkingColorSpace::LinearRec709)
                .expect("prepared source");
        (calls, prepared, dropped, program)
    }
    fn format() -> EffectValueFormat {
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightFloat,
        )
    }
    #[test]
    fn zero_input_prepared_graph_reuses_same_bank_without_external_source_or_pixel_cache() {
        let (calls, prepared, _, program) = fixture(SourceCapacityCase::Same);
        let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
            max_processor_instances: 1,
            max_processor_bytes: 128,
            ..EffectExecutionSessionConfig::uncached(4096)
        });
        for time in [0, 3, 1, 3] {
            let graph =
                program.evaluate(TimelineTime::new(time, 1).unwrap()).expect("evaluated graph");
            assert!(graph.schedule().ordered_nodes.iter().all(|id| !matches!(
                graph.graph().node(*id).unwrap().kind,
                EffectGraphNodeKind::Source
            )));
            assert!(crate::gpu_plan::lower_effect_graph_to_gpu_plan(&graph).is_err());
            let output = session
                .generate_compiled_rgba_f32(
                    EffectFrameExtent::new(3, 2),
                    format(),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &graph,
                    999,
                    &mut EffectProcessorControl::uncancelled(),
                )
                .expect("source output");
            assert_eq!(output.pixels(), &[[time as f32, 0.25, 0.5, 0.75]; 6]);
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            4,
            "uncacheable repeats execute"
        );
        assert_eq!(
            prepared.load(Ordering::SeqCst),
            1,
            "same extent/role/revision reuses original bank owner"
        );
        assert_eq!(session.diagnostics().processor_instances, 1);
        assert_eq!(session.diagnostics().cache_entries, 0);
    }
    #[test]
    fn zero_input_target_sampling_changes_without_repreparing_bank_owner() {
        let (calls, prepared, _, program) = fixture(SourceCapacityCase::Same);
        let graph = program.evaluate(TimelineTime::new(3, 1).unwrap()).unwrap();
        let target = mondrian_core::ImageSampling::new(
            mondrian_core::SampleAspectRatio::new(3, 2).unwrap(),
            [
                mondrian_core::Rational::new(1, 2),
                mondrian_core::Rational::new(2, 3),
            ],
        )
        .unwrap();
        let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
            max_processor_instances: 1,
            max_processor_bytes: 128,
            ..EffectExecutionSessionConfig::uncached(4096)
        });
        for sampling in [target, mondrian_core::ImageSampling::UNIT_SQUARE, target] {
            let output = session
                .generate_compiled_rgba_f32(
                    EffectFrameExtent::new(3, 2),
                    format(),
                    sampling,
                    &graph,
                    999,
                    &mut EffectProcessorControl::uncancelled(),
                )
                .unwrap();
            assert_eq!(output.sampling(), sampling);
            assert_eq!(output.pixels(), &[[3.0, 0.25, 0.5, 0.75]; 6]);
        }
        assert_eq!(prepared.load(Ordering::SeqCst), 1);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(session.diagnostics().processor_instances, 1);
    }

    #[test]
    fn embedded_source_staging_is_independent_of_external_alpha_and_keeps_generate_strict() {
        use mondrian_core::ColorFrameAlpha;
        let (calls, prepared, _, program) = fixture(SourceCapacityCase::Same);
        let graph = program.evaluate(TimelineTime::new(3, 1).unwrap()).unwrap();
        let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
            max_processor_instances: 1,
            max_processor_bytes: 128,
            ..EffectExecutionSessionConfig::uncached(4096)
        });
        for alpha in [
            ColorFrameAlpha::StraightCoverage,
            ColorFrameAlpha::PremultipliedCoverage,
            ColorFrameAlpha::Opaque,
            ColorFrameAlpha::PremultipliedFloat,
            ColorFrameAlpha::StraightCoverage,
        ] {
            let pixels = [[0.125, 0.25, 0.5, 1.0]; 6];
            let input = EffectFloatFrameView::new(
                EffectFrameExtent::new(3, 2),
                format().with_alpha(alpha),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &pixels,
            );
            let output = session
                .apply_compiled_rgba_f32(
                    input,
                    &graph,
                    0,
                    &mut EffectProcessorControl::uncancelled(),
                )
                .unwrap();
            assert_eq!(input.format().alpha(), alpha);
            assert_eq!(pixels, [[0.125, 0.25, 0.5, 1.0]; 6]);
            assert_eq!(output.format(), format());
            assert_eq!(output.pixels(), &[[3.0, 0.25, 0.5, 0.75]; 6]);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 5);
        assert_eq!(
            prepared.load(Ordering::SeqCst),
            1,
            "unrelated input alpha cannot rekey source ownership"
        );
        let error = session
            .generate_compiled_rgba_f32(
                EffectFrameExtent::new(3, 2),
                format().with_alpha(ColorFrameAlpha::StraightCoverage),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &graph,
                0,
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap_err();
        assert!(matches!(
            error,
            EffectFloatExecutionError::UnsupportedNode { .. }
        ));
        assert_eq!(
            calls.load(Ordering::SeqCst),
            5,
            "explicit unsupported target refused before DSP"
        );
        assert_eq!(prepared.load(Ordering::SeqCst), 1);
        assert_eq!(session.diagnostics().processor_instances, 1);
    }

    #[test]
    fn zero_input_stop_after_provider_work_never_publishes_or_retains_the_owner() {
        let (calls, _, _, program) = fixture(SourceCapacityCase::Same);
        let graph = program.evaluate(TimelineTime::ZERO).unwrap();
        let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
            max_processor_instances: 1,
            max_processor_bytes: 128,
            ..EffectExecutionSessionConfig::uncached(4096)
        });
        let mut stop =
            || (calls.load(Ordering::SeqCst) > 0).then_some(EffectProcessorStopReason::Canceled);
        let result = session.generate_compiled_rgba_f32(
            EffectFrameExtent::new(3, 2),
            format(),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &graph,
            0,
            &mut EffectProcessorControl::new(&mut stop),
        );
        assert_eq!(
            result,
            Err(EffectFloatExecutionError::Stopped { reason: EffectProcessorStopReason::Canceled })
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(session.diagnostics().processor_instances, 0);
        assert_eq!(session.diagnostics().cache_entries, 0);
    }

    #[test]
    fn oversized_source_output_is_terminal_before_all_recoverable_dispositions() {
        for (capacity, canceled) in [
            (SourceCapacityCase::OversizedSuccess, false),
            (SourceCapacityCase::OversizedHostRefusal, false),
            (SourceCapacityCase::OversizedUserBlocked, false),
            (SourceCapacityCase::OversizedSuccess, true),
        ] {
            let (calls, prepared, dropped, program) = fixture(capacity);
            let graph = program.evaluate(TimelineTime::ZERO).unwrap();
            let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
                max_processor_instances: 1,
                max_processor_bytes: 128,
                ..EffectExecutionSessionConfig::uncached(1024 * 1024)
            });
            let mut stop = || {
                (canceled && calls.load(Ordering::SeqCst) > 0)
                    .then_some(EffectProcessorStopReason::Canceled)
            };
            let mut control = EffectProcessorControl::new(&mut stop);
            let result = session.generate_compiled_rgba_f32(
                EffectFrameExtent::new(3, 2),
                format(),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &graph,
                0,
                &mut control,
            );
            if canceled {
                assert_eq!(
                    result,
                    Err(EffectFloatExecutionError::Stopped {
                        reason: EffectProcessorStopReason::Canceled
                    })
                );
            } else {
                assert!(
                    matches!(&result,Err(EffectFloatExecutionError::CustomProcessor(EffectExecutionError::CustomProcessorFailed {reason,..}))
                    if reason.contains("source output storage exceeds the admitted staging allocation")),
                    "{capacity:?}: {result:?}"
                );
            }
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            assert_eq!(prepared.load(Ordering::SeqCst), 1);
            assert_eq!(
                dropped.load(Ordering::SeqCst),
                1,
                "bad original owner is not retained"
            );
            assert_eq!(session.diagnostics().processor_instances, 0);
            assert_eq!(session.diagnostics().processor_bytes, 0);
            assert_eq!(session.diagnostics().cache_entries, 0);
            assert!(
                control.take_feedback().unwrap().is_empty(),
                "no claimed-success or blocked receipt is published"
            );
        }
    }

    #[test]
    fn source_role_alpha_extent_budget_and_stop_refuse_before_provider_work() {
        let (calls, prepared, _, program) = fixture(SourceCapacityCase::Same);
        let graph = program.evaluate(TimelineTime::ZERO).unwrap();
        let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(0));
        assert!(session
            .generate_compiled_rgba_f32(
                EffectFrameExtent::new(3, 2),
                format(),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &graph,
                0,
                &mut EffectProcessorControl::uncancelled()
            )
            .is_err());
        assert!(session
            .generate_compiled_rgba_f32(
                EffectFrameExtent::new(0, 2),
                format(),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &graph,
                0,
                &mut EffectProcessorControl::uncancelled()
            )
            .is_err());
        let mut stopped = || Some(EffectProcessorStopReason::Canceled);
        assert!(session
            .generate_compiled_rgba_f32(
                EffectFrameExtent::new(3, 2),
                format(),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &graph,
                0,
                &mut EffectProcessorControl::new(&mut stopped)
            )
            .is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(prepared.load(Ordering::SeqCst), 0);
        assert!(!EffectAlphaContract::new(
            ColorFrameAlphaFormats::NONE,
            EffectAlphaOutputContract::Preserve
        )
        .is_valid_source());
        assert!(!EffectAlphaContract::NATIVE_FLOAT.is_valid_source());
        assert!(!EffectAlphaContract::SOURCE_FLOAT.is_valid());
        let identity = identity_compiled_effect_graph().unwrap();
        assert!(session
            .generate_compiled_rgba_f32(
                EffectFrameExtent::new(1, 1),
                format(),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &identity,
                0,
                &mut EffectProcessorControl::uncancelled()
            )
            .is_err());
        let factory: Arc<dyn EffectFloatProcessorFactory> = Arc::new(SourceFactory {
            calls: calls.clone(),
            prepared: prepared.clone(),
            dropped: Arc::new(AtomicUsize::new(0)),
            capacity: SourceCapacityCase::Same,
        });
        let mut output = EffectFloatFrame::from_pixels(
            EffectFrameExtent::new(1, 1),
            format(),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            vec![[0.; 4]],
        )
        .unwrap();
        let mut bank = FloatProcessorResidency::default();
        let mut request = EffectFloatProcessorPreparation {
            project_geometry: None,
            input_role: EffectFloatProcessorInputRole::SingleImage,
            format: format(),
            occurrence_id: mondrian_core::EffectId::new().into(),
            width: 1,
            height: 1,
        };
        assert!(bank
            .process(
                &factory,
                request,
                1,
                1,
                128,
                4096,
                &mut output,
                &serde_json::json!({}),
                0,
                &mut EffectProcessorControl::uncancelled()
            )
            .is_err());
        request.input_role = EffectFloatProcessorInputRole::NoImage;
        request.format = format().with_alpha(mondrian_core::ColorFrameAlpha::StraightCoverage);
        output = EffectFloatFrame::from_pixels(
            EffectFrameExtent::new(1, 1),
            request.format,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            vec![[0.; 4]],
        )
        .unwrap();
        assert!(bank
            .process(
                &factory,
                request,
                1,
                1,
                128,
                4096,
                &mut output,
                &serde_json::json!({}),
                0,
                &mut EffectProcessorControl::uncancelled()
            )
            .is_err());
        assert_eq!(prepared.load(Ordering::SeqCst), 0);
    }
}
