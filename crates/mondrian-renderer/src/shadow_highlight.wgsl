// Whole-frame statistics are complete before the first dispatch here.
// Samples vote independently after their own continuous clip stretch.
struct ShadowControls {
    luma_slot: vec4f,
    radii_widths: vec4f,
    amounts: vec4f,
    gains: vec4f,
    finish: vec4f,
}
@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var output: texture_storage_2d<rgba32float,write>;
@group(0) @binding(2) var<uniform> grade: ShadowControls;
@group(0) @binding(3) var<storage,read_write> stats: HistogramData;
@group(0) @binding(4) var boxes: texture_2d<f32>;

fn anchors(slot:u32) -> vec2f {
    return vec2f(stats.frames[slot].lower[3], stats.frames[slot].upper[3]);
}

fn stretched(y:f32, clip:vec2f) -> f32 {
    let t = min(y,1.);
    if clip.y <= clip.x { return t; }
    if t <= clip.x { return 0.; }
    if t >= clip.y { return 1.; }
    return divide(t - clip.x,clip.y - clip.x);
}

var<workgroup> dark: atomic<u32>;
var<workgroup> bright: atomic<u32>;

@compute @workgroup_size(16,16)
fn masses(@builtin(global_invocation_id) id:vec3u, @builtin(local_invocation_index) lane:u32) {
    let slot = u32(grade.luma_slot.w);
    if slot >= stats.run.x && slot <= stats.run.y {
        let clip = anchors(slot);
        let size = textureDimensions(source);
        var d = 0u;
        var b = 0u;
        for (var j = 0u; j < 4u; j++) {
            for (var i = 0u; i < 4u; i++) {
                let coord = (id.xy / 16u) * 64u + (id.xy % 16u) + vec2u(i,j) * 16u;
                if all(coord < size) {
                    let y = hist_active_luma(textureLoad(source,coord,0),grade.luma_slot.xyz);
                    if y > 0. {
                        let code = f32(hist_quantize(stretched(y,clip)));
                        d += select(0u,1u,code < grade.finish.z * 255.);
                        b += select(0u,1u,code > grade.finish.w * 255.);
                    }
                }
            }
        }
        if d > 0u { atomicAdd(&dark,d); }
        if b > 0u { atomicAdd(&bright,b); }
    }
    workgroupBarrier();
    if lane == 0u {
        atomicAdd(&stats.frames[slot].dark,atomicLoad(&dark));
        atomicAdd(&stats.frames[slot].bright,atomicLoad(&bright));
    }
}

// Sum chronological, individually rounded amounts before normalizing the
// final percentage. An empty frame has no vote even when cuts are disabled.
fn strength() -> vec2f {
    if grade.amounts.z == 0. { return grade.amounts.xy; }
    var shadow = Pair(0.);
    var highlight = Pair(0.);
    var n = 0.;
    for (var i = stats.run.x; i <= stats.run.y; i++) {
        let votes = f32(atomicLoad(&stats.frames[i].count));
        if votes > 0. {
            let a = divide(f32(atomicLoad(&stats.frames[i].dark)),votes);
            let b = divide(f32(atomicLoad(&stats.frames[i].bright)),votes);
            let value = min(vec2f(100.),(100. * vec2f(a,b)) / grade.amounts.w);
            shadow = add_pair(shadow,Pair(value.x,0.));
            highlight = add_pair(highlight,Pair(value.y,0.));
            n += 1.;
        }
    }
    if n == 0. { return vec2f(0.); }
    return vec2f(divide(div_pair(shadow,Pair(n,0.)).x,100.),
                 divide(div_pair(highlight,Pair(n,0.)).x,100.));
}

// Each lane slides a finite-length block. The residual keeps subtraction
// stable across sharp discontinuities. Counts are exact (at most 201^2).
struct Box {
    total: Pair,
    weight: f32,
}

fn push(acc:Box, value:vec2f) -> Box {
    return Box(add_pair(acc.total,Pair(value.x,0.)),acc.weight+value.y);
}

