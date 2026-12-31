//! Physical wave strokes and their equal-area reconstruction grid.
//! The signed distance increases outwards, including on a concave star.

/// The cross-section of one wave stroke. Values are also the device codes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum WaveProfile {
    /// Constant ink across the stroke.
    #[default]
    Square = 1,
    /// Piecewise linear, peaking at the center.
    Triangle,
    /// Rises toward the outside edge.
    SawOut,
    /// Rises toward the inside edge.
    SawIn,
    /// Three standard deviations on either side.
    Gaussian,
    /// One positive half-cycle.
    Sine,
    /// Compact quartic with zero slope at the center and both edges.
    Bell,
}

impl WaveProfile {
    fn opacity(self, z: f32) -> f32 {
        match self {
            Self::Square => 1.0,
            Self::Triangle => 1.0 - z.abs(),
            Self::SawOut => 0.5 + 0.5 * z,
            Self::SawIn => 0.5 - 0.5 * z,
            Self::Gaussian => {
                const TAIL: f32 = 0.011108996;
                ((-4.5 * z * z).exp() - TAIL) / (1.0 - TAIL)
            }
            Self::Sine => (std::f32::consts::FRAC_PI_2 * z).cos(),
            Self::Bell => {
                let t = 1.0 - z * z;
                t * t
            }
        }
        .clamp(0., 1.)
    }
}

/// One symmetric wave contour frozen for the current render time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WaveOutline {
    /// Emitter in unscaled source samples from the raster edge.
    pub position: [f32; 2],
    /// Half of one symmetry sector, or zero for a circle.
    pub half_angle: f32,
    /// Radius at the half-sector boundary, relative to the wave radius.
    pub edge_ratio: f32,
    /// Half of the physical stroke width.
    pub half_width: f32,
    /// Opacity across the stroke.
    pub profile: WaveProfile,
    /// Number of equal-area cells in one output pixel, 1 through 16.
    pub quality: u8,
    /// Alpha multiplier for a single reflection at the layer boundary.
    pub reflection: f32,
}

impl WaveOutline {
    /// Endpoint of a folded half-sector in the local frame.
    pub(super) fn edge(self, radius: f32) -> [f32; 2] {
        let (sine, cosine) = self.half_angle.sin_cos();
        [
            radius * self.edge_ratio * cosine,
            radius * self.edge_ratio * sine,
        ]
    }

    fn distance(self, radius: f32, point: [f32; 2], edge: [f32; 2]) -> f32 {
        let [x, y] = point;
        if self.half_angle == 0.0 {
            return (x * x + y * y).sqrt() - radius;
        }
        let period = 2.0 * self.half_angle;
        let sector = (y.atan2(x) / period).round() * period;
        let (sine, cosine) = sector.sin_cos();
        let dx = cosine * x + sine * y - radius;
        let dy = (cosine * y - sine * x).abs();
        let ex = edge[0] - radius;
        let ey = edge[1];
        let norm = (ex * ex + ey * ey).max(f32::MIN_POSITIVE);
        let t = ((dx * ex + dy * ey) / norm).clamp(0., 1.);
        let u = dx - t * ex;
        let v = dy - t * ey;
        let magnitude = (u * u + v * v).sqrt();
        if ex * dy > ey * dx {
            -magnitude
        } else {
            magnitude
        }
    }

    pub(super) fn inner_radius(self, radius: f32, edge: [f32; 2]) -> f32 {
        self.distance(radius, [0.0; 2], edge).abs()
    }

    fn sample(self, d: f32, aa: f32) -> f32 {
        let h = self.half_width;
        if self.profile == WaveProfile::Square {
            // Preserve the original analytical one-sample reconstruction.
            return ((h + aa - d.abs()) / (2.0 * aa)).clamp(0., 1.);
        }
        let lo = (d - aa).max(-h);
        let hi = (d + aa).min(h);
        if lo >= hi {
            return 0.;
        }
        let z = ((lo + hi) / (2. * h)).clamp(-1., 1.);
        ((hi - lo) / (2. * aa)).min(1.) * self.profile.opacity(z)
    }

    pub(super) fn coverage(
        self,
        particle: &super::RasterParticle,
        delta: [f32; 2],
        samples: &[[f32; 4]],
        path: &[[f32; 4]],
    ) -> f32 {
        let [cosine, sine] = particle.orientation;
        let edge = particle.wave_edge;
        let mut weight = 0.;
        for &[ox, oy, aa, _] in samples {
            let dx = delta[0] + ox;
            let dy = delta[1] + oy;
            let mut point = [cosine * dx + sine * dy, cosine * dy - sine * dx];
            let d = if path.is_empty() {
                self.distance(particle.radius, point, edge)
            } else {
                if particle.reflected {
                    point[1] = -point[1];
                }
                super::wave_paths::distance(point, particle.radius, self.half_angle, path)
            };
            weight += self.sample(d, aa);
        }
        weight / samples.len() as f32
    }
}

// A row with k samples occupies k/n of the pixel height. This makes every
// subcell area 1/n even for prime n; its physical diagonal accounts for PAR.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct WaveSamples {
    entries: [[f32; 4]; 16],
    count: u8,
}

