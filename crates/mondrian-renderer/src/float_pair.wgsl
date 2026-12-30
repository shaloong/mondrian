// Compensated Float32 scalars. Pair.x stores the rounded leading value
// and Pair.y the small residual. Inputs are finite and normalized into the
// operating range by the calling transfer or reduction.
alias Pair = vec2<f32>;
const LN_2 = Pair(0.6931471825, -1.904654323e-9);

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
