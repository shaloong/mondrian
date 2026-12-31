// Geometry is evaluated on the host from authored time and control values.
// All source samples and all compositing remain on this device.
@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var<storage, read> geometry: array<u32>;

fn unpack_xy(word:u32) -> vec2u {
    return vec2u(word & 65535u, word >> 16u);
}

fn load_pair(index:u32) -> Pair {
    return bitcast<Pair>(vec2u(geometry[index], geometry[index + 1u]));
}

fn inside(x:Pair, y:Pair) -> bool {
    let count = geometry[5];
    if count == 0u {
        let radius2 = load_pair(6u);
        let dot2 = x.x*x.x + y.x*y.x;
        if abs(dot2-radius2.x) > 1e-6 * radius2.x { return dot2 < radius2.x; }
        let r2 = add_pair(mul_pair(x,x), mul_pair(y,y));
        return add_pair(r2, -radius2).x <= 0.;
    }
    for (var i=0u; i<count; i++) {
        let base = 8u+9u*i;
        let ax=load_pair(base);
        let ay=load_pair(base+2u);
        let nx=load_pair(base+4u);
        let ny=load_pair(base+6u);
        // Most samples are far from an edge. Reconstruct the signed
        // distance at higher precision only inside the rounding envelope.
        let d = nx.x*(x.x-ax.x) + ny.x*(y.x-ay.x);
        let error = abs(nx.x)*(abs(x.x)+abs(ax.x)) + abs(ny.x)*(abs(y.x)+abs(ay.x));
        if abs(d) > 1e-6*error {
            if d > 0. { return false; }
        } else {
            let sign = add_pair(mul_pair(nx,add_pair(x,-ax)),mul_pair(ny,add_pair(y,-ay))).x;
            if sign > 0. || (sign == 0. && geometry[base+8u] == 0u) { return false; }
        }
    }
    return true;
}

// Invalid visible samples invalidate a complete bilinear footprint, even
// when one coefficient happens to be zero. Hidden RGB is never observed.
fn associated(p:vec2u) -> vec4f {
    let v = textureLoad(source, vec2i(p), 0);
    let invalid = (bitcast<vec4u>(v) & vec4u(0x7f800000u)) == vec4u(0x7f800000u);
    if invalid.a { return vec4f(-1.); }
    if v.a <= 0. { return vec4f(0.); }
    if any(invalid.rgb) { return vec4f(-1.); }
    let a = min(v.a,1.);
    return vec4f(v.rgb*a,a);
}

struct Cell {
    lo:vec2u,
    hi:vec2u,
    cx:Pair,
    cy:Pair,
}

// Clamp to the cell's texel centres. Compute the smaller weight directly,
// since a tiny opaque contribution next to transparency still carries RGB.
fn weights(t:Pair, limit:u32) -> vec3f {
    let end = f32(limit-1u);
    if t.x <= 0. { return vec3f(0.,1.,0.); }
    if t.x > end || (t.x == end && t.y >= 0.) { return vec3f(end,1.,0.); }
    var i=floor(t.x);
    if i==t.x && t.y<0. { i-=1.; }
    return vec3f(i, ((i+1.)-t.x)-t.y, (t.x-i)+t.y);
}

fn sample_cell(cell:Cell,x:Pair,y:Pair) -> vec4f {
    let extent = vec2f(textureDimensions(source));
    // Clip the continuous shape to the original half-open raster *before*
    // any clamping, so a partial edge cell cannot grow outside the image.
    let sx=add_pair(cell.cx,x);
    let sy=add_pair(cell.cy,y);
    if sx.x<0. || sy.x<0. || sx.x>extent.x || sy.x>extent.y ||
       (sx.x==extent.x && sx.y>=0.) || (sy.x==extent.y && sy.y>=0.) { return vec4f(0.); }
    let n = cell.hi-cell.lo;
    let wx = weights(add_pair(sx,Pair(-0.5-f32(cell.lo.x),0.)), n.x);
    let wy = weights(add_pair(sy,Pair(-0.5-f32(cell.lo.y),0.)), n.y);
    let lo = cell.lo + vec2u(u32(wx.x),u32(wy.x));
    let hi = min(lo+vec2u(1u),cell.hi-vec2u(1u));
    let a = associated(lo);
    let b = associated(vec2u(hi.x,lo.y));
    let c = associated(vec2u(lo.x,hi.y));
    let d = associated(hi);
    if min(min(a.a,b.a),min(c.a,d.a))<0. { return vec4f(0.); }
    return ((a*wx.y+b*wx.z)*wy.y + (c*wx.y+d*wx.z)*wy.z);
}

