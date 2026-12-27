//! Publish a host-owned snapshot outside the project. A dispatched publication
//! survives reload and Undo. Neither OS handles nor paths go to a guest.
use super::{
    activity::{Outcome, Receipt},
    admission::FILES,
    manifest::Permission,
    review, AppState, AppUiLocale, Invocation, Uuid,
};
use anyhow::{ensure, Result};
use mondrian_platform::{FileDialogOutcome, FileFilter, PlatformService};
use mondrian_storage::{
    write_durable_file_atomically_with_mode, FilePublicationFailure, FilePublicationMode,
};
use std::{
    path::Path,
    thread::{self, JoinHandle},
};

pub(in crate::app_ui) struct SaveRequest {
    call: Invocation,
    document: Document,
}

pub(super) enum Document {
    Settings(String),
    ShotList(String),
}

pub(in crate::app_ui) struct Publication(JoinHandle<Result<(), FilePublicationFailure>>, Receipt);

impl SaveRequest {
    pub(super) fn new(call: Invocation, document: Document) -> Self {
        Self { call, document }
    }

    pub(in crate::app_ui) fn start(
        self,
        state: &AppState,
        dialog: Option<Uuid>,
        locale: AppUiLocale,
        platform: &dyn PlatformService,
    ) -> Result<Option<Publication>> {
        self.call.check(state, dialog)?;
        let permit = FILES.acquire()?;
        let labels = review::labels(locale)?;
        let (label, filename, json) = match self.document {
            Document::Settings(json) => ("extension-save-settings", "shot-settings.json", json),
            Document::ShotList(json) => ("extension-save-shot-list", "shot-list.json", json),
        };
        let title = format!("{} · {}", labels.text(label), self.call.key);
        let FileDialogOutcome::Selected(path) = platform.save_file_dialog(
            &title,
            filename,
            &[FileFilter::new("JSON", vec!["json"])],
        )?
        else {
            return Ok(None);
        };
        validate_target(&path, "json")?;
        // The picker can run a nested event loop. Revalidate the exact
        // activation, session, author generation and ordered selection.
        let receipt = self.call.admit_service(state, dialog, Permission::Save)?;
        // After dispatch only a user-approved external save remains. It has
        // no callback into the project, and reload/Undo cannot retract it.
        let handle = thread::Builder::new().name("extension-save".into()).spawn(move || {
            let _permit = permit;
            write_durable_file_atomically_with_mode(
                &path,
                json.as_bytes(),
                FilePublicationMode::CreateNew,
            )
            .map(|_| ())
        })?;
        Ok(Some(Publication(handle, receipt)))
    }
}

pub(super) fn validate_target(path: &Path, extension: &str) -> Result<()> {
    ensure!(
        path.is_absolute()
            && path.extension().is_some_and(|e| e.eq_ignore_ascii_case(extension))
            && !path.components().any(|c| c == std::path::Component::ParentDir),
        "select a local .{extension} file"
    );
    #[cfg(windows)]
    ensure!(
        !path.components().any(
            |c| matches!(c, std::path::Component::Normal(s) if s.as_encoded_bytes().contains(&b':'))
        ),
        "alternate file streams are not supported"
    );
    Ok(())
}

impl Publication {
    pub(in crate::app_ui) fn finished(&self) -> bool {
        self.0.is_finished()
    }

    // Never include the selected path or filesystem error text in a report.
    pub(in crate::app_ui) fn finish(self) -> Result<(), &'static str> {
        let (outcome, result) = match self.0.join() {
            Ok(Ok(())) => (Outcome::Completed, Ok(())),
            Ok(Err(FilePublicationFailure::BeforeNamespace(_))) => {
                (Outcome::Failed, Err("status-extension-save-failed"))
            }
            Ok(Err(FilePublicationFailure::DurabilityUnconfirmed(_))) => (
                Outcome::Unconfirmed,
                Err("status-extension-save-durability"),
            ),
            Ok(Err(FilePublicationFailure::NamespaceIndeterminate(_))) | Err(_) => {
                (Outcome::Unconfirmed, Err("status-extension-save-unknown"))
            }
        };
        self.1.finish(outcome);
        result
    }
}

// The clipboard and filesystem can stall independently. A pending copy
// must not occupy a file slot, and a disconnected volume must not block copy.
pub(in crate::app_ui) struct CopyPublication(
    JoinHandle<Result<(), mondrian_platform::ClipboardError>>,
    Receipt,
);

pub(in crate::app_ui) struct CopyRequest {
    call: Invocation,
    text: String,
}

impl CopyRequest {
    pub(super) fn new(call: Invocation, text: String) -> Self {
        Self { call, text }
    }

    pub(in crate::app_ui) fn start(
        self,
        state: &AppState,
        dialog: Option<Uuid>,
        platform: &dyn PlatformService,
    ) -> Result<CopyPublication> {
        self.call.check(state, dialog)?;
        let permit = super::admission::CLIPBOARD.acquire()?;
        let write = platform
            .clipboard_writer()
            .map_err(|_| anyhow::anyhow!("clipboard unavailable"))?;
        let receipt = self.call.admit_service(state, dialog, Permission::Copy)?;
        let text = self.text;
        let worker = thread::Builder::new().name("extension-copy".into()).spawn(move || {
            let _permit = permit;
            write(&text)
        })?;
        Ok(CopyPublication(worker, receipt))
    }
}

impl CopyPublication {
    pub(in crate::app_ui) fn poll(slot: &mut Option<Self>) -> Option<Result<(), &'static str>> {
        if !slot.as_ref()?.0.is_finished() {
            return None;
        }
        let Self(handle, receipt) = slot.take()?;
        Some(match handle.join() {
            Ok(Ok(())) => {
                receipt.finish(Outcome::Completed);
                Ok(())
            }
            Ok(Err(_)) | Err(_) => {
                receipt.finish(Outcome::Unconfirmed);
                Err("status-extension-copy-failed")
            }
        })
    }
}
