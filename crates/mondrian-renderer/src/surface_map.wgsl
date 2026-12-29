// SurfaceMapGrade::gpu_controls prepares both object-space geometry and
// lighting. Each invocation integrates four associated coverage samples.
struct Surface {
    right: vec4<f32>,
    up: vec4<f32>,
    eye: vec4<f32>,
    grid: vec4<f32>,
    light: vec4<f32>,
    color: vec4<f32>,
    material: vec4<f32>,
    reflection: vec4<f32>,
    map_x: vec4<f32>,
    map_y: vec4<f32>,
};

@group(0) @binding(0) var layer: texture_2d<f32>;
@group(0) @binding(1) var environment: texture_2d<f32>;
@group(0) @binding(2) var<uniform> s: Surface;

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let xy = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    return vec4(xy[i], 0.0, 1.0);
}

fn texel(image: texture_2d<f32>, at: vec2<i32>, size: vec2<i32>) -> vec4<f32> {
    let u = select(select(at.x, 0, at.x >= size.x), size.x - 1, at.x < 0);
    let q = textureLoad(image, vec2<i32>(u, clamp(at.y, 0, size.y - 1)), 0);
    return vec4(q.rgb * q.a, q.a);
}

fn sample_image(image: texture_2d<f32>, uv: vec2<f32>) -> vec4<f32> {
    let size = vec2<i32>(textureDimensions(image));
    let xy = vec2(fract(uv.x), clamp(uv.y, 0.0, 1.0)) * vec2<f32>(size) - 0.5;
    let base = vec2<i32>(floor(xy));
    let f = fract(xy);
    let top = mix(texel(image, base, size), texel(image, base + vec2(1, 0), size), f.x);
    let bottom = mix(texel(image, base + vec2(0, 1), size), texel(image, base + vec2(1, 1), size), f.x);
    return mix(top, bottom, f.y);
}

const INV_TAU: f32 = 0.15915494309189535;

fn direction_uv(n: vec3<f32>) -> vec2<f32> {
    let span = length(n.xz);
    var longitude = 0.0;
    if (span > 1e-7) { longitude = atan2(n.x, n.z); }
    return vec2(0.5 + longitude * INV_TAU, 0.5 - atan2(n.y, span) * (2.0 * INV_TAU));
}

fn radial(p: vec3<f32>) -> vec3<f32> {
    return select(p, vec3(p.x, 0.0, p.z), s.grid.z > 0.0);
}

fn in_height(p: vec3<f32>) -> bool {
    return s.grid.z == 0.0 || abs(p.y) <= s.grid.z;
}

fn uv_at(p: vec3<f32>) -> vec2<f32> {
    if (s.grid.z > 0.0) {
        return vec2(0.5 + atan2(p.x, p.z) * INV_TAU, 0.5 - p.y / (2.0 * s.grid.z));
    }
    return direction_uv(p);
}

fn visibility(p: vec3<f32>, light: vec3<f32>) -> f32 {
    let d = radial(light);
    let a = dot(d, d);
    if (a < 1e-12) { return 1.0; }
    let travel = -2.0 * dot(radial(p), d) / a;
    let other = p + travel * light;
    if (travel > 1e-5 && in_height(other)) {
        return 1.0 - sample_image(layer, uv_at(other)).a;
    }
    return 1.0;
}

fn reflection(direction: vec3<f32>) -> vec4<f32> {
    let world = vec3(dot(direction, s.right.xyz), dot(direction, s.up.xyz), dot(direction, s.eye.xyz));
    let uv = vec3(direction_uv(world), 1.0);
    var mapped = vec2(dot(s.map_x.xyz, uv), dot(s.map_y.xyz, uv));
    if (s.map_y.w > 0.0 && (any(mapped < vec2(0.0)) || any(mapped > vec2(1.0)))) {
        return vec4(0.0);
    }
    if (s.map_x.w > 0.0) {
        let size = vec2<f32>(textureDimensions(environment));
        mapped = (floor(mapped * size) + 0.5) / size;
    }
    return sample_image(environment, mapped);
}

fn shade(p: vec3<f32>, inside: bool) -> vec4<f32> {
    if (!in_height(p)) { return vec4(0.0); }
    let q = sample_image(layer, uv_at(p));
    if (q.a <= 0.0) { return vec4(0.0); }
    let albedo = q.rgb / q.a;
    let view = s.eye.xyz;
    let n = normalize(radial(p)) * select(1.0, -1.0, inside);
    let light = s.light.xyz;
    let incidence = max(dot(n, light), 0.0);
    var rgb = albedo * s.color.w;
    if (incidence > 0.0 && s.light.w > 0.0) {
        var lit = 1.0;
        if (inside && s.reflection.y > 0.0) {
            lit = visibility(p, light);
        }
        let halfway = view + light;
        var highlight = 0.0;
        if (dot(halfway, halfway) > 0.0) {
            highlight = pow(clamp(dot(n, normalize(halfway)), 0.0, 1.0), s.material.z);
        }
        let tint = mix(vec3(1.0), albedo, s.material.w);
        let direct = albedo * (s.material.x * incidence) + tint * (s.material.y * highlight);
        rgb += direct * s.color.xyz * (s.light.w * lit);
    }
    let facing = min(abs(dot(n, view)), 1.0);
    if (s.reflection.x > 0.0) {
        let reflected = reflection(n * (2.0 * dot(n, view)) - view);
        rgb = rgb * (1.0 - reflected.a * s.reflection.x) + reflected.rgb * s.reflection.x;
    }
    var a = q.a;
    if (s.reflection.z > 0.0) {
        a += (1.0 - facing) * q.a * (1.0 - q.a);
    }
    return vec4(rgb * a, a);
}

fn trace_surface(position: vec2<f32>) -> vec4<f32> {
    let screen = vec2(position.x * s.grid.x - s.right.w, s.up.w - position.y * s.grid.y) / s.eye.w;
    let p = s.right.xyz * screen.x + s.up.xyz * screen.y;
    let view = s.eye.xyz;
    var mid = p;
    var disc = 1.0 - dot(screen, screen);
    if (s.grid.z > 0.0) {
        let d = radial(view);
        let a = dot(d, d);
        if (a < 1e-12) { return vec4(0.0); }
        mid = p - view * (dot(radial(p), d) / a);
        disc = (1.0 - dot(radial(mid), radial(mid))) / a;
    }
    if (disc < 0.0) { return vec4(0.0); }
    let delta = view * sqrt(disc);
    var result = vec4(0.0);
    if (s.grid.w != 2.0) { result = shade(mid + delta, false); }
    if (s.grid.w != 1.0 && result.w < 1.0 && (disc > 0.0 || s.grid.w == 2.0)) {
        result += shade(mid - delta, true) * (1.0 - result.w);
    }
    return result;
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    if (s.eye.w == 0.0) { return vec4(0.0); }
    let offsets = array<vec2<f32>, 4>(
        vec2(-0.25, -0.25), vec2(0.25, -0.25), vec2(-0.25, 0.25), vec2(0.25, 0.25)
    );
    var sum = vec4(0.0);
    for (var i = 0u; i < 4u; i++) {
        sum += trace_surface(position.xy + offsets[i]);
    }
    if (sum.a <= 0.0) { return vec4(0.0); }
    return vec4(sum.rgb / sum.a, min(sum.a * 0.25, 1.0));
}
