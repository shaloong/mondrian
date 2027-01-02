//! Register remaining views against one anchored cloud. Alternate bounded
//! point and pose updates, fixing both seed cameras to retain the gauge.
use super::{
    algebra::{accumulate, eigen, orthogonal, Normal, Sampler},
    check,
    seed::Seed,
    CameraIntrinsics, CameraQuality, Degeneracy, Input, Landmark, Measurement, Pose,
    Reconstruction, ReconstructionScale, Result, SolvedCamera, TrackId, MAX_ERROR, MIN_POINTS,
};
use glam::{DMat3, DQuat, DVec2, DVec3};
use std::ops::Range;

const MIN_VIEW: usize = 8;

#[derive(Clone, Copy)]
struct Observation {
    slot: usize,
    point: DVec3,
    data: Measurement,
}

struct View {
    lens: CameraIntrinsics,
    visible: Vec<Observation>,
}

fn residual(
    lens: CameraIntrinsics,
    local: DVec3,
    data: Measurement,
) -> Option<(DVec2, [DVec3; 2])> {
    let p = lens.project(local)?;
    let dx = DVec3::new(1., 0., -local.x / local.z) * (lens.focal.x / local.z);
    let dy = DVec3::new(0., 1., -local.y / local.z) * (lens.focal.y / local.z);
    Some((data.pixel - p, [dx, dy]))
}

impl View {
    fn gather(input: &Input<'_>, index: usize, points: &[(TrackId, DVec3)]) -> Self {
        let mut visible: Vec<_> = points
            .iter()
            .enumerate()
            .filter_map(|(slot, &(id, point))| {
                Some(Observation { slot, point, data: input.measure(id, index)? })
            })
            .collect();
        visible.sort_unstable_by(|a, b| {
            a.data.pixel.x.total_cmp(&b.data.pixel.x).then(a.slot.cmp(&b.slot))
        });
        let mut unique = 0;
        for i in 0..visible.len() {
            let pixel = visible[i].data.pixel;
            if visible[..unique]
                .iter()
                .rev()
                .take_while(|q| pixel.x - q.data.pixel.x < 1.)
                .any(|q| pixel.distance_squared(q.data.pixel) < 1.)
            {
                continue;
            }
            visible[unique] = visible[i];
            unique += 1;
        }
        visible.truncate(unique);
        Self { lens: input.lenses[index], visible }
    }

    /// Homogeneous calibrated pose initializer for jumps too large for a
    /// local update. Center and scale the cloud before solving for [R | t].
    fn direct(&self, data: &[Observation]) -> Option<Pose> {
        let n = data.len() as f64;
        let center = data.iter().map(|q| q.point).sum::<DVec3>() / n;
        let scale = (data.iter().map(|q| q.point.distance_squared(center)).sum::<f64>() / n).sqrt();
        if scale < 1e-8 {
            return None;
        }
        let mut a = [[0.; 12]; 12];
        for q in data {
            let v = ((q.point - center) / scale).extend(1.);
            let ray = self.lens.ray(q.data.pixel);
            for k in 0..2 {
                let mut row = [0.; 12];
                row[4 * k..4 * k + 4].copy_from_slice(&v.to_array());
                row[8..].copy_from_slice(&(-v * ray[k]).to_array());
                accumulate(&mut a, row, q.data.weight);
            }
        }
        let (values, vectors) = eigen(a)?;
        if values[1] < values[11] * 1e-10 {
            return None;
        }
        let v = vectors[0];
        let raw = DMat3::from_cols(
            DVec3::new(v[0], v[1], v[2]),
            DVec3::new(v[4], v[5], v[6]),
            DVec3::new(v[8], v[9], v[10]),
        );
        let det = raw.determinant();
        let d = det.cbrt();
        if d.abs() < 1e-9 || raw.to_cols_array().iter().any(|x| x.abs() > 1.4 * d.abs()) {
            return None;
        }
        let r = orthogonal(raw.x_axis / d, raw.y_axis / d)?.transpose();
        let t = DVec3::new(v[3], v[7], v[11]) * (scale / d) - r * center;
        Some(Pose { r, t })
    }

    fn score(&self, pose: Pose) -> (usize, f64) {
        let mut count = 0;
        let mut total = 0.;
        for q in &self.visible {
            let error = self
                .lens
                .project(pose.local(q.point))
                .map_or(f64::INFINITY, |p| p.distance_squared(q.data.pixel));
            count += usize::from(error <= MAX_ERROR * MAX_ERROR);
            total += error.min(MAX_ERROR * MAX_ERROR);
        }
        (count, total)
    }

