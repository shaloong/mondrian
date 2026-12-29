use super::*;
use mondrian_core::{ColorFrameAlpha, ImageSampling, SampleAspectRatio};
use mondrian_effects::{
    EffectColorDomain, EffectFloatImageInput, EffectFrameExtent, EffectProcessorGuiAdmission,
    EffectProcessorQuestionState, EffectValueFormat, EffectWorkingPrecision,
};

#[test]
#[ignore = "requires a current normal Product and the owned OpenFX SessionProbe"]
fn native_interactive_required_render_brackets_each_seek_without_editor_admission() {
    const TEST: &str = "openfx_host::resident::ordered_sequence_tests::native_interactive_required_render_brackets_each_seek_without_editor_admission";
    const ENDS: &str = "MONDRIAN_OPENFX_ORDERED_ENDS";
    let release_delay = RETIRE * 3;
    let receipt_dir;
    let receipt = match std::env::var_os(ENDS) {
        Some(path) => PathBuf::from(path),
        None => {
            receipt_dir = tempfile::tempdir().unwrap();
            receipt_dir.path().join("interactive-ends")
        }
    };
    if !super::super::shared_frame_tests::qualification_child(
        TEST,
        &[
            (
                "MONDRIAN_OPENFX_SESSION_PROBE_MODE",
                "interactive_sequential",
            ),
            (ENDS, receipt.to_str().unwrap()),
            (
                "MONDRIAN_OPENFX_FIXTURE_LIBRARY_RELEASE_MS",
                &release_delay.as_millis().to_string(),
            ),
        ],
    ) {
        return;
    }

    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let plugin = inspection.unique_plugin("uk.co.thefoundry.BasicGainPlugin").unwrap();
    let context = OpenFxContext::Filter;
    assert_eq!(
        describe_openfx_selected(&helper, &inspection, plugin, context)
            .unwrap()
            .frame_order,
        OpenFxFrameOrder::Required
    );
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightFloat,
    );
    let sampling = ImageSampling::UNIT_SQUARE;
    let extent = EffectFrameExtent::new(2, 2);
    let mut session = OpenFxFilterSession::prepare_selected_for_render(
        crate::openfx_host::OpenFxSessionRequest {
            helper: &helper,
            inspection: &inspection,
            plugin,
            width: extent.width(),
            height: extent.height(),
            input_format: format,
            project_geometry: EffectProjectGeometry::new(
                extent.width(),
                extent.height(),
                SampleAspectRatio::SQUARE,
            )
            .unwrap(),
            context,
            input_layout: OpenFxInputLayout::for_context(context).unwrap(),
        },
        crate::openfx_host::OpenFxExecutionProfile::standard(
            OpenFxRenderMode::Interactive,
            OpenFxFrameTransport::Viewport,
            OpenFxRenderBackend::Cpu,
            crate::openfx_host::OpenFxOverlayMode::Disabled,
        ),
        None,
        &mut || Ok(()),
    )
    .unwrap();
    let parameters = BTreeMap::from([
        (
            "scale".to_owned(),
            OpenFxParameterBinding::constant(OpenFxParameterValue::Double(2.0)),
        ),
        (
            "scaleComponents".to_owned(),
            OpenFxParameterBinding::constant(OpenFxParameterValue::Boolean(false)),
        ),
    ]);
    let pid = session.worker_process_id();
    let mut native_owner = None;
    let frames = [(3.0, 0.25), (-1.5, 0.75), (3.0, -0.5)];
    let ends = || {
        std::fs::read_to_string(&receipt)
            .unwrap()
            .lines()
            .map(|line| line.parse::<u32>().unwrap())
            .collect::<Vec<_>>()
    };
    for (index, (frame, red)) in frames.into_iter().enumerate() {
        let source = EffectFloatFrame::from_pixels(
            extent,
            format,
            sampling,
            vec![[red, -0.5, 1.25, 0.5]; 4],
        )
        .unwrap();
        let timing = OpenFxRenderTiming {
            frame,
            frame_rate: 24.0,
            first_frame: -20.0,
            last_frame: 20.0,
        };
        let output = session
            .produce_image(
                &timing,
                &parameters,
                Some(&source),
                sampling,
                &mut || Ok(()),
            )
            .unwrap();
        let (output, origin) = output.into_image().unwrap();
        assert_eq!(origin, [0, 0]);
        assert_eq!(output.format(), format);
        assert_eq!(output.pixels(), [[2.0 * red, -1.0, 2.5, 1.0]; 4]);
        let actual_owner = session.take_feedback().unwrap().snapshot.native_owner();
        assert_ne!(actual_owner, 0);
        assert_eq!(*native_owner.get_or_insert(actual_owner), actual_owner);
        assert_eq!(ends(), vec![pid; index + 1]);
    }
    let close_started = Instant::now();
    session.shutdown().unwrap();
    assert!(
        close_started.elapsed() > RETIRE,
        "shutdown must observe actual delayed module release"
    );
    assert_eq!(ends(), vec![pid; frames.len()]);
}

