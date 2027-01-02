// Rows match ColorGradeControls. All controls are frozen once for the frame.
struct Grade {
    luminance_tone: vec4f,
    white_exposure: vec4f,
    primary_saturation: vec4f,
    contrast_shadows_highlights_blacks: vec4f,
    whites_hdr_pivot: vec4f,
    look_exposure: vec4f,
    look_tone: vec4f,
    look_balance_mix: vec4f,
    creative: vec4f,
    balance_denoise: vec4f,
    seed_color: vec4f,
    add_color: vec4f,
    remove_color: vec4f,
    mask_controls: vec4f,
    correction_contrast: vec4f,
    sharpen_saturation_gain_midpoint: vec4f,
    vignette: vec4f,
    phases: vec4f,
}
@group(0) @binding(0) var original: texture_2d<f32>;
@group(0) @binding(1) var intermediate: texture_2d<f32>;
@group(0) @binding(2) var matte: texture_2d<f32>;
@group(0) @binding(3) var<uniform> grade: Grade;

fn finite3(v: vec3f) -> bool {
    return all((bitcast<vec3u>(v) & vec3u(0x7f800000u)) != vec3u(0x7f800000u));
}

fn eligible(p: vec4f) -> bool {
    return p.a > 0. && finite3(p.rgb) && (bitcast<u32>(p.a) & 0x7f800000u) != 0x7f800000u;
}

fn stop_color() -> vec3f {
    return vec3f(bitcast<f32>(0x7fc00000u));
}

// The order matters at mask and hard-vignette thresholds.
fn rgb32(x: vec3f) -> vec3f {
    return vec3f(round32(x.r), round32(x.g), round32(x.b));
}

fn quotient(a: f32, b: f32) -> f32 {
    return div_pair(Pair(a, 0.), Pair(b, 0.)).x;
}

fn mean_rgb(v: vec3f, n: f32) -> vec3f {
    return vec3f(quotient(v.r, n), quotient(v.g, n), quotient(v.b, n));
}

fn level(rgb: vec3f) -> f32 {
    let terms = rgb32(rgb * grade.luminance_tone.xyz);
    return round32(round32(terms.r + terms.g) + terms.b);
}

fn grade_ease(lo: f32, hi: f32, v: f32) -> f32 {
    if hi <= lo { return select(1., 0., v < lo); }
    let t = clamp(quotient(v - lo, hi - lo), 0., 1.);
    return round32(round32(t * t) * round32(3. - 2. * t));
}

fn basic_tone(x: vec3f) -> vec3f {
    let y = level(x);
    if !finite3(vec3f(y)) { return stop_color(); }
    if y <= 0. { return x; }
    let levels = grade.whites_hdr_pivot;
    var z = min(y, 1.);
    if levels.y > 0. {
        let scaled = round32(y * 100.);
        if !finite3(vec3f(scaled)) { return stop_color(); }
        z = quotient(scaled, levels.y);
    }
    let t = quotient(z, round32(z + levels.w));
    let weights = grade.contrast_shadows_highlights_blacks;
    let contrast = round32(weights.x * (2. * t - 1.));
    let shadows = round32(weights.y * (1. - grade_ease(0., 0.5, t)));
    let highlights = round32(weights.z * grade_ease(0.5, 1., t));
    let blacks = round32(weights.w * (1. - grade_ease(0., 0.25, t)));
    let whites = round32(levels.x * grade_ease(0.75, 1., t));
    var delta = round32(contrast + round32(round32(round32(shadows + highlights) + blacks) + whites));
    if levels.y > 0. {
        delta = round32(delta + round32(levels.z * grade_ease(1., 2., z)));
    }
    return rgb32(x * exp2_pair(Pair(delta, 0.)).x);
}

fn contrast_tone(x: vec3f, contrast: f32) -> vec3f {
    if contrast == 0. { return x; }
    let y = level(x);
    if !finite3(vec3f(y)) { return stop_color(); }
    if y <= 0. { return x; }
    let t = quotient(y, round32(y + grade.whites_hdr_pivot.w));
    let delta = round32(contrast * (2. * t - 1.));
    return rgb32(x * exp2_pair(Pair(delta, 0.)).x);
}

