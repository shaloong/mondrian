// Shared histogram preparation leaves the pooled counts and the selected
// lower and upper input knots in the center frame's record.
@group(0) @binding(0) var source:texture_2d<f32>;
@group(0) @binding(1) var output_image:texture_storage_2d<rgba32float,write>;
@group(0) @binding(2) var<uniform> grade:vec4f;
@group(0) @binding(3) var<storage,read_write> statistics:HistogramData;
// Three anchors followed by three tables of 257 knots.
@group(0) @binding(4) var<storage,read_write> transfer:array<f32>;

var<workgroup> terms:array<vec4f,256>;

// A bin center is bin/255 in binary64, while its clamp endpoints arrived
// through Float32. Subtract BEFORE rounding: even an endpoint bin can supply
// the only nonzero midtone evidence in a sparse histogram.
fn anchor_term(bin:u32,frequency:u32,lower:f32,upper:f32)->vec4f {
    if frequency==0u || bin==0u || bin==255u {return vec4f(0.);}
    let value=div_pair(Pair(f32(bin),0.),Pair(255.,0.));
    var t=value;
    var complement=add_pair(Pair(1.,0.),-value);
    if upper>lower{
        let span=sum(upper,-lower);
        t=div_pair(add_pair(value,Pair(-lower,0.)),span);
        complement=div_pair(add_pair(Pair(upper,0.),-value),span);
    }
    if t.x<=0. || complement.x<=0. {return vec4f(0.);}
    let weight=mul_pair(4.*mul_pair(t,complement),Pair(f32(frequency),0.));
    return vec4f(weight,mul_pair(weight,ln_pair(t)));
}

@compute @workgroup_size(256)
fn anchors(@builtin(workgroup_id) group:vec3u,@builtin(local_invocation_index) lane:u32){
    let index=statistics.run.z;
    let ch=group.x;
    let votes=atomicLoad(&statistics.frames[index].rgb[ch*256u+lane]);
    terms[lane]=anchor_term(lane,votes,statistics.frames[index].lower[ch],statistics.frames[index].upper[ch]);
    workgroupBarrier();
    for(var stride=128u;stride>0u;stride/=2u){
        if lane<stride {
            let left=terms[lane];
            let right=terms[lane+stride];
            terms[lane]=vec4f(add_pair(left.xy,right.xy),add_pair(left.zw,right.zw));
        }
        workgroupBarrier();
    }
    if lane==0u {
        let total=terms[0];
        var ratio=0.;
        if total.x>0. {ratio=div_pair(total.zw,total.xy).x;}
        transfer[ch]=ratio;
    }
}

@compute @workgroup_size(256)
fn curves(@builtin(workgroup_id) group:vec3u,@builtin(local_invocation_index) lane:u32){
    let ch=group.x;
    let offset=3u+257u*ch;
    let logs=vec3f(transfer[0],transfer[1],transfer[2]);
    var exponent=1.;
    if all(logs<vec3f(0.)) && !all(logs==logs.xxx){
        let mean=(logs.x+logs.y+logs.z)/3.;
        exponent=1.+grade.x*(clamp(mean/logs[ch],0.25,4.)-1.);
    }
    if lane==0u{
        transfer[offset]=0.;
        transfer[offset+256u]=1.;
    }else{
        let v=f32(lane)/256.;
        transfer[offset+lane]=select(pow(v,exponent),v,exponent==1.);
    }
}

fn remap(channel:u32,original:f32,lower:f32,upper:f32)->f32{
    var t=clamp(original,0.,1.);
    if upper>lower{t=clamp(divide(round32(t-lower),round32(upper-lower)),0.,1.);}
    var mapped=t;
    if grade.x>0.{
        let u=t*256.;
        let k=min(u32(u),255u);
        let offset=3u+257u*channel+k;
        let a=transfer[offset];
        let b=transfer[offset+1u];
        mapped=round32(a+round32((b-a)*(u-f32(k))));
    }
    if grade.y==0.{return mapped;}
    return round32(round32((1.-grade.y)*mapped)+round32(grade.y*original));
}

@compute @workgroup_size(16,16)
fn correct(@builtin(global_invocation_id) id:vec3u) {
    if any(id.xy>=textureDimensions(source)){return;}
    let v=textureLoad(source,id.xy,0);
    if grade.y>=1. || !hist_eligible(v){
        textureStore(output_image,id.xy,v);
        return;
    }
    let index=statistics.run.z;
    let lower=statistics.frames[index].lower;
    let upper=statistics.frames[index].upper;
    textureStore(output_image,id.xy,vec4f(
        remap(0u,v.r,lower[0],upper[0]),remap(1u,v.g,lower[1],upper[1]),remap(2u,v.b,lower[2],upper[2]),v.a));
}
