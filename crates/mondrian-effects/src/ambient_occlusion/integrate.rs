use super::Settings;

type Pixel = [f32; 4];
type Direction = [f32; 3];

pub(super) struct Surface<'a> {
    pixels: &'a [Pixel],
    size: [u32; 2],
    focal: [f32; 2],
}

fn valid([x, y, z, w]: Pixel) -> bool {
    w == 1. && z.is_normal() && z > 0. && x.abs() <= 20_000. && y.abs() <= 20_000.
}

fn dot(a: Direction, b: Direction) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

// Work in units of a local depth scale to avoid losing all precision
// on shallow gradients, and to keep very distant surfaces finite.
fn delta(a: Pixel, b: Pixel, scale: f32) -> Direction {
    let dz = (b[2] - a[2]) / scale;
    let z = a[2] / scale;
    [
        (b[0] - a[0]) * z + b[0] * dz,
        (b[1] - a[1]) * z + b[1] * dz,
        dz,
    ]
}

fn tangent(a: Pixel, b: Pixel, c: Pixel) -> Option<Direction> {
    let (lo, hi) = match (valid(a), valid(c)) {
        (false, false) => return None,
        (true, true) if (b[2] - a[2]).abs() > (c[2] - b[2]).abs() => (b, c),
        (true, _) => (a, b),
        _ => (b, c),
    };
    Some(delta(lo, hi, lo[2].max(hi[2])))
}

impl<'a> Surface<'a> {
    pub(super) fn new(size: [u32; 2], pixels: &'a [Pixel]) -> Option<Self> {
        if size.contains(&0) || pixels.is_empty() {
            return None;
        }
        let mut focal = [0.; 2];
        for i in 0..2 {
            let span = pixels.last()?[i] - pixels[0][i];
            if !(span > 0. && span.is_normal()) || size[i] < 2 {
                return None;
            }
            focal[i] = (size[i] - 1) as f32 / span;
            if !focal[i].is_normal() {
                return None;
            }
        }
        Some(Self { pixels, size, focal })
    }
    #[inline]
    fn get(&self, x: u32, y: u32) -> Pixel {
        if x >= self.size[0] || y >= self.size[1] {
            [0.; 4]
        } else {
            self.pixels[y as usize * self.size[0] as usize + x as usize]
        }
    }
    fn normal(&self, x: u32, y: u32, p: Pixel) -> Option<Direction> {
        let [a, b, c] = tangent(self.get(x.wrapping_sub(1), y), p, self.get(x + 1, y))?;
        let [d, e, f] = tangent(self.get(x, y.wrapping_sub(1)), p, self.get(x, y + 1))?;
        let n = [c * e - b * f, a * f - c * d, b * d - a * e];
        let length2 = dot(n, n);
        if length2 < 1e-34 {
            return None;
        }
        let facing = dot(n, [p[0], p[1], 1.]);
        let sign = if facing <= 0. { 1. } else { -1. };
        Some(n.map(|v| sign * v / length2.sqrt()))
    }

    fn integral<E>(
        &self,
        [x, y]: [u32; 2],
        p: Pixel,
        g: Settings,
        table: &[[f32; 2]],
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<f32, E> {
        if !g.radius.is_normal() {
            return Ok(0.);
        }
        let ratio = g.radius / p[2];
        let [sx, sy] = self.focal.map(|f| f * ratio);
        if !sx.is_finite() || !sy.is_finite() || sx.max(sy) < 0.5 {
            return Ok(0.);
        }
        let Some(n) = self.normal(x, y, p) else {
            return Ok(0.);
        };
        let (disk, phases) = table.split_at(g.samples as usize);
        let [c, s] = phases[((x & 3) + 4 * (y & 3)) as usize];
        let mut sum = 0.;
        let [w, h] = self.size;
        for block in disk.chunks(512) {
            checkpoint()?;
            for &[u, v] in block {
                let dx = ((u * c - v * s) * sx + 0.5).floor();
                let dy = ((u * s + v * c) * sy + 0.5).floor();
                if (dx == 0. && dy == 0.)
                    || dx < -(x as f32)
                    || dy < -(y as f32)
                    || dx >= (w - x) as f32
                    || dy >= (h - y) as f32
                {
                    continue;
                }
                let q = self.get(
                    x.wrapping_add_signed(dx as i32),
                    y.wrapping_add_signed(dy as i32),
                );
                if !valid(q) || (q[2] - p[2]).abs() >= g.radius {
                    continue;
                }
                let d = delta(p, q, g.radius);
                let l2 = dot(d, d);
                if !(1e-24..1.).contains(&l2) {
                    continue;
                }
                // A small angular dead band suppresses depth quantization on planar surfaces.
                let angular = (dot(n, d) / l2.sqrt() - 0.001).clamp(0., 1.);
                sum += angular * (1. - l2);
            }
        }
        Ok(sum / g.samples as f32)
    }
    pub(super) fn shade<E>(
        &self,
        at: [u32; 2],
        pixel: &mut Pixel,
        g: Settings,
        table: &[[f32; 2]],
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        let p = self.get(at[0], at[1]);
        if !valid(p) {
            if !g.camera.composite {
                *pixel = [0.; 4];
            }
            return Ok(());
        }
        let occlusion = self.integral(at, p, g, table, checkpoint)?;
        let visibility = (1. - occlusion).clamp(0., 1.).powf(1. / g.gamma);
        let shadow = (1. - visibility) * (1. - g.lift);
        if !g.camera.composite {
            *pixel = [1.; 4];
        }
        for (color, strength) in pixel.iter_mut().zip(g.tint) {
            *color *= 1. - shadow * strength;
        }
        Ok(())
    }
}
