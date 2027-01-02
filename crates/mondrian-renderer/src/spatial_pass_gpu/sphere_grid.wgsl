// Nominal anchors and projected centers retain a residual (Pair.y).
// Rounding to texel coordinates here would change both coverage and ownership.
struct Params {
    pitch_radius: vec4f,
    scatter_phase: vec4f,
    displace_twist: vec4f,
    modes: vec4f,
    salts: vec3u,
    radial_nearest: u32,
    light_relief: vec4f,
    halfway: vec3f,
    period: u32,
    rotation0: vec4f,
    rotation1: vec4f,
    rotation2: vec4f,
    radius_squared: Pair,
    lattice_start: i32,
    lattice_side: u32,
    luma: vec4f,
    grid: vec4u,
    bins: vec4u,
}
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var dst: texture_storage_2d<rgba32float, write>;
@group(0) @binding(2) var<uniform> p: Params;
@group(0) @binding(3) var<storage, read_write> words: array<atomic<u32>>;
@group(0) @binding(4) var<storage, read_write> centers_x: array<Pair>;
@group(0) @binding(5) var<storage, read_write> centers_y: array<Pair>;

const ONE = Pair(1.0, 0.0);
const QUARTER = Pair(1.57079637051, -4.37113900631e-8);
fn scalar(v: f32) -> Pair { return Pair(v, 0.0); }
fn root(v: Pair) -> Pair {
    if (v.x <= 0.0) { return Pair(0.0); }
    let h = sqrt(v.x);
    return sum(h, add_pair(v, -product(h, h)).x / (2.0 * h));
}
fn magnitude(x: Pair, y: Pair) -> Pair {
    return root(add_pair(mul_pair(x,x), mul_pair(y,y)));
}
fn whole(v: Pair) -> f32 {
    let f = floor(v.x);
    return f - select(0.0, 1.0, f == v.x && v.y < 0.0);
}
fn unit(v: Pair) -> Pair {
    if (v.x > 1.0 || (v.x == 1.0 && v.y >= 0.0)) { return ONE; }
    return select(v, Pair(0.0), v.x <= 0.0);
}
fn signed_unit(v: Pair) -> Pair { return add_pair(2.0 * unit(v), -ONE); }

// A device sine evaluated on a large angle is not accurate enough to
// classify a 1/8-pixel silhouette after a 1024-pixel scatter. Reduce to
// +/- pi/4 and preserve both terms through the leading Taylor terms.
fn rotor(radians: Pair) -> vec4f {
    let quadrant = round(radians.x / QUARTER.x);
    let x = add_pair(radians, -mul_pair(scalar(quadrant), QUARTER));
    let z = mul_pair(x, x);
    let a = z.x;
    let st = 1.0/362880.0 + a*(-1.0/39916800.0 + a*(1.0/6227020800.0 - a/1307674368000.0));
    let ct = -1.0/3628800.0 + a*(1.0/479001600.0 + a*(-1.0/87178291200.0 + a/20922789888000.0));
    let s7 = add_pair(-Pair(1.98412701138e-4,-2.72559682072e-12), scalar(a * st));
    let c8 = add_pair(Pair(2.48015876423e-5,-3.40699602590e-13), scalar(a * ct));
    let s5 = add_pair(Pair(8.33333376795e-3,-4.34617201603e-10), mul_pair(z,s7));
    let c6 = add_pair(-Pair(1.38888892252e-3,-3.36310929192e-11), mul_pair(z,c8));
    let s3 = add_pair(-Pair(1.66666671634e-1,-4.96705374053e-9), mul_pair(z,s5));
    let c4 = add_pair(Pair(4.16666679084e-2,-1.24176343513e-9), mul_pair(z,c6));
    let s = add_pair(x, mul_pair(mul_pair(x,z),s3));
    let c = add_pair(ONE, add_pair(-0.5*z, mul_pair(mul_pair(z,z),c4)));
    switch (i32(quadrant) & 3) {
        case 1: { return vec4f(-s,c); }
        case 2: { return vec4f(-c,-s); }
        case 3: { return vec4f(s,-c); }
        default: { return vec4f(c,s); }
    }
}