fn chroma_scale(rgb: vec3f, k: f32) -> vec3f {
    let y = level(rgb);
    return rgb32(y + rgb32((rgb - y) * k));
}

fn vibrance(rgb: vec3f, amount: f32, saturation: f32) -> vec3f {
    if amount == 0. && saturation == 1. { return rgb; }
    let hi = max(max(rgb.x, rgb.y), rgb.z);
    let lo = min(min(rgb.x, rgb.y), rgb.z);
    let denominator = max(hi, 0.000001);
    let gap = round32(hi - lo);
    var muted = 0.;
    if gap < denominator { muted = 1. - quotient(gap, denominator); }
    let boost = round32(1. + round32(amount * round32(muted * muted)));
    return chroma_scale(rgb, round32(boost * saturation));
}

fn fade(rgb: vec3f, amount: f32) -> vec3f {
    if amount == 0. { return rgb; }
    let slope = round32(1. - round32(0.40 * amount));
    let lift = rgb32(rgb32(rgb * slope) + round32(0.12 * amount));
    return chroma_scale(lift, round32(1. - 0.25 * amount));
}

fn before_sharpen(rgb: vec3f) -> vec3f {
    var x = rgb32(rgb * grade.white_exposure.xyz);
    x = rgb32(x * grade.primary_saturation.xyz);
    x = rgb32(x * grade.white_exposure.w);
    if !finite3(x) { return stop_color(); }
    if grade.luminance_tone.w != 0. { x = basic_tone(x); }
    if grade.primary_saturation.w != 1. { x = chroma_scale(x, grade.primary_saturation.w); }
    if !finite3(x) { return stop_color(); }
    let profile = grade.look_tone;
    if grade.look_balance_mix.w != 0. {
        var y = rgb32(rgb32(x * grade.look_exposure.xyz) * grade.look_exposure.w);
        y = contrast_tone(y, profile.x);
        y = fade(y, profile.y);
        y = vibrance(y, profile.z, profile.w);
        y = rgb32(y * grade.look_balance_mix.xyz);
        x = rgb32(x + rgb32(grade.look_balance_mix.w * (y - x)));
    }
    return fade(x, grade.creative.x);
}

fn after_sharpen(rgb: vec3f) -> vec3f {
    return rgb32(vibrance(rgb, grade.creative.z, grade.creative.w) * grade.balance_denoise.xyz);
}

fn correction(rgb: vec3f) -> vec3f {
    let x = rgb32(rgb * grade.correction_contrast.xyz);
    if !finite3(x) { return stop_color(); }
    return contrast_tone(x, grade.correction_contrast.w);
}

// Alpha in the intermediate is a status word: zero excludes the lane,
// positive denotes a valid result, negative a participating source fallback.
fn staged(rgb: vec3f, source: vec3f) -> vec4f {
    if !finite3(rgb) { return vec4f(source, -1.); }
    return vec4f(rgb, 1.);
}

fn sharpen(coord: vec2i, center: vec3f, local: bool, strength: f32) -> vec3f {
    let first = max(vec2i(0), coord - vec2i(1));
    let last = min(vec2i(textureDimensions(intermediate)) - vec2i(1), coord + vec2i(1));
    var total = vec3f(0.);
    var count = 0.;
    for (var y = first.y; y <= last.y; y++) {
        for (var x = first.x; x <= last.x; x++) {
            let at = vec2i(x,y);
            let sample = textureLoad(intermediate, at, 0);
            if sample.a == 0. { continue; }
            var value = sample.rgb;
            if local && sample.a > 0. {
                if all(at == coord) {
                    value = center;
                } else {
                    value = correction(value);
                    if !finite3(value) { value = textureLoad(original, at, 0).rgb; }
                }
            }
            total = rgb32(total + value);
            count += 1.;
        }
    }
    if !finite3(total) || count == 0. { return stop_color(); }
    return rgb32(center + rgb32(strength * (center - mean_rgb(total, count))));
}

