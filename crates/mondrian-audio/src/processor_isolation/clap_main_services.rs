//! Bounded services owned by the one actual CLAP main thread.
//!
//! Plugin callbacks publish intents; the owning main thread services them.

use super::clap_gui_requests::GuiRequests;
use super::clap_parameter_source::{
    ClapParameterControlKind, ClapParameterControlSource, ClapParameterSourceFailure,
};
use super::clap_worker::{ClapHost, ClapHostShared, ClapNativeHostShared};
use crate::AudioProcessorHostError;
use clack_extensions::audio_ports::AudioPortRescanFlags;
use clack_extensions::gui::{GuiSize, HostGuiImpl};
use clack_extensions::params::{
    HostParamsImplMainThread, HostParamsImplShared, ParamClearFlags, ParamRescanFlags,
};
use clack_extensions::state::HostStateImpl;
use clack_extensions::timer::{HostTimerImpl, PluginTimer, TimerId};
use clack_host::extensions::wrapper::HostWrapper;
use clack_host::extensions::{
    Extension, ExtensionImplementation, HostExtensionSide, RawExtension, RawExtensionImplementation,
};
use clack_host::prelude::{HostError, MainThreadHandler, PluginInstance};
use clap_sys::ext::audio_ports::{clap_host_audio_ports, CLAP_EXT_AUDIO_PORTS};
use clap_sys::ext::latency::{clap_host_latency, CLAP_EXT_LATENCY};
use clap_sys::ext::surround::{clap_host_surround, CLAP_EXT_SURROUND, CLAP_EXT_SURROUND_COMPAT};
use clap_sys::host::clap_host;
use std::cell::Cell;
use std::ffi::CStr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[cfg(all(test, unix))]
mod posix_fd_contracts;
#[cfg(unix)]
mod posix_fds;

pub(super) const MAX_TIMERS: usize = 32;

/// New controlled inline FD storage, charged by the same preflight and actual
/// native source-owner subset. This is not a whole SDK/plugin heap estimate.
pub(super) const fn posix_fd_storage_bytes() -> usize {
    #[cfg(unix)]
    {
        std::mem::size_of::<posix_fds::PosixFds>()
    }
    #[cfg(not(unix))]
    {
        0
    }
}

/// Fixed shared observations; callbacks never allocate, wait or invoke the GUI.
/// Main's request consumption is separate from Root/Session author admission.
pub(super) struct ClapNativeServicesShared {
    pub(super) note_ports: super::clap_note_input_contract::NotePortRequests,
    #[cfg(unix)]
    pub(super) posix_fd_available: AtomicBool,
    pub(super) active: AtomicBool,
    pub(super) activating: AtomicBool,
    pub(super) deactivating: AtomicBool,
    invalid_latency_notification: AtomicBool,
    audio_port_revision: AtomicU64,
    audio_port_name_revision: AtomicU64,
    pub(super) process_requested: AtomicBool,
    pub(super) flush_requested: AtomicBool,
    pub(super) tail_changed: AtomicBool,
    pub(super) gui: GuiRequests,
    pub(super) wrong_thread: AtomicBool,
}

/// Default instances retain services inline. Only the explicit v2 metadata
/// operation shares this SAME services owner through native destroy. Deref
/// reaches the actual callback source; neither variant mirrors its observations.
pub(super) enum ClapNativeServicesOwner {
    Inline(ClapNativeServicesShared),
    Retained(std::sync::Arc<ClapNativeServicesShared>),
}

impl std::ops::Deref for ClapNativeServicesOwner {
    type Target = ClapNativeServicesShared;
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Inline(services) => services,
            Self::Retained(services) => services,
        }
    }
}

impl ClapNativeServicesShared {
    /// Structural notices may arrive inside the plugin's deactivate callback.
    /// Actual inactive state is published only once that lifecycle call returns.
    fn blocks_structural_rescan(&self) -> bool {
        self.active.load(Ordering::Acquire) && !self.deactivating.load(Ordering::Acquire)
    }

    pub(super) const fn new() -> Self {
        Self {
            note_ports: super::clap_note_input_contract::NotePortRequests::new(),
            #[cfg(unix)]
            posix_fd_available: AtomicBool::new(false),
            active: AtomicBool::new(false),
            activating: AtomicBool::new(false),
            deactivating: AtomicBool::new(false),
            invalid_latency_notification: AtomicBool::new(false),
            audio_port_revision: AtomicU64::new(0),
            audio_port_name_revision: AtomicU64::new(0),
            process_requested: AtomicBool::new(false),
            flush_requested: AtomicBool::new(false),
            tail_changed: AtomicBool::new(false),
            gui: GuiRequests::new(),
            wrong_thread: AtomicBool::new(false),
        }
    }

