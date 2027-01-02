//! Bind native data by the original single-frame media revision and encoded grid.
//!
//! Extraction runs before spatial transforms, proxy scaling, color management,
//! and alpha association. The four output lanes are data, not RGBA color.

mod catalogs;
pub use catalogs::{NativePlaneCatalogs, NativePlaneDirectory};
mod layout;
mod projection;
#[cfg(test)]
mod tests;

use std::path::PathBuf;

use mondrian_core::MediaFileFingerprint;
use mondrian_effects::data_plane::{
    multi_id::{IdEntry, IdMode, MultiIdList},
    PlaneKind,
};
use mondrian_media::named_plane::{
    IdSelection, IdSelector, PlaneCatalog, PlaneError, PlaneKind as SampleKind, PlaneSamples,
    PlaneWindow,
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
    #[error("cannot composite another eye's occlusion over the default view")]
    EyeMismatch,
    #[error(transparent)]
    Projection(#[from] mondrian_effects::ambient_occlusion::camera::ProjectionError),
    #[error("missing native {0} channel")]
    Missing(&'static str),
    #[error("ambiguous native {0} channel")]
    Ambiguous(&'static str),
    #[error("native {0} channel has the wrong numeric type")]
    Precision(&'static str),
    #[error("coverage and ID grids differ")]
    CoverageGrid,
    #[error("native vector components use different grids")]
    ComponentGrid,
    #[error("native coverage must be finite and in [0, 1]")]
    InvalidCoverage,
    #[error("native plane decode or conversion exceeds the working-set limit")]
    WorkingSet,
}

#[derive(Debug, Clone)]
enum PlaneInput {
    Channels {
        catalog: PlaneCatalog,
        indices: Vec<usize>,
    },
    Weighted(IdSelection),
    Projected {
        catalog: PlaneCatalog,
        index: usize,
        intrinsics: mondrian_effects::ambient_occlusion::camera::Intrinsics,
    },
}

#[derive(Debug, Clone)]
pub struct NativePlanePlan {
    source: NativePlaneSource,
    kind: PlaneKind,
    input: PlaneInput,
    decode_bytes: usize,
    working_set_bytes: usize,
}

impl NativePlaneSource {
    /// A missing or ambiguous plane is not interchangeable with a color or
    /// alpha channel. Select names before testing precision to avoid choosing
    /// a different layer when a file's sample type changes.
    pub fn plan(&self, kind: PlaneKind) -> Result<NativePlanePlan, NativePlaneError> {
        self.plan_with_selection(kind, None)
    }

    /// Match a canonical graph selection to its frozen key before interpreting
    /// stream names. Plain channels never consume an unrelated list.
    pub fn plan_with_selection(
        &self,
        kind: PlaneKind,
        list: Option<&MultiIdList>,
    ) -> Result<NativePlanePlan, NativePlaneError> {
        NativePlaneDirectory::open(self, usize::MAX)?.plan(kind, list)
    }

    fn plan_from_catalog(
        &self,
        catalog: PlaneCatalog,
        kind: PlaneKind,
        list: Option<&MultiIdList>,
    ) -> Result<NativePlanePlan, NativePlaneError> {
        let (input, decode_bytes) = if let PlaneKind::MultiId { mode, selection } = kind {
            let list = list
                .filter(|value| value.fingerprint() == selection)
                .ok_or(PlaneError::Selection)?;
            let name = match mode {
                IdMode::Object => "CryptoObject",
                IdMode::Material => "CryptoMaterial",
            };
            let layers = catalog.id_layers()?;
            let mut matching =
                layers.iter().filter(|layer| layer.name().rsplit('.').next() == Some(name));
            let layer = matching.next().ok_or(NativePlaneError::Missing(name))?;
            if matching.next().is_some() {
                return Err(NativePlaneError::Ambiguous(name));
            }
            let selectors = list
                .entries()
                .iter()
                .map(|entry| match entry {
                    IdEntry::Name(name) => IdSelector::Name(name),
                    IdEntry::Hash(value) => IdSelector::Hash(*value),
                })
                .collect::<Vec<_>>();
            let selected = layer.resolve(&selectors)?;
            selected.validate_primary_grid(self.encoded)?;
            let bytes = selected.working_set_bytes();
            (PlaneInput::Weighted(selected), bytes)
        } else {
            if list.is_some() {
                return Err(PlaneError::Selection.into());
            }
            if let PlaneKind::Occlusion(request) = kind {
                let (index, intrinsics) = projection::select(&catalog, request, self.encoded)?;
                let bytes = catalog.working_set_bytes(&[index])?;
                (PlaneInput::Projected { catalog, index, intrinsics }, bytes)
            } else {
                let indices = layout::select(&catalog, kind, self.encoded)?;
                let bytes = catalog.working_set_bytes(&indices)?;
                (PlaneInput::Channels { catalog, indices }, bytes)
            }
        };
        let working_set_bytes = conversion_budget(self.encoded, decode_bytes)?;
        Ok(NativePlanePlan {
            source: self.clone(),
            kind,
            input,
            decode_bytes,
            working_set_bytes,
        })
    }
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

    /// Peak decode and conversion bytes, in addition to the shared directory.
    pub fn working_set_bytes(&self) -> usize {
        self.working_set_bytes
    }

    pub fn decode(
        &self,
        mut canceled: impl FnMut() -> bool,
    ) -> Result<Vec<[f32; 4]>, NativePlaneError> {
        let output = match &self.input {
            PlaneInput::Projected { catalog, index, intrinsics } => {
                let values = catalog.decode(
                    &self.source.path,
                    &[*index],
                    self.decode_bytes,
                    &mut canceled,
                )?;
                projection::pack(
                    *intrinsics,
                    catalog.channels()[*index].data_window,
                    self.source.encoded,
                    &values,
                    &mut canceled,
                )?
            }
            PlaneInput::Channels { catalog, indices } => {
                let samples =
                    catalog.decode(&self.source.path, indices, self.decode_bytes, &mut canceled)?;
                project(
                    catalog.channels()[indices[0]].data_window,
                    self.kind,
                    self.source.encoded,
                    &samples,
                    &mut canceled,
                )?
            }
            PlaneInput::Weighted(selected) => {
                let sample = PlaneSamples::Float(selected.decode(
                    &self.source.path,
                    self.decode_bytes,
                    &mut canceled,
                )?);
                project(
                    selected.data_window(),
                    self.kind,
                    self.source.encoded,
                    &[sample],
                    &mut canceled,
                )?
            }
        };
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
    kind: PlaneKind,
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
                [PlaneSamples::Float(values)]
                    if matches!(kind, PlaneKind::Coverage | PlaneKind::MultiId { .. }) =>
                {
                    for &v in &values[range] {
                        if !(0.0..=1.0).contains(&v) {
                            return Err(NativePlaneError::InvalidCoverage);
                        }
                        output.push([v, 0., 0., 1.]);
                    }
                }
                [PlaneSamples::Float(x), PlaneSamples::Float(y)] => {
                    output.extend(range.map(|i| vector(x[i], y[i], 0.)));
                }
                [PlaneSamples::Float(x), PlaneSamples::Float(y), PlaneSamples::Float(z)] => {
                    output.extend(range.map(|i| vector(x[i], y[i], z[i])));
                }
                [PlaneSamples::Float(depth)] => output.extend(depth[range].iter().map(|&z| {
                    if z == f32::INFINITY && kind == PlaneKind::FogDepth {
                        [0., 1., 0., 1.]
                    } else if z.is_finite() && z >= 0.0 {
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

fn vector(x: f32, y: f32, z: f32) -> [f32; 4] {
    if x.is_finite() && y.is_finite() && z.is_finite() {
        [x, y, z, 1.]
    } else {
        [0.; 4]
    }
}
