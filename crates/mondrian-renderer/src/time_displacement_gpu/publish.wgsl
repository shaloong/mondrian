@group(0) @binding(0) var picture: texture_2d<f32>;
@group(0) @binding(1) var result: texture_storage_2d<rgba32float, write>;
@group(0) @binding(2) var<uniform> controls: vec4u;

@compute @workgroup_size(8,8)
fn publish(@builtin(global_invocation_id) id: vec3u) {
    if all(id.xy < controls.xy) {
        textureStore(result,id.xy,textureLoad(picture,id.xy,0));
    }
}
