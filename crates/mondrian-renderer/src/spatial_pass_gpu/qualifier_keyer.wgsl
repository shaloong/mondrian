// The direct entry consumes only bindings 0..2. Other entries preserve the
// original image for the guide, output RGB and straight coverage.
struct Controls {
    hue: vec4f, saturation: vec4f, luminance: vec4f, coefficients_mode: vec4f,
    volume: vec4f, cuts: vec4f, filters: vec4f, tone_blur: vec4f,
    bounds: vec4f, rotation_gate: vec4f, emission: vec4f, plan: vec4f,
    samples: array<vec4f,16>, reaches: array<vec4f,4>,
}
@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var destination: texture_storage_2d<rgba32float,write>;
@group(0) @binding(2) var<uniform> c: Controls;
@group(0) @binding(3) var<storage,read> plane: array<f32>;
@group(0) @binding(4) var<storage,read_write> next_plane: array<f32>;
@group(0) @binding(5) var<storage,read_write> extrema: array<f32>;
@group(0) @binding(6) var<uniform> step_info: vec4u;

fn eligible(v: vec4f) -> bool {
    let a=bitcast<u32>(v.a);
    return a>0u && a<=0x7f800000u && all((bitcast<vec3u>(v.rgb) & vec3u(0x7fffffffu)) < vec3u(0x7f800000u));
}

// Keep the scalar rounding points of the authoring kernel. A one-bit change
// before a zero-softness predicate switches a whole region of the mask.
fn dot3(a: vec3f,b: vec3f)->f32 {
    return round32(round32(round32(a.x*b.x)+round32(a.y*b.y))+round32(a.z*b.z));
}

fn ramp(a: f32,b: f32,x: f32)->f32 {
    if b <= a { return select(0.,1.,x>=b); }
    let t = clamp(divide(round32(x-a),round32(b-a)),0.,1.);
    return round32(round32(t*t)*round32(3.-2.*t));
}

fn interval(x: f32,limits: vec4f)->f32 {
    if limits.w == 0. { return 1.; }
    if limits.z == 0. { return select(0.,1.,x>=limits.x && x<=limits.y); }
    return round32(ramp(limits.x-limits.z,limits.x,x)*(1.-ramp(limits.y,limits.y+limits.z,x)));
}

fn lightness(rgb: vec3f)->f32 {
    let v=max(0.,dot3(max(rgb,vec3f(0.)),c.coefficients_mode.xyz));
    return divide(v,round32(1.+v));
}

fn select_color(input_rgb: vec3f)->f32 {
    let rgb=max(input_rgb,vec3f(0.));
    let peak=max(max(rgb.r,rgb.g),rgb.b);
    if c.coefficients_mode.w==1. {
        let scale=round32(1.+peak);
        let p=vec3f(divide(rgb.r,scale),divide(rgb.g,scale),divide(rgb.b,scale));
        var include_matte=0.;
        var exclude_matte=0.;
        for(var i=0u;i<u32(c.volume.z);i++){
            let sample_point=c.samples[i];
            let delta=p-sample_point.xyz;
            let d=rounded_sqrt(dot3(delta,delta));
            let contribution=1.-ramp(c.volume.x,c.volume.x+c.volume.y,d);
            if sample_point.w==0. { include_matte=max(include_matte,contribution); }
            else { exclude_matte=max(exclude_matte,contribution); }
        }
        return round32(include_matte*(1.-exclude_matte));
    }
    if c.coefficients_mode.w!=0. || c.hue.w+c.saturation.w+c.luminance.w==0. { return 0.; }
    let chroma=peak-min(min(rgb.r,rgb.g),rgb.b);
    var hue=0.;
    var sat=0.;
    if chroma>1.1920928955078125e-7 && peak>1.1920928955078125e-7 {
        var sector=0.;
        if peak==rgb.r {
            let red_sector=divide(rgb.g-rgb.b,chroma);
            sector=red_sector-6.*floor(divide(red_sector,6.));
        } else if peak==rgb.g {
            sector=divide(rgb.b-rgb.r,chroma)+2.;
        } else {
            sector=divide(rgb.r-rgb.g,chroma)+4.;
        }
        hue=divide(round32(sector),6.);
        sat=clamp(divide(chroma,peak),0.,1.);
    }
    var h=1.;
    if c.hue.w!=0. && c.hue.y<0.5 {
        let delta=abs(hue-c.hue.x);
        h=1.-ramp(c.hue.y,min(c.hue.y+c.hue.z,0.5),min(delta,1.-delta));
    }
    return round32(round32(h*interval(sat,c.saturation))*interval(lightness(rgb),c.luminance));
}

fn blend_channel(a:f32,b:f32,t:f32)->f32 {
    return round32(round32(a*(1.-t))+round32(b*t));
}

