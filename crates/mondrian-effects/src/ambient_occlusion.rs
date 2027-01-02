//! Screen-space occlusion in camera coordinates on the original depth raster.
//! Both implementations consume the same deterministic, per-invocation disk.
pub mod camera;
mod integrate;

#[cfg(test)]
mod tests;

use crate::{
    adjustment::EffectRasterRegion,
    data_plane::{DataPlaneOperation, NativeGrid, PlaneKind},
    AuxiliaryFloatFrame,
};
use camera::CameraRequest;
use std::hash::{Hash, Hasher};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kernel {
    Uniform,
    Near,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settings {
    pub camera: CameraRequest,
    pub kernel: Kernel,
    pub radius: f32,
    pub samples: u32,
    pub gamma: f32,
    pub lift: f32,
    pub tint: [f32; 3],
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AmbientOcclusionGrade(Settings);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum OcclusionError {
    #[error("invalid occlusion sample count or scene radius")]
    Kernel,
    #[error("invalid occlusion transfer or tint")]
    Transfer,
}

pub const TILE: u32 = 64;
pub const MAX_SAMPLES: u32 = 4096;
pub const MAX_RADIUS: f32 = 1_000_000.;
const PHASES: u32 = 16;

impl Hash for AmbientOcclusionGrade {
    fn hash<H: Hasher>(&self, state: &mut H) {
        let p = self.0;
        p.camera.identity().hash(state);
        p.kernel.hash(state);
        p.samples.hash(state);
        for value in [p.radius, p.gamma, p.lift].into_iter().chain(p.tint) {
            (if value == 0. { 0 } else { value.to_bits() }).hash(state);
        }
    }
}

impl From<AmbientOcclusionGrade> for DataPlaneOperation {
    fn from(grade: AmbientOcclusionGrade) -> Self {
        Self::Occlusion(grade)
    }
}

impl AmbientOcclusionGrade {
    pub fn new(p: Settings) -> Result<Self, OcclusionError> {
        if !(1..=MAX_SAMPLES).contains(&p.samples) || !(0. ..=MAX_RADIUS).contains(&p.radius) {
            return Err(OcclusionError::Kernel);
        }
        if !(0.1..=10.).contains(&p.gamma)
            || !(0. ..=1.).contains(&p.lift)
            || !p.tint.iter().all(|v| (0. ..=1.).contains(v))
        {
            return Err(OcclusionError::Transfer);
        }
        Ok(Self(p))
    }

    pub const fn sampling(self) -> crate::AuxiliarySampling {
        crate::AuxiliarySampling::PRIMARY_GRID_NEAREST_CLAMP
    }
    pub const fn plane(self) -> PlaneKind {
        PlaneKind::Occlusion(self.0.camera)
    }
    pub const fn settings(self) -> Settings {
        self.0
    }
    pub const fn estimated_cost(self) -> u32 {
        48 + 12 * self.0.samples
    }
    pub const fn scratch_bytes(self) -> u64 {
        (self.0.samples + PHASES) as u64 * size_of::<[f32; 2]>() as u64
    }

    /// Append the phase rotations after the disk. Constructing them on the
    /// host avoids backend-dependent angular rounding at texel boundaries.
    pub fn disk(self) -> Vec<[f32; 2]> {
        let n = self.0.samples;
        let mut table = Vec::with_capacity((n + PHASES) as usize);
        const GOLDEN: f64 = 2.399_963_229_728_653;
        let polar = |i: u32, r: f64| {
            let (s, c) = (f64::from(i) * GOLDEN).sin_cos();
            [(c * r) as f32, (s * r) as f32]
        };
        for i in 0..n {
            let t = (f64::from(i) + 0.5) / f64::from(n);
            table.push(polar(
                i,
                match self.0.kernel {
                    Kernel::Uniform => t.sqrt(),
                    Kernel::Near => t,
                },
            ));
        }
        table.extend((0..PHASES).map(|i| polar(i, 1.)));
        table
    }

    pub fn gpu_controls(self, first_tile: u32) -> [[u32; 4]; 2] {
        let p = self.0;
        [
            [
                p.radius.to_bits(),
                p.samples,
                (1. / p.gamma).to_bits(),
                p.lift.to_bits(),
            ],
            [
                p.tint[0].to_bits(),
                p.tint[1].to_bits(),
                p.tint[2].to_bits(),
                first_tile,
            ],
        ]
    }
}

pub fn ambient_occlusion_frame_f32(
    primary: &mut [[f32; 4]],
    width: u32,
    height: u32,
    plane: AuxiliaryFloatFrame<'_>,
    grade: AmbientOcclusionGrade,
) -> bool {
    apply_controlled(
        primary,
        EffectRasterRegion::full_frame(width, height),
        plane,
        grade,
        &mut || Ok::<_, std::convert::Infallible>(()),
    )
    .unwrap_or(false)
}

pub(crate) fn apply_controlled<E>(
    primary: &mut [[f32; 4]],
    region: EffectRasterRegion,
    plane: AuxiliaryFloatFrame<'_>,
    grade: AmbientOcclusionGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    let Some(grid) = NativeGrid::new(primary.len(), region, plane) else {
        return Ok(false);
    };
    checkpoint()?;
    let Some(surface) = integrate::Surface::new(grid.size(), plane.frame.pixels()) else {
        return Ok(false);
    };
    let table = grade.disk();
    let size = grid.size();
    let xy = |x: u32, n: u32, m: u32| {
        ((u64::from(x) * u64::from(n) + u64::from(n / 2)) / u64::from(m)) as u32
    };
    let stride = region.row_width();
    for top in (0..region.height()).step_by(TILE as usize) {
        for left in (0..region.width()).step_by(TILE as usize) {
            checkpoint()?;
            for y in top..region.height().min(top.saturating_add(TILE)) {
                let j = xy(y + region.y() as u32, size[1], region.frame_height());
                for x in left..region.width().min(left.saturating_add(TILE)) {
                    let i = xy(x + region.x() as u32, size[0], region.frame_width());
                    let pixel = &mut primary[y as usize * stride + x as usize];
                    surface.shade([i, j], pixel, grade.0, &table, checkpoint)?;
                }
            }
        }
    }
    Ok(true)
}
