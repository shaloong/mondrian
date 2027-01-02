// Once per output texel. Input/output sizes refer to complete rasters;
// all local addressing below is in the selected eye and face.
struct Controls {
    size: vec4f,
    row0: vec4f,
    row1: vec4f,
    row2: vec4f,
    modes: vec4f,
}
@group(0) @binding(0) var picture: texture_2d<f32>;
@group(0) @binding(1) var<uniform> c: Controls;
@vertex fn vs_main(@builtin(vertex_index) i:u32) -> @builtin(position) vec4f {
    return vec4f(2. * vec2f(f32(i & 1u), f32(i >> 1u)) - 1.,0.,1.);
}

fn eye(size:vec2i,second:i32)->Rect{
    let r=Rect(vec2i(0),size);
    if c.modes.z==1.{return section(r,vec2i(0,second),vec2i(1,2));}
    if c.modes.z==2.{return section(r,vec2i(second,0),vec2i(2,1));}
    return r;
}
fn camera_axis(row:vec3f,d:vec3f)->f32{
    return (rounded(row.x*d.x)+rounded(row.y*d.y))+rounded(row.z*d.z);
}

@fragment fn fs_vr_converter(@builtin(position) coord:vec4f)->@location(0) vec4f{
    let pos=vec2i(coord.xy);
    let out_size=vec2i(c.size.zw);
    let second=i32(!inside(eye(out_size,0),pos));
    let local=eye(out_size,second);
    let src=eye(vec2i(c.size.xy),second);
    let direct=all(c.size.xy==c.size.zw) && c.modes.x==c.modes.y
        && all(c.row0.xyz==vec3f(1.,0.,0.))
        && all(c.row1.xyz==vec3f(0.,1.,0.))
        && all(c.row2.xyz==vec3f(0.,0.,1.));
    if direct{
        if c.modes.y==2. && square_length(plane(local,pos))>1.{return vec4f(0.);}
        return textureLoad(picture,pos,0);
    }

    var d=vec3f(0.,0.,1.);
    if c.modes.y==1.{
        d=cube_ray(local,pos);
    }else{
        let p=plane(local,pos);
        if c.modes.y==2.{
            let r2=square_length(p);
            if r2>1.{return vec4f(0.);}
            if r2!=0.{
                let r=rounded_sqrt(r2);
                let sc=sin_cos_pi(rounded(r*c.modes.w));
                let gain=divide(sc.x,r);
                d=vec3f(rounded(p.x*gain),rounded(-p.y*gain),sc.y);
            }
        }else{
            let x=sin_cos_pi(p.x);
            let y=sin_cos_pi(-0.5*p.y);
            d=vec3f(rounded(x.x*y.y),y.x,rounded(x.y*y.y));
        }
    }
    let direction=vec3f(camera_axis(c.row0.xyz,d),camera_axis(c.row1.xyz,d),camera_axis(c.row2.xyz,d));
    return sample_sphere_eye(picture,src,direction,i32(c.modes.x),c.modes.w,true);
}