fn nominal(cell: vec2u) -> vec4f {
    return vec4f(mul_pair(scalar(f32(cell.x)+0.5),p.pitch_radius.xy),
                 mul_pair(scalar(f32(cell.y)+0.5),p.pitch_radius.xy));
}
fn edge(i: u32) -> u32 {
    let x = mul_pair(scalar(f32(i)), p.pitch_radius.xy);
    return u32(-whole(add_pair(-x,scalar(0.5))));
}
fn bounds(cell: vec2u) -> vec4u {
    return vec4u(edge(cell.x), edge(cell.y), min(edge(cell.x+1u),p.grid.x), min(edge(cell.y+1u),p.grid.y));
}
fn random_field(cell: vec2u, salt: u32) -> f32 {
    var h = cell.x*0x9e3779b9u ^ cell.y*0x85ebca6bu ^ salt;
    h = (h ^ (h >> 16u)) * 0x7feb352du;
    h = (h ^ (h >> 15u)) * 0x846ca68bu;
    return f32((h ^ (h >> 16u)) >> 8u) / 16777216.0;
}
fn mean_color(rect: vec4u) -> vec4f {
    var r = Pair(0.0);
    var g = Pair(0.0);
    var b = Pair(0.0);
    var a = Pair(0.0);
    for (var y=rect.y; y<rect.w; y++) {
        for (var x=rect.x; x<rect.z; x++) {
            let texel = textureLoad(src,vec2u(x,y),0);
            let alpha = clamp(texel.a,0.0,1.0);
            r = add_pair(r, product(texel.r,alpha));
            g = add_pair(g, product(texel.g,alpha));
            b = add_pair(b, product(texel.b,alpha));
            a = add_pair(a,scalar(alpha));
        }
    }
    let n = scalar(f32((rect.z-rect.x)*(rect.w-rect.y)));
    return vec4f(div_pair(r,n).x,div_pair(g,n).x,div_pair(b,n).x,div_pair(a,n).x);
}
fn luma(m: vec4f) -> Pair {
    let rg = add_pair(mul_pair(p.luma.xy,scalar(m.r)),mul_pair(p.luma.zw,scalar(m.g)));
    return add_pair(rg,mul_pair(Pair(0.0722,-2.86102294633e-10),scalar(m.b)));
}
fn neighbor(cell: vec2u, current: Pair) -> Pair {
    if (any(cell>=p.grid.zw)) { return current; }
    let rect = bounds(cell);
    if (any(rect.xy>=rect.zw)) { return current; }
    return luma(mean_color(rect));
}
fn channel(m: vec4f, code: u32) -> Pair {
    if (code<=3u) { return unit(scalar(m[code-1u])); }
    if (code==4u) { return unit(luma(m)); }
    if (code==5u) { return scalar(m.a); }
    // Hue and saturation are invariant to a common positive alpha.
    let c = clamp(m.rgb, vec3f(0.0), vec3f(m.a));
    let hi = max(max(c.r,c.g),c.b);
    let lo = min(min(c.r,c.g),c.b);
    if (hi == lo) { return Pair(0.0); }
    let span = sum(hi,-lo);
    if (code==7u) { return div_pair(span,scalar(hi)); }
    var sector = Pair(0.0);
    if (hi==c.r) { sector = div_pair(sum(c.g,-c.b),span); }
    else if (hi==c.g) { sector = add_pair(scalar(2.0),div_pair(sum(c.b,-c.r),span)); }
    else { sector = add_pair(scalar(4.0),div_pair(sum(c.r,-c.g),span)); }
    if (sector.x < 0.0) { sector = add_pair(scalar(6.0),sector); }
    return div_pair(sector,scalar(6.0));
}
fn position_ratio(anchor: vec4f, vertical: bool) -> Pair {
    return unit(div_pair(select(anchor.xy,anchor.zw,vertical),scalar(f32(select(p.grid.x,p.grid.y,vertical)))));
}
fn twist_driver(cell: vec2u, m: vec4f, anchor: vec4f, radial: vec4f) -> Pair {
    let code = u32(p.modes.z);
    if (code<=2u) { return signed_unit(position_ratio(anchor,code==2u)); }
    if (code==3u) {
        return unit(div_pair(magnitude(radial.xy,radial.zw),0.5*magnitude(scalar(f32(p.grid.x)),scalar(f32(p.grid.y)))));
    }
    if (code<=10u) {
        let key = select(code-3u,code-4u,code>=5u && code<=7u);
        return signed_unit(channel(m,select(key,4u,code==4u)));
    }
    if (code<=12u) {
        let step = select(vec2u(1u,0u),vec2u(0u,1u),code==12u);
        let current = luma(m);
        let d = add_pair(neighbor(cell+step,current),-neighbor(cell-step,current));
        return select(d,scalar(sign(d.x)),abs(d.x)>1.0);
    }
    return scalar(2.0*random_field(cell,p.salts.z)-1.0);
}

