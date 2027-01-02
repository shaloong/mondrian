
struct StrokeUniform {
    control: vec4<u32>,
    color: vec4<f32>,
    geometry: vec4<f32>,
};

@group(0) @binding(0) var st_src: texture_2d<f32>;
@group(0) @binding(1) var<uniform> st: StrokeUniform;

struct VsOut {
    @builtin(position) position: vec4<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vertex_index: u32) -> VsOut {
    var positions = array<vec2<f32>, 4>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(1.0, -1.0),
        vec2<f32>(-1.0, 1.0),
        vec2<f32>(1.0, 1.0),
    );
    var out: VsOut;
    out.position = vec4<f32>(positions[vertex_index], 0.0, 1.0);
    return out;
}

fn st_direction(index: i32) -> vec2<f32> {
    var directions = array<vec2<f32>, 8>(
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.70710677, 0.70710677),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(-0.70710677, 0.70710677),
        vec2<f32>(-1.0, 0.0),
        vec2<f32>(-0.70710677, -0.70710677),
        vec2<f32>(0.0, -1.0),
        vec2<f32>(0.70710677, -0.70710677),
    );
    return directions[index];
}

fn st_offset(direction: vec2<f32>, step: f32) -> vec2<i32> {
    let offset = floor(direction * step + vec2<f32>(0.5, 0.5));
    return vec2<i32>(offset);
}

fn st_load(pixel: vec2<i32>) -> vec4<f32> {
    let size = vec2<i32>(textureDimensions(st_src));
    let clamped = clamp(pixel, vec2<i32>(0, 0), size - vec2<i32>(1, 1));
    return textureLoad(st_src, clamped, 0);
}

fn st_edge_distance(base: vec2<i32>, centre: f32, limit: f32) -> f32 {
    var best = limit * 4.0;
    for (var index: i32 = 0; index < 8; index = index + 1) {
        let direction = st_direction(index);
        var step = 1.0;
        var low = 0.0;
        var high = 0.0;
        var found = false;
        loop {
            let sample = st_load(base + st_offset(direction, step));
            if ((sample.a - 0.5) * (centre - 0.5) <= 0.0) {
                high = step;
                found = true;
                break;
            }
            low = step;
            if (step > limit + 1.0) {
                break;
            }
            step = step * 2.0;
        }
        if (!found) {
            continue;
        }
        for (var bisection: i32 = 0; bisection < 6; bisection = bisection + 1) {
            let middle = (low + high) * 0.5;
            let sample = st_load(base + st_offset(direction, middle));
            if ((sample.a - 0.5) * (centre - 0.5) <= 0.0) {
                high = middle;
            } else {
                low = middle;
            }
        }
        best = min(best, high);
    }
    return best;
}

@fragment
fn fs_stroke(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let base = vec2<i32>(position.xy);
    let source = st_load(base);
    let brush = max(st.geometry.x, 0.0);
    let opacity = clamp(st.color.w, 0.0, 1.0);
    if (brush <= 0.0 || opacity <= 0.0) {
        return source;
    }
    let radius = brush * 0.5;
    let distance = st_edge_distance(base, source.a, radius + 1.0);
    let hardness = clamp(st.geometry.y, 0.0, 0.95);
    let soft = max(radius * (1.0 - hardness), 0.5);
    let solid = max(radius - soft, 0.0);
    var coverage = 0.0;
    if (distance <= radius) {
        coverage = 1.0 - clamp((distance - solid) / soft, 0.0, 1.0);
    }
    let stroke_alpha = coverage * opacity;
    if (stroke_alpha <= 0.0) {
        return source;
    }
    let colour = st.color.xyz;
    if (st.control.x == 2u) {
        return vec4<f32>(colour, stroke_alpha);
    }
    if (st.control.x == 3u) {
        return vec4<f32>(source.rgb, source.a * stroke_alpha);
    }
    let source_weight = source.a * (1.0 - stroke_alpha);
    let out_alpha = stroke_alpha + source_weight;
    let premultiplied = colour * stroke_alpha + source.rgb * source_weight;
    return vec4<f32>(premultiplied / out_alpha, out_alpha);
}
