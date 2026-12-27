use super::*;
use crate::{
    EffectColorDomain, EffectFloatFrame, EffectImageSupport, EffectValueFormat,
    EffectWorkingPrecision,
};
use mondrian_core::{ColorFrameAlpha, ImageSampling, TimelineTime};

fn format() -> EffectValueFormat {
    EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::PremultipliedFloat,
    )
}

fn request(region: EffectProcessorInputRegion) -> EffectProcessorInputRequest {
    EffectProcessorInputRequest {
        time: TimelineTime::new(-7, 24).unwrap(),
        frame_extent: EffectFrameExtent::new(3, 2),
        region,
        format: format(),
        sampling: ImageSampling::UNIT_SQUARE,
        deadline: std::time::Instant::now() + std::time::Duration::from_secs(5),
    }
}

fn image() -> EffectFloatImage {
    let mut pixels = Vec::with_capacity(27);
    for i in 0..20 {
        let v = i as f32;
        pixels.push([v, -v, 2. * v, 1.5]);
    }
    EffectFloatImage::from_frame(
        EffectFloatFrame::from_pixels(
            EffectFrameExtent::new(4, 5),
            format(),
            ImageSampling::UNIT_SQUARE,
            pixels,
        )
        .unwrap(),
        [-3, -5],
    )
    .unwrap()
    .with_support(
        EffectImageSupport::new([-1.875, 3.125, -0.125, 5.875], [-2, 3, 0, 6], [0, 2]).unwrap(),
    )
    .unwrap()
}

#[test]
fn complete_and_regional_inputs_move_one_allocation_and_charge_spare_capacity() {
    for region in [
        EffectProcessorInputRegion::FullFrame,
        EffectProcessorInputRegion::PixelBounds { min: [-2, -4], max: [0, -1] },
    ] {
        let value = image();
        let layout = value.layout();
        let pointer = value.image().unwrap().0.pixels().as_ptr();
        let bytes = value.retained_bytes();
        assert!(bytes > layout.pixel_bytes());
        let demand = request(region);
        let work = ProducerImageInput::new(ProducerValue::Image(value), demand, 91).unwrap();
        assert_eq!(work.retained_source_bytes(), bytes);
        let metadata = work.image();
        assert_eq!(metadata.time, demand.time);
        assert_eq!(metadata.extent, EffectFrameExtent::new(4, 5));
        assert_eq!(metadata.origin, [-3, -5]);
        assert_eq!(
            metadata.support,
            EffectProcessorInputSupport::Producer(layout.support().unwrap())
        );
        let tile = work.into_tile(&mut EffectProcessorControl::uncancelled()).unwrap();
        assert_eq!(tile.pixels().as_ptr(), pointer);
        assert_eq!(tile.retained_bytes(), bytes);
        assert_eq!(tile.frame_seed(), 91);
        assert_eq!(tile.time(), demand.time);
        assert_eq!(tile.format(), format());
        assert_eq!(tile.sampling(), ImageSampling::UNIT_SQUARE);
        let indices: Vec<_> = if matches!(region, EffectProcessorInputRegion::FullFrame) {
            (0..20).collect()
        } else {
            vec![5, 6, 9, 10, 13, 14]
        };
        let expected: Vec<_> = indices
            .into_iter()
            .map(|i| {
                let v = i as f32;
                [v, -v, 2. * v, 1.5]
            })
            .collect();
        assert_eq!(tile.pixels(), expected);
    }
}

