//! One immutable painter-ordered tile table shared by both rasterizers.
use super::*;
use mondrian_core::ImageSampling;

pub(super) const TILE: u32 = 16;
const MAX_TILE: u32 = 512;
const MAX_REFERENCES: usize = 1 << 19;
const WORDS: usize = 13;
pub type FoamUniform = [[u32; 4]; WORDS];
type Record = [[f32; 4]; 2];

pub struct FoamTiles {
    pub(super) discs: Vec<Record>,
    pub(super) bins: Vec<u32>,
    pub(super) uniform: FoamUniform,
}

impl FoamTiles {
    pub fn controls(&self) -> &FoamUniform {
        &self.uniform
    }
    pub fn records(&self) -> &[Record] {
        &self.discs
    }
    /// Leading offsets followed by indexes into records, stable by birth order.
    pub fn bins(&self) -> &[u32] {
        &self.bins
    }
    pub fn references(&self) -> usize {
        self.bins.len() - 1 - (self.uniform[0][2] * self.uniform[0][1].div_ceil(TILE)) as usize
    }
    pub(super) fn row(&self, i: usize) -> [f32; 4] {
        self.uniform[i].map(f32::from_bits)
    }
}

fn grid(extent: EffectFrameExtent) -> Result<[u32; 2], FoamError> {
    let wh = [extent.width(), extent.height()];
    if wh.contains(&0) || wh[0].saturating_mul(wh[1]) > 1 << 24 || wh.iter().any(|&v| v > 65536) {
        return Err(FoamError::Budget);
    }
    Ok(wh.map(|n| n.div_ceil(TILE)))
}

pub(super) fn step(sampling: ImageSampling) -> Result<Vec2, FoamError> {
    let par = sampling.sample_aspect_ratio().to_f64();
    let [x, y] = sampling.render_scale();
    let v = Vec2::new((par / x.to_f64()) as f32, (1. / y.to_f64()) as f32);
    if v.min_element() < 1e-6 || v.max_element() > 1e6 {
        return Err(FoamError::Sources);
    }
    Ok(v)
}

impl FoamGrade {
    pub(crate) fn scratch_bytes(&self, extent: EffectFrameExtent) -> Result<usize, FoamError> {
        let [x, y] = grid(extent)?;
        let tiles = (x * y) as usize;
        let entries = tiles.saturating_mul(self.discs.len()).min(MAX_REFERENCES);
        Ok((2 * (tiles + 1) + entries) * size_of::<u32>()
            + self.discs.len().max(1) * size_of::<Record>())
    }

