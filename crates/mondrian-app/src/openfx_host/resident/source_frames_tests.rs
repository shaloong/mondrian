use super::*;
use mondrian_effects::{
    EffectColorDomain, EffectFrameExtent, EffectValueFormat, EffectWorkingPrecision,
};

#[test]
fn retained_output_matches_logical_size_and_yields_only_when_idle() {
    use super::super::writable_attachment::{retained_charge, WritableAttachment};

    let bytes = std::mem::size_of::<[f32; 4]>() * 16;
    let charge = retained_charge(bytes).unwrap();
    let scratch = OpenFxImageScratch::default().start_action(charge - 1);
    assert!(!scratch.can_allocate_output(charge));
    let scratch = scratch.start_action(charge);
    assert!(scratch.can_allocate_output(charge));
    scratch.install_output(
        Arc::new(WritableAttachment::acquire(bytes).unwrap()),
        charge,
    );
    assert_eq!(scratch.retained_bytes(), charge);
    assert!(scratch.borrow_output(bytes * 2).is_none());
    assert_eq!(scratch.release_idle_active(), 0);

    let scratch = scratch.start_action(charge);
    let (loan, charged) = scratch.borrow_output(bytes).unwrap();
    assert!(charged);
    assert!(scratch.borrow_output(bytes).is_none());
    assert_eq!(scratch.release_idle_active(), 0);
    assert_eq!(scratch.release_idle(), 0);
    drop(loan);
    assert_eq!(scratch.release_idle_active(), charge);
    assert_eq!(scratch.retained_bytes(), 0);
    assert!(scratch.can_allocate_output(charge));
}

fn signal(width: u32, height: u32, seed: f32) -> EffectFloatFrame {
    EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(width, height),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightFloat,
        ),
        mondrian_core::ImageSampling::UNIT_SQUARE,
        (0..width * height)
            .map(|i| {
                let x = seed + i as f32 / 16.0;
                [x, -x * 2.0, x * 4.0, x / 2.0]
            })
            .collect(),
    )
    .unwrap()
}
fn timing() -> OpenFxRenderTiming {
    OpenFxRenderTiming {
        frame: 0.25,
        frame_rate: 24.0,
        first_frame: -10.0,
        last_frame: 10.0,
    }
}
fn prepare_source() -> Prepare {
    Prepare {
        viewer_overlay: OpenFxOverlayMode::Disabled,
        context: OpenFxContext::Filter,
        input_layout: OpenFxInputLayout::for_context(OpenFxContext::Filter).unwrap(),
        render_mode: OpenFxRenderMode::Independent,
        backend: OpenFxRenderBackend::Cpu,
        opencl_device: None,
        callback_workers: 1,
        parameter_bytes_support: OpenFxBytesSupport::Disabled,
        version: VERSION,
        nonce: String::new(),
        binary_path: PathBuf::from("must-never-load.ofx"),
        bundle_path: PathBuf::new(),
        binary_content: VerifiedBinaryContent::empty_fixture(),
        plugin: OpenFxPluginDescriptor {
            identifier: "not-loaded".into(),
            api_version: 1,
            version_major: 1,
            version_minor: 0,
        },
        project_geometry: mondrian_effects::EffectProjectGeometry::new(
            3,
            2,
            mondrian_core::SampleAspectRatio::SQUARE,
        )
        .unwrap(),
        width: 3,
        height: 2,
        viewport: None,
        input_alpha: mondrian_core::ColorFrameAlpha::StraightFloat,
        owner: mondrian_core::EffectProcessorOwnerId::new(),
    }
}

fn acquire(frame: &EffectFloatFrame, scratch: OpenFxImageScratch) -> (Delivery, (bool, usize)) {
    let timing = timing();
    let extent = frame.extent();
    let domain = SourceFrameDomain::additional(&timing, frame.sampling(), frame.format());
    let image = SourceFrame {
        time: timing.first_frame,
        x: 0,
        y: 0,
        frame: frame.view(),
        rod: source_input::InputBounds::from_extent(0, 0, extent).unwrap(),
        canonical_rod: [
            0.,
            0.,
            f64::from(extent.width()),
            f64::from(extent.height()),
        ],
    };
    let mut recorded = None;
    let delivery = Delivery::acquire_frame(
        image,
        domain,
        None,
        SourceReuse { scratch: Some(scratch), pending: &[] },
        #[cfg(target_os = "macos")]
        None,
        &mut |request| {
            match request {
                DeliveryService::Memory(n) => recorded = Some((false, n)),
                DeliveryService::ReusableMemory(n) => recorded = Some((true, n)),
                DeliveryService::Checkpoint => {}
            }
            Ok(true)
        },
    )
    .unwrap();
    (delivery, recorded.unwrap())
}

#[test]
fn live_source_aliases_only_exact_bytes_and_keeps_its_own_descriptor() {
    let frame = signal(3, 2, 0.);
    let bytes = std::mem::size_of_val(frame.pixels());
    let scratch = OpenFxImageScratch::default().start_action(bytes);
    let (first, _) = acquire(&frame, scratch.clone());
    let path = first._file.path().to_owned();
    let pending = [first._file];
    let timing = timing();
    let domain = SourceFrameDomain::additional(&timing, frame.sampling(), frame.format());
    let deliver = |frame: &EffectFloatFrame, allow: bool| {
        let source = SourceFrame {
            time: timing.last_frame,
            x: -1,
            y: 2,
            frame: frame.view(),
            rod: source_input::InputBounds::from_extent(-1, 2, frame.extent()).unwrap(),
            canonical_rod: [-1., 2., 2., 4.],
        };
        Delivery::acquire_frame(
            source,
            domain,
            None,
            SourceReuse { scratch: Some(scratch.clone()), pending: &pending },
            #[cfg(target_os = "macos")]
            None,
            &mut |service| Ok(allow || !matches!(service, DeliveryService::Memory(_))),
        )
    };
    assert!(matches!(
        deliver(&frame, false),
        Err(OpenFxHostError::HostResourceRefused(_))
    ));
    let second = deliver(&frame, true).unwrap();
    assert_eq!(second._file.path(), path);
    assert_eq!(second.transient_backing_bytes(), 0);
    let mapped =
        MappedSources::open_in_domain(Some(&second.manifest), domain, &mut || Ok(())).unwrap();
    assert_eq!(mapped.frames[0].time, timing.last_frame);
    assert_eq!((mapped.frames[0].x, mapped.frames[0].y), (-1, 2));
    assert_eq!(mapped.frames[0].canonical_rod, [-1., 2., 2., 4.]);

    // Float equality would incorrectly merge the two signs of zero.
    let mut pixels = frame.pixels().to_vec();
    pixels[0][0] = -0.;
    let changed =
        EffectFloatFrame::from_pixels(frame.extent(), frame.format(), frame.sampling(), pixels)
            .unwrap();
    assert_eq!(changed.pixels(), frame.pixels());
    let third = deliver(&changed, true).unwrap();
    assert_ne!(third._file.path(), path);
    assert_eq!(third.transient_backing_bytes(), bytes);
    assert_eq!(
        &mapped._mapping.as_ref().unwrap()[..],
        bytemuck::cast_slice::<_, u8>(frame.pixels())
    );
    drop((mapped, pending));
    assert_eq!(scratch.release_idle(), 0);
    drop(second);
    assert_eq!(scratch.release_idle(), bytes);
}

#[test]
fn live_worker_views_share_only_pinned_objects_and_still_validate_each_loan() {
    let frame = signal(3, 2, 0.);
    let domain = SourceFrameDomain::additional(&timing(), frame.sampling(), frame.format());
    let scratch =
        OpenFxImageScratch::default().start_action(3 * std::mem::size_of_val(frame.pixels()));
    let (first, _) = acquire(&frame, scratch.clone());
    let (last, _) = acquire(&frame, scratch.clone());
    let (other, _) = acquire(&frame, scratch);
    let mut views = super::super::source_views::LiveViews::default();
    let mut read = |loan: &Delivery, time, cancel| {
        let mut manifest: Manifest =
            serde_json::from_slice(&serde_json::to_vec(&loan.manifest).unwrap()).unwrap();
        manifest.frames[0].time = time;
        #[cfg(windows)]
        {
            manifest.backing = ManifestBacking::ReadHandle { value: 1 };
            manifest.received_file = Some(loan._file.file().try_clone().unwrap());
        }
        let mut checks = 0;
        MappedSources::open_with_views(
            Some(&manifest),
            #[cfg(target_os = "macos")]
            None,
            domain,
            Some(&mut views),
            &mut || {
                checks += 1;
                if cancel && checks == 2 {
                    Err(OpenFxHostError::Canceled)
                } else {
                    Ok(())
                }
            },
        )
    };
    let a = read(&first, timing().first_frame, false).unwrap();
    let b = read(&last, timing().first_frame, false).unwrap();
    assert_ne!(a.frames[0].pixels, b.frames[0].pixels);
    let alias = read(&last, timing().last_frame, false).unwrap().into_single().unwrap();
    assert_eq!(alias.view().pixels, b.frames[0].pixels);
    assert_eq!(alias.time, timing().last_frame);
    assert!(matches!(
        read(&first, timing().last_frame, true),
        Err(OpenFxHostError::Canceled)
    ));
    let c = read(&other, timing().last_frame, false).unwrap();
    assert_ne!(c.frames[0].pixels, b.frames[0].pixels);
    let again = read(&first, timing().last_frame, false).unwrap();
    assert_eq!(again.frames[0].pixels, a.frames[0].pixels);
    let weak = Arc::downgrade(b._mapping.as_ref().unwrap());
    drop(b);
    assert!(weak.upgrade().is_some());
    drop(alias);
    assert!(weak.upgrade().is_none());
    drop((a, again, c));
    assert!(views
        .find(first._file.file(), &first._file.file().metadata().unwrap())
        .is_none());
}

