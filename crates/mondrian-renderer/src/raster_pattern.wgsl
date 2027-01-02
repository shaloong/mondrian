@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let vertices = array<vec2<f32>, 3>(vec2(-1., -1.), vec2(3., -1.), vec2(-1., 3.));
    return vec4(vertices[index], 0., 1.);
}

fn mix_bits(seed: u32) -> u32 {
    var v = seed;
    v = (v ^ (v >> 16u)) * 0x7feb352du;
    v = (v ^ (v >> 15u)) * 0x846ca68bu;
    return v ^ (v >> 16u);
}

// Upper 32 bits of the exact unsigned product using four 16-bit limbs.
fn multiply_high(a: u32, b: u32) -> u32 {
    let ah = a >> 16u;
    let al = a & 65535u;
    let bh = b >> 16u;
    let bl = b & 65535u;
    let partial = ah * bl + ((al * bl) >> 16u);
    let middle = al * bh + (partial & 65535u);
    return ah * bh + (partial >> 16u) + (middle >> 16u);
}

fn raster_key(p: vec2<i32>, index: u32) -> u32 {
    return u32(p.x) * 0x1b873593u + u32(p.y) * 0xcc9e2d51u + index * 0x7feb352du;
}
