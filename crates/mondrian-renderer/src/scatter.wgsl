// Angle and radius use the same integer inputs as ScatterGrade. Rounding
// trigonometric functions per device would move nearest-neighbour samples.
struct Pattern {
    base: u32,
    variation: u32,
    copies: u32,
    minimum: u32,
    sine: array<u32, 4097>,
}

@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var<storage, read> pattern: Pattern;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let vertices = array<vec2<f32>, 3>(vec2(-1., -1.), vec2(3., -1.), vec2(-1., 3.));
    return vec4(vertices[index], 0., 1.);
}

fn mix_bits(seed: u32) -> u32 {
    var v = seed;
    v = (v ^ (v >> 16u)) * 0x7feb352du;
    v = (v ^ (v >> 15u)) * 0x846ca68bu;
    return v ^ (v >> 16u);
}

// Upper 32 bits of the exact unsigned product using four 16-bit limbs.
fn multiply_high(a: u32, b: u32) -> u32 {
    let ah = a >> 16u;
    let al = a & 65535u;
    let bh = b >> 16u;
    let bl = b & 65535u;
    let partial = ah * bl + ((al * bl) >> 16u);
    let middle = al * bh + (partial & 65535u);
    return ah * bh + (partial >> 16u) + (middle >> 16u);
}

const QUADRANT: u32 = 1u << 22u;
fn sine_q30(phase: u32) -> i32 {
    let within = phase & (QUADRANT - 1u);
    let pos = select(within, QUADRANT - within, (phase & QUADRANT) != 0u);
    let i = min(pos >> 10u, 4095u);
    let fraction = pos - (i << 10u);
    let a = pattern.sine[i];
    let delta = pattern.sine[i + 1u] - a;
    // Same Q30 chord correction and exact pole as Pattern::sine.
    let curvature = ((a >> 18u) * (fraction * (1024u - fraction))) >> 10u;
    let correction = (curvature * 79u + 2048u) >> 12u;
    let interpolated = a + ((delta * fraction + correction + 512u) >> 10u);
    let value = i32(min(interpolated, (1u << 30u) - select(0u, 1u, pos != QUADRANT)));
    return select(value, -value, (phase & (2u * QUADRANT)) != 0u);
}

// The signed product has 52 fractional bits. A negative non-integer
// displacement rounds towards the previous pixel, including near zero.
fn shift_pixels(direction: i32, radius: u32) -> i32 {
    let magnitude = u32(abs(direction));
    let high = multiply_high(magnitude, radius);
    let whole = i32(high >> 20u);
    let remainder = (high & 0xfffffu) | (magnitude * radius);
    return select(whole, -whole - select(0, 1, remainder != 0u), direction < 0);
}

fn over(src: vec4<f32>, dst: vec4<f32>) -> vec4<f32> {
    let a = clamp(src.a, 0., 1.);
    if a <= 0. { return dst; }
    let b = clamp(dst.a, 0., 1.);
    if a >= 1. || b <= 0. { return vec4(src.rgb, a); }
    let coverage = a + b * (1. - a);
    return vec4((src.rgb * a + dst.rgb * b * (1. - a)) / coverage, coverage);
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let p = vec2<i32>(position.xy);
    var pixel = textureLoad(image, p, 0);
    let size = vec2<i32>(textureDimensions(image));
    let seed = u32(p.x) * 0x1b873593u + u32(p.y) * 0xcc9e2d51u;
    for (var i = 1u; i <= pattern.copies; i++) {
        let key = seed + i * 0x7feb352du;
        let phase = mix_bits(key + 0x9e3779b9u) >> 8u;
        let spread = mix_bits(key + 0x85ebca6bu) & 0xffffff00u;
        let rounded = multiply_high(pattern.variation, spread) + ((pattern.variation * spread) >> 31u);
        let radius = max(pattern.base + rounded, pattern.minimum | select(0u, 1u, spread != 0u));
        let q = p + vec2(shift_pixels(sine_q30(phase + QUADRANT), radius),
                         shift_pixels(sine_q30(phase), radius));
        if all(q >= vec2(0)) && all(q < size) {
            pixel = over(textureLoad(image, q, 0), pixel);
        }
    }
    return pixel;
}
