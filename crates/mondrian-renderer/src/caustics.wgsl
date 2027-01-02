// One output-grid index denotes a texel centre. All transforms are
// precomposed in physical space before upload.
struct Card {
    x: vec4f,
    y: vec4f,
}
struct Controls {
    bottom: Card,
    water: Card,
    sky: Card,
    slope: vec4f,
    optics: vec4f,
    sampling: vec4f,
    paint: vec4f,
    light: vec4f,
    lamp: vec4f,
    material: vec4f,
    grid: vec4f,
    kernel: vec4f,
    luminance: vec4f,
    source_color_kind: vec4f,
    source_position_falloff: vec4f,
    source_direction_radius: vec4f,
    source_range_cone: vec4f,
    world_x: vec4f,
    world_y: vec4f,
    gradient: vec4f,
    environment: vec4f,
}
@group(0) @binding(0) var bed: texture_2d<f32>;
@group(0) @binding(1) var image: texture_storage_2d<rgba32float, write>;
@group(0) @binding(2) var<uniform> c: Controls;
@group(0) @binding(3) var<storage,read_write> heights: array<u32>;
@group(0) @binding(4) var<storage,read_write> energy: array<atomic<u32>>;
@group(0) @binding(5) var water: texture_2d<f32>;
@group(0) @binding(6) var sky: texture_2d<f32>;

// The fixed-point conversion and bilinear tap choices need a storage-precision
// result at each step. A signed-zero-only check can be elided when a device
// contracts multiply-adds. Canonicalize all subnormals, matching the device
// arithmetic mode, to make each normal f32 intermediate observable.
fn normal_f32(v: f32) -> f32 {
    return select(v, 0., bitcast<u32>(abs(v)) < 0x800000u);
}
fn normal_f32x4(v: vec4f) -> vec4f {
    return select(v, vec4f(0.), bitcast<vec4u>(abs(v)) < vec4u(0x800000u));
}

fn r2(v: vec2f) -> vec2f { return normal_f32x4(vec4f(v, 0., 0.)).xy; }
fn r3(v: vec3f) -> vec3f { return normal_f32x4(vec4f(v, 0.)).xyz; }

fn resolve(i: i32, size: i32, mode: u32) -> i32 {
    if mode == 0u { return clamp(i, 0, size - 1); }
    if mode == 1u { return select(-1, i, i >= 0 && i < size); }
    let period = select(2 * size, size, mode == 2u);
    let m = ((i % period) + period) % period;
    return select(min(m, period - 1 - m), m, mode == 2u);
}

fn sample_card(tex: texture_2d<f32>, card: Card, p: vec2f) -> vec4f {
    let x = r2(vec2f(card.x.x, card.y.x) * p.x);
    let y = r2(vec2f(card.x.y, card.y.y) * p.y);
    let xy = clamp(r2(x + y) + vec2f(card.x.z, card.y.z), vec2f(-1e9), vec2f(1e9));
    let base = vec2i(floor(xy));
    let t = fract(xy);
    let mode = u32(card.x.w);
    let size = vec2i(textureDimensions(tex));
    var value = vec4f(0.);
    for (var j = 0; j < 2; j++) {
        let wy = select(1. - t.y, t.y, j == 1);
        if wy == 0. { continue; }
        let row = resolve(base.y + j, size.y, mode);
        if row < 0 { continue; }
        for (var i = 0; i < 2; i++) {
            let wx = select(1. - t.x, t.x, i == 1);
            if wx == 0. { continue; }
            let col = resolve(base.x + i, size.x, mode);
            if col < 0 { continue; }
            let v = textureLoad(tex, vec2i(col, row), 0);
            let alpha = normal_f32(clamp(v.w, 0., 1.) * normal_f32(wx * wy));
            if alpha > 0. { value = normal_f32x4(value + normal_f32x4(vec4f(v.xyz, 1.) * alpha)); }
        }
    }
    return value;
}

