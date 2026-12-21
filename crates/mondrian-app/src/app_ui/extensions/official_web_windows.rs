//! Host-managed, versioned official Windows Web engine. An extension can
//! never choose an executable path or supply the expected artifact identity.
mod download;

use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{BufReader, Read, Seek, SeekFrom, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, Weak,
    },
};

#[derive(Clone, Copy, serde::Serialize)]
pub(super) struct Release {
    pub version: &'static str,
    pub arch: &'static str,
    pub archive_bytes: u64,
    pub expanded_bytes: u64,
    pub files: usize,
    pub archive_sha256: &'static str,
    pub tree_sha256: &'static str,
}

// The preferred release comes first. Rollback targets are current
// maintained upstream release lines, each independently verified.
pub(super) fn releases() -> &'static [Release] {
    const X64: [Release; 2] = [
        Release {
            version: "45.8.2",
            arch: "x64",
            archive_bytes: 158598101,
            expanded_bytes: 375096692,
            files: 73,
            archive_sha256: "995589212d0daceb6e37e828dcc565765c343aba9bf2b7acbc4f912c8b1be3b3",
            tree_sha256: "d5dafca32826609ad7cb88d97df07720e793a4d5615499aaaa6ae49002beb64b",
        },
        Release {
            version: "44.13.3",
            arch: "x64",
            archive_bytes: 158841923,
            expanded_bytes: 386889405,
            files: 73,
            archive_sha256: "0f3c0bc3c1b41eece303c88aa87755c7368b3394cba0d643079a45b4d5b23ced",
            tree_sha256: "12db16d29e68cac5f66a49d646e81cb28bae866bc8f99a3c486d8b8b9632780d",
        },
    ];
    const ARM64: [Release; 2] = [
        Release {
            version: "45.8.2",
            arch: "arm64",
            archive_bytes: 156279973,
            expanded_bytes: 373727108,
            files: 73,
            archive_sha256: "5d12016a128e277d8f765daccd6102ceae349f526b6f77879fb7b75fe8a55e94",
            tree_sha256: "099273286584d89db13e5745ca30d9d058cc674411c5dd6d11921e44ad95f180",
        },
        Release {
            version: "44.13.3",
            arch: "arm64",
            archive_bytes: 156851824,
            expanded_bytes: 385343661,
            files: 73,
            archive_sha256: "48f255a0d40116e9596769e2b109dfcb710e30ff7819febff3182abe410ae333",
            tree_sha256: "a0c6358ba17db0e76ab20b192d054b9b283eb608b0672a69c58eef7bba6b935c",
        },
    ];
    match std::env::consts::ARCH {
        "x86_64" => &X64,
        "aarch64" => &ARM64,
        _ => &[],
    }
}

pub(super) fn release(version: Option<&str>) -> Option<&'static Release> {
    match version {
        Some(id) => releases().iter().find(|release| release.version == id),
        None => releases().first(),
    }
}

impl Release {
    fn key(&self) -> String {
        format!("electron-{}-{}", self.version, self.arch)
    }

    pub(super) fn url(&self) -> String {
        format!(
            "https://github.com/electron/electron/releases/download/v{0}/electron-v{0}-win32-{1}.zip",
            self.version, self.arch
        )
    }
}

const STORE: &str = "runtime-web";
const TREE_DOMAIN: &[u8] = b"mondrian.web.runtime.v1\0";
const REPARSE_POINT: u32 = 0x400;
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const BACKUP_SEMANTICS: u32 = 0x0200_0000;
const SHARE_READ: u32 = 1;
const SHARE_WRITE: u32 = 2;

