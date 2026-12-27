//! Background restoration and standard-directory discovery of native audio plugins.
//!
//! Discovery is bounded in a domain-owned thread; plugin code loads only in
//! its format-specific isolated discovery child.

use crate::app::AppMessage;
use mondrian_core::ExecutionCancellationToken;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use mondrian_audio::{
    InstalledClapAudioProcessorSpecResolver, InstalledVst3AudioProcessorSpecResolver,
};

use super::native_audio_plugin::{NativeAudioPluginFormat, NativeAudioPluginSelection};
use super::AppState;

mod standard_paths;

struct RestoreResult {
    selection: NativeAudioPluginSelection,
    result: Result<usize, String>,
    scanned: bool,
}

pub(super) struct NativeAudioCatalogRestore {
    receiver: Receiver<RestoreResult>,
    worker: Option<JoinHandle<()>>,
    cancellation: ExecutionCancellationToken,
    succeeded: usize,
    failed: usize,
    discovered: bool,
}

impl Drop for NativeAudioCatalogRestore {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

impl AppState {
    /// Restore saved native binaries, then discover any standard installations.
    pub(crate) fn schedule_native_audio_catalog_restore(
        &mut self,
        selections: Vec<NativeAudioPluginSelection>,
    ) {
        self.start_native_audio_catalog_discovery(selections, standard_paths::roots());
    }

    fn start_native_audio_catalog_discovery(
        &mut self,
        selections: Vec<NativeAudioPluginSelection>,
        roots: Vec<(NativeAudioPluginFormat, PathBuf)>,
    ) {
        if selections.is_empty() && roots.is_empty() {
            return;
        }
        if self.native_audio_restore.is_some() {
            return;
        }
        let clap = self.clap_catalog.clone();
        let vst3 = self.vst3_catalog.clone();
        let (sender, receiver) = mpsc::channel();
        let cancellation = ExecutionCancellationToken::new();
        let worker_cancellation = cancellation.clone();
        let worker =
            thread::Builder::new().name("mondrian-native-audio-discovery".to_owned()).spawn(
                move || restore_plugins(selections, roots, clap, vst3, worker_cancellation, sender),
            );
        match worker {
            Ok(worker) => {
                self.native_audio_restore = Some(NativeAudioCatalogRestore {
                    receiver,
                    worker: Some(worker),
                    cancellation,
                    succeeded: 0,
                    failed: 0,
                    discovered: false,
                });
            }
            Err(error) => self.set_status_hint(
                AppMessage::new("status-native-audio-restore-failed")
                    .with_text("error", error.to_string()),
                true,
            ),
        }
    }

    pub(crate) fn cancel_native_audio_catalog_restore(&self) {
        if let Some(restore) = &self.native_audio_restore {
            restore.cancellation.cancel();
        }
    }

    pub(crate) fn finish_native_audio_catalog_restore_until(&mut self, deadline: Instant) -> bool {
        let Some(restore) = &mut self.native_audio_restore else {
            return true;
        };
        restore.cancellation.cancel();
        if let Some(worker) = &restore.worker {
            while !worker.is_finished() {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return false;
                }
                thread::sleep(remaining.min(Duration::from_millis(2)));
            }
        }
        let joined = restore.worker.take().is_none_or(|worker| worker.join().is_ok());
        self.native_audio_restore = None;
        joined
    }