fn bottom(p: vec2f) -> vec4f {
    if all(c.sampling.xy == vec2f(0.)) { return sample_card(bed, c.bottom, p); }
    var value = vec4f(0.);
    for (var j = -1; j <= 1; j++) {
        for (var i = -1; i <= 1; i++) {
            let weight = select(0.25, 0.5, i == 0) * select(0.25, 0.5, j == 0);
            let xy = p + r2(vec2f(f32(i), f32(j)) * c.sampling.xy);
            value = normal_f32x4(value + normal_f32x4(sample_card(bed, c.bottom, xy) * weight));
        }
    }
    return value;
}

fn valid(p: vec2u) -> bool { return all(p < vec2u(c.grid.zw)); }
fn index_at(p: vec2u) -> u32 { return p.y * u32(c.grid.z) + p.x; }

@compute @workgroup_size(8, 8)
fn height_field(@builtin(global_invocation_id) id: vec3u) {
    if !valid(id.xy) { return; }
    let v = sample_card(water, c.water, vec2f(id.xy));
    let y = r3(c.luminance.xyz * v.xyz);
    let luma = clamp(normal_f32(y.x + y.y) + y.z, 0., 1.);
    heights[index_at(id.xy)] = u32(floor(normal_f32(luma * 65535.) + 0.5));
}

// Each invocation primes one clamped window, then updates it in constant
// work. Stripes never share writes and have bounded execution length.
fn tap(vertical: bool, base: u32, stride: u32, n: i32, i: i32) -> u32 {
    let idx = base + u32(clamp(i, 0, n - 1)) * stride;
    if vertical { return atomicLoad(&energy[idx]); }
    return heights[idx];
}

fn filter_stripe(id: vec2u, vertical: bool) {
    let size = vec2u(c.grid.zw);
    let n = i32(select(size.x, size.y, vertical));
    if id.x >= select(size.y, size.x, vertical) { return; }
    let stride = select(1u, size.x, vertical);
    let base = select(id.x * size.x, id.x, vertical);
    let first = i32(id.y * 128u);
    let r = i32(c.kernel.x);
    let f = u32(c.kernel.y);
    let total = u32(2 * r + 1) * 256u + 2u * f;
    var sum = 0u;
    for (var i = first - r; i <= first + r; i++) {
        sum += tap(vertical, base, stride, n, i);
    }
    for (var j = first; j < min(first + 128, n); j++) {
        let right = tap(vertical, base, stride, n, j + r + 1);
        let left = tap(vertical, base, stride, n, j - r - 1);
        let weighted = sum * 256u + (left + right) * f;
        let value = (weighted + total / 2u) / total;
        let idx = base + u32(j) * stride;
        if vertical { heights[idx] = value; }
        else { atomicStore(&energy[idx], value); }
        sum = sum - tap(vertical, base, stride, n, j - r) + right;
    }
}

@compute @workgroup_size(64)
fn horizontal(@builtin(global_invocation_id) id: vec3u) { filter_stripe(id.xy, false); }
@compute @workgroup_size(64)
fn vertical(@builtin(global_invocation_id) id: vec3u) { filter_stripe(id.xy, true); }

fn scalar_product(a: vec3f, b: vec3f) -> f32 {
    let u = r3(a * b);
    return normal_f32(normal_f32(u.x + u.y) + u.z);
}
fn norm(v: vec3f) -> vec3f {
    return r3(v * divide(1., rounded_sqrt(scalar_product(v, v))));
}
fn normal(p: vec2u) -> vec3f {
    if c.slope.x == 0. { return vec3f(0., 0., 1.); }
    let lo = max(p, vec2u(1u)) - 1u;
    let hi = min(p + 1u, vec2u(c.grid.zw) - 1u);
    let dx = f32(heights[index_at(vec2u(lo.x, p.y))]) - f32(heights[index_at(vec2u(hi.x, p.y))]);
    let dy = f32(heights[index_at(vec2u(p.x, lo.y))]) - f32(heights[index_at(vec2u(p.x, hi.y))]);
    return norm(vec3f(r2(vec2f(dx, dy) * c.slope.xy), 1.));
}
struct Incident {
    normal: vec3f,
    light: vec3f,
    attenuation: f32,
}

