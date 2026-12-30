// See twirl/rotation.rs. Angles wrap in Q32 turns, distances in Q16 pixels.
// For v = hi * 2^32 + lo, return the rounded high word of v squared,
// retaining only the fractional turn. Carry out of the middle word matters.
fn turn(hi: u32, lo: u32) -> u32 {
    let middle = hi * lo;
    let square = multiply_high(lo, lo);
    let twice = middle << 1u;
    let sum = twice + square;
    return hi * hi + 2u * multiply_high(hi, lo) + (middle >> 31u)
        + select(0u, 1u, sum < twice) + (sum >> 31u);
}

fn wave(phase: u32, table: u32) -> i32 {
    let t = select(phase, 0u - phase, (phase & 0x40000000u) != 0u) & 0x7fffffffu;
    let index = t >> 16u;
    let a = data[table + index];
    let b = data[table + min(index + 1u, 16384u)];
    let fraction = t << 16u;
    let inc = multiply_high(b-a, fraction) + (((b-a) * fraction) >> 31u);
    let value = i32(a + inc);
    return select(value, -value, phase >= 0x80000000u);
}

// Q16 displacement times Q30 gain, nearest Q16, ties away from zero.
fn scale_pixel(distance: i32, gain: i32) -> i32 {
    let x = u32(abs(distance));
    let y = u32(abs(gain));
    let product = x * y;
    let magnitude = (multiply_high(x, y) << 2u) + (product >> 30u)
        + ((product >> 29u) & 1u);
    return select(i32(magnitude), -i32(magnitude), (distance < 0) != (gain < 0));
}

@fragment
fn fs_main(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let p = vec2i(position.xy);
    let size = textureDimensions(image);
    let x = u32(p.x) * 4u;
    let y = (size.x + u32(p.y)) * 4u;
    let x_hi = data[x+3u];
    let y_hi = data[y+3u];
    let x_lo = data[x+2u];
    let y_lo = data[y+2u];
    if y_hi < x_hi || (y_hi == x_hi && y_lo <= x_lo) {
        return textureLoad(image, p, 0);
    }
    let phase = turn(y_hi - x_hi - select(0u, 1u, y_lo < x_lo), y_lo - x_lo);
    if phase == 0u { return textureLoad(image, p, 0); }
    let table = (size.x + size.y) * 4u;
    let s = wave(phase, table);
    let c = wave(phase + 0x40000000u, table) - 1073741824;
    let dx = scale_pixel(i32(data[x]), c) + scale_pixel(i32(data[y+1u]), s);
    let dy = scale_pixel(i32(data[y]), c) - scale_pixel(i32(data[x+1u]), s);
    if dx == 0 && dy == 0 { return textureLoad(image, p, 0); }
    let d = vec2i(dx, dy);
    return sample_offset(p, d / 65536, vec2f(d % 65536) / 65536., vec2i(size) - 1);
}
