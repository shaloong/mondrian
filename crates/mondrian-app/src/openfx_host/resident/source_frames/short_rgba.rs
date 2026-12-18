use super::quantize_short;
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;

pub(super) fn pack(destination: &mut [u16], source: &[[f32; 4]]) {
    debug_assert_eq!(destination.len(), source.len() * 4);
    #[cfg(target_arch = "x86_64")]
    {
        if source.len() >= 4 && std::arch::is_x86_feature_detected!("avx512f") {
            // SAFETY: Feature detection includes OS support for AVX-512 state.
            return unsafe { pack_avx512(destination, source) };
        }
        if source.len() >= 2 && std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: Feature detection includes OS support for AVX state.
            return unsafe { pack_avx2(destination, source) };
        }
        if source.len() >= 2 {
            // SAFETY: SSE2 is part of the x86-64 baseline.
            return unsafe { pack_sse2(destination, source) };
        }
    }
    #[cfg(target_arch = "aarch64")]
    if source.len() >= 2 && std::arch::is_aarch64_feature_detected!("neon") {
        // SAFETY: Runtime feature detection guarantees NEON support.
        return unsafe { pack_neon(destination, source) };
    }
    pack_scalar(destination, source);
}

fn pack_scalar(destination: &mut [u16], source: &[[f32; 4]]) {
    for (sample, target) in source.iter().flatten().zip(destination) {
        *target = quantize_short(*sample);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn pack_sse2(destination: &mut [u16], source: &[[f32; 4]]) {
    let (inputs, tail) = source.as_chunks::<2>();
    let (outputs, tail_output) = destination.as_chunks_mut::<8>();
    let zero = _mm_setzero_ps();
    let one = _mm_set1_ps(1.0);
    let half = _mm_set1_ps(0.5);
    let scale = _mm_set1_ps(f32::from(u16::MAX));
    let bias32 = _mm_set1_epi32(1 << 15);
    let bias16 = _mm_set1_epi16(i16::MIN);
    for (input, output) in inputs.iter().zip(outputs) {
        let quantize_biased = |pixel: &[f32; 4]| {
            // SAFETY: Each array contains four readable, possibly unaligned lanes.
            let values = unsafe { _mm_loadu_ps(pixel.as_ptr()) };
            let scaled = _mm_mul_ps(_mm_min_ps(_mm_max_ps(values, zero), one), scale);
            let lower = _mm_cvttps_epi32(scaled);
            let midpoint = _mm_add_ps(_mm_cvtepi32_ps(lower), half);
            let round_up = _mm_castps_si128(_mm_cmpge_ps(scaled, midpoint));
            _mm_sub_epi32(_mm_sub_epi32(lower, round_up), bias32)
        };
        // Shift into the signed range for PACKSSDW, then restore the unsigned bits.
        let packed = _mm_packs_epi32(quantize_biased(&input[0]), quantize_biased(&input[1]));
        // SAFETY: The output array holds eight unaligned u16 lanes.
        unsafe { _mm_storeu_si128(output.as_mut_ptr().cast(), _mm_xor_si128(packed, bias16)) };
    }
    pack_scalar(tail_output, tail);
}

/// Packs four interleaved RGBA pixels at a time. The caller detects AVX2.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn pack_avx2(destination: &mut [u16], source: &[[f32; 4]]) {
    let (inputs, tail) = source.as_chunks::<2>();
    let (outputs, tail_output) = destination.as_chunks_mut::<8>();
    debug_assert_eq!(inputs.len(), outputs.len());
    debug_assert_eq!(tail_output.len(), tail.len() * 4);

    let zero = _mm256_setzero_ps();
    let one = _mm256_set1_ps(1.0);
    let half = _mm256_set1_ps(0.5);
    let scale = _mm256_set1_ps(f32::from(u16::MAX));
    let quantize = |input: &[[f32; 4]; 2]| {
        // SAFETY: The input contains eight readable, possibly unaligned lanes.
        let values = unsafe { _mm256_loadu_ps(input.as_ptr().cast()) };
        // MAXPS picks its second operand for NaN, matching the scalar cast to zero.
        let scaled = _mm256_mul_ps(_mm256_min_ps(_mm256_max_ps(values, zero), one), scale);
        let lower = _mm256_cvttps_epi32(scaled);
        // lower + 0.5 is exact throughout this range. Comparing against that
        // midpoint reproduces the scalar tie-away rule even one ULP below it.
        let midpoint = _mm256_add_ps(_mm256_cvtepi32_ps(lower), half);
        let round_up = _mm256_castps_si256(_mm256_cmp_ps::<_CMP_GE_OQ>(scaled, midpoint));
        _mm256_sub_epi32(lower, round_up)
    };
    let (input_pairs, last_input) = inputs.as_chunks::<2>();
    let (output_pairs, last_output) = outputs.as_chunks_mut::<2>();
    for (input, output) in input_pairs.iter().zip(output_pairs) {
        let packed = _mm256_packus_epi32(quantize(&input[0]), quantize(&input[1]));
        // VPACKUSDW packs within each 128-bit lane, so restore pixel order
        // from [0, 2, 1, 3] to [0, 1, 2, 3] before storing.
        let packed = _mm256_permute4x64_epi64::<0xd8>(packed);
        // SAFETY: Exactly thirty-two bytes fit the borrowed pair of output arrays.
        unsafe { _mm256_storeu_si256(output.as_mut_ptr().cast(), packed) };
    }
    if let ([input], [output]) = (last_input, last_output) {
        let rounded = quantize(input);
        let packed = _mm_packus_epi32(
            _mm256_castsi256_si128(rounded),
            _mm256_extracti128_si256::<1>(rounded),
        );
        // SAFETY: Exactly sixteen bytes fit the borrowed eight-lane output.
        unsafe { _mm_storeu_si128(output.as_mut_ptr().cast(), packed) };
    }
    pack_scalar(tail_output, tail);
}

/// Packs four interleaved RGBA pixels with a single narrowing store.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn pack_avx512(destination: &mut [u16], source: &[[f32; 4]]) {
    let (inputs, tail) = source.as_chunks::<4>();
    let (outputs, tail_output) = destination.as_chunks_mut::<16>();
    let zero = _mm512_setzero_ps();
    let one = _mm512_set1_ps(1.0);
    let half = _mm512_set1_ps(0.5);
    let scale = _mm512_set1_ps(f32::from(u16::MAX));
    let step = _mm512_set1_epi32(1);
    for (input, output) in inputs.iter().zip(outputs) {
        // SAFETY: The input array contains sixteen readable, possibly unaligned lanes.
        let values = unsafe { _mm512_loadu_ps(input.as_ptr().cast()) };
        let scaled = _mm512_mul_ps(_mm512_min_ps(_mm512_max_ps(values, zero), one), scale);
        let lower = _mm512_cvttps_epi32(scaled);
        let midpoint = _mm512_add_ps(_mm512_cvtepi32_ps(lower), half);
        let round_up = _mm512_cmp_ps_mask::<_CMP_GE_OQ>(scaled, midpoint);
        let rounded = _mm512_mask_add_epi32(lower, round_up, lower, step);
        let packed = _mm512_cvtusepi32_epi16(rounded);
        // SAFETY: Exactly thirty-two bytes fit the borrowed sixteen-lane output.
        unsafe { _mm256_storeu_si256(output.as_mut_ptr().cast(), packed) };
    }
    pack_scalar(tail_output, tail);
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn pack_neon(destination: &mut [u16], source: &[[f32; 4]]) {
    use std::arch::aarch64::*;

    let (inputs, tail) = source.as_chunks::<2>();
    let (outputs, tail_output) = destination.as_chunks_mut::<8>();
    let zero = vdupq_n_f32(0.0);
    let one = vdupq_n_f32(1.0);
    let scale = vdupq_n_f32(f32::from(u16::MAX));
    for (input, output) in inputs.iter().zip(outputs) {
        let quantize = |pixel: &[f32; 4]| {
            // SAFETY: The input contains four readable lanes.
            let values = unsafe { vld1q_f32(pixel.as_ptr()) };
            // An ordered comparison maps all NaNs and negative lanes to zero.
            let positive = vbslq_f32(vcgtq_f32(values, zero), values, zero);
            vcvtaq_u32_f32(vmulq_f32(vminq_f32(positive, one), scale))
        };
        let packed = vmovn_high_u32(vmovn_u32(quantize(&input[0])), quantize(&input[1]));
        // SAFETY: Exactly eight lanes fit the output array.
        unsafe { vst1q_u16(output.as_mut_ptr(), packed) };
    }
    pack_scalar(tail_output, tail);
}

#[cfg(test)]
pub(super) fn assert_supported_kernels_match(source: &[[f32; 4]], expected: &[u16]) {
    type Kernel = unsafe fn(&mut [u16], &[[f32; 4]]);
    let mut kernels: Vec<(&str, Kernel)> = vec![("scalar", pack_scalar)];
    #[cfg(target_arch = "x86_64")]
    {
        kernels.push(("SSE2", pack_sse2));
        if std::arch::is_x86_feature_detected!("avx2") {
            kernels.push(("AVX2", pack_avx2));
        }
        if std::arch::is_x86_feature_detected!("avx512f") {
            kernels.push(("AVX-512F", pack_avx512));
        }
    }
    #[cfg(target_arch = "aarch64")]
    if std::arch::is_aarch64_feature_detected!("neon") {
        kernels.push(("NEON", pack_neon));
    }
    for (name, kernel) in kernels {
        let mut destination = vec![17; expected.len() + 2];
        // SAFETY: Each kernel's target feature is available on this CPU.
        unsafe { kernel(&mut destination[1..1 + expected.len()], source) };
        assert_eq!(&destination[1..1 + expected.len()], expected, "{name}");
        assert_eq!(destination[0], 17, "{name}");
        assert_eq!(destination[expected.len() + 1], 17, "{name}");
    }
}
