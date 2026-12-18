//! Payload-free notification that a worker's result is available to poll.

use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(not(windows))]
use std::sync::{Condvar, Mutex};
use std::time::Duration;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct WorkRevision(u64);

/// Multiple producers can wake one consumer across result channels.
/// Publish only after the corresponding state or result is visible.
#[derive(Debug, Default)]
pub struct WorkRevisionSignal {
    revision: AtomicU64,
    #[cfg(not(windows))]
    gate: Mutex<()>,
    #[cfg(not(windows))]
    changed: Condvar,
}

impl WorkRevisionSignal {
    pub fn revision(&self) -> WorkRevision {
        WorkRevision(self.revision.load(Ordering::Acquire))
    }

    pub fn publish(&self) -> WorkRevision {
        #[cfg(not(windows))]
        let gate = self.gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = self
            .revision
            .fetch_update(Ordering::Release, Ordering::Relaxed, |value| {
                value.checked_add(1)
            })
            .unwrap_or_else(|saturated| saturated);
        #[cfg(windows)]
        // SAFETY: The atomic address stays live throughout the call. The
        // operating system uses the address only as the wake key.
        unsafe {
            windows_sys::Win32::System::Threading::WakeByAddressAll(self.revision.as_ptr().cast());
        }
        #[cfg(not(windows))]
        {
            drop(gate);
            self.changed.notify_all();
        }
        WorkRevision(previous.saturating_add(1))
    }

    /// Wait once for progress. The returned revision may be unchanged when
    /// the wait times out or the platform wakes spuriously.
    pub fn wait_for_change(&self, observed: WorkRevision, timeout: Duration) -> WorkRevision {
        #[cfg(windows)]
        if self.revision() == observed {
            let timeout_ms =
                timeout.as_nanos().div_ceil(1_000_000).min(u128::from(u32::MAX - 1)) as u32;
            // SAFETY: Both pointers remain valid for the call and reference
            // eight-byte values. The OS compares the live atomic against the
            // observed value before sleeping, including a publish at entry.
            unsafe {
                let _ = windows_sys::Win32::System::Threading::WaitOnAddress(
                    self.revision.as_ptr().cast(),
                    (&observed.0 as *const u64).cast(),
                    std::mem::size_of::<u64>(),
                    timeout_ms,
                );
            }
        }
        #[cfg(not(windows))]
        {
            let gate = self.gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let _wait = self
                .changed
                .wait_timeout_while(gate, timeout, |_| self.revision() == observed)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        self.revision()
    }
}