fn exchange(acc:Box, leaving:vec2f, entering:vec2f) -> Box {
    return Box(add_pair(acc.total,sum(entering.x,-leaving.x)),acc.weight+(entering.y-leaving.y));
}

// Eight rows of 256 samples plus two 100-pixel borders and a padding lane.
// Only the needed border is fetched. A negative tone denotes ineligibility.
var<workgroup> tones:array<f32,3656>;

fn horizontal_tap(index:u32) -> vec2f {
    let t = tones[index];
    return vec2f(max(0.,t), select(0.,1.,t>=0.));
}

fn first_horizontal(x:u32, radius:u32) -> Box {
    var acc:Box;
    for (var i=x-radius;i<=x+radius;i++) {
        acc = push(acc,horizontal_tap(i));
    }
    return acc;
}

@compute @workgroup_size(64)
fn horizontal(@builtin(workgroup_id) block:vec3u, @builtin(local_invocation_index) lane:u32) {
    let size = textureDimensions(source);
    let radii = vec2u(grade.radii_widths.xy);
    let radius = max(radii.x,radii.y);
    let start = block.xy * vec2u(256,8);
    let width = min(256u,size.x-start.x) + 2u*radius;
    let rows = min(8u,size.y-start.y);
    let clip = anchors(stats.run.z);
    for (var i = lane;i<rows*width;i+=64u) {
        let x = i%width;
        let row = i/width;
        let coord = vec2u(u32(clamp(i32(start.x+x)-i32(radius),0,i32(size.x)-1)),start.y+row);
        let value = hist_active_luma(textureLoad(source,coord,0),grade.luma_slot.xyz);
        tones[row*457u+x] = select(-1.,stretched(value,clip),value>0.);
    }
    workgroupBarrier();

    let row = lane/8u;
    let left = (lane%8u)*32u;
    let base = start + vec2u(left,row);
    if any(base>=size) { return; }
    let first = row*457u+left+radius;
    var a = first_horizontal(first,radii.x);
    var b:Box;
    if radii.x != radii.y { b = first_horizontal(first,radii.y); }
    let count = min(32u,size.x-base.x);
    for (var j=0u;j<count;j++) {
        if j>0u {
            let i = first+j;
            a=exchange(a,horizontal_tap(i-1u-radii.x),horizontal_tap(i+radii.x));
            if radii.x != radii.y {
                b=exchange(b,horizontal_tap(i-1u-radii.y),horizontal_tap(i+radii.y));
            }
        }
        textureStore(output,base+vec2u(j,0u),vec4f(a.total.x,a.weight,b.total.x,b.weight));
    }
}

fn finite_rgb(v:vec3f) -> bool {
    return all((bitcast<vec3u>(v) & vec3u(0x7fffffffu)) < vec3u(0x7f800000u));
}

fn luminance(rgb:vec3f) -> f32 {
    let k = grade.luma_slot.xyz;
    let rg = round32(round32(rgb.r*k.r)+round32(rgb.g*k.g));
    return round32(rg+round32(rgb.b*k.b));
}

fn shadow_weight(t:f32) -> f32 {
    return clamp(1. - divide(t,grade.radii_widths.z),0.,1.);
}

fn highlight_weight(t:f32) -> f32 {
    let width = grade.radii_widths.w;
    return clamp(divide(t-(1.-width),width),0.,1.);
}

