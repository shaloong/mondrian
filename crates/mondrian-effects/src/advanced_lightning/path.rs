use std::f32::consts::TAU;

type Point = [f32; 2];
const MAX_SEGMENTS: usize = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    Direction,
    Strike,
    Breaking,
    Bounce,
    Omni,
    Anywhere,
    Vertical,
    TwoWayStrike,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Fractal {
    Linear,
    SemiLinear,
    Spline,
}

#[derive(Clone, Copy)]
pub struct PathSettings {
    pub mode: Mode,
    pub origin: Point,
    pub context: Point,
    pub extent: Point,
    pub seed: u32,
    pub turbulence: f32,
    pub fork_density: f32,
    pub complexity: u32,
    pub minimum_fork_distance: f32,
    pub fractal: Fractal,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Vertex {
    pub point: Point,
    pub tangent: Point,
    pub distance: f32,
    pub anchored: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Chain {
    pub start: usize,
    pub len: usize,
    pub parent: Option<usize>,
    pub strength_phase: f32,
}

#[derive(Debug, Default, PartialEq)]
pub struct Path {
    pub vertices: Vec<Vertex>,
    pub chains: Vec<Chain>,
}

struct PathBuilder {
    settings: PathSettings,
    path: Path,
    segment_count: usize,
}

impl Path {
    /// The grade supplies finite physical-pixel coordinates and an author complexity from 1 to 10.
    pub fn new(settings: PathSettings) -> Self {
        let mut builder = PathBuilder { settings, path: Self::default(), segment_count: 0 };
        builder.add_main_chains();
        let main_count = builder.path.chains.len();
        builder.add_forks(0..main_count, 0);
        let first_order_count = builder.path.chains.len();
        builder.add_forks(main_count..first_order_count, 1);
        builder.path
    }
}

impl PathBuilder {
    fn add_main_chains(&mut self) {
        let s = self.settings;
        let delta = sub(s.context, s.origin);
        let norm = length(delta);
        let direction = if norm <= f32::EPSILON {
            [0.0, 1.0]
        } else {
            mul(delta, norm.recip())
        };
        let steps = (4 + 3 * s.complexity) as usize;
        let ray_distance = ray_edge(s.origin, direction, s.extent).max(norm);
        match s.mode {
            Mode::Direction => {
                self.add_chain(
                    s.origin,
                    add(s.origin, mul(direction, ray_distance)),
                    steps,
                    None,
                );
            }
            Mode::Strike | Mode::Breaking => {
                self.add_chain(s.origin, s.context, steps, None);
            }
            Mode::Bounce => {
                let endpoint = add(s.origin, mul(direction, ray_distance * 1.65));
                self.add_chain(s.origin, endpoint, steps, None);
            }
            Mode::Omni | Mode::Anywhere => {
                let ray_count = 3 + s.complexity / 2;
                let base_angle = direction[1].atan2(direction[0]);
                for index in 0..ray_count {
                    let step = TAU / ray_count as f32;
                    let angle = base_angle + step * (index as f32 + 0.28 * noise(s.seed, index, 1));
                    let (sin, cos) = angle.sin_cos();
                    let radius = norm * (0.83 + 0.17 * noise(s.seed, index, 3));
                    let edge = add(s.origin, mul([cos, sin], radius));
                    let (start, end) = if s.mode == Mode::Omni {
                        (s.origin, edge)
                    } else {
                        (edge, s.origin)
                    };
                    self.add_chain(start, end, steps, None);
                }
            }
            Mode::Vertical => {
                self.add_chain(s.origin, [s.origin[0], s.extent[1]], steps, None);
            }
            Mode::TwoWayStrike => {
                let mid = add(
                    mul(add(s.origin, s.context), 0.5),
                    mul(normal(direction), 0.1 * norm * noise(s.seed, 0, 7)),
                );
                self.add_chain(s.origin, mid, steps / 2, None);
                self.add_chain(s.context, mid, steps / 2, None);
            }
        }
    }

    fn add_forks(&mut self, chains: std::ops::Range<usize>, generation: u32) {
        let s = self.settings;
        if s.fork_density == 0.0 {
            return;
        }
        for index in chains {
            let chain = self.path.chains[index];
            let total = self.path.vertices[chain.start + chain.len - 1].distance
                - self.path.vertices[chain.start].distance;
            let mut last_fork_distance = self.path.vertices[chain.start].distance;
            let spacing = s.minimum_fork_distance * (2.0 - s.fork_density);
            for parent in chain.start + 1..chain.start + chain.len - 1 {
                let vertex = self.path.vertices[parent];
                if vertex.distance < last_fork_distance + spacing {
                    continue;
                }
                let probability = s.fork_density / (1 + generation) as f32;
                if (noise(s.seed, parent as u32, 11) + 1.0) * 0.5 >= probability {
                    continue;
                }
                let side = noise(s.seed, parent as u32, 19);
                let spread = side.signum() * (0.28 + 0.85 * side.abs());
                let heading = add(vertex.tangent, mul(normal(vertex.tangent), spread));
                let heading = if s.mode == Mode::Breaking {
                    let toward_end = sub(s.context, vertex.point);
                    add(heading, mul(unit(toward_end), 0.35))
                } else {
                    heading
                };
                let span = total * (0.3 + 0.14 * noise(s.seed, parent as u32, 23));
                let end = add(vertex.point, mul(unit(heading), span));
                let steps = ((chain.len - 1) / 2).max(2);
                self.add_chain(vertex.point, end, steps, Some(parent));
                last_fork_distance = vertex.distance;
            }
        }
    }

    fn add_chain(&mut self, start: Point, end: Point, steps: usize, parent: Option<usize>) {
        let delta = sub(end, start);
        let span = length(delta);
        let s = self.settings;
        let subdivisions = if s.fractal == Fractal::Spline { 2 } else { 1 };
        let samples = (steps * subdivisions).min(MAX_SEGMENTS - self.segment_count);
        if span <= f32::EPSILON || samples == 0 {
            return;
        }
        let axis = mul(delta, span.recip());
        let lateral = normal(axis);
        let chain_index = self.path.chains.len() as u32;
        let first = self.path.vertices.len();
        let shift = |k: usize| -> f32 {
            if k == 0 || k == steps {
                return 0.0;
            }
            let t = k as f32 / steps as f32;
            let envelope = 4.0 * t * (1.0 - t);
            let low_frequency = (noise(s.seed, k as u32 / 4, chain_index * 3 + 1)
                * (4 - k % 4) as f32
                + noise(s.seed, k as u32 / 4 + 1, chain_index * 3 + 1) * (k % 4) as f32)
                * 0.25;
            let high_frequency = noise(s.seed, k as u32, chain_index * 3 + 2);
            let displacement = 0.7 * low_frequency + 0.3 * high_frequency;
            displacement * envelope * span * (0.035 * s.turbulence)
        };
        let mut last = parent.map_or(start, |index| self.path.vertices[index].point);
        let mut distance = parent.map_or(0.0, |index| self.path.vertices[index].distance);
        for k in 0..=samples {
            let point = if k == 0 {
                start
            } else if k == samples {
                end
            } else {
                let fraction = k as f32 / samples as f32;
                let knot = fraction * steps as f32;
                let lower = knot.floor() as usize;
                let offset = match s.fractal {
                    Fractal::Linear => shift(knot.round() as usize),
                    Fractal::SemiLinear => {
                        let nearest = knot.round() as usize;
                        (shift(nearest.saturating_sub(1))
                            + 6.0 * shift(nearest)
                            + shift((nearest + 1).min(steps)))
                            / 8.0
                    }
                    Fractal::Spline => {
                        let control = [
                            lower.saturating_sub(1),
                            lower,
                            (lower + 1).min(steps),
                            (lower + 2).min(steps),
                        ];
                        catmull_rom(control.map(shift), knot - lower as f32)
                    }
                };
                add(add(start, mul(delta, fraction)), mul(lateral, offset))
            };
            let point = if s.mode == Mode::Bounce {
                reflect_at_extent(point, s.extent)
            } else {
                point
            };
            let tangent = if k == 0 { axis } else { unit(sub(point, last)) };
            if k != 0 {
                distance += length(sub(point, last));
            }
            self.path.vertices.push(Vertex {
                point,
                tangent,
                distance,
                anchored: k == 0 || k == samples,
            });
            last = point;
        }
        self.path.chains.push(Chain {
            start: first,
            len: samples + 1,
            parent,
            strength_phase: noise(s.seed, chain_index, 31),
        });
        self.segment_count += samples;
    }
}

fn catmull_rom([a, b, c, d]: [f32; 4], t: f32) -> f32 {
    let start_slope = 0.5 * (c - a);
    let end_slope = 0.5 * (d - b);
    let delta = c - b;
    b + t
        * (start_slope
            + t * ((3.0 * delta - 2.0 * start_slope - end_slope)
                + t * (start_slope + end_slope - 2.0 * delta)))
}

fn reflect_at_extent(point: Point, extent: Point) -> Point {
    std::array::from_fn(|axis| {
        let position = point[axis].rem_euclid(2.0 * extent[axis]);
        position.min(2.0 * extent[axis] - position)
    })
}

fn ray_edge(origin: Point, direction: Point, extent: Point) -> f32 {
    let mut span = f32::INFINITY;
    for axis in 0..2 {
        let value = direction[axis];
        if value.abs() > f32::EPSILON {
            let edge = if value > 0.0 { extent[axis] } else { 0.0 };
            let distance = (edge - origin[axis]) / value;
            if distance >= 0.0 {
                span = span.min(distance);
            }
        }
    }
    if span.is_finite() {
        span
    } else {
        0.0
    }
}

fn add(a: Point, b: Point) -> Point {
    [a[0] + b[0], a[1] + b[1]]
}
fn sub(a: Point, b: Point) -> Point {
    [a[0] - b[0], a[1] - b[1]]
}
fn mul(p: Point, amount: f32) -> Point {
    [p[0] * amount, p[1] * amount]
}
fn normal(point: Point) -> Point {
    [-point[1], point[0]]
}
fn length(point: Point) -> f32 {
    point[0].hypot(point[1])
}

fn unit(point: Point) -> Point {
    let length = length(point);
    if length <= f32::EPSILON {
        [0.0, 0.0]
    } else {
        mul(point, length.recip())
    }
}

fn noise(seed: u32, index: u32, channel: u32) -> f32 {
    let mut value = seed ^ index.wrapping_mul(0x1b87_3593) ^ channel.wrapping_mul(0xcc9e_2d51);
    value ^= value >> 16;
    value = value.wrapping_mul(0x7feb_352d);
    value ^= value >> 15;
    value = value.wrapping_mul(0x846c_a68b);
    value ^= value >> 16;
    (value >> 8) as f32 * (2.0 / 16_777_216.0) - 1.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> PathSettings {
        PathSettings {
            mode: Mode::Strike,
            origin: [320.0, 90.0],
            context: [1800.0, 1060.0],
            extent: [1920.0, 1080.0],
            seed: 0,
            turbulence: 1.0,
            fork_density: 1.0,
            complexity: 10,
            minimum_fork_distance: 8.0,
            fractal: Fractal::Linear,
        }
    }

    #[test]
    fn every_shape_and_fractal_is_deterministic_and_bounded() {
        let modes = [
            Mode::Direction,
            Mode::Strike,
            Mode::Breaking,
            Mode::Bounce,
            Mode::Omni,
            Mode::Anywhere,
            Mode::Vertical,
            Mode::TwoWayStrike,
        ];
        for mode in modes {
            for fractal in [Fractal::Linear, Fractal::SemiLinear, Fractal::Spline] {
                let settings = PathSettings { mode, fractal, ..settings() };
                let path = Path::new(settings);
                assert_eq!(path, Path::new(settings));
                assert!(!path.chains.is_empty());
                assert!(
                    path.chains.iter().map(|chain| chain.len - 1).sum::<usize>() <= MAX_SEGMENTS
                );
                for chain in &path.chains {
                    let vertices = &path.vertices[chain.start..chain.start + chain.len];
                    assert!(vertices.windows(2).all(|pair| pair[0].distance <= pair[1].distance));
                    if let Some(parent) = chain.parent {
                        assert!(parent < chain.start);
                        assert_eq!(vertices[0].point, path.vertices[parent].point);
                    }
                }
            }
        }
    }

    #[test]
    fn strike_keeps_both_anchors_and_conductivity_changes_the_interior() {
        let s = PathSettings { fork_density: 0.0, ..settings() };
        let path = Path::new(s);
        assert_eq!(path.chains.len(), 1);
        assert_eq!(path.vertices[0].point, s.origin);
        assert_eq!(path.vertices.last().unwrap().point, s.context);
        let second = Path::new(PathSettings { seed: 1, ..s });
        assert_ne!(second.vertices[1].point, path.vertices[1].point);
        let merged = Path::new(PathSettings { mode: Mode::TwoWayStrike, ..s });
        let joint = merged.chains[1].start;
        assert_eq!(
            merged.vertices[joint - 1].point,
            merged.vertices.last().unwrap().point
        );
    }

    #[test]
    fn bounce_reflects_into_the_physical_raster() {
        let s = PathSettings { mode: Mode::Bounce, turbulence: 10.0, ..settings() };
        for vertex in Path::new(s).vertices {
            assert!((0.0..=s.extent[0]).contains(&vertex.point[0]));
            assert!((0.0..=s.extent[1]).contains(&vertex.point[1]));
        }
    }
}
