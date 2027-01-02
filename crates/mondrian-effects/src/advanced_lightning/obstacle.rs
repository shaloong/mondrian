use super::path::{Path, Vertex};

const OFFSETS: [i32; 7] = [0, -1, 1, -2, 2, -4, 4];
const NO_PARENT: usize = usize::MAX;
const OBSTACLE_SUBDIVISION: f32 = 16.0;

/// Quantize the signed obstacle influence for CPU and shader candidate scoring.
pub fn obstacle_weight(amount: f32) -> i32 {
    (amount * OBSTACLE_SUBDIVISION).round() as i32
}

/// Quantize the stopping threshold in the same units as the obstacle score.
pub fn obstacle_threshold(stop_percent: f32) -> u32 {
    (stop_percent * 255.0 * OBSTACLE_SUBDIVISION + 0.5) as u32
}

#[derive(Clone, Copy)]
pub struct ObstacleGrid {
    pub extent: [u32; 2],
    pub physical_step: [f32; 2],
    pub stage_origin: [f32; 2],
}

impl ObstacleGrid {
    /// Map a texel into the physical plane of the obstacle grid.
    pub fn physical_position(self, texel: [u32; 2]) -> [f32; 2] {
        std::array::from_fn(|axis| {
            (texel[axis] as f32 + 0.5 + self.stage_origin[axis]) * self.physical_step[axis]
        })
    }
}