fn creative_result(coord: vec2i, source: vec3f) -> vec3f {
    var x = source;
    if grade.phases.x != 0. {
        let earlier = textureLoad(intermediate, coord, 0);
        if earlier.a != 1. { return stop_color(); }
        x = sharpen(coord, earlier.rgb, false, grade.creative.y);
    } else {
        x = before_sharpen(source);
    }
    if !finite3(x) { return stop_color(); }
    return after_sharpen(x);
}

fn hsl(rgb: vec3f) -> vec3f {
    let v = clamp(rgb, vec3f(0.), vec3f(1.));
    let hi = max(v.x, max(v.y, v.z));
    let lo = min(v.x, min(v.y, v.z));
    let chroma = round32(hi - lo);
    let light = round32(0.5 * round32(hi + lo));
    if chroma <= 0. { return vec3f(0., 0., light); }
    var sextant: f32;
    if hi == v.x {
        sextant = quotient(v.y - v.z, chroma);
    } else if hi == v.y {
        sextant = round32(quotient(v.z - v.x, chroma) + 2.);
    } else {
        sextant = round32(quotient(v.x - v.y, chroma) + 4.);
    }
    var hue = quotient(sextant, 6.);
    if hue < 0. { hue += 1.; }
    if hue >= 1. && sextant > 0. { hue -= 1.; }
    let range = round32(1. - abs(2. * light - 1.));
    var saturation = 0.;
    if range > 0. { saturation = quotient(chroma, range); }
    return vec3f(hue, saturation, light);
}

fn similarity(color: vec3f, anchor: vec3f) -> f32 {
    let light = 1. - grade_ease(0.12, 0.30, abs(color.z - anchor.z));
    if anchor.y <= 0.0001 { return light; }
    if color.y <= 0.0001 { return 0.; }
    var distance = color.x - anchor.x;
    if distance < 0. { distance += 1.; }
    if distance > 0.5 { distance = 1. - distance; }
    let hue = 1. - grade_ease(0.04, 0.10, distance);
    let saturation = 1. - grade_ease(0.12, 0.30, abs(color.y - anchor.y));
    return round32(round32(hue * saturation) * light);
}

fn raw_key(rgb: vec3f) -> f32 {
    let chromatic = hsl(rgb);
    var key = 1.;
    if grade.seed_color.w > 0. || grade.add_color.w > 0. {
        key = 0.;
        if grade.seed_color.w > 0. { key = similarity(chromatic, grade.seed_color.xyz); }
        if grade.add_color.w > 0. { key = max(key, similarity(chromatic, grade.add_color.xyz)); }
    }
    if grade.remove_color.w > 0. {
        key *= 1. - similarity(chromatic, grade.remove_color.xyz);
    }
    return key;
}

fn vignette_gain(pos: vec2f) -> f32 {
    let size = vec2f(textureDimensions(original));
    let x = 2. * quotient(pos.x, size.x) - 1.;
    let y = 2. * quotient(pos.y, size.y) - 1.;
    let squared = round32(round32(x * x) + round32(y * y));
    var radius = sqrt(squared);
    if radius > 0. {
        let square = product(radius, radius);
        radius = round32(radius + round32(((squared - square.x) - square.y) / (2. * radius)));
    }
    let radial = quotient(radius, 1.4142135623730951);
    let rectangular = max(abs(x), abs(y));
    let q = grade.vignette.x;
    let distance = 0.5 * round32(round32((1. - q) * rectangular) + round32((1. + q) * radial));
    let start = grade.sharpen_saturation_gain_midpoint.w;
    let half = grade.vignette.y;
    var weight = select(0., 1., distance >= start);
    if grade.vignette.z == 0. {
        weight = grade_ease(start - half, start + half, distance);
    }
    return round32((1. - weight) + round32(weight * grade.sharpen_saturation_gain_midpoint.z));
}

