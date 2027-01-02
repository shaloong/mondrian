// The same producer writes either an independent selection or the result of
// an immediately consuming Mask(Add). Source coverage is applied only there.
struct Controls {
    key: vec4f,
    shaping: vec4f,
    output_mode: vec4f,
}
@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var destination: texture_storage_2d<rgba32float, write>;
@group(0) @binding(2) var<uniform> controls: Controls;

// Residual of an addition of nonnegative numbers, with the larger term
// subtracted first. The extra precision matters at zero-width boundaries.
fn add_error(a: f32, b: f32, total: f32) -> f32 {
    return min(a,b) - abs(total - max(a,b));
}

// If all three channels share a fixed-point grid, resolve the final bit
// by comparing the signed remainder with half a representable step. Only
// that remainder must fit in i32. The products cancel modulo 2^32.
fn nearest_chroma(rgb: vec3f, total: f32, candidate: vec3f) -> vec3f {
    // Scale the leading bit of the sum to bit 30. Multiplication by a
    // power of two preserves every normal component exactly.
    let exponent = bitcast<u32>(total) >> 23u;
    let scale = bitcast<f32>((2u * 127u + 30u - exponent) << 23u);
    let fixed = rgb * scale;
    if any(fixed != floor(fixed)) || any((fixed == vec3f(0.)) & (rgb > vec3f(0.))) {
        return candidate;
    }
    let channels = vec3u(fixed);
    let den = channels.r + channels.g + channels.b;
    let bits = bitcast<vec3u>(candidate);
    let mantissa = (bits & vec3u(0x7fffffu)) | vec3u(0x800000u);
    // Express the numerator in units of the candidate's least significant bit.
    // Shifts of at least 32 have no low word.
    let shift = vec3u(127u + 23u) - (bits >> vec3u(23u));
    let numerator = select(channels << (shift & vec3u(31u)), vec3u(0u), shift >= vec3u(32u));
    let remainder = bitcast<vec3i>(numerator - mantissa * den);
    let down = remainder < vec3i(0);
    let step = select(vec3u(1u), vec3u(0xffffffffu), down);
    // The predecessor of a power of two is only half a step below it.
    let factor = select(vec3u(2u), vec3u(4u), down & (mantissa == vec3u(0x800000u)));
    let distance = vec3u(abs(remainder)) * factor;
    // Resolve an exact midpoint in favour of the even significand.
    let odd = (bits & vec3u(1u)) != vec3u(0u);
    let advance = (distance > vec3u(den)) | ((distance == vec3u(den)) & odd);
    return bitcast<vec3f>(select(bits, bits + step, advance & (channels != vec3u(0u))));
}

// Correct one division step using the high and low 12-bit parts of each
// significand. This avoids depending on fused multiply-add support.
fn chromaticity(rgb: vec3f, total: f32, residual: f32) -> vec3f {
    let q = rgb / total;
    let qh = bitcast<vec3f>(bitcast<vec3u>(q) & vec3u(0xfffff000u));
    let ql = q - qh;
    let th = bitcast<f32>(bitcast<u32>(total) & 0xfffff000u);
    let tl = total - th;
    let hi = rgb - abs(qh * th);
    let carry = hi - abs(qh * tl);
    let low = (carry - abs(ql * th)) - abs(ql * tl);
    let difference = low - q * residual;
    // Keep sign and magnitude separate to prevent reassociation of the two
    // divisions into a single rounded reciprocal product at hard edges.
    let magnitude = abs(difference / total);
    let step = select(magnitude, -magnitude, difference < vec3f(0.));
    return nearest_chroma(rgb, total, clamp(q + step, vec3f(0.), vec3f(1.)));
}

fn selection(pixel: vec4f) -> f32 {
    let modern = controls.shaping.w != 0.;
    if modern && !(pixel.a > 0.) { return 0.; }
    let cutoff = controls.shaping.z;
    if cutoff >= 1. { return 1.; }
    var rgb = max(pixel.rgb, vec3f(0.));
    let peak = max(rgb.r, max(rgb.g, rgb.b));
    // Preserve ratios even when the unscaled sum would overflow f32.
    if peak > 1e30 { rgb *= exp2(-30.); }
    let rg = abs(rgb.r + rgb.g);
    let total = abs(rg + rgb.b);
    let residual = add_error(rgb.r, rgb.g, rg) + add_error(rg, rgb.b, total);
    // 1e-8 rounds down in f32. Compare the residual against the remaining part.
    if (total - 1e-8) + residual <= 6.077471e-17 { return 0.; }
    let delta = chromaticity(rgb, total, residual) - controls.key.rgb;
    let squares = abs(delta * delta);
    let d = sqrt(abs(squares.r + squares.g) + squares.b);
    let inner = controls.key.w;
    let blend = controls.shaping.x;
    var raw = select(0., 1., d <= inner);
    if inner + blend > inner {
        let t = clamp((d - inner) / blend, 0., 1.);
        raw = clamp(1. - t*t*(3. - 2.*t), 0., 1.);
    }
    if !modern { return raw; }
    let retained = max(1. - raw, controls.shaping.y);
    return 1. - clamp((retained - cutoff) / (1. - cutoff), 0., 1.);
}

@compute @workgroup_size(16,16)
fn chroma_key(@builtin(global_invocation_id) id: vec3u) {
    let p = id.xy;
    if any(p >= textureDimensions(source)) { return; }
    let pixel = textureLoad(source, p, 0);
    let matte = selection(pixel);
    let mode = controls.output_mode.x;
    if mode == 0. {
        textureStore(destination, p, vec4f(0.,0.,0.,matte));
    } else {
        let keep = select(matte, 1. - matte, mode == 2.);
        textureStore(destination, p, vec4f(pixel.rgb, clamp(pixel.a, 0., 1.) * keep));
    }
}
