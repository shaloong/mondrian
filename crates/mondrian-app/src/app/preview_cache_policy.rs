//! Machine-local cache policy. Project files and source proxy ownership are independent.
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use mondrian_render_cache::{TimelineRenderCacheConfig, TimelineRenderCacheUsage};
use serde::{Deserialize, Serialize};

use super::preview_render_cache::DEFAULT_QUEUE_CAPACITY;

pub(crate) const GIB: u64 = 1 << 30;
pub(crate) const MAX_GIB: u64 = u64::MAX / GIB;
const ARTIFACT_LIMIT: u64 = 256 << 20;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreviewCachePolicy {
    pub(crate) directory: Option<PathBuf>,
    pub(crate) capacity_gib: u64,
    pub(crate) reserve_gib: u64,
}

/// Explicit edits to the machine-local cache policy. Each write reloads the
/// current file and changes only the selected field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum PreviewCachePolicyChange {
    Directory(Option<PathBuf>),
    CapacityGiB(u64),
    ReserveGiB(u64),
    Reset,
}

impl Default for PreviewCachePolicy {
    fn default() -> Self {
        Self { directory: None, capacity_gib: 20, reserve_gib: 2 }
    }
}

impl PreviewCachePolicy {
    fn resolve(
        &self,
        platform_root: impl FnOnce() -> Option<PathBuf>,
    ) -> io::Result<TimelineRenderCacheConfig> {
        let root = self
            .directory
            .clone()
            .or_else(platform_root)
            .ok_or_else(|| io::Error::other("no absolute user cache directory available"))?;
        let bytes =
            |gib: u64| gib.checked_mul(GIB).ok_or_else(|| io::Error::other("cache size overflow"));
        let mut config = TimelineRenderCacheConfig::new(
            root,
            bytes(self.capacity_gib)?,
            ARTIFACT_LIMIT,
            DEFAULT_QUEUE_CAPACITY,
        )
        .map_err(io::Error::other)?;
        config.min_free_bytes = bytes(self.reserve_gib)?;
        Ok(config)
    }

    pub(crate) fn resolved_config(&self) -> io::Result<TimelineRenderCacheConfig> {
        self.resolve(platform_root)
    }
}

fn platform_root() -> Option<PathBuf> {
    let directory =
        |key: &str| std::env::var_os(key).map(PathBuf::from).filter(|p| p.is_absolute());
    if cfg!(windows) {
        directory("LOCALAPPDATA").map(|root| root.join("Mondrian/cache"))
    } else if cfg!(target_os = "macos") {
        directory("HOME").map(|root| root.join("Library/Caches/Mondrian"))
    } else {
        directory("XDG_CACHE_HOME")
            .or_else(|| directory("HOME").map(|home| home.join(".cache")))
            .map(|root| root.join("Mondrian/cache"))
    }
}

pub(crate) fn policy_path_in(base: &Path) -> Option<PathBuf> {
    base.is_absolute().then(|| base.join("preview-cache.json"))
}

fn policy_path() -> Option<PathBuf> {
    policy_path_in(&super::app_data_dir())
}

fn decode_policy(path: &Path) -> io::Result<PreviewCachePolicy> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(PreviewCachePolicy::default()),
        Err(error) => Err(error),
    }
}

pub(crate) fn read_policy(path: &Path) -> io::Result<PreviewCachePolicy> {
    let policy = decode_policy(path)?;
    policy.resolved_config()?;
    Ok(policy)
}

fn read_config(path: &Path) -> io::Result<TimelineRenderCacheConfig> {
    decode_policy(path)?.resolved_config()
}

fn write_policy(path: &Path, policy: &PreviewCachePolicy) -> io::Result<TimelineRenderCacheConfig> {
    let config = policy.resolved_config()?;
    let bytes = serde_json::to_vec_pretty(policy)?;
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "missing cache settings directory",
        )
    })?;
    std::fs::create_dir_all(parent)?;
    mondrian_storage::write_durable_file_atomically(path, &bytes).map_err(io::Error::other)?;
    Ok(config)
}

pub(crate) fn update_policy(
    path: &Path,
    change: PreviewCachePolicyChange,
) -> io::Result<PreviewCachePolicy> {
    let mut policy = match change {
        PreviewCachePolicyChange::Reset => PreviewCachePolicy::default(),
        _ => read_policy(path)?,
    };
    match change {
        PreviewCachePolicyChange::Directory(directory) => policy.directory = directory,
        PreviewCachePolicyChange::CapacityGiB(capacity) => policy.capacity_gib = capacity,
        PreviewCachePolicyChange::ReserveGiB(reserve) => policy.reserve_gib = reserve,
        PreviewCachePolicyChange::Reset => {}
    }
    write_policy(path, &policy)?;
    Ok(policy)
}

pub(super) fn load() -> io::Result<TimelineRenderCacheConfig> {
    match policy_path() {
        Some(path) => read_config(&path),
        None => PreviewCachePolicy::default().resolve(platform_root),
    }
}

