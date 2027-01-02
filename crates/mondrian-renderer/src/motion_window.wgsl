struct Exposure {
    flags:vec4u, // phase or axis count, branch bit, initialize, commit
    color:vec4f, // motion guide weights and sample count or gain
    phases:array<vec4f,4>, // shutter times or inverse-model thresholds
    bounds:vec4u, // pixel-center window [left,top,right,bottom)
    warp:vec4u, // tolerance squared (f32), one-sided, nearest, flow display
    mask_luma:vec4f, // working-space Y row, padded to match the host controls
}
@group(0) @binding(0) var center_frame:texture_2d<f32>;
@group(0) @binding(1) var origin_frame:texture_2d<f32>;
@group(0) @binding(2) var endpoint_frame:texture_2d<f32>;
@group(0) @binding(3) var accumulation:texture_2d<f32>;
@group(0) @binding(4) var output_frame:texture_storage_2d<rgba32float,write>;
@group(0) @binding(5) var<storage,read> dense:MotionField;
@group(0) @binding(6) var<storage,read_write> stopped:atomic<u32>;
@group(0) @binding(7) var<uniform> exposure:Exposure;

fn flow_node(slot:u32,index:u32)->vec2u{return dense.nodes[index];}
fn flow_grid(slot:u32)->vec2u{return dense.grid.xy;}
fn flow_header(slot:u32)->vec4u{return dense.header;}
