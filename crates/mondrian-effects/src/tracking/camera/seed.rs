//! Calibrated two-view initialization up to a common scale.
use super::{
    algebra::{accumulate, eigen, median, orthogonal, Normal, Sampler},
    check,
    pairs::{Pair, Stereo},
    Degeneracy, Input, Pose, Result, TrackId, MAX_ERROR, MIN_POINTS,
};
use glam::{DMat3, DQuat, DVec2, DVec3};
use std::ops::Range;

const MIN_ANGLE: f64 = 0.005; // radians per triangulated point
const MIN_MEDIAN: f64 = 0.0175;

pub(super) struct Seed {
    pub frame: usize,
    pub pose: Pose,
    pub points: Vec<(TrackId, DVec3)>,
    pub angle: f64,
}

impl Stereo {
    fn dominant_homography(&self) -> bool {
        let mut rng = Sampler::new();
        let n = self.pairs.len();
        for _ in 0..48 {
            let mut fit = Normal::<8>::new();
            for i in rng.indices::<4>(n) {
                let p = self.pairs[i];
                let [x, y] = p.a.truncate().to_array();
                let [u, v] = p.b.truncate().to_array();
                fit.add([x, y, 1., 0., 0., 0., -x * u, -y * u], u, 1.);
                fit.add([0., 0., 0., x, y, 1., -x * v, -y * v], v, 1.);
            }
            let Some([a, b, c, d, e, f, g, h]) = fit.solve() else {
                continue;
            };
            let count = self
                .pairs
                .iter()
                .filter(|p| {
                    let v = p.a;
                    let dxy = DVec2::new(a * v.x + b * v.y + c, d * v.x + e * v.y + f)
                        / (g * v.x + h * v.y + 1.)
                        - p.b.truncate();
                    (dxy * self.right.focal).length_squared() <= MAX_ERROR * MAX_ERROR
                })
                .count();
            if n - count < 4 || count * 6 >= n * 5 {
                return true;
            }
        }
        false
    }

    fn conditioned(&self, left: bool) -> Option<DMat3> {
        let ray = |p: &Pair| if left { p.a } else { p.b };
        let n = self.pairs.len() as f64;
        let mean = self.pairs.iter().map(ray).sum::<DVec3>() / n;
        let variance = self.pairs.iter().map(|p| (ray(p) - mean).length_squared()).sum::<f64>() / n;
        if variance < 1e-12 {
            return None;
        }
        let scale = (2. / variance).sqrt();
        Some(DMat3::from_cols(
            DVec3::X * scale,
            DVec3::Y * scale,
            (-mean.truncate() * scale).extend(1.),
        ))
    }

    /// Solve b^T E a = 0 in independently centered and isotropically
    /// normalized coordinates. A second null direction is not a solution.
    fn estimate(&self) -> Option<DMat3> {
        let a = self.conditioned(true)?;
        let b = self.conditioned(false)?;
        let mut normal = [[0.; 9]; 9];
        for p in &self.pairs {
            let (u, v) = (a * p.a, b * p.b);
            let row = std::array::from_fn(|i| v[i / 3] * u[i % 3]);
            accumulate(&mut normal, row, p.weight);
        }
        let (values, vectors) = eigen(normal)?;
        if values[1] < values[8] * 1e-10 {
            return None;
        }
        let model = DMat3::from_cols_array(&vectors[0]).transpose();
        Some(b.transpose() * model * a)
    }

    /// Differential epipolar residual in analysis pixels. Each frame may
    /// have a different calibration or display aspect ratio.
    fn denominator(&self, da: DVec3, db: DVec3) -> f64 {
        ((da.truncate() / self.left.focal).length_squared()
            + (db.truncate() / self.right.focal).length_squared())
        .sqrt()
        .max(1e-14)
    }

    fn error(&self, e: DMat3, p: Pair) -> f64 {
        let db = e * p.a;
        db.dot(p.b) / self.denominator(e.transpose() * p.b, db)
    }

