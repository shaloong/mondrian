//! Resolution-aware parameters and a scalar reference for Film Damage.

mod wear;
pub use wear::{FilmDamageControls, FilmWear, MAX_FIBERS};

const SCRATCH_COUNT: usize = 5;
const DIRT_GRID: f32 = 12.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Vignette {
    pub enabled: bool,
    pub focal: f32,
    pub geometry: f32,
    pub tilt: f32,
    pub angle_degrees: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Dirt {
    pub enabled: bool,
    pub color: [f32; 3],
    pub changing: bool,
    pub density: f32,
    pub size: f32,
    pub blur: f32,
    pub seed: u16,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scratch {
    pub group: bool,
    pub enabled: bool,
    pub color: [f32; 3],
    pub position: f32,
    pub width: f32,
    pub strength: f32,
    pub blur: f32,
    pub moving: bool,
    pub amplitude: f32,
    pub speed: f32,
    pub randomness: f32,
    pub flicker: f32,
}

impl Scratch {
    const DORMANT: Self = Self {
        group: false,
        enabled: false,
        color: [0.0; 3],
        position: 0.159,
        width: 0.044,
        strength: 0.5,
        blur: 0.35,
        moving: false,
        amplitude: 0.049,
        speed: 0.154,
        randomness: 0.123,
        flicker: 0.7,
    };

    fn active(self) -> bool {
        self.group && self.enabled && self.width > 0.0 && self.strength > 0.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Parameters {
    pub blur: f32,
    pub temperature: f32,
    pub tint: f32,
    pub vignette: Vignette,
    pub dirt: Dirt,
    pub scratches: [Scratch; SCRATCH_COUNT],
    pub wear: FilmWear,
}

impl Default for Parameters {
    fn default() -> Self {
        let mut scratches = [Scratch::DORMANT; SCRATCH_COUNT];
        scratches[0].group = true;
        scratches[0].enabled = true;
        scratches[0].moving = true;
        Self {
            blur: 0.15,
            temperature: 0.25,
            tint: -0.1,
            vignette: Vignette {
                enabled: true,
                focal: 0.1,
                geometry: 0.25,
                tilt: 0.0,
                angle_degrees: 0.0,
            },
            dirt: Dirt {
                enabled: true,
                color: [0.0; 3],
                changing: true,
                density: 2.0,
                size: 1.758,
                blur: 0.245,
                seed: 5,
            },
            scratches,
            wear: FilmWear::DEFAULT,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FilmDamageError {
    #[error("Film Damage controls or luminance coefficients are out of range")]
    InvalidControl,
    #[error("Film Damage requires a finite evaluation time")]
    InvalidClock,
    #[error("Film Damage requires a finite positive raster size and sampling")]
    InvalidRaster,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FilmDamage {
    parameters: Parameters,
    basis: [[f32; 4]; 2],
    scratches: [[f32; 4]; 2 * SCRATCH_COUNT],
    dirt_seed: u32,
    exposure: f32,
}

impl FilmDamage {
    /// Freeze film controls, elapsed time, dirt cadence and luminance coefficients for one frame.
    pub fn new(
        parameters: Parameters,
        seconds: f64,
        dirt_tick: i64,
        luminance: [f32; 3],
    ) -> Result<Self, FilmDamageError> {
        let Parameters {
            blur,
            temperature,
            tint,
            vignette,
            dirt,
            scratches,
            wear,
        } = parameters;
        if !unit(blur)
            || !wear.valid()
            || !(-1.0..=1.0).contains(&temperature)
            || !(-1.0..=1.0).contains(&tint)
            || ![vignette.focal, vignette.geometry, vignette.tilt, dirt.blur]
                .into_iter()
                .all(unit)
            || !(-180.0..=180.0).contains(&vignette.angle_degrees)
            || !(0.0..=64.0).contains(&dirt.density)
            || !(0.0..=10.0).contains(&dirt.size)
            || !dirt.color.into_iter().all(unit)
            || !luminance.into_iter().all(unit)
            || (luminance.into_iter().sum::<f32>() - 1.0).abs() > 0.01
            || scratches.iter().any(|scratch| {
                ![
                    scratch.color[0],
                    scratch.color[1],
                    scratch.color[2],
                    scratch.position,
                    scratch.width,
                    scratch.strength,
                    scratch.blur,
                    scratch.amplitude,
                    scratch.speed,
                    scratch.randomness,
                    scratch.flicker,
                ]
                .into_iter()
                .all(unit)
            })
        {
            return Err(FilmDamageError::InvalidControl);
        }
        if !seconds.is_finite() {
            return Err(FilmDamageError::InvalidClock);
        }
        let shift = [
            (0.35 * temperature + 0.12 * tint).exp2(),
            (-0.25 * tint).exp2(),
            (-0.42 * temperature + 0.12 * tint).exp2(),
        ];
        let normalization = if temperature == 0.0 && tint == 0.0 {
            1.0
        } else {
            shift
                .into_iter()
                .zip(luminance)
                .map(|(gain, weight)| gain * weight)
                .sum::<f32>()
        };
        let (sin, cos) = (vignette.angle_degrees * std::f32::consts::PI / 180.0).sin_cos();
        let tilt = if vignette.enabled && vignette.geometry > 0.0 {
            -0.23 * vignette.tilt
        } else {
            0.0
        };
        let basis = [
            [
                shift[0] / normalization,
                shift[1] / normalization,
                shift[2] / normalization,
                blur,
            ],
            [
                0.18 + 0.70 * vignette.focal,
                if vignette.enabled {
                    vignette.geometry
                } else {
                    0.0
                },
                tilt * sin,
                tilt * cos,
            ],
        ];
        let seed = u32::from(dirt.seed);
        let dirt_seed = if dirt.changing {
            scramble(seed ^ (dirt_tick as u32) ^ scramble((dirt_tick >> 32) as u32))
        } else {
            seed
        };
        let mut frozen = [[0.0; 4]; 2 * SCRATCH_COUNT];
        for (index, scratch) in scratches.into_iter().enumerate() {
            if !scratch.active() {
                continue;
            }
            let [state, flicker] = scratch_motion(scratch, index as u32, seconds);
            let [r, g, b] = scratch.color;
            frozen[2 * index] = [
                state,
                scratch.width * 0.055,
                scratch.strength * flicker,
                scratch.blur,
            ];
            frozen[2 * index + 1] = [r, g, b, 0.0];
        }
        let exposure = wear.exposure(seconds).ok_or(FilmDamageError::InvalidClock)?;
        Ok(Self {
            parameters,
            basis,
            scratches: frozen,
            dirt_seed,
            exposure,
        })
    }

    /// Whether all optical and defect contributions leave the image unchanged.
    pub fn is_identity(self) -> bool {
        let p = self.parameters;
        p.blur == 0.0
            && p.temperature == 0.0
            && p.tint == 0.0
            && (!p.vignette.enabled || p.vignette.geometry == 0.0)
            && (!p.dirt.enabled || p.dirt.density == 0.0 || p.dirt.size == 0.0)
            && p.scratches.into_iter().all(|scratch| !scratch.active())
            && !p.wear.has_defects()
            && self.exposure == 1.
    }

    pub(super) fn gpu_controls(
        self,
        raster: Raster,
    ) -> Result<FilmDamageControls, FilmDamageError> {
        if !raster.valid() {
            return Err(FilmDamageError::InvalidRaster);
        }
        let mut values = [[0; 4]; 18 + 2 * MAX_FIBERS];
        values[0] = self.basis[0].map(f32::to_bits);
        values[1] = self.basis[1].map(f32::to_bits);
        values[2] = [
            raster.origin[0],
            raster.origin[1],
            raster.physical_step[0],
            raster.physical_step[1],
        ]
        .map(f32::to_bits);
        values[3] = [
            raster.reference_size[0],
            raster.reference_size[1],
            raster.shorter(),
            raster.anti_alias(),
        ]
        .map(f32::to_bits);
        let Dirt { enabled, color: [r, g, b], density, size, blur, .. } = self.parameters.dirt;
        if enabled && size > 0.0 && density > 0.0 {
            values[4] = [r, g, b, density * (1.0 / 64.0)].map(f32::to_bits);
            values[5] = [size.to_bits(), blur.to_bits(), self.dirt_seed, 0];
        }
        for (dst, value) in values[6..16].iter_mut().zip(self.scratches) {
            *dst = value.map(f32::to_bits);
        }
        self.parameters.wear.for_grid(raster, self.exposure).pack(&mut values);
        Ok(values)
    }

    fn overlay(
        &self,
        raster: Raster,
        [x, y]: [f32; 2],
        mut rgb: [f32; 3],
        wear: &wear::WearGrid,
    ) -> [f32; 3] {
        let step = raster.physical_step;
        let p = [
            (x + raster.origin[0]) * step[0],
            (y + raster.origin[1]) * step[1],
        ];
        let [w, h] = raster.reference_size;
        let [focal, geometry, shift_x, shift_y] = self.basis[1];
        let lens = [
            (p[0] / w).mul_add(2.0, -1.0 - shift_x),
            (p[1] / h).mul_add(2.0, -1.0 - shift_y),
        ];
        let radial = (lens[0] * lens[0] + lens[1] * lens[1]).sqrt();
        let edge = smooth(focal, 1.42 - 0.2 * geometry, radial);
        let transmittance = 1.0 - geometry * (0.3 + 0.7 * geometry) * edge;
        for (i, channel) in rgb.iter_mut().enumerate() {
            *channel *= self.basis[0][i] * transmittance;
        }
        let dirt = self.parameters.dirt;
        if dirt.enabled && dirt.density > 0.0 && dirt.size > 0.0 {
            let ratio = DIRT_GRID / raster.shorter();
            let coverage = dirt_coverage(
                [p[0] * ratio, p[1] * ratio],
                self.dirt_seed,
                dirt.density * (1.0 / 64.0),
                dirt.size,
                dirt.blur,
                (raster.anti_alias() * ratio).min(0.125),
            );
            rgb = mix_rgb(rgb, dirt.color, coverage);
        }
        for pair in self.scratches.chunks_exact(2) {
            let [position, width, opacity, blur] = pair[0];
            if opacity <= 0.0 {
                continue;
            }
            let half_width = width * raster.shorter();
            let offset = (p[0] - position * w).abs();
            let aa = raster.anti_alias();
            let coverage = 1.0
                - smooth(
                    half_width * (1.0 - blur),
                    half_width * (1.0 + blur) + aa,
                    offset,
                );
            rgb = mix_rgb(
                rgb,
                [pair[1][0], pair[1][1], pair[1][2]],
                opacity * coverage,
            );
        }
        wear.apply(raster, p, rgb).map(|v| v.clamp(-f32::MAX, f32::MAX))
    }

    pub(super) fn render<E: From<crate::EffectFloatFrameError>>(
        self,
        input: &[[f32; 4]],
        extent: [u32; 2],
        raster: Raster,
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Vec<[f32; 4]>, E> {
        use crate::EffectFloatFrameError;
        let length = (extent[0] as usize)
            .checked_mul(extent[1] as usize)
            .ok_or(EffectFloatFrameError::ExtentOverflow)?;
        if length != input.len() {
            return Err(EffectFloatFrameError::ExtentMismatch {
                expected: length,
                actual: input.len(),
            }
            .into());
        }
        let mut rgba = Vec::new();
        if length == 0 {
            return Ok(rgba);
        }
        if !raster.valid() {
            return Err(EffectFloatFrameError::ExtentOverflow.into());
        }
        let required_bytes = length.checked_mul(16).ok_or(EffectFloatFrameError::ExtentOverflow)?;
        let reserve = |pixels: &mut Vec<[f32; 4]>| {
            pixels
                .try_reserve_exact(length)
                .map_err(|_| EffectFloatFrameError::AllocationUnavailable { required_bytes })
        };
        reserve(&mut rgba)?;
        if self.is_identity() {
            for chunk in input.chunks(4096) {
                checkpoint()?;
                rgba.extend_from_slice(chunk);
            }
            return Ok(rgba);
        }
        let spaced = [
            raster.blur_interval(self.parameters.blur, 0),
            raster.blur_interval(self.parameters.blur, 1),
        ];
        let point = |index| {
            [
                (index % extent[0] as usize) as u32,
                (index / extent[0] as usize) as u32,
            ]
        };
        let mut horizontal = Vec::new();
        if self.has_blur() {
            reserve(&mut horizontal)?;
            for index in 0..length {
                if index.is_multiple_of(256) {
                    checkpoint()?;
                }
                horizontal.push(filtered(point(index), extent, 0, spaced[0], |index| {
                    associate(input[index])
                }));
            }
        }
        let wear = self.parameters.wear.for_grid(raster, self.exposure);
        for (index, &original) in input.iter().enumerate() {
            if index.is_multiple_of(64) {
                checkpoint()?;
            }
            if original[3] <= 0.0 {
                rgba.push(original);
                continue;
            }
            let point = point(index);
            let [r, g, b, alpha] = if horizontal.is_empty() {
                original
            } else {
                let [r, g, b, a] = filtered(point, extent, 1, spaced[1], |index| horizontal[index]);
                if a > 0.0 {
                    [r / a, g / a, b / a, original[3]]
                } else {
                    original
                }
            };
            let [r, g, b] = self.overlay(
                raster,
                point.map(|position| position as f32 + 0.5),
                [r, g, b],
                &wear,
            );
            rgba.push([r, g, b, alpha]);
        }
        Ok(rgba)
    }

    /// Whether the optical stage requires a separate blur pass.
    pub fn has_blur(self) -> bool {
        self.parameters.blur > 0.0
    }

    pub(crate) fn hash_state(self, state: &mut impl std::hash::Hasher) {
        use std::hash::Hash;
        self.gpu_controls(Raster {
            reference_size: [1.0; 2],
            physical_step: [1.0; 2],
            origin: [0.0; 2],
        })
        .expect("unit raster")
        .hash(state);
    }
}

fn associate([r, g, b, a]: [f32; 4]) -> [f32; 4] {
    [r * a, g * a, b * a, a]
}

fn filtered(
    point: [u32; 2],
    extent: [u32; 2],
    axis: usize,
    interval: f32,
    read: impl Fn(usize) -> [f32; 4],
) -> [f32; 4] {
    let index = |coordinate: u32| {
        let mut sample = point;
        sample[axis] = coordinate;
        sample[1] as usize * extent[0] as usize + sample[0] as usize
    };
    let mut result = [0.0; 4];
    for (offset, weight) in [(-2.0, 1.0), (-1.0, 4.0), (0.0, 6.0), (1.0, 4.0), (2.0, 1.0)] {
        let coord = (point[axis] as f32 + interval * offset).clamp(0.0, (extent[axis] - 1) as f32);
        let lo = coord.floor() as u32;
        let hi = (lo + 1).min(extent[axis] - 1);
        let blend = coord - lo as f32;
        let a = read(index(lo));
        let b = read(index(hi));
        for ((channel, lo), hi) in result.iter_mut().zip(a).zip(b) {
            *channel += (weight * (1.0 / 16.0)) * (lo * (1.0 - blend) + hi * blend);
        }
    }
    result
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Raster {
    pub reference_size: [f32; 2],
    pub physical_step: [f32; 2],
    pub origin: [f32; 2],
}

impl Raster {
    fn valid(self) -> bool {
        self.reference_size
            .into_iter()
            .chain(self.physical_step)
            .all(|v| v.is_finite() && v > 0.0)
            && self.origin.into_iter().all(f32::is_finite)
    }

    fn shorter(self) -> f32 {
        self.reference_size[0].min(self.reference_size[1])
    }

    fn anti_alias(self) -> f32 {
        0.5 * self.physical_step[0].max(self.physical_step[1])
    }

    fn blur_interval(self, amount: f32, axis: usize) -> f32 {
        amount * self.shorter() * 0.003 / self.physical_step[axis]
    }
}

fn unit(value: f32) -> bool {
    (0.0..=1.0).contains(&value)
}

fn smooth(start: f32, stop: f32, value: f32) -> f32 {
    let t = ((value - start) / (stop - start)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn mix_rgb(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    std::array::from_fn(|i| a[i] * (1.0 - t) + b[i] * t)
}

fn scramble(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^ (x >> 16)
}

fn random(x: u32) -> f32 {
    ((scramble(x) >> 8) as f32) * (1.0 / 16_777_216.0)
}

fn scratch_motion(scratch: Scratch, group: u32, seconds: f64) -> [f32; 2] {
    let identity = scramble(group + 1);
    let turns = |speed: f32, phase: f32| {
        let speed = f64::from(speed);
        (seconds.rem_euclid(speed.recip()) * speed + f64::from(phase)).rem_euclid(1.0)
            * std::f64::consts::TAU
    };
    let position = if scratch.moving && scratch.amplitude > 0.0 && scratch.speed > 0.0 {
        let wave = turns(scratch.speed * 8.0, random(identity)).sin() as f32;
        let wobble = turns(scratch.speed * 17.3, random(identity ^ 21)).sin() as f32;
        scratch.position
            + scratch.amplitude * (wave * (1.0 - scratch.randomness) + wobble * scratch.randomness)
    } else {
        scratch.position
    };
    let flicker = if scratch.flicker > 0.0 {
        let signal = turns(scratch.flicker * 12.0, random(identity ^ 0xb7)).sin() as f32;
        0.75 + 0.25 * signal
    } else {
        1.0
    };
    [position, flicker]
}

fn dirt_coverage(p: [f32; 2], seed: u32, density: f32, size: f32, blur: f32, aa: f32) -> f32 {
    let [base_x, base_y] = p.map(|value| value.floor() as i32);
    let mut coverage: f32 = 0.0;
    for y in -1..=1 {
        for x in -1..=1 {
            let x = base_x.saturating_add(x);
            let y = base_y.saturating_add(y);
            let id =
                (x as u32).wrapping_mul(0xf8d4_f237) ^ (y as u32).wrapping_mul(0xac95_8ea7) ^ seed;
            if random(id) >= density {
                continue;
            }
            let dx = p[0] - (x as f32 + (0.18 + 0.64 * random(id ^ 13)));
            let dy = p[1] - (y as f32 + (0.18 + 0.64 * random(id ^ 37)));
            let skew = (random(id ^ 107) - 0.5) * 0.52;
            let aspect = 0.67 + 0.53 * random(id ^ 89);
            let adjusted_x = dx + dy * skew;
            let adjusted_y = dy / aspect;
            let distance = (adjusted_x * adjusted_x + adjusted_y * adjusted_y).sqrt();
            let radius = 0.038 * size * (0.65 + 0.70 * random(id ^ 79));
            let edge = 1.0
                - smooth(
                    radius * (1.0 - blur),
                    radius * (1.0 + 0.6 * blur) + aa,
                    distance,
                );
            coverage = coverage.max(edge * (0.57 + 0.4 * random(id ^ 59)));
        }
    }
    coverage
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(
        grade: FilmDamage,
        pixels: &[[f32; 4]],
        extent: [u32; 2],
    ) -> Result<Vec<[f32; 4]>, crate::EffectFloatFrameError> {
        grade.render(pixels, extent, RASTER, &mut || Ok(()))
    }

    const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];
    const RASTER: Raster = Raster {
        reference_size: [47.0, 23.0],
        physical_step: [2.0, 1.0],
        origin: [-0.5, -1.0],
    };

    fn clear() -> Parameters {
        let defaults = Parameters::default();
        Parameters {
            blur: 0.0,
            temperature: 0.0,
            tint: 0.0,
            vignette: Vignette { enabled: false, ..defaults.vignette },
            dirt: Dirt { enabled: false, ..defaults.dirt },
            scratches: [Scratch::DORMANT; SCRATCH_COUNT],
            wear: FilmWear::DEFAULT,
        }
    }

    #[test]
    fn disabled_components_are_identity_including_hidden_color() {
        let pixels = [[2.0, -1.0, 0.125, 0.0], [1.5, 0.75, 0.42, 1.0]];
        let grade = FilmDamage::new(clear(), -3.0, -72, LUMA).unwrap();
        assert!(grade.is_identity());
        assert_eq!(render(grade, &pixels, [2, 1]).unwrap(), pixels);
    }

    #[test]
    fn seeded_fibers_do_not_move_with_the_dirt_clock_or_require_the_dirt_layer() {
        let mut p = clear();
        p.wear.fiber_count = 8;
        p.wear.fiber_length = 30.;
        p.wear.fiber_width = 2.;
        let pixels = vec![[1., 1., 1., 1.]; 24 * 23];
        let sample = |p, seconds, tick| {
            let grade = FilmDamage::new(p, seconds, tick, LUMA).unwrap();
            render(grade, &pixels, [24, 23]).unwrap()
        };
        let first = sample(p, 0., 0);
        assert_ne!(first, pixels);
        assert_eq!(first, sample(p, 1.5, 36));
        assert_eq!(first, sample(p, -1., -24));
        p.wear.seed += 1;
        assert_ne!(first, sample(p, 0., 0));
        p.wear.fiber_opacity = 0.;
        assert!(FilmDamage::new(p, 0., 0, LUMA).unwrap().is_identity());
    }

    #[test]
    fn edge_exposure_adds_scene_light_without_changing_center_or_coverage() {
        let mut p = clear();
        p.wear.edge_exposure = 2.;
        p.wear.edge_color = [1., 0.25, 0., 0.5];
        let mut pixels = vec![[0.5, 0.25, -0.5, 0.25]; 24 * 23];
        pixels[1] = [0.9, 4., -0.5, 0.];
        let grade = FilmDamage::new(p, 0., 0, LUMA).unwrap();
        let actual = render(grade, &pixels, [24, 23]).unwrap();
        assert_eq!(actual[0], [2., 0.625, -0.5, 0.25]);
        assert_eq!(actual[1], pixels[1]);
        assert_eq!(actual[24 * 12 + 12], pixels[24 * 12 + 12]);
        p.wear.edge_color[3] = 0.;
        assert!(FilmDamage::new(p, 0., 0, LUMA).unwrap().is_identity());
    }

    #[test]
    fn global_flicker_is_continuous_across_zero_and_stable_after_reverse_seeks() {
        let mut p = clear();
        p.wear.flicker_stops = 1.;
        p.wear.flicker_hz = 4.;
        let pixels = [[1., -2., 4., 0.5], [1., -2., 4., 1.], [1., -2., 4., 0.]];
        let frame =
            |time| render(FilmDamage::new(p, time, 0, LUMA).unwrap(), &pixels, [3, 1]).unwrap();
        let start = frame(-0.25);
        assert_ne!(start, frame(0.));
        assert_eq!(start, frame(-0.25));
        let gain = start[0][0];
        assert!((0.5..=2.).contains(&gain));
        assert_eq!(start[0], [gain, -2. * gain, 4. * gain, 0.5]);
        assert_eq!(start[1], [gain, -2. * gain, 4. * gain, 1.]);
        assert_eq!(start[2], pixels[2]);
        assert!((frame(-1.0e-6)[0][0] - frame(1.0e-6)[0][0]).abs() < 1.0e-5);
        p.wear.flicker_hz = 0.;
        assert!(FilmDamage::new(p, -3., 0, LUMA).unwrap().is_identity());
    }

    #[test]
    fn dirt_is_reproducible_for_frozen_time_and_static_mode_ignores_time() {
        let mut p = clear();
        p.dirt.enabled = true;
        p.dirt.density = 22.0;
        let start = FilmDamage::new(p, 0.0, 0, LUMA).unwrap();
        let next = FilmDamage::new(p, 1.0 / 24.0, 1, LUMA).unwrap();
        assert_ne!(
            start.gpu_controls(RASTER).unwrap()[5],
            next.gpu_controls(RASTER).unwrap()[5]
        );
        assert_eq!(
            start.gpu_controls(RASTER).unwrap(),
            FilmDamage::new(p, 0.0, 0, LUMA).unwrap().gpu_controls(RASTER).unwrap()
        );
        p.dirt.changing = false;
        assert_eq!(
            FilmDamage::new(p, -1.0, -24, LUMA).unwrap().gpu_controls(RASTER).unwrap(),
            FilmDamage::new(p, 3.0, 72, LUMA).unwrap().gpu_controls(RASTER).unwrap(),
        );
    }

    #[test]
    fn all_five_scratches_have_independent_switches_and_frozen_appearance() {
        let mut p = clear();
        for index in 0..5 {
            p.scratches[index] = Scratch {
                group: true,
                enabled: true,
                color: [index as f32 / 5.0, 0.0, 0.0],
                position: (index + 1) as f32 / 6.0,
                ..Scratch::DORMANT
            };
        }
        let start = FilmDamage::new(p, 0.0, 0, LUMA).unwrap().gpu_controls(RASTER).unwrap();
        let next = FilmDamage::new(p, 0.21, 5, LUMA).unwrap().gpu_controls(RASTER).unwrap();
        for i in 0..5 {
            assert_eq!(start[6 + 2 * i][0], next[6 + 2 * i][0]);
            assert_ne!(start[6 + 2 * i][2], next[6 + 2 * i][2]);
            assert_eq!(start[7 + 2 * i][0], (i as f32 / 5.0).to_bits());
        }
        p.scratches[2].group = false;
        p.scratches[4].enabled = false;
        let restricted = FilmDamage::new(p, 0.0, 0, LUMA).unwrap().gpu_controls(RASTER).unwrap();
        assert_eq!(restricted[10], [0; 4]);
        assert_eq!(restricted[14], [0; 4]);
        assert_eq!(restricted[8], start[8]);
    }

    #[test]
    fn tilt_only_uses_angle_when_tilt_has_magnitude() {
        let mut p = clear();
        p.vignette.enabled = true;
        let points = [[4.0, 5.0], [18.0, 13.0]];
        let wear = p.wear.for_grid(RASTER, 1.);
        let before = FilmDamage::new(p, 0.0, 0, LUMA).unwrap();
        p.vignette.angle_degrees = 80.0;
        let after = FilmDamage::new(p, 0.0, 0, LUMA).unwrap();
        assert!(
            points.into_iter().all(|x| before.overlay(RASTER, x, [1.0; 3], &wear)
                == after.overlay(RASTER, x, [1.0; 3], &wear))
        );
        p.vignette.tilt = 0.8;
        let tilted = FilmDamage::new(p, 0.0, 0, LUMA).unwrap();
        assert_ne!(
            tilted.overlay(RASTER, points[0], [1.0; 3], &wear),
            before.overlay(RASTER, points[0], [1.0; 3], &wear)
        );
    }

    #[test]
    fn blur_stays_associated_and_preserves_original_alpha() {
        let mut p = clear();
        p.blur = 1.0;
        let grade = FilmDamage::new(p, 0.0, 0, LUMA).unwrap();
        let input = [
            [3.0, 0.4, 1.2, 0.5],
            [100.0, 20.0, -20.0, 0.0],
            [3.0, 0.4, 1.2, 1.0],
        ];
        let actual = render(grade, &input, [3, 1]).unwrap();
        for (&got, expected) in actual.iter().zip(input) {
            for (a, b) in got.into_iter().zip(expected) {
                assert!((a - b).abs() <= 3.0e-6);
            }
        }
        assert_eq!(actual[1], input[1]);
        assert_eq!(
            render(grade, &input, [1, 2]),
            Err(crate::EffectFloatFrameError::ExtentMismatch { expected: 2, actual: 3 })
        );
    }
}