fn root(inventory: &Path, create: bool) -> Result<PathBuf> {
    let base = inventory.parent().context("missing runtime data directory")?;
    ensure!(base.is_absolute(), "invalid machine data directory");
    if create {
        fs::create_dir_all(base)?;
    }
    let base = base.canonicalize()?;
    let dir = base.join(STORE);
    if create {
        match fs::create_dir(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    for path in [base.as_path(), dir.as_path()] {
        let metadata = fs::symlink_metadata(path)?;
        ensure!(
            metadata.is_dir() && metadata.file_attributes() & REPARSE_POINT == 0,
            "invalid official runtime store"
        );
    }
    let resolved = dir.canonicalize()?;
    ensure!(
        resolved.parent() == Some(base.as_path()),
        "runtime store escaped its application data directory"
    );
    Ok(resolved)
}

fn check_running(stop: &AtomicBool) -> Result<()> {
    ensure!(
        !stop.load(Ordering::Acquire),
        "official Web runtime operation cancelled"
    );
    Ok(())
}

fn lease_file(root: &Path, release: &Release) -> Result<File> {
    open_lease(&root.join(format!("{}.lock", release.key())))
}

fn download_lock(root: &Path, release: &Release) -> Result<File> {
    let file = open_lease(&root.join(format!("{}.download.lock", release.key())))?;
    file.try_lock().context("official Web archive download already in progress")?;
    Ok(file)
}

fn open_lease(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(OPEN_REPARSE_POINT)
        .share_mode(SHARE_READ | SHARE_WRITE)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.file_attributes() & REPARSE_POINT == 0,
        "invalid runtime lease"
    );
    Ok(file)
}

fn lock(root: &Path, release: &Release, exclusive: bool) -> Result<File> {
    let file = lease_file(root, release)?;
    if exclusive {
        file.try_lock().context("Web runtime is in use or being installed")?;
    } else {
        file.try_lock_shared().context("Web runtime is being changed")?;
    }
    Ok(file)
}

fn checked_name(name: &str) -> Result<PathBuf> {
    ensure!(
        !name.is_empty() && name.len() <= 512 && name.is_ascii(),
        "invalid runtime archive path"
    );
    let mut path = PathBuf::new();
    for part in name.split('/') {
        ensure!(
            !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
                && !part.ends_with('.'),
            "invalid runtime archive path"
        );
        // DOS devices remain reserved even when an extension is supplied.
        let stem = part.split('.').next().unwrap().to_ascii_uppercase();
        let numbered = stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit();
        ensure!(
            !numbered && !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL"),
            "reserved runtime archive path"
        );
        path.push(part);
    }
    Ok(path)
}

fn hash_file(
    file: &mut File,
    size: u64,
    buffer: &mut [u8],
    stop: Option<&AtomicBool>,
) -> Result<[u8; 32]> {
    let mut digest = Sha256::new();
    let mut remaining = size;
    loop {
        if let Some(stop) = stop {
            check_running(stop)?;
        }
        let n = file.read(buffer)?;
        if n == 0 {
            break;
        }
        remaining = remaining.checked_sub(n as u64).context("runtime file grew while verifying")?;
        digest.update(&buffer[..n]);
    }
    ensure!(remaining == 0, "runtime file truncated while verifying");
    Ok(digest.finalize().into())
}

fn hex(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn extract(archive: &mut File, output: &Path, release: &Release, stop: &AtomicBool) -> Result<()> {
    archive.seek(SeekFrom::Start(0))?;
    let mut zip = zip::ZipArchive::new(BufReader::new(archive))?;
    ensure!(
        !zip.has_duplicate_names() && zip.len() <= release.files + 64,
        "invalid runtime archive entries"
    );
    let mut names = BTreeSet::new();
    let mut count = 0;
    let mut total = 0u64;
    let mut buffer = vec![0; 256 * 1024];
    for index in 0..zip.len() {
        check_running(stop)?;
        let mut entry = zip.by_index(index)?;
        ensure!(!entry.is_symlink(), "runtime archive contains a link");
        let directory = entry.is_dir();
        let name = entry.name()?;
        let name = if directory {
            name.strip_suffix('/').context("invalid runtime directory")?
        } else {
            name.as_ref()
        };
        let relative = checked_name(name)?;
        ensure!(
            names.insert(name.to_ascii_lowercase()),
            "duplicate runtime archive path"
        );
        let path = output.join(relative);
        if directory {
            fs::create_dir_all(&path)?;
            continue;
        }
        let bytes = entry.size();
        total = total.checked_add(bytes).context("runtime archive size overflow")?;
        count += 1;
        ensure!(
            count <= release.files && total <= release.expanded_bytes,
            "runtime archive exceeds declared cost"
        );
        fs::create_dir_all(path.parent().context("missing runtime path")?)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .with_context(|| format!("create official runtime file {}", path.display()))?;
        let mut remaining = bytes;
        loop {
            check_running(stop)?;
            let n = entry.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            remaining = remaining
                .checked_sub(n as u64)
                .context("expanded runtime entry exceeds declared size")?;
            file.write_all(&buffer[..n])?;
        }
        ensure!(remaining == 0, "truncated runtime archive entry");
        file.sync_all()
            .with_context(|| format!("flush official runtime file {}", path.display()))?;
    }
    ensure!(
        count == release.files && total == release.expanded_bytes,
        "unexpected runtime archive cost"
    );
    Ok(())
}

fn protected_open(path: &Path, directory: bool, share: u32) -> Result<File> {
    // File handles deny writes and deletion while a runtime is admitted.
    // The outer store and data directory allow other authorized writes.
    let flags = OPEN_REPARSE_POINT | if directory { BACKUP_SEMANTICS } else { 0 };
    let file = OpenOptions::new().read(true).share_mode(share).custom_flags(flags).open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.file_attributes() & REPARSE_POINT == 0
            && if directory {
                metadata.is_dir()
            } else {
                metadata.is_file()
            },
        "invalid runtime artifact"
    );
    Ok(file)
}

fn verify_tree(slot: &Path, release: &Release, stop: Option<&AtomicBool>) -> Result<Vec<File>> {
    let mut handles = Vec::new();
    let mut dirs = vec![slot.to_owned()];
    let mut records = Vec::new();
    let mut total = 0u64;
    let mut buffer = vec![0; 256 * 1024];
    while let Some(dir) = dirs.pop() {
        if let Some(stop) = stop {
            check_running(stop)?;
        }
        handles.push(
            protected_open(&dir, true, SHARE_READ)
                .with_context(|| format!("hold official runtime directory {}", dir.display()))?,
        );
        for entry in fs::read_dir(&dir)
            .with_context(|| format!("list official runtime directory {}", dir.display()))?
        {
            if let Some(stop) = stop {
                check_running(stop)?;
            }
            let path = entry?.path();
            let metadata = fs::symlink_metadata(&path)?;
            ensure!(
                metadata.file_attributes() & REPARSE_POINT == 0,
                "runtime tree contains a link"
            );
            if metadata.is_dir() {
                dirs.push(path);
                ensure!(
                    dirs.len() + handles.len() <= release.files + 64,
                    "runtime directory budget exceeded"
                );
                continue;
            }
            let relative = path
                .strip_prefix(slot)?
                .to_str()
                .context("invalid runtime filename")?
                .replace('\\', "/");
            checked_name(&relative)?;
            let mut file = protected_open(&path, false, SHARE_READ)
                .with_context(|| format!("hold official runtime file {}", path.display()))?;
            let size = file.metadata()?.len();
            total = total.checked_add(size).context("runtime tree exceeds size budget")?;
            ensure!(
                total <= release.expanded_bytes && records.len() < release.files,
                "unexpected runtime tree cost"
            );
            let digest = hash_file(&mut file, size, &mut buffer, stop)?;
            records.push((relative, size, digest));
            handles.push(file);
        }
    }
    ensure!(
        records.len() == release.files && total == release.expanded_bytes,
        "unexpected runtime tree extent"
    );
    records.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let mut tree = Sha256::new();
    tree.update(TREE_DOMAIN);
    for (name, bytes, digest) in records {
        tree.update((name.len() as u32).to_le_bytes());
        tree.update(name.as_bytes());
        tree.update(bytes.to_le_bytes());
        tree.update(digest);
    }
    ensure!(
        format!("{:x}", tree.finalize()) == release.tree_sha256,
        "official Web runtime integrity mismatch"
    );
    Ok(handles)
}

pub(super) struct VerifiedRuntime {
    directory: PathBuf,
    _lease: File,
    _handles: Vec<File>,
}

impl VerifiedRuntime {
    pub(super) fn executable(&self) -> PathBuf {
        self.directory.join("electron.exe")
    }
}

static LIVE: Mutex<Vec<Weak<VerifiedRuntime>>> = Mutex::new(Vec::new());

pub(super) fn acquire(
    inventory: &Path,
    version: Option<&str>,
    stop: Option<&AtomicBool>,
) -> Result<Arc<VerifiedRuntime>> {
    if let Some(stop) = stop {
        check_running(stop)?;
    }
    let release = release(version).context("official Web release unavailable for this platform")?;
    let root = root(inventory, false).context("official Web runtime is not installed")?;
    let directory = root.join(release.key());
    let mut cache =
        LIVE.lock().map_err(|_| anyhow::anyhow!("official Web runtime lock poisoned"))?;
    if let Some(stop) = stop {
        check_running(stop)?;
    }
    cache.retain(|runtime| runtime.strong_count() != 0);
    if let Some(runtime) = cache.iter().filter_map(Weak::upgrade).find(|r| r.directory == directory)
    {
        return Ok(runtime);
    }
    let lease = lock(&root, release, false)?;
    let mut handles = vec![
        protected_open(
            root.parent().context("missing machine data directory")?,
            true,
            SHARE_READ | SHARE_WRITE,
        )?,
        protected_open(&root, true, SHARE_READ | SHARE_WRITE)?,
    ];
    handles.extend(verify_tree(&directory, release, stop)?);
    let runtime = Arc::new(VerifiedRuntime { directory, _lease: lease, _handles: handles });
    cache.push(Arc::downgrade(&runtime));
    Ok(runtime)
}

fn recover_locked(root: &Path, release: &Release) -> Result<()> {
    recover_prefix(root, &format!(".stage-{}-", release.key()))
}

fn recover_prefix(root: &Path, prefix: &str) -> Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(suffix) = name.strip_prefix(prefix) else {
            continue;
        };
        if suffix.len() != 12 || !suffix.bytes().all(|b| b.is_ascii_alphanumeric()) {
            continue;
        }
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)?;
        if !metadata.is_dir() || metadata.file_attributes() & REPARSE_POINT != 0 {
            continue;
        }
        let path = path.canonicalize()?;
        ensure!(
            path.parent() == Some(root),
            "runtime recovery path escaped store"
        );
        fs::remove_dir_all(path)?;
    }
    Ok(())
}

