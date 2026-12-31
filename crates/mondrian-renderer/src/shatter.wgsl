// The immutable geometry and history contain no pixels. Frozen history
// replaces the label and gradient stages. Surface textures remain live.
struct Cell {
    info: vec4f,
    vertices: array<vec4f,4>,
}
struct GroupState {
    parent:atomic<u32>,
    label:u32,
    sx:atomic<u32>,
    sy:atomic<u32>,
    count:atomic<u32>,
}
struct Pose {
    x:vec4f,
    y:vec4f,
    z:vec4f,
    center:vec4f,
    links:vec4u,
}
struct Impact {
    a:vec4f,
    b:vec4f,
    controls:vec4f,
    time:vec4f,
}
@group(0) @binding(0) var picture:texture_2d<f32>;
@group(0) @binding(1) var result_image:texture_storage_2d<rgba32float,write>;
@group(0) @binding(2) var<uniform> data:array<vec4u,32>;
@group(0) @binding(3) var<storage,read_write> bins:array<atomic<u32>>;
@group(0) @binding(4) var<storage,read_write> cells:array<Cell>;
@group(0) @binding(5) var<storage,read_write> poses:array<Pose>;
@group(0) @binding(6) var<storage,read_write> groups:array<GroupState>;
@group(0) @binding(7) var<storage,read_write> events:array<Impact>;
@group(0) @binding(8) var custom_map:texture_2d<f32>;
@group(0) @binding(9) var gradient_map:texture_2d<f32>;
@group(0) @binding(10) var front_image:texture_2d<f32>;
@group(0) @binding(11) var side_image:texture_2d<f32>;
@group(0) @binding(12) var back_image:texture_2d<f32>;

fn round2(a:vec2f)->vec2f{return vec2f(round32(a.x),round32(a.y));}
fn scalar2(a:vec2f,b:vec2f)->f32{return round32(product32(a.x,b.x)+product32(a.y,b.y));}
fn vertex(id:u32,i:u32)->vec2f{
    let pair=cells[id].vertices[i/2u];
    return select(pair.xy,pair.zw,(i&1u)==1u);
}

@compute @workgroup_size(64)
fn classify(@builtin(global_invocation_id) g:vec3u){
    let i=g.x;
    if i>=data[0].z{return;}
    let t=row(8u);
    let d=cells[i].info.xy-t.xy;
    let uv=vec2f(scalar2(d,t.zw),scalar2(d,vec2f(-t.w,t.z)))+0.5;
    let dims=vec2f(textureDimensions(custom_map));
    let pixel=vec2i(clamp(mapped(20u,uv)*dims,vec2f(0.),dims-1.));
    let p=load_texel(custom_map,pixel,false);
    let code=vec3u(rounded3(clamp(p.rgb,vec3f(0.),vec3f(1.))*255.)+0.5);
    groups[i].label=select(0x1000000u,code.x|(code.y<<8u)|(code.z<<16u),p.a>0.);
    atomicStore(&groups[i].parent,i);
}

fn root(i:u32)->u32{
    var p=i;
    loop{
        let h=atomicLoad(&groups[p].parent);
        if h==p{break;}
        let q=atomicLoad(&groups[h].parent);
        atomicMin(&groups[p].parent,q);
        p=q;
    }
    return p;
}

// Every non-root points to a strictly smaller index. If a competitor
// won the same root, both old components still have to be linked.
fn unite(i:u32,j:u32){
    if groups[i].label!=groups[j].label{return;}
    var a=root(i);
    var b=root(j);
    while a!=b{
        let high=max(a,b);
        let low=min(a,b);
        let old=atomicMin(&groups[high].parent,low);
        if old==high{break;}
        a=root(low);
        b=root(old);
    }
}
@compute @workgroup_size(64)
fn connect_cells(@builtin(global_invocation_id) g:vec3u){
    let id=g.x;
    let n=data[0].w;
    if id>=data[0].z{return;}
    if id%n!=0u{unite(id,id-1u);}
    if id>=n{unite(id,id-n);}
}
@compute @workgroup_size(64)
fn centroid(@builtin(global_invocation_id) g:vec3u){
    let i=g.x;
    if i>=data[0].z{return;}
    let n=data[0].w;
    let id=root(i);
    atomicStore(&groups[i].parent,id);
    atomicAdd(&groups[id].count,1u);
    atomicAdd(&groups[id].sx,i%n);
    atomicAdd(&groups[id].sy,i/n);
}

