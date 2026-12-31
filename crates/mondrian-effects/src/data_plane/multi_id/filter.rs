//! Fractional dilation/erosion of scalar coverage with a monotonic deque.
//! Restart on short, halo-complete strips for bounded memory and cancellation.
use super::{EffectRasterRegion, MultiIdMatteGrade, NativeGrid};

const TILE: u32 = 128;
const CAPACITY: usize = 41;

pub(super) fn scratch_bytes(width: u32, height: u32, halo: u32) -> usize {
    if halo == 0 {
        return 0;
    }
    width.min(TILE) as usize * (height.min(TILE) + 2 * halo) as usize * size_of::<f32>()
}

#[derive(Clone, Copy)]
struct Filter {
    whole: u32,
    fraction: f32,
    shrink: bool,
}

impl Filter {
    fn better(self, x: f32, y: f32) -> bool {
        if self.shrink {
            x <= y
        } else {
            x >= y
        }
    }

    fn line(
        self,
        size: u32,
        start: u32,
        count: u32,
        sample: impl Fn(u32) -> f32,
        mut emit: impl FnMut(usize, f32),
    ) {
        let mut deque = [(0u32, 0f32); CAPACITY];
        let mut head = 0;
        let mut len = 0;
        let mut next = start.saturating_sub(self.whole);
        for i in start..start + count {
            let begin = i.saturating_sub(self.whole);
            let end = i.saturating_add(self.whole + 1).min(size);
            while len > 0 && deque[head].0 < begin {
                head = (head + 1) % CAPACITY;
                len -= 1;
            }
            while next < end {
                let value = sample(next);
                while len > 0 && self.better(value, deque[(head + len - 1) % CAPACITY].1) {
                    len -= 1;
                }
                deque[(head + len) % CAPACITY] = (next, value);
                len += 1;
                next += 1;
            }
            let inner = deque[head].1;
            let mut edge = inner;
            if self.fraction != 0. {
                if begin > 0 {
                    let x = sample(begin - 1);
                    if self.better(x, edge) {
                        edge = x;
                    }
                }
                if end < size {
                    let x = sample(end);
                    if self.better(x, edge) {
                        edge = x;
                    }
                }
            }
            emit((i - start) as usize, inner + (edge - inner) * self.fraction);
        }
    }
}

pub(super) fn expand<E>(
    pixels: &mut [[f32; 4]],
    region: EffectRasterRegion,
    grid: NativeGrid<'_>,
    grade: MultiIdMatteGrade,
    check: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    let (width, height) = (region.width(), region.height());
    let halo = grade.required_input_halo_pixels();
    let length = grade.scratch_bytes(width, height) / size_of::<f32>();
    let mut temp = Vec::new();
    if temp.try_reserve_exact(length).is_err() {
        return Ok(false);
    }
    temp.resize(length, 0.);
    let filter = Filter {
        whole: grade.expansion.abs() as u32,
        fraction: grade.expansion.abs().fract(),
        shrink: grade.expansion < 0.,
    };
    for dy in (0..height).step_by(TILE as usize) {
        let rows = (height - dy).min(TILE);
        let y = region.y() as u32 + dy;
        let begin = y.saturating_sub(halo);
        let end = (y + rows).saturating_add(halo).min(region.frame_height());
        for dx in (0..width).step_by(TILE as usize) {
            let cols = (width - dx).min(TILE);
            let x = region.x() as u32 + dx;
            for j in begin..end {
                check()?;
                let offset = ((j - begin) * cols) as usize;
                filter.line(
                    region.frame_width(),
                    x,
                    cols,
                    |i| grade.mask(grid.sample(i, j)),
                    |i, v| temp[offset + i] = v,
                );
            }
            for i in 0..cols {
                check()?;
                filter.line(
                    region.frame_height(),
                    y,
                    rows,
                    |j| temp[((j - begin) * cols + i) as usize],
                    |j, v| {
                        let index = (dy as usize + j) * region.row_width() + (dx + i) as usize;
                        grade.write(&mut pixels[index], v);
                    },
                );
            }
        }
    }
    Ok(true)
}
