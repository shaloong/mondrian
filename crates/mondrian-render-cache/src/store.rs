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
    namespace_root: PathBuf,
    max_disk_bytes: u64,
    max_artifact_bytes: u64,
    entries: LruCache<TimelineRenderCacheIdentity, StoreEntry>,
    resident_bytes: u64,
    pub(crate) evicted_entries: u64,
    pub(crate) evicted_bytes: u64,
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
        let mut store = Self {
            namespace_root,
            max_disk_bytes,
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
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => metadata,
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
        let bytes = encode_artifact(frame, self.max_artifact_bytes)?;
        let artifact_bytes = u64::try_from(bytes.len())
            .map_err(|_| crate::TimelineRenderCacheArtifactError::ExtentOverflow)?;
        let path = self.artifact_path(frame.identity());
        let parent = path.parent().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "cache artifact path has no parent",
            )
        })?;
        fs::create_dir_all(parent)?;
        write_durable_file_atomically(&path, &bytes)?;
        self.touch(frame.identity(), path, artifact_bytes);
        self.evict_to_budget(Some(frame.identity()));
        Ok(StorePublication { artifact_bytes })
    }

    pub(crate) fn resident_entries(&self) -> u64 {
        self.entries.len() as u64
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
        // Try each candidate at most once. A locked file still consumes its bytes
        // but must not prevent eviction of the next oldest artifact.
        for _ in 0..self.entries.len() {
            if self.resident_bytes <= self.max_disk_bytes {
                break;
            }
            let Some((identity, entry)) = self.entries.pop_lru() else {
                break;
            };
            if Some(identity) == protected {
                self.entries.put(identity, entry);
                break;
            }
            match fs::remove_file(&entry.path) {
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
        for first in shard_directories(&self.namespace_root)? {
            for second in shard_directories(&first)? {
                for entry in fs::read_dir(second)? {
                    let entry = entry?;
                    let path = entry.path();
                    let Some(identity) = identity_from_artifact_path(&path) else {
                        continue;
                    };
                    let metadata = match entry.metadata() {
                        Ok(metadata) if metadata.is_file() => metadata,
                        Ok(_) => continue,
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                        Err(error) => return Err(error.into()),
                    };
                    if metadata.len() > self.max_artifact_bytes && fs::remove_file(&path).is_ok() {
                        continue;
                    }
                    let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                    files.push((modified, path, identity, metadata.len()));
                }
            }
        }
        // Snapshot metadata once. Sorting must not issue filesystem calls or
        // observe different timestamps for the same file across comparisons.
        files.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (_, path, identity, bytes) in files {
            self.touch(identity, path, bytes);
        }
        Ok(())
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
        let mut store = TimelineRenderCacheStore::open(temp.path(), 300, 16_384).expect("store");
        let first = frame(1, 0.1);
        let second = frame(2, 0.2);
        store.publish(&first).expect("first");
        store.publish(&second).expect("second");
        assert!(store.resident_bytes() <= 300 || store.resident_entries() == 1);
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
