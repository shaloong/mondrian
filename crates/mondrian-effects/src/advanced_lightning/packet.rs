use super::{
    field::{GeometryStyle, LightningField},
    grade::AdvancedLightningGrade,
    obstacle::{obstacle_spacing, obstacle_threshold, pack_candidates, ObstacleGrid},
};

pub enum LightningGpuGeometry {
    Ready {
        segments: Vec<[u32; 8]>,
        bounds: Vec<[u32; 4]>,
    },
    Resolve {
        obstacle: [u32; 4],
        setup: [u32; 4],
        candidates: Vec<[u32; 8]>,
        vertices: Vec<[u32; 2]>,
        chains: Vec<[u32; 4]>,
        styles: Vec<[u32; 4]>,
    },
}

pub struct LightningGpuControls {
    pub shading: [[u32; 4]; 6],
    pub geometry: LightningGpuGeometry,
}

impl LightningGpuControls {
    pub(super) fn new(
        grade: AdvancedLightningGrade,
        grid: ObstacleGrid,
        source_extent: [u32; 2],
    ) -> Self {
        let obstacle = grade.obstacle_settings();
        let light = grade.light_profile();
        let [x, y] = grid.physical_step;
        let (geometry, count, first_leaf) = if !grade.has_emission() || obstacle.weight == 0 {
            let field = if grade.has_emission() {
                grade.field(grid, source_extent, |_| 0.0)
            } else {
                LightningField::empty()
            };
            let actual = field.segment_count();
            let bounds = field.packed_bounds().collect();
            let segments = field.packed_segments().collect();
            (
                LightningGpuGeometry::Ready { segments, bounds },
                actual,
                GeometryStyle::leaf_count(field.segment_count()),
            )
        } else {
            let path = grade.path(grid, source_extent);
            let strength = grade.strength();
            let style = GeometryStyle::new(&path, strength);
            let first_leaf = GeometryStyle::leaf_count(style.segment_count);
            let mut candidates = Vec::with_capacity(path.vertices.len() * 7);
            let mut vertices = Vec::with_capacity(path.vertices.len());
            for chain in &path.chains {
                let vertices_for_chain = &path.vertices[chain.start..chain.start + chain.len];
                let spacing = obstacle_spacing(grid, vertices_for_chain);
                let skip_obstacle = chain.parent.is_some() && obstacle.main_only;
                for &vertex in vertices_for_chain {
                    let flags = u32::from(vertex.anchored) | (u32::from(skip_obstacle) << 1);
                    vertices.push([candidates.len() as u32, flags]);
                    let count = if vertex.anchored || skip_obstacle {
                        1
                    } else {
                        7
                    };
                    candidates.extend(
                        pack_candidates(grid, vertex, spacing)
                            .into_iter()
                            .take(count)
                            .map(|candidate| candidate.storage_words()),
                    );
                }
            }
            let vertex_count = vertices.len() as u32;
            let chain_count = style.chains.len() as u32;
            let geometry = LightningGpuGeometry::Resolve {
                obstacle: [
                    vertex_count,
                    chain_count,
                    obstacle.weight as u32,
                    obstacle_threshold(obstacle.stop_percent),
                ],
                setup: [
                    chain_count,
                    first_leaf,
                    style.segment_count,
                    strength.core_drain.to_bits(),
                ],
                candidates,
                vertices,
                chains: style.chains,
                styles: style.vertices,
            };
            (geometry, style.segment_count, first_leaf)
        };
        let shading = [
            light.core_color.map(f32::to_bits),
            light.glow_color.map(f32::to_bits),
            [
                light.core_radius,
                light.core_opacity,
                light.glow_radius,
                light.glow_opacity,
            ]
            .map(f32::to_bits),
            [x, y, grid.stage_origin[0], grid.stage_origin[1]].map(f32::to_bits),
            [0.5 * x.max(y), 0.0, 0.0, 0.0].map(f32::to_bits),
            [first_leaf, count, u32::from(light.on_original), 0],
        ];
        Self { shading, geometry }
    }
}

#[cfg(test)]
mod tests {
    use super::super::grade::AdvancedLightningParameters;
    use super::*;

    #[test]
    fn dynamic_geometry_uses_the_same_grid_and_bounded_candidate_order() {
        let source_extent = [100, 85];
        let grid = ObstacleGrid {
            extent: [103, 90],
            physical_step: [2.0, 1.0],
            stage_origin: [-1.5, -2.5],
        };
        let grade = AdvancedLightningGrade::new(AdvancedLightningParameters {
            alpha_obstacle: -23.1,
            ..AdvancedLightningParameters::default()
        })
        .unwrap();
        let plan = LightningGpuControls::new(grade, grid, source_extent);
        let LightningGpuGeometry::Resolve {
            obstacle,
            setup,
            candidates,
            vertices,
            chains,
            styles,
        } = plan.geometry
        else {
            panic!("obstacle requires actual-grid probes");
        };
        assert_eq!(plan.shading[3], [2.0f32, 1.0, -1.5, -2.5].map(f32::to_bits));
        assert_eq!(obstacle[0] as usize, vertices.len());
        assert_eq!(obstacle[1] as usize, chains.len());
        assert_eq!(setup[2], plan.shading[5][1]);
        assert_eq!(styles.len(), vertices.len());
        assert!(candidates.len() < vertices.len() * 7);
        let grade = AdvancedLightningGrade::new(AdvancedLightningParameters::default()).unwrap();
        let plan = LightningGpuControls::new(grade, grid, source_extent);
        let LightningGpuGeometry::Ready { segments, bounds } = plan.geometry else {
            panic!("zero obstacle uses static geometry");
        };
        assert_eq!(plan.shading[5][1] as usize, segments.len());
        assert_eq!(2 * plan.shading[5][0] as usize, bounds.len());
    }
}
