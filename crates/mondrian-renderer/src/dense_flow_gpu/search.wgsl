fn cross_luma(i:u32) -> i32 {
    let pitch=ctrl.image.x+6u;
    return lookup(i).x+lookup(i-1u).x+lookup(i+1u).x+lookup(i-pitch).x+lookup(i+pitch).x;
}
fn guide_bias(i:u32,j:u32) -> i32 {
    if (ctrl.probes & (1u<<20u))==0u {return 0;}
    return clamp((cross_luma(i)-cross_luma(j))/5,-48,48);
}
fn probe_index(p:vec2i) -> u32 {
    return guide_index(vec2u(clamp(p,vec2i(0),vec2i(ctrl.image.xy)-vec2i(1))));
}
struct SearchState {
    best:vec2i,
    cost:i32,
    residual:i32,
    alternate:i32,
}
fn consider(old:SearchState, d:vec2i, origin:vec2u, center:u32, opposite:u32) -> SearchState {
    if old.cost!=2913 && all(d==old.best) {return old;}
    let q=vec2i(origin)+d;
    if !contains_point(q) {return old;}
    let pitch=ctrl.image.x+6u;
    let inner=i32(ctrl.probes & 1023u);
    let outer=i32((ctrl.probes >> 10u) & 1023u);
    let taps=array<i32,5>(-outer,-inner,0,inner,outer);
    let contiguous=inner==1 && outer==2;
    let base=center-guide_index(origin);
    let bias=guide_bias(center,opposite+guide_index(vec2u(q)));
    let a=center-2u*pitch-2u;
    let b=opposite+guide_index(vec2u(q))-2u*pitch-2u;
    var residual=0;
    for(var row=0u;row<5u;row++){
        for(var col=0u;col<5u;col++){
            let n=row*pitch+col;
            var i=a+n;
            var j=b+n;
            if !contiguous {
                let offset=vec2i(taps[col],taps[row]);
                i=base+probe_index(vec2i(origin)+offset);
                j=opposite+probe_index(q+offset);
            }
            residual+=flow_residual(lookup(i)-vec4i(bias,0,0,0),lookup(j));
        }
        if residual>=old.alternate {return old;}
    }
    let cost=residual+min(max(abs(d.x),abs(d.y)),16)*min((residual+1)/2,32);
    let diff=abs(d-old.best);
    let far=max(diff.x,diff.y)>1;
    var result=old;
    if cost<old.cost {
        if far {result.alternate=old.cost;}
        result.cost=cost;
        result.best=d;
        result.residual=residual;
    }else if far && cost<old.alternate {result.alternate=cost;}
    return result;
}

