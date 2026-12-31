// Original straight RGB and an optional single-channel selection plane.
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var mask: texture_2d<f32>;
@group(0) @binding(2) var<uniform> controls: array<vec4f,20>;

fn eligible(pixel: vec4f) -> bool {
    let bits = bitcast<vec4u>(pixel);
    return all((bits & vec4u(0x7f800000u)) != vec4u(0x7f800000u))
        && bits.a > 0u && bits.a < 0x7f800000u;
}

// An equality at a hard threshold is observable. Keep the same addition
// order and f32 product boundaries as the scalar luminance calculation.
fn luma(rgb: vec3f) -> f32 {
    let p = rounded4(vec4f(rgb * controls[0].rgb, 0.));
    return rounded(p.r + p.g) + p.b;
}

fn ramp(a: f32, b: f32, x: f32) -> f32 {
    if b <= a { return select(0., 1., x >= a); }
    let t = saturate(divide(x - a, b - a));
    return rounded(t * t) * (3. - 2. * t);
}

fn hue_turns(rgb: vec3f, high: f32, chroma: f32) -> f32 {
    if chroma <= controls[19].w { return 0.; }
    var numerator = rgb.r - rgb.g;
    var sector = 4.;
    if high == rgb.r {
        numerator = rgb.g - rgb.b;
        sector = 0.;
    } else if high == rgb.g {
        numerator = rgb.b - rgb.r;
        sector = 2.;
    }
    return fract(divide(divide(numerator, chroma) + sector, 6.));
}

fn hue_window(hue: f32, band: vec4f) -> f32 {
    var span = band.z - band.x;
    if band.z < band.x { span = rounded(1. - band.x) + band.z; }
    let u = fract(hue - band.x);
    if span >= 1. || u <= span { return 1.; }
    let fade = min(band.yw, vec2f(1. - span));
    return max(1. - ramp(span, span + fade.y, u), ramp(1. - fade.x, 1., u));
}

fn level_window(x: f32, window: vec4f) -> f32 {
    let band = select(window, window.zwxy, window.x > window.z);
    if x < band.x { return ramp(band.x - band.y, band.x, x); }
    if x <= band.z { return 1.; }
    return 1. - ramp(band.z, band.z + band.w, x);
}

fn selection(rgb: vec3f) -> f32 {
    let p = max(rgb, vec3f(0.));
    let high = max(max(p.r, p.g), p.b);
    let chroma = high - min(min(p.r, p.g), p.b);
    let h = hue_turns(p, high, chroma);
    var s = 0.;
    if high > 1.1920928955078125e-7 { s = saturate(divide(chroma, high)); }
    let y = max(luma(p), 0.);
    let l = divide(y, 1. + y);
    let hs = rounded(hue_window(h, controls[16]) * level_window(s, controls[17]));
    let raw = rounded(hs * level_window(l, controls[18]));
    return select(raw, 1. - raw, controls[19].y == 1.);
}

@fragment
fn fs_select(@builtin(position) position: vec4f) -> @location(0) f32 {
    let pixel = textureLoad(image, vec2i(position.xy), 0);
    if !eligible(pixel) { return -1.; }
    return selection(pixel.rgb);
}

@fragment
fn fs_horizontal(@builtin(position) position: vec4f) -> @location(0) f32 {
    return masked_box_average_clamped(mask, vec2i(position.xy), vec2i(1,0), i32(controls[19].x));
}

@fragment
fn fs_vertical(@builtin(position) position: vec4f) -> @location(0) f32 {
    return masked_box_average_clamped(mask, vec2i(position.xy), vec2i(0,1), i32(controls[19].x));
}

fn effective_mask(p: vec2i, rgb: vec3f) -> f32 {
    if controls[19].z == 0. { return 1.; }
    var m: f32;
    let edge = controls[6].w;
    if controls[19].x == 0. && edge == 0. {
        m = selection(rgb);
    } else {
        m = textureLoad(mask, p, 0).r;
        if edge != 0. {
            let mean = masked_box_average_3x3_clamped(mask, p);
            m = saturate(m + rounded(edge * (m - mean)));
        }
    }
    return select(m, 1. - m, controls[19].y == 2.);
}

fn power(x: f32, exponent: f32) -> f32 {
    if x == 0. || exponent == 1. { return x; }
    return pow(x, exponent);
}

