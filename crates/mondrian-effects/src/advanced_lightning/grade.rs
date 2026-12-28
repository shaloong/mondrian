use super::{
    field::{LightProfile, LightningField, Strength},
    obstacle::{obstacle_weight, solve, ObstacleGrid, ObstacleSettings},
    path::{Fractal, Mode, Path, PathSettings},
};
use std::hash::{Hash, Hasher};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AdvancedLightningParameters {
    pub mode: Mode,
    pub origin: [f32; 2],
    pub context: [f32; 2],
    pub conductivity_state: u32,
    pub core_radius: f32,
    pub core_opacity: f32,
    pub core_color: [f32; 4],
    pub glow_radius: f32,
    pub glow_opacity: f32,
    pub glow_color: [f32; 4],
    pub alpha_obstacle: f32,
    pub turbulence: f32,
    pub fork_density: f32,
    pub decay: f32,
    pub decay_main_core: f32,
    pub composite_on_original: bool,
    pub complexity: u32,
    pub minimum_fork_distance: f32,
    pub stop_percent: f32,
    pub main_core_collision_only: bool,
    pub fractal: Fractal,
    pub core_drain: f32,
    pub fork_strength: f32,
    pub fork_variation: f32,
}

impl Default for AdvancedLightningParameters {
    fn default() -> Self {
        Self {
            mode: Mode::Direction,
            origin: [0.45, 0.05],
            context: [0.5, 0.95],
            conductivity_state: 0,
            core_radius: 2.0,
            core_opacity: 75.0,
            core_color: [1.0; 4],
            glow_radius: 50.0,
            glow_opacity: 50.0,
            glow_color: [50.0 / 255.0, 50.0 / 255.0, 1.0, 1.0],
            alpha_obstacle: 0.0,
            turbulence: 1.0,
            fork_density: 0.25,
            decay: 0.3,
            decay_main_core: 0.0,
            composite_on_original: false,
            complexity: 6,
            minimum_fork_distance: 64.0,
            stop_percent: 100.0,
            main_core_collision_only: false,
            fractal: Fractal::Linear,
            core_drain: 0.0,
            fork_strength: 70.0,
            fork_variation: 20.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdvancedLightningError {
    PathRange,
    LightRange,
    ExpertRange,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AdvancedLightningGrade(AdvancedLightningParameters);

impl AdvancedLightningGrade {
    /// Validate the optical, branching and obstacle controls before freezing a grade.
    pub fn new(p: AdvancedLightningParameters) -> Result<Self, AdvancedLightningError> {
        if p.conductivity_state > 32767
            || !scalars_in_range([
                (p.origin[0], -16.0, 16.0),
                (p.origin[1], -16.0, 16.0),
                (p.context[0], -16.0, 16.0),
                (p.context[1], -16.0, 16.0),
                (p.alpha_obstacle, -100.0, 100.0),
                (p.turbulence, 0.0, 10.0),
                (p.fork_density, 0.0, 1.0),
                (p.decay, 0.0, 100.0),
                (p.decay_main_core, 0.0, 1.0),
            ])
        {
            return Err(AdvancedLightningError::PathRange);
        }
        if !scalars_in_range([
            (p.core_radius, 0.0, 40.0),
            (p.core_opacity, 0.0, 100.0),
            (p.glow_radius, 1.0, 400.0),
            (p.glow_opacity, 0.0, 100.0),
        ]) || ![p.core_color, p.glow_color].into_iter().all(valid_color)
        {
            return Err(AdvancedLightningError::LightRange);
        }
        if !(1..=10).contains(&p.complexity)
            || !scalars_in_range([
                (p.minimum_fork_distance, 8.0, 1024.0),
                (p.stop_percent, 0.25, 100.0),
                (p.core_drain, 0.0, 100.0),
                (p.fork_strength, 0.0, 100.0),
                (p.fork_variation, 0.0, 100.0),
            ])
        {
            return Err(AdvancedLightningError::ExpertRange);
        }
        Ok(Self(p))
    }

    /// Whether any component of the bolt can emit light.
    pub fn has_emission(self) -> bool {
        let p = self.0;
        p.core_opacity * p.core_color[3] > 0.0 || p.glow_opacity * p.glow_color[3] > 0.0
    }

    /// Whether the source is preserved without any emitted contribution.
    pub fn is_identity(self) -> bool {
        self.0.composite_on_original && !self.has_emission()
    }

    /// Whether the GPU needs the alpha-guided candidate selection pass.
    pub fn requires_gpu_obstacles(self) -> bool {
        self.has_emission() && self.obstacle_settings().weight != 0
    }

    /// Estimate relative processing cost from the active lightning stages.
    pub fn estimated_cost(self) -> u32 {
        if self.has_emission() {
            32 + self.0.complexity * 8
        } else {
            1
        }
    }

    /// Hash the validated controls used to generate the bolt and its emission.
    pub fn hash_state(self, state: &mut impl Hasher) {
        let p = self.0;
        (
            p.mode,
            p.fractal,
            p.conductivity_state,
            p.complexity,
            p.composite_on_original,
            p.main_core_collision_only,
        )
            .hash(state);
        p.origin
            .into_iter()
            .chain(p.context)
            .chain(p.core_color)
            .chain(p.glow_color)
            .chain([
                p.core_radius,
                p.core_opacity,
                p.glow_radius,
                p.glow_opacity,
                p.alpha_obstacle,
                p.turbulence,
                p.fork_density,
                p.decay,
                p.decay_main_core,
                p.minimum_fork_distance,
                p.stop_percent,
                p.core_drain,
                p.fork_strength,
                p.fork_variation,
            ])
            .for_each(|value| value.to_bits().hash(state));
    }

    /// Build the candidate path in physical coordinates relative to the original source.
    pub fn path(self, grid: ObstacleGrid, source_extent: [u32; 2]) -> Path {
        let p = self.0;
        let extent: [f32; 2] =
            std::array::from_fn(|axis| source_extent[axis] as f32 * grid.physical_step[axis]);
        Path::new(PathSettings {
            mode: p.mode,
            origin: std::array::from_fn(|axis| p.origin[axis] * extent[axis]),
            context: std::array::from_fn(|axis| p.context[axis] * extent[axis]),
            extent,
            seed: p.conductivity_state,
            turbulence: p.turbulence,
            fork_density: p.fork_density,
            complexity: p.complexity,
            minimum_fork_distance: p.minimum_fork_distance,
            fractal: p.fractal,
        })
    }

    /// Resolve the core and glow response used for field sampling.
    pub fn light_profile(self) -> LightProfile {
        let p = self.0;
        LightProfile {
            core_radius: p.core_radius,
            core_opacity: p.core_opacity * 0.01,
            core_color: p.core_color,
            glow_radius: p.glow_radius,
            glow_opacity: p.glow_opacity * 0.01,
            glow_color: p.glow_color,
            on_original: p.composite_on_original,
        }
    }

    /// Resolve the path against the source alpha field before indexing its segments.
    pub fn field(
        self,
        grid: ObstacleGrid,
        source_extent: [u32; 2],
        sample_alpha: impl Fn([u32; 2]) -> f32,
    ) -> LightningField {
        let path = self.path(grid, source_extent);
        let selected = solve(&path, grid, self.obstacle_settings(), sample_alpha);
        LightningField::new(&path, &selected, self.strength())
    }

    pub(super) fn obstacle_settings(self) -> ObstacleSettings {
        let p = self.0;
        ObstacleSettings {
            weight: obstacle_weight(p.alpha_obstacle),
            stop_percent: p.stop_percent,
            main_only: p.main_core_collision_only,
        }
    }

    pub(super) fn strength(self) -> Strength {
        let p = self.0;
        Strength {
            decay: p.decay,
            decay_main_core: p.decay_main_core,
            core_drain: p.core_drain * 0.01,
            fork_strength: p.fork_strength * 0.01,
            fork_variation: p.fork_variation * 0.01,
        }
    }
}

fn valid_color(color: [f32; 4]) -> bool {
    color[..3].iter().all(|value| value.is_finite() && value.abs() <= 3_921_569.0)
        && (0.0..=1.0).contains(&color[3])
}

fn scalars_in_range<const N: usize>(bounds: [(f32, f32, f32); N]) -> bool {
    bounds.into_iter().all(|(value, lo, hi)| (lo..=hi).contains(&value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f32_grade_uses_physical_grid_and_keeps_non_emissive_compositing() {
        let p = AdvancedLightningParameters {
            mode: Mode::Vertical,
            ..AdvancedLightningParameters::default()
        };
        let grade = AdvancedLightningGrade::new(p).unwrap();
        let grid = ObstacleGrid {
            extent: [53, 22],
            physical_step: [2.0, 1.5],
            stage_origin: [-1.5, -1.0],
        };
        let field = grade.field(grid, [50, 20], |_| {
            panic!("default obstacle weight is zero")
        });
        assert_eq!(grid.physical_position([24, 2]), [46.0, 2.25]);
        assert!(field.sample([45.0, 4.0], 0.75, grade.light_profile(), [0.0; 4])[3] > 0.5);
        let off = AdvancedLightningParameters { core_opacity: 0.0, glow_opacity: 0.0, ..p };
        let transparent = AdvancedLightningGrade::new(off).unwrap();
        let identity = AdvancedLightningGrade::new(AdvancedLightningParameters {
            composite_on_original: true,
            ..off
        })
        .unwrap();
        assert!(!transparent.has_emission() && !transparent.is_identity());
        assert!(identity.is_identity());
        assert_eq!(
            AdvancedLightningGrade::new(AdvancedLightningParameters { decay: f32::NAN, ..p }),
            Err(AdvancedLightningError::PathRange)
        );
    }

    #[test]
    fn conductivity_changes_cache_identity() {
        let fingerprint = |parameters| {
            let mut state = std::hash::DefaultHasher::new();
            AdvancedLightningGrade::new(parameters).unwrap().hash_state(&mut state);
            state.finish()
        };
        let original = AdvancedLightningParameters::default();
        let updated = AdvancedLightningParameters { conductivity_state: 1, ..original };
        assert_ne!(fingerprint(original), fingerprint(updated));
        assert_eq!(
            fingerprint(original),
            fingerprint(AdvancedLightningParameters::default())
        );
    }
}
