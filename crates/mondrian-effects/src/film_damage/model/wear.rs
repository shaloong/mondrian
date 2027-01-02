//! Gate fibers, edge light leakage and projector exposure variation.
//! Both paths consume the same fixed-size, per-raster curve packet. No
//! trigonometry, time quantization or random sampling occurs per pixel.

use super::{random, scramble, smooth, unit, Raster};

pub const MAX_FIBERS: usize = 8;
pub type FilmDamageControls = [[u32; 4]; 18 + MAX_FIBERS * 2];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FilmWear {
    pub seed: u16,
    pub fiber_count: u8,
    /// Nominal chord length as a percentage of the shorter physical side.
    pub fiber_length: f32,
    pub fiber_width: f32,
    pub fiber_opacity: f32,
    pub edge_exposure: f32,
    /// Penetration as a percentage of the shorter physical side.
    pub edge_width: f32,
    pub edge_color: [f32; 4],
    /// Maximum absolute fluctuation in stops around the reference exposure.
    pub flicker_stops: f32,
    /// Smoothly interpolated random exposure knots per second.
    pub flicker_hz: f32,
}

impl FilmWear {
    pub const DEFAULT: Self = Self {
        seed: 11,
        fiber_count: 0,
        fiber_length: 12.,
        fiber_width: 1.,
        fiber_opacity: 0.7,
        edge_exposure: 0.,
        edge_width: 12.,
        edge_color: [1., 0.18, 0.025, 1.],
        flicker_stops: 0.,
        flicker_hz: 6.,
    };

    pub(super) fn valid(self) -> bool {
        usize::from(self.fiber_count) <= MAX_FIBERS
            && (1.0..=30.0).contains(&self.fiber_length)
            && (0.1..=6.0).contains(&self.fiber_width)
            && unit(self.fiber_opacity)
            && (0.0..=4.0).contains(&self.edge_exposure)
            && (1.0..=50.0).contains(&self.edge_width)
            && self.edge_color.into_iter().all(unit)
            && (0.0..=2.0).contains(&self.flicker_stops)
            && (0.0..=24.0).contains(&self.flicker_hz)
    }

    fn edge_enabled(self) -> bool {
        self.edge_exposure > 0.
            && self.edge_color[3] > 0.
            && self.edge_color[..3].iter().any(|&x| x > 0.)
    }

    fn count(self) -> usize {
        if self.fiber_opacity > 0. {
            usize::from(self.fiber_count)
        } else {
            0
        }
    }

    pub(super) fn has_defects(self) -> bool {
        self.count() != 0 || self.edge_enabled()
    }

    pub(super) fn exposure(self, seconds: f64) -> Option<f32> {
        if self.flicker_stops == 0. || self.flicker_hz == 0. {
            return Some(1.);
        }
        let elapsed = seconds * f64::from(self.flicker_hz);
        if !elapsed.is_finite() {
            return None;
        }
        let knot = elapsed.floor();
        let slot = knot.rem_euclid(4294967296.) as u32;
        let t = smooth(0., 1., (elapsed - knot) as f32);
        let salt = scramble(u32::from(self.seed) ^ 0x4d2b_ae21);
        let a = random(salt ^ slot);
        let b = random(salt ^ slot.wrapping_add(1));
        let stops = self.flicker_stops * (2. * (a + (b - a) * t) - 1.);
        Some(stops.exp2())
    }

    pub(super) fn for_grid(self, raster: Raster, exposure: f32) -> WearGrid {
        let seed = scramble(u32::from(self.seed));
        let mut grid = WearGrid {
            gain: exposure,
            count: self.count(),
            ..Default::default()
        };
        if self.edge_enabled() {
            let energy = (self.edge_exposure.exp2() - 1.) * self.edge_color[3];
            let [r, g, b, _] = self.edge_color;
            grid.edge = [
                r * energy,
                g * energy,
                b * energy,
                self.edge_width * 0.01 * raster.shorter(),
            ];
            grid.hotspot = [random(seed ^ 0x8ad3), random(seed ^ 0x36f9)];
        }
        for (index, fiber) in grid.fibers[..grid.count].iter_mut().enumerate() {
            let id = scramble(seed ^ 0x5117_ef10 ^ index as u32);
            let (sin, cos) = (random(id) * std::f32::consts::PI).sin_cos();
            let center = |axis: usize, salt: u32| {
                raster.reference_size[axis] * (0.08 + 0.84 * random(id ^ salt))
            };
            let length =
                0.005 * self.fiber_length * raster.shorter() * (0.6 + 0.4 * random(id ^ 17));
            let bend =
                length * (0.12 + 0.32 * random(id ^ 53)) * if id & 1 == 0 { 1. } else { -1. };
            fiber.frame = [center(0, 3), center(1, 7), cos, sin];
            fiber.shape = [length, bend, self.fiber_width * 0.5, self.fiber_opacity];
        }
        grid
    }
}

#[derive(Default)]
pub(super) struct WearGrid {
    edge: [f32; 4],
    hotspot: [f32; 2],
    gain: f32,
    count: usize,
    fibers: [Fiber; MAX_FIBERS],
}

