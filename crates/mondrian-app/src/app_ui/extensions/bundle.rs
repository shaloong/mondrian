//! Signed native payloads. ZIP32 is bounded before the metadata parser
//! allocates, then the complete declared tree is checked before admission.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{btree_map::Entry, BTreeMap},
    fs::{self, File, OpenOptions},
    io::{BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

pub(super) const PAYLOAD: &str = "payload";
pub(super) const ARCHIVE: &str = "bundle.zip";
pub(super) const WORKER: &str = if cfg!(windows) {
    "worker.exe"
} else {
    "worker"
};
const MAX_FILES: usize = 4096;
const MAX_PATHS: usize = 8192;
const MAX_EXPANDED: u64 = 1024 * 1024 * 1024;
const MAX_CENTRAL: u64 = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Spec {
    pub files: usize,
    pub expanded_bytes: u64,
}

impl Spec {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            (1..=MAX_FILES).contains(&self.files)
                && (1..=MAX_EXPANDED).contains(&self.expanded_bytes),
            "invalid native bundle cost"
        );
        Ok(())
    }
}

fn cancelled(stop: Option<&AtomicBool>) -> Result<()> {
    ensure!(
        !stop.is_some_and(|flag| flag.load(Ordering::Acquire)),
        "native bundle cancelled"
    );
    Ok(())
}

// Only a conventional single-disk, no-comment ZIP32 archive is admitted.
// Reject oversized/tricky directory tables before constructing ZipArchive.
fn open_zip(archive: &mut File) -> Result<zip::ZipArchive<BufReader<&mut File>>> {
    let len = archive.metadata()?.len();
    ensure!(len >= 22, "truncated native bundle");
    let mut trailer = [0u8; 42];
    let count = usize::try_from(len.min(42))?;
    archive.seek(SeekFrom::End(-(count as i64)))?;
    archive.read_exact(&mut trailer[42 - count..])?;
    let end = &trailer[20..];
    let word = |i: usize| u16::from_le_bytes(end[i..i + 2].try_into().unwrap());
    let dword = |i: usize| u32::from_le_bytes(end[i..i + 4].try_into().unwrap()) as u64;
    let entries = usize::from(word(10));
    let central_bytes = dword(12);
    let central_offset = dword(16);
    ensure!(
        &end[..4] == b"PK\x05\x06"
            && &trailer[..4] != b"PK\x06\x07"
            && word(4) == 0
            && word(6) == 0
            && word(8) == word(10)
            && word(20) == 0
            && (1..=MAX_PATHS).contains(&entries)
            && central_bytes <= MAX_CENTRAL
            && central_offset.checked_add(central_bytes) == Some(len - 22),
        "invalid or oversized ZIP32 directory"
    );
    archive.seek(SeekFrom::Start(0))?;
    let mut zip = zip::ZipArchive::with_config(
        zip::read::Config { archive_offset: zip::read::ArchiveOffset::Known(0) },
        BufReader::new(archive),
    )?;
    ensure!(
        zip.len() == entries && !zip.has_duplicate_names(),
        "duplicate native bundle entry"
    );
    zip.validate_header_consistency()?;
    Ok(zip)
}

// All implicit directories are tracked with their original spelling. Case
// aliases and file/directory collisions otherwise differ across platforms.
fn register(
    paths: &mut BTreeMap<String, (String, bool)>,
    name: &str,
    directory: bool,
) -> Result<()> {
    let mut prefix = String::new();
    let mut parts = name.split('/').peekable();
    let mut depth = 0;
    while let Some(part) = parts.next() {
        depth += 1;
        ensure!(depth <= 32, "native bundle path too deep");
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(part);
        let is_dir = directory || parts.peek().is_some();
        match paths.entry(prefix.to_ascii_lowercase()) {
            Entry::Vacant(entry) => {
                entry.insert((prefix.clone(), is_dir));
            }
            Entry::Occupied(entry) => {
                let (old, kind) = entry.get();
                ensure!(
                    old == &prefix && *kind == is_dir,
                    "inconsistent native bundle path"
                );
            }
        }
        ensure!(paths.len() <= MAX_PATHS, "too many native bundle paths");
    }
    Ok(())
}

