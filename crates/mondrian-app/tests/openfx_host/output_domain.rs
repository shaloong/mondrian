//! Independent SDK counters distinguish metadata work from rendering and edits.
use super::{app_host, fixture};
use app_host::openfx_host::{
    OpenFxContext, OpenFxFilterSession, OpenFxHostError, OpenFxInputLayout,
};
use mondrian_core::{ColorFrameAlpha, ImageSampling, Rational, SampleAspectRatio};
use mondrian_effects::{
    EffectColorDomain, EffectProjectGeometry, EffectValueFormat, EffectWorkingPrecision,
};

pub(super) fn sampling(reduced: bool) -> ImageSampling {
    ImageSampling::new(
        SampleAspectRatio::new(2, 1).unwrap(),
        [Rational::new(1, if reduced { 2 } else { 1 }); 2],
    )
    .unwrap()
}

pub(super) fn selected() -> OpenFxFilterSession {
    let (helper, inspection, plugin, description) = fixture::selected(super::describe_public);
    let layout = OpenFxInputLayout::named(&description, vec![]).unwrap();
    OpenFxFilterSession::prepare_selected_with_layout(
        &helper,
        &inspection,
        &plugin,
        4,
        3,
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightFloat,
        ),
        EffectProjectGeometry::new(4, 3, SampleAspectRatio::SQUARE).unwrap(),
        OpenFxContext::General,
        layout,
        &mut || Ok(()),
    )
    .unwrap()
}

pub(super) fn parameters(value: f64) -> app_host::openfx_effect::OpenFxGraphParameters {
    let mut params = fixture::parameters(2.25, 0);
    params.values.get_mut("Transition").unwrap().value =
        app_host::openfx_host::OpenFxParameterValue::Double(value);
    params
}

pub(super) fn repeated() {
    let mut session = selected();
    let pid = session.worker_process_id();
    let params = parameters(0.25);
    let mut native_owner = None;
    for reduced in [false, false, true, false] {
        let domain = session
            .query_output_domain(
                &params.timing,
                &params.values,
                None,
                sampling(reduced),
                &mut || Ok(()),
            )
            .unwrap();
        assert_eq!(
            domain.alpha(),
            ColorFrameAlpha::PremultipliedFloat,
            "actual preferences differ from StraightFloat request"
        );
        assert_eq!(domain.canonical_region(), [-2., -2., 10., 4.]);
        assert_eq!(
            domain.pixel_region(),
            if reduced {
                [-1, -1, 3, 2]
            } else {
                [-1, -2, 5, 4]
            }
        );
        let feedback = session.take_feedback().unwrap();
        let owner = feedback.snapshot.native_owner();
        assert_eq!(*native_owner.get_or_insert(owner), owner);
        assert_eq!(session.worker_process_id(), pid);
    }
    let first = session
        .generate(&params.timing, sampling(false), &params.values, &mut || {
            Ok(())
        })
        .unwrap();
    assert_eq!(first.format().alpha(), ColorFrameAlpha::PremultipliedFloat);
    assert!(
        first.pixels().iter().all(|p| p[0] == 1. && p[2..] == [-2., 1.5]),
        "domain queries must not execute Render"
    );
    let initial_changes = first.pixels()[0][1];
    let params = parameters(0.75);
    for _ in 0..2 {
        let domain = session
            .query_output_domain(
                &params.timing,
                &params.values,
                None,
                sampling(false),
                &mut || Ok(()),
            )
            .unwrap();
        assert_eq!(domain.alpha(), ColorFrameAlpha::Opaque);
        assert_eq!(domain.canonical_region(), [-4., -1., 12., 5.]);
        assert_eq!(domain.pixel_region(), [-2, -1, 6, 5]);
        assert_eq!(
            session.take_feedback().unwrap().snapshot.native_owner(),
            native_owner.unwrap()
        );
    }
    let second = session
        .generate(&params.timing, sampling(false), &params.values, &mut || {
            Ok(())
        })
        .unwrap();
    assert_eq!(second.format().alpha(), ColorFrameAlpha::Opaque);
    assert!(
        second.pixels().iter().all(|p| *p == [2., initial_changes + 1., -2., 1.]),
        "query/render must not replay an authored change"
    );
    let empty = parameters(-0.25);
    let domain = session
        .query_output_domain(
            &empty.timing,
            &empty.values,
            None,
            sampling(false),
            &mut || Ok(()),
        )
        .unwrap();
    assert_eq!(domain.canonical_region(), [0.5, 0.5, 0.5, 1.5]);
    assert_eq!(domain.pixel_region(), [0; 4]);
    assert_eq!(domain.alpha(), ColorFrameAlpha::PremultipliedFloat);
    let third = session
        .generate(&params.timing, sampling(false), &params.values, &mut || {
            Ok(())
        })
        .unwrap();
    assert!(third.pixels().iter().all(|p| *p == [3., initial_changes + 3., -2., 1.]));
    assert_eq!(
        session.take_feedback().unwrap().snapshot.native_owner(),
        native_owner.unwrap()
    );
    assert_eq!(session.worker_process_id(), pid);
    session.shutdown().unwrap();
}

pub(super) fn invalid_region() {
    let mut session = selected();
    let params = parameters(2.);
    let error = session
        .query_output_domain(
            &params.timing,
            &params.values,
            None,
            sampling(false),
            &mut || Ok(()),
        )
        .unwrap_err();
    assert!(
        matches!(error, OpenFxHostError::WorkerFailed(_)),
        "bad RoD cannot become empty support: {error:?}"
    );
    drop(session);
    let mut repaired = selected();
    let params = parameters(0.25);
    let domain = repaired
        .query_output_domain(
            &params.timing,
            &params.values,
            None,
            sampling(false),
            &mut || Ok(()),
        )
        .unwrap();
    assert_eq!(domain.pixel_region(), [-1, -2, 5, 4]);
    let output = repaired
        .generate(&params.timing, sampling(false), &params.values, &mut || {
            Ok(())
        })
        .unwrap();
    assert!(output.pixels().iter().all(|p| p[0] == 1.));
    repaired.shutdown().unwrap();
}

pub(super) fn cancel() {
    let signal = std::path::PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_QUERY_SIGNAL").expect("owned query signal"),
    );
    assert!(!signal.exists());
    let mut session = selected();
    let params = parameters(3.);
    let result = session.query_output_domain(
        &params.timing,
        &params.values,
        None,
        sampling(false),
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
        "cancel must enter the actual plugin RoD action"
    );
    assert!(
        matches!(result, Err(OpenFxHostError::Canceled)),
        "original owner stop must win: {result:?}"
    );
    session.shutdown().unwrap();
}
