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

fn grain_noise(position: vec2<f32>, seed: u32) -> f32 {
    var value = u32(position.x) * 1973u + u32(position.y) * 9277u +
        seed * 26699u + 0x68bc21ebu;
    value = value ^ (value << 13u);
    value = value ^ (value >> 17u);
    value = value ^ (value << 5u);
    return f32(value) / 4294967295.0 * 2.0 - 1.0;
}

fn invert_channels(pixel: vec4f, rgb: vec3f, effect: EffectUniform) -> vec4f {
    let color_mask = effect.header.y;
    let flags = effect.header.z;
    var color = rgb;
    if ((color_mask & 1u) != 0u) { color.r = 1.0 - pixel.r; }
    if ((color_mask & 2u) != 0u) { color.g = 1.0 - pixel.g; }
    if ((color_mask & 4u) != 0u) { color.b = 1.0 - pixel.b; }
    let alpha = select(pixel.a, 1.0 - pixel.a, (flags & 1u) != 0u);
    let retained = clamp(effect.params.x, 0.0, 1.0);
    let inverted = vec4<f32>(color, alpha);
    if (retained <= 0.0) {
        return inverted;
    } else if (retained < 1.0) {
        return mix(inverted, pixel, vec4<f32>(retained));
    }
    return pixel;
}

// One implementation shared by mixed programs and the short grading path.
fn apply_grade(input: vec4f, position: vec2f, effect: EffectUniform, seed: u32) -> vec4f {
    var pixel = input;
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
    } else if (effect.header.x == 3u) {
        let center = max((uniforms.geometry.zw - vec2<f32>(1.0)) * 0.5, vec2<f32>(1.0));
        let normalized = (position - center) / center;
        let distance = min(length(normalized), 1.0);
        let feather = clamp(effect.params.y, 0.05, 1.0);
        let gain = 1.0 - smoothstep(1.0 - feather * 0.85, 1.0, distance) * effect.params.x;
        pixel = vec4<f32>(pixel.rgb * gain, pixel.a);
    } else if (effect.header.x == 4u) {
        let noise = grain_noise(position, seed) * clamp(effect.params.x, 0.0, 1.0) * 0.18;
        pixel = vec4<f32>(pixel.rgb + vec3<f32>(noise), pixel.a);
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
    } else if (effect.header.x == 63u) {
        pixel = exposure_grade_apply(pixel, effect);
    } else if (effect.header.x == 13u) {
        // Hue, saturation and lightness require the full interpreter.
        pixel = invert_channels(pixel, pixel.rgb, effect);
    }
    return pixel;
}
