
struct FractalUniforms {
    size: vec4<f32>,
    params: vec4<f32>,
    extra0: vec4<f32>,
    extra1: vec4<f32>,
    extra2: vec4<f32>,
    extra3: vec4<f32>,
    extra4: vec4<f32>,
    extra5: vec4<f32>,
};

@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var<uniform> uniforms: FractalUniforms;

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

const FEATURE_PIXELS: f32 = 100.0;
const DEGREES_TO_RADIANS: f32 = 0.017453292;
const OCTAVE_SALT_STEP: u32 = 0x9E3779B9u;
const SEED_BASE: u32 = 0x85EBCA6Bu;
const SWIRLY_STEP_COS: f32 = 0.8660254;
const SWIRLY_STEP_SIN: f32 = 0.5;

fn fractal_hash(x: u32, y: u32, salt: u32) -> u32 {
    var hash = x * 0x9E3779B9u ^ y * 0x85EBCA6Bu ^ salt;
    hash = hash ^ (hash >> 16u);
    hash = hash * 0x7FEB352Du;
    hash = hash ^ (hash >> 15u);
    hash = hash * 0x846CA68Bu;
    return hash ^ (hash >> 16u);
}

fn fractal_sample(x: u32, y: u32, salt: u32) -> f32 {
    let bits = (fractal_hash(x, y, salt) >> 8u) & 0xFFFFu;
    return f32(bits) / 65535.0 * 2.0 - 1.0;
}

fn fractal_rotate(x: f32, y: f32, rotation_cos: f32, rotation_sin: f32) -> vec2<f32> {
    return vec2<f32>(x * rotation_cos - y * rotation_sin, x * rotation_sin + y * rotation_cos);
}

fn fractal_advance_rotation(rotation_cos: f32, rotation_sin: f32, step_cos: f32, step_sin: f32) -> vec2<f32> {
    return vec2<f32>(
        rotation_cos * step_cos - rotation_sin * step_sin,
        rotation_cos * step_sin + rotation_sin * step_cos,
    );
}

