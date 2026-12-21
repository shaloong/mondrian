//! A modal owns admission. The window owns the job across input and worker
//! stages. Only the host reader sees the path, only declared numeric inputs reach the guest.
use super::activity::{Outcome, Receipt};
use super::admission::{Permit, CLIPBOARD, FILES, WORKERS};
use super::broker::ReadSource;
use super::fault::Code;
use super::manifest::Permission;
use super::{broker, Action, AppState, AppUiLocale, Preview, ReviewSurface, Uuid};
use crate::app::ui_actions::app_shell_close_modal_action;
use anyhow::{ensure, Context, Result};
use mondrian_extension_runtime::{run, Failure};
use mondrian_platform::{FileDialogOutcome, FileFilter, PlatformService};
use mondrian_ui_widgets::{Button, FlexChild, Label};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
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
    receipt: Receipt,
    cancel: Arc<AtomicBool>,
    handle: Option<Stage>,
    task: Option<Box<Task>>,
}

type Rows = Vec<Vec<broker::Setting>>;

enum Stage {
    Reading(JoinHandle<Result<Rows>>),
    Computing(JoinHandle<Result<Vec<f32>, Failure>>),
}

impl Stage {
    fn read(
        permit: Permit<'static>,
        cancel: Arc<AtomicBool>,
        operation: impl FnOnce() -> Result<Rows> + Send + 'static,
    ) -> Result<Self> {
        Ok(Self::Reading(
            thread::Builder::new().name("extension-input".into()).spawn(move || {
                let _permit = permit;
                ensure!(!cancel.load(Ordering::Acquire), "extension cancelled");
                operation()
            })?,
        ))
    }

    fn can_retire(&self, cancelled: bool) -> bool {
        match self {
            Self::Reading(h) => cancelled || h.is_finished(),
            // Never join a running supervisor on the UI polling path.
            Self::Computing(h) => h.is_finished(),
        }
    }
}

pub(super) fn read_metadata(path: &std::path::Path) -> Result<Rows> {
    let bytes = super::storage::read(path, broker::SHOT_DATA_MAX)?;
    broker::decode_shot_data(&bytes)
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

    fn compute(&self, state: &AppState, stop: Arc<AtomicBool>) -> Result<(Stage, Receipt)> {
        let module = self.module.clone().context("missing transform")?;
        let input = self.request.components()?;
        let permit = WORKERS.acquire()?;
        let receipt = self.request.admit_service(state, self.dialog, Permission::Compute)?;
        let handle =
            thread::Builder::new().name("extension-transform".into()).spawn(move || {
                let _permit = permit;
                let worker = crate::app::extension_worker_path()?;
                run(
                    &worker,
                    &module,
                    input.layout,
                    &input.values,
                    &input.timing,
                    &stop,
                )
            })?;
        Ok((Stage::Computing(handle), receipt))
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
        let (handle, receipt) = match self.request.read_source() {
            Some(ReadSource::Clipboard) => {
                // Never expose clipboard data to a module or execute a prefix.
                ensure!(
                    self.module.is_none() && self.prefix.is_empty(),
                    "unexpected clipboard request"
                );
                let permit = CLIPBOARD.acquire()?;
                let read = platform
                    .clipboard_reader()
                    .map_err(|_| anyhow::anyhow!("clipboard unavailable"))?;
                let receipt = self.request.admit_service(state, self.dialog, Permission::Paste)?;
                let stage = Stage::read(permit, cancel.clone(), move || {
                    let text = read()
                        .map_err(|_| anyhow::anyhow!("clipboard read failed"))?
                        .context("clipboard has no text")?;
                    broker::decode_shot_data(text.as_bytes())
                })?;
                (stage, receipt)
            }
            Some(ReadSource::Metadata(key)) => {
                let permit = FILES.acquire()?;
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
                let receipt =
                    self.request.admit_service(state, self.dialog, Permission::Metadata)?;
                let path = path.clone();
                let stage = Stage::read(permit, cancel.clone(), move || read_metadata(&path))?;
                (stage, receipt)
            }
            None => self.compute(state, cancel.clone())?,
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
            Job {
                receipt,
                cancel,
                handle: Some(handle),
                task: Some(self),
            },
            view,
        )))
    }
}

impl Job {
    pub(in crate::app_ui) fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
        self.receipt.finish(Outcome::Cancelled);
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
        let result = self.advance_ready(state, locale);
        if result.is_err() {
            self.receipt.finish(Outcome::Failed);
        }
        result
    }

    fn advance_ready(&mut self, state: &AppState, locale: AppUiLocale) -> Result<Option<Preview>> {
        let mut task = self.task.take().context("consumed extension request")?;
        task.request.revalidate(state, task.dialog)?;
        let proposals = match self.handle.take().context("missing extension stage")? {
            Stage::Reading(handle) => {
                let rows = handle.join().map_err(|_| anyhow::anyhow!("input thread stopped"))??;
                task.request.supply_rows(rows)?;
                self.receipt.finish(Outcome::Completed);
                if task.module.is_some() {
                    let (stage, receipt) = task.compute(state, self.cancel.clone())?;
                    self.receipt = receipt;
                    self.handle = Some(stage);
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
        // The mediated stage produced a validated result. User approval
        // and authoring are separate and may still be cancelled or rejected.
        self.receipt.finish(Outcome::Completed);
        Preview::prepare(
            task.request,
            proposals,
            task.prefix,
            state,
            task.dialog,
            locale,
            None,
        )
        .map(Some)
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // During normal use the event loop joins only finished supervisors.
        // On window teardown cancel the process and retain ownership until reaped.
        // A pending OS read owns no runtime or callback and may finish
        // independently. Never wait for a stalled read on window close.
        self.cancel();
        if let Some(Stage::Computing(handle)) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[test]
fn cancelled_read_releases_the_window_but_not_the_reader_budget() {
    use std::sync::mpsc;
    const LIMIT: usize = 3;
    let count = Arc::new(super::admission::Pool::new(LIMIT, "full"));
    let (notify, started) = mpsc::channel();
    let (resume, blocked) = mpsc::channel();
    let counter = count.clone();
    let stage = Stage::Reading(thread::spawn(move || {
        let _permit = counter.acquire()?;
        notify.send(())?;
        blocked.recv()?;
        Ok(Vec::new())
    }));
    started.recv().unwrap();
    assert!(!stage.can_retire(false));
    assert!(stage.can_retire(true));
    let permits = (1..LIMIT).map(|_| count.acquire().unwrap()).collect::<Vec<_>>();
    assert!(count.acquire().is_err());
    resume.send(()).unwrap();
    let Stage::Reading(reader) = stage else {
        unreachable!()
    };
    reader.join().unwrap().unwrap();
    let last = count.acquire().unwrap();
    drop((last, permits));
    assert_eq!(
        (0..LIMIT).map(|_| count.acquire().unwrap()).collect::<Vec<_>>().len(),
        LIMIT
    );
}
