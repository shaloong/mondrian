//! First-order rolling-shutter correction from the measured camera path.
//! Sensor duration cannot be inferred from camera motion alone. The operator
//! supplies it. No second tracking pass and no local motion assumptions.

use super::{
    ScanDirection, SourceSampleTarget, StabilizationLink, StabilizationSample, StabilizedView,
};

#[cfg(test)]
mod tests;

// V(z) = translation + gradient * z. z is the ideal centered source point
// after undoing camera stabilization. V is per full, signed readout.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(super) struct Exposure {
    velocity: [f64; 6],
    axis: usize,
}

impl Exposure {
    pub(super) const OFF: Self = Self { velocity: [0.; 6], axis: 0 };

    pub(super) fn controls(self) -> [f32; 7] {
        let [x, y, a, b, c, d] = self.velocity.map(|v| if v == 0. { 0. } else { v as f32 });
        if [x, y, a, b, c, d] == [0.; 6] {
            return [0.; 7];
        }
        [x, y, a, b, c, d, (self.axis + 1) as f32]
    }

    pub(super) fn scaled(self, gain: f64) -> Self {
        if gain == 0. {
            return Self::OFF;
        }
        Self { velocity: self.velocity.map(|v| v * gain), ..self }
    }

    pub(super) fn interpolate(self, next: Self, phase: f64) -> Self {
        // The direction is static over an entire replay. Knots with no
        // supported estimate carry a zero field, never a synthetic neighbor.
        let axis = if self.velocity == [0.; 6] {
            next.axis
        } else {
            self.axis
        };
        let velocity =
            std::array::from_fn(|i| self.velocity[i] * (1. - phase) + next.velocity[i] * phase);
        Self { velocity, axis }
    }

    pub(super) fn sweep(self) -> [f64; 2] {
        let [x, y, a, b, c, d] = self.velocity.map(f64::abs);
        [x + 0.5 * (a + b), y + 0.5 * (c + d)]
    }

    fn regular(self) -> bool {
        let [_, _, a, b, c, d] = self.velocity.map(f64::abs);
        // On the unit image the velocity magnitude per axis is <= 1/4.
        // The implicit scan has denominator >= 3/4. Its displacement
        // Jacobian has infinity norm <= .2/2 + .25*1.1/.75 < 1,
        // precluding a fold. All three bounds survive convex interpolation.
        self.velocity.iter().all(|v| v.is_finite())
            && a + b <= 0.2
            && c + d <= 0.2
            && self.sweep().into_iter().all(|v| v <= 0.25)
    }

    pub(super) fn observed(self, z: [f64; 2]) -> Option<[f64; 2]> {
        if self.velocity == [0.; 6] {
            return Some(z);
        }
        let [x, y, a, b, c, d] = self.velocity;
        let v = [a * z[0] + b * z[1] + x, c * z[0] + d * z[1] + y];
        let denominator = 1. - v[self.axis];
        if denominator <= 0.5 {
            return None;
        }
        let t = z[self.axis] / denominator;
        Some([z[0] + t * v[0], z[1] + t * v[1]])
    }
}

/// Solve q = z + q[axis] V(z). Advancing time by the output row would
/// produce incorrect vertical motion and a crop-dependent phase.
#[inline]
pub(super) fn observe([x, y]: [f32; 2], [tx, ty, a, b, c, d, axis]: [f32; 7]) -> Option<[f32; 2]> {
    if axis == 0. {
        return Some([x, y]);
    }
    let dx = a * x + b * y + tx;
    let dy = c * x + d * y + ty;
    let (coordinate, speed) = if axis == 1. { (x, dx) } else { (y, dy) };
    let denominator = 1. - speed;
    if denominator <= 0.5 {
        return None;
    }
    let t = coordinate / denominator;
    Some([x + t * dx, y + t * dy])
}

struct Interval {
    delta: [f64; 6],
    duration: f64,
}

fn field(view: StabilizedView, raster: [u32; 2]) -> Option<[f64; 6]> {
    let [x, y] = view.source_offset;
    let [p, q] = view.perspective;
    let [a, b, c, d] = view.linear;
    // Center Jacobian of the full relative homography, expressed in source
    // coordinates. Reject strong keystone that the affine field cannot model.
    let [a, b, c, d] = [a - x * p, b - x * q, c - y * p, d - y * q];
    let [w, h] = raster.map(f64::from);
    let radius = 0.5 * (p.abs() + q.abs());
    let reach = 0.5 * ((a.abs() + b.abs()) * w).max((c.abs() + d.abs()) * h);
    if radius >= 1. || reach * radius / (1. - radius) > 0.5 {
        return None;
    }
    let delta = [x, y, a - 1., b, c, d - 1.];
    delta.iter().all(|v| v.is_finite()).then_some(delta)
}

