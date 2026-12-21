//! One atomic machine inventory. A package is one bounded, self-contained JSON
//! value. There is no archive extraction, executable search path or network fetch.
use super::{
    artifact::Artifact,
    manifest::{Installed, Inventory, Permission},
    Snapshot,
};
use anyhow::{ensure, Context, Result};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

const PACKAGE_MAX: u64 = 1024 * 1024;
const INVENTORY_MAX: u64 = 8 * PACKAGE_MAX;
pub(super) fn path() -> Result<PathBuf> {
    let base = crate::app::app_data_dir();
    ensure!(base.is_absolute(), "missing machine data directory");
    Ok(base.join("workbench-extensions.json"))
}
pub(super) fn read(path: &Path, max: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    copy_bounded(path, max, &mut bytes)?;
    Ok(bytes)
}

// Only consume the sink after success. The opened object can grow between
// metadata and EOF, so even a streaming consumer needs the read limit.
pub(super) fn copy_bounded(path: &Path, max: u64, sink: &mut impl std::io::Write) -> Result<u64> {
    let file = open_bounded(path, max)?;
    let bytes = std::io::copy(&mut file.take(max + 1), sink)?;
    ensure!(bytes <= max, "file exceeds size budget");
    Ok(bytes)
}

pub(super) fn open_bounded(path: &Path, max: u64) -> Result<fs::File> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file() && metadata.len() <= max,
        "expected a bounded regular file"
    );
    // The picker returns a path. Validate the opened object too, and never
    // follow a replaced leaf or wait for a FIFO writer between stat and open.
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    let opened = file.metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        ensure!(
            opened.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "unexpected reparse point"
        );
    }
    ensure!(
        opened.is_file() && opened.len() <= max,
        "expected a bounded regular file"
    );
    Ok(file)
}
// The exact bytes reviewed or published, independent of the session-only
// suspension of a failed package. Never use timestamps as grant identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Source {
    Missing,
    Unreadable,
    File(blake3::Hash),
}

impl Source {
    pub fn of(bytes: Option<&[u8]>) -> Self {
        bytes.map_or(Self::Missing, |b| Self::File(blake3::hash(b)))
    }
}

pub(super) fn inventory_bytes(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
        Ok(_) => Ok(Some(read(path, INVENTORY_MAX)?)),
    }
}
pub(super) fn load_base(path: &Path) -> Result<(Inventory, Source)> {
    let bytes = inventory_bytes(path)?;
    let current = bytes.as_deref().map(serde_json::from_slice).transpose()?.unwrap_or_default();
    Ok((current, Source::of(bytes.as_deref())))
}

#[cfg(test)]
pub(super) fn load(path: &Path) -> Result<Inventory> {
    Ok(load_base(path)?.0)
}

// Only a bounded regular file that failed decoding or validation is eligible.
// A read failure must never turn into permission to replace the file.
pub(super) struct Recovery {
    bytes: Vec<u8>,
    pub reason: anyhow::Error,
    backup: PathBuf,
}

pub(super) fn inspect(
    path: &Path,
    active: Option<&Snapshot>,
) -> Result<(Snapshot, Option<Recovery>)> {
    let bytes = inventory_bytes(path)?;
    let source = Source::of(bytes.as_deref());
    // A projection can have the source hash of a damaged or suspended
    // inventory. Reuse immutable artifacts only if the entire saved state
    // still matches, and never carry session-only decisions into review.
    if let (Some(active), Some(raw)) = (active, bytes.as_deref())
        && active.source == source
        && active.publication_path.as_deref() == Some(path)
        && active.faults.is_empty()
        && !active.inventory.has_temporary()
        && encoded(&active.inventory).is_ok_and(|data| data == raw)
    {
        // Always mint a fresh token and revalidate host contributions.
        return Ok((active.reproject(active.inventory.clone())?, None));
    }
    decode(path, source, bytes)
}