#[test]
fn reusable_source_waits_for_the_original_loan_and_does_not_charge_twice() {
    let idle = OpenFxImageScratch::default();
    let first = signal(3, 2, 0.25);
    let next = signal(3, 2, 0.75);
    let timing = timing();
    let domain = SourceFrameDomain::additional(&timing, first.sampling(), first.format());
    let bytes = std::mem::size_of_val(first.pixels());
    let ordinary_action = idle.start_action(bytes);
    let (owned, grant) = acquire(&first, ordinary_action.clone());
    assert!(
        owned.manifest.frames.capacity() < LIMIT,
        "one frame does not reserve all delivery slots"
    );
    let original_path = owned._file.path().to_owned();
    assert_eq!(grant, (true, bytes));
    assert_eq!(owned.transient_backing_bytes(), bytes);
    assert_eq!(idle.release_idle(), 0);
    let (competing, grant) = acquire(&next, ordinary_action);
    assert_ne!(competing._file.path(), original_path);
    assert_eq!(grant, (false, bytes));
    let clean =
        MappedSources::open_in_domain(Some(&owned.manifest), domain, &mut || Ok(())).unwrap();
    assert!(
        (clean.frames.len() + 1..LIMIT + 1).contains(&clean.frames.capacity()),
        "leave room for the implicit current frame without reserving every slot"
    );
    assert_eq!(
        &clean._mapping.as_ref().unwrap()[..],
        bytemuck::cast_slice::<[f32; 4], u8>(first.pixels())
    );
    drop(clean);
    drop(owned);
    drop(competing);
    let (reused, grant) = acquire(&next, idle.start_action(bytes));
    assert_eq!(reused._file.path(), original_path);
    assert_eq!(grant, (false, 0));
    assert_eq!(reused.transient_backing_bytes(), 0);
    assert_eq!(idle.release_idle_active(), 0);
    let clean =
        MappedSources::open_in_domain(Some(&reused.manifest), domain, &mut || Ok(())).unwrap();
    assert_eq!(
        &clean._mapping.as_ref().unwrap()[..],
        bytemuck::cast_slice::<[f32; 4], u8>(next.pixels())
    );
    drop(clean);
    drop(reused);
    assert_eq!(idle.release_idle_active(), bytes);
    assert_eq!(idle.retained_bytes(), 0);
    let (uncached, grant) = acquire(&first, idle.start_action(0));
    assert_eq!(grant, (false, bytes));
    assert_eq!(uncached.transient_backing_bytes(), bytes);
    assert_eq!(idle.retained_bytes(), 0);
}

#[test]
fn overlapping_sources_reuse_distinct_mappings_and_reclaim_only_entry_charges() {
    let first = signal(3, 2, 0.25);
    let next = signal(3, 2, 0.75);
    let bytes = std::mem::size_of_val(first.pixels());
    let scratch = OpenFxImageScratch::default().start_action(2 * bytes);
    let (a, grant) = acquire(&first, scratch.clone());
    assert_eq!(grant, (true, bytes));
    let (b, grant) = acquire(&next, scratch.clone());
    assert_eq!(grant, (true, bytes));
    let paths = [a._file.path().to_owned(), b._file.path().to_owned()];
    assert_ne!(paths[0], paths[1]);
    assert_eq!(scratch.retained_bytes(), 2 * bytes);
    assert!(!scratch.can_allocate_output(1));
    assert_eq!(acquire(&first, scratch.clone()).1, (false, bytes));
    drop((a, b));
    assert_eq!(scratch.release_idle_active(), 0);

    let action = scratch.start_action(3 * bytes);
    let (a, grant) = acquire(&next, action.clone());
    assert_eq!(grant, (false, 0));
    let (b, grant) = acquire(&first, action.clone());
    assert_eq!(grant, (false, 0));
    assert_ne!(a._file.path(), b._file.path());
    for (image, frame) in [(&a, &next), (&b, &first)] {
        assert!(paths.iter().any(|path| path == image._file.path()));
        let domain = SourceFrameDomain::additional(&timing(), frame.sampling(), frame.format());
        let view =
            MappedSources::open_in_domain(Some(&image.manifest), domain, &mut || Ok(())).unwrap();
        assert_eq!(
            &view._mapping.as_ref().unwrap()[..],
            bytemuck::cast_slice::<[f32; 4], u8>(frame.pixels())
        );
    }
    assert_eq!(acquire(&first, action.clone()).1, (true, bytes));
    drop(a);
    assert_eq!(action.release_idle_active(), bytes);
    assert_eq!(action.retained_bytes(), 2 * bytes);
    assert_eq!(action.release_idle(), bytes);
    drop(b);
    assert_eq!(action.release_idle_active(), bytes);
    assert_eq!(action.retained_bytes(), 0);
}

#[test]
fn source_scratch_bounds_handles_and_does_not_grow_for_serial_tile_sizes() {
    use super::super::image_scratch::MAX_RETAINED_SOURCES;
    let frame = signal(2, 2, 0.25);
    let bytes = std::mem::size_of_val(frame.pixels());
    let scratch = OpenFxImageScratch::default().start_action(usize::MAX);
    let mut loans = Vec::new();
    for _ in 0..MAX_RETAINED_SOURCES {
        let (loan, grant) = acquire(&frame, scratch.clone());
        assert_eq!(grant, (true, bytes));
        loans.push(loan);
    }
    assert_eq!(acquire(&frame, scratch.clone()).1, (false, bytes));
    drop(loans);
    assert_eq!(scratch.release_idle(), MAX_RETAINED_SOURCES * bytes);
    assert_eq!(acquire(&frame, scratch.clone()).1, (true, bytes));
    assert!(!scratch.can_allocate(2 * bytes));
}

#[test]
fn current_source_metadata_packet_requires_query_purpose_and_original_image_service() {
    use super::super::current_source;
    use mondrian_core::{ImageSampling, Rational, SampleAspectRatio};
    use mondrian_effects::{EffectFloatImageLayout, EffectImageSupport};
    let prepare = prepare_source();
    for sampling in [
        ImageSampling::UNIT_SQUARE,
        ImageSampling::new(
            SampleAspectRatio::new(3, 2).unwrap(),
            [Rational::new(1, 2), Rational::new(2, 3)],
        )
        .unwrap(),
    ] {
        let [sx, sy] = sampling.render_scale().map(|v| v.to_f64());
        let par = sampling.sample_aspect_ratio().to_f64();
        let canonical = [-1.875 * par / sx, -0.875 / sy, 1.875 * par / sx, 1.875 / sy];
        let layout = EffectFloatImageLayout::new(
            Some((EffectFrameExtent::new(6, 5), [-3, -1])),
            signal(1, 1, 0.5).format(),
            sampling,
        )
        .unwrap()
        .with_support(
            EffectImageSupport::new(canonical, [-2, -1, 2, 2], [0, i64::from(prepare.height)])
                .unwrap(),
        )
        .unwrap();
        let mut owner = source_input::ClosureOwner {
            observe: &mut |_| Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable),
            memory: &mut |_| panic!("metadata must not request pixel backing"),
        };
        let (initial, deferred) = current_source::prepare(
            EffectFloatImageInput::Layout(layout),
            &timing(),
            prepare.height,
            0,
            &mut owner,
            Instant::now() + DEADLINE,
            false,
            #[cfg(target_os = "macos")]
            None,
        )
        .unwrap();
        assert!(deferred.is_none());
        assert!(initial.delivery.is_none());
        assert_eq!(
            initial.current.canonical_rod.map(f64::to_bits),
            canonical.map(f64::to_bits)
        );
        assert_eq!(
            (
                initial.current.x,
                initial.current.y,
                initial.current.width,
                initial.current.height
            ),
            (-2, -1, 4, 3)
        );
        let packet = named_inputs::DeliveredInput {
            clip: initial.clip,
            range: initial.range,
            alpha: initial.format.alpha(),
            sampling: initial.sampling,
            current: initial.current,
            images: None,
        };
        current_source::validate_packet(
            &packet,
            &prepare,
            &timing(),
            sampling,
            FramePurpose::OutputDomain,
            true,
        )
        .unwrap();
        for (purpose, service) in [
            (FramePurpose::OutputDomain, false),
            (FramePurpose::Pixels, false),
            (FramePurpose::Pixels, true),
            (FramePurpose::Image(ImageCoverage::Full), false),
            (FramePurpose::Image(ImageCoverage::Full), true),
        ] {
            assert!(current_source::validate_packet(
                &packet,
                &prepare,
                &timing(),
                sampling,
                purpose,
                service,
            )
            .is_err());
        }
    }
}

