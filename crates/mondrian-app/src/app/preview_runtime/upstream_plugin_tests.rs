//! Authored General inputs through the original media/Preview/Export owners.
use super::*;
use mondrian_core::automation::AnimationParameterAddress;
use mondrian_core::{ClipId, EffectId};
use mondrian_timeline::{EffectImageInput, EffectImageInputSource};
use std::collections::{BTreeMap, HashMap};

#[path = "upstream_title_plugin_tests.rs"]
mod title;

#[path = "upstream_nested_plugin_tests.rs"]
mod nested;

#[path = "clip_image_plugin_tests.rs"]
mod picture;

const RATE: Rational = Rational::FPS_50;
pub(super) const MEDIA: [u32; 2] = [160, 96];
const CANVAS: [u32; 2] = [192, 128];
const SOURCE_FRAMES: u8 = 12;
const EXPOSURE_END: i64 = 10;
const FRAMES: [i64; 4] = [2, 5, 8, 5];

fn snapshot(state: &AppState) -> mondrian_export::preset::TimelineExportSnapshot {
    crate::app::exporting::capture_timeline_export_snapshot(
        state,
        state.active_sequence().unwrap().clone(),
        state.export_sequences_snapshot(),
        mondrian_export::preset::TimelineExportRange::WorkArea {
            start_frame: 0,
            end_frame_exclusive: i64::from(SOURCE_FRAMES),
        },
        false,
    )
    .unwrap()
}

fn effect(state: &AppState, clip: ClipId, id: EffectId) -> mondrian_effects::EffectNode {
    state
        .active_sequence()
        .unwrap()
        .find_clip(clip)
        .unwrap()
        .effects
        .iter()
        .find(|node| node.id == id)
        .unwrap()
        .clone()
}

fn strip_fixture_effects(clip: &mut mondrian_timeline::Clip) {
    while let Some(id) = clip.effects.last().map(|effect| effect.id) {
        clip.remove_effect(id).unwrap();
    }
}

fn set_value(
    state: &mut AppState,
    clip: ClipId,
    id: EffectId,
    parameter: &AnimationParameterAddress,
    value: f64,
) {
    state
        .dispatch_action(
            ProductAction::VisualEffect(VisualEffectProductAction::SetParameterValue(Box::new(
                VisualEffectSetParameterValuePayload {
                    clip_id: clip,
                    effect_id: id,
                    write: ParameterValueWrite::Value {
                        parameter: parameter.clone(),
                        value: PropertyValue::Double(value),
                    },
                },
            )))
            .into_external_action(),
        )
        .unwrap();
}

pub(super) fn encode_media(directory: &std::path::Path) -> PathBuf {
    let directory = directory.join("media");
    std::fs::create_dir(&directory).unwrap();
    let raw = directory.join("source.y4m");
    let source = directory.join("source.mkv");
    let mut bytes = format!(
        "YUV4MPEG2 W{} H{} F{}:{} Ip A1:1 C444 XCOLORRANGE=LIMITED\n",
        MEDIA[0], MEDIA[1], RATE.num, RATE.den,
    )
    .into_bytes();
    for frame in 0..SOURCE_FRAMES {
        bytes.extend_from_slice(b"FRAME\n");
        for plane in 0..3 {
            for y in 0..MEDIA[1] {
                for x in 0..MEDIA[0] {
                    bytes.push(match plane {
                        0 => 48 + frame * 8 + ((x / 16 + 2 * (y / 16)) % 8) as u8,
                        1 => 112 + frame * 2,
                        _ => 144 - frame * 2,
                    });
                }
            }
        }
    }
    std::fs::write(&raw, bytes).unwrap();
    let encoded = mondrian_media::ffmpeg_command()
        .expect("resolve FFmpeg for the upstream media fixture")
        .args(["-nostdin", "-loglevel", "error", "-y", "-i"])
        .arg(raw)
        .args([
            "-c:v",
            "ffv1",
            "-level",
            "3",
            "-color_range",
            "tv",
            "-colorspace",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_primaries",
            "bt709",
            "-an",
        ])
        .arg(&source)
        .output()
        .unwrap();
    assert!(
        encoded.status.success(),
        "{}",
        String::from_utf8_lossy(&encoded.stderr)
    );
    source
}

