//! Shared straight-coverage resampler for motion measured in the current
//! full raster. Pixel centers are (index + 0.5) / size on both axes.
mod sphere;
pub use sphere::SphericalCrop;
#[cfg(test)]
mod tests;

use crate::{
    tracking::{rolling::RollingMesh, AnalysisSource},
    EffectFrameExtent,
};
use glam::Vec2;
use std::{
    hash::{Hash, Hasher},
    sync::Arc,
};

/// A malformed or unbounded map never produces a partial render.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MotionWarpError {
    #[error("motion warp requires a finite normalized map")]
    Coordinates,
    #[error("motion warp mesh dimensions or length are invalid")]
    Grid,
    #[error("motion warp mapping is singular, folded or ill-conditioned")]
    Degenerate,
    #[error("motion warp frame length or dimensions are invalid")]
    Frame,
    #[error("motion warp snapshot allocation failed")]
    Allocation,
}

#[derive(Clone, Debug, PartialEq)]
enum Map {
    Sphere {
        matrix: [[f32; 3]; 3],
        span: [f32; 2],
    },
    Offsets {
        size: [u32; 2],
        values: Arc<[[f32; 2]]>,
    },
    Window {
        source: [f32; 4],
        destination: [f32; 4],
    },
    Surface {
        points: [[f32; 2]; 9],
        orientation: f32,
    },
}

/// Immutable inverse map, projected by the tracking or reframing owner.
#[derive(Clone, Debug, PartialEq)]
pub struct MotionWarpGrade {
    map: Map,
    identity: bool,
    source: Option<AnalysisSource>,
}

fn coordinate(v: f64) -> Result<f32, MotionWarpError> {
    if v.abs() <= 10_000. {
        Ok(v as f32)
    } else {
        Err(MotionWarpError::Coordinates)
    }
}

fn rect(bounds: [f64; 4]) -> Result<[f32; 4], MotionWarpError> {
    let [x, y, right, bottom] = bounds.map(coordinate);
    let r = [x?, y?, right?, bottom?];
    if r[2] - r[0] < 1e-6 || r[3] - r[1] < 1e-6 {
        return Err(MotionWarpError::Degenerate);
    }
    Ok(r)
}

pub(crate) const MIN_AREA_RATIO: f32 = 1e-5;
pub(crate) const EDGE_SQUARED_FLOOR: f32 = 1e-8;

fn orientation([a, b, c, d]: [Vec2; 4]) -> Result<f32, MotionWarpError> {
    // The determinant is affine on a bilinear patch. Its extrema occur
    // at corners. Reject slivers relative to their longest edge.
    let horizontal = [b - a, d - c];
    let vertical = [c - a, d - b];
    let longest = horizontal
        .into_iter()
        .chain(vertical)
        .map(Vec2::length_squared)
        .fold(0., f32::max);
    let sign = horizontal[0].perp_dot(vertical[0]).signum();
    for u in horizontal {
        for v in vertical {
            if sign * u.perp_dot(v) <= MIN_AREA_RATIO * longest.max(EDGE_SQUARED_FLOOR) {
                return Err(MotionWarpError::Degenerate);
            }
        }
    }
    Ok(sign)
}

impl MotionWarpGrade {
    /// Vertex displacements are destination-to-source offsets in UV units.
    pub fn rolling(mesh: RollingMesh) -> Result<Self, MotionWarpError> {
        let RollingMesh { size, offsets } = mesh;
        let [nx, ny] = size.map(|n| n as usize);
        if !(2..=65).contains(&nx) || !(2..=65).contains(&ny) || offsets.len() != nx * ny {
            return Err(MotionWarpError::Grid);
        }
        if offsets.iter().flatten().any(|v| !v.is_finite() || v.abs() > 2.) {
            return Err(MotionWarpError::Coordinates);
        }
        let scale = Vec2::new((nx - 1) as f32, (ny - 1) as f32);
        let at = |i: usize| {
            Vec2::new((i % nx) as f32, (i / nx) as f32) + Vec2::from_array(offsets[i]) * scale
        };
        for y in 0..ny - 1 {
            for x in 0..nx - 1 {
                let i = y * nx + x;
                if orientation([i, i + 1, i + nx, i + nx + 1].map(at))? < 0. {
                    return Err(MotionWarpError::Degenerate);
                }
            }
        }
        let identity = offsets.iter().flatten().all(|v| *v == 0.);
        Ok(Self {
            map: Map::Offsets { size, values: offsets.into() },
            identity,
            source: None,
        })
    }

