//! Class-wide native instance ownership across resident worker processes.

use mondrian_core::EffectProcessorOwnerId;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, LazyLock, OnceLock, Weak};
use std::task::Waker;

use super::InstancePolicy;

const ACTIVE: u8 = 0;
const RETAINED_IDLE: u8 = 1;
const RETIRE_REQUESTED: u8 = 2;

#[derive(Debug, Default)]
struct ExclusiveUse {
    state: AtomicU8,
    wake: OnceLock<Waker>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum InstanceDecision {
    Granted,
    SingleInstanceBusy,
    InconsistentRenderSafety,
}

struct InUse {
    origin: EffectProcessorOwnerId,
    count: usize,
    policy: Option<InstancePolicy>,
    exclusive_use: Option<Arc<ExclusiveUse>>,
    successor: Option<EffectProcessorOwnerId>,
    waiters: Vec<Weak<OpenFxInstanceWait>>,
}

impl InUse {
    fn new(origin: EffectProcessorOwnerId) -> Self {
        Self {
            origin,
            count: 0,
            policy: None,
            exclusive_use: None,
            successor: None,
            waiters: Vec::new(),
        }
    }
}

/// One waiting frame's availability. Dropping it unregisters that consumer.
#[derive(Debug)]
pub(crate) struct OpenFxInstanceWait {
    ready: AtomicBool,
    wake: Waker,
}

impl OpenFxInstanceWait {
    pub(crate) fn subscribe(class_origin: EffectProcessorOwnerId, wake: Waker) -> Arc<Self> {
        let waiter = Arc::new(Self { ready: AtomicBool::new(false), wake });
        let mut instances = INSTANCES.lock();
        if let Some(usage) = instances.values_mut().find(|usage| usage.origin == class_origin) {
            usage.waiters.retain(|waiter| waiter.strong_count() != 0);
            usage.waiters.push(Arc::downgrade(&waiter));
        } else {
            // Release may have won before the scheduler consumed the refusal.
            waiter.ready.store(true, Ordering::Release);
        }
        waiter
    }

    pub(crate) fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }
}

fn notify_released(usage: Option<InUse>) {
    if let Some(usage) = usage {
        for waiter in usage.waiters.into_iter().filter_map(|waiter| waiter.upgrade()) {
            waiter.ready.store(true, Ordering::Release);
            waiter.wake.wake_by_ref();
        }
    }
}

// Only live/creating instances participate. A loaded descriptor or a prepared
// worker without a native instance has no claim.
static INSTANCES: LazyLock<Mutex<HashMap<Arc<str>, InUse>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[cfg(test)]
pub(crate) fn class_has_live_instance(identifier: &str) -> bool {
    INSTANCES.lock().get(identifier).is_some_and(|usage| usage.count != 0)
}

#[derive(Debug)]
pub(super) struct InstanceLease {
    identifier: Arc<str>,
    pub(super) policy: InstancePolicy,
    exclusive_use: Option<Arc<ExclusiveUse>>,
}

impl InstanceLease {
    pub(super) fn retained_idle(&self, owner_wake: Option<&Waker>) {
        if let Some(active) = &self.exclusive_use {
            if let Some(wake) = owner_wake {
                active.wake.get_or_init(|| wake.clone());
            }
            let _ = active.state.compare_exchange(
                ACTIVE,
                RETAINED_IDLE,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
    }

    pub(super) fn try_resume_retained(&self) -> bool {
        self.exclusive_use.as_ref().is_none_or(|active| {
            match active.state.compare_exchange(
                RETAINED_IDLE,
                ACTIVE,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) | Err(ACTIVE) => true,
                Err(_) => false,
            }
        })
    }
}

pub(super) enum InstanceAdmission {
    Granted(InstanceLease),
    Busy(EffectProcessorOwnerId),
    InconsistentRenderSafety,
    AwaitingRetirement,
}

/// A claimant may request retirement only from the current independent idle
/// owner. Its reservation outlives that owner's Worker and disappears on
/// cancellation. Only ProcessOwner's original exit observer clears the lease.
pub(super) struct InstanceClaim {
    identifier: Arc<str>,
    pub(super) policy: InstancePolicy,
    owner: EffectProcessorOwnerId,
    reserved: bool,
}

impl InstanceClaim {
    pub(super) fn new(
        identifier: &str,
        policy: InstancePolicy,
        owner: EffectProcessorOwnerId,
    ) -> Self {
        Self {
            identifier: Arc::from(identifier),
            policy,
            owner,
            reserved: false,
        }
    }

