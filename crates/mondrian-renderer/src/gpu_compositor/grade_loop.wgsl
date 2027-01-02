fn apply_effects(input: vec4<f32>, position: vec2<f32>) -> vec4<f32> {
    if (input.a <= 0.0 && uniforms.pass_control == 0u) { return input; }
    var pixel = input;
    for (var index = 0u; index < 16u; index = index + 1u) {
        if (index >= uniforms.effect_count) { break; }
        // Coverage may be removed or restored by any preceding operation.
        if (pixel.a <= 0.0 && (uniforms.pass_control & (1u << index)) == 0u) {
            continue;
        }
        let effect = uniforms.effects[index];
        pixel = apply_grade(pixel, position, effect, uniforms.frame_seed_lo);
    }
    return pixel;
}

// Full-canvas procedural stacks have no texture dependencies. A layer record
// contains its color, opacity, seed and the number of following grade records.
// The first layer establishes an opaque base. Keep the straight RGB accumulator
// in f32 across layers, matching the production working attachment.
@fragment
fn fs_solid_stack(in: VsOut) -> @location(0) vec4f {
    let position = in.position.xy - vec2f(0.5);
    var rgb = vec3f(0.0);
    var index = 0u;
    while index < uniforms.effect_count {
        let layer = uniforms.effects[index];
        index += 1u;
        let end = index + layer.header.x;
        var pixel = layer.color;
        while index < end {
            pixel = apply_grade(pixel, position, uniforms.effects[index], layer.header.y);
            index += 1u;
        }
        let alpha = clamp(pixel.a * layer.params.x, 0.0, 1.0);
        rgb = pixel.rgb * alpha + rgb * (1.0 - alpha);
    }
    return vec4f(rgb, 1.0);
}
