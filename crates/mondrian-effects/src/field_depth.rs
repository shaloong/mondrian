//! Camera-depth field defocus. Radius bands spread source coverage rather
//! than pulling a foreground silhouette into every background aperture.
mod integrate;
#[cfg(test)]
mod tests;

use crate::{
    adjustment::EffectRasterRegion, data_plane::NativeGrid, AuxiliaryFloatFrame, AuxiliarySampling,
    EffectFrameExtent,
};
use std::hash::{Hash, Hasher};

const MAX_EDGE: u32 = 8192;
const MAX_CELLS: u32 = 4_194_304;
const MAX_LEVELS: usize = 9;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FieldDepthError {
    #[error("expected a finite focal plane, 0..=1000 pixel radius, 0..=10000 thickness and 0..=100 bias")]
    Range,
    #[error("field depth requires aligned original-media depth and color grids")]
    Grid,
    #[error("field depth aperture workspace exceeds the resource limit")]
    Budget,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FieldDepthGrade {
    focal_plane: f32,
    max_radius: f32,
    thickness: f32,
    bias: f32,
}

impl Hash for FieldDepthGrade {
    fn hash<H: Hasher>(&self, state: &mut H) {
        for x in [self.focal_plane, self.max_radius, self.thickness, self.bias] {
            x.to_bits().hash(state);
        }
    }
}

impl FieldDepthGrade {
    pub fn new(
        focal_plane: f32,
        max_radius: f32,
        focal_plane_thickness: f32,
        focal_bias: f32,
    ) -> Result<Self, FieldDepthError> {
        if !focal_plane.is_finite()
            || !(0.0..=1000.).contains(&max_radius)
            || !(0.0..=10000.).contains(&focal_plane_thickness)
            || !(0.0..=100.).contains(&focal_bias)
        {
            return Err(FieldDepthError::Range);
        }
        Ok(Self {
            focal_plane: if focal_plane == 0. { 0. } else { focal_plane },
            max_radius: max_radius.abs(),
            thickness: focal_plane_thickness.abs(),
            bias: focal_bias.abs(),
        })
    }

    pub const fn sampling(self) -> AuxiliarySampling {
        AuxiliarySampling::PRIMARY_GRID_NEAREST_CLAMP
    }

    pub const fn is_identity(self) -> bool {
        self.max_radius == 0.
    }

    /// Maximum candidate cells visited per shaded pixel plus one source
    /// reduction per coarse band. The driver amortizes this across the
    /// physical shade and reduction pixel counts.
    pub fn estimated_cost(self) -> u32 {
        if self.is_identity() {
            return 0;
        }
        let native = if self.max_radius <= 1. { 9 } else { 34 };
        native + 26 * self.coarse_levels()
    }

    pub fn coarse_levels(self) -> u32 {
        let mut side = 2u32;
        let mut count = 0;
        while (side as f32) < self.max_radius {
            count += 1;
            side *= 2;
        }
        count
    }

    /// The primary snapshot is charged separately by the input owner.
    pub fn scratch_bytes(self, extent: EffectFrameExtent) -> usize {
        self.plan(extent).map_or(usize::MAX, |p| p.cell_count() as usize * 64)
    }

    pub fn plan(self, extent: EffectFrameExtent) -> Result<FieldDepthPlan, FieldDepthError> {
        let (width, height) = (extent.width(), extent.height());
        if width == 0 || height == 0 || width.max(height) > MAX_EDGE {
            return Err(FieldDepthError::Grid);
        }
        // Move very large focal planes into normal range without changing
        // depth comparisons. The scaled slope then has an ordinary reciprocal.
        let scale = if self.focal_plane.abs() > 1e25 {
            2.0_f32.powi(-64)
        } else {
            1.
        };
        let center = self.focal_plane * scale;
        let reference = center.abs().max(self.thickness * scale).max(scale);
        let slope = ((self.bias + 25.) / 75.) / reference;
        let mut plan = FieldDepthPlan {
            extent,
            response: [center, 0.5 * self.thickness * scale, slope, scale],
            maximum: self.max_radius,
            levels: [[0; 4]; MAX_LEVELS],
            count: 0,
            cells: 0,
            groups: 0,
        };
        for level in 0..self.coarse_levels() {
            let side = 2u32 << level;
            let cols = width.div_ceil(side);
            let rows = height.div_ceil(side);
            let size = cols * rows;
            plan.levels[plan.count as usize] = [side, cols, rows, plan.cells];
            plan.count += 1;
            plan.cells += size;
            plan.groups += size.div_ceil((64 / (side * side)).max(1));
        }
        if plan.cells > MAX_CELLS {
            return Err(FieldDepthError::Budget);
        }
        Ok(plan)
    }
}

/// Dyadic aperture populations start at radius 4. Smaller bands use the
/// real pixel grid, including the exact in-focus center.
#[derive(Debug, Clone, Copy)]
pub struct FieldDepthPlan {
    extent: EffectFrameExtent,
    response: [f32; 4],
    maximum: f32,
    levels: [[u32; 4]; MAX_LEVELS],
    count: u32,
    cells: u32,
    groups: u32,
}

impl FieldDepthPlan {
    pub fn cell_count(self) -> u32 {
        self.cells
    }
    pub fn level_count(self) -> u32 {
        self.count
    }
    pub fn reduce_groups(self) -> u32 {
        self.groups
    }

    pub fn controls(self) -> [[u32; 4]; MAX_LEVELS + 2] {
        let mut table = [[0; 4]; MAX_LEVELS + 2];
        table[0] = self.response.map(f32::to_bits);
        table[1] = [
            self.maximum.to_bits(),
            self.count,
            self.groups,
            self.groups.min(65535),
        ];
        table[2..].copy_from_slice(&self.levels);
        table
    }

    /// Signed radius, with negative values on the near side of the focal band.
    fn radius(self, depth: f32) -> f32 {
        let [center, half, slope, scale] = self.response;
        let delta = depth * scale - center;
        let x = ((delta.abs() - half).max(0.) * slope).min(1.);
        (self.maximum * ((x * x) * (3. - 2. * x))).copysign(delta)
    }
}

pub fn field_depth_frame_f32(
    primary: &mut [[f32; 4]],
    width: u32,
    height: u32,
    plane: AuxiliaryFloatFrame<'_>,
    grade: FieldDepthGrade,
) -> Result<(), FieldDepthError> {
    let extent = EffectFrameExtent::new(width, height);
    grade.plan(extent)?;
    if apply_field_depth_controlled(primary, width, height, plane, grade, &mut || {
        Ok::<_, FieldDepthError>(())
    })? {
        Ok(())
    } else {
        Err(FieldDepthError::Grid)
    }
}

pub(crate) fn apply_field_depth_controlled<E>(
    primary: &mut [[f32; 4]],
    width: u32,
    height: u32,
    plane: AuxiliaryFloatFrame<'_>,
    grade: FieldDepthGrade,
    check: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    let Ok(plan) = grade.plan(EffectFrameExtent::new(width, height)) else {
        return Ok(false);
    };
    let Some(depth) = NativeGrid::new(
        primary.len(),
        EffectRasterRegion::full_frame(width, height),
        plane,
    ) else {
        return Ok(false);
    };
    check()?;
    if grade.is_identity() {
        return Ok(true);
    }
    integrate::run(primary, depth, plan, check)
}
