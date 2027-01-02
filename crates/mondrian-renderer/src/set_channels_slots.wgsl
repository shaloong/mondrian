// Four independent nibble codes address a frozen input first, then write RGBA.
fn set_channels_apply(
    current: vec4<f32>,
    source: vec4<f32>,
    codes: u32,
    coefficients: vec3<f32>,
) -> vec4<f32> {
    var output = current;
    for (var slot = 0u; slot < 4u; slot += 1u) {
        let channel = (codes >> (4u * slot)) & 15u;
        if (channel == 15u) { continue; }
        var value = 0.0;
        if (channel == 8u) {
            value = 1.0;
        } else if (channel < 8u) {
            value = channel_combiner_sample(source, channel, coefficients);
        }
        output[slot] = select(value, clamp(value, 0.0, 1.0), slot == 3u);
    }
    return output;
}
