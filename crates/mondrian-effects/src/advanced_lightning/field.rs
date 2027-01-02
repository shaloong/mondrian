use super::{obstacle::SelectedVertex, path::Path};

type Point = [f32; 2];
type Pixel = [f32; 4];

const LEAF_SIZE: usize = 4;
const STACK_DEPTH: usize = 12;
const NO_INDEX: u32 = u32::MAX;

#[derive(Clone, Copy)]
pub struct LightProfile {
    pub core_radius: f32,
    pub core_opacity: f32,
    pub core_color: Pixel,
    pub glow_radius: f32,
    pub glow_opacity: f32,
    pub glow_color: Pixel,
    pub on_original: bool,
}

#[derive(Clone, Copy)]
pub struct Strength {
    pub decay: f32,
    pub decay_main_core: f32,
    pub core_drain: f32,
    pub fork_strength: f32,
    pub fork_variation: f32,
}

pub struct GeometryStyle {
    pub vertices: Vec<[u32; 4]>,
    pub chains: Vec<[u32; 4]>,
    pub segment_count: u32,
}

impl GeometryStyle {
    /// Derive segment geometry from the resolved path and branch strength.
    pub fn new(path: &Path, strength: Strength) -> Self {
        let mut vertices = vec![[0, NO_INDEX, NO_INDEX, 0]; path.vertices.len()];
        let mut chains = Vec::with_capacity(path.chains.len());
        let mut segment_count = 0;
        for chain in &path.chains {
            let distance = &path.vertices[chain.start..chain.start + chain.len];
            let first = distance[0].distance;
            let span = (distance[chain.len - 1].distance - first).max(f32::EPSILON);
            let decay = if chain.parent.is_some() {
                strength.decay
            } else {
                strength.decay * strength.decay_main_core
            };
            let scale =
                strength.fork_strength * (1.0 + strength.fork_variation * chain.strength_phase);
            chains.push([
                chain.start as u32,
                chain.len as u32,
                chain.parent.map_or(NO_INDEX, |parent| parent as u32),
                scale.to_bits(),
            ]);
            if let Some(parent) = chain.parent {
                debug_assert_eq!(vertices[parent][1], NO_INDEX);
                vertices[parent][1] = chain.start as u32;
            }
            for (index, vertex) in distance.iter().enumerate() {
                let slots = &mut vertices[chain.start + index];
                slots[0] = (-decay * ((vertex.distance - first) / span)).exp2().to_bits();
                if index + 1 < chain.len {
                    slots[2] = segment_count;
                    segment_count += 1;
                }
            }
        }
        Self { vertices, chains, segment_count }
    }

