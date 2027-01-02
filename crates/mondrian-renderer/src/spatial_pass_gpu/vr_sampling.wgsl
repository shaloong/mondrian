// Scene-linear spherical sampling. Right/up/forward directions.
// Layout codes correspond to SphereLayout. Include rounded_f32.wgsl first.
fn sin_cos_pi(x:f32) -> vec2f {
    let q=floor(rounded(x*2.)+0.5);
    let a=rounded((x-q*0.5)*3.141592653589793);
    let t=rounded(a*a);
    var s=rounded(-2.5052108e-8*t)+2.7557319e-6;
    s=rounded(s*t)-0.0001984127;
    s=rounded(s*t)+0.008333334;
    s=rounded(s*t)-0.16666667;
    s=rounded(s*t);
    s=a+rounded(a*s);
    var b=rounded(-2.7557319e-7*t)+2.4801588e-5;
    b=rounded(b*t)-0.0013888889;
    b=rounded(b*t)+0.041666668;
    b=rounded(b*t)-0.5;
    b=1.+rounded(b*t);
    switch i32(q)&3 {
        case 0:{return vec2f(s,b);}
        case 1:{return vec2f(b,-s);}
        case 2:{return vec2f(-s,-b);}
        default:{return vec2f(-b,s);}
    }
}

fn angle_pi(y:f32,x:f32)->f32 {
    let u=abs(x);
    let v=abs(y);
    let m=max(u,v);
    if m==0.{return 0.;}
    let ratio=divide(min(u,v),m);
    var base=0.;
    var t=ratio;
    if ratio>0.41421357{
        base=0.25;
        t=divide(ratio-1.,ratio+1.);
    }
    let a=rounded(t*t);
    var p=rounded((1./17.)*a)-(1./15.);
    p=rounded(p*a)+(1./13.);
    p=rounded(p*a)-(1./11.);
    p=rounded(p*a)+(1./9.);
    p=rounded(p*a)-(1./7.);
    p=rounded(p*a)+(1./5.);
    p=rounded(p*a)-(1./3.);
    p=rounded(p*a);
    var z=base+rounded((t+rounded(t*p))*0.3183098861837907);
    if v>u {z=0.5-z;}
    if x<0.{z=1.-z;}
    if y<0.{return -z;}
    return z;
}

struct Rect {
    start:vec2i,
    size:vec2i,
}
fn section(r:Rect,index:vec2i,parts:vec2i)->Rect{
    let a=r.size*index/parts;
    let b=r.size*(index+1)/parts;
    return Rect(r.start+a,b-a);
}

fn inside(r:Rect,pos:vec2i)->bool{
    return all(pos>=r.start)&&all(pos<r.start+r.size);
}
fn tile(r:Rect,id:i32)->Rect{
    return section(r,vec2i(id%3,id/3),vec2i(3,2));
}
fn plane(r:Rect,pos:vec2i)->vec2f{
    let p=vec2f((pos-r.start)*2+1-r.size);
    return vec2f(divide(p.x,f32(r.size.x)),divide(p.y,f32(r.size.y)));
}
fn texel(r:Rect,p:vec2f)->vec2f{
    let h=vec2f(r.size)*0.5;
    return vec2f(rounded(p.x*h.x),rounded(p.y*h.y))+vec2f(r.size-1)*0.5;
}
fn ray(id:i32,p:vec2f)->vec3f{
    switch id {
        case 0:{return vec3f(1.,-p.y,-p.x);}
        case 1:{return vec3f(-1.,-p.y,p.x);}
        case 2:{return vec3f(p.x,1.,p.y);}
        case 3:{return vec3f(p.x,-1.,-p.y);}
        case 4:{return vec3f(p.x,-p.y,1.);}
        default:{return vec3f(-p.x,-p.y,-1.);}
    }
}
fn cube_ray(r:Rect,pos:vec2i)->vec3f{
    let q=pos-r.start;
    let id=i32(q.x>=r.size.x/3)+i32(q.x>=r.size.x*2/3)+3*i32(q.y>=r.size.y/2);
    return ray(id,plane(tile(r,id),pos));
}

struct Face {
    id:i32,
    p:vec2f,
}
fn face(d:vec3f)->Face {
    let m=abs(d);
    if m.x>=m.y && m.x>=m.z {
        if d.x>0.{return Face(0,vec2f(divide(-d.z,m.x),divide(-d.y,m.x)));}
        return Face(1,vec2f(divide(d.z,m.x),divide(-d.y,m.x)));
    }
    if m.y>=m.z{
        if d.y>0.{return Face(2,vec2f(divide(d.x,m.y),divide(d.z,m.y)));}
        return Face(3,vec2f(divide(d.x,m.y),divide(-d.z,m.y)));
    }
    if d.z>0.{return Face(4,vec2f(divide(d.x,m.z),divide(-d.y,m.z)));}
    return Face(5,vec2f(divide(-d.x,m.z),divide(-d.y,m.z)));
}

