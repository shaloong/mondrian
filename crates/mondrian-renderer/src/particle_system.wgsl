struct Controls {
    physical_per_sample: vec2<f32>,
    antialias_radius: f32,
    ellipse_aspect: f32,
    tile_cols: u32,
    tile_size: u32,
    blend: u32,
    particle_count: u32,
};

struct Particle {
    center_radius: vec4<f32>,
    orientation: vec4<f32>,
    color: vec4<f32>,
};

@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var<uniform> controls: Controls;
@group(0) @binding(2) var<storage, read> particles: array<vec4f>;
@group(0) @binding(3) var<storage, read> index: array<u32>;

@group(0) @binding(4) var picture: texture_2d<f32>;

@group(0) @binding(5) var<uniform> texture_rows:array<vec4f,2>;
fn row(i:u32)->vec4f { return texture_rows[i]; }

// Preserve the CPU's f32 coordinate rounding before applying the texture's
// affine transform. A fused multiply-add here can select a different texel.
fn textured_ink(p: Particle,center:vec2f)->vec4f {
    let d = (center - p.center_radius.xy) * controls.physical_per_sample;
    let x = round32(product32(p.orientation.x,d.x)+product32(p.orientation.y,d.y));
    let y = round32(product32(p.orientation.x,d.y)-product32(p.orientation.y,d.x));
    let uv = vec2f(round32(product32(x,p.orientation.z)+0.5),round32(product32(y,p.orientation.w)+0.5));
    let texel=read_uv(picture,mapped(0u,uv),true);
    if texel.a<=0.0 { return vec4f(0.); }
    return rounded4(vec4f(rounded3(texel.rgb/texel.a),texel.a)*p.color);
}

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32) -> @builtin(position) vec4<f32> {
    let points = array(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    return vec4(points[vertex], 0.0, 1.0);
}

fn wave_distance(point: vec2<f32>, radius: f32, half_angle: f32, endpoint: vec2f) -> f32 {
    if half_angle == 0.0 || radius == 0.0 {
        return length(point) - radius;
    }
    let period = 2.0 * half_angle;
    var sector = 0.0;
    if any(point != vec2(0.0)) {
        sector = round(atan2(point.y, point.x) / period) * period;
    }
    let axis = vec2(cos(sector), sin(sector));
    let folded = vec2(dot(axis, point), abs(axis.x * point.y - axis.y * point.x));
    let start = vec2(radius, 0.0);
    let edge = endpoint - start;
    let delta = folded - start;
    let ratio = clamp(dot(delta, edge) / max(dot(edge, edge), 1.17549435e-38), 0.0, 1.0);
    let d = length(delta - ratio * edge);
    return select(d, -d, edge.x * delta.y > edge.y * delta.x);
}

fn load_particle(base: u32) -> Particle {
    return Particle(particles[base], particles[base + 1u], particles[base + 2u]);
}

fn stroke_opacity(profile: u32, z: f32) -> f32 {
    switch profile {
        case 2u: { return 1.0 - abs(z); }
        case 3u: { return 0.5 + 0.5 * z; }
        case 4u: { return 0.5 - 0.5 * z; }
        case 5u: {
            let tail = 0.011108996;
            return (exp(-4.5 * z * z) - tail) / (1.0 - tail);
        }
        case 6u: { return cos(1.57079632679 * z); }
        case 7u: {
            let t = 1.0 - z * z;
            return t * t;
        }
        default: { return 1.0; }
    }
}

fn stroke_sample(profile: u32, d: f32, h: f32, aa: f32) -> f32 {
    if profile == 1u {
        return clamp((h + aa - abs(d)) / (2.0 * aa), 0.0, 1.0);
    }
    let lo = max(-h, d - aa);
    let hi = min(h, d + aa);
    if lo >= hi { return 0.0; }
    let z = clamp((lo + hi) / (2.0 * h), -1.0, 1.0);
    return min(1.0, (hi - lo) / (2.0 * aa)) * clamp(stroke_opacity(profile, z), 0.0, 1.0);
}

// Curves use a folded sector. A full custom loop instead uses an
// even-odd test so the signed stroke still works at concave corners.
fn wave_path_distance(point: vec2f, radius: f32, angle: f32, start: u32, count: u32) -> f32 {
    if angle == 0.0 && particles[start].x > 1.5 { return 1.0e20; }
    if radius == 0.0 { return length(point); }
    var p = point;
    if angle > 0.0 && any(point != vec2f(0.0)) {
        let period = 2.0 * angle;
        let sector = round(atan2(p.y, p.x) / period) * period;
        let axis = vec2f(cos(sector), sin(sector));
        p = vec2f(dot(axis, p), abs(axis.x * p.y - axis.y * p.x));
    }
    var best = 3.4028234e38;
    var inside = false;
    for (var i = 0u; i < count; i++) {
        let segment = particles[start + i] * radius;
        let a = segment.xy;
        let b = segment.zw;
        let edge = b - a;
        let delta = p - a;
        let t = clamp(dot(delta, edge) / max(dot(edge, edge), 1.17549435e-38), 0.0, 1.0);
        let q = delta - t * edge;
        let d = dot(q, q);
        let left = edge.x * delta.y > edge.y * delta.x;
        if angle == 0.0 {
            if ((a.y > p.y) != (b.y > p.y)) && (left == (b.y > a.y)) { inside = !inside; }
        } else if d < best { inside = left; }
        best = min(best, d);
    }
    return select(sqrt(best), -sqrt(best), inside);
}

fn wave_coverage(p: Particle, stroke: vec4f, center: vec2f) -> f32 {
    let delta = (center - p.center_radius.xy) * controls.physical_per_sample;
    let quality = u32(p.center_radius.w);
    var coverage = 0.0;
    for (var j = 0u; j < quality; j++) {
        let cell = particles[4u * controls.particle_count + j];
        let pos = delta + cell.xy;
        let rotated = vec2f(dot(p.orientation.xy, pos),
                            p.orientation.x * pos.y - p.orientation.y * pos.x);
        var distance = 0.0;
        if p.orientation.w == 0.0 {
            distance = wave_distance(rotated, p.center_radius.z, p.orientation.z, stroke.xy);
        } else {
            let path_point = vec2f(rotated.x, select(rotated.y, -rotated.y, p.orientation.w < 0.0));
            let path_start = 4u * controls.particle_count + quality + u32(stroke.x);
            distance = wave_path_distance(path_point, p.center_radius.z, p.orientation.z,
                path_start, u32(abs(p.orientation.w)));
        }
        coverage += stroke_sample(u32(stroke.w), distance, stroke.z, cell.z);
    }
    return coverage / f32(quality);
}

fn particle_coverage(p: Particle, center: vec2<f32>) -> f32 {
    let delta = (center - p.center_radius.xy) * controls.physical_per_sample;
    let radius = p.center_radius.z;
    let aa = controls.antialias_radius;
    if p.center_radius.w >= 0.0 {
        let distance = sqrt(delta.x * delta.x + delta.y * delta.y);
        let softness = max(radius * (1.0 - p.center_radius.w), aa);
        return clamp((radius + aa - distance) / (softness + aa), 0.0, 1.0)
            * min(radius * radius / (aa * aa), 1.0);
    }
    let x = p.orientation.x * delta.x + p.orientation.y * delta.y;
    let y = p.orientation.x * delta.y - p.orientation.y * delta.x;
    let sx = x * controls.ellipse_aspect;
    let distance = sqrt(sx * sx + y * y) - radius * controls.ellipse_aspect;
    let weight = min(radius * radius * controls.ellipse_aspect / (aa * aa), 1.0);
    return clamp(0.5 - 0.5 * distance / aa, 0.0, 1.0) * weight;
}

fn paint(backdrop: vec4<f32>, color: vec3<f32>, alpha: f32) -> vec4<f32> {
    if alpha <= 0.0 { return backdrop; }
    let base_alpha = clamp(backdrop.a, 0.0, 1.0);
    if base_alpha <= 0.0 { return vec4(color, alpha); }
    let base = backdrop.rgb;
    let under_alpha = base_alpha * (1.0 - alpha);
    let output_alpha = alpha + under_alpha;
    var ink = color;
    switch controls.blend {
        case 0u: {
            return vec4((base * base_alpha + color * alpha) / output_alpha, output_alpha);
        }
        case 2u: {
            ink = 1.0 - (1.0 - base) * (1.0 - color);
        }
        case 3u: {
            ink = select(
                1.0 - 2.0 * (1.0 - base) * (1.0 - color),
                2.0 * base * color,
                base <= vec3(0.5),
            );
        }
        default: {}
    }
    return vec4((ink * alpha + base * under_alpha) / output_alpha, output_alpha);
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    if controls.particle_count == 0u { return vec4(0.0); }
    let pixel = vec2<u32>(position.xy);
    let center = vec2<f32>(pixel) + vec2(0.5);
    let tile = pixel / vec2(controls.tile_size);
    let slot = tile.y * controls.tile_cols + tile.x;
    var result = textureLoad(source, vec2<i32>(pixel), 0);
    let end = index[slot + 1u];
    if controls.blend == 7u {
        var ink = vec4f(0.0);
        for (var i = index[slot]; i < end; i += 1u) {
            let base = 4u * index[i];
            let p = load_particle(base);
            let alpha = wave_coverage(p, particles[base + 3u], center) * p.color.a;
            ink = paint(ink, p.color.rgb, alpha);
        }
        return ink;
    }
    if controls.blend == 6u {
        var coverage = 0.0;
        for (var i = index[slot]; i < end; i += 1u) {
            let p = load_particle(3u * index[i]);
            let alpha = particle_coverage(p, center) * p.color.a;
            coverage = alpha + coverage * (1.0 - alpha);
        }
        if coverage <= 0.0 { return vec4(0.0); }
        return vec4(result.rgb, result.a * coverage);
    }
    if controls.blend == 5u { result = vec4(0.0); }
    for (var i = index[slot]; i < end; i += 1u) {
        let p = load_particle(3u * index[i]);
        let coverage=particle_coverage(p,center);
        if coverage > 0.0 {
            var ink=p.color;
            if p.orientation.z>0.0 { ink=textured_ink(p,center); }
            result=paint(result,ink.rgb,coverage*ink.a);
        }
    }
    return result;
}
