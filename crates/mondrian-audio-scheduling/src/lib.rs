//! Narrow native scheduling ownership for actual audio producer and DSP threads.
//!
//! The existing render mode selects whether a caller requests this native role.
//! Offline work does not register. UI/main/reader threads do not acquire it.
//! Windows scopes own an MMCSS registration. Linux/macOS scopes explicitly
//! observe inherited POSIX scheduling without requesting a priority boost.
//! Neither policy proves a callback deadline or physical device delivery.

use std::cell::Cell;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Dedicated physical execution responsibility requesting native scheduling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RealtimeAudioThreadRole {
    /// Sole queued PCM producer, separate from the physical device callback.
    PlaybackProducer,
    /// Borrowed exclusive native DSP role, separate from main/editor/reader.
    NativeDsp,
}

/// Requested task category for this physical responsibility.
/// Actual scheduling is reported separately by [`NativeAudioThreadScheduling`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RealtimeAudioTask {
    /// MMCSS Audio task for the queued PCM producer.
    Audio,
    /// MMCSS Pro Audio task for the dedicated native DSP executor.
    ProAudio,
}

/// Actual native policy, without treating ordinary scheduling as a priority boost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeAudioThreadScheduling {
    /// Windows accepted this exact MMCSS task registration and relative priority.
    WindowsMmcss {
        /// Index returned by AvSetMmThreadCharacteristicsW.
        task_index: u32,
        /// Priority accepted by AvSetMmThreadPriority within the task.
        relative_priority: i32,
    },
    /// The dedicated Linux/macOS executor retains its inherited POSIX policy.
    /// No FIFO/RR promotion, QoS override, RTKit grant or latency claim is implied.
    PosixInherited {
        /// Actual policy returned by pthread_getschedparam.
        policy: i32,
        /// Actual sched_priority returned with that policy.
        priority: i32,
    },
}

/// Native scope facts on the actual executing OS thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RealtimeAudioThreadEvidence {
    role: RealtimeAudioThreadRole,
    task: RealtimeAudioTask,
    native_thread_id: u32,
    scheduling: NativeAudioThreadScheduling,
}

impl RealtimeAudioThreadEvidence {
    /// Physical responsibility that requested this scheduling registration.
    pub const fn role(self) -> RealtimeAudioThreadRole {
        self.role
    }
    /// Requested task category; inspect scheduling() for the actual native policy.
    pub const fn task(self) -> RealtimeAudioTask {
        self.task
    }
    /// OS thread identity: Windows thread ID, Linux TID or borrowed Darwin Mach port.
    pub const fn native_thread_id(self) -> u32 {
        self.native_thread_id
    }
    /// Actual native policy admitted on this physical executor.
    pub const fn scheduling(self) -> NativeAudioThreadScheduling {
        self.scheduling
    }
    /// Windows MMCSS index; inherited POSIX scheduling has no such registration.
    pub const fn task_index(self) -> Option<u32> {
        match self.scheduling {
            NativeAudioThreadScheduling::WindowsMmcss { task_index, .. } => Some(task_index),
            NativeAudioThreadScheduling::PosixInherited { .. } => None,
        }
    }
    /// Windows task-relative priority, never a synthesized POSIX priority boost.
    pub const fn relative_priority(self) -> Option<i32> {
        match self.scheduling {
            NativeAudioThreadScheduling::WindowsMmcss { relative_priority, .. } => {
                Some(relative_priority)
            }
            NativeAudioThreadScheduling::PosixInherited { .. } => None,
        }
    }
}

/// Confirmed same-thread scope exit: Windows revert or unchanged POSIX policy.
///
/// A POSIX scope verifies the inherited policy again rather than pretending it
/// reverted a registration. Neither exit proves a callback deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RealtimeAudioThreadExitEvidence {
    registration: RealtimeAudioThreadEvidence,
}

impl RealtimeAudioThreadExitEvidence {
    /// Exact entry registration whose same-thread native revert succeeded.
    pub const fn registration(self) -> RealtimeAudioThreadEvidence {
        self.registration
    }
}

