struct Hit{
    key:vec2u,
    uv:vec2f,
    side:u32,
    normal:vec3f,
    wall:vec2f,
}
fn local_point(b:Pose,v:vec3f)->vec3f{
    return vec3f(dot3(b.x.xyz,v),dot3(b.y.xyz,v),dot3(b.z.xyz,v));
}

fn piece_hit(id:u32,origin:vec3f,direction:vec3f)->Hit{
    let empty=Hit(vec2u(0u),vec2f(0.),0u,vec3f(0.),vec2f(0.));
    let aspect=row(2u).z;
    let depth=row(2u).w;
    let size=vec2f(aspect,1.);
    let b=poses[id];
    let o=rounded3(local_point(b,origin-b.center.xyz)+vec3f(product32(b.x.w,aspect),b.y.w,0.));
    let d=local_point(b,direction);
    var enter=-1e30;
    var leave=1e30;
    var side=0u;
    var normal=vec3f(0.,0.,-1.);
    var anchor=vec2f(0.);
    var edge=vec2f(0.);
    if abs(d.z)<1e-15{
        if abs(o.z)>depth*0.5{return empty;}
    }else{
        let z=reciprocal32(d.z);
        let near_plane=product32(-depth*0.5-o.z,z);
        let far_plane=product32(depth*0.5-o.z,z);
        enter=min(near_plane,far_plane);
        leave=max(near_plane,far_plane);
        if d.z<0.{side=2u;normal=vec3f(0.,0.,1.);}
    }
    let count=u32(cells[id].info.z);
    var hidden=false;
    var a=round2(vertex(id,0u)*size);
    for(var j=0u;j<count;j++){
        let next=round2(vertex(id,(j+1u)%count)*size);
        let e=next-a;
        let inward=vec2f(-e.y,e.x);
        let delta=scalar2(inward,o.xy-a);
        let velocity=scalar2(inward,d.xy);
        if abs(velocity)<1e-15{
            if delta<0. || (delta==0. && (e.y>0. || (e.y==0.&&e.x<0.))){return empty;}
        }else{
            let t=product32(-delta,reciprocal32(velocity));
            if velocity>0.{
                if t>enter{
                    enter=t;
                    side=1u;
                    hidden=(u32(b.z.w)&(1u<<j))!=0u;
                    normal=vec3f(-inward,0.);
                    anchor=a;
                    edge=e;
                }
            }else{leave=min(leave,t);}
        }
        if enter>leave{return empty;}
        a=next;
    }
    if hidden || enter<1e-5 || enter>1e30 || data[5][side]==5u{return empty;}
    if dot3(row(16u).xyz,origin+rounded3(direction*enter))+row(16u).w<=1e-5{return empty;}
    let p=rounded3(o+rounded3(d*enter));
    var wall=vec2f(0.);
    var uv=vec2f(product32(p.x,reciprocal32(aspect)),p.y);
    if side==1u{
        let along=product32(scalar2(p.xy-anchor,edge),reciprocal32(max(scalar2(edge,edge),1e-20)));
        wall=round2(anchor+round2(edge*along));
        uv=vec2f(along,product32(p.z,reciprocal32(max(depth,1e-20)))+0.5);
    }
    return Hit(vec2u((bitcast<u32>(enter)+8u)>>4u,id),uv,side,unit(world(b,normal)),wall);
}

fn shade_hit(h:Hit)->vec4f{
    let mode=data[5][h.side];
    let tint=row(3u);
    var color:vec4f;
    if mode==2u{
        color=vec4f(tint.rgb,1.);
    }else if mode==1u || mode==4u{
        let uv=mapped(24u+2u*h.side,h.uv);
        switch h.side{
            case 0u:{color=read_uv(front_image,uv,true);}
            case 1u:{color=read_uv(side_image,uv,true);}
            default:{color=read_uv(back_image,uv,true);}
        }
    }else{color=read_uv(picture,h.uv,true);}
    if mode>=3u{color=rounded4(color*vec4f(tint.rgb,1.));}
    if mode>=2u{color=rounded4(color*clamp(tint.a,0.,1.));}
    let lit=illumination(poses[h.key.y].center.xyz,h.normal);
    let rgb=rounded3(color.rgb*lit.rgb)+rounded3(row(18u).xyz*product32(color.w,lit.w));
    return rounded4(vec4f(rgb,color.a)*row(6u).w);
}

