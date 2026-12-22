//! One inventory reader per running editor. Only the UI thread can publish
//! a snapshot. A wake never carries authority across a local activation.
use super::{
    activate, fault,
    storage::{self, Source},
    Inventory, LanguageUpdate, Snapshot, Uuid, ACTIVE,
};
use anyhow::{Context, Result};
use parking_lot::Mutex;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Weak},
    thread,
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_millis(500);
const VERIFY: Duration = Duration::from_secs(5);

struct State {
    token: Uuid,
    source: Source,
    faults: BTreeMap<String, fault::Report>,
    pending: Option<Update>,
}

struct Update {
    snapshot: Snapshot,
    error: Option<anyhow::Error>,
}

impl State {
    fn new(snapshot: &Snapshot) -> Self {
        Self {
            token: snapshot.token,
            source: snapshot.source,
            faults: snapshot.faults.clone(),
            pending: None,
        }
    }
}

#[derive(Default)]
pub(super) struct Subscription(Weak<Mutex<State>>);
impl Subscription {
    pub fn activated(&self, snapshot: &Snapshot) {
        if let Some(state) = self.0.upgrade() {
            let next = State::new(snapshot);
            let previous = std::mem::replace(&mut *state.lock(), next);
            drop(previous);
        }
    }
}

// Stat only on most ticks. Bound the time to detect same-size replacements
// even on filesystems with coarse or preserved modification times.
fn run(path: PathBuf, state: Arc<Mutex<State>>, stop: mpsc::Receiver<()>, wake: impl Fn() -> bool) {
    let mut last = None;
    loop {
        let token = state.lock().token;
        let stamp = std::fs::symlink_metadata(&path)
            .ok()
            .map(|m| (m.is_file(), m.len(), m.modified().ok()));
        let key = (token, stamp);
        let now = Instant::now();
        if last.is_none_or(|(old, checked)| old != key || now.duration_since(checked) >= VERIFY) {
            last = Some((key, now));
            let changed = scan(&path, &state, token);
            // The read may have blocked in the filesystem across teardown.
            // Check retirement before sending another event-loop wake.
            if !matches!(stop.try_recv(), Err(mpsc::TryRecvError::Empty)) || (changed && !wake()) {
                break;
            }
        }
        if !matches!(
            stop.recv_timeout(POLL),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) {
            break;
        }
    }
}

fn scan(path: &Path, state: &Mutex<State>, token: Uuid) -> bool {
    let bytes = storage::inventory_bytes(path);
    let source = match &bytes {
        Ok(bytes) => Source::of(bytes.as_deref()),
        Err(_) => Source::Unreadable,
    };
    let faults = {
        let mut guard = state.lock();
        if guard.token != token {
            return false;
        }
        if guard.source == source {
            // The disk reverted while the event loop was busy.
            let stale = guard.pending.take();
            drop(guard);
            drop(stale);
            return false;
        }
        if guard.pending.as_ref().is_some_and(|u| u.snapshot.source == source) {
            return false;
        }
        guard.faults.clone()
    };
    let decoded = bytes.and_then(|bytes| {
        let (configured, recovery) = storage::decode(path, source, bytes)?;
        if let Some(recovery) = recovery {
            return Err(recovery.reason);
        }
        Ok(fault::project(&configured, faults.clone())?.unwrap_or(configured))
    });
    let update = match decoded {
        Ok(snapshot) => Update { snapshot, error: None },
        Err(error) => {
            // A transient read error cannot grant access or retry a crashed
            // revision when the file becomes readable again.
            let mut snapshot = Snapshot::compile(Inventory::default())
                .expect("built-in extension inventory must be valid");
            snapshot.source = source;
            snapshot.faults = faults;
            Update { snapshot, error: Some(error) }
        }
    };
    let mut guard = state.lock();
    if guard.token != token {
        return false;
    }
    let previous = guard.pending.replace(update);
    drop(guard);
    previous.is_none()
}

pub(in crate::app_ui) struct Monitor {
    state: Arc<Mutex<State>>,
    stop: mpsc::Sender<()>,
    reader: Option<thread::JoinHandle<()>>,
}

impl Monitor {
    pub fn start(wake: impl Fn() -> bool + Send + 'static) -> Result<Option<Self>> {
        if super::current().is_none() {
            return Ok(None);
        }
        Self::open(storage::path()?, wake).map(Some)
    }