#[derive(Clone, Copy, Default)]
struct Fiber {
    frame: [f32; 4],
    shape: [f32; 4],
}

impl WearGrid {
    pub(super) fn pack(&self, cells: &mut FilmDamageControls) {
        cells[16] = self.edge.map(f32::to_bits);
        cells[17] = [
            self.gain,
            self.count as f32,
            self.hotspot[0],
            self.hotspot[1],
        ]
        .map(f32::to_bits);
        for (fiber, pair) in self.fibers.iter().zip(cells[18..].chunks_exact_mut(2)) {
            pair[0] = fiber.frame.map(f32::to_bits);
            pair[1] = fiber.shape.map(f32::to_bits);
        }
    }

    pub(super) fn apply(&self, raster: Raster, p: [f32; 2], mut rgb: [f32; 3]) -> [f32; 3] {
        if self.edge[3] > 0. {
            let [w, h] = raster.reference_size;
            let [x, y] = p;
            let [u, v] = self.hotspot;
            // The film gate shields opposite edges unequally. Use physical
            // edge distance so a wide frame still has the same burn width.
            let dx = x.abs().min((w - x).abs());
            let dy = y.abs().min((h - y).abs());
            let width = self.edge[3];
            let side = 1. - smooth(0., width * (1. - 0.7 * (y / h - v).abs().min(1.)), dx);
            let top = 1. - smooth(0., width * (1. - 0.7 * (x / w - u).abs().min(1.)), dy);
            let weight = side + top - side * top;
            for (value, light) in rgb.iter_mut().zip(self.edge) {
                *value += light * weight;
            }
        }
        let mut transmission = self.gain;
        for fiber in &self.fibers[..self.count] {
            transmission *= 1. - fiber.coverage(p, raster.anti_alias());
        }
        rgb.map(|x| x.clamp(-f32::MAX, f32::MAX) * transmission)
    }
}

impl Fiber {
    fn coverage(self, [x, y]: [f32; 2], aa: f32) -> f32 {
        let [cx, cy, cos, sin] = self.frame;
        let [length, bend, radius, opacity] = self.shape;
        let (dx, dy) = (x - cx, y - cy);
        if dx.abs().max(dy.abs()) > length + bend.abs() + 2. * (radius + aa) {
            return 0.;
        }
        let u = dx.mul_add(cos, dy * sin) / length;
        if u.abs() >= 1. {
            return 0.;
        }
        let v = dy.mul_add(cos, -dx * sin);
        // Local graph y = bend * u². Divide vertical distance by the
        // gradient magnitude to keep the footprint independent of slope.
        let u2 = u * u;
        let slope = 2. * bend * u / length;
        let d = (-bend).mul_add(u2, v).abs() / (1. + slope * slope).sqrt();
        let half = radius * (1. - u2 * u2);
        // Difference of two edge responses conserves subpixel coverage.
        opacity * (smooth(-aa, aa, half - d) - smooth(-aa, aa, -half - d))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curved_fiber_follows_the_bend_and_tapers_to_subpixel_width() {
        let curve = Fiber {
            frame: [10., 20., 1., 0.],
            shape: [10., 4., 0.75, 0.8],
        };
        assert_eq!(curve.coverage([10., 20.], 0.5), 0.8);
        // At u = 0.75 the arc lies 2.25 physical pixels above its tangent.
        assert!(curve.coverage([17.5, 22.25], 0.5) > 0.7);
        assert_eq!(curve.coverage([17.5, 20.], 0.5), 0.);
        assert_eq!(curve.coverage([20., 24.], 0.5), 0.);
        let thin = Fiber { shape: [10., 4., 0.05, 1.], ..curve };
        let center = thin.coverage([10., 20.], 0.5);
        assert!(center > 0. && center < 0.2);
    }

    #[test]
    fn film_wear_uses_a_fixed_physical_grid_and_allows_only_bounded_controls() {
        let wear = FilmWear {
            fiber_count: 8,
            edge_exposure: 1.,
            ..FilmWear::DEFAULT
        };
        let raster = Raster {
            reference_size: [1920., 1080.],
            physical_step: [1.; 2],
            origin: [0.; 2],
        };
        let reduced = Raster {
            physical_step: [2., 1.5],
            origin: [-3.5, 4.],
            ..raster
        };
        let controls = |raster| {
            let mut packet = [[0u32; 4]; 18 + MAX_FIBERS * 2];
            wear.for_grid(raster, 1.).pack(&mut packet);
            packet
        };
        assert_eq!(controls(raster), controls(reduced));
        assert_eq!(std::mem::size_of::<FilmDamageControls>(), 544);
        for invalid in [
            FilmWear { fiber_count: 9, ..wear },
            FilmWear { fiber_width: 0., ..wear },
            FilmWear { fiber_length: 100., ..wear },
            FilmWear { edge_color: [0., 0., 0., f32::NAN], ..wear },
            FilmWear { edge_width: 0., ..wear },
            FilmWear { edge_exposure: 4.01, ..wear },
            FilmWear { flicker_stops: -1., ..wear },
            FilmWear { flicker_hz: f32::INFINITY, ..wear },
        ] {
            assert!(!invalid.valid());
        }
    }
}
