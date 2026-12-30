
struct VsOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

struct CompositeUniforms {
    opacity: f32,
    source_kind: u32,
    effect_count: u32,
    blend_mode: u32,
    frame_seed_lo: u32,
    frame_seed_hi: u32,
    // Point passes use one visit-uncovered bit per op. Mask passes use an opcode.
    pass_control: u32,
    mask_invert: u32,
    solid_color: vec4<f32>,
    inv_transform0: vec4<f32>,
    inv_transform1: vec4<f32>,
    geometry: vec4<f32>,
    effects: array<EffectUniform, 16>,
};

struct EffectUniform {
    header: vec4<u32>,
    params: vec4<f32>,
    color: vec4<f32>,
    extra0: vec4<f32>,
    extra1: vec4<f32>,
    extra2: vec4<f32>,
    extra3: vec4<f32>,
};

@group(0) @binding(0) var layer_tex: texture_2d<f32>;
@group(0) @binding(1) var linear_sampler: sampler;
@group(1) @binding(0) var accum_tex: texture_2d<f32>;
@group(2) @binding(0) var<uniform> uniforms: CompositeUniforms;
@group(3) @binding(0) var creative_lut_tex: texture_3d<f32>;

@vertex
fn vs_main(@builtin(vertex_index) vertex_index: u32) -> VsOut {
    var positions = array<vec2<f32>, 4>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 1.0, -1.0),
        vec2<f32>(-1.0,  1.0),
        vec2<f32>( 1.0,  1.0),
    );
    var uvs = array<vec2<f32>, 4>(
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
    );
    var out: VsOut;
    out.position = vec4<f32>(positions[vertex_index], 0.0, 1.0);
    out.uv = uvs[vertex_index];
    return out;
}

fn positive_mod(value: f32, modulus: f32) -> f32 {
    return value - floor(value / modulus) * modulus;
}

fn hash_u32(input: u32) -> u32 {
    var value = input;
    value = value ^ (value >> 16u);
    value = value * 0x7feb352du;
    value = value ^ (value >> 15u);
    value = value * 0x846ca68bu;
    value = value ^ (value >> 16u);
    return value;
}

fn effect_graph_dither_seed(pixel_index: u32) -> u32 {
    return pixel_index ^
        ((uniforms.frame_seed_lo << 13u) | (uniforms.frame_seed_lo >> 19u)) ^
        ((uniforms.frame_seed_hi >> 7u) | (uniforms.frame_seed_hi << 25u));
}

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

fn blend_straight_alpha(
    base_px: vec4<f32>,
    blend_px: vec4<f32>,
    requested_opacity: f32,
    mode: u32,
    pixel_index: u32,
) -> vec4<f32> {
    var opacity = clamp(requested_opacity, 0.0, 1.0);
    if (opacity <= 0.0) { return base_px; }
    var effective_mode = mode;
    if (mode == 1u) {
        let threshold = f32(hash_u32(effect_graph_dither_seed(pixel_index))) / 4294967295.0;
        if (threshold > opacity) { return base_px; }
        opacity = 1.0;
        effective_mode = 0u;
    }
    let base_alpha = clamp(base_px.a, 0.0, 1.0);
    let blend_alpha = clamp(blend_px.a * opacity, 0.0, 1.0);
    if (blend_alpha <= 0.0) {
        return base_px;
    }
    if (base_alpha <= 0.0) {
        return vec4<f32>(blend_px.rgb, blend_alpha);
    }
    let out_alpha = blend_alpha + base_alpha * (1.0 - blend_alpha);
    if (out_alpha <= 0.0) {
        return vec4<f32>(0.0);
    }
    let blended_rgb = blend_rgb(effective_mode, base_px.rgb, blend_px.rgb);
    let premul = blended_rgb * blend_alpha + base_px.rgb * base_alpha * (1.0 - blend_alpha);
    return vec4<f32>(premul / out_alpha, out_alpha);
}

fn cross_dissolve_straight_alpha(
    left_px: vec4<f32>,
    right_px: vec4<f32>,
    progress: f32,
) -> vec4<f32> {
    let right_weight = clamp(progress, 0.0, 1.0);
    let left_weight = 1.0 - right_weight;
    let out_alpha = left_px.a * left_weight + right_px.a * right_weight;
    if (out_alpha <= 0.0) {
        return vec4<f32>(0.0);
    }
    let premul = left_px.rgb * left_px.a * left_weight +
        right_px.rgb * right_px.a * right_weight;
    return vec4<f32>(premul / out_alpha, out_alpha);
}

