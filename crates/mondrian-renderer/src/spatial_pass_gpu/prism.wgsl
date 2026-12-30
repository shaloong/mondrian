// One image, one immutable stage packet. The first four words select
// the stage, radius (or legacy shift), vignette size and sharpness.
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var<storage, read> words: array<u32>;

// Q2.62 pairs are high word first. The same operations scale a pixel shift
// in Q16.48 by a dimensionless Q2.62 factor. Truncating each cross term
// below product bit 64 costs < 12 low units, well below one raster ULP.
fn wide_add(a: vec2u, b: vec2u) -> vec2u {
    let lo = a.y + b.y;
    return vec2u(a.x + b.x + u32(lo < a.y), lo);
}
fn wide_sub(a: vec2u, b: vec2u) -> vec2u {
    return vec2u(a.x - b.x - u32(a.y < b.y), a.y - b.y);
}
fn scale_pair(a: vec2u, b: vec2u) -> vec2u {
    let h = vec2u(multiply_high(a.x, b.x), a.x * b.x);
    let m = wide_add(wide_add(h, vec2u(0u, multiply_high(a.x, b.y))),
        vec2u(0u, multiply_high(b.x, a.y)));
    return vec2u((m.x << 2u) | (m.y >> 30u), m.y << 2u);
}

// The capped rim has normalized squared radius in (1,4). Two iterations
// from the native reciprocal square root refine both low and high words.
fn rim_scale(q: vec2u) -> vec2u {
    let seed = inverseSqrt(f32(q.x) / 1073741824.);
    var x = vec2u(u32(seed * 1073741824.), 0u);
    for (var i = 0u; i < 2u; i++) {
        let residual = wide_sub(vec2u(0xc0000000u, 0u), scale_pair(q, scale_pair(x, x)));
        x = scale_pair(x, vec2u(residual.x >> 1u, (residual.y >> 1u) | (residual.x << 31u)));
    }
    return x;
}

// Round a positive Q16.48 centre once, including carry at a binade change.
fn pixel_centre(v: vec2u) -> f32 {
    if v.x < 32768u { return 0.5; }
    let bit = firstLeadingBit(v.x);
    var m = v.x;
    var tail = v.y;
    if bit > 23u {
        let shift = bit - 23u;
        m >>= shift;
        tail = (v.x << (32u-shift)) | (v.y >> shift) | u32(v.y != 0u);
    } else if bit < 23u {
        let shift = 23u - bit;
        m = (v.x << shift) | (v.y >> (32u-shift));
        tail <<= shift;
    }
    let increment = (tail > 0x80000000u) || (tail == 0x80000000u && (m & 1u) != 0u);
    return bitcast<f32>(((110u + bit) << 23u) + m + u32(increment));
}

fn capped_pair(i: u32, base: u32, scale: vec2u) -> vec2f {
    let magnitude = vec2u(words[base+4u] & 0x7fffffffu, words[base+5u]);
    let shift = scale_pair(magnitude, scale);
    let centre = vec2u((i << 16u) + 32768u, 0u);
    let hi = pixel_centre(wide_add(centre, shift));
    var lo = 0.5;
    if centre.x > shift.x { lo = pixel_centre(wide_sub(centre, shift)); }
    return select(vec2f(lo, hi), vec2f(hi, lo), words[base+4u] >= 0x80000000u);
}

fn coordinates(p: vec2u, width: u32) -> vec4f {
    let x = 4u + 6u * p.x;
    let y = 4u + 6u * (width + p.y);
    let q = wide_add(vec2u(words[x+2u], words[x+3u]), vec2u(words[y+2u], words[y+3u]));
    if q.x < 0x40000000u || (q.x == 0x40000000u && q.y == 0u) {
        return bitcast<vec4f>(vec4u(words[x], words[y], words[x+1u], words[y+1u]));
    }
    let scale = rim_scale(q);
    let cx = capped_pair(p.x, x, scale);
    let cy = capped_pair(p.y, y, scale);
    return vec4f(cx.x, cy.x, cx.y, cy.y);
}

// Make each product observable at f32 precision before addition. This
// prevents contraction across a tap and canonicalizes negative zero.
fn rounded(v: f32) -> f32 {
    return select(v, 0., bitcast<u32>(v) == 0x80000000u);
}
fn rounded4(v: vec4f) -> vec4f {
    return select(v, vec4f(0.), bitcast<vec4u>(v) == vec4u(0x80000000u));
}

fn mantissa(bits: u32) -> u32 {
    return (bits & 0x7fffffu) | 0x800000u;
}

