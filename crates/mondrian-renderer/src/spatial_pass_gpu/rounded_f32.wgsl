// Make each product observable at f32 precision before addition. This
// prevents contraction across a tap and canonicalizes negative zero.
fn rounded(v: f32) -> f32 {
    return select(v, 0., bitcast<u32>(v) == 0x80000000u);
}
fn rounded4(v: vec4f) -> vec4f {
    return select(v, vec4f(0.), bitcast<vec4u>(v) == vec4u(0x80000000u));
}

fn mantissa(bits: u32) -> u32 {
    return (bits & 0x7fffffu) | 0x800000u;
}

// Reconstruct the remainder in units of the candidate's last bit. Products
// cancel modulo 2^32 because the native estimate is within a few ULPs.
// A one-bit error becomes visible after dividing by very small coverage.
fn divide(a: f32, b: f32) -> f32 {
    let estimate = a / b;
    let num = bitcast<u32>(abs(a));
    let den = bitcast<u32>(b);
    var bits = bitcast<u32>(abs(estimate));
    if min(min(num,den),bits) < 0x800000u || bits >= 0x7f800000u { return estimate; }
    let d = mantissa(den);
    for (var i = 0u; i < 2u; i++) {
        let shift = 150u + (num >> 23u) - (den >> 23u) - (bits >> 23u);
        let m = mantissa(bits);
        let remainder = bitcast<i32>((mantissa(num) << shift) - m * d);
        let down = remainder < 0;
        let gap = u32(abs(remainder)) * select(2u, 4u, down && m == 0x800000u);
        if gap < d || (gap == d && (bits & 1u) == 0u) { break; }
        bits += select(1u, 0xffffffffu, down);
    }
    return bitcast<f32>(bits | (bitcast<u32>(a) & 0x80000000u));
}

fn rounded_sqrt(square: f32) -> f32 {
    if square == 0. { return 0.; }
    let input = bitcast<u32>(square);
    var bits = bitcast<u32>(sqrt(square));
    // A native reciprocal square root followed by multiplication may
    // miss by more than one ULP. Recheck the remainder after each step,
    // including across the power-of-two boundary where the spacing halves.
    for (var i = 0u; i < 3u; i++) {
        let shift = 150u + (input >> 23u) - 2u * (bits >> 23u);
        let m = mantissa(bits);
        let rem = bitcast<i32>((mantissa(input) << shift) - m * m);
        if rem > i32(m) {
            bits++;
        } else if rem <= -i32(select(m, m >> 1u, m == 0x800000u)) {
            bits--;
        } else {
            break;
        }
    }
    return bitcast<f32>(bits);
}