fn square_length(p:vec2f)->f32{
    // A square cannot be negative zero, so DX12 can fold away rounded()
    // and fuse the second multiply into the sum. Order the nonnegative
    // products by their binary32 bits to force both CPU rounding points.
    // A single ULP in the radius can shift a tap at very low coverage.
    let bits=bitcast<vec2u>(p*p);
    return bitcast<f32>(min(bits.x,bits.y))+bitcast<f32>(max(bits.x,bits.y));
}
fn sphere_project(d:vec3f,packing:i32,lens:f32)->Face{
    if packing==0{
        return Face(0,vec2f(angle_pi(d.x,d.z),-2.*angle_pi(d.y,rounded_sqrt(square_length(d.xz)))));
    }
    if packing==2{
        let r=rounded_sqrt(square_length(d.xy));
        let theta=angle_pi(r,d.z);
        if theta>lens{return Face(-1,vec2f(0.));}
        let radius=divide(theta,lens);
        if r==0.{return Face(0,vec2f(radius,0.));}
        let gain=divide(radius,r);
        return Face(0,vec2f(rounded(d.x*gain),rounded(-d.y*gain)));
    }
    return face(d);
}
fn source_tile(r:Rect,id:i32,packing:i32)->Rect{
    if packing==1{return tile(r,id);}
    if packing==3{
        var t=vec2i(1,1);
        switch id{
            case 0:{t.x=2;}
            case 1:{t.x=0;}
            case 2:{t.y=0;}
            case 3:{t.y=2;}
            case 5:{t.y=3;}
            default:{}
        }
        return section(r,t,vec2i(3,4));
    }
    return r;
}
fn orient(p:vec2f,id:i32,packing:i32)->vec2f{
    return select(p,-p,packing==3 && id==5);
}
fn sphere_tap(tex:texture_2d<f32>,r:Rect,id:i32,t:Rect,offset:vec2i,packing:i32,associate:bool)->vec4f{
    var pos=t.start+offset;
    if packing==0{
        pos=t.start+vec2i((offset.x+t.size.x)%t.size.x,clamp(offset.y,0,t.size.y-1));
    }else if packing==2{
        if !inside(t,pos) || square_length(plane(t,pos))>1.{return vec4f(0.);}
    }else if !inside(t,pos){
        let next=face(ray(id,orient(plane(t,pos),id,packing)));
        let region=source_tile(r,next.id,packing);
        let f=texel(region,orient(next.p,next.id,packing));
        pos=region.start+clamp(vec2i(floor(f+0.5)),vec2i(0),region.size-1);
    }
    let p=textureLoad(tex,pos,0);
    if !associate{return p;}
    return rounded4(vec4f(p.rgb*p.a,p.a));
}
fn sphere_mix(a:vec4f,b:vec4f,f:f32)->vec4f{return rounded4(a*(1.-f))+rounded4(b*f);}
fn sample_sphere_eye(tex:texture_2d<f32>,r:Rect,d:vec3f,packing:i32,lens:f32,filtered:bool)->vec4f{
    if all(d==vec3f(0.)){return vec4f(0.);}
    let h=sphere_project(d,packing,lens);
    if h.id<0{return vec4f(0.);}
    let t=source_tile(r,h.id,packing);
    let p=texel(t,orient(h.p,h.id,packing));
    if !filtered{return sphere_tap(tex,r,h.id,t,vec2i(floor(p+0.5)),packing,false);}
    let cell=vec2i(floor(p));
    let f=p-vec2f(cell);
    let a=sphere_mix(
        sphere_tap(tex,r,h.id,t,cell,packing,true),
        sphere_tap(tex,r,h.id,t,cell+vec2i(1,0),packing,true),f.x);
    let b=sphere_mix(
        sphere_tap(tex,r,h.id,t,cell+vec2i(0,1),packing,true),
        sphere_tap(tex,r,h.id,t,cell+vec2i(1,1),packing,true),f.x);
    let v=sphere_mix(a,b,f.y);
    if v.a==0.{return vec4f(0.);}
    return vec4f(divide(v.r,v.a),divide(v.g,v.a),divide(v.b,v.a),v.a);
}
fn sample_sphere(tex:texture_2d<f32>,d:vec3f,packing:i32,filtered:bool)->vec4f{
    return sample_sphere_eye(tex,Rect(vec2i(0),vec2i(textureDimensions(tex))),d,packing,1.,filtered);
}
