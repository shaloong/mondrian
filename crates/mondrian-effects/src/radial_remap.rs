//! Shared lattice and bounded source snapshot for circle-preserving remaps.
use crate::coverage::straight_rgba_from_premultiplied;

#[derive(Clone, Copy)]
pub(crate) struct Projection {
    pub centre: [f64; 2],
    pub radii: [f64; 2],
}

impl Projection {
    pub(crate) fn snapshot_bytes(self, width: u32, height: u32) -> usize {
        if self.radii.contains(&0.) {
            return 0;
        }
        self.span(0, width as usize)
            .len()
            .saturating_mul(self.span(1, height as usize).len())
            .saturating_mul(std::mem::size_of::<[f32; 4]>())
    }

    fn span(&self, axis: usize, len: usize) -> std::ops::Range<usize> {
        let c = self.centre[axis];
        let r = self.radii[axis];
        // Include the bracketing pixels needed by bilinear interpolation.
        let first = (c - r).floor() as usize;
        let end = ((c + r).ceil() + 1.) as usize;
        first.min(len)..end.min(len)
    }

    pub fn new(
        point: [f32; 2],
        radius: f64,
        reference: Option<[u32; 2]>,
        size: [usize; 2],
    ) -> Self {
        let mut centre = point.map(f64::from);
        let mut radii = [radius; 2];
        if let Some(grid) = reference {
            for axis in 0..2 {
                let scale = size[axis] as f64 / f64::from(grid[axis]);
                centre[axis] = (centre[axis] + 0.5) * scale - 0.5;
                radii[axis] *= scale;
            }
        }
        Self { centre, radii }
    }
}

struct Snapshot {
    width: usize,
    height: usize,
    pixels: Vec<[f32; 4]>,
}

impl Snapshot {
    fn coordinate(p: usize, delta: f64, len: usize) -> (usize, usize, f32) {
        let end = len - 1;
        let base = p.saturating_add_signed(delta as isize).min(end);
        let q = if delta < 0. {
            base.saturating_sub(1)
        } else {
            (base + 1).min(end)
        };
        (base, q, delta.abs().fract() as f32)
    }

    fn sample(&self, x: usize, y: usize, delta: [f64; 2]) -> [f32; 4] {
        let (left, right, fx) = Self::coordinate(x, delta[0], self.width);
        let (top, bottom, fy) = Self::coordinate(y, delta[1], self.height);
        let [a, b, c, d] = [
            top * self.width + left,
            top * self.width + right,
            bottom * self.width + left,
            bottom * self.width + right,
        ]
        .map(|i| self.pixels[i]);
        straight_rgba_from_premultiplied(std::array::from_fn(|i| {
            let upper = (1. - fx) * a[i] + fx * b[i];
            let lower = (1. - fx) * c[i] + fx * d[i];
            (1. - fy) * upper + fy * lower
        }))
    }
}

/// Both the input and output footprints must remain inside the projected
/// ellipse. The snapshot includes its bracketing taps for bilinear sampling.
pub(crate) fn apply<E, A: Copy>(
    working: &mut [[f32; 4]],
    width: usize,
    height: usize,
    geometry: Projection,
    axis: impl Fn(usize, usize) -> A + Sync,
    displacement: impl Fn(A, A) -> Option<[f64; 2]> + Sync,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    let Some(pixel_count) = width.checked_mul(height) else {
        return Ok(false);
    };
    if pixel_count == 0 || working.len() < pixel_count || width == 0 || height == 0 {
        return Ok(false);
    }
    if geometry.radii.contains(&0.) {
        return Ok(true);
    }

    checkpoint()?;
    let columns = geometry.span(0, width);
    let rows = geometry.span(1, height);
    if columns.is_empty() || rows.is_empty() {
        return Ok(true);
    }

    let mut source = Snapshot {
        width: columns.len(),
        height: rows.len(),
        pixels: Vec::new(),
    };
    if source.pixels.try_reserve_exact(source.width * source.height).is_err() {
        return Ok(false);
    }
    let frame = &mut working[rows.start * width..rows.end * width];
    let band_height = (8192 / source.width).max(1).min(source.height);
    for (j, row) in frame.chunks_exact(width).enumerate() {
        if j % band_height == 0 {
            checkpoint()?;
        }
        source.pixels.extend(row[columns.clone()].iter().map(|&[r, g, b, a]| {
            let a = a.clamp(0., 1.);
            [r * a, g * a, b * a, a]
        }));
    }
    checkpoint()?;
    crate::parallel::render_strides_controlled(
        frame,
        width * band_height,
        crate::parallel::worker_count(source.height),
        |first, band| {
            // Reuse horizontal coefficients across rows in the same band
            // without allocating an entire scanline for each worker.
            const TILE: usize = 64;
            for start in (0..columns.len()).step_by(TILE) {
                let count = (columns.len() - start).min(TILE);
                let mut horizontal = [axis(0, columns.start + start); TILE];
                for (i, element) in horizontal[1..count].iter_mut().enumerate() {
                    *element = axis(0, columns.start + start + 1 + i);
                }
                for (i, row) in band.chunks_exact_mut(width).enumerate() {
                    let y = first / width + i;
                    let v = axis(1, rows.start + y);
                    let origin = columns.start + start;
                    for (j, (dst, &u)) in
                        row[origin..origin + count].iter_mut().zip(&horizontal).enumerate()
                    {
                        if let Some(delta) = displacement(u, v) {
                            *dst = source.sample(start + j, y, delta);
                        }
                    }
                }
            }
            Ok::<(), std::convert::Infallible>(())
        },
        |never| match never {},
        &mut *checkpoint,
    )?;
    checkpoint()?;
    Ok(true)
}
