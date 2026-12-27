// Validate the converted Float32 samples in the same pass that writes the graph raster.
@group(0) @binding(1) var output: texture_storage_2d<rgba32float, write>;
@group(0) @binding(2) var<storage, read_write> validation: atomic<u32>;

override alpha_mode: u32 = 0u;
var<workgroup> group_rejected: atomic<u32>;

// A normal or subnormal binary32 magnitude has the form significand * 2^exponent.
// Keep the significand's leading bit at position 23.
fn float_parts(bits: u32) -> vec2<u32> {
    let encoded = (bits >> 23u) & 255u;
    let mantissa = (bits & 0x7fffffu) | select(0u, 0x800000u, encoded != 0u);
    let shift = countLeadingZeros(mantissa) - 8u;
    let exponent = i32(max(encoded, 1u)) - i32(shift);
    return vec2<u32>(mantissa << shift, bitcast<u32>(exponent));
}

// Shader division may flush subnormals or round near an overflow differently
// from the CPU alpha conversion. Compute the bounded Float32 quotient and its
// nearest-even rounding with integers. Extending a <24-bit remainder by at
// most 8 bits keeps the dividend in u32, with at most three quotient steps.
fn divide_rgb_bits(channel: u32, alpha: u32) -> u32 {
    let sign = channel & 0x80000000u;
    let magnitude = channel & 0x7fffffffu;
    if (magnitude == 0u || alpha == 0x3f800000u) {
        return channel;
    }
    let numerator = float_parts(magnitude);
    let denominator = float_parts(alpha);
    let denom = denominator.x;
    var significand = numerator.x;
    var exponent = bitcast<i32>(numerator.y) - bitcast<i32>(denominator.y);
    if (significand < denom) {
        significand <<= 1u;
        exponent -= 1i;
    }
    if (exponent > 127i) {
        return sign | 0x7f800000u;
    }
    if (exponent < -149i) {
        let rounds_up = exponent == -150i && significand > denom;
        return sign | select(0u, 1u, rounds_up);
    }
    var digits = u32(min(23i, exponent + 149i));
    var quotient = 1u;
    var remainder = significand - denom;
    while (digits != 0u) {
        let step = min(digits, 8u);
        let extended = remainder << step;
        let digit = extended / denom;
        remainder = extended - digit * denom;
        quotient = (quotient << step) | digit;
        digits -= step;
    }
    let twice_remainder = remainder * 2u;
    if (twice_remainder > denom || (twice_remainder == denom && (quotient & 1u) != 0u)) {
        quotient += 1u;
    }
    return sign | ((u32(max(0i, exponent + 126i)) << 23u) + quotient);
}

fn finite(bits: vec4<u32>) -> bool {
    return all((bits & vec4<u32>(0x7f800000u)) != vec4<u32>(0x7f800000u));
}

@compute @workgroup_size(8, 8)
fn publish(
    @builtin(global_invocation_id) pixel: vec3<u32>,
    @builtin(local_invocation_index) lane: u32,
) {
    let extent = textureDimensions(output);
    if (pixel.x < extent.x && pixel.y < extent.y) {
        let flipped = vec2<u32>(pixel.x, extent.y - 1u - pixel.y);
        var bits = source_bits(flipped, extent.x);
        if (alpha_mode == 2u) {
            bits.a = 0x3f800000u;
        }
        var admitted = finite(bits);
        if (alpha_mode == 1u || alpha_mode == 3u) {
            // The ordered finite bit-pattern range contains [0,1] with
            // negative zero admitted too, without relying on float comparisons.
            admitted = admitted && (bits.a <= 0x3f800000u || bits.a == 0x80000000u);
        }
        if (alpha_mode == 3u && admitted) {
            if ((bits.a & 0x7fffffffu) == 0u) {
                // Associated color at zero alpha can be emission. The shared
                // CPU transfer rejects it instead of throwing away its light.
                admitted = all((bits.rgb & vec3<u32>(0x7fffffffu)) == vec3<u32>(0u));
                bits = vec4<u32>(0u, 0u, 0u, bits.a);
            } else {
                bits = vec4<u32>(
                    divide_rgb_bits(bits.r, bits.a),
                    divide_rgb_bits(bits.g, bits.a),
                    divide_rgb_bits(bits.b, bits.a),
                    bits.a,
                );
                admitted = finite(bits);
            }
        }
        if (!admitted) {
            atomicStore(&group_rejected, 1u);
            bits = vec4<u32>(0u);
        }
        textureStore(output, vec2<i32>(pixel.xy), bitcast<vec4<f32>>(bits));
    }
    workgroupBarrier();
    if (lane == 0u) {
        // A cleared buffer without a dispatched kernel is never a success.
        let executed = select(0u, 1u, all(pixel.xy == vec2<u32>(0u)));
        let invalid = select(0u, 2u, atomicLoad(&group_rejected) != 0u);
        if ((executed | invalid) != 0u) {
            atomicOr(&validation, executed | invalid);
        }
    }
}
