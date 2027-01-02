//! Process-wide admission for package inspection, host I/O and Wasm jobs.
//! A background task owns its permit until its last blocking operation ends.
use super::{
    artifact::Artifact,
    manifest::{Abi, Package, Step},
    storage,
};
use anyhow::{ensure, Context, Result};
use mondrian_extension_runtime::Interface;
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
};

// Separate pools: temporarily inaccessible volumes cannot starve transforms.
// Only one child per check task, including packages with several entry points.
// The OS clipboard may be exclusively held. A cancelled read keeps its
// single slot until the OS returns, independently of file/transform slots.
pub(super) static CLIPBOARD: Pool = Pool::new(1, "clipboard operation already in progress");

pub(in crate::app_ui) fn clipboard_busy() -> bool {
    CLIPBOARD.count.load(Ordering::Acquire) != 0
}

pub(super) static FILES: Pool = Pool::new(4, "too many outstanding extension file operations");
pub(super) static NETWORK: Pool = Pool::new(4, "too many outstanding extension network operations");
pub(super) static WORKERS: Pool = Pool::new(4, "extension workers busy");

pub(super) struct Pool {
    count: AtomicUsize,
    limit: usize,
    busy: &'static str,
}

impl Pool {
    pub(super) const fn new(limit: usize, busy: &'static str) -> Self {
        Self { count: AtomicUsize::new(0), limit, busy }
    }

    pub(super) fn acquire(&self) -> Result<Permit<'_>> {
        self.count
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < self.limit).then_some(n + 1)
            })
            .map_err(|_| anyhow::anyhow!(self.busy))?;
        Ok(Permit(self))
    }
}

#[must_use]
pub(super) struct Permit<'a>(&'a Pool);

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.0.count.fetch_sub(1, Ordering::Release);
    }
}

// The package is already structurally valid. Inspect each actual definition
// once per ABI, even if multiple local commands call it or share its bytes.
pub(super) struct Modules(BTreeMap<(Interface, Vec<u8>), String>);

impl Modules {
    pub fn collect(package: &Package) -> Option<Self> {
        let mut modules = BTreeMap::new();
        for command in &package.commands {
            for step in &command.steps {
                let Step::Wasm { wasm } = step else { continue };
                let interface = match &wasm.abi {
                    Abi::Scalar => Interface::Scalar,
                    Abi::BatchV1 { .. } if wasm.abi.reads_time() => Interface::TimedBatchV1,
                    Abi::BatchV1 { .. } => Interface::BatchV1,
                };
                modules
                    .entry((interface, wasm.module.clone()))
                    .or_insert_with(|| format!("{}#{}", package.id, command.id));
            }
        }
        (!modules.is_empty()).then_some(Self(modules))
    }

    // The CLI runs this synchronously. Desktop callers use Pending::check.
    pub fn check(&self, stop: &AtomicBool) -> Result<()> {
        let worker = crate::app::extension_worker_path()?;
        for ((interface, bytes), key) in &self.0 {
            super::worker_launcher()
                .check_module(&worker, bytes, *interface, stop)
                .map_err(|e| anyhow::anyhow!("{key}: {interface:?} module check failed: {e:?}"))?;
        }
        Ok(())
    }
}

pub(super) struct Pending<T> {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<T>>>,
}

impl<T: Send + 'static> Pending<T> {
    pub(super) fn start(
        pool: &'static Pool,
        work: impl FnOnce(&AtomicBool) -> Result<T> + Send + 'static,
    ) -> Result<Self> {
        let permit = pool.acquire()?;
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread =
            thread::Builder::new().name("extension-admission".into()).spawn(move || {
                let _permit = permit;
                ensure!(!flag.load(Ordering::Acquire), "inspection cancelled");
                work(&flag)
            })?;
        Ok(Self { stop, thread: Some(thread) })
    }

    pub fn poll(&mut self) -> Option<Result<T>> {
        if !self.thread.as_ref()?.is_finished() {
            return None;
        }
        Some(
            self.thread
                .take()?
                .join()
                .ok()
                .context("inspection thread stopped")
                .and_then(|r| r),
        )
    }
}

