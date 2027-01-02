// Negative mask values denote an ineligible pixel. Every nonnegative
// sample, including zero, contributes one vote independent of opacity.
fn mask_window_mean(
    source: texture_2d<f32>,
    coord: vec2i,
    half_extent: vec2i,
    repeat_edge: bool,
) -> f32 {
    let center = textureLoad(source, coord, 0).r;
    if center < 0. { return -1.; }
    let last = vec2i(textureDimensions(source)) - vec2i(1);
    let low = coord - half_extent;
    let high = coord + half_extent;
    let first = select(max(low, vec2i(0)), low, repeat_edge);
    let end = select(min(high, last), high, repeat_edge);
    var sum = 0.;
    var count = 0u;
    for (var y = first.y; y <= end.y; y++) {
        for (var x = first.x; x <= end.x; x++) {
            let pixel = clamp(vec2i(x, y), vec2i(0), last);
            let value = textureLoad(source, pixel, 0).r;
            if value >= 0. {
                sum += value;
                count++;
            }
        }
    }
    // The eligible centre guarantees a non-empty window.
    return sum / f32(count);
}

// Clip the footprint to the image.
fn masked_box_average(source: texture_2d<f32>, coord: vec2i, axis: vec2i, radius: i32) -> f32 {
    return mask_window_mean(source, coord, axis * radius, false);
}

// Count each repeated boundary tap, in scalar reference order.
fn masked_box_average_clamped(source: texture_2d<f32>, coord: vec2i, axis: vec2i, radius: i32) -> f32 {
    return mask_window_mean(source, coord, axis * radius, true);
}

fn masked_box_average_3x3_clamped(source: texture_2d<f32>, coord: vec2i) -> f32 {
    return mask_window_mean(source, coord, vec2i(1), true);
}
