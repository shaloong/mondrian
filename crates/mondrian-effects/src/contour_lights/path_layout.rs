//! Ordered, extent-bound dash geometry. Only authoring data reaches this
//! stage. Coverage, nearest-edge selection and compositing run on the device.
use super::*;
use crate::mask_path_stroke::{MASK_PATH_STROKE_MAX_PATHS, MASK_PATH_STROKE_MAX_PRIMITIVES};
use crate::{EffectFrameExtent, OrderedTileIndex};

const TILE: u32 = 16;
const MAX_REFERENCES: u32 = 1 << 20;
const MAX_TILE_LOAD: u32 = 512;
// Limit both the index footprint and the much more expensive exact
// projection work. A small index can describe arbitrarily dense coverage.
const MAX_PROJECTIONS: u64 = 1 << 23;
type Edge = [u32; 18];

/// Prepared native paths. Each record holds exact endpoint and projection
/// data for a single edge, plus a dash id and conservative pixel bounds.
#[derive(Clone, Debug, PartialEq)]
pub struct ContourLightsPathLayout {
    extent: EffectFrameExtent,
    grade: ContourLightsGrade,
    edges: Vec<Edge>,
    tiles: Option<OrderedTileIndex>,
    scalar_tests: u64,
    device_tests: u64,
}

fn pack(value: f64) -> [u32; 2] {
    [value.to_bits() as u32, (value.to_bits() >> 32) as u32]
}

fn bounds(
    tips: &[Tip],
    extent: EffectFrameExtent,
    support: f64,
) -> Result<Option<[u32; 4]>, ContourLightsError> {
    let (x0, x1, y0, y1) =
        contour_point_count_bounds(tips, support).ok_or(ContourLightsError::NonFiniteInput)?;
    let Some((a, b)) = candidate_bounds(x0, x1, extent.width() as usize) else {
        return Ok(None);
    };
    let Some((c, d)) = candidate_bounds(y0, y1, extent.height() as usize) else {
        return Ok(None);
    };
    Ok(Some([a as u32, c as u32, b as u32 + 1, d as u32 + 1]))
}