pub(super) fn decode(
    path: &Path,
    source: Source,
    bytes: Option<Vec<u8>>,
) -> Result<(Snapshot, Option<Recovery>)> {
    let mut damaged = None;
    if let Some(bytes) = bytes {
        match serde_json::from_slice(&bytes)
            .map_err(anyhow::Error::from)
            .and_then(Snapshot::compile)
        {
            Ok(mut snapshot) => {
                snapshot.source = source;
                snapshot.publication_path = Some(path.to_owned());
                return Ok((snapshot, None));
            }
            Err(reason) => {
                damaged = Some(Recovery {
                    bytes,
                    reason,
                    backup: path.with_extension(format!("{}.bak", super::Uuid::new_v4())),
                })
            }
        }
    }
    let mut empty = Snapshot::compile(Inventory::default())?;
    empty.source = source;
    empty.publication_path = Some(path.to_owned());
    Ok((empty, damaged))
}

impl Recovery {
    pub fn backup(&self) -> &Path {
        &self.backup
    }

    pub fn reset(&self, path: &Path) -> Result<Snapshot> {
        let inventory = Inventory {
            publication: super::Uuid::new_v4(),
            ..Inventory::default()
        };
        let mut empty = Snapshot::compile(inventory)?;
        let bytes = encoded(&empty.inventory)?;
        empty.source = Source::of(Some(&bytes));
        empty.publication_path = Some(path.to_owned());
        let _lock = lock_inventory(path)?;
        ensure!(
            read(path, INVENTORY_MAX)? == self.bytes,
            "inventory changed; refresh before recovery"
        );
        mondrian_storage::write_durable_file_atomically_with_mode(
            &self.backup,
            &self.bytes,
            mondrian_storage::FilePublicationMode::CreateNew,
        )?;
        mondrian_storage::write_durable_file_atomically(path, &bytes)?;
        Ok(empty)
    }
}

pub(super) fn package(path: &Path) -> Result<Artifact> {
    Ok(serde_json::from_slice(&read(path, PACKAGE_MAX)?)?)
}

pub(super) enum Change {
    Install(Artifact),
    Rollback(String),
    ClipActions(String),
    OfficialWeb(bool),
    OfficialWebSelect(String),
    OfficialWebRollback,
    OfficialWebRemove(String),
    Grant(String, Permission),
    Revoke(String, Option<Permission>),
    Enable(String, bool),
    Remove(String),
}

impl Change {
    // These are the only mutations that introduce or re-enable code.
    pub fn needs_admission(&self) -> bool {
        matches!(
            self,
            Self::Install(_) | Self::Rollback(_) | Self::Enable(_, true) | Self::Grant(..)
        )
    }

    pub fn id(&self) -> &str {
        match self {
            Self::Install(i) => &i.id,
            Self::OfficialWeb(_)
            | Self::OfficialWebSelect(_)
            | Self::OfficialWebRollback
            | Self::OfficialWebRemove(_) => super::provider::OFFICIAL_WEB_ID,
            Self::ClipActions(id)
            | Self::Rollback(id)
            | Self::Enable(id, _)
            | Self::Grant(id, _)
            | Self::Revoke(id, _)
            | Self::Remove(id) => id,
        }
    }
}

// Both the CLI and the graphical review work on exactly the bytes that were
// inspected. No path or package is reopened between consent and publication.
pub(super) fn prepare(current: &Inventory, change: Change) -> Result<Snapshot> {
    prepare_with_grants(current, change, &[])
}

