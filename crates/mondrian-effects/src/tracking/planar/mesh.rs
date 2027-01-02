//! Regularized displacement field about the robust projective prediction.
use super::{check, PlanarPose, TrackingError};
use crate::tracking::{Match, TrackingTransform};
use glam::DVec2;

pub(super) struct Fit {
    pub pose: PlanarPose,
    pub inliers: Vec<usize>,
    pub rms: f64,
}

struct Support {
    weights: [f64; 9],
    residual: DVec2,
    cell: Option<usize>,
}

impl Support {
    fn error(&self, field: &[DVec2; 9]) -> f64 {
        let estimate = self.weights.iter().zip(field).map(|(&w, &v)| v * w).sum::<DVec2>();
        (self.residual - estimate).length()
    }
}

// A small symmetric positive definite system with two right hand sides.
// Diagonal regularization anchors unsupported modes to projective motion.
// Adjacent nodes resist abrupt changes, without forcing equal displacements.
fn solve(support: &[Support], field: &[DVec2; 9], scale: f64) -> Result<[DVec2; 9], TrackingError> {
    let mut a = [[0.; 9]; 9];
    let mut b = [DVec2::ZERO; 9];
    for i in 0..9 {
        a[i][i] += 0.02;
        for j in [i + 1, i + 3] {
            if j >= 9 || (j == i + 1 && i % 3 == 2) {
                continue;
            }
            a[i][i] += 0.10;
            a[j][j] += 0.10;
            a[i][j] -= 0.10;
            a[j][i] -= 0.10;
        }
    }
    for observation in support {
        if observation.cell.is_none() {
            continue;
        }
        let distance = observation.error(field) / scale;
        let weight = 1. / (1. + distance * distance);
        for (i, &wi) in observation.weights.iter().enumerate() {
            if wi == 0. {
                continue;
            }
            let wi = weight * wi;
            b[i] += observation.residual * wi;
            for (entry, &wj) in a[i].iter_mut().zip(&observation.weights) {
                *entry += wi * wj;
            }
        }
    }
    // Cholesky factorization in the lower triangle.
    for i in 0..9 {
        for j in 0..=i {
            let sum = (0..j).map(|k| a[i][k] * a[j][k]).sum::<f64>();
            let diff = a[i][j] - sum;
            a[i][j] = if i == j {
                if !diff.is_finite() || diff <= 1e-12 {
                    return Err(TrackingError::DegenerateTransform);
                }
                diff.sqrt()
            } else {
                diff / a[j][j]
            };
        }
    }
    for i in 0..9 {
        b[i] = (b[i] - (0..i).map(|j| b[j] * a[i][j]).sum::<DVec2>()) / a[i][i];
    }
    for i in (0..9).rev() {
        b[i] = (b[i] - (i + 1..9).map(|j| b[j] * a[j][i]).sum::<DVec2>()) / a[i][i];
    }
    Ok(b)
}

pub(super) fn refine(
    previous: PlanarPose,
    prediction: PlanarPose,
    model: TrackingTransform,
    raster: [f64; 2],
    matches: &[Match],
    canceled: &mut impl FnMut() -> bool,
) -> Result<Fit, TrackingError> {
    let size = DVec2::from_array(raster);
    let mut support = Vec::with_capacity(matches.len());
    for pair in matches {
        let p = DVec2::from_array(pair.from);
        let expected = model.transform_point(p.as_vec2())?.as_dvec2();
        let residual = (DVec2::from_array(pair.to) - expected) * size;
        // The expanded ring only constrains global motion. Never extrapolate
        // an exterior match into the boundary displacement of another cell.
        let (cell, weights) = previous.weights(p).map_or((None, [0.; 9]), |(i, w)| (Some(i), w));
        support.push(Support { cell, weights, residual });
    }
    let mut field = [DVec2::ZERO; 9];
    for scale in [4., 2., 1., 1.] {
        check(canceled)?;
        field = solve(&support, &field, scale)?;
    }
    let mut local = [0; 4];
    let mut squared = 0.;
    let mut inliers = Vec::new();
    for (i, s) in support.iter().enumerate() {
        let error = s.error(&field);
        if error <= 2.5 {
            if let Some(cell) = s.cell {
                local[cell] += 1;
            }
            inliers.push(i);
            squared += error * error;
        }
    }
    if local.iter().any(|&n| n < 3) {
        return Err(TrackingError::LowConfidence);
    }
    let mut pose = prediction;
    for (node, shift) in pose.0.iter_mut().zip(field) {
        let p = DVec2::from_array(node.map(f64::from));
        *node = (p + shift / size).as_vec2().to_array();
    }
    Ok(Fit {
        pose,
        rms: (squared / inliers.len() as f64).sqrt(),
        inliers,
    })
}
