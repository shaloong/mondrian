//! A selected plane is semantic input. A large consensus surface alone
//! could just as easily be a wall, so it never becomes ground implicitly.
use super::{
    algebra::{accumulate, eigen, Sampler},
    Reconstruction, TrackId,
};
use glam::DVec3;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GroundPlane {
    /// Centroid of the accepted points, in the shot's baseline units.
    pub origin: [f64; 3],
    /// Unit normal facing the first camera.
    pub normal: [f64; 3],
    pub inliers: usize,
    pub rms_distance: f64,
}

fn fit(points: &[DVec3]) -> Option<(DVec3, DVec3)> {
    if points.len() < 3 {
        return None;
    }
    let origin = points.iter().copied().sum::<DVec3>() / points.len() as f64;
    let mut scatter = [[0.; 3]; 3];
    for p in points {
        accumulate(&mut scatter, (*p - origin).to_array(), 1.);
    }
    let (e, v) = eigen(scatter)?;
    if e[1] <= e[2] * 1e-5 || e[0] > e[1] * 0.1 {
        return None;
    }
    let mut normal = DVec3::from_array(v[0]).try_normalize()?;
    if normal.dot(origin) > 0. {
        normal = -normal;
    }
    Some((origin, normal))
}

impl Reconstruction {
    /// Estimate the plane designated by measured, distinct point IDs. A
    /// positive tolerance is expressed in the same relative units as the cloud.
    pub fn ground(&self, selection: &[TrackId], tolerance: f64) -> Option<GroundPlane> {
        if !tolerance.is_finite()
            || tolerance <= 0.
            || selection.len() < 3
            || selection.len() > self.points.len()
        {
            return None;
        }
        let mut points = Vec::with_capacity(selection.len());
        for (i, &id) in selection.iter().enumerate() {
            if selection[..i].contains(&id) {
                return None;
            }
            let p = self.points.iter().find(|q| q.id == id)?;
            points.push(DVec3::from_array(p.position));
        }
        estimate(&points, tolerance)
    }
}

pub(super) fn estimate(points: &[DVec3], tolerance: f64) -> Option<GroundPlane> {
    if points.len() < 3 || !tolerance.is_finite() || tolerance <= 0. {
        return None;
    }
    let mut best = (0, f64::INFINITY);
    let mut plane = None;
    let mut rng = Sampler::new();
    for _ in 0..64 {
        let [a, b, c] = rng.indices::<3>(points.len()).map(|i| points[i]);
        let Some(n) = (b - a).cross(c - a).try_normalize() else {
            continue;
        };
        let mut count = 0;
        let mut loss = 0.;
        for &p in points {
            let d = n.dot(p - a).abs();
            count += usize::from(d <= tolerance);
            loss += d.min(tolerance).powi(2);
        }
        if count > best.0 || (count == best.0 && loss < best.1) {
            best = (count, loss);
            plane = Some((a, n));
        }
        if count == points.len() {
            break;
        }
    }
    let (mut origin, mut normal) = plane?;
    for _ in 0..4 {
        let inliers: Vec<_> = points
            .iter()
            .copied()
            .filter(|p| normal.dot(*p - origin).abs() <= tolerance)
            .collect();
        let n = inliers.len();
        if n * 3 < points.len() * 2 {
            return None;
        }
        let (o, v) = fit(&inliers)?;
        if v.dot(o).abs() <= tolerance {
            return None;
        }
        if points.iter().all(|p| {
            (normal.dot(*p - origin).abs() <= tolerance) == (v.dot(*p - o).abs() <= tolerance)
        }) {
            let loss = inliers.iter().map(|p| v.dot(*p - o).powi(2)).sum::<f64>();
            return Some(GroundPlane {
                origin: o.to_array(),
                normal: v.to_array(),
                inliers: n,
                rms_distance: (loss / n as f64).sqrt(),
            });
        }
        (origin, normal) = (o, v);
    }
    None
}