    /// Both rectangles are [left, top, right, bottom], in frame-edge UV.
    pub fn reframe(source: [f64; 4], destination: [f64; 4]) -> Result<Self, MotionWarpError> {
        let source = rect(source)?;
        let destination = rect(destination)?;
        let identity = source == destination
            && source[0] <= 0.
            && source[1] <= 0.
            && source[2] >= 1.
            && source[3] >= 1.;
        Ok(Self {
            map: Map::Window { source, destination },
            identity,
            source: None,
        })
    }

    /// Four bilinear cells from a 3×3 row-major control lattice. The
    /// destination may extend beyond the frame or be globally mirrored.
    pub fn surface(output: [[f64; 2]; 9]) -> Result<Self, MotionWarpError> {
        let mut points = [[0.; 2]; 9];
        let mut identity = true;
        for (i, [x, y]) in output.into_iter().enumerate() {
            points[i] = [coordinate(x)?, coordinate(y)?];
            identity &= points[i] == [(i % 3) as f32 * 0.5, (i / 3) as f32 * 0.5];
        }
        let mut sign = 0.;
        for i in [0, 1, 3, 4] {
            let quad = [i, i + 1, i + 3, i + 4].map(|j| Vec2::from_array(points[j]));
            let current = orientation(quad)?;
            if i != 0 && sign != current {
                return Err(MotionWarpError::Degenerate);
            }
            sign = current;
        }
        Ok(Self {
            map: Map::Surface { points, orientation: sign },
            identity,
            source: None,
        })
    }

    pub fn with_source(mut self, source: AnalysisSource) -> Self {
        self.source = Some(source);
        self
    }

    pub fn source(&self) -> Option<AnalysisSource> {
        self.source
    }
    pub fn is_identity(&self) -> bool {
        self.identity
    }

    pub fn retained_bytes(&self) -> usize {
        match &self.map {
            Map::Offsets { values, .. } => size_of_val(values.as_ref()),
            _ => 0,
        }
    }

    pub fn estimated_cost(&self) -> u32 {
        if self.identity {
            0
        } else {
            match self.map {
                Map::Offsets { .. } => 30,
                Map::Window { .. } => 16,
                Map::Surface { .. } => 78,
                Map::Sphere { .. } => 118,
            }
        }
    }

    /// Extra CPU memory, one full premultiplied snapshot at most.
    pub fn scratch_bytes(&self, extent: EffectFrameExtent) -> Option<usize> {
        if self.identity {
            return Some(0);
        }
        (extent.width() as usize)
            .checked_mul(extent.height() as usize)?
            .checked_mul(size_of::<[f32; 4]>())
    }

    /// Immutable vertices for the device. Keep one valid slot even when
    /// the crop path needs only its uniform.
    pub fn gpu_points(&self) -> &[[f32; 2]] {
        match &self.map {
            Map::Offsets { values, .. } => values,
            Map::Window { .. } | Map::Sphere { .. } => &[[0.; 2]],
            Map::Surface { points, .. } => points,
        }
    }

    pub fn gpu_payload_bytes(&self) -> u64 {
        (size_of_val(self.gpu_points()) + size_of::<[[f32; 4]; 3]>()) as u64
    }

