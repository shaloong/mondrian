
struct Uniforms {
    size: vec4<f32>,
    params: vec4<f32>,
    extra: vec4<f32>,
    aces: vec4<f32>,
    extra1: vec4<f32>,
};

@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var<uniform> uniforms: Uniforms;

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

fn load_clamped(p: vec2<i32>) -> vec4<f32> {
    let limit = frame_dims() - vec2<i32>(1);
    return textureLoad(src, clamp(p, vec2<i32>(0), limit), 0);
}

fn grain_finite_rgba(pixel: vec4<f32>) -> bool {
    let mask = vec4<u32>(0x7f800000u);
    return all((bitcast<vec4<u32>>(pixel) & mask) != mask);
}

fn grain_fade(value: f32) -> f32 {
    let t = clamp(value, 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

fn grain_residual(index: vec2<i32>, center: vec4<f32>, spacing: i32) -> vec3<f32> {
    var weighted_delta = vec3<f32>(0.0);
    var total = 0.0;
    for (var y = -1; y <= 1; y += 1) {
        let wy = select(1.0, uniforms.extra.w, y == 0);
        for (var x = -1; x <= 1; x += 1) {
            let tap = load_clamped(index + vec2<i32>(x, y) * spacing);
            if tap.a <= 0.0 || !grain_finite_rgba(tap) {
                continue;
            }
            let delta = center.rgb - tap.rgb;
            let floor_sigma = 0.0001 * max(max(abs(center.rgb), abs(tap.rgb)), vec3<f32>(1.0));
            let distances = abs(delta) / max(uniforms.params.rgb, floor_sigma);
            let distance = max(max(distances.x, distances.y), distances.z);
            let wx = select(1.0, uniforms.extra.w, x == 0);
            let weight = wy * wx * min(tap.a, 1.0) * (1.0 - grain_fade((distance - 3.5) / 3.5));
            if weight > 0.0 {
                total += weight;
                weighted_delta += delta * weight;
            }
        }
    }
    if total > 0.0 {
        return weighted_delta / total;
    }
    return vec3<f32>(0.0);
}

@fragment
fn fs_spatial_grain(in: VsOut) -> @location(0) vec4<f32> {
    let index = vec2<i32>(in.position.xy);
    let center = load_clamped(index);
    if center.a <= 0.0 || !grain_finite_rgba(center) || all(uniforms.aces.rgb == vec3<f32>(0.0)) {
        return center;
    }
    let radius_mix = uniforms.params.w;
    var detail = vec3<f32>(0.0);
    if radius_mix < 1.0 {
        detail += grain_residual(index, center, 1) * (1.0 - radius_mix);
    }
    if radius_mix > 0.0 {
        detail += grain_residual(index, center, 2) * radius_mix;
    }
    var correction = vec3<f32>(0.0);
    for (var c = 0u; c < 3u; c += 1u) {
        if uniforms.aces[c] > 0.0 && (bitcast<u32>(detail[c]) & 0x7f800000u) != 0x7f800000u {
            correction[c] = detail[c] * uniforms.aces[c] * (1.0 - grain_fade(abs(detail[c]) / uniforms.extra[c] - 1.0));
        }
    }
    if uniforms.aces.w != 1.0 {
        let luma = (correction.r * 0.2126 + correction.g * 0.7152) + correction.b * 0.0722;
        correction = vec3<f32>(luma) + (correction - vec3<f32>(luma)) * uniforms.aces.w;
    }
    let value = center.rgb - correction;
    let finite = (bitcast<vec3<u32>>(value) & vec3<u32>(0x7f800000u)) != vec3<u32>(0x7f800000u);
    let enabled = select(center.rgb, value, uniforms.aces.rgb > vec3<f32>(0.0));
    return vec4<f32>(select(center.rgb, enabled, finite), center.a);
}

fn load_clamped_from(texture: texture_2d<f32>, p: vec2<i32>) -> vec4<f32> {
    let limit = frame_dims() - vec2<i32>(1);
    return textureLoad(texture, clamp(p, vec2<i32>(0), limit), 0);
}

fn load_window(p: vec2<i32>, repeat_edge: bool) -> vec4<f32> {
    let dims = frame_dims();
    if (!repeat_edge && (p.x < 0 || p.y < 0 || p.x >= dims.x || p.y >= dims.y)) {
        return vec4<f32>(0.0);
    }
    return load_clamped(p);
}

@fragment
fn fs_grow_bounds(in: VsOut) -> @location(0) vec4<f32> {
    let padding = vec2<i32>(i32(uniforms.params.x));
    return load_window(vec2<i32>(in.position.xy) - padding, false);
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

@fragment
fn fs_box_blur(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let axis = uniforms.params.y;
    let whole = i32(uniforms.params.z);
    let fraction = uniforms.params.w;
    let repeat_edge = uniforms.extra.y > 0.5;
    let premultiply_input = uniforms.extra.z > 0.5;

    var sum = vec4<f32>(0.0);
    for (var offset = -whole; offset <= whole; offset = offset + 1) {
        var sample_at = pixel;
        if (axis < 0.5) {
            sample_at.x = sample_at.x + offset;
        } else {
            sample_at.y = sample_at.y + offset;
        }
        var sample = load_window(sample_at, repeat_edge);
        if (premultiply_input) {
            sample = premultiply(sample);
        }
        sum = sum + sample;
    }
    if (fraction > 0.0) {
        var outer_a = pixel;
        var outer_b = pixel;
        if (axis < 0.5) {
            outer_a.x = outer_a.x + whole + 1;
            outer_b.x = outer_b.x - whole - 1;
        } else {
            outer_a.y = outer_a.y + whole + 1;
            outer_b.y = outer_b.y - whole - 1;
        }
        var sample_a = load_window(outer_a, repeat_edge);
        var sample_b = load_window(outer_b, repeat_edge);
        if (premultiply_input) {
            sample_a = premultiply(sample_a);
            sample_b = premultiply(sample_b);
        }
        sum = sum + fraction * (sample_a + sample_b);
    }
    var result = sum / max(uniforms.extra.x, 1.0);
    if (uniforms.extra.w > 0.5) {
        result = unpremultiply(result);
    }
    return result;
}
// The glow extraction turns the straight-alpha source into the straight-alpha
// glow layer the blur passes then spread. Every branch mirrors
// `GlowGrade::extract` so the CPU and GPU paths evaluate the same expression.
@fragment
fn fs_glow_extract(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let sample = load_clamped(pixel);
    let alpha = sample.a;
    if (alpha <= 0.0) {
        return vec4<f32>(0.0);
    }
    let luminance = dot(
        sample.rgb,
        vec3<f32>(uniforms.params.y, uniforms.params.z, uniforms.params.w),
    );
    let based_on = u32(round(uniforms.extra.x));
    let signal = select(luminance, clamp(alpha, 0.0, 1.0), based_on == 1u);
    let threshold = clamp(uniforms.params.x, 0.0, 1.0);
    var threshold_weight = 0.0;
    if (threshold < 1.0) {
        threshold_weight = clamp((signal - threshold) / (1.0 - threshold), 0.0, 1.0);
    }
    var weight = threshold_weight;
    var colour = sample.rgb;
    if (based_on == 1u) {
        colour = vec3<f32>(1.0, 1.0, 1.0);
    } else if (based_on == 2u) {
        weight = max(threshold_weight, alpha);
    }
    let colours = u32(round(uniforms.extra.y));
    let midpoint = uniforms.extra.z;
    var tint = colour;
    if (colours == 1u) {
        let ramp_low = 0.5 * signal / midpoint;
        let ramp_high = 0.5 + 0.5 * (signal - midpoint) / (1.0 - midpoint);
        let ramp = select(ramp_high, ramp_low, signal < midpoint);
        tint = mix(uniforms.aces.rgb, uniforms.extra1.rgb, ramp);
    } else if (colours == 2u) {
        let phase = uniforms.extra.w + signal * uniforms.aces.a;
        tint = mix(uniforms.aces.rgb, uniforms.extra1.rgb, fract(phase));
    }
    return vec4<f32>(tint, weight);
}
// The key pass pulls the matte out of the screen colour. Every branch mirrors
// `KeylightGrade::matte_of_rgb` so the CPU and GPU paths evaluate the same
// expression, and the matte lands in every channel so later stages can read it
// from `.x` without an alpha convention.
@fragment
fn fs_keylight_key(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let sample = load_clamped(pixel);
    let key_channel = u32(round(uniforms.extra.x));
    var other_a = 1u;
    var other_b = 2u;
    if (key_channel == 1u) {
        other_a = 0u;
        other_b = 2u;
    } else if (key_channel == 2u) {
        other_a = 0u;
        other_b = 1u;
    }
    let balance = uniforms.params.y;
    let reference = balance * sample.rgb[other_a]
        + (1.0 - balance) * sample.rgb[other_b]
        + uniforms.extra.z
        - 0.5;
    let separation = max(uniforms.aces[key_channel], 0.01);
    let raw = clamp(
        1.0 - uniforms.params.x * (sample.rgb[key_channel] - reference) / separation,
        0.0,
        1.0,
    );
    let inner = uniforms.params.z;
    let outer = uniforms.params.w;
    var matte = clamp((raw - inner) / max(outer - inner, 0.0001), 0.0, 1.0);
    if (sample.a <= 0.0) {
        matte = 0.0;
    }
    return vec4<f32>(matte, matte, matte, 1.0);
}

// The matte filters read either the frame alpha (the first matte pass, before a
// matte texture exists) or the matte channel every later pass writes.
fn matte_alpha_at(p: vec2<i32>, read_frame: bool) -> f32 {
    let sample = load_clamped(p);
    return select(sample.x, sample.a, read_frame);
}

// The same alpha gradient the CPU `matte_edge_strength` computes: the clamped
// four-neighbourhood difference drives how far the smooth radius shrinks.
fn matte_edge_strength(pixel: vec2<i32>, read_frame: bool) -> f32 {
    let left = matte_alpha_at(pixel + vec2<i32>(-1, 0), read_frame);
    let right = matte_alpha_at(pixel + vec2<i32>(1, 0), read_frame);
    let up = matte_alpha_at(pixel + vec2<i32>(0, -1), read_frame);
    let down = matte_alpha_at(pixel + vec2<i32>(0, 1), read_frame);
    let horizontal = 0.5 * (right - left);
    let vertical = 0.5 * (down - up);
    return clamp(2.0 * (abs(horizontal) + abs(vertical)), 0.0, 1.0);
}

// The edge colour cleanup samples eight taps at the authored radius and mixes
// the straight colour of the tap with the largest alpha into the soft pixel.
// `params` carries `[radius, clean_amount / 100, 0, 0]`; opaque and transparent
// pixels are returned untouched, exactly like `clean_edge_colours`.
@fragment
fn fs_matte_refine_cleanup(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let source = load_clamped(pixel);
    if (source.a <= 0.0 || source.a >= 1.0) {
        return source;
    }
    let radius = i32(round(uniforms.params.x));
    let amount = uniforms.params.y;
    var taps = array<vec2<i32>, 8>(
        vec2<i32>(-1, 0),
        vec2<i32>(1, 0),
        vec2<i32>(0, -1),
        vec2<i32>(0, 1),
        vec2<i32>(-1, -1),
        vec2<i32>(1, -1),
        vec2<i32>(-1, 1),
        vec2<i32>(1, 1),
    );
    var best_alpha = -1.0;
    var best = source.rgb;
    for (var index = 0; index < 8; index = index + 1) {
        let tap = load_clamped(pixel + taps[index] * radius);
        if (tap.a > best_alpha) {
            best_alpha = tap.a;
            best = tap.rgb;
        }
    }
    if (best_alpha <= 0.0) {
        return source;
    }
    let cleaned = source.rgb + (best - source.rgb) * amount;
    return vec4<f32>(cleaned, source.a);
}

// The smooth pass averages the matte over a per-pixel radius. `params` carries
// `[max_radius, axis, edge_detail, read_frame_alpha]`, and the radius shrinks to
// `max * (1 - edge_detail * strength)` where the alpha gradient is strong. The
// per-pixel radius is why this cannot reuse `fs_box_blur`.
@fragment
fn fs_matte_refine_smooth(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let max_radius = uniforms.params.x;
    let axis = uniforms.params.y;
    let edge_detail = clamp(uniforms.params.z, 0.0, 1.0);
    let read_frame = uniforms.params.w > 0.5;
    let strength = matte_edge_strength(pixel, read_frame);
    let radius = i32(clamp(
        round(max_radius * (1.0 - edge_detail * strength)),
        0.0,
        max_radius,
    ));
    var sum = 0.0;
    var count = 0.0;
    for (var offset = -radius; offset <= radius; offset = offset + 1) {
        var sample_at = pixel;
        if (axis < 0.5) {
            sample_at.x = sample_at.x + offset;
        } else {
            sample_at.y = sample_at.y + offset;
        }
        sum = sum + matte_alpha_at(sample_at, read_frame);
        count = count + 1.0;
    }
    let value = sum / count;
    return vec4<f32>(value, value, value, 1.0);
}

// The feather is the same separable box kernel as `fs_box_blur`, but it reads
// the matte alpha (frame alpha on the first matte pass) and writes the matte
// back into every channel. `params` carries `[0, axis, whole, fraction]`,
// `extra` `[normalization, 1, 0, 0]`, and `extra1.x` the read-frame flag.
@fragment
fn fs_matte_refine_feather(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let axis = uniforms.params.y;
    let whole = i32(uniforms.params.z);
    let fraction = uniforms.params.w;
    let read_frame = uniforms.extra1.x > 0.5;
    var sum = 0.0;
    for (var offset = -whole; offset <= whole; offset = offset + 1) {
        var sample_at = pixel;
        if (axis < 0.5) {
            sample_at.x = sample_at.x + offset;
        } else {
            sample_at.y = sample_at.y + offset;
        }
        sum = sum + matte_alpha_at(sample_at, read_frame);
    }
    if (fraction > 0.0) {
        var outer_a = pixel;
        var outer_b = pixel;
        if (axis < 0.5) {
            outer_a.x = outer_a.x + whole + 1;
            outer_b.x = outer_b.x - whole - 1;
        } else {
            outer_a.y = outer_a.y + whole + 1;
            outer_b.y = outer_b.y - whole - 1;
        }
        sum = sum
            + fraction
                * (matte_alpha_at(outer_a, read_frame) + matte_alpha_at(outer_b, read_frame));
    }
    let value = sum / max(uniforms.extra.x, 1.0);
    return vec4<f32>(value, value, value, 1.0);
}

// The morphology pass is the separable minimum (keylight's shrink) or maximum
// (matte refine's grow) of the matte over `2r + 1` taps. `params` carries
// `[radius, axis, mode, read_frame_alpha]`; `mode` 0 is the min filter keylight
// records, 1 is the max filter matte refine uses to grow the matte. Keylight
// passes 0 in both spare cells, so its behaviour is unchanged.
@fragment
fn fs_keylight_erode(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let axis = uniforms.params.y;
    let radius = i32(round(uniforms.params.x));
    let dilate = uniforms.params.z > 0.5;
    let read_frame = uniforms.params.w > 0.5;
    var matte = select(1.0, 0.0, dilate);
    for (var offset = -radius; offset <= radius; offset = offset + 1) {
        var sample_at = pixel;
        if (axis < 0.5) {
            sample_at.x = sample_at.x + offset;
        } else {
            sample_at.y = sample_at.y + offset;
        }
        let value = matte_alpha_at(sample_at, read_frame);
        matte = select(min(matte, value), max(matte, value), dilate);
    }
    return vec4<f32>(matte, matte, matte, 1.0);
}

// The minimax pass is the separable minimum or maximum over `2r + 1` taps of
// the selected channels. `params` is `[radius, axis, extreme, channel_mask]`
// with axis 0 horizontal / 1 vertical, extreme 0 minimum / 1 maximum, and the
// mask bits 1 red, 2 green, 4 blue, 8 alpha. `extra.x` is the
// "don't shrink edges" switch: a minimum pass drops the alpha bit, so the
// matte is never eroded, while every maximum pass keeps the authored mask.
@fragment
fn fs_minimax(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let radius = i32(round(uniforms.params.x));
    let horizontal = uniforms.params.y < 0.5;
    let maximum = uniforms.params.z > 0.5;
    var mask = u32(uniforms.params.w);
    if (uniforms.extra.x >= 0.5 && !maximum) {
        mask = mask & 7u;
    }
    let step = select(vec2<i32>(0, 1), vec2<i32>(1, 0), horizontal);
    var value = load_clamped_from(src, pixel);
    for (var offset = -radius; offset <= radius; offset = offset + 1) {
        let sample_value = load_clamped_from(src, pixel + step * offset);
        if ((mask & 1u) != 0u) {
            value.r = select(min(value.r, sample_value.r), max(value.r, sample_value.r), maximum);
        }
        if ((mask & 2u) != 0u) {
            value.g = select(min(value.g, sample_value.g), max(value.g, sample_value.g), maximum);
        }
        if ((mask & 4u) != 0u) {
            value.b = select(min(value.b, sample_value.b), max(value.b, sample_value.b), maximum);
        }
        if ((mask & 8u) != 0u) {
            value.a = select(min(value.a, sample_value.a), max(value.a, sample_value.a), maximum);
        }
    }
    return value;
}

// The channel blur pass is one separable box blur over red, green, blue and
// alpha independently. `params` holds the four rounded radii in pixels and
// `extra` is `[repeat_edge, axis, 0, 0]` with axis 0 horizontal / 1 vertical.
// One traversal serves every channel: a tap joins a channel's window when its
// offset is inside that channel's radius, and the divisor stays `2r + 1` even
// when the tap falls outside the frame, so the transparent-edge mode darkens
// the border instead of renormalising it.
@fragment
fn fs_channel_blur(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let radii = vec4<i32>(round(uniforms.params));
    let horizontal = uniforms.extra.y < 0.5;
    let repeat_edge = uniforms.extra.x >= 0.5;
    let axis_step = select(vec2<i32>(0, 1), vec2<i32>(1, 0), horizontal);
    let max_radius = max(max(radii.x, radii.y), max(radii.z, radii.w));
    var sums = vec4<f32>(0.0);
    for (var offset = -max_radius; offset <= max_radius; offset = offset + 1) {
        let tap = load_window(pixel + axis_step * offset, repeat_edge);
        let away = vec4<f32>(abs(f32(offset)));
        let inside = select(vec4<f32>(0.0), vec4<f32>(1.0), away <= vec4<f32>(radii));
        sums = sums + select(vec4<f32>(0.0), tap, inside > vec4<f32>(0.5));
    }
    return sums / (2.0 * vec4<f32>(radii) + vec4<f32>(1.0));
}

// The median pass selects the exact per-channel median of the `(2r + 1)^2`
// window in the 8-bit domain: `bin = round(clamp01(value) * 255)`. Selection is
// bit-serial: eight rounds build the answer from the high bit down, and each
// round counts how many taps fall below the candidate bin. The count never
// exceeds 255, so comparisons against `rank` stay exact. `params` is
// `[radius_pixels, operate_on_alpha, 0, 0]`; the alpha channel joins the
// selection only when the toggle is on, otherwise the centre alpha is copied
// bit for bit from the straight-alpha source.
fn median_bin_of(value: f32) -> u32 {
    // NaN has no ordering, so it lands in the lowest bin, like clamp01 does.
    let safe = select(value, 0.0, value != value);
    return u32(round(clamp(safe, 0.0, 1.0) * 255.0));
}

// Selects the per-channel median of the `(2 * radius + 1)^2` window centred on
// `pixel`. The bit-serial loop is the whole of the median kernel, shared by the
// median pass and the dust & scratches gate.
fn median_window(pixel: vec2<i32>, radius: i32) -> vec4<f32> {
    let side = 2 * radius + 1;
    let count = u32(side * side);
    let rank = (count + 1u) / 2u - 1u;
    var prefix = vec4<u32>(0u);
    for (var bit = 7; bit >= 0; bit = bit - 1) {
        let candidate = prefix | vec4<u32>(1u << u32(bit));
        var below = vec4<u32>(0u);
        for (var dy = -radius; dy <= radius; dy = dy + 1) {
            for (var dx = -radius; dx <= radius; dx = dx + 1) {
                let aim = load_clamped_from(src, pixel + vec2<i32>(dx, dy));
                let q = vec4<u32>(
                    median_bin_of(aim.r),
                    median_bin_of(aim.g),
                    median_bin_of(aim.b),
                    median_bin_of(aim.a),
                );
                below = below + select(vec4<u32>(0u), vec4<u32>(1u), q < candidate);
            }
        }
        prefix = select(prefix, candidate, below <= vec4<u32>(rank));
    }
    return vec4<f32>(
        f32(prefix.r),
        f32(prefix.g),
        f32(prefix.b),
        f32(prefix.a),
    ) / 255.0;
}

@fragment
fn fs_median(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let radius = i32(round(uniforms.params.x));
    let on_alpha = uniforms.params.y >= 0.5;
    let centre = load_clamped_from(src, pixel);
    let selected = median_window(pixel, radius);
    return vec4<f32>(selected.rgb, select(centre.a, selected.a, on_alpha));
}

// The dust & scratches pass keeps the centre pixel unless it deviates from the
// median of its window by more than the threshold, in which case the median
// replaces it. `params` is `[radius_pixels, threshold, operate_on_alpha, 0]`.
// The gate quantises the centre exactly like the selection does, so a threshold
// of zero repairs exactly the pixels the median itself would move.
@fragment
fn fs_dust_scratches(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let radius = i32(round(uniforms.params.x));
    let threshold = uniforms.params.y;
    let on_alpha = uniforms.params.z >= 0.5;
    let centre = load_clamped_from(src, pixel);
    let med = median_window(pixel, radius);
    let gated = select(vec4<f32>(0.0), clamp(centre, vec4<f32>(0.0), vec4<f32>(1.0)), centre == centre);
    let rgb_delta = max(max(abs(gated.r - med.r), abs(gated.g - med.g)), abs(gated.b - med.b));
    let alpha_delta = select(0.0, abs(gated.a - med.a), on_alpha);
    let repair = max(rgb_delta, alpha_delta) > threshold;
    return vec4<f32>(
        select(centre.rgb, med.rgb, repair),
        select(centre.a, med.a, repair && on_alpha),
    );
}

fn sobel_magnitude(pixel: vec2<i32>) -> f32 {
    let top_left = premultiply(load_clamped(pixel + vec2<i32>(-1, -1)));
    let top_center = premultiply(load_clamped(pixel + vec2<i32>(0, -1)));
    let top_right = premultiply(load_clamped(pixel + vec2<i32>(1, -1)));
    let middle_left = premultiply(load_clamped(pixel + vec2<i32>(-1, 0)));
    let middle_right = premultiply(load_clamped(pixel + vec2<i32>(1, 0)));
    let bottom_left = premultiply(load_clamped(pixel + vec2<i32>(-1, 1)));
    let bottom_center = premultiply(load_clamped(pixel + vec2<i32>(0, 1)));
    let bottom_right = premultiply(load_clamped(pixel + vec2<i32>(1, 1)));
    var magnitude = 0.0;
    for (var channel = 0; channel < 3; channel = channel + 1) {
        let gx = (top_right[channel] + 2.0 * middle_right[channel] + bottom_right[channel])
            - (top_left[channel] + 2.0 * middle_left[channel] + bottom_left[channel]);
        let gy = (bottom_left[channel] + 2.0 * bottom_center[channel] + bottom_right[channel])
            - (top_left[channel] + 2.0 * top_center[channel] + top_right[channel]);
        magnitude = magnitude + gx * gx + gy * gy;
    }
    return sqrt(magnitude);
}

fn bevel_alpha(p: vec2<i32>) -> f32 {
    return clamp(load_clamped(p).a, 0., 1.);
}

@fragment
fn fs_bevel(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let p = vec2<i32>(position.xy);
    let pixel = textureLoad(src, p, 0);
    let controls = uniforms.params;
    if controls.w == 0. { return pixel; }
    if pixel.a <= 0. { return vec4(0.); }

    let tl = bevel_alpha(p + vec2(-1, -1));
    let t = bevel_alpha(p + vec2(0, -1));
    let tr = bevel_alpha(p + vec2(1, -1));
    let l = bevel_alpha(p + vec2(-1, 0));
    let r = bevel_alpha(p + vec2(1, 0));
    let bl = bevel_alpha(p + vec2(-1, 1));
    let b = bevel_alpha(p + vec2(0, 1));
    let br = bevel_alpha(p + vec2(1, 1));
    let gradient = vec2((tr + 2.*r + br) - (tl + 2.*l + bl),
                        (bl + 2.*b + br) - (tl + 2.*t + tr)) * 0.25;
    if all(gradient == vec2(0.)) { return pixel; }

    let normal = normalize(vec3(-gradient * controls.x, 1.));
    let light = vec3(controls.yz, uniforms.extra.w);
    let diffuse = clamp(dot(normal, light), -1., 1.);
    let shade = (diffuse - 0.5) * min(length(gradient), 1.) * controls.w;
    return vec4(pixel.rgb + uniforms.extra.rgb * shade, pixel.a);
}

@fragment
fn fs_find_edges(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let dims = frame_dims();
    let pixel = vec2<i32>(floor(position.xy));
    let center = premultiply(load_clamped(pixel));
    if (center.a <= 0.0) {
        return vec4<f32>(0.0);
    }
    var magnitude = 0.0;
    if (pixel.x > 0 && pixel.y > 0 && pixel.x + 1 < dims.x && pixel.y + 1 < dims.y) {
        magnitude = sobel_magnitude(pixel);
    }
    let edge = select(1.0 - magnitude, magnitude, uniforms.params.y > 0.5);
    let blend = clamp(uniforms.params.x, 0.0, 1.0);
    let mixed = edge * (1.0 - blend) + center.rgb * blend;
    return unpremultiply(vec4<f32>(mixed, center.a));
}

@fragment
fn fs_emboss(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let dims = frame_dims();
    let pixel = vec2<i32>(floor(position.xy));
    let center = premultiply(load_clamped(pixel));
    if (center.a <= 0.0) {
        return vec4<f32>(0.0);
    }
    let coefficients = uniforms.extra.xyz;
    var derivative = 0.0;
    let left = premultiply(load_clamped(pixel + vec2<i32>(-1, 0)));
    let right = premultiply(load_clamped(pixel + vec2<i32>(1, 0)));
    let top = premultiply(load_clamped(pixel + vec2<i32>(0, -1)));
    let bottom = premultiply(load_clamped(pixel + vec2<i32>(0, 1)));
    let top_left = premultiply(load_clamped(pixel + vec2<i32>(-1, -1)));
    let top_right = premultiply(load_clamped(pixel + vec2<i32>(1, -1)));
    let bottom_left = premultiply(load_clamped(pixel + vec2<i32>(-1, 1)));
    let bottom_right = premultiply(load_clamped(pixel + vec2<i32>(1, 1)));
    var horizontal = 0.0;
    var vertical = 0.0;
    for (var channel = 0; channel < 3; channel = channel + 1) {
        let weight = coefficients[channel];
        horizontal = horizontal
            + weight * ((top_right[channel] + 2.0 * right[channel] + bottom_right[channel])
                - (top_left[channel] + 2.0 * left[channel] + bottom_left[channel]));
        vertical = vertical
            + weight * ((bottom_left[channel] + 2.0 * bottom[channel] + bottom_right[channel])
                - (top_left[channel] + 2.0 * top[channel] + top_right[channel]));
    }
    derivative = horizontal * uniforms.params.x - vertical * uniforms.params.y;
    let value = 0.5 + derivative * uniforms.params.z;
    let blend = clamp(uniforms.params.w, 0.0, 1.0);
    let mixed = vec3<f32>(value) * (1.0 - blend) + center.rgb * blend;
    return unpremultiply(vec4<f32>(mixed, center.a));
}

@fragment
fn fs_color_emboss(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let center = premultiply(load_clamped(pixel));
    if (center.a <= 0.0) {
        return vec4<f32>(0.0);
    }
    let left = premultiply(load_clamped(pixel + vec2<i32>(-1, 0)));
    let right = premultiply(load_clamped(pixel + vec2<i32>(1, 0)));
    let top = premultiply(load_clamped(pixel + vec2<i32>(0, -1)));
    let bottom = premultiply(load_clamped(pixel + vec2<i32>(0, 1)));
    let top_left = premultiply(load_clamped(pixel + vec2<i32>(-1, -1)));
    let top_right = premultiply(load_clamped(pixel + vec2<i32>(1, -1)));
    let bottom_left = premultiply(load_clamped(pixel + vec2<i32>(-1, 1)));
    let bottom_right = premultiply(load_clamped(pixel + vec2<i32>(1, 1)));
    let horizontal = (top_right.rgb + 2.0 * right.rgb + bottom_right.rgb)
        - (top_left.rgb + 2.0 * left.rgb + bottom_left.rgb);
    let vertical = (bottom_left.rgb + 2.0 * bottom.rgb + bottom_right.rgb)
        - (top_left.rgb + 2.0 * top.rgb + top_right.rgb);
    let derivative = horizontal * uniforms.params.x - vertical * uniforms.params.y;
    let value = vec3<f32>(0.5) + derivative * uniforms.params.z;
    let blend = clamp(uniforms.params.w, 0.0, 1.0);
    let mixed = value * (1.0 - blend) + center.rgb * blend;
    return unpremultiply(vec4<f32>(mixed, center.a));
}


fn radial_hash_jitter(seed: u32, x: u32, y: u32) -> f32 {
    var hash = seed + x * 0x9E3779B9u + y * 0x85EBCA6Bu;
    hash = hash ^ (hash >> 16u);
    hash = hash * 0x7FEB352Du;
    hash = hash ^ (hash >> 15u);
    return f32((hash >> 8u) & 0xFFFFu) / 65535.0 - 0.5;
}

fn sample_bilinear_premultiplied(x: f32, y: f32) -> vec4<f32> {
    let limit = frame_dims() - vec2<i32>(1);
    let limit_f = vec2<f32>(f32(limit.x), f32(limit.y));
    let p = clamp(vec2<f32>(x, y), vec2<f32>(0.0), limit_f);
    let base = floor(p);
    let frac = p - base;
    let x0 = i32(base.x);
    let y0 = i32(base.y);
    let x1 = min(x0 + 1, limit.x);
    let y1 = min(y0 + 1, limit.y);
    let top_left = premultiply(textureLoad(src, vec2<i32>(x0, y0), 0));
    let top_right = premultiply(textureLoad(src, vec2<i32>(x1, y0), 0));
    let bottom_left = premultiply(textureLoad(src, vec2<i32>(x0, y1), 0));
    let bottom_right = premultiply(textureLoad(src, vec2<i32>(x1, y1), 0));
    let top = top_left + (top_right - top_left) * frac.x;
    let bottom = bottom_left + (bottom_right - bottom_left) * frac.x;
    return top + (bottom - top) * frac.y;
}

@fragment
fn fs_convolution(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let centre = premultiply(load_clamped(pixel));
    let kernel = array<f32, 9>(
        uniforms.params.x,
        uniforms.params.y,
        uniforms.params.z,
        uniforms.params.w,
        uniforms.extra.x,
        uniforms.extra.y,
        uniforms.extra.z,
        uniforms.extra.w,
        uniforms.aces.x,
    );
    var filtered = vec4<f32>(0.0);
    for (var index = 0; index < 9; index = index + 1) {
        let offset = vec2<i32>(index % 3 - 1, index / 3 - 1);
        filtered = filtered + kernel[index] * premultiply(load_clamped(pixel + offset));
    }
    if (uniforms.aces.y > 0.5) {
        filtered = abs(filtered);
    }
    let blend = clamp(uniforms.aces.z, 0.0, 1.0);
    let mixed = filtered * (1.0 - blend) + centre * blend;
    return unpremultiply(mixed);
}
fn wrap_index(value: i32, extent: i32) -> i32 {
    if (extent <= 1) {
        return 0;
    }
    let rest = value % extent;
    if (rest < 0) {
        return rest + extent;
    }
    return rest;
}

fn sample_bilinear_wrapped(fragment: vec2<f32>) -> vec4<f32> {
    let dims = frame_dims();
    let base = floor(fragment);
    let frac = fragment - base;
    let x0 = i32(base.x);
    let y0 = i32(base.y);
    let top_left = premultiply(textureLoad(src, vec2<i32>(wrap_index(x0, dims.x), wrap_index(y0, dims.y)), 0));
    let top_right = premultiply(textureLoad(src, vec2<i32>(wrap_index(x0 + 1, dims.x), wrap_index(y0, dims.y)), 0));
    let bottom_left = premultiply(textureLoad(src, vec2<i32>(wrap_index(x0, dims.x), wrap_index(y0 + 1, dims.y)), 0));
    let bottom_right = premultiply(textureLoad(src, vec2<i32>(wrap_index(x0 + 1, dims.x), wrap_index(y0 + 1, dims.y)), 0));
    let top = top_left + (top_right - top_left) * frac.x;
    let bottom = bottom_left + (bottom_right - bottom_left) * frac.x;
    return top + (bottom - top) * frac.y;
}

@fragment
fn fs_spherize(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let dims = frame_dims();
    let pixel = vec2<i32>(position.xy);
    let centre = uniforms.params.xy;
    let radius = uniforms.params.z;
    let delta = vec2<f32>(f32(pixel.x), f32(pixel.y)) - centre;
    let distance = length(delta);
    if (radius <= 0.0 || distance >= radius || distance <= 0.0) {
        return load_clamped(pixel);
    }
    let sample_distance = radius * asin(distance / radius) / 1.5707963267948966;
    let scale = sample_distance / distance;
    let sample_x = centre.x + delta.x * scale;
    let sample_y = centre.y + delta.y * scale;
    return unpremultiply(sample_bilinear_premultiplied(sample_x, sample_y));
}

@fragment
fn fs_vr_rotate_sphere(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(position.xy);
    let frame_layout = uniforms.extra.z;
    let eye_w = max(uniforms.extra1.z, 1.0);
    let eye_h = max(uniforms.extra1.w, 1.0);
    var origin = vec2<f32>(0.0, 0.0);
    if (frame_layout > 0.5 && frame_layout < 1.5) {
        origin = vec2<f32>(0.0, select(0.0, eye_h, position.y >= eye_h));
    } else if (frame_layout > 1.5) {
        origin = vec2<f32>(select(0.0, eye_w, position.x >= eye_w), 0.0);
    }
    // The CPU converts its pixel centre with `(column + 0.5) / eye`, so the
    // eye-local index is the same subtraction here; `position.xy` is already
    // the pixel centre, hence no extra half-pixel shift.
    let local = vec2<f32>(f32(pixel.x), f32(pixel.y)) - origin;
    let u = (local.x + 0.5) / eye_w;
    let v = (local.y + 0.5) / eye_h;
    let h_fov = uniforms.params.x;
    let v_fov = uniforms.params.y;
    let lon_dst = (u - 0.5) * h_fov;
    let lat_dst = (0.5 - v) * v_fov;
    let cos_lat = cos(lat_dst);
    let d_dst = vec3<f32>(cos_lat * sin(lon_dst), sin(lat_dst), cos_lat * cos(lon_dst));
    let pitch = uniforms.params.z;
    let yaw = uniforms.params.w;
    let roll = uniforms.extra.x;
    let sp = sin(pitch);
    let cp = cos(pitch);
    let sy = sin(yaw);
    let cy = cos(yaw);
    let sr = sin(roll);
    let cr = cos(roll);
    // R = Rz(roll) * Ry(yaw) * Rx(pitch), row by row.
    let r00 = cr * cy;
    let r01 = cr * sy * sp - sr * cp;
    let r02 = cr * sy * cp + sr * sp;
    let r10 = sr * cy;
    let r11 = sr * sy * sp + cr * cp;
    let r12 = sr * sy * cp - cr * sp;
    let r20 = -sy;
    let r21 = cy * sp;
    let r22 = cy * cp;
    // Forward samples with R (the camera-to-world rotation); inverted samples
    // with its transpose. Negating the angles would be the wrong matrix.
    let invert = uniforms.extra.y > 0.5;
    let x_forward = r00 * d_dst.x + r01 * d_dst.y + r02 * d_dst.z;
    let x_inverse = r00 * d_dst.x + r10 * d_dst.y + r20 * d_dst.z;
    let y_forward = r10 * d_dst.x + r11 * d_dst.y + r12 * d_dst.z;
    let y_inverse = r01 * d_dst.x + r11 * d_dst.y + r21 * d_dst.z;
    let z_forward = r20 * d_dst.x + r21 * d_dst.y + r22 * d_dst.z;
    let z_inverse = r02 * d_dst.x + r12 * d_dst.y + r22 * d_dst.z;
    let d_src = vec3<f32>(
        select(x_forward, x_inverse, invert),
        select(y_forward, y_inverse, invert),
        select(z_forward, z_inverse, invert),
    );
    let lon_src = atan2(d_src.x, d_src.z);
    let lat_src = asin(clamp(d_src.y, -1.0, 1.0));
    var u_src = lon_src / h_fov + 0.5;
    let v_src = 0.5 - lat_src / v_fov;
    if (uniforms.extra.w > 0.5) {
        // Wrap the column, not the longitude: folding the longitude into
        // [0, 2*pi) first would leave u in [0.5, 1.5).
        u_src = u_src - floor(u_src);
    }
    let raw = vec2<f32>(u_src * eye_w - 0.5 + origin.x, v_src * eye_h - 0.5 + origin.y);
    // Each eye samples only its own sub-frame, matching the CPU tap clamp.
    let tap = clamp(raw, origin, origin + vec2<f32>(eye_w - 1.0, eye_h - 1.0));
    return unpremultiply(sample_bilinear_premultiplied(tap.x, tap.y));
}

@fragment
fn fs_vr_sphere_to_plane(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    // `position.xy` is already the pixel centre, so dividing by the frame size
    // gives the same `(column + 0.5) / width` parameterisation as the CPU.
    let size = uniforms.size.xy;
    let u = position.x / size.x;
    let v = position.y / size.y;
    // The field of view is a full angle; its tangent is computed once on the
    // CPU because the shader must not call tan().
    let focal = uniforms.params.y;
    let ax = (2.0 * u - 1.0) * focal;
    let ay = (1.0 - 2.0 * v) * focal * uniforms.extra.y;
    let ray_length = sqrt(ax * ax + ay * ay + 1.0);
    let d_dst = vec3<f32>(ax / ray_length, ay / ray_length, 1.0 / ray_length);
    let pitch = uniforms.params.z;
    let yaw = uniforms.params.w;
    let roll = uniforms.extra.x;
    let sp = sin(pitch);
    let cp = cos(pitch);
    let sy = sin(yaw);
    let cy = cos(yaw);
    let sr = sin(roll);
    let cr = cos(roll);
    // R = Rz(roll) * Ry(yaw) * Rx(pitch), row by row.
    let r00 = cr * cy;
    let r01 = cr * sy * sp - sr * cp;
    let r02 = cr * sy * cp + sr * sp;
    let r10 = sr * cy;
    let r11 = sr * sy * sp + cr * cp;
    let r12 = sr * sy * cp - cr * sp;
    let r20 = -sy;
    let r21 = cy * sp;
    let r22 = cy * cp;
    // Forward samples with R (the camera-to-world rotation); inverted samples
    // with its transpose. Negating the angles would be the wrong matrix.
    let invert = uniforms.extra.z > 0.5;
    let x_forward = r00 * d_dst.x + r01 * d_dst.y + r02 * d_dst.z;
    let x_inverse = r00 * d_dst.x + r10 * d_dst.y + r20 * d_dst.z;
    let y_forward = r10 * d_dst.x + r11 * d_dst.y + r12 * d_dst.z;
    let y_inverse = r01 * d_dst.x + r11 * d_dst.y + r21 * d_dst.z;
    let z_forward = r20 * d_dst.x + r21 * d_dst.y + r22 * d_dst.z;
    let z_inverse = r02 * d_dst.x + r12 * d_dst.y + r22 * d_dst.z;
    let d_src = vec3<f32>(
        select(x_forward, x_inverse, invert),
        select(y_forward, y_inverse, invert),
        select(z_forward, z_inverse, invert),
    );
    let lon_src = atan2(d_src.x, d_src.z);
    let lat_src = asin(clamp(d_src.y, -1.0, 1.0));
    // The source is the whole 360 x 180 equirectangular frame: the seam clamps
    // to the last column instead of wrapping around.
    let tap = vec2<f32>(
        (lon_src / 6.2831855 + 0.5) * size.x - 0.5,
        (0.5 - lat_src / 3.1415927) * size.y - 0.5,
    );
    return unpremultiply(sample_bilinear_premultiplied(tap.x, tap.y));
}

@fragment
fn fs_vr_project_2d(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(position.xy);
    let base = load_clamped(pixel);
    let frame_layout = uniforms.extra1.w;
    // `VrFrameLayout::eye_size` divides with truncation, so the shader must use
    // integer division rather than a floating point half.
    let full_width = u32(uniforms.size.x);
    let full_height = u32(uniforms.size.y);
    let eye_width = f32(select(full_width, full_width / 2u, frame_layout > 1.5));
    let eye_height = f32(select(full_height, full_height / 2u, frame_layout > 0.5 && frame_layout < 1.5));
    var origin = vec2<f32>(0.0, 0.0);
    if (frame_layout > 0.5 && frame_layout < 1.5) {
        origin = vec2<f32>(0.0, select(0.0, eye_height, position.y >= eye_height));
    } else if (frame_layout > 1.5) {
        origin = vec2<f32>(select(0.0, eye_width, position.x >= eye_width), 0.0);
    }
    let local = position.xy - origin;
    // The CPU walks only the eye sub-frame: an odd trailing row or column
    // belongs to no eye and is left bit-identical.
    if (local.x >= eye_width || local.y >= eye_height) {
        return base;
    }
    let u = local.x / eye_width;
    let v = local.y / eye_height;
    let longitude = (u - 0.5) * uniforms.params.x;
    let latitude = (0.5 - v) * uniforms.params.y;
    let cos_latitude = cos(latitude);
    let direction = vec3<f32>(
        cos_latitude * sin(longitude),
        sin(latitude),
        cos_latitude * cos(longitude),
    );
    // Projection pose, row by row: R_p = Rz(roll) * Ry(yaw) * Rx(pitch).
    let projection_pitch = uniforms.extra1.x;
    let projection_yaw = uniforms.extra1.y;
    let projection_roll = uniforms.extra1.z;
    let pp = sin(projection_pitch);
    let qp = cos(projection_pitch);
    let py = sin(projection_yaw);
    let qy = cos(projection_yaw);
    let pr = sin(projection_roll);
    let qr = cos(projection_roll);
    let p00 = qr * qy;
    let p01 = qr * py * pp - pr * qp;
    let p02 = qr * py * qp + pr * pp;
    let p10 = pr * qy;
    let p11 = pr * py * pp + qr * qp;
    let p12 = pr * py * qp - qr * pp;
    let p20 = -py;
    let p21 = qy * pp;
    let p22 = qy * qp;
    // The mapping is destination to source, so both poses sample with the real
    // transpose of the pose matrix, never with negated angles.
    let q = vec3<f32>(
        p00 * direction.x + p10 * direction.y + p20 * direction.z,
        p01 * direction.x + p11 * direction.y + p21 * direction.z,
        p02 * direction.x + p12 * direction.y + p22 * direction.z,
    );
    if (q.z <= 0.0) {
        return base;
    }
    let patch_x = q.x / q.z;
    let patch_y = q.y / q.z;
    let half_extent = max(uniforms.params.z, 1.0e-6);
    if (abs(patch_x) > half_extent || abs(patch_y) > half_extent) {
        return base;
    }
    // Source card pose, row by row: R_s = Rz(roll) * Ry(yaw) * Rx(pitch).
    let source_pitch = uniforms.extra.x;
    let source_yaw = uniforms.extra.y;
    let source_roll = uniforms.extra.z;
    let sp = sin(source_pitch);
    let cp = cos(source_pitch);
    let sy = sin(source_yaw);
    let cy = cos(source_yaw);
    let sr = sin(source_roll);
    let cr = cos(source_roll);
    let s00 = cr * cy;
    let s01 = cr * sy * sp - sr * cp;
    let s02 = cr * sy * cp + sr * sp;
    let s10 = sr * cy;
    let s11 = sr * sy * sp + cr * cp;
    let s12 = sr * sy * cp - cr * sp;
    let s20 = -sy;
    let s21 = cy * sp;
    let s22 = cy * cp;
    let s = vec3<f32>(
        s00 * patch_x + s10 * patch_y + s20,
        s01 * patch_x + s11 * patch_y + s21,
        s02 * patch_x + s12 * patch_y + s22,
    );
    if (s.z <= 0.0) {
        return base;
    }
    let source_x = s.x / s.z;
    let source_y = s.y / s.z;
    let denominator = 2.0 * half_extent;
    let u_source = 0.5 + (source_x - uniforms.params.w) / denominator;
    let v_source = 0.5 - source_y / denominator;
    let raw_tap = origin + vec2<f32>(u_source * eye_width - 0.5, v_source * eye_height - 0.5);
    // Each eye samples only its own sub-frame, matching the CPU tap clamp.
    let tap_pos = clamp(raw_tap, origin, origin + vec2<f32>(eye_width - 1.0, eye_height - 1.0));
    let patch_sample = unpremultiply(sample_bilinear_premultiplied(tap_pos.x, tap_pos.y));
    // Feather is measured on the destination patch, which is square, so the
    // normalized radius uses the larger axis instead of the Euclidean length.
    let radius = max(abs(patch_x), abs(patch_y)) / half_extent;
    let edge = 1.0 - radius;
    if (edge <= 0.0) {
        return base;
    }
    let feather = uniforms.extra.w;
    var weight = 1.0;
    if (feather > 0.0) {
        let t = clamp(edge / feather, 0.0, 1.0);
        weight = t * t * (3.0 - 2.0 * t);
    }
    if (weight <= 0.0) {
        return base;
    }
    // Same over composite as `blend_rgba_f32_pixel(..., BlendMode::Normal)`.
    let base_alpha = clamp(base.a, 0.0, 1.0);
    let blend_alpha = clamp(patch_sample.a * weight, 0.0, 1.0);
    if (blend_alpha <= 0.0) {
        return base;
    }
    if (base_alpha <= 0.0) {
        return vec4<f32>(patch_sample.rgb, blend_alpha);
    }
    let out_alpha = blend_alpha + base_alpha * (1.0 - blend_alpha);
    if (out_alpha <= 0.0) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }
    let out_rgb =
        (patch_sample.rgb * blend_alpha + base.rgb * base_alpha * (1.0 - blend_alpha)) / out_alpha;
    return vec4<f32>(out_rgb, out_alpha);
}

fn dent_radius() -> f32 {
    return uniforms.params.z * min(uniforms.size.x, uniforms.size.y);
}

@fragment
fn fs_dent(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(position.xy);
    let centre = uniforms.params.xy;
    let radius = dent_radius();
    let delta = vec2<f32>(f32(pixel.x), f32(pixel.y)) - centre;
    let distance = sqrt(dot(delta, delta));
    if (radius <= 0.0 || distance >= radius || distance <= 1.0e-6) {
        return load_clamped(pixel);
    }
    let u = distance / radius;
    let base = 1.0 - u * u;
    let falloff = select(base * base, 1.0, uniforms.extra.y > 0.5);
    let direction = select(-1.0, 1.0, uniforms.extra.x < 0.5);
    let scale = 1.0 + direction * uniforms.params.w * falloff;
    let sample = centre + delta * scale;
    return unpremultiply(sample_bilinear_premultiplied(sample.x, sample.y));
}

/// Arc profile of one warp style as a cubic in the across-axis coordinate.
///
/// `shape = (1 - v^2) * (n0 + v * (n1 + v * n2))`, matching the CPU table.
fn warp_coefficients(style: u32) -> vec3<f32> {
    switch style {
        case 0u: {
            return vec3<f32>(1.0, 0.0, 0.0);
        }
        case 1u: {
            return vec3<f32>(0.84375, -0.84375, 0.0);
        }
        case 2u: {
            return vec3<f32>(0.84375, 0.84375, 0.0);
        }
        case 3u: {
            return vec3<f32>(1.0, 0.0, 1.0);
        }
        case 4u: {
            return vec3<f32>(1.0, 0.0, 0.5);
        }
        case 5u: {
            return vec3<f32>(0.8969201, -0.8969201, -0.8969201);
        }
        case 6u: {
            return vec3<f32>(0.8969201, 0.8969201, -0.8969201);
        }
        case 7u: {
            return vec3<f32>(0.0, 2.5980762, 0.0);
        }
        case 8u: {
            return vec3<f32>(1.0, 0.0, -3.0);
        }
        case 9u: {
            return vec3<f32>(0.8802741, -0.6602056, 0.2200685);
        }
        case 10u: {
            return vec3<f32>(0.8802741, 0.6602056, 0.2200685);
        }
        case 11u: {
            return vec3<f32>(0.8888889, 0.0, 1.7777778);
        }
        case 12u: {
            return vec3<f32>(0.9807181, 0.2451795, 0.2451795);
        }
        case 13u: {
            return vec3<f32>(1.0, 0.0, -2.0);
        }
        case 14u: {
            return vec3<f32>(0.4825708, 1.9302833, -0.4825708);
        }
        default: {
            return vec3<f32>(0.0, 0.0, 0.0);
        }
    }
}

@fragment
fn fs_warp(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    if (uniforms.size.x < 2.0 || uniforms.size.y < 2.0) {
        return load_clamped(pixel);
    }
    if (abs(uniforms.params.x) <= 1.0e-6
        && abs(uniforms.params.y) <= 1.0e-6
        && abs(uniforms.params.z) <= 1.0e-6) {
        return load_clamped(pixel);
    }
    let cx = (uniforms.size.x - 1.0) * 0.5;
    let cy = (uniforms.size.y - 1.0) * 0.5;
    let swap = uniforms.extra.x >= 0.5;
    let p = vec2<f32>(pixel);
    let s = select(p.y, p.x, swap);
    let t = select(p.x, p.y, swap);
    let cs = select(cy, cx, swap);
    let ct = select(cx, cy, swap);
    let hs = cs;
    let ht = ct;
    if (hs <= 0.0 || ht <= 0.0) {
        return load_clamped(pixel);
    }
    let kt = select(uniforms.params.y, uniforms.params.z, swap);
    let ks = select(uniforms.params.z, uniforms.params.y, swap);
    let vs = (s - cs) / hs;
    let gt = 1.0 + (kt / 100.0) * 0.5 * (1.0 - vs * vs);
    let t1 = ct + (t - ct) * gt;
    let vt = (t1 - ct) / ht;
    let gs = 1.0 + (ks / 100.0) * 0.5 * (1.0 - vt * vt);
    let c = warp_coefficients(u32(uniforms.params.w));
    let w = 1.0 - vt * vt;
    let shape = w * (c.x + vt * (c.y + vt * c.z));
    let s1 = cs + (s - cs) * gs - ((uniforms.params.x / 100.0) * hs) * shape;
    let sample = select(vec2<f32>(t1, s1), vec2<f32>(s1, t1), swap);
    return unpremultiply(sample_bilinear_premultiplied(sample.x, sample.y));
}
/// Smooths the per-cell blend between the two neighbouring corner offsets.
fn grid_warp_blend(z: f32, alpha: f32) -> f32 {
    let z2 = z * z;
    return (1.0 - alpha) * z + alpha * (3.0 * z2 - 2.0 * z2 * z);
}

/// Checkerboard displacement of one cell corner, pinned on the outer ring.
fn grid_warp_vertex_displacement(
    i: i32,
    j: i32,
    nx: i32,
    ny: i32,
    amplitude: f32,
) -> vec2<f32> {
    if (i == 0 || j == 0 || i == nx || j == ny) {
        return vec2<f32>(0.0, 0.0);
    }
    let sign = select(1.0, -1.0, ((i + j) & 1) == 1);
    return vec2<f32>(amplitude * sign, -amplitude * sign);
}

@fragment
fn fs_grid_warp(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let cell_w = uniforms.params.x;
    let cell_h = uniforms.params.y;
    let nx = i32(uniforms.extra.x);
    let ny = i32(uniforms.extra.y);
    if (cell_w <= 0.0 || cell_h <= 0.0 || nx < 1 || ny < 1) {
        return load_clamped(vec2<i32>(floor(position.xy)));
    }
    let u = position.x / cell_w;
    let v = position.y / cell_h;
    let k = clamp(floor(u), 0.0, f32(nx) - 1.0);
    let l = clamp(floor(v), 0.0, f32(ny) - 1.0);
    let s = u - k;
    let t = v - l;
    let alpha = uniforms.params.z;
    let ws = grid_warp_blend(s, alpha);
    let wt = grid_warp_blend(t, alpha);
    let w0s = 1.0 - ws;
    let w1s = ws;
    let w0t = 1.0 - wt;
    let w1t = wt;
    let i0 = i32(k);
    let j0 = i32(l);
    let amplitude = uniforms.params.w * min(cell_w, cell_h);
    let d00 = grid_warp_vertex_displacement(i0, j0, nx, ny, amplitude);
    let d10 = grid_warp_vertex_displacement(i0 + 1, j0, nx, ny, amplitude);
    let d01 = grid_warp_vertex_displacement(i0, j0 + 1, nx, ny, amplitude);
    let d11 = grid_warp_vertex_displacement(i0 + 1, j0 + 1, nx, ny, amplitude);
    let disp = w0s * w0t * d00 + w1s * w0t * d10 + w0s * w1t * d01 + w1s * w1t * d11;
    let q = position.xy + disp;
    return unpremultiply(sample_bilinear_premultiplied(q.x - 0.5, q.y - 0.5));
}
fn sample_nearest_premultiplied(x: f32, y: f32) -> vec4<f32> {
    let limit = uniforms.size.xy - vec2<f32>(1.0);
    let rounded = clamp(vec2<f32>(floor(x + 0.5), floor(y + 0.5)), vec2<f32>(0.0), limit);
    return premultiply(load_clamped(vec2<i32>(rounded)));
}

/// Ellipse-normalised magnification for one bulge sample.
fn bulge_magnification(distance: f32, height: f32, taper: f32, rim_pixels: f32) -> f32 {
    let factor = exp2(height);
    if (distance <= 1.0) {
        let falloff = 1.0 - distance * distance;
        return 1.0 + (factor - 1.0) * falloff * falloff;
    }
    if (taper <= 1.0e-6 || rim_pixels <= 1.0e-6) {
        return 1.0;
    }
    let beyond = (distance - 1.0) * rim_pixels;
    if (beyond >= taper) {
        return 1.0;
    }
    let falloff = 1.0 - beyond / taper;
    return 1.0 + (factor - 1.0) * falloff * falloff;
}

/// Maps one destination coordinate back into the source frame.
fn bulge_sample_position(coordinate: vec2<f32>) -> vec2<f32> {
    let centre = uniforms.params.xy;
    let radius = vec2<f32>(max(uniforms.params.z, 1.0e-6), max(uniforms.params.w, 1.0e-6));
    let height = uniforms.extra.x;
    let taper = uniforms.extra.y;
    let pinned = uniforms.extra.w > 0.5;
    let delta = coordinate - centre;
    let normalized = delta / radius;
    let distance = length(normalized);
    if (distance <= 1.0e-6) {
        return coordinate;
    }
    if (pinned && distance > 1.0) {
        return centre + normalized / distance * radius;
    }
    let rim = min(radius.x, radius.y);
    let magnification = max(bulge_magnification(distance, height, taper, rim), 1.0e-6);
    return centre + delta / magnification;
}

/// Normalised chromaticity `(r, g) / (r + g + b)` with the same fallback as the CPU key.
fn linear_key_chromaticity(rgb: vec3<f32>) -> vec2<f32> {
    let total = rgb.r + rgb.g + rgb.b;
    if (abs(total) <= 1.0e-6) {
        return vec2<f32>(0.0, 0.0);
    }
    return vec2<f32>(rgb.r / total, rgb.g / total);
}

/// Coverage the pixel keeps: `0` fully keyed away, `1` untouched.
fn linear_key_coverage(rgb: vec3<f32>) -> f32 {
    let key = uniforms.params.xyz;
    let tolerance = uniforms.params.w;
    let softness = uniforms.extra.x;
    let mode = u32(uniforms.extra.y);
    let operation = u32(uniforms.extra.z);
    var distance = 0.0;
    if (mode == 0u) {
        let difference = abs(rgb - key);
        distance = max(difference.r, max(difference.g, difference.b));
    } else if (mode == 1u) {
        distance = abs(rgb.g - key.g);
    } else if (mode == 2u) {
        distance = abs(rgb.b - key.b);
    } else {
        distance = length(linear_key_chromaticity(rgb) - linear_key_chromaticity(key));
    }
    var near = 0.0;
    if (softness <= 0.0) {
        if (distance <= tolerance) {
            near = 0.0;
        } else {
            near = 1.0;
        }
    } else {
        let ramp = clamp((distance - tolerance) / softness, 0.0, 1.0);
        near = ramp * ramp * (3.0 - 2.0 * ramp);
    }
    if (operation == 0u) {
        return near;
    }
    return 1.0 - near;
}

/// Linear colour key: moves coverage only, leaving the authored colour untouched.
/// Resolves one source column for the colour offset, matching the CPU index rules.
fn color_offset_index(value: f32, extent: f32, overflow: f32) -> i32 {
    let limit = max(extent - 1.0, 0.0);
    if (overflow < 1.5) {
        let floored = floor(value);
        let wrapped = floored - floor(floored / extent) * extent;
        return i32(clamp(wrapped, 0.0, limit));
    }
    if (overflow < 2.5) {
        return i32(floor(clamp(value, 0.0, limit) + 0.5));
    }
    let period = max(2.0 * limit, 1.0);
    let floored = floor(value);
    let folded = floored - floor(floored / period) * period;
    if (folded <= limit) {
        return i32(clamp(folded, 0.0, limit));
    }
    return i32(clamp(period - folded, 0.0, limit));
}

/// Reads one channel at a fractional column with bilinear interpolation.
fn color_offset_channel(column: f32, row: i32, channel: i32) -> f32 {
    let width = uniforms.size.x;
    let overflow = uniforms.params.w;
    let left = floor(column);
    let fraction = column - left;
    let low = load_clamped(vec2<i32>(color_offset_index(left, width, overflow), row))[channel];
    let high = load_clamped(vec2<i32>(color_offset_index(left + 1.0, width, overflow), row))[channel];
    return mix(low, high, fraction);
}

@fragment
fn fs_color_offset(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let original = load_clamped(pixel);
    if (original.a <= 0.0) {
        return original;
    }
    let column = f32(pixel.x);
    let shifted = vec3<f32>(
        color_offset_channel(column - uniforms.params.x, pixel.y, 0),
        color_offset_channel(column - uniforms.params.y, pixel.y, 1),
        color_offset_channel(column - uniforms.params.z, pixel.y, 2),
    );
    return vec4<f32>(shifted, original.a);
}
@fragment
fn fs_linear_color_key(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(max(position.xy, vec2<f32>(0.0))));
    let sample = load_clamped(pixel);
    if (sample.a <= 0.0) {
        return sample;
    }
    return vec4<f32>(sample.rgb, sample.a * linear_key_coverage(sample.rgb));
}

/// Split: samples one side of the authored line and slides it along the normal.
@fragment
fn fs_split(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = position.xy - vec2<f32>(0.5);
    let line = vec2<f32>(
        uniforms.params.z - uniforms.params.x,
        uniforms.params.w - uniforms.params.y,
    );
    let line_length = max(length(line), 1.0e-6);
    let normal = vec2<f32>(-line.y / line_length, line.x / line_length);
    let offset = pixel - vec2<f32>(uniforms.params.x, uniforms.params.y);
    let signed = dot(offset, normal);
    let half = uniforms.extra.x * 0.5;
    let shift = select(-half, half, signed >= 0.0);
    let sampled = pixel - normal * shift;
    return unpremultiply(sample_bilinear_premultiplied(sampled.x, sampled.y));
}

/// Wire removal: clones from a parallel displacement across the authored line.
@fragment
fn fs_wire_removal(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = position.xy - vec2<f32>(0.5);
    let a = vec2<f32>(uniforms.params.x, uniforms.params.y);
    let line = vec2<f32>(
        uniforms.params.z - uniforms.params.x,
        uniforms.params.w - uniforms.params.y,
    );
    let line_length = max(length(line), 1.0e-6);
    let tangent = line / line_length;
    let normal = vec2<f32>(-tangent.y, tangent.x);
    let thickness = uniforms.extra.x;
    let signed = dot(pixel - a, normal);
    if (abs(signed) > thickness * 0.5) {
        return load_clamped(vec2<i32>(floor(pixel)));
    }
    let k = 2.0 * uniforms.extra.y - 1.0;
    let direction = normalize(normal + tangent * k);
    let displacement = thickness;
    let style = u32(uniforms.extra.w + 0.5);
    var clone = pixel + direction * displacement;
    if (style == 1u) {
        clone = pixel - direction * displacement;
    }
    if (style == 3u) {
        let side = select(-1.0, 1.0, signed >= 0.0);
        clone = pixel - side * direction * displacement;
    }
    let mirrored = pixel - 2.0 * signed * normal;
    let aim = mix(clone, mirrored, uniforms.extra.z);
    if (style == 2u) {
        let other = pixel - direction * displacement;
        let aim_b = mix(other, mirrored, uniforms.extra.z);
        return unpremultiply(
            0.5 * (sample_bilinear_premultiplied(aim.x, aim.y)
                 + sample_bilinear_premultiplied(aim_b.x, aim_b.y)),
        );
    }
    return unpremultiply(sample_bilinear_premultiplied(aim.x, aim.y));
}

// Roughen edges: grows the silhouette along its own alpha gradient and styles
// the new rim. The field and coverage arithmetic follow
// `mondrian_effects::roughen_edges` in the same f32 order.
fn re_smoothstep01(value: f32) -> f32 {
    let t = clamp(value, 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

/// One octave of the roughen edges value noise: the integer octave folds into
/// the salt exactly like the CPU lattice.
fn re_value_noise(x: f32, y: f32, z: i32, salt: u32) -> f32 {
    let octave_salt = salt ^ (bitcast<u32>(z) * 0x27D4EB2Fu);
    return turbulent_value_noise(x, y, octave_salt, false);
}

fn re_fbm(u: f32, v: f32, z: i32, complexity: u32, salt: u32) -> f32 {
    var total = 0.0;
    var total_weight = 0.0;
    var amplitude = 1.0;
    var frequency = 1.0;
    for (var octave = 0u; octave < complexity; octave = octave + 1u) {
        let index = f32(octave);
        total = total
            + amplitude
                * re_value_noise(
                    u * frequency + 17.0 * index,
                    v * frequency + 31.0 * index,
                    z,
                    salt ^ (octave * 0x85EBCA6Bu),
                );
        total_weight = total_weight + amplitude;
        amplitude = amplitude * 0.5;
        frequency = frequency * 2.0;
    }
    return total / total_weight;
}

fn re_field(u: f32, v: f32, salt: u32, t: f32) -> f32 {
    let z = floor(t);
    let weight = t - z;
    let blend = weight * weight * (3.0 - 2.0 * weight);
    let base = i32(z);
    let complexity = u32(uniforms.extra.w + 0.5);
    let first = re_fbm(u, v, base, complexity, salt);
    let second = re_fbm(u, v, base + 1, complexity, salt);
    return (1.0 - blend) * first + blend * second;
}

@fragment
fn fs_roughen_edges(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = position.xy - vec2<f32>(0.5);
    let index = vec2<i32>(pixel);
    let centre = load_clamped(index);
    let border = uniforms.params.x;
    if (border <= 0.0) {
        return centre;
    }
    let left = load_clamped(index + vec2<i32>(-1, 0)).a;
    let right = load_clamped(index + vec2<i32>(1, 0)).a;
    let up = load_clamped(index + vec2<i32>(0, -1)).a;
    let down = load_clamped(index + vec2<i32>(0, 1)).a;
    let gradient_x = (right - left) * 0.5;
    let gradient_y = (down - up) * 0.5;
    let gradient = sqrt(gradient_x * gradient_x + gradient_y * gradient_y);
    if (gradient <= 1.0e-6) {
        return centre;
    }

    let feature = 100.0 * uniforms.params.w / 1000.0;
    let stretch_x = max(1.0 + uniforms.extra.x / 100.0, 0.05);
    let u = (pixel.x + uniforms.extra.y) / (feature * stretch_x);
    let v = (pixel.y + uniforms.extra.z) / feature;
    let salt = 0x8F3A2C17u ^ (u32(uniforms.aces.w + 0.5) * 0x9E3779B9u);
    var t = uniforms.aces.x / 360.0;
    if (uniforms.aces.y > 0.5) {
        let cycle = uniforms.aces.z;
        t = t - cycle * floor(t / cycle);
    }

    let field = re_field(u, v, salt, t);
    let displacement = border * (1.0 + (0.5 * (field + 1.0) - 1.0) * uniforms.params.z);
    let aim = vec2<f32>(
        pixel.x + displacement * (gradient_x / gradient),
        pixel.y + displacement * (gradient_y / gradient),
    );
    let sampled = sample_bilinear_premultiplied(aim.x, aim.y);
    let sampled_alpha = sampled.a;

    let sharpening = (uniforms.params.y - 1.0) / 9.0;
    let strength = displacement / border;
    let hardened = sampled_alpha
        + sharpening * strength * (re_smoothstep01(sampled_alpha) - sampled_alpha);
    let grown_alpha = max(centre.a, clamp(hardened, 0.0, 1.0));
    let grown = clamp(grown_alpha - centre.a, 0.0, 1.0);

    let menu = u32(uniforms.extra1.x + 0.5);
    let base = (menu - 1u) / 2u;
    var amount = grown;
    if (base == 1u) {
        let rust = re_value_noise(
            u * 3.0 + 5.0,
            v * 3.0 + 11.0,
            i32(floor(t)),
            salt ^ 0x51ED2701u,
        );
        amount = grown * (0.35 + 0.65 * (0.5 * (rust + 1.0)));
    } else if (base == 2u) {
        amount = floor(grown * 4.0 + 0.5) / 4.0;
    } else if (base == 3u) {
        amount = re_smoothstep01((grown - 0.35) / 0.30);
    }

    let final_alpha = clamp(centre.a + amount, 0.0, 1.0);
    let own = sampled.rgb / max(sampled_alpha, 1.0e-6);
    let fill = amount / max(final_alpha, 1.0e-6);
    let tint = uniforms.extra1.yzw;
    let aim_colour = select(own, tint, ((menu - 1u) % 2u) == 1u);
    let blended = final_alpha * mix(own, aim_colour, fill);
    return unpremultiply(vec4<f32>(blended, final_alpha));
}

/// Bulge: magnifies an elliptical region of the frame.
@fragment
fn fs_bulge(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = position.xy - vec2<f32>(0.5);
    let antialias = uniforms.extra.z > 0.5;
    let offsets = array<vec2<f32>, 4>(
        vec2<f32>(-0.25, -0.25),
        vec2<f32>(0.25, -0.25),
        vec2<f32>(-0.25, 0.25),
        vec2<f32>(0.25, 0.25),
    );
    var accumulated = vec4<f32>(0.0);
    var taps = 1.0;
    if (antialias) {
        taps = 4.0;
        for (var index = 0; index < 4; index = index + 1) {
            let sampled = bulge_sample_position(pixel + offsets[index]);
            accumulated += sample_bilinear_premultiplied(sampled.x, sampled.y);
        }
    } else {
        let sampled = bulge_sample_position(pixel);
        accumulated = sample_bilinear_premultiplied(sampled.x, sampled.y);
    }
    return unpremultiply(accumulated / taps);
}

/// Ghost position along the light-centre axis for one lens preset.
fn flare_ghost_position(index: i32, kind: i32) -> f32 {
    if (kind == 2) {
        let positions = array<f32, 3>(0.55, 1.15, 1.70);
        return positions[index];
    }
    if (kind == 3) {
        let positions = array<f32, 2>(0.80, 1.60);
        return positions[index];
    }
    let positions = array<f32, 5>(0.45, 0.95, 1.40, 1.85, 2.35);
    return positions[index];
}

/// Ghost radius, as a fraction of the smaller frame dimension.
fn flare_ghost_radius(index: i32, kind: i32) -> f32 {
    if (kind == 2) {
        let radii = array<f32, 3>(0.045, 0.024, 0.080);
        return radii[index];
    }
    if (kind == 3) {
        let radii = array<f32, 2>(0.120, 0.180);
        return radii[index];
    }
    let radii = array<f32, 5>(0.030, 0.016, 0.055, 0.022, 0.070);
    return radii[index];
}

/// Ghost tint for one lens preset.
fn flare_ghost_tint(index: i32, kind: i32) -> vec3<f32> {
    if (kind == 2) {
        let tints = array<vec3<f32>, 3>(
            vec3<f32>(1.00, 0.75, 0.35),
            vec3<f32>(1.00, 0.60, 0.25),
            vec3<f32>(0.95, 0.55, 0.30),
        );
        return tints[index];
    }
    if (kind == 3) {
        let tints = array<vec3<f32>, 2>(
            vec3<f32>(0.85, 0.85, 1.00),
            vec3<f32>(0.70, 0.80, 1.00),
        );
        return tints[index];
    }
    let tints = array<vec3<f32>, 5>(
        vec3<f32>(0.55, 0.70, 1.00),
        vec3<f32>(0.70, 0.85, 1.00),
        vec3<f32>(0.45, 0.75, 0.95),
        vec3<f32>(0.80, 0.90, 1.00),
        vec3<f32>(0.35, 0.55, 0.90),
    );
    return tints[index];
}

/// Number of ghosts one lens preset draws.
fn flare_ghost_count(kind: i32) -> i32 {
    if (kind == 2) {
        return 3;
    }
    if (kind == 3) {
        return 2;
    }
    return 5;
}

/// Light emitted by the flare at one pixel, in linear light.
fn flare_emission(coordinate: vec2<f32>) -> vec3<f32> {
    let dims = uniforms.size.xy;
    if (dims.x <= 0.0 || dims.y <= 0.0) {
        return vec3<f32>(0.0);
    }
    let scale = min(dims.x, dims.y);
    let frame_centre = dims * 0.5;
    let light = uniforms.params.xy;
    let kind = i32(round(uniforms.extra.x));

    var core_radius = 0.045;
    var core_tint = vec3<f32>(0.95, 0.97, 1.00);
    var streak_length = 0.35;
    var streak_thickness = 0.012;
    if (kind == 2) {
        core_radius = 0.060;
        core_tint = vec3<f32>(1.00, 0.92, 0.78);
        streak_length = 0.25;
        streak_thickness = 0.008;
    } else if (kind == 3) {
        core_radius = 0.035;
        core_tint = vec3<f32>(1.00, 0.96, 0.90);
        streak_length = 0.55;
        streak_thickness = 0.010;
    }

    var emission = vec3<f32>(0.0);

    let core = exp(-0.5 * pow(length(coordinate - light) / max(core_radius * scale, 1.0e-6), 2.0));
    emission += core_tint * core;

    let across = abs(coordinate.y - light.y) / max(streak_thickness * scale, 1.0e-6);
    let along = abs(coordinate.x - light.x) / max(streak_length * dims.x, 1.0e-6);
    if (across < 4.0 && along < 1.0) {
        let streak = exp(-0.5 * across * across) * pow(1.0 - along, 2.0);
        emission += core_tint * streak * 0.85;
    }

    let axis = light - frame_centre;
    let count = flare_ghost_count(kind);
    for (var index = 0; index < 5; index = index + 1) {
        if (index >= count) {
            break;
        }
        let position = flare_ghost_position(index, kind);
        let ghost_centre = frame_centre + axis * (position - 1.0);
        let radius = flare_ghost_radius(index, kind) * scale;
        let separation = length(coordinate - ghost_centre);
        if (separation >= radius) {
            continue;
        }
        let normalized = separation / max(radius, 1.0e-6);
        let disc = 1.0 - smoothstep(0.6, 1.0, normalized);
        emission += flare_ghost_tint(index, kind) * disc * 0.35;
    }

    return emission;
}

/// Lens flare: adds camera flare light over the source frame.
fn lens_half_extent(direction: u32) -> f32 {
    if (direction == 1u) {
        return uniforms.size.x * 0.5;
    }
    if (direction == 2u) {
        return uniforms.size.y * 0.5;
    }
    return length(uniforms.size.xy) * 0.5;
}

fn lens_map_radius(radius: f32, focal: f32, invert: bool) -> f32 {
    if (invert) {
        return focal * tan(radius / focal);
    }
    return focal * atan(radius / focal);
}

fn lens_resize_scale(focal: f32, direction: u32, resize: u32, invert: bool) -> f32 {
    if (resize == 1u) {
        return 1.0;
    }
    let corner = length(uniforms.size.xy * 0.5);
    let mapped = lens_map_radius(corner, focal, invert);
    if (mapped <= 1.0e-9) {
        return 1.0;
    }
    let gain = corner / mapped;
    if (resize == 2u) {
        return gain;
    }
    if (resize == 3u) {
        return mapped / corner;
    }
    return max(gain, 1.0);
}

fn lens_sample_position(column: f32, row: f32, focal: f32, scale: f32, invert: bool) -> vec2<f32> {
    let centre = uniforms.params.xy;
    let delta = vec2<f32>(column, row) - centre;
    let radius = length(delta);
    if (radius <= 1.0e-9) {
        return centre;
    }
    let mapped = lens_map_radius(radius, focal, invert) * scale;
    return centre + delta * (mapped / radius);
}

fn ripple_displacement(distance: f32, radius: f32) -> f32 {
    let normalized = distance / radius;
    let envelope = 1.0 - normalized * normalized;
    let wavelength = max(uniforms.extra.x, 1.0e-6);
    let angle = 6.283185307179586 * (distance / wavelength - uniforms.extra.z);
    var wave = sin(angle);
    if (uniforms.params.w < 1.5) {
        wave = 0.5 + 0.5 * wave;
    }
    return uniforms.extra.y * envelope * envelope * wave;
}

@fragment
fn fs_ripple(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let centre = uniforms.params.xy;
    let radius = uniforms.params.z * min(uniforms.size.x, uniforms.size.y);
    if (uniforms.extra.y <= 1.0e-6 || radius <= 0.0) {
        return load_clamped(pixel);
    }
    let delta = vec2<f32>(f32(pixel.x), f32(pixel.y)) - centre;
    let distance = length(delta);
    if (distance <= 0.0 || distance >= radius) {
        return unpremultiply(premultiply(load_clamped(pixel)));
    }
    let displacement = ripple_displacement(distance, radius);
    let scale = (distance + displacement) / distance;
    let sample = centre + delta * scale;
    return unpremultiply(sample_bilinear_premultiplied(sample.x, sample.y));
}

@fragment
fn fs_flip(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let centre = uniforms.params.xy;
    let weight = clamp(uniforms.params.z, 0.0, 1.0);
    let axis = uniforms.params.w;
    let column = f32(pixel.x);
    let row = f32(pixel.y);
    var sample_x = column;
    var sample_y = row;
    if (axis > 1.5 && axis < 2.5) {
        sample_x = 2.0 * centre.x - column;
    } else if (axis >= 2.5) {
        sample_x = 2.0 * centre.x - column;
        sample_y = 2.0 * centre.y - row;
    } else {
        sample_y = 2.0 * centre.y - row;
    }
    let flipped = sample_bilinear_premultiplied(sample_x, sample_y);
    let original = premultiply(load_clamped(pixel));
    let mixed = original * (1.0 - weight) + flipped * weight;
    return unpremultiply(mixed);
}

fn wave_warp_smoothstep01(value: f32) -> f32 {
    let clamped = clamp(value, 0.0, 1.0);
    return clamped * clamped * (3.0 - 2.0 * clamped);
}

fn wave_warp_noise_unit(cell: i32) -> f32 {
    let mixed = bitcast<u32>(cell) * 2654435761u;
    let rotated = ((mixed << 13u) | (mixed >> 19u)) ^ 0x9e3779b9u;
    return f32(rotated >> 8u) / 16777215.0;
}

fn wave_warp_value(wave_type: u32, turns: f32) -> f32 {
    let cell = floor(turns);
    let fraction = turns - cell;
    if (wave_type == 0u) {
        return sin(6.283185307179586 * fraction);
    }
    if (wave_type == 1u) {
        if (fraction < 0.5) {
            return 1.0;
        }
        return -1.0;
    }
    if (wave_type == 2u) {
        return 1.0 - 4.0 * abs(fraction - 0.5);
    }
    if (wave_type == 3u) {
        return 2.0 * fraction - 1.0;
    }
    if (wave_type == 4u) {
        let offset = 2.0 * fraction - 1.0;
        return 2.0 * sqrt(max(1.0 - offset * offset, 0.0)) - 1.0;
    }
    if (wave_type == 5u) {
        let offset = 2.0 * fraction - 1.0;
        return sqrt(max(1.0 - offset * offset, 0.0));
    }
    if (wave_type == 6u) {
        let offset = 2.0 * fraction - 1.0;
        return 1.0 - 2.0 * sqrt(max(1.0 - offset * offset, 0.0));
    }
    if (wave_type == 7u) {
        return 2.0 * wave_warp_noise_unit(i32(cell)) - 1.0;
    }
    let left = wave_warp_noise_unit(i32(cell));
    let right = wave_warp_noise_unit(i32(cell) + 1);
    return 2.0 * (left + (right - left) * wave_warp_smoothstep01(fraction)) - 1.0;
}

fn wave_warp_pin_damping(pin: u32, coord: vec2<f32>) -> f32 {
    let dims = vec2<f32>(frame_dims());
    let normalized = (coord + vec2<f32>(0.5, 0.5)) / dims;
    let margin = 0.2;
    let left = wave_warp_smoothstep01(normalized.x / margin);
    let right = wave_warp_smoothstep01((1.0 - normalized.x) / margin);
    let top = wave_warp_smoothstep01(normalized.y / margin);
    let bottom = wave_warp_smoothstep01((1.0 - normalized.y) / margin);
    if (pin == 0u) {
        return 1.0;
    }
    if (pin == 1u) {
        return min(min(left, right), min(top, bottom));
    }
    if (pin == 2u) {
        let centre = 0.5 * (dims - vec2<f32>(1.0, 1.0));
        let radius = 0.25 * min(dims.x, dims.y);
        return wave_warp_smoothstep01(length(coord - centre) / radius);
    }
    if (pin == 3u) {
        return left;
    }
    if (pin == 4u) {
        return top;
    }
    if (pin == 5u) {
        return right;
    }
    if (pin == 6u) {
        return bottom;
    }
    if (pin == 7u) {
        return min(top, bottom);
    }
    return min(left, right);
}

@fragment
fn fs_wave_warp(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let crest = uniforms.params.x;
    if (abs(crest) <= 1.0e-9) {
        return load_clamped(pixel);
    }
    let wavelength = max(uniforms.params.y, 1.0e-6);
    let direction = uniforms.params.z;
    let phase = uniforms.params.w;
    let axis = vec2<f32>(sin(direction), -cos(direction));
    let wave_type = u32(uniforms.extra.x + 0.5);
    let pin = u32(uniforms.extra.y + 0.5);
    let samples = max(u32(uniforms.extra.z + 0.5), 1u);
    let step = 1.0 / f32(samples);
    let origin = position.xy - vec2<f32>(0.5, 0.5);
    var accumulated = vec4<f32>(0.0);
    for (var sample_row = 0u; sample_row < samples; sample_row = sample_row + 1u) {
        let offset_y = (f32(sample_row) + 0.5) * step - 0.5;
        for (var sample_column = 0u; sample_column < samples; sample_column = sample_column + 1u) {
            let offset_x = (f32(sample_column) + 0.5) * step - 0.5;
            let coord = origin + vec2<f32>(offset_x, offset_y);
            let along = dot(coord, axis);
            let damping = wave_warp_pin_damping(pin, coord);
            let displacement =
                crest * wave_warp_value(wave_type, along / wavelength - phase) * damping;
            let sample = coord + axis * displacement;
            accumulated = accumulated + sample_bilinear_premultiplied(sample.x, sample.y);
        }
    }
    return unpremultiply(accumulated * (step * step));
}

@fragment
fn fs_transform(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let samples = max(u32(uniforms.extra.w + 0.5), 1u);
    let step = 1.0 / f32(samples);
    let opacity = uniforms.extra.z;
    // `position.xy` is index + 0.5, so subtracting the half texel yields the
    // continuous pixel-centre coordinates the inverse matrix expects.
    let p = position.xy - vec2<f32>(0.5, 0.5);
    let c = 0.5 * (uniforms.size.xy - vec2<f32>(1.0, 1.0));
    let origin = p - c;
    var accumulated = vec4<f32>(0.0);
    for (var sample_row = 0u; sample_row < samples; sample_row = sample_row + 1u) {
        let offset_y = (f32(sample_row) + 0.5) * step - 0.5;
        for (var sample_column = 0u; sample_column < samples; sample_column = sample_column + 1u) {
            let offset_x = (f32(sample_column) + 0.5) * step - 0.5;
            let v = origin + vec2<f32>(offset_x, offset_y);
            let sample_x =
                uniforms.params.x * v.x + uniforms.params.y * v.y + uniforms.params.z + c.x;
            let sample_y =
                uniforms.params.w * v.x + uniforms.extra.x * v.y + uniforms.extra.y + c.y;
            accumulated = accumulated + sample_bilinear_premultiplied(sample_x, sample_y);
        }
    }
    return unpremultiply(accumulated * (step * step) * opacity);
}

@fragment
fn fs_corner_pin(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    // `position.xy` is index + 0.5, so subtracting the half texel yields the
    // continuous pixel-centre coordinates the inverse homography expects.
    let p = position.xy - vec2<f32>(0.5, 0.5);
    let denom = max(uniforms.size.xy - vec2<f32>(1.0, 1.0), vec2<f32>(1.0, 1.0));
    let d = p / denom;
    // `params` holds [i00, i01, i02, i10] and `extra` holds
    // [i11, i12, i20, i21]; `i22` is normalized to one.
    let third = uniforms.extra.z * d.x + uniforms.extra.w * d.y + 1.0;
    if (abs(third) <= 1.0e-12) {
        return vec4<f32>(0.0);
    }
    let s = vec2<f32>(
        (uniforms.params.x * d.x + uniforms.params.y * d.y + uniforms.params.z) / third,
        (uniforms.params.w * d.x + uniforms.extra.x * d.y + uniforms.extra.y) / third,
    );
    if (s.x < -1.0e-6 || s.x > 1.0 + 1.0e-6 || s.y < -1.0e-6 || s.y > 1.0 + 1.0e-6) {
        return vec4<f32>(0.0);
    }
    // Fold the denormalisation back into the numerator and sample in source
    // pixel space directly. Reconstructing `s * denom` costs a second f32
    // rounding of about one micro-pixel, which is enough for a fully
    // transparent pixel to pick up a sliver of its neighbour and unpremultiply
    // that sliver into a visible colour.
    let sample = vec2<f32>(
        (uniforms.params.x * p.x
            + uniforms.params.y * p.y * (denom.x / denom.y)
            + uniforms.params.z * denom.x)
            / third,
        (uniforms.params.w * p.x * (denom.y / denom.x)
            + uniforms.extra.x * p.y
            + uniforms.extra.y * denom.y)
            / third,
    );
    return unpremultiply(sample_bilinear_premultiplied(sample.x, sample.y));
}

@fragment
fn fs_stabilization_warp(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    if uniforms.params.x == 0.0 {
        return vec4(0.0);
    }
    let size = uniforms.size.xy;
    let center = size * 0.5;
    let offset = uniforms.params.yz * size;
    let source_center = (position.xy - center) * uniforms.params.x + center + offset;
    let epsilon = size * 1.0e-6;
    if !(all(source_center >= -epsilon) && all(source_center <= size + epsilon)) {
        return vec4(0.0);
    }
    let p = source_center - vec2(0.5);
    return unpremultiply(sample_bilinear_premultiplied(p.x, p.y));
}

// The turbulent displace field. The hash, the octave sum and the displacement
// formulas are transcribed from `mondrian_effects::turbulent_displace` in the
// same f32 arithmetic order, because a single different rounding of the field
// is amplified by the pixel-scale displacement.
fn turbulent_hash(x: u32, y: u32, salt: u32) -> u32 {
    var hash = x * 0x9E3779B9u ^ y * 0x85EBCA6Bu ^ salt;
    hash = hash ^ (hash >> 16u);
    hash = hash * 0x7FEB352Du;
    hash = hash ^ (hash >> 15u);
    hash = hash * 0x846CA68Bu;
    return hash ^ (hash >> 16u);
}

fn turbulent_sample_value(hash: u32) -> f32 {
    let bits = (hash >> 8u) & 0xFFFFu;
    return f32(bits) / 65535.0 * 2.0 - 1.0;
}

fn turbulent_weight(t: f32, smoother: bool) -> f32 {
    if (smoother) {
        return t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
    }
    return t * t * (3.0 - 2.0 * t);
}

fn turbulent_value_noise(x: f32, y: f32, salt: u32, smoother: bool) -> f32 {
    let cell_x = floor(x);
    let cell_y = floor(y);
    let fraction_x = x - cell_x;
    let fraction_y = y - cell_y;
    let weight_x = turbulent_weight(fraction_x, smoother);
    let weight_y = turbulent_weight(fraction_y, smoother);
    let x0 = bitcast<u32>(i32(cell_x));
    let y0 = bitcast<u32>(i32(cell_y));
    let x1 = bitcast<u32>(i32(cell_x) + 1);
    let y1 = bitcast<u32>(i32(cell_y) + 1);
    let top_left = turbulent_sample_value(turbulent_hash(x0, y0, salt));
    let top_right = turbulent_sample_value(turbulent_hash(x1, y0, salt));
    let bottom_left = turbulent_sample_value(turbulent_hash(x0, y1, salt));
    let bottom_right = turbulent_sample_value(turbulent_hash(x1, y1, salt));
    let top = top_left + (top_right - top_left) * weight_x;
    let bottom = bottom_left + (bottom_right - bottom_left) * weight_x;
    return top + (bottom - top) * weight_y;
}

fn turbulent_field(u: f32, v: f32, salt: u32, complexity: u32, smoother: bool) -> f32 {
    var octaves = max(complexity, 1u);
    if (smoother) {
        octaves = max(complexity / 2u, 1u);
    }
    var total = 0.0;
    var total_weight = 0.0;
    var amplitude = 0.5;
    var frequency = 1.0;
    for (var octave = 0u; octave < octaves; octave = octave + 1u) {
        let octave_salt = salt ^ (octave * 0x9E3779B9u);
        total = total
            + amplitude * turbulent_value_noise(u * frequency, v * frequency, octave_salt, smoother);
        total_weight = total_weight + amplitude;
        frequency = frequency * 2.0;
        amplitude = amplitude * 0.5;
    }
    return total / total_weight;
}

fn turbulent_smoothstep01(value: f32) -> f32 {
    let t = clamp(value, 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

fn turbulent_pin_damping(pin: u32, coord: vec2<f32>) -> f32 {
    let dims = vec2<f32>(frame_dims());
    let normalized = (coord + vec2<f32>(0.5, 0.5)) / dims;
    let margin = 0.2;
    let left = turbulent_smoothstep01(normalized.x / margin);
    let right = turbulent_smoothstep01((1.0 - normalized.x) / margin);
    let top = turbulent_smoothstep01(normalized.y / margin);
    let bottom = turbulent_smoothstep01((1.0 - normalized.y) / margin);
    if (pin == 0u) {
        return 1.0;
    }
    if (pin == 1u) {
        return min(min(left, right), min(top, bottom));
    }
    if (pin == 2u) {
        let centre = 0.5 * (dims - vec2<f32>(1.0, 1.0));
        let radius = 0.25 * min(dims.x, dims.y);
        return turbulent_smoothstep01(length(coord - centre) / radius);
    }
    if (pin == 3u) {
        return left;
    }
    if (pin == 4u) {
        return top;
    }
    if (pin == 5u) {
        return right;
    }
    if (pin == 6u) {
        return bottom;
    }
    if (pin == 7u) {
        return min(top, bottom);
    }
    return min(left, right);
}

// Reflect one coordinate about the frame edges, applied once.
fn turbulent_mirror(value: f32, extent: f32) -> f32 {
    if (value < 0.0) {
        return -value;
    }
    if (value > extent) {
        return 2.0 * extent - value;
    }
    return value;
}

struct TurbulentField {
    kind: u32,
    amount: f32,
    size_: f32,
    offset: vec2<f32>,
    evolution: vec2<f32>,
    salt: u32,
    complexity: u32,
    smoother: bool,
    centre: vec2<f32>,
    pin: u32,
};

fn turbulent_domain(field: TurbulentField, coord: vec2<f32>) -> vec2<f32> {
    return (coord - field.offset) / field.size_ + field.evolution;
}

fn turbulent_eval(field: TurbulentField, u: f32, v: f32) -> f32 {
    return turbulent_field(u, v, field.salt, field.complexity, field.smoother);
}

fn turbulent_displacement(field: TurbulentField, coord: vec2<f32>) -> vec2<f32> {
    let uv = turbulent_domain(field, coord);
    let u = uv.x;
    let v = uv.y;
    if (field.kind == 0u || field.kind == 3u) {
        // The gradient of the field in domain units, so the warp follows the
        // contour of the noise instead of stretching along one axis. The
        // quotient is not multiplied by `size_`: one domain unit is `size_`
        // pixels wide, and scaling by it would turn the default grade into a
        // thousands-of-pixels smear instead of the tens `amount` promises.
        let h = 0.001;
        let difference_x = turbulent_eval(field, u + h, v) - turbulent_eval(field, u - h, v);
        let difference_y = turbulent_eval(field, u, v + h) - turbulent_eval(field, u, v - h);
        return vec2<f32>(
            field.amount * 0.5 * difference_x / (2.0 * h),
            field.amount * 0.5 * difference_y / (2.0 * h),
        );
    }
    if (field.kind == 1u || field.kind == 4u) {
        let radial = (coord - field.centre) / max(length(coord - field.centre), 1.0e-6);
        return radial * field.amount * turbulent_eval(field, u, v);
    }
    if (field.kind == 2u || field.kind == 5u) {
        let radial = (coord - field.centre) / max(length(coord - field.centre), 1.0e-6);
        let value = turbulent_eval(field, u, v);
        return vec2<f32>(-radial.y * field.amount * value, radial.x * field.amount * value);
    }
    if (field.kind == 6u) {
        return vec2<f32>(0.0, field.amount * turbulent_eval(field, u, v));
    }
    if (field.kind == 7u) {
        return vec2<f32>(field.amount * turbulent_eval(field, u, v), 0.0);
    }
    return vec2<f32>(
        field.amount * turbulent_eval(field, u, v),
        field.amount * turbulent_eval(field, u + 5.2, v + 1.3),
    );
}

@fragment
fn fs_turbulent_displace(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let amount = uniforms.params.x;
    if (amount == 0.0) {
        return load_clamped(pixel);
    }
    let dims = vec2<f32>(frame_dims());
    // `position.xy` is index + 0.5, so subtracting the half texel yields the
    // continuous pixel-centre coordinates the field is defined on.
    let p = position.xy - vec2<f32>(0.5, 0.5);
    let evolution = uniforms.extra.x;
    let cycle = uniforms.extra.z;
    var evolution_offset = vec2<f32>(evolution * 2.0, evolution * 0.618);
    if (cycle > 0.0) {
        let theta = 6.283185307179586 * evolution * cycle;
        evolution_offset = vec2<f32>(cos(theta), sin(theta));
    }
    let kind = u32(uniforms.aces.x + 0.5);
    let field = TurbulentField(
        kind,
        amount,
        uniforms.params.y,
        uniforms.params.zw,
        evolution_offset,
        0x85EBCA6Bu ^ u32(uniforms.aces.y + 0.5),
        u32(uniforms.extra.y + 0.5),
        kind == 3u || kind == 4u || kind == 5u,
        0.5 * (dims - vec2<f32>(1.0, 1.0)),
        u32(uniforms.extra.w + 0.5),
    );
    let samples = max(u32(uniforms.aces.w + 0.5), 1u);
    let step = 1.0 / f32(samples);
    let resize_layer = uniforms.aces.z;
    var accumulated = vec4<f32>(0.0);
    for (var sample_row = 0u; sample_row < samples; sample_row = sample_row + 1u) {
        let offset_y = (f32(sample_row) + 0.5) * step - 0.5;
        for (var sample_column = 0u; sample_column < samples; sample_column = sample_column + 1u) {
            let offset_x = (f32(sample_column) + 0.5) * step - 0.5;
            let coord = p + vec2<f32>(offset_x, offset_y);
            let damping = turbulent_pin_damping(field.pin, coord);
            let warped = coord + turbulent_displacement(field, coord) * damping;
            let clamped = sample_bilinear_premultiplied(warped.x, warped.y);
            var sample = clamped;
            if (resize_layer > 0.0) {
                let mirrored_target = vec2<f32>(
                    turbulent_mirror(warped.x, dims.x - 1.0),
                    turbulent_mirror(warped.y, dims.y - 1.0),
                );
                let mirrored =
                    sample_bilinear_premultiplied(mirrored_target.x, mirrored_target.y);
                if (resize_layer >= 1.0) {
                    sample = mirrored;
                } else {
                    sample = mix(clamped, mirrored, resize_layer);
                }
            }
            accumulated = accumulated + sample;
        }
    }
    return unpremultiply(accumulated * (step * step));
}

@fragment
fn fs_lens_distortion(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let original = load_clamped(pixel);
    let field_of_view = uniforms.params.z;
    if (field_of_view <= 1.0e-6) {
        return original;
    }
    let direction = u32(uniforms.extra.x + 0.5);
    let resize = u32(uniforms.extra.y + 0.5);
    let invert = uniforms.params.w > 0.5;
    let half_extent = lens_half_extent(direction);
    let half_angle = field_of_view * 3.141592653589793 / 360.0;
    let focal = half_extent / tan(half_angle);
    let scale = lens_resize_scale(focal, direction, resize, invert);
    let base = position.xy - vec2<f32>(0.5);
    let taps: i32 = select(1, 2, uniforms.extra.z > 0.5);
    let step = 1.0 / f32(taps);
    var accumulated = vec4<f32>(0.0);
    for (var sub_y = 0; sub_y < taps; sub_y = sub_y + 1) {
        for (var sub_x = 0; sub_x < taps; sub_x = sub_x + 1) {
            let offset = (vec2<f32>(f32(sub_x) + 0.5, f32(sub_y) + 0.5)) * step - vec2<f32>(0.5);
            let destination = base + offset;
            let source = lens_sample_position(destination.x, destination.y, focal, scale, invert);
            accumulated += sample_bilinear_premultiplied(source.x, source.y);
        }
    }
    return unpremultiply(accumulated / f32(taps * taps));
}
@fragment
fn fs_chromatic_aberration_removal(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = floor(position.xy);
    let original = load_clamped(vec2<i32>(pixel));
    let extent = uniforms.size.xy;
    let amounts = uniforms.params.zw;
    if (any(extent < vec2<f32>(2.0)) || all(abs(amounts) <= vec2<f32>(1.0e-6)) || !(original.a > 0.0)) {
        return original;
    }

    let centre = uniforms.params.xy * extent - vec2<f32>(0.5);
    let delta = pixel - centre;
    let distance = length(delta);
    if (distance == 0.0) {
        return original;
    }
    let edges = max(abs(centre), abs(extent - vec2<f32>(1.0) - centre));
    let radius = max(max(edges.x, edges.y), 1.0);
    let direction = delta / distance;
    let weight = 1.0 + uniforms.extra.x / 10.0 * min(distance / radius, 1.0);
    let shift = dot(amounts, direction * direction) / radius * weight;
    if (shift == 0.0) {
        return original;
    }
    let red_position = centre + delta * max(1.0 + shift, 0.25);
    let blue_position = centre + delta * max(1.0 - shift, 0.25);
    let red_sample = sample_bilinear_premultiplied(red_position.x, red_position.y);
    let blue_sample = sample_bilinear_premultiplied(blue_position.x, blue_position.y);
    var result = original;
    if (red_sample.a > 0.0) {
        result.r = red_sample.r / red_sample.a;
    }
    if (blue_sample.a > 0.0) {
        result.b = blue_sample.b / blue_sample.a;
    }
    return result;
}


// The deinterlace pass keeps the retained even rows and rebuilds each odd row
// from the even rows above and below it. Tap `k` reaches `2k - 1` rows away and
// weighs `1 / (2k - 1)`, matching the CPU kernel exactly. `params` is
// `[softness, taps, 0, 0]`.
// The guide value of one straight sample. The CPU kernel treats a sample with
// no coverage as a zero guide, so the shader does the same.
fn watercolor_guide(sample: vec4<f32>, channel: f32) -> f32 {
    let alpha = clamp(sample.a, 0.0, 1.0);
    if (alpha <= 0.0) {
        return 0.0;
    }
    let tag = i32(round(channel));
    if (tag <= 0) {
        return 0.2126 * sample.r + 0.7152 * sample.g + 0.0722 * sample.b;
    }
    if (tag == 1) {
        return sample.r;
    }
    if (tag == 2) {
        return sample.g;
    }
    return sample.b;
}

// A guide-gated diffusion over the authored square window. Tap weights are
// `1 / (1 + d^2)` times `1 / (1 + (delta guide / edge scale)^2)` and the
// diffusion is mixed over the centre by the authored smoothness, exactly like
// the CPU kernel. `params` is `[channel tag, radius, edge scale, smoothness]`.
// One separable tent pass over `params.x` pixels; `axis` is 0 for rows and 1
// for columns. The weights are `1 / (1 + d^2)`, premultiplied, then normalised.
fn abstraction_blur(pixel: vec2<i32>, axis: f32) -> vec4<f32> {
    let radius = i32(round(uniforms.params.x));
    if (radius <= 0) {
        return load_clamped(pixel);
    }
    var sum = vec4<f32>(0.0);
    var weight_sum = 0.0;
    for (var offset = -radius; offset <= radius; offset = offset + 1) {
        var at = pixel;
        if (axis < 0.5) {
            at.x = at.x + offset;
        } else {
            at.y = at.y + offset;
        }
        let weight = 1.0 / (1.0 + f32(offset * offset));
        sum += premultiply(load_clamped(at)) * weight;
        weight_sum += weight;
    }
    if (weight_sum <= 0.0) {
        return vec4<f32>(0.0);
    }
    return unpremultiply(sum / weight_sum);
}

fn abstraction_luma(sample: vec4<f32>) -> f32 {
    return 0.2126 * sample.r + 0.7152 * sample.g + 0.0722 * sample.b;
}

@fragment
fn fs_abstraction_horizontal(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return abstraction_blur(vec2<i32>(floor(position.xy)), 0.0);
}

@fragment
fn fs_abstraction_vertical(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return abstraction_blur(vec2<i32>(floor(position.xy)), 1.0);
}

// `params` is `[radius, bins, iterations, quantize control]`, `extra` is
// `[smoothness, softness, quantize flag, edge control]` and `aces` is
// `[draw edges, edge strength, edge threshold, 0]`.
@fragment
fn fs_abstraction(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let centre = load_clamped(pixel);
    let alpha = clamp(centre.a, 0.0, 1.0);
    if (alpha <= 0.0) {
        return vec4<f32>(0.0);
    }
    var result = centre.rgb;
    if (uniforms.extra.z > 0.5) {
        let bins = uniforms.params.y;
        let iterations = i32(round(uniforms.params.z));
        let control = uniforms.params.w;
        var quantised = clamp(centre.rgb, vec3<f32>(0.0), vec3<f32>(1.0));
        for (var step = 0; step < iterations; step = step + 1) {
            let snapped = floor(quantised * bins + vec3<f32>(0.5)) / bins;
            quantised = quantised + (snapped - quantised) * control;
        }
        result = result + (quantised - result) * uniforms.extra.x;
        result = result + (centre.rgb - result) * uniforms.extra.y;
    }
    if (uniforms.aces.x > 0.5) {
        let left = load_clamped(pixel + vec2<i32>(-1, 0));
        let right = load_clamped(pixel + vec2<i32>(1, 0));
        let above = load_clamped(pixel + vec2<i32>(0, -1));
        let below = load_clamped(pixel + vec2<i32>(0, 1));
        let gradient_x = abstraction_luma(right) - abstraction_luma(left);
        let gradient_y = abstraction_luma(below) - abstraction_luma(above);
        let magnitude = abs(gradient_x) + abs(gradient_y);
        let mask = smoothstep(uniforms.aces.z, uniforms.aces.z + 0.1, magnitude);
        let darken = clamp(uniforms.aces.y * mask, 0.0, 1.0) * uniforms.extra.w;
        result = result * (1.0 - darken);
    }
    return vec4<f32>(result, alpha);
}

// The cartoon pre-blur is abstraction's separable tent, but the cartoon
// kernel reads the authored radius alone: `params` is `[radius, steps,
// smoothness, detail threshold]` and only `params.x` is meaningful here.
// One separable tent pass over `params.x` pixels; `axis` is 0 for rows and 1
// for columns. The weights are `1 / (1 + d^2)`, premultiplied, then normalised.
fn cartoon_tent(pixel: vec2<i32>, axis: f32) -> vec4<f32> {
    let radius = i32(round(uniforms.params.x));
    if (radius <= 0) {
        return load_clamped(pixel);
    }
    var sum = vec4<f32>(0.0);
    var weight_sum = 0.0;
    for (var offset = -radius; offset <= radius; offset = offset + 1) {
        var at = pixel;
        if (axis < 0.5) {
            at.x = at.x + offset;
        } else {
            at.y = at.y + offset;
        }
        let weight = 1.0 / (1.0 + f32(offset * offset));
        sum += premultiply(load_clamped(at)) * weight;
        weight_sum += weight;
    }
    if (weight_sum <= 0.0) {
        return vec4<f32>(0.0);
    }
    return unpremultiply(sum / weight_sum);
}

@fragment
fn fs_cartoon_horizontal(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return cartoon_tent(vec2<i32>(floor(position.xy)), 0.0);
}

@fragment
fn fs_cartoon_vertical(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return cartoon_tent(vec2<i32>(floor(position.xy)), 1.0);
}

// The film look bloom plane is the CPU kernel's highlight extraction: the
// straight colour of each texel, scaled by the smoothstep highlight energy.
// `.rgb` is the energy-weighted colour and `.w` the energy itself. Unlike the
// cartoon tent this plane is never premultiplied, because the combine divides
// `.rgb` by `.w` instead of un-premultiplying by alpha.
fn film_look_extract(pixel: vec2<i32>) -> vec4<f32> {
    let source = unpremultiply(load_clamped(pixel));
    let luma = dot(source.rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
    let energy = smoothstep(0.6, 1.2, luma);
    return vec4<f32>(source.rgb * energy, energy);
}

fn film_look_radius() -> i32 {
    return i32(round(uniforms.extra.z));
}

// Horizontal pass: extract and blur along the rows, writing the plane.
@fragment
fn fs_film_look_horizontal(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let radius = film_look_radius();
    if (radius <= 0) {
        return film_look_extract(pixel);
    }
    var sum = vec4<f32>(0.0);
    var weight_sum = 0.0;
    for (var offset = -radius; offset <= radius; offset = offset + 1) {
        let weight = 1.0 / (1.0 + f32(offset * offset));
        sum += film_look_extract(pixel + vec2<i32>(offset, 0)) * weight;
        weight_sum += weight;
    }
    return sum / weight_sum;
}

// Vertical pass: blur the already-extracted plane along the columns. The plane
// is averaged as-is; both `.rgb` and `.w` are weighted, exactly like the CPU.
@fragment
fn fs_film_look_vertical(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let radius = film_look_radius();
    if (radius <= 0) {
        return load_clamped(pixel);
    }
    var sum = vec4<f32>(0.0);
    var weight_sum = 0.0;
    for (var offset = -radius; offset <= radius; offset = offset + 1) {
        let weight = 1.0 / (1.0 + f32(offset * offset));
        sum += load_clamped(pixel + vec2<i32>(0, offset)) * weight;
        weight_sum += weight;
    }
    return sum / weight_sum;
}

// One bilinear read in pixel coordinates, clamped to the frame edge. The CPU
// kernel samples the straight-alpha texels directly, so the shader does too.
fn highlight_bilinear(pixel: vec2<i32>, offset: vec2<f32>) -> vec3<f32> {
    let dims = frame_dims();
    let last = vec2<f32>(f32(dims.x - 1), f32(dims.y - 1));
    let point = clamp(vec2<f32>(pixel) + vec2<f32>(0.5) + offset, vec2<f32>(0.0), last);
    let base = floor(point);
    let fraction = point - base;
    let left = i32(base.x);
    let top = i32(base.y);
    let right = min(left + 1, dims.x - 1);
    let bottom = min(top + 1, dims.y - 1);
    let top_left = load_clamped(vec2<i32>(left, top)).rgb;
    let top_right = load_clamped(vec2<i32>(right, top)).rgb;
    let bottom_left = load_clamped(vec2<i32>(left, bottom)).rgb;
    let bottom_right = load_clamped(vec2<i32>(right, bottom)).rgb;
    let upper = top_left + (top_right - top_left) * fraction.x;
    let lower = bottom_left + (bottom_right - bottom_left) * fraction.x;
    return upper + (lower - upper) * fraction.y;
}

// `params` is `[alpha_scale, low, high, length_px]`, `extra` is
// `[cos angle, sin angle, curve, merge]`, `aces` is
// `[red scale, green scale, blue scale, colour scale]` and `extra1.x` is the
// sample count. Every sample is a bilinear read along the authored ray, gated by
// the threshold window and weighted by the distance falloff, matching the CPU
// kernel.
@fragment
fn fs_highlight(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let base = load_clamped(pixel);
    if (base.a <= 0.0) {
        return vec4<f32>(0.0);
    }
    let points = max(i32(round(uniforms.extra1.x)), 1);
    let length_px = uniforms.params.w;
    let low = uniforms.params.y;
    let high = max(uniforms.params.z, low + 0.0001);
    let direction = vec2<f32>(uniforms.extra.x, uniforms.extra.y);
    let scale = vec3<f32>(uniforms.aces.x, uniforms.aces.y, uniforms.aces.z) * uniforms.aces.w;
    var accumulated = vec3<f32>(0.0);
    var coverage = 0.0;
    for (var sample = 1; sample <= points; sample = sample + 1) {
        let t = f32(sample) / f32(points);
        let read = highlight_bilinear(pixel, direction * (length_px * t));
        let luma = 0.2126 * read.r + 0.7152 * read.g + 0.0722 * read.b;
        let ramp = clamp((luma - low) / (high - low), 0.0, 1.0);
        let highlight = ramp * ramp * (3.0 - 2.0 * ramp);
        let weight = pow(highlight, uniforms.extra.z) * (1.0 - 0.5 * t);
        accumulated = accumulated + read * weight * scale;
        coverage = max(coverage, weight);
    }
    let average = 1.0 / f32(points);
    let alpha_scale = clamp(uniforms.params.x, 0.0, 1.0);
    if (uniforms.extra.w >= 0.5) {
        return vec4<f32>(base.rgb + accumulated * average * alpha_scale, base.a);
    }
    let opacity = clamp(coverage * alpha_scale, 0.0, 1.0);
    return vec4<f32>(accumulated * average * alpha_scale, base.a * opacity);
}

// One bilinear straight-alpha read in pixel coordinates, clamped to the frame
// edge. The CPU kernel samples the straight texels directly, so this does not
// premultiply.
fn radial_shadow_bilinear(point: vec2<f32>) -> vec4<f32> {
    let dims = frame_dims();
    let last = vec2<f32>(f32(dims.x - 1), f32(dims.y - 1));
    let clamped = clamp(point, vec2<f32>(0.0), last);
    let base = floor(clamped);
    let fraction = clamped - base;
    let left = i32(base.x);
    let top = i32(base.y);
    let right = min(left + 1, dims.x - 1);
    let bottom = min(top + 1, dims.y - 1);
    let top_left = load_clamped(vec2<i32>(left, top));
    let top_right = load_clamped(vec2<i32>(right, top));
    let bottom_left = load_clamped(vec2<i32>(left, bottom));
    let bottom_right = load_clamped(vec2<i32>(right, bottom));
    let upper = top_left * (1.0 - fraction.x) + top_right * fraction.x;
    let lower = bottom_left * (1.0 - fraction.x) + bottom_right * fraction.x;
    return upper * (1.0 - fraction.y) + lower * fraction.y;
}

// Projects the pixel centre onto the shadow plane and averages the taps.
// `params` is `[light x, light y, projection scale, softness radius]`; the
// light stays normalized until it is scaled by the pass geometry. With a
// softness radius the kernel averages a centre tap of weight four and eight
// ring taps of weight one, for a total weight of twelve.
fn radial_shadow_sample(pixel: vec2<i32>) -> vec4<f32> {
    let dims = uniforms.size.xy;
    let light = uniforms.params.xy * dims;
    let position = vec2<f32>(pixel) + vec2<f32>(0.5);
    let centre = light + (position - light) * uniforms.params.z;
    let soft_radius = uniforms.params.w;
    if (soft_radius <= 0.0) {
        return radial_shadow_bilinear(centre);
    }
    let angles = array<f32, 8>(
        0.0,
        0.7853982,
        1.5707964,
        2.3561945,
        3.1415927,
        3.926991,
        4.712389,
        5.4977875,
    );
    var result = radial_shadow_bilinear(centre) * 4.0;
    for (var tap = 0; tap < 8; tap = tap + 1) {
        let angle = angles[tap];
        let offset = vec2<f32>(cos(angle), sin(angle)) * soft_radius;
        result = result + radial_shadow_bilinear(centre + offset);
    }
    return result / 12.0;
}

// Zoom blur (BLR-05) sweeps taps from the pixel towards the authored centre
// and averages them with the ramp the CPU kernel uses. Every tap filters the
// frame through its premultiplied coverage so a transparent neighbour cannot
// bleed colour into the average.
fn zoom_blur_mirror(value: f32, maximum: f32) -> f32 {
    if (maximum <= 0.0) {
        return 0.0;
    }
    let period = 2.0 * maximum;
    let folded = abs(value) % period;
    if (folded > maximum) {
        return period - folded;
    }
    return folded;
}

// One frame texel in premultiplied coverage.
fn zoom_blur_premultiplied(pixel: vec2<i32>) -> vec4<f32> {
    let straight = load_clamped(pixel);
    let coverage = clamp(straight.a, 0.0, 1.0);
    return vec4<f32>(straight.rgb * coverage, coverage);
}

// Bilinear read of the premultiplied frame, returned in straight alpha.
fn zoom_blur_bilinear(point: vec2<f32>) -> vec4<f32> {
    let dims = frame_dims();
    let last = vec2<f32>(f32(dims.x - 1), f32(dims.y - 1));
    let clamped = clamp(point, vec2<f32>(0.0), last);
    let base = floor(clamped);
    let fraction = clamped - base;
    let left = i32(base.x);
    let top = i32(base.y);
    let right = min(left + 1, dims.x - 1);
    let bottom = min(top + 1, dims.y - 1);
    let top_left = zoom_blur_premultiplied(vec2<i32>(left, top));
    let top_right = zoom_blur_premultiplied(vec2<i32>(right, top));
    let bottom_left = zoom_blur_premultiplied(vec2<i32>(left, bottom));
    let bottom_right = zoom_blur_premultiplied(vec2<i32>(right, bottom));
    let upper = top_left + (top_right - top_left) * fraction.x;
    let lower = bottom_left + (bottom_right - bottom_left) * fraction.x;
    let averaged = upper + (lower - upper) * fraction.y;
    let coverage = clamp(averaged.a, 0.0, 1.0);
    if (coverage <= 0.0) {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(averaged.rgb / coverage, coverage);
}

// Bilinear tap in straight alpha, honouring the authored border rule.
fn zoom_blur_sample(point: vec2<f32>) -> vec4<f32> {
    let dims = frame_dims();
    let last = vec2<f32>(f32(dims.x - 1), f32(dims.y - 1));
    let border = uniforms.extra1.x;
    if (border >= 2.5) {
        let outside = point.x < -0.5 || point.x > last.x + 0.5
            || point.y < -0.5 || point.y > last.y + 0.5;
        if (outside) {
            if (border < 3.5) {
                return vec4<f32>(0.0);
            }
            return vec4<f32>(1.0);
        }
    }
    var filtered = point;
    if (border >= 1.5 && border < 2.5) {
        filtered = vec2<f32>(
            zoom_blur_mirror(point.x, last.x),
            zoom_blur_mirror(point.y, last.y),
        );
    }
    return zoom_blur_bilinear(clamp(filtered, vec2<f32>(0.0), last));
}

// `params` is `[smoothness, zoom, centre exclusion, 0]`, `extra` is
// `[centre x, centre y, blur type tag, quality tag]`, `aces` is
// `[red gain, green gain, blue gain, alpha gain]` and `extra1` is
// `[border tag, alpha blur tag, 0, 0]`. The authored centre is a fraction of
// the frame and shifts by half a pixel to address pixel centres.
@fragment
fn fs_zoom_blur(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let source = load_clamped(pixel);
    let dims = uniforms.size.xy;
    let centre = vec2<f32>(
        uniforms.extra.x * dims.x - 0.5,
        uniforms.extra.y * dims.y - 0.5,
    );
    let dx = f32(pixel.x) - centre.x;
    let dy = f32(pixel.y) - centre.y;
    let diagonal = sqrt(dims.x * dims.x + dims.y * dims.y);
    let exclusion = uniforms.params.z * 0.5 * diagonal;
    if (sqrt(dx * dx + dy * dy) <= exclusion) {
        return source;
    }
    let linear = uniforms.extra.z >= 1.5;
    let taps: i32 = select(24, 8, uniforms.extra.w >= 1.5);
    var weight_sum = 0.0;
    var blurred = vec4<f32>(0.0);
    for (var index = 0; index < taps; index = index + 1) {
        let t = f32(index) / f32(taps - 1);
        let weight = select(1.0 - uniforms.params.x * t, 1.0, linear);
        weight_sum = weight_sum + weight;
        if (weight <= 0.0) {
            continue;
        }
        let shape = select(t * t, t, linear);
        let scale = 1.0 - uniforms.params.y * shape;
        let sample = zoom_blur_sample(vec2<f32>(
            centre.x + dx * scale,
            centre.y + dy * scale,
        ));
        blurred = blurred + sample * weight;
    }
    var inverse_weight = 0.0;
    if (weight_sum > 0.0) {
        inverse_weight = 1.0 / weight_sum;
    }
    let average = blurred * inverse_weight;
    return vec4<f32>(
        source.rgb + (average.rgb - source.rgb) * uniforms.aces.rgb,
        select(source.a, source.a + (average.a - source.a) * uniforms.aces.w, uniforms.extra1.y >= 0.5),
    );
}

// Page turn (DST-18) lifts the sheet along the authored fold line: past the
// cylinder the page has left the frame, the roll band shows the back of the
// sheet bent around the radius, and the flat strip folded over the line shows
// the back flat. Every back tap filters the premultiplied frame so transparent
// neighbours cannot bleed colour into the paper.
fn page_turn_premultiplied(pixel: vec2<i32>) -> vec4<f32> {
    let straight = load_clamped(pixel);
    let coverage = clamp(straight.a, 0.0, 1.0);
    return vec4<f32>(straight.rgb * coverage, coverage);
}

// Bilinear read of the premultiplied frame, returned in straight alpha. The
// fold geometry clamps to the frame, so no border rule is needed.
fn page_turn_bilinear(point: vec2<f32>) -> vec4<f32> {
    let dims = frame_dims();
    let last = vec2<f32>(f32(dims.x - 1), f32(dims.y - 1));
    let clamped = clamp(point, vec2<f32>(0.0), last);
    let base = floor(clamped);
    let fraction = clamped - base;
    let left = i32(base.x);
    let top = i32(base.y);
    let right = min(left + 1, dims.x - 1);
    let bottom = min(top + 1, dims.y - 1);
    let top_left = page_turn_premultiplied(vec2<i32>(left, top));
    let top_right = page_turn_premultiplied(vec2<i32>(right, top));
    let bottom_left = page_turn_premultiplied(vec2<i32>(left, bottom));
    let bottom_right = page_turn_premultiplied(vec2<i32>(right, bottom));
    let upper = top_left + (top_right - top_left) * fraction.x;
    let lower = bottom_left + (bottom_right - bottom_left) * fraction.x;
    let averaged = upper + (lower - upper) * fraction.y;
    let coverage = clamp(averaged.a, 0.0, 1.0);
    if (coverage <= 0.0) {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(averaged.rgb / coverage, coverage);
}

// `params` is `[fold point x, fold point y, normal x, normal y]` in pixel
// index space, `extra` is `[fold radius, lifted span, light x, light y]`,
// `aces` is `[paper r, paper g, paper b, back opacity]` and `extra1` is
// `[render tag, light z, 0, 0]`. Render tag 1 keeps the back over the kept
// front, 2 draws only the back and 3 only the kept front.
@fragment
fn fs_page_turn(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let source = load_clamped(pixel);
    let lifted = uniforms.extra.y;
    if (lifted <= 0.0) {
        // The fold line sits outside the frame: the sheet stays flat.
        return source;
    }
    let point = uniforms.params.xy;
    let normal = uniforms.params.zw;
    let along = vec2<f32>(normal.y, -normal.x);
    let radius = uniforms.extra.x;
    let roll_span = 3.1415927 * radius;
    let flat_span = max(lifted - roll_span, 0.0);
    let light = normalize(vec3<f32>(
        uniforms.extra.z,
        uniforms.extra.w,
        uniforms.extra1.y,
    ));
    let normal_light = normal.x * light.x + normal.y * light.y;
    let relative = vec2<f32>(f32(pixel.x), f32(pixel.y)) - point;
    // The CPU kernel sums two separately rounded products, so a pixel whose
    // products cancel exactly sits at `u == 0` and stays on the front when
    // there is no flat strip. A fused multiply-add would turn that exact zero
    // into a rounding-sized positive offset and wrongly roll the fold line, so
    // the cancellation is detected on the products themselves and pinned to
    // zero before the partition tests.
    let folded_x = relative.x * normal.x;
    let folded_y = relative.y * normal.y;
    let distance = select(folded_x + folded_y, 0.0, folded_x == -folded_y);
    if (distance > radius) {
        // Past the cylinder: the sheet has lifted off the frame.
        return vec4<f32>(0.0);
    }
    var folded = false;
    var back_dot = 0.0;
    var source_distance = 0.0;
    if (distance > 0.0) {
        let ratio = clamp(distance / radius, 0.0, 1.0);
        let angle = 3.1415927 - asin(ratio);
        source_distance = min(radius * angle, lifted);
        back_dot = sin(angle) * normal_light - cos(angle) * light.z;
        folded = true;
    } else if (flat_span > 0.0 && distance >= -flat_span) {
        source_distance = min(roll_span - distance, lifted);
        back_dot = light.z;
        folded = true;
    }
    let render_tag = uniforms.extra1.x;
    if (folded) {
        if (render_tag > 2.5) {
            // FrontPage: the folded back is not drawn.
            return vec4<f32>(0.0);
        }
        let shade = 0.55 + 0.45 * max(0.0, back_dot);
        let along_distance = dot(relative, along);
        let tap = page_turn_bilinear(point + along * along_distance - normal * source_distance);
        return vec4<f32>(uniforms.aces.rgb * shade, tap.a * uniforms.aces.w);
    }
    if (render_tag > 1.5 && render_tag < 2.5) {
        // BackPage: the kept front is transparent.
        return vec4<f32>(0.0);
    }
    return source;
}

// `params` is `[light x, light y, projection scale, softness radius]`, `extra`
// is `[shadow rgb, opacity]` and `aces` is `[render tag, colour influence,
// shadow only, 0]`. Render tag 1 is the regular shadow and 2 the glass edge.
// The composite mirrors the CPU kernel: straight-alpha source-over written as
// the premultiplied sum divided by the output alpha.
@fragment
fn fs_radial_shadow(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let source = load_clamped(pixel);
    let sample = radial_shadow_sample(pixel);
    let shadow_alpha = sample.a * uniforms.extra.w;
    var shade = uniforms.extra.rgb;
    if (uniforms.aces.x >= 1.5) {
        shade = shade + (sample.rgb - shade) * uniforms.aces.y;
    }
    if (uniforms.aces.z >= 0.5) {
        if (shadow_alpha > 0.0) {
            return vec4<f32>(shade, shadow_alpha);
        }
        return vec4<f32>(0.0);
    }
    let source_alpha = clamp(source.a, 0.0, 1.0);
    let clamped_shadow = clamp(shadow_alpha, 0.0, 1.0);
    let out_alpha = source_alpha + clamped_shadow * (1.0 - source_alpha);
    if (out_alpha <= 1.1920929e-7) {
        return vec4<f32>(0.0);
    }
    let source_value = source.rgb * source_alpha;
    let shade_value = shade * clamped_shadow * (1.0 - source_alpha);
    return vec4<f32>((source_value + shade_value) / out_alpha, out_alpha);
}

@fragment
fn fs_watercolor(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let channel = uniforms.params.x;
    let radius = i32(round(uniforms.params.y));
    let edge_scale = uniforms.params.z;
    let mix = clamp(uniforms.params.w, 0.0, 1.0);
    let centre = load_clamped(pixel);
    let centre_guide = watercolor_guide(centre, channel);
    var sum = vec4<f32>(0.0);
    var weight_sum = 0.0;
    for (var offset_y = -radius; offset_y <= radius; offset_y = offset_y + 1) {
        for (var offset_x = -radius; offset_x <= radius; offset_x = offset_x + 1) {
            let sample = load_clamped(pixel + vec2<i32>(offset_x, offset_y));
            let distance = f32(offset_x * offset_x + offset_y * offset_y);
            let spatial = 1.0 / (1.0 + distance);
            let scaled = (watercolor_guide(sample, channel) - centre_guide) / edge_scale;
            let edge = 1.0 / (1.0 + scaled * scaled);
            let weight = spatial * edge;
            sum += premultiply(sample) * weight;
            weight_sum += weight;
        }
    }
    if (weight_sum <= 0.0) {
        return centre;
    }
    let diffused = unpremultiply(sum / weight_sum);
    return unpremultiply(
        premultiply(centre) * (1.0 - mix) + premultiply(diffused) * mix
    );
}

@fragment
fn fs_deinterlace(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let dims = frame_dims();
    if (pixel.y % 2 == 0) {
        return load_clamped(pixel);
    }
    let taps = i32(round(uniforms.params.y));
    var accumulated = vec4<f32>(0.0);
    var weight_sum = 0.0;
    for (var tap = 1; tap <= taps; tap = tap + 1) {
        let distance = 2 * tap - 1;
        let weight = 1.0 / f32(distance);
        for (var direction = -1; direction <= 1; direction = direction + 2) {
            let row = pixel.y + direction * distance;
            if (row < 0 || row >= dims.y) {
                continue;
            }
            accumulated += premultiply(load_clamped(vec2<i32>(pixel.x, row))) * weight;
            weight_sum += weight;
        }
    }
    if (weight_sum <= 0.0) {
        return vec4<f32>(0.0);
    }
    return unpremultiply(accumulated / weight_sum);
}

@fragment
fn fs_basic_3d(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let centre = uniforms.size.xy * 0.5;
    let inverse_focal_length = uniforms.params.w;
    let pixel_centre = floor(position.xy) + vec2<f32>(0.5);
    let destination = (pixel_centre - centre) * inverse_focal_length;
    let homogeneous = vec3<f32>(destination, 1.0);
    let reciprocal_depth = dot(uniforms.aces.xyz, homogeneous);
    if (!(reciprocal_depth > 0.0 && reciprocal_depth < uniforms.aces.w)) {
        return vec4<f32>(0.0);
    }
    let source_point = vec2<f32>(
        dot(uniforms.params.xyz, homogeneous),
        dot(uniforms.extra.xyz, homogeneous)
    ) / reciprocal_depth;
    let bounds = centre * inverse_focal_length + vec2<f32>(uniforms.extra1.w);
    if (!all(abs(source_point) <= bounds)) {
        return vec4<f32>(0.0);
    }
    let focal_length = max(uniforms.size.x, uniforms.size.y);
    let texel = centre + source_point * focal_length - vec2<f32>(0.5);
    let sample = unpremultiply(sample_bilinear_premultiplied(texel.x, texel.y));
    let strength = uniforms.extra.w;
    if (strength > 0.0 && sample.a > 0.0) {
        let light_direction = normalize(vec3<f32>(0.35, -0.45, -1.0));
        let view_direction = normalize(vec3<f32>(-destination, -1.0));
        let face = uniforms.extra1.xyz;
        let normal = select(face, -face, dot(face, view_direction) < 0.0);
        let alignment = max(dot(normal, normalize(light_direction + view_direction)), 0.0);
        let squared = alignment * alignment;
        let fourth = squared * squared;
        return vec4<f32>(sample.rgb + vec3<f32>(strength * (fourth * fourth)), sample.a);
    }
    return sample;
}

@fragment
fn fs_camera_view(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let centre = uniforms.size.xy * 0.5;
    let inverse_focal_reference = uniforms.params.z;
    let min_depth = uniforms.params.w;
    let centre_texel = centre - vec2<f32>(0.5);
    let destination = floor(position.xy) - centre_texel;
    let normalized = destination * inverse_focal_reference;
    let depth = dot(uniforms.aces.xyz, vec3<f32>(normalized, 1.0));
    if (uniforms.aces.z <= min_depth || depth <= min_depth) {
        return uniforms.extra1;
    }
    let source_offset = vec2<f32>(
        dot(uniforms.params.xy, destination),
        dot(uniforms.extra.xy, destination)
    ) / depth;
    let bounds = centre + vec2<f32>(uniforms.extra.z);
    if (!all(abs(source_offset) <= bounds)) {
        return uniforms.extra1;
    }
    let texel = centre_texel + source_offset;
    return unpremultiply(sample_bilinear_premultiplied(texel.x, texel.y));
}

@fragment
fn fs_lens_flare(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let sample = load_clamped(vec2<i32>(position.xy));
    let coverage = clamp(sample.a, 0.0, 1.0);
    if (coverage <= 0.0) {
        return vec4<f32>(0.0);
    }
    // Light is added in the premultiplied domain, so transparent pixels never
    // glow and coverage is never invented; the texture carries straight alpha.
    let emission = flare_emission(position.xy) * uniforms.params.z * (1.0 - uniforms.params.w);
    return vec4<f32>(sample.rgb + emission / coverage, coverage);
}
@fragment
fn fs_polar(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(position.xy);
    let size = uniforms.size.xy;
    let centre = size * 0.5;
    let position_f = vec2<f32>(f32(pixel.x), f32(pixel.y));
    var source_position = vec2<f32>(0.0);
    if (uniforms.params.x < 1.5) {
        let angle = position_f.x / size.x * 6.283185307179586;
        let radius = position_f.y;
        source_position = centre + vec2<f32>(radius * cos(angle), radius * sin(angle));
    } else {
        let delta = position_f - centre;
        let radius = length(delta);
        var fraction = atan2(delta.y, delta.x) / 6.283185307179586;
        if (fraction < 0.0) {
            fraction = fraction + 1.0;
        }
        source_position = vec2<f32>(fraction * size.x, radius);
    }
    if (uniforms.params.y < 0.5) {
        return unpremultiply(sample_nearest_premultiplied(source_position.x, source_position.y));
    }
    return unpremultiply(sample_bilinear_premultiplied(source_position.x, source_position.y));
}
// Tap rejection happens before filtering so discarded colors cannot bleed
// across a fractional crop boundary.
fn crop_zoom_tap(at: vec2<i32>, weight: f32) -> vec4<f32> {
    let center = vec2<f32>(at) + 0.5;
    if (weight == 0.0 || any(center < uniforms.params.xy) || any(center >= uniforms.params.zw)) {
        return vec4(0.0);
    }
    let texel = textureLoad(src, at, 0);
    let a = weight * texel.a;
    return vec4(a * texel.rgb, a);
}

@fragment
fn fs_crop_zoom(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let coord = uniforms.params.xy + position.xy * uniforms.extra.xy - 0.5;
    let base = vec2<i32>(floor(coord));
    let f = fract(coord);
    var sum = crop_zoom_tap(base, (1.0 - f.x) * (1.0 - f.y));
    sum += crop_zoom_tap(base + vec2(1, 0), f.x * (1.0 - f.y));
    sum += crop_zoom_tap(base + vec2(0, 1), (1.0 - f.x) * f.y);
    sum += crop_zoom_tap(base + vec2(1, 1), f.x * f.y);
    if (sum.a <= 0.0) { return vec4(0.0); }
    var coverage = sum.a;
    if (uniforms.extra.z > 0.0) {
        let margins = min(position.xy, uniforms.size.xy - position.xy);
        coverage *= smoothstep(0.0, uniforms.extra.z, min(margins.x, margins.y));
    }
    return vec4(sum.rgb / sum.a, coverage);
}

@fragment
fn fs_mirror(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(position.xy);
    let centre = uniforms.params.xy;
    let angle = radians(uniforms.params.z);
    let normal = vec2<f32>(-sin(angle), cos(angle));
    let delta = vec2<f32>(f32(pixel.x), f32(pixel.y)) - centre;
    let signed = dot(delta, normal);
    if (signed >= 0.0) {
        return load_clamped(pixel);
    }
    let sample_x = f32(pixel.x) - 2.0 * signed * normal.x;
    let sample_y = f32(pixel.y) - 2.0 * signed * normal.y;
    return unpremultiply(sample_bilinear_premultiplied(sample_x, sample_y));
}
@fragment
fn fs_twirl(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let dims = frame_dims();
    let pixel = vec2<i32>(position.xy);
    let centre = uniforms.params.xy;
    let radius = uniforms.params.z * f32(min(dims.x, dims.y));
    let delta = vec2<f32>(f32(pixel.x), f32(pixel.y)) - centre;
    let distance = length(delta);
    if (radius <= 0.0 || distance >= radius) {
        return load_clamped(pixel);
    }
    let normalized = distance / radius;
    let falloff = 1.0 - normalized * normalized;
    let rotation = radians(uniforms.params.w) * falloff * falloff;
    let sine = sin(rotation);
    let cosine = cos(rotation);
    let sample_x = centre.x + delta.x * cosine + delta.y * sine;
    let sample_y = centre.y - delta.x * sine + delta.y * cosine;
    return unpremultiply(sample_bilinear_premultiplied(sample_x, sample_y));
}
@fragment
fn fs_offset(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(position.xy);
    let centre = premultiply(load_clamped(pixel));
    let fragment = vec2<f32>(f32(pixel.x), f32(pixel.y)) - uniforms.params.xy;
    let shifted = sample_bilinear_wrapped(fragment);
    let blend = clamp(uniforms.params.z, 0.0, 1.0);
    return unpremultiply(shifted * (1.0 - blend) + centre * blend);
}
@fragment
fn fs_radial_blur(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let centre = uniforms.params.xy;
    let mode = uniforms.params.w;
    let amount = uniforms.extra.x;
    let seed = u32(max(uniforms.extra.y, 0.0));
    let taps = max(i32(uniforms.params.z), 1);
    let weight = 1.0 / f32(taps);
    let tap_step = 2.0 / f32(taps);
    // Half of the authored sweep, in the same units as the CPU kernel:
    // 0.36 degrees per amount unit for spin, ln(1 + 0.002 * amount) for zoom.
    let half_span = amount * 0.003141592653589793;
    let log_span = log(1.0 + amount * 0.002) * 0.5;
    let delta = vec2<f32>(f32(pixel.x), f32(pixel.y)) - centre;
    let jitter = radial_hash_jitter(seed, u32(pixel.x), u32(pixel.y));
    var sum = vec4<f32>(0.0);
    for (var tap = 0; tap < taps; tap = tap + 1) {
        let base = (f32(tap) + 0.5) * tap_step - 1.0;
        let along = clamp(base + jitter * tap_step, -1.0, 1.0);
        var sample_at = vec2<f32>(0.0);
        if (mode < 1.5) {
            let angle = along * half_span;
            let c = cos(angle);
            let s = sin(angle);
            sample_at = centre + vec2<f32>(delta.x * c - delta.y * s, delta.x * s + delta.y * c);
        } else {
            let scale = exp(along * log_span);
            sample_at = centre + delta * scale;
        }
        sum = sum + sample_bilinear_premultiplied(sample_at.x, sample_at.y);
    }
    return unpremultiply(sum * weight);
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

// The magnify lens mirrors `apply_magnify_f32_controlled`: the inverse map is a
// contraction by the magnification, the feather ramps inward from the rim, and
// the supersampled footprint is averaged in premultiplied space before one
// un-premultiply and the same blend composite the CPU path performs.
@fragment
fn fs_magnify(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(position.xy);
    let base = load_clamped(pixel);
    let centre = uniforms.params.xy;
    let radius = uniforms.params.z;
    let magnification = uniforms.params.w;
    let feather = uniforms.extra.x;
    let opacity = uniforms.extra.y;
    let square = uniforms.extra.z > 0.5;
    let authored_density = u32(round(uniforms.extra.w));
    let density = clamp(authored_density, 1u, 4u);
    let delta = vec2<f32>(f32(pixel.x), f32(pixel.y)) - centre;
    let distance = select(
        sqrt(delta.x * delta.x + delta.y * delta.y),
        max(abs(delta.x), abs(delta.y)),
        square,
    );
    var weight = 0.0;
    if (feather <= 0.0) {
        if (distance < radius) {
            weight = 1.0;
        }
    } else {
        let t = clamp((radius - distance) / feather, 0.0, 1.0);
        weight = t * t * (3.0 - 2.0 * t);
    }
    let blend_opacity = clamp(opacity * weight, 0.0, 1.0);
    if (weight <= 0.0 || radius <= 0.0 || magnification <= 0.0 || blend_opacity <= 0.0) {
        return base;
    }
    let inverse_magnification = 1.0 / magnification;
    var accumulated = vec4<f32>(0.0);
    let taps = f32(density * density);
    for (var index_x = 0u; index_x < density; index_x = index_x + 1u) {
        for (var index_y = 0u; index_y < density; index_y = index_y + 1u) {
            let offset_x = (f32(index_x) + 0.5) / f32(density) - 0.5;
            let offset_y = (f32(index_y) + 0.5) / f32(density) - 0.5;
            let tap_x = centre.x + (delta.x + offset_x) * inverse_magnification;
            let tap_y = centre.y + (delta.y + offset_y) * inverse_magnification;
            accumulated = accumulated + sample_bilinear_premultiplied(tap_x, tap_y);
        }
    }
    let magnified = unpremultiply(accumulated / taps);
    let base_alpha = clamp(base.a, 0.0, 1.0);
    let magnified_alpha = clamp(magnified.a * blend_opacity, 0.0, 1.0);
    if (magnified_alpha <= 0.0) {
        return base;
    }
    if (base_alpha <= 0.0) {
        return vec4<f32>(magnified.rgb, magnified_alpha);
    }
    let mode = u32(round(uniforms.aces.x));
    let blended = blend_rgb(mode, base.rgb, magnified.rgb);
    let out_alpha = magnified_alpha + base_alpha * (1.0 - magnified_alpha);
    if (out_alpha <= 0.0) {
        return vec4<f32>(0.0);
    }
    let out_rgb =
        (blended * magnified_alpha + base.rgb * base_alpha * (1.0 - magnified_alpha)) / out_alpha;
    return vec4<f32>(out_rgb, out_alpha);
}
