use super::{check, reserve, FlowError, Guide, Level, FRACTIONS};

#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub(super) struct Node {
    pub delta: [i16; 2],
    pub guide: [u8; 3],
    // Zero indicates no two-dimensional support. One is a failed match in
    // textured content. Both are unavailable for motion compensation.
    pub quality: u8,
}
impl Node {
    pub fn textured(&self) -> bool {
        self.quality != 0
    }
}

// A sparse frame-wide consensus is one more hypothesis, never a replacement
// for local matching. It rescues coarse sampling ambiguity in camera pans.
pub(super) fn translation(
    level: Level,
    a: &[Guide],
    b: &[Guide],
    prior: [i32; 2],
    cancel: &mut impl FnMut() -> bool,
) -> Result<[i32; 2], FlowError> {
    let mut best = [0, 0];
    let mut score = i32::MAX;
    let [px, py] = prior;
    let window = level.consensus_radius();
    for (cx, cy, radius) in [(0, 0, window), (px * 2, py * 2, 2)] {
        for dy in cy - radius..=cy + radius {
            check(cancel)?;
            for dx in cx - radius..=cx + radius {
                let mut cost = 0;
                let mut count = 0;
                for row in 0..16 {
                    let y = ((row * 2 + 1) * level.height / 32) as i32;
                    for col in 0..16 {
                        let x = ((col * 2 + 1) * level.width / 32) as i32;
                        if level.contains([x + dx, y + dy]) {
                            let p = a[level.index(x as usize, y as usize)];
                            let q = b[level.index((x + dx) as usize, (y + dy) as usize)];
                            cost += p.residual(q);
                            count += 1;
                        }
                    }
                }
                if count >= 128 {
                    let rank = (cost * 256 / count) * 256 + dx.abs() + dy.abs();
                    if rank < score {
                        score = rank;
                        best = [dx, dy]
                    }
                }
            }
        }
    }
    Ok(best)
}

pub(super) fn solve(
    level: Level,
    a: &[Guide],
    b: &[Guide],
    parent: Option<(Level, &[Node])>,
    dominant: [i32; 2],
    cancel: &mut impl FnMut() -> bool,
) -> Result<Vec<Node>, FlowError> {
    check(cancel)?;
    let mut field = reserve(level.len())?;
    for y in 0..level.rows {
        for x in 0..level.columns {
            if x % 64 == 0 {
                check(cancel)?;
            }
            let origin = level.point(x, y);
            let center = level.index(origin[0] as usize, origin[1] as usize);
            let guide = a[center].compact();
            let mut search = Search::new(level, a, b, origin, center);
            if guide[2] < 4 {
                field.push(Node { delta: [0; 2], guide, quality: 0 });
                continue;
            }
            if level.search == super::FlowSearch::TranslationRefinement {
                search.consider(dominant);
                search.consider([0, 0]);
            } else if let Some((previous, nodes)) = parent {
                search.consider(dominant);
                search.consider([0, 0]);
                let [cx, cy] = origin.map(|v| v as usize / (2 * previous.step));
                for yy in cy..=(cy + 1).min(previous.rows - 1) {
                    for xx in cx..=(cx + 1).min(previous.columns - 1) {
                        let node = nodes[yy * previous.columns + xx];
                        let candidate = node.delta.map(|v| {
                            let d = 2 * v as i32;
                            (d + d.signum() * (FRACTIONS / 2)) / FRACTIONS
                        });
                        search.consider(candidate);
                    }
                }
                let [dx, dy] = search.best;
                for y in -1..=1 {
                    for x in -1..=1 {
                        search.consider([dx + x, dy + y]);
                    }
                }
                // Crossing a coarse-cell boundary can leave a two-pixel
                // rounding error. Probe the outer axis positions as well.
                for [x, y] in [[2, 0], [-2, 0], [0, 2], [0, -2]] {
                    search.consider([dx + x, dy + y]);
                }
            } else {
                for y in -4..=4 {
                    for x in -4..=4 {
                        search.consider([x, y]);
                    }
                }
            }
            field.push(search.finish(guide));
        }
    }
    Ok(field)
}

struct Search<'a> {
    level: Level,
    a: &'a [Guide],
    b: &'a [Guide],
    origin: [i32; 2],
    center: usize,
    best: [i32; 2],
    best_cost: i32,
    residual: i32,
    alternate: i32,
    bias: i32,
}

