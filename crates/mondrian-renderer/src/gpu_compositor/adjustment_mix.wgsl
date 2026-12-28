
struct MixUniforms {
    // The first Float32 member of the shared Rust GpuCompositeUniforms.
    // The existing group layout and binding range remain authoritative.
    opacity: f32,
};

@group(0) @binding(0) var layer_tex: texture_2d<f32>;
@group(1) @binding(0) var accum_tex: texture_2d<f32>;
@group(2) @binding(0) var<uniform> uniforms: MixUniforms;

@vertex
fn vs_main(@builtin(vertex_index) vertex_index: u32) -> @builtin(position) vec4<f32> {
    var positions = array<vec2<f32>, 4>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 1.0, -1.0),
        vec2<f32>(-1.0,  1.0),
        vec2<f32>( 1.0,  1.0),
    );
    return vec4<f32>(positions[vertex_index], 0.0, 1.0);
}

// Exact bounded Mix of admitted StraightCoverage/Opaque texels. Each term
// has at most three Float32 factors (72 significand bits). The minimum
// quantum is 2^-447; |associated| < 2^130. Rounded quotient alignment and
// its 24 trial bits fit 19 words (608 bits). The common <=128-bit case
// runs the same arithmetic with four active words. No Float32 product,
// rounded 1-amount, division, epsilon or coverage clamp defines this law.
struct MixTerm {
    words: vec3<u32>,
    exponent: i32,
    negative: bool,
};

struct MixUnsigned {
    words: array<u32, 19>,
    count: u32,
};

struct MixExact {
    magnitude: MixUnsigned,
    origin: i32,
    negative: bool,
};

fn mix_float_term(value: f32) -> MixTerm {
    let bits = bitcast<u32>(value);
    let encoded = (bits >> 23u) & 255u;
    var mantissa = bits & 0x007fffffu;
    var exponent = -149;
    if (encoded != 0u) {
        mantissa = mantissa | 0x00800000u;
        exponent = i32(encoded) - 150;
    }
    if (mantissa != 0u) {
        let trailing = countTrailingZeros(mantissa);
        mantissa = mantissa >> trailing;
        exponent = exponent + i32(trailing);
    }
    return MixTerm(vec3<u32>(mantissa, 0u, 0u), exponent, (bits >> 31u) != 0u);
}

// Exact 32x32->64 multiplication using four 16-bit products. Each inner
// sum is bounded by 0xfffeffff; only the intended low-word carry wraps.
fn mix_multiply_word(left: u32, right: u32) -> vec2<u32> {
    let left_low = left & 65535u;
    let left_high = left >> 16u;
    let right_low = right & 65535u;
    let right_high = right >> 16u;
    let bottom = left_low * right_low;
    let middle = left_high * right_low + (bottom >> 16u);
    let cross = left_low * right_high + (middle & 65535u);
    return vec2<u32>(
        (cross << 16u) | (bottom & 65535u),
        left_high * right_high + (middle >> 16u) + (cross >> 16u),
    );
}

fn mix_multiply_term(term: MixTerm, factor: MixTerm) -> MixTerm {
    var result: MixTerm;
    result.exponent = term.exponent + factor.exponent;
    result.negative = term.negative != factor.negative;
    var carry = 0u;
    for (var index = 0u; index < 3u; index = index + 1u) {
        let product = mix_multiply_word(term.words[index], factor.words.x);
        let low = product.x + carry;
        result.words[index] = low;
        carry = product.y + select(0u, 1u, low < product.x);
    }
    return result;
}

fn mix_negate_term(term: MixTerm) -> MixTerm {
    var result = term;
    result.negative = !result.negative;
    return result;
}

fn mix_term_bits(term: MixTerm) -> u32 {
    for (var index = 2; index >= 0; index = index - 1) {
        let word = term.words[u32(index)];
        if (word != 0u) { return u32(index) * 32u + 32u - countLeadingZeros(word); }
    }
    return 0u;
}

fn mix_unsigned_bits(value: MixUnsigned) -> u32 {
    var value_storage = value;
    for (var index = i32(value_storage.count) - 1; index >= 0; index = index - 1) {
        let word = value_storage.words[u32(index)];
        if (word != 0u) { return u32(index) * 32u + 32u - countLeadingZeros(word); }
    }
    return 0u;
}

