//! Common shutdown ABI for the two Windows reference bridges. The vendor
//! adapter decides when its executable mapping can safely be released.
use crate::{ReferenceOutputProviderShutdownFailure, ReferenceOutputSessionShutdownReceipt};
use std::mem::ManuallyDrop;
use std::sync::Arc;

#[repr(C)]
pub(super) struct NativeShutdown {
    requested: u32,
    stopped: u32,
    pub(super) worker_joined: u32,
    pub(super) released: u32,
    outstanding_frames: u64,
    pub(super) outstanding_resources: u64,
    error: [u8; 512],
}

impl NativeShutdown {
    fn pending() -> Self {
        Self {
            requested: 0,
            stopped: 0,
            worker_joined: 0,
            released: 0,
            outstanding_frames: 0,
            outstanding_resources: 0,
            error: [0; 512],
        }
    }

    /// Keep native lifetime decisions independent of journal I/O and of the
    /// other device. An unwritten or malformed flag cannot prove closure.
    pub(super) fn consume<T>(
        runtime: &Arc<T>,
        receipt: &mut ReferenceOutputSessionShutdownReceipt,
        operation: &'static str,
        can_unload: fn(&Self) -> bool,
        close: impl FnOnce(&mut Self) -> i32,
    ) {
        let mut facts = Self::pending();
        let result = close(&mut facts);
        if !can_unload(&facts) {
            std::mem::forget(Arc::clone(runtime));
        }
        receipt.session_present = true;
        receipt.shutdown_request_completed &= facts.requested == 1;
        receipt.playback_stopped &= facts.stopped == 1;
        receipt.callback_execution_terminated &= facts.worker_joined == 1;
        receipt.device_released &= facts.released == 1;
        receipt.outstanding_frames =
            receipt.outstanding_frames.saturating_add(facts.outstanding_frames);
        receipt.outstanding_resources = receipt
            .outstanding_resources
            .saturating_add(facts.outstanding_resources.max(u64::from(result != 0)));
        if result != 0 || facts.error[0] != 0 {
            let end = facts.error.iter().position(|&byte| byte == 0).unwrap_or(facts.error.len());
            receipt.provider_failure.get_or_insert_with(|| {
                ReferenceOutputProviderShutdownFailure::new(
                    operation,
                    String::from_utf8_lossy(&facts.error[..end]),
                )
            });
        }
    }

    /// Spawn failure or incomplete native closure must retain the DLL. Move
    /// the lease itself to the reaper, never a pointer to a boxed Rust owner.
    pub(super) fn reap<T: Send + Sync + 'static>(
        name: &'static str,
        runtime: &Arc<T>,
        can_unload: fn(&Self) -> bool,
        close: impl FnOnce(&T, &mut Self) + Send + 'static,
    ) -> std::io::Result<std::thread::JoinHandle<()>> {
        let lease = ManuallyDrop::new(Arc::clone(runtime));
        std::thread::Builder::new().name(name.to_owned()).spawn(move || {
            let mut facts = Self::pending();
            close(&lease, &mut facts);
            if can_unload(&facts) {
                drop(ManuallyDrop::into_inner(lease));
            }
        })
    }
}

