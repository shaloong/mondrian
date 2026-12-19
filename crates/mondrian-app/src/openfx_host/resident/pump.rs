//! The sole TCP reader/writer for one supervised native worker.
//!
//! Native actions stay on the dispatch thread. This owner keeps one request,
//! one completion, one coalesced POD progress value and two packet cursors.
use super::*;
use mio::{net::TcpStream as PollingStream, Events, Interest, Poll, Token, Waker};
use std::net::Shutdown;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

#[cfg(target_os = "linux")]
use super::binary_revision::linux::{LeaseEvents, WorkerSelection};
#[cfg(windows)]
mod windows_read_wait;

pub(super) const PUMP_STACK_BYTES: usize = 8 * 1024 * 1024;
const PUMP_GUARD_BYTES: usize = 64 * 1024;
const IO_QUANTUM_BYTES: usize = 64 * 1024;
const PARENT_WRITE_RETRY: Duration = Duration::from_millis(1);
const CONTROL_SOCKET: Token = Token(0);
const LOCAL_WORK: Token = Token(1);
#[cfg(target_os = "linux")]
const BINARY_LEASE: Token = Token(2);

/// Wait for the next byte, or wake for the existing owner checkpoint interval.
/// Readiness is only a hint; the original reader still consumes EOF and errors.
pub(super) fn wait_readable(stream: &TcpStream, budget: Duration) -> io::Result<()> {
    #[cfg(windows)]
    if !budget.is_zero()
        && let Some(result) = windows_read_wait::wait(stream, budget)
    {
        return result;
    }
    let millis = budget.as_millis().min(i32::MAX as u128) as i32;
    // Both APIs take whole milliseconds. Keep the last partial millisecond
    // within the owner deadline and retain the original cancellation cadence.
    if millis == 0 {
        thread::sleep(budget);
        return Ok(());
    }

    wait_socket_readable(stream, millis)
}