/// Exact native-role admission, ownership or restoration refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AudioThreadSchedulingError {
    /// This adapter has no qualified native implementation for this platform.
    #[error("native audio scheduling is unavailable on this platform")]
    UnsupportedPlatform,
    /// One physical thread already holds a role from this adapter.
    #[error("native audio scheduling roles cannot nest on one thread")]
    RoleAlreadyActive,
    /// A previous unconfirmed restore prohibits another role on this thread.
    #[error("native audio scheduling state is unconfirmed after a restore failure")]
    PreviousRestoreUnconfirmed,
    /// Native task admission failed before DSP/PCM work was allowed.
    #[error("native audio scheduling admission failed with native error {code}")]
    RegistrationRefused {
        /// Exact Windows GetLastError or POSIX function error result.
        code: u32,
    },
    /// Priority admission failed; the newly registered task was reverted.
    #[error("native audio task priority failed with Windows error {code}")]
    PriorityRefused {
        /// Exact failing priority-call GetLastError result.
        code: u32,
    },
    /// Priority failed and cleanup could not confirm ordinary scheduling.
    #[error("native audio task priority failed with Windows error {priority_code}; restore failed with {restore_code}")]
    PriorityAndRestoreRefused {
        /// Original failing priority-call GetLastError result.
        priority_code: u32,
        /// Exact failing cleanup-call GetLastError result.
        restore_code: u32,
    },
    /// Exit could not confirm that this thread returned to ordinary scheduling.
    #[error("native audio scheduling exit failed with native error {code}")]
    RestoreRefused {
        /// Exact Windows revert or POSIX observation error result.
        code: u32,
    },
    /// The platform could not provide a nonzero identity for the current OS thread.
    #[error("native audio scheduling thread identity is unavailable")]
    ThreadIdentityUnavailable,
    /// Another native participant changed a borrowed POSIX policy during this scope.
    #[error("inherited audio scheduling changed from policy {expected_policy}/priority {expected_priority} to policy {actual_policy}/priority {actual_priority}")]
    InheritedPolicyChanged {
        /// Policy observed at entry.
        expected_policy: i32,
        /// Priority observed at entry.
        expected_priority: i32,
        /// Policy observed at exit.
        actual_policy: i32,
        /// Priority observed at exit.
        actual_priority: i32,
    },
    /// Ownership does not match the thread performing native restoration.
    #[error("native audio task belongs to thread {owner}, current thread is {current}")]
    WrongThread {
        /// Physical OS thread that actually registered the task.
        owner: u32,
        /// Physical OS thread attempting restoration.
        current: u32,
    },
}

/// Process-local fallback-exit facts; unrelated to author or playback authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioSchedulingExitDiagnostics {
    /// Guards dropped without an explicit finish call.
    pub implicit_exits: u64,
    /// Actual native restore attempts that returned failure.
    pub restore_failures: u64,
}

static IMPLICIT_EXITS: AtomicU64 = AtomicU64::new(0);
static RESTORE_FAILURES: AtomicU64 = AtomicU64::new(0);

/// Read bounded native-role fallback diagnostics without allocating or locking.
pub fn audio_scheduling_exit_diagnostics() -> AudioSchedulingExitDiagnostics {
    AudioSchedulingExitDiagnostics {
        implicit_exits: IMPLICIT_EXITS.load(Ordering::Acquire),
        restore_failures: RESTORE_FAILURES.load(Ordering::Acquire),
    }
}

#[derive(Clone, Copy, Default)]
struct ThreadRoleState {
    active: bool,
    restore_unconfirmed: bool,
}
thread_local! {
    static THREAD_ROLE: Cell<ThreadRoleState> = const { Cell::new(ThreadRoleState {
        active: false, restore_unconfirmed: false,
    }) };
}

trait Backend {
    type Registration: Copy;
    fn current_thread(&self) -> Result<u32, AudioThreadSchedulingError>;
    fn register(&self, task: RealtimeAudioTask) -> Result<Self::Registration, u32>;
    fn priority(
        &self,
        registration: Self::Registration,
        priority: i32,
    ) -> Result<NativeAudioThreadScheduling, u32>;
    fn revert(&self, registration: Self::Registration) -> Result<(), AudioThreadSchedulingError>;
}

struct NativeBackend;

