//! The signed inventory owns both current and retained revision references.
//! A machine-local store shares only bytes, never a grant or execution context.
use super::{
    manifest::Inventory,
    provider::{self, Worker},
    storage::{self, Source},
};
use anyhow::{ensure, Context, Result};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

const STORE_MAX: u64 = 2 * 1024 * 1024 * 1024;
const STAGING_PREFIX: &str = ".stage-";
const STAGING_RANDOM: usize = 12;

fn abandoned_stage(name: &str) -> bool {
    name.strip_prefix(STAGING_PREFIX).is_some_and(|suffix| {
        suffix.len() == STAGING_RANDOM && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

fn is_reparse(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x0400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn directory(inventory: &Path, create: bool) -> Result<Option<PathBuf>> {
    let dir = inventory
        .parent()
        .context("missing extension directory")?
        .join("runtime-images");
    if create {
        match fs::create_dir(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    match fs::symlink_metadata(&dir) {
        Ok(metadata) => {
            ensure!(
                metadata.is_dir() && !is_reparse(&metadata),
                "invalid runtime store"
            );
            Ok(Some(dir))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn bytes(path: &Path) -> Result<Option<u64>> {
    match fs::symlink_metadata(path) {
        Ok(m) => {
            ensure!(m.is_file() && !is_reparse(&m), "invalid stored image");
            Ok(Some(m.len()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn stored_bytes(inventory: &Path, worker: &Worker) -> Result<Option<u64>> {
    let Some(dir) = directory(inventory, false)? else {
        return Ok(None);
    };
    bytes(&dir.join(&worker.blake3))
}

fn references(inventory: &Inventory) -> BTreeSet<&str> {
    inventory
        .packages
        .iter()
        .flat_map(|item| std::iter::once(&item.package).chain(item.previous.iter()))
        .filter_map(|p| p.runtime_provider.as_ref()?.inspect().worker)
        .map(|worker| worker.blake3.as_str())
        .collect()
}

// Caller owns the inventory writer lock. Only names that are managed digests
// are eligible for removal. Unknown entries are never touched.
pub(super) fn prune_locked(path: &Path, inventory: &Inventory) -> Result<usize> {
    let Some(dir) = directory(path, false)? else {
        return Ok(0);
    };
    let referenced = references(inventory);
    let mut removed = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(name) = name.to_str()
            && (abandoned_stage(name)
                || (provider::image_digest(name) && !referenced.contains(name)))
            && bytes(&entry.path())?.is_some()
        {
            fs::remove_file(entry.path())?;
            removed += 1;
        }
    }
    Ok(removed)
}

pub(super) fn prune(path: &Path, source: Source, inventory: &Inventory) -> Result<usize> {
    let _lock = storage::guard_source(path, source)?;
    prune_locked(path, inventory)
}

// Import explicitly. Under the same lock as manifest publication, the
// caller's signed target is still current. Publish only the exact verified
// copy. The source file/path may be replaced or removed after this call.
pub(super) fn stage(
    path: &Path,
    source: Source,
    inventory: &Inventory,
    worker: &Worker,
    input: &Path,
    stop: &AtomicBool,
) -> Result<u64> {
    let _lock = storage::guard_source(path, source)?;
    ensure!(!stop.load(Ordering::Acquire), "image import cancelled");
    ensure!(
        references(inventory).contains(worker.blake3.as_str()),
        "unreferenced worker"
    );
    prune_locked(path, inventory)?;
    let dir = directory(path, true)?.context("missing runtime store")?;
    let target = dir.join(&worker.blake3);

    let mut retained = 0u64;
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        if entry.path() != target
            && entry.file_name().to_str().is_some_and(provider::image_digest)
            && let Some(size) = bytes(&entry.path())?
        {
            retained = retained.saturating_add(size);
        }
    }
    let room = STORE_MAX.saturating_sub(retained).min(provider::MAX_IMAGE);
    // Temporary files are outside the set of published digest names and
    // cleaned by their owner even when verification fails.
    let mut candidate = tempfile::Builder::new()
        .prefix(STAGING_PREFIX)
        .rand_bytes(STAGING_RANDOM)
        .tempfile_in(&dir)?;
    let length = storage::copy_bounded(input, room, candidate.as_file_mut())?;
    ensure!(!stop.load(Ordering::Acquire), "image import cancelled");
    candidate.as_file().sync_all()?;
    ensure!(
        worker.verify_file(candidate.path())? == length,
        "changed staged image"
    );
    if bytes(&target)?.is_some() && worker.verify_file(&target).is_ok() {
        return Ok(length);
    }
    ensure!(!stop.load(Ordering::Acquire), "image import cancelled");
    candidate.persist(&target).map_err(|e| e.error)?;
    Ok(length)
}

// A process receives a private verified copy, never an execution handle to
// the shared store. Its lifetime is tied to the supervisor that owns it.
pub(super) struct LaunchImage {
    _directory: tempfile::TempDir,
    pub image: PathBuf,
    pub directory: PathBuf,
}

pub(super) fn materialize(
    path: &Path,
    source: Source,
    inventory: &Inventory,
    worker: &Worker,
) -> Result<LaunchImage> {
    let _guard = storage::guard_source(path, source)?;
    ensure!(
        references(inventory).contains(worker.blake3.as_str()),
        "unreferenced worker"
    );
    let store = directory(path, false)?.context("runtime image not installed")?;
    let lease = tempfile::Builder::new().prefix("mondrian-native-").tempdir()?;
    #[cfg(target_os = "macos")]
    let directory = lease.path().canonicalize()?;
    #[cfg(not(target_os = "macos"))]
    let directory = std::path::absolute(lease.path())?;
    let image = directory.join(if cfg!(windows) {
        "worker.exe"
    } else {
        "worker"
    });
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&image)?;
    let length =
        storage::copy_bounded(&store.join(&worker.blake3), provider::MAX_IMAGE, &mut file)?;
    file.sync_all()?;
    drop(file);
    ensure!(
        worker.verify_file(&image)? == length,
        "runtime image changed"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&image, fs::Permissions::from_mode(0o500))?;
    }
    Ok(LaunchImage { _directory: lease, image, directory })
}
