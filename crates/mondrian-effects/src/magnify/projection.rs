//! Separable inverse projection and lens boundaries for both execution paths.
use super::{MagnifyError, MagnifyGrade, MagnifyShape};

impl MagnifyGrade {
    pub(crate) fn with_reference_grid(mut self, grid: [u32; 2]) -> Result<Self, MagnifyError> {
        if grid.contains(&0) {
            return Err(MagnifyError::Range("reference grid"));
        }
        self.reference_grid = Some(grid);
        Ok(self)
    }

    pub(crate) fn reference_grid(self) -> Option<[u32; 2]> {
        self.reference_grid
    }

    pub(crate) fn projected_centre(self, width: u32, height: u32) -> [f64; 2] {
        let mut c = self.centre.map(f64::from);
        if let Some(grid) = self.reference_grid {
            for i in 0..2 {
                c[i] = (c[i] + 0.5) * f64::from([width, height][i]) / f64::from(grid[i]) - 0.5;
            }
        }
        c
    }

    /// One eight-word header and one eight-word record per column or row.
    pub fn gpu_upload_bytes(width: u32, height: u32) -> u64 {
        32 * (1 + u64::from(width) + u64::from(height))
    }

    /// Fold the linear basis of all subpixel samples into at most three
    /// consecutive texels per axis. Each row also carries its exact open
    /// interval of covered pixel centres for a circular lens.
    pub fn projection_packet(self, width: u32, height: u32) -> Option<Vec<[u32; 8]>> {
        if width == 0 || height == 0 {
            return None;
        }
        let mut packet = Vec::new();
        packet
            .try_reserve_exact(usize::try_from(Self::gpu_upload_bytes(width, height) / 32).ok()?)
            .ok()?;
        let [cx, cy] = self.projected_centre(width, height);
        let grid = self.reference_grid.unwrap_or([width, height]);
        let sx = f64::from(grid[0]) / f64::from(width);
        let sy = f64::from(grid[1]) / f64::from(height);
        let radius = f64::from(self.radius_pixels());
        let alpha = if self.is_identity() {
            0.
        } else {
            self.opacity_fraction
        };
        packet.push([
            u32::from(self.shape == MagnifyShape::Square),
            crate::glow::blend_mode_index(self.blend_mode),
            self.radius_pixels().to_bits(),
            self.feather_pixels.to_bits(),
            alpha.to_bits(),
            (sx as f32).to_bits(),
            (sy as f32).to_bits(),
            (cy.clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32).to_bits(),
        ]);
        for (axis, (len, centre, step)) in
            [(width, cx, sx), (height, cy, sy)].into_iter().enumerate()
        {
            for i in 0..len {
                let delta = (f64::from(i) - centre).abs() * step;
                let mut row = self.weights(i, len, centre);
                if self.shape == MagnifyShape::Square {
                    row[4] = ((radius - delta).max(0.) as f32).to_bits();
                } else if axis == 0 {
                    row[4] = (delta.min(radius) as f32).to_bits();
                } else if delta < radius {
                    // Factor r²−y² before the square root for grazing rows.
                    let span = ((radius - delta) * (radius + delta)).sqrt() / sx;
                    let left = cx - span;
                    let right = cx + span;
                    let first = (left.floor() + 1.).clamp(0., f64::from(width));
                    let end = right.ceil().clamp(0., f64::from(width));
                    if first < end {
                        row[4] = first as u32;
                        row[5] = end as u32;
                        // Subtract in f64 now; preserve the small fractional distances
                        // to the two rim intersections across the device boundary.
                        row[6] = (((first - left) * sx) as f32).to_bits();
                        row[7] = (((right - (end - 1.)) * sx) as f32).to_bits();
                    }
                }
                packet.push(row);
            }
        }
        Some(packet)
    }

    fn weights(self, i: u32, len: u32, centre: f64) -> [u32; 8] {
        let mut record = [0; 8];
        let mut weights = [0_f64; 3];
        let density = self.scaling.factor() as usize;
        let n = density as f64;
        for j in 0..density {
            let offset = (j as f64 + 0.5) / n - 0.5;
            let p = f64::from(i) + offset;
            let m = f64::from(self.magnification);
            // Remain stable even for distant centres at unit magnification.
            let sample = ((p + centre * (m - 1.)) / m).clamp(0., f64::from(len - 1));
            let base = sample.floor() as u32;
            if j == 0 {
                record[0] = base;
            }
            let k = (base - record[0]) as usize;
            let fraction = sample.fract();
            weights[k] += (1. - fraction) / n;
            weights[k + 1] += fraction / n;
        }
        for (out, w) in record[1..4].iter_mut().zip(weights) {
            *out = (w as f32).to_bits();
        }
        record
    }
}

/// The caller has already clipped circular rows to [first,end).
pub(super) fn opacity(
    header: &[u32; 8],
    column: &[u32; 8],
    row: &[u32; 8],
    x: usize,
    y: usize,
) -> f32 {
    let f = f32::from_bits;
    let feather = f(header[3]);
    let opacity = f(header[4]);
    let inset = if header[0] != 0 {
        f(column[4]).min(f(row[4]))
    } else {
        if feather == 0. {
            return opacity;
        }
        let sx = f(header[5]);
        let left = (x - row[4] as usize) as f32 * sx + f(row[6]);
        let right = (row[5] as usize - 1 - x) as f32 * sx + f(row[7]);
        let dx = f(column[4]);
        let dy = (y as f32 - f(header[7])) * f(header[6]);
        // (r-d)(r+d) = (x-L)(R-x). This avoids cancellation at a narrow rim.
        left * right / (f(header[2]) + (dx * dx + dy * dy).sqrt())
    };
    if inset <= 0. {
        return 0.;
    }
    if inset >= feather {
        return opacity;
    }
    let t = inset / feather;
    opacity * (t * t * (3. - 2. * t))
}