fn mix_unsigned_compare(left: MixUnsigned, right: MixUnsigned) -> i32 {
    var left_storage = left;
    var right_storage = right;
    for (var index = i32(left_storage.count) - 1; index >= 0; index = index - 1) {
        let a = left_storage.words[u32(index)];
        let b = right_storage.words[u32(index)];
        if (a < b) { return -1; }
        if (a > b) { return 1; }
    }
    return 0;
}

fn mix_unsigned_add(left: MixUnsigned, right: MixUnsigned) -> MixUnsigned {
    var left_storage = left;
    var right_storage = right;
    var result: MixUnsigned;
    result.count = left_storage.count;
    var carry = 0u;
    for (var index = 0u; index < result.count; index = index + 1u) {
        let partial = left_storage.words[index] + right_storage.words[index];
        let complete = partial + carry;
        carry = select(0u, 1u, partial < left_storage.words[index] || complete < partial);
        result.words[index] = complete;
    }
    return result;
}

// The caller establishes left>=right before this exact magnitude subtraction.
fn mix_unsigned_subtract(left: MixUnsigned, right: MixUnsigned) -> MixUnsigned {
    var left_storage = left;
    var right_storage = right;
    var result: MixUnsigned;
    result.count = left_storage.count;
    var borrow = 0u;
    for (var index = 0u; index < result.count; index = index + 1u) {
        let partial = left_storage.words[index] - right_storage.words[index];
        let complete = partial - borrow;
        borrow = select(0u, 1u, left_storage.words[index] < right_storage.words[index] || partial < borrow);
        result.words[index] = complete;
    }
    return result;
}

fn mix_unsigned_shift(value: MixUnsigned, shift: u32, count: u32) -> MixUnsigned {
    var value_storage = value;
    var result: MixUnsigned;
    result.count = count;
    let words = shift / 32u;
    let offset = shift % 32u;
    for (var index = 0u; index < value_storage.count; index = index + 1u) {
        let word = value_storage.words[index];
        if (word == 0u) { continue; }
        result.words[index + words] = result.words[index + words] | (word << offset);
        if (offset != 0u) {
            let upper = word >> (32u - offset);
            if (upper != 0u) {
                result.words[index + words + 1u] = result.words[index + words + 1u] | upper;
            }
        }
    }
    return result;
}

fn mix_unsigned_term(term: MixTerm, origin: i32, count: u32) -> MixUnsigned {
    var magnitude: MixUnsigned;
    magnitude.count = 3u;
    for (var index = 0u; index < 3u; index = index + 1u) {
        magnitude.words[index] = term.words[index];
    }
    return mix_unsigned_shift(magnitude, u32(term.exponent - origin), count);
}

fn mix_exact_sum(first: MixTerm, second: MixTerm, third: MixTerm) -> MixExact {
    var terms = array<MixTerm, 3>(first, second, third);
    var origin = 1024;
    for (var index = 0u; index < 3u; index = index + 1u) {
        if (mix_term_bits(terms[index]) != 0u) { origin = min(origin, terms[index].exponent); }
    }
    var result: MixExact;
    result.magnitude.count = 4u;
    if (origin == 1024) { return result; }
    result.origin = origin;
    var required = 0u;
    for (var index = 0u; index < 3u; index = index + 1u) {
        let bits = mix_term_bits(terms[index]);
        if (bits != 0u) { required = max(required, bits + u32(terms[index].exponent - origin) + 2u); }
    }
    result.magnitude.count = select(19u, 4u, required <= 128u);
    for (var index = 0u; index < 3u; index = index + 1u) {
        let term = terms[index];
        if (mix_term_bits(term) == 0u) { continue; }
        let magnitude = mix_unsigned_term(term, origin, result.magnitude.count);
        if (result.negative == term.negative) {
            result.magnitude = mix_unsigned_add(result.magnitude, magnitude);
        } else if (mix_unsigned_compare(result.magnitude, magnitude) >= 0) {
            result.magnitude = mix_unsigned_subtract(result.magnitude, magnitude);
        } else {
            result.magnitude = mix_unsigned_subtract(magnitude, result.magnitude);
            result.negative = term.negative;
        }
    }
    return result;
}

fn mix_unsigned_bit(value: MixUnsigned, index: u32) -> bool {
    var value_storage = value;
    if (index >= value_storage.count * 32u) { return false; }
    return ((value_storage.words[index / 32u] >> (index % 32u)) & 1u) != 0u;
}

