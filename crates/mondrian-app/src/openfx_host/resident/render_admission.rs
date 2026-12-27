//! RenderUnsafe declarations serialize the actual native Render by plugin class.
//! A synchronous Source resolver inherits the caller's lineage so two
//! independent frame evaluations cannot deadlock through nested clip requests.
use mondrian_core::EffectProcessorOwnerId;
use parking_lot::Mutex;
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

type Lineage = (EffectProcessorOwnerId, u64);

thread_local! {
    static SOURCE_LINEAGE: Cell<Option<Lineage>> = const { Cell::new(None) };
}

#[derive(Default)]
struct ActiveRenders {
    // None means the control owner stopped waiting for that native action.
    // The child still excludes other renders until it returns or exits.
    holders: HashMap<Arc<str>, Option<Lineage>>,
    waiting: HashMap<Lineage, Arc<str>>,
}

static RENDERS: LazyLock<Mutex<ActiveRenders>> =
    LazyLock::new(|| Mutex::new(ActiveRenders::default()));

pub(super) enum Admission {
    Granted(RenderLease),
    Occupied,
    DependencyCycle,
}

pub(super) struct RenderWait {
    class: Arc<str>,
    lineage: Lineage,
    waiting: bool,
}

impl RenderWait {
    pub(super) fn new(class: &str, owner: EffectProcessorOwnerId, sequence: u64) -> Self {
        Self {
            class: Arc::from(class),
            lineage: SOURCE_LINEAGE.get().unwrap_or((owner, sequence)),
            waiting: false,
        }
    }

    pub(super) fn poll(&mut self) -> Admission {
        let mut renders = RENDERS.lock();
        if let Some(holder) = renders.holders.get(&self.class) {
            let mut current = *holder;
            while let Some(lineage) = current {
                if lineage == self.lineage {
                    return Admission::DependencyCycle;
                }
                current = renders
                    .waiting
                    .get(&lineage)
                    .and_then(|class| renders.holders.get(class))
                    .copied()
                    .flatten();
            }
            if !self.waiting {
                renders.waiting.insert(self.lineage, self.class.clone());
                self.waiting = true;
            }
            return Admission::Occupied;
        }
        renders.waiting.remove(&self.lineage);
        self.waiting = false;
        renders.holders.insert(self.class.clone(), Some(self.lineage));
        Admission::Granted(RenderLease { class: self.class.clone(), lineage: self.lineage })
    }
}

impl Drop for RenderWait {
    fn drop(&mut self) {
        if self.waiting {
            RENDERS.lock().waiting.remove(&self.lineage);
        }
    }
}

#[derive(Debug)]
pub(super) struct RenderLease {
    class: Arc<str>,
    lineage: Lineage,
}

impl RenderLease {
    pub(super) fn detach(&self) {
        let mut renders = RENDERS.lock();
        if let Some(holder) = renders.holders.get_mut(&self.class) {
            *holder = None;
        }
    }
}

impl Drop for RenderLease {
    fn drop(&mut self) {
        RENDERS.lock().holders.remove(&self.class);
    }
}

pub(super) fn resolve_source<T>(lease: Option<&RenderLease>, resolve: impl FnOnce() -> T) -> T {
    let Some(lease) = lease else { return resolve() };
    struct RestoreLineage(Option<Lineage>);
    impl Drop for RestoreLineage {
        fn drop(&mut self) {
            SOURCE_LINEAGE.set(self.0);
        }
    }
    let _restore = RestoreLineage(SOURCE_LINEAGE.replace(Some(lease.lineage)));
    resolve()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_wait_cycles_do_not_end_active_render_exclusion() {
        let first = "org.mondrian.test.render-cycle.first";
        let second = "org.mondrian.test.render-cycle.second";
        let owner = EffectProcessorOwnerId::new();
        let another = EffectProcessorOwnerId::new();
        let Admission::Granted(active_first) = RenderWait::new(first, owner, 1).poll() else {
            panic!("first class should be free");
        };
        let Admission::Granted(active_second) = RenderWait::new(second, another, 1).poll() else {
            panic!("independent class should be free");
        };
        resolve_source(Some(&active_first), || {
            let mut same_class = RenderWait::new(first, another, 2);
            assert!(matches!(same_class.poll(), Admission::DependencyCycle));
            let mut waiting = RenderWait::new(second, another, 3);
            assert!(matches!(waiting.poll(), Admission::Occupied));
            resolve_source(Some(&active_second), || {
                assert!(matches!(
                    RenderWait::new(first, owner, 4).poll(),
                    Admission::DependencyCycle
                ));
            });
            assert!(matches!(waiting.poll(), Admission::Occupied));
        });
        active_first.detach();
        let mut successor = RenderWait::new(first, owner, 1);
        assert!(matches!(successor.poll(), Admission::Occupied));
        drop(active_first);
        assert!(matches!(successor.poll(), Admission::Granted(_)));
    }
}