    pub(super) fn open(path: PathBuf, wake: impl Fn() -> bool + Send + 'static) -> Result<Self> {
        let state = ACTIVE.with_borrow_mut(|slot| {
            let active = slot.as_mut().context("inactive workbench")?;
            anyhow::ensure!(
                active.monitor.0.upgrade().is_none(),
                "inventory reader already active"
            );
            let state = Arc::new(Mutex::new(State::new(&active.snapshot)));
            active.monitor = Subscription(Arc::downgrade(&state));
            anyhow::Ok(state)
        })?;
        let (stop, receiver) = mpsc::channel();
        let shared = state.clone();
        let reader = thread::Builder::new()
            .name("extension-inventory".into())
            .spawn(move || run(path, shared, receiver, wake))?;
        Ok(Self { state, stop, reader: Some(reader) })
    }

    pub fn apply(&self) -> bool {
        let mut state = self.state.lock();
        if super::current().is_none_or(|s| s.token != state.token) {
            return false;
        }
        let Some(update) = state.pending.take() else {
            return false;
        };
        drop(state);
        let activation = activate(update.snapshot);
        if let Some(error) = update.error {
            tracing::warn!(%error, "invalid external extension inventory; using built-ins");
        } else if activation == LanguageUpdate::RestartRequired {
            tracing::info!("restart Mondrian to apply UI language changes");
        }
        true
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(reader) = self.reader.take() {
            // This thread owns no runtime process or mutable app state.
            // Dropping its handle is safe if an OS read has not returned.
            // A completed read checks the stop channel before waking.
            if reader.is_finished() && reader.join().is_err() {
                tracing::error!("extension inventory reader failed");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_ui::extensions::read_inventory;
    use std::fs;

    #[test]
    fn monitor_shutdown_does_not_join_a_blocked_filesystem_reader() {
        let snapshot = Snapshot::compile(Inventory::default()).unwrap();
        let state = Arc::new(Mutex::new(State::new(&snapshot)));
        let (stop, retired) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let (finished, done) = mpsc::channel();
        let reader = thread::spawn(move || {
            blocked.recv().unwrap();
            assert!(retired.recv().is_ok());
            finished.send(()).unwrap();
        });
        let monitor = Monitor { state, stop, reader: Some(reader) };
        let (dropped, closed) = mpsc::channel();
        let closer = thread::spawn(move || {
            drop(monitor);
            dropped.send(()).unwrap();
        });
        let result = closed.recv_timeout(Duration::from_secs(2));
        release.send(()).unwrap();
        done.recv_timeout(Duration::from_secs(2)).unwrap();
        closer.join().unwrap();
        assert!(result.is_ok(), "monitor waited for a blocked reader");
    }

    #[test]
    fn coalesce_replacements_and_reject_a_scan_racing_local_consent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("inventory");
        let first = read_inventory(&path).unwrap().0;
        let state = Arc::new(Mutex::new(State::new(&first)));
        let subscription = Subscription(Arc::downgrade(&state));
        assert!(!scan(&path, &state, first.token));
        fs::write(&path, serde_json::to_vec(&Inventory::default()).unwrap()).unwrap();
        assert!(scan(&path, &state, first.token));
        let published = fs::read(&path).unwrap();
        fs::write(&path, b"invalid").unwrap();
        assert!(!scan(&path, &state, first.token));
        assert!(state.lock().pending.as_ref().unwrap().error.is_some());
        fs::remove_file(&path).unwrap();
        assert!(!scan(&path, &state, first.token));
        assert!(state.lock().pending.is_none());
        fs::create_dir(&path).unwrap();
        assert!(scan(&path, &state, first.token));
        assert!(state.lock().pending.as_ref().unwrap().error.is_some());
        fs::remove_dir(&path).unwrap();
        fs::write(&path, published).unwrap();
        let local = read_inventory(&path).unwrap().0;
        subscription.activated(&local);
        assert!(state.lock().pending.is_none());
        assert!(!scan(&path, &state, local.token));
        fs::remove_file(&path).unwrap();
        assert!(!scan(&path, &state, first.token));
        assert!(scan(&path, &state, local.token));
        let update = state.lock().pending.take().unwrap();
        assert!(update.snapshot.inventory.packages.is_empty());
        assert!(update.error.is_none());
    }
}
