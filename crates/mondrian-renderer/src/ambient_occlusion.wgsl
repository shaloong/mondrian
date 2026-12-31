struct Controls {
    radius: f32, samples: u32, inverse_gamma: f32, lift: f32,
    tint: vec3f, first_tile: u32,
}
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var result_image: texture_storage_2d<rgba32float,write>;
@group(0) @binding(2) var<uniform> control: Controls;
@group(0) @binding(3) var<storage,read_write> disk: array<vec2f>;
@group(0) @binding(4) var depth_image: texture_2d<f32>;

fn valid(p:vec4f)->bool {
    let z=bitcast<u32>(p.z);
    return p.w==1. && z>=0x00800000u && z<0x7f800000u && all(abs(p.xy)<=vec2f(20000.));
}

fn displacement(a:vec4f,b:vec4f,z:f32,dz:f32)->vec3f {
    let terms=rounded4(vec4f((b.xy-a.xy)*z,b.xy*dz));
    return vec3f(terms.xy+terms.zw,dz);
}

fn tangent(a:vec4f,b:vec4f,c:vec4f)->vec3f {
    if !valid(a) && !valid(c) {return vec3f(0.);}
    let after=!valid(a) || (valid(c) && abs(b.z-a.z)>abs(c.z-b.z));
    let lo=select(a,b,after);
    let hi=select(b,c,after);
    let scale=max(lo.z,hi.z);
    return displacement(lo,hi,divide(lo.z,scale),divide(hi.z-lo.z,scale));
}

fn neighbor(at:vec2i,size:vec2i)->vec4f{
    if any(at<vec2i(0)) || any(at>=size) {return vec4f(0.);}
    return textureLoad(depth_image,at,0);
}

fn dot3(a:vec3f,b:vec3f)->f32{
    let terms=rounded4(vec4f(a*b,0.));
    return rounded(terms.x+terms.y)+terms.z;
}

fn surface_normal(at:vec2i,size:vec2i,p:vec4f)->vec3f{
    let x=vec2i(1,0);
    let y=vec2i(0,1);
    let a=tangent(neighbor(at-x,size),p,neighbor(at+x,size));
    let b=tangent(neighbor(at-y,size),p,neighbor(at+y,size));
    let n=rounded4(vec4f(a.zxy*b.yzx,0.)).xyz-rounded4(vec4f(a.yzx*b.zxy,0.)).xyz;
    let square=dot3(n,n);
    if square<1e-34 { return vec3f(0.); }
    let len=rounded_sqrt(square);
    let side=select(-1.,1.,dot3(n,vec3f(p.xy,1.))<=0.);
    return side*vec3f(divide(n.x,len),divide(n.y,len),divide(n.z,len));
}

fn integrate(at:vec2i,size:vec2i,p:vec4f)->f32{
    if bitcast<u32>(control.radius)<0x00800000u {return 0.;}
    let last=size-vec2i(1);
    let span=textureLoad(depth_image,last,0).xy-textureLoad(depth_image,vec2i(0),0).xy;
    if any(span<=vec2f(0.)){return 0.;}
    let focal=vec2f(divide(f32(last.x),span.x),divide(f32(last.y),span.y));
    let ellipse=focal*divide(control.radius,p.z);
    if any(bitcast<vec2u>(ellipse)>=vec2u(0x7f800000u)) || all(ellipse<vec2f(0.5)){return 0.;}
    let n=surface_normal(at,size,p);
    if all(n==vec3f(0.)) {return 0.;}
    let phase=u32((at.x&3)+4*(at.y&3));
    let rot=disk[control.samples+phase];
    let z=divide(p.z,control.radius);
    var sum=0.;
    for(var i=0u;i<control.samples;i++){
        let uv=disk[i];
        // Quantization boundaries must agree with the host exactly.
        let products=rounded4(uv.xxyy*rot.xyyx);
        let unit=vec2f(products.x-products.z,products.y+products.w);
        let offset=floor(rounded4(vec4f(unit*ellipse,0.,0.)).xy+vec2f(0.5));
        if all(offset==vec2f(0.)) || any(offset<vec2f(-at)) || any(offset>=vec2f(size-at)){continue;}
        let q=textureLoad(depth_image,at+vec2i(offset),0);
        if !valid(q) || abs(q.z-p.z)>=control.radius {continue;}
        let d=displacement(p,q,z,(q.z-p.z)/control.radius);
        let square=dot3(d,d);
        if square<1e-24 || square>=1. {continue;}
        let angular=clamp(dot3(n,d)/sqrt(square)-0.001,0.,1.);
        sum+=rounded(angular*(1.-square));
    }
    return divide(sum,f32(control.samples));
}

fn shade(id:vec3u,composite:bool) {
    let extent=textureDimensions(image);
    let columns=(extent.x+63u)/64u;
    let tile=control.first_tile+id.x/64u;
    let pixel=vec2u(tile%columns,tile/columns)*64u+vec2u(id.x%64u,id.y);
    if any(pixel>=extent){return;}
    let size=textureDimensions(depth_image);
    let at=vec2i((pixel*size+size/2u)/extent);
    let p=textureLoad(depth_image,at,0);
    let color=textureLoad(image,pixel,0);
    if !valid(p) {
        textureStore(result_image,pixel,select(vec4f(0.),color,composite));
        return;
    }
    let visibility=pow(clamp(1.-integrate(at,vec2i(size),p),0.,1.),control.inverse_gamma);
    let shadow=rounded((1.-visibility)*(1.-control.lift));
    let scale=vec3f(1.)-rounded4(vec4f(shadow*control.tint,0.)).xyz;
    let base=select(vec4f(1.),color,composite);
    textureStore(result_image,pixel,vec4f(base.rgb*scale,base.a));
}

@compute @workgroup_size(8,8)
fn standalone(@builtin(global_invocation_id) id:vec3u) {shade(id,false);}

@compute @workgroup_size(8,8)
fn multiply(@builtin(global_invocation_id) id:vec3u) {shade(id,true);}
