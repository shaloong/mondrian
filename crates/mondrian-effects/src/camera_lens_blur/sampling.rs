//! Physical aperture sampling and scene-linear highlight preparation.

use super::aperture::{ApertureQuality, ApertureTap};

const MAX_LOGICAL_TAPS: usize = 192;

pub(super) fn footprint_scales(taps: &[ApertureTap]) -> [f32; 2] {
    let rim = taps.iter().filter(|tap| tap.rim).count();
    [
        2.0 / ((taps.len() - rim).max(1) as f32).sqrt(),
        std::f32::consts::TAU / rim.max(1) as f32,
    ]
}

#[derive(Debug, Clone, Copy)]
pub struct HighlightControls {
    pub luminance: [f32; 3],
    pub gain: f32,
    pub threshold: f32,
    pub saturation: f32,
    pub linear: bool,
}

impl HighlightControls {
    /// Prepare an RGBA sample for highlight-aware aperture integration.
    pub fn prepare(self, [r, g, b, alpha]: [f32; 4]) -> [f32; 4] {
        if alpha <= 0.0 {
            return [0.0; 4];
        }
        let mut rgb = [r, g, b];
        if self.gain > 0.0 {
            let positive = rgb.map(|channel| channel.max(0.0));
            let largest = positive.into_iter().fold(0.0_f32, f32::max);
            if largest > 0.0 {
                let [lr, lg, lb] = self.luminance;
                let [r, g, b] = positive.map(|channel| channel / largest);
                let luma = (((r * lr) + g * lg) + b * lb).max(0.0);
                let value = (largest * luma).min(f32::MAX);
                if value > self.threshold {
                    let relative = (1.0 - self.threshold / value) * self.gain;
                    let neutral = value * (relative * (1.0 - self.saturation));
                    let tint = relative * self.saturation;
                    for (channel, source) in rgb.iter_mut().zip(positive) {
                        *channel =
                            (*channel + (source * tint + neutral)).clamp(-f32::MAX, f32::MAX);
                    }
                }
            }
        }
        let stored = if self.linear {
            rgb
        } else {
            rgb.map(encode_signed_srgb)
        };
        [
            stored[0] * alpha,
            stored[1] * alpha,
            stored[2] * alpha,
            alpha,
        ]
    }

    /// Return the integrated highlight response to the output representation.
    pub fn finish(self, [r, g, b, alpha]: [f32; 4]) -> [f32; 4] {
        if alpha <= 0.0 {
            return [0.0; 4];
        }
        let straight = [r, g, b].map(|channel| (channel / alpha).clamp(-f32::MAX, f32::MAX));
        let rgb = if self.linear {
            straight
        } else {
            straight.map(decode_signed_srgb)
        };
        [rgb[0], rgb[1], rgb[2], alpha.min(1.0)]
    }
}

fn encode_signed_srgb(value: f32) -> f32 {
    let x = value.abs();
    let magnitude = if x <= 0.003_130_8 {
        x * 12.92
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    };
    magnitude.copysign(value)
}

fn decode_signed_srgb(value: f32) -> f32 {
    let x = value.abs();
    let magnitude = if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4).min(f32::MAX)
    };
    magnitude.copysign(value)
}

/// One physical footprint transformed into actual raster pixels.
#[derive(Debug, Clone, Copy)]
pub struct ApertureSampling {
    pub pixels_per_unit: [f32; 2],
    pub major_step: [f32; 2],
    pub major_length: f32,
    pub minor_length: f32,
}

#[derive(Clone, Copy)]
pub(super) struct ApertureFootprint {
    subdivisions: u32,
    major: f32,
    lod: f32,
}

impl ApertureSampling {
    /// Long and short singular values/axes of the physical-to-raster ellipse.
    pub fn new(aspect: f32, rotation_degrees: f32, pixels_per_unit: [f32; 2]) -> Self {
        let aspect_scale = aspect.sqrt();
        let (sine, cosine) = rotation_degrees.rem_euclid(360.0).to_radians().sin_cos();
        let [sx, sy] = pixels_per_unit;
        let a = sx * aspect_scale * cosine;
        let b = -sx * sine / aspect_scale;
        let c = sy * aspect_scale * sine;
        let d = sy * cosine / aspect_scale;
        let [xx, xy, yy] = [a * a + b * b, a * c + b * d, c * c + d * d];
        let lambda = (xx + yy + (xx - yy).hypot(2.0 * xy)) * 0.5;
        let major_length = lambda.sqrt();
        let minor_length = (sx * sy).abs() / major_length;
        let angle = 0.5 * (2.0 * xy).atan2(xx - yy);
        let (s, c) = angle.sin_cos();
        Self {
            pixels_per_unit,
            major_step: [c, s],
            major_length,
            minor_length,
        }
    }