#[test]
fn complete_current_source_round_trip_keeps_padding_support_and_actual_backing_grant() {
    use super::super::{current_source, image_input};
    use mondrian_core::{ImageSampling, Rational, SampleAspectRatio};
    for sampling in [
        ImageSampling::UNIT_SQUARE,
        ImageSampling::new(
            SampleAspectRatio::new(3, 2).unwrap(),
            [Rational::new(1, 2), Rational::new(2, 3)],
        )
        .unwrap(),
    ] {
        let prepare = prepare_source();
        let data = signal(6, 5, 0.5);
        let original = data.pixels().to_vec();
        let frame =
            EffectFloatFrame::from_pixels(data.extent(), data.format(), sampling, original.clone())
                .unwrap();
        let [sx, sy] = sampling.render_scale().map(|v| v.to_f64());
        let par = sampling.sample_aspect_ratio().to_f64();
        let canonical = [-1.875 * par / sx, -0.875 / sy, 1.875 * par / sx, 1.875 / sy];
        let support = mondrian_effects::EffectImageSupport::new(
            canonical,
            [-2, -1, 2, 2],
            [0, i64::from(prepare.height)],
        )
        .unwrap();
        let image = mondrian_effects::EffectFloatImage::from_frame(frame, [-3, -1])
            .unwrap()
            .with_support(support)
            .unwrap();
        let mut grants = Vec::new();
        let held = 1234;
        let mut owner = source_input::ClosureOwner {
            observe: &mut |_| Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable),
            memory: &mut |n| {
                grants.push(n);
                Ok(true)
            },
        };
        let (initial, deferred) = current_source::prepare(
            EffectFloatImageInput::Complete(image.view()),
            &timing(),
            prepare.height,
            held,
            &mut owner,
            Instant::now() + DEADLINE,
            false,
            #[cfg(target_os = "macos")]
            None,
        )
        .unwrap();
        assert!(deferred.is_none());
        assert_eq!(
            grants,
            vec![held + original.len() * std::mem::size_of::<[f32; 4]>()]
        );
        let delivery = initial.delivery.unwrap();
        let packet = named_inputs::DeliveredInput {
            clip: initial.clip,
            range: initial.range,
            alpha: initial.format.alpha(),
            sampling: initial.sampling,
            current: initial.current,
            images: Some(delivery.manifest),
        };
        current_source::validate_packet(
            &packet,
            &prepare,
            &timing(),
            sampling,
            FramePurpose::Pixels,
            false,
        )
        .unwrap();
        let mapped = MappedSources::open_in_domain(
            packet.images.as_ref(),
            packet.domain(timing().frame).unwrap(),
            &mut || Ok(()),
        )
        .unwrap();
        mapped.require_current_image(timing().frame).unwrap();
        assert_eq!(mapped.frames.len(), 1);
        let view = &mapped.frames[0];
        assert_eq!((view.x, view.y, view.width, view.height), (-3, -2, 6, 5));
        assert_eq!(
            view.rod,
            source_input::InputBounds { x1: -2, y1: -1, x2: 2, y2: 2 }
        );
        assert_eq!(
            view.canonical_rod.map(f64::to_bits),
            canonical.map(f64::to_bits)
        );
        assert_eq!(packet.current.width, 4);
        assert_eq!(packet.current.height, 3);
        let mapping = mapped._mapping.as_ref().unwrap();
        assert_eq!(bytemuck::cast_slice::<u8, [f32; 4]>(mapping), original);
        assert_eq!(image.image().unwrap().0.pixels(), original);
        assert_eq!(
            image_input::native_source_y(-1, 5, prepare.height).unwrap(),
            -2
        );
        assert!(
            delivery._file.path().is_file(),
            "original pending owner retains backing"
        );
        #[cfg(target_os = "windows")]
        check_initial_read_handle(packet, delivery._file.path(), &original);
    }
}

#[cfg(target_os = "windows")]
fn check_initial_read_handle(
    mut packet: named_inputs::DeliveredInput,
    path: &Path,
    original: &[[f32; 4]],
) {
    use std::os::windows::io::IntoRawHandle;

    let value = fs::File::open(path).unwrap().into_raw_handle().addr() as u64;
    packet.images.as_mut().unwrap().backing = ManifestBacking::ReadHandle { value };
    let alias = serde_json::from_slice(&serde_json::to_vec(&packet).unwrap()).unwrap();
    let mut inputs = [packet, alias];
    // SAFETY: this live file was relinquished above. Duplicate references
    // to its handle must be rejected before any manifest adopts it.
    assert!(unsafe { named_inputs::admit_read_handles(&mut inputs) }.is_err());
    assert!(inputs
        .iter()
        .all(|input| input.images.as_ref().unwrap().received_file.is_none()));
    inputs[1].images = None;
    // SAFETY: only the first input now names the transferred handle.
    unsafe { named_inputs::admit_read_handles(&mut inputs) }.unwrap();
    let mapped = MappedSources::open_in_domain(
        inputs[0].images.as_ref(),
        inputs[0].domain(timing().frame).unwrap(),
        &mut || Ok(()),
    )
    .unwrap();
    assert_eq!(
        bytemuck::cast_slice::<u8, [f32; 4]>(mapped._mapping.as_ref().unwrap()),
        original
    );
}

#[test]
fn complete_current_empty_keeps_connection_and_unknown_support_never_fabricates_a_source() {
    use super::super::current_source;
    let prepare = prepare_source();
    let format = signal(1, 1, 0.5).format();
    let unknown = mondrian_effects::EffectFloatImage::empty(
        format,
        mondrian_core::ImageSampling::UNIT_SQUARE,
    )
    .unwrap();
    let mut grants = 0;
    let mut owner = source_input::ClosureOwner {
        observe: &mut |_| Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable),
        memory: &mut |_| {
            grants += 1;
            Ok(true)
        },
    };
    assert!(matches!(
        current_source::prepare(
            EffectFloatImageInput::Complete(unknown.view()),
            &timing(),
            prepare.height,
            0,
            &mut owner,
            Instant::now() + DEADLINE,
            false,
            #[cfg(target_os = "macos")]
            None,
        ),
        Err(OpenFxHostError::InputFailed(_))
    ));
    let support = mondrian_effects::EffectImageSupport::new(
        [0.5, 0.5, 0.5, 1.5],
        [0; 4],
        [0, i64::from(prepare.height)],
    )
    .unwrap();
    let empty = unknown.with_support(support).unwrap();
    let (initial, deferred) = current_source::prepare(
        EffectFloatImageInput::Complete(empty.view()),
        &timing(),
        prepare.height,
        0,
        &mut owner,
        Instant::now() + DEADLINE,
        false,
        #[cfg(target_os = "macos")]
        None,
    )
    .unwrap();
    assert!(deferred.is_none());
    assert!(initial.delivery.is_none());
    assert_eq!(initial.clip, source_input::InputClip::Source);
    assert_eq!(initial.current.canonical_rod, support.continuous_region());
    assert_eq!(
        grants, 0,
        "no pixel backing or dummy frame for empty/unknown"
    );
}

#[test]
fn complete_current_packet_cannot_change_role_representation_clock_or_empty_geometry() {
    use super::super::current_source;
    let prepare = prepare_source();
    let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
    let value = || named_inputs::DeliveredInput {
        clip: source_input::InputClip::Source,
        range: named_inputs::InputRange {
            first: timing().first_frame,
            last: timing().last_frame,
        },
        alpha: prepare.input_alpha,
        sampling,
        current: source_input::InputGeometry {
            time: timing().frame,
            x: 0,
            y: 0,
            width: 0,
            height: 0,
            pixel_aspect_ratio: 1.,
            canonical_rod: [0.5, 0.5, 0.5, 1.5],
        },
        images: None,
    };
    current_source::validate_packet(
        &value(),
        &prepare,
        &timing(),
        sampling,
        FramePurpose::Pixels,
        false,
    )
    .unwrap();
    for fault in 0..7 {
        let mut packet = value();
        match fault {
            0 => packet.clip = source_input::InputClip::Named { slot: 0 },
            1 => packet.alpha = mondrian_core::ColorFrameAlpha::Opaque,
            2 => packet.current.time += 1.,
            3 => packet.range.last += 1.,
            4 => {
                packet.current.width = 1;
                packet.current.height = 1;
            }
            5 => packet.current.canonical_rod[0] = f64::NAN,
            6 => packet.current.pixel_aspect_ratio = 2.,
            _ => unreachable!(),
        }
        assert!(
            current_source::validate_packet(
                &packet,
                &prepare,
                &timing(),
                sampling,
                FramePurpose::Pixels,
                false
            )
            .is_err(),
            "fault{fault}"
        );
    }
}

