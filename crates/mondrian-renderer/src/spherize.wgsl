// See spherize/profile.rs. Each axis stores (delta, squared_lo, squared_hi).
// The remaining words are the level offsets and a Q32 response table.

fn displacement_gain(hi: u32, lo: u32, base: u32) -> f32 {
    // Normalize the distance from the rim with integer shifts, retaining
    // 31 bits of fraction even when the value fits in the low word.
    var shift: u32;
    var normalized: u32;
    if hi == 0u {
        let s = countLeadingZeros(lo);
        shift = 32u + s;
        normalized = lo << s;
    } else {
        shift = countLeadingZeros(hi);
        normalized = (hi << shift) | (lo >> (32u - shift));
    }
    let level = shift - 2u;
    let digits = 11u - min(level / 4u, 11u);
    let index = (normalized & 0x7fffffffu) >> (31u - digits);
    let fraction = normalized << (digits + 1u);
    let i = base + data[base + level] + index;
    let a = data[i];
    let b = data[i + 1u];
    return f32(a + multiply_high(b-a, fraction)) / 4294967296.;
}

@fragment
fn fs_main(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let p = vec2i(position.xy);
    let size = textureDimensions(image);
    let x = u32(p.x) * 3u;
    let y = (size.x + u32(p.y)) * 3u;
    let lo = data[x+1u] + data[y+1u];
    let hi = data[x+2u] + data[y+2u] + select(0u, 1u, lo < data[x+1u]);
    if hi >= 0x40000000u || (hi == 0u && lo == 0u) {
        return textureLoad(image, p, 0);
    }
    let gap_lo = 0u - lo;
    let gap_hi = 0x40000000u - hi - select(0u, 1u, lo != 0u);
    if gap_hi == 0u && gap_lo <= 8192u { return textureLoad(image, p, 0); }
    let gain = displacement_gain(gap_hi, gap_lo, (size.x + size.y) * 3u);
    let delta = -gain * bitcast<vec2f>(vec2u(data[x], data[y]));
    let whole = vec2i(delta);
    return sample_offset(p, whole, delta - vec2f(whole), vec2i(size) - 1);
}