impl Pending<Artifact> {
    pub fn read(path: PathBuf) -> Result<Self> {
        Self::start(&FILES, move |_| storage::package(&path))
    }
}

impl Pending<u64> {
    #[cfg(windows)]
    pub fn download_official_web(
        path: PathBuf,
        version: String,
        progress: Arc<std::sync::atomic::AtomicU64>,
    ) -> Result<Self> {
        Self::start(&FILES, move |stop| {
            super::official_web_windows::download_and_install(
                &path,
                Some(&version),
                stop,
                &progress,
            )
        })
    }

    #[cfg(windows)]
    pub fn stage_official_web(path: PathBuf, version: String, archive: PathBuf) -> Result<Self> {
        Self::start(&FILES, move |stop| {
            super::official_web_windows::install(&path, Some(&version), &archive, stop)
        })
    }

    #[cfg(windows)]
    pub fn remove_official_web(
        path: PathBuf,
        version: String,
        source: storage::Source,
    ) -> Result<Self> {
        Self::start(&FILES, move |stop| {
            super::official_web_windows::remove(&path, &version, source, stop)
        })
    }

    pub fn stage_worker(
        path: PathBuf,
        source: storage::Source,
        inventory: super::manifest::Inventory,
        worker: super::provider::Worker,
        input: PathBuf,
    ) -> Result<Self> {
        Self::start(&FILES, move |stop| {
            super::runtime_images::stage(&path, source, &inventory, &worker, &input, stop)
        })
    }
}

impl Pending<()> {
    #[cfg(windows)]
    pub fn check_official_web(path: PathBuf, version: String) -> Result<Self> {
        Self::start(&FILES, move |stop| {
            super::official_web_windows::acquire(&path, Some(&version), Some(stop)).map(|_| ())
        })
    }

    pub fn check(modules: Modules) -> Result<Self> {
        Self::start(&WORKERS, move |stop| modules.check(stop))
    }
}

impl<T> Drop for Pending<T> {
    fn drop(&mut self) {
        // No editor handles escape to the thread. A cancelled task retains
        // its permit and resources until its operation returns.
        self.stop.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, time::Duration};

    #[test]
    fn cancelling_a_check_keeps_its_slot_until_the_background_task_returns() {
        static POOL: Pool = Pool::new(1, "test slots full");
        let (started, ready) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let job = Pending::start(&POOL, move |flag| {
            started.send(())?;
            resume.recv()?;
            ensure!(
                flag.load(Ordering::Acquire),
                "cancellation was not observed"
            );
            Ok(())
        })
        .unwrap();
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(Pending::start(&POOL, |_| Ok(())).is_err());
        let mut job = job;
        let thread = job.thread.take().unwrap();
        drop(job);
        assert!(POOL.acquire().is_err());
        release.send(()).unwrap();
        thread.join().unwrap().unwrap();
        let _slot = POOL.acquire().unwrap();
    }

    #[test]
    fn distinct_abis_for_one_binary_require_distinct_checks() {
        let mut package: Package = serde_json::from_str(include_str!(
            "../../../../../docs/extensions/examples/wasm-scale.json"
        ))
        .unwrap();
        let command = package.commands[0].clone();
        package.commands.push(command.clone());
        assert_eq!(Modules::collect(&package).unwrap().0.len(), 1);
        let mut batch = command;
        let Step::Wasm { wasm } = &mut batch.steps[0] else {
            panic!()
        };
        use crate::app_ui::extensions::query::{Query, Timing};
        wasm.abi = Abi::BatchV1 {
            reads: wasm.fields.iter().copied().map(Query::Transform).collect(),
        };
        package.commands.push(batch.clone());
        assert_eq!(Modules::collect(&package).unwrap().0.len(), 2);
        let Step::Wasm { wasm } = &mut batch.steps[0] else {
            panic!()
        };
        wasm.abi = Abi::BatchV1 { reads: vec![Query::Timing(Timing::Duration)] };
        package.commands.push(batch);
        assert_eq!(Modules::collect(&package).unwrap().0.len(), 3);
    }
}