    /// Publish completed discovery results and refresh audio once new plugins exist.
    pub(crate) fn poll_native_audio_catalog_restore(&mut self) -> bool {
        let Some(mut restore) = self.native_audio_restore.take() else {
            return false;
        };
        let mut changed = false;
        let mut restored_plugins = false;
        let mut found_plugins = false;
        let mut finished = false;
        loop {
            match restore.receiver.try_recv() {
                Ok(RestoreResult { selection, result, scanned }) => {
                    changed = true;
                    match result {
                        Ok(count) => {
                            restore.succeeded += usize::from(count > 0 || !scanned);
                            found_plugins |= count > 0;
                            restored_plugins |= !scanned && count > 0;
                            restore.discovered |= scanned && count > 0;
                        }
                        Err(error) => {
                            restore.failed += 1;
                            tracing::warn!(path = %selection.path.display(), format = ?selection.format, %error, "native audio plugin discovery failed");
                        }
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    finished = true;
                    break;
                }
            }
        }
        if found_plugins {
            self.audio_input_observations.invalidate();
        }
        // Published scan entries can populate insertion menus immediately.
        // An existing playback binding already resolved its native owners.
        let retry_unavailable =
            finished && restore.discovered && self.audio_playback_author_binding.is_none();
        if (restored_plugins || retry_unavailable) && self.active_sequence().is_some() {
            self.reconcile_audio_after_committed_authoring_change("native_audio_catalog_restore");
        }
        if finished {
            let panicked = restore.worker.take().is_some_and(|worker| worker.join().is_err());
            if panicked {
                restore.failed += 1;
            }
            if restore.failed > 0 {
                self.set_status_hint(
                    AppMessage::new("status-audio-restored-partial")
                        .with_count("available", restore.succeeded)
                        .with_count("failed", restore.failed),
                    true,
                );
            } else if restore.succeeded > 0
                && !self.status_hint.as_ref().is_some_and(|(_, is_error)| *is_error)
            {
                self.set_status_hint(
                    AppMessage::new("status-audio-restored").with_count("count", restore.succeeded),
                    false,
                );
            }
            changed = true;
        } else {
            self.native_audio_restore = Some(restore);
        }
        changed
    }
}

fn restore_plugins(
    selections: Vec<NativeAudioPluginSelection>,
    roots: Vec<(NativeAudioPluginFormat, PathBuf)>,
    clap: Option<Arc<InstalledClapAudioProcessorSpecResolver>>,
    vst3: Option<Arc<InstalledVst3AudioProcessorSpecResolver>>,
    cancellation: ExecutionCancellationToken,
    sender: mpsc::Sender<RestoreResult>,
) {
    let install = |selection: NativeAudioPluginSelection, scanned| {
        if cancellation.is_canceled() {
            return false;
        }
        let result = match selection.format {
            NativeAudioPluginFormat::Clap => clap
                .as_ref()
                .ok_or_else(|| "CLAP catalog unavailable".to_owned())
                .and_then(|catalog| {
                    catalog
                        .install_discovered_library(selection.path.clone(), scanned, &cancellation)
                        .map(|descriptors| descriptors.len())
                        .map_err(|error| error.to_string())
                }),
            NativeAudioPluginFormat::Vst3 => vst3
                .as_ref()
                .ok_or_else(|| "VST3 catalog unavailable".to_owned())
                .and_then(|catalog| {
                    catalog
                        .install_discovered_plugin(selection.path.clone(), scanned, &cancellation)
                        .map(|descriptors| descriptors.len())
                        .map_err(|error| error.to_string())
                }),
        };
        !cancellation.is_canceled()
            && sender.send(RestoreResult { selection, result, scanned }).is_ok()
    };
    let mut explicit = HashSet::new();
    for selection in selections {
        if let Ok(path) = selection.path.canonicalize() {
            explicit.insert((selection.format, path));
        }
        if !install(selection, false) {
            return;
        }
    }
    if !cancellation.is_canceled() {
        let roots = roots
            .into_iter()
            .filter(|(format, _)| match format {
                NativeAudioPluginFormat::Clap => clap.is_some(),
                NativeAudioPluginFormat::Vst3 => vst3.is_some(),
            })
            .collect();
        standard_paths::visit(
            roots,
            || cancellation.is_canceled(),
            |selection| {
                explicit.contains(&(selection.format, selection.path.clone()))
                    || install(selection, true)
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires the normal Product and released CLAP and VST3 plugins"]
    fn discovered_native_plugins_reach_the_original_product_catalogs() {
        let path = |key| PathBuf::from(std::env::var_os(key).expect(key));
        let worker = path("MONDRIAN_VST3_TEST_HELPER");
        let clap_library = path("MONDRIAN_SCAN_CLAP_LIBRARY");
        let vst3_bundle = path("MONDRIAN_SCAN_VST3_PLUGIN");
        let broken = tempfile::tempdir().unwrap();
        std::fs::write(broken.path().join("broken.clap"), b"not a native plugin").unwrap();
        let clap = Arc::new(InstalledClapAudioProcessorSpecResolver::new(worker.clone()).unwrap());
        let vst3 = Arc::new(InstalledVst3AudioProcessorSpecResolver::new(worker).unwrap());
        let mut state = AppState::with_native_audio_catalogs(clap, vst3);
        let generation = state.project_author_generation();
        state.start_native_audio_catalog_discovery(
            Vec::new(),
            vec![
                (NativeAudioPluginFormat::Clap, broken.path().to_path_buf()),
                (NativeAudioPluginFormat::Clap, clap_library),
                (NativeAudioPluginFormat::Vst3, vst3_bundle),
            ],
        );

        let deadline = Instant::now() + Duration::from_secs(20);
        while state.native_audio_restore.is_some() {
            state.poll_native_audio_catalog_restore();
            assert!(
                Instant::now() < deadline,
                "standard-path discovery did not settle"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!state.installed_clap_processors().unwrap().is_empty());
        assert!(!state.installed_vst3_processors().unwrap().is_empty());
        assert_eq!(state.project_author_generation(), generation);
    }

    #[test]
    fn missing_saved_library_finishes_without_project_mutation() {
        let mut state = AppState::new();
        let generation = state.project_author_generation();
        let missing = std::env::temp_dir().join(format!(
            "mondrian-clap-restore-missing-{}.dll",
            mondrian_core::ProjectId::new()
        ));
        state.start_native_audio_catalog_discovery(
            vec![
                NativeAudioPluginSelection {
                    format: NativeAudioPluginFormat::Clap,
                    path: missing.clone(),
                },
                NativeAudioPluginSelection {
                    format: NativeAudioPluginFormat::Vst3,
                    path: missing,
                },
            ],
            Vec::new(),
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        while state.native_audio_restore.is_some() && Instant::now() < deadline {
            state.poll_native_audio_catalog_restore();
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            state.native_audio_restore.is_none(),
            "restore worker must finish"
        );
        assert_eq!(state.project_author_generation(), generation);
        assert!(state.installed_clap_processors().expect("catalog").is_empty());
        assert!(state.installed_vst3_processors().expect("catalog").is_empty());
        assert!(state.status_hint.as_ref().is_some_and(|(_, is_error)| *is_error));
    }
}
