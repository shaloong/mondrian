// One exact texel per output. Each run owns its working-space conversions.
struct Controls {
    // Transfer tag, active matrix bits, bounds in the domain being limited.
    header: vec4<f32>,
    rows: array<vec4<f32>, 12>,
};

@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var<uniform> controls: Controls;

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let xy = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    return vec4<f32>(2.0 * xy - 1.0, 0.0, 1.0);
}

// Keep distinct Float32 products and sums at matrix boundaries. Uncontracted
// rounding is observable when opposing lobes cancel before a steep transfer.
// Canonicalize any NaN produced by overflow, retaining infinity until clipping.
fn rounded(x: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(round32(x.r), round32(x.g), round32(x.b));
}

fn rotate(rgb: vec3<f32>, index: u32) -> vec3<f32> {
    if ((u32(controls.header.y) & (1u << index)) == 0u) {
        return rgb;
    }
    let i = index * 3u;
    let r = controls.rows[i].xyz;
    let g = controls.rows[i + 1u].xyz;
    let b = controls.rows[i + 2u].xyz;
    let x = rounded(vec3<f32>(r.x, g.x, b.x) * rgb.x);
    let y = rounded(vec3<f32>(r.y, g.y, b.y) * rgb.y);
    let z = rounded(vec3<f32>(r.z, g.z, b.z) * rgb.z);
    return rounded(rounded(x + y) + z);
}

fn limit_channel(x: f32) -> f32 {
    let bits = bitcast<u32>(x) & 0x7fffffffu;
    let clipped = clamp(x, controls.header.z, controls.header.w);
    return select(clipped, controls.header.z, bits > 0x7f800000u);
}

fn limit(rgb: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(limit_channel(rgb.r), limit_channel(rgb.g), limit_channel(rgb.b));
}

const M1 = 2610.0 / 16384.0;
const M2 = 2523.0 / 32.0;
const C1 = 3424.0 / 4096.0;
const C2 = 2413.0 / 128.0;
const C3 = 2392.0 / 128.0;

fn decode_pq(v: f32) -> f32 {
    if (v <= 0.0) { return 0.0; }
    if (v >= 1.0) { return 1.0; }
    let p = exp2_pair(div_pair(mul_pair(ln_pair(Pair(v, 0.0)), LOG2_E), Pair(M2, 0.0)));
    let numerator = add_pair(p, Pair(-C1, 0.0));
    if (numerator.x <= 0.0) { return 0.0; }
    let denominator = add_pair(Pair(C2, 0.0), -mul_pair(Pair(C3, 0.0), p));
    let r = div_pair(numerator, denominator);
    return exp2_pair(div_pair(mul_pair(ln_pair(r), LOG2_E), Pair(M1, 0.0))).x;
}

fn encode_pq(v: f32) -> f32 {
    let p = pow(clamp(v, 0.0, 1.0), M1);
    // Evaluate the departure from unity first for codes close to peak.
    let d = ((1.0 - C1) - (C2 - C3) * p) / (1.0 + C3 * p);
    return pow(1.0 - d, M2);
}

// Two-component Float32 arithmetic is confined to the steep transfers.
// A one-ulp error in a bright primary can become a visible fringe after the
// inverse matrix and the square-root toe. Each transfer still ends at the
// same Float32 rounding boundary as its scalar reference.
alias Pair = vec2<f32>;
const LN_2 = Pair(0.6931471825, -1.904654323e-9);
const LOG2_E = Pair(1.442695022, 1.925962989e-8);

fn coefficient(i: u32) -> Pair {
    return Pair(controls.rows[2u * i].w, controls.rows[2u * i + 1u].w);
}

fn round32(x: f32) -> f32 {
    let bits = bitcast<u32>(x);
    return bitcast<f32>(select(bits, 0x7fc00000u, (bits & 0x7fffffffu) > 0x7f800000u));
}

