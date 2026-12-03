struct Light {
    bounds: vec4<f32>,
    profile: vec4<f32>,
    origin: vec4<f32>,
    emission: vec4<f32>,
};

struct Lighting {
    ambient: vec4<f32>,
    material: vec4<f32>,
    grid: vec4<f32>,
    map_x: vec4<f32>,
    map_y: vec4<f32>,
    options: vec4<u32>,
    lights: array<Light, 5>,
};

struct Incident {
    direction: vec3<f32>,
    strength: f32,
};

@group(0) @binding(0) var layer: texture_2d<f32>;
@group(0) @binding(1) var height_map: texture_2d<f32>;
@group(0) @binding(2) var<uniform> settings: Lighting;

const EPSILON: f32 = 0.0000001192092896;
const MAX_FINITE: f32 = 3.4028234663852886e38;
const BILINEAR_OFFSETS: array<vec2<i32>, 4> = array<vec2<i32>, 4>(
    vec2<i32>(0, 0), vec2<i32>(1, 0), vec2<i32>(0, 1), vec2<i32>(1, 1)
);

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let xy = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    return vec4(xy[i], 0.0, 1.0);
}

fn dot3(a: vec3<f32>, b: vec3<f32>) -> f32 {
    return (a.x * b.x + a.y * b.y) + a.z * b.z;
}

fn normalized(vec: vec3<f32>) -> vec3<f32> {
    let absolute = abs(vec);
    let peak = max(max(absolute.x, absolute.y), absolute.z);
    if peak == 0.0 {
        return vec3(0.0, 0.0, 1.0);
    }
    let scaled = vec / peak;
    return scaled / sqrt(dot3(scaled, scaled));
}

fn map_channel(index: vec2<i32>, size: vec2<i32>, channel: u32, repeat_edges: bool) -> f32 {
    if repeat_edges {
        return textureLoad(height_map, clamp(index, vec2<i32>(0), size - vec2<i32>(1)), 0)[channel];
    }
    if all(index >= vec2<i32>(0)) && all(index < size) {
        return textureLoad(height_map, index, 0)[channel];
    }
    return 0.0;
}

fn height_at(center: vec2<f32>) -> f32 {
    let u = (settings.map_x.x * center.x + settings.map_x.y * center.y) + settings.map_x.z;
    let v = (settings.map_y.x * center.x + settings.map_y.y * center.y) + settings.map_y.z;
    let size = vec2<i32>(textureDimensions(height_map));
    let mapped_center = vec2(u, v) * vec2<f32>(size);
    let channel = min(settings.options.z, 3u);
    let repeat_edges = (settings.options.w & 1u) != 0u;
    if (settings.options.w & 2u) != 0u {
        return clamp(map_channel(vec2<i32>(floor(mapped_center)), size, channel, repeat_edges), 0.0, 1.0);
    }
    let sample_pos = mapped_center - vec2(0.5);
    if !repeat_edges && (any(sample_pos < vec2(-1.0)) || any(sample_pos >= vec2<f32>(size))) {
        return 0.0;
    }
    let at = select(sample_pos, clamp(sample_pos, vec2(0.0), vec2<f32>(size) - vec2(1.0)), repeat_edges);
    let base = floor(at);
    let weight = at - base;
    let other = vec2(1.0) - weight;
    let weights = vec4(other.x * other.y, weight.x * other.y, other.x * weight.y, weight.x * weight.y);
    var result = 0.0;
    for (var i = 0u; i < 4u; i++) {
        result += weights[i] * map_channel(vec2<i32>(base) + BILINEAR_OFFSETS[i], size, channel, repeat_edges);
    }
    return clamp(result, 0.0, 1.0);
}

fn surface_normal(center: vec2<f32>) -> vec3<f32> {
    if settings.options.y == 0u {
        return vec3(0.0, 0.0, 1.0);
    }
    let x = height_at(center + vec2(1.0, 0.0)) - height_at(center - vec2(1.0, 0.0));
    let y = height_at(center + vec2(0.0, 1.0)) - height_at(center - vec2(0.0, 1.0));
    let gradient = (-0.5 * settings.map_y.w) * vec2(x, y) / settings.grid.xy;
    return normalized(vec3(gradient, 1.0));
}

fn incident(light: Light, point: vec2<f32>) -> Incident {
    let gain = light.profile.w;
    if light.origin.w != 0.0 {
        return Incident(light.origin.xyz, gain);
    }
    let p = point - light.bounds.xy;
    let axis = light.profile.xy;
    let major = (p.x * axis.x + p.y * axis.y) * light.bounds.z;
    let minor = (-p.x * axis.y + p.y * axis.x) * light.bounds.w;
    let q = major * major + minor * minor;
    if q >= 1.0 {
        return Incident(vec3(0.0, 0.0, 1.0), 0.0);
    }
    let focus = light.profile.z;
    let slope = clamp((sqrt(q) - focus) / max(1.0 - focus, EPSILON), 0.0, 1.0);
    let envelope = 1.0 - slope * slope * (3.0 - 2.0 * slope);
    let direction = normalized(vec3(light.origin.xy - point, light.origin.z));
    return Incident(direction, envelope * gain);
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let coordinates = floor(position.xy);
    let input = textureLoad(layer, vec2<i32>(coordinates), 0);
    if input.a <= 0.0 {
        return input;
    }
    let center = coordinates + vec2(0.5);
    let point = (center + settings.grid.zw) * settings.grid.xy;
    let normal = surface_normal(center);
    let gloss = settings.material.x;
    let shininess = settings.material.y;
    let material = settings.material.z;
    let exposure = settings.material.w;
    var albedo = settings.ambient.rgb;
    var reflected = vec3(0.0);
    for (var i = 0u; i < min(settings.options.x, 5u); i++) {
        let light = settings.lights[i];
        let incoming = incident(light, point);
        let direction = incoming.direction;
        let diffuse = max(dot3(normal, direction), 0.0);
        if diffuse == 0.0 || incoming.strength == 0.0 {
            continue;
        }
        let half_vector = normalized(direction + vec3(0.0, 0.0, 1.0));
        let highlight = pow(clamp(dot3(normal, half_vector), 0.0, 1.0), shininess) * gloss;
        albedo += incoming.strength * (light.emission.rgb * diffuse + vec3(material * light.emission.a * highlight));
        reflected += incoming.strength * (1.0 - material) * light.emission.rgb * highlight;
    }
    let rgb = clamp(fma(input.rgb, albedo * exposure, reflected * exposure), vec3(-MAX_FINITE), vec3(MAX_FINITE));
    return vec4(rgb, input.a);
}
