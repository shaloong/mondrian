// Inverse camera matrices, scan velocities, local residuals, flags,
// then the host's normalized transform into the actual history grid.
struct Uniforms {
    rows: array<vec4f, 19>,
}
@group(0) @binding(0) var current_image: texture_2d<f32>;
@group(0) @binding(1) var result: texture_storage_2d<rgba32float,write>;
@group(0) @binding(2) var<uniform> cfg: Uniforms;
@group(0) @binding(3) var history_image: texture_2d<f32>;

fn project_camera(i:u32,z:vec2f)->vec3f {
    let a=cfg.rows[i];
    let b=cfg.rows[i+1u];
    let w=a.w*z.x+b.w*z.y+cfg.rows[i+2u].x;
    if w<=1e-6 {return vec3f(0.);}
    return vec3f((a.x*z.x+a.y*z.y+a.z)/w,(b.x*z.x+b.y*z.y+b.z)/w,1.);
}

fn exposure(i:u32,z:vec2f)->vec3f {
    let motion=cfg.rows[i+2u];
    if motion.w==0. {return vec3f(z,1.);}
    let g=cfg.rows[i+3u];
    let v=vec2f(g.x*z.x+g.y*z.y+motion.y,g.z*z.x+g.w*z.y+motion.z);
    let vertical=motion.w==2.;
    let den=1.-select(v.x,v.y,vertical);
    if den<=0.5 {return vec3f(0.);}
    return vec3f(z+(select(z.x,z.y,vertical)/den)*v,1.);
}

fn lattice(i:u32)->vec2f {
    let pair=cfg.rows[8u+i/2u];
    return select(pair.xy,pair.zw,(i&1u)!=0u);
}

fn deform(z:vec2f)->vec2f {
    let gain=clamp(8.*(0.5-max(abs(z.x),abs(z.y))),0.,1.);
    if gain==0. || cfg.rows[16].z==0. {return z;}
    let grid=(z+0.5)*3.;
    let cell=min(vec2u(grid),vec2u(2u));
    let phase=grid-vec2f(cell);
    let a=cell.x+4u*cell.y;
    let top=lattice(a)+(lattice(a+1u)-lattice(a))*phase.x;
    let bottom=lattice(a+4u)+(lattice(a+5u)-lattice(a+4u))*phase.x;
    return z+gain*(top+(bottom-top)*phase.y);
}

fn covered(p:vec2f)->bool {return all(abs(p)<=vec2f(0.500001));}

fn texel(image:texture_2d<f32>,p:vec2i,hi:vec2i)->vec4f {
    let v=textureLoad(image,clamp(p,vec2i(0),hi),0);
    let alpha=clamp(v.a,0.,1.);
    return vec4f(v.rgb*alpha,alpha);
}

fn sample_image(image:texture_2d<f32>,uv:vec2f)->vec4f {
    let size=textureDimensions(image);
    let hi=vec2i(size)-1;
    let coord=clamp(uv,vec2f(0.),vec2f(1.))*vec2f(size)-0.5;
    let base=vec2i(floor(coord));
    let f=coord-floor(coord);
    var col=texel(image,base,hi)*((1.-f.x)*(1.-f.y));
    col+=texel(image,base+vec2i(1,0),hi)*(f.x*(1.-f.y));
    col+=texel(image,base+vec2i(0,1),hi)*((1.-f.x)*f.y);
    col+=texel(image,base+vec2i(1,1),hi)*(f.x*f.y);
    let alpha=clamp(col.a,0.,1.);
    if alpha<=0. {return vec4f(0.);}
    return vec4f(col.rgb/alpha,alpha);
}

fn color_at(pos:vec2f,size:vec2f)->vec4f {
    let z=project_camera(0u,pos);
    if z.z==0. {return vec4f(0.);}
    let p=exposure(0u,deform(z.xy));
    if p.z==0. {return vec4f(0.);}
    if covered(p.xy) {return sample_image(current_image,p.xy+0.5);}
    let flags=cfg.rows[16];
    if flags.x==0. {return vec4f(0.);}
    let q=project_camera(4u,z.xy);
    if q.z==0. {return vec4f(0.);}
    let prior=exposure(4u,q.xy);
    if prior.z==0. || !covered(prior.xy) {return vec4f(0.);}
    let a=cfg.rows[17];
    let b=cfg.rows[18];
    let uv=prior.xy+0.5;
    let mapped=vec2f(a.x*uv.x+a.y*uv.y+a.z,b.x*uv.x+b.y*uv.y+b.z);
    if !covered(mapped-0.5) {return vec4f(0.);}
    let old=sample_image(history_image,mapped);
    let delta=(abs(p.xy)-0.5)*size;
    let gap=max(delta.x,delta.y);
    if old.a>0. && gap<flags.y {
        let edge=sample_image(current_image,p.xy+0.5);
        let weight=0.5*edge.a*(1.-gap/flags.y);
        return vec4f(old.rgb+(edge.rgb-old.rgb)*weight,old.a);
    }
    return old;
}

@compute @workgroup_size(8,8)
fn stabilize(@builtin(global_invocation_id) id:vec3u) {
    let extent=textureDimensions(current_image);
    if any(id.xy>=extent) {return;}
    let size=vec2f(extent);
    let uv=(vec2f(id.xy)+0.5)/size;
    textureStore(result,vec2i(id.xy),color_at(uv-0.5,size));
}
