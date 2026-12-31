//! Visualize raw file values in the destination scene-linear domain.
//! This stage authors coverage independently of the primary color and alpha.
use super::{NativeGrid, PlaneKind};
use crate::{adjustment::EffectRasterRegion, AuxiliaryFloatFrame, AuxiliarySampling};
use std::hash::{Hash, Hasher};

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ChannelExtractError {
    #[error("channel extraction requires finite black and white points")]
    NonFiniteLevel,
    #[error("ID extraction reads the ID alone, without a coverage channel")]
    UnexpectedCoverage,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChannelExtractGrade {
    plane: PlaneKind,
    black: f32,
    white: f32,
    antialias: bool,
    clamp: bool,
    invert: bool,
}

impl Hash for ChannelExtractGrade {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.plane.hash(state);
        self.gpu_controls().hash(state);
    }
}

impl ChannelExtractGrade {
    pub fn new(
        plane: PlaneKind,
        black: f32,
        white: f32,
        antialias: bool,
        clamp: bool,
        invert: bool,
    ) -> Result<Self, ChannelExtractError> {
        if !black.is_finite() || !white.is_finite() {
            return Err(ChannelExtractError::NonFiniteLevel);
        }
        if matches!(
            plane,
            PlaneKind::ObjectId { coverage: true } | PlaneKind::MaterialId { coverage: true }
        ) {
            return Err(ChannelExtractError::UnexpectedCoverage);
        }
        Ok(Self {
            plane,
            antialias,
            clamp,
            invert,
            black: if black == 0. { 0. } else { black },
            white: if white == 0. { 0. } else { white },
        })
    }

    pub const fn plane(self) -> PlaneKind {
        self.plane
    }
    pub const fn sampling(self) -> AuxiliarySampling {
        AuxiliarySampling::PRIMARY_GRID_NEAREST_CLAMP
    }
    pub const fn required_input_halo_pixels(self) -> u32 {
        self.antialias as u32
    }
    pub const fn estimated_cost(self) -> u32 {
        if self.antialias {
            45
        } else {
            5
        }
    }

    pub fn gpu_controls(self) -> [[u32; 4]; 2] {
        let channel = match self.plane {
            PlaneKind::Depth => 0,
            PlaneKind::TextureUv => 1,
            PlaneKind::SurfaceNormal => 2,
            PlaneKind::Coverage => 3,
            PlaneKind::BackgroundRgb => 4,
            PlaneKind::ObjectId { .. } | PlaneKind::MaterialId { .. } => 5,
            PlaneKind::Velocity => 6,
        };
        [
            [
                channel,
                self.black.to_bits(),
                self.white.to_bits(),
                u32::from(self.invert),
            ],
            [u32::from(self.antialias), u32::from(self.clamp), 0, 0],
        ]
    }

    fn depth(self, z: f32) -> f32 {
        if self.black == self.white {
            return f32::from((z >= self.white) != self.invert);
        }
        let (b, w) = if self.invert {
            (self.white, self.black)
        } else {
            (self.black, self.white)
        };
        if z == b {
            return 0.;
        }
        if z == w {
            return 1.;
        }
        if self.clamp {
            if (z < b) == (w > b) {
                return 0.;
            }
            if (z > w) == (w > b) {
                return 1.;
            }
        }
        // Normalize extreme pairs independently. A common scale for all
        // three can silently flush a narrow, representable level range.
        let (n, ns) = difference(z, b);
        let (d, ds) = difference(w, b);
        let n = if d < 0. { -n } else { n };
        let d = d.abs();
        if ns == ds {
            return (n / d).clamp(f32::MIN, f32::MAX);
        }
        (f64::from(n) / f64::from(d) * 2_f64.powi(ns - ds))
            .clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32
    }

