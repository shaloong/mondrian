//! The CLI reviews the same proposed snapshot as the native manager.
//! Flags can approve requested permissions only for this operation.
use super::{
    manifest::{Installed, Permission},
    storage::{self, Change},
    Snapshot,
};
use anyhow::{ensure, Context, Result};
use std::{ffi::OsString, path::Path};

const USAGE: &str = "expected --extension [--json-errors] web-runtime-info [version] | install-web <archive.zip> [version] | download-web [version] | select-web <version> | rollback-web | remove-web <version> | verify-web [version] | verify-worker <id> <file> | verify-provider <id> | verify-native <id> | stage-worker <id> <file> | prune-workers | list | access <id> | check <package.json> | install <package.json> [--publisher=<key>] [grants] | enable <id> [grants] | clip-actions <id|default> | rollback <id> [grants] | disable <id> | grant <id> <permission> | revoke <id> [permission] | remove <id>. Grants: --allow-edit --allow-selection --allow-compute --allow-language --allow-metadata --allow-copy --allow-paste --allow-save --allow-provide-runtime --allow-execute-native";

// The machine-readable channel contains no untrusted text, file names,
// package payloads or assertion messages. Keep the cause chain for humans.
#[derive(Debug, thiserror::Error, serde::Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
enum Refusal {
    #[error("{}", USAGE)]
    Usage,
    #[error("unable to read the extension inventory")]
    Inventory,
    #[error("unknown extension")]
    NotInstalled,
    #[error("unable to read or verify the extension package")]
    Package,
    #[error(
        "signed installs require a matching --publisher=<key>; unsigned installs must omit it"
    )]
    PublisherPin,
    #[error("requires explicit --allow-{permission}")]
    PermissionRequired { permission: &'static str },
    #[error("extension change rejected")]
    CandidateRejected,
    #[error("extension module check failed")]
    ModuleCheck,
    #[error("unable to publish the extension change")]
    Publication,
    #[error("Web panel runtime check failed")]
    WebRuntime,
    #[error("official Web runtime installation failed")]
    WebDeployment,
    #[error("no signed runtime worker for this platform")]
    WorkerTarget,
    #[error("unable to match worker file to the signed target")]
    WorkerFile,
    #[error("unable to publish or reclaim runtime image")]
    WorkerStorage,
    #[error("native runtime startup check failed")]
    WorkerRuntime,
    #[error("extension operation failed")]
    Internal,
}

/// Execute a single extension operation. Preserve the normal output and
/// non-zero exit status when scripts opt into a versioned error record.
pub fn run_cli(args: &[OsString]) -> Result<std::process::ExitCode> {
    use std::process::ExitCode;
    let structured = args.first().is_some_and(|arg| arg == "--json-errors");
    let args = &args[usize::from(structured)..];
    match execute(args) {
        Ok(report) => {
            println!("{report}");
            Ok(ExitCode::SUCCESS)
        }
        Err(error) if structured => {
            let reason = error.downcast_ref::<Refusal>().unwrap_or(&Refusal::Internal);
            let record = serde_json::json!({
                "api": 1, "request": super::Uuid::new_v4(), "error": reason,
            });
            eprintln!("{record}");
            Ok(ExitCode::FAILURE)
        }
        Err(error) => Err(error),
    }
}

