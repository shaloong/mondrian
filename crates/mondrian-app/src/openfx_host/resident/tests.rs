use super::*;

#[test]
fn output_charge_includes_copy_scratch_for_admission_and_later_borrows() {
    let native = 64;
    let backing = 128;
    let copy_scratch = 96;
    let input = 48;
    let metadata = 16;
    let admission =
        MemoryAdmission::price(native, backing, copy_scratch, input, metadata, backing).unwrap();
    assert_eq!(admission.native_required_bytes, native);
    assert_eq!(admission.transient_bytes, backing + copy_scratch);
    assert_eq!(
        admission.working_bytes,
        backing + copy_scratch + input + metadata
    );
    assert!(!admission.granted);
}

#[test]
fn output_charge_checks_capacity_floor_and_rejects_overflow() {
    let transferred = 256;
    let admission = MemoryAdmission::price(128, 0, 0, 48, 16, transferred).unwrap();
    assert_eq!(admission.working_bytes, transferred);
    assert_eq!(admission.transient_bytes, 0);
    assert!(MemoryAdmission::price(128, usize::MAX, 1, 0, 0, 0).is_err());
    assert!(MemoryAdmission::price(128, 1, 0, usize::MAX, 0, 0).is_err());
}

#[test]
fn startup_keeps_completed_parent_verification() {
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("selection.ofx");
    fs::write(&binary, []).unwrap();
    let selected = VerifiedBinaryContent::empty_fixture();
    let mut original = StartupBinaryVerification::Unstarted;
    original.advance(&binary, selected, &mut || Ok(())).unwrap();
    assert!(matches!(original, StartupBinaryVerification::Verified(_)));

    let missing = dir.path().join("missing.ofx");
    original
        .advance(&missing, selected, &mut || {
            panic!("completed proof is not reopened")
        })
        .unwrap();
    assert!(StartupBinaryVerification::Unstarted
        .advance(&missing, selected, &mut || Ok(()))
        .is_err());
    assert!(selected.matches(&missing).is_err());
}

#[test]
fn worker_render_binary_verification_stops_between_chunks() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = dir.path().join("Selection.ofx.bundle");
    let Some(native) = crate::openfx_adapter::fixture_native_directory(&bundle) else {
        return;
    };
    let binary = native.join("selection.ofx");
    let bytes = vec![0xa5; 2 * 64 * 1024 + 1];
    fs::write(&binary, &bytes).unwrap();
    let binary = fs::canonicalize(binary).unwrap();
    let expected = VerifiedBinaryContent::Blake3(*blake3::hash(&bytes).as_bytes());
    let fallback = ResidentBinary::without_held_proof(binary.clone(), expected);

    assert!(verify_render_worker_binary(&fallback, &binary, || false).is_err());
    let mut completed_checkpoints = 0;
    verify_render_worker_binary(&fallback, &bundle, || {
        completed_checkpoints += 1;
        false
    })
    .unwrap();
    let mut canceled_checkpoints = 0;
    let result = verify_render_worker_binary(&fallback, &bundle, || {
        canceled_checkpoints += 1;
        canceled_checkpoints == completed_checkpoints - 1
    });
    assert!(matches!(result, Err(OpenFxHostError::Canceled)));
    assert!(canceled_checkpoints < completed_checkpoints);
    fs::write(&binary, vec![0x5a; bytes.len()]).unwrap();
    assert!(verify_render_worker_binary(&fallback, &bundle, || false).is_err());
}

#[test]
fn expired_preparation_deadline_precedes_binary_validation() {
    use mondrian_effects::{EffectColorDomain, EffectValueFormat, EffectWorkingPrecision};

    let plugin = OpenFxPluginDescriptor {
        identifier: "mondrian.test.expired".into(),
        api_version: 1,
        version_major: 1,
        version_minor: 0,
    };
    let inspection = OpenFxBinaryInspection::metadata_fixture(
        PathBuf::new(),
        String::new(),
        vec![plugin.clone()],
    );
    let result = OpenFxFilterSession::prepare_selected_for_render(
        crate::openfx_host::OpenFxSessionRequest {
            helper: Path::new(""),
            inspection: &inspection,
            plugin: &plugin,
            width: 1,
            height: 1,
            input_format: EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            project_geometry: EffectProjectGeometry::new(
                1,
                1,
                mondrian_core::SampleAspectRatio::SQUARE,
            )
            .unwrap(),
            context: OpenFxContext::Filter,
            input_layout: OpenFxInputLayout::Source,
        },
        crate::openfx_host::OpenFxExecutionProfile::standard(
            OpenFxRenderMode::Independent,
            OpenFxFrameTransport::Viewport,
            OpenFxRenderBackend::Cpu,
            OpenFxOverlayMode::EFFECT_SCHEMA,
        ),
        Some(Instant::now()),
        &mut || Ok(()),
    );
    assert!(matches!(result, Err(OpenFxHostError::DeadlineExceeded)));
}

#[test]
fn startup_connection_keeps_blocking_packet_io() {
    let mut listener = ResidentConnectionListener::bind_local().unwrap();
    let address = listener.local_addr().unwrap();
    let client = thread::spawn(move || {
        let mut client = TcpStream::connect(address).unwrap();
        client.write_all(b"ready").unwrap();
    });
    let mut server = listener
        .accept_until(Instant::now() + Duration::from_secs(5), || Ok(()))
        .unwrap();
    configure(&server, Duration::from_secs(5)).unwrap();
    let mut payload = [0; 5];
    std::io::Read::read_exact(&mut server, &mut payload).unwrap();
    client.join().unwrap();
    assert_eq!(&payload, b"ready");
}

