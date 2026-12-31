fn grain_noise(position: vec2<f32>) -> f32 {
    var value = u32(position.x) * 1973u + u32(position.y) * 9277u +
        uniforms.frame_seed_lo * 26699u + 0x68bc21ebu;
    value = value ^ (value << 13u);
    value = value ^ (value >> 17u);
    value = value ^ (value << 5u);
    return f32(value) / 4294967295.0 * 2.0 - 1.0;
}

fn creative_lut_texel(base_layer: u32, coordinate: vec3<u32>) -> vec3<f32> {
    return textureLoad(
        creative_lut_tex,
        vec3<i32>(
            i32(coordinate.x),
            i32(coordinate.y),
            i32(base_layer + coordinate.z),
        ),
        0,
    ).rgb;
}

fn sample_creative_lut(effect: EffectUniform, rgb: vec3<f32>) -> vec3<f32> {
    let base_layer = effect.header.y;
    let edge = effect.header.z;
    let maximum = f32(edge - 1u);
    var normalized = clamp(
        (rgb - effect.params.yzw) / (effect.color.xyz - effect.params.yzw),
        vec3<f32>(0.0),
        vec3<f32>(1.0),
    );
    if effect.header.w != 0u {
        normalized = sqrt(normalized);
    }
    let scaled = normalized * maximum;
    let lower = vec3<u32>(floor(scaled));
    let upper = min(lower + vec3<u32>(1u), vec3<u32>(edge - 1u));
    let fraction = scaled - vec3<f32>(lower);
    let r = fraction.x;
    let g = fraction.y;
    let b = fraction.z;
    let c000 = creative_lut_texel(base_layer, vec3<u32>(lower.x, lower.y, lower.z));
    let c100 = creative_lut_texel(base_layer, vec3<u32>(upper.x, lower.y, lower.z));
    let c010 = creative_lut_texel(base_layer, vec3<u32>(lower.x, upper.y, lower.z));
    let c110 = creative_lut_texel(base_layer, vec3<u32>(upper.x, upper.y, lower.z));
    let c001 = creative_lut_texel(base_layer, vec3<u32>(lower.x, lower.y, upper.z));
    let c101 = creative_lut_texel(base_layer, vec3<u32>(upper.x, lower.y, upper.z));
    let c011 = creative_lut_texel(base_layer, vec3<u32>(lower.x, upper.y, upper.z));
    let c111 = creative_lut_texel(base_layer, vec3<u32>(upper.x, upper.y, upper.z));
    var sampled: vec3<f32>;
    if effect.extra0.x != 0.0 {
        let along_red_bottom = mix(c000, c100, r);
        let along_red_top = mix(c010, c110, r);
        let along_red_back = mix(c001, c101, r);
        let along_red_back_top = mix(c011, c111, r);
        sampled = mix(
            mix(along_red_bottom, along_red_top, g),
            mix(along_red_back, along_red_back_top, g),
            b,
        );
    } else if (r >= g) {
        if (g >= b) {
            sampled = c000 + (c100 - c000) * r + (c110 - c100) * g + (c111 - c110) * b;
        } else if (r >= b) {
            sampled = c000 + (c100 - c000) * r + (c101 - c100) * b + (c111 - c101) * g;
        } else {
            sampled = c000 + (c001 - c000) * b + (c101 - c001) * r + (c111 - c101) * g;
        }
    } else if (b >= g) {
        sampled = c000 + (c001 - c000) * b + (c011 - c001) * g + (c111 - c011) * r;
    } else if (b >= r) {
        sampled = c000 + (c010 - c000) * g + (c011 - c010) * b + (c111 - c011) * r;
    } else {
        sampled = c000 + (c010 - c000) * g + (c110 - c010) * r + (c111 - c110) * b;
    }
    if effect.extra0.y != 0.0 {
        sampled = vec3<f32>(1.0) - sampled;
    }
    return sampled;
}

fn color_curve_texel(effect: EffectUniform, row: u32, sample: u32) -> vec4<f32> {
    return textureLoad(
        creative_lut_tex,
        vec3<i32>(i32(sample), i32(row), i32(effect.header.y)),
        0,
    );
}

fn sample_color_curve(effect: EffectUniform, row: u32, component: u32, x: f32) -> f32 {
    let last = effect.header.z - 1u;
    let scale = f32(last);
    if (x <= 0.0) {
        let first = color_curve_texel(effect, row, 0u)[component];
        let second = color_curve_texel(effect, row, 1u)[component];
        return first + (second - first) * x * scale;
    }
    if (x >= 1.0) {
        let before = color_curve_texel(effect, row, last - 1u)[component];
        let endpoint = color_curve_texel(effect, row, last)[component];
        return endpoint + (endpoint - before) * (x - 1.0) * scale;
    }
    let position = x * scale;
    let lower = u32(floor(position));
    let fraction = position - f32(lower);
    let left = color_curve_texel(effect, row, lower)[component];
    let right = color_curve_texel(effect, row, lower + 1u)[component];
    return left + (right - left) * fraction;
}

fn color_curve_rgb_to_hsv(rgb: vec3<f32>) -> vec3<f32> {
    let maximum = max(rgb.r, max(rgb.g, rgb.b));
    let minimum = min(rgb.r, min(rgb.g, rgb.b));
    let chroma = maximum - minimum;
    if (abs(chroma) <= 1.1920929e-7) {
        return vec3<f32>(0.0, 0.0, maximum);
    }
    var sector: f32;
    if (maximum == rgb.r) {
        sector = positive_mod((rgb.g - rgb.b) / chroma, 6.0);
    } else if (maximum == rgb.g) {
        sector = (rgb.b - rgb.r) / chroma + 2.0;
    } else {
        sector = (rgb.r - rgb.g) / chroma + 4.0;
    }
    var saturation = 0.0;
    if (abs(maximum) > 1.1920929e-7) {
        saturation = clamp(chroma / maximum, 0.0, 1.0);
    }
    return vec3<f32>(sector / 6.0, saturation, maximum);
}

fn color_curve_hsv_to_rgb(hue: f32, saturation: f32, value: f32) -> vec3<f32> {
    let sector = positive_mod(hue, 1.0) * 6.0;
    let chroma = value * saturation;
    let x = chroma * (1.0 - abs(positive_mod(sector, 2.0) - 1.0));
    var base: vec3<f32>;
    let index = i32(floor(sector));
    if (index == 0) {
        base = vec3<f32>(chroma, x, 0.0);
    } else if (index == 1) {
        base = vec3<f32>(x, chroma, 0.0);
    } else if (index == 2) {
        base = vec3<f32>(0.0, chroma, x);
    } else if (index == 3) {
        base = vec3<f32>(0.0, x, chroma);
    } else if (index == 4) {
        base = vec3<f32>(x, 0.0, chroma);
    } else {
        base = vec3<f32>(chroma, 0.0, x);
    }
    return base + vec3<f32>(value - chroma);
}

fn apply_color_curves(effect: EffectUniform, input: vec3<f32>) -> vec3<f32> {
    var rgb = input;
    if (effect.header.w == 0u) {
        rgb = vec3<f32>(
            sample_color_curve(effect, 0u, 0u, rgb.r),
            sample_color_curve(effect, 0u, 0u, rgb.g),
            sample_color_curve(effect, 0u, 0u, rgb.b),
        );
    } else {
        let luminance = dot(rgb, effect.params.xyz);
        let delta = sample_color_curve(effect, 0u, 0u, luminance) - luminance;
        rgb = rgb + vec3<f32>(delta);
    }
    rgb = vec3<f32>(
        sample_color_curve(effect, 0u, 1u, rgb.r),
        sample_color_curve(effect, 0u, 2u, rgb.g),
        sample_color_curve(effect, 0u, 3u, rgb.b),
    );
    if (effect.params.w < 0.5) {
        return rgb;
    }
    let hsv = color_curve_rgb_to_hsv(rgb);
    let luminance = clamp(dot(rgb, effect.params.xyz), 0.0, 1.0);
    let hue_delta = sample_color_curve(effect, 1u, 0u, hsv.x) - 0.5;
    let saturation_delta =
        sample_color_curve(effect, 1u, 1u, hsv.x) - 0.5 +
        sample_color_curve(effect, 1u, 3u, luminance) - 0.5 +
        sample_color_curve(effect, 2u, 0u, hsv.y) - 0.5;
    let value_delta =
        sample_color_curve(effect, 1u, 2u, hsv.x) - 0.5 +
        sample_color_curve(effect, 2u, 1u, hsv.y) - 0.5;
    return color_curve_hsv_to_rgb(
        positive_mod(hsv.x + hue_delta, 1.0),
        clamp(hsv.y + saturation_delta, 0.0, 1.0),
        hsv.z + value_delta,
    );
}

fn apply_hdr_grading(effect: EffectUniform, rgb: vec3<f32>) -> vec3<f32> {
    if !point_rgb_finite(rgb) { return rgb; }
    let luminance = max(dot(rgb, effect.params.xyz), 1.0e-12);
    let maximum_index = max(effect.header.z, 1u) - 1u;
    var coordinate: f32;
    if effect.header.w != 0u {
        // Wheel knots own three intervals of the shared Float32 table.
        let knots = effect.color;
        let band = select(0u, 1u, luminance >= knots.y) + select(0u, 1u, luminance >= knots.z);
        let segment_size = maximum_index / 3u;
        let first = band * segment_size;
        let last = select(first + segment_size, maximum_index, band == 2u);
        let unit = clamp((luminance - knots[band]) / (knots[band + 1u] - knots[band]), 0.0, 1.0);
        coordinate = f32(first) + unit * f32(last - first);
    } else {
        let stops = log2(luminance / 0.18);
        coordinate = clamp((stops + 12.0) / 24.0, 0.0, 1.0) * f32(maximum_index);
    }
    let lower = u32(floor(coordinate));
    let upper = min(lower + 1u, maximum_index);
    let fraction = coordinate - f32(lower);
    let base_layer = i32(effect.header.y);
    let lower0 = textureLoad(creative_lut_tex, vec3<i32>(i32(lower), 0, base_layer), 0);
    let upper0 = textureLoad(creative_lut_tex, vec3<i32>(i32(upper), 0, base_layer), 0);
    let lower1 = textureLoad(creative_lut_tex, vec3<i32>(i32(lower), 1, base_layer), 0);
    let upper1 = textureLoad(creative_lut_tex, vec3<i32>(i32(upper), 1, base_layer), 0);
    let primary = lower0 + (upper0 - lower0) * fraction;
    let secondary = lower1 + (upper1 - lower1) * fraction;
    let balanced = rgb * vec3<f32>(primary.z, primary.w, secondary.x);
    let exposed = balanced * primary.x;
    if !point_rgb_finite(exposed) { return rgb; }
    if primary.y == 1.0 { return exposed; }
    let exposed_luma = dot(exposed, effect.params.xyz);
    let result = vec3<f32>(exposed_luma) +
        (exposed - vec3<f32>(exposed_luma)) * primary.y;
    return select(rgb, result, point_rgb_finite(result));
}

fn invert_extremes(rgb: vec3<f32>) -> vec2<f32> {
    return vec2<f32>(max(rgb.r, max(rgb.g, rgb.b)), min(rgb.r, min(rgb.g, rgb.b)));
}

fn rgb_from_sextant_chroma(sextant: f32, chroma: f32) -> vec3<f32> {
    let second = chroma * (1.0 - abs(fract(sextant * 0.5) * 2.0 - 1.0));
    if (sextant < 1.0) {
        return vec3<f32>(chroma, second, 0.0);
    } else if (sextant < 2.0) {
        return vec3<f32>(second, chroma, 0.0);
    } else if (sextant < 3.0) {
        return vec3<f32>(0.0, chroma, second);
    } else if (sextant < 4.0) {
        return vec3<f32>(0.0, second, chroma);
    } else if (sextant < 5.0) {
        return vec3<f32>(second, 0.0, chroma);
    }
    return vec3<f32>(chroma, 0.0, second);
}

fn invert_rgb_from_hue_chroma_lightness(
    hue: f32,
    chroma: f32,
    lightness: f32,
) -> vec3<f32> {
    let color = rgb_from_sextant_chroma(fract(hue) * 6.0, chroma);
    return color + vec3<f32>(lightness - chroma * 0.5);
}

fn invert_hue(rgb: vec3<f32>) -> vec3<f32> {
    let extremes = invert_extremes(rgb);
    let chroma = extremes.x - extremes.y;
    if (chroma <= 1.0e-6) { return rgb; }
    let hue = invert_hue_of(rgb, extremes.x, chroma);
    let lightness = (extremes.x + extremes.y) * 0.5;
    return invert_rgb_from_hue_chroma_lightness(hue + 0.5, chroma, lightness);
}

fn invert_lightness(rgb: vec3<f32>) -> vec3<f32> {
    let extremes = invert_extremes(rgb);
    let lightness = (extremes.x + extremes.y) * 0.5;
    let shift = 1.0 - 2.0 * lightness;
    return rgb + vec3<f32>(shift);
}

fn invert_saturation(rgb: vec3<f32>) -> vec3<f32> {
    let extremes = invert_extremes(rgb);
    let chroma = extremes.x - extremes.y;
    if (chroma <= 1.0e-6) { return rgb; }
    let lightness = (extremes.x + extremes.y) * 0.5;
    let range = 1.0 - abs(2.0 * lightness - 1.0);
    if (range <= 1.0e-6 || chroma > range) { return rgb; }
    let scale = (range - chroma) / chroma;
    return vec3<f32>(lightness) + (rgb - vec3<f32>(lightness)) * scale;
}

// Standalone HSL keeps the minimum channel during rotation, then scales
// around the rotated midpoint. Saturation also applies below the hue cutoff.
fn hsl_adjust(rgb: vec3<f32>, controls: vec4<f32>) -> vec3<f32> {
    var adjusted = rgb;
    if (controls.x != 0.0) {
        let limits = invert_extremes(rgb);
        let chroma = limits.x - limits.y;
        if (chroma > 1.1920928955078125e-7 && chroma <= 3.402823466e38) {
            let raw = hue_sextant_of(rgb, limits.x, chroma);
            let shifted = select(raw, raw + 6.0, raw < 0.0) + controls.x;
            var rotated = shifted;
            if (shifted >= 6.0) {
                rotated -= 6.0;
            } else if (shifted < 0.0) {
                rotated += 6.0;
            }
            adjusted = rgb_from_sextant_chroma(rotated, chroma) + vec3<f32>(limits.y);
        }
    }
    if (controls.y != 1.0) {
        let limits = invert_extremes(adjusted);
        let midpoint = limits.x * 0.5 + limits.y * 0.5;
        adjusted = vec3<f32>(midpoint) + (adjusted - vec3<f32>(midpoint)) * controls.y;
    }
    return adjusted + vec3<f32>(controls.z);
}

fn hue_saturation_band_weight(rgb: vec3<f32>, center: f32) -> f32 {
    if (center < 0.0) { return 1.0; }
    let extremes = invert_extremes(rgb);
    let chroma = extremes.x - extremes.y;
    if (!(chroma > 1.0e-6)) { return 0.0; }
    let hue = invert_hue_of(rgb, extremes.x, chroma);
    let difference = fract(hue - center);
    var distance = difference;
    if (difference > 0.5) { distance = 1.0 - difference; }
    return 1.0 - smoothstep(1.0 / 12.0, 1.0 / 6.0, distance);
}

fn hue_saturation_shifted(rgb: vec3<f32>, controls: vec4<f32>) -> vec3<f32> {
    // controls = [hue turns, saturation scale, lightness offset, colorize amount]
    let extremes = invert_extremes(rgb);
    let lightness = (extremes.x + extremes.y) * 0.5 + controls.z;
    let chroma = extremes.x - extremes.y;
    if (!(chroma > 1.0e-6)) { return rgb + vec3<f32>(controls.z); }
    let hue = invert_hue_of(rgb, extremes.x, chroma) + controls.x;
    return invert_rgb_from_hue_chroma_lightness(hue, chroma * controls.y, lightness);
}

fn hue_saturation_tinted(rgb: vec3<f32>, tint: vec4<f32>) -> vec3<f32> {
    // tint = [tint hue turns, tint saturation fraction, tint lightness offset, band center]
    let extremes = invert_extremes(rgb);
    let lightness = (extremes.x + extremes.y) * 0.5 + tint.z;
    let range = max(1.0 - abs(2.0 * lightness - 1.0), 0.0);
    return invert_rgb_from_hue_chroma_lightness(tint.x, range * tint.y, lightness);
}

fn black_and_white_weight_at(index: u32, head: vec4<f32>, tail: vec2<f32>) -> f32 {
    // The six authored stops in hue order: red, yellow, green, cyan, blue, magenta.
    if (index == 0u) { return head.x; }
    if (index == 1u) { return head.y; }
    if (index == 2u) { return head.z; }
    if (index == 3u) { return head.w; }
    if (index == 4u) { return tail.x; }
    return tail.y;
}

fn black_and_white(rgb: vec3<f32>, head: vec4<f32>, tail: vec2<f32>, tint_amount: f32, tint: vec3<f32>) -> vec3<f32> {
    // `BlackAndWhiteGrade::apply`: the per-hue weight scales working-space
    // lightness, then the tint ramps the gray toward the authored color. Pixels
    // without a hue keep their own lightness, and no channel is clamped.
    let extremes = invert_extremes(rgb);
    let chroma = extremes.x - extremes.y;
    let lightness = (extremes.x + extremes.y) * 0.5;
    var gain = 1.0;
    if (chroma > 1.0e-6) {
        let hue = invert_hue_of(rgb, extremes.x, chroma);
        let scaled = fract(hue) * 6.0;
        let base = floor(scaled);
        let index = u32(base) % 6u;
        let next = (index + 1u) % 6u;
        let amount = scaled - base;
        let low = black_and_white_weight_at(index, head, tail);
        let high = black_and_white_weight_at(next, head, tail);
        gain = (low + (high - low) * amount) / 100.0;
    }
    let gray = lightness * gain;
    let tinted = gray + (gray * tint - vec3<f32>(gray)) * tint_amount;
    return tinted;
}

// FLM-02 grain: the hash constants are shared verbatim with the CPU kernel so
// both paths produce bit-identical noise for the same pixel.
const NOISE_SALT_RED: u32 = 0x9E3779B9u;
const NOISE_SALT_GREEN: u32 = 0x85EBCA6Bu;
const NOISE_SALT_BLUE: u32 = 0x27D4EB2Fu;
const NOISE_SALT_LUMINANCE: u32 = 0xC2B2AE35u;

fn noise_signed_grain(x: u32, y: u32, salt: u32) -> f32 {
    var hash = x * 0x9E3779B9u ^ y * 0x85EBCA6Bu ^ salt;
    hash = hash ^ (hash >> 16u);
    hash = hash * 0x7FEB352Du;
    hash = hash ^ (hash >> 15u);
    hash = hash * 0x846CA68Bu;
    hash = hash ^ (hash >> 16u);
    let bits = (hash >> 8u) & 65535u;
    return f32(bits) / 65535.0 * 2.0 - 1.0;
}

// FLM-06 JPEG damage: the quantiser and the per-cell mosaic offset mirror the
// CPU kernel term for term, including the tie-up rounding of `floor(v/d + 0.5)`.
fn jpeg_damage_quantize(value: f32, step: f32) -> f32 {
    return floor(value / step + 0.5) * step;
}

fn jpeg_damage_mosaic(x: u32, y: u32) -> f32 {
    var hash = x * 0x9E3779B9u ^ y * 0x85EBCA6Bu ^ 0x1F83D9ABu;
    hash ^= hash >> 16u;
    hash *= 0x7FEB352Du;
    hash ^= hash >> 15u;
    hash *= 0x846CA68Bu;
    hash ^= hash >> 16u;
    let bits = (hash >> 8u) & 65535u;
    return f32(bits) / 65535.0 * 2.0 - 1.0;
}

// GEN-01 ramp: the scatter jitter mirrors `RampGrade::ramp_unit_noise` and
// `noise_hash` bit for bit so a re-render is identical to the CPU kernel.
const RAMP_DITHER_SALT: u32 = 0x9E3779B9u;

fn ramp_hash(x: u32, y: u32, salt: u32) -> u32 {
    var hash = x * 0x9E3779B9u ^ y * 0x85EBCA6Bu ^ salt;
    hash = hash ^ (hash >> 16u);
    hash = hash * 0x7FEB352Du;
    hash = hash ^ (hash >> 15u);
    hash = hash * 0x846CA68Bu;
    hash = hash ^ (hash >> 16u);
    return hash;
}

fn ramp_unit_noise(x: u32, y: u32) -> f32 {
    return f32(ramp_hash(x, y, RAMP_DITHER_SALT) >> 8u) / 16777216.0;
}

// GEN-02 four-color gradient: the dither hash mirrors
// `four_color_gradient::dither_offset` / `noise::noise_hash` bit for bit, so a
// re-render is identical to the CPU kernel.
const FOUR_COLOR_GRADIENT_DITHER_SALT: u32 = 0x2545F491u;

fn four_color_gradient_hash(x: u32, y: u32, salt: u32) -> u32 {
    var hash = x * 0x9E3779B9u ^ y * 0x85EBCA6Bu ^ salt;
    hash = hash ^ (hash >> 16u);
    hash = hash * 0x7FEB352Du;
    hash = hash ^ (hash >> 15u);
    hash = hash * 0x846CA68Bu;
    hash = hash ^ (hash >> 16u);
    return hash;
}

fn four_color_gradient_noise(x: u32, y: u32) -> f32 {
    let bits = (four_color_gradient_hash(x, y, FOUR_COLOR_GRADIENT_DITHER_SALT) >> 8u) & 65535u;
    return f32(bits) / 65535.0 * 2.0 - 1.0;
}

// GEN-06 cell pattern: the field, the jitter hash and the overflow remap mirror
// `cell_pattern.rs` bit for bit, including the base-cell-local site offsets that
// keep the tiling bit-identical across a period shift. `header.y` is the cell
// type, `header.z` the overflow mode and `header.w` the invert/tiling/cycle
// flags; `params` packs size/offset/disperse, `color` the cell counts, evolution
// and contrast, and `extra0` the seed and the cycle length.
const CELL_PATTERN_EVOLUTION_BASE: u32 = 1048576u;
const CELL_PATTERN_SALT_JITTER: u32 = 0x6A09E667u;
const CELL_PATTERN_SALT_ID: u32 = 0xBB67AE85u;
const CELL_PATTERN_SALT_MIXED: u32 = 0x3C6EF372u;
const CELL_PATTERN_SALT_STRIDE: u32 = 0x9E3779B9u;

struct CellPatternField {
    f1: f32,
    f2: f32,
    winner_x: i32,
    winner_y: i32,
};

fn cell_pattern_hash(x: i32, y: i32, salt: u32) -> u32 {
    var hash = bitcast<u32>(x) * 0x9E3779B9u ^ bitcast<u32>(y) * 0x85EBCA6Bu ^ salt;
    hash = hash ^ (hash >> 16u);
    hash = hash * 0x7FEB352Du;
    hash = hash ^ (hash >> 15u);
    hash = hash * 0x846CA68Bu;
    hash = hash ^ (hash >> 16u);
    return hash;
}

fn cell_pattern_unit16(hash: u32) -> f32 {
    return f32(hash & 65535u) / 65535.0;
}

fn cell_pattern_seed_mix(seed: f32) -> u32 {
    return u32(floor(clamp(seed, 0.0, 100000.0))) * 0x9E3779B9u;
}

fn cell_pattern_jitter_at(x: i32, y: i32, salt: u32, step: u32) -> vec2<f32> {
    let hash = cell_pattern_hash(x, y, salt ^ (step * CELL_PATTERN_SALT_STRIDE));
    return vec2<f32>(
        cell_pattern_unit16(hash) * 2.0 - 1.0,
        cell_pattern_unit16(hash >> 16u) * 2.0 - 1.0,
    );
}

fn cell_pattern_jitter(x: i32, y: i32, salt: u32, step: u32, weight: f32) -> vec2<f32> {
    let first = cell_pattern_jitter_at(x, y, salt, step);
    if (weight <= 0.0) { return first; }
    let next = cell_pattern_jitter_at(x, y, salt, step + 1u);
    return first + (next - first) * weight;
}

fn cell_pattern_wrap(index: i32, period: i32) -> i32 {
    if (period <= 0) { return index; }
    var wrapped = index % period;
    if (wrapped < 0) { wrapped = wrapped + period; }
    return wrapped;
}