fn execute(args: &[OsString]) -> Result<String> {
    if args.first().is_some_and(|op| op == "web-runtime-info") {
        ensure!(args.len() <= 2, Refusal::Usage);
        let path = storage::path().context(Refusal::Inventory)?;
        let mut settings = super::manifest::OfficialWebSettings::default();
        if let Some(version) = args.get(1) {
            let version = version.to_str().context(Refusal::Usage)?;
            ensure!(
                super::provider::official_web_supported(version),
                Refusal::WebDeployment
            );
            settings.selected = Some(version.to_owned());
        }
        return Ok(serde_json::to_string(
            &super::provider::official_web_deployment(&path, &settings),
        )?);
    }
    if args.first().is_some_and(|op| op == "install-web" || op == "download-web") {
        let online = args[0] == "download-web";
        ensure!(
            if online {
                args.len() <= 2
            } else {
                (2..=3).contains(&args.len())
            },
            Refusal::Usage
        );
        #[cfg(windows)]
        {
            let version = args
                .get(if online { 1 } else { 2 })
                .map(|v| v.to_str().context(Refusal::Usage))
                .transpose()?;
            let release =
                super::official_web_windows::release(version).context(Refusal::WebDeployment)?;
            let path = storage::path().context(Refusal::Inventory)?;
            let stop = std::sync::atomic::AtomicBool::new(false);
            let bytes = if online {
                super::official_web_windows::download_and_install(
                    &path,
                    Some(release.version),
                    &stop,
                    &std::sync::atomic::AtomicU64::new(0),
                )
            } else {
                super::official_web_windows::install(
                    &path,
                    Some(release.version),
                    Path::new(&args[1]),
                    &stop,
                )
            }
            .context(Refusal::WebDeployment)?;
            return Ok(
                serde_json::json!({"api":1,"version":release.version,"installed_bytes":bytes})
                    .to_string(),
            );
        }
        #[cfg(not(windows))]
        return Err(anyhow::anyhow!(
            "the official Web engine uses system components on this platform"
        ))
        .context(Refusal::WebDeployment);
    }
    if args.first().is_some_and(|op| op == "verify-web") {
        ensure!(args.len() <= 2, Refusal::Usage);
        let version = args
            .get(1)
            .map(|v| v.to_str().map(str::to_owned).context(Refusal::Usage))
            .transpose()?;
        ensure!(
            version.as_deref().is_none_or(super::provider::official_web_supported),
            Refusal::Usage
        );
        super::web::verify_runtime(version).context(Refusal::WebRuntime)?;
        return Ok("Web panel rendering, state updates and input are ready".into());
    }
    manage(&storage::path().context(Refusal::Inventory)?, args)
}

fn parse_permission(name: Option<&str>) -> Result<Permission> {
    Permission::ALL
        .into_iter()
        .find(|p| Some(p.name()) == name)
        .context(Refusal::Usage)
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
            Refusal::PermissionRequired { permission: permission.name() }
        );
    }
    Ok(())
}