// The two terms are ordered by magnitude for FastTwoSum.
fn sum(a: f32, b: f32) -> Pair {
    let larger = abs(a) >= abs(b);
    let s = round32(a + b);
    let z = round32(s - select(b, a, larger));
    return Pair(s, round32(select(a, b, larger) - z));
}

fn add_pair(a: Pair, b: Pair) -> Pair {
    let s = sum(a.x, b.x);
    return sum(s.x, s.y + (a.y + b.y));
}

// Split significands into non-overlapping 12-bit halves. This decomposition
// does not require the device to implement a fused multiply-add instruction.
fn product(a: f32, b: f32) -> Pair {
    let p = round32(a * b);
    let ah = bitcast<f32>(bitcast<u32>(a) & 0xfffff000u);
    let bh = bitcast<f32>(bitcast<u32>(b) & 0xfffff000u);
    let al = a - ah;
    let bl = b - bh;
    let e = round32(ah * bh - p);
    return Pair(p, ((e + ah * bl) + al * bh) + al * bl);
}

fn mul_pair(a: Pair, b: Pair) -> Pair {
    let p = product(a.x, b.x);
    return sum(p.x, p.y + (a.x * b.y + a.y * b.x));
}

fn div_pair(a: Pair, b: Pair) -> Pair {
    let q = round32(a.x / b.x);
    let p = product(q, b.x);
    let r = (a.x - p.x) + ((a.y - p.y) - q * b.y);
    return sum(q, round32(r) / b.x);
}

// Range reduction keeps |r| <= ln(2)/2. Only the leading terms require
// compensated arithmetic. The tail contributes less than 0.0007 to exp(r).
fn exp2_pair(x: Pair) -> Pair {
    if (x.x >= 128.0) { return Pair(bitcast<f32>(0x7f800000u), 0.0); }
    if (x.x < -126.0) { return Pair(0.0); }
    let n = round(x.x);
    let r = mul_pair(Pair(x.x - n, x.y), LN_2);
    let u = r.x;
    let tail = 1.0/24.0 + u * (1.0/120.0 + u * (1.0/720.0 + u * (1.0/5040.0 +
        u * (1.0/40320.0 + u * (1.0/362880.0 + u * (1.0/3628800.0 + u / 39916800.0))))));
    let r2 = mul_pair(r, r);
    let cubic = mul_pair(mul_pair(r2, r), Pair(1.0 / 6.0, -4.967053731e-9));
    let small = add_pair(cubic, Pair(r2.x * r2.x * tail, 0.0));
    let value = add_pair(Pair(1.0, 0.0), add_pair(r, add_pair(r2 * 0.5, small)));
    return value * bitcast<f32>(u32(i32(n) + 127) << 23u);
}

fn ln_pair(v: Pair) -> Pair {
    let parts = frexp(v.x);
    let low = parts.fract < 0.7071067812;
    let m = select(parts.fract, 2.0 * parts.fract, low);
    let n = parts.exp - select(0, 1, low);
    let extra = ldexp(v.y, -n);
    let t = div_pair(Pair(m - 1.0, extra), add_pair(Pair(m, extra), Pair(1.0, 0.0)));
    // log(m) = 2*atanh(t), where |t| <= 0.172.
    let u = t.x * t.x;
    let tail = u * u * (1.0/5.0 + u * (1.0/7.0 + u * (1.0/9.0 + u * (1.0/11.0 + u / 13.0))));
    let third = mul_pair(mul_pair(t, t), Pair(1.0 / 3.0, -9.934107463e-9));
    let factor = add_pair(Pair(1.0, tail), third);
    return add_pair(mul_pair(2.0 * t, factor), mul_pair(Pair(f32(n), 0.0), LN_2));
}