fn apply_alpha_mask(source_px: vec4<f32>, mask_px: vec4<f32>) -> vec4<f32> {
    var matte = clamp(mask_px.a, 0.0, 1.0);
    if (uniforms.mask_invert != 0u) {
        matte = 1.0 - matte;
    }
    let source_alpha = clamp(source_px.a, 0.0, 1.0);
    var output_alpha = source_alpha * matte;
    if (uniforms.pass_control == 1u) {
        output_alpha = source_alpha * (1.0 - matte);
    } else if (uniforms.pass_control == 2u) {
        output_alpha = min(source_alpha, matte);
    } else if (uniforms.pass_control == 3u) {
        output_alpha = abs(source_alpha - matte);
    }
    return vec4<f32>(source_px.rgb, output_alpha);
}

fn combine_alpha_masks(left_px: vec4<f32>, right_px: vec4<f32>) -> vec4<f32> {
    let left = clamp(left_px.a, 0.0, 1.0);
    let right = clamp(right_px.a, 0.0, 1.0);
    var output = max(left, right);
    if (uniforms.pass_control == 1u) {
        output = left * (1.0 - right);
    } else if (uniforms.pass_control == 2u) {
        output = min(left, right);
    } else if (uniforms.pass_control == 3u) {
        output = abs(left - right);
    } else if (uniforms.pass_control == 4u) {
        output = left + (1.0 - left) * right;
    } else if (uniforms.pass_control == 5u) {
        output = left * right;
    }
    return vec4<f32>(0.0, 0.0, 0.0, output);
}