#[test]
fn startup_connection_transfers_the_socket_before_another_checkpoint() {
    let mut listener = ResidentConnectionListener::bind_local().unwrap();
    let _peer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    // A completed client connect does not guarantee the server socket is
    // already readable on every kernel. Wait for the actual listen event
    // before testing the checkpoint contract for an available connection.
    listener.poll.poll(&mut listener.events, Some(Duration::from_secs(5))).unwrap();
    assert!(listener.events.iter().any(|event| event.is_readable()));
    let mut checkpoints = 0;
    let result = listener.accept_until(Instant::now() + Duration::from_secs(5), || {
        checkpoints += 1;
        if checkpoints == 1 {
            Ok(())
        } else {
            Err(OpenFxHostError::Canceled)
        }
    });
    assert_eq!(
        result.unwrap().peer_addr().unwrap(),
        _peer.local_addr().unwrap()
    );
    assert_eq!(checkpoints, 1);
}

#[test]
fn startup_connection_keeps_a_queued_peer_for_a_live_wait() {
    let mut listener = ResidentConnectionListener::bind_local().unwrap();
    let peer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let result = listener.accept_until(Instant::now(), || Ok(()));
    assert!(matches!(result, Err(OpenFxHostError::DeadlineExceeded)));
    let accepted = listener
        .accept_until(Instant::now() + Duration::from_secs(5), || Ok(()))
        .unwrap();
    assert_eq!(accepted.peer_addr().unwrap(), peer.local_addr().unwrap());
}
fn empty_feedback() -> mondrian_effects::EffectProcessorFeedbackSnapshot {
    mondrian_effects::EffectProcessorFeedbackSnapshot::new(1, 1, 0, None, None, Vec::new())
        .expect("bounded empty protocol fixture")
}

