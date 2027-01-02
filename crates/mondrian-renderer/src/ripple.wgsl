// The input layout and polynomial error bounds are in ripple/projection.rs.
// Keep the fractional Q32 turn of (Q44 root * Q32 turns) / 2^exponent.
// The low 32 bits of the product are always discarded.
fn ripple_turn(lo: u32, hi: u32, exponent: u32) -> u32 {
    let lower = multiply_high(lo, data[0]);
    let cross = lower + lo * data[1];
    let middle = cross + hi * data[0];
    let upper = hi * data[1] + multiply_high(lo, data[1]) + multiply_high(hi, data[0])
        + select(0u, 1u, cross < lower) + select(0u, 1u, middle < cross);
    let shift = 12u + exponent;
    if shift >= 32u { return upper >> (shift - 32u); }
    return (upper << (32u - shift)) | (middle >> shift);
}

fn ripple_gain(lo: u32, hi: u32, table: u32) -> f32 {
    let zeros = select(countLeadingZeros(hi), 32u + countLeadingZeros(lo), hi == 0u);
    let exponent = (zeros - 2u) >> 1u;
    let shift = exponent << 1u;
    var norm = vec2u(lo, hi);
    if shift >= 32u {
        norm = vec2u(0u, lo << (shift - 32u));
    } else if shift > 0u {
        norm = vec2u(lo << shift, (hi << shift) | (lo >> (32u - shift)));
    }
    let i = table + ((norm.y >> 18u) - 1024u) * 8u;
    let t = (norm.y << 14u) | (norm.x >> 18u);
    let quadratic = data[i+3u] - multiply_high(t, data[i+4u]);
    let linear = data[i+2u] - multiply_high(t, quadratic);
    let root_lo = data[i] + multiply_high(t, linear);
    let root_hi = data[i+1u] + select(0u, 1u, root_lo < data[i]);
    let phase = ripple_turn(root_lo, root_hi, exponent) - data[2];
    let slope = data[i+6u] - multiply_high(t, data[i+7u]);
    let inv = data[i+5u] - multiply_high(t, slope);
    let reciprocal = f32(inv) * bitcast<f32>((97u + exponent) << 23u);
    let s = wave(phase, table + 24576u);
    let amplitude = select(f32(s) / 1073741824.,
        f32(u32(s) + 0x40000000u) / 2147483648., data[3] != 0u);
    let rim = f32(0x40000000u - hi - select(0u, 1u, lo != 0u)) / 1073741824.;
    // Match Wave::displacement's binary32 products before multiplying by
    // either axis. A one-ULP shift can change RGB at a thin alpha edge.
    return rounded(rounded(rim * rim) * rounded(amplitude * reciprocal));
}

@fragment
fn fs_main(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let p = vec2i(position.xy);
    let size = textureDimensions(image);
    var delta: vec2f;
    if all(vec2u(p) == vec2u(data[4], data[5])) {
        delta = bitcast<vec2f>(vec2u(data[6], data[7]));
    } else {
        let x = 8u + 3u * u32(p.x);
        let y = 8u + 3u * (size.x + u32(p.y));
        let lo = data[x] + data[y];
        let hi = data[x+1u] + data[y+1u] + select(0u, 1u, lo < data[x]);
        if hi >= 0x40000000u || (hi == 0u && lo == 0u) {
            return textureLoad(image, p, 0);
        }
        let gain = ripple_gain(lo, hi, 8u + 3u * (size.x + size.y));
        let axis = bitcast<vec2f>(vec2u(data[x+2u], data[y+2u]));
        // The integer and fractional offsets must use the same rounded
        // displacement. Do not fuse the product into the subtraction below.
        delta = vec2f(rounded(axis.x * gain), rounded(axis.y * gain));
    }
    if all(delta == vec2f(0.)) { return textureLoad(image, p, 0); }
    let whole = vec2i(delta);
    return sample_offset(p, whole, delta - vec2f(whole), vec2i(size) - 1);
}