impl WaveSamples {
    pub(super) fn prepare(
        &mut self,
        quality: u8,
        physical: [f32; 2],
        aa: f32,
    ) -> Result<(), super::ParticleError> {
        if self.count == quality && quality > 0 {
            return Ok(());
        }
        if self.count != 0 || !(1..=16).contains(&quality) {
            return Err(super::ParticleError::InvalidRaster);
        }
        self.count = quality;
        if quality == 1 {
            self.entries[0] = [0., 0., aa, 0.];
            return Ok(());
        }
        let rows = f32::from(quality).sqrt().round() as u8;
        let n = f64::from(quality);
        let mut first = 0;
        for row in 0..rows {
            let cols = quality / rows + u8::from(row < quality % rows);
            let k = f64::from(cols);
            let h = k / n;
            let y = (f64::from(first) + 0.5 * k) / n - 0.5;
            let half_diag = 0.5 * (f64::from(physical[0]) / k).hypot(f64::from(physical[1]) * h);
            for col in 0..cols {
                let x = (f64::from(col) + 0.5) / k - 0.5;
                self.entries[usize::from(first + col)] = [
                    (x * f64::from(physical[0])) as f32,
                    (y * f64::from(physical[1])) as f32,
                    half_diag as f32,
                    0.,
                ];
            }
            first += cols;
        }
        Ok(())
    }

    pub(super) fn entries(&self) -> &[[f32; 4]] {
        &self.entries[..usize::from(self.count)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn radio_waves_fold_regular_polygons_without_a_side_count_cutoff() {
        // Compare against the analytic apothem at the middle of a far
        // edge. The neighboring vertices still lie on the circumcircle.
        let radius = 4096.;
        for n in 3..=128 {
            let theta = std::f64::consts::PI / f64::from(n);
            let half_angle = std::f32::consts::PI / (n as f32);
            let wave = WaveOutline {
                position: [0.; 2],
                half_angle,
                edge_ratio: half_angle.cos(),
                half_width: 0.5,
                profile: WaveProfile::Square,
                quality: 1,
                reflection: 0.,
            };
            let edge = wave.edge(radius);
            let apothem = f64::from(radius) * theta.cos();
            let point = |angle: f64, r: f64| [(angle.cos() * r) as f32, (angle.sin() * r) as f32];
            let axis = 2. * theta * f64::from(n / 3);
            let vertex = point(axis, f64::from(radius));
            assert!(wave.distance(radius, vertex, edge).abs() < 0.003, "n={n}");
            for d in [-0.5, 0., 0.5] {
                let mid = point(axis + theta, apothem + d);
                let signed = wave.distance(radius, mid, edge);
                assert!(
                    (f64::from(signed) - d).abs() < 0.003,
                    "n={n}, d={d}, actual={signed}"
                );
            }
        }
    }

    #[test]
    fn radio_waves_profiles_have_signed_physical_cross_sections() {
        let wave = WaveOutline {
            position: [0.; 2],
            half_angle: 0.,
            edge_ratio: 1.,
            half_width: 2.,
            profile: WaveProfile::Square,
            quality: 1,
            reflection: 0.,
        };
        let outside = wave.distance(3., [4., 0.], wave.edge(3.));
        let inside = wave.distance(3., [2., 0.], wave.edge(3.));
        assert_eq!((inside, outside), (-1., 1.));
        assert_eq!(wave.sample(2., 0.5), 0.5);
        for (profile, expected) in [
            (WaveProfile::Square, 1.),
            (WaveProfile::Triangle, 0.5),
            (WaveProfile::SawOut, 0.75),
            (WaveProfile::SawIn, 0.25),
            (WaveProfile::Gaussian, 0.31706575),
            (WaveProfile::Sine, std::f32::consts::FRAC_1_SQRT_2),
            (WaveProfile::Bell, 0.5625),
        ] {
            let w = WaveOutline { profile, ..wave };
            assert_eq!(w.sample(2.5, 0.5), 0.);
            assert_eq!(w.sample(-2.5, 0.5), 0.);
            assert!(
                (w.sample(outside, 0.125) - expected).abs() < 1e-6,
                "{profile:?}"
            );
            let reversed = match profile {
                WaveProfile::SawIn | WaveProfile::SawOut => 1. - expected,
                _ => expected,
            };
            assert!((w.sample(inside, 0.125) - reversed).abs() < 1e-6);
        }
    }

    #[test]
    fn radio_waves_all_sample_counts_preserve_the_physical_centroid() {
        for n in 1..=16 {
            let mut grid = WaveSamples::default();
            grid.prepare(n, [4., 1.], 0.5 * 17_f32.sqrt()).unwrap();
            assert_eq!(grid.entries().len(), usize::from(n));
            for &[x, y, aa, _] in grid.entries() {
                assert!(x.abs() < 2. && y.abs() < 0.5 && aa > 0.);
            }
            for axis in 0..2 {
                assert!(grid.entries().iter().map(|cell| cell[axis]).sum::<f32>().abs() < 1e-6);
            }
            assert!(grid.prepare(17 - n, [4., 1.], 2.).is_err());
        }
        for n in [0, 17] {
            assert!(WaveSamples::default().prepare(n, [1.; 2], 1.).is_err());
        }
    }
}