fn interval(
    samples: &[StabilizationSample],
    targets: &[SourceSampleTarget],
    index: usize,
    other: usize,
    raster: [u32; 2],
) -> Option<Interval> {
    let StabilizationLink::Measured(quality) = samples[index.max(other)].link else {
        return None;
    };
    // A small foreground patch can drive a whole-frame motion estimate,
    // but cannot reliably describe displacement across an entire row scan.
    if quality.inlier_features < 8
        || quality.inlier_ratio < 0.65
        || quality.feature_coverage < 0.15
        || quality.rms_error_px > 1.
    {
        return None;
    }
    let duration = targets[other].time().distance_from_f64(targets[index].time());
    if !duration.is_finite() || duration == 0. {
        return None;
    }
    let aspect = f64::from(raster[0]) / f64::from(raster[1]);
    let relative = samples[other].pose.correction(samples[index].pose, aspect, false)?;
    let delta = field(relative, raster)?;
    let bound = Exposure { velocity: delta, axis: 0 }.sweep();
    let signal = (bound[0] * f64::from(raster[0])).max(bound[1] * f64::from(raster[1]));
    if signal < (1.5 * f64::from(quality.rms_error_px)).max(0.2) {
        return None;
    }
    Some(Interval { delta, duration })
}

fn centered(left: Interval, right: Interval, raster: [u32; 2]) -> Option<[f64; 6]> {
    // Repeated samples and a turn in the source time map have no
    // single differentiable scan clock at this knot.
    if left.duration.signum() == right.duration.signum() {
        return None;
    }
    let a = left.duration.abs();
    let b = right.duration.abs();
    if a.max(b) > 4. * a.min(b) {
        return None;
    }
    let l = left.delta.map(|d| d * left.duration.signum());
    let r = right.delta.map(|d| d * right.duration.signum());
    // Integral of the velocity dot product on the unit image. Reject
    // reversals and incompatible speed estimates without conflating
    // rotation with translation on a non-square source.
    let [w, h] = raster.map(|v| f64::from(v).powi(2));
    let inner = |u: [f64; 6], v: [f64; 6]| {
        w * (u[0] * v[0] + (u[2] * v[2] + u[3] * v[3]) / 12.)
            + h * (u[1] * v[1] + (u[4] * v[4] + u[5] * v[5]) / 12.)
    };
    let ll = inner(l, l);
    let rr = inner(r, r);
    if inner(l, r) < 0.5 * (ll * rr).sqrt()
        || ll * b * b > 9. * rr * a * a
        || rr * a * a > 9. * ll * b * b
    {
        return None;
    }
    // Nonuniform quadratic derivative times the harmonic mean source
    // period. Neither half-scan can cross a short adjacent interval.
    let wl = 2. * (b / (a + b)).powi(2);
    let wr = 2. * (a / (a + b)).powi(2);
    Some(std::array::from_fn(|i| wl * l[i] + wr * r[i]))
}

pub(super) fn estimate(
    samples: &[StabilizationSample],
    targets: &[SourceSampleTarget],
    index: usize,
    raster: [u32; 2],
    readout: f64,
    direction: ScanDirection,
) -> Exposure {
    let neighbor = |other| interval(samples, targets, index, other, raster);
    let velocity = match (index > 0, index + 1 < samples.len()) {
        (true, true) => neighbor(index - 1)
            .zip(neighbor(index + 1))
            .and_then(|(l, r)| centered(l, r, raster)),
        (false, false) => None,
        _ => neighbor(if index == 0 { 1 } else { index - 1 })
            .map(|s| s.delta.map(|d| d * s.duration.signum())),
    };
    let Some(velocity) = velocity else {
        return Exposure::OFF;
    };
    let (axis, sign) = direction.axis_and_sign();
    let result = Exposure {
        velocity: velocity.map(|d| d * sign * readout),
        axis,
    };
    if result.regular() {
        result
    } else {
        Exposure::OFF
    }
}
