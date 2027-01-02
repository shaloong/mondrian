// One write per requested pixel, on the exact source grid. There is no
// re-quantization, interpolation or alpha conversion at a scatter boundary.
@group(0) @binding(0) var picture: texture_2d<f32>;
@group(0) @binding(1) var result: texture_storage_2d<rgba32float, write>;
@group(0) @binding(2) var<uniform> controls: vec4u;
@group(0) @binding(3) var<storage,read_write> indices: array<u32>;

@compute @workgroup_size(256)
fn scatter(@builtin(global_invocation_id) id: vec3u) {
    if id.x >= controls.x { return; }
    let linear = indices[id.x];
    let p = vec2u(linear % controls.y, linear / controls.y);
    textureStore(result,p,textureLoad(picture,p,0));
}
