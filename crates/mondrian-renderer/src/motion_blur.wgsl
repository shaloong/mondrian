struct Exposure {
    flags:vec4u, // phase count, branch bit, initialize, commit
    color:vec4f, // luminance and total sample count
    phases:array<vec4f,4>,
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

fn associate_pixel(p:vec4f)->vec4f{
    let alpha=max(p.w,0.);
    return vec4f(rounded4(p*alpha).xyz,alpha);
}
fn fraction_color(value:vec4f,d:f32)->vec4f{
    return vec4f(divide(value.x,d),divide(value.y,d),divide(value.z,d),divide(value.w,d));
}

@compute @workgroup_size(8,8)
fn integrate_shutter(@builtin(global_invocation_id) id:vec3u){
    let p=id.xy;
    if any(p>=dense.header.xy){return;}
    let center=textureLoad(center_frame,vec2i(p),0);
    let base=associate_pixel(center);
    var delta=vec4f(0.);
    if exposure.flags.z==0u {delta=textureLoad(accumulation,vec2i(p),0);}
    let branch=exposure.flags.y;
    if dense.header.w!=0u {
        if all(p==vec2u(0u)){atomicOr(&stopped,branch);}
    }else if (atomicLoad(&stopped)&branch)==0u && exposure.flags.x!=0u {
        let near=textureLoad(origin_frame,vec2i(p),0);
        let far=textureLoad(endpoint_frame,vec2i(p),0);
        let forward=flow_warp(0u,0u,p,near,endpoint_frame,exposure.color.xyz).motion;
        let backward=flow_warp(0u,1u,p,far,origin_frame,exposure.color.xyz).motion;
        for(var i=0u;i<exposure.flags.x;i++){
            let t=exposure.phases[i/4u][i%4u];
            if t==1. {
                delta=rounded4(delta+rounded4(associate_pixel(far)-base));
                continue;
            }
            var weighted=vec4f(0.);
            var weight=0.;
            for(var k=0u;k<2u;k++){
                let motion=select(forward,backward,k==1u);
                if motion.w!=0. {continue;}
                let offset=select(t,1.-t,k==1u);
                let loc=vec2f(p)-vec2f(rounded(offset*motion.x),rounded(offset*motion.y));
                if any(loc<vec2f(0.)) || any(loc>vec2f(dense.header.xy-vec2u(1u))) {continue;}
                var pixel=vec4f(0.);
                if k==0u {pixel=flow_sample(origin_frame,loc);}
                else {pixel=flow_sample(endpoint_frame,loc);}
                let factor=rounded((1.-offset)*motion.z);
                weighted=rounded4(weighted+rounded4((associate_pixel(pixel)-base)*factor));
                weight=rounded(weight+factor);
            }
            delta=rounded4(delta+fraction_color(weighted,max(weight,0.25)));
        }
    }
    if exposure.flags.w==0u {textureStore(output_frame,vec2i(p),delta);return;}
    if all(delta==vec4f(0.)){textureStore(output_frame,vec2i(p),center);return;}
    let value=rounded4(base+fraction_color(delta,exposure.color.w));
    var result=vec4f(0.);
    if value.w>0. {result=vec4f(fraction_color(value,value.w).xyz,value.w);}
    textureStore(output_frame,vec2i(p),result);
}
