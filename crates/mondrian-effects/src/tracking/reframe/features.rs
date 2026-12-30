//! Area-weighted analysis proxy and region extraction. A component stores
//! its own bounds and appearance, so two disjoint subjects cannot be averaged
//! into a fictitious point in the gap between them.
use super::{
    check,
    follow::{Candidate, Row},
    PointTrackingFrame, TrackingError,
};
use glam::{Vec2, Vec4};

const LONG_EDGE: usize = 160;
const MAX_REGIONS: usize = 16;
pub(super) const NONE: u8 = u8::MAX;

pub(super) struct Image {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<Vec4>,
    pub histogram: [f32; 40],
    pub region: Vec<u8>,
    pub proxy: PointTrackingFrame,
}

impl Image {
    pub fn size(&self) -> Vec2 {
        Vec2::new(self.width as f32, self.height as f32)
    }
    pub fn index(&self, position: Vec2) -> usize {
        let p = (position * self.size()).floor().max(Vec2::ZERO).min(self.size() - Vec2::ONE);
        p.y as usize * self.width + p.x as usize
    }
}

/// Accumulate covered *linear* color. Compress only the reduced mean to
/// preserve dark contrast without letting isolated highlights dominate.
fn reduce(
    frame: &PointTrackingFrame,
    w: usize,
    h: usize,
    canceled: &mut impl FnMut() -> bool,
) -> Result<Vec<Vec4>, TrackingError> {
    let (width, height) = (frame.width() as usize, frame.height() as usize);
    let [kr, kg, kb] = frame.working_space().luminance_coefficients();
    let mut pixels = Vec::with_capacity(w * h);
    let mut sums = vec![Vec4::ZERO; w];
    let range = Vec4::splat(1e20);
    for y in 0..h {
        sums.fill(Vec4::ZERO);
        let top = y * height / h;
        let bottom = (y + 1) * height / h;
        for row in top..bottom {
            check(canceled)?;
            let line = &frame.pixels()[row * width..(row + 1) * width];
            for (x, total) in sums.iter_mut().enumerate() {
                let mut sum = Vec4::ZERO;
                for pixel in &line[x * width / w..(x + 1) * width / w] {
                    let a = pixel[3].clamp(0., 1.);
                    if a > 0. {
                        let [r, g, b, _] = *pixel;
                        sum += Vec4::new(r, g, b, 1.).clamp(-range, range) * a;
                    }
                }
                *total += sum;
            }
        }
        for (x, &sum) in sums.iter().enumerate() {
            if sum.w <= 0. {
                pixels.push(Vec4::ZERO);
                continue;
            }
            let area = ((x + 1) * width / w - x * width / w) * (bottom - top);
            let a = (sum.w / area as f32).clamp(0., 1.).sqrt();
            let [r, g, b, _] = (sum / sum.w).to_array();
            let luma = (kr * r + kg * g) + kb * b;
            let compress = |x: f32| (2. * x).asinh() * 0.5;
            pixels.push(Vec4::new(compress(luma), compress(r - luma), compress(b - luma), 1.) * a);
        }
    }
    Ok(pixels)
}

/// Two-bin splatting avoids a false cut when a smooth ramp crosses a bin.
fn histogram(pixels: &[Vec4]) -> [f32; 40] {
    let mut bins = [0.; 40];
    let mut vote = |start: usize, count: usize, value: f32| {
        let x = value.clamp(0., 1.) * (count - 1) as f32;
        let bin = x as usize;
        let frac = x - bin as f32;
        bins[start + bin] += 1. - frac;
        if bin + 1 < count {
            bins[start + bin + 1] += frac
        }
    };
    for &p in pixels {
        vote(0, 16, (p.x + 0.25) / 1.5);
        vote(16, 8, 0.5 + p.y * 0.65);
        vote(24, 8, 0.5 + p.z * 0.65);
        vote(32, 8, p.w);
    }
    bins.map(|v| v / pixels.len() as f32)
}

struct Sums {
    rows: Vec<Vec4>,
    stride: usize,
    height: usize,
}

impl Sums {
    fn new(values: &[Vec4], width: usize, height: usize) -> Self {
        let stride = width + 1;
        let mut rows = vec![Vec4::ZERO; stride * (height + 1)];
        for y in 0..height {
            let mut line = Vec4::ZERO;
            for x in 0..width {
                line += values[y * width + x];
                let offset = (y + 1) * stride + x + 1;
                rows[offset] = rows[offset - stride] + line;
            }
        }
        Self { rows, stride, height }
    }
    fn mean(&self, x: usize, y: usize, r: usize) -> Vec4 {
        let l = x.saturating_sub(r);
        let t = y.saturating_sub(r);
        let b = (y + r + 1).min(self.height);
        let right = (x + r + 1).min(self.stride - 1);
        let at = |x: usize, y: usize| self.rows[y * self.stride + x];
        ((at(right, b) - at(l, b)) - (at(right, t) - at(l, t))) / ((right - l) * (b - t)) as f32
    }
    fn background(&self) -> Vec4 {
        let (w, h) = (self.stride - 2, self.height - 1);
        let positions = [
            (0, 0),
            (w / 2, 0),
            (w, 0),
            (0, h / 2),
            (w, h / 2),
            (0, h),
            (w / 2, h),
            (w, h),
        ];
        let mut samples = positions.map(|(x, y)| self.mean(x, y, 3).to_array());
        // Channel medians tolerate a subject entering from any single edge.
        Vec4::from_array(std::array::from_fn(|i| {
            samples.sort_unstable_by(|a, b| a[i].total_cmp(&b[i]));
            (samples[3][i] + samples[4][i]) * 0.5
        }))
    }
}

