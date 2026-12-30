// The CPU emits one immutable display packet for either executor.
struct Controls {
    // Width of one texel in physical units, stroke radius, dark border.
    brush: vec4f,
    // Ring radius, tiles per row, words per tile, tile edge.
    grid: vec4f,
}
struct Mark {
    ends: vec4f,
    axis: vec4f,
    color: vec4f,
}

@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var output_image: texture_storage_2d<rgba32float, write>;
@group(0) @binding(2) var<uniform> c: Controls;
@group(0) @binding(3) var<storage, read_write> marks: array<Mark>;
@group(0) @binding(4) var<storage, read_write> masks: array<u32>;

// Force storage precision before addition/subtraction. Fusing the two
// products in a long almost-parallel segment moves its antialiased edge.
fn normal(v: f32) -> f32 {
    return select(v, 0., bitcast<u32>(abs(v)) < 0x800000u);
}
fn normal4(v: vec4f) -> vec4f {
    return select(v, vec4f(0.), bitcast<vec4u>(abs(v)) < vec4u(0x800000u));
}
fn normal2(v: vec2f) -> vec2f { return normal4(vec4f(v, 0., 0.)).xy; }

fn over(top: vec4f, under: vec4f) -> vec4f {
    return top + normal4(under * (1. - top.a));
}
fn length_squared(p: vec2f) -> f32 {
    let terms = normal2(p * p);
    return terms.x + terms.y;
}
fn distance_squared(p: vec2f, mark: Mark) -> f32 {
    let v = p - mark.ends.xy;
    let axis = mark.axis.xy;
    let d = normal2(v * axis);
    let t = d.x + d.y;
    if t <= 0. { return length_squared(v); }
    if t >= mark.axis.z { return length_squared(p - mark.ends.zw); }
    let terms = normal2(v * axis.yx);
    let offset = terms.x - terms.y;
    return normal(offset * offset);
}

@compute @workgroup_size(8, 8)
fn paint(@builtin(global_invocation_id) tid: vec3u) {
    let pos = tid.xy;
    if any(pos >= textureDimensions(source)) { return; }
    let base = textureLoad(source, pos, 0);
    let p = normal2((vec2f(pos) + vec2f(0.5)) * c.brush.xy);
    let tile = pos / u32(c.grid.w);
    let words = u32(c.grid.z);
    let first = (tile.y * u32(c.grid.y) + tile.x) * words;
    var layers = vec4f(0.);
    var ink = vec4f(0.);
    var group_id = -1.;
    for (var wi = 0u; wi < words; wi++) {
        var bits = masks[first + wi];
        while bits != 0u {
            let mark = marks[32u * wi + firstTrailingBit(bits)];
            bits &= bits - 1u;
            let d = rounded_sqrt(distance_squared(p, mark));
            var dist = d;
            if mark.axis.w >= 10. {
                dist = min(abs(d - c.grid.x), d - normal(0.4 * c.brush.z));
            }
            let coverage = c.brush.z + 0.5 - dist;
            let outline = normal(clamp(coverage + c.brush.w, 0., 1.) * mark.color.a);
            if outline <= 0. { continue; }
            if mark.axis.w != group_id {
                layers = over(ink, layers);
                ink = vec4f(0.);
                group_id = mark.axis.w;
            }
            let color = normal(clamp(coverage, 0., 1.) * mark.color.a);
            ink = max(ink, vec4f(mark.color.rgb * color, outline));
        }
    }
    let brush = over(ink, layers);
    if brush.a <= 0. {
        textureStore(output_image, pos, base);
        return;
    }
    let remain = normal(clamp(base.a, 0., 1.) * (1. - brush.a));
    let alpha = brush.a + remain;
    let rgb = brush.rgb + normal4(base * remain).rgb;
    textureStore(output_image, pos, vec4f(divide(rgb.x, alpha), divide(rgb.y, alpha), divide(rgb.z, alpha), alpha));
}
