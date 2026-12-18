//! Exclusive supervised native session, bounded control packets and shared frames.
use super::*;
use std::io::{self, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::Child;
use std::thread;
mod binary_revision;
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
            child: command.spawn().map_err(control_error)?,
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
enum ViewportFile {
    #[cfg(any(not(target_os = "macos"), test))]
    Named(tempfile::NamedTempFile),
    #[cfg(target_os = "macos")]
    Anonymous(fs::File),
}

#[derive(Debug)]
struct ViewportBacking {
    mapping: memmap2::MmapMut,
    file: ViewportFile,
}

impl ViewportBacking {
    fn create(bytes: usize) -> Result<Self, OpenFxHostError> {
        #[cfg(target_os = "macos")]
        let file = ViewportFile::Anonymous(anonymous_frame::create(bytes).map_err(control_error)?);
        #[cfg(not(target_os = "macos"))]
        let file = {
            let backing = tempfile::NamedTempFile::new()
                .map_err(|error| unavailable(format!("shared frame creation failed: {error}")))?;
            backing
                .as_file()
                .set_len(bytes as u64)
                .map_err(|error| unavailable(format!("shared frame allocation failed: {error}")))?;
            ViewportFile::Named(backing)
        };
        let handle = match &file {
            #[cfg(any(not(target_os = "macos"), test))]
            ViewportFile::Named(file) => file.as_file(),
            #[cfg(target_os = "macos")]
            ViewportFile::Anonymous(file) => file,
        };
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
        match &self.file {
            #[cfg(any(not(target_os = "macos"), test))]
            ViewportFile::Named(file) => Ok(ViewportStorage::File { path: file.path().to_owned() }),
            #[cfg(target_os = "macos")]
            ViewportFile::Anonymous(file) => {
                let ticket = transfer.reserve()?;
                transfer.send(file, ticket)?;
                Ok(ViewportStorage::FilePort { ticket })
            }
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
            helper,
            inspection,
            plugin,
            width,
            height,
            input_format,
            project_geometry,
            context,
            input_layout,
            OpenFxRenderMode::Independent,
            OpenFxFrameTransport::Viewport,
            OpenFxRenderBackend::Cpu,
            OpenFxOverlayMode::EFFECT_SCHEMA,
            None,
            owner_checkpoint,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_selected_for_render(
        helper: &Path,
        inspection: &OpenFxBinaryInspection,
        plugin: &OpenFxPluginDescriptor,
        width: u32,
        height: u32,
        input_format: mondrian_effects::EffectValueFormat,
        project_geometry: EffectProjectGeometry,
        context: OpenFxContext,
        input_layout: OpenFxInputLayout,
        render_mode: OpenFxRenderMode,
        transport: OpenFxFrameTransport,
        backend: OpenFxRenderBackend,
        viewer_overlay: OpenFxOverlayMode,
        owner_deadline: Option<Instant>,
        owner_checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<Self, OpenFxHostError> {
        let startup = Self::launch_selected_for_render(
            helper,
            inspection,
            plugin,
            width,
            height,
            input_format,
            project_geometry,
            context,
            input_layout,
            render_mode,
            transport,
            backend,
            viewer_overlay,
            1,
            OpenFxBytesSupport::Disabled,
            None,
            owner_deadline,
            owner_checkpoint,
        )?;
        match startup.advance(owner_deadline, owner_checkpoint)? {
            OpenFxStartup::Waiting(_) => Err(OpenFxHostError::DeadlineExceeded),
            OpenFxStartup::Ready(session) => Ok(session),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn launch_selected_for_render(
        helper: &Path,
        inspection: &OpenFxBinaryInspection,
        plugin: &OpenFxPluginDescriptor,
        width: u32,
        height: u32,
        input_format: mondrian_effects::EffectValueFormat,
        project_geometry: EffectProjectGeometry,
        context: OpenFxContext,
        input_layout: OpenFxInputLayout,
        render_mode: OpenFxRenderMode,
        transport: OpenFxFrameTransport,
        backend: OpenFxRenderBackend,
        viewer_overlay: OpenFxOverlayMode,
        callback_workers: u32,
        parameter_bytes_support: OpenFxBytesSupport,
        opencl_device: Option<OpenFxOpenClDevice>,
        owner_deadline: Option<Instant>,
        owner_checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<PendingOpenFxSession, OpenFxHostError> {
        let host_deadline = Instant::now() + DEADLINE;
        let deadline = owner_deadline.map_or(host_deadline, |owner| owner.min(host_deadline));
        check_owner(owner_checkpoint, deadline)?;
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
                return Ok((Some((inputs, packet)), deferred));
            }
            let Some(ranges) = frame.named_ranges else {
                return Ok((None, None));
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
            .map(|inputs| (Some((inputs, packet)), None))
        })();
        #[cfg(test)]
        if let Some(start) = current_source_staging {
            probe.finish(OpenFxRenderPhase::SourceStaging, start);
        }
        let (named_sources, deferred_current) = match named_sources {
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
            deferred_current,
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
        named_sources: Option<(
            Vec<named_inputs::InitialDelivery>,
            Vec<named_inputs::DeliveredInput>,
        )>,
        input_metadata_bytes: usize,
        action: FrameAction,
        deferred_current: Option<source_frames::SourceFrame<'_>>,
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
        let named_inputs = named_sources
            .map(|(inputs, mut values)| {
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
                Ok::<_, OpenFxHostError>(values.into_boxed_slice())
            })
            .transpose()?;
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
            services,
            budget,
            gui,
            initial_stop,
            probe,
            &mut source_bytes,
            &mut memory_admission,
            &mut suite_grant,
            timing,
            frame.sampling,
            source_count,
            input_metadata_bytes,
            action,
            &mut target_refusal,
            match &request {
                Request::Render { named_inputs, .. } => named_inputs.as_deref(),
                _ => None,
            },
            borrowed_current,
            frame.sources,
            output_owner.as_mut(),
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

    #[allow(clippy::too_many_arguments)]
    fn await_render(
        &mut self,
        services: &mut dyn source_input::RenderOwner,
        budget: &mut question_budget::QuestionExecutionBudget,
        gui: mondrian_effects::EffectProcessorGuiAdmission,
        mut submission_stop: Option<OpenFxHostError>,
        probe: &mut impl ParentProbe,
        held_input_bytes: &mut usize,
        memory_admission: &mut Option<MemoryAdmission>,
        suite_grant: &mut usize,
        timing: &OpenFxRenderTiming,
        sampling: mondrian_core::ImageSampling,
        initial_source_count: usize,
        input_metadata_bytes: usize,
        action: FrameAction,
        target_refusal: &mut Option<mondrian_effects::EffectProcessorHostResourceRefusal>,
        named_inputs: Option<&[named_inputs::DeliveredInput]>,
        borrowed_current: Option<source_frames::SourceFrame<'_>>,
        borrowed_history: &[source_frames::SourceFrame<'_>],
        mut output_owner: Option<&mut NativeOutputAllocation>,
    ) -> Result<Response, OpenFxHostError> {
        use mondrian_effects::{
            EffectProcessorQuestionReply as Reply, EffectProcessorQuestionState as State,
        };
        let purpose = action.wire_purpose();
        self.control.set_nonblocking(true).map_err(control_error)?;
        let allows_expired_retirement = self.render_mode == OpenFxRenderMode::Independent
            && self.backend == OpenFxRenderBackend::Cpu
            && !gui.is_open()
            && !gui.is_user_edited()
            && services.allows_expired_retirement();
        let mut stopped = None;
        let mut cancel_sent = false;
        // Render is committed. Only a partial reply can now leave the
        // control stream unable to carry a matching retirement Cancel.
        let mut progress = PacketWriteProgress::Complete;
        let mut drain_deadline = None;
        let mut progress_revision = 0;
        let mut last_service = 0;
        let render_invocation = self
            .last_invocation
            .checked_add(1)
            .ok_or_else(|| unavailable("native Render invocation exhausted"))?;
        let mut active: Option<ActiveQuestion> = None;
        let mut instance_request_seen = false;
        let mut pending_instance: Option<InstanceClaim> = None;
        let mut instance_refusal = None;
        let mut pending_render: Option<RenderWait> = None;
        let mut render_ordinal = 0u64;
        let mut pending_staging = None;
        let mut regional_cpu_staging = false;
        let mut pending_suite: Option<(u64, usize)> = None;
        let mut last_suite_request = 0u64;
        let initial_suite_grant = self.retained_suite_memory_bytes();
        let mut pending_input: Option<source_input::InputIdentity> = None;
        let mut output_requested = false;
        let mut last_input = 0u64;
        let borrowed_for = |identity: source_input::InputIdentity| {
            if identity.clip != source_input::InputClip::Source {
                return None;
            }
            borrowed_current.filter(|source| identity.time == source.time).or_else(|| {
                borrowed_history.iter().find(|source| identity.time == source.time).copied()
            })
        };
        let output_format = self.input_format;
        let input_contract = |clip: source_input::InputClip| {
            if let Some(inputs) = named_inputs {
                let input = inputs.iter().find(|v| v.clip == clip).ok_or_else(|| {
                    source_input::delivery_error("requested clip has no original input binding")
                })?;
                Ok((
                    OpenFxRenderTiming {
                        first_frame: input.range.first,
                        last_frame: input.range.last,
                        ..timing.clone()
                    },
                    input.sampling,
                    input.format(),
                    Some(input.current),
                ))
            } else if clip == source_input::InputClip::Source {
                Ok((timing.clone(), sampling, output_format, None))
            } else {
                Err(source_input::delivery_error(
                    "named clip cannot use a legacy Source binding",
                ))
            }
        };
        // Every exit clears only its original GUI service, including protocol,
        // native, cancellation and timeout errors. No borrowed native data is
        // retained in the product and no completed DSP invocation is replayed.
        let result = (|| loop {
            // The writer checks the owner even after the final Render byte.
            // Only cancellation enters the synchronous drain.
            if let Some(error) = submission_stop.take() {
                match error {
                    OpenFxHostError::Canceled => stopped = Some(error),
                    _ => return Err(error),
                }
            }
            if stopped.is_none() {
                match services.observe(OpenFxRenderObservation::Checkpoint) {
                    Ok(_) => {}
                    Err(error @ OpenFxHostError::Canceled) => stopped = Some(error),
                    Err(error) => return Err(error),
                }
                self.process.check_liveness()?;
                if stopped.is_none() && budget.check(Instant::now()).is_err() {
                    return Err(OpenFxHostError::DeadlineExceeded);
                }
            }
            if stopped.is_some() && !cancel_sent {
                pending_instance = None;
                pending_render = None;
                let deadline = budget
                    .cancellation_deadline(Instant::now(), RETIRE)
                    .map_err(|_| OpenFxHostError::DeadlineExceeded)?;
                drain_deadline = Some(deadline);
                let request = Request::Cancel { owner: self.owner, sequence: self.sequence };
                self.request_writer.write(
                    &mut self.control,
                    &request,
                    deadline,
                    &mut || {
                        if Instant::now() >= deadline {
                            Err(OpenFxHostError::DeadlineExceeded)
                        } else {
                            Ok(())
                        }
                    },
                    &mut progress,
                )?;
                cancel_sent = true;
                #[cfg(test)]
                probe.event(ProbeEvent::CancelCommitted);
            }
            if let Some(claim) = pending_instance.as_mut()
                && let Some((decision, contention)) = self.process.poll_instance(claim)?
            {
                let policy = claim.policy;
                pending_instance = None;
                instance_refusal = contention;
                let deadline = budget
                    .deadline()
                    .ok_or_else(|| unavailable("instance admission lost its original deadline"))?;
                self.request_writer.write(
                    &mut self.control,
                    &Request::InstanceReply {
                        owner: self.owner,
                        sequence: self.sequence,
                        policy,
                        decision,
                    },
                    deadline,
                    &mut || {
                        check_owner(
                            &mut || {
                                services.observe(OpenFxRenderObservation::Checkpoint).map(|_| ())
                            },
                            deadline,
                        )
                    },
                    &mut progress,
                )?;
                continue;
            }
            if let Some(waiting) = pending_render.as_mut() {
                match waiting.poll() {
                    render_admission::Admission::Granted(lease) => {
                        self.process.render_lease = Some((render_ordinal, lease));
                        pending_render = None;
                        let deadline = budget.deadline().ok_or_else(|| {
                            unavailable("native Render grant has no active deadline")
                        })?;
                        let sent = self.request_writer.write(
                            &mut self.control,
                            &Request::RenderGrant {
                                owner: self.owner,
                                sequence: self.sequence,
                                ordinal: render_ordinal,
                            },
                            deadline,
                            &mut || {
                                check_owner(
                                    &mut || {
                                        services
                                            .observe(OpenFxRenderObservation::Checkpoint)
                                            .map(|_| ())
                                    },
                                    deadline,
                                )
                            },
                            &mut progress,
                        );
                        match sent {
                            Err(error @ OpenFxHostError::Canceled)
                                if progress != PacketWriteProgress::Partial =>
                            {
                                stopped = Some(error);
                            }
                            other => other?,
                        }
                        continue;
                    }
                    render_admission::Admission::DependencyCycle => {
                        stopped = Some(OpenFxHostError::RenderDependencyCycle(
                            self.plugin_identifier.clone(),
                        ));
                        continue;
                    }
                    render_admission::Admission::Occupied => {}
                }
            }
            let deadline = drain_deadline.or_else(|| budget.deadline());
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Err(OpenFxHostError::DeadlineExceeded);
            }
            if stopped.is_none()
                && active.is_none()
                && let Some((previous_bytes, required_bytes)) = pending_staging.take()
            {
                let mut admission = memory_admission.unwrap_or_default();
                let transient = admission
                    .transient_bytes
                    .checked_add(required_bytes - previous_bytes)
                    .ok_or_else(|| invalid("Output staging charge overflows"))?;
                admission.working_bytes = transient
                    .checked_add(*held_input_bytes)
                    .and_then(|bytes| bytes.checked_add(input_metadata_bytes))
                    .ok_or_else(|| invalid("simultaneous input and output storage overflows"))?;
                admission.native_required_bytes = required_bytes;
                let granted = services.acquire_memory(admission.working_bytes)?;
                admission.granted = granted;
                if granted {
                    admission.staging_bytes = required_bytes;
                    admission.transient_bytes = transient;
                }
                *memory_admission = Some(admission);
                match services.observe(OpenFxRenderObservation::Checkpoint) {
                    Ok(_) => {}
                    Err(error @ OpenFxHostError::Canceled) => {
                        stopped = Some(error);
                        continue;
                    }
                    Err(error) => return Err(error),
                }
                let deadline = deadline
                    .ok_or_else(|| unavailable("memory admission lost its original deadline"))?;
                self.request_writer.write(
                    &mut self.control,
                    &Request::MemoryReply {
                        owner: self.owner,
                        sequence: self.sequence,
                        service: MemoryService::OutputStaging { previous_bytes },
                        required_bytes,
                        granted,
                    },
                    deadline,
                    &mut || {
                        check_owner(
                            &mut || {
                                services.observe(OpenFxRenderObservation::Checkpoint).map(|_| ())
                            },
                            deadline,
                        )
                    },
                    &mut progress,
                )?;
                continue;
            }
            if stopped.is_none()
                && active.is_none()
                && let Some((ordinal, required_bytes)) = pending_suite.take()
            {
                let growth = required_bytes.saturating_sub(*suite_grant);
                let output_bytes =
                    memory_admission.map_or(0, |admission| admission.transient_bytes);
                let held = held_input_bytes
                    .checked_add(input_metadata_bytes)
                    .and_then(|bytes| bytes.checked_add(output_bytes))
                    .ok_or_else(|| invalid("simultaneous input and output storage overflows"))?;
                let granted = if growth == 0 {
                    true
                } else if memory_admission.is_some_and(|v| !v.granted && v.transient_bytes != 0) {
                    false
                } else if let Some(required) = held.checked_add(growth) {
                    services.acquire_suite_growth(growth, required)?
                } else {
                    false
                };
                if granted {
                    *suite_grant = (*suite_grant).max(required_bytes);
                }
                let deadline = deadline.ok_or_else(|| {
                    unavailable("suite memory admission lost its active deadline")
                })?;
                self.request_writer.write(
                    &mut self.control,
                    &Request::MemoryReply {
                        owner: self.owner,
                        sequence: self.sequence,
                        service: MemoryService::PluginSuite { ordinal },
                        required_bytes,
                        granted,
                    },
                    deadline,
                    &mut || {
                        check_owner(
                            &mut || {
                                services.observe(OpenFxRenderObservation::Checkpoint).map(|_| ())
                            },
                            deadline,
                        )
                    },
                    &mut progress,
                )?;
                continue;
            }
            if stopped.is_none()
                && active.is_none()
                && let Some(identity) = pending_input.take()
            {
                let deadline = budget
                    .deadline()
                    .ok_or_else(|| unavailable("input resolution has no active budget"))?;
                let domain_bytes = memory_admission.map_or(0, |m| m.transient_bytes);
                let (source_timing, source_sampling, source_format, source_current) =
                    input_contract(identity.clip)?;
                let request = source_input::InputRequest {
                    clip: identity.clip,
                    negotiated: matches!(identity.clip, source_input::InputClip::Named { .. })
                        .then_some((source_format, source_sampling)),
                    time: identity.time,
                    held_native_bytes: held_input_bytes
                        .checked_add(domain_bytes)
                        .and_then(|n| n.checked_add(input_metadata_bytes))
                        .ok_or_else(|| {
                            source_input::delivery_error("held input/output storage overflows")
                        })?,
                    deadline,
                    region: match identity.purpose {
                        source_input::InputPurpose::Region { bounds } => Some(bounds),
                        _ => None,
                    },
                };
                // A producer may fail/cancel while the native getImage call is
                // awaiting this reply. Retain its original error and backing,
                // then use the existing bounded Cancel/terminal handshake so
                // native teardown can finish before process retirement. A
                // partial wire write below remains an immediate retirement.
                let start = probe.start();
                let source = (|| -> Result<_, OpenFxHostError> {
                    let borrowed = borrowed_for(identity);
                    if identity.purpose == source_input::InputPurpose::Geometry {
                        let geometry = if let Some(source) = borrowed {
                            source_input::InputGeometry {
                                time: source.time,
                                x: source.rod.x1,
                                y: source.rod.y1,
                                width: source.rod.x2 - source.rod.x1,
                                height: source.rod.y2 - source.rod.y1,
                                pixel_aspect_ratio: source_sampling.sample_aspect_ratio().to_f64(),
                                canonical_rod: source.canonical_rod,
                            }
                        } else {
                            render_admission::resolve_source(
                                self.process.render_lease.as_ref().map(|(_, lease)| lease),
                                || services.resolve_geometry(request),
                            )?
                        };
                        source_input::check_input_owner(services, deadline)?;
                        geometry
                            .validate_for_clip(
                                identity.time,
                                &source_timing,
                                source_sampling,
                                identity.clip,
                            )
                            .map_err(source_input::classify_delivery_error)?;
                        if let Some(current) = source_current {
                            geometry
                                .validate_against_current(current)
                                .map_err(source_input::classify_delivery_error)?;
                        }
                        return Ok(source_input::InputValue::Geometry(geometry));
                    }
                    let resolved;
                    let (source, selection, returned_bytes) = if let Some(source) = borrowed {
                        // The scalar executor already charges and loans this
                        // complete raster. Admit only the new packed mapping.
                        (source, request.region, 0)
                    } else {
                        let result = render_admission::resolve_source(
                            self.process.render_lease.as_ref().map(|(_, lease)| lease),
                            || services.resolve_input(request),
                        );
                        source_input::check_input_owner(services, deadline)?;
                        resolved = result?;
                        if let Some(current) = source_current {
                            source_input::InputGeometry::from_resolved(identity.time, &resolved)
                                .and_then(|geometry| geometry.validate_against_current(current))
                                .map_err(source_input::classify_delivery_error)?;
                        }
                        if resolved.frame().extent().is_empty() {
                            if request.region.is_some() {
                                return Err(source_input::delivery_error(
                                    "nonempty Source region returned no coverage",
                                ));
                            }
                            let geometry = source_input::admit_absent_input(
                                &resolved,
                                request,
                                &source_timing,
                                source_sampling,
                                source_format,
                                services,
                            )
                            .map_err(source_input::classify_delivery_error)?;
                            return Ok(source_input::InputValue::Absent(geometry));
                        }
                        (
                            source_frames::SourceFrame {
                                time: identity.time,
                                x: resolved.x,
                                y: resolved.y,
                                frame: resolved.frame().view(),
                                rod: resolved.rod,
                                canonical_rod: resolved.canonical_rod,
                            },
                            None,
                            resolved.frame().retained_bytes(),
                        )
                    };
                    let delivery = source_frames::Delivery::acquire_frame(
                        source,
                        identity
                            .clip
                            .frame_domain(&source_timing, source_sampling, source_format)?
                            .with_layout(
                                identity
                                    .layout
                                    .ok_or_else(|| invalid("pixel request lacks native layout"))?,
                            ),
                        selection,
                        source_frames::SourceReuse {
                            scratch: services.image_scratch(),
                            pending: &self.pending_inputs,
                        },
                        #[cfg(target_os = "macos")]
                        Some(
                            self.source_transfer
                                .as_mut()
                                .ok_or_else(|| unavailable("native Source channel is absent"))?,
                        ),
                        &mut |service| match service {
                            source_frames::DeliveryService::Checkpoint => {
                                source_input::check_input_owner(services, deadline).map(|()| true)
                            }
                            source_frames::DeliveryService::Memory(bytes)
                            | source_frames::DeliveryService::ReusableMemory(bytes) => {
                                let required = request
                                    .held_native_bytes
                                    .checked_add(bytes)
                                    .and_then(|n| n.checked_add(returned_bytes))
                                    .ok_or_else(|| {
                                        source_input::delivery_error("input/output grant overflows")
                                    })?;
                                match service {
                                    source_frames::DeliveryService::ReusableMemory(_) => {
                                        services.acquire_reusable_source(bytes, required)
                                    }
                                    _ => services.acquire_memory(required),
                                }
                            }
                        },
                    )
                    .map_err(source_input::classify_delivery_error)?;
                    *held_input_bytes = held_input_bytes
                        .checked_add(delivery.transient_backing_bytes())
                        .ok_or_else(|| invalid("held Source backing overflows"))?;
                    // Publication retains the backing under the committed
                    // Render. An incomplete reply retires that worker.
                    #[cfg(target_os = "windows")]
                    let delivery = delivery.duplicate_for_worker(&self.process.child)?;
                    #[cfg(target_os = "linux")]
                    let delivery = delivery.send_for_callback(
                        &self.process.descriptors,
                        descriptor_channel::InputReply {
                            sequence: self.sequence,
                            service: identity.service,
                        },
                    )?;
                    let source = delivery.publish(
                        #[cfg(target_os = "macos")]
                        self.source_transfer.as_ref(),
                        &mut self.pending_inputs,
                    )?;
                    Ok(match request.region {
                        Some(bounds) => source_input::InputValue::Region { bounds, source },
                        None => source_input::InputValue::Pixels(source),
                    })
                })();
                probe.serviced_input(start);
                let source = match source {
                    Ok(source) => source,
                    Err(error @ (OpenFxHostError::InputFailed(_) | OpenFxHostError::Canceled)) => {
                        stopped = Some(error);
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                self.request_writer.write(
                    &mut self.control,
                    &Request::InputReply {
                        owner: self.owner,
                        sequence: self.sequence,
                        identity,
                        source,
                    },
                    deadline,
                    &mut || source_input::check_input_owner(services, deadline),
                    &mut progress,
                )?;
                continue;
            }
            if stopped.is_none()
                && let Some(question) = active.as_mut()
            {
                match services.observe(OpenFxRenderObservation::Question(&question.question)) {
                    Err(error @ OpenFxHostError::Canceled) => {
                        stopped = Some(error);
                        continue;
                    }
                    Err(error) => return Err(error),
                    Ok(State::Pending) => {}
                    Ok(State::Presented) => {
                        if !question.presented {
                            budget
                                .presented(question.identity, Instant::now())
                                .map_err(|_| OpenFxHostError::DeadlineExceeded)?;
                            question.presented = true;
                        }
                    }
                    Ok(state @ (State::Unavailable | State::Answered(_))) => {
                        let reply = match state {
                            State::Answered(Reply::Yes) => question::QuestionReply::Yes,
                            State::Answered(Reply::No) => question::QuestionReply::No,
                            _ => question::QuestionReply::Dismissed,
                        };
                        // A Yes/No without an actually painted original modal
                        // is not a real user reply and cannot unblock native.
                        let reply =
                            if !question.presented && reply != question::QuestionReply::Dismissed {
                                // The suite cannot invent a user answer. A product
                                // response without actual presentation is Failed;
                                // the plugin may legally continue its Render.
                                question::QuestionReply::Dismissed
                            } else {
                                reply
                            };
                        if question.presented {
                            budget
                                .answered(question.identity, Instant::now())
                                .map_err(|_| OpenFxHostError::DeadlineExceeded)?;
                        }
                        let deadline = budget.deadline().ok_or_else(|| {
                            unavailable("Question reply did not resume its active budget")
                        })?;
                        let request = Request::QuestionReply {
                            owner: self.owner,
                            sequence: self.sequence,
                            identity: question.identity,
                            reply,
                        };
                        self.request_writer.write(
                            &mut self.control,
                            &request,
                            deadline,
                            &mut || {
                                self.process.check(
                                    &mut || {
                                        services
                                            .observe(OpenFxRenderObservation::Checkpoint)
                                            .map(|_| ())
                                    },
                                    deadline,
                                )
                            },
                            &mut progress,
                        )?;
                        let original = active
                            .take()
                            .ok_or_else(|| unavailable("Question reply lost its service"))?;
                        let _ = services
                            .observe(OpenFxRenderObservation::QuestionEnded(&original.question));
                        continue;
                    }
                }
            }
            probe.event(ProbeEvent::PollStep);
            let response = match self.response_reader.step::<Response>(&mut self.control) {
                Ok(Some(response)) => response,
                Ok(None) => {
                    if self.response_reader.made_io_progress() {
                        probe.event(ProbeEvent::ReadMadeProgress);
                        continue;
                    }
                    let wait = deadline.map_or(Duration::from_millis(1), |deadline| {
                        deadline
                            .saturating_duration_since(Instant::now())
                            .min(Duration::from_millis(1))
                    });
                    if !wait.is_zero() {
                        let start = probe.start();
                        // Prepare one private allocation chunk only after an
                        // empty read. The next iteration checks the owner and
                        // reads IPC again before any further preparation.
                        if cfg!(any(target_os = "windows", target_os = "linux"))
                            && stopped.is_none()
                            && active.is_none()
                            && let Some(bytes) = output_owner
                                .as_deref_mut()
                                .and_then(NativeOutputAllocation::prepare_next_pages)
                                .or_else(|| {
                                    self.process
                                        .pending_output
                                        .as_mut()
                                        .and_then(output_image::Pending::prepare_next_pages)
                                })
                        {
                            probe.prepared_output_pages(bytes, start);
                            continue;
                        }
                        pump::wait_readable(&self.control, wait).map_err(control_error)?;
                        probe.slept(wait, start);
                    }
                    continue;
                }
                Err(error) => return Err(error),
            };
            if let Response::RenderNeeded { owner, sequence, ordinal } = response {
                if owner != self.owner
                    || sequence != self.sequence
                    || render_ordinal.checked_add(1) != Some(ordinal)
                    || pending_render.is_some()
                    || self.process.render_lease.is_some()
                    || !self
                        .process
                        .instance_lease
                        .as_ref()
                        .is_some_and(|lease| lease.policy.exclusive_render)
                    || purpose == FramePurpose::OutputDomain
                {
                    return Err(invalid("Render entry lost its current native action"));
                }
                render_ordinal = ordinal;
                if stopped.is_none() {
                    pending_render =
                        Some(RenderWait::new(&self.plugin_identifier, owner, sequence));
                }
                continue;
            }
            if let Response::RenderReturned { owner, sequence, ordinal } = response {
                if owner != self.owner
                    || sequence != self.sequence
                    || !self
                        .process
                        .render_lease
                        .as_ref()
                        .is_some_and(|(active, _)| *active == ordinal)
                {
                    return Err(invalid("Render return lost its current native action"));
                }
                self.process.render_lease = None;
                continue;
            }
            if let Response::DeviceBackingReleased { owner, sequence, bytes } = response {
                if owner != self.owner
                    || sequence != self.sequence
                    || bytes == 0
                    || bytes != self.retained_device_bytes()
                    || output_requested
                {
                    return Err(invalid(
                        "device backing release lost its exact active charge",
                    ));
                }
                services.release_device_backing(bytes)?;
                self.worker_residency.device_bytes = 0;
                continue;
            }
            if let Response::InputNeeded { owner, sequence, identity } = response {
                let (source_timing, _, _, _) = input_contract(identity.clip)?;
                if owner != self.owner
                    || sequence != self.sequence
                    || (!services.resolves_input() && borrowed_for(identity).is_none())
                    || !identity.clip.admitted_by(&self.input_layout)
                    || match (identity.purpose, identity.layout) {
                        (source_input::InputPurpose::Geometry, None) => false,
                        (source_input::InputPurpose::Geometry, Some(_)) | (_, None) => true,
                        (_, Some(layout)) => {
                            !self.input_layout.allows_components(identity.clip, layout.components)
                        }
                    }
                    || last_input.checked_add(1) != Some(identity.service)
                    || identity.service
                        > source_input::MAX_INPUT_SERVICES * self.input_layout.input_count() as u64
                    || !identity.clip.admits_request_time(&source_timing, identity.time)
                    || matches!(identity.purpose, source_input::InputPurpose::Region { bounds } if !bounds.valid() || bounds.is_empty())
                    || (self.backend != OpenFxRenderBackend::Cpu
                        && (identity.service != 1
                            || identity.clip != source_input::InputClip::Source
                            || identity.time != source_timing.frame
                            || identity.purpose != source_input::InputPurpose::Pixels
                            || !identity.layout.is_some_and(|layout| {
                                layout.components == OpenFxClipComponent::Rgba
                                    && matches!(
                                        layout.depth,
                                        NativePixelDepth::Float | NativePixelDepth::Half
                                    )
                            })))
                    || pending_input.is_some()
                    || memory_admission.is_some_and(|m| !m.granted)
                {
                    return Err(unavailable(
                        "input request lost its exact current work identity",
                    ));
                }
                if identity.service as usize
                    > 2 * (256 * self.input_layout.input_count() - initial_source_count)
                {
                    return Err(source_input::delivery_error(
                        "additional Source value count exceeds policy",
                    ));
                }
                last_input = identity.service;
                if stopped.is_none() {
                    pending_input = Some(identity);
                }
                continue;
            }
            if let Response::OutputNeeded { owner, sequence, spec, reusable_device_bytes } =
                response
            {
                if owner != self.owner
                    || sequence != self.sequence
                    || purpose.image_coverage().is_none()
                    || output_requested
                    || self.process.pending_output.is_some()
                    || memory_admission.is_some()
                    || active.is_some()
                {
                    return Err(unavailable(
                        "complete-image allocation lost its current work identity",
                    ));
                }
                purpose.image_coverage().expect("image target guard").validate_spec(spec)?;
                spec.validate_backend(self.backend)?;
                if spec.is_empty() || spec.sampling() != sampling {
                    return Err(unavailable("invalid complete-image allocation grid"));
                }
                spec.origin(self.height)?;
                output_requested = true;
                if stopped.is_some() {
                    continue;
                }
                let device_bytes = spec.backend_bytes();
                let resident_device_bytes = self.retained_device_bytes();
                if reusable_device_bytes != 0
                    && (reusable_device_bytes != resident_device_bytes
                        || reusable_device_bytes != device_bytes)
                {
                    return Err(invalid(
                        "device reuse does not match the settled charge and target",
                    ));
                }
                if device_bytes != 0 && reusable_device_bytes != resident_device_bytes {
                    return Err(invalid(
                        "new device storage requested before releasing incompatible backing",
                    ));
                }
                #[cfg(any(target_os = "linux", target_os = "windows"))]
                let opencl_output = services.opencl_output();
                let storage = output_image::TargetStorage::plan(
                    &spec,
                    action,
                    self.height,
                    self.input_format.with_alpha(spec.alpha()),
                    #[cfg(any(target_os = "linux", target_os = "windows"))]
                    opencl_output.as_ref(),
                )?;
                let backing_charge = storage.backing_charge()?;
                let scratch = services.image_scratch();
                let backing = scratch
                    .as_ref()
                    .filter(|_| storage.is_raster())
                    .and_then(|scratch| scratch.borrow_output(spec.raster_byte_len()));
                let already_charged = backing.as_ref().is_some_and(|(_, charged)| *charged);
                let (transferred_bytes, cpu_copy_bytes) = if storage.is_raster() {
                    let bytes = spec.graph_pixel_bytes();
                    (bytes, bytes)
                } else {
                    (backing_charge, 0)
                };
                let uncharged_bytes = spec
                    .required_bytes_with_backing(backing_charge, cpu_copy_bytes)?
                    - if already_charged { backing_charge } else { 0 }
                    - reusable_device_bytes;
                let mut admission = MemoryAdmission::price(
                    spec.raster_byte_len(),
                    uncharged_bytes,
                    storage.output_copy_scratch_charge(),
                    *held_input_bytes,
                    input_metadata_bytes,
                    transferred_bytes,
                )?;
                let retained_raster_bytes =
                    scratch.as_ref().map_or(0, |slot| slot.retained_bytes());
                let retain_as = scratch.filter(|scratch| {
                    storage.is_raster()
                        && backing.is_none()
                        && scratch.can_allocate_output(backing_charge)
                });
                let new_raster_bytes = if retain_as.is_some() {
                    backing_charge
                } else {
                    0
                };
                let retain_device = device_bytes != 0
                    && storage.allows_device_retention()
                    && device_bytes
                        .saturating_add(retained_raster_bytes)
                        .saturating_add(new_raster_bytes)
                        .saturating_add(self.retained_curve_bytes())
                        <= services.reusable_backing_limit();
                // For a matching loan the device charge is already active.
                let new_device_bytes = if retain_device {
                    device_bytes - reusable_device_bytes
                } else {
                    0
                };
                let admitted = if new_raster_bytes != 0 || new_device_bytes != 0 {
                    services.acquire_reusable_image_output(
                        transferred_bytes,
                        admission.working_bytes,
                        new_raster_bytes,
                        if retain_device { device_bytes } else { 0 },
                    )?
                } else if services
                    .acquire_image_output(transferred_bytes, admission.working_bytes)?
                {
                    source_input::ImageBackingAdmission::Transient
                } else {
                    source_input::ImageBackingAdmission::Refused
                };
                let retain_as = retain_as
                    .filter(|_| admitted == source_input::ImageBackingAdmission::Retained)
                    .map(|scratch| (scratch, backing_charge));
                let deadline = budget
                    .deadline()
                    .ok_or_else(|| unavailable("complete-image target lost deadline"))?;
                let pending = if admitted != source_input::ImageBackingAdmission::Refused {
                    match storage.acquire(
                        backing.map(|(view, _)| view),
                        retain_as,
                        services,
                        deadline,
                    ) {
                        Ok(target) => Some(target),
                        Err(OpenFxHostError::HostResourceRefused(refusal)) => {
                            *target_refusal = Some(refusal);
                            None
                        }
                        Err(error @ OpenFxHostError::Canceled) => {
                            stopped = Some(error);
                            continue;
                        }
                        Err(error) => return Err(error),
                    }
                } else {
                    drop(storage);
                    None
                };
                let mut checkpoint = || {
                    check_owner(
                        &mut || services.observe(OpenFxRenderObservation::Checkpoint).map(|_| ()),
                        deadline,
                    )
                };
                match checkpoint() {
                    Ok(()) => {}
                    Err(error @ OpenFxHostError::Canceled) => {
                        stopped = Some(error);
                        continue;
                    }
                    Err(error) => return Err(error),
                }
                // Install ownership before sending any native handles.
                self.process.pending_output = pending;
                let target = if let Some(pending) = self.process.pending_output.as_ref() {
                    pending.reply(
                        #[cfg(target_os = "macos")]
                        self.source_transfer.as_mut().ok_or_else(|| {
                            unavailable("native frame descriptor channel is absent")
                        })?,
                        #[cfg(target_os = "linux")]
                        &self.process.descriptors,
                        #[cfg(target_os = "linux")]
                        self.sequence,
                        #[cfg(target_os = "windows")]
                        &self.process.child,
                    )?
                } else {
                    output_image::TargetReply::Refused
                };
                let retain_device = retain_device
                    && self.process.pending_output.is_some()
                    && (new_device_bytes == 0
                        || admitted == source_input::ImageBackingAdmission::Retained);
                admission.retained_device_bytes = if retain_device { device_bytes } else { 0 };
                admission.granted = self.process.pending_output.is_some();
                if !admission.granted {
                    admission.transient_bytes = 0;
                }
                regional_cpu_staging = admission.granted
                    && self.backend == OpenFxRenderBackend::Cpu
                    && spec.needs_cpu_staging();
                *memory_admission = Some(admission);
                let written = self.request_writer.write(
                    &mut self.control,
                    &Request::OutputReply {
                        owner: self.owner,
                        sequence: self.sequence,
                        spec,
                        target,
                        retain_device,
                    },
                    deadline,
                    &mut checkpoint,
                    &mut progress,
                );
                #[cfg(all(test, any(target_os = "linux", target_os = "windows")))]
                if progress == PacketWriteProgress::Complete
                    && self
                        .process
                        .pending_output
                        .as_ref()
                        .is_some_and(|output| output.external_spec().is_some())
                {
                    probe.event(ProbeEvent::ExternalOutputReplyCommitted);
                }
                match written {
                    Err(error @ OpenFxHostError::Canceled)
                        if progress == PacketWriteProgress::Complete =>
                    {
                        // The reply is already on the stream. The original
                        // worker can now consume Cancel and settle its loan.
                        stopped = Some(error);
                    }
                    other => other?,
                }
                continue;
            }
            if let Response::InstanceNeeded { owner, sequence, policy } = response {
                if owner != self.owner || sequence != self.sequence || instance_request_seen {
                    return Err(unavailable(
                        "instance request lost its current native action",
                    ));
                }
                instance_request_seen = true;
                if stopped.is_none() {
                    pending_instance =
                        Some(InstanceClaim::new(&self.plugin_identifier, policy, owner));
                }
                continue;
            }
            if let Response::MemoryNeeded { owner, sequence, service, required_bytes } = response {
                if let MemoryService::PluginSuite { ordinal } = service {
                    if owner != self.owner
                        || sequence != self.sequence
                        || !services.meters_suite_memory()
                        || required_bytes == 0
                        || last_suite_request.checked_add(1) != Some(ordinal)
                        || pending_suite.is_some()
                        || pending_staging.is_some()
                    {
                        return Err(unavailable(
                            "suite memory lost its current allocation request",
                        ));
                    }
                    last_suite_request = ordinal;
                    if stopped.is_none() {
                        pending_suite = Some((ordinal, required_bytes));
                    }
                    continue;
                }
                let MemoryService::OutputStaging { previous_bytes } = service else {
                    return Err(unavailable("unrecognized transient memory request"));
                };
                let valid_staging = match (purpose, *memory_admission) {
                    (_, Some(prior))
                        if regional_cpu_staging
                            || (purpose == FramePurpose::Pixels && previous_bytes != 0) =>
                    {
                        prior.granted
                            && previous_bytes == prior.staging_bytes
                            && required_bytes > previous_bytes
                            && self.backend == OpenFxRenderBackend::Cpu
                            && valid_transient_raster_bytes(required_bytes)
                    }
                    (FramePurpose::Pixels, None) => {
                        previous_bytes == 0
                            && self
                                .backend
                                .admits_viewport_transient(required_bytes, self.frame_bytes)
                    }
                    _ => false,
                };
                if owner != self.owner
                    || sequence != self.sequence
                    || !valid_staging
                    || pending_staging.is_some()
                    || pending_suite.is_some()
                {
                    return Err(unavailable(
                        "transient allocation lost its current bounded work identity",
                    ));
                }
                if stopped.is_none() {
                    pending_staging = Some((previous_bytes, required_bytes));
                }
                continue;
            }
            if let Response::Question { owner, sequence, identity, text } = response {
                if owner != self.owner
                    || sequence != self.sequence
                    || identity.invocation != render_invocation
                    || identity.native_owner == 0
                    || identity.service <= last_service
                    || self.native_owner.is_some_and(|old| old != identity.native_owner)
                    || !gui.is_open()
                    || !gui.allows_question()
                    || text.kind() != mondrian_effects::EffectProcessorNoticeKind::Information
                    || active.is_some()
                {
                    return Err(unavailable(
                        "Question lost its exact current GUI/native work identity",
                    ));
                }
                last_service = identity.service;
                self.native_owner = Some(identity.native_owner);
                if stopped.is_some() {
                    continue;
                }
                let id = mondrian_effects::EffectProcessorQuestionId::new(
                    identity.native_owner,
                    identity.invocation,
                    identity.service,
                )
                .ok_or_else(|| unavailable("Question service coordinates are invalid"))?;
                active = Some(ActiveQuestion {
                    identity,
                    presented: false,
                    question: mondrian_effects::EffectProcessorLiveQuestion {
                        owner: self.owner,
                        origin: mondrian_effects::EffectProcessorExecutionOrigin::SupervisedChild {
                            process_id: self.process_id,
                        },
                        id,
                        text,
                    },
                });
                continue;
            }
            if let Response::Progress { owner, sequence, revision, native_owner, progress } =
                response
            {
                if owner != self.owner
                    || sequence != self.sequence
                    || revision <= progress_revision
                    || native_owner == 0
                    || self.native_owner.is_some_and(|old| old != native_owner)
                    || progress.generation() < self.progress_generation
                {
                    return Err(unavailable(
                        "live progress lost its exact native work identity",
                    ));
                }
                probe.event(ProbeEvent::ProgressPacket);
                progress_revision = revision;
                self.progress_generation = progress.generation();
                self.native_owner = Some(native_owner);
                if stopped.is_none() {
                    match services.observe(OpenFxRenderObservation::Checkpoint) {
                        Ok(_) => {}
                        Err(error @ OpenFxHostError::Canceled) => stopped = Some(error),
                        Err(error) => return Err(error),
                    }
                }
                if stopped.is_none() {
                    let progress = mondrian_effects::EffectProcessorLiveProgress {
                        owner: self.owner,
                        origin: mondrian_effects::EffectProcessorExecutionOrigin::SupervisedChild {
                            process_id: self.process_id,
                        },
                        native_owner,
                        invocation: render_invocation,
                        revision,
                        progress,
                    };
                    match services.observe(OpenFxRenderObservation::Progress(progress)) {
                        Ok(_) => {}
                        Err(error @ OpenFxHostError::Canceled) => stopped = Some(error),
                        Err(error) => return Err(error),
                    }
                }
                continue;
            }
            if stopped.is_some() {
                if !self.release_settled_frame_backing(&response, false) {
                    return Err(unavailable("cancel completion lost its current work"));
                }
                if matches!(response, Response::Canceled { actions_closed: true, .. }) {
                    self.process.state = ProcessState::Retiring;
                    self.stopped_retirement = Some(StoppedRenderRetirement {
                        deadline: Instant::now() + RETIRE,
                        transient_bytes: *suite_grant - initial_suite_grant,
                        phase: StoppedRenderPhase::ActionsClosed {
                            allow_deferral: allows_expired_retirement,
                        },
                    });
                }
                return Ok(response);
            }
            if active.is_some()
                || pending_input.is_some()
                || pending_render.is_some()
                || pending_instance.is_some()
            {
                return Err(unavailable(
                    "native completed while its Question was unacknowledged",
                ));
            }
            if let Response::Rejected { sequence, status: INSTANCE_BUSY } = response
                && sequence == self.sequence
            {
                let class_origin = instance_refusal.ok_or_else(|| {
                    invalid("native instance refusal lost the blocking class identity")
                })?;
                if !self.release_settled_frame_backing(&response, false) {
                    return Err(invalid(
                        "native instance refusal lost its terminal ownership",
                    ));
                }
                return Err(OpenFxHostError::SingleInstanceBusy {
                    identifier: self.plugin_identifier.clone(),
                    class_origin,
                });
            }
            return Ok(response);
        })();
        if let Some(original) = active.take() {
            let _ = services.observe(OpenFxRenderObservation::QuestionEnded(&original.question));
        }
        if (stopped.is_some() || result.is_err())
            && let Some((_, lease)) = &self.process.render_lease
        {
            lease.detach();
        }
        // Once selected, the owner's stop is authoritative across the entire
        // drain. Preserve child/transport observation for retirement, but
        // never publish the drain response or attribute its error to DSP.
        if let Some(reason) = stopped {
            if let Err(error) = result {
                tracing::debug!(pid = %self.process_id, %error, "OpenFX stop drain ended with an error");
            }
            return Err(reason);
        }
        if matches!(result, Err(OpenFxHostError::DeadlineExceeded))
            && progress != PacketWriteProgress::Partial
        {
            self.mark_expired_retirement(
                budget,
                allows_expired_retirement,
                *held_input_bytes,
                input_metadata_bytes,
                *memory_admission,
                *suite_grant - initial_suite_grant,
            );
        }
        result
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
        let created = if let Some(inputs) = native_inputs {
            NativeSession::create_named(
                prepare.owner,
                prepare.context,
                binary,
                bundle,
                identifier,
                (prepare.plugin.version_major, prepare.plugin.version_minor),
                nominal_bytes,
                &info,
                inputs,
                &native,
                &shared.native_control(),
                prepare.render_mode,
                prepare.backend,
                prepare.viewer_overlay,
                prepare.callback_workers,
                if prepare.parameter_bytes_support != OpenFxBytesSupport::Disabled {
                    parameter_bytes::NATIVE_PEAK_BYTES
                } else {
                    0
                },
                prepare.opencl_device,
            )
        } else {
            NativeSession::create_in_context(
                prepare.owner,
                prepare.context,
                binary,
                bundle,
                identifier,
                (prepare.plugin.version_major, prepare.plugin.version_minor),
                input,
                &info,
                &native,
                prepare.render_mode,
                prepare.backend,
                prepare.viewer_overlay,
                prepare.callback_workers,
                if prepare.parameter_bytes_support != OpenFxBytesSupport::Disabled {
                    parameter_bytes::NATIVE_PEAK_BYTES
                } else {
                    0
                },
                prepare.opencl_device,
                Some(&shared.native_control()),
            )
        };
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
mod tests {
    use super::*;

    #[test]
    fn output_charge_includes_copy_scratch_for_admission_and_later_borrows() {
        let native = 64;
        let backing = 128;
        let copy_scratch = 96;
        let input = 48;
        let metadata = 16;
        let admission =
            MemoryAdmission::price(native, backing, copy_scratch, input, metadata, backing)
                .unwrap();
        assert_eq!(admission.native_required_bytes, native);
        assert_eq!(admission.transient_bytes, backing + copy_scratch);
        assert_eq!(
            admission.working_bytes,
            backing + copy_scratch + input + metadata
        );
        assert!(!admission.granted);
    }

    #[test]
    fn output_charge_checks_capacity_floor_and_rejects_overflow() {
        let transferred = 256;
        let admission = MemoryAdmission::price(128, 0, 0, 48, 16, transferred).unwrap();
        assert_eq!(admission.working_bytes, transferred);
        assert_eq!(admission.transient_bytes, 0);
        assert!(MemoryAdmission::price(128, usize::MAX, 1, 0, 0, 0).is_err());
        assert!(MemoryAdmission::price(128, 1, 0, usize::MAX, 0, 0).is_err());
    }

    #[test]
    fn startup_keeps_completed_parent_verification() {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("selection.ofx");
        fs::write(&binary, []).unwrap();
        let selected = VerifiedBinaryContent::empty_fixture();
        let mut original = StartupBinaryVerification::Unstarted;
        original.advance(&binary, selected, &mut || Ok(())).unwrap();
        assert!(matches!(original, StartupBinaryVerification::Verified(_)));

        let missing = dir.path().join("missing.ofx");
        original
            .advance(&missing, selected, &mut || {
                panic!("completed proof is not reopened")
            })
            .unwrap();
        assert!(StartupBinaryVerification::Unstarted
            .advance(&missing, selected, &mut || Ok(()))
            .is_err());
        assert!(selected.matches(&missing).is_err());
    }

    #[test]
    fn worker_render_binary_verification_stops_between_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("Selection.ofx.bundle");
        let Some(native) = crate::openfx_adapter::fixture_native_directory(&bundle) else {
            return;
        };
        let binary = native.join("selection.ofx");
        let bytes = vec![0xa5; 2 * 64 * 1024 + 1];
        fs::write(&binary, &bytes).unwrap();
        let binary = fs::canonicalize(binary).unwrap();
        let expected = VerifiedBinaryContent::Blake3(*blake3::hash(&bytes).as_bytes());
        let fallback = ResidentBinary::without_held_proof(binary.clone(), expected);

        assert!(verify_render_worker_binary(&fallback, &binary, || false).is_err());
        let mut completed_checkpoints = 0;
        verify_render_worker_binary(&fallback, &bundle, || {
            completed_checkpoints += 1;
            false
        })
        .unwrap();
        let mut canceled_checkpoints = 0;
        let result = verify_render_worker_binary(&fallback, &bundle, || {
            canceled_checkpoints += 1;
            canceled_checkpoints == completed_checkpoints - 1
        });
        assert!(matches!(result, Err(OpenFxHostError::Canceled)));
        assert!(canceled_checkpoints < completed_checkpoints);
        fs::write(&binary, vec![0x5a; bytes.len()]).unwrap();
        assert!(verify_render_worker_binary(&fallback, &bundle, || false).is_err());
    }

    #[test]
    fn expired_preparation_deadline_precedes_binary_validation() {
        use mondrian_effects::{EffectColorDomain, EffectValueFormat, EffectWorkingPrecision};

        let plugin = OpenFxPluginDescriptor {
            identifier: "mondrian.test.expired".into(),
            api_version: 1,
            version_major: 1,
            version_minor: 0,
        };
        let inspection = OpenFxBinaryInspection::metadata_fixture(
            PathBuf::new(),
            String::new(),
            vec![plugin.clone()],
        );
        let result = OpenFxFilterSession::prepare_selected_for_render(
            Path::new(""),
            &inspection,
            &plugin,
            1,
            1,
            EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            EffectProjectGeometry::new(1, 1, mondrian_core::SampleAspectRatio::SQUARE).unwrap(),
            OpenFxContext::Filter,
            OpenFxInputLayout::Source,
            OpenFxRenderMode::Independent,
            OpenFxFrameTransport::Viewport,
            OpenFxRenderBackend::Cpu,
            OpenFxOverlayMode::EFFECT_SCHEMA,
            Some(Instant::now()),
            &mut || Ok(()),
        );
        assert!(matches!(result, Err(OpenFxHostError::DeadlineExceeded)));
    }

    #[test]
    fn startup_connection_keeps_blocking_packet_io() {
        let mut listener = ResidentConnectionListener::bind_local().unwrap();
        let address = listener.local_addr().unwrap();
        let client = thread::spawn(move || {
            let mut client = TcpStream::connect(address).unwrap();
            client.write_all(b"ready").unwrap();
        });
        let mut server = listener
            .accept_until(Instant::now() + Duration::from_secs(5), || Ok(()))
            .unwrap();
        configure(&server, Duration::from_secs(5)).unwrap();
        let mut payload = [0; 5];
        std::io::Read::read_exact(&mut server, &mut payload).unwrap();
        client.join().unwrap();
        assert_eq!(&payload, b"ready");
    }

    #[test]
    fn startup_connection_transfers_the_socket_before_another_checkpoint() {
        let mut listener = ResidentConnectionListener::bind_local().unwrap();
        let _peer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let mut checkpoints = 0;
        let result = listener.accept_until(Instant::now() + Duration::from_secs(5), || {
            checkpoints += 1;
            if checkpoints == 1 {
                Ok(())
            } else {
                Err(OpenFxHostError::Canceled)
            }
        });
        assert_eq!(
            result.unwrap().peer_addr().unwrap(),
            _peer.local_addr().unwrap()
        );
        assert_eq!(checkpoints, 1);
    }

    #[test]
    fn startup_connection_keeps_a_queued_peer_for_a_live_wait() {
        let mut listener = ResidentConnectionListener::bind_local().unwrap();
        let peer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let result = listener.accept_until(Instant::now(), || Ok(()));
        assert!(matches!(result, Err(OpenFxHostError::DeadlineExceeded)));
        let accepted = listener
            .accept_until(Instant::now() + Duration::from_secs(5), || Ok(()))
            .unwrap();
        assert_eq!(accepted.peer_addr().unwrap(), peer.local_addr().unwrap());
    }
    fn empty_feedback() -> mondrian_effects::EffectProcessorFeedbackSnapshot {
        mondrian_effects::EffectProcessorFeedbackSnapshot::new(1, 1, 0, None, None, Vec::new())
            .expect("bounded empty protocol fixture")
    }

    #[test]
    #[ignore = "requires normal Product and released Natron Misc binary"]
    fn published_invert_repeated_residents_render_and_exit() {
        use super::ingress_owner_boundary_tests::{StopAt, StopDuringRender};
        use mondrian_effects::{
            EffectColorDomain, EffectFrameExtent, EffectProcessorControl,
            EffectProcessorQuestionState, EffectProjectGeometry, EffectValueFormat,
            EffectWorkingPrecision,
        };

        struct ReplacementOwner<'a>(EffectProcessorControl<'a>);
        impl source_input::RenderOwner for ReplacementOwner<'_> {
            fn observe(
                &mut self,
                _: OpenFxRenderObservation<'_>,
            ) -> Result<EffectProcessorQuestionState, OpenFxHostError> {
                self.0.check().map_err(|_| OpenFxHostError::Canceled)?;
                Ok(EffectProcessorQuestionState::Unavailable)
            }

            fn acquire_memory(&mut self, _: usize) -> Result<bool, OpenFxHostError> {
                Ok(true)
            }

            fn stop_reason(&self) -> Option<EffectProcessorStopReason> {
                self.0.stop_reason()
            }
        }

        let material = |key| PathBuf::from(std::env::var_os(key).expect(key));
        let product = material("MONDRIAN_OPENFX_TEST_HELPER");
        let misc = material("MONDRIAN_OPENFX_INVERT_BINARY");
        let inspection = crate::openfx_adapter::inspect_openfx_binary(&product, &misc).unwrap();
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightCoverage,
        );
        let geometry =
            EffectProjectGeometry::new(2, 1, mondrian_core::SampleAspectRatio::SQUARE).unwrap();
        let parameters = [
            ("NatronOfxParamProcessR", true),
            ("NatronOfxParamProcessG", true),
            ("NatronOfxParamProcessB", true),
            ("NatronOfxParamProcessA", false),
            ("premult", false),
        ]
        .into_iter()
        .map(|(name, value)| {
            (
                name.to_owned(),
                OpenFxParameterBinding::constant(OpenFxParameterValue::Boolean(value)),
            )
        })
        .collect();
        let launch = |selected: &OpenFxBinaryInspection| {
            OpenFxFilterSession::launch_selected_for_render(
                &product,
                selected,
                selected.unique_plugin("net.sf.openfx.Invert").unwrap(),
                2,
                1,
                format,
                geometry,
                OpenFxContext::Filter,
                OpenFxInputLayout::for_context(OpenFxContext::Filter).unwrap(),
                OpenFxRenderMode::Independent,
                OpenFxFrameTransport::Viewport,
                OpenFxRenderBackend::Cpu,
                OpenFxOverlayMode::EFFECT_SCHEMA,
                2,
                OpenFxBytesSupport::Disabled,
                None,
                None,
                &mut || Ok(()),
            )
        };
        let mut previous_owner = None;
        for cycle in 0..11 {
            let replacement = cycle >= 8;
            let case = if replacement { cycle - 7 } else { cycle % 4 };
            let mut session = if case == 0 {
                OpenFxFilterSession::prepare(
                    &product,
                    &inspection,
                    "net.sf.openfx.Invert",
                    2,
                    1,
                    format,
                    geometry,
                    &mut || Ok(()),
                )
                .unwrap()
            } else {
                let pending = launch(&inspection).unwrap();
                let owner = pending.prepare.owner;
                let pid = pending.process().child.id();
                let bound = pending.host_deadline;
                let pending = match case {
                    2 => pending.accept_connection(None, &mut || Ok(())).unwrap(),
                    3 => pending.prepare_connection(None, &mut || Ok(())).unwrap(),
                    _ => pending,
                };
                let phase_matches = |session: &PendingOpenFxSession| {
                    matches!(
                        (case, &session.endpoint),
                        (1, StartupEndpoint::Listening(_))
                            | (
                                2,
                                StartupEndpoint::Connected(ConnectedResidentEndpoint {
                                    stage: StartupStage::Authenticate,
                                    ..
                                })
                            )
                            | (
                                3,
                                StartupEndpoint::Connected(ConnectedResidentEndpoint {
                                    stage: StartupStage::AwaitReady,
                                    ..
                                })
                            )
                    )
                };
                assert!(phase_matches(&pending));
                let interrupt_read = cycle == 3;
                let deadline = Instant::now()
                    + if interrupt_read {
                        Duration::from_secs(1)
                    } else {
                        Duration::ZERO
                    };
                let mut checkpoints = 0;
                let OpenFxStartup::Waiting(pending) = pending
                    .advance((!replacement).then_some(deadline), &mut || {
                        if replacement {
                            return Err(OpenFxHostError::PreparationReplaced);
                        }
                        checkpoints += 1;
                        if interrupt_read && checkpoints == 3 {
                            thread::sleep(deadline.saturating_duration_since(Instant::now()));
                        }
                        Ok(())
                    })
                    .unwrap()
                else {
                    panic!("a frame stop must leave the original startup pending");
                };
                assert_eq!(pending.host_deadline, bound);
                assert!(match pending.binary_verification {
                    StartupBinaryVerification::Unstarted => !interrupt_read,
                    StartupBinaryVerification::Reading { .. } => interrupt_read,
                    StartupBinaryVerification::Verified(_) => false,
                });
                assert!(phase_matches(&pending));
                let OpenFxStartup::Ready(session) = pending.advance(None, &mut || Ok(())).unwrap()
                else {
                    panic!("a live owner must finish the original startup");
                };
                assert_eq!(session.processor_owner(), owner);
                assert_eq!(session.worker_process_id(), pid);
                session
            };
            let process_id = session.worker_process_id();
            let owner = session.processor_owner();
            assert_ne!(Some(owner), previous_owner);
            previous_owner = Some(owner);
            assert!(session.process.child.try_wait().unwrap().is_none());

            let mut previous_frame: Option<OpenFxNativeFrameIdentity> = None;
            for (index, frame) in [0.0, 3.0, 1.0].into_iter().enumerate() {
                let pixels = [
                    [0.125 * (index + 1) as f32, 0.25, 0.75, 0.5],
                    [0.75, 0.5, 0.25, 1.0],
                ];
                let input = EffectFloatFrame::from_pixels(
                    EffectFrameExtent::new(2, 1),
                    format,
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    pixels.to_vec(),
                )
                .unwrap();
                let timing = OpenFxRenderTiming {
                    frame,
                    frame_rate: 24.0,
                    first_frame: 0.0,
                    last_frame: 4.0,
                };
                let sequence = session.sequence;
                let expired = session.render_observed(
                    &timing,
                    &parameters,
                    &input,
                    Some(Instant::now()),
                    mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                    &mut |_| Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable),
                );
                assert!(matches!(expired, Err(OpenFxHostError::DeadlineExceeded)));
                assert_eq!(session.sequence, sequence);
                assert!(session.process.child.try_wait().unwrap().is_none());
                assert_eq!(session.idle_reuse_sequence(), Some(sequence));
                assert!(session.take_feedback().is_none());
                if cycle == 0 || (index == 0 && replacement) {
                    let last_invocation = session.last_invocation;
                    let staged = std::cell::Cell::new(false);
                    let mut checkpoint =
                        || staged.get().then_some(EffectProcessorStopReason::FrameReplaced);
                    let mut services =
                        ReplacementOwner(EffectProcessorControl::new(&mut checkpoint));
                    let replaced = session.render_owned(
                        &timing,
                        &parameters,
                        FrameRequest::image(&input),
                        None,
                        RenderObservation {
                            owner: &mut services,
                            gui: mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                            probe: &mut StopDuringRender {
                                reached: &staged,
                                at: StopAt::RequestStaged,
                            },
                        },
                        reserve_native_output,
                    );
                    assert!(staged.get(), "the frame reached submission");
                    assert!(
                        matches!(replaced, Err(OpenFxHostError::Canceled)),
                        "{replaced:?}"
                    );
                    assert_eq!(
                        services.0.stop_reason(),
                        Some(EffectProcessorStopReason::FrameReplaced)
                    );
                    assert_eq!(session.idle_reuse_sequence(), Some(sequence));
                    assert_eq!(session.last_invocation, last_invocation);
                    assert_eq!(session.worker_process_id(), process_id);
                    assert!(session.process.child.try_wait().unwrap().is_none());
                    assert!(session.take_feedback().is_none());
                }
                if cycle == 0 && index == 1 {
                    let last_invocation = session.last_invocation;
                    let admitted = std::cell::Cell::new(false);
                    let mut checkpoint =
                        || admitted.get().then_some(EffectProcessorStopReason::FrameReplaced);
                    let mut services =
                        ReplacementOwner(EffectProcessorControl::new(&mut checkpoint));
                    let replaced = session.render_owned(
                        &timing,
                        &parameters,
                        FrameRequest::image(&input),
                        None,
                        RenderObservation {
                            owner: &mut services,
                            gui: mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                            probe: &mut StopDuringRender {
                                reached: &admitted,
                                at: StopAt::OutputAdmission(None),
                            },
                        },
                        reserve_native_output,
                    );
                    assert!(admitted.get(), "native output reached admission");
                    assert!(
                        matches!(replaced, Err(OpenFxHostError::Canceled)),
                        "{replaced:?}"
                    );
                    assert_eq!(
                        services.0.stop_reason(),
                        Some(EffectProcessorStopReason::FrameReplaced)
                    );
                    assert_eq!(session.last_invocation, last_invocation + 1);
                    assert_eq!(session.idle_reuse_sequence(), Some(sequence + 1));
                    assert!(session.take_feedback().is_none());
                }
                let rendered =
                    session.render(&timing, &parameters, &input, &mut || Ok(())).unwrap();
                let expected = pixels.map(|[r, g, b, a]| [1.0 - r, 1.0 - g, 1.0 - b, a]);
                assert_eq!(rendered.pixels(), &expected);

                let feedback = session.take_feedback().expect("actual render feedback");
                let current = OpenFxNativeFrameIdentity::from_feedback(&feedback).unwrap();
                assert_eq!(session.idle_reuse_sequence(), Some(session.sequence));
                assert_eq!(current.owner, owner);
                assert_eq!(current.process_id.get(), process_id);
                if let Some(previous) = previous_frame {
                    assert!(previous.same_instance(current));
                    assert!(current.invocation > previous.invocation);
                }
                previous_frame = Some(current);
            }

            let result = session.shutdown();
            assert_eq!(
                session.process.state,
                ProcessState::Settled,
                "cycle {cycle}: {result:?}"
            );
            assert_eq!(session.process.child.id(), process_id);
            result.unwrap_or_else(|error| panic!("cycle {cycle}, child {process_id}: {error}"));
            assert!(session.process.child.try_wait().unwrap().unwrap().success());
            session.shutdown().expect("repeated close on the settled session");
        }

        let temp = tempfile::tempdir().unwrap();
        let original_bundle = bundle_for_binary(&inspection.binary_path).unwrap();
        let relative = inspection.binary_path.strip_prefix(&original_bundle).unwrap();
        let copy = temp.path().join(original_bundle.file_name().unwrap()).join(relative);
        std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
        std::fs::copy(&inspection.binary_path, &copy).unwrap();
        let mut copied_inspection = inspection;
        copied_inspection.binary_path = copy.canonicalize().unwrap();
        let await_child = || {
            let mut pending = launch(&copied_inspection)
                .unwrap()
                .prepare_connection(None, &mut || Ok(()))
                .unwrap();
            let deadline = pending.host_deadline;
            let StartupEndpoint::Connected(worker) = &mut pending.endpoint else {
                panic!("Prepare must reach the original worker");
            };
            worker.await_ready(&pending.prepare.nonce, deadline, &mut || Ok(())).unwrap();
            assert!(matches!(
                pending.binary_verification,
                StartupBinaryVerification::Unstarted
            ));
            pending
        };
        let prepare = || {
            OpenFxFilterSession::prepare(
                &product,
                &copied_inspection,
                "net.sf.openfx.Invert",
                2,
                1,
                format,
                geometry,
                &mut || Ok(()),
            )
        };

        #[cfg(windows)]
        {
            // The parent has not hashed or opened its own protected handle.
            // Only the real Ready child can be blocking this writer.
            let pending = await_child();
            assert_eq!(
                fs::OpenOptions::new().write(true).open(&copy).unwrap_err().raw_os_error(),
                Some(32), // ERROR_SHARING_VIOLATION
            );
            let OpenFxStartup::Ready(mut session) = pending.advance(None, &mut || Ok(())).unwrap()
            else {
                panic!("promote the already Ready child");
            };
            session.shutdown().expect("close the child and release its guarded file");
            drop(session);
            fs::OpenOptions::new().write(true).open(&copy).unwrap();
        }

        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::OpenOptionsExt;

            let mut session = prepare().unwrap();
            let input = EffectFloatFrame::from_pixels(
                EffectFrameExtent::new(2, 1),
                format,
                mondrian_core::ImageSampling::UNIT_SQUARE,
                vec![[0.125, 0.25, 0.75, 1.0]; 2],
            )
            .unwrap();
            let timing = OpenFxRenderTiming {
                frame: 0.0,
                frame_rate: 24.0,
                first_frame: 0.0,
                last_frame: 4.0,
            };
            let output = session.render(&timing, &parameters, &input, &mut || Ok(())).unwrap();
            assert_eq!(output.pixels(), &[[0.875, 0.75, 0.25, 1.0]; 2]);
            drop(output);
            let original = session.worker_process_id();
            assert_eq!(
                fs::OpenOptions::new()
                    .write(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(&copy)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::WouldBlock,
            );
            // No next render or shutdown request services this break. The
            // idle worker's own pump must wake native dispatch and retire it.
            let deadline = Instant::now() + CHILD_EXIT_WAIT_BUDGET + Duration::from_secs(1);
            loop {
                if session.process.child.try_wait().unwrap().is_some() {
                    session.process.confirmed_exit();
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "idle worker {original} retained its lease"
                );
                thread::sleep(Duration::from_millis(5));
            }
            fs::OpenOptions::new().write(true).open(&copy).unwrap();
        }

        // Keep a writer on this copy before preparing either worker. Both
        // readers must use the full digest and refuse the changed binary.
        use std::io::{Seek, SeekFrom, Write};
        let mut writer = std::fs::OpenOptions::new().read(true).write(true).open(&copy).unwrap();
        let mut session = prepare().unwrap();
        let pending = await_child();
        writer.seek(SeekFrom::End(-1)).unwrap();
        let mut byte = [0];
        writer.read_exact(&mut byte).unwrap();
        writer.seek(SeekFrom::End(-1)).unwrap();
        writer.write_all(&[byte[0] ^ 1]).unwrap();
        drop(writer);
        let input = EffectFloatFrame::from_pixels(
            EffectFrameExtent::new(2, 1),
            format,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            vec![[0.125, 0.25, 0.75, 1.0]; 2],
        )
        .unwrap();
        let mut diagnostic = OpenFxRenderDiagnostic::default();
        let timing = OpenFxRenderTiming {
            frame: 0.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 4.0,
        };
        let error = session
            .render_diagnostic(
                &timing,
                &parameters,
                &input,
                &mut || Ok(()),
                &mut diagnostic,
            )
            .unwrap_err();
        assert!(
            matches!(error, OpenFxHostError::Invalid(ref reason)
            if reason == "OpenFX binary changed before render"),
            "{error:?}"
        );
        assert!(!diagnostic.request_committed);
        assert!(!diagnostic.accepted_output);
        assert!(session.take_feedback().is_none());
        assert_eq!(session.process.state, ProcessState::Settled);
        for result in [
            pending.advance(None, &mut || Ok(())).map(|_| ()),
            prepare().map(|_| ()),
        ] {
            assert!(
                matches!(result, Err(OpenFxHostError::Invalid(ref reason))
                if reason == "selected OpenFX binary changed since discovery"),
                "{result:?}"
            );
        }
    }

    #[test]
    fn successful_native_response_requires_exact_typed_alpha_metadata() {
        let packet = serde_json::json!({
            "kind": "rendered", "sequence": 7, "alpha": "straight_float",
            "overlay_content": crate::openfx_host::overlay::OverlayContent::None,
            "feedback": empty_feedback(),
            "worker_residency": {
                "native_bytes": 0, "curve_bytes": 0, "device_bytes": 0, "suite_memory_bytes": null,
            },
            "diagnostic": null,
        });
        for representation in ["straight_float", "premultiplied_float", "opaque"] {
            let mut value = packet.clone();
            value["alpha"] = serde_json::json!(representation);
            assert!(serde_json::from_value::<Response>(value).is_ok());
        }
        let mut missing = packet.clone();
        missing.as_object_mut().unwrap().remove("alpha");
        assert!(serde_json::from_value::<Response>(missing).is_err());
        let mut unknown = packet.clone();
        unknown["alpha"] = serde_json::json!("unknown");
        assert!(serde_json::from_value::<Response>(unknown).is_err());
        let mut extra = packet;
        extra["status"] = serde_json::json!(0);
        assert!(serde_json::from_value::<Response>(extra).is_err());
    }

    #[cfg(any(windows, unix))]
    fn retirement_status(code: u32) -> std::process::ExitStatus {
        #[cfg(windows)]
        {
            use std::os::windows::process::ExitStatusExt;
            std::process::ExitStatus::from_raw(code)
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            std::process::ExitStatus::from_raw((code as i32) << 8)
        }
    }

    #[cfg(any(windows, unix))]
    #[test]
    fn timely_closed_receipt_allows_later_exit_without_accepting_wrong_or_late_packets() {
        assert!(serde_json::from_str::<Response>(r#"{"kind":"closed"}"#).is_err());
        let start = Instant::now();
        let control_deadline = start + RETIRE;
        let closed_at = start + RETIRE / 2;
        let exit_deadline =
            acknowledged_exit_deadline(Response::ActionsClosed {}, control_deadline, closed_at)
                .expect("timely teardown acknowledgement");
        let observed_at = control_deadline + Duration::from_millis(1);
        assert!(observe_retirement_exit(
            exit_deadline,
            || observed_at,
            || { Ok(Some(retirement_status(0))) }
        )
        .expect("query within the OS exit budget")
        .expect("observed successful exit")
        .graceful
        .is_ok());
        assert!(matches!(
            acknowledged_exit_deadline(
                Response::ActionsClosed {},
                control_deadline,
                control_deadline
            ),
            Err(OpenFxHostError::DeadlineExceeded)
        ));
        assert!(matches!(
            acknowledged_exit_deadline(
                Response::Ready { version: VERSION, nonce: String::new() },
                control_deadline,
                closed_at,
            ),
            Err(OpenFxHostError::Unavailable(_))
        ));
        assert!(matches!(
            observe_retirement_exit(
                exit_deadline,
                || exit_deadline,
                || { panic!("missed OS exit deadline cannot start another wait") }
            ),
            Err(OpenFxHostError::DeadlineExceeded)
        ));
    }

    #[test]
    fn termination_wait_expiration_and_early_timeouts_never_renew_the_budget() {
        let start = Instant::now();
        let error = wait_for_termination_until(
            start,
            || start,
            |_| panic!("expired cleanup budget must not wait"),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);

        let deadline = start + Duration::from_millis(10);
        let mut clocks = [0, 1, 3, 10].into_iter();
        let mut remaining = Vec::new();
        let error = wait_for_termination_until(
            deadline,
            || start + Duration::from_millis(clocks.next().expect("no renewed deadline")),
            |budget| {
                remaining.push(budget);
                Ok(None)
            },
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(remaining, [10, 9, 7].map(Duration::from_millis));
        assert!(clocks.next().is_none());
    }

    #[cfg(any(windows, unix))]
    #[test]
    fn termination_wait_late_status_settles_resources_without_graceful_success() {
        let start = Instant::now();
        let deadline = start + RETIRE;
        for code in [0, 7] {
            let clock = std::cell::Cell::new(start);
            let status = wait_for_termination_until(
                deadline,
                || clock.get(),
                |_| {
                    clock.set(deadline + Duration::from_nanos(1));
                    Ok(Some(retirement_status(code)))
                },
            )
            .expect("actual late exit confirms resources can be retired");
            assert_eq!(status.code(), Some(code as i32));
            let mut clocks = [start, clock.get()].into_iter();
            let observed = observe_retirement_exit(
                deadline,
                || clocks.next().expect("original pre/post exit query clock reads"),
                || Ok(Some(status)),
            )
            .unwrap()
            .unwrap();
            assert!(matches!(
                observed.graceful,
                Err(OpenFxHostError::DeadlineExceeded)
            ));
        }
    }

    #[test]
    fn termination_wait_io_error_is_immediate_and_preserves_os_error() {
        let start = Instant::now();
        let mut clocks = [start].into_iter();
        let error = wait_for_termination_until(
            start + RETIRE,
            || clocks.next().expect("failed OS wait must not retry"),
            |_| Err(io::Error::from_raw_os_error(6)),
        )
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(6));
        assert!(clocks.next().is_none());
    }

    #[test]
    fn retirement_exit_expired_before_query_never_observes_or_accepts_a_child() {
        let deadline = Instant::now();
        for resumed_at in [deadline, deadline + Duration::from_nanos(1)] {
            assert!(matches!(
                observe_retirement_exit(
                    deadline,
                    || resumed_at,
                    || panic!("expired observation must not query the Child"),
                ),
                Err(OpenFxHostError::DeadlineExceeded)
            ));
        }
    }

    #[cfg(any(windows, unix))]
    #[test]
    fn retirement_exit_query_crossing_deadline_retains_status_but_never_succeeds() {
        let start = Instant::now();
        let deadline = start + RETIRE;
        for code in [0, 7] {
            for observed_at in [deadline, deadline + Duration::from_nanos(1)] {
                let mut times = [start, observed_at].into_iter();
                let mut queries = 0;
                let observed = observe_retirement_exit(
                    deadline,
                    || times.next().expect("only pre/post query clock reads"),
                    || {
                        queries += 1;
                        Ok(Some(retirement_status(code)))
                    },
                )
                .expect("actual late OS exit remains available for settlement")
                .expect("same queried Child has exited");
                assert_eq!(queries, 1);
                assert!(times.next().is_none());
                assert_eq!(observed.status.code(), Some(code as i32));
                assert!(matches!(
                    observed.graceful,
                    Err(OpenFxHostError::DeadlineExceeded)
                ));
            }
        }
    }

    #[cfg(any(windows, unix))]
    #[test]
    fn retirement_exit_before_deadline_preserves_success_and_nonzero_failure() {
        let start = Instant::now();
        let deadline = start + RETIRE;
        for code in [0, 7] {
            let mut times = [start, deadline - Duration::from_nanos(1)].into_iter();
            let observed = observe_retirement_exit(
                deadline,
                || times.next().expect("pre/post query clock reads"),
                || Ok(Some(retirement_status(code))),
            )
            .expect("query succeeds")
            .expect("actual OS exit");
            assert!(times.next().is_none());
            assert_eq!(observed.status.code(), Some(code as i32));
            if code == 0 {
                assert!(observed.graceful.is_ok());
            } else {
                assert!(matches!(observed.graceful,
                    Err(OpenFxHostError::WorkerFailed(detail))
                        if detail == observed.status.to_string()));
            }
        }
    }

    #[test]
    fn retirement_exit_pending_uses_original_deadline_without_an_extra_query() {
        let start = Instant::now();
        let deadline = start + RETIRE;
        let mut times = [
            start,
            start + Duration::from_millis(1),
            deadline - Duration::from_nanos(1),
            deadline,
        ]
        .into_iter();
        let mut queries = 0;
        for pending in [true, false] {
            let result = observe_retirement_exit(
                deadline,
                || times.next().expect("bounded original clock sequence"),
                || {
                    queries += 1;
                    Ok(None)
                },
            );
            if pending {
                assert!(matches!(result, Ok(None)));
            } else {
                assert!(matches!(result, Err(OpenFxHostError::DeadlineExceeded)));
            }
        }
        assert_eq!(queries, 2);
        assert!(times.next().is_none());
    }

    #[test]
    fn retirement_exit_query_error_keeps_original_control_error() {
        let start = Instant::now();
        let mut clocks = 0;
        let mut queries = 0;
        let result = observe_retirement_exit(
            start + RETIRE,
            || {
                clocks += 1;
                start
            },
            || {
                queries += 1;
                Err(io::Error::from_raw_os_error(6))
            },
        );
        assert_eq!(
            clocks, 1,
            "query error is not reclassified by a later clock read"
        );
        assert_eq!(queries, 1);
        assert!(matches!(result, Err(OpenFxHostError::Unavailable(detail))
            if detail == format!("native session control failed: {}", io::Error::from_raw_os_error(6))));
    }

    fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("listener");
        let sender = TcpStream::connect(listener.local_addr().expect("address")).expect("sender");
        let (receiver, _) = listener.accept().expect("receiver");
        configure(&receiver, POLL).expect("bounded receiver");
        (sender, receiver)
    }

    #[test]
    fn partial_packets_survive_poll_timeouts_without_losing_bytes() {
        let (mut sender, mut receiver) = pair();
        let writer = thread::spawn(move || {
            let body = serde_json::to_vec(&Response::Rendered {
                sequence: 17,
                alpha: mondrian_core::ColorFrameAlpha::StraightFloat,
                overlay_content: crate::openfx_host::overlay::OverlayContent::None,
                feedback: empty_feedback(),
                worker_residency: WorkerResidency::default(),
                diagnostic: None,
            })
            .expect("body");
            let header = (body.len() as u32).to_be_bytes();
            sender.write_all(&header[..2]).expect("partial header");
            thread::sleep(POLL * 2);
            sender.write_all(&header[2..]).expect("remaining header");
            for bytes in body.chunks(3) {
                sender.write_all(bytes).expect("fragment");
                thread::sleep(Duration::from_millis(1));
            }
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        let response: Response = read_packet(&mut receiver, &mut || {
            if Instant::now() >= deadline {
                Err(OpenFxHostError::DeadlineExceeded)
            } else {
                Ok(())
            }
        })
        .expect("complete fragmented response");
        assert!(matches!(
            response,
            Response::Rendered {
                sequence: 17,
                alpha: mondrian_core::ColorFrameAlpha::StraightFloat,
                ..
            }
        ));
        writer.join().expect("writer");
    }

    #[test]
    fn packet_bounds_truncation_and_unknown_fields_fail_closed() {
        for length in [0_u32, MAX_WORKER_REQUEST_BYTES as u32 + 1] {
            let (mut sender, mut receiver) = pair();
            sender.write_all(&length.to_be_bytes()).expect("header");
            assert!(
                matches!(read_packet::<Response>(&mut receiver, &mut || Ok(())), Err(OpenFxHostError::Unavailable(reason)) if reason.contains("bound"))
            );
        }
        let (mut sender, mut receiver) = pair();
        sender.write_all(&[0, 0]).expect("truncated header");
        drop(sender);
        assert!(
            matches!(read_packet::<Response>(&mut receiver, &mut || Ok(())), Err(OpenFxHostError::Unavailable(reason)) if reason.contains("mid-packet"))
        );
        let (mut sender, mut receiver) = pair();
        let body = br#"{"kind":"actions_closed","unexpected":1}"#;
        sender.write_all(&(body.len() as u32).to_be_bytes()).expect("header");
        sender.write_all(body).expect("body");
        assert!(
            matches!(read_packet::<Response>(&mut receiver, &mut || Ok(())), Err(OpenFxHostError::Unavailable(reason)) if reason.contains("malformed"))
        );
    }

    #[test]
    fn cancellation_interrupts_a_stalled_partial_packet() {
        let (mut sender, mut receiver) = pair();
        sender.write_all(&100_u32.to_be_bytes()).expect("header");
        sender.write_all(b"partial").expect("partial body");
        let cancellation = mondrian_core::ExecutionCancellationToken::new();
        let worker_token = cancellation.clone();
        let canceler = thread::spawn(move || {
            thread::sleep(POLL * 3);
            worker_token.cancel();
        });
        let started = Instant::now();
        let result = read_packet::<Response>(&mut receiver, &mut || {
            if cancellation.is_canceled() {
                Err(OpenFxHostError::Canceled)
            } else if started.elapsed() > Duration::from_secs(2) {
                Err(OpenFxHostError::DeadlineExceeded)
            } else {
                Ok(())
            }
        });
        assert!(matches!(result, Err(OpenFxHostError::Canceled)));
        canceler.join().expect("canceler");
    }

    #[test]
    fn worker_rejects_truncated_and_oversized_shared_frames_before_native_loading() {
        for size in [0, 16, 31, 33, 64] {
            let file = tempfile::NamedTempFile::new().expect("shared file");
            file.as_file().set_len(size).expect("malformed extent");
            let prepare = Prepare {
                viewer_overlay: OpenFxOverlayMode::Disabled,
                context: OpenFxContext::Filter,
                input_layout: OpenFxInputLayout::for_context(OpenFxContext::Filter).unwrap(),
                render_mode: OpenFxRenderMode::Independent,
                backend: OpenFxRenderBackend::Cpu,
                opencl_device: None,
                callback_workers: 1,
                parameter_bytes_support: OpenFxBytesSupport::Disabled,
                version: VERSION,
                nonce: String::new(),
                binary_path: PathBuf::from("never-loaded.ofx"),
                bundle_path: PathBuf::from("never-loaded.ofx.bundle"),
                binary_content: VerifiedBinaryContent::empty_fixture(),
                plugin: OpenFxPluginDescriptor {
                    identifier: "test".to_owned(),
                    api_version: 1,
                    version_major: 1,
                    version_minor: 0,
                },
                width: 1,
                height: 1,
                viewport: Some(ViewportStorage::File { path: file.path().to_path_buf() }),
                input_alpha: mondrian_core::ColorFrameAlpha::StraightFloat,
                owner: mondrian_core::EffectProcessorOwnerId::new(),

                project_geometry: mondrian_effects::EffectProjectGeometry::new(
                    1,
                    1,
                    mondrian_core::SampleAspectRatio::SQUARE,
                )
                .expect("explicit owner project geometry"),
            };
            assert!(
                matches!(map_fixture_frames(&prepare), Err(OpenFxHostError::Invalid(reason)) if reason == "shared frame has an invalid size")
            );
        }
    }
    #[test]
    fn parent_namespace_schema_has_one_generation_and_refuses_stale_or_missing_identity() {
        // Nonexistent paths prove envelope admission is before any map/load.
        let mut prepare = Prepare {
            viewer_overlay: OpenFxOverlayMode::Disabled,
            context: OpenFxContext::Filter,
            input_layout: OpenFxInputLayout::for_context(OpenFxContext::Filter).unwrap(),
            render_mode: OpenFxRenderMode::Independent,
            backend: OpenFxRenderBackend::Cpu,
            opencl_device: None,
            callback_workers: 1,
            parameter_bytes_support: OpenFxBytesSupport::Disabled,
            version: VERSION,
            nonce: "actual nonce".to_owned(),
            binary_path: PathBuf::from("must-never-load.ofx"),
            bundle_path: PathBuf::from("must-never-load.ofx.bundle"),
            binary_content: VerifiedBinaryContent::empty_fixture(),
            plugin: OpenFxPluginDescriptor {
                identifier: "must-never-execute".to_owned(),
                api_version: 1,
                version_major: 1,
                version_minor: 0,
            },
            width: 1,
            height: 1,
            viewport: Some(ViewportStorage::File { path: PathBuf::from("must-never-map") }),
            input_alpha: mondrian_core::ColorFrameAlpha::StraightFloat,
            owner: mondrian_core::EffectProcessorOwnerId::new(),

            project_geometry: mondrian_effects::EffectProjectGeometry::new(
                1,
                1,
                mondrian_core::SampleAspectRatio::SQUARE,
            )
            .expect("explicit owner project geometry"),
        };
        assert!(validate_prepare_envelope(&prepare, "actual nonce").is_ok());
        let mut device = OpenFxVulkanDevice { device_uuid: [1; 16], driver_uuid: [2; 16] };
        prepare.opencl_device = Some(OpenFxOpenClDevice::VulkanGl(device));
        assert!(validate_prepare_envelope(&prepare, "actual nonce").is_err()); // CPU profile
        prepare.backend = OpenFxRenderBackend::OpenClBuffers;
        assert_eq!(
            validate_prepare_envelope(&prepare, "actual nonce").is_ok(),
            cfg!(any(target_os = "windows", target_os = "linux"))
        );
        device.driver_uuid = [0; 16];
        prepare.opencl_device = Some(OpenFxOpenClDevice::VulkanGl(device));
        assert!(validate_prepare_envelope(&prepare, "actual nonce").is_err());
        prepare.backend = OpenFxRenderBackend::Cpu;
        prepare.opencl_device = None;
        for stale in (0..VERSION).chain([u16::MAX]) {
            prepare.version = stale;
            assert!(matches!(
                validate_prepare_envelope(&prepare, "actual nonce"),
                Err(OpenFxHostError::Invalid(_))
            ));
        }
        prepare.version = VERSION;
        assert!(validate_prepare_envelope(&prepare, "wrong nonce").is_err());
        prepare.callback_workers = 4;
        assert!(validate_prepare_envelope(&prepare, "actual nonce").is_ok());
        for invalid_workers in [0, u32::MAX] {
            prepare.callback_workers = invalid_workers;
            assert!(validate_prepare_envelope(&prepare, "actual nonce").is_err());
        }
        prepare.callback_workers = 1;
        let largest_exact = 1_i64 << 53;
        prepare.render_mode = OpenFxRenderMode::Ordered(OpenFxSequentialRange {
            first_frame: -largest_exact,
            last_frame: largest_exact,
        });
        assert!(validate_prepare_envelope(&prepare, "actual nonce").is_ok());
        for (first_frame, last_frame) in [(1, 0), (-largest_exact - 1, 0), (0, largest_exact + 1)] {
            prepare.render_mode =
                OpenFxRenderMode::Ordered(OpenFxSequentialRange { first_frame, last_frame });
            assert!(validate_prepare_envelope(&prepare, "actual nonce").is_err());
        }
        prepare.render_mode = OpenFxRenderMode::Interactive;
        assert!(validate_prepare_envelope(&prepare, "actual nonce").is_ok());
        prepare.viewport = None;
        let (bytes, viewport) = map_fixture_frames(&prepare).unwrap();
        assert_eq!(bytes, size_of::<[f32; 4]>());
        assert!(viewport.is_none());
        assert!(FramePurpose::Image(ImageCoverage::Full).admit_transport(false, false).is_ok());
        assert!(FramePurpose::OutputDomain.admit_transport(false, false).is_ok());
        assert!(FramePurpose::Image(ImageCoverage::Full).admit_transport(false, true).is_err());
        assert!(FramePurpose::Pixels.admit_transport(false, false).is_err());
        let packet = serde_json::to_value(&prepare).unwrap();
        let mut unknown_digest = packet.clone();
        unknown_digest["binary_content"]["algorithm"] = serde_json::json!("sha1");
        assert!(serde_json::from_value::<Prepare>(unknown_digest).is_err());
        let mut wrong_length = packet;
        wrong_length["binary_content"]["digest"] = serde_json::json!(vec![0; 31]);
        assert!(serde_json::from_value::<Prepare>(wrong_length).is_err());
        let mut invalid_mode = serde_json::to_value(&prepare).unwrap();
        invalid_mode["render_mode"] = serde_json::json!({
            "interactive": {"first_frame": 0, "last_frame": 3}
        });
        assert!(serde_json::from_value::<Prepare>(invalid_mode).is_err());
        for field in [
            "owner",
            "context",
            "input_layout",
            "render_mode",
            "viewport",
            "opencl_device",
            "project_geometry",
            "plugin",
            "binary_content",
        ] {
            let mut missing = serde_json::to_value(&prepare).expect("canonical Prepare schema");
            missing.as_object_mut().expect("schema object").remove(field);
            assert!(
                serde_json::from_value::<Prepare>(missing).is_err(),
                "no schema fallback without {field}"
            );
        }
        for field in [
            "version_major",
            "version_minor",
            "api_version",
            "identifier",
        ] {
            let mut missing = serde_json::to_value(&prepare).unwrap();
            missing["plugin"].as_object_mut().unwrap().remove(field);
            assert!(
                serde_json::from_value::<Prepare>(missing).is_err(),
                "exact plugin identity requires {field}"
            );
        }
        prepare.plugin.api_version = 2;
        assert!(validate_prepare_envelope(&prepare, "actual nonce").is_err());
        prepare.plugin.api_version = 1;
        prepare.context = OpenFxContext::General;
        assert!(validate_prepare_envelope(&prepare, "actual nonce").is_err());
        prepare.input_layout = OpenFxInputLayout::Named(Box::new([]));
        assert!(validate_prepare_envelope(&prepare, "actual nonce").is_ok());
        prepare.context = OpenFxContext::Generator;
        assert!(validate_prepare_envelope(&prepare, "actual nonce").is_err());
        prepare.context = OpenFxContext::Filter;
        prepare.input_layout = OpenFxInputLayout::Source;
        for geometry in [
            serde_json::json!({"width":0,"height":7,"pixel_aspect_ratio":{"numerator":2,"denominator":1}}),
            serde_json::json!({"width":10,"height":0,"pixel_aspect_ratio":{"numerator":2,"denominator":1}}),
            serde_json::json!({"width":10,"height":7,"pixel_aspect_ratio":{"numerator":0,"denominator":1}}),
            serde_json::json!({"width":10,"height":7,"pixel_aspect_ratio":{"numerator":2,"denominator":0}}),
            serde_json::json!({"width":10,"height":7,"pixel_aspect_ratio":{"numerator":2,"denominator":1},"offset":[1,0]}),
        ] {
            let mut invalid = serde_json::to_value(&prepare).unwrap();
            invalid["project_geometry"] = geometry;
            assert!(
                serde_json::from_value::<Prepare>(invalid).is_err(),
                "invalid geometry cannot reach map/load"
            );
        }
        prepare.owner = mondrian_core::EffectProcessorOwnerId(uuid::Uuid::nil());
        assert!(validate_prepare_envelope(&prepare, "actual nonce").is_err());
        assert_eq!(
            OPENFX_RESIDENT_WORKER_ARGUMENT, "--internal-openfx-session-v13",
            "sole worker dispatch uses the current generation"
        );
    }
}

#[cfg(test)]
mod bulk_transport_tests {
    use super::*;

    // The two-phase production path acquires this owner before native work.
    // These bit-transport contracts exercise its fill/publication phase only.
    fn materialize_native_output(
        source: &[u8],
        extent: mondrian_effects::EffectFrameExtent,
        format: mondrian_effects::EffectValueFormat,
        checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<EffectFloatFrame, OpenFxHostError> {
        let owner = NativeOutputAllocation::acquire(extent, &mut || Ok(()), reserve_native_output)?;
        super::materialize_native_output(source, owner, format, checkpoint)
    }

    use mondrian_core::ColorFrameAlpha;
    use mondrian_effects::{
        EffectColorDomain, EffectFrameExtent, EffectValueFormat, EffectWorkingPrecision,
    };

    fn format(alpha: ColorFrameAlpha) -> EffectValueFormat {
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            alpha,
        )
    }
    fn bits(pixels: &[[f32; 4]]) -> Vec<[u32; 4]> {
        pixels.iter().map(|pixel| pixel.map(f32::to_bits)).collect()
    }

    #[test]
    fn native_bulk_input_preserves_raw_native_float_bits_and_full_tail() {
        let signal = [
            [f32::MAX, -f32::MAX, f32::from_bits(1), -0.0],
            [-f32::from_bits(1), 16.0, -2.0, 1.5],
            [7.0, -3.0, 11.0, 0.0],
        ];
        let mut shared = vec![0; std::mem::size_of_val(&signal)];
        let mut calls = 0;
        copy_native_input(&mut shared, &signal, &mut || {
            calls += 1;
            Ok(())
        })
        .expect("complete raw transfer");
        let independent: Vec<u8> =
            signal.iter().flatten().flat_map(|value| value.to_ne_bytes()).collect();
        assert_eq!(shared, independent);
        assert_eq!(calls, 2, "one block plus completed-transfer checkpoint");
    }

    #[test]
    fn native_bulk_input_refuses_length_and_never_copies_past_cancel_boundary() {
        let signal = vec![[0.25, -2.0, 8.0, 0.5]; FRAME_TRANSFER_PIXELS * 2 + 1];
        let length = signal.len() * 16;
        assert!(copy_native_input(&mut vec![0; length - 1], &signal, &mut || Ok(())).is_err());
        for stop_at in 1..=4 {
            let mut shared = vec![0xa5; length];
            let mut calls = 0;
            let result = copy_native_input(&mut shared, &signal, &mut || {
                calls += 1;
                if calls == stop_at {
                    Err(OpenFxHostError::Canceled)
                } else {
                    Ok(())
                }
            });
            assert!(matches!(result, Err(OpenFxHostError::Canceled)));
            assert_eq!(calls, stop_at);
            let copied = ((stop_at - 1) * FRAME_TRANSFER_BYTES).min(length);
            let raw: &[u8] = bytemuck::cast_slice(&signal);
            assert_eq!(&shared[..copied], &raw[..copied]);
            assert!(shared[copied..].iter().all(|byte| *byte == 0xa5));
        }
    }

    #[test]
    fn bottom_up_blocks_preserve_columns_and_stop_before_the_next_chunk() {
        let source = *b"abcDEFghi";
        for chunk_bytes in [2, 4, 6, 9] {
            let mut copied = Vec::new();
            let mut checkpoints = 0;
            NativeOutputOrder::BottomUp
                .visit_blocks(
                    &source,
                    3,
                    chunk_bytes,
                    &mut || {
                        checkpoints += 1;
                        Ok(())
                    },
                    |block| copied.extend_from_slice(block),
                )
                .unwrap();
            assert_eq!(copied, b"ghiDEFabc");

            let mut calls = 0;
            let mut written = 0;
            for cancel_at in 1..=checkpoints {
                let error = NativeOutputOrder::BottomUp.visit_blocks(
                    &source,
                    3,
                    chunk_bytes,
                    &mut || {
                        calls += 1;
                        if calls == cancel_at {
                            Err(OpenFxHostError::Canceled)
                        } else {
                            Ok(())
                        }
                    },
                    |block| written += block.len(),
                );
                assert!(matches!(error, Err(OpenFxHostError::Canceled)));
                assert_eq!(calls, cancel_at);
                assert!(written <= (cancel_at - 1) * chunk_bytes);
                calls = 0;
                written = 0;
            }
        }
    }

    #[test]
    fn native_bulk_output_retains_raw_finite_association_and_owns_independent_storage() {
        let pixels = [
            [f32::MAX, -f32::MAX, -0.0, -0.5],
            [f32::from_bits(1), -f32::from_bits(1), 16.0, 1.5],
            [7.0, -3.0, 11.0, 0.0],
        ];
        for alpha in [
            ColorFrameAlpha::StraightFloat,
            ColorFrameAlpha::PremultipliedFloat,
        ] {
            let expected = bits(&pixels);
            let mut shared: Vec<u8> = bytemuck::cast_slice(&pixels).to_vec();
            let frame = materialize_native_output(
                &shared,
                EffectFrameExtent::new(3, 1),
                format(alpha),
                &mut || Ok(()),
            )
            .expect("complete typed raw float output");
            assert_eq!(frame.alpha(), alpha);
            assert_eq!(bits(frame.pixels()), expected);
            shared.fill(0);
            assert_eq!(
                bits(frame.pixels()),
                expected,
                "next shared-frame work cannot overwrite the returned owner"
            );
        }
    }

    #[test]
    fn native_bulk_opaque_output_canonicalizes_ignored_alpha_only() {
        let pixels = [
            [f32::MAX, -f32::MAX, -0.0, -0.5],
            [f32::from_bits(1), -f32::from_bits(1), 16.0, 1.5],
            [7.0, -3.0, 11.0, 0.0],
        ];
        let frame = materialize_native_output(
            bytemuck::cast_slice(&pixels),
            EffectFrameExtent::new(3, 1),
            format(ColorFrameAlpha::Opaque),
            &mut || Ok(()),
        )
        .expect("canonical opaque output");
        assert_eq!(frame.alpha(), ColorFrameAlpha::Opaque);
        for (actual, original) in frame.pixels().iter().zip(&pixels) {
            for lane in 0..3 {
                assert_eq!(actual[lane].to_bits(), original[lane].to_bits());
            }
            assert_eq!(actual[3].to_bits(), 1.0f32.to_bits());
        }
    }

    #[test]
    fn native_bulk_output_accepts_unaligned_raw_source_without_borrowing_float_references() {
        let pixels = [[-0.0, f32::from_bits(1), f32::MAX, 1.5]];
        let mut raw = vec![0xff];
        raw.extend_from_slice(bytemuck::cast_slice(&pixels));
        let frame = materialize_native_output(
            &raw[1..],
            EffectFrameExtent::new(1, 1),
            format(ColorFrameAlpha::StraightFloat),
            &mut || Ok(()),
        )
        .expect("byte copy needs no foreign float alignment");
        assert_eq!(bits(frame.pixels()), bits(&pixels));
    }

    #[test]
    fn native_bulk_output_preserves_foreign_boundary_shape_finite_and_alpha_refusals() {
        let extent = EffectFrameExtent::new(1, 1);
        let valid = [[0.25, -2.0, 8.0, 0.5]];
        for length in [0, 15, 17, 32] {
            assert!(materialize_native_output(
                &vec![0; length],
                extent,
                format(ColorFrameAlpha::StraightFloat),
                &mut || Ok(())
            )
            .is_err());
        }
        for lane in 0..4 {
            for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                let mut samples = valid;
                samples[0][lane] = value;
                assert!(matches!(
                    materialize_native_output(
                        bytemuck::cast_slice(&samples),
                        extent,
                        format(ColorFrameAlpha::StraightFloat),
                        &mut || Ok(())
                    ),
                    Err(OpenFxHostError::Frame(
                        mondrian_effects::EffectFloatFrameError::InvalidSample {
                            index: 0,
                            alpha: ColorFrameAlpha::StraightFloat
                        }
                    ))
                ));
            }
        }
        for alpha in [
            ColorFrameAlpha::StraightCoverage,
            ColorFrameAlpha::PremultipliedCoverage,
        ] {
            for extended in [-0.5_f32, 1.5_f32] {
                let invalid = [[0.25, -2.0, 8.0, extended]];
                assert_eq!(
                    std::mem::size_of_val(&invalid),
                    16,
                    "one raw Float32 RGBA pixel"
                );
                assert!(matches!(
                    materialize_native_output(
                        bytemuck::cast_slice(&invalid),
                        extent,
                        format(alpha),
                        &mut || Ok(())
                    ),
                    Err(OpenFxHostError::Frame(
                        mondrian_effects::EffectFloatFrameError::InvalidSample { index: 0, .. }
                    ))
                ));
            }
        }
        let wrong_precision = EffectValueFormat::new(
            EffectWorkingPrecision::NormalizedU8,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        );
        assert!(matches!(
            materialize_native_output(
                bytemuck::cast_slice(&valid),
                extent,
                wrong_precision,
                &mut || Ok(())
            ),
            Err(OpenFxHostError::Frame(
                mondrian_effects::EffectFloatFrameError::WrongPrecision { .. }
            ))
        ));
    }

    #[test]
    fn native_bulk_output_cancel_and_deadline_never_publish_partial_or_unvalidated_pixels() {
        let extent = EffectFrameExtent::new(1024, 129);
        let pixels = vec![[0.25, -2.0, 8.0, 0.5]; 1024 * 129];
        // Opaque also traverses three bounded canonical-A chunks. Exercise
        // every ordinary/opaque copy/admission/final-publication frontier.
        for (alpha, frontiers) in [
            (ColorFrameAlpha::StraightFloat, 9),
            (ColorFrameAlpha::Opaque, 12),
        ] {
            for stop_at in 1..=frontiers {
                let mut calls = 0;
                let result = materialize_native_output(
                    bytemuck::cast_slice(&pixels),
                    extent,
                    format(alpha),
                    &mut || {
                        calls += 1;
                        if calls != stop_at {
                            Ok(())
                        } else if matches!(stop_at, 3 | 7) {
                            Err(OpenFxHostError::DeadlineExceeded)
                        } else {
                            Err(OpenFxHostError::Canceled)
                        }
                    },
                );
                if matches!(stop_at, 3 | 7) {
                    assert!(matches!(result, Err(OpenFxHostError::DeadlineExceeded)));
                } else {
                    assert!(matches!(result, Err(OpenFxHostError::Canceled)));
                }
                assert_eq!(calls, stop_at);
            }
            let frame = materialize_native_output(
                bytemuck::cast_slice(&pixels),
                extent,
                format(alpha),
                &mut || Ok(()),
            )
            .expect("complete tail through the same path");
            let expected = pixels
                .iter()
                .copied()
                .map(|mut pixel| {
                    if alpha == ColorFrameAlpha::Opaque {
                        pixel[3] = 1.0;
                    }
                    pixel.map(f32::to_bits)
                })
                .collect::<Vec<_>>();
            assert_eq!(bits(frame.pixels()), expected);
        }
    }
}

#[cfg(test)]
mod output_resource_tests {
    use super::*;
    use mondrian_core::ColorFrameAlpha;
    use mondrian_effects::{
        EffectColorDomain, EffectFrameExtent, EffectProcessorHostResourceRefusal,
        EffectValueFormat, EffectWorkingPrecision,
    };

    fn refused_reservation(
        pixels: &mut Vec<[f32; 4]>,
        _: usize,
    ) -> Result<(), std::collections::TryReserveError> {
        // Deterministic capacity overflow, not artificial allocator pressure or
        // a product fault flag; no bytes or native action are needed to fail.
        pixels.try_reserve_exact(usize::MAX)
    }

    #[test]
    fn output_reservation_is_typed_and_checks_owner_before_and_after_allocation() {
        let extent = EffectFrameExtent::new(3, 2);
        let mut polls = 0;
        let result = NativeOutputAllocation::acquire(
            extent,
            &mut || {
                polls += 1;
                Ok(())
            },
            refused_reservation,
        );
        assert!(matches!(
            result,
            Err(OpenFxHostError::HostResourceRefused(
                EffectProcessorHostResourceRefusal::OutputAllocation { required_bytes: 96 }
            ))
        ));
        assert_eq!(polls, 2);
        for reason in [false, true] {
            let mut polls = 0;
            let result = NativeOutputAllocation::acquire(
                extent,
                &mut || {
                    polls += 1;
                    if polls == 2 {
                        if reason {
                            Err(OpenFxHostError::DeadlineExceeded)
                        } else {
                            Err(OpenFxHostError::Canceled)
                        }
                    } else {
                        Ok(())
                    }
                },
                refused_reservation,
            );
            if reason {
                assert!(matches!(result, Err(OpenFxHostError::DeadlineExceeded)));
            } else {
                assert!(matches!(result, Err(OpenFxHostError::Canceled)));
            }
        }
        let mut allocator_called = false;
        let result = NativeOutputAllocation::acquire(
            extent,
            &mut || Err(OpenFxHostError::Canceled),
            |pixels, count| {
                allocator_called = true;
                reserve_native_output(pixels, count)
            },
        );
        assert!(matches!(result, Err(OpenFxHostError::Canceled)));
        assert!(!allocator_called);
    }

    #[test]
    fn completed_output_uses_the_pre_admitted_owner_without_a_second_raster_allocation() {
        let extent = EffectFrameExtent::new(2, 1);
        let owner = NativeOutputAllocation::acquire(extent, &mut || Ok(()), reserve_native_output)
            .expect("empty admitted owner");
        let pointer = owner.pixels.as_ptr();
        let capacity = owner.pixels.capacity();
        let signal = [
            [f32::MAX, -0.0, f32::from_bits(1), -0.5],
            [7.0, -3.0, 11.0, 0.0],
        ];
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::PremultipliedFloat,
        );
        let frame =
            materialize_native_output(bytemuck::cast_slice(&signal), owner, format, &mut || Ok(()))
                .expect("one same owner through publication");
        assert_eq!(frame.pixels().as_ptr(), pointer);
        assert!(capacity >= frame.len());
        let actual: Vec<[u32; 4]> =
            frame.pixels().iter().map(|sample| sample.map(f32::to_bits)).collect();
        assert_eq!(actual, signal.map(|sample| sample.map(f32::to_bits)));
    }

    #[test]
    fn output_page_preparation_is_bounded_and_does_not_publish_samples() {
        let extent = EffectFrameExtent::new(4097, 32);
        let mut owner =
            NativeOutputAllocation::acquire(extent, &mut || Ok(()), reserve_native_output)
                .expect("private complete allocation");
        let original = owner.pixels.as_ptr();
        let count = owner.count;
        let mut remaining = owner.bytes;
        while remaining != 0 {
            let prepared = remaining.min(FRAME_TRANSFER_BYTES);
            assert_eq!(owner.prepare_next_pages(), Some(prepared));
            assert!(owner.pixels.is_empty());
            assert_eq!(owner.pixels.as_ptr(), original);
            remaining -= prepared;
        }
        assert_eq!(owner.prepare_next_pages(), None);
        let signal = vec![[-1.0, 0.5, 2.0, 0.75]; count];
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::PremultipliedFloat,
        );
        let frame =
            materialize_native_output(bytemuck::cast_slice(&signal), owner, format, &mut || Ok(()))
                .expect("normal copy and publication");
        assert_eq!(frame.pixels(), signal);
        assert_eq!(frame.pixels().as_ptr(), original);
    }

    #[test]
    fn oversized_output_owner_is_refused_against_actual_capacity_before_native_work() {
        let extent = EffectFrameExtent::new(3, 2);
        let mut actual_capacity = 0;
        let result = NativeOutputAllocation::acquire(extent, &mut || Ok(()), |pixels, count| {
            pixels.try_reserve_exact(count + 1)?;
            actual_capacity = pixels.capacity();
            Ok(())
        });
        assert!(
            matches!(result, Err(OpenFxHostError::HostResourceRefused(EffectProcessorHostResourceRefusal::OutputCapacity { required_bytes, admitted_bytes: 96 })) if required_bytes == actual_capacity * 16)
        );
        assert!(actual_capacity > 6);
    }

    #[test]
    #[ignore = "requires a fresh pinned MONDRIAN_OPENFX_TEST_HELPER and official Basic MONDRIAN_OPENFX_REFERENCE_BINARY"]
    fn supervised_output_refusal_keeps_actual_worker_and_never_advances_request_or_native_frame() {
        const TEST: &str = "openfx_host::resident::output_resource_tests::supervised_output_refusal_keeps_actual_worker_and_never_advances_request_or_native_frame";
        if !super::super::shared_frame_tests::qualification_child(TEST, &[]) {
            return;
        }
        let helper = PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").expect("pinned product worker"),
        );
        let binary = PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_REFERENCE_BINARY").expect("official Basic"),
        );
        let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary)
            .expect("actual independent binary inspection");
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightFloat,
        );
        let input = EffectFloatFrame::from_pixels(
            EffectFrameExtent::new(1, 1),
            format,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            vec![[0.25, 0.5, 0.75, 0.5]],
        )
        .expect("input signal");
        let mut session = OpenFxFilterSession::prepare(
            &helper,
            &inspection,
            "uk.co.thefoundry.BasicGainPlugin",
            1,
            1,
            format,
            mondrian_effects::EffectProjectGeometry::new(
                1,
                1,
                mondrian_core::SampleAspectRatio::SQUARE,
            )
            .expect("explicit owner project geometry"),
            &mut || Ok(()),
        )
        .expect("actual owned worker");
        let worker = session.worker_process_id();
        session.viewport.as_mut().unwrap().mapping[..session.frame_bytes].fill(0xa5);
        let timing = OpenFxRenderTiming {
            frame: 0.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 24.0,
        };
        let parameters = BTreeMap::from([(
            "scale".to_owned(),
            OpenFxParameterBinding::constant(OpenFxParameterValue::Double(1.0)),
        )]);
        for _ in 0..4 {
            let result = session.render_with_output_reservation(
                &timing,
                &parameters,
                &input,
                &mut || Ok(()),
                refused_reservation,
            );
            assert!(matches!(
                result,
                Err(OpenFxHostError::HostResourceRefused(
                    EffectProcessorHostResourceRefusal::OutputAllocation { required_bytes: 16 }
                ))
            ));
            assert_eq!(session.sequence, 0, "no native request serial was issued");
            assert!(
                session.viewport.as_ref().unwrap().mapping[..session.frame_bytes]
                    .iter()
                    .all(|byte| *byte == 0xa5),
                "no shared input or native parameter/render work occurred"
            );
            assert_eq!(session.worker_process_id(), worker);
            assert_eq!(session.process.state, ProcessState::Running);
            assert!(session.process.child.try_wait().expect("observe actual worker").is_none());
        }
        let result = session.render_with_output_reservation(
            &timing,
            &parameters,
            &input,
            &mut || Ok(()),
            |pixels, count| reserve_native_output(pixels, count + 1),
        );
        assert!(matches!(
            result,
            Err(OpenFxHostError::HostResourceRefused(
                EffectProcessorHostResourceRefusal::OutputCapacity { admitted_bytes: 16, .. }
            ))
        ));
        assert_eq!(session.sequence, 0);
        assert!(
            session.viewport.as_ref().unwrap().mapping[..session.frame_bytes]
                .iter()
                .all(|byte| *byte == 0xa5)
        );
        assert!(session
            .process
            .child
            .try_wait()
            .expect("oversized owner did not retire actual worker")
            .is_none());
        let output = session
            .render(&timing, &parameters, &input, &mut || Ok(()))
            .expect("first native invocation after allocator recovery");
        assert_eq!(session.sequence, 1);
        assert_eq!(session.worker_process_id(), worker);
        assert_eq!(output.pixels(), input.pixels());
        session.shutdown().expect("same owner destroys/reaps worker");
    }
}

#[cfg(test)]
mod ordered_sequence_tests;
#[cfg(test)]
mod overlay_tests;

#[cfg(test)]
mod ingress_owner_boundary_tests {
    use super::*;
    use mondrian_core::ColorFrameAlpha;
    use mondrian_effects::{
        EffectColorDomain, EffectFrameExtent, EffectValueFormat, EffectWorkingPrecision,
    };

    fn prepare_basic(width: u32, height: u32) -> OpenFxFilterSession {
        let helper = PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").expect("pinned current product worker"),
        );
        let binary = PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_REFERENCE_BINARY").expect("pinned official Basic"),
        );
        let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary)
            .expect("actual independent inspection");
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        );
        OpenFxFilterSession::prepare(
            &helper,
            &inspection,
            "uk.co.thefoundry.BasicGainPlugin",
            width,
            height,
            format,
            mondrian_effects::EffectProjectGeometry::new(
                width,
                height,
                mondrian_core::SampleAspectRatio::SQUARE,
            )
            .expect("explicit owner project geometry"),
            &mut || Ok(()),
        )
        .expect("actual isolated ready owner")
    }

    #[test]
    #[ignore = "requires normal Product and SessionProbe set to single_instance"]
    fn single_instance_admission_spans_resident_workers() {
        assert_eq!(
            std::env::var("MONDRIAN_OPENFX_SESSION_PROBE_MODE").ok().as_deref(),
            Some("single_instance")
        );
        let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
        let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_REFERENCE_BINARY").unwrap());
        let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
        let declared = crate::openfx_host::describe_openfx_filter(
            &helper,
            &inspection,
            "uk.co.thefoundry.BasicGainPlugin",
        )
        .unwrap()
        .instance_policy;
        assert!(declared.single);
        assert!(!declared.permits_concurrent_instances());
        let mut first = prepare_basic(2, 1);
        first.process.described_instance_policy = Some(declared);
        let pixels = [[0.25, 0.5, 0.75, 1.0], [0.5, 0.25, 0.0, 1.0]];
        let input = EffectFloatFrame::from_pixels(
            EffectFrameExtent::new(2, 1),
            first.input_format,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            pixels.to_vec(),
        )
        .expect("valid input");
        let parameters = BTreeMap::from([(
            "scale".to_owned(),
            OpenFxParameterBinding::constant(OpenFxParameterValue::Double(1.0)),
        )]);
        let render = |session: &mut OpenFxFilterSession, frame| {
            session.render(
                &OpenFxRenderTiming {
                    frame,
                    frame_rate: 24.0,
                    first_frame: 0.0,
                    last_frame: 24.0,
                },
                &parameters,
                &input,
                &mut || Ok(()),
            )
        };
        let mut mismatch = prepare_basic(2, 1);
        mismatch.process.described_instance_policy =
            Some(InstancePolicy { single: false, ..declared });
        assert!(matches!(
            render(&mut mismatch, 0.0),
            Err(OpenFxHostError::InconsistentRenderSafety(identifier))
                if identifier == "uk.co.thefoundry.BasicGainPlugin"
        ));
        assert!(mismatch.process.instance_lease.is_none());
        assert_eq!(render(&mut first, 0.0).unwrap().pixels(), &pixels);
        let mut overlapping = prepare_basic(2, 1);
        assert_ne!(first.process_id, overlapping.process_id);
        assert!(matches!(
            render(&mut overlapping, 0.0),
            Err(OpenFxHostError::SingleInstanceBusy { identifier, .. })
                if identifier == "uk.co.thefoundry.BasicGainPlugin"
        ));
        assert_eq!(render(&mut first, 1.0).unwrap().pixels(), &pixels);
        first.shutdown().expect("retire the admitted worker");
        let mut replacement = prepare_basic(2, 1);
        assert_eq!(render(&mut replacement, 0.0).unwrap().pixels(), &pixels);
        replacement.shutdown().expect("retire the replacement");
    }

    #[test]
    #[ignore = "requires normal Product and SessionProbe with its private concurrency directory"]
    fn render_thread_safety_spans_resident_workers() {
        let allow_overlap =
            match std::env::var("MONDRIAN_OPENFX_SESSION_PROBE_MODE").ok().as_deref() {
                Some("render_fully_safe") => true,
                Some("render_unsafe") => false,
                other => panic!("unsupported concurrency probe mode {other:?}"),
            };
        let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
        let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_REFERENCE_BINARY").unwrap());
        let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
        let declared = crate::openfx_host::describe_openfx_filter(
            &helper,
            &inspection,
            "uk.co.thefoundry.BasicGainPlugin",
        )
        .unwrap()
        .instance_policy;
        assert!(!declared.single);
        assert_eq!(declared.exclusive_render, !allow_overlap);
        assert_eq!(declared.permits_concurrent_instances(), allow_overlap);
        let directory = PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_RENDER_CONCURRENCY_DIR")
                .expect("a fresh per-run rendezvous directory"),
        );
        let first_entered = directory.join("first-entered");
        let second_begin = directory.join("second-begin");
        let release_first = directory.join("release-first");
        let overlap = directory.join("overlap");
        assert!(
            !first_entered.exists()
                && !second_begin.exists()
                && !release_first.exists()
                && !overlap.exists()
        );

        let render = |session: &mut OpenFxFilterSession, frame| {
            let pixels = [[0.25, 0.5, 0.75, 1.0], [0.5, 0.25, 0.0, 1.0]];
            let input = EffectFloatFrame::from_pixels(
                EffectFrameExtent::new(2, 1),
                session.input_format,
                mondrian_core::ImageSampling::UNIT_SQUARE,
                pixels.to_vec(),
            )
            .expect("valid input");
            let result = session.render(
                &OpenFxRenderTiming {
                    frame,
                    frame_rate: 24.0,
                    first_frame: 0.0,
                    last_frame: 24.0,
                },
                &BTreeMap::from([(
                    "scale".to_owned(),
                    OpenFxParameterBinding::constant(OpenFxParameterValue::Double(1.0)),
                )]),
                &input,
                &mut || Ok(()),
            );
            assert_eq!(result.expect("native output").pixels(), &pixels);
        };
        let wait_for = |path: &Path, limit| {
            let deadline = Instant::now() + limit;
            while !path.exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(2));
            }
            path.exists()
        };
        std::thread::scope(|scope| {
            let (ready, second_ready) = std::sync::mpsc::sync_channel(0);
            let (start_second, start) = std::sync::mpsc::sync_channel(0);
            let second = scope.spawn(move || {
                let mut session = prepare_basic(2, 1);
                ready.send(session.process_id).unwrap();
                if start.recv_timeout(Duration::from_secs(12)).is_ok() {
                    render(&mut session, 1.0);
                }
                session.shutdown().expect("retire second worker");
            });
            let second_pid = second_ready
                .recv_timeout(Duration::from_secs(12))
                .expect("second worker prepared");
            let (report_pid, first_pid) = std::sync::mpsc::sync_channel(0);
            let first = scope.spawn(move || {
                let mut session = prepare_basic(2, 1);
                report_pid.send(session.process_id).unwrap();
                render(&mut session, 0.0);
                session.shutdown().expect("retire first worker");
            });
            assert_ne!(
                first_pid.recv_timeout(Duration::from_secs(12)).unwrap(),
                second_pid
            );
            let entered = wait_for(&first_entered, Duration::from_secs(6));
            let started = entered
                && start_second.send(()).is_ok()
                && wait_for(&second_begin, Duration::from_secs(6));
            let overlapped = started && wait_for(&overlap, Duration::from_secs(3));
            std::fs::write(&release_first, []).expect("release first native render");
            drop(start_second);
            first.join().expect("first native render completed");
            second.join().expect("second native render completed");
            assert!(started, "both real workers reached the overlap trial");
            assert_eq!(overlapped, allow_overlap, "native Render overlap");
        });
    }

    pub(super) enum StopAt {
        InputCopied(Instant),
        RequestStaged,
        DuringSubmission,
        SourceStaged(Instant),
        RequestCommitted(Option<Instant>),
        OutputAdmission(Option<Instant>),
    }

    pub(super) struct StopDuringRender<'a> {
        pub(super) reached: &'a std::cell::Cell<bool>,
        pub(super) at: StopAt,
    }

    impl ParentProbe for StopDuringRender<'_> {
        type Stamp = ();

        fn start(&mut self) {}
        fn measure_child(&self) -> bool {
            false
        }
        fn record_child(&mut self, _: child_diagnostic::OpenFxChildRenderDiagnostic) {}
        fn finish(&mut self, phase: OpenFxRenderPhase, _: ()) {
            if matches!(phase, OpenFxRenderPhase::OutputAdmission)
                && let StopAt::OutputAdmission(deadline) = self.at
            {
                self.reached.set(true);
                if let Some(deadline) = deadline {
                    std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
                }
            }
        }
        fn event(&mut self, event: ProbeEvent) {
            if matches!(self.at, StopAt::DuringSubmission) {
                match event {
                    ProbeEvent::RequestStaged(_) => self.reached.set(true),
                    ProbeEvent::RequestCommitted => self.reached.set(false),
                    _ => {}
                }
            }
            if matches!(event, ProbeEvent::RequestStaged(_))
                && matches!(self.at, StopAt::RequestStaged)
            {
                self.reached.set(true);
            }
            if matches!(event, ProbeEvent::InputCopied(bytes) if bytes != 0)
                && let StopAt::InputCopied(deadline) = self.at
            {
                self.reached.set(true);
                std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
            }
            if matches!(event, ProbeEvent::RequestCommitted)
                && let StopAt::RequestCommitted(deadline) = self.at
            {
                self.reached.set(true);
                if let Some(deadline) = deadline {
                    std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
                }
            }
            if matches!(event, ProbeEvent::RequestStaged(sources) if sources != 0)
                && let StopAt::SourceStaged(deadline) = self.at
            {
                self.reached.set(true);
                std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
            }
        }
        fn slept(&mut self, _: Duration, _: ()) {}
        fn prepared_output_pages(&mut self, _: usize, _: ()) {}
        fn output_admission_checkpoint(
            &mut self,
            checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
        ) -> Result<(), OpenFxHostError> {
            checkpoint()
        }
    }

    #[test]
    #[ignore = "requires pinned Product worker and official Basic binary"]
    fn resident_unstarted_frame_deadline_keeps_original_native_instance() {
        assert_unstarted_frame_deadline(StagedInput::Viewport);
    }

    #[test]
    #[ignore = "requires pinned Product worker and official Basic binary"]
    fn resident_unstarted_source_delivery_obeys_transfer_ownership() {
        assert_unstarted_frame_deadline(StagedInput::History);
    }

    #[test]
    #[ignore = "requires pinned Product worker and official Basic binary"]
    fn resident_unstarted_current_image_obeys_transfer_ownership() {
        assert_unstarted_frame_deadline(StagedInput::Current);
    }

    #[derive(Clone, Copy)]
    enum StagedInput {
        Viewport,
        History,
        Current,
    }

    fn assert_unstarted_frame_deadline(staged: StagedInput) {
        let mut session = prepare_basic(2, 1);
        let format = session.input_format;
        let input = |pixels: [[f32; 4]; 2]| {
            EffectFloatFrame::from_pixels(
                EffectFrameExtent::new(2, 1),
                format,
                mondrian_core::ImageSampling::UNIT_SQUARE,
                pixels.to_vec(),
            )
            .expect("valid input")
        };
        let original = input([[0.25, 0.5, 0.75, 1.0], [0.5, 0.25, 0.0, 1.0]]);
        let discarded = input([[0.75, 0.0, 0.25, 1.0], [0.25, 0.5, 0.75, 1.0]]);
        let next = input([[0.5, 0.75, 0.0, 1.0], [0.25, 0.0, 0.5, 1.0]]);
        let timing = OpenFxRenderTiming {
            frame: 0.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 24.0,
        };
        let parameters = BTreeMap::from([(
            "scale".to_owned(),
            OpenFxParameterBinding::constant(OpenFxParameterValue::Double(1.0)),
        )]);
        let initial = session.render(&timing, &parameters, &original, &mut || Ok(())).unwrap();
        assert_eq!(initial.pixels(), original.pixels());
        let first = session.take_feedback().expect("first feedback").snapshot;
        let process_id = session.process_id;
        let sequence = session.sequence;
        let reached = std::cell::Cell::new(false);
        let deadline = Instant::now() + Duration::from_secs(2);
        let sources = [source_frames::SourceFrame {
            time: timing.frame,
            x: 0,
            y: 0,
            frame: original.view(),
            rod: source_input::InputBounds::from_extent(0, 0, original.extent()).unwrap(),
            canonical_rod: [0.0, 0.0, 2.0, 1.0],
        }];
        let current;
        let mut request = FrameRequest::image(&discarded);
        match staged {
            StagedInput::Viewport => {}
            StagedInput::History => request.sources = &sources,
            StagedInput::Current => {
                let support = mondrian_effects::EffectImageSupport::rectangular_raster(
                    request.extent,
                    [0, 0],
                    request.extent,
                    request.sampling,
                )
                .unwrap();
                current = mondrian_effects::EffectFloatImage::from_frame(discarded.clone(), [0, 0])
                    .unwrap()
                    .with_support(support)
                    .unwrap();
                request.input = Some(EffectFloatImageInput::Complete(current.view()));
            }
        }
        let with_source = !matches!(staged, StagedInput::Viewport);
        #[cfg(target_os = "macos")]
        let transferred = with_source && session.source_transfer.is_some();
        #[cfg(target_os = "windows")]
        let transferred = matches!(staged, StagedInput::Current);
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let transferred = false;
        let result = session.render_owned(
            &OpenFxRenderTiming { frame: 1.0, ..timing },
            &parameters,
            request,
            Some(deadline),
            RenderObservation {
                owner: &mut source_input::ClosureOwner {
                    observe: &mut |_| {
                        Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
                    },
                    memory: &mut |_| Ok(true),
                },
                gui: mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                probe: &mut StopDuringRender {
                    reached: &reached,
                    at: if with_source {
                        StopAt::SourceStaged(deadline)
                    } else {
                        StopAt::InputCopied(deadline)
                    },
                },
            },
            reserve_native_output,
        );
        assert!(
            reached.get(),
            "input staging reached the selected stop boundary"
        );
        assert!(
            matches!(result, Err(OpenFxHostError::DeadlineExceeded)),
            "{result:?}"
        );
        assert_eq!(
            session.sequence, sequence,
            "no Render control bytes were sent"
        );
        assert_eq!(session.last_invocation, first.invocation());
        assert!(session.take_feedback().is_none());
        assert!(
            session.pending_inputs.is_empty(),
            "parent backing is released"
        );
        if transferred {
            assert_eq!(session.process.state, ProcessState::Settled);
            return;
        }
        assert_eq!(session.idle_reuse_sequence(), Some(sequence));
        let output = session
            .render(
                &OpenFxRenderTiming { frame: 2.0, ..timing },
                &parameters,
                &next,
                &mut || Ok(()),
            )
            .expect("next frame uses the original worker");
        assert_eq!(output.pixels(), next.pixels());
        let feedback = session.take_feedback().expect("next feedback").snapshot;
        assert_eq!(session.process_id, process_id);
        assert_eq!(feedback.native_owner(), first.native_owner());
        assert_eq!(feedback.invocation(), first.invocation() + 1);
        assert_eq!(session.sequence, sequence + 1);
        session.shutdown().expect("reused native worker settles");
    }

    #[test]
    #[ignore = "requires pinned Product worker and official Basic binary"]
    fn resident_final_publication_deadline_discards_admitted_frame_feedback() {
        actual_late_render(false);
    }

    #[test]
    #[ignore = "requires pinned Product worker and official Basic binary"]
    fn resident_settled_frame_reuses_owner_after_publication_deadline() {
        actual_late_render(true);
    }

    fn actual_late_render(scheduler_deadline: bool) {
        let mut session = prepare_basic(2, 1);
        let samples = [[0.25, 0.5, 0.75, 1.0], [0.5, 0.25, 0.0, 1.0]];
        let input = EffectFloatFrame::from_pixels(
            EffectFrameExtent::new(2, 1),
            session.input_format,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            samples.to_vec(),
        )
        .expect("valid input");
        let timing = OpenFxRenderTiming {
            frame: 0.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 24.0,
        };
        let parameters = BTreeMap::from([(
            "scale".to_owned(),
            OpenFxParameterBinding::constant(OpenFxParameterValue::Double(1.0)),
        )]);
        let output = session.render(&timing, &parameters, &input, &mut || Ok(())).unwrap();
        assert_eq!(output.pixels(), &samples);
        let first = session.take_feedback().expect("published frame feedback").snapshot;

        let process_id = session.process_id;
        let admitted = std::cell::Cell::new(false);
        let deadline = scheduler_deadline.then(|| Instant::now() + Duration::from_secs(2));
        let result = session.render_owned(
            &OpenFxRenderTiming { frame: 1.0, ..timing },
            &parameters,
            FrameRequest::image(&input),
            deadline,
            RenderObservation {
                owner: &mut source_input::ClosureOwner {
                    observe: &mut |_| {
                        if admitted.get() && deadline.is_none() {
                            Err(OpenFxHostError::DeadlineExceeded)
                        } else {
                            Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
                        }
                    },
                    memory: &mut |_| Ok(true),
                },
                gui: mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                probe: &mut StopDuringRender {
                    reached: &admitted,
                    at: StopAt::OutputAdmission(deadline),
                },
            },
            reserve_native_output,
        );
        assert!(admitted.get(), "native pixels reached output admission");
        assert!(
            matches!(result, Err(OpenFxHostError::DeadlineExceeded)),
            "{result:?}"
        );
        assert_eq!(session.native_owner, Some(first.native_owner()));
        assert_eq!(session.last_invocation, first.invocation() + 1);
        assert!(
            session.take_feedback().is_none(),
            "expired frame exposed successful feedback"
        );
        if scheduler_deadline {
            assert_eq!(
                session.settled_frame_stop_reuse_sequence(),
                Some(session.sequence)
            );
            assert_eq!(session.process.state, ProcessState::Running);
            assert!(session.pending_inputs.is_empty() && session.process.pending_output.is_none());
            let next = session
                .render(
                    &OpenFxRenderTiming { frame: 2.0, ..timing },
                    &parameters,
                    &input,
                    &mut || Ok(()),
                )
                .unwrap();
            assert_eq!(next.pixels(), &samples);
            let next = session.take_feedback().expect("next frame feedback").snapshot;
            assert_eq!(session.process_id, process_id);
            assert_eq!(next.native_owner(), first.native_owner());
            assert_eq!(next.invocation(), first.invocation() + 2);
            assert!(session.settled_frame_stop_reuse_sequence().is_none());
            session.shutdown().expect("same process settles after reuse");
        }
        assert_eq!(session.process.state, ProcessState::Settled);
    }

    #[test]
    #[ignore = "requires pinned Product and Basic to supervise the controlled terminal fixture"]
    fn canceled_terminal_releases_source_backing_before_os_exit_confirmation() {
        assert_stopped_source_backing(true, SubmissionStop::Cancel);
        assert_stopped_source_backing(false, SubmissionStop::Cancel);
    }

    #[test]
    #[ignore = "requires pinned Product and Basic to supervise the controlled terminal fixture"]
    fn submitted_expiry_transfers_the_original_source_backing_for_retirement() {
        assert_stopped_source_backing(true, SubmissionStop::ExpireInWriter);
        assert_stopped_source_backing(true, SubmissionStop::ExpireWaiting);
    }

    #[derive(Clone, Copy)]
    enum SubmissionStop {
        Cancel,
        ExpireInWriter,
        ExpireWaiting,
    }

    fn assert_stopped_source_backing(matches_serial: bool, stop: SubmissionStop) {
        let mut session = prepare_basic(2, 1);
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let control = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        configure(&peer, POLL).unwrap();
        configure(&control, POLL).unwrap();
        // Keep the actual process alive. Only its frame transport is replaced
        // so terminal order and serial are independent of native render timing.
        let _original_control = std::mem::replace(&mut session.control, control);
        let (sent, received) = std::sync::mpsc::channel();
        let responder = std::thread::spawn(move || {
            let deadline = Instant::now() + DEADLINE;
            let mut checkpoint = || check_owner(&mut || Ok(()), deadline);
            let render = read_packet::<Request>(&mut peer, &mut checkpoint).unwrap();
            let Request::Render { owner, sequence, sources: Some(sources), .. } = render else {
                panic!("expected committed Render with actual Source backing");
            };
            assert_eq!(sources.count(), 1);
            assert!(sources.bytes() > 0);
            sent.send(()).unwrap();
            let cancel = read_packet::<Request>(&mut peer, &mut checkpoint).unwrap();
            assert!(
                matches!(cancel, Request::Cancel { owner: current, sequence: serial }
                if current == owner && serial == sequence)
            );
            let sequence = if matches_serial {
                sequence
            } else {
                sequence - 1
            };
            write_packet(
                &mut peer,
                &Response::Canceled { owner, sequence, actions_closed: false },
                &mut checkpoint,
            )
            .unwrap();
        });
        let extent = EffectFrameExtent::new(2, 1);
        let input = EffectFloatFrame::from_pixels(
            extent,
            session.input_format,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            vec![[0.25, 0.5, 0.75, 1.0]; 2],
        )
        .expect("valid current and supplied historical Source image");
        let source = source_frames::SourceFrame {
            time: 0.0,
            x: 0,
            y: 0,
            frame: input.view(),
            rod: source_input::InputBounds::from_extent(0, 0, extent).unwrap(),
            canonical_rod: [0.0, 0.0, 2.0, 1.0],
        };
        let reached = std::cell::Cell::new(false);
        let expire = !matches!(stop, SubmissionStop::Cancel);
        let deadline = expire.then(|| Instant::now() + Duration::from_secs(2));
        struct FixtureOwner<'a> {
            reached: &'a std::cell::Cell<bool>,
            stop: SubmissionStop,
            deadline: Option<Instant>,
            received: &'a std::sync::mpsc::Receiver<()>,
            expired_in_writer: bool,
        }
        impl source_input::RenderOwner for FixtureOwner<'_> {
            fn observe(
                &mut self,
                _: OpenFxRenderObservation<'_>,
            ) -> Result<mondrian_effects::EffectProcessorQuestionState, OpenFxHostError>
            {
                if self.reached.get() {
                    match self.stop {
                        SubmissionStop::Cancel => return Err(OpenFxHostError::Canceled),
                        SubmissionStop::ExpireInWriter => {
                            // The peer must have decoded the complete request while
                            // the writer still owns its final checkpoint.
                            if self.received.recv_timeout(Duration::from_millis(100)).is_ok() {
                                self.expired_in_writer = true;
                                std::thread::sleep(
                                    self.deadline
                                        .unwrap()
                                        .saturating_duration_since(Instant::now()),
                                );
                            }
                        }
                        SubmissionStop::ExpireWaiting => {}
                    }
                }
                Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
            }
            fn acquire_memory(&mut self, _: usize) -> Result<bool, OpenFxHostError> {
                Ok(true)
            }
            fn allows_expired_retirement(&self) -> bool {
                !matches!(self.stop, SubmissionStop::Cancel)
            }
        }
        session.process.cleanup_hooks = Some(CleanupHooks::default());
        let mut owner = FixtureOwner {
            reached: &reached,
            stop,
            deadline,
            received: &received,
            expired_in_writer: false,
        };
        let result = session.render_owned(
            &OpenFxRenderTiming {
                frame: 1.0,
                frame_rate: 24.0,
                first_frame: 0.0,
                last_frame: 24.0,
            },
            &BTreeMap::new(),
            FrameRequest { sources: &[source], ..FrameRequest::image(&input) },
            deadline,
            RenderObservation {
                owner: &mut owner,
                gui: mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                probe: &mut StopDuringRender {
                    reached: &reached,
                    at: match stop {
                        SubmissionStop::ExpireInWriter => StopAt::DuringSubmission,
                        _ => StopAt::RequestCommitted(deadline),
                    },
                },
            },
            reserve_native_output,
        );
        let hooks = session.process.cleanup_hooks.take().expect("injected OS refusal");
        let state_at_return = session.process.state;
        if expire {
            assert_eq!(session.pending_inputs.len(), 1);
            assert!(session
                .stopped_retirement_backing(
                    mondrian_effects::EffectProcessorStopReason::DeadlineExpired
                )
                .is_some_and(|bytes| bytes >= 32));
            session.settle_stopped_invocation();
            assert!(
                matches!(result, Err(OpenFxHostError::DeadlineExceeded)),
                "{result:?}"
            );
        } else {
            assert!(
                matches!(result, Err(OpenFxHostError::Canceled)),
                "{result:?}"
            );
        }
        let sources_at_return = session.pending_inputs.len();
        session.process.terminate().expect("settle the same real child");
        responder.join().expect("controlled terminal exchanged");
        match stop {
            SubmissionStop::ExpireInWriter => assert!(owner.expired_in_writer && !reached.get()),
            _ => assert!(reached.get()),
        }
        assert_eq!(state_at_return, ProcessState::Retiring);
        assert_eq!(hooks.kills.get(), usize::from(!expire));
        assert_eq!(
            sources_at_return,
            usize::from(!matches_serial),
            "only the matching terminal ended the Source loan"
        );
        assert!(session.take_feedback().is_none());
    }

    fn actual_ingress_stop(reason: bool, stop_at: usize) {
        let (width, height) = (256, 257);
        let mut session = prepare_basic(width, height);
        let mut frame = EffectFloatFrame::from_pixels(
            EffectFrameExtent::new(width, height),
            session.input_format,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            vec![[0.25, -0.5, 1.5, 0.25]; (width * height) as usize],
        )
        .expect("initial valid complete image");
        let last = frame.len() - 1;
        frame.pixels_mut()[last][0] = f32::NAN;
        session.viewport.as_mut().unwrap().mapping[..session.frame_bytes].fill(0xa5);
        let timing = OpenFxRenderTiming {
            frame: 0.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 24.0,
        };
        let parameters = BTreeMap::from([(
            "scale".to_owned(),
            OpenFxParameterBinding::constant(OpenFxParameterValue::Double(1.0)),
        )]);
        let mut polls = 0;
        let mut reserved = false;
        let result = session.render_with_output_reservation(
            &timing,
            &parameters,
            &frame,
            &mut || {
                polls += 1;
                if polls == stop_at {
                    if reason {
                        Err(OpenFxHostError::DeadlineExceeded)
                    } else {
                        Err(OpenFxHostError::Canceled)
                    }
                } else {
                    Ok(())
                }
            },
            |pixels, count| {
                reserved = true;
                reserve_native_output(pixels, count)
            },
        );
        if reason {
            assert!(
                matches!(result, Err(OpenFxHostError::DeadlineExceeded)),
                "current deadline must precede invalid tail: {result:?}"
            );
        } else {
            assert!(
                matches!(result, Err(OpenFxHostError::Canceled)),
                "current cancel must precede invalid tail: {result:?}"
            );
        }
        assert_eq!(polls, stop_at);
        assert!(!reserved, "stopped ingress must precede output allocation");
        assert_eq!(
            session.sequence, 0,
            "no request/native invocation may advance"
        );
        assert!(
            session.viewport.as_ref().unwrap().mapping[..session.frame_bytes]
                .iter()
                .all(|byte| *byte == 0xa5),
            "no native source/image mutation"
        );
        session.shutdown().expect("join the sole ready worker");
    }
    #[test]
    #[ignore = "requires a matching fresh pinned product/helper and official Basic; no sleeps"]
    fn resident_ingress_current_cancel_wins_before_invalid_raster_scan() {
        const TEST: &str = "openfx_host::resident::ingress_owner_boundary_tests::resident_ingress_current_cancel_wins_before_invalid_raster_scan";
        if !super::super::shared_frame_tests::qualification_child(TEST, &[]) {
            return;
        }
        actual_ingress_stop(false, 1);
    }
    #[test]
    #[ignore = "requires a matching fresh pinned product/helper and official Basic; no sleeps"]
    fn resident_ingress_deadline_polls_before_nonfinite_second_block() {
        const TEST: &str = "openfx_host::resident::ingress_owner_boundary_tests::resident_ingress_deadline_polls_before_nonfinite_second_block";
        if !super::super::shared_frame_tests::qualification_child(TEST, &[]) {
            return;
        }
        actual_ingress_stop(true, 4);
    }

    #[test]
    #[ignore = "requires a matching Product worker and official Basic"]
    fn resident_cancel_precedes_worker_exit_at_render_checkpoint() {
        const TEST: &str = "openfx_host::resident::ingress_owner_boundary_tests::resident_cancel_precedes_worker_exit_at_render_checkpoint";
        if !super::super::shared_frame_tests::qualification_child(TEST, &[]) {
            return;
        }
        for canceled in [false, true] {
            let mut session = prepare_basic(1, 1);
            session.process.child.kill().expect("inject exit of this worker only");
            let deadline = Instant::now() + Duration::from_secs(5);
            while session.process.child.try_wait().unwrap().is_none() {
                assert!(
                    Instant::now() < deadline,
                    "worker exited within its test deadline"
                );
                thread::sleep(POLL);
            }
            // Reap the Child without updating the ProcessOwner state. At the
            // loop boundary the checkpoint and child exit are both observable.
            let when = OpenFxRenderTiming {
                frame: 0.0,
                frame_rate: 24.0,
                first_frame: 0.0,
                last_frame: 1.0,
            };
            let mut budget =
                question_budget::QuestionExecutionBudget::new(Instant::now() + DEADLINE, None);
            let result = session.await_render(
                &mut source_input::ClosureOwner {
                    observe: &mut |_| {
                        if canceled {
                            Err(OpenFxHostError::Canceled)
                        } else {
                            Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
                        }
                    },
                    memory: &mut |_| panic!("the dead worker cannot request memory"),
                },
                &mut budget,
                mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                None,
                &mut (),
                &mut 0,
                &mut None,
                &mut 0,
                &when,
                mondrian_core::ImageSampling::UNIT_SQUARE,
                0,
                0,
                FrameAction::Pixels,
                &mut None,
                None,
                None,
                &[],
                None,
            );
            assert!(session.process.state == ProcessState::Settled);
            match (canceled, result) {
                (true, Err(OpenFxHostError::Canceled)) => {}
                (false, Err(OpenFxHostError::WorkerFailed(reason)))
                    if reason.contains("native session exited") => {}
                (_, Err(error)) => panic!("unexpected render wait failure: {error}"),
                (_, Ok(_)) => panic!("an exited worker cannot publish a render result"),
            }
            session.shutdown().expect("the original process is settled");
        }
    }
}

