// Per-neighbor robust PSF fit. A single flow displacement registers the
// entire local stencil, preventing independently warped taps from faking
// a better fit. All model decisions use the same f32 operation order as CPU.
const SUPPORT = array<vec2i,5>(vec2i(0),vec2i(-1,0),vec2i(1,0),vec2i(0,-1),vec2i(0,1));
const AXES = array<vec2i,6>(vec2i(1,0),vec2i(0,1),vec2i(1,1),vec2i(1,-1),vec2i(2,0),vec2i(0,2));

fn scene_light(c:vec4f)->f32 {
    let v=rounded4(c*exposure.color);
    return rounded(rounded(v.x+v.y)+v.z);
}
fn supported(c:vec4f,a:f32)->bool {
    return abs(c.w-a)<=rounded(a*0.125) && all(abs(c.xyz)<vec3f(1.0e12));
}
fn probe_prior(loc:vec2f)->vec4f {
    if any(loc<vec2f(0.)) || any(loc>vec2f(dense.header.xy-vec2u(1u))) {return vec4f(0.);}
    return flow_sample(endpoint_frame,loc);
}

fn correction(p:vec2u,center:vec4f)->vec4f {
    let a=center.w;
    if any(p==vec2u(0u)) || any(p+vec2u(1u)>=dense.header.xy) || a<0.02 || !supported(center,a) {
        return vec4f(0.);
    }
    let estimate=flow_warp(0u,0u,p,center,endpoint_frame,exposure.color.xyz);
    let prior=estimate.pixel;
    if estimate.motion.w!=0. || !supported(prior,a) {return vec4f(0.);}
    let q=vec2f(p)+estimate.motion.xy;
    var residual:array<f32,5>;
    var sharp:array<f32,5>;
    var baseline=0.;
    var observed_energy=0.;
    var prior_energy=0.;
    for(var i=0u;i<5u;i++){
        let offset=SUPPORT[i];
        let observed=textureLoad(origin_frame,vec2i(p)+offset,0);
        if !supported(observed,a){return vec4f(0.);}
        var neighbor=prior;
        if i!=0u {
            neighbor=probe_prior(q+vec2f(offset));
            if !supported(neighbor,a){return vec4f(0.);}
        }
        sharp[i]=scene_light(neighbor);
        let value=scene_light(observed);
        residual[i]=rounded(value-sharp[i]);
        baseline=rounded(baseline+rounded(residual[i]*residual[i]));
        let contrast=rounded(sharp[i]-sharp[0]);
        let local=rounded(value-rounded(sharp[0]+residual[0]));
        observed_energy=rounded(observed_energy+rounded(local*local));
        prior_energy=rounded(prior_energy+rounded(contrast*contrast));
    }
    let settings=exposure.phases[0];
    if baseline<1e-9 || prior_energy<=rounded(observed_energy*settings.x)+1e-8 {
        return vec4f(0.);
    }

    var best=rounded(baseline*settings.y);
    var amount=0.;
    var required=vec4f(0.);
    for(var axis=0u;axis<exposure.flags.x;axis++){
        var dd=0.;
        var rd=0.;
        var valid=true;
        var diffusion=vec4f(0.);
        for(var i=0u;i<5u;i++){
            let left=probe_prior(q+vec2f(SUPPORT[i]-AXES[axis]));
            let right=probe_prior(q+vec2f(SUPPORT[i]+AXES[axis]));
            if !supported(left,a) || !supported(right,a){valid=false;break;}
            let d=rounded(rounded(rounded(scene_light(left)+scene_light(right))*0.5)-sharp[i]);
            if i==0u {diffusion=rounded4(rounded4(rounded4(left+right)*0.5)-prior);}
            dd=rounded(dd+rounded(d*d));
            rd=rounded(rd+rounded(residual[i]*d));
        }
        if !valid {continue;}
        let lambda=clamp(divide(rd,rounded(dd+1e-8)),0.,0.8);
        let score=rounded(lambda*rounded(rounded(2.*rd)-rounded(lambda*dd)));
        if score>best {
            best=score;
            amount=lambda;
            required=rounded4(lambda*diffusion);
            if best>=rounded(baseline*0.9999){break;}
        }
    }
    if amount==0. {return vec4f(0.);}
    let confidence=rounded(rounded(min(divide(best,baseline),1.)*estimate.motion.z)*settings.z);
    let k=rounded(1.-amount);
    let update=divide(k,rounded(rounded(k*k)+0.5));
    let error=rounded4(rounded4(center-prior)-required);
    let raw=rounded4(rounded4(prior-center)+rounded4(update*error));
    let cap=rounded4(abs(required)*1.15);
    return vec4f(rounded4(clamp(raw,-cap,cap)*confidence).xyz,confidence);
}

@compute @workgroup_size(8,8)
fn reconstruct_detail(@builtin(global_invocation_id) id:vec3u){
    let p=id.xy;
    if any(p>=dense.header.xy){return;}
    let center=textureLoad(center_frame,vec2i(p),0);
    var delta=vec4f(0.);
    if exposure.flags.z==0u {delta=textureLoad(accumulation,vec2i(p),0);}
    let branch=exposure.flags.y;
    if dense.header.w!=0u {
        if all(p==vec2u(0u)){atomicOr(&stopped,branch);}
    }else if (atomicLoad(&stopped)&branch)==0u {
        delta=rounded4(delta+correction(p,center));
    }
    if exposure.flags.w==0u {textureStore(output_frame,vec2i(p),delta);return;}
    if all(delta==vec4f(0.)){textureStore(output_frame,vec2i(p),center);return;}
    let gain=exposure.color.w;
    let limited=min(gain,rounded(1.+rounded(rounded(gain-1.)*0.2)));
    let factor=divide(limited,max(delta.w,0.25));
    let rgb=rounded4(center+rounded4(delta*factor)).xyz;
    textureStore(output_frame,vec2i(p),vec4f(rgb,center.w));
}