    fn map(self, [x, y, z, valid]: [f32; 4], [width, height]: [u32; 2]) -> Option<[f32; 3]> {
        if valid != 1. || !(x.is_finite() && y.is_finite() && z.is_finite()) {
            return None;
        }
        let rgb = match self.plane {
            PlaneKind::Depth if x >= 0. && y == 0. && z == 0. => [self.depth(x); 3],
            PlaneKind::TextureUv if z == 0. => [x, y, 0.],
            PlaneKind::SurfaceNormal => [x, y, z].map(|v| v * 0.5 + 0.5),
            PlaneKind::Coverage if (0. ..=1.).contains(&x) && y == 0. && z == 0. => [x; 3],
            PlaneKind::BackgroundRgb => [x, y, z],
            PlaneKind::Velocity if z == 0. => [
                x / width as f32 * 0.5 + 0.5,
                y / height as f32 * 0.5 + 0.5,
                0.,
            ],
            PlaneKind::ObjectId { .. } | PlaneKind::MaterialId { .. }
                if x == f32::from(x as u16) && y == f32::from(y as u16) =>
            {
                id_color(x as u32 | ((y as u32) << 16))
            }
            _ => return None,
        };
        Some(if self.clamp {
            rgb.map(|v| v.clamp(0., 1.))
        } else {
            rgb
        })
    }
}

fn difference(a: f32, b: f32) -> (f32, i32) {
    let large = a.abs().max(b.abs()).to_bits();
    if large < 0x20000000 {
        let up = f32::from_bits(191 << 23);
        (a * up - b * up, -64)
    } else if large > 0x5f800000 {
        let down = f32::from_bits(63 << 23);
        (a * down - b * down, 64)
    } else {
        (a - b, 0)
    }
}

// Diffuse all 32 input bits into a stable display color. The data plane
// itself remains lossless and the integer matte never uses this palette.
fn id_color(mut id: u32) -> [f32; 3] {
    id ^= id >> 16;
    id = id.wrapping_mul(0x7feb352d);
    id ^= id >> 15;
    id = id.wrapping_mul(0x846ca68b);
    id ^= id >> 16;
    [0, 8, 16].map(|s| ((id >> s) & 255u32) as f32 / 255.)
}

pub fn channel_extract_frame_f32(
    primary: &mut [[f32; 4]],
    width: u32,
    height: u32,
    plane: AuxiliaryFloatFrame<'_>,
    grade: ChannelExtractGrade,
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
    grade: ChannelExtractGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    let Some(grid) = NativeGrid::new(primary.len(), region, plane) else {
        return Ok(false);
    };
    let sample = |x, y| grade.map(grid.sample(x, y), grid.size());
    let last_x = region.frame_width() - 1;
    let last_y = region.frame_height() - 1;
    for (dy, row) in primary.chunks_mut(region.row_width()).enumerate() {
        let y = region.y() as u32 + dy as u32;
        for (dx, pixel) in row.iter_mut().enumerate() {
            if dx.is_multiple_of(1024) {
                checkpoint()?;
            }
            let x = region.x() as u32 + dx as u32;
            let Some(mut color) = sample(x, y) else {
                *pixel = [0.; 4];
                continue;
            };
            if grade.antialias {
                // Weight before accumulation, so finite HDR values cannot
                // overflow the sum. Omit missing taps, keep invalid centers.
                let mut sum = [0.; 3];
                let mut mass = 0.;
                for (j, wy) in taps(y, last_y) {
                    for (i, wx) in taps(x, last_x) {
                        let tap = if x == i && y == j {
                            Some(color)
                        } else {
                            sample(i, j)
                        };
                        if let Some(v) = tap {
                            let weight = wx * wy;
                            for c in 0..3 {
                                sum[c] += v[c] * weight;
                            }
                            mass += weight;
                        }
                    }
                }
                color = sum.map(|v| (v / mass).clamp(f32::MIN, f32::MAX));
            }
            *pixel = [color[0], color[1], color[2], 1.];
        }
    }
    Ok(true)
}

fn taps(i: u32, last: u32) -> [(u32, f32); 3] {
    [
        (i.saturating_sub(1), 0.25),
        (i, 0.5),
        ((i + 1).min(last), 0.25),
    ]
}