fn reference_ticks(
    state: &AppState,
    mut reference: mondrian_timeline::Sequence,
    ticks: impl IntoIterator<Item = i64>,
) -> BTreeMap<i64, mondrian_renderer::CpuColorFrame> {
    // The fine grid expresses exact quarter-frame instants. Only the original
    // decoder/Source Sample Target chooses physical pictures; no test rounding
    // policy or plugin/prefix participates in these effect-free references.
    assert!(reference.video_tracks[0].clips[0].effects.is_empty());
    let rate = reference.settings.frame_rate;
    reference.settings.frame_rate = Rational::new(rate.num * 4, rate.den);
    let target = reference.settings.resolution;
    let captured = crate::app::exporting::capture_timeline_export_snapshot(
        state,
        reference,
        vec![],
        mondrian_export::preset::TimelineExportRange::WorkArea {
            start_frame: 0,
            end_frame_exclusive: i64::from(SOURCE_FRAMES) * 4,
        },
        false,
    )
    .unwrap();
    let mut frames = BTreeMap::new();
    for tick in ticks {
        frames.entry(tick).or_insert_with(|| {
            mondrian_export::queue::export_visual_frame_validation(&captured, tick, target)
                .unwrap()
                .working_frame
        });
    }
    frames
}

fn references(state: &AppState) -> BTreeMap<i64, mondrian_renderer::CpuColorFrame> {
    let frames = reference_ticks(
        state,
        state.active_sequence().unwrap().clone(),
        FRAMES.into_iter().flat_map(|frame| [frame * 4, frame * 4 + 2, frame * 4 - 1]),
    );
    assert_ne!(
        frames[&(FRAMES[0] * 4)],
        frames[&(FRAMES[2] * 4)],
        "actual file pictures must distinguish frame requests"
    );
    let frame = frames[&(FRAMES[0] * 4)].rgba_f32();
    assert!(
        frame.data.iter().any(|pixel| pixel[3] == 0.),
        "media differs from canvas"
    );
    assert!(
        frame
            .data
            .iter()
            .enumerate()
            .any(|(i, pixel)| { i % CANVAS[0] as usize > 100 && pixel[3] > 0. }),
        "input must extend beyond the old calibration ROI"
    );
    frames
}

fn associated_sample(mut pixel: [f32; 4], alpha: mondrian_core::ColorFrameAlpha) -> [f32; 4] {
    if !alpha.is_premultiplied() {
        let coverage = pixel[3];
        for component in &mut pixel[..3] {
            *component *= coverage;
        }
    }
    pixel
}

#[derive(Default)]
struct Lifecycles {
    phase: &'static str,
    owners: HashMap<
        mondrian_core::EffectProcessorOwnerId,
        (
            u64,
            u64,
            mondrian_effects::EffectFloatProcessorPreparation,
            u64,
        ),
    >,
    keys: Vec<(mondrian_effects::EffectFloatProcessorPreparation, u64)>,
    calls: usize,
    retained: usize,
}

impl Lifecycles {
    fn observe(&mut self, receipt: &mondrian_effects::EffectProcessorFeedbackReceipt) {
        let current = (
            receipt.feedback.snapshot.native_owner(),
            receipt.feedback.snapshot.invocation(),
            receipt.preparation,
            receipt.provider_revision,
        );
        assert_ne!(current.0, 0);
        assert!(current.1 > 0);
        if let Some(previous) = self.owners.insert(receipt.feedback.owner, current) {
            assert_eq!(
                current.0, previous.0,
                "one owner cannot change its native instance"
            );
            assert!(current.1 > previous.1, "native serial advances on reuse");
            assert_eq!(
                (current.2, current.3),
                (previous.2, previous.3),
                "one owner retains its original sizing and recipe revision"
            );
        }
        let key = (receipt.preparation, receipt.provider_revision);
        if !self.keys.contains(&key) {
            self.keys.push(key);
        }
        self.calls += 1;
        self.retained +=
            usize::from(receipt.retention == mondrian_effects::EffectProcessorRetention::Retained);
    }