fn project(cell: vec2u, m: vec4f, anchor: vec4f, radial: vec4f) -> vec4f {
    var x = anchor.xy;
    var y = anchor.zw;
    if (p.scatter_phase.x>0.0) {
        let angle = scalar(random_field(cell,p.salts.x));
        let theta = add_pair(mul_pair(4.0*QUARTER,angle),p.scatter_phase.zw);
        let rotation = rotor(theta);
        let length = mul_pair(p.scatter_phase.xy,root(scalar(random_field(cell,p.salts.y))));
        x = add_pair(x,mul_pair(length,rotation.xy));
        y = add_pair(y,mul_pair(length,rotation.zw));
    }
    if (p.displace_twist.x!=0.0) {
        let code = u32(p.modes.y);
        var t = Pair(0.0);
        if (code>=8u) { t = position_ratio(anchor,code==9u); }
        else { t = channel(m,code); }
        let delta = mul_pair(p.displace_twist.xy,signed_unit(t));
        let len = magnitude(radial.xy,radial.zw);
        if (len.x>1e-12) {
            let scale = div_pair(delta,len);
            x = add_pair(x,mul_pair(scale,radial.xy));
            y = add_pair(y,mul_pair(scale,radial.zw));
        } else { x=add_pair(x,delta); }
    }
    return vec4f(x,y);
}

fn bucket(v: vec2i) -> u32 { return u32(v.y+1)*p.bins.y + u32(v.x+1); }
fn link(key: u32) -> u32 { return p.bins.z + key-1u; }
fn ordinal(cell: vec2u) -> u32 { return cell.y*p.grid.z+cell.x; }
fn count() -> u32 { return p.grid.z*p.grid.w; }

@compute @workgroup_size(8,8)
fn project_cells(@builtin(global_invocation_id) id: vec3u) {
    let cell = id.xy;
    if (any(cell>=p.grid.zw)) { return; }
    let rect = bounds(cell);
    if (any(rect.xy>=rect.zw)) { return; }
    var m = vec4f(0.0);
    if (p.modes.w!=0.0) { m=mean_color(rect); }
    let anchor = nominal(cell);
    let radial = vec4f(add_pair(anchor.xy,scalar(-0.5*f32(p.grid.x))),
                       add_pair(anchor.zw,scalar(-0.5*f32(p.grid.y))));
    let i = ordinal(cell);
    if (p.bins.w!=0xffffffffu) {
        let degrees = mul_pair(p.displace_twist.zw,twist_driver(cell,m,anchor,radial));
        let reduced = add_pair(degrees,-product(round(degrees.x/360.0),360.0));
        atomicStore(&words[p.bins.w+2u*i],bitcast<u32>(reduced.x));
        atomicStore(&words[p.bins.w+2u*i+1u],bitcast<u32>(reduced.y));
    }
    if (p.bins.x==0u) { return; }
    let center = project(cell,m,anchor,radial);
    let side = f32(p.bins.x);
    if (any(center.xz < vec2f(-side)) || any(center.xz >= vec2f(p.grid.xy)+side*0.5+0.5)) { return; }
    centers_x[i] = center.xy;
    centers_y[i] = center.zw;
    var slot = bucket(vec2i(floor(center.xz/side)));
    var key = count()-i;
    // Merge one descending chain with the one already in the bucket.
    // atomicMax keeps the larger head and gives this lane exclusive
    // ownership of the smaller (detached) head. The next comparison is
    // strictly below that winner. Every node is unique and the admission
    // bound on cells per bucket also bounds the length of this loop.
    loop {
        let previous = atomicMax(&words[slot],key);
        if (previous==0u) { break; }
        slot = link(max(key,previous));
        key = min(key,previous);
    }
}

