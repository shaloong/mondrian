// Film state is immutable. The tile owner visits each contributing disc in
// stable birth order; every pixel has exactly one writer.
struct Disc { shape:vec4f, style:vec4f }
@group(0) @binding(0) var base_image:texture_2d<f32>;
@group(0) @binding(1) var result_image:texture_storage_2d<rgba32float,write>;
@group(0) @binding(2) var<uniform> values:array<vec4u,13>;
@group(0) @binding(3) var<storage,read_write> discs:array<Disc>;
@group(0) @binding(4) var<storage,read_write> bins:array<u32>;
@group(0) @binding(5) var bubble_map:texture_2d<f32>;
@group(0) @binding(6) var sky:texture_2d<f32>;
@group(0) @binding(7) var flow:texture_2d<f32>;

fn row(i:u32)->vec4f{return bitcast<vec4f>(values[i]);}
fn rounded2(v:vec2f)->vec2f{return vec2f(round32(v.x),round32(v.y));}
fn norm2(v:vec2f)->f32{return round32(product32(v.x,v.x)+product32(v.y,v.y));}
fn light(uv:vec2f)->f32{
    return dot3(read_uv(flow,mapped(11u,uv),true).xyz,row(3u).xyz);
}
fn advect(p:vec2f)->vec2f{
    let grid=row(2u);
    let fit=row(6u).xy;
    let half=vec2f(0.5);
    let uv=rounded2(rounded2(rounded2(rounded2(p*grid.xy)-half)*fit)+half);
    let d=rounded2(grid.xy*fit);
    let dx=vec2f(d.x,0.);
    let dy=vec2f(0.,d.y);
    let grad=rounded2(vec2f(light(uv+dx)-light(uv-dx),light(uv+dy)-light(uv-dy)));
    let offset=clamp(rounded2(grad*row(3u).w),vec2f(-1.),vec2f(1.));
    return rounded2(p-rounded2(offset*grid.zw));
}
fn shade(i:u32,p:vec2f)->vec4f{
    let disc=discs[i];
    let d=disc.shape;
    let style=disc.style;
    let q=rounded2(rounded2(p-d.xy)*d.zw);
    let r2=norm2(q);
    if r2>=1.{return vec4f(0.);}
    let uv=rounded2(rounded2(q*style.x)+rounded2(q.yx*vec2f(style.y,-style.y)));
    let tint=row(4u);
    let film=row(5u);
    let spot=rounded2(uv+vec2f(0.32,0.42));
    let spec=max(0.,round32(1.-product32(12.,norm2(spot))));
    let highlight=product32(product32(spec,spec),film.y);
    let r4=product32(r2,r2);
    let edge=product32(r4,r4);
    let modulation=product32(film.z,round32(r2-0.5));
    let alpha_curve=min(1.,round32(round32(tint.w+product32(edge,film.x))+highlight));
    let opacity=product32(product32(alpha_curve,style.z),min(1.,product32(round32(1.-r2),style.w)));
    let body=rounded3(tint.xyz*round32(1.-product32(uv.y,film.w)));
    let hue=vec3f(modulation,-0.5*modulation,-modulation);
    var rgb=rounded3(rounded3(body+hue)+vec3f(highlight));
    var alpha=opacity;
    if values[1].x!=0u{
        let pixel=read_uv(bubble_map,mapped(7u,rounded2(uv*0.5+vec2f(0.5))),true);
        rgb=rounded3(rgb*pixel.xyz);
        alpha=product32(alpha,pixel.w);
    }
    rgb=rounded3(rgb*opacity);
    let reflection=row(6u).z;
    if reflection>0.{
        var env=vec4f(vec3f(1.-0.5*(q.y+1.)),1.);
        if values[1].y!=0u{
            let at=rounded2(rounded2(q*round32(1.-0.5*r2))+vec2f(0.5));
            env=read_uv(sky,mapped(9u,at),true);
        }
        let weight=product32(reflection,round32(0.25+product32(0.75,edge)));
        let remaining=round32(1.-product32(product32(row(6u).w,weight),env.w));
        rgb=rounded3(rounded3(rgb*remaining)+rounded3(env.xyz*product32(weight,alpha)));
    }
    return vec4f(rgb,alpha);
}

@compute @workgroup_size(8,8)
fn draw_foam(@builtin(global_invocation_id) id:vec3u){
    if any(id.xy>=values[0].xy){return;}
    let coord=vec2i(id.xy);
    let bin=(id.y/16u)*values[0].z+id.x/16u;
    var foam=vec4f(0.);
    let end=bins[bin+1u];
    if bins[bin]!=end{
        var p=vec2f(id.xy)+vec2f(0.5);
        if values[1].z!=0u{p=advect(p);}
        for(var j=bins[bin];j<end;j++){
            let layer=shade(bins[j],p);
            foam=rounded4(layer+rounded4(foam*round32(1.-layer.w)));
        }
    }
    let blend=values[0].w;
    if blend!=1u{
        let src=textureLoad(base_image,coord,0);
        if foam.w<=0.{
            textureStore(result_image,coord,src);
            return;
        }
        let alpha=clamp(src.w,0.,1.);
        let keep=select(round32(1.-foam.w),1.,blend==2u);
        let rgb=rounded3(foam.xyz+rounded3(src.xyz*product32(alpha,keep)));
        foam=vec4f(rgb,round32(foam.w+product32(alpha,round32(1.-foam.w))));
    }
    if foam.w>0.{foam=vec4f(foam.xyz/foam.w,foam.w);}
    else{foam=vec4f(0.);}
    textureStore(result_image,coord,foam);
}
