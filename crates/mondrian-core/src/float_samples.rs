//! Allocation-free finite-sample scan for CPU Float32 storage.

use std::sync::OnceLock;

type Scan = unsafe fn(&[f32]) -> bool;

const EXPONENT: i32 = 0x7f80_0000;
static SCAN: OnceLock<Scan> = OnceLock::new();

fn scalar(samples: &[f32]) -> bool {
    samples.iter().all(|sample| sample.is_finite())
}

/// Return whether every Float32 sample is finite, without changing its bits.
pub fn all_finite(samples: &[f32]) -> bool {
    if samples.len() < 16 {
        return scalar(samples);
    }
    // SAFETY: Runtime dispatch only selects instruction sets available to this process.
    unsafe { SCAN.get_or_init(select)(samples) }
}

/// Select the SIMD implementation during preparation, outside realtime work.
pub fn prepare_realtime_scan() {
    SCAN.get_or_init(select);
}

/// Check samples without initializing dispatch or waiting for another thread.
pub fn all_finite_realtime(samples: &[f32]) -> bool {
    if samples.len() >= 16
        && let Some(&scan) = SCAN.get()
    {
        // SAFETY: The prepared implementation only uses available CPU features.
        return unsafe { scan(samples) };
    }
    scalar(samples)
}

fn select() -> Scan {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx512f") {
            return x86::avx512;
        }
        if std::arch::is_x86_feature_detected!("avx2") {
            return x86::avx2;
        }
        x86::sse2
    }
    #[cfg(target_arch = "aarch64")]
    {
        if std::arch::is_aarch64_feature_detected!("neon") {
            return neon;
        }
        scalar
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    scalar
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use super::{scalar, EXPONENT};
    use std::arch::x86_64::*;

    #[target_feature(enable = "sse2")]
    pub(super) unsafe fn sse2(samples: &[f32]) -> bool {
        let mask = _mm_set1_epi32(EXPONENT);
        let (vectors, tail) = samples.as_chunks::<4>();
        for vector in vectors {
            // SAFETY: Each input array holds a complete unaligned vector.
            let bits = unsafe { _mm_loadu_si128(vector.as_ptr().cast()) };
            if _mm_movemask_epi8(_mm_cmpeq_epi32(_mm_and_si128(bits, mask), mask)) != 0 {
                return false;
            }
        }
        scalar(tail)
    }

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn avx2(samples: &[f32]) -> bool {
        let mask = _mm256_set1_epi32(EXPONENT);
        let (groups, remainder) = samples.as_chunks::<16>();
        for group in groups {
            let invalid = |offset| {
                // SAFETY: Each offset starts a full unaligned vector in the group.
                let bits = unsafe { _mm256_loadu_si256(group.as_ptr().add(offset).cast()) };
                _mm256_cmpeq_epi32(_mm256_and_si256(bits, mask), mask)
            };
            if _mm256_movemask_epi8(_mm256_or_si256(invalid(0), invalid(8))) != 0 {
                return false;
            }
        }
        let (vectors, tail) = remainder.as_chunks::<8>();
        for vector in vectors {
            // SAFETY: Each input array holds a complete unaligned vector.
            let bits = unsafe { _mm256_loadu_si256(vector.as_ptr().cast()) };
            if _mm256_movemask_epi8(_mm256_cmpeq_epi32(_mm256_and_si256(bits, mask), mask)) != 0 {
                return false;
            }
        }
        scalar(tail)
    }

    #[target_feature(enable = "avx512f")]
    pub(super) unsafe fn avx512(samples: &[f32]) -> bool {
        let mask = _mm512_set1_epi32(EXPONENT);
        let (vectors, tail) = samples.as_chunks::<16>();
        for vector in vectors {
            // SAFETY: Each input array holds a complete unaligned vector.
            let bits = unsafe { _mm512_loadu_si512(vector.as_ptr().cast()) };
            if _mm512_cmpeq_epi32_mask(_mm512_and_si512(bits, mask), mask) != 0 {
                return false;
            }
        }
        scalar(tail)
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn neon(samples: &[f32]) -> bool {
    use std::arch::aarch64::*;

    let mask = vdupq_n_u32(EXPONENT as u32);
    let (groups, remainder) = samples.as_chunks::<16>();
    for group in groups {
        let invalid = |offset| {
            // SAFETY: Each offset starts a full unaligned vector in the group.
            let values = unsafe { vld1q_f32(group.as_ptr().add(offset)) };
            vceqq_u32(vandq_u32(vreinterpretq_u32_f32(values), mask), mask)
        };
        let first = vorrq_u32(invalid(0), invalid(4));
        let second = vorrq_u32(invalid(8), invalid(12));
        if vmaxvq_u32(vorrq_u32(first, second)) != 0 {
            return false;
        }
    }
    let (vectors, tail) = remainder.as_chunks::<4>();
    for vector in vectors {
        // SAFETY: Each input array holds a complete unaligned vector.
        let values = unsafe { vld1q_f32(vector.as_ptr()) };
        let bits = vreinterpretq_u32_f32(values);
        if vmaxvq_u32(vceqq_u32(vandq_u32(bits, mask), mask)) != 0 {
            return false;
        }
    }
    scalar(tail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_match_scalar_for_every_supported_vector_and_tail() {
        prepare_realtime_scan();
        let mut scans = vec![scalar as Scan, select()];
        #[cfg(target_arch = "x86_64")]
        {
            scans.push(x86::sse2);
            if std::arch::is_x86_feature_detected!("avx2") {
                scans.push(x86::avx2);
            }
            if std::arch::is_x86_feature_detected!("avx512f") {
                scans.push(x86::avx512);
            }
        }
        #[cfg(target_arch = "aarch64")]
        if std::arch::is_aarch64_feature_detected!("neon") {
            scans.push(neon);
        }

        #[repr(align(64))]
        struct Aligned([f32; 98]);
        // Offset by one lane and exercise multiple batches. Alternating exponent
        // bits make OR-ing raw samples before classification incorrect.
        let mut storage = Aligned(std::array::from_fn(|index| {
            f32::from_bits(if index % 2 == 0 {
                0x5500_0000
            } else {
                0x2a80_0000
            })
        }));
        let data = &mut storage.0[1..];
        data[..4].copy_from_slice(&[f32::MAX, f32::MIN, -0.0, f32::from_bits(1)]);
        let check = |data: &[f32]| {
            assert_eq!(all_finite_realtime(data), scalar(data));
            for scan in &scans {
                // SAFETY: All selected test functions are supported above.
                assert_eq!(unsafe { scan(data) }, scalar(data));
            }
        };
        for len in 0..=data.len() {
            check(&data[..len]);
            for index in 0..len {
                let original = data[index];
                for invalid in [
                    f32::INFINITY,
                    f32::NEG_INFINITY,
                    f32::NAN,
                    f32::from_bits(0x7f80_0001),
                ] {
                    data[index] = invalid;
                    check(&data[..len]);
                }
                data[index] = original;
            }
        }
    }
}
