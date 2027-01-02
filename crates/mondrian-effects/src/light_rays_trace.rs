//! Physical ray integration over a scene-linear emission pyramid.

use crate::light_rays_field::LightRaysSourcePyramid;
use crate::noise::noise_hash;

pub const LIGHT_RAYS_TAPS: u32 = 32;
const NOISE_PHASE_PERIOD: u32 = 4096;
const NOISE_X_MASK: u32 = NOISE_PHASE_PERIOD / 2 - 1;
const NOISE_Y_MASK: u32 = NOISE_PHASE_PERIOD - 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum LightRaysDirection {
    Radial,
    Directional,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum LightRaysDropoff {
    SoftWindow,
    SlidingWindow,
    Exponential,
    LimitedExponential,
}

impl LightRaysDropoff {
    fn tap_weight(self, t: f32) -> f32 {
        let window = || 0.5 + 0.5 * (std::f32::consts::PI * t).cos();
        let exp = || (-4.0 * t).exp();
        match self {
            Self::SoftWindow => window(),
            Self::SlidingWindow => 1.0,
            Self::Exponential => exp(),
            Self::LimitedExponential => exp() * window(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LightRaysNoise {
    pub strength: f32,
    pub detail: f32,
    pub scale: f32,
    pub horizontal_vertical_ratio: f32,
    pub phase: f32,
}

impl LightRaysNoise {
    /// The author clock is evaluated on the host before CPU/GPU dispatch.
    pub fn from_author(
        enabled: bool,
        [strength, detail, scale, horizontal_vertical_ratio, evolution, seethe]: [f32; 6],
        seconds: f64,
    ) -> Self {
        let strength = if enabled { strength } else { 0.0 };
        let phase = if strength > 0.0 {
            (f64::from(evolution) + f64::from(seethe) * seconds)
                .rem_euclid(f64::from(NOISE_PHASE_PERIOD))
        } else {
            0.0
        };
        Self {
            strength,
            detail,
            scale,
            horizontal_vertical_ratio,
            phase: phase as f32,
        }
    }

    fn prepare(self) -> PreparedLightRaysNoise {
        let aspect = (2.0 * self.horizontal_vertical_ratio).exp2();
        PreparedLightRaysNoise([
            [
                self.strength,
                self.detail,
                self.scale.max(0.001),
                self.phase,
            ],
            [aspect, aspect.recip(), 0.0, 0.0],
        ])
    }
}

#[derive(Debug, Clone, Copy)]
struct PreparedLightRaysNoise([[f32; 4]; 2]);

impl PreparedLightRaysNoise {
    fn sample(self, point: [f32; 2], salt: u32) -> f32 {
        let [[amount, detail, scale, phase], [ax, ay, _, _]] = self.0;
        if amount == 0.0 {
            return 1.0;
        }
        let point = [
            point[0] * ax / scale + 0.5 * phase,
            point[1] * ay / scale - phase,
        ];
        // Higher detail gives larger coherent features. Fine octaves are
        // progressively reduced without changing the expected mean.
        let fine = 1.0 - detail;
        let weights = [1.0, 0.5 * fine, 0.25 * fine * fine];
        let mut noise = 0.0;
        for (octave, weight) in weights.into_iter().enumerate() {
            let frequency = (1u32 << octave) as f32;
            let lattice = point.map(|coordinate| coordinate * frequency);
            noise += weight * value_noise(lattice, salt.wrapping_add(octave as u32 * 0x3b9a));
        }
        let norm = (weights[0] + weights[1]) + weights[2];
        1.0 + amount * (2.0 * noise / norm - 1.0)
    }
}

fn value_noise(point: [f32; 2], salt: u32) -> f32 {
    let floor = point.map(f32::floor);
    let [x, y] = floor.map(|value| value as i32);
    let [u, v] = std::array::from_fn(|axis| {
        let dec = point[axis] - floor[axis];
        dec * dec * (3.0 - 2.0 * dec)
    });
    let sample = |dx, dy| {
        let x = (x + dx) as u32 & NOISE_X_MASK;
        let y = (y + dy) as u32 & NOISE_Y_MASK;
        (noise_hash(x, y, salt) >> 8) as f32 / 16_777_216.0
    };
    let lerp = |a, b, t| a * (1.0 - t) + b * t;
    lerp(
        lerp(sample(0, 0), sample(1, 0), u),
        lerp(sample(0, 1), sample(1, 1), u),
        v,
    )
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LightRaysTrace {
    pub direction: LightRaysDirection,
    pub center: [f32; 2],
    pub angle_degrees: f32,
    pub length: f32,
    pub channel_length: [f32; 3],
    pub soften: f32,
    pub dropoff: LightRaysDropoff,
    pub shimmer: LightRaysNoise,
    pub atmosphere: LightRaysNoise,
}

#[derive(Debug, Clone)]
pub struct PreparedLightRaysTrace {
    plane: [f32; 2],
    step: [f32; 2],
    origin: [f32; 2],
    orientation: [f32; 2],
    directions: LightRaysDirection,
    distance: [f32; 3],
    softness: f32,
    weights: [f32; LIGHT_RAYS_TAPS as usize],
    shimmer: PreparedLightRaysNoise,
    atmosphere: PreparedLightRaysNoise,
}

impl LightRaysTrace {
    /// `step` is the physical size of one actual raster pixel. The author
    /// center and angle are expressed in an upward-Y coordinate system.
    pub fn prepare(self, size: [u32; 2], step: [f32; 2]) -> PreparedLightRaysTrace {
        let plane = std::array::from_fn(|axis| size[axis] as f32 * step[axis]);
        let origin = [self.center[0] * plane[0], (1.0 - self.center[1]) * plane[1]];
        let (sin, cos) = self.angle_degrees.rem_euclid(360.0).to_radians().sin_cos();
        let distance = self.length * plane[0].hypot(plane[1]);
        let mut weights = std::array::from_fn(|tap| {
            self.dropoff.tap_weight((tap as f32 + 0.5) / LIGHT_RAYS_TAPS as f32)
        });
        let total = weights.iter().copied().sum::<f32>();
        for weight in &mut weights {
            *weight /= total;
        }
        PreparedLightRaysTrace {
            plane,
            step,
            origin,
            orientation: [cos, -sin],
            directions: self.direction,
            distance: self.channel_length.map(|factor| distance * factor),
            softness: self.soften,
            weights,
            shimmer: self.shimmer.prepare(),
            atmosphere: self.atmosphere.prepare(),
        }
    }
}

impl PreparedLightRaysTrace {
    /// Physical spacing of adjacent ray-trace samples along the two raster axes.
    pub const fn physical_step(&self) -> [f32; 2] {
        self.step
    }

    /// Geometry, controls, and normalized tap weights for the final draw.
    pub fn cells(&self) -> [[f32; 4]; 16] {
        let mut words = [[0.0; 4]; 16];
        words[0] = [self.plane[0], self.plane[1], self.step[0], self.step[1]];
        words[1] = [
            self.origin[0],
            self.origin[1],
            self.orientation[0],
            self.orientation[1],
        ];
        words[2] = [
            self.distance[0],
            self.distance[1],
            self.distance[2],
            self.softness,
        ];
        words[3][0] = self.directions as u32 as f32;
        words[4..6].copy_from_slice(&self.shimmer.0);
        words[6..8].copy_from_slice(&self.atmosphere.0);
        for (cell, weights) in words[8..].iter_mut().zip(self.weights.chunks_exact(4)) {
            cell.copy_from_slice(weights);
        }
        words
    }

    fn geometry(&self, pixel_center: [f32; 2]) -> ([f32; 2], [f32; 2], [f32; 3]) {
        let point = std::array::from_fn(|axis| pixel_center[axis] * self.step[axis]);
        if self.directions == LightRaysDirection::Directional {
            return (point, self.orientation, self.distance);
        }
        let offset = std::array::from_fn::<_, 2, _>(|axis| point[axis] - self.origin[axis]);
        let length = offset[0].hypot(offset[1]);
        if length <= 1.0e-6 {
            return (point, [0.0; 2], [0.0; 3]);
        }
        (
            point,
            offset.map(|value| value / length),
            self.distance.map(|value| value.min(length)),
        )
    }

    /// The returned value is associated scene-linear light and coverage.
    pub fn trace(&self, pyramid: &LightRaysSourcePyramid, center: [f32; 2]) -> [f32; 4] {
        let (point, direction, distance) = self.geometry(center);
        if distance.iter().all(|distance| *distance <= 0.0) {
            return [0.0; 4];
        }
        let mut radiance = [0.0; 4];
        if distance[0] == distance[1] && distance[1] == distance[2] {
            radiance = self.integrate(pyramid, point, direction, distance[0]);
        } else {
            for (channel, distance) in distance.into_iter().enumerate() {
                if distance > 0.0 {
                    let tap = self.integrate(pyramid, point, direction, distance);
                    radiance[channel] = tap[channel];
                    radiance[3] = radiance[3].max(tap[3]);
                }
            }
        }
        let uv = std::array::from_fn(|axis| point[axis] / self.plane[axis]);
        let atmosphere = self.atmosphere.sample(uv, 0x8609_410a);
        radiance[..3].iter_mut().for_each(|value| *value *= atmosphere);
        radiance[3] = (radiance[3] * atmosphere).min(1.0);
        radiance
    }

    fn integrate(
        &self,
        pyramid: &LightRaysSourcePyramid,
        point: [f32; 2],
        direction: [f32; 2],
        distance: f32,
    ) -> [f32; 4] {
        let texels_per_unit =
            (direction[0] / self.step[0]).abs().max((direction[1] / self.step[1]).abs());
        let footprint = distance * texels_per_unit;
        let lod = (footprint * (self.softness + (1.0 / LIGHT_RAYS_TAPS as f32))).max(1.0).log2();
        let mut sum = [0.0; 4];
        for (tap, &weight) in self.weights.iter().enumerate() {
            let t = (tap as f32 + 0.5) / LIGHT_RAYS_TAPS as f32;
            let uv = std::array::from_fn(|axis| {
                (point[axis] - distance * t * direction[axis]) / self.plane[axis]
            });
            let sample = pyramid.sample(uv, lod);
            if sample[3] == 0.0 {
                continue;
            }
            let shimmer = self.shimmer.sample([uv[0] + 0.25 * t, uv[1]], 0x1b24_6e21);
            for (value, component) in sum.iter_mut().zip(sample) {
                *value += (weight * shimmer) * component;
            }
        }
        sum[3] = sum[3].min(1.0);
        sum
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn light_rays_noise_is_continuous_across_its_phase_wrap() {
        let knobs = [1.0, 0.25, 0.6, -0.15, 0.0, 1.0];
        let point = [0.34, 0.71];
        let sample = |t| LightRaysNoise::from_author(true, knobs, t).prepare().sample(point, 17);
        let period = f64::from(NOISE_PHASE_PERIOD);
        assert!((sample(period - 0.0002) - sample(0.0)).abs() < 0.002);
        assert!((sample(period) - sample(0.0)).abs() < 1.0e-6);
        assert!((sample(period + 0.0002) - sample(0.0)).abs() < 0.002);
    }
}
