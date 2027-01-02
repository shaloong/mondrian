// Header and oriented edge profiles are produced by SimpleWireRemovalGrade.
@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var<storage,read> data: array<u32>;
@group(0) @binding(2) var stage_sample: texture_2d<f32>;

fn associated(p: vec4<f32>) -> vec4<f32> {
    let a = clamp(p.a, 0., 1.);
    return vec4(p.rgb * a, a);
}

fn straight(p: vec4<f32>) -> vec4<f32> {
    let a = clamp(p.a, 0., 1.);
    if a <= 0. { return vec4(0.); }
    return vec4(p.rgb / a, a);
}

fn between(a: vec4<f32>, b: vec4<f32>, w: f32) -> vec4<f32> {
    return a * (1. - w) + b * w;
}

// Keep displacement fractions independent of absolute texel positions.
fn tap(p: vec2<i32>, i: u32) -> vec4<f32> {
    let base = p + bitcast<vec2<i32>>(vec2(data[i], data[i + 1u]));
    let frac = bitcast<vec2<f32>>(vec2(data[i + 2u], data[i + 3u]));
    let limit = vec2<i32>(textureDimensions(source)) - 1;
    let a = clamp(base, vec2(0), limit);
    let b = clamp(base + 1, vec2(0), limit);
    let top = between(associated(textureLoad(source, a, 0)),
                      associated(textureLoad(source, vec2(b.x, a.y), 0)), frac.x);
    let bottom = between(associated(textureLoad(source, vec2(a.x, b.y), 0)),
                         associated(textureLoad(source, b, 0)), frac.x);
    return between(top, bottom, frac.y);
}

fn ramp(i: u32, x: u32, reverse: bool) -> f32 {
    let begin = data[i];
    let end = data[i + 1u];
    if x < begin || x >= end { return 0.; }
    let d = select(x - begin, end - 1u - x, reverse);
    let count = data[i + 2u];
    if d >= count { return 1.; }
    if d + 1u == count { return bitcast<f32>(data[i + 4u]); }
    return min(1., bitcast<f32>(data[i + 3u]) + f32(d) * bitcast<f32>(data[4]));
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let p = vec2<i32>(position.xy);
    let current = textureLoad(source, p, 0);
    if data[0] == 0u { return current; }
    let axis = data[2];
    let x = u32(p[axis]);
    let line = 16u + 10u * u32(p[1u - axis]);
    let right = x >= data[line + 1u];
    let weight = ramp(select(line, line + 5u, right), x, right);
    if weight == 0. { return current; }

    let mode = data[1];
    if mode == 0u { return straight(associated(current) * (1. - weight)); }
    if mode == 1u {
        let shifted = textureLoad(stage_sample, p, 0);
        if weight == 1. { return shifted; }
        return straight(between(associated(current), associated(shifted), weight));
    }
    let positive = tap(p, 8u);
    let negative = tap(p, 12u);
    let opposite = select(positive, negative, right == (data[3] != 0u));
    let replacement = between(between(positive, negative, 0.5), opposite, bitcast<f32>(data[5]));
    return straight(between(associated(current), replacement, weight));
}