    pub(super) fn close_requested(&self) -> bool {
        self.gui.close_requested()
    }

    pub(super) fn validate_latency_notification(&self) -> Result<(), AudioProcessorHostError> {
        if self.invalid_latency_notification.load(Ordering::Acquire) {
            return Err(super::invalid_contract(
                "CLAP latency.changed requires main-thread activation",
            ));
        }
        Ok(())
    }

    fn audio_port_revision(&self) -> Result<u64, AudioProcessorHostError> {
        let revision = self.audio_port_revision.load(Ordering::Acquire);
        if revision == INVALID_AUDIO_PORT_REVISION {
            return Err(super::invalid_contract(
                "CLAP audio port rescan used unsupported flags or violated its thread or activation contract",
            ));
        }
        Ok(revision)
    }

    pub(super) fn validate_processing_notifications(&self) -> Result<(), AudioProcessorHostError> {
        self.validate_latency_notification()?;
        self.audio_port_revision().map(|_| ())
    }
}

impl HostGuiImpl for ClapNativeHostShared {
    fn resize_hints_changed(&self) {
        self.services.gui.request_hints();
    }

    fn request_resize(&self, size: GuiSize) -> Result<(), HostError> {
        if !self.services.gui.request_resize(size) {
            return Err(HostError::Message(
                "CLAP embedded GUI resize is unavailable",
            ));
        }
        Ok(())
    }

    fn request_show(&self) -> Result<(), HostError> {
        if !self.services.gui.request_visibility(true) {
            return Err(HostError::Message("CLAP GUI is not created"));
        }
        Ok(())
    }

    fn request_hide(&self) -> Result<(), HostError> {
        if !self.services.gui.request_visibility(false) {
            return Err(HostError::Message("CLAP GUI is not created"));
        }
        Ok(())
    }

    fn closed(&self, destroyed: bool) {
        self.services.gui.report_closed(destroyed);
    }
}

#[derive(Clone, Copy)]
struct RegisteredTimer {
    id: TimerId,
    period: Duration,
    next: Instant,
}

/// Inline main-handler storage; no timer or host-request Vec is allocated.
/// The long-lived shared borrow is supplied by the actual Clack HostWrapper.
pub(super) struct ClapHostMainThread<'a> {
    shared: &'a ClapNativeHostShared,
    timers: Cell<[Option<RegisteredTimer>; MAX_TIMERS]>,
    next_timer_id: Cell<u32>,
    #[cfg(unix)]
    posix_fds: posix_fds::PosixFds,
    parameter_controls: ClapParameterControlSource<'a>,
}

impl<'a> ClapHostMainThread<'a> {
    pub(super) fn new(shared: &'a ClapNativeHostShared) -> Self {
        Self {
            shared,
            timers: Cell::new([None; MAX_TIMERS]),
            next_timer_id: Cell::new(0),
            #[cfg(unix)]
            posix_fds: posix_fds::PosixFds::new(),
            parameter_controls: ClapParameterControlSource::new(&shared.control.parameter_source),
        }
    }

    fn ensure_main(&self) -> Result<(), HostError> {
        use clack_extensions::thread_check::HostThreadCheckImpl;
        // [main-thread] checks fixed identity. CLAP explicitly permits this OS
        // thread to be the symbolic audio owner too; only request_flush has
        // the additional !audio-thread restriction.
        if self.shared.control.is_main_thread() {
            Ok(())
        } else {
            self.shared.services.wrong_thread.store(true, Ordering::Release);
            Err(HostError::Message(
                "CLAP main service called from a different role",
            ))
        }
    }

    fn due_timers(&self, now: Instant) -> Result<[Option<TimerId>; MAX_TIMERS], HostError> {
        let mut due = [None; MAX_TIMERS];
        let mut timers = self.timers.get();
        for (slot, timer) in timers.iter_mut().enumerate() {
            let Some(entry) = timer else { continue };
            if entry.next > now {
                continue;
            }
            due[slot] = Some(entry.id);
            // Do not run an unbounded catch-up loop. Skip elapsed periods while
            // retaining the timer's original cadence whenever representable.
            let elapsed = now.duration_since(entry.next).as_nanos();
            let periods = elapsed / entry.period.as_nanos() + 1;
            let advance = u32::try_from(periods).ok().and_then(|n| entry.period.checked_mul(n));
            let next = advance
                .and_then(|advance| entry.next.checked_add(advance))
                .or_else(|| now.checked_add(entry.period));
            entry.next = next.ok_or(HostError::Message(
                "CLAP periodic timer deadline overflowed",
            ))?;
        }
        self.timers.set(timers);
        Ok(due)
    }

