
struct Uniforms {
    size: vec4<f32>,
    params: vec4<f32>,
    extra: vec4<f32>,
    aces: vec4<f32>,
    extra1: vec4<f32>,
};

@group(0) @binding(0) var original_texture: texture_2d<f32>;
@group(0) @binding(1) var auxiliary_texture: texture_2d<f32>;
@group(0) @binding(2) var<uniform> uniforms: Uniforms;

struct VsOut {
    @builtin(position) position: vec4<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vertex_index: u32) -> VsOut {
    var positions = array<vec2<f32>, 4>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 1.0, -1.0),
        vec2<f32>(-1.0,  1.0),
        vec2<f32>( 1.0,  1.0),
    );
    var out: VsOut;
    out.position = vec4<f32>(positions[vertex_index], 0.0, 1.0);
    return out;
}

fn frame_dims() -> vec2<i32> {
    return vec2<i32>(uniforms.size.xy);
}

fn periodic_texel(p: vec2<i32>, dims: vec2<i32>) -> vec2<i32> {
    return (p % dims + dims) % dims;
}

fn auxiliary_texel(
    p: vec2<i32>, dims: vec2<i32>, transparent: bool, associated: bool, wrap: bool,
) -> vec4<f32> {
    if (wrap) {
        let pixel = textureLoad(auxiliary_texture, periodic_texel(p, dims), 0);
        return premultiply(pixel);
    }
    if (transparent && (any(p < vec2<i32>(0)) || any(p >= dims))) {
        return vec4<f32>(0.0);
    }
    let pixel = textureLoad(auxiliary_texture, clamp(p, vec2<i32>(0), dims - vec2<i32>(1)), 0);
    if (associated) { return premultiply(pixel); }
    return pixel;
}

fn auxiliary_weights(weight: vec2<f32>) -> vec4<f32> {
    return vec4<f32>(
        (1.0 - weight.x) * (1.0 - weight.y),
        weight.x * (1.0 - weight.y),
        (1.0 - weight.x) * weight.y,
        weight.x * weight.y,
    );
}

fn sample_auxiliary(primary_uv: vec2<f32>, associated: bool, wrap: bool) -> vec4<f32> {
    let dims = vec2<i32>(textureDimensions(auxiliary_texture));
    let extent = vec2<f32>(dims);
    let transparent = uniforms.size.z != 0.0;
    var uv = primary_uv;
    if (uniforms.size.w != 0.0) {
        uv = vec2<f32>(
            uniforms.aces.x * uv.x + uniforms.aces.y * uv.y + uniforms.aces.z,
            uniforms.extra1.x * uv.x + uniforms.extra1.y * uv.y + uniforms.extra1.z,
        );
    }
    if (any(uv != uv) || any(abs(uv) > vec2<f32>(bitcast<f32>(AUX_FINITE_MAX_BITS)))) {
        return vec4<f32>(0.0);
    }
    if (wrap) {
        uv = fract(uv);
    } else if (transparent) {
        let border = vec2<f32>(AUX_PIXEL_CENTRE) / extent;
        if (any(uv < -border) || any(uv > vec2<f32>(1.0) + border)) {
            return vec4<f32>(0.0);
        }
    } else {
        uv = clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0));
    }
    let texel = uv * extent;
    if (uniforms.params.w == 0.0) {
        return auxiliary_texel(vec2<i32>(floor(texel)), dims, transparent, associated, wrap);
    }
    let position = texel - vec2<f32>(AUX_PIXEL_CENTRE);
    let origin = floor(position);
    let weights = auxiliary_weights(position - origin);
    var result = vec4<f32>(0.0);
    for (var tap = 0u; tap < 4u; tap += 1u) {
        if (weights[tap] != 0.0) {
            result += weights[tap] * auxiliary_texel(
                vec2<i32>(origin) + AUX_BILINEAR_TAPS[tap], dims, transparent, associated, wrap,
            );
        }
    }
    return result;
}

fn fill_matte_axis(inset: f32, feather: f32) -> f32 {
    if (feather <= 0.0) {
        return 1.0;
    }
    return clamp(inset / feather, 0.0, 1.0);
}

@fragment
fn fs_fill_matte(input: VsOut) -> @location(0) vec4<f32> {
    let index = floor(input.position.xy);
    let centre = index + vec2<f32>(AUX_PIXEL_CENTRE);
    let extent = uniforms.size.xy;
    let inset = min(centre, extent - centre);
    let mask = clamp(sample_auxiliary(centre / extent, false, false).a, 0.0, 1.0);
    var coverage = mask * (fill_matte_axis(inset.x, uniforms.params.x)
        * fill_matte_axis(inset.y, uniforms.params.y));
    if (uniforms.params.z != 0.0) {
        coverage = 1.0 - coverage;
    }
    let fill_alpha = clamp(coverage * uniforms.extra.w, 0.0, 1.0);
    let base = textureLoad(original_texture, vec2<i32>(index), 0);
    if (fill_alpha <= 0.0) {
        return base;
    }
    let base_alpha = clamp(base.a, 0.0, 1.0);
    if (base_alpha <= 0.0) {
        return vec4<f32>(uniforms.extra.xyz, fill_alpha);
    }
    let keep = 1.0 - fill_alpha;
    let alpha = fill_alpha + base_alpha * keep;
    let color = (uniforms.extra.xyz * fill_alpha + base.rgb * base_alpha * keep) / alpha;
    return vec4<f32>(color, alpha);
}

