// Exactly the pixel deltas used by the CPU, including mask and mesh placement.
@group(0) @binding(0) var source_image: texture_2d<f32>;
@group(0) @binding(1) var<storage, read> packed_mesh: array<u32>;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let triangle = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    return vec4<f32>(triangle[index], 0.0, 1.0);
}

fn get_offset(node: vec2<u32>) -> vec2<f32> {
    let tile = node / 32u;
    let slot = packed_mesh[tile.y * ((textureDimensions(source_image).x + 31u) / 32u) + tile.x];
    if slot == 0u {
        return vec2<f32>(0.0);
    }
    let local = node % 32u;
    let index = slot + (local.y * 32u + local.x) * 2u;
    return vec2<f32>(bitcast<f32>(packed_mesh[index]), bitcast<f32>(packed_mesh[index + 1u]));
}

fn source_associated(pixel: vec2<i32>) -> vec4<f32> {
    let texel = textureLoad(source_image, pixel, 0);
    let alpha = clamp(texel.a, 0.0, 1.0);
    return vec4<f32>(texel.rgb * alpha, alpha);
}

fn sample_source(pixel: vec2<f32>) -> vec4<f32> {
    let maximum = vec2<i32>(textureDimensions(source_image)) - vec2<i32>(1);
    let coordinate = clamp(pixel, vec2<f32>(0.0), vec2<f32>(maximum));
    let lo = vec2<i32>(floor(coordinate));
    let hi = min(lo + vec2<i32>(1), maximum);
    let weight = coordinate - vec2<f32>(lo);
    let top = mix(source_associated(lo), source_associated(vec2<i32>(hi.x, lo.y)), weight.x);
    let bottom = mix(source_associated(vec2<i32>(lo.x, hi.y)), source_associated(hi), weight.x);
    let associated = mix(top, bottom, weight.y);
    if associated.a <= 0.0 {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(associated.rgb / associated.a, associated.a);
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = floor(position.xy);
    let displacement = get_offset(vec2<u32>(pixel));
    if all(displacement == vec2<f32>(0.0)) {
        return textureLoad(source_image, vec2<i32>(pixel), 0);
    }
    return sample_source(pixel + displacement);
}