fn log_decode(v: f32, knee: f32) -> f32 {
    if (v <= knee) {
        return div_pair(add_pair(Pair(v, 0.0), -coefficient(1u)), coefficient(0u)).x;
    }
    let x = add_pair(mul_pair(Pair(v, 0.0), coefficient(2u)), coefficient(3u));
    if (x.x >= 128.0) { return bitcast<f32>(0x7f800000u); }
    return add_pair(exp2_pair(x), coefficient(4u)).x;
}

fn log_toe(v: f32) -> f32 {
    return add_pair(mul_pair(Pair(v, 0.0), coefficient(0u)), coefficient(1u)).x;
}

struct Light {
    r: Pair,
    g: Pair,
    b: Pair,
};

fn luminance(v: Light) -> Pair {
    let r = coefficient(3u);
    let g = coefficient(4u);
    let b = add_pair(Pair(1.0, 0.0), -add_pair(r, g));
    return add_pair(add_pair(mul_pair(v.r, r), mul_pair(v.g, g)), mul_pair(v.b, b));
}

// One Newton correction of the native estimate for Y^(1/k).
fn root(y: Pair, k: u32) -> Pair {
    let p = pow(y.x, 1.0 / f32(k));
    let p2 = product(p, p);
    let p4 = mul_pair(p2, p2);
    let pk = mul_pair(p4, select(Pair(p, 0.0), p2, k == 6u));
    let residual = (y.x - pk.x) + (y.y - pk.y);
    return sum(p, residual / (f32(k) * pk.x) * p);
}

fn inverse_oetf(v: f32) -> Pair {
    if (v <= 0.5) { return div_pair(product(v, v), Pair(3.0, 0.0)); }
    let x = div_pair(add_pair(Pair(v, 0.0), -coefficient(2u)), coefficient(0u));
    let exponent = exp2_pair(mul_pair(x, LOG2_E));
    return div_pair(add_pair(exponent, coefficient(1u)), Pair(12.0, 0.0));
}

fn oetf(v: Pair) -> f32 {
    if (v.x <= 1.0 / 12.0) {
        let x = mul_pair(v, Pair(3.0, 0.0));
        let s = sqrt(x.x);
        if (s <= 0.0) { return 0.0; }
        let sq = product(s, s);
        return s + ((x.x - sq.x) + (x.y - sq.y)) / (2.0 * s);
    }
    let x = add_pair(mul_pair(v, Pair(12.0, 0.0)), -coefficient(1u));
    return add_pair(mul_pair(coefficient(0u), ln_pair(x)), coefficient(2u)).x;
}

fn decode_hlg(code: vec3<f32>) -> vec3<f32> {
    let v = saturate(code);
    let e = Light(inverse_oetf(v.r), inverse_oetf(v.g), inverse_oetf(v.b));
    let y = luminance(e);
    if (y.x <= 0.0) { return vec3<f32>(0.0); }
    let s = root(y, 5u);
    return vec3<f32>(mul_pair(e.r, s).x, mul_pair(e.g, s).x, mul_pair(e.b, s).x);
}

fn encode_hlg(rgb: vec3<f32>) -> vec3<f32> {
    let v = max(rgb, vec3<f32>(0.0));
    let l = Light(Pair(v.r, 0.0), Pair(v.g, 0.0), Pair(v.b, 0.0));
    let y = luminance(l);
    if (y.x <= 0.0) { return vec3<f32>(0.0); }
    let s = root(y, 6u);
    return vec3<f32>(oetf(div_pair(l.r, s)), oetf(div_pair(l.g, s)), oetf(div_pair(l.b, s)));
}

// Once the last matrix has run there is no subsequent colour subtraction.
// Native transfer functions suffice for the final conversion back to code.
fn final_oetf(v: f32) -> f32 {
    if (v <= 1.0 / 12.0) { return sqrt(3.0 * v); }
    return coefficient(0u).x * log(12.0 * v - coefficient(1u).x) + coefficient(2u).x;
}

