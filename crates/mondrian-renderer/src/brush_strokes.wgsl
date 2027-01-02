// Coefficients are signed Q24. Each tap stores the biased Q48 x/y
// displacement as two low words followed by two high words.
struct Brush {
    count: u32,
    surface: u32,
    blend: f32,
    weight: f32,
    coefficients: vec4<i32>,
    offsets: array<vec4<u32>, 64>,
}

@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var<storage, read> brush: Brush;

// Form the signed product in two's complement. Each negative input
// contributes a correction of minus the other input in the upper word.
fn product(a: i32, b: i32) -> vec2<u32> {
    let x = bitcast<u32>(a);
    let y = bitcast<u32>(b);
    let upper = multiply_high(x, y) - select(0u, y, a < 0) - select(0u, x, b < 0);
    return vec2(x * y, upper);
}

fn jitter_pair(c: vec2<i32>, u: i32, v: i32) -> vec2<u32> {
    let a = product(c.x, u);
    let b = product(c.y, v);
    let low = a.x + b.x;
    return vec2(low, a.y + b.y + select(0u, 1u, low < a.x));
}

fn associated(p: vec2<i32>) -> vec4<f32> {
    let color = textureLoad(image, p, 0);
    let alpha = clamp(color.a, 0., 1.);
    return vec4(color.rgb * alpha, alpha);
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let p = vec2<i32>(position.xy);
    if brush.count == 0u { return textureLoad(image, p, 0); }
    let limit = vec2<i32>(textureDimensions(image)) - vec2(1);
    var low = vec2(0u);
    var high = vec2(0u);
    if any(brush.coefficients != vec4(0)) {
        let key = raster_key(p, brush.surface);
        let u = i32(mix_bits(key + 0x9e3779b9u) >> 8u) - 8388608;
        let v = i32(mix_bits(key + 0x85ebca6bu) >> 8u) - 8388608;
        let dx = jitter_pair(brush.coefficients.xy, u, v);
        let dy = jitter_pair(brush.coefficients.zw, u, v);
        low = vec2(dx.x, dy.x);
        high = vec2(dx.y, dy.y);
    }
    var sum = vec4(0.);
    for (var i = 0u; i < brush.count; i++) {
        let tap = brush.offsets[i];
        let carry = select(vec2(0u), vec2(1u), (tap.xy + low) < low);
        let shift = bitcast<vec2<i32>>(tap.zw + high + carry) >> vec2(16u);
        sum += associated(clamp(p + shift, vec2(0), limit));
    }
    var color = sum * brush.weight;
    if brush.blend > 0. { color += associated(p) * brush.blend; }
    let alpha = clamp(color.a, 0., 1.);
    if alpha <= 0. { return vec4(0.); }
    return vec4(color.rgb / alpha, alpha);
}
