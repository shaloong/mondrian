//! A modal owns admission. The window owns the job across file and worker
//! stages. Only the host reader sees the path, only scalars reach the guest.
use super::fault::Code;
use super::{broker, Action, AppState, AppUiLocale, Preview, ReviewSurface, Uuid};
use crate::app::ui_actions::app_shell_close_modal_action;
use anyhow::{ensure, Context, Result};
use mondrian_extension_runtime::{run, Failure};
use mondrian_platform::{FileDialogOutcome, FileFilter, PlatformService};
use mondrian_ui_widgets::{Button, FlexChild, Label};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
};

pub(in crate::app_ui) struct Task {
    id: Uuid,
    request: broker::Request,
    module: Option<Arc<[u8]>>,
    prefix: Vec<Action>,
    dialog: Option<Uuid>,
}
pub(in crate::app_ui) struct Job {
    cancel: Arc<AtomicBool>,
    handle: Option<Stage>,
    task: Option<Box<Task>>,
}

type Rows = Vec<Vec<broker::Setting>>;

enum Stage {
    Reading(JoinHandle<Result<Rows>>),
    Computing(JoinHandle<Result<Vec<f32>, Failure>>),
}

// An open/read on a disconnected volume can outlive the UI request.
// Bound these threads across windows, including ones already dismissed.
// The reader owns its permit until the syscall returns, not until UI cancel.
const MAX_READERS: usize = 4;
static READERS: AtomicUsize = AtomicUsize::new(0);

struct ReadPermit<'a>(&'a AtomicUsize);

impl<'a> ReadPermit<'a> {
    fn acquire(counter: &'a AtomicUsize) -> Result<Self> {
        counter
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < MAX_READERS).then_some(n + 1)
            })
            .map_err(|_| anyhow::anyhow!("too many outstanding metadata reads"))?;
        Ok(Self(counter))
    }
}

impl Drop for ReadPermit<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Stage {
    fn can_retire(&self, cancelled: bool) -> bool {
        match self {
            Self::Reading(h) => cancelled || h.is_finished(),
            // Never join a running supervisor on the UI polling path.
            Self::Computing(h) => h.is_finished(),
        }
    }
}

fn read_metadata(path: &std::path::Path) -> Result<Rows> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Document {
        api: u32,
        rows: Rows,
    }
    const MAX_BYTES: u64 = 16 * 1024;
    let bytes = super::storage::read(path, MAX_BYTES)?;
    let document: Document = serde_json::from_slice(&bytes)?;
    ensure!(document.api == 1, "unsupported metadata API");
    Ok(document.rows)
}

impl Task {
    pub(super) fn new(
        request: broker::Request,
        module: Option<Arc<[u8]>>,
        prefix: Vec<Action>,
        dialog: Option<Uuid>,
    ) -> Self {
        Self {
            id: Uuid::new_v4(),
            request,
            module,
            prefix,
            dialog,
        }
    }

    fn compute(&self, stop: Arc<AtomicBool>) -> Result<Stage> {
        let module = self.module.clone().context("missing transform")?;
        let (layout, values) = self.request.components()?;
        let worker = crate::app::extension_worker_path()?;
        ensure!(
            worker.is_file(),
            "missing mondrian-extension-worker beside the editor"
        );
        let handle = thread::Builder::new()
            .name("extension-transform".into())
            .spawn(move || run(&worker, &module, layout, &values, &stop))?;
        Ok(Stage::Computing(handle))
    }

    pub(in crate::app_ui) fn start(
        self: Box<Self>,
        state: &AppState,
        platform: &dyn PlatformService,
        locale: AppUiLocale,
    ) -> Result<Option<(Job, Box<ReviewSurface>)>> {
        self.request.revalidate(state, self.dialog)?;
        let l = super::review::labels(locale)?;
        let cancel = Arc::new(AtomicBool::new(false));
        let handle = if let Some(key) = self.request.metadata_command() {
            let permit = ReadPermit::acquire(&READERS)?;
            let title = format!("{} · {key}", l.text("extension-pick-metadata"));
            let FileDialogOutcome::Selected(paths) =
                platform.open_file_dialog(&title, &[FileFilter::new("JSON", vec!["json"])])?
            else {
                return Ok(None);
            };
            let [path] = paths.as_slice() else {
                anyhow::bail!("select one metadata file")
            };
            ensure!(path.is_absolute(), "expected a local file selection");
            self.request.revalidate(state, self.dialog)?;
            let path = path.clone();
            let stop = cancel.clone();
            Stage::Reading(
                thread::Builder::new().name("extension-metadata".into()).spawn(move || {
                    let _permit = permit;
                    ensure!(!stop.load(Ordering::Acquire), "extension cancelled");
                    read_metadata(&path)
                })?,
            )
        } else {
            self.compute(cancel.clone())?
        };
        let mut view = Box::new(ReviewSurface::new());
        view.set(
            vec![FlexChild::fixed(Box::new(Label::new(
                l.text("extension-working"),
            )))],
            Vec::new(),
            FlexChild::fixed(Box::new(
                Button::new(l.text("pending-close-cancel"))
                    .on_click(app_shell_close_modal_action()),
            )),
        );
        Ok(Some((
            Job { cancel, handle: Some(handle), task: Some(self) },
            view,
        )))
    }
}