    fn improve(&self, mut pose: Pose, iterations: usize) -> Pose {
        for i in 0..iterations {
            let sigma_sq = if i < 3 && iterations > 5 { 64. } else { 2.25 };
            let mut normal = Normal::<6>::new();
            let mut count = 0;
            for q in &self.visible {
                let local = pose.local(q.point);
                let Some((error, j)) = residual(self.lens, local, q.data) else {
                    continue;
                };
                let w = q.data.weight / (1. + error.length_squared() / sigma_sq);
                for (k, g) in j.into_iter().enumerate() {
                    let omega = local.cross(g);
                    normal.add([omega.x, omega.y, omega.z, g.x, g.y, g.z], error[k], w);
                }
                count += 1;
            }
            if count < MIN_VIEW {
                break;
            }
            let Some([a, b, c, x, y, z]) = normal.solve() else {
                break;
            };
            let rotation = DVec3::new(a, b, c);
            let translation = DVec3::new(x, y, z);
            if rotation.length_squared() + translation.length_squared() < 1e-20 {
                break;
            }
            if rotation.length() > 0.6 || translation.length() > 1000. {
                break;
            }
            let r = DMat3::from_quat(DQuat::from_scaled_axis(rotation));
            pose = Pose { r: r * pose.r, t: r * pose.t + translation };
        }
        pose
    }

    fn pose(&self, prior: Pose, cancel: &mut impl FnMut() -> bool) -> Result<Option<Pose>> {
        if self.visible.len() < MIN_VIEW {
            return Ok(None);
        }
        let mut best = self.improve(prior, 12);
        let mut score = self.score(best);
        let n = self.visible.len();
        if score.0 * 5 < n * 4 {
            let mut rng = Sampler::new();
            for i in 0..48 {
                if i % 4 == 0 {
                    check(cancel)?;
                }
                let p = if i == 0 {
                    self.direct(&self.visible)
                } else {
                    self.direct(&rng.indices::<6>(n).map(|i| self.visible[i]))
                };
                if let Some(p) = p {
                    let candidate = self.improve(p, 8);
                    let s = self.score(candidate);
                    if s.1 < score.1 {
                        best = candidate;
                        score = s;
                    }
                    if score.0 * 5 >= n * 4 {
                        break;
                    }
                }
            }
        }
        Ok((score.0 >= MIN_VIEW && score.0 * 5 >= n * 3).then_some(best))
    }

    fn quality(&self, pose: Pose, mask: &mut [bool]) -> Option<CameraQuality> {
        let mut maximum = 0.0f64;
        let mut total = 0.;
        let mut count = 0;
        let mut mean = DVec2::ZERO;
        let mut moment = DVec3::ZERO;
        mask.fill(false);
        for q in &self.visible {
            let Some(pixel) = self.lens.project(pose.local(q.point)) else {
                continue;
            };
            let distance = pixel.distance(q.data.pixel);
            if distance > MAX_ERROR {
                continue;
            }
            maximum = maximum.max(distance);
            total += distance * distance;
            mask[q.slot] = true;
            count += 1;
            let pos = q.data.pixel / self.lens.size();
            mean += pos;
            moment += DVec3::new(pos.x * pos.x, pos.y * pos.y, pos.x * pos.y);
        }
        if count < MIN_VIEW || count * 5 < self.visible.len() * 3 {
            return None;
        }
        let n = count as f64;
        let rms = (total / n).sqrt();
        mean /= n;
        let cov = moment / n - DVec3::new(mean.x * mean.x, mean.y * mean.y, mean.x * mean.y);
        if rms > 1.25 || cov.x * cov.y - cov.z * cov.z < (cov.x + cov.y) * 0.0009 {
            return None;
        }
        Some(CameraQuality {
            observations: self.visible.len(),
            inliers: count,
            rms_pixels: rms,
            maximum_pixels: maximum,
        })
    }
}

