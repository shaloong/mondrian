//! Complete current Source in the existing bounded Clip packet. The prepared
//! Source role keeps its mapped viewport when no explicit Clip table is supplied.
use super::*;

pub(super) fn storage_bytes() -> usize {
    source_frames::storage_bytes()
        + 2 * std::mem::size_of::<named_inputs::DeliveredInput>()
        + std::mem::size_of::<named_inputs::InitialDelivery>()
}

pub(super) fn describe<'a>(
    image: EffectFloatImageInput<'a>,
    timing: &OpenFxRenderTiming,
    reference_height: u32,
) -> Result<
    (
        source_input::InputGeometry,
        Option<source_frames::SourceFrame<'a>>,
    ),
    OpenFxHostError,
> {
    let layout = image.layout();
    if let EffectFloatImageInput::Viewport(frame) = image {
        let rod = source_input::InputBounds::from_extent(0, 0, frame.extent())?;
        let geometry = image_input::source_geometry(
            timing.frame,
            frame.extent(),
            [0, 0],
            layout.sampling(),
            mondrian_effects::EffectProcessorInputSupport::Raster,
            reference_height,
        )?;
        return Ok((
            geometry,
            Some(source_frames::SourceFrame {
                time: timing.frame,
                x: 0,
                y: 0,
                frame: frame.view(),
                rod,
                canonical_rod: geometry.canonical_rod,
            }),
        ));
    }
    let support = layout.support().ok_or_else(|| {
        source_input::delivery_error("complete current Source requires exact producer support")
    })?;
    let (rod, canonical_rod) =
        image_input::native_support_domain(support, layout.sampling(), reference_height)?;
    let geometry = source_input::InputGeometry {
        time: timing.frame,
        x: rod.x1,
        y: rod.y1,
        width: i32::try_from(i64::from(rod.x2) - i64::from(rod.x1))
            .map_err(|_| invalid("current Source support width overflows"))?,
        height: i32::try_from(i64::from(rod.y2) - i64::from(rod.y1))
            .map_err(|_| invalid("current Source support height overflows"))?,
        pixel_aspect_ratio: layout.sampling().sample_aspect_ratio().to_f64(),
        canonical_rod,
    };
    geometry.validate_domain(timing.frame, layout.sampling())?;
    let frame = image
        .frame()
        .map(|frame| {
            let (_, origin) = layout.raster().expect("a pixel backing has a raster");
            Ok::<_, OpenFxHostError>(source_frames::SourceFrame {
                time: timing.frame,
                x: origin[0],
                y: image_input::native_source_y(
                    origin[1],
                    frame.extent().height(),
                    reference_height,
                )?,
                frame,
                rod,
                canonical_rod,
            })
        })
        .transpose()?;
    Ok((geometry, frame))
}

pub(super) fn validate(
    image: EffectFloatImageInput<'_>,
    timing: &OpenFxRenderTiming,
    reference_height: u32,
) -> Result<(), OpenFxHostError> {
    describe(image, timing, reference_height).map(|_| ())
}

pub(super) fn prepare<'a>(
    image: EffectFloatImageInput<'a>,
    timing: &OpenFxRenderTiming,
    reference_height: u32,
    held_bytes: usize,
    services: &mut dyn source_input::RenderOwner,
    deadline: Instant,
    defer_pixels: bool,
    #[cfg(target_os = "macos")] transfer: Option<&mut source_transfer::Sender>,
) -> Result<
    (
        named_inputs::InitialDelivery,
        Option<source_frames::SourceFrame<'a>>,
    ),
    OpenFxHostError,
