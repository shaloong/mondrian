
struct BezierWarpUniform {
    size: vec4<f32>,
    points: array<vec4<f32>, 6>,
    control: vec4<f32>,
};

@group(0) @binding(0) var bw_src: texture_2d<f32>;
@group(0) @binding(1) var<uniform> bw: BezierWarpUniform;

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

fn bw_point(index: i32) -> vec2<f32> {
    let cell = bw.points[index / 2];
    if ((index % 2) == 0) {
        return cell.xy;
    }
    return cell.zw;
}

fn bw_cubic(p0: vec2<f32>, p1: vec2<f32>, p2: vec2<f32>, p3: vec2<f32>, t: f32) -> vec2<f32> {
    let inverse = 1.0 - t;
    let a = inverse * inverse * inverse;
    let b = 3.0 * inverse * inverse * t;
    let c = 3.0 * inverse * t * t;
    let d = t * t * t;
    return a * p0 + b * p1 + c * p2 + d * p3;
}

fn bw_derivative(
    p0: vec2<f32>,
    p1: vec2<f32>,
    p2: vec2<f32>,
    p3: vec2<f32>,
    t: f32,
) -> vec2<f32> {
    let inverse = 1.0 - t;
    let a = 3.0 * inverse * inverse;
    let b = 6.0 * inverse * t;
    let c = 3.0 * t * t;
    return a * (p1 - p0) + b * (p2 - p1) + c * (p3 - p2);
}

fn bw_top(parameter: f32) -> vec2<f32> {
    return bw_cubic(bw_point(0), bw_point(1), bw_point(2), bw_point(3), parameter);
}

fn bw_bottom(parameter: f32) -> vec2<f32> {
    return bw_cubic(bw_point(9), bw_point(8), bw_point(7), bw_point(6), parameter);
}

fn bw_left_side(parameter: f32) -> vec2<f32> {
    return bw_cubic(bw_point(0), bw_point(11), bw_point(10), bw_point(9), parameter);
}

fn bw_right_side(parameter: f32) -> vec2<f32> {
    return bw_cubic(bw_point(3), bw_point(4), bw_point(5), bw_point(6), parameter);
}

fn bw_patch(u: f32, v: f32) -> vec2<f32> {
    let top = bw_top(u);
    let bottom = bw_bottom(u);
    let left = bw_left_side(v);
    let right = bw_right_side(v);
    let top_left = bw_point(0);
    let top_right = bw_point(3);
    let bottom_right = bw_point(6);
    let bottom_left = bw_point(9);
    let across = 1.0 - u;
    let down = 1.0 - v;
    return down * top + v * bottom + across * left + u * right
        - (across * down * top_left
            + u * down * top_right
            + across * v * bottom_left
            + u * v * bottom_right);
}

fn bw_patch_du(u: f32, v: f32) -> vec2<f32> {
    let top = bw_derivative(bw_point(0), bw_point(1), bw_point(2), bw_point(3), u);
    let bottom = bw_derivative(bw_point(9), bw_point(8), bw_point(7), bw_point(6), u);
    let left = bw_left_side(v);
    let right = bw_right_side(v);
    let top_left = bw_point(0);
    let top_right = bw_point(3);
    let bottom_right = bw_point(6);
    let bottom_left = bw_point(9);
    let down = 1.0 - v;
    return down * top + v * bottom - left + right
        + (down * (top_left - top_right) + v * (bottom_left - bottom_right));
}

fn bw_patch_dv(u: f32, v: f32) -> vec2<f32> {
    let top = bw_top(u);
    let bottom = bw_bottom(u);
    let left = bw_derivative(bw_point(0), bw_point(11), bw_point(10), bw_point(9), v);
    let right = bw_derivative(bw_point(3), bw_point(4), bw_point(5), bw_point(6), v);
    let top_left = bw_point(0);
    let top_right = bw_point(3);
    let bottom_right = bw_point(6);
    let bottom_left = bw_point(9);
    let across = 1.0 - u;
    return across * left + u * right - top + bottom
        + (across * (top_left - bottom_left) + u * (top_right - bottom_right));
}

