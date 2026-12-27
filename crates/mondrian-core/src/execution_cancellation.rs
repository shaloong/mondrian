//! Monotonic cooperative cancellation shared across execution boundaries.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Instant;

/// Explicit reason the owner revoked this work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ExecutionCancellationReason {
    /// A different frame replaced this work within its original execution scope.
    FrameReplaced = 1,
    /// The owner revoked this execution.
    Canceled = 2,
}

/// Cloneable authority for one immutable execution scope.
///
/// Cancellation is monotonic. Callers create a new token for a new generation;
/// resetting and reusing a canceled token is intentionally unsupported.
#[derive(Debug, Clone, Default)]
pub struct ExecutionCancellationToken {
    canceled: Arc<AtomicU8>,
    deadline: Option<Instant>,
}

impl ExecutionCancellationToken {
    /// Create one live execution token.
    pub fn new() -> Self {
        Self::default()
    }

    /// Invalidate this token and every clone held by downstream Adapters.
    pub fn cancel(&self) {
        self.canceled.store(
            ExecutionCancellationReason::Canceled as u8,
            Ordering::Release,
        );
    }

    /// Revoke this frame within its existing execution scope. An explicit
    /// cancellation takes precedence even if replacement races with it.
    pub fn replace_frame(&self) {
        let _ = self.canceled.compare_exchange(
            0,
            ExecutionCancellationReason::FrameReplaced as u8,
            Ordering::Release,
            Ordering::Relaxed,
        );
    }

    /// Return the exact explicit stop shared by this token's clones.
    pub fn reason(&self) -> Option<ExecutionCancellationReason> {
        match self.canceled.load(Ordering::Acquire) {
            0 => None,
            1 => Some(ExecutionCancellationReason::FrameReplaced),
            2 => Some(ExecutionCancellationReason::Canceled),
            _ => unreachable!("invalid execution cancellation state"),
        }
    }

    /// Derive a downstream scope with the same cancellation authority and an
    /// absolute deadline that may only become earlier. Expiring this scope
    /// does not invalidate unrelated work in its parent generation.
    pub fn with_deadline(&self, deadline: Instant) -> Self {
        Self {
            canceled: Arc::clone(&self.canceled),
            deadline: Some(self.deadline.map_or(deadline, |parent| parent.min(deadline))),
        }
    }

    /// Exact scoped deadline, if any; cloning never renews it.
    pub const fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// Return whether the shared owner revoked this work.
    pub fn is_explicitly_canceled(&self) -> bool {
        self.reason().is_some()
    }

    /// Return whether this scope expired or its owner revoked the work.
    pub fn is_canceled(&self) -> bool {
        self.is_explicitly_canceled()
            || self.deadline.is_some_and(|deadline| Instant::now() >= deadline)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_is_shared_and_monotonic() {
        let token = ExecutionCancellationToken::new();
        let clone = token.clone();
        assert!(!clone.is_canceled());
        token.cancel();
        assert!(clone.is_canceled());
        assert!(!ExecutionCancellationToken::new().is_canceled());
    }

    #[test]
    fn explicit_cancellation_supersedes_a_frame_replacement() {
        let token = ExecutionCancellationToken::new();
        let clone = token.clone();
        clone.replace_frame();
        assert_eq!(
            token.reason(),
            Some(ExecutionCancellationReason::FrameReplaced)
        );
        token.cancel();
        clone.replace_frame();
        assert_eq!(clone.reason(), Some(ExecutionCancellationReason::Canceled));
    }

    #[test]
    fn downstream_deadline_never_renews_or_invalidates_parent_generation() {
        let root = ExecutionCancellationToken::new();
        let expired = root.with_deadline(Instant::now());
        assert!(expired.is_canceled());
        assert!(!expired.is_explicitly_canceled());
        assert!(
            !root.is_canceled(),
            "scoped expiry is not generation cancellation"
        );
        let later = expired.with_deadline(Instant::now() + std::time::Duration::from_secs(60));
        assert_eq!(later.deadline(), expired.deadline());
        assert!(later.is_canceled());
        assert_eq!(later.clone().deadline(), expired.deadline());
    }

    #[test]
    fn explicit_cancel_still_reaches_all_deadline_scopes() {
        let root = ExecutionCancellationToken::new();
        let scope = root.with_deadline(Instant::now() + std::time::Duration::from_secs(60));
        let nested = scope.with_deadline(Instant::now() + std::time::Duration::from_secs(120));
        assert!(!nested.is_canceled());
        scope.cancel();
        assert!(root.is_canceled());
        assert!(nested.is_canceled());
        assert!(nested.is_explicitly_canceled());
    }
}