struct Lease<B: Backend> {
    backend: B,
    registration: Option<B::Registration>,
    evidence: RealtimeAudioThreadEvidence,
    explicit_exit: bool,
    _same_thread: PhantomData<Rc<()>>,
}

impl<B: Backend> Lease<B> {
    fn enter(
        backend: B,
        role: RealtimeAudioThreadRole,
    ) -> Result<Self, AudioThreadSchedulingError> {
        let owner = backend.current_thread()?;
        THREAD_ROLE.with(|state| {
            let current = state.get();
            if current.restore_unconfirmed {
                return Err(AudioThreadSchedulingError::PreviousRestoreUnconfirmed);
            }
            if current.active {
                return Err(AudioThreadSchedulingError::RoleAlreadyActive);
            }
            Ok(())
        })?;
        let (task, priority) = match role {
            RealtimeAudioThreadRole::PlaybackProducer => (RealtimeAudioTask::Audio, 0),
            RealtimeAudioThreadRole::NativeDsp => (RealtimeAudioTask::ProAudio, 1),
        };
        let registration = backend
            .register(task)
            .map_err(|code| AudioThreadSchedulingError::RegistrationRefused { code })?;
        let scheduling = match backend.priority(registration, priority) {
            Ok(scheduling) => scheduling,
            Err(priority_code) => {
                return match backend.revert(registration) {
                    Ok(()) => {
                        Err(AudioThreadSchedulingError::PriorityRefused { code: priority_code })
                    }
                    Err(error) => {
                        THREAD_ROLE.with(|state| {
                            state.set(ThreadRoleState { active: false, restore_unconfirmed: true })
                        });
                        RESTORE_FAILURES.fetch_add(1, Ordering::AcqRel);
                        match error {
                            AudioThreadSchedulingError::RestoreRefused { code: restore_code } => {
                                Err(AudioThreadSchedulingError::PriorityAndRestoreRefused {
                                    priority_code,
                                    restore_code,
                                })
                            }
                            error => Err(error),
                        }
                    }
                };
            }
        };
        THREAD_ROLE
            .with(|state| state.set(ThreadRoleState { active: true, restore_unconfirmed: false }));
        Ok(Self {
            backend,
            registration: Some(registration),
            evidence: RealtimeAudioThreadEvidence {
                role,
                task,
                native_thread_id: owner,
                scheduling,
            },
            explicit_exit: false,
            _same_thread: PhantomData,
        })
    }

    fn finish(mut self) -> Result<RealtimeAudioThreadExitEvidence, AudioThreadSchedulingError> {
        self.explicit_exit = true;
        self.restore()?;
        Ok(RealtimeAudioThreadExitEvidence { registration: self.evidence })
    }

    fn restore(&mut self) -> Result<(), AudioThreadSchedulingError> {
        let Some(registration) = self.registration else {
            return Ok(());
        };
        let current = self.backend.current_thread()?;
        if current != self.evidence.native_thread_id {
            return Err(AudioThreadSchedulingError::WrongThread {
                owner: self.evidence.native_thread_id,
                current,
            });
        }
        if let Err(error) = self.backend.revert(registration) {
            THREAD_ROLE.with(|state| {
                state.set(ThreadRoleState { active: true, restore_unconfirmed: true })
            });
            RESTORE_FAILURES.fetch_add(1, Ordering::AcqRel);
            return Err(error);
        }
        self.registration = None;
        THREAD_ROLE.with(|state| {
            // An earlier failed attempt remains explicit unconfirmed admission,
            // even if Drop's single bounded cleanup attempt succeeds later.
            let restore_unconfirmed = state.get().restore_unconfirmed;
            state.set(ThreadRoleState { active: false, restore_unconfirmed });
        });
        Ok(())
    }
}

impl<B: Backend> Drop for Lease<B> {
    fn drop(&mut self) {
        if self.registration.is_none() {
            return;
        }
        if !self.explicit_exit {
            IMPLICIT_EXITS.fetch_add(1, Ordering::AcqRel);
        }
        let _ = self.restore();
    }
}

