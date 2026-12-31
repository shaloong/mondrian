//! Coverage-aware analysis grids and feature measurements shared across motion models.
use super::{PointTrackingFrame, TrackingError};

pub(super) fn check(canceled: &mut impl FnMut() -> bool) -> Result<(), TrackingError> {
    if canceled() {
        Err(TrackingError::Canceled)
    } else {
        Ok(())
    }
}

/// Exact box integration of the complete field of view. A partly
/// transparent cell has only its covered samples in the color numerator.
pub(super) fn downsample(
    frame: PointTrackingFrame,
    detailed: bool,
    cancel: &mut impl FnMut() -> bool,
) -> Result<PointTrackingFrame, TrackingError> {
    check(cancel)?;
    let (width, height) = (frame.width(), frame.height());
    let max_edge = if detailed { 512 } else { 320 };
    let long = width.max(height);
    if long <= max_edge {
        return Ok(frame);
    }
    let reduce = |n: u32| ((n * max_edge + long / 2) / long).max(16);
    let (w, h) = (reduce(width), reduce(height));
    let mut data = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        check(cancel)?;
        let (top, bottom) = (y * height, (y + 1) * height);
        for x in 0..w {
            let (left, right) = (x * width, (x + 1) * width);
            let mut sum = [0.; 3];
            let mut mass = 0.;
            for j in top / h..bottom.div_ceil(h) {
                let dy = bottom.min((j + 1) * h) - top.max(j * h);
                for i in left / w..right.div_ceil(w) {
                    let p = frame.pixels()[(j * width + i) as usize];
                    if p[3] <= 0. {
                        continue;
                    }
                    let dx = right.min((i + 1) * w) - left.max(i * w);
                    let a = f64::from(dx * dy) * f64::from(p[3].min(1.));
                    mass += a;
                    for (v, c) in sum.iter_mut().zip(p) {
                        *v += a * f64::from(c);
                    }
                }
            }
            if mass < 0.5 * f64::from(width * height) {
                data.extend([0.; 4]);
            } else {
                data.extend(sum.map(|v| (v / mass) as f32));
                data.push((mass / f64::from(width * height)) as f32);
            }
        }
    }
    Ok(
        PointTrackingFrame::from_rgba_f32_controlled(w, h, &data, cancel)?
            .with_working_space(frame.working_space()),
    )
}

fn luma(p: [f32; 4], coeff: [f32; 3]) -> f64 {
    f64::from(p[0]) * f64::from(coeff[0])
        + f64::from(p[1]) * f64::from(coeff[1])
        + f64::from(p[2]) * f64::from(coeff[2])
}

// Use the smaller eigenvalue of the gradient tensor. A long straight
// edge alone cannot constrain motion along the edge.
pub(super) fn corner(frame: &PointTrackingFrame, i: usize, coeff: [f32; 3]) -> f64 {
    let stride = frame.width() as usize;
    let read = |j| luma(frame.pixels()[j], coeff);
    let (mut xx, mut xy, mut yy) = (0., 0., 0.);
    for row in [i - stride, i, i + stride] {
        for k in row - 1..=row + 1 {
            if [k - 1, k + 1, k - stride, k + stride]
                .iter()
                .any(|&j| frame.pixels()[j][3] <= 0.)
            {
                return 0.;
            }
            let x = read(k + 1) - read(k - 1);
            let y = read(k + stride) - read(k - stride);
            xx += x * x;
            xy += x * y;
            yy += y * y;
        }
    }
    0.5 * (xx + yy - (xx - yy).hypot(2. * xy))
}

// A large distribution change is a cut cue, not a motion estimate.
// Require independently failed correspondence evidence as well.
pub(super) fn appearance_change(a: &PointTrackingFrame, b: &PointTrackingFrame) -> bool {
    let coeff = a.working_space().luminance_coefficients();
    let bin = |p: [f32; 4]| {
        if p[3] <= 0. {
            0
        } else {
            1 + (luma(p, coeff).asinh() * 12. + 4.).clamp(0., 30.) as usize
        }
    };
    let mut counts = [0i32; 32];
    let mut n = 0;
    let stride = a.pixels().len().div_ceil(2048);
    for (&first, &second) in a.pixels().iter().zip(b.pixels()).step_by(stride) {
        counts[bin(first)] += 1;
        counts[bin(second)] -= 1;
        n += 1;
    }
    counts.into_iter().map(i32::abs).sum::<i32>() * 10 > 13 * n
}