#[derive(Clone, Copy)]
pub struct ObstacleSettings {
    pub weight: i32,
    pub stop_percent: f32,
    pub main_only: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Candidate {
    pub point: [f32; 2],
    pub probes: [[i32; 2]; 3],
}

impl Candidate {
    /// Encode one path candidate as eight shader storage words.
    pub fn storage_words(self) -> [u32; 8] {
        let [x, y] = self.point.map(f32::to_bits);
        let [[x0, y0], [x1, y1], [x2, y2]] =
            self.probes.map(|probe| probe.map(|value| value as u32));
        [x, y, x0, y0, x1, y1, x2, y2]
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SelectedVertex {
    pub point: [f32; 2],
    pub resistance: u32,
    pub active: bool,
}

/// Prepack world positions and texel indices on the CPU, then use the same integers on the GPU.
pub fn pack_candidates(grid: ObstacleGrid, vertex: Vertex, spacing: f32) -> [Candidate; 7] {
    let [tx, ty] = vertex.tangent;
    OFFSETS.map(|offset| {
        let lateral = offset as f32 * spacing * 0.3;
        let point = [
            vertex.point[0] - ty * lateral,
            vertex.point[1] + tx * lateral,
        ];
        let probes = [-0.55, 0.0, 0.55].map(|relative| {
            let t = relative * spacing;
            let sample = [point[0] + tx * t, point[1] + ty * t];
            std::array::from_fn(|axis| {
                (sample[axis] / grid.physical_step[axis] - grid.stage_origin[axis]).floor() as i32
            })
        });
        Candidate { point, probes }
    })
}

fn quantized_resistance(alpha: f32, weight: i32) -> u32 {
    let quantized_alpha = (alpha.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    if weight >= 0 {
        quantized_alpha
    } else {
        255 - quantized_alpha
    }
}

/// Choose an obstacle-aware vertex from the seven candidates, respecting anchored points.
pub fn select_candidate(
    candidates: [Candidate; 7],
    anchored: bool,
    grid: ObstacleGrid,
    weight: i32,
    source_alpha: &impl Fn([u32; 2]) -> f32,
) -> SelectedVertex {
    if weight == 0 {
        return SelectedVertex {
            point: candidates[0].point,
            resistance: 0,
            active: true,
        };
    }
    let mut best = SelectedVertex {
        point: candidates[0].point,
        resistance: 0,
        active: true,
    };
    let mut best_score = u32::MAX;
    let candidate_count = if anchored { 1 } else { candidates.len() };
    for (index, candidate) in candidates.into_iter().take(candidate_count).enumerate() {
        let resistance = candidate
            .probes
            .into_iter()
            .map(|probe| {
                let texel = probe.map(|v| v as u32);
                let alpha = if texel[0] < grid.extent[0] && texel[1] < grid.extent[1] {
                    source_alpha(texel)
                } else {
                    0.0
                };
                quantized_resistance(alpha, weight)
            })
            .max()
            .unwrap_or(0)
            * weight.unsigned_abs();
        let displacement_penalty = OFFSETS[index].unsigned_abs() * 6720;
        let score = resistance + displacement_penalty;
        if score < best_score {
            best_score = score;
            best.point = candidate.point;
            best.resistance = resistance;
        }
    }
    best
}

/// The stop threshold compares integrated resistance as a fraction of the full chain.
/// Descendants inherit the displaced position and termination state of their attachment vertex.
pub fn solve(
    path: &Path,
    grid: ObstacleGrid,
    settings: ObstacleSettings,
    source_alpha: impl Fn([u32; 2]) -> f32,
) -> Vec<SelectedVertex> {
    let mut selected: Vec<SelectedVertex> = Vec::with_capacity(path.vertices.len());
    let threshold = obstacle_threshold(settings.stop_percent);
    for chain in &path.chains {
        let parent = chain.parent.unwrap_or(NO_PARENT);
        let weight = if parent != NO_PARENT && settings.main_only {
            0
        } else {
            settings.weight
        };
        let vertices = &path.vertices[chain.start..chain.start + chain.len];
        let spacing = obstacle_spacing(grid, vertices);
        let mut accumulated = 0;
        let mut active = selected.get(parent).is_none_or(|value| value.active);
        for (index, &vertex) in vertices.iter().enumerate() {
            let candidates = pack_candidates(grid, vertex, spacing);
            let mut choice =
                select_candidate(candidates, vertex.anchored, grid, weight, &source_alpha);
            if index == 0 {
                if let Some(parent_vertex) = selected.get(parent) {
                    choice.point = parent_vertex.point;
                }
                choice.resistance = 0;
            }
            accumulated += choice.resistance;
            if accumulated > threshold * (chain.len - 1) as u32 {
                active = false;
            }
            choice.active = active;
            selected.push(choice);
        }
    }
    selected
}

/// Mean vertex spacing, bounded below by one physical grid step. Empty
/// and singleton chains have no segment from which to estimate a distance.
pub fn obstacle_spacing(grid: ObstacleGrid, vertices: &[Vertex]) -> f32 {
    let minimum = grid.physical_step[0].max(grid.physical_step[1]);
    match vertices {
        [first, .., last] => {
            ((last.distance - first.distance) / (vertices.len() - 1) as f32).max(minimum)
        }
        [] | [_] => minimum,
    }
}

#[cfg(test)]
mod tests {
    use super::super::path::{Fractal, Mode, PathSettings};
    use super::*;

    const GRID: ObstacleGrid = ObstacleGrid {
        extent: [40, 20],
        physical_step: [1.0, 1.0],
        stage_origin: [0.0; 2],
    };

    #[test]
    fn obstacle_spacing_has_a_physical_floor_for_degenerate_chains() {
        let grid = ObstacleGrid { physical_step: [0.5, 2.0], ..GRID };
        let vertex = Vertex {
            point: [0.0; 2],
            tangent: [1.0, 0.0],
            distance: 3.0,
            anchored: true,
        };
        assert_eq!(obstacle_spacing(grid, &[]), 2.0);
        assert_eq!(obstacle_spacing(grid, &[vertex]), 2.0);
        assert_eq!(
            obstacle_spacing(grid, &[vertex, Vertex { distance: 9.0, ..vertex }]),
            6.0
        );
    }

    #[test]
    fn obstacle_polarity_selects_the_expected_side_of_an_alpha_boundary() {
        let vertex = Vertex {
            point: [15.0, 9.5],
            tangent: [1.0, 0.0],
            distance: 12.0,
            anchored: false,
        };
        let candidates = pack_candidates(GRID, vertex, 4.0);
        let alpha = |[_x, y]: [u32; 2]| if y < 10 { 1.0 } else { 0.0 };
        let weight = obstacle_weight(100.0);
        assert!(select_candidate(candidates, false, GRID, weight, &alpha).point[1] >= 10.0);
        assert_eq!(
            select_candidate(candidates, false, GRID, -weight, &alpha).point,
            vertex.point
        );
        assert_eq!(
            select_candidate(candidates, true, GRID, weight, &alpha).point,
            vertex.point
        );
    }

    #[test]
    fn zero_weight_is_exact_and_hard_resistance_terminates_descendants() {
        let path = Path::new(PathSettings {
            mode: Mode::Strike,
            origin: [1.0, 10.0],
            context: [39.0, 10.0],
            extent: [40.0, 20.0],
            seed: 5,
            turbulence: 0.7,
            fork_density: 1.0,
            complexity: 6,
            minimum_fork_distance: 8.0,
            fractal: Fractal::Spline,
        });
        let config = ObstacleSettings { weight: 0, stop_percent: 2.0, main_only: true };
        let clean = solve(&path, GRID, config, |_| {
            panic!("Zero obstacle must avoid texture reads")
        });
        for (choice, vertex) in clean.into_iter().zip(&path.vertices) {
            assert_eq!(choice.point, vertex.point);
            assert!(choice.active);
        }
        let blocked = solve(
            &path,
            GRID,
            ObstacleSettings { weight: obstacle_weight(100.0), ..config },
            |_| 1.0,
        );
        assert!(blocked[0].active);
        assert!(!blocked.last().unwrap().active);
        assert!(path.chains.iter().any(|chain| chain.parent.is_some()));
        for chain in path.chains.iter().skip(1) {
            let parent = chain.parent.unwrap();
            assert_eq!(blocked[chain.start].point, blocked[parent].point);
            assert_eq!(blocked[chain.start].active, blocked[parent].active);
        }
    }
}
