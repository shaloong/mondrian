struct FieldControls {
    response: vec4f,
    settings: vec4u,
    levels: array<vec4u,9>,
}
struct Pair {
    near: vec4f,
    far: vec4f,
}
struct Visibility {
    background: vec4f,
    mass: vec4f,
}
struct Layers {
    near: vec4f,
    far: vec4f,
    background: vec4f,
    mass: vec4f,
}
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var result_image: texture_storage_2d<rgba32float,write>;
@group(0) @binding(2) var<uniform> field: FieldControls;
@group(0) @binding(3) var<storage,read_write> pairs: array<Pair>;
@group(0) @binding(4) var<storage,read_write> visibility: array<Visibility>;
@group(0) @binding(5) var depth_plane: texture_2d<f32>;

fn source_depth(p: vec2u) -> f32 {
    let grid = textureDimensions(depth_plane);
    let uv = (p * grid + grid / 2u) / textureDimensions(image);
    let d = textureLoad(depth_plane, uv, 0);
    let valid = d.w == 1. && all(d.yz == vec2f(0.)) && d.x >= 0. && bitcast<u32>(abs(d.x)) < 0x7f800000u;
    return select(-1., d.x, valid);
}

fn radius(z: f32) -> f32 {
    let g = field.response;
    let d = rounded(z * g.w) - g.x;
    let t = min(max(abs(d) - g.y, 0.) * g.z, 1.);
    let amount = rounded(rounded(t * t) * (3. - 2. * t));
    let r = bitcast<f32>(field.settings.x) * amount;
    return select(r, -r, d < 0.);
}

fn associate(pixel: vec4f) -> vec4f {
    return rounded4(vec4f(pixel.xyz, 1024.) * (clamp(pixel.w, 0., 1.) / 1024.));
}

fn contribution(r: f32, band: f32) -> f32 {
    let t = abs(r) / band;
    let rising = select(2. * t - 1., t, band == 1.);
    return max(min(rising, 2. - t), 0.);
}

fn layers_at(p: vec2u, band: f32) -> Layers {
    let z = source_depth(p);
    if z < 0. { return Layers(); }
    let r = radius(z);
    let color = associate(textureLoad(image, p, 0));
    let w = contribution(r, band);
    let n = select(0., w, r < 0.);
    let f = select(0., w, r > 0.);
    let b = select(1., 0., r < 0.);
    return Layers(rounded4(color*n), rounded4(color*f), color*b, vec4f(n,f,b,1.));
}

fn plus(a: Layers, b: Layers) -> Layers {
    return Layers(a.near+b.near, a.far+b.far, a.background+b.background, a.mass+b.mass);
}
fn scale(a: Layers, w: f32) -> Layers {
    return Layers(rounded4(a.near*w), rounded4(a.far*w), rounded4(a.background*w), rounded4(a.mass*w));
}

var<workgroup> scratch: array<Layers,64>;

// A group handles 16, 4 or 1 cells of a single scale. The grouping,
// private accumulation and pairwise reduction order match the CPU.
@compute @workgroup_size(64)
fn reduce_apertures(@builtin(workgroup_id) group: vec3u, @builtin(local_invocation_index) lane: u32) {
    var index = group.y * field.settings.w + group.x;
    if index >= field.settings.z { return; }
    var level = vec4u(0u);
    var pack = 1u;
    for (var i = 0u; i < field.settings.y; i++) {
        level = field.levels[i];
        pack = max(1u, 64u / (level.x * level.x));
        let groups = (level.y * level.z + pack - 1u) / pack;
        if index < groups { break; }
        index -= groups;
    }
    let side = level.x;
    let lanes = 64u / pack;
    let local = lane % lanes;
    let cell = index * pack + lane / lanes;
    let exists = cell < level.y * level.z;
    let start = vec2u(cell % level.y, cell / level.y) * side;
    let grid = textureDimensions(image);
    let samples = side * side;
    let area = 1. / f32(samples);
    var acc = Layers();
    if exists {
        for (var j = local; j < samples; j += lanes) {
            let pos = start + vec2u(j % side, j / side);
            if all(pos < grid) {
                acc = plus(acc, scale(layers_at(pos, f32(2u * side)), area));
            }
        }
    }
    scratch[lane] = acc;
    workgroupBarrier();
    for (var step = lanes / 2u; step > 0u; step >>= 1u) {
        if local < step {
            scratch[lane] = plus(scratch[lane], scratch[lane + step]);
        }
        workgroupBarrier();
    }
    if local == 0u && exists {
        let dst = level.w + cell;
        let c = scratch[lane];
        pairs[dst] = Pair(c.near, c.far);
        visibility[dst] = Visibility(c.background, c.mass);
    }
}

