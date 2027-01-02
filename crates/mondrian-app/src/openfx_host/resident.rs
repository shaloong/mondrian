//! Exclusive supervised native session, bounded control packets and shared frames.
use super::*;
use std::io::{self, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::Child;
use std::thread;
mod binary_revision;
mod exchange;
use exchange::{ExchangeInputs, RenderResources};
pub(super) mod child_diagnostic;
use binary_revision::{ResidentBinary, StartupBinaryVerification};
mod close_observation;
mod current_source;
use mondrian_effects::{EffectFloatImageInput, EffectProcessorStopReason};
mod diagnostic;
use child_diagnostic::ChildProbe;
#[cfg(any(test, feature = "validation"))]
pub use child_diagnostic::OpenFxNativeRenderPhase;
pub use child_diagnostic::{OpenFxChildRenderDiagnostic, OpenFxChildRenderPhase};
pub(super) mod image_input;
pub(super) mod image_scratch;
mod instance_admission;
mod source_views;
use instance_admission::{InstanceAdmission, InstanceClaim, InstanceDecision, InstanceLease};
type InstancePolicy = super::OpenFxInstancePolicy;
#[cfg(test)]
pub(crate) use instance_admission::class_has_live_instance;
pub(crate) use instance_admission::OpenFxInstanceWait;
mod render_admission;
use render_admission::{RenderLease, RenderWait};
#[cfg(test)]
mod image_sampling_tests;
mod named_inputs;
mod output_domain;
mod parameter_bytes;
pub(super) mod private_state_bytes;
#[cfg(test)]
mod time_blur_timing_tests;
pub use output_domain::OpenFxOutputDomain;
mod output_image;
mod writable_attachment;
#[cfg(test)]
pub(crate) use output_image::measure_graph_image;
use output_image::ImageCoverage;
pub(crate) use output_image::OpenFxImageDelivery;
#[cfg(any(target_os = "linux", target_os = "windows"))]
pub(crate) use output_image::{OpenClOutputOffer, OpenClRendererOutput};
pub use output_image::{OpenFxImageLayout, OpenFxProducedImage};

// Matches MondrianOpenFxPixelDepth in render.h, independent of graph precision.
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum NativePixelDepth {
    Float = 4,
    Byte = 1,
    Short = 2,
    Half = 3,
}

const RGBA_FLOAT_OUTPUT: NativeOutputLayout = NativeOutputLayout {
    components: OpenFxClipComponent::Rgba,
    depth: NativePixelDepth::Float,
    order: NativeOutputOrder::TopDown,
};

impl NativePixelDepth {
    fn from_native(value: c_int) -> Option<Self> {
        match value {
            4 => Some(Self::Float),
            1 => Some(Self::Byte),
            2 => Some(Self::Short),
            3 => Some(Self::Half),
            _ => None,
        }
    }

    const fn sample_bytes(self) -> usize {
        match self {
            Self::Float => size_of::<f32>(),
            Self::Byte => size_of::<u8>(),
            Self::Short | Self::Half => size_of::<u16>(),
        }
    }

    const fn pixel_bytes(self, components: OpenFxClipComponent) -> usize {
        self.sample_bytes() * components as usize
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum FramePurpose {
    Pixels,
    OutputDomain,
    Image(ImageCoverage),
}

/// Selects the backing reserved at session creation. Complete-image work
/// uses the existing per-action Source and Output grants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpenFxFrameTransport {
    Viewport,
    CompleteImage,
}

impl FramePurpose {
    fn image_coverage(self) -> Option<ImageCoverage> {
        match self {
            Self::Image(coverage) => Some(coverage),
            Self::Pixels | Self::OutputDomain => None,
        }
    }

    fn admit_transport(
        self,
        has_viewport: bool,
        viewport_input: bool,
    ) -> Result<(), OpenFxHostError> {
        if let Some(coverage) = self.image_coverage() {
            coverage.validate()?;
        }
        if !has_viewport && (self == Self::Pixels || viewport_input) {
            return Err(invalid(
                "request requires the session's fixed viewport mapping",
            ));
        }
        Ok(())
    }
}
// Parent result selection. Layout and support share the same native action,
// wire purpose and Question budget; deriving a layout is not a second request.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FrameAction {
    Pixels,
    OutputDomain,
    ImageLayout,
    Image(ImageCoverage, output_image::ImageTarget),
}
impl FrameAction {
    fn wire_purpose(self) -> FramePurpose {
        match self {
            Self::Pixels => FramePurpose::Pixels,
            Self::OutputDomain | Self::ImageLayout => FramePurpose::OutputDomain,
            Self::Image(coverage, _) => FramePurpose::Image(coverage),
        }
    }
}
enum FrameOutcome {
    Pixels(EffectFloatFrame),
    OutputDomain(OpenFxOutputDomain),
    Image(output_image::OpenFxImageDelivery),
    ImageLayout(OpenFxImageLayout),
}
pub(super) mod pump;
use pump::PacketWriteProgress;
pub(super) mod question;
pub(super) mod question_budget;
#[cfg(windows)]
mod retirement_wait;
pub(super) mod source_frames;
#[cfg(target_os = "windows")]
mod source_handle;
pub(super) mod source_input;
#[cfg(any(test, feature = "validation"))]
pub use diagnostic::OpenFxRenderDiagnostic;
pub use diagnostic::OpenFxRenderPhase;
use diagnostic::{ParentProbe, ProbeEvent};
#[cfg(test)]
pub(crate) use named_inputs::refuse_next_packet_allocation;
pub use named_inputs::InputRange as OpenFxInputRange;
pub(crate) use named_inputs::TransitionInputRanges;
pub use named_inputs::{OpenFxInputLayout, OpenFxInputPort};
#[cfg(test)]
pub(crate) use output_image::refuse_next_full_image_target;

/// Hidden executable mode for a context-bound resident native session.
pub const OPENFX_RESIDENT_WORKER_ARGUMENT: &str = "--internal-openfx-session-v13";
const ENDPOINT_ENV: &str = "MONDRIAN_INTERNAL_OPENFX_ENDPOINT";
const NONCE_ENV: &str = "MONDRIAN_INTERNAL_OPENFX_NONCE";
// Windows initial clip images and on-demand replies share read-only handles.
pub(super) const VERSION: u16 = 122;
const POLL: Duration = Duration::from_millis(20);
const RETIRE: Duration = Duration::from_millis(100);
// Once native teardown is acknowledged or termination is issued, allow
// bounded OS exit observation on the retained Child.
const CHILD_EXIT_WAIT_BUDGET: Duration = Duration::from_secs(2);
const FRAME_TRANSFER_BYTES: usize = 1024 * 1024;
const FRAME_TRANSFER_PIXELS: usize = FRAME_TRANSFER_BYTES / std::mem::size_of::<[f32; 4]>();

fn valid_transient_raster_bytes(bytes: usize) -> bool {
    // The parent additionally binds the amount to its selection and frame.
    bytes != 0 && bytes <= OPENCL_STAGING_BUFFERS * MAX_FRAME_BYTES
}

/// OFX Float describes association, not the narrower Coverage numeric domain.
/// Current and additional Source images must use the same lossless mapping.
const fn native_alpha_association(alpha: mondrian_core::ColorFrameAlpha) -> c_int {
    use mondrian_core::ColorFrameAlpha::*;
    match alpha {
        StraightCoverage | StraightFloat => 0,
        PremultipliedCoverage | PremultipliedFloat => 1,
        Opaque => 2,
    }
}

#[cfg(target_os = "macos")]
mod anonymous_frame;
#[cfg(target_os = "linux")]
mod descriptor_channel;
#[cfg(target_os = "macos")]
mod metal_surface;
#[cfg(target_os = "macos")]
mod source_transfer;

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ViewportStorage {
    File { path: PathBuf },
    FilePort { ticket: u64 },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Prepare {
    viewer_overlay: OpenFxOverlayMode,
    context: OpenFxContext,
    input_layout: OpenFxInputLayout,
    render_mode: OpenFxRenderMode,
    backend: OpenFxRenderBackend,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    opencl_device: Option<OpenFxOpenClDevice>,
    callback_workers: u32,
    parameter_bytes_support: OpenFxBytesSupport,
    version: u16,
    nonce: String,
    binary_path: PathBuf,
    bundle_path: PathBuf,
    binary_content: VerifiedBinaryContent,
    plugin: OpenFxPluginDescriptor,
    project_geometry: EffectProjectGeometry,
    width: u32,
    height: u32,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    viewport: Option<ViewportStorage>,
    input_alpha: mondrian_core::ColorFrameAlpha,
    owner: mondrian_core::EffectProcessorOwnerId,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    OutputReply {
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
        spec: output_image::ImageSpec,
        target: output_image::TargetReply,
        retain_device: bool,
    },
    Render {
        purpose: FramePurpose,
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
        gui_open: bool,
        interactive_render: bool,
        question_work: bool,
        callback_workers: u32,
        timing: OpenFxRenderTiming,
        sampling: mondrian_core::ImageSampling,
        parameters: BTreeMap<String, OpenFxParameterBinding>,
        parameter_bytes: Option<parameter_bytes::Manifest>,
        viewer_edit_sequence: Option<u64>,
        diagnostic: bool,
        #[serde(deserialize_with = "source_frames::required_optional")]
        sources: Option<source_frames::Manifest>,
        #[serde(deserialize_with = "named_inputs::required_optional")]
        named_inputs: Option<Box<[named_inputs::DeliveredInput]>>,
        resolve_input: bool,
        meter_suite_memory: bool,
    },
    Cancel {
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
    },
    InputReply {
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
        identity: source_input::InputIdentity,
        source: source_input::InputValue,
    },
    QuestionReply {
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
        identity: question::QuestionIdentity,
        reply: question::QuestionReply,
    },
    MemoryReply {
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
        service: MemoryService,
        required_bytes: usize,
        granted: bool,
    },
    InstanceReply {
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
        policy: InstancePolicy,
        decision: InstanceDecision,
    },
    RenderGrant {
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
        ordinal: u64,
    },
    Overlay {
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
        action: super::overlay::OverlayAction,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        raster_target: Option<writable_attachment::TargetReply>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        bytes_target: Option<private_state_bytes::Target>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        suite_limit: Option<usize>,
    },
    ParametricBackground {
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
        frame_sequence: u64,
        name: String,
        view: OpenFxParametricBackgroundView,
        target: writable_attachment::TargetReply,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        suite_limit: Option<usize>,
    },
    CapturePrivateState {
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
        invocation: u64,
        action: PrivateParameterAction,
        bytes_target: Option<private_state_bytes::Target>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        suite_limit: Option<usize>,
    },
    CloseGui {
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        suite_limit: Option<usize>,
    },
    ReleaseIdleDeviceBacking {
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
    },
    Shutdown {},
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum PrivateParameterAction {
    Synchronize,
    PressButton { name: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
enum MemoryService {
    OutputStaging { previous_bytes: usize },
    PluginSuite { ordinal: u64 },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[allow(
    clippy::large_enum_variant,
    reason = "fixed bounded diagnostic POD avoids a per-frame boxed allocation; inline size is charged by the host ledger"
)]
enum Response {
    #[cfg(target_os = "macos")]
    SourceChannelReady {
        nonce: String,
    },
    OutputNeeded {
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
        spec: output_image::ImageSpec,
        reusable_device_bytes: usize,
    },
    ImageRendered {
        sequence: u64,
        spec: output_image::ImageSpec,
        overlay_content: super::overlay::OverlayContent,
        feedback: mondrian_effects::EffectProcessorFeedbackSnapshot,
        worker_residency: WorkerResidency,
        #[serde(deserialize_with = "child_diagnostic::required_optional")]
        diagnostic: Option<OpenFxChildRenderDiagnostic>,
    },
    ImageRefused {
        sequence: u64,
        /// The native target extent, before parent-side transport and frame storage.
        native_target_bytes: usize,
        feedback: mondrian_effects::EffectProcessorFeedbackSnapshot,
        worker_residency: WorkerResidency,
        #[serde(deserialize_with = "child_diagnostic::required_optional")]
        diagnostic: Option<OpenFxChildRenderDiagnostic>,
    },
    OutputDomain {
        sequence: u64,
        domain: OpenFxOutputDomain,
        feedback: mondrian_effects::EffectProcessorFeedbackSnapshot,
        worker_residency: WorkerResidency,
        #[serde(deserialize_with = "child_diagnostic::required_optional")]
        diagnostic: Option<OpenFxChildRenderDiagnostic>,
    },
    InputNeeded {
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
        identity: source_input::InputIdentity,
    },
    Connected {
        version: u16,
        nonce: String,
    },
    Ready {
        version: u16,
        nonce: String,
    },
    Rendered {
        sequence: u64,
        alpha: mondrian_core::ColorFrameAlpha,
        overlay_content: super::overlay::OverlayContent,
        feedback: mondrian_effects::EffectProcessorFeedbackSnapshot,
        worker_residency: WorkerResidency,
        #[serde(deserialize_with = "child_diagnostic::required_optional")]
        diagnostic: Option<OpenFxChildRenderDiagnostic>,
    },
    UserBlocked {
        sequence: u64,
        feedback: mondrian_effects::EffectProcessorFeedbackSnapshot,
        worker_residency: WorkerResidency,
        #[serde(deserialize_with = "child_diagnostic::required_optional")]
        diagnostic: Option<OpenFxChildRenderDiagnostic>,
    },
    PreflightBudgetRefused {
        sequence: u64,
        required_bytes: usize,
        feedback: mondrian_effects::EffectProcessorFeedbackSnapshot,
        worker_residency: WorkerResidency,
        #[serde(deserialize_with = "child_diagnostic::required_optional")]
        diagnostic: Option<OpenFxChildRenderDiagnostic>,
    },
    MemoryNeeded {
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
        service: MemoryService,
        required_bytes: usize,
    },
    InstanceNeeded {
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
        policy: InstancePolicy,
    },
    RenderNeeded {
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
        ordinal: u64,
    },
    RenderReturned {
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
        ordinal: u64,
    },
    Rejected {
        sequence: u64,
        status: i32,
    },
    Progress {
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
        revision: u64,
        native_owner: u64,
        progress: mondrian_effects::EffectProcessorProgress,
    },
    Question {
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
        identity: question::QuestionIdentity,
        text: mondrian_effects::EffectProcessorNotice,
    },
    Canceled {
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
        actions_closed: bool,
    },
    OverlayCompleted {
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        frame_sequence: Option<u64>,
        result: super::OverlayResult,
        binary: Vec<private_state_bytes::WriteReceipt>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        feedback: Option<mondrian_effects::EffectProcessorFeedbackSnapshot>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        suite_memory_bytes: Option<usize>,
    },
    ParametricBackgroundCompleted {
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
        frame_sequence: u64,
        status: super::parametric_background::BackgroundStatus,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        feedback: Option<mondrian_effects::EffectProcessorFeedbackSnapshot>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        suite_memory_bytes: Option<usize>,
    },
    PrivateStateCaptured {
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
        invocation: u64,
        status: i32,
        edits: Vec<super::OverlayParameterEdit>,
        binary: Vec<private_state_bytes::WriteReceipt>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        feedback: Option<mondrian_effects::EffectProcessorFeedbackSnapshot>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        suite_memory_bytes: Option<usize>,
    },
    GuiClosed {
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
        #[serde(deserialize_with = "required_gui_feedback")]
        feedback: Option<mondrian_effects::EffectProcessorFeedbackSnapshot>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        suite_memory_bytes: Option<usize>,
    },
    DeviceBackingReleased {
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
        bytes: usize,
    },
    ActionsClosed {},
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkerResidency {
    native_bytes: usize,
    curve_bytes: usize,
    device_bytes: usize,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    suite_memory_bytes: Option<usize>,
}

fn required_gui_feedback<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<mondrian_effects::EffectProcessorFeedbackSnapshot>, D::Error> {
    Deserialize::deserialize(deserializer)
}

fn check_owner(
    checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    deadline: Instant,
) -> Result<(), OpenFxHostError> {
    checkpoint()?;
    if Instant::now() >= deadline {
        return Err(OpenFxHostError::DeadlineExceeded);
    }
    Ok(())
}

// The receipt confirms that the effect's SDK actions are over. Final module
// release and process exit share the existing budget measured from this receipt.
fn acknowledged_exit_deadline(
    response: Response,
    control_deadline: Instant,
    observed_at: Instant,
) -> Result<Instant, OpenFxHostError> {
    if observed_at >= control_deadline {
        return Err(OpenFxHostError::DeadlineExceeded);
    }
    if !matches!(response, Response::ActionsClosed {}) {
        return Err(unavailable("native session did not close"));
    }
    Ok(observed_at + CHILD_EXIT_WAIT_BUDGET)
}

// A real exit still settles the sole Child when its observation is late, but
// only a status observed strictly before the phase deadline is graceful.
struct ObservedRetirementExit {
    status: std::process::ExitStatus,
    graceful: Result<(), OpenFxHostError>,
}

// One nonblocking query of the existing owner, not a second waiter. The private
// clock/query seam also exercises the production deadline ordering in tests.
fn observe_retirement_exit(
    deadline: Instant,
    mut now: impl FnMut() -> Instant,
    mut query: impl FnMut() -> io::Result<Option<std::process::ExitStatus>>,
) -> Result<Option<ObservedRetirementExit>, OpenFxHostError> {
    if now() >= deadline {
        return Err(OpenFxHostError::DeadlineExceeded);
    }
    let status = query().map_err(control_error)?;
    let observed_at = now();
    match status {
        Some(status) => {
            let graceful = if observed_at >= deadline {
                Err(OpenFxHostError::DeadlineExceeded)
            } else if status.success() {
                Ok(())
            } else {
                Err(OpenFxHostError::WorkerFailed(status.to_string()))
            };
            Ok(Some(ObservedRetirementExit { status, graceful }))
        }
        None if observed_at >= deadline => Err(OpenFxHostError::DeadlineExceeded),
        None => Ok(None),
    }
}

// A cleanup-only wait on the retained Child. Early OS timeouts consume the
// remaining absolute budget; an actual late exit still establishes settlement.
fn wait_for_termination_until(
    deadline: Instant,
    mut now: impl FnMut() -> Instant,
    mut wait: impl FnMut(Duration) -> io::Result<Option<std::process::ExitStatus>>,
) -> io::Result<std::process::ExitStatus> {
    loop {
        let Some(remaining) = deadline.checked_duration_since(now()).filter(|time| !time.is_zero())
        else {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "native session termination was not confirmed within the cleanup wait budget",
            ));
        };
        if let Some(status) = wait(remaining)? {
            return Ok(status);
        }
    }
}

#[derive(Debug)]
struct ProcessOwner {
    child: Child,
    // Established before Ready and discarded when this exact child settles.
    binary: Option<ResidentBinary>,
    instance_lease: Option<InstanceLease>,
    described_instance_policy: Option<InstancePolicy>,
    render_lease: Option<(u64, RenderLease)>,
    // A published external output must outlive this process or its exact return.
    pending_output: Option<output_image::Pending>,
    #[cfg(target_os = "linux")]
    descriptors: descriptor_channel::Sender,
    state: ProcessState,
    close_trace: close_observation::Trace,
    #[cfg(test)]
    cleanup_hooks: Option<CleanupHooks>,
}

// Per-owner OS refusal only; the real Child and transports remain unchanged.
#[cfg(test)]
#[derive(Debug, Default)]
struct CleanupHooks {
    observations: std::cell::Cell<usize>,
    kills: std::cell::Cell<usize>,
}

/// Admission is revoked before cleanup. Only observed exit establishes settlement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProcessState {
    Running,
    Retiring,
    Settled,
}
impl ProcessOwner {
    /// The existing sole Child observer has already confirmed native exit.
    /// Diagnostics borrow its retained handle and cannot change settlement.
    fn confirmed_exit(&mut self) {
        self.state = ProcessState::Settled;
        self.binary = None;
        self.instance_lease = None;
        self.render_lease = None;
        self.close_trace.record_process_exit(&self.child);
    }

    fn binary_matches(
        &mut self,
        reference: Option<&crate::openfx_adapter::BinaryReference>,
        mut checkpoint: impl FnMut(&mut Self) -> Result<(), OpenFxHostError>,
    ) -> Result<bool, OpenFxHostError> {
        // A verification checkpoint may observe child exit. Keep the proof
        // alive for the check, then return it only to an unsettled owner.
        let binary = self
            .binary
            .take()
            .ok_or_else(|| unavailable("native session has no active parent binary proof"))?;
        let result = binary.matches_parent(reference, &mut || checkpoint(self));
        if self.state != ProcessState::Settled {
            self.binary = Some(binary);
        }
        result
    }

    fn poll_instance(
        &mut self,
        claim: &mut InstanceClaim,
    ) -> Result<
        Option<(
            InstanceDecision,
            Option<mondrian_core::EffectProcessorOwnerId>,
        )>,
        OpenFxHostError,
    > {
        if self
            .described_instance_policy
            .is_some_and(|described| described != claim.policy)
        {
            return Ok(Some((InstanceDecision::InconsistentRenderSafety, None)));
        }
        if let Some(active) = &self.instance_lease {
            if active.policy != claim.policy {
                return Err(invalid("native worker changed its instance policy"));
            }
            return Ok(Some((InstanceDecision::Granted, None)));
        }
        match claim.poll() {
            InstanceAdmission::Granted(lease) => {
                self.instance_lease = Some(lease);
                Ok(Some((InstanceDecision::Granted, None)))
            }
            InstanceAdmission::Busy(origin) => {
                Ok(Some((InstanceDecision::SingleInstanceBusy, Some(origin))))
            }
            InstanceAdmission::InconsistentRenderSafety => {
                Ok(Some((InstanceDecision::InconsistentRenderSafety, None)))
            }
            InstanceAdmission::AwaitingRetirement => Ok(None),
        }
    }

    fn check(
        &mut self,
        owner_checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
        deadline: Instant,
    ) -> Result<(), OpenFxHostError> {
        check_owner(owner_checkpoint, deadline)?;
        self.check_liveness()
    }

    fn check_liveness(&mut self) -> Result<(), OpenFxHostError> {
        if self.state != ProcessState::Running {
            return Err(unavailable("native session has been retired"));
        }
        match self.child.try_wait() {
            Ok(None) => Ok(()),
            Ok(Some(status)) => {
                self.confirmed_exit();
                Err(OpenFxHostError::WorkerFailed(format!(
                    "native session exited ({status})"
                )))
            }
            Err(error) => {
                self.state = ProcessState::Retiring;
                Err(unavailable(format!(
                    "native session observation failed (pid={}, kind={:?}, raw_os={:?}): {error}",
                    self.child.id(),
                    error.kind(),
                    error.raw_os_error()
                )))
            }
        }
    }
    fn terminate(&mut self) -> Result<(), OpenFxHostError> {
        #[cfg(test)]
        if let Some(hooks) = self.cleanup_hooks.take() {
            let result = self.terminate_with(
                |_| {
                    hooks.observations.set(hooks.observations.get() + 1);
                    Err(io::Error::from_raw_os_error(87))
                },
                |_| {
                    hooks.kills.set(hooks.kills.get() + 1);
                    Err(io::Error::from_raw_os_error(5))
                },
                |_| panic!("a refused kill must not wait"),
            );
            self.cleanup_hooks = Some(hooks);
            return result;
        }
        self.terminate_with(Child::try_wait, Child::kill, Self::wait_after_kill)
    }

    fn wait_after_kill(child: &mut Child) -> io::Result<std::process::ExitStatus> {
        let deadline = Instant::now() + CHILD_EXIT_WAIT_BUDGET;
        // Match Child::wait's stdin release while retaining the original owner.
        drop(child.stdin.take());
        wait_for_termination_until(deadline, Instant::now, |remaining| {
            #[cfg(windows)]
            {
                // CleanupProbe already observes this operation. These queries
                // must not be published as graceful-exit query evidence.
                retirement_wait::wait_for_exit(child, remaining, None)
            }
            #[cfg(not(windows))]
            {
                let status = child.try_wait()?;
                if status.is_none() {
                    thread::sleep(remaining.min(Duration::from_millis(1)));
                }
                Ok(status)
            }
        })
    }

    // The original operation already failed. Cleanup remains mandatory, but
    // an OS refusal is secondary evidence, never a replacement primary error.
    fn terminate_reported(&mut self, operation: &'static str) {
        if let Err(error) = self.terminate() {
            tracing::warn!(process_id = self.child.id(), state = ?self.state, operation,
                error = %error, "OpenFX secondary cleanup failed");
        }
    }

    fn terminate_with(
        &mut self,
        observe: impl FnMut(&mut Child) -> io::Result<Option<std::process::ExitStatus>>,
        kill: impl FnMut(&mut Child) -> io::Result<()>,
        wait: impl FnMut(&mut Child) -> io::Result<std::process::ExitStatus>,
    ) -> Result<(), OpenFxHostError> {
        let mut probe = self.close_trace.cleanup_probe();
        let result = self.terminate_with_probe(observe, kill, wait, &mut probe);
        self.close_trace.publish_cleanup(probe);
        result
    }

    // Only captures the results of these original callbacks. The probe cannot
    // observe another Child, retry a callback, or replace the cleanup result.
    fn terminate_with_probe(
        &mut self,
        mut observe: impl FnMut(&mut Child) -> io::Result<Option<std::process::ExitStatus>>,
        mut kill: impl FnMut(&mut Child) -> io::Result<()>,
        mut wait: impl FnMut(&mut Child) -> io::Result<std::process::ExitStatus>,
        probe: &mut close_observation::CleanupProbe,
    ) -> Result<(), OpenFxHostError> {
        use close_observation::CleanupStep;
        if self.state == ProcessState::Settled {
            probe.already_settled();
            return Ok(());
        }
        self.state = ProcessState::Retiring;
        let observation_error =
            match probe.observe(CleanupStep::InitialObservation, || observe(&mut self.child)) {
                Ok(Some(_)) => {
                    self.confirmed_exit();
                    return Ok(());
                }
                Ok(None) => None,
                Err(error) => Some(format!(
                    "failed (kind={:?}, raw_os={:?}): {error}",
                    error.kind(),
                    error.raw_os_error()
                )),
            };
        if let Err(error) = probe.kill(|| kill(&mut self.child)) {
            let final_observation =
                match probe.observe(CleanupStep::FinalObservation, || observe(&mut self.child)) {
                    Ok(Some(_)) => {
                        self.confirmed_exit();
                        return Ok(());
                    }
                    Ok(None) => "post-kill try_wait: child still running".to_owned(),
                    Err(error) => format!(
                        "post-kill try_wait failed (kind={:?}, raw_os={:?}): {error}",
                        error.kind(),
                        error.raw_os_error()
                    ),
                };
            return Err(unavailable(format!(
                "native session termination unconfirmed (pid={}): kill failed (kind={:?}, raw_os={:?}): {error}; {final_observation}; initial try_wait={}",
                self.child.id(), error.kind(), error.raw_os_error(),
                observation_error.as_deref().unwrap_or("child still running")
            )));
        }
        match probe.wait(|| wait(&mut self.child)) {
            Ok(_) => {
                self.confirmed_exit();
                Ok(())
            }
            Err(error) => Err(unavailable(format!(
                "native session reap failed (pid={}, kind={:?}, raw_os={:?}): {error}; initial try_wait={}",
                self.child.id(), error.kind(), error.raw_os_error(),
                observation_error.as_deref().unwrap_or("child still running")
            ))),
        }
    }
}
impl Drop for ProcessOwner {
    fn drop(&mut self) {
        if let Err(error) = self.terminate() {
            tracing::warn!(process_id = self.child.id(), state = ?self.state, error = %error,
                "OpenFX native process cleanup failed");
            // Removal would authorize another instance while the child may
            // still own the class. Keep this claim for the host lifetime.
            std::mem::forget(self.instance_lease.take());
            std::mem::forget(self.render_lease.take());
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            if self
                .pending_output
                .as_ref()
                .is_some_and(|output| output.external_spec().is_some())
            {
                // No terminal return or observed exit. Retain this backing for
                // the lifetime of the host since foreign GPU access may persist.
                tracing::error!(
                    process_id = self.child.id(),
                    "retaining an unreturned OpenFX GPU output after unconfirmed exit"
                );
                std::mem::forget(self.pending_output.take());
            }
        }
    }
}

/// Supervised Product worker before the parent selects an effect or publishes pixels.
struct PendingResidentWorker {
    process: ProcessOwner,
    listener: ResidentConnectionListener,
    nonce: String,
    owner: mondrian_core::EffectProcessorOwnerId,
    response_reader: pump::PacketReader,
    request_writer: pump::PacketWriter,
}

impl PendingResidentWorker {
    fn spawn(
        helper: &Path,
        deadline: Instant,
        checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<Self, OpenFxHostError> {
        let listener = ResidentConnectionListener::bind_local()?;
        let nonce = uuid::Uuid::new_v4().to_string();
        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let mut command = crate::openfx_adapter::child_supervision::worker_command(helper);
        command
            .arg(OPENFX_RESIDENT_WORKER_ARGUMENT)
            .env(ENDPOINT_ENV, listener.local_addr()?.to_string())
            .env(NONCE_ENV, &nonce);
        // Acquire the retained packet cursors before launching the child.
        let response_reader = pump::PacketReader::acquire()?;
        let request_writer = pump::PacketWriter::acquire()?;
        #[cfg(target_os = "linux")]
        let descriptors = descriptor_channel::Sender::attach(&mut command)?;
        let close_trace = close_observation::Trace::parent(&mut command, owner, &nonce)?;
        check_owner(checkpoint, deadline)?;
        #[cfg(target_os = "linux")]
        StartupBinaryVerification::start_monitor();
        let process = ProcessOwner {
            child: mondrian_core::native_child_launch::ordinary(|| command.spawn())
                .map_err(control_error)?,
            binary: None,
            instance_lease: None,
            described_instance_policy: None,
            render_lease: None,
            pending_output: None,
            #[cfg(target_os = "linux")]
            descriptors,
            state: ProcessState::Running,
            close_trace,
            #[cfg(test)]
            cleanup_hooks: None,
        };
        process.close_trace.set_child(&process.child);
        Ok(Self {
            process,
            listener,
            nonce,
            owner,
            response_reader,
            request_writer,
        })
    }
}

/// Selected, supervised startup before the worker is ready for requests.
pub(crate) struct PendingOpenFxSession {
    // The process drops before any backing it may have received.
    endpoint: StartupEndpoint,
    viewport: Option<ViewportBacking>,
    prepare: Prepare,
    binary_verification: StartupBinaryVerification,
    input_format: mondrian_effects::EffectValueFormat,
    frame_bytes: usize,
    host_deadline: Instant,
}

enum StartupEndpoint {
    Listening(PendingResidentWorker),
    Connected(ConnectedResidentEndpoint),
}

struct ConnectedResidentEndpoint {
    process: ProcessOwner,
    control: TcpStream,
    #[cfg(target_os = "macos")]
    source_transfer: Option<source_transfer::Sender>,
    response_reader: pump::PacketReader,
    request_writer: pump::PacketWriter,
    stage: StartupStage,
}

enum StartupStage {
    Authenticate,
    #[cfg(target_os = "macos")]
    AwaitSourceChannel,
    #[cfg(target_os = "macos")]
    BeginSourceChannel,
    #[cfg(target_os = "macos")]
    AwaitSourceReply(source_transfer::PendingConnection),
    EncodePrepare,
    SendPrepare {
        offset: usize,
    },
    AwaitReady,
    Ready,
}

pub(crate) enum OpenFxStartup {
    Waiting(PendingOpenFxSession),
    Ready(OpenFxFilterSession),
}

impl std::fmt::Debug for OpenFxStartup {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Waiting(startup) => formatter
                .debug_struct("OpenFxStartup::Waiting")
                .field("owner", &startup.prepare.owner)
                .field("process", &startup.process().child.id())
                .finish(),
            Self::Ready(session) => std::fmt::Debug::fmt(session, formatter),
        }
    }
}

impl PendingOpenFxSession {
    /// Bind the declaration from the exact registered descriptor. The worker
    /// must confirm it at the existing claim before creating a native instance.
    pub(crate) fn with_described_instance_policy(mut self, policy: InstancePolicy) -> Self {
        let process = match &mut self.endpoint {
            StartupEndpoint::Listening(worker) => &mut worker.process,
            StartupEndpoint::Connected(worker) => &mut worker.process,
        };
        process.described_instance_policy = Some(policy);
        self
    }

    fn process(&self) -> &ProcessOwner {
        match &self.endpoint {
            StartupEndpoint::Listening(worker) => &worker.process,
            StartupEndpoint::Connected(worker) => &worker.process,
        }
    }

    pub(crate) fn can_resume(&self) -> bool {
        self.process().state == ProcessState::Running && Instant::now() < self.host_deadline
    }

    #[cfg(test)]
    pub(crate) fn expire_for_test(&mut self) {
        self.host_deadline = Instant::now();
    }

    fn deadline(&self, owner_deadline: Option<Instant>) -> Instant {
        owner_deadline.map_or(self.host_deadline, |owner| owner.min(self.host_deadline))
    }

    fn resumable_stop(&self, error: &OpenFxHostError, owner_deadline: Option<Instant>) -> bool {
        self.can_resume()
            && match error {
                OpenFxHostError::DeadlineExceeded => {
                    owner_deadline.is_some_and(|at| Instant::now() >= at)
                }
                OpenFxHostError::PreparationReplaced => true,
                _ => false,
            }
    }

    fn accept_connection(
        mut self,
        owner_deadline: Option<Instant>,
        owner_checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<Self, OpenFxHostError> {
        let deadline = self.deadline(owner_deadline);
        let StartupEndpoint::Listening(worker) = &mut self.endpoint else {
            return Ok(self);
        };
        let connection = worker.listener.accept_until(deadline, || {
            worker.process.check(owner_checkpoint, deadline)
        });
        let control = match connection {
            Ok(control) => control,
            Err(error) if self.resumable_stop(&error, owner_deadline) => return Ok(self),
            Err(error) => return Err(error),
        };
        let StartupEndpoint::Listening(worker) = self.endpoint else {
            unreachable!("connection acceptance requires the original listener");
        };
        self.endpoint =
            StartupEndpoint::Connected(ConnectedResidentEndpoint::new(worker, control)?);
        Ok(self)
    }

    fn prepare_connection(
        self,
        owner_deadline: Option<Instant>,
        owner_checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<Self, OpenFxHostError> {
        let mut startup = self.accept_connection(owner_deadline, owner_checkpoint)?;
        let deadline = startup.deadline(owner_deadline);
        if let StartupEndpoint::Connected(worker) = &mut startup.endpoint {
            let result = worker.send_prepare(
                startup.viewport.as_ref(),
                &mut startup.prepare,
                deadline,
                owner_checkpoint,
            );
            if let Err(error) = result
                && !startup.resumable_stop(&error, owner_deadline)
            {
                return Err(error);
            }
        }
        Ok(startup)
    }

    pub(crate) fn advance(
        self,
        owner_deadline: Option<Instant>,
        owner_checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<OpenFxStartup, OpenFxHostError> {
        let mut startup = self.prepare_connection(owner_deadline, owner_checkpoint)?;
        let deadline = startup.deadline(owner_deadline);
        let StartupEndpoint::Connected(worker) = &mut startup.endpoint else {
            return Ok(OpenFxStartup::Waiting(startup));
        };
        if !matches!(worker.stage, StartupStage::AwaitReady | StartupStage::Ready) {
            return Ok(OpenFxStartup::Waiting(startup));
        }
        let ready = (|| {
            // Prepare lets the authenticated child verify the discovery digest
            // concurrently. The parent must finish its own cancellable proof
            // before consuming Ready or publishing a session that can Render.
            startup.binary_verification.advance(
                &startup.prepare.binary_path,
                startup.prepare.binary_content,
                &mut || check_owner(owner_checkpoint, deadline),
            )?;
            worker.await_ready(&startup.prepare.nonce, deadline, owner_checkpoint)?;
            worker.control.set_nonblocking(false).map_err(control_error)?;
            configure(&worker.control, POLL)?;
            worker.process.check(owner_checkpoint, deadline)
        })();
        match ready {
            Ok(()) => {}
            Err(error) if startup.resumable_stop(&error, owner_deadline) => {
                return Ok(OpenFxStartup::Waiting(startup));
            }
            Err(error) => return Err(error),
        }
        let Self {
            viewport,
            endpoint,
            prepare,
            binary_verification,
            input_format,
            frame_bytes,
            ..
        } = startup;
        let StartupEndpoint::Connected(ConnectedResidentEndpoint {
            mut process,
            control,
            response_reader,
            request_writer,
            #[cfg(target_os = "macos")]
            source_transfer,
            ..
        }) = endpoint
        else {
            unreachable!("promotion requires the acknowledged Prepare");
        };
        let process_id = std::num::NonZeroU32::new(process.child.id())
            .ok_or_else(|| unavailable("native process identity is zero"))?;
        process.binary = Some(binary_verification.into_verified());
        Ok(OpenFxStartup::Ready(OpenFxFilterSession {
            process,
            pending_inputs: Vec::new(),
            #[cfg(target_os = "macos")]
            source_transfer: Some(
                source_transfer
                    .ok_or_else(|| unavailable("ready worker lost its Source channel"))?,
            ),
            control,
            viewport,
            plugin_identifier: prepare.plugin.identifier,
            width: prepare.width,
            height: prepare.height,
            frame_bytes,
            sequence: 0,
            input_format,
            context: prepare.context,
            input_layout: prepare.input_layout,
            render_mode: prepare.render_mode,
            backend: prepare.backend,
            viewer_overlay: prepare.viewer_overlay,
            callback_capacity: prepare.callback_workers,
            parameter_bytes_support: prepare.parameter_bytes_support,
            worker_residency: WorkerResidency::default(),
            confirmed_bytes: parameter_bytes::Confirmed::default(),
            interaction_frame: None,
            legacy_overlay_prepared: false,
            next_viewer_edit_sequence: None,
            owner: prepare.owner,
            process_id,
            native_owner: None,
            last_invocation: 0,
            settled_late_sequence: None,
            stopped_retirement: None,
            persistent_revision: 0,
            progress_generation: 0,
            feedback: None,
            response_reader,
            request_writer,
        }))
    }
}

impl ConnectedResidentEndpoint {
    fn new(worker: PendingResidentWorker, control: TcpStream) -> Result<Self, OpenFxHostError> {
        let PendingResidentWorker {
            process, listener, response_reader, request_writer, ..
        } = worker;
        drop(listener);
        configure(&control, POLL)?;
        control.set_nonblocking(true).map_err(control_error)?;
        Ok(Self {
            process,
            control,
            #[cfg(target_os = "macos")]
            source_transfer: None,
            response_reader,
            request_writer,
            stage: StartupStage::Authenticate,
        })
    }

    /// Each phase retains the resource or cursor needed to resume on the
    /// original connection. No phase replays a transferred descriptor.
    fn send_prepare(
        &mut self,
        viewport: Option<&ViewportBacking>,
        prepare: &mut Prepare,
        deadline: Instant,
        owner_checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<(), OpenFxHostError> {
        while !matches!(self.stage, StartupStage::AwaitReady | StartupStage::Ready) {
            self.process.check(owner_checkpoint, deadline)?;
            self.stage = match &mut self.stage {
                StartupStage::Authenticate => {
                    let message = self.receive_startup(deadline, owner_checkpoint)?;
                    if !matches!(message, Response::Connected { version: VERSION, nonce } if nonce == prepare.nonce)
                    {
                        return Err(unavailable("native session peer did not authenticate"));
                    }
                    #[cfg(target_os = "macos")]
                    {
                        StartupStage::AwaitSourceChannel
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        StartupStage::EncodePrepare
                    }
                }
                #[cfg(target_os = "macos")]
                StartupStage::AwaitSourceChannel => {
                    let message = self.receive_startup(deadline, owner_checkpoint)?;
                    if !matches!(message, Response::SourceChannelReady { nonce } if nonce == prepare.nonce)
                    {
                        return Err(unavailable(
                            "native Source channel handshake does not match",
                        ));
                    }
                    StartupStage::BeginSourceChannel
                }
                #[cfg(target_os = "macos")]
                StartupStage::BeginSourceChannel => {
                    StartupStage::AwaitSourceReply(source_transfer::PendingConnection::begin(
                        &prepare.nonce,
                        self.process.child.id(),
                    )?)
                }
                #[cfg(target_os = "macos")]
                StartupStage::AwaitSourceReply(pending) => {
                    let Some(sender) = pending.poll(deadline)? else {
                        continue;
                    };
                    self.source_transfer = Some(sender);
                    StartupStage::EncodePrepare
                }
                StartupStage::EncodePrepare => {
                    prepare.viewport = viewport
                        .map(|viewport| {
                            viewport.publish(
                                #[cfg(target_os = "macos")]
                                self.source_transfer
                                    .as_mut()
                                    .expect("authenticated Source channel"),
                            )
                        })
                        .transpose()?;
                    let encoded = self.request_writer.encode(prepare);
                    // The viewport allocation remains owned by the startup.
                    prepare.viewport = None;
                    encoded?;
                    StartupStage::SendPrepare { offset: 0 }
                }
                StartupStage::SendPrepare { offset } => {
                    self.request_writer.send_from(
                        &mut self.control,
                        offset,
                        deadline,
                        owner_checkpoint,
                    )?;
                    StartupStage::AwaitReady
                }
                StartupStage::AwaitReady | StartupStage::Ready => {
                    unreachable!("Prepare already sent")
                }
            };
        }
        Ok(())
    }

    fn receive_startup(
        &mut self,
        deadline: Instant,
        owner_checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<Response, OpenFxHostError> {
        self.response_reader.receive_parent(&mut self.control, deadline, &mut || {
            self.process.check(owner_checkpoint, deadline)
        })
    }

    fn await_ready(
        &mut self,
        nonce: &str,
        deadline: Instant,
        owner_checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<(), OpenFxHostError> {
        if !matches!(self.stage, StartupStage::Ready) {
            let message = self.receive_startup(deadline, owner_checkpoint)?;
            if !matches!(message, Response::Ready { version: VERSION, nonce: echo } if echo == nonce)
            {
                return Err(unavailable(
                    "native session readiness envelope does not match",
                ));
            }
            self.stage = StartupStage::Ready;
        }
        self.process.check(owner_checkpoint, deadline)
    }
}

/// A selected plugin and its immutable input contract, before any worker,
/// owner identity or shared transport exists.
pub(crate) struct OpenFxSessionRequest<'a> {
    pub(crate) helper: &'a Path,
    pub(crate) inspection: &'a OpenFxBinaryInspection,
    pub(crate) plugin: &'a OpenFxPluginDescriptor,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) input_format: mondrian_effects::EffectValueFormat,
    pub(crate) project_geometry: EffectProjectGeometry,
    pub(crate) context: OpenFxContext,
    pub(crate) input_layout: OpenFxInputLayout,
}

/// Execution policy stays separate from selection and from the serialized
/// Prepare packet. The latter needs an owner and nonce issued at spawn.
pub(crate) struct OpenFxExecutionProfile {
    pub(crate) render_mode: OpenFxRenderMode,
    pub(crate) transport: OpenFxFrameTransport,
    pub(crate) backend: OpenFxRenderBackend,
    pub(crate) viewer_overlay: OpenFxOverlayMode,
    pub(crate) callback_workers: u32,
    pub(crate) parameter_bytes_support: OpenFxBytesSupport,
    pub(crate) opencl_device: Option<OpenFxOpenClDevice>,
}

impl OpenFxExecutionProfile {
    pub(crate) fn standard(
        render_mode: OpenFxRenderMode,
        transport: OpenFxFrameTransport,
        backend: OpenFxRenderBackend,
        viewer_overlay: OpenFxOverlayMode,
    ) -> Self {
        Self {
            render_mode,
            transport,
            backend,
            viewer_overlay,
            callback_workers: 1,
            parameter_bytes_support: OpenFxBytesSupport::Disabled,
            opencl_device: None,
        }
    }
}

struct SessionAdmission {
    bundle: PathBuf,
    frame_bytes: usize,
}

impl OpenFxSessionRequest<'_> {
    fn admit(&self, profile: &OpenFxExecutionProfile) -> Result<SessionAdmission, OpenFxHostError> {
        let Self {
            helper,
            inspection,
            plugin,
            width,
            height,
            input_format,
            context,
            ref input_layout,
            ..
        } = *self;
        let OpenFxExecutionProfile {
            render_mode,
            viewer_overlay,
            backend,
            opencl_device,
            callback_workers,
            ..
        } = *profile;
        native_thread_resident_bytes(callback_workers)?;
        input_layout.validate(context)?;
        validate_session_mode(render_mode, viewer_overlay)?;
        validate_backend(backend, context, render_mode)?;
        validate_opencl_device(backend, opencl_device)?;
        if input_format.precision() != mondrian_effects::EffectWorkingPrecision::Float32 {
            return Err(invalid("native input format is not Float32"));
        }
        if !helper.is_absolute() || !helper.is_file() {
            return Err(invalid("helper must be an absolute regular file"));
        }
        let count = (width as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| invalid("frame dimensions overflow"))?;
        let frame_bytes = validate_frame(width, height, count)?;
        let bundle = selected_plugin_bundle(inspection, plugin)?;
        if context == OpenFxContext::Generator
            && (input_format.domain() != mondrian_effects::EffectColorDomain::SceneLinearRgb
                || !mondrian_effects::EffectAlphaContract::SOURCE_FLOAT
                    .admits_source_output(input_format.alpha()))
        {
            return Err(invalid(
                "Generator output-staging association is not admitted",
            ));
        }
        if matches!(context, OpenFxContext::Transition | OpenFxContext::General)
            && (input_format.domain() != mondrian_effects::EffectColorDomain::SceneLinearRgb
                || !mondrian_effects::EffectAlphaContract::NATIVE_FLOAT
                    .admits_named_output(input_format.alpha()))
        {
            return Err(invalid(
                "named output staging is outside the native scene-linear Float contract",
            ));
        }
        Ok(SessionAdmission { bundle, frame_bytes })
    }
}

/// One exclusive child and immutable pair of shared Float32 frame ranges.
///
/// Calls are serialized through mutable ownership. Only this owner writes input
/// before a request or reads output after its matching response. Drop attempts
/// cleanup before releasing storage; an unconfirmed OS refusal is diagnosed,
/// never reported as settlement. Native code never runs in the application process.
#[derive(Debug)]
pub struct OpenFxFilterSession {
    process: ProcessOwner,
    // Keep backing on incomplete submission/retirement until child settlement.
    pending_inputs: Vec<source_frames::DeliveryBacking>,
    #[cfg(target_os = "macos")]
    source_transfer: Option<source_transfer::Sender>,
    control: TcpStream,
    viewport: Option<ViewportBacking>,
    plugin_identifier: String,
    width: u32,
    height: u32,
    frame_bytes: usize,
    sequence: u64,
    input_format: mondrian_effects::EffectValueFormat,
    render_mode: OpenFxRenderMode,
    backend: OpenFxRenderBackend,
    viewer_overlay: OpenFxOverlayMode,
    callback_capacity: u32,
    parameter_bytes_support: OpenFxBytesSupport,
    worker_residency: WorkerResidency,
    confirmed_bytes: parameter_bytes::Confirmed,
    interaction_frame: Option<RenderedInteractionFrame>,
    legacy_overlay_prepared: bool,
    next_viewer_edit_sequence: Option<u64>,
    context: OpenFxContext,
    input_layout: OpenFxInputLayout,
    owner: mondrian_core::EffectProcessorOwnerId,
    process_id: std::num::NonZeroU32,
    native_owner: Option<u64>,
    last_invocation: u64,
    settled_late_sequence: Option<u64>,
    stopped_retirement: Option<StoppedRenderRetirement>,
    persistent_revision: u64,
    progress_generation: u64,
    feedback: Option<mondrian_effects::EffectProcessorFeedback>,
    response_reader: pump::PacketReader,
    request_writer: pump::PacketWriter,
}

/// Provenance from the supervisor's actual terminal pixel feedback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenFxNativeFrameIdentity {
    owner: mondrian_core::EffectProcessorOwnerId,
    process_id: std::num::NonZeroU32,
    native_owner: u64,
    invocation: u64,
}

impl OpenFxNativeFrameIdentity {
    pub(crate) fn same_instance(self, other: Self) -> bool {
        self.owner == other.owner
            && self.process_id == other.process_id
            && self.native_owner == other.native_owner
    }

    pub(crate) const fn processor_owner(self) -> mondrian_core::EffectProcessorOwnerId {
        self.owner
    }

    pub(crate) fn from_feedback(
        feedback: &mondrian_effects::EffectProcessorFeedback,
    ) -> Option<Self> {
        let mondrian_effects::EffectProcessorExecutionOrigin::SupervisedChild { process_id } =
            feedback.origin
        else {
            return None;
        };
        Some(Self {
            owner: feedback.owner,
            process_id,
            native_owner: feedback.snapshot.native_owner(),
            invocation: feedback.snapshot.invocation(),
        })
    }
}

/// The latest native frame and the authority for actions on its retained instance.
#[derive(Debug)]
struct RenderedInteractionFrame {
    invocation: u64,
    overlay: Option<OpenFxOverlayFrame>,
    awaiting_presentation: bool,
    private_state_allowed: bool,
}

/// Identity of the published pixels used by an OFX overlay action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenFxOverlayFrame {
    owner: mondrian_core::EffectProcessorOwnerId,
    sequence: u64,
    sampled_extent: [u32; 2],
    sampling: mondrian_core::ImageSampling,
    content: super::overlay::OverlayContent,
}

impl OpenFxOverlayFrame {
    pub(crate) fn uses_legacy_raster(self) -> bool {
        self.content == super::overlay::OverlayContent::LegacyRaster
    }

    /// Dimensions of the original native pixel plane, before clipping to RoD
    /// or cropping a returned raster.
    pub const fn sampled_extent(self) -> [u32; 2] {
        self.sampled_extent
    }

    /// Horizontal and vertical sampling from this exact published invocation.
    pub const fn sampling(self) -> mondrian_core::ImageSampling {
        self.sampling
    }
}

/// Candidate values from a specific owner and native action. The caller
/// installs them through authoring before confirming the proposal.
#[derive(Debug)]
pub struct OpenFxPrivateStateProposal {
    origin: OpenFxNativeFrameIdentity,
    action_sequence: u64,
    pub edits: Vec<super::OverlayParameterEdit>,
    pub(crate) keys: Vec<OpenFxKeyEdit>,
}

#[derive(Debug, Clone)]
pub(crate) enum OpenFxKeyEdit {
    BytesKey {
        name: String,
        frame: f64,
        /// A missing value removes the key. An empty Bytes value is still a key.
        value: Option<mondrian_core::ParameterBytes>,
    },
    BytesReplace {
        name: String,
        base: mondrian_core::ParameterBytes,
        keys: Vec<(f64, mondrian_core::ParameterBytes)>,
    },
    Parametric {
        name: String,
        frame: f64,
        value: Option<mondrian_core::ParametricCurves>,
    },
    ParametricReplace {
        name: String,
        base: mondrian_core::ParametricCurves,
        keys: Vec<(f64, mondrian_core::ParametricCurves)>,
    },
}

// Payloads have a separate attachment grant. Charge both decoded key
// lists and the native staging descriptors during authoring.
const BYTES_REPLACEMENT_METADATA: usize = MAX_OPENFX_BYTES_KEYS
    * (2 * size_of::<private_state_bytes::ReplacementKey>()
        + size_of::<(f64, mondrian_core::ParameterBytes)>()
        + size_of::<NativeParameter>());
// Native draft and replacement, plus the parent decoder's geometric capacity.
const PARAMETRIC_EDIT_WORKING_BYTES: usize = 4 * super::parametric::MAX_PROPOSAL_BYTES;

impl OpenFxPrivateStateProposal {
    pub(crate) const fn action_sequence(&self) -> u64 {
        self.action_sequence
    }

    pub(crate) const fn temporary_bytes() -> usize {
        // Both sides retain bounded edit metadata. Actual shared Bytes and
        // assembled author data consume the working grant beyond this cost.
        2 * (super::overlay::RETAINED_EDIT_PROPOSAL_BYTES
            + super::overlay::MAX_OVERLAY_EDITS
                * (MAX_PARAMETER_NAME_BYTES + size_of::<private_state_bytes::WriteReceipt>()))
            + BYTES_REPLACEMENT_METADATA
            + PARAMETRIC_EDIT_WORKING_BYTES
    }
}

/// A raster completed by the exact legacy Overlay Draw request.
#[derive(Debug)]
pub(crate) struct OpenFxOverlayRaster {
    pub(crate) extent: [u32; 2],
    pub(crate) rgba: Vec<u8>,
}

/// A completed Overlay action and any auxiliary snapshot from that action.
#[derive(Debug)]
pub struct OpenFxOverlayCompletion {
    pub result: super::OverlayResult,
    pub(crate) raster: Option<OpenFxOverlayRaster>,
    pub(crate) keys: Vec<OpenFxKeyEdit>,
    pub feedback: Option<OpenFxOverlayFeedback>,
}

impl OpenFxOverlayCompletion {
    pub(crate) fn without_payload(result: super::OverlayResult) -> Self {
        Self {
            result,
            raster: None,
            keys: Vec::new(),
            feedback: None,
        }
    }

    /// Temporary command capture and decode buffers on opposite sides of
    /// the resident boundary. Auxiliary report and packet buffers are already
    /// charged by the OpenFX session.
    pub(crate) const fn temporary_command_bytes() -> usize {
        super::overlay::TEMPORARY_COMMAND_BYTES
    }

    pub(crate) const fn temporary_input_bytes() -> usize {
        Self::temporary_command_bytes() + BYTES_REPLACEMENT_METADATA + PARAMETRIC_EDIT_WORKING_BYTES
    }
}

/// Native messages have the idle action's serial and the last render's
/// invocation. They never occupy the completed-render feedback slot.
#[derive(Debug)]
pub struct OpenFxOverlayFeedback {
    pub action_sequence: u64,
    pub feedback: mondrian_effects::EffectProcessorFeedback,
}

#[derive(Debug)]
struct ViewportBacking {
    mapping: memmap2::MmapMut,
    #[cfg(not(target_os = "macos"))]
    file: tempfile::NamedTempFile,
    #[cfg(target_os = "macos")]
    file: fs::File,
}

impl ViewportBacking {
    fn create(bytes: usize) -> Result<Self, OpenFxHostError> {
        #[cfg(target_os = "macos")]
        let file = anonymous_frame::create(bytes).map_err(control_error)?;
        #[cfg(not(target_os = "macos"))]
        let file = {
            let backing = tempfile::NamedTempFile::new()
                .map_err(|error| unavailable(format!("shared frame creation failed: {error}")))?;
            backing
                .as_file()
                .set_len(bytes as u64)
                .map_err(|error| unavailable(format!("shared frame allocation failed: {error}")))?;
            backing
        };
        #[cfg(target_os = "macos")]
        let handle = &file;
        #[cfg(not(target_os = "macos"))]
        let handle = file.as_file();
        // SAFETY: the backing has fixed length and stays alive until child reap.
        // The two processes use disjoint ranges under sequenced frame ownership.
        let mapping = unsafe { MmapOptions::new().len(bytes).map_mut(handle) }
            .map_err(|error| unavailable(format!("shared frame mapping failed: {error}")))?;
        Ok(Self { mapping, file })
    }

    fn publish(
        &self,
        #[cfg(target_os = "macos")] transfer: &mut source_transfer::Sender,
    ) -> Result<ViewportStorage, OpenFxHostError> {
        #[cfg(not(target_os = "macos"))]
        {
            Ok(ViewportStorage::File { path: self.file.path().to_owned() })
        }
        #[cfg(target_os = "macos")]
        {
            let ticket = transfer.reserve()?;
            transfer.send(&self.file, ticket)?;
            Ok(ViewportStorage::FilePort { ticket })
        }
    }
}

/// Owner-thread observations from the sole native request transport.
/// Borrowed questions are never moved to a foreign native callback thread.
#[derive(Debug)]
pub enum OpenFxRenderObservation<'a> {
    /// Poll the canonical owner cancellation/deadline before further work.
    Checkpoint,
    /// Actual coalesced native progress, bound to the current request.
    Progress(mondrian_effects::EffectProcessorLiveProgress),
    /// Publish/sample the same exact currently waiting user service.
    Question(&'a mondrian_effects::EffectProcessorLiveQuestion),
    /// Release only this original service after reply, stop, fault or teardown.
    QuestionEnded(&'a mondrian_effects::EffectProcessorLiveQuestion),
}

struct ActiveQuestion {
    identity: question::QuestionIdentity,
    presented: bool,
    question: mondrian_effects::EffectProcessorLiveQuestion,
}

/// Current-source staging is admitted before advancing the session serial.
/// A deferred frame always has a reserved packet and its associated ports.
struct StagedCurrentInputs<'a> {
    inputs: Vec<named_inputs::InitialDelivery>,
    packet: Vec<named_inputs::DeliveredInput>,
    deferred: Option<source_frames::SourceFrame<'a>>,
}

#[derive(Clone, Copy)]
struct FrameRequest<'a> {
    extent: mondrian_effects::EffectFrameExtent,
    format: mondrian_effects::EffectValueFormat,
    sampling: mondrian_core::ImageSampling,
    input: Option<EffectFloatImageInput<'a>>,
    sources: &'a [source_frames::SourceFrame<'a>],
    named_ranges: Option<&'a [named_inputs::InputRange]>,
}
impl<'a> FrameRequest<'a> {
    fn image(frame: &'a EffectFloatFrame) -> Self {
        Self {
            extent: frame.extent(),
            format: frame.format(),
            sampling: frame.sampling(),
            input: Some(EffectFloatImageInput::Viewport(frame)),
            sources: &[],
            named_ranges: None,
        }
    }

    fn processor_image(
        input: Option<EffectFloatImageInput<'a>>,
        extent: mondrian_effects::EffectFrameExtent,
        format: mondrian_effects::EffectValueFormat,
        sampling: mondrian_core::ImageSampling,
        ranges: Option<&'a [named_inputs::InputRange]>,
    ) -> Self {
        Self {
            extent: match input {
                Some(EffectFloatImageInput::Viewport(frame)) => frame.extent(),
                _ => extent,
            },
            format: input.map_or(format, |v| v.layout().format()),
            sampling,
            input,
            sources: &[],
            named_ranges: ranges,
        }
    }
}

struct RenderObservation<'a, P> {
    owner: &'a mut dyn source_input::RenderOwner,
    gui: mondrian_effects::EffectProcessorGuiAdmission,
    probe: &'a mut P,
}

#[derive(Clone, Copy, Default)]
struct MemoryAdmission {
    working_bytes: usize,
    // The current live charge survives a denied growth until the worker exits.
    transient_bytes: usize,
    staging_bytes: usize,
    native_required_bytes: usize,
    retained_device_bytes: usize,
    granted: bool,
}

impl MemoryAdmission {
    fn price(
        native_required_bytes: usize,
        uncharged_backing_bytes: usize,
        copy_scratch_bytes: usize,
        held_input_bytes: usize,
        input_metadata_bytes: usize,
        transferred_bytes: usize,
    ) -> Result<Self, OpenFxHostError> {
        // Later Source and suite allocations can overlap the copy's backing.
        let transient_bytes = uncharged_backing_bytes
            .checked_add(copy_scratch_bytes)
            .ok_or_else(|| invalid("native output working storage overflows"))?;
        let working_bytes = transient_bytes
            .checked_add(held_input_bytes)
            .and_then(|bytes| bytes.checked_add(input_metadata_bytes))
            .ok_or_else(|| invalid("simultaneous input and output storage overflows"))?
            .max(transferred_bytes);
        Ok(Self {
            working_bytes,
            transient_bytes,
            staging_bytes: 0,
            native_required_bytes,
            retained_device_bytes: 0,
            granted: false,
        })
    }
}

#[derive(Debug)]
struct StoppedRenderRetirement {
    deadline: Instant,
    transient_bytes: usize,
    phase: StoppedRenderPhase,
}

#[derive(Debug, Clone, Copy)]
enum StoppedRenderPhase {
    AwaitingCompletion,
    ActionsClosed { allow_deferral: bool },
}

impl OpenFxFilterSession {
    /// Reconcile disappearance of an actually opened GUI on this same owner.
    /// No image/DSP/stateful render is run, and no replacement instance is made.
    pub(crate) fn close_gui(
        &mut self,
        remaining_working_bytes: Option<usize>,
    ) -> Result<Option<(u64, mondrian_effects::EffectProcessorFeedback)>, OpenFxHostError> {
        let deadline = Instant::now()
            .checked_add(DEADLINE)
            .ok_or_else(|| unavailable("native GUI action deadline overflow"))?;
        let suite_limit = self.idle_suite_limit(remaining_working_bytes, 0)?;
        let result = self.close_gui_inner(deadline, suite_limit);
        if result.is_err() {
            self.process.terminate_reported("close GUI");
        }
        result
    }

    fn close_gui_inner(
        &mut self,
        deadline: Instant,
        suite_limit: Option<usize>,
    ) -> Result<Option<(u64, mondrian_effects::EffectProcessorFeedback)>, OpenFxHostError> {
        self.process.check(&mut || Ok(()), deadline)?;
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or_else(|| unavailable("native GUI action sequence exhausted"))?;
        self.retire_private_state_action();
        let request = Request::CloseGui {
            owner: self.owner,
            sequence: self.sequence,
            suite_limit,
        };
        let Response::GuiClosed { owner, sequence, feedback, suite_memory_bytes } =
            self.exchange_idle(&request, deadline)?
        else {
            return Err(invalid("GUI teardown lost its exact owner/action"));
        };
        if owner != self.owner || sequence != self.sequence {
            return Err(invalid("GUI teardown lost its exact owner/action"));
        }
        self.settle_idle_suite_memory(suite_limit, suite_memory_bytes)?;
        self.accept_idle_feedback(feedback)
            .map(|feedback| feedback.map(|feedback| (sequence, feedback)))
    }

    fn accept_idle_feedback(
        &mut self,
        snapshot: Option<mondrian_effects::EffectProcessorFeedbackSnapshot>,
    ) -> Result<Option<mondrian_effects::EffectProcessorFeedback>, OpenFxHostError> {
        let Some(snapshot) = snapshot else {
            return Ok(None);
        };
        if self.native_owner != Some(snapshot.native_owner())
            || self.last_invocation == 0
            || snapshot.invocation() != self.last_invocation
            || snapshot.persistent_revision() < self.persistent_revision
            || snapshot
                .progress()
                .is_some_and(|progress| progress.generation() < self.progress_generation)
        {
            return Err(unavailable(
                "idle feedback lost its actual native owner/action",
            ));
        }
        self.persistent_revision = snapshot.persistent_revision();
        if let Some(progress) = snapshot.progress() {
            self.progress_generation = progress.generation();
        }
        publish_native_log_notices(self.owner, self.process_id, &snapshot);
        // Idle actions preserve the render invocation and the take_feedback slot.
        Ok(Some(mondrian_effects::EffectProcessorFeedback {
            owner: self.owner,
            origin: mondrian_effects::EffectProcessorExecutionOrigin::SupervisedChild {
                process_id: self.process_id,
            },
            snapshot,
        }))
    }

    /// Ticket for the most recent published pixel frame of this viewer session.
    pub fn overlay_frame(&self) -> Option<OpenFxOverlayFrame> {
        if self.process.state != ProcessState::Running {
            return None;
        }
        let frame = self.interaction_frame.as_ref()?;
        if frame.awaiting_presentation {
            return None;
        }
        frame.overlay
    }

    fn retain_interaction_frame(
        &mut self,
        sampling: mondrian_core::ImageSampling,
        awaiting_presentation: bool,
        content: super::overlay::OverlayContent,
    ) {
        self.interaction_frame = Some(RenderedInteractionFrame {
            invocation: self.last_invocation,
            overlay: self.viewer_overlay.allows_draw().then_some(OpenFxOverlayFrame {
                owner: self.owner,
                sequence: self.sequence,
                sampled_extent: [self.width, self.height],
                sampling,
                content,
            }),
            awaiting_presentation,
            private_state_allowed: true,
        });
    }

    /// Called by the original Preview worker with provenance from its
    /// presented-output slot after the renderer admits the exact pixels.
    pub(crate) fn admit_presented_frame(&mut self, origin: OpenFxNativeFrameIdentity) -> bool {
        if self.process.state != ProcessState::Running || !self.owns_native_origin(origin) {
            return false;
        }
        let Some(frame) = self.interaction_frame.as_mut() else {
            return false;
        };
        if frame.invocation != origin.invocation {
            return false;
        }
        frame.awaiting_presentation = false;
        true
    }

    pub(crate) fn overlay_for_presentation(
        &mut self,
        origin: OpenFxNativeFrameIdentity,
    ) -> Option<OpenFxOverlayFrame> {
        if !self.admit_presented_frame(origin) {
            return None;
        }
        self.overlay_frame_for(origin)
    }

    fn retire_private_state_action(&mut self) {
        if let Some(frame) = self.interaction_frame.as_mut() {
            frame.private_state_allowed = false;
        }
    }

    /// Resolve a displayed frame's provenance back to this exclusive resident
    /// session. A later render, metadata call, worker restart, or retirement
    /// invalidates the action even when the displayed result is still cached.
    pub fn overlay_frame_for(
        &self,
        origin: OpenFxNativeFrameIdentity,
    ) -> Option<OpenFxOverlayFrame> {
        if !self.owns_overlay_origin(origin) || origin.invocation != self.last_invocation {
            return None;
        }
        self.overlay_frame()
    }

    pub(crate) fn owns_overlay_origin(&self, origin: OpenFxNativeFrameIdentity) -> bool {
        self.viewer_overlay.allows_draw() && self.owns_native_origin(origin)
    }

    pub(crate) fn owns_native_origin(&self, origin: OpenFxNativeFrameIdentity) -> bool {
        origin.owner == self.owner
            && origin.process_id == self.process_id
            && Some(origin.native_owner) == self.native_owner
    }

    fn has_published_invocation(&self, origin: OpenFxNativeFrameIdentity) -> bool {
        self.process.state == ProcessState::Running
            && self.owns_native_origin(origin)
            && self.interaction_frame.as_ref().is_some_and(|frame| {
                frame.invocation == origin.invocation
                    && !frame.awaiting_presentation
                    && frame.private_state_allowed
            })
    }

    /// Stage persistent edits on the exclusive instance that published
    /// these pixels. The authoring caller must independently validate its
    /// project and occurrence before admitting the returned proposal.
    pub fn capture_private_state(
        &mut self,
        origin: OpenFxNativeFrameIdentity,
        deadline: Instant,
        remaining_working_bytes: usize,
    ) -> Result<Option<OpenFxPrivateStateProposal>, OpenFxHostError> {
        self.run_private_parameter_action(
            origin,
            deadline,
            remaining_working_bytes,
            PrivateParameterAction::Synchronize,
        )
    }

    /// Run a declared button on the instance that published this frame. The
    /// resulting edits require the same project confirmation as private sync.
    pub(crate) fn press_button(
        &mut self,
        origin: OpenFxNativeFrameIdentity,
        deadline: Instant,
        remaining_working_bytes: usize,
        name: String,
    ) -> Result<Option<OpenFxPrivateStateProposal>, OpenFxHostError> {
        if !valid_parameter_name(&name) {
            return Err(invalid("invalid OpenFX button name"));
        }
        self.run_private_parameter_action(
            origin,
            deadline,
            remaining_working_bytes,
            PrivateParameterAction::PressButton { name },
        )
    }

    fn parameter_bytes_readback(
        &self,
        remaining_working_bytes: usize,
    ) -> Result<Option<private_state_bytes::Readback>, OpenFxHostError> {
        if self.parameter_bytes_support == OpenFxBytesSupport::Disabled {
            return Ok(None);
        }
        // Settled native payloads are already charged to the owner. Reserve
        // the rest of the native grant before sizing the return attachment.
        let budget = remaining_working_bytes
            .checked_sub(self.parameter_bytes_headroom())
            .ok_or_else(|| unavailable("OpenFX Bytes staging exceeds the working grant"))?;
        private_state_bytes::Readback::acquire(budget).map(Some)
    }

    fn parameter_bytes_headroom(&self) -> usize {
        Self::parameter_bytes_peak(self.parameter_bytes_support)
            - self.worker_residency.native_bytes
    }

    fn idle_suite_limit(
        &self,
        remaining: Option<usize>,
        reserved_bytes: usize,
    ) -> Result<Option<usize>, OpenFxHostError> {
        let Some((remaining, retained)) = remaining.zip(self.worker_residency.suite_memory_bytes)
        else {
            return Ok(None);
        };
        let growth = remaining
            .checked_sub(reserved_bytes)
            .ok_or_else(|| unavailable("OpenFX idle storage exceeds its working grant"))?;
        retained
            .checked_add(growth)
            .map(Some)
            .ok_or_else(|| invalid("OpenFX idle suite memory limit overflows"))
    }

    fn idle_suite_limit_with_readback(
        &self,
        remaining: Option<usize>,
        readback: Option<&private_state_bytes::Readback>,
    ) -> Result<Option<usize>, OpenFxHostError> {
        let reserved = if let Some(buffer) = readback {
            buffer
                .mapped_and_copy_bytes()?
                .checked_add(self.parameter_bytes_headroom())
                .ok_or_else(|| invalid("OpenFX idle readback storage overflows"))?
        } else {
            0
        };
        self.idle_suite_limit(remaining, reserved)
    }

    fn settle_idle_suite_memory(
        &mut self,
        limit: Option<usize>,
        reported: Option<usize>,
    ) -> Result<(), OpenFxHostError> {
        match (limit, reported) {
            (None, None) => Ok(()),
            (Some(limit), Some(retained)) if retained <= limit => {
                self.worker_residency.suite_memory_bytes = Some(retained);
                Ok(())
            }
            _ => Err(invalid(
                "OpenFX idle action exceeded its suite memory grant",
            )),
        }
    }

    fn accept_parameter_bytes(
        &mut self,
        readback: Option<&private_state_bytes::Readback>,
        binary: &[private_state_bytes::WriteReceipt],
        edits: &mut Vec<super::OverlayParameterEdit>,
        deadline: Instant,
    ) -> Result<Vec<OpenFxKeyEdit>, OpenFxHostError> {
        if binary.is_empty() {
            return Ok(Vec::new());
        }
        let buffer = readback.ok_or_else(|| invalid("OpenFX Bytes edits were not admitted"))?;
        if self.parameter_bytes_support != OpenFxBytesSupport::Animated
            && binary.iter().any(|write| write.edits_curve())
        {
            return Err(invalid("OpenFX Bytes key edits were not admitted"));
        }
        let keys = buffer.append_edits(binary, edits, || {
            self.process.check(&mut || Ok(()), deadline)
        })?;
        // Exact replay needs these entries even when the arrival digest
        // matches the last successful Render.
        for write in binary {
            if write.edits_curve() {
                self.confirmed_bytes.forget_curve(write.name());
            }
            if write.may_install_static() {
                self.confirmed_bytes.forget_value(write.name());
            }
        }
        Ok(keys)
    }

    fn run_private_parameter_action(
        &mut self,
        origin: OpenFxNativeFrameIdentity,
        deadline: Instant,
        remaining_working_bytes: usize,
        action: PrivateParameterAction,
    ) -> Result<Option<OpenFxPrivateStateProposal>, OpenFxHostError> {
        if !self.has_published_invocation(origin) || Instant::now() >= deadline {
            return Err(invalid(
                "private synchronization lost its published native invocation",
            ));
        }
        let sequence = self
            .sequence
            .checked_add(1)
            .ok_or_else(|| unavailable("private synchronization action sequence exhausted"))?;
        let pressing_button = matches!(&action, PrivateParameterAction::PressButton { .. });
        let readback = self.parameter_bytes_readback(remaining_working_bytes)?;
        let suite_limit =
            self.idle_suite_limit_with_readback(Some(remaining_working_bytes), readback.as_ref())?;
        let deadline = deadline.min(Instant::now() + DEADLINE);
        self.sequence = sequence;
        let completion = (|| {
            let bytes_target = readback
                .as_ref()
                .map(|buffer| {
                    buffer.target(
                        #[cfg(target_os = "macos")]
                        self.source_transfer.as_mut(),
                    )
                })
                .transpose()?;
            let request = Request::CapturePrivateState {
                owner: self.owner,
                sequence,
                invocation: origin.invocation,
                action,
                bytes_target,
                suite_limit,
            };
            match self.exchange_idle(&request, deadline)? {
                Response::PrivateStateCaptured {
                    owner,
                    sequence: received,
                    invocation,
                    status,
                    mut edits,
                    binary,
                    feedback,
                    suite_memory_bytes,
                } if owner == self.owner
                    && received == sequence
                    && invocation == origin.invocation
                    && (status == 0 || (edits.is_empty() && binary.is_empty()))
                    && super::overlay::valid_parameter_edits(&edits)
                    && (status == 5 || feedback.is_some()) =>
                {
                    self.settle_idle_suite_memory(suite_limit, suite_memory_bytes)?;
                    self.accept_idle_feedback(feedback)?;
                    let keys = self.accept_parameter_bytes(
                        readback.as_ref(),
                        &binary,
                        &mut edits,
                        deadline,
                    )?;
                    Ok((status, edits, keys))
                }
                _ => Err(invalid(
                    "private synchronization completion lost its owner/action",
                )),
            }
        })();
        match completion {
            Ok((status @ (0 | 14), edits, keys)) => Ok((!edits.is_empty()
                || !keys.is_empty()
                || (pressing_button && status == 0))
                .then_some(OpenFxPrivateStateProposal {
                    origin,
                    action_sequence: sequence,
                    edits,
                    keys,
                })),
            Ok((5, _, _)) => Err(invalid(if pressing_button {
                "the native button is disabled or its owner is busy"
            } else {
                "private synchronization owner is busy"
            })),
            result => {
                self.interaction_frame = None;
                self.process.terminate_reported("rejected explicit private state");
                Err(result
                    .err()
                    .unwrap_or_else(|| unavailable("native private synchronization failed")))
            }
        }
    }

    /// Confirm only after the canonical project accepted this exact proposal.
    pub fn confirm_private_state(&mut self, proposal: &OpenFxPrivateStateProposal) -> bool {
        self.confirm_private_state_action(proposal.origin, proposal.action_sequence)
    }

    pub(crate) fn confirm_private_state_action(
        &mut self,
        origin: OpenFxNativeFrameIdentity,
        action_sequence: u64,
    ) -> bool {
        if !self.has_published_invocation(origin)
            || action_sequence == 0
            || action_sequence > self.sequence
        {
            return false;
        }
        self.next_viewer_edit_sequence = Some(action_sequence);
        true
    }

    pub fn draw_overlay(
        &mut self,
        frame: OpenFxOverlayFrame,
        geometry: super::OverlayGeometry,
    ) -> Result<OpenFxOverlayCompletion, OpenFxHostError> {
        self.draw_overlay_before(frame, geometry, None, Instant::now() + DEADLINE, None)
    }

    /// Check readiness before loaning a raster. A ready receipt stays valid
    /// on this native session until it closes its overlay.
    pub(crate) fn prepare_legacy_overlay_before(
        &mut self,
        frame: OpenFxOverlayFrame,
        deadline: Instant,
        remaining_working_bytes: usize,
    ) -> Result<Option<OpenFxOverlayCompletion>, OpenFxHostError> {
        if !cfg!(windows) || !frame.uses_legacy_raster() || self.legacy_overlay_prepared {
            return Ok(None);
        }
        if self.overlay_frame() != Some(frame) || Instant::now() >= deadline {
            return Ok(Some(OpenFxOverlayCompletion::without_payload(
                super::OverlayResult::Stale,
            )));
        }
        let completion = self.overlay_action_before(
            super::overlay::OverlayAction::PrepareLegacy { frame_sequence: frame.sequence },
            deadline,
            Some(remaining_working_bytes),
        )?;
        if matches!(
            completion.result,
            super::OverlayResult::LegacyPreparation { ready: true }
        ) {
            self.legacy_overlay_prepared = true;
            Ok(None)
        } else {
            Ok(Some(completion))
        }
    }

    pub(crate) fn draw_overlay_before(
        &mut self,
        frame: OpenFxOverlayFrame,
        geometry: super::OverlayGeometry,
        clip_projection: Option<[f64; 6]>,
        deadline: Instant,
        remaining_working_bytes: Option<usize>,
    ) -> Result<OpenFxOverlayCompletion, OpenFxHostError> {
        if !geometry.valid() {
            return Err(invalid("overlay viewer geometry is invalid"));
        }
        if self.overlay_frame() != Some(frame) || Instant::now() >= deadline {
            return Ok(OpenFxOverlayCompletion::without_payload(
                super::OverlayResult::Stale,
            ));
        }
        let action = if frame.uses_legacy_raster() {
            let Some(clip_projection) = clip_projection else {
                return Ok(OpenFxOverlayCompletion::without_payload(
                    super::OverlayResult::Refused { status: 5 }, // kOfxStatErrUnsupported
                ));
            };
            super::overlay::OverlayAction::DrawLegacy {
                frame_sequence: frame.sequence,
                geometry,
                clip_projection,
            }
        } else {
            super::overlay::OverlayAction::Draw { frame_sequence: frame.sequence, geometry }
        };
        self.overlay_action_before(action, deadline, remaining_working_bytes)
    }

    pub fn draw_parametric_background(
        &mut self,
        frame: OpenFxOverlayFrame,
        name: &str,
        view: OpenFxParametricBackgroundView,
        deadline: Instant,
        remaining_working_bytes: usize,
    ) -> Result<OpenFxParametricRaster, OpenFxHostError> {
        if self.overlay_frame() != Some(frame) || Instant::now() >= deadline {
            return Ok(OpenFxParametricRaster::Stale);
        }
        let bytes = view
            .byte_len()
            .filter(|_| valid_parameter_name(name))
            .ok_or_else(|| invalid("invalid OpenFX background view or parameter"))?;
        let charge = Self::parametric_background_working_bytes(view)?;
        if charge > remaining_working_bytes {
            return Ok(OpenFxParametricRaster::Refused { status: 8 }); // kOfxStatErrMemory
        }
        let suite_limit = self.idle_suite_limit(Some(remaining_working_bytes), charge)?;
        let backing = writable_attachment::WritableAttachment::acquire(bytes)?;
        let result =
            self.read_parametric_background(frame, name, view, deadline, &backing, suite_limit);
        if result.is_err() {
            self.process.terminate_reported("parametric background");
        }
        result
    }

    pub(crate) fn parametric_background_working_bytes(
        view: OpenFxParametricBackgroundView,
    ) -> Result<usize, OpenFxHostError> {
        let bytes = view.byte_len().ok_or_else(|| invalid("invalid OpenFX background view"))?;
        Ok(writable_attachment::retained_charge(bytes)?.saturating_add(bytes))
    }

    fn read_parametric_background(
        &mut self,
        frame: OpenFxOverlayFrame,
        name: &str,
        view: OpenFxParametricBackgroundView,
        deadline: Instant,
        backing: &writable_attachment::WritableAttachment,
        suite_limit: Option<usize>,
    ) -> Result<OpenFxParametricRaster, OpenFxHostError> {
        use super::parametric_background::BackgroundStatus;
        let deadline = deadline.min(Instant::now() + DEADLINE);
        self.process.check(&mut || Ok(()), deadline)?;
        let target = backing.reply(
            #[cfg(target_os = "macos")]
            self.source_transfer
                .as_mut()
                .ok_or_else(|| invalid("OpenFX background has no descriptor sender"))?,
        )?;
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or_else(|| unavailable("background action sequence exhausted"))?;
        let request = Request::ParametricBackground {
            owner: self.owner,
            sequence: self.sequence,
            frame_sequence: frame.sequence,
            name: name.to_owned(),
            view,
            target,
            suite_limit,
        };
        match self.exchange_idle(&request, deadline)? {
            Response::ParametricBackgroundCompleted {
                owner,
                sequence,
                frame_sequence,
                status,
                feedback,
                suite_memory_bytes,
            } if owner == self.owner
                && sequence == self.sequence
                && frame_sequence == frame.sequence =>
            {
                self.settle_idle_suite_memory(suite_limit, suite_memory_bytes)?;
                match status {
                    BackgroundStatus::Drawn { redraw } if feedback.is_some() => {
                        self.accept_idle_feedback(feedback)?;
                        let mut rgba = Vec::new();
                        rgba.try_reserve_exact(backing.logical_bytes())
                            .map_err(|error| unavailable(error.to_string()))?;
                        rgba.extend_from_slice(backing.contents());
                        Ok(OpenFxParametricRaster::Drawn { rgba, redraw })
                    }
                    BackgroundStatus::Refused { status } if status != 0 => {
                        self.accept_idle_feedback(feedback)?;
                        Ok(OpenFxParametricRaster::Refused { status })
                    }
                    BackgroundStatus::Stale if feedback.is_none() => {
                        Ok(OpenFxParametricRaster::Stale)
                    }
                    _ => Err(invalid("invalid OpenFX background completion")),
                }
            }
            _ => Err(invalid("OpenFX background lost its exact frame or action")),
        }
    }

    /// Dispatch an ordered input action to the exact retained frame.
    pub fn input_overlay(
        &mut self,
        frame: OpenFxOverlayFrame,
        geometry: super::OverlayGeometry,
        input: super::OverlayInput,
    ) -> Result<OpenFxOverlayCompletion, OpenFxHostError> {
        self.input_overlay_before(frame, geometry, input, Instant::now() + DEADLINE, None)
    }

    pub(crate) fn input_overlay_before(
        &mut self,
        frame: OpenFxOverlayFrame,
        geometry: super::OverlayGeometry,
        input: super::OverlayInput,
        deadline: Instant,
        remaining_working_bytes: Option<usize>,
    ) -> Result<OpenFxOverlayCompletion, OpenFxHostError> {
        if !geometry.valid() || !input.valid() {
            return Err(invalid("overlay input or viewer geometry is invalid"));
        }
        if self.overlay_frame() != Some(frame) || Instant::now() >= deadline {
            return Ok(OpenFxOverlayCompletion::without_payload(
                super::OverlayResult::Stale,
            ));
        }
        self.overlay_action_before(
            super::overlay::OverlayAction::Input {
                frame_sequence: frame.sequence,
                geometry,
                input,
            },
            deadline,
            remaining_working_bytes,
        )
    }

    /// Confirm that the Project accepted an input proposal from this exact
    /// frame. The child validates the offer and the replacement snapshot.
    pub(crate) fn confirm_viewer_edit(
        &mut self,
        origin: OpenFxNativeFrameIdentity,
        action_sequence: u64,
    ) -> bool {
        if self.overlay_frame_for(origin).is_none()
            || action_sequence == 0
            || action_sequence > self.sequence
        {
            return false;
        }
        self.next_viewer_edit_sequence = Some(action_sequence);
        true
    }

    pub(crate) fn clear_viewer_edit_confirmation(&mut self) {
        self.next_viewer_edit_sequence = None;
    }

    pub fn close_overlay(&mut self) -> Result<OpenFxOverlayCompletion, OpenFxHostError> {
        if !self.viewer_overlay.allows_draw() {
            return Err(invalid("viewer overlay was not negotiated"));
        }
        self.close_overlay_before(Instant::now() + DEADLINE, None)
    }

    pub(crate) fn close_overlay_before(
        &mut self,
        deadline: Instant,
        remaining_working_bytes: Option<usize>,
    ) -> Result<OpenFxOverlayCompletion, OpenFxHostError> {
        self.clear_viewer_edit_confirmation();
        self.retire_private_state_action();
        self.legacy_overlay_prepared = false;
        self.overlay_action_before(
            super::overlay::OverlayAction::Close,
            deadline,
            remaining_working_bytes,
        )
    }

    #[cfg(test)]
    fn overlay_action(
        &mut self,
        action: super::overlay::OverlayAction,
    ) -> Result<OpenFxOverlayCompletion, OpenFxHostError> {
        let deadline = Instant::now()
            .checked_add(DEADLINE)
            .ok_or_else(|| unavailable("overlay action deadline overflow"))?;
        self.overlay_action_before(action, deadline, None)
    }

    fn overlay_action_before(
        &mut self,
        action: super::overlay::OverlayAction,
        deadline: Instant,
        remaining_working_bytes: Option<usize>,
    ) -> Result<OpenFxOverlayCompletion, OpenFxHostError> {
        let readback = if action.allows_bytes_edits() {
            self.parameter_bytes_readback(remaining_working_bytes.unwrap_or(usize::MAX))?
        } else {
            None
        };
        let raster = action.raster_layout()?;
        let (backing, suite_limit) = if let Some((extent, bytes)) = raster {
            // The shared loan overlaps one native viewport backing or the
            // owned UI copy. The native viewport backing is invocation-local.
            let charge = writable_attachment::retained_charge(bytes)?.saturating_add(bytes);
            if remaining_working_bytes.is_some_and(|remaining| charge > remaining) {
                return Ok(OpenFxOverlayCompletion::without_payload(
                    super::OverlayResult::Refused { status: 8 }, // kOfxStatErrMemory
                ));
            }
            let suite_limit = self.idle_suite_limit(remaining_working_bytes, charge)?;
            (
                Some((
                    extent,
                    writable_attachment::WritableAttachment::acquire(bytes)?,
                )),
                suite_limit,
            )
        } else {
            (
                None,
                self.idle_suite_limit_with_readback(remaining_working_bytes, readback.as_ref())?,
            )
        };
        let result = self.overlay_action_inner(
            action,
            deadline.min(Instant::now() + DEADLINE),
            readback.as_ref(),
            backing.as_ref(),
            suite_limit,
        );
        if result.is_err() {
            self.process.terminate_reported("viewer overlay");
        }
        result
    }

    fn overlay_action_inner(
        &mut self,
        action: super::overlay::OverlayAction,
        deadline: Instant,
        readback: Option<&private_state_bytes::Readback>,
        raster: Option<&([u32; 2], writable_attachment::WritableAttachment)>,
        suite_limit: Option<usize>,
    ) -> Result<OpenFxOverlayCompletion, OpenFxHostError> {
        self.process.check(&mut || Ok(()), deadline)?;
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or_else(|| unavailable("overlay action sequence exhausted"))?;
        let expected_frame = action.frame_sequence();
        let bytes_target = readback
            .map(|buffer| {
                buffer.target(
                    #[cfg(target_os = "macos")]
                    self.source_transfer.as_mut(),
                )
            })
            .transpose()?;
        let raster_target = if let Some((_, backing)) = raster {
            Some(
                backing.reply(
                    #[cfg(target_os = "macos")]
                    self.source_transfer
                        .as_mut()
                        .ok_or_else(|| invalid("legacy Viewer overlay has no descriptor sender"))?,
                )?,
            )
        } else {
            None
        };
        let request = Request::Overlay {
            owner: self.owner,
            sequence: self.sequence,
            action,
            raster_target,
            bytes_target,
            suite_limit,
        };
        match self.exchange_idle(&request, deadline)? {
            Response::OverlayCompleted {
                owner,
                sequence,
                frame_sequence,
                mut result,
                binary,
                feedback,
                suite_memory_bytes,
            } if owner == self.owner
                && sequence == self.sequence
                && frame_sequence == expected_frame
                && match &request {
                    Request::Overlay { action, .. } => {
                        (binary.is_empty()
                            || (readback.is_some()
                                && action.allows_bytes_edits()
                                && matches!(result, super::OverlayResult::Input { .. })))
                            && result.valid_for(action, !binary.is_empty())
                    }
                    _ => unreachable!("overlay request"),
                }
                && match &result {
                    super::OverlayResult::Drawn { .. } => feedback.is_some(),
                    super::OverlayResult::RasterDrawn { .. } => {
                        feedback.is_some() && raster.is_some()
                    }
                    super::OverlayResult::Stale => feedback.is_none(),
                    super::OverlayResult::LegacyPreparation { .. } => feedback.is_none(),
                    _ => true,
                } =>
            {
                self.settle_idle_suite_memory(suite_limit, suite_memory_bytes)?;
                let feedback = self
                    .accept_idle_feedback(feedback)?
                    .map(|feedback| OpenFxOverlayFeedback { action_sequence: sequence, feedback });
                if matches!(
                    &result,
                    super::OverlayResult::Input { status: super::overlay::PRIVATE_SYNC_FAILED, .. }
                ) {
                    self.interaction_frame = None;
                    self.process.terminate_reported("rejected Viewer private state");
                }
                let keys = match &mut result {
                    super::OverlayResult::Input { edits, .. } => {
                        self.accept_parameter_bytes(readback, &binary, edits, deadline)?
                    }
                    _ => Vec::new(),
                };
                let raster = if matches!(result, super::OverlayResult::RasterDrawn { .. }) {
                    let (extent, backing) =
                        raster.expect("legacy raster completion requires its original loan");
                    let mut rgba = Vec::new();
                    rgba.try_reserve_exact(backing.logical_bytes())
                        .map_err(|error| unavailable(error.to_string()))?;
                    rgba.extend_from_slice(backing.contents());
                    Some(OpenFxOverlayRaster { extent: *extent, rgba })
                } else {
                    None
                };
                Ok(OpenFxOverlayCompletion { result, raster, keys, feedback })
            }
            _ => Err(invalid("overlay completion lost its exact owner/action")),
        }
    }

    fn exchange_idle(
        &mut self,
        request: &Request,
        deadline: Instant,
    ) -> Result<Response, OpenFxHostError> {
        self.request_writer.write(
            &mut self.control,
            request,
            deadline,
            &mut || self.process.check(&mut || Ok(()), deadline),
            &mut PacketWriteProgress::Unstarted,
        )?;
        self.response_reader.receive_parent(&mut self.control, deadline, &mut || {
            self.process.check(&mut || Ok(()), deadline)
        })
    }

    /// Conservative processor-owned active and retained logical storage.
    ///
    /// Both phases own two shared rasters, one reserved callback stack/guard,
    /// fixed thread/mutex and bounded auxiliary/transport state, and three typed
    /// namespace POD values. Active
    /// admission additionally covers the single pre-DSP output Vec. Native RoD
    /// scratch is separately admitted by the same execution bank on demand.
    /// Success
    /// moves that Vec to the caller; the session retains no output raster owner.
    /// Effects owns and separately charges its source/staging/cache rasters.
    /// Shared physical mapping pages are charged once.
    ///
    /// Executable mappings, SDK descriptor/cache/property allocations, the two
    /// FrameState UID strings and SDK-owned UID copies, OS/CRT bookkeeping,
    /// arbitrary plugin allocations and allocator usable-size overhead are
    /// excluded. Stack reservation is logical, not committed physical RSS. The
    /// output Vec's actual capacity must fit its separate pre-DSP frame grant.
    pub fn storage(
        width: u32,
        height: u32,
    ) -> Result<mondrian_effects::EffectFloatProcessorStorage, OpenFxHostError> {
        Self::storage_for_context(width, height, OpenFxContext::Filter)
    }

    pub(crate) fn storage_for_context(
        width: u32,
        height: u32,
        context: OpenFxContext,
    ) -> Result<mondrian_effects::EffectFloatProcessorStorage, OpenFxHostError> {
        Self::storage_for_layout(width, height, &OpenFxInputLayout::for_context(context)?)
    }

    pub(crate) fn storage_for_layout(
        width: u32,
        height: u32,
        layout: &OpenFxInputLayout,
    ) -> Result<mondrian_effects::EffectFloatProcessorStorage, OpenFxHostError> {
        Self::storage_for_transport(width, height, layout, OpenFxFrameTransport::Viewport, 1)
    }

    pub(crate) fn parameter_bytes_peak(support: OpenFxBytesSupport) -> usize {
        match support {
            OpenFxBytesSupport::Disabled => 0,
            OpenFxBytesSupport::Static | OpenFxBytesSupport::Animated => {
                parameter_bytes::NATIVE_PEAK_BYTES
            }
        }
    }

    pub(crate) fn retained_native_parameter_bytes(&self) -> usize {
        self.worker_residency.native_bytes
    }

    pub(crate) fn retained_device_bytes(&self) -> usize {
        self.worker_residency.device_bytes
    }

    pub(crate) fn retained_suite_memory_bytes(&self) -> usize {
        self.worker_residency.suite_memory_bytes.unwrap_or(0)
    }

    pub(crate) fn offer_binary_reference(
        &self,
        resources: &mut mondrian_effects::EffectProcessorResources<'_>,
    ) {
        if let Some(binary) = &self.process.binary {
            binary.offer_reference(resources);
        }
    }

    pub(crate) fn release_idle_device_backing(&mut self) -> bool {
        let expected = self.retained_device_bytes();
        if expected == 0 {
            return true;
        }
        let deadline = Instant::now() + RETIRE;
        let result = (|| {
            self.process.check(&mut || Ok(()), deadline)?;
            self.sequence = self
                .sequence
                .checked_add(1)
                .ok_or_else(|| unavailable("native backing release sequence exhausted"))?;
            let request =
                Request::ReleaseIdleDeviceBacking { owner: self.owner, sequence: self.sequence };
            match self.exchange_idle(&request, deadline)? {
                Response::DeviceBackingReleased { owner, sequence, bytes }
                    if owner == self.owner && sequence == self.sequence && bytes == expected =>
                {
                    Ok(())
                }
                _ => Err(invalid(
                    "device backing release does not match the idle owner",
                )),
            }
        })();
        if let Err(error) = result {
            tracing::warn!(pid = %self.process_id, %error, "OpenFX device backing release failed");
            self.process.terminate_reported("release idle device backing");
            return false;
        }
        self.worker_residency.device_bytes = 0;
        true
    }

    pub(crate) fn retained_curve_bytes(&self) -> usize {
        self.worker_residency.curve_bytes
    }

    #[cfg(test)]
    fn retained_parameter_bytes(&self) -> usize {
        self.retained_native_parameter_bytes() + self.retained_curve_bytes()
    }

    pub(crate) fn storage_for_transport(
        width: u32,
        height: u32,
        layout: &OpenFxInputLayout,
        transport: OpenFxFrameTransport,
        callback_workers: u32,
    ) -> Result<mondrian_effects::EffectFloatProcessorStorage, OpenFxHostError> {
        let count = (width as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| invalid("frame dimensions overflow"))?;
        let frame_bytes = validate_frame(width, height, count)?;
        let fixed = native_thread_resident_bytes(callback_workers)?
            .checked_add(native_session_resident_bytes()?)
            .and_then(|bytes| {
                bytes.checked_add(
                    3 * std::mem::size_of::<mondrian_core::EffectProcessorOwnerId>()
                        + 2 * std::mem::size_of::<VerifiedBinaryContent>(),
                )
            })
            .ok_or_else(|| invalid("native fixed storage overflows"))?;
        // Parent Session and child Prepare each own this immutable layout.
        // The factory separately charges its instance's third borrowed-owner copy.
        let layout_bytes = std::mem::size_of::<OpenFxInputLayout>()
            .checked_add(layout.retained_bytes())
            .and_then(|bytes| bytes.checked_mul(2))
            .ok_or_else(|| invalid("native layout storage overflows"))?;
        let viewport_frames = match transport {
            OpenFxFrameTransport::Viewport if layout.has_source() => 2,
            OpenFxFrameTransport::Viewport => 1,
            OpenFxFrameTransport::CompleteImage => 0,
        };
        let shared = frame_bytes
            .checked_mul(viewport_frames)
            .ok_or_else(|| invalid("native viewport storage overflows"))?;
        #[cfg(target_os = "macos")]
        let shared = anonymous_frame::physical_extent(shared).map_err(control_error)?;
        let retained = shared
            .checked_add(fixed)
            .and_then(|bytes| bytes.checked_add(layout_bytes))
            .ok_or_else(|| invalid("native retained storage overflows"))?;
        let active = retained
            .checked_add(if transport == OpenFxFrameTransport::Viewport {
                frame_bytes
            } else {
                0
            })
            .ok_or_else(|| invalid("native active storage overflows"))?;
        mondrian_effects::EffectFloatProcessorStorage::new(active, retained)
            .map_err(|error| invalid(error.to_string()))
    }

    /// Prepare a pinned filter and fixed frame extent without loading it in the
    /// application. The child creates its native instance on the first render.
    /// The borrowed owner checkpoint is polled during preparation and every
    /// bounded transport wait; its cancellation/deadline authority is preserved.
    pub fn prepare(
        helper: &Path,
        inspection: &OpenFxBinaryInspection,
        identifier: &str,
        width: u32,
        height: u32,
        input_format: mondrian_effects::EffectValueFormat,
        project_geometry: EffectProjectGeometry,
        owner_checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<Self, OpenFxHostError> {
        Self::prepare_in_context(
            helper,
            inspection,
            identifier,
            width,
            height,
            input_format,
            project_geometry,
            OpenFxContext::Filter,
            owner_checkpoint,
        )
    }

    /// Prepare a true Output-only Generator with explicit output-staging format.
    pub fn prepare_generator(
        helper: &Path,
        inspection: &OpenFxBinaryInspection,
        identifier: &str,
        width: u32,
        height: u32,
        output_format: mondrian_effects::EffectValueFormat,
        project_geometry: EffectProjectGeometry,
        owner_checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<Self, OpenFxHostError> {
        Self::prepare_in_context(
            helper,
            inspection,
            identifier,
            width,
            height,
            output_format,
            project_geometry,
            OpenFxContext::Generator,
            owner_checkpoint,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_in_context(
        helper: &Path,
        inspection: &OpenFxBinaryInspection,
        identifier: &str,
        width: u32,
        height: u32,
        input_format: mondrian_effects::EffectValueFormat,
        project_geometry: EffectProjectGeometry,
        context: OpenFxContext,
        owner_checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<Self, OpenFxHostError> {
        owner_checkpoint()?;
        let plugin = inspection.unique_plugin(identifier)?;
        Self::prepare_selected_in_context(
            helper,
            inspection,
            plugin,
            width,
            height,
            input_format,
            project_geometry,
            context,
            owner_checkpoint,
        )
    }

    /// Prepare one exact exported version, without identifier-order fallback.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_selected_in_context(
        helper: &Path,
        inspection: &OpenFxBinaryInspection,
        plugin: &OpenFxPluginDescriptor,
        width: u32,
        height: u32,
        input_format: mondrian_effects::EffectValueFormat,
        project_geometry: EffectProjectGeometry,
        context: OpenFxContext,
        owner_checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<Self, OpenFxHostError> {
        let input_layout = OpenFxInputLayout::for_context(context)?;
        Self::prepare_selected_with_layout(
            helper,
            inspection,
            plugin,
            width,
            height,
            input_format,
            project_geometry,
            context,
            input_layout,
            owner_checkpoint,
        )
    }

    /// Prepare an explicit immutable connection layout, including General with
    /// any admitted connected count. Native creation still occurs at first render.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_selected_with_layout(
        helper: &Path,
        inspection: &OpenFxBinaryInspection,
        plugin: &OpenFxPluginDescriptor,
        width: u32,
        height: u32,
        input_format: mondrian_effects::EffectValueFormat,
        project_geometry: EffectProjectGeometry,
        context: OpenFxContext,
        input_layout: OpenFxInputLayout,
        owner_checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<Self, OpenFxHostError> {
        Self::prepare_selected_for_render(
            crate::openfx_host::OpenFxSessionRequest {
                helper,
                inspection,
                plugin,
                width,
                height,
                input_format,
                project_geometry,
                context,
                input_layout,
            },
            crate::openfx_host::OpenFxExecutionProfile::standard(
                OpenFxRenderMode::Independent,
                OpenFxFrameTransport::Viewport,
                OpenFxRenderBackend::Cpu,
                OpenFxOverlayMode::EFFECT_SCHEMA,
            ),
            None,
            owner_checkpoint,
        )
    }

    pub(crate) fn prepare_selected_for_render(
        request: OpenFxSessionRequest<'_>,
        profile: OpenFxExecutionProfile,
        owner_deadline: Option<Instant>,
        owner_checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<Self, OpenFxHostError> {
        let startup =
            Self::launch_selected_for_render(request, profile, owner_deadline, owner_checkpoint)?;
        match startup.advance(owner_deadline, owner_checkpoint)? {
            OpenFxStartup::Waiting(_) => Err(OpenFxHostError::DeadlineExceeded),
            OpenFxStartup::Ready(session) => Ok(session),
        }
    }

    pub(crate) fn launch_selected_for_render(
        request: OpenFxSessionRequest<'_>,
        profile: OpenFxExecutionProfile,
        owner_deadline: Option<Instant>,
        owner_checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<PendingOpenFxSession, OpenFxHostError> {
        let host_deadline = Instant::now() + DEADLINE;
        let deadline = owner_deadline.map_or(host_deadline, |owner| owner.min(host_deadline));
        check_owner(owner_checkpoint, deadline)?;
        let SessionAdmission { bundle, frame_bytes } = request.admit(&profile)?;
        let OpenFxSessionRequest {
            helper,
            inspection,
            plugin,
            width,
            height,
            input_format,
            project_geometry,
            context,
            input_layout,
        } = request;
        let OpenFxExecutionProfile {
            render_mode,
            transport,
            backend,
            viewer_overlay,
            callback_workers,
            parameter_bytes_support,
            opencl_device,
        } = profile;
        // Drop the worker before releasing its parent's viewport backing.
        let viewport;
        let worker = PendingResidentWorker::spawn(helper, deadline, owner_checkpoint)?;
        viewport = if transport == OpenFxFrameTransport::Viewport {
            let shared_bytes = frame_bytes * if context.has_source() { 2 } else { 1 };
            Some(ViewportBacking::create(shared_bytes)?)
        } else {
            None
        };
        let prepare = Prepare {
            viewer_overlay,
            context,
            input_layout,
            render_mode,
            backend,
            opencl_device,
            callback_workers,
            parameter_bytes_support,
            version: VERSION,
            nonce: worker.nonce.clone(),
            binary_path: inspection.binary_path.clone(),
            bundle_path: bundle,
            binary_content: inspection.binary_content(),
            plugin: plugin.clone(),
            project_geometry,
            width,
            height,
            viewport: None,
            input_alpha: input_format.alpha(),
            owner: worker.owner,
        };

        Ok(PendingOpenFxSession {
            endpoint: StartupEndpoint::Listening(worker),
            viewport,
            prepare,
            binary_verification: StartupBinaryVerification::Unstarted,
            input_format,
            frame_bytes,
            host_deadline,
        })
    }

    /// Parent-issued native instance namespace, stable until actual retirement.
    /// A reprepare/reopen receives a fresh identity even if the OS recycles PID.
    pub const fn processor_owner(&self) -> mondrian_core::EffectProcessorOwnerId {
        self.owner
    }

    /// Child identity for lifecycle diagnostics; it remains stable across frames.
    pub fn worker_process_id(&self) -> u32 {
        self.process.child.id()
    }

    /// Execute one complete authored frame. The one returned raster is acquired
    /// before any request/native processing. A typed host-resource refusal keeps
    /// this valid worker alive; Effects owns its actual optional retention.
    /// Cancellation, deadline, native or
    /// protocol failure retires the worker before an output can be published.
    /// The owner checkpoint can return Canceled or DeadlineExceeded without
    /// creating an adapter-owned token or cancellation thread.
    pub fn render(
        &mut self,
        timing: &OpenFxRenderTiming,
        parameters: &BTreeMap<String, OpenFxParameterBinding>,
        frame: &EffectFloatFrame,
        owner_checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<EffectFloatFrame, OpenFxHostError> {
        self.render_observed(
            timing,
            parameters,
            frame,
            None,
            mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
            &mut |_| {
                owner_checkpoint()?;
                Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
            },
        )
    }

    /// Execute with actual live native progress on this owning thread.
    /// The callback is never moved to a pump/native callback thread. Its exact
    /// scheduler deadline clips both processing and cooperative cancel grace.
    pub fn render_observed(
        &mut self,
        timing: &OpenFxRenderTiming,
        parameters: &BTreeMap<String, OpenFxParameterBinding>,
        frame: &EffectFloatFrame,
        owner_deadline: Option<Instant>,
        gui: mondrian_effects::EffectProcessorGuiAdmission,
        owner_control: &mut dyn FnMut(
            OpenFxRenderObservation<'_>,
        ) -> Result<
            mondrian_effects::EffectProcessorQuestionState,
            OpenFxHostError,
        >,
    ) -> Result<EffectFloatFrame, OpenFxHostError> {
        self.render_observed_with_memory(
            timing,
            parameters,
            frame,
            owner_deadline,
            gui,
            &mut |_| Ok(true),
            owner_control,
        )
    }

    /// Native transient admission is called only on this original owner thread,
    /// before child allocation/DSP, under the same non-renewable deadline.
    pub(crate) fn render_observed_with_memory(
        &mut self,
        timing: &OpenFxRenderTiming,
        parameters: &BTreeMap<String, OpenFxParameterBinding>,
        frame: &EffectFloatFrame,
        owner_deadline: Option<Instant>,
        gui: mondrian_effects::EffectProcessorGuiAdmission,
        memory: &mut dyn FnMut(usize) -> Result<bool, OpenFxHostError>,
        owner_control: &mut dyn FnMut(
            OpenFxRenderObservation<'_>,
        ) -> Result<
            mondrian_effects::EffectProcessorQuestionState,
            OpenFxHostError,
        >,
    ) -> Result<EffectFloatFrame, OpenFxHostError> {
        self.render_observed_with_sources(
            timing,
            parameters,
            frame,
            &[],
            owner_deadline,
            gui,
            memory,
            owner_control,
        )
    }

    /// Deliver values already resolved by the graph; this does not enable
    /// temporal descriptor admission or choose an upstream sampling policy.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_observed_with_sources(
        &mut self,
        timing: &OpenFxRenderTiming,
        parameters: &BTreeMap<String, OpenFxParameterBinding>,
        frame: &EffectFloatFrame,
        sources: &[source_frames::SourceFrame<'_>],
        owner_deadline: Option<Instant>,
        gui: mondrian_effects::EffectProcessorGuiAdmission,
        memory: &mut dyn FnMut(usize) -> Result<bool, OpenFxHostError>,
        owner_control: &mut dyn FnMut(
            OpenFxRenderObservation<'_>,
        ) -> Result<
            mondrian_effects::EffectProcessorQuestionState,
            OpenFxHostError,
        >,
    ) -> Result<EffectFloatFrame, OpenFxHostError> {
        self.render_with_owner(
            timing,
            parameters,
            frame,
            sources,
            owner_deadline,
            gui,
            &mut source_input::ClosureOwner { observe: owner_control, memory },
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_with_owner(
        &mut self,
        timing: &OpenFxRenderTiming,
        parameters: &BTreeMap<String, OpenFxParameterBinding>,
        frame: &EffectFloatFrame,
        sources: &[source_frames::SourceFrame<'_>],
        owner_deadline: Option<Instant>,
        gui: mondrian_effects::EffectProcessorGuiAdmission,
        owner: &mut dyn source_input::RenderOwner,
    ) -> Result<EffectFloatFrame, OpenFxHostError> {
        self.render_owned(
            timing,
            parameters,
            FrameRequest { sources, ..FrameRequest::image(frame) },
            owner_deadline,
            RenderObservation { owner, gui, probe: &mut () },
            reserve_native_output,
        )
    }

    /// Render an Output-only Generator without any incoming image storage.
    /// The caller supplies the actual output sampling. Its PAR is the native
    /// image authority; project geometry remains the immutable owner binding.
    pub fn generate(
        &mut self,
        timing: &OpenFxRenderTiming,
        sampling: mondrian_core::ImageSampling,
        parameters: &BTreeMap<String, OpenFxParameterBinding>,
        owner_checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<EffectFloatFrame, OpenFxHostError> {
        self.generate_observed(
            timing,
            sampling,
            parameters,
            None,
            mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
            &mut |_| {
                owner_checkpoint()?;
                Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
            },
        )
    }

    pub(crate) fn generate_observed(
        &mut self,
        timing: &OpenFxRenderTiming,
        sampling: mondrian_core::ImageSampling,
        parameters: &BTreeMap<String, OpenFxParameterBinding>,
        owner_deadline: Option<Instant>,
        gui: mondrian_effects::EffectProcessorGuiAdmission,
        owner_control: &mut dyn FnMut(
            OpenFxRenderObservation<'_>,
        ) -> Result<
            mondrian_effects::EffectProcessorQuestionState,
            OpenFxHostError,
        >,
    ) -> Result<EffectFloatFrame, OpenFxHostError> {
        self.generate_observed_with_memory(
            timing,
            sampling,
            parameters,
            owner_deadline,
            gui,
            &mut |_| Ok(true),
            owner_control,
        )
    }

    pub(crate) fn generate_observed_with_memory(
        &mut self,
        timing: &OpenFxRenderTiming,
        sampling: mondrian_core::ImageSampling,
        parameters: &BTreeMap<String, OpenFxParameterBinding>,
        owner_deadline: Option<Instant>,
        gui: mondrian_effects::EffectProcessorGuiAdmission,
        memory: &mut dyn FnMut(usize) -> Result<bool, OpenFxHostError>,
        owner_control: &mut dyn FnMut(
            OpenFxRenderObservation<'_>,
        ) -> Result<
            mondrian_effects::EffectProcessorQuestionState,
            OpenFxHostError,
        >,
    ) -> Result<EffectFloatFrame, OpenFxHostError> {
        self.generate_with_owner(
            timing,
            sampling,
            parameters,
            owner_deadline,
            gui,
            &mut source_input::ClosureOwner { observe: owner_control, memory },
        )
    }

    pub(crate) fn generate_with_owner(
        &mut self,
        timing: &OpenFxRenderTiming,
        sampling: mondrian_core::ImageSampling,
        parameters: &BTreeMap<String, OpenFxParameterBinding>,
        owner_deadline: Option<Instant>,
        gui: mondrian_effects::EffectProcessorGuiAdmission,
        owner: &mut dyn source_input::RenderOwner,
    ) -> Result<EffectFloatFrame, OpenFxHostError> {
        self.render_owned(
            timing,
            parameters,
            FrameRequest {
                extent: mondrian_effects::EffectFrameExtent::new(self.width, self.height),
                format: self.input_format,
                sampling,
                input: None,
                sources: &[],
                // A configured zero-input General is also an actual NoImage
                // producer. A nonempty layout still requires its real ranges.
                named_ranges: self.input_layout.ports().map(|_| &[][..]),
            },
            owner_deadline,
            RenderObservation { owner, gui, probe: &mut () },
            reserve_native_output,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_named_with_owner(
        &mut self,
        timing: &OpenFxRenderTiming,
        sampling: mondrian_core::ImageSampling,
        parameters: &BTreeMap<String, OpenFxParameterBinding>,
        ranges: &[named_inputs::InputRange],
        owner_deadline: Option<Instant>,
        gui: mondrian_effects::EffectProcessorGuiAdmission,
        owner: &mut dyn source_input::RenderOwner,
    ) -> Result<EffectFloatFrame, OpenFxHostError> {
        self.render_owned(
            timing,
            parameters,
            FrameRequest {
                extent: mondrian_effects::EffectFrameExtent::new(self.width, self.height),
                format: self.input_format,
                sampling,
                input: None,
                sources: &[],
                named_ranges: Some(ranges),
            },
            owner_deadline,
            RenderObservation { owner, gui, probe: &mut () },
            reserve_native_output,
        )
    }

    /// Attribute parent phases of the same complete owned render path.
    /// This validation-only report owns no work/cancellation authority. Normal
    /// render uses a zero-sized no-op probe and performs no diagnostic clocks.
    /// Instrumented timing is diagnosis, never performance acceptance.
    #[cfg(any(test, feature = "validation"))]
    pub fn render_diagnostic(
        &mut self,
        timing: &OpenFxRenderTiming,
        parameters: &BTreeMap<String, OpenFxParameterBinding>,
        frame: &EffectFloatFrame,
        owner_checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
        report: &mut OpenFxRenderDiagnostic,
    ) -> Result<EffectFloatFrame, OpenFxHostError> {
        *report = OpenFxRenderDiagnostic::default();
        report.owner = Some(self.owner);
        report.worker_process_id = Some(self.process_id);
        let begin = Instant::now();
        let result = self.render_owned(
            timing,
            parameters,
            FrameRequest::image(frame),
            None,
            RenderObservation {
                owner: &mut source_input::ClosureOwner {
                    observe: &mut |_| {
                        owner_checkpoint()?;
                        Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
                    },
                    memory: &mut |_| Ok(true),
                },
                gui: mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                probe: &mut *report,
            },
            reserve_native_output,
        );
        report.owned_invocation_elapsed = Some(begin.elapsed());
        report.accepted_output = result.is_ok();
        result
    }

    #[cfg(test)]
    fn render_with_output_reservation(
        &mut self,
        timing: &OpenFxRenderTiming,
        parameters: &BTreeMap<String, OpenFxParameterBinding>,
        frame: &EffectFloatFrame,
        owner_checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
        reserve: impl FnOnce(&mut Vec<[f32; 4]>, usize) -> Result<(), std::collections::TryReserveError>,
    ) -> Result<EffectFloatFrame, OpenFxHostError> {
        self.render_owned(
            timing,
            parameters,
            FrameRequest::image(frame),
            None,
            RenderObservation {
                owner: &mut source_input::ClosureOwner {
                    observe: &mut |_| {
                        owner_checkpoint()?;
                        Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
                    },
                    memory: &mut |_| Ok(true),
                },
                gui: mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                probe: &mut (),
            },
            reserve,
        )
    }

    fn render_owned(
        &mut self,
        timing: &OpenFxRenderTiming,
        parameters: &BTreeMap<String, OpenFxParameterBinding>,
        frame: FrameRequest<'_>,
        owner_deadline: Option<Instant>,
        observation: RenderObservation<'_, impl ParentProbe>,
        reserve: impl FnOnce(&mut Vec<[f32; 4]>, usize) -> Result<(), std::collections::TryReserveError>,
    ) -> Result<EffectFloatFrame, OpenFxHostError> {
        match self.invoke_frame_owned(
            timing,
            parameters,
            frame,
            owner_deadline,
            observation,
            FrameAction::Pixels,
            reserve,
        )? {
            FrameOutcome::Pixels(frame) => Ok(frame),
            _ => Err(unavailable("pixel work returned another output kind")),
        }
    }

    pub(crate) fn idle_reuse_sequence(&self) -> Option<u64> {
        (self.render_mode == OpenFxRenderMode::Independent
            && self.backend == OpenFxRenderBackend::Cpu
            && self.process.state == ProcessState::Running
            && self.next_viewer_edit_sequence.is_none()
            && self.pending_inputs.is_empty()
            && self.process.render_lease.is_none()
            && self.process.pending_output.is_none())
        .then_some(self.sequence)
    }

    pub(crate) fn publish_optional_idle_instance(&self, owner_wake: Option<&std::task::Waker>) {
        if self.idle_reuse_sequence().is_some()
            && let Some(lease) = &self.process.instance_lease
        {
            lease.retained_idle(owner_wake);
        }
    }

    pub(crate) fn try_resume_optional_instance(&self) -> bool {
        self.process
            .instance_lease
            .as_ref()
            .is_none_or(InstanceLease::try_resume_retained)
    }

    pub(crate) fn settled_frame_stop_reuse_sequence(&self) -> Option<u64> {
        self.settled_late_sequence
            .filter(|&sequence| self.idle_reuse_sequence() == Some(sequence))
    }

    pub(crate) fn stopped_retirement_backing(
        &self,
        reason: mondrian_effects::EffectProcessorStopReason,
    ) -> Option<usize> {
        use mondrian_effects::EffectProcessorStopReason::{DeadlineExpired, FrameReplaced};
        let retirement = self.stopped_retirement.as_ref()?;
        match (reason, retirement.phase) {
            (DeadlineExpired, StoppedRenderPhase::AwaitingCompletion)
            | (
                DeadlineExpired | FrameReplaced,
                StoppedRenderPhase::ActionsClosed { allow_deferral: true },
            ) => Some(retirement.transient_bytes),
            _ => None,
        }
    }

    /// Runs on the resource bank's retirement worker with the original child,
    /// packet cursor and mappings. No late request can acquire another image.
    pub(crate) fn settle_stopped_invocation(&mut self) {
        let Some(StoppedRenderRetirement {
            deadline,
            phase: StoppedRenderPhase::AwaitingCompletion,
            ..
        }) = self.stopped_retirement
        else {
            return;
        };
        let mut checkpoint = || check_owner(&mut || Ok(()), deadline);
        let cancel = Request::Cancel { owner: self.owner, sequence: self.sequence };
        if self
            .request_writer
            .write(
                &mut self.control,
                &cancel,
                deadline,
                &mut checkpoint,
                &mut PacketWriteProgress::Unstarted,
            )
            .is_err()
        {
            return;
        }
        while checkpoint().is_ok() {
            match self.response_reader.step::<Response>(&mut self.control) {
                Ok(Some(response)) => {
                    if self.release_settled_frame_backing(&response, false) {
                        if matches!(response, Response::Canceled { actions_closed: true, .. }) {
                            self.stopped_retirement.as_mut().expect("stopped invocation").phase =
                                StoppedRenderPhase::ActionsClosed { allow_deferral: true };
                        }
                        return;
                    }
                }
                Ok(None) if self.response_reader.made_io_progress() => {}
                Ok(None) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if pump::wait_readable(&self.control, remaining).is_err() {
                        return;
                    }
                }
                Err(_) => return,
            }
        }
    }

    fn mark_expired_retirement(
        &mut self,
        budget: &question_budget::QuestionExecutionBudget,
        allowed: bool,
        held_input_bytes: usize,
        input_metadata_bytes: usize,
        memory_admission: Option<MemoryAdmission>,
        suite_growth: usize,
    ) {
        let now = Instant::now();
        if !allowed || !budget.scheduler_expired(now) {
            return;
        }
        let output_bytes = memory_admission.map_or(0, |admission| admission.transient_bytes);
        if let Some(transient_bytes) = held_input_bytes
            .checked_add(input_metadata_bytes)
            .and_then(|bytes| bytes.checked_add(output_bytes))
            .and_then(|bytes| bytes.checked_add(suite_growth))
        {
            self.process.state = ProcessState::Retiring;
            self.stopped_retirement = Some(StoppedRenderRetirement {
                deadline: now + RETIRE,
                transient_bytes,
                phase: StoppedRenderPhase::AwaitingCompletion,
            });
        }
    }

    /// A complete terminal packet on this worker's control stream proves the
    /// frame's native loans have ended. Keep the output target only on the
    /// live image path, where its pixels still need admission.
    fn release_settled_frame_backing(&mut self, response: &Response, keep_output: bool) -> bool {
        let settled = match response {
            Response::Canceled { owner, sequence, .. } => {
                *owner == self.owner && *sequence == self.sequence
            }
            Response::Rendered { sequence, .. }
            | Response::ImageRendered { sequence, .. }
            | Response::ImageRefused { sequence, .. }
            | Response::OutputDomain { sequence, .. }
            | Response::UserBlocked { sequence, .. }
            | Response::PreflightBudgetRefused { sequence, .. }
            | Response::Rejected { sequence, .. } => *sequence == self.sequence,
            _ => false,
        };
        if settled {
            // A terminal invocation can arrive instead of RenderReturned
            // when Cancel wins the race with an entry grant.
            self.process.render_lease = None;
        }
        if settled
            && self
                .process
                .pending_output
                .as_ref()
                .is_some_and(|output| !output.has_returned(response))
        {
            // A failed Vulkan action does not prove that the original binary
            // semaphore was signaled. The process must retire before reuse.
            return false;
        }
        if settled {
            self.pending_inputs = Vec::new();
            if !keep_output || !matches!(response, Response::ImageRendered { .. }) {
                self.process.pending_output = None;
            }
        }
        settled
    }

    fn retire_after_frame_error(
        &mut self,
        error: &OpenFxHostError,
        owner_deadline: Option<Instant>,
        starting_sequence: u64,
        stop_reason: Option<EffectProcessorStopReason>,
        operation: &'static str,
    ) {
        let idle_sequence = self.idle_reuse_sequence();
        // Keep an unchanged idle owner or a verified completion whose frame
        // was discarded. The bank owns reuse for the matching execution scope.
        let settled_frame = self.settled_frame_stop_reuse_sequence().is_some();
        let reusable_replacement = matches!(error, OpenFxHostError::Canceled)
            && stop_reason == Some(EffectProcessorStopReason::FrameReplaced)
            && (idle_sequence == Some(starting_sequence) || settled_frame);
        let reusable_expiry = matches!(error, OpenFxHostError::DeadlineExceeded)
            && owner_deadline.is_some_and(|at| Instant::now() >= at)
            && (idle_sequence == Some(starting_sequence) || settled_frame);
        if reusable_replacement || reusable_expiry {
            // This vector may have reserved transient parent-only slots.
            self.pending_inputs = Vec::new();
        } else {
            self.process.terminate_reported(operation);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn invoke_frame_owned(
        &mut self,
        timing: &OpenFxRenderTiming,
        parameters: &BTreeMap<String, OpenFxParameterBinding>,
        frame: FrameRequest<'_>,
        owner_deadline: Option<Instant>,
        observation: RenderObservation<'_, impl ParentProbe>,
        action: FrameAction,
        reserve: impl FnOnce(&mut Vec<[f32; 4]>, usize) -> Result<(), std::collections::TryReserveError>,
    ) -> Result<FrameOutcome, OpenFxHostError> {
        let starting_sequence = self.sequence;
        self.settled_late_sequence = None;
        self.interaction_frame = None;
        let purpose = action.wire_purpose();
        let RenderObservation { owner: services, gui, probe } = observation;
        self.feedback = None;
        let native_deadline = Instant::now() + DEADLINE;
        let mut budget =
            question_budget::QuestionExecutionBudget::new(native_deadline, owner_deadline);
        let deadline = budget
            .deadline()
            .ok_or_else(|| unavailable("new native work has no active budget"))?;
        let resolved_input = services.resolves_input();
        let mut owner_checkpoint =
            || services.observe(OpenFxRenderObservation::Checkpoint).map(|_| ());
        let phase = probe.start();
        let admission = (|| {
            self.process.check(&mut owner_checkpoint, deadline)?;
            purpose.admit_transport(
                self.viewport.is_some(),
                matches!(frame.input, Some(EffectFloatImageInput::Viewport(_))),
            )?;
            if frame.extent.width() != self.width
                || frame.extent.height() != self.height
                || frame.format != self.input_format
            {
                return Err(invalid("frame extent differs from the native session"));
            }
            validate_native_sampling(self.width, self.height, frame.sampling)?;
            self.context.validate_host_bindings(parameters)?;
            if self.input_layout.ports().is_some() != frame.named_ranges.is_some()
                || (frame.named_ranges.is_some() && !frame.sources.is_empty())
            {
                return Err(invalid(
                    "named input bindings differ from the prepared context",
                ));
            }
            if let Some(ranges) = frame.named_ranges {
                if ranges.len() != self.input_layout.input_count() {
                    return Err(invalid(
                        "named ranges differ from immutable connection layout",
                    ));
                }
                named_inputs::validate_ranges(ranges, timing.frame)?;
            }
            match (self.context, frame.input) {
                (
                    OpenFxContext::Filter | OpenFxContext::Retimer,
                    Some(EffectFloatImageInput::Viewport(input)),
                ) => {
                    if input.extent() != frame.extent
                        || input.format() != frame.format
                        || input.sampling() != frame.sampling
                    {
                        return Err(invalid(
                            "actual source image differs from the frame request",
                        ));
                    }
                    validate_render_request(timing, parameters, input.view(), &mut || {
                        self.process.check(&mut owner_checkpoint, deadline)
                    })
                }
                (
                    OpenFxContext::Filter | OpenFxContext::Retimer,
                    Some(
                        image @ (EffectFloatImageInput::Complete(_)
                        | EffectFloatImageInput::Layout(_)),
                    ),
                ) => {
                    if matches!(image, EffectFloatImageInput::Layout(_))
                        && (purpose != FramePurpose::OutputDomain
                            || (image.layout().raster().is_some() && !resolved_input))
                    {
                        return Err(source_input::delivery_error(
                            "layout-only current Source requires a query and its original image service",
                        ));
                    }
                    if image.layout().format() != frame.format
                        || image.layout().sampling() != frame.sampling
                    {
                        return Err(invalid("complete current Source representation differs"));
                    }
                    validate_timing(timing)?;
                    validate_parameters(parameters)?;
                    current_source::validate(image, timing, self.height)?;
                    if let Some(input) = image.frame() {
                        validate_render_request(timing, parameters, input, &mut || {
                            self.process.check(&mut owner_checkpoint, deadline)
                        })?;
                    }
                    self.process.check(&mut owner_checkpoint, deadline)
                }
                (
                    OpenFxContext::Generator | OpenFxContext::Transition | OpenFxContext::General,
                    None,
                ) => {
                    validate_timing(timing)?;
                    validate_parameters(parameters)?;
                    self.process.check(&mut owner_checkpoint, deadline)
                }
                _ => Err(invalid(
                    "frame input role differs from the selected native context",
                )),
            }
        })();
        probe.finish(OpenFxRenderPhase::InputAdmission, phase);
        if let Err(error) = admission {
            // Invalid authored inputs have not changed the native session.
            if matches!(
                error,
                OpenFxHostError::Canceled | OpenFxHostError::DeadlineExceeded
            ) {
                self.retire_after_frame_error(
                    &error,
                    owner_deadline,
                    starting_sequence,
                    services.stop_reason(),
                    "render admission",
                );
            }
            // No request or native action has been submitted. Do not describe
            // an authored support rejection as interrupted plugin execution.
            return Err(match error {
                OpenFxHostError::InputFailed(error) => OpenFxHostError::PreflightInputFailed(error),
                error => error,
            });
        }
        let phase = probe.start();
        let allocation = {
            let mut checkpoint = || self.process.check(&mut owner_checkpoint, deadline);
            if purpose == FramePurpose::Pixels {
                NativeOutputAllocation::acquire(frame.extent, &mut checkpoint, reserve).map(Some)
            } else {
                Ok(None)
            }
        };
        probe.finish(OpenFxRenderPhase::OutputAllocation, phase);
        let output_owner = match allocation {
            Ok(owner) => owner,
            Err(error @ OpenFxHostError::HostResourceRefused(_)) => return Err(error),
            Err(error) => {
                self.retire_after_frame_error(
                    &error,
                    owner_deadline,
                    starting_sequence,
                    services.stop_reason(),
                    "render output allocation",
                );
                return Err(error);
            }
        };
        let complete_source = match frame.input {
            Some(
                image @ (EffectFloatImageInput::Complete(_) | EffectFloatImageInput::Layout(_)),
            ) => Some(image),
            _ => None,
        };
        // The authoritative entering raster remains borrowed through this
        // invocation. A regional output may never ask for current pixels.
        let defer_current = resolved_input
            && matches!(purpose, FramePurpose::Image(ImageCoverage::PixelBounds(_)))
            && complete_source.is_some_and(|image| image.frame().is_some());
        let has_source_service = resolved_input
            || frame.input.and_then(|input| input.frame()).is_some()
            || !frame.sources.is_empty();
        let bytes_update = parameter_bytes::Update::plan(
            parameters,
            &self.confirmed_bytes,
            self.parameter_bytes_support,
        )?;
        let parametric_curve_bytes = super::parametric::temporal_storage(parameters)?;
        let resulting_curve_storage = bytes_update
            .resulting_curve_storage()
            .checked_add(parametric_curve_bytes)
            .ok_or_else(|| invalid("native curve retention overflows"))?;
        // Keep the attachment in the invocation's shared working admission
        // while source callbacks, output writes and native staging overlap.
        let parameter_transfer_bytes = bytes_update
            .transient_bytes()?
            .checked_add(parametric_curve_bytes)
            .ok_or_else(|| invalid("native curve replacement overflows"))?;
        let input_metadata_bytes = (if has_source_service {
            source_input::storage_bytes_for_inputs(
                self.input_layout.input_count().max(1),
                source_input::images_per_clip(self.backend),
            )
        } else {
            0
        })
        .checked_add(if complete_source.is_some() {
            current_source::storage_bytes()
        } else {
            0
        })
        .and_then(|bytes| bytes.checked_add(parameter_transfer_bytes))
        .ok_or_else(|| invalid("native input metadata or parameter transfer overflows"))?;
        let metadata_admission = (|| {
            if input_metadata_bytes != 0
                && !services
                    .acquire_parameter_curves(resulting_curve_storage, input_metadata_bytes)?
            {
                return Err(source_frames::refusal(input_metadata_bytes));
            }
            self.process.check(
                &mut || services.observe(OpenFxRenderObservation::Checkpoint).map(|_| ()),
                deadline,
            )?;
            if !frame.sources.is_empty()
                || has_source_service
                || complete_source.is_some_and(|v| v.frame().is_some())
                || bytes_update.has_file()
            {
                let slots = (if has_source_service {
                    source_input::images_per_clip(self.backend) * self.input_layout.input_count()
                        + self.input_layout.named_input_count()
                } else {
                    usize::from(!frame.sources.is_empty())
                }) + usize::from(complete_source.is_some_and(|v| v.frame().is_some()))
                    + usize::from(bytes_update.has_file());
                self.pending_inputs.try_reserve_exact(slots).map_err(|_| {
                    source_frames::refusal(
                        std::mem::size_of::<source_frames::DeliveryBacking>() * slots,
                    )
                })?;
                if self.pending_inputs.capacity() > slots {
                    return Err(source_frames::refusal(
                        std::mem::size_of::<source_frames::DeliveryBacking>()
                            * self.pending_inputs.capacity(),
                    ));
                }
            }
            bytes_update.stage(
                #[cfg(target_os = "macos")]
                self.source_transfer.as_mut(),
                &mut || {
                    self.process.check(
                        &mut || services.observe(OpenFxRenderObservation::Checkpoint).map(|_| ()),
                        deadline,
                    )
                },
            )
        })();
        let parameter_bytes = match metadata_admission {
            Ok(delivery) => delivery,
            Err(error) => {
                self.pending_inputs = Vec::new();
                if matches!(
                    error,
                    OpenFxHostError::Canceled | OpenFxHostError::DeadlineExceeded
                ) {
                    self.retire_after_frame_error(
                        &error,
                        owner_deadline,
                        starting_sequence,
                        services.stop_reason(),
                        "input metadata admission",
                    );
                }
                return Err(error);
            }
        };
        let source_staging = (!frame.sources.is_empty()).then(|| probe.start());
        let delivery = source_frames::Delivery::acquire_serviced(
            frame.sources,
            timing,
            frame.sampling,
            frame.format,
            services.image_scratch(),
            #[cfg(target_os = "macos")]
            self.source_transfer.as_mut(),
            &mut |request| match request {
                source_frames::DeliveryService::Checkpoint => self
                    .process
                    .check(
                        &mut || services.observe(OpenFxRenderObservation::Checkpoint).map(|_| ()),
                        deadline,
                    )
                    .map(|()| true),
                source_frames::DeliveryService::Memory(bytes) => services.acquire_memory(
                    bytes
                        .checked_add(input_metadata_bytes)
                        .ok_or_else(|| invalid("input grant overflows"))?,
                ),
                source_frames::DeliveryService::ReusableMemory(bytes) => services
                    .acquire_reusable_source(
                        bytes,
                        bytes
                            .checked_add(input_metadata_bytes)
                            .ok_or_else(|| invalid("input grant overflows"))?,
                    ),
            },
        );
        if let Some(start) = source_staging {
            probe.finish(OpenFxRenderPhase::SourceStaging, start);
        }
        let delivery = match delivery {
            Ok(delivery) => delivery,
            Err(error) => {
                self.pending_inputs = Vec::new();
                if matches!(
                    error,
                    OpenFxHostError::Canceled | OpenFxHostError::DeadlineExceeded
                ) {
                    self.retire_after_frame_error(
                        &error,
                        owner_deadline,
                        starting_sequence,
                        services.stop_reason(),
                        "Source admission",
                    );
                }
                return Err(error);
            }
        };
        let history_bytes =
            delivery.as_ref().map_or(0, source_frames::Delivery::transient_backing_bytes);
        #[cfg(test)]
        let current_source_staging =
            (complete_source.is_some() || frame.named_ranges.is_some()).then(|| probe.start());
        let named_sources = (|| {
            if let Some(image) = complete_source {
                let packet = named_inputs::reserve_packet(1)?;
                let mut inputs = named_inputs::prepared_vec(1)?;
                let (prepared, deferred) = current_source::prepare(
                    image,
                    timing,
                    self.height,
                    input_metadata_bytes
                        .checked_add(history_bytes)
                        .ok_or_else(|| invalid("current Source backing overflows"))?,
                    services,
                    deadline,
                    defer_current,
                    #[cfg(target_os = "macos")]
                    self.source_transfer.as_mut(),
                )?;
                if prepared
                    .delivery
                    .as_ref()
                    .is_some_and(|delivery| delivery.transient_backing_bytes() == 0)
                {
                    probe.event(ProbeEvent::CurrentSourceBackingReused);
                }
                inputs.push(prepared);
                return Ok(Some(StagedCurrentInputs { inputs, packet, deferred }));
            }
            let Some(ranges) = frame.named_ranges else {
                return Ok(None);
            };
            if !ranges.is_empty() && !services.resolves_input() {
                return Err(source_input::delivery_error(
                    "named invocation has no original source owner",
                ));
            }
            // Reserve transport cells while refusal can retain the current
            // native owner. render_inner advances its serial and may retire it;
            // no fallible metadata allocation belongs beyond that boundary.
            let packet = named_inputs::reserve_packet(ranges.len())?;
            let ports = self
                .input_layout
                .ports()
                .ok_or_else(|| invalid("named ranges have no prepared ports"))?;
            named_inputs::prepare_current(
                (ranges, ports),
                timing,
                frame.sampling,
                frame.format,
                input_metadata_bytes,
                services,
                deadline,
                #[cfg(target_os = "macos")]
                self.source_transfer.as_mut(),
            )
            .map(|inputs| Some(StagedCurrentInputs { inputs, packet, deferred: None }))
        })();
        #[cfg(test)]
        if let Some(start) = current_source_staging {
            probe.finish(OpenFxRenderPhase::SourceStaging, start);
        }
        let named_sources = match named_sources {
            Ok(inputs) => inputs,
            Err(error) => {
                self.pending_inputs = Vec::new();
                if matches!(
                    error,
                    OpenFxHostError::Canceled | OpenFxHostError::DeadlineExceeded
                ) {
                    self.retire_after_frame_error(
                        &error,
                        owner_deadline,
                        starting_sequence,
                        services.stop_reason(),
                        "named input admission",
                    );
                }
                return Err(error);
            }
        };
        let result = self.render_inner(
            timing,
            parameters,
            frame,
            RenderObservation { owner: services, gui, probe },
            &mut budget,
            output_owner,
            delivery,
            named_sources,
            input_metadata_bytes,
            action,
            parameter_bytes,
            parametric_curve_bytes,
        );
        if let Err(error) = &result
            && self.stopped_retirement.is_none()
            && (self.process.pending_output.is_some()
                || !matches!(
                    error,
                    OpenFxHostError::UserBlocked(_)
                        | OpenFxHostError::PreflightBudgetRefused { .. }
                        | OpenFxHostError::PreflightResourceRefused { .. }
                ))
        {
            self.retire_after_frame_error(
                error,
                owner_deadline,
                starting_sequence,
                services.stop_reason(),
                "render",
            );
        }
        if self.process.state == ProcessState::Settled {
            self.pending_inputs = Vec::new();
            self.process.pending_output = None;
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn render_inner(
        &mut self,
        timing: &OpenFxRenderTiming,
        parameters: &BTreeMap<String, OpenFxParameterBinding>,
        frame: FrameRequest<'_>,
        observation: RenderObservation<'_, impl ParentProbe>,
        budget: &mut question_budget::QuestionExecutionBudget,
        mut output_owner: Option<NativeOutputAllocation>,
        sources: Option<source_frames::Delivery>,
        named_sources: Option<StagedCurrentInputs<'_>>,
        input_metadata_bytes: usize,
        action: FrameAction,
        parameter_bytes: Option<parameter_bytes::Delivery>,
        parametric_curve_bytes: usize,
    ) -> Result<FrameOutcome, OpenFxHostError> {
        let purpose = action.wire_purpose();
        let RenderObservation { owner: services, gui, probe } = observation;
        let meter_suite_memory = services.meters_suite_memory();
        let may_reuse_completed =
            !gui.is_open() && !gui.is_user_edited() && self.next_viewer_edit_sequence.is_none();
        let deadline = budget
            .deadline()
            .ok_or_else(|| unavailable("unsubmitted native work has no active budget"))?;
        self.process.check(
            &mut || services.observe(OpenFxRenderObservation::Checkpoint).map(|_| ()),
            deadline,
        )?;
        let phase = probe.start();
        let matches = self.process.binary_matches(services.binary_reference().as_deref(), |_| {
            check_owner(
                &mut || services.observe(OpenFxRenderObservation::Checkpoint).map(|_| ()),
                deadline,
            )
        });
        probe.finish(OpenFxRenderPhase::IdentityBefore, phase);
        if !matches? {
            return Err(invalid("OpenFX binary changed before render"));
        }
        let sequence = self
            .sequence
            .checked_add(1)
            .ok_or_else(|| unavailable("native session sequence exhausted"))?;
        let mut copy_checkpoint = || {
            check_owner(
                &mut || services.observe(OpenFxRenderObservation::Checkpoint).map(|_| ()),
                deadline,
            )
        };
        let phase = probe.start();
        let copied = if let Some(EffectFloatImageInput::Viewport(input)) = frame.input {
            copy_native_input(
                &mut self.viewport.as_mut().expect("admitted viewport input").mapping
                    [..self.frame_bytes],
                input.pixels(),
                &mut copy_checkpoint,
            )
        } else {
            Ok(())
        };
        probe.finish(OpenFxRenderPhase::InputCopy, phase);
        copied?;
        probe.event(ProbeEvent::InputCopied(
            if matches!(frame.input, Some(EffectFloatImageInput::Viewport(_))) {
                self.frame_bytes
            } else {
                0
            },
        ));
        let phase = probe.start();
        let primary_input_bytes = if matches!(frame.input, Some(EffectFloatImageInput::Viewport(_)))
        {
            self.frame_bytes
        } else {
            0
        };
        let mut source_bytes =
            sources.as_ref().map_or(0, source_frames::Delivery::transient_backing_bytes);
        let source_count = sources.as_ref().map_or(0, |delivery| delivery.manifest.count());
        // Explicit named inputs exclude history. In a Filter, the worker
        // opens the history manifest before the current Source manifest.
        let expected_curve_storage = parameter_bytes
            .as_ref()
            .map_or(0, |delivery| delivery.resulting_curve_storage)
            .checked_add(parametric_curve_bytes)
            .ok_or_else(|| invalid("native curve retention overflows"))?;
        let parameter_bytes = parameter_bytes
            .map(|delivery| {
                delivery.publish(
                    #[cfg(target_os = "macos")]
                    self.source_transfer.as_ref(),
                    &mut self.pending_inputs,
                )
            })
            .transpose()?;
        let sources = sources
            .map(|delivery| {
                delivery.publish(
                    #[cfg(target_os = "macos")]
                    self.source_transfer.as_ref(),
                    &mut self.pending_inputs,
                )
            })
            .transpose()?;
        let (named_inputs, deferred_current) =
            if let Some(StagedCurrentInputs { inputs, packet: mut values, deferred }) =
                named_sources
            {
                for input in inputs {
                    let images = input
                        .delivery
                        .map(|delivery| {
                            source_bytes = source_bytes
                                .checked_add(delivery.transient_backing_bytes())
                                .ok_or_else(|| {
                                    source_input::delivery_error("named input storage overflows")
                                })?;
                            #[cfg(target_os = "windows")]
                            let delivery = {
                                // Avoid transferring a handle for work already stopped.
                                // After duplication, only the child can close its copy.
                                copy_checkpoint()?;
                                delivery.duplicate_for_worker(&self.process.child)?
                            };
                            delivery.publish(
                                #[cfg(target_os = "macos")]
                                self.source_transfer.as_ref(),
                                &mut self.pending_inputs,
                            )
                        })
                        .transpose()?;
                    values.push(named_inputs::DeliveredInput {
                        clip: input.clip,
                        range: input.range,
                        alpha: input.format.alpha(),
                        sampling: input.sampling,
                        current: input.current,
                        images,
                    });
                }
                (Some(values.into_boxed_slice()), deferred)
            } else {
                (None, None)
            };
        let borrowed_current = match (deferred_current, frame.input) {
            (Some(source), _) => Some(source),
            (None, Some(input)) if input.frame().is_some() => {
                current_source::describe(input, timing, self.height)?.1
            }
            _ => None,
        };
        let request = Request::Render {
            purpose,
            owner: self.owner,
            sequence,
            gui_open: gui.is_open(),
            interactive_render: gui.is_user_edited(),
            question_work: gui.allows_question(),
            callback_workers: services.callback_workers().unwrap_or(self.callback_capacity),
            timing: timing.clone(),
            sampling: frame.sampling,
            parameters: parameters
                .iter()
                .filter(|(_, value)| !matches!(value.value, OpenFxParameterValue::Bytes(_)))
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect(),
            parameter_bytes,
            viewer_edit_sequence: self.next_viewer_edit_sequence,
            diagnostic: probe.measure_child(),
            sources,
            named_inputs,
            resolve_input: services.resolves_input(),
            meter_suite_memory,
        };
        #[cfg(test)]
        probe.event(ProbeEvent::RequestStaged(self.pending_inputs.len()));
        let mut progress = PacketWriteProgress::Unstarted;
        let submission = self.request_writer.write(
            &mut self.control,
            &request,
            deadline,
            &mut || {
                self.process.check(
                    &mut || services.observe(OpenFxRenderObservation::Checkpoint).map(|_| ()),
                    deadline,
                )
            },
            &mut progress,
        );
        if progress == PacketWriteProgress::Unstarted {
            // A Windows handle already belongs to the child before the first
            // control byte. Keep its backing until retirement even if the
            // worker never received the number it needs to close that handle.
            #[cfg(target_os = "windows")]
            let transferred = matches!(&request, Request::Render { named_inputs: Some(inputs), .. }
                if inputs.iter().any(|input| input.images.as_ref()
                    .is_some_and(|image| image.read_handle().is_some())));
            #[cfg(not(target_os = "windows"))]
            let transferred = false;
            if !transferred {
                self.pending_inputs
                    .retain(source_frames::DeliveryBacking::transferred_out_of_band);
            }
        } else {
            // A partial control packet also consumes the native serial and
            // requires retirement with all of its original backing.
            if let Request::Render { parameter_bytes: Some(bytes), .. } = &request {
                bytes.invalidate_confirmations(&mut self.confirmed_bytes);
            }
            self.sequence = sequence;
            self.next_viewer_edit_sequence = None;
            probe.event(ProbeEvent::Sequence(sequence));
        }
        probe.finish(OpenFxRenderPhase::RequestSubmission, phase);
        let submitted = progress == PacketWriteProgress::Complete;
        if submitted {
            probe.event(ProbeEvent::RequestCommitted);
        }
        let initial_stop = match submission {
            Ok(()) => None,
            Err(error @ (OpenFxHostError::Canceled | OpenFxHostError::DeadlineExceeded))
                if submitted =>
            {
                Some(error)
            }
            Err(error) => return Err(error), // Partial packet can only be retired.
        };
        let phase = probe.start();
        let mut memory_admission = None;
        let mut suite_grant = self.retained_suite_memory_bytes();
        let mut target_refusal = None;
        let response = self.await_render(
            RenderObservation { owner: services, gui, probe },
            budget,
            initial_stop,
            ExchangeInputs {
                timing,
                sampling: frame.sampling,
                initial_source_count: source_count,
                action,
                named_inputs: match &request {
                    Request::Render { named_inputs, .. } => named_inputs.as_deref(),
                    _ => None,
                },
                borrowed_current,
                borrowed_history: frame.sources,
            },
            RenderResources {
                held_input_bytes: &mut source_bytes,
                input_metadata_bytes,
                memory_admission: &mut memory_admission,
                suite_grant: &mut suite_grant,
                target_refusal: &mut target_refusal,
                output_owner: output_owner.as_mut(),
            },
        );

        probe.finish(OpenFxRenderPhase::AwaitCompletion, phase);
        let response = response?;
        let settled = self.release_settled_frame_backing(&response, true);
        let returned_output = if matches!(response, Response::ImageRendered { .. }) {
            if !settled {
                return Err(unavailable(
                    "native completion did not return the admitted output",
                ));
            }
            self.process.pending_output.take()
        } else {
            None
        };
        let deadline = budget
            .deadline()
            .ok_or_else(|| unavailable("native completed with an unreleased human wait"))?;
        let phase = probe.start();
        let reference = services.binary_reference();
        let mut checkpoint = |process: &mut ProcessOwner| {
            process.check(
                &mut || services.observe(OpenFxRenderObservation::Checkpoint).map(|_| ()),
                deadline,
            )
        };
        let mut memory_refused = None;
        let mut full_spec = None;
        let mut frame_overlay = super::overlay::OverlayContent::None;
        let full_refused = matches!(&response, Response::ImageRefused { .. });
        let (alpha, domain, snapshot, worker_residency) = match response {
            Response::ImageRendered {
                sequence,
                spec,
                overlay_content,
                feedback,
                worker_residency,
                diagnostic,
            } if purpose.image_coverage().is_some()
                && sequence == self.sequence
                && !feedback.is_blocked()
                && !memory_admission.is_some_and(|v| !v.granted) =>
            {
                purpose.image_coverage().expect("image terminal guard").validate_spec(spec)?;
                if spec.sampling() != frame.sampling
                    || (spec.is_empty() == returned_output.is_some())
                {
                    return Err(unavailable("complete image lost its admitted target/grid"));
                }
                admit_child_diagnostic(
                    diagnostic,
                    self.owner,
                    self.sequence,
                    &feedback,
                    Some(spec.alpha()),
                    primary_input_bytes,
                    probe,
                )?;
                full_spec = Some(spec);
                frame_overlay = overlay_content;
                (Some(spec.alpha()), None, feedback, worker_residency)
            }
            Response::OutputDomain {
                sequence,
                domain,
                feedback,
                worker_residency,
                diagnostic,
            } if purpose == FramePurpose::OutputDomain
                && sequence == self.sequence
                && !feedback.is_blocked()
                && !memory_admission.is_some_and(|value: MemoryAdmission| !value.granted) =>
            {
                domain.validate()?;
                if domain.sampling() != frame.sampling {
                    return Err(unavailable(
                        "output domain changed its original sampling grid",
                    ));
                }
                admit_child_diagnostic(
                    diagnostic,
                    self.owner,
                    self.sequence,
                    &feedback,
                    Some(domain.alpha()),
                    primary_input_bytes,
                    probe,
                )?;
                (
                    Some(domain.alpha()),
                    Some(domain),
                    feedback,
                    worker_residency,
                )
            }
            Response::Rendered {
                sequence,
                alpha,
                overlay_content,
                feedback,
                worker_residency,
                diagnostic,
            } if purpose == FramePurpose::Pixels
                && sequence == self.sequence
                && matches!(
                    alpha,
                    mondrian_core::ColorFrameAlpha::StraightFloat
                        | mondrian_core::ColorFrameAlpha::PremultipliedFloat
                        | mondrian_core::ColorFrameAlpha::Opaque
                )
                && !feedback.is_blocked()
                && !memory_admission.is_some_and(|value: MemoryAdmission| !value.granted) =>
            {
                admit_child_diagnostic(
                    diagnostic,
                    self.owner,
                    self.sequence,
                    &feedback,
                    Some(alpha),
                    primary_input_bytes,
                    probe,
                )?;
                frame_overlay = overlay_content;
                (Some(alpha), None, feedback, worker_residency)
            }
            Response::UserBlocked { sequence, feedback, worker_residency, diagnostic }
                if sequence == self.sequence && feedback.is_blocked() =>
            {
                admit_child_diagnostic(
                    diagnostic,
                    self.owner,
                    self.sequence,
                    &feedback,
                    None,
                    primary_input_bytes,
                    probe,
                )?;
                (None, None, feedback, worker_residency)
            }
            Response::PreflightBudgetRefused {
                sequence,
                required_bytes,
                feedback,
                worker_residency,
                diagnostic,
            }
            | Response::ImageRefused {
                sequence,
                native_target_bytes: required_bytes,
                feedback,
                worker_residency,
                diagnostic,
            } if sequence == self.sequence
                && full_refused == (purpose.image_coverage().is_some())
                && !feedback.is_blocked()
                && memory_admission.is_some_and(|value| {
                    !value.granted
                        && value.staging_bytes == 0
                        && value.native_required_bytes == required_bytes
                }) =>
            {
                admit_child_diagnostic(
                    diagnostic,
                    self.owner,
                    self.sequence,
                    &feedback,
                    None,
                    primary_input_bytes,
                    probe,
                )?;
                memory_refused = memory_admission.map(|admission| admission.working_bytes);
                (None, None, feedback, worker_residency)
            }
            Response::Rejected { sequence, status } if sequence == self.sequence => {
                if status == super::OUTPUT_GROWTH_REFUSED {
                    let denied = memory_admission
                        .filter(|v| !v.granted && v.staging_bytes != 0)
                        .ok_or_else(|| {
                            unavailable("Output growth refusal lost its exact allocation request")
                        })?;
                    return Err(OpenFxHostError::OutputGrowthRefused {
                        required_bytes: denied.working_bytes,
                    });
                }
                if status == INCONSISTENT_RENDER_SAFETY {
                    return Err(OpenFxHostError::InconsistentRenderSafety(
                        self.plugin_identifier.clone(),
                    ));
                }
                return Err(self.backend.render_rejection(status));
            }
            _ => {
                return Err(unavailable(
                    "native session response sequence/disposition does not match",
                ))
            }
        };
        checkpoint(&mut self.process)?;
        probe.finish(OpenFxRenderPhase::FeedbackAdmission, phase);
        let phase = probe.start();
        let matches = self.process.binary_matches(reference.as_deref(), &mut checkpoint);
        drop(reference);
        probe.finish(OpenFxRenderPhase::IdentityAfter, phase);
        if !matches? {
            return Err(invalid("OpenFX binary changed during render"));
        }
        let phase = probe.start();
        let device_bytes_match = if full_spec.is_some_and(|spec| !spec.is_empty()) {
            worker_residency.device_bytes
                == memory_admission.map_or(0, |grant| grant.retained_device_bytes)
        } else {
            worker_residency.device_bytes == 0
                || worker_residency.device_bytes == self.worker_residency.device_bytes
        };
        if !device_bytes_match
            || worker_residency.suite_memory_bytes.is_some() != meter_suite_memory
            || worker_residency.suite_memory_bytes.unwrap_or(0) > suite_grant
            || worker_residency.native_bytes
                > Self::parameter_bytes_peak(self.parameter_bytes_support)
            || worker_residency.curve_bytes != expected_curve_storage
            || self.native_owner.is_some_and(|owner| owner != snapshot.native_owner())
            || snapshot.invocation()
                != self
                    .last_invocation
                    .checked_add(1)
                    .ok_or_else(|| unavailable("native Render invocation exhausted"))?
            || snapshot.invocation() <= self.last_invocation
            || snapshot.persistent_revision() < self.persistent_revision
            || snapshot
                .progress()
                .is_some_and(|progress| progress.generation() < self.progress_generation)
        {
            return Err(unavailable(
                "native feedback owner or revision does not match",
            ));
        }
        self.native_owner = Some(snapshot.native_owner());
        self.last_invocation = snapshot.invocation();
        self.worker_residency = worker_residency;
        // A request refused before submission cannot retire a worker's
        // installed curve or lose its original confirmation.
        self.confirmed_bytes.forget_inactive_curves(parameters);
        if let Request::Render { parameter_bytes: Some(bytes), .. } = &request {
            bytes.confirm(&mut self.confirmed_bytes, alpha.is_some());
        }
        self.persistent_revision = snapshot.persistent_revision();
        if let Some(progress) = snapshot.progress() {
            self.progress_generation = progress.generation();
        }
        // Log is a diagnostic contract, not a user popup or frame-delivery
        // claim. Both Viewer and export share this exact trusted supervisor.
        // The response's work, owner/revision and binary checks above have
        // completed before any unmodified plugin text reaches product tracing.
        publish_native_log_notices(self.owner, self.process_id, &snapshot);
        let feedback = mondrian_effects::EffectProcessorFeedback {
            owner: self.owner,
            origin: mondrian_effects::EffectProcessorExecutionOrigin::SupervisedChild {
                process_id: self.process_id,
            },
            snapshot,
        };
        if let Some(required_bytes) = memory_refused {
            if let Some(refusal) = target_refusal {
                return Err(OpenFxHostError::PreflightResourceRefused {
                    refusal,
                    feedback: Box::new(feedback),
                });
            }
            probe.finish(OpenFxRenderPhase::FeedbackAdmission, phase);
            return Err(OpenFxHostError::PreflightBudgetRefused {
                required_bytes,
                feedback: Box::new(feedback),
            });
        }
        let Some(alpha) = alpha else {
            probe.finish(OpenFxRenderPhase::FeedbackAdmission, phase);
            return Err(OpenFxHostError::UserBlocked(Box::new(feedback)));
        };
        probe.finish(OpenFxRenderPhase::FeedbackAdmission, phase);
        let (outcome, interaction_frame) = if let Some(spec) = full_spec {
            let format = frame.format.with_alpha(spec.alpha());
            let outcome = if let Some(pending) = returned_output {
                pending.finish(
                    spec,
                    self.height,
                    format,
                    &mut || checkpoint(&mut self.process),
                    probe,
                )?
            } else {
                output_image::OpenFxImageDelivery::Raster(output_image::empty(spec, format)?)
            };
            // A native surface is eligible for interaction only once the
            // renderer admits it and Preview presents that exact invocation.
            let awaits_presentation =
                !matches!(&outcome, output_image::OpenFxImageDelivery::Raster(_));
            (
                Ok(FrameOutcome::Image(outcome)),
                (!spec.is_empty()).then_some(awaits_presentation),
            )
        } else if let Some(domain) = domain {
            let outcome = if action == FrameAction::ImageLayout {
                OpenFxImageLayout::from_domain(domain, self.height, frame.format)
                    .map(FrameOutcome::ImageLayout)
            } else {
                Ok(FrameOutcome::OutputDomain(domain))
            };
            (outcome, None)
        } else {
            probe.event(ProbeEvent::OutputAlpha(alpha));
            let format = frame.format.with_alpha(alpha);
            let input_bytes = if self.context.has_source() {
                self.frame_bytes
            } else {
                0
            };
            let output = materialize_native_output_profiled(
                &self.viewport.as_ref().expect("admitted viewport output").mapping[input_bytes..],
                output_owner
                    .ok_or_else(|| unavailable("native pixels have no admitted output owner"))?,
                RGBA_FLOAT_OUTPUT,
                format,
                frame.sampling,
                &mut || checkpoint(&mut self.process),
                probe,
            )?;
            (Ok(FrameOutcome::Pixels(output)), Some(false))
        };
        // The original authenticated terminal and output admission both
        // succeeded. Only this boundary can prove the advanced serial is idle
        // after a frame stop. The caller still owns frame publication.
        let phase = probe.start();
        let publication = checkpoint(&mut self.process);
        probe.finish(OpenFxRenderPhase::FinalPublication, phase);
        let stopped_frame = match &publication {
            Err(OpenFxHostError::DeadlineExceeded) => true,
            Err(OpenFxHostError::Canceled) => {
                services.stop_reason() == Some(EffectProcessorStopReason::FrameReplaced)
            }
            _ => false,
        };
        if may_reuse_completed && outcome.is_ok() && stopped_frame {
            self.settled_late_sequence = Some(self.sequence);
        }
        publication?;
        let outcome = outcome?;
        self.feedback = Some(feedback);
        if let Some(awaiting_presentation) = interaction_frame {
            self.retain_interaction_frame(frame.sampling, awaiting_presentation, frame_overlay);
        }
        Ok(outcome)
    }

    /// Consume the exact feedback accompanying the last accepted output.
    pub fn take_feedback(&mut self) -> Option<mondrian_effects::EffectProcessorFeedback> {
        self.feedback.take()
    }

    /// Close the SDK actions under the control deadline. Wait for final module
    /// release and zero child exit within the separate retirement deadline.
    /// Cleanup failures retain a non-reusable owner for retry.
    pub fn shutdown(&mut self) -> Result<(), OpenFxHostError> {
        match self.process.state {
            ProcessState::Settled => return Ok(()),
            ProcessState::Retiring => {
                if let Some(StoppedRenderRetirement {
                    deadline,
                    phase: StoppedRenderPhase::ActionsClosed { .. },
                    ..
                }) = self.stopped_retirement.take()
                {
                    let mut exit_queries = self.process.close_trace.exit_query_probe();
                    let graceful = self.wait_for_closed_exit(deadline, &mut exit_queries);
                    self.process.close_trace.publish_exit_queries(exit_queries);
                    if let Err(error) = graceful {
                        self.process.terminate_reported("canceled render");
                        return Err(error);
                    }
                    return Ok(());
                }
                return self.process.terminate();
            }
            ProcessState::Running => {}
        }
        let control_deadline = Instant::now() + RETIRE;
        self.process.close_trace.record(close_observation::Stage::ParentBegin, 0);
        let mut exit_queries = self.process.close_trace.exit_query_probe();
        let graceful = (|| {
            let mut checkpoint = || {
                if Instant::now() >= control_deadline {
                    return Err(OpenFxHostError::DeadlineExceeded);
                }
                Ok(())
            };
            self.process.close_trace.record(close_observation::Stage::ParentSendBegin, 0);
            let mut progress = PacketWriteProgress::Unstarted;
            let send = self.request_writer.write(
                &mut self.control,
                &Request::Shutdown {},
                control_deadline,
                &mut checkpoint,
                &mut progress,
            );
            // The existing writer sets this before its final deadline check.
            // Preserve actual complete-send evidence even if that check fails.
            if progress == PacketWriteProgress::Complete {
                self.process
                    .close_trace
                    .record(close_observation::Stage::ParentSendCommittedObserved, 0);
            }
            send?;
            // The worker may already have exited after sending Closed. Receive
            // the terminal packet before querying process liveness.
            let response = self.response_reader.receive_parent(
                &mut self.control,
                control_deadline,
                &mut checkpoint,
            )?;
            let exit_deadline =
                acknowledged_exit_deadline(response, control_deadline, Instant::now())?;
            self.process
                .close_trace
                .record(close_observation::Stage::ParentClosedObserved, 0);
            self.wait_for_closed_exit(exit_deadline, &mut exit_queries)
        })();
        self.process.close_trace.record(
            close_observation::Stage::ParentGracefulEnd,
            close_observation::result_code(&graceful),
        );
        self.process.close_trace.publish_exit_queries(exit_queries);
        self.process
            .close_trace
            .record(close_observation::Stage::ParentSettlementBegin, 0);
        let settlement = self.process.terminate();
        self.process.close_trace.record(
            close_observation::Stage::ParentSettlementEnd,
            close_observation::result_code(&settlement),
        );
        match graceful {
            Err(primary) => {
                if let Err(error) = settlement {
                    tracing::warn!(process_id = self.process.child.id(), state = ?self.process.state,
                        error = %error, "OpenFX shutdown secondary cleanup failed");
                }
                Err(primary)
            }
            Ok(()) => settlement,
        }
    }

    fn wait_for_closed_exit(
        &mut self,
        deadline: Instant,
        exit_queries: &mut close_observation::ExitQueryProbe,
    ) -> Result<(), OpenFxHostError> {
        loop {
            if let Some(observed) = observe_retirement_exit(deadline, Instant::now, || {
                #[cfg(windows)]
                {
                    retirement_wait::wait_for_exit(
                        &mut self.process.child,
                        deadline.saturating_duration_since(Instant::now()),
                        Some(&mut *exit_queries),
                    )
                }
                #[cfg(not(windows))]
                {
                    exit_queries.observe(|| self.process.child.try_wait())
                }
            })? {
                self.process.close_trace.record(
                    close_observation::Stage::ParentOsExitObserved,
                    observed.status.code().unwrap_or(-1) as u32,
                );
                self.process.confirmed_exit();
                return observed.graceful;
            }
            #[cfg(not(windows))]
            thread::sleep(
                deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(1)),
            );
        }
    }
}
impl Drop for OpenFxFilterSession {
    fn drop(&mut self) {
        if let Err(error) = self.shutdown() {
            tracing::warn!(process_id = self.process.child.id(), state = ?self.process.state,
                error = %error, "OpenFX session shutdown failed");
        }
    }
}

// The existing product subscriber writes rotated bounded JSONL and stderr,
// never the child control transport/stdout. Its ordinary filtering/backpressure
// policy applies; the native host journal is not a crash-durability guarantee.
fn publish_native_log_notices(
    owner: mondrian_core::EffectProcessorOwnerId,
    process_id: std::num::NonZeroU32,
    snapshot: &mondrian_effects::EffectProcessorFeedbackSnapshot,
) {
    for notice in snapshot.notices() {
        if notice.kind() == mondrian_effects::EffectProcessorNoticeKind::Log {
            tracing::info!(
                target: "mondrian.openfx.plugin",
                processor_owner = %owner,
                worker_process_id = process_id.get(),
                native_invocation = snapshot.invocation(),
                notice_id = notice.id(),
                plugin_message = notice.text(),
                "OpenFX plugin log"
            );
        }
    }
}

// Raw transport owns no color interpretation. The parent's admitted frame is
// immutable during this borrow; the native worker is idle until its request.
fn copy_native_input(
    destination: &mut [u8],
    pixels: &[[f32; 4]],
    checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
) -> Result<(), OpenFxHostError> {
    let source: &[u8] = bytemuck::cast_slice(pixels);
    if destination.len() != source.len() {
        return Err(invalid(
            "shared input range does not match admitted frame storage",
        ));
    }
    for (destination, source) in destination
        .chunks_mut(FRAME_TRANSFER_BYTES)
        .zip(source.chunks(FRAME_TRANSFER_BYTES))
    {
        checkpoint()?;
        destination.copy_from_slice(source);
    }
    checkpoint()
}

// One parent-owned raster acquired before a native request can advance DSP.
// It is still uninitialized storage: there is no frame/association authority
// until the matching completion fills and admits the complete signal.
#[derive(Debug)]
struct NativeOutputAllocation {
    pixels: Vec<[f32; 4]>,
    extent: mondrian_effects::EffectFrameExtent,
    count: usize,
    bytes: usize,
    page_cursor: usize,
}

fn reserve_native_output(
    pixels: &mut Vec<[f32; 4]>,
    count: usize,
) -> Result<(), std::collections::TryReserveError> {
    pixels.try_reserve_exact(count)
}

impl NativeOutputAllocation {
    fn acquire(
        extent: mondrian_effects::EffectFrameExtent,
        checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
        reserve: impl FnOnce(&mut Vec<[f32; 4]>, usize) -> Result<(), std::collections::TryReserveError>,
    ) -> Result<Self, OpenFxHostError> {
        let count = (extent.width() as usize)
            .checked_mul(extent.height() as usize)
            .ok_or_else(|| invalid("native output dimensions overflow"))?;
        let bytes = validate_frame(extent.width(), extent.height(), count)?;
        checkpoint()?;
        let mut pixels = Vec::new();
        let acquired = reserve(&mut pixels, count);
        // An owner stop observed during allocation wins over resource refusal.
        checkpoint()?;
        acquired.map_err(|_| {
            OpenFxHostError::HostResourceRefused(
                mondrian_effects::EffectProcessorHostResourceRefusal::OutputAllocation {
                    required_bytes: bytes,
                },
            )
        })?;
        if !pixels.is_empty() || pixels.capacity() < count {
            return Err(invalid(
                "native output reservation did not acquire empty complete storage",
            ));
        }
        // reserve_exact need not promise equality in the public Vec contract.
        // Observe the actual logical owner, not allocator usable-size/RSS, and
        // refuse before DSP if it exceeds the already admitted output charge.
        let capacity_bytes = pixels
            .capacity()
            .checked_mul(std::mem::size_of::<[f32; 4]>())
            .ok_or_else(|| invalid("native output capacity byte size overflows"))?;
        if capacity_bytes > bytes {
            return Err(OpenFxHostError::HostResourceRefused(
                mondrian_effects::EffectProcessorHostResourceRefusal::OutputCapacity {
                    required_bytes: capacity_bytes,
                    admitted_bytes: bytes,
                },
            ));
        }
        Ok(Self { pixels, extent, count, bytes, page_cursor: 0 })
    }

    /// Make first writes in at most one transfer chunk of already admitted
    /// private storage. The published raster still requires the normal copy.
    fn prepare_next_pages(&mut self) -> Option<usize> {
        if self.bytes < FRAME_TRANSFER_BYTES || self.page_cursor == self.bytes {
            return None;
        }
        let start = self.page_cursor;
        let end = (start + FRAME_TRANSFER_BYTES).min(self.bytes);
        let destination = self.pixels.spare_capacity_mut().as_mut_ptr().cast::<u8>();
        // The supported Windows and Linux page sizes are at least 4 KiB.
        for offset in (start..end).step_by(4096) {
            // SAFETY: acquire checked capacity for the complete raster and
            // the Vec length is still zero. This byte is in its private spare
            // capacity. No reference to a partially initialized pixel exists.
            unsafe { std::ptr::write_volatile(destination.add(offset), 0) };
        }
        self.page_cursor = end;
        Some(end - start)
    }
}

// Fill the already acquired owner only after proved native completion. Copying
// bytes into spare capacity creates no foreign f32 reference and requires no
// source alignment. The sole Effects admission remains the numeric boundary.
#[cfg(test)]
fn materialize_native_output(
    source: &[u8],
    owner: NativeOutputAllocation,
    format: mondrian_effects::EffectValueFormat,
    checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
) -> Result<EffectFloatFrame, OpenFxHostError> {
    materialize_native_output_profiled(
        source,
        owner,
        RGBA_FLOAT_OUTPUT,
        format,
        mondrian_core::ImageSampling::UNIT_SQUARE,
        checkpoint,
        &mut (),
    )
}

/// Measure the actual output allocation/materializer without executing a plugin.
///
/// This validation-only seam owns no native invocation, publication, cache or
/// resource-bank authority. Owner/sequence/child/publication fields in the report
/// remain absent; only the completed memory phases and byte counters are real.
/// The production helper below retains every storage and numeric admission rule.
#[cfg(any(test, feature = "validation"))]
pub fn diagnose_openfx_output_materialization(
    extent: mondrian_effects::EffectFrameExtent,
    format: mondrian_effects::EffectValueFormat,
    sampling: mondrian_core::ImageSampling,
    source: &[u8],
    checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    report: &mut OpenFxRenderDiagnostic,
) -> Result<EffectFloatFrame, OpenFxHostError> {
    *report = OpenFxRenderDiagnostic::default();
    let phase = report.start();
    let owner = NativeOutputAllocation::acquire(extent, checkpoint, reserve_native_output);
    report.finish(OpenFxRenderPhase::OutputAllocation, phase);
    materialize_native_output_profiled(
        source,
        owner?,
        RGBA_FLOAT_OUTPUT,
        format,
        sampling,
        checkpoint,
        report,
    )
}

#[derive(Clone, Copy)]
enum NativeOutputOrder {
    TopDown,
    BottomUp,
}

#[derive(Clone, Copy)]
struct NativeOutputLayout {
    components: OpenFxClipComponent,
    depth: NativePixelDepth,
    order: NativeOutputOrder,
}

impl NativeOutputOrder {
    /// Visit packed bytes in graph order without a flipped staging raster.
    /// Each checkpoint admits no more than one chunk's worth of pixels.
    fn visit_blocks(
        self,
        source: &[u8],
        row_bytes: usize,
        chunk_bytes: usize,
        checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
        mut visit: impl FnMut(&[u8]),
    ) -> Result<(), OpenFxHostError> {
        match self {
            Self::TopDown => {
                for block in source.chunks(chunk_bytes) {
                    checkpoint()?;
                    visit(block);
                }
            }
            Self::BottomUp if row_bytes <= chunk_bytes => {
                let group_bytes = (chunk_bytes / row_bytes) * row_bytes;
                for group in source.rchunks(group_bytes) {
                    checkpoint()?;
                    for row in group.rchunks_exact(row_bytes) {
                        visit(row);
                    }
                }
            }
            Self::BottomUp => {
                for row in source.rchunks_exact(row_bytes) {
                    for block in row.chunks(chunk_bytes) {
                        checkpoint()?;
                        visit(block);
                    }
                }
            }
        }
        Ok(())
    }
}

fn materialize_native_output_profiled(
    source: &[u8],
    owner: NativeOutputAllocation,
    NativeOutputLayout { components, depth, order }: NativeOutputLayout,
    format: mondrian_effects::EffectValueFormat,
    sampling: mondrian_core::ImageSampling,
    checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    probe: &mut impl ParentProbe,
) -> Result<EffectFloatFrame, OpenFxHostError> {
    use crate::openfx_host::OpenFxClipComponent;

    let phase = probe.start();
    let NativeOutputAllocation { mut pixels, extent, count, bytes, .. } = owner;
    let pixel_bytes = depth.pixel_bytes(components);
    if count.checked_mul(pixel_bytes) != Some(source.len()) {
        return Err(invalid(
            "shared output range does not match admitted frame storage",
        ));
    }
    checkpoint()?;
    let row_bytes = extent.width() as usize * pixel_bytes;
    if components == OpenFxClipComponent::Rgba && depth == NativePixelDepth::Float {
        debug_assert_eq!(source.len(), bytes);
        let destination = pixels.spare_capacity_mut().as_mut_ptr().cast::<u8>();
        let mut offset = 0usize;
        order.visit_blocks(
            source,
            row_bytes,
            FRAME_TRANSFER_BYTES,
            checkpoint,
            |block| {
                // SAFETY: reserve acquired at least count aligned RGBA slots, whose
                // combined byte size was checked above. These consecutive blocks cover
                // only that range. Destination is a new exclusive allocation, never
                // overlaps the borrowed shared source. Length remains zero until every
                // slot is initialized, so a cancellation drops no uninitialized value.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        block.as_ptr(),
                        destination.add(offset),
                        block.len(),
                    );
                }
                offset += block.len();
                probe.event(ProbeEvent::OutputCopied(block.len()));
            },
        )?;
        checkpoint()?;
        // SAFETY: the entire checked RGBA range is now initialized. f32 permits all
        // bit patterns; frame validation below is the numeric/association boundary.
        unsafe {
            pixels.set_len(count);
        }
    } else {
        order.visit_blocks(
            source,
            row_bytes,
            FRAME_TRANSFER_PIXELS * pixel_bytes,
            checkpoint,
            |block| {
                match depth {
                    NativePixelDepth::Float => {
                        unpack_output(block, components, f32::from_ne_bytes, &mut pixels)
                    }
                    NativePixelDepth::Byte => unpack_output(
                        block,
                        components,
                        |[value]| f32::from(value) / f32::from(u8::MAX),
                        &mut pixels,
                    ),
                    NativePixelDepth::Half => unpack_output(
                        block,
                        components,
                        |bytes| half::f16::from_bits(u16::from_ne_bytes(bytes)).to_f32(),
                        &mut pixels,
                    ),
                    NativePixelDepth::Short => unpack_output(
                        block,
                        components,
                        |bytes| f32::from(u16::from_ne_bytes(bytes)) / f32::from(u16::MAX),
                        &mut pixels,
                    ),
                }
                probe.event(ProbeEvent::OutputCopied(block.len()));
            },
        )?;
        checkpoint()?;
    }
    probe.finish(OpenFxRenderPhase::OutputCopy, phase);
    if components == OpenFxClipComponent::Rgba
        && format.alpha() == mondrian_core::ColorFrameAlpha::Opaque
    {
        // OFX ignores the stored A lane for opaque images. The sole public
        // Opaque representation owns A=1. Dispatch once for the complete frame,
        // preserve all RGB bits, and keep bounded owner checkpoints.
        let phase = probe.start();
        for block in pixels.chunks_mut(FRAME_TRANSFER_PIXELS) {
            checkpoint()?;
            let count = block.len();
            for pixel in block {
                pixel[3] = 1.0;
            }
            probe.event(ProbeEvent::OpaquePixels(count));
        }
        probe.finish(OpenFxRenderPhase::OpaqueCanonicalization, phase);
    }
    let phase = probe.start();
    let admitted =
        EffectFloatFrame::from_pixels_controlled(extent, format, sampling, pixels, &mut || {
            probe.output_admission_checkpoint(checkpoint)
        });
    probe.finish(OpenFxRenderPhase::OutputAdmission, phase);
    admitted
}

fn unpack_output<const N: usize>(
    block: &[u8],
    components: crate::openfx_host::OpenFxClipComponent,
    sample: impl Fn([u8; N]) -> f32,
    pixels: &mut Vec<[f32; 4]>,
) {
    use crate::openfx_host::OpenFxClipComponent;
    let raster = block.chunks_exact(N * components as usize);
    let read = |pixel: &[u8], lane: usize| {
        let first = lane * N;
        sample(pixel[first..first + N].try_into().expect("complete packed sample"))
    };
    let rgb = |pixel: &[u8]| [read(pixel, 0), read(pixel, 1), read(pixel, 2), 1.0];
    match components {
        OpenFxClipComponent::Rgb => pixels.extend(raster.map(rgb)),
        OpenFxClipComponent::Alpha => {
            pixels.extend(raster.map(|pixel| [0.0, 0.0, 0.0, read(pixel, 0)]))
        }
        OpenFxClipComponent::Rgba => pixels.extend(raster.map(|pixel| {
            let mut rgba = rgb(pixel);
            rgba[3] = read(pixel, 3);
            rgba
        })),
    }
}

/// The pending child keeps its original endpoint and readiness registration.
/// A wait that expires before accept leaves further admission to its owner.
struct ResidentConnectionListener {
    listener: mio::net::TcpListener,
    poll: mio::Poll,
    events: mio::Events,
}

impl ResidentConnectionListener {
    fn bind_local() -> Result<Self, OpenFxHostError> {
        let listener =
            TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).map_err(control_error)?;
        listener.set_nonblocking(true).map_err(control_error)?;
        let mut listener = mio::net::TcpListener::from_std(listener);
        let poll = mio::Poll::new().map_err(control_error)?;
        poll.registry()
            .register(&mut listener, mio::Token(0), mio::Interest::READABLE)
            .map_err(control_error)?;
        Ok(Self {
            listener,
            poll,
            events: mio::Events::with_capacity(1),
        })
    }

    fn local_addr(&self) -> Result<SocketAddr, OpenFxHostError> {
        self.listener.local_addr().map_err(control_error)
    }

    fn accept_until(
        &mut self,
        deadline: Instant,
        mut checkpoint: impl FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<TcpStream, OpenFxHostError> {
        loop {
            checkpoint()?;
            if Instant::now() >= deadline {
                return Err(OpenFxHostError::DeadlineExceeded);
            }
            match self.listener.accept() {
                Ok((stream, address)) if address.ip().is_loopback() => {
                    // Return ownership before another scheduler checkpoint.
                    // The accepted socket must survive in the startup owner.
                    let stream = TcpStream::from(stream);
                    stream.set_nonblocking(false).map_err(control_error)?;
                    return Ok(stream);
                }
                Ok(_) => {
                    return Err(unavailable("native session peer is not local"));
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    // Readiness wakes the wait. The timeout bounds how long
                    // we go without checking cancellation or child exit.
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if let Err(error) = self.poll.poll(&mut self.events, Some(remaining.min(POLL)))
                        && error.kind() != io::ErrorKind::Interrupted
                    {
                        return Err(control_error(error));
                    }
                }
                Err(error) => return Err(control_error(error)),
            }
        }
    }
}

fn configure(stream: &TcpStream, timeout: Duration) -> Result<(), OpenFxHostError> {
    stream.set_nodelay(true).map_err(control_error)?;
    stream.set_read_timeout(Some(timeout)).map_err(control_error)?;
    stream.set_write_timeout(Some(timeout)).map_err(control_error)
}
fn control_error(error: io::Error) -> OpenFxHostError {
    unavailable(format!("native session control failed: {error}"))
}
fn retry(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

fn read_exact_controlled(
    stream: &mut TcpStream,
    mut bytes: &mut [u8],
    checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
) -> Result<(), OpenFxHostError> {
    while !bytes.is_empty() {
        checkpoint()?;
        match stream.read(bytes) {
            Ok(0) => return Err(unavailable("native session control closed mid-packet")),
            Ok(count) => {
                bytes = &mut bytes[count..];
            }
            Err(error) if retry(&error) => {
                if error.kind() == io::ErrorKind::WouldBlock {
                    thread::sleep(Duration::from_millis(1));
                }
            }
            Err(error) => return Err(control_error(error)),
        }
    }
    checkpoint()
}
fn read_packet<T: DeserializeOwned>(
    stream: &mut TcpStream,
    checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
) -> Result<T, OpenFxHostError> {
    let mut header = [0; 4];
    read_exact_controlled(stream, &mut header, checkpoint)?;
    read_body(stream, header, checkpoint)
}
fn read_body<T: DeserializeOwned>(
    stream: &mut TcpStream,
    header: [u8; 4],
    checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
) -> Result<T, OpenFxHostError> {
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > MAX_WORKER_REQUEST_BYTES {
        return Err(unavailable("native session packet exceeds its bound"));
    }
    let mut bytes = vec![0; length];
    read_exact_controlled(stream, &mut bytes, checkpoint)?;
    serde_json::from_slice(&bytes)
        .map_err(|error| unavailable(format!("native session packet is malformed: {error}")))
}
fn write_packet<T: Serialize>(
    stream: &mut TcpStream,
    value: &T,
    checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
) -> Result<(), OpenFxHostError> {
    write_packet_committed(stream, value, checkpoint, &mut false)
}

fn write_packet_committed<T: Serialize>(
    stream: &mut TcpStream,
    value: &T,
    checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    committed: &mut bool,
) -> Result<(), OpenFxHostError> {
    let bytes = serde_json::to_vec(value)
        .map_err(|error| invalid(format!("native session packet encoding failed: {error}")))?;
    if bytes.is_empty() || bytes.len() > MAX_WORKER_REQUEST_BYTES {
        return Err(invalid("native session packet exceeds its bound"));
    }
    let mut packet = Vec::with_capacity(bytes.len() + 4);
    packet.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    packet.extend_from_slice(&bytes);
    let mut remaining = packet.as_slice();
    while !remaining.is_empty() {
        checkpoint()?;
        match stream.write(remaining) {
            Ok(0) => return Err(unavailable("native session control closed mid-packet")),
            Ok(count) => remaining = &remaining[count..],
            Err(error) if retry(&error) => {
                if error.kind() == io::ErrorKind::WouldBlock {
                    thread::sleep(Duration::from_millis(1));
                }
            }
            Err(error) => return Err(control_error(error)),
        }
    }
    *committed = true;
    checkpoint()
}

struct WorkerViewport {
    input: Option<memmap2::Mmap>,
    output: memmap2::MmapMut,
    _file: fs::File,
}

#[cfg(test)]
fn map_fixture_frames(
    prepare: &Prepare,
) -> Result<(usize, Option<WorkerViewport>), OpenFxHostError> {
    map_frames(
        prepare,
        #[cfg(target_os = "macos")]
        None,
    )
}

fn map_frames(
    prepare: &Prepare,
    #[cfg(target_os = "macos")] transfer: Option<&source_transfer::Receiver>,
) -> Result<(usize, Option<WorkerViewport>), OpenFxHostError> {
    let count = (prepare.width as usize)
        .checked_mul(prepare.height as usize)
        .ok_or_else(|| invalid("frame dimensions overflow"))?;
    let bytes = validate_frame(prepare.width, prepare.height, count)?;
    let Some(storage) = &prepare.viewport else {
        return Ok((bytes, None));
    };
    let file = match storage {
        ViewportStorage::File { path } => {
            let file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .map_err(control_error)?;
            if !file.metadata().map_err(control_error)?.is_file() {
                return Err(invalid("shared frame must be a regular file"));
            }
            file
        }
        ViewportStorage::FilePort { ticket } => {
            #[cfg(target_os = "macos")]
            {
                transfer
                    .ok_or_else(|| invalid("viewport fileport requires its authenticated channel"))?
                    .receive(*ticket, source_transfer::Access::ReadWrite)?
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = ticket;
                return Err(invalid("viewport fileport is unavailable on this platform"));
            }
        }
    };
    let has_input = prepare.context.has_source();
    let extent = bytes * if has_input { 2 } else { 1 };
    // Darwin rounds the shared object to VM pages. The raster ranges below
    // still use the logical frame length.
    #[cfg(target_os = "macos")]
    let extent = match storage {
        ViewportStorage::FilePort { .. } => {
            anonymous_frame::physical_extent(extent).map_err(control_error)?
        }
        ViewportStorage::File { .. } => extent,
    };
    if file.metadata().map_err(control_error)?.len() != extent as u64 {
        return Err(invalid("shared frame has an invalid size"));
    }
    // SAFETY: the parent keeps this exact file/extent and transfers exclusive
    // access through sequenced control messages. Native pointers never escape a call.
    // The parent's immutable published input is copied before each request.
    // Child Source pages are read-only; a violating native plugin is isolated
    // by the supervised process without a per-frame hash or extra raster.
    let source = if has_input {
        Some(unsafe { MmapOptions::new().len(bytes).map(&file) }.map_err(control_error)?)
    } else {
        None
    };
    // SAFETY: this validated disjoint Output range has the same sequenced owner
    // and fixed file lifetime as Source; no parent access occurs during render.
    let output = unsafe {
        MmapOptions::new()
            .offset(if has_input { bytes as u64 } else { 0 })
            .len(bytes)
            .map_mut(&file)
    }
    .map_err(control_error)?;
    Ok((
        bytes,
        Some(WorkerViewport { input: source, output, _file: file }),
    ))
}

// Admit the entire new schema before shared mapping, binary verification or
// any native initialization. There is one version, with no ownerless fallback.
fn validate_prepare_envelope(prepare: &Prepare, nonce: &str) -> Result<(), OpenFxHostError> {
    if prepare.version != VERSION || prepare.nonce != nonce || prepare.owner.0.is_nil() {
        return Err(invalid(
            "native session preparation envelope does not match",
        ));
    }
    prepare.plugin.validate()?;
    prepare.input_layout.validate(prepare.context)?;
    native_thread_resident_bytes(prepare.callback_workers)?;
    validate_session_mode(prepare.render_mode, prepare.viewer_overlay)?;
    validate_backend(prepare.backend, prepare.context, prepare.render_mode)?;
    validate_opencl_device(prepare.backend, prepare.opencl_device)
}

fn validate_opencl_device(
    backend: OpenFxRenderBackend,
    device: Option<OpenFxOpenClDevice>,
) -> Result<(), OpenFxHostError> {
    let Some(device) = device else {
        return Ok(());
    };
    let supported = match device {
        OpenFxOpenClDevice::VulkanGl(device) => {
            cfg!(any(target_os = "linux", target_os = "windows"))
                && device.device_uuid != [0; 16]
                && device.driver_uuid != [0; 16]
        }
        OpenFxOpenClDevice::Dx12(_) => cfg!(target_os = "windows"),
    };
    if !supported || backend != OpenFxRenderBackend::OpenClBuffers {
        return Err(invalid("invalid device for OpenFX OpenCL sharing"));
    }
    Ok(())
}

fn validate_backend(
    backend: OpenFxRenderBackend,
    context: OpenFxContext,
    mode: OpenFxRenderMode,
) -> Result<(), OpenFxHostError> {
    if !backend.supports_profile(context, matches!(mode, OpenFxRenderMode::Ordered(_))) {
        return Err(invalid(
            "device buffers require a supported Filter without required frame order",
        ));
    }
    Ok(())
}

fn validate_session_mode(
    mode: OpenFxRenderMode,
    viewer_overlay: OpenFxOverlayMode,
) -> Result<(), OpenFxHostError> {
    mode.validate()?;
    if viewer_overlay.allows_draw() && matches!(mode, OpenFxRenderMode::Ordered(_)) {
        return Err(invalid(
            "viewer overlay cannot interleave an ordered render range",
        ));
    }
    Ok(())
}

/// Run a resident native session before media, graphics or application startup.
pub fn run_openfx_resident_worker() -> Result<(), OpenFxHostError> {
    let mut close_trace = close_observation::Trace::default();
    let result = run_openfx_resident_worker_inner(&mut close_trace);
    // All inner locals, including its pump/curves/native/session frame mappings,
    // have dropped. This is not main, TLS/CRT, module or OS-process exit.
    close_trace.record(
        close_observation::Stage::ResidentInnerReturned,
        close_observation::result_code(&result),
    );
    result
}

fn run_openfx_resident_worker_inner(
    close_trace: &mut close_observation::Trace,
) -> Result<(), OpenFxHostError> {
    let endpoint: SocketAddr = std::env::var(ENDPOINT_ENV)
        .map_err(|_| invalid("native session endpoint is missing"))?
        .parse()
        .map_err(|_| invalid("native session endpoint is invalid"))?;
    if !endpoint.ip().is_loopback() {
        return Err(invalid("native session endpoint is not local"));
    }
    let nonce = std::env::var(NONCE_ENV).map_err(|_| invalid("native session nonce is missing"))?;
    if uuid::Uuid::parse_str(&nonce).is_err() {
        return Err(invalid("native session nonce is invalid"));
    }
    #[cfg(target_os = "linux")]
    let descriptors = descriptor_channel::Receiver::from_worker_stdin()?;
    let mut control = TcpStream::connect_timeout(&endpoint, DEADLINE).map_err(control_error)?;
    configure(&control, POLL)?;
    let deadline = Instant::now() + DEADLINE;
    write_packet(
        &mut control,
        &Response::Connected { version: VERSION, nonce: nonce.clone() },
        &mut || {
            if Instant::now() >= deadline {
                Err(OpenFxHostError::DeadlineExceeded)
            } else {
                Ok(())
            }
        },
    )?;
    #[cfg(target_os = "macos")]
    let source_transfer = {
        let rendezvous = source_transfer::Rendezvous::listen(&nonce)?;
        // SAFETY: getppid queries the worker's process identity. The audit
        // check requires that same live parent on the Mach hello.
        let parent = unsafe { libc::getppid() };
        write_packet(
            &mut control,
            &Response::SourceChannelReady { nonce: nonce.clone() },
            &mut || {
                if Instant::now() >= deadline {
                    Err(OpenFxHostError::DeadlineExceeded)
                } else {
                    Ok(())
                }
            },
        )?;
        rendezvous.accept(parent, deadline)?
    };
    let prepare: Prepare = read_packet(&mut control, &mut || {
        if Instant::now() >= deadline {
            Err(OpenFxHostError::DeadlineExceeded)
        } else {
            Ok(())
        }
    })?;
    validate_prepare_envelope(&prepare, &nonce)?;
    *close_trace = close_observation::Trace::child(prepare.owner, &nonce)?;
    let (nominal_bytes, mut viewport) = map_frames(
        &prepare,
        #[cfg(target_os = "macos")]
        Some(&source_transfer),
    )?;
    if !worker_binary_selection_matches(&prepare.binary_path, &prepare.bundle_path)? {
        return Err(invalid(
            "worker received an invalid or changed OpenFX binary",
        ));
    }
    // Verify the discovery digest independently. If the filesystem supplies
    // a protected read handle, keep it through native instance destruction.
    #[cfg(not(target_os = "linux"))]
    let binary_revision = {
        let mut verification = StartupBinaryVerification::Unstarted;
        verification.advance(&prepare.binary_path, prepare.binary_content, &mut || {
            check_owner(&mut || Ok(()), deadline)
        })?;
        verification.into_verified()
    };
    let binary = native_string(&prepare.binary_path)?;
    let bundle = native_string(&prepare.bundle_path)?;
    let identifier = CString::new(prepare.plugin.identifier.as_str())
        .map_err(|_| invalid("plugin identifier contains a null byte"))?;
    let mut pump = pump::WorkerPump::start_observed(
        control,
        prepare.owner,
        Response::Ready { version: VERSION, nonce },
        close_trace.clone(),
        #[cfg(target_os = "macos")]
        Some(source_transfer),
        #[cfg(target_os = "linux")]
        Some(descriptors),
        #[cfg(target_os = "linux")]
        Some(binary_revision::linux::WorkerSelection {
            path: prepare.binary_path.clone(),
            expected: prepare.binary_content,
            deadline,
        }),
    )?;
    #[cfg(target_os = "linux")]
    let binary_revision = pump.take_verified_binary()?;
    // Declared before the session: native destruction may query its last snapshot.
    let mut curves: BTreeMap<String, std::sync::Arc<curves::QueryContext>> = BTreeMap::new();
    let mut session: Option<NativeSession> = None;
    let mut sequence = 0_u64;
    let mut overlay_frame = None;
    let mut published_view = None;
    let mut viewer_edit: Option<ParameterWriteback> = None;
    loop {
        // Idle read is interrupted by parent EOF. Processing is supervised by
        // the parent, whose cancellation/deadline kills and reaps this process.
        let request = pump.shared.take_request()?;
        match request {
            Request::Shutdown {} => {
                let closed = session.take().map(NativeSession::close_actions);
                let completion = pump.shared.complete(Response::ActionsClosed {})?;
                pump.shared.wait_acknowledged(completion)?;
                close_trace.record(close_observation::Stage::AckReturned, 0);
                let native_present = u32::from(closed.is_some());
                close_trace.record(close_observation::Stage::NativeDropBegin, native_present);
                drop(closed);
                close_trace.record(close_observation::Stage::NativeDropEnd, native_present);
                close_trace.record(close_observation::Stage::PumpStopJoinBegin, 0);
                pump.stop_and_join();
                close_trace.record(close_observation::Stage::PumpStopJoinEnd, 0);
                return Ok(());
            }
            Request::Cancel { .. }
            | Request::QuestionReply { .. }
            | Request::MemoryReply { .. }
            | Request::InstanceReply { .. }
            | Request::RenderGrant { .. }
            | Request::OutputReply { .. }
            | Request::InputReply { .. } => {
                return Err(invalid("control service reached native dispatch"))
            }
            Request::ReleaseIdleDeviceBacking { owner, sequence: received } => {
                if owner != prepare.owner
                    || sequence.checked_add(1) != Some(received)
                    || !matches!(
                        prepare.backend,
                        OpenFxRenderBackend::MetalBuffers | OpenFxRenderBackend::OpenClBuffers
                    )
                {
                    return Err(invalid("device backing release lost its idle owner"));
                }
                sequence = received;
                let bytes = session.as_mut().map_or(0, NativeSession::release_idle_device_backing);
                let completion = pump.shared.complete(Response::DeviceBackingReleased {
                    owner,
                    sequence,
                    bytes,
                })?;
                pump.shared.wait_acknowledged(completion)?;
            }
            Request::ParametricBackground {
                owner,
                sequence: received,
                frame_sequence,
                name,
                view,
                target,
                suite_limit,
            } => {
                use super::parametric_background::BackgroundStatus;
                if !prepare.viewer_overlay.allows_draw()
                    || owner != prepare.owner
                    || sequence.checked_add(1) != Some(received)
                {
                    return Err(invalid(
                        "background action lost its negotiated owner/serial",
                    ));
                }
                sequence = received;
                let bytes = view
                    .byte_len()
                    .filter(|_| valid_parameter_name(&name))
                    .ok_or_else(|| invalid("invalid OpenFX background view or parameter"))?;
                // Consume the transferred descriptor even when the frame became stale.
                let file = target
                    .claim(
                        bytes,
                        #[cfg(target_os = "macos")]
                        pump.shared.source_transfer.as_ref(),
                    )?
                    .ok_or_else(|| invalid("background target has no writable attachment"))?;
                let draw = |session: Option<&mut NativeSession>| {
                    Ok(match session {
                        Some(instance) if overlay_frame == Some(frame_sequence) => {
                            // SAFETY: The authenticated parent reserves the exact extent
                            // and reads the pixels after this mapping has been dropped.
                            let mut rgba =
                                unsafe { memmap2::MmapOptions::new().len(bytes).map_mut(&file) }
                                    .map_err(control_error)?;
                            instance.draw_parametric_background(&name, &view, &mut rgba).map_err(
                                |status| {
                                    unavailable(format!("invalid background feedback ({status})"))
                                },
                            )?
                        }
                        _ => (BackgroundStatus::Stale, None),
                    })
                };
                let ((status, feedback), suite_memory_bytes) =
                    run_idle_native_action(&mut session, suite_limit, draw)?;
                let completion = pump.shared.complete(Response::ParametricBackgroundCompleted {
                    owner,
                    sequence,
                    frame_sequence,
                    status,
                    feedback,
                    suite_memory_bytes,
                })?;
                pump.shared.wait_acknowledged(completion)?;
            }
            Request::Overlay {
                owner,
                sequence: received,
                action,
                raster_target,
                bytes_target,
                suite_limit,
            } => {
                if !prepare.viewer_overlay.allows_draw()
                    || owner != prepare.owner
                    || sequence.checked_add(1) != Some(received)
                {
                    return Err(invalid("overlay action lost its negotiated owner/serial"));
                }
                sequence = received;
                let frame_sequence = action.frame_sequence();
                if bytes_target.is_some()
                    != (action.allows_bytes_edits()
                        && prepare.parameter_bytes_support != OpenFxBytesSupport::Disabled)
                {
                    return Err(invalid(
                        "overlay Bytes target differs from the prepared action",
                    ));
                }
                let raster = match (action.raster_layout()?, raster_target) {
                    (Some((extent, bytes)), Some(target)) => {
                        // Claim the transferred descriptor even if the frame became stale.
                        let file = target
                            .claim(
                                bytes,
                                #[cfg(target_os = "macos")]
                                pump.shared.source_transfer.as_ref(),
                            )?
                            .ok_or_else(|| {
                                invalid("legacy Viewer overlay target has no writable attachment")
                            })?;
                        Some((extent, bytes, file))
                    }
                    (None, None) => None,
                    _ => {
                        return Err(invalid(
                            "legacy Viewer overlay target differs from its action",
                        ))
                    }
                };
                // Drain a transferred descriptor even when the frame is stale.
                let mut writer = bytes_target
                    .map(|target| {
                        target.open(
                            #[cfg(target_os = "macos")]
                            pump.shared.source_transfer.as_ref(),
                        )
                    })
                    .transpose()?;
                use super::overlay::NativeOverlayCompletion;
                let invoke = |session: Option<&mut NativeSession>| {
                    match action {
                        super::overlay::OverlayAction::Draw { frame_sequence, geometry } => {
                            if !geometry.valid() {
                                return Err(invalid("overlay action has invalid viewer geometry"));
                            }
                            match session {
                                Some(instance) if overlay_frame == Some(frame_sequence) => {
                                    instance.draw_overlay(&geometry)
                                }
                                _ => Ok(NativeOverlayCompletion {
                                    result: super::OverlayResult::Stale,
                                    feedback: None,
                                }),
                            }
                        }
                        super::overlay::OverlayAction::PrepareLegacy { frame_sequence } => {
                            Ok(match session {
                                Some(instance) if overlay_frame == Some(frame_sequence) => {
                                    instance.prepare_legacy_overlay()
                                }
                                _ => NativeOverlayCompletion {
                                    result: super::OverlayResult::Stale,
                                    feedback: None,
                                },
                            })
                        }
                        super::overlay::OverlayAction::DrawLegacy {
                            frame_sequence,
                            geometry,
                            clip_projection,
                        } => {
                            let (extent, bytes, file) = raster.as_ref().ok_or_else(|| {
                                invalid("legacy Viewer overlay lost its writable attachment")
                            })?;
                            match session {
                                Some(instance) if overlay_frame == Some(frame_sequence) => {
                                    // SAFETY: the parent lent one exact mapping and
                                    // reads it only after this Draw has returned.
                                    let mut rgba = unsafe {
                                        memmap2::MmapOptions::new().len(*bytes).map_mut(file)
                                    }
                                    .map_err(control_error)?;
                                    instance.draw_legacy_overlay(
                                        &geometry,
                                        &clip_projection,
                                        *extent,
                                        &mut rgba,
                                    )
                                }
                                _ => Ok(NativeOverlayCompletion {
                                    result: super::OverlayResult::Stale,
                                    feedback: None,
                                }),
                            }
                        }
                        super::overlay::OverlayAction::Input {
                            frame_sequence,
                            geometry,
                            input,
                        } => {
                            if !geometry.valid() || !input.valid() {
                                return Err(invalid(
                                    "overlay action has invalid input or viewer geometry",
                                ));
                            }
                            match session {
                                Some(instance) if overlay_frame == Some(frame_sequence) => instance
                                    .input_overlay(
                                        &geometry,
                                        input,
                                        writer.as_mut(),
                                        prepare.parameter_bytes_support
                                            == OpenFxBytesSupport::Animated,
                                    ),
                                _ => Ok(NativeOverlayCompletion {
                                    result: super::OverlayResult::Stale,
                                    feedback: None,
                                }),
                            }
                        }
                        super::overlay::OverlayAction::Close => {
                            published_view = None;
                            session.map_or(
                                Ok(NativeOverlayCompletion {
                                    result: super::OverlayResult::Closed { status: 14 }, // kOfxStatReplyDefault
                                    feedback: None,
                                }),
                                NativeSession::close_overlay,
                            )
                        }
                    }
                    .map_err(|status| {
                        unavailable(format!("invalid native overlay feedback ({status})"))
                    })
                };
                let (action_completion, suite_memory_bytes) =
                    run_idle_native_action(&mut session, suite_limit, invoke)?;
                let binary = if matches!(
                    action_completion.result,
                    super::OverlayResult::Input { status: 0 | 14, .. }
                ) {
                    writer.map_or_else(Vec::new, private_state_bytes::Writer::finish)
                } else {
                    drop(writer);
                    Vec::new()
                };
                if let super::OverlayResult::Input { status, edits, .. } = &action_completion.result
                {
                    if *status == super::overlay::PRIVATE_SYNC_FAILED {
                        overlay_frame = None;
                        published_view = None;
                        viewer_edit = None;
                    } else if !edits.is_empty() || !binary.is_empty() {
                        if has_private_viewer_edits(edits) {
                            // A completed native Sync may have changed private
                            // data visible to Draw. Retain the prior timing for
                            // confirmation, but retire its overlay callbacks.
                            overlay_frame = None;
                        }
                        viewer_edit = Some(ParameterWriteback {
                            sequence,
                            edits: edits.clone(),
                            explicit_sync: false,
                            binary: binary.clone(),
                        });
                    }
                }
                let completion = pump.shared.complete(Response::OverlayCompleted {
                    owner,
                    sequence,
                    frame_sequence,
                    result: action_completion.result,
                    binary,
                    feedback: action_completion.feedback,
                    suite_memory_bytes,
                })?;
                pump.shared.wait_acknowledged(completion)?;
            }
            Request::CapturePrivateState {
                owner,
                sequence: received,
                invocation,
                action,
                bytes_target,
                suite_limit,
            } => {
                if owner != prepare.owner || sequence.checked_add(1) != Some(received) {
                    return Err(invalid(
                        "private synchronization lost its owner/action serial",
                    ));
                }
                sequence = received;
                let button = match &action {
                    PrivateParameterAction::Synchronize => None,
                    PrivateParameterAction::PressButton { name } if valid_parameter_name(name) => {
                        Some(name.as_str())
                    }
                    PrivateParameterAction::PressButton { .. } => {
                        return Err(invalid("invalid OpenFX button name"))
                    }
                };
                if bytes_target.is_some()
                    != (prepare.parameter_bytes_support != OpenFxBytesSupport::Disabled)
                {
                    return Err(invalid(
                        "private Bytes target differs from the prepared session",
                    ));
                }
                // Drain the descriptor even if the matching owner is busy.
                let mut writer = bytes_target
                    .map(|target| {
                        target.open(
                            #[cfg(target_os = "macos")]
                            pump.shared.source_transfer.as_ref(),
                        )
                    })
                    .transpose()?;
                let capture = |session: Option<&mut NativeSession>| {
                    Ok(match session {
                        Some(instance)
                            if viewer_edit.is_none()
                                && published_view
                                    .as_ref()
                                    .is_some_and(|(_, _, last)| invocation == *last) =>
                        {
                            let (status, edits, feedback) = instance
                                .capture_private_state(button, writer.as_mut())
                                .map_err(|status| {
                                    unavailable(format!(
                                        "invalid native private feedback ({status})"
                                    ))
                                })?;
                            (status, edits, Some(feedback))
                        }
                        _ => (5, Vec::new(), None),
                    })
                };
                let ((status, edits, feedback), suite_memory_bytes) =
                    run_idle_native_action(&mut session, suite_limit, capture)?;
                // Stop writing before the terminal response publishes the bytes.
                let binary = if status == 0 {
                    writer.map_or_else(Vec::new, private_state_bytes::Writer::finish)
                } else {
                    drop(writer);
                    Vec::new()
                };
                if status == super::overlay::PRIVATE_SYNC_FAILED {
                    overlay_frame = None;
                    published_view = None;
                } else if status == 0
                    && (button.is_some() || !edits.is_empty() || !binary.is_empty())
                {
                    // Even a value-free button can change private instance state.
                    // The next Frame must confirm that exact action.
                    overlay_frame = None;
                    viewer_edit = Some(ParameterWriteback {
                        sequence,
                        edits: edits.clone(),
                        binary: binary.clone(),
                        explicit_sync: true,
                    });
                }
                let completion = pump.shared.complete(Response::PrivateStateCaptured {
                    owner,
                    sequence,
                    invocation,
                    status,
                    edits,
                    binary,
                    feedback,
                    suite_memory_bytes,
                })?;
                pump.shared.wait_acknowledged(completion)?;
            }
            Request::CloseGui { owner, sequence: received, suite_limit } => {
                if owner != prepare.owner || sequence.checked_add(1) != Some(received) {
                    return Err(invalid(
                        "GUI action lost its parent instance namespace or serial",
                    ));
                }
                sequence = received;
                // Teardown may affect private instance data after a proposal.
                // Keep the offer so a later Render can reject it, even with its serial.
                published_view = None;
                let (feedback, suite_memory_bytes) =
                    run_idle_native_action(&mut session, suite_limit, |instance| {
                        instance
                            .map(NativeSession::close_gui)
                            .transpose()
                            .map(Option::flatten)
                            .map_err(|status| {
                                unavailable(format!("native GUI teardown rejected ({status})"))
                            })
                    })?;
                let completion = pump.shared.complete(Response::GuiClosed {
                    owner,
                    sequence,
                    feedback,
                    suite_memory_bytes,
                })?;
                pump.shared.wait_acknowledged(completion)?;
            }
            Request::Render {
                purpose,
                owner,
                sequence: received,
                callback_workers,
                timing,
                sampling,
                parameters,
                parameter_bytes,
                viewer_edit_sequence,
                diagnostic,
                sources,
                named_inputs,
                resolve_input,
                ..
            } => {
                if owner != prepare.owner {
                    return Err(invalid("render lost parent instance namespace"));
                }
                if callback_workers == 0 || callback_workers > prepare.callback_workers {
                    return Err(invalid("render exceeds its prepared callback capacity"));
                }
                purpose.admit_transport(
                    viewport.is_some(),
                    prepare.context.has_source() && named_inputs.is_none(),
                )?;
                sequence = sequence
                    .checked_add(1)
                    .ok_or_else(|| invalid("native session sequence exhausted"))?;
                if received != sequence {
                    return Err(invalid("native session request sequence does not match"));
                }
                if pump.shared.is_canceled() {
                    let result =
                        finish_canceled_worker_render(owner, sequence, &mut session, &mut ());
                    let completion = pump.shared.complete(result.response)?;
                    pump.shared.wait_acknowledged(completion)?;
                    drop(result.closed);
                    return Ok(());
                }
                let (input, output) = match viewport.as_mut() {
                    Some(viewport) => (
                        viewport.input.as_deref().unwrap_or(&[]),
                        &mut viewport.output[..],
                    ),
                    None => (&[][..], &mut [][..]),
                };
                // A render consumes the previous frame's proposal, including
                // when a superseding frame arrives without its confirmation.
                let offered = viewer_edit.take();
                let confirmed = offered.as_ref().is_some_and(|offer| {
                    viewer_edit_sequence == Some(offer.sequence)
                        && published_view.as_ref().is_some_and(
                            |(prior_timing, prior_sampling, _)| {
                                prior_timing == &timing && *prior_sampling == sampling
                            },
                        )
                        && viewer_edit_matches_snapshot(&offer.edits, &parameters)
                        && (offer.binary.is_empty()
                            || parameter_bytes
                                .as_ref()
                                .is_some_and(|manifest| manifest.contains_all(&offer.binary)))
                });
                if !confirmed
                    && offered.as_ref().is_some_and(ParameterWriteback::requires_exact_replay)
                {
                    // Native private state may already have changed. Keep the
                    // process/instance binding immutable; no render from this
                    // owner can consume an unconfirmed private proposal.
                    let completion = pump.shared.complete(Response::Rejected {
                        sequence,
                        status: super::overlay::PRIVATE_SYNC_FAILED,
                    })?;
                    pump.shared.wait_acknowledged(completion)?;
                    return Ok(());
                }
                let confirmed_viewer_edit = offered.filter(|_| confirmed);
                let context = WorkerRenderContext {
                    prepare: &prepare,
                    shared: &pump.shared,
                    binary: &binary,
                    binary_revision: &binary_revision,
                    bundle: &bundle,
                    identifier: &identifier,
                    input,
                    output,
                    nominal_bytes,
                    session: &mut session,
                    curves: &mut curves,
                    parameter_bytes: parameter_bytes.as_ref(),
                    sources: sources.as_ref(),
                    named_inputs: named_inputs.as_deref(),
                    resolve_input,
                    callback_workers,
                    purpose,
                    confirmed_viewer_edit: confirmed_viewer_edit.as_ref(),
                };
                let render_view = (timing.clone(), sampling);
                let result = if diagnostic {
                    let mut report = OpenFxChildRenderDiagnostic::new(
                        owner,
                        sequence,
                        if named_inputs.is_none() {
                            input.len()
                        } else {
                            0
                        },
                    );
                    let started = Instant::now();
                    let mut result = render_worker_request(
                        context,
                        sequence,
                        timing,
                        sampling,
                        parameters,
                        &mut report,
                    )?;
                    result.response = report.attach(result.response, started);
                    result
                } else {
                    render_worker_request(context, sequence, timing, sampling, parameters, &mut ())?
                };
                published_view = match &result.response {
                    Response::Rendered { feedback, .. } => {
                        Some((render_view.0, render_view.1, feedback.invocation()))
                    }
                    Response::ImageRendered { spec, feedback, .. } if !spec.is_empty() => {
                        Some((render_view.0, render_view.1, feedback.invocation()))
                    }
                    _ => None,
                };
                overlay_frame = (prepare.viewer_overlay.allows_draw() && published_view.is_some())
                    .then_some(sequence);
                let completion = pump.shared.complete(result.response)?;
                pump.shared.wait_acknowledged(completion)?;
                drop(result.closed);
                if result.stop {
                    return Ok(());
                }
            }
        }
    }
}

struct ParameterWriteback {
    sequence: u64,
    edits: Vec<super::OverlayParameterEdit>,
    binary: Vec<private_state_bytes::WriteReceipt>,
    explicit_sync: bool,
}

impl ParameterWriteback {
    fn native_confirmation(&self) -> i32 {
        if self.explicit_sync {
            2
        } else {
            1
        }
    }

    fn requires_exact_replay(&self) -> bool {
        self.explicit_sync || has_private_viewer_edits(&self.edits)
    }
}

fn has_private_viewer_edits(edits: &[super::OverlayParameterEdit]) -> bool {
    edits.iter().any(|edit| {
        edit.value().is_none_or(|value| {
            matches!(
                value,
                OpenFxParameterValue::Custom(_) | OpenFxParameterValue::ParametricCurves(_)
            )
        })
    })
}

fn viewer_edit_matches_snapshot(
    edits: &[super::OverlayParameterEdit],
    parameters: &BTreeMap<String, OpenFxParameterBinding>,
) -> bool {
    use super::OverlayParameterChange as Change;
    use mondrian_core::{automation::AnimationChannelValue, PropertyValue};
    edits.iter().all(|edit| {
        parameters.get(&edit.name).is_some_and(|binding| match (&binding.query_mode, &edit.change) {
            (OpenFxParameterQueryMode::Constant {}, Change::Value { key_frame: None, value }) => {
                &binding.value == value
            }
            (OpenFxParameterQueryMode::Constant {}, Change::ReplaceParametric { base, keys }) => {
                keys.is_empty() && matches!(&binding.value, OpenFxParameterValue::ParametricCurves(value) if value == base)
            }
            (OpenFxParameterQueryMode::Curve { property, .. },
             Change::Value { key_frame: None, value: OpenFxParameterValue::ParametricCurves(value) }) => {
                // One native action may edit the static shape before adding its
                // first key. Those paired edits are replayed against the base
                // and the exact key, respectively.
                edits.iter().any(|key| key.name == edit.name
                    && matches!(key.change, Change::Value { key_frame: Some(_), .. }))
                    && matches!(property.static_value(), PropertyValue::ParametricCurves(base) if base == value)
            }
            (OpenFxParameterQueryMode::Curve { property, time_scale }, change) => {
                let rate = mondrian_core::Rational::new(time_scale.numerator(), time_scale.denominator());
                let [channel] = property.channels() else { return false };
                let keys = channel.keyframes();
                if !property.is_enabled() || keys.is_empty() {
                    return false;
                }
                let at = |time: mondrian_core::TimelineTime, frame| time.to_frame_coordinate(rate).is_ok_and(|time| time == frame);
                match change {
                    Change::Value { key_frame: Some(frame), value: OpenFxParameterValue::ParametricCurves(value) } => {
                        keys.iter().any(|key| at(key.time, *frame)
                            && matches!(&key.value, AnimationChannelValue::ParametricCurves(curve) if curve == value))
                    }
                    Change::RemoveParametricKey { frame } => {
                        matches!(property.static_value(), PropertyValue::ParametricCurves(_))
                            && !keys.iter().any(|key| at(key.time, *frame))
                    }
                    Change::ReplaceParametric { base, keys: replacement } => {
                        matches!(property.static_value(), PropertyValue::ParametricCurves(value) if value == base)
                            && keys.len() == replacement.len()
                            && keys.iter().zip(replacement).all(|(key, (frame, shape))| {
                                at(key.time, *frame)
                                    && matches!(&key.value, AnimationChannelValue::ParametricCurves(curve) if curve == shape)
                            })
                    }
                    _ => false,
                }
            }
            _ => false,
        })
    })
}

struct WorkerRenderContext<'a> {
    prepare: &'a Prepare,
    shared: &'a pump::Shared,
    binary: &'a CString,
    binary_revision: &'a ResidentBinary,
    bundle: &'a CString,
    identifier: &'a CString,
    input: &'a [u8],
    output: &'a mut [u8],
    nominal_bytes: usize,
    session: &'a mut Option<NativeSession>,
    curves: &'a mut BTreeMap<String, std::sync::Arc<curves::QueryContext>>,
    parameter_bytes: Option<&'a parameter_bytes::Manifest>,
    sources: Option<&'a source_frames::Manifest>,
    named_inputs: Option<&'a [named_inputs::DeliveredInput]>,
    resolve_input: bool,
    callback_workers: u32,
    purpose: FramePurpose,
    confirmed_viewer_edit: Option<&'a ParameterWriteback>,
}
struct WorkerRenderResult {
    response: Response,
    stop: bool,
    closed: Option<ClosedNativeSession>,
}

impl WorkerRenderResult {
    fn canceled(
        owner: mondrian_core::EffectProcessorOwnerId,
        sequence: u64,
        closed: Option<ClosedNativeSession>,
    ) -> Self {
        Self {
            response: Response::Canceled { owner, sequence, actions_closed: true },
            stop: true,
            closed,
        }
    }
}
fn verify_render_worker_binary(
    binary: &ResidentBinary,
    bundle: &Path,
    mut is_canceled: impl FnMut() -> bool,
) -> Result<(), OpenFxHostError> {
    let mut checkpoint = || {
        if is_canceled() {
            Err(OpenFxHostError::Canceled)
        } else {
            Ok(())
        }
    };
    checkpoint()?;
    if !worker_binary_selection_matches(binary.path(), bundle)?
        || !binary.matches(&mut checkpoint)?
    {
        return Err(invalid(
            "worker received an invalid or changed OpenFX binary",
        ));
    }
    Ok(())
}

fn run_idle_native_action<T>(
    session: &mut Option<NativeSession>,
    suite_limit: Option<usize>,
    invoke: impl FnOnce(Option<&mut NativeSession>) -> Result<T, OpenFxHostError>,
) -> Result<(T, Option<usize>), OpenFxHostError> {
    if let Some(limit) = suite_limit
        && let Some(instance) = session.as_mut()
    {
        instance.begin_idle_suite_grant(limit)?;
    }
    let result = invoke(session.as_mut());
    let settled = suite_limit
        .map(|_| session.as_mut().map_or(Ok(0), NativeSession::settle_idle_suite_grant))
        .transpose();
    Ok((result?, settled?))
}

fn finish_canceled_worker_render(
    owner: mondrian_core::EffectProcessorOwnerId,
    sequence: u64,
    session: &mut Option<NativeSession>,
    probe: &mut impl ChildProbe,
) -> WorkerRenderResult {
    let phase = probe.start();
    let closed = session.take().map(NativeSession::close_actions);
    probe.finish(OpenFxChildRenderPhase::TerminalPreparation, phase);
    WorkerRenderResult::canceled(owner, sequence, closed)
}

// Both mode instantiations execute this same parameter/native/retirement law.
fn render_worker_request(
    context: WorkerRenderContext<'_>,
    sequence: u64,
    timing: OpenFxRenderTiming,
    sampling: mondrian_core::ImageSampling,
    mut parameters: BTreeMap<String, OpenFxParameterBinding>,
    probe: &mut impl ChildProbe,
) -> Result<WorkerRenderResult, OpenFxHostError> {
    let WorkerRenderContext {
        prepare,
        shared,
        binary,
        binary_revision,
        bundle,
        identifier,
        input,
        output,
        nominal_bytes,
        session,
        curves,
        parameter_bytes,
        sources,
        named_inputs,
        resolve_input,
        callback_workers,
        purpose,
        confirmed_viewer_edit,
    } = context;
    let phase = probe.start();
    validate_timing(&timing)?;
    validate_native_sampling(prepare.width, prepare.height, sampling)?;
    validate_parameters(&parameters)?;
    prepare.context.validate_host_bindings(&parameters)?;
    if parameters
        .values()
        .any(|binding| matches!(binding.value, OpenFxParameterValue::Bytes(_)))
    {
        return Err(invalid(
            "inline OpenFX Bytes is not part of the render protocol",
        ));
    }
    let bytes = match parameter_bytes
        .map(|manifest| {
            manifest.open(
                &parameters,
                prepare.parameter_bytes_support,
                #[cfg(target_os = "macos")]
                shared.source_transfer.as_ref(),
                &mut || {
                    if shared.is_canceled() {
                        Err(OpenFxHostError::Canceled)
                    } else {
                        Ok(())
                    }
                },
            )
        })
        .transpose()
    {
        Ok(mapped) => mapped,
        Err(OpenFxHostError::Canceled) => {
            return Ok(finish_canceled_worker_render(
                prepare.owner,
                sequence,
                session,
                probe,
            ));
        }
        Err(error) => return Err(error),
    };
    let complete_source = if prepare.context.has_source() {
        match named_inputs {
            Some(inputs) if inputs.len() == 1 => Some(&inputs[0]),
            Some(_) => return Err(invalid("current Source requires exactly one explicit Clip")),
            None => None,
        }
    } else {
        None
    };
    let named_inputs = if prepare.context.has_source() {
        None
    } else {
        named_inputs
    };
    if prepare.input_layout.ports().is_some() != named_inputs.is_some()
        || (named_inputs.is_some() && sources.is_some())
        || (named_inputs.is_some_and(|inputs| !inputs.is_empty()) && !resolve_input)
    {
        return Err(invalid(
            "named render envelope differs from its prepared profile",
        ));
    }
    let mut live_views = source_views::LiveViews::default();
    let mapped_inputs = (|| {
        let mut checkpoint = || {
            if shared.is_canceled() {
                Err(OpenFxHostError::Canceled)
            } else {
                Ok(())
            }
        };
        let named_mapped = if let Some(inputs) = named_inputs {
            named_inputs::validate_set(
                inputs,
                prepare.input_layout.named_input_count(),
                &timing,
                sampling,
            )?;
            let mut mapped = named_inputs::prepared_vec(inputs.len())?;
            for input in inputs {
                let images = source_frames::MappedSources::open_bound(
                    input.images.as_ref(),
                    #[cfg(target_os = "macos")]
                    shared.source_transfer.as_ref(),
                    input
                        .domain(timing.frame)?
                        .with_components(prepare.input_layout.components(input.clip)?),
                    &mut checkpoint,
                )?;
                if input.images.is_some() {
                    images.require_current_image(timing.frame)?;
                }
                mapped.push(images);
            }
            Some(mapped)
        } else {
            None
        };
        let mapped_sources = source_frames::MappedSources::open(
            sources,
            #[cfg(target_os = "macos")]
            shared.source_transfer.as_ref(),
            prepare,
            &timing,
            sampling,
            &mut checkpoint,
        )?;
        mapped_sources.require_full_images()?;
        let current_mapped = complete_source
            .map(|source| {
                current_source::validate_packet(
                    source,
                    prepare,
                    &timing,
                    sampling,
                    purpose,
                    resolve_input,
                )?;
                let mapped = source_frames::MappedSources::open_with_views(
                    source.images.as_ref(),
                    #[cfg(target_os = "macos")]
                    shared.source_transfer.as_ref(),
                    source.domain(timing.frame)?,
                    Some(&mut live_views),
                    &mut checkpoint,
                )?;
                if source.images.is_some() {
                    mapped.require_current_image(timing.frame)?;
                }
                Ok::<_, OpenFxHostError>(mapped)
            })
            .transpose()?;
        Ok((named_mapped, mapped_sources, current_mapped))
    })();
    let (named_mapped, mut mapped_sources, current_mapped) = match mapped_inputs {
        Ok(mapped) => mapped,
        Err(OpenFxHostError::Canceled) => {
            // A partial mapping may have consumed a descriptor. Retire this
            // worker, but complete the original request over the control pump.
            return Ok(finish_canceled_worker_render(
                prepare.owner,
                sequence,
                session,
                probe,
            ));
        }
        Err(error) => return Err(error),
    };
    let (source_geometry, current_frame) = if prepare.context.has_source() {
        if let Some(source) = complete_source {
            (
                Some(source.current),
                current_mapped.as_ref().and_then(|v| v.frames.first().copied()),
            )
        } else {
            let (geometry, frame) =
                current_source::viewport_frame(input, prepare, &timing, sampling)?;
            (Some(geometry), Some(frame))
        }
    } else {
        (None, None)
    };
    // Common viewport-only work keeps its current POD on the stack. Histories
    // reuse their already-admitted native span, including its extra current cell.
    if source_geometry.is_some() && !mapped_sources.frames.is_empty() {
        mapped_sources.prepend_current(current_frame)?;
    }
    let source_frames = if mapped_sources.frames.is_empty() {
        current_frame.as_slice()
    } else {
        mapped_sources.frames.as_slice()
    };
    let source_arena = if named_inputs.is_none() && (resolve_input || source_geometry.is_some()) {
        Some(Box::new(source_input::SourceArena::new(
            shared,
            prepare,
            &timing,
            sampling,
            source_geometry.ok_or_else(|| invalid("connected Source lost its current geometry"))?,
            sources,
            live_views,
        )?))
    } else {
        None
    };
    let source_context = source_arena
        .as_ref()
        .map(|arena| arena.provider(source_input::InputClip::Source));
    let source_provider = source_context.as_ref().map(|context| context.native(!resolve_input));
    let named_arena = named_inputs
        .map(|inputs| {
            source_input::SourceArena::new_named(
                shared,
                inputs,
                &prepare.input_layout,
                &timing,
                sampling,
            )
        })
        .transpose()?;
    let named_contexts = match (named_arena.as_ref(), named_inputs) {
        (Some(arena), Some(inputs)) => {
            let mut contexts = named_inputs::prepared_vec(inputs.len())?;
            contexts.extend(inputs.iter().map(|input| arena.provider(input.clip)));
            Some(contexts)
        }
        _ => None,
    };
    // These contexts/providers and mapped spans stay stationary until every
    // named native call and joined callback below has returned.
    let named_providers = named_contexts
        .as_ref()
        .map(|contexts| {
            let mut providers = named_inputs::prepared_vec(contexts.len())?;
            providers.extend(contexts.iter().map(|context| context.native(!resolve_input)));
            Ok::<_, OpenFxHostError>(providers)
        })
        .transpose()?;
    let native_named = match (
        named_inputs,
        named_mapped.as_ref(),
        named_providers.as_ref(),
    ) {
        (Some(inputs), Some(mapped), Some(providers)) => {
            let mut views = named_inputs::prepared_vec(inputs.len())?;
            for (index, input) in inputs.iter().enumerate() {
                let port = prepare.input_layout.port(input.clip)?;
                views.push(NativeNamedInput {
                    clip_name: port.name.as_ptr().cast(),
                    clip_name_length: port.name.len(),
                    first_frame: input.range.first,
                    last_frame: input.range.last,
                    frames: mapped[index].frames.as_ptr(),
                    frame_count: mapped[index].frames.len(),
                    provider: &providers[index],
                    alpha: native_alpha_association(input.alpha),
                    current: input.current.native(),
                    components: port.components as c_int,
                });
            }
            Some(views)
        }
        _ => None,
    };
    let source_table = source_geometry.map(|current| {
        [NativeNamedInput {
            clip_name: c"Source".as_ptr(),
            clip_name_length: 6,
            first_frame: timing.first_frame,
            last_frame: timing.last_frame,
            frames: source_frames.as_ptr(),
            frame_count: source_frames.len(),
            provider: source_provider.as_ref().map_or(std::ptr::null(), std::ptr::from_ref),
            alpha: native_alpha_association(prepare.input_alpha),
            current: current.native(),
            components: crate::openfx_host::OpenFxClipComponent::Rgba as c_int,
        }]
    });
    let native_inputs = source_table.as_ref().map(|v| &v[..]).or(native_named.as_deref());
    // Source and named tables own all image borrows. Never pass the old eager
    // pointer/provider alongside a table, or create a second native instance.
    let legacy_input = if source_table.is_some() {
        &[][..]
    } else {
        input
    };
    let legacy_sources = if source_table.is_some() {
        &[][..]
    } else {
        &mapped_sources.frames[..]
    };
    let legacy_provider = if source_table.is_some() {
        None
    } else {
        source_provider.as_ref()
    };
    let parametric_curve_bytes = super::parametric::temporal_storage(&parameters)?;
    let (mut candidate_curves, retained_curve_bytes) = match &bytes {
        Some(mapped) => {
            match mapped.resolve_curves(curves, timing.frame_rate, sequence, &mut || {
                if shared.is_canceled() {
                    Err(OpenFxHostError::Canceled)
                } else {
                    Ok(())
                }
            }) {
                Ok(resolved) => resolved,
                Err(OpenFxHostError::Canceled) => {
                    return Ok(finish_canceled_worker_render(
                        prepare.owner,
                        sequence,
                        session,
                        probe,
                    ));
                }
                Err(error) => return Err(error),
            }
        }
        None => (BTreeMap::new(), 0),
    };
    for (name, binding) in &mut parameters {
        if let OpenFxParameterQueryMode::TransitionProgress { at_frame, .. } = binding.query_mode
            && at_frame != timing.frame
        {
            return Err(invalid(
                "host progress anchor does not match the render frame",
            ));
        }
        if let OpenFxParameterQueryMode::Curve { time_scale, .. } = &binding.query_mode
            && mondrian_core::TimelineTime::from(*time_scale).to_f64() != timing.frame_rate
        {
            return Err(invalid("curve grid does not match the render frame rate"));
        }
        if matches!(
            binding.query_mode,
            OpenFxParameterQueryMode::Curve { .. }
                | OpenFxParameterQueryMode::IdentityTime {}
                | OpenFxParameterQueryMode::TransitionProgress { .. }
        ) {
            let kind = binding.value.native_fields().0;
            let prepared = if let Some(cached) = curves.get(name)
                && cached.source.as_ref() == Some(&binding.query_mode)
                && cached.kind == kind
            {
                std::sync::Arc::clone(cached)
            } else {
                std::sync::Arc::new(curves::QueryContext::prepare(binding, sequence)?)
            };
            binding.value = prepared.value_at(timing.frame)?;
            candidate_curves.insert(name.clone(), prepared);
        }
    }
    validate_parameters(&parameters)?;
    prepare.context.validate_host_bindings(&parameters)?;
    probe.finish(OpenFxChildRenderPhase::RequestAdmission, phase);
    let phase = probe.start();
    match verify_render_worker_binary(binary_revision, &prepare.bundle_path, || {
        shared.is_canceled()
    }) {
        Ok(()) => probe.finish(OpenFxChildRenderPhase::BinaryIdentity, phase),
        Err(OpenFxHostError::Canceled) => {
            return Ok(finish_canceled_worker_render(
                prepare.owner,
                sequence,
                session,
                probe,
            ));
        }
        Err(error) => return Err(error),
    }
    let phase = probe.start();
    let strings = parameters
        .iter()
        .map(|(name, value)| {
            let name =
                CString::new(name.as_str()).map_err(|_| invalid("parameter name contains null"))?;
            let text = if let OpenFxParameterValue::StrChoice(key)
            | OpenFxParameterValue::String(key)
            | OpenFxParameterValue::Custom(key) = &value.value
            {
                Some(
                    CString::new(key.as_str())
                        .map_err(|_| invalid("parameter string contains null"))?,
                )
            } else {
                None
            };
            Ok((name, text))
        })
        .collect::<Result<Vec<_>, OpenFxHostError>>()?;
    let mut native = parameters
        .iter()
        .zip(&strings)
        .map(|((key, value), (name, text))| {
            let (kind, channels) = value.value.native_fields();
            let payload = match &value.value {
                OpenFxParameterValue::ParametricCurves(curves) => std::ptr::from_ref(curves).cast(),
                _ => text.as_ref().map_or(std::ptr::null(), |text| text.as_ptr().cast()),
            };
            NativeParameter {
                query_mode: match &value.query_mode {
                    OpenFxParameterQueryMode::Constant {} => 0,
                    OpenFxParameterQueryMode::CurrentFrame {} => 1,
                    OpenFxParameterQueryMode::Curve { .. }
                    | OpenFxParameterQueryMode::IdentityTime {}
                    | OpenFxParameterQueryMode::TransitionProgress { .. }
                    | OpenFxParameterQueryMode::HeldBytes { .. } => 2,
                },
                name: name.as_ptr(),
                kind,
                viewer_edit_confirmed: confirmed_viewer_edit
                    .filter(|offer| offer.edits.iter().any(|edit| edit.name == *key))
                    .map_or(0, ParameterWriteback::native_confirmation),
                value: channels,
                payload,
                payload_length: text.as_ref().map_or(0, |text| text.as_bytes().len()),
                query: candidate_curves.contains_key(key).then_some(curves::query),
                query_context: candidate_curves.get(key).map_or(std::ptr::null(), |curve| {
                    std::sync::Arc::as_ptr(curve).cast()
                }),
                query_revision: candidate_curves.get(key).map_or(0, |curve| curve.revision),
            }
        })
        .collect::<Vec<_>>();
    let binary_args = bytes
        .as_ref()
        .map(|mapped| {
            mapped
                .values()
                .map(|(name, value)| {
                    CString::new(name)
                        .map(|name| (name, value))
                        .map_err(|_| invalid("invalid Bytes name"))
                })
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?;
    if let Some(arguments) = &binary_args {
        native.extend(arguments.iter().map(|(name, value)| {
            NativeParameter {
                name: name.as_ptr(),
                kind: 14,
                viewer_edit_confirmed: confirmed_viewer_edit
                    .filter(|offer| {
                        offer.binary.iter().any(|write| {
                            write.name().as_bytes() == name.as_bytes() && write.may_install_static()
                        })
                    })
                    .map_or(0, ParameterWriteback::native_confirmation),
                payload: value.as_ptr().cast(),
                payload_length: value.len(),
                ..Default::default()
            }
        }));
    }
    let held_bytes = candidate_curves
        .iter()
        .filter_map(|(name, context)| {
            let source = context.held_bytes()?;
            Some((name, context, source))
        })
        .map(|(name, context, source)| {
            let name =
                CString::new(name.as_str()).map_err(|_| invalid("invalid Bytes curve name"))?;
            let sample = source
                .value_at(timing.frame)
                .map_err(|_| invalid("invalid Bytes curve sample time"))?;
            Ok((name, context, sample))
        })
        .collect::<Result<Vec<_>, OpenFxHostError>>()?;
    native.extend(held_bytes.iter().map(|(name, context, value)| {
        NativeParameter {
            name: name.as_ptr(),
            kind: 14,
            payload: value.as_ptr().cast(),
            payload_length: value.len(),
            query_mode: 2,
            viewer_edit_confirmed: confirmed_viewer_edit
                .filter(|offer| {
                    offer.binary.iter().any(|write| {
                        write.edits_curve() && write.name().as_bytes() == name.as_bytes()
                    })
                })
                .map_or(0, ParameterWriteback::native_confirmation),
            query: Some(curves::query),
            query_context: std::sync::Arc::as_ptr(context).cast(),
            query_revision: context.revision,
            ..Default::default()
        }
    }));
    let info = NativeFrameInfo {
        callback_workers,
        source_alpha: native_alpha_association(prepare.input_alpha),
        width: prepare.width as c_int,
        height: prepare.height as c_int,
        project_width: prepare.project_geometry.width(),
        project_height: prepare.project_geometry.height(),
        project_pixel_aspect_ratio: prepare.project_geometry.pixel_aspect_ratio().to_f64(),
        frame: timing.frame,
        frame_rate: timing.frame_rate,
        first_frame: timing.first_frame,
        last_frame: timing.last_frame,
        pixel_aspect_ratio: sampling.sample_aspect_ratio().to_f64(),
        render_scale: sampling.render_scale().map(|axis| axis.to_f64()),
    };

    probe.finish(OpenFxChildRenderPhase::ParameterArena, phase);
    let mut output_domain = NativeOutputDomain::default();
    let mut output_image = None;
    let mut target = match purpose {
        FramePurpose::Pixels => NativeFrameTarget::Pixels,
        FramePurpose::OutputDomain => NativeFrameTarget::OutputDomain(&mut output_domain),
        FramePurpose::Image(coverage) => {
            NativeFrameTarget::Image { sampling, coverage, result: &mut output_image }
        }
    };
    let dispatched = if let Some(instance) = session.as_mut() {
        dispatch_prepared_native_render_profiled(
            shared,
            instance,
            legacy_input,
            output,
            nominal_bytes,
            &info,
            &native,
            probe,
            legacy_sources,
            legacy_provider,
            native_inputs,
            &mut target,
        )
    } else {
        let phase = probe.start();
        let definition = NativeSessionDefinition {
            owner: prepare.owner,
            context: prepare.context,
            binary,
            bundle,
            identifier,
            version: (prepare.plugin.version_major, prepare.plugin.version_minor),
            render_mode: prepare.render_mode,
            backend: prepare.backend,
            viewer_overlay: prepare.viewer_overlay,
            callback_workers: prepare.callback_workers,
            parameter_bytes_budget: if prepare.parameter_bytes_support
                != OpenFxBytesSupport::Disabled
            {
                parameter_bytes::NATIVE_PEAK_BYTES
            } else {
                0
            },
            opencl_device: prepare.opencl_device,
        };
        let control = shared.native_control();
        let sources = match native_inputs {
            Some(inputs) => NativeInitialInputs::Named {
                output_bytes: nominal_bytes,
                inputs,
                control: &control,
            },
            None => NativeInitialInputs::Linear { input, control: Some(&control) },
        };
        let created = NativeSession::open(definition, sources, &info, &native);
        probe.finish(OpenFxChildRenderPhase::NativeCreate, phase);
        match created {
            Ok(mut instance) => {
                let dispatched = dispatch_prepared_native_render_profiled(
                    shared,
                    &mut instance,
                    legacy_input,
                    output,
                    nominal_bytes,
                    &info,
                    &native,
                    probe,
                    legacy_sources,
                    legacy_provider,
                    native_inputs,
                    &mut target,
                );
                *session = Some(instance);
                dispatched
            }
            Err(NativeCreationError { closed: Some(closed), .. }) => {
                return Ok(WorkerRenderResult::canceled(
                    prepare.owner,
                    sequence,
                    Some(closed),
                ));
            }
            Err(error) => {
                NativeRenderDispatch::Invoked(Err(NativeRenderError::Rejected(error.status)))
            }
        }
    };
    let result = match dispatched {
        NativeRenderDispatch::Invoked(result) if !shared.is_canceled() => result,
        _ => {
            return Ok(finish_canceled_worker_render(
                prepare.owner,
                sequence,
                session,
                probe,
            ))
        }
    };
    let phase = probe.start();
    let worker_residency = WorkerResidency {
        native_bytes: session.as_ref().map_or(0, |native| native.report.retained_parameter_bytes),
        curve_bytes: retained_curve_bytes
            .checked_add(parametric_curve_bytes)
            .ok_or_else(|| invalid("native curve retention overflows"))?,
        device_bytes: session.as_ref().map_or(0, |native| native.report.retained_device_bytes),
        suite_memory_bytes: shared.meters_suite_memory().then(|| {
            session.as_ref().map_or(0, |native| native.report.retained_suite_memory_bytes)
        }),
    };
    let alpha = match result {
        Ok(alpha) => alpha,
        Err(NativeRenderError::UserBlocked(feedback)) => {
            *curves = candidate_curves;
            probe.finish(OpenFxChildRenderPhase::TerminalPreparation, phase);
            return Ok(WorkerRenderResult {
                response: Response::UserBlocked {
                    sequence,
                    feedback: *feedback,
                    worker_residency,
                    diagnostic: None,
                },
                stop: false,
                closed: None,
            });
        }
        Err(NativeRenderError::PreflightBudgetRefused { required_bytes, feedback }) => {
            *curves = candidate_curves;
            probe.finish(OpenFxChildRenderPhase::TerminalPreparation, phase);
            return Ok(WorkerRenderResult {
                response: if purpose.image_coverage().is_some() {
                    Response::ImageRefused {
                        sequence,
                        native_target_bytes: required_bytes,
                        feedback: *feedback,
                        worker_residency,
                        diagnostic: None,
                    }
                } else {
                    Response::PreflightBudgetRefused {
                        sequence,
                        required_bytes,
                        feedback: *feedback,
                        worker_residency,
                        diagnostic: None,
                    }
                },
                stop: false,
                closed: None,
            });
        }
        Err(NativeRenderError::Rejected(status)) => {
            // Old and candidate query sources remain live during native teardown.
            drop(session.take());
            probe.finish(OpenFxChildRenderPhase::TerminalPreparation, phase);
            return Ok(WorkerRenderResult {
                response: Response::Rejected { sequence, status },
                stop: true,
                closed: None,
            });
        }
    };
    let feedback = match session.as_mut().and_then(NativeSession::take_feedback) {
        Some(feedback) => feedback,
        None => {
            // Even impossible host-contract failure must retire before candidate
            // query arenas leave this dispatch scope; no SDK pointer can dangle.
            drop(session.take());
            return Err(unavailable(
                "accepted native frame lost its feedback report",
            ));
        }
    };
    let overlay_content = if purpose == FramePurpose::OutputDomain {
        super::overlay::OverlayContent::None
    } else {
        match session.as_ref().unwrap().overlay_content() {
            Ok(content) => content,
            Err(error) => {
                // The native session still borrows both query arenas.
                drop(session.take());
                return Err(error);
            }
        }
    };
    *curves = candidate_curves;
    probe.finish(OpenFxChildRenderPhase::TerminalPreparation, phase);
    Ok(WorkerRenderResult {
        response: match purpose {
            FramePurpose::Pixels => Response::Rendered {
                sequence,
                alpha,
                overlay_content,
                feedback,
                worker_residency,
                diagnostic: None,
            },
            FramePurpose::OutputDomain => Response::OutputDomain {
                sequence,
                domain: OpenFxOutputDomain::from_native(output_domain, alpha, sampling)?,
                feedback,
                worker_residency,
                diagnostic: None,
            },
            FramePurpose::Image(_) => Response::ImageRendered {
                sequence,
                spec: output_image.ok_or_else(|| {
                    unavailable("native completion lost its full-image specification")
                })?,
                overlay_content,
                feedback,
                worker_residency,
                diagnostic: None,
            },
        },
        stop: false,
        closed: None,
    })
}
fn admit_child_diagnostic(
    value: Option<OpenFxChildRenderDiagnostic>,
    owner: mondrian_core::EffectProcessorOwnerId,
    sequence: u64,
    feedback: &mondrian_effects::EffectProcessorFeedbackSnapshot,
    alpha: Option<mondrian_core::ColorFrameAlpha>,
    bytes: usize,
    probe: &mut impl ParentProbe,
) -> Result<(), OpenFxHostError> {
    if value.is_some() != probe.measure_child() {
        return Err(unavailable(
            "child diagnostic selection disagrees with original request",
        ));
    }
    if let Some(value) = value {
        value.validate(owner, sequence, feedback, alpha, bytes)?;
        probe.record_child(value);
    }
    Ok(())
}

/// One action boundary after real native construction, using the same work
/// owner/control. This is not another instance, graph or SDK interpretation.
enum NativeRenderDispatch {
    Canceled,
    Invoked(Result<mondrian_core::ColorFrameAlpha, NativeRenderError>),
}

enum NativeFrameTarget<'a> {
    Pixels,
    OutputDomain(&'a mut NativeOutputDomain),
    Image {
        sampling: mondrian_core::ImageSampling,
        coverage: ImageCoverage,
        result: &'a mut Option<output_image::ImageSpec>,
    },
}

#[cfg(test)]
fn dispatch_prepared_native_render(
    shared: &pump::Shared,
    instance: &mut NativeSession,
    input: &[u8],
    output: &mut [u8],
    info: &NativeFrameInfo,
    parameters: &[NativeParameter],
) -> NativeRenderDispatch {
    let nominal_bytes = output.len();
    dispatch_prepared_native_render_profiled(
        shared,
        instance,
        input,
        output,
        nominal_bytes,
        info,
        parameters,
        &mut (),
        &[],
        None,
        None,
        &mut NativeFrameTarget::Pixels,
    )
}

#[allow(clippy::too_many_arguments)]
fn dispatch_prepared_native_render_profiled(
    shared: &pump::Shared,
    instance: &mut NativeSession,
    input: &[u8],
    output: &mut [u8],
    nominal_bytes: usize,
    info: &NativeFrameInfo,
    parameters: &[NativeParameter],
    probe: &mut impl ChildProbe,
    sources: &[NativeSourceFrame],
    provider: Option<&NativeSourceProvider>,
    named: Option<&[NativeNamedInput]>,
    target: &mut NativeFrameTarget<'_>,
) -> NativeRenderDispatch {
    // Construction remains externally supervised; it has no invented SDK
    // abort authority. A stop accepted during it wins before entering Render.
    if shared.is_canceled() {
        return NativeRenderDispatch::Canceled;
    }
    let native_control = shared.native_control();
    let phase = probe.start();
    let result = if let NativeFrameTarget::Image { sampling, coverage, result } = target {
        instance.render_image(
            shared,
            input,
            nominal_bytes,
            info,
            parameters,
            probe.native_target(),
            sources,
            provider,
            named,
            *sampling,
            *coverage,
            result,
        )
    } else if let NativeFrameTarget::OutputDomain(domain) = target {
        instance.query_output_domain(
            input,
            nominal_bytes,
            info,
            parameters,
            &native_control,
            probe.native_target(),
            sources,
            provider,
            named,
            domain,
        )
    } else if let Some(named) = named {
        instance.render_named(
            named,
            output,
            info,
            parameters,
            &native_control,
            probe.native_target(),
        )
    } else {
        instance.render_with_source_provider(
            input,
            output,
            info,
            parameters,
            Some(&native_control),
            probe.native_target(),
            sources,
            provider,
        )
    };
    probe.finish(OpenFxChildRenderPhase::NativeDispatch, phase);
    NativeRenderDispatch::Invoked(result)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod bulk_transport_tests;

#[cfg(test)]
mod output_resource_tests;

#[cfg(test)]
mod ordered_sequence_tests;
#[cfg(test)]
mod overlay_tests;

#[cfg(test)]
mod ingress_owner_boundary_tests;

#[cfg(all(test, windows))]
mod process_retirement_tests;

#[cfg(test)]
mod generator_storage_tests;

#[cfg(test)]
mod transient_memory_tests;
