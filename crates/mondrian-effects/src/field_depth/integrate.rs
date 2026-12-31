use super::{FieldDepthPlan, NativeGrid};
use glam::Vec4;

#[derive(Clone, Copy, Default)]
struct Layers {
    near: Vec4,
    far: Vec4,
    background: Vec4,
    // Geometric support of the two aperture bands, visible background
    // support, and number of valid samples in the cell.
    mass: Vec4,
}

impl Layers {
    fn add(&mut self, sample: Self) {
        self.near += sample.near;
        self.far += sample.far;
        self.background += sample.background;
        self.mass += sample.mass;
    }

    fn scaled(self, w: f32) -> Self {
        Self {
            near: self.near * w,
            far: self.far * w,
            background: self.background * w,
            mass: self.mass * w,
        }
    }

    fn resolve(self, radius: f32, original: [f32; 4]) -> [f32; 4] {
        // A focused surface blocks every far sample, even if its own
        // coverage is transparent. Only foreground blur can cross it.
        if radius == 0. && self.near.w == 0. {
            return original;
        }
        let near = self.near / self.mass.x.max(1.);
        let behind = if radius < 0. {
            // Reconstruct only the area uncovered by foreground spread.
            // Using alpha here would duplicate the partially covered edge.
            if self.mass.z > 0. {
                (self.background / self.mass.z) * (1. - self.mass.x.min(1.))
            } else {
                Vec4::ZERO
            }
        } else {
            let base = if radius > 0. && self.mass.y > 0. {
                self.far / self.mass.y
            } else {
                associate(original)
            };
            base * (1. - near.w.min(1.))
        };
        let p = near + behind;
        if p.w <= 0. {
            return [0.; 4];
        }
        let limit = f32::MAX / 1024.;
        let rgb =
            (p.truncate() / p.w).clamp(glam::Vec3::splat(-limit), glam::Vec3::splat(limit)) * 1024.;
        [rgb.x, rgb.y, rgb.z, p.w.min(1.)]
    }
}

// Leave exponent headroom for the temporary sum over an aperture. Each
// coarse cell additionally divides by its area before reducing the lanes.
fn associate(pixel: [f32; 4]) -> Vec4 {
    let [r, g, b, a] = pixel;
    let a = a.clamp(0., 1.);
    Vec4::new(r, g, b, 1024.) * (a / 1024.)
}

fn contribution(radius: f32, band: f32) -> f32 {
    let t = radius.abs() / band;
    let rising = if band == 1. { t } else { 2. * t - 1. };
    rising.min(2. - t).max(0.)
}

struct Source<'a> {
    plan: FieldDepthPlan,
    pixels: &'a [[f32; 4]],
    grid: NativeGrid<'a>,
}