#[cfg(windows)]
fn wait_socket_readable(stream: &TcpStream, millis: i32) -> io::Result<()> {
    use std::os::windows::io::{AsRawSocket, AsSocket};
    use windows_sys::Win32::Networking::WinSock::{
        WSAGetLastError, WSAPoll, POLLRDNORM, SOCKET_ERROR, WSAEINTR, WSAPOLLFD,
    };
    let socket = stream.as_socket();
    let mut descriptor = WSAPOLLFD {
        fd: socket.as_raw_socket() as _,
        events: POLLRDNORM,
        revents: 0,
    };
    // SAFETY: the socket is borrowed and `descriptor` provides one
    // initialized, writable element for this synchronous call.
    if unsafe { WSAPoll(&mut descriptor, 1, millis) } == SOCKET_ERROR {
        // SAFETY: query the immediately preceding Winsock error on this thread.
        let error = unsafe { WSAGetLastError() };
        if error != WSAEINTR {
            return Err(io::Error::from_raw_os_error(error));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn wait_socket_readable(stream: &TcpStream, millis: i32) -> io::Result<()> {
    use std::os::fd::{AsFd, AsRawFd};
    let socket = stream.as_fd();
    let mut descriptor = libc::pollfd {
        fd: socket.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: the descriptor stays live for the synchronous one-element wait.
    if unsafe { libc::poll(&mut descriptor, 1, millis) } < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
    Ok(())
}

#[cfg(not(any(windows, unix)))]
fn wait_socket_readable(_stream: &TcpStream, millis: i32) -> io::Result<()> {
    thread::sleep(Duration::from_millis(millis as u64));
    Ok(())
}

/// Additional known logical storage, not a claim about OS/CRT or physical RSS.
pub(crate) fn storage_bytes() -> Option<usize> {
    PUMP_STACK_BYTES
        .checked_add(PUMP_GUARD_BYTES)?
        .checked_add(std::mem::size_of::<Shared>())?
        .checked_add(std::mem::size_of::<WorkerPump>())?
        .checked_add(std::mem::size_of::<PacketReader>().checked_mul(2)?)?
        .checked_add(std::mem::size_of::<PacketWriter>())?
        .checked_add(std::mem::size_of::<PendingWrite>())?
        // Declared logical capacities: one reader and writer in each process.
        // Existing bounded terminal/request metadata policy remains separate.
        .checked_add(MAX_WORKER_REQUEST_BYTES.checked_mul(4)?.checked_add(8)?)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Queued,
    Executing,
    Completed,
}

struct Slot {
    phase: Phase,
    serial: u64,
    last_serial: u64,
    render_invocation: u64,
    last_render_invocation: u64,
    request: Option<Request>,
    response: Option<Response>,
    progress: Option<NativeLiveProgress>,
    progress_revision: u64,
    sent_revision: u64,
    fault: Option<String>,
    completion_generation: u64,
    acknowledged_generation: u64,

    questions: question::QuestionSlot,
    instance: Option<InstanceRequest>,
    render_access: Option<RenderAccessRequest>,
    render_access_ordinal: u64,
    render_returned: Option<u64>,
    memory: Option<MemoryRequest>,
    memory_requested: bool,
    staging_memory_bytes: usize,
    staging_memory_refused: Option<usize>,
    regional_cpu_staging: bool,
    meter_suite_memory: Option<bool>,
    suite_memory_ordinal: u64,
    device_backing_release: Option<usize>,
    image_coverage: Option<ImageCoverage>,
    output: Option<OutputPending>,
    output_requested: bool,
    input: Option<InputPending>,
    input_service: u64,
    input_limit: u64,
}

struct InputPending {
    identity: source_input::InputIdentity,
    sent: bool,
    reply: Option<source_input::InputValue>,
}
struct OutputPending {
    spec: output_image::ImageSpec,
    reusable_device_bytes: usize,
    sent: bool,
    reply: Option<(output_image::TargetReply, bool)>,
}

#[derive(Clone, Copy)]
struct MemoryRequest {
    service: MemoryService,
    bytes: usize,
    sent: bool,
    reply: Option<bool>,
}

struct InstanceRequest {
    policy: InstancePolicy,
    sent: bool,
    reply: Option<InstanceDecision>,
}

struct RenderAccessRequest {
    ordinal: u64,
    sent: bool,
    granted: bool,
}

struct ControlWake {
    waker: Waker,
    pending: AtomicBool,
    // A shutdown capability only. The pump owns all reads and writes.
    shutdown: TcpStream,
}

pub(super) struct Shared {
    owner: mondrian_core::EffectProcessorOwnerId,
    gate: Mutex<Slot>,
    ready: Condvar,
    control_wake: Option<ControlWake>,
    #[cfg(target_os = "macos")]
    pub(super) source_transfer: Option<source_transfer::Receiver>,
    #[cfg(target_os = "linux")]
    descriptors: Option<descriptor_channel::Receiver>,
    canceled: AtomicBool,
    stopping: AtomicBool,
    gui_open: AtomicBool,
    interactive_render: AtomicBool,
    question_work: AtomicBool,
    #[cfg(test)]
    outbound_blocked: AtomicBool,
    #[cfg(test)]
    idle_writable_wakes: std::sync::atomic::AtomicUsize,
}

impl Shared {
    fn new(owner: mondrian_core::EffectProcessorOwnerId) -> Self {
        Self {
            owner,
            gate: Mutex::new(Slot {
                phase: Phase::Idle,
                serial: 0,
                last_serial: 0,
                render_invocation: 0,
                last_render_invocation: 0,
                request: None,
                response: None,
                progress: None,
                progress_revision: 0,
                sent_revision: 0,
                fault: None,
                completion_generation: 0,
                acknowledged_generation: 0,

                questions: question::QuestionSlot::default(),
                memory: None,
                memory_requested: false,
                staging_memory_bytes: 0,
                staging_memory_refused: None,
                regional_cpu_staging: false,
                meter_suite_memory: None,
                suite_memory_ordinal: 0,
                device_backing_release: None,
                instance: None,
                render_access: None,
                render_access_ordinal: 0,
                render_returned: None,
                image_coverage: None,
                output: None,
                output_requested: false,
                input: None,
                input_service: 0,
                input_limit: source_input::MAX_INPUT_SERVICES,
            }),
            ready: Condvar::new(),
            control_wake: None,
            #[cfg(target_os = "macos")]
            source_transfer: None,
            #[cfg(target_os = "linux")]
            descriptors: None,
            canceled: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            gui_open: AtomicBool::new(false),
            interactive_render: AtomicBool::new(false),
            question_work: AtomicBool::new(false),
            #[cfg(test)]
            outbound_blocked: AtomicBool::new(false),
            #[cfg(test)]
            idle_writable_wakes: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Wake the sole packet owner after publishing outbound work.
    fn wake_outbound(&self) {
        if let Some(control) = &self.control_wake
            // One notification covers all local work published until Poll consumes it.
            && !control.pending.swap(true, Ordering::AcqRel)
            && let Err(error) = control.waker.wake()
        {
            tracing::error!(%error, "OpenFX control wake failed");
            self.stop();
        }
    }

    fn stop(&self) {
        self.stopping.store(true, Ordering::Release);
        self.canceled.store(true, Ordering::Release);
        if let Some(control) = &self.control_wake {
            let _ = control.shutdown.shutdown(Shutdown::Both);
        }
        self.ready.notify_all();
    }

    /// No native pointers, rasters or borrowed parent closures cross this seam.
    pub(super) fn native_control(&self) -> NativeInvocationControl {
        NativeInvocationControl {
            context: std::ptr::from_ref(self).cast(),
            abort: Some(native_abort),
            progress: Some(native_progress),
            gui_open: c_int::from(self.gui_open.load(Ordering::Acquire)),
            interactive_render: c_int::from(self.interactive_render.load(Ordering::Acquire)),
            question_work: c_int::from(self.question_work.load(Ordering::Acquire)),
            question: Some(native_question),
            acquire_memory: Some(native_acquire_memory),
            device_backing_released: Some(native_device_backing_released),
            acquire_suite_memory: self.meters_suite_memory().then_some(native_acquire_suite_memory),
            admit_instance: Some(native_admit_instance),
            render_access: Some(native_render_access),
        }
    }

    pub(super) fn meters_suite_memory(&self) -> bool {
        self.gate
            .lock()
            .is_ok_and(|slot| slot.render_invocation != 0 && slot.meter_suite_memory == Some(true))
    }

    pub(super) fn refused_staging_bytes(&self) -> Option<usize> {
        self.gate.lock().ok()?.staging_memory_refused
    }

    fn admit(&self, mut request: Request) -> Result<(), OpenFxHostError> {
        let mut slot = self.gate.lock().map_err(|_| unavailable("native pump gate poisoned"))?;
        if let Request::Cancel { owner, sequence } = request {
            if owner != self.owner
                || sequence == 0
                || sequence != slot.serial
                || slot.render_invocation == 0
            {
                return Err(invalid("cancel does not identify the current native work"));
            }
            // The parent can send Cancel before it observes a terminal packet
            // whose bytes have already committed here. That render has ended.
            if slot.phase == Phase::Idle {
                return Ok(());
            }
            self.canceled.store(true, Ordering::Release);
            self.ready.notify_all();
            return Ok(());
        }
        if let Request::QuestionReply { owner, sequence, identity, reply } = request {
            if owner != self.owner
                || sequence == 0
                || sequence != slot.serial
                || slot.phase != Phase::Executing
                || identity.invocation != slot.render_invocation
                || !slot.questions.answer(identity, reply)
            {
                return Err(invalid("Question reply lost its published current service"));
            }
            self.ready.notify_all();
            return Ok(());
        }
        if let Request::InputReply { owner, sequence, identity, source } = request {
            if owner != self.owner
                || sequence == 0
                || sequence != slot.serial
                || slot.phase != Phase::Executing
                || slot.input.as_ref().is_none_or(|input| {
                    !input.sent || input.identity != identity || input.reply.is_some()
                })
                || source.purpose() != identity.purpose
            {
                return Err(invalid("input reply lost its exact outstanding request"));
            }
            #[cfg(any(target_os = "windows", target_os = "linux"))]
            let source = {
                let mut source = source;
                match &mut source {
                    source_input::InputValue::Pixels(manifest)
                    | source_input::InputValue::Region { source: manifest, .. } => {
                        // SAFETY: this is the first reply from the original
                        // parent for the checked owner, sequence and service.
                        #[cfg(target_os = "windows")]
                        unsafe { manifest.admit_read_handle() }?;
                        #[cfg(target_os = "linux")]
                        manifest.admit_callback_fd(
                            self.descriptors.as_ref(),
                            descriptor_channel::InputReply { sequence, service: identity.service },
                        )?;
                    }
                    _ => {}
                }
                source
            };
            slot.input.as_mut().expect("checked input request").reply = Some(source);
            self.ready.notify_all();
            return Ok(());
        }
        if let Request::InstanceReply { owner, sequence, policy, decision } = request {
            if owner != self.owner
                || sequence != slot.serial
                || slot.phase != Phase::Executing
                || slot.instance.as_ref().is_none_or(|pending| {
                    !pending.sent || pending.policy != policy || pending.reply.is_some()
                })
            {
                return Err(invalid("instance reply lost its current creation request"));
            }
            slot.instance.as_mut().expect("checked creation request").reply = Some(decision);
            self.ready.notify_all();
            return Ok(());
        }
        if let Request::RenderGrant { owner, sequence, ordinal } = request {
            if owner != self.owner
                || sequence != slot.serial
                || slot.phase != Phase::Executing
                || slot.render_access.as_ref().is_none_or(|request| {
                    !request.sent || request.ordinal != ordinal || request.granted
                })
            {
                return Err(invalid("render grant lost its current native action"));
            }
            slot.render_access.as_mut().expect("checked render request").granted = true;
            self.ready.notify_all();
            return Ok(());
        }
        if let Request::MemoryReply { owner, sequence, service, required_bytes, granted } = request
        {
            if owner != self.owner
                || sequence == 0
                || sequence != slot.serial
                || slot.phase != Phase::Executing
                || slot.memory.is_none_or(|value| {
                    !value.sent
                        || value.service != service
                        || value.bytes != required_bytes
                        || value.reply.is_some()
                })
            {
                return Err(invalid("memory reply lost its current allocation request"));
            }
            slot.memory.as_mut().expect("checked memory request").reply = Some(granted);
            self.ready.notify_all();
            return Ok(());
        }
        if let Request::OutputReply { owner, sequence, spec, target, retain_device } = request {
            if owner != self.owner
                || sequence == 0
                || sequence != slot.serial
                || slot.phase != Phase::Executing
                || slot.image_coverage.is_none()
                || (retain_device
                    && (spec.backend_bytes() == 0
                        || matches!(target, output_image::TargetReply::Refused)))
                || slot
                    .output
                    .as_ref()
                    .is_none_or(|v| !v.sent || v.spec != spec || v.reply.is_some())
            {
                return Err(invalid("output reply lost its current target request"));
            }
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            let target = {
                let mut target = target;
                #[cfg(target_os = "linux")]
                target.admit_opencl(spec, retain_device, sequence, self.descriptors.as_ref())?;
                // SAFETY: this is the first exact OutputReply from the original
                // parent for the checked owner, sequence and output specification.
                #[cfg(target_os = "windows")]
                unsafe { target.admit_opencl(spec, retain_device) }?;
                target
            };
            slot.output.as_mut().expect("checked output target").reply =
                Some((target, retain_device));
            self.ready.notify_all();
            return Ok(());
        }
        if slot.phase != Phase::Idle {
            return Err(invalid("native work already owns the slot"));
        }
        if slot.completion_generation == u64::MAX {
            return Err(unavailable(
                "native completion generation exhausted before work admission",
            ));
        }
        if let Request::Render {
            purpose,
            owner,
            sequence,
            gui_open,
            interactive_render,
            question_work,
            named_inputs,
            meter_suite_memory,
            ..
        } = &mut request
        {
            if *owner != self.owner
                || slot.last_serial.checked_add(1) != Some(*sequence)
                || ((*question_work || *interactive_render) && !*gui_open)
                || slot.meter_suite_memory.is_some_and(|mode| mode != *meter_suite_memory)
            {
                return Err(invalid("native request owner or sequence does not match"));
            }
            #[cfg(target_os = "windows")]
            if let Some(inputs) = named_inputs.as_deref_mut() {
                // SAFETY: the authenticated parent sent a fresh read-only
                // handle per image for this owner's next Render serial.
                unsafe { named_inputs::admit_read_handles(inputs) }?;
            }
            // TCP action serial and native Render invocation are distinct.
            // Idle GUI actions advance only the former. This sole accepted
            // Render binds both coordinates before any native callback runs.
            let invocation = slot.last_render_invocation.checked_add(1).ok_or_else(|| {
                unavailable("native Render invocation exhausted before admission")
            })?;
            slot.render_invocation = invocation;
            slot.image_coverage = purpose.image_coverage();
            slot.last_render_invocation = invocation;
            slot.meter_suite_memory = Some(*meter_suite_memory);
            slot.input_limit = source_input::MAX_INPUT_SERVICES
                * named_inputs.as_ref().map_or(1, |inputs| inputs.len() as u64);
            slot.serial = *sequence;
            slot.last_serial = *sequence;
            self.gui_open.store(*gui_open, Ordering::Release);
            self.interactive_render.store(*interactive_render, Ordering::Release);
            self.question_work.store(*question_work, Ordering::Release);
        }
        if let Request::CloseGui { owner, sequence, .. }
        | Request::ReleaseIdleDeviceBacking { owner, sequence }
        | Request::Overlay { owner, sequence, .. }
        | Request::ParametricBackground { owner, sequence, .. }
        | Request::CapturePrivateState { owner, sequence, .. } = &request
        {
            if *owner != self.owner || slot.last_serial.checked_add(1) != Some(*sequence) {
                return Err(invalid(
                    "idle action does not identify the current owner/serial",
                ));
            }
            slot.serial = *sequence;
            slot.last_serial = *sequence;
            self.gui_open.store(false, Ordering::Release);
            self.interactive_render.store(false, Ordering::Release);
            self.question_work.store(false, Ordering::Release);
        }
        if !matches!(request, Request::Render { .. }) {
            slot.render_invocation = 0;
            slot.image_coverage = None;
        }
        self.canceled.store(false, Ordering::Release);
        slot.memory = None;
        slot.instance = None;
        slot.render_access = None;
        slot.render_access_ordinal = 0;
        slot.render_returned = None;
        slot.memory_requested = false;
        slot.staging_memory_bytes = 0;
        slot.staging_memory_refused = None;
        slot.regional_cpu_staging = false;
        slot.suite_memory_ordinal = 0;
        slot.device_backing_release = None;
        slot.output = None;
        slot.output_requested = false;
        slot.input = None;
        slot.input_service = 0;
        slot.progress = None;
        slot.sent_revision = slot.progress_revision;
        slot.phase = Phase::Queued;
        slot.request = Some(request);
        self.ready.notify_all();
        Ok(())
    }

    pub(super) fn take_request(&self) -> Result<Request, OpenFxHostError> {
        let mut slot = self.gate.lock().map_err(|_| unavailable("native pump gate poisoned"))?;
        loop {
            if let Some(fault) = &slot.fault {
                return Err(unavailable(fault.clone()));
            }
            if self.stopping.load(Ordering::Acquire) {
                return Err(unavailable("native pump stopped"));
            }
            if slot.phase == Phase::Queued {
                // Activation never resets a cancel already accepted while queued.
                slot.phase = Phase::Executing;
                return slot
                    .request
                    .take()
                    .ok_or_else(|| unavailable("queued native request absent"));
            }
            slot = self.ready.wait(slot).map_err(|_| unavailable("native pump wait poisoned"))?;
        }
    }

    pub(super) fn is_canceled(&self) -> bool {
        self.canceled.load(Ordering::Acquire)
    }

    pub(super) fn request_output(
        &self,
        spec: output_image::ImageSpec,
        reusable_device_bytes: usize,
    ) -> Result<(output_image::TargetReply, bool), OpenFxHostError> {
        spec.validate()?;
        if reusable_device_bytes != 0 && reusable_device_bytes != spec.backend_bytes() {
            return Err(invalid(
                "reusable device capacity disagrees with the output request",
            ));
        }
        let mut slot = self.gate.lock().map_err(|_| unavailable("native output gate poisoned"))?;
        if slot.phase != Phase::Executing
            || slot.image_coverage.is_none()
            || slot.render_invocation == 0
            || slot.output_requested
            || slot.memory_requested
            || slot.input.is_some()
            || slot.questions.is_active()
        {
            return Err(invalid(
                "output target lost its single executing invocation",
            ));
        }
        slot.image_coverage.expect("image target guard").validate_spec(spec)?;
        slot.output_requested = true;
        slot.output = Some(OutputPending {
            spec,
            reusable_device_bytes,
            sent: false,
            reply: None,
        });
        self.wake_outbound();
        loop {
            if self.is_canceled()
                || self.stopping.load(Ordering::Acquire)
                || slot.fault.is_some()
                || slot.phase != Phase::Executing
            {
                slot.output = None;
                return Err(OpenFxHostError::Canceled);
            }
            if let Some(reply) = slot.output.as_mut().and_then(|v| v.reply.take()) {
                slot.regional_cpu_staging = spec.needs_cpu_staging()
                    && !matches!(reply.0, output_image::TargetReply::Refused);
                slot.output = None;
                return Ok(reply);
            }
            slot = self.ready.wait(slot).map_err(|_| unavailable("native output wait poisoned"))?;
        }
    }

    pub(super) fn request_input(
        &self,
        clip: source_input::InputClip,
        time: f64,
        purpose: source_input::InputPurpose,
        layout: Option<source_frames::SourceLayout>,
    ) -> Result<source_input::InputValue, OpenFxHostError> {
        let mut slot = self.gate.lock().map_err(|_| unavailable("native input gate poisoned"))?;
        // A compulsory Output decision must settle before Source can start
        // another allocation, so a failed render keeps its original refusal.
        while slot
            .memory
            .is_some_and(|pending| matches!(pending.service, MemoryService::OutputStaging { .. }))
        {
            if self.is_canceled() || self.stopping.load(Ordering::Acquire) {
                return Err(OpenFxHostError::Canceled);
            }
            slot = self.ready.wait(slot).map_err(|_| unavailable("native input wait poisoned"))?;
        }
        if slot.staging_memory_refused.is_some() {
            return Err(unavailable(
                "upstream request followed a refused Output allocation",
            ));
        }
        if !time.is_finite()
            || matches!(purpose, source_input::InputPurpose::Region { bounds } if !bounds.valid() || bounds.is_empty())
            || slot.phase != Phase::Executing
            || slot.input.is_some()
            || slot.input_service >= slot.input_limit
        {
            return Err(invalid("source callback lost its bounded executing owner"));
        }
        slot.input_service += 1;
        let identity = source_input::InputIdentity {
            clip,
            service: slot.input_service,
            time,
            purpose,
            layout,
        };
        slot.input = Some(InputPending { identity, sent: false, reply: None });
        self.wake_outbound();
        loop {
            if self.is_canceled()
                || self.stopping.load(Ordering::Acquire)
                || slot.fault.is_some()
                || slot.phase != Phase::Executing
            {
                slot.input = None;
                self.ready.notify_all();
                return Err(unavailable("upstream image wait was interrupted"));
            }
            if let Some(reply) = slot.input.as_mut().and_then(|input| input.reply.take()) {
                slot.input = None;
                self.ready.notify_all();
                return Ok(reply);
            }
            slot = self.ready.wait(slot).map_err(|_| unavailable("native input wait poisoned"))?;
        }
    }

    pub(super) fn complete(&self, response: Response) -> Result<u64, OpenFxHostError> {
        let mut slot = self.gate.lock().map_err(|_| unavailable("native pump gate poisoned"))?;
        if slot.phase != Phase::Executing
            || slot.response.is_some()
            || slot.questions.is_active()
            || slot.memory.is_some()
            || slot.instance.is_some()
            || slot.output.is_some()
            || slot.input.is_some()
        {
            return Err(unavailable("native completion lost its executing owner"));
        }
        let response = if self.is_canceled() && !matches!(response, Response::ActionsClosed {}) {
            let actions_closed = matches!(response, Response::Canceled {
                owner, sequence, actions_closed: true,
            } if owner == self.owner && sequence == slot.serial);
            Response::Canceled {
                owner: self.owner,
                sequence: slot.serial,
                actions_closed,
            }
        } else {
            response
        };
        let generation = slot
            .completion_generation
            .checked_add(1)
            .ok_or_else(|| unavailable("native completion generation exhausted"))?;
        slot.completion_generation = generation;
        slot.phase = Phase::Completed;
        slot.response = Some(response);
        self.wake_outbound();
        Ok(generation)
    }

    /// Result ownership persists until all bytes of its original response commit.
    fn acknowledged(&self) -> Result<(), OpenFxHostError> {
        let mut slot = self.gate.lock().map_err(|_| unavailable("native pump gate poisoned"))?;
        if slot.phase != Phase::Completed {
            return Err(unavailable("native acknowledgment lost its slot"));
        }
        slot.acknowledged_generation = slot.completion_generation;
        slot.phase = Phase::Idle;
        self.gui_open.store(false, Ordering::Release);
        self.interactive_render.store(false, Ordering::Release);
        self.question_work.store(false, Ordering::Release);
        slot.progress = None;
        self.ready.notify_all();
        Ok(())
    }

    pub(super) fn wait_acknowledged(&self, generation: u64) -> Result<(), OpenFxHostError> {
        let mut slot = self.gate.lock().map_err(|_| unavailable("native pump gate poisoned"))?;
        if generation == 0 || generation > slot.completion_generation {
            return Err(invalid("native acknowledgement token was never completed"));
        }
        loop {
            if let Some(fault) = &slot.fault {
                return Err(unavailable(fault.clone()));
            }
            // A later queued request cannot erase this original completion.
            // The token is only a local response acknowledgement, not another
            // native work/owner authority or a permit to execute another frame.
            if generation != 0 && slot.acknowledged_generation >= generation {
                return Ok(());
            }
            if self.stopping.load(Ordering::Acquire) {
                return Err(unavailable("native pump stopped before acknowledgment"));
            }
            slot = self.ready.wait(slot).map_err(|_| unavailable("native pump wait poisoned"))?;
        }
    }

    pub(super) fn fail(&self, error: &OpenFxHostError) {
        self.canceled.store(true, Ordering::Release);
        self.stopping.store(true, Ordering::Release);
        if let Ok(mut slot) = self.gate.lock() {
            // Fault descriptions are host-authored, not arbitrary plugin strings.
            slot.fault = Some(error.to_string());
        }
        self.ready.notify_all();
    }
}

unsafe extern "C" fn native_abort(context: *const c_void) -> c_int {
    if context.is_null() {
        return 0;
    }
    // SAFETY: NativeSession::render_controlled borrows Shared for the entire
    // invocation. The native RAII guard clears this pointer before return;
    // legal spawned callbacks complete before the action returns.
    let shared = unsafe { &*context.cast::<Shared>() };
    c_int::from(shared.is_canceled() || shared.stopping.load(Ordering::Acquire))
}

unsafe extern "C" fn native_device_backing_released(context: *const c_void, bytes: usize) -> c_int {
    if context.is_null() || !valid_transient_raster_bytes(bytes) {
        return -1;
    }
    // SAFETY: same action-scoped Shared borrow as native_abort. Native code
    // calls this only after releasing idle backing and before further allocation.
    let shared = unsafe { &*context.cast::<Shared>() };
    let Ok(mut slot) = shared.gate.lock() else {
        return -1;
    };
    if slot.phase != Phase::Executing
        || slot.render_invocation == 0
        || slot.device_backing_release.is_some()
    {
        return -1;
    }
    slot.device_backing_release = Some(bytes);
    shared.wake_outbound();
    1
}

unsafe extern "C" fn native_admit_instance(
    context: *const c_void,
    single: c_int,
    exclusive_render: c_int,
) -> c_int {
    if context.is_null() {
        return -1;
    }
    let Some(policy) = InstancePolicy::from_native(single, exclusive_render) else {
        return -1;
    };
    // SAFETY: NativeInvocationControl borrows this Shared through the native
    // creation call, including any teardown on refusal.
    let shared = unsafe { &*context.cast::<Shared>() };
    let Ok(mut slot) = shared.gate.lock() else {
        return -1;
    };
    if slot.phase != Phase::Executing || slot.render_invocation == 0 || slot.instance.is_some() {
        return -1;
    }
    slot.instance = Some(InstanceRequest { policy, sent: false, reply: None });
    shared.wake_outbound();
    loop {
        if shared.is_canceled()
            || shared.stopping.load(Ordering::Acquire)
            || slot.fault.is_some()
            || slot.phase != Phase::Executing
        {
            slot.instance = None;
            return -1;
        }
        if let Some(decision) = slot.instance.as_ref().and_then(|pending| pending.reply) {
            slot.instance = None;
            return match decision {
                InstanceDecision::Granted => 1,
                InstanceDecision::SingleInstanceBusy => 0,
                InstanceDecision::InconsistentRenderSafety => 2,
            };
        }
        slot = match shared.ready.wait(slot) {
            Ok(slot) => slot,
            Err(poison) => {
                poison.into_inner().instance = None;
                return -1;
            }
        };
    }
}

unsafe extern "C" fn native_render_access(context: *const c_void, enter: c_int) -> c_int {
    if context.is_null() {
        return -1;
    }
    // SAFETY: The C++ action borrows this same Shared through the native call
    // and drops its RenderAccess guard before handing back the invocation.
    let shared = unsafe { &*context.cast::<Shared>() };
    let Ok(mut slot) = shared.gate.lock() else {
        return -1;
    };
    if slot.phase != Phase::Executing || slot.render_invocation == 0 {
        return -1;
    }
    if enter == 0 {
        if slot.render_returned.is_some()
            || slot.render_access.as_ref().is_none_or(|request| !request.granted)
        {
            return -1;
        }
        slot.render_returned = slot.render_access.take().map(|request| request.ordinal);
        shared.wake_outbound();
        return 1;
    }
    if enter != 1 || slot.render_access.is_some() || shared.is_canceled() {
        return -1;
    }
    let Some(ordinal) = slot.render_access_ordinal.checked_add(1) else {
        return -1;
    };
    slot.render_access_ordinal = ordinal;
    slot.render_access = Some(RenderAccessRequest { ordinal, sent: false, granted: false });
    shared.wake_outbound();
    loop {
        if shared.is_canceled()
            || shared.stopping.load(Ordering::Acquire)
            || slot.fault.is_some()
            || slot.phase != Phase::Executing
        {
            // Retain a late grant's identity until terminal completion.
            return -1;
        }
        if slot.render_access.as_ref().is_some_and(|request| request.granted) {
            return 1;
        }
        slot = match shared.ready.wait(slot) {
            Ok(slot) => slot,
            Err(_) => return -1,
        };
    }
}

unsafe extern "C" fn native_acquire_memory(
    context: *const c_void,
    previous_bytes: usize,
    bytes: usize,
) -> c_int {
    if context.is_null() || bytes <= previous_bytes || !valid_transient_raster_bytes(bytes) {
        return -1;
    }
    // SAFETY: The action owns Shared through Render and joins the native
    // callbacks before returning. Growth may come from a plugin worker thread.
    let shared = unsafe { &*context.cast::<Shared>() };
    let Some(mut slot) = wait_for_memory_slot(shared, true) else {
        return -1;
    };
    if slot.staging_memory_bytes != previous_bytes
        || (previous_bytes == 0 && slot.memory_requested)
        || (slot.image_coverage.is_some() && !slot.regional_cpu_staging)
        || slot.staging_memory_refused.is_some()
    {
        return -1;
    }
    slot.memory_requested = true;
    wait_for_memory(
        shared,
        slot,
        MemoryService::OutputStaging { previous_bytes },
        bytes,
    )
}

unsafe extern "C" fn native_acquire_suite_memory(context: *const c_void, bytes: usize) -> bool {
    if context.is_null() || bytes == 0 {
        return false;
    }
    // SAFETY: this uses the same child-pump borrow as native_abort. The native
    // scope discards the pointer before it publishes its settled capacity.
    let shared = unsafe { &*context.cast::<Shared>() };
    let Some(mut slot) = wait_for_memory_slot(shared, false) else {
        return false;
    };
    if slot.meter_suite_memory != Some(true) || slot.staging_memory_refused.is_some() {
        return false;
    }
    let Some(ordinal) = slot.suite_memory_ordinal.checked_add(1) else {
        return false;
    };
    slot.suite_memory_ordinal = ordinal;
    wait_for_memory(shared, slot, MemoryService::PluginSuite { ordinal }, bytes) == 1
}

fn wait_for_memory_slot(
    shared: &Shared,
    viewport: bool,
) -> Option<std::sync::MutexGuard<'_, Slot>> {
    let mut slot = shared.gate.lock().ok()?;
    loop {
        if shared.is_canceled()
            || shared.stopping.load(Ordering::Acquire)
            || slot.fault.is_some()
            || slot.phase != Phase::Executing
            || slot.render_invocation == 0
        {
            return None;
        }
        if slot.memory.is_none() && (!viewport || slot.input.is_none()) {
            return Some(slot);
        }
        slot = shared.ready.wait(slot).ok()?;
    }
}

fn wait_for_memory(
    shared: &Shared,
    mut slot: std::sync::MutexGuard<'_, Slot>,
    service: MemoryService,
    bytes: usize,
) -> c_int {
    slot.memory = Some(MemoryRequest { service, bytes, sent: false, reply: None });
    shared.wake_outbound();
    loop {
        if shared.is_canceled()
            || shared.stopping.load(Ordering::Acquire)
            || slot.fault.is_some()
            || slot.phase != Phase::Executing
        {
            slot.memory = None;
            shared.ready.notify_all();
            return -1;
        }
        if let Some(granted) = slot.memory.and_then(|value| value.reply) {
            if matches!(service, MemoryService::OutputStaging { .. }) {
                if granted {
                    slot.staging_memory_bytes = bytes;
                } else {
                    slot.staging_memory_refused = Some(bytes);
                }
            }
            slot.memory = None;
            shared.ready.notify_all();
            return c_int::from(granted);
        }
        slot = match shared.ready.wait(slot) {
            Ok(slot) => slot,
            Err(poison) => {
                poison.into_inner().memory = None;
                shared.ready.notify_all();
                return -1;
            }
        };
    }
}

unsafe extern "C" fn native_progress(
    context: *const c_void,
    value: *const NativeLiveProgress,
) -> c_int {
    if context.is_null() || value.is_null() {
        return 2;
    }
    // SAFETY: same invocation borrow as native_abort; C++ lends a complete POD
    // only during this callback. Copy it before returning, never retain it.
    let (shared, value) = unsafe { (&*context.cast::<Shared>(), *value) };
    if value.owner == 0
        || value.generation == 0
        || !matches!(value.active, 0 | 1)
        || !value.fraction.is_finite()
        || !(0.0..=1.0).contains(&value.fraction)
        || value.label.kind != 1
        || value.label.text_length > NATIVE_NOTICE_TEXT_BYTES
        || value.label.id_length > NATIVE_NOTICE_ID_BYTES
    {
        return 6;
    }
    let Ok(mut slot) = shared.gate.lock() else {
        return 6;
    };
    if slot.phase != Phase::Executing || value.invocation != slot.render_invocation {
        return 2;
    }
    let Some(revision) = slot.progress_revision.checked_add(1) else {
        return 6;
    };
    // One fixed POD assignment; no callback-side heap/string/frame allocation.
    slot.progress = Some(value);
    slot.progress_revision = revision;
    shared.wake_outbound();
    0
}

unsafe extern "C" fn native_question(
    context: *const c_void,
    value: *const NativeLiveQuestion,
) -> c_int {
    if context.is_null() || value.is_null() {
        return 1;
    }
    // SAFETY: Aux owns one in-flight Question barrier. ControlBorrow cannot
    // return/drop this context until this callback finishes, including a legal
    // foreign-thread Question. The caller lends this complete immutable POD.
    let (shared, value) = unsafe { (&*context.cast::<Shared>(), *value) };
    let Ok(mut slot) = shared.gate.lock() else {
        return 1;
    };
    if !shared.gui_open.load(Ordering::Acquire)
        || !shared.question_work.load(Ordering::Acquire)
        || slot.phase != Phase::Executing
        || value.invocation != slot.render_invocation
        || shared.is_canceled()
        || shared.stopping.load(Ordering::Acquire)
    {
        return 1;
    }
    let Some(identity) = slot.questions.reserve(value) else {
        return 1;
    };
    shared.wake_outbound();
    loop {
        if shared.is_canceled()
            || shared.stopping.load(Ordering::Acquire)
            || slot.phase != Phase::Executing
            || slot.render_invocation != identity.invocation
        {
            slot.questions.abandon(identity);
            return 1;
        }
        if let Some(reply) = slot.questions.take_answer(identity) {
            return reply.native_status();
        }
        if !slot.questions.contains(identity) {
            return 1;
        }
        slot = match shared.ready.wait(slot) {
            Ok(slot) => slot,
            Err(poison) => {
                // Return no answer; the sole pump reports its poisoned owner.
                // Do not leave a callback reservation after returning the borrow.
                poison.into_inner().questions.abandon(identity);
                return 1;
            }
        };
    }
}

/// Preserves partial header/body cursors across poll, progress and cancellation.
#[derive(Debug)]
pub(super) struct PacketReader {
    header: [u8; 4],
    header_count: usize,
    body: Vec<u8>,
    body_count: usize,
    expected: usize,
    started: Option<Instant>,
    did_io: bool,
}
impl PacketReader {
    pub(super) fn acquire() -> Result<Self, OpenFxHostError> {
        let body = packet_owner(MAX_WORKER_REQUEST_BYTES)?;
        Ok(Self {
            header: [0; 4],
            header_count: 0,
            body,
            body_count: 0,
            expected: 0,
            started: None,
            did_io: false,
        })
    }
    pub(super) const fn made_io_progress(&self) -> bool {
        self.did_io
    }

    /// Receive one parent-side response on the existing nonblocking socket.
    /// The caller checks its deadline and lifecycle between bounded reads.
    pub(super) fn receive_parent(
        &mut self,
        stream: &mut TcpStream,
        deadline: Instant,
        checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<Response, OpenFxHostError> {
        loop {
            checkpoint()?;
            if let Some(response) = self.step(stream)? {
                return Ok(response);
            }
            if !self.made_io_progress() {
                let wait = deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(1));
                if !wait.is_zero() {
                    wait_readable(stream, wait).map_err(control_error)?;
                }
            }
        }
    }

    fn reserve_body(&mut self, expected: usize) -> Result<(), OpenFxHostError> {
        self.body.clear();
        if self.body.capacity() < expected {
            return Err(unavailable("native packet lost its pre-admitted owner"));
        }
        if self.body.capacity() > MAX_WORKER_REQUEST_BYTES {
            return Err(unavailable("native packet capacity exceeds admission"));
        }
        self.body.resize(expected, 0);
        self.expected = expected;
        Ok(())
    }
    pub(super) fn step<T: DeserializeOwned>(
        &mut self,
        stream: &mut impl Read,
    ) -> Result<Option<T>, OpenFxHostError> {
        self.did_io = false;
        if self.started.is_some_and(|started| started.elapsed() >= DEADLINE) {
            return Err(OpenFxHostError::DeadlineExceeded);
        }
        let target = if self.header_count < 4 {
            &mut self.header[self.header_count..]
        } else {
            let end = self.body_count.saturating_add(IO_QUANTUM_BYTES).min(self.expected);
            &mut self.body[self.body_count..end]
        };
        let count = loop {
            match stream.read(target) {
                Ok(0) => return Err(unavailable("native control closed during work")),
                Ok(count) => break count,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    if self.started.is_some_and(|started| started.elapsed() >= DEADLINE) {
                        return Err(OpenFxHostError::DeadlineExceeded);
                    }
                }
                Err(error) => return Err(control_error(error)),
            }
        };
        self.did_io = true;
        self.started.get_or_insert_with(Instant::now);
        if self.header_count < 4 {
            self.header_count += count;
            if self.header_count == 4 {
                let expected = u32::from_be_bytes(self.header) as usize;
                if expected == 0 || expected > MAX_WORKER_REQUEST_BYTES {
                    return Err(unavailable("native packet exceeds admission"));
                }
                self.reserve_body(expected)?;
            }
            return Ok(None);
        }
        self.body_count += count;
        if self.body_count != self.expected {
            return Ok(None);
        }
        let value = serde_json::from_slice(&self.body)
            .map_err(|error| unavailable(format!("native packet malformed: {error}")))?;
        self.header_count = 0;
        self.body_count = 0;
        self.expected = 0;
        self.started = None;
        self.body.clear();
        Ok(Some(value))
    }
}

fn packet_owner(bytes: usize) -> Result<Vec<u8>, OpenFxHostError> {
    let mut owner = Vec::new();
    owner
        .try_reserve_exact(bytes)
        .map_err(|_| unavailable("native packet reservation refused before processing"))?;
    if owner.capacity() > bytes {
        return Err(unavailable("native packet capacity exceeds admission"));
    }
    Ok(owner)
}
struct BoundedEncoder<'a> {
    bytes: &'a mut Vec<u8>,
    limit: usize,
}
impl Write for BoundedEncoder<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "native packet exceeds admission",
            ));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct PendingWrite {
    bytes: Vec<u8>,
    offset: usize,
    completion: bool,
    deadline: Instant,

    question: Option<question::QuestionIdentity>,
    #[cfg(test)]
    blocked: bool,
}
fn encode_packet<T: Serialize>(bytes: &mut Vec<u8>, value: &T) -> Result<(), OpenFxHostError> {
    bytes.clear();
    if bytes.capacity() != MAX_WORKER_REQUEST_BYTES + 4 {
        return Err(unavailable(
            "native outbound packet lost its admitted capacity",
        ));
    }
    bytes.extend_from_slice(&[0; 4]);
    serde_json::to_writer(
        BoundedEncoder {
            bytes: &mut *bytes,
            limit: MAX_WORKER_REQUEST_BYTES + 4,
        },
        value,
    )
    .map_err(|error| unavailable(error.to_string()))?;
    let length = bytes.len() - 4;
    if length == 0 || length > MAX_WORKER_REQUEST_BYTES {
        return Err(unavailable("native outbound packet exceeds admission"));
    }
    bytes[..4].copy_from_slice(&(length as u32).to_be_bytes());
    Ok(())
}

/// Parent dispatch reuses its pre-admitted owner for Render, Cancel and Shutdown.
#[derive(Debug)]
pub(super) struct PacketWriter {
    bytes: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PacketWriteProgress {
    Unstarted,
    Partial,
    Complete,
}

impl PacketWriter {
    pub(super) fn acquire() -> Result<Self, OpenFxHostError> {
        Ok(Self { bytes: packet_owner(MAX_WORKER_REQUEST_BYTES + 4)? })
    }

    pub(super) fn encode<T: Serialize>(&mut self, value: &T) -> Result<(), OpenFxHostError> {
        encode_packet(&mut self.bytes, value)
    }

    pub(super) fn write<T: Serialize>(
        &mut self,
        stream: &mut TcpStream,
        value: &T,
        deadline: Instant,
        checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
        progress: &mut PacketWriteProgress,
    ) -> Result<(), OpenFxHostError> {
        *progress = PacketWriteProgress::Unstarted;
        check_owner(checkpoint, deadline)?;
        self.encode(value)?;
        stream.set_nonblocking(true).map_err(control_error)?;
        let mut offset = 0;
        let result = self.send_from(stream, &mut offset, deadline, checkpoint);
        *progress = if offset == self.bytes.len() {
            PacketWriteProgress::Complete
        } else if offset != 0 {
            PacketWriteProgress::Partial
        } else {
            PacketWriteProgress::Unstarted
        };
        result
    }

    /// Continue the already encoded packet on the same nonblocking stream.
    /// The caller owns its offset and must retain both on a resumable stop.
    pub(super) fn send_from(
        &self,
        stream: &mut TcpStream,
        offset: &mut usize,
        deadline: Instant,
        checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<(), OpenFxHostError> {
        while *offset < self.bytes.len() {
            check_owner(checkpoint, deadline)?;
            let end = offset.saturating_add(IO_QUANTUM_BYTES).min(self.bytes.len());
            match stream.write(&self.bytes[*offset..end]) {
                Ok(0) => return Err(unavailable("native control closed mid-packet")),
                Ok(count) => *offset += count,
                Err(error) if retry(&error) => {
                    check_owner(checkpoint, deadline)?;
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if !remaining.is_zero() {
                        thread::sleep(remaining.min(PARENT_WRITE_RETRY));
                    }
                }
                Err(error) => return Err(control_error(error)),
            }
        }
        check_owner(checkpoint, deadline)
    }
}

impl PendingWrite {
    fn new(
        response: &Response,
        completion: bool,
        mut bytes: Vec<u8>,
    ) -> Result<Self, OpenFxHostError> {
        encode_packet(&mut bytes, response)?;

        let question = match response {
            Response::Question { identity, .. } => Some(*identity),
            _ => None,
        };
        Ok(Self {
            bytes,
            offset: 0,
            completion,
            question,
            deadline: Instant::now() + DEADLINE,
            #[cfg(test)]
            blocked: false,
        })
    }
    fn step(&mut self, stream: &mut impl Write) -> Result<bool, OpenFxHostError> {
        let end = self.offset.saturating_add(IO_QUANTUM_BYTES).min(self.bytes.len());
        loop {
            if Instant::now() >= self.deadline {
                return Err(OpenFxHostError::DeadlineExceeded);
            }
            match stream.write(&self.bytes[self.offset..end]) {
                Ok(0) => return Err(unavailable("native control closed mid-response")),
                Ok(count) => {
                    self.offset += count;
                    return Ok(self.offset == self.bytes.len());
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    #[cfg(test)]
                    {
                        self.blocked = true;
                    }
                    return Ok(false);
                }
                Err(error) => return Err(control_error(error)),
            }
        }
    }
}

pub(super) struct WorkerPump {
    pub(super) shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
    #[cfg(target_os = "linux")]
    verified_binary: Option<ResidentBinary>,
    #[cfg(target_os = "linux")]
    stopped: std::sync::mpsc::SyncSender<()>,
}
impl WorkerPump {
    #[cfg(test)]
    pub(super) fn start(
        stream: TcpStream,
        owner: mondrian_core::EffectProcessorOwnerId,
        ready: Response,
    ) -> Result<Self, OpenFxHostError> {
        Self::start_observed(
            stream,
            owner,
            ready,
            close_observation::Trace::default(),
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            None,
            #[cfg(target_os = "linux")]
            None,
        )
    }
    pub(super) fn start_observed(
        stream: TcpStream,
        owner: mondrian_core::EffectProcessorOwnerId,
        ready: Response,
        close_trace: close_observation::Trace,
        #[cfg(target_os = "macos")] source_transfer: Option<source_transfer::Receiver>,
        #[cfg(target_os = "linux")] descriptors: Option<descriptor_channel::Receiver>,
        #[cfg(target_os = "linux")] binary: Option<WorkerSelection>,
    ) -> Result<Self, OpenFxHostError> {
        stream.set_nonblocking(true).map_err(control_error)?;
        let shutdown = stream.try_clone().map_err(control_error)?;
        let mut poll = Poll::new().map_err(control_error)?;
        let mut stream = PollingStream::from_std(stream);
        poll.registry()
            .register(&mut stream, CONTROL_SOCKET, Interest::READABLE)
            .map_err(control_error)?;
        let waker = Waker::new(poll.registry(), LOCAL_WORK).map_err(control_error)?;
        // Acquire both controlled packet owners before the thread/native
        // instance exists. Response encoding reuses this owner after every ack.
        let reader = PacketReader::acquire()?;
        let writer = packet_owner(MAX_WORKER_REQUEST_BYTES + 4)?;
        let mut shared = Shared::new(owner);
        #[cfg(target_os = "macos")]
        {
            shared.source_transfer = source_transfer;
        }
        #[cfg(target_os = "linux")]
        {
            shared.descriptors = descriptors;
        }
        shared.control_wake =
            Some(ControlWake { waker, pending: AtomicBool::new(false), shutdown });
        let shared = Arc::new(shared);
        // Ready is encoded and committed only by the successfully started sole
        // pump after all declared packet owners and the thread are acquired.
        shared
            .gate
            .lock()
            .map_err(|_| unavailable("native startup gate poisoned"))?
            .phase = Phase::Executing;
        #[cfg(not(target_os = "linux"))]
        shared.complete(ready)?;
        #[cfg(target_os = "linux")]
        let (verified, verification) = std::sync::mpsc::sync_channel(1);
        #[cfg(target_os = "linux")]
        let (stopped, retirement) = std::sync::mpsc::sync_channel(1);
        let state = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("mondrian-ofx-control".to_owned())
            .stack_size(PUMP_STACK_BYTES)
            .spawn(move || {
                #[cfg(target_os = "linux")]
                let lease = {
                    let result = binary
                        .map(|binary| binary.verify(poll.registry(), BINARY_LEASE))
                        .transpose()
                        .and_then(|selection| {
                            state.complete(ready)?;
                            Ok(selection
                                .map_or((None, None), |(proof, lease)| (Some(proof), lease)))
                        });
                    match result {
                        Ok((proof, lease)) => {
                            if verified.send(Ok(proof)).is_err() {
                                return;
                            }
                            lease
                        }
                        Err(error) => {
                            let _ = verified.send(Err(error));
                            return;
                        }
                    }
                };
                if let Err(error) = pump_loop(
                    &mut poll,
                    &mut stream,
                    &state,
                    reader,
                    writer,
                    &close_trace,
                    #[cfg(target_os = "linux")]
                    lease.as_ref().map(|lease| (lease, &retirement)),
                ) {
                    state.fail(&error);
                }
            })
            .map_err(control_error)?;
        let pump = Self {
            shared,
            worker: Some(worker),
            #[cfg(target_os = "linux")]
            verified_binary: None,
            #[cfg(target_os = "linux")]
            stopped,
        };
        #[cfg(target_os = "linux")]
        let pump = {
            let mut pump = pump;
            pump.verified_binary = verification
                .recv()
                .map_err(|_| unavailable("native control exited before binary verification"))??;
            pump
        };
        Ok(pump)
    }
    #[cfg(target_os = "linux")]
    pub(super) fn take_verified_binary(&mut self) -> Result<ResidentBinary, OpenFxHostError> {
        self.verified_binary
            .take()
            .ok_or_else(|| unavailable("native control returned no binary proof"))
    }

    pub(super) fn stop_and_join(&mut self) {
        if let Some(worker) = self.worker.take() {
            self.shared.stop();
            self.shared.wake_outbound();
            #[cfg(target_os = "linux")]
            let _ = self.stopped.try_send(());
            // Unwinding with an active invocation/borrow is forbidden. A pump
            // panic retires this supervised process rather than detach a reader.
            if worker.join().is_err() {
                std::process::abort();
            }
        }
    }
}
impl Drop for WorkerPump {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

fn pump_loop(
    poll: &mut Poll,
    stream: &mut PollingStream,
    shared: &Shared,
    mut reader: PacketReader,
    writer: Vec<u8>,
    close_trace: &close_observation::Trace,
    #[cfg(target_os = "linux")] lease: Option<(&LeaseEvents, &std::sync::mpsc::Receiver<()>)>,
) -> Result<(), OpenFxHostError> {
    let mut events = Events::with_capacity(3);
    let mut available_writer = Some(writer);
    let mut pending: Option<PendingWrite> = None;
    let mut pending_is_closed = false;
    let mut waiting_for_write = false;
    while !shared.stopping.load(Ordering::Acquire) {
        // Reading is always attempted before any blocked progress write. Each
        // direction has a bounded quantum; a full socket never masks Cancel.
        if let Some(request) = reader.step::<Request>(stream)? {
            shared.admit(request)?;
        }
        let mut did_io = reader.did_io;
        if pending.is_none() {
            let (response, completion) = {
                let mut slot =
                    shared.gate.lock().map_err(|_| unavailable("native pump gate poisoned"))?;
                if let Some(ordinal) = slot.render_returned.take() {
                    (
                        Some(Response::RenderReturned {
                            owner: shared.owner,
                            sequence: slot.serial,
                            ordinal,
                        }),
                        false,
                    )
                } else if let Some(bytes) = slot.device_backing_release.take() {
                    (
                        Some(Response::DeviceBackingReleased {
                            owner: shared.owner,
                            sequence: slot.serial,
                            bytes,
                        }),
                        false,
                    )
                } else if let Some(response) = slot.response.take() {
                    (Some(response), true)
                } else if slot.phase == Phase::Executing
                    && slot.output.as_ref().is_some_and(|v| !v.sent)
                {
                    let sequence = slot.serial;
                    let output = slot.output.as_mut().expect("pending output request");
                    output.sent = true;
                    (
                        Some(Response::OutputNeeded {
                            owner: shared.owner,
                            sequence,
                            spec: output.spec,
                            reusable_device_bytes: output.reusable_device_bytes,
                        }),
                        false,
                    )
                } else if slot.phase == Phase::Executing
                    && slot.render_access.as_ref().is_some_and(|request| !request.sent)
                {
                    let sequence = slot.serial;
                    let request = slot.render_access.as_mut().expect("pending render request");
                    request.sent = true;
                    (
                        Some(Response::RenderNeeded {
                            owner: shared.owner,
                            sequence,
                            ordinal: request.ordinal,
                        }),
                        false,
                    )
                } else if slot.phase == Phase::Executing
                    && slot.instance.as_ref().is_some_and(|pending| !pending.sent)
                {
                    let sequence = slot.serial;
                    let pending = slot.instance.as_mut().expect("pending creation request");
                    pending.sent = true;
                    (
                        Some(Response::InstanceNeeded {
                            owner: shared.owner,
                            sequence,
                            policy: pending.policy,
                        }),
                        false,
                    )
                } else if slot.phase == Phase::Executing
                    && slot.memory.is_some_and(|value| !value.sent)
                {
                    let sequence = slot.serial;
                    let memory = slot.memory.as_mut().expect("pending memory request");
                    memory.sent = true;
                    (
                        Some(Response::MemoryNeeded {
                            owner: shared.owner,
                            sequence,
                            service: memory.service,
                            required_bytes: memory.bytes,
                        }),
                        false,
                    )
                } else if slot.phase == Phase::Executing
                    && slot.input.as_ref().is_some_and(|input| !input.sent)
                {
                    let sequence = slot.serial;
                    let input = slot.input.as_mut().expect("pending input request");
                    input.sent = true;
                    (
                        Some(Response::InputNeeded {
                            owner: shared.owner,
                            sequence,
                            identity: input.identity,
                        }),
                        false,
                    )
                } else if slot.phase == Phase::Executing && slot.questions.unpublished().is_some() {
                    let pending = slot
                        .questions
                        .unpublished()
                        .ok_or_else(|| unavailable("Question lost its fixed owner"))?;
                    let text = pending
                        .value
                        .text
                        .decode()
                        .map_err(|_| unavailable("Question text malformed"))?
                        .ok_or_else(|| unavailable("Question text absent"))?;
                    (
                        Some(Response::Question {
                            owner: shared.owner,
                            sequence: slot.serial,
                            identity: pending.identity,
                            text,
                        }),
                        false,
                    )
                } else if slot.phase == Phase::Executing
                    && slot.sent_revision < slot.progress_revision
                {
                    let progress =
                        slot.progress.ok_or_else(|| unavailable("native progress lost its POD"))?;
                    slot.sent_revision = slot.progress_revision;
                    let progress_value = progress
                        .decode()
                        .map_err(|_| unavailable("native progress metadata malformed"))?;
                    (
                        Some(Response::Progress {
                            owner: shared.owner,
                            sequence: slot.serial,
                            revision: slot.sent_revision,
                            native_owner: progress.owner,
                            progress: progress_value,
                        }),
                        false,
                    )
                } else {
                    (None, false)
                }
            };
            if let Some(response) = response {
                pending_is_closed = matches!(response, Response::ActionsClosed {});
                pending = Some(PendingWrite::new(
                    &response,
                    completion,
                    available_writer
                        .take()
                        .ok_or_else(|| unavailable("native writer lost its packet owner"))?,
                )?);
            }
        }
        if let Some(packet) = &mut pending {
            let before = packet.offset;
            let complete = packet.step(stream)?;
            #[cfg(test)]
            if packet.blocked {
                shared.outbound_blocked.store(true, Ordering::Release);
            }
            did_io |= before != packet.offset;
            let completion = packet.completion;
            if complete {
                let packet =
                    pending.take().ok_or_else(|| unavailable("committed native packet absent"))?;
                if let Some(identity) = packet.question {
                    let mut slot = shared
                        .gate
                        .lock()
                        .map_err(|_| unavailable("Question commit gate poisoned"))?;
                    if !slot.questions.mark_published(identity)
                        && !shared.is_canceled()
                        && !shared.stopping.load(Ordering::Acquire)
                    {
                        return Err(unavailable(
                            "Question publication lost its original service",
                        ));
                    }
                    shared.ready.notify_all();
                }
                available_writer = Some(packet.bytes);
                if pending_is_closed {
                    // Actual full packet bytes committed; the original local
                    // acknowledgement flag is still unpublished at this point.
                    close_trace.record(close_observation::Stage::ClosedCommitted, 0);
                }
                pending_is_closed = false;
                if completion {
                    shared.acknowledged()?;
                }
            }
        }
        // Every productive turn retries both directions. Only wait after both
        // have drained to WouldBlock (or have no work), so edge-triggered
        // readiness cannot strand a partially consumed packet.
        if !did_io {
            // A WouldBlock read on Windows rearms all registered interests.
            // A normally writable socket would wake the idle pump on every
            // read. Local work already wakes us, so only a blocked packet
            // needs write readiness. Keep reading Cancel in either state.
            if waiting_for_write != pending.is_some() {
                let mut interest = Interest::READABLE;
                if pending.is_some() {
                    interest |= Interest::WRITABLE;
                }
                poll.registry()
                    .reregister(stream, CONTROL_SOCKET, interest)
                    .map_err(control_error)?;
                waiting_for_write = pending.is_some();
            }
            let read_deadline = reader.started.map(|started| started + DEADLINE);
            let write_deadline = pending.as_ref().map(|packet| packet.deadline);
            let wait = read_deadline
                .into_iter()
                .chain(write_deadline)
                .min()
                .map(|deadline| deadline.saturating_duration_since(Instant::now()));
            match poll.poll(&mut events, wait) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(control_error(error)),
            }
            #[cfg(target_os = "linux")]
            if let Some((lease, retirement)) = lease
                && events.iter().any(|event| event.token() == BINARY_LEASE)
                && lease.break_pending().map_err(control_error)?
            {
                shared.fail(&invalid("selected OpenFX binary lease was broken"));
                shared.stop();
                // Native dispatch owns destruction and the held file. If a
                // foreign callback stalls, bound the writer's wait by exiting
                // this isolated worker. The original parent still reaps it.
                if retirement.recv_timeout(CHILD_EXIT_WAIT_BUDGET).is_err() {
                    // SAFETY: only the isolated worker reaches this watchdog.
                    // Its native teardown timed out. Exit without running
                    // finalizers or starting a blocking core dump.
                    unsafe { libc::_exit(libc::EXIT_FAILURE) }
                }
                return Ok(());
            }
            #[cfg(test)]
            if pending.is_none()
                && events
                    .iter()
                    .any(|event| event.token() == CONTROL_SOCKET && event.is_writable())
            {
                shared.idle_writable_wakes.fetch_add(1, Ordering::Relaxed);
            }
            if events.iter().any(|event| event.token() == LOCAL_WORK)
                && let Some(control) = &shared.control_wake
            {
                // The next iteration inspects the local slot after clearing this
                // marker, so work coalesced with the consumed wake is visible.
                control.pending.store(false, Ordering::Release);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parent_receive_preserves_partial_terminal_packet_across_expiry() {
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut worker = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut parent, _) = listener.accept().unwrap();
        let timeout = Duration::from_secs(1);
        parent.set_read_timeout(Some(timeout)).unwrap();
        let packet = serde_json::to_vec(&Response::ActionsClosed {}).unwrap();
        let header = u32::try_from(packet.len()).unwrap().to_be_bytes();
        worker.write_all(&header[..2]).unwrap();

        let mut reader = PacketReader::acquire().unwrap();
        assert!(reader.step::<Response>(&mut parent).unwrap().is_none());
        assert!((1..=2).contains(&reader.header_count));
        let header_count = reader.header_count;
        parent.set_nonblocking(true).unwrap();
        let result = reader.receive_parent(&mut parent, Instant::now() + timeout, &mut || {
            Err(OpenFxHostError::DeadlineExceeded)
        });
        assert!(matches!(result, Err(OpenFxHostError::DeadlineExceeded)));
        assert_eq!(reader.header_count, header_count);

        let worker = thread::spawn(move || {
            worker.write_all(&header[2..]).unwrap();
            worker.write_all(&packet).unwrap();
        });
        assert!(matches!(
            reader.receive_parent(&mut parent, Instant::now() + timeout, &mut || Ok(())),
            Ok(Response::ActionsClosed {})
        ));
        worker.join().unwrap();
    }

    fn input_manifest() -> source_input::InputValue {
        source_input::InputValue::Pixels(
            serde_json::from_value(serde_json::json!({"backing":{"kind":"file","path":"not-opened"}, "bytes":16,
            "layout":{"components":"rgba","depth":"float"},
            "frames":[{"time":-1.5,"x":0,"y":0,"width":1,"height":1,"offset":0,"bytes":16,"rod":{"x1":0,"y1":0,"x2":1,"y2":1},"canonical_rod":[0.,0.,1.,1.]}]}))
            .unwrap(),
        )
    }

    #[test]
    fn regional_reply_requires_exact_bounds_on_both_request_identity_and_payload() {
        use source_input::{InputBounds, InputPurpose, InputValue};
        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let shared = Arc::new(Shared::new(owner));
        shared.admit(render(owner, 1)).unwrap();
        shared.take_request().unwrap();
        let a = InputBounds { x1: 0, y1: 0, x2: 1, y2: 1 };
        let b = InputBounds { x2: 2, ..a };
        let foreign = Arc::clone(&shared);
        let callback = thread::spawn(move || {
            foreign.request_input(
                source_input::InputClip::Source,
                -1.5,
                InputPurpose::Region { bounds: a },
                Some(source_frames::SourceLayout::RGBA_FLOAT),
            )
        });
        let deadline = Instant::now() + Duration::from_secs(1);
        let identity = loop {
            if let Some(input) = shared.gate.lock().unwrap().input.as_mut() {
                input.sent = true;
                break input.identity;
            }
            if Instant::now() >= deadline {
                shared.admit(Request::Cancel { owner, sequence: 1 }).unwrap();
                let _ = callback.join();
                panic!("regional input did not reach its slot");
            }
            thread::yield_now();
        };
        let manifest = || match input_manifest() {
            InputValue::Pixels(value) => value,
            _ => unreachable!(),
        };
        for wrong_identity in [
            identity,
            source_input::InputIdentity {
                layout: Some(source_frames::SourceLayout {
                    components: OpenFxClipComponent::Alpha,
                    ..source_frames::SourceLayout::RGBA_FLOAT
                }),
                ..identity
            },
            source_input::InputIdentity {
                purpose: InputPurpose::Region { bounds: b },
                ..identity
            },
        ] {
            assert!(shared
                .admit(Request::InputReply {
                    owner,
                    sequence: 1,
                    identity: wrong_identity,
                    source: InputValue::Region { bounds: b, source: manifest() }
                })
                .is_err());
        }
        shared
            .admit(Request::InputReply {
                owner,
                sequence: 1,
                identity,
                source: InputValue::Region { bounds: a, source: manifest() },
            })
            .unwrap();
        assert!(
            matches!(callback.join().unwrap().unwrap(),InputValue::Region{bounds,..} if bounds==a)
        );
        assert!(shared.gate.lock().unwrap().input.is_none());
    }

    #[test]
    fn upstream_reply_binds_exact_owner_serial_time_and_service_then_cannot_repeat() {
        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let shared = Arc::new(Shared::new(owner));
        shared.admit(render(owner, 1)).unwrap();
        shared.take_request().unwrap();
        let foreign = Arc::clone(&shared);
        let callback = thread::spawn(move || {
            foreign.request_input(
                source_input::InputClip::Source,
                -1.5,
                source_input::InputPurpose::Pixels,
                Some(source_frames::SourceLayout::RGBA_FLOAT),
            )
        });
        let deadline = Instant::now() + Duration::from_secs(1);
        let identity = loop {
            if let Some(input) = shared.gate.lock().unwrap().input.as_mut() {
                input.sent = true;
                break input.identity;
            }
            if Instant::now() >= deadline {
                shared.admit(Request::Cancel { owner, sequence: 1 }).unwrap();
                let _ = callback.join();
                panic!("source callback did not reach its fixed slot");
            }
            thread::yield_now();
        };
        assert!(shared
            .admit(Request::InputReply {
                owner,
                sequence: 1,
                identity,
                source: source_input::InputValue::Geometry(source_input::InputGeometry {
                    time: identity.time,
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 1,
                    pixel_aspect_ratio: 1.0,
                    canonical_rod: [0., 0., 1., 1.],
                }),
            })
            .is_err());
        for (owner, sequence, identity) in [
            (mondrian_core::EffectProcessorOwnerId::new(), 1, identity),
            (owner, 2, identity),
            (
                owner,
                1,
                source_input::InputIdentity { time: 2.25, ..identity },
            ),
            (
                owner,
                1,
                source_input::InputIdentity { service: 2, ..identity },
            ),
            (
                owner,
                1,
                source_input::InputIdentity {
                    clip: source_input::InputClip::Named { slot: 0 },
                    ..identity
                },
            ),
            (
                owner,
                1,
                source_input::InputIdentity {
                    purpose: source_input::InputPurpose::Geometry,
                    ..identity
                },
            ),
            (
                owner,
                1,
                source_input::InputIdentity {
                    layout: Some(source_frames::SourceLayout {
                        depth: NativePixelDepth::Short,
                        ..source_frames::SourceLayout::RGBA_FLOAT
                    }),
                    ..identity
                },
            ),
        ] {
            assert!(shared
                .admit(Request::InputReply {
                    owner,
                    sequence,
                    identity,
                    source: input_manifest()
                })
                .is_err());
        }
        shared
            .admit(Request::InputReply {
                owner,
                sequence: 1,
                identity,
                source: input_manifest(),
            })
            .unwrap();
        let source_input::InputValue::Pixels(value) = callback.join().unwrap().unwrap() else {
            panic!("pixel request received metadata");
        };
        assert_eq!(value.bytes(), 16);
        assert!(shared
            .admit(Request::InputReply {
                owner,
                sequence: 1,
                identity,
                source: input_manifest()
            })
            .is_err());
        assert!(shared.gate.lock().unwrap().input.is_none());
    }

    #[test]
    fn cancellation_wakes_upstream_wait_and_completion_cannot_publish_with_input_pending() {
        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let shared = Arc::new(Shared::new(owner));
        shared.admit(render(owner, 1)).unwrap();
        shared.take_request().unwrap();
        let foreign = Arc::clone(&shared);
        let callback = thread::spawn(move || {
            foreign.request_input(
                source_input::InputClip::Source,
                -1.5,
                source_input::InputPurpose::Pixels,
                Some(source_frames::SourceLayout::RGBA_FLOAT),
            )
        });
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut waiting = false;
        while Instant::now() < deadline {
            if shared.gate.lock().unwrap().input.is_some() {
                waiting = true;
                break;
            }
            thread::yield_now();
        }
        let rejected = shared
            .complete(Response::Canceled { owner, sequence: 1, actions_closed: true })
            .is_err();
        shared.admit(Request::Cancel { owner, sequence: 1 }).unwrap();
        assert!(callback.join().unwrap().is_err());
        assert!(waiting && rejected);
        assert!(shared.gate.lock().unwrap().input.is_none());
    }

    fn wait_memory_request(shared: &Shared) -> bool {
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline {
            if shared.gate.lock().unwrap().memory.is_some() {
                return true;
            }
            thread::yield_now();
        }
        false
    }

    #[test]
    fn native_memory_barrier_binds_one_exact_reply_and_rejects_stale_or_duplicate_grants() {
        for (required_bytes, granted) in [(320, false), (72, true), (24, true), (320, true)] {
            let owner = mondrian_core::EffectProcessorOwnerId::new();
            let shared = Arc::new(Shared::new(owner));
            shared.admit(render(owner, 1)).unwrap();
            shared.take_request().unwrap();
            let foreign = Arc::clone(&shared);
            let callback = thread::spawn(move || unsafe {
                native_acquire_memory(std::ptr::from_ref(&*foreign).cast(), 0, required_bytes)
            });
            let waiting = wait_memory_request(&shared);
            if !waiting {
                shared.admit(Request::Cancel { owner, sequence: 1 }).unwrap();
                let _ = callback.join();
                panic!("memory callback did not reach its fixed slot");
            }
            shared.gate.lock().unwrap().memory.as_mut().unwrap().sent = true;
            let service = MemoryService::OutputStaging { previous_bytes: 0 };
            let wrong = [
                Request::MemoryReply {
                    owner: mondrian_core::EffectProcessorOwnerId::new(),
                    sequence: 1,
                    service,
                    required_bytes,
                    granted,
                },
                Request::MemoryReply {
                    owner,
                    sequence: 2,
                    service,
                    required_bytes,
                    granted,
                },
                Request::MemoryReply {
                    owner,
                    sequence: 1,
                    service,
                    required_bytes: required_bytes + 4,
                    granted,
                },
            ]
            .into_iter()
            .all(|request| shared.admit(request).is_err());
            let reply = shared.admit(Request::MemoryReply {
                owner,
                sequence: 1,
                service,
                required_bytes,
                granted,
            });
            if reply.is_err() {
                shared.admit(Request::Cancel { owner, sequence: 1 }).unwrap();
            }
            let result = callback.join().unwrap();
            assert!(wrong);
            assert!(reply.is_ok());
            assert_eq!(result, c_int::from(granted));
            assert!(shared
                .admit(Request::MemoryReply {
                    owner,
                    sequence: 1,
                    service,
                    required_bytes,
                    granted
                })
                .is_err());
            assert_eq!(
                unsafe { native_acquire_memory(std::ptr::from_ref(&*shared).cast(), 0, 320) },
                -1,
                "a second initial grant cannot replace the current attempt"
            );
            assert!(shared.gate.lock().unwrap().memory.is_none());
        }
    }

    #[test]
    fn refused_viewport_growth_keeps_its_previous_grant_and_stops_new_backing_requests() {
        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let shared = Arc::new(Shared::new(owner));
        let mut request = render(owner, 1);
        let Request::Render { meter_suite_memory, .. } = &mut request else {
            unreachable!()
        };
        *meter_suite_memory = true;
        shared.admit(request).unwrap();
        shared.take_request().unwrap();
        let reply_to = |previous_bytes, required_bytes, granted| {
            let foreign = Arc::clone(&shared);
            let callback = thread::spawn(move || unsafe {
                native_acquire_memory(
                    std::ptr::from_ref(&*foreign).cast(),
                    previous_bytes,
                    required_bytes,
                )
            });
            if !wait_memory_request(&shared) {
                shared.admit(Request::Cancel { owner, sequence: 1 }).unwrap();
                let _ = callback.join();
                panic!("viewport request did not reach the pump");
            }
            shared.gate.lock().unwrap().memory.as_mut().unwrap().sent = true;
            let reply = |previous_bytes| Request::MemoryReply {
                owner,
                sequence: 1,
                service: MemoryService::OutputStaging { previous_bytes },
                required_bytes,
                granted,
            };
            let stale = shared.admit(reply(previous_bytes + 1));
            let current = shared.admit(reply(previous_bytes));
            if current.is_err() {
                shared.admit(Request::Cancel { owner, sequence: 1 }).unwrap();
            }
            assert_eq!(callback.join().unwrap(), c_int::from(granted));
            assert!(stale.is_err() && current.is_ok());
        };
        reply_to(0, 4096, true);
        reply_to(4096, 8192, false);
        assert_eq!(shared.gate.lock().unwrap().staging_memory_bytes, 4096);
        let context = std::ptr::from_ref(&*shared).cast();
        assert_eq!(unsafe { native_acquire_memory(context, 4096, 12288) }, -1);
        assert!(!unsafe { native_acquire_suite_memory(context, 64) });
        assert!(shared
            .request_input(
                source_input::InputClip::Source,
                0.0,
                source_input::InputPurpose::Geometry,
                None,
            )
            .is_err());
    }

    #[test]
    fn suite_memory_retries_validate_the_exact_current_request() {
        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let shared = Arc::new(Shared::new(owner));
        let mut request = render(owner, 1);
        let Request::Render { meter_suite_memory, .. } = &mut request else {
            unreachable!();
        };
        *meter_suite_memory = true;
        shared.admit(request).unwrap();
        shared.take_request().unwrap();
        let required_bytes = std::mem::size_of::<usize>() * 33;
        for (ordinal, granted) in [(1, false), (2, true)] {
            let foreign = Arc::clone(&shared);
            let callback = thread::spawn(move || unsafe {
                native_acquire_suite_memory(std::ptr::from_ref(&*foreign).cast(), required_bytes)
            });
            if !wait_memory_request(&shared) {
                shared.admit(Request::Cancel { owner, sequence: 1 }).unwrap();
                let _ = callback.join();
                panic!("suite memory callback did not reach its slot");
            }
            shared.gate.lock().unwrap().memory.as_mut().unwrap().sent = true;
            let reply = |service| Request::MemoryReply {
                owner,
                sequence: 1,
                service,
                required_bytes,
                granted,
            };
            let rejected =
                shared.admit(reply(MemoryService::OutputStaging { previous_bytes: 0 })).is_err()
                    && shared
                        .admit(reply(MemoryService::PluginSuite { ordinal: ordinal - 1 }))
                        .is_err();
            let current = shared.admit(reply(MemoryService::PluginSuite { ordinal }));
            if current.is_err() {
                shared.admit(Request::Cancel { owner, sequence: 1 }).unwrap();
            }
            assert_eq!(callback.join().unwrap(), granted);
            assert!(rejected);
            assert!(current.is_ok());
        }
    }

    #[test]
    fn current_cancel_releases_the_waiting_memory_barrier_without_a_grant() {
        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let shared = Arc::new(Shared::new(owner));
        shared.admit(render(owner, 1)).unwrap();
        shared.take_request().unwrap();
        let foreign = Arc::clone(&shared);
        let callback = thread::spawn(move || unsafe {
            native_acquire_memory(std::ptr::from_ref(&*foreign).cast(), 0, 16)
        });
        let waiting = wait_memory_request(&shared);
        shared.admit(Request::Cancel { owner, sequence: 1 }).unwrap();
        let result = callback.join().unwrap();
        assert!(waiting);
        assert_eq!(result, -1);
        assert!(shared.gate.lock().unwrap().memory.is_none());
        assert!(shared.is_canceled());
    }

    fn render(owner: mondrian_core::EffectProcessorOwnerId, sequence: u64) -> Request {
        Request::Render {
            purpose: FramePurpose::Pixels,
            owner,
            sequence,
            gui_open: false,
            interactive_render: false,
            question_work: false,
            callback_workers: 1,
            timing: OpenFxRenderTiming {
                frame: 0.0,
                frame_rate: 24.0,
                first_frame: 0.0,
                last_frame: 100.0,
            },
            sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
            parameters: BTreeMap::new(),
            parameter_bytes: None,
            viewer_edit_sequence: None,
            diagnostic: false,
            sources: None,
            named_inputs: None,
            resolve_input: false,
            meter_suite_memory: false,
        }
    }

    fn output_spec() -> output_image::ImageSpec {
        serde_json::from_value(serde_json::json!({
            "domain":{"canonical_rod":[-2.,-2.,10.,4.],"pixel_rod":[-2,-2,10,4],
                "alpha":"premultiplied_float","sampling":mondrian_core::ImageSampling::UNIT_SQUARE},
            "bounds":[-2,-2,10,4],"bytes":12*6*16,"row_bytes":12*16,"components":"rgba","depth":"float",
            "device_source_depth":"float","backend_bytes":2*12*6*16,"metal_device_registry_id":0
        }))
        .unwrap()
    }

    fn output_wait(shared: &Shared) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut slot = shared.gate.lock().unwrap();
        while slot.output.is_none() {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            slot = shared.ready.wait_timeout(slot, remaining).unwrap().0;
        }
        true
    }

    #[test]
    fn full_image_target_barrier_binds_exact_owner_serial_and_spec_once() {
        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let shared = Arc::new(Shared::new(owner));
        let mut request = render(owner, 1);
        if let Request::Render { purpose, .. } = &mut request {
            *purpose = FramePurpose::Image(ImageCoverage::Full);
        }
        shared.admit(request).unwrap();
        shared.take_request().unwrap();
        let spec = output_spec();
        let foreign = Arc::clone(&shared);
        let callback = thread::spawn(move || foreign.request_output(spec, 0));
        let waiting = output_wait(&shared);
        if !waiting {
            shared.admit(Request::Cancel { owner, sequence: 1 }).unwrap();
            let _ = callback.join();
            panic!("target callback never reached its slot");
        }
        // No answer is legal before its actual request has been published.
        assert!(shared
            .admit(Request::OutputReply {
                owner,
                sequence: 1,
                spec,
                target: output_image::TargetReply::Refused,
                retain_device: false,
            })
            .is_err());
        shared.gate.lock().unwrap().output.as_mut().unwrap().sent = true;
        let mut changed = serde_json::to_value(spec).unwrap();
        changed["row_bytes"] = serde_json::json!(16);
        let changed = serde_json::from_value(changed).unwrap();
        let mut cpu_only = serde_json::to_value(spec).unwrap();
        cpu_only["backend_bytes"] = serde_json::json!(0);
        cpu_only.as_object_mut().unwrap().remove("device_source_depth");
        let cpu_only = serde_json::from_value(cpu_only).unwrap();
        for (reply_owner, sequence, spec) in [
            (mondrian_core::EffectProcessorOwnerId::new(), 1, spec),
            (owner, 2, spec),
            (owner, 1, changed),
            (owner, 1, cpu_only),
        ] {
            assert!(shared
                .admit(Request::OutputReply {
                    owner: reply_owner,
                    sequence,
                    spec,
                    target: output_image::TargetReply::Refused,
                    retain_device: false,
                })
                .is_err());
        }
        shared
            .admit(Request::OutputReply {
                owner,
                sequence: 1,
                spec,
                target: output_image::TargetReply::Refused,
                retain_device: false,
            })
            .unwrap();
        assert!(matches!(
            callback.join().unwrap().unwrap(),
            (output_image::TargetReply::Refused, false)
        ));
        assert!(
            shared.request_output(spec, 0).is_err(),
            "one output target per invocation"
        );
        assert!(shared
            .admit(Request::OutputReply {
                owner,
                sequence: 1,
                spec,
                target: output_image::TargetReply::Refused,
                retain_device: false,
            })
            .is_err());
        assert!(shared.gate.lock().unwrap().output.is_none());
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[test]
    fn output_reply_admits_opencl_handles_only_for_the_published_spec() {
        use std::io::{Read, Seek, Write};

        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let shared = Shared::new(owner);
        #[cfg(target_os = "linux")]
        let (shared, sender) = {
            let (sender, receiver) = descriptor_channel::Receiver::test_channel();
            (Shared { descriptors: Some(receiver), ..shared }, sender)
        };
        let shared = Arc::new(shared);
        let mut request = render(owner, 1);
        if let Request::Render { purpose, .. } = &mut request {
            *purpose = FramePurpose::Image(ImageCoverage::Full);
        }
        shared.admit(request).unwrap();
        shared.take_request().unwrap();
        let ordinary = output_spec();
        let mut value = serde_json::to_value(ordinary).unwrap();
        let device_uuid = [1u8; 16];
        let driver_uuid = [2u8; 16];
        let import_handle = if cfg!(target_os = "linux") {
            "opaque_fd"
        } else {
            "opaque_win32"
        };
        value["opencl_buffer_interop"] = serde_json::json!({
            "device_uuid": device_uuid,
            "driver_uuid": driver_uuid,
            "import_handle": import_handle,
        });
        let spec: output_image::ImageSpec = serde_json::from_value(value).unwrap();
        let bytes = spec.raster_byte_len();
        let callback_shared = Arc::clone(&shared);
        let callback = thread::spawn(move || callback_shared.request_output(spec, 0));
        let waiting = output_wait(&shared);
        if !waiting {
            shared.admit(Request::Cancel { owner, sequence: 1 }).unwrap();
            let _ = callback.join();
            panic!("OpenCL output callback never reached its slot");
        }
        let input = [0x44, 0xA0];
        let files = input.map(|byte| {
            let mut file = tempfile::tempfile().unwrap();
            file.write_all(&[byte]).unwrap();
            file.rewind().unwrap();
            file
        });
        #[cfg(target_os = "linux")]
        let descriptors = {
            use std::os::fd::AsFd;
            files.each_ref().map(|file| file.as_fd().try_clone_to_owned().unwrap())
        };
        #[cfg(target_os = "windows")]
        let handles = {
            use std::os::windows::io::AsHandle;
            // Own the local test duplicates until issuing the exact reply.
            files.each_ref().map(|file| file.as_handle().try_clone_to_owned().unwrap())
        };
        let reply = |sequence, spec, allocation_bytes, retain_device| Request::OutputReply {
            owner,
            sequence,
            spec,
            target: output_image::TargetReply::OpenCl {
                allocation_bytes,
                dedicated: true,
                #[cfg(target_os = "windows")]
                handles: handles.each_ref().map(|handle| {
                    use std::os::windows::io::AsRawHandle;
                    handle.as_raw_handle().addr() as u64
                }),
                admitted: None,
            },
            retain_device,
        };
        assert!(shared.admit(reply(1, spec, bytes, false)).is_err());
        shared.gate.lock().unwrap().output.as_mut().unwrap().sent = true;
        assert!(shared.admit(reply(2, spec, bytes, false)).is_err());
        assert!(shared.admit(reply(1, ordinary, bytes, false)).is_err());
        assert!(shared.admit(reply(1, spec, bytes - 1, false)).is_err());
        assert!(shared.admit(reply(1, spec, bytes, true)).is_err());
        let wire = serde_json::to_vec(&reply(1, spec, bytes, false)).unwrap();
        let accepted = serde_json::from_slice(&wire).unwrap();
        #[cfg(target_os = "linux")]
        sender.send_output(1, &descriptors).unwrap();
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::io::IntoRawHandle;
            // The serialized reply owns the two receiver-local values now.
            let _ = handles.map(IntoRawHandle::into_raw_handle);
        }
        shared.admit(accepted).unwrap();
        let (
            output_image::TargetReply::OpenCl {
                admitted: Some(attachment),
                allocation_bytes,
                dedicated: true,
                ..
            },
            false,
        ) = callback.join().unwrap().unwrap()
        else {
            panic!("callback did not receive the exact loan");
        };
        assert_eq!(allocation_bytes, bytes);
        let output = attachment.raw_handles().map(|raw| {
            #[cfg(target_os = "linux")]
            use std::os::fd::BorrowedFd;
            #[cfg(target_os = "windows")]
            use std::os::windows::io::BorrowedHandle;
            // SAFETY: attachment owns these two live handles through the reads.
            #[cfg(target_os = "linux")]
            let borrowed = unsafe { BorrowedFd::borrow_raw(raw as std::ffi::c_int) };
            #[cfg(target_os = "windows")]
            let borrowed =
                unsafe { BorrowedHandle::borrow_raw(std::ptr::with_exposed_provenance_mut(raw)) };
            let mut byte = [0];
            std::fs::File::from(borrowed.try_clone_to_owned().unwrap())
                .read_exact(&mut byte)
                .unwrap();
            byte[0]
        });
        assert_eq!(output, input);
        drop(attachment);
        assert!(shared.admit(serde_json::from_slice(&wire).unwrap()).is_err());
    }

    #[test]
    fn full_image_target_cancel_releases_wait_without_grant_or_retained_slot() {
        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let shared = Arc::new(Shared::new(owner));
        let mut request = render(owner, 1);
        if let Request::Render { purpose, .. } = &mut request {
            *purpose = FramePurpose::Image(ImageCoverage::Full);
        }
        shared.admit(request).unwrap();
        shared.take_request().unwrap();
        let foreign = Arc::clone(&shared);
        let callback = thread::spawn(move || foreign.request_output(output_spec(), 0));
        let waiting = output_wait(&shared);
        shared.admit(Request::Cancel { owner, sequence: 1 }).unwrap();
        assert!(matches!(
            callback.join().unwrap(),
            Err(OpenFxHostError::Canceled)
        ));
        assert!(waiting);
        assert!(shared.gate.lock().unwrap().output.is_none());
    }

    #[test]
    fn current_gui_wire_requires_all_admission_and_terminal_fields() {
        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let canonical = serde_json::to_value(render(owner, 1)).expect("current request");
        for field in [
            "gui_open",
            "interactive_render",
            "question_work",
            "diagnostic",
            "sampling",
            "sources",
            "named_inputs",
            "resolve_input",
            "meter_suite_memory",
        ] {
            let mut missing = canonical.clone();
            missing.as_object_mut().expect("request object").remove(field);
            assert!(
                serde_json::from_value::<Request>(missing).is_err(),
                "missing {field}"
            );
        }
        let response = serde_json::json!({"kind":"gui_closed","owner":owner,"sequence":2});
        assert!(serde_json::from_value::<Response>(response.clone()).is_err());
        let mut null = response;
        null["feedback"] = serde_json::Value::Null;
        assert!(serde_json::from_value::<Response>(null.clone()).is_err());
        null["suite_memory_bytes"] = serde_json::Value::Null;
        assert!(matches!(
            serde_json::from_value::<Response>(null),
            Ok(Response::GuiClosed { feedback: None, .. })
        ));
        assert_eq!(
            serde_json::to_value(Response::GuiClosed {
                owner,
                sequence: 2,
                feedback: None,
                suite_memory_bytes: None,
            })
            .expect("complete current terminal response"),
            serde_json::json!({"kind":"gui_closed","owner":owner,"sequence":2,"feedback":null,"suite_memory_bytes":null})
        );
    }

    #[test]
    fn current_render_wire_has_one_required_checked_sampling_authority() {
        let value =
            serde_json::to_value(render(mondrian_core::EffectProcessorOwnerId::new(), 1)).unwrap();
        for sampling in [
            serde_json::Value::Null,
            serde_json::json!({"sample_aspect_ratio":{"numerator":0,"denominator":1},
                "render_scale":[{"num":1,"den":1},{"num":1,"den":1}]}),
            serde_json::json!({"sample_aspect_ratio":{"numerator":1,"denominator":1},
                "render_scale":[{"num":0,"den":1},{"num":1,"den":1}]}),
        ] {
            let mut invalid = value.clone();
            invalid["sampling"] = sampling;
            assert!(serde_json::from_value::<Request>(invalid).is_err());
        }
        let mut old_timing = value;
        old_timing["timing"]["pixel_aspect_ratio"] = serde_json::json!(2.0);
        assert!(
            serde_json::from_value::<Request>(old_timing).is_err(),
            "no second PAR authority"
        );
        let mut packet = packet_owner(MAX_WORKER_REQUEST_BYTES + 4).unwrap();
        let capacity = packet.capacity();
        encode_packet(
            &mut packet,
            &render(mondrian_core::EffectProcessorOwnerId::new(), 1),
        )
        .unwrap();
        assert_eq!(
            packet.capacity(),
            capacity,
            "required sampling fits the existing charged packet owner"
        );
    }

    #[test]
    fn render_close_render_uses_distinct_monotonic_coordinates_and_refuses_late_original_controls()
    {
        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let shared = Shared::new(owner);
        shared.admit(render(owner, 1)).expect("Render wire 1");
        shared.take_request().expect("Render invocation 1");
        assert_eq!(shared.gate.lock().expect("slot").render_invocation, 1);
        let first = shared
            .complete(Response::Rejected { sequence: 1, status: 5 })
            .expect("first completion");
        shared.gate.lock().expect("slot").response.take();
        shared.acknowledged().expect("original response committed");
        shared
            .admit(Request::CloseGui { owner, sequence: 2, suite_limit: None })
            .expect("idle action wire 2");
        shared.take_request().expect("same action owner");
        {
            let slot = shared.gate.lock().expect("slot");
            assert_eq!(slot.render_invocation, 0);
            assert_eq!(slot.last_render_invocation, 1);
        }
        shared
            .complete(Response::GuiClosed {
                owner,
                sequence: 2,
                feedback: None,
                suite_memory_bytes: None,
            })
            .expect("End completion");
        shared.gate.lock().expect("slot").response.take();
        shared.acknowledged().expect("End response committed");
        shared.admit(render(owner, 3)).expect("next Render wire 3");
        shared
            .wait_acknowledged(first)
            .expect("prior ack unaffected by next accepted work");
        shared.take_request().expect("next native Render invocation 2");
        {
            let slot = shared.gate.lock().expect("slot");
            assert_eq!(slot.serial, 3);
            assert_eq!(slot.render_invocation, 2);
        }
        assert!(shared.admit(Request::Cancel { owner, sequence: 1 }).is_err());
        assert!(shared.admit(Request::Cancel { owner, sequence: 2 }).is_err());
        assert!(!shared.is_canceled());
        let mut value: NativeLiveQuestion = unsafe { std::mem::zeroed() };
        value.owner = 17;
        value.invocation = 2;
        value.text.kind = 1;
        let identity = {
            let mut slot = shared.gate.lock().expect("slot");
            let id = slot.questions.reserve(value).expect("second Render question");
            assert!(slot.questions.mark_published(id));
            id
        };
        let old = question::QuestionIdentity {
            native_owner: 17,
            invocation: 1,
            service: identity.service,
        };
        assert!(shared
            .admit(Request::QuestionReply {
                owner,
                sequence: 3,
                identity: old,
                reply: question::QuestionReply::No
            })
            .is_err());
        assert!(shared
            .admit(Request::QuestionReply {
                owner,
                sequence: 1,
                identity,
                reply: question::QuestionReply::No
            })
            .is_err());
        shared
            .admit(Request::QuestionReply {
                owner,
                sequence: 3,
                identity,
                reply: question::QuestionReply::Yes,
            })
            .expect("only actual current action and native invocation can answer");
        assert_eq!(
            shared.gate.lock().expect("slot").questions.take_answer(identity),
            Some(question::QuestionReply::Yes)
        );
        assert!(!shared.is_canceled());
    }

    #[test]
    fn queued_cancel_remains_sticky_when_native_dispatch_activates() {
        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let shared = Shared::new(owner);
        shared.admit(render(owner, 1)).expect("owned request");
        shared.admit(Request::Cancel { owner, sequence: 1 }).expect("queued cancel");
        assert!(matches!(
            shared.take_request(),
            Ok(Request::Render { sequence: 1, .. })
        ));
        let control = shared.native_control();
        assert_eq!(unsafe { native_abort(control.context) }, 1);
        shared
            .complete(Response::Rejected { sequence: 1, status: 5 })
            .expect("canceled native result");
        let slot = shared.gate.lock().expect("slot");
        assert!(
            matches!(slot.response, Some(Response::Canceled { sequence: 1, owner: value, actions_closed: false }) if value == owner)
        );
    }

    #[test]
    fn render_source_admission_finishes_the_canceled_request() {
        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let shared = Shared::new(owner);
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
            binary_path: "must-not-load.ofx".into(),
            bundle_path: "must-not-load.ofx.bundle".into(),
            binary_content: VerifiedBinaryContent::empty_fixture(),
            plugin: OpenFxPluginDescriptor {
                identifier: "test.source-cancel".into(),
                api_version: 1,
                version_major: 1,
                version_minor: 0,
            },
            project_geometry: EffectProjectGeometry::new(
                1,
                1,
                mondrian_core::SampleAspectRatio::SQUARE,
            )
            .unwrap(),
            width: 1,
            height: 1,
            viewport: Some(ViewportStorage::File { path: "unused".into() }),
            input_alpha: mondrian_core::ColorFrameAlpha::StraightFloat,
            owner,
        };
        let mut request = render(owner, 1);
        let Request::Render { sources, .. } = &mut request else {
            unreachable!()
        };
        let source_input::InputValue::Pixels(manifest) = input_manifest() else {
            unreachable!()
        };
        *sources = Some(manifest);
        shared.admit(request).unwrap();
        let Request::Render {
            sequence,
            timing,
            sampling,
            parameters,
            sources,
            purpose,
            ..
        } = shared.take_request().unwrap()
        else {
            unreachable!()
        };
        assert!(!shared.is_canceled());
        shared.admit(Request::Cancel { owner, sequence }).unwrap();

        let binary = CString::new("must-not-load.ofx").unwrap();
        let binary_revision = super::ResidentBinary::without_held_proof(
            prepare.binary_path.clone(),
            prepare.binary_content,
        );
        let bundle = CString::new("must-not-load.ofx.bundle").unwrap();
        let identifier = CString::new("test.source-cancel").unwrap();
        let mut output = [0x5a; 16];
        let context = WorkerRenderContext {
            prepare: &prepare,
            shared: &shared,
            binary: &binary,
            binary_revision: &binary_revision,
            bundle: &bundle,
            identifier: &identifier,
            input: &[0; 16],
            output: &mut output,
            nominal_bytes: 16,
            session: &mut None,
            curves: &mut BTreeMap::new(),
            parameter_bytes: None,
            sources: sources.as_ref(),
            named_inputs: None,
            resolve_input: false,
            callback_workers: 1,
            purpose,
            confirmed_viewer_edit: None,
        };
        let result =
            render_worker_request(context, sequence, timing, sampling, parameters, &mut ())
                .expect("Source admission must finish the canceled request");
        assert!(result.stop);
        assert!(matches!(
            result.response,
            Response::Canceled { owner: actual, sequence: serial, actions_closed: true }
                if actual == owner && serial == sequence
        ));
        let completion = shared.complete(result.response).unwrap();
        assert!(matches!(
            shared.gate.lock().unwrap().response,
            Some(Response::Canceled { owner: actual, sequence: serial, actions_closed: true })
                if actual == owner && serial == sequence
        ));
        shared.acknowledged().unwrap();
        shared.wait_acknowledged(completion).unwrap();
        assert_eq!(output, [0x5a; 16]);
    }

    #[test]
    fn obsolete_future_and_foreign_cancel_never_cancel_current_work() {
        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let shared = Shared::new(owner);
        shared.admit(render(owner, 1)).expect("request");
        for request in [
            Request::Cancel { owner, sequence: 0 },
            Request::Cancel { owner, sequence: 2 },
            Request::Cancel {
                owner: mondrian_core::EffectProcessorOwnerId::new(),
                sequence: 1,
            },
        ] {
            assert!(shared.admit(request).is_err());
            assert!(!shared.is_canceled());
        }
        shared.take_request().expect("dispatch");
        assert!(
            shared.admit(render(owner, 2)).is_err(),
            "no second queued main request"
        );
        assert!(!shared.is_canceled());
    }

    #[test]
    fn original_completion_owns_slot_until_its_bytes_are_acknowledged() {
        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let shared = Shared::new(owner);
        shared.admit(render(owner, 1)).expect("request");
        shared.take_request().expect("dispatch");
        shared
            .complete(Response::Rejected { sequence: 1, status: 5 })
            .expect("completion");
        assert!(
            shared.admit(render(owner, 2)).is_err(),
            "result cannot be stolen before its ack"
        );
        let original = shared.gate.lock().expect("slot").response.take();
        assert!(matches!(
            original,
            Some(Response::Rejected { sequence: 1, status: 5 })
        ));
        assert!(
            shared.admit(render(owner, 2)).is_err(),
            "encoding/taking does not acknowledge"
        );
        shared.acknowledged().expect("actual complete write");
        shared.admit(render(owner, 2)).expect("next request only after ack");
        assert!(!shared.is_canceled());
    }

    #[test]
    fn foreign_native_abort_reads_only_actual_shared_work_and_progress_is_one_pod() {
        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let shared = Arc::new(Shared::new(owner));
        shared.admit(render(owner, 1)).expect("request");
        shared.take_request().expect("dispatch");
        let native_state = Arc::clone(&shared);
        let foreign = thread::spawn(move || {
            let control = native_state.native_control();
            assert_eq!(unsafe { native_abort(control.context) }, 0);
            let mut value: NativeLiveProgress = unsafe { std::mem::zeroed() };
            value.owner = 17;
            value.invocation = 1;
            value.generation = 3;
            value.active = 1;
            value.fraction = 0.375;
            value.label.kind = 1;
            assert_eq!(unsafe { native_progress(control.context, &value) }, 0);
            value.fraction = 0.625;
            assert_eq!(unsafe { native_progress(control.context, &value) }, 0);
            native_state
                .admit(Request::Cancel { owner, sequence: 1 })
                .expect("actual cancel");
            assert_eq!(unsafe { native_abort(control.context) }, 1);
        });
        foreign.join().expect("joined callback lifetime");
        let slot = shared.gate.lock().expect("slot");
        assert_eq!(slot.progress_revision, 2);
        assert_eq!(slot.progress.expect("one latest POD").fraction, 0.625);
    }

    #[test]
    fn malformed_callback_metadata_refuses_without_mutating_current_progress() {
        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let shared = Shared::new(owner);
        shared.admit(render(owner, 1)).expect("request");
        shared.take_request().expect("dispatch");
        let control = shared.native_control();
        let mut value: NativeLiveProgress = unsafe { std::mem::zeroed() };
        value.owner = 1;
        value.invocation = 1;
        value.generation = 1;
        value.active = 1;
        value.label.kind = 1;
        for fraction in [f64::NAN, f64::INFINITY, -0.01, 1.01] {
            value.fraction = fraction;
            assert_eq!(unsafe { native_progress(control.context, &value) }, 6);
        }
        value.fraction = 0.5;
        value.invocation = 2;
        assert_eq!(unsafe { native_progress(control.context, &value) }, 2);
        assert!(shared.gate.lock().expect("slot").progress.is_none());
    }

    #[test]
    fn pump_shutdown_joins_its_reader_without_stdin_or_stdout_dependency() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("listener");
        let _parent = TcpStream::connect(listener.local_addr().expect("address")).expect("parent");
        let (worker, _) = listener.accept().expect("worker");
        let mut pump = WorkerPump::start(
            worker,
            mondrian_core::EffectProcessorOwnerId::new(),
            Response::Ready { version: VERSION, nonce: "unit-ready".to_owned() },
        )
        .expect("bounded pump");
        pump.stop_and_join();
        assert!(pump.worker.is_none(), "reader joined, not detached");
        assert!(pump.shared.stopping.load(Ordering::Acquire));
    }

    #[test]
    fn idle_pump_does_not_poll_a_writable_socket_after_ready() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut parent = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        parent.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let (worker, _) = listener.accept().unwrap();
        let mut pump = WorkerPump::start(
            worker,
            mondrian_core::EffectProcessorOwnerId::new(),
            Response::Ready { version: VERSION, nonce: "idle".to_owned() },
        )
        .unwrap();
        let ready: Response = super::read_packet(&mut parent, &mut || Ok(())).unwrap();
        assert!(matches!(ready, Response::Ready { .. }));
        thread::sleep(Duration::from_millis(50));
        let wakes = pump.shared.idle_writable_wakes.load(Ordering::Relaxed);
        pump.stop_and_join();
        assert_eq!(wakes, 0);
    }

    #[test]
    fn late_wire_cancel_after_render_receipt_allows_the_next_render() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut parent = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (worker, _) = listener.accept().unwrap();
        let io_budget = Duration::from_secs(5);
        parent.set_read_timeout(Some(io_budget)).unwrap();
        parent.set_write_timeout(Some(io_budget)).unwrap();
        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let mut pump = WorkerPump::start(
            worker,
            owner,
            Response::Ready {
                version: VERSION,
                nonce: "cancel-after-receipt".to_owned(),
            },
        )
        .unwrap();
        let ready: Response = super::read_packet(&mut parent, &mut || Ok(())).unwrap();
        assert!(matches!(ready, Response::Ready { .. }));
        let mut writer = PacketWriter::acquire().unwrap();
        let mut send = |parent: &mut TcpStream, request: Request| {
            writer
                .write(
                    parent,
                    &request,
                    Instant::now() + io_budget,
                    &mut || Ok(()),
                    &mut PacketWriteProgress::Unstarted,
                )
                .unwrap()
        };
        for sequence in [1, 2] {
            send(&mut parent, render(owner, sequence));
            assert!(matches!(
                pump.shared.take_request().unwrap(),
                Request::Render { sequence: received, .. } if received == sequence
            ));
            assert!(!pump.shared.is_canceled());
            let terminal =
                pump.shared.complete(Response::Rejected { sequence, status: 5 }).unwrap();
            let response: Response = super::read_packet(&mut parent, &mut || Ok(())).unwrap();
            assert!(
                matches!(response, Response::Rejected { sequence: returned, .. } if returned == sequence)
            );
            pump.shared.wait_acknowledged(terminal).unwrap();
            if sequence == 1 {
                send(&mut parent, Request::Cancel { owner, sequence });
            }
        }
        pump.stop_and_join();
    }

    #[test]
    fn fixed_packet_encoder_refuses_before_capacity_growth() {
        let mut bytes = packet_owner(8).expect("owner");
        let capacity = bytes.capacity();
        let mut writer = BoundedEncoder { bytes: &mut bytes, limit: 8 };
        writer.write_all(b"12345678").expect("bound");
        assert!(writer.write_all(b"9").is_err());
        assert_eq!(bytes, b"12345678");
        assert_eq!(bytes.capacity(), capacity);
    }
    #[test]
    fn partial_packet_cursors_survive_poll_and_reuse_the_single_admitted_owner() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("listener");
        let mut parent =
            TcpStream::connect(listener.local_addr().expect("address")).expect("parent");
        let (mut stream, _) = listener.accept().expect("worker");
        stream.set_nonblocking(true).expect("nonblocking reader");
        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let bytes =
            serde_json::to_vec(&Response::Canceled { owner, sequence: 7, actions_closed: false })
                .expect("bounded packet");
        let header = (bytes.len() as u32).to_be_bytes();
        let mut reader = PacketReader::acquire().expect("one admitted reader");
        let allocation = reader.body.as_ptr();
        let capacity = reader.body.capacity();
        let deadline = Instant::now() + Duration::from_secs(5);
        parent.write_all(&header[..3]).expect("partial header");
        while reader.header_count != 3 {
            assert!(Instant::now() < deadline);
            assert!(reader.step::<Response>(&mut stream).expect("header fragment").is_none());
            thread::yield_now();
        }
        assert_eq!(reader.header_count, 3);
        assert!(reader.step::<Response>(&mut stream).expect("idle poll").is_none());
        assert_eq!(
            reader.header_count, 3,
            "idle poll never resets an owned packet"
        );
        parent.write_all(&header[3..]).expect("header end");
        while reader.header_count != 4 {
            assert!(Instant::now() < deadline);
            assert!(reader.step::<Response>(&mut stream).expect("header complete").is_none());
            thread::yield_now();
        }
        let split = bytes.len() / 2;
        parent.write_all(&bytes[..split]).expect("partial body");
        while reader.body_count != split {
            assert!(Instant::now() < deadline);
            assert!(reader.step::<Response>(&mut stream).expect("body fragment").is_none());
            thread::yield_now();
        }
        assert_eq!(reader.body_count, split);
        assert!(reader.step::<Response>(&mut stream).expect("idle body poll").is_none());
        assert_eq!(reader.body_count, split);
        parent.write_all(&bytes[split..]).expect("body end");
        let response = loop {
            assert!(Instant::now() < deadline);
            if let Some(response) = reader.step::<Response>(&mut stream).expect("complete packet") {
                break response;
            }
            thread::yield_now();
        };
        assert!(
            matches!(response, Response::Canceled { owner: actual, sequence: 7, actions_closed: false } if actual == owner)
        );
        assert_eq!(reader.body.as_ptr(), allocation);
        assert_eq!(reader.body.capacity(), capacity);
        assert_eq!(
            (reader.header_count, reader.body_count, reader.expected),
            (0, 0, 0)
        );
    }

    #[test]
    fn outbound_backpressure_cannot_block_reading_actual_current_cancel() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("listener");
        let mut parent =
            TcpStream::connect(listener.local_addr().expect("address")).expect("parent");
        let (worker, _) = listener.accept().expect("worker");
        let deadline = Instant::now() + Duration::from_secs(5);
        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let mut pump = WorkerPump::start(
            worker,
            owner,
            Response::Ready {
                version: VERSION,
                nonce: "live-work-ready".to_owned(),
            },
        )
        .expect("pump");
        parent.set_nonblocking(true).expect("parent poll");
        let mut reader = PacketReader::acquire().expect("startup reader");
        loop {
            assert!(
                Instant::now() < deadline,
                "actual pump startup did not finish"
            );
            if let Some(response) = reader.step::<Response>(&mut parent).expect("ready packet") {
                assert!(matches!(response, Response::Ready { .. }));
                break;
            }
            thread::yield_now();
        }
        let mut writer = PacketWriter::acquire().expect("bounded parent owner");
        writer
            .write(
                &mut parent,
                &render(owner, 1),
                deadline,
                &mut || Ok(()),
                &mut PacketWriteProgress::Unstarted,
            )
            .expect("one actual main request");
        assert!(
            matches!(pump.shared.take_request().expect("actual executing work"),
            Request::Render { owner: actual, sequence: 1, .. } if actual == owner)
        );
        let mut value: NativeLiveProgress = unsafe { std::mem::zeroed() };
        value.owner = 17;
        value.invocation = 1;
        value.generation = 1;
        value.active = 1;
        value.fraction = 0.375;
        value.label.kind = 1;
        value.label.text_length = NATIVE_NOTICE_TEXT_BYTES;
        value.label.text[..NATIVE_NOTICE_TEXT_BYTES].fill(b'P' as c_char);
        let control = pump.shared.native_control();
        // The parent deliberately stops reading. Only the real pump writes;
        // its cfg(test) witness records an actual WouldBlock, not elapsed time.
        while !pump.shared.outbound_blocked.load(Ordering::Acquire) && Instant::now() < deadline {
            assert_eq!(unsafe { native_progress(control.context, &value) }, 0);
            thread::yield_now();
        }
        assert!(
            pump.shared.outbound_blocked.load(Ordering::Acquire),
            "requires actual outbound backpressure"
        );
        writer
            .write(
                &mut parent,
                &Request::Cancel { owner, sequence: 1 },
                deadline,
                &mut || Ok(()),
                &mut PacketWriteProgress::Unstarted,
            )
            .expect("independent input direction");
        while !pump.shared.is_canceled() && Instant::now() < deadline {
            thread::yield_now();
        }
        assert!(
            pump.shared.is_canceled(),
            "full outbound socket cannot mask current cancellation input"
        );
        assert_eq!(unsafe { native_abort(control.context) }, 1);
        pump.stop_and_join();
        assert!(
            pump.worker.is_none(),
            "no blocked or detached reader after stop"
        );
    }

    #[test]
    fn writer_expired_deadline_never_submits_or_claims_a_packet() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("listener");
        let mut sender =
            TcpStream::connect(listener.local_addr().expect("address")).expect("sender");
        let (mut receiver, _) = listener.accept().expect("receiver");
        receiver.set_nonblocking(true).expect("receiver");
        let mut writer = PacketWriter::acquire().expect("owner");
        let mut progress = PacketWriteProgress::Unstarted;
        assert!(matches!(
            writer.write(
                &mut sender,
                &Request::Shutdown {},
                Instant::now(),
                &mut || Ok(()),
                &mut progress
            ),
            Err(OpenFxHostError::DeadlineExceeded)
        ));
        assert_eq!(progress, PacketWriteProgress::Unstarted);
        assert_eq!(
            receiver.read(&mut [0_u8; 1]).expect_err("no output bytes").kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn writer_stop_after_sending_a_prefix_reports_partial_progress() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("listener");
        let mut sender =
            TcpStream::connect(listener.local_addr().expect("address")).expect("sender");
        let (mut receiver, _) = listener.accept().expect("receiver");
        receiver.set_read_timeout(Some(Duration::from_secs(1))).expect("read bound");
        let mut writer = PacketWriter::acquire().expect("owner");
        let mut progress = PacketWriteProgress::Unstarted;
        let body = "x".repeat(IO_QUANTUM_BYTES);
        let mut checkpoints = 0;
        assert!(matches!(
            writer.write(
                &mut sender,
                &body,
                Instant::now() + Duration::from_secs(2),
                &mut || {
                    checkpoints += 1;
                    if checkpoints >= 3 {
                        Err(OpenFxHostError::Canceled)
                    } else {
                        Ok(())
                    }
                },
                &mut progress,
            ),
            Err(OpenFxHostError::Canceled)
        ));
        assert_eq!(progress, PacketWriteProgress::Partial);
        let mut length = [0; 4];
        receiver.read_exact(&mut length).expect("actual packet prefix");
        assert!(u32::from_be_bytes(length) as usize + 4 > IO_QUANTUM_BYTES);
    }

    #[test]
    fn writer_stop_after_sending_the_packet_reports_complete_progress() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut sender = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut receiver, _) = listener.accept().unwrap();
        receiver.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut writer = PacketWriter::acquire().unwrap();
        let mut progress = PacketWriteProgress::Unstarted;
        let value = "output grant";
        let mut checkpoints = 0;
        let stop = writer.write(
            &mut sender,
            &value,
            Instant::now() + Duration::from_secs(2),
            &mut || {
                checkpoints += 1;
                if checkpoints < 3 {
                    return Ok(());
                }
                let received: String = super::read_packet(&mut receiver, &mut || Ok(())).unwrap();
                assert_eq!(received, value);
                Err(OpenFxHostError::Canceled)
            },
            &mut progress,
        );
        assert!(matches!(stop, Err(OpenFxHostError::Canceled)));
        assert_eq!(progress, PacketWriteProgress::Complete);
    }

    #[test]
    fn prepared_packet_resumes_from_its_sent_prefix() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut sender = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        sender.set_nonblocking(true).unwrap();
        let (mut receiver, _) = listener.accept().unwrap();
        receiver.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let value = "x".repeat(IO_QUANTUM_BYTES);
        let mut writer = PacketWriter::acquire().unwrap();
        writer.encode(&value).unwrap();
        let mut offset = 0;
        let mut checkpoints = 0;
        let deadline = Instant::now() + Duration::from_secs(2);
        let stop = writer.send_from(&mut sender, &mut offset, deadline, &mut || {
            checkpoints += 1;
            if checkpoints > 1 {
                Err(OpenFxHostError::DeadlineExceeded)
            } else {
                Ok(())
            }
        });
        assert!(matches!(stop, Err(OpenFxHostError::DeadlineExceeded)));
        assert!(offset > 0 && offset < writer.bytes.len());
        writer.send_from(&mut sender, &mut offset, deadline, &mut || Ok(())).unwrap();
        assert_eq!(offset, writer.bytes.len());
        let received: String = super::read_packet(&mut receiver, &mut || Ok(())).unwrap();
        assert_eq!(received, value);
    }

    #[test]
    fn original_completion_ack_survives_the_next_queued_request() {
        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let shared = Shared::new(owner);
        shared.admit(render(owner, 1)).expect("first accepted owner");
        shared.take_request().expect("first executing owner");
        let first = shared
            .complete(Response::Rejected { sequence: 1, status: 5 })
            .expect("first completed response");
        // Model the sole pump taking the response, fully committing its bytes,
        // and accepting the next request before dispatch reacquires the gate.
        shared.gate.lock().expect("slot").response.take();
        shared.acknowledged().expect("first original response committed");
        shared.admit(render(owner, 2)).expect("second legitimately queued");
        assert!(
            shared.admit(Request::Cancel { owner, sequence: 1 }).is_err(),
            "late original cancel cannot target the replacement work"
        );
        assert!(
            !shared.is_canceled(),
            "rejected old correlation did not mutate new work"
        );
        shared.wait_acknowledged(first).expect("first token remains acknowledged");
        assert!(matches!(
            shared.take_request().expect("second is executable"),
            Request::Render { sequence: 2, .. }
        ));
        let second = shared
            .complete(Response::Rejected { sequence: 2, status: 6 })
            .expect("second original completion");
        assert!(second > first);
        let slot = shared.gate.lock().expect("slot");
        assert!(
            slot.acknowledged_generation < second,
            "first acknowledgement is not second completion evidence"
        );
    }

    #[test]
    fn cancel_for_a_returned_render_cannot_name_the_queued_shutdown() {
        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let shared = Shared::new(owner);
        shared.admit(render(owner, 1)).unwrap();
        shared.take_request().unwrap();
        shared.complete(Response::Rejected { sequence: 1, status: 5 }).unwrap();
        shared.gate.lock().unwrap().response.take();
        shared.acknowledged().unwrap();

        shared.admit(Request::Shutdown {}).unwrap();
        assert!(shared.admit(Request::Cancel { owner, sequence: 1 }).is_err());
        assert!(!shared.is_canceled());
        assert!(matches!(shared.take_request(), Ok(Request::Shutdown {})));
    }

    #[test]
    fn completion_or_request_sequence_exhaustion_refuses_before_work_admission() {
        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let shared = Shared::new(owner);
        shared.gate.lock().expect("slot").completion_generation = u64::MAX;
        assert!(shared.admit(render(owner, 1)).is_err());
        assert!(shared.gate.lock().expect("slot").request.is_none());
        assert!(!shared.is_canceled());
        let shared = Shared::new(owner);
        shared.gate.lock().expect("slot").last_serial = u64::MAX;
        assert!(shared.admit(render(owner, 0)).is_err());
        assert!(shared.gate.lock().expect("slot").request.is_none());
        assert_eq!(shared.gate.lock().expect("slot").phase, Phase::Idle);
    }

    #[test]
    #[ignore = "requires the owned cancel_after_create SessionProbe native bundle"]
    fn actual_constructor_complete_then_current_cancel_never_enters_render() {
        const TEST: &str = "openfx_host::resident::pump::tests::actual_constructor_complete_then_current_cancel_never_enters_render";
        let directory = tempfile::tempdir().expect("owned exact action receipts");
        let constructed = directory.path().join("constructed.tsv");
        let rendered = directory.path().join("rendered.tsv");
        if !crate::openfx_host::shared_frame_tests::qualification_child(
            TEST,
            &[
                ("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "cancel_after_create"),
                (
                    "MONDRIAN_OPENFX_ACTUAL_CONSTRUCTOR_COMPLETE",
                    constructed.to_str().expect("constructor path"),
                ),
                (
                    "MONDRIAN_OPENFX_ACTUAL_RENDER_ENTERED",
                    rendered.to_str().expect("render path"),
                ),
            ],
        ) {
            return;
        }
        let constructed = PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_ACTUAL_CONSTRUCTOR_COMPLETE")
                .expect("exact constructor receipt"),
        );
        let rendered = PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_ACTUAL_RENDER_ENTERED")
                .expect("exact render receipt"),
        );
        let path = resolve_openfx_binary(&PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY").expect("owned native fixture"),
        ))
        .expect("actual binary");
        let bundle_path = path
            .ancestors()
            .find(|path| path.extension().is_some_and(|extension| extension == "bundle"))
            .expect("actual bundle");
        let binary = native_string(&path).expect("binary");
        let bundle = native_string(bundle_path).expect("bundle");
        let identifier =
            CString::new("uk.co.thefoundry.BasicGainPlugin").expect("actual selected identifier");
        let info = NativeFrameInfo {
            callback_workers: 1,
            source_alpha: 0,
            width: 1,
            height: 1,
            frame: 0.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 100.0,
            pixel_aspect_ratio: 1.0,
            render_scale: [1.0; 2],

            project_width: 1,
            project_height: 1,
            project_pixel_aspect_ratio: 1.0,
        };
        let input = [[0.25_f32, -0.5, 1.5, 0.25]];
        let input_bytes: &[u8] = bytemuck::cast_slice(&input);
        let mut output = [[7.0_f32, -3.0, 11.0, 0.5]];
        let original = output;
        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let shared = Shared::new(owner);
        shared.admit(render(owner, 1)).expect("same accepted request");
        shared.take_request().expect("same executing owner");
        let mut instance = NativeSession::create(
            owner,
            &binary,
            &bundle,
            &identifier,
            input_bytes,
            &info,
            &[],
        )
        .expect("actual native constructor returned");
        let receipt = std::fs::read_to_string(&constructed).expect("real completed CreateInstance");
        assert_eq!(receipt.lines().count(), 1);
        assert_eq!(
            receipt.trim().parse::<u32>().expect("actual native PID"),
            std::process::id()
        );
        assert!(
            !rendered.exists(),
            "actual construction performed no Render"
        );
        // Exact deterministic action frontier: no delay, sleep, or fake native
        // Create-period abort. The real constructor has already returned.
        shared
            .admit(Request::Cancel { owner, sequence: 1 })
            .expect("same actual current stop");
        let outcome = dispatch_prepared_native_render(
            &shared,
            &mut instance,
            input_bytes,
            bytemuck::cast_slice_mut(&mut output),
            &info,
            &[],
        );
        assert!(
            !rendered.exists(),
            "accepted stop after real construction must precede DSP entry"
        );
        assert!(matches!(outcome, NativeRenderDispatch::Canceled));
        assert_eq!(output, original, "no canceled DSP/output publication");
        drop(instance);
        // Independent positive control: this same extracted production action
        // path must still invoke a real uncanceled native instance once.
        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let shared = Shared::new(owner);
        shared.admit(render(owner, 1)).expect("new valid owner");
        shared.take_request().expect("new actual execution");
        let mut instance = NativeSession::create(
            owner,
            &binary,
            &bundle,
            &identifier,
            input_bytes,
            &info,
            &[],
        )
        .expect("actual uncanceled constructor");
        assert!(matches!(
            dispatch_prepared_native_render(
                &shared,
                &mut instance,
                input_bytes,
                bytemuck::cast_slice_mut(&mut output),
                &info,
                &[]
            ),
            NativeRenderDispatch::Invoked(Ok(mondrian_core::ColorFrameAlpha::StraightFloat))
        ));
        assert_eq!(output, input, "independent Basic unit-gain pixels");
        assert_eq!(
            std::fs::read_to_string(&rendered)
                .expect("actual positive Render receipt")
                .lines()
                .count(),
            1
        );
        drop(instance);
    }
}