    fn contains_timer(&self, id: TimerId) -> bool {
        self.timers.get().iter().flatten().any(|entry| entry.id == id)
    }

    pub(super) fn prepare_parameter_prefix(
        &self,
        source: std::sync::Arc<super::clap_parameter_source::ClapParameterSource>,
        output: &super::clap_output_events::ClapOutputEvents,
    ) -> Result<
        Option<super::clap_parameter_prefix::PreparedClapParameterPrefix>,
        crate::NativeAudioAuthorRefusal,
    > {
        super::clap_parameter_prefix::PreparedClapParameterPrefix::prepare(
            source,
            output,
            &self.parameter_controls,
        )
    }

    pub(super) fn acknowledge_prepared_parameter_prefix(
        &self,
        prefix: super::clap_parameter_prefix::PreparedClapParameterPrefix,
        output: &mut super::clap_output_events::ClapOutputEvents,
    ) -> Result<(), super::clap_parameter_prefix::PreparedClapParameterPrefix> {
        prefix.acknowledge(output, &self.parameter_controls)
    }

    /// Cold, unexposed construction only: the caller captured the complete
    /// post-restore parameter census under `observed`. A ready worker also
    /// matches its writable values against the parent's admitted contract.
    /// Retire only rescan invalidations already satisfied by that snapshot;
    /// editor/state edits, outputs, loss and later notifications stay retained.
    pub(super) fn acknowledge_initial_parameter_rescans(
        &self,
        observed: super::clap_parameter_source::ClapParameterSourceSnapshot,
        flushed_through: Option<u64>,
    ) -> bool {
        self.acknowledge_verified_parameter_rescans(
            observed,
            flushed_through,
            ParamRescanFlags::all(),
        )
    }

    /// Retire the exact inactive prefix covered by the caller's parameter scan.
    pub(super) fn acknowledge_verified_parameter_rescans(
        &self,
        observed: super::clap_parameter_source::ClapParameterSourceSnapshot,
        flushed_through: Option<u64>,
        covered: ParamRescanFlags,
    ) -> bool {
        self.acknowledge_verified_controls(observed, flushed_through, covered, false)
    }

    /// The inactive restore has been verified against the exact accepted state
    /// and parameter structure. Its own dirty/rescan notices are already
    /// represented by that transaction; a later or unrelated edit stays live.
    pub(super) fn acknowledge_verified_restore_notifications(
        &self,
        observed: super::clap_parameter_source::ClapParameterSourceSnapshot,
        flushed_through: Option<u64>,
    ) -> bool {
        self.acknowledge_verified_controls(observed, flushed_through, ParamRescanFlags::all(), true)
    }

    fn acknowledge_verified_controls(
        &self,
        observed: super::clap_parameter_source::ClapParameterSourceSnapshot,
        flushed_through: Option<u64>,
        covered: ParamRescanFlags,
        restored_configuration: bool,
    ) -> bool {
        use super::clap_parameter_source::ClapParameterControlKind;
        if self.ensure_main().is_err()
            || self.shared.services.active.load(Ordering::Acquire)
            || self.shared.services.flush_requested.load(Ordering::Acquire)
            || observed.publishing_output
            || observed.incomplete != 0
            || observed.pending_output != 0
            || observed.pending_author_output != 0
            || observed.open_parameter_gestures != 0
            || self.shared.control.parameter_source.snapshot() != observed
        {
            return false;
        }
        let (records, count) = self.parameter_controls.snapshot();
        if count == 0 {
            return observed.pending_controls == 0;
        }
        if observed.pending_controls as usize != count {
            return false;
        }
        let Some(through) = records[..count].iter().try_fold(0_u64, |previous, record| {
            let record = record.as_ref()?;
            match record.kind {
                ClapParameterControlKind::Rescan { flags }
                    if flags & !covered.bits() == 0
                        && record.sequence > previous
                        && record.sequence <= observed.revision =>
                {
                    Some(record.sequence)
                }
                ClapParameterControlKind::StateDirty
                    if restored_configuration
                        && record.sequence > previous
                        && record.sequence <= observed.revision =>
                {
                    Some(record.sequence)
                }
                _ => None,
            }
        }) else {
            return false;
        };
        if through.max(flushed_through.unwrap_or(0)) != observed.revision {
            return false;
        }
        // Any previously covered output belongs to the caller's verified cold flush.
        // Hold the existing main publication gate through exact control retirement.
        let Ok(_publication) = self.shared.control.parameter_source.begin_main() else {
            return false;
        };
        if !self.parameter_controls.prefix_matches(Some(through), count) {
            return false;
        }
        self.parameter_controls.retire_prevalidated(count);
        true
    }

