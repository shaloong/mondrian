@group(0) @binding(0) var first_frame:texture_2d<f32>;
@group(0) @binding(1) var second_frame:texture_2d<f32>;
@group(0) @binding(2) var<storage,read> dense:MotionField;
@group(0) @binding(3) var<storage,read_write> samples:array<MotionSample>;

fn flow_node(slot:u32,index:u32) -> vec2u {return dense.nodes[index];}
fn flow_grid(slot:u32) -> vec2u {return dense.grid.xy;}
fn flow_header(slot:u32) -> vec4u {return dense.header;}

@compute @workgroup_size(8,8)
fn verify_warp(@builtin(global_invocation_id) id:vec3u) {
    let size=dense.header.xy;
    if any(id.xy>=size) {return;}
    let luma=vec3f(0.2126,0.7152,0.0722);
    let index=(id.z*size.y+id.y)*size.x+id.x;
    if id.z==0u {
        samples[index]=flow_warp(0u,0u,id.xy,textureLoad(first_frame,vec2i(id.xy),0),second_frame,luma);
    }else{
        samples[index]=flow_warp(0u,1u,id.xy,textureLoad(second_frame,vec2i(id.xy),0),first_frame,luma);
    }
}