fn qualifier_safe_smoothstep(edge0: f32, edge1: f32, value: f32) -> f32 {
    if (edge1 <= edge0) {
        return select(0.0, 1.0, value >= edge1);
    }
    let t = clamp((value - edge0) / (edge1 - edge0), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

fn qualifier_tone_map_positive(value: f32) -> f32 {
    let positive = max(value, 0.0);
    return positive / (1.0 + positive);
}

fn qualifier_normalized_rgb(rgb: vec3<f32>) -> vec3<f32> {
    let positive = max(rgb, vec3<f32>(0.0));
    let peak = max(positive.r, max(positive.g, positive.b));
    return positive / (1.0 + peak);
}

fn qualifier_hue_saturation(rgb: vec3<f32>) -> vec2<f32> {
    let maximum = max(rgb.r, max(rgb.g, rgb.b));
    let minimum = min(rgb.r, min(rgb.g, rgb.b));
    let chroma = maximum - minimum;
    if (chroma <= 1.1920929e-7 || maximum <= 1.1920929e-7) {
        return vec2<f32>(0.0);
    }
    var sector: f32;
    if (maximum == rgb.r) {
        sector = positive_mod((rgb.g - rgb.b) / chroma, 6.0);
    } else if (maximum == rgb.g) {
        sector = (rgb.b - rgb.r) / chroma + 2.0;
    } else {
        sector = (rgb.r - rgb.g) / chroma + 4.0;
    }
    return vec2<f32>(sector / 6.0, clamp(chroma / maximum, 0.0, 1.0));
}

fn qualifier_range_matte(value: f32, low: f32, high: f32, softness: f32) -> f32 {
    if (softness == 0.0) {
        return select(0.0, 1.0, value >= low && value <= high);
    }
    return qualifier_safe_smoothstep(low - softness, low, value) *
        (1.0 - qualifier_safe_smoothstep(high, high + softness, value));
}

fn qualifier_sample(index: u32) -> vec4<f32> {
    let packed = uniforms.effects[2u + index / 4u];
    let lane = index % 4u;
    var coordinate: vec3<f32>;
    if (lane == 0u) {
        coordinate = packed.params.xyz;
    } else if (lane == 1u) {
        coordinate = packed.color.xyz;
    } else if (lane == 2u) {
        coordinate = packed.extra0.xyz;
    } else {
        coordinate = packed.extra1.xyz;
    }
    let excluded = (packed.header.x & (1u << lane)) != 0u;
    return vec4<f32>(coordinate, select(0.0, 1.0, excluded));
}

fn grain_match_distance(rgb: vec3<f32>, reference: vec3<f32>, criterion: u32) -> f32 {
    let positive = max(rgb, vec3<f32>(0.0));
    if (criterion == 3u) {
        let delta = min(abs(positive - reference), vec3<f32>(2.0));
        return sqrt(dot(delta, delta) / 3.0);
    }
    let peak = max(positive.r, max(positive.g, positive.b));
    let chroma = peak - min(positive.r, min(positive.g, positive.b));
    if (criterion == 4u) {
        let chromatic = chroma > 1.1920929e-7;
        if (chromatic != (reference.y != 0.0)) { return 1.0; }
        let difference = abs(qualifier_hue_saturation(positive).x - reference.x);
        return 2.0 * min(difference, 1.0 - difference);
    }
    if (criterion == 5u) { return abs(chroma - reference.x); }
    if (criterion == 6u) {
        var luminance = 0.0;
        if (peak > 0.0) {
            luminance = min(dot(positive / peak, uniforms.effects[1].params.xyz), 1.0) * peak;
        }
        return abs(luminance - reference.x);
    }
    return abs(positive[criterion - 7u] - reference.x);
}

fn raw_qualifier_matte(rgb: vec3<f32>) -> f32 {
    let controls = uniforms.effects[0];
    if (controls.header.x == 2u) {
        let distance = min(grain_match_distance(rgb, controls.extra2.xyz, controls.header.y), 1.0);
        let tolerance = controls.extra2.w;
        let softness = controls.extra3.x;
        var weight = 1.0;
        if (distance > tolerance) {
            weight = 0.0;
            if (softness > 0.0) {
                let t = min((distance - tolerance) / softness, 1.0);
                weight = 1.0 - t * t * (3.0 - 2.0 * t);
            }
        }
        return select(weight, 1.0 - weight, controls.header.w != 0u);
    }
    if (controls.header.x == 0u) {
        let positive = max(rgb, vec3<f32>(0.0));
        let hue_saturation = qualifier_hue_saturation(positive);
        let luminance = qualifier_tone_map_positive(
            dot(positive, uniforms.effects[1].params.xyz),
        );
        let hue_delta = abs(hue_saturation.x - controls.params.x);
        let hue_distance = min(hue_delta, 1.0 - hue_delta);
        var hue_matte = 1.0;
        if (controls.params.y < 0.5) {
            hue_matte = 1.0 - qualifier_safe_smoothstep(
                controls.params.y,
                min(controls.params.y + controls.params.z, 0.5),
                hue_distance,
            );
        }
        return hue_matte *
            qualifier_range_matte(
                hue_saturation.y,
                controls.color.x,
                controls.color.y,
                controls.color.z,
            ) *
            qualifier_range_matte(
                luminance,
                controls.extra0.x,
                controls.extra0.y,
                controls.extra0.z,
            );
    }
    let coordinate = qualifier_normalized_rgb(rgb);
    var included = 0.0;
    var excluded = 0.0;
    for (var index = 0u; index < 16u; index = index + 1u) {
        if (index >= controls.header.y) { break; }
        let sample = qualifier_sample(index);
        let distance = length(coordinate - sample.xyz);
        let contribution = 1.0 - qualifier_safe_smoothstep(
            controls.extra1.x,
            controls.extra1.x + controls.extra1.y,
            distance,
        );
        if (sample.w > 0.5) {
            excluded = max(excluded, contribution);
        } else {
            included = max(included, contribution);
        }
    }
    return included * (1.0 - excluded);
}

fn qualifier_clamped_coordinate(coordinate: vec2<i32>) -> vec2<i32> {
    return clamp(
        coordinate,
        vec2<i32>(0),
        vec2<i32>(i32(uniforms.geometry.x) - 1, i32(uniforms.geometry.y) - 1),
    );
}

fn qualifier_filter_radius(filter_kind: u32) -> i32 {
    if (filter_kind == 1u) {
        return i32(uniforms.effects[0].header.z);
    }
    if (filter_kind == 2u) {
        return i32(ceil(uniforms.effects[1].params.w * 3.0));
    }
    return 0;
}

fn qualifier_filter_weight(filter_kind: u32, offset: i32, radius: i32) -> f32 {
    if (filter_kind == 1u) {
        return 1.0 / f32(radius * 2 + 1);
    }
    if (filter_kind == 2u) {
        let sigma = max(uniforms.effects[1].params.w, 0.001);
        let normalized = f32(offset) / sigma;
        let raw = exp(-0.5 * normalized * normalized);
        var total = 1.0;
        for (var sample = 1; sample <= 36; sample = sample + 1) {
            if (sample > radius) { break; }
            let value = f32(sample) / sigma;
            total = total + 2.0 * exp(-0.5 * value * value);
        }
        return raw / total;
    }
    return 1.0;
}

fn qualifier_filtered_matte(position: vec2<i32>, raw_source: bool) -> f32 {
    let filter_kind = uniforms.pass_control;
    let vertical = (uniforms.mask_invert & 1u) != 0u;
    let radius = qualifier_filter_radius(filter_kind);
    var sum = 0.0;
    for (var offset = -36; offset <= 36; offset = offset + 1) {
        if (abs(offset) > radius) { continue; }
        let coordinate = qualifier_clamped_coordinate(
            position + select(vec2<i32>(offset, 0), vec2<i32>(0, offset), vertical),
        );
        var value = textureLoad(layer_tex, coordinate, 0).a;
        if (raw_source) {
            value = raw_qualifier_matte(textureLoad(layer_tex, coordinate, 0).rgb);
        }
        sum = sum + value * qualifier_filter_weight(filter_kind, offset, radius);
    }
    if ((uniforms.mask_invert & 2u) != 0u) {
        let clean = uniforms.effects[0].extra1.zw;
        return qualifier_safe_smoothstep(clean.x, 1.0 - clean.y, sum);
    }
    return sum;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    if (uniforms.source_kind == 6u) {
        // Both inputs have the exact output extent. UV interpolation can
        // bleed adjacent mask samples into a hard edge on wide rasters.
        let coordinate = vec2<i32>(floor(in.position.xy));
        return apply_alpha_mask(
            textureLoad(accum_tex, coordinate, 0),
            textureLoad(layer_tex, coordinate, 0),
        );
    }
    let base_px = textureSample(accum_tex, linear_sampler, in.uv);
    if (uniforms.source_kind == 5u) {
        let right_px = textureSample(layer_tex, linear_sampler, in.uv);
        return cross_dissolve_straight_alpha(base_px, right_px, uniforms.opacity);
    }
    if (uniforms.source_kind == 10u) {
        let coordinate = vec2<i32>(floor(in.position.xy));
        return combine_alpha_masks(
            textureLoad(accum_tex, coordinate, 0),
            textureLoad(layer_tex, coordinate, 0),
        );
    }
    if (uniforms.source_kind == 7u || uniforms.source_kind == 8u) {
        let position = vec2<i32>(floor(in.position.xy));
        let matte = qualifier_filtered_matte(position, uniforms.source_kind == 7u);
        return vec4<f32>(0.0, 0.0, 0.0, matte);
    }
    if (uniforms.source_kind == 9u) {
        let coordinate = vec2<i32>(floor(in.position.xy));
        let sampled = textureLoad(layer_tex, coordinate, 0).a;
        let matte = select(sampled, 1.0 - sampled, uniforms.mask_invert != 0u);
        return vec4<f32>(matte, matte, matte, 1.0);
    }
    let layer_px = processed_layer(in.position.xy, base_px);
    if (uniforms.source_kind == 3u || uniforms.source_kind == 4u) {
        return layer_px;
    }
    let pixel = vec2<u32>(floor(in.position.xy));
    let pixel_index = pixel.y * u32(uniforms.geometry.x) + pixel.x;
    return blend_straight_alpha(
        base_px,
        layer_px,
        uniforms.opacity,
        uniforms.blend_mode,
        pixel_index,
    );
}

fn processed_layer(position: vec2<f32>, base_px: vec4<f32>) -> vec4<f32> {
    let source_position = source_coordinate(position);
    let effect_position = source_position - vec2<f32>(0.5);
    // Uncovered samples inside the source can acquire alpha. Positions
    // outside a transformed source never enter its effect graph.
    if (uniforms.source_kind != 2u && !source_inside(source_position)) {
        return vec4<f32>(0.0);
    }
    var layer_px = uniforms.solid_color;
    if (uniforms.source_kind == 2u) {
        layer_px = base_px;
    } else if (uniforms.source_kind != 1u && uniforms.source_kind != 4u) {
        layer_px = sample_layer(source_position);
    }
    return apply_effects(layer_px, effect_position);
}

fn ordinary_layer_with_coverage(position: vec2<f32>) -> vec4<f32> {
    let layer_px = processed_layer(position, vec4<f32>(0.0));
    let coverage = clamp(layer_px.a * clamp(uniforms.opacity, 0.0, 1.0), 0.0, 1.0);
    return vec4<f32>(layer_px.rgb, coverage);
}

@fragment
fn fs_opaque_normal(in: VsOut) -> @location(0) vec4<f32> {
    return ordinary_layer_with_coverage(in.position.xy);
}

@fragment
fn fs_normal_over_opaque_base(in: VsOut) -> @location(0) vec4<f32> {
    let layer = ordinary_layer_with_coverage(in.position.xy);
    if (layer.a >= 1.0) {
        return vec4<f32>(layer.rgb, 1.0);
    }
    // The base is already the exact output-sized opaque accumulator.
    let base = textureLoad(accum_tex, vec2<i32>(floor(in.position.xy)), 0);
    if (layer.a <= 0.0) {
        return base;
    }
    return vec4<f32>(layer.rgb * layer.a + base.rgb * (1.0 - layer.a), 1.0);
}

fn source_coordinate(dst_center: vec2<f32>) -> vec2<f32> {
    // Fragment position is the exact destination pixel center. Interpolated UV
    // reconstruction can fall below 0.5 at an identity edge on Vulkan, causing
    // a false outside-source result or selecting the previous grain coordinate.
    return vec2<f32>(
        uniforms.inv_transform0.x * dst_center.x +
            uniforms.inv_transform0.y * dst_center.y +
            uniforms.inv_transform0.z,
        uniforms.inv_transform0.w * dst_center.x +
            uniforms.inv_transform1.x * dst_center.y +
            uniforms.inv_transform1.y,
    );
}

fn sample_layer(src_center: vec2<f32>) -> vec4<f32> {
    let src_size = uniforms.geometry.zw;
    // Certain generated rasters and spatial passes require the CPU compositor's projection.
    // The working texture may be unfilterable, so load and clamp each tap.
    if (uniforms.inv_transform1.z != 0.0) {
        let index = src_center - vec2<f32>(0.5);
        let base = vec2<i32>(floor(index));
        let fraction = index - vec2<f32>(base);
        let last = vec2<i32>(src_size) - vec2<i32>(1);
        let p0 = clamp(base, vec2<i32>(0), last);
        let tl = textureLoad(layer_tex, p0, 0);
        if (all(fraction == vec2<f32>(0.0))) {
            return tl;
        }
        let p1 = clamp(base + vec2<i32>(1), vec2<i32>(0), last);
        let tr = textureLoad(layer_tex, vec2<i32>(p1.x, p0.y), 0);
        let bl = textureLoad(layer_tex, vec2<i32>(p0.x, p1.y), 0);
        let br = textureLoad(layer_tex, p1, 0);
        if (uniforms.inv_transform1.w != 0.0) {
            // CPU placement filters associated coverage before returning the
            // straight sample. Filtering straight RGB directly would bend
            // antialiased glyph and matte colours differently at the edges.
            let a_top = tl.a + (tr.a - tl.a) * fraction.x;
            let a_bottom = bl.a + (br.a - bl.a) * fraction.x;
            let a = a_top + (a_bottom - a_top) * fraction.y;
            if (a <= 0.0) {
                return vec4<f32>(0.0);
            }
            let rgb_top = tl.rgb * tl.a + (tr.rgb * tr.a - tl.rgb * tl.a) * fraction.x;
            let rgb_bottom = bl.rgb * bl.a + (br.rgb * br.a - bl.rgb * bl.a) * fraction.x;
            let rgb = rgb_top + (rgb_bottom - rgb_top) * fraction.y;
            return vec4<f32>(rgb / a, a);
        }
        let top = tl + (tr - tl) * fraction.x;
        let bottom = bl + (br - bl) * fraction.x;
        return top + (bottom - top) * fraction.y;
    }
    return textureSample(layer_tex, linear_sampler, src_center / src_size);
}

fn source_inside(src_center: vec2<f32>) -> bool {
    let src_size = uniforms.geometry.zw;
    return src_center.x >= 0.0 &&
        src_center.y >= 0.0 &&
        src_center.x < src_size.x &&
        src_center.y < src_size.y;
}
