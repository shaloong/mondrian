//! The signed inventory owns both current and retained revision references.
//! A machine-local store shares only bytes, never a grant or execution context.
use super::{
    bundle,
    manifest::Inventory,
    provider::{self, Worker},
    storage::{self, Source},
};
use anyhow::{ensure, Context, Result};
use std::{
    collections::BTreeSet,
    fs,
    io::{Read, Write},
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
        .filter_map(|p| p.worker_declaration()?.1.inspect().worker)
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
        worker.verify_artifact(candidate.path(), Some(stop))? == length,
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
const IMAGE: &str = bundle::WORKER;
const RESERVATION: &str = "reserved";

// Positive proof that this host-owned lease has never crossed the Windows
// launch boundary. An empty owner is also the format used by older hosts.
#[cfg(windows)]
const UNLAUNCHED: &[u8] = b"Mondrian.unlaunched.v1";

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
    #[cfg(windows)]
    if create {
        (&owner).write_all(UNLAUNCHED)?;
    }
    Ok(owner)
}

#[cfg(windows)]
fn is_unlaunched(owner: &fs::File) -> Result<bool> {
    use std::os::windows::fs::FileExt;
    if owner.metadata()?.len() != UNLAUNCHED.len() as u64 {
        return Ok(false);
    }
    let mut bytes = [0; UNLAUNCHED.len()];
    Ok(owner.seek_read(&mut bytes, 0)? == bytes.len() && bytes == UNLAUNCHED)
}

#[cfg(windows)]
fn commit_launch_intent(owner: &fs::File) -> Result<()> {
    ensure!(
        is_unlaunched(owner)?,
        "native instance already committed to launch"
    );
    // Invalidate the proof durably before the OS can create a profile.
    // Even an interrupted or failed spawn must take the full recovery path.
    owner.set_len(0)?;
    owner.sync_all().context("persist native launch intent")
}

#[derive(Default)]
struct InstanceLeaves {
    image: bool,
    payload: bool,
    archive: bool,
    reservation: bool,
    owner: bool,
}

fn owned_leaves(dir: &Path) -> Result<InstanceLeaves> {
    let mut leaves = InstanceLeaves::default();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let metadata = fs::symlink_metadata(entry.path())?;
        ensure!(!is_reparse(&metadata), "invalid private instance object");
        match entry.file_name().to_str() {
            Some(bundle::PAYLOAD) if metadata.is_dir() => leaves.payload = true,
            Some(IMAGE) if metadata.is_file() => leaves.image = true,
            Some(bundle::ARCHIVE) if metadata.is_file() => leaves.archive = true,
            Some(RESERVATION) if metadata.is_file() => leaves.reservation = true,
            Some(OWNER) if metadata.is_file() => leaves.owner = true,
            _ => anyhow::bail!("unknown instance leaf"),
        }
    }
    ensure!(
        !leaves.image || (!leaves.payload && !leaves.archive),
        "mixed private payload shape"
    );
    Ok(leaves)
}

fn retire_locked(dir: &Path, id: super::Uuid, owner: &mut Option<fs::File>) -> Result<()> {
    let leaves = owned_leaves(dir)?;
    ensure!(
        !leaves.owner || owner.is_some(),
        "instance owner was not locked"
    );
    let image = if leaves.image {
        Some(dir.join(IMAGE))
    } else if leaves.payload {
        let worker = dir.join(bundle::PAYLOAD).join(IMAGE);
        bytes(&worker)?.map(|_| worker)
    } else {
        None
    };
    // The platform's executable mapping check must precede profile removal,
    // including after a crash. Remaining bundle files have no live owner.
    if let Some(owner) = owner.as_ref() {
        retire_owned_instance(owner, id, image.as_deref())
            .context("retire native instance image and platform identity")?;
    } else {
        // Only the empty directory before owner publication or after owner
        // removal is recoverable without a lease.
        ensure!(
            fs::read_dir(dir)?.next().is_none(),
            "instance missing its owner marker"
        );
    }
    if leaves.payload {
        bundle::remove_payload(&dir.join(bundle::PAYLOAD))?;
    }
    if leaves.archive {
        fs::remove_file(dir.join(bundle::ARCHIVE))?;
    }
    if leaves.reservation {
        fs::remove_file(dir.join(RESERVATION))?;
    }
    drop(owner.take());
    if leaves.owner {
        fs::remove_file(dir.join(OWNER)).context("remove native instance owner marker")?;
    }
    fs::remove_dir(dir).context("remove retired native instance directory")?;
    Ok(())
}

