//! Full-image transport through the normal Product, independently observed via SDK counters.
use super::{app_host, output_domain};
use app_host::openfx_host::{OpenFxHostError, OpenFxProducedImage};
use mondrian_core::{ColorFrameAlpha, ImageSampling};

fn pixels(
    image: &OpenFxProducedImage,
    bounds: [i32; 4],
    origin: [i32; 2],
    alpha: ColorFrameAlpha,
    renders: f32,
) -> f32 {
    assert_eq!(image.pixel_bounds(), bounds);
    assert_eq!(image.domain().pixel_region(), bounds);
    assert_eq!(image.format().alpha(), alpha);
    let (frame, actual_origin) = image.image().expect("nonempty actual support owns pixels");
    assert_eq!(
        actual_origin, origin,
        "origin uses the producer viewport, not the allocation height"
    );
    assert_eq!(frame.extent().width(), (bounds[2] - bounds[0]) as u32);
    assert_eq!(frame.extent().height(), (bounds[3] - bounds[1]) as u32);
    assert_eq!(frame.sampling(), image.domain().sampling());
    assert_eq!(frame.format(), image.format());
    let layout = image.layout();
    assert_eq!(layout.raster(), Some((frame.extent(), origin)));
    assert_eq!(layout.format(), frame.format());
    assert_eq!(layout.domain(), image.domain());
    assert_eq!(layout.pixel_bytes(), std::mem::size_of_val(frame.pixels()));
    assert_eq!(
        layout.row_bytes(),
        frame.extent().width() as usize * std::mem::size_of::<[f32; 4]>()
    );
    let changes = frame.pixels()[0][1];
    let expected_alpha = if alpha == ColorFrameAlpha::Opaque {
        1.
    } else {
        1.5
    };
    assert!(frame.pixels().iter().all(|p| *p == [renders, changes, -2., expected_alpha]),
        "every pixel outside the viewport must be rendered exactly once, preserving HDR and negative values");
    changes
}

pub(super) fn repeated() {
    let mut session = output_domain::selected();
    let pid = session.worker_process_id();
    let params = output_domain::parameters(0.25);
    let first_layout = session
        .query_image_layout(
            &params.timing,
            &params.values,
            None,
            ImageSampling::UNIT_SQUARE,
            &mut || Ok(()),
        )
        .unwrap();
    let first_query = session.take_feedback().unwrap();
    let first = session
        .produce_image(
            &params.timing,
            &params.values,
            None,
            ImageSampling::UNIT_SQUARE,
            &mut || Ok(()),
        )
        .unwrap();
    assert_eq!(first.layout(), first_layout);
    let changes = pixels(
        &first,
        [-2, -2, 10, 4],
        [-2, -1],
        ColorFrameAlpha::PremultipliedFloat,
        1.,
    );
    let native_owner = session.take_feedback().unwrap().snapshot.native_owner();
    assert_eq!(native_owner, first_query.snapshot.native_owner());
    let retained = first.image().unwrap().0.pixels().to_vec();
    for (sampling, bounds, origin, renders) in [
        (output_domain::sampling(false), [-1, -2, 5, 4], [-1, -1], 2.),
        (output_domain::sampling(true), [-1, -1, 3, 2], [-1, 1], 3.),
    ] {
        let layout = session
            .query_image_layout(&params.timing, &params.values, None, sampling, &mut || {
                Ok(())
            })
            .unwrap();
        assert_eq!(
            session.take_feedback().unwrap().snapshot.native_owner(),
            native_owner
        );
        let image = session
            .produce_image(&params.timing, &params.values, None, sampling, &mut || {
                Ok(())
            })
            .unwrap();
        assert_eq!(image.layout(), layout);
        assert_eq!(
            pixels(
                &image,
                bounds,
                origin,
                ColorFrameAlpha::PremultipliedFloat,
                renders
            ),
            changes
        );
        assert_eq!(
            session.take_feedback().unwrap().snapshot.native_owner(),
            native_owner
        );
    }
    let edited = output_domain::parameters(0.75);
    let layout = session
        .query_image_layout(
            &edited.timing,
            &edited.values,
            None,
            ImageSampling::UNIT_SQUARE,
            &mut || Ok(()),
        )
        .unwrap();
    let image = session
        .produce_image(
            &edited.timing,
            &edited.values,
            None,
            ImageSampling::UNIT_SQUARE,
            &mut || Ok(()),
        )
        .unwrap();
    assert_eq!(image.layout(), layout);
    assert_eq!(
        pixels(
            &image,
            [-4, -1, 12, 5],
            [-4, -2],
            ColorFrameAlpha::Opaque,
            4.
        ),
        changes + 1.
    );
    let empty = output_domain::parameters(-0.25);
    let layout = session
        .query_image_layout(
            &empty.timing,
            &empty.values,
            None,
            output_domain::sampling(true),
            &mut || Ok(()),
        )
        .unwrap();
    assert_eq!(layout.raster(), None);
    assert_eq!((layout.pixel_bytes(), layout.row_bytes()), (0, 0));
    let image = session
        .produce_image(
            &empty.timing,
            &empty.values,
            None,
            output_domain::sampling(true),
            &mut || Ok(()),
        )
        .unwrap();
    assert_eq!(image.layout(), layout);
    assert_eq!(image.domain().canonical_region(), [0.5, 0.5, 0.5, 1.5]);
    assert_eq!(image.pixel_bounds(), [0; 4]);
    assert!(
        image.image().is_none(),
        "empty support cannot fabricate pixels"
    );
    assert_eq!(image.format().alpha(), ColorFrameAlpha::PremultipliedFloat);
    let layout = session
        .query_image_layout(
            &params.timing,
            &params.values,
            None,
            ImageSampling::UNIT_SQUARE,
            &mut || Ok(()),
        )
        .unwrap();
    let image = session
        .produce_image(
            &params.timing,
            &params.values,
            None,
            ImageSampling::UNIT_SQUARE,
            &mut || Ok(()),
        )
        .unwrap();
    assert_eq!(image.layout(), layout);
    assert_eq!(
        pixels(
            &image,
            [-2, -2, 10, 4],
            [-2, -1],
            ColorFrameAlpha::PremultipliedFloat,
            5.
        ),
        changes + 3.
    );
    assert_eq!(
        session.take_feedback().unwrap().snapshot.native_owner(),
        native_owner
    );
    assert_eq!(session.worker_process_id(), pid);
    session.shutdown().unwrap();
    assert_eq!(
        first.image().unwrap().0.pixels(),
        retained,
        "returned image outlives subsequent invocations and native retirement"
    );
}