pub(super) fn prepare_with_grants(
    current: &Inventory,
    change: Change,
    flags: &[Permission],
) -> Result<Snapshot> {
    ensure!(
        !current.has_temporary(),
        "cannot prepare saved changes from runtime grants"
    );
    let mut inventory = current.clone();
    let selecting = matches!(change, Change::ClipActions(_));
    let explicit = if flags.is_empty() {
        None
    } else {
        ensure!(
            matches!(
                change,
                Change::Install(_) | Change::Rollback(_) | Change::Enable(_, true)
            ),
            "unexpected grants"
        );
        Some(change.id().to_owned())
    };
    let index = inventory.packages.iter().position(|i| i.package.id == change.id());
    let replacing = matches!(
        change,
        Change::Install(_) | Change::Rollback(_) | Change::Remove(_) | Change::Enable(_, false)
    ) && inventory.clip_actions.as_deref() == Some(change.id());
    match change {
        Change::OfficialWeb(enabled) => inventory.web_runtime.disabled = !enabled,
        Change::OfficialWebSelect(version) => select_official_web(&mut inventory, version)?,
        Change::OfficialWebRollback => {
            let version = inventory
                .web_runtime
                .previous
                .clone()
                .context("no retained official Web release")?;
            select_official_web(&mut inventory, version)?;
        }
        Change::OfficialWebRemove(version) => {
            ensure!(
                super::provider::official_web_supported(&version),
                "unsupported official Web release"
            );
            if super::provider::official_web_version(&inventory.web_runtime)
                == Some(version.as_str())
            {
                inventory.web_runtime.disabled = true;
                inventory.web_runtime.selected = Some(version.clone());
            }
            if inventory.web_runtime.previous.as_deref() == Some(version.as_str()) {
                inventory.web_runtime.previous = None;
            }
        }
        Change::ClipActions(id) => {
            inventory.clip_actions = (id != super::clip_actions::DEFAULT).then_some(id);
        }
        Change::Install(package) => {
            if let Some(idx) = index {
                let old = &inventory.packages[idx];
                ensure!(package.publisher() == old.package.publisher(),
                    "extension publisher changed; remove the installed package before changing publisher");
                ensure!(
                    package.revision > old.package.revision,
                    "update must increase revision"
                );
                let next = Installed::proposed(package, old.enabled);
                let replaced = std::mem::replace(&mut inventory.packages[idx], next);
                inventory.packages[idx].previous = Some(replaced.package);
            } else {
                inventory.packages.push(Installed::proposed(package, true));
            }
        }
        Change::Rollback(_) => {
            let item = &mut inventory.packages[index.context("package not installed")?];
            let prior = item.previous.take().context("no previous revision")?;
            ensure!(
                prior.id == item.package.id
                    && prior.publisher() == item.package.publisher()
                    && prior.revision > 0
                    && prior.revision < item.package.revision,
                "invalid rollback identity"
            );
            // Recompile the entire graph with today's dependencies. Never
            // restore a grant or reactivate a disabled package from history.
            *item = Installed::proposed(prior, item.enabled);
        }
        Change::Grant(_, permission) => {
            inventory.packages[index.context("package not installed")?]
                .grant_optional(permission)?;
        }
        Change::Revoke(id, permission) => inventory.revoke(&id, permission)?,
        Change::Enable(_, enabled) => {
            let item = &mut inventory.packages[index.context("package not installed")?];
            if enabled {
                item.grant_required();
            }
            item.enabled = enabled;
        }
        Change::Remove(_) => {
            inventory.packages.remove(index.context("package not installed")?);
        }
    }
    if let Some(id) = explicit {
        let item = inventory
            .packages
            .iter_mut()
            .find(|i| i.package.id == id)
            .context("package not installed")?;
        for &p in flags {
            ensure!(
                item.package.permissions().any(|v| v == p),
                "unrequested permission"
            );
            if !item.has(p) {
                item.grant_optional(p)?;
            }
        }
    }
    // Do not let a newly installed revision take over the user's Inspector.
    if replacing {
        inventory.clip_actions = None;
    }
    inventory.packages.sort_by(|a, b| a.package.id.cmp(&b.package.id));
    inventory.publication = super::Uuid::new_v4();
    let mut snapshot = Snapshot::compile(inventory)?;
    // Revoking the last usable action returns the slot to the built-in
    // provider. A later grant must not take the slot back automatically.
    if let Some(id) = &snapshot.inventory.clip_actions
        && !snapshot
            .active_package(id)
            .is_some_and(|i| snapshot.offers_clip_actions(&i.package))
    {
        ensure!(!selecting, "no authorized clip actions");
        snapshot.inventory.clip_actions = None;
    }
    // Include the retained package in both the CLI preflight and GUI review.
    snapshot.source = Source::of(Some(&encoded(&snapshot.inventory)?));
    Ok(snapshot)
}

