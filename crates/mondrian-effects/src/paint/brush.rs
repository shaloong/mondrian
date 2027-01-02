//! Physical-grid stamp geometry shared by native paint processing and device packing.

const MAX_PATH_POINTS: usize = 32_768;
const MAX_DABS: usize = 16_384;
const MAX_COORDINATE: f32 = 2_097_152.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrushError {
    InvalidTip,
    InvalidPath,
    DabBudget,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tip {
    pub diameter: f32,
    pub hardness: f32,
    pub spacing_percent: f32,
    pub smoothing: f32,
}

impl Tip {
    fn valid(self) -> bool {
        (1.0..=500.0).contains(&self.diameter)
            && (0.0..=1.0).contains(&self.hardness)
            && (1.0..=200.0).contains(&self.spacing_percent)
            && (0.0..=1.0).contains(&self.smoothing)
    }

    /// Physical opacity profile for a circle and one raster antialias shoulder.
    pub fn weight(self, distance: f32, pixel_step: [f32; 2]) -> f32 {
        let radius = self.diameter * 0.5;
        let shoulder = 0.5 * pixel_step[0].max(pixel_step[1]);
        let outer = radius + shoulder;
        let inner = (self.hardness * radius).min((radius - shoulder).max(0.0));
        let u = ((distance - inner) / (outer - inner)).clamp(0.0, 1.0);
        1.0 - u * u * (3.0 - 2.0 * u)
    }
}

/// Store centers in authored order. Use the same arc-length grid between all
/// segments, including segments shorter than a single stamp interval.
pub fn stamp_centers(path: &[[f32; 2]], tip: Tip) -> Result<Vec<[f32; 2]>, BrushError> {
    if !tip.valid() {
        return Err(BrushError::InvalidTip);
    }
    let spacing = f64::from(tip.diameter) * f64::from(tip.spacing_percent) * 0.01;
    spaced_path(path, spacing, tip.smoothing * 0.25)
}

pub(crate) fn spaced_path(
    path: &[[f32; 2]],
    spacing: f64,
    smoothing: f32,
) -> Result<Vec<[f32; 2]>, BrushError> {
    if !spacing.is_finite() || spacing <= 0.0 || !(0.0..=0.25).contains(&smoothing) {
        return Err(BrushError::InvalidTip);
    }
    if path.len() > MAX_PATH_POINTS
        || path
            .iter()
            .flatten()
            .any(|value| !(-MAX_COORDINATE..=MAX_COORDINATE).contains(value))
    {
        return Err(BrushError::InvalidPath);
    }
    let Some(&first) = path.first() else {
        return Ok(Vec::new());
    };
    let filtered = |index: usize| {
        let point = path[index];
        if index == 0 || index + 1 == path.len() {
            return point;
        }
        std::array::from_fn(|axis| {
            let left = path[index - 1][axis];
            let mid = point[axis];
            let right = path[index + 1][axis];
            (left + right - 2.0 * mid) * smoothing + mid
        })
    };
    let mut dabs = vec![first];
    let mut previous = first;
    let mut elapsed = 0.0;
    let mut next_dab = spacing;
    for index in 1..path.len() {
        let current = filtered(index);
        let [dx, dy] =
            std::array::from_fn(|axis| f64::from(current[axis]) - f64::from(previous[axis]));
        let length = dx.hypot(dy);
        if length <= f64::EPSILON {
            continue;
        }
        let next_elapsed = elapsed + length;
        if next_elapsed >= spacing * MAX_DABS as f64 {
            return Err(BrushError::DabBudget);
        }
        while next_dab <= next_elapsed {
            let fraction = (next_dab - elapsed) / length;
            let point = [
                (f64::from(previous[0]) + dx * fraction) as f32,
                (f64::from(previous[1]) + dy * fraction) as f32,
            ];
            if dabs.last() != Some(&point) {
                dabs.push(point);
            }
            next_dab += spacing;
        }
        elapsed = next_elapsed;
        previous = current;
    }
    if dabs.last() != Some(&previous) {
        if dabs.len() == MAX_DABS {
            return Err(BrushError::DabBudget);
        }
        dabs.push(previous);
    }
    Ok(dabs)
}

#[cfg(test)]
fn stroke_coverage(stamp_weights: impl IntoIterator<Item = f32>, flow: f32, opacity: f32) -> f32 {
    let remaining = stamp_weights
        .into_iter()
        .fold(1.0, |remaining, weight| remaining * (1.0 - flow * weight));
    opacity * (1.0 - remaining)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TIP: Tip = Tip {
        diameter: 10.0,
        hardness: 0.7,
        spacing_percent: 25.0,
        smoothing: 0.0,
    };

    #[test]
    fn an_uneven_polyline_keeps_one_arc_length_grid_and_both_endpoints() {
        let dabs = stamp_centers(&[[0.0, 0.0], [1.0, 0.0], [3.0, 0.0], [3.0, 3.0]], TIP).unwrap();
        assert_eq!(dabs, [[0.0, 0.0], [2.5, 0.0], [3.0, 2.0], [3.0, 3.0]]);
    }

    #[test]
    fn repeated_click_points_do_not_accumulate_flow() {
        assert_eq!(stamp_centers(&[[5.0, 9.0]; 8], TIP).unwrap(), [[5.0, 9.0]]);
        assert_eq!(stroke_coverage([1.0; 4], 0.0, 1.0), 0.0);
        assert_eq!(stroke_coverage([1.0; 2], 0.5, 0.25), 0.1875);
        assert_eq!(stroke_coverage([1.0; 2], 1.0, 0.25), 0.25);
    }

    #[test]
    fn physical_soft_tip_keeps_a_subpixel_edge_for_a_hard_brush() {
        let hard = Tip { hardness: 1.0, ..TIP };
        let soft = Tip { hardness: 0.0, ..TIP };
        assert_eq!(hard.weight(0.0, [2.0, 1.0]), 1.0);
        assert_eq!(hard.weight(5.0, [2.0, 1.0]), 0.5);
        assert!(hard.weight(3.0, [2.0, 1.0]) > soft.weight(3.0, [2.0, 1.0]));
        assert_eq!(hard.weight(6.0, [2.0, 1.0]), 0.0);
    }

    #[test]
    fn smoothing_moves_the_corner_but_preserves_first_and_last_dabs() {
        let path = [[0.0, 0.0], [10.0, 20.0], [20.0, 0.0]];
        let original = stamp_centers(&path, TIP).unwrap();
        let smoothed = stamp_centers(&path, Tip { smoothing: 1.0, ..TIP }).unwrap();
        assert_eq!(original.first(), smoothed.first());
        assert_eq!(original.last(), smoothed.last());
        assert!(original.iter().map(|point| point[1]).fold(0.0, f32::max) > 18.0);
        assert!(smoothed.iter().all(|point| point[1] <= 10.0));
    }

    #[test]
    fn malformed_and_exhausting_paths_fail_before_emitting_a_partial_stroke() {
        assert_eq!(
            stamp_centers(&[[f32::NAN, 0.0]], TIP),
            Err(BrushError::InvalidPath)
        );
        let dense = Tip { diameter: 1.0, spacing_percent: 1.0, ..TIP };
        assert_eq!(
            stamp_centers(&[[0.0, 0.0], [500.0, 0.0]], dense),
            Err(BrushError::DabBudget)
        );
        assert_eq!(
            stamp_centers(&[], Tip { diameter: 0.0, ..TIP }),
            Err(BrushError::InvalidTip)
        );
    }
}