@fragment
fn fs_channel_combiner_layer(input: VsOut) -> @location(0) vec4<f32> {
    let index = floor(input.position.xy);
    let centre = index + vec2<f32>(AUX_PIXEL_CENTRE);
    let primary = textureLoad(original_texture, vec2<i32>(index), 0);
    let combined = channel_combiner_apply(
        primary, sample_auxiliary(centre / uniforms.size.xy, false, false),
        u32(uniforms.params.x), u32(uniforms.params.y), uniforms.extra,
    );
    return vec4<f32>(combined.rgb, clamp(combined.a, 0.0, 1.0));
}

fn set_matte_channel(pixel: vec4<f32>, channel: u32) -> f32 {
    if (channel < 4u) { return pixel[channel]; }
    if (channel == 4u) { return dot(pixel.rgb, vec3<f32>(0.299, 0.587, 0.114)); }
    if (channel >= 9u) { return 0.0; }
    if (channel == 8u) { return 1.0; }
    let high = max(max(pixel.r, pixel.g), pixel.b);
    let low = min(min(pixel.r, pixel.g), pixel.b);
    let chroma = high - low;
    let sum = high + low;
    if (channel == 5u) {
        if (chroma <= 0.0) { return 0.0; }
        if (chroma > bitcast<f32>(AUX_FINITE_MAX_BITS)) {
            let scale = max(abs(high), abs(low));
            return invert_hue_of(pixel.rgb / scale, high / scale, high / scale - low / scale);
        }
        return invert_hue_of(pixel.rgb, high, chroma);
    }
    if (channel == 6u) { return sum * 0.5; }
    if (sum <= 0.0 || sum >= 2.0) { return 0.0; }
    return chroma * (1.0 - abs(1.0 - sum));
}

@fragment
fn fs_set_matte(input: VsOut) -> @location(0) vec4<f32> {
    let index = vec2<i32>(floor(input.position.xy));
    let output_matte = uniforms.extra.w != 0.0;
    var primary = vec4<f32>(0.0);
    if (!output_matte) {
        primary = textureLoad(original_texture, index, 0);
    }
    let associated = uniforms.extra.y != 0.0;
    var matte: vec4<f32>;
    if (uniforms.extra.z != 0.0) {
        matte = primary;
        if (associated) { matte = premultiply(matte); }
    } else if (uniforms.extra.x != 0.0) {
        let centre = vec2<f32>(index) + vec2<f32>(AUX_PIXEL_CENTRE);
        matte = sample_auxiliary(centre / uniforms.size.xy, true, false);
        if (!associated) { matte = unpremultiply(matte); }
    } else {
        let dims = vec2<i32>(textureDimensions(auxiliary_texture));
        let offset = vec2<i32>(ceil(vec2<f32>(frame_dims() - dims) * 0.5));
        matte = auxiliary_texel(index - offset, dims, true, associated, false);
    }
    var coverage = clamp(set_matte_channel(matte, u32(uniforms.params.x)), 0.0, 1.0);
    if (uniforms.params.y != 0.0) { coverage = 1.0 - coverage; }
    if (output_matte) { return vec4<f32>(0.0, 0.0, 0.0, coverage); }
    if (uniforms.params.z != 0.0) { coverage *= clamp(primary.a, 0.0, 1.0); }
    return vec4<f32>(primary.rgb, coverage);
}

// The auxiliary texture is read through its own binding, so the clamped load
// has to take the texture as an argument instead of closing over `src`.
fn load_clamped_from(texture: texture_2d<f32>, p: vec2<i32>) -> vec4<f32> {
    let limit = frame_dims() - vec2<i32>(1);
    return textureLoad(texture, clamp(p, vec2<i32>(0), limit), 0);
}

fn premultiply(sample: vec4<f32>) -> vec4<f32> {
    let alpha = clamp(sample.a, 0.0, 1.0);
    return vec4<f32>(sample.rgb * alpha, alpha);
}