> {
    let (current, frame) = describe(image, timing, reference_height)?;
    let layout = image.layout();
    let delivery = source_frames::Delivery::acquire_selected(
        if defer_pixels { &[] } else { frame.as_slice() },
        source_frames::SourceFrameDomain::connected(
            timing.frame,
            timing.first_frame,
            timing.last_frame,
            layout.sampling(),
            layout.format(),
        )?,
        None,
        source_frames::SourceReuse { scratch: services.image_scratch(), pending: &[] },
        source_frames::SourceSampleValidation::BeforeConversion,
        #[cfg(target_os = "macos")]
        transfer,
        &mut |request| match request {
            source_frames::DeliveryService::Checkpoint => check_owner(
                &mut || services.observe(OpenFxRenderObservation::Checkpoint).map(|_| ()),
                deadline,
            )
            .map(|()| true),
            source_frames::DeliveryService::Memory(bytes) => services.acquire_memory(
                held_bytes
                    .checked_add(bytes)
                    .ok_or_else(|| invalid("current Source grant overflows"))?,
            ),
            source_frames::DeliveryService::ReusableMemory(bytes) => services
                .acquire_reusable_source(
                    bytes,
                    held_bytes
                        .checked_add(bytes)
                        .ok_or_else(|| invalid("current Source grant overflows"))?,
                ),
        },
    )?;
    Ok((
        named_inputs::InitialDelivery {
            clip: source_input::InputClip::Source,
            range: named_inputs::InputRange { first: timing.first_frame, last: timing.last_frame },
            format: layout.format(),
            sampling: layout.sampling(),
            current,
            delivery,
        },
        frame.filter(|_| defer_pixels),
    ))
}

/// Validate the authenticated peer's actual packet before mapping or plugin work.
pub(super) fn validate_packet(
    input: &named_inputs::DeliveredInput,
    prepare: &Prepare,
    timing: &OpenFxRenderTiming,
    sampling: mondrian_core::ImageSampling,
    purpose: FramePurpose,
    resolves_input: bool,
) -> Result<(), OpenFxHostError> {
    if !prepare.context.has_source()
        || input.clip != source_input::InputClip::Source
        || input.alpha != prepare.input_alpha
        || input.sampling != sampling
        || input.range.first != timing.first_frame
        || input.range.last != timing.last_frame
        || (input.current.is_empty() && input.images.is_some())
        || (!input.current.is_empty() && input.images.is_none() && !resolves_input)
        || (input.images.is_none()
            && !input.current.is_empty()
            && !matches!(
                purpose,
                FramePurpose::OutputDomain | FramePurpose::Image(ImageCoverage::PixelBounds(_))
            ))
        || input.images.as_ref().is_some_and(|v| v.count() != 1)
    {
        return Err(invalid(
            "complete current Source packet differs from its prepared role",
        ));
    }
    input.current.validate_domain(timing.frame, sampling)?;
    input.domain(timing.frame)?;
    Ok(())
}

pub(super) fn viewport_frame(
    input: &[u8],
    prepare: &Prepare,
    timing: &OpenFxRenderTiming,
    sampling: mondrian_core::ImageSampling,
) -> Result<(source_input::InputGeometry, NativeSourceFrame), OpenFxHostError> {
    let extent = mondrian_effects::EffectFrameExtent::new(prepare.width, prepare.height);
    let bytes = validate_frame(prepare.width, prepare.height, input.len() / 16)?;
    if bytes != input.len() {
        return Err(invalid("current viewport storage differs"));
    }
    let pixels = bytemuck::try_cast_slice::<u8, [f32; 4]>(input)
        .map_err(|_| invalid("unaligned current viewport"))?;
    let geometry = image_input::source_geometry(
        timing.frame,
        extent,
        [0, 0],
        sampling,
        mondrian_effects::EffectProcessorInputSupport::Raster,
        prepare.height,
    )?;
    let rod = source_input::InputBounds::from_extent(0, 0, extent)?;
    Ok((
        geometry,
        NativeSourceFrame {
            time: timing.frame,
            pixels: pixels.as_ptr().cast(),
            bytes,
            x: 0,
            y: 0,
            width: prepare.width as c_int,
            height: prepare.height as c_int,
            alpha: native_alpha_association(prepare.input_alpha),
            pixel_aspect_ratio: sampling.sample_aspect_ratio().to_f64(),
            rod,
            canonical_rod: geometry.canonical_rod,
        },
    ))
}
