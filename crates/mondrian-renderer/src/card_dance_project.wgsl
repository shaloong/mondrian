fn unit(v:vec3f)->vec3f{
    let d=dot3(v,v);
    if d<1e-30{return vec3f(0.);}
    var r=bitcast<f32>(0x5f3759dfu-(bitcast<u32>(d)>>1u));
    for(var i=0u;i<4u;i++){
        let k=product32(product32(0.5*d,r),r);
        r=product32(r,round32(1.5-k));
    }
    return rounded3(v*r);
}

fn horner(t:f32,a:f32,b:f32)->f32{return round32(a+product32(t,b));}
fn rotation_cs(degrees:f32)->vec2f{
    let q=floor(product32(degrees,1./90.)+0.5);
    let x=product32(round32(degrees-q*90.),0.01745329238474369);
    let x2=product32(x,x);
    let c=horner(x2,1.,horner(x2,-0.5,horner(x2,0.04166664,horner(x2,-0.00138884,horner(x2,0.00002476,-0.00000026)))));
    let s=product32(x,horner(x2,1.,horner(x2,-0.16666667,horner(x2,0.008333333,horner(x2,-0.000198408,0.0000027526)))));
    switch i32(q)&3 {
        case 0:{return vec2f(c,s);}
        case 1:{return vec2f(-s,c);}
        case 2:{return vec2f(-c,-s);}
        default:{return vec2f(s,-c);}
    }
}

fn rotate_axis(v:vec3f,axis:u32,r:vec2f)->vec3f{
    let i=(axis+1u)%3u;
    let j=(axis+2u)%3u;
    var out=v;
    out[i]=round32(product32(v[i],r.x)-product32(v[j],r.y));
    out[j]=round32(product32(v[j],r.x)+product32(v[i],r.y));
    return out;
}

fn highlight_power(initial:f32,p:f32)->f32{
    var factor=initial;
    var power=u32(p);
    var value=1.;
    while power>0u{
        if (power&1u)!=0u{value=product32(value,factor);}
        power=power>>1u;
        factor=product32(factor,factor);
    }
    return product32(value,1.+product32(initial-1.,fract(p)));
}

fn illumination(center:vec3f,normal:vec3f)->vec4f{
    let kind=data[1].w;
    if kind==2u {return vec4f(1.,1.,1.,0.);}
    let l=row(17u);
    let color=row(18u);
    let material=row(19u);
    let light=unit(l.xyz-select(vec3f(0.),center,kind==1u));
    let amount=clamp(dot3(light,normal),0.,1.);
    var gloss=0.;
    if amount>0.&&material.z>0.{
        let halfway=unit(light-vec3f(0.,0.,1.));
        gloss=product32(product32(highlight_power(clamp(dot3(normal,halfway),0.,1.),color.w),material.z),l.w);
    }
    let direct=product32(product32(material.y,amount),l.w);
    return vec4f(rounded3(color.xyz*direct)+vec3f(material.x),gloss);
}

fn to_camera(point:vec3f,shift:f32)->vec3f{
    let v=vec3f(dot3(row(13u).xyz,point),dot3(row(14u).xyz,point),dot3(row(15u).xyz,point));
    return rounded3(v+vec3f(row(13u).w,row(14u).w,row(15u).w)*shift);
}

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
    var side=8u;
    var start=0u;
    var count=(dims+vec2u(side-1u))/side;
    while any(upper-lower>=vec2u(side)){
        start+=count.x*count.y;
        side*=2u;
        count=(count+vec2u(1u))/2u;
    }
    var link=0u;
    for(var j=lower.y/side;j<=upper.y/side;j++){
        for(var i=lower.x/side;i<=upper.x/side;i++){
            result.links[link]=atomicExchange(&bins[start+j*count.x+i],1u+4u*id+link);
            link++;
        }
    }
    cards[id]=result;
}