fn evidence(
    pixels: &[Vec4],
    w: usize,
    h: usize,
    canceled: &mut impl FnMut() -> bool,
) -> Result<Vec<f32>, TrackingError> {
    let sums = Sums::new(pixels, w, h);
    let background = sums.background();
    let mut scores = Vec::with_capacity(pixels.len());
    let radius = (w.min(h) / 6).clamp(4, 18);
    for y in 0..h {
        check(canceled)?;
        for x in 0..w {
            let p = pixels[y * w + x];
            let center = sums.mean(x, y, 1);
            let near = sums.mean(x, y, 3);
            let far = sums.mean(x, y, radius);
            let contrast = |a: Vec4, b: Vec4| a.distance(b);
            let delta = contrast(center, background);
            let boundary = contrast(center, near);
            let context = contrast(near, far);
            let details = contrast(center, p);
            let score = delta * 0.65 + boundary * 0.5 + context * 0.48 + details * 0.4;
            scores.push(p.w * score);
        }
    }
    Ok(scores)
}

fn regions(
    image: &mut Image,
    scores: &[f32],
    canceled: &mut impl FnMut() -> bool,
) -> Result<Row, TrackingError> {
    let peak = scores.iter().copied().fold(0., f32::max);
    if peak < 0.012 {
        return Ok(Row::default());
    }
    let mean = scores.iter().sum::<f32>() / scores.len() as f32;
    let threshold = (mean + (peak - mean) * 0.19).max(0.009);
    let (w, h) = (image.width, image.height);
    let mut labels = vec![usize::MAX; scores.len()];
    let mut stack = Vec::new();
    let mut components = Vec::new();
    let mut count = 0;
    for start in 0..scores.len() {
        if start % w == 0 {
            check(canceled)?
        }
        if scores[start] < threshold || labels[start] != usize::MAX {
            continue;
        }
        let id = count;
        count += 1;
        labels[start] = id;
        stack.push(start);
        let mut lo = image.size();
        let mut hi = Vec2::ZERO;
        let mut appearance = Vec4::ZERO;
        let mut area = 0;
        let mut energy = 0.;
        while let Some(i) = stack.pop() {
            area += 1;
            if area % 256 == 0 {
                check(canceled)?
            }
            let x = i % w;
            let y = i / w;
            let corner = Vec2::new(x as f32, y as f32);
            lo = lo.min(corner);
            hi = hi.max(corner + Vec2::ONE);
            appearance += image.pixels[i];
            energy += scores[i];
            for j in y.saturating_sub(1)..=(y + 1).min(h - 1) {
                for k in x.saturating_sub(1)..=(x + 1).min(w - 1) {
                    let n = j * w + k;
                    if labels[n] == usize::MAX && scores[n] >= threshold {
                        labels[n] = id;
                        stack.push(n);
                    }
                }
            }
        }
        if area < 4 {
            continue;
        }
        let center = (lo + hi) * 0.5 / image.size();
        let extent = (hi - lo) / image.size();
        let density = area as f32 / scores.len() as f32;
        let signal = energy / area as f32;
        let prominence = (signal / (signal + 0.12)) * (density / (density + 0.022)).sqrt();
        let interior = 1. - 0.25 * (center - Vec2::splat(0.5)).length();
        components.push((
            id,
            Candidate::new(
                center,
                extent,
                appearance / area as f32,
                prominence * interior,
                area,
            ),
        ));
    }
    components
        .sort_unstable_by(|a, b| b.1.prominence.total_cmp(&a.1.prominence).then(a.0.cmp(&b.0)));
    components.truncate(MAX_REGIONS);
    let mut remap = vec![NONE; count];
    let mut row = Row::default();
    for (id, candidate) in components {
        remap[id] = row.candidates.len() as u8;
        row.candidates.push(candidate);
    }
    for (slot, id) in image.region.iter_mut().zip(labels) {
        if id != usize::MAX {
            *slot = remap[id]
        }
    }
    Ok(row)
}

pub(super) fn extract(
    frame: PointTrackingFrame,
    canceled: &mut impl FnMut() -> bool,
) -> Result<(Image, Row), TrackingError> {
    let (width, height) = (frame.width() as usize, frame.height() as usize);
    let long = width.max(height);
    let dim = |n: usize| ((n * LONG_EDGE.min(long) + long / 2) / long).max(16);
    let (w, h) = (dim(width), dim(height));
    let pixels = reduce(&frame, w, h, canceled)?;
    drop(frame);
    let histogram = histogram(&pixels);
    let scores = evidence(&pixels, w, h, canceled)?;
    let proxy = PointTrackingFrame::from_rgba_f32_controlled(
        w as u32,
        h as u32,
        &pixels.iter().flat_map(|p| p.to_array()).collect::<Vec<_>>(),
        &mut *canceled,
    )?;
    let mut image = Image {
        width: w,
        height: h,
        pixels,
        histogram,
        region: vec![NONE; w * h],
        proxy,
    };
    let row = regions(&mut image, &scores, canceled)?;
    Ok((image, row))
}
