//! Robust rotation on the unit sphere. Every hypothesis uses independent
//! bearings. No perspective approximation or longitude subtraction is used.
use super::{check, SphericalEvidence, TrackingError, MAX_RMS, MAX_ROTATION, MIN_SUPPORT};
use glam::{DMat3, DQuat, DVec3};

pub(super) struct Pair {
    pub from: DVec3,
    pub to: DVec3,
    pub weight: f64,
}

fn basis(a: DVec3, b: DVec3) -> Option<DMat3> {
    let normal = a.cross(b);
    // Nearly parallel and antipodal bearings both leave twist ambiguous.
    if normal.length_squared() < 0.25 {
        return None;
    }
    let z = normal.normalize();
    Some(DMat3::from_cols(a, z.cross(a), z))
}

fn hypothesis(a: &Pair, b: &Pair) -> Option<DQuat> {
    let transform = basis(a.to, b.to)? * basis(a.from, b.from)?.transpose();
    Some(DQuat::from_mat3(&transform).normalize())
}

fn consensus(rotation: DQuat, pairs: &[Pair], limit_sq: f64) -> (usize, f64) {
    let mut count = 0;
    let mut cost = 0.;
    for p in pairs {
        let e = (rotation * p.from - p.to).length_squared();
        if e <= limit_sq {
            count += 1;
            cost += e;
        }
    }
    (count, cost)
}

fn refine(rotation: DQuat, pairs: &[Pair], limit_sq: f64) -> Option<DVec3> {
    // Linearized update on SO(3). For u = R * from and a small correction
    // vector x, x cross u = to - u. Sum the normal equations after trimming.
    let mut normal = DMat3::ZERO;
    let mut rhs = DVec3::ZERO;
    let mut weight = 0.;
    let mut centroid = DVec3::ZERO;
    for p in pairs {
        let u = rotation * p.from;
        let error = (u - p.to).length_squared();
        if error > limit_sq {
            continue;
        }
        let w = p.weight / (1. + 4. * error / limit_sq);
        let outer = DMat3::from_cols(u * u.x, u * u.y, u * u.z);
        normal += (DMat3::IDENTITY - outer) * w;
        rhs += u.cross(p.to) * w;
        centroid += u * w;
        weight += w;
    }
    // Reject a moving patch clustered in one cone even when there are
    // enough local features. Also reject two small, antipodal clusters.
    if weight <= 0.
        || centroid.length_squared() > (0.85 * weight).powi(2)
        || normal.determinant() < 0.06 * weight.powi(3)
    {
        return None;
    }
    Some(normal.inverse() * rhs)
}

pub(super) fn estimate(
    pairs: &[Pair],
    radians_per_pixel: f64,
    cancel: &mut impl FnMut() -> bool,
) -> Result<SphericalEvidence, TrackingError> {
    let absent = SphericalEvidence::Insufficient;
    let tolerance = (1.5 * radians_per_pixel).clamp(0.015, 0.09);
    let limit_sq = (2. * (tolerance * 0.5).sin()).powi(2);
    let mut best = (0, f64::INFINITY);
    let mut rotation = DQuat::IDENTITY;
    for (i, a) in pairs.iter().enumerate() {
        check(cancel)?;
        for b in &pairs[i + 1..] {
            let Some(candidate) = hypothesis(a, b) else {
                continue;
            };
            let (count, cost) = consensus(candidate, pairs, limit_sq);
            if count > best.0 || (count == best.0 && cost < best.1) {
                best = (count, cost);
                rotation = candidate;
            }
        }
    }
    if best.0 < MIN_SUPPORT || best.0 * 2 <= pairs.len() {
        return Ok(absent);
    }
    for _ in 0..5 {
        let Some(update) = refine(rotation, pairs, limit_sq) else {
            return Ok(absent);
        };
        if update.length_squared() < 1e-20 {
            break;
        }
        rotation = (DQuat::from_scaled_axis(update) * rotation).normalize();
    }
    if rotation.w < 0. {
        rotation = -rotation;
    }
    if rotation.w < (MAX_ROTATION * 0.5).cos() {
        return Ok(absent);
    }

    let mut support = 0;
    let mut sum_sq = 0.;
    for p in pairs {
        let chord = (rotation * p.from - p.to).length();
        if chord * chord <= limit_sq {
            support += 1;
            sum_sq += (2. * (chord * 0.5).asin()).powi(2);
        }
    }
    if support < MIN_SUPPORT || 2 * support <= pairs.len() {
        return Ok(absent);
    }
    let rms = (sum_sq / support as f64).sqrt();
    if rms > MAX_RMS.min(0.65 * tolerance) {
        return Ok(absent);
    }
    Ok(SphericalEvidence::Measured {
        rotation: rotation.to_array().map(|v| v as f32),
        support: support as u8,
        matched: pairs.len() as u8,
        rms_radians: rms as f32,
    })
}
