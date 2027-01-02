//! One projected prescription for both the CPU scanlines and the device.
//! Coordinates are measured from the frame edge, with centres at i + 0.5.
use super::LensFlareGrade;

const MAX_GHOSTS: usize = 5;
const WORDS: usize = 4 * (3 + 2 * MAX_GHOSTS);

#[derive(Default, Clone, Copy)]
struct Element {
    centre: [f32; 2],
    inverse: [f32; 2],
    tint: [f32; 3],
}

pub(super) struct Projection {
    core: Element,
    streak_inverse: [f32; 2],
    ghosts: [Element; MAX_GHOSTS],
    count: usize,
    gain: f32,
}

impl LensFlareGrade {
    pub(super) fn project(self, width: f32, height: f32) -> Projection {
        let size = [width as f64, height as f64];
        let reference = self.reference_grid.map(|g| g.map(f64::from)).unwrap_or(size);
        let scale = [size[0] / reference[0], size[1] / reference[1]];
        let short = reference[0].min(reference[1]);
        // Extreme but finite off-screen positions can overflow a single
        // float after projection. Saturate only well beyond optical reach.
        let point = |distance: f64| {
            std::array::from_fn(|i| {
                let midpoint = reference[i] * 0.5;
                let centre = midpoint + (f64::from(self.centre[i]) - midpoint) * distance;
                (centre * scale[i]).clamp(-1e12, 1e12) as f32
            })
        };
        let inverse =
            |fraction: f32| scale.map(|s| (1. / (f64::from(fraction) * short * s)) as f32);
        let core = Element {
            centre: point(1.),
            inverse: inverse(self.lens.core_radius()),
            tint: self.lens.core_tint(),
        };
        let streak_inverse = [
            (1. / (f64::from(self.lens.streak_length()) * size[0])) as f32,
            inverse(self.lens.streak_thickness())[1],
        ];
        let layout = self.lens.ghosts();
        let mut ghosts = [Element::default(); MAX_GHOSTS];
        for (i, ghost) in layout.iter().enumerate() {
            ghosts[i] = Element {
                centre: point(f64::from(ghost.position) - 1.),
                inverse: inverse(ghost.radius),
                tint: ghost.tint.map(|c| c * 0.35),
            };
        }
        let gain = if self.is_identity() {
            0.
        } else {
            self.brightness * (1. - self.blend_with_original)
        };
        Projection {
            core,
            streak_inverse,
            ghosts,
            count: layout.len(),
            gain,
        }
    }

    /// Size of the projected element array, independent of frame size.
    pub const GPU_BYTES: u64 = WORDS as u64 * 4;

    /// Header and lens elements for the device. No preset constants are
    /// duplicated by the renderer.
    pub fn gpu_words(self, width: u32, height: u32) -> [u32; WORDS] {
        let p = self.project(width as f32, height as f32);
        let mut words = [0.; WORDS];
        words[..2].copy_from_slice(&p.streak_inverse);
        words[2] = p.gain;
        words[3] = p.count as f32;
        for (dst, element) in
            words[4..].chunks_exact_mut(8).zip(std::iter::once(&p.core).chain(&p.ghosts))
        {
            dst[..2].copy_from_slice(&element.centre);
            dst[2..4].copy_from_slice(&element.inverse);
            dst[4..7].copy_from_slice(&element.tint);
        }
        words.map(f32::to_bits)
    }
}

#[derive(Default, Clone, Copy)]
struct Disc {
    x: f32,
    inverse: f32,
    vertical_squared: f32,
    tint: [f32; 3],
}

pub(super) struct Scanline<'a> {
    projection: &'a Projection,
    core_y2: f32,
    streak: f32,
    discs: [Disc; MAX_GHOSTS],
    count: usize,
}

impl Projection {
    pub(super) fn line(&self, y: f32) -> Scanline<'_> {
        let dy = y - self.core.centre[1];
        let core_y = dy * self.core.inverse[1];
        let streak_y = dy * self.streak_inverse[1];
        let streak = if streak_y.abs() < 4. {
            (-0.5 * streak_y * streak_y).exp() * 0.85
        } else {
            0.
        };
        let mut discs = [Disc::default(); MAX_GHOSTS];
        let mut count = 0;
        for element in &self.ghosts[..self.count] {
            let v = (y - element.centre[1]) * element.inverse[1];
            if v.abs() >= 1. {
                continue;
            }
            discs[count] = Disc {
                x: element.centre[0],
                inverse: element.inverse[0],
                vertical_squared: v * v,
                tint: element.tint,
            };
            count += 1;
        }
        Scanline {
            projection: self,
            core_y2: core_y * core_y,
            streak,
            discs,
            count,
        }
    }
}

impl Scanline<'_> {
    pub(super) fn is_empty(&self) -> bool {
        self.core_y2 >= 225. && self.streak == 0. && self.count == 0
    }

    pub(super) fn emission(&self, x: f32) -> [f32; 3] {
        let projection = self.projection;
        let dx = x - projection.core.centre[0];
        let u = dx * projection.core.inverse[0];
        let radius2 = u * u + self.core_y2;
        let mut intensity = if radius2 < 225. {
            (-0.5 * radius2).exp()
        } else {
            0.
        };
        let taper = 1. - dx.abs() * projection.streak_inverse[0];
        if taper > 0. {
            intensity += self.streak * taper * taper;
        }
        let mut light = projection.core.tint.map(|c| c * intensity);
        for disc in &self.discs[..self.count] {
            let u = (x - disc.x) * disc.inverse;
            let d2 = u * u + disc.vertical_squared;
            if d2 >= 1. {
                continue;
            }
            let t = ((d2.sqrt() - 0.6) * 2.5).clamp(0., 1.);
            let weight = 1. - t * t * (3. - 2. * t);
            for (out, c) in light.iter_mut().zip(disc.tint) {
                *out += c * weight;
            }
        }
        light
    }

    pub(super) fn apply(&self, pixel: &mut [f32; 4], x: f32) {
        if pixel[3] <= 0. || self.projection.gain == 0. {
            return;
        }
        for (out, light) in pixel[..3].iter_mut().zip(self.emission(x)) {
            *out += light * self.projection.gain;
        }
    }
}