const MAX_COST: i32 = 25 * 96;
const NO_MATCH: i32 = MAX_COST + 16 * 32 + 1;
// Nonzero, similar photometric costs favor shorter motion in periodic
// patterns. Exact correspondences remain unpenalized at every displacement.
fn rank(cost: i32, [x, y]: [i32; 2]) -> i32 {
    cost + x.abs().max(y.abs()).min(16) * ((cost + 1) / 2).min(32)
}

impl<'a> Search<'a> {
    fn new(level: Level, a: &'a [Guide], b: &'a [Guide], origin: [i32; 2], center: usize) -> Self {
        Self {
            level,
            a,
            b,
            origin,
            center,
            best: [0; 2],
            best_cost: NO_MATCH,
            residual: 0,
            alternate: NO_MATCH,
            bias: 0,
        }
    }
    // An additive offset in the compressed guide domain approximates a
    // small exposure change. Keep chroma and alpha as independent evidence.
    fn luma_bias(&self, other: usize) -> i32 {
        if !self.level.support.compensate {
            return 0;
        }
        let stride = self.level.stride;
        let y = |data: &[Guide], i: usize| {
            [i, i - 1, i + 1, i - stride, i + stride]
                .into_iter()
                .map(|j| i32::from(data[j].0[0]))
                .sum::<i32>()
        };
        ((y(self.a, self.center) - y(self.b, other)) / 5).clamp(-48, 48)
    }

    fn sparse_cost(&self, candidate: [i32; 2], bias: i32) -> Option<i32> {
        let level = self.level;
        let [u, v] = level.support.radii().map(|r| r as i32);
        let offsets = [-v, -u, 0, u, v];
        let sample = |p: [i32; 2], dx: i32, dy: i32| {
            level.index(
                (p[0] + dx).clamp(0, level.width as i32 - 1) as usize,
                (p[1] + dy).clamp(0, level.height as i32 - 1) as usize,
            )
        };
        let mut cost = 0;
        for dy in offsets {
            for dx in offsets {
                let a = self.a[sample(self.origin, dx, dy)].0;
                let b = self.b[sample(candidate, dx, dy)].0;
                let y = (i32::from(a[0]) - i32::from(b[0]) - bias).abs();
                let chroma = i32::from(a[1].abs_diff(b[1])) + i32::from(a[2].abs_diff(b[2]));
                cost += (y + (chroma >> 1) + i32::from(a[3].abs_diff(b[3]))).min(96);
            }
            if cost >= self.alternate {
                return None;
            }
        }
        Some(cost)
    }

    #[inline]
    fn consider(&mut self, d: [i32; 2]) {
        if self.best_cost != NO_MATCH && d == self.best {
            return;
        }
        let x = self.origin[0] + d[0];
        let y = self.origin[1] + d[1];
        if !self.level.contains([x, y]) {
            return;
        }
        let bias = self.luma_bias(self.level.index(x as usize, y as usize));
        let mut cost = if self.level.support == super::MatchSupport::default() {
            let stride = self.level.stride;
            let source = self.center - 2 * stride - 2;
            let target = self.level.index(x as usize, y as usize) - 2 * stride - 2;
            let mut cost = 0;
            for row in 0..5 {
                let src = source + row * stride;
                let dst = target + row * stride;
                let left = &self.a[src..src + 5];
                let right = &self.b[dst..dst + 5];
                for i in 0..5 {
                    cost += left[i].residual(right[i]);
                }
                if cost >= self.alternate {
                    return;
                }
            }
            cost
        } else {
            let Some(cost) = self.sparse_cost([x, y], bias) else {
                return;
            };
            cost
        };
        let residual = cost;
        cost = rank(cost, d);
        let far = d[0].abs_diff(self.best[0]).max(d[1].abs_diff(self.best[1])) > 1;
        if cost < self.best_cost {
            if far {
                self.alternate = self.best_cost;
            }
            self.best_cost = cost;
            self.residual = residual;
            self.bias = bias;
            self.best = d;
        } else if far && cost < self.alternate {
            self.alternate = cost;
        }
    }