fn earlier(a:vec2u,b:vec2u)->bool{
    return a.x<b.x || (a.x==b.x && a.y<b.y);
}

struct Cursor {
    side:u32,
    start:u32,
    link:u32,
}
const DONE = 0xffffffffu;
fn next_piece(pixel:vec2u,cursor:ptr<function,Cursor>)->u32{
    while (*cursor).link==0u {
        let side=(*cursor).side;
        if side==0u{return DONE;}
        let count=(data[0].xy+vec2u(side-1u))/side;
        (*cursor).link=atomicLoad(&bins[(*cursor).start+pixel.y/side*count.x+pixel.x/side]);
        (*cursor).start+=count.x*count.y;
        (*cursor).side=select(side*2u,0u,all(count==vec2u(1u)));
    }
    let packed=(*cursor).link-1u;
    let id=packed>>2u;
    (*cursor).link=poses[id].links[packed&3u];
    return id;
}

// Directional half-space test at the wall. A stationary neighbor
// covers only the part of the edge touching it, including T joints.
fn backs_wall(id:u32,point:vec2f,dir:vec2f)->bool{
    if poses[id].center.w==0.{return false;}
    let count=u32(cells[id].info.z);
    let scale=vec2f(row(2u).z,1.);
    var a=round2(vertex(id,count-1u)*scale);
    for(var i=0u;i<count;i++){
        let b=round2(vertex(id,i)*scale);
        let edge=b-a;
        let inward=vec2f(-edge.y,edge.x);
        let d=scalar2(inward,point-a);
        let tolerance=4.76837158203125e-7*(abs(edge.x)+product32(abs(edge.y),scale.x));
        if d < -tolerance || (d<=tolerance && scalar2(inward,dir)>0.){return false;}
        a=b;
    }
    return true;
}

// Linked bins may be inserted in any order. Resolve one strict
// (depth interval, piece id) at a time until coverage is complete.
fn resolve_ray(pixel:vec2u,p:vec2f)->vec4f{
    let uv=rounded3(rounded3(row(10u).xyz*p.x)+rounded3(row(11u).xyz*p.y));
    var origin=row(9u).xyz;
    var dir=row(12u).xyz;
    if data[9].w!=0u{origin+=uv;}else{dir+=uv;}
    var after=vec2u(0u);
    var result=vec4f(0.);
    loop{
        var best:Hit;
        var more=false;
        var cursor=Cursor(8u,0u,0u);
        loop{
            let id=next_piece(pixel,&cursor);
            if id==DONE{break;}
            let h=piece_hit(id,origin,dir);
            if earlier(after,h.key){
                more=more || best.key.x!=0u;
                if best.key.x==0u || earlier(h.key,best.key){best=h;}
            }
        }
        if best.key.x==0u{break;}
        var internal=false;
        if best.side==1u && poses[best.key.y].center.w!=0. {
            cursor=Cursor(8u,0u,0u);
            loop{
                let other=next_piece(pixel,&cursor);
                if other==DONE{break;}
                if other!=best.key.y && backs_wall(other,best.wall,dir.xy){
                    internal=true;
                    break;
                }
            }
        }
        if !internal{
            result=rounded4(result+rounded4(shade_hit(best)*round32(1.-result.w)));
        }
        if !more || result.w>=1.{break;}
        after=best.key;
    }
    return result;
}

@compute @workgroup_size(8,8)
fn render_pieces(@builtin(global_invocation_id) g:vec3u){
    let p=g.xy;
    if any(p>=data[0].xy){return;}
    if data[31].x!=0u{
        textureStore(result_image,p,textureLoad(picture,vec2i(p),0));
        return;
    }
    var color=vec4f(0.);
    for(var y=0u;y<2u;y++){
        for(var x=0u;x<2u;x++){
            let uv=round2((vec2f(p)+vec2f(0.25)+vec2f(f32(x),f32(y))*0.5)*row(2u).xy);
            color=rounded4(color+rounded4(resolve_ray(p,uv)*0.25));
        }
    }
    if color.a>0.{
        let rgb=clamp(color.rgb/color.a,vec3f(-3.4028234e38),vec3f(3.4028234e38));
        color=vec4f(rgb,min(color.a,1.));
    }else{color=vec4f(0.);}
    textureStore(result_image,p,color);
}