impl Job {
    pub(in crate::app_ui) fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }
    pub(in crate::app_ui) fn poll(&self, state: &AppState) -> bool {
        if self.task.as_ref().is_some_and(|task| !task.request.is_current(state)) {
            self.cancel();
        }
        self.ready()
    }

    fn ready(&self) -> bool {
        self.handle
            .as_ref()
            .is_some_and(|stage| stage.can_retire(self.cancel.load(Ordering::Acquire)))
    }

    // A successful read can start a transform only after a fresh UI-thread
    // check. A cancelled or stale request never crosses that boundary.
    pub(in crate::app_ui) fn advance(
        &mut self,
        state: &AppState,
        locale: AppUiLocale,
    ) -> Result<Option<Preview>> {
        ensure!(self.ready(), "extension stage is still running");
        ensure!(!self.cancel.load(Ordering::Acquire), "extension cancelled");
        let mut task = self.task.take().context("consumed extension request")?;
        task.request.revalidate(state, task.dialog)?;
        let proposals = match self.handle.take().context("missing extension stage")? {
            Stage::Reading(handle) => {
                let rows =
                    handle.join().map_err(|_| anyhow::anyhow!("metadata thread stopped"))??;
                task.request.supply_metadata(rows)?;
                if task.module.is_some() {
                    self.handle = Some(task.compute(self.cancel.clone())?);
                    self.task = Some(task);
                    return Ok(None);
                }
                task.request.evaluate()?
            }
            Stage::Computing(handle) => {
                let values = handle
                    .join()
                    .map_err(|_| anyhow::anyhow!("extension thread stopped"))?
                    .map_err(|error| match Code::classify(&error) {
                        Some(code) => task.request.fault(task.id, code),
                        None => anyhow::anyhow!("extension worker: {error:?}"),
                    })?;
                task.request
                    .decode_components(values)
                    .map_err(|_| task.request.fault(task.id, Code::InvalidReply))?
            }
        };
        Preview::prepare(
            task.request,
            proposals,
            task.prefix,
            state,
            task.dialog,
            locale,
        )
        .map(Some)
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // During normal use the event loop joins only finished supervisors.
        // On window teardown cancel the process and retain ownership until reaped.
        // A pending OS read owns no runtime or callback and may finish
        // independently. Never wait for a stalled filesystem on window close.
        self.cancel();
        if let Some(Stage::Computing(handle)) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[test]
fn cancelled_read_releases_the_window_but_not_the_reader_budget() {
    use std::sync::mpsc;
    let count = Arc::new(AtomicUsize::new(0));
    let (notify, started) = mpsc::channel();
    let (resume, blocked) = mpsc::channel();
    let counter = count.clone();
    let stage = Stage::Reading(thread::spawn(move || {
        let _permit = ReadPermit::acquire(&counter)?;
        notify.send(())?;
        blocked.recv()?;
        Ok(Vec::new())
    }));
    started.recv().unwrap();
    assert!(!stage.can_retire(false));
    assert!(stage.can_retire(true));
    let permits = (1..MAX_READERS)
        .map(|_| ReadPermit::acquire(&count).unwrap())
        .collect::<Vec<_>>();
    assert!(ReadPermit::acquire(&count).is_err());
    resume.send(()).unwrap();
    let Stage::Reading(reader) = stage else {
        unreachable!()
    };
    reader.join().unwrap().unwrap();
    let last = ReadPermit::acquire(&count).unwrap();
    drop((last, permits));
    assert_eq!(count.load(Ordering::Relaxed), 0);
}
