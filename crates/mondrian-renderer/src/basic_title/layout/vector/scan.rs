//! Non-zero winding scan conversion. Vertical coverage uses eight half-open
//! subrows. Horizontal intersections are integrated to 1 / 65536 of a pixel,
//! so long transparent spans cannot accumulate floating-point color noise.
use super::{storage, Line, Point, Result};

const ROWS: usize = 8;
const ONE: i32 = 1 << 16;
const SCALE: f32 = 1. / (ONE * ROWS as i32) as f32;

#[derive(Clone, Copy)]
pub(super) enum Layer {
    Ink,
    Strip,
    Background,
}

pub(super) struct Edge {
    lower: Point,
    upper: Point,
    direction: i32,
    layer: Layer,
}

impl Edge {
    pub(super) fn new(a: Point, b: Point, layer: Layer) -> Option<Self> {
        if a[1] == b[1] {
            return None;
        }
        let (lower, upper, direction) = if a[1] < b[1] { (a, b, 1) } else { (b, a, -1) };
        Some(Self { lower, upper, direction, layer })
    }
    pub(super) fn crossing_bound(&self) -> usize {
        ((self.upper[1] - self.lower[1]) * ROWS as f64).ceil() as usize + 1
    }
    pub(super) fn start_y(&self) -> f64 {
        self.lower[1]
    }
    fn cross(&self, y: f64) -> f64 {
        let t = (y - self.lower[1]) / (self.upper[1] - self.lower[1]);
        self.lower[0] + (self.upper[0] - self.lower[0]) * t
    }
}

#[derive(Clone, Copy)]
struct Crossing {
    x: f64,
    direction: i32,
    layer: Layer,
}

fn occupied([ink, strip, background]: [i32; 3]) -> [bool; 3] {
    [ink != 0, ink != 0 || strip != 0, background != 0]
}

fn accumulate(deltas: &mut [[i32; 3]], crossings: &mut [Crossing]) {
    crossings.sort_unstable_by(|a, b| a.x.total_cmp(&b.x));
    let mut winding = [0; 3];
    let width = deltas.len() - 2;
    for crossing in crossings {
        let left = occupied(winding);
        winding[crossing.layer as usize] += crossing.direction;
        let right = occupied(winding);
        if left == right {
            continue;
        }
        let x = crossing.x.clamp(0., width as f64);
        let ix = x as usize;
        let part = ((x - ix as f64) * f64::from(ONE)).round() as i32;
        for channel in 0..3 {
            let change = i32::from(right[channel]) - i32::from(left[channel]);
            deltas[ix][channel] += (ONE - part) * change;
            deltas[ix + 1][channel] += part * change;
        }
    }
}

pub(super) fn render(
    line: &Line,
    offset: Point,
    mut pixel: impl FnMut(usize, usize, [f32; 3]),
) -> Result<()> {
    let (width, height) = line.bounds.dimensions()?;
    let width = width as usize;
    let mut deltas = storage(width + 2)?;
    deltas.resize(width + 2, [0; 3]);
    let mut active = storage::<&Edge>(line.edges.len())?;
    let mut crossings = storage(line.edges.len())?;
    let mut pending = line.edges.iter().peekable();
    let x0 = line.bounds.x0 as f64 - offset[0];
    let y0 = line.bounds.y0 as f64 - offset[1];
    for y in 0..height as usize {
        deltas.fill([0; 3]);
        for sub in 0..ROWS {
            let row = y0 + y as f64 + (sub as f64 + 0.5) / ROWS as f64;
            while let Some(edge) = pending.next_if(|e| e.lower[1] <= row) {
                active.push(edge);
            }
            active.retain(|edge| edge.upper[1] > row);
            crossings.clear();
            for edge in &active {
                crossings.push(Crossing {
                    x: edge.cross(row) - x0,
                    direction: edge.direction,
                    layer: edge.layer,
                });
            }
            accumulate(&mut deltas, &mut crossings);
        }
        let mut coverage = [0; 3];
        for (x, delta) in deltas[..width].iter().enumerate() {
            for i in 0..3 {
                coverage[i] += delta[i];
            }
            pixel(x, y, coverage.map(|value| value as f32 * SCALE));
        }
    }
    Ok(())
}
