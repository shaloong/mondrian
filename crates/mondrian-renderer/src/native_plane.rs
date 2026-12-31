//! Bind native data by the original single-frame media revision and encoded grid.
//!
//! Extraction runs before spatial transforms, proxy scaling, color management,
//! and alpha association. The four output lanes are data, not RGBA color.

#[cfg(test)]
mod tests;

use std::path::PathBuf;

use mondrian_core::MediaFileFingerprint;
use mondrian_effects::data_plane::PlaneKind;
use mondrian_media::named_plane::{
    PlaneCatalog, PlaneChannel, PlaneError, PlaneKind as SampleKind, PlaneSamples, PlaneWindow,
};
use thiserror::Error;

// Includes the converted four-lane plane. The caller must additionally admit
// all concurrent source plans against the preview or export working set.
const MAX_PLAN_BYTES: usize = 1 << 30;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NativePlaneSource {
    pub path: PathBuf,
    pub revision: MediaFileFingerprint,
    pub encoded: [u32; 2],
    pub video_stream: u32,
}

#[derive(Debug, Error)]
pub enum NativePlaneError {
    #[error(transparent)]
    Media(#[from] PlaneError),
    #[error("native planes require the original single-frame video stream at index 0")]
    Stream,
    #[error("missing native {0} channel")]
    Missing(&'static str),
    #[error("ambiguous native {0} channel")]
    Ambiguous(&'static str),
    #[error("native {0} channel has the wrong numeric type")]
    Precision(&'static str),
    #[error("coverage and ID grids differ")]
    CoverageGrid,
    #[error("native coverage must be finite and in [0, 1]")]
    InvalidCoverage,
    #[error("native plane decode or conversion exceeds the working-set limit")]
    WorkingSet,
}

#[derive(Debug, Clone)]
pub struct NativePlanePlan {
    source: NativePlaneSource,
    kind: PlaneKind,
    catalog: PlaneCatalog,
    indices: Vec<usize>,
    decode_bytes: usize,
    working_set_bytes: usize,
}

impl NativePlaneSource {
    /// A missing or ambiguous plane is not interchangeable with a color or
    /// alpha channel. Select names before testing precision to avoid choosing
    /// a different layer when a file's sample type changes.
    pub fn plan(&self, kind: PlaneKind) -> Result<NativePlanePlan, NativePlaneError> {
        if self.video_stream != 0 {
            return Err(NativePlaneError::Stream);
        }
        let catalog = PlaneCatalog::probe(&self.path, self.revision)?;
        let channels = catalog.channels();
        let (name, alternate, integer, coverage) = match kind {
            PlaneKind::Depth => ("Z", None, false, false),
            PlaneKind::ObjectId { coverage } => ("ObjectID", Some("Object_ID"), true, coverage),
            PlaneKind::MaterialId { coverage } => {
                ("MaterialID", Some("Material_ID"), true, coverage)
            }
        };
        let index = unique_channel(channels, name, |_, _, leaf| {
            leaf.eq_ignore_ascii_case(name)
                || alternate.is_some_and(|alias| leaf.eq_ignore_ascii_case(alias))
        })?;
        let primary = &channels[index];
        primary.validate_primary_grid(self.encoded)?;
        if (primary.kind == SampleKind::U32) != integer {
            return Err(NativePlaneError::Precision(name));
        }
        let mut indices = vec![index];
        if coverage {
            let namespace = split_name(&primary.name).0;
            let coverage_index = unique_channel(channels, "Coverage", |part, prefix, leaf| {
                part == primary.part && prefix == namespace && leaf.eq_ignore_ascii_case("Coverage")
            })?;
            let channel = &channels[coverage_index];
            if channel.kind == SampleKind::U32 {
                return Err(NativePlaneError::Precision("Coverage"));
            }
            if channel.data_window != primary.data_window
                || channel.display_window != primary.display_window
                || channel.pixel_aspect != primary.pixel_aspect
            {
                return Err(NativePlaneError::CoverageGrid);
            }
            indices.push(coverage_index);
        }

        let decode_bytes = catalog.working_set_bytes(&indices)?;
        let working_set_bytes = conversion_budget(self.encoded, decode_bytes)?;
        Ok(NativePlanePlan {
            source: self.clone(),
            kind,
            catalog,
            indices,
            decode_bytes,
            working_set_bytes,
        })
    }
}

fn split_name(name: &str) -> (Option<&str>, &str) {
    match name.rsplit_once('.') {
        Some((prefix, leaf)) => (Some(prefix), leaf),
        None => (None, name),
    }
}

fn unique_channel(
    channels: &[PlaneChannel],
    name: &'static str,
    matches: impl Fn(usize, Option<&str>, &str) -> bool,
) -> Result<usize, NativePlaneError> {
    let mut matching = channels.iter().enumerate().filter(|(_, channel)| {
        let (prefix, leaf) = split_name(&channel.name);
        matches(channel.part, prefix, leaf)
    });
    let (index, _) = matching.next().ok_or(NativePlaneError::Missing(name))?;
    if matching.next().is_some() {
        return Err(NativePlaneError::Ambiguous(name));
    }
    Ok(index)
}

fn conversion_budget(
    [width, height]: [u32; 2],
    decode_bytes: usize,
) -> Result<usize, NativePlaneError> {
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|len| len.checked_mul(size_of::<[f32; 4]>()))
        .and_then(|size| size.checked_add(decode_bytes))
        .filter(|&size| size <= MAX_PLAN_BYTES)
        .ok_or(NativePlaneError::WorkingSet)
}

impl NativePlanePlan {
    /// Wrap the data as a borrowed-graph raster. The working-space label matches
    /// the consumer, but no color transform or alpha association applies to data.
    pub fn decode_frame(
        &self,
        sampling: mondrian_core::ImageSampling,
        space: mondrian_core::WorkingColorSpace,
        canceled: impl FnMut() -> bool,
    ) -> Result<crate::CpuColorFrame, NativePlaneError> {
        let [width, height] = self.encoded();
        Ok(crate::CpuColorFrame::working(
            mondrian_core::WorkingRgbaF32Frame {
                width,
                height,
                sampling,
                color_space: space,
                alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                data: self.decode(canceled)?,
            },
        ))
    }

    pub fn encoded(&self) -> [u32; 2] {
        self.source.encoded
    }

    pub fn kind(&self) -> PlaneKind {
        self.kind
    }

    /// Conservative peak including the entire decoded data window and output.
    pub fn working_set_bytes(&self) -> usize {
        self.working_set_bytes
    }

    pub fn decode(
        &self,
        mut canceled: impl FnMut() -> bool,
    ) -> Result<Vec<[f32; 4]>, NativePlaneError> {
        let samples = self.catalog.decode(
            &self.source.path,
            &self.indices,
            self.decode_bytes,
            &mut canceled,
        )?;
        let data = self.catalog.channels()[self.indices[0]].data_window;
        let output = project(data, self.source.encoded, &samples, &mut canceled)?;
        if canceled() {
            return Err(PlaneError::Cancelled.into());
        }
        if MediaFileFingerprint::capture(&self.source.path) != self.source.revision {
            return Err(PlaneError::SourceChanged.into());
        }
        Ok(output)
    }
}

// Clip to the actual intersection. Padding is invalid data, not a repeated
// boundary sample. Convert each row once without an intermediate RGBA copy.
fn project(
    data: PlaneWindow,
    [width, height]: [u32; 2],
    samples: &[PlaneSamples],
    canceled: &mut impl FnMut() -> bool,
) -> Result<Vec<[f32; 4]>, NativePlaneError> {
    let mut output = Vec::new();
    output
        .try_reserve_exact(width as usize * height as usize)
        .map_err(|_| NativePlaneError::WorkingSet)?;
    let left = i64::from(data.origin[0]).clamp(0, i64::from(width));
    let right = (i64::from(data.origin[0]) + i64::from(data.size[0])).clamp(left, i64::from(width));
    let length = (right - left) as usize;
    for y in 0..height {
        if canceled() {
            return Err(PlaneError::Cancelled.into());
        }
        let row = output.len();
        if length > 0
            && let Some(start) = data.index([left as i32, y as i32])
        {
            output.resize(row + left as usize, [0.0; 4]);
            let range = start..start + length;
            match samples {
                [PlaneSamples::Float(depth)] => output.extend(depth[range].iter().map(|&z| {
                    if z.is_finite() && z >= 0.0 {
                        [z, 0.0, 0.0, 1.0]
                    } else {
                        [0.0; 4]
                    }
                })),
                [PlaneSamples::Uint(ids)] => {
                    output.extend(ids[range].iter().map(|&id| packed_id(id, 1.0)))
                }
                [PlaneSamples::Uint(ids), PlaneSamples::Float(coverage)] => {
                    for (&id, &amount) in ids[range.clone()].iter().zip(&coverage[range]) {
                        if !(0.0..=1.0).contains(&amount) {
                            return Err(NativePlaneError::InvalidCoverage);
                        }
                        output.push(packed_id(id, amount));
                    }
                }
                _ => return Err(PlaneError::Selection.into()),
            }
        }
        output.resize(row + width as usize, [0.0; 4]);
    }
    Ok(output)
}

fn packed_id(id: u32, coverage: f32) -> [f32; 4] {
    [(id & 0xffff) as f32, (id >> 16) as f32, coverage, 1.0]
}
