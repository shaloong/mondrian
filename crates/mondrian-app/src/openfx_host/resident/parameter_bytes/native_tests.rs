use super::*;
use mondrian_core::automation::{
    InterpolationType, PropertyBag, PropertyDescriptor, PropertyValue,
};
use mondrian_core::{ColorFrameAlpha, ImageSampling, Rational, SampleAspectRatio, TimeScale};
use mondrian_effects::{
    EffectColorDomain, EffectFloatFrame, EffectFrameExtent, EffectValueFormat,
    EffectWorkingPrecision,
};

const FRAME_RATE: Rational = Rational::FPS_23976;
// Projecting author seconds and the frame rate separately before multiplying
// makes this exact key round above its authored frame.
const FUTURE_FRAME: i64 = 9;
const BEFORE: u8 = 13;
const AFTER: u8 = 27;

fn authored_bindings(
    future: u8,
    additions: &[(i64, Vec<u8>)],
) -> BTreeMap<String, OpenFxParameterBinding> {
    let mut properties = PropertyBag::default();
    properties.define(
        PropertyDescriptor::new(
            "payload",
            "Payload",
            PropertyValue::Bytes(ParameterBytes::new(vec![BEFORE]).unwrap()),
        )
        .with_animatable(true),
    );
    properties.enable_animation("payload", TimelineTime::ZERO).unwrap();
    for (frame, bytes) in [(2, Vec::new()), (FUTURE_FRAME, vec![future])]
        .into_iter()
        .chain(additions.iter().cloned())
    {
        properties
            .write_value(
                "payload",
                TimelineTime::new(frame * FRAME_RATE.den, FRAME_RATE.num).unwrap(),
                PropertyValue::Bytes(ParameterBytes::new(bytes).unwrap()),
                InterpolationType::Hold,
            )
            .unwrap();
    }
    let property = properties.iter().next().unwrap().1;
    BTreeMap::from([(
        "payload".into(),
        OpenFxParameterBinding {
            value: OpenFxParameterValue::Bytes(ParameterBytes::new(Vec::new()).unwrap()),
            query_mode: OpenFxParameterQueryMode::HeldBytes {
                curve: Arc::new(EffectBinaryCurve::from_property(property).unwrap()),
                time_scale: TimeScale::new(FRAME_RATE.num, FRAME_RATE.den).unwrap(),
            },
        },
    )])
}

