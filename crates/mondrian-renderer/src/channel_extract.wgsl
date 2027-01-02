// Same texture layout and exact center convention as data-plane mattes.
// Every tap is converted before filtering. Integer samples are never blended.
fn extract_depth(sample_bits:u32)->f32 {
    let cfg = params.selection;
    let b = select(cfg.y,cfg.z,cfg.w!=0u);
    let w = select(cfg.z,cfg.y,cfg.w!=0u);
    if b==w {
        return select(0.,1.,((b>>31u)!=0u || sample_bits>=b) != (cfg.w!=0u));
    }
    if sample_bits == b { return 0.; }
    if sample_bits == w { return 1.; }
    let z = bitcast<f32>(sample_bits);
    let numerator = depth_difference(z,bitcast<f32>(b));
    let denominator = depth_difference(bitcast<f32>(w),bitcast<f32>(b));
    return depth_ratio(numerator,denominator);
}

fn extract_id(code: u32)->vec3f {
    var c = code ^ (code >> 16u);
    c *= 0x7feb352du;
    c ^= c >> 15u;
    c *= 0x846ca68bu;
    c ^= c >> 16u;
    return vec3f(vec3u(c,c>>8u,c>>16u)&vec3u(255u)) * (1./255.);
}

fn extract_sample(p:vec2u)->vec4f {
    let value = texel(p);
    let bits = bitcast<vec4u>(value);
    if bits.w != 0x3f800000u || any((bits.xyz & vec3u(0x7fffffffu)) >= vec3u(0x7f800000u)) {
        return vec4f(0.);
    }
    var color:vec3f;
    switch params.selection.x {
        case 0u: {
            let z = select(bits.x,0u,bits.x==0x80000000u);
            if z >= 0x80000000u || any(value.yz!=vec2f(0.)) { return vec4f(0.); }
            color=vec3f(extract_depth(z));
        }
        case 1u: {
            if value.z!=0. { return vec4f(0.); }
            color=value.xyz;
        }
        case 2u: { color=rounded4(value*0.5).xyz + vec3f(0.5); }
        case 3u: {
            if value.x<0. || value.x>1. || any(value.yz!=vec2f(0.)) { return vec4f(0.); }
            color=vec3f(value.x);
        }
        case 4u: { color=value.xyz; }
        case 5u: {
            if !id_valid(value) { return vec4f(0.); }
            color=extract_id(u32(value.x) | (u32(value.y)<<16u));
        }
        case 6u: {
            if value.z!=0. { return vec4f(0.); }
            let size = textureDimensions(data_image);
            color=vec3f(rounded(divide(value.x,f32(size.x))*0.5)+0.5,
                        rounded(divide(value.y,f32(size.y))*0.5)+0.5,0.);
        }
        default: { return vec4f(0.); }
    }
    if params.window.y != 0u { color = clamp(color, vec3f(0.),vec3f(1.)); }
    return vec4f(color,1.);
}

@compute @workgroup_size(8,8)
fn extract_channel(@builtin(global_invocation_id) id:vec3u) {
    let size=textureDimensions(source_image);
    if any(id.xy>=size) {return;}
    let center=extract_sample(id.xy);
    if params.window.x == 0u || center.w == 0. {
        textureStore(output_image,id.xy,center);
        return;
    }
    var sum=vec4f(0.);
    for (var y=-1; y<=1;y++) {
        for (var x=-1; x<=1;x++) {
            var v=center;
            if x!=0 || y!=0 {
                let q=clamp(vec2i(id.xy)+vec2i(x,y),vec2i(0),vec2i(size)-1);
                v=extract_sample(vec2u(q));
            }
            let weight=select(0.25,0.5,x==0)*select(0.25,0.5,y==0);
            sum=rounded4(sum+rounded4(v*weight));
        }
    }
    let finite=vec3f(bitcast<f32>(0x7f7fffffu));
    let color=vec3f(divide(sum.x,sum.w),divide(sum.y,sum.w),divide(sum.z,sum.w));
    textureStore(output_image,id.xy,vec4f(clamp(color,-finite,finite),1.));
}
