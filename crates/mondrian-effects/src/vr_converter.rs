//! Fixed-width reprojection on the exact entering raster. Geometry is
//! evaluated independently for each eye. Texel filtering never crosses an
//! eye boundary and treats cubemap adjacency as spherical, not atlas space.
use crate::vr_sampling::{angles, grid, in_circle, SphereLayout, SphereSampler};
use crate::{
    vr_rotate_sphere::{VrFrameLayout, VrRotateSphereGrade},
    EffectFrameExtent,
};
use std::hash::{Hash, Hasher};
mod render;
#[cfg(test)]
mod tests;
use grid::Rect;
pub use render::{apply_vr_converter_controlled, vr_converter_frame_f32};

type Vector = [f32; 3];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum VrProjection {
    Equirectangular,
    Cube,
    Fisheye,
}

impl From<VrProjection> for SphereLayout {
    fn from(p: VrProjection) -> Self {
        match p {
            VrProjection::Equirectangular => Self::Equirectangular,
            VrProjection::Cube => Self::Cube,
            VrProjection::Fisheye => Self::Fisheye,
        }
    }
}
impl VrProjection {
    pub const ALL: [Self; 3] = [Self::Equirectangular, Self::Cube, Self::Fisheye];

    pub const fn key(self) -> &'static str {
        match self {
            Self::Equirectangular => "equirectangular",
            Self::Cube => "cube_3x2",
            Self::Fisheye => "equidistant_fisheye",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Equirectangular => "等距柱状",
            Self::Cube => "立方体（3 × 2）",
            Self::Fisheye => "等距鱼眼",
        }
    }

    fn ratio(self) -> [u32; 2] {
        match self {
            Self::Equirectangular => [2, 1],
            Self::Cube => [3, 2],
            Self::Fisheye => [1, 1],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VrConverterError {
    Width,
    Fov,
    Rotation,
}

impl std::fmt::Display for VrConverterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Width => "projection width must be between 256 and 16384",
            Self::Fov => "fisheye field of view must be between 0.01 and 360 degrees",
            Self::Rotation => "projection rotation must be finite",
        })
    }
}
impl std::error::Error for VrConverterError {}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VrConverterGrade {
    input: VrProjection,
    output: VrProjection,
    layout: VrFrameLayout,
    extent: EffectFrameExtent,
    lens: f32,
    rotation: [Vector; 3],
}

impl Hash for VrConverterGrade {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.extent.hash(state);
        for f in self.gpu_controls().into_iter().flatten() {
            if f == 0. { 0u32 } else { f.to_bits() }.hash(state)
        }
    }
}

impl VrConverterGrade {
    /// Width is that of the complete frame. Each eye retains its original
    /// packing. Integer rounding is applied once at the frame boundary.
    pub fn new(
        input: VrProjection,
        output: VrProjection,
        layout: VrFrameLayout,
        width: u32,
        fov: f32,
        orientation: [f32; 3],
        inverse: bool,
    ) -> Result<Self, VrConverterError> {
        if !(256..=16384).contains(&width) {
            return Err(VrConverterError::Width);
        }
        if !(0.01..=360.).contains(&fov) {
            return Err(VrConverterError::Fov);
        }
        let [mut w, mut h] = output.ratio();
        match layout {
            VrFrameLayout::Monoscopic => {}
            VrFrameLayout::SideBySide => w *= 2,
            VrFrameLayout::OverUnder => h *= 2,
        }
        let extent = EffectFrameExtent::new(width, (width * h + w / 2) / w);
        let [pitch, yaw, roll] = orientation.map(f64::from);
        let sphere = VrRotateSphereGrade::new(360., 180., pitch, yaw, roll, layout, inverse)
            .map_err(|_| VrConverterError::Rotation)?;
        // Exact cardinal rotations must resolve face ties identically.
        let rotation = sphere
            .sampling_matrix()
            .map(|row| row.map(|x| if x.abs() < 1.0e-14 { 0. } else { x as f32 }));
        Ok(Self {
            input,
            output,
            layout,
            extent,
            lens: fov / 360.,
            rotation,
        })
    }

    pub const fn output_extent(self) -> EffectFrameExtent {
        self.extent
    }

    pub fn minimum_input_extent(self) -> EffectFrameExtent {
        let [mut w, mut h] = if self.input == VrProjection::Cube {
            [3, 2]
        } else {
            [1, 1]
        };
        match self.layout {
            VrFrameLayout::Monoscopic => {}
            VrFrameLayout::OverUnder => h *= 2,
            VrFrameLayout::SideBySide => w *= 2,
        }
        EffectFrameExtent::new(w, h)
    }

    pub fn accepts_input(self, source: EffectFrameExtent) -> bool {
        let size = [source.width(), source.height()];
        // Integer atlas splits and the signed half-texel offsets must fit.
        size.iter().all(|&n| n <= 1 << 23)
            && Rect::eyes(size, self.layout).iter().all(|eye| eye.valid(self.input.into()))
    }

    pub fn gpu_controls(self) -> [[f32; 4]; 4] {
        let [a, b, c] = self.rotation.map(|[x, y, z]| [x, y, z, 0.]);
        [
            a,
            b,
            c,
            [
                self.input as u32 as f32,
                self.output as u32 as f32,
                self.layout.code(),
                self.lens,
            ],
        ]
    }

    fn direct(self, extent: EffectFrameExtent) -> bool {
        self.input == self.output
            && self.extent == extent
            && self.rotation == [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]]
    }

    fn direction(self, tile: Rect, at: [i32; 2]) -> Option<Vector> {
        let ray = match self.output {
            VrProjection::Cube => tile.cube_ray(at),
            VrProjection::Equirectangular => {
                let [lon, y] = tile.plane(at);
                let [sx, cx] = angles::sin_cos(lon);
                let [sy, cy] = angles::sin_cos(-0.5 * y);
                [sx * cy, sy, cx * cy]
            }
            VrProjection::Fisheye => {
                let [x, y] = tile.plane(at);
                let r2 = x * x + y * y;
                if r2 > 1. {
                    return None;
                }
                if r2 == 0. {
                    [0., 0., 1.]
                } else {
                    let r = r2.sqrt();
                    let [s, c] = angles::sin_cos(r * self.lens);
                    let gain = s / r;
                    [x * gain, -y * gain, c]
                }
            }
        };
        Some(self.rotation.map(|[a, b, c]| (a * ray[0] + b * ray[1]) + c * ray[2]))
    }
}
