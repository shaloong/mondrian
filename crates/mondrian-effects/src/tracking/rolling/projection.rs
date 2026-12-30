//! Interpolate measured displacements in real sample time, then solve for
//! the scan coordinate of the observed source (not the destination row).
use super::{
    grid, Estimate, RollingMesh, RollingMethod, RollingMotion, RollingSettings, ScanDirection,
    Segment, TimelineTime, TrackingError, LOCAL_UNITS,
};
use glam::DVec2;

impl Estimate {
    fn displacement(&self, p: DVec2, size: DVec2, cells: [usize; 2], detail: f64) -> DVec2 {
        let linear = DVec2::from_array(self.linear.map(f64::from));
        let center = DVec2::from_array(self.center.map(f64::from));
        let camera = center + linear.rotate((p - DVec2::splat(0.5)) * size) / size;
        if detail == 0. {
            return camera;
        }
        let [nx, ny] = cells;
        let q = p * DVec2::new(nx as f64, ny as f64) - DVec2::splat(0.5);
        let x = q.x.round() as i32;
        let y = q.y.round() as i32;
        let mut sum = DVec2::ZERO;
        let mut norm = 0.;
        // Compact continuous falloff: low detail averages neighbors,
        // high detail preserves local departures from camera motion.
        for j in (y - 1).max(0)..=(y + 1).min(ny as i32 - 1) {
            for i in (x - 1).max(0)..=(x + 1).min(nx as i32 - 1) {
                let [dx, dy, confidence] = self.local[j as usize * nx + i as usize];
                let k = |distance: f64| (1. - (distance / 1.5).powi(2)).max(0.);
                let weight = k(q.x - f64::from(i)) * k(q.y - f64::from(j));
                let w = weight * weight * (1. - detail + detail * weight * weight);
                norm += w;
                sum += w * f64::from(confidence) / 255. * DVec2::new(f64::from(dx), f64::from(dy));
            }
        }
        camera + sum * (0.25 + 0.75 * detail) / (norm * LOCAL_UNITS)
    }
}

#[derive(Clone, Copy)]
struct Span<'a> {
    model: &'a Estimate,
    duration: f64,
}

fn span(data: &RollingMotion, i: usize) -> Option<Span<'_>> {
    let Segment::Measured(model) = data.segments.get(i)? else {
        return None;
    };
    Some(Span {
        model,
        duration: data.times[i + 1].distance_from_f64(data.times[i]),
    })
}

struct Window<'a> {
    spans: [Option<Span<'a>>; 5],
    // Unit time in this window is the duration of the middle span.
    t: f64,
    readout: f64,
    first: bool,
    last: bool,
}

fn window(data: &RollingMotion, time: TimelineTime, rate: f32) -> Option<Window<'_>> {
    let i = match data.times.binary_search(&time) {
        Ok(i) if span(data, i).is_some() => i,
        Ok(i) | Err(i) => i.checked_sub(1)?,
    };
    let middle = span(data, i)?;
    let t = time.distance_from_f64(data.times[i]) / middle.duration;
    if !(0.0..=1.).contains(&t) {
        return None;
    }
    let spans = std::array::from_fn(|j| (i + j).checked_sub(2).and_then(|k| span(data, k)));
    // Harmonic mean: one scan half cannot reach through a short neighbor.
    // Both curves agree on the physical readout period at a shared knot.
    let period =
        |s: Option<Span<'_>>| s.map_or(1., |v| 2. * v.duration / (middle.duration + v.duration));
    let readout = ((1. - t) * period(spans[1]) + t * period(spans[3])) * f64::from(rate) / 100.;
    Some(Window {
        spans,
        t,
        readout,
        first: i == 0,
        last: i + 1 == data.segments.len(),
    })
}

#[derive(Clone, Copy)]
struct Curve {
    start: DVec2,
    end: DVec2,
    delta: DVec2,
    duration: f64,
}

impl Curve {
    fn position(self, t: f64) -> DVec2 {
        let s = 1. - t;
        self.delta * (t * t * (3. - 2. * t)) + self.start * (s * s * t) - self.end * (s * t * t)
    }
}

fn slope(main: (DVec2, f64), other: Option<(DVec2, f64)>) -> DVec2 {
    let (delta, dt) = main;
    let Some((adjacent, d)) = other else {
        return delta;
    };
    // Weighted derivative of the local quadratic. Refuse ringing on
    // reversals or a very short neighboring interval.
    let proposed = (delta * d + adjacent * (dt * dt / d)) / (d + dt);
    if proposed.dot(delta) <= 0. {
        return DVec2::ZERO;
    }
    let max = 2. * delta.length();
    if proposed.length() > max {
        proposed.normalize() * max
    } else {
        proposed
    }
}

struct Path {
    left: Option<Curve>,
    center: Curve,
    right: Option<Curve>,
    first: bool,
    last: bool,
}

