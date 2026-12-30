struct Controls {
    grid: vec4u,
    ink: vec4u,
    brush: vec4u,
    knots: vec4u,
    end_mid: vec4u,
    coverage_limits: vec4u,
}
struct Edge {
    ax: vec2u,
    ay: vec2u,
    dx: vec2u,
    dy: vec2u,
    len2: vec2u,
    start: vec2u,
    delta: vec2u,
    dash: u32,
    low: u32,
    high: u32,
    reserved_word: u32,
}
@group(0) @binding(0) var source:texture_2d<f32>;
@group(0) @binding(1) var<uniform> style:Controls;
@group(0) @binding(2) var<storage,read> offsets:array<u32>;
@group(0) @binding(3) var<storage,read> edges:array<Edge>;

@vertex
fn vs_main(@builtin(vertex_index) i:u32)->@builtin(position) vec4f{
    let triangle=array<vec2f,3>(vec2f(-1.,-1.),vec2f(3.,-1.),vec2f(-1.,3.));
    return vec4f(triangle[i],0.,1.);
}

struct Hit {
    distance2: D,
    t: D,
}
fn project(px:D,py:D,edge:Edge)->Hit{
    let x=decode(edge.ax);
    let y=decode(edge.ay);
    let dx=decode(edge.dx);
    let dy=decode(edge.dy);
    let len2=decode(edge.len2);
    var u=ZERO;
    if len2.sign>0 {
        let projection=add(mul(sub(px,x),dx),mul(sub(py,y),dy));
        if projection.sign>0{
            if mag_less(projection,len2){u=divide(projection,len2);}else{u=ONE;}
        }
    }
    let rx=sub(px,add(x,mul(dx,u)));
    let ry=sub(py,add(y,mul(dy,u)));
    let t=add(decode(edge.start),mul(decode(edge.delta),u));
    return Hit(add(mul(rx,rx),mul(ry,ry)),t);
}
fn opacity(hit:Hit)->f32{
    // Only the antialiasing band needs a square root and a coverage divide.
    if mag_less(decode(style.coverage_limits.zw),hit.distance2){return 0.;}
    var coverage=ONE;
    if mag_less(decode(style.coverage_limits.xy),hit.distance2){
        let inside=sub(decode(style.brush.xy),root(hit.distance2));
        if inside.sign<=0{return 0.;}
        let span=decode(style.brush.zw);
        if mag_less(inside,span){coverage=divide(inside,span);}
    }
    let knot=decode(style.end_mid.zw);
    var a=decode(style.knots.xy);
    var b=decode(style.knots.zw);
    var t=hit.t;
    var width=knot;
    if mag_less(knot,t){
        a=b;
        b=decode(style.end_mid.xy);
        width=sub(ONE,knot);
        t=sub(t,knot);
    }
    let profile=add(a,mul(sub(b,a),divide(t,width)));
    return clamp(as_float(mul(profile,coverage)),0.,1.);
}
fn blend(pixel:vec4f,alpha:f32)->vec4f{
    if alpha<=0.{return pixel;}
    let remaining=pixel.a*(1.-alpha);
    let out_a=alpha+remaining;
    if out_a<=0.{return pixel;}
    let d=pixel.rgb;
    let ink=bitcast<vec3f>(style.ink.xyz);
    var rgb=ink;
    switch style.ink.w {
        case 2u:{rgb=d+ink;}
        case 3u:{rgb=d+ink-d*ink;}
        case 4u:{rgb=select(1.-2.*(1.-d)*(1.-ink),2.*d*ink,d<=vec3f(0.5));}
        default:{}
    }
    return vec4f((rgb*alpha+d*remaining)/out_a,clamp(out_a,0.,1.));
}
fn unpack(v:u32)->vec2u{return vec2u(v&65535u,v>>16u);}
@fragment
fn fs_main(@builtin(position) coord:vec4f)->@location(0) vec4f{
    let local=vec2u(coord.xy);
    let p=local+style.grid.xy;
    let tile=p/style.grid.z;
    let index=tile.y*style.grid.w+tile.x;
    let stop=offsets[index+1u];
    var pixel=textureLoad(source,local,0);
    let px=from_float(f32(p.x)+0.5);
    let py=from_float(f32(p.y)+0.5);
    var dash=0u;
    var best=Hit(ZERO,ZERO);
    // Flush each dash once, in painter order. Include a sentinel iteration
    // so the final dash shares the same compositing code path.
    for(var i=offsets[index];i<=stop;i++){
        var edge:Edge;
        if i<stop{
            edge=edges[offsets[i]];
            if any(p<unpack(edge.low)) || any(p>=unpack(edge.high)){continue;}
        }
        if dash!=0u && dash!=edge.dash{
            pixel=blend(pixel,opacity(best));
        }
        if i==stop{break;}
        let hit=project(px,py,edge);
        if dash!=edge.dash || mag_less(hit.distance2,best.distance2) ||
            (hit.distance2.e==best.distance2.e && all(hit.distance2.m==best.distance2.m) && mag_less(hit.t,best.t)){
            best=hit;
        }
        dash=edge.dash;
    }
    return pixel;
}
