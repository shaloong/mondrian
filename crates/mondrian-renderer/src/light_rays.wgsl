const LIGHT_RAYS_TAPS: u32 = 32u;
const LIGHT_RAYS_MAX: f32 = 3.4028234663852886e38;
const LIGHT_RAYS_HALF: f32 = 0.5;
const LIGHT_RAYS_BILINEAR = array<vec2<i32>, 4>(
    vec2<i32>(0, 0), vec2<i32>(1, 0), vec2<i32>(0, 1), vec2<i32>(1, 1),
);

struct LightRaysControls {
    source: vec4<f32>,
    source_luma: vec4<f32>,
    appearance: vec4<f32>,
    tint: vec4<f32>,
    output_luma: vec4<f32>,
    plane: vec4<f32>,
    center_direction: vec4<f32>,
    distance: vec4<f32>,
    direction_mode: vec4<f32>,
    shimmer: vec4<f32>,
    shimmer_aspect: vec4<f32>,
    atmosphere: vec4<f32>,
    atmosphere_aspect: vec4<f32>,
    weights: array<vec4<f32>, 8>,
}

@group(0) @binding(0) var original: texture_2d<f32>;
@group(0) @binding(1) var emission: texture_2d<f32>;
@group(0) @binding(2) var<uniform> light: LightRaysControls;

@vertex
fn vs_light_rays(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let corners = array<vec2<f32>, 3>(vec2<f32>(-1, -1), vec2<f32>(3, -1), vec2<f32>(-1, 3));
    return vec4<f32>(corners[index], 0.0, 1.0);
}

fn ray_source_luma(pixel: vec4<f32>) -> f32 {
    let rgb = max(pixel.rgb, vec3<f32>(0.0));
    let weighted = (rgb.r * light.source_luma.r + rgb.g * light.source_luma.g)
        + rgb.b * light.source_luma.b;
    return clamp(weighted, 0.0, LIGHT_RAYS_MAX) * pixel.a;
}

@fragment
fn fs_emission(@builtin(position) fragment: vec4<f32>) -> @location(0) vec4<f32> {
    let index = vec2<i32>(floor(fragment.xy));
    let pixel = textureLoad(original, index, 0);
    if (pixel.a <= 0.0) {
        return vec4<f32>(0.0);
    }
    var alpha = 0.0;
    if (pixel.a > light.source.y) {
        alpha = (pixel.a - light.source.y) / (1.0 - light.source.y);
    }
    let alpha_mode = u32(light.source.w);
    if (alpha_mode == 3u) {
        return vec4<f32>(alpha);
    }
    let mask = select(1.0, alpha, alpha_mode == 1u || alpha_mode == 2u);
    if (mask == 0.0) {
        return vec4<f32>(0.0);
    }
    var source = ray_source_luma(pixel);
    if (light.source.z == 1.0) {
        let last = vec2<i32>(textureDimensions(original)) - vec2<i32>(1);
        let x = vec2<i32>(1, 0);
        let y = vec2<i32>(0, 1);
        let left = ray_source_luma(textureLoad(original, max(index - x, vec2<i32>(0)), 0));
        let right = ray_source_luma(textureLoad(original, min(index + x, last), 0));
        let top = ray_source_luma(textureLoad(original, max(index - y, vec2<i32>(0)), 0));
        let bottom = ray_source_luma(textureLoad(original, min(index + y, last), 0));
        let gradient = abs(vec2<f32>(right - left, bottom - top)) / (2.0 * light.plane.zw);
        source = min(gradient.x + gradient.y, LIGHT_RAYS_MAX);
    }
    if (source <= light.source.x) {
        return vec4<f32>(0.0);
    }
    let weight = (1.0 - light.source.x / source) * pixel.a * mask;
    return vec4<f32>(max(pixel.rgb, vec3<f32>(0.0)) * weight, weight);
}

// The input texture view exposes exactly the preceding mip.
@fragment
fn fs_emission_reduce(@builtin(position) fragment: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = floor(fragment.xy);
    let input = vec2<f32>(textureDimensions(emission, 0));
    let output = max(floor(input * 0.5), vec2<f32>(1.0));
    let step = input / output;
    let start = pixel * step;
    let end = (pixel + vec2<f32>(1.0)) * step;
    let first = vec2<i32>(floor(start));
    let last = min(vec2<i32>(ceil(end)), vec2<i32>(input));
    var result = vec4<f32>(0.0);
    for (var y = first.y; y < last.y; y += 1) {
        let dy = min(end.y, f32(y) + 1.0) - max(start.y, f32(y));
        for (var x = first.x; x < last.x; x += 1) {
            let dx = min(end.x, f32(x) + 1.0) - max(start.x, f32(x));
            result += textureLoad(emission, vec2<i32>(x, y), 0) * ((dx / step.x) * (dy / step.y));
        }
    }
    return result;
}

