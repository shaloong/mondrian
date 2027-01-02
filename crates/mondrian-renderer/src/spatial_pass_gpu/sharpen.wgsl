// A 16x16 tile with three pixels of support on all sides. Keep the
// horizontal result on chip, including six rows needed by the vertical pass.
struct Controls {
    weight: vec4f,
    gain: vec4f,
}
@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var destination: texture_storage_2d<rgba32float, write>;
@group(0) @binding(2) var<uniform> controls: Controls;

var<workgroup> tile: array<vec4f,484>;
var<workgroup> rows: array<vec4f,352>;

// Repeating the endpoint of a symmetric three-tap stencil after every
// iteration is equivalent to reflecting about the half-pixel boundary.
fn mirror(p: vec2i, size: vec2i) -> vec2i {
    let period = size * 2;
    let q = (p + period * 2) % period;
    return min(q, period - 1 - q);
}

@compute @workgroup_size(16,16)
fn sharpen(@builtin(workgroup_id) group: vec3u,
           @builtin(local_invocation_index) lane: u32,
           @builtin(global_invocation_id) id: vec3u) {
    let size = textureDimensions(source);
    let origin = vec2i(group.xy * 16u) - 3;
    for (var k = lane; k < 484u; k += 256u) {
        let p = origin + vec2i(i32(k % 22u),i32(k / 22u));
        let v = textureLoad(source, mirror(p,vec2i(size)),0);
        let alpha = clamp(v.a,0.,1.);
        tile[k] = vec4f(v.rgb * alpha,alpha);
    }
    workgroupBarrier();
    for (var k = lane; k < 352u; k += 256u) {
        let centre = (k / 16u) * 22u + k % 16u + 3u;
        var sum = tile[centre] * controls.weight.x;
        for (var i = 1u; i <= 3u; i++) {
            sum += (tile[centre-i] + tile[centre+i]) * controls.weight[i];
        }
        rows[k] = sum;
    }
    workgroupBarrier();
    if any(id.xy >= size) { return; }
    let centre = lane + 48u;
    var sum = rows[centre] * controls.weight.x;
    for (var i = 1u; i <= 3u; i++) {
        sum += (rows[centre-i*16u] + rows[centre+i*16u]) * controls.weight[i];
    }
    let pixel = textureLoad(source,id.xy,0);
    var result = pixel;
    if pixel.a > 0. && sum.a > 0. && controls.gain.x > 0. {
        result = vec4f(pixel.rgb + (pixel.rgb - sum.rgb / sum.a) * controls.gain.x,pixel.a);
    }
    textureStore(destination,id.xy,result);
}
