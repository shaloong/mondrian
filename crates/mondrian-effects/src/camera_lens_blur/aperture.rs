//! Bounded area and perimeter quadrature for polygonal lens apertures.

use std::f32::consts::{PI, TAU};

const SECTOR_STEPS: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aperture {
    blades: u8,
    roundness: f32,
    aspect: f32,
    rotation: f32,
    fringe: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApertureError {
    BladeCount,
    Roundness,
    Aspect,
    Rotation,
    Fringe,
}

impl Aperture {
    /// Prepare blade geometry, roundness, aspect, rotation and fringe for aperture sampling.
    pub fn new(
        blades: u8,
        roundness: f32,
        aspect: f32,
        rotation_degrees: f32,
        fringe: f32,
    ) -> Result<Self, ApertureError> {
        if !(3..=10).contains(&blades) {
            return Err(ApertureError::BladeCount);
        }
        if !(0.0..=1.0).contains(&roundness) {
            return Err(ApertureError::Roundness);
        }
        if !(0.01..=100.0).contains(&aspect) {
            return Err(ApertureError::Aspect);
        }
        if !rotation_degrees.is_finite() {
            return Err(ApertureError::Rotation);
        }
        if !(0.0..=500.0).contains(&fringe) {
            return Err(ApertureError::Fringe);
        }
        Ok(Self {
            blades,
            roundness,
            aspect,
            rotation: rotation_degrees.rem_euclid(360.0).to_radians(),
            fringe: fringe * 0.002,
        })
    }

    /// Generate aperture taps at the selected integration quality.
    pub fn sample(self, quality: ApertureQuality) -> Vec<ApertureTap> {
        let half_sector = PI / f32::from(self.blades);
        let cdf = SectorCdf::new(half_sector, self.roundness);
        let (body_steps, rim_steps) = match quality {
            ApertureQuality::Small => (2, 2),
            ApertureQuality::Medium => (4, 3),
            ApertureQuality::Large => (8, 4),
        };
        let adjust = self.aspect.sqrt();
        let (sine, cosine) = self.rotation.sin_cos();
        let blades = usize::from(self.blades);
        let mut taps = Vec::with_capacity((body_steps + rim_steps) * blades);
        if self.fringe < 1.0 {
            for sample in 0..body_steps {
                let u = (sample as f32 + 0.5) / body_steps as f32;
                let angle = cdf.quantile(&cdf.area, u);
                // Reversed binary rank decorrelates radial and angular strata.
                let rank = sample.reverse_bits() >> (usize::BITS - body_steps.ilog2());
                let radius = ((rank as f32 + 0.5) / body_steps as f32).sqrt()
                    * boundary(angle, half_sector, self.roundness);
                let weight = (1.0 - self.fringe) / (body_steps * blades) as f32;
                for blade in 0..blades {
                    let direction = angle + blade as f32 * TAU / blades as f32;
                    let (y, x) = direction.sin_cos();
                    let [x, y] = [x * radius * adjust, y * radius / adjust];
                    taps.push(ApertureTap {
                        offset: [x * cosine - y * sine, x * sine + y * cosine],
                        weight,
                        rim: false,
                    });
                }
            }
        }
        if self.fringe > 0.0 {
            for sample in 0..rim_steps {
                let u = (sample as f32 + 0.5) / rim_steps as f32;
                let angle = cdf.quantile(&cdf.perimeter, u);
                let radius = boundary(angle, half_sector, self.roundness);
                let weight = self.fringe / (rim_steps * blades) as f32;
                for blade in 0..blades {
                    let direction = angle + blade as f32 * TAU / blades as f32;
                    let (y, x) = direction.sin_cos();
                    let [x, y] = [x * radius * adjust, y * radius / adjust];
                    taps.push(ApertureTap {
                        offset: [x * cosine - y * sine, x * sine + y * cosine],
                        weight,
                        rim: true,
                    });
                }
            }
        }
        taps
    }
}

fn boundary(angle: f32, half_sector: f32, roundness: f32) -> f32 {
    let edge = half_sector.cos() / angle.cos();
    edge + (1.0 - edge) * roundness
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApertureQuality {
    Small,
    Medium,
    Large,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ApertureTap {
    pub offset: [f32; 2],
    pub weight: f32,
    pub rim: bool,
}

struct SectorCdf {
    half: f32,
    area: [f32; SECTOR_STEPS + 1],
    perimeter: [f32; SECTOR_STEPS + 1],
}

impl SectorCdf {
    fn new(half: f32, roundness: f32) -> Self {
        let mut area = [0.0; SECTOR_STEPS + 1];
        let mut perimeter = [0.0; SECTOR_STEPS + 1];
        let mut angle = -half;
        let mut radius = boundary(angle, half, roundness);
        let mut last = [radius * angle.cos(), radius * angle.sin()];
        let mut last_area = radius * radius;
        for sample in 1..=SECTOR_STEPS {
            angle = 2.0 * half * (sample as f32 / SECTOR_STEPS as f32 - 0.5);
            radius = boundary(angle, half, roundness);
            let point = [radius * angle.cos(), radius * angle.sin()];
            let next_area = radius * radius;
            area[sample] = area[sample - 1] + 0.5 * (last_area + next_area);
            perimeter[sample] =
                perimeter[sample - 1] + (point[0] - last[0]).hypot(point[1] - last[1]);
            last = point;
            last_area = next_area;
        }
        Self { half, area, perimeter }
    }

    fn quantile(&self, table: &[f32; SECTOR_STEPS + 1], u: f32) -> f32 {
        let value = u * table[SECTOR_STEPS];
        let upper = table.partition_point(|entry| *entry < value);
        let lower = upper - 1;
        let within = (value - table[lower]) / (table[upper] - table[lower]);
        let step = (lower as f32 + within) / SECTOR_STEPS as f32;
        2.0 * self.half * (step - 0.5)
    }
}

/// Allow Float32 rounding when a sampled/inverted channel reaches the focal plane.
pub(super) const FOCUS_EPSILON: f32 = 2.0 * f32::EPSILON;

/// Physical circle of confusion driven by an already mapped channel value.
pub fn blur_radius(maximum: f32, map: Option<f32>, focus: f32, invert: bool) -> f32 {
    let Some(value) = map else {
        return maximum;
    };
    let value = value.clamp(0.0, 1.0);
    let value = if invert { 1.0 - value } else { value };
    let distance = (value - focus).abs();
    if distance <= FOCUS_EPSILON {
        0.0
    } else {
        maximum * distance
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn radial_samples_remain_centered_and_preserve_constant_energy() {
        for blades in 3..=10 {
            for quality in [
                ApertureQuality::Small,
                ApertureQuality::Medium,
                ApertureQuality::Large,
            ] {
                let aperture = Aperture::new(blades, 0.37, 100.0, -634.7, 100.0).unwrap();
                let taps = aperture.sample(quality);
                assert!(taps.len() <= 120);
                let [energy, x, y, rim] = taps.iter().fold([0.0; 4], |[energy, x, y, rim], tap| {
                    [
                        energy + tap.weight,
                        x + tap.weight * tap.offset[0],
                        y + tap.weight * tap.offset[1],
                        rim + if tap.rim { tap.weight } else { 0.0 },
                    ]
                });
                assert!((energy - 1.0).abs() < 2.0e-6);
                assert!(x.abs() < 2.0e-6 && y.abs() < 2.0e-6);
                assert!((rim - 0.2).abs() < 2.0e-6);
            }
        }
    }

    #[test]
    fn a_fully_rounded_aperture_at_maximum_fringe_only_samples_the_ellipse() {
        let aspect = 0.01f32;
        let aperture = Aperture::new(6, 1.0, aspect, 0.0, 500.0).unwrap();
        for tap in aperture.sample(ApertureQuality::Large) {
            let [x, y] = tap.offset;
            assert!(tap.rim);
            assert!((x * x / aspect + y * y * aspect - 1.0).abs() < 2.0e-6);
        }
    }

    #[test]
    fn focus_zeroes_the_radius_after_map_inversion_and_unbound_uses_the_whole_radius() {
        assert_eq!(blur_radius(500.0, Some(0.25), 0.75, true), 0.0);
        assert_eq!(blur_radius(500.0, Some(0.25), 0.75, false), 250.0);
        assert_eq!(blur_radius(500.0, None, 0.75, true), 500.0);
    }
}