fn unpremultiply(sample: vec4<f32>) -> vec4<f32> {
    let alpha = clamp(sample.a, 0.0, 1.0);
    if (alpha <= 0.0) {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(sample.rgb / alpha, alpha);
}

// Blend two instants of the same value. The CPU reference is
// `mix_straight_rgba`: the weight and both coverages are clamped, colour
// moves through premultiplied coverage, and only an exactly-zero result
// canonicalizes the hidden RGB.
@fragment
fn fs_temporal_blend(input: VsOut) -> @location(0) vec4<f32> {
    let index = vec2<i32>(floor(input.position.xy));
    let left = textureLoad(original_texture, index, 0);
    let right = textureLoad(auxiliary_texture, index, 0);
    let weight = clamp(uniforms.params.x, 0.0, 1.0);
    let left_alpha = clamp(left.a, 0.0, 1.0);
    let right_alpha = clamp(right.a, 0.0, 1.0);
    let alpha = left_alpha * (1.0 - weight) + right_alpha * weight;
    if (alpha <= 0.0) {
        return vec4<f32>(0.0);
    }
    let colour = (left.rgb * left_alpha * (1.0 - weight)
        + right.rgb * right_alpha * weight) / alpha;
    return vec4<f32>(colour, alpha);
}

// The CPU hash is wrapping `u32` arithmetic, so the shader mirrors it bit for
// bit: same salts, same shifts, same multipliers.
fn deband_hash(x: u32, y: u32, salt: u32) -> u32 {
    var hash = (x * 0x9E3779B9u) ^ (y * 0x85EBCA6Bu) ^ salt;
    hash = hash ^ (hash >> 16u);
    hash = hash * 0x7FEB352Du;
    hash = hash ^ (hash >> 15u);
    hash = hash * 0x846CA68Bu;
    return hash ^ (hash >> 16u);
}

fn deband_unit_noise(x: u32, y: u32, salt: u32) -> f32 {
    return f32(deband_hash(x, y, salt) >> 8u) / 16777216.0;
}

fn deband_luma(colour: vec3<f32>) -> f32 {
    return dot(colour, vec3<f32>(0.2126, 0.7152, 0.0722));
}

@fragment
fn fs_deband(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let original = premultiply(load_clamped_from(original_texture, pixel));
    let blurred = load_clamped_from(auxiliary_texture, pixel);
    let threshold = uniforms.params.x;
    let amplitude = uniforms.params.z;
    let difference = abs(deband_luma(original.rgb) - deband_luma(blurred.rgb));
    var weight = 1.0;
    if (threshold > 0.0) {
        weight = clamp(1.0 - difference / threshold, 0.0, 1.0);
    }
    var mixed = mix(original, blurred, weight);
    // Coverage is never a colour: the merge keeps the original alpha, so a
    // transparent pixel cannot pick up the blurred coverage.
    mixed = vec4<f32>(mixed.rgb, original.a);
    if (weight > 0.0 && mixed.a > 0.0) {
        let dither = amplitude
            * (deband_unit_noise(u32(pixel.x), u32(pixel.y), 0x9E3779B9u)
                - deband_unit_noise(u32(pixel.x), u32(pixel.y), 0x85EBCA6Bu));
        mixed = vec4<f32>(mixed.rgb + vec3<f32>(dither), mixed.a);
    }
    return unpremultiply(mixed);
}

@fragment
fn fs_unsharp_mask(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let original = load_clamped_from(original_texture, pixel);
    let gain = uniforms.params.x;
    if (gain == 0.0 || original.a <= 0.0) {
        return original;
    }
    let blurred = unpremultiply(load_clamped_from(auxiliary_texture, pixel));
    let difference = original.rgb - blurred.rgb;
    let sharpened = original.rgb + difference * gain;
    let rgb = select(original.rgb, sharpened, abs(difference) > vec3<f32>(uniforms.params.y));
    return vec4<f32>(rgb, original.a);
}

// Cartoon luma ignores hidden colour on fully transparent samples, exactly
// like the CPU `luma` helper.
fn cartoon_luma(sample: vec4<f32>) -> f32 {
    if (clamp(sample.a, 0.0, 1.0) <= 0.0) {
        return 0.0;
    }
    return dot(sample.rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
}

// The cartoon combine pass. Binding 0 is the original frame and binding 1 the
// vertical tent plane. `params` is `[radius, steps, smoothness, detail
// threshold]`, `extra` is `[edge threshold, edge reach, edge softness, edge
// opacity]` and `aces` is `[render tag, edge gain, edge black level, edge
// contrast]`.
@fragment
fn fs_cartoon(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let source = load_clamped_from(original_texture, pixel);
    let alpha = clamp(source.a, 0.0, 1.0);
    if (alpha <= 0.0) {
        return vec4<f32>(0.0);
    }
    let base = load_clamped_from(auxiliary_texture, pixel);
    let steps = uniforms.params.y;
    let smoothness = uniforms.params.z;
    let detail_threshold = uniforms.params.w;
    // Detail is the luma distance between the original frame and the blurred
    // plane; `keep` pulls the unquantised original back where it is high.
    let detail = abs(cartoon_luma(source) - cartoon_luma(base));
    let keep = smoothstep(detail_threshold, detail_threshold + 0.001, detail);
    let clamped_base = clamp(base.rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    let snapped = clamp(
        floor(clamped_base * steps + vec3<f32>(0.5)) / steps,
        vec3<f32>(0.0),
        vec3<f32>(1.0),
    );
    let quantised = base.rgb + (snapped - base.rgb) * smoothness;
    let fill = quantised + (source.rgb - quantised) * keep;

    let render_tag = i32(round(uniforms.aces.x));
    var result = fill;
    if (render_tag == 2) {
        result = source.rgb;
    }
    if (render_tag >= 2) {
        // A cross gradient on the blurred plane, sampled `extra.y` pixels away
        // and clamped to the frame edge.
        let reach = i32(round(uniforms.extra.y));
        let left = cartoon_luma(load_clamped_from(auxiliary_texture, pixel + vec2<i32>(-reach, 0)));
        let right = cartoon_luma(load_clamped_from(auxiliary_texture, pixel + vec2<i32>(reach, 0)));
        let above = cartoon_luma(load_clamped_from(auxiliary_texture, pixel + vec2<i32>(0, -reach)));
        let below = cartoon_luma(load_clamped_from(auxiliary_texture, pixel + vec2<i32>(0, reach)));
        let gradient = abs(right - left) + abs(below - above);
        let enhance = max(1.0 + uniforms.aces.y, 0.0);
        let low = uniforms.extra.x * (1.0 - uniforms.extra.z);
        let high = uniforms.extra.x * (1.0 + uniforms.extra.z) + 0.0001;
        let mask = smoothstep(low, high, gradient * enhance);
        let darken = clamp(
            clamp(mask * uniforms.aces.w, 0.0, 1.0) * uniforms.extra.w + uniforms.aces.z,
            0.0,
            1.0,
        );
        result = result * (1.0 - darken);
    }
    return vec4<f32>(result, alpha);
}

// The film look combine pass. Binding 0 is the original frame, binding 1 the
// vertical bloom plane whose `.w` is the accumulated highlight energy and
// `.rgb` the energy-weighted colour. `params` is `[strength, contrast, fade,
// saturation]`, `extra` is `[glow gain, halation gain, radius, grain seed]`,
// `aces` is `[shadow r, shadow g, shadow b, grain amplitude]` and `extra1` is
// `[highlight r, highlight g, highlight b, 0]`.
//
// The grain seed travels as an exact u32 split across `size.z` and `size.w`:
// the `extra.w` cell carries the documented `u32` seed cast to f32, but a u32
// near 4e9 cannot round-trip through f32, so the exact seed is split there too.
fn film_look_luma(colour: vec3<f32>) -> f32 {
    return dot(colour, vec3<f32>(0.2126, 0.7152, 0.0722));
}

fn film_look_noise(seed: u32, x: u32, y: u32) -> f32 {
    var hash = seed ^ (x * 0x9E3779B1u) ^ (y * 0x85EBCA6Bu);
    hash = hash ^ (hash >> 16u);
    hash = hash * 0x7FEB352Du;
    hash = hash ^ (hash >> 15u);
    hash = hash * 0x846CA68Bu;
    hash = hash ^ (hash >> 16u);
    return f32(hash) / f32(0xFFFFFFFFu) * 2.0 - 1.0;
}

@fragment
fn fs_film_look(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let source_pixel = load_clamped_from(original_texture, pixel);
    let strength = uniforms.params.x;
    if (strength <= 0.0) {
        return source_pixel;
    }
    let alpha = clamp(source_pixel.a, 0.0, 1.0);
    if (alpha <= 0.0) {
        return vec4<f32>(0.0);
    }
    let source = source_pixel.rgb / alpha;
    let source_luma = film_look_luma(source);
    let tone = smoothstep(0.15, 0.85, source_luma);
    let shadow = uniforms.aces.rgb;
    let highlight = uniforms.extra1.rgb;
    let gain = shadow + (highlight - shadow) * tone;
    var graded = source * gain;
    graded = vec3<f32>(source_luma) + (graded - vec3<f32>(source_luma)) * uniforms.params.w;
    let contrast = clamp(uniforms.params.y, -0.95, 2.0);
    graded = (graded - vec3<f32>(0.18)) * (1.0 + contrast) + vec3<f32>(0.18);
    let lift = uniforms.params.z * 0.35;
    graded = graded * (1.0 - lift) + vec3<f32>(0.12 * lift);

    let grain_amount = uniforms.aces.w;
    if (grain_amount > 0.0) {
        let seed = u32(uniforms.size.z) | (u32(uniforms.size.w) << 16u);
        let noise = film_look_noise(seed, u32(pixel.x), u32(pixel.y));
        let falloff = 1.0 - 0.6 * clamp(source_luma, 0.0, 1.0);
        graded += vec3<f32>(noise * grain_amount * falloff);
    }

    let bloom = load_clamped_from(auxiliary_texture, pixel);
    let bloom_amount = bloom.w;
    if (bloom_amount > 0.0) {
        let bloom_rgb = bloom.rgb / max(bloom_amount, 1e-4);
        if (uniforms.extra.x > 0.0) {
            graded += bloom_rgb * uniforms.extra.x * bloom_amount;
        }
        if (uniforms.extra.y > 0.0) {
            graded += vec3<f32>(1.0, 0.32, 0.26) * uniforms.extra.y * bloom_amount;
        }
    }

    // The CPU kernel mixes first and clamps the mixed colour to zero after,
    // so the clamp here is on the mix rather than on the graded colour.
    let mixed = source + (graded - source) * strength;
    let out = max(mixed, vec3<f32>(0.0));
    return vec4<f32>(out * alpha, alpha);
}

// The blend helpers below mirror the compositor's WGSL helpers in
// `crates/mondrian-renderer/src/gpu_compositor.rs` and the CPU
// `blend_mode_rgb` they were written against; they must stay in sync.
fn blend_lum(color: vec3<f32>) -> f32 {
    return dot(color, vec3<f32>(0.299, 0.587, 0.114));
}

fn clip_blend_color(color: vec3<f32>) -> vec3<f32> {
    let luminance = blend_lum(color);
    let minimum = min(color.r, min(color.g, color.b));
    let maximum = max(color.r, max(color.g, color.b));
    if (minimum < 0.0) {
        let span = luminance - minimum;
        if (span <= 0.0) { return vec3<f32>(clamp(luminance, 0.0, 1.0)); }
        return vec3<f32>(luminance) + (color - vec3<f32>(luminance)) * (luminance / span);
    }
    if (maximum > 1.0) {
        let span = maximum - luminance;
        if (span <= 0.0) { return vec3<f32>(clamp(luminance, 0.0, 1.0)); }
        return vec3<f32>(luminance) + (color - vec3<f32>(luminance)) * ((1.0 - luminance) / span);
    }
    return color;
}

fn set_blend_lum(color: vec3<f32>, target_lum: f32) -> vec3<f32> {
    if (color.r == color.g && color.g == color.b) {
        return vec3<f32>(clamp(target_lum, 0.0, 1.0));
    }
    return clip_blend_color(color + vec3<f32>(target_lum - blend_lum(color)));
}

fn blend_sat(color: vec3<f32>) -> f32 {
    return max(color.r, max(color.g, color.b)) - min(color.r, min(color.g, color.b));
}

fn set_blend_sat(color: vec3<f32>, target_sat: f32) -> vec3<f32> {
    var result = vec3<f32>(0.0);
    let minimum = min(color.r, min(color.g, color.b));
    let maximum = max(color.r, max(color.g, color.b));
    if (maximum <= minimum) {
        return result;
    }
    let scale = target_sat / (maximum - minimum);
    if (color.r <= color.g && color.r <= color.b) {
        if (color.g <= color.b) {
            result = vec3<f32>(0.0, (color.g - minimum) * scale, target_sat);
        } else {
            result = vec3<f32>(0.0, target_sat, (color.b - minimum) * scale);
        }
    } else if (color.g <= color.r && color.g <= color.b) {
        if (color.r <= color.b) {
            result = vec3<f32>((color.r - minimum) * scale, 0.0, target_sat);
        } else {
            result = vec3<f32>(target_sat, 0.0, (color.b - minimum) * scale);
        }
    } else if (color.r <= color.g) {
        result = vec3<f32>((color.r - minimum) * scale, target_sat, 0.0);
    } else {
        result = vec3<f32>(target_sat, (color.g - minimum) * scale, 0.0);
    }
    return result;
}

fn blend_channel(mode: u32, base: f32, blend: f32) -> f32 {
    if (mode == 2u) { return base * blend; }
    if (mode == 3u) { return 1.0 - (1.0 - base) * (1.0 - blend); }
    if (mode == 4u) {
        return select(1.0 - 2.0 * (1.0 - base) * (1.0 - blend), 2.0 * base * blend, base <= 0.5);
    }
    if (mode == 5u) { return min(base, blend); }
    if (mode == 6u) { return max(base, blend); }
    if (mode == 7u) {
        if (blend >= 0.999) { return 1.0; }
        return clamp(base / (1.0 - blend), 0.0, 1.0);
    }
    if (mode == 8u) {
        if (blend <= 0.001) { return 0.0; }
        return clamp(1.0 - (1.0 - base) / blend, 0.0, 1.0);
    }
    if (mode == 9u) {
        return select(1.0 - 2.0 * (1.0 - base) * (1.0 - blend), 2.0 * base * blend, blend <= 0.5);
    }
    if (mode == 10u) {
        if (blend <= 0.5) { return base - (1.0 - 2.0 * blend) * base * (1.0 - base); }
        var curved = ((16.0 * base - 12.0) * base + 4.0) * base;
        if (base > 0.25) { curved = sqrt(base); }
        return base + (2.0 * blend - 1.0) * (curved - base);
    }
    if (mode == 11u) { return abs(base - blend); }
    if (mode == 12u) { return base + blend - 2.0 * base * blend; }
    if (mode == 13u) { return clamp(base - blend, 0.0, 1.0); }
    if (mode == 16u) { return clamp(base + blend - 1.0, 0.0, 1.0); }
    if (mode == 17u) { return clamp(base + blend, 0.0, 1.0); }
    if (mode == 18u) {
        if (blend <= 0.5) {
            if (blend <= 0.001) { return 0.0; }
            return clamp(1.0 - (1.0 - base) / (2.0 * blend), 0.0, 1.0);
        }
        if (blend >= 0.999) { return 1.0; }
        return clamp(base / (2.0 * (1.0 - blend)), 0.0, 1.0);
    }
    if (mode == 19u) { return clamp(base + 2.0 * blend - 1.0, 0.0, 1.0); }
    if (mode == 20u) { return select(max(base, 2.0 * (blend - 0.5)), min(base, 2.0 * blend), blend <= 0.5); }
    if (mode == 21u) { return select(1.0, 0.0, base + blend < 1.0); }
    if (mode == 22u) {
        if (blend <= 0.001) { return 1.0; }
        return clamp(base / blend, 0.0, 1.0);
    }
    return blend;
}

fn blend_rgb(mode: u32, base: vec3<f32>, blend: vec3<f32>) -> vec3<f32> {
    if (mode == 14u) { return select(base, blend, blend_lum(blend) < blend_lum(base)); }
    if (mode == 15u) { return select(base, blend, blend_lum(blend) > blend_lum(base)); }
    if (mode == 23u) { return set_blend_lum(set_blend_sat(blend, blend_sat(base)), blend_lum(base)); }
    if (mode == 24u) { return set_blend_lum(set_blend_sat(base, blend_sat(blend)), blend_lum(base)); }
    if (mode == 25u) { return set_blend_lum(blend, blend_lum(base)); }
    if (mode == 26u) { return set_blend_lum(base, blend_lum(blend)); }
    return vec3<f32>(
        blend_channel(mode, base.r, blend.r),
        blend_channel(mode, base.g, blend.g),
        blend_channel(mode, base.b, blend.b),
    );
}

// Alpha glow gives the edge its own coverage so it is visible outside the source.
fn composite_alpha_glow(
    source: vec4<f32>,
    glow: vec4<f32>,
    intensity: f32,
    mode: u32,
    composite: u32,
) -> vec4<f32> {
    let source_alpha = clamp(source.a, 0.0, 1.0);
    let threshold = clamp(uniforms.extra.y, 0.0, 1.0);
    var center_mask = 0.0;
    if (threshold < 1.0) {
        center_mask = clamp((source_alpha - threshold) / (1.0 - threshold), 0.0, 1.0);
    }
    let edge = abs(glow.a - center_mask);
    if (edge <= 1.0e-6 || intensity == 0.0) {
        return select(source, vec4<f32>(0.0), composite == 2u);
    }
    let glow_alpha = min(edge, 1.0) * min(intensity, 1.0);
    let glow_rgb = glow.rgb * max(intensity, 1.0);
    if (composite == 2u || source_alpha == 0.0) {
        return vec4<f32>(glow_rgb, glow_alpha);
    }
    let behind = composite == 1u;
    let base = select(source.rgb, glow_rgb, behind);
    let front = select(glow_rgb, source.rgb, behind);
    let base_alpha = select(source_alpha, glow_alpha, behind);
    let front_alpha = select(glow_alpha, source_alpha, behind);
    let base_only = base_alpha * (1.0 - front_alpha);
    let front_only = front_alpha * (1.0 - base_alpha);
    let overlap = base_alpha * front_alpha;
    let alpha = front_alpha + base_only;
    let rgb = (base * base_only + front * front_only + blend_rgb(mode, base, front) * overlap)
        / alpha;
    return vec4<f32>(rgb, alpha);
}

// The colour modes preserve source coverage and blend the weighted radiance.
@fragment
fn fs_glow_composite(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let source = load_clamped_from(original_texture, pixel);
    let glow = load_clamped_from(auxiliary_texture, pixel);
    let intensity = uniforms.params.x;
    let mode = u32(round(uniforms.params.y));
    let composite = u32(round(uniforms.params.z));
    if (uniforms.extra.x == 1.0) {
        return composite_alpha_glow(source, glow, intensity, mode, composite);
    }
    if (source.a <= 0.0) {
        return source;
    }
    let contribution = glow.rgb * glow.a * intensity;
    var blended = contribution;
    if (composite == 0u) {
        blended = blend_rgb(mode, source.rgb, contribution);
    } else if (composite == 1u) {
        blended = blend_rgb(mode, contribution, source.rgb);
    }
    return vec4<f32>(blended, source.a);
}

// The keylight composite applies the matte to the original source. Every branch
// mirrors `KeylightGrade::composite`: a pixel without coverage is returned
// untouched, and the despill strips the key channel of the output colour.
@fragment
fn fs_keylight_composite(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let source = load_clamped_from(original_texture, pixel);
    let matte = load_clamped_from(auxiliary_texture, pixel).x;
    if (source.a <= 0.0) {
        return source;
    }
    let display = u32(round(uniforms.params.x));
    let despill = uniforms.params.y;
    let key_channel = u32(round(uniforms.params.z));
    if (display == 1u) {
        return vec4<f32>(matte, matte, matte, 1.0);
    }
    if (display == 3u) {
        return vec4<f32>(source.rgb, 1.0 - matte);
    }
    var other_a = 1u;
    var other_b = 2u;
    if (key_channel == 1u) {
        other_a = 0u;
        other_b = 2u;
    } else if (key_channel == 2u) {
        other_a = 0u;
        other_b = 1u;
    }
    let bias = uniforms.extra.x;
    let balance = uniforms.extra1.x;
    let reference = balance * source.rgb[other_a]
        + (1.0 - balance) * source.rgb[other_b]
        + bias;
    let stripped = max(
        source.rgb[key_channel]
            - despill * max(0.0, source.rgb[key_channel] - (reference - bias)),
        0.0,
    );
    var colour = source.rgb;
    colour[key_channel] = stripped;
    var alpha = source.a;
    if (display == 0u) {
        alpha = source.a * matte;
    } else {
        alpha = 1.0;
    }
    return vec4<f32>(colour, alpha);
}

// The choker composite keeps the source colour verbatim and swaps in the alpha
// the morphology passes produced. The matte plane replicates the coverage into
// every channel, so `.x` is the alpha and there is no view map or contrast: a
// fully transparent source pixel still receives the dilated coverage.
@fragment
fn fs_choker_composite(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let source = load_clamped_from(original_texture, pixel);
    let matte = load_clamped_from(auxiliary_texture, pixel).x;
    return vec4<f32>(source.rgb, matte);
}

// The key cleaner composite finishes the separable chain over the eroded matte:
// `params` carries `[blur_pixels, contrast, strength, 0]`. The vertical half of
// the box average runs here so the eroded plane only has to be written once, and
// the re-steepened matte is blended back against the source alpha by strength.
// The source colour is returned verbatim, because the effect never reads it.
//
// Every expression mirrors `key_cleaner.rs`: the sum runs from `-blur` to
// `+blur` with the same divisor, and the curve is the same clamp-then-smoothstep
// so a zero-strength frame is bit-identical to the input.
@fragment
fn fs_key_cleaner_composite(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let source = load_clamped_from(original_texture, pixel);
    let blur_pixels = i32(uniforms.params.x);
    let contrast = uniforms.params.y;
    let strength = uniforms.params.z;
    var sum = 0.0;
    for (var offset = -blur_pixels; offset <= blur_pixels; offset = offset + 1) {
        let sample_at = pixel + vec2<i32>(0, offset);
        sum = sum + load_clamped_from(auxiliary_texture, sample_at).x;
    }
    let divisor = f32(2 * blur_pixels + 1);
    let softened = sum / divisor;
    let t = clamp((softened - 0.25) / 0.5, 0.0, 1.0);
    let sharpened = t * t * (3.0 - 2.0 * t);
    let contrasted = softened * (1.0 - contrast) + sharpened * contrast;
    let alpha = mix(source.a, contrasted, strength);
    return vec4<f32>(source.rgb, alpha);
}

// Smart blur: one separable axis per draw. `params` carries
// `[radius, threshold_fraction, mode, axis]`. Binding 0 is always the untouched
// source, because both draws gate against it; binding 1 is the pass input.
// Every expression mirrors `smart_blur.rs`: the weight is a fractional box of
// `2*radius+1` taps, the gate is `<=`, and the divisor is the sum of the gated
// weights (the centre tap always passes, so it can never be zero).
fn smart_blur_weight(distance: f32, radius: f32) -> f32 {
    let whole = floor(radius);
    let magnitude = abs(distance);
    if (magnitude <= whole) {
        return 1.0;
    }
    if (magnitude == whole + 1.0) {
        return radius - whole;
    }
    return 0.0;
}

@fragment
fn fs_smart_blur(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let radius = clamp(uniforms.params.x, 0.1, 100.0);
    let threshold = clamp(uniforms.params.y, 0.001, 1.0);
    let mode = i32(uniforms.params.z + 0.5);
    let vertical = uniforms.params.w > 0.5;
    let whole = i32(floor(radius));
    let centre_luma = deband_luma(premultiply(load_clamped_from(original_texture, pixel)).rgb);
    let source_alpha = load_clamped_from(original_texture, pixel).a;
    var sum = vec4<f32>(0.0);
    var weight_sum = 0.0;
    for (var offset = -whole - 1; offset <= whole + 1; offset = offset + 1) {
        let weight = smart_blur_weight(f32(offset), radius);
        if (weight <= 0.0) {
            continue;
        }
        let sample_at = pixel + select(vec2<i32>(0, offset), vec2<i32>(offset, 0), !vertical);
        let gate_luma = deband_luma(premultiply(load_clamped_from(original_texture, sample_at)).rgb);
        let gated = select(0.0, 1.0, abs(gate_luma - centre_luma) <= threshold);
        let combined = weight * gated;
        // Draw A averages the source, which is straight alpha and has to be
        // premultiplied here. Draw B averages the horizontal plane, which is
        // already premultiplied, so premultiplying again would square the
        // coverage and pull the edge estimate far away from the CPU kernel.
        let sample = load_clamped_from(auxiliary_texture, sample_at);
        sum = sum + select(premultiply(sample), sample, vertical) * combined;
        weight_sum = weight_sum + combined;
    }
    let blurred = sum / weight_sum;
    // Mode zero is reserved for the horizontal pass: it has to leave the plain
    // premultiplied mean in the intermediate plane, so the vertical pass can
    // finish the separable average before any composite runs.
    if (mode == 0) {
        return blurred;
    }
    let edge = clamp(4.0 * abs(centre_luma - deband_luma(blurred.rgb)), 0.0, 1.0);
    if (mode == 2) {
        if (source_alpha <= 0.0) {
            return vec4<f32>(0.0);
        }
        return vec4<f32>(edge, edge, edge, source_alpha);
    }
    let alpha = clamp(blurred.a, 0.0, 1.0);
    if (alpha <= 0.0) {
        return vec4<f32>(0.0);
    }
    let colour = blurred.rgb / alpha;
    if (mode == 3) {
        return vec4<f32>(
            colour.r + edge * (1.0 - colour.r),
            colour.g + edge * (1.0 - colour.g),
            colour.b + edge * (1.0 - colour.b),
            alpha,
        );
    }
    return vec4<f32>(colour, alpha);
}

// The matte refine composite writes the (optionally cleaned) source colour with
// the refined matte as alpha. `params` carries
// `[view_map, view_edge_region, contrast, read_frame_alpha]`; the map view wins
// over the edge-region view, exactly like `MatteRefineGrade::composite`.
fn matte_alpha_from(texture: texture_2d<f32>, p: vec2<i32>, read_frame: bool) -> f32 {
    let sample = load_clamped_from(texture, p);
    return select(sample.x, sample.a, read_frame);
}

fn matte_edge_strength_from(texture: texture_2d<f32>, pixel: vec2<i32>, read_frame: bool) -> f32 {
    let left = matte_alpha_from(texture, pixel + vec2<i32>(-1, 0), read_frame);
    let right = matte_alpha_from(texture, pixel + vec2<i32>(1, 0), read_frame);
    let up = matte_alpha_from(texture, pixel + vec2<i32>(0, -1), read_frame);
    let down = matte_alpha_from(texture, pixel + vec2<i32>(0, 1), read_frame);
    let horizontal = 0.5 * (right - left);
    let vertical = 0.5 * (down - up);
    return clamp(2.0 * (abs(horizontal) + abs(vertical)), 0.0, 1.0);
}

@fragment
fn fs_matte_refine_composite(
    @builtin(position) position: vec4<f32>,
) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let source = load_clamped_from(original_texture, pixel);
    let read_frame = uniforms.params.w > 0.5;
    let matte = matte_alpha_from(auxiliary_texture, pixel, read_frame);
    let view_map = uniforms.params.x > 0.5;
    let view_edge_region = uniforms.params.y > 0.5;
    let contrast = uniforms.params.z;
    var alpha = matte;
    if (contrast > 0.0) {
        let factor = 1.0 + contrast / 50.0;
        alpha = clamp((alpha - 0.5) * factor + 0.5, 0.0, 1.0);
    }
    if (view_map) {
        return vec4<f32>(alpha, alpha, alpha, 1.0);
    }
    if (view_edge_region) {
        let strength = matte_edge_strength_from(auxiliary_texture, pixel, read_frame);
        return vec4<f32>(source.rgb, strength);
    }
    return vec4<f32>(source.rgb, alpha);
}
