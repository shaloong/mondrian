use super::*;

#[derive(Clone, Copy)]
struct Corner {
    p: IVec2,
    response: f32,
}

// Minimum eigenvalue of the multi-channel structure tensor. A high-contrast
// straight edge alone cannot locate the feature in the tangential direction.
fn response(frame: &PointTrackingFrame, channels: Channels, p: IVec2) -> f32 {
    if !frame.covered(p) {
        return 0.;
    }
    let read = |p| channels.read(frame.pixel(p));
    let mut xx = 0.;
    let mut yy = 0.;
    let mut xy = 0.;
    let mut valid = 0;
    for j in -2..=2 {
        for i in -2..=2 {
            let q = p + IVec2::new(i, j);
            let left = read(q - IVec2::X);
            let right = read(q + IVec2::X);
            let top = read(q - IVec2::Y);
            let bottom = read(q + IVec2::Y);
            if left.w * right.w * top.w * bottom.w == 0. {
                continue;
            }
            let dx = right - left;
            let dy = bottom - top;
            xx += dx.dot(dx);
            yy += dy.dot(dy);
            xy += dx.dot(dy);
            valid += 1;
        }
    }
    let trace = xx + yy;
    if valid < 16 || trace <= 1e-8 {
        return 0.;
    }
    let fraction = 0.5 * (1. - ((xx - yy) / trace).hypot(2. * xy / trace));
    if fraction < 0.01 {
        return 0.;
    }
    fraction * trace / valid as f32
}

/// Deterministically initialize distinct, well-localized features. A
/// full-resolution local pass refines the bounded survey on very large frames.
/// Return exactly the requested count or report insufficient image evidence.
pub fn select_tracking_points(
    frame: &PointTrackingFrame,
    count: usize,
    mode: PointMatchMode,
    mut canceled: impl FnMut() -> bool,
) -> Result<Vec<[f32; 2]>, TrackingError> {
    check(&mut canceled)?;
    validate_count(count)?;
    let size = frame.size();
    let channels = Channels::new(frame, mode);
    // Retain one maximum per survey cell rather than allocating a frame of
    // response values. Preserve full-resolution spacing on smaller inputs.
    let cell = ((size.max_element() + 31) / 32).max(4);
    let step = ((size.max_element() + 511) / 512).max(1);
    let stride = (size.x + cell - 1) / cell;
    let rows = (size.y + cell - 1) / cell;
    let mut cells = vec![Corner { p: IVec2::ZERO, response: 0. }; (stride * rows) as usize];
    let mut y = PATCH;
    while y < size.y - PATCH {
        check(&mut canceled)?;
        let mut x = PATCH;
        while x < size.x - PATCH {
            let p = IVec2::new(x, y);
            let score = response(frame, channels, p);
            let slot = &mut cells[((y / cell) * stride + x / cell) as usize];
            if score > slot.response {
                *slot = Corner { p, response: score }
            }
            x += step;
        }
        y += step;
    }
    cells.retain(|v| v.response > 0.);
    let center = size.as_vec2() * 0.5;
    cells.sort_unstable_by(|a, b| {
        b.response
            .total_cmp(&a.response)
            .then_with(|| {
                a.p.as_vec2()
                    .distance_squared(center)
                    .total_cmp(&b.p.as_vec2().distance_squared(center))
            })
            .then_with(|| a.p.y.cmp(&b.p.y))
            .then_with(|| a.p.x.cmp(&b.p.x))
    });
    let mut retained = Vec::<Vec2>::with_capacity(count);
    for corner in cells {
        check(&mut canceled)?;
        let mut best = corner;
        let r = (step / 2).min(8);
        for j in -r..=r {
            for i in -r..=r {
                let q = corner.p + IVec2::new(i, j);
                if !frame.contains_patch(q) {
                    continue;
                }
                let score = response(frame, channels, q);
                if score > best.response {
                    best = Corner { p: q, response: score }
                }
            }
        }
        let position = best.p.as_vec2() + Vec2::splat(0.5);
        if retained.iter().any(|p| p.distance_squared(position) < 36.) {
            continue;
        }
        // An isolated opaque corner in an otherwise empty patch is not a
        // repeatable template, even if its local gradient is very strong.
        let covered = (-PATCH..=PATCH)
            .map(|y| (-PATCH..=PATCH).filter(|&x| frame.covered(best.p + IVec2::new(x, y))).count())
            .sum::<usize>();
        if covered < search::MIN_VISIBLE {
            continue;
        }
        retained.push(position);
        if retained.len() == count {
            break;
        }
    }
    check(&mut canceled)?;
    if retained.len() != count {
        return Err(TrackingError::InsufficientTexture);
    }
    Ok(retained.into_iter().map(|p| (p / size.as_vec2()).to_array()).collect())
}
