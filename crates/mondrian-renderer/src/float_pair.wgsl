// Compensated Float32 scalars. Pair.x stores the rounded leading value
// and Pair.y the small residual. Inputs are finite and normalized into the
// operating range by the calling transfer or reduction.
alias Pair = vec2<f32>;
const LN_2 = Pair(0.6931471825, -1.904654323e-9);

fn round32(x: f32) -> f32 {
    let bits = bitcast<u32>(x);
    return bitcast<f32>(select(bits, 0x7fc00000u, (bits & 0x7fffffffu) > 0x7f800000u));
}

// Keep residuals observable at binary32 precision. Reassociation on DX12
// can erase a low term, shifting a gamut transfer by one ULP before an
// inverse matrix amplifies the error near black.
// The two terms are ordered by magnitude for FastTwoSum.
fn sum(a: f32, b: f32) -> Pair {
    let larger = abs(a) >= abs(b);
    let s = round32(a + b);
    let z = round32(s - select(b, a, larger));
    return Pair(s, round32(select(a, b, larger) - z));
}

fn add_pair(a: Pair, b: Pair) -> Pair {
    let s = sum(a.x, b.x);
    return sum(s.x, round32(s.y + round32(a.y + b.y)));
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
    let f = round32(e + round32(ah * bl));
    let g = round32(f + round32(al * bh));
    return Pair(p, round32(g + round32(al * bl)));
}

fn mul_pair(a: Pair, b: Pair) -> Pair {
    let p = product(a.x, b.x);
    return sum(p.x, round32(p.y + round32(a.x * b.y + a.y * b.x)));
}

fn div_pair(a: Pair, b: Pair) -> Pair {
    let q = round32(a.x / b.x);
    let p = product(q, b.x);
    let residual = round32(round32(a.y - p.y) - round32(q * b.y));
    let r = round32(round32(a.x - p.x) + residual);
    return sum(q, round32(r / b.x));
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
