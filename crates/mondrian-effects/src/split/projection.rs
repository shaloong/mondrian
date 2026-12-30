//! Inverse translations and half-plane coverage for both raster backends.
use super::{Geometry, SplitGrade};

const LEGACY: u32 = 0;
const OPENING: u32 = 1;
const IDENTITY: u32 = 2;
type Record = [u32; 8];

impl SplitGrade {
    /// One header, two translation footprints and one edge record per scanline.
    #[must_use]
    pub fn projection_bytes(self, width: u32, height: u32) -> u64 {
        let scan = Scan::new(self, [width.max(1), height.max(1)]);
        32 * (3 + u64::from(scan.lines()))
    }

    /// The host makes the discontinuous side decisions once, in f64.
    /// Each edge uses at most two partially covered pixels per scanline.
    #[must_use]
    pub fn projection_packet(self, width: u32, height: u32) -> Option<Vec<[u32; 8]>> {
        if width == 0 || height == 0 {
            return None;
        }
        let scan = Scan::new(self, [width, height]);
        let mut records = Vec::new();
        records
            .try_reserve_exact(usize::try_from(scan.lines()).ok()?.checked_add(3)?)
            .ok()?;
        let mut header = [0; 8];
        header[0] = scan.axis as u32;
        header[1] = u32::from(scan.normal[scan.axis] < 0.);
        header[2] = if self.is_identity() {
            IDENTITY
        } else if scan.legacy {
            LEGACY
        } else {
            OPENING
        };
        records.push(header);
        if header[2] == IDENTITY {
            records.resize(3 + scan.lines() as usize, [0; 8]);
            return Some(records);
        }
        records.push(scan.footprint(1.));
        records.push(scan.footprint(-1.));
        for line in 0..scan.lines() {
            let mut record = [0; 8];
            for side in 0..2 {
                let edge = scan.edge(line, side == 1);
                record[4 * side..4 * side + 3].copy_from_slice(&edge);
            }
            records.push(record);
        }
        Some(records)
    }
}

struct Scan {
    extent: [u32; 2],
    step: [f64; 2],
    point: [f64; 2],
    delta: [f64; 2],
    normal: [f64; 2],
    length: f64,
    half: f64,
    axis: usize,
    large: f64,
    small: f64,
    legacy: bool,
}

impl Scan {
    fn new(grade: SplitGrade, extent: [u32; 2]) -> Self {
        let step = match grade.geometry {
            Geometry::Project(grid) => {
                std::array::from_fn(|i| f64::from(grid[i]) / f64::from(extent[i]))
            }
            Geometry::Legacy | Geometry::Actual => [1.; 2],
        };
        let point = grade.point_a.map(f64::from);
        let delta = std::array::from_fn(|i| f64::from(grade.point_b[i]) - point[i]);
        let normal = grade.unit_normal().unwrap_or([1., 0.]);
        let length = delta[0].hypot(delta[1]);
        let projection = [normal[0].abs() * step[0], normal[1].abs() * step[1]];
        let axis = usize::from(projection[1] > projection[0]);
        Self {
            extent,
            step,
            point,
            delta,
            normal,
            length,
            half: f64::from(grade.split_pixels) * 0.5,
            axis,
            large: projection[axis],
            small: projection[1 - axis],
            legacy: grade.geometry == Geometry::Legacy,
        }
    }

    fn lines(&self) -> u32 {
        self.extent[1 - self.axis]
    }

    fn footprint(&self, side: f64) -> Record {
        let mut record = [0; 8];
        let mut weights = [[0.; 2]; 2];
        for i in 0..2 {
            let delta = -side * self.normal[i] * self.half / self.step[i];
            let fraction = delta.fract().abs();
            let mut w = [(1. - fraction) as f32, fraction as f32];
            if delta < 0. && fraction != 0. {
                w.swap(0, 1);
            }
            record[i] = (delta.floor() as i32) as u32;
            weights[i] = w;
        }
        let [[l, r], [t, b]] = weights;
        record[4..].copy_from_slice(&[l * t, r * t, l * b, r * b].map(f32::to_bits));
        record
    }

