// Quarter-wave table shared with periodic.rs.
fn wave(phase: u32, table: u32) -> i32 {
    let t = select(phase, 0u - phase, (phase & 0x40000000u) != 0u) & 0x7fffffffu;
    let index = t >> 16u;
    let a = data[table + index];
    let b = data[table + min(index + 1u, 16384u)];
    let fraction = t << 16u;
    let inc = multiply_high(b-a, fraction) + (((b-a) * fraction) >> 31u);
    let value = i32(a + inc);
    return select(value, -value, phase >= 0x80000000u);
}