    pub(super) fn has_timers(&self) -> bool {
        self.timers.get().iter().any(Option::is_some)
    }
}

// The inactive scan revalidates roles, IDs, width and type. Native buffer hints
// leave the adapter's uniform Float32 and separate-stream policy intact.
const STRUCTURAL_AUDIO_PORT_RESCAN: AudioPortRescanFlags = AudioPortRescanFlags::LIST
    .union(AudioPortRescanFlags::CHANNEL_COUNT)
    .union(AudioPortRescanFlags::PORT_TYPE)
    .union(AudioPortRescanFlags::FLAGS)
    .union(AudioPortRescanFlags::IN_PLACE_PAIR);

const INVALID_AUDIO_PORT_REVISION: u64 = u64::MAX;
const AUDIO_PORT_RESCAN: AudioPortRescanFlags =
    STRUCTURAL_AUDIO_PORT_RESCAN.union(AudioPortRescanFlags::NAMES);

#[derive(Clone, Copy)]
pub(super) struct ClapHostLatency;

// SAFETY: Registration exposes the official ID and callback table. The marker
// is never used to dereference a Rust extension pointer.
unsafe impl Extension for ClapHostLatency {
    const IDENTIFIERS: &[&CStr] = &[CLAP_EXT_LATENCY];
    type ExtensionSide = HostExtensionSide;

    unsafe fn from_raw(_: RawExtension<Self::ExtensionSide>) -> Self {
        Self
    }
}

// SAFETY: The ABI callback accesses only the live shared wrapper for ClapHost.
unsafe impl ExtensionImplementation<ClapHost> for ClapHostLatency {
    const IMPLEMENTATION: RawExtensionImplementation =
        RawExtensionImplementation::new(&clap_host_latency { changed: Some(latency_changed) });
}

unsafe extern "C" fn latency_changed(host: *const clap_host) {
    use clack_extensions::thread_check::HostThreadCheckImpl;
    // SAFETY: The CLAP caller supplies its corresponding live host wrapper.
    // Invalid roles never borrow the main handler or call into the plug-in.
    let _ = unsafe {
        HostWrapper::<ClapHost>::handle_observation(host, |wrapper| {
            let host = wrapper.shared();
            let activating = host.services.activating.load(Ordering::Acquire);
            if host.services.active.load(Ordering::Acquire)
                || (activating && !host.control.is_main_thread())
            {
                host.services.invalid_latency_notification.store(true, Ordering::Release);
            }
            // Inactive notifications have no sealed latency to invalidate.
            // The activation owner always queries the final value after
            // native activate returns.
            Ok(())
        })
    };
}

#[derive(Clone, Copy)]
pub(super) struct ClapHostAudioPortRescan;

// SAFETY: This registration advertises the official host ID and callback
// layout. No Rust caller uses this marker to hold an extension pointer.
unsafe impl Extension for ClapHostAudioPortRescan {
    const IDENTIFIERS: &[&CStr] = &[CLAP_EXT_AUDIO_PORTS];
    type ExtensionSide = HostExtensionSide;

    unsafe fn from_raw(_: RawExtension<Self::ExtensionSide>) -> Self {
        Self
    }
}

// SAFETY: Both functions use the registered CLAP ABI and access only the live
// immutable shared host wrapper of the same type.
unsafe impl ExtensionImplementation<ClapHost> for ClapHostAudioPortRescan {
    const IMPLEMENTATION: RawExtensionImplementation =
        RawExtensionImplementation::new(&clap_host_audio_ports {
            is_rescan_flag_supported: Some(audio_port_rescan_flag_supported),
            rescan: Some(audio_port_rescan),
        });
}

unsafe extern "C" fn audio_port_rescan_flag_supported(host: *const clap_host, flag: u32) -> bool {
    // SAFETY: The CLAP entry point receives the corresponding live wrapper.
    unsafe {
        HostWrapper::<ClapHost>::handle_observation(host, |wrapper| {
            Ok(wrapper.shared().supports_audio_port_rescan(flag))
        })
    }
    .unwrap_or(false)
}

unsafe extern "C" fn audio_port_rescan(host: *const clap_host, flags: u32) {
    // SAFETY: As above, only the immutable shared wrapper is borrowed. Even
    // a wrong-thread call never touches main-handler storage.
    let _ = unsafe {
        HostWrapper::<ClapHost>::handle_observation(host, |wrapper| {
            wrapper.shared().record_audio_port_rescan(flags);
            Ok(())
        })
    };
}