#[cfg(all(test, windows))]
mod process_retirement_tests {
    use super::*;
    use std::cell::RefCell;
    use std::process::{Command, ExitStatus, Stdio};

    const READY_ENV: &str = "MONDRIAN_OPENFX_RETIREMENT_FIXTURE_READY";
    const EXIT_ENV: &str = "MONDRIAN_OPENFX_RETIREMENT_FIXTURE_EXIT";
    const FIXTURE: &str =
        "openfx_host::resident::process_retirement_tests::owned_sleeping_child_fixture";

    fn require_actual_job() {
        let mut inside = 0;
        // SAFETY: the current-process pseudo handle is valid; a null job asks
        // about any Job. `inside` is a live writable BOOL for this query only.
        // No handles are acquired or closed. The outer runner identifies the
        // actual owner Job; this local guard proves membership, not its identity.
        let ok = unsafe {
            windows_sys::Win32::System::JobObjects::IsProcessInJob(
                windows_sys::Win32::System::Threading::GetCurrentProcess(),
                std::ptr::null_mut(),
                &mut inside,
            )
        };
        assert_ne!(ok, 0, "Job query failed: {}", io::Error::last_os_error());
        assert_ne!(
            inside, 0,
            "requires an actual outer owner Job before spawning"
        );
    }

