// Header and per-axis entries are built by film_grain/lattice.rs.
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var<storage, read> words: array<u32>;

fn scalar(index: u32) -> f32 {
    return bitcast<f32>(words[index]);
}

// Reproduce round-to-nearest f32(bits / 65535) without approximate division.
// The fraction repeats its sixteen bits. Normalize to [32768,65535], then
// take 24 bits including the implicit leading one and the next rounding bit.
fn signed_noise(key: u32) -> f32 {
    let bits = (mix_bits(key) >> 8u) & 65535u;
    let lead = firstLeadingBit(max(bits, 1u));
    let n = bits << (15u - lead);
    let fraction = (n << 8u) + ((n + 128u) >> 8u);
    let unit = bitcast<f32>(((lead + 110u) << 23u) + fraction);
    return select(unit * 2. - 1., -1., bits == 0u);
}

fn noise_field(x: vec2u, y: vec2u, t: vec2f, salt: u32) -> f32 {
    let a = signed_noise(x.x ^ y.x ^ salt);
    let b = signed_noise(x.y ^ y.x ^ salt);
    let c = signed_noise(x.x ^ y.y ^ salt);
    let d = signed_noise(x.y ^ y.y ^ salt);
    let top = a + (b - a) * t.x;
    let bottom = c + (d - c) * t.x;
    return top + (bottom - top) * t.y;
}

fn animated_field(offset: vec2u, channel: u32) -> f32 {
    let record = offset + 2u * channel;
    let x = (words[record.x] + vec2u(0u, 1u)) * 0x9e3779b9u;
    let y = (words[record.y] + vec2u(0u, 1u)) * 0x85ebca6bu;
    let t = vec2f(scalar(record.x + 1u), scalar(record.y + 1u));
    let control = 9u + 7u * channel;
    let current = noise_field(x, y, t, words[control]);
    let w = scalar(2u);
    if w == 0. { return current; }
    let next = noise_field(x, y, t, words[control + 1u]);
    return ((1. - w) * current + w * next) / scalar(3u);
}

fn luma(v: vec3f) -> f32 {
    return 0.2126 * v.x + 0.7152 * v.y + 0.0722 * v.z;
}

fn tone_bases(mid: f32, level: f32) -> vec3f {
    var shadows = 0.;
    if mid > 0. { shadows = clamp(1. - level / mid, 0., 1.); }
    var highlights = select(0., 1., level >= 1.);
    if mid < 1. { highlights = clamp((level - mid) / (1. - mid), 0., 1.); }
    return vec3f(shadows, max(1. - shadows - highlights, 0.), highlights);
}

@fragment
fn fs_main(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let coord = vec2u(position.xy);
    let pixel = textureLoad(image, vec2i(coord), 0);
    if pixel.a <= 0. || any((bitcast<vec4u>(pixel) & vec4u(0x7f800000u)) == vec4u(0x7f800000u)) {
        return pixel;
    }
    let count = words[0];
    let offset = vec2u(32u) + (2u * count) * vec2u(coord.x, textureDimensions(image).x + coord.y);
    let first = animated_field(offset, 0u);
    var fields = vec3f(first);
    if count == 3u {
        fields.y = animated_field(offset, 1u);
        fields.z = animated_field(offset, 2u);
    }
    let brightness = select(first, luma(fields), count == 3u);
    let basis = tone_bases(scalar(4u), clamp(luma(pixel.rgb), 0., 1.));
    let shared_weight = scalar(6u) * basis.r + scalar(7u) * basis.g + scalar(8u) * basis.b;
    let saturation = scalar(5u);
    var chroma = fields;
    if saturation == 0. {
        chroma = vec3f(brightness);
    } else if saturation != 1. {
        chroma = fields + (1. - saturation) * (brightness - fields);
    }
    var delta: vec3f;
    for (var c = 0u; c < 3u; c++) {
        let control = 9u + 7u * c;
        var weight = shared_weight;
        let balance = vec3f(scalar(control + 4u), scalar(control + 5u), scalar(control + 6u));
        if count == 3u && any(balance != vec3f(1.)) {
            weight *= balance.x * basis.x + balance.y * basis.y + balance.z * basis.z;
        }
        let value = chroma[c] + scalar(control + 3u) * brightness;
        delta[c] = scalar(control + 2u) * weight * value;
    }
    let source = pixel.rgb;
    let s = clamp(source, vec3f(0.), vec3f(1.));
    var rgb: vec3f;
    switch words[1] {
        case 1u: { rgb = source * (1. + delta); }
        case 2u: { rgb = source + delta; }
        case 3u: { rgb = source + (1. - s) * delta; }
        case 4u: { rgb = source + 4. * s * (1. - s) * delta; }
        default: { rgb = source + (1. - s) * (1. - s) * delta; }
    }
    return vec4f(rgb, pixel.a);
}