/// Same-thread native scheduling scope for one actual producer or DSP executor.
///
/// Acquire before readiness/first processing, explicitly finish after the role
/// stops, and consume its Result before declaring scheduling exit complete.
/// Windows owns/reverts MMCSS; Linux/macOS borrow and recheck inherited policy.
/// POSIX admission is deliberately not a realtime priority registration.
/// Drop performs one bounded fallback exit and exposes failures in diagnostics.
/// A failed explicit exit poisons
/// further admission on that physical thread. No per-callback allocation is added.
///
/// The lease cannot move to another thread or be shared across threads:
/// ```compile_fail
/// use mondrian_audio_scheduling::RealtimeAudioThreadLease;
/// fn require_send<T: Send>(_: T) {}
/// fn invalid(lease: RealtimeAudioThreadLease) { require_send(lease); }
/// ```
/// ```compile_fail
/// use mondrian_audio_scheduling::RealtimeAudioThreadLease;
/// fn require_sync<T: Sync>() {}
/// fn invalid() { require_sync::<RealtimeAudioThreadLease>(); }
/// ```
pub struct RealtimeAudioThreadLease {
    inner: Lease<NativeBackend>,
}

impl RealtimeAudioThreadLease {
    /// Request native scheduling on this dedicated physical realtime executor.
    /// Offline and UI/main/reader callers must not request this role.
    pub fn enter(role: RealtimeAudioThreadRole) -> Result<Self, AudioThreadSchedulingError> {
        Ok(Self { inner: Lease::enter(NativeBackend, role)? })
    }
    /// Successful native entry facts, not a performance or device-ready result.
    pub const fn evidence(&self) -> RealtimeAudioThreadEvidence {
        self.inner.evidence
    }
    /// Explicitly restore ordinary scheduling on the same physical thread.
    pub fn finish(self) -> Result<RealtimeAudioThreadExitEvidence, AudioThreadSchedulingError> {
        self.inner.finish()
    }
    /// Inline guard layout; do not double-charge it inside an accounted stack.
    pub const fn inline_layout() -> std::alloc::Layout {
        std::alloc::Layout::new::<Self>()
    }
}

#[cfg(test)]
mod tests;

#[cfg(target_os = "windows")]
#[derive(Clone, Copy)]
struct WindowsRegistration {
    handle: usize,
    index: u32,
}

