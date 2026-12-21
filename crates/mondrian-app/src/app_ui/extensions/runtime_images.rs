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

const INSTANCE_MAX: u64 = 2 * 1024 * 1024 * 1024;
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

fn directory(inventory: &Path, leaf: &str, create: bool) -> Result<Option<PathBuf>> {
    let dir = inventory.parent().context("missing extension directory")?.join(leaf);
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
    let Some(dir) = directory(inventory, "runtime-images", false)? else {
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
    let Some(dir) = directory(path, "runtime-images", false)? else {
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

pub(super) fn prune(path: &Path, source: Source, inventory: &Inventory) -> Result<(usize, usize)> {
    let _lock = storage::lock_inventory(path)?;
    ensure!(
        Source::of(storage::inventory_bytes(path)?.as_deref()) == source,
        "inventory changed; retry runtime cleanup"
    );
    Ok((
        prune_locked(path, inventory)?,
        prune_instances_locked(path)?,
    ))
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
    let dir = directory(path, "runtime-images", true)?.context("missing runtime store")?;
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

// Each execution owns a private image and an OS identity. The lock stays
// held through launch, processing and retirement. A crash releases the lock;
// a subsequent host can reclaim only these known instance directories.
const INSTANCES: &str = "runtime-instances";
const OWNER: &str = "owner.lock";
const IMAGE: &str = if cfg!(windows) {
    "worker.exe"
} else {
    "worker"
};

fn instance_id(name: &str) -> Option<super::Uuid> {
    let id = super::Uuid::parse_str(name).ok()?;
    (id.simple().to_string() == name).then_some(id)
}

fn owner_file(path: &Path, create: bool) -> Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create_new(create);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        options.mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let owner = options.open(path)?;
    let metadata = owner.metadata()?;
    ensure!(
        metadata.is_file() && !is_reparse(&metadata),
        "invalid instance owner"
    );
    Ok(owner)
}

fn owned_leaves(dir: &Path) -> Result<(bool, bool)> {
    let (mut image, mut owner) = (false, false);
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let metadata = fs::symlink_metadata(entry.path())?;
        ensure!(
            metadata.is_file() && !is_reparse(&metadata),
            "invalid instance leaf"
        );
        match entry.file_name().to_str() {
            Some(IMAGE) => image = true,
            Some(OWNER) => owner = true,
            _ => anyhow::bail!("unknown instance leaf"),
        }
    }
    Ok((image, owner))
}

fn retire_locked(dir: &Path, id: super::Uuid, owner: Option<fs::File>) -> Result<()> {
    let (image, marker) = owned_leaves(dir)?;
    ensure!(!marker || owner.is_some(), "instance owner was not locked");
    // Retire the private image before the platform identity. A sharing
    // conflict leaves the owner marker available to recover the same instance.
    let image_path = image.then(|| dir.join(IMAGE));
    mondrian_extension_runtime::recover_native_instance(*id.as_bytes(), image_path.as_deref())
        .context("retire native instance image and platform identity")?;
    // Closing the lock is necessary before Windows permits marker deletion.
    // The global inventory lock still prevents another recovery racing us.
    drop(owner);
    if marker {
        fs::remove_file(dir.join(OWNER)).context("remove native instance owner marker")?;
    }
    fs::remove_dir(dir).context("remove retired native instance directory")?;
    Ok(())
}

fn recover_instance(dir: &Path, id: super::Uuid) -> Result<bool> {
    let metadata = fs::symlink_metadata(dir)?;
    ensure!(
        metadata.is_dir() && !is_reparse(&metadata),
        "invalid instance directory"
    );
    let owner = match owner_file(&dir.join(OWNER), false) {
        Ok(owner) => match owner.try_lock() {
            Ok(()) => Some(owner),
            Err(fs::TryLockError::WouldBlock) => return Ok(false),
            Err(fs::TryLockError::Error(error)) => return Err(error.into()),
        },
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            // A crash between directory creation and owner publication
            // can leave an empty directory, never an executable.
            ensure!(
                fs::read_dir(dir)?.next().is_none(),
                "instance missing its owner marker"
            );
            None
        }
        Err(error) => return Err(error),
    };
    retire_locked(dir, id, owner)?;
    Ok(true)
}

fn prune_instances_locked(path: &Path) -> Result<usize> {
    let Some(root) = directory(path, INSTANCES, false)? else {
        return Ok(0);
    };
    let mut removed = 0;
    let mut deferred = None;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(instance_id) else {
            continue;
        };
        // A sharing conflict or unknown leaf in one instance must not
        // prevent recovery of unrelated, safely reclaimable instances.
        match recover_instance(&entry.path(), id) {
            Ok(true) => removed += 1,
            Ok(false) => {}
            Err(error) => {
                if deferred.is_none() {
                    deferred = Some(error);
                }
            }
        }
    }
    if let Some(error) = deferred {
        return Err(error);
    }
    Ok(removed)
}