/// Offline management for the same versioned preview store used by the editor.
/// Call before editor startup. A root change never moves or erases the old cache.
pub fn manage_preview_cache(arguments: &[OsString]) -> io::Result<String> {
    let path = policy_path();
    match arguments {
        [op] if op == "status" || op == "clear" => {
            let config = load()?;
            let (action, usage) = if op == "clear" {
                ("removed", TimelineRenderCacheUsage::clear(&config.root)?)
            } else {
                ("resident", TimelineRenderCacheUsage::inspect(&config.root)?)
            };
            Ok(format!(
                "root={} capacity_gib={} reserve_gib={} {action}_entries={} {action}_bytes={}",
                config.root.display(),
                config.max_disk_bytes / GIB,
                config.min_free_bytes / GIB,
                usage.entries,
                usage.bytes
            ))
        }
        _ => {
            let path = path
                .ok_or_else(|| io::Error::other("no absolute preferences directory available"))?;
            let config = configure(&path, arguments)?;
            Ok(format!(
                "saved root={} capacity_gib={} reserve_gib={}",
                config.root.display(),
                config.max_disk_bytes / GIB,
                config.min_free_bytes / GIB
            ))
        }
    }
}

fn configure(path: &Path, arguments: &[OsString]) -> io::Result<TimelineRenderCacheConfig> {
    let usage = || {
        io::Error::new(io::ErrorKind::InvalidInput,
        "expected --preview-cache status | clear | reset | configure <absolute-directory|default> <capacity-GiB> <reserve-GiB>")
    };
    let parse = |s: &OsString| s.to_str().and_then(|n| n.parse::<u64>().ok()).ok_or_else(usage);
    let policy = match arguments {
        [op] if op == "reset" => PreviewCachePolicy::default(),
        [op, dir, capacity, reserve] if op == "configure" => PreviewCachePolicy {
            directory: (dir != "default").then(|| PathBuf::from(dir)),
            capacity_gib: parse(capacity)?,
            reserve_gib: parse(reserve)?,
        },
        _ => return Err(usage()),
    };
    write_policy(path, &policy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_relative_root_and_overflow_even_with_a_valid_platform_root() {
        let temp = tempfile::tempdir().unwrap();
        for policy in [
            PreviewCachePolicy {
                directory: Some("relative".into()),
                ..PreviewCachePolicy::default()
            },
            PreviewCachePolicy { capacity_gib: 0, ..PreviewCachePolicy::default() },
            PreviewCachePolicy {
                capacity_gib: u64::MAX,
                ..PreviewCachePolicy::default()
            },
            PreviewCachePolicy {
                reserve_gib: u64::MAX,
                ..PreviewCachePolicy::default()
            },
        ] {
            assert!(policy.resolve(|| Some(temp.path().to_owned())).is_err());
        }
        assert!(PreviewCachePolicy::default().resolve(|| None).is_err());
    }

    #[test]
    fn individual_ui_changes_share_the_cli_policy_and_reset_a_malformed_file() {
        let temp = tempfile::tempdir().unwrap();
        let path = policy_path_in(temp.path()).unwrap();
        let root = temp.path().join("custom");
        let configured = update_policy(
            &path,
            PreviewCachePolicyChange::Directory(Some(root.clone())),
        )
        .unwrap();
        let capacity = configured.capacity_gib + 1;
        let configured =
            update_policy(&path, PreviewCachePolicyChange::CapacityGiB(capacity)).unwrap();
        assert_eq!(configured.directory, Some(root.clone()));
        assert_eq!(configured.capacity_gib, capacity);
        assert!(update_policy(&path, PreviewCachePolicyChange::ReserveGiB(MAX_GIB + 1)).is_err());
        assert_eq!(read_policy(&path).unwrap(), configured);
        assert_eq!(read_config(&path).unwrap().root, root);
        std::fs::write(&path, b"{").unwrap();
        assert!(update_policy(&path, PreviewCachePolicyChange::CapacityGiB(capacity)).is_err());
        assert_eq!(
            update_policy(&path, PreviewCachePolicyChange::Reset).unwrap(),
            PreviewCachePolicy::default()
        );
    }

    #[test]
    fn configuration_roundtrips_and_invalid_updates_preserve_the_previous_choice() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings/cache.json");
        let root = temp.path().join("custom cache");
        let mut arguments = [
            OsString::from("configure"),
            root.clone().into_os_string(),
            "7".into(),
            "3".into(),
        ];
        let config = configure(&path, &arguments).unwrap();
        assert_eq!(config.root, root);
        assert_eq!(config.max_disk_bytes, 7 * GIB);
        assert_eq!(config.min_free_bytes, 3 * GIB);
        arguments[2] = "-1".into();
        assert!(configure(&path, &arguments).is_err());
        assert_eq!(read_config(&path).unwrap(), config);
        assert!(!root.exists());
        std::fs::write(&path, b"{").unwrap();
        assert!(read_config(&path).is_err());
    }
}