    /// Uniform and storage layouts also consumed by motion_warp.wgsl.
    pub fn gpu_controls(&self, extent: EffectFrameExtent) -> [[f32; 4]; 3] {
        if self.identity {
            return [[0.; 4]; 3];
        }
        match self.map {
            Map::Offsets { size: [nx, ny], .. } => {
                [[1., nx as f32, ny as f32, 0.], [0.; 4], [0.; 4]]
            }
            Map::Window { source: s, destination: d } => {
                let w = extent.width() as f32;
                let h = extent.height() as f32;
                let sx = (s[2] - s[0]) / (d[2] - d[0]);
                let sy = (s[3] - s[1]) / (d[3] - d[1]);
                [
                    [2., 0., 0., 0.],
                    [d[0] * w, d[1] * h, d[2] * w, d[3] * h],
                    [
                        ((f64::from(s[0]) - f64::from(sx) * f64::from(d[0])) * f64::from(w)
                            + 0.5 * (f64::from(sx) - 1.)) as f32,
                        ((f64::from(s[1]) - f64::from(sy) * f64::from(d[1])) * f64::from(h)
                            + 0.5 * (f64::from(sy) - 1.)) as f32,
                        sx,
                        sy,
                    ],
                ]
            }
            Map::Surface { orientation, .. } => [[3., 0., 0., orientation], [0.; 4], [0.; 4]],
            Map::Sphere {
                matrix: [[a, b, c], [d, e, f], [g, i, j]],
                span: [w, h],
            } => [[4., w, h, a], [b, c, d, e], [f, g, i, j]],
        }
    }

    pub fn hash_state(&self, state: &mut impl Hasher) {
        let component = |v: f32| if v == 0. { 0 } else { v.to_bits() };
        // Hash the original geometry. A unit-grid translation can round
        // equal for two windows which differ on a larger raster.
        match &self.map {
            Map::Offsets { size, values } => {
                1u8.hash(state);
                size.hash(state);
                for v in values.iter() {
                    v.map(component).hash(state);
                }
            }
            Map::Window { source, destination } => {
                2u8.hash(state);
                source.map(component).hash(state);
                destination.map(component).hash(state);
            }
            Map::Sphere { matrix, span } => {
                4u8.hash(state);
                span.map(component).hash(state);
                for row in matrix {
                    row.map(component).hash(state);
                }
            }
            Map::Surface { points, .. } => {
                3u8.hash(state);
                for v in points {
                    v.map(component).hash(state);
                }
            }
        }
    }
}

fn inverse_cell(p: Vec2, [a, b, c, d]: [Vec2; 4], sign: f32) -> Option<Vec2> {
    // Always orient a shared edge in the same direction on both cells,
    // so an exactly-on-the-seam sample cannot fall into a numerical crack.
    let cross = |v: Vec2, w: Vec2| v.x * w.y - v.y * w.x;
    if sign * cross(b - a, p - a) < 0.
        || sign * cross(d - c, p - c) > 0.
        || sign * cross(c - a, p - a) > 0.
        || sign * cross(d - b, p - b) < 0.
    {
        return None;
    }
    let u = b - a;
    let v = c - a;
    let w = (d - c) - u;
    let q = p - a;
    // A*s² + B*s - K = 0. Its derivative is the Jacobian at
    // the solution, so orientation selects the root unambiguously.
    let aa = cross(u, w);
    let bb = cross(u, v) - cross(q, w);
    let k = cross(q, v);
    let root = sign * (bb * bb + (4. * aa) * k).max(0.).sqrt();
    let s = if sign * bb >= 0. {
        if bb + root == 0. {
            return None;
        }
        (2. * k) / (bb + root)
    } else {
        if aa == 0. {
            return None;
        }
        (root - bb) / (2. * aa)
    }
    .clamp(0., 1.);
    let column = v + w * s;
    let rhs = q - u * s;
    let axis = usize::from(column.x.abs() < column.y.abs());
    if column[axis] == 0. {
        return None;
    }
    let t = (rhs[axis] / column[axis]).clamp(0., 1.);
    Some(Vec2::new(s, t))
}

struct Raster<'a> {
    controls: [[f32; 4]; 3],
    points: &'a [[f32; 2]],
    size: Vec2,
}

