struct Shadow {
    shift: vec4<f32>,
    tint: vec4<f32>,
    kernel: vec4<f32>,
};
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var auxiliary: texture_2d<f32>;
@group(0) @binding(2) var<uniform> s: Shadow;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let vertices = array<vec2<f32>,3>(vec2(-1., -1.), vec2(3., -1.), vec2(-1., 3.));
    return vec4(vertices[index], 0., 1.);
}

fn coverage(q: vec2<i32>) -> f32 {
    if (any(q < vec2(0)) || any(q >= vec2<i32>(textureDimensions(image)))) { return 0.; }
    return clamp(textureLoad(image, q, 0).a, 0., 1.);
}

fn shifted(q: vec2<i32>) -> f32 {
    let xy = vec2<f32>(q) - s.shift.xy;
    let cell = vec2<i32>(floor(xy));
    let f = fract(xy);
    let a = mix(coverage(cell), coverage(cell + vec2(1,0)), f.x);
    let b = mix(coverage(cell + vec2(0,1)), coverage(cell + vec2(1,1)), f.x);
    return mix(a, b, f.y) * s.shift.z;
}

@fragment
fn fs_shift(@builtin(position) position: vec4<f32>) -> @location(0) f32 {
    return shifted(vec2<i32>(position.xy));
}

// The signed block length selects orientation. One selects the direct
// horizontal window, and -1 the direct vertical window.
fn axis_order(q: vec2<i32>) -> vec2<i32> {
    return select(q, q.yx, s.kernel.w < 0.);
}

fn at(x: i32, row: i32) -> f32 {
    return textureLoad(image, axis_order(vec2(x, row)), 0).r;
}

@fragment
fn fs_blocks(@builtin(position) position: vec4<f32>) -> @location(0) f32 {
    let q = axis_order(vec2<i32>(position.xy));
    let block = i32(abs(s.kernel.w));
    var sum = 0.;
    for (var i = 0; i < block; i++) { sum += at(q.x * block + i, q.y); }
    return sum;
}

@fragment
fn fs_axis(@builtin(position) position: vec4<f32>) -> @location(0) f32 {
    let q = axis_order(vec2<i32>(position.xy));
    let count = axis_order(vec2<i32>(textureDimensions(image))).x;
    let whole = i32(s.kernel.x);
    let lo = q.x - whole;
    let hi = q.x + whole + 1;
    let end = min(hi, count);
    let block = i32(abs(s.kernel.w));
    var i = max(0, lo);
    var acc = 0.;
    if (block > 1) {
        let first = (i + block - 1) / block;
        let last = end / block;
        let stop = min(first * block, end);
        for (; i < stop; i++) { acc += at(i, q.y); }
        for (var j = first; j < last; j++) {
            acc += textureLoad(auxiliary, axis_order(vec2(j,q.y)), 0).r;
        }
        i = max(i, last * block);
    }
    for (; i < end; i++) { acc += at(i, q.y); }
    if (s.kernel.y > 0.) {
        if (lo > 0) { acc += s.kernel.y * at(lo - 1, q.y); }
        if (hi < count) { acc += s.kernel.y * at(hi, q.y); }
    }
    return acc * s.kernel.z;
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let q = vec2<i32>(position.xy);
    let base = textureLoad(image, q, 0);
    if (s.tint.w > 0.) { return base; }
    var shade: f32;
    if (s.kernel.x > 0. || s.kernel.y > 0.) {
        shade = clamp(textureLoad(auxiliary, q, 0).r, 0., 1.);
    } else {
        shade = shifted(q);
    }
    if (s.shift.w > 0.) {
        if (shade <= 0.) { return vec4(0.); }
        return vec4(s.tint.rgb, shade);
    }
    let a = clamp(base.a, 0., 1.);
    let under = shade * (1. - a);
    let out_alpha = a + under;
    if (out_alpha <= 1.1920928955078125e-7) { return vec4(0.); }
    return vec4((base.rgb * a + s.tint.rgb * under) / out_alpha, out_alpha);
}
