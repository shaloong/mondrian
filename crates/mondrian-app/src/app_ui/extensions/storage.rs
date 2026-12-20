//! One atomic machine inventory. A package is one bounded, self-contained JSON
//! value. There is no archive extraction, executable search path or network fetch.
use super::{
    manifest::{Installed, Inventory, Package},
    Snapshot,
};
use anyhow::{ensure, Context, Result};
use std::{
    ffi::OsString,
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
fn read(path: &Path, max: u64) -> Result<Vec<u8>> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file() && metadata.len() <= max,
        "expected a bounded regular file"
    );
    let mut bytes = Vec::new();
    fs::File::open(path)?.take(max + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= max, "file exceeds size budget");
    Ok(bytes)
}
fn inventory_bytes(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
        Ok(_) => Ok(Some(read(path, INVENTORY_MAX)?)),
    }
}
pub(super) fn load(path: &Path) -> Result<Inventory> {
    Ok(inventory_bytes(path)?
        .as_deref()
        .map(serde_json::from_slice)
        .transpose()?
        .unwrap_or_default())
}

// Only a bounded regular file that failed decoding or validation is eligible.
// A read failure must never turn into permission to replace the file.
pub(super) struct Recovery {
    bytes: Vec<u8>,
    pub reason: anyhow::Error,
    backup: PathBuf,
}

pub(super) fn inspect(path: &Path) -> Result<(Snapshot, Option<Recovery>)> {
    let mut damaged = None;
    if let Some(bytes) = inventory_bytes(path)? {
        match serde_json::from_slice(&bytes)
            .map_err(anyhow::Error::from)
            .and_then(Snapshot::compile)
        {
            Ok(snapshot) => return Ok((snapshot, None)),
            Err(reason) => {
                damaged = Some(Recovery {
                    bytes,
                    reason,
                    backup: path.with_extension(format!("{}.bak", super::Uuid::new_v4())),
                })
            }
        }
    }
    Ok((Snapshot::compile(Inventory::default())?, damaged))
}

impl Recovery {
    pub fn backup(&self) -> &Path {
        &self.backup
    }

    pub fn reset(&self, path: &Path) -> Result<()> {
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
        mondrian_storage::write_durable_file_atomically(
            path,
            &serde_json::to_vec(&Inventory::default())?,
        )?;
        Ok(())
    }
}

pub(super) fn manage(path: &Path, args: &[OsString]) -> Result<String> {
    let usage="expected --extension list | install <package.json> [--allow-edit] [--allow-selection] [--allow-compute] [--allow-language] | enable <id> | disable <id> | remove <id>";
    let op = args.first().and_then(|v| v.to_str()).context(usage)?;
    if op == "list" {
        ensure!(args.len() == 1, "{usage}");
        let snapshot = Snapshot::compile(load(path)?)?;
        return Ok(snapshot
            .inventory
            .packages
            .iter()
            .map(|i| {
                format!(
                    "{} revision={} enabled={} edit={} language={} selection={} compute={}",
                    i.package.id,
                    i.package.revision,
                    i.enabled,
                    i.allow_edit,
                    i.allow_language,
                    i.allow_selection,
                    i.allow_compute
                )
            })
            .collect::<Vec<_>>()
            .join("\n"));
    }
    let arg = args.get(1).context(usage)?;
    let change = if op == "install" {
        let flags = &args[2..];
        ensure!(
            flags.iter().all(|f| f == "--allow-selection"
                || f == "--allow-compute"
                || f == "--allow-edit"
                || f == "--allow-language"),
            "{usage}"
        );
        Change::Install(Box::new(Installed {
            package: package(Path::new(arg))?,
            enabled: true,
            allow_selection: flags.iter().any(|f| f == "--allow-selection"),
            allow_compute: flags.iter().any(|f| f == "--allow-compute"),
            allow_edit: flags.iter().any(|f| f == "--allow-edit"),
            allow_language: flags.iter().any(|f| f == "--allow-language"),
        }))
    } else {
        ensure!(args.len() == 2, "{usage}");
        let id = arg.to_str().context("expected package id")?.to_owned();
        match op {
            "enable" | "disable" => Change::Enable(id, op == "enable"),
            "remove" => Change::Remove(id),
            _ => anyhow::bail!("{usage}"),
        }
    };
    let id = change.id().to_owned();
    let current = load(path)?;
    let next = prepare(&current, change)?;
    publish(path, &current, &next)?;
    Ok(format!("{op} {id}"))
}

pub(super) fn package(path: &Path) -> Result<Package> {
    Ok(serde_json::from_slice(&read(path, PACKAGE_MAX)?)?)
}

pub(super) enum Change {
    Install(Box<Installed>),
    Enable(String, bool),
    Remove(String),
}

impl Change {
    pub fn id(&self) -> &str {
        match self {
            Self::Install(i) => &i.package.id,
            Self::Enable(id, _) | Self::Remove(id) => id,
        }
    }
}

// Both the CLI and the graphical review work on exactly the bytes that were
// inspected. No path or package is reopened between consent and publication.
pub(super) fn prepare(current: &Inventory, change: Change) -> Result<Snapshot> {
    let mut inventory = current.clone();
    let index = inventory.packages.iter().position(|i| i.package.id == change.id());
    match change {
        Change::Install(mut item) => {
            if let Some(idx) = index {
                let old = &inventory.packages[idx];
                ensure!(
                    item.package.revision > old.package.revision,
                    "update must increase revision"
                );
                item.enabled = old.enabled;
                inventory.packages[idx] = *item;
            } else {
                inventory.packages.push(*item);
            }
        }
        Change::Enable(_, enabled) => {
            inventory.packages[index.context("package not installed")?].enabled = enabled
        }
        Change::Remove(_) => {
            inventory.packages.remove(index.context("package not installed")?);
        }
    }
    inventory.packages.sort_by(|a, b| a.package.id.cmp(&b.package.id));
    Snapshot::compile(inventory)
}

pub(super) fn publish(path: &Path, current: &Inventory, next: &Snapshot) -> Result<()> {
    let bytes = serde_json::to_vec(&next.inventory)?;
    ensure!(
        bytes.len() as u64 <= INVENTORY_MAX,
        "extension storage budget exceeded"
    );
    let _lock = lock_inventory(path)?;
    ensure!(
        serde_json::to_vec(&load(path)?)? == serde_json::to_vec(current)?,
        "inventory changed; reopen the extension manager"
    );
    mondrian_storage::write_durable_file_atomically(path, &bytes)?;
    Ok(())
}

fn lock_inventory(path: &Path) -> Result<fs::File> {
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