#[test]
#[ignore = "requires normal Product and released Natron Misc binary"]
fn published_invert_repeated_residents_render_and_exit() {
    use super::ingress_owner_boundary_tests::{StopAt, StopDuringRender};
    use mondrian_effects::{
        EffectColorDomain, EffectFrameExtent, EffectProcessorControl, EffectProcessorQuestionState,
        EffectProjectGeometry, EffectValueFormat, EffectWorkingPrecision,
    };

    struct ReplacementOwner<'a>(EffectProcessorControl<'a>);
    impl source_input::RenderOwner for ReplacementOwner<'_> {
        fn observe(
            &mut self,
            _: OpenFxRenderObservation<'_>,
        ) -> Result<EffectProcessorQuestionState, OpenFxHostError> {
            self.0.check().map_err(|_| OpenFxHostError::Canceled)?;
            Ok(EffectProcessorQuestionState::Unavailable)
        }

        fn acquire_memory(&mut self, _: usize) -> Result<bool, OpenFxHostError> {
            Ok(true)
        }

        fn stop_reason(&self) -> Option<EffectProcessorStopReason> {
            self.0.stop_reason()
        }
    }

    let material = |key| PathBuf::from(std::env::var_os(key).expect(key));
    let product = material("MONDRIAN_OPENFX_TEST_HELPER");
    let misc = material("MONDRIAN_OPENFX_INVERT_BINARY");
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&product, &misc).unwrap();
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        mondrian_core::ColorFrameAlpha::StraightCoverage,
    );
    let geometry =
        EffectProjectGeometry::new(2, 1, mondrian_core::SampleAspectRatio::SQUARE).unwrap();
    let parameters = [
        ("NatronOfxParamProcessR", true),
        ("NatronOfxParamProcessG", true),
        ("NatronOfxParamProcessB", true),
        ("NatronOfxParamProcessA", false),
        ("premult", false),
    ]
    .into_iter()
    .map(|(name, value)| {
        (
            name.to_owned(),
            OpenFxParameterBinding::constant(OpenFxParameterValue::Boolean(value)),
        )
    })
    .collect();
    let launch = |selected: &OpenFxBinaryInspection| {
        OpenFxFilterSession::launch_selected_for_render(
            crate::openfx_host::OpenFxSessionRequest {
                helper: &product,
                inspection: selected,
                plugin: selected.unique_plugin("net.sf.openfx.Invert").unwrap(),
                width: 2,
                height: 1,
                input_format: format,
                project_geometry: geometry,
                context: OpenFxContext::Filter,
                input_layout: OpenFxInputLayout::for_context(OpenFxContext::Filter).unwrap(),
            },
            crate::openfx_host::OpenFxExecutionProfile {
                render_mode: OpenFxRenderMode::Independent,
                transport: OpenFxFrameTransport::Viewport,
                backend: OpenFxRenderBackend::Cpu,
                viewer_overlay: OpenFxOverlayMode::EFFECT_SCHEMA,
                callback_workers: 2,
                parameter_bytes_support: OpenFxBytesSupport::Disabled,
                opencl_device: None,
            },
            None,
            &mut || Ok(()),
        )
    };
    let mut previous_owner = None;
    for cycle in 0..11 {
        let replacement = cycle >= 8;
        let case = if replacement { cycle - 7 } else { cycle % 4 };
        let mut session = if case == 0 {
            OpenFxFilterSession::prepare(
                &product,
                &inspection,
                "net.sf.openfx.Invert",
                2,
                1,
                format,
                geometry,
                &mut || Ok(()),
            )
            .unwrap()
        } else {
            let pending = launch(&inspection).unwrap();
            let owner = pending.prepare.owner;
            let pid = pending.process().child.id();
            let bound = pending.host_deadline;
            let pending = match case {
                2 => pending.accept_connection(None, &mut || Ok(())).unwrap(),
                3 => pending.prepare_connection(None, &mut || Ok(())).unwrap(),
                _ => pending,
            };
            let phase_matches = |session: &PendingOpenFxSession| {
                matches!(
                    (case, &session.endpoint),
                    (1, StartupEndpoint::Listening(_))
                        | (
                            2,
                            StartupEndpoint::Connected(ConnectedResidentEndpoint {
                                stage: StartupStage::Authenticate,
                                ..
                            })
                        )
                        | (
                            3,
                            StartupEndpoint::Connected(ConnectedResidentEndpoint {
                                stage: StartupStage::AwaitReady,
                                ..
                            })
                        )
                )
            };
            assert!(phase_matches(&pending));
            let interrupt_read = cycle == 3;
            let deadline = Instant::now()
                + if interrupt_read {
                    Duration::from_secs(1)
                } else {
                    Duration::ZERO
                };
            let mut checkpoints = 0;
            let OpenFxStartup::Waiting(pending) = pending
                .advance((!replacement).then_some(deadline), &mut || {
                    if replacement {
                        return Err(OpenFxHostError::PreparationReplaced);
                    }
                    checkpoints += 1;
                    if interrupt_read && checkpoints == 3 {
                        thread::sleep(deadline.saturating_duration_since(Instant::now()));
                    }
                    Ok(())
                })
                .unwrap()
            else {
                panic!("a frame stop must leave the original startup pending");
            };
            assert_eq!(pending.host_deadline, bound);
            assert!(match pending.binary_verification {
                StartupBinaryVerification::Unstarted => !interrupt_read,
                StartupBinaryVerification::Reading { .. } => interrupt_read,
                StartupBinaryVerification::Verified(_) => false,
            });
            assert!(phase_matches(&pending));
            let OpenFxStartup::Ready(session) = pending.advance(None, &mut || Ok(())).unwrap()
            else {
                panic!("a live owner must finish the original startup");
            };
            assert_eq!(session.processor_owner(), owner);
            assert_eq!(session.worker_process_id(), pid);
            session
        };
        let process_id = session.worker_process_id();
        let owner = session.processor_owner();
        assert_ne!(Some(owner), previous_owner);
        previous_owner = Some(owner);
        assert!(session.process.child.try_wait().unwrap().is_none());

        let mut previous_frame: Option<OpenFxNativeFrameIdentity> = None;
        for (index, frame) in [0.0, 3.0, 1.0].into_iter().enumerate() {
            let pixels = [
                [0.125 * (index + 1) as f32, 0.25, 0.75, 0.5],
                [0.75, 0.5, 0.25, 1.0],
            ];
            let input = EffectFloatFrame::from_pixels(
                EffectFrameExtent::new(2, 1),
                format,
                mondrian_core::ImageSampling::UNIT_SQUARE,
                pixels.to_vec(),
            )
            .unwrap();
            let timing = OpenFxRenderTiming {
                frame,
                frame_rate: 24.0,
                first_frame: 0.0,
                last_frame: 4.0,
            };
            let sequence = session.sequence;
            let expired = session.render_observed(
                &timing,
                &parameters,
                &input,
                Some(Instant::now()),
                mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                &mut |_| Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable),
            );
            assert!(matches!(expired, Err(OpenFxHostError::DeadlineExceeded)));
            assert_eq!(session.sequence, sequence);
            assert!(session.process.child.try_wait().unwrap().is_none());
            assert_eq!(session.idle_reuse_sequence(), Some(sequence));
            assert!(session.take_feedback().is_none());
            if cycle == 0 || (index == 0 && replacement) {
                let last_invocation = session.last_invocation;
                let staged = std::cell::Cell::new(false);
                let mut checkpoint =
                    || staged.get().then_some(EffectProcessorStopReason::FrameReplaced);
                let mut services = ReplacementOwner(EffectProcessorControl::new(&mut checkpoint));
                let replaced = session.render_owned(
                    &timing,
                    &parameters,
                    FrameRequest::image(&input),
                    None,
                    RenderObservation {
                        owner: &mut services,
                        gui: mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                        probe: &mut StopDuringRender {
                            reached: &staged,
                            at: StopAt::RequestStaged,
                        },
                    },
                    reserve_native_output,
                );
                assert!(staged.get(), "the frame reached submission");
                assert!(
                    matches!(replaced, Err(OpenFxHostError::Canceled)),
                    "{replaced:?}"
                );
                assert_eq!(
                    services.0.stop_reason(),
                    Some(EffectProcessorStopReason::FrameReplaced)
                );
                assert_eq!(session.idle_reuse_sequence(), Some(sequence));
                assert_eq!(session.last_invocation, last_invocation);
                assert_eq!(session.worker_process_id(), process_id);
                assert!(session.process.child.try_wait().unwrap().is_none());
                assert!(session.take_feedback().is_none());
            }
            if cycle == 0 && index == 1 {
                let last_invocation = session.last_invocation;
                let admitted = std::cell::Cell::new(false);
                let mut checkpoint =
                    || admitted.get().then_some(EffectProcessorStopReason::FrameReplaced);
                let mut services = ReplacementOwner(EffectProcessorControl::new(&mut checkpoint));
                let replaced = session.render_owned(
                    &timing,
                    &parameters,
                    FrameRequest::image(&input),
                    None,
                    RenderObservation {
                        owner: &mut services,
                        gui: mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                        probe: &mut StopDuringRender {
                            reached: &admitted,
                            at: StopAt::OutputAdmission(None),
                        },
                    },
                    reserve_native_output,
                );
                assert!(admitted.get(), "native output reached admission");
                assert!(
                    matches!(replaced, Err(OpenFxHostError::Canceled)),
                    "{replaced:?}"
                );
                assert_eq!(
                    services.0.stop_reason(),
                    Some(EffectProcessorStopReason::FrameReplaced)
                );
                assert_eq!(session.last_invocation, last_invocation + 1);
                assert_eq!(session.idle_reuse_sequence(), Some(sequence + 1));
                assert!(session.take_feedback().is_none());
            }
            let rendered = session.render(&timing, &parameters, &input, &mut || Ok(())).unwrap();
            let expected = pixels.map(|[r, g, b, a]| [1.0 - r, 1.0 - g, 1.0 - b, a]);
            assert_eq!(rendered.pixels(), &expected);

            let feedback = session.take_feedback().expect("actual render feedback");
            let current = OpenFxNativeFrameIdentity::from_feedback(&feedback).unwrap();
            assert_eq!(session.idle_reuse_sequence(), Some(session.sequence));
            assert_eq!(current.owner, owner);
            assert_eq!(current.process_id.get(), process_id);
            if let Some(previous) = previous_frame {
                assert!(previous.same_instance(current));
                assert!(current.invocation > previous.invocation);
            }
            previous_frame = Some(current);
        }

        let result = session.shutdown();
        assert_eq!(
            session.process.state,
            ProcessState::Settled,
            "cycle {cycle}: {result:?}"
        );
        assert_eq!(session.process.child.id(), process_id);
        result.unwrap_or_else(|error| panic!("cycle {cycle}, child {process_id}: {error}"));
        assert!(session.process.child.try_wait().unwrap().unwrap().success());
        session.shutdown().expect("repeated close on the settled session");
    }

    let temp = tempfile::tempdir().unwrap();
    let original_bundle = bundle_for_binary(&inspection.binary_path).unwrap();
    let relative = inspection.binary_path.strip_prefix(&original_bundle).unwrap();
    let copy = temp.path().join(original_bundle.file_name().unwrap()).join(relative);
    std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
    std::fs::copy(&inspection.binary_path, &copy).unwrap();
    let mut copied_inspection = inspection;
    copied_inspection.binary_path = copy.canonicalize().unwrap();
    let await_child = || {
        let mut pending = launch(&copied_inspection)
            .unwrap()
            .prepare_connection(None, &mut || Ok(()))
            .unwrap();
        let deadline = pending.host_deadline;
        let StartupEndpoint::Connected(worker) = &mut pending.endpoint else {
            panic!("Prepare must reach the original worker");
        };
        worker.await_ready(&pending.prepare.nonce, deadline, &mut || Ok(())).unwrap();
        assert!(matches!(
            pending.binary_verification,
            StartupBinaryVerification::Unstarted
        ));
        pending
    };
    let prepare = || {
        OpenFxFilterSession::prepare(
            &product,
            &copied_inspection,
            "net.sf.openfx.Invert",
            2,
            1,
            format,
            geometry,
            &mut || Ok(()),
        )
    };

    #[cfg(windows)]
    {
        // The parent has not hashed or opened its own protected handle.
        // Only the real Ready child can be blocking this writer.
        let pending = await_child();
        assert_eq!(
            fs::OpenOptions::new().write(true).open(&copy).unwrap_err().raw_os_error(),
            Some(32), // ERROR_SHARING_VIOLATION
        );
        let OpenFxStartup::Ready(mut session) = pending.advance(None, &mut || Ok(())).unwrap()
        else {
            panic!("promote the already Ready child");
        };
        session.shutdown().expect("close the child and release its guarded file");
        drop(session);
        fs::OpenOptions::new().write(true).open(&copy).unwrap();
    }

    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;

        let mut session = prepare().unwrap();
        let input = EffectFloatFrame::from_pixels(
            EffectFrameExtent::new(2, 1),
            format,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            vec![[0.125, 0.25, 0.75, 1.0]; 2],
        )
        .unwrap();
        let timing = OpenFxRenderTiming {
            frame: 0.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 4.0,
        };
        let output = session.render(&timing, &parameters, &input, &mut || Ok(())).unwrap();
        assert_eq!(output.pixels(), &[[0.875, 0.75, 0.25, 1.0]; 2]);
        drop(output);
        let original = session.worker_process_id();
        assert_eq!(
            fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&copy)
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock,
        );
        // No next render or shutdown request services this break. The
        // idle worker's own pump must wake native dispatch and retire it.
        let deadline = Instant::now() + CHILD_EXIT_WAIT_BUDGET + Duration::from_secs(1);
        loop {
            if session.process.child.try_wait().unwrap().is_some() {
                session.process.confirmed_exit();
                break;
            }
            assert!(
                Instant::now() < deadline,
                "idle worker {original} retained its lease"
            );
            thread::sleep(Duration::from_millis(5));
        }
        fs::OpenOptions::new().write(true).open(&copy).unwrap();
    }

    // Keep a writer on this copy before preparing either worker. Both
    // readers must use the full digest and refuse the changed binary.
    use std::io::{Seek, SeekFrom, Write};
    let mut writer = std::fs::OpenOptions::new().read(true).write(true).open(&copy).unwrap();
    let mut session = prepare().unwrap();
    let pending = await_child();
    writer.seek(SeekFrom::End(-1)).unwrap();
    let mut byte = [0];
    writer.read_exact(&mut byte).unwrap();
    writer.seek(SeekFrom::End(-1)).unwrap();
    writer.write_all(&[byte[0] ^ 1]).unwrap();
    drop(writer);
    let input = EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(2, 1),
        format,
        mondrian_core::ImageSampling::UNIT_SQUARE,
        vec![[0.125, 0.25, 0.75, 1.0]; 2],
    )
    .unwrap();
    let mut diagnostic = OpenFxRenderDiagnostic::default();
    let timing = OpenFxRenderTiming {
        frame: 0.0,
        frame_rate: 24.0,
        first_frame: 0.0,
        last_frame: 4.0,
    };
    let error = session
        .render_diagnostic(
            &timing,
            &parameters,
            &input,
            &mut || Ok(()),
            &mut diagnostic,
        )
        .unwrap_err();
    assert!(
        matches!(error, OpenFxHostError::Invalid(ref reason)
        if reason == "OpenFX binary changed before render"),
        "{error:?}"
    );
    assert!(!diagnostic.request_committed);
    assert!(!diagnostic.accepted_output);
    assert!(session.take_feedback().is_none());
    assert_eq!(session.process.state, ProcessState::Settled);
    for result in [
        pending.advance(None, &mut || Ok(())).map(|_| ()),
        prepare().map(|_| ()),
    ] {
        assert!(
            matches!(result, Err(OpenFxHostError::Invalid(ref reason))
            if reason == "selected OpenFX binary changed since discovery"),
            "{result:?}"
        );
    }
}