fn normalized_components(v: vec3f, denominator: f32) -> vec3f {
    return vec3f(divide(v.x, denominator), divide(v.y, denominator), divide(v.z, denominator));
}

// Mirrors scene_incident on the CPU. Keep the scale-normalized components
// through the cone test, including at the hard edge of a zero-feather spot.
fn illumination(p: vec2f, n: vec3f) -> Incident {
    if c.world_x.w == 0. {
        let offset = r2(r2((p + 0.5) * c.grid.xy) * c.light.w);
        return Incident(n, norm(vec3f(c.light.xy - offset, c.light.z)), 1.);
    }
    let centre = p + 0.5;
    let u = r2(vec2f(c.world_x.x, c.world_y.x) * centre.x);
    let v = r2(vec2f(c.world_x.y, c.world_y.y) * centre.y);
    let xy = r2(r2(u + v) + vec2f(c.world_x.z, c.world_y.z));
    let kind = c.source_color_kind.w;
    let model = c.source_position_falloff.w;
    let axis = c.source_direction_radius.xyz;
    let radius = c.source_direction_radius.w;
    var direction = -axis;
    var distance = 0.;
    if kind != 0. || model != 0. {
        let delta = r3(c.source_position_falloff.xyz - vec3f(xy, 0.));
        let scale = max(max(abs(delta.x), abs(delta.y)), abs(delta.z));
        var unit = vec3f(0.);
        if scale > 0. && scale <= 3.40282346e38 {
            let reduced = normalized_components(delta, scale);
            let len = rounded_sqrt(scalar_product(reduced, reduced));
            distance = normal_f32(len * scale);
            unit = normalized_components(reduced, len);
        }
        if kind != 0. { direction = unit; }
    }
    if direction.z <= 0. { return Incident(n, vec3f(0., 0., 1.), 0.); }
    var attenuation = 1.;
    let outside = distance - radius;
    if model == 1. && outside > 0. {
        let span = c.source_range_cone.x;
        if span == 0. { attenuation = 0.; }
        else { attenuation = max(1. - divide(outside, span), 0.); }
    }
    if model == 2. && outside > 0. {
        let ratio = divide(radius, distance);
        attenuation = normal_f32(ratio * ratio);
    }
    if kind == 2. {
        let angle = scalar_product(-direction, axis);
        let inner = c.source_range_cone.y;
        let outer = c.source_range_cone.z;
        var cone = select(0., 1., angle >= outer);
        if inner > outer { cone = clamp(divide(angle - outer, inner - outer), 0., 1.); }
        attenuation = normal_f32(attenuation * cone);
    }
    let g = r2(r2(c.gradient.xz * n.x) + r2(c.gradient.yw * n.y));
    return Incident(norm(vec3f(g, n.z)), direction, attenuation);
}

fn photon_mass(attenuation: f32) -> f32 {
    return floor(normal_f32(c.sampling.w * attenuation) + 0.5);
}
fn refracted(n: vec3f, l: vec3f) -> vec2f {
    let eta = c.optics.x;
    if eta == 1. { return r2(-l.xy * divide(1., l.z)); }
    let ci = clamp(scalar_product(n, l), 0., 1.);
    let k = normal_f32(normal_f32(eta * eta) * (1. - normal_f32(ci * ci)));
    let cosine = rounded_sqrt(max(0., 1. - k));
    let travel = r3(r3(l * eta) + r3(n * max(0., cosine - normal_f32(eta * ci))));
    return r2(-travel.xy * divide(1., travel.z));
}