pub(super) fn manage(path: &Path, args: &[OsString]) -> Result<String> {
    let op = args.first().and_then(|v| v.to_str()).context(Refusal::Usage)?;
    let (current, source) = storage::load_base(path).context(Refusal::Inventory)?;
    if op == "list" {
        ensure!(args.len() == 1, Refusal::Usage);
        let snapshot = Snapshot::compile(current).context(Refusal::Inventory)?;
        return Ok(snapshot
            .inventory
            .packages
            .iter()
            .map(|i| {
                format!(
                    "{} revision={} enabled={} edit={} language={} selection={} compute={} metadata={} copy={} paste={} save={} provide-runtime={} previous={} clip_actions={} execute-native={} network={}",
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
                    i.has(Permission::ProvideRuntime),
                    i.previous.as_ref().map_or_else(|| "-".to_string(), |p| p.revision.to_string()),
                    if snapshot.inventory.clip_actions.as_ref() == Some(&i.package.id) { "selected" } else if snapshot.offers_clip_actions(&i.package) { "available" } else { "-" },
                    i.has(Permission::ExecuteNative),
                    i.has(Permission::Network)
                )
            })
            .collect::<Vec<_>>()
            .join("\n"));
    }
    if op == "prune-workers" {
        ensure!(args.len() == 1, Refusal::Usage);
        let snapshot = Snapshot::compile(current).context(Refusal::Inventory)?;
        let (removed, instances) = super::runtime_images::prune(path, source, &snapshot.inventory)
            .context(Refusal::WorkerStorage)?;
        return Ok(
            serde_json::json!({"api":1,"removed":removed,"removed_instances":instances})
                .to_string(),
        );
    }
    if matches!(op, "select-web" | "rollback-web" | "remove-web") {
        #[cfg(windows)]
        {
            let version = || {
                args.get(1)
                    .and_then(|arg| arg.to_str())
                    .map(str::to_owned)
                    .context(Refusal::Usage)
            };
            let change = match op {
                "select-web" if args.len() == 2 => Change::OfficialWebSelect(version()?),
                "rollback-web" if args.len() == 1 => Change::OfficialWebRollback,
                "remove-web" if args.len() == 2 => Change::OfficialWebRemove(version()?),
                _ => return Err(Refusal::Usage.into()),
            };
            let next = storage::prepare(&current, change).context(Refusal::CandidateRejected)?;
            let stop = std::sync::atomic::AtomicBool::new(false);
            if op == "remove-web" {
                let version = version()?;
                storage::publish(path, source, &next).context(Refusal::Publication)?;
                let bytes = super::official_web_windows::remove(path, &version, next.source, &stop)
                    .context(Refusal::WebDeployment)?;
                return Ok(
                    serde_json::json!({"api":1,"version":version,"removed_bytes":bytes})
                        .to_string(),
                );
            }
            let selected = super::provider::official_web_version(&next.inventory.web_runtime)
                .context(Refusal::WebDeployment)?;
            let _lease = super::official_web_windows::acquire(path, Some(selected), Some(&stop))
                .context(Refusal::WebDeployment)?;
            storage::publish(path, source, &next).context(Refusal::Publication)?;
            return Ok(serde_json::json!({"api":1,"version":selected}).to_string());
        }
        #[cfg(not(windows))]
        return Err(anyhow::anyhow!(
            "the system Web engine is updated by its platform package manager"
        ))
        .context(Refusal::WebDeployment);
    }
    let arg = args.get(1).context(Refusal::Usage)?;
    let flags = &args[2..];
    let id = || arg.to_str().map(str::to_owned).context(Refusal::Usage);
    if matches!(op, "verify-provider" | "verify-native") {
        ensure!(flags.is_empty(), Refusal::Usage);
        let role = if op == "verify-provider" {
            Permission::ProvideRuntime
        } else {
            Permission::ExecuteNative
        };
        return verify_provider(path, source, current, &id()?, role);
    }
    if arg == super::provider::OFFICIAL_WEB_ID && matches!(op, "access" | "enable" | "disable") {
        ensure!(flags.is_empty(), Refusal::Usage);
        let id = super::provider::OFFICIAL_WEB_ID;
        if op == "access" {
            let snapshot = Snapshot::compile(current).context(Refusal::Inventory)?;
            return Ok(serde_json::json!({
                "api":1, "id":id, "official":true, "service":"web-ui", "protocol":super::provider::WEB_PROTOCOL,
                "engine":super::provider::official_web_engine(),
                "deployment":super::provider::official_web_deployment(path,&snapshot.inventory.web_runtime),
                "enabled":!snapshot.inventory.web_runtime.disabled,
                "launch":snapshot.official_web_launch(),
                "runtime_consumers":snapshot.runtime_consumers(id),
            })
            .to_string());
        }
        let next = storage::prepare(&current, Change::OfficialWeb(op == "enable"))
            .context(Refusal::CandidateRejected)?;
        storage::publish(path, source, &next).context(Refusal::Publication)?;
        return Ok(format!("{op} {id}"));
    }
    if matches!(op, "access" | "verify-worker" | "stage-worker") {
        let worker_file = match (op, flags) {
            ("verify-worker" | "stage-worker", [file]) => Some(file),
            ("access", []) => None,
            _ => return Err(Refusal::Usage.into()),
        };
        let snapshot = Snapshot::compile(current).context(Refusal::Inventory)?;
        let item = snapshot.inventory.find(&id()?).context(Refusal::NotInstalled)?;
        let p = &item.package;
        if let Some(file) = worker_file {
            let publisher = p.publisher().context(Refusal::WorkerTarget)?;
            let (role, declaration) = p.worker_declaration().context(Refusal::WorkerTarget)?;
            let runtime = declaration.inspect();
            let worker = runtime.worker.context(Refusal::WorkerTarget)?;
            let matched_bytes = if op == "stage-worker" {
                super::runtime_images::stage(
                    path,
                    source,
                    &snapshot.inventory,
                    worker,
                    Path::new(file),
                    &std::sync::atomic::AtomicBool::new(false),
                )
                .context(Refusal::WorkerStorage)?
            } else {
                worker.verify_file(Path::new(file)).context(Refusal::WorkerFile)?
            };
            return Ok(serde_json::json!({
                "api": p.api, "id": p.id, "revision": p.revision, "publisher": publisher,
                "runtime_provider": (role == Permission::ProvideRuntime).then_some(&runtime),
                "native_worker": (role == Permission::ExecuteNative).then_some(&runtime),
                "matched_bytes": matched_bytes,
            })
            .to_string());
        }
        let blocked: std::collections::BTreeMap<_, _> = snapshot.plans.blocked(p).collect();
        return Ok(serde_json::json!({
            "api": p.api,
            "id": p.id,
            "publisher": p.publisher(),
            "dependencies": snapshot.dependencies(&p.id),
            "window_providers": snapshot.window_providers(p),
            "command_providers": snapshot.command_providers(p),
            "runtime_consumers": snapshot.runtime_consumers(&p.id),
            "runtime_provider": p.runtime_provider.as_ref().map(|r| r.inspect()),
            "native_worker": p.native_worker.as_ref().map(|r| r.inspect()),
            "native_commands": snapshot.native_commands(p),
            "revision": p.revision,
            "stored_worker_bytes": p.worker_declaration()
                .and_then(|(_,r)|r.inspect().worker)
                .map(|w| super::runtime_images::stored_bytes(path, w))
                .transpose().context(Refusal::WorkerStorage)?.flatten(),
            "enabled": item.enabled,
            "permissions": p.permissions().collect::<Vec<_>>(),
            "optional_permissions": p.optional_permissions,
            "network_endpoints": p.network_endpoints().collect::<Vec<_>>(),
            "granted": p.permissions().filter(|&permission| item.has(permission)).collect::<Vec<_>>(),
            "blocked_commands": blocked,
        }).to_string());
    }
    let change = match op {
        "install" | "check" => {
            Change::Install(storage::package(Path::new(arg)).context(Refusal::Package)?)
        }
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
        _ => anyhow::bail!(Refusal::Usage),
    };
    let id = change.id().to_owned();
    let inspect = change.needs_admission();
    let mut publisher = None;
    let mut grants = Vec::new();
    if matches!(op, "install" | "enable" | "rollback") {
        for flag in flags {
            let flag = flag.to_str().context(Refusal::Usage)?;
            if let Some(key) = flag.strip_prefix("--publisher=") {
                ensure!(op == "install" && publisher.is_none(), Refusal::Usage);
                publisher = Some(key);
            } else {
                grants.push(parse_permission(flag.strip_prefix("--allow-"))?);
            }
        }
    }
    if let Change::Install(package) = &change
        && op == "install"
    {
        ensure!(publisher == package.publisher(), Refusal::PublisherPin);
    }
    let next = storage::prepare_with_grants(&current, change, &grants)
        .context(Refusal::CandidateRejected)?;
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
            ensure!(flags.is_empty(), Refusal::Usage);
            check_modules().context(Refusal::ModuleCheck)?;
            let p = &next.inventory.find(&id).context("missing candidate")?.package;
            return Ok(serde_json::json!({
                "api":p.api,"id":p.id,"revision":p.revision,"publisher":p.publisher(),
                "dependencies": next.dependencies(&p.id),
                "window_providers": next.window_providers(p),
                "command_providers": next.command_providers(p),
                "runtime_consumers": next.runtime_consumers(&p.id),
                "runtime_provider": p.runtime_provider.as_ref().map(|r| r.inspect()),
                "native_worker": p.native_worker.as_ref().map(|r| r.inspect()),
                "native_commands": next.native_commands(p),
                "permissions":p.permissions().collect::<Vec<_>>(),
                "optional_permissions":p.optional_permissions,
                "network_endpoints":p.network_endpoints().collect::<Vec<_>>(),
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
    check_modules().context(Refusal::ModuleCheck)?;
    storage::publish(path, source, &next).context(Refusal::Publication)?;
    Ok(report)
}

fn verify_provider(
    path: &Path,
    source: storage::Source,
    inventory: super::manifest::Inventory,
    id: &str,
    role: Permission,
) -> Result<String> {
    use std::time::{Duration, Instant};
    let snapshot = Snapshot::compile(inventory).context(Refusal::Inventory)?;
    let item = snapshot.inventory.find(id).context(Refusal::NotInstalled)?;
    let p = &item.package;
    let publisher = p.publisher().context(Refusal::WorkerTarget)?;
    let (actual, declaration) = p.worker_declaration().context(Refusal::WorkerTarget)?;
    ensure!(role == actual, Refusal::WorkerTarget);
    let runtime = declaration.inspect();
    ensure!(
        item.enabled && item.has(role),
        Refusal::PermissionRequired { permission: role.name() }
    );
    let protocol = runtime.protocol.context(Refusal::WorkerTarget)?;
    let target = runtime.worker.context(Refusal::WorkerTarget)?;
    let lease = super::runtime_images::materialize(path, source, &snapshot.inventory, target, None)
        .context(Refusal::WorkerStorage)?;
    let worker = lease.spawn().context(Refusal::WorkerRuntime)?;
    let mut check_at = Instant::now();
    mondrian_extension_runtime::verify_provider_ready(worker, runtime.service, || {
        let now = Instant::now();
        if now < check_at {
            return false;
        }
        check_at = now + Duration::from_millis(100);
        storage::guard_source(path, source).is_err()
    })
    .context(Refusal::WorkerRuntime)?;
    {
        let _guard = storage::guard_source(path, source).context(Refusal::WorkerRuntime)?;
        // The diagnostic result is valid only for the same saved publication.
    }
    lease.close().context(Refusal::WorkerStorage)?;
    Ok(serde_json::json!({
        "api":p.api,"id":p.id,"revision":p.revision,"publisher":publisher,
        "service":runtime.service,"protocol":protocol,"ready":true,
    })
    .to_string())
}