#[test]
fn successful_native_response_requires_exact_typed_alpha_metadata() {
    let packet = serde_json::json!({
        "kind": "rendered", "sequence": 7, "alpha": "straight_float",
        "overlay_content": crate::openfx_host::overlay::OverlayContent::None,
        "feedback": empty_feedback(),
        "worker_residency": {
            "native_bytes": 0, "curve_bytes": 0, "device_bytes": 0, "suite_memory_bytes": null,
        },
        "diagnostic": null,
    });
    for representation in ["straight_float", "premultiplied_float", "opaque"] {
        let mut value = packet.clone();
        value["alpha"] = serde_json::json!(representation);
        assert!(serde_json::from_value::<Response>(value).is_ok());
    }
    let mut missing = packet.clone();
    missing.as_object_mut().unwrap().remove("alpha");
    assert!(serde_json::from_value::<Response>(missing).is_err());
    let mut unknown = packet.clone();
    unknown["alpha"] = serde_json::json!("unknown");
    assert!(serde_json::from_value::<Response>(unknown).is_err());
    let mut extra = packet;
    extra["status"] = serde_json::json!(0);
    assert!(serde_json::from_value::<Response>(extra).is_err());
}

#[cfg(any(windows, unix))]
fn retirement_status(code: u32) -> std::process::ExitStatus {
    #[cfg(windows)]
    {
        use std::os::windows::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(code)
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        std::process::ExitStatus::from_raw((code as i32) << 8)
    }
}

