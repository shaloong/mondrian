//! Original-owner settlement census for finite native Runtime tests.

use mondrian_core::{
    NativeChildSettlement, NativeChildSettlementError, NativeChildSettlementReporter,
};
use std::sync::Mutex;

// Observe the original cross-platform child owners. No PID polling or second
// process owner; this evidence does not certify graceful-shutdown timing.
#[derive(Default)]
pub(crate) struct Counts {
    pub(crate) scopes: usize,
    pub(crate) children: usize,
    pub(crate) settled: usize,
    pub(crate) unavailable: bool,
}
#[derive(Default)]
pub(crate) struct Census(Mutex<Counts>);
impl Census {
    pub(crate) fn lock(&self) -> std::sync::MutexGuard<'_, Counts> {
        match self.0.lock() {
            Ok(state) => state,
            Err(poisoned) => {
                let mut state = poisoned.into_inner();
                state.unavailable = true;
                state
            }
        }
    }
    fn begin(&self, child: bool) -> Result<(), NativeChildSettlementError> {
        let mut state = self.lock();
        if state.unavailable {
            return Err(NativeChildSettlementError::Unavailable);
        }
        let count = if child {
            &mut state.children
        } else {
            &mut state.scopes
        };
        match count.checked_add(1) {
            Some(next) => {
                *count = next;
                Ok(())
            }
            None => {
                state.unavailable = true;
                Err(NativeChildSettlementError::Overflow)
            }
        }
    }
    fn end(&self, child: bool) {
        let mut state = self.lock();
        let count = if child {
            &mut state.children
        } else {
            &mut state.scopes
        };
        match count.checked_sub(1) {
            Some(next) => *count = next,
            None => state.unavailable = true,
        }
    }
}
impl NativeChildSettlementReporter for Census {
    fn begin_scope(&self) -> Result<(), NativeChildSettlementError> {
        self.begin(false)
    }
    fn end_scope(&self) {
        self.end(false);
    }
    fn begin_child(&self) -> Result<(), NativeChildSettlementError> {
        self.begin(true)
    }
    fn end_child(&self, outcome: NativeChildSettlement) {
        self.end(true);
        let mut state = self.lock();
        match (outcome, state.settled.checked_add(1)) {
            (NativeChildSettlement::Settled, Some(next)) => state.settled = next,
            _ => state.unavailable = true,
        }
    }
    fn unavailable(&self) {
        self.lock().unavailable = true;
    }
}
