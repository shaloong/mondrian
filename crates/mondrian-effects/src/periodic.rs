//! Q32 turns to signed Q30 sine, shared by radial distortion kernels.
use std::sync::LazyLock;

pub(crate) const QUARTER: u32 = 1 << 30;
pub(crate) const SEGMENTS: usize = 1 << 14;
// One quadrant. Linear interpolation bounds the error by step² / 8.
pub(crate) static SINE: LazyLock<Vec<u32>> = LazyLock::new(|| {
    (0..=SEGMENTS)
        .map(|i| {
            let angle = std::f64::consts::FRAC_PI_2 * i as f64 / SEGMENTS as f64;
            (angle.sin() * f64::from(QUARTER)).round() as u32
        })
        .collect()
});

pub(crate) fn sine(phase: u32) -> i32 {
    let mirror = if phase & QUARTER == 0 {
        phase
    } else {
        phase.wrapping_neg()
    };
    let t = mirror & (QUARTER * 2 - 1);
    let index = (t >> 16) as usize;
    let table = &*SINE;
    let a = table[index];
    let b = table[(index + 1).min(SEGMENTS)];
    let k = (u64::from(b - a) * u64::from(t & 65535) + 32768) >> 16;
    let value = (a + k as u32) as i32;
    if (phase as i32) < 0 {
        -value
    } else {
        value
    }
}