#[test]
#[ignore = "requires rebuilt standard Product and official SDK headers for BytesCurveProbe"]
fn bytes_curve_is_queried_across_the_resident_worker_boundary() {
    const TEST: &str = concat!(
        "openfx_host::resident::parameter_bytes::native_tests::",
        "bytes_curve_is_queried_across_the_resident_worker_boundary",
    );
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let product = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_BYTES_CURVE_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&product, &binary).unwrap();
    let plugin = inspection.unique_plugin("org.mondrian.fixture.bytes-curve").unwrap();
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::PremultipliedFloat,
    );
    let geometry = EffectProjectGeometry::new(1, 1, SampleAspectRatio::SQUARE).unwrap();
    let frame = EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(1, 1),
        format,
        ImageSampling::UNIT_SQUARE,
        vec![[0.0, 0.0, 0.0, 1.0]],
    )
    .unwrap();
    let pending = OpenFxFilterSession::launch_selected_for_render(
        crate::openfx_host::OpenFxSessionRequest {
            helper: &product,
            inspection: &inspection,
            plugin,
            width: 1,
            height: 1,
            input_format: format,
            project_geometry: geometry,
            context: OpenFxContext::Filter,
            input_layout: OpenFxInputLayout::Source,
        },
        crate::openfx_host::OpenFxExecutionProfile {
            render_mode: OpenFxRenderMode::Independent,
            transport: OpenFxFrameTransport::Viewport,
            backend: OpenFxRenderBackend::Cpu,
            viewer_overlay: OpenFxOverlayMode::EFFECT_SCHEMA,
            callback_workers: 1,
            parameter_bytes_support: OpenFxBytesSupport::Animated,
            opencl_device: None,
        },
        None,
        &mut || Ok(()),
    )
    .unwrap();
    let OpenFxStartup::Ready(mut session) = pending.advance(None, &mut || Ok(())).unwrap() else {
        panic!("Bytes curve worker did not become ready");
    };
    let bindings = authored_bindings(AFTER, &[]);
    let moved_future = authored_bindings(31, &[]);
    let empty = BTreeMap::from([(
        "payload".into(),
        OpenFxParameterBinding::constant(OpenFxParameterValue::Bytes(
            ParameterBytes::new(Vec::new()).unwrap(),
        )),
    )]);
    let mut owner = None;
    let mut latest = None;
    let mut static_retained = None;
    for (time, bindings, expected, sends_body) in [
        (1.5, &empty, [0; 3], false),
        (1.5, &bindings, [BEFORE, BEFORE, 0], true),
        (8.5, &bindings, [0, 0, AFTER], false),
        (8.5, &moved_future, [0, 0, 31], true),
        (FUTURE_FRAME as f64, &moved_future, [0, 31, 31], false),
        (0.25, &moved_future, [BEFORE; 3], false),
        (3.5, &empty, [0; 3], false),
        (8.5, &moved_future, [0, 0, 31], true),
    ] {
        let timing = OpenFxRenderTiming {
            frame: time,
            frame_rate: FRAME_RATE.to_f64(),
            first_frame: 0.0,
            last_frame: FUTURE_FRAME as f64,
        };
        assert_eq!(
            Update::plan(
                bindings,
                &session.confirmed_bytes,
                OpenFxBytesSupport::Animated
            )
            .unwrap()
            .has_file(),
            sends_body
        );
        let result = session.render(&timing, bindings, &frame, &mut || Ok(())).unwrap();
        let [r, g, b] = expected.map(f32::from);
        assert_eq!(result.pixels(), &[[r, g, b, 1.0]]);
        let feedback = session.take_feedback().unwrap();
        let current = OpenFxNativeFrameIdentity::from_feedback(&feedback).unwrap();
        assert!(owner.get_or_insert(current).same_instance(current));
        latest = Some(current);
        let retained = session.retained_parameter_bytes();
        if std::ptr::eq(bindings, &empty) {
            assert_eq!(retained, *static_retained.get_or_insert(retained));
        } else {
            assert!(
                retained >= static_retained.unwrap() + CURVE_STORAGE + 3 * CURVE_KEY_STORAGE + 2
            );
        }
    }
    let timing = OpenFxRenderTiming {
        frame: 8.5,
        frame_rate: FRAME_RATE.to_f64(),
        first_frame: 0.0,
        last_frame: FUTURE_FRAME as f64,
    };
    let old_origin = latest.unwrap();
    let sequence = session.sequence;
    let denied = session.render_observed_with_memory(
        &timing,
        &empty,
        &frame,
        None,
        mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
        &mut |bytes| Ok(bytes <= size_of::<[f32; 4]>()),
        &mut |_| Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable),
    );
    assert!(matches!(
        denied,
        Err(OpenFxHostError::HostResourceRefused(_))
    ));
    assert_eq!(session.sequence, sequence);
    let unchanged = Update::plan(
        &moved_future,
        &session.confirmed_bytes,
        OpenFxBytesSupport::Animated,
    )
    .unwrap();
    assert!(
        !unchanged.has_file(),
        "unsubmitted static work forgot the installed curve"
    );
    let restored = session.render(&timing, &moved_future, &frame, &mut || Ok(())).unwrap();
    assert_eq!(restored.pixels(), &[[0.0, 0.0, 31.0, 1.0]]);
    let origin =
        OpenFxNativeFrameIdentity::from_feedback(&session.take_feedback().unwrap()).unwrap();
    assert!(origin.same_instance(old_origin));
    let budget = 512 * 1024 * 1024;
    let proposal = session
        .press_button(
            origin,
            Instant::now() + DEADLINE,
            budget,
            "apply-opaque".into(),
        )
        .unwrap()
        .unwrap();
    assert!(proposal.edits.is_empty());
    let [OpenFxKeyEdit::BytesKey { name: first, frame: earlier, value: Some(empty) }, OpenFxKeyEdit::BytesKey { name: second, frame: later, value: Some(value) }] =
        proposal.keys.as_slice()
    else {
        panic!("two provisional keys");
    };
    assert_eq!(
        (first.as_str(), *earlier, empty.as_slice()),
        ("payload", 4.0, &[][..])
    );
    assert_eq!(
        (second.as_str(), *later, value.as_slice()),
        ("payload", 6.0, &[42][..])
    );
    let committed = authored_bindings(31, &[(4, vec![]), (6, vec![42])]);
    assert!(session.confirm_private_state(&proposal));
    let result = session.render(&timing, &committed, &frame, &mut || Ok(())).unwrap();
    assert_eq!(result.pixels(), &[[42.0, 42.0, 31.0, 1.0]]);
    let origin_after =
        OpenFxNativeFrameIdentity::from_feedback(&session.take_feedback().unwrap()).unwrap();
    assert!(origin.same_instance(origin_after));

    assert!(session
        .press_button(
            origin_after,
            Instant::now() + DEADLINE,
            budget,
            "reject-keys".into(),
        )
        .is_err());
    assert!(session.render(&timing, &committed, &frame, &mut || Ok(())).is_err());
    session.shutdown().unwrap();
}
