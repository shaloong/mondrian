// Evaluate a straight visual layer in normalized primary coordinates.
// The two .w lanes encode strength and presence. Return associated color.
fn coordinate(m:vec4f,p:vec2f)->f32{
    return rounded(rounded(rounded(m.x*p.x)+rounded(m.y*p.y))+m.z);
}

fn associated_plane(image:texture_2d<f32>, p:vec2u, size:vec2u, row_x:vec4f, row_y:vec4f)->vec4f{
    if row_x.w==0. || row_y.w==0. {return vec4f(0.);}
    let uv=vec2f(divide(f32(p.x)+0.5,f32(size.x)),divide(f32(p.y)+0.5,f32(size.y)));
    let q=vec2f(coordinate(row_x,uv),coordinate(row_y,uv));
    if any((bitcast<vec2u>(q)&vec2u(0x7fffffffu))>=vec2u(0x7f800000u)) {return vec4f(0.);}
    let sz=textureDimensions(image);
    let xy=clamp(q,vec2f(0.),vec2f(1.))*vec2f(sz);
    let t=vec2f(rounded(xy.x)-0.5,rounded(xy.y)-0.5);
    let base=vec2i(floor(t));
    let f=fract(t);
    var sum=vec4f(0.);
    for(var i=0;i<4;i++){
        let offset=vec2i(i&1,i>>1);
        let w=select(1.-f.x,f.x,offset.x!=0)*select(1.-f.y,f.y,offset.y!=0);
        let tap=textureLoad(image,clamp(base+offset,vec2i(0),vec2i(sz)-1),0);
        let alpha=clamp(tap.w,0.,1.);
        let associated=rounded4(vec4f(tap.xyz*alpha,alpha));
        sum=rounded4(sum+rounded4(associated*rounded(w)));
    }
    return sum;
}