impl ContourLightsPathLayout {
    /// Prepare only enabled native paths, preserving the original ordinal
    /// even when the selected contour is not the first. No image analysis.
    pub fn prepare<E>(
        extent: EffectFrameExtent,
        grade: ContourLightsGrade,
        masks: &[MaskShape],
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Self, ContourLightsControlledError<E>> {
        if grade.stroke() != ContourLightsStrokeSource::MaskPaths {
            return Err(ContourLightsError::OutOfRange("stroke").into());
        }
        if extent.is_empty() || extent.width().max(extent.height()) > u16::MAX as u32 {
            return Err(ContourLightsError::ExtentOverflow.into());
        }
        if masks.len() > MASK_PATH_STROKE_MAX_PATHS {
            return Err(ContourLightsError::BudgetExceeded {
                resource: "native paths",
                limit: MASK_PATH_STROKE_MAX_PATHS,
            }
            .into());
        }
        let mut result = Self {
            extent,
            grade,
            edges: Vec::new(),
            tiles: None,
            scalar_tests: 0,
            device_tests: 0,
        };
        if grade.is_identity() {
            return Ok(result);
        }
        let size = DVec2::new(f64::from(extent.width()), f64::from(extent.height()));
        let mut regions = Vec::new();
        let mut dash = 0u32;
        for (ordinal, shape) in masks.iter().enumerate() {
            // Validate even non-selected geometry as the CPU does.
            let path = flatten_mask_path(shape, size, ordinal, checkpoint)?;
            if grade.render() == ContourLightsRender::Selected
                && ordinal + 1 != grade.selected_contour() as usize
            {
                continue;
            }
            visit_dashes(&path, &grade, checkpoint, |tips, checkpoint| {
                dash += 1;
                let support = grade.width() * 0.5 + 0.5;
                let Some([x, y, r, b]) = bounds(tips, extent, support)? else {
                    return Ok(());
                };
                result.scalar_tests = result
                    .scalar_tests
                    .saturating_add(u64::from(r - x) * u64::from(b - y) * (tips.len() - 1) as u64);
                for (i, pair) in tips.windows(2).enumerate() {
                    if i % CONTOUR_LIGHTS_SCALAR_CHECKPOINT_STRIDE == 0 {
                        checkpoint().map_err(ContourLightsControlledError::Checkpoint)?;
                    }
                    let Some(rect) = bounds(pair, extent, support)? else {
                        continue;
                    };
                    result.append_edge(pair[0], pair[1], dash, rect, &mut regions)?;
                }
                Ok(())
            })?;
        }
        if !result.edges.is_empty() {
            checkpoint().map_err(ContourLightsControlledError::Checkpoint)?;
            result.tiles = Some(
                OrderedTileIndex::build(extent, TILE, &regions, MAX_REFERENCES, MAX_TILE_LOAD)
                    .ok_or(ContourLightsError::BudgetExceeded {
                        resource: "path tile references or per-tile load",
                        limit: MAX_REFERENCES as usize,
                    })?,
            );
            checkpoint().map_err(ContourLightsControlledError::Checkpoint)?;
        }
        Ok(result)
    }

    fn append_edge(
        &mut self,
        a: Tip,
        b: Tip,
        dash: u32,
        [left, top, right, bottom]: [u32; 4],
        regions: &mut Vec<[u32; 4]>,
    ) -> Result<(), ContourLightsError> {
        let d = b.point - a.point;
        let len2 = d.length_squared();
        let mut edge = [0; 18];
        for (i, value) in
            [a.point.x, a.point.y, d.x, d.y, len2, a.t, b.t - a.t].into_iter().enumerate()
        {
            if !value.is_finite() {
                return Err(ContourLightsError::NonFiniteInput);
            }
            edge[2 * i..2 * i + 2].copy_from_slice(&pack(value));
        }
        edge[14] = dash;
        // Long diagonals must not visit every pixel in their enclosing
        // rectangle. Each strip covers disjoint tile rows. Guard the
        // interpolation by a pixel at either side of the projected span.
        let support = self.grade.width() * 0.5 + 0.5;
        let split = (right - left) > TILE * 2 && (bottom - top) > TILE * 2 && d.y != 0.;
        let mut y = top;
        while y < bottom {
            let end = if split {
                bottom.min((y / TILE + 1) * TILE)
            } else {
                bottom
            };
            let mut x = left;
            let mut r = right;
            if split {
                let x_at = |row: f64| a.point.x + d.x * ((row - a.point.y) / d.y).clamp(0., 1.);
                let p = x_at(f64::from(y) - support);
                let q = x_at(f64::from(end) + support);
                x = x.max((p.min(q) - support - 1.).floor() as u32);
                r = r.min((p.max(q) + support + 1.).ceil() as u32);
            }
            if x < r {
                if self.edges.len() >= MASK_PATH_STROKE_MAX_PRIMITIVES {
                    return Err(ContourLightsError::BudgetExceeded {
                        resource: "native dash edge strips",
                        limit: MASK_PATH_STROKE_MAX_PRIMITIVES,
                    });
                }
                self.edges.try_reserve(1).map_err(|_| ContourLightsError::AllocationFailed {
                    resource: "native dash geometry",
                })?;
                regions.try_reserve(1).map_err(|_| ContourLightsError::AllocationFailed {
                    resource: "native dash bounds",
                })?;
                self.device_tests += u64::from(r - x) * u64::from(end - y);
                if self.device_tests > MAX_PROJECTIONS {
                    return Err(ContourLightsError::BudgetExceeded {
                        resource: "dash projection candidates",
                        limit: MAX_PROJECTIONS as usize,
                    });
                }
                edge[15] = x | (y << 16);
                edge[16] = r | (end << 16);
                self.edges.push(edge);
                regions.push([x, y, r, end]);
            }
            y = end;
        }
        Ok(())
    }

    /// Source raster for this immutable layout.
    pub const fn extent(&self) -> EffectFrameExtent {
        self.extent
    }
    /// Whether this pass can reuse the input directly.
    pub fn is_empty(&self) -> bool {
        self.edges.is_empty()
    }
    /// Pixel edge candidates on device and on the scalar reference.
    pub const fn coverage_work(&self) -> (u64, u64) {
        (self.device_tests, self.scalar_tests)
    }
    /// Ordered tile offsets and edge record indices.
    pub fn tile_words(&self) -> &[u32] {
        self.tiles.as_ref().map_or(&[], OrderedTileIndex::words)
    }
    /// Projection data in little-endian word pairs and packed bounds.
    pub fn edge_words(&self) -> &[[u32; 18]] {
        &self.edges
    }
    /// Uniform words for the ordered path rasterizer.
    pub fn controls(&self, origin: [u32; 2]) -> [[u32; 4]; 6] {
        let grade = self.grade;
        let [red, green, blue] = grade.ink_rgb().map(|v| (v as f32).to_bits());
        let radius = grade.width() * 0.5;
        let mut result = [[0; 4]; 6];
        result[0] = [
            origin[0],
            origin[1],
            TILE,
            self.extent.width().div_ceil(TILE),
        ];
        result[1] = [red, green, blue, u32::from(grade.blend_mode().code())];
        for (i, v) in [
            radius + 0.5,
            radius * (1. - grade.hardness()) + 0.5,
            grade.start_opacity(),
            grade.mapped_mid_opacity(),
            grade.end_opacity(),
            grade.mid_position(),
        ]
        .into_iter()
        .enumerate()
        {
            let at = (i % 2) * 2;
            result[2 + i / 2][at..at + 2].copy_from_slice(&pack(v));
        }
        let support = radius + 0.5;
        let span = radius * (1. - grade.hardness()) + 0.5;
        let solid = (support - span).next_down().max(0.);
        result[5][0..2].copy_from_slice(&pack(solid * solid));
        result[5][2..4].copy_from_slice(&pack(support * support));
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn native() -> ContourLightsGrade {
        let mut params = ContourLightsParameters::default();
        params.contours.stroke = ContourLightsStrokeSource::MaskPaths;
        params.contours.render = ContourLightsRender::All;
        ContourLightsGrade::new(params).unwrap()
    }

    #[test]
    fn contour_lights_path_layout_rejects_images_excessive_paths_and_cancellation() {
        let extent = EffectFrameExtent::new(4096, 2160);
        let ok = &mut || Ok::<_, ()>(());
        assert!(matches!(
            ContourLightsPathLayout::prepare(
                extent,
                ContourLightsGrade::new(ContourLightsParameters::default()).unwrap(),
                &[],
                ok
            ),
            Err(ContourLightsControlledError::ContourLights(
                ContourLightsError::OutOfRange("stroke")
            ))
        ));
        let paths = vec![MaskShape::default(); MASK_PATH_STROKE_MAX_PATHS + 1];
        assert!(matches!(
            ContourLightsPathLayout::prepare(extent, native(), &paths, ok),
            Err(ContourLightsControlledError::ContourLights(
                ContourLightsError::BudgetExceeded { .. }
            ))
        ));
        assert!(matches!(
            ContourLightsPathLayout::prepare(extent, native(), &paths[..1], &mut || Err(42)),
            Err(ContourLightsControlledError::Checkpoint(42))
        ));
        let layout = ContourLightsPathLayout::prepare(extent, native(), &[], ok).unwrap();
        assert!(layout.is_empty());
        assert!(layout.tile_words().is_empty());
        assert_eq!(layout.coverage_work(), (0, 0));
    }

    #[test]
    fn contour_lights_path_tile_load_is_bounded_and_layout_is_stable() {
        let ok = &mut || Ok::<_, ()>(());
        let extent = EffectFrameExtent::new(4096, 2160);
        let paths = [MaskShape::default()];
        let layout = ContourLightsPathLayout::prepare(extent, native(), &paths, ok).unwrap();
        let again = ContourLightsPathLayout::prepare(extent, native(), &paths, ok).unwrap();
        assert_eq!(layout, again);
        assert!(!layout.is_empty());
        assert_eq!(layout.tile_words()[0], 256 * 135 + 1);
        assert!(layout.edge_words().windows(2).all(|pair| pair[0][14] <= pair[1][14]));
        let extent = EffectFrameExtent::new(16, 16);
        let paths = vec![MaskShape::default(); 100];
        assert!(matches!(
            ContourLightsPathLayout::prepare(extent, native(), &paths, ok),
            Err(ContourLightsControlledError::ContourLights(
                ContourLightsError::BudgetExceeded { .. }
            ))
        ));
    }
}
