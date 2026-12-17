// Anaglyph stereo combination: the primary texture carries the primary visual
// input (the left/primary view for the conversion modes), the auxiliary
// texture carries the right view. Both are sampled with transparent edges,
// independent of the auxiliary sampling hint because the kernel resamples
// the whole frame on its own grid.
fn anaglyph_original_texel(index: vec2<i32>, dims: vec2<i32>) -> vec4<f32> {
    if (index.x < 0 || index.y < 0 || index.x >= dims.x || index.y >= dims.y) {
        return vec4<f32>(0.0);
    }
    return textureLoad(original_texture, index, 0);
}

fn anaglyph_auxiliary_texel(index: vec2<i32>, dims: vec2<i32>) -> vec4<f32> {
    if (index.x < 0 || index.y < 0 || index.x >= dims.x || index.y >= dims.y) {
        return vec4<f32>(0.0);
    }
    return textureLoad(auxiliary_texture, index, 0);
}

fn anaglyph_bilinear_original(centre: vec2<f32>, dims: vec2<i32>) -> vec4<f32> {
    if (!(centre.x >= -0.5
        && centre.x <= f32(dims.x) + 0.5
        && centre.y >= -0.5
        && centre.y <= f32(dims.y) + 0.5)) {
        return vec4<f32>(0.0);
    }
    let position = centre - vec2<f32>(0.5);
    let origin = vec2<i32>(floor(position));
    let f = position - vec2<f32>(origin);
    let weights = vec4<f32>(
        (1.0 - f.x) * (1.0 - f.y),
        f.x * (1.0 - f.y),
        (1.0 - f.x) * f.y,
        f.x * f.y,
    );
    var accumulated = vec4<f32>(0.0);
    for (var i = 0u; i < 4u; i += 1u) {
        let tap = origin + AUX_BILINEAR_TAPS[i];
        accumulated += weights[i] * anaglyph_original_texel(tap, dims);
    }
    return accumulated;
}

fn anaglyph_bilinear_auxiliary(centre: vec2<f32>, dims: vec2<i32>) -> vec4<f32> {
    if (!(centre.x >= -0.5
        && centre.x <= f32(dims.x) + 0.5
        && centre.y >= -0.5
        && centre.y <= f32(dims.y) + 0.5)) {
        return vec4<f32>(0.0);
    }
    let position = centre - vec2<f32>(0.5);
    let origin = vec2<i32>(floor(position));
    let f = position - vec2<f32>(origin);
    let weights = vec4<f32>(
        (1.0 - f.x) * (1.0 - f.y),
        f.x * (1.0 - f.y),
        (1.0 - f.x) * f.y,
        f.x * f.y,
    );
    var accumulated = vec4<f32>(0.0);
    for (var i = 0u; i < 4u; i += 1u) {
        let tap = origin + AUX_BILINEAR_TAPS[i];
        accumulated += weights[i] * anaglyph_auxiliary_texel(tap, dims);
    }
    return accumulated;
}

fn anaglyph_luma(rgb: vec3<f32>) -> f32 {
    return 0.2126 * rgb.r + 0.7152 * rgb.g + 0.0722 * rgb.b;
}

fn anaglyph_clamped(sample: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(clamp(sample.rgb, vec3<f32>(0.0), vec3<f32>(1.0)), sample.a);
}

fn anaglyph_combine(
    logical_left: vec4<f32>,
    logical_right: vec4<f32>,
    mode: u32,
    balance: f32,
) -> vec4<f32> {
    let left = logical_left.rgb;
    let right = logical_right.rgb;
    let left_luma = anaglyph_luma(left);
    let right_luma = anaglyph_luma(right);
    let b = balance / 50.0;
    var rgb = vec3<f32>(0.0);
    if (mode == 4u) {
        rgb = abs(left - right);
    } else if (mode == 5u) {
        rgb = vec3<f32>(right_luma, left_luma, 0.0);
    } else if (mode == 6u) {
        rgb = vec3<f32>(left_luma, 0.0, right_luma);
    } else if (mode == 7u) {
        rgb = vec3<f32>(right_luma + b * left_luma, left_luma + b * right_luma, 0.0);
    } else if (mode == 8u) {
        rgb = vec3<f32>(left_luma + b * right_luma, 0.0, right_luma + b * left_luma);
    } else if (mode == 9u) {
        rgb = vec3<f32>(
            left.r + b * right.r,
            right.g + b * left.g,
            right.b + b * left.b,
        );
    }
    let alpha = max(logical_left.a, logical_right.a);
    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), alpha);
}