    fn score(&self, e: DMat3) -> (usize, f64) {
        let mut cost = 0.;
        let mut n = 0;
        for &p in &self.pairs {
            let err = self.error(e, p);
            let square = err * err;
            cost += square.min(MAX_ERROR * MAX_ERROR);
            n += usize::from(err.abs() <= MAX_ERROR);
        }
        (n, cost)
    }

    fn consensus(&mut self, cancel: &mut impl FnMut() -> bool) -> Result<Option<DMat3>> {
        let mut rng = Sampler::new();
        let n = self.pairs.len();
        let mut best = self.estimate();
        let mut score = best.map_or((0, f64::INFINITY), |e| self.score(e));
        let mut sample = Self {
            pairs: Vec::with_capacity(8),
            left: self.left,
            right: self.right,
        };
        for i in 0..160 {
            if i % 8 == 0 {
                check(cancel)?;
            }
            if score.0 == n && score.1 < n as f64 * 0.25 {
                break;
            }
            sample.pairs.clear();
            sample.pairs.extend(rng.indices::<8>(n).map(|i| self.pairs[i]));
            if let Some(e) = sample.estimate() {
                let next = self.score(e);
                if next.1 < score.1 {
                    best = Some(e);
                    score = next;
                }
            }
        }
        let Some(mut model) = best else {
            return Ok(None);
        };
        if score.0 < MIN_POINTS || score.0 * 5 < n * 3 {
            return Ok(None);
        }
        // Re-evaluate on all original observations after each refit.
        for _ in 0..3 {
            sample.pairs.clear();
            sample.pairs.extend(
                self.pairs.iter().copied().filter(|&p| self.error(model, p).abs() <= MAX_ERROR),
            );
            if sample.pairs.len() < MIN_POINTS || sample.pairs.len() * 5 < n * 3 {
                return Ok(None);
            }
            let Some(e) = sample.estimate() else {
                return Ok(None);
            };
            model = e;
        }
        self.pairs = sample.pairs;
        Ok(Some(model))
    }

    fn cost(&self, pose: Pose) -> f64 {
        self.pairs
            .iter()
            .map(|p| {
                let db = pose.t.cross(pose.r * p.a);
                let da = pose.r.transpose() * p.b.cross(pose.t);
                let r = db.dot(p.b) / self.denominator(da, db);
                p.weight * (r * r).ln_1p()
            })
            .sum()
    }

    /// Optimize on SO(3) x S². Explicit tangent coordinates remove the
    /// unobservable translation scale from the normal equations.
    fn refine(&self, mut pose: Pose) -> Pose {
        let mut loss = self.cost(pose);
        for _ in 0..16 {
            let x = pose.t.any_orthonormal_vector();
            let y = pose.t.cross(x);
            let mut fit = Normal::<5>::new();
            for p in &self.pairs {
                let v = pose.r * p.a;
                let db = pose.t.cross(v);
                let g = p.b.cross(pose.t);
                let inv = self.denominator(pose.r.transpose() * g, db).recip();
                let r = db.dot(p.b) * inv;
                let dw = v.cross(g) * inv;
                let dt = v.cross(p.b) * inv;
                fit.add(
                    [dw.x, dw.y, dw.z, dt.dot(x), dt.dot(y)],
                    -r,
                    p.weight / (1. + r * r),
                );
            }
            let Some([a, b, c, u, v]) = fit.solve() else {
                break;
            };
            let w = DVec3::new(a, b, c);
            let t = x * u + y * v;
            if w.length_squared() + t.length_squared() < 1e-22 {
                break;
            }
            let mut improved = false;
            for scale in [1., 0.5, 0.25, 0.125] {
                let next = Pose {
                    r: DMat3::from_quat(DQuat::from_scaled_axis(w * scale)) * pose.r,
                    t: (pose.t + t * scale).normalize(),
                };
                let cost = self.cost(next);
                if cost < loss {
                    loss = cost;
                    pose = next;
                    improved = true;
                    break;
                }
            }
            if !improved {
                break;
            }
        }
        pose
    }

