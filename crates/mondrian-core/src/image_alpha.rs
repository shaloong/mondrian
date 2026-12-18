//! Storage association and numeric alpha contracts shared by image execution.

use serde::{Deserialize, Serialize};

/// Exact relationship between RGB storage and the alpha channel.
///
/// Alpha is never color-managed. Coverage variants require alpha in `[0,1]`;
/// Float variants admit finite signed and greater-than-one values. Associated
/// RGB at alpha zero may carry emission and is not automatically transparent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorFrameAlpha {
    /// Independent RGB with normalized coverage alpha.
    StraightCoverage,
    /// Associated RGB with normalized coverage alpha, including emission.
    PremultipliedCoverage,
    /// Independent RGB with an unbounded finite Float alpha channel.
    StraightFloat,
    /// Associated RGB with an unbounded finite Float alpha channel.
    PremultipliedFloat,
    /// RGB is fully opaque and every alpha sample is exactly one.
    Opaque,
}

impl ColorFrameAlpha {
    /// Whether RGB samples are stored associated with alpha.
    pub const fn is_premultiplied(self) -> bool {
        matches!(self, Self::PremultipliedCoverage | Self::PremultipliedFloat)
    }

    /// Whether a straight RGB consumer can read the channels without division.
    pub const fn is_straight_compatible(self) -> bool {
        matches!(
            self,
            Self::StraightCoverage | Self::StraightFloat | Self::Opaque
        )
    }

    /// Whether the contract promises normalized coverage or opaque samples.
    pub const fn is_coverage(self) -> bool {
        matches!(
            self,
            Self::StraightCoverage | Self::PremultipliedCoverage | Self::Opaque
        )
    }

    /// Whether one alpha sample satisfies the declared numeric domain.
    #[inline]
    pub fn admits_alpha(self, alpha: f32) -> bool {
        match self {
            Self::StraightCoverage | Self::PremultipliedCoverage => admits_coverage(alpha),
            Self::StraightFloat | Self::PremultipliedFloat => alpha.is_finite(),
            Self::Opaque => alpha.to_bits() == 1.0f32.to_bits(),
        }
    }

    /// Whether all RGBA lanes are finite and every alpha is in this numeric domain.
    ///
    /// The caller owns extent checks and cancellation.
    pub fn admits_rgba_f32(self, pixels: &[[f32; 4]]) -> bool {
        match self {
            Self::Opaque => bounded_rgba::<true>(pixels),
            Self::StraightCoverage | Self::PremultipliedCoverage => bounded_rgba::<false>(pixels),
            Self::StraightFloat | Self::PremultipliedFloat => {
                crate::float_samples::all_finite(pixels.as_flattened())
            }
        }
    }

    /// Stable representation code for complete execution/artifact identities.
    pub const fn identity_code(self) -> u8 {
        match self {
            Self::StraightCoverage => 0,
            Self::PremultipliedCoverage => 1,
            Self::StraightFloat => 2,
            Self::PremultipliedFloat => 3,
            Self::Opaque => 4,
        }
    }

    /// Decode one current representation code; unknown schemas are refused.
    pub const fn from_identity_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::StraightCoverage),
            1 => Some(Self::PremultipliedCoverage),
            2 => Some(Self::StraightFloat),
            3 => Some(Self::PremultipliedFloat),
            4 => Some(Self::Opaque),
            _ => None,
        }
    }
}

#[inline]
fn admits_coverage(alpha: f32) -> bool {
    let bits = alpha.to_bits();
    // Positive IEEE binary32 encodings are ordered by value. Include negative
    // zero, while rejecting all other negative and nonfinite encodings.
    (bits <= 1.0f32.to_bits()) | (bits == (-0.0f32).to_bits())
}

fn bounded_rgba<const OPAQUE: bool>(pixels: &[[f32; 4]]) -> bool {
    #[cfg(target_arch = "x86_64")]
    if pixels.len() >= 8 && std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 is available to this process.
        return unsafe { bounded_rgba_avx2::<OPAQUE>(pixels) };
    }
    #[cfg(target_arch = "aarch64")]
    if pixels.len() >= 4 && std::arch::is_aarch64_feature_detected!("neon") {
        // SAFETY: NEON is available to this process.
        return unsafe { bounded_rgba_neon::<OPAQUE>(pixels) };
    }
    let alpha = if OPAQUE {
        ColorFrameAlpha::Opaque
    } else {
        ColorFrameAlpha::StraightCoverage
    };
    pixels.chunks(4096).all(|block| {
        crate::float_samples::all_finite(block.as_flattened())
            && block.iter().fold(true, |valid, pixel| valid & alpha.admits_alpha(pixel[3]))
    })
}

