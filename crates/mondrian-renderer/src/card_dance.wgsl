// Shared float_pair.wgsl provides round32. All discontinuous decisions
// use explicit scalar rounding before an add or subtract can contract.
struct Card {
    u: vec4f,
    v: vec4f,
    w: vec4f,
    depth: vec4f,
    illumination: vec4f,
    links: vec4u,
}
@group(0) @binding(0) var front: texture_2d<f32>;
@group(0) @binding(1) var output_image: texture_storage_2d<rgba32float, write>;
@group(0) @binding(2) var<uniform> data: array<vec4u,32>;
@group(0) @binding(3) var<storage,read_write> bins: array<atomic<u32>>;
@group(0) @binding(4) var<storage,read_write> cards: array<Card>;
@group(0) @binding(5) var back: texture_2d<f32>;
@group(0) @binding(6) var gradient_a: texture_2d<f32>;
@group(0) @binding(7) var gradient_b: texture_2d<f32>;

fn row(i:u32)->vec4f{return bitcast<vec4f>(data[i]);}
fn product32(a:f32,b:f32)->f32{return round32(a*b);}
fn rounded3(a:vec3f)->vec3f{return vec3f(round32(a.x),round32(a.y),round32(a.z));}
fn rounded4(a:vec4f)->vec4f{return vec4f(rounded3(a.xyz),round32(a.w));}
fn dot3(a:vec3f,b:vec3f)->f32{
    let v=rounded3(a*b);
    return round32(round32(v.x+v.y)+v.z);
}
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

fn mapped(index:u32,p:vec2f)->vec2f{
    return vec2f(dot3(row(index).xyz,vec3f(p,1.)),dot3(row(index+1u).xyz,vec3f(p,1.)));
}

fn load_texel(image:texture_2d<f32>,p:vec2i,associated:bool)->vec4f{
    let value=textureLoad(image,p,0);
    if any((bitcast<vec4u>(value)&vec4u(0x7f800000u))==vec4u(0x7f800000u)){return vec4f(0.);}
    let alpha=clamp(value.w,0.,1.);
    return select(value,vec4f(rounded3(value.xyz*alpha),alpha),associated);
}

fn interpolate(a:vec4f,b:vec4f,t:f32)->vec4f{
    return rounded4(rounded4(a*round32(1.-t))+rounded4(b*t));
}

fn read_uv(image:texture_2d<f32>,uv:vec2f,associated:bool)->vec4f{
    let dims=vec2i(textureDimensions(image));
    let scaled=vec2f(product32(uv.x,f32(dims.x)),product32(uv.y,f32(dims.y)));
    let p=clamp(scaled-vec2f(0.5),vec2f(0.),vec2f(dims-vec2i(1)));
    let f=fract(p);
    let lo=vec2i(p);
    let hi=min(lo+vec2i(1),dims-vec2i(1));
    let top=interpolate(load_texel(image,lo,associated),load_texel(image,vec2i(hi.x,lo.y),associated),f.x);
    let bottom=interpolate(load_texel(image,vec2i(lo.x,hi.y),associated),load_texel(image,hi,associated),f.x);
    return interpolate(top,bottom,f.y);
}