    fn finish(self, guide: [u8; 3]) -> Node {
        let [x, y] = self.origin;
        let [dx, dy] = self.best;
        let j = self.level.index((x + dx) as usize, (y + dy) as usize);
        let fit = Refinement::solve(self.a, self.b, self.center, j, self.level.stride, self.bias);
        let error = self.residual / 25;
        let margin = (self.alternate - self.best_cost).max(0);
        let distinct = (255 * margin / (self.alternate + 25)).min(255);
        let quality = if !fit.textured {
            0
        } else {
            let photometric = (255 - 8 * error).clamp(0, 255);
            (photometric * distinct / 255).max(1) as u8
        };
        let delta = [
            (dx * FRACTIONS + fit.shift[0]) as i16,
            (dy * FRACTIONS + fit.shift[1]) as i16,
        ];
        Node { delta, guide, quality }
    }
}

struct Refinement {
    textured: bool,
    shift: [i32; 2],
}

impl Refinement {
    // Sum a symmetric central difference in each frame. Pick the locally
    // strongest channel so iso-luminant color and coverage edges survive.
    fn solve(a: &[Guide], b: &[Guide], i: usize, j: usize, stride: usize, bias: i32) -> Self {
        let mut xx = 0i32;
        let mut yy = 0i32;
        let mut xy = 0i32;
        let mut xt = 0i32;
        let mut yt = 0i32;
        for row in 0..5 {
            for col in 0..5 {
                let m = i - 2 * stride - 2 + row * stride + col;
                let n = j - 2 * stride - 2 + row * stride + col;
                let mut selected = (0, 0, 0);
                let mut strength = 0;
                for k in 0..4 {
                    let diff = |e: usize| {
                        a[m + e].0[k] as i32 - a[m - e].0[k] as i32 + b[n + e].0[k] as i32
                            - b[n - e].0[k] as i32
                    };
                    let gx = diff(1);
                    let gy = diff(stride);
                    let mag = gx.abs() + gy.abs();
                    if mag > strength {
                        strength = mag;
                        selected = (
                            gx,
                            gy,
                            4 * (a[m].0[k] as i32
                                - b[n].0[k] as i32
                                - if k == 0 { bias } else { 0 }),
                        );
                    }
                }
                let (gx, gy, gt) = selected;
                xx += gx * gx;
                yy += gy * gy;
                xy += gx * gy;
                xt += gx * gt;
                yt += gy * gt;
            }
        }
        // Common rescaling keeps the determinant, numerators and Q4 rounding
        // inside signed 32-bit arithmetic on both host and device.
        let energy = xx + yy;
        let max = energy.max(xt.abs()).max(yt.abs());
        let bits = (32 - max.leading_zeros()).saturating_sub(12);
        let [xx, yy, xy, xt, yt] = [xx, yy, xy, xt, yt].map(|v| v >> bits);
        let det = xx * yy - xy * xy;
        let textured = energy >= 900 && det > (xx + yy) * (xx + yy) / 100;
        if !textured {
            return Self { textured, shift: [0, 0] };
        }
        let shift = [xt * yy - yt * xy, yt * xx - xt * xy]
            .map(|v| ((v * FRACTIONS + v.signum() * (det / 2)) / det).clamp(-12, 12));
        Self { textured, shift }
    }
}

#[cfg(test)]
mod support_tests {
    use super::*;
    use crate::dense_flow::MatchSupport;

    #[test]
    fn matching_support_separates_exposure_from_coverage_and_clamps_large_taps() {
        let mut level = Level::new([7, 5], 2, 0);
        let area = level.area();
        let guide = |y, alpha| vec![Guide([y, 128, 128, alpha]); area];
        let a = guide(64, 255);
        let b = guide(84, 255);
        let transparent = guide(84, 0);
        let origin = [0, 0];
        let center = level.index(0, 0);
        for width in [4, 6, 11, 1000] {
            level.support = MatchSupport::new(width, true).unwrap();
            let search = Search::new(level, &a, &b, origin, center);
            let bias = search.luma_bias(center);
            assert_eq!(bias, -20);
            assert_eq!(search.sparse_cost(origin, bias), Some(0));
            assert_eq!(search.sparse_cost(origin, 0), Some(25 * 20));
            let alpha = Search::new(level, &a, &transparent, origin, center);
            assert_eq!(alpha.sparse_cost(origin, bias), Some(25 * 96));
        }
    }
}
