//! Sobel relief in a scalar luminance plane or three independent colour channels.
//! Keep authored gains separate until packing so each projection preserves
//! its original f32 evaluation order, including high-contrast HDR output.

#[derive(Clone, Copy)]
pub(crate) struct Relief<const N: usize> {
    direction: f32,
    relief: f32,
    contrast_percent: f32,
    blend: f32,
}

impl<const N: usize> Relief<N> {
    pub(crate) fn new(direction: f32, relief: f32, contrast_percent: f32, blend: f32) -> Self {
        const {
            assert!(N == 1 || N == 3);
        }
        Self { direction, relief, contrast_percent, blend }
    }

    pub(crate) fn is_identity(self) -> bool {
        self.blend >= 1. - 1e-6
    }

    fn needs_snapshot(self) -> bool {
        !self.is_identity() && self.relief != 0. && self.contrast_percent != 0.
    }

    pub(crate) fn scratch_bytes(self, width: u32, height: u32) -> usize {
        if !self.needs_snapshot() {
            return 0;
        }
        (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(std::mem::size_of::<[f32; N]>())
    }

    pub(crate) fn folded_controls(self) -> [f32; 4] {
        let radians = self.direction.to_radians();
        [
            radians.cos(),
            radians.sin(),
            self.relief * 0.25 * self.contrast_percent / 100.,
            self.blend,
        ]
    }

    fn projection(self) -> ([f32; 4], f32) {
        let [cosine, sine, folded, blend] = self.folded_controls();
        // Monochrome historically multiplies by height before contrast. Colour
        // first folds both into one coefficient, then scales each derivative.
        let (scale, gain) = if N == 1 {
            (self.relief, 0.25 * (self.contrast_percent / 100.))
        } else {
            (folded, 1.)
        };
        let mix = if self.is_identity() { 1. } else { blend };
        ([cosine, sine, scale, mix], gain)
    }

    pub(crate) fn uniforms(self, [r, g, b]: [f32; 3]) -> [[f32; 4]; 2] {
        let (projection, gain) = self.projection();
        [projection, [r, g, b, gain]]
    }

    pub(crate) fn render<E>(
        self,
        pixels: &mut [[f32; 4]],
        width: usize,
        height: usize,
        sample: impl Fn(&[f32; 4]) -> [f32; N],
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<bool, E> {
        let Some(count) = width.checked_mul(height) else {
            return Ok(false);
        };
        if count == 0 || pixels.len() < count {
            return Ok(false);
        }
        if self.is_identity() {
            return Ok(true);
        }
        let frame = &mut pixels[..count];
        if !self.needs_snapshot() {
            for chunk in frame.chunks_mut(4096) {
                checkpoint()?;
                for pixel in chunk {
                    shade(pixel, [0.5; N], self.blend);
                }
            }
            checkpoint()?;
            return Ok(true);
        }
        // Convert once instead of repeating the projection for all eight taps.
        // The caller's frame stays straight, including during cancellation.
        let mut source = Vec::new();
        if source.try_reserve_exact(count).is_err() {
            return Ok(false);
        }
        for chunk in frame.chunks(4096) {
            checkpoint()?;
            source.extend(chunk.iter().map(&sample));
        }
        checkpoint()?;
        let ([cosine, sine, scale, blend], gain) = self.projection();
        // Always advance by at least one full row, including above 4K.
        let stride = width * (4096 / width).max(1).min(height);
        crate::parallel::render_strides_controlled(
            frame,
            stride,
            crate::parallel::worker_count(height),
            |start, band| {
                for (offset, row) in band.chunks_exact_mut(width).enumerate() {
                    let y = start / width + offset;
                    let [top, middle, bottom] = [y.saturating_sub(1), y, (y + 1).min(height - 1)]
                        .map(|j| &source[j * width..][..width]);
                    for (x, pixel) in row.iter_mut().enumerate() {
                        let left = x.saturating_sub(1);
                        let right = (x + 1).min(width - 1);
                        let values: [f32; N] = std::array::from_fn(|c| {
                            let tl = top[left][c];
                            let tr = top[right][c];
                            let bl = bottom[left][c];
                            let br = bottom[right][c];
                            let gx = (tr + 2. * middle[right][c] + br)
                                - (tl + 2. * middle[left][c] + bl);
                            let gy = (bl + 2. * bottom[x][c] + br) - (tl + 2. * top[x][c] + tr);
                            // Authored angles turn counter-clockwise, raster y grows down.
                            let derivative = gx * cosine - gy * sine;
                            0.5 + derivative * scale * gain
                        });
                        shade(pixel, values, blend);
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
}

#[inline]
fn shade<const N: usize>(pixel: &mut [f32; 4], values: [f32; N], blend: f32) {
    let alpha = pixel[3].clamp(0., 1.);
    if alpha <= 0. {
        *pixel = [0.; 4];
        return;
    }
    for (channel, original) in pixel[..3].iter_mut().enumerate() {
        let value = values[if N == 1 { 0 } else { channel }];
        *original = value * (1. - blend) + *original * blend;
    }
    pixel[3] = alpha;
}
