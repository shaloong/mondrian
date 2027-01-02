use super::Grid;
use crate::motion_warp::{EDGE_SQUARED_FLOOR, MIN_AREA_RATIO};
use glam::DVec2;

/// Coefficients of a quadratic in the Bernstein basis over a key interval.
/// Terms are (1-t)², 2t(1-t) and t², respectively.
#[derive(Clone, Copy)]
struct Quadratic(f64, f64, f64);

impl Quadratic {
    fn positive_above(self, scale: Self) -> bool {
        let limit = f64::from(MIN_AREA_RATIO);
        let a = self.0 - limit * scale.0;
        let b = self.1 - limit * scale.1;
        let c = self.2 - limit * scale.2;
        // At positive endpoints the only possible interior zero occurs
        // when the mixed term is negative and b² >= ac. Dividing by
        // (1-t)² reduces this to a + 2b*x + c*x² with x=t/(1-t) >= 0.
        a > 0. && c > 0. && (b >= 0. || b * b < a * c)
    }
}

#[derive(Clone, Copy)]
struct Edge(DVec2, DVec2);

impl Edge {
    fn length_squared(self) -> Quadratic {
        Quadratic(
            self.0.length_squared(),
            self.0.dot(self.1),
            self.1.length_squared(),
        )
    }
    fn determinant(self, other: Self, sign: f64) -> Quadratic {
        Quadratic(
            sign * self.0.perp_dot(other.0),
            sign * 0.5 * (self.0.perp_dot(other.1) + self.1.perp_dot(other.0)),
            sign * self.1.perp_dot(other.1),
        )
    }
}

/// A bilinear patch has an affine spatial determinant. Check all four
/// corners across time against the exact same edge-relative floor as
/// MotionWarpGrade::surface. No temporal sub-sampling is needed.
pub(super) fn invertible(start: &Grid, end: &Grid) -> bool {
    if start == end {
        return true;
    }
    let points = |grid: &Grid| grid.map(|p| DVec2::from_array(p.map(f64::from)));
    let (p, q) = (points(start), points(end));
    let edge = |i: usize, j: usize| Edge(p[j] - p[i], q[j] - q[i]);
    let sign = (p[1] - p[0]).perp_dot(p[3] - p[0]).signum();
    let floor = f64::from(EDGE_SQUARED_FLOOR);
    for i in [0, 1, 3, 4] {
        let top = edge(i, i + 1);
        let bottom = edge(i + 3, i + 4);
        let left = edge(i, i + 3);
        let right = edge(i + 1, i + 4);
        let bounds = [top, bottom, left, right].map(Edge::length_squared);
        for u in [top, bottom] {
            for v in [left, right] {
                let area = u.determinant(v, sign);
                if !area.positive_above(Quadratic(floor, floor, floor))
                    || !bounds.iter().all(|&bound| area.positive_above(bound))
                {
                    return false;
                }
            }
        }
    }
    true
}