#[cfg(target_os = "windows")]
impl Backend for NativeBackend {
    type Registration = WindowsRegistration;
    fn current_thread(&self) -> Result<u32, AudioThreadSchedulingError> {
        // SAFETY: this Windows primitive queries only the calling OS thread.
        Ok(unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() })
    }
    fn register(&self, task: RealtimeAudioTask) -> Result<Self::Registration, u32> {
        let name = match task {
            RealtimeAudioTask::Audio => windows_sys::w!("Audio"),
            RealtimeAudioTask::ProAudio => windows_sys::w!("Pro Audio"),
        };
        let mut index = 0;
        // SAFETY: static UTF16 task is NUL-terminated, index is live unique output.
        let handle = unsafe {
            windows_sys::Win32::System::Threading::AvSetMmThreadCharacteristicsW(name, &mut index)
        };
        if handle.is_null() {
            // SAFETY: capture this call's error immediately on the same thread.
            Err(unsafe { windows_sys::Win32::Foundation::GetLastError() })
        } else {
            Ok(WindowsRegistration { handle: handle as usize, index })
        }
    }
    fn priority(
        &self,
        registration: Self::Registration,
        priority: i32,
    ) -> Result<NativeAudioThreadScheduling, u32> {
        // SAFETY: registration is a live handle from this same Backend/thread.
        let accepted = unsafe {
            windows_sys::Win32::System::Threading::AvSetMmThreadPriority(
                registration.handle as windows_sys::Win32::Foundation::HANDLE,
                priority,
            )
        };
        if accepted == 0 {
            // SAFETY: capture the priority call's immediate thread-local error.
            Err(unsafe { windows_sys::Win32::Foundation::GetLastError() })
        } else {
            Ok(NativeAudioThreadScheduling::WindowsMmcss {
                task_index: registration.index,
                relative_priority: priority,
            })
        }
    }
    fn revert(&self, registration: Self::Registration) -> Result<(), AudioThreadSchedulingError> {
        // SAFETY: Lease checks current physical owner before every restoration.
        let accepted = unsafe {
            windows_sys::Win32::System::Threading::AvRevertMmThreadCharacteristics(
                registration.handle as windows_sys::Win32::Foundation::HANDLE,
            )
        };
        if accepted == 0 {
            // SAFETY: capture the revert call's immediate thread-local error.
            Err(AudioThreadSchedulingError::RestoreRefused {
                code: unsafe { windows_sys::Win32::Foundation::GetLastError() },
            })
        } else {
            Ok(())
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Clone, Copy, PartialEq, Eq)]
struct PosixScheduling {
    policy: i32,
    priority: i32,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl PosixScheduling {
    fn observe() -> Result<Self, u32> {
        let mut policy = 0;
        // SAFETY: sched_param is a C POD; pthread_getschedparam writes the two
        // unique local outputs synchronously for the live calling pthread.
        let mut parameter: libc::sched_param = unsafe { std::mem::zeroed() };
        let error = unsafe {
            libc::pthread_getschedparam(libc::pthread_self(), &mut policy, &mut parameter)
        };
        if error != 0 {
            // POSIX returns its error number directly; errno may be unrelated.
            return Err(u32::from_ne_bytes(error.to_ne_bytes()));
        }
        Ok(Self { policy, priority: parameter.sched_priority })
    }

    fn confirm(self, actual: Self) -> Result<(), AudioThreadSchedulingError> {
        if self != actual {
            return Err(AudioThreadSchedulingError::InheritedPolicyChanged {
                expected_policy: self.policy,
                expected_priority: self.priority,
                actual_policy: actual.policy,
                actual_priority: actual.priority,
            });
        }
        Ok(())
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Backend for NativeBackend {
    type Registration = PosixScheduling;

    fn current_thread(&self) -> Result<u32, AudioThreadSchedulingError> {
        #[cfg(target_os = "linux")]
        // SAFETY: SYS_gettid observes this calling OS thread and returns a
        // positive pid_t, representable by u32. The direct syscall avoids
        // imposing the glibc 2.30 wrapper's otherwise unnecessary ABI floor.
        let identity = unsafe { libc::syscall(libc::SYS_gettid) } as u32;
        #[cfg(target_os = "macos")]
        // SAFETY: pthread_self is live for this call. pthread_mach_thread_np
        // returns its borrowed port name; no send right is created/deallocated.
        let identity = unsafe { libc::pthread_mach_thread_np(libc::pthread_self()) };
        if identity == 0 {
            return Err(AudioThreadSchedulingError::ThreadIdentityUnavailable);
        }
        Ok(identity)
    }

    fn register(&self, _task: RealtimeAudioTask) -> Result<Self::Registration, u32> {
        PosixScheduling::observe()
    }

    fn priority(
        &self,
        inherited: Self::Registration,
        _priority: i32,
    ) -> Result<NativeAudioThreadScheduling, u32> {
        // Plugin realtime/offline algorithm mode does not authorize an OS
        // priority change. Preserve the executor's actual inherited policy;
        // future RTKit/QoS/workgroup integration belongs at this same boundary.
        Ok(NativeAudioThreadScheduling::PosixInherited {
            policy: inherited.policy,
            priority: inherited.priority,
        })
    }

    fn revert(&self, inherited: Self::Registration) -> Result<(), AudioThreadSchedulingError> {
        let actual = PosixScheduling::observe()
            .map_err(|code| AudioThreadSchedulingError::RestoreRefused { code })?;
        inherited.confirm(actual)
    }
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
impl Backend for NativeBackend {
    type Registration = usize;
    fn current_thread(&self) -> Result<u32, AudioThreadSchedulingError> {
        Err(AudioThreadSchedulingError::UnsupportedPlatform)
    }
    fn register(&self, _task: RealtimeAudioTask) -> Result<Self::Registration, u32> {
        Err(0)
    }
    fn priority(
        &self,
        _registration: Self::Registration,
        _priority: i32,
    ) -> Result<NativeAudioThreadScheduling, u32> {
        Err(0)
    }
    fn revert(&self, _registration: Self::Registration) -> Result<(), AudioThreadSchedulingError> {
        Err(AudioThreadSchedulingError::UnsupportedPlatform)
    }
}
