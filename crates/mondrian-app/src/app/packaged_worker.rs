//! Discovery of the packaged product executable used by hidden worker modes.
//!
//! Preview demux and media probing are two real Adapters at this seam. They
//! share executable discovery while retaining independent protocols,
//! lifecycles, cancellation, and evidence.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub(crate) enum PackagedWorkerDiscoveryError {
    #[error("configured {purpose} worker does not exist: {path}")]
    ConfiguredPathMissing {
        purpose: &'static str,
        path: PathBuf,
    },
    #[error("configured {purpose} worker must be absolute: {path}")]
    ConfiguredPathRelative {
        purpose: &'static str,
        path: PathBuf,
    },
    #[error("cannot resolve the current product executable for {purpose}: {source}")]
    CurrentExecutable {
        purpose: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error(
        "packaged {purpose} worker is unavailable beside current executable {current_executable}"
    )]
    ProductExecutableMissing {
        purpose: &'static str,
        current_executable: PathBuf,
    },
}

const AUDIO_WORKER: &str = "mondrian-audio-worker";
const OPENFX_WORKER: &str = "mondrian-openfx-worker";

fn worker_sibling(product: &Path, name: &str) -> PathBuf {
    product.with_file_name(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

pub(super) fn select_native_audio_worker(product: PathBuf) -> PathBuf {
    select_plugin_worker(product, AUDIO_WORKER)
}

fn select_plugin_worker(product: PathBuf, name: &str) -> PathBuf {
    let worker = worker_sibling(&product, name);
    if worker.is_file() {
        worker
    } else {
        // Cargo can build only the editor executable. Its private modes
        // call the same dispatcher and preserve standalone development runs.
        tracing::debug!(?worker, "plugin worker absent in standalone build");
        product
    }
}

/// Extension code always needs a separate executable. Never use the editor
/// fallback or an environment override for this path.
pub(crate) fn extension_worker_path() -> io::Result<PathBuf> {
    let product = std::env::current_exe()?;
    #[cfg(test)]
    let product = if product.parent().and_then(Path::file_name).is_some_and(|p| p == "deps") {
        product.parent().unwrap().to_owned()
    } else {
        product
    };
    Ok(worker_sibling(
        &product,
        mondrian_extension_runtime::WORKER_NAME,
    ))
}

/// Packaging requires every companion, including the separate interpreter.
pub fn verify_plugin_workers() -> io::Result<()> {
    let product = std::env::current_exe()?;
    // A successful exit alone also accepts swapped or obsolete companions.
    // Check the processing wire here. Session handshakes still own negotiation.
    for (name, version) in [
        (
            AUDIO_WORKER,
            mondrian_audio::AUDIO_PROCESSOR_PROTOCOL_VERSION,
        ),
        (
            OPENFX_WORKER,
            u32::from(crate::openfx_host::OPENFX_RESIDENT_PROTOCOL_VERSION),
        ),
        (
            mondrian_extension_runtime::WORKER_NAME,
            mondrian_extension_runtime::PROTOCOL_VERSION,
        ),
    ] {
        let path = worker_sibling(&product, name);
        let expected = format!("{name}/{version}");
        let output = mondrian_media::run_supervised_command(
            Command::new(&path).args(["--verify-runtime", "--worker"]),
            None,
            mondrian_media::SupervisedProcessPolicy {
                deadline: Some(std::time::Instant::now() + Duration::from_secs(30)),
                stdout: mondrian_media::SupervisedStreamCapture::Head {
                    limit_bytes: 128,
                    reject_excess: true,
                },
                ..Default::default()
            },
            &mondrian_core::ExecutionCancellationToken::new(),
        )
        .map_err(|error| io::Error::other(format!("cannot verify {}: {error}", path.display())))?;
        if !output.status.success() || output.stdout != expected.as_bytes() {
            return Err(io::Error::other(format!(
                "{} returned {} with {:?}, expected {expected}",
                path.display(),
                output.status,
                String::from_utf8_lossy(&output.stdout),
            )));
        }
    }
    Ok(())
}

/// Maximum product time admitted for one physical media Probe Helper.
pub(crate) const MEDIA_PROBE_TIMEOUT: Duration = Duration::from_secs(120);

pub(super) fn discover_openfx_worker() -> Result<PathBuf, PackagedWorkerDiscoveryError> {
    let path = discover_required_packaged_app_worker(
        "MONDRIAN_OPENFX_WORKER_PATH",
        "OpenFX",
        Some(OPENFX_WORKER),
    )?;
    if !path.is_absolute() {
        return Err(PackagedWorkerDiscoveryError::ConfiguredPathRelative {
            purpose: "OpenFX",
            path,
        });
    }
    Ok(path)
}

pub(crate) fn discover_preview_demux_worker() -> Result<PathBuf, PackagedWorkerDiscoveryError> {
    if let Some(path) = mondrian_media::qualified_media_helper_path() {
        return Ok(path);
    }
    discover_required_packaged_app_worker(
        "MONDRIAN_PREVIEW_DEMUX_WORKER_PATH",
        "Preview demux",
        None,
    )
}

pub(crate) fn discover_media_probe_worker() -> Option<PathBuf> {
    discover_packaged_app_worker("MONDRIAN_MEDIA_PROBE_WORKER_PATH", "media probe")
}

fn discover_packaged_app_worker(override_environment: &str, purpose: &str) -> Option<PathBuf> {
    if let Some(path) = mondrian_media::qualified_media_helper_path() {
        return Some(path);
    }
    if let Some(path) = std::env::var_os(override_environment) {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
        tracing::warn!(
            path = %path.display(),
            purpose,
            "configured packaged worker does not exist; continuing product executable discovery"
        );
    }

    let current = std::env::current_exe().ok()?;
    if current.file_stem().is_some_and(|name| name.eq_ignore_ascii_case("mondrian")) {
        return Some(current);
    }

    // Cargo tests and validation binaries live either beside the product
    // executable or in target/{profile}/deps. The product binary implements
    // every hidden worker mode so its FFmpeg ABI and private runtime closure
    // remain identical to the App process.
    let directory = current.parent()?;
    let profile_directory = executable_profile_directory(directory);
    let candidate = profile_directory.join(format!("mondrian{}", std::env::consts::EXE_SUFFIX));
    candidate.is_file().then_some(candidate)
}

fn discover_required_packaged_app_worker(
    override_environment: &str,
    purpose: &'static str,
    companion: Option<&str>,
) -> Result<PathBuf, PackagedWorkerDiscoveryError> {
    // An explicitly qualified image or configured helper is an exact path.
    // Only default product discovery may substitute an installed sibling.
    if let Some(path) = mondrian_media::qualified_media_helper_path() {
        return Ok(path);
    }
    if let Some(path) = std::env::var_os(override_environment) {
        let path = PathBuf::from(path);
        return path
            .is_file()
            .then_some(path.clone())
            .ok_or(PackagedWorkerDiscoveryError::ConfiguredPathMissing { purpose, path });
    }

    let select = |product| match companion {
        Some(name) => select_plugin_worker(product, name),
        None => product,
    };
    let current = std::env::current_exe()
        .map_err(|source| PackagedWorkerDiscoveryError::CurrentExecutable { purpose, source })?;
    if current.file_stem().is_some_and(|name| name.eq_ignore_ascii_case("mondrian")) {
        return Ok(select(current));
    }

    let Some(directory) = current.parent() else {
        return Err(PackagedWorkerDiscoveryError::ProductExecutableMissing {
            purpose,
            current_executable: current,
        });
    };
    let profile_directory = executable_profile_directory(directory);
    let candidate = profile_directory.join(format!("mondrian{}", std::env::consts::EXE_SUFFIX));
    candidate.is_file().then(|| select(candidate)).ok_or(
        PackagedWorkerDiscoveryError::ProductExecutableMissing {
            purpose,
            current_executable: current,
        },
    )
}

fn executable_profile_directory(directory: &Path) -> &Path {
    if directory.file_name().is_some_and(|name| name == "deps" || name == "examples") {
        directory.parent().unwrap_or(directory)
    } else {
        directory
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_audio_worker_uses_the_installed_sibling_when_present() {
        let directory = tempfile::tempdir().expect("temporary installation directory");
        let product = directory.path().join(format!("mondrian{}", std::env::consts::EXE_SUFFIX));
        let expected = directory.path().join(format!(
            "mondrian-audio-worker{}",
            std::env::consts::EXE_SUFFIX
        ));
        assert_eq!(select_native_audio_worker(product.clone()), product);
        std::fs::File::create(&expected).expect("installed worker fixture");
        assert_eq!(select_native_audio_worker(product), expected);
    }

    #[test]
    fn openfx_worker_does_not_select_the_audio_companion() {
        let directory = tempfile::tempdir().unwrap();
        let product = directory.path().join(format!("mondrian{}", std::env::consts::EXE_SUFFIX));
        std::fs::File::create(worker_sibling(&product, AUDIO_WORKER)).unwrap();
        assert_eq!(
            select_plugin_worker(product.clone(), OPENFX_WORKER),
            product
        );
        let expected = directory.path().join(format!(
            "mondrian-openfx-worker{}",
            std::env::consts::EXE_SUFFIX
        ));
        std::fs::File::create(&expected).unwrap();
        assert_eq!(select_plugin_worker(product, OPENFX_WORKER), expected);
    }

    #[test]
    fn cargo_test_and_example_directories_share_the_product_profile_root() {
        let profile = Path::new("target").join("debug");
        assert_eq!(executable_profile_directory(&profile.join("deps")), profile);
        assert_eq!(
            executable_profile_directory(&profile.join("examples")),
            profile
        );
        assert_eq!(executable_profile_directory(&profile), profile);
    }

    #[test]
    fn missing_override_does_not_become_worker_authority() {
        let variable = format!("MONDRIAN_TEST_MISSING_WORKER_{}", std::process::id());
        // SAFETY: this unique variable is not observed by another test or any
        // production module.
        unsafe { std::env::set_var(&variable, "definitely/missing/mondrian-worker") };
        let worker = discover_packaged_app_worker(&variable, "test");
        // Discovery may still find an actually built product sibling. The
        // configured missing path itself must never be returned as authority.
        assert!(worker
            .as_deref()
            .is_none_or(|path| path != std::path::Path::new("definitely/missing/mondrian-worker")));
        // SAFETY: restore the unique process environment key after the test.
        unsafe { std::env::remove_var(variable) };
    }

    #[test]
    fn required_worker_rejects_a_missing_configured_path_without_fallback() {
        let variable = format!(
            "MONDRIAN_TEST_REQUIRED_MISSING_WORKER_{}",
            std::process::id()
        );
        // SAFETY: this unique variable is not observed by another test or any
        // production module.
        unsafe { std::env::set_var(&variable, "definitely/missing/mondrian-worker") };
        let result =
            discover_required_packaged_app_worker(&variable, "test worker", Some(OPENFX_WORKER));
        // SAFETY: restore the unique process environment key after the test.
        unsafe { std::env::remove_var(variable) };

        assert!(matches!(
            result,
            Err(PackagedWorkerDiscoveryError::ConfiguredPathMissing { purpose: "test worker", .. })
        ));
    }
}