fn mix_unsigned_below(value: MixUnsigned, end: u32) -> bool {
    var value_storage = value;
    let full = min(end / 32u, value_storage.count);
    for (var index = 0u; index < full; index = index + 1u) {
        if (value_storage.words[index] != 0u) { return true; }
    }
    let offset = end % 32u;
    return offset != 0u && full < value_storage.count &&
        (value_storage.words[full] & ((1u << offset) - 1u)) != 0u;
}

fn mix_unsigned_low_after_shift(value: MixUnsigned, shift: u32) -> u32 {
    var value_storage = value;
    let word = shift / 32u;
    let offset = shift % 32u;
    if (word >= value_storage.count) { return 0u; }
    var low = value_storage.words[word] >> offset;
    if (offset != 0u && word + 1u < value_storage.count) {
        low = low | (value_storage.words[word + 1u] << (32u - offset));
    }
    return low;
}

fn mix_round_dyadic(value: MixExact) -> f32 {
    let bits = mix_unsigned_bits(value.magnitude);
    if (bits == 0u) { return 0.0; }
    let sign = select(0u, 0x80000000u, value.negative);
    var exponent = value.origin + i32(bits) - 1;
    if (exponent > 127) { return bitcast<f32>(sign | 0x7f800000u); }
    if (exponent < -150) { return bitcast<f32>(sign); }
    let subnormal = exponent < -126;
    let quantum = select(exponent - 23, -149, subnormal);
    let shift = quantum - value.origin;
    var significand = 0u;
    if (shift > 0) {
        significand = mix_unsigned_low_after_shift(value.magnitude, u32(shift));
        let guard = mix_unsigned_bit(value.magnitude, u32(shift - 1));
        let sticky = mix_unsigned_below(value.magnitude, u32(shift - 1));
        if (guard && (sticky || (significand & 1u) != 0u)) { significand = significand + 1u; }
    } else {
        significand = mix_unsigned_low_after_shift(value.magnitude, 0u) << u32(-shift);
    }
    if (subnormal) { return bitcast<f32>(sign | significand); }
    if (significand == 0x01000000u) {
        significand = significand >> 1u;
        exponent = exponent + 1;
    }
    if (exponent > 127) { return bitcast<f32>(sign | 0x7f800000u); }
    return bitcast<f32>(sign | (u32(exponent + 127) << 23u) | (significand & 0x007fffffu));
}

// Straight delivery rounds the exact quotient once. Associated numerator
// and coverage denominator stay integer until final bitcast; neither tiny
// alpha nor an intermediate association is rounded to zero first.
fn mix_round_quotient(numerator: MixExact, denominator: MixExact) -> f32 {
    let numerator_bits = mix_unsigned_bits(numerator.magnitude);
    if (numerator_bits == 0u) { return 0.0; }
    let denominator_bits = mix_unsigned_bits(denominator.magnitude);
    let sign = select(0u, 0x80000000u, numerator.negative != denominator.negative);
    var exponent = numerator.origin - denominator.origin + i32(numerator_bits) - i32(denominator_bits);
    let left_shift = u32(max(0, i32(denominator_bits) - i32(numerator_bits)));
    let right_shift = u32(max(0, i32(numerator_bits) - i32(denominator_bits)));
    let leading_count = select(19u, 4u, max(numerator_bits, denominator_bits) <= 128u);
    let leading_left = mix_unsigned_shift(numerator.magnitude, left_shift, leading_count);
    let leading_right = mix_unsigned_shift(denominator.magnitude, right_shift, leading_count);
    if (mix_unsigned_compare(leading_left, leading_right) < 0) { exponent = exponent - 1; }
    if (exponent > 127) { return bitcast<f32>(sign | 0x7f800000u); }
    if (exponent < -150) { return bitcast<f32>(sign); }
    let subnormal = exponent < -126;
    let quantum = select(exponent - 23, -149, subnormal);
    let shift = numerator.origin - denominator.origin - quantum;
    let numerator_shift = u32(max(0, shift));
    let denominator_shift = u32(max(0, -shift));
    let required = max(numerator_bits + numerator_shift, denominator_bits + denominator_shift + 23u);
    let count = select(19u, 4u, required <= 128u);
    var remainder = mix_unsigned_shift(numerator.magnitude, numerator_shift, count);
    let divisor = mix_unsigned_shift(denominator.magnitude, denominator_shift, count);
    var significand = 0u;
    for (var bit = 23; bit >= 0; bit = bit - 1) {
        let candidate = mix_unsigned_shift(divisor, u32(bit), count);
        if (mix_unsigned_compare(remainder, candidate) >= 0) {
            remainder = mix_unsigned_subtract(remainder, candidate);
            significand = significand | (1u << u32(bit));
        }
    }
    let complement = mix_unsigned_subtract(divisor, remainder);
    let order = mix_unsigned_compare(remainder, complement);
    if (order > 0 || (order == 0 && (significand & 1u) != 0u)) { significand = significand + 1u; }
    if (subnormal) { return bitcast<f32>(sign | significand); }
    if (significand == 0x01000000u) {
        significand = significand >> 1u;
        exponent = exponent + 1;
    }
    if (exponent > 127) { return bitcast<f32>(sign | 0x7f800000u); }
    return bitcast<f32>(sign | (u32(exponent + 127) << 23u) | (significand & 0x007fffffu));
}