@fragment
fn grade_before(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let source = textureLoad(original, vec2i(position.xy), 0);
    if !eligible(source) { return vec4f(0.); }
    return staged(before_sharpen(source.rgb), source.rgb);
}

@fragment
fn grade_pre(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let at = vec2i(position.xy);
    let source = textureLoad(original, at, 0);
    if !eligible(source) { return vec4f(0.); }
    return staged(creative_result(at, source.rgb), source.rgb);
}

@fragment
fn grade_key(@builtin(position) position: vec4f) -> @location(0) f32 {
    let sample = textureLoad(intermediate, vec2i(position.xy), 0);
    if sample.a == 0. { return -1.; }
    return raw_key(sample.rgb);
}

@fragment
fn grade_median(@builtin(position) position: vec4f) -> @location(0) f32 {
    let coord = vec2i(position.xy);
    let center = textureLoad(matte, coord, 0).r;
    if center < 0. { return -1.; }
    let first = max(vec2i(0), coord - vec2i(1));
    let last = min(vec2i(textureDimensions(matte)) - vec2i(1), coord + vec2i(1));
    var entries: array<f32, 9>;
    var n = 0u;
    for (var y = first.y; y <= last.y; y++) {
        for (var x = first.x; x <= last.x; x++) {
            let value = textureLoad(matte, vec2i(x,y), 0).r;
            if value < 0. { continue; }
            var j = n;
            while j > 0u {
                let prev = entries[j - 1u];
                if prev <= value { break; }
                entries[j] = prev;
                j--;
            }
            entries[j] = value;
            n++;
        }
    }
    let mid = n / 2u;
    var median = entries[mid];
    if (n & 1u) == 0u { median = 0.5 * (entries[mid-1u] + median); }
    return round32(center + round32(grade.balance_denoise.w * (median - center)));
}

@fragment
fn grade_horizontal(@builtin(position) position: vec4f) -> @location(0) f32 {
    return masked_box_average(matte, vec2i(position.xy), vec2i(1,0), i32(grade.mask_controls.w));
}

@fragment
fn grade_vertical(@builtin(position) position: vec4f) -> @location(0) f32 {
    return masked_box_average(matte, vec2i(position.xy), vec2i(0,1), i32(grade.mask_controls.w));
}

@fragment
fn grade_finish(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let coord = vec2i(position.xy);
    let source = textureLoad(original, coord, 0);
    if !eligible(source) { return source; }
    var rgb: vec3f;
    if grade.phases.y != 0. {
        let pre = textureLoad(intermediate, coord, 0);
        if pre.a != 1. { return source; }
        rgb = pre.rgb;
    } else {
        rgb = creative_result(coord, source.rgb);
        if !finite3(rgb) { return source; }
    }
    if grade.mask_controls.x != 0. || grade.mask_controls.z != 0. {
        var key: f32;
        if grade.phases.z != 0. {
            key = textureLoad(matte, coord, 0).r;
        } else {
            key = raw_key(rgb);
        }
        key = clamp(key, 0., 1.);
        if grade.mask_controls.y != 0. { key = 1. - key; }
        if grade.mask_controls.x != 0. { return vec4f(vec3f(key), source.a); }
        if key != 0. {
            var value = correction(rgb);
            if !finite3(value) { return source; }
            let correction_controls = grade.sharpen_saturation_gain_midpoint;
            if grade.phases.w != 0. {
                value = sharpen(coord, value, true, correction_controls.x);
                if !finite3(value) { return source; }
            }
            if correction_controls.y != 1. { value = chroma_scale(value, correction_controls.y); }
            if !finite3(value) { return source; }
            if key == 1. { rgb = value; }
            else { rgb = rgb32(rgb + rgb32(key * (value - rgb))); }
        }
    }
    if grade.vignette.w != 0. { rgb *= vignette_gain(position.xy); }
    if !finite3(rgb) { return source; }
    return vec4f(rgb, source.a);
}