pub(super) fn cancel() {
    let signal = std::path::PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_QUERY_SIGNAL").expect("owned query signal"),
    );
    assert!(!signal.exists());
    let mut session = output_domain::selected();
    let params = output_domain::parameters(3.);
    let result = session.produce_image(
        &params.timing,
        &params.values,
        None,
        ImageSampling::UNIT_SQUARE,
        &mut || {
            if signal.exists() {
                Err(OpenFxHostError::Canceled)
            } else {
                Ok(())
            }
        },
    );
    assert!(
        signal.is_file(),
        "stop must enter actual plugin metadata work"
    );
    assert!(
        matches!(result, Err(OpenFxHostError::Canceled)),
        "original owner stop wins: {result:?}"
    );
    session.shutdown().unwrap();
}

pub(super) fn cancel_layout() {
    let signal = std::path::PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_QUERY_SIGNAL").expect("owned query signal"),
    );
    assert!(!signal.exists());
    let mut session = output_domain::selected();
    let params = output_domain::parameters(3.);
    let result = session.query_image_layout(
        &params.timing,
        &params.values,
        None,
        ImageSampling::UNIT_SQUARE,
        &mut || {
            if signal.exists() {
                Err(OpenFxHostError::Canceled)
            } else {
                Ok(())
            }
        },
    );
    assert!(
        signal.is_file(),
        "layout cancellation must enter actual plugin metadata work"
    );
    assert!(
        matches!(result, Err(OpenFxHostError::Canceled)),
        "original layout owner stop wins: {result:?}"
    );
    session.shutdown().unwrap();
}

#[test]
#[ignore = "normal Product and GeneralProbe domain-query, with only-rgb, only-alpha or switch-components"]
fn native_packed_output_reaches_graph_rgba_with_exact_stride_and_coverage() {
    super::enter(
        "native_packed_output_reaches_graph_rgba_with_exact_stride_and_coverage",
        "domain-query",
    );
    let mode = std::env::var("MONDRIAN_OPENFX_GENERAL_DOMAIN_CASE").unwrap();
    assert!(matches!(
        mode.as_str(),
        "only-rgb" | "only-alpha" | "switch-components"
    ));
    let mut session = output_domain::selected();
    let owner = session.processor_owner();
    let pid = session.worker_process_id();
    let sampling = ImageSampling::UNIT_SQUARE;
    for value in [0.25, 0.75] {
        let params = output_domain::parameters(value);
        let alpha_only = mode == "only-alpha" || mode == "switch-components" && value >= 0.5;
        let alpha = if alpha_only {
            ColorFrameAlpha::StraightFloat
        } else {
            ColorFrameAlpha::Opaque
        };
        let expected = |x: i32, y: i32| {
            if alpha_only {
                [
                    0.0,
                    0.0,
                    0.0,
                    (x + 2) as f32 * 0.125 + (y + 2) as f32 * 0.25,
                ]
            } else {
                [x as f32 * 0.5, y as f32 * 0.25, -2.0, 1.0]
            }
        };
        let verify = |frame: &mondrian_effects::EffectFloatFrame, bounds: [i32; 4]| {
            let [x1, y1, x2, y2] = bounds;
            let width = (x2 - x1) as usize;
            assert_eq!(frame.extent().width() as usize, width);
            assert_eq!(frame.extent().height(), (y2 - y1) as u32);
            assert_eq!(frame.format().alpha(), alpha);
            for (index, pixel) in frame.pixels().iter().enumerate() {
                let x = x1 + (index % width) as i32;
                let y = y2 - 1 - (index / width) as i32;
                assert_eq!(*pixel, expected(x, y), "native pixel ({x},{y})");
            }
        };
        let layout = session
            .query_image_layout(&params.timing, &params.values, None, sampling, &mut || {
                Ok(())
            })
            .unwrap();
        let full = session
            .produce_image(&params.timing, &params.values, None, sampling, &mut || {
                Ok(())
            })
            .unwrap();
        assert_eq!(full.layout(), layout);
        verify(full.image().unwrap().0, full.pixel_bounds());
        let selection = [-1, -1, 1, 1];
        let region = session
            .produce_image_region(
                &params.timing,
                &params.values,
                None,
                sampling,
                selection,
                &mut || Ok(()),
            )
            .unwrap();
        assert_eq!(region.pixel_bounds(), selection);
        assert_eq!(region.domain(), full.domain());
        verify(region.image().unwrap().0, selection);
        let viewport = session
            .generate(&params.timing, sampling, &params.values, &mut || Ok(()))
            .unwrap();
        verify(&viewport, [0, 0, 4, 3]);
        assert_eq!(session.processor_owner(), owner);
        assert_eq!(session.worker_process_id(), pid);
        verify(full.image().unwrap().0, full.pixel_bounds());
    }
    session.shutdown().unwrap();
}