// Reconstruct the remainder in units of the candidate's last bit. Products
// cancel modulo 2^32 because the native estimate is within a few ULPs.
// A one-bit error becomes visible after dividing by very small coverage.
fn divide(a: f32, b: f32) -> f32 {
    let estimate = a / b;
    let num = bitcast<u32>(abs(a));
    let den = bitcast<u32>(b);
    var bits = bitcast<u32>(abs(estimate));
    if min(min(num,den),bits) < 0x800000u || bits >= 0x7f800000u { return estimate; }
    let d = mantissa(den);
    for (var i = 0u; i < 2u; i++) {
        let shift = 150u + (num >> 23u) - (den >> 23u) - (bits >> 23u);
        let m = mantissa(bits);
        let remainder = bitcast<i32>((mantissa(num) << shift) - m * d);
        let down = remainder < 0;
        let gap = u32(abs(remainder)) * select(2u, 4u, down && m == 0x800000u);
        if gap < d || (gap == d && (bits & 1u) == 0u) { break; }
        bits += select(1u, 0xffffffffu, down);
    }
    return bitcast<f32>(bits | (bitcast<u32>(a) & 0x80000000u));
}

fn legacy_radius(square: f32) -> f32 {
    if square == 0. { return 0.; }
    let input = bitcast<u32>(square);
    var bits = bitcast<u32>(sqrt(square));
    let shift = 150u + (input >> 23u) - 2u * (bits >> 23u);
    let m = mantissa(bits);
    let rem = bitcast<i32>((mantissa(input) << shift) - m * m);
    if rem > i32(m) { bits++; }
    if rem <= -i32(select(m, m >> 1u, m == 0x800000u)) { bits--; }
    return bitcast<f32>(bits);
}

fn premultiply(pixel: vec4f) -> vec4f {
    let alpha = clamp(pixel.a, 0., 1.);
    return rounded4(vec4f(pixel.rgb * alpha, alpha));
}

fn legacy_channel(x: f32, y: i32, end: i32, channel: u32) -> f32 {
    let u = clamp(x, 0., f32(end));
    let i = i32(u);
    let t = u - f32(i);
    let left = premultiply(textureLoad(image, vec2i(i, y), 0));
    let right = premultiply(textureLoad(image, vec2i(min(i+1,end), y), 0));
    let alpha = left.a + rounded((right.a - left.a) * t);
    if alpha <= 0. { return 0.; }
    return divide(left[channel] + rounded((right[channel] - left[channel]) * t), alpha);
}

fn legacy(p: vec2i, end: vec2i, pixel: vec4f) -> vec4f {
    if pixel.a <= 0. { return pixel; }
    let centre = vec2f(end) * 0.5;
    let d = vec2f(p) - centre;
    let radial = legacy_radius(rounded(d.x * d.x) + rounded(d.y * d.y));
    let ratio = min(1., divide(radial, max(max(centre.x,centre.y), 1.)));
    let shift = rounded(bitcast<f32>(words[1]) * ratio);
    let central = premultiply(pixel);
    return vec4f(legacy_channel(f32(p.x)+shift,p.y,end.x,0u),
        divide(central.g, central.a), legacy_channel(f32(p.x)-shift,p.y,end.x,2u), pixel.a);
}

fn bilinear(centre: vec2f, end: vec2i, channel: u32) -> f32 {
    let u = clamp(centre, vec2f(0.5), vec2f(end)+0.5) - 0.5;
    let p = vec2i(u);
    let q = min(p + vec2i(1), end);
    let f = u - vec2f(p);
    let a = premultiply(textureLoad(image, p, 0))[channel];
    let b = premultiply(textureLoad(image, vec2i(q.x, p.y), 0))[channel];
    let c = premultiply(textureLoad(image, vec2i(p.x, q.y), 0))[channel];
    let d = premultiply(textureLoad(image, q, 0))[channel];
    let top = rounded(a * (1. - f.x)) + rounded(b * f.x);
    let bottom = rounded(c * (1. - f.x)) + rounded(d * f.x);
    return rounded(top * (1. - f.y)) + rounded(bottom * f.y);
}

// Dispersion redistributes colour independently of the central coverage.
// A faint centre can therefore unassociate to an arbitrarily bright value,
// magnifying the last bit of a vignette gain. Refine the gain for these
// highlights using the same Q2.62 arithmetic as the outer optical rim.
fn axis_radius(i: u32, size: u32) -> vec2u {
    let delta = u32(abs(i32(2u * i + 1u) - i32(size)));
    let den = size * size;
    var rem = delta * delta;
    var q = vec2u(0u);
    // Half the squared normalized distance. At the raster limit of 8192
    // both the numerator and the running remainder fit in one word.
    for (var j = 0u; j < 61u; j++) {
        rem <<= 1u;
        let carry = rem >= den;
        rem -= select(0u, den, carry);
        q = vec2u((q.x << 1u) | (q.y >> 31u), (q.y << 1u) | u32(carry));
    }
    return q;
}

