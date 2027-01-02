//! Separable reflection in the author's pixel grid. Project the displacement
//! back to the actual source grid before quantization. Both backends then
//! perform a pair of integer additions and one side test per pixel.
use super::MirrorGrade;

pub(super) const UNIT: i64 = 1 << 24;
pub(super) const FRACTION: i64 = UNIT - 1;

#[derive(Clone, Copy)]
pub(crate) struct Projection {
    direct: [f64; 2],
    cross: [f64; 2],
    translation: [f64; 2],
    size: [usize; 2],
    pub(super) dominant: usize,
    pub(super) positive: bool,
}

impl Projection {
    /// The contribution of a single column or row to both output components.
    /// Self motion ranges from -2N to 0. Beyond [-N,3N] a cross term can
    /// only sample the outermost texel, even after adding the self motion.
    pub(super) fn axis(&self, axis: usize, index: usize) -> [i64; 2] {
        let other = 1 - axis;
        let n = self.size[other] as f64;
        let mut d = [0; 2];
        d[axis] = (self.direct[axis] * index as f64 * UNIT as f64).round() as i64;
        let cross = self.cross[other].mul_add(index as f64, self.translation[other]);
        d[other] = (cross.clamp(-n, 3. * n) * UNIT as f64).round() as i64;
        d
    }

    #[inline]
    pub(super) fn reflect(&self, x: [i64; 2], y: [i64; 2]) -> Option<[i64; 2]> {
        let delta = [x[0] + y[0], x[1] + y[1]];
        let d = delta[self.dominant];
        (d != 0 && (d > 0) == self.positive).then_some(delta)
    }

    pub(super) fn unchanged(&self) -> bool {
        // The selected component is monotone in each axis, even after
        // clipping and rounding. Its extrema therefore lie at the corners.
        [0, self.size[0] - 1].into_iter().all(|x| {
            [0, self.size[1] - 1]
                .into_iter()
                .all(|y| self.reflect(self.axis(0, x), self.axis(1, y)).is_none())
        })
    }

    pub(super) fn axial_delta(&self, index: usize) -> i64 {
        let i = self.dominant;
        self.axis(1 - i, 0)[i] - 2 * index as i64 * UNIT
    }
}

impl MirrorGrade {
    pub(crate) fn projection(self, width: usize, height: usize) -> Projection {
        let size = [width, height];
        let grid = self
            .reference_grid
            .map(|g| g.map(f64::from))
            .unwrap_or_else(|| size.map(|n| n as f64));
        let scale = [width as f64 / grid[0], height as f64 / grid[1]];
        let normal = self.axis_normal();
        let direction = [normal[0] * scale[0], normal[1] * scale[1]];
        let dominant = usize::from(direction[1].abs() > direction[0].abs());
        let origin = self.signed_distance(0.5 / scale[0] - 0.5, 0.5 / scale[1] - 0.5, normal);
        let shear = -2. * normal[0] * normal[1];
        Projection {
            direct: normal.map(|v| -2. * v * v),
            cross: [shear * scale[0] / scale[1], shear * scale[1] / scale[0]],
            translation: direction.map(|d| -2. * d * origin),
            size,
            dominant,
            positive: normal[dominant] > 0.,
        }
    }

    /// A side selector followed by two signed whole pixels and two
    /// independent Q24 fractions per column or row.
    pub const fn gpu_upload_bytes(width: u32, height: u32) -> u64 {
        4 + 12 * (width as u64 + height as u64)
    }

    /// Packed axis terms for the admitted raster. The largest whole
    /// component is bounded by 3 × 8192 and fits in a signed half-word.
    pub fn gpu_words(self, width: u32, height: u32) -> Vec<u32> {
        let geometry = self.projection(width as usize, height as usize);
        let mut words = Vec::with_capacity(Self::gpu_upload_bytes(width, height) as usize / 4);
        words.push(geometry.dominant as u32 | (u32::from(geometry.positive) << 1));
        for (axis, length) in [width, height].into_iter().enumerate() {
            for i in 0..length {
                let [x, y] = geometry.axis(axis, i as usize);
                words.extend([
                    ((x >> 24) as u32 & 0xffff) | (((y >> 24) as u32) << 16),
                    (x & FRACTION) as u32,
                    (y & FRACTION) as u32,
                ]);
            }
        }
        words
    }
}
