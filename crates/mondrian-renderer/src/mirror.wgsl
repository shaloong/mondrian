// See mirror/projection.rs. Each column and row contributes the signed
// whole-pixel parts in one word followed by two Q24 fractions.
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var<storage, read> data: array<u32>;

fn whole_pair(word: u32) -> vec2i {
    return vec2i(i32(word << 16u) >> 16u, i32(word) >> 16u);
}

@fragment
fn fs_main(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let p = vec2i(position.xy);
    let size = textureDimensions(image);
    let x = 1u + u32(p.x) * 3u;
    let y = 1u + (size.x + u32(p.y)) * 3u;
    let total = vec2u(data[x+1u], data[x+2u]) + vec2u(data[y+1u], data[y+2u]);
    let whole = whole_pair(data[x]) + whole_pair(data[y]) + vec2i(total >> vec2u(24u));
    let fraction = vec2i(total & vec2u(0xffffffu));
    let axis = data[0] & 1u;
    let positive = (data[0] & 2u) != 0u;
    let zero = whole[axis] == 0 && fraction[axis] == 0;
    if zero || positive != (whole[axis] >= 0) {
        return textureLoad(image, p, 0);
    }
    let base = p + whole;
    let limit = vec2i(size) - 1;
    let inside = (base >= vec2i(0)) & (base < limit);
    if all(select(vec2i(0), fraction, inside) == vec2i(0)) {
        return textureLoad(image, clamp(base, vec2i(0), limit), 0);
    }
    let result = bilinear(base, fraction, limit);
    let alpha = clamp(result.a, 0., 1.);
    if alpha <= 0. { return vec4f(0.); }
    return vec4f(result.rgb / alpha, alpha);
}