    /// Count the leaf blocks needed to index the packed segment list.
    pub fn leaf_count(segment_count: u32) -> u32 {
        segment_count.div_ceil(LEAF_SIZE as u32).next_power_of_two()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Segment {
    pub start: Point,
    pub end: Point,
    pub strength: [f32; 2],
}

#[derive(Clone, Copy)]
struct Bounds {
    min: Point,
    max: Point,
}

impl Bounds {
    const EMPTY: Self = Self {
        min: [f32::INFINITY; 2],
        max: [f32::NEG_INFINITY; 2],
    };

    fn include(self, other: Self) -> Self {
        Self {
            min: std::array::from_fn(|axis| self.min[axis].min(other.min[axis])),
            max: std::array::from_fn(|axis| self.max[axis].max(other.max[axis])),
        }
    }

    fn touches(self, point: Point, radius: f32) -> bool {
        (0..2).all(|axis| {
            self.min[axis] - radius <= point[axis] && self.max[axis] + radius >= point[axis]
        })
    }
}

pub struct LightningField {
    segments: Vec<Segment>,
    bounds: Vec<Bounds>,
    first_leaf: usize,
}

impl LightningField {
    pub(super) fn empty() -> Self {
        Self::from_segments(Vec::new())
    }

    /// Index the obstacle-resolved path for bounded-distance emission queries.
    pub fn new(path: &Path, resolved: &[SelectedVertex], strength: Strength) -> Self {
        assert_eq!(path.vertices.len(), resolved.len());
        let plan = GeometryStyle::new(path, strength);
        let mut chain_energy = Vec::<f32>::with_capacity(path.vertices.len());
        let mut segments = Vec::with_capacity(plan.segment_count as usize);
        for [first, count, parent, scale] in plan.chains {
            let mut energy = if parent == NO_INDEX {
                1.0
            } else {
                chain_energy[parent as usize] * f32::from_bits(scale)
            };
            for at in first as usize..(first + count) as usize {
                let [attenuation, fork, segment, _] = plan.vertices[at];
                let attenuation = f32::from_bits(attenuation);
                chain_energy.push(energy * attenuation);
                if resolved.get(fork as usize).is_some_and(|v| v.active) {
                    energy *= 1.0 - strength.core_drain;
                }
                if segment != NO_INDEX && resolved[at].active && resolved[at + 1].active {
                    let end_attenuation = f32::from_bits(plan.vertices[at + 1][0]);
                    segments.push(Segment {
                        start: resolved[at].point,
                        end: resolved[at + 1].point,
                        strength: [energy * attenuation, energy * end_attenuation],
                    });
                }
            }
        }
        Self::from_segments(segments)
    }

    fn from_segments(segments: Vec<Segment>) -> Self {
        let first_leaf = GeometryStyle::leaf_count(segments.len() as u32) as usize;
        let mut bounds = vec![Bounds::EMPTY; 2 * first_leaf];
        for (index, leaf) in segments.chunks(LEAF_SIZE).enumerate() {
            bounds[first_leaf + index] = leaf.iter().fold(Bounds::EMPTY, |bounds, segment| {
                bounds.include(Bounds {
                    min: std::array::from_fn(|axis| segment.start[axis].min(segment.end[axis])),
                    max: std::array::from_fn(|axis| segment.start[axis].max(segment.end[axis])),
                })
            });
        }
        for index in (1..first_leaf).rev() {
            bounds[index] = bounds[2 * index].include(bounds[2 * index + 1]);
        }
        Self { segments, bounds, first_leaf }
    }

    /// Number of drawable segments after obstacle selection.
    pub fn segment_count(&self) -> u32 {
        self.segments.len() as u32
    }

    /// Iterate the GPU segment records in field order.
    pub fn packed_segments(&self) -> impl ExactSizeIterator<Item = [u32; 8]> + '_ {
        self.segments.iter().map(|segment| {
            [
                segment.start[0].to_bits(),
                segment.start[1].to_bits(),
                segment.end[0].to_bits(),
                segment.end[1].to_bits(),
                segment.strength[0].to_bits(),
                segment.strength[1].to_bits(),
                1,
                0,
            ]
        })
    }

    /// Iterate the GPU bounds records for the segment hierarchy.
    pub fn packed_bounds(&self) -> impl ExactSizeIterator<Item = [u32; 4]> + '_ {
        self.bounds
            .iter()
            .map(|node| [node.min[0], node.min[1], node.max[0], node.max[1]].map(f32::to_bits))
    }

    /// Evaluate the indexed lightning field at a physical sample position.
    pub fn sample(
        &self,
        point: Point,
        pixel_half_width: f32,
        settings: LightProfile,
        input: Pixel,
    ) -> Pixel {
        let core_active = settings.core_opacity > 0.0 && settings.core_color[3] > 0.0;
        let glow_active = settings.glow_opacity > 0.0 && settings.glow_color[3] > 0.0;
        let core_radius = if core_active {
            settings.core_radius
        } else {
            0.0
        };
        let glow_radius = if glow_active {
            settings.glow_radius
        } else {
            0.0
        };
        let radius = core_radius.max(glow_radius) + pixel_half_width;
        let mut stack = [0usize; STACK_DEPTH];
        let mut pending = 1;
        stack[0] = 1;
        let mut core = 0.0f32;
        let mut glow = 0.0f32;
        while pending > 0 {
            pending -= 1;
            let node = stack[pending];
            if !self.bounds[node].touches(point, radius) {
                continue;
            }
            if node < self.first_leaf {
                stack[pending] = 2 * node + 1;
                stack[pending + 1] = 2 * node;
                pending += 2;
                continue;
            }
            let start = (node - self.first_leaf) * LEAF_SIZE;
            let end = (start + LEAF_SIZE).min(self.segments.len());
            for segment in &self.segments[start..end] {
                let (distance, strength) = segment_field(*segment, point);
                let edge = ((settings.core_radius + pixel_half_width - distance)
                    / (2.0 * pixel_half_width))
                    .clamp(0.0, 1.0);
                let relative = (distance / (settings.glow_radius + pixel_half_width)).min(1.0);
                let halo = (1.0 - relative * relative).powi(2);
                core = core.max(edge * strength);
                glow = glow.max(halo * strength);
            }
        }
        let ca = (core * settings.core_opacity * settings.core_color[3]).clamp(0.0, 1.0);
        let ga = (glow * settings.glow_opacity * settings.glow_color[3]).clamp(0.0, 1.0);
        let a = ca + ga * (1.0 - ca);
        if a == 0.0 {
            return if settings.on_original {
                input
            } else {
                [0.0; 4]
            };
        }
        let under = if settings.on_original {
            input
        } else {
            [0.0; 4]
        };
        let out_alpha = a + under[3] * (1.0 - a);
        let mut out = std::array::from_fn(|channel| {
            (settings.core_color[channel] * ca
                + settings.glow_color[channel] * ga * (1.0 - ca)
                + under[channel] * under[3])
                / out_alpha
        });
        out[3] = out_alpha;
        out
    }
}

