//! Verify a cold native instrument edit through archive reopening and public export.

use super::*;
use crate::app::exporting::TimelineExportRequest;
use mondrian_core::{FrameRounding, TimelineTime};
use mondrian_export::preset::{ExportOutputPolicy, ExportPreset, TimelineExportRange};
use mondrian_export::queue::JobStatus;
use mondrian_media::AudioPcmNativeAuthorHandoffStatus;
use std::path::Path;

#[test]
#[ignore = "requires published Tack VST3, Product worker, desktop edit and PCM24 export"]
fn tack_native_output_edit_survives_cold_project_reopen() {
    let (sequence, resolver) = tack_instrument();
    let edit = material("MONDRIAN_TACK_RACK_LAB");
    let ready = edit.join("editor-ready");
    assert!(std::fs::read_dir(&edit).unwrap().next().is_none());
    let archive = edit.join("Tack.mdp");
    let track = sequence.audio_tracks[0].id;
    let instance = |sequence: &Sequence| {
        sequence.audio_program.track_channels[&track].strip.pre_fader.processors[0].clone()
    };
    let processor = instance(&sequence).id;
    let original = instance(&sequence).opaque_state.expect("captured factory state");
    let mut state = AppState::with_audio_processor_resolver(resolver.clone());
    install_software_output(&mut state, AudioPlaybackConfig::product_default(), DELAY);
    state.test_set_sequence(Some(sequence));

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        state.synchronize_playback_authoring_binding().unwrap();
        let (source, target) = open_rack_editor(&mut state, processor);
        std::fs::write(ready, "Mix & FX > Outputs: Individual").unwrap();
        let mut acknowledged = false;
        let mut last_handoff = None;
        let now = Instant::now();
        let expected = loop {
            state
                .pump_audio_output_clocked_for_test(&mut Instant::now, &mut |_, event| {
                    if let AudioPlaybackEvent::NativeAuthorHandoffObserved {
                        renderer_id,
                        proposal,
                        status,
                        ..
                    } = event
                        && *renderer_id == source
                        && proposal.target().instance == processor
                    {
                        acknowledged |=
                            matches!(
                                status,
                                AudioPcmNativeAuthorHandoffStatus::Acknowledged { .. }
                            ) && proposal.state().is_some_and(|state| state != &original);
                        last_handoff = Some(format!("{status:?}"));
                    }
                })
                .unwrap();
            let sequence = state.active_sequence().unwrap();
            if acknowledged
                && instance(sequence).opaque_state.as_ref().is_some_and(|s| s != &original)
            {
                break sequence.clone();
            }
            assert!(now.elapsed() < Duration::from_secs(60),
                "cold Tack edit did not reach author state; last handoff={last_handoff:?}, status={:?}",
                state.status_hint().map(|(message, _)| message.id));
            std::thread::sleep(Duration::from_millis(5));
        };
        let close = settled_rack_action(&mut state, processor, "native-editor-close");
        state.dispatch_action(close).unwrap();
        poll_editor_operation(&mut state, |renderer, outcome| {
            assert_eq!(renderer, source);
            let Outcome::Closed { target: closed } = outcome else {
                panic!("Tack Rack did not close: {outcome:?}");
            };
            assert_eq!(closed.root_session, target.root_session);
            assert_eq!(closed.local_session, target.local_session);
            assert_eq!(
                (closed.owner, closed.insertion, closed.instance),
                (target.owner, target.insertion, target.instance)
            );
        });
        let project = state.authoring.as_ref().unwrap().project_id();
        let session = state.authoring_session_id().unwrap();
        state.save_project_file_as(archive.clone()).unwrap();
        state.close_project().unwrap();
        (expected, project, session)
    }));
    let shutdown = state.shutdown_for_endurance(Instant::now() + Duration::from_secs(2));
    let (expected, project, session) =
        result.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    assert!(shutdown.all_resources_released(), "{shutdown:?}");

    let mut fresh = AppState::with_audio_processor_resolver(resolver);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        fresh.open_project_file(archive).unwrap();
        let author = fresh.authoring.as_ref().unwrap();
        assert_eq!(author.project_id(), project);
        assert_ne!(author.session_id(), session);
        assert!(fresh.active_sequence().unwrap().author_state_eq_ignoring_revision(&expected));
        assert_individual_stems(&mut fresh, &expected, &edit.join("individual.wavstems"));
        fresh.close_project().unwrap();
    }));
    let shutdown = fresh.shutdown_for_endurance(Instant::now() + Duration::from_secs(2));
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
    assert!(shutdown.all_resources_released(), "{shutdown:?}");
}

fn assert_individual_stems(state: &mut AppState, sequence: &Sequence, output: &Path) {
    let program = &sequence.audio_program;
    let duration_seconds = program.outputs.len();
    let end = TimelineTime::new(duration_seconds as i64, 1).unwrap();
    let job = state
        .enqueue_timeline_export(TimelineExportRequest {
            preset: ExportPreset::audio_stems_pcm24(),
            sequence_id: Some(sequence.id),
            range: TimelineExportRange::WorkArea {
                start_frame: 0,
                end_frame_exclusive: end
                    .to_frame_position(sequence.settings.frame_rate, FrameRounding::Ceil)
                    .unwrap()
                    .frame,
            },
            output_path: output.to_owned(),
            output_policy: ExportOutputPolicy::CreateNew,
            broadcast_qc: None,
            regulatory_pse: None,
            frozen_ancillary: None,
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        state.poll_export_queue();
        let status = state
            .export_jobs_snapshot()
            .into_iter()
            .find(|item| item.id == job)
            .unwrap()
            .status;
        if status.is_terminal() {
            assert!(matches!(status, JobStatus::Completed), "{status:?}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Tack stem export did not complete"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(output.join("manifest.json")).unwrap()).unwrap();
    let stems = manifest["stems"].as_array().unwrap();
    assert_eq!(stems.len(), program.outputs.len());
    let bytes_per_second = sequence.settings.audio_sample_rate as usize
        * sequence.settings.audio_channel_layout.channel_count()
        * 3;
    for (index, (stem, expected)) in stems.iter().zip(&program.outputs).enumerate() {
        assert_eq!(stem["name"], expected.name.as_str());
        let path = output.join(stem["file_name"].as_str().unwrap());
        let decoded = mondrian_media::ffmpeg_command()
            .unwrap()
            .args(["-v", "error", "-i"])
            .arg(path)
            .args([
                "-map",
                "0:a:0",
                "-c:a",
                "pcm_s24le",
                "-f",
                "s24le",
                "pipe:1",
            ])
            .output()
            .unwrap();
        assert!(
            decoded.status.success(),
            "{}",
            String::from_utf8_lossy(&decoded.stderr)
        );
        let pcm = decoded.stdout;
        assert_eq!(
            pcm.len(),
            duration_seconds * bytes_per_second,
            "{}",
            expected.name
        );
        if index == 0 {
            assert!(
                pcm.iter().all(|&byte| byte == 0),
                "Individual mode Main must be silent"
            );
        } else {
            let start = (index - 1) * bytes_per_second;
            let stop = start + bytes_per_second / 2;
            assert!(
                pcm[..start].iter().all(|&byte| byte == 0),
                "{} early signal",
                expected.name
            );
            assert!(
                pcm[start..stop].iter().any(|&byte| byte != 0),
                "{} missing voice",
                expected.name
            );
        }
    }
}
