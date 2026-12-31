//! Sample the interior of a clip mask at birth, in normalized layer space.
//! The shape is an emission region, independent of compositing feather,
//! opacity and blend mode. The renderer receives only frozen particle anchors.

use super::ParticleError;
use crate::{
    mask_path_stroke::{admit_shapes, flatten_shape, Work},
    MaskComponent, MaskShape,
};
use glam::DVec2;
use mondrian_core::TimelineTime;
use std::borrow::Cow;

#[cfg(test)]
mod tests;

// An invariant flattening tolerance prevents proxy size or GPU selection
// from changing births. The shared flattener uses 1/8 of a grid unit.
const REFERENCE: f64 = 8192.;
const MAX_ITEMS: usize = 65_536;
const MAX_VISITS: usize = 8 * 1024 * 1024;

pub(super) struct MaskEmitter<'a> {
    track: &'a MaskComponent,
    held: Option<&'a MaskShape>,
    region: Region,
    remaining: usize,
}

impl<'a> MaskEmitter<'a> {
    pub(super) fn new(track: &'a MaskComponent) -> Result<Self, ParticleError> {
        if track.shape_keyframes().is_empty()
            || track
                .shape_keyframes()
                .iter()
                .any(|key| matches!(key.shape, MaskShape::Path { closed: false, .. }))
        {
            return Err(ParticleError::InvalidControl(
                "emitter_mask requires closed geometry",
            ));
        }
        Ok(Self {
            track,
            held: None,
            region: Region::Empty,
            remaining: MAX_VISITS,
        })
    }

    pub(super) fn sample(
        &mut self,
        birth: TimelineTime,
        uv: [f64; 2],
    ) -> Result<Option<[f32; 2]>, ParticleError> {
        let shape = self.track.shape_at(birth);
        // Births are ordered. Only the current held key needs to stay
        // resident, and linearly interpolated geometry is never reused.
        let held = match &shape {
            Cow::Borrowed(key) => Some(*key),
            Cow::Owned(_) => None,
        };
        if !self.held.zip(held).is_some_and(|(old, new)| std::ptr::eq(old, new)) {
            self.region = Region::new(&shape, &mut self.remaining)?;
            self.held = held;
        }
        Ok(self.region.sample(uv).map(|p| p.as_vec2().to_array()))
    }
}

enum Region {
    Empty,
    Rectangle { origin: DVec2, size: DVec2 },
    Ellipse { center: DVec2, radii: DVec2 },
    Polygon(Vec<Band>),
}

impl Region {
    fn new(shape: &MaskShape, remaining: &mut usize) -> Result<Self, ParticleError> {
        match *shape {
            MaskShape::Rectangle { x, y, width, height, corner_radius: 0. } => {
                let origin = DVec2::new(f64::from(x), f64::from(y));
                let size = DVec2::new(f64::from(width), f64::from(height));
                if !origin.is_finite() || !size.is_finite() || size.min_element() < 0. {
                    return Err(ParticleError::InvalidControl("emitter_mask rectangle"));
                }
                Ok(if size.min_element() == 0. {
                    Self::Empty
                } else {
                    Self::Rectangle { origin, size }
                })
            }
            MaskShape::Ellipse { center, radii } => {
                if !center.is_finite() || !radii.is_finite() || radii.min_element() < 0. {
                    return Err(ParticleError::InvalidControl("emitter_mask ellipse"));
                }
                Ok(if radii.min_element() == 0. {
                    Self::Empty
                } else {
                    Self::Ellipse { center: center.as_dvec2(), radii: radii.as_dvec2() }
                })
            }
            MaskShape::Rectangle { .. } | MaskShape::Path { .. } => {
                admit_shapes(std::iter::once(shape)).map_err(|_| ParticleError::MaskBudget)?;
                let mut vertices = Vec::new();
                let path = flatten_shape(
                    shape,
                    DVec2::splat(REFERENCE),
                    &mut vertices,
                    &mut Work::new(&mut || Ok::<_, ()>(())),
                )
                .map_err(|_| ParticleError::InvalidControl("emitter_mask geometry"))?;
                if !path.closed {
                    return Err(ParticleError::InvalidControl(
                        "emitter_mask requires closed geometry",
                    ));
                }
                charge(remaining, vertices.len())?;
                let mut edges = Vec::new();
                for pair in vertices.windows(2) {
                    let (a, b) = (pair[0].point / REFERENCE, pair[1].point / REFERENCE);
                    if a.y != b.y {
                        push(&mut edges, if a.y < b.y { Edge(a, b) } else { Edge(b, a) })?;
                    }
                }
                Ok(Self::Polygon(bands(edges, remaining)?))
            }
        }
    }