#[test]
#[ignore = "requires a current normal Product and the owned OpenFX SessionProbe"]
fn native_ordered_range_preserves_state_and_balances_end_on_retirement() {
    const TEST: &str = "openfx_host::resident::ordered_sequence_tests::native_ordered_range_preserves_state_and_balances_end_on_retirement";
    qualify_ordered_range(TEST, false);
}

#[test]
#[ignore = "requires a current normal Product and the owned OpenFX SessionProbe"]
fn native_ordered_suite_memory_distinguishes_final_render_and_early_retirement() {
    const TEST: &str = "openfx_host::resident::ordered_sequence_tests::native_ordered_suite_memory_distinguishes_final_render_and_early_retirement";
    qualify_ordered_range(TEST, true);
}

fn qualify_ordered_range(test: &str, meters_memory: bool) {
    const ENDS: &str = "MONDRIAN_OPENFX_ORDERED_ENDS";
    let range = OpenFxSequentialRange { first_frame: -2, last_frame: 1 };
    let receipt_dir;
    let receipt_path = match std::env::var_os(ENDS) {
        Some(path) => PathBuf::from(path),
        None => {
            receipt_dir = tempfile::tempdir().unwrap();
            receipt_dir.path().join("sequence-ends")
        }
    };
    let memory_path = receipt_path.with_extension("memory");
    let last_frame = range.last_frame.to_string();
    let mode = if meters_memory {
        "ordered_retirement_memory"
    } else {
        "ordered_accumulation"
    };
    let mut environment = vec![
        ("MONDRIAN_OPENFX_SESSION_PROBE_MODE", mode),
        ("MONDRIAN_OPENFX_ORDERED_LAST", last_frame.as_str()),
        (ENDS, receipt_path.to_str().unwrap()),
    ];
    if meters_memory {
        environment.push((
            "MONDRIAN_OPENFX_ORDERED_MEMORY_RECEIPT",
            memory_path.to_str().unwrap(),
        ));
    }
    if !super::super::shared_frame_tests::qualification_child(test, &environment) {
        return;
    }

    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let plugin = inspection.unique_plugin("uk.co.thefoundry.BasicGainPlugin").unwrap();
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightFloat,
    );
    let sampling = ImageSampling::UNIT_SQUARE;
    let context = OpenFxContext::Filter;
    let open = |render_mode| {
        OpenFxFilterSession::prepare_selected_for_render(
            crate::openfx_host::OpenFxSessionRequest {
                helper: &helper,
                inspection: &inspection,
                plugin,
                width: 2,
                height: 2,
                input_format: format,
                project_geometry: EffectProjectGeometry::new(2, 2, SampleAspectRatio::SQUARE)
                    .unwrap(),
                context,
                input_layout: OpenFxInputLayout::for_context(context).unwrap(),
            },
            crate::openfx_host::OpenFxExecutionProfile::standard(
                render_mode,
                OpenFxFrameTransport::Viewport,
                OpenFxRenderBackend::Cpu,
                crate::openfx_host::OpenFxOverlayMode::Disabled,
            ),
            None,
            &mut || Ok(()),
        )
        .unwrap()
    };
    let parameters = BTreeMap::from([(
        "scale".to_owned(),
        OpenFxParameterBinding::constant(OpenFxParameterValue::Double(1.0)),
    )]);
    const RETAINED_PAYLOAD: usize = 64 * 1024;
    struct OrderedOwner {
        suite_working_limit: Option<usize>,
    }
    impl source_input::RenderOwner for OrderedOwner {
        fn observe(
            &mut self,
            _: OpenFxRenderObservation<'_>,
        ) -> Result<EffectProcessorQuestionState, OpenFxHostError> {
            Ok(EffectProcessorQuestionState::Unavailable)
        }
        fn acquire_memory(&mut self, _: usize) -> Result<bool, OpenFxHostError> {
            Ok(true)
        }
        fn meters_suite_memory(&self) -> bool {
            self.suite_working_limit.is_some()
        }
        fn acquire_suite_growth(
            &mut self,
            _: usize,
            required: usize,
        ) -> Result<bool, OpenFxHostError> {
            Ok(self.suite_working_limit.is_some_and(|limit| required <= limit))
        }
    }

    let render = |session: &mut OpenFxFilterSession, frame: i64, red| {
        let source = EffectFloatFrame::from_pixels(
            EffectFrameExtent::new(2, 2),
            format,
            sampling,
            vec![[red, -0.5, 1.25, 0.5]; 4],
        )
        .unwrap();
        // Source availability and the requested render bracket are distinct.
        let timing = OpenFxRenderTiming {
            frame: frame as f64,
            frame_rate: 24.0,
            first_frame: -20.0,
            last_frame: 20.0,
        };
        // Suite growth competes with the current Source admission. Include
        // the full bounded metadata that travels with this named input.
        let suite_working_limit = meters_memory.then(|| {
            source_input::storage_bytes_for_inputs(
                session.input_layout.input_count(),
                source_input::images_per_clip(OpenFxRenderBackend::Cpu),
            ) + current_source::storage_bytes()
                + 8 * RETAINED_PAYLOAD
        });
        let output = session.produce_image_with_owner(
            &timing,
            &parameters,
            Some(EffectFloatImageInput::Viewport(&source)),
            sampling,
            None,
            None,
            EffectProcessorGuiAdmission::CLOSED,
            None,
            &mut OrderedOwner { suite_working_limit },
        )?;
        let (frame, origin) = output.into_image().unwrap();
        assert_eq!(origin, [0, 0]);
        let feedback = session.take_feedback().expect("actual native invocation");
        let native_owner = feedback.snapshot.native_owner();
        assert_ne!(native_owner, 0);
        Ok::<_, OpenFxHostError>((frame, native_owner))
    };
    let ends = || match std::fs::read_to_string(&receipt_path) {
        Ok(content) => content.lines().map(|line| line.parse::<u32>().unwrap()).collect(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("read native EndSequenceRender witness: {error}"),
    };
    let first = range.first_frame;
    let last = range.last_frame;

    if !meters_memory {
        let mut ordinary = open(OpenFxRenderMode::Independent);
        assert!(
            matches!(render(&mut ordinary, first, 0.25), Err(OpenFxHostError::WorkerFailed(reason)) if reason == "native status 7")
        );
        ordinary.shutdown().unwrap();
    }

    let mut complete = open(OpenFxRenderMode::Ordered(range));
    let complete_pid = complete.worker_process_id();
    let original_owner = complete.processor_owner();
    let mut native_owner = None;
    let mut expected_red = 0.0;
    for (frame, red) in (first..=last).zip([0.25, 0.75, -0.5, 1.25]) {
        expected_red += red;
        let (output, current_native_owner) = render(&mut complete, frame, red).unwrap();
        assert_eq!(output.pixels(), [[expected_red, -0.5, 1.25, 0.5]; 4]);
        assert_eq!(
            *native_owner.get_or_insert(current_native_owner),
            current_native_owner
        );
        assert_eq!(complete.worker_process_id(), complete_pid);
        assert_eq!(complete.processor_owner(), original_owner);
        if frame < last {
            assert!(
                ends().is_empty(),
                "the range is still open at frame {frame}"
            );
        }
    }
    assert_eq!(ends(), [complete_pid]);
    let read_memory_receipts = || std::fs::read_to_string(&memory_path).unwrap();
    if meters_memory {
        assert!(complete.retained_suite_memory_bytes() >= RETAINED_PAYLOAD);
        assert_eq!(
            read_memory_receipts(),
            format!("end-admitted {complete_pid}\n")
        );
    }
    complete.shutdown().unwrap();
    assert_eq!(
        ends(),
        [complete_pid],
        "shutdown cannot end a complete range again"
    );

    if meters_memory {
        assert_eq!(complete.process.state, ProcessState::Settled);
        let normal =
            format!("end-admitted {complete_pid}\ndestroy {complete_pid}\nunload {complete_pid}\n");
        assert_eq!(read_memory_receipts(), normal);
        let mut early = open(OpenFxRenderMode::Ordered(range));
        let early_pid = early.worker_process_id();
        assert_eq!(
            render(&mut early, first, 0.25).unwrap().0.pixels()[0][0],
            0.25
        );
        assert!(early.retained_suite_memory_bytes() >= RETAINED_PAYLOAD);
        assert_eq!(read_memory_receipts(), normal);
        early.shutdown().unwrap();
        assert_eq!(early.process.state, ProcessState::Settled);
        assert_eq!(ends(), [complete_pid, early_pid]);
        assert_eq!(
            read_memory_receipts(),
            format!("{normal}end-refused {early_pid}\ndestroy {early_pid}\nunload {early_pid}\n"),
        );
        return;
    }

    let mut invalid = open(OpenFxRenderMode::Ordered(range));
    assert!(
        matches!(render(&mut invalid, first + 1, 0.25), Err(OpenFxHostError::WorkerFailed(reason)) if reason == "native status 7")
    );
    invalid.shutdown().unwrap();
    assert_eq!(
        ends(),
        [complete_pid],
        "a missing first frame cannot open Begin"
    );

    let mut gap = open(OpenFxRenderMode::Ordered(range));
    let gap_pid = gap.worker_process_id();
    assert_eq!(
        render(&mut gap, first, 0.25).unwrap().0.pixels()[0][0],
        0.25
    );
    assert!(
        matches!(render(&mut gap, first + 2, 0.75), Err(OpenFxHostError::WorkerFailed(reason)) if reason == "native status 7")
    );
    gap.shutdown().unwrap();
    assert_eq!(
        ends(),
        [complete_pid, gap_pid],
        "a rejected gap closes the live range"
    );

    let mut retry = open(OpenFxRenderMode::Ordered(range));
    let retry_pid = retry.worker_process_id();
    assert_ne!(retry.processor_owner(), original_owner);
    assert_eq!(
        render(&mut retry, first, 0.25).unwrap().0.pixels()[0][0],
        0.25
    );
    retry.shutdown().unwrap();
    assert_eq!(
        ends(),
        [complete_pid, gap_pid, retry_pid],
        "early retirement closes once"
    );
}