// Startup recovery is bounded by the ordinary file-task pool. It never
// blocks the UI on a profile deletion or takes a running instance's lock.
pub(super) fn recover_instances_background(path: PathBuf) {
    let native = matches!(directory(&path, INSTANCES, false), Ok(Some(_)));
    #[cfg(windows)]
    let official = super::official_web_windows::has_store(&path);
    #[cfg(not(windows))]
    let official = false;
    if !native && !official {
        return;
    }
    let Ok(permit) = super::admission::FILES.acquire() else {
        return;
    };
    if let Err(error) = std::thread::Builder::new()
        .name("extension-instance-recovery".into())
        .spawn(move || {
            let _permit = permit;
            if native {
                let _operation = INSTANCE_FILES.lock();
                let result =
                    storage::lock_inventory(&path).and_then(|_lock| prune_instances_locked(&path));
                if let Err(error) = result {
                    tracing::warn!(%error, "native instance recovery deferred");
                }
            }
            #[cfg(windows)]
            if official && let Err(error) = super::official_web_windows::recover_staging(&path) {
                tracing::debug!(%error, "official runtime staging recovery deferred");
            }
        })
    {
        tracing::warn!(%error, "native instance recovery could not start");
    }
}

// A private image's creation, launch and retirement use the same short
// process-local gate and cross-process inventory lock, so two mounted
// windows do not contend with each other's file locks.
static INSTANCE_FILES: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

pub(super) struct LaunchImage {
    inventory: PathBuf,
    publication: Source,
    owner: Option<fs::File>,
    pub id: super::Uuid,
    pub image: PathBuf,
    pub directory: PathBuf,
}

impl LaunchImage {
    pub(super) fn spawn(
        &self,
    ) -> Result<mondrian_extension_runtime::Worker<impl mondrian_extension_runtime::Process + use<>>>
    {
        let _operation = INSTANCE_FILES.lock();
        let _guard = storage::guard_epoch(&self.inventory, self.publication)?;
        #[cfg(target_os = "macos")]
        let guardian = crate::app::extension_worker_path()?;
        Ok(mondrian_extension_runtime::NativeLaunch {
            #[cfg(target_os = "macos")]
            guardian: &guardian,
            image: &self.image,
            directory: &self.directory,
            instance: *self.id.as_bytes(),
        }
        .spawn()?)
    }

    fn retire_locked(&mut self) -> Result<()> {
        let Some(owner) = self.owner.take() else {
            return Ok(());
        };
        retire_locked(&self.directory, self.id, Some(owner))
    }
    fn retire(&mut self) -> Result<()> {
        if self.owner.is_some() {
            let _operation = INSTANCE_FILES.lock();
            let _guard = storage::lock_inventory(&self.inventory)?;
            self.retire_locked()?;
        }
        Ok(())
    }
    pub(super) fn close(mut self) -> Result<()> {
        // Explicit retirement runs in the worker supervisor or CLI. A saved
        // update may briefly own the inventory lock just as a revoked child
        // exits. Allow that publication to finish before reclaiming the lease.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            match self.retire() {
                Err(error)
                    if storage::inventory_busy(&error) && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                result => return result,
            }
        }
    }
}
impl Drop for LaunchImage {
    fn drop(&mut self) {
        if let Err(error) = self.retire() {
            tracing::warn!(%error, "native instance cleanup deferred");
        }
    }
}

pub(super) fn materialize(
    path: &Path,
    source: Source,
    inventory: &Inventory,
    worker: &Worker,
) -> Result<LaunchImage> {
    let _operation = INSTANCE_FILES.lock();
    let _guard = storage::guard_source(path, source)?;
    ensure!(
        references(inventory).contains(worker.blake3.as_str()),
        "unreferenced worker"
    );
    let store = directory(path, "runtime-images", false)?.context("runtime image not installed")?;
    let image = store.join(&worker.blake3);
    let image_bytes = bytes(&image)?.context("runtime image missing")?;
    materialize_locked(path, source, &image, image_bytes, |private, length| {
        ensure!(
            worker.verify_file(private)? == length,
            "runtime image changed"
        );
        Ok(())
    })
}

