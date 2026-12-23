use crate::artifact::{decode_artifact, encode_artifact};
use crate::{TimelineRenderCacheFrame, TimelineRenderCacheIdentity};
use lru::LruCache;
use mondrian_core::WorkingColorSpace;
use mondrian_storage::{write_durable_file_atomically, FilePublicationFailure};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const CACHE_NAMESPACE: &str = "timeline-render-v3";
const ARTIFACT_EXTENSION: &str = "mrc";

#[derive(Debug, thiserror::Error)]
pub(crate) enum TimelineRenderCacheStoreError {
    #[error("Timeline render-cache root must be absolute: {0}")]
    RelativeRoot(PathBuf),
    #[error("Timeline render-cache filesystem operation failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("Timeline render-cache has insufficient space for {0} bytes")]
    InsufficientSpace(u64),
    #[error(transparent)]
    Artifact(#[from] crate::TimelineRenderCacheArtifactError),
    #[error("Timeline render-cache publication failed: {0}")]
    Publication(#[from] FilePublicationFailure),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoreLookupDisposition {
    Hit,
    Miss,
    CorruptRemoved,
}

pub(crate) struct StoreLookup {
    pub(crate) disposition: StoreLookupDisposition,
    pub(crate) frame: Option<TimelineRenderCacheFrame>,
    pub(crate) detail: Option<String>,
}

pub(crate) struct StorePublication {
    pub(crate) artifact_bytes: u64,
}

struct StoreEntry {
    path: PathBuf,
    bytes: u64,
}

pub(crate) struct TimelineRenderCacheStore {
    // A single index owns this namespace until the worker actually exits.
    _writer: fs::File,
    namespace_root: PathBuf,
    max_disk_bytes: u64,
    pub(crate) min_free_bytes: u64,
    max_artifact_bytes: u64,
    entries: LruCache<TimelineRenderCacheIdentity, StoreEntry>,
    resident_bytes: u64,
    pub(crate) evicted_entries: u64,
    pub(crate) evicted_bytes: u64,
}

/// A point-in-time count of owned compressed artifacts, excluding foreign files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimelineRenderCacheUsage {
    /// Number of recognized artifacts.
    pub entries: u64,
    /// Total file lengths, excluding filesystem overhead.
    pub bytes: u64,
}

impl TimelineRenderCacheUsage {
    /// Inspect an offline cache without creating directories or enforcing budgets.
    pub fn inspect(root: &Path) -> std::io::Result<Self> {
        Self::visit(root, false)
    }

    /// Delete recognized artifacts only. Reports the first failure, including
    /// partial cleanup, instead of claiming the cache is empty.
    pub fn clear(root: &Path) -> std::io::Result<Self> {
        Self::visit(root, true)
    }

    fn visit(root: &Path, clear: bool) -> std::io::Result<Self> {
        if !root.is_absolute() {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        let namespace = root.join(CACHE_NAMESPACE);
        let mut usage = Self { entries: 0, bytes: 0 };
        match require_directory(&namespace) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(usage),
            result => result?,
        }
        let _writer = clear.then(|| lock_namespace(&namespace)).transpose()?;
        visit_artifacts(&namespace, |path, _, metadata| {
            if clear {
                fs::remove_file(&path)?;
            }
            usage.entries += 1;
            usage.bytes = usage.bytes.saturating_add(metadata.len());
            Ok(())
        })?;
        Ok(usage)
    }
}

impl TimelineRenderCacheStore {
    pub(crate) fn open(
        root: &Path,
        max_disk_bytes: u64,
        max_artifact_bytes: u64,
    ) -> Result<Self, TimelineRenderCacheStoreError> {
        if !root.is_absolute() {
            return Err(TimelineRenderCacheStoreError::RelativeRoot(
                root.to_path_buf(),
            ));
        }
        let namespace_root = root.join(CACHE_NAMESPACE);
        fs::create_dir_all(&namespace_root)?;
        require_directory(&namespace_root)?;
        let mut store = Self {
            _writer: lock_namespace(&namespace_root)?,
            namespace_root,
            max_disk_bytes,
            min_free_bytes: 0,
            max_artifact_bytes,
            // Capacity is measured in compressed bytes, not frame count.
            entries: LruCache::unbounded(),
            resident_bytes: 0,
            evicted_entries: 0,
            evicted_bytes: 0,
        };
        store.scan_existing()?;
        store.evict_to_budget(None);
        Ok(store)
    }