#[test]
fn current_source_keeps_all_historical_slots_and_rejects_duplicate_current_atomically() {
    let signal = signal(1, 1, 0.5);
    let current = SourceFrame {
        time: timing().frame,
        x: 0,
        y: 0,
        frame: signal.view(),
        rod: source_input::InputBounds { x1: 0, y1: 0, x2: 1, y2: 1 },
        canonical_rod: [0., 0., 1., 1.],
    };
    let history: Vec<_> = (0..LIMIT)
        .map(|i| SourceFrame { time: 4. + i as f64 / 128., ..current })
        .collect();
    let delivery = Delivery::acquire(
        &history,
        &timing(),
        signal.sampling(),
        signal.format(),
        &mut |_| Ok(true),
        &mut || Ok(()),
    )
    .unwrap()
    .unwrap();
    let mut mapped = MappedSources::open(
        Some(&delivery.manifest),
        #[cfg(target_os = "macos")]
        None,
        &prepare_source(),
        &timing(),
        signal.sampling(),
        &mut || Ok(()),
    )
    .unwrap();
    let first = mapped.frames[0];
    mapped
        .prepend_current(Some(NativeSourceFrame { time: timing().frame, ..first }))
        .unwrap();
    assert_eq!(mapped.frames.len(), LIMIT + 1);
    assert_eq!(mapped.frames[1].time, history[0].time);
    assert_eq!(
        mapped.frames.last().unwrap().time,
        history.last().unwrap().time
    );
    assert!(mapped.prepend_current(Some(first)).is_err());
    assert_eq!(mapped.frames.len(), LIMIT + 1);
}

#[test]
fn connected_current_image_keeps_pixels_geometry_and_lossless_native_float_domain() {
    use mondrian_core::{ColorFrameAlpha, ImageSampling, Rational, SampleAspectRatio};
    let signal = signal(3, 2, 0.5);
    let sampling = ImageSampling::new(
        SampleAspectRatio::new(3, 2).unwrap(),
        [Rational::new(1, 1), Rational::new(1, 1)],
    )
    .unwrap();
    let coverage = signal.format().with_alpha(ColorFrameAlpha::StraightCoverage);
    let mut data = EffectFloatFrame::from_pixels(
        signal.extent(),
        coverage,
        sampling,
        signal.pixels().to_vec(),
    )
    .unwrap();
    let timing = timing();
    fn source(frame: &EffectFloatFrame, time: f64) -> SourceFrame<'_> {
        SourceFrame {
            time,
            x: -2,
            y: 3,
            frame: frame.view(),
            rod: source_input::InputBounds { x1: -2, y1: 3, x2: 1, y2: 5 },
            canonical_rod: source_input::InputBounds { x1: -2, y1: 3, x2: 1, y2: 5 }
                .canonical_region(frame.sampling())
                .unwrap(),
        }
    }
    let native = coverage.with_alpha(ColorFrameAlpha::StraightFloat);
    let domain = source_input::InputClip::Source.frame_domain(&timing, sampling, native).unwrap();
    let delivery = Delivery::acquire_in_domain(
        &[source(&data, timing.frame)],
        domain,
        #[cfg(target_os = "macos")]
        None,
        &mut |_| Ok(true),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        data.format(),
        coverage,
        "native admission does not relabel the Core frame"
    );
    let mapped =
        MappedSources::open_in_domain(Some(&delivery.manifest), domain, &mut || Ok(())).unwrap();
    mapped.require_current_image(timing.frame).unwrap();
    let view = mapped.frames[0];
    assert_eq!(
        (view.time, view.x, view.y, view.width, view.height),
        (timing.frame, -2, 3, 3, 2)
    );
    assert_eq!(
        view.pixel_aspect_ratio,
        sampling.sample_aspect_ratio().to_f64()
    );
    assert_eq!(view.alpha, native_alpha_association(native.alpha()));
    let pixels =
        bytemuck::try_cast_slice::<u8, [f32; 4]>(mapped._mapping.as_ref().unwrap()).unwrap();
    assert_eq!(pixels, data.pixels());
    assert!(Delivery::acquire(
        &[source(&data, timing.frame)],
        &timing,
        sampling,
        native,
        &mut |_| panic!("initial additional Source excludes its current image before I/O"),
        &mut || Ok(())
    )
    .is_err());
    let reassociated = SourceFrameDomain::connected(
        timing.frame,
        timing.first_frame,
        timing.last_frame,
        sampling,
        native.with_alpha(ColorFrameAlpha::PremultipliedFloat),
    )
    .unwrap();
    assert!(Delivery::acquire_in_domain(
        &[source(&data, timing.frame)],
        reassociated,
        #[cfg(target_os = "macos")]
        None,
        &mut |request| {
            if matches!(request, DeliveryService::Memory(_)) {
                panic!("reassociation must refuse before allocation");
            }
            Ok(true)
        }
    )
    .is_err());
    data.pixels_mut()[0][3] = 1.25;
    assert!(
        matches!(
            Delivery::acquire_in_domain(
                &[source(&data, timing.frame)],
                domain,
                #[cfg(target_os = "macos")]
                None,
                &mut |request| {
                    assert!(matches!(request, DeliveryService::Checkpoint));
                    Ok(true)
                },
            ),
            Err(OpenFxHostError::Frame(_))
        ),
        "native Float must not hide invalid original Coverage samples"
    );
}

#[test]
fn original_owned_images_keep_exact_times_outside_nominal_frame_metadata() {
    let pixels = signal(3, 2, 0.5);
    let current = 1.25;
    for (first, last, history) in [(-16., -1., -1.25), (2., 48., 3.75)] {
        let domain =
            SourceFrameDomain::connected(current, first, last, pixels.sampling(), pixels.format())
                .unwrap();
        let source = |time| SourceFrame {
            time,
            x: 0,
            y: 0,
            frame: pixels.view(),
            rod: source_input::InputBounds { x1: 0, y1: 0, x2: 3, y2: 2 },
            canonical_rod: [0., 0., 3., 2.],
        };
        let times = [history, current, first - 0.25, last + 1.];
        let delivery = Delivery::acquire_in_domain(
            &times.map(source),
            domain,
            #[cfg(target_os = "macos")]
            None,
            &mut |_| Ok(true),
        )
        .unwrap()
        .unwrap();
        let mapped =
            MappedSources::open_in_domain(Some(&delivery.manifest), domain, &mut || Ok(()))
                .unwrap();
        assert_eq!(
            mapped.frames.iter().map(|view| view.time).collect::<Vec<_>>(),
            times
        );
        assert_eq!(
            bytemuck::try_cast_slice::<u8, [f32; 4]>(mapped._mapping.as_ref().unwrap()).unwrap(),
            pixels.pixels().repeat(times.len()),
        );
        for forbidden in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(Delivery::acquire_in_domain(
                &[source(forbidden)],
                domain,
                #[cfg(target_os = "macos")]
                None,
                &mut |request| {
                    if matches!(request, DeliveryService::Memory(_)) {
                        panic!("nonfinite time must refuse before allocation");
                    }
                    Ok(true)
                },
            )
            .is_err());
        }
    }
}

#[test]
fn unbounded_named_metadata_keeps_finite_delivery_times_and_original_backing() {
    let pixels = signal(3, 2, 0.5);
    let domain = SourceFrameDomain::connected(
        1.25,
        f64::NEG_INFINITY,
        f64::INFINITY,
        pixels.sampling(),
        pixels.format(),
    )
    .unwrap();
    let times = [-4_294_967_296.25, 1.25, 4_294_967_296.25];
    let values = times.map(|time| SourceFrame {
        time,
        x: 0,
        y: 0,
        frame: pixels.view(),
        rod: source_input::InputBounds { x1: 0, y1: 0, x2: 3, y2: 2 },
        canonical_rod: [0., 0., 3., 2.],
    });
    let delivery = Delivery::acquire_in_domain(
        &values,
        domain,
        #[cfg(target_os = "macos")]
        None,
        &mut |_| Ok(true),
    )
    .unwrap()
    .unwrap();
    let mapped =
        MappedSources::open_in_domain(Some(&delivery.manifest), domain, &mut || Ok(())).unwrap();
    assert_eq!(
        mapped.frames.iter().map(|frame| frame.time).collect::<Vec<_>>(),
        times
    );
    assert_eq!(
        bytemuck::try_cast_slice::<u8, [f32; 4]>(mapped._mapping.as_ref().unwrap()).unwrap(),
        pixels.pixels().repeat(times.len())
    );
}