// Half-open cell, upper corner excluded. All filtering clamps to this
// interval before any texel fetch. Smooth factors the 3x3 binomial mask
// and the 2x2 bilinear kernel into a single 4x4 footprint.
fn texel(at: vec2i) -> vec4f {
    let raw = textureLoad(src,at,0);
    let a = clamp(raw.a,0.0,1.0);
    return vec4f(raw.rgb*a,a);
}
fn weights(v: Pair, i: f32, wide: bool) -> vec4f {
    let a = add_pair(scalar(i+1.0),-v).x;
    let b = add_pair(v,scalar(-i)).x;
    if (wide) { return 0.25*vec4f(a,1.0+a,1.0+b,b); }
    return vec4f(a,b,0.0,0.0);
}
// When a rotated coordinate is exactly on a texel boundary, adding
// the integer cell origin can swallow the last binary64 bit. Round the
// residual to that exponent before floor or extracting the fraction.
fn translated(v: Pair, origin: u32) -> Pair {
    let t = add_pair(v,scalar(f32(origin)));
    if (t.x <= 0.0 || t.y == 0.0) { return t; }
    let parts = frexp(t.x);
    let step = ldexp(1.0,parts.exp - select(53,54,parts.fract==0.5 && t.y<0.0));
    return Pair(t.x,round(t.y/step)*step);
}
// The scalar bilinear blend uses a + (b-a)*t. At an almost transparent
// endpoint the f64 product can cancel all but its last bit against a.
// Recover that residual in units of the product's binary64 spacing. This
// keeps hidden color canonical without an alpha threshold or edge bleed.
fn linear(a: vec4f, b: vec4f, weights_ab: vec2f) -> vec4f {
    if (b.a<=a.a*0x1p-36 && a.a>0.0 && weights_ab.x<0x1p-36) {
        let parts = frexp(abs(a));
        let bits = select(vec4i(53),vec4i(54),parts.fract==vec4f(0.5));
        let delta = round(ldexp(b*sign(a),bits-parts.exp));
        let units = round(ldexp(parts.fract*weights_ab.x,bits)+delta);
        let residual = sign(a)*ldexp(units,parts.exp-bits);
        return select(residual,a*weights_ab.x+b*weights_ab.y,abs(b)>abs(a)*0x1p-36);
    }
    return a*weights_ab.x + b*weights_ab.y;
}
fn lookup(rect: vec4u, x: Pair, y: Pair, periodic: bool) -> vec4f {
    let low = vec2i(rect.xy);
    let high = vec2i(rect.zw)-vec2i(1);
    // Sample coordinates are local to one cell. Round the residual at
    // the accuracy of the compensated operations (about 42 significant
    // bits), so exact texel centers have zero weight on their neighbors.
    // This acts on geometry only, never on source or output alpha.
    let scale = select(vec2f(rect.zw-rect.xy),vec2f(0.0),periodic);
    let sx = select(x,scalar(x.x),abs(x.y)<=scale.x*0x1p-42);
    let sy = select(y,scalar(y.x),abs(y.y)<=scale.y*0x1p-42);
    if (p.modes.x==1.0) {
        return texel(clamp(vec2i(i32(whole(sx)),i32(whole(sy))),low,high));
    }
    let u = add_pair(sx,scalar(-0.5));
    let v = add_pair(sy,scalar(-0.5));
    let ij = vec2f(whole(u),whole(v));
    let wide = p.modes.x==3.0;
    let wx = weights(u,ij.x,wide);
    let wy = weights(v,ij.y,wide);
    let base = vec2i(ij)-vec2i(i32(wide));
    if (!wide) {
        let aa = texel(clamp(base,low,high));
        let ab = texel(clamp(base+vec2i(1,0),low,high));
        let ba = texel(clamp(base+vec2i(0,1),low,high));
        let bb = texel(clamp(base+vec2i(1,1),low,high));
        return linear(linear(aa,ab,wx.xy),linear(ba,bb,wx.xy),wy.xy);
    }
    var color = vec4f(0.0);
    for (var row=0;row<4;row++) {
        var horizontal = vec4f(0.0);
        for (var col=0;col<4;col++) {
            horizontal += texel(clamp(base+vec2i(col,row),low,high))*wx[col];
        }
        color += horizontal*wy[row];
    }
    return color;
}

