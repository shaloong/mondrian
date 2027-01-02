@fragment
fn fs_set_channels(input: VsOut) -> @location(0) vec4<f32> {
    let index = vec2<i32>(floor(input.position.xy));
    let current = textureLoad(original_texture, index, 0);
    let center = vec2<f32>(index) + vec2<f32>(AUX_PIXEL_CENTRE);
    var uv = center / uniforms.size.xy;
    if (uniforms.params.y == 0.0) {
        let secondary = vec2<f32>(textureDimensions(auxiliary_texture));
        uv = (center - (uniforms.size.xy - secondary) * 0.5) / secondary;
    }
    var source = vec4<f32>(0.0);
    if (all(uv >= vec2<f32>(0.0)) && all(uv <= vec2<f32>(1.0))) {
        source = sample_auxiliary(uv, false, false);
    }
    return set_channels_apply(current, source, u32(uniforms.params.x), uniforms.extra.xyz);
}
