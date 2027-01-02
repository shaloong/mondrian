fn shade_card(card:Card,local:vec2f)->vec4f{
    let use_back=card.w.w>0.&&(data[4].w&1u)!=0u;
    let dims=vec2f(select(textureDimensions(front),textureDimensions(back),use_back));
    let pitch=vec2f(reciprocal32(dims.x),reciprocal32(dims.y));
    let limit=max(row(2u).xy-pitch,vec2f(0.))*0.5;
    let offset=clamp(local*row(2u).xy,-limit,limit);
    let uv=vec2f(card.u.w+round32(offset.x),card.v.w+round32(offset.y));
    var texel:vec4f;
    if use_back{
        texel=read_uv(back,mapped(20u,uv),true);
    }else{texel=read_uv(front,uv,true);}
    let color=rounded3(texel.xyz*card.illumination.xyz)
        +rounded3(row(18u).xyz*product32(texel.w,card.illumination.w));
    return vec4f(color,texel.w);
}

fn key_before(a:vec2u,b:vec2u)->bool{
    return a.x<b.x||(a.x==b.x&&a.y<b.y);
}

// Each peel selects the closest surviving fragment. Atomic insertion order
// never affects a tie. An opaque fragment ends the ray immediately.
fn resolve_cards(pixel:vec2u,p:vec3f)->vec4f{
    var previous=vec2u(0u);
    var result=vec4f(0.);
    let cells=data[0].z*data[0].w;
    for(var layer=0u;layer<cells;layer++){
        var best=vec2u(0xffffffffu);
        var coord=vec2f(0.);
        var more=false;
        var count=(data[0].xy+vec2u(7u))/8u;
        var tile=pixel/8u;
        var start=0u;
        loop{
            var head=atomicLoad(&bins[start+tile.y*count.x+tile.x]);
            while head!=0u{
                let id=(head-1u)>>2u;
                let link=(head-1u)&3u;
                head=cards[id].links[link];
                let w=dot3(cards[id].w.xyz,p);
                if w<=0.||w>1e5{continue;}
                let uv=vec2f(dot3(cards[id].u.xyz,p),dot3(cards[id].v.xyz,p));
                let border=w*0.5;
                if min(uv.x,uv.y)< -border||max(uv.x,uv.y)>=border{continue;}
                let scale=reciprocal32(w);
                let depth=product32(dot3(cards[id].depth.xyz,p),scale);
                if !(depth>=1e-5&&depth<=1e30){continue;}
                let key=vec2u((bitcast<u32>(depth)+8u)>>4u,id);
                if key_before(previous,key){
                    more=more||best.x!=0xffffffffu;
                    if key_before(key,best){best=key;coord=uv*scale;}
                }
            }
            if all(count==vec2u(1u)){break;}
            start+=count.x*count.y;
            tile=tile/2u;
            count=(count+vec2u(1u))/2u;
        }
        if best.x==0xffffffffu{break;}
        result=rounded4(result+rounded4(shade_card(cards[best.y],coord)*(1.-result.w)));
        if !more||result.w>=1.{break;}
        previous=best;
    }
    return result;
}

@compute @workgroup_size(8,8)
fn render_cards(@builtin(global_invocation_id) global:vec3u){
    let pixel=global.xy;
    if any(pixel>=data[0].xy){return;}
    if data[3].z!=0u{
        textureStore(output_image,vec2i(pixel),textureLoad(front,vec2i(pixel),0));
        return;
    }
    var total=vec4f(0.);
    for(var i=0u;i<4u;i++){
        let offset=vec2f(0.25)+vec2f(f32(i&1u),f32(i>>1u))*0.5;
        let point=(vec2f(pixel)+offset)*row(3u).xy;
        total+=resolve_cards(pixel,vec3f(point,1.))*0.25;
    }
    var rgba=vec4f(0.);
    if total.w>0.{
        let bound=vec3f(3.40282347e38);
        rgba=vec4f(clamp(total.xyz/total.w,-bound,bound),min(total.w,1.));
    }
    textureStore(output_image,vec2i(pixel),rgba);
}