    pub fn tiles(
        &self,
        extent: EffectFrameExtent,
        sampling: ImageSampling,
        sources: [Option<(EffectFrameExtent, ImageSampling, [f32; 6])>; 3],
    ) -> Result<FoamTiles, FoamError> {
        let [nx, ny] = grid(extent)?;
        let size = Vec2::new(extent.width() as f32, extent.height() as f32);
        let pixels = step(sampling)?;
        let display = size * pixels;
        let aspect = display.x / display.y;
        if !(0.0001..=10000.).contains(&aspect) {
            return Err(FoamError::Sources);
        }
        let per_unit = Vec2::new(size.x / (aspect * self.domain.y), size.y / self.domain.y);
        let advection = if sources[2].is_some() && self.flow_contrast > 0. {
            per_unit * 2.
        } else {
            Vec2::ZERO
        };
        let mut u = [[0u32; 4]; WORDS];
        u[0] = [
            extent.width(),
            extent.height(),
            nx,
            self.appearance.blend as u32,
        ];
        let mut flow_scale = Vec2::ONE;
        for (i, src) in sources.into_iter().enumerate() {
            if let Some((grid, sampling, [a, b, c, d, e, f])) = src {
                if grid.is_empty()
                    || [a, b, c, d, e, f].into_iter().any(|v| !v.is_finite() || v.abs() > 1e8)
                {
                    return Err(FoamError::Sources);
                }
                u[1][i] = 1;
                u[7 + i * 2] = [a, b, c, 0.].map(f32::to_bits);
                u[8 + i * 2] = [d, e, f, 0.].map(f32::to_bits);
                if i == 2 && self.appearance.flow_fit == FlowFit::Center {
                    flow_scale = display
                        / (step(sampling)? * Vec2::new(grid.width() as f32, grid.height() as f32));
                }
            }
        }
        if advection == Vec2::ZERO {
            u[1][2] = 0;
        }
        u[2] = [1. / size.x, 1. / size.y, advection.x, advection.y].map(f32::to_bits);
        u[3] = [
            self.luminance[0],
            self.luminance[1],
            self.luminance[2],
            self.flow_contrast,
        ]
        .map(f32::to_bits);
        let material = self.appearance.texture.material();
        u[4] = material[0].map(f32::to_bits);
        u[5] = material[1].map(f32::to_bits);
        u[6] = [
            flow_scale.x,
            flow_scale.y,
            self.reflection,
            self.reflection_mix,
        ]
        .map(f32::to_bits);

        let mut discs = Vec::new();
        discs
            .try_reserve_exact(self.discs.len().max(1))
            .map_err(|_| FoamError::Allocation)?;
        let headers = (nx * ny) as usize + 1;
        let mut bins = Vec::new();
        bins.try_reserve_exact(headers).map_err(|_| FoamError::Allocation)?;
        bins.resize(headers, 0u32);
        // Include the maximum inverse flow displacement and subpixel support.
        let visit = |r: &Record, touch: &mut dyn FnMut(usize)| {
            let center = Vec2::from_slice(&r[0]);
            let pad = Vec2::new(1. / r[0][2], 1. / r[0][3]) + advection + Vec2::splat(1.);
            let lo = ((center - pad) / TILE as f32).max(Vec2::ZERO).as_uvec2();
            let hi = ((center + pad) / TILE as f32).ceil().max(Vec2::ZERO).as_uvec2();
            for y in lo.y..hi.y.min(ny) {
                for x in lo.x..hi.x.min(nx) {
                    touch((y * nx + x) as usize)
                }
            }
        };
        let mut total = 0usize;
        for d in &self.discs {
            let center = d.center * per_unit + size * 0.5;
            let radius = per_unit * d.radius;
            let peak = (radius.x * 2.).min(1.) * (radius.y * 2.).min(1.) * d.opacity;
            let radius = radius.max(Vec2::ONE);
            let slope = (radius.min_element() * 0.5).max(1.);
            let r = [
                [center.x, center.y, 1. / radius.x, 1. / radius.y],
                [d.orientation.x, d.orientation.y, peak, slope],
            ];
            let mut dense = false;
            let before = total;
            visit(&r, &mut |i| {
                bins[i] += 1;
                dense |= bins[i] > MAX_TILE;
                total += 1;
            });
            if dense || total > MAX_REFERENCES {
                return Err(FoamError::Budget);
            }
            if total > before {
                discs.push(r);
            }
        }
        // Convert counts to exclusive right endpoints and fill backwards. The
        // decremented endpoints become starts, so no auxiliary cursor array is live.
        bins.try_reserve_exact(total).map_err(|_| FoamError::Allocation)?;
        let mut cursor = headers as u32;
        for v in &mut bins {
            cursor += *v;
            *v = cursor;
        }
        bins.resize(headers + total, 0);
        for (id, r) in discs.iter().enumerate().rev() {
            visit(r, &mut |i| {
                bins[i] -= 1;
                let dest = bins[i] as usize;
                bins[dest] = id as u32;
            });
        }
        if discs.is_empty() {
            discs.push([[0.; 4]; 2]);
        }
        Ok(FoamTiles { bins, discs, uniform: u })
    }
}

// Tint, interior opacity, rim gain, highlight strength, radial film variation,
// and angular lighting contrast. The empty ring and opaque disc remain useful
// for custom texture masks.
impl Texture {
    fn material(self) -> [[f32; 4]; 2] {
        use Texture::*;
        match self {
            Pearl => [[1., 0.92, 0.85, 0.58], [0.56, 0.9, 0.14, 0.22]],
            Glass => [[0.75, 0.9, 1., 0.04], [0.8, 1., 0.04, 0.13]],
            Soap => [[0.68, 0.91, 1., 0.15], [0.8, 0.95, 0.54, 0.25]],
            Mist => [[0.85, 0.91, 0.99, 0.4], [0.12, 0.15, 0.08, 0.1]],
            Ice => [[0.48, 0.78, 1., 0.49], [0.7, 1.25, 0.21, 0.34]],
            Amber => [[1., 0.54, 0.11, 0.55], [0.36, 0.84, 0.18, 0.29]],
            Emerald => [[0.08, 0.81, 0.46, 0.27], [0.79, 0.72, 0.26, 0.31]],
            Sapphire => [[0.08, 0.36, 0.9, 0.52], [0.42, 0.97, 0.13, 0.24]],
            Copper => [[0.83, 0.36, 0.21, 0.8], [0.19, 0.88, 0.21, 0.48]],
            Ink => [[0.03, 0.04, 0.07, 0.92], [0.08, 0.24, 0.01, 0.04]],
            Chalk => [[0.95, 0.95, 0.88, 0.87], [0.06, 0.06, 0., 0.08]],
            Neon => [[0.47, 1.13, 0.69, 0.07], [1.63, 0.51, 0.84, 0.46]],
            Opal => [[0.95, 0.8, 0.99, 0.62], [0.28, 0.84, 0.61, 0.12]],
            Smoke => [[0.35, 0.36, 0.38, 0.22], [0.24, 0.26, 0.08, 0.32]],
            Honey => [[0.95, 0.68, 0.19, 0.77], [0.25, 0.65, 0.04, 0.14]],
            Coral => [[1., 0.37, 0.35, 0.57], [0.41, 0.56, 0.11, 0.18]],
            Mercury => [[0.6, 0.63, 0.71, 0.95], [0.11, 1.43, 0.06, 0.68]],
            Ring => [[1., 1., 1., 0.], [1., 0., 0., 0.]],
            Solid => [[1., 1., 1., 1.], [0., 0., 0., 0.]],
        }
    }
}
