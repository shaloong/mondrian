// Layout and fixed-point conventions are shared with wave_warp/field.rs.
struct Wave {
    kind: u32,
    samples: u32,
    gain: vec2<i32>,
    pin_base: u32,
    axes_base: u32,
    centre: u32,
    shift: u32,
    data: array<u32>,
}
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var<storage, read> wave: Wave;

const UNIT = 1073741824;

// Signed 64-bit product split into two unsigned words.
fn wide(a: i32, b: i32) -> vec2<u32> {
    let x = bitcast<u32>(a);
    let y = bitcast<u32>(b);
    let high = multiply_high(x, y) - select(0u, y, a < 0) - select(0u, x, b < 0);
    return vec2(x * y, high);
}

fn scale(a: i32, b: i32) -> i32 {
    let w = wide(a, b);
    return bitcast<i32>((w.x >> 30u) | (w.y << 2u));
}

// All three tables are increasing over the intervals we use.
fn lookup(i: u32, part: u32) -> i32 {
    let a = wave.data[i];
    return i32(a + multiply_high(wave.data[i + 1u] - a, part));
}

fn noise(cell: u32) -> i32 {
    let v = cell * 2654435761u;
    let bits = (((v << 13u) | (v >> 19u)) ^ 0x9e3779b9u) >> 8u;
    return i32((bits << 7u) | (bits >> 17u)) - UNIT;
}

// Evaluate the arc near a tip at the same exponent-dependent resolution
// as the CPU. Shift the 48-bit distance into [index, fraction] form.
fn arc(d: vec2<u32>) -> i32 {
    if d.y == 32768u { return UNIT; }
    if (d.x | d.y) == 0u { return 0; }
    let zeros = select(countLeadingZeros(d.y), 32u + countLeadingZeros(d.x), d.y == 0u);
    let band = (zeros - 17u) >> 2u;
    let start = 2u * (32768u - (32768u >> band)) + band;
    let shift = 3u * band;
    if shift == 0u { return lookup(start + d.y, d.x); }
    if shift >= 32u { return lookup(start + (d.x << (shift - 32u)), 0u); }
    let index = (d.y << shift) | (d.x >> (32u - shift));
    return lookup(start + index, d.x << shift);
}

fn value(x: vec4<u32>, y: vec4<u32>) -> i32 {
    let lo = x.x + y.x;
    let sum = x.y + y.y + select(0u, 1u, lo < x.x);
    let hi = sum & 65535u;
    let second = hi >= 32768u;
    if wave.kind == 1u { return select(UNIT, -UNIT, second); }
    if wave.kind == 3u { return i32((hi << 15u) | (lo >> 17u)) - UNIT; }
    if wave.kind >= 7u {
        let cell = x.z + y.z + (sum >> 16u);
        let a = noise(cell);
        if wave.kind == 7u { return a; }
        let s = i32((hi << 14u) | (lo >> 18u));
        let sq = scale(s, s);
        let w = sq + 2 * scale(sq, UNIT - s);
        return a + scale(noise(cell + 1u) - a, w);
    }
    let inv = vec2(0u - lo, 65536u - hi - select(0u, 1u, lo != 0u));
    let d = select(vec2(lo, hi), inv, second);
    if wave.kind == 0u {
        let p = select(d, vec2(0u - d.x, 32768u - d.y - select(0u, 1u, d.x != 0u)), d.y >= 16384u);
        if p.y == 16384u { return select(UNIT, -UNIT, second); }
        let v = lookup((p.y << 1u) | (p.x >> 31u), p.x << 1u);
        return select(v, -v, second);
    }
    if wave.kind == 2u {
        return bitcast<i32>(((d.y << 16u) | (d.x >> 16u)) - 1073741824u);
    }
    let h = arc(d);
    if wave.kind == 5u { return h; }
    return select((UNIT - h) - h, h - (UNIT - h), wave.kind == 4u);
}

fn axis(i: u32) -> vec4<u32> {
    let k = wave.axes_base + i * 4u;
    return vec4(wave.data[k], wave.data[k+1u], wave.data[k+2u], wave.data[k+3u]);
}

fn damping(x: u32, y: u32) -> i32 {
    if wave.centre == 0u { return i32(min(x, y)); }
    let t = x + y;
    if t >= 1073741824u { return UNIT; }
    return lookup(wave.pin_base + (t >> 15u), t << 17u);
}

// Return the integer displacement and a Q24 weight without ever adding
// a large pixel index to a subpixel offset in floating point.
fn coordinate(gain: i32, weight: i32, sub: u32) -> vec2<i32> {
    let w = wide(gain, weight);
    let n = bitcast<i32>(w.y) >> (wave.shift - 8u);
    let part = (w.x >> wave.shift) | (w.y << (32u - wave.shift));
    let delta = i32((2u * sub + 1u) * 8388608u / wave.samples) - 8388608;
    let f = i32(part & 16777215u) + delta;
    return vec2(n + (f >> 24u), f & 16777215);
}

fn associated(p: vec2<i32>) -> vec4<f32> {
    let v = textureLoad(image, p, 0);
    let a = clamp(v.a, 0., 1.);
    return vec4(v.rgb * a, a);
}

fn bilinear(base: vec2<i32>, fraction: vec2<i32>, limit: vec2<i32>) -> vec4<f32> {
    let p = clamp(base, vec2(0), limit);
    let q = min(p + vec2(1), limit);
    let inside = (base >= vec2(0)) & (base < limit);
    let f = select(vec2(0.), vec2<f32>(fraction) / 16777216., inside);
    let top = associated(p) * (1.-f.x) + associated(vec2(q.x, p.y)) * f.x;
    let bottom = associated(vec2(p.x, q.y)) * (1.-f.x) + associated(q) * f.x;
    return top * (1.-f.y) + bottom * f.y;
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let p = vec2<u32>(position.xy);
    if wave.shift == 0u { return textureLoad(image, p, 0); }
    let dims = textureDimensions(image);
    var sum = vec4(0.);
    for (var j = 0u; j < wave.samples; j++) {
        let y = axis((dims.x + p.y) * wave.samples + j);
        for (var i = 0u; i < wave.samples; i++) {
            let x = axis(p.x * wave.samples + i);
            let weight = scale(value(x, y), damping(x.w, y.w));
            let dx = coordinate(wave.gain.x, weight, i);
            let dy = coordinate(wave.gain.y, weight, j);
            sum += bilinear(vec2<i32>(p) + vec2(dx.x, dy.x), vec2(dx.y, dy.y), vec2<i32>(dims) - vec2(1));
        }
    }
    let v = sum / f32(wave.samples * wave.samples);
    if v.a <= 0. { return vec4(0.); }
    return vec4(v.rgb / v.a, v.a);
}