fn finish_hlg(rgb: vec3<f32>) -> vec3<f32> {
    let v = max(rgb, vec3<f32>(0.0));
    let y = dot(v, vec3<f32>(0.2627, 0.6780, 0.0593));
    if (y <= 0.0) { return vec3<f32>(0.0); }
    let e = v / pow(y, 1.0 / 6.0);
    return vec3<f32>(final_oetf(e.r), final_oetf(e.g), final_oetf(e.b));
}

// The transfer tags are GamutLimiterGamma::as_u8, including the two
// independent authored selections for current linear timeline and linear.
fn power(tag: u32) -> f32 {
    switch tag {
        case 4u: { return 2.2; }
        case 5u: { return 2.4; }
        case 6u: { return 2.6; }
        default: { return 2.5; }
    }
}

fn decode(v: f32, tag: u32) -> f32 {
    switch tag {
        case 2u: {
            if (v <= 0.04045) { return v / 12.92; }
            return pow((v + 0.055) / 1.055, 2.4);
        }
        case 3u: {
            if (v < 0.081) { return div_pair(Pair(v, 0.0), Pair(4.5, 0.0)).x; }
            let value = div_pair(Pair(round32(v + 0.099), 0.0), Pair(1.099, 0.0)).x;
            return exp2_pair(mul_pair(mul_pair(ln_pair(Pair(value, 0.0)), LOG2_E),
                Pair(2.222222328186035, 0.0))).x;
        }
        case 4u, 5u, 6u, 7u: {
            if (v == 0.0) { return 0.0; }
            let e = mul_pair(mul_pair(ln_pair(Pair(abs(v), 0.0)), LOG2_E), Pair(power(tag), 0.0));
            return sign(v) * exp2_pair(e).x;
        }
        case 8u, 9u, 12u, 13u: { return log_decode(v, controls.rows[10].w); }
        case 10u: { return decode_pq(v); }
        default: { return v; }
    }
}

fn encode(v: f32, tag: u32) -> f32 {
    switch tag {
        case 2u: {
            if (v <= 0.0031308) { return v * 12.92; }
            return 1.055 * pow(v, 1.0 / 2.4) - 0.055;
        }
        case 3u: {
            if (v < 0.018) { return v * 4.5; }
            return 1.099 * pow(v, 0.45) - 0.099;
        }
        case 4u, 5u, 6u, 7u: { return sign(v) * pow(abs(v), 1.0 / power(tag)); }
        case 8u, 9u, 12u, 13u: {
            if (v <= controls.rows[11].w) { return log_toe(v); }
            return (log2(v - coefficient(4u).x) - coefficient(3u).x) / coefficient(2u).x;
        }
        case 10u: { return encode_pq(v); }
        default: { return v; }
    }
}

@fragment
fn fs_gamut_limiter(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = textureLoad(source, vec2<i32>(position.xy), 0);
    let bits = bitcast<vec3<u32>>(pixel.xyz) & vec3<u32>(0x7fffffffu);
    if (!(pixel.w > 0.0) || any(bits >= vec3<u32>(0x7f800000u))) { return pixel; }

    let tag = u32(controls.header.x);
    if (tag == 11u) {
        if (controls.header.y == 0.0) { return vec4<f32>(limit(pixel.xyz), pixel.w); }
        let light = rotate(rotate(decode_hlg(pixel.xyz), 0u), 1u);
        let limited = decode_hlg(limit(encode_hlg(light)));
        return vec4<f32>(finish_hlg(rotate(rotate(limited, 2u), 3u)), pixel.w);
    }
    let rgb = vec3<f32>(decode(pixel.x, tag), decode(pixel.y, tag), decode(pixel.z, tag));
    let limited = limit(rotate(rotate(rgb, 0u), 1u));
    let result = rotate(rotate(limited, 2u), 3u);
    return vec4<f32>(encode(result.x, tag), encode(result.y, tag), encode(result.z, tag), pixel.w);
}