    pub(super) fn poll(&mut self) -> InstanceAdmission {
        let mut instances = INSTANCES.lock();
        let usage = instances
            .entry(self.identifier.clone())
            .or_insert_with(|| InUse::new(self.owner));
        if usage.successor.is_some_and(|owner| owner != self.owner) {
            return InstanceAdmission::Busy(usage.origin);
        }
        if let Some(active) = usage.policy {
            if active.single || self.policy.single {
                if self.reserved {
                    return InstanceAdmission::AwaitingRetirement;
                }
                if self.policy == active
                    && let Some(holder) = &usage.exclusive_use
                    && holder
                        .state
                        .compare_exchange(
                            RETAINED_IDLE,
                            RETIRE_REQUESTED,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        )
                        .is_ok()
                {
                    let wake = holder.wake.get().cloned();
                    usage.successor = Some(self.owner);
                    self.reserved = true;
                    drop(instances);
                    if let Some(wake) = wake {
                        wake.wake();
                    }
                    return InstanceAdmission::AwaitingRetirement;
                }
                return InstanceAdmission::Busy(usage.origin);
            }
            // A parallel instance bypasses the class Render gate. A class
            // with conflicting descriptors cannot share its active grants.
            if active.exclusive_render != self.policy.exclusive_render {
                return InstanceAdmission::InconsistentRenderSafety;
            }
        }
        let exclusive_use = self.policy.single.then(|| Arc::new(ExclusiveUse::default()));
        usage.count += 1;
        usage.policy = Some(self.policy);
        usage.exclusive_use = exclusive_use.clone();
        usage.successor = None;
        self.reserved = false;
        InstanceAdmission::Granted(InstanceLease {
            identifier: self.identifier.clone(),
            policy: self.policy,
            exclusive_use,
        })
    }
}

impl Drop for InstanceClaim {
    fn drop(&mut self) {
        if !self.reserved {
            return;
        }
        let mut instances = INSTANCES.lock();
        let usage = instances.get_mut(self.identifier.as_ref()).expect("reserved native class");
        usage.successor = None;
        if usage.count == 0 {
            let released = instances.remove(self.identifier.as_ref());
            drop(instances);
            notify_released(released);
        }
    }
}

impl Drop for InstanceLease {
    fn drop(&mut self) {
        let mut instances = INSTANCES.lock();
        let usage = instances.get_mut(self.identifier.as_ref()).expect("live native class lease");
        usage.count -= 1;
        if usage.count == 0 {
            if usage.successor.is_none() {
                let released = instances.remove(self.identifier.as_ref());
                drop(instances);
                notify_released(released);
            } else {
                usage.policy = None;
                usage.exclusive_use = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acquire(class: &str, policy: InstancePolicy) -> Result<InstanceLease, InstanceDecision> {
        match InstanceClaim::new(class, policy, EffectProcessorOwnerId::new()).poll() {
            InstanceAdmission::Granted(lease) => Ok(lease),
            InstanceAdmission::Busy(_) => Err(InstanceDecision::SingleInstanceBusy),
            InstanceAdmission::InconsistentRenderSafety => {
                Err(InstanceDecision::InconsistentRenderSafety)
            }
            InstanceAdmission::AwaitingRetirement => panic!("unexpected idle owner"),
        }
    }

    #[test]
    fn mixed_policies_share_ownership_only_between_multiple_claims() {
        let class = "org.mondrian.test.instance-admission";
        let other = "org.mondrian.test.independent-admission";
        let multiple = InstancePolicy { single: false, exclusive_render: false };
        let single = InstancePolicy { single: true, ..multiple };
        let exclusive_render = InstancePolicy { exclusive_render: true, ..multiple };
        let first = acquire(class, multiple).unwrap();
        let second = acquire(class, multiple).unwrap();
        assert_eq!(
            acquire(class, single).unwrap_err(),
            InstanceDecision::SingleInstanceBusy
        );
        assert_eq!(
            acquire(class, exclusive_render).unwrap_err(),
            InstanceDecision::InconsistentRenderSafety
        );
        drop(first);
        assert!(acquire(class, single).is_err());
        drop(second);
        let exclusive = acquire(class, single).unwrap();
        assert!(acquire(class, single).is_err());
        assert!(acquire(class, multiple).is_err());
        assert!(acquire(other, single).is_ok());
        drop(exclusive);
        assert!(acquire(class, exclusive_render).is_ok());
    }

    #[test]
    fn idle_recall_reserves_one_successor_until_exit_or_cancellation() {
        #[derive(Default)]
        struct WakeCount(std::sync::atomic::AtomicUsize);
        impl std::task::Wake for WakeCount {
            fn wake(self: Arc<Self>) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }

        let class = "org.mondrian.test.idle-class";
        let policy = InstancePolicy { single: true, exclusive_render: false };
        let holder = acquire(class, policy).unwrap();
        let mut successor = InstanceClaim::new(class, policy, EffectProcessorOwnerId::new());
        let InstanceAdmission::Busy(class_origin) = successor.poll() else {
            panic!("the active class should refuse a second instance");
        };
        let retry_count = Arc::new(WakeCount::default());
        let retry = OpenFxInstanceWait::subscribe(class_origin, Waker::from(retry_count.clone()));
        assert!(!retry.is_ready());
        let wake_count = Arc::new(WakeCount::default());
        holder.retained_idle(Some(&Waker::from(wake_count.clone())));
        assert!(matches!(
            successor.poll(),
            InstanceAdmission::AwaitingRetirement
        ));
        assert!(matches!(
            successor.poll(),
            InstanceAdmission::AwaitingRetirement
        ));
        assert_eq!(wake_count.0.load(Ordering::Relaxed), 1);
        assert!(!holder.try_resume_retained());
        assert!(acquire(class, policy).is_err());
        drop(holder);
        assert!(
            !retry.is_ready(),
            "the successor still owns the reservation"
        );
        assert!(acquire(class, policy).is_err());
        let InstanceAdmission::Granted(replacement) = successor.poll() else {
            panic!("observed exit must admit the reserved successor");
        };
        replacement.retained_idle(None);
        let mut canceled = InstanceClaim::new(class, policy, EffectProcessorOwnerId::new());
        assert!(matches!(
            canceled.poll(),
            InstanceAdmission::AwaitingRetirement
        ));
        drop(canceled);
        assert!(!replacement.try_resume_retained());
        assert!(acquire(class, policy).is_err());
        drop(replacement);
        assert!(retry.is_ready());
        assert_eq!(retry_count.0.load(Ordering::Relaxed), 1);
        assert!(OpenFxInstanceWait::subscribe(class_origin, Waker::from(retry_count)).is_ready());
        assert!(acquire(class, policy).is_ok());
    }
}
