struct LightProfile {
    core_color: vec4<f32>,
    glow_color: vec4<f32>,
    profile: vec4<f32>,
    physical_step: vec2<f32>,
    stage_origin: vec2<f32>,
    coverage: vec4<f32>,
    first_leaf: u32,
    segment_count: u32,
    on_original: u32,
    padding: u32,
};

struct Segment {
    start: vec2<f32>,
    end: vec2<f32>,
    strength: vec2<f32>,
    alive: u32,
    padding: u32,
};

struct Bounds {
    minimum: vec2<f32>,
    maximum: vec2<f32>,
};

@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var<uniform> light: LightProfile;
@group(0) @binding(2) var<storage, read> segments: array<Segment>;
@group(0) @binding(3) var<storage, read> bounds: array<Bounds>;

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let xy = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    return vec4(xy[i], 0.0, 1.0);
}

fn segment_field(segment: Segment, point: vec2<f32>) -> vec2<f32> {
    let delta = segment.end - segment.start;
    let offset = point - segment.start;
    let dot_product = offset.x * delta.x + offset.y * delta.y;
    let length_squared = delta.x * delta.x + delta.y * delta.y;
    let t = clamp(dot_product / max(length_squared, 0.0000001192092896), 0.0, 1.0);
    let relative = offset - delta * t;
    let distance = sqrt(relative.x * relative.x + relative.y * relative.y);
    let strength = segment.strength.x + (segment.strength.y - segment.strength.x) * t;
    return vec2(distance, strength);
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let point = (floor(position.xy) + vec2(0.5) + light.stage_origin) * light.physical_step;
    let pixel_half_width = light.coverage.x;
    let core_radius = select(0.0, light.profile.x, light.profile.y > 0.0 && light.core_color.a > 0.0);
    let glow_radius = select(0.0, light.profile.z, light.profile.w > 0.0 && light.glow_color.a > 0.0);
    let radius = max(core_radius, glow_radius) + pixel_half_width;
    var core = 0.0;
    var glow = 0.0;
    var stack: array<u32, 12>;
    stack[0] = 1u;
    var pending = 1u;
    while pending > 0u {
        pending -= 1u;
        let node = stack[pending];
        let box = bounds[node];
        if any(point < box.minimum - vec2(radius)) || any(point > box.maximum + vec2(radius)) {
            continue;
        }
        if node < light.first_leaf {
            stack[pending] = 2u * node + 1u;
            stack[pending + 1u] = 2u * node;
            pending += 2u;
            continue;
        }
        let start = (node - light.first_leaf) * 4u;
        let end = min(start + 4u, light.segment_count);
        for (var i = start; i < end; i++) {
            if segments[i].alive == 0u {
                continue;
            }
            let field = segment_field(segments[i], point);
            let edge = clamp((light.profile.x + pixel_half_width - field.x)
                / (2.0 * pixel_half_width), 0.0, 1.0);
            let relative = min(field.x / (light.profile.z + pixel_half_width), 1.0);
            let halo = 1.0 - relative * relative;
            core = max(core, edge * field.y);
            glow = max(glow, halo * halo * field.y);
        }
    }
    let ca = clamp(core * light.profile.y * light.core_color.a, 0.0, 1.0);
    let ga = clamp(glow * light.profile.w * light.glow_color.a, 0.0, 1.0);
    let a = ca + ga * (1.0 - ca);
    var under = vec4(0.0);
    if light.on_original != 0u {
        under = textureLoad(source, vec2<i32>(floor(position.xy)), 0);
    }
    if a == 0.0 {
        return under;
    }
    let out_alpha = a + under.a * (1.0 - a);
    let rgb = (light.core_color.rgb * ca + light.glow_color.rgb * ga * (1.0 - ca)
        + under.rgb * under.a) / out_alpha;
    return vec4(rgb, out_alpha);
}
