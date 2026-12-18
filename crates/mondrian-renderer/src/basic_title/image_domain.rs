//! Common sampled source plane for actual title crops, including off-canvas ink.

use super::{BasicTitleRasterError, BasicTitleRasterFrame, BasicTitleRasterMetadata};
use crate::CpuColorFrame;
use mondrian_core::{ImageSampling, WorkingColorSpace, WorkingRgbaF32Frame};
use mondrian_effects::EffectFrameExtent;

/// Lossless union of producer crop bounds at one executed sampling density.
/// Owns geometry only; the original title producer keeps its raster/cache owner.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BasicTitleImageDomain {
    origin: [i32; 2],
    extent: EffectFrameExtent,
    sampling: ImageSampling,
    sampled_scale: f32,
    color_space: WorkingColorSpace,
}

fn invalid(reason: &'static str) -> BasicTitleRasterError {
    BasicTitleRasterError::InvalidImageDomain { reason }
}

impl BasicTitleImageDomain {
    /// Bind only actual producer geometry. No font query, pixels or resampling.
    pub fn from_rasters<'a>(
        rasters: impl IntoIterator<Item = &'a BasicTitleRasterFrame>,
    ) -> Result<Self, BasicTitleRasterError> {
        Self::from_metadata(rasters.into_iter().map(BasicTitleRasterFrame::metadata))
    }

    /// Bind the same exact union from original producer geometry, without
    /// requiring any working-pixel materialization or ownership.
    pub fn from_metadata(
        metadata: impl IntoIterator<Item = BasicTitleRasterMetadata>,
    ) -> Result<Self, BasicTitleRasterError> {
        let mut metadata = metadata.into_iter();
        let first = metadata.next().ok_or_else(|| invalid("no source crops"))?;
        let mut domain = Self {
            origin: first.sampled_origin(),
            extent: first.extent(),
            sampling: first.sampling(),
            sampled_scale: first.sampled_scale,
            color_space: first.working_color_space(),
        };
        let mut end = [
            i64::from(domain.origin[0]) + i64::from(first.extent().width()),
            i64::from(domain.origin[1]) + i64::from(first.extent().height()),
        ];
        for source in metadata {
            domain.validate_metadata(source)?;
            for (axis, bound_end) in end.iter_mut().enumerate() {
                domain.origin[axis] = domain.origin[axis].min(source.sampled_origin()[axis]);
                *bound_end = (*bound_end).max(
                    i64::from(source.sampled_origin()[axis])
                        + i64::from(if axis == 0 {
                            source.extent().width()
                        } else {
                            source.extent().height()
                        }),
                );
            }
        }
        let width = u32::try_from(end[0] - i64::from(domain.origin[0]))
            .map_err(|_| BasicTitleRasterError::RasterSizeOverflow)?;
        let height = u32::try_from(end[1] - i64::from(domain.origin[1]))
            .map_err(|_| BasicTitleRasterError::RasterSizeOverflow)?;
        if width == 0 || height == 0 {
            return Err(invalid("empty source crop"));
        }
        domain.extent = EffectFrameExtent::new(width, height);
        Ok(domain)
    }

    fn validate_metadata(
        &self,
        metadata: BasicTitleRasterMetadata,
    ) -> Result<(), BasicTitleRasterError> {
        if metadata.sampling() != self.sampling
            || metadata.sampled_scale.to_bits() != self.sampled_scale.to_bits()
            || metadata.working_color_space() != self.color_space
        {
            return Err(invalid("source crops differ in sampling or working space"));
        }
        Ok(())
    }

    /// Origin in the original sampled title plane, including negative coordinates.
    pub const fn origin(self) -> [i32; 2] {
        self.origin
    }
    /// Complete common plane; this extent does not imply a new raster density.
    pub const fn extent(self) -> EffectFrameExtent {
        self.extent
    }
    /// Exact producer sampling, unchanged by padding or common-plane binding.
    pub const fn sampling(self) -> ImageSampling {
        self.sampling
    }

    pub const fn working_color_space(self) -> WorkingColorSpace {
        self.color_space
    }

    /// Project the common plane back into original title author coordinates.
    pub const fn sampled_source_to_author(self) -> [f32; 6] {
        [
            1.0 / self.sampled_scale,
            0.0,
            self.origin[0] as f32 / self.sampled_scale,
            0.0,
            1.0 / self.sampled_scale,
            self.origin[1] as f32 / self.sampled_scale,
        ]
    }

    /// Place one crop on the common source plane by exact row copies. Transparent
    /// pixels outside glyph coverage are generated title content, not a fallback.
    /// Admission covers the original crop plus the new allocation's live overlap.
    pub fn materialize<E: From<BasicTitleRasterError>>(
        self,
        raster: &BasicTitleRasterFrame,
        mut admit: impl FnMut(usize) -> Result<(), E>,
        mut check: impl FnMut() -> Result<(), E>,
    ) -> Result<CpuColorFrame, E> {
        check()?;
        self.validate_metadata(raster.metadata())?;
        let source = raster.frame().rgba_f32();
        let offset = [
            i64::from(raster.sampled_origin()[0]) - i64::from(self.origin[0]),
            i64::from(raster.sampled_origin()[1]) - i64::from(self.origin[1]),
        ];
        let width = self.extent.width() as usize;
        let height = self.extent.height() as usize;
        if offset[0] < 0
            || offset[1] < 0
            || offset[0] + i64::from(source.width) > i64::from(self.extent.width())
            || offset[1] + i64::from(source.height) > i64::from(self.extent.height())
        {
            return Err(invalid("source crop is outside the bound union").into());
        }
        if offset == [0, 0]
            && source.width == self.extent.width()
            && source.height == self.extent.height()
        {
            admit(raster.retained_bytes())?;
            check()?;
            return Ok(raster.frame().clone());
        }
        let count = width.checked_mul(height).ok_or(BasicTitleRasterError::RasterSizeOverflow)?;
        let bytes = count
            .checked_mul(std::mem::size_of::<[f32; 4]>())
            .and_then(|bytes| bytes.checked_add(raster.retained_bytes()))
            .ok_or(BasicTitleRasterError::RasterSizeOverflow)?;
        admit(bytes)?;
        check()?;
        let mut data = Vec::with_capacity(count);
        while data.len() < count {
            check()?;
            data.resize(data.len().saturating_add(4096).min(count), [0.0; 4]);
        }
        for row in 0..source.height as usize {
            let start = (row + offset[1] as usize) * width + offset[0] as usize;
            let source_start = row * source.width as usize;
            for column in (0..source.width as usize).step_by(4096) {
                check()?;
                let end = (column + 4096).min(source.width as usize);
                data[start + column..start + end]
                    .copy_from_slice(&source.data[source_start + column..source_start + end]);
            }
        }
        check()?;
        Ok(CpuColorFrame::working(WorkingRgbaF32Frame {
            alpha: source.alpha,
            sampling: self.sampling,
            width: self.extent.width(),
            height: self.extent.height(),
            data,
            color_space: self.color_space,
        }))
    }
}

#[cfg(test)]
mod tests;