impl Raster<'_> {
    fn source(&self, p: Vec2) -> Option<Vec2> {
        let [[kind, nx, ny, sign], window, projection] = self.controls;
        let point = |i: usize| Vec2::from_array(self.points[i]);
        let center = p + Vec2::splat(0.5);
        let source = match kind as u32 {
            1 => {
                let scale = Vec2::new(nx - 1., ny - 1.);
                let grid = center / self.size * scale;
                let cell = grid.floor().min(scale - Vec2::ONE);
                let t = grid - cell;
                let stride = nx as usize;
                let i = cell.y as usize * stride + cell.x as usize;
                let row = |index| point(index) * (1. - t.x) + point(index + 1) * t.x;
                let delta = row(i) * (1. - t.y) + row(i + stride) * t.y;
                p + delta * self.size
            }
            2 => {
                let [l, t, r, b] = window;
                if center.x < l || center.y < t || center.x >= r || center.y >= b {
                    return None;
                }
                let [x, y, sx, sy] = projection;
                Vec2::new(x, y) + p * Vec2::new(sx, sy)
            }
            3 => {
                let uv = center / self.size;
                for i in [0, 1, 3, 4] {
                    if let Some(st) = inverse_cell(uv, [i, i + 1, i + 3, i + 4].map(point), sign) {
                        let base = Vec2::new((i % 3) as f32, (i / 3) as f32);
                        return Some((base + st) * 0.5 * self.size - Vec2::splat(0.5));
                    }
                }
                return None;
            }
            4 => {
                return Some(sphere::position(
                    center / self.size,
                    self.size,
                    self.controls,
                ))
            }
            _ => return Some(p),
        };
        (source.min_element() >= -0.5 && source.cmple(self.size - Vec2::splat(0.5)).all())
            .then_some(source)
    }
}

fn sample(plane: &[[f32; 4]], size: Vec2, p: Vec2, wrap_x: bool) -> [f32; 4] {
    let p = Vec2::new(
        if wrap_x {
            p.x
        } else {
            p.x.clamp(0., size.x - 1.)
        },
        p.y.clamp(0., size.y - 1.),
    );
    let origin = p.floor();
    let t = p - origin;
    let (x, y) = (origin.x as usize, origin.y as usize);
    let (width, height) = (size.x as usize, size.y as usize);
    let x = if origin.x < 0. { width - 1 } else { x };
    let next_x = if x + 1 < width {
        x + 1
    } else if wrap_x {
        0
    } else {
        x
    };
    let next_y = (y + 1).min(height - 1);
    let row = |j: usize, c: usize| {
        plane[j * width + x][c] * (1. - t.x) + plane[j * width + next_x][c] * t.x
    };
    let channel = |c| row(y, c) * (1. - t.y) + row(next_y, c) * t.y;
    let a = channel(3);
    if a <= 0. {
        return [0.; 4];
    }
    [channel(0) / a, channel(1) / a, channel(2) / a, a]
}

/// Render the inverse map on a complete scene-linear, straight-alpha frame.
pub fn motion_warp_frame_f32(
    frame: &mut [[f32; 4]],
    extent: EffectFrameExtent,
    grade: &MotionWarpGrade,
) -> Result<(), MotionWarpError> {
    apply_motion_warp_controlled(frame, extent, grade, &mut || Ok(()))
}

pub(crate) fn apply_motion_warp_controlled<E: From<MotionWarpError>>(
    frame: &mut [[f32; 4]],
    extent: EffectFrameExtent,
    grade: &MotionWarpGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    let (w, h) = (extent.width() as usize, extent.height() as usize);
    if w.checked_mul(h) != Some(frame.len()) || w.max(h) > 1 << 22 {
        return Err(MotionWarpError::Frame.into());
    }
    checkpoint()?;
    if frame.is_empty() || grade.is_identity() {
        return Ok(());
    }
    let raster = Raster {
        controls: grade.gpu_controls(extent),
        points: grade.gpu_points(),
        size: Vec2::new(w as f32, h as f32),
    };
    let mut snapshot = Vec::new();
    snapshot
        .try_reserve_exact(frame.len())
        .map_err(|_| MotionWarpError::Allocation)?;
    for block in frame.chunks(4096) {
        checkpoint()?;
        snapshot.extend(block.iter().map(|&[r, g, b, a]| {
            let a = a.clamp(0., 1.);
            [r * a, g * a, b * a, a]
        }));
    }
    for (y, row) in frame.chunks_exact_mut(w).enumerate() {
        checkpoint()?;
        for (x, pixel) in row.iter_mut().enumerate() {
            let Some(p) = raster.source(Vec2::new(x as f32, y as f32)) else {
                *pixel = [0.; 4];
                continue;
            };
            *pixel = sample(
                &snapshot,
                raster.size,
                p,
                matches!(grade.map, Map::Sphere { .. }),
            );
        }
    }
    Ok(())
}
