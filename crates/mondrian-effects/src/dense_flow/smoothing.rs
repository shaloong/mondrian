//! Red-black diffusion over the original confidence-bearing motion lattice.
//! Each half-step visits one parity and reads only its four opposite-parity
//! neighbors. Both devices can update in place without crossing a write.
use super::{check, FlowError, Level, Node, FRACTIONS};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct FlowSmoothing {
    strengths: [u32; 2],
    iterations: u32,
}

impl FlowSmoothing {
    /// Map the signed author range monotonically to Q10 diffusion strengths.
    /// The cubic response leaves fine control around the default of 500.
    pub fn new(global: f32, local: f32, iterations: i64) -> Option<Self> {
        if !(1..=300).contains(&iterations)
            || ![global, local].iter().all(|v| (-5000.0..=5000.).contains(v))
        {
            return None;
        }
        let strengths = [global, local].map(|v| {
            let t = (v + 5000.) / 10000.;
            (1024. * t * t * t).round() as u32
        });
        Some(Self {
            strengths,
            iterations: if strengths == [0, 0] {
                0
            } else {
                iterations as u32
            },
        })
    }

    pub fn strengths(self) -> [u32; 2] {
        self.strengths
    }

    pub fn iterations(self) -> u32 {
        self.iterations
    }

    pub(super) fn apply(
        self,
        level: Level,
        nodes: &mut [Node],
        camera: [i32; 2],
        cancel: &mut impl FnMut() -> bool,
    ) -> Result<(), FlowError> {
        let [global, local] = self.strengths.map(|v| v as i32);
        let dominant = camera.map(|v| v * FRACTIONS);
        for turn in 0..2 * self.iterations as usize {
            for y in 0..level.rows {
                check(cancel)?;
                for x in ((turn ^ y) & 1..level.columns).step_by(2) {
                    let index = y * level.columns + x;
                    let center = nodes[index];
                    if center.quality <= 1 {
                        continue;
                    }
                    // Do not pull a reliable foreground feature to the
                    // camera motion. Zero-quality gaps stay unavailable.
                    let prior = global * (255 - i32::from(center.quality)) / 256;
                    let mut total = 1024 + prior;
                    let mut sum = std::array::from_fn::<_, 2, _>(|k| {
                        i32::from(center.delta[k]) * 1024 + dominant[k] * prior
                    });
                    for (dx, dy) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
                        let col = x.wrapping_add_signed(dx);
                        let row = y.wrapping_add_signed(dy);
                        if col >= level.columns || row >= level.rows {
                            continue;
                        }
                        let other = nodes[row * level.columns + col];
                        if other.quality <= 1 {
                            continue;
                        }
                        let edge = center
                            .guide
                            .into_iter()
                            .zip(other.guide)
                            .map(|(a, b)| i32::from(a.abs_diff(b)))
                            .sum::<i32>();
                        let weight =
                            local * (96 - edge).max(0) * i32::from(other.quality) / (96 * 256);
                        total += weight;
                        for (value, component) in sum.iter_mut().zip(other.delta) {
                            *value += i32::from(component) * weight;
                        }
                    }
                    nodes[index].delta =
                        sum.map(|v| ((v + v.signum() * (total / 2)) / total) as i16);
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timewarp_smoothing_preserves_discontinuities_and_respects_cancellation() {
        let level = Level::new([5, 1], 2, 0);
        let a = Node { delta: [16, -16], guide: [0; 3], quality: 240 };
        let b = Node { delta: [96, -96], guide: [0; 3], quality: 192 };
        let c = Node { delta: [64, -64], guide: [255; 3], quality: 255 };
        let mut nodes = [a, b, c];
        let local = FlowSmoothing::new(-5000., 5000., 1).unwrap();
        local.apply(level, &mut nodes, [0; 2], &mut || false).unwrap();
        assert!(nodes[0].delta[0] > 16);
        assert!(nodes[1].delta[0] < 96);
        assert_eq!(nodes[2].delta, c.delta);
        let prior = FlowSmoothing::new(5000., -5000., 4).unwrap();
        prior.apply(level, &mut nodes, [0; 2], &mut || false).unwrap();
        assert!(nodes[0].delta[0] < 50);
        assert_eq!(
            prior.apply(level, &mut nodes, [0; 2], &mut || true),
            Err(FlowError::Canceled)
        );
        assert!(FlowSmoothing::new(0., 0., 301).is_none());
    }
}
