// Channel selection used by both the point op and the auxiliary pass.
fn calculations_luma(rgb: vec3<f32>) -> f32 {
    return rgb.r * 0.2126 + rgb.g * 0.7152 + rgb.b * 0.0722;
}

fn calculations_extract(input: vec4<f32>, channel: u32, invert: bool) -> vec4<f32> {
    let pixel = select(input, vec4<f32>(1.0) - input, invert);
    if (channel == 0u) { return pixel; }
    if (channel == 5u) { return vec4<f32>(pixel.a); }
    var value = calculations_luma(pixel.rgb);
    if (channel >= 2u) { value = pixel[channel - 2u]; }
    return vec4<f32>(vec3<f32>(value), pixel.a);
}

fn calculations_restore_alpha(result: vec4<f32>, original: vec4<f32>, flags: u32) -> vec4<f32> {
    return vec4<f32>(result.rgb, select(result.a, original.a, (flags & 1u) != 0u));
}