    fn publish(&self, runtime: &PreviewProductionRuntime<()>) {
        // Optional residency promises no reuse across two requests. Keep one
        // bounded summary for actual key changes/evictions, not an audit history.
        let path = std::env::var_os("MONDRIAN_OPENFX_MEDIA_LIFETIMES").unwrap();
        let mut report: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let programs = runtime.visual_programs.borrow().diagnostics();
        let policy =
            runtime.heterogeneous_effect_decision.get().cpu_prefix_grant().effect_session();
        report[self.phase] = serde_json::json!({
            "calls": self.calls, "owners": self.owners.len(), "keys": self.keys.len(),
            "retained": self.retained, "evicted": self.calls - self.retained,
            "program_hits": programs.hits, "program_misses": programs.misses,
            "processor_instances_limit": policy.max_processor_instances,
            "processor_bytes_limit": policy.max_processor_bytes,
        });
        std::fs::write(path, serde_json::to_vec(&report).unwrap()).unwrap();
    }
}

fn verify(
    runtime: &PreviewProductionRuntime<()>,
    state: &mut AppState,
    clip: ClipId,
    id: EffectId,
    sources: &BTreeMap<i64, mondrian_renderer::CpuColorFrame>,
    authored: f64,
    lifecycles: &mut Lifecycles,
) {
    let before = serde_json::to_value(state.active_sequence().unwrap().find_clip(clip)).unwrap();
    for frame in FRAMES {
        // Match the original Window/Headless composition root. A freshly
        // constructed runtime otherwise has zero optional processor residency,
        // independently of the policy installed on AppState.
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        let (preview, feedback) = acquire_working(runtime, state, frame);
        let ticks = [frame * 4, frame * 4 + 2, frame * 4 - 1];
        let inputs = ticks.map(|tick| sources[&tick].rgba_f32());
        let gain = ticks.map(|tick| 2_f32.powf(tick as f32 / (4 * EXPOSURE_END) as f32));
        let actual = preview.rgba_f32();
        assert_eq!([actual.width, actual.height], CANVAS);
        for (i, pixel) in actual.data.iter().enumerate() {
            // The working-frame API declares its storage association. In
            // particular, the original resampling frontier can publish
            // StraightCoverage. Compare associated values without changing
            // any production pixels or assuming one storage representation.
            let sample = associated_sample(*pixel, actual.alpha);
            let basis =
                inputs.each_ref().map(|input| associated_sample(input.data[i], input.alpha));
            for lane in 0..3 {
                let expected = (basis[0][lane] * gain[0]
                    + 2. * basis[1][lane] * gain[1]
                    + 3. * basis[2][lane] * gain[2])
                    * (1. + authored) as f32
                    * 0.6;
                assert!(
                    (sample[lane] - expected).abs() < 2e-5,
                    "frame={frame},pixel={i},lane={lane},alpha={:?}: {pixel:?} associated={sample:?} expected={expected}", actual.alpha
                );
            }
            assert!((sample[3] - basis[0][3] * 0.6).abs() < 1e-6);
        }
        let exported = mondrian_export::queue::export_visual_frame_validation(
            &snapshot(state),
            frame,
            state.active_sequence().unwrap().settings.resolution,
        )
        .unwrap();
        assert_eq!(
            preview, exported.working_frame,
            "original Preview/Export working pixels"
        );
        assert_eq!(feedback.len(), 1);
        let receipt = feedback.iter().next().unwrap();
        assert_eq!(receipt.occurrence_id(), id.into());
        assert_eq!(
            [receipt.preparation.width, receipt.preparation.height],
            MEDIA,
            "original bank reference is actual media, independent of canvas"
        );
        lifecycles.observe(receipt);
        assert_eq!(
            serde_json::to_value(state.active_sequence().unwrap().find_clip(clip)).unwrap(),
            before,
            "execution may not edit the author or source bindings"
        );
    }
    lifecycles.publish(runtime);
}

fn enter_qualification(name: &str) {
    let selected = std::env::var("MONDRIAN_OPENFX_QUALIFICATION_CHILD").unwrap();
    assert!(selected.ends_with(&format!("::{name}")));
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_GENERAL_MODE").unwrap(),
        "upstream"
    );
    std::fs::write(
        std::env::var_os("MONDRIAN_OPENFX_QUALIFICATION_ENTRY").unwrap(),
        selected,
    )
    .unwrap();
    std::fs::write(
        std::env::var_os("MONDRIAN_OPENFX_MEDIA_LIFETIMES").unwrap(),
        b"{}",
    )
    .unwrap();
    ensure_test_ocio_loaded();
}

