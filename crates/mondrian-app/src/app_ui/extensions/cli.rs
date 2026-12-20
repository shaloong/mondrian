//! The CLI reviews the same proposed snapshot as the native manager.
//! Flags can approve requested permissions only for this operation.
use super::{
    manifest::{Installed, Permission},
    storage::{self, Change},
    Snapshot,
};
use anyhow::{ensure, Context, Result};
use std::{ffi::OsString, path::Path};

const USAGE: &str = "expected --extension verify-web | list | access <id> | check <package.json> | install <package.json> [--publisher=<key>] [grants] | enable <id> [grants] | clip-actions <id|default> | rollback <id> [grants] | disable <id> | grant <id> <permission> | revoke <id> [permission] | remove <id>. Grants: --allow-edit --allow-selection --allow-compute --allow-language --allow-metadata --allow-copy --allow-paste --allow-save";

fn parse_permission(name: Option<&str>) -> Result<Permission> {
    Permission::ALL
        .into_iter()
        .find(|p| Some(p.name()) == name)
        .context("unknown permission")
}

fn confirm(item: &Installed, previous: Option<&Installed>, flags: &[Permission]) -> Result<()> {
    for permission in item.package.permissions() {
        if item.package.optional_permissions.contains(&permission)
            || previous.is_some_and(|p| p.has(permission))
        {
            continue;
        }
        ensure!(
            flags.contains(&permission),
            "requires explicit --allow-{}",
            permission.name()
        );
    }
    Ok(())
}

pub(super) fn manage(path: &Path, args: &[OsString]) -> Result<String> {
    let op = args.first().and_then(|v| v.to_str()).context(USAGE)?;
    let (current, source) = storage::load_base(path)?;
    if op == "list" {
        ensure!(args.len() == 1, "{USAGE}");
        let snapshot = Snapshot::compile(current)?;
        return Ok(snapshot
            .inventory
            .packages
            .iter()
            .map(|i| {
                format!(
                    "{} revision={} enabled={} edit={} language={} selection={} compute={} metadata={} copy={} paste={} save={} previous={} clip_actions={}",
                    i.package.id,
                    i.package.revision,
                    i.enabled,
                    i.allow_edit,
                    i.allow_language,
                    i.allow_selection,
                    i.allow_compute,
                    i.allow_metadata,
                    i.allow_copy,
                    i.allow_paste,
                    i.allow_save,
                    i.previous.as_ref().map_or_else(|| "-".to_string(), |p| p.revision.to_string()),
                    if snapshot.inventory.clip_actions.as_ref() == Some(&i.package.id) { "selected" } else if snapshot.offers_clip_actions(&i.package) { "available" } else { "-" }
                )
            })
            .collect::<Vec<_>>()
            .join("\n"));
    }
    let arg = args.get(1).context(USAGE)?;
    let flags = &args[2..];
    let id = || arg.to_str().map(str::to_owned).context("expected package id");
    if op == "access" {
        ensure!(flags.is_empty(), "{USAGE}");
        let snapshot = Snapshot::compile(current)?;
        let item = snapshot.inventory.find(&id()?).context("unknown extension")?;
        let p = &item.package;
        let blocked: std::collections::BTreeMap<_, _> = snapshot.plans.blocked(p).collect();
        return Ok(serde_json::json!({
            "id": p.id,
            "publisher": p.publisher(),
            "dependencies": snapshot.dependencies(&p.id),
            "revision": p.revision,
            "enabled": item.enabled,
            "permissions": p.permissions().collect::<Vec<_>>(),
            "optional_permissions": p.optional_permissions,
            "granted": p.permissions().filter(|&permission| item.has(permission)).collect::<Vec<_>>(),
            "blocked_commands": blocked,
        }).to_string());
    }
    let change = match op {
        "install" | "check" => Change::Install(storage::package(Path::new(arg))?),
        "clip-actions" if flags.is_empty() => Change::ClipActions(if arg == "default" {
            super::clip_actions::DEFAULT.to_owned()
        } else {
            id()?
        }),
        "rollback" => Change::Rollback(id()?),
        "enable" => Change::Enable(id()?, true),
        "disable" if flags.is_empty() => Change::Enable(id()?, false),
        "remove" if flags.is_empty() => Change::Remove(id()?),
        "grant" if flags.len() == 1 => Change::Grant(id()?, parse_permission(flags[0].to_str())?),
        "revoke" if flags.len() <= 1 => {
            let permission = flags.first().map(|key| parse_permission(key.to_str())).transpose()?;
            Change::Revoke(id()?, permission)
        }
        _ => anyhow::bail!("{USAGE}"),
    };
    let id = change.id().to_owned();
    let inspect = change.needs_admission();
    let mut publisher = None;
    let mut grants = Vec::new();
    if matches!(op, "install" | "enable" | "rollback") {
        for flag in flags {
            let flag = flag.to_str().context(USAGE)?;
            if let Some(key) = flag.strip_prefix("--publisher=") {
                ensure!(op == "install" && publisher.is_none(), "{USAGE}");
                publisher = Some(key);
            } else {
                grants.push(parse_permission(flag.strip_prefix("--allow-"))?);
            }
        }
    }
    if let Change::Install(package) = &change
        && op == "install"
    {
        ensure!(
            publisher == package.publisher(),
            "signed installs require a matching --publisher=<key>; unsigned installs must omit it"
        );
    }
    let next = storage::prepare_with_grants(&current, change, &grants)?;
    let check_modules = || -> Result<()> {
        if inspect {
            let item = next.inventory.find(&id).context("missing candidate")?;
            if let Some(modules) = super::admission::Modules::collect(&item.package) {
                modules.check(&std::sync::atomic::AtomicBool::new(false))?;
            }
        }
        Ok(())
    };
    let mut report = format!("{op} {id}");
    match op {
        "check" => {
            ensure!(flags.is_empty(), "{USAGE}");
            check_modules()?;
            let p = &next.inventory.find(&id).context("missing candidate")?.package;
            return Ok(serde_json::json!({
                "api":p.api,"id":p.id,"revision":p.revision,"publisher":p.publisher(),
                "dependencies": next.dependencies(&p.id),
                "permissions":p.permissions().collect::<Vec<_>>(),
                "optional_permissions":p.optional_permissions,
                "clip_actions":p.clip_actions,
                "commands":p.commands.iter().map(|c|&c.id).collect::<Vec<_>>(),
                "windows":p.windows.iter().map(|w|&w.id).collect::<Vec<_>>(),
            })
            .to_string());
        }
        "install" | "rollback" | "enable" => {
            let candidate = next.inventory.find(&id).context("missing candidate")?;
            if op == "rollback" {
                report.push_str(&format!(" revision={}", candidate.package.revision));
            }
            // Switching revisions always needs fresh authorization, even when disabled.
            let previous = if op == "enable" {
                current.find(&id)
            } else {
                None
            };
            confirm(candidate, previous, &grants)?;
        }
        "revoke" => {
            for item in next.inventory.disabled_since(&current) {
                report.push_str(&format!("\ndisabled {}", item.package.id));
            }
        }
        _ => {}
    }
    check_modules()?;
    storage::publish(path, source, &next)?;
    Ok(report)
}
