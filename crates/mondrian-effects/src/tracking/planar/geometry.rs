use super::{PlanarMode, TrackingError};
use crate::tracking::{TrackingTransform, MAX_PROJECTIVE_COORDINATE};
use glam::{DVec2, Vec2};
use serde::{Deserialize, Serialize};

pub(super) const CELLS: [[usize; 4]; 4] = [[0, 1, 4, 3], [1, 2, 5, 4], [3, 4, 7, 6], [4, 5, 8, 7]];
const CORNERS: [usize; 4] = [0, 2, 8, 6];

/// Normalized, row-major lattice. Plane and point modes retain the exact
/// projective images of edge midpoints, not linear averages of the corners.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PlanarPose(pub(super) [[f32; 2]; 9]);

fn area(points: [[f32; 2]; 4]) -> Result<f32, TrackingError> {
    let p = points.map(Vec2::from_array);
    let mut sum = 0.;
    for i in 0..4 {
        let a = p[(i + 1) % 4] - p[i];
        let b = p[(i + 3) % 4] - p[i];
        let cross = a.perp_dot(b);
        if !cross.is_finite()
            || cross < 1e-8
            || cross < 0.02 * (a.length_squared() + b.length_squared())
        {
            return Err(TrackingError::DegenerateTransform);
        }
        sum += cross;
    }
    Ok(sum * 0.25)
}

impl PlanarPose {
    /// Surface corners in TL, TR, BR, BL order.
    pub fn corners(self) -> [[f32; 2]; 4] {
        CORNERS.map(|i| self.0[i])
    }

    /// 3 × 3 surface positions in row-major order.
    pub const fn nodes(&self) -> &[[f32; 2]; 9] {
        &self.0
    }

    pub(super) fn projective(corners: [[f32; 2]; 4]) -> Result<Self, TrackingError> {
        area(corners)?;
        // Unit square to quadrilateral, homogeneous denominator 1 + gu + hv.
        let [a, b, c, d] = corners.map(|p| DVec2::from_array(p.map(f64::from)));
        let x = b - c;
        let y = d - c;
        let z = a - b + c - d;
        let det = x.perp_dot(y);
        let g = z.perp_dot(y) / det;
        let h = x.perp_dot(z) / det;
        let mut nodes = [[0.; 2]; 9];
        for (i, p) in nodes.iter_mut().enumerate() {
            let u = (i % 3) as f64 * 0.5;
            let v = (i / 3) as f64 * 0.5;
            let w = 1. + g * u + h * v;
            if w < 1e-7 {
                return Err(TrackingError::DegenerateTransform);
            }
            *p = ((a + (b * (1. + g) - a) * u + (d * (1. + h) - a) * v) / w).as_vec2().to_array();
        }
        for (i, p) in CORNERS.into_iter().zip(corners) {
            nodes[i] = p;
        }
        let pose = Self(nodes);
        pose.validate()?;
        Ok(pose)
    }

    fn validate(self) -> Result<(), TrackingError> {
        if self
            .0
            .iter()
            .flatten()
            .any(|x| !x.is_finite() || f64::from(x.abs()) > MAX_PROJECTIVE_COORDINATE)
        {
            return Err(TrackingError::DegenerateTransform);
        }
        area(self.corners())?;
        for cell in CELLS {
            area(cell.map(|i| self.0[i]))?;
        }
        // Positive Jacobians on all four bilinear cells imply a consistent
        // local winding. Check that the outer ring is also simple.
        let boundary = [0, 1, 2, 5, 8, 7, 6, 3].map(|i| Vec2::from_array(self.0[i]));
        let separate = |a: Vec2, b: Vec2, c: Vec2, d: Vec2| {
            (b - a).perp_dot(c - a) * (b - a).perp_dot(d - a) > 0.
        };
        for i in 0..8 {
            let (a, b) = (boundary[i], boundary[(i + 1) % 8]);
            for j in i + 2..8 {
                if i == 0 && j == 7 {
                    continue;
                }
                let (c, d) = (boundary[j], boundary[(j + 1) % 8]);
                if a.min(b).cmpgt(c.max(d)).any() || c.min(d).cmpgt(a.max(b)).any() {
                    continue;
                }
                if !separate(a, b, c, d) && !separate(c, d, a, b) {
                    return Err(TrackingError::DegenerateTransform);
                }
            }
        }
        Ok(())
    }