fn match_point(k:u32,p:vec2u,center:u32,opposite:u32) -> SearchState {
    var state=SearchState(vec2i(0),2913,0,2913);
    if ctrl.flags.y!=0u {
        state=consider(state,flow_delta(stats.prior[k]),p,center,opposite);
        return consider(state,vec2i(0),p,center,opposite);
    }
    if ctrl.parent.w==0u {
        for(var y=-4;y<=4;y++){
            for(var x=-4;x<=4;x++){
                state=consider(state,vec2i(x,y),p,center,opposite);
            }
        }
        return state;
    }
    state=consider(state,flow_delta(stats.prior[k]),p,center,opposite);
    state=consider(state,vec2i(0),p,center,opposite);
    let cell=p/(2u*ctrl.parent.z);
    let first=ctrl.nearby.z+k*ctrl.parent.x*ctrl.parent.y;
    for(var y=cell.y;y<min(cell.y+2u,ctrl.parent.y);y++){
        for(var x=cell.x;x<min(cell.x+2u,ctrl.parent.x);x++){
            let n=first+y*ctrl.parent.x+x;
            let d=2*flow_delta(coarse[n].x);
            state=consider(state,(d+sign(d)*8)/16,p,center,opposite);
        }
    }
    let anchor=state.best;
    for(var y=-1;y<=1;y++){
        for(var x=-1;x<=1;x++){
            state=consider(state,anchor+vec2i(x,y),p,center,opposite);
        }
    }
    for(var i=0u;i<4u;i++){
        let d=select(2,-2,(i&1u)!=0u);
        state=consider(state,anchor+select(vec2i(d,0),vec2i(0,d),i>=2u),p,center,opposite);
    }
    return state;
}
fn gradient(a:u32,b:u32,e:u32) -> vec4i {
    return lookup(a+e)-lookup(a-e)+lookup(b+e)-lookup(b-e);
}
fn refine_point(i:u32,j:u32) -> vec3i {
    let bias=vec4i(guide_bias(i,j),0,0,0);
    var xx=0;
    var yy=0;
    var xy=0;
    var xt=0;
    var yt=0;
    let pitch=ctrl.image.x+6u;
    for(var row=0u;row<5u;row++){
        for(var col=0u;col<5u;col++){
            let m=i-2u*pitch-2u+row*pitch+col;
            let n=j-2u*pitch-2u+row*pitch+col;
            let gx=gradient(m,n,1u);
            let gy=gradient(m,n,pitch);
            let gt=4*(lookup(m)-lookup(n)-bias);
            let strength=abs(gx)+abs(gy);
            let mag=max(max(strength.x,strength.y),max(strength.z,strength.w));
            let c=select(select(select(3u,2u,mag==strength.z),1u,mag==strength.y),0u,mag==strength.x);
            xx+=gx[c]*gx[c];
            yy+=gy[c]*gy[c];
            xy+=gx[c]*gy[c];
            xt+=gx[c]*gt[c];
            yt+=gy[c]*gt[c];
        }
    }
    let energy=xx+yy;
    let maximum=max(energy,max(abs(xt),abs(yt)));
    let bits=u32(max(0,20-i32(countLeadingZeros(u32(maximum)))));
    xx>>=bits; yy>>=bits; xy>>=bits; xt>>=bits; yt>>=bits;
    let det=xx*yy-xy*xy;
    if energy<900 || det<=(xx+yy)*(xx+yy)/100 {return vec3i(0);}
    let rhs=vec2i(xt*yy-yt*xy,yt*xx-xt*xy);
    let delta=clamp((rhs*16+sign(rhs)*(det/2))/det,vec2i(-12),vec2i(12));
    return vec3i(delta,1);
}

@compute @workgroup_size(8,8)
fn flow_solve(@builtin(global_invocation_id) id:vec3u){
    if any(id.xy>=ctrl.grid.xy) {return;}
    let k=id.z;
    let p=min(id.xy*ctrl.grid.z,ctrl.image.xy-vec2u(1u));
    let center=guide_offset(k)+guide_index(p);
    let opposite=guide_offset(k^1u);
    let g=flow_compact(lookup(center));
    var delta=vec2i(0);
    var quality=0;
    if g.z>=4 {
        let state=match_point(k,p,center,opposite);
        let fit=refine_point(center,opposite+guide_index(vec2u(vec2i(p)+state.best)));
        let error=state.residual/25;
        let margin=max(0,state.alternate-state.cost);
        let distinct=min(255,255*margin/(state.alternate+25));
        if fit.z!=0 {quality=max(1,clamp(255-8*error,0,255)*distinct/255);}
        delta=state.best*16+fit.xy;
    }
    let node=vec2u(flow_pack_delta(delta),flow_pack(vec4i(g,quality)));
    let index=(k*ctrl.grid.y+id.y)*ctrl.grid.x+id.x;
    if ctrl.flags.x==0u {coarse[ctrl.grid.w+index]=node;return;}
    field.nodes[index]=node;
    if g.z>8 {atomicAdd(&stats.counts[128],1u);}
    if quality!=0 {atomicAdd(&stats.counts[129],1u);}
    if quality>=64 {atomicAdd(&stats.counts[130],1u);}
    if k==0u && any(abs(g-flow_compact(lookup(opposite+guide_index(p))))>vec3i(12)) {
        atomicAdd(&stats.counts[131],1u);
    }
}