fn retire_owned_instance(_owner: &fs::File, id: super::Uuid, image: Option<&Path>) -> Result<()> {
    #[cfg(windows)]
    if is_unlaunched(_owner)? {
        if let Some(image) = image {
            mondrian_extension_runtime::retire_native_image(image)?;
        }
        return Ok(());
    }
    mondrian_extension_runtime::recover_native_instance(*id.as_bytes(), image)?;
    Ok(())
}

fn recover_instance(dir: &Path, id: super::Uuid) -> Result<bool> {
    let metadata = fs::symlink_metadata(dir)?;
    ensure!(
        metadata.is_dir() && !is_reparse(&metadata),
        "invalid instance directory"
    );
    let mut owner = match owner_file(&dir.join(OWNER), false) {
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
            None
        }
        Err(error) => return Err(error),
    };
    retire_locked(dir, id, &mut owner)?;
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

// Reservation, launch and retirement use the inventory gate. The owner
// file lock protects the private instance while copying or extracting an
// artifact without blocking saved inventory publication.
static INSTANCE_FILES: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

pub(super) struct LaunchImage {
    inventory: PathBuf,
    publication: Source,
    owner: Option<fs::File>,
    pub id: super::Uuid,
    pub image: PathBuf,
    payload: Option<PathBuf>,
    pub directory: PathBuf,
}

impl LaunchImage {
    pub(super) fn spawn(
        &self,
    ) -> Result<mondrian_extension_runtime::Worker<impl mondrian_extension_runtime::Process + use<>>>
    {
        let _operation = INSTANCE_FILES.lock();
        let _guard = storage::guard_epoch(&self.inventory, self.publication)?;
        #[cfg(windows)]
        commit_launch_intent(self.owner.as_ref().context("native instance already retired")?)?;
        #[cfg(target_os = "macos")]
        let guardian = crate::app::extension_worker_path()?;
        Ok(mondrian_extension_runtime::NativeLaunch {
            #[cfg(target_os = "macos")]
            guardian: &guardian,
            image: &self.image,
            payload: self.payload.as_deref(),
            directory: &self.directory,
            instance: *self.id.as_bytes(),
        }
        .spawn_in(super::worker_launcher())?)
    }

    fn retire_locked(&mut self) -> Result<()> {
        if self.owner.is_none() {
            return Ok(());
        }
        retire_locked(&self.directory, self.id, &mut self.owner)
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
                    if self.owner.is_some()
                        && retirement_busy(&error)
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                result => return result,
            }
        }
    }
}
// A Windows executable may briefly be held without delete sharing by a
// system scanner after the supervised process has been reaped. Keep the
// instance owner until recovery succeeds, but release the inventory gate
// between attempts. Crash recovery remains nonblocking.
fn retirement_busy(error: &anyhow::Error) -> bool {
    #[cfg(windows)]
    if error.downcast_ref::<std::io::Error>().and_then(|e| e.raw_os_error())
        == Some(windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION as i32)
    {
        return true;
    }
    storage::inventory_busy(error)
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
    stop: Option<&AtomicBool>,
) -> Result<LaunchImage> {
    let (lease, file, len) = {
        let _operation = INSTANCE_FILES.lock();
        let _guard = storage::guard_source(path, source)?;
        ensure!(
            references(inventory).contains(worker.blake3.as_str()),
            "unreferenced worker"
        );
        let store =
            directory(path, "runtime-images", false)?.context("runtime image not installed")?;
        let file = storage::open_bounded(&store.join(&worker.blake3), provider::MAX_IMAGE)?;
        let len = file.metadata()?.len();
        let lease = reserve_locked(path, source, len, worker.bundle.as_ref())?;
        (lease, file, len)
    };
    lease.populate(
        file,
        len,
        Some(&worker.blake3),
        worker.bundle.as_ref(),
        stop,
    )
}

