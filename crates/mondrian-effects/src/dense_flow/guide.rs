use super::{check, matching::Node, reserve, FlowError, FlowPlan, Pixel, HALO};

// Y, red-minus-Y, blue-minus-Y and coverage. The asymmetric shoulder keeps
// resolution in visible shadows while retaining both negative and HDR cues.
#[derive(Clone, Copy, Debug)]
#[repr(transparent)]
pub(super) struct Guide(pub [u8; 4]);

impl Guide {
    #[inline]
    pub fn from_pixel([r, g, b, a]: Pixel, [kr, kg, kb]: [f32; 3]) -> Self {
        let a = a.clamp(0., 1.);
        let [r, g, b] = [r, g, b].map(|v| v.clamp(-65504., 65504.));
        let y = (r * kr + g * kg) + b * kb;
        let l = if y >= 0. {
            191. * y / (0.5 + y)
        } else {
            64. * y / (0.5 - y)
        };
        let chroma = |v: f32| (128.5 + 127. * a * v / (0.5 + v.abs())) as u8;
        Self([
            (64.5 + a * l) as u8,
            chroma(r - y),
            chroma(b - y),
            (a * 255. + 0.5) as u8,
        ])
    }
    pub fn compact(self) -> [u8; 3] {
        let [y, r, b, a] = self.0;
        [y, ((r as i32 - b as i32 + 256) / 2) as u8, a]
    }
    #[inline]
    pub fn residual(self, other: Self) -> i32 {
        let [y, r, b, a] = self.0;
        let [yy, rr, bb, aa] = other.0;
        (y.abs_diff(yy) as i32
            + ((r.abs_diff(rr) as i32 + b.abs_diff(bb) as i32) >> 1)
            + a.abs_diff(aa) as i32)
            .min(96)
    }
}

#[derive(Default)]
pub(super) struct Distribution {
    bins: [[u32; 16]; 4],
    count: u32,
}

impl Distribution {
    fn observe(&mut self, g: Guide) {
        for (bins, v) in self.bins.iter_mut().zip(g.0) {
            bins[(v >> 4) as usize] += 1;
        }
        self.count += 1;
    }
    fn change(&self, other: &Self) -> bool {
        self.bins.iter().zip(&other.bins).any(|(a, b)| {
            let distance = a.iter().zip(b).map(|(x, y)| x.abs_diff(*y) as u64).sum::<u64>();
            distance * 10 > 13 * self.count as u64
        })
    }
}

// A collapsed inlier population detects unrelated textured shots even if
// their color distributions match. Flat areas alone cannot establish a cut.
pub(super) fn is_cut(
    a: &Distribution,
    b: &Distribution,
    fields: &[Vec<Node>; 2],
    cancel: &mut impl FnMut() -> bool,
) -> Result<bool, FlowError> {
    let mut tested = 0u64;
    let mut visible = 0u64;
    let mut inliers = 0u64;
    let mut changed = 0u64;
    for (i, (left, right)) in fields[0].iter().zip(&fields[1]).enumerate() {
        if i % 2048 == 0 {
            check(cancel)?;
        }
        for node in [left, right] {
            visible += u64::from(node.guide[2] > 8);
            tested += u64::from(node.textured());
            inliers += u64::from(node.quality >= 64);
        }
        changed +=
            u64::from(left.guide.into_iter().zip(right.guide).any(|(x, y)| x.abs_diff(y) > 12));
    }
    // A stationary repeating texture has no unique matches. A tiny exposure
    // change can move a solid through a whole histogram bin. Neither should
    // become an edit in the absence of a measurable visual change.
    Ok(changed * 8 > visible
        && ((a.change(b) && inliers * 5 < visible.max(1))
            || (tested >= 32 && tested * 4 >= visible && inliers * 30 < tested)))
}

pub(super) fn pyramid(
    plan: &FlowPlan,
    frame: &[Pixel],
    luma: [f32; 3],
    cancel: &mut impl FnMut() -> bool,
) -> Result<(Vec<Guide>, Distribution), FlowError> {
    check(cancel)?;
    let mut data = reserve::<Guide>(plan.cells)?;
    let mut hist = Distribution::default();
    for (i, level) in plan.levels[..plan.depth].iter().enumerate() {
        let previous = i.checked_sub(1).map(|j| plan.levels[j]);
        for y in 0..level.height {
            check(cancel)?;
            let start = data.len();
            // Repeated boundary samples are used only for the bounded support
            // of a patch. Candidate and final centers must stay inside.
            data.resize(start + HALO, Guide([0; 4]));
            if let Some(prev) = previous {
                let r = prev.offset + prev.index(0, 2 * y);
                for x in 0..level.width {
                    let j = r + x * 2;
                    let sum = std::array::from_fn(|k| {
                        let sample = |p: usize| data[p].0[k] as u32;
                        ((sample(j)
                            + sample(j + 1)
                            + sample(j + prev.stride)
                            + sample(j + prev.stride + 1)
                            + 2)
                            / 4) as u8
                    });
                    data.push(Guide(sum));
                }
            } else {
                for &pixel in &frame[y * level.width..(y + 1) * level.width] {
                    if !pixel.iter().all(|v| v.is_finite()) {
                        return Err(FlowError::InvalidFrame);
                    }
                    let g = Guide::from_pixel(pixel, luma);
                    hist.observe(g);
                    data.push(g);
                }
            }
            let first = data[start + HALO];
            data[start..start + HALO].fill(first);
            data.resize(start + level.stride, data[data.len() - 1]);
            if y == 0 || y + 1 == level.height {
                let copies = HALO * (usize::from(y == 0) + usize::from(y + 1 == level.height));
                for _ in 0..copies {
                    data.extend_from_within(start..start + level.stride);
                }
            }
        }
    }
    debug_assert_eq!(data.len(), plan.cells);
    Ok((data, hist))
}
