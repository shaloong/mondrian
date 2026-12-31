struct FlowControls {
    image:vec4u, // width, height, combined base, padded area
    grid:vec4u,  // columns, rows, step, node offset
    nearby:vec4u, // finer base and pitch, parent nodes, search radius
    parent:vec4u,
    flags:vec4u,
    luma:vec3f,
    probes:u32, // two 10-bit tap distances, then a brightness compensation bit
}
struct FlowStats {
    counts: array<atomic<u32>,144>,
    prior: array<u32,2>,
    ranks: array<u32,2228>,
}
@group(0) @binding(0) var flow_a:texture_2d<f32>;
@group(0) @binding(1) var flow_b:texture_2d<f32>;
@group(0) @binding(2) var<uniform> ctrl:FlowControls;
@group(0) @binding(3) var<storage,read_write> pyramid:array<u32>;
@group(0) @binding(4) var<storage,read_write> coarse:array<vec2u>;
@group(0) @binding(5) var<storage,read_write> stats:FlowStats;
@group(0) @binding(6) var<storage,read_write> field:MotionField;

fn guide_offset(k:u32) -> u32 {
    return ctrl.image.z+k*ctrl.image.w;
}
fn guide_index(p:vec2u) -> u32 {
    return (p.y+3u)*(ctrl.image.x+6u)+p.x+3u;
}
fn lookup(i:u32) -> vec4i {
    return flow_unpack(pyramid[i]);
}

@compute @workgroup_size(256)
fn flow_reset(@builtin(local_invocation_index) lane:u32){
    if lane<144u { atomicStore(&stats.counts[lane],0u); }
    if lane<2u { stats.prior[lane]=0u; }
}

var<workgroup> bins:array<atomic<u32>,64>;

@compute @workgroup_size(16,16)
fn flow_build(@builtin(global_invocation_id) id:vec3u,@builtin(local_invocation_index) lane:u32){
    let k=id.z;
    let size=ctrl.image.xy;
    let inside=all(id.xy<size+vec2u(6u));
    let p=vec2u(clamp(vec2i(id.xy)-vec2i(3),vec2i(0),vec2i(size)-vec2i(1)));
    let out_index=guide_offset(k)+id.y*(size.x+6u)+id.x;
    if ctrl.flags.x!=0u {
        if inside {
            var pixel=vec4f(0.);
            if k==0u {pixel=textureLoad(flow_a,vec2i(p),0);}
            else {pixel=textureLoad(flow_b,vec2i(p),0);}
            if any((bitcast<vec4u>(pixel)&vec4u(0x7f800000u))==vec4u(0x7f800000u)){
                atomicOr(&stats.counts[132],1u);
                pixel=vec4f(0.);
            }
            let g=flow_guide(pixel,ctrl.luma.xyz);
            pyramid[out_index]=flow_pack(g);
            if all(id.xy==p+vec2u(3u)){
                for(var c=0u;c<4u;c++){atomicAdd(&bins[16u*c+(u32(g[c])>>4u)],1u);}
            }
        }
        workgroupBarrier();
        if lane<64u {
            let count=atomicLoad(&bins[lane]);
            if count!=0u {atomicAdd(&stats.counts[64u*k+lane],count);}
        }
    }else if inside {
        let pitch=ctrl.nearby.y;
        let area=(ctrl.image.z-ctrl.nearby.x)/2u;
        let origin=ctrl.nearby.x+k*area+(p.y*2u+3u)*pitch+p.x*2u+3u;
        let total=lookup(origin)+lookup(origin+1u)+lookup(origin+pitch)+lookup(origin+pitch+1u);
        pyramid[out_index]=flow_pack((total+vec4i(2))>>vec4u(2u));
    }
}

fn hypothesis(index:u32,k:u32) -> vec2i {
    let r=ctrl.nearby.w;
    let n=2u*r+1u;
    if index<n*n {return vec2i(i32(index%n),i32(index/n))-vec2i(i32(r));}
    let t=index-n*n;
    return 2*flow_delta(stats.prior[k])+vec2i(i32(t%5u),i32(t/5u))-vec2i(2);
}
fn contains_point(q:vec2i) -> bool {
    return all(q>=vec2i(0)) && all(q<vec2i(ctrl.image.xy));
}

var<workgroup> partial:array<vec2u,256>;

@compute @workgroup_size(256)
fn flow_consensus(@builtin(workgroup_id) group:vec3u,@builtin(local_invocation_index) lane:u32){
    let k=group.z;
    let d=hypothesis(group.x,k);
    let p=((vec2u(lane%16u,lane/16u)*2u+vec2u(1u))*ctrl.image.xy)/32u;
    let q=vec2i(p)+d;
    var score=vec2u(0u);
    if contains_point(q){
        let a=lookup(guide_offset(k)+guide_index(p));
        let b=lookup(guide_offset(k^1u)+guide_index(vec2u(q)));
        score=vec2u(u32(flow_residual(a,b)),1u);
    }
    partial[lane]=score;
    for(var gap=128u;gap>0u;gap>>=1u){
        workgroupBarrier();
        if lane<gap {partial[lane]+=partial[lane+gap];}
    }
    if lane==0u {
        let sum=partial[0];
        var rank=0xffffffffu;
        if sum.y>=128u {rank=(sum.x*256u/sum.y)*256u+u32(abs(d.x)+abs(d.y));}
        stats.ranks[k*1114u+group.x]=rank;
    }
}
fn preferred(a:vec2u,b:vec2u) -> vec2u {
    return select(a,b,b.x<a.x || (b.x==a.x && b.y<a.y));
}
@compute @workgroup_size(256)
fn flow_choose(@builtin(workgroup_id) group:vec3u,@builtin(local_invocation_index) lane:u32){
    let k=group.z;
    let n=2u*ctrl.nearby.w+1u;
    var choice=vec2u(0xffffffffu);
    for(var i=lane;i<n*n+25u;i+=256u){
        choice=preferred(choice,vec2u(stats.ranks[1114u*k+i],i));
    }
    partial[lane]=choice;
    for(var gap=128u;gap>0u;gap>>=1u){
        workgroupBarrier();
        if lane<gap {partial[lane]=preferred(partial[lane],partial[lane+gap]);}
    }
    if lane==0u {stats.prior[k]=flow_pack_delta(hypothesis(partial[0].y,k));}
}

@compute @workgroup_size(1)
fn flow_classify(){
    var shift=false;
    for(var c=0u;c<64u;c+=16u){
        var distance=0u;
        for(var j=c;j<c+16u;j++){
            distance+=u32(abs(i32(atomicLoad(&stats.counts[j]))-i32(atomicLoad(&stats.counts[j+64u]))));
        }
        shift=shift || distance*10u>13u*ctrl.image.x*ctrl.image.y;
    }
    let visible=atomicLoad(&stats.counts[128]);
    let tested=atomicLoad(&stats.counts[129]);
    let inliers=atomicLoad(&stats.counts[130]);
    let changed=atomicLoad(&stats.counts[131]);
    let cut=changed*8u>visible && ((shift && inliers*5u<max(visible,1u)) || (tested>=32u && tested*4u>=visible && inliers*30u<tested));
    let status=select(u32(cut),2u,atomicLoad(&stats.counts[132])!=0u);
    field.header=vec4u(ctrl.image.xy,ctrl.grid.z,status);
    field.grid=vec4u(ctrl.grid.xy,0u,0u);
}