fn mix_adjustment_straight_alpha(
    base_px: vec4<f32>,
    processed_px: vec4<f32>,
    opacity: f32,
) -> vec4<f32> {
    // Preserve an invalid intermediate signal for the sole completed-frame
    // admission. Integer decoding must never reinterpret Inf/NaN as finite,
    // or hide invalid coverage through cancellation. Upload validation still
    // independently admits mutable host inputs before any GPU execution.
    let base_bits = bitcast<vec4<u32>>(base_px);
    let processed_bits = bitcast<vec4<u32>>(processed_px);
    if (any((base_bits & vec4<u32>(0x7f800000u)) == vec4<u32>(0x7f800000u))) { return base_px; }
    if (any((processed_bits & vec4<u32>(0x7f800000u)) == vec4<u32>(0x7f800000u))) { return processed_px; }
    let base_alpha_bits = base_bits.a & 0x7fffffffu;
    let source_alpha_bits = processed_bits.a & 0x7fffffffu;
    if (base_alpha_bits > 0x3f800000u || (base_bits.a >> 31u != 0u && base_alpha_bits != 0u)) { return base_px; }
    if (source_alpha_bits > 0x3f800000u || (processed_bits.a >> 31u != 0u && source_alpha_bits != 0u)) { return processed_px; }
    let amount_bits = bitcast<u32>(opacity) & 0x7fffffffu;
    if (amount_bits == 0u) { return base_px; }
    if (amount_bits == 0x3f800000u) { return processed_px; }
    // Numerical identity includes +0==-0. Canonicalize only comparison
    // zero bits; do not use floating comparisons that can flush tiny texels.
    // Returning the original left sample preserves its exact hidden signal.
    let identity_base = select(base_bits, vec4<u32>(0u),
        (base_bits & vec4<u32>(0x7fffffffu)) == vec4<u32>(0u));
    let identity_processed = select(processed_bits, vec4<u32>(0u),
        (processed_bits & vec4<u32>(0x7fffffffu)) == vec4<u32>(0u));
    if (all(identity_base == identity_processed)) { return base_px; }
    let base_a = mix_float_term(base_px.a);
    let source_a = mix_float_term(processed_px.a);
    let amount = mix_float_term(opacity);
    let alpha = mix_exact_sum(
        base_a,
        mix_multiply_term(source_a, amount),
        mix_negate_term(mix_multiply_term(base_a, amount)),
    );
    if (mix_unsigned_bits(alpha.magnitude) == 0u) { return vec4<f32>(0.0); }
    var output: vec4<f32>;
    output.a = mix_round_dyadic(alpha);
    for (var channel = 0u; channel < 3u; channel = channel + 1u) {
        let base = mix_multiply_term(mix_float_term(base_px[channel]), base_a);
        let source = mix_multiply_term(mix_float_term(processed_px[channel]), source_a);
        let associated = mix_exact_sum(
            base,
            mix_multiply_term(source, amount),
            mix_negate_term(mix_multiply_term(base, amount)),
        );
        output[channel] = mix_round_quotient(associated, alpha);
    }
    return output;
}

@fragment
fn fs_mix(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    // These matching-extent two inputs use their actual texel coordinates.
    let coordinate = vec2<i32>(floor(position.xy));
    return mix_adjustment_straight_alpha(
        textureLoad(accum_tex, coordinate, 0),
        textureLoad(layer_tex, coordinate, 0),
        uniforms.opacity,
    );
}