fn levels(input: vec3f) -> vec3f {
    var x = input;
    if controls[1].w != 0. {
        for (var i = 0u; i < 3u; i++) {
            let shifted = x[i] - controls[1][i];
            let v = power(abs(shifted), controls[2][i]);
            x[i] = divide(select(v, -v, shifted < 0.), controls[3][i]);
        }
    }
    if controls[2].w != 0. {
        for (var i = 0u; i < 3u; i++) {
            let low = controls[4][i];
            let span = controls[5][i];
            var v = select(0., 1., x[i] > low);
            if span != 0. {
                let diff = x[i] - low;
                v = divide(select(diff, -diff, span < 0.), abs(span));
            }
            x[i] = power(max(v, 0.), controls[6][i]);
        }
    }
    return x;
}

fn rotate_hue(rgb: vec3f, turns: f32) -> vec3f {
    let high = max(max(rgb.r, rgb.g), rgb.b);
    let low = min(min(rgb.r, rgb.g), rgb.b);
    let chroma = high - low;
    if chroma <= controls[19].w { return rgb; }
    let hue = fract(hue_turns(rgb, high, chroma) + turns);
    let sextant = rounded(fract(hue) * 6.);
    let second = rounded(chroma * (1. - abs((sextant % 2.) - 1.)));
    var pure: vec3f;
    switch i32(sextant) {
        case 0: { pure = vec3f(chroma, second, 0.); }
        case 1: { pure = vec3f(second, chroma, 0.); }
        case 2: { pure = vec3f(0., chroma, second); }
        case 3: { pure = vec3f(0., second, chroma); }
        case 4: { pure = vec3f(second, 0., chroma); }
        default: { pure = vec3f(chroma, 0., second); }
    }
    let offset = rounded((high + low) * 0.5) - rounded(chroma * 0.5);
    return pure + offset;
}

fn wheel(input: vec3f, index: u32) -> vec3f {
    let params = controls[index];
    var v = input;
    if params.x != 0. { v = rotate_hue(v, params.x); }
    if params.y != 0. {
        let scale = rounded(rounded(saturate(luma(v)) * params.y) * params.z);
        v += rounded4(controls[index+1u] * scale).rgb;
    }
    if params.w != 1. {
        let y = luma(v);
        v = vec3f(y) + rounded4(vec4f((v - y) * params.w, 0.)).rgb;
    }
    return v;
}

fn blend(a: vec3f, b: vec3f, weight: f32) -> vec3f {
    return a + rounded4(vec4f(weight * (b - a), 0.)).rgb;
}

fn grade(input: vec3f) -> vec3f {
    let x = levels(input);
    let y = saturate(luma(x));
    let tone = controls[7];
    let shadows = 1. - ramp(tone.x, tone.y, y);
    let highlights = ramp(tone.z, tone.w, y);
    let midtones = saturate(1. - shadows - highlights);
    var v = wheel(x, 8u);
    v = blend(v, wheel(v, 10u), shadows);
    v = blend(v, wheel(v, 12u), midtones);
    v = blend(v, wheel(v, 14u), highlights);
    if controls[3].w != 0. {
        v = vec3f(controls[4].w) + rounded4(vec4f(v * controls[5].w, 0.)).rgb;
    }
    return v;
}

@fragment
fn fs_finish(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let p = vec2i(position.xy);
    let pixel = textureLoad(image, p, 0);
    if !eligible(pixel) || controls[0].w == 0. { return pixel; }
    // Apply the viewer comparison only at the final blend. Neighbourhood
    // passes must still use samples on both sides of the cut.
    var coverage = 1.;
    if controls[9].w > 0. {
        coverage = saturate(rounded(controls[9].w * f32(textureDimensions(image).x)) - f32(p.x));
    } else if controls[11].w > 0. {
        coverage = saturate(rounded(controls[11].w * f32(textureDimensions(image).y)) - f32(p.y));
    }
    if coverage <= 0. { return pixel; }
    let m = effective_mask(p, pixel.rgb);
    if m <= 0. { return pixel; }
    var corrected = grade(pixel.rgb);
    if m < 1. { corrected = blend(pixel.rgb, corrected, m); }
    if coverage < 1. { corrected = blend(pixel.rgb, corrected, coverage); }
    return vec4f(corrected, pixel.a);
}