@compute @workgroup_size(8, 8)
fn project_light(@builtin(global_invocation_id) id: vec3u) {
    if !valid(id.xy) { return; }
    let p = vec2f(id.xy);
    let beam = illumination(p, normal(id.xy));
    let q = u32(photon_mass(beam.attenuation));
    if q == 0u { return; }
    let flat = refracted(vec3f(0., 0., 1.), beam.light);
    let shift = refracted(beam.normal, beam.light);
    var delta = r2(shift - flat);
    if c.world_x.w != 0. {
        delta = r2(r2(c.gradient.xy * delta.x) + r2(c.gradient.zw * delta.y));
    }
    let pos = clamp(p + r2(delta * c.slope.zw), vec2f(0.), c.grid.zw - 1.);
    let f = vec2u(floor(r2(fract(pos) * f32(q)) + 0.5));
    let a = ((q - f.x) * (q - f.y) + q / 2u) / q;
    let b = q - f.y - a;
    let i = index_at(vec2u(pos));
    if a > 0u { atomicAdd(&energy[i], a); }
    if b > 0u { atomicAdd(&energy[i + 1u], b); }
    if q - f.x > a { atomicAdd(&energy[i + u32(c.grid.z)], q - f.x - a); }
    if f.x > b { atomicAdd(&energy[i + u32(c.grid.z) + 1u], f.x - b); }
}

fn highlight(cosine: f32) -> f32 {
    var n = u32(c.material.w);
    var factor = cosine;
    var power = 1.;
    for (var i = 0u; i < 7u; i++) {
        if (n & 1u) != 0u { power = normal_f32(power * factor); }
        factor = normal_f32(factor * factor);
        n = n >> 1u;
    }
    return normal_f32(power * (1. + normal_f32(fract(c.material.w) * (cosine - 1.))));
}

@compute @workgroup_size(8, 8)
fn shade(@builtin(global_invocation_id) id: vec3u) {
    if !valid(id.xy) { return; }
    let p = vec2f(id.xy);
    let n = normal(id.xy);
    let offset = r2(refracted(n, vec3f(0., 0., 1.)) * c.slope.zw);
    let base = bottom(p + offset);
    var reflection = vec4f(0.);
    if c.sampling.z > 0. {
        let uv = p + r2(r2(n.xy * (2. * n.z)) * c.optics.zw);
        reflection = sample_card(sky, c.sky, uv);
    }
    let a = clamp(base.w, 0., 1.);
    let coverage = normal_f32(a + normal_f32((1. - a) * clamp(normal_f32(reflection.w * c.sampling.z), 0., 1.)));
    if coverage <= 0. {
        textureStore(image, vec2i(id.xy), vec4f(0.));
        return;
    }
    let beam = illumination(p, n);
    let incidence = clamp(scalar_product(beam.normal, beam.light), 0., 1.);
    let half_vector = norm(beam.light + vec3f(0., 0., 1.));
    var spec = 0.;
    if incidence > 0. {
        let cosine = clamp(scalar_product(beam.normal, half_vector), 0., 1.);
        spec = normal_f32(normal_f32(c.material.z * highlight(cosine)) * beam.attenuation);
    }
    var flux = 1.;
    if c.optics.y > 0. {
        flux = f32(atomicLoad(&energy[index_at(id.xy)])) / c.sampling.w;
    }
    let baseline = photon_mass(beam.attenuation) / c.sampling.w;
    let concentration = max(beam.attenuation + normal_f32(c.optics.y * (flux - baseline)), 0.);
    let direct = normal_f32(normal_f32(c.material.y * incidence) * concentration);
    let color = r3(r3(base.xyz * (1. - c.paint.w)) + r3(c.paint.xyz * normal_f32(a * c.paint.w)));
    let emission = r3(c.lamp.xyz * c.lamp.w);
    let irradiance = r3(r3(color * direct) + vec3f(normal_f32(a * spec)));
    let ambient = r3(c.environment.xyz * c.material.x);
    let lit = r3(r3(color * ambient) + r3(irradiance * emission));
    let rgb = r3(lit + r3(reflection.xyz * c.sampling.z));
    textureStore(image, vec2i(id.xy), vec4f(divide(rgb.x, coverage), divide(rgb.y, coverage), divide(rgb.z, coverage), coverage));
}
