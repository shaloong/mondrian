struct HistogramSettings {
    window:vec4u,
    trim:vec4u,
    threshold:vec4u,
    coefficients:vec4f,
}
@group(0) @binding(0) var source:texture_2d<f32>;
@group(0) @binding(1) var<uniform> controls:HistogramSettings;
@group(0) @binding(2) var<storage,read_write> statistics:HistogramData;

var<workgroup> tile:array<atomic<u32>,1024>;
var<workgroup> tile_total:atomic<u32>;
@compute @workgroup_size(16,16)
fn collect(@builtin(workgroup_id) group:vec3u,@builtin(local_invocation_id) local:vec3u,
           @builtin(local_invocation_index) lane:u32){
    let dims=textureDimensions(source);
    let origin=group.xy*64u+local.xy;
    let index=controls.window.x;
    let luma=controls.window.w!=0u;
    let rgb=!luma || (controls.window.y>1u && controls.threshold.y!=0u);
    for(var y=0u;y<64u;y+=16u){
        for(var x=0u;x<64u;x+=16u){
            let p=origin+vec2u(x,y);
            if any(p>=dims){continue;}
            let v=textureLoad(source,p,0);
            if luma {
                let light=hist_active_luma(v,controls.coefficients.xyz);
                if light<=0. {continue;}
                atomicAdd(&tile[768u+hist_quantize(light)],1u);
            }else if !hist_eligible(v){continue;}
            if rgb {
                atomicAdd(&tile[hist_quantize(v.r)],1u);
                atomicAdd(&tile[256u+hist_quantize(v.g)],1u);
                atomicAdd(&tile[512u+hist_quantize(v.b)],1u);
            }
        }
    }
    workgroupBarrier();
    if rgb {
        for(var i=lane;i<768u;i+=256u){
            let n=atomicLoad(&tile[i]);
            if n>0u {atomicAdd(&statistics.frames[index].rgb[i],n);}
        }
    }
    let n=atomicLoad(&tile[lane+select(0u,768u,luma)]);
    if n>0u {
        if luma {atomicAdd(&statistics.frames[index].luma[lane],n);}
        atomicAdd(&tile_total,n);
    }
    workgroupBarrier();
    if lane==0u {atomicAdd(&statistics.frames[index].count,atomicLoad(&tile_total));}
}

var<workgroup> counts:array<vec2u,256>;
var<workgroup> distances:array<Cdf,256>;

// Inclusive scan of a pair of 256-bin channels.
fn scan(lane:u32,v:vec2u){
    counts[lane]=v;
    workgroupBarrier();
    for(var stride=1u;stride<256u;stride*=2u){
        var prev=vec2u(0u);
        if lane>=stride {prev=counts[lane-stride];}
        workgroupBarrier();
        counts[lane]+=prev;
        workgroupBarrier();
    }
}

// One group per *adjacent* pair. The fractions are independent; accumulate
// their distances in original channel and bin order to preserve exact cuts.
@compute @workgroup_size(256)
fn boundaries(@builtin(workgroup_id) group:vec3u,@builtin(local_invocation_index) lane:u32){
    if controls.threshold.y==0u {return;}
    let left=group.x;
    let right=left+1u;
    let n=atomicLoad(&statistics.frames[left].count);
    let m=atomicLoad(&statistics.frames[right].count);
    var total=ZERO_CDF;
    for(var channel=0u;channel<3u;channel++){
        let index=channel*256u+lane;
        scan(lane,vec2u(atomicLoad(&statistics.frames[left].rgb[index]),
                        atomicLoad(&statistics.frames[right].rgb[index])));
        let cdf=counts[lane];
        distances[lane]=cdf_combine(cdf_fraction(cdf.x,max(1u,n)),cdf_fraction(cdf.y,max(1u,m)),true);
        workgroupBarrier();
        if lane==0u {
            for(var i=0u;i<255u;i++){total=cdf_combine(total,distances[i],false);}
        }
        workgroupBarrier();
    }
    if lane==0u {
        // 765*T is exact for a Float32 threshold. The preceding binary64
        // total is at least 512/765 of a normalized threshold ULP below T
        // after division, so rounding cannot move it across the threshold.
        let cut=n==0u || m==0u || !cdf_less(total,cdf_threshold(controls.threshold.xy));
        statistics.frames[right].cut_before=u32(cut);
    }
}

@compute @workgroup_size(256)
fn prepare(@builtin(workgroup_id) group:vec3u,@builtin(local_invocation_index) lane:u32){
    let frame_count=controls.window.y;
    let current=controls.window.z;
    let luma=controls.window.w!=0u;
    var start=current;
    var end=current;
    while start>0u && statistics.frames[start].cut_before==0u {start--;}
    while end+1u<frame_count && statistics.frames[end+1u].cut_before==0u {end++;}
    if group.x==0u && lane==0u {statistics.run=vec4u(start,end,current,frame_count);}
    let frame=select(current,group.x,luma);
    let channel=select(group.x,3u,luma);
    var votes=0u;
    if luma {
        votes=atomicLoad(&statistics.frames[frame].luma[lane]);
    } else {
        let index=channel*256u+lane;
        for(var i=start;i<=end;i++){votes+=atomicLoad(&statistics.frames[i].rgb[index]);}
        atomicStore(&statistics.frames[frame].rgb[index],votes);
    }
    scan(lane,vec2u(votes,0u));
    let count=counts[255u].x;
    if lane==0u && channel==0u {atomicStore(&statistics.frames[frame].count,count);}
    let lower=hist_target(controls.trim.xy,count);
    let upper=hist_target(controls.trim.zw,count);
    let prefix=counts[lane].x;
    let suffix=count-prefix+votes;
    let value=divide(f32(lane),255.);
    if prefix>=lower && prefix-votes<lower {statistics.frames[frame].lower[channel]=value;}
    if suffix>=upper && suffix-votes<upper {statistics.frames[frame].upper[channel]=value;}
}