struct Fixture {
    state: AppState,
    sources: BTreeMap<i64, mondrian_renderer::CpuColorFrame>,
    clip: ClipId,
    id: EffectId,
    kind: mondrian_effects::EffectType,
    parameter: AnimationParameterAddress,
    directory: tempfile::TempDir,
}

fn register_general_fixture() -> (PathBuf, mondrian_effects::EffectType) {
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERAL_BINARY").unwrap());
    assert_eq!(
        crate::app::packaged_worker::discover_openfx_worker().unwrap(),
        helper
    );
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    assert_eq!(inspection.plugins.len(), 1);
    let plugin = &inspection.plugins[0];
    let kind = crate::openfx_effect::register_selected_openfx_version(
        &helper,
        &inspection,
        plugin,
        crate::openfx_host::OpenFxContext::General,
    )
    .unwrap();
    (binary, kind)
}

fn connect_general_fixture(
    state: &mut AppState,
    clip: ClipId,
    kind: mondrian_effects::EffectType,
) -> (EffectId, AnimationParameterAddress) {
    let id = state.add_effect_to_clip(clip, kind).unwrap();
    let connections = ["Detail", "Backdrop", "Foreground"]
        .map(|port| EffectImageInput {
            port: port.into(),
            source: EffectImageInputSource::Upstream,
        })
        .into();
    assert!(state.set_clip_effect_image_inputs(clip, id, Some(connections)).unwrap());
    let node = effect(state, clip, id);
    let parameters: Vec<_> = node
        .properties
        .iter()
        .filter(|(_, property)| matches!(property.static_value(), PropertyValue::Double(_)))
        .map(|(_, property)| property.address())
        .collect();
    let [parameter] = parameters.as_slice() else {
        panic!("fixture declares exactly one Double parameter")
    };
    set_value(state, clip, id, parameter, 0.5);
    (id, parameter.clone())
}

fn prepare_fixture() -> Fixture {
    let (binary, kind) = register_general_fixture();
    let directory = tempfile::tempdir().unwrap();
    let source = encode_media(directory.path());
    let info = mondrian_media::probe_media_info(&source).unwrap();
    assert_eq!(info.primary_video().unwrap().frame_rate, RATE);
    let mut state = AppState::new();
    pin_standard_execution_resources(&mut state);
    state
        .create_new_project_at(
            directory.path().join("general.mdp"),
            "General real media",
            CANVAS[0],
            CANVAS[1],
            RATE,
        )
        .unwrap();
    let asset = commit_preview_test_media(state.asset_library().unwrap(), source, info);
    let sequence = state.active_sequence().unwrap();
    state
        .dispatch_action(
            ProductAction::Timeline(TimelineProductAction::PlaceAsset(
                TimelineDropAssetPayload {
                    asset_id: asset,
                    target_track_id: sequence.video_tracks[0].id,
                    position: FramePosition::new(0, sequence.time_base()),
                },
            ))
            .into_external_action(),
        )
        .unwrap();
    let clip = state.active_sequence().unwrap().video_tracks[0].clips[0].id;
    install_temporal_plugin_catalog(
        &mut state,
        &binary,
        &kind,
        &directory.path().join("preferences.json"),
        crate::openfx_host::OpenFxContext::General,
    );
    let sources = references(&state);
    keyframe_exposure(&mut state, clip);
    let (id, parameter) = connect_general_fixture(&mut state, clip, kind.clone());
    Fixture {
        state,
        sources,
        clip,
        id,
        kind,
        parameter,
        directory,
    }
}

fn keyframe_exposure(state: &mut AppState, clip: ClipId) {
    let correction = state
        .add_effect_to_clip(clip, mondrian_effects::EffectType::BasicCorrection)
        .unwrap();
    let exposure = effect(state, clip, correction)
        .properties
        .unique_address_for_parameter_id(
            &mondrian_effects::EffectType::BasicCorrection
                .parameter_id("master_exposure")
                .unwrap(),
        )
        .unwrap();
    for (frame, value) in [(0, 0.), (EXPOSURE_END, 1.)] {
        state
            .dispatch_action(
                ProductAction::VisualEffect(VisualEffectProductAction::EditNumericCurve(Box::new(
                    VisualEffectEditNumericCurvePayload {
                        clip_id: clip,
                        effect_id: correction,
                        parameter: exposure.clone(),
                        edit: ClipCurveEditPayload::Upsert {
                            keyframe_id: None,
                            point: ClipCurveAuthorPoint {
                                time: TimelineTime::new(frame * RATE.den, RATE.num).unwrap(),
                                value: AnimationChannelValue::Number(value),
                            },
                        },
                    },
                )))
                .into_external_action(),
            )
            .unwrap();
    }
}

