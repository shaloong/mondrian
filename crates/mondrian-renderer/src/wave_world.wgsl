struct Surface {
    tone: vec4f,
    light: vec4f,
    terrain: vec4f,
    luma: vec4f,
    row_x: vec4f,
    row_y: vec4f,
}
@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var result: texture_storage_2d<rgba32float,write>;
@group(0) @binding(2) var<uniform> cfg: Surface;
@group(0) @binding(3) var<storage,read_write> elevations: array<f32>;
@group(0) @binding(4) var ground_layer: texture_2d<f32>;


fn lerp_height(a:f32,b:f32,t:f32)->f32 {
    return rounded(a+rounded(rounded(b-a)*t));
}

fn surface(p:vec2f)->f32 {
    let n=u32(cfg.tone.x);
    let q=clamp(p,vec2f(0.),vec2f(f32(n-1u)));
    let a=vec2u(q);
    let b=min(a+1u,vec2u(n-1u));
    let t=fract(q);
    let top=lerp_height(elevations[a.y*n+a.x],elevations[a.y*n+b.x],t.x);
    let bottom=lerp_height(elevations[b.y*n+a.x],elevations[b.y*n+b.x],t.x);
    return lerp_height(top,bottom,t.y);
}

@compute @workgroup_size(8,8)
fn wave_world(@builtin(global_invocation_id) id:vec3u) {
    let size=textureDimensions(source);
    if any(id.xy>=size) {return;}
    let pixel=textureLoad(source,id.xy,0);
    let opacity=1.-cfg.terrain.w;
    if opacity==0. {
        textureStore(result,id.xy,pixel);
        return;
    }
    let p=vec2f(rounded(divide(f32(id.x)+0.5,f32(size.x))*cfg.tone.x),
                rounded(divide(f32(id.y)+0.5,f32(size.y))*cfg.tone.x))-0.5;
    var value=surface(p);
    if cfg.light.w>=0. {
        let strength=cfg.light.w*cfg.tone.x*0.5;
        let dx=(surface(p-vec2f(1.,0.))-surface(p+vec2f(1.,0.)))*strength;
        let dy=(surface(p-vec2f(0.,1.))-surface(p+vec2f(0.,1.)))*strength;
        value=(dx*cfg.light.x+dy*cfg.light.y+cfg.light.z)/sqrt(1.+dx*dx+dy*dy)-cfg.light.z;
    }
    let color=associated_plane(ground_layer,id.xy,size,cfg.row_x,cfg.row_y);
    let channels=rounded4(color*cfg.luma);
    let g=clamp(rounded(channels.x+channels.y)+channels.z,0.,1.);
    let relief=g*(g-cfg.terrain.y)*cfg.terrain.x;
    let level=cfg.tone.y+cfg.tone.z*(value*(1.-g*cfg.terrain.z)+relief);
    let gray=pow(clamp(level,0.,1.),cfg.tone.w);
    let under=clamp(pixel.w,0.,1.)*cfg.terrain.w;
    let alpha=opacity+under;
    textureStore(result,id.xy,vec4f((vec3f(gray*opacity)+pixel.rgb*under)/alpha,alpha));
}
