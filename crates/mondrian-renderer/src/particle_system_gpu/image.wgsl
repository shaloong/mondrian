// The analysis grid is fixed in source UV, not the destination pixel grid.
// Two disjoint integer planes avoid drift through separable box averages.
@group(0) @binding(0) var picture: texture_2d<f32>;
@group(0) @binding(1) var<uniform> params: array<vec4f,6>;
@group(0) @binding(2) var<storage,read_write> scratch: array<u32>;
@group(0) @binding(3) var<storage,read_write> records: array<vec4f>;
fn row(i:u32)->vec4f { return params[i]; }
fn grid()->u32 { return u32(params[5].w); }

fn scalar(p:vec4f)->f32 {
    let hi = max(p.r,max(p.g,p.b));
    let lo = min(p.r,min(p.g,p.b));
    switch u32(params[5].x) {
        case 1u: { return dot3(p.rgb,params[3].xyz); }
        case 2u: { return p.r; }
        case 3u: { return p.g; }
        case 4u: { return p.b; }
        case 5u: { return p.a; }
        case 6u: { return hi; }
        case 7u: { return lo; }
        case 8u: { return (p.r + p.g + p.b)/3.0; }
        default: { return select(0.0,(hi-lo)/max(hi,1.17549435e-38),hi>0.0); }
    }
}

@compute @workgroup_size(8,8,1)
fn classify(@builtin(global_invocation_id) id:vec3u) {
    let n=grid();
    if any(id.xy>=vec2u(n)) { return; }
    let uv=(vec2f(id.xy)+0.5)/f32(n);
    let value=scalar(read_uv(picture,mapped(0u,uv),true));
    scratch[id.y*n+id.x]=u32(product32(clamp(value,0.0,1.0),65535.0)+0.5);
}

@compute @workgroup_size(8,8,1)
fn horizontal(@builtin(global_invocation_id) id:vec3u) {
    let n=grid();
    if any(id.xy>=vec2u(n)) { return; }
    let radius=u32(params[4].x);
    let lo=id.x-min(id.x,radius);
    let hi=min(id.x+radius+1u,n);
    var sum=0u;
    for(var i=lo;i<hi;i++) { sum+=scratch[id.y*n+i]; }
    scratch[n*n+id.y*n+id.x]=sum/(hi-lo);
}

@compute @workgroup_size(8,8,1)
fn vertical(@builtin(global_invocation_id) id:vec3u) {
    let n=grid();
    if any(id.xy>=vec2u(n)) { return; }
    let radius=u32(params[4].y);
    let lo=id.y-min(id.y,radius);
    let hi=min(id.y+radius+1u,n);
    var sum=0u;
    for(var i=lo;i<hi;i++) { sum+=scratch[n*n+i*n+id.x]; }
    let index=id.y*n+id.x;
    let above=(sum/(hi-lo))>=u32(params[3].w);
    scratch[index]=select(0u,1u,above!=(params[5].y>0.0));
    scratch[2u*n*n+index]=0u;
}

fn active_cell(p:vec2i)->bool {
    let n=grid();
    if any(p<vec2i(0)) || any(p>=vec2i(i32(n))) { return false; }
    return scratch[u32(p.y)*n+u32(p.x)]!=0u;
}
fn vertex(i:u32)->vec2f {
    let n=grid();
    let packed=scratch[3u*n*n+i];
    return vec2f(f32(packed%(n+1u)),f32(packed/(n+1u)));
}
fn average_at(i:u32,k:u32,len:u32)->vec2f {
    return (vertex((i+k)%len)+vertex((i+len-k%len)%len))*0.5;
}
fn path_point(i:u32,len:u32)->vec2f {
    let n=grid();
    let tolerance=params[4].z;
    let k=u32(tolerance);
    let a=i*len/EDGE_COUNT;
    let p=mix(average_at(a,k,len),average_at(a,k+1u,len),fract(tolerance));
    return (p/f32(n)-params[2].xy)*params[2].zw;
}

// One bounded walk for the picture, independent of wave count. The right
// turn at a diagonal contact preserves four-neighbor connectivity.
@compute @workgroup_size(1,1,1)
fn trace() {
    let n=grid();
    let area=n*n;
    var remaining=4u*area;
    var ordinal=0u;
    let selected=u32(params[4].w);
    for(var seed=0u;seed<area;seed++) {
        let origin=vec2i(i32(seed%n),i32(seed/n));
        if scratch[2u*area+seed]!=0u || !active_cell(origin) || active_cell(origin-vec2i(0,1)) { continue; }
        ordinal++;
        var len=0u;
        var p=origin;
        var dir=vec2i(1,0);
        loop {
            if remaining==0u { return; }
            remaining--;
            if all(dir==vec2i(1,0)) { scratch[2u*area+u32(p.y)*n+u32(p.x)]=1u; }
            if ordinal==selected {
                scratch[3u*area+len]=u32(p.y)*(n+1u)+u32(p.x);
                len++;
            }
            p+=dir;
            let right=vec2i(-dir.y,dir.x);
            if !active_cell(p+(dir+right-vec2i(1))/2) { dir=right; }
            else if active_cell(p+(dir-right-vec2i(1))/2) { dir=-right; }
            if all(p==origin) && all(dir==vec2i(1,0)) { break; }
        }
        if ordinal==selected {
            let base=u32(params[5].z);
            for(var j=0u;j<EDGE_COUNT;j++) {
                records[base+j]=vec4f(path_point(j,len),path_point(j+1u,len));
            }
            return;
        }
    }
}