fn filtered(p:vec2u,rgb:vec3f)->vec3f {
    let amount=c.filters.x;
    if amount==0. { return rgb; }
    var totals=vec3f(0.);
    var count=0.;
    let end=min(p+1u,textureDimensions(source)-1u);
    let start=max(p,vec2u(1u))-1u;
    for(var y=start.y;y<=end.y;y++){
        for(var x=start.x;x<=end.x;x++){
            let s=textureLoad(source,vec2u(x,y),0);
            if eligible(s) {
                totals+=max(s.rgb,vec3f(0.));
                count+=1.;
            }
        }
    }
    return vec3f(blend_channel(rgb.r,divide(totals.r,count),amount),
                 blend_channel(rgb.g,divide(totals.g,count),amount),
                 blend_channel(rgb.b,divide(totals.b,count),amount));
}

fn seed(p:vec2u,v:vec4f)->f32 {
    var m=1.;
    if eligible(v) {
        let raw=select_color(filtered(p,v.rgb));
        m=select(raw,1.-raw,c.volume.w!=0.);
    }
    if c.cuts.x>0. { m=clamp(divide(m-c.cuts.x,1.-c.cuts.x),0.,1.); }
    if c.cuts.y>0. { m=clamp(divide(m,1.-c.cuts.y),0.,1.); }
    if c.cuts.z>0. { m=clamp(round32(m*(1.-c.cuts.z)),0.,1.); }
    if c.cuts.w==0. { return select(0.,1.,m>0.); }
    if c.cuts.w<1. { m=clamp(divide(m,c.cuts.w),0.,1.); }
    return m;
}

fn ratio(m:f32)->f32 {
    return clamp(m+4.*c.filters.y*m*(1.-m),0.,1.);
}

fn tone(v:vec4f,m:f32)->f32 {
    if !eligible(v) { return 1.; }
    let l=lightness(v.rgb);
    let dark=1.-ramp(0.,0.5,l);
    let bright=ramp(0.5,1.,l);
    let weights=vec3f(dark,1.-dark-bright,bright);
    return clamp(m*dot3(weights,c.tone_blur.xyz),0.,1.);
}

fn gate(p:vec2u)->f32 {
    if c.emission.x==0. { return 1.; }
    var result=0.;
    if all(c.bounds.zw>vec2f(0.)) {
        let size=textureDimensions(source);
        let dx=divide(f32(p.x)+0.5,f32(size.x))-c.bounds.x;
        let dy=divide(f32(p.y)+0.5,f32(size.y))-c.bounds.y;
        let nx=divide(round32(round32(dx*c.rotation_gate.y)+round32(dy*c.rotation_gate.x)),c.bounds.z);
        let ny=divide(round32(round32(-dx*c.rotation_gate.x)+round32(dy*c.rotation_gate.y)),c.bounds.w);
        var q=max(abs(nx),abs(ny));
        if c.emission.x==2. {
            q=rounded_sqrt(round32(round32(nx*nx)+round32(ny*ny)));
        }
        result=1.-ramp(1.-c.rotation_gate.z,1.+c.rotation_gate.z,q);
    }
    return select(result,1.-result,c.rotation_gate.w!=0.);
}

fn emit(p:vec2u,v:vec4f,value:f32) {
    let m=clamp(value*gate(p),0.,1.);
    let preview=c.emission.y!=0.;
    if c.emission.z==0. {
        textureStore(destination,p,vec4f(select(vec3f(0.),vec3f(m),preview),m));
    } else {
        let matte=select(m,1.-m,c.emission.w!=0.);
        let masked=vec4f(v.rgb,clamp(v.a,0.,1.)*matte);
        textureStore(destination,p,select(masked,vec4f(vec3f(matte),1.),preview));
    }
}

@compute @workgroup_size(16,16)
fn direct(@builtin(global_invocation_id) id:vec3u){
    if any(id.xy>=textureDimensions(source)){return;}
    let v=textureLoad(source,id.xy,0);
    emit(id.xy,v,tone(v,ratio(seed(id.xy,v))));
}

@compute @workgroup_size(16,16)
fn build_matte(@builtin(global_invocation_id) id:vec3u){
    let size=textureDimensions(source);
    if any(id.xy>=size){return;}
    let v=textureLoad(source,id.xy,0);
    var m=seed(id.xy,v);
    if c.tone_blur.w==0.{ m=ratio(m); }
    if c.plan.x==1.{ m=tone(v,m); }
    next_plane[id.y*size.x+id.x]=m;
}

