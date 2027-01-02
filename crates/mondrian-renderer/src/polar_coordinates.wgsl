// Fixed-point positions match polar_coordinates/projection.rs. Keep the
// integer texel address separate from its 24 fractional bits at large sizes.
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var<storage, read> data: array<u32>;

struct Coordinate {
    base: vec2i,
    fraction: vec2i,
}

// One component of centre + radius * direction, in Q24. Floor negative
// displacements only after adding the odd-dimension centre's half pixel.
fn ray_component(word: u32, size: u32, radius: u32) -> vec2i {
    let direction = i32(word);
    let magnitude = u32(abs(direction));
    let lo = magnitude * radius;
    let hi = multiply_high(magnitude, radius);
    let signum = select(1, -1, direction < 0);
    let integral = i32((hi << 2u) | (lo >> 30u)) * signum;
    let residual = i32(lo & 0x3fffffffu) * signum + i32((size & 1u) << 29u);
    let base = i32(size >> 1u) + integral + (residual >> 30u);
    return vec2i(base, (residual & 0x3fffffff) >> 6u);
}

fn rectangular(p: vec2u, size: vec2u) -> Coordinate {
    let i = 1u + p.x * 2u;
    let x = ray_component(data[i], size.x, p.y);
    let y = ray_component(data[i+1u], size.y, p.y);
    return Coordinate(vec2i(x.x, y.x), vec2i(x.y, y.y));
}

fn polar(p: vec2u, size: vec2u) -> Coordinate {
    let delta = vec2i(2u * p) - vec2i(size);
    let d = vec2u(abs(delta));
    let span = max(d.x, d.y);
    if span == 0u { return Coordinate(vec2i(0), vec2i(0)); }
    let numerator = min(d.x, d.y) << 14u;
    let index = numerator / span;
    let remainder = numerator - index * span;
    let i = 1u + index * 2u;
    let j = 1u + min(index+1u, 16384u) * 2u;
    let a = vec2u(data[i], data[i+1u]);
    let b = vec2u(data[j], data[j+1u]);
    // Maximum span is 8192. Neither first difference exceeds 46341.
    let factors = a + (remainder * (b-a) + vec2u(span >> 1u)) / span;
    var phase = factors.x;
    if d.y > d.x { phase = 0x40000000u - phase; }
    if delta.x < 0 { phase = 0x80000000u - phase; }
    if delta.y < 0 { phase = 0u - phase; }
    let x = multiply_high(phase, size.x);
    let fx = (phase * size.x) >> 8u;
    let lo = span * factors.y;
    let hi = multiply_high(span, factors.y);
    let nearest = ((hi << 2u) | (lo >> 30u)) + ((lo >> 29u) & 1u);
    var y = (hi << 1u) | (lo >> 31u);
    var fy = (lo & 0x7fffffffu) >> 7u;
    if nearest * nearest == d.x * d.x + d.y * d.y {
        y = nearest >> 1u;
        fy = (nearest & 1u) << 23u;
    }
    return Coordinate(vec2i(i32(x), i32(y)), vec2i(i32(fx), i32(fy)));
}

@fragment
fn fs_main(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let p = vec2u(position.xy);
    let size = textureDimensions(image);
    let limit = vec2i(size) - 1;
    let mode = data[0];
    let ring = (mode & 255u) == 2u;
    var coordinate: Coordinate;
    if ring {
        coordinate = polar(p, size);
    } else {
        coordinate = rectangular(p, size);
    }

    var a = coordinate.base;
    let wrap = ring && size.x > 1u;
    if (mode >> 8u) == 0u {
        a += coordinate.fraction >> vec2u(23u);
        if wrap && a.x > limit.x { a.x = 0; }
        return textureLoad(image, clamp(a, vec2i(0), limit), 0);
    }
    var fraction = coordinate.fraction;
    if !wrap && (a.x < 0 || a.x >= limit.x) { fraction.x = 0; }
    if a.y < 0 || a.y >= limit.y { fraction.y = 0; }
    a = clamp(a, vec2i(0), limit);
    if all(fraction == vec2i(0)) { return textureLoad(image, a, 0); }
    var b = min(a + 1, limit);
    if wrap && a.x == limit.x { b.x = 0; }
    let f = vec2f(fraction) / 16777216.;
    let upper = associated(a) * (1.-f.x) + associated(vec2i(b.x, a.y)) * f.x;
    let lower = associated(vec2i(a.x, b.y)) * (1.-f.x) + associated(b) * f.x;
    let result = upper * (1.-f.y) + lower * f.y;
    let alpha = clamp(result.a, 0., 1.);
    if alpha <= 0. { return vec4f(0.); }
    return vec4f(result.rgb / alpha, alpha);
}