    fn edge(&self, line: u32, negative: bool) -> [u32; 3] {
        let count = self.extent[self.axis];
        let reverse = (self.normal[self.axis] < 0.) ^ negative;
        let distance = |k: u32| {
            let coord = if reverse { count - 1 - k } else { k };
            let p = if self.axis == 0 {
                [coord, line]
            } else {
                [line, coord]
            };
            let [x, y]: [f64; 2] = std::array::from_fn(|i| {
                (f64::from(p[i]) + 0.5) * self.step[i] - 0.5 - self.point[i]
            });
            // Decide old hard seams from the oriented area, before division.
            let cross = self.delta[0] * y - self.delta[1] * x;
            let signed = if negative { -cross } else { cross };
            if self.legacy {
                signed
            } else {
                signed / self.length - self.half
            }
        };
        // In the direction of increasing coverage, find the first pixel
        // touched by this half. The hard seam itself belongs to the + side.
        let radius = (self.large + self.small) * 0.5;
        let mut lo = 0;
        let mut hi = count;
        while lo < hi {
            let k = lo + (hi - lo) / 2;
            let d = distance(k);
            let inside = if self.legacy {
                d > 0. || (d == 0. && !negative)
            } else {
                d > -radius
            };
            if inside {
                hi = k;
            } else {
                lo = k + 1;
            }
        }
        let weight = |k: u32| -> u32 {
            if self.legacy || k >= count {
                return 1f32.to_bits();
            }
            pixel_coverage(distance(k), self.large, self.small).to_bits()
        };
        [lo, weight(lo), weight(lo.saturating_add(1))]
    }
}

/// A pixel projects onto the normal as the sum of two uniform intervals.
/// Its cumulative area is quadratic at the two tips and linear in between.
fn pixel_coverage(distance: f64, large: f64, small: f64) -> f32 {
    let radius = (large + small) * 0.5;
    if distance <= -radius {
        return 0.;
    }
    if distance >= radius {
        return 1.;
    }
    if distance.abs() <= (large - small) * 0.5 {
        return (0.5 + distance / large) as f32;
    }
    let u = radius - distance.abs();
    let area = 0.5 * (u / large) * (u / small);
    (if distance > 0. { 1. - area } else { area }) as f32
}

#[inline]
fn coverage(edge: &[u32], k: usize) -> f32 {
    match k.checked_sub(edge[0] as usize) {
        None => 0.,
        Some(0) => f32::from_bits(edge[1]),
        Some(1) => f32::from_bits(edge[2]),
        Some(_) => 1.,
    }
}

#[inline]
pub(super) fn resolve(
    packet: &[Record],
    source: &[[f32; 4]],
    extent: [usize; 2],
    pixel: [usize; 2],
) -> [f32; 4] {
    let axis = packet[0][0] as usize;
    let row = &packet[3 + pixel[1 - axis]];
    let legacy = packet[0][2] == LEGACY;
    let mut out = [0.; 4];
    for side in 0..2 {
        let k = if (packet[0][1] as usize) == side {
            pixel[axis]
        } else {
            extent[axis] - 1 - pixel[axis]
        };
        let area = coverage(&row[4 * side..], k);
        if area == 0. {
            continue;
        }
        let plan = &packet[1 + side];
        let x = pixel[0] as i64 + i64::from(plan[0] as i32);
        let y = pixel[1] as i64 + i64::from(plan[1] as i32);
        for tap in 0..4 {
            let weight = f32::from_bits(plan[4 + tap]) * area;
            if weight == 0. {
                continue;
            }
            let mut sx = x + (tap % 2) as i64;
            let mut sy = y + (tap / 2) as i64;
            if legacy {
                sx = sx.clamp(0, extent[0] as i64 - 1);
                sy = sy.clamp(0, extent[1] as i64 - 1);
            } else if sx < 0 || sy < 0 || sx >= extent[0] as i64 || sy >= extent[1] as i64 {
                continue;
            }
            let sample = source[sy as usize * extent[0] + sx as usize];
            for (dest, c) in out.iter_mut().zip(sample) {
                *dest += c * weight;
            }
        }
    }
    crate::coverage::straight_rgba_from_premultiplied(out)
}
