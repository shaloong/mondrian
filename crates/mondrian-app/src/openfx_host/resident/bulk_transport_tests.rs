use super::*;

// The two-phase production path acquires this owner before native work.
// These bit-transport contracts exercise its fill/publication phase only.
fn materialize_native_output(
    source: &[u8],
    extent: mondrian_effects::EffectFrameExtent,
    format: mondrian_effects::EffectValueFormat,
    checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
) -> Result<EffectFloatFrame, OpenFxHostError> {
    let owner = NativeOutputAllocation::acquire(extent, &mut || Ok(()), reserve_native_output)?;
    super::materialize_native_output(source, owner, format, checkpoint)
}

use mondrian_core::ColorFrameAlpha;
use mondrian_effects::{
    EffectColorDomain, EffectFrameExtent, EffectValueFormat, EffectWorkingPrecision,
};

fn format(alpha: ColorFrameAlpha) -> EffectValueFormat {
    EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        alpha,
    )
}
fn bits(pixels: &[[f32; 4]]) -> Vec<[u32; 4]> {
    pixels.iter().map(|pixel| pixel.map(f32::to_bits)).collect()
}

#[test]
fn native_bulk_input_preserves_raw_native_float_bits_and_full_tail() {
    let signal = [
        [f32::MAX, -f32::MAX, f32::from_bits(1), -0.0],
        [-f32::from_bits(1), 16.0, -2.0, 1.5],
        [7.0, -3.0, 11.0, 0.0],
    ];
    let mut shared = vec![0; std::mem::size_of_val(&signal)];
    let mut calls = 0;
    copy_native_input(&mut shared, &signal, &mut || {
        calls += 1;
        Ok(())
    })
    .expect("complete raw transfer");
    let independent: Vec<u8> =
        signal.iter().flatten().flat_map(|value| value.to_ne_bytes()).collect();
    assert_eq!(shared, independent);
    assert_eq!(calls, 2, "one block plus completed-transfer checkpoint");
}

#[test]
fn native_bulk_input_refuses_length_and_never_copies_past_cancel_boundary() {
    let signal = vec![[0.25, -2.0, 8.0, 0.5]; FRAME_TRANSFER_PIXELS * 2 + 1];
    let length = signal.len() * 16;
    assert!(copy_native_input(&mut vec![0; length - 1], &signal, &mut || Ok(())).is_err());
    for stop_at in 1..=4 {
        let mut shared = vec![0xa5; length];
        let mut calls = 0;
        let result = copy_native_input(&mut shared, &signal, &mut || {
            calls += 1;
            if calls == stop_at {
                Err(OpenFxHostError::Canceled)
            } else {
                Ok(())
            }
        });
        assert!(matches!(result, Err(OpenFxHostError::Canceled)));
        assert_eq!(calls, stop_at);
        let copied = ((stop_at - 1) * FRAME_TRANSFER_BYTES).min(length);
        let raw: &[u8] = bytemuck::cast_slice(&signal);
        assert_eq!(&shared[..copied], &raw[..copied]);
        assert!(shared[copied..].iter().all(|byte| *byte == 0xa5));
    }
}

#[test]
fn bottom_up_blocks_preserve_columns_and_stop_before_the_next_chunk() {
    let source = *b"abcDEFghi";
    for chunk_bytes in [2, 4, 6, 9] {
        let mut copied = Vec::new();
        let mut checkpoints = 0;
        NativeOutputOrder::BottomUp
            .visit_blocks(
                &source,
                3,
                chunk_bytes,
                &mut || {
                    checkpoints += 1;
                    Ok(())
                },
                |block| copied.extend_from_slice(block),
            )
            .unwrap();
        assert_eq!(copied, b"ghiDEFabc");

        let mut calls = 0;
        let mut written = 0;
        for cancel_at in 1..=checkpoints {
            let error = NativeOutputOrder::BottomUp.visit_blocks(
                &source,
                3,
                chunk_bytes,
                &mut || {
                    calls += 1;
                    if calls == cancel_at {
                        Err(OpenFxHostError::Canceled)
                    } else {
                        Ok(())
                    }
                },
                |block| written += block.len(),
            );
            assert!(matches!(error, Err(OpenFxHostError::Canceled)));
            assert_eq!(calls, cancel_at);
            assert!(written <= (cancel_at - 1) * chunk_bytes);
            calls = 0;
            written = 0;
        }
    }
}

#[test]
fn native_bulk_output_retains_raw_finite_association_and_owns_independent_storage() {
    let pixels = [
        [f32::MAX, -f32::MAX, -0.0, -0.5],
        [f32::from_bits(1), -f32::from_bits(1), 16.0, 1.5],
        [7.0, -3.0, 11.0, 0.0],
    ];
    for alpha in [
        ColorFrameAlpha::StraightFloat,
        ColorFrameAlpha::PremultipliedFloat,
    ] {
        let expected = bits(&pixels);
        let mut shared: Vec<u8> = bytemuck::cast_slice(&pixels).to_vec();
        let frame = materialize_native_output(
            &shared,
            EffectFrameExtent::new(3, 1),
            format(alpha),
            &mut || Ok(()),
        )
        .expect("complete typed raw float output");
        assert_eq!(frame.alpha(), alpha);
        assert_eq!(bits(frame.pixels()), expected);
        shared.fill(0);
        assert_eq!(
            bits(frame.pixels()),
            expected,
            "next shared-frame work cannot overwrite the returned owner"
        );
    }
}