fn ray_hash(x: u32, y: u32, salt: u32) -> u32 {
    var bits = (x * 0x9e3779b9u) ^ (y * 0x85ebca6bu) ^ salt;
    bits = (bits ^ (bits >> 16u)) * 0x7feb352du;
    bits = (bits ^ (bits >> 15u)) * 0x846ca68bu;
    return bits ^ (bits >> 16u);
}

fn ray_noise_cell(index: vec2<i32>, salt: u32) -> f32 {
    let x = bitcast<u32>(index.x) & 2047u;
    let y = bitcast<u32>(index.y) & 4095u;
    return f32(ray_hash(x, y, salt) >> 8u) / 16777216.0;
}

fn ray_value_noise(point: vec2<f32>, salt: u32) -> f32 {
    let base = floor(point);
    let index = vec2<i32>(base);
    let fraction = point - base;
    let eased = fraction * fraction * (3.0 - 2.0 * fraction);
    let top = mix(ray_noise_cell(index, salt), ray_noise_cell(index + vec2<i32>(1, 0), salt), eased.x);
    let bottom = mix(ray_noise_cell(index + vec2<i32>(0, 1), salt),
        ray_noise_cell(index + vec2<i32>(1, 1), salt), eased.x);
    return mix(top, bottom, eased.y);
}

fn ray_modulation(point: vec2<f32>, cfg: vec4<f32>, aspect: vec2<f32>, salt: u32) -> f32 {
    if (cfg.x == 0.0) {
        return 1.0;
    }
    let lattice = point * aspect / cfg.z + vec2<f32>(0.5 * cfg.w, -cfg.w);
    let fine = 1.0 - cfg.y;
    let weights = vec3<f32>(1.0, 0.5 * fine, 0.25 * fine * fine);
    let total = (weights.x + weights.y) + weights.z;
    var noise = 0.0;
    for (var octave = 0u; octave < 3u; octave += 1u) {
        let frequency = f32(1u << octave);
        noise += weights[octave] * ray_value_noise(lattice * frequency, salt + octave * 0x3b9au);
    }
    return 1.0 + cfg.x * (2.0 * noise / total - 1.0);
}

fn ray_sample_level(uv: vec2<f32>, lod: u32) -> vec4<f32> {
    let size = vec2<i32>(textureDimensions(emission, lod));
    let position = clamp(uv * vec2<f32>(size) - LIGHT_RAYS_HALF, vec2<f32>(0.0), vec2<f32>(size - 1));
    let floor_position = floor(position);
    let index = vec2<i32>(floor_position);
    let f = position - floor_position;
    let weights = vec4<f32>((1.0-f.x)*(1.0-f.y), f.x*(1.0-f.y), (1.0-f.x)*f.y, f.x*f.y);
    var color = vec4<f32>(0.0);
    for (var k = 0u; k < 4u; k += 1u) {
        let tap = min(index + LIGHT_RAYS_BILINEAR[k], size - 1);
        color += textureLoad(emission, tap, i32(lod)) * weights[k];
    }
    return color;
}

fn ray_sample_emission(uv: vec2<f32>, lod: f32) -> vec4<f32> {
    if (any(uv < vec2<f32>(0.0)) || any(uv > vec2<f32>(1.0))) {
        return vec4<f32>(0.0);
    }
    let level = clamp(lod, 0.0, f32(textureNumLevels(emission) - 1u));
    let lower = u32(floor(level));
    let left = ray_sample_level(uv, lower);
    let blend = level - f32(lower);
    if (blend == 0.0) {
        return left;
    }
    return mix(left, ray_sample_level(uv, lower + 1u), blend);
}

