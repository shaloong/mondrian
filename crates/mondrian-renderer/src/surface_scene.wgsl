fn row(i:u32)->vec4f{return bitcast<vec4f>(data[i]);}
fn exterior(a:vec3f,b:vec3f)->vec3f{
    return rounded3(rounded3(a.yzx*b.zxy)-rounded3(a.zxy*b.yzx));
}

fn reciprocal32(v:f32)->f32{
    let x=abs(v);
    var r=bitcast<f32>(0x7ef311c3u-bitcast<u32>(x));
    for(var i=0u;i<4u;i++){
        r=product32(r,round32(2.-product32(x,r)));
    }
    return select(r,-r,v<0.);
}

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

fn link_surface(dims:vec2u,lower:vec2u,upper:vec2u,id:u32)->vec4u{
    var links=vec4u(0u);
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
            links[link]=atomicExchange(&bins[start+j*count.x+i],1u+4u*id+link);
            link++;
        }
    }
    return links;
}