/// The shipped interpreter has the editor's installation authority. It uses
/// the same private instance store and platform lease as signed providers.
pub(super) fn materialize_builtin(
    path: &Path,
    source: Source,
    worker: &Path,
    stop: Option<&AtomicBool>,
) -> Result<LaunchImage> {
    let (lease, file, len) = {
        let _operation = INSTANCE_FILES.lock();
        let _guard = storage::guard_epoch(path, source)?;
        let file = storage::open_bounded(worker, provider::MAX_IMAGE)?;
        let len = file.metadata()?.len();
        (reserve_locked(path, source, len, None)?, file, len)
    };
    lease.populate(file, len, None, None, stop)
}

fn reserved_bytes(dir: &Path) -> Result<u64> {
    let reservation = dir.join(RESERVATION);
    if bytes(&reservation)?.is_some() {
        let data = storage::read(&reservation, 8)?;
        let count = u64::from_le_bytes(
            data.try_into().map_err(|_| anyhow::anyhow!("invalid native reservation"))?,
        );
        ensure!(
            (1..=INSTANCE_MAX).contains(&count),
            "invalid native reservation"
        );
        return Ok(count);
    }
    // A still-running single-image instance from before reservations has
    // finished its copy under the inventory gate. No extracted bundle can
    // exist without a reservation published first.
    ensure!(
        !dir.join(bundle::PAYLOAD).exists() && !dir.join(bundle::ARCHIVE).exists(),
        "missing native reservation"
    );
    Ok(bytes(&dir.join(IMAGE))?.unwrap_or(0))
}

fn reserve_locked(
    path: &Path,
    publication: Source,
    image_bytes: u64,
    bundle_spec: Option<&bundle::Spec>,
) -> Result<LaunchImage> {
    ensure!(
        (1..=provider::MAX_IMAGE).contains(&image_bytes),
        "invalid runtime image size"
    );
    if let Some(spec) = bundle_spec {
        spec.validate()?;
    }
    let required = image_bytes
        .checked_add(bundle_spec.map_or(0, |spec| spec.expanded_bytes))
        .context("native reservation overflow")?;
    if let Err(error) = prune_instances_locked(path) {
        tracing::warn!(%error,"native instance recovery deferred");
    }
    let root = directory(path, INSTANCES, true)?.context("missing instance store")?;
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
            allocated = allocated.saturating_add(reserved_bytes(&dir)?);
        }
    }
    ensure!(
        required <= INSTANCE_MAX.saturating_sub(allocated),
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
    let payload = bundle_spec.map(|_| directory.join(bundle::PAYLOAD));
    let image = payload.as_ref().unwrap_or(&directory).join(IMAGE);
    let mut lease = LaunchImage {
        inventory: path.to_owned(),
        publication,
        owner: Some(owner),
        image,
        payload,
        directory,
        id,
    };
    let result = (|| -> Result<()> {
        let mut reservation = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(lease.directory.join(RESERVATION))?;
        reservation.write_all(&required.to_le_bytes())?;
        Ok(())
    })();
    if let Err(error) = result {
        if let Err(cleanup) = lease.retire_locked() {
            tracing::warn!(%cleanup,"native reservation recovery deferred");
        }
        return Err(error);
    }
    Ok(lease)
}

impl LaunchImage {
    fn populate(
        self,
        mut input: fs::File,
        len: u64,
        digest: Option<&str>,
        spec: Option<&bundle::Spec>,
        stop: Option<&AtomicBool>,
    ) -> Result<Self> {
        let result = (|| -> Result<()> {
            let target = if spec.is_some() {
                self.directory.join(bundle::ARCHIVE)
            } else {
                self.image.clone()
            };
            let mut file = fs::OpenOptions::new().create_new(true).write(true).open(&target)?;
            let mut remaining = len;
            let mut hash = blake3::Hasher::new();
            let mut buffer = vec![0; 256 * 1024];
            loop {
                ensure!(
                    !stop.is_some_and(|s| s.load(Ordering::Acquire)),
                    "native preparation cancelled"
                );
                let n = input.read(&mut buffer)?;
                if n == 0 {
                    break;
                }
                remaining =
                    remaining.checked_sub(n as u64).context("runtime image grew while copying")?;
                if digest.is_some() {
                    hash.update(&buffer[..n]);
                }
                file.write_all(&buffer[..n])?;
            }
            ensure!(remaining == 0, "runtime image truncated while copying");
            if let Some(digest) = digest {
                ensure!(
                    hash.finalize().to_string() == digest,
                    "runtime image changed"
                );
            }
            // The private copy is disposable. Successful writes and close
            // precede launch; a crash leaves only a recoverable instance.
            drop(file);
            if let Some(spec) = spec {
                let mut archive = storage::open_bounded(&target, provider::MAX_IMAGE)?;
                bundle::check_or_extract(&mut archive, spec, self.payload.as_deref(), stop)?;
                drop(archive);
                fs::remove_file(target)?;
            } else {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&self.image, fs::Permissions::from_mode(0o500))?;
                }
            }
            ensure!(
                !stop.is_some_and(|s| s.load(Ordering::Acquire)),
                "native preparation cancelled"
            );
            Ok(())
        })();
        if let Err(error) = result {
            if let Err(cleanup) = self.close() {
                tracing::warn!(%cleanup,"native preparation cleanup deferred");
            }
            return Err(error);
        }
        Ok(self)
    }
}