pub(super) fn finish_journal(
    receipt: &mut ReferenceOutputSessionShutdownReceipt,
    journal: &std::fs::File,
    digest: &crate::ancillary_journal::NativeJournalDigest,
    path: &std::path::Path,
    binding: Option<&crate::NativeAncillaryJournalBinding>,
) {
    let published = journal.sync_all().and_then(|()| {
        if receipt.all_resources_released()
            && let Some(binding) = binding
        {
            let sha256 = digest.finish(journal.metadata()?.len(), true)?;
            binding
                .inventory
                .publish(
                    binding.phase_id.clone(),
                    crate::NativeAncillaryJournalReceipt { path: path.to_owned(), sha256 },
                )
                .map_err(std::io::Error::other)?;
        }
        Ok(())
    });
    if let Err(error) = published {
        receipt.provider_failure.get_or_insert_with(|| {
            ReferenceOutputProviderShutdownFailure::new("wire-journal", error.to_string())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn joined(facts: &NativeShutdown) -> bool {
        facts.worker_joined == 1
    }

    fn closed(facts: &mut NativeShutdown) -> i32 {
        facts.requested = 1;
        facts.stopped = 1;
        facts.released = 1;
        facts.worker_joined = 1;
        0
    }

    #[test]
    fn capture_cannot_mask_output_failure_or_lose_unresolved_frames() {
        let lease = Arc::new(());
        let mut receipt = ReferenceOutputSessionShutdownReceipt::never_opened();
        NativeShutdown::consume(&lease, &mut receipt, "output", joined, |facts| {
            closed(facts);
            facts.outstanding_frames = 2;
            facts.error[..3].copy_from_slice(b"DMA");
            -1
        });
        NativeShutdown::consume(&lease, &mut receipt, "capture", joined, |facts| {
            closed(facts);
            facts.outstanding_frames = 3;
            facts.outstanding_resources = 2;
            facts.released = 3;
            -1
        });
        assert_eq!(receipt.outstanding_frames, 5);
        assert_eq!(receipt.outstanding_resources, 3);
        assert!(!receipt.device_released);
        assert!(!receipt.all_resources_released());
        assert_eq!(receipt.provider_failure.unwrap().detail, "DMA");
        assert_eq!(Arc::strong_count(&lease), 1);
    }

    #[test]
    fn capture_requires_positive_evidence_even_when_call_succeeds() {
        let lease = Arc::new(());
        let mut receipt = ReferenceOutputSessionShutdownReceipt::never_opened();
        NativeShutdown::consume(&lease, &mut receipt, "output", joined, closed);
        assert!(receipt.all_resources_released());
        NativeShutdown::consume(&lease, &mut receipt, "capture", joined, |facts| {
            facts.worker_joined = 1;
            0
        });
        assert!(!receipt.all_resources_released());
        assert!(!receipt.playback_stopped);
    }

    #[test]
    fn abandoned_owner_releases_lease_after_reaping() {
        let lease = Arc::new(());
        let weak = Arc::downgrade(&lease);
        let reaper = NativeShutdown::reap("reference-test", &lease, joined, |_, facts| {
            closed(facts);
        })
        .unwrap();
        drop(lease);
        reaper.join().unwrap();
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn journal_failure_is_not_a_native_resource_leak() {
        use crate::ancillary_journal::NativeJournalDigest;
        use std::time::SystemTime;
        let nonce = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!(
            "mondrian-wire-{}-{nonce}.jsonl",
            std::process::id()
        ));
        let mut journal = std::fs::File::create_new(&path).unwrap();
        let binding = crate::NativeAncillaryJournalBinding {
            ancillary_program_sha256: "a".repeat(64),
            phase_id: "test".to_owned(),
            inventory: Default::default(),
        };
        let mut digest = NativeJournalDigest::default();
        digest.write(&mut journal, b"{}\n").unwrap();
        let mut receipt = ReferenceOutputSessionShutdownReceipt::never_opened();
        let lease = Arc::new(());
        NativeShutdown::consume(&lease, &mut receipt, "output", joined, closed);
        // Any change not covered by the writer must prevent publication.
        journal.set_len(journal.metadata().unwrap().len() + 1).unwrap();
        finish_journal(&mut receipt, &journal, &digest, &path, Some(&binding));
        drop(journal);
        std::fs::remove_file(path).unwrap();
        assert!(!receipt.all_resources_released());
        assert_eq!(receipt.provider_failure.unwrap().operation, "wire-journal");
        assert_eq!(receipt.outstanding_resources, 0);
        assert_eq!(Arc::strong_count(&lease), 1);
        assert!(binding.inventory.closed_for_phase(&binding.phase_id).unwrap().is_empty());
    }
}