fn fractal_smooth_step(edge0: f32, edge1: f32, value: f32) -> f32 {
    let t = clamp((value - edge0) / (edge1 - edge0), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

fn fractal_terraced(value: f32) -> f32 {
    let scaled = value * 4.0;
    let floored = floor(scaled);
    let fraction = scaled - floored;
    return clamp(floored / 4.0 + fractal_smooth_step(0.0, 0.25, fraction) * 0.125, 0.0, 1.0);
}

fn fractal_soft_clamp(value: f32) -> f32 {
    let distance = value - 0.5;
    var sign_value = 1.0;
    if (distance < 0.0) {
        sign_value = -1.0;
    }
    let denominator = 1.0 - exp(-2.0);
    let saturation = 1.0 - exp(-2.0 * abs(distance));
    return 0.5 + 0.5 * sign_value * saturation / denominator;
}

// Returns the floor of `value` converted numerically (not by reinterpreting the
// float bit pattern) and the fractional part, matching the CPU `cell_of`.
fn fractal_cell(value: f32) -> vec2<f32> {
    let floored = floor(value);
    return vec2<f32>(f32(i32(floored)), value - floored);
}

fn fractal_neighbour(cell: u32, offset: i32) -> u32 {
    return bitcast<u32>(i32(cell) + offset);
}

fn fractal_interpolation_weight(noise_type: u32, fraction: f32) -> f32 {
    if (noise_type == 0u) {
        return fraction * fraction * (3.0 - 2.0 * fraction);
    }
    return fraction;
}

fn fractal_catmull_rom_weights(fraction: f32) -> vec4<f32> {
    let squared = fraction * fraction;
    let cubed = squared * fraction;
    return vec4<f32>(
        -0.5 * cubed + squared - 0.5 * fraction,
        1.5 * cubed - 2.5 * squared + 1.0,
        -1.5 * cubed + 2.0 * squared + 0.5 * fraction,
        0.5 * cubed - 0.5 * squared,
    );
}

fn fractal_sample_noise(x: f32, y: f32, noise_type: u32, salt: u32) -> f32 {
    let cell_x = fractal_cell(x);
    let cell_y = fractal_cell(y);
    let base_x = bitcast<u32>(i32(cell_x.x));
    let base_y = bitcast<u32>(i32(cell_y.x));
    if (noise_type == 2u) {
        let weights_x = fractal_catmull_rom_weights(cell_x.y);
        let weights_y = fractal_catmull_rom_weights(cell_y.y);
        var sum = 0.0;
        for (var row = 0; row < 4; row = row + 1) {
            for (var column = 0; column < 4; column = column + 1) {
                sum = sum + weights_x[column] * weights_y[row]
                    * fractal_sample(fractal_neighbour(base_x, column - 1), fractal_neighbour(base_y, row - 1), salt);
            }
        }
        return sum;
    }
    let weight_x = fractal_interpolation_weight(noise_type, cell_x.y);
    let weight_y = fractal_interpolation_weight(noise_type, cell_y.y);
    let top_left = fractal_sample(base_x, base_y, salt);
    let top_right = fractal_sample(fractal_neighbour(base_x, 1), base_y, salt);
    let bottom_left = fractal_sample(base_x, fractal_neighbour(base_y, 1), salt);
    let bottom_right = fractal_sample(fractal_neighbour(base_x, 1), fractal_neighbour(base_y, 1), salt);
    let top = top_left + (top_right - top_left) * weight_x;
    let bottom = bottom_left + (bottom_right - bottom_left) * weight_x;
    return top + (bottom - top) * weight_y;
}

fn fractal_field(position: vec2<f32>, fractal_type: u32, noise_type: u32) -> f32 {
    let complexity = u32(round(uniforms.extra1.y));
    let seed_hash = SEED_BASE ^ u32(round(uniforms.extra4.z));
    let sub_influence = uniforms.extra1.z;
    let lacunarity = uniforms.extra1.w;
    let sub_rotation = vec2<f32>(uniforms.extra2.x, uniforms.extra2.y);
    let sub_offset = vec2<f32>(uniforms.extra2.z, uniforms.extra2.w);
    let evolution_radians = uniforms.extra1.x * 360.0 * DEGREES_TO_RADIANS;
    let evolution = vec2<f32>(cos(evolution_radians), sin(evolution_radians));
    var amplitude = 1.0;
    var total = 0.0;
    var frequency = 1.0;
    var offset = vec2<f32>(0.0, 0.0);
    var rotation = vec2<f32>(1.0, 0.0);
    var field = 0.0;
    if (fractal_type == 8u) {
        field = 1.0;
    }
    for (var octave = 0u; octave < complexity; octave = octave + 1u) {
        let local = fractal_rotate(
            (position * frequency + offset).x,
            (position * frequency + offset).y,
            rotation.x,
            rotation.y,
        );
        let index = f32(octave);
        let salt = seed_hash ^ (octave * OCTAVE_SALT_STEP);
        let sample = fractal_sample_noise(
            local.x + evolution.x * 0.5 * index,
            local.y + evolution.y * 0.5 * index,
            noise_type,
            salt,
        );
        if (fractal_type == 0u || fractal_type == 5u) {
            field = field + amplitude * sample;
        } else if (fractal_type == 1u || fractal_type == 3u) {
            field = field + amplitude * abs(sample * 2.0 - 1.0);
        } else if (fractal_type == 2u) {
            field = max(field, amplitude * abs(sample * 2.0 - 1.0));
        } else if (fractal_type == 4u) {
            field = max(field, amplitude * sample);
        } else if (fractal_type == 6u) {
            field = field + amplitude * fractal_terraced(sample);
        } else if (fractal_type == 7u) {
            field = field + amplitude * (1.0 - abs(sample * 2.0 - 1.0));
        } else {
            field = field * (0.5 + 0.5 * sample);
        }
        total = total + amplitude;
        if (fractal_type == 3u) {
            amplitude = amplitude * (sub_influence * sub_influence);
        } else {
            amplitude = amplitude * sub_influence;
        }
        frequency = frequency * lacunarity;
        rotation = fractal_advance_rotation(rotation.x, rotation.y, sub_rotation.x, sub_rotation.y);
        if (fractal_type == 5u) {
            rotation = fractal_advance_rotation(rotation.x, rotation.y, SWIRLY_STEP_COS, SWIRLY_STEP_SIN);
        }
        offset = offset + sub_offset;
    }
    if (fractal_type == 8u) {
        return field;
    }
    return field / max(total, 0.000001);
}

fn fractal_grade(value: f32, overflow: u32, invert: bool, contrast_gain: f32, brightness_offset: f32) -> f32 {
    var graded = value;
    if (overflow == 0u) {
        graded = clamp(graded, 0.0, 1.0);
    } else if (overflow == 1u) {
        graded = fractal_soft_clamp(graded);
    } else {
        graded = graded - floor(graded);
    }
    if (invert) {
        graded = 1.0 - graded;
    }
    return (graded - 0.5) * contrast_gain + 0.5 + brightness_offset;
}

// Mirrors `FractalSetup::value_at` followed by its grade and composite steps: the
// field is sampled in noise space, graded, blended over the source, and the
// source alpha is always preserved. A fully transparent source pixel is returned
// untouched, exactly like the CPU path.
@fragment
fn fs_fractal_noise(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let dims = vec2<i32>(uniforms.size.xy);
    let clamped = clamp(pixel, vec2<i32>(0, 0), dims - vec2<i32>(1, 1));
    let source = textureLoad(src, clamped, 0);
    let centre_x = (uniforms.size.x - 1.0) * 0.5;
    let centre_y = (uniforms.size.y - 1.0) * 0.5;
    var x = (f32(clamped.x) - centre_x) / (FEATURE_PIXELS * uniforms.params.x);
    var y = (f32(clamped.y) - centre_y) / (FEATURE_PIXELS * uniforms.params.y);
    let centre_shift = uniforms.extra0.z / 10.0 * 0.5;
    x = x + centre_shift;
    y = y + centre_shift;
    let rotated = fractal_rotate(x, y, uniforms.params.z, uniforms.params.w);
    x = rotated.x + uniforms.extra0.x;
    y = rotated.y + uniforms.extra0.y;
    if (uniforms.extra0.w != 0.0) {
        x = x + y * 0.5;
    }
    let fractal_type = u32(round(uniforms.extra3.z));
    let noise_type = u32(round(uniforms.extra3.w));
    let flags = u32(round(uniforms.extra4.y));
    let graded = fractal_grade(
        fractal_field(vec2<f32>(x, y), fractal_type, noise_type),
        u32(round(uniforms.extra4.x)),
        (flags & 1u) != 0u,
        uniforms.extra3.x,
        uniforms.extra3.y,
    );
    if (source.a <= 0.0) {
        return source;
    }
    let blended = blend_rgb(u32(round(uniforms.extra5.x)), source.rgb, vec3<f32>(graded));
    let rgb = source.rgb + (blended - source.rgb) * uniforms.extra4.w;
    return vec4<f32>(rgb, source.a);
}
