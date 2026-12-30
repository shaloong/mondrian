// Each interval occupies three vec4i. Record zero carries tap count,
// full-width seed, integer centre and the scale of the translation.
struct Arc {
    base: vec4i,
    linear: vec4i,
    quadratic: vec4i,
}
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var<storage, read> arcs: array<Arc>;

fn phase_key(seed: u32, p: vec2u) -> u32 {
    var hash = seed + p.x * 0x9E3779B9u + p.y * 0x85EBCA6Bu;
    hash ^= hash >> 16u;
    hash *= 0x7FEB352Du;
    hash ^= hash >> 15u;
    return (hash >> 8u) & 65535u;
}

fn coefficients(index: u32, key: u32) -> vec4i {
    var cell = index;
    var bits = 10u;
    while arcs[cell].base.x == 2147483647 {
        bits -= 1u;
        cell = u32(arcs[cell].base.y) + ((key >> bits) & 1u);
    }
    let arc = arcs[cell];
    let u = i32(key & ((1u << bits) - 1u));
    let rounding = vec4i(i32((1u << bits) >> 1u));
    let slope = arc.linear + ((arc.quadratic * u + rounding) >> vec4u(bits));
    return arc.base + ((slope * u + rounding) >> vec4u(bits));
}

// Exact signed Q29 times an integer pixel delta, truncated to Q24.
// Signed low limbs keep each partial product within i32 on wide grids.
fn product(a: i32, delta: vec2i) -> vec4i {
    let lo = (a << 16u) >> 16u;
    let hi = ((a - lo) >> 16u) * delta;
    return vec4i(hi >> vec2u(13u),
        ((hi & vec2i(8191)) << vec2u(11u)) + ((lo * delta) >> vec2u(5u)));
}

@fragment
fn fs_main(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let p = vec2i(position.xy);
    let controls = arcs[0].base;
    let taps = u32(controls.x);
    if taps == 0u { return textureLoad(image, p, 0); }
    let delta = p - controls.zw;
    let shift = u32(arcs[0].linear.x);
    let jitter = phase_key(bitcast<u32>(controls.y), vec2u(p));
    let first = 1u + (jitter >> 10u) * taps;
    let key = min(jitter, 65535u - jitter);
    let limit = vec2i(textureDimensions(image)) - vec2i(1);
    var sum = vec4f(0.);
    for (var i = 0u; i < taps; i++) {
        let coeff = coefficients(first + i, key);
        let a = product(coeff.x, delta);
        let b = product(coeff.y, delta.yx);
        let d = a + b * vec4i(-1, 1, -1, 1);
        let f = d.zw + ((coeff.zw << vec2u(shift)) & vec2i(16777215));
        let base = p + d.xy + (coeff.zw >> vec2u(24u - shift)) + (f >> vec2u(24u));
        sum += bilinear(base, f & vec2i(16777215), limit);
    }
    let v = sum * (1. / f32(taps));
    if v.a <= 0. { return vec4f(0.); }
    let alpha = min(1., v.a);
    return vec4f(v.rgb / alpha, alpha);
}
