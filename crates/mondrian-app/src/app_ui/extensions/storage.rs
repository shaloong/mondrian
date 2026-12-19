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
pub(super) fn load(path: &Path) -> Result<Inventory> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Inventory::default()),
        Err(e) => Err(e.into()),
        Ok(_) => Ok(serde_json::from_slice(&read(path, INVENTORY_MAX)?)?),
    }
}

pub(super) fn manage(path: &Path, args: &[OsString]) -> Result<String> {
    let usage="expected --extension list | install <package.json> [--allow-edit] [--allow-language] | enable <id> | disable <id> | remove <id>";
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
                    "{} revision={} enabled={} edit={} language={}",
                    i.package.id, i.package.revision, i.enabled, i.allow_edit, i.allow_language
                )
            })
            .collect::<Vec<_>>()
            .join("\n"));
    }
    let parent = path.parent().context("no extension directory")?;
    fs::create_dir_all(parent)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))?;
    lock.try_lock().context("another extension update is in progress")?;
    let mut inventory = load(path)?;
    let arg = args.get(1).context(usage)?;
    let id = if op == "install" {
        let flags = &args[2..];
        ensure!(
            flags.iter().all(|f| f == "--allow-edit" || f == "--allow-language"),
            "{usage}"
        );
        let package: Package = serde_json::from_slice(&read(Path::new(arg), PACKAGE_MAX)?)?;
        let id = package.id.clone();
        let mut installed = Installed {
            package,
            enabled: true,
            allow_edit: flags.iter().any(|f| f == "--allow-edit"),
            allow_language: flags.iter().any(|f| f == "--allow-language"),
        };
        if let Some(old) = inventory.packages.iter_mut().find(|i| i.package.id == id) {
            ensure!(
                installed.package.revision > old.package.revision,
                "update must increase revision"
            );
            installed.enabled = old.enabled;
            *old = installed;
        } else {
            inventory.packages.push(installed);
        }
        id
    } else {
        ensure!(args.len() == 2, "{usage}");
        let id = arg.to_str().context("expected package id")?;
        let index = inventory
            .packages
            .iter()
            .position(|i| i.package.id == id)
            .context("package not installed")?;
        match op {
            "enable" | "disable" => inventory.packages[index].enabled = op == "enable",
            "remove" => {
                inventory.packages.remove(index);
            }
            _ => anyhow::bail!("{usage}"),
        }
        id.to_owned()
    };
    inventory.packages.sort_by(|a, b| a.package.id.cmp(&b.package.id));
    let snapshot = Snapshot::compile(inventory)?;
    let bytes = serde_json::to_vec(&snapshot.inventory)?;
    ensure!(
        bytes.len() as u64 <= INVENTORY_MAX,
        "extension storage budget exceeded"
    );
    mondrian_storage::write_durable_file_atomically(path, &bytes)?;
    Ok(format!("{op} {id}"))
}