#[derive(Clone, Copy)]
pub(super) struct ClapHostSurround;

// SAFETY: Both ABI identifiers describe the same host callback table.
unsafe impl Extension for ClapHostSurround {
    const IDENTIFIERS: &[&CStr] = &[CLAP_EXT_SURROUND, CLAP_EXT_SURROUND_COMPAT];
    type ExtensionSide = HostExtensionSide;

    unsafe fn from_raw(_: RawExtension<Self::ExtensionSide>) -> Self {
        Self
    }
}

// SAFETY: The callback borrows the corresponding live shared host wrapper.
unsafe impl ExtensionImplementation<ClapHost> for ClapHostSurround {
    const IMPLEMENTATION: RawExtensionImplementation =
        RawExtensionImplementation::new(&clap_host_surround { changed: Some(surround_changed) });
}

unsafe extern "C" fn surround_changed(host: *const clap_host) {
    // SAFETY: The plug-in supplies its corresponding live host wrapper.
    let _ = unsafe {
        HostWrapper::<ClapHost>::handle_observation(host, |wrapper| {
            wrapper.shared().record_audio_port_change(true, false);
            Ok(())
        })
    };
}

impl ClapNativeHostShared {
    fn supports_audio_port_rescan(&self, flag: u32) -> bool {
        use clack_extensions::thread_check::HostThreadCheckImpl;
        self.control.is_main_thread()
            && flag.is_power_of_two()
            && flag & !AUDIO_PORT_RESCAN.bits() == 0
    }

    fn record_audio_port_rescan(&self, flags: u32) {
        if flags == 0 {
            return;
        }
        if flags & !AUDIO_PORT_RESCAN.bits() != 0 {
            // An unsupported change can invalidate the installed port layout.
            // Reject this owner before any more PCM is published.
            self.services
                .audio_port_revision
                .store(INVALID_AUDIO_PORT_REVISION, Ordering::Release);
            return;
        }
        self.record_audio_port_change(
            flags & STRUCTURAL_AUDIO_PORT_RESCAN.bits() != 0,
            flags & AudioPortRescanFlags::NAMES.bits() != 0,
        );
    }

    fn record_audio_port_change(&self, structural: bool, names: bool) {
        use clack_extensions::thread_check::HostThreadCheckImpl;
        if !self.control.is_main_thread()
            || (structural && self.services.blocks_structural_rescan())
        {
            self.services
                .audio_port_revision
                .store(INVALID_AUDIO_PORT_REVISION, Ordering::Release);
            return;
        }
        // Callbacks announce observations. The serial control owner performs
        // the actual native query after returning from the plug-in.
        if structural {
            advance_audio_port_revision(&self.services.audio_port_revision);
        }
        if names {
            advance_audio_port_revision(&self.services.audio_port_name_revision);
        }
    }
}

fn advance_audio_port_revision(revision: &AtomicU64) {
    let _ = revision.fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
        current.checked_add(1)
    });
}

pub(super) fn audio_port_name_revision(instance: &PluginInstance<ClapHost>) -> u64 {
    instance.access_shared_handler(|host| {
        host.services.audio_port_name_revision.load(Ordering::Acquire)
    })
}
pub(super) fn audio_port_revision(
    instance: &PluginInstance<ClapHost>,
) -> Result<u64, AudioProcessorHostError> {
    instance.access_shared_handler(|host| host.services.audio_port_revision())
}

pub(super) fn scan_audio_port_revision<T>(
    instance: &mut PluginInstance<ClapHost>,
    scan: impl FnOnce(
        &clack_host::prelude::PluginMainThreadHandle<'_>,
    ) -> Result<T, AudioProcessorHostError>,
) -> Result<(u64, T), AudioProcessorHostError> {
    let before = audio_port_revision(instance)?;
    if instance.is_active() {
        return Err(super::invalid_contract(
            "CLAP audio ports require an inactive instance",
        ));
    }
    let observed = scan(&instance.plugin_handle())?;
    if audio_port_revision(instance)? != before {
        return Err(super::invalid_contract(
            "CLAP audio ports changed during the inactive scan",
        ));
    }
    Ok((before, observed))
}

impl<'a> MainThreadHandler<'a> for ClapHostMainThread<'a> {}