impl Source<'_> {
    fn pixel(&self, x: u32, y: u32) -> [f32; 4] {
        self.pixels[(y * self.plan.extent.width() + x) as usize]
    }

    fn radius(&self, x: u32, y: u32) -> Option<f32> {
        let [z, g, b, valid] = self.grid.sample(x, y);
        (valid == 1. && z >= 0. && z.is_finite() && g == 0. && b == 0.).then(|| self.plan.radius(z))
    }

    fn layers(&self, x: u32, y: u32, band: f32) -> Layers {
        let Some(radius) = self.radius(x, y) else {
            return Layers::default();
        };
        let color = associate(self.pixel(x, y));
        let weight = contribution(radius, band);
        let near = if radius < 0. { weight } else { 0. };
        let far = if radius > 0. { weight } else { 0. };
        let background = if radius < 0. { 0. } else { 1. };
        Layers {
            near: color * near,
            far: color * far,
            background: color * background,
            mass: Vec4::new(near, far, background, 1.),
        }
    }

    /// Match the 64-lane device reduction, including partial edge cells.
    fn cell<E>(
        &self,
        tile: &mut [Layers; 64],
        side: u32,
        x: u32,
        y: u32,
        check: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Layers, E> {
        let samples = side * side;
        let lanes = samples.min(64) as usize;
        tile[..lanes].fill(Layers::default());
        let width = self.plan.extent.width();
        let height = self.plan.extent.height();
        let area = 1. / samples as f32;
        for dy in 0..side.min(height - y) {
            if side >= 64 && dy.is_multiple_of(8) {
                check()?;
            }
            for dx in 0..side.min(width - x) {
                let i = ((dy * side + dx) % 64) as usize;
                tile[i].add(self.layers(x + dx, y + dy, (side * 2) as f32).scaled(area));
            }
        }
        let mut step = lanes / 2;
        while step > 0 {
            for j in 0..step {
                let right = tile[j + step];
                tile[j].add(right);
            }
            step /= 2;
        }
        Ok(tile[0])
    }

    fn aperture(&self, x: u32, y: u32, side: u32, band: f32, level: &[Layers]) -> Layers {
        let width = self.plan.extent.width();
        let height = self.plan.extent.height();
        let cols = width.div_ceil(side);
        let rows = height.div_ceil(side);
        let reach = if band == 1. { 1 } else { 2 };
        let radius = band.min(self.plan.maximum.max(1.));
        let span = side as f32;
        let outer = radius + 0.5 * span;
        let mut acc = Layers::default();
        let cx = x / side;
        let cy = y / side;
        for j in cy.saturating_sub(reach)..(cy + reach + 1).min(rows) {
            let dy = (j * side + ((j + 1) * side).min(height)) as i32 - (2 * y + 1) as i32;
            for i in cx.saturating_sub(reach)..(cx + reach + 1).min(cols) {
                let dx = (i * side + ((i + 1) * side).min(width)) as i32 - (2 * x + 1) as i32;
                let distance2 = (dx * dx + dy * dy) as f32 * 0.25;
                let kernel = ((outer * outer - distance2) / (2. * span * radius)).clamp(0., 1.);
                if kernel > 0. {
                    let sample = if side == 1 {
                        self.layers(i, j, band)
                    } else {
                        level[(j * cols + i) as usize]
                    };
                    acc.add(sample.scaled(kernel));
                }
            }
        }
        if acc.mass.w > 0. {
            acc.scaled(acc.mass.w.recip())
        } else {
            Layers::default()
        }
    }

    fn shade(&self, x: u32, y: u32, cells: &[Layers]) -> [f32; 4] {
        let original = self.pixel(x, y);
        let Some(radius) = self.radius(x, y) else {
            return original;
        };
        let sharp = (1. - radius.abs()).max(0.);
        let mut acc = Layers::default();
        if radius < 0. {
            acc.mass.x = sharp;
            acc.near = associate(original) * sharp;
        } else if radius > 0. {
            acc.mass.y = sharp;
            acc.far = associate(original) * sharp;
        }
        let mut gather = |band: f32, side: u32, level: &[Layers]| {
            let mut layer = self.aperture(x, y, side, band, level);
            let reveal = if radius < 0. {
                contribution(radius, band)
            } else {
                0.
            };
            layer.background *= reveal;
            layer.mass.z *= reveal;
            acc.add(layer);
        };
        gather(1., 1, &[]);
        if self.plan.maximum > 1. {
            gather(2., 1, &[]);
        }
        for &[side, _, _, offset] in &self.plan.levels[..self.plan.count as usize] {
            gather((2 * side) as f32, side, &cells[offset as usize..]);
        }
        acc.resolve(radius, original)
    }
}

pub(super) fn run<E>(
    primary: &mut [[f32; 4]],
    grid: NativeGrid<'_>,
    plan: FieldDepthPlan,
    check: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    let mut pixels = Vec::new();
    let mut cells = Vec::new();
    if pixels.try_reserve_exact(primary.len()).is_err()
        || cells.try_reserve_exact(plan.cells as usize).is_err()
    {
        return Ok(false);
    }
    for chunk in primary.chunks(4096) {
        check()?;
        pixels.extend_from_slice(chunk);
    }
    let source = Source { plan, pixels: &pixels, grid };
    let mut tile = [Layers::default(); 64];
    for &[side, cols, rows, _] in &plan.levels[..plan.count as usize] {
        for y in 0..rows {
            check()?;
            for x in 0..cols {
                if (x * side * side).is_multiple_of(4096) {
                    check()?;
                }
                cells.push(source.cell(&mut tile, side, x * side, y * side, check)?);
            }
        }
    }
    for (y, row) in primary.chunks_mut(plan.extent.width() as usize).enumerate() {
        for (x, pixel) in row.iter_mut().enumerate() {
            if x.is_multiple_of(64) {
                check()?;
            }
            *pixel = source.shade(x as u32, y as u32, &cells);
        }
    }
    Ok(true)
}