#[test]
fn regional_producer_moves_an_exact_tile_with_full_image_metadata() {
    let layout = image().layout();
    let request = request(EffectProcessorInputRegion::PixelBounds { min: [-2, -4], max: [0, -1] });
    let region = EffectFrameExtent::new(2, 3);
    let samples = vec![[0.25, -0.5, 2.0, 1.5]; 6];
    let frame = || {
        EffectFloatFrame::from_pixels(region, layout.format(), layout.sampling(), samples.clone())
            .unwrap()
    };
    let valid = frame();
    let pointer = valid.pixels().as_ptr();
    let bytes = valid.retained_bytes();
    let work = ProducerImageInput::new(ProducerValue::Region(layout, valid), request, 23).unwrap();
    let image = work.image();
    assert_eq!((image.extent, image.origin), layout.raster().unwrap());
    assert_eq!(
        image.support,
        EffectProcessorInputSupport::Producer(layout.support().unwrap())
    );
    assert_eq!(image.roi, EffectPixelRoi::new(1, 1, 2, 3));
    assert_eq!(work.retained_source_bytes(), bytes);
    let tile = work.into_tile(&mut EffectProcessorControl::uncancelled()).unwrap();
    assert_eq!(tile.pixels().as_ptr(), pointer);
    assert_eq!(tile.pixels(), &samples);
    assert_eq!(tile.roi(), image.roi);

    let wrong = EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(3, 2),
        layout.format(),
        layout.sampling(),
        samples,
    )
    .unwrap();
    assert!(PreparedEffectProcessorInput::from_producer_region(
        layout,
        wrong,
        request,
        23,
        &mut |_| panic!("invalid pixels cannot allocate work"),
    )
    .is_err());
}

#[test]
fn owned_image_disjoint_from_request_releases_pixels_before_work_admission() {
    let value = image();
    let layout = value.layout();
    let request = request(EffectProcessorInputRegion::PixelBounds { min: [0, 0], max: [8, 8] });
    let prepared =
        PreparedEffectProcessorInput::from_producer_image(value, request, 0, &mut |bytes| {
            assert_eq!(bytes, std::mem::size_of::<ProducerImageInput>());
            Ok(())
        })
        .unwrap();
    let image = prepared.image().unwrap();
    assert_eq!((image.extent, image.origin), layout.raster().unwrap());
    assert_eq!(
        image.support,
        EffectProcessorInputSupport::Producer(layout.support().unwrap())
    );
    assert!(image.roi.is_empty());
}

#[test]
fn metadata_only_input_has_real_support_without_pixel_work_or_backing() {
    let layout = image().layout();
    let demand = request(EffectProcessorInputRegion::PixelBounds { min: [0, 0], max: [0, 0] });
    let work = ProducerImageInput::new(ProducerValue::Layout(layout), demand, 7).unwrap();
    assert_eq!(work.retained_source_bytes(), 0);
    assert_eq!(
        work.image().support,
        EffectProcessorInputSupport::Producer(layout.support().unwrap())
    );
    let tile = work.into_tile(&mut EffectProcessorControl::uncancelled()).unwrap();
    assert!(tile.roi().is_empty() && tile.pixels().is_empty());
    assert_eq!(tile.retained_bytes(), 0);
    assert_eq!(tile.frame_extent(), layout.raster().unwrap().0);
}

#[test]
fn known_empty_producer_preserves_its_domain_and_never_becomes_unknown_absence() {
    let support = EffectImageSupport::new([0.5, 0.5, 0.5, 1.5], [0, 0, 0, 2], [0, 3]).unwrap();
    let value = EffectFloatImage::empty(format(), ImageSampling::UNIT_SQUARE)
        .unwrap()
        .with_support(support)
        .unwrap();
    let work = ProducerImageInput::new(
        ProducerValue::Image(value),
        request(EffectProcessorInputRegion::FullFrame),
        0,
    )
    .unwrap();
    assert_eq!(
        work.image().support,
        EffectProcessorInputSupport::Producer(support)
    );
    assert_eq!(work.retained_source_bytes(), 0);
    let tile = work.into_tile(&mut EffectProcessorControl::uncancelled()).unwrap();
    assert_eq!(tile.frame_extent(), EffectFrameExtent::new(0, 0));
    assert!(tile.pixels().is_empty());
}

