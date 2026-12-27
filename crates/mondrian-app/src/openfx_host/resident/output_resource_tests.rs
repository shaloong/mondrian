use super::*;
use mondrian_core::ColorFrameAlpha;
use mondrian_effects::{
    EffectColorDomain, EffectFrameExtent, EffectProcessorHostResourceRefusal, EffectValueFormat,
    EffectWorkingPrecision,
};

fn refused_reservation(
    pixels: &mut Vec<[f32; 4]>,
    _: usize,
) -> Result<(), std::collections::TryReserveError> {
    // Deterministic capacity overflow, not artificial allocator pressure or
    // a product fault flag; no bytes or native action are needed to fail.
    pixels.try_reserve_exact(usize::MAX)
}

#[test]
fn output_reservation_is_typed_and_checks_owner_before_and_after_allocation() {
    let extent = EffectFrameExtent::new(3, 2);
    let mut polls = 0;
    let result = NativeOutputAllocation::acquire(
        extent,
        &mut || {
            polls += 1;
            Ok(())
        },
        refused_reservation,
    );
    assert!(matches!(
        result,
        Err(OpenFxHostError::HostResourceRefused(
            EffectProcessorHostResourceRefusal::OutputAllocation { required_bytes: 96 }
        ))
    ));
    assert_eq!(polls, 2);
    for reason in [false, true] {
        let mut polls = 0;
        let result = NativeOutputAllocation::acquire(
            extent,
            &mut || {
                polls += 1;
                if polls == 2 {
                    if reason {
                        Err(OpenFxHostError::DeadlineExceeded)
                    } else {
                        Err(OpenFxHostError::Canceled)
                    }
                } else {
                    Ok(())
                }
            },
            refused_reservation,
        );
        if reason {
            assert!(matches!(result, Err(OpenFxHostError::DeadlineExceeded)));
        } else {
            assert!(matches!(result, Err(OpenFxHostError::Canceled)));
        }
    }
    let mut allocator_called = false;
    let result = NativeOutputAllocation::acquire(
        extent,
        &mut || Err(OpenFxHostError::Canceled),
        |pixels, count| {
            allocator_called = true;
            reserve_native_output(pixels, count)
        },
    );
    assert!(matches!(result, Err(OpenFxHostError::Canceled)));
    assert!(!allocator_called);
}

#[test]
fn completed_output_uses_the_pre_admitted_owner_without_a_second_raster_allocation() {
    let extent = EffectFrameExtent::new(2, 1);
    let owner = NativeOutputAllocation::acquire(extent, &mut || Ok(()), reserve_native_output)
        .expect("empty admitted owner");
    let pointer = owner.pixels.as_ptr();
    let capacity = owner.pixels.capacity();
    let signal = [
        [f32::MAX, -0.0, f32::from_bits(1), -0.5],
        [7.0, -3.0, 11.0, 0.0],
    ];
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::PremultipliedFloat,
    );
    let frame =
        materialize_native_output(bytemuck::cast_slice(&signal), owner, format, &mut || Ok(()))
            .expect("one same owner through publication");
    assert_eq!(frame.pixels().as_ptr(), pointer);
    assert!(capacity >= frame.len());
    let actual: Vec<[u32; 4]> =
        frame.pixels().iter().map(|sample| sample.map(f32::to_bits)).collect();
    assert_eq!(actual, signal.map(|sample| sample.map(f32::to_bits)));
}

#[test]
fn output_page_preparation_is_bounded_and_does_not_publish_samples() {
    let extent = EffectFrameExtent::new(4097, 32);
    let mut owner = NativeOutputAllocation::acquire(extent, &mut || Ok(()), reserve_native_output)
        .expect("private complete allocation");
    let original = owner.pixels.as_ptr();
    let count = owner.count;
    let mut remaining = owner.bytes;
    while remaining != 0 {
        let prepared = remaining.min(FRAME_TRANSFER_BYTES);
        assert_eq!(owner.prepare_next_pages(), Some(prepared));
        assert!(owner.pixels.is_empty());
        assert_eq!(owner.pixels.as_ptr(), original);
        remaining -= prepared;
    }
    assert_eq!(owner.prepare_next_pages(), None);
    let signal = vec![[-1.0, 0.5, 2.0, 0.75]; count];
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::PremultipliedFloat,
    );
    let frame =
        materialize_native_output(bytemuck::cast_slice(&signal), owner, format, &mut || Ok(()))
            .expect("normal copy and publication");
    assert_eq!(frame.pixels(), signal);
    assert_eq!(frame.pixels().as_ptr(), original);
}