fn ray_integrate(point: vec2<f32>, direction: vec2<f32>, distance: f32) -> vec4<f32> {
    let texels = abs(direction / light.plane.zw);
    let footprint = distance * max(texels.x, texels.y);
    let lod = log2(max(1.0, footprint * (light.distance.w + 1.0 / f32(LIGHT_RAYS_TAPS))));
    var sum = vec4<f32>(0.0);
    for (var tap = 0u; tap < LIGHT_RAYS_TAPS; tap += 1u) {
        let t = (f32(tap) + 0.5) / f32(LIGHT_RAYS_TAPS);
        let uv = (point - distance * t * direction) / light.plane.xy;
        let radiance = ray_sample_emission(uv, lod);
        if (radiance.a == 0.0) {
            continue;
        }
        let shimmer = ray_modulation(uv + vec2<f32>(0.25 * t, 0.0),
            light.shimmer, light.shimmer_aspect.xy, 0x1b246e21u);
        let weight = light.weights[tap / 4u][tap % 4u] * shimmer;
        sum += weight * radiance;
    }
    return vec4<f32>(sum.rgb, min(sum.a, 1.0));
}

fn ray_unassociate(associated: vec4<f32>) -> vec4<f32> {
    if (associated.a <= 0.0) {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(clamp(associated.rgb / associated.a, vec3<f32>(-LIGHT_RAYS_MAX),
        vec3<f32>(LIGHT_RAYS_MAX)), min(associated.a, 1.0));
}

@fragment
fn fs_light_rays(@builtin(position) fragment: vec4<f32>) -> @location(0) vec4<f32> {
    let index = vec2<i32>(floor(fragment.xy));
    let emitter = textureLoad(emission, index, 0);
    if (light.tint.a == 1.0) {
        return ray_unassociate(emitter);
    }
    let base = textureLoad(original, index, 0);
    let point = (vec2<f32>(index) + LIGHT_RAYS_HALF) * light.plane.zw;
    var direction = light.center_direction.zw;
    var distance = light.distance.xyz;
    if (light.direction_mode.x == 0.0) {
        let radial = point - light.center_direction.xy;
        let length_to_center = length(radial);
        if (length_to_center <= 1.0e-6) {
            distance = vec3<f32>(0.0);
        } else {
            direction = radial / length_to_center;
            distance = min(distance, vec3<f32>(length_to_center));
        }
    }
    var raw = vec4<f32>(0.0);
    if (distance.x > 0.0 && all(distance == vec3<f32>(distance.x))) {
        raw = ray_integrate(point, direction, distance.x);
    } else {
        for (var channel = 0u; channel < 3u; channel += 1u) {
            if (distance[channel] > 0.0) {
                let ray = ray_integrate(point, direction, distance[channel]);
                raw[channel] = ray[channel];
                raw.a = max(raw.a, ray.a);
            }
        }
    }
    let atmosphere = ray_modulation(point / light.plane.xy, light.atmosphere,
        light.atmosphere_aspect.xy, 0x8609410au);
    raw = vec4<f32>(raw.rgb * atmosphere, min(raw.a * atmosphere, 1.0));
    let gate = select(1.0, base.a, light.source.w == 2.0);
    let recovery = 1.0 - light.appearance.w * clamp(emitter.a, 0.0, 1.0);
    let brightness = gate * recovery * light.appearance.x;
    if (raw.a <= 0.0 || brightness <= 0.0) {
        return select(base, vec4<f32>(0.0), light.tint.a == 2.0);
    }
    let raw_rgb = clamp(raw.rgb / raw.a, vec3<f32>(0.0), vec3<f32>(LIGHT_RAYS_MAX));
    let neutral = (raw_rgb.r * light.output_luma.r + raw_rgb.g * light.output_luma.g)
        + raw_rgb.b * light.output_luma.b;
    let rgb = max(vec3<f32>(neutral) + (raw_rgb - neutral) * light.appearance.z, vec3<f32>(0.0));
    let strength = raw.a * brightness;
    let ray_rgb = min(pow(rgb, vec3<f32>(light.appearance.y)) * light.tint.rgb * strength,
        vec3<f32>(LIGHT_RAYS_MAX));
    let ray_alpha = min(strength, 1.0);
    if (light.tint.a == 2.0) {
        return ray_unassociate(vec4<f32>(ray_rgb, ray_alpha));
    }
    let base_premultiplied = base.rgb * base.a;
    var combined = base_premultiplied + ray_rgb;
    if (light.output_luma.a == 1.0) {
        combined -= clamp(base_premultiplied, vec3<f32>(0.0), vec3<f32>(base.a))
            * clamp(ray_rgb, vec3<f32>(0.0), vec3<f32>(ray_alpha));
    } else if (light.output_luma.a == 2.0) {
        combined = base_premultiplied * (1.0 - ray_alpha) + ray_rgb;
    }
    return ray_unassociate(vec4<f32>(combined, ray_alpha + base.a * (1.0 - ray_alpha)));
}