    fn reconstruct(&self, model: DMat3, frame: usize) -> Option<Seed> {
        let gram = model.transpose() * model;
        let (s, vectors) = eigen(gram.to_cols_array_2d())?;
        if s[1] < s[2] * 0.4 || s[0] > s[1] * 0.1 {
            return None;
        }
        let v = orthogonal(DVec3::from_array(vectors[2]), DVec3::from_array(vectors[1]))?;
        let u = orthogonal(model * v.x_axis, model * v.y_axis)?;
        let w = DMat3::from_cols(DVec3::Y, -DVec3::X, DVec3::Z);
        let mut best = None;
        for j in [w, w.transpose()] {
            let pose = self.refine(Pose { r: u * j * v.transpose(), t: u.z_axis });
            for t in [pose.t, -pose.t] {
                let pose = Pose { t, ..pose };
                let mut angles = Vec::new();
                let mut points = Vec::new();
                for p in &self.pairs {
                    let a = p.a.normalize();
                    let b = pose.r.transpose() * p.b.normalize();
                    let cos = a.dot(b);
                    let sin_sq = a.cross(b).length_squared();
                    if sin_sq < MIN_ANGLE * MIN_ANGLE {
                        continue;
                    }
                    let c = pose.center();
                    let left = (a.dot(c) - cos * b.dot(c)) / sin_sq;
                    let right = (cos * a.dot(c) - b.dot(c)) / sin_sq;
                    if left <= 0. || right <= 0. {
                        continue;
                    }
                    let point = (a * left + c + b * right) * 0.5;
                    let Some(first) = self.left.project(point) else {
                        continue;
                    };
                    let Some(second) = self.right.project(pose.local(point)) else {
                        continue;
                    };
                    let l = self.left.center + self.left.focal * p.a.truncate();
                    let r = self.right.center + self.right.focal * p.b.truncate();
                    if first.distance(l) > MAX_ERROR || second.distance(r) > MAX_ERROR {
                        continue;
                    }
                    points.push((p.id, point));
                    angles.push(sin_sq.sqrt().atan2(cos).min(std::f64::consts::FRAC_PI_2));
                }
                if points.len() < MIN_POINTS || points.len() * 5 < self.pairs.len() * 3 {
                    continue;
                }
                let angle = median(&mut angles);
                if angle < MIN_MEDIAN || best.is_some() {
                    return None;
                }
                best = Some(Seed { frame, pose, points, angle });
            }
        }
        best
    }
}

pub(super) fn initialize(
    input: &Input<'_>,
    range: Range<usize>,
    cancel: &mut impl FnMut() -> bool,
) -> Result<std::result::Result<Seed, Degeneracy>> {
    let mut failure = Degeneracy::InsufficientTracks;
    let mut best = None;
    // Bounded search: include an early baseline even on long, lossy tracks.
    let n = range.len() - 1;
    let count = n.min(8);
    for i in (1..=count).rev() {
        check(cancel)?;
        let frame = if i == 1 {
            range.start + 1
        } else {
            range.start + (i * n).div_ceil(count)
        };
        let mut stereo = Stereo::gather(input, range.start, frame);
        let available = stereo.pairs.len();
        if available < MIN_POINTS {
            continue;
        }
        failure = Degeneracy::UnobservableDepth;
        if !stereo.distributed() || stereo.dominant_homography() {
            continue;
        }
        let Some(e) = stereo.consensus(cancel)? else {
            failure = Degeneracy::NoConsensus;
            continue;
        };
        if !stereo.distributed() || stereo.dominant_homography() {
            continue;
        }
        if let Some(seed) = stereo.reconstruct(e, frame) {
            if seed.points.len() * 5 < available * 3 {
                failure = Degeneracy::NoConsensus;
                continue;
            }
            let value = |p: &Seed| p.points.len() as f64 * p.angle.min(0.12);
            if best.as_ref().is_none_or(|s| value(&seed) > value(s)) {
                best = Some(seed);
            }
        }
    }
    Ok(best.ok_or(failure))
}
