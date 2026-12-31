//! Separable inverse projection and lens boundaries for both execution paths.
use super::{MagnifyError, MagnifyGrade, MagnifyShape};
use crate::{EffectFrameExtent, EffectRasterBounds};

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

    /// Intersect the open silhouette with the projected support of the
    /// bilinear taps. The existing raster is always retained, even when
    /// the lens is wholly off screen. Resolve against the entering grid
    /// once, before adding margins, to avoid feeding growth back into zoom.
    pub(crate) fn checked_bounds(self, input: EffectRasterBounds) -> Option<EffectRasterBounds> {
        let extent = input.extent();
        if extent.is_empty() || self.raster_change().is_identity() {
            return Some(input);
        }
        let size = [extent.width(), extent.height()];
        let grid = self.reference_grid.unwrap_or(size);
        let centre = self.projected_centre(size[0], size[1]);
        let m = f64::from(self.magnification);
        let spread = 0.5 - 0.5 / f64::from(self.scaling.factor());
        let radius = f64::from(self.radius_pixels());
        let mut step = [0.; 2];
        let mut near = [0.; 2];
        let mut support = [[0.; 2]; 2];
        for axis in 0..2 {
            let len = f64::from(size[axis]);
            let c = centre[axis];
            step[axis] = f64::from(grid[axis]) / len;
            // At least one subpixel must land strictly inside (-1, len).
            // The old interior keeps its clamped boundary convention.
            let shift = c * (m - 1.);
            let first = (-m - shift - spread).floor() + 1.;
            let last = (len * m - shift + spread).ceil() - 1.;
            if first > last {
                return Some(input);
            }
            support[axis] = [first, last];
            let closest = c.round();
            near[axis] = (closest.clamp(first, last) - c)
                .abs()
                .min((closest.clamp(0., len - 1.) - c).abs())
                * step[axis];
        }
        let mut low = [0; 2];
        let mut high = [0; 2];
        for axis in 0..2 {
            let d = near[1 - axis];
            if d >= radius {
                return Some(input);
            }
            let half_span = match self.shape {
                MagnifyShape::Circle => ((radius - d) * (radius + d)).sqrt(),
                MagnifyShape::Square => radius,
            } / step[axis];
            let first = ((centre[axis] - half_span).floor() + 1.).max(support[axis][0]);
            let last = ((centre[axis] + half_span).ceil() - 1.).min(support[axis][1]);
            if first <= last {
                let margin = |n: f64| (n.max(0.) * f64::from(self.resize_layer)).ceil() as u32;
                low[axis] = margin(-first);
                high[axis] = margin(last + 1. - f64::from(size[axis]));
            }
        }
        input.checked_expand(low, high)
    }

    /// One eight-word header and one eight-word record per *output* column or row.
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
        let bounds = self.checked_bounds(EffectRasterBounds::from_extent(
            EffectFrameExtent::new(width, height),
        ))?;
        let [left, top] = bounds.origin().map(i32::unsigned_abs);
        let output = bounds.extent();
        let mut packet = Vec::new();
        packet
            .try_reserve_exact(
                usize::try_from(Self::gpu_upload_bytes(output.width(), output.height()) / 32)
                    .ok()?,
            )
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
            ((cy + f64::from(top)).clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32)
                .to_bits(),
        ]);
        for (axis, (len, out_len, pad, centre, step)) in [
            (width, output.width(), left, cx, sx),
            (height, output.height(), top, cy, sy),
        ]
        .into_iter()
        .enumerate()
        {
            for index in 0..out_len {
                let i = f64::from(index) - f64::from(pad);
                let delta = (i - centre).abs() * step;
                let mut row = self.weights(i, len, centre);
                if self.shape == MagnifyShape::Square {
                    row[4] = ((radius - delta).max(0.) as f32).to_bits();
                } else if axis == 0 {
                    row[4] = (delta.min(radius) as f32).to_bits();
                } else if delta < radius {
                    // Factor r²−y² before the square root for grazing rows.
                    let span = ((radius - delta) * (radius + delta)).sqrt() / sx;
                    let right = cx + span + f64::from(left);
                    let left = cx - span + f64::from(left);
                    let first = (left.floor() + 1.).clamp(0., f64::from(output.width()));
                    let end = right.ceil().clamp(0., f64::from(output.width()));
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
        // Columns only need edge.x. Reserve edge.yzw of column zero for
        // the output row-table offset and the placement of the input.
        packet[1][5..8].copy_from_slice(&[output.width(), left, top]);
        Some(packet)
    }

    fn weights(self, i: f64, len: u32, centre: f64) -> [u32; 8] {
        let mut record = [0; 8];
        let mut weights = [0_f64; 3];
        let density = self.scaling.factor() as usize;
        let n = density as f64;
        for j in 0..density {
            let offset = (j as f64 + 0.5) / n - 0.5;
            let p = i + offset;
            let m = f64::from(self.magnification);
            // Remain stable even for distant centres at unit magnification.
            let projected = (p + centre * (m - 1.)) / m;
            let sample = projected.clamp(0., f64::from(len - 1));
            // A new exterior pixel must not extrude the last input texel
            // indefinitely. Keep only the in-bounds linear basis functions.
            let coverage = if (0.0..f64::from(len)).contains(&i) {
                1.
            } else {
                (1. - (projected - sample).abs()).max(0.)
            };
            let base = sample.floor() as u32;
            if j == 0 {
                record[0] = base;
            }
            let k = (base - record[0]) as usize;
            let fraction = sample.fract();
            weights[k] += coverage * (1. - fraction) / n;
            weights[k + 1] += coverage * fraction / n;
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
