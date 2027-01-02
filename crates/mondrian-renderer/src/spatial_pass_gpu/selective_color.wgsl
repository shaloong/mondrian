
struct SelectiveColorUniform {
    control: vec4<u32>,
    deltas: array<vec4<f32>, 9>,
};

@group(0) @binding(0) var sc_src: texture_2d<f32>;
@group(0) @binding(1) var<uniform> sc: SelectiveColorUniform;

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

fn sc_smoothstep01(value: f32) -> f32 {
    let clamped = clamp(value, 0.0, 1.0);
    return clamped * clamped * (3.0 - 2.0 * clamped);
}

fn sc_hue(rgb: vec3<f32>, max_channel: f32, chroma: f32) -> f32 {
    if (chroma <= 0.0) {
        return 0.0;
    }
    var hue: f32;
    if (max_channel == rgb.r) {
        hue = 60.0 * ((rgb.g - rgb.b) / chroma);
    } else if (max_channel == rgb.g) {
        hue = 60.0 * ((rgb.b - rgb.r) / chroma + 2.0);
    } else {
        hue = 60.0 * ((rgb.r - rgb.g) / chroma + 4.0);
    }
    if (hue < 0.0) {
        hue = hue + 360.0;
    }
    return hue;
}

fn sc_tent(hue: f32, centre: f32) -> f32 {
    var distance = hue - centre;
    distance = distance - 360.0 * round(distance / 360.0);
    return max(0.0, 1.0 - abs(distance) / 60.0);
}

fn sc_relative(value: f32, delta: f32) -> f32 {
    if (delta >= 0.0) {
        return value + delta * (1.0 - value);
    }
    return value * (1.0 + delta);
}

fn sc_load(pixel: vec2<i32>) -> vec4<f32> {
    let size = vec2<i32>(textureDimensions(sc_src));
    let clamped = clamp(pixel, vec2<i32>(0, 0), size - vec2<i32>(1, 1));
    return textureLoad(sc_src, clamped, 0);
}

@fragment
fn fs_selective_color(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let source = sc_load(vec2<i32>(position.xy));
    if (source.a <= 0.0) {
        return source;
    }
    let rgb = source.rgb;
    let max_channel = max(rgb.r, max(rgb.g, rgb.b));
    let min_channel = min(rgb.r, min(rgb.g, rgb.b));
    let chroma = max_channel - min_channel;
    let luma = 0.2126 * rgb.r + 0.7152 * rgb.g + 0.0722 * rgb.b;
    let gate = sc_smoothstep01((chroma - 0.02) / 0.08);
    let hue = sc_hue(rgb, max_channel, chroma);
    let white = sc_smoothstep01((luma - 0.5) / 0.5);
    let black = sc_smoothstep01((0.5 - luma) / 0.5);

    var weights: array<f32, 9>;
    weights[0] = gate * sc_tent(hue, 0.0);
    weights[1] = gate * sc_tent(hue, 60.0);
    weights[2] = gate * sc_tent(hue, 120.0);
    weights[3] = gate * sc_tent(hue, 180.0);
    weights[4] = gate * sc_tent(hue, 240.0);
    weights[5] = gate * sc_tent(hue, 300.0);
    weights[6] = (1.0 - gate) * white;
    weights[7] = (1.0 - gate) * (1.0 - white - black);
    weights[8] = (1.0 - gate) * black;

    var delta = vec4<f32>(0.0, 0.0, 0.0, 0.0);
    for (var index: i32 = 0; index < 9; index = index + 1) {
        delta = delta + weights[index] * sc.deltas[index];
    }

    let safe = max(max_channel, 0.000001);
    let cmyk = vec4<f32>(
        (safe - rgb.r) / safe,
        (safe - rgb.g) / safe,
        (safe - rgb.b) / safe,
        1.0 - safe,
    );
    var ink: vec4<f32>;
    if (sc.control.x == 1u) {
        ink = vec4<f32>(
            sc_relative(cmyk.x, delta.x),
            sc_relative(cmyk.y, delta.y),
            sc_relative(cmyk.z, delta.z),
            sc_relative(cmyk.w, delta.w),
        );
    } else {
        ink = cmyk + delta;
    }
    let shade = 1.0 - ink.w;
    let graded = vec3<f32>(
        clamp(shade * (1.0 - ink.x), 0.0, 1.0),
        clamp(shade * (1.0 - ink.y), 0.0, 1.0),
        clamp(shade * (1.0 - ink.z), 0.0, 1.0),
    );
    return vec4<f32>(graded, source.a);
}