fn aperture(p: vec2u, band: f32, level: vec4u, center: f32) -> Layers {
    let grid = textureDimensions(image);
    let span = f32(level.x);
    let reach = select(2u, 1u, band == 1.);
    let r = min(band, max(1., bitcast<f32>(field.settings.x)));
    let outer = r + 0.5 * span;
    let cell = p / level.x;
    let low = max(cell, vec2u(reach)) - reach;
    let high = min(cell + (reach + 1u), level.yz);
    var acc = Layers();
    for (var j = low.y; j < high.y; j++) {
        for (var i = low.x; i < high.x; i++) {
            let lo = vec2u(i,j) * level.x;
            let twice = lo + min(lo + level.x, grid);
            let d = vec2i(twice) - vec2i(2u * p + 1u);
            let d2 = f32(d.x*d.x + d.y*d.y) * 0.25;
            let w = clamp(divide(rounded(outer * outer) - d2, 2. * span * r), 0., 1.);
            if w > 0. {
                var v = Layers();
                if level.x == 1u {
                    v = layers_at(vec2u(i,j), band);
                } else {
                    let idx = level.w + j * level.y + i;
                    let a = pairs[idx];
                    let b = visibility[idx];
                    v = Layers(a.near,a.far,b.background,b.mass);
                }
                acc = plus(acc, scale(v, w));
            }
        }
    }
    if acc.mass.w <= 0. { return Layers(); }
    acc = scale(acc, divide(1., acc.mass.w));
    let reveal = select(0., contribution(center,band), center < 0.);
    acc.background = rounded4(acc.background * reveal);
    acc.mass.z = rounded(acc.mass.z * reveal);
    return acc;
}

fn normalize4(v: vec4f, scale_by: f32) -> vec4f {
    return vec4f(divide(v.x,scale_by),divide(v.y,scale_by),divide(v.z,scale_by),divide(v.w,scale_by));
}

fn resolve(acc: Layers, r: f32, original: vec4f) -> vec4f {
    if r == 0. && acc.near.w == 0. { return original; }
    let front = normalize4(acc.near, max(1.,acc.mass.x));
    var behind = vec4f(0.);
    if r < 0. {
        if acc.mass.z > 0. {
            behind = rounded4(normalize4(acc.background,acc.mass.z) * (1. - min(1.,acc.mass.x)));
        }
    } else {
        var base = associate(original);
        if r > 0. && acc.mass.y > 0. {
            base = normalize4(acc.far,acc.mass.y);
        }
        behind = rounded4(base * (1. - min(1.,front.w)));
    }
    let color = front + behind;
    if color.w <= 0. { return vec4f(0.); }
    let limit = vec3f(bitcast<f32>(0x7a7fffffu));
    let rgb = clamp(normalize4(color,color.w).xyz,-limit,limit);
    return vec4f(rgb*1024.,min(color.w,1.));
}

@compute @workgroup_size(8,8)
fn field_depth(@builtin(global_invocation_id) id: vec3u) {
    let p = id.xy;
    let size = textureDimensions(image);
    if any(p >= size) { return; }
    let original = textureLoad(image, p, 0);
    let z = source_depth(p);
    if z < 0. {
        textureStore(result_image,p,original);
        return;
    }
    let r = radius(z);
    let sharp = max(0.,1.-abs(r));
    var acc = Layers();
    if r < 0. {
        acc.mass.x = sharp;
        acc.near = rounded4(associate(original) * sharp);
    } else if r > 0. {
        acc.mass.y = sharp;
        acc.far = rounded4(associate(original) * sharp);
    }
    let base = vec4u(1u,size,0u);
    acc = plus(acc,aperture(p,1.,base,r));
    if bitcast<f32>(field.settings.x) > 1. {
        acc = plus(acc,aperture(p,2.,base,r));
    }
    for (var i=0u; i<field.settings.y; i++) {
        let level=field.levels[i];
        acc=plus(acc,aperture(p,f32(2u*level.x),level,r));
    }
    textureStore(result_image,p,resolve(acc,r,original));
}