@fragment
fn fs_anaglyph_stereo(input: VsOut) -> @location(0) vec4<f32> {
    let index = vec2<i32>(floor(input.position.xy));
    let centre = vec2<f32>(index) + vec2<f32>(AUX_PIXEL_CENTRE);
    let dims = vec2<i32>(textureDimensions(original_texture));
    let aux_dims = vec2<i32>(textureDimensions(auxiliary_texture));
    let raw_mode = u32(uniforms.params.x);
    let mode = raw_mode & 0xFu;
    let swap = (raw_mode & 0x10u) != 0u;

    if (mode == 1u) {
        let half_width = dims.x / 2;
        if (index.x < half_width) {
            let u = (f32(index.x) + 0.5) * f32(dims.x) / f32(half_width);
            let sample_centre = vec2<f32>(u, centre.y);
            let primary_sample = anaglyph_bilinear_original(sample_centre, dims);
            let auxiliary_sample = anaglyph_bilinear_auxiliary(sample_centre, aux_dims);
            return anaglyph_clamped(select(primary_sample, auxiliary_sample, swap));
        }
        let local_x = index.x - half_width;
        let right_width = dims.x - half_width;
        let u = (f32(local_x) + 0.5) * f32(dims.x) / f32(right_width);
        let sample_centre = vec2<f32>(u, centre.y);
        let primary_sample = anaglyph_bilinear_original(sample_centre, dims);
        let auxiliary_sample = anaglyph_bilinear_auxiliary(sample_centre, aux_dims);
        return anaglyph_clamped(select(auxiliary_sample, primary_sample, swap));
    }

    if (mode == 2u) {
        let half_height = dims.y / 2;
        if (index.y < half_height) {
            let v = (f32(index.y) + 0.5) * f32(dims.y) / f32(half_height);
            let sample_centre = vec2<f32>(centre.x, v);
            let primary_sample = anaglyph_bilinear_original(sample_centre, dims);
            let auxiliary_sample = anaglyph_bilinear_auxiliary(sample_centre, aux_dims);
            return anaglyph_clamped(select(primary_sample, auxiliary_sample, swap));
        }
        let local_y = index.y - half_height;
        let bottom_height = dims.y - half_height;
        let v = (f32(local_y) + 0.5) * f32(dims.y) / f32(bottom_height);
        let sample_centre = vec2<f32>(centre.x, v);
        let primary_sample = anaglyph_bilinear_original(sample_centre, dims);
        let auxiliary_sample = anaglyph_bilinear_auxiliary(sample_centre, aux_dims);
        return anaglyph_clamped(select(auxiliary_sample, primary_sample, swap));
    }

    var dx = uniforms.params.y;
    var dy = uniforms.params.z;
    if (u32(uniforms.extra.y) == 1u) {
        dx = dx * f32(dims.x) / 100.0;
        dy = dy * f32(dims.y) / 100.0;
    }
    let shifted = vec2<f32>(centre.x - dx, centre.y - dy);
    let primary_sample = anaglyph_bilinear_original(centre, dims);
    let primary_at_shifted = anaglyph_bilinear_original(shifted, dims);
    let auxiliary_sample = anaglyph_bilinear_auxiliary(centre, aux_dims);
    let auxiliary_at_shifted = anaglyph_bilinear_auxiliary(shifted, aux_dims);
    var logical_left = primary_sample;
    var logical_right = auxiliary_at_shifted;
    if (swap) {
        logical_left = auxiliary_sample;
        logical_right = primary_at_shifted;
    }
    if (mode == 3u) {
        return anaglyph_clamped(select(logical_left, logical_right, (index.y & 1) == 1));
    }
    return anaglyph_combine(logical_left, logical_right, mode, uniforms.extra.x);
}