#[test]
fn regional_payload_keeps_full_rod_and_cannot_masquerade_as_initial_full_image() {
    let data = signal(1, 2, 0.5);
    let rod = source_input::InputBounds { x1: -2, y1: 3, x2: 0, y2: 6 };
    let source = SourceFrame {
        time: -1.5,
        x: -2,
        y: 3,
        frame: data.view(),
        rod,
        canonical_rod: rod.canonical_region(data.sampling()).unwrap(),
    };
    let mut admitted = Vec::new();
    let delivery = Delivery::acquire(
        &[source],
        &timing(),
        data.sampling(),
        data.format(),
        &mut |bytes| {
            admitted.push(bytes);
            Ok(true)
        },
        &mut || Ok(()),
    )
    .unwrap()
    .unwrap();
    assert_eq!(admitted, [std::mem::size_of_val(data.pixels())]);
    assert_eq!(
        delivery._file.file().metadata().unwrap().len() as usize,
        admitted[0]
    );
    let mapped = MappedSources::open(
        Some(&delivery.manifest),
        #[cfg(target_os = "macos")]
        None,
        &prepare_source(),
        &timing(),
        data.sampling(),
        &mut || Ok(()),
    )
    .unwrap();
    assert!(mapped.require_full_images().is_err());
    let image = mapped.into_single().unwrap();
    let view = image.view();
    assert_eq!(view.rod, rod);
    assert_eq!((view.x, view.y, view.width, view.height), (-2, 3, 1, 2));
    // SAFETY: the immutable map owns exactly this admitted packed payload.
    assert_eq!(
        unsafe { std::slice::from_raw_parts(view.pixels.cast::<[f32; 4]>(), 2) },
        data.pixels()
    );
    let bad = SourceFrame {
        rod: source_input::InputBounds { x1: 0, y1: 0, x2: 1, y2: 1 },
        ..source
    };
    assert!(Delivery::acquire(
        &[bad],
        &timing(),
        data.sampling(),
        data.format(),
        &mut |_| panic!("reject invalid full domain before admission"),
        &mut || Ok(())
    )
    .is_err());
}
fn input_set<'a>(past: &'a EffectFloatFrame, future: &'a EffectFloatFrame) -> [SourceFrame<'a>; 2] {
    [
        SourceFrame {
            time: -1.5,
            x: -2,
            y: 3,
            frame: past.view(),
            rod: source_input::InputBounds::from_extent(-2, 3, past.extent()).unwrap(),
            canonical_rod: source_input::InputBounds::from_extent(-2, 3, past.extent())
                .unwrap()
                .canonical_region(past.sampling())
                .unwrap(),
        },
        SourceFrame {
            time: 2.25,
            x: 4,
            y: -3,
            frame: future.view(),
            rod: source_input::InputBounds::from_extent(4, -3, future.extent()).unwrap(),
            canonical_rod: source_input::InputBounds::from_extent(4, -3, future.extent())
                .unwrap()
                .canonical_region(future.sampling())
                .unwrap(),
        },
    ]
}

#[test]
fn delivery_wire_has_bounded_descriptors_and_refuses_duplicate_or_missing_fields() {
    let d = serde_json::json!({"time":-1.5,"x":-2,"y":3,"width":2,"height":3,"offset":0,"bytes":96,"rod":{"x1":-2,"y1":3,"x2":0,"y2":6},"canonical_rod":[-2.,3.,0.,6.]});
    let mut m = serde_json::json!({
        "backing":{"kind":"file","path":"unused"},"bytes":96,"layout":{"components":"rgba","depth":"float"},
        "frames":[d.clone()]
    });
    assert!(serde_json::from_value::<Manifest>(m.clone()).is_ok());
    let mut missing_layout = m.clone();
    missing_layout.as_object_mut().unwrap().remove("layout");
    assert!(serde_json::from_value::<Manifest>(missing_layout).is_err());
    let mut missing_rod = m.clone();
    missing_rod["frames"][0].as_object_mut().unwrap().remove("rod");
    assert!(serde_json::from_value::<Manifest>(missing_rod).is_err());
    m["frames"] = serde_json::Value::Array(vec![d.clone(); LIMIT]);
    assert!(serde_json::from_value::<Manifest>(m.clone()).is_ok());
    m["frames"] = serde_json::Value::Array(vec![d; LIMIT + 1]);
    assert!(serde_json::from_value::<Manifest>(m).is_err());
    let raw = r#"{"backing":{"kind":"file","path":"a","path":"b"},"bytes":16,"frames":[]}"#;
    assert!(serde_json::from_str::<Manifest>(raw).is_err());
    assert!(serde_json::from_str::<Manifest>(
        r#"{"backing":{"kind":"file","path":"a"},"bytes":16}"#
    )
    .is_err());
}

#[test]
fn source_delivery_admits_before_copy_and_releases_backing_without_submission() {
    let past = signal(2, 3, -2.0);
    let future = signal(4, 1, 1.0);
    let sources = input_set(&past, &future);
    let mut calls = Vec::new();
    let denied = Delivery::acquire(
        &sources,
        &timing(),
        past.sampling(),
        past.format(),
        &mut |n| {
            calls.push(n);
            Ok(false)
        },
        &mut || Ok(()),
    );
    assert!(matches!(
        denied,
        Err(OpenFxHostError::HostResourceRefused(
            mondrian_effects::EffectProcessorHostResourceRefusal::InputDelivery {
                required_bytes: 160
            }
        ))
    ));
    assert_eq!(calls, [160]);
    let delivery = Delivery::acquire(
        &sources,
        &timing(),
        past.sampling(),
        past.format(),
        &mut |_| Ok(true),
        &mut || Ok(()),
    )
    .unwrap()
    .unwrap();
    let path = delivery._file.path().to_owned();
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[..96], bytemuck::cast_slice::<_, u8>(past.pixels()));
    assert_eq!(&bytes[96..], bytemuck::cast_slice::<_, u8>(future.pixels()));
    assert_eq!(delivery.manifest.frames[1].offset, 96);
    drop(delivery);
    assert!(!path.exists());
    let mut bad = sources;
    bad[1].time = bad[0].time;
    let mut admitted = false;
    assert!(Delivery::acquire(
        &bad,
        &timing(),
        past.sampling(),
        past.format(),
        &mut |_| {
            admitted = true;
            Ok(true)
        },
        &mut || Ok(())
    )
    .is_err());
    assert!(!admitted);
    let canceled = Delivery::acquire(
        &sources,
        &timing(),
        past.sampling(),
        past.format(),
        &mut |_| panic!("canceled before admission"),
        &mut || Err(OpenFxHostError::Canceled),
    );
    assert!(matches!(canceled, Err(OpenFxHostError::Canceled)));
}

#[test]
fn child_source_mapping_rejects_malformed_storage_pixels_and_context_before_native_load() {
    let past = signal(2, 3, -2.0);
    let future = signal(4, 1, 1.0);
    let mut delivery = Delivery::acquire(
        &input_set(&past, &future),
        &timing(),
        past.sampling(),
        past.format(),
        &mut |_| Ok(true),
        &mut || Ok(()),
    )
    .unwrap()
    .unwrap();
    let mut prepare = prepare_source();
    let open = |m: &Manifest, p: &Prepare| {
        MappedSources::open(
            Some(m),
            #[cfg(target_os = "macos")]
            None,
            p,
            &timing(),
            past.sampling(),
            &mut || Ok(()),
        )
    };
    let mapped = open(&delivery.manifest, &prepare).unwrap();
    assert_eq!(mapped.frames.len(), 2);
    // SAFETY: the native span borrows this same still-live read-only mapping.
    let actual =
        unsafe { std::slice::from_raw_parts(mapped.frames[0].pixels.cast::<[f32; 4]>(), 6) };
    assert_eq!(actual, past.pixels());
    drop(mapped);
    for offset in [0, 95, 97, usize::MAX - 15] {
        delivery.manifest.frames[1].offset = offset;
        assert!(open(&delivery.manifest, &prepare).is_err());
    }
    delivery.manifest.frames[1].offset = 96;
    delivery.manifest.frames[1].time = -1.5;
    assert!(open(&delivery.manifest, &prepare).is_err());
    delivery.manifest.frames[1].time = 2.25;
    prepare.context = OpenFxContext::Generator;
    assert!(open(&delivery.manifest, &prepare).is_err());
    prepare.context = OpenFxContext::Filter;
    for len in [0, 159, 161] {
        delivery._file.file().set_len(len).unwrap();
        assert!(open(&delivery.manifest, &prepare).is_err());
    }
    delivery._file.file().set_len(160).unwrap();
    let mut bytes = [
        bytemuck::cast_slice(past.pixels()),
        bytemuck::cast_slice(future.pixels()),
    ]
    .concat();
    for lane in 0..4 {
        let saved = bytes[lane * 4..lane * 4 + 4].to_vec();
        bytes[lane * 4..lane * 4 + 4].copy_from_slice(&f32::NAN.to_ne_bytes());
        std::fs::write(delivery._file.path(), &bytes).unwrap();
        assert!(open(&delivery.manifest, &prepare).is_err());
        bytes[lane * 4..lane * 4 + 4].copy_from_slice(&saved);
    }
    std::fs::write(delivery._file.path(), &bytes).unwrap();
    prepare.input_alpha = mondrian_core::ColorFrameAlpha::Opaque;
    assert!(open(&delivery.manifest, &prepare).is_err());
    prepare.input_alpha = mondrian_core::ColorFrameAlpha::StraightFloat;
    assert!(open(&delivery.manifest, &prepare).is_ok());
    let stopped = MappedSources::open(
        Some(&delivery.manifest),
        #[cfg(target_os = "macos")]
        None,
        &prepare,
        &timing(),
        past.sampling(),
        &mut || Err(OpenFxHostError::Canceled),
    );
    assert!(matches!(stopped, Err(OpenFxHostError::Canceled)));

    // The current and late Source paths share OFX association codes, while
    // the original numeric alpha contract must still validate untrusted maps.
    use mondrian_core::ColorFrameAlpha::*;
    for (association, native_code) in [
        (StraightCoverage, 0),
        (PremultipliedCoverage, 1),
        (StraightFloat, 0),
        (PremultipliedFloat, 1),
        (Opaque, 2),
    ] {
        prepare.input_alpha = association;
        for alpha in [-0.25f32, 0.0, 0.5, 1.0, 1.25, f32::NAN, f32::INFINITY] {
            for pixel in bytes.chunks_exact_mut(16) {
                pixel[12..].copy_from_slice(&alpha.to_ne_bytes());
            }
            std::fs::write(delivery._file.path(), &bytes).unwrap();
            let mapped = open(&delivery.manifest, &prepare);
            let expected = match association {
                StraightCoverage | PremultipliedCoverage => {
                    alpha.is_finite() && (0.0..=1.0).contains(&alpha)
                }
                StraightFloat | PremultipliedFloat => alpha.is_finite(),
                Opaque => alpha == 1.0,
            };
            assert_eq!(mapped.is_ok(), expected, "{association:?}: {alpha}");
            if let Ok(mapped) = mapped {
                for frame in &mapped.frames {
                    assert_eq!(frame.alpha, native_code);
                }
                // SAFETY: both spans borrow the live immutable mapped owner.
                let actual = unsafe {
                    std::slice::from_raw_parts(mapped.frames[0].pixels.cast::<[f32; 4]>(), 6)
                };
                assert_eq!(
                    bytemuck::cast_slice::<_, u8>(actual),
                    &bytes[..96],
                    "native association lowering must not alter RGBA"
                );
            }
        }
    }
}

