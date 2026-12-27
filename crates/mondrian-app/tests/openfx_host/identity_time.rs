use super::*;

#[test]
#[ignore = "requires current Product, SessionProbe identity_time and fresh action directory"]
fn product_worker_derives_identity_time_and_keeps_queries_alive_through_destroy() {
    use std::io::Read;
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_SESSION_PROBE_MODE").unwrap(),
        "identity_time"
    );
    let directory = PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_DESCRIBE_ACTION_RECEIPT_DIRECTORY").unwrap(),
    );
    assert!(directory.is_absolute() && directory.is_dir());
    assert!(std::fs::read_dir(&directory).unwrap().next().is_none());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY").unwrap());
    let inspection = inspect_openfx_binary(product_executable(), &binary)
        .expect("inspect owned native query probe");
    let format = mondrian_effects::EffectValueFormat::new(
        mondrian_effects::EffectWorkingPrecision::Float32,
        mondrian_effects::EffectColorDomain::SceneLinearRgb,
        mondrian_core::ColorFrameAlpha::StraightFloat,
    );
    let input = EffectFloatFrame::from_pixels(
        mondrian_effects::EffectFrameExtent::new(2, 2),
        format,
        mondrian_core::ImageSampling::UNIT_SQUARE,
        vec![
            [-0.25, 0.5, 2.0, 0.25],
            [0.5, -1.0, 4.0, 0.5],
            [0.125, -0.5, 1.0, 0.75],
            [-1.0, 0.25, 0.5, 1.0],
        ],
    )
    .unwrap();
    let cancellation = mondrian_core::ExecutionCancellationToken::new();
    let mut session = OpenFxFilterSession::prepare(
        product_executable(),
        &inspection,
        "uk.co.thefoundry.BasicGainPlugin",
        2,
        2,
        format,
        mondrian_effects::EffectProjectGeometry::new(2, 2, SampleAspectRatio::SQUARE).unwrap(),
        &mut checkpoint(&cancellation),
    )
    .expect("prepare current normal Product");
    let pid = session.worker_process_id();
    let mut identity = OpenFxParameterBinding::identity_time();
    // A finite type placeholder cannot become the host clock's authority.
    identity.value = OpenFxParameterValue::Double(9001.0);
    let parameters = BTreeMap::from([("scale".to_owned(), identity)]);
    for frame in [0.0, 2.5, -1.25, 2.5, 0.0] {
        let timing = OpenFxRenderTiming {
            frame,
            frame_rate: 30000.0 / 1001.0,
            first_frame: -4.0,
            last_frame: 48.0,
        };
        let output = session
            .render(&timing, &parameters, &input, &mut checkpoint(&cancellation))
            .expect("actual varargs queries, readonly state and native pixels");
        assert_eq!(
            output.pixels(),
            input
                .pixels()
                .iter()
                .map(|pixel| pixel.map(|channel| channel * frame as f32))
                .collect::<Vec<_>>()
        );
        assert_eq!(session.worker_process_id(), pid);
    }
    session
        .shutdown()
        .expect("original shutdown retains query source through native destruction");
    let mut receipt = String::new();
    std::fs::File::open(directory.join(format!("actions-{pid}.txt")))
        .unwrap()
        .take(4097)
        .read_to_string(&mut receipt)
        .unwrap();
    assert!(
        !receipt.is_empty()
            && receipt.len() <= 4096
            && receipt.is_ascii()
            && receipt.ends_with('\n')
    );
    for action in [
        "OfxActionCreateInstance",
        "OfxActionDestroyInstance",
        "OfxActionUnload",
    ] {
        let suffix = format!("D=0 I=0 {action} return attempted=0 accepted=0 status=0 complete=1");
        assert_eq!(
            receipt.lines().filter(|line| line.ends_with(&suffix)).count(),
            1,
            "same native owner completed its actual {action}: {receipt}"
        );
    }
}
