//! A directory lives for one preparation scope. Neither decoded frames nor
//! plans are cached here, so selecting another plane never reuses pixels.
use super::*;
use std::collections::HashMap;

#[derive(Debug)]
pub struct NativePlaneDirectory {
    source: NativePlaneSource,
    catalog: PlaneCatalog,
}

impl NativePlaneSource {
    pub fn catalog_bytes(&self) -> Result<usize, NativePlaneError> {
        if self.video_stream != 0 {
            return Err(NativePlaneError::Stream);
        }
        Ok(PlaneCatalog::measure(&self.path, self.revision)?)
    }
}

impl NativePlaneDirectory {
    pub(super) fn open(
        source: &NativePlaneSource,
        budget: usize,
    ) -> Result<Self, NativePlaneError> {
        if source.video_stream != 0 {
            return Err(NativePlaneError::Stream);
        }
        let catalog = PlaneCatalog::probe_with_budget(&source.path, source.revision, budget)?;
        Ok(Self { source: source.clone(), catalog })
    }

    pub fn plan(
        &self,
        kind: PlaneKind,
        list: Option<&MultiIdList>,
    ) -> Result<NativePlanePlan, NativePlaneError> {
        self.source.plan_from_catalog(self.catalog.clone(), kind, list)
    }
}

/// Shared by all planes in one frame closure or one preview worker turn.
/// R owns the host reservation. Plans retain the immutable media directory
/// through its Arc, and export charges it until the whole closure retires.
pub struct NativePlaneCatalogs<R> {
    entries: HashMap<NativePlaneSource, (NativePlaneDirectory, R)>,
    bytes: usize,
}

impl<R> Default for NativePlaneCatalogs<R> {
    fn default() -> Self {
        Self { entries: HashMap::new(), bytes: 0 }
    }
}

impl<R> NativePlaneCatalogs<R> {
    pub fn reserved_bytes(&self) -> usize {
        self.bytes
    }

    /// Admit (new bytes, cumulative bytes) before reading the payload.
    /// A stale source, refused grant or failed probe leaves no cache entry.
    pub fn acquire<E>(
        &mut self,
        source: &NativePlaneSource,
        reserve: impl FnOnce(usize, usize) -> Result<R, E>,
        error: impl Fn(NativePlaneError) -> E,
    ) -> Result<&NativePlaneDirectory, E> {
        use std::collections::hash_map::Entry;
        match self.entries.entry(source.clone()) {
            Entry::Occupied(entry) => {
                if MediaFileFingerprint::capture(&source.path) != source.revision {
                    return Err(error(PlaneError::SourceChanged.into()));
                }
                Ok(&entry.into_mut().0)
            }
            Entry::Vacant(entry) => {
                let bytes = source.catalog_bytes().map_err(&error)?;
                let total = self
                    .bytes
                    .checked_add(bytes)
                    .ok_or_else(|| error(NativePlaneError::WorkingSet))?;
                let lease = reserve(bytes, total)?;
                let directory = NativePlaneDirectory::open(source, bytes).map_err(error)?;
                self.bytes = total;
                Ok(&entry.insert((directory, lease)).0)
            }
        }
    }
}
