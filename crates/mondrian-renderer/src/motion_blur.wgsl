// The motion estimator and consistency test always observe the guide.
// The reconstruction may sample an independent, registered picture.
@group(0) @binding(8) var guide_start:texture_2d<f32>;
@group(0) @binding(9) var guide_end:texture_2d<f32>;
@group(0) @binding(10) var mask_start:texture_2d<f32>;
@group(0) @binding(11) var mask_end:texture_2d<f32>;

fn motion_coverage(src:vec4f,channel:u32)->f32 {
    if channel==5u {return clamp(dot(src.rgb,exposure.mask_luma.xyz),0.,1.);}
    return clamp(src[channel-1u],0.,1.);
}

fn associate_pixel(p:vec4f)->vec4f{
    let alpha=max(p.w,0.);
    return vec4f(rounded4(p*alpha).xyz,alpha);
}
fn fraction_color(value:vec4f,d:f32)->vec4f{
    return vec4f(divide(value.x,d),divide(value.y,d),divide(value.z,d),divide(value.w,d));
}

@compute @workgroup_size(8,8)
fn integrate_shutter(@builtin(global_invocation_id) id:vec3u){
    let p=id.xy;
    if any(p>=textureDimensions(center_frame)){return;}
    let center=textureLoad(center_frame,vec2i(p),0);
    let base=associate_pixel(center);
    var delta=vec4f(0.);
    if exposure.flags.z==0u {delta=textureLoad(accumulation,vec2i(p),0);}
    let branch=exposure.flags.y;
    let interpolate=branch==4u;
    let unwarped=branch==8u;
    let cut=!unwarped && dense.header.w!=0u;
    let view=exposure.warp.w&255u;
    let channel=exposure.warp.w>>8u;
    if view!=0u {
        var field=vec3f(0.);
        if !unwarped && !cut && all(p>=exposure.bounds.xy) && all(p<exposure.bounds.zw) {
            let limit=bitcast<f32>(exposure.warp.x);
            if view==2u {
                let far=textureLoad(guide_end,vec2i(p),0);
                field=checked_warp(0u,1u,p,far,guide_start,exposure.color.xyz,limit).motion.xyz;
            } else {
                let near=textureLoad(guide_start,vec2i(p),0);
                field=checked_warp(0u,0u,p,near,guide_end,exposure.color.xyz,limit).motion.xyz;
            }
        }
        let vector=clamp(vec2f(0.5)+field.xy/64.,vec2f(0.),vec2f(1.));
        let rgb=select(vec3f(vector,field.z),field.zzz,view==3u);
        textureStore(output_frame,vec2i(p),vec4f(rgb,1.));
        return;
    }
    if unwarped || (cut && interpolate) {
        let near=textureLoad(origin_frame,vec2i(p),0);
        let far=textureLoad(endpoint_frame,vec2i(p),0);
        if cut && exposure.color.w==1. {
            textureStore(output_frame,vec2i(p),select(near,far,exposure.phases[0].x>=0.5));
            return;
        }
        let a=rounded4(associate_pixel(near)-base);
        let b=rounded4(associate_pixel(far)-base);
        var weights=exposure.phases[0].xy;
        if cut {
            var ends=0.;
            for(var i=0u;i<exposure.flags.x;i++){
                ends+=select(0.,1.,exposure.phases[i/4u][i%4u]>=0.5);
            }
            weights=vec2f(f32(exposure.flags.x)-ends,ends);
        }
        delta=rounded4(delta+rounded4(rounded4(a*weights.x)+rounded4(b*weights.y)));
    }else if cut {
        if all(p==vec2u(0u)){atomicOr(&stopped,branch);}
    }else if (atomicLoad(&stopped)&branch)==0u && exposure.flags.x!=0u {
        let near=textureLoad(origin_frame,vec2i(p),0);
        let far=textureLoad(endpoint_frame,vec2i(p),0);
        var masks=vec2f(1.);
        if channel!=0u {
            masks=vec2f(motion_coverage(textureLoad(mask_start,vec2i(p),0),channel),
                        motion_coverage(textureLoad(mask_end,vec2i(p),0),channel));
        }
        var forward=vec4f(0.,0.,0.,1.);
        var backward=forward;
        if all(p>=exposure.bounds.xy) && all(p<exposure.bounds.zw) {
            let tolerance_squared=bitcast<f32>(exposure.warp.x);
            forward=checked_warp(0u,0u,p,textureLoad(guide_start,vec2i(p),0),guide_end,exposure.color.xyz,tolerance_squared).motion;
            if exposure.warp.y==0u {
                backward=checked_warp(0u,1u,p,textureLoad(guide_end,vec2i(p),0),guide_start,exposure.color.xyz,tolerance_squared).motion;
            }
        }
        for(var i=0u;i<exposure.flags.x;i++){
            let t=exposure.phases[i/4u][i%4u];
            if t==1. {
                delta=rounded4(delta+rounded4(associate_pixel(far)-base));
                continue;
            }
            var weighted=vec4f(0.);
            var weight=0.;
            for(var k=0u;k<2u;k++){
                let motion=select(forward,backward,k==1u);
                if motion.w!=0. {continue;}
                let offset=select(t,1.-t,k==1u);
                var loc=vec2f(p)-vec2f(rounded(offset*motion.x),rounded(offset*motion.y));
                if any(loc<vec2f(0.)) || any(loc>vec2f(dense.header.xy-vec2u(1u))) {continue;}
                if exposure.warp.z!=0u {loc=floor(loc+vec2f(0.5));}
                var pixel=vec4f(0.);
                if k==0u {pixel=flow_sample(origin_frame,loc);}
                else {pixel=flow_sample(endpoint_frame,loc);}
                let factor=rounded((1.-offset)*motion.z);
                weighted=rounded4(weighted+rounded4((associate_pixel(pixel)-base)*factor));
                weight=rounded(weight+factor);
            }
            if interpolate && weight<0.25 {
                let missing=0.25-weight;
                let low=rounded4((associate_pixel(near)-base)*rounded(missing*(1.-t)));
                let high=rounded4((associate_pixel(far)-base)*rounded(missing*t));
                weighted=rounded4(weighted+rounded4(low+high));
            }
            var contribution=fraction_color(weighted,max(weight,0.25));
            if channel!=0u {
                let amount=rounded(rounded(masks.x*(1.-t))+rounded(masks.y*t));
                let low=rounded4(rounded4(associate_pixel(near)-base)*(1.-t));
                let high=rounded4(rounded4(associate_pixel(far)-base)*t);
                contribution=rounded4(rounded4(rounded4(low+high)*(1.-amount))+rounded4(contribution*amount));
            }
            delta=rounded4(delta+contribution);
        }
    }
    if exposure.flags.w==0u {textureStore(output_frame,vec2i(p),delta);return;}
    if all(delta==vec4f(0.)){textureStore(output_frame,vec2i(p),center);return;}
    let value=rounded4(base+fraction_color(delta,exposure.color.w));
    var result=vec4f(0.);
    if value.w>0. {result=vec4f(fraction_color(value,value.w).xyz,value.w);}
    textureStore(output_frame,vec2i(p),result);
}
