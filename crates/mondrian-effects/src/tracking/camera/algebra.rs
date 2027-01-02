//! Tiny bounded systems only. Keep the 3D reconstruction independent of a
//! platform linear algebra backend and deterministic for identical inputs.
use glam::{DMat3, DVec3};

type Square<const N: usize> = [[f64; N]; N];

pub(super) fn accumulate<const N: usize>(normal: &mut Square<N>, a: [f64; N], weight: f64) {
    for (i, &v) in a.iter().enumerate() {
        for (j, &u) in a[..=i].iter().enumerate() {
            normal[i][j] += weight * v * u;
            normal[j][i] = normal[i][j];
        }
    }
}

/// Cyclic Jacobi for a real symmetric matrix. Eigenvectors are stored as
/// rows in ascending eigenvalue order. Never use an unconverged nullspace.
pub(super) fn eigen<const N: usize>(mut a: Square<N>) -> Option<([f64; N], Square<N>)> {
    let mut vectors = [[0.; N]; N];
    let mut norm = 0.0f64;
    for (i, row) in vectors.iter_mut().enumerate() {
        row[i] = 1.;
        norm = norm.max(a[i][i].abs());
    }
    if !norm.is_finite() || norm == 0. {
        return None;
    }
    let limit = norm * 2e-15;
    for _ in 0..48 {
        let mut done = true;
        for p in 0..N {
            for q in p + 1..N {
                let off = a[p][q];
                if off.abs() <= limit {
                    continue;
                }
                done = false;
                let tau = (a[q][q] - a[p][p]) / (2. * off);
                let t = tau.signum() / (tau.abs() + tau.hypot(1.));
                let c = 1. / t.hypot(1.);
                let s = c * t;
                a[p][p] -= t * off;
                a[q][q] += t * off;
                a[p][q] = 0.;
                a[q][p] = 0.;
                for k in 0..N {
                    if k != p && k != q {
                        let (x, y) = (a[k][p], a[k][q]);
                        a[k][p] = c * x - s * y;
                        a[k][q] = s * x + c * y;
                        a[p][k] = a[k][p];
                        a[q][k] = a[k][q];
                    }
                    let (x, y) = (vectors[p][k], vectors[q][k]);
                    vectors[p][k] = c * x - s * y;
                    vectors[q][k] = s * x + c * y;
                }
            }
        }
        if done {
            let mut order: [usize; N] = std::array::from_fn(|i| i);
            order.sort_unstable_by(|&i, &j| a[i][i].total_cmp(&a[j][j]));
            return Some((order.map(|i| a[i][i]), order.map(|i| vectors[i])));
        }
    }
    None
}

pub(super) fn orthogonal(a: DVec3, b: DVec3) -> Option<DMat3> {
    let x = a.try_normalize()?;
    let z = x.cross(b).try_normalize()?;
    Some(DMat3::from_cols(x, z.cross(x), z))
}

pub(super) struct Normal<const N: usize> {
    a: Square<N>,
    rhs: [f64; N],
}

impl<const N: usize> Normal<N> {
    pub(super) fn new() -> Self {
        Self { a: [[0.; N]; N], rhs: [0.; N] }
    }
    pub(super) fn add(&mut self, jacobian: [f64; N], target: f64, weight: f64) {
        accumulate(&mut self.a, jacobian, weight);
        for (b, j) in self.rhs.iter_mut().zip(jacobian) {
            *b += weight * j * target;
        }
    }

    /// Diagonal equilibration and a relative pivot floor reject
    /// rank-deficient fits even when parameter scales differ greatly.
    pub(super) fn solve(self) -> Option<[f64; N]> {
        let mut rhs = self.rhs;
        let mut l = [[0.; N]; N];
        let norm: [f64; N] = std::array::from_fn(|i| self.a[i][i].sqrt());
        for i in 0..N {
            if !norm[i].is_finite() || norm[i] < 1e-12 {
                return None;
            }
            rhs[i] /= norm[i];
            for j in 0..=i {
                let mut v = self.a[i][j] / (norm[i] * norm[j]);
                for (&x, &y) in l[i][..j].iter().zip(&l[j]) {
                    v -= x * y;
                }
                if i == j {
                    if v <= 1e-10 {
                        return None;
                    }
                    l[i][i] = v.sqrt();
                } else {
                    l[i][j] = v / l[j][j];
                    rhs[i] -= l[i][j] * rhs[j];
                }
            }
            rhs[i] /= l[i][i];
        }
        for i in (0..N).rev() {
            for j in i + 1..N {
                rhs[i] -= l[j][i] * rhs[j];
            }
            rhs[i] /= l[i][i];
        }
        for (v, d) in rhs.iter_mut().zip(norm) {
            *v /= d;
        }
        rhs.iter().all(|v| v.is_finite()).then_some(rhs)
    }
}

/// Reproducible consensus subsets without replacement or retry loops.
pub(super) struct Sampler(u64);
impl Sampler {
    pub(super) fn new() -> Self {
        Self(0x52dce729_7d39a76d)
    }
    pub(super) fn indices<const N: usize>(&mut self, n: usize) -> [usize; N] {
        debug_assert!(n >= N);
        let mut subset = [0; N];
        for i in 0..N {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            let end = n - N + i;
            let v = (self.0 % (end + 1) as u64) as usize;
            subset[i] = if subset[..i].contains(&v) { end } else { v };
        }
        subset
    }
}

pub(super) fn median(values: &mut [f64]) -> f64 {
    let half = values.len() / 2;
    *values.select_nth_unstable_by(half, f64::total_cmp).1
}