impl HostTimerImpl for ClapHostMainThread<'_> {
    fn register_timer(&self, period_ms: u32) -> Result<TimerId, HostError> {
        self.ensure_main()?;
        // Registration can occur before init returns. Resolve the plugin's
        // callback after initialization, on the main thread that dispatches it.
        let mut timers = self.timers.get();
        let slot = timers
            .iter()
            .position(Option::is_none)
            .ok_or(HostError::Message("CLAP timer capacity exhausted"))?;
        let raw = self.next_timer_id.get();
        let next_id = raw
            .checked_add(1)
            .filter(|id| *id != u32::MAX)
            .ok_or(HostError::Message("CLAP timer ID exhausted"))?;
        // CLAP explicitly permits a host to adjust very short periods.
        let period = Duration::from_millis(u64::from(period_ms.max(1)));
        let next = Instant::now()
            .checked_add(period)
            .ok_or(HostError::Message("CLAP timer deadline overflowed"))?;
        let id = TimerId(raw);
        timers[slot] = Some(RegisteredTimer { id, period, next });
        self.timers.set(timers);
        self.next_timer_id.set(next_id);
        Ok(id)
    }

    fn unregister_timer(&self, id: TimerId) -> Result<(), HostError> {
        self.ensure_main()?;
        let mut timers = self.timers.get();
        let slot = timers
            .iter()
            .position(|entry| entry.is_some_and(|entry| entry.id == id))
            .ok_or(HostError::Message("CLAP timer ID is not registered"))?;
        timers[slot] = None;
        self.timers.set(timers);
        Ok(())
    }
}

#[cfg(unix)]
impl clack_extensions::posix_fd::HostPosixFdImpl for ClapHostMainThread<'_> {
    fn register_fd(
        &self,
        fd: std::os::fd::RawFd,
        flags: clack_extensions::posix_fd::FdFlags,
    ) -> Result<(), HostError> {
        self.ensure_main()?;
        if !self.shared.services.posix_fd_available.load(Ordering::Acquire) {
            return Err(HostError::Message(
                "CLAP plugin POSIX FD support is unavailable",
            ));
        }
        self.posix_fds.register(fd, flags)
    }

    fn modify_fd(
        &self,
        fd: std::os::fd::RawFd,
        flags: clack_extensions::posix_fd::FdFlags,
    ) -> Result<(), HostError> {
        self.ensure_main()?;
        self.posix_fds.modify(fd, flags)
    }

    fn unregister_fd(&self, fd: std::os::fd::RawFd) -> Result<(), HostError> {
        self.ensure_main()?;
        self.posix_fds.unregister(fd)
    }
}

/// One bounded real main tick; timer callbacks run after handler borrows end.
/// Timers unregistered by an earlier callback in this batch are not called.
pub(super) fn service_main_tick(
    control: &ClapHostShared,
    instance: &mut PluginInstance<ClapHost>,
) -> Result<(), AudioProcessorHostError> {
    control.service_callbacks(instance)?;
    if instance.access_handler(|handler| handler.has_timers()) {
        let timer = {
            let handle = instance.plugin_handle();
            handle
                .get_extension::<PluginTimer>()
                .filter(|timer| timer.has_callback(&handle))
        }
        .ok_or_else(|| AudioProcessorHostError::WorkerFailed {
            operation: "CLAP main timer service",
            detail: "plugin registered a timer without a usable clap.timer-support callback"
                .to_owned(),
        })?;
        let due = instance.access_handler(|handler| handler.due_timers(Instant::now())).map_err(
            |error| AudioProcessorHostError::WorkerFailed {
                operation: "CLAP main timer service",
                detail: error.to_string(),
            },
        )?;
        for id in due.into_iter().flatten() {
            // A callback may unregister another due timer. Recheck the slot
            // before borrowing the plugin handle and dispatching each timer.
            if instance.access_handler(|handler| handler.contains_timer(id)) {
                timer.on_timer(&instance.plugin_handle(), id);
            }
        }
    }
    #[cfg(unix)]
    service_posix_fds(instance)?;
    audio_port_revision(instance)?;
    Ok(())
}

#[cfg(unix)]
fn service_posix_fds(
    instance: &mut PluginInstance<ClapHost>,
) -> Result<(), AudioProcessorHostError> {
    use clack_extensions::posix_fd::PluginPosixFd;
    if !instance.access_handler(|handler| handler.posix_fds.has_registrations()) {
        return Ok(());
    }
    let extension = instance.plugin_handle().get_extension::<PluginPosixFd>().ok_or_else(|| {
        AudioProcessorHostError::WorkerFailed {
            operation: "CLAP main POSIX FD service",
            detail: "plugin registered a descriptor without clap.posix-fd-support".to_owned(),
        }
    })?;
    let ready = instance.access_handler(|handler| handler.posix_fds.ready()).map_err(|error| {
        AudioProcessorHostError::WorkerFailed {
            operation: "CLAP main POSIX FD service",
            detail: error.to_string(),
        }
    })?;
    for value in ready.into_iter().flatten() {
        // An earlier callback can modify, unregister or replace this same fd.
        // Recheck its token after every native entry, outside handler borrows.
        if !instance.access_handler(|handler| handler.posix_fds.contains(value.registration)) {
            continue;
        }
        extension.on_fd(
            &instance.plugin_handle(),
            value.registration.fd,
            value.flags,
        );
    }
    Ok(())
}