pub(super) fn has_store(inventory: &Path) -> bool {
    root(inventory, false).is_ok()
}

pub(super) fn recover_staging(inventory: &Path) -> Result<()> {
    let root = root(inventory, false)?;
    for release in releases() {
        recover_if_idle(
            &root,
            &format!(".stage-{}-", release.key()),
            lock(&root, release, true),
        )?;
        recover_if_idle(
            &root,
            &format!(".download-{}-", release.key()),
            download_lock(&root, release),
        )?;
    }
    Ok(())
}

fn recover_if_idle(root: &Path, prefix: &str, lease: Result<File>) -> Result<()> {
    match lease {
        Ok(_lease) => recover_prefix(root, prefix),
        Err(error)
            if matches!(
                error.downcast_ref::<std::fs::TryLockError>(),
                Some(std::fs::TryLockError::WouldBlock)
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

pub(super) fn installed(inventory: &Path, version: Option<&str>) -> bool {
    release(version).is_some_and(|r| {
        root(inventory, false).is_ok_and(|p| p.join(r.key()).join("electron.exe").is_file())
    })
}

/// Explicit catalogue download. It shares the regular archive installer
/// and holds a separate lease so an already-mounted runtime can keep rendering.
pub(super) fn download_and_install(
    inventory: &Path,
    version: Option<&str>,
    stop: &AtomicBool,
    progress: &AtomicU64,
) -> Result<u64> {
    let release = release(version).context("official Web release unavailable for this platform")?;
    let root = root(inventory, true).context("prepare official runtime storage")?;
    let _download = download_lock(&root, release)?;
    let prefix = format!(".download-{}-", release.key());
    recover_prefix(&root, &prefix)?;
    check_running(stop)?;
    if acquire(inventory, Some(release.version), Some(stop)).is_ok() {
        progress.store(release.archive_bytes, Ordering::Relaxed);
        return Ok(release.expanded_bytes);
    }
    check_running(stop)?;
    let stage = tempfile::Builder::new().prefix(&prefix).rand_bytes(12).tempdir_in(&root)?;
    let archive = stage.path().join("archive.zip");
    let result = (|| {
        let mut file = OpenOptions::new().write(true).create_new(true).open(&archive)?;
        download::fetch(release, &mut file, stop, progress)
            .context("download official Web archive")?;
        file.sync_all()?;
        drop(file);
        check_running(stop)?;
        install(inventory, Some(release.version), &archive, stop)
    })();
    if let Err(error) = stage.close() {
        tracing::warn!(%error,"official Web download staging cleanup deferred");
    }
    result
}

pub(super) fn install(
    inventory: &Path,
    version: Option<&str>,
    archive: &Path,
    stop: &AtomicBool,
) -> Result<u64> {
    let release = release(version).context("official Web release unavailable for this platform")?;
    let root = root(inventory, true).context("prepare official runtime storage")?;
    let slot = root.join(release.key());
    let mut archive =
        protected_open(archive, false, SHARE_READ).context("open official Web archive")?;
    ensure!(
        archive.metadata()?.len() == release.archive_bytes,
        "unexpected official Web archive size"
    );
    let digest = hash_file(
        &mut archive,
        release.archive_bytes,
        &mut vec![0; 256 * 1024],
        Some(stop),
    )?;
    ensure!(
        hex(&digest) == release.archive_sha256,
        "official Web archive integrity mismatch"
    );
    check_running(stop)?;
    if slot.try_exists()? && acquire(inventory, version, Some(stop)).is_ok() {
        return Ok(release.expanded_bytes);
    }
    check_running(stop)?;
    let _lease = lock(&root, release, true).context("reserve official runtime version")?;
    recover_locked(&root, release).context("recover prior official runtime staging")?;
    let replacing = slot.try_exists()?;
    if replacing && verify_tree(&slot, release, Some(stop)).is_ok() {
        return Ok(release.expanded_bytes);
    }
    check_running(stop)?;
    let prefix = format!(".stage-{}-", release.key());
    let stage = tempfile::Builder::new()
        .prefix(&prefix)
        .rand_bytes(12)
        .tempdir_in(&root)
        .context("create official runtime staging directory")?;
    let unpacked = stage.path().join("runtime");
    fs::create_dir(&unpacked)?;
    extract(&mut archive, &unpacked, release, stop).context("extract official Web archive")?;
    drop(
        verify_tree(&unpacked, release, Some(stop))
            .context("verify staged official Web runtime")?,
    );
    check_running(stop)?;
    // Repair only the known managed slot, after a complete independently
    // validated replacement is ready and no instance owns its lease.
    let retired = stage.path().join("retired");
    if replacing {
        let metadata = fs::symlink_metadata(&slot)?;
        ensure!(
            metadata.is_dir()
                && metadata.file_attributes() & REPARSE_POINT == 0
                && slot.canonicalize()?.parent() == Some(root.as_path()),
            "invalid existing runtime slot"
        );
        fs::rename(&slot, &retired)?;
    }
    if let Err(error) = fs::rename(&unpacked, &slot) {
        if replacing {
            fs::rename(&retired, &slot).context("restore prior runtime slot")?;
        }
        return Err(error).context("publish official Web runtime directory");
    }
    if let Err(error) = stage.close() {
        tracing::warn!(%error,"official Web runtime staging cleanup deferred");
    }
    Ok(release.expanded_bytes)
}

/// Reclaim a reviewed slot only after publication invalidates existing
/// consumers. A retiring browser releases its shared lease before removal.
pub(super) fn remove(
    inventory: &Path,
    version: &str,
    source: super::storage::Source,
    stop: &AtomicBool,
) -> Result<u64> {
    use std::time::{Duration, Instant};
    let release = release(Some(version)).context("unsupported official Web release")?;
    let base = inventory.parent().context("missing runtime data directory")?;
    if !base.join(STORE).try_exists()? {
        return Ok(0);
    }
    let root = root(inventory, false)?;
    let _download = download_lock(&root, release)?;
    let slot = root.join(release.key());
    let lease = lease_file(&root, release)?;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        check_running(stop)?;
        match lease.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25))
            }
            Err(error) => return Err(error).context("Web runtime is still in use"),
        }
    }
    let _guard = super::storage::guard_source(inventory, source)?;
    check_running(stop)?;
    if !slot.try_exists()? {
        return Ok(0);
    }
    let metadata = fs::symlink_metadata(&slot)?;
    ensure!(
        metadata.is_dir()
            && metadata.file_attributes() & REPARSE_POINT == 0
            && slot.canonicalize()?.parent() == Some(root.as_path()),
        "invalid runtime removal path"
    );
    // First retire the complete slot atomically. A Windows image mapping
    // or external reader may delay reclamation; never partially delete an
    // installed version and leave it visible to the next consumer.
    recover_locked(&root, release).context("recover prior official runtime staging")?;
    let prefix = format!(".stage-{}-", release.key());
    let stage = tempfile::Builder::new().prefix(&prefix).rand_bytes(12).tempdir_in(&root)?;
    let retired = stage.path().join("retired");
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        check_running(stop)?;
        match fs::rename(&slot, &retired) {
            Ok(()) => break,
            Err(error)
                if matches!(
                    error.raw_os_error().map(|code| code as u32),
                    Some(windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION)
                        | Some(windows_sys::Win32::Foundation::ERROR_LOCK_VIOLATION)
                ) && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(error) => return Err(error).context("retire official Web runtime directory"),
        }
    }
    if let Err(error) = stage.close() {
        tracing::warn!(%error,"retired official Web runtime cleanup deferred");
    }
    Ok(release.expanded_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_preserves_active_downloads_and_unrelated_entries() {
        let dir = tempfile::tempdir().unwrap();
        let inventory = dir.path().join("inventory");
        let release = release(None).unwrap();
        let root = root(&inventory, true).unwrap();
        let stage = root.join(format!(".download-{}-123456789012", release.key()));
        let unrelated = root.join(format!(".download-{}-keep", release.key()));
        fs::create_dir(&stage).unwrap();
        fs::create_dir(&unrelated).unwrap();
        let lease = download_lock(&root, release).unwrap();
        assert!(download_lock(&root, release).is_err());
        // The download lease does not interfere with the runtime lease.
        let runtime = lock(&root, release, true).unwrap();
        recover_staging(&inventory).unwrap();
        assert!(stage.exists());
        drop(runtime);
        drop(lease);
        recover_staging(&inventory).unwrap();
        assert!(!stage.exists());
        assert!(unrelated.exists());
    }
}