fn connected_edges(i:u32,id:u32,n:u32)->u32{
    var mask=0u;
    if i>=n && atomicLoad(&groups[i-n].parent)==id{mask|=1u;}
    if i%n+1u<n && atomicLoad(&groups[i+1u].parent)==id{mask|=2u;}
    if i+n<n*n && atomicLoad(&groups[i+n].parent)==id{mask|=4u;}
    if i%n!=0u && atomicLoad(&groups[i-1u].parent)==id{mask|=8u;}
    return mask;
}

fn noise_value(id:u32)->f32{
    var n=(id^(id>>16u))*0x7feb352du;
    n=(n^(n>>15u))*0x846ca68bu;
    return product32(f32((n^(n>>16u))&65535u),1./32768.)-1.;
}

fn impulse(s:vec4f,strength:f32,uv:vec2f,aspect:f32)->vec4f{
    let d=vec3f(product32(uv.x-s.x,aspect),uv.y-s.y,-s.z);
    let dist=dot3(d,d);
    let r2=product32(s.w,s.w);
    if strength==0. || dist>=r2{return vec4f(0.);}
    let axis=select(unit(d),vec3f(0.,0.,-1.),dist<=1e-20);
    let speed=product32(strength,1.-product32(dist,reciprocal32(r2)));
    return vec4f(rounded3(axis*speed),1.);
}

fn tumble(axis:u32,j:vec3f,v:vec3f)->vec3f{
    switch axis {
        case 1u:{return vec3f(1.,0.,0.);}
        case 2u:{return vec3f(0.,1.,0.);}
        case 3u:{return vec3f(0.,0.,1.);}
        case 4u:{return unit(vec3f(j.xy,0.));}
        case 5u:{return unit(vec3f(j.x,0.,j.z));}
        case 6u:{return unit(vec3f(0.,j.yz));}
        case 7u:{return unit(vec3f(-v.y,v.x,0.));}
        default:{return unit(j);}
    }
}

fn world(b:Pose,p:vec3f)->vec3f{
    return rounded3(rounded3(rounded3(b.x.xyz*p.x)+rounded3(b.y.xyz*p.y))+rounded3(b.z.xyz*p.z));
}