// Start at the first subsample and walk the inverse rotation basis. The
// cell's angle and position have already been range-reduced in f64.
fn fragment_sum(cell:Cell,dx:Pair,dy:Pair,c:Pair,s:Pair) -> vec4f {
    var x0=add_pair(mul_pair(c,dx),mul_pair(s,dy));
    var y0=add_pair(mul_pair(-s,dx),mul_pair(c,dy));
    var value=vec4f(0.);
    for(var j=0u;j<4u;j++){
        var x=x0;
        var y=y0;
        for(var i=0u;i<4u;i++){
            if inside(x,y){
                value += sample_cell(cell,x,y)*0.0625;
            }
            x=add_pair(x,0.25*c);
            y=add_pair(y,-0.25*s);
        }
        x0=add_pair(x0,0.25*s);
        y0=add_pair(y0,0.25*c);
    }
    return value;
}

fn straight(value:vec4f) -> vec4f {
    let a=min(1.,value.a);
    if a<=0. { return vec4f(0.); }
    let rgb=vec3f(divide(value.r,a),divide(value.g,a),divide(value.b,a));
    let largest=bitcast<f32>(0x7f7fffffu);
    return vec4f(clamp(rgb,vec3f(-largest),vec3f(largest)),a);
}

@fragment
fn fs_main(@builtin(position) position:vec4f) -> @location(0) vec4f {
    let p=vec2u(position.xy);
    let mode=geometry[0];
    if mode==0u { return textureLoad(source,vec2i(p),0); }
    let step=geometry[1];
    let size=textureDimensions(source);
    let first=vec2f(p)+vec2f(0.125);
    if mode==1u {
        let lo=p/step*step;
        let center=vec2f(lo)+vec2f(0.5*f32(step));
        let cell=Cell(lo,min(lo+vec2u(step),size),Pair(center.x,0.),Pair(center.y,0.));
        let d=first-center;
        return straight(fragment_sum(cell,Pair(d.x,0.),Pair(d.y,0.),Pair(1.,0.),Pair(0.)));
    }

    let tile=p/geometry[2];
    let index=tile.y*geometry[3]+tile.x;
    let table=geometry[4];
    let end=geometry[table+index+1u];
    let stride=select(11u,16u,step==0u);
    var accum=vec4f(0.);
    // The host rejects the entire packet above the tile work limit. Every
    // fragment below that limit is consumed, in stable source order.
    for(var k=geometry[table+index];k<end;k++){
        let base=44u+stride*geometry[table+k];
        let lo=unpack_xy(geometry[base]);
        let hi=unpack_xy(geometry[base+1u]);
        if any(p<lo) || any(p>=hi){ continue; }
        let src=unpack_xy(geometry[base+10u]);
        var cell:Cell;
        cell.lo=src;
        if step==0u {
            cell.hi=unpack_xy(geometry[base+11u]);
            cell.cx=load_pair(base+12u);
            cell.cy=load_pair(base+14u);
        } else {
            let center=vec2f(src)+vec2f(0.5*f32(step));
            cell.hi=min(src+vec2u(step),size);
            cell.cx=Pair(center.x,0.);
            cell.cy=Pair(center.y,0.);
        }
        let dx=add_pair(Pair(first.x,0.),-load_pair(base+2u));
        let dy=add_pair(Pair(first.y,0.),-load_pair(base+4u));
        let v=fragment_sum(cell,dx,dy,load_pair(base+6u),load_pair(base+8u));
        accum=v+(1.-min(v.a,1.))*accum;
    }
    return straight(accum);
}
