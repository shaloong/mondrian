//! A modal owns admission, the window owns the running job. Only scalar inputs
//! and immutable module bytes are sent to the background thread.
use super::{broker, Action, AppState, AppUiLocale, Preview, ReviewSurface, Uuid};
use crate::app::ui_actions::app_shell_close_modal_action;
use anyhow::{ensure, Context, Result};
use mondrian_extension_runtime::{evaluate, Failure};
use mondrian_ui_widgets::{Button, FlexChild, Label};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
};

pub(in crate::app_ui) struct Task {
    request: broker::Request,
    module: Arc<[u8]>,
    prefix: Vec<Action>,
    dialog: Option<Uuid>,
}
pub(in crate::app_ui) struct Job {
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<Result<Vec<f32>, Failure>>>,
    task: Option<Box<Task>>,
}

impl Task {
    pub(super) fn new(
        request: broker::Request,
        module: Arc<[u8]>,
        prefix: Vec<Action>,
        dialog: Option<Uuid>,
    ) -> Self {
        Self { request, module, prefix, dialog }
    }

    pub(in crate::app_ui) fn start(
        self: Box<Self>,
        locale: AppUiLocale,
    ) -> Result<(Job, Box<ReviewSurface>)> {
        let l = super::review::labels(locale)?;
        let (width, values) = self.request.components()?;
        let mut worker = std::env::current_exe()?;
        worker.set_file_name(format!(
            "mondrian-extension-worker{}",
            std::env::consts::EXE_SUFFIX
        ));
        #[cfg(test)]
        if worker.parent().and_then(|p| p.file_name()).is_some_and(|p| p == "deps") {
            worker = worker.parent().unwrap().parent().unwrap().join(worker.file_name().unwrap());
        }
        ensure!(
            worker.is_file(),
            "missing mondrian-extension-worker beside the editor"
        );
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
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let module = self.module.clone();
        let handle = thread::Builder::new()
            .name("extension-transform".into())
            .spawn(move || evaluate(&worker, &module, width, &values, &stop))?;
        Ok((Job { cancel, handle: Some(handle), task: Some(self) }, view))
    }
}

impl Job {
    pub(in crate::app_ui) fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }
    pub(in crate::app_ui) fn ready(&self) -> bool {
        self.handle.as_ref().is_some_and(JoinHandle::is_finished)
    }
    pub(in crate::app_ui) fn finish(
        mut self,
        state: &AppState,
        locale: AppUiLocale,
    ) -> Result<Preview> {
        ensure!(self.ready(), "worker is still running");
        let values = self
            .handle
            .take()
            .context("missing worker")?
            .join()
            .map_err(|_| anyhow::anyhow!("extension thread stopped"))?
            .map_err(|e| anyhow::anyhow!("extension worker: {e:?}"))?;
        ensure!(!self.cancel.load(Ordering::Acquire), "extension cancelled");
        let task = self.task.take().context("consumed extension request")?;
        let proposals = task.request.decode_components(values)?;
        Preview::prepare(
            task.request,
            proposals,
            task.prefix,
            state,
            task.dialog,
            locale,
        )
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // During normal use the event loop reaps only finished threads.
        // On window teardown cancel the process and retain ownership until reaped.
        if let Some(handle) = self.handle.take() {
            self.cancel();
            let _ = handle.join();
        }
    }
}
