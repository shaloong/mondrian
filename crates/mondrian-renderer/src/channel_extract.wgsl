// Same texture layout and exact center convention as data-plane mattes.
// Every tap is converted before filtering. Integer samples are never blended.
fn extract_difference(a: f32,b: f32) -> vec2f {
    let x = bitcast<u32>(a);
    let y = bitcast<u32>(b);
    let large = max(x & 0x7fffffffu,y & 0x7fffffffu);
    if large < 0x20000000u {
        let ax = scaled_magnitude(x & 0x7fffffffu);
        let by = scaled_magnitude(y & 0x7fffffffu);
        return vec2f(rounded(select(ax, -ax, (x >> 31u) != 0u) - select(by,-by,(y >> 31u) != 0u)), -64.);
    }
    if large > 0x5f800000u {
        return vec2f(rounded(rounded(a * exp2(-64.)) - rounded(b * exp2(-64.))),64.);
    }
    return vec2f(rounded(a-b),0.);
}

fn extract_ratio(n:vec2f,d:vec2f)->f32 {
    // Form a rounded mantissa quotient first, avoiding infinite estimates
    // on narrow level ranges and subnormal reciprocal estimates.
    let a = bitcast<u32>(n.x);
    let b = bitcast<u32>(d.x);
    let am = bitcast<f32>((a & 0x7fffffu) | 0x3f800000u);
    let bm = bitcast<f32>((b & 0x7fffffu) | 0x3f800000u);
    let value = bitcast<u32>(divide(am,bm));
    let exponent = i32(value>>23u) + i32((a>>23u)&255u) - i32((b>>23u)&255u) + i32(n.y - d.y);
    let sign = (a^b)&0x80000000u;
    if exponent > 254 { return bitcast<f32>(sign | 0x7f7fffffu); }
    if exponent < 1 { return 0.; }
    return bitcast<f32>(sign | (u32(exponent)<<23u) | (value & 0x7fffffu));
}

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
    let numerator = extract_difference(z,bitcast<f32>(b));
    let denominator = extract_difference(bitcast<f32>(w),bitcast<f32>(b));
    return extract_ratio(numerator,denominator);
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