    fn sample(&self, [u, v]: [f64; 2]) -> Option<DVec2> {
        match self {
            Self::Empty => None,
            Self::Rectangle { origin, size } => Some(*origin + *size * DVec2::new(u, v)),
            Self::Ellipse { center, radii } => {
                let (s, c) = (std::f64::consts::TAU * u).sin_cos();
                Some(*center + *radii * DVec2::new(c, s) * v.sqrt())
            }
            Self::Polygon(bands) => {
                let area = u * bands.last()?.cumulative;
                let index = bands.partition_point(|b| b.cumulative <= area).min(bands.len() - 1);
                let before = if index == 0 {
                    0.
                } else {
                    bands[index - 1].cumulative
                };
                let band = &bands[index];
                Some(band.point((area - before) / (band.cumulative - before), v))
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Edge(DVec2, DVec2);

impl Edge {
    fn x(self, y: f64) -> f64 {
        if y == self.1.y {
            return self.1.x;
        }
        self.0.x + (self.1.x - self.0.x) * ((y - self.0.y) / (self.1.y - self.0.y))
    }
}

// Between successive vertex or crossing heights, each interior span
// is a trapezoid. Its width is linear and its integral is quadratic.
struct Band {
    y: [f64; 2],
    left: [f64; 2],
    width: [f64; 2],
    cumulative: f64,
}

impl Band {
    fn point(&self, fraction: f64, v: f64) -> DVec2 {
        let [a, b] = self.width;
        // Stable inverse of the normalized area integral, including
        // triangular bands with a vanishing first or last width.
        let t = if fraction == 0. {
            0.
        } else {
            fraction * (a + b) / (a + ((1. - fraction) * a * a + fraction * b * b).sqrt())
        };
        let lerp = |[x, y]: [f64; 2]| x + (y - x) * t;
        DVec2::new(lerp(self.left) + v * lerp(self.width), lerp(self.y))
    }
}

fn push<T>(out: &mut Vec<T>, value: T) -> Result<(), ParticleError> {
    if out.len() == MAX_ITEMS {
        return Err(ParticleError::MaskBudget);
    }
    out.try_reserve(1).map_err(|_| ParticleError::Allocation)?;
    out.push(value);
    Ok(())
}

fn charge(remaining: &mut usize, work: usize) -> Result<(), ParticleError> {
    *remaining = remaining.checked_sub(work).ok_or(ParticleError::MaskBudget)?;
    Ok(())
}

fn bands(mut edges: Vec<Edge>, remaining: &mut usize) -> Result<Vec<Band>, ParticleError> {
    edges.sort_unstable_by(|a, b| a.0.y.total_cmp(&b.0.y));
    let mut events = Vec::new();
    let mut active: Vec<Edge> = Vec::new();
    for &edge in &edges {
        let lo = edge.0.y;
        push(&mut events, lo)?;
        push(&mut events, edge.1.y)?;
        charge(remaining, active.len())?;
        active.retain(|other| other.1.y > lo);
        for &other in &active {
            let hi = other.1.y.min(edge.1.y);
            let a = edge.x(lo) - other.x(lo);
            let b = edge.x(hi) - other.x(hi);
            if a * b < 0. {
                push(&mut events, lo + (hi - lo) * a / (a - b))?;
            }
        }
        push(&mut active, edge)?;
    }
    events.sort_unstable_by(f64::total_cmp);
    events.dedup();
    active.clear();
    let mut out = Vec::new();
    let mut cumulative = 0.;
    let mut start = 0;
    for pair in events.windows(2) {
        let y = [pair[0], pair[1]];
        while start < edges.len() && edges[start].0.y <= y[0] {
            push(&mut active, edges[start])?;
            start += 1;
        }
        charge(remaining, active.len())?;
        active.retain(|edge| edge.1.y >= y[1]);
        let mid = (y[0] + y[1]) * 0.5;
        active.sort_unstable_by(|a, b| a.x(mid).total_cmp(&b.x(mid)));
        if !active.len().is_multiple_of(2) {
            return Err(ParticleError::InvalidControl(
                "emitter_mask crossing parity",
            ));
        }
        for edges in active.chunks_exact(2) {
            let left = y.map(|h| edges[0].x(h));
            let width = [0, 1].map(|i| (edges[1].x(y[i]) - left[i]).max(0.));
            let area = (y[1] - y[0]) * (width[0] + width[1]) * 0.5;
            if cumulative + area > cumulative {
                cumulative += area;
                push(&mut out, Band { y, left, width, cumulative })?;
            }
        }
    }
    Ok(out)
}
