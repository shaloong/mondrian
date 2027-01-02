// Each column and row holds four independent squared-distance terms.
// Keep the integral part in two words until the radial period is removed.
struct AxisTerms {
    lo: vec4<u32>,
    hi: vec4<u32>,
    fraction: vec4<f32>,
}

struct Plasma {
    phase: vec4<f32>,
    weight: vec4<f32>,
    profile: vec4<u32>,
    depth: u32,
    operation: u32,
    width: u32,
    height: u32,
    bounds: vec4<u32>,
    edge: vec4<f32>,
    axes: array<AxisTerms>,
}

@group(0) @binding(1) var<storage, read> plasma: Plasma;

fn square_exceeds(k: u32, lo: u32, hi: u32) -> bool {
    let upper = multiply_high(k, k);
    return upper > hi || (upper == hi && k * k > lo);
}

// With N the integer sum and F the fractional sum, q = sqrt(N+F).
// Recover q-k as (N-k*k+F)/(q+k). Subtracting in float loses all phase
// on thin rasters, where q can reach tens of millions of periods.
fn radial_phase(lo: u32, hi: u32, fraction: f32, q: f32) -> f32 {
    var k = u32(q);
    if hi == 0u {
        // A float estimate in this range can overshoot floor(sqrt(N))
        // by at most one. A smaller integer works equally well.
        k = min(k, 65535u);
        if k * k > lo { k -= 1u; }
    } else {
        // Only very distant circles need the high word. Correct the seed
        // in integer space, including when the next float skips an integer.
        for (var i = 0u; i < 32u; i++) {
            if square_exceeds(k, lo, hi) {
                k -= 1u;
            } else if !square_exceeds(k + 1u, lo, hi) {
                k += 1u;
            } else {
                break;
            }
        }
    }
    if k == 0u { return q; }
    // The remainder is smaller than 2*k+1, so the low word suffices.
    return (f32(lo - k * k) + fraction) / (q + f32(k));
}

fn circle(kind: u32, lo: u32, hi: u32, fraction: f32) -> f32 {
    let q = sqrt(f32(hi) * 4294967296. + f32(lo) + fraction);
    if kind <= 2u {
        // Echo spacing is exactly the period of both rings and bands.
        let u = fract(2. * radial_phase(lo, hi, fraction, q));
        if kind == 1u { return 0.5 + 0.5 * cos(6.283185307179586 * u); }
        return 1. - abs(2. * u - 1.);
    }

    var sum = 0.;
    var norm = 0.;
    var weight = 1.;
    for (var tap = 0u; tap <= plasma.depth; tap++) {
        let r = 2. * q + f32(tap);
        if kind == 3u {
            sum += weight * exp(-r * r);
        } else {
            sum += weight / (1. + r * r);
        }
        norm += weight;
        weight *= 0.5;
    }
    return sum / norm;
}

fn combine_fields(v: vec4<f32>) -> f32 {
    let upper = max(max(v.x, v.y), max(v.z, v.w));
    let lower = min(min(v.x, v.y), min(v.z, v.w));
    switch plasma.operation {
        case 0u: { return dot(v, vec4(0.25)); }
        case 1u: { return upper; }
        case 2u: { return lower; }
        case 3u: { return upper - lower; }
        default: { return v.x * v.y * v.z * v.w; }
    }
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let p = vec2<u32>(position.xy);
    if any(p < plasma.bounds.xy) || any(p >= plasma.bounds.zw) {
        return vec4(0.);
    }
    // Both edges of a subpixel interval may fall in the same pixel.
    // The host supplied its exact integrated coverage at each end.
    let tail = select(vec2(1.), plasma.edge.zw, p + vec2(1u) == plasma.bounds.zw);
    let coverage = select(tail, plasma.edge.xy, p == plasma.bounds.xy);
    let x = plasma.axes[p.x];
    let y = plasma.axes[plasma.width + p.y];
    let lo = x.lo + y.lo;
    let hi = x.hi + y.hi + select(vec4(0u), vec4(1u), lo < x.lo);
    let fraction = x.fraction + y.fraction;
    var fields = vec4(0.);
    for (var i = 0u; i < 4u; i++) {
        if plasma.weight[i] > 0. {
            fields[i] = plasma.weight[i] * circle(plasma.profile[i], lo[i], hi[i], fraction[i]);
        }
    }
    // sin² about a half-turn zero retains tiny positive alpha.
    let turns = 2. * combine_fields(fields);
    let u = vec4(turns - round(turns)) + plasma.phase;
    let wave = sin(3.141592653589793 * (u - round(u)));
    let colour = wave * wave;
    return vec4(colour.rgb, colour.a * (coverage.x * coverage.y));
}