fn cell_pattern_field(
    q: vec2<f32>,
    frequency: f32,
    metric: u32,
    step: u32,
    weight: f32,
    jitter_salt: u32,
    cells_h: f32,
    cells_v: f32,
    tiling: bool,
    disperse: f32,
) -> CellPatternField {
    let base_x = i32(clamp(floor(q.x), -8388608.0, 8388607.0));
    let base_y = i32(clamp(floor(q.y), -8388608.0, 8388607.0));
    let local = q - vec2<f32>(f32(base_x), f32(base_y));
    var period_x = 0;
    var period_y = 0;
    if (tiling) {
        period_x = i32(max(round(cells_h * frequency), 1.0));
        period_y = i32(max(round(cells_v * frequency), 1.0));
    }
    var f1 = 1.0e9;
    var f2 = 1.0e9;
    var winner_x = base_x;
    var winner_y = base_y;
    for (var oy = -1; oy <= 1; oy = oy + 1) {
        for (var ox = -1; ox <= 1; ox = ox + 1) {
            let cell_x = base_x + ox;
            let cell_y = base_y + oy;
            var hash_x = cell_x;
            var hash_y = cell_y;
            if (tiling) {
                hash_x = cell_pattern_wrap(cell_x, period_x);
                hash_y = cell_pattern_wrap(cell_y, period_y);
            }
            let jitter = cell_pattern_jitter(hash_x, hash_y, jitter_salt, step, weight);
            let dx = local.x - (f32(ox) + 0.5 + disperse * jitter.x);
            let dy = local.y - (f32(oy) + 0.5 + disperse * jitter.y);
            var distance = sqrt(dx * dx + dy * dy);
            if (metric == 1u) { distance = abs(dx) + abs(dy); }
            if (distance < f1) {
                f2 = f1;
                f1 = distance;
                winner_x = hash_x;
                winner_y = hash_y;
            } else if (distance < f2) {
                f2 = distance;
            }
        }
    }
    return CellPatternField(f1, f2, winner_x, winner_y);
}

fn cell_pattern_luminance(x: i32, y: i32, seed_salt: u32, step: u32) -> f32 {
    return cell_pattern_unit16(
        cell_pattern_hash(
            x,
            y,
            CELL_PATTERN_SALT_ID ^ seed_salt ^ (step * CELL_PATTERN_SALT_STRIDE),
        ),
    );
}

fn cell_pattern_overflow(value: f32, mode: u32) -> f32 {
    if (mode == 1u) {
        if (value < 0.0) {
            let distance = -value;
            return distance / (1.0 + distance);
        }
        if (value > 1.0) {
            let distance = value - 1.0;
            return 1.0 - distance / (1.0 + distance);
        }
        return value;
    }
    if (mode == 2u) {
        let folded = value - 2.0 * floor(value * 0.5);
        return clamp(select(2.0 - folded, folded, folded <= 1.0), 0.0, 1.0);
    }
    return clamp(value, 0.0, 1.0);
}

fn cell_pattern_bubbles(
    q: vec2<f32>,
    frequency: f32,
    metric: u32,
    step: u32,
    weight: f32,
    seed_salt: u32,
    cells_h: f32,
    cells_v: f32,
    tiling: bool,
    disperse: f32,
    scale: f32,
    gain: f32,
    mode: u32,
) -> f32 {
    let field = cell_pattern_field(
        q,
        frequency,
        metric,
        step,
        weight,
        CELL_PATTERN_SALT_JITTER ^ seed_salt,
        cells_h,
        cells_v,
        tiling,
        disperse,
    );
    let luminance = cell_pattern_luminance(field.winner_x, field.winner_y, seed_salt, step);
    let raw = 0.5 + (0.55 + 0.30 * luminance - field.f1) * scale * gain;
    return cell_pattern_overflow(raw, mode);
}

fn cell_pattern_plates(
    q: vec2<f32>,
    frequency: f32,
    step: u32,
    weight: f32,
    seed_salt: u32,
    cells_h: f32,
    cells_v: f32,
    tiling: bool,
    disperse: f32,
    ramp: f32,
    frozen: bool,
) -> f32 {
    let field = cell_pattern_field(
        q,
        frequency,
        2u,
        step,
        weight,
        CELL_PATTERN_SALT_JITTER ^ seed_salt,
        cells_h,
        cells_v,
        tiling,
        disperse,
    );
    var luminance = cell_pattern_luminance(field.winner_x, field.winner_y, seed_salt, step);
    if (frozen) {
        luminance = cell_pattern_unit16(cell_pattern_hash(
            field.winner_x,
            field.winner_y,
            CELL_PATTERN_SALT_ID ^ seed_salt,
        ));
    }
    return luminance * clamp((field.f2 - field.f1) / ramp, 0.0, 1.0);
}

fn cell_pattern_crystallize(
    q: vec2<f32>,
    frequency: f32,
    step: u32,
    weight: f32,
    seed_salt: u32,
    cells_h: f32,
    cells_v: f32,
    tiling: bool,
    disperse: f32,
    edge_width: f32,
    frozen: bool,
) -> f32 {
    let field = cell_pattern_field(
        q,
        frequency,
        2u,
        step,
        weight,
        CELL_PATTERN_SALT_JITTER ^ seed_salt,
        cells_h,
        cells_v,
        tiling,
        disperse,
    );
    if (field.f2 - field.f1 > edge_width) {
        if (frozen) {
            return cell_pattern_unit16(cell_pattern_hash(
                field.winner_x,
                field.winner_y,
                CELL_PATTERN_SALT_ID ^ seed_salt,
            ));
        }
        return cell_pattern_luminance(field.winner_x, field.winner_y, seed_salt, step);
    }
    return 0.0;
}

fn cell_pattern_mixed(
    q: vec2<f32>,
    step: u32,
    weight: f32,
    seed_salt: u32,
    cells_h: f32,
    cells_v: f32,
    tiling: bool,
    disperse: f32,
    ramp: f32,
    gain: f32,
    mode: u32,
) -> f32 {
    let plates = cell_pattern_field(
        q,
        1.0,
        2u,
        step,
        weight,
        CELL_PATTERN_SALT_JITTER ^ seed_salt,
        cells_h,
        cells_v,
        tiling,
        disperse,
    );
    let crystals = cell_pattern_field(
        q,
        1.0,
        1u,
        step,
        weight,
        CELL_PATTERN_SALT_JITTER ^ seed_salt,
        cells_h,
        cells_v,
        tiling,
        disperse,
    );
    let pick = (cell_pattern_hash(
        plates.winner_x,
        plates.winner_y,
        CELL_PATTERN_SALT_MIXED ^ seed_salt,
    ) >> 16u) & 1u;
    if (pick == 1u) {
        let luminance = cell_pattern_luminance(crystals.winner_x, crystals.winner_y, seed_salt, step);
        return cell_pattern_overflow(
            0.5 + (0.55 + 0.30 * luminance - crystals.f1) * 6.0 * gain,
            mode,
        );
    }
    let luminance = cell_pattern_luminance(plates.winner_x, plates.winner_y, seed_salt, step);
    return cell_pattern_overflow(
        luminance * clamp((plates.f2 - plates.f1) / ramp, 0.0, 1.0),
        mode,
    );
}

fn cell_pattern_value(effect: EffectUniform, centre: vec2<f32>) -> f32 {
    let kind = effect.header.y;
    let mode = effect.header.z;
    let flags = effect.header.w;
    let invert = (flags & 1u) != 0u;
    let tiling = (flags & 2u) != 0u;
    let cycle = (flags & 4u) != 0u;
    let size = effect.params.x;
    let offset = effect.params.yz;
    let disperse = effect.params.w;
    let cells_h = effect.color.x;
    let cells_v = effect.color.y;
    let evolution = effect.color.z;
    let contrast = effect.color.w;
    let seed = effect.extra0.x;
    let revolutions = effect.extra0.y;
    let gain = contrast * 0.01;
    let edge_width = 8.0 / max(contrast, 1.0);
    let ramp = min(edge_width, 0.5);
    var step = CELL_PATTERN_EVOLUTION_BASE;
    var weight = 0.0;
    // Indices 3 (static plates) and 8 (static plates HQ) freeze the whole field.
    if (kind != 3u && kind != 8u) {
        var phase = evolution;
        if (cycle) { phase = phase - revolutions * floor(phase / revolutions); }
        phase = clamp(phase, -1048576.0, 1048576.0);
        let index = floor(phase);
        let fraction = phase - index;
        weight = fraction * fraction * (3.0 - 2.0 * fraction);
        step = u32(index + 1048576.0);
    }
    let seed_salt = cell_pattern_seed_mix(seed);
    let p = (centre - offset) / size;
    let second = p * 2.0 + vec2<f32>(0.5);
    var shaped = 0.0;
    if (kind == 0u) {
        shaped = cell_pattern_bubbles(
            p, 1.0, 2u, step, weight, seed_salt, cells_h, cells_v, tiling, disperse, 4.0, gain, mode,
        );
    } else if (kind == 1u) {
        shaped = cell_pattern_bubbles(
            p, 1.0, 1u, step, weight, seed_salt, cells_h, cells_v, tiling, disperse, 6.0, gain, mode,
        );
    } else if (kind == 2u) {
        shaped = clamp(cell_pattern_plates(
            p, 1.0, step, weight, seed_salt, cells_h, cells_v, tiling, disperse, ramp, false,
        ), 0.0, 1.0);
    } else if (kind == 3u) {
        shaped = clamp(cell_pattern_plates(
            p, 1.0, step, weight, seed_salt, cells_h, cells_v, tiling, disperse, ramp, true,
        ), 0.0, 1.0);
    } else if (kind == 4u) {
        shaped = clamp(cell_pattern_crystallize(
            p, 1.0, step, weight, seed_salt, cells_h, cells_v, tiling, disperse, edge_width, false,
        ), 0.0, 1.0);
    } else if (kind == 5u) {
        let field = cell_pattern_field(
            p,
            1.0,
            2u,
            step,
            weight,
            CELL_PATTERN_SALT_JITTER ^ seed_salt,
            cells_h,
            cells_v,
            tiling,
            disperse,
        );
        shaped = cell_pattern_overflow(0.5 + (0.62 - field.f1 * field.f1) * 2.5 * gain, mode);
    } else if (kind == 6u) {
        let first = cell_pattern_bubbles(
            p, 1.0, 1u, step, weight, seed_salt, cells_h, cells_v, tiling, disperse, 6.0, gain, mode,
        );
        let next = cell_pattern_bubbles(
            second, 2.0, 1u, step, weight, seed_salt, cells_h, cells_v, tiling, disperse, 6.0, gain, mode,
        );
        shaped = 0.65 * first + 0.35 * next;
    } else if (kind == 7u) {
        let first = cell_pattern_plates(
            p, 1.0, step, weight, seed_salt, cells_h, cells_v, tiling, disperse, ramp, false,
        );
        let next = cell_pattern_plates(
            second, 2.0, step, weight, seed_salt, cells_h, cells_v, tiling, disperse, ramp, false,
        );
        shaped = clamp(0.65 * first + 0.35 * next, 0.0, 1.0);
    } else if (kind == 8u) {
        let first = cell_pattern_plates(
            p, 1.0, step, weight, seed_salt, cells_h, cells_v, tiling, disperse, ramp, true,
        );
        let next = cell_pattern_plates(
            second, 2.0, step, weight, seed_salt, cells_h, cells_v, tiling, disperse, ramp, true,
        );
        shaped = clamp(0.65 * first + 0.35 * next, 0.0, 1.0);
    } else if (kind == 9u) {
        let first = cell_pattern_crystallize(
            p, 1.0, step, weight, seed_salt, cells_h, cells_v, tiling, disperse, edge_width, false,
        );
        let next = cell_pattern_crystallize(
            second, 2.0, step, weight, seed_salt, cells_h, cells_v, tiling, disperse, edge_width, false,
        );
        shaped = clamp(0.65 * first + 0.35 * next, 0.0, 1.0);
    } else if (kind == 10u) {
        shaped = cell_pattern_mixed(
            p, step, weight, seed_salt, cells_h, cells_v, tiling, disperse, ramp, gain, mode,
        );
    } else {
        let field = cell_pattern_field(
            p,
            1.0,
            2u,
            step,
            weight,
            CELL_PATTERN_SALT_JITTER ^ seed_salt,
            cells_h,
            cells_v,
            tiling,
            disperse,
        );
        let gap = field.f2 - field.f1;
        shaped = cell_pattern_overflow(0.5 + (0.40 - abs(gap - 0.18) * 5.0) * gain, mode);
    }
    if (invert) { shaped = 1.0 - shaped; }
    return clamp(shaped, 0.0, 1.0);
}

struct FractalEscape {
    escaped: bool,
    iterations: u32,
    fraction: f32,
    last_z: vec2<f32>,
};

fn fractal_complex_mul(a: vec2<f32>, b: vec2<f32>) -> vec2<f32> {
    // Keep the two products in their own locals: DXC may otherwise contract
    // `a * b - c * d` into an fma, which would move the escape fraction by
    // one ulp relative to the Rust kernel's fixed multiply/subtract order.
    let real_left = a.x * b.x;
    let real_right = a.y * b.y;
    let imag_left = a.x * b.y;
    let imag_right = a.y * b.x;
    return vec2<f32>(real_left - real_right, imag_left + imag_right);
}

fn fractal_complex_add(a: vec2<f32>, b: vec2<f32>) -> vec2<f32> {
    return a + b;
}

// The one reciprocal in the fractal shader, mirroring the Rust
// `apply_inversion` exactly. Inverse modes funnel through this function.
fn fractal_inversion(value: vec2<f32>, post: vec2<f32>) -> vec2<f32> {
    let r2_real = value.x * value.x;
    let r2_imag = value.y * value.y;
    let r2 = r2_real + r2_imag;
    let r2_safe = max(r2, 1.0e-30);
    return vec2<f32>(value.x / r2_safe + post.x, -(value.y / r2_safe) + post.y);
}

fn fractal_hue_rgb(hue: f32) -> vec3<f32> {
    let t = (hue - floor(hue)) * 6.0;
    return vec3<f32>(
        clamp(abs(t - 3.0) - 1.0, 0.0, 1.0),
        clamp(2.0 - abs(t - 2.0), 0.0, 1.0),
        clamp(2.0 - abs(t - 4.0), 0.0, 1.0),
    );
}

fn fractal_atan_turns(y: f32, x: f32) -> f32 {
    let ax = abs(x);
    let ay = abs(y);
    let steep = ay > ax;
    let t = select(
        ay / max(ax, 1.0e-30),
        ax / max(ay, 1.0e-30),
        steep,
    );
    let a = t * (0.125 + 0.04345 * (1.0 - t));
    let quarter = select(a, 0.25 - a, steep);
    let half = select(quarter, 1.0 - quarter, y < 0.0);
    let turn = select(half, 0.5 - half, x < 0.0);
    return turn - floor(turn);
}

fn fractal_escape(
    constant: vec2<f32>,
    start: vec2<f32>,
    equation: u32,
    max_iterations: u32,
) -> FractalEscape {
    // The bailout is derived from the constant itself, so `|z| == bailout` is a
    // common exact tie: the first iterate is the constant. A few ulp of
    // headroom keeps that tie from being decided by whether DXC fuses one of
    // the two squared-norm sums. Must match `fractal.rs` exactly.
    let bailout_real = constant.x * constant.x;
    let bailout_imag = constant.y * constant.y;
    let bailout_r2 = max(bailout_real + bailout_imag, 4.0) * 1.000001;
    var z = start;
    var last_r2 = 0.0;
    var iterations = 0u;
    var fraction = 0.0;
    var escaped = false;
    for (var step = 0u; step < max_iterations; step = step + 1u) {
        let r2_real = z.x * z.x;
        let r2_imag = z.y * z.y;
        let r2 = r2_real + r2_imag;
        if (r2 > bailout_r2) {
            fraction = clamp(
                (r2 - bailout_r2) / max(r2 - last_r2, 1.0e-30),
                0.0,
                1.0,
            );
            escaped = true;
            break;
        }
        last_r2 = r2;
        let squared = fractal_complex_mul(z, z);
        var next = squared;
        if (equation == 2u) {
            next = fractal_complex_mul(squared, z);
        } else if (equation == 3u) {
            let fourth = fractal_complex_mul(squared, squared);
            next = fractal_complex_mul(fourth, z);
        } else if (equation == 4u) {
            let fourth = fractal_complex_mul(squared, squared);
            let sixth = fractal_complex_mul(fourth, squared);
            next = fractal_complex_mul(sixth, z);
        }
        z = fractal_complex_add(next, constant);
        iterations = iterations + 1u;
    }
    if (!escaped) {
        iterations = max_iterations;
    }
    return FractalEscape(escaped, iterations, fraction, z);
}

fn fractal_palette_rgb(
    palette: u32,
    w: f32,
    band: f32,
    hue_turns: f32,
    last_z: vec2<f32>,
    cycle_steps: f32,
    edge_highlight: f32,
) -> vec3<f32> {
    if (palette == 4u) {
        return fractal_hue_rgb(hue_turns);
    }
    let k = hue_turns + band * (1.0 / cycle_steps);
    var rgb = vec3<f32>(0.0);
    if (palette == 1u) {
        rgb = vec3<f32>(w) * (vec3<f32>(0.5) + 0.5 * fractal_hue_rgb(k));
    } else if (palette == 2u) {
        rgb = fractal_hue_rgb(k);
    } else if (palette == 3u) {
        let value = band - 2.0 * floor(band * 0.5);
        rgb = vec3<f32>(value);
    } else if (palette == 5u) {
        rgb = fractal_hue_rgb(fractal_atan_turns(last_z.y, last_z.x) + hue_turns);
    } else if (palette == 6u) {
        rgb = vec3<f32>(1.0 - abs(2.0 * w - 1.0));
    } else {
        let q = min(floor(w * 4.0), 3.0);
        let c0 = vec3<f32>(0.15, 0.85, 0.25);
        let c1 = vec3<f32>(0.85, 0.30, 0.85);
        let c2 = vec3<f32>(0.95, 0.95, 0.95);
        let c3 = vec3<f32>(0.95, 0.55, 0.10);
        rgb = c0;
        if (q > 0.5) { rgb = c1; }
        if (q > 1.5) { rgb = c2; }
        if (q > 2.5) { rgb = c3; }
    }
    if (edge_highlight > 0.0) {
        let distance = min(w, 1.0 - w);
        let width = edge_highlight * 0.05;
        let edge = clamp((width - distance) / max(width, 0.02), 0.0, 1.0);
        rgb = rgb + (vec3<f32>(1.0) - rgb) * edge;
    }
    return rgb;
}

fn fractal_point(effect: EffectUniform, x: f32, y: f32) -> vec4<f32> {
    let set_choice = effect.header.y;
    let equation = effect.header.z;
    let iterations = effect.header.w;
    let inverse_iterations = 1.0 / f32(iterations);
    let width = max(uniforms.geometry.z, 1.0);
    let height = max(uniforms.geometry.w, 1.0);
    let half = max(min(width, height) * 0.5, 1.0);
    let mandelbrot_family = set_choice <= 4u;
    let julia = vec2<f32>(effect.params.w, effect.color.x);
    let centre = select(julia, effect.params.xy, mandelbrot_family);
    let inverse = (set_choice == 2u) || (set_choice == 4u) || (set_choice == 6u);
    let starts_at_julia = (set_choice == 3u) || (set_choice == 4u);
    let post = effect.color.zw;
    let view = vec2<f32>(
        centre.x + ((x - width * 0.5) / half) * effect.extra2.y,
        centre.y + ((y - height * 0.5) / half) * effect.extra2.y,
    );

    var constant = view;
    var start = vec2<f32>(0.0);
    if (mandelbrot_family) {
        if (inverse) { constant = fractal_inversion(view, post); }
        if (starts_at_julia) { start = julia; }
    } else {
        constant = julia;
        start = select(view, fractal_inversion(view, post), inverse);
    }

    let field = fractal_escape(constant, start, equation, iterations);
    let inside = !field.escaped;
    let u = select(1.0, (f32(field.iterations) + field.fraction) * inverse_iterations, field.escaped);
    let hue_turns = effect.extra0.w * (1.0 / 360.0);
    let palette = u32(effect.extra0.z);
    var rgb = vec3<f32>(0.0);
    var alpha = 1.0;
    if (palette == 4u) {
        let visible = select(inside, !inside, effect.extra0.y > 0.5);
        rgb = fractal_hue_rgb(hue_turns);
        alpha = select(0.0, 1.0, visible);
    } else {
        if (!inside) {
            let phase = u * effect.extra1.x + effect.extra1.y * (1.0 / 360.0);
            let band = floor(phase);
            let w = phase - band;
            rgb = fractal_palette_rgb(
                palette,
                w,
                band,
                hue_turns,
                field.last_z,
                effect.extra1.x,
                effect.extra1.z,
            );
        }
        if (effect.extra0.y > 0.5 && inside) {
            alpha = 0.0;
        }
    }

    if (effect.extra0.x > 0.0 && !inside) {
        let ghost_iterations = max(16u, iterations / 4u);
        var ghost_constant = view;
        var ghost_start = vec2<f32>(0.0);
        if (mandelbrot_family) {
            ghost_constant = julia;
            ghost_start = view;
        }
        let ghost = fractal_escape(ghost_constant, ghost_start, equation, ghost_iterations);
        let ghost_inside = !ghost.escaped;
        let ghost_u = select(
            1.0,
            (f32(ghost.iterations) + ghost.fraction) * (1.0 / f32(ghost_iterations)),
            ghost.escaped,
        );
        var ghost_rgb = vec3<f32>(0.0);
        if (!ghost_inside) {
            let phase = ghost_u * effect.extra1.x + effect.extra1.y * (1.0 / 360.0);
            let band = floor(phase);
            let w = phase - band;
            ghost_rgb = fractal_palette_rgb(
                palette,
                w,
                band,
                hue_turns,
                ghost.last_z,
                effect.extra1.x,
                0.0,
            );
        }
        rgb = max(rgb, ghost_rgb * effect.extra0.x);
    }
    return vec4<f32>(rgb, alpha);
}

fn fractal_value(effect: EffectUniform, origin: vec2<f32>) -> vec4<f32> {
    let side = u32(effect.extra2.x);
    if (side <= 1u) {
        return fractal_point(effect, origin.x + 0.5, origin.y + 0.5);
    }
    let step = 1.0 / f32(side);
    var sum = vec4<f32>(0.0);
    for (var sub_y = 0u; sub_y < side; sub_y = sub_y + 1u) {
        for (var sub_x = 0u; sub_x < side; sub_x = sub_x + 1u) {
            let x = origin.x + (f32(sub_x) + 0.5) * step;
            let y = origin.y + (f32(sub_y) + 0.5) * step;
            sum = sum + fractal_point(effect, x, y);
        }
    }
    return sum * (1.0 / f32(side * side));
}

// `ExtractGrade`: params.x is the channel, params.y the black point,
// params.z the white point and params.w the invert toggle; extra0.xy are the
// softness around each point.
fn extract_smoothstep(ratio: f32) -> f32 {
    let clamped = clamp(ratio, 0.0, 1.0);
    return clamped * clamped * (3.0 - 2.0 * clamped);
}

fn extract_matte(value: f32, effect: EffectUniform) -> f32 {
    let black = effect.params.y;
    let white = effect.params.z;
    let black_softness = effect.extra0.x;
    let white_softness = effect.extra0.y;
    let lower = select(
        select(0.0, 1.0, value >= black),
        extract_smoothstep((value - (black - black_softness)) / (2.0 * black_softness)),
        black_softness > 1.0e-6
    );
    let upper = select(
        select(1.0, 0.0, value > white),
        1.0 - extract_smoothstep((value - (white - white_softness)) / (2.0 * white_softness)),
        white_softness > 1.0e-6
    );
    let matte = clamp(lower * upper, 0.0, 1.0);
    return select(matte, 1.0 - matte, effect.params.w > 0.5);
}

fn levels_map(value: f32, effect: EffectUniform) -> f32 {
    let input_black = effect.params.x;
    let input_white = effect.params.y;
    let gamma = effect.params.z;
    let output_black = effect.params.w;
    let output_white = effect.extra0.x;
    let span = input_white - input_black;
    // A degenerate input range is a hard step at the black point, exactly as the
    // CPU kernel documents it. Both arms of the select are evaluated, so the
    // divisor is guarded instead of the division.
    let degenerate = abs(span) <= 0.0;
    let normalized = (value - input_black) / select(span, 1.0, degenerate);
    let stepped = select(0.0, 1.0, value > input_black);
    let base = select(normalized, stepped, degenerate);
    // Gamma above one brightens, so the exponent is its reciprocal.
    let shaped = pow(max(base, 0.0), 1.0 / gamma);
    let mapped = output_black + shaped * (output_white - output_black);
    // The two clipping menus: 1 is off, 2 clamps into the output range and 3
    // clamps into the display range. Each end of the output range is authored
    // by its own menu.
    let black_clip = effect.extra0.z;
    let low = select(
        select(min(output_black, output_white), 0.0, black_clip > 2.5),
        -3.4028235e38,
        black_clip < 1.5
    );
    let white_clip = effect.extra0.w;
    let high = select(
        select(max(output_black, output_white), 1.0, white_clip > 2.5),
        3.4028235e38,
        white_clip < 1.5
    );
    return clamp(mapped, low, high);
}

