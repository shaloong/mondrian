@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var<storage, read> data: array<u32>;

fn associated(p: vec2i) -> vec4f {
    let pixel = textureLoad(image, p, 0);
    let alpha = clamp(pixel.a, 0., 1.);
    return vec4f(pixel.rgb * alpha, alpha);
}

fn sample_offset(p: vec2i, whole: vec2i, fraction: vec2f, limit: vec2i) -> vec4f {
    let a = clamp(p + whole, vec2i(0), limit);
    let b = clamp(a + select(vec2i(1), vec2i(-1), fraction < vec2f(0.)), vec2i(0), limit);
    let f = abs(fraction);
    let top = associated(a) * (1.-f.x) + associated(vec2i(b.x, a.y)) * f.x;
    let bottom = associated(vec2i(a.x, b.y)) * (1.-f.x) + associated(b) * f.x;
    let sample = top * (1.-f.y) + bottom * f.y;
    let alpha = clamp(sample.a, 0., 1.);
    if alpha <= 0. { return vec4f(0.); }
    return vec4f(sample.rgb / alpha, alpha);
}