/// The shipped interpreter has the editor's installation authority. It uses
/// the same private instance store and platform lease as signed providers.
pub(super) fn materialize_builtin(
    path: &Path,
    source: Source,
    worker: &Path,
) -> Result<LaunchImage> {
    let _operation = INSTANCE_FILES.lock();
    let _guard = storage::guard_epoch(path, source)?;
    let image_bytes = bytes(worker)?.context("shipped interpreter missing")?;
    materialize_locked(path, source, worker, image_bytes, |_, _| Ok(()))
}

fn materialize_locked(
    path: &Path,
    publication: Source,
    image: &Path,
    image_bytes: u64,
    verify: impl FnOnce(&Path, u64) -> Result<()>,
) -> Result<LaunchImage> {
    ensure!(
        (1..=provider::MAX_IMAGE).contains(&image_bytes),
        "invalid runtime image size"
    );
    if let Err(error) = prune_instances_locked(path) {
        tracing::warn!(%error, "native instance recovery deferred");
    }
    let root = directory(path, INSTANCES, true)?.context("missing instance store")?;
    // Retain the same storage ceiling even if a terminating process delays
    // cleanup. This is independent of the shared signed-image capacity.
    let mut allocated = 0u64;
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        if entry.file_name().to_str().and_then(instance_id).is_some() {
            let dir = entry.path();
            let metadata = fs::symlink_metadata(&dir)?;
            ensure!(
                metadata.is_dir() && !is_reparse(&metadata),
                "invalid instance directory"
            );
            allocated = allocated.saturating_add(bytes(&dir.join(IMAGE))?.unwrap_or(0));
        }
    }
    ensure!(
        image_bytes <= INSTANCE_MAX.saturating_sub(allocated),
        "native instance storage budget exceeded"
    );
    let id = super::Uuid::new_v4();
    let directory = root.join(id.simple().to_string());
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(&directory)?;
    }
    #[cfg(not(unix))]
    fs::create_dir(&directory)?;
    #[cfg(target_os = "macos")]
    let directory = directory.canonicalize()?;
    #[cfg(not(target_os = "macos"))]
    let directory = std::path::absolute(directory)?;
    let owner = owner_file(&directory.join(OWNER), true)?;
    owner.try_lock()?;
    let mut lease = LaunchImage {
        inventory: path.to_owned(),
        publication,
        owner: Some(owner),
        image: directory.join(IMAGE),
        directory,
        id,
    };
    let result = (|| -> Result<()> {
        let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&lease.image)?;
        let length = storage::copy_bounded(image, image_bytes, &mut file)?;
        ensure!(length == image_bytes, "runtime image changed size");
        file.sync_all()?;
        drop(file);
        verify(&lease.image, length)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&lease.image, fs::Permissions::from_mode(0o500))?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        if let Err(cleanup) = lease.retire_locked() {
            tracing::warn!(%cleanup, "failed native image cleanup deferred");
        }
        return Err(error);
    }
    Ok(lease)
}

#[cfg(test)]
mod instance_tests {
    use super::*;

    #[test]
    fn stale_instance_recovery_respects_live_owner_and_unknown_leaves() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("inventory.json");
        let root = directory(&path, INSTANCES, true).unwrap().unwrap();
        let id = super::super::Uuid::new_v4();
        let dir = root.join(id.simple().to_string());
        fs::create_dir(&dir).unwrap();
        let owner = owner_file(&dir.join(OWNER), true).unwrap();
        owner.try_lock().unwrap();
        fs::write(dir.join(IMAGE), b"private image").unwrap();
        assert_eq!(prune_instances_locked(&path).unwrap(), 0);
        assert!(dir.join(IMAGE).exists());
        drop(owner);
        fs::write(dir.join("unrecognized"), b"keep me").unwrap();
        let second = root.join(super::super::Uuid::new_v4().simple().to_string());
        fs::create_dir(&second).unwrap();
        drop(owner_file(&second.join(OWNER), true).unwrap());
        fs::write(second.join(IMAGE), b"private image").unwrap();
        assert!(prune_instances_locked(&path).is_err());
        assert!(
            !second.exists(),
            "an unknown leaf blocked independent recovery"
        );
        assert!(dir.join(IMAGE).exists());
        assert!(dir.join("unrecognized").exists());
        fs::remove_file(dir.join("unrecognized")).unwrap();
        assert_eq!(prune_instances_locked(&path).unwrap(), 1);
        assert!(!dir.exists());
    }
}
