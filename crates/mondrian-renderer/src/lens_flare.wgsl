// Projected prescription from lens_flare/projection.rs. Pixel positions
// and all element centres use the frame edge as origin.
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var<storage, read> elements: array<vec4f, 13>;

@fragment
fn fs_main(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let pixel = textureLoad(image, vec2i(position.xy), 0);
    let controls = elements[0];
    if pixel.a <= 0. || controls.z == 0. { return pixel; }

    let core = elements[1];
    let delta = position.xy - core.xy;
    let uv = delta * core.zw;
    let radius2 = dot(uv, uv);
    var strength = 0.;
    if radius2 < 225. { strength = exp(-0.5 * radius2); }
    let streak = abs(delta) * controls.xy;
    if streak.x < 1. && streak.y < 4. {
        let taper = 1. - streak.x;
        strength += exp(-0.5 * streak.y * streak.y) * 0.85 * taper * taper;
    }
    var light = elements[2].xyz * strength;
    for (var i = 0u; i < u32(controls.w); i += 1u) {
        let lens = elements[3u + 2u*i];
        let v = (position.xy - lens.xy) * lens.zw;
        let d2 = dot(v, v);
        if d2 < 1. {
            let t = clamp((sqrt(d2) - 0.6) * 2.5, 0., 1.);
            light += elements[4u + 2u*i].xyz * (1. - t * t * (3. - 2. * t));
        }
    }
    return vec4f(pixel.rgb + light * controls.z, pixel.a);
}