fn coverage(x: Pair, y: Pair) -> f32 {
    let q = abs(vec2f(x.x,y.x));
    let radius = p.pitch_radius.z;
    if (max(q.x,q.y) > radius + 0.376) { return 0.0; }
    let largest = q+vec2f(0.375);
    let r2 = p.radius_squared.xy;
    if (dot(largest,largest) < r2.x*0.99999) { return 1.0; }
    var hits = 0u;
    for (var j=0;j<4;j++) {
        let dy = add_pair(y,scalar(0.25*f32(j)-0.375));
        let dy2 = mul_pair(dy,dy);
        for (var i=0;i<4;i++) {
            let dx = add_pair(x,scalar(0.25*f32(i)-0.375));
            let dist = dx.x*dx.x + dy2.x;
            // The cheap comparison is conclusive away from a boundary.
            // Near a tie use the full terms, retaining inclusive coverage.
            var inside = dist<=r2.x;
            if (abs(dist-r2.x)<=1e-5*r2.x) {
                inside = add_pair(add_pair(mul_pair(dx,dx),dy2),-r2).x<=0.0;
            }
            hits += u32(inside);
        }
    }
    return f32(hits)/16.0;
}

fn shade(world: vec3f) -> f32 {
    let relief = p.light_relief.w;
    let amount = abs(relief);
    if (amount==0.0) { return 1.0; }
    let axis = vec3f(relief*world.xy,world.z);
    var normal = vec3f(0.0,0.0,1.0);
    let length2 = dot(axis,axis);
    if (length2>1e-24) { normal = axis*inverseSqrt(length2); }
    let diffuse = max(0.0,dot(normal,p.light_relief.xyz));
    let s = max(0.0,dot(normal,p.halfway.xyz));
    let s2 = s*s;
    let s4 = s2*s2;
    let s8 = s4*s4;
    let s16 = s8*s8;
    return (1.0-amount)+amount*(0.22+0.78*diffuse)+amount*0.35*(s16*s16*s16);
}

// On the displacement line the rim direction is independent of the rounded
// disk center. Match the scalar radial_rim_texels operation order so a texel
// boundary such as 5*(15-9)/(2*15) stays exactly 1 before the nearest floor.
fn radial_rim_texels(cell: vec2u, pixel: vec2f, dx: Pair, dy: Pair,
                     size: vec2u, fallback: vec4f) -> vec4f {
    let anchor = nominal(cell);
    let rx = add_pair(anchor.xy,scalar(-0.5*f32(p.grid.x)));
    let ry = add_pair(anchor.zw,scalar(-0.5*f32(p.grid.y)));
    let px = add_pair(scalar(pixel.x),-anchor.xy);
    let py = add_pair(scalar(pixel.y),-anchor.zw);
    if (any(mul_pair(rx,py) != mul_pair(ry,px))) { return fallback; }
    let len = magnitude(rx,ry);
    let projection = add_pair(mul_pair(rx,dx),mul_pair(ry,dy));
    if (len.x<=1e-12 || projection.x==0.0) { return fallback; }
    let direction = sign(projection.x);
    let tx = mul_pair(scalar(f32(size.x)),add_pair(len,direction*rx));
    let ty = mul_pair(scalar(f32(size.y)),add_pair(len,direction*ry));
    return vec4f(div_pair(tx,2.0*len),div_pair(ty,2.0*len));
}

