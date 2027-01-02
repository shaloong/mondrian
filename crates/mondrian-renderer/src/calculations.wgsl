// The auxiliary pass operates on straight source and reference samples.
fn calculations_hsl_overlap(base: vec3<f32>, source: vec3<f32>, mode: u32) -> vec3<f32> {
    let backdrop = clamp(base, vec3<f32>(0.0), vec3<f32>(1.0));
    let foreground = clamp(source, vec3<f32>(0.0), vec3<f32>(1.0));
    var color = foreground;
    var luminance = blend_lum(backdrop);
    if (mode == 23u) { color = set_blend_sat(foreground, blend_sat(backdrop)); }
    if (mode == 24u) { color = set_blend_sat(backdrop, blend_sat(foreground)); }
    if (mode == 26u) {
        color = backdrop;
        luminance = blend_lum(foreground);
    }
    luminance = clamp(luminance, 0.0, 1.0);
    let offsets = color - vec3<f32>(blend_lum(color));
    let low = min(offsets.r, min(offsets.g, offsets.b));
    let high = max(offsets.r, max(offsets.g, offsets.b));
    var scale = 1.0;
    if (low < 0.0) { scale = min(scale, luminance / -low); }
    if (high > 0.0) { scale = min(scale, (1.0 - luminance) / high); }
    return clamp(vec3<f32>(luminance) + offsets * scale, vec3<f32>(0.0), vec3<f32>(1.0));
}

fn calculations_mix(base: vec4<f32>, second: vec4<f32>, strength: f32, mode: u32) -> vec4<f32> {
    let base_alpha = clamp(base.a, 0.0, 1.0);
    let second_coverage = clamp(second.a, 0.0, 1.0);
    let second_alpha = second_coverage * strength;
    let base_weight = base_alpha * (1.0 - second_alpha);
    if (mode >= 33u && mode <= 36u) {
        var matte = second_coverage;
        if (mode == 34u || mode == 36u) {
            matte *= clamp(calculations_luma(second.rgb), 0.0, 1.0);
        }
        let retained = select(1.0 - matte, matte, mode <= 34u);
        return vec4<f32>(base.rgb, base_alpha * ((1.0 - strength) + retained * strength));
    }
    if (mode == 28u) {
        let left = base_alpha * (1.0 - strength);
        return unpremultiply(vec4<f32>(base.rgb * left + second.rgb * second_alpha, left + second_alpha));
    }
    if (mode == 37u) {
        let alpha = min(1.0, base_alpha + second_alpha);
        return unpremultiply(vec4<f32>(base.rgb * base_alpha + second.rgb * second_alpha, alpha));
    }
    if (mode == 38u) {
        return unpremultiply(vec4<f32>(
            base.rgb * base_weight + second.rgb * strength, second_alpha + base_weight
        ));
    }
    if (second_alpha <= 0.0) { return base; }
    if (base_alpha <= 0.0) { return vec4<f32>(second.rgb, second_alpha); }

    var overlap: vec3<f32>;
    var blend_mode = mode;
    if (mode == 29u) { blend_mode = 8u; }
    if (mode == 31u) { blend_mode = 7u; }
    if (mode == 32u) { blend_mode = 11u; }
    if (mode == 30u) {
        overlap = base.rgb + second.rgb;
    } else if (mode >= 23u && mode <= 26u) {
        overlap = calculations_hsl_overlap(base.rgb, second.rgb, mode);
    } else {
        let backdrop = select(base.rgb, clamp(base.rgb, vec3<f32>(0.0), vec3<f32>(1.0)), mode == 20u);
        overlap = blend_rgb(blend_mode, backdrop, second.rgb);
    }
    let weight = select(base_alpha, 1.0, blend_mode != mode);
    let premul = second.rgb * (second_alpha * (1.0 - weight))
        + overlap * (second_alpha * weight) + base.rgb * base_weight;
    return unpremultiply(vec4<f32>(premul, second_alpha + base_weight));
}

@fragment
fn fs_calculations(input: VsOut) -> @location(0) vec4<f32> {
    let index = vec2<i32>(floor(input.position.xy));
    let original = textureLoad(original_texture, index, 0);
    let base = calculations_extract(original, u32(uniforms.params.x), uniforms.extra.y != 0.0);
    let flags = u32(uniforms.extra.w);
    if (uniforms.params.z <= 0.0) {
        return calculations_restore_alpha(base, original, flags);
    }

    let centre = vec2<f32>(index) + vec2<f32>(AUX_PIXEL_CENTRE);
    let dims = vec2<i32>(textureDimensions(auxiliary_texture));
    let second_size = vec2<f32>(dims);
    let extent = select(second_size, uniforms.size.xy, (flags & 2u) != 0u);
    let aligned = centre - (uniforms.size.xy - extent) * 0.5;
    var second = vec4<f32>(0.0);
    if (all(aligned >= vec2<f32>(0.0)) && all(aligned <= extent)) {
        var raw: vec4<f32>;
        if (uniforms.size.w != 0.0) {
            raw = sample_auxiliary(aligned / extent, false, false);
        } else {
            let texel = select(aligned / extent * second_size, aligned, extent == second_size);
            let pos = texel - vec2<f32>(AUX_PIXEL_CENTRE);
            if (all(pos == floor(pos))) {
                raw = auxiliary_texel(vec2<i32>(pos), dims, uniforms.size.z != 0.0, false, false);
            } else {
                raw = sample_auxiliary_texel(texel, dims, false, false);
            }
        }
        second = calculations_extract(
            raw,
            u32(uniforms.params.y),
            uniforms.extra.z != 0.0,
        );
    }
    let result = calculations_mix(base, second, uniforms.params.z, u32(uniforms.extra.x));
    return calculations_restore_alpha(result, original, flags);
}