@compute @workgroup_size(64)
fn project_pieces(@builtin(global_invocation_id) g:vec3u){
    let index=g.x;
    let dims=data[0].xy;
    let n=data[0].w;
    if index>=data[0].z{return;}
    var id=index;
    var uv=cells[index].info.xy;
    var mask=0u;
    var pinned=false;
    let frozen=data[31].z!=0u;
    if frozen{
        let piece=events[index];
        uv=piece.b.xy;
        id=u32(piece.b.z);
        mask=u32(piece.b.w);
        pinned=piece.a.w==0.;
    }else if n!=0u{
        id=atomicLoad(&groups[index].parent);
        let label=groups[id].label;
        let inv=reciprocal32(f32(atomicLoad(&groups[id].count)));
        let xy=vec2f(f32(atomicLoad(&groups[id].sx)),f32(atomicLoad(&groups[id].sy)));
        uv=round2((round2(xy*inv)+0.5)*reciprocal32(f32(n)));
        pinned=label==0x1000000u || (label==0xffffffu && data[5].w!=0u);
        mask=connected_edges(index,id,n);
    }
    let aspect=row(2u).z;
    let depth=row(2u).w;
    let mode=data[1].x;
    var position=vec3f(product32(uv.x-0.5,aspect),uv.y-0.5,depth*0.5);
    let original=position;
    var x=vec3f(1.,0.,0.);
    var y=vec3f(0.,1.,0.);
    var z=vec3f(0.,0.,1.);
    let has_gradient=!frozen && (data[4].w&2u)!=0u;
    var level=0.;
    if has_gradient{
        level=clamp(dot3(read_uv(gradient_map,mapped(22u,uv),false).rgb,row(4u).rgb),0.,1.);
    }
    var released=false;
    if !pinned{
        for(var i=0u;i<select(data[1].y,1u,frozen);i++){
            let e=events[select(i,index,frozen)];
            var v=e.a.xyz;
            if !frozen{
                if has_gradient && select(level,1.-level,e.controls.w!=0.)>e.controls.z{continue;}
                let left=impulse(e.a,e.controls.x,uv,aspect);
                let right=impulse(e.b,e.controls.y,uv,aspect);
                if left.w+right.w==0.{continue;}
                v=rounded3(left.xyz+right.xyz);
            }
            released=true;
            let a=abs(v);
            let controls=row(6u);
            let j=vec3f(noise_value(3u*id+1u),noise_value(3u*id+2u),noise_value(3u*id+3u));
            let scale=reciprocal32(1.+product32(product32(j.z,controls.z),0.9));
            let spread=product32(controls.y,max(a.x,max(a.y,a.z)));
            let force=rounded3((v+rounded3(j*spread))*scale);
            position=rounded3(position+rounded3(rounded3(force*e.time.x)+rounded3(row(7u).xyz*e.time.y)));
            let turns=rounded3(tumble(data[1].z,j,force)*product32(product32(controls.x,360.),e.time.x));
            for(var axis=0u;axis<3u;axis++){
                let cs=rotation_cs(turns[axis]);
                x=rotate_axis(x,axis,cs);
                y=rotate_axis(y,axis,cs);
                z=rotate_axis(z,axis,cs);
            }
            break;
        }
    }
    if (released && mode==1u)||(!released && mode==2u){return;}
    let count=u32(cells[index].info.z);
    if data[31].y!=0u && mode==0u{
        for(var i=0u;i<count;i++){
            let start=vertex(index,i);
            let end=vertex(index,(i+1u)%count);
            let outer=(start==end)&((start==vec2f(0.))|(start==vec2f(1.)));
            if !any(outer){mask|=1u<<i;}
        }
    }
    let resting=all(position==original)&&all(x==vec3f(1.,0.,0.))&&all(y==vec3f(0.,1.,0.))&&all(z==vec3f(0.,0.,1.));
    var b=Pose(vec4f(x,uv.x),vec4f(y,uv.y),vec4f(z,f32(mask)),vec4f(position,f32(resting)),vec4u(0u));
    var lo=vec2f(3.4028234e38);
    var hi=-lo;
    var ahead=false;
    var behind=false;
    var max_distance=vec4f(-3.4028234e38);
    var max_coord=1.;
    for(var j=0u;j<count;j++){
        let p=round2((vertex(index,j)-uv)*vec2f(aspect,1.));
        for(var side=0u;side<2u;side++){
            let corner=rounded3(position+world(b,vec3f(p,select(-0.5,0.5,side==1u)*depth)));
            let q=to_camera(corner,1.);
            max_distance=max(max_distance,vec4f(q.xy,q.zz-q.xy));
            max_coord=max(max_coord,max(abs(corner.x),max(abs(corner.y),abs(corner.z))));
            if q.z<=1e-5{behind=true;continue;}
            ahead=true;
            let xy=round2(round2(q.xy*reciprocal32(q.z))*vec2f(dims));
            lo=min(lo,xy);
            hi=max(hi,xy);
        }
    }
    if !ahead{return;}
    if behind{
        // Cull only if every vertex lies outside one homogeneous side.
        let m=max(abs(row(13u)),max(abs(row(14u)),abs(row(15u))));
        let magnitude=max(1.,max(max(m.x,m.y),max(m.z,m.w)));
        let margin=3.814697265625e-6*max_coord*magnitude;
        if any(max_distance < vec4f(-margin)){return;}
        lo=vec2f(0.);
        hi=vec2f(dims);
    }
    lo-=vec2f(1.);
    hi+=vec2f(1.);
    if any(hi<vec2f(0.))||any(lo>=vec2f(dims)){return;}
    let lower=vec2u(max(lo,vec2f(0.)));
    let upper=vec2u(min(hi,vec2f(dims-vec2u(1))));
    b.links=link_surface(dims,lower,upper,index);
    poses[index]=b;
}
