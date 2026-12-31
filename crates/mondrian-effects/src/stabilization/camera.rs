//! Centered projective camera tracks. Time filtering runs on the unwrapped
//! angle and log scales of the center Jacobian, not on homography entries.

use super::{StabilizationMethod, StabilizedView};
use glam::{DMat3, DVec2, DVec3};
use serde::{Deserialize, Serialize};

// Channels in wire order: center displacement in normalized frame units (x,y),
// unwrapped pixel-space roll, log isotropic scale, log stretch, upper shear,
// and the two coefficients of the centered homogeneous denominator.
#[derive(Debug, Copy, Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct Pose(pub(super) [f64; 8]);

impl Pose {
    pub(super) const IDENTITY: Self = Self([0.; 8]);

    pub(super) fn valid(self, method: StabilizationMethod, aspect: f64) -> bool {
        let [x, y, angle, log_scale, stretch, shear, p, q] = self.0;
        self.0.iter().all(|v| v.is_finite())
            && x.abs().max(y.abs()) < 1.0e4
            && angle.abs() < 1.0e6
            && log_scale.abs().max(stretch.abs()) <= 8.
            && shear.abs() < 1.0e3
            && p.abs() + q.abs() < 1.999
            && match method {
                StabilizationMethod::Translation => self.0[2..].iter().all(|&v| v == 0.),
                StabilizationMethod::Similarity => self.0[4..].iter().all(|&v| v == 0.),
                StabilizationMethod::Perspective => self.matrix(aspect).determinant() > 1.0e-9,
            }
    }

    pub(super) fn advance(
        self,
        step: [f64; 9],
        method: StabilizationMethod,
        aspect: f64,
    ) -> Option<Self> {
        let center = DMat3::from_translation(DVec2::splat(0.5));
        let step = center.inverse() * DMat3::from_cols_array(&step).transpose() * center;
        let m = step * self.matrix(aspect);
        let [a, b, p, c, d, q, x, y, _] = normalized(m)?;
        // Remove the center displacement before decomposing the local Jacobian.
        let u = DVec2::new(a - x * p, (b - y * p) / aspect);
        let v = DVec2::new((c - x * q) * aspect, d - y * q);
        let sx = u.length();
        let sy = u.perp_dot(v) / sx;
        if sy <= 0. {
            return None;
        }
        let angle = u.y.atan2(u.x);
        let delta = angle - self.0[2];
        let angle = self.0[2] + delta.sin().atan2(delta.cos());
        let mut channels = [
            x,
            y,
            angle,
            (sx * sy).ln() * 0.5,
            (sx / sy).ln() * 0.5,
            u.dot(v) / sx,
            p,
            q,
        ];
        match method {
            StabilizationMethod::Translation => channels[2..].fill(0.),
            StabilizationMethod::Similarity => channels[4..].fill(0.),
            StabilizationMethod::Perspective => {}
        }
        let pose = Self(channels);
        pose.valid(method, aspect).then_some(pose)
    }

    fn matrix(self, aspect: f64) -> DMat3 {
        let [x, y, angle, log_scale, stretch, shear, p, q] = self.0;
        let sx = (log_scale + stretch).exp();
        let sy = (log_scale - stretch).exp();
        let (s, c) = angle.sin_cos();
        DMat3::from_cols(
            DVec3::new(c * sx + x * p, s * sx * aspect + y * p, p),
            DVec3::new(
                (c * shear - s * sy) / aspect + x * q,
                s * shear + c * sy + y * q,
                q,
            ),
            DVec3::new(x, y, 1.),
        )
    }