#[test]
fn native_bulk_opaque_output_canonicalizes_ignored_alpha_only() {
    let pixels = [
        [f32::MAX, -f32::MAX, -0.0, -0.5],
        [f32::from_bits(1), -f32::from_bits(1), 16.0, 1.5],
        [7.0, -3.0, 11.0, 0.0],
    ];
    let frame = materialize_native_output(
        bytemuck::cast_slice(&pixels),
        EffectFrameExtent::new(3, 1),
        format(ColorFrameAlpha::Opaque),
        &mut || Ok(()),
    )
    .expect("canonical opaque output");
    assert_eq!(frame.alpha(), ColorFrameAlpha::Opaque);
    for (actual, original) in frame.pixels().iter().zip(&pixels) {
        for lane in 0..3 {
            assert_eq!(actual[lane].to_bits(), original[lane].to_bits());
        }
        assert_eq!(actual[3].to_bits(), 1.0f32.to_bits());
    }
}

#[test]
fn native_bulk_output_accepts_unaligned_raw_source_without_borrowing_float_references() {
    let pixels = [[-0.0, f32::from_bits(1), f32::MAX, 1.5]];
    let mut raw = vec![0xff];
    raw.extend_from_slice(bytemuck::cast_slice(&pixels));
    let frame = materialize_native_output(
        &raw[1..],
        EffectFrameExtent::new(1, 1),
        format(ColorFrameAlpha::StraightFloat),
        &mut || Ok(()),
    )
    .expect("byte copy needs no foreign float alignment");
    assert_eq!(bits(frame.pixels()), bits(&pixels));
}

#[test]
fn native_bulk_output_preserves_foreign_boundary_shape_finite_and_alpha_refusals() {
    let extent = EffectFrameExtent::new(1, 1);
    let valid = [[0.25, -2.0, 8.0, 0.5]];
    for length in [0, 15, 17, 32] {
        assert!(materialize_native_output(
            &vec![0; length],
            extent,
            format(ColorFrameAlpha::StraightFloat),
            &mut || Ok(())
        )
        .is_err());
    }
    for lane in 0..4 {
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut samples = valid;
            samples[0][lane] = value;
            assert!(matches!(
                materialize_native_output(
                    bytemuck::cast_slice(&samples),
                    extent,
                    format(ColorFrameAlpha::StraightFloat),
                    &mut || Ok(())
                ),
                Err(OpenFxHostError::Frame(
                    mondrian_effects::EffectFloatFrameError::InvalidSample {
                        index: 0,
                        alpha: ColorFrameAlpha::StraightFloat
                    }
                ))
            ));
        }
    }
    for alpha in [
        ColorFrameAlpha::StraightCoverage,
        ColorFrameAlpha::PremultipliedCoverage,
    ] {
        for extended in [-0.5_f32, 1.5_f32] {
            let invalid = [[0.25, -2.0, 8.0, extended]];
            assert_eq!(
                std::mem::size_of_val(&invalid),
                16,
                "one raw Float32 RGBA pixel"
            );
            assert!(matches!(
                materialize_native_output(
                    bytemuck::cast_slice(&invalid),
                    extent,
                    format(alpha),
                    &mut || Ok(())
                ),
                Err(OpenFxHostError::Frame(
                    mondrian_effects::EffectFloatFrameError::InvalidSample { index: 0, .. }
                ))
            ));
        }
    }
    let wrong_precision = EffectValueFormat::new(
        EffectWorkingPrecision::NormalizedU8,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    assert!(matches!(
        materialize_native_output(
            bytemuck::cast_slice(&valid),
            extent,
            wrong_precision,
            &mut || Ok(())
        ),
        Err(OpenFxHostError::Frame(
            mondrian_effects::EffectFloatFrameError::WrongPrecision { .. }
        ))
    ));
}

#[test]
fn native_bulk_output_cancel_and_deadline_never_publish_partial_or_unvalidated_pixels() {
    let extent = EffectFrameExtent::new(1024, 129);
    let pixels = vec![[0.25, -2.0, 8.0, 0.5]; 1024 * 129];
    // Opaque also traverses three bounded canonical-A chunks. Exercise
    // every ordinary/opaque copy/admission/final-publication frontier.
    for (alpha, frontiers) in [
        (ColorFrameAlpha::StraightFloat, 9),
        (ColorFrameAlpha::Opaque, 12),
    ] {
        for stop_at in 1..=frontiers {
            let mut calls = 0;
            let result = materialize_native_output(
                bytemuck::cast_slice(&pixels),
                extent,
                format(alpha),
                &mut || {
                    calls += 1;
                    if calls != stop_at {
                        Ok(())
                    } else if matches!(stop_at, 3 | 7) {
                        Err(OpenFxHostError::DeadlineExceeded)
                    } else {
                        Err(OpenFxHostError::Canceled)
                    }
                },
            );
            if matches!(stop_at, 3 | 7) {
                assert!(matches!(result, Err(OpenFxHostError::DeadlineExceeded)));
            } else {
                assert!(matches!(result, Err(OpenFxHostError::Canceled)));
            }
            assert_eq!(calls, stop_at);
        }
        let frame = materialize_native_output(
            bytemuck::cast_slice(&pixels),
            extent,
            format(alpha),
            &mut || Ok(()),
        )
        .expect("complete tail through the same path");
        let expected = pixels
            .iter()
            .copied()
            .map(|mut pixel| {
                if alpha == ColorFrameAlpha::Opaque {
                    pixel[3] = 1.0;
                }
                pixel.map(f32::to_bits)
            })
            .collect::<Vec<_>>();
        assert_eq!(bits(frame.pixels()), expected);
    }
}