#[test]
fn missing_support_or_pixels_refuse_before_work_admission() {
    let extent = EffectFrameExtent::new(2, 1);
    let layout =
        EffectFloatImageLayout::new(Some((extent, [0, 0])), format(), ImageSampling::UNIT_SQUARE)
            .unwrap();
    let mut admit = |_| panic!("invalid producer metadata cannot acquire a work box");
    assert!(PreparedEffectProcessorInput::from_producer_layout(
        layout,
        request(EffectProcessorInputRegion::FullFrame),
        0,
        &mut admit
    )
    .is_err());
    assert!(PreparedEffectProcessorInput::from_producer_layout(
        image().layout(),
        request(EffectProcessorInputRegion::FullFrame),
        0,
        &mut admit
    )
    .is_err());
}

#[test]
fn preparing_owned_pixels_requires_the_complete_capacity_and_work_grant() {
    let value = image();
    let bytes = value.retained_bytes();
    let mut grants = Vec::new();
    let result = PreparedEffectProcessorInput::from_producer_image(
        value,
        request(EffectProcessorInputRegion::FullFrame),
        0,
        &mut |required| {
            grants.push(required);
            Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: required,
                budget_bytes: required - 1,
            })
        },
    );
    assert!(matches!(
        result,
        Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded { .. })
    ));
    assert_eq!(grants, [bytes + std::mem::size_of::<ProducerImageInput>()]);
}

#[test]
fn regional_compaction_obeys_the_original_control_stop() {
    let work = ProducerImageInput::new(
        ProducerValue::Image(image()),
        request(EffectProcessorInputRegion::PixelBounds { min: [-2, -4], max: [0, -1] }),
        0,
    )
    .unwrap();
    let mut checks = 0;
    let mut stop = || {
        checks += 1;
        (checks == 2).then_some(EffectProcessorStopReason::Canceled)
    };
    let error = work.into_tile(&mut EffectProcessorControl::new(&mut stop)).unwrap_err();
    assert!(matches!(
        error,
        EffectTemporalExecutionError::CustomProcessor(
            crate::EffectExecutionError::CustomProcessorStopped {
                reason: EffectProcessorStopReason::Canceled
            }
        )
    ));
}

#[test]
fn full_producer_raster_scan_obeys_the_original_deadline() {
    let extent = EffectFrameExtent::new(512, 512);
    let width = extent.width() as usize;
    let height = extent.height() as usize;
    let mut frame = EffectFloatFrame::from_pixels(
        extent,
        format(),
        ImageSampling::UNIT_SQUARE,
        vec![[0.25, -0.5, 2.0, 1.5]; width * height],
    )
    .unwrap();
    // A producer can mutate its raster before returning it. A stop in an
    // earlier block must win over the malformed sample at the end.
    frame.pixels_mut().last_mut().unwrap()[0] = f32::NAN;
    let support =
        EffectImageSupport::rectangular_raster(extent, [0, 0], extent, ImageSampling::UNIT_SQUARE)
            .unwrap();
    let image = EffectFloatImage::from_frame(frame, [0, 0])
        .unwrap()
        .with_support(support)
        .unwrap();
    let mut demand = request(EffectProcessorInputRegion::FullFrame);
    demand.frame_extent = extent;
    let work = ProducerImageInput::new(ProducerValue::Image(image), demand, 0).unwrap();
    let mut checks = 0;
    let mut stop = || {
        checks += 1;
        // Permit the two setup checks and the first validation block.
        (checks == 4).then_some(EffectProcessorStopReason::DeadlineExpired)
    };
    let error = work
        .into_tile(&mut EffectProcessorControl::new(&mut stop))
        .expect_err("producer pixel validation must stop before completing the scan");
    assert_eq!(
        error,
        EffectTemporalExecutionError::CustomProcessor(
            crate::EffectExecutionError::CustomProcessorStopped {
                reason: EffectProcessorStopReason::DeadlineExpired,
            },
        ),
        "producer pixel validation must stop before completing the scan",
    );
}