/// Service a plugin's actual request during cold, unexposed construction.
pub(super) fn flush_cold_parameter_notifications(
    instance: &mut PluginInstance<ClapHost>,
    output: &mut super::clap_output_events::ClapOutputEvents,
) -> Result<Option<u64>, AudioProcessorHostError> {
    use super::clap_output_events::ClapOutputOrigin;
    use clack_extensions::params::PluginParams;
    use clack_host::events::io::InputEvents;
    let requested = instance
        .access_shared_handler(|host| host.services.flush_requested.swap(false, Ordering::AcqRel));
    if !requested {
        return Ok(None);
    }
    let mut handle = instance
        .inactive_plugin_handle()
        .ok_or(AudioProcessorHostError::NativeParameterSourceUnavailable)?;
    let extension = handle
        .get_extension::<PluginParams>()
        .filter(|extension| extension.supports_flush(&handle))
        .ok_or(AudioProcessorHostError::NativeParameterSourceUnavailable)?;
    {
        let mut writer = output
            .writer(ClapOutputOrigin::InactiveFlush)
            .map_err(|_| AudioProcessorHostError::NativeParameterSourceUnavailable)?;
        extension.flush(&mut handle, &InputEvents::empty(), &mut writer.as_output());
    }
    output.finish_cold_parameter_flush()
}

impl HostParamsImplShared for ClapNativeHostShared {
    fn request_flush(&self) {
        use clack_extensions::thread_check::HostThreadCheckImpl;
        if self.control.is_audio_thread() {
            self.control.parameter_source.refuse(ClapParameterSourceFailure::WrongThread);
            return;
        }
        // One scheduling intent, not an author event or a request to create PCM.
        // The same exclusive DSP role claims it before process or idle flush.
        self.services.flush_requested.store(true, Ordering::Release);
    }
}

impl clack_extensions::note_ports::HostNotePortsRawImpl for ClapNativeHostShared {
    fn supported_dialects_raw(&self) -> u32 {
        use clack_extensions::thread_check::HostThreadCheckImpl;
        if !self.control.is_main_thread() {
            self.services
                .note_ports
                .fail(super::clap_note_input_contract::NotePortFailure::WrongThread);
            return 0;
        }
        self.control.note_dialects
    }

    fn rescan_raw(&self, flags: u32) {
        use clack_extensions::thread_check::HostThreadCheckImpl;
        self.services.note_ports.record(
            flags,
            self.control.is_main_thread(),
            self.control.note_dialects != 0,
            self.services.activating.load(Ordering::Acquire)
                || (self.services.active.load(Ordering::Acquire)
                    && !self.services.deactivating.load(Ordering::Acquire)),
        );
    }
}

impl ClapHostMainThread<'_> {
    fn record_parameter_control(&self, kind: ClapParameterControlKind) {
        if self.ensure_main().is_err() {
            self.shared
                .control
                .parameter_source
                .refuse(ClapParameterSourceFailure::WrongThread);
            return;
        }
        self.parameter_controls.record(kind);
    }
}
impl HostParamsImplMainThread for ClapHostMainThread<'_> {
    fn rescan(&self, flags: ParamRescanFlags) {
        let raw = flags.bits();
        if self.ensure_main().is_err() {
            self.shared
                .control
                .parameter_source
                .refuse(ClapParameterSourceFailure::WrongThread);
            return;
        }
        if raw & !ParamRescanFlags::all().bits() != 0 {
            self.shared
                .control
                .parameter_source
                .refuse(ClapParameterSourceFailure::UnknownFlags);
        }
        if raw & ParamRescanFlags::ALL.bits() != 0
            && self.shared.services.blocks_structural_rescan()
        {
            self.shared
                .control
                .parameter_source
                .refuse(ClapParameterSourceFailure::ActiveRescanAll);
        }
        // Retain ALL and unknown evidence too. The exact raw callback cannot be
        // acknowledged as complete by merely filtering its unsupported flags.
        self.record_parameter_control(ClapParameterControlKind::Rescan { flags: raw });
    }
    fn clear(&self, id: clack_host::prelude::ClapId, flags: ParamClearFlags) {
        if self.ensure_main().is_err() {
            self.shared
                .control
                .parameter_source
                .refuse(ClapParameterSourceFailure::WrongThread);
            return;
        }
        let raw = flags.bits();
        if raw & !ParamClearFlags::all().bits() != 0 {
            self.shared
                .control
                .parameter_source
                .refuse(ClapParameterSourceFailure::UnknownFlags);
        }
        // A removed/reused native ID is explicitly legal; do not require it to
        // be in the new parameter descriptor list before retaining its clear.
        self.record_parameter_control(ClapParameterControlKind::Clear {
            parameter: id.get(),
            flags: raw,
        });
    }
}
impl HostStateImpl for ClapHostMainThread<'_> {
    fn mark_dirty(&self) {
        self.record_parameter_control(ClapParameterControlKind::StateDirty);
    }
}

