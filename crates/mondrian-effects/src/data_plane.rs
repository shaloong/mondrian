//! Native depth, coverage, vector and exact identifier samples. These
//! planes carry data. Their channels never pass through a color transform.
mod depth_channel;
pub(crate) mod depth_range;
pub use depth_channel::{DepthChannel, InvalidDepthChannel};
pub mod extract;
mod filter;
pub mod multi_id;
pub use extract::{channel_extract_frame_f32, ChannelExtractError, ChannelExtractGrade};
#[cfg(test)]
mod tests;

use crate::{adjustment::EffectRasterRegion, AuxiliaryFloatFrame, AuxiliarySampling};
use std::hash::{Hash, Hasher};

/// Data lanes carry scalar or vector components followed by validity.
/// Missing components are zero. IDs use [low16, high16, coverage, valid].
/// Velocities are pixels per frame, normals use signed axes and background
/// RGB is scene-linear in the consumer's working space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlaneKind {
    Depth,
    NamedDepth(DepthChannel),
    ObjectId {
        coverage: bool,
    },
    MaterialId {
        coverage: bool,
    },
    TextureUv,
    SurfaceNormal,
    Coverage,
    BackgroundRgb,
    Velocity,
    /// Raw depth with an explicit positive infinity code for atmosphere.
    FogDepth,
    Occlusion(crate::ambient_occlusion::camera::CameraRequest),
    MultiId {
        mode: multi_id::IdMode,
        selection: [u8; 32],
    },
}