fn bw_solve(goal: vec2<f32>, steps: u32) -> vec2<f32> {
    var parameters = goal;
    for (var iteration: u32 = 0u; iteration < steps; iteration = iteration + 1u) {
        let mapped = bw_patch(parameters.x, parameters.y);
        let residual = mapped - goal;
        let du = bw_patch_du(parameters.x, parameters.y);
        let dv = bw_patch_dv(parameters.x, parameters.y);
        let determinant = du.x * dv.y - dv.x * du.y;
        if (!(determinant > 0.0)) {
            return vec2<f32>(-1.0, -1.0);
        }
        let step_u = (-residual.x * dv.y + residual.y * dv.x) / determinant;
        let step_v = (-residual.y * du.x + residual.x * du.y) / determinant;
        parameters = parameters + vec2<f32>(step_u, step_v);
        if (!(parameters.x == parameters.x) || !(parameters.y == parameters.y)) {
            return vec2<f32>(-1.0, -1.0);
        }
        if (abs(parameters.x) > 4.0 || abs(parameters.y) > 4.0) {
            return vec2<f32>(-1.0, -1.0);
        }
    }
    return clamp(parameters, vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 1.0));
}

fn bw_load(pixel: vec2<i32>) -> vec4<f32> {
    let limit = vec2<i32>(textureDimensions(bw_src)) - vec2<i32>(1, 1);
    return textureLoad(bw_src, clamp(pixel, vec2<i32>(0, 0), limit), 0);
}

fn bw_premultiply(sample: vec4<f32>) -> vec4<f32> {
    let alpha = clamp(sample.a, 0.0, 1.0);
    return vec4<f32>(sample.rgb * alpha, alpha);
}

fn bw_unpremultiply(sample: vec4<f32>) -> vec4<f32> {
    let alpha = clamp(sample.a, 0.0, 1.0);
    if (alpha <= 0.0) {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(sample.rgb / alpha, alpha);
}

fn bw_sample(x: f32, y: f32) -> vec4<f32> {
    let limit = vec2<i32>(textureDimensions(bw_src)) - vec2<i32>(1, 1);
    let limit_f = vec2<f32>(f32(limit.x), f32(limit.y));
    let p = clamp(vec2<f32>(x, y), vec2<f32>(0.0, 0.0), limit_f);
    let base = floor(p);
    let fraction = p - base;
    let x0 = i32(base.x);
    let y0 = i32(base.y);
    let x1 = min(x0 + 1, limit.x);
    let y1 = min(y0 + 1, limit.y);
    let top_left = bw_premultiply(textureLoad(bw_src, vec2<i32>(x0, y0), 0));
    let top_right = bw_premultiply(textureLoad(bw_src, vec2<i32>(x1, y0), 0));
    let bottom_left = bw_premultiply(textureLoad(bw_src, vec2<i32>(x0, y1), 0));
    let bottom_right = bw_premultiply(textureLoad(bw_src, vec2<i32>(x1, y1), 0));
    let top = top_left + (top_right - top_left) * fraction.x;
    let bottom = bottom_left + (bottom_right - bottom_left) * fraction.x;
    return top + (bottom - top) * fraction.y;
}

@fragment
fn fs_bezier_warp(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let source = bw_load(pixel);
    let frame = bw.size.xy;
    let goal = vec2<f32>(f32(pixel.x) / frame.x, f32(pixel.y) / frame.y);
    let steps = min(u32(bw.control.x), 13u);
    let parameters = bw_solve(goal, steps);
    if (!(parameters.x >= 0.0) || !(parameters.y >= 0.0)) {
        return source;
    }
    let sample = bw_sample(parameters.x * frame.x, parameters.y * frame.y);
    return bw_unpremultiply(sample);
}