#[test]
#[ignore = "requires GeneralProbe upstream, same-source normal Product, FFmpeg and OCIO; actual NLE media"]
fn general_upstream_real_media_uses_original_preview_and_export_sources() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    enter_qualification("general_upstream_real_media_uses_original_preview_and_export_sources");
    let Fixture {
        mut state, sources, clip, id, parameter, directory, ..
    } = prepare_fixture();
    let owners = with_preview_runtime(|runtime| {
        let mut lifecycles = Lifecycles { phase: "live", ..Default::default() };
        verify(
            runtime,
            &mut state,
            clip,
            id,
            &sources,
            0.5,
            &mut lifecycles,
        );
        set_value(&mut state, clip, id, &parameter, 0.875);
        verify(
            runtime,
            &mut state,
            clip,
            id,
            &sources,
            0.875,
            &mut lifecycles,
        );
        assert!(state.undo_timeline().unwrap());
        verify(
            runtime,
            &mut state,
            clip,
            id,
            &sources,
            0.5,
            &mut lifecycles,
        );
        assert!(state.redo_timeline().unwrap());
        verify(
            runtime,
            &mut state,
            clip,
            id,
            &sources,
            0.875,
            &mut lifecycles,
        );
        lifecycles.owners
    });
    let before = serde_json::to_value(state.active_sequence().unwrap().find_clip(clip)).unwrap();
    let saved = directory.path().join("reopened.mdp");
    state.save_project_file_as(saved.clone()).unwrap();
    state.close_project().unwrap();
    drop(state);
    let mut reopened = AppState::new();
    pin_standard_execution_resources(&mut reopened);
    reopened.open_project_file(saved).unwrap();
    assert_eq!(
        serde_json::to_value(reopened.active_sequence().unwrap().find_clip(clip)).unwrap(),
        before
    );
    with_preview_runtime(|runtime| {
        let mut lifecycles = Lifecycles { phase: "reopened", ..Default::default() };
        verify(
            runtime,
            &mut reopened,
            clip,
            id,
            &sources,
            0.875,
            &mut lifecycles,
        );
        assert!(
            lifecycles.owners.keys().all(|owner| !owners.contains_key(owner)),
            "reopened project cannot reuse an owner from the closed runtime"
        );
    });
    reopened.close_project().unwrap();
}

#[test]
#[ignore = "requires GeneralProbe upstream, same-source normal Product, FFmpeg and OCIO; actual Source-wait cancellation"]
fn general_upstream_seek_cancels_actual_media_wait_and_recovers_without_stale_output() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    enter_qualification(
        "general_upstream_seek_cancels_actual_media_wait_and_recovers_without_stale_output",
    );
    let Fixture {
        mut state,
        sources,
        clip,
        id,
        kind,
        directory: _directory,
        ..
    } = prepare_fixture();
    let authored = serde_json::to_value(state.active_sequence().unwrap()).unwrap();
    with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        let mut lifecycles = Lifecycles { phase: "seek_recovery", ..Default::default() };
        let canceled_frames = [FRAMES[2], FRAMES[1], FRAMES[2]];
        for frame in canceled_frames {
            // The shared helper observes the actual native Source request,
            // withholds its original response, and seeks through the public
            // transport. Recovery first verifies that exact destination, then
            // the other known frames through the original Preview/Export owners.
            cancel_temporal_source_wait(runtime, &mut state, &kind, frame, FRAMES[0], |state| {
                verify(runtime, state, clip, id, &sources, 0.5, &mut lifecycles);
            });
            assert_eq!(
                serde_json::to_value(state.active_sequence().unwrap()).unwrap(),
                authored,
                "source-wait cancellation and recovery preserve canonical author state"
            );
        }
        assert_eq!(lifecycles.calls, canceled_frames.len() * FRAMES.len());
    });
    state.close_project().unwrap();
}

