//! Metadata-bound ID ranks in flat lossless EXR files. Stream names are
//! discovered, never inferred from a color channel or an external filename.

mod layout;
mod manifest;
mod reduce;

#[cfg(test)]
mod tests;

use std::path::Path;

use super::{decode, open_source, verify_source, PlaneCatalog, PlaneError, PlaneWindow};

const MAX_RANKS: usize = 100;
const MAX_SELECTION: usize = 1024;

/// Explicit hashes are raw manifest values, before the file's float encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdSelector<'a> {
    Name(&'a str),
    Hash(u32),
}

impl IdSelector<'_> {
    pub fn from_hex(text: &str) -> Result<Self, PlaneError> {
        let digits = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")).unwrap_or(text);
        manifest::hex(digits).map(Self::Hash).ok_or(PlaneError::Selection)
    }
}

#[derive(Clone, Debug)]
pub struct IdLayer<'a> {
    catalog: &'a PlaneCatalog,
    name: &'a str,
    manifest: Option<&'a [u8]>,
}

/// Immutable selection bound to the catalog that supplied both the manifest
/// and the channel directory. No pixel-sized allocation precedes admission.
#[derive(Clone, Debug)]
pub struct IdSelection {
    catalog: PlaneCatalog,
    indices: Vec<usize>,
    bits: Vec<u32>,
    working_set_bytes: usize,
}

impl PlaneCatalog {
    /// Return declared streams in deterministic name order. Select a stream
    /// explicitly before resolving its channel ranks or parsing its manifest.
    pub fn id_layers(&self) -> Result<Vec<IdLayer<'_>>, PlaneError> {
        layout::layers(self)
    }
}

impl<'a> IdLayer<'a> {
    pub fn name(&self) -> &'a str {
        self.name
    }

    pub fn has_embedded_manifest(&self) -> bool {
        self.manifest.is_some()
    }

    pub fn resolve(&self, selectors: &[IdSelector<'_>]) -> Result<IdSelection, PlaneError> {
        if selectors.is_empty() || selectors.len() > MAX_SELECTION {
            return Err(PlaneError::Selection);
        }
        let indices = layout::channels(self.catalog, self.name)?;
        let bits = manifest::resolve(self.manifest, selectors)?;
        let [width, height] = self.catalog.channels()[indices[0]].data_window.size;
        let bytes = (width as usize)
            .checked_mul(height as usize)
            .and_then(|len| len.checked_mul(size_of::<f32>()))
            .ok_or(PlaneError::Limit("ID selection size"))?;
        let working_set_bytes = decode::block_working_set(&self.catalog.0, &indices, bytes)?;
        Ok(IdSelection {
            catalog: self.catalog.clone(),
            indices,
            bits,
            working_set_bytes,
        })
    }
}

impl IdSelection {
    /// Sorted unique encoded ID bit patterns, including their sign bits.
    pub fn id_bits(&self) -> &[u32] {
        &self.bits
    }

    pub fn data_window(&self) -> PlaneWindow {
        self.catalog.channels()[self.indices[0]].data_window
    }

    pub fn validate_primary_grid(&self, size: [u32; 2]) -> Result<(), PlaneError> {
        self.catalog.channels()[self.indices[0]].validate_primary_grid(size)
    }

    /// Additional peak bytes, including the returned scalar coverage raster.
    pub fn working_set_bytes(&self) -> usize {
        self.working_set_bytes
    }

    /// One coverage sample per data-window pixel, without color processing.
    /// Every requested rank is decoded in the same traversal of its part.
    pub fn decode(
        &self,
        path: &Path,
        budget_bytes: usize,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<Vec<f32>, PlaneError> {
        if self.working_set_bytes > budget_bytes {
            return Err(PlaneError::Budget {
                required: self.working_set_bytes,
                available: budget_bytes,
            });
        }
        if cancelled() {
            return Err(PlaneError::Cancelled);
        }
        let mut file = open_source(path, self.catalog.revision())?;
        let [width, height] = self.data_window().size;
        let mut output = decode::allocate(width as usize * height as usize)?;
        decode::read_blocks(
            &mut file,
            &self.catalog.0,
            &self.indices,
            &mut cancelled,
            |header, block, routes, check| {
                reduce::block(header, block, routes, &self.bits, &mut output, check)
            },
        )?;
        verify_source(path, &file, self.catalog.revision())?;
        Ok(output)
    }
}