#[test]
fn oversized_output_owner_is_refused_against_actual_capacity_before_native_work() {
    let extent = EffectFrameExtent::new(3, 2);
    let mut actual_capacity = 0;
    let result = NativeOutputAllocation::acquire(extent, &mut || Ok(()), |pixels, count| {
        pixels.try_reserve_exact(count + 1)?;
        actual_capacity = pixels.capacity();
        Ok(())
    });
    assert!(
        matches!(result, Err(OpenFxHostError::HostResourceRefused(EffectProcessorHostResourceRefusal::OutputCapacity { required_bytes, admitted_bytes: 96 })) if required_bytes == actual_capacity * 16)
    );
    assert!(actual_capacity > 6);
}

#[test]
#[ignore = "requires a fresh pinned MONDRIAN_OPENFX_TEST_HELPER and official Basic MONDRIAN_OPENFX_REFERENCE_BINARY"]
fn supervised_output_refusal_keeps_actual_worker_and_never_advances_request_or_native_frame() {
    const TEST: &str = "openfx_host::resident::output_resource_tests::supervised_output_refusal_keeps_actual_worker_and_never_advances_request_or_native_frame";
    if !super::super::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let helper = PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").expect("pinned product worker"),
    );
    let binary = PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_REFERENCE_BINARY").expect("official Basic"),
    );
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary)
        .expect("actual independent binary inspection");
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightFloat,
    );
    let input = EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(1, 1),
        format,
        mondrian_core::ImageSampling::UNIT_SQUARE,
        vec![[0.25, 0.5, 0.75, 0.5]],
    )
    .expect("input signal");
    let mut session = OpenFxFilterSession::prepare(
        &helper,
        &inspection,
        "uk.co.thefoundry.BasicGainPlugin",
        1,
        1,
        format,
        mondrian_effects::EffectProjectGeometry::new(
            1,
            1,
            mondrian_core::SampleAspectRatio::SQUARE,
        )
        .expect("explicit owner project geometry"),
        &mut || Ok(()),
    )
    .expect("actual owned worker");
    let worker = session.worker_process_id();
    session.viewport.as_mut().unwrap().mapping[..session.frame_bytes].fill(0xa5);
    let timing = OpenFxRenderTiming {
        frame: 0.0,
        frame_rate: 24.0,
        first_frame: 0.0,
        last_frame: 24.0,
    };
    let parameters = BTreeMap::from([(
        "scale".to_owned(),
        OpenFxParameterBinding::constant(OpenFxParameterValue::Double(1.0)),
    )]);
    for _ in 0..4 {
        let result = session.render_with_output_reservation(
            &timing,
            &parameters,
            &input,
            &mut || Ok(()),
            refused_reservation,
        );
        assert!(matches!(
            result,
            Err(OpenFxHostError::HostResourceRefused(
                EffectProcessorHostResourceRefusal::OutputAllocation { required_bytes: 16 }
            ))
        ));
        assert_eq!(session.sequence, 0, "no native request serial was issued");
        assert!(
            session.viewport.as_ref().unwrap().mapping[..session.frame_bytes]
                .iter()
                .all(|byte| *byte == 0xa5),
            "no shared input or native parameter/render work occurred"
        );
        assert_eq!(session.worker_process_id(), worker);
        assert_eq!(session.process.state, ProcessState::Running);
        assert!(session.process.child.try_wait().expect("observe actual worker").is_none());
    }
    let result = session.render_with_output_reservation(
        &timing,
        &parameters,
        &input,
        &mut || Ok(()),
        |pixels, count| reserve_native_output(pixels, count + 1),
    );
    assert!(matches!(
        result,
        Err(OpenFxHostError::HostResourceRefused(
            EffectProcessorHostResourceRefusal::OutputCapacity { admitted_bytes: 16, .. }
        ))
    ));
    assert_eq!(session.sequence, 0);
    assert!(
        session.viewport.as_ref().unwrap().mapping[..session.frame_bytes]
            .iter()
            .all(|byte| *byte == 0xa5)
    );
    assert!(session
        .process
        .child
        .try_wait()
        .expect("oversized owner did not retire actual worker")
        .is_none());
    let output = session
        .render(&timing, &parameters, &input, &mut || Ok(()))
        .expect("first native invocation after allocator recovery");
    assert_eq!(session.sequence, 1);
    assert_eq!(session.worker_process_id(), worker);
    assert_eq!(output.pixels(), input.pixels());
    session.shutdown().expect("same owner destroys/reaps worker");
}
