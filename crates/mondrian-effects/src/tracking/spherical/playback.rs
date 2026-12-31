use super::{
    invalid, SphericalDirection, SphericalMotion, SphericalSettings, TimelineTime, TrackingError,
};
use glam::{DMat3, DQuat, DVec3};

/// A single uninterrupted run sampled relative to the exact query time.
/// Searching in relative seconds retains short spans at large time origins.
struct Window<'a> {
    motion: &'a SphericalMotion,
    time: TimelineTime,
    first: usize,
    end: usize,
}

impl<'a> Window<'a> {
    fn new(motion: &'a SphericalMotion, time: TimelineTime) -> Option<Self> {
        let first = match motion.times.binary_search(&time) {
            Ok(i) => motion.path[i].first,
            Err(i) if i > 0 && i < motion.path.len() && motion.path[i].first != i => {
                motion.path[i].first
            }
            Err(_) => return None,
        };
        let end = motion.path.partition_point(|k| k.first <= first);
        (end > first + 1).then_some(Self { motion, time, first, end })
    }

    fn pose_at(&self, offset: f64) -> DQuat {
        let stamps = &self.motion.times[self.first..self.end];
        let path = &self.motion.path[self.first..self.end];
        let index = stamps.partition_point(|stamp| stamp.distance_from_f64(self.time) < offset);
        if index == 0 {
            return path[0].pose;
        }
        if index == stamps.len() {
            return path[index - 1].pose;
        }
        let a = stamps[index - 1].distance_from_f64(self.time);
        let b = stamps[index].distance_from_f64(self.time);
        let t = ((offset - a) / (b - a)).clamp(0., 1.);
        path[index - 1].pose.slerp(path[index].pose, t).normalize()
    }

    /// Average the relative rotation vectors under a triangular time kernel.
    /// Symmetric taps cancel constant angular velocity in the shot interior.
    /// Hold shot endpoints, including at gaps. Taper samples near a half-turn
    /// where the shortest rotation changes sign and the logarithm is ambiguous.
    fn correction(&self, raw: DQuat, radius: f64, direction: SphericalDirection) -> DQuat {
        if radius == 0. {
            return DQuat::IDENTITY;
        }
        const TAPS: usize = 32;
        let mut sum = DVec3::ZERO;
        let mut total = TAPS as f64;
        for i in 1..TAPS {
            let offset = radius * i as f64 / TAPS as f64;
            for t in [-offset, offset] {
                let mut q = raw * self.pose_at(t).conjugate();
                if q.w < 0. {
                    q = -q;
                }
                let weight = (TAPS - i) as f64 * (q.w * 4.).min(1.);
                sum += q.to_scaled_axis() * weight;
                total += weight;
            }
        }
        let delta = sum / total;
        match direction {
            SphericalDirection::All => DQuat::from_scaled_axis(delta),
            SphericalDirection::Horizontal => DQuat::from_rotation_y(delta.y),
            SphericalDirection::Vertical => DQuat::from_rotation_x(delta.x),
        }
    }
}

impl SphericalMotion {
    /// Row-major matrix mapping an output bearing into the source frame
    /// (+X right, +Y up, +Z forward). The first and last measured times are
    /// inclusive. Gaps, isolated measurements and identity need no resampling.
    pub fn correction_at(
        &self,
        time: TimelineTime,
        settings: SphericalSettings,
    ) -> Result<Option<[[f64; 3]; 3]>, TrackingError> {
        if !(0.0..=100.0).contains(&settings.smoothing) {
            return Err(invalid("spherical smoothing must be in 0..=100"));
        }
        let Some(window) = Window::new(self, time) else {
            return Ok(None);
        };
        let raw = window.pose_at(0.);
        let radius = f64::from(settings.smoothing) / 100.;
        let mut correction = window.correction(raw, radius, settings.direction);
        if settings.keep_level {
            // Apply roll in the stabilized output plane. Looking straight up
            // or down makes roll undefined, so fade to no adjustment.
            let up = correction.conjugate() * (raw * DVec3::Y);
            let strength = (up.x.hypot(up.y) / 0.1).min(1.);
            let angle = up.x.atan2(up.y) * strength;
            correction *= DQuat::from_rotation_z(-angle);
        }
        if correction.xyz().length_squared() < 1e-24 {
            return Ok(None);
        }
        Ok(Some(
            DMat3::from_quat(correction.normalize()).transpose().to_cols_array_2d(),
        ))
    }
}