#[cfg(test)]
mod instance_tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn launch_intent_survives_reopening_and_cannot_be_reused() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(OWNER);
        let owner = owner_file(&path, true).unwrap();
        owner.try_lock().unwrap();
        assert!(is_unlaunched(&owner).unwrap());
        commit_launch_intent(&owner).unwrap();
        drop(owner);
        let recovered = owner_file(&path, false).unwrap();
        recovered.try_lock().unwrap();
        assert!(!is_unlaunched(&recovered).unwrap());
        assert!(commit_launch_intent(&recovered).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn legacy_and_damaged_owners_require_platform_recovery() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(OWNER);
        for contents in [&[][..], &UNLAUNCHED[..4], &[0; UNLAUNCHED.len()]] {
            fs::write(&path, contents).unwrap();
            let owner = owner_file(&path, false).unwrap();
            owner.try_lock().unwrap();
            assert!(!is_unlaunched(&owner).unwrap());
            assert!(commit_launch_intent(&owner).is_err());
        }
    }

    #[test]
    fn recovery_requires_an_owner_before_removing_any_image() {
        let temp = tempfile::tempdir().unwrap();
        let id = super::super::Uuid::new_v4();
        let dir = temp.path().join(id.simple().to_string());
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join(IMAGE), b"keep me").unwrap();
        assert!(recover_instance(&dir, id).is_err());
        assert_eq!(fs::read(dir.join(IMAGE)).unwrap(), b"keep me");
        fs::remove_file(dir.join(IMAGE)).unwrap();
        assert!(recover_instance(&dir, id).unwrap());
        assert!(!dir.exists());
    }

    #[test]
    fn private_reservation_counts_pending_payload_before_any_file_is_copied() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("inventory");
        let spec = bundle::Spec { files: 1, expanded_bytes: 1024 * 1024 * 1024 };
        let lease = {
            let _gate = storage::lock_inventory(&path).unwrap();
            reserve_locked(&path, Source::Missing, provider::MAX_IMAGE, Some(&spec)).unwrap()
        };
        assert!(!lease.image.exists());
        assert_eq!(
            reserved_bytes(&lease.directory).unwrap(),
            provider::MAX_IMAGE + spec.expanded_bytes
        );
        {
            let _gate = storage::lock_inventory(&path).unwrap();
            assert!(
                reserve_locked(&path, Source::Missing, provider::MAX_IMAGE, Some(&spec)).is_err()
            );
        }
        lease.close().unwrap();
        assert!(
            fs::read_dir(directory(&path, INSTANCES, false).unwrap().unwrap())
                .unwrap()
                .next()
                .is_none()
        );
    }

    #[cfg(windows)]
    #[test]
    fn native_retirement_keeps_owner_during_a_sharing_conflict() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("inventory");
        let mut lease = {
            let _gate = storage::lock_inventory(&path).unwrap();
            reserve_locked(&path, Source::Missing, 16, None).unwrap()
        };
        fs::write(&lease.image, b"private image").unwrap();
        let blocked = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&lease.image)
            .unwrap();
        assert!(retirement_busy(&lease.retire().unwrap_err()));
        assert!(lease.owner.is_some());
        assert!(!recover_instance(&lease.directory, lease.id).unwrap());
        let dir = lease.directory.clone();
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(80));
            drop(blocked);
        });
        lease.close().unwrap();
        release.join().unwrap();
        assert!(!dir.exists());
    }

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
