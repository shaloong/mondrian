//! Clip an infinite repeat lattice to the author aperture once. All
//! boundaries are shared in f64 before conversion to the device packet.
use super::*;
use glam::DVec2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Pattern {
    Squares,
    Custom,
    Bricks,
    TallBricks,
    Slabs,
    Columns,
    Diamond,
    Slash,
    Backslash,
    Alternating,
    Windmill,
    Spokes,
    Split,
    Planks,
    Masonry,
    RandomDiagonal,
    Fracture,
    Chevron,
    Trapezoids,
    Weave,
    Skewed,
    Lozenges,
}
impl Pattern {
    pub const ALL: [Self; 22] = [
        Self::Bricks,
        Self::Squares,
        Self::Custom,
        Self::TallBricks,
        Self::Slabs,
        Self::Columns,
        Self::Diamond,
        Self::Slash,
        Self::Backslash,
        Self::Alternating,
        Self::Windmill,
        Self::Spokes,
        Self::Split,
        Self::Planks,
        Self::Masonry,
        Self::RandomDiagonal,
        Self::Fracture,
        Self::Chevron,
        Self::Trapezoids,
        Self::Weave,
        Self::Skewed,
        Self::Lozenges,
    ];
}

type Cell = [[f32; 4]; 5];
const LIMIT: usize = 200_000;

#[derive(Debug, Clone, PartialEq)]
pub struct Partition {
    pub(super) pattern: Pattern,
    pub(super) resolution: u32,
    pub(super) origin: [f32; 2],
    pub(super) degrees: f32,
    pub(super) cells: Arc<Vec<Cell>>,
}

impl Partition {
    pub fn new(
        pattern: Pattern,
        repeats: u32,
        degrees: f32,
        origin: [f32; 2],
    ) -> Result<Self, ShatterError> {
        if !(1..=200).contains(&repeats)
            || !degrees.is_finite()
            || !origin.into_iter().all(f32::is_finite)
        {
            return Err(ShatterError::Parameter);
        }
        let mut out = Self {
            pattern,
            resolution: repeats,
            origin,
            degrees,
            cells: Arc::new(Vec::new()),
        };
        let polygons = if pattern == Pattern::Custom {
            let resolution = repeats * 2;
            out.resolution = resolution;
            let mut cells = Vec::new();
            cells
                .try_reserve_exact((resolution * resolution) as usize)
                .map_err(|_| ShatterError::Budget)?;
            for y in 0..resolution {
                for x in 0..resolution {
                    let d = resolution as f32;
                    let (a, b, c, e) = (
                        x as f32 / d,
                        y as f32 / d,
                        (x + 1) as f32 / d,
                        (y + 1) as f32 / d,
                    );
                    cells.push([
                        [(a + c) * 0.5, (b + e) * 0.5, 4., 0.],
                        [a, b, c, b],
                        [c, e, a, e],
                        [0.; 4],
                        [0.; 4],
                    ]);
                }
            }
            cells
        } else {
            lattice(pattern, repeats, degrees, origin)?
        };
        if polygons.is_empty() {
            return Err(ShatterError::Parameter);
        }
        out.cells = Arc::new(polygons);
        Ok(out)
    }
    pub(super) fn len(&self) -> u32 {
        self.cells.len() as u32
    }
    pub fn retained_bytes(&self) -> usize {
        size_of::<Vec<Cell>>() + self.cells.capacity() * size_of::<Cell>()
    }
    pub(super) fn hash_state<H: Hasher>(&self, state: &mut H) {
        self.pattern.hash(state);
        self.resolution.hash(state);
        for v in [self.degrees, self.origin[0], self.origin[1]] {
            if v == 0. { 0u32 } else { v.to_bits() }.hash(state);
        }
    }
}

fn cut(points: &[DVec2], out: &mut [DVec2; 10], axis: usize, upper: bool) -> usize {
    let mut n = 0;
    let border = if upper { 1. } else { 0. };
    let side = |p: DVec2| {
        if upper {
            p[axis] <= border
        } else {
            p[axis] >= border
        }
    };
    let mut prev = points[points.len() - 1];
    for &p in points {
        if side(prev) != side(p) && p[axis] != border && prev[axis] != border {
            // Canonical edge evaluation is independent of winding.
            let (a, b) = if p[axis] < prev[axis] {
                (p, prev)
            } else {
                (prev, p)
            };
            let mut hit = a + (b - a) * ((border - a[axis]) / (b[axis] - a[axis]));
            hit[axis] = border;
            out[n] = hit;
            n += 1;
        }
        if side(p) {
            out[n] = p;
            n += 1;
        }
        prev = p;
    }
    n
}

fn append(cells: &mut Vec<Cell>, polygon: &[DVec2]) -> Result<(), ShatterError> {
    let mut a = [DVec2::ZERO; 10];
    let mut b = a;
    a[..polygon.len()].copy_from_slice(polygon);
    let mut n = polygon.len();
    for axis in 0..2 {
        n = cut(&a[..n], &mut b, axis, false);
        if n < 3 {
            return Ok(());
        }
        n = cut(&b[..n], &mut a, axis, true);
        if n < 3 {
            return Ok(());
        }
    }
    let mut cell = [[0.; 4]; 5];
    let mut c = DVec2::ZERO;
    let mut area = 0.;
    let mut prev = a[n - 1];
    for (i, &p) in a[..n].iter().enumerate() {
        let weight = prev.perp_dot(p);
        area += weight;
        c += (prev + p) * weight;
        cell[1 + i / 2][2 * (i % 2)] = p.x as f32;
        cell[1 + i / 2][2 * (i % 2) + 1] = p.y as f32;
        prev = p;
    }
    if area <= 1e-18 {
        return Ok(());
    }
    c = (c / (3. * area)).clamp(DVec2::ZERO, DVec2::ONE);
    cell[0] = [c.x as f32, c.y as f32, n as f32, 0.];
    if cells.len() == LIMIT {
        return Err(ShatterError::Budget);
    }
    if cells.len() == cells.capacity() {
        cells
            .try_reserve_exact((cells.len().max(512)).min(LIMIT - cells.len()))
            .map_err(|_| ShatterError::Budget)?;
    }
    cells.push(cell);
    Ok(())
}

