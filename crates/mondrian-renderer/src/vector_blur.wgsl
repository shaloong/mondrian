// Appended to the scalar height shader together with channel_combiner.wgsl.
fn vector_blur_channel(pixel: vec4<f32>) -> f32 {
    let channel = u32(controls.surface.x);
    if (channel == 3u || pixel.a <= 0.0) {
        return max(pixel.a, 0.0);
    }
    let straight = vec4<f32>(
        clamp(pixel.rgb / pixel.a, vec3<f32>(0.0), vec3<f32>(1.0)),
        pixel.a,
    );
    return pixel.a * clamp(channel_combiner_sample(straight, channel, controls.normal_map.xyz), 0.0, 1.0);
}

@fragment
fn fs_vector_blur_height(@builtin(position) fragment: vec4<f32>) -> @location(0) f32 {
    if (controls.auxiliary_x.w != 0.0) {
        return vector_blur_channel(auxiliary_at(fragment.xy));
    }
    return vector_blur_channel(associated(textureLoad(original, vec2<i32>(fragment.xy), 0)));
}

fn vector_blur_at(index: vec2<f32>, kind: u32) -> vec2<f32> {
    let factor = controls.sampling.x;
    let point = (index + vec2<f32>(PIXEL_CENTRE)) / factor - vec2<f32>(PIXEL_CENTRE);
    let pixels_per_unit = controls.sampling.yz;
    let amount = controls.surface.y;
    let ridge = controls.surface.z;
    if (kind >= 3u) {
        let angle = controls.material.x + 6.283185307179586 * (plane_height(point) * ridge);
        return amount * vec2<f32>(cos(angle), sin(angle)) * pixels_per_unit;
    }
    let x = vec2<f32>(1.0, 0.0);
    let y = vec2<f32>(0.0, 1.0);
    let difference = vec2<f32>(
        plane_height(point + x) - plane_height(point - x),
        plane_height(point + y) - plane_height(point - y),
    );
    if (max(abs(difference.x), abs(difference.y)) <= 1.0e-6) {
        return vec2<f32>(0.0);
    }
    let gradient = difference * (0.5 * pixels_per_unit / factor);
    let scale = max(abs(gradient.x), abs(gradient.y));
    if (scale <= 1.0e-8) {
        return vec2<f32>(0.0);
    }
    var g = gradient / scale;
    let unit_length = sqrt(g.x * g.x + g.y * g.y);
    let length = scale * unit_length;
    if (kind == 2u) {
        g = vec2<f32>(-g.y, g.x);
    }
    let sine = controls.material.y;
    let cosine = controls.material.z;
    let span = amount * (length / (length + 0.005 * ridge)) / unit_length;
    return span * vec2<f32>(
        g.x * cosine - g.y * sine,
        g.x * sine + g.y * cosine,
    ) * pixels_per_unit;
}

@fragment
fn fs_vector_blur(@builtin(position) fragment: vec4<f32>) -> @location(0) vec4<f32> {
    let point = floor(fragment.xy);
    let kind = u32(controls.surface.w);
    let vector = vector_blur_at(point, kind);
    if (all(vector == vec2<f32>(0.0))) {
        return textureLoad(original, vec2<i32>(point), 0);
    }
    let last = vec2<i32>(textureDimensions(original)) - vec2<i32>(1);
    let count = u32(controls.material.w);
    let symmetric = kind != 4u;
    let fading = kind != 1u && kind != 3u;
    var result = vec4<f32>(0.0);
    for (var ray = 0u; ray < count; ray += 1u) {
        let time = (f32(ray) + 0.5) / f32(count);
        let along = select(time, 2.0 * time - 1.0, symmetric);
        let weight = select(1.0, 1.0 - abs(along), fading) * controls.sampling.w;
        let position = clamp(point + along * vector, vec2<f32>(0.0), vec2<f32>(last));
        let base = floor(position);
        let bilinear = weights(position - base);
        for (var tap = 0u; tap < 4u; tap += 1u) {
            let pixel = textureLoad(original, min(vec2<i32>(base) + BILINEAR_TAPS[tap], last), 0);
            let coverage = (bilinear[tap] * weight) * pixel.a;
            result += vec4<f32>(pixel.rgb * coverage, coverage);
        }
    }
    if (result.a <= 0.0) {
        return vec4<f32>(0.0);
    }
    let rgb = clamp(result.rgb / result.a, vec3<f32>(-GLASS_FINITE_MAX), vec3<f32>(GLASS_FINITE_MAX));
    return vec4<f32>(rgb, min(result.a, 1.0));
}