pub(super) fn check_or_extract(
    archive: &mut File,
    spec: &Spec,
    output: Option<&Path>,
    stop: Option<&AtomicBool>,
) -> Result<()> {
    spec.validate()?;
    cancelled(stop)?;
    let mut zip = open_zip(archive)?;
    let mut paths = BTreeMap::new();
    let mut files = 0;
    let mut total = 0u64;
    let mut buffer = vec![0; 256 * 1024];
    if let Some(root) = output {
        fs::create_dir(root)?;
    }
    for index in 0..zip.len() {
        cancelled(stop)?;
        let mut entry = zip.by_index(index)?;
        let directory = entry.is_dir();
        ensure!(
            !entry.is_symlink()
                && entry.unix_mode().is_none_or(|mode| {
                    let kind = mode & 0o170000;
                    kind == 0 || kind == if directory { 0o040000 } else { 0o100000 }
                })
                && matches!(
                    entry.compression(),
                    zip::CompressionMethod::Stored | zip::CompressionMethod::Deflated
                ),
            "unsupported native bundle entry"
        );
        let raw = entry.name()?;
        let name = if directory {
            raw.strip_suffix('/').context("invalid bundle directory")?
        } else {
            raw.as_ref()
        };
        let relative = checked_name(name)?;
        register(&mut paths, name, directory)?;
        if directory {
            ensure!(entry.size() == 0, "nonempty bundle directory");
            if let Some(root) = output {
                fs::create_dir_all(root.join(relative))?;
            }
            continue;
        }
        files += 1;
        let size = entry.size();
        total = total.checked_add(size).context("native bundle size overflow")?;
        ensure!(
            files <= spec.files && total <= spec.expanded_bytes,
            "native bundle exceeds declared cost"
        );
        let mut target = if let Some(root) = output {
            let path = root.join(&relative);
            fs::create_dir_all(path.parent().context("invalid bundle parent")?)?;
            Some(OpenOptions::new().create_new(true).write(true).open(path)?)
        } else {
            None
        };
        let mut remaining = size;
        loop {
            cancelled(stop)?;
            let n = entry.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            remaining =
                remaining.checked_sub(n as u64).context("native bundle entry exceeds size")?;
            if let Some(file) = &mut target {
                file.write_all(&buffer[..n])?;
            }
        }
        ensure!(remaining == 0, "truncated native bundle entry");
    }
    ensure!(
        files == spec.files
            && total == spec.expanded_bytes
            && paths.get(WORKER).is_some_and(|(name, dir)| name == WORKER && !dir),
        "native bundle entry or declared cost differs"
    );
    if let Some(root) = output {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(root.join(WORKER), fs::Permissions::from_mode(0o500))?;
        }
        #[cfg(not(unix))]
        let _ = root;
    }
    Ok(())
}

// The caller owns a generated instance and its lifecycle lock. Validate the
// entire payload without following links before removing any part of it.
pub(super) fn remove_payload(root: &Path) -> Result<()> {
    let mut pending = vec![root.to_owned()];
    let mut entries = Vec::new();
    while let Some(path) = pending.pop() {
        let metadata = fs::symlink_metadata(&path)?;
        #[cfg(windows)]
        let link = {
            use std::os::windows::fs::MetadataExt;
            metadata.file_attributes() & 0x400 != 0
        };
        #[cfg(not(windows))]
        let link = metadata.file_type().is_symlink();
        ensure!(
            !link && (metadata.is_dir() || metadata.is_file()),
            "invalid private payload object"
        );
        if metadata.is_dir() {
            for entry in fs::read_dir(&path)? {
                ensure!(
                    entries.len() + pending.len() < MAX_PATHS + 1,
                    "invalid private payload size"
                );
                pending.push(entry?.path());
            }
        }
        entries.push((path, metadata.is_dir()));
        ensure!(
            entries.len() + pending.len() <= MAX_PATHS + 1,
            "invalid private payload size"
        );
    }
    for (path, directory) in entries.into_iter().rev() {
        if directory {
            fs::remove_dir(path)?;
        } else {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

pub(super) fn checked_name(name: &str) -> Result<PathBuf> {
    ensure!(
        !name.is_empty() && name.len() <= 512 && name.is_ascii(),
        "invalid runtime archive path"
    );
    let mut path = PathBuf::new();
    for part in name.split('/') {
        ensure!(
            !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
                && !part.ends_with('.'),
            "invalid runtime archive path"
        );
        // DOS devices remain reserved even when an extension is supplied.
        let stem = part.split('.').next().unwrap().to_ascii_uppercase();
        let numbered = stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit();
        ensure!(
            !numbered && !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL"),
            "reserved runtime archive path"
        );
        path.push(part);
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::write::SimpleFileOptions;

    fn archive(entries: &[(&str, &[u8])]) -> File {
        let mut writer = zip::ZipWriter::new(tempfile::tempfile().unwrap());
        for (name, bytes) in entries {
            writer.start_file(*name, SimpleFileOptions::default()).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap()
    }

    #[test]
    fn private_bundle_requires_exact_cost_and_portable_tree() {
        let temp = tempfile::tempdir().unwrap();
        let mut valid = archive(&[(WORKER, b"exe"), ("lib/data", b"read")]);
        let spec = Spec { files: 2, expanded_bytes: 7 };
        let output = temp.path().join("payload");
        check_or_extract(&mut valid, &spec, Some(&output), None).unwrap();
        assert_eq!(fs::read(output.join(WORKER)).unwrap(), b"exe");
        assert_eq!(fs::read(output.join("lib/data")).unwrap(), b"read");
        for incorrect in [
            Spec { files: 1, expanded_bytes: 7 },
            Spec { files: 2, expanded_bytes: 6 },
            Spec { files: 2, expanded_bytes: 8 },
        ] {
            assert!(check_or_extract(&mut valid, &incorrect, None, None).is_err());
        }
        let mut collision = archive(&[(WORKER, b"exe"), ("Lib/one", b"a"), ("lib/two", b"b")]);
        assert!(check_or_extract(
            &mut collision,
            &Spec { files: 3, expanded_bytes: 5 },
            None,
            None
        )
        .is_err());
        let mut path = archive(&[(WORKER, b"exe"), ("../outside", b"bad")]);
        let outside = temp.path().join("outside");
        assert!(check_or_extract(
            &mut path,
            &Spec { files: 2, expanded_bytes: 6 },
            Some(&temp.path().join("bad")),
            None
        )
        .is_err());
        assert!(!outside.exists());
        remove_payload(&output).unwrap();
        assert!(!output.exists());
    }
}