fn encoded(inventory: &Inventory) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(inventory)?;
    ensure!(
        bytes.len() as u64 <= INVENTORY_MAX,
        "extension storage budget exceeded"
    );
    Ok(bytes)
}

pub(super) fn publish(path: &Path, expected: Source, next: &Snapshot) -> Result<()> {
    ensure!(
        expected != Source::Unreadable && !next.inventory.has_temporary() && next.faults.is_empty(),
        "cannot publish a runtime projection"
    );
    let bytes = encoded(&next.inventory)?;
    ensure!(
        !next.inventory.publication.is_nil() && Source::of(Some(&bytes)) == next.source,
        "invalid prepared publication identity"
    );
    // The incoming base was verified before review. Compare its exact bytes
    // under the writer lock without parsing or verifying the inventory again.
    let _lock = lock_inventory(path)?;
    ensure!(
        Source::of(inventory_bytes(path)?.as_deref()) == expected,
        "inventory changed; reopen the extension manager"
    );
    mondrian_storage::write_durable_file_atomically(path, &bytes)?;
    // Manifest publication is authoritative. A failed cleanup can be retried
    // explicitly; never report a committed permission/update as failed.
    if let Err(error) = super::runtime_images::prune_locked(path, &next.inventory) {
        tracing::warn!(%error, "runtime image cleanup deferred");
    }
    Ok(())
}

// Retain the same lock used by publishers through the UI-thread activation.
// A delayed monitor wake cannot authorize a decision on replaced bytes.
pub(super) fn guard_source(path: &Path, expected: Source) -> Result<fs::File> {
    let lock = lock_inventory(path)?;
    check_source(path, expected)?;
    Ok(lock)
}

/// A reviewed local draft may run before the first extension is published.
/// Preserve that exact absence as an epoch and refuse unreadable state.
pub(super) fn check_epoch(path: &Path, expected: Source) -> Result<()> {
    match expected {
        Source::Missing => {
            ensure!(
                inventory_bytes(path)?.is_none(),
                "inventory changed after script review"
            );
            Ok(())
        }
        _ => check_source(path, expected),
    }
}

pub(super) fn guard_epoch(path: &Path, expected: Source) -> Result<fs::File> {
    let lock = lock_inventory(path)?;
    check_epoch(path, expected)?;
    Ok(lock)
}

// Reads open one atomically published inventory version. No mutation or
// blocking guest pipe operation needs to hold the publication lock.
pub(super) fn check_source(path: &Path, expected: Source) -> Result<()> {
    let Source::File(expected) = expected else {
        anyhow::bail!("inventory not published");
    };
    let mut hash = blake3::Hasher::new();
    copy_bounded(path, INVENTORY_MAX, &mut hash)?;
    ensure!(
        hash.finalize() == expected,
        "inventory changed; reopen the extension manager"
    );
    Ok(())
}

pub(super) fn inventory_busy(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<fs::TryLockError>()
            .is_some_and(|lock| matches!(lock, fs::TryLockError::WouldBlock))
    })
}

pub(super) fn lock_inventory(path: &Path) -> Result<fs::File> {
    let parent = path.parent().context("no extension directory")?;
    fs::create_dir_all(parent)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))?;
    lock.try_lock().context("another extension update is in progress")?;
    Ok(lock)
}

fn select_official_web(inventory: &mut Inventory, version: String) -> Result<()> {
    ensure!(
        super::provider::official_web_supported(&version),
        "unsupported official Web release"
    );
    let current = super::provider::official_web_version(&inventory.web_runtime).map(str::to_owned);
    if current.as_deref() != Some(version.as_str()) {
        inventory.web_runtime.previous = current;
    }
    inventory.web_runtime.selected = Some(version);
    Ok(())
}