#[test]
#[ignore = "requires a fresh normal worker and SourceDeliveryProbe; finite native temporal control"]
fn actual_resident_source_delivery_preserves_pixels_owner_refusal_and_cancellation() {
    const TEST: &str = "openfx_host::resident::source_frames::tests::actual_resident_source_delivery_preserves_pixels_owner_refusal_and_cancellation";
    if !super::super::super::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_SOURCE_DELIVERY_BINARY").unwrap());
    let log = tempfile::NamedTempFile::new().unwrap();
    // This is an isolated single-test qualification process. Only its own
    // serially spawned workers consume this fixture-specific environment.
    unsafe {
        std::env::set_var("MONDRIAN_OPENFX_SOURCE_DELIVERY_LOG", log.path());
    }
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let current = signal(3, 2, 0.5);
    let future = signal(4, 1, 2.0);
    let prepare = || {
        OpenFxFilterSession::prepare(
            &helper,
            &inspection,
            "org.mondrian.fixture.source-delivery",
            3,
            2,
            current.format(),
            mondrian_effects::EffectProjectGeometry::new(
                3,
                2,
                mondrian_core::SampleAspectRatio::SQUARE,
            )
            .unwrap(),
            &mut || Ok(()),
        )
        .unwrap()
    };
    let mut session = prepare();
    let worker = session.worker_process_id();
    let mut native_owner = None;
    for pass in 0..4 {
        let past = signal(2, 3, -2.0 - pass as f32);
        let sources = input_set(&past, &future);
        let serial = session.sequence;
        let mut grants = Vec::new();
        let denied = session.render_observed_with_sources(
            &timing(),
            &BTreeMap::new(),
            &current,
            &sources,
            None,
            mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
            &mut |n| {
                grants.push(n);
                Ok(false)
            },
            &mut |_| Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable),
        );
        assert!(matches!(
            denied,
            Err(OpenFxHostError::HostResourceRefused(
                mondrian_effects::EffectProcessorHostResourceRefusal::InputDelivery {
                    required_bytes: 160
                }
            ))
        ));
        assert_eq!(grants, [160]);
        assert_eq!(session.sequence, serial);
        assert!(session.pending_inputs.is_empty());
        assert_eq!(session.process.state, ProcessState::Running);
        grants.clear();
        let denied_domain = session.render_observed_with_sources(
            &timing(),
            &BTreeMap::new(),
            &current,
            &sources,
            None,
            mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
            &mut |n| {
                grants.push(n);
                Ok(n == 160)
            },
            &mut |_| Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable),
        );
        assert!(matches!(
            denied_domain,
            Err(OpenFxHostError::PreflightBudgetRefused { required_bytes: 480, .. })
        ));
        assert_eq!(
            grants,
            [160, 480],
            "held inputs compose with the actual 320-byte output domain"
        );
        assert!(session.pending_inputs.is_empty());
        assert_eq!(session.process.state, ProcessState::Running);
        grants.clear();
        let output = session
            .render_observed_with_sources(
                &timing(),
                &BTreeMap::new(),
                &current,
                &sources,
                None,
                mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                &mut |n| {
                    grants.push(n);
                    Ok(true)
                },
                &mut |_| Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable),
            )
            .unwrap();
        assert_eq!(grants, [160, 480]);
        assert!(session.pending_inputs.is_empty());
        assert_eq!(session.worker_process_id(), worker);
        let feedback = session.take_feedback().unwrap();
        let owner = feedback.snapshot.native_owner();
        assert_eq!(*native_owner.get_or_insert(owner), owner);
        for i in 0..6 {
            let a = current.pixels()[i];
            let b = past.pixels()[(i + 1) % 6];
            let c = future.pixels()[(i + 2) % 4];
            let expected =
                std::array::from_fn::<_, 4, _>(|lane| a[lane] + 2.0 * b[lane] + 3.0 * c[lane]);
            assert_eq!(
                output.pixels()[i].map(f32::to_bits),
                expected.map(f32::to_bits),
                "pass {pass}, pixel {i}"
            );
        }
        let mut duplicate = sources;
        duplicate[1].time = duplicate[0].time;
        let serial = session.sequence;
        assert!(matches!(
            session.render_observed_with_sources(
                &timing(),
                &BTreeMap::new(),
                &current,
                &duplicate,
                None,
                mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                &mut |_| panic!("bad set before allocation"),
                &mut |_| Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
            ),
            Err(OpenFxHostError::Invalid(_))
        ));
        assert_eq!(session.sequence, serial);
    }
    session.shutdown().unwrap();
    assert_eq!(session.process.state, ProcessState::Settled);
    let actions = std::fs::read_to_string(log.path()).unwrap();
    assert_eq!(
        actions.lines().filter(|s| *s == "OfxActionCreateInstance").count(),
        1
    );
    assert_eq!(
        actions.lines().filter(|s| *s == "OfxImageEffectActionRender").count(),
        4
    );
    assert_eq!(
        actions.lines().filter(|s| *s == "OfxImageEffectActionGetFramesNeeded").count(),
        8,
        "each accepted and domain-refused invocation queries its own dependencies"
    );
    let mut dependencies_ready = false;
    for action in actions.lines() {
        if action == "OfxImageEffectActionGetFramesNeeded" {
            dependencies_ready = true;
        } else if action == "OfxImageEffectActionBeginSequenceRender" {
            assert!(dependencies_ready, "dependency query precedes DSP");
            dependencies_ready = false;
        }
    }
    assert_eq!(
        actions.lines().filter(|s| *s == "OfxActionDestroyInstance").count(),
        1
    );
    std::fs::write(log.path(), []).unwrap();
    unsafe {
        std::env::set_var("MONDRIAN_OPENFX_SOURCE_DELIVERY_WAIT", "1");
    }
    let mut session = prepare();
    let past = signal(2, 3, -3.0);
    let canceled = session.render_observed_with_sources(
        &timing(),
        &BTreeMap::new(),
        &current,
        &input_set(&past, &future),
        None,
        mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
        &mut |_| Ok(true),
        &mut |_| {
            if std::fs::read_to_string(log.path())
                .unwrap()
                .lines()
                .any(|s| s == "sources-held")
            {
                Err(OpenFxHostError::Canceled)
            } else {
                Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
            }
        },
    );
    assert!(matches!(canceled, Err(OpenFxHostError::Canceled)));
    assert_eq!(session.process.state, ProcessState::Settled);
    assert!(session.pending_inputs.is_empty());
    assert_eq!(current.pixels(), signal(3, 2, 0.5).pixels());
    std::fs::write(log.path(), []).unwrap();
    unsafe {
        std::env::remove_var("MONDRIAN_OPENFX_SOURCE_DELIVERY_WAIT");
        std::env::set_var("MONDRIAN_OPENFX_SOURCE_DELIVERY_BAD_DEPENDENCIES", "1");
    }
    let mut session = prepare();
    let invalid = session.render_observed_with_sources(
        &timing(),
        &BTreeMap::new(),
        &current,
        &input_set(&past, &future),
        None,
        mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
        &mut |_| Ok(true),
        &mut |_| Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable),
    );
    assert!(
        matches!(invalid, Err(OpenFxHostError::WorkerFailed(ref reason)) if reason == "native status 5")
    );
    assert_eq!(session.process.state, ProcessState::Settled);
    assert!(session.pending_inputs.is_empty());
    let actions = std::fs::read_to_string(log.path()).unwrap();
    assert_eq!(
        actions.lines().filter(|s| *s == "OfxImageEffectActionGetFramesNeeded").count(),
        1
    );
    for action in [
        "OfxImageEffectActionBeginSequenceRender",
        "OfxImageEffectActionRender",
        "OfxImageEffectActionEndSequenceRender",
    ] {
        assert!(
            !actions.lines().any(|s| s == action),
            "invalid dependencies cannot enter {action}"
        );
    }
    println!("Temporal source delivery: complete RGBA/same owner; dependency actions precede DSP; original refusals and cancellation preserved; malformed dependencies retire before DSP");
}