fn refine_points(
    input: &Input<'_>,
    start: usize,
    poses: &[Pose],
    points: &mut [(TrackId, DVec3)],
    cancel: &mut impl FnMut() -> bool,
) -> Result<()> {
    for (id, point) in points {
        let mut fit = Normal::<3>::new();
        for (offset, &pose) in poses.iter().enumerate() {
            if offset % 128 == 0 {
                check(cancel)?;
            }
            let i = start + offset;
            let Some(q) = input.measure(*id, i) else {
                continue;
            };
            let Some((error, j)) = residual(input.lenses[i], pose.local(*point), q) else {
                continue;
            };
            let w = q.weight / (1. + error.length_squared());
            for (k, g) in j.into_iter().enumerate() {
                fit.add((pose.r.transpose() * g).to_array(), error[k], w);
            }
        }
        if let Some(v) = fit.solve() {
            let step = DVec3::from_array(v);
            if step.length_squared() < 0.0625 * point.length_squared() {
                *point += step;
            }
        }
    }
    Ok(())
}

pub(super) fn solve(
    input: &Input<'_>,
    range: Range<usize>,
    seed: Seed,
    cancel: &mut impl FnMut() -> bool,
) -> Result<std::result::Result<Reconstruction, Degeneracy>> {
    let anchor = seed.frame - range.start;
    let mut points = seed.points;
    let mut poses = Vec::with_capacity(range.len());
    poses.push(Pose::ORIGIN);
    for i in range.clone().skip(1) {
        check(cancel)?;
        let pose = if i == seed.frame {
            seed.pose
        } else {
            let view = View::gather(input, i, &points);
            let Some(p) = view.pose(poses[i - range.start - 1], cancel)? else {
                return Ok(Err(Degeneracy::UnsupportedFrame(i)));
            };
            p
        };
        poses.push(pose);
    }
    if range.len() > 2 {
        for _ in 0..3 {
            refine_points(input, range.start, &poses, &mut points, cancel)?;
            for (offset, p) in poses.iter_mut().enumerate().skip(1) {
                check(cancel)?;
                if offset == anchor {
                    continue;
                }
                let view = View::gather(input, offset + range.start, &points);
                let improved = view.improve(*p, 4);
                if view.score(improved).1 < view.score(*p).1 {
                    *p = improved;
                }
            }
        }
    }
    let mut cloud = Vec::with_capacity(points.len());
    for &(id, p) in &points {
        let mut count = 0;
        let mut error = 0.;
        let mut observed = 0;
        let mut anchors = 0;
        for (k, pose) in poses.iter().enumerate() {
            if k % 128 == 0 {
                check(cancel)?;
            }
            let i = k + range.start;
            let Some(q) = input.measure(id, i) else {
                continue;
            };
            observed += 1;
            let Some(uv) = input.lenses[i].project(pose.local(p)) else {
                continue;
            };
            let sq = uv.distance_squared(q.pixel);
            if sq <= MAX_ERROR * MAX_ERROR {
                count += 1;
                error += sq;
                anchors += usize::from(k == 0 || k == anchor);
            }
        }
        if anchors == 2 && count * 5 >= observed * 3 {
            cloud.push(Landmark {
                id,
                position: p.to_array(),
                inlier_views: count,
                rms_pixels: (error / count as f64).sqrt(),
            });
        }
    }
    if cloud.len() < MIN_POINTS {
        return Ok(Err(Degeneracy::NoConsensus));
    }
    points = cloud.iter().map(|p| (p.id, DVec3::from_array(p.position))).collect();
    let mut previous = vec![true; points.len()];
    let mut next = previous.clone();
    let mut cameras = Vec::with_capacity(range.len());
    for (i, pose) in range.zip(poses) {
        check(cancel)?;
        let view = View::gather(input, i, &points);
        let Some(quality) = view.quality(pose, &mut next) else {
            return Ok(Err(Degeneracy::UnsupportedFrame(i)));
        };
        if previous.iter().zip(&next).filter(|(a, b)| **a && **b).count() < MIN_VIEW {
            return Ok(Err(Degeneracy::UnsupportedFrame(i)));
        }
        std::mem::swap(&mut previous, &mut next);
        cameras.push(SolvedCamera {
            pose,
            quality,
            intrinsics: view.lens,
            time: input.tracks[0].samples()[i].time,
        });
    }
    Ok(Ok(Reconstruction {
        cameras: cameras.into_boxed_slice(),
        points: cloud.into_boxed_slice(),
        scale: ReconstructionScale::Relative { unit_baseline_frame: anchor },
        median_parallax_degrees: seed.angle.to_degrees(),
    }))
}