fn recover(original:vec4f, clip:vec2f, means:vec2f, amounts:vec2f) -> vec4f {
    let y = hist_active_luma(original,grade.luma_slot.xyz);
    if y<=0. || grade.finish.y>=1. { return original; }
    let t = stretched(y,clip);
    let low = round32(shadow_weight(t) * shadow_weight(means.x));
    let high = round32(highlight_weight(t) * highlight_weight(means.y));
    let lift = round32(1. + round32(round32(amounts.x*low)*grade.gains.x));
    let attenuate = round32(1. - round32(round32(amounts.y*high)*grade.gains.y));
    let gain = round32(lift*attenuate);
    let ratio = divide(t,min(1.,y));
    var rgb = rounded4(original*ratio).rgb * gain;
    if !finite_rgb(rgb) { return original; }
    let delta = clamp((lift-1.) + (1.-attenuate),0.,1.);
    let sat = clamp(1. + round32(grade.gains.w*delta),0.,2.);
    if sat != 1. {
        let y1 = luminance(rgb);
        rgb = vec3f(y1) + rounded4(vec4f((rgb-vec3f(y1))*sat,0.)).rgb;
        if !finite_rgb(rgb) { return original; }
    }
    if grade.finish.x != 0. {
        let y2 = luminance(rgb);
        if (bitcast<u32>(y2) & 0x7fffffffu)>=0x7f800000u { return original; }
        if y2>0. && y2<1. {
            let factor = round32(grade.finish.x*grade.gains.z*y2*(1.-y2)*(y2-0.5));
            rgb *= divide(y2+factor,y2);
            if !finite_rgb(rgb) { return original; }
        }
    }
    if grade.finish.y != 0. {
        let mix_value = grade.finish.y;
        rgb = rounded4(vec4f((1.-mix_value)*rgb,0.)).rgb + rounded4(mix_value*original).rgb;
    }
    return select(original,vec4f(rgb,original.a),finite_rgb(rgb));
}

fn vertical_tap(coord:vec2i,last:i32,upper:bool) -> vec2f {
    let v = textureLoad(boxes,vec2i(coord.x,clamp(coord.y,0,last)),0);
    return select(v.xy,v.zw,upper);
}

fn first_vertical(origin:vec2i,last:i32,k:i32,upper:bool) -> Box {
    var acc:Box;
    for (var offset = -k;offset<=k;offset++) {
        acc=push(acc,vertical_tap(origin+vec2i(0,offset),last,upper));
    }
    return acc;
}

fn slide_vertical(acc:Box,coord:vec2i,last:i32,k:i32,upper:bool) -> Box {
    return exchange(acc,vertical_tap(coord-vec2i(0,k+1),last,upper),
                        vertical_tap(coord+vec2i(0,k),last,upper));
}

fn mean(acc:Box)->f32 {
    // Only excluded pixels can have an empty neighbourhood.
    if acc.weight == 0. || acc.total.x <= 0. { return 0.; }
    // A quotient of the accumulated pair can land exactly halfway between
    // two f32 values. Compare the signed remainder in sum units, without
    // rounding it through a second division, and break ties to even.
    let q=div_pair(acc.total,Pair(acc.weight,0.)).x;
    let p=product(q,acc.weight);
    // Keep both differences separate. Reassociation into (hi + lo)
    // before subtraction discards the residual on Metal.
    let rem=round32(round32(acc.total.x-p.x)+round32(acc.total.y-p.y));
    if rem==0. || q<=0. { return q; }
    let bits=bitcast<u32>(q);
    let next=bitcast<f32>(bits+select(1u,0xffffffffu,rem<0.));
    let gap=abs(next-q)*acc.weight;
    let twice=2.*abs(rem);
    return select(q,next,twice>gap || (twice==gap && (bits & 1u)!=0u));
}

@compute @workgroup_size(64)
fn vertical(@builtin(global_invocation_id) id:vec3u) {
    let size = textureDimensions(source);
    if id.x>=size.x { return; }
    let origin = vec2i(i32(id.x),i32(id.y*64u));
    let last = i32(size.y)-1;
    let radii = vec2i(grade.radii_widths.xy);
    let clip = anchors(stats.run.z);
    let amounts = strength();
    var a = first_vertical(origin,last,radii.x,false);
    var b:Box;
    if radii.x!=radii.y { b=first_vertical(origin,last,radii.y,true); }
    let count = min(64,i32(size.y)-origin.y);
    for(var j=0;j<count;j++) {
        let coord=origin+vec2i(0,j);
        if j>0 {
            a=slide_vertical(a,coord,last,radii.x,false);
            if radii.x!=radii.y { b=slide_vertical(b,coord,last,radii.y,true); }
        }
        let m=mean(a);
        var n=m;
        if radii.x!=radii.y { n=mean(b); }
        let result=recover(textureLoad(source,coord,0),clip,vec2f(m,n),amounts);
        textureStore(output,coord,result);
    }
}
