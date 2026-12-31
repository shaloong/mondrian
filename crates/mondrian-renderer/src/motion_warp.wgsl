struct Controls {
    // kind, columns, rows, orientation
    header: vec4f,
    window: vec4f,
    projection: vec4f,
}
@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var output_image: texture_storage_2d<rgba32float, write>;
@group(0) @binding(2) var<uniform> c: Controls;
@group(0) @binding(3) var<storage, read_write> vertices: array<vec2f>;

// Make the same product boundaries observable on devices that contract
// multiply-adds. A single UV ulp may be visible on a high-resolution edge.
fn normal(v: f32) -> f32 {
    return select(v, 0., bitcast<u32>(abs(v)) < 0x800000u);
}
fn normal2(v: vec2f) -> vec2f {
    return select(v, vec2f(0.), bitcast<vec2u>(abs(v)) < vec2u(0x800000u));
}
fn normal4(v: vec4f) -> vec4f {
    return select(v, vec4f(0.), bitcast<vec4u>(abs(v)) < vec4u(0x800000u));
}
fn ratio(a: f32, b: f32) -> f32 {
    return divide(select(a, -a, b < 0.), abs(b));
}
fn det2(a: vec2f, b: vec2f) -> f32 {
    let terms = normal2(a * b.yx);
    return terms.x - terms.y;
}

const MISS = vec2f(-2.);
fn inverse_cell(p: vec2f, i: u32) -> vec2f {
    let a = vertices[i];
    let b = vertices[i+1u];
    let left = vertices[i+3u];
    let d = vertices[i+4u];
    let side = c.header.w;
    if side * det2(b-a, p-a) < 0. || side * det2(d-left, p-left) > 0.
        || side * det2(left-a, p-a) > 0. || side * det2(d-b, p-b) < 0. {
        return MISS;
    }
    let u = b-a;
    let v = left-a;
    let w = (d-left)-u;
    let q = p-a;
    let aa = det2(u,w);
    let bb = det2(u,v)-det2(q,w);
    let k = det2(q,v);
    let discriminant = normal(bb*bb) + normal(normal(4.*aa)*k);
    let root = side*rounded_sqrt(max(discriminant,0.));
    var s = 0.;
    if side * bb >= 0. {
        if bb + root == 0. { return MISS; }
        s = ratio(2.*k, bb+root);
    } else {
        if aa == 0. { return MISS; }
        s = ratio(root-bb, 2.*aa);
    }
    s = clamp(s, 0., 1.);
    let column = v + normal2(w*s);
    let rhs = q - normal2(u*s);
    let axis = select(0u,1u,abs(column.x)<abs(column.y));
    if column[axis] == 0. { return MISS; }
    return vec2f(s,clamp(ratio(rhs[axis],column[axis]),0.,1.));
}

fn row_offset(i: u32, t: f32) -> vec2f {
    return normal2(vertices[i]*(1.-t))+normal2(vertices[i+1u]*t);
}
fn source_position(p: vec2f, size: vec2f) -> vec2f {
    let center = normal2(p+0.5);
    if c.header.x == 2. {
        if any(center < c.window.xy) || any(center >= c.window.zw) {return MISS;}
        return c.projection.xy + normal2(p*c.projection.zw);
    }
    let uv = vec2f(divide(center.x,size.x),divide(center.y,size.y));
    if c.header.x == 4. {return sphere_position(uv,size);}
    if c.header.x == 1. {
        let scale = c.header.yz-1.;
        let grid = normal2(uv*scale);
        let cell = min(floor(grid),scale-1.);
        let f = grid - cell;
        let stride = u32(c.header.y);
        let i = u32(cell.y)*stride+u32(cell.x);
        let delta = normal2(row_offset(i,f.x)*(1.-f.y)) + normal2(row_offset(i+stride,f.x)*f.y);
        return p+normal2(delta*size);
    }
    for (var cell = 0u; cell < 4u; cell++) {
        let origin = vec2u(cell%2u,cell/2u);
        let st = inverse_cell(uv, origin.y*3u+origin.x);
        if st.x >= 0. {
            return normal2(normal2((vec2f(origin)+st)*0.5)*size) - 0.5;
        }
    }
    return MISS;
}

fn associated(pos: vec2i) -> vec4f {
    let v = textureLoad(source,pos,0);
    let a = clamp(v.a,0.,1.);
    return vec4f(normal4(v*a).rgb,a);
}
fn interpolate(a: vec4f, b: vec4f, t: f32) -> vec4f {
    return normal4(a*(1.-t)) + normal4(b*t);
}
fn filtered(p: vec2f, size: vec2f) -> vec4f {
    if any(p < vec2f(-0.5)) || any(p > size-0.5) {return vec4f(0.);}
    let wrap = c.header.x == 4.;
    var index = clamp(p,vec2f(0.),size-1.);
    if wrap { index.x = p.x; }
    var lo = vec2i(floor(index));
    let t = index-vec2f(lo);
    if lo.x < 0 { lo.x = i32(size.x)-1; }
    var hi = min(lo+vec2i(1),vec2i(size)-vec2i(1));
    if wrap && lo.x+1 == i32(size.x) { hi.x = 0; }
    let a = interpolate(associated(lo),associated(vec2i(hi.x,lo.y)),t.x);
    let b = interpolate(associated(vec2i(lo.x,hi.y)),associated(hi),t.x);
    let v = interpolate(a,b,t.y);
    if v.a <= 0. {return vec4f(0.);}
    return vec4f(divide(v.r,v.a),divide(v.g,v.a),divide(v.b,v.a),v.a);
}
@compute @workgroup_size(8,8)
fn resample(@builtin(global_invocation_id) tid: vec3u) {
    let pos = tid.xy;
    let extent = textureDimensions(source);
    if any(pos >= extent) { return; }
    if c.header.x == 0. {
        textureStore(output_image,pos,textureLoad(source,pos,0));
        return;
    }
    let size = vec2f(extent);
    textureStore(output_image,pos,filtered(source_position(vec2f(pos),size),size));
}