#[cfg(any(windows, unix))]
#[test]
fn timely_closed_receipt_allows_later_exit_without_accepting_wrong_or_late_packets() {
    assert!(serde_json::from_str::<Response>(r#"{"kind":"closed"}"#).is_err());
    let start = Instant::now();
    let control_deadline = start + RETIRE;
    let closed_at = start + RETIRE / 2;
    let exit_deadline =
        acknowledged_exit_deadline(Response::ActionsClosed {}, control_deadline, closed_at)
            .expect("timely teardown acknowledgement");
    let observed_at = control_deadline + Duration::from_millis(1);
    assert!(observe_retirement_exit(
        exit_deadline,
        || observed_at,
        || { Ok(Some(retirement_status(0))) }
    )
    .expect("query within the OS exit budget")
    .expect("observed successful exit")
    .graceful
    .is_ok());
    assert!(matches!(
        acknowledged_exit_deadline(
            Response::ActionsClosed {},
            control_deadline,
            control_deadline
        ),
        Err(OpenFxHostError::DeadlineExceeded)
    ));
    assert!(matches!(
        acknowledged_exit_deadline(
            Response::Ready { version: VERSION, nonce: String::new() },
            control_deadline,
            closed_at,
        ),
        Err(OpenFxHostError::Unavailable(_))
    ));
    assert!(matches!(
        observe_retirement_exit(
            exit_deadline,
            || exit_deadline,
            || { panic!("missed OS exit deadline cannot start another wait") }
        ),
        Err(OpenFxHostError::DeadlineExceeded)
    ));
}

#[test]
fn termination_wait_expiration_and_early_timeouts_never_renew_the_budget() {
    let start = Instant::now();
    let error = wait_for_termination_until(
        start,
        || start,
        |_| panic!("expired cleanup budget must not wait"),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);

    let deadline = start + Duration::from_millis(10);
    let mut clocks = [0, 1, 3, 10].into_iter();
    let mut remaining = Vec::new();
    let error = wait_for_termination_until(
        deadline,
        || start + Duration::from_millis(clocks.next().expect("no renewed deadline")),
        |budget| {
            remaining.push(budget);
            Ok(None)
        },
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert_eq!(remaining, [10, 9, 7].map(Duration::from_millis));
    assert!(clocks.next().is_none());
}

#[cfg(any(windows, unix))]
#[test]
fn termination_wait_late_status_settles_resources_without_graceful_success() {
    let start = Instant::now();
    let deadline = start + RETIRE;
    for code in [0, 7] {
        let clock = std::cell::Cell::new(start);
        let status = wait_for_termination_until(
            deadline,
            || clock.get(),
            |_| {
                clock.set(deadline + Duration::from_nanos(1));
                Ok(Some(retirement_status(code)))
            },
        )
        .expect("actual late exit confirms resources can be retired");
        assert_eq!(status.code(), Some(code as i32));
        let mut clocks = [start, clock.get()].into_iter();
        let observed = observe_retirement_exit(
            deadline,
            || clocks.next().expect("original pre/post exit query clock reads"),
            || Ok(Some(status)),
        )
        .unwrap()
        .unwrap();
        assert!(matches!(
            observed.graceful,
            Err(OpenFxHostError::DeadlineExceeded)
        ));
    }
}

#[test]
fn termination_wait_io_error_is_immediate_and_preserves_os_error() {
    let start = Instant::now();
    let mut clocks = [start].into_iter();
    let error = wait_for_termination_until(
        start + RETIRE,
        || clocks.next().expect("failed OS wait must not retry"),
        |_| Err(io::Error::from_raw_os_error(6)),
    )
    .unwrap_err();
    assert_eq!(error.raw_os_error(), Some(6));
    assert!(clocks.next().is_none());
}

#[test]
fn retirement_exit_expired_before_query_never_observes_or_accepts_a_child() {
    let deadline = Instant::now();
    for resumed_at in [deadline, deadline + Duration::from_nanos(1)] {
        assert!(matches!(
            observe_retirement_exit(
                deadline,
                || resumed_at,
                || panic!("expired observation must not query the Child"),
            ),
            Err(OpenFxHostError::DeadlineExceeded)
        ));
    }
}

#[cfg(any(windows, unix))]
#[test]
fn retirement_exit_query_crossing_deadline_retains_status_but_never_succeeds() {
    let start = Instant::now();
    let deadline = start + RETIRE;
    for code in [0, 7] {
        for observed_at in [deadline, deadline + Duration::from_nanos(1)] {
            let mut times = [start, observed_at].into_iter();
            let mut queries = 0;
            let observed = observe_retirement_exit(
                deadline,
                || times.next().expect("only pre/post query clock reads"),
                || {
                    queries += 1;
                    Ok(Some(retirement_status(code)))
                },
            )
            .expect("actual late OS exit remains available for settlement")
            .expect("same queried Child has exited");
            assert_eq!(queries, 1);
            assert!(times.next().is_none());
            assert_eq!(observed.status.code(), Some(code as i32));
            assert!(matches!(
                observed.graceful,
                Err(OpenFxHostError::DeadlineExceeded)
            ));
        }
    }
}

#[cfg(any(windows, unix))]
#[test]
fn retirement_exit_before_deadline_preserves_success_and_nonzero_failure() {
    let start = Instant::now();
    let deadline = start + RETIRE;
    for code in [0, 7] {
        let mut times = [start, deadline - Duration::from_nanos(1)].into_iter();
        let observed = observe_retirement_exit(
            deadline,
            || times.next().expect("pre/post query clock reads"),
            || Ok(Some(retirement_status(code))),
        )
        .expect("query succeeds")
        .expect("actual OS exit");
        assert!(times.next().is_none());
        assert_eq!(observed.status.code(), Some(code as i32));
        if code == 0 {
            assert!(observed.graceful.is_ok());
        } else {
            assert!(matches!(observed.graceful,
                Err(OpenFxHostError::WorkerFailed(detail))
                    if detail == observed.status.to_string()));
        }
    }
}

#[test]
fn retirement_exit_pending_uses_original_deadline_without_an_extra_query() {
    let start = Instant::now();
    let deadline = start + RETIRE;
    let mut times = [
        start,
        start + Duration::from_millis(1),
        deadline - Duration::from_nanos(1),
        deadline,
    ]
    .into_iter();
    let mut queries = 0;
    for pending in [true, false] {
        let result = observe_retirement_exit(
            deadline,
            || times.next().expect("bounded original clock sequence"),
            || {
                queries += 1;
                Ok(None)
            },
        );
        if pending {
            assert!(matches!(result, Ok(None)));
        } else {
            assert!(matches!(result, Err(OpenFxHostError::DeadlineExceeded)));
        }
    }
    assert_eq!(queries, 2);
    assert!(times.next().is_none());
}

#[test]
fn retirement_exit_query_error_keeps_original_control_error() {
    let start = Instant::now();
    let mut clocks = 0;
    let mut queries = 0;
    let result = observe_retirement_exit(
        start + RETIRE,
        || {
            clocks += 1;
            start
        },
        || {
            queries += 1;
            Err(io::Error::from_raw_os_error(6))
        },
    );
    assert_eq!(
        clocks, 1,
        "query error is not reclassified by a later clock read"
    );
    assert_eq!(queries, 1);
    assert!(matches!(result, Err(OpenFxHostError::Unavailable(detail))
        if detail == format!("native session control failed: {}", io::Error::from_raw_os_error(6))));
}

fn pair() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("listener");
    let sender = TcpStream::connect(listener.local_addr().expect("address")).expect("sender");
    let (receiver, _) = listener.accept().expect("receiver");
    configure(&receiver, POLL).expect("bounded receiver");
    (sender, receiver)
}

#[test]
fn partial_packets_survive_poll_timeouts_without_losing_bytes() {
    let (mut sender, mut receiver) = pair();
    let writer = thread::spawn(move || {
        let body = serde_json::to_vec(&Response::Rendered {
            sequence: 17,
            alpha: mondrian_core::ColorFrameAlpha::StraightFloat,
            overlay_content: crate::openfx_host::overlay::OverlayContent::None,
            feedback: empty_feedback(),
            worker_residency: WorkerResidency::default(),
            diagnostic: None,
        })
        .expect("body");
        let header = (body.len() as u32).to_be_bytes();
        sender.write_all(&header[..2]).expect("partial header");
        thread::sleep(POLL * 2);
        sender.write_all(&header[2..]).expect("remaining header");
        for bytes in body.chunks(3) {
            sender.write_all(bytes).expect("fragment");
            thread::sleep(Duration::from_millis(1));
        }
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    let response: Response = read_packet(&mut receiver, &mut || {
        if Instant::now() >= deadline {
            Err(OpenFxHostError::DeadlineExceeded)
        } else {
            Ok(())
        }
    })
    .expect("complete fragmented response");
    assert!(matches!(
        response,
        Response::Rendered {
            sequence: 17,
            alpha: mondrian_core::ColorFrameAlpha::StraightFloat,
            ..
        }
    ));
    writer.join().expect("writer");
}

#[test]
fn packet_bounds_truncation_and_unknown_fields_fail_closed() {
    for length in [0_u32, MAX_WORKER_REQUEST_BYTES as u32 + 1] {
        let (mut sender, mut receiver) = pair();
        sender.write_all(&length.to_be_bytes()).expect("header");
        assert!(
            matches!(read_packet::<Response>(&mut receiver, &mut || Ok(())), Err(OpenFxHostError::Unavailable(reason)) if reason.contains("bound"))
        );
    }
    let (mut sender, mut receiver) = pair();
    sender.write_all(&[0, 0]).expect("truncated header");
    drop(sender);
    assert!(
        matches!(read_packet::<Response>(&mut receiver, &mut || Ok(())), Err(OpenFxHostError::Unavailable(reason)) if reason.contains("mid-packet"))
    );
    let (mut sender, mut receiver) = pair();
    let body = br#"{"kind":"actions_closed","unexpected":1}"#;
    sender.write_all(&(body.len() as u32).to_be_bytes()).expect("header");
    sender.write_all(body).expect("body");
    assert!(
        matches!(read_packet::<Response>(&mut receiver, &mut || Ok(())), Err(OpenFxHostError::Unavailable(reason)) if reason.contains("malformed"))
    );
}

#[test]
fn cancellation_interrupts_a_stalled_partial_packet() {
    let (mut sender, mut receiver) = pair();
    sender.write_all(&100_u32.to_be_bytes()).expect("header");
    sender.write_all(b"partial").expect("partial body");
    let cancellation = mondrian_core::ExecutionCancellationToken::new();
    let worker_token = cancellation.clone();
    let canceler = thread::spawn(move || {
        thread::sleep(POLL * 3);
        worker_token.cancel();
    });
    let started = Instant::now();
    let result = read_packet::<Response>(&mut receiver, &mut || {
        if cancellation.is_canceled() {
            Err(OpenFxHostError::Canceled)
        } else if started.elapsed() > Duration::from_secs(2) {
            Err(OpenFxHostError::DeadlineExceeded)
        } else {
            Ok(())
        }
    });
    assert!(matches!(result, Err(OpenFxHostError::Canceled)));
    canceler.join().expect("canceler");
}

#[test]
fn worker_rejects_truncated_and_oversized_shared_frames_before_native_loading() {
    for size in [0, 16, 31, 33, 64] {
        let file = tempfile::NamedTempFile::new().expect("shared file");
        file.as_file().set_len(size).expect("malformed extent");
        let prepare = Prepare {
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
            binary_path: PathBuf::from("never-loaded.ofx"),
            bundle_path: PathBuf::from("never-loaded.ofx.bundle"),
            binary_content: VerifiedBinaryContent::empty_fixture(),
            plugin: OpenFxPluginDescriptor {
                identifier: "test".to_owned(),
                api_version: 1,
                version_major: 1,
                version_minor: 0,
            },
            width: 1,
            height: 1,
            viewport: Some(ViewportStorage::File { path: file.path().to_path_buf() }),
            input_alpha: mondrian_core::ColorFrameAlpha::StraightFloat,
            owner: mondrian_core::EffectProcessorOwnerId::new(),

            project_geometry: mondrian_effects::EffectProjectGeometry::new(
                1,
                1,
                mondrian_core::SampleAspectRatio::SQUARE,
            )
            .expect("explicit owner project geometry"),
        };
        assert!(
            matches!(map_fixture_frames(&prepare), Err(OpenFxHostError::Invalid(reason)) if reason == "shared frame has an invalid size")
        );
    }
}
#[test]
fn parent_namespace_schema_has_one_generation_and_refuses_stale_or_missing_identity() {
    // Nonexistent paths prove envelope admission is before any map/load.
    let mut prepare = Prepare {
        viewer_overlay: OpenFxOverlayMode::Disabled,
        context: OpenFxContext::Filter,
        input_layout: OpenFxInputLayout::for_context(OpenFxContext::Filter).unwrap(),
        render_mode: OpenFxRenderMode::Independent,
        backend: OpenFxRenderBackend::Cpu,
        opencl_device: None,
        callback_workers: 1,
        parameter_bytes_support: OpenFxBytesSupport::Disabled,
        version: VERSION,
        nonce: "actual nonce".to_owned(),
        binary_path: PathBuf::from("must-never-load.ofx"),
        bundle_path: PathBuf::from("must-never-load.ofx.bundle"),
        binary_content: VerifiedBinaryContent::empty_fixture(),
        plugin: OpenFxPluginDescriptor {
            identifier: "must-never-execute".to_owned(),
            api_version: 1,
            version_major: 1,
            version_minor: 0,
        },
        width: 1,
        height: 1,
        viewport: Some(ViewportStorage::File { path: PathBuf::from("must-never-map") }),
        input_alpha: mondrian_core::ColorFrameAlpha::StraightFloat,
        owner: mondrian_core::EffectProcessorOwnerId::new(),

        project_geometry: mondrian_effects::EffectProjectGeometry::new(
            1,
            1,
            mondrian_core::SampleAspectRatio::SQUARE,
        )
        .expect("explicit owner project geometry"),
    };
    assert!(validate_prepare_envelope(&prepare, "actual nonce").is_ok());
    let mut device = OpenFxVulkanDevice { device_uuid: [1; 16], driver_uuid: [2; 16] };
    prepare.opencl_device = Some(OpenFxOpenClDevice::VulkanGl(device));
    assert!(validate_prepare_envelope(&prepare, "actual nonce").is_err()); // CPU profile
    prepare.backend = OpenFxRenderBackend::OpenClBuffers;
    assert_eq!(
        validate_prepare_envelope(&prepare, "actual nonce").is_ok(),
        cfg!(any(target_os = "windows", target_os = "linux"))
    );
    device.driver_uuid = [0; 16];
    prepare.opencl_device = Some(OpenFxOpenClDevice::VulkanGl(device));
    assert!(validate_prepare_envelope(&prepare, "actual nonce").is_err());
    prepare.backend = OpenFxRenderBackend::Cpu;
    prepare.opencl_device = None;
    for stale in (0..VERSION).chain([u16::MAX]) {
        prepare.version = stale;
        assert!(matches!(
            validate_prepare_envelope(&prepare, "actual nonce"),
            Err(OpenFxHostError::Invalid(_))
        ));
    }
    prepare.version = VERSION;
    assert!(validate_prepare_envelope(&prepare, "wrong nonce").is_err());
    prepare.callback_workers = 4;
    assert!(validate_prepare_envelope(&prepare, "actual nonce").is_ok());
    for invalid_workers in [0, u32::MAX] {
        prepare.callback_workers = invalid_workers;
        assert!(validate_prepare_envelope(&prepare, "actual nonce").is_err());
    }
    prepare.callback_workers = 1;
    let largest_exact = 1_i64 << 53;
    prepare.render_mode = OpenFxRenderMode::Ordered(OpenFxSequentialRange {
        first_frame: -largest_exact,
        last_frame: largest_exact,
    });
    assert!(validate_prepare_envelope(&prepare, "actual nonce").is_ok());
    for (first_frame, last_frame) in [(1, 0), (-largest_exact - 1, 0), (0, largest_exact + 1)] {
        prepare.render_mode =
            OpenFxRenderMode::Ordered(OpenFxSequentialRange { first_frame, last_frame });
        assert!(validate_prepare_envelope(&prepare, "actual nonce").is_err());
    }
    prepare.render_mode = OpenFxRenderMode::Interactive;
    assert!(validate_prepare_envelope(&prepare, "actual nonce").is_ok());
    prepare.viewport = None;
    let (bytes, viewport) = map_fixture_frames(&prepare).unwrap();
    assert_eq!(bytes, size_of::<[f32; 4]>());
    assert!(viewport.is_none());
    assert!(FramePurpose::Image(ImageCoverage::Full).admit_transport(false, false).is_ok());
    assert!(FramePurpose::OutputDomain.admit_transport(false, false).is_ok());
    assert!(FramePurpose::Image(ImageCoverage::Full).admit_transport(false, true).is_err());
    assert!(FramePurpose::Pixels.admit_transport(false, false).is_err());
    let packet = serde_json::to_value(&prepare).unwrap();
    let mut unknown_digest = packet.clone();
    unknown_digest["binary_content"]["algorithm"] = serde_json::json!("sha1");
    assert!(serde_json::from_value::<Prepare>(unknown_digest).is_err());
    let mut wrong_length = packet;
    wrong_length["binary_content"]["digest"] = serde_json::json!(vec![0; 31]);
    assert!(serde_json::from_value::<Prepare>(wrong_length).is_err());
    let mut invalid_mode = serde_json::to_value(&prepare).unwrap();
    invalid_mode["render_mode"] = serde_json::json!({
        "interactive": {"first_frame": 0, "last_frame": 3}
    });
    assert!(serde_json::from_value::<Prepare>(invalid_mode).is_err());
    for field in [
        "owner",
        "context",
        "input_layout",
        "render_mode",
        "viewport",
        "opencl_device",
        "project_geometry",
        "plugin",
        "binary_content",
    ] {
        let mut missing = serde_json::to_value(&prepare).expect("canonical Prepare schema");
        missing.as_object_mut().expect("schema object").remove(field);
        assert!(
            serde_json::from_value::<Prepare>(missing).is_err(),
            "no schema fallback without {field}"
        );
    }
    for field in [
        "version_major",
        "version_minor",
        "api_version",
        "identifier",
    ] {
        let mut missing = serde_json::to_value(&prepare).unwrap();
        missing["plugin"].as_object_mut().unwrap().remove(field);
        assert!(
            serde_json::from_value::<Prepare>(missing).is_err(),
            "exact plugin identity requires {field}"
        );
    }
    prepare.plugin.api_version = 2;
    assert!(validate_prepare_envelope(&prepare, "actual nonce").is_err());
    prepare.plugin.api_version = 1;
    prepare.context = OpenFxContext::General;
    assert!(validate_prepare_envelope(&prepare, "actual nonce").is_err());
    prepare.input_layout = OpenFxInputLayout::Named(Box::new([]));
    assert!(validate_prepare_envelope(&prepare, "actual nonce").is_ok());
    prepare.context = OpenFxContext::Generator;
    assert!(validate_prepare_envelope(&prepare, "actual nonce").is_err());
    prepare.context = OpenFxContext::Filter;
    prepare.input_layout = OpenFxInputLayout::Source;
    for geometry in [
        serde_json::json!({"width":0,"height":7,"pixel_aspect_ratio":{"numerator":2,"denominator":1}}),
        serde_json::json!({"width":10,"height":0,"pixel_aspect_ratio":{"numerator":2,"denominator":1}}),
        serde_json::json!({"width":10,"height":7,"pixel_aspect_ratio":{"numerator":0,"denominator":1}}),
        serde_json::json!({"width":10,"height":7,"pixel_aspect_ratio":{"numerator":2,"denominator":0}}),
        serde_json::json!({"width":10,"height":7,"pixel_aspect_ratio":{"numerator":2,"denominator":1},"offset":[1,0]}),
    ] {
        let mut invalid = serde_json::to_value(&prepare).unwrap();
        invalid["project_geometry"] = geometry;
        assert!(
            serde_json::from_value::<Prepare>(invalid).is_err(),
            "invalid geometry cannot reach map/load"
        );
    }
    prepare.owner = mondrian_core::EffectProcessorOwnerId(uuid::Uuid::nil());
    assert!(validate_prepare_envelope(&prepare, "actual nonce").is_err());
    assert_eq!(
        OPENFX_RESIDENT_WORKER_ARGUMENT, "--internal-openfx-session-v13",
        "sole worker dispatch uses the current generation"
    );
}