#[cfg(test)]
mod parameter_rescan_tests {
    use super::*;

    #[test]
    fn structural_parameter_rescan_accepts_deactivation_callback() {
        for (deactivating, should_refuse) in [(false, true), (true, false)] {
            let host = ClapHostShared::new().with_native_logs().unwrap();
            let main = ClapHostMainThread::new(&host);
            host.services.active.store(true, Ordering::Release);
            host.services.deactivating.store(deactivating, Ordering::Release);
            main.rescan(ParamRescanFlags::ALL);
            let source = host.control.parameter_source.snapshot();
            assert_eq!(source.incomplete != 0, should_refuse);
            assert_eq!(source.pending_controls, 1);
        }
    }
}

#[cfg(test)]
mod audio_port_rescan_tests {
    use super::*;

    #[test]
    fn inactive_structural_notification_joins_current_work_without_requesting_restart() {
        let host = ClapHostShared::new().with_native_logs().unwrap();
        let list = AudioPortRescanFlags::LIST.bits();
        let channel_count = AudioPortRescanFlags::CHANNEL_COUNT.bits();
        let port_type = AudioPortRescanFlags::PORT_TYPE.bits();
        let names = AudioPortRescanFlags::NAMES.bits();
        let flags = AudioPortRescanFlags::FLAGS.bits();
        let in_place_pair = AudioPortRescanFlags::IN_PLACE_PAIR.bits();
        for flag in [list, channel_count, port_type, names, flags, in_place_pair] {
            assert!(host.supports_audio_port_rescan(flag));
        }
        assert!(!host.supports_audio_port_rescan(list | names));
        assert!(!host.supports_audio_port_rescan(0));
        host.record_audio_port_rescan(0);
        assert_eq!(host.services.audio_port_revision.load(Ordering::Acquire), 0);
        host.record_audio_port_rescan(list | channel_count);
        assert_eq!(host.services.audio_port_revision.load(Ordering::Acquire), 1);
        host.record_audio_port_rescan(flags | in_place_pair);
        assert_eq!(host.services.audio_port_revision.load(Ordering::Acquire), 2);
        assert!(!host.control.restart_requested());
    }

    #[test]
    fn unsupported_rescan_bits_invalidate_even_an_inactive_owner() {
        let unknown = 1 << 31;
        for flags in [unknown, AudioPortRescanFlags::LIST.bits() | unknown] {
            let host = ClapHostShared::new().with_native_logs().unwrap();
            assert!(!host.supports_audio_port_rescan(flags));
            host.record_audio_port_rescan(flags);
            host.record_audio_port_rescan(AudioPortRescanFlags::LIST.bits());
            assert!(host.services.audio_port_revision().is_err());
        }
    }

    #[test]
    fn active_or_wrong_thread_structural_notification_invalidates_until_retirement() {
        let flags = AudioPortRescanFlags::FLAGS.bits();
        let in_place_pair = AudioPortRescanFlags::IN_PLACE_PAIR.bits();
        let active = ClapHostShared::new().with_native_logs().unwrap();
        active.services.active.store(true, Ordering::Release);
        active.record_audio_port_rescan(flags);
        active.services.active.store(false, Ordering::Release);
        active.record_audio_port_rescan(flags);
        assert_eq!(
            active.services.audio_port_revision.load(Ordering::Acquire),
            INVALID_AUDIO_PORT_REVISION,
        );

        let wrong_thread = ClapHostShared::new().with_native_logs().unwrap();
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    assert!(!wrong_thread.supports_audio_port_rescan(in_place_pair));
                    wrong_thread.record_audio_port_rescan(in_place_pair);
                })
                .join()
                .unwrap()
        });
        assert_eq!(
            wrong_thread.services.audio_port_revision.load(Ordering::Acquire),
            INVALID_AUDIO_PORT_REVISION,
        );
    }
}