    pub(super) fn replay(
        mode: PlanarMode,
        origin: Self,
        nodes: [[f32; 2]; 9],
    ) -> Result<Self, TrackingError> {
        match mode {
            PlanarMode::Mesh => {
                let pose = Self(nodes);
                pose.validate()?;
                Ok(pose)
            }
            PlanarMode::Point => {
                let dx = Vec2::from_array(nodes[0]) - Vec2::from_array(origin.0[0]);
                let pose = Self(origin.0.map(|p| (Vec2::from_array(p) + dx).to_array()));
                pose.validate()?;
                Ok(pose)
            }
            PlanarMode::Plane => Self::projective(Self(nodes).corners()),
        }
    }

    pub(super) fn transform(self, t: TrackingTransform) -> Result<Self, TrackingError> {
        let mut nodes = self.0;
        for p in &mut nodes {
            *p = t.transform_point(Vec2::from_array(*p))?.to_array();
        }
        Ok(Self(nodes))
    }

    pub(super) fn validate_step(
        self,
        request: &super::PlanarRequest,
        origin: Self,
        previous: Self,
        raster: [u32; 2],
    ) -> Result<(), TrackingError> {
        self.validate()?;
        let expected = Self::replay(request.mode, origin, self.0)?;
        // Translation has no extrapolation. Projected edge nodes may lie
        // beyond the measured image support, but not arbitrarily far away.
        let extrapolation = if request.mode == PlanarMode::Point {
            1.
        } else {
            2.5
        };
        let limit = extrapolation * f32::from(request.search_radius()) + 0.01;
        let size = Vec2::from_array(raster.map(|x| x as f32));
        for (p, q) in self.0.into_iter().zip(previous.0) {
            let shift = (Vec2::from_array(p) - Vec2::from_array(q)) * size;
            if shift.abs().max_element() > limit {
                return Err(TrackingError::LowConfidence);
            }
        }
        for (a, b) in self.0.iter().flatten().zip(expected.0.iter().flatten()) {
            if (a - b).abs() > 2e-6 {
                return Err(TrackingError::DegenerateTransform);
            }
        }
        for cell in CELLS {
            let size = |pose: Self| area(cell.map(|i| pose.0[i]));
            let factor = size(self)? / size(previous)?;
            if !(0.45..=2.2).contains(&factor) {
                return Err(TrackingError::DegenerateTransform);
            }
        }
        Ok(())
    }

    pub(super) fn survey(self, expansion: f32) -> [Vec2; 4] {
        let corners = self.corners().map(Vec2::from_array);
        let center = corners.iter().copied().sum::<Vec2>() * 0.25;
        corners.map(|p| center + (p - center) * (1. + 0.01 * expansion))
    }

    // Invert the previous deformed cell, not the undecorated unit square.
    // Jacobian sign and non-collapse were checked when the pose was sealed.
    pub(super) fn weights(self, p: DVec2) -> Option<(usize, [f64; 9])> {
        for (index, cell) in CELLS.into_iter().enumerate() {
            let q = cell.map(|i| DVec2::from_array(self.0[i].map(f64::from)));
            if (0..4).any(|i| (q[(i + 1) % 4] - q[i]).perp_dot(p - q[i]) < -1e-10) {
                continue;
            }
            let [a, b, c, d] = q;
            let e = b - a;
            let f = d - a;
            let g = a - b + c - d;
            let (mut u, mut v) = (0.5, 0.5);
            for _ in 0..10 {
                let err = (p - a) - e * u - f * v - g * (u * v);
                if err.length_squared() < 1e-20 {
                    break;
                }
                let du = e + g * v;
                let dv = f + g * u;
                let det = du.perp_dot(dv);
                if det <= 1e-12 {
                    return None;
                }
                u += err.perp_dot(dv) / det;
                v += du.perp_dot(err) / det;
            }
            if !(-1e-6..=1.000001).contains(&u)
                || !(-1e-6..=1.000001).contains(&v)
                || (a + e * u + f * v + g * (u * v) - p).length_squared() > 1e-14
            {
                return None;
            }
            let mut weights = [0.; 9];
            for (i, w) in
                cell.into_iter().zip([(1. - u) * (1. - v), u * (1. - v), u * v, (1. - u) * v])
            {
                weights[i] = w;
            }
            return Some((index, weights));
        }
        None
    }
}
