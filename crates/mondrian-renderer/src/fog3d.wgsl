struct Fog {
    color: vec4f,
    levels: vec4u,
    row_x: vec4f,
    row_y: vec4f,
}
@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var result: texture_storage_2d<rgba32float,write>;
@group(0) @binding(2) var<uniform> cfg: Fog;
@group(0) @binding(3) var depth_plane: texture_2d<f32>;
@group(0) @binding(4) var gradient_layer: texture_2d<f32>;

fn coordinate(m:vec4f,p:vec2f)->f32{
    return rounded(rounded(rounded(m.x*p.x)+rounded(m.y*p.y))+m.z);
}

fn gradient(p:vec2u, size:vec2u)->vec4f{
    if cfg.row_y.w==0. || cfg.row_x.w==0. {return vec4f(0.);}
    let uv=vec2f(divide(f32(p.x)+0.5,f32(size.x)),divide(f32(p.y)+0.5,f32(size.y)));
    let q=vec2f(coordinate(cfg.row_x,uv),coordinate(cfg.row_y,uv));
    if any((bitcast<vec2u>(q)&vec2u(0x7fffffffu))>=vec2u(0x7f800000u)) {return vec4f(0.);}
    let sz=textureDimensions(gradient_layer);
    let xy=clamp(q,vec2f(0.),vec2f(1.))*vec2f(sz);
    let t=vec2f(rounded(xy.x)-0.5,rounded(xy.y)-0.5);
    let base=vec2i(floor(t));
    let f=fract(t);
    var sum=vec4f(0.);
    for(var i=0;i<4;i++){
        let offset=vec2i(i&1,i>>1);
        let w=select(1.-f.x,f.x,offset.x!=0)*select(1.-f.y,f.y,offset.y!=0);
        let tap=textureLoad(gradient_layer,clamp(base+offset,vec2i(0),vec2i(sz)-1),0);
        let alpha=clamp(tap.w,0.,1.);
        let associated=rounded4(vec4f(tap.xyz*alpha,alpha));
        sum=rounded4(sum+rounded4(associated*rounded(w)));
    }
    return sum;
}

fn order_key(v:u32)->u32{
    return select(v|0x80000000u,~v,(v>>31u)!=0u);
}

fn fog_factor(sampled:vec4f)->f32{
    let z_bits=bitcast<u32>(sampled.x);
    let z=select(z_bits,0u,z_bits==0x80000000u);
    if sampled.w!=1. || sampled.z!=0. || z>=0x7f800000u {return -1.;}
    let start=cfg.levels.x;
    let end=cfg.levels.y;
    let ascending=order_key(end)>=order_key(start);
    if sampled.y==1. && z==0u { return select(0.,1.,ascending); }
    if sampled.y!=0. {return -1.;}
    if start==end {return select(0.,1.,order_key(z)>order_key(start));}
    if z==start || (order_key(z)<order_key(start))==ascending {return 0.;}
    if z==end || (order_key(z)>order_key(end))==ascending {return 1.;}
    let a=bitcast<f32>(start);
    let n=depth_difference(bitcast<f32>(z),a);
    let d=depth_difference(bitcast<f32>(end),a);
    let t=clamp(depth_ratio(n,d),0.,1.);
    let curve=bitcast<f32>(cfg.levels.z);
    return clamp(t+rounded(rounded(curve*t)*(1.-t)),0.,1.);
}

@compute @workgroup_size(8,8)
fn fog3d(@builtin(global_invocation_id) gid:vec3u) {
    let size=textureDimensions(source);
    let p=gid.xy;
    if any(p>=size) {return;}
    let pixel=textureLoad(source,p,0);
    let dims=textureDimensions(depth_plane);
    let q=(p*dims+dims/2u)/size;
    let factor=fog_factor(textureLoad(depth_plane,q,0));
    let alpha=clamp(pixel.w,0.,1.);
    let back=rounded(rounded((1.-alpha)*bitcast<f32>(cfg.levels.w))*cfg.color.w);
    let fog=rounded(rounded(alpha*factor)*cfg.color.w)+back;
    let out_alpha=min(alpha+back,1.);
    if factor<0. || fog<=0. || out_alpha<=0. {textureStore(result,p,pixel);return;}
    let weight=min(divide(fog,out_alpha),1.);
    let layer=gradient(p,size);
    let base=1.-rounded(clamp(layer.w,0.,1.)*cfg.row_x.w);
    let finite=vec4f(bitcast<f32>(0x7f7fffffu));
    let color=clamp(rounded4(cfg.color*base)+rounded4(layer*cfg.row_x.w),-finite,finite);
    let mixed=clamp(rounded4(pixel*(1.-weight))+rounded4(color*weight),-finite,finite);
    textureStore(result,p,vec4f(mixed.xyz,out_alpha));
}