impl Window<'_> {
    fn path(&self, p: DVec2, size: DVec2, cells: [usize; 2], detail: f64) -> Path {
        let observed = self.spans.map(|s| {
            s.map(|span| {
                (
                    span.model.displacement(p, size, cells, detail),
                    span.duration,
                )
            })
        });
        let curve = |i: usize| {
            let main = observed[i]?;
            Some(Curve {
                start: slope(main, observed[i - 1]),
                end: slope(main, observed[i + 1]),
                delta: main.0,
                duration: main.1,
            })
        };
        Path {
            left: curve(1),
            center: curve(2).expect("measured center span"),
            right: curve(3),
            first: self.first,
            last: self.last,
        }
    }
}

impl Path {
    fn at(&self, t: f64) -> DVec2 {
        if t < 0. {
            if let Some(left) = self.left {
                return left.position((1. + t * self.center.duration / left.duration).max(0.))
                    - left.delta;
            }
            return if self.first {
                self.center.start * t
            } else {
                DVec2::ZERO
            };
        }
        if t > 1. {
            if let Some(right) = self.right {
                return self.center.delta
                    + right.position(((t - 1.) * self.center.duration / right.duration).min(1.));
            }
            return self.center.delta
                + if self.last {
                    self.center.end * (t - 1.)
                } else {
                    DVec2::ZERO
                };
        }
        self.center.position(t)
    }

    fn invert(&self, p: DVec2, t: f64, readout: f64, direction: ScanDirection) -> DVec2 {
        let (axis, sign) = match direction {
            ScanDirection::TopToBottom => (1, 1.),
            ScanDirection::BottomToTop => (1, -1.),
            ScanDirection::LeftToRight => (0, 1.),
            ScanDirection::RightToLeft => (0, -1.),
        };
        let reference = self.at(t);
        let offset = |q: f64| self.at(t + readout * sign * (q - 0.5)) - reference;
        let mut q = p[axis];
        for _ in 0..8 {
            let d = offset(q);
            let next = (p[axis] + d[axis]).clamp(0., 1.);
            if (next - q).abs() < 1e-10 {
                return d;
            }
            q = next;
        }
        // A fast pan parallel to the readout can converge slowly. The
        // clamped scan equation brackets a root on the unit interval.
        let (mut low, mut high) = (0., 1.);
        for _ in 0..28 {
            q = (low + high) * 0.5;
            if p[axis] + offset(q)[axis] > q {
                low = q;
            } else {
                high = q;
            }
        }
        offset(q)
    }
}

fn regular(mesh: &RollingMesh) -> bool {
    let [w, h] = mesh.size.map(|v| v as usize);
    let scale = DVec2::new((w - 1) as f64, (h - 1) as f64);
    let offset = |index: usize| DVec2::from_array(mesh.offsets[index].map(f64::from)) * scale;
    for y in 0..h - 1 {
        for x in 0..w - 1 {
            let i = y * w + x;
            let [a, b, c, d] = [i, i + 1, i + w, i + w + 1].map(offset);
            let horizontal = [DVec2::X + b - a, DVec2::X + d - c];
            let vertical = [DVec2::Y + c - a, DVec2::Y + d - b];
            // The bilinear Jacobian determinant is affine over the cell,
            // so its minimum occurs at one of these four corners.
            if horizontal.iter().any(|u| vertical.iter().any(|v| u.perp_dot(*v) < 0.05)) {
                return false;
            }
        }
    }
    true
}

pub(super) fn mesh(
    data: &RollingMotion,
    time: TimelineTime,
    settings: RollingSettings,
) -> Result<Option<RollingMesh>, TrackingError> {
    if settings.rate == 0. || time < data.times[0] || time > data.times[data.times.len() - 1] {
        return Ok(None);
    }
    let Some(window) = window(data, time, settings.rate) else {
        return Ok(None);
    };
    let detail = if settings.method == RollingMethod::PixelMotion {
        f64::from(settings.detail) / 100.
    } else {
        0.
    };
    let count = 16 + 2 * (detail * 24.).round() as u32;
    let size = DVec2::from_array(data.raster.map(f64::from));
    let mut offsets = Vec::with_capacity((count + 1).pow(2) as usize);
    for y in 0..=count {
        for x in 0..=count {
            let p = DVec2::new(f64::from(x), f64::from(y)) / f64::from(count);
            let path = window.path(p, size, grid(data.detailed), detail);
            let d = path.invert(p, window.t, window.readout, settings.direction);
            if !d.is_finite() {
                return Err(TrackingError::DegenerateTransform);
            }
            offsets.push(d.as_vec2().to_array());
        }
    }
    let result = RollingMesh {
        size: [count + 1; 2],
        offsets: offsets.into_boxed_slice(),
    };
    if result.offsets.iter().flatten().all(|v| *v == 0.) || !regular(&result) {
        return Ok(None);
    }
    Ok(Some(result))
}
