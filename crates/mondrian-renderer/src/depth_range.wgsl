// Move tiny magnitudes into the normal range before differencing them.
// Integer decomposition also handles adapters that flush denormals in ALU.
fn scaled_magnitude(bits: u32) -> f32 {
    if bits < 0x800000u {
        return f32(bits) * exp2(-85.);
    }
    return bitcast<f32>(bits + (64u << 23u));
}

fn depth_difference(a: f32,b: f32) -> vec2f {
    let x = bitcast<u32>(a);
    let y = bitcast<u32>(b);
    let large = max(x & 0x7fffffffu,y & 0x7fffffffu);
    if large < 0x20000000u {
        let ax = scaled_magnitude(x & 0x7fffffffu);
        let by = scaled_magnitude(y & 0x7fffffffu);
        return vec2f(rounded(select(ax, -ax, (x >> 31u) != 0u) - select(by,-by,(y >> 31u) != 0u)), -64.);
    }
    if large > 0x5f800000u {
        return vec2f(rounded(rounded(a * exp2(-64.)) - rounded(b * exp2(-64.))),64.);
    }
    return vec2f(rounded(a-b),0.);
}

fn depth_ratio(n:vec2f,d:vec2f)->f32 {
    // Form a rounded mantissa quotient first, avoiding infinite estimates
    // on narrow level ranges and subnormal reciprocal estimates.
    let a = bitcast<u32>(n.x);
    let b = bitcast<u32>(d.x);
    let am = bitcast<f32>((a & 0x7fffffu) | 0x3f800000u);
    let bm = bitcast<f32>((b & 0x7fffffu) | 0x3f800000u);
    let value = bitcast<u32>(divide(am,bm));
    let exponent = i32(value>>23u) + i32((a>>23u)&255u) - i32((b>>23u)&255u) + i32(n.y - d.y);
    let sign = (a^b)&0x80000000u;
    if exponent > 254 { return bitcast<f32>(sign | 0x7f7fffffu); }
    if exponent < 1 { return 0.; }
    return bitcast<f32>(sign | (u32(exponent)<<23u) | (value & 0x7fffffu));
}
