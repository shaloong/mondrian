// Scene camera to angular chart. Keep sums and projection products in
// lockstep with the CPU even when a ray lands on a nearest-texel boundary.
struct EnvironmentControls {
    rows:array<vec4f,3>,
    grid:vec4f,
    lens:vec4f,
}
@group(0) @binding(0) var carrier:texture_2d<f32>;
@group(0) @binding(1) var environment_tex:texture_2d<f32>;
@group(0) @binding(2) var<uniform> env:EnvironmentControls;
fn environment_axis(row:vec4f,p:vec2f)->f32{
    return rounded(rounded(row.x*p.x)+rounded(row.y*p.y))+row.z;
}
@fragment
fn fs_main(@builtin(position) pos:vec4f)->@location(0) vec4f{
    let flags=u32(env.lens.w);
    var alpha=1.;
    if (flags & 2u)!=0u {
        alpha=clamp(textureLoad(carrier,vec2i(pos.xy),0).a,0.,1.);
        if alpha==0.{return vec4f(0.);}
    }
    let u=rounded((pos.x-env.grid.x)*env.grid.z);
    let v=rounded((pos.y-env.grid.y)*env.grid.w);
    var k=env.lens.x;
    let distortion=env.lens.y;
    if distortion!=0.{
        let r=rounded(rounded(u*u)+rounded(v*v));
        let warp=rounded(distortion*divide(r,1.+r));
        if distortion>0.{k=rounded(k*(1.+warp));}
        else{k=divide(k,1.-rounded(0.5*warp));}
    }
    let p=vec2f(rounded(u*k),rounded(v*k));
    let direction=vec3f(environment_axis(env.rows[0],p),environment_axis(env.rows[1],p),environment_axis(env.rows[2],p));
    let color=sample_sphere(environment_tex,direction,i32(env.lens.z),(flags & 1u)!=0u);
    let coverage=clamp(color.a,0.,1.)*alpha;
    return select(vec4f(0.),vec4f(color.rgb,coverage),coverage>0.);
}
