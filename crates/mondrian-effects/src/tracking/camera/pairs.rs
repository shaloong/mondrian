//! Shared, deduplicated correspondences on a pair of calibrated views.
use super::{CameraIntrinsics, Input, TrackId};
use glam::{DVec2, DVec3};

#[derive(Clone, Copy)]
pub(super) struct Pair {
    pub(super) id: TrackId,
    pub(super) a: DVec3,
    pub(super) b: DVec3,
    pub(super) weight: f64,
}

pub(super) struct Stereo {
    pub(super) pairs: Vec<Pair>,
    pub(super) left: CameraIntrinsics,
    pub(super) right: CameraIntrinsics,
}

impl Stereo {
    pub(super) fn gather(input: &Input<'_>, first: usize, last: usize) -> Self {
        let left = input.lenses[first];
        let right = input.lenses[last];
        let mut pairs = Vec::new();
        for id in input.ids() {
            let (Some(a), Some(b)) = (input.measure(id, first), input.measure(id, last)) else {
                continue;
            };
            let a_ray = left.ray(a.pixel);
            let b_ray = right.ray(b.pixel);
            // Multiple tracking runs may have measured the same initial
            // feature. One ray in either image can support at most one point.
            if pairs.iter().any(|q: &Pair| {
                ((q.a - a_ray).truncate() * left.focal).length_squared() < 4.
                    || ((q.b - b_ray).truncate() * right.focal).length_squared() < 4.
            }) {
                continue;
            }
            pairs.push(Pair {
                id,
                a: a_ray,
                b: b_ray,
                weight: (a.weight * b.weight).sqrt(),
            });
        }
        Self { pairs, left, right }
    }

    /// Reject narrow strips of tracked points as well as compact moving patches.
    pub(super) fn distributed(&self) -> bool {
        [true, false].into_iter().all(|left| {
            let coords = |p: &Pair| {
                if left {
                    p.a.truncate() * self.left.focal / self.left.size()
                } else {
                    p.b.truncate() * self.right.focal / self.right.size()
                }
            };
            let n = self.pairs.len() as f64;
            let center = self.pairs.iter().map(coords).sum::<DVec2>() / n;
            let (mut xx, mut yy, mut xy) = (0., 0., 0.);
            for v in self.pairs.iter().map(coords) {
                let d = v - center;
                xx += d.x * d.x;
                yy += d.y * d.y;
                xy += d.x * d.y;
            }
            xx * yy - xy * xy > n * (xx + yy) * 0.0016
        })
    }
}