fn random(x: i32, y: i32) -> f64 {
    let mut n = (x as u32).wrapping_mul(0x9e3779b9) ^ (y as u32).wrapping_mul(0x85ebca6b);
    n = (n ^ (n >> 16)).wrapping_mul(0x7feb352d);
    f64::from(n ^ (n >> 15)) / f64::from(u32::MAX)
}

fn lattice(
    pattern: Pattern,
    repeats: u32,
    degrees: f32,
    origin: [f32; 2],
) -> Result<Vec<Cell>, ShatterError> {
    use Pattern::*;
    let mut cells = Vec::new();
    let n = f64::from(repeats);
    let extra = if matches!(pattern, Diamond | Lozenges) {
        45.
    } else {
        0.
    };
    let (s, c) = (f64::from(degrees).rem_euclid(360.) + extra).to_radians().sin_cos();
    let center = DVec2::from_array(origin.map(f64::from)) / 256.;
    if center.abs().max_element() > 1e6 {
        return Err(ShatterError::Parameter);
    }
    let rotate = |p: DVec2| DVec2::new(c * p.x - s * p.y, s * p.x + c * p.y);
    let inverse = |p: DVec2| DVec2::new(c * p.x + s * p.y, -s * p.x + c * p.y);
    if pattern == Spokes {
        let radius = center.abs().max_element() * 3. + 4.;
        let spoke = |i: u32| {
            let angle = std::f64::consts::TAU * f64::from(i % (4 * repeats)) / (4. * n);
            let (sin, cos) = angle.sin_cos();
            center + rotate(DVec2::new(cos, sin)) * radius
        };
        for i in 0..4 * repeats {
            append(&mut cells, &[center, spoke(i), spoke(i + 1)])?;
        }
        return Ok(cells);
    }
    let step = match pattern {
        Bricks | Lozenges | Masonry => DVec2::new(2., 1.),
        TallBricks => DVec2::new(1., 2.),
        Planks => DVec2::new(4., 1.),
        Slabs => DVec2::new(n * 2., 1.),
        Columns => DVec2::new(1., n * 2.),
        _ => DVec2::ONE,
    } / n;
    let bounds = [DVec2::ZERO, DVec2::X, DVec2::Y, DVec2::ONE].map(|p| inverse(p - center) / step);
    let low = bounds
        .into_iter()
        .fold(DVec2::splat(f64::INFINITY), DVec2::min)
        .floor()
        .as_ivec2()
        - 2;
    let high = bounds
        .into_iter()
        .fold(DVec2::splat(f64::NEG_INFINITY), DVec2::max)
        .ceil()
        .as_ivec2()
        + 2;
    for y in low.y..high.y {
        for x in low.x..high.x {
            let vertex = |a: i32, b: i32| {
                let i = x + a;
                let j = y + b;
                let mut p = DVec2::new(f64::from(i), f64::from(j));
                match pattern {
                    Bricks => p.x += f64::from(y & 1) * 0.5,
                    TallBricks => p.y += f64::from(x & 1) * 0.5,
                    Planks => p.x += f64::from(y.rem_euclid(3)) / 3.,
                    Masonry => p.x += random(y, 0) * 0.6 + 0.2 * (random(i, y) - 0.5),
                    Chevron => p.y += f64::from(i & 1) * 0.5,
                    Trapezoids => p.x += f64::from((i + j) & 1) * 0.32,
                    Skewed => p.x += f64::from(j & 1) * 0.45,
                    Fracture => p += DVec2::new(random(i, j) - 0.5, random(j, -i) - 0.5) * 0.48,
                    _ => {}
                }
                center + rotate(p * step)
            };
            let [a, b, c, d] = [vertex(0, 0), vertex(1, 0), vertex(1, 1), vertex(0, 1)];
            match pattern {
                Slash | Backslash | Alternating | RandomDiagonal | Fracture => {
                    let alternate = match pattern {
                        Slash => true,
                        Alternating => (x + y) & 1 != 0,
                        RandomDiagonal | Fracture => random(x, y) < 0.5,
                        _ => false,
                    };
                    if alternate {
                        append(&mut cells, &[a, b, d])?;
                        append(&mut cells, &[b, c, d])?;
                    } else {
                        append(&mut cells, &[a, b, c])?;
                        append(&mut cells, &[a, c, d])?;
                    }
                }
                Windmill | Split => {
                    let p = if pattern == Windmill {
                        (a + c) * 0.5
                    } else {
                        a + (b - a) * 0.3 + (d - a) * 0.4
                    };
                    for (start, end) in [(a, b), (b, c), (c, d), (d, a)] {
                        append(&mut cells, &[start, end, p])?;
                    }
                }
                Weave => {
                    let [a, b, c, d] = if (x + y) & 1 == 0 {
                        [a, b, c, d]
                    } else {
                        [b, c, d, a]
                    };
                    let (u, v) = ((a + b) * 0.5, (d + c) * 0.5);
                    append(&mut cells, &[a, u, v, d])?;
                    append(&mut cells, &[u, b, c, v])?;
                }
                _ => append(&mut cells, &[a, b, c, d])?,
            }
        }
    }
    Ok(cells)
}