fn unit_pair(v: f32) -> vec2u {
    let hi = v * 1073741824.;
    return vec2u(u32(hi), u32(fract(hi) * 4294967296.));
}

fn highlight_gain(p: vec2u, size: vec2u, amount: f32, sharpness: f32) -> f32 {
    let one = vec2u(0x40000000u,0u);
    var q = wide_add(axis_radius(p.x,size.x), axis_radius(p.y,size.y));
    if all(q == vec2u(0u)) { return 1.; }
    var exponent = 0u;
    while q.x < one.x {
        q = vec2u((q.x << 2u) | (q.y >> 30u), q.y << 2u);
        exponent++;
    }
    var radius = scale_pair(q, rim_scale(q));
    if exponent > 0u {
        radius = vec2u(radius.x >> exponent, (radius.y >> exponent) | (radius.x << (32u-exponent)));
    }
    let strength = unit_pair(amount);
    let onset = wide_sub(one, strength);
    if radius.x < onset.x || (radius.x == onset.x && radius.y <= onset.y) { return 1.; }
    // The transition slope is in [1,17]. Scale by 1/32 before multiplication.
    let slope = wide_add(unit_pair(0.03125), unit_pair(sharpness * 0.03125));
    let small = scale_pair(wide_sub(radius,onset), slope);
    if small.x >= 0x02000000u { return 1. - amount; }
    let z = vec2u((small.x << 5u) | (small.y >> 27u), small.y << 5u);
    let polynomial = wide_sub(vec2u(0xc0000000u,0u),wide_add(z,z));
    let falloff = scale_pair(strength,scale_pair(scale_pair(z,z),polynomial));
    var gain = wide_sub(one,falloff);
    if all(gain == vec2u(0u)) { return 0.; }
    var scale = 1. / 16384.;
    while gain.x < 32768u {
        gain = wide_add(gain,gain);
        scale *= 0.5;
    }
    return pixel_centre(gain) * scale;
}

fn finish(sample: vec4f, p: vec2i, size: vec2i) -> vec4f {
    let alpha = clamp(sample.a, 0., 1.);
    if alpha <= 0. { return vec4f(0.); }
    var rgb = vec3f(divide(sample.r,alpha), divide(sample.g,alpha), divide(sample.b,alpha));
    let size_factor = bitcast<f32>(words[2]);
    if size_factor > 0. {
        if any(abs(rgb) > vec3f(8.)) {
            rgb *= highlight_gain(vec2u(p),vec2u(size),size_factor,bitcast<f32>(words[3]));
        } else {
            let uv = vec2f(2 * p + vec2i(1) - size) / vec2f(size);
            let radius = min(sqrt(dot(uv,uv)*0.5), 1.);
            let z = clamp((radius - (1. - size_factor)) * (1. + bitcast<f32>(words[3])), 0., 1.);
            rgb *= 1. - size_factor * (z * z * (3. - 2. * z));
        }
    }
    return vec4f(rgb, alpha);
}

@fragment
fn fs_main(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let p = vec2i(position.xy);
    let size = vec2i(textureDimensions(image));
    let end = size - vec2i(1);
    let mode = words[0];
    if mode >= 5u {
        let radius = i32(words[1]);
        var sum = vec4f(0.);
        let axis = select(vec2i(1,0), vec2i(0,1), mode == 7u);
        for (var tap = -radius; tap <= radius; tap++) {
            let at = clamp(p + tap * axis, vec2i(0), end);
            var value = textureLoad(image, at, 0);
            if mode == 5u { value = premultiply(value); }
            sum += rounded4(value * bitcast<f32>(words[4u + u32(tap+radius)]));
        }
        if mode == 7u { return finish(sum,p,size); }
        return sum;
    }
    let pixel = textureLoad(image,p,0);
    if mode == 0u { return pixel; }
    if mode == 1u { return legacy(p,end,pixel); }
    let central = premultiply(pixel);
    if mode == 3u { return finish(central,p,size); }
    let pair = coordinates(vec2u(p),u32(size.x));
    let dispersed = vec4f(bilinear(pair.xy,end,0u), central.g,
        bilinear(pair.zw,end,2u), central.a);
    if mode == 2u { return dispersed; }
    return finish(dispersed,p,size);
}