// Each lane owns a disjoint segment. A 128-pixel restart bounds drift and
// increases parallelism on wide rasters. The sum is updated in compensated
// precision; replicated tails contribute a count instead of a sampling loop.
@compute @workgroup_size(64)
fn box_axis(@builtin(global_invocation_id) id:vec3u){
    let size=textureDimensions(source);
    let vertical=step_info.z!=0u;
    let length=select(size.x,size.y,vertical);
    if id.x>=select(size.y,size.x,vertical){return;}
    let offset=select(id.x*size.x,id.x,vertical);
    let stride=select(1u,size.x,vertical);
    let r=i32(step_info.x);
    let edge=bitcast<f32>(step_info.y);
    let segment=select(1u,128u,r>4);
    let start=i32(id.y*segment);
    let last=i32(length)-1;
    let end=min(start+i32(segment),last+1);
    let left=max(0,start-r);
    let right=min(last,start+r);
    var total=product(f32(max(0,r-start)),plane[offset]);
    total=add_pair(total,product(f32(max(0,start+r-last)),plane[offset+u32(last)*stride]));
    for(var i=left;i<=right;i++) {
        total=add_pair(total,Pair(plane[offset+u32(i)*stride],0.));
    }
    let norm=sum(f32(2*r+1),2.*edge);
    for(var pos=start;pos<end;pos++){
        let incoming=plane[offset+u32(min(last,pos+r+1))*stride];
        var weighted=total;
        if edge>0. {
            let outer=plane[offset+u32(max(0,pos-r-1))*stride];
            weighted=add_pair(weighted,mul_pair(sum(outer,incoming),Pair(edge,0.)));
        }
        let value=div_pair(weighted,norm).x;
        next_plane[offset+u32(pos)*stride]=select(value,ratio(value),step_info.w!=0u);
        let outgoing=plane[offset+u32(max(0,pos-r))*stride];
        total=add_pair(total,sum(incoming,-outgoing));
    }
}

fn extreme(a:f32,b:f32)->f32 {
    return select(min(a,b),max(a,b),step_info.w!=0u);
}

fn half_width(dy:u32)->u32 {
    if dy==0u { return u32(c.plan.y); }
    let index=(dy-1u)/2u;
    let packed=u32(c.reaches[index/4u][index%4u]);
    return (packed>>(((dy-1u)%2u)*8u))&255u;
}

// For each dy, two adjacent or overlapping horizontal intervals give
// precisely the desired row. Clamping an interval centre to the raster
// cannot extend it beyond that row's footprint.
@compute @workgroup_size(16,16)
fn morph_level(@builtin(global_invocation_id) id:vec3u){
    let size=textureDimensions(source);
    if any(id.xy>=size){return;}
    let base=step_info.x;
    let index=id.y*size.x+id.x;
    var m=plane[index];
    if base!=0u { m=extrema[index]; }
    for(var dy=step_info.y;dy<step_info.z;dy++){
        let d=half_width(dy)-base;
        let x0=max(id.x,d)-d;
        let x1=min(id.x+d,size.x-1u);
        // All clipped rows have no wider support than their in-bounds copy.
        if id.y>=dy{
            let row=(id.y-dy)*size.x;
            m=extreme(m,extreme(plane[row+x0],plane[row+x1]));
        }
        if dy!=0u && id.y+dy<size.y{
            let row=(id.y+dy)*size.x;
            m=extreme(m,extreme(plane[row+x0],plane[row+x1]));
        }
    }
    extrema[index]=m;
    if step_info.y!=0u {
        let d=max(1u,base);
        let row=id.y*size.x;
        let v=extreme(plane[row+max(id.x,d)-d],plane[row+min(id.x+d,size.x-1u)]);
        next_plane[index]=select(v,extreme(v,plane[index]),base==0u);
    }
}

@compute @workgroup_size(16,16)
fn tone_stage(@builtin(global_invocation_id) id:vec3u){
    let size=textureDimensions(source);
    if any(id.xy>=size){return;}
    let i=id.y*size.x+id.x;
    next_plane[i]=tone(textureLoad(source,id.xy,0),plane[i]);
}

fn guided(p:vec2u,v:vec4f,m:f32)->f32 {
    if !eligible(v){return m;}
    let size=textureDimensions(source);
    let start=max(p,vec2u(1u))-1u;
    let end=min(p+1u,size-1u);
    var weights=0.;
    var values=0.;
    for(var y=start.y;y<=end.y;y++){
        for(var x=start.x;x<=end.x;x++){
            let s=textureLoad(source,vec2u(x,y),0);
            if eligible(s) {
                let delta=s.rgb-v.rgb;
                let w=exp(-dot3(delta,delta)/c.filters.w);
                weights+=w;
                values+=w*plane[y*size.x+x];
            }
        }
    }
    return blend_channel(m,values/weights,c.filters.z);
}

@compute @workgroup_size(16,16)
fn finish(@builtin(global_invocation_id) id:vec3u){
    let size=textureDimensions(source);
    if any(id.xy>=size){return;}
    let v=textureLoad(source,id.xy,0);
    var m=plane[id.y*size.x+id.x];
    if c.filters.z>0. { m=guided(id.xy,v,m); } else { m=tone(v,m); }
    emit(id.xy,v,m);
}
