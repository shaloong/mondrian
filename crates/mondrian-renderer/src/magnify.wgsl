// Each row or column has one associated footprint and four geometry words.
// MagnifyGrade::projection_packet builds the same tables for CPU and GPU.
struct Record {
    taps: vec4u,
    edge: vec4u,
}
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var<storage, read> projection: array<Record>;

// The magnifier admits the channel modes and the two luminance comparisons.
fn blend_lum(color: vec3<f32>) -> f32 {
    return 0.299 * color.r + 0.587 * color.g + 0.114 * color.b;
}
fn blend_channel(mode: u32, base: f32, blend: f32) -> f32 {
    if (mode == 2u) { return base * blend; }
    if (mode == 3u) { return 1.0 - (1.0 - base) * (1.0 - blend); }
    if (mode == 4u) {
        return select(1.0 - 2.0 * (1.0 - base) * (1.0 - blend), 2.0 * base * blend, base <= 0.5);
    }
    if (mode == 5u) { return min(base, blend); }
    if (mode == 6u) { return max(base, blend); }
    if (mode == 7u) {
        if (blend >= 0.999) { return 1.0; }
        return clamp(base / (1.0 - blend), 0.0, 1.0);
    }
    if (mode == 8u) {
        if (blend <= 0.001) { return 0.0; }
        return clamp(1.0 - (1.0 - base) / blend, 0.0, 1.0);
    }
    if (mode == 9u) {
        return select(1.0 - 2.0 * (1.0 - base) * (1.0 - blend), 2.0 * base * blend, blend <= 0.5);
    }
    if (mode == 10u) {
        if (blend <= 0.5) { return base - (1.0 - 2.0 * blend) * base * (1.0 - base); }
        var curved = ((16.0 * base - 12.0) * base + 4.0) * base;
        if (base > 0.25) { curved = sqrt(base); }
        return base + (2.0 * blend - 1.0) * (curved - base);
    }
    if (mode == 11u) { return abs(base - blend); }
    if (mode == 12u) { return base + blend - 2.0 * base * blend; }
    if (mode == 13u) { return clamp(base - blend, 0.0, 1.0); }
    if (mode == 16u) { return clamp(base + blend - 1.0, 0.0, 1.0); }
    if (mode == 17u) { return clamp(base + blend, 0.0, 1.0); }
    if (mode == 18u) {
        if (blend <= 0.5) {
            if (blend <= 0.001) { return 0.0; }
            return clamp(1.0 - (1.0 - base) / (2.0 * blend), 0.0, 1.0);
        }
        if (blend >= 0.999) { return 1.0; }
        return clamp(base / (2.0 * (1.0 - blend)), 0.0, 1.0);
    }
    if (mode == 19u) { return clamp(base + 2.0 * blend - 1.0, 0.0, 1.0); }
    if (mode == 20u) { return select(max(base, 2.0 * (blend - 0.5)), min(base, 2.0 * blend), blend <= 0.5); }
    if (mode == 21u) { return select(1.0, 0.0, base + blend < 1.0); }
    if (mode == 22u) {
        if (blend <= 0.001) { return 1.0; }
        return clamp(base / blend, 0.0, 1.0);
    }
    return blend;
}

fn blend_rgb(mode: u32, base: vec3<f32>, blend: vec3<f32>) -> vec3<f32> {
    if (mode == 14u) { return select(base, blend, blend_lum(blend) < blend_lum(base)); }
    if (mode == 15u) { return select(base, blend, blend_lum(blend) > blend_lum(base)); }
    return vec3<f32>(
        blend_channel(mode, base.r, blend.r),
        blend_channel(mode, base.g, blend.g),
        blend_channel(mode, base.b, blend.b),
    );
}

fn lens_opacity(p: vec2u, column: Record, row: Record) -> f32 {
    let header = projection[0];
    let feather = bitcast<f32>(header.taps.w);
    let controls = bitcast<vec4f>(header.edge);
    let opacity = controls.x;
    var inset = 0.;
    if header.taps.x != 0u {
        inset = min(bitcast<f32>(column.edge.x), bitcast<f32>(row.edge.x));
    } else {
        if p.x < row.edge.x || p.x >= row.edge.y { return 0.; }
        if feather == 0. { return opacity; }
        // Use the two row intersections to avoid subtracting near-equal
        // radii. The two clipped endpoint distances preserve fractional rims.
        let left = f32(p.x-row.edge.x) * controls.y + bitcast<f32>(row.edge.z);
        let right = f32(row.edge.y-1u-p.x) * controls.y + bitcast<f32>(row.edge.w);
        let dx = bitcast<f32>(column.edge.x);
        let dy = (f32(p.y)-controls.w) * controls.z;
        inset = left * right / (bitcast<f32>(header.taps.z) + sqrt(dx*dx+dy*dy));
    }
    if inset <= 0. { return 0.; }
    if inset >= feather { return opacity; }
    let t = inset / feather;
    return opacity * (t*t*(3.-2.*t));
}

@fragment
fn fs_main(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let p = vec2u(position.xy);
    let layout_info = projection[1].edge.yzw;
    let source_p = vec2i(p) - vec2i(layout_info.yz);
    var base = vec4f(0.);
    if all(source_p >= vec2i(0)) && all(source_p < vec2i(textureDimensions(image))) {
        base = textureLoad(image,source_p,0);
    }
    let column = projection[1u+p.x];
    let row = projection[1u+layout_info.x+p.y];
    let blend_opacity = lens_opacity(p,column,row);
    if blend_opacity <= 0. { return base; }
    var sum = vec4f(0.);
    for (var j = 0u; j < 3u; j++) {
        let wy = bitcast<f32>(row.taps[j+1u]);
        if wy == 0. { continue; }
        for (var i = 0u; i < 3u; i++) {
            let wx = bitcast<f32>(column.taps[i+1u]);
            if wx == 0. { continue; }
            let source = textureLoad(image,vec2u(column.taps.x+i,row.taps.x+j),0);
            let alpha = clamp(source.a,0.,1.);
            sum += vec4f(source.rgb*alpha,alpha) * (wx*wy);
        }
    }
    if sum.a <= 0. { return base; }
    let coverage = min(sum.a,1.);
    let magnified = vec4f(sum.rgb/coverage, coverage);
    let base_alpha = clamp(base.a, 0.0, 1.0);
    let magnified_alpha = clamp(magnified.a * blend_opacity, 0.0, 1.0);
    if (magnified_alpha <= 0.0) {
        return base;
    }
    if (base_alpha <= 0.0) {
        return vec4<f32>(magnified.rgb, magnified_alpha);
    }
    let mode = projection[0].taps.y;
    let blended = blend_rgb(mode, base.rgb, magnified.rgb);
    let out_alpha = magnified_alpha + base_alpha * (1.0 - magnified_alpha);
    if (out_alpha <= 0.0) {
        return vec4<f32>(0.0);
    }
    let out_rgb =
        (blended * magnified_alpha + base.rgb * base_alpha * (1.0 - magnified_alpha)) / out_alpha;
    return vec4<f32>(out_rgb, out_alpha);
}