fn paint(cell: vec2u, center: vec4f, pixel: vec2f, before: vec4f) -> vec4f {
    let dx = add_pair(scalar(pixel.x),-center.xy);
    let dy = add_pair(scalar(pixel.y),-center.zw);
    let alpha = coverage(dx,dy);
    if (alpha<=0.0) { return before; }
    let rect = bounds(cell);
    if (any(rect.xy>=rect.zw)) { return before; }
    let size = rect.zw-rect.xy;
    // Use the exact hemisphere height at grazing angles. A float-only
    // subtraction under the square root can move a hard texture lookup.
    let r = p.pitch_radius.zw;
    let rho = magnitude(dx,dy);
    let outside = add_pair(rho,-r).x>=0.0;
    let norm = select(r,rho,outside);
    let x = div_pair(dx,norm);
    let y = div_pair(-dy,norm);
    var z = Pair(0.0);
    if (!outside) {
        z = root(add_pair(add_pair(ONE,-mul_pair(x,x)),-mul_pair(y,y)));
    }
    var color = vec4f(0.0);
    var degrees = Pair(0.0);
    if (p.bins.w!=0xffffffffu) {
        let addr = p.bins.w+2u*ordinal(cell);
        degrees = bitcast<Pair>(vec2u(atomicLoad(&words[addr]),atomicLoad(&words[addr+1u])));
    }
    let octant = round(degrees.x/45.0);
    if (all(size==vec2u(1u))) { color = texel(vec2i(rect.xy)); }
    else if (p.lattice_side!=0u && all(degrees==scalar(octant*45.0))) {
        let side = p.lattice_side;
        let start = p.lattice_start;
        let phase = (cell%vec2u(p.period))*(side/p.period);
        let index = vec2i(pixel)-vec2i(rect.xy)-vec2i(start)+vec2i(phase);
        let base = 4u*(u32(i32(octant)&7)*side*side+u32(index.y)*side+u32(index.x));
        let short = cell+vec2u(1u)==p.grid.zw;
        let tx = centers_x[base+u32(short.x)];
        let ty = centers_x[base+2u+u32(short.y)];
        color = lookup(rect,translated(tx,rect.x),translated(ty,rect.y),true);
    }
    else {
        var u = add_pair(add_pair(mul_pair(x,p.rotation0.xy),mul_pair(y,p.rotation1.xy)),mul_pair(z,p.rotation2.xy));
        var v = add_pair(add_pair(mul_pair(x,p.rotation0.zw),mul_pair(y,p.rotation1.zw)),mul_pair(z,p.rotation2.zw));
        if (p.bins.w!=0xffffffffu) {
            let axis = rotor(mul_pair(degrees,Pair(1.74532923847e-2,1.35199604984e-10)));
            let rotated = add_pair(mul_pair(axis.xy,u),mul_pair(axis.zw,v));
            v = add_pair(mul_pair(axis.xy,v),-mul_pair(axis.zw,u));
            u = rotated;
        }
        let tx = mul_pair(0.5*add_pair(ONE,u),scalar(f32(size.x)));
        let ty = mul_pair(0.5*add_pair(ONE,-v),scalar(f32(size.y)));
        var local = vec4f(tx,ty);
        if (outside && p.radial_nearest!=0u) {
            local = radial_rim_texels(cell,pixel,dx,dy,size,local);
        }
        color = lookup(rect,add_pair(scalar(f32(rect.x)),local.xy),add_pair(scalar(f32(rect.y)),local.zw),false);
    }
    let light = shade(vec3f(x.x,y.x,z.x));
    let contribution = vec4f(color.rgb*light,color.a)*alpha;
    return before*(1.0-contribution.a)+contribution;
}

@compute @workgroup_size(8,8)
fn render_disks(@builtin(global_invocation_id) id: vec3u) {
    if (any(id.xy>=p.grid.xy)) { return; }
    let pixel = vec2f(id.xy)+vec2f(0.5);
    var color = vec4f(0.0);
    if (p.pitch_radius.z>0.0) {
        if (p.bins.x==0u) {
            let radius = p.pitch_radius.z + 0.375;
            let a = vec2u(max(vec2f(0.0),floor((pixel-radius)/p.pitch_radius.x-0.5)));
            let b = min(p.grid.zw,vec2u(ceil((pixel+radius)/p.pitch_radius.x+0.5)));
            for (var j=a.y;j<b.y;j++) {
                for (var i=a.x;i<b.x;i++) {
                    color=paint(vec2u(i,j),nominal(vec2u(i,j)),pixel,color);
                }
            }
        } else {
            let top = vec2i(floor(pixel/f32(p.bins.x)-0.5));
            let first = bucket(top);
            let stride = p.bins.y;
            var heads = vec4u(atomicLoad(&words[first]),atomicLoad(&words[first+1u]),
                              atomicLoad(&words[first+stride]),atomicLoad(&words[first+stride+1u]));
            loop {
                let key = max(max(heads.x,heads.y),max(heads.z,heads.w));
                if (key==0u) { break; }
                let i = count()-key;
                let cell = vec2u(i%p.grid.z,i/p.grid.z);
                let center = vec4f(centers_x[i],centers_y[i]);
                color=paint(cell,center,pixel,color);
                heads=select(heads,vec4u(atomicLoad(&words[link(key)])),heads==vec4u(key));
            }
        }
    }
    if (color.a>0.0) { color=vec4f(color.rgb/color.a,min(1.0,color.a)); }
    else { color=vec4f(0.0); }
    textureStore(dst,id.xy,color);
}
