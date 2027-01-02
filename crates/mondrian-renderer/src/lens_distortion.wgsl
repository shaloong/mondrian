// Projection packet from lens_distortion/projection.rs.
struct Lens {
    first: u32,
    last: u32,
    segments: u32,
    taps: u32,
    centre: vec2<f32>,
    horizon: u32,
    reserved: u32,
    data: array<vec4<u32>>,
}

@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var<storage, read> lens: Lens;

// Subtract both squared contributions from one in Q62. A nonpositive
// remainder is beyond the first pole and saturates in the same direction.
fn remainder_bits(x: vec2<u32>, y: vec2<u32>) -> u32 {
    let low = x.x + y.x;
    let high = x.y + y.y + select(0u, 1u, low < x.x);
    if high >= 1073741824u { return 0u; }
    let lo = 0u - low;
    let hi = 1073741824u - high - select(0u, 1u, low != 0u);
    var e = 0u;
    var bits = 0u;
    if hi == 0u {
        e = 31u - countLeadingZeros(lo);
        if e < 25u {
            bits = lo << (25u - e);
        } else {
            bits = lo >> (e - 25u);
        }
    } else {
        e = 63u - countLeadingZeros(hi);
        if e < 57u {
            bits = (hi << (57u - e)) | (lo >> (e - 25u));
        } else {
            bits = hi >> (e - 57u);
        }
    }
    return ((e + 65u) << 25u) | (bits & 33554431u);
}

fn curve_key(x: vec2<u32>, y: vec2<u32>) -> u32 {
    if lens.horizon != 0u { return remainder_bits(x, y); }
    return bitcast<u32>(bitcast<f32>(x.x) + bitcast<f32>(y.x)) << 1u;
}

// Interpolate signed mantissas before applying their shared exponent.
fn evaluate(segment: vec4<u32>, key: u32) -> f32 {
    let slope = bitcast<i32>(segment.y);
    let step = i32(multiply_high(u32(abs(slope)), key << 18u));
    return f32(bitcast<i32>(segment.x) + select(step, -step, slope < 0)) * bitcast<f32>(segment.z);
}

fn sample_at(anchor: vec2<f32>, offset: vec2<f32>, limit: vec2<i32>) -> vec4<f32> {
    let a = clamp(anchor, vec2(-134217728.), vec2(134217728.));
    let b = clamp(offset, vec2(-134217728.), vec2(134217728.));
    let f = vec2<i32>((a - trunc(a)) * 16777216.) + vec2<i32>((b - trunc(b)) * 16777216.);
    let base = vec2<i32>(a) + vec2<i32>(b) + (f >> vec2(24u));
    return bilinear(base, f & vec2(16777215), limit);
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let p = vec2<u32>(position.xy);
    if lens.taps == 0u { return textureLoad(image, p, 0); }
    let dims = textureDimensions(image);
    var sum = vec4(0.);
    for (var j = 0u; j < lens.taps; j++) {
        let y = lens.data[lens.segments + (dims.x + p.y) * lens.taps + j];
        for (var i = 0u; i < lens.taps; i++) {
            let x = lens.data[lens.segments + p.x * lens.taps + i];
            let key = clamp(curve_key(x.xy, y.xy), lens.first, lens.last) - lens.first;
            let segment = lens.data[key >> 14u];
            let gain = evaluate(segment, key);
            let sub = select(vec2(0.), vec2<f32>(f32(i), f32(j)) * 0.5 - vec2(0.25), lens.taps == 2u);
            let anchor = select(vec2<f32>(p) + sub, lens.centre, segment.w != 0u);
            sum += sample_at(anchor, bitcast<vec2<f32>>(vec2(x.z, y.z)) * gain, vec2<i32>(dims) - vec2(1));
        }
    }
    let v = sum / f32(lens.taps * lens.taps);
    if v.a <= 0. { return vec4(0.); }
    return vec4(v.rgb / v.a, v.a);
}
