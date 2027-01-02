// The consuming pass binds the number of fields it needs and implements
// flow_header(slot), flow_grid(slot) and flow_node(slot,index). This keeps
// per-pair bindings independent of the effect's temporal window.
struct MotionSample {
    // xy displacement in actual pixels, z confidence. w=0 for a match,
    // 1 cut, 2 outside, 3 ambiguous, 4 occluded, 5 invalid.
    motion: vec4f,
    pixel: vec4f,
}

fn flow_round(q:f32) -> f32 {
    let v=abs(q);
    return sign(q)*(floor(v)+select(0.,1.,v-floor(v)>=0.5));
}

fn flow_interpolate(slot:u32,k:u32,p:vec2f,guide:vec4i) -> vec3f {
    let info=flow_header(slot);
    let cells=flow_grid(slot);
    let index=vec2u(p)/info.z;
    let start=index*info.z;
    let size=max(vec2u(1u),min(vec2u(info.z),info.xy-vec2u(1u)-start));
    let u=divide(p.x-f32(start.x),f32(size.x));
    let v=divide(p.y-f32(start.y),f32(size.y));
    let i=(k*cells.y+index.y)*cells.x+index.x;
    let j=i+u32(index.x+1u<cells.x);
    let step=select(0u,cells.x,index.y+1u<cells.y);
    let indices=vec4u(i,j,i+step,j+step);
    var nodes: array<vec2u,4>;
    var quality=vec4f(0.);
    var uniform_motion=true;
    for(var n=0u;n<4u;n++){
        nodes[n]=flow_node(slot,indices[n]);
        quality[n]=f32(nodes[n].y>>24u);
        uniform_motion=uniform_motion && nodes[n].x==nodes[0].x && quality[n]>=32.;
    }
    if uniform_motion {
        let top=rounded(quality.x+rounded((quality.y-quality.x)*u));
        let bottom=rounded(quality.z+rounded((quality.w-quality.z)*u));
        let confidence=divide(rounded(top*(1.-v))+rounded(bottom*v),255.);
        return vec3f(vec2f(flow_delta(nodes[0].x))/16.,confidence);
    }
    var weights=vec4f(0.);
    var best=0u;
    let g=flow_compact(guide);
    for(var n=0u;n<4u;n++){
        if quality[n]<8. {continue;}
        let d=abs(g-flow_unpack(nodes[n].y).xyz);
        let dist=f32(d.x)+1.5*f32(d.y)+2.*f32(d.z);
        let similarity=divide(1.,1.+divide(dist*dist,1600.));
        let wx=select(1.-u,u,(n&1u)!=0u);
        let wy=select(1.-v,v,(n&2u)!=0u);
        weights[n]=rounded(rounded(rounded(wx*wy)*similarity)*divide(quality[n],255.));
        if weights[n]>weights[best] {best=n;}
    }
    if weights[best]<0.006 {return vec3f(0.);}
    let reference=flow_delta(nodes[best].x);
    var sums=vec4f(0.);
    for(var n=0u;n<4u;n++){
        let delta=flow_delta(nodes[n].x);
        if any(abs(delta-reference)>vec2i(32)) {continue;}
        sums=rounded4(sums+rounded4(vec4f(vec2f(delta),quality[n],1.)*weights[n]));
    }
    return vec3f(flow_round(divide(sums.x,sums.w))/16.,flow_round(divide(sums.y,sums.w))/16.,
        divide(sums.z,255.*sums.w));
}

// Check bounds before calling, even for paths that integrate fractions of a
// translation. Only the zero-weight tap may repeat the last row or column.
fn flow_sample(frame:texture_2d<f32>,p:vec2f) -> vec4f {
    let pt=vec2i(p);
    let frac=p-vec2f(pt);
    let first=textureLoad(frame,pt,0);
    if all(frac==vec2f(0.)) {return select(vec4f(0.),first,first.w>0.);}
    let last=min(pt+vec2i(1),vec2i(textureDimensions(frame))-vec2i(1));
    let pixels=array<vec4f,4>(first,textureLoad(frame,vec2i(last.x,pt.y),0),
        textureLoad(frame,vec2i(pt.x,last.y),0),textureLoad(frame,last,0));
    var weights=rounded4(vec4f(1.-frac.x,frac.x,1.-frac.x,frac.x)*vec4f(1.-frac.y,1.-frac.y,frac.y,frac.y));
    var alpha=0.;
    for(var n=0u;n<4u;n++){
        weights[n]=rounded(weights[n]*max(pixels[n].w,0.));
        alpha=rounded(alpha+weights[n]);
    }
    if alpha<=0. {return vec4f(0.);}
    var pixel=vec4f(0.,0.,0.,alpha);
    for(var n=0u;n<4u;n++){
        pixel=rounded4(pixel+rounded4(vec4f(pixels[n].xyz,0.)*divide(weights[n],alpha)));
    }
    return pixel;
}

fn flow_rejected(reason:f32) -> MotionSample {
    return MotionSample(vec4f(0.,0.,0.,reason),vec4f(0.));
}

fn flow_warp(slot:u32,k:u32,p:vec2u,source:vec4f,opposite:texture_2d<f32>,coeff:vec3f) -> MotionSample {
    return checked_warp(slot,k,p,source,opposite,coeff,1.);
}

fn checked_warp(slot:u32,k:u32,p:vec2u,source:vec4f,opposite:texture_2d<f32>,coeff:vec3f,tolerance_squared:f32) -> MotionSample {
    let info=flow_header(slot);
    if info.w!=0u {return flow_rejected(select(5.,1.,info.w==1u));}
    if any(p>=info.xy) {return flow_rejected(2.);}
    let g=flow_guide(source,coeff);
    if g.w<4 {return flow_rejected(3.);}
    let start=flow_interpolate(slot,k,vec2f(p),g);
    if start.z==0. {return flow_rejected(3.);}
    let end=vec2f(p)+start.xy;
    if any(end<vec2f(0.)) || any(end>vec2f(info.xy-vec2u(1u))) {return flow_rejected(2.);}
    let pixel=flow_sample(opposite,end);
    if any((bitcast<vec4u>(pixel)&vec4u(0x7f800000u))==vec4u(0x7f800000u)) {return flow_rejected(3.);}
    let h=flow_guide(pixel,coeff);
    let residual=flow_residual(g,h);
    if residual>=64 || h.w<4 {return flow_rejected(4.);}
    let reverse=flow_interpolate(slot,k^1u,end,h);
    let err=start.xy+reverse.xy;
    let e2=rounded(err.x*err.x)+rounded(err.y*err.y);
    let d2=rounded(start.x*start.x)+rounded(start.y*start.y);
    let limit=tolerance_squared+rounded(0.0009*d2);
    if e2>=limit {return flow_rejected(4.);}
    let confidence=rounded(min(start.z,reverse.z)*(1.-divide(e2,limit)))*(1.-f32(residual)/64.);
    if confidence<0.025 {return flow_rejected(4.);}
    return MotionSample(vec4f(start.xy,confidence,0.),pixel);
}
