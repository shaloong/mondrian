fn axis_value(index:u32,left:vec4f,right:vec4f)->f32{
    let code=data[index].z;
    let axis=row(index);
    if code==0u{return axis.y;}
    let map=select(left,right,code>5u);
    let channel=(code-1u)%5u;
    var value=0.;
    if channel==0u{value=dot3(row(4u).xyz,map.xyz);}
    else{value=map[channel-1u];}
    return round32(product32(axis.x,clamp(value,0.,1.))+axis.y);
}

// Dispatch one invocation per card. A projected quad is represented by
// its inverse homography; near-plane crossing is clipped at query time.
@compute @workgroup_size(8,8)
fn project_cards(@builtin(global_invocation_id) global:vec3u){
    let dims=data[0].xy;
    let grid=data[0].zw;
    if any(global.xy>=grid){return;}
    let id=global.y*grid.x+global.x;
    let spacing=row(2u);
    let uv=(vec2f(global.xy)+vec2f(0.5))*spacing.xy;
    var first=vec4f(0.);
    var second=vec4f(0.);
    if (data[4].w&2u)!=0u{first=read_uv(gradient_a,mapped(22u,uv),false);}
    if (data[4].w&4u)!=0u{second=read_uv(gradient_b,mapped(24u,uv),false);}
    var axis:array<f32,8>;
    for(var i=0u;i<8u;i++){axis[i]=axis_value(i+5u,first,second);}
    let delta=rounded3(vec3f(axis[0],axis[1],axis[2])*spacing.wyy);
    let stretch=vec3f(axis[6],axis[7],1.);
    if stretch.x==0.||stretch.y==0.{return;}
    var du=vec3f(spacing.w,0.,0.);
    var dv=vec3f(0.,spacing.y,0.);
    var pos=vec3f(0.);
    for(var n=0u;n<3u;n++){
        let op=(data[1].z>>(n*2u))&3u;
        if op==0u{
            du=rounded3(du*stretch);
            dv=rounded3(dv*stretch);
            pos=rounded3(pos*stretch);
        }else if op==1u{
            for(var i=0u;i<3u;i++){
                let k=(data[1].y>>(i*2u))&3u;
                let r=rotation_cs(axis[3u+k]);
                du=rotate_axis(du,k,r);
                dv=rotate_axis(dv,k,r);
                pos=rotate_axis(pos,k,r);
            }
        }else{pos=rounded3(pos+delta);}
    }
    pos=rounded3(pos+vec3f(product32(uv.x-0.5,spacing.z),uv.y-0.5,0.));
    let a=to_camera(du,0.);
    let b=to_camera(dv,0.);
    let center=to_camera(pos,1.);
    let det=dot3(exterior(a,b),center);
    if !(abs(det)>=1e-18&&abs(det)<=1e30){return;}
    var lo=vec2f(3.40282347e38);
    var hi=-lo;
    var behind=0u;
    for(var k=0u;k<4u;k++){
        let corner=center+a*(f32(k&1u)-0.5)+b*(f32(k>>1u)-0.5);
        if corner.z<=1e-5{behind++;continue;}
        let r=corner.xy*reciprocal32(corner.z)*vec2f(dims);
        lo=min(lo,r);
        hi=max(hi,r);
    }
    if behind==4u{return;}
    if behind!=0u{lo=vec2f(0.);hi=vec2f(dims);}
    lo-=vec2f(1.);
    hi+=vec2f(1.);
    if any(hi<vec2f(0.))||any(lo>=vec2f(dims)){return;}
    let lower=vec2u(max(lo,vec2f(0.)));
    let upper=vec2u(min(hi,vec2f(dims-vec2u(1))));
    let inv=reciprocal32(det);
    let u=rounded3(exterior(b,center)*inv);
    let v=rounded3(exterior(center,a)*inv);
    let w=rounded3(exterior(a,b)*inv);
    let dist=row(16u);
    let duz=rounded3(u*dot3(dist.xyz,du));
    let dvz=rounded3(v*dot3(dist.xyz,dv));
    let cwz=rounded3(w*round32(dot3(dist.xyz,pos)+dist.w));
    let depth=rounded3(rounded3(duz+dvz)+cwz);
    let normal=unit(exterior(du,dv))*select(1.,-1.,det>0.);
    var result=Card(vec4f(u,uv.x),vec4f(v,uv.y),vec4f(w,select(0.,1.,det<0.)),
        vec4f(depth,0.),illumination(pos,normal),vec4u(0u));
    result.links=link_surface(dims,lower,upper,id);
    cards[id]=result;
}