fn arithmetic_quantise(sample: f32) -> i32 {
    // The CPU kernel reads the sample as an eight-bit value, so the sample is
    // first clamped into the display range and then rounded half away from zero,
    // matching `f32::round` on the CPU side.
    return i32(floor(clamp(sample, 0.0, 1.0) * 255.0 + 0.5));
}

fn arithmetic_combine(channel: f32, value: f32, operation: i32, clip_result: bool) -> f32 {
    // The thirteen operators are numbered like the menu: 0 and, 1 or, 2 xor,
    // 3 add, 4 subtract, 5 multiply, 6 difference, 7 min, 8 max, 9 block above,
    // 10 block below, 11 slice, 12 screen. The bitwise operators combine the
    // eight-bit readings, the rest combine the float samples, exactly like the
    // CPU grade.
    let k = arithmetic_quantise(channel);
    let v = arithmetic_quantise(value);
    var result = channel;
    switch operation {
        case 0: {
            result = f32(k & v) / 255.0;
        }
        case 1: {
            result = f32(k | v) / 255.0;
        }
        case 2: {
            result = f32(k ^ v) / 255.0;
        }
        case 3: {
            result = channel + value;
        }
        case 4: {
            result = channel - value;
        }
        case 5: {
            result = channel * value;
        }
        case 6: {
            result = abs(channel - value);
        }
        case 7: {
            result = min(channel, value);
        }
        case 8: {
            result = max(channel, value);
        }
        case 9: {
            result = select(channel, 0.0, channel > value);
        }
        case 10: {
            result = select(channel, 0.0, channel < value);
        }
        case 11: {
            result = select(0.0, 1.0, channel > value);
        }
        default: {
            result = 1.0 - (1.0 - channel) * (1.0 - value);
        }
    }
    if clip_result {
        result = clamp(result, 0.0, 1.0);
    }
    return result;
}

fn leave_color_hue(colour: vec3<f32>) -> f32 {
    // `LeaveColorMatch::Hue`: the maximum/minimum difference expression the CPU
    // kernel uses, written so both sides evaluate the same sectors. A grey
    // sample has no hue; the red arm wraps a negative sector into the top of the
    // circle instead of taking a remainder.
    let maximum = max(colour.r, max(colour.g, colour.b));
    let minimum = min(colour.r, min(colour.g, colour.b));
    let delta = maximum - minimum;
    if (delta == 0.0) {
        return 0.0;
    }
    if (maximum == colour.r) {
        let sector = (colour.g - colour.b) / delta;
        if (sector < 0.0) {
            return (sector + 6.0) / 6.0;
        }
        return sector / 6.0;
    }
    if (maximum == colour.g) {
        return ((colour.b - colour.r) / delta + 2.0) / 6.0;
    }
    return ((colour.r - colour.g) / delta + 4.0) / 6.0;
}

fn change_to_color_chroma_limit(colour: vec3<f32>) -> f32 {
    // The same `max(r, g, b, 1e-4)` normaliser the CPU kernel divides by, so a
    // black sample cannot produce a division by zero.
    return max(max(colour.r, colour.g), max(colour.b, 0.0001));
}

fn change_to_color_normalised_chroma(colour: vec3<f32>) -> vec3<f32> {
    return colour / vec3<f32>(change_to_color_chroma_limit(colour));
}

fn change_to_color_hue(colour: vec3<f32>) -> f32 {
    // Copied from `leave_color_hue` on purpose: the two point effects must agree
    // at the red boundary, and sharing the helper would tie two independently
    // authored readings together.
    let maximum = max(colour.r, max(colour.g, colour.b));
    let minimum = min(colour.r, min(colour.g, colour.b));
    let delta = maximum - minimum;
    if (delta == 0.0) {
        return 0.0;
    }
    if (maximum == colour.r) {
        let sector = (colour.g - colour.b) / delta;
        if (sector < 0.0) {
            return (sector + 6.0) / 6.0;
        }
        return sector / 6.0;
    }
    if (maximum == colour.g) {
        return ((colour.b - colour.r) / delta + 2.0) / 6.0;
    }
    return ((colour.r - colour.g) / delta + 4.0) / 6.0;
}

fn change_to_color_saturation(colour: vec3<f32>) -> f32 {
    let maximum = max(colour.r, max(colour.g, colour.b));
    let minimum = min(colour.r, min(colour.g, colour.b));
    return (maximum - minimum) / max(maximum, 0.0001);
}

fn change_to_color_lightness(colour: vec3<f32>) -> f32 {
    return max(colour.r, max(colour.g, colour.b));
}

fn change_to_color_wrap(value: f32) -> f32 {
    // Shortest signed arc: `x - floor(x + 0.5)` lands in `-0.5..=0.5`.
    return value - floor(value + 0.5);
}

fn change_to_color_fract(value: f32) -> f32 {
    return value - floor(value);
}

fn change_to_color_hsv_to_rgb(hue: f32, saturation: f32, lightness: f32) -> vec3<f32> {
    // The same six sectors `hsv_channel` spells as a match, unrolled into the
    // five constant comparisons the shader is allowed to use.
    if (saturation <= 0.0) {
        return vec3<f32>(lightness);
    }
    let sextant = change_to_color_fract(hue) * 6.0;
    let chroma = lightness * saturation;
    let x = chroma * (1.0 - abs(sextant - 2.0 * floor(sextant * 0.5) - 1.0));
    // Sectors 0 and 1 rise from red to yellow and yellow to green; sectors 2
    // and 3 fall from green to cyan and cyan to blue. Each adjacent pair is one
    // select over the same two candidates. `select(f, t, cond)` takes `t` when
    // the condition holds, so the operands are ordered "later sector first".
    let rising = select(
        vec3<f32>(x, chroma, 0.0),
        vec3<f32>(chroma, x, 0.0),
        sextant < 1.0,
    );
    let falling = select(
        vec3<f32>(0.0, x, chroma),
        vec3<f32>(0.0, chroma, x),
        sextant < 3.0,
    );
    // The low half spans sectors 0..3, the high half 4..5.
    let low = select(falling, rising, sextant < 2.0);
    let high = select(
        vec3<f32>(chroma, 0.0, x),
        vec3<f32>(x, 0.0, chroma),
        sextant < 5.0,
    );
    let base = select(high, low, sextant < 4.0);
    return base + vec3<f32>(lightness - chroma);
}

fn change_to_color_weight(colour: vec3<f32>, effect: EffectUniform) -> f32 {
    // `d = ||ĉ − k̂|| / √3` against the chroma-normalised source, then the
    // Hermite ramp from one at the source to zero past the authored softness.
    let sample = change_to_color_normalised_chroma(colour);
    let source = change_to_color_normalised_chroma(effect.extra0.xyz);
    let difference = sample - source;
    let distance = sqrt(dot(difference, difference)) * 0.5773503;
    let edge = max(effect.params.w, 0.0) + 0.0001;
    let t = clamp(distance / edge, 0.0, 1.0);
    return 1.0 - t * t * (3.0 - 2.0 * t);
}

// COL-20 colour map helpers. The five palette stops are packed across the
// colour and extra cells; `palette_map_stop` is the one place that knows the lane
// layout and mirrors the Rust `PaletteMapGpuControls` packing one for one.
fn palette_map_stop(index: u32, effect: EffectUniform) -> vec3<f32> {
    if (index == 0u) {
        return vec3<f32>(effect.extra1.x, effect.extra1.y, effect.extra1.z);
    }
    if (index == 1u) {
        return vec3<f32>(effect.extra1.w, effect.extra2.x, effect.extra2.y);
    }
    if (index == 2u) {
        return vec3<f32>(effect.extra2.z, effect.extra2.w, effect.extra3.x);
    }
    if (index == 3u) {
        return vec3<f32>(effect.extra3.y, effect.extra3.z, effect.extra3.w);
    }
    return vec3<f32>(effect.color.w, effect.extra0.z, effect.extra0.w);
}

fn palette_map_mix(left: f32, right: f32, weight: f32) -> f32 {
    return left * (1.0 - weight) + right * weight;
}

fn palette_map_hue(rgb: vec3<f32>) -> f32 {
    let maximum = max(rgb.x, max(rgb.y, rgb.z));
    let minimum = min(rgb.x, min(rgb.y, rgb.z));
    let delta = maximum - minimum;
    if (delta == 0.0) {
        return 0.0;
    }
    if (maximum == rgb.x) {
        let sector = (rgb.y - rgb.z) / delta;
        if (sector < 0.0) {
            return (sector + 6.0) / 6.0;
        }
        return sector / 6.0;
    }
    if (maximum == rgb.y) {
        return ((rgb.z - rgb.x) / delta + 2.0) / 6.0;
    }
    return ((rgb.x - rgb.y) / delta + 4.0) / 6.0;
}

fn palette_map_saturation(rgb: vec3<f32>) -> f32 {
    let maximum = max(rgb.x, max(rgb.y, rgb.z));
    let minimum = min(rgb.x, min(rgb.y, rgb.z));
    if (maximum > 0.0) {
        return 1.0 - minimum / maximum;
    }
    return 0.0;
}

fn palette_map_lightness(rgb: vec3<f32>) -> f32 {
    let maximum = max(rgb.x, max(rgb.y, rgb.z));
    let minimum = min(rgb.x, min(rgb.y, rgb.z));
    return (maximum + minimum) * 0.5;
}

fn palette_map_hsv_to_rgb(hue: f32, saturation: f32, value: f32) -> vec3<f32> {
    if (saturation <= 0.0) {
        return vec3<f32>(value, value, value);
    }
    let h6 = fract(hue) * 6.0;
    let sector = floor(h6);
    let f = h6 - sector;
    let p = value * (1.0 - saturation);
    let q = value * (1.0 - saturation * f);
    let t = value * (1.0 - saturation * (1.0 - f));
    if (sector < 1.0) {
        return vec3<f32>(value, t, p);
    }
    if (sector < 2.0) {
        return vec3<f32>(q, value, p);
    }
    if (sector < 3.0) {
        return vec3<f32>(p, value, t);
    }
    if (sector < 4.0) {
        return vec3<f32>(p, q, value);
    }
    if (sector < 5.0) {
        return vec3<f32>(t, p, value);
    }
    return vec3<f32>(value, p, q);
}

fn point_hsl_to_rgb(hue: f32, saturation: f32, lightness: f32) -> vec3<f32> {
    if (saturation <= 0.0) {
        return vec3<f32>(lightness, lightness, lightness);
    }
    let chroma = (1.0 - abs(2.0 * lightness - 1.0)) * saturation;
    let h6 = fract(hue) * 6.0;
    let sector = floor(h6);
    let second = chroma * (1.0 - abs(h6 - 2.0 * floor(h6 * 0.5) - 1.0));
    var rgb = vec3<f32>(0.0, 0.0, 0.0);
    if (sector < 1.0) {
        rgb = vec3<f32>(chroma, second, 0.0);
    } else if (sector < 2.0) {
        rgb = vec3<f32>(second, chroma, 0.0);
    } else if (sector < 3.0) {
        rgb = vec3<f32>(0.0, chroma, second);
    } else if (sector < 4.0) {
        rgb = vec3<f32>(0.0, second, chroma);
    } else if (sector < 5.0) {
        rgb = vec3<f32>(second, 0.0, chroma);
    } else {
        rgb = vec3<f32>(chroma, 0.0, second);
    }
    let base = lightness - chroma * 0.5;
    return rgb + vec3<f32>(base, base, base);
}

