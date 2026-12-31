//! Separable sliding windows on the selected coverage, never on an ID.
//! Replay an outgoing horizontal line instead of retaining an image or a
//! radius-dependent ring. Scratch is bounded by one row of the requested tile.
use super::EffectRasterRegion;

#[derive(Default, Clone, Copy)]
struct Window {
    sum: f64,
    positive: u32,
    before: f32,
}

pub(super) const fn scratch_bytes(width: u32) -> u64 {
    width as u64 * size_of::<Window>() as u64
}

impl Window {
    fn add(&mut self, value: f32) {
        self.sum += f64::from(value);
        self.positive += u32::from(value > 0.);
    }

    fn remove(&mut self, value: f32) {
        self.sum -= f64::from(value);
        self.positive -= u32::from(value > 0.);
        // A tiny residue must never create coverage over an empty interval.
        if self.positive == 0 {
            self.sum = 0.;
        }
        self.before = value;
    }

    fn average(self, after: f32, fraction: f64, mass: f64) -> f32 {
        let outer = f64::from(self.before) + f64::from(after);
        ((self.sum + fraction * outer) / mass).clamp(0., 1.) as f32
    }
}

#[derive(Clone, Copy)]
struct Axis {
    size: u32,
    start: u32,
    count: u32,
    radius: u32,
    fraction: f64,
}

impl Axis {
    fn initial(self) -> std::ops::Range<u32> {
        self.start.saturating_sub(self.radius)
            ..self.start.saturating_add(self.radius + 1).min(self.size)
    }

    fn after(self, i: u32) -> Option<u32> {
        let x = i.saturating_add(self.radius + 1);
        (x < self.size).then_some(x)
    }

    fn mass(self, i: u32) -> f64 {
        let left = i;
        let right = self.size - 1 - i;
        let whole = left.min(self.radius) + right.min(self.radius) + 1;
        let extra = u32::from(left > self.radius) + u32::from(right > self.radius);
        f64::from(whole) + self.fraction * f64::from(extra)
    }

    fn horizontal<E>(
        self,
        sample: impl Fn(u32) -> f32,
        mut visit: impl FnMut(usize, f32),
        check: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        check()?;
        let mut line = Window::default();
        for x in self.initial() {
            if x.is_multiple_of(4096) {
                check()?;
            }
            line.add(sample(x));
        }
        if let Some(x) = self.start.checked_sub(self.radius + 1) {
            line.before = sample(x);
        }
        for dx in 0..self.count {
            if dx != 0 && dx.is_multiple_of(2048) {
                check()?;
            }
            let x = self.start + dx;
            let after = self.after(x).map_or(0., &sample);
            visit(
                dx as usize,
                line.average(after, self.fraction, self.mass(x)),
            );
            if let Some(old) = x.checked_sub(self.radius) {
                line.remove(sample(old));
            }
            line.add(after);
        }
        Ok(())
    }
}

pub(super) fn feather<E>(
    primary: &mut [[f32; 4]],
    region: EffectRasterRegion,
    width: f32,
    sample: impl Fn(u32, u32) -> Option<f32>,
    check: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    let axis = |size, start, count| Axis {
        size,
        start,
        count,
        radius: width as u32,
        fraction: f64::from(width.fract()),
    };
    let horizontal = axis(region.frame_width(), region.x() as u32, region.width());
    let vertical = axis(region.frame_height(), region.y() as u32, region.height());
    let mut sums = Vec::new();
    if sums.try_reserve_exact(region.row_width()).is_err() {
        return Ok(false);
    }
    sums.resize(region.row_width(), Window::default());
    let sample = &sample;
    let line = |y| move |x| sample(x, y).unwrap_or(0.);
    for y in vertical.initial() {
        horizontal.horizontal(line(y), |i, v| sums[i].add(v), check)?;
    }
    if let Some(y) = vertical.start.checked_sub(vertical.radius + 1) {
        horizontal.horizontal(line(y), |i, v| sums[i].before = v, check)?;
    }
    for (dy, row) in primary.chunks_mut(region.row_width()).enumerate() {
        let y = vertical.start + dy as u32;
        let mass = vertical.mass(y);
        let mut write = |i: usize, after| {
            let window = &mut sums[i];
            let coverage = if sample(horizontal.start + i as u32, y).is_some() {
                window.average(after, vertical.fraction, mass)
            } else {
                0.
            };
            row[i][3] = row[i][3].clamp(0., 1.) * coverage;
            window.add(after);
        };
        if let Some(next) = vertical.after(y) {
            horizontal.horizontal(line(next), write, check)?;
        } else {
            for i in 0..region.row_width() {
                if i.is_multiple_of(4096) {
                    check()?;
                }
                write(i, 0.);
            }
        }
        if let Some(old) = y.checked_sub(vertical.radius) {
            horizontal.horizontal(line(old), |i, v| sums[i].remove(v), check)?;
        }
    }
    Ok(true)
}
