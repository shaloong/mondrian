
struct VsOut {
    @builtin(position) position: vec4<f32>,
};

struct MixControls {
    mode: vec4<f32>,
    outer_bounds: vec4<f32>,
    inner_bounds: vec4<f32>,
    border: vec4<f32>,
    sample_boxes: array<vec4<f32>, 10>,
};

@group(0) @binding(0) var base_tex: texture_2d<f32>;
@group(0) @binding(1) var graded_tex: texture_2d<f32>;
@group(0) @binding(2) var matte_tex: texture_2d<f32>;
@group(0) @binding(3) var<uniform> controls: MixControls;

@vertex
fn vs_main(@builtin(vertex_index) vertex_index: u32) -> VsOut {
    var positions = array<vec2<f32>, 4>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 1.0, -1.0),
        vec2<f32>(-1.0,  1.0),
        vec2<f32>( 1.0,  1.0),
    );
    var out: VsOut;
    out.position = vec4<f32>(positions[vertex_index], 0.0, 1.0);
    return out;
}

fn rectangle_coverage(bounds: vec4<f32>, texel: vec2<f32>) -> f32 {
    let coverage = clamp(min(texel + vec2<f32>(1.0), bounds.zw) - max(texel, bounds.xy), vec2<f32>(0.0), vec2<f32>(1.0));
    return coverage.x * coverage.y;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let coordinate = vec2<i32>(floor(in.position.xy));
    let base = textureLoad(base_tex, coordinate, 0);
    if (controls.mode.y == 2.0) {
        if (controls.border.a == 0.0) {
            return base;
        }
        let texel = vec2<f32>(coordinate);
        for (var index = 0u; index < u32(controls.mode.x); index += 1u) {
            let bounds = controls.sample_boxes[index];
            let last = bounds.zw - vec2<f32>(1.0);
            if (all(texel >= bounds.xy) && all(texel <= last) &&
                (any(texel == bounds.xy) || any(texel == last))) {
                if (controls.border.a == 1.0) {
                    return vec4<f32>(controls.border.rgb, base.a);
                }
                return vec4<f32>(mix(base.rgb, controls.border.rgb, controls.border.a), base.a);
            }
        }
        return base;
    }
    if (controls.mode.y != 0.0) {
        let texel = vec2<f32>(coordinate);
        let weight = rectangle_coverage(controls.outer_bounds, texel);
        if (weight == 0.0) {
            return base;
        }
        let graded = textureLoad(graded_tex, coordinate, 0);
        var picture = graded.rgb;
        if (weight < 1.0) {
            picture = mix(base.rgb, graded.rgb, weight);
        }
        let border_weight = (weight - rectangle_coverage(controls.inner_bounds, texel)) * controls.border.a;
        if (border_weight == 0.0) {
            return vec4<f32>(picture, base.a);
        }
        return vec4<f32>(mix(picture, controls.border.rgb, border_weight), base.a);
    }
    let weight = clamp(textureLoad(matte_tex, coordinate, 0).a, 0.0, 1.0) * controls.mode.x;
    if (weight == 0.0) {
        return base;
    }
    let graded = textureLoad(graded_tex, coordinate, 0);
    if (weight == 1.0) {
        return vec4<f32>(graded.rgb, base.a);
    }
    return vec4<f32>(mix(base.rgb, graded.rgb, weight), base.a);
}