fn palette_map_phase(pixel: vec4<f32>, source: u32) -> f32 {
    if (source == 0u) {
        return dot(pixel.rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
    }
    if (source == 1u) {
        return pixel.r;
    }
    if (source == 2u) {
        return pixel.g;
    }
    if (source == 3u) {
        return pixel.b;
    }
    if (source == 4u) {
        return palette_map_hue(pixel.rgb);
    }
    if (source == 5u) {
        return palette_map_lightness(pixel.rgb);
    }
    if (source == 6u) {
        return palette_map_saturation(pixel.rgb);
    }
    if (source == 7u) {
        return max(pixel.r, max(pixel.g, pixel.b));
    }
    if (source == 8u) {
        return clamp(pixel.a, 0.0, 1.0);
    }
    return 0.0;
}

fn palette_map_add(first: f32, second: f32, mode: u32) -> f32 {
    if (mode == 0u) {
        return fract(first + second);
    }
    if (mode == 1u) {
        return min(first + second, 1.0);
    }
    if (mode == 2u) {
        return 0.5 * (first + second);
    }
    return 1.0 - (1.0 - first) * (1.0 - second);
}

fn palette_map_palette(effect: EffectUniform, t: f32) -> vec4<f32> {
    let x = fract(t) * 5.0;
    let index = u32(floor(x));
    let f = x - floor(x);
    let first = palette_map_stop(min(index, 4u), effect);
    let second = palette_map_stop((index + 1u) % 5u, effect);
    let weight = f * f * (3.0 - 2.0 * f);
    let hue = fract(first.x + (fract(second.x - first.x + 1.5) - 0.5) * weight);
    let saturation = palette_map_mix(first.y, second.y, weight);
    let value = palette_map_mix(first.z, second.z, weight);
    let colour = palette_map_hsv_to_rgb(hue, saturation, value);
    let code = (effect.header.z >> 16u) & 0xFFu;
    var alpha = 1.0;
    // Only `Alpha Ramp` (menu index 1) carries a per-sample alpha; every other
    // palette is fully opaque. `None` is index 34 and never reaches here.
    if (code == 1u) {
        alpha = t;
    }
    return vec4<f32>(colour, alpha);
}

fn palette_map_match(effect: EffectUniform, pixel: vec4<f32>) -> f32 {
    let mode = effect.header.y >> 24u;
    if (mode == 0u) {
        return 1.0;
    }
    var distance = 0.0;
    if (mode == 1u) {
        let difference = pixel.rgb - effect.color.rgb;
        distance = min(sqrt(dot(difference, difference)) * 0.5773503, 1.0);
    } else if (mode == 2u) {
        let delta = abs(palette_map_hue(pixel.rgb) - palette_map_hue(effect.color.rgb));
        distance = 2.0 * min(delta, 1.0 - delta);
    } else {
        let delta = abs(palette_map_hue(pixel.rgb) - palette_map_hue(effect.color.rgb));
        let hue_distance = 2.0 * min(delta, 1.0 - delta);
        let saturation_distance =
            abs(palette_map_saturation(pixel.rgb) - palette_map_saturation(effect.color.rgb));
        distance = min(
            sqrt(hue_distance * hue_distance + saturation_distance * saturation_distance)
                * 0.70710678,
            1.0,
        );
    }
    let tolerance = effect.extra0.y;
    let softness = effect.extra0.x;
    if (softness <= 0.0) {
        if (distance <= tolerance) {
            return 1.0;
        }
        return 0.0;
    }
    let ramp = clamp((distance - tolerance) / softness, 0.0, 1.0);
    return 1.0 - ramp * ramp * (3.0 - 2.0 * ramp);
}

fn palette_map_matte(effect: EffectUniform, pixel: vec4<f32>) -> f32 {
    let mode = (effect.header.z >> 8u) & 0xFFu;
    var weight = 1.0;
    if (mode == 1u) {
        weight = dot(pixel.rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
    } else if (mode == 2u) {
        weight = pixel.a;
    } else if (mode == 3u) {
        weight = 1.0 - dot(pixel.rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
    } else if (mode == 4u) {
        weight = 1.0 - pixel.a;
    }
    return clamp(weight, 0.0, 1.0);
}

fn palette_map_modify(pixel: vec4<f32>, palette: vec4<f32>, code: u32) -> vec3<f32> {
    let source = pixel.rgb;
    let colour = palette.rgb;
    if (code == 0u) {
        return colour;
    }
    if (code == 1u) {
        return vec3<f32>(colour.x, source.y, source.z);
    }
    if (code == 2u) {
        return vec3<f32>(source.x, colour.y, source.z);
    }
    if (code == 3u) {
        return vec3<f32>(source.x, source.y, colour.z);
    }
    if (code == 4u) {
        return vec3<f32>(colour.x, colour.y, source.z);
    }
    if (code == 5u) {
        return vec3<f32>(source.x, colour.y, colour.z);
    }
    if (code == 6u) {
        return vec3<f32>(colour.x, source.y, colour.z);
    }
    if (code == 7u) {
        return source;
    }
    if (code == 8u) {
        return point_hsl_to_rgb(
            palette_map_hue(colour),
            palette_map_saturation(source),
            palette_map_lightness(source),
        );
    }
    if (code == 9u) {
        return point_hsl_to_rgb(
            palette_map_hue(source),
            palette_map_saturation(source),
            palette_map_lightness(colour),
        );
    }
    if (code == 10u) {
        return point_hsl_to_rgb(
            palette_map_hue(source),
            palette_map_saturation(colour),
            palette_map_lightness(source),
        );
    }
    if (code == 11u) {
        return point_hsl_to_rgb(
            palette_map_hue(colour),
            palette_map_saturation(source),
            palette_map_lightness(colour),
        );
    }
    if (code == 12u) {
        return point_hsl_to_rgb(
            palette_map_hue(source),
            palette_map_saturation(colour),
            palette_map_lightness(colour),
        );
    }
    return point_hsl_to_rgb(
        palette_map_hue(colour),
        palette_map_saturation(colour),
        palette_map_lightness(source),
    );
}

fn test_signals_column(column: u32, width: u32, count: u32) -> u32 {
    if (width == 0u) { return 0u; }
    return min((column * count) / width, count - 1u);
}

// The seven 75% SMPTE bars: white, yellow, cyan, green, magenta, red, blue.
fn test_signals_bar(index: u32) -> vec3<f32> {
    if (index == 0u) { return vec3<f32>(0.75); }
    if (index == 1u) { return vec3<f32>(0.75, 0.75, 0.0); }
    if (index == 2u) { return vec3<f32>(0.0, 0.75, 0.75); }
    if (index == 3u) { return vec3<f32>(0.0, 0.75, 0.0); }
    if (index == 4u) { return vec3<f32>(0.75, 0.0, 0.75); }
    if (index == 5u) { return vec3<f32>(0.75, 0.0, 0.0); }
    return vec3<f32>(0.0, 0.0, 0.75);
}

// The reverse bars of the lower third: blue, black, magenta, black, cyan,
// black, white.
fn test_signals_reverse_bar(index: u32) -> vec3<f32> {
    if (index == 0u) { return vec3<f32>(0.0, 0.0, 0.75); }
    if (index == 2u) { return vec3<f32>(0.75, 0.0, 0.75); }
    if (index == 4u) { return vec3<f32>(0.0, 0.75, 0.75); }
    if (index == 6u) { return vec3<f32>(0.75); }
    return vec3<f32>(0.0);
}

fn test_signals_radius_squared(column: u32, row: u32, width: u32, height: u32) -> f32 {
    let centre_x = (f32(width) - 1.0) * 0.5;
    let centre_y = (f32(height) - 1.0) * 0.5;
    let dx = f32(column) - centre_x;
    let dy = f32(row) - centre_y;
    return dx * dx + dy * dy;
}

fn test_signals_abs_diff(a: u32, b: u32) -> u32 {
    if (a >= b) { return a - b; }
    return b - a;
}

fn test_signals_pattern(pattern: u32, column: u32, row: u32, width: u32, height: u32) -> vec3<f32> {
    if (pattern == 0u) {
        let band = (row * 3u) / height;
        if (band < 2u) { return test_signals_bar(test_signals_column(column, width, 7u)); }
        if (column * 2u < width) {
            return test_signals_reverse_bar(test_signals_column(column * 2u, width, 7u));
        }
        let pluge_start = (width * 7u) / 8u;
        if (width > pluge_start && column >= pluge_start) {
            let step = test_signals_column(column - pluge_start, width - pluge_start, 3u);
            if (step == 0u) { return vec3<f32>(-0.04); }
            if (step == 1u) { return vec3<f32>(0.0); }
            return vec3<f32>(0.04);
        }
        return vec3<f32>(0.0);
    }
    if (pattern == 1u) {
        let level = f32(test_signals_column(column, width, 11u)) / 10.0;
        return vec3<f32>(level);
    }
    if (pattern == 2u) {
        let level = f32(test_signals_column(column, width, 16u)) / 15.0;
        return vec3<f32>(level);
    }
    if (pattern == 3u) {
        let cell = (column / 32u + row / 32u) % 2u;
        if (cell == 0u) { return vec3<f32>(1.0); }
        return vec3<f32>(0.0);
    }
    if (pattern == 4u) {
        let radius = sqrt(test_signals_radius_squared(column, row, width, height));
        let ring = u32(radius / 16.0);
        if (ring % 2u == 0u) { return vec3<f32>(1.0); }
        return vec3<f32>(0.0);
    }
    // The radial zone plate peaks at the centre, so its sine carries a
    // quarter-turn phase.
    let extent = min(f32(width), f32(height));
    let wave_number = 6.283185307179586 / (8.0 * extent);
    let value = 0.5 + 0.5 * sin(wave_number * test_signals_radius_squared(column, row, width, height) + 1.5707963267948966);
    return vec3<f32>(value);
}

// The calibration marks: a 10% grid, a centre cross, and four corner ticks.
fn test_signals_mark(column: u32, row: u32, width: u32, height: u32) -> bool {
    if (width == 0u || height == 0u) { return false; }
    let step_x = max((width + 9u) / 10u, 1u);
    let step_y = max((height + 9u) / 10u, 1u);
    if (column % step_x == 0u || row % step_y == 0u) { return true; }
    let centre_x = (width - 1u) / 2u;
    let centre_y = (height - 1u) / 2u;
    let arm = max(min(width, height) / 10u, 1u);
    if (column == centre_x && test_signals_abs_diff(row, centre_y) <= arm) { return true; }
    if (row == centre_y && test_signals_abs_diff(column, centre_x) <= arm) { return true; }
    let near_left = column < arm;
    let near_right = column + arm >= width;
    let near_top = row < arm;
    let near_bottom = row + arm >= height;
    return (near_top || near_bottom) && (near_left || near_right);
}

fn test_signals_safe_rect(column: u32, row: u32, width: u32, height: u32, scale: f32) -> bool {
    if (width < 2u || height < 2u) { return false; }
    let inset_x = f32(width) * (1.0 - scale) * 0.5;
    let inset_y = f32(height) * (1.0 - scale) * 0.5;
    let centre_x = f32(column) + 0.5;
    let centre_y = f32(row) + 0.5;
    let left = inset_x;
    let right = f32(width) - inset_x;
    let top = inset_y;
    let bottom = f32(height) - inset_y;
    let on_vertical = abs(centre_x - left) <= 0.75 || abs(centre_x - right) <= 0.75;
    let on_horizontal = abs(centre_y - top) <= 0.75 || abs(centre_y - bottom) <= 0.75;
    let inside_y = centre_y >= top - 0.75 && centre_y <= bottom + 0.75;
    let inside_x = centre_x >= left - 0.75 && centre_x <= right + 0.75;
    return (on_vertical && inside_y) || (on_horizontal && inside_x);
}

fn test_signals_safe_frame(column: u32, row: u32, width: u32, height: u32) -> bool {
    return test_signals_safe_rect(column, row, width, height, 0.93)
        || test_signals_safe_rect(column, row, width, height, 0.90);
}

// Scanlines reads only its own pixel's frame coordinate: the band profile is a
// function of the position, and the composite operator folds the pattern into
// the source colour. Every branch mirrors `mondrian-effects/src/scanlines.rs`.
// Light leak: an authored streak brightens the pixel along a direction, its
// coverage shaped by a Gaussian envelope and a striation, with the frame seed
// driving an optional per-frame flicker. Every branch mirrors
// `mondrian-effects/src/light_leak.rs`.
fn light_leak_apply(pixel: vec4<f32>, position: vec2<f32>, effect: EffectUniform) -> vec4<f32> {
    // A zero intensity leaves the source untouched; the CPU kernel has the same
    // short circuit, so both paths return the pixel bit for bit.
    if (effect.params.x <= 0.0) {
        return pixel;
    }
    let centre = vec2<f32>(position.x + 0.5, position.y + 0.5) / uniforms.geometry.zw;
    let dx = centre.x - effect.extra0.x;
    let dy = centre.y - effect.extra0.y;
    let along = dx * effect.params.y + dy * effect.params.z;
    let across = -dx * effect.params.z + dy * effect.params.y;
    let envelope = exp(
        -((along / 0.9) * (along / 0.9) + (across / 0.35) * (across / 0.35)) * 2.0,
    );
    let striation = 0.55 + 0.45 * cos(6.2831855 * along * effect.params.w);
    let opacity = clamp(envelope * striation, 0.0, 1.0) * effect.params.x;
    let seed = f32(uniforms.frame_seed_lo & 0xFFFFu) / 65535.0;
    let jitter = 1.0 + (seed - 0.5) * effect.extra0.z;
    let leak = effect.color.rgb * jitter;
    let mode = u32(effect.color.w + 0.5);
    var result = pixel.rgb;
    for (var channel = 0u; channel < 3u; channel = channel + 1u) {
        let base = pixel[channel];
        let lit = leak[channel];
        var combined = lit;
        if (mode == 0u) {
            combined = 1.0 - (1.0 - base) * (1.0 - lit);
        } else if (mode == 1u) {
            combined = select(
                1.0 - 2.0 * (1.0 - base) * (1.0 - lit),
                2.0 * base * lit,
                base < 0.5,
            );
        } else if (mode == 2u) {
            combined = base + lit;
        }
        result[channel] = base + (combined - base) * opacity;
    }
    return vec4<f32>(result, pixel.a);
}

fn color_difference_key_partial(
    distance: f32,
    black: f32,
    white: f32,
    gamma: f32,
    black_outside: f32,
    white_outside: f32,
) -> f32 {
    // A degenerate window collapses to a hard cut at the black point, matching
    // the CPU kernel's two-valued branch.
    if (white <= black) {
        return select(white_outside, black_outside, distance < black);
    }
    if (distance < black) {
        return black_outside;
    }
    if (distance > white) {
        return white_outside;
    }
    let ramp = clamp((distance - black) / (white - black), 0.0, 1.0);
    return pow(ramp, 1.0 / max(gamma, 0.001));
}

fn color_difference_key_apply(pixel: vec4<f32>, effect: EffectUniform) -> vec4<f32> {
    // Fully transparent pixels carry no coverage; keying them would only
    // re-derive black from an arbitrary colour, so the CPU kernel skips them.
    if (pixel.a <= 0.0) {
        return pixel;
    }
    let difference = abs(pixel.rgb - effect.color.rgb);
    let distance = clamp(
        max(max(difference.r, difference.g), difference.b) * effect.params.x,
        0.0,
        1.0,
    );
    let partial_a = color_difference_key_partial(
        distance, effect.params.y, effect.params.z, effect.params.w,
        effect.extra0.x, effect.extra0.y,
    );
    let partial_b = color_difference_key_partial(
        distance, effect.extra0.z, effect.extra0.w, effect.extra1.x,
        effect.extra1.y, effect.extra1.z,
    );
    let matte = partial_a * partial_b;
    let black_mask = effect.extra1.w;
    let white_mask = effect.extra2.x;
    var remapped = 0.0;
    if (white_mask <= black_mask) {
        remapped = select(1.0, 0.0, matte < black_mask);
    } else {
        remapped = pow(
            clamp((matte - black_mask) / (white_mask - black_mask), 0.0, 1.0),
            1.0 / max(effect.extra2.y, 0.001),
        );
    }
    return vec4<f32>(pixel.rgb, pixel.a * remapped);
}

fn cineon_converter_normalize_range(value: f32, low: f32, high: f32) -> f32 {
    // A collapsed range degenerates to a threshold, matching the CPU kernel's
    // two-valued branch.
    if (high <= low) {
        return select(1.0, 0.0, value < low);
    }
    return (value - low) / (high - low);
}

fn cineon_converter_shoulder(value: f32, width: f32) -> f32 {
    let knee = 1.0 - width;
    let above = value - knee;
    if (width <= 0.0 || above <= 0.0) {
        return value;
    }
    let fraction = width / (width + above);
    if (above <= width) {
        return knee + above * fraction;
    }
    return 1.0 - width * fraction;
}

fn cineon_converter_decode(value: f32, black: f32, white: f32, effect: EffectUniform) -> f32 {
    let normalized = clamp(
        cineon_converter_shoulder(
            cineon_converter_normalize_range(value, black, white),
            effect.extra0.y,
        ),
        0.0,
        1.0,
    );
    let linear = pow(normalized, 1.0 / max(effect.extra0.x, 0.001));
    return effect.params.z + linear * (effect.params.w - effect.params.z);
}

fn cineon_converter_encode(
    value: f32,
    black: f32,
    white: f32,
    effect: EffectUniform,
    exponential: bool,
) -> f32 {
    let t = clamp(
        cineon_converter_normalize_range(value, effect.params.z, effect.params.w),
        0.0,
        1.0,
    );
    var graded = t;
    if (exponential) {
        graded = pow(t, max(effect.extra0.x, 0.001));
    }
    return black + graded * (white - black);
}

fn cineon_converter_apply(pixel: vec4<f32>, effect: EffectUniform) -> vec4<f32> {
    let black = effect.params.x;
    let white = effect.params.y;
    let direction = u32(effect.extra0.z + 0.5);
    // Film modes use the grade's precomputed log2 pivot and stops per code.
    // Only the 10-bit code is range limited. Keep linear HDR above white.
    if (direction == 3u) {
        let code = clamp(pixel.rgb, vec3<f32>(0.0), vec3<f32>(1.0)) * 1023.0;
        let delta = code - effect.extra1.xyz;
        return vec4<f32>(exp2(effect.extra2.xyz + delta * effect.extra3.xyz), pixel.a);
    }
    if (direction == 4u) {
        let stops = log2(max(pixel.rgb, vec3<f32>(1e-30))) - effect.extra2.xyz;
        let code = effect.extra1.xyz + stops / effect.extra3.xyz;
        return vec4<f32>(clamp(code / 1023.0, vec3<f32>(0.0), vec3<f32>(1.0)), pixel.a);
    }
    var result = pixel.rgb;
    if (direction == 0u) {
        result = vec3<f32>(
            cineon_converter_decode(pixel.r, black, white, effect),
            cineon_converter_decode(pixel.g, black, white, effect),
            cineon_converter_decode(pixel.b, black, white, effect),
        );
    } else if (direction == 1u) {
        result = vec3<f32>(
            cineon_converter_encode(pixel.r, black, white, effect, true),
            cineon_converter_encode(pixel.g, black, white, effect, true),
            cineon_converter_encode(pixel.b, black, white, effect, true),
        );
    } else {
        result = vec3<f32>(
            cineon_converter_encode(pixel.r, black, white, effect, false),
            cineon_converter_encode(pixel.g, black, white, effect, false),
            cineon_converter_encode(pixel.b, black, white, effect, false),
        );
    }
    return vec4<f32>(result, pixel.a);
}

fn chromatic_adaptation_signed_pow(value: f32, exponent: f32) -> f32 {
    if (value < 0.0) {
        return -pow(-value, exponent);
    }
    return pow(value, exponent);
}

fn chromatic_adaptation_decode(value: f32, tag: u32) -> f32 {
    if (tag == 1u) {
        if (value <= 0.04045) {
            return value / 12.92;
        }
        return pow((value + 0.055) / 1.055, 2.4);
    }
    if (tag == 2u) {
        if (value < 0.081) {
            return value / 4.5;
        }
        return pow((value + 0.099) / 1.099, 1.0 / 0.45);
    }
    if (tag == 3u) {
        return chromatic_adaptation_signed_pow(value, 2.2);
    }
    if (tag == 4u) {
        return chromatic_adaptation_signed_pow(value, 2.4);
    }
    return value;
}

fn chromatic_adaptation_encode(value: f32, tag: u32) -> f32 {
    if (tag == 1u) {
        if (value <= 0.0031308) {
            return value * 12.92;
        }
        return 1.055 * chromatic_adaptation_signed_pow(value, 1.0 / 2.4) - 0.055;
    }
    if (tag == 2u) {
        if (value < 0.018) {
            return value * 4.5;
        }
        return 1.099 * chromatic_adaptation_signed_pow(value, 0.45) - 0.099;
    }
    if (tag == 3u) {
        return chromatic_adaptation_signed_pow(value, 1.0 / 2.2);
    }
    if (tag == 4u) {
        return chromatic_adaptation_signed_pow(value, 1.0 / 2.4);
    }
    return value;
}

fn chromatic_adaptation_apply(pixel: vec4<f32>, effect: EffectUniform) -> vec4<f32> {
    let tag = u32(effect.params.w + 0.5);
    let decoded = vec3<f32>(
        chromatic_adaptation_decode(pixel.r, tag),
        chromatic_adaptation_decode(pixel.g, tag),
        chromatic_adaptation_decode(pixel.b, tag),
    );
    let adapted = vec3<f32>(
        dot(vec3<f32>(effect.params.x, effect.params.y, effect.params.z), decoded),
        dot(vec3<f32>(effect.color.x, effect.color.y, effect.color.z), decoded),
        dot(vec3<f32>(effect.extra0.x, effect.extra0.y, effect.extra0.z), decoded),
    );
    return vec4<f32>(
        chromatic_adaptation_encode(adapted.r, tag),
        chromatic_adaptation_encode(adapted.g, tag),
        chromatic_adaptation_encode(adapted.b, tag),
        pixel.a,
    );
}

fn star_burst_hash(value: u32) -> u32 {
    var mixed = value;
    mixed = mixed ^ (mixed >> 16u);
    mixed = mixed * 0x7feb352du;
    mixed = mixed ^ (mixed >> 15u);
    mixed = mixed * 0x846ca68bu;
    mixed = mixed ^ (mixed >> 16u);
    return mixed;
}

fn star_burst_apply(pixel: vec4<f32>, position: vec2<f32>, effect: EffectUniform) -> vec4<f32> {
    let blend = effect.extra0.z;
    if (blend <= 0.0) {
        return pixel;
    }
    let cell = max(effect.params.x, 1.0);
    let size = effect.params.y;
    let shading = effect.params.z;
    let scatter = effect.params.w;
    let speed = effect.extra0.x;
    let phase = effect.extra0.y;

    let dims = uniforms.geometry.zw;
    let centre = dims * 0.5;
    let extent = max(length(centre), 1.0);
    let offset = position + vec2<f32>(0.5) - centre;
    let radius = length(offset) / extent;
    let star_radius = max(size * 0.5 * (1.0 + 3.0 * radius), 0.5);

    let cell_x = floor(position.x / cell);
    let cell_y = floor(position.y / cell);
    let seeded = round(speed * 100.0 + phase * 1000.0);
    var seed = bitcast<u32>(i32(seeded));
    seed = star_burst_hash(seed);
    let x_index = u32(cell_x) + 0x9e3779b9u;
    let y_index = u32(cell_y) + 0x85ebca6bu;
    let base = star_burst_hash(x_index ^ star_burst_hash(y_index ^ seed));

    let presence = f32(base & 0xFFFFu) / 65535.0;
    if (presence > 0.5) {
        return pixel;
    }
    let offset_x = f32((base >> 4u) & 0x3FFu) / 1023.0 - 0.5;
    let offset_y = f32((base >> 14u) & 0x3FFu) / 1023.0 - 0.5;
    let star = f32((base >> 24u) & 0xFFu) / 255.0;

    let star_x = (cell_x + 0.5) * cell + offset_x * scatter * 0.5;
    let star_y = (cell_y + 0.5) * cell + offset_y * scatter * 0.5;
    let distance = length(vec2<f32>(position.x + 0.5, position.y + 0.5) - vec2<f32>(star_x, star_y));
    let gradient = 1.0 - min(distance / star_radius, 1.0);
    if (gradient <= 0.0) {
        return pixel;
    }
    let coverage = gradient * gradient * (3.0 - 2.0 * gradient);
    let strength = coverage * blend;
    let brightness = clamp((1.0 + shading * (gradient - 0.5)) * (0.35 + 0.65 * star), 0.0, 1.0);
    var out = vec4<f32>(pixel.rgb + (vec3<f32>(brightness) - pixel.rgb) * strength, pixel.a);
    out.a = max(pixel.a, strength);
    return out;
}

fn color_space_transform_signed_pow(value: f32, exponent: f32) -> f32 {
    if (value < 0.0) {
        return -pow(-value, exponent);
    }
    return pow(value, exponent);
}

fn color_space_transform_decode(value: f32, tag: u32) -> f32 {
    if (tag == 1u) {
        if (value <= 0.04045) {
            return value / 12.92;
        }
        return pow((value + 0.055) / 1.055, 2.4);
    }
    if (tag == 2u) {
        if (value < 0.081) {
            return value / 4.5;
        }
        return pow((value + 0.099) / 1.099, 1.0 / 0.45);
    }
    if (tag == 3u) {
        return color_space_transform_signed_pow(value, 2.2);
    }
    if (tag == 4u) {
        return color_space_transform_signed_pow(value, 2.4);
    }
    if (tag == 5u) {
        return color_space_transform_signed_pow(value, 2.6);
    }
    return value;
}

fn color_space_transform_encode(value: f32, tag: u32) -> f32 {
    if (tag == 1u) {
        if (value <= 0.0031308) {
            return value * 12.92;
        }
        return 1.055 * pow(value, 1.0 / 2.4) - 0.055;
    }
    if (tag == 2u) {
        if (value < 0.018) {
            return value * 4.5;
        }
        return 1.099 * pow(value, 0.45) - 0.099;
    }
    if (tag == 3u) {
        return color_space_transform_signed_pow(value, 1.0 / 2.2);
    }
    if (tag == 4u) {
        return color_space_transform_signed_pow(value, 1.0 / 2.4);
    }
    if (tag == 5u) {
        return color_space_transform_signed_pow(value, 1.0 / 2.6);
    }
    return value;
}

fn point_rgb_finite(rgb: vec3<f32>) -> bool {
    let exponent = vec3<u32>(0x7f800000u);
    return all((bitcast<vec3<u32>>(rgb) & exponent) != exponent);
}

fn controlled_vignette_apply(pixel: vec4<f32>, position: vec2<f32>, effect: EffectUniform) -> vec4<f32> {
    let size = uniforms.geometry.zw;
    let delta = floor(position) + vec2(0.5) - effect.params.xy * size;
    let radius = length(delta) * (1.0 / (0.5 * length(size)));
    let tangent = effect.params.z;
    let d = 1.0 + tangent * tangent * radius * radius;
    let falloff = clamp((1.0 - 1.0 / (d * d)) / effect.params.w, 0.0, 1.0);
    var stops = effect.color.x * falloff;
    if (stops < 0.0 && effect.color.y > 0.0) {
        let luma = dot(pixel.rgb, vec3(0.2126, 0.7152, 0.0722));
        stops *= 1.0 - effect.color.y * smoothstep(0.5, 1.0, luma);
    }
    return vec4(pixel.rgb * exp2(stops), pixel.a);
}

fn color_compressor_apply(pixel: vec4<f32>, effect: EffectUniform) -> vec4<f32> {
    let axes = effect.params;
    if (axes.w != 0.0 || !(pixel.a > 0.0) || !point_rgb_finite(pixel.rgb)) {
        return pixel;
    }
    if (effect.color.w != 0.0) {
        return vec4<f32>(effect.color.rgb, pixel.a);
    }
    let rgb = clamp(pixel.rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    let hi = max(max(rgb.r, rgb.g), rgb.b);
    let lo = min(min(rgb.r, rgb.g), rgb.b);
    let chroma = hi - lo;
    let lightness = (hi + lo) * 0.5;
    let goal = effect.extra0;
    // A neutral source takes the destination hue. Exact equality matters
    // here: even faint chroma carries a direction when saturation increases.
    var hue = goal.x;
    var saturation = 0.0;
    if (chroma > 0.0) {
        if (hi == rgb.r) {
            hue = 60.0 * ((rgb.g - rgb.b) / chroma);
        } else if (hi == rgb.g) {
            hue = 60.0 * ((rgb.b - rgb.r) / chroma + 2.0);
        } else {
            hue = 60.0 * ((rgb.r - rgb.g) / chroma + 4.0);
        }
        if (hue < 0.0) {
            hue += 360.0;
        }
        if (hue >= 360.0) {
            hue = 0.0;
        }
        let twice_l = lightness * 2.0;
        saturation = chroma / select(2.0 - twice_l, twice_l, lightness <= 0.5);
    }
    if (goal.w == 0.0 && axes.x > 0.0) {
        // The shortest arc is (-180, 180], including a positive half turn.
        var arc = goal.x - hue;
        if (arc > 180.0) {
            arc -= 360.0;
        } else if (arc <= -180.0) {
            arc += 360.0;
        }
        hue += axes.x * arc;
    }
    let mapped = point_hsl_to_rgb(
        hue / 360.0,
        saturation + axes.y * (goal.y - saturation),
        lightness + axes.z * (goal.z - lightness),
    );
    return vec4<f32>(mapped, pixel.a);
}

// GamutMappingGrade::gpu_controls supplies the resolved transfer, luma
// weights, shoulder, saturation limits and OOTF direction for this frame.
fn gamut_mapping_valid_luma(y: f32) -> bool {
    return y > 0.0 && bitcast<u32>(y) < 0x7f800000u;
}

fn gamut_mapping_tone(rgb: vec3<f32>, effect: EffectUniform) -> vec3<f32> {
    let method = u32(effect.params.y);
    if (method == 0u) {
        return rgb;
    }
    let peaks = effect.extra0;
    if (method == 1u) {
        return clamp((rgb * peaks.x) / peaks.y, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    let y = dot(rgb, effect.color.xyz);
    if (!gamut_mapping_valid_luma(y)) {
        return rgb;
    }
    let ratio = peaks.z;
    let knee = peaks.w;
    let x = y * ratio;
    var mapped_y = min(x, 1.0);
    if (method == 2u && effect.params.w == 1.0) {
        if (ratio < 1.0) {
            mapped_y = clamp(x / ratio, 0.0, 1.0);
        }
    } else if (ratio > effect.extra2.y && x > knee) {
        mapped_y = knee + (1.0 - knee) * smoothstep(knee, ratio, x);
    }
    var fade = 0.0;
    if (method == 4u) {
        let span = max(ratio - 1.0, effect.extra2.y);
        fade = smoothstep(0.0, span, x - 1.0);
        if (ratio > 1.0) {
            let shadow = 1.0 - smoothstep(0.0, effect.extra2.x, x);
            fade = max(fade, shadow * (ratio - 1.0) / ratio);
        }
    } else if (method == 5u) {
        let nits = mapped_y * peaks.y;
        let start = effect.extra1.x;
        let limit = effect.extra1.y;
        if (limit > start) {
            fade = smoothstep(start, limit, nits);
        } else {
            fade = step(start, nits);
        }
    }
    let gray = vec3<f32>(mapped_y);
    if (fade >= 1.0) {
        return gray;
    }
    let mapped = rgb * (mapped_y / y);
    if (fade > 0.0) {
        return gray + (mapped - gray) * (1.0 - fade);
    }
    return mapped;
}

fn gamut_mapping_limit(rgb: vec3<f32>, effect: EffectUniform) -> vec3<f32> {
    if (effect.params.z == 0.0) {
        return rgb;
    }
    let bounded = clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    let knee = effect.extra1.z;
    let limit = effect.extra1.w;
    if (effect.params.z == 2.0 || knee >= 1.0 || limit >= 1.0) {
        return bounded;
    }
    let hi = max(max(bounded.r, bounded.g), bounded.b);
    let lo = min(min(bounded.r, bounded.g), bounded.b);
    if (hi == lo) {
        return bounded;
    }
    let saturation = (hi - lo) / hi;
    if (saturation <= knee) {
        return bounded;
    }
    let remapped = knee + (saturation - knee) * (limit - knee) / (1.0 - knee);
    let chroma = hi * clamp(remapped, 0.0, 1.0);
    return vec3<f32>(hi - chroma) + (bounded - vec3<f32>(lo)) * (chroma / (hi - lo));
}

// The mapper stays in working RGB. Evaluate p-1 directly near peak
// to avoid cancellation between the PQ numerator and denominator terms.
fn mapping_decode_pq(code: f32) -> f32 {
    if (code <= 0.0) { return 0.0; }
    if (code >= 1.0) { return 1.0; }
    let x = log(code) / M2;
    var delta: f32;
    if (x < -0.125) {
        delta = exp(x) - 1.0;
    } else {
        let tail = 1.0 / 24.0 + x * (1.0 / 120.0 + x / 720.0);
        delta = x * (1.0 + x * (0.5 + x * (1.0 / 6.0 + x * tail)));
    }
    let numerator = max(0.0, (1.0 - C1) + delta);
    let denominator = (C2 - C3) - C3 * delta;
    return pow(numerator / denominator, 1.0 / M1);
}

fn mapping_hlg_excitation(v: f32) -> f32 {
    if (v <= 0.5) { return v * v / 3.0; }
    return (exp((v - HLG_CURVE.z) / HLG_CURVE.x) + HLG_CURVE.y) / 12.0;
}

fn mapping_decode_channel(value: f32, gamma: u32) -> f32 {
    switch gamma {
        case 7u: { return color_space_transform_signed_pow(value, 2.5); }
        case 10u: { return mapping_decode_pq(value); }
        default: { return color_space_transform_decode(value, gamma); }
    }
}

fn mapping_decode(code: vec3<f32>, gamma: u32, effect: EffectUniform) -> vec3<f32> {
    let curve = effect.extra3;
    if (curve.x > 0.0) {
        let cuts = bitcast<vec3<f32>>(effect.header.yzw);
        let toe = (code - curve.y) / curve.x;
        return select(exp2(curve.z * code + curve.w) + cuts.x, toe, code <= vec3<f32>(cuts.y));
    }
    if (gamma == 11u) {
        let c = saturate(code);
        let e = vec3<f32>(mapping_hlg_excitation(c.r), mapping_hlg_excitation(c.g),
            mapping_hlg_excitation(c.b));
        let y = dot(e, HLG_LUMA);
        if (y <= 0.0) { return vec3<f32>(0.0); }
        return e * pow(y, 0.2);
    }
    return vec3<f32>(mapping_decode_channel(code.r, gamma),
        mapping_decode_channel(code.g, gamma), mapping_decode_channel(code.b, gamma));
}

fn mapping_encode_channel(value: f32, gamma: u32) -> f32 {
    switch gamma {
        case 7u: { return color_space_transform_signed_pow(value, 0.4); }
        case 10u: { return encode_pq(value); }
        default: { return color_space_transform_encode(value, gamma); }
    }
}

fn mapping_encode(rgb: vec3<f32>, gamma: u32, effect: EffectUniform) -> vec3<f32> {
    let curve = effect.extra3;
    if (curve.x > 0.0) {
        let cuts = bitcast<vec3<f32>>(effect.header.yzw);
        let toe = curve.x * rgb + curve.y;
        let log_code = (log2(max(rgb - cuts.x, vec3<f32>(1e-30))) - curve.w) / curve.z;
        return select(log_code, toe, rgb <= vec3<f32>(cuts.z));
    }
    if (gamma == 11u) { return finish_hlg(rgb); }
    return vec3<f32>(mapping_encode_channel(rgb.r, gamma),
        mapping_encode_channel(rgb.g, gamma), mapping_encode_channel(rgb.b, gamma));
}

fn gamut_mapping_apply(pixel: vec4<f32>, effect: EffectUniform) -> vec4<f32> {
    if (!(pixel.a > 0.0) || !point_rgb_finite(pixel.rgb)) {
        return pixel;
    }
    let gamma = u32(effect.params.x);
    let decoded = mapping_decode(pixel.rgb, gamma, effect);
    if (gamma >= 7u && !point_rgb_finite(decoded)) { return pixel; }
    var rgb = gamut_mapping_limit(gamut_mapping_tone(decoded, effect), effect);
    let direction = effect.color.w;
    if (direction != 0.0) {
        let y = dot(rgb, effect.color.xyz);
        if (gamut_mapping_valid_luma(y)) {
            let gain = pow(y, effect.extra2.z);
            if (direction > 0.0) {
                rgb *= gain;
            } else {
                rgb /= gain;
            }
        }
    }
    let encoded = mapping_encode(rgb, gamma, effect);
    if (gamma >= 7u && !point_rgb_finite(encoded)) { return pixel; }
    return vec4<f32>(encoded, pixel.a);
}

fn color_space_transform_hable(value: f32) -> f32 {
    let numerator = value * (0.15 * value + 0.10) + 0.20 * 0.02;
    let denominator = value * (0.15 * value + 0.50) + 0.20 * 0.30 - 0.02 / 0.30;
    if (abs(denominator) <= 0.000001) {
        return 0.0;
    }
    return numerator / denominator;
}

fn color_space_transform_tone(value: f32, tag: u32) -> f32 {
    if (tag == 1u) {
        if (value <= 0.0) {
            return 0.0;
        }
        return value / (1.0 + value);
    }
    if (tag == 2u) {
        let white = color_space_transform_hable(1.0);
        if (abs(white) <= 0.000001) {
            return value;
        }
        return color_space_transform_hable(max(value, 0.0)) / white;
    }
    if (tag == 3u) {
        let v = max(value, 0.0);
        return clamp(
            (v * (2.51 * v + 0.03)) / (v * (2.43 * v + 0.59) + 0.14),
            0.0,
            1.0,
        );
    }
    return value;
}

fn color_space_transform_gamut(
    colour: vec3<f32>,
    tag: u32,
    knee: f32,
    maximum: f32,
) -> vec3<f32> {
    if (tag == 1u) {
        return clamp(colour, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    if (tag == 2u) {
        let luma = 0.2126 * colour.r + 0.7152 * colour.g + 0.0722 * colour.b;
        let high = max(max(colour.r, colour.g), colour.b);
        let low = min(min(colour.r, colour.g), colour.b);
        var saturation = 0.0;
        if (abs(high) > 0.000001) {
            saturation = (high - low) / high;
        }
        let k = clamp(knee, 0.0, 1.0);
        let m = clamp(maximum, 0.0, 1.0);
        var factor = 1.0;
        if (saturation > k && abs(1.0 - k) > 0.000001) {
            let over = (saturation - k) / (1.0 - k);
            factor = 1.0 - over * (1.0 - m);
        }
        factor = max(factor, 0.0);
        return clamp(
            vec3<f32>(luma) + (colour - vec3<f32>(luma)) * factor,
            vec3<f32>(0.0),
            vec3<f32>(1.0),
        );
    }
    return colour;
}

fn color_space_transform_ootf(colour: vec3<f32>, inverse: bool) -> vec3<f32> {
    let luma = 0.2126 * colour.r + 0.7152 * colour.g + 0.0722 * colour.b;
    if (luma <= 0.0) {
        return colour;
    }
    return colour * pow(luma, select(0.2, -1.0 / 6.0, inverse));
}

// The CPU solves the continuous piecewise coefficient once per grade.
// Keep negative and sub-toe values linear in both directions.
fn profile_decode(x: f32, tag: u32, curve: vec4<f32>) -> f32 {
    if tag != 6u { return color_space_transform_decode(x, tag); }
    if x <= curve.y * curve.z { return x / curve.y; }
    return pow(max((x + (curve.w - 1.0)) / curve.w, 0.0), curve.x);
}

fn profile_encode(x: f32, tag: u32, curve: vec4<f32>) -> f32 {
    if tag != 6u { return color_space_transform_encode(x, tag); }
    if x <= curve.z { return x * curve.y; }
    return curve.w * pow(x, 1.0 / curve.x) - (curve.w - 1.0);
}

fn color_space_transform_apply(pixel: vec4<f32>, effect: EffectUniform) -> vec4<f32> {
    let flags = u32(effect.extra2.z + 0.5);
    if ((flags & 64u) == 0u || pixel.a <= 0.0) {
        return pixel;
    }
    let input_tag = u32(effect.extra0.y + 0.5);
    let output_tag = u32(effect.extra0.z + 0.5);
    let tone_tag = u32(effect.extra0.w + 0.5);
    let gamut_tag = u32(effect.extra1.x + 0.5);
    // The row-major CPU matrix is transposed into WGSL's column-major cells.
    let matrix = mat3x3<f32>(
        vec3<f32>(effect.params.x, effect.params.w, effect.color.z),
        vec3<f32>(effect.params.y, effect.color.x, effect.color.w),
        vec3<f32>(effect.params.z, effect.color.y, effect.extra0.x),
    );
    var colour = vec3<f32>(
        profile_decode(pixel.r, input_tag, effect.extra3),
        profile_decode(pixel.g, input_tag, effect.extra3),
        profile_decode(pixel.b, input_tag, effect.extra3),
    );
    colour = matrix * colour;
    if ((flags & 1u) != 0u && tone_tag != 0u) {
        let diffuse_white = select(100.0, 203.0, (flags & 8u) != 0u);
        let gain = diffuse_white / effect.extra1.y;
        let output_gain = effect.extra1.z / diffuse_white;
        colour = vec3<f32>(
            color_space_transform_tone(colour.r * gain, tone_tag) * output_gain,
            color_space_transform_tone(colour.g * gain, tone_tag) * output_gain,
            color_space_transform_tone(colour.b * gain, tone_tag) * output_gain,
        );
    }
    if ((flags & 2u) != 0u && gamut_tag != 0u) {
        colour = color_space_transform_gamut(
            colour,
            gamut_tag,
            effect.extra1.w,
            effect.extra2.x,
        );
    }
    if ((flags & 16u) != 0u) {
        colour = color_space_transform_ootf(colour, false);
    } else if ((flags & 32u) != 0u) {
        colour = color_space_transform_ootf(colour, true);
    }
    return vec4<f32>(
        profile_encode(colour.r, output_tag, effect.extra3),
        profile_encode(colour.g, output_tag, effect.extra3),
        profile_encode(colour.b, output_tag, effect.extra3),
        pixel.a,
    );
}

fn aces_transform_signed_pow(value: f32, exponent: f32) -> f32 {
    // Signed power: keep the sign of the base so negative scene values survive
    // the transfer functions instead of producing a NaN like pow() would.
    if (value < 0.0) {
        return -pow(-value, exponent);
    }
    return pow(value, exponent);
}

fn aces_transform_decode_srgb(value: f32) -> f32 {
    if (value <= 0.04045) {
        return value / 12.92;
    }
    return aces_transform_signed_pow((value + 0.055) / 1.055, 2.4);
}

fn aces_transform_decode_rec709(value: f32) -> f32 {
    if (value < 0.081) {
        return value / 4.5;
    }
    return aces_transform_signed_pow((value + 0.099) / 1.099, 1.0 / 0.45);
}

fn aces_transform_decode_acescc(value: f32) -> f32 {
    return exp2(max(value * 17.52 - 9.72, -16.0));
}

fn aces_transform_decode_acescct(value: f32) -> f32 {
    if (value <= 0.15525114) {
        return (value - 0.07290553) / 10.540237;
    }
    return exp2(value * 17.52 - 9.72);
}

fn aces_transform_decode_input(colour: vec3<f32>, tag: u32) -> vec3<f32> {
    if (tag == 1u) {
        return aces_transform_rec709_to_ap1(vec3<f32>(
            aces_transform_decode_srgb(colour.r),
            aces_transform_decode_srgb(colour.g),
            aces_transform_decode_srgb(colour.b),
        ));
    }
    if (tag == 2u) {
        return aces_transform_rec709_to_ap1(vec3<f32>(
            aces_transform_decode_rec709(colour.r),
            aces_transform_decode_rec709(colour.g),
            aces_transform_decode_rec709(colour.b),
        ));
    }
    if (tag == 3u) {
        return vec3<f32>(
            aces_transform_decode_acescc(colour.r),
            aces_transform_decode_acescc(colour.g),
            aces_transform_decode_acescc(colour.b),
        );
    }
    if (tag == 4u) {
        return vec3<f32>(
            aces_transform_decode_acescct(colour.r),
            aces_transform_decode_acescct(colour.g),
            aces_transform_decode_acescct(colour.b),
        );
    }
    return colour;
}

fn aces_transform_encode_rec709(value: f32) -> f32 {
    if (value < 0.018) {
        return value * 4.5;
    }
    return 1.099 * aces_transform_signed_pow(value, 0.45) - 0.099;
}

fn aces_transform_encode_srgb(value: f32) -> f32 {
    if (value <= 0.0031308) {
        return value * 12.92;
    }
    return 1.055 * aces_transform_signed_pow(value, 1.0 / 2.4) - 0.055;
}

fn aces_transform_rec709_to_ap1(colour: vec3<f32>) -> vec3<f32> {
    // The row-major CPU matrix is transposed into WGSL's column-major cells.
    let matrix = mat3x3<f32>(
        vec3<f32>(0.61309741, 0.07019370, 0.02061561),
        vec3<f32>(0.33952322, 0.91635379, 0.10956981),
        vec3<f32>(0.04737937, 0.01345247, 0.86981463),
    );
    return matrix * colour;
}

fn aces_transform_ap1_to_rec709(colour: vec3<f32>) -> vec3<f32> {
    // The row-major CPU matrix is transposed into WGSL's column-major cells.
    let matrix = mat3x3<f32>(
        vec3<f32>(1.70505097, -0.13025638, -0.02400338),
        vec3<f32>(-0.62179233, 1.14080486, -0.12896902),
        vec3<f32>(-0.08325865, -0.01054843, 1.15297235),
    );
    return matrix * colour;
}

fn aces_transform_ap1_to_p3d65(colour: vec3<f32>) -> vec3<f32> {
    // The row-major CPU matrix is transposed into WGSL's column-major cells.
    let matrix = mat3x3<f32>(
        vec3<f32>(1.37921411, -0.06933482, -0.00215903),
        vec3<f32>(-0.30886429, 1.08229686, -0.04545936),
        vec3<f32>(-0.07034982, -0.01296199, 1.04761834),
    );
    return matrix * colour;
}

fn aces_transform_ap1_to_rec2020(colour: vec3<f32>) -> vec3<f32> {
    // The row-major CPU matrix is transposed into WGSL's column-major cells.
    let matrix = mat3x3<f32>(
        vec3<f32>(1.02582474, -0.00223434, -0.00501337),
        vec3<f32>(-0.02005328, 1.00458660, -0.02529011),
        vec3<f32>(-0.00577145, -0.00235222, 1.03030343),
    );
    return matrix * colour;
}

fn aces_transform_encode_output(colour: vec3<f32>, tag: u32) -> vec3<f32> {
    var linear = colour;
    if (tag == 2u) {
        linear = aces_transform_ap1_to_p3d65(colour);
    } else if (tag == 3u) {
        linear = aces_transform_ap1_to_rec2020(colour);
    } else {
        linear = aces_transform_ap1_to_rec709(colour);
    }
    if (tag == 1u) {
        return vec3<f32>(
            aces_transform_encode_srgb(linear.r),
            aces_transform_encode_srgb(linear.g),
            aces_transform_encode_srgb(linear.b),
        );
    }
    return vec3<f32>(
        aces_transform_encode_rec709(linear.r),
        aces_transform_encode_rec709(linear.g),
        aces_transform_encode_rec709(linear.b),
    );
}

fn aces_transform_gamut_excess(colour: vec3<f32>) -> vec3<f32> {
    // Cyan, magenta and yellow excess in the order the CPU kernel compresses.
    return vec3<f32>(
        min(colour.g, colour.b) - colour.r,
        min(colour.r, colour.b) - colour.g,
        min(colour.r, colour.g) - colour.b,
    );
}

fn aces_transform_compress_excess(excess: f32, threshold: f32, limit: f32, strength: f32, kind: u32) -> f32 {
    if (excess <= threshold || kind == 0u) {
        return excess;
    }
    let clipped_limit = max(limit, threshold);
    var compressed = excess;
    if (kind == 1u) {
        let span = max(clipped_limit - threshold, 0.0001);
        compressed = threshold + span * tanh((excess - threshold) / span);
    } else {
        compressed = min(excess, clipped_limit);
    }
    return excess + (compressed - excess) * strength;
}

fn aces_transform_gamut(colour: vec3<f32>, strength: f32, kind: u32, limits: vec3<f32>, thresholds: vec3<f32>) -> vec3<f32> {
    if (strength <= 0.0 || kind == 0u) {
        return colour;
    }
    let excess = aces_transform_gamut_excess(colour);
    var result = colour;
    let cyan = aces_transform_compress_excess(excess.x, thresholds.x, limits.x, strength, kind);
    if (cyan < excess.x) {
        result.r = result.r + (excess.x - cyan);
    }
    let magenta = aces_transform_compress_excess(excess.y, thresholds.y, limits.y, strength, kind);
    if (magenta < excess.y) {
        result.g = result.g + (excess.y - magenta);
    }
    let yellow = aces_transform_compress_excess(excess.z, thresholds.z, limits.z, strength, kind);
    if (yellow < excess.z) {
        result.b = result.b + (excess.z - yellow);
    }
    return result;
}

fn aces_transform_soft_clip(value: f32, rolloff: f32) -> f32 {
    if (value <= 1.0 || rolloff <= 0.0) {
        return value;
    }
    let over = value - 1.0;
    return 1.0 + over / (1.0 + rolloff * over);
}

fn aces_transform_tone(value: f32) -> f32 {
    let v = max(value, 0.0);
    let numerator = v * (v + 0.0245786) - 0.000090537;
    let denominator = v * (0.983729 * v + 0.432951) + 0.238081;
    return max(numerator / denominator, 0.0);
}

fn aces_transform_apply(pixel: vec4<f32>, effect: EffectUniform) -> vec4<f32> {
    // Like the scalar ACES transform, process hidden RGB when enabled.
    if (effect.params.x < 0.5) {
        return pixel;
    }
    let input_tag = u32(effect.params.z + 0.5);
    let output_tag = u32(effect.params.w + 0.5);
    let exposure_scale = effect.color.x;
    let gamut_strength = effect.color.z;
    let gamut_kind = u32(effect.color.w + 0.5);
    let limits = vec3<f32>(effect.extra0.x, effect.extra0.y, effect.extra0.z);
    let thresholds = vec3<f32>(effect.extra0.w, effect.extra1.x, effect.extra1.y);
    let rolloff = effect.extra1.z;
    let mid_gray_gain = effect.extra1.w;
    var colour = aces_transform_decode_input(pixel.rgb, input_tag);
    colour = colour * exposure_scale;
    colour = aces_transform_gamut(colour, gamut_strength, gamut_kind, limits, thresholds);
    colour = vec3<f32>(
        aces_transform_tone(aces_transform_soft_clip(colour.r, rolloff)) * mid_gray_gain,
        aces_transform_tone(aces_transform_soft_clip(colour.g, rolloff)) * mid_gray_gain,
        aces_transform_tone(aces_transform_soft_clip(colour.b, rolloff)) * mid_gray_gain,
    );
    let encoded = aces_transform_encode_output(colour, output_tag);
    return vec4<f32>(encoded, pixel.a);
}

fn light_sweep_profile(distance: f32, half_width: f32, edge: f32, shape: u32) -> f32 {
    // Each shape mirrors the CPU kernel, including its guard for a zero edge
    // thickness. smoothstep is only reached with two distinct bounds, so the
    // WGSL built-in cannot divide by zero on the degenerate authored values.
    if (shape == 0u) {
        if (distance <= half_width) {
            return 1.0;
        }
        if (edge > 0.0) {
            return 1.0 - smoothstep(half_width, half_width + edge, distance);
        }
        return 0.0;
    }
    if (shape == 1u) {
        let ramp = max(edge + edge, 1e-6);
        return clamp((half_width + edge - distance) / ramp, 0.0, 1.0);
    }
    if (edge > 0.0) {
        return 1.0 - smoothstep(max(half_width - edge, 0.0), half_width + edge, distance);
    }
    if (distance <= half_width) {
        return 1.0;
    }
    return 0.0;
}

fn light_sweep_apply(pixel: vec4<f32>, position: vec2<f32>, effect: EffectUniform) -> vec4<f32> {
    // Transparent pixels are never invented into coverage, matching the CPU
    // kernel's positive coverage test.
    if (pixel.a <= 0.0) {
        return pixel;
    }
    // `position` is the fragment centre offset by -0.5, so adding 0.5 back
    // yields the same pixel coordinates the CPU kernel uses (`column + 0.5`)
    // without a second scale: `scanlines_apply` divides this same value by
    // `uniforms.geometry.z` to normalise it.
    let point = position + vec2<f32>(0.5);
    let frame_size = uniforms.geometry.zw;
    // params carries the resolved rotation as [cos theta, sin theta, width,
    // edge]; the CPU normal is (sin theta, -cos theta).
    let band_normal = vec2<f32>(effect.params.y, -effect.params.x);
    let band_centre = effect.color.xy * frame_size;
    let band_distance = abs(dot(point - band_centre, band_normal));
    let half_width = effect.params.z * 0.5;
    let edge = effect.params.w;
    let shape_tag = u32(effect.extra0.w + 0.5);
    let band_profile = light_sweep_profile(band_distance, half_width, edge, shape_tag);
    var intensity = effect.color.z * band_profile;
    if (effect.color.w > 0.0) {
        let sigma = max(edge * 0.5, 0.5);
        let rim_offset = (band_distance - half_width) / sigma;
        intensity = intensity + effect.color.w * exp(-(rim_offset * rim_offset));
    }
    if (intensity <= 0.0) {
        return pixel;
    }
    let reception_tag = u32(effect.extra1.x + 0.5);
    var result = pixel.rgb;
    if (reception_tag == 1u) {
        result = result + effect.extra0.xyz * intensity;
    } else if (reception_tag == 2u) {
        let coverage = clamp(intensity, 0.0, 1.0);
        result = pixel.rgb * (1.0 - coverage) + effect.extra0.xyz * coverage;
    } else {
        let band_light = effect.extra0.xyz * intensity;
        result = vec3<f32>(1.0) - (vec3<f32>(1.0) - result) * (vec3<f32>(1.0) - band_light);
    }
    return vec4<f32>(result, pixel.a);
}

// Strobe is a pure point op: the schedule already decided that this frame
// flashes, so the shader only applies the operator blend. `params` carries
// [flash r, flash g, flash b, weight] and `extra0` carries [mode, operator, 0,
// 0]. `operator` is a reserved naga identifier, hence `strobe_operator`.
fn strobe_byte(value: f32) -> u32 {
    return u32(clamp(value, 0.0, 1.0) * 255.0 + 0.5);
}

fn strobe_combine(strobe_operator: u32, base: f32, flash: f32) -> f32 {
    if (strobe_operator == 2u) {
        return clamp(base + flash, 0.0, 1.0);
    } else if (strobe_operator == 3u) {
        return clamp(base - flash, 0.0, 1.0);
    } else if (strobe_operator == 4u) {
        return base * flash;
    } else if (strobe_operator == 5u) {
        return abs(base - flash);
    } else if (strobe_operator == 6u) {
        return f32(strobe_byte(base) & strobe_byte(flash)) / 255.0;
    } else if (strobe_operator == 7u) {
        return f32(strobe_byte(base) | strobe_byte(flash)) / 255.0;
    } else if (strobe_operator == 8u) {
        return f32(strobe_byte(base) ^ strobe_byte(flash)) / 255.0;
    } else if (strobe_operator == 9u || strobe_operator == 12u) {
        return max(base, flash);
    } else if (strobe_operator == 10u || strobe_operator == 11u) {
        return min(base, flash);
    } else if (strobe_operator == 13u) {
        return 1.0 - (1.0 - base) * (1.0 - flash);
    }
    // Copy, and the fallback for any tag this shader does not know.
    return flash;
}

fn strobe_apply(pixel: vec4<f32>, effect: EffectUniform) -> vec4<f32> {
    // Transparent pixels are never invented into coverage, matching the CPU
    // kernel's positive coverage test.
    if (pixel.a <= 0.0) {
        return pixel;
    }
    let weight = clamp(effect.params.w, 0.0, 1.0);
    let mode = u32(effect.extra0.x + 0.5);
    let strobe_operator = u32(effect.extra0.y + 0.5);
    if (mode == 2u) {
        return vec4<f32>(pixel.rgb, pixel.a * (1.0 - weight));
    }
    var result = pixel.rgb;
    for (var channel = 0u; channel < 3u; channel = channel + 1u) {
        let base = pixel[channel];
        let flash = effect.params[channel];
        let combined = strobe_combine(strobe_operator, base, flash);
        result[channel] = base + (combined - base) * weight;
    }
    return vec4<f32>(result, pixel.a);
}

// Beam is a pure point op: the authored segment is normalised to the frame, so
// the shader needs only the fragment centre. Every step mirrors
// `mondrian-effects/src/beam.rs`.
fn beam_apply(pixel: vec4<f32>, position: vec2<f32>, effect: EffectUniform) -> vec4<f32> {
    // `position` is the fragment centre offset by -0.5, so adding 0.5 back
    // yields the pixel centre the CPU kernel uses (`column + 0.5`).
    let point = position + vec2<f32>(0.5);
    let frame_size = uniforms.geometry.zw;
    // params is [length, time, thickness_start, thickness_end]: the beam runs
    // from `extra0.xy` towards `extra0.zw`, shortened by `length`. The axis is
    // scaled directly, exactly like the CPU kernel, so no cancellation can
    // widen the parity budget.
    let start_point = effect.extra0.xy * frame_size;
    let end_point = effect.extra0.zw * frame_size;
    let axis = (end_point - start_point) * clamp(effect.params.x, 0.0, 1.0);
    let axis_length2 = max(dot(axis, axis), 1e-6);
    let s = clamp(dot(point - start_point, axis) / axis_length2, 0.0, 1.0);
    let nearest = start_point + axis * s;
    let distance = length(point - nearest);
    // color is [softness, perspective, composite, 0]. The perspective term is
    // asymmetric around the midpoint: 0.5x at the start, 1.5x at the end.
    let base_half = mix(effect.params.z, effect.params.w, s) * 0.5;
    let half = max(base_half * (1.0 + effect.color.y * (s - 0.5)), 0.0);
    let core = 1.0 - smoothstep(0.0, max(half, 0.5), distance);
    let band = max(half * (1.0 + effect.color.x * 4.0), half + 0.5);
    let halo = 1.0 - smoothstep(max(half, 0.5), band, distance);
    // The CPU kernel returns the input untouched when the halo is empty, which
    // is the only way a transparent pixel stays bit-identical.
    if (halo <= 0.0) {
        return pixel;
    }
    // extra1 is [inside r, inside g, inside b, beam tag] and extra2 is the
    // outside colour.
    let colour = mix(effect.extra2.xyz, effect.extra1.xyz, core);
    let pulse = 1.0 - smoothstep(0.02, 0.25, abs(s - effect.params.y));
    // `gain` is formed before the colour product so the three channels follow
    // the CPU kernel's operation order.
    let gain = halo * (1.0 + 0.75 * pulse);
    let light = colour * gain;
    let blend = clamp(effect.color.z, 0.0, 1.0);
    // composite = 0 adds the light, composite = 1 covers the source by the
    // halo. RGB is never clamped, so the beam itself may exceed 1.
    let added = pixel.rgb + light;
    let covered = mix(pixel.rgb, light, halo);
    let alpha = mix(clamp(pixel.a + halo, 0.0, 1.0), max(pixel.a, halo), blend);
    if (alpha <= 0.0) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }
    return vec4<f32>(mix(added, covered, blend), alpha);
}

// TTL-02 形状 (Shape): one actor-authored signed-distance shape stamped onto the
// frame with a fill, a stroke and one of four boolean modes. Every expression
// mirrors `mondrian-effects/src/shape.rs` operation for operation, because the
// shared AA band is only `d <= -0.5 ... d >= 0.5` wide and any reassociation
// would move the parity fixture's straddling pixels.
fn shape_cross(left: vec2<f32>, right: vec2<f32>) -> f32 {
    return left.x * right.y - left.y * right.x;
}

// Point-to-segment distance. The CPU kernel guards the zero-length segment by
// falling back to the endpoint distance; the guard is spelled the same way here
// so a line with a zero extent still returns the exact endpoint distance.
fn shape_segment_distance(point: vec2<f32>, a: vec2<f32>, b: vec2<f32>) -> f32 {
    let ab = b - a;
    let denominator = dot(ab, ab);
    if (denominator <= 1e-12) {
        return length(point - a);
    }
    let t = clamp(dot(point - a, ab) / denominator, 0.0, 1.0);
    return length((point - a) - ab * t);
}

fn ellipse_distance(point: vec2<f32>, axes: vec2<f32>, band: f32) -> f32 {
    let rotate_axes = axes.x < axes.y;
    let p = abs(select(point, point.yx, rotate_axes));
    let size = select(axes, axes.yx, rotate_axes);
    let a = size.x;
    let b = size.y;
    if b <= 0.0 {
        return 3.402823466e38;
    }
    if p.x - a >= band || p.y - b >= band {
        return band;
    }
    if a == b {
        return length(p) - a;
    }
    if b <= 1.0e-6 {
        return length(vec2(max(p.x - a, 0.0), p.y));
    }
    let major = p.x / a;
    let minor = p.y / b;
    let radius = sqrt(fma(major, major, minor * minor));
    let lower = (radius - 1.0) * b;
    if abs(lower) >= band {
        return lower;
    }
    let ratio = b / a;
    let focus = fma(-ratio, ratio, 1.0);
    let scaled_minor = (p.y / a) * ratio;
    var delta = vec2(a - p.x, 0.0);
    if scaled_minor == 0.0 {
        if major < focus {
            let x = major / focus;
            delta = vec2(a * x - p.x, b * sqrt(max(fma(-x, x, 1.0), 0.0)));
        }
    } else {
        var lo = max(scaled_minor, major - focus);
        var hi = max(sqrt(fma(major, major, scaled_minor * scaled_minor)), lo);
        for (var iteration = 0u; iteration < 32u; iteration += 1u) {
            var midpoint = lo + (hi - lo) * 0.5;
            if hi > 2.0 * lo {
                midpoint = sqrt(lo) * sqrt(hi);
            }
            if midpoint <= lo || midpoint >= hi {
                break;
            }
            let u = major / (focus + midpoint);
            let v = scaled_minor / midpoint;
            if fma(u - 1.0, u + 1.0, v * v) > 0.0 {
                lo = midpoint;
            } else {
                hi = midpoint;
            }
        }
        let s = lo + (hi - lo) * 0.5;
        let t = fma(-ratio, ratio, s);
        delta = p * vec2(t / (focus + s), t / s);
    }
    let magnitude = sqrt(fma(delta.x, delta.x, delta.y * delta.y));
    return select(magnitude, -magnitude, radius < 1.0);
}

// Signed distance in pixels, negative inside. The largest finite f32 stands in
// for the CPU kernel's `+INFINITY` empty set: `clamp(0.5 - d, 0.0, 1.0)`
// saturates to zero for either value, and the finite sentinel cannot leak an
// infinity into the stroke band arithmetic where it would meet a NaN.
fn shape_distance(
    q: vec2<f32>,
    half_size: vec2<f32>,
    corner_radius: f32,
    vertices: f32,
    inner_ratio: f32,
    kind: u32,
    stroke_width: f32,
) -> f32 {
    let hx = half_size.x;
    let hy = half_size.y;
    // The line keeps its 1 px ridge even at size zero, so it is the only shape
    // that survives the degenerate test below.
    if (kind == 5u) {
        // Unsigned spine distance: the centred band applies half the stroke
        // width exactly once, producing a solid capsule rather than two rails.
        return shape_segment_distance(
            q,
            vec2<f32>(-hx, 0.0),
            vec2<f32>(hx, 0.0),
        );
    }
    // Every other shape is the empty set when either half extent is zero.
    if (min(hx, hy) == 0.0) {
        return 3.4028235e38;
    }
    if (kind == 0u) {
        // Rectangle: the corner radius is clamped to the shorter half extent,
        // and the distance is exact, including the rounded corners.
        let radius = clamp(corner_radius, 0.0, min(hx, hy));
        let offset = abs(q) - vec2<f32>(hx - radius, hy - radius);
        return length(max(offset, vec2<f32>(0.0))) +
            min(max(offset.x, offset.y), 0.0) - radius;
    }
    if (kind == 1u) {
        return length(q) - min(hx, hy);
    }
    if (kind == 2u) {
        return ellipse_distance(q, half_size, stroke_width + 0.5);
    }
    let n = clamp(round(vertices), 3.0, 20.0);
    if (kind == 3u) {
        // Polygon half-plane field (not exact Euclidean distance outside the
        // corners), matching the CPU's AA approximation. The first vertex points
        // along +X, so edge normals sit at (2i+1)pi/n.
        let radius = min(hx, hy);
        let apothem = radius * cos(3.141592653589793 / n);
        var distance = -3.4028235e38;
        for (var index = 0.0; index < n; index = index + 1.0) {
            let angle = (2.0 * index + 1.0) * 3.141592653589793 / n;
            let normal = vec2<f32>(cos(angle), sin(angle));
            distance = max(distance, dot(q, normal) - apothem);
        }
        return distance;
    }
    // Star: fold the local point into one sector and measure to the two nearest
    // spokes. Inside a sector the closest edge is always one of those spokes, so
    // the distance stays exact, at the cost of two segment tests.
    let radius = min(hx, hy);
    let inner = radius * clamp(inner_ratio, 0.001, 1.0);
    let rho = length(q);
    // The CPU kernel's atan2(0, 0) is 0; spelling that out keeps a pixel exactly
    // on the centre from handing a NaN to the sector fold.
    let phase = select(atan2(q.y, q.x), 0.0, rho == 0.0);
    // `sector` and `period` are spelled as the CPU kernel spells them: one
    // rounding for the half sector and an exact doubling for the period.
    let sector = 3.141592653589793 / n;
    let period = sector + sector;
    // Euclidean remainder, identical to the CPU kernel's `rem_euclid`: `%` is
    // the exact IEEE remainder and the negative branch folds it back into
    // [0, period).
    var wrapped = phase % period;
    if (wrapped < 0.0) {
        wrapped = wrapped + period;
    }
    let folded = select(wrapped, period - wrapped, wrapped > sector);
    let local = vec2<f32>(rho * cos(folded), rho * sin(folded));
    let tip = vec2<f32>(radius, 0.0);
    let side = vec2<f32>(inner * cos(sector), inner * sin(sector));
    let mirror = vec2<f32>(inner * cos(sector), -inner * sin(sector));
    let distance = min(
        shape_segment_distance(local, tip, side),
        shape_segment_distance(local, tip, mirror),
    );
    let inside = shape_cross(side - tip, local - tip) *
        shape_cross(side - tip, -tip) > 0.0;
    return select(distance, -distance, inside);
}

fn shape_apply(
    pixel: vec4<f32>,
    position: vec2<f32>,
    effect: EffectUniform,
) -> vec4<f32> {
    // `position` is the fragment centre offset by -0.5, so adding 0.5 back
    // yields the same pixel coordinates the CPU kernel uses (`column + 0.5`)
    // without a second scale.
    let point = position + vec2<f32>(0.5);
    let frame_size = uniforms.geometry.zw;
    // The six packed cells are params, color, extra0, extra1, extra2, extra3 in
    // the order `ShapeGrade::gpu_controls` returns them.
    let half_size = effect.params.xy;
    let corner_radius = effect.params.z;
    let vertices = effect.params.w;
    let inner_ratio = effect.color.x;
    let stroke_width = effect.color.y;
    let rotation = effect.color.z;
    let opacity = effect.color.w;
    let fill_opacity = effect.extra0.x;
    let kind = u32(effect.extra0.y + 0.5);
    let stroke_position = u32(effect.extra0.z + 0.5);
    let boolean_mode = u32(effect.extra0.w + 0.5);
    let fill_colour = effect.extra1;
    let stroke_colour = effect.extra2;
    // The shape centre is the normalised position scaled by the frame extent.
    let centre = effect.extra3.xy * frame_size;
    // Local coordinates are the frame-space offset rotated by -theta, written
    // exactly like the CPU kernel's (cos, sin) pair.
    let cos_theta = cos(rotation);
    let sin_theta = sin(rotation);
    let dx = point.x - centre.x;
    let dy = point.y - centre.y;
    let q = vec2<f32>(
        dx * cos_theta + dy * sin_theta,
        dy * cos_theta - dx * sin_theta,
    );
    let distance = shape_distance(
        q,
        half_size,
        corner_radius,
        vertices,
        inner_ratio,
        kind,
        stroke_width,
    );
    // Fill coverage is the 1 px AA band; the line has no fill surface.
    var fill_coverage = clamp(0.5 - distance, 0.0, 1.0);
    if (kind == 5u) {
        fill_coverage = 0.0;
    }
    // The stroke band is centred on the distance field and shifted by the
    // authored position. The line is always centred and never thinner than 1 px.
    let band_width = select(stroke_width, max(stroke_width, 1.0), kind == 5u);
    var band_distance = 0.0;
    if (kind == 5u || stroke_position == 1u) {
        band_distance = max(
            -band_width * 0.5 - distance,
            distance - band_width * 0.5,
        );
    } else if (stroke_position == 0u) {
        band_distance = max(-band_width - distance, distance);
    } else {
        band_distance = max(-distance, distance - band_width);
    }
    var stroke_coverage = 0.0;
    if (band_width > 0.0) {
        stroke_coverage = clamp(0.5 - band_distance, 0.0, 1.0);
    }
    // The shape's own composite: the stroke covers the fill, so the stroke
    // weight gates the fill contribution.
    let fill_weight = fill_coverage * fill_opacity * opacity * fill_colour.a;
    let stroke_weight = stroke_coverage * opacity * stroke_colour.a;
    let weight = clamp(
        stroke_weight + fill_weight * (1.0 - stroke_weight),
        0.0,
        1.0,
    );
    let shape_premultiplied = stroke_colour.rgb * stroke_weight +
        fill_colour.rgb * fill_weight * (1.0 - stroke_weight);
    // Intersect clears the source outside the shape, including zero-opacity
    // shapes. Only the other three modes reduce to identity at zero coverage.
    if (weight <= 0.0 && boolean_mode != 2u) {
        if (pixel.a == 0.0) { return vec4<f32>(0.0); }
        return pixel;
    }
    // The fused chain carries straight RGB. Associate only for Shape's boolean
    // algebra, then unassociate before the next point operation/compositor.
    // Transparent inputs still receive Add and Exclude coverage.
    let source_alpha = clamp(pixel.a, 0.0, 1.0);
    var source_weight = 1.0 - weight;
    var shape_weight = 0.0;
    if (boolean_mode == 0u) {
        shape_weight = 1.0;
    } else if (boolean_mode == 2u) {
        source_weight = weight;
    } else if (boolean_mode == 3u) {
        shape_weight = 1.0 - source_alpha;
    }
    let weighted_source_alpha = source_alpha * source_weight;
    let alpha = weighted_source_alpha + weight * shape_weight;
    if (alpha <= 0.0) {
        return vec4<f32>(0.0);
    }
    let result = pixel.rgb * weighted_source_alpha + shape_premultiplied * shape_weight;
    return vec4<f32>(result / alpha, alpha);
}

fn scanlines_apply(pixel: vec4<f32>, position: vec2<f32>, effect: EffectUniform) -> vec4<f32> {
    // Appearance zero leaves the source untouched; the CPU kernel short-circuits
    // the same configuration, so both paths return the pixel bit for bit.
    if (effect.params.x <= 0.0 && effect.extra1.w <= 0.5) {
        return pixel;
    }
    let centre = position + vec2<f32>(0.5);
    let u = centre.x / uniforms.geometry.z;
    let v = centre.y / uniforms.geometry.w;
    let along = v * effect.color.y + u * effect.color.z;
    let phase_base = along * effect.params.y + effect.color.x;
    let soften = 0.5 - 0.48 * effect.params.z;
    let soften_start = 1.0 - soften;
    var scan = vec3<f32>(0.0);
    for (var channel = 0u; channel < 3u; channel = channel + 1u) {
        let phase = phase_base + effect.extra2[channel];
        let centred = fract(phase);
        let t = min(centred / effect.params.w, 1.0);
        let profile = 1.0 - smoothstep(soften_start, 1.0, t);
        let first = effect.extra0[channel];
        let second = effect.extra1[channel];
        scan[channel] = first + (second - first) * profile;
    }
    let luma = dot(scan, vec3<f32>(0.2126, 0.7152, 0.0722));
    scan = vec3<f32>(luma) + (scan - vec3<f32>(luma)) * effect.color.w;
    if (effect.extra1.w > 0.5) {
        return vec4<f32>(scan, pixel.a);
    }
    let composite_index = effect.extra2.w;
    var result = pixel.rgb;
    for (var channel = 0u; channel < 3u; channel = channel + 1u) {
        let base = result[channel];
        let pattern = 1.0 + (scan[channel] - 1.0) * effect.params.x;
        var composited = pattern;
        if (composite_index < 0.5) {
            composited = select(
                1.0 - 2.0 * (1.0 - base) * (1.0 - pattern),
                2.0 * base * pattern,
                base < 0.5,
            );
        } else if (composite_index < 1.5) {
            composited = 1.0 - (1.0 - base) * (1.0 - pattern);
        } else if (composite_index < 2.5) {
            composited = base + pattern;
        } else if (composite_index < 3.5) {
            composited = base * pattern;
        }
        result[channel] = base + (composited - base) * effect.extra0.w;
    }
    return vec4<f32>(result, pixel.a);
}

const EXPOSURE_F32_MAX: f32 = 3.402823466e38;

fn exposure_signed_power(value: f32, gamma: f32) -> f32 {
    if (value == 0.0) { return 0.0; }
    let magnitude = pow(abs(value), 1.0 / gamma);
    return select(-magnitude, magnitude, value > 0.0);
}

fn exposure_stage_apply(value: f32, exposure: f32, offset: f32, gamma: f32) -> f32 {
    if (exposure == 0.0 && offset == 0.0 && gamma == 1.0) { return value; }
    let raised = exp2(exposure) * value + offset;
    if (gamma == 1.0) { return raised; }
    return exposure_signed_power(raised, gamma);
}

fn exposure_saturate(value: f32) -> f32 {
    return clamp(value, -EXPOSURE_F32_MAX, EXPOSURE_F32_MAX);
}

fn exposure_srgb_encode(value: f32) -> f32 {
    let magnitude = abs(value);
    if (magnitude == 0.0) { return 0.0; }
    var encoded: f32;
    if (magnitude <= 0.0031308) {
        encoded = 12.92 * magnitude;
    } else {
        encoded = 1.055 * pow(magnitude, 1.0 / 2.4) - 0.055;
    }
    return select(-encoded, encoded, value > 0.0);
}

fn exposure_srgb_decode(encoded: f32) -> f32 {
    let magnitude = abs(encoded);
    if (magnitude == 0.0) { return 0.0; }
    var linear: f32;
    if (magnitude <= 0.04045) {
        linear = magnitude / 12.92;
    } else {
        linear = pow((magnitude + 0.055) / 1.055, 2.4);
    }
    return select(-linear, linear, encoded > 0.0);
}

fn exposure_stage_is_neutral(stage: vec3<f32>) -> bool {
    return stage.x == 0.0 && stage.y == 0.0 && stage.z == 1.0;
}

fn exposure_grade_is_identity(effect: EffectUniform) -> bool {
    let master = exposure_stage_is_neutral(effect.params.xyz);
    if (effect.header.y != 1u) {
        return master;
    }
    return master
        && exposure_stage_is_neutral(effect.color.xyz)
        && exposure_stage_is_neutral(effect.extra0.xyz)
        && exposure_stage_is_neutral(effect.extra1.xyz);
}

fn exposure_grade_apply(pixel: vec4<f32>, effect: EffectUniform) -> vec4<f32> {
    if (!(pixel.a > 0.0)) { return pixel; }
    // The builder normally omits a neutral grade. A directly constructed
    // neutral operation must still mirror the CPU's identity short-circuit,
    // including when bypass is true: identity must not run a transfer
    // round-trip.
    if (exposure_grade_is_identity(effect)) { return pixel; }
    var rgb = pixel.rgb;
    let bypass = effect.header.z != 0u;
    let individual = effect.header.y == 1u;
    if (bypass) {
        rgb = vec3<f32>(
            exposure_srgb_encode(rgb.x),
            exposure_srgb_encode(rgb.y),
            exposure_srgb_encode(rgb.z),
        );
    }
    rgb = vec3<f32>(
        exposure_stage_apply(rgb.x, effect.params.x, effect.params.y, effect.params.z),
        exposure_stage_apply(rgb.y, effect.params.x, effect.params.y, effect.params.z),
        exposure_stage_apply(rgb.z, effect.params.x, effect.params.y, effect.params.z),
    );
    if (individual) {
        rgb = vec3<f32>(
            exposure_stage_apply(rgb.x, effect.color.x, effect.color.y, effect.color.z),
            exposure_stage_apply(rgb.y, effect.extra0.x, effect.extra0.y, effect.extra0.z),
            exposure_stage_apply(rgb.z, effect.extra1.x, effect.extra1.y, effect.extra1.z),
        );
    }
    if (bypass) {
        let encoded = vec3<f32>(
            exposure_saturate(rgb.x),
            exposure_saturate(rgb.y),
            exposure_saturate(rgb.z),
        );
        let linear = vec3<f32>(
            exposure_srgb_decode(encoded.x),
            exposure_srgb_decode(encoded.y),
            exposure_srgb_decode(encoded.z),
        );
        rgb = vec3<f32>(
            exposure_saturate(linear.x),
            exposure_saturate(linear.y),
            exposure_saturate(linear.z),
        );
    }
    return vec4<f32>(rgb, pixel.a);
}

fn apply_effects(input: vec4<f32>, position: vec2<f32>) -> vec4<f32> {
    if (input.a <= 0.0 && uniforms.pass_control == 0u) { return input; }
    var pixel = input;
    for (var index = 0u; index < 16u; index = index + 1u) {
        if (index >= uniforms.effect_count) { break; }
        // Coverage may be removed or restored by any preceding operation.
        if (pixel.a <= 0.0 && (uniforms.pass_control & (1u << index)) == 0u) {
            continue;
        }
        let effect = uniforms.effects[index];
        if (effect.header.x == 1u) {
            let exposure = exp2(clamp(effect.params.x, -4.0, 4.0));
            let contrast = clamp(effect.params.y, 0.0, 3.0);
            let saturation = clamp(effect.params.z, 0.0, 3.0);
            var rgb = pixel.rgb * exposure;
            if (contrast != 1.0) {
                let pivot = vec3<f32>(0.18);
                rgb = (rgb - pivot) * contrast + pivot;
            }
            if (saturation != 1.0) {
                let luma = vec3<f32>(dot(rgb, effect.color.xyz));
                rgb = luma + (rgb - luma) * saturation;
            }
            pixel = vec4<f32>(rgb, pixel.a);
        } else if (effect.header.x == 2u) {
            let intensity = clamp(effect.params.x, 0.0, 1.0);
            if (intensity > 0.0001 && pixel.a > 0.0) {
                let graded = sample_creative_lut(effect, pixel.rgb);
                pixel = vec4<f32>(pixel.rgb + (graded - pixel.rgb) * intensity, pixel.a);
            }
        } else if (effect.header.x == 3u) {
            let center = max((uniforms.geometry.zw - vec2<f32>(1.0)) * 0.5, vec2<f32>(1.0));
            let normalized = (position - center) / center;
            let distance = min(length(normalized), 1.0);
            let feather = clamp(effect.params.y, 0.05, 1.0);
            let gain = 1.0 - smoothstep(1.0 - feather * 0.85, 1.0, distance) * effect.params.x;
            pixel = vec4<f32>(pixel.rgb * gain, pixel.a);
        } else if (effect.header.x == 4u) {
            let noise = grain_noise(position) * clamp(effect.params.x, 0.0, 1.0) * 0.18;
            pixel = vec4<f32>(pixel.rgb + vec3<f32>(noise), pixel.a);
        } else if (effect.header.x == 5u) {
            let normalized_center = (position + vec2<f32>(0.5)) / uniforms.geometry.zw;
            let left = clamp(effect.params.x, 0.0, 1.0);
            let top = clamp(effect.params.y, 0.0, 1.0);
            let right = 1.0 - clamp(effect.params.z, 0.0, 1.0);
            let bottom = 1.0 - clamp(effect.params.w, 0.0, 1.0);
            if (normalized_center.x < left || normalized_center.x >= right ||
                normalized_center.y < top || normalized_center.y >= bottom) {
                pixel = vec4<f32>(0.0);
            }
        } else if (effect.header.x == 6u) {
            let rgb = vec3<f32>(
                dot(effect.params.xyz, pixel.rgb),
                dot(effect.color.xyz, pixel.rgb),
                dot(effect.extra0.xyz, pixel.rgb),
            );
            pixel = vec4<f32>(rgb, pixel.a);
        } else if (effect.header.x == 7u) {
            let lifted = pixel.rgb + effect.color.xyz * (vec3<f32>(1.0) - pixel.rgb);
            let gained = lifted * effect.extra1.xyz;
            let powered = sign(gained) * pow(abs(gained), effect.extra0.xyz);
            pixel = vec4<f32>(powered + effect.params.xyz, pixel.a);
        } else if (effect.header.x == 8u) {
            let sop = pow(
                max(pixel.rgb * effect.params.xyz + effect.color.xyz, vec3<f32>(0.0)),
                effect.extra0.xyz,
            );
            let luma = dot(sop, vec3<f32>(0.2126, 0.7152, 0.0722));
            pixel = vec4<f32>(vec3<f32>(luma) + (sop - vec3<f32>(luma)) * effect.extra1.x, pixel.a);
        } else if (effect.header.x == 9u) {
            pixel = vec4<f32>(apply_color_curves(effect, pixel.rgb), pixel.a);
        } else if (effect.header.x == 11u) {
            let threshold = effect.params.x;
            let rolloff = effect.params.y;
            let strength = clamp(effect.params.z, 0.0, 1.0);
            let peak = max(pixel.r, max(pixel.g, pixel.b));
            if (peak > threshold && strength > 0.000001) {
                let transition = clamp((peak - threshold) / rolloff, 0.0, 1.0);
                let weight = transition * transition * (3.0 - 2.0 * transition) * strength;
                let luminance = dot(pixel.rgb, effect.color.xyz);
                pixel = vec4<f32>(mix(pixel.rgb, vec3<f32>(luminance), weight), pixel.a);
            }
        } else if (effect.header.x == 12u) {
            pixel = vec4<f32>(apply_hdr_grading(effect, pixel.rgb), pixel.a);
        } else if (effect.header.x == 13u) {
            // Packed `InvertChannels::gpu_scope`: header.y selects the RGB
            // channels inverted with `1 - x`, header.z carries alpha/hue/
            // saturation/lightness in bits 0..3, params.x retains that
            // fraction of the source pixel.
            let color_mask = effect.header.y;
            let flags = effect.header.z;
            var rgb = pixel.rgb;
            if ((flags & 2u) != 0u) {
                rgb = invert_hue(rgb);
            }
            if ((flags & 4u) != 0u) {
                rgb = invert_saturation(rgb);
            }
            if ((flags & 8u) != 0u) {
                rgb = invert_lightness(rgb);
            }
            var color = rgb;
            if ((color_mask & 1u) != 0u) { color.r = 1.0 - pixel.r; }
            if ((color_mask & 2u) != 0u) { color.g = 1.0 - pixel.g; }
            if ((color_mask & 4u) != 0u) { color.b = 1.0 - pixel.b; }
            let alpha = select(pixel.a, 1.0 - pixel.a, (flags & 1u) != 0u);
            let retained = clamp(effect.params.x, 0.0, 1.0);
            let inverted = vec4<f32>(color, alpha);
            if (retained <= 0.0) {
                pixel = inverted;
            } else if (retained < 1.0) {
                pixel = mix(inverted, pixel, vec4<f32>(retained));
            }
        } else if (effect.header.x == 14u) {
            // `HueSaturationGrade::gpu_controls`: params carries the hue turns,
            // saturation scale, lightness offset, and colorize amount; color
            // carries the tint hue, tint saturation, tint lightness, and the band
            // center in turns (negative selects the master band).
            let weight = hue_saturation_band_weight(pixel.rgb, effect.color.w);
            var rgb = pixel.rgb;
            if (weight > 0.0) {
                rgb = mix(rgb, hue_saturation_shifted(rgb, effect.params), weight);
            }
            if (effect.params.w > 0.0) {
                rgb = mix(rgb, hue_saturation_tinted(rgb, effect.color), effect.params.w);
            }
            pixel = vec4<f32>(rgb, pixel.a);
        } else if (effect.header.x == 15u) {
            // `BlackAndWhiteGrade::gpu_controls`: params carries the first four
            // hue weights, color carries the last two weights plus the tint
            // amount, and extra0 carries the tint color.
            let gray = black_and_white(
                pixel.rgb,
                effect.params,
                vec2<f32>(effect.color.x, effect.color.y),
                effect.color.z,
                effect.extra0.xyz,
            );
            pixel = vec4<f32>(gray, pixel.a);
        } else if (effect.header.x == 17u) {
                // `ChannelMixerGrade`: params/color/extra0 hold the three output rows in
                // percent, extra1.x flags monochrome output.
                let red = vec3<f32>(
                    dot(pixel.rgb, vec3<f32>(effect.params.x, effect.params.y, effect.params.z))
                        + effect.params.w,
                    dot(pixel.rgb, vec3<f32>(effect.color.x, effect.color.y, effect.color.z))
                        + effect.color.w,
                    dot(pixel.rgb, vec3<f32>(effect.extra0.x, effect.extra0.y, effect.extra0.z))
                        + effect.extra0.w,
                ) / 100.0;
                if (effect.extra1.x > 0.5) {
                    let gray = red.r;
                    pixel = vec4<f32>(gray, gray, gray, pixel.a);
                } else {
                    pixel = vec4<f32>(red.r, red.g, red.b, pixel.a);
                }
        } else if (effect.header.x == 18u) {
            // `ThresholdGrade`: params.x is the level and color.xyz the
            // working-space luminance coefficients.
            let luminance = dot(pixel.rgb, effect.color.xyz);
            let value = select(0.0, 1.0, luminance >= effect.params.x);
            pixel = vec4<f32>(value, value, value, pixel.a);
        } else if (effect.header.x == 19u) {
            // `PosterizeGrade`: params.x is the level count per channel.
            let steps = max(effect.params.x - 1.0, 1.0);
            // Round half away from zero, matching f32::round on the CPU side.
            let scaled = pixel.rgb * steps;
            let magnitude = floor(abs(scaled) + 0.5) * sign(scaled);
            pixel = vec4<f32>(magnitude / steps, pixel.a);
        } else if (effect.header.x == 20u) {
            // `TintGrade`: params is the amount followed by the working-space
            // luminance coefficients, color.xyz the black target plus
            // extra0.xy carrying the white target's green and blue. The remap
            // never clamps, so HDR and negative scene-linear values survive.
            let luminance = dot(pixel.rgb, effect.params.yzw);
            let black = effect.color.xyz;
            let white = vec3<f32>(effect.color.w, effect.extra0.x, effect.extra0.y);
            let tint_target = black + (white - black) * luminance;
            pixel = vec4<f32>(mix(pixel.rgb, tint_target, effect.params.x), pixel.a);
        } else if (effect.header.x == 21u) {
            // `VibranceGrade`: params packs the two author controls followed by
            // the first two working-space luminance coefficients, extra0.x the
            // third. The scale is non-negative by construction, so the kernel
            // needs no clamp and extended-range colours keep their sign.
            let coefficients = vec3<f32>(effect.params.z, effect.params.w, effect.extra0.x);
            let luminance = dot(pixel.rgb, coefficients);
            let maximum = max(pixel.r, max(pixel.g, pixel.b));
            let minimum = min(pixel.r, min(pixel.g, pixel.b));
            let vivid = clamp((maximum - minimum) / max(maximum, 1.0e-6), 0.0, 1.0);
            let muted = 1.0 - vivid;
            let scale = (1.0 + effect.params.x * muted * muted) * (1.0 + effect.params.y);
            pixel = vec4<f32>(luminance + (pixel.rgb - luminance) * scale, pixel.a);
        } else if (effect.header.x == 22u) {
            // `TritoneGrade`: params is the blend amount followed by the
            // working-space luminance coefficients; color.xyz and extra0.xy hold
            // the shadow and mid ramp colours, extra0.zw and extra1.x the high
            // ramp colour. The ramp clamps the position, not the source, so
            // extended-range pixels keep their value.
            let coefficients = vec3<f32>(effect.params.y, effect.params.z, effect.params.w);
            let position = clamp(dot(pixel.rgb, coefficients), 0.0, 1.0);
            let shadows = effect.color.xyz;
            let midtones = vec3<f32>(effect.color.w, effect.extra0.x, effect.extra0.y);
            let highlights = vec3<f32>(effect.extra0.z, effect.extra0.w, effect.extra1.x);
            let ramp = select(
                mix(midtones, highlights, position * 2.0 - 1.0),
                mix(shadows, midtones, position * 2.0),
                position <= 0.5
            );
            pixel = vec4<f32>(mix(ramp, pixel.rgb, effect.params.x), pixel.a);
        } else if (effect.header.x == 24u) {
            // `ExtractGrade`: the authored channel becomes the matte and alpha
            // is left alone.
            let channel = effect.params.x;
            var value: f32;
            if (channel < 0.5) {
                value = dot(pixel.rgb, effect.color.xyz);
            } else if (channel < 1.5) {
                value = pixel.r;
            } else if (channel < 2.5) {
                value = pixel.g;
            } else if (channel < 3.5) {
                value = pixel.b;
            } else {
                value = pixel.a;
            }
            // The compositor short circuits zero coverage, so the matte only
            // replaces a pixel that is actually visible.
            if (pixel.a > 0.0) {
                let matte = extract_matte(value, effect);
                pixel = vec4<f32>(matte, matte, matte, pixel.a);
            }
        } else if (effect.header.x == 25u) {
            // `BrightnessContrastGrade`: params.x is the gain, params.y the
            // offset in the working domain and params.z the legacy clipping
            // toggle. Alpha is never authored, so a pixel without coverage is
            // left alone, exactly like the CPU kernel does.
            if (pixel.a > 0.0) {
                let shifted = pixel.rgb * effect.params.x + effect.params.y;
                let rgb = select(
                    shifted,
                    clamp(shifted, vec3<f32>(0.0), vec3<f32>(1.0)),
                    effect.params.z > 0.5
                );
                pixel = vec4<f32>(rgb, pixel.a);
            }
        } else if (effect.header.x == 26u) {
            // `LevelsGrade`: params is [input_black, input_white, gamma,
            // output_black] and extra0 is [output_white, channel menu number,
            // clip_output_black menu number, clip_output_white menu number].
            let channel = effect.extra0.y;
            if (channel > 4.5) {
                // Alpha mode authors coverage, so the value is mapped even when
                // it arrives at zero: creating coverage is the point of the
                // grade. The colour channels are never authored here.
                pixel = vec4<f32>(pixel.rgb, levels_map(pixel.a, effect));
            } else if (pixel.a > 0.0) {
                // Colour modes never author coverage, so a pixel without
                // coverage is left exactly as it arrived.
                let red = select(pixel.r, levels_map(pixel.r, effect), channel < 2.5);
                let green = select(
                    pixel.g,
                    levels_map(pixel.g, effect),
                    channel < 1.5 || (channel > 2.5 && channel < 3.5)
                );
                let blue = select(
                    pixel.b,
                    levels_map(pixel.b, effect),
                    channel < 1.5 || channel > 3.5
                );
                pixel = vec4<f32>(red, green, blue, pixel.a);
            }
        } else if (effect.header.x == 27u) {
            // `RampGrade`: params is [start.x, start.y, end.x, end.y], color is
            // the start colour, extra0 the end colour and extra1
            // [shape tag, scatter, blend_with_original, 0]. The ramp never
            // authors coverage, so a pixel without coverage is left alone. The
            // gradient is straight alpha here: the composite blends it with
            // `blend_straight_alpha`, so it must not be premultiplied.
            if (pixel.a > 0.0) {
                let coords = floor(max(position, vec2<f32>(0.0)) + vec2<f32>(0.5));
                let delta = effect.params.zw - effect.params.xy;
                let length_squared = dot(delta, delta);
                let offset = coords - effect.params.xy;
                var t = 0.0;
                if (length_squared > 1.0e-12) {
                    if (effect.extra1.x < 0.5) {
                        t = dot(offset, delta) / length_squared;
                    } else {
                        t = length(offset) / sqrt(length_squared);
                    }
                }
                if (effect.extra1.y > 0.0) {
                    let jitter = ramp_unit_noise(u32(coords.x), u32(coords.y)) - 0.5;
                    t = t + jitter * (effect.extra1.y / 255.0);
                }
                t = clamp(t, 0.0, 1.0);
                let gradient = effect.color.rgb + (effect.extra0.rgb - effect.color.rgb) * t;
                pixel = vec4<f32>(mix(gradient, pixel.rgb, effect.extra1.z), pixel.a);
            }
        } else if (effect.header.x == 28u) {
            // `ArithmeticGrade`: params is [operator index, red, green, blue] and
            // extra0.x the clipping toggle. Each colour channel is combined with
            // its own authored value; alpha is never authored, so a pixel without
            // coverage is left exactly as it arrived.
            if (pixel.a > 0.0) {
                let operation = i32(effect.params.x);
                let values = effect.params.yzw;
                let clip_result = effect.extra0.x > 0.5;
                let red = arithmetic_combine(pixel.r, values.x, operation, clip_result);
                let green = arithmetic_combine(pixel.g, values.y, operation, clip_result);
                let blue = arithmetic_combine(pixel.b, values.z, operation, clip_result);
                pixel = vec4<f32>(red, green, blue, pixel.a);
            }
        } else if (effect.header.x == 29u) {
            // `LeaveColorGrade`: params is [amount, tolerance, softness, match
            // mode] and color is the kept colour. The match distance follows the
            // CPU kernel exactly: the RGB cube distance normalised by sqrt(3), or
            // the circular hue distance from the shared hue expression. The
            // explicit epsilon keeps the soft edge wider than the tolerance even
            // when the authored softness is zero. Alpha is never authored, so a
            // pixel without coverage is left exactly as it arrived.
            if (pixel.a > 0.0) {
                let kept = effect.color.rgb;
                var match_distance: f32;
                if (effect.params.w < 0.5) {
                    let difference = pixel.rgb - kept;
                    match_distance = sqrt(dot(difference, difference)) / 1.7320508;
                } else {
                    let difference = abs(leave_color_hue(pixel.rgb) - leave_color_hue(kept));
                    match_distance = 2.0 * min(difference, 1.0 - difference);
                }
                let edge0 = effect.params.y;
                let edge1 = effect.params.y + effect.params.z + 1.0e-4;
                var keep = 0.0;
                if (edge1 <= edge0) {
                    keep = select(0.0, 1.0, match_distance <= edge0);
                } else {
                    let t = clamp((match_distance - edge0) / (edge1 - edge0), 0.0, 1.0);
                    keep = 1.0 - t * t * (3.0 - 2.0 * t);
                }
                let grey = dot(pixel.rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
                let decolour = effect.params.x * (1.0 - keep);
                pixel = vec4<f32>(mix(pixel.rgb, vec3<f32>(grey), decolour), pixel.a);
            }
        } else if (effect.header.x == 30u) {
            // `BroadcastSafeGrade`: params is [safety mode, limit, 0, 0] and
            // extra0 is [locale, 0, 0, 0]. The limit was resolved on the CPU
            // from the authored IRE amplitude and the locale, so the shader
            // never re-derives the IRE. Mode 0 scales an over-limit luma toward
            // the limit, mode 1 mixes an over-limit sample toward its luma,
            // modes 2 and 3 key the unsafe or the safe samples out by clearing
            // alpha, and mode 4 clamps each channel. A pixel without coverage is
            // left exactly as it arrived, and the modes that do not key pass the
            // source alpha through.
            if (pixel.a > 0.0) {
                let limit = effect.params.y;
                let luma = dot(pixel.rgb, vec3<f32>(0.299, 0.587, 0.114));
                let maximum = max(pixel.r, max(pixel.g, pixel.b));
                let mode = i32(effect.params.x);
                if (mode == 0) {
                    if (luma > limit) {
                        pixel = vec4<f32>(pixel.rgb * (limit / luma), pixel.a);
                    }
                } else if (mode == 1) {
                    if (maximum > limit) {
                        let chroma = maximum - luma;
                        if (chroma > 1.0e-6) {
                            let amount = clamp((maximum - limit) / chroma, 0.0, 1.0);
                            pixel = vec4<f32>(mix(pixel.rgb, vec3<f32>(luma), amount), pixel.a);
                        }
                    }
                } else if (mode == 2) {
                    if (maximum > limit) {
                        pixel = vec4<f32>(pixel.rgb, 0.0);
                    }
                } else if (mode == 3) {
                    if (maximum <= limit) {
                        pixel = vec4<f32>(pixel.rgb, 0.0);
                    }
                } else {
                    pixel = vec4<f32>(
                        clamp(pixel.rgb, vec3<f32>(0.0), vec3<f32>(limit)),
                        pixel.a,
                    );
                }
            }
        } else if (effect.header.x == 40u) {
            // `HdrToneMappingGrade`: params is [mode code, gain, gamma,
            // 1 / hable(11.2)] and the extras are zero. The white-point inverse
            // was resolved on the CPU, so the shader never re-derives hable(11.2).
            // The mode code is one-based: 1 is Reinhard and 2 is Hable. The order
            // is fixed: exposure in, negative clamp, tone curve, then the inverse
            // gamma display encoding, all per channel. The filmic result is pinned
            // to one at the white point so the output stays display-referred,
            // exactly like the CPU kernel. Alpha passes through and a pixel
            // without coverage is left exactly as it arrived.
            if (pixel.a > 0.0) {
                let x = max(pixel.rgb * effect.params.y, vec3<f32>(0.0));
                let reinhard = x / (1.0 + x);
                let filmic = min(
                    (x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14)
                        * effect.params.w,
                    vec3<f32>(1.0),
                );
                let y = select(reinhard, filmic, effect.params.x > 1.5);
                pixel = vec4<f32>(pow(y, vec3<f32>(1.0 / effect.params.z)), pixel.a);
            }
        } else if (effect.header.x == 23u) {
            // `NoiseGrade`: params.x is the amount as a fraction of the full
            // signed range, params.y the grain type and params.z the clipping
            // toggle. The grain only depends on the integer pixel position.
            let coords = vec2<u32>(floor(max(position, vec2<f32>(0.0)) + vec2<f32>(0.5)));
            var grain: vec3<f32>;
            if (effect.params.y < 0.5) {
                grain = vec3<f32>(
                    noise_signed_grain(coords.x, coords.y, NOISE_SALT_RED),
                    noise_signed_grain(coords.x, coords.y, NOISE_SALT_GREEN),
                    noise_signed_grain(coords.x, coords.y, NOISE_SALT_BLUE)
                );
            } else {
                let delta = noise_signed_grain(coords.x, coords.y, NOISE_SALT_LUMINANCE);
                grain = vec3<f32>(delta);
            }
            var noisy = pixel.rgb + grain * effect.params.x;
            if (effect.params.z > 0.5) {
                noisy = clamp(noisy, vec3<f32>(0.0), vec3<f32>(1.0));
            }
            pixel = vec4<f32>(noisy, pixel.a);        } else if (effect.header.x == 16u) {
            // `ShiftChannelsGrade`: header.y packs the four 4-bit source tags
            // (red, green, blue, alpha) and params.xyz carries the working-space
            // CIE Y coefficients.
            let coefficients = effect.params.xyz;
            let packed = effect.header.y;
            let red = shift_channels_source(pixel.rgb, pixel.a, packed & 15u, coefficients);
            let green =
                shift_channels_source(pixel.rgb, pixel.a, (packed >> 4u) & 15u, coefficients);
            let blue =
                shift_channels_source(pixel.rgb, pixel.a, (packed >> 8u) & 15u, coefficients);
            let alpha =
                shift_channels_source(pixel.rgb, pixel.a, (packed >> 12u) & 15u, coefficients);
            pixel = vec4<f32>(red, green, blue, alpha);
        } else if (effect.header.x == 31u) {
            // `TestSignalsGrade`: params is [pattern, intensity, labels,
            // safety], extra0 is [width, height, 0, 0] and colour / extra1 are
            // unused. The generator reads no source pixel, so alpha is 1.
            let frame_width = u32(max(effect.extra0.x, 0.0));
            let frame_height = u32(max(effect.extra0.y, 0.0));
            if (frame_width >= 1u && frame_height >= 1u) {
                let column = u32(max(position.x, 0.0));
                let row = u32(max(position.y, 0.0));
                var rgb = test_signals_pattern(
                    u32(effect.params.x),
                    column,
                    row,
                    frame_width,
                    frame_height,
                ) * effect.params.y;
                // The marks and the safe frames are measurement overlays: they
                // stay full white whatever the intensity is.
                if (effect.params.z > 0.5
                    && test_signals_mark(column, row, frame_width, frame_height)) {
                    rgb = vec3<f32>(1.0);
                }
                if (effect.params.w > 0.5
                    && test_signals_safe_frame(column, row, frame_width, frame_height)) {
                    rgb = vec3<f32>(1.0);
                }
                pixel = vec4<f32>(rgb, 1.0);
            }
        } else if (effect.header.x == 32u) {
            // `ColorBalanceGrade`: params is [shadow r, shadow g, shadow b,
            // midtone r], colour is [midtone g, midtone b, highlight r,
            // highlight g] and extra0 is [highlight b, preserve, 0, 0]. The
            // region weights come from the source Rec.709 luma and are shared
            // by all three channels, so the three transfers cannot drift
            // apart. The luminosity rescale is deliberately not clamped again:
            // keeping the source luma has priority over the unit range.
            let source_luma = dot(pixel.rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
            let shadows = clamp(1.0 - 2.0 * source_luma, 0.0, 1.0);
            let highlights = clamp(2.0 * source_luma - 1.0, 0.0, 1.0);
            let midtones = 1.0 - shadows - highlights;
            let amounts = (
                vec3<f32>(effect.params.x, effect.params.y, effect.params.z) * shadows
                + vec3<f32>(effect.params.w, effect.color.x, effect.color.y) * midtones
                + vec3<f32>(effect.color.z, effect.color.w, effect.extra0.x) * highlights
            ) / 100.0 * 0.5;
            var balanced = clamp(pixel.rgb + amounts, vec3<f32>(0.0), vec3<f32>(1.0));
            if (effect.extra0.y > 0.5) {
                let balanced_luma = dot(balanced, vec3<f32>(0.2126, 0.7152, 0.0722));
                if (balanced_luma > 0.000001) {
                    balanced = balanced * (source_luma / balanced_luma);
                }
            }
            pixel = vec4<f32>(balanced, pixel.a);
        } else if (effect.header.x == 33u) {
            // `SpillSuppressorGrade`: params is [suppression, tolerance,
            // desaturation, spill range] and colour is [key r, key g, key b,
            // colour correction], each over 100 except the key. extra0 is
            // [luminance correction, method, dominant channel, 0]; the host
            // already resolved the key's dominant channel (red before green
            // before blue on ties), so the shader never re-derives it. The
            // order is fixed: despill, then desaturate, then luminance
            // correction, and the 仅颜色 method stops after the despill.
            let source_luma = dot(pixel.rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
            let dominant = i32(effect.extra0.z);
            let key_max = select(
                select(effect.color.z, effect.color.y, dominant == 1),
                effect.color.x,
                dominant == 0,
            );
            // The two non-dominant channels reduce to their larger member,
            // selected without dynamic vector indexing.
            let peer = select(
                select(
                    max(pixel.r, pixel.g),
                    max(pixel.r, pixel.b),
                    dominant == 1,
                ),
                max(pixel.g, pixel.b),
                dominant == 0,
            );
            let dominant_value = select(
                select(pixel.b, pixel.g, dominant == 1),
                pixel.r,
                dominant == 0,
            );
            let spill = clamp(
                (dominant_value - peer) / max(dominant_value, 0.0001),
                0.0,
                1.0,
            );
            let pixel_max = max(max(pixel.r, pixel.g), pixel.b);
            let pixel_chroma = pixel.rgb / max(pixel_max, 0.0001);
            let key_chroma = vec3<f32>(effect.color.x, effect.color.y, effect.color.z)
                / max(key_max, 0.0001);
            let distance = length(pixel_chroma - key_chroma) * 0.5773503;
            let softness = max(effect.params.w * 0.5, 0.0001);
            let edge = clamp((distance - effect.params.y) / softness, 0.0, 1.0);
            let gate = 1.0 - edge * edge * (3.0 - 2.0 * edge);
            let weight = clamp(spill * gate, 0.0, 1.0) * effect.params.x;
            var corrected = vec3<f32>(
                select(
                    pixel.r,
                    pixel.r + (peer - pixel.r) * weight * effect.color.w,
                    dominant == 0,
                ),
                select(
                    pixel.g,
                    pixel.g + (peer - pixel.g) * weight * effect.color.w,
                    dominant == 1,
                ),
                select(
                    pixel.b,
                    pixel.b + (peer - pixel.b) * weight * effect.color.w,
                    dominant == 2,
                ),
            );
            if (effect.extra0.y < 0.5) {
                let grey = dot(corrected, vec3<f32>(0.2126, 0.7152, 0.0722));
                corrected += (vec3<f32>(grey) - corrected) * weight * effect.params.z;
                let corrected_luma = dot(corrected, vec3<f32>(0.2126, 0.7152, 0.0722));
                if (corrected_luma > 0.000001) {
                    corrected *= 1.0
                        + (source_luma / corrected_luma - 1.0) * effect.extra0.x;
                }
            }
            pixel = vec4<f32>(clamp(corrected, vec3<f32>(0.0), vec3<f32>(1.0)), pixel.a);
        } else if (effect.header.x == 35u) {
            // `FourColorGradientGrade`: params is [p1.x, p1.y, p2.x, p2.y],
            // colour is [c1.rgb, blend], extra0 is [p3.x, p3.y, p4.x, p4.y],
            // extra1 is [c2.rgb, dither], extra2 is [c3.rgb, opacity] and
            // extra3 is [c4.rgb, mode index]. The generator reads no source
            // pixel. The four inverse-distance weights carry a soft radius
            // lambda, so the sum is a partition of unity and never divides by
            // zero, even when a point coincides with the sampled centre.
            let centre = floor(max(position, vec2<f32>(0.0))) + vec2<f32>(0.5);
            let points = array<vec2<f32>, 4>(
                effect.params.xy,
                effect.params.zw,
                effect.extra0.xy,
                effect.extra0.zw,
            );
            let colors = array<vec3<f32>, 4>(
                effect.color.xyz,
                effect.extra1.xyz,
                effect.extra2.xyz,
                effect.extra3.xyz,
            );
            let lambda_squared = effect.color.w * effect.color.w;
            let lambda4 = lambda_squared * lambda_squared;
            // A vector cannot take a runtime index assignment, so the weights
            // live in an array and are folded afterwards in a fixed order.
            var weights = array<f32, 4>(0.0, 0.0, 0.0, 0.0);
            for (var corner = 0u; corner < 4u; corner = corner + 1u) {
                let offset = centre - points[corner];
                let distance_squared = dot(offset, offset);
                let distance4 = distance_squared * distance_squared;
                weights[corner] = 1.0 / (distance4 + lambda4);
            }
            let total = weights[0] + weights[1] + weights[2] + weights[3];
            let w = vec4<f32>(weights[0], weights[1], weights[2], weights[3]) / total;
            var gradient =
                colors[0] * w.x + colors[1] * w.y + colors[2] * w.z + colors[3] * w.w;
            let dither = effect.extra1.w;
            if (dither > 0.0) {
                let column = u32(centre.x);
                let row = u32(centre.y);
                gradient = gradient
                    + vec3<f32>(four_color_gradient_noise(column, row)) * (dither / 255.0);
            }
            let gradient_saturated = clamp(gradient, vec3<f32>(0.0), vec3<f32>(1.0));
            let opacity = clamp(effect.extra2.w, 0.0, 1.0);
            pixel = blend_straight_alpha(
                pixel,
                vec4<f32>(gradient_saturated, opacity),
                1.0,
                u32(max(effect.extra3.w, 0.0) + 0.5),
                index,
            );
        } else if (effect.header.x == 36u) {
            // `CheckerboardGrade`: params is [anchor.x, anchor.y, corner.x,
            // corner.y], colour is [rgb, opacity] and extra0 is [width, height,
            // feather width, feather height]. header.y selects the cell size:
            // 0 uses the corner delta, 1 uses the width on both axes and 2 uses
            // the width and height sliders. The generator reads no source pixel:
            // the parity of the integer cell decides the phase.
            let centre = floor(max(position, vec2<f32>(0.0))) + vec2<f32>(0.5);
            var cell = vec2<f32>(effect.extra0.x, effect.extra0.x);
            if (effect.header.y == 0u) {
                cell = abs(effect.params.zw - effect.params.xy);
            } else if (effect.header.y == 2u) {
                cell = effect.extra0.xy;
            }
            var coverage = 0.0;
            if (cell.x > 0.001 && cell.y > 0.001) {
                let offset = (centre - effect.params.xy) / cell;
                let cell_index = floor(offset);
                let parity = cell_index - 2.0 * floor(cell_index * 0.5);
                let within = offset - cell_index;
                let distance = min(within, vec2<f32>(1.0, 1.0) - within) * cell;
                var ramp = vec2<f32>(1.0, 1.0);
                if (effect.extra0.z > 0.0) {
                    ramp.x = clamp(distance.x / (effect.extra0.z * 0.5), 0.0, 1.0);
                }
                if (effect.extra0.w > 0.0) {
                    ramp.y = clamp(distance.y / (effect.extra0.w * 0.5), 0.0, 1.0);
                }
                let axis = vec2<f32>(0.5, 0.5) + (parity - vec2<f32>(0.5, 0.5)) * ramp;
                coverage = axis.x * axis.y + (1.0 - axis.x) * (1.0 - axis.y);
            }
            let alpha = clamp(coverage * effect.color.w, 0.0, 1.0);
            pixel = blend_straight_alpha(
                pixel,
                vec4<f32>(effect.color.xyz, alpha),
                1.0,
                effect.header.z,
                index,
            );
        } else if (effect.header.x == 37u) {
            // `GridGrade`: params is [anchor.x, anchor.y, corner.x, corner.y],
            // colour is [rgb, opacity], extra0 is [width, height, border, 0] and
            // extra1 is [feather width, feather height, 0, 0]. header.y selects
            // the cell size: 0 uses the corner delta, 1 uses the width on both
            // axes and 2 uses the width and height sliders. header.w inverts the
            // coverage. The generator reads no source pixel: the distance from
            // the pixel centre to the nearest cell boundary decides the line.
            let centre = floor(max(position, vec2<f32>(0.0))) + vec2<f32>(0.5);
            var cell = vec2<f32>(effect.extra0.x, effect.extra0.x);
            if (effect.header.y == 0u) {
                cell = abs(effect.params.zw - effect.params.xy);
            } else if (effect.header.y == 2u) {
                cell = effect.extra0.xy;
            }
            var base = 0.0;
            // `0.001` mirrors `GRID_DEGENERATE_CELL` on the CPU side, and the
            // border test keeps a zero-width grid from painting a line: with
            // `half_border == 0` an exact-boundary pixel would otherwise match
            // `distance <= 0`, and a feathered ramp would paint a half line.
            if (cell.x > 0.001 && cell.y > 0.001 && effect.extra0.z > 0.0) {
                let offset = (centre - effect.params.xy) / cell;
                let within = offset - floor(offset);
                let distance = min(within, vec2<f32>(1.0, 1.0) - within) * cell;
                let half_border = effect.extra0.z * 0.5;
                var axis = vec2<f32>(
                    select(0.0, 1.0, distance.x <= half_border),
                    select(0.0, 1.0, distance.y <= half_border),
                );
                if (effect.extra1.x > 0.0) {
                    axis.x = clamp(
                        (half_border + effect.extra1.x * 0.5 - distance.x) / effect.extra1.x,
                        0.0,
                        1.0,
                    );
                }
                if (effect.extra1.y > 0.0) {
                    axis.y = clamp(
                        (half_border + effect.extra1.y * 0.5 - distance.y) / effect.extra1.y,
                        0.0,
                        1.0,
                    );
                }
                base = max(axis.x, axis.y);
            }
            var coverage = base;
            if (effect.header.w != 0u) {
                coverage = 1.0 - base;
            }
            let alpha = coverage * clamp(effect.color.w, 0.0, 1.0);
            pixel = blend_straight_alpha(
                pixel,
                vec4<f32>(effect.color.xyz, alpha),
                1.0,
                effect.header.z,
                index,
            );
        } else if (effect.header.x == 38u) {
            // `CircleEllipseGrade`: params is [centre.x, centre.y, radius, edge],
            // colour is [rgb, opacity] and extra0 is [feather outer, feather
            // inner, 0, 0]. header.y selects the blend mode and header.w inverts
            // the coverage. The generator reads no source pixel: the signed
            // distance from the pixel centre decides both ramps, and the
            // geometric radius sits at exactly half coverage.
            let centre = floor(max(position, vec2<f32>(0.0))) + vec2<f32>(0.5);
            let offset = centre - effect.params.xy;
            let distance = sqrt(offset.x * offset.x + offset.y * offset.y);
            let radius = abs(effect.params.z);
            let half_edge = max(effect.params.w, 0.0) * 0.5;
            let inside_width = max(effect.extra0.y, half_edge);
            let outside_width = max(effect.extra0.x, half_edge);
            let signed_distance = distance - radius;
            var coverage = 0.0;
            if (signed_distance <= 0.0) {
                coverage = 0.5 + 0.5 * clamp(-signed_distance / inside_width, 0.0, 1.0);
            } else {
                coverage = 0.5 * (1.0 - clamp(signed_distance / outside_width, 0.0, 1.0));
            }
            if (effect.header.w != 0u) {
                coverage = 1.0 - coverage;
            }
            let alpha = coverage * clamp(effect.color.w, 0.0, 1.0);
            pixel = blend_straight_alpha(
                pixel,
                vec4<f32>(effect.color.xyz, alpha),
                1.0,
                effect.header.y,
                index,
            );
        } else if (effect.header.x == 69u) {
            pixel = vec4<f32>(hsl_adjust(pixel.rgb, effect.params), pixel.a);
        } else if (effect.header.x == 68u) {
            let rect = effect.params * uniforms.geometry.zwzw;
            let center = floor(position) + vec2(0.5);
            if (any(center < rect.xy) || any(center >= rect.zw)) {
                pixel = vec4(0.0);
            } else if (effect.color.x > 0.0) {
                let local = center - rect.xy;
                let margins = min(local, rect.zw - rect.xy - local);
                pixel.a *= smoothstep(0.0, effect.color.x, min(margins.x, margins.y));
            }
        } else if (effect.header.x == 67u) {
            pixel = controlled_vignette_apply(pixel, position, effect);
        } else if (effect.header.x == 66u) {
            pixel = color_compressor_apply(pixel, effect);
        } else if (effect.header.x == 65u) {
            pixel = gamut_mapping_apply(pixel, effect);
        } else if (effect.header.x == 64u) {
            // `CircleEllipseV2Grade`: params is [centre.x, centre.y, radius,
            // radius_y], colour is [rgb, opacity] and extra0 is [context_slider,
            // feather_outer, feather_inner, 0]. header.y selects the blend mode,
            // header.z the five-mode Edge menu and header.w inverts the coverage.
            // This mirrors the CPU kernel in circle_ellipse_v2.rs: q is the
            // normalized radial coordinate, q_out/q_in are the two homothetic
            // levels selected by the mode, and `p * (q - q_level)` is the signed
            // distance along the centre ray. Circle (a == b) uses the v1
            // arithmetic so a default v2 node is bit-identical to a legacy
            // default circle.
            let centre = floor(max(position, vec2<f32>(0.0))) + vec2<f32>(0.5);
            let dx = centre.x - effect.params.x;
            let dy = centre.y - effect.params.y;
            let rho = sqrt(dx * dx + dy * dy);
            let a = abs(effect.params.z);
            let b = abs(effect.params.w);
            let c = effect.extra0.x;
            let mode = effect.header.z;
            let both_zero = a == 0.0 && b == 0.0;
            let one_zero = a != b && (a == 0.0 || b == 0.0);
            var empty = false;
            var q_out = 1.0;
            var q_in = 0.0;
            if (mode == 0u) {
                empty = one_zero;
            } else if (mode == 1u) {
                empty = both_zero || one_zero || c >= a;
                if (!empty && c > 0.0) { q_in = c / a; }
            } else if (mode == 2u) {
                empty = both_zero || one_zero || c <= 0.0;
                if (!empty) {
                    q_out = 1.0 + c / (2.0 * a);
                    q_in = max(1.0 - c / (2.0 * a), 0.0);
                }
            } else {
                empty = both_zero || one_zero || c <= 0.0;
                if (!empty) {
                    q_out = 1.0 + c / 200.0;
                    q_in = max(1.0 - c / 200.0, 0.0);
                }
            }
            var feather_outer = effect.extra0.y;
            var feather_inner = effect.extra0.z;
            if (mode == 4u) {
                feather_outer = feather_outer * a / 100.0;
                feather_inner = feather_inner * a / 100.0;
            }
            let inside_width = max(feather_inner, 0.5);
            let outside_width = max(feather_outer, 0.5);
            var coverage = 0.0;
            if (!empty) {
                var signed_distance = 0.0;
                if (a == b) {
                    let r_out = q_out * a;
                    let r_in = q_in * a;
                    if (rho > 0.0) {
                        let s_out = rho - r_out;
                        if (q_in > 0.0) {
                            signed_distance = max(s_out, -(rho - r_in));
                        } else {
                            signed_distance = s_out;
                        }
                    } else if (q_in > 0.0) {
                        signed_distance = q_in * a;
                    } else {
                        signed_distance = -q_out * a;
                    }
                } else {
                    let qx = dx / a;
                    let qy = dy / b;
                    let q = sqrt(qx * qx + qy * qy);
                    if (rho > 0.0) {
                        let p = rho / q;
                        let s_out = p * (q - q_out);
                        if (q_in > 0.0) {
                            signed_distance = max(s_out, -p * (q - q_in));
                        } else {
                            signed_distance = s_out;
                        }
                    } else {
                        let m = min(a, b);
                        if (q_in > 0.0) {
                            signed_distance = q_in * m;
                        } else {
                            signed_distance = -q_out * m;
                        }
                    }
                }
                if (signed_distance <= 0.0) {
                    coverage = 0.5 + 0.5 * clamp(-signed_distance / inside_width, 0.0, 1.0);
                } else {
                    coverage = 0.5 * (1.0 - clamp(signed_distance / outside_width, 0.0, 1.0));
                }
            }
            if (effect.header.w != 0u) {
                coverage = 1.0 - coverage;
            }
            let alpha = coverage * clamp(effect.color.w, 0.0, 1.0);
            pixel = blend_straight_alpha(
                pixel,
                vec4<f32>(effect.color.xyz, alpha),
                1.0,
                effect.header.y,
                index,
            );
        } else if (effect.header.x == 39u) {
            // `FillGrade`: params is [feather_x, feather_y, 0, 0], colour is
            // [rgb, opacity], and the extras are zero. header.y is free (the fill
            // has no blend-mode parameter and always composites Normal) and
            // header.w inverts the coverage. The generator reads no source pixel:
            // the inset from the frame border, measured from the pixel centre,
            // decides both axis ramps and their product is the coverage.
            let centre = floor(max(position, vec2<f32>(0.0))) + vec2<f32>(0.5);
            let extent = max(uniforms.geometry.zw, vec2<f32>(1.0));
            let inset = min(centre, extent - centre);
            let feather = vec2<f32>(effect.params.x, effect.params.y);
            // A zero feather is the constant branch, not a degenerate division:
            // it asks for full coverage on that axis.
            let axis_x = select(
                clamp(inset.x / max(feather.x, 1.0e-6), 0.0, 1.0),
                1.0,
                feather.x <= 0.0,
            );
            let axis_y = select(
                clamp(inset.y / max(feather.y, 1.0e-6), 0.0, 1.0),
                1.0,
                feather.y <= 0.0,
            );
            var coverage = axis_x * axis_y;
            if (effect.header.w != 0u) {
                coverage = 1.0 - coverage;
            }
            let alpha = clamp(coverage * clamp(effect.color.w, 0.0, 1.0), 0.0, 1.0);
            pixel = blend_straight_alpha(
                pixel,
                vec4<f32>(effect.color.xyz, alpha),
                1.0,
                0u,
                index,
            );
        } else if (effect.header.x == 41u) {
            // `CellPatternGrade`: params is [size, offset.x, offset.y, disperse],
            // colour is [cells_h, cells_v, evolution, contrast], extra0 is
            // [seed, cycle_revolutions, 0, 0]. header.y is the cell type,
            // header.z the overflow mode and header.w the invert/tiling/cycle
            // flags. The generator replaces the pixel outright at full coverage.
            let centre = floor(max(position, vec2<f32>(0.0))) + vec2<f32>(0.5);
            let value = cell_pattern_value(effect, centre);
            pixel = vec4<f32>(value, value, value, 1.0);
        } else if (effect.header.x == 42u) {
            // `FractalGrade`: params is [mb_x, mb_y, mb_magnification,
            // julia_x], colour is [julia_y, julia_magnification, post_x,
            // post_y], extra0 is [overlay, transparency, palette, hue],
            // extra1 is [cycle_steps, cycle_offset, edge_highlight,
            // oversample_method] and extra2 is [sample_side, view_scale, 0, 0].
            // header.y is the set choice, header.z the equation and header.w
            // the resolved iteration budget. The generator replaces the pixel
            // outright, matching the CPU kernel's coverage.
            let origin = floor(max(position, vec2<f32>(0.0)));
            pixel = fractal_value(effect, origin);
        } else if (effect.header.x == 43u) {
            // `RemoveColorMattingGrade`: params is [background r, background g,
            // background b, 0] and header.y is the clip switch. The background
            // is straight (unpremultiplied), so the unmix term (1 - a) / a is
            // computed first and subtracted from the colour; the clip is one
            // final clamp of the three colour channels, never a mid-way clamp.
            // The form matches the CPU kernel exactly (C - B * (1 - a) / a), and
            // a pixel without coverage is returned untouched.
            if (pixel.a > 0.0) {
                let rgb = pixel.rgb - effect.params.xyz * ((1.0 - pixel.a) / pixel.a);
                if (effect.header.y > 0u) {
                    pixel = vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), pixel.a);
                } else {
                    pixel = vec4<f32>(rgb, pixel.a);
                }
            }
        } else if (effect.header.x == 44u) {
            // `PhotoFilterGrade`: params is [gain r, gain g, gain b, density]
            // and colour is [gel r, gel g, gel b, 0]. header.y is the
            // preserve-luminosity switch. The tint is the per-channel gain
            // (1 - d + d * F), never a lerp towards F, so full density
            // reproduces the gel exactly. With the switch on the result is
            // rescaled to the source Rec.709 luma; the 1e-6 guard mirrors the
            // CPU kernel on both sides. A pixel without coverage is untouched.
            if (pixel.a > 0.0) {
                let filtered = pixel.rgb * effect.params.xyz;
                if (effect.header.y == 1u) {
                    let source_luma = dot(pixel.rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
                    let filtered_luma = dot(filtered, vec3<f32>(0.2126, 0.7152, 0.0722));
                    if (source_luma > 0.000001 && filtered_luma > 0.000001) {
                        pixel = vec4<f32>(filtered * (source_luma / filtered_luma), pixel.a);
                    } else {
                        pixel = vec4<f32>(filtered, pixel.a);
                    }
                } else {
                    pixel = vec4<f32>(filtered, pixel.a);
                }
            }
        } else if (effect.header.x == 45u) {
            // `JpegDamageGrade`: header = [45, component, block_x, block_y];
            // params = [luma step, chroma step, attenuation strength (1 - frequency), edge amplitude];
            // color = [mosaic amplitude, 0, 0, 0]. The grid is addressed from the
            // absolute sample position, so splitting a layer into tiles cannot move
            // the block boundaries. Every term is a multiply-add; neither side uses
            // pow/exp/log.
            if (pixel.a > 0.0) {
                let block = effect.header.zw;
                let sample = vec2<u32>(floor(max(position, vec2<f32>(0.0))));
                let cell = sample / block;
                let local = sample - cell * block;

                let luma = 0.2126 * pixel.r + 0.7152 * pixel.g + 0.0722 * pixel.b;
                let cb = pixel.b - luma;
                let cr = pixel.r - luma;

                var y_quantized = luma;
                var cb_quantized = cb;
                var cr_quantized = cr;
                if (effect.params.x > 0.0) {
                    y_quantized = jpeg_damage_quantize(luma, effect.params.x);
                    cb_quantized = jpeg_damage_quantize(cb, effect.params.y);
                    cr_quantized = jpeg_damage_quantize(cr, effect.params.y);
                }

                let phase_x = select(0u, 1u, local.x * 2u >= block.x);
                let phase_y = select(0u, 1u, local.y * 2u >= block.y);
                let attenuation = 1.0 - effect.params.z * (0.5 + 0.5 * f32(phase_x ^ phase_y));

                var y_out = y_quantized;
                var cb_out = cb_quantized;
                var cr_out = cr_quantized;
                if (effect.header.y != 1u) {
                    y_out = y_quantized + (luma - y_quantized) * attenuation;
                }
                if (effect.header.y != 0u) {
                    cb_out = cb_quantized * attenuation;
                    cr_out = cr_quantized * attenuation;
                }

                let red = y_out + cr_out;
                let blue = y_out + cb_out;
                let green = y_out - (0.2972595 * cr_out + 0.1009519 * cb_out);

                var edge = 0.0;
                var ring = 0.0;
                if (local.x == 0u || local.y == 0u) { edge = 1.0; }
                if ((local.x == 1u && block.x > 1u) || (local.y == 1u && block.y > 1u)) {
                    ring = 1.0;
                }
                let gain = (1.0 - effect.params.w * edge) + (0.5 * effect.params.w * ring);
                let mosaic = jpeg_damage_mosaic(cell.x, cell.y) * effect.color.x;
                pixel = vec4<f32>(
                    vec3<f32>(red, green, blue) * gain + vec3<f32>(mosaic),
                    pixel.a,
                );
            }
        } else if (effect.header.x == 46u) {
            // `PaletteMapGrade`: header = [46, phase source | add source << 8 |
            // add mode << 16 | match mode << 24, modify | mask mode << 8 |
            // palette << 16 | flags << 24, 0]; params = [repetitions, phase
            // shift (turns), add phase, blend]; colour = [match r, match g,
            // match b, last stop hue]; extra0 = [softness, tolerance, last
            // stop saturation, last stop value]. The other four stops live in
            // extra1..extra3. The chain mirrors the CPU kernel: phase, add,
            // wrap, palette, selection, modification, composite, blend.
            let flags = effect.header.z >> 24u;
            let palette_code = (effect.header.z >> 16u) & 0xFFu;
            let change_empty = (flags & 4u) != 0u;
            if (effect.params.x != 0.0 && palette_code != 34u && (pixel.a > 0.0 || change_empty)) {
                let source = pixel;
                let p1 = palette_map_phase(source, effect.header.y & 0xFFu);
                let add_source = (effect.header.y >> 8u) & 0xFFu;
                var phase = p1;
                if (add_source != 9u) {
                    let p2 = max(effect.params.z, 0.0) * palette_map_phase(source, add_source);
                    phase = palette_map_add(p1, p2, (effect.header.y >> 16u) & 0xFFu);
                }
                var t = fract(phase * effect.params.x + effect.params.y);
                if ((flags & 8u) == 0u) {
                    t = floor(t * 256.0) / 256.0;
                }
                let palette = palette_map_palette(effect, t);
                var selection = palette_map_match(effect, source);
                if ((flags & 16u) != 0u) {
                    selection = selection * palette_map_matte(effect, source);
                }
                selection = clamp(selection, 0.0, 1.0);
                let destination = palette_map_modify(source, palette, effect.header.z & 0xFFu);
                let destination_alpha = select(source.a, palette.a, (flags & 2u) != 0u);
                var rgb = destination;
                var alpha = source.a * selection;
                if ((flags & 1u) != 0u) {
                    rgb = vec3<f32>(
                        palette_map_mix(source.r, destination.x, selection),
                        palette_map_mix(source.g, destination.y, selection),
                        palette_map_mix(source.b, destination.z, selection),
                    );
                    alpha = palette_map_mix(source.a, destination_alpha, selection);
                }
                let blend = effect.params.w;
                pixel = vec4<f32>(
                    palette_map_mix(rgb.x, source.r, blend),
                    palette_map_mix(rgb.y, source.g, blend),
                    palette_map_mix(rgb.z, source.b, blend),
                    palette_map_mix(alpha, source.a, blend),
                );
            }
        } else if (effect.header.x == 34u) {
            // `ChangeToColorGrade`: params is [hue amount, lightness amount,
            // saturation amount, softness], colour is [to r, to g, to b, 0], and
            // extra0 is [from r, from g, from b, 0]; extra1.x is the correction
            // matte view. header.y is the change bitfield (bit0 hue, bit1
            // lightness, bit2 saturation) and header.z selects the absolute
            // change-by. The order is fixed: match against the chroma-normalised
            // source, shift the selected HSV components, then mix the matte view.
            if (pixel.a > 0.0) {
                let w = change_to_color_weight(pixel.rgb, effect);
                // A zero weight still shows the matte: the viewer asked to see
                // the correction, and the correction of an unmatched sample is
                // black.
                if (w > 0.0 || effect.extra1.x > 0.0) {
                    let h0 = change_to_color_hue(pixel.rgb);
                    let s0 = change_to_color_saturation(pixel.rgb);
                    let v0 = change_to_color_lightness(pixel.rgb);
                    let kh = change_to_color_hue(effect.extra0.xyz);
                    let ks = change_to_color_saturation(effect.extra0.xyz);
                    let kv = change_to_color_lightness(effect.extra0.xyz);
                    let th = change_to_color_hue(effect.color.xyz);
                    let ts = change_to_color_saturation(effect.color.xyz);
                    let tv = change_to_color_lightness(effect.color.xyz);
                    let absolute = effect.header.z != 0u;
                    let dh = select(
                        change_to_color_wrap(th - kh),
                        change_to_color_wrap(th - h0),
                        absolute,
                    );
                    let ds = select(ts - ks, ts - s0, absolute);
                    let dv = select(tv - kv, tv - v0, absolute);
                    // channel_scale is ordered like params.xyz: hue, then
                    // lightness, then saturation; the bitfield is expanded with
                    // select because the shader has no dynamic vector indexing.
                    // (`enable` is a WGSL directive keyword, so it cannot name a
                    // value here.)
                    let channel_scale = vec3<f32>(
                        select(0.0, 1.0, (effect.header.y & 1u) != 0u),
                        select(0.0, 1.0, (effect.header.y & 2u) != 0u),
                        select(0.0, 1.0, (effect.header.y & 4u) != 0u),
                    );
                    let a = w * effect.params.xyz * channel_scale;
                    let h1 = change_to_color_fract(h0 + a.x * dh);
                    let s1 = s0 + a.z * ds;
                    let v1 = v0 + a.y * dv;
                    let shifted = change_to_color_hsv_to_rgb(h1, s1, v1);
                    let mixed = mix(shifted, vec3<f32>(w), effect.extra1.x);
                    pixel = vec4<f32>(clamp(mixed, vec3<f32>(0.0), vec3<f32>(1.0)), pixel.a);
                }
            }
        } else if (effect.header.x == 47u) {
            pixel = channel_combiner_apply(
                pixel, pixel, effect.header.y, effect.header.z, effect.params,
            );
        } else if (effect.header.x == 48u) {
            pixel = scanlines_apply(pixel, position, effect);
        } else if (effect.header.x == 49u) {
            pixel = light_leak_apply(pixel, position, effect);
        } else if (effect.header.x == 50u) {
            pixel = color_difference_key_apply(pixel, effect);
        } else if (effect.header.x == 51u) {
            pixel = cineon_converter_apply(pixel, effect);
        } else if (effect.header.x == 52u) {
            pixel = chromatic_adaptation_apply(pixel, effect);
        } else if (effect.header.x == 53u) {
            pixel = star_burst_apply(pixel, position, effect);
        } else if (effect.header.x == 54u) {
            pixel = color_space_transform_apply(pixel, effect);
        } else if (effect.header.x == 55u) {
            pixel = aces_transform_apply(pixel, effect);
        } else if (effect.header.x == 56u) {
            pixel = light_sweep_apply(pixel, position, effect);
        } else if (effect.header.x == 57u) {
            pixel = strobe_apply(pixel, effect);
        } else if (effect.header.x == 58u) {
            pixel = beam_apply(pixel, position, effect);
        } else if (effect.header.x == 59u) {
            pixel = shape_apply(pixel, position, effect);
        } else if (effect.header.x == 60u) {
            pixel = solid_composite_apply(pixel, effect);
        } else if (effect.header.x == 61u) {
            let selected = calculations_extract(pixel, u32(effect.params.x), effect.extra0.y != 0.0);
            pixel = calculations_restore_alpha(selected, pixel, u32(effect.extra0.w));
        } else if (effect.header.x == 62u) {
            pixel = set_channels_apply(pixel, pixel, u32(effect.params.x), effect.extra0.xyz);
        } else if (effect.header.x == 63u) {
            pixel = exposure_grade_apply(pixel, effect);
        }
    }
    return pixel;
}

fn solid_composite_apply(source: vec4<f32>, effect: EffectUniform) -> vec4<f32> {
    let solid = effect.color;
    let source_alpha = clamp(source.a * effect.params.x, 0.0, 1.0);
    if (solid.a <= 0.0) { return vec4<f32>(source.rgb, source_alpha); }
    if (source_alpha <= 0.0) { return solid; }

    var overlap_color: vec3<f32>;
    if (effect.header.y == 17u) {
        overlap_color = solid.rgb + source.rgb;
    } else {
        overlap_color = blend_rgb(effect.header.y, solid.rgb, source.rgb);
    }
    let source_only = source_alpha * (1.0 - solid.a);
    let solid_only = solid.a * (1.0 - source_alpha);
    let overlap = source_alpha * solid.a;
    let alpha = source_alpha + solid_only;
    let rgb = source.rgb * (source_only / alpha)
        + solid.rgb * (solid_only / alpha)
        + overlap_color * (overlap / alpha);
    return vec4<f32>(rgb, alpha);
}