#[test]
fn source_delivery_preserves_continuous_support_through_manifest_and_mapping() {
    let data = signal(2, 3, -2.);
    let source = SourceFrame {
        time: -1.5,
        x: -2,
        y: 3,
        frame: data.view(),
        rod: source_input::InputBounds { x1: -2, y1: 3, x2: 0, y2: 6 },
        canonical_rod: [-1.875, 3.125, -0.125, 5.875],
    };
    let delivery = Delivery::acquire(
        &[source],
        &timing(),
        data.sampling(),
        data.format(),
        &mut |_| Ok(true),
        &mut || Ok(()),
    )
    .unwrap()
    .unwrap();
    let wire = serde_json::to_value(&delivery.manifest).unwrap();
    let mut missing = wire.clone();
    missing["frames"][0].as_object_mut().unwrap().remove("canonical_rod");
    assert!(serde_json::from_value::<Manifest>(missing).is_err());
    let manifest: Manifest = serde_json::from_value(wire).unwrap();
    let mapped = MappedSources::open(
        Some(&manifest),
        #[cfg(target_os = "macos")]
        None,
        &prepare_source(),
        &timing(),
        data.sampling(),
        &mut || Ok(()),
    )
    .unwrap()
    .into_single()
    .unwrap();
    let view = mapped.view();
    assert_eq!(
        view.canonical_rod.map(f64::to_bits),
        source.canonical_rod.map(f64::to_bits)
    );
    assert_eq!(view.rod, source.rod);
    // SAFETY: the original immutable mapping retains this exact admitted span.
    assert_eq!(
        unsafe { std::slice::from_raw_parts(view.pixels.cast::<[f32; 4]>(), data.pixels().len()) },
        data.pixels()
    );
    let bad = SourceFrame { canonical_rod: [-2., 3., 1., 6.], ..source };
    assert!(Delivery::acquire(
        &[bad],
        &timing(),
        data.sampling(),
        data.format(),
        &mut |_| panic!("reject inconsistent support before source copy"),
        &mut || Ok(())
    )
    .is_err());
}

#[test]
fn regional_source_does_not_require_a_complete_rod_allocation() {
    let data = signal(1, 1, 0.5);
    let source = SourceFrame {
        time: -1.5,
        x: 0,
        y: 0,
        frame: data.view(),
        rod: source_input::InputBounds { x1: -4096, y1: -4096, x2: 4096, y2: 4096 },
        canonical_rod: [-4096., -4096., 4096., 4096.],
    };
    let mut grants = Vec::new();
    let delivery = Delivery::acquire(
        &[source],
        &timing(),
        data.sampling(),
        data.format(),
        &mut |bytes| {
            grants.push(bytes);
            Ok(true)
        },
        &mut || Ok(()),
    )
    .unwrap()
    .unwrap();
    assert_eq!(grants, [std::mem::size_of_val(data.pixels())]);
    let mapped = MappedSources::open(
        Some(&delivery.manifest),
        #[cfg(target_os = "macos")]
        None,
        &prepare_source(),
        &timing(),
        data.sampling(),
        &mut || Ok(()),
    )
    .unwrap();
    assert!(mapped.require_full_images().is_err());
    assert_eq!(
        mapped.into_single().unwrap().view().canonical_rod,
        source.canonical_rod
    );
}

#[test]
fn full_source_backing_may_enclose_support_and_grants_use_actual_allocation() {
    let data = signal(4, 5, -2.);
    let source = SourceFrame {
        time: -1.5,
        x: -3,
        y: 2,
        frame: data.view(),
        rod: source_input::InputBounds { x1: -2, y1: 3, x2: 0, y2: 6 },
        canonical_rod: [-1.875, 3.125, -0.125, 5.875],
    };
    let bytes = std::mem::size_of_val(data.pixels());
    assert!(bytes > 2 * 3 * std::mem::size_of::<[f32; 4]>());
    let mut grants = Vec::new();
    assert!(Delivery::acquire(
        &[source],
        &timing(),
        data.sampling(),
        data.format(),
        &mut |n| {
            grants.push(n);
            Ok(n < bytes)
        },
        &mut || Ok(())
    )
    .is_err());
    assert_eq!(
        grants,
        [bytes],
        "the support area is not an allocation grant"
    );
    let delivery = Delivery::acquire(
        &[source],
        &timing(),
        data.sampling(),
        data.format(),
        &mut |n| Ok(n == bytes),
        &mut || Ok(()),
    )
    .unwrap()
    .unwrap();
    let mapped = MappedSources::open(
        Some(&delivery.manifest),
        #[cfg(target_os = "macos")]
        None,
        &prepare_source(),
        &timing(),
        data.sampling(),
        &mut || Ok(()),
    )
    .unwrap();
    mapped.require_full_images().unwrap();
    let full = mapped.into_single().unwrap();
    let view = full.view();
    assert_eq!((view.x, view.y, view.width, view.height), (-3, 2, 4, 5));
    assert_eq!(view.rod, source.rod);
    assert_eq!(view.canonical_rod, source.canonical_rod);
    assert_eq!(view.bytes, bytes);
    // SAFETY: the original immutable mapping owns the complete admitted backing.
    assert_eq!(
        unsafe { std::slice::from_raw_parts(view.pixels.cast::<[f32; 4]>(), data.pixels().len()) },
        data.pixels()
    );
    // These payloads overlap support but do not cover its complete pixel domain.
    for (x, y, w, h) in [(-3, 2, 2, 3), (-1, 4, 2, 3)] {
        let partial = signal(w, h, 0.5);
        let piece = SourceFrame { x, y, frame: partial.view(), ..source };
        let delivery = Delivery::acquire(
            &[piece],
            &timing(),
            partial.sampling(),
            partial.format(),
            &mut |_| Ok(true),
            &mut || Ok(()),
        )
        .unwrap()
        .unwrap();
        let mapped = MappedSources::open(
            Some(&delivery.manifest),
            #[cfg(target_os = "macos")]
            None,
            &prepare_source(),
            &timing(),
            partial.sampling(),
            &mut || Ok(()),
        )
        .unwrap();
        assert!(
            mapped.require_full_images().is_err(),
            "overlap is not full coverage"
        );
    }
    let disjoint = SourceFrame { x: 9, y: 9, ..source };
    assert!(Delivery::acquire(
        &[disjoint],
        &timing(),
        data.sampling(),
        data.format(),
        &mut |_| panic!("reject disjoint backing before copying"),
        &mut || Ok(())
    )
    .is_err());
}

#[test]
fn byte_rgba_rows_preserve_scalar_rounding_and_channel_order() {
    let scale = f32::from(u8::MAX);
    let row: Vec<_> = (0..u8::MAX)
        .map(|code| {
            let midpoint = ((f32::from(code) + 0.5) / scale).to_bits();
            [
                f32::from_bits(midpoint - 1),
                f32::from_bits(midpoint),
                f32::from_bits(midpoint + 1),
                f32::from(u8::MAX - code) / scale,
            ]
        })
        .collect();
    let source = &row[1..];
    let expected: Vec<_> = source.iter().flatten().copied().map(quantize_byte).collect();
    let mut guarded = vec![0xa5; expected.len() + 2];
    pack_narrow_row(
        &mut guarded[1..=expected.len()],
        source,
        SourceLayout {
            components: OpenFxClipComponent::Rgba,
            depth: NativePixelDepth::Byte,
        },
    )
    .unwrap();
    assert_eq!(&guarded[1..=expected.len()], expected);
    assert_eq!((guarded[0], guarded[expected.len() + 1]), (0xa5, 0xa5));
}

#[test]
fn half_source_rows_encode_signed_hdr_and_reject_overflow() {
    let mut words = [0; 9];
    let layout = SourceLayout {
        components: OpenFxClipComponent::Rgb,
        depth: NativePixelDepth::Half,
    };
    let samples = [
        [2.0, -3.0, -0.0, 1.0],
        [
            2_f32.powi(-24),
            1.0 + 2_f32.powi(-11),
            1.0 + 3.0 * 2_f32.powi(-11),
            1.0,
        ],
        [65504.0, -65504.0, 0.0, 1.0],
    ];
    pack_narrow_row(bytemuck::cast_slice_mut(&mut words), &samples, layout).unwrap();
    assert_eq!(
        words,
        [0x4000_u16, 0xc200, 0x8000, 1, 0x3c00, 0x3c02, 0x7bff, 0xfbff, 0]
    );

    assert!(pack_narrow_row(
        bytemuck::cast_slice_mut(&mut words[..3]),
        &[[65520.0, 0.0, 0.0, 1.0]],
        layout,
    )
    .is_err());
}