// Only normalized and opaque samples enter these kernels. Binary32 RGB
// magnitudes sort as unsigned integers. Strip RGB signs and retain the alpha
// sign so every negative nonzero coverage exceeds 1. Normalize -0 for
// coverage only. For opaque input XOR alpha with 1.0 and require zero.
// Per-lane maxima therefore preserve any violation, including NaN and Inf.
// Four independent accumulators avoid serializing every load on one maximum.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn bounded_rgba_avx2<const OPAQUE: bool>(pixels: &[[f32; 4]]) -> bool {
    use std::arch::x86_64::*;

    let max = i32::MAX;
    let one = 1.0f32.to_bits() as i32;
    let mask = _mm256_setr_epi32(max, max, max, -1, max, max, max, -1);
    let expected = _mm256_setr_epi32(0, 0, 0, one, 0, 0, 0, one);
    let negative_zero = _mm256_set1_epi32(i32::MIN);
    let rgb = f32::MAX.to_bits() as i32;
    let alpha = if OPAQUE { 0 } else { one };
    let limit = _mm256_setr_epi32(rgb, rgb, rgb, alpha, rgb, rgb, rgb, alpha);
    pixels.chunks(4096).all(|block| {
        let mut peaks = [_mm256_setzero_si256(); 4];
        let (groups, tail) = block.as_chunks::<8>();
        for group in groups {
            for (peak, pair) in peaks.iter_mut().zip(group.as_chunks::<2>().0) {
                // SAFETY: two complete RGBA pixels, no alignment required.
                let bits = unsafe { _mm256_loadu_si256(pair.as_ptr().cast()) };
                let values = if OPAQUE {
                    _mm256_xor_si256(bits, expected)
                } else {
                    _mm256_andnot_si256(_mm256_cmpeq_epi32(bits, negative_zero), bits)
                };
                *peak = _mm256_max_epu32(*peak, _mm256_and_si256(values, mask));
            }
        }
        let [a, b, c, d] = peaks;
        let peak = _mm256_max_epu32(_mm256_max_epu32(a, b), _mm256_max_epu32(c, d));
        let valid = _mm256_cmpeq_epi32(_mm256_max_epu32(peak, limit), limit);
        _mm256_movemask_epi8(valid) == -1 && bounded_tail::<OPAQUE>(tail)
    })
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn bounded_rgba_neon<const OPAQUE: bool>(pixels: &[[f32; 4]]) -> bool {
    use std::arch::aarch64::*;

    let one = 1.0f32.to_bits();
    let mask = vsetq_lane_u32::<3>(u32::MAX, vdupq_n_u32(i32::MAX as u32));
    let expected = vsetq_lane_u32::<3>(one, vdupq_n_u32(0));
    let negative_zero = vdupq_n_u32((-0.0f32).to_bits());
    let alpha = if OPAQUE { 0 } else { one };
    let limit = vsetq_lane_u32::<3>(alpha, vdupq_n_u32(f32::MAX.to_bits()));
    pixels.chunks(4096).all(|block| {
        let mut peaks = [vdupq_n_u32(0); 4];
        let (groups, tail) = block.as_chunks::<4>();
        for group in groups {
            for (peak, pixel) in peaks.iter_mut().zip(group) {
                // SAFETY: the pixel holds exactly four initialized 32-bit lanes.
                let bits = unsafe { vld1q_u32(pixel.as_ptr().cast()) };
                let values = if OPAQUE {
                    veorq_u32(bits, expected)
                } else {
                    vbicq_u32(bits, vceqq_u32(bits, negative_zero))
                };
                *peak = vmaxq_u32(*peak, vandq_u32(values, mask));
            }
        }
        let [a, b, c, d] = peaks;
        let peak = vmaxq_u32(vmaxq_u32(a, b), vmaxq_u32(c, d));
        vminvq_u32(vcleq_u32(peak, limit)) != 0 && bounded_tail::<OPAQUE>(tail)
    })
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
fn bounded_tail<const OPAQUE: bool>(pixels: &[[f32; 4]]) -> bool {
    let alpha = if OPAQUE {
        ColorFrameAlpha::Opaque
    } else {
        ColorFrameAlpha::StraightCoverage
    };
    pixels
        .iter()
        .all(|p| p.iter().all(|v| v.is_finite()) && alpha.admits_alpha(p[3]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgba_scan_matches_scalar_for_every_lane_and_partial_group() {
        use ColorFrameAlpha::*;
        let finite = [f32::MAX, -f32::MAX, -0.0, 1.0];
        let mut storage = [finite; 33];
        // Offset by one pixel and exercise full vectors, every accumulator
        // and all scalar tails. Include both signs of subnormal and NaN.
        for alpha in [
            StraightCoverage,
            PremultipliedCoverage,
            Opaque,
            StraightFloat,
            PremultipliedFloat,
        ] {
            for len in 0..storage.len() {
                let pixels = &mut storage[1..][..len];
                assert!(alpha.admits_rgba_f32(pixels));
                for index in 0..len {
                    for lane in 0..4 {
                        for bits in [
                            0,
                            0x8000_0000,
                            1,
                            0x8000_0001,
                            0x3f7f_ffff,
                            0x3f80_0001,
                            0x7f80_0000,
                            0xff80_0000,
                            0x7f80_0001,
                            0xffc0_1234,
                        ] {
                            pixels[index][lane] = f32::from_bits(bits);
                            let p = pixels[index];
                            let expected =
                                p.iter().all(|v| v.is_finite()) && alpha.admits_alpha(p[3]);
                            assert_eq!(
                                alpha.admits_rgba_f32(pixels),
                                expected,
                                "{alpha:?} len={len} index={index} lane={lane} bits={bits:x}"
                            );
                            pixels[index] = finite;
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn rgba_admission_preserves_finite_and_alpha_domains_across_blocks() {
        use ColorFrameAlpha::*;
        for alpha in [
            StraightCoverage,
            PremultipliedCoverage,
            StraightFloat,
            PremultipliedFloat,
            Opaque,
        ] {
            let valid = [f32::MIN, f32::MAX, -0.0, 1.0];
            // Cross the scan boundary and leave a partial final block.
            let mut pixels = vec![valid; 4097];
            assert!(alpha.admits_rgba_f32(&pixels));
            for index in [0, pixels.len() - 1] {
                for lane in 0..4 {
                    for sample in [
                        f32::NEG_INFINITY,
                        f32::INFINITY,
                        f32::NAN,
                        -f32::from_bits(1),
                        -0.0,
                        0.0,
                        f32::from_bits(1),
                        1.0,
                        1.25,
                    ] {
                        let expected = sample.is_finite()
                            && (lane != 3
                                || match alpha {
                                    StraightCoverage | PremultipliedCoverage => {
                                        (0.0..=1.0).contains(&sample)
                                    }
                                    StraightFloat | PremultipliedFloat => true,
                                    Opaque => sample == 1.0,
                                });
                        pixels[index][lane] = sample;
                        assert_eq!(
                            alpha.admits_rgba_f32(&pixels),
                            expected,
                            "{alpha:?} {lane} {sample:?}"
                        );
                        pixels[index] = valid;
                    }
                }
            }
        }
    }
}

/// Finite set of exact alpha formats admitted by an immutable execution contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ColorFrameAlphaFormats(u8);

impl ColorFrameAlphaFormats {
    /// No admitted representation.
    pub const NONE: Self = Self(0);
    /// Every current finite image-alpha representation.
    pub const ALL: Self = Self(0b1_1111);
    /// Normalized independent RGB, plus fully opaque RGB.
    pub const STRAIGHT_COVERAGE: Self = Self((1 << 0) | (1 << 4));
    /// Independent RGB with normalized or unbounded finite alpha, plus opaque RGB.
    pub const STRAIGHT_FLOAT: Self = Self((1 << 0) | (1 << 2) | (1 << 4));
    /// Exact association reports provided by a native Float image ABI.
    pub const FLOAT_OUTPUT: Self = Self((1 << 2) | (1 << 3) | (1 << 4));
    /// Build a set containing exactly one representation.
    pub const fn only(alpha: ColorFrameAlpha) -> Self {
        Self(1 << alpha.identity_code())
    }
    /// Whether this declaration admits one actual representation.
    pub const fn contains(self, alpha: ColorFrameAlpha) -> bool {
        self.0 & Self::only(alpha).0 != 0
    }
    /// Union of two representation declarations.
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
    /// Intersection of two declarations.
    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }
    /// Whether another contract admits every format declared here.
    pub const fn is_subset_of(self, other: Self) -> bool {
        self.0 & !other.0 == 0
    }
    /// Whether this declaration admits no actual representation.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
    /// Canonical current-schema bytes for signatures and artifact admission.
    pub const fn identity_code(self) -> u8 {
        self.0
    }
    /// Decode only declarations containing current canonical representation bits.
    pub const fn from_identity_code(code: u8) -> Option<Self> {
        if code & !Self::ALL.0 == 0 {
            Some(Self(code))
        } else {
            None
        }
    }
}