    /// Choose the aperture tap budget for the effective blur radius.
    pub fn quality(self, radius: f32) -> ApertureQuality {
        if radius * self.major_length <= 8.0 {
            ApertureQuality::Small
        } else if radius * self.minor_length <= 24.0 || self.major_length > 8.0 * self.minor_length
        {
            ApertureQuality::Medium
        } else {
            ApertureQuality::Large
        }
    }

    pub(super) fn footprints(
        self,
        radius: f32,
        tap_count: usize,
        scales: [f32; 2],
    ) -> [ApertureFootprint; 2] {
        let subdivision_limit = (MAX_LOGICAL_TAPS / tap_count.max(1)).clamp(1, 7) as f32;
        scales.map(|scale| {
            let r = radius * scale;
            let minor = (r * self.minor_length).max(1.0);
            let major = (r * self.major_length).max(minor);
            let subdivisions = (major / minor).ceil().clamp(1.0, subdivision_limit) as u32;
            // At the anisotropic tap limit, broader footprints trade
            // transverse detail for stable energy.
            let lod = minor.max(major / subdivisions as f32).log2();
            ApertureFootprint { subdivisions, major, lod }
        })
    }

    /// Gather the aperture at a raster center using a renderer-provided area sampler.
    pub(super) fn gather(
        self,
        center: [f32; 2],
        radius: f32,
        taps: &[ApertureTap],
        footprints: [ApertureFootprint; 2],
        mut sample: impl FnMut([f32; 2], f32) -> [f32; 4],
    ) -> [f32; 4] {
        let mut output = [0.0; 4];
        for tap in taps {
            let [x, y] = tap.offset;
            let origin = [
                center[0] - radius * x * self.pixels_per_unit[0],
                center[1] - radius * y * self.pixels_per_unit[1],
            ];
            let ApertureFootprint { subdivisions, major, lod } = footprints[usize::from(tap.rim)];
            let weight = tap.weight / subdivisions as f32;
            for i in 0..subdivisions {
                let shift = if subdivisions > 1 {
                    ((i as f32 + 0.5) / subdivisions as f32 - 0.5) * major
                } else {
                    0.0
                };
                let point = [
                    origin[0] + shift * self.major_step[0],
                    origin[1] + shift * self.major_step[1],
                ];
                for (value, source) in output.iter_mut().zip(sample(point, lod)) {
                    *value += weight * source;
                }
            }
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::super::aperture::Aperture;
    use super::*;

    #[test]
    fn high_aspect_physically_rotated_aperture_has_bounded_cost_and_no_centroid_shift() {
        let a = Aperture::new(10, 0.57, 100.0, 37.0, 100.0).unwrap();
        let sampling = ApertureSampling::new(100.0, 37.0, [1.5, 0.75]);
        let taps = a.sample(sampling.quality(500.0));
        let mut calls = 0;
        let center = [1000.0, 700.0];
        let footprints = sampling.footprints(500.0, taps.len(), footprint_scales(&taps));
        let data = sampling.gather(center, 500.0, &taps, footprints, |[x, y], lod| {
            calls += 1;
            assert!(lod.is_finite() && lod >= 0.0);
            [(x - center[0]) / 5000.0, (y - center[1]) / 5000.0, 2.0, 1.0]
        });
        assert!(calls <= MAX_LOGICAL_TAPS);
        assert!(calls > taps.len());
        assert!(data[0].abs() < 2.0e-6 && data[1].abs() < 2.0e-6);
        assert!((data[2] - 2.0).abs() < 4.0e-6 && (data[3] - 1.0).abs() < 2.0e-6);
    }

    #[test]
    fn perceptual_highlights_round_trip_negative_hdr_and_ignore_hidden_rgb() {
        let controls = HighlightControls {
            luminance: [0.2126, 0.7152, 0.0722],
            gain: 0.0,
            threshold: 0.8,
            saturation: 0.0,
            linear: false,
        };
        let input = [-0.125, 0.01, 7.0, 0.625];
        let rendered = controls.finish(controls.prepare(input));
        for (actual, expected) in rendered.into_iter().zip(input) {
            assert!((actual - expected).abs() < 2.0e-6);
        }
        let transparent = controls.prepare([301.0, 11.0, 13.0, 0.0]);
        assert_eq!(transparent, [0.0; 4]);
        let boosted = HighlightControls { gain: 1.0, linear: true, ..controls };
        let original = [1.25, 7.0, 0.5, 1.0];
        let bright = boosted.finish(boosted.prepare(original));
        let increment = bright[0] - original[0];
        assert!(increment > 0.0);
        for i in 1..3 {
            assert!(((bright[i] - original[i]) - increment).abs() < 1.0e-6);
        }
    }
}
