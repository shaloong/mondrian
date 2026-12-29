@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var<storage, read> indices: array<u32>;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let vertices = array<vec2<f32>, 3>(vec2(-1., -1.), vec2(3., -1.), vec2(-1., 3.));
    return vec4(vertices[index], 0., 1.);
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let p = vec2<u32>(position.xy);
    let col = indices[p.x];
    let row = indices[textureDimensions(image).x + p.y];
    return textureLoad(image, vec2<u32>(col, row), 0);
}
