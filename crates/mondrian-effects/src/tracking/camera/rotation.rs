//! Explicit fixed-center solve. Fit bearings directly against the original
//! reference to avoid accumulating drift. There is no translation or depth
//! payload in an orientation track.
use super::{
    algebra::{orthogonal, Normal, Sampler},
    check,
    pairs::{Pair, Stereo},
    CameraIntrinsics, CameraQuality, Degeneracy, Input, Result, MAX_ERROR,
};
use glam::{DMat3, DQuat, DVec2, DVec3};
use mondrian_core::TimelineTime;
use std::ops::Range;

const MIN_SUPPORT: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraOrientation {
    pub time: TimelineTime,
    pub intrinsics: CameraIntrinsics,
    pub quality: CameraQuality,
    pub(super) rotation: DMat3,
}

impl CameraOrientation {
    /// Row-major world-to-camera rotation. Direction-only consumers should
    /// not need to construct or guess the translation part of a view matrix.
    pub fn rotation_rows(&self) -> [[f64; 3]; 3] {
        self.rotation.transpose().to_cols_array_2d()
    }

    /// Unit world direction at a normalized coordinate on the analysis image.
    pub fn world_ray(&self, uv: [f64; 2]) -> Option<[f64; 3]> {
        self.world_ray_with_lens(uv, self.intrinsics)
    }

    /// The frozen attitude can be used at the original full-image aperture
    /// when the tracker observed an axis-aligned crop of that aperture.
    pub fn world_ray_with_lens(&self, uv: [f64; 2], lens: CameraIntrinsics) -> Option<[f64; 3]> {
        let d = lens.ray(DVec2::from_array(uv) * lens.size());
        (self.rotation.transpose() * d).try_normalize().map(|v| v.to_array())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RotationSequence {
    pub orientations: Box<[CameraOrientation]>,
}

fn residual(pair: &Pair, lens: CameraIntrinsics, r: DMat3) -> Option<(DVec3, DVec2)> {
    let p = r * pair.a;
    let delta = lens.project(p)? - (lens.center + lens.focal * pair.b.truncate());
    Some((p, delta))
}

fn fit(stereo: &Stereo) -> Option<DMat3> {
    let mut rotation = DMat3::IDENTITY;
    let mut best = f64::INFINITY;
    let mut rng = Sampler::new();
    for _ in 0..32 {
        let [a, b] = rng.indices::<2>(stereo.pairs.len()).map(|i| stereo.pairs[i]);
        if a.a.cross(b.a).length_squared() < 0.0025 || a.b.cross(b.b).length_squared() < 0.0025 {
            continue;
        }
        let (Some(left), Some(right)) = (orthogonal(a.a, b.a), orthogonal(a.b, b.b)) else {
            continue;
        };
        let candidate = right * left.transpose();
        let cap = MAX_ERROR * MAX_ERROR;
        let score = stereo
            .pairs
            .iter()
            .map(|q| {
                residual(q, stereo.right, candidate)
                    .map_or(cap, |(_, d)| d.length_squared().min(cap))
            })
            .sum::<f64>();
        if score < best {
            rotation = candidate;
            best = score;
        }
        if best < 1e-6 {
            break;
        }
    }
    if !best.is_finite() {
        return None;
    }
    for _ in 0..8 {
        let mut model = Normal::<3>::new();
        for pair in &stereo.pairs {
            let Some((p, error)) = residual(pair, stereo.right, rotation) else {
                continue;
            };
            if error.length_squared() > 16. {
                continue;
            }
            let w = pair.weight / (1. + error.length_squared());
            for k in 0..2 {
                let mut d = DVec3::ZERO;
                d[k] = stereo.right.focal[k] / p.z;
                d.z = -d[k] * p[k] / p.z;
                model.add(p.cross(d).to_array(), -error[k], w);
            }
        }
        let w = DVec3::from_array(model.solve()?);
        if w.length_squared() < 1e-22 {
            break;
        }
        rotation = DMat3::from_quat(DQuat::from_scaled_axis(w)) * rotation;
    }
    Some(rotation)
}

pub(super) fn solve(
    input: &Input<'_>,
    frames: Range<usize>,
    cancel: &mut impl FnMut() -> bool,
) -> Result<std::result::Result<RotationSequence, Degeneracy>> {
    if frames.len() < 2 {
        return Ok(Err(Degeneracy::InsufficientTracks));
    }
    let mut orientations = Vec::with_capacity(frames.len());
    let mut previous = Vec::new();
    for i in frames.clone() {
        check(cancel)?;
        let mut stereo = Stereo::gather(input, frames.start, i);
        let n = stereo.pairs.len();
        if n < MIN_SUPPORT {
            return Ok(Err(Degeneracy::UnsupportedFrame(i)));
        }
        let rotation = if i == frames.start {
            DMat3::IDENTITY
        } else {
            let Some(r) = fit(&stereo) else {
                return Ok(Err(Degeneracy::UnsupportedFrame(i)));
            };
            r
        };
        let mut squared = 0.;
        let mut maximum = 0.0f64;
        let lens = stereo.right;
        stereo.pairs.retain(|q| {
            let Some((_, error)) = residual(q, lens, rotation) else {
                return false;
            };
            let distance = error.length();
            if distance > MAX_ERROR {
                return false;
            }
            squared += distance * distance;
            maximum = maximum.max(distance);
            true
        });
        let inliers = stereo.pairs.len();
        if inliers < MIN_SUPPORT
            || inliers * 5 < n * 4
            || !stereo.distributed()
            || (i != frames.start
                && stereo.pairs.iter().filter(|p| previous.contains(&p.id)).count() < MIN_SUPPORT)
        {
            return Ok(Err(Degeneracy::UnsupportedFrame(i)));
        }
        let rms = (squared / inliers as f64).sqrt();
        if rms > 1.0 {
            return Ok(Err(Degeneracy::UnsupportedFrame(i)));
        }
        previous.clear();
        previous.extend(stereo.pairs.iter().map(|q| q.id));
        orientations.push(CameraOrientation {
            time: input.tracks[0].samples()[i].time,
            intrinsics: lens,
            rotation,
            quality: CameraQuality {
                observations: n,
                inliers,
                rms_pixels: rms,
                maximum_pixels: maximum,
            },
        });
    }
    Ok(Ok(RotationSequence {
        orientations: orientations.into_boxed_slice(),
    }))
}
