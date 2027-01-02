//! Native, unassociated data planes from a single original flat EXR frame.
//!
//! The caller resolves the stream and frame first. Channel names are exact,
//! including dotted prefixes. No color, alpha, validity or unit conversions
//! are implied by a channel's name.

mod decode;
mod projection;
pub use projection::{PlaneProjection, PlaneViewChannel, PlaneViews};
mod header;
mod weighted;

pub use weighted::{IdLayer, IdSelection, IdSelector};

#[cfg(test)]
mod tests;

use std::{fs::File, path::Path, sync::Arc};

use exr::meta::{attribute::AttributeValue, MetaData};
use mondrian_core::MediaFileFingerprint;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PlaneError {
    #[error("native plane I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid native plane encoding: {0}")]
    Encoding(#[from] exr::error::Error),
    #[error("native plane file revision is stale or incomplete")]
    SourceChanged,
    #[error("unsupported native plane format: {0}")]
    Unsupported(&'static str),
    #[error("invalid native plane layout: {0}")]
    Invalid(&'static str),
    #[error("native plane exceeds resource limit: {0}")]
    Limit(&'static str),
    #[error("native plane selection is empty, invalid or contains duplicates")]
    Selection,
    #[error("native plane display window does not match the original video raster")]
    GridMismatch,
    #[error("native plane decode requires {required} bytes, budget is {available} bytes")]
    Budget { required: usize, available: usize },
    #[error("native plane decode cancelled")]
    Cancelled,
}

/// Absolute integer sample coordinates in the original image, y increasing downwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PlaneWindow {
    pub origin: [i32; 2],
    pub size: [u32; 2],
}

impl PlaneWindow {
    /// Return a row-major offset. Padding outside the data window has no sample.
    pub fn index(&self, position: [i32; 2]) -> Option<usize> {
        let x = i64::from(position[0]) - i64::from(self.origin[0]);
        let y = i64::from(position[1]) - i64::from(self.origin[1]);
        let x = u32::try_from(x).ok()?;
        let y = u32::try_from(y).ok()?;
        if x >= self.size[0] || y >= self.size[1] {
            return None;
        }
        usize::try_from(u64::from(y) * u64::from(self.size[0]) + u64::from(x)).ok()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlaneKind {
    F16,
    F32,
    U32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlaneChannel {
    pub part: usize,
    pub layer: Option<String>,
    pub name: String,
    pub kind: PlaneKind,
    pub data_window: PlaneWindow,
    pub display_window: PlaneWindow,
    pub pixel_aspect: f32,
}

impl PlaneChannel {
    /// Our primary decoder clips absolute data coordinates to a zero-origin
    /// raster of display-window size. A translated display window is ambiguous.
    pub fn validate_primary_grid(&self, size: [u32; 2]) -> Result<(), PlaneError> {
        if self.display_window.origin != [0, 0] || self.display_window.size != size {
            return Err(PlaneError::GridMismatch);
        }
        Ok(())
    }
}

/// Exactly one value per pixel in the channel's data window. Half samples are
/// widened. Floating-point invalid values and integer identity are preserved.
#[derive(Debug, PartialEq)]
pub enum PlaneSamples {
    Float(Vec<f32>),
    Uint(Vec<u32>),
}

#[derive(Debug)]
struct Catalog {
    revision: MediaFileFingerprint,
    metadata: MetaData,
    offset_tables_start: u64,
    reservation_bytes: usize,
    channels: Vec<PlaneChannel>,
}

/// Cheaply shared directory bound to a particular file revision. Probe reads
/// only the bounded header, not pixel data or the offset tables.
#[derive(Debug, Clone)]
pub struct PlaneCatalog(Arc<Catalog>);

impl PlaneCatalog {
    /// Measure the directory grant without allocating a catalog or a payload.
    pub fn measure(path: &Path, revision: MediaFileFingerprint) -> Result<usize, PlaneError> {
        let mut file = open_source(path, revision)?;
        let bytes = header::measure(&mut file)?;
        verify_source(path, &file, revision)?;
        Ok(bytes)
    }

    /// Directory and selection allowance shared by all plans from this catalog.
    pub fn reservation_bytes(&self) -> usize {
        self.0.reservation_bytes
    }

    pub fn probe(path: &Path, revision: MediaFileFingerprint) -> Result<Self, PlaneError> {
        Self::probe_with_budget(path, revision, usize::MAX)
    }

    pub fn probe_with_budget(
        path: &Path,
        revision: MediaFileFingerprint,
        budget: usize,
    ) -> Result<Self, PlaneError> {
        let mut file = open_source(path, revision)?;
        let catalog = header::read(&mut file, revision, budget)?;
        verify_source(path, &file, revision)?;
        Ok(Self(Arc::new(catalog)))
    }

    pub fn channels(&self) -> &[PlaneChannel] {
        &self.0.channels
    }

    pub fn revision(&self) -> MediaFileFingerprint {
        self.0.revision
    }

    /// Custom textual attributes, including embedded object manifests.
    /// Preserve the original bytes for the format-specific interpreter.
    pub fn text_attribute(&self, part: usize, name: &str) -> Option<&[u8]> {
        let attributes = &self.0.metadata.headers.get(part)?.own_attributes.other;
        attributes.iter().find_map(|(key, value)| match value {
            AttributeValue::Text(text) if key.bytes() == name.as_bytes() => Some(text.bytes()),
            _ => None,
        })
    }

    /// Peak additional working memory for decode, including returned planes.
    /// Excludes the already resident catalog.
    pub fn working_set_bytes(&self, indices: &[usize]) -> Result<usize, PlaneError> {
        decode::working_set_bytes(&self.0, indices)
    }

    /// Decode in request order, once per selected part. No partial results are
    /// published on cancellation, budget exhaustion or source replacement.
    pub fn decode(
        &self,
        path: &Path,
        indices: &[usize],
        budget_bytes: usize,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<Vec<PlaneSamples>, PlaneError> {
        let required = self.working_set_bytes(indices)?;
        if required > budget_bytes {
            return Err(PlaneError::Budget { required, available: budget_bytes });
        }
        if cancelled() {
            return Err(PlaneError::Cancelled);
        }
        let mut file = open_source(path, self.revision())?;
        let samples = decode::read(&mut file, &self.0, indices, &mut cancelled)?;
        verify_source(path, &file, self.revision())?;
        Ok(samples)
    }
}

fn open_source(path: &Path, revision: MediaFileFingerprint) -> Result<File, PlaneError> {
    if !revision.authorizes_reuse() {
        return Err(PlaneError::SourceChanged);
    }
    let file = File::open(path)?;
    if !file.metadata()?.is_file() || MediaFileFingerprint::capture_open_file(&file) != revision {
        return Err(PlaneError::SourceChanged);
    }
    Ok(file)
}

fn verify_source(
    path: &Path,
    file: &File,
    revision: MediaFileFingerprint,
) -> Result<(), PlaneError> {
    if MediaFileFingerprint::capture_open_file(file) != revision
        || MediaFileFingerprint::capture(path) != revision
    {
        return Err(PlaneError::SourceChanged);
    }
    Ok(())
}
