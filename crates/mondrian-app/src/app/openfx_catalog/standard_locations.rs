//! Machine-local OpenFX bundle search. Native admission remains in the catalog.
use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::{env, fs};

pub(super) fn roots() -> Vec<PathBuf> {
    let mut roots = env::var_os("OFX_PLUGIN_PATH")
        .as_deref()
        .map(split_environment_paths)
        .unwrap_or_default();
    #[cfg(target_os = "windows")]
    {
        if let Some(common) = env::var_os("CommonProgramFiles").filter(|p| !p.is_empty()) {
            roots.push(PathBuf::from(common).join("OFX").join("Plugins"));
        }
        roots.push(PathBuf::from(r"C:\Program Files\Common Files\OFX\Plugins"));
    }
    #[cfg(target_os = "macos")]
    roots.push(PathBuf::from("/Library/OFX/Plugins"));
    #[cfg(target_os = "linux")]
    roots.push(PathBuf::from("/usr/OFX/Plugins"));
    roots
}

fn split_environment_paths(paths: &OsStr) -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    let paths = {
        // OFX uses semicolons on macOS, unlike the Unix executable search path.
        use std::os::unix::ffi::OsStrExt;
        paths
            .as_bytes()
            .split(|byte| *byte == b';')
            .map(|part| PathBuf::from(OsStr::from_bytes(part)))
    };
    #[cfg(not(target_os = "macos"))]
    let paths = env::split_paths(paths);
    paths.filter(|path| !path.as_os_str().is_empty()).collect()
}

pub(super) fn visit_bundles(
    roots: Vec<PathBuf>,
    canceled: impl Fn() -> bool,
    mut visit: impl FnMut(&Path) -> bool,
) {
    let mut seen = HashSet::new();
    for root in roots {
        let mut pending = vec![root];
        while let Some(path) = pending.pop() {
            if canceled() {
                return;
            }
            if ignored(&path) {
                continue;
            }
            let Ok(path) = path.canonicalize() else {
                continue;
            };
            if ignored(&path) || !path.is_dir() || !seen.insert(path.clone()) {
                continue;
            }
            if path
                .file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| name.to_ascii_lowercase().ends_with(".ofx.bundle"))
            {
                if !visit(&path) {
                    return;
                }
                continue;
            }
            let Ok(directory) = fs::read_dir(path) else {
                continue;
            };
            let mut children = Vec::new();
            for entry in directory {
                if canceled() {
                    return;
                }
                if let Ok(entry) = entry {
                    children.push(entry.path());
                }
            }
            children.sort_unstable_by(|a, b| b.cmp(a));
            pending.extend(children);
        }
    }
}

fn ignored(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.as_encoded_bytes().first() == Some(&b'@'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visits_bundles_once_in_root_order_and_skips_disabled_and_nested_bundle_content() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let second = root.join("second");
        let first = root.join("first");
        let expected = [
            first.join("vendor/Basic.ofx.bundle"),
            second.join("Vendor.OFX.BUNDLE"),
        ];
        for bundle in &expected {
            fs::create_dir_all(bundle.join("Contents/internal.ofx.bundle")).unwrap();
        }
        fs::create_dir_all(first.join("@disabled/No.ofx.bundle")).unwrap();
        fs::create_dir_all(first.join("@Ignore.ofx.bundle")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&first, first.join("cycle")).unwrap();
        let mut found = Vec::new();
        visit_bundles(
            vec![first.clone(), second, first],
            || false,
            |bundle| {
                found.push(bundle.to_owned());
                true
            },
        );
        assert_eq!(found, expected.map(|path| path.canonicalize().unwrap()));
    }

    #[test]
    fn environment_ignores_empty_search_path_components() {
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let paths = OsStr::new(";first;;second;");
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let paths = OsStr::new(":first::second:");
        assert_eq!(
            split_environment_paths(paths),
            [PathBuf::from("first"), PathBuf::from("second")]
        );
    }
}
