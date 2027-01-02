//! Exact discrete extrema in linear work per radius, with constant tile storage.
use super::{QualifierKeyerExecutionError, QualifierMorphShape};

pub(super) const MAX_RADIUS: usize = 32;
const TILE: usize = 256;

/// Half-width of a single scan line of the structuring element, indexed
/// by absolute vertical displacement. Integer square root includes tangencies.
pub(super) fn profile(shape: QualifierMorphShape, radius: usize) -> [usize; MAX_RADIUS + 1] {
    std::array::from_fn(|dy| match shape {
        _ if dy > radius => 0,
        QualifierMorphShape::Square => radius,
        QualifierMorphShape::Diamond => radius - dy,
        QualifierMorphShape::Circle => (radius * radius - dy * dy).isqrt(),
    })
}

/// For each horizontal level b, select rows whose reach h satisfies b <= h
/// and h < 2b. Two overlapping windows at ±(h-b) cover the entire interval.
/// Radius zero has its own level. Empty levels still build the next one.
pub(super) fn levels(
    profile: &[usize; MAX_RADIUS + 1],
    mut visit: impl FnMut(usize, usize, usize),
) {
    let radius = profile[0];
    let mut end = radius + 1;
    let mut base = 0;
    while base <= radius {
        let next = (base * 2).max(1);
        let mut start = end;
        while start > 0 && profile[start - 1] < next {
            start -= 1;
        }
        visit(base, start, end);
        end = start;
        base = next;
    }
}

fn reduce<const GROW: bool>(a: f32, b: f32) -> f32 {
    if GROW {
        a.max(b)
    } else {
        a.min(b)
    }
}

pub(super) fn extreme<const GROW: bool, E>(
    source: &[f32],
    destination: &mut [f32],
    width: usize,
    height: usize,
    profile: &[usize; MAX_RADIUS + 1],
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), QualifierKeyerExecutionError<E>> {
    let radius = profile[0];
    // Each source row contributes to at most 2R+1 destination rows.
    // Clamping in Y cannot add a new extremum: the nearer row covers at
    // least as much of the same horizontal interval.
    destination.copy_from_slice(source);
    for (y, row) in source.chunks_exact(width).enumerate() {
        checkpoint().map_err(QualifierKeyerExecutionError::Checkpoint)?;
        for x in (0..width).step_by(TILE) {
            let count = (width - x).min(TILE);
            let mut window = [0.; TILE + 2 * MAX_RADIUS];
            let len = count + 2 * radius;
            for (i, v) in window[..len].iter_mut().enumerate() {
                *v = row[(x + i).saturating_sub(radius).min(width - 1)];
            }
            levels(profile, |base, start, end| {
                for (dy, &reach) in profile.iter().enumerate().take(end.min(height)).skip(start) {
                    let lo = radius - reach;
                    let hi = lo + 2 * (reach - base);
                    let mut emit = |yy: usize| {
                        let offset = yy * width + x;
                        for (i, v) in destination[offset..offset + count].iter_mut().enumerate() {
                            let extreme = reduce::<GROW>(window[lo + i], window[hi + i]);
                            *v = reduce::<GROW>(*v, extreme);
                        }
                    };
                    if dy <= y {
                        emit(y - dy);
                    }
                    if dy != 0 && y + dy < height {
                        emit(y + dy);
                    }
                }
                // Store by left endpoint. Later windows never need overwritten
                // values, so each tile needs a single horizontal level in memory.
                let next = (base * 2).max(1);
                if next <= radius {
                    let shift = 2 * (next - base);
                    for i in 0..len - 2 * next {
                        let v = reduce::<GROW>(window[i], window[i + shift]);
                        window[i] = if base == 0 {
                            reduce::<GROW>(v, window[i + 1])
                        } else {
                            v
                        };
                    }
                }
            });
        }
    }
    checkpoint().map_err(QualifierKeyerExecutionError::Checkpoint)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyer_morph_extrema_match_discrete_footprints_across_tiles_and_short_axes() {
        for (width, height) in [(263, 5), (7, 67), (1, 1)] {
            let source = (0..width * height)
                .map(|i| ((i * 281 + 39) % 4167) as f32 / 4167.)
                .collect::<Vec<_>>();
            let mut lower = vec![0.; source.len()];
            let mut upper = lower.clone();
            for shape in QualifierMorphShape::ALL {
                for r in [1usize, 2, 3, 5, 8, 12, 21, 32] {
                    let profile = profile(shape, r);
                    extreme::<true, ()>(&source, &mut upper, width, height, &profile, &mut || {
                        Ok(())
                    })
                    .unwrap();
                    extreme::<false, ()>(&source, &mut lower, width, height, &profile, &mut || {
                        Ok(())
                    })
                    .unwrap();
                    for y in 0..height {
                        for x in 0..width {
                            let mut pair = [1.0f32, 0.0f32];
                            for yy in y.saturating_sub(r)..=(y + r).min(height - 1) {
                                let dy = y.abs_diff(yy);
                                for xx in x.saturating_sub(r)..=(x + r).min(width - 1) {
                                    let dx = x.abs_diff(xx);
                                    if match shape {
                                        QualifierMorphShape::Square => true,
                                        QualifierMorphShape::Circle => dx * dx + dy * dy <= r * r,
                                        QualifierMorphShape::Diamond => dx + dy <= r,
                                    } {
                                        let sample = source[yy * width + xx];
                                        pair = [pair[0].min(sample), pair[1].max(sample)];
                                    }
                                }
                            }
                            let index = y * width + x;
                            assert_eq!(
                                [lower[index], upper[index]],
                                pair,
                                "{shape:?} radius {r} ({x},{y})"
                            );
                        }
                    }
                }
            }
        }
    }
}
