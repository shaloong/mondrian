/// Deterministic 32-bit mix of the sample position and pattern index.
pub(crate) fn hash_u32(x: u32, y: u32, index: u32, salt: u32) -> u32 {
    let mut value = x
        .wrapping_mul(0x1b87_3593)
        .wrapping_add(y.wrapping_mul(0xcc9e_2d51))
        .wrapping_add(index.wrapping_mul(0x7feb_352d))
        .wrapping_add(salt);
    value ^= value >> 16;
    value = value.wrapping_mul(0x7feb_352d);
    value ^= value >> 15;
    value = value.wrapping_mul(0x846c_a68b);
    value ^= value >> 16;
    value
}
