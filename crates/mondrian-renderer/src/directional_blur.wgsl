// The first pair holds the count and centre weight. All other records
// represent both signs of an integer offset. The weights integrate the
// bilinear basis along the entire exposure, including fractional endpoints.
@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var<storage, read> kernel: array<vec2u>;

fn associated(p: vec2i, limit: vec2i) -> vec4f {
    let pixel = textureLoad(source, clamp(p, vec2i(0), limit), 0);
    let alpha = clamp(pixel.a, 0., 1.);
    return vec4f(pixel.rgb * alpha, alpha);
}

@fragment
fn fs_main(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let centre = vec2i(position.xy);
    let limit = vec2i(textureDimensions(source)) - vec2i(1);
    let count = kernel[0].x;
    var sum = associated(centre, limit) * bitcast<f32>(kernel[0].y);
    // Keep reductions short, in the same order as the host.
    for (var first = 1u; first <= count; first += 32u) {
        var partial = vec4f(0.);
        let end = min(first + 32u, count + 1u);
        for (var i = first; i < end; i++) {
            let pair = kernel[i];
            let delta = vec2i(i32(pair.x & 65535u), bitcast<i32>(pair.x) >> 16u);
            let left = associated(centre - delta, limit);
            let right = associated(centre + delta, limit);
            partial += (left + right) * bitcast<f32>(pair.y);
        }
        sum += partial;
    }
    let alpha = clamp(sum.a, 0., 1.);
    if alpha <= 0. { return vec4f(0.); }
    return vec4f(sum.rgb / alpha, alpha);
}