    pub(crate) fn lookup(
        &mut self,
        identity: TimelineRenderCacheIdentity,
        color_space: WorkingColorSpace,
    ) -> Result<StoreLookup, TimelineRenderCacheStoreError> {
        let path = self.artifact_path(identity);
        let metadata =
            match self.check_shards(&path, false).and_then(|()| fs::symlink_metadata(&path)) {
                Ok(metadata) if regular_file(&metadata) => metadata,
                Ok(_) => {
                    self.remove_index_entry(identity);
                    return Ok(StoreLookup {
                        disposition: StoreLookupDisposition::Miss,
                        frame: None,
                        detail: Some("cache identity path is not a regular file".to_owned()),
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    self.remove_index_entry(identity);
                    return Ok(StoreLookup {
                        disposition: StoreLookupDisposition::Miss,
                        frame: None,
                        detail: None,
                    });
                }
                Err(error) => return Err(error.into()),
            };
        if metadata.len() > self.max_artifact_bytes {
            return Ok(self.remove_corrupt(
                identity,
                &path,
                format!(
                    "artifact has {} bytes; limit is {}",
                    metadata.len(),
                    self.max_artifact_bytes
                ),
            ));
        }
        // The artifact can change between stat and open. Read one extra byte so
        // decoding can reject growth without reading an unbounded replacement.
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        fs::File::open(&path)?
            .take(self.max_artifact_bytes.saturating_add(1))
            .read_to_end(&mut bytes)?;
        match decode_artifact(identity, color_space, &bytes, self.max_artifact_bytes) {
            Ok(frame) => {
                self.touch(identity, path, bytes.len() as u64);
                self.evict_to_budget(Some(identity));
                Ok(StoreLookup {
                    disposition: StoreLookupDisposition::Hit,
                    frame: Some(frame),
                    detail: None,
                })
            }
            Err(error) => Ok(self.remove_corrupt(identity, &path, error.to_string())),
        }
    }

    pub(crate) fn publish(
        &mut self,
        frame: &TimelineRenderCacheFrame,
    ) -> Result<StorePublication, TimelineRenderCacheStoreError> {
        // Avoid compression work altogether when the volume is already full.
        if self.min_free_bytes > 0
            && mondrian_storage::available_disk_bytes(&self.namespace_root)? <= self.min_free_bytes
        {
            return Err(TimelineRenderCacheStoreError::InsufficientSpace(1));
        }
        let bytes = encode_artifact(frame, self.max_artifact_bytes)?;
        let artifact_bytes = u64::try_from(bytes.len())
            .map_err(|_| crate::TimelineRenderCacheArtifactError::ExtentOverflow)?;
        let path = self.artifact_path(frame.identity());
        self.check_shards(&path, true)?;
        // A replacement needs the *entire* sibling before the old file can
        // be unlinked. Only its final logical charge can be discounted.
        let previous = self.entries.peek(&frame.identity()).map_or(0, |e| e.bytes);
        let target = self
            .max_disk_bytes
            .checked_sub(artifact_bytes)
            .ok_or(TimelineRenderCacheStoreError::InsufficientSpace(
                artifact_bytes,
            ))?
            .saturating_add(previous);
        let reserve = self.min_free_bytes;
        let check_capacity = || -> Result<(), TimelineRenderCacheStoreError> {
            let available = mondrian_storage::available_disk_bytes(parent_of(&path)?)?;
            if available.saturating_sub(reserve) < artifact_bytes {
                return Err(TimelineRenderCacheStoreError::InsufficientSpace(
                    artifact_bytes,
                ));
            }
            Ok(())
        };
        check_capacity()?;
        if self.resident_bytes > target {
            self.evict_until(target, Some(frame.identity()));
            if self.resident_bytes > target {
                return Err(TimelineRenderCacheStoreError::InsufficientSpace(
                    artifact_bytes,
                ));
            }
            check_capacity()?;
        }
        write_durable_file_atomically(&path, &bytes)?;
        self.touch(frame.identity(), path, artifact_bytes);
        Ok(StorePublication { artifact_bytes })
    }

    pub(crate) fn resident_entries(&self) -> u64 {
        self.entries.len() as u64
    }

    /// Clear recognized artifacts while this worker owns the namespace lock.
    /// A partially failed clear retains accurate residency for every removed
    /// indexed artifact. A complete clear invalidates the whole local index.
    pub(crate) fn clear_owned_artifacts(&mut self) -> std::io::Result<TimelineRenderCacheUsage> {
        let mut usage = TimelineRenderCacheUsage { entries: 0, bytes: 0 };
        let namespace = self.namespace_root.clone();
        visit_artifacts(&namespace, |path, identity, metadata| {
            match fs::remove_file(&path) {
                Ok(()) => {
                    usage.entries += 1;
                    usage.bytes = usage.bytes.saturating_add(metadata.len());
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            self.remove_index_entry(identity);
            Ok(())
        })?;
        self.entries.clear();
        self.resident_bytes = 0;
        Ok(usage)
    }

    pub(crate) const fn resident_bytes(&self) -> u64 {
        self.resident_bytes
    }

    fn artifact_path(&self, identity: TimelineRenderCacheIdentity) -> PathBuf {
        let hex = identity.hex();
        self.namespace_root
            .join(&hex[0..2])
            .join(&hex[2..4])
            .join(format!("{hex}.{ARTIFACT_EXTENSION}"))
    }

    // Never follow an existing symlink or junction inside the cache. Create
    // missing shard levels individually, validating the parent before descent.
    fn check_shards(&self, path: &Path, create: bool) -> std::io::Result<()> {
        require_directory(&self.namespace_root)?;
        let second = parent_of(path)?;
        for dir in [parent_of(second)?, second] {
            match require_directory(dir) {
                Err(e) if create && e.kind() == std::io::ErrorKind::NotFound => {
                    match fs::create_dir(dir) {
                        Ok(()) => (),
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                            require_directory(dir)?
                        }
                        Err(e) => return Err(e),
                    }
                }
                result => result?,
            }
        }
        Ok(())
    }

    fn touch(&mut self, identity: TimelineRenderCacheIdentity, path: PathBuf, bytes: u64) {
        let previous = self.entries.put(identity, StoreEntry { path, bytes });
        if let Some(previous) = previous {
            self.resident_bytes = self.resident_bytes.saturating_sub(previous.bytes);
        }
        self.resident_bytes = self.resident_bytes.saturating_add(bytes);
    }

    fn remove_corrupt(
        &mut self,
        identity: TimelineRenderCacheIdentity,
        path: &Path,
        detail: String,
    ) -> StoreLookup {
        let disposition = match fs::remove_file(path) {
            Ok(()) => StoreLookupDisposition::CorruptRemoved,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                StoreLookupDisposition::Miss
            }
            Err(error) => {
                return StoreLookup {
                    disposition: StoreLookupDisposition::Miss,
                    frame: None,
                    detail: Some(format!(
                        "{detail}; corrupt artifact removal failed: {error}"
                    )),
                }
            }
        };
        self.remove_index_entry(identity);
        StoreLookup { disposition, frame: None, detail: Some(detail) }
    }

    fn remove_index_entry(&mut self, identity: TimelineRenderCacheIdentity) {
        if let Some(entry) = self.entries.pop(&identity) {
            self.resident_bytes = self.resident_bytes.saturating_sub(entry.bytes);
        }
    }

    fn evict_to_budget(&mut self, protected: Option<TimelineRenderCacheIdentity>) {
        self.evict_until(self.max_disk_bytes, protected);
    }

    fn evict_until(&mut self, target: u64, protected: Option<TimelineRenderCacheIdentity>) {
        // Try each candidate at most once. A locked file still consumes its bytes
        // but must not prevent eviction of the next oldest artifact.
        for _ in 0..self.entries.len() {
            if self.resident_bytes <= target {
                break;
            }
            let Some((identity, entry)) = self.entries.pop_lru() else {
                break;
            };
            if Some(identity) == protected {
                self.entries.put(identity, entry);
                continue;
            }
            match self.check_shards(&entry.path, false).and_then(|()| {
                if !regular_file(&fs::symlink_metadata(&entry.path)?) {
                    return Err(std::io::Error::other("cache entry is not a regular file"));
                }
                fs::remove_file(&entry.path)
            }) {
                Ok(()) => {
                    self.resident_bytes = self.resident_bytes.saturating_sub(entry.bytes);
                    self.evicted_entries = self.evicted_entries.saturating_add(1);
                    self.evicted_bytes = self.evicted_bytes.saturating_add(entry.bytes);
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    self.resident_bytes = self.resident_bytes.saturating_sub(entry.bytes);
                }
                Err(error) => {
                    tracing::warn!(
                        path = %entry.path.display(),
                        %error,
                        "failed to evict Timeline render-cache artifact"
                    );
                    self.entries.put(identity, entry);
                }
            }
        }
    }

    fn scan_existing(&mut self) -> Result<(), TimelineRenderCacheStoreError> {
        let mut files = Vec::new();
        visit_artifacts(&self.namespace_root, |path, identity, metadata| {
            if metadata.len() > self.max_artifact_bytes && fs::remove_file(&path).is_ok() {
                return Ok(());
            }
            let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            files.push((modified, path, identity, metadata.len()));
            Ok(())
        })?;
        // Snapshot metadata once. Sorting must not issue filesystem calls or
        // observe different timestamps for the same file across comparisons.
        files.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (_, path, identity, bytes) in files {
            self.touch(identity, path, bytes);
        }
        Ok(())
    }
}

// Never unlink this sentinel. An open handle to a replaced sentinel would
// no longer serialize a running editor and an offline clear.
fn lock_namespace(namespace: &Path) -> std::io::Result<fs::File> {
    let path = namespace.join(".writer.lock");
    match fs::symlink_metadata(&path) {
        Ok(metadata) if regular_file(&metadata) => (),
        Ok(_) => return Err(std::io::Error::other("invalid cache lock file")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    file.try_lock().map_err(|error| match error {
        fs::TryLockError::WouldBlock => {
            std::io::Error::new(std::io::ErrorKind::WouldBlock, "preview cache is in use")
        }
        fs::TryLockError::Error(error) => error,
    })?;
    Ok(file)
}

fn visit_artifacts(
    namespace: &Path,
    mut visit: impl FnMut(PathBuf, TimelineRenderCacheIdentity, fs::Metadata) -> std::io::Result<()>,
) -> std::io::Result<()> {
    for first in shard_directories(namespace)? {
        for second in shard_directories(&first)? {
            for entry in fs::read_dir(second)? {
                let entry = entry?;
                let path = entry.path();
                let Some(identity) = identity_from_artifact_path(&path) else {
                    continue;
                };
                match entry.metadata() {
                    Ok(metadata) if regular_file(&metadata) => visit(path, identity, metadata)?,
                    Ok(_) => (),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                    Err(error) => return Err(error),
                }
            }
        }
    }
    Ok(())
}

fn parent_of(path: &Path) -> std::io::Result<&Path> {
    path.parent().ok_or_else(|| std::io::Error::other("missing cache shard parent"))
}

fn redirected(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    metadata.is_symlink()
}

fn regular_file(metadata: &fs::Metadata) -> bool {
    metadata.is_file() && !redirected(metadata)
}

fn require_directory(path: &Path) -> std::io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_dir() && !redirected(&metadata) {
        Ok(())
    } else {
        Err(std::io::Error::other("expected direct cache directory"))
    }
}

fn shard_directories(root: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut dirs = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_name().to_str().is_some_and(|name| {
            name.len() == 2
                && name.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        }) && entry.file_type()?.is_dir()
            && !redirected(&entry.metadata()?)
        {
            dirs.push(entry.path());
        }
    }
    Ok(dirs)
}

fn identity_from_artifact_path(path: &Path) -> Option<TimelineRenderCacheIdentity> {
    if path.extension()?.to_str()? != ARTIFACT_EXTENSION {
        return None;
    }
    let stem = path.file_stem()?.to_str()?;
    let digest = mondrian_core::parse_sha256_hex(stem)?;
    let parent = path.parent()?;
    if stem.bytes().any(|b| b.is_ascii_uppercase())
        || parent.file_name()? != &stem[2..4]
        || parent.parent()?.file_name()? != &stem[..2]
    {
        return None;
    }
    Some(TimelineRenderCacheIdentity::from_digest(digest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::WorkingRgbaF32Frame;

    fn frame(identity_byte: u8, value: f32) -> TimelineRenderCacheFrame {
        TimelineRenderCacheFrame::new(
            TimelineRenderCacheIdentity::from_digest([identity_byte; 32]),
            WorkingRgbaF32Frame {
                sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
                width: 8,
                height: 8,
                data: vec![[value; 4]; 64],
                color_space: WorkingColorSpace::LinearRec709,
                alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
            },
        )
        .expect("valid frame")
    }

    #[test]
    fn offline_management_leaves_non_artifacts_and_absent_namespaces_alone() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("cache");
        assert_eq!(TimelineRenderCacheUsage::inspect(&root).unwrap().entries, 0);
        assert!(!root.exists());
        let mut store = TimelineRenderCacheStore::open(&root, 1 << 20, 1 << 20).unwrap();
        let a = frame(1, 0.5);
        let bytes = store.publish(&a).unwrap().artifact_bytes;
        let path = store.artifact_path(a.identity());
        let foreign = path.with_file_name("other.mrc");
        fs::write(&foreign, b"keep").unwrap();
        assert_eq!(
            TimelineRenderCacheUsage::clear(&root).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert!(TimelineRenderCacheStore::open(&root, 1, 1).is_err());
        assert_eq!(
            TimelineRenderCacheUsage::inspect(&root).unwrap().bytes,
            bytes
        );
        drop(store);
        let usage = TimelineRenderCacheUsage { entries: 1, bytes };
        assert_eq!(TimelineRenderCacheUsage::inspect(&root).unwrap(), usage);
        assert!(path.exists());
        assert_eq!(TimelineRenderCacheUsage::clear(&root).unwrap(), usage);
        assert!(!path.exists());
        assert_eq!(fs::read(foreign).unwrap(), b"keep");
        assert_eq!(TimelineRenderCacheUsage::clear(&root).unwrap().entries, 0);
    }

    #[cfg(unix)]
    #[test]
    fn redirected_shards_are_never_traversed() {
        let temp = tempfile::tempdir().unwrap();
        let mut store = TimelineRenderCacheStore::open(temp.path(), 1 << 20, 1 << 20).unwrap();
        let a = frame(1, 0.5);
        let path = store.artifact_path(a.identity());
        let second = path.parent().unwrap();
        fs::create_dir_all(second).unwrap();
        let other = tempfile::tempdir().unwrap();
        fs::remove_dir(second).unwrap();
        std::os::unix::fs::symlink(other.path(), second).unwrap();
        fs::write(&path, b"keep").unwrap();
        assert!(store.publish(&a).is_err());
        assert!(store.lookup(a.identity(), WorkingColorSpace::LinearRec709).is_err());
        drop(store);
        assert_eq!(
            TimelineRenderCacheUsage::clear(temp.path()).unwrap().entries,
            0
        );
        assert_eq!(fs::read(path).unwrap(), b"keep");
    }

    #[test]
    fn admission_protects_old_files_on_reserve_and_counts_replacements_once() {
        let temp = tempfile::tempdir().unwrap();
        let mut store = TimelineRenderCacheStore::open(temp.path(), 1 << 20, 1 << 20).unwrap();
        let a = frame(1, 0.5);
        let b = frame(2, 0.5);
        store.max_disk_bytes = store.publish(&a).unwrap().artifact_bytes;
        store.publish(&a).unwrap();
        assert_eq!(store.resident_bytes(), store.max_disk_bytes);
        assert_eq!(store.evicted_entries, 0);
        store.min_free_bytes = u64::MAX;
        assert!(matches!(
            store.publish(&b),
            Err(TimelineRenderCacheStoreError::InsufficientSpace(_))
        ));
        assert!(!store.artifact_path(b.identity()).exists());
        assert!(store.artifact_path(a.identity()).exists());
        store.min_free_bytes = 0;
        let blocked = store.artifact_path(a.identity());
        fs::remove_file(&blocked).unwrap();
        fs::create_dir(&blocked).unwrap();
        assert!(matches!(
            store.publish(&b),
            Err(TimelineRenderCacheStoreError::InsufficientSpace(_))
        ));
        assert_eq!(store.resident_bytes(), store.max_disk_bytes);
        assert!(!store.artifact_path(b.identity()).exists());
    }

    #[test]
    fn publication_roundtrips_and_corruption_is_local() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut store =
            TimelineRenderCacheStore::open(temp.path(), 1_048_576, 1_048_576).expect("store");
        let frame = frame(1, 0.25);
        store.publish(&frame).expect("publish");
        let hit = store.lookup(frame.identity(), WorkingColorSpace::LinearRec709).expect("lookup");
        assert_eq!(hit.disposition, StoreLookupDisposition::Hit);
        let path = store.artifact_path(frame.identity());
        let mut bytes = fs::read(&path).expect("artifact");
        let last = bytes.len() - 1;
        bytes[last] ^= 0x55;
        fs::write(&path, bytes).expect("corrupt test artifact");
        let corrupt = store
            .lookup(frame.identity(), WorkingColorSpace::LinearRec709)
            .expect("lookup corruption");
        assert_eq!(corrupt.disposition, StoreLookupDisposition::CorruptRemoved);
        assert!(!path.exists());
    }

    #[test]
    fn disk_budget_evicts_oldest_identity_without_global_clear() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut store = TimelineRenderCacheStore::open(temp.path(), 16_384, 16_384).expect("store");
        let first = frame(1, 0.1);
        let second = frame(2, 0.2);
        let first_size = store.publish(&first).expect("first").artifact_bytes;
        let second_size = encode_artifact(&second, store.max_artifact_bytes).unwrap().len() as u64;
        store.max_disk_bytes = first_size.max(second_size);
        store.publish(&second).expect("second");
        assert_eq!(store.resident_bytes(), second_size);
        assert_eq!(store.resident_entries(), 1);
        assert!(!store.artifact_path(first.identity()).exists());
        let second_lookup = store
            .lookup(second.identity(), WorkingColorSpace::LinearRec709)
            .expect("second lookup");
        assert_eq!(second_lookup.disposition, StoreLookupDisposition::Hit);
    }

    #[test]
    fn reopening_never_adopts_or_removes_unowned_paths() {
        let temp = tempfile::tempdir().unwrap();
        let store = TimelineRenderCacheStore::open(temp.path(), 1, 1).unwrap();
        let dir = store.namespace_root.join("aa").join("aa");
        fs::create_dir_all(&dir).unwrap();
        let names = [
            format!("aé{}.mrc", "0".repeat(61)),
            format!("aaaa+f{}.mrc", "0".repeat(58)),
            format!("{}.mrc", "bb".repeat(32)),
            format!("aaaa{}.mrc", "CA".repeat(30)),
        ];
        for name in &names {
            fs::write(dir.join(name), b"foreign").unwrap();
        }
        drop(store);
        let reopened = TimelineRenderCacheStore::open(temp.path(), 1, 1).unwrap();
        assert_eq!(reopened.resident_entries(), 0);
        for name in names {
            assert_eq!(fs::read(dir.join(name)).unwrap(), b"foreign");
        }
    }

    #[test]
    fn a_hit_after_restart_keeps_one_charge_and_promotes_the_artifact() {
        let temp = tempfile::tempdir().unwrap();
        let mut store = TimelineRenderCacheStore::open(temp.path(), 1 << 20, 1 << 20).unwrap();
        let [a, b, c] = [1, 2, 3].map(|id| frame(id, 0.25));
        let size_a = store.publish(&a).unwrap().artifact_bytes;
        store.publish(&b).unwrap();
        let total = store.resident_bytes();
        drop(store);
        let mut store = TimelineRenderCacheStore::open(temp.path(), total, 1 << 20).unwrap();
        assert_eq!(
            store.lookup(a.identity(), WorkingColorSpace::LinearRec709).unwrap().disposition,
            StoreLookupDisposition::Hit
        );
        assert_eq!(store.resident_bytes(), total);
        store.max_disk_bytes =
            total + encode_artifact(&c, store.max_artifact_bytes).unwrap().len() as u64 - 1;
        let size_c = store.publish(&c).unwrap().artifact_bytes;
        assert_eq!(store.resident_bytes(), size_a + size_c);
        assert!(!store.artifact_path(b.identity()).exists());
        assert_eq!(store.evicted_entries, 1);
        assert_eq!(store.evicted_bytes, total - size_a);
    }

    #[test]
    fn an_unremovable_oldest_entry_does_not_block_eviction() {
        let temp = tempfile::tempdir().unwrap();
        let mut store = TimelineRenderCacheStore::open(temp.path(), 1 << 20, 1 << 20).unwrap();
        let [a, b, c] = [1, 2, 3].map(|id| frame(id, 0.25));
        let size_a = store.publish(&a).unwrap().artifact_bytes;
        store.publish(&b).unwrap();
        let size_c = store.publish(&c).unwrap().artifact_bytes;
        let path = store.artifact_path(a.identity());
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        store.max_disk_bytes = size_a + size_c;
        store.evict_to_budget(Some(c.identity()));
        assert_eq!(store.resident_bytes(), size_a + size_c);
        assert!(!store.artifact_path(b.identity()).exists());
        assert!(store.artifact_path(c.identity()).exists());
        assert_eq!(
            store.lookup(a.identity(), WorkingColorSpace::LinearRec709).unwrap().disposition,
            StoreLookupDisposition::Miss
        );
        assert_eq!(store.resident_bytes(), size_c);
    }
}
