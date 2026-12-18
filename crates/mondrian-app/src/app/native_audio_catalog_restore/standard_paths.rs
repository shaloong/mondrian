use crate::app::native_audio_plugin::{NativeAudioPluginFormat, NativeAudioPluginSelection};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::{env, fs};

use NativeAudioPluginFormat::{Clap, Vst3};

pub(super) fn roots() -> Vec<(NativeAudioPluginFormat, PathBuf)> {
    let mut roots = Vec::new();
    let mut add = |format, base: Option<PathBuf>, suffix: &str| {
        if let Some(base) = base {
            roots.push((format, base.join(suffix)));
        }
    };
    let directory =
        |name: &str| env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    let executable = env::current_exe().ok();
    let app = executable.as_deref().and_then(Path::parent);
    #[cfg(target_os = "windows")]
    {
        let user = directory("LOCALAPPDATA");
        let common = directory("COMMONPROGRAMFILES");
        add(Vst3, user.clone(), "Programs/Common/VST3");
        add(Vst3, common.clone(), "VST3");
        add(Vst3, app.map(Path::to_path_buf), "VST3");
        add(Clap, user, "Programs/Common/CLAP");
        add(Clap, common, "CLAP");
    }
    #[cfg(target_os = "linux")]
    {
        let user = directory("HOME");
        add(Vst3, user.clone(), ".vst3");
        for prefix in [
            "/usr/lib64",
            "/usr/lib",
            "/usr/local/lib64",
            "/usr/local/lib",
        ] {
            add(Vst3, Some(PathBuf::from(prefix)), "vst3");
        }
        add(Vst3, app.map(Path::to_path_buf), "vst3");
        add(Clap, user, ".clap");
        add(Clap, Some(PathBuf::from("/usr/lib")), "clap");
    }
    #[cfg(target_os = "macos")]
    {
        let user = directory("HOME");
        let contents = app
            .filter(|path| path.file_name().is_some_and(|name| name == "MacOS"))
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        add(Vst3, user.clone(), "Library/Audio/Plug-Ins/VST3");
        add(Vst3, Some(PathBuf::from("/Library")), "Audio/Plug-Ins/VST3");
        add(
            Vst3,
            Some(PathBuf::from("/Network/Library")),
            "Audio/Plug-Ins/VST3",
        );
        add(Vst3, contents, "VST3");
        add(Clap, user, "Library/Audio/Plug-Ins/CLAP");
        add(Clap, Some(PathBuf::from("/Library")), "Audio/Plug-Ins/CLAP");
    }
    if let Some(paths) = env::var_os("CLAP_PATH") {
        roots.extend(
            env::split_paths(&paths)
                .filter(|path| !path.as_os_str().is_empty())
                .map(|path| (Clap, path)),
        );
    }
    roots
}

fn plugin_format(path: &Path) -> Option<NativeAudioPluginFormat> {
    let ext = path.extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("vst3") {
        Some(Vst3)
    } else if ext.eq_ignore_ascii_case("clap") {
        Some(Clap)
    } else {
        None
    }
}

pub(super) fn visit(
    roots: Vec<(NativeAudioPluginFormat, PathBuf)>,
    canceled: impl Fn() -> bool,
    mut visit_plugin: impl FnMut(NativeAudioPluginSelection) -> bool,
) {
    let mut directories = HashSet::new();
    let mut plugins = HashSet::new();
    for (format, root) in roots {
        let mut pending = vec![root];
        while let Some(path) = pending.pop() {
            if canceled() {
                return;
            }
            let Ok(resolved) = path.canonicalize() else {
                continue;
            };
            if let Some(bundle_format) = plugin_format(&path).or_else(|| plugin_format(&resolved)) {
                if bundle_format == format
                    && plugins.insert((format, resolved.clone()))
                    && !visit_plugin(NativeAudioPluginSelection { format, path: resolved })
                {
                    return;
                }
                // The ABI's loader owns bundle internals.
                continue;
            }
            if !resolved.is_dir() || !directories.insert((format, resolved.clone())) {
                continue;
            }
            let directory = match fs::read_dir(&resolved) {
                Ok(directory) => directory,
                Err(error) => {
                    tracing::warn!(path = %resolved.display(), %error, "cannot read plugin search directory");
                    continue;
                }
            };
            let mut entries = Vec::new();
            for entry in directory {
                if canceled() {
                    return;
                }
                if let Ok(entry) = entry {
                    entries.push(entry.path());
                }
            }
            entries.sort_unstable_by(|left, right| right.cmp(left));
            pending.extend(entries);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_search_keeps_root_order_and_does_not_open_bundles() {
        let user = tempfile::tempdir().unwrap();
        let system = tempfile::tempdir().unwrap();
        let bundle = user.path().join("Vendor/Compressor.vst3");
        fs::create_dir_all(bundle.join("Contents")).unwrap();
        fs::write(bundle.join("Contents/Internal.vst3"), []).unwrap();
        let vst3 = system.path().join("Filter.vst3");
        let clap = system.path().join("Piano.clap");
        fs::write(&vst3, []).unwrap();
        fs::write(&clap, []).unwrap();
        fs::write(system.path().join("unrelated.dll"), []).unwrap();
        let mut found = Vec::new();
        visit(
            vec![
                (Vst3, user.path().to_path_buf()),
                (Vst3, system.path().to_path_buf()),
                (Vst3, user.path().to_path_buf()),
                (Clap, system.path().to_path_buf()),
            ],
            || false,
            |selection| {
                found.push(selection.path);
                true
            },
        );
        assert_eq!(
            found,
            [bundle, vst3, clap].map(|path| path.canonicalize().unwrap())
        );
    }

    #[cfg(unix)]
    #[test]
    fn links_to_bundles_are_discovered_and_directory_cycles_are_ignored() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let installed = tempfile::tempdir().unwrap();
        let bundle = installed.path().join("Gain.vst3");
        fs::create_dir(&bundle).unwrap();
        symlink(&bundle, root.path().join("Gain.vst3")).unwrap();
        symlink(&bundle, root.path().join("Gain-alias.vst3")).unwrap();
        symlink(root.path(), root.path().join("loop")).unwrap();
        let mut found = Vec::new();
        visit(
            vec![(Vst3, root.path().to_path_buf())],
            || false,
            |selection| {
                found.push(selection.path);
                true
            },
        );
        assert_eq!(found, [bundle.canonicalize().unwrap()]);
    }
}
