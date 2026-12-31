struct Scratch {
    profile: vec4<f32>,
    color: vec4<f32>,
}

struct Fiber {
    center_tangent: vec4<f32>,
    shape: vec4<f32>,
}

struct FilmDamage {
    shift: vec4<f32>,
    vignette: vec4<f32>,
    grid: vec4<f32>,
    raster: vec4<f32>,
    dirt: vec4<f32>,
    dirt_params: vec4<u32>,
    scratches: array<Scratch, 5>,
    edge_light: vec4<f32>,
    exposure_count_hotspot: vec4<f32>,
    fibers: array<Fiber, 8>,
}

@group(0) @binding(0) var original: texture_2d<f32>;
@group(0) @binding(1) var intermediate: texture_2d<f32>;
@group(0) @binding(2) var<uniform> settings: FilmDamage;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let geometry = array(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
    return vec4(geometry[index], 0.0, 1.0);
}

fn smooth_profile(start: f32, end: f32, value: f32) -> f32 {
    let t = clamp((value - start) / (end - start), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

fn scramble(value: u32) -> u32 {
    var x = value ^ (value >> 16u);
    x *= 0x7feb352du;
    x ^= x >> 15u;
    x *= 0x846ca68bu;
    return x ^ (x >> 16u);
}

fn random(value: u32) -> f32 {
    return f32(scramble(value) >> 8u) * (1.0 / 16777216.0);
}

fn dirt_coverage(p: vec2<f32>, antialias: f32) -> f32 {
    let base = vec2<i32>(floor(p));
    let seed = settings.dirt_params.z;
    let probability = settings.dirt.w;
    let size = bitcast<f32>(settings.dirt_params.x);
    let blur = bitcast<f32>(settings.dirt_params.y);
    var coverage = 0.0;
    for (var y = -1; y <= 1; y += 1) {
        for (var x = -1; x <= 1; x += 1) {
            let cell = base + vec2(x, y);
            let id = (bitcast<u32>(cell.x) * 0xf8d4f237u) ^ (bitcast<u32>(cell.y) * 0xac958ea7u) ^ seed;
            if (random(id) >= probability) {
                continue;
            }
            let point = p - (vec2<f32>(cell) + (vec2(0.18) + 0.64 * vec2(random(id ^ 13u), random(id ^ 37u))));
            let skew = (random(id ^ 107u) - 0.5) * 0.52;
            let aspect = 0.67 + 0.53 * random(id ^ 89u);
            let adjusted = vec2(point.x + point.y * skew, point.y / aspect);
            let distance = sqrt(dot(adjusted, adjusted));
            let radius = 0.038 * size * (0.65 + 0.7 * random(id ^ 79u));
            let edge = 1.0 - smooth_profile(radius * (1.0 - blur), radius * (1.0 + 0.6 * blur) + antialias, distance);
            coverage = max(coverage, edge * (0.57 + 0.4 * random(id ^ 59u)));
        }
    }
    return coverage;
}

fn crossfade(a: vec3<f32>, b: vec3<f32>, weight: f32) -> vec3<f32> {
    return a * (1.0 - weight) + b * weight;
}

fn fiber_coverage(curve: Fiber, point: vec2<f32>, aa: f32) -> f32 {
    let line = curve.center_tangent;
    let chord = curve.shape.x;
    let bend = curve.shape.y;
    let radius = curve.shape.z;
    let delta = point - line.xy;
    if max(abs(delta.x), abs(delta.y)) > chord + abs(bend) + 2.0 * (radius + aa) {
        return 0.0;
    }
    let u = fma(delta.x, line.z, delta.y * line.w) / chord;
    if abs(u) >= 1.0 {
        return 0.0;
    }
    let v = fma(delta.y, line.z, -delta.x * line.w);
    let u2 = u * u;
    let slope = 2.0 * bend * u / chord;
    let d = abs(fma(-bend, u2, v)) / sqrt(1.0 + slope * slope);
    let thickness = radius * (1.0 - u2 * u2);
    return curve.shape.w * (smooth_profile(-aa, aa, thickness - d) - smooth_profile(-aa, aa, -thickness - d));
}

fn apply_wear(point: vec2<f32>, color: vec3<f32>) -> vec3<f32> {
    var rgb = color;
    let viewport = settings.raster;
    let control = settings.exposure_count_hotspot;
    let light = settings.edge_light;
    if light.w > 0.0 {
        let distance_xy = min(abs(point), abs(viewport.xy - point));
        let footprint = light.w * (vec2(1.0) - 0.7 * min(abs(point / viewport.xy - control.zw), vec2(1.0)));
        let side = 1.0 - smooth_profile(0.0, footprint.y, distance_xy.x);
        let top = 1.0 - smooth_profile(0.0, footprint.x, distance_xy.y);
        rgb += light.rgb * (side + top - side * top);
    }
    var transmission = control.x;
    for (var i = 0u; i < u32(control.y); i += 1u) {
        transmission *= 1.0 - fiber_coverage(settings.fibers[i], point, viewport.w);
    }
    return clamp(rgb, vec3(-3.402823466e38), vec3(3.402823466e38)) * transmission;
}

fn apply_overlay(center: vec2<f32>, input: vec3<f32>) -> vec3<f32> {
    let p = (center + settings.grid.xy) * settings.grid.zw;
    let viewport = settings.raster;
    let v = settings.vignette;
    let lens = fma(p / viewport.xy, vec2(2.0), vec2(-1.0) - v.zw);
    let distance = sqrt(dot(lens, lens));
    let edge = smooth_profile(v.x, 1.42 - 0.2 * v.y, distance);
    let transmittance = 1.0 - v.y * (0.3 + 0.7 * v.y) * edge;
    var rgb = input * (settings.shift.rgb * transmittance);
    if (settings.dirt.w > 0.0) {
        let ratio = 12.0 / viewport.z;
        let coverage = dirt_coverage(p * ratio, min(viewport.w * ratio, 0.125));
        rgb = crossfade(rgb, settings.dirt.rgb, coverage);
    }
    for (var i = 0u; i < 5u; i += 1u) {
        let scratch = settings.scratches[i];
        let profile = scratch.profile;
        if (profile.z <= 0.0) {
            continue;
        }
        let half_width = profile.y * viewport.z;
        let offset = abs(p.x - profile.x * viewport.x);
        let antialias = viewport.w;
        let coverage = 1.0 - smooth_profile(half_width * (1.0 - profile.w), half_width * (1.0 + profile.w) + antialias, offset);
        rgb = crossfade(rgb, scratch.color.rgb, profile.z * coverage);
    }
    return clamp(apply_wear(p, rgb), vec3(-3.402823466e38), vec3(3.402823466e38));
}

fn load_blur(pixel: vec2<i32>, horizontal: bool) -> vec4<f32> {
    if horizontal {
        let p = textureLoad(original, pixel, 0);
        return vec4(p.rgb * p.a, p.a);
    }
    return textureLoad(intermediate, pixel, 0);
}

fn filtered(pixel: vec2<i32>, horizontal: bool) -> vec4<f32> {
    let dim = vec2<i32>(textureDimensions(original));
    let axis = select(1u, 0u, horizontal);
    let spacing = settings.shift.a * settings.raster.z * 0.003 / settings.grid[2u + axis];
    let weight = array<f32, 5>(1.0 / 16.0, 4.0 / 16.0, 6.0 / 16.0, 4.0 / 16.0, 1.0 / 16.0);
    var sum = vec4(0.0);
    for (var i = 0u; i < 5u; i += 1u) {
        let coordinate = clamp(f32(pixel[axis]) + spacing * (f32(i) - 2.0), 0.0, f32(dim[axis] - 1));
        let lo = i32(floor(coordinate));
        let hi = min(lo + 1, dim[axis] - 1);
        let t = coordinate - f32(lo);
        var l = pixel;
        var h = pixel;
        l[axis] = lo;
        h[axis] = hi;
        sum += weight[i] * (load_blur(l, horizontal) * (1.0 - t) + load_blur(h, horizontal) * t);
    }
    return sum;
}

@fragment
fn fs_horizontal(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return filtered(vec2<i32>(floor(position.xy)), true);
}

@fragment
fn fs_finish(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let coords = floor(position.xy);
    let pixel = vec2<i32>(coords);
    let value = textureLoad(original, pixel, 0);
    if value.a <= 0.0 {
        return value;
    }
    var rgb = value.rgb;
    if settings.shift.a > 0.0 {
        let result = filtered(pixel, false);
        if result.a > 0.0 {
            rgb = result.rgb / result.a;
        }
    }
    return vec4(apply_overlay(coords + vec2(0.5), rgb), value.a);
}