    #[test]
    #[ignore = "direct child fixture; invoke only through a Job-contained retirement test"]
    fn owned_sleeping_child_fixture() {
        require_actual_job();
        let ready = PathBuf::from(std::env::var_os(READY_ENV).expect("exclusive ready path"));
        let exit = PathBuf::from(std::env::var_os(EXIT_ENV).expect("exclusive exit path"));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(ready)
            .expect("create-only readiness marker");
        writeln!(file, "{}", std::process::id()).expect("complete readiness marker");
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if exit.exists() {
                std::process::exit(7);
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("outer owner failed to settle its sleeping child");
    }

    pub(super) fn sleeping_owner() -> (ProcessOwner, tempfile::TempDir) {
        require_actual_job();
        let directory = tempfile::tempdir().expect("exclusive child markers");
        let ready = directory.path().join("ready");
        let child = Command::new(std::env::current_exe().expect("current libtest executable"))
            .args([
                "--exact",
                FIXTURE,
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(READY_ENV, &ready)
            .env(EXIT_ENV, directory.path().join("exit"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn actual inherited-Job child");
        // Wrap immediately: all later assertion/unwind paths use the same
        // production cleanup, never ignored kill followed by unconditional wait.
        let mut owner = ProcessOwner {
            child,
            binary: None,
            instance_lease: None,
            described_instance_policy: None,
            render_lease: None,
            pending_output: None,
            state: ProcessState::Running,
            close_trace: close_observation::Trace::default(),
            cleanup_hooks: None,
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(Instant::now() < deadline, "child readiness deadline");
            assert!(owner.child.try_wait().expect("observe startup").is_none());
            if let Ok(marker) = std::fs::read_to_string(&ready)
                && let Ok(pid) = marker.trim().parse::<u32>()
            {
                assert_eq!(
                    pid,
                    owner.child.id(),
                    "marker belongs to exact retained Child"
                );
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        (owner, directory)
    }

    fn await_exit(child: &mut Child) -> ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(
                Instant::now() < deadline,
                "actual exit observation deadline"
            );
            if let Some(status) = child.try_wait().expect("nonblocking exit observation") {
                return status;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    pub(super) fn request_natural_exit(directory: &tempfile::TempDir) {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(directory.path().join("exit"))
            .expect("create-only natural exit request");
    }

    fn refusal_text(result: Result<(), OpenFxHostError>, pid: u32) -> String {
        let Err(OpenFxHostError::Unavailable(text)) = result else {
            panic!("expected exact typed unconfirmed cleanup refusal: {result:?}");
        };
        assert!(text.contains(&format!("pid={pid}")), "{text}");
        text
    }

    pub(super) fn assert_settled_idempotent(owner: &mut ProcessOwner) {
        assert_eq!(owner.state, ProcessState::Settled);
        owner
            .terminate_with(
                |_| panic!("settled owner must not observe again"),
                |_| panic!("settled owner must not kill again"),
                |_| panic!("settled owner must not wait again"),
            )
            .expect("idempotent settlement");
        assert!(owner.child.try_wait().expect("actual child exit retained").is_some());
    }

    #[test]
    #[ignore = "requires actual outer owner Job; existing held-child fixture only"]
    fn resident_event_wait_keeps_held_child_then_observes_same_natural_exit() {
        let (mut owner, directory) = sleeping_owner();
        let pid = owner.child.id();
        let mut queries = close_observation::ExitQueryProbe::default();
        assert!(retirement_wait::wait_for_exit(
            &mut owner.child,
            Duration::ZERO,
            Some(&mut queries)
        )
        .expect("finite held-child timeout")
        .is_none());
        assert_eq!(owner.state, ProcessState::Running);
        assert_eq!(owner.child.id(), pid);
        assert!(owner.child.try_wait().expect("timeout did not kill the child").is_none());
        request_natural_exit(&directory);
        // The existing fixture uses this five-second exit boundary; this is not
        // a new product shutdown budget or an exit-performance qualification.
        let deadline = Instant::now() + Duration::from_secs(5);
        let observed = loop {
            if let Some(observed) = observe_retirement_exit(deadline, Instant::now, || {
                retirement_wait::wait_for_exit(
                    &mut owner.child,
                    deadline.saturating_duration_since(Instant::now()),
                    Some(&mut queries),
                )
            })
            .expect("same borrowed handle waits only until the original fixture deadline")
            {
                break observed;
            }
        };
        assert_eq!(owner.child.id(), pid);
        assert_eq!(observed.status.code(), Some(7));
        owner.confirmed_exit();
        assert!(
            matches!(observed.graceful, Err(OpenFxHostError::WorkerFailed(detail))
            if detail == observed.status.to_string())
        );
        assert_settled_idempotent(&mut owner);
    }

    #[test]
    #[ignore = "requires actual outer owner Job; spawns one owned native OS child"]
    fn resident_process_initial_exit_settles_without_kill_or_wait() {
        let (mut owner, directory) = sleeping_owner();
        request_natural_exit(&directory);
        assert_eq!(await_exit(&mut owner.child).code(), Some(7));
        let trace = RefCell::new(Vec::new());
        let mut cleanup_probe = close_observation::CleanupProbe::new(true);
        owner
            .terminate_with_probe(
                |child| {
                    trace.borrow_mut().push("observe");
                    child.try_wait()
                },
                |_| panic!("initial exit must not kill"),
                |_| panic!("initial exit must not wait"),
                &mut cleanup_probe,
            )
            .expect("actual initially exited child");
        assert_eq!(trace.into_inner(), ["observe"]);
        let (result, flags, value) =
            cleanup_probe.operation(close_observation::CleanupStep::InitialObservation);
        assert_eq!((result, flags & !1, value), (2, 2, 7));
        for step in [
            close_observation::CleanupStep::Kill,
            close_observation::CleanupStep::FinalObservation,
            close_observation::CleanupStep::Wait,
        ] {
            assert_eq!(cleanup_probe.operation(step), (0, 0, 0));
        }
        assert_settled_idempotent(&mut owner);
    }

    #[test]
    #[ignore = "requires actual outer owner Job; refusal injection with actual live retained child"]
    fn resident_process_refused_live_kill_retains_child_and_retry_settles() {
        let (mut owner, _directory) = sleeping_owner();
        let pid = owner.child.id();
        let trace = RefCell::new(Vec::new());
        let result = owner.terminate_with(
            |child| {
                trace.borrow_mut().push("observe");
                child.try_wait()
            },
            |_| {
                trace.borrow_mut().push("kill");
                Err(io::Error::from_raw_os_error(5))
            },
            |_| panic!("unconfirmed failed kill must never wait"),
        );
        let text = refusal_text(result, pid);
        assert!(
            text.contains("raw_os=Some(5)") && text.contains("child still running"),
            "{text}"
        );
        assert_eq!(trace.into_inner(), ["observe", "kill", "observe"]);
        assert_eq!(owner.state, ProcessState::Retiring);
        assert_eq!(owner.child.id(), pid);
        assert!(owner.child.try_wait().expect("actual refusal retained live child").is_none());
        assert!(matches!(
            owner.check_liveness(),
            Err(OpenFxHostError::Unavailable(_))
        ));
        assert_eq!(owner.state, ProcessState::Retiring, "no re-admission");
        owner.terminate().expect("real kill/reap retry");
        assert_settled_idempotent(&mut owner);
    }

    #[test]
    #[ignore = "requires actual outer owner Job; actual natural exit after controlled kill refusal"]
    fn resident_process_refused_kill_exit_race_observes_settlement_without_wait() {
        let (mut owner, directory) = sleeping_owner();
        let trace = RefCell::new(Vec::new());
        owner
            .terminate_with(
                |child| {
                    trace.borrow_mut().push("observe");
                    child.try_wait()
                },
                |child| {
                    trace.borrow_mut().push("kill");
                    request_natural_exit(&directory);
                    assert_eq!(await_exit(child).code(), Some(7));
                    Err(io::Error::from_raw_os_error(5))
                },
                |_| panic!("refused kill with confirmed exit must not wait"),
            )
            .expect("same actual child exited naturally before post-kill observation");
        assert_eq!(trace.into_inner(), ["observe", "kill", "observe"]);
        assert_settled_idempotent(&mut owner);
    }

    #[test]
    #[ignore = "requires actual outer owner Job; observation/kill failure injection"]
    fn resident_process_observation_and_kill_errors_preserve_stages_and_retirement() {
        let (mut owner, _directory) = sleeping_owner();
        let trace = RefCell::new(Vec::new());
        let mut cleanup_probe = close_observation::CleanupProbe::new(true);
        let mut observations = 0;
        let result = owner.terminate_with_probe(
            |_| {
                trace.borrow_mut().push("observe");
                observations += 1;
                Err(io::Error::from_raw_os_error(if observations == 1 {
                    87
                } else {
                    6
                }))
            },
            |_| {
                trace.borrow_mut().push("kill");
                Err(io::Error::from_raw_os_error(5))
            },
            |_| panic!("failed observations/refused kill must not wait"),
            &mut cleanup_probe,
        );
        let text = refusal_text(result, owner.child.id());
        for evidence in [
            "initial try_wait=failed",
            "post-kill try_wait failed",
            "raw_os=Some(87)",
            "raw_os=Some(6)",
            "raw_os=Some(5)",
        ] {
            assert!(text.contains(evidence), "missing {evidence}: {text}");
        }
        assert_eq!(trace.into_inner(), ["observe", "kill", "observe"]);
        for (step, raw_os) in [
            (close_observation::CleanupStep::InitialObservation, 87),
            (close_observation::CleanupStep::Kill, 5),
            (close_observation::CleanupStep::FinalObservation, 6),
        ] {
            let (result, flags, value) = cleanup_probe.operation(step);
            assert_eq!((result, flags & !1, value), (4, 8, raw_os));
        }
        assert_eq!(
            cleanup_probe.operation(close_observation::CleanupStep::Wait),
            (0, 0, 0)
        );
        assert_eq!(owner.state, ProcessState::Retiring);
        assert!(owner.child.try_wait().expect("injection retained actual live child").is_none());
        assert!(matches!(
            owner.check_liveness(),
            Err(OpenFxHostError::Unavailable(_))
        ));
        owner.terminate().expect("real cleanup after controlled OS errors");
        assert_settled_idempotent(&mut owner);
    }

    #[test]
    #[ignore = "requires actual outer owner Job; real kill with controlled reap failure"]
    fn resident_process_successful_kill_failed_wait_retains_then_observes_exit() {
        let (mut owner, _directory) = sleeping_owner();
        let trace = RefCell::new(Vec::new());
        let mut cleanup_probe = close_observation::CleanupProbe::new(true);
        let result = owner.terminate_with_probe(
            |child| {
                trace.borrow_mut().push("observe");
                child.try_wait()
            },
            |child| {
                trace.borrow_mut().push("kill");
                child.kill()
            },
            |_| {
                trace.borrow_mut().push("wait");
                Err(io::Error::from_raw_os_error(6))
            },
            &mut cleanup_probe,
        );
        let text = refusal_text(result, owner.child.id());
        assert!(
            text.contains("reap failed") && text.contains("raw_os=Some(6)"),
            "{text}"
        );
        assert_eq!(trace.into_inner(), ["observe", "kill", "wait"]);
        let (result, flags, value) = cleanup_probe.operation(close_observation::CleanupStep::Wait);
        assert_eq!((result, flags & !1, value), (4, 8, 6));
        assert_eq!(
            cleanup_probe.operation(close_observation::CleanupStep::FinalObservation),
            (0, 0, 0)
        );
        assert_eq!(owner.state, ProcessState::Retiring);
        await_exit(&mut owner.child);
        owner
            .terminate_with(
                Child::try_wait,
                |_| panic!("exit retry must not kill"),
                |_| panic!("exit retry must not wait"),
            )
            .expect("actual exit observation settles failed reap");
        assert_settled_idempotent(&mut owner);
    }

    #[test]
    #[ignore = "requires actual outer owner Job; accepted-but-pending kill with real retained Child"]
    fn resident_termination_wait_deadline_retains_child_and_records_cleanup_failure() {
        let (mut owner, directory) = sleeping_owner();
        let pid = owner.child.id();
        let mut probe = close_observation::CleanupProbe::new(true);
        // Accepted kill is injected; the real Child remains held on its original
        // marker. The production cleanup wait must return without claiming exit.
        let result = owner.terminate_with_probe(
            Child::try_wait,
            |_| Ok(()),
            ProcessOwner::wait_after_kill,
            &mut probe,
        );
        let text = refusal_text(result, pid);
        assert!(
            text.contains("reap failed") && text.contains("TimedOut"),
            "{text}"
        );
        assert_eq!(owner.state, ProcessState::Retiring);
        assert_eq!(owner.child.id(), pid);
        assert!(owner.child.try_wait().expect("same Child remains live").is_none());
        assert!(directory.path().is_dir());
        assert!(matches!(
            owner.check_liveness(),
            Err(OpenFxHostError::Unavailable(_))
        ));
        let (result, flags, value) = probe.operation(close_observation::CleanupStep::Wait);
        assert_eq!((result, flags & !1, value), (4, 0, 0));
        assert_eq!(probe.operation(close_observation::CleanupStep::Kill).0, 3);
        assert_eq!(
            probe.operation(close_observation::CleanupStep::FinalObservation),
            (0, 0, 0)
        );
        owner.terminate().expect("actual kill and bounded reap on the original owner");
        assert_eq!(owner.child.id(), pid);
        assert_settled_idempotent(&mut owner);
    }

    #[test]
    #[ignore = "requires actual outer owner Job; real kill and real reap"]
    fn resident_process_successful_kill_and_wait_settles_once() {
        let (mut owner, _directory) = sleeping_owner();
        let trace = RefCell::new(Vec::new());
        let mut cleanup_probe = close_observation::CleanupProbe::new(true);
        owner
            .terminate_with_probe(
                |child| {
                    trace.borrow_mut().push("observe");
                    child.try_wait()
                },
                |child| {
                    trace.borrow_mut().push("kill");
                    child.kill()
                },
                |child| {
                    trace.borrow_mut().push("wait");
                    child.wait()
                },
                &mut cleanup_probe,
            )
            .expect("real actual child kill and reap");
        assert_eq!(trace.into_inner(), ["observe", "kill", "wait"]);
        assert_eq!(
            cleanup_probe.operation(close_observation::CleanupStep::InitialObservation).0,
            1
        );
        assert_eq!(
            cleanup_probe.operation(close_observation::CleanupStep::Kill).0,
            3
        );
        assert_eq!(
            cleanup_probe.operation(close_observation::CleanupStep::Wait).0,
            2
        );
        assert_eq!(
            cleanup_probe.operation(close_observation::CleanupStep::FinalObservation),
            (0, 0, 0)
        );
        assert_settled_idempotent(&mut owner);
    }

    // Real shutdown transport/mapping and an actual retained Child. This does
    // not claim native OFX Ready/Render for the controlled TCP session.
    fn shutdown_primary_after_cleanup_refusal(wrong_response: bool) {
        let (process, _directory) = sleeping_owner();
        let pid = process.child.id();
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .expect("exclusive shutdown endpoint");
        let control = TcpStream::connect(listener.local_addr().expect("endpoint"))
            .expect("real shutdown control");
        let (mut peer, _) = listener.accept().expect("real shutdown peer");
        configure(&control, POLL).expect("bounded session control");
        configure(&peer, POLL).expect("bounded peer control");
        let file = tempfile::NamedTempFile::new().expect("retained frame file");
        file.as_file().set_len(32).expect("one input and output pixel");
        // SAFETY: this same exact-sized file remains owned by the session.
        let mut shared = unsafe { MmapOptions::new().len(32).map_mut(file.as_file()) }
            .expect("real shared mapping");
        shared.fill(0xa5);
        let mut session = OpenFxFilterSession {
            process,
            pending_inputs: Vec::new(),
            #[cfg(target_os = "macos")]
            source_transfer: None,
            control,
            viewport: Some(ViewportBacking { mapping: shared, file: ViewportFile::Named(file) }),
            plugin_identifier: "org.mondrian.test.process-owner".into(),
            width: 1,
            height: 1,
            frame_bytes: 16,
            sequence: 0,
            input_format: mondrian_effects::EffectValueFormat::new(
                mondrian_effects::EffectWorkingPrecision::Float32,
                mondrian_effects::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightFloat,
            ),
            render_mode: OpenFxRenderMode::Independent,
            backend: OpenFxRenderBackend::Cpu,
            viewer_overlay: OpenFxOverlayMode::Disabled,
            callback_capacity: 1,
            parameter_bytes_support: OpenFxBytesSupport::Disabled,
            worker_residency: WorkerResidency::default(),
            confirmed_bytes: parameter_bytes::Confirmed::default(),
            interaction_frame: None,
            legacy_overlay_prepared: false,
            next_viewer_edit_sequence: None,
            context: OpenFxContext::Filter,
            owner: mondrian_core::EffectProcessorOwnerId::new(),
            input_layout: OpenFxInputLayout::Source,
            process_id: std::num::NonZeroU32::new(pid).expect("actual child PID"),
            native_owner: None,
            last_invocation: 0,
            settled_late_sequence: None,
            stopped_retirement: None,
            persistent_revision: 0,
            progress_generation: 0,
            feedback: None,
            response_reader: pump::PacketReader::acquire().expect("original response reader"),
            request_writer: pump::PacketWriter::acquire().expect("original request writer"),
        };
        if wrong_response {
            write_packet(
                &mut peer,
                &Response::Connected { version: VERSION, nonce: "not-closed".to_owned() },
                &mut || Ok(()),
            )
            .expect("real wrong response packet");
        }
        session.process.cleanup_hooks = Some(CleanupHooks::default());
        let result = session.shutdown();
        let hooks = session.process.cleanup_hooks.take().expect("cleanup refusal installed");
        let state_after_failure = session.process.state;
        let pid_after_failure = session.process.child.id();
        let live_after_failure = session.process.child.try_wait().expect("observe exact child");
        let refused_readmission = session.process.check_liveness();
        // Before the intentional baseline assertion, reap this same original
        // owner for real. A target RED must not create a second Job/outlive RED.
        session.process.terminate().expect("same owner actual kill/reap retry");
        assert_settled_idempotent(&mut session.process);
        let read_deadline = Instant::now() + Duration::from_secs(5);
        let request: Request = read_packet(&mut peer, &mut || {
            check_owner(&mut || Ok(()), read_deadline)
        })
        .expect("original Shutdown actually crossed TCP");
        assert!(matches!(request, Request::Shutdown {}));
        assert_eq!(state_after_failure, ProcessState::Retiring);
        assert_eq!(pid_after_failure, pid);
        assert!(
            live_after_failure.is_none(),
            "refusal retained the same live child"
        );
        assert!(matches!(
            refused_readmission,
            Err(OpenFxHostError::Unavailable(_))
        ));
        assert_eq!(hooks.observations.get(), 2);
        assert_eq!(hooks.kills.get(), 1);
        assert_eq!(session.sequence, 0);
        assert_eq!(session.native_owner, None);
        assert_eq!(session.last_invocation, 0);
        assert!(session.viewport.as_ref().unwrap().mapping.iter().all(|byte| *byte == 0xa5));
        if wrong_response {
            assert!(
                matches!(result, Err(OpenFxHostError::Unavailable(ref detail))
                    if detail == "native session did not close"),
                "OFX shutdown primary response detail must survive cleanup refusal: {result:?}"
            );
        } else {
            assert!(
                matches!(result, Err(OpenFxHostError::DeadlineExceeded)),
                "OFX shutdown primary DeadlineExceeded must survive cleanup refusal: {result:?}"
            );
        }
        session.shutdown().expect("settled shutdown remains idempotent");
    }

    #[test]
    #[ignore = "requires actual outer owner Job; real TCP shutdown deadline plus OS cleanup refusal"]
    fn resident_shutdown_deadline_preserves_primary_after_cleanup_refusal() {
        shutdown_primary_after_cleanup_refusal(false);
    }

    #[test]
    #[ignore = "requires actual outer owner Job; real wrong shutdown response plus OS cleanup refusal"]
    fn resident_shutdown_wrong_response_preserves_primary_after_cleanup_refusal() {
        shutdown_primary_after_cleanup_refusal(true);
    }

    #[test]
    #[ignore = "requires actual outer owner Job, pinned product worker and official Basic"]
    fn resident_render_cancel_preserves_primary_after_cleanup_refusal() {
        require_actual_job();
        let helper =
            PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").expect("pinned product"));
        let binary = PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_REFERENCE_BINARY").expect("official Basic"),
        );
        let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary)
            .expect("actual inspection");
        let format = mondrian_effects::EffectValueFormat::new(
            mondrian_effects::EffectWorkingPrecision::Float32,
            mondrian_effects::EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightFloat,
        );
        let input = EffectFloatFrame::from_pixels(
            mondrian_effects::EffectFrameExtent::new(1, 1),
            format,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            vec![[0.25, 0.5, 0.75, 0.5]],
        )
        .expect("authored frame");
        let mut session = OpenFxFilterSession::prepare(
            &helper,
            &inspection,
            "uk.co.thefoundry.BasicGainPlugin",
            1,
            1,
            format,
            mondrian_effects::EffectProjectGeometry::new(
                1,
                1,
                mondrian_core::SampleAspectRatio::SQUARE,
            )
            .expect("explicit owner project geometry"),
            &mut || Ok(()),
        )
        .expect("actual native Ready");
        let pid = session.process.child.id();
        session.viewport.as_mut().unwrap().mapping.fill(0xa5);
        session.process.cleanup_hooks = Some(CleanupHooks::default());
        let result = session.render(
            &OpenFxRenderTiming {
                frame: 0.0,
                frame_rate: 24.0,
                first_frame: 0.0,
                last_frame: 24.0,
            },
            &BTreeMap::new(),
            &input,
            &mut || Err(OpenFxHostError::Canceled),
        );
        let hooks = session.process.cleanup_hooks.take().expect("cleanup refusal installed");
        let state_after_failure = session.process.state;
        let pid_after_failure = session.process.child.id();
        let live_after_failure = session.process.child.try_wait().expect("observe exact child");
        let refused_readmission = session.process.check_liveness();
        session.process.terminate().expect("same owner actual native kill/reap retry");
        assert_settled_idempotent(&mut session.process);
        assert_eq!(state_after_failure, ProcessState::Retiring);
        assert_eq!(pid_after_failure, pid);
        assert!(live_after_failure.is_none());
        assert!(matches!(
            refused_readmission,
            Err(OpenFxHostError::Unavailable(_))
        ));
        assert_eq!(hooks.observations.get(), 2);
        assert_eq!(hooks.kills.get(), 1);
        assert_eq!(session.sequence, 0);
        assert_eq!(session.native_owner, None);
        assert_eq!(session.last_invocation, 0);
        assert!(session.viewport.as_ref().unwrap().mapping.iter().all(|byte| *byte == 0xa5));
        assert_eq!(input.pixels(), &[[0.25, 0.5, 0.75, 0.5]]);
        assert!(
            matches!(result, Err(OpenFxHostError::Canceled)),
            "OFX render admission primary Canceled must survive cleanup refusal: {result:?}"
        );
        session.shutdown().expect("settled shutdown remains idempotent");
    }

    #[test]
    #[ignore = "requires actual outer owner Job, pinned product worker and official Basic"]
    fn resident_retiring_session_refuses_render_and_shutdown_skips_control_packet() {
        require_actual_job();
        let helper =
            PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").expect("pinned product"));
        let binary = PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_REFERENCE_BINARY").expect("official Basic"),
        );
        let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary)
            .expect("actual inspection");
        let format = mondrian_effects::EffectValueFormat::new(
            mondrian_effects::EffectWorkingPrecision::Float32,
            mondrian_effects::EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightFloat,
        );
        let input = EffectFloatFrame::from_pixels(
            mondrian_effects::EffectFrameExtent::new(1, 1),
            format,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            vec![[0.25, 0.5, 0.75, 0.5]],
        )
        .expect("authored frame");
        let mut session = OpenFxFilterSession::prepare(
            &helper,
            &inspection,
            "uk.co.thefoundry.BasicGainPlugin",
            1,
            1,
            format,
            mondrian_effects::EffectProjectGeometry::new(
                1,
                1,
                mondrian_core::SampleAspectRatio::SQUARE,
            )
            .expect("explicit owner project geometry"),
            &mut || Ok(()),
        )
        .expect("actual native session");
        let pid = session.process.child.id();
        let native_owner = session.native_owner;
        let last_invocation = session.last_invocation;
        session.viewport.as_mut().unwrap().mapping.fill(0xa5);
        let result = session.process.terminate_with(
            Child::try_wait,
            |_| Err(io::Error::from_raw_os_error(5)),
            |_| panic!("refused live kill must not wait"),
        );
        refusal_text(result, pid);
        assert_eq!(session.process.state, ProcessState::Retiring);
        assert!(session
            .process
            .child
            .try_wait()
            .expect("actual retained native child")
            .is_none());
        let timing = OpenFxRenderTiming {
            frame: 0.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 24.0,
        };
        let parameters = BTreeMap::from([(
            "scale".to_owned(),
            OpenFxParameterBinding::constant(OpenFxParameterValue::Double(1.0)),
        )]);
        let output = session.render(&timing, &parameters, &input, &mut || Ok(()));
        assert!(
            matches!(output, Err(OpenFxHostError::Unavailable(_))),
            "retired work refused: {output:?}"
        );
        assert_eq!(session.sequence, 0);
        assert_eq!(session.process.child.id(), pid);
        assert_eq!(session.native_owner, native_owner);
        assert_eq!(session.last_invocation, last_invocation);
        assert!(
            session.viewport.as_ref().unwrap().mapping.iter().all(|byte| *byte == 0xa5),
            "no native/shared frame mutation"
        );
        // Closing this write half makes a mistakenly submitted Shutdown packet
        // fail. Retiring cleanup must go straight to its retained Child instead.
        session
            .control
            .shutdown(std::net::Shutdown::Write)
            .expect("close local control writer");
        session.shutdown().expect("retiring cleanup sends no control packet");
        assert_settled_idempotent(&mut session.process);
        session.shutdown().expect("session shutdown is idempotent");
    }
}

#[cfg(test)]
mod generator_storage_tests {
    use super::*;
    #[test]
    fn generator_has_one_output_mapping_no_source_and_exact_per_context_charge() {
        let filter = OpenFxFilterSession::storage_for_context(3, 2, OpenFxContext::Filter).unwrap();
        let generator =
            OpenFxFilterSession::storage_for_context(3, 2, OpenFxContext::Generator).unwrap();
        let frame_bytes = 3 * 2 * 16;
        #[cfg(not(target_os = "macos"))]
        let extra_shared = frame_bytes;
        #[cfg(target_os = "macos")]
        let extra_shared = anonymous_frame::physical_extent(2 * frame_bytes).unwrap()
            - anonymous_frame::physical_extent(frame_bytes).unwrap();
        assert_eq!(
            filter.retained_bytes() - generator.retained_bytes(),
            extra_shared
        );
        assert_eq!(
            filter.active_peak_bytes() - generator.active_peak_bytes(),
            extra_shared
        );
        assert_eq!(
            generator.active_peak_bytes() - generator.retained_bytes(),
            3 * 2 * 16,
            "returned Vec overlaps resident mapping; dynamic native scratch needs a separate bank grant"
        );
        let file = tempfile::NamedTempFile::new().unwrap();
        file.as_file().set_len(3 * 2 * 16).unwrap();
        let mut prepare = Prepare {
            viewer_overlay: OpenFxOverlayMode::Disabled,
            context: OpenFxContext::Generator,
            input_layout: OpenFxInputLayout::for_context(OpenFxContext::Generator).unwrap(),
            render_mode: OpenFxRenderMode::Independent,
            backend: OpenFxRenderBackend::Cpu,
            opencl_device: None,
            callback_workers: 1,
            parameter_bytes_support: OpenFxBytesSupport::Disabled,
            version: VERSION,
            nonce: "nonce".to_owned(),
            binary_path: PathBuf::new(),
            bundle_path: PathBuf::new(),
            binary_content: VerifiedBinaryContent::empty_fixture(),
            plugin: OpenFxPluginDescriptor {
                identifier: "test.generator".to_owned(),
                api_version: 1,
                version_major: 1,
                version_minor: 0,
            },
            width: 3,
            height: 2,
            viewport: Some(ViewportStorage::File { path: file.path().to_path_buf() }),
            input_alpha: mondrian_core::ColorFrameAlpha::StraightFloat,
            owner: mondrian_core::EffectProcessorOwnerId::new(),

            project_geometry: mondrian_effects::EffectProjectGeometry::new(
                3,
                2,
                mondrian_core::SampleAspectRatio::SQUARE,
            )
            .expect("explicit owner project geometry"),
        };
        {
            let (_, viewport) = map_fixture_frames(&prepare).expect("only Output mapping");
            let WorkerViewport { input: source, output, .. } = viewport.unwrap();
            assert!(source.is_none());
            assert_eq!(output.len(), 3 * 2 * 16);
        }
        prepare.context = OpenFxContext::Filter;
        assert!(
            map_fixture_frames(&prepare).is_err(),
            "one mapping cannot impersonate Filter input/output"
        );
        let mut encoded = serde_json::to_value(&prepare).unwrap();
        encoded.as_object_mut().unwrap().remove("context");
        assert!(
            serde_json::from_value::<Prepare>(encoded.clone()).is_err(),
            "no contextless fallback"
        );
        encoded["context"] = serde_json::json!("unrecognized_context");
        assert!(
            serde_json::from_value::<Prepare>(encoded).is_err(),
            "unimplemented context cannot map/load"
        );

        #[cfg(target_os = "macos")]
        {
            let bytes = (prepare.width * prepare.height) as usize * size_of::<[f32; 4]>();
            let (mut sender, receiver) = source_transfer::test_pair();
            let mut backing = ViewportBacking::create(2 * bytes).unwrap();
            backing.mapping[..bytes].fill(0x71);
            backing.mapping[bytes..].fill(0x23);
            prepare.viewport = Some(backing.publish(&mut sender).unwrap());
            assert!(
                map_fixture_frames(&prepare).is_err(),
                "requires its Source channel"
            );
            let (mapped_bytes, viewport) = map_frames(&prepare, Some(&receiver)).unwrap();
            assert_eq!(mapped_bytes, bytes);
            let mut viewport = viewport.unwrap();
            assert!(viewport.input.as_ref().unwrap().iter().all(|byte| *byte == 0x71));
            assert!(viewport.output.iter().all(|byte| *byte == 0x23));
            viewport.output.fill(0x86);
            drop(viewport);
            assert!(backing.mapping[..bytes].iter().all(|byte| *byte == 0x71));
            assert!(backing.mapping[bytes..].iter().all(|byte| *byte == 0x86));

            let oversized =
                ViewportBacking::create(anonymous_frame::physical_extent(2 * bytes).unwrap() + 1)
                    .unwrap();
            prepare.viewport = Some(oversized.publish(&mut sender).unwrap());
            assert!(
                matches!(map_frames(&prepare, Some(&receiver)), Err(OpenFxHostError::Invalid(reason)) if reason == "shared frame has an invalid size")
            );
        }
    }
}

#[cfg(test)]
mod transient_memory_tests {
    use super::*;

    #[test]
    #[ignore = "requires the Product worker and GeneratorProbe sparse_output mode"]
    fn explicit_output_growth_preserves_live_views_and_retires_after_refusal() {
        assert_eq!(
            std::env::var("MONDRIAN_OPENFX_GENERATOR_MODE").unwrap(),
            "sparse_output"
        );
        let product = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
        let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERATOR_BINARY").unwrap());
        let inspection = crate::openfx_adapter::inspect_openfx_binary(&product, &binary).unwrap();
        let par = mondrian_core::SampleAspectRatio::new(2, 1).unwrap();
        let sampling =
            mondrian_core::ImageSampling::new(par, [mondrian_core::Rational::new(1, 1); 2])
                .unwrap();
        let format = mondrian_effects::EffectValueFormat::new(
            mondrian_effects::EffectWorkingPrecision::Float32,
            mondrian_effects::EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::PremultipliedFloat,
        );
        let mut session = OpenFxFilterSession::prepare_generator(
            &product,
            &inspection,
            "org.mondrian.fixture.ofx-generator",
            3,
            2,
            format,
            EffectProjectGeometry::new(3, 2, par).unwrap(),
            &mut || Ok(()),
        )
        .unwrap();
        let render = |session: &mut OpenFxFilterSession, frame, limit, charges: &mut Vec<usize>| {
            session.generate_observed_with_memory(
                &OpenFxRenderTiming {
                    frame,
                    frame_rate: 24.,
                    first_frame: 0.,
                    last_frame: 4.,
                },
                sampling,
                &BTreeMap::new(),
                None,
                mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                &mut |required| {
                    charges.push(required);
                    Ok(required <= limit)
                },
                &mut |_| Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable),
            )
        };
        let mut visible = Vec::new();
        let before = render(&mut session, 0., usize::MAX, &mut visible).unwrap();
        let owner = session.take_feedback().unwrap().snapshot.native_owner();
        let visible_limit = *visible.last().unwrap();
        let mut expanded = Vec::new();
        let after = render(&mut session, 1., usize::MAX, &mut expanded).unwrap();
        assert_eq!(after.pixels(), before.pixels());
        assert!(after.pixels().iter().all(|pixel| *pixel == [0.25, 0.5, 0.75, 1.0]));
        assert_eq!(
            session.take_feedback().unwrap().snapshot.native_owner(),
            owner
        );
        assert_eq!(&expanded[..visible.len()], &visible);
        assert_eq!(expanded.len(), visible.len() + 2);
        assert!(expanded[visible.len() - 1..].windows(2).all(|window| window[0] < window[1]));

        let mut denied = Vec::new();
        let Err(OpenFxHostError::OutputGrowthRefused { required_bytes }) =
            render(&mut session, 2., visible_limit, &mut denied)
        else {
            panic!("explicit Output growth must return the actual in-render budget refusal");
        };
        assert_eq!(required_bytes, *denied.last().unwrap());
        assert_eq!(&denied[..visible.len()], &visible);
        assert!(required_bytes > visible_limit);
        assert!(session.take_feedback().is_none());
        assert_eq!(session.process.state, ProcessState::Settled);
    }

    #[test]
    #[ignore = "requires the Product worker and Natron 2.5.0 Transform 1.0"]
    fn published_transform_large_domain_preserves_viewport_pixels_and_owner() {
        use mondrian_core::{ColorFrameAlpha, ImageSampling, SampleAspectRatio};
        use mondrian_effects::{
            EffectColorDomain, EffectFrameExtent, EffectValueFormat, EffectWorkingPrecision,
        };

        let product = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
        let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TRANSFORM_BINARY").unwrap());
        let inspection = crate::openfx_adapter::inspect_openfx_binary(&product, &binary).unwrap();
        let identifier = "net.sf.openfx.TransformPlugin";
        let plugin = inspection.unique_plugin(identifier).unwrap();
        assert_eq!((plugin.version_major, plugin.version_minor), (1, 0));

        let (width, height) = (1920u32, 1080u32);
        let extent = EffectFrameExtent::new(width, height);
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightFloat,
        );
        let sampling = ImageSampling::UNIT_SQUARE;
        let input = EffectFloatFrame::from_pixels(
            extent,
            format,
            sampling,
            (0..height)
                .flat_map(|y| {
                    (0..width).map(move |x| {
                        [x as f32 / width as f32, y as f32 / height as f32, 0.25, 1.0]
                    })
                })
                .collect(),
        )
        .unwrap();
        let domain_limit = std::mem::size_of_val(input.pixels()) * 2;
        let project = EffectProjectGeometry::new(width, height, SampleAspectRatio::SQUARE).unwrap();
        let mut session = OpenFxFilterSession::prepare(
            &product,
            &inspection,
            identifier,
            width,
            height,
            format,
            project,
            &mut || Ok(()),
        )
        .unwrap();
        let timing = OpenFxRenderTiming {
            frame: 4.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 24.0,
        };
        let gui = mondrian_effects::EffectProcessorGuiAdmission::CLOSED;
        let mut parameters = BTreeMap::from([
            (
                "center".into(),
                OpenFxParameterBinding::constant(OpenFxParameterValue::Double2([
                    f64::from(width) / 2.0,
                    f64::from(height) / 2.0,
                ])),
            ),
            (
                "translate".into(),
                OpenFxParameterBinding::constant(OpenFxParameterValue::Double2([120., 0.])),
            ),
            (
                "scale".into(),
                OpenFxParameterBinding::constant(OpenFxParameterValue::Double2([1., 1.])),
            ),
            (
                "uniform".into(),
                OpenFxParameterBinding::constant(OpenFxParameterValue::Boolean(false)),
            ),
            (
                "filter".into(),
                OpenFxParameterBinding::constant(OpenFxParameterValue::Choice(0)),
            ),
            (
                "black_outside".into(),
                OpenFxParameterBinding::constant(OpenFxParameterValue::Boolean(true)),
            ),
        ]);
        let mut observe = |_: OpenFxRenderObservation<'_>| {
            Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
        };
        let mut observed_peak = 0;
        let first = session
            .render_observed_with_memory(
                &timing,
                &parameters,
                &input,
                None,
                gui,
                &mut |required| {
                    observed_peak = observed_peak.max(required);
                    Ok(required <= domain_limit)
                },
                &mut observe,
            )
            .unwrap();
        assert_eq!(first.extent(), extent);
        let owner = session.take_feedback().unwrap().snapshot.native_owner();
        let pid = session.worker_process_id();

        parameters.insert(
            "scale".into(),
            OpenFxParameterBinding::constant(OpenFxParameterValue::Double2([3.5, 1.0])),
        );
        let layout = session
            .query_image_layout_with_owner(
                &timing,
                &parameters,
                Some(mondrian_effects::EffectFloatImageInput::Viewport(&input)),
                sampling,
                None,
                None,
                gui,
                &mut source_input::ClosureOwner {
                    observe: &mut |_| {
                        Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
                    },
                    memory: &mut |_| Ok(true),
                },
            )
            .unwrap();
        let rod = layout.domain().pixel_region();
        assert!(rod[2] - rod[0] > 3 * width as i32);
        assert!(rod[3] - rod[1] >= height as i32);
        let mut reduced_peak = 0;
        let recovered = session
            .render_observed_with_memory(
                &timing,
                &parameters,
                &input,
                None,
                gui,
                &mut |required| {
                    reduced_peak = reduced_peak.max(required);
                    Ok(required <= domain_limit)
                },
                &mut observe,
            )
            .unwrap();
        let mut rejected_peak = 0;
        let denied = session.render_observed_with_memory(
            &timing,
            &parameters,
            &input,
            None,
            gui,
            &mut |required| {
                rejected_peak = rejected_peak.max(required);
                Ok(required < reduced_peak)
            },
            &mut observe,
        );
        let Err(OpenFxHostError::PreflightBudgetRefused { required_bytes, feedback }) = denied
        else {
            panic!("the working ledger must refuse a grant below the observed requirement");
        };
        assert_eq!(required_bytes, rejected_peak);
        assert_eq!(feedback.snapshot.native_owner(), owner);
        assert_eq!(required_bytes, reduced_peak);
        let dense_regional_bytes =
            (rod[2] - rod[0]) as usize * (rod[3] - rod[1]) as usize * size_of::<[f32; 4]>()
                + domain_limit;
        let mut deliver_region = |limit, requests: &mut Vec<usize>| {
            session.produce_image_with_owner(
                &timing,
                &parameters,
                Some(mondrian_effects::EffectFloatImageInput::Viewport(&input)),
                sampling,
                None,
                None,
                gui,
                Some([0, 0, width as i32, height as i32]),
                &mut source_input::ClosureOwner {
                    observe: &mut |_| {
                        Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
                    },
                    memory: &mut |bytes| {
                        requests.push(bytes);
                        Ok(bytes <= limit)
                    },
                },
            )
        };
        let mut regional_requests = Vec::new();
        let region = deliver_region(dense_regional_bytes - 1, &mut regional_requests).unwrap();
        let regional_peak = *regional_requests.iter().max().unwrap();
        let mut refused_regional_requests = Vec::new();
        let Err(OpenFxHostError::PreflightBudgetRefused { required_bytes, feedback }) =
            deliver_region(regional_peak - 1, &mut refused_regional_requests)
        else {
            panic!("refuse regional staging before Render");
        };
        assert_eq!(required_bytes, regional_peak);
        assert_eq!(feedback.snapshot.native_owner(), owner);
        assert_eq!(refused_regional_requests.last(), Some(&regional_peak));
        let retried_region = deliver_region(regional_peak, &mut Vec::new()).unwrap();
        assert_eq!(region.domain().pixel_region(), rod);
        let (regional, origin) = region.image().unwrap();
        assert_eq!(origin, [0, 0]);
        assert_eq!(regional.extent(), extent);
        assert_eq!(regional.pixels(), recovered.pixels());
        assert_eq!(
            retried_region.image().unwrap().0.pixels(),
            regional.pixels()
        );
        assert_ne!(first.pixels(), recovered.pixels());
        assert_eq!(
            session.take_feedback().unwrap().snapshot.native_owner(),
            owner
        );
        assert_eq!(session.worker_process_id(), pid);
        session.shutdown().unwrap();
        println!("Transform viewport baseline={observed_peak} tiled={reduced_peak} limit={domain_limit} regional={regional_peak} dense_regional={dense_regional_bytes} rod={rod:?}");
    }

    #[test]
    #[ignore = "requires current Product and GeneratorProbe image_domain mode under the native supervisor"]
    fn native_domain_allocation_is_authorized_before_dsp_and_refusal_preserves_owner() {
        assert_eq!(
            std::env::var("MONDRIAN_OPENFX_GENERATOR_MODE").unwrap(),
            "image_domain"
        );
        let product = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
        let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERATOR_BINARY").unwrap());
        let inspection = crate::openfx_adapter::inspect_openfx_binary(&product, &binary).unwrap();
        let format = mondrian_effects::EffectValueFormat::new(
            mondrian_effects::EffectWorkingPrecision::Float32,
            mondrian_effects::EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::PremultipliedFloat,
        );
        let geometry = mondrian_effects::EffectProjectGeometry::new(
            3,
            2,
            mondrian_core::SampleAspectRatio::new(2, 1).unwrap(),
        )
        .unwrap();
        let mut session = OpenFxFilterSession::prepare_generator(
            &product,
            &inspection,
            "org.mondrian.fixture.ofx-generator",
            3,
            2,
            format,
            geometry,
            &mut || Ok(()),
        )
        .unwrap();
        let timing = |frame| OpenFxRenderTiming {
            frame,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 12.0,
        };
        let sampling = mondrian_core::ImageSampling::new(
            mondrian_core::SampleAspectRatio::new(2, 1).unwrap(),
            [mondrian_core::Rational::new(1, 1); 2],
        )
        .unwrap();
        let action_path =
            PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERATOR_ACTION_LOG").unwrap());
        let renders = || {
            std::fs::read_to_string(&action_path)
                .unwrap()
                .lines()
                .filter(|line| *line == "OfxImageEffectActionRender")
                .count()
        };
        let pid = session.worker_process_id();
        let owner = session.processor_owner();
        let target = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            session
                .generate_observed_with_memory(
                    &timing(3.0),
                    sampling,
                    &BTreeMap::new(),
                    None,
                    mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                    &mut |_| panic!("full viewport needs no additional memory"),
                    &mut |_| Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable),
                )
                .unwrap();
            let initial = session.take_feedback().unwrap().snapshot;
            let before = session.viewport.as_ref().unwrap().mapping[..session.frame_bytes].to_vec();
            let before_renders = renders();
            let thread = std::thread::current().id();
            let mut requests = Vec::new();
            let denied = session.generate_observed_with_memory(
                &timing(1.0),
                sampling,
                &BTreeMap::new(),
                None,
                mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                &mut |bytes| {
                    assert_eq!(std::thread::current().id(), thread);
                    requests.push(bytes);
                    Ok(bytes <= 319)
                },
                &mut |_| Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable),
            );
            let Err(OpenFxHostError::PreflightBudgetRefused { required_bytes, feedback }) = denied
            else {
                panic!("typed preflight budget refusal required")
            };
            assert_eq!(required_bytes, 320, "complete5x4 FloatRGBA image");
            assert_eq!(feedback.snapshot.native_owner(), initial.native_owner());
            assert_eq!(feedback.snapshot.invocation(), initial.invocation() + 1);
            assert_eq!(
                &session.viewport.as_ref().unwrap().mapping[..session.frame_bytes],
                &before
            );
            assert_eq!(
                renders(),
                before_renders,
                "refused allocation cannot begin DSP"
            );
            let accepted = session
                .generate_observed_with_memory(
                    &timing(1.0),
                    sampling,
                    &BTreeMap::new(),
                    None,
                    mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                    &mut |bytes| {
                        requests.push(bytes);
                        Ok(bytes <= 320)
                    },
                    &mut |_| Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable),
                )
                .unwrap();
            assert_eq!(requests, vec![320, 320]);
            assert_eq!(
                accepted.format().alpha(),
                mondrian_core::ColorFrameAlpha::Opaque
            );
            for (index, pixel) in accepted.pixels().iter().enumerate() {
                let expected = [
                    (index % 3 + 4) as f32 / 16.0,
                    (1 - index / 3 + 3) as f32 / 8.0,
                    1.0 / 16.0,
                    1.0,
                ];
                assert_eq!(pixel.map(f32::to_bits), expected.map(f32::to_bits));
            }
            let final_feedback = session.take_feedback().unwrap().snapshot;
            assert_eq!(final_feedback.native_owner(), initial.native_owner());
            assert_eq!(final_feedback.invocation(), initial.invocation() + 2);
            assert_eq!(renders(), before_renders + 1);
            assert_eq!(session.worker_process_id(), pid);
            assert_eq!(session.processor_owner(), owner);
            let empty = session
                .generate_observed_with_memory(
                    &timing(2.0),
                    sampling,
                    &BTreeMap::new(),
                    None,
                    mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                    &mut |_| panic!("empty support needs no additional memory"),
                    &mut |_| Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable),
                )
                .unwrap();
            assert!(empty.pixels().iter().all(|pixel| *pixel == [0.0; 4]));
            assert_eq!(renders(), before_renders + 1);

            // Both times report the same 5x4 RoD. Frame 1 also asks for a wider
            // explicit view; frame 12 consumes only the 3x2 Render window.
            for (frame, pixels_cleared) in [(12.0, 3 * 2), (1.0, 5 * 4), (12.0, 3 * 2)] {
                let mut diagnostic = OpenFxRenderDiagnostic::default();
                let output = session
                    .render_owned(
                        &timing(frame),
                        &BTreeMap::new(),
                        FrameRequest::processor_image(
                            None,
                            mondrian_effects::EffectFrameExtent::new(3, 2),
                            format,
                            sampling,
                            None,
                        ),
                        None,
                        RenderObservation {
                            owner: &mut source_input::ClosureOwner {
                                observe: &mut |_| {
                                    Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
                                },
                                memory: &mut |bytes| Ok(bytes == 320),
                            },
                            gui: mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                            probe: &mut diagnostic,
                        },
                        reserve_native_output,
                    )
                    .unwrap();
                let bytes = pixels_cleared * std::mem::size_of::<[f32; 4]>() as u64;
                assert_eq!(diagnostic.child.unwrap().output_clear_bytes(), Some(bytes));
                assert!(output.pixels().iter().all(|pixel| pixel[2] == frame as f32 / 16.0));
                assert_eq!(session.processor_owner(), owner);
            }
        }));
        let shutdown = session.shutdown();
        drop(session);
        if let Err(panic) = target {
            std::panic::resume_unwind(panic);
        }
        shutdown.unwrap();
    }

    #[test]
    #[ignore = "requires current Product and GeneratorProbe untiled_image_domain mode under the native supervisor"]
    fn native_graph_budget_refusal_retains_bank_owner_and_definition() {
        use mondrian_effects::*;
        assert_eq!(
            std::env::var("MONDRIAN_OPENFX_GENERATOR_MODE").unwrap(),
            "untiled_image_domain"
        );
        let product = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
        let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERATOR_BINARY").unwrap());
        let inspection = crate::openfx_adapter::inspect_openfx_binary(&product, &binary).unwrap();
        let kind = crate::openfx_effect::register_selected_openfx_generator(
            &product,
            &inspection,
            "org.mondrian.fixture.ofx-generator",
        )
        .unwrap();
        let effect = instantiate_effect_node(kind.clone()).unwrap();
        let geometry =
            EffectProjectGeometry::new(3, 2, mondrian_core::SampleAspectRatio::new(2, 1).unwrap())
                .unwrap();
        let sampling = mondrian_core::ImageSampling::new(
            mondrian_core::SampleAspectRatio::new(2, 1).unwrap(),
            [mondrian_core::Rational::new(1, 1); 2],
        )
        .unwrap();
        let context = EffectFrameContext::new(
            mondrian_core::Rational::FPS_24,
            geometry,
            mondrian_core::TimelineTimeRange::new(
                mondrian_core::TimelineTime::ZERO,
                mondrian_core::TimelineTime::new(13, 24).unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
        let program = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
            &[effect],
            &[],
            &[],
            &[],
            mondrian_core::WorkingColorSpace::LinearRec709,
            context,
            &LutPreparationCache::uncached(),
        )
        .unwrap();
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::PremultipliedFloat,
        );
        let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
            max_processor_instances: 1,
            max_processor_bytes: 128 * 1024 * 1024,
            ..EffectExecutionSessionConfig::uncached(128 * 1024 * 1024)
        });
        let action_path =
            PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERATOR_ACTION_LOG").unwrap());
        let counts = || {
            let text = std::fs::read_to_string(&action_path).unwrap_or_default();
            [
                "OfxImageEffectActionBeginSequenceRender",
                "OfxImageEffectActionRender",
                "OfxImageEffectActionEndSequenceRender",
            ]
            .map(|name| text.lines().filter(|line| *line == name).count())
        };
        let mut owner = None;
        let mut invocation = 0;
        let target = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for frame in [3, 11, 1] {
                let graph =
                    program.evaluate(mondrian_core::TimelineTime::new(frame, 24).unwrap()).unwrap();
                let before = counts();
                let mut control = EffectProcessorControl::uncancelled();
                let result = session.generate_compiled_rgba_f32(
                    EffectFrameExtent::new(3, 2),
                    format,
                    sampling,
                    &graph,
                    -999,
                    &mut control,
                );
                if frame == 11 {
                    assert!(
                        matches!(result,Err(EffectFloatExecutionError::CustomProcessor(
                        EffectExecutionError::CustomProcessorBudgetExceeded {required_bytes,budget_bytes,..}
                    )) if required_bytes>budget_bytes && budget_bytes<=128*1024*1024)
                    );
                    assert_eq!(
                        counts(),
                        before,
                        "oversized transient demand cannot Begin/Render/End"
                    );
                    let status = effect_extension_runtime_status(&kind.key()).unwrap();
                    assert!(!status.disabled);
                    assert_eq!(status.last_error, None);
                } else {
                    let output = result.unwrap();
                    assert_eq!(
                        output.format().alpha(),
                        mondrian_core::ColorFrameAlpha::Opaque
                    );
                    for (index, pixel) in output.pixels().iter().enumerate() {
                        let expected = [
                            (index % 3 + 4) as f32 / 16.0,
                            (1 - index / 3 + 3) as f32 / 8.0,
                            frame as f32 / 16.0,
                            1.0,
                        ];
                        assert_eq!(pixel.map(f32::to_bits), expected.map(f32::to_bits));
                    }
                    assert_eq!(counts(), before.map(|count| count + 1));
                }
                let feedback =
                    control.take_feedback().expect("actual feedback survives preflight refusal");
                assert_eq!(feedback.len(), 1);
                let receipt = feedback.iter().next().unwrap();
                assert_eq!(receipt.retention, EffectProcessorRetention::Retained);
                let actual = (
                    receipt.feedback.owner,
                    receipt.feedback.origin,
                    receipt.feedback.snapshot.native_owner(),
                );
                if let Some(expected) = owner {
                    assert_eq!(actual, expected);
                } else {
                    owner = Some(actual);
                }
                assert!(receipt.feedback.snapshot.invocation() > invocation);
                invocation = receipt.feedback.snapshot.invocation();
                assert_eq!(session.diagnostics().processor_instances, 1);
            }
        }));
        session.retire_processor_resources();
        assert_eq!(session.diagnostics().processor_instances, 0);
        if let Err(panic) = target {
            std::panic::resume_unwind(panic);
        }
    }
}
