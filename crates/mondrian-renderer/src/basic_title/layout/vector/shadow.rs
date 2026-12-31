//! The caster is scanned at its projected offset, then filtered along both
//! transformed local axes. Digital line indices let each pass update a
//! running sum in linear time, independent of the projected radius.
use super::{
    budget, scan, storage, Error, Line, Point, Projection, Result, Style, MAX_AXIS, MAX_COORDINATE,
};

#[derive(Clone, Copy)]
struct Axis {
    vertical: bool,
    radius: usize,
    slope: f64,
}

impl Axis {
    fn new([x, y]: Point) -> Result<Self> {
        let vertical = y.abs() > x.abs();
        let (major, minor) = if vertical { (y, x) } else { (x, y) };
        if !major.is_finite() || !minor.is_finite() || major.abs() > MAX_AXIS as f64 {
            return Err(budget("shadow radius", MAX_AXIS));
        }
        Ok(Self {
            vertical,
            radius: major.abs().ceil() as usize,
            slope: if major == 0. { 0. } else { minor / major },
        })
    }

    fn support(self) -> Point {
        let radius = self.radius as f64;
        let side = (radius * self.slope.abs()).ceil();
        if self.vertical {
            [side, radius]
        } else {
            [radius, side]
        }
    }

    fn filter(self, source: &[u16], dest: &mut [u16], width: usize, height: usize) -> Result<()> {
        if self.radius == 0 {
            dest.copy_from_slice(source);
            return Ok(());
        }
        let (length, lines, along, across) = if self.vertical {
            (height, width, width, 1)
        } else {
            (width, height, 1, width)
        };
        let mut sums = storage::<u64>(length + lines + 1)?;
        sums.resize(length + lines + 1, 0);
        let base = |i: usize| {
            let step = (self.slope * i as f64).round() as isize;
            if self.slope < 0. {
                (-step) as usize
            } else {
                length - step as usize
            }
        };
        let divisor = (self.radius * 2 + 1) as u64;
        let mut next = 0;
        for i in 0..length {
            while next <= (i + self.radius).min(length - 1) {
                let start = base(next);
                for (line, sum) in sums[start..start + lines].iter_mut().enumerate() {
                    *sum += u64::from(source[next * along + line * across]);
                }
                next += 1;
            }
            if i > self.radius {
                let expired = i - self.radius - 1;
                let start = base(expired);
                for (line, sum) in sums[start..start + lines].iter_mut().enumerate() {
                    *sum -= u64::from(source[expired * along + line * across]);
                }
            }
            let start = base(i);
            for (line, &sum) in sums[start..start + lines].iter().enumerate() {
                dest[i * along + line * across] = ((sum + divisor / 2) / divisor) as u16;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(super) struct Shadow {
    offset: Point,
    axes: [Axis; 2],
}

impl Shadow {
    pub(super) fn new(style: Style, transform: Projection) -> Result<Self> {
        let shift = style.shadow_offset(1.0);
        let radius = f64::from(style.shadow_softness);
        Ok(Self {
            offset: transform.direction(shift),
            axes: [
                Axis::new(transform.direction([radius, 0.]))?,
                Axis::new(transform.direction([0., radius]))?,
            ],
        })
    }
    pub(super) fn corner(self, p: Point, sign: f64) -> Result<Point> {
        let [a, b] = self.axes.map(Axis::support);
        let q = std::array::from_fn(|i| p[i] + self.offset[i] + sign * (a[i] + b[i]));
        if q.iter().any(|v| !v.is_finite() || v.abs() > MAX_COORDINATE) {
            return Err(Error::RasterSizeOverflow);
        }
        Ok(q)
    }
    pub(super) fn coverage(self, line: &Line) -> Result<Vec<u16>> {
        let (w, h) = line.bounds.dimensions()?;
        let (w, h) = (w as usize, h as usize);
        let mut cast = storage(w * h)?;
        cast.resize(w * h, 0);
        scan::render(line, self.offset, |x, y, coverage| {
            cast[y * w + x] = (coverage[1] * 65535.).round() as u16;
        })?;
        if self.axes.iter().any(|axis| axis.radius != 0) {
            let mut scratch = storage(w * h)?;
            scratch.resize(w * h, 0);
            self.axes[0].filter(&cast, &mut scratch, w, h)?;
            self.axes[1].filter(&scratch, &mut cast, w, h)?;
        }
        Ok(cast)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_title_shadow_angle_is_local_and_never_inherits_translation() {
        let mut title = crate::basic_title::tests::evaluated("Ink");
        title.appearance.shadow_angle = 270.0;
        title.appearance.shadow_distance = 6.0;
        let projection = Projection([0., -0.5, 12., 1.5, 0., -123.]);
        let shadow = Shadow::new(super::super::decoration_style(&title), projection).unwrap();
        assert_eq!(shadow.offset, [3., 0.]);
    }

    #[test]
    fn vector_motion_projected_shadow_matches_direct_sum_in_all_quadrants() {
        let (width, height) = (13, 8);
        let input: Vec<_> =
            (0..width * height).map(|i| ((i * 29473 + 65535) & 65535) as u16).collect();
        let mut filtered = vec![0; input.len()];
        for v in [
            [2., 0.],
            [5., -3.],
            [-5., 2.],
            [-3., 6.],
            [0.1, -3.],
            [-4., -6.],
            [3., 3.],
            [25., -18.],
            [0., 0.],
        ] {
            let axis = Axis::new(v).unwrap();
            axis.filter(&input, &mut filtered, width, height).unwrap();
            let r = axis.radius as i64;
            let step = |i: i64| (i as f64 * axis.slope).round() as i64;
            let count = (2 * r + 1) as u64;
            for (i, actual) in filtered.iter().enumerate() {
                let x = (i % width) as i64;
                let y = (i / width) as i64;
                let (along, across) = if axis.vertical { (y, x) } else { (x, y) };
                let mut sum = 0u64;
                for j in along - r..=along + r {
                    let line = across + step(j) - step(along);
                    let (u, w) = if axis.vertical { (line, j) } else { (j, line) };
                    if (0..width as i64).contains(&u) && (0..height as i64).contains(&w) {
                        sum += u64::from(input[w as usize * width + u as usize]);
                    }
                }
                assert_eq!(
                    u64::from(*actual),
                    (sum + count / 2) / count,
                    "{v:?} @ {x},{y}"
                );
            }
        }
    }
}