impl PlaneKind {
    /// Persisted preview and export discriminants. Keep the original Z and
    /// ID tokens stable and independent of Rust's enum representation.
    pub fn identity_bytes(self) -> impl Iterator<Item = u8> {
        let tag = match self {
            Self::Depth => [0, 0],
            Self::NamedDepth(_) => [11, 0],
            Self::ObjectId { coverage } => [1, coverage as u8],
            Self::MaterialId { coverage } => [2, coverage as u8],
            Self::TextureUv => [3, 0],
            Self::SurfaceNormal => [4, 0],
            Self::Coverage => [5, 0],
            Self::BackgroundRgb => [6, 0],
            Self::Velocity => [7, 0],
            Self::FogDepth => [8, 0],
            Self::Occlusion(_) => [10, 0],
            Self::MultiId { mode, .. } => [9, u8::from(mode == multi_id::IdMode::Material)],
        };
        let digest = match self {
            Self::MultiId { selection, .. } => Some(selection),
            Self::NamedDepth(channel) => Some(channel.identity()),
            Self::Occlusion(request) => Some(request.identity()),
            _ => None,
        };
        tag.into_iter().chain(digest.into_iter().flatten())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DataMatteError {
    #[error("depth must be finite")]
    InvalidDepth,
    #[error("feather width is outside the supported range")]
    InvalidFeather,
    #[error("selected ID must be in 0..=32000")]
    InvalidId,
    #[error("ID selection requires an object or material ID plane")]
    InvalidPlane,
    #[error("invalid native data raster or binding")]
    InvalidGrid,
    #[error("native data scratch exceeds the device limits")]
    StorageLimit,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DepthSelection {
    depth: f32,
    feather: f32,
    invert: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IdSelection {
    plane: PlaneKind,
    id: u32,
    feather: f32,
    invert: bool,
}

/// Validated matte parameters. Neither variant can hold non-finite values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DataMatteGrade {
    Depth(DepthSelection),
    Id(IdSelection),
}

impl Hash for DataMatteGrade {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.plane().hash(state);
        self.invert().hash(state);
        match self {
            Self::Depth(p) => {
                p.depth.to_bits().hash(state);
                p.feather.to_bits().hash(state);
            }
            Self::Id(p) => {
                p.id.hash(state);
                p.feather.to_bits().hash(state);
            }
        }
    }
}

impl DataMatteGrade {
    pub fn depth(depth: f32, feather: f32, invert: bool) -> Result<Self, DataMatteError> {
        if !depth.is_finite() {
            return Err(DataMatteError::InvalidDepth);
        }
        if !feather.is_finite() {
            return Err(DataMatteError::InvalidFeather);
        }
        Ok(Self::Depth(DepthSelection {
            depth: if depth == 0. { 0. } else { depth },
            feather: feather.abs(),
            invert,
        }))
    }

    pub fn id(
        plane: PlaneKind,
        id: u32,
        feather: f32,
        invert: bool,
    ) -> Result<Self, DataMatteError> {
        if !matches!(
            plane,
            PlaneKind::ObjectId { .. } | PlaneKind::MaterialId { .. }
        ) {
            return Err(DataMatteError::InvalidPlane);
        }
        if id > 32_000 {
            return Err(DataMatteError::InvalidId);
        }
        if !(0.0..=32_000.0).contains(&feather) {
            return Err(DataMatteError::InvalidFeather);
        }
        Ok(Self::Id(IdSelection {
            plane,
            id,
            feather: feather.abs(),
            invert,
        }))
    }

    pub const fn plane(self) -> PlaneKind {
        match self {
            Self::Depth(_) => PlaneKind::Depth,
            Self::Id(p) => p.plane,
        }
    }

    pub const fn invert(self) -> bool {
        match self {
            Self::Depth(p) => p.invert,
            Self::Id(p) => p.invert,
        }
    }

    pub const fn sampling(self) -> AuxiliarySampling {
        AuxiliarySampling::PRIMARY_GRID_NEAREST_CLAMP
    }

    pub const fn required_input_halo_pixels(self) -> u32 {
        match self {
            Self::Depth(_) => 0,
            Self::Id(p) => {
                let radius = p.feather as u32;
                radius + (p.feather > radius as f32) as u32
            }
        }
    }

    /// At most one row of 16 bytes per requested column.
    pub const fn scratch_bytes(self, width: u32) -> u64 {
        if self.required_input_halo_pixels() == 0 {
            0
        } else {
            filter::scratch_bytes(width)
        }
    }

    pub const fn estimated_cost(self) -> u32 {
        match self {
            Self::Id(p) if p.feather > 0. => 30,
            Self::Depth(p) if p.feather > 0. => 5,
            _ => 3,
        }
    }

    /// Mode (depth, ID, ID with coverage), threshold bits or ID, width bits
    /// and inversion. Spatial filter constants are separate from the mask.
    pub fn gpu_controls(self) -> [[u32; 4]; 2] {
        match self {
            Self::Depth(p) => [
                [
                    0,
                    p.depth.to_bits(),
                    p.feather.to_bits(),
                    u32::from(p.invert),
                ],
                [0; 4],
            ],
            Self::Id(p) => {
                let coverage = matches!(
                    p.plane,
                    PlaneKind::ObjectId { coverage: true }
                        | PlaneKind::MaterialId { coverage: true }
                );
                let radius = p.feather as u32;
                [
                    [
                        1 + u32::from(coverage),
                        p.id,
                        p.feather.to_bits(),
                        u32::from(p.invert),
                    ],
                    [
                        radius,
                        (p.feather - radius as f32).to_bits(),
                        (radius + 1).max(32),
                        0,
                    ],
                ]
            }
        }
    }

    fn selection(self, pixel: [f32; 4]) -> Option<f32> {
        let [x, y, z, valid] = pixel;
        if valid != 1. {
            return None;
        }
        let mask = match self {
            Self::Depth(p) => {
                if x < 0. || !x.is_finite() || y != 0. || z != 0. {
                    return None;
                }
                if p.feather == 0. {
                    f32::from(x <= p.depth)
                } else {
                    // Widen before subtracting so finite extrema and tiny
                    // transitions follow the same normalized transfer.
                    let delta = f64::from(p.depth) - f64::from(x);
                    let t = (0.5 - delta.abs() / f64::from(p.feather)).max(0.) as f32;
                    let tail = t * t * (3. - 2. * t);
                    return Some(if (delta >= 0.) != p.invert {
                        1. - tail
                    } else {
                        tail
                    });
                }
            }
            Self::Id(p) => {
                if x != f32::from(x as u16) || y != f32::from(y as u16) {
                    return None;
                }
                let coverage = match p.plane {
                    PlaneKind::ObjectId { coverage } | PlaneKind::MaterialId { coverage } => {
                        coverage
                    }
                    PlaneKind::Depth
                    | PlaneKind::NamedDepth(_)
                    | PlaneKind::TextureUv
                    | PlaneKind::SurfaceNormal
                    | PlaneKind::Coverage
                    | PlaneKind::BackgroundRgb
                    | PlaneKind::Velocity
                    | PlaneKind::FogDepth
                    | PlaneKind::Occlusion(_)
                    | PlaneKind::MultiId { .. } => return None,
                };
                if coverage && !(0.0..=1.0).contains(&z) {
                    return None;
                }
                if y != 0. || x != p.id as f32 {
                    0.
                } else if coverage {
                    z
                } else {
                    1.
                }
            }
        };
        Some(if self.invert() { 1. - mask } else { mask })
    }
}

/// Original-media kernels share the same clip-bound slot and resource accounting.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DataPlaneOperation {
    Matte(DataMatteGrade),
    Occlusion(crate::ambient_occlusion::AmbientOcclusionGrade),
    MultiId(multi_id::MultiIdMatteGrade),
    Extract(ChannelExtractGrade),
    FieldDepth(crate::field_depth::FieldDepthGrade),
}

impl From<ChannelExtractGrade> for DataPlaneOperation {
    fn from(grade: ChannelExtractGrade) -> Self {
        Self::Extract(grade)
    }
}

impl From<DataMatteGrade> for DataPlaneOperation {
    fn from(grade: DataMatteGrade) -> Self {
        Self::Matte(grade)
    }
}

impl DataPlaneOperation {
    pub const fn plane(self) -> PlaneKind {
        match self {
            Self::Matte(grade) => grade.plane(),
            Self::MultiId(grade) => grade.plane(),
            Self::Occlusion(grade) => grade.plane(),
            Self::Extract(grade) => grade.plane(),
            Self::FieldDepth(_) => PlaneKind::Depth,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct NativeGrid<'a> {
    frame: crate::EffectFloatFrameView<'a>,
    width: u32,
    height: u32,
}

impl<'a> NativeGrid<'a> {
    pub(crate) fn new(
        len: usize,
        region: EffectRasterRegion,
        plane: AuxiliaryFloatFrame<'a>,
    ) -> Option<Self> {
        let extent = plane.frame.extent();
        let (w, h) = (extent.width(), extent.height());
        if !region.is_valid_for(len)
            || region.width() == 0
            || region.height() == 0
            || region.x() < 0
            || region.y() < 0
            || region.x() + i64::from(region.width()) > i64::from(region.frame_width())
            || region.y() + i64::from(region.height()) > i64::from(region.frame_height())
            || plane.transform != crate::IDENTITY_AFFINE
            || w == 0
            || h == 0
            || (w as usize).checked_mul(h as usize) != Some(plane.frame.pixels().len())
        {
            return None;
        }
        Some(Self {
            frame: plane.frame,
            width: region.frame_width(),
            height: region.frame_height(),
        })
    }

    pub(crate) fn size(self) -> [u32; 2] {
        let extent = self.frame.extent();
        [extent.width(), extent.height()]
    }

    /// Valid original camera distance, preserving unnormalized source units.
    pub(crate) fn depth(self, x: u32, y: u32) -> Option<f32> {
        let [z, g, b, valid] = self.sample(x, y);
        (valid == 1. && z >= 0. && z.is_finite() && g == 0. && b == 0.).then_some(z)
    }

    pub(crate) fn sample(self, x: u32, y: u32) -> [f32; 4] {
        let index = |i: u32, source: u32, dest: u32| {
            // floor((i + 0.5) * source / dest), safe even at u32::MAX.
            ((u64::from(i) * u64::from(source) + u64::from(source / 2)) / u64::from(dest)) as usize
        };
        let extent = self.frame.extent();
        let col = index(x, extent.width(), self.width);
        let row = index(y, extent.height(), self.height);
        self.frame.pixels()[row * extent.width() as usize + col]
    }
}

/// Apply a data plane to a complete straight Float32 frame, preserving RGB.
pub fn data_matte_frame_f32(
    primary: &mut [[f32; 4]],
    width: u32,
    height: u32,
    plane: AuxiliaryFloatFrame<'_>,
    grade: DataMatteGrade,
) -> bool {
    apply_data_matte_auxiliary_controlled(primary, width, height, plane, grade, &mut || {
        Ok::<_, std::convert::Infallible>(())
    })
    .unwrap_or(false)
}

pub(crate) fn apply_data_matte_auxiliary_controlled<E>(
    primary: &mut [[f32; 4]],
    width: u32,
    height: u32,
    plane: AuxiliaryFloatFrame<'_>,
    grade: DataMatteGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    apply_data_matte_auxiliary_region_controlled(
        primary,
        EffectRasterRegion::full_frame(width, height),
        plane,
        grade,
        checkpoint,
    )
}

pub(crate) fn apply_data_matte_auxiliary_region_controlled<E>(
    primary: &mut [[f32; 4]],
    region: EffectRasterRegion,
    plane: AuxiliaryFloatFrame<'_>,
    grade: DataMatteGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    let Some(grid) = NativeGrid::new(primary.len(), region, plane) else {
        return Ok(false);
    };
    checkpoint()?;
    let sample = |x, y| grade.selection(grid.sample(x, y));
    if let DataMatteGrade::Id(p) = grade
        && p.feather > 0.
    {
        return filter::feather(primary, region, p.feather, sample, checkpoint);
    }
    for (dy, row) in primary.chunks_mut(region.row_width()).enumerate() {
        checkpoint()?;
        for (dx, pixel) in row.iter_mut().enumerate() {
            if dx > 0 && dx.is_multiple_of(4096) {
                checkpoint()?;
            }
            let coverage = sample(region.x() as u32 + dx as u32, region.y() as u32 + dy as u32);
            pixel[3] = pixel[3].clamp(0., 1.) * coverage.unwrap_or(0.);
        }
    }
    Ok(true)
}
