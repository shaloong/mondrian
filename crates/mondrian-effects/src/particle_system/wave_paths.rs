//! Immutable wave geometry. Analytic circles and straight polygons need
//! no table. A curved polygon shares one folded half-sector across all
//! sides. Mask contours use an ordered, normalized, closed polyline.
use super::{ParticleError, WaveOutline};
use crate::{
    mask_path_stroke::{flatten_shape, Work},
    MaskShape,
};
use glam::{DVec2, Vec2};
use std::hash::{Hash, Hasher};

const MAX_SEGMENTS: usize = 1 << 20;
const MAX_PER_WAVE: usize = 16_384;
pub(crate) const CURVE_SEGMENTS: usize = 16;

/// Shared path payload in wave-birth order. Coordinates are local to the
/// wave's center, before motion, rotation and physical radial expansion.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WavePaths {
    pub(super) image: Option<super::wave_image::ImageContour>,
    pub(super) spans: Vec<PathSpan>,
    pub(super) segments: Vec<[f32; 4]>,
    pub(super) max_cost: usize,
}

impl Hash for WavePaths {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.spans.len().hash(state);
        self.image.hash(state);
        for span in &self.spans {
            span.range.hash(state);
        }
        self.segments.len().hash(state);
        for line in &self.segments {
            line.map(|v| if v == 0. { 0 } else { v.to_bits() }).hash(state);
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct PathSpan {
    pub(super) range: [u32; 2],
    pub(super) band: [f32; 2],
}

impl WavePaths {
    pub(crate) fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.spans.capacity() * std::mem::size_of::<PathSpan>()
            + self.segments.capacity() * std::mem::size_of::<[f32; 4]>()
    }

    pub(crate) fn attach(&mut self, span: PathSpan) -> Result<(), ParticleError> {
        self.max_cost = self.max_cost.max(span.range[1] as usize);
        self.spans.try_reserve(1).map_err(|_| ParticleError::Allocation)?;
        self.spans.push(span);
        Ok(())
    }

    pub(crate) fn has_geometry(&self) -> bool {
        !self.segments.is_empty()
    }

    fn append(
        &mut self,
        points: impl IntoIterator<Item = Vec2>,
    ) -> Result<PathSpan, ParticleError> {
        let start = self.segments.len();
        let mut previous: Option<Vec2> = None;
        let mut inner = f32::MAX;
        let mut outer = 0f32;
        for b in points {
            if let Some(a) = previous
                && a != b
            {
                if self.segments.len() >= MAX_SEGMENTS
                    || self.segments.len() - start >= MAX_PER_WAVE
                {
                    return Err(ParticleError::WaveBudget);
                }
                let ab = b - a;
                let t = (-a.dot(ab) / ab.length_squared().max(f32::MIN_POSITIVE)).clamp(0., 1.);
                inner = inner.min((a + ab * t).length());
                outer = outer.max(a.length()).max(b.length());
                self.segments.try_reserve(1).map_err(|_| ParticleError::Allocation)?;
                self.segments.push([a.x, a.y, b.x, b.y]);
            }
            previous = Some(b);
        }
        Ok(PathSpan {
            range: [start as u32, (self.segments.len() - start) as u32],
            band: [inner, outer],
        })
    }

    pub(crate) fn curve(
        &mut self,
        wave: WaveOutline,
        size: f32,
        bend: f32,
    ) -> Result<PathSpan, ParticleError> {
        let start = Vec2::X;
        let end = Vec2::from_array(wave.edge(1.));
        let (sin, cos) = wave.half_angle.sin_cos();
        let length = (end - start).length() * size;
        let a = start + Vec2::Y * length * (0.25 + 0.5 * bend);
        let b = end - Vec2::new(-sin, cos) * length * (0.75 - 0.5 * bend);
        self.append((0..=CURVE_SEGMENTS).map(|i| {
            let t = i as f32 / CURVE_SEGMENTS as f32;
            let ab = a.lerp(b, t);
            let first = start.lerp(a, t).lerp(ab, t);
            let last = ab.lerp(b.lerp(end, t), t);
            first.lerp(last, t)
        }))
    }

    pub(crate) fn mask(&mut self, shape: &MaskShape) -> Result<Option<PathSpan>, ParticleError> {
        let mut vertices = Vec::new();
        let path = flatten_shape(
            shape,
            DVec2::splat(4096.),
            &mut vertices,
            &mut Work::new(&mut || Ok::<_, ()>(())),
        )
        .map_err(|_| ParticleError::InvalidControl("wave mask"))?;
        if !path.closed {
            return Err(ParticleError::InvalidControl("wave mask must be closed"));
        }
        if vertices.len() < 4 {
            return Ok(None);
        }
        let (mut lo, mut hi) = (vertices[0].point, vertices[0].point);
        for v in &vertices {
            lo = lo.min(v.point);
            hi = hi.max(v.point);
        }
        if (hi - lo).min_element() == 0. {
            return Ok(None);
        }
        let center = (hi + lo) * 0.5;
        let radius = vertices.iter().map(|v| v.point.distance(center)).fold(0., f64::max);
        self.append(vertices.iter().map(|v| ((v.point - center) / radius).as_vec2()))
            .map(Some)
    }
}

/// Signed distance to the nearest segment. Closed contours use even-odd
/// interior classification, while the directed sector has no closing edge.
pub(super) fn distance(point: [f32; 2], radius: f32, angle: f32, segments: &[[f32; 4]]) -> f32 {
    let mut p = Vec2::from_array(point);
    if radius == 0. {
        return p.length();
    }
    if angle > 0. {
        let period = 2. * angle;
        let sector = (p.y.atan2(p.x) / period).round() * period;
        let (s, c) = sector.sin_cos();
        p = Vec2::new(c * p.x + s * p.y, (c * p.y - s * p.x).abs());
    }
    let mut best = f32::MAX;
    let mut inside = false;
    for &[x, y, z, w] in segments {
        let a = Vec2::new(x, y) * radius;
        let b = Vec2::new(z, w) * radius;
        let edge = b - a;
        let delta = p - a;
        let t = (delta.dot(edge) / edge.length_squared().max(f32::MIN_POSITIVE)).clamp(0., 1.);
        let d = (delta - t * edge).length_squared();
        let left = edge.perp_dot(delta) > 0.;
        if angle == 0. {
            if (a.y > p.y) != (b.y > p.y) && left == (b.y > a.y) {
                inside = !inside;
            }
        } else if d < best {
            inside = left;
        }
        best = best.min(d);
    }
    if inside {
        -best.sqrt()
    } else {
        best.sqrt()
    }
}