#[test]
fn half_rgba_rows_preserve_rounding_tails_and_finite_admission() {
    let layout = SourceLayout {
        components: OpenFxClipComponent::Rgba,
        depth: NativePixelDepth::Half,
    };
    let samples = [
        [-0.0, 2_f32.powi(-24), 1.0 + 2_f32.powi(-11), 2049.0],
        [65504.0, -65504.0, 1.0 + 3.0 * 2_f32.powi(-11), 0.5],
    ];
    let expected = [
        [0x8000, 0x0001, 0x3c00, 0x6800],
        [0x7bff, 0xfbff, 0x3c02, 0x3800],
    ];
    for width in 1..=9 {
        let row: Vec<_> = samples.into_iter().cycle().take(width).collect();
        let guard = 0xa5a5u16;
        let mut packed = vec![guard; width * 4 + 2];
        let (before, rest) = packed.split_first_mut().unwrap();
        let (after, lanes) = rest.split_last_mut().unwrap();
        pack_narrow_row(bytemuck::cast_slice_mut(lanes), &row, layout).unwrap();
        for (actual, expected) in lanes.chunks_exact(4).zip(expected.iter().cycle()) {
            assert_eq!(actual, expected);
        }
        assert_eq!((*before, *after), (guard, guard));
    }

    for bad in [65520.0, -65520.0, f32::INFINITY, f32::NAN] {
        let mut row = [samples[0]; 3];
        row[2][3] = bad;
        let mut words = [0u16; 12];
        assert!(pack_narrow_row(bytemuck::cast_slice_mut(&mut words), &row, layout).is_err());
    }
}

#[test]
fn short_rgba_rows_match_scalar_across_every_quantization_boundary() {
    let scale = f32::from(u16::MAX);
    let mut pixels = vec![
        [0.0; 4], // Drop the first pixel to offset the row from the allocation start.
        [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.0],
        [f32::from_bits(0x7f80_0001), -f32::NAN, 0.5, 0.75],
        [-0.25, 1.25, f32::from_bits(1), 1.0],
    ];
    for code in 0..u16::MAX {
        let midpoint = ((f32::from(code) + 0.5) / scale).to_bits();
        pixels.push([
            f32::from_bits(midpoint - 1),
            f32::from_bits(midpoint),
            f32::from_bits(midpoint + 1),
            f32::from(code) / scale,
        ]);
    }

    let layout = SourceLayout {
        components: OpenFxClipComponent::Rgba,
        depth: NativePixelDepth::Short,
    };
    let row = &pixels[1..];
    for source in (0..=9).map(|width| &row[..width]).chain([row]) {
        let expected: Vec<_> = source.iter().flatten().copied().map(quantize_short).collect();
        let mut destination = vec![17u16; expected.len() + 2];
        pack_narrow_row(
            bytemuck::cast_slice_mut(&mut destination[1..=expected.len()]),
            source,
            layout,
        )
        .unwrap();
        assert_eq!(destination[0], 17);
        assert_eq!(&destination[1..=expected.len()], expected);
        assert_eq!(destination[expected.len() + 1], 17);
        short_rgba::assert_supported_kernels_match(source, &expected);
    }
}

#[test]
fn packed_region_delivery_admits_only_the_selected_channels() {
    let mut pixels = signal(3, 2, 0.5);
    for (index, pixel) in pixels.pixels_mut().iter_mut().enumerate() {
        *pixel = [
            2.0 + index as f32,
            -3.0 - index as f32,
            0.5,
            index as f32 / 8.0,
        ];
    }
    let timing = timing();
    let rgba = SourceFrameDomain::connected(
        timing.frame,
        timing.first_frame,
        timing.last_frame,
        pixels.sampling(),
        pixels.format(),
    )
    .unwrap();
    let rod = source_input::InputBounds { x1: -2, y1: 3, x2: 1, y2: 5 };
    let source = SourceFrame {
        time: timing.frame,
        x: rod.x1,
        y: rod.y1,
        frame: pixels.view(),
        rod,
        canonical_rod: rod.canonical_region(pixels.sampling()).unwrap(),
    };
    let selected = source_input::InputBounds { x1: -1, x2: 1, ..rod };
    let alpha_float = [0.125f32, 0.25, 0.5, 0.625];
    let rgb_float = [
        3.0f32, -4.0, 0.5, 4.0, -5.0, 0.5, 6.0, -7.0, 0.5, 7.0, -8.0, 0.5,
    ];
    let rgba_byte = [
        255, 0, 128, 32, 255, 0, 128, 64, 255, 0, 128, 128, 255, 0, 128, 159,
    ];
    let rgb_byte = [255, 0, 128, 255, 0, 128, 255, 0, 128, 255, 0, 128];
    let alpha_byte = [32, 64, 128, 159];
    let rgba_short = [
        65535u16, 0, 32768, 8192, 65535, 0, 32768, 16384, 65535, 0, 32768, 32768, 65535, 0, 32768,
        40959,
    ];
    let rgb_short = [
        65535u16, 0, 32768, 65535, 0, 32768, 65535, 0, 32768, 65535, 0, 32768,
    ];
    let alpha_short = [8192u16, 16384, 32768, 40959];
    use NativePixelDepth::{Byte, Float, Short};
    use OpenFxClipComponent::{Alpha, Rgb, Rgba};
    let cases: [(_, _, &[u8]); 8] = [
        (Alpha, Float, bytemuck::cast_slice(&alpha_float)),
        (Rgb, Float, bytemuck::cast_slice(&rgb_float)),
        (Rgba, Byte, &rgba_byte),
        (Rgb, Byte, &rgb_byte),
        (Alpha, Byte, &alpha_byte),
        (Rgba, Short, bytemuck::cast_slice(&rgba_short)),
        (Rgb, Short, bytemuck::cast_slice(&rgb_short)),
        (Alpha, Short, bytemuck::cast_slice(&alpha_short)),
    ];
    for (components, depth, expected) in cases {
        let layout = SourceLayout { components, depth };
        let domain = SourceFrameDomain { layout, ..rgba };
        let required = expected.len();
        let mut requests = Vec::new();
        let delivery = Delivery::acquire_frame(
            source,
            domain,
            Some(selected),
            SourceReuse::default(),
            #[cfg(target_os = "macos")]
            None,
            &mut |service| {
                if let DeliveryService::Memory(bytes) = service {
                    requests.push(bytes);
                }
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(requests, [required]);
        assert_eq!(delivery.manifest.bytes(), required);
        let mapped =
            MappedSources::open_in_domain(Some(&delivery.manifest), domain, &mut || Ok(()))
                .unwrap();
        assert_eq!(mapped.frames[0].rod, rod);
        assert_eq!(&mapped._mapping.as_ref().unwrap()[..], expected);
        // Byte RGBA and Float Alpha both occupy four bytes per pixel.
        let mismatched = if depth == NativePixelDepth::Byte {
            rgba.with_components(OpenFxClipComponent::Alpha)
        } else {
            rgba
        };
        assert!(MappedSources::open_in_domain(
            Some(&delivery.manifest),
            mismatched,
            &mut || Ok(()),
        )
        .is_err());
        let denied = Delivery::acquire_frame(
            source,
            domain,
            Some(selected),
            SourceReuse::default(),
            #[cfg(target_os = "macos")]
            None,
            &mut |service| Ok(!matches!(service, DeliveryService::Memory(_))),
        );
        assert!(matches!(
            denied,
            Err(OpenFxHostError::HostResourceRefused(
                mondrian_effects::EffectProcessorHostResourceRefusal::InputDelivery { required_bytes }
            )) if required_bytes == required
        ));
    }
}

#[cfg(target_os = "macos")]
#[test]
fn staged_source_fileports_queue_only_on_publication_and_keep_manifest_order() {
    let (mut sender, receiver) = source_transfer::test_pair();

    let pixels = signal(3, 2, 0.5);
    let bounds = source_input::InputBounds { x1: 0, y1: 0, x2: 3, y2: 2 };
    let timing = timing();
    let domain = SourceFrameDomain::connected(
        timing.frame,
        timing.first_frame,
        timing.last_frame,
        pixels.sampling(),
        pixels.format(),
    )
    .unwrap();
    let stage = |time, sender: &mut source_transfer::Sender| {
        Delivery::acquire_in_domain(
            &[SourceFrame {
                time,
                x: 0,
                y: 0,
                frame: pixels.view(),
                rod: bounds,
                canonical_rod: bounds.canonical_region(pixels.sampling()).unwrap(),
            }],
            domain,
            Some(sender),
            &mut |request| {
                if let DeliveryService::Memory(bytes) = request {
                    let logical = std::mem::size_of_val(pixels.pixels());
                    assert_eq!(
                        bytes,
                        crate::openfx_host::shared_frame_tests::expected_viewport_extent(logical)
                    );
                }
                Ok(true)
            },
        )
        .unwrap()
        .unwrap()
    };
    let dropped = stage(-1., &mut sender);
    let first = stage(-0.5, &mut sender);
    let second = stage(timing.frame, &mut sender);
    let ManifestBacking::Fileport { ticket } = dropped.manifest.backing else {
        panic!("macOS stages on the descriptor channel");
    };
    drop(dropped);
    assert!(receiver.receive(ticket, source_transfer::Access::ReadOnly).is_err());

    let mut pending = Vec::new();
    let first = first.publish(Some(&sender), &mut pending).unwrap();
    let second = second.publish(Some(&sender), &mut pending).unwrap();
    for (manifest, time) in [(&first, -0.5), (&second, timing.frame)] {
        let mapped =
            MappedSources::open_bound(Some(manifest), Some(&receiver), domain, &mut || Ok(()))
                .unwrap();
        assert_eq!(mapped.frames.len(), 1);
        assert_eq!(mapped.frames[0].time, time);
    }
}