    pub(super) fn correction(
        self,
        target: Self,
        aspect: f64,
        preserve_scale: bool,
    ) -> Option<StabilizedView> {
        let target = target.matrix(aspect);
        if !target.is_finite() || target.determinant() <= 1.0e-9 {
            return None;
        }
        let m = self.matrix(aspect) * target.inverse();
        let [a, b, p, c, d, q, x, y, _] = normalized(m)?;
        // A uniform correction of the center Jacobian retains the camera's
        // original zoom, while allowing perspective and roll to be removed.
        let scale = if preserve_scale {
            ((a - x * p) * (d - y * q) - (c - x * q) * (b - y * p)).sqrt().recip()
        } else {
            1.
        };
        let snap = |v: f64, expected: f64| {
            if (v - expected).abs() < 1.0e-12 {
                expected
            } else {
                v
            }
        };
        let view = StabilizedView {
            linear: [
                snap(a * scale, 1.),
                snap(c * scale, 0.),
                snap(b * scale, 0.),
                snap(d * scale, 1.),
            ],
            perspective: [snap(p * scale, 0.), snap(q * scale, 0.)],
            source_offset: [snap(x, 0.), snap(y, 0.)],
            scan: super::scan::Exposure::OFF,
            zoom: 1.,
        };
        scale.is_finite().then_some(view)
    }
}

fn normalized(m: DMat3) -> Option<[f64; 9]> {
    if !m.is_finite() || m.z_axis.z <= 1.0e-9 {
        return None;
    }
    let normalized = m * m.z_axis.z.recip();
    (normalized.determinant() > 1.0e-9).then(|| normalized.to_cols_array())
}

impl StabilizedView {
    pub(super) const IDENTITY: Self = Self {
        linear: [1., 0., 0., 1.],
        perspective: [0.; 2],
        source_offset: [0.; 2],
        scan: super::scan::Exposure::OFF,
        zoom: 1.,
    };

    /// Evaluate an inverse mapping in complete-frame edge-normalized coordinates.
    pub fn source_position(self, output: [f64; 2]) -> Option<[f64; 2]> {
        if self.zoom <= 0. {
            return None;
        }
        let [x, y] = output.map(|v| (v - 0.5) / self.zoom);
        let w = self.perspective[0] * x + self.perspective[1] * y + 1.;
        if w <= 1.0e-6 {
            return None;
        }
        let z = std::array::from_fn(|i| {
            (self.linear[2 * i] * x + self.linear[2 * i + 1] * y + self.source_offset[i]) / w
        });
        self.scan.observed(z).map(|q| q.map(|v| v + 0.5))
    }

    // Along every center-to-corner ray each bound is linear before division.
    // A common safe inverse zoom is the intersection of all half-spaces.
    pub(super) fn required_zoom(self, aperture: f64, usable: [f64; 2]) -> f64 {
        // The centered action rectangle spans [-aperture/2, aperture/2].
        // Keep w strictly above the samplers' common horizon threshold.
        let [p, q] = self.perspective;
        let mut zoom = (aperture * (p.abs() + q.abs()) * 0.5 / (1. - 2.0e-6)).max(1.);
        for (i, span) in usable.into_iter().enumerate() {
            for side in [-1., 1.] {
                let margin = span - 2. * side * self.source_offset[i];
                if margin < 0. || (margin == 0. && aperture > 0.) {
                    return f64::INFINITY;
                }
                let dx = side * self.linear[2 * i] - 0.5 * span * self.perspective[0];
                let dy = side * self.linear[2 * i + 1] - 0.5 * span * self.perspective[1];
                if aperture > 0. {
                    zoom = zoom.max(aperture * (dx.abs() + dy.abs()) / margin);
                }
            }
        }
        zoom
    }

    /// Whether any output corner extends beyond the source after framing.
    pub fn exposes_edges(self) -> bool {
        [[0., 0.], [0., 1.], [1., 0.], [1., 1.]].iter().any(|&corner| {
            self.source_position(corner)
                .is_none_or(|p| p.iter().any(|v| (v - 0.5).abs() > 0.5 + f64::EPSILON))
        })
    }

    // Interpolate at fixed homogeneous center weight. The same framing
    // inequalities then hold between adjacent observations as at both ends.
    pub(super) fn interpolate(self, other: Self, phase: f64) -> Self {
        fn lerp<const N: usize>(a: [f64; N], b: [f64; N], phase: f64) -> [f64; N] {
            std::array::from_fn(|i| a[i] + (b[i] - a[i]) * phase)
        }
        Self {
            linear: lerp(self.linear, other.linear, phase),
            perspective: lerp(self.perspective, other.perspective, phase),
            source_offset: lerp(self.source_offset, other.source_offset, phase),
            scan: self.scan.interpolate(other.scan, phase),
            zoom: self.zoom,
        }
    }
}
