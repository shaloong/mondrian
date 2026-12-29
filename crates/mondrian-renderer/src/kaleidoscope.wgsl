// Packed by KaleidoscopeGrade::gpu_words. Scalar fields keep the span
// stride at nine words, with no implicit vec2 alignment padding.
struct Ramp {
    base_lo: u32,
    base_hi: u32,
    step_lo: u32,
    step_hi: u32,
}
struct Span {
    end: u32,
    x: Ramp,
    y: Ramp,
}
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var<storage, read> spans: array<Span>;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let vertices = array<vec2<f32>, 3>(vec2(-1., -1.), vec2(3., -1.), vec2(-1., 3.));
    return vec4(vertices[index], 0., 1.);
}

// Upper word of base + step * t, using t < 2^16. The low-word carry
// matters at integer texel boundaries, including for negative steps.
fn texel(ramp: Ramp, t: u32, length: u32) -> i32 {
    let partial = (ramp.step_lo & 65535u) * t;
    let carry = (((ramp.step_lo >> 16u) * t) + (partial >> 16u)) >> 16u;
    let lo = ramp.base_lo + ramp.step_lo * t;
    let hi = ramp.base_hi + ramp.step_hi * t + carry + select(0u, 1u, lo < ramp.base_lo);
    return clamp(bitcast<i32>(hi) >> 8u, 0, i32(length) - 1);
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let size = textureDimensions(image);
    let p = vec2<u32>(position.xy);
    let stride = arrayLength(&spans) / size.y;
    var start = 0u;
    var index = p.y * stride;
    let last = index + stride - 1u;
    while index < last && p.x >= spans[index].end {
        start = spans[index].end;
        index++;
    }
    let t = p.x - start;
    let xy = vec2(texel(spans[index].x, t, size.x), texel(spans[index].y, t, size.y));
    return textureLoad(image, xy, 0);
}
