// The host projects both sides once. Record 0 chooses the dominant axis,
// 1 and 2 contain the inverse footprints, and the rest encode scanlines.
struct Record {
    first: vec4u,
    second: vec4u,
}
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var<storage, read> projection: array<Record>;

fn edge_coverage(edge: vec4u, k: u32) -> f32 {
    if k < edge.x { return 0.; }
    if k == edge.x { return bitcast<f32>(edge.y); }
    if k == edge.x + 1u { return bitcast<f32>(edge.z); }
    return 1.;
}

@fragment
fn fs_main(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let header = projection[0].first;
    let p = vec2u(position.xy);
    if header.z == 2u { return textureLoad(image, p, 0); }
    let dims = textureDimensions(image);
    let axis = header.x;
    let row = projection[3u + p[1u - axis]];
    var sum = vec4f(0.);
    for (var side = 0u; side < 2u; side++) {
        let k = select(dims[axis] - 1u - p[axis], p[axis], header.y == side);
        let edge = select(row.first, row.second, side == 1u);
        let area = edge_coverage(edge, k);
        if area == 0. { continue; }
        let plan = projection[1u + side];
        let origin = vec2i(p) + bitcast<vec2i>(plan.first.xy);
        for (var tap = 0u; tap < 4u; tap++) {
            let weight = bitcast<f32>(plan.second[tap]) * area;
            if weight == 0. { continue; }
            var q = origin + vec2i(i32(tap % 2u), i32(tap / 2u));
            if header.z == 0u {
                q = clamp(q, vec2i(0), vec2i(dims) - vec2i(1));
            } else if any(q < vec2i(0)) || any(q >= vec2i(dims)) {
                continue;
            }
            let texel = textureLoad(image, q, 0);
            let alpha = clamp(texel.a, 0., 1.);
            sum += vec4f(texel.rgb * alpha, alpha) * weight;
        }
    }
    let alpha = clamp(sum.a, 0., 1.);
    if alpha == 0. { return vec4f(0.); }
    return vec4f(sum.rgb / alpha, alpha);
}