#[test]
#[ignore = "requires GeneralProbe upstream, same-source normal Product, FFmpeg and OCIO; actual source IO outage"]
fn general_upstream_source_failure_recovers_without_stale_output_or_quarantine() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    enter_qualification(
        "general_upstream_source_failure_recovers_without_stale_output_or_quarantine",
    );
    let Fixture { mut state, sources, clip, id, kind, directory, .. } = prepare_fixture();
    let authored = serde_json::to_value(state.active_sequence().unwrap()).unwrap();
    let online = directory.path().join("media");
    #[cfg(not(windows))]
    let offline = directory.path().join("offline-media");
    let source = online.join("source.mkv");
    let original = mondrian_core::MediaFileFingerprint::capture(&source);
    assert!(original.authorizes_reuse());
    with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        let evaluation = schedule_working(runtime, &mut state, FRAMES[2], None);
        let attempt = runtime.cpu_fallback_in_flight.borrow().as_ref().unwrap().attempt.clone();
        await_temporal_source_wait(runtime);
        let failures_before = runtime.metrics.decode_failures.get();
        let remembered_before = runtime.frame_store.borrow().diagnostics().failure_entries;
        let decoded_before = runtime.metrics.decode_successes.get();
        // Availability changes without replacing/editing the admitted object.
        // Windows may deny directory moves while media is open. Its mandatory
        // read lock instead exercises real IO refusal, acquired without waiting.
        // File Drop also releases that test-owned lock if an assertion unwinds.
        #[cfg(windows)]
        let locked = {
            let file = std::fs::File::open(&source).unwrap();
            file.try_lock().unwrap();
            assert!(std::fs::read(&source).is_err());
            assert_eq!(
                mondrian_core::MediaFileFingerprint::capture(&source),
                original
            );
            file
        };
        #[cfg(not(windows))]
        {
            std::fs::rename(&online, &offline).unwrap();
            assert!(!source.exists());
            assert_eq!(
                mondrian_core::MediaFileFingerprint::capture(&offline.join("source.mkv")),
                original,
                "the outage must preserve the admitted file object and change generation"
            );
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            runtime.poll_playback_work(None, state.preview_transport_intent());
            assert!(
                runtime
                    .frame_store
                    .borrow_mut()
                    .viewer_working_frame(&attempt.output_key)
                    .is_none(),
                "actual source failure required; decoded before wait={decoded_before}, now={}",
                runtime.metrics.decode_successes.get(),
            );
            if runtime.cpu_fallback_failure.borrow().is_some() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "actual source outage did not settle as failure"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            runtime.metrics.decode_failures.get() > failures_before,
            "the original media worker must actually fail, not return a cached picture"
        );
        assert!(
            runtime.frame_store.borrow().diagnostics().failure_entries > remembered_before,
            "the original result pump must retain its MediaDecode failure"
        );
        assert!(runtime.pending_processor_sources.borrow().is_empty());
        assert!(runtime.cpu_fallback_in_flight.borrow().is_none());
        assert!(!mondrian_effects::effect_extension_runtime_status(&kind.key()).unwrap().disabled);
        drop(evaluation);
        #[cfg(windows)]
        locked.unlock().unwrap();
        #[cfg(not(windows))]
        std::fs::rename(&offline, &online).unwrap();
        assert_eq!(
            mondrian_core::MediaFileFingerprint::capture(&source),
            original
        );
        // Recovery uses the public demand transition and original source/bank.
        // No cache clearing, failure injection or plugin reset is permitted here.
        let mut lifecycles = Lifecycles { phase: "source_recovery", ..Default::default() };
        verify(
            runtime,
            &mut state,
            clip,
            id,
            &sources,
            0.5,
            &mut lifecycles,
        );
        assert!(runtime.pending_processor_sources.borrow().is_empty());
        assert!(runtime.cpu_fallback_failure.borrow().is_none());
        assert!(runtime
            .frame_store
            .borrow_mut()
            .viewer_working_frame(&attempt.output_key)
            .is_none());
        assert!(!mondrian_effects::effect_extension_runtime_status(&kind.key()).unwrap().disabled);
        assert_eq!(
            serde_json::to_value(state.active_sequence().unwrap()).unwrap(),
            authored
        );
    });
    state.close_project().unwrap();
}