fn segment_field(segment: Segment, point: Point) -> (f32, f32) {
    let [dx, dy] = std::array::from_fn(|axis| segment.end[axis] - segment.start[axis]);
    let [x, y] = std::array::from_fn(|axis| point[axis] - segment.start[axis]);
    let length_squared = dx * dx + dy * dy;
    let t = ((x * dx + y * dy) / length_squared.max(f32::EPSILON)).clamp(0.0, 1.0);
    let relative_x = x - dx * t;
    let relative_y = y - dy * t;
    let distance = (relative_x * relative_x + relative_y * relative_y).sqrt();
    let strength = segment.strength[0] + (segment.strength[1] - segment.strength[0]) * t;
    (distance, strength)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIGHT: LightProfile = LightProfile {
        core_radius: 1.0,
        core_opacity: 0.8,
        core_color: [3.0, 1.0, 0.5, 1.0],
        glow_radius: 8.0,
        glow_opacity: 0.6,
        glow_color: [0.2, 0.6, 2.0, 1.0],
        on_original: false,
    };

    #[test]
    fn split_segments_preserve_coverage_energy_and_hdr() {
        let whole = LightningField::from_segments(vec![Segment {
            start: [0.0, 0.0],
            end: [29.0, 0.0],
            strength: [1.0; 2],
        }]);
        let split = LightningField::from_segments(
            (0..29)
                .map(|x| Segment {
                    start: [x as f32, 0.0],
                    end: [x as f32 + 1.0, 0.0],
                    strength: [1.0; 2],
                })
                .collect(),
        );
        for x in 0..29 {
            for y in 0..16 {
                let point = [x as f32 + 0.5, y as f32 + 0.5];
                assert_eq!(
                    whole.sample(point, 0.5, LIGHT, [0.0; 4]),
                    split.sample(point, 0.5, LIGHT, [0.0; 4])
                );
            }
        }
        let center = whole.sample([10.0, 0.0], 0.5, LIGHT, [0.0; 4]);
        assert!(center[0] > 1.0 && (0.0..=1.0).contains(&center[3]));
    }

    #[test]
    fn empty_output_and_unlit_regions_keep_the_declared_composite_mode() {
        let field = LightningField::from_segments(Vec::new());
        let frame = [2.0, 1.0, -2.0, 0.5];
        assert_eq!(field.sample([20.0, 30.0], 0.5, LIGHT, frame), [0.0; 4]);
        assert_eq!(
            field.sample(
                [20.0, 30.0],
                0.5,
                LightProfile { on_original: true, ..LIGHT },
                frame
            ),
            frame
        );
    }

    #[test]
    fn clipped_chains_do_not_emit_and_main_decay_scales_end_point() {
        use super::super::{
            obstacle::{self, ObstacleGrid, ObstacleSettings},
            path::{Fractal, Mode, PathSettings},
        };
        let path = Path::new(PathSettings {
            mode: Mode::Strike,
            origin: [2.0, 7.0],
            context: [30.0, 7.0],
            extent: [32.0, 16.0],
            seed: 0,
            turbulence: 0.0,
            fork_density: 0.0,
            complexity: 5,
            minimum_fork_distance: 8.0,
            fractal: Fractal::Linear,
        });
        let grid = ObstacleGrid {
            extent: [32, 16],
            physical_step: [1.0; 2],
            stage_origin: [0.0; 2],
        };
        let settings = ObstacleSettings { weight: 0, stop_percent: 5.0, main_only: false };
        let unblocked = obstacle::solve(&path, grid, settings, |_| 1.0);
        let strength = Strength {
            decay: 8.0,
            decay_main_core: 1.0,
            core_drain: 0.0,
            fork_strength: 0.7,
            fork_variation: 0.2,
        };
        let field = LightningField::new(&path, &unblocked, strength);
        let near = field.sample([2.0, 7.0], 0.5, LIGHT, [0.0; 4]);
        let far = field.sample([30.0, 7.0], 0.5, LIGHT, [0.0; 4]);
        assert!(near[3] > 0.8 && far[3] < 0.05);
        let blocked = obstacle::solve(
            &path,
            grid,
            ObstacleSettings {
                weight: obstacle::obstacle_weight(100.0),
                ..settings
            },
            |_| 1.0,
        );
        let field = LightningField::new(&path, &blocked, strength);
        assert_eq!(field.sample([30.0, 7.0], 0.5, LIGHT, [0.0; 4]), [0.0; 4]);
    }
}
