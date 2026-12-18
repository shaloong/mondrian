//! Actual installed factory + invocation-borrowed service; no weak bootstrap.
use super::*;
use mondrian_core::{TimelineTime, TimelineTimeRange, WorkingColorSpace};
use mondrian_effects::*;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Mutex,
};

#[test]
#[ignore = "requires unmodified official Basic and compatible normal Product; actual NLE hidden endpoint processing"]
fn cross_dissolve_hidden_endpoints_keep_native_clip_processing_available() {
    const TEST: &str = "openfx_effect::input_owner_native_tests::cross_dissolve_hidden_endpoints_keep_native_clip_processing_available";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    use crate::app::preview_cpu_execution::composite_resolved_preview_working;
    use crate::app::preview_timeline_execution::{
        resolve_preview_timeline, PreviewTimelineResolution,
    };
    use mondrian_core::{AssetId, Color, ProjectColorEnvironment, Rational, Resolution};
    use mondrian_playback::PreviewResolutionScale;
    use mondrian_timeline::{clip::Clip, Sequence, VideoTransition};

    mondrian_core::ensure_mondrian_default_ocio_loaded().unwrap();
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_REFERENCE_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let identifier = "uk.co.thefoundry.BasicGainPlugin";
    inspection.unique_plugin(identifier).unwrap();
    let kind = register_selected_openfx_filter(&helper, &inspection, identifier).unwrap();
    let mut identity = identifier.as_bytes().to_vec();
    identity.push(0);
    identity.extend_from_slice(b"scale");
    let parameter =
        mondrian_core::ParameterId::new(stable_key("openfx.param.", &identity)).unwrap();
    let rate = Rational::new(16, 1);
    let at = |frame| TimelineTime::new(frame, rate.num).unwrap();
    let resolution = Resolution { width: 2, height: 2 };
    let mut sequence = Sequence::new("Native hidden endpoint context");
    sequence.settings.frame_rate = rate;
    sequence.settings.resolution = resolution;
    sequence.settings.preview.resolution_scale = 1.0;
    sequence.video_tracks.clear();
    let mut track = mondrian_timeline::Track::new_video("Cut");
    for start in [0, 8] {
        track
            .add_clip(
                Clip::new_solid_color(
                    AssetId::new(),
                    Color::from_rgba8(160, 80, 40, 255),
                    at(start),
                    at(8),
                )
                .unwrap(),
            )
            .unwrap();
    }
    let ids = [track.clips[0].id, track.clips[1].id];
    sequence.video_tracks.push(track);
    sequence.video_transitions.push(VideoTransition::cross_dissolve(
        ids[0],
        ids[1],
        TimelineTimeRange::new(at(6), at(4)).unwrap(),
    ));
    let plain = sequence.clone();
    for clip in &mut sequence.video_tracks[0].clips {
        let mut node = instantiate_effect_node(kind.clone()).unwrap();
        let address = node.properties.unique_address_for_parameter_id(&parameter).unwrap();
        let path = node.properties.property_by_address(&address).unwrap().1.descriptor.path.clone();
        node.properties
            .write_value(
                &path,
                TimelineTime::ZERO,
                mondrian_core::automation::PropertyValue::Double(0.5),
                mondrian_core::automation::InterpolationType::Linear,
            )
            .unwrap();
        clip.add_effect_node(node);
    }
    sequence.validate_author_identities().unwrap();
    let occurrence_ids: Vec<EffectProcessorOccurrenceId> = sequence.video_tracks[0]
        .clips
        .iter()
        .map(|clip| clip.effects[0].id.into())
        .collect();
    let render = |sequence: &Sequence,
                  frame,
                  scratch: &mut mondrian_renderer::TimelineCompositeScratch| {
        let color = sequence
            .settings
            .root_program_color_context(&ProjectColorEnvironment::default())
            .unwrap();
        let resolved = resolve_preview_timeline(
            sequence,
            &[],
            frame,
            resolution,
            PreviewResolutionScale::Full,
            color,
            &mut |_| panic!("procedural endpoint must not decode media"),
            &mut |_| panic!("no title source"),
        );
        let PreviewTimelineResolution::Ready(resolved) = resolved else {
            panic!("native Clip evaluation at Sequence frame {frame} must resolve: {resolved:?}");
        };
        let mut control = EffectProcessorControl::uncancelled();
        let composite = composite_resolved_preview_working(
            resolution.width,
            resolution.height,
            &resolved.plan.elements,
            &resolved.plan.color_context,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            scratch,
            &mut control,
        )
        .unwrap_or_else(|error| {
            panic!("native Clip processing at Sequence frame {frame}: {error:?}")
        });
        let working = composite.frame.rgba_f32();
        // Ordinary Over may retain associated storage; the dissolve kernel
        // explicitly materializes straight coverage. Compare the complete
        // image values in one lossless representation, retaining alpha.
        let value = EffectFloatFrame::from_pixels(
            EffectFrameExtent::new(working.width, working.height),
            EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                working.alpha,
            ),
            working.sampling,
            working.data.clone(),
        )
        .unwrap();
        let pixels =
            materialize_straight_coverage(value, EffectAlphaConsumer::StraightCoverageOperation)
                .unwrap_or_else(|error| panic!("frame {frame}, alpha {:?}: {error}", working.alpha))
                .into_parts()
                .3;
        (pixels, control.take_feedback().unwrap())
    };
    let policy = EffectExecutionSessionConfig {
        // Force actual native processing, while preserving the original bank's
        // two authored occurrences across frames and Seek.
        max_cache_entries: 0,
        max_cache_bytes: 0,
        max_processor_instances: occurrence_ids.len(),
        ..EffectExecutionSessionConfig::default()
    };
    let mut scratch = mondrian_renderer::TimelineCompositeScratch::default();
    scratch.reconfigure_effect_execution(policy);
    let (unprocessed, plain_feedback) = render(&plain, 4, &mut scratch);
    assert!(plain_feedback.is_empty());
    let (expected, first_feedback) = render(&sequence, 4, &mut scratch);
    assert_eq!(first_feedback.iter().count(), 1);
    assert!(expected.iter().flatten().all(|value| value.is_finite()));
    assert!(expected.iter().zip(&unprocessed).any(|(a, b)| (a[0] - b[0]).abs() > 1e-4));
    let check_pixels = |output: &[[f32; 4]], frame| {
        assert_eq!(output.len(), expected.len());
        for (actual, expected) in output.iter().flatten().zip(expected.iter().flatten()) {
            assert!(
                (actual - expected).abs() < 1e-6,
                "frame {frame}: {actual} != {expected}"
            );
        }
    };
    let observe = |feedback: &EffectProcessorFeedbackBatch,
                   owners: &mut std::collections::HashMap<_, _>| {
        let mut observed = std::collections::HashSet::new();
        for receipt in feedback.iter() {
            assert!(occurrence_ids.contains(&receipt.occurrence_id()));
            assert!(
                observed.insert(receipt.occurrence_id()),
                "duplicate endpoint execution"
            );
            assert_eq!(receipt.retention, EffectProcessorRetention::Retained);
            assert!(matches!(
                receipt.feedback.origin,
                EffectProcessorExecutionOrigin::SupervisedChild { .. }
            ));
            let actual = (
                receipt.feedback.owner,
                receipt.feedback.origin,
                receipt.feedback.snapshot.native_owner(),
                receipt.feedback.snapshot.invocation(),
            );
            if let Some(previous) = owners.insert(receipt.occurrence_id(), actual) {
                assert_eq!(
                    (actual.0, actual.1, actual.2),
                    (previous.0, previous.1, previous.2),
                    "unchanged author phase must retain its actual native owner"
                );
                assert!(
                    actual.3 > previous.3,
                    "pixel caches must not hide native calls"
                );
            }
        }
    };
    let mut owners = std::collections::HashMap::new();
    observe(&first_feedback, &mut owners);
    // Equal static endpoints preserve the verified native RGBA across forward,
    // repeated and backward requests through the same original execution bank.
    for frame in [11, 7, 8, 9, 9, 7, 4, 11] {
        let (output, feedback) = render(&sequence, frame, &mut scratch);
        check_pixels(&output, frame);
        assert_eq!(
            feedback.iter().count(),
            if (6..10).contains(&frame) { 2 } else { 1 }
        );
        observe(&feedback, &mut owners);
        assert_eq!(
            scratch.effect_execution_diagnostics().processor_instances,
            occurrence_ids.len()
        );
    }
    // An authored edit may legally replace configuration-bound owners. Within
    // each frozen phase, require reuse and increasing actual native invocations.
    for enabled in [false, true] {
        sequence.video_transitions[0].is_enabled = enabled;
        sequence.revision = sequence.revision.checked_next().unwrap();
        owners.clear();
        for frame in [7, 11, 8, 4, 9] {
            let (output, feedback) = render(&sequence, frame, &mut scratch);
            check_pixels(&output, frame);
            assert_eq!(
                feedback.iter().count(),
                if enabled && (6..10).contains(&frame) {
                    2
                } else {
                    1
                }
            );
            observe(&feedback, &mut owners);
            assert_eq!(
                scratch.effect_execution_diagnostics().processor_instances,
                occurrence_ids.len()
            );
        }
    }
    let retire = EffectExecutionSessionConfig {
        max_processor_instances: 0,
        max_processor_bytes: 0,
        ..policy
    };
    scratch.reconfigure_effect_execution(retire);
    let retired = scratch.effect_execution_diagnostics();
    assert_eq!(
        (retired.processor_instances, retired.processor_bytes),
        (0, 0)
    );
    scratch.reconfigure_effect_execution(policy);
    let (output, feedback) = render(&sequence, 7, &mut scratch);
    check_pixels(&output, 7);
    assert_eq!(feedback.iter().count(), occurrence_ids.len());
    for receipt in feedback.iter() {
        assert_ne!(receipt.feedback.owner, owners[&receipt.occurrence_id()].0);
    }
    scratch.reconfigure_effect_execution(retire);
    let retired = scratch.effect_execution_diagnostics();
    assert_eq!(
        (retired.processor_instances, retired.processor_bytes),
        (0, 0)
    );
}

#[derive(Debug, Default)]
struct Facts {
    producer_support: bool,
    geometry: bool,
    empty: bool,
    absent: bool,
    regions: bool,
    declared_roi: bool,
    wider_first_region: bool,
    expected_sampling: Option<mondrian_core::ImageSampling>,
    requires_full_images: bool,
    coverage: AtomicUsize,
    pass: AtomicUsize,
    created: AtomicUsize,
    dropped: AtomicUsize,
    dsp: AtomicUsize,
    requests: Mutex<Vec<TimelineTime>>,
    cancellation: mondrian_core::ExecutionCancellationToken,
}
#[derive(Debug)]
struct GainFactory(Arc<Facts>);
#[derive(Debug)]
struct Gain(Arc<Facts>);
impl Drop for Gain {
    fn drop(&mut self) {
        self.0.dropped.fetch_add(1, Ordering::SeqCst);
    }
}
impl EffectFloatProcessorFactory for GainFactory {
    fn alpha_contract(&self) -> EffectAlphaContract {
        EffectAlphaContract::IDENTITY
    }
    fn feedback_budget_bytes(&self) -> usize {
        0
    }
    fn storage(
        &self,
        _: EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<EffectFloatProcessorStorage> {
        EffectFloatProcessorStorage::new(128, 128)
    }
    fn prepare(
        &self,
        _: EffectFloatProcessorPreparation,
        c: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        c.check()?;
        self.0.created.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(Gain(self.0.clone())))
    }
}
impl EffectFloatProcessorInstance for Gain {
    fn process(
        &mut self,
        frame: &mut EffectFloatFrame,
        p: &serde_json::Value,
        _: i64,
        control: &mut EffectProcessorControl<'_>,
        _: &mut EffectProcessorResources<'_>,
    ) -> Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        control.check()?;
        for pixel in frame.pixels_mut() {
            for lane in &mut pixel[..3] {
                *lane *= p["gain"].as_f64().unwrap() as f32;
            }
        }
        self.0.dsp.fetch_add(1, Ordering::SeqCst);
        Ok(None)
    }
}
fn raw(w: u32, h: u32, seed: f32, sampling: mondrian_core::ImageSampling) -> EffectFloatFrame {
    EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(w, h),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightCoverage,
        ),
        sampling,
        (0..w * h)
            .map(|i| {
                let v = seed + i as f32 / 16.0;
                [v, -2.0 * v, 4.0 * v, 1.0]
            })
            .collect(),
    )
    .unwrap()
}
struct Source<'a> {
    program: &'a PreparedEffectProgram,
    facts: &'a Facts,
}
impl EffectProcessorInputService for Source<'_> {
    fn prepare_input(
        &mut self,
        stage: &CompiledEffectStageBinding,
        input: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        assert_eq!(stage.stage_index(), 1, "actual installed native node input");
        assert_eq!(Some(input.sampling), self.facts.expected_sampling);
        assert_eq!(input.frame_extent, EffectFrameExtent::new(3, 2));
        self.facts.requests.lock().unwrap().push(input.time);
        if self.facts.absent && input.time == TimelineTime::new(3, 16).unwrap() {
            assert_eq!(
                matches!(input.region, EffectProcessorInputRegion::FullFrame),
                self.facts.pass.load(Ordering::SeqCst) % 2 == 1,
                "one absent-source result per invocation, alternating query order",
            );
            return Ok(PreparedEffectProcessorInput::Absent {
                time: input.time,
                representation: None,
            });
        }
        let (w, h, native_origin, seed): (u32, u32, [i32; 2], f32) =
            if input.time == TimelineTime::new(-1, 16).unwrap() {
                (2, 3, [-2, 3], 1.0)
            } else if input.time == TimelineTime::new(3, 32).unwrap() {
                (4, 1, [4, -3], 2.0)
            } else if self.facts.empty && input.time == TimelineTime::new(3, 16).unwrap() {
                (0, 2, [7, -5], 3.0)
            } else {
                panic!("outside finite calibration source");
            };
        // The shared service returns a top-down raster-plane origin. The native
        // probe keeps its independent bottom-up bounds/pixel oracle unchanged.
        let origin = [
            native_origin[0],
            i32::try_from(
                i64::from(input.frame_extent.height()) - i64::from(native_origin[1]) - i64::from(h),
            )
            .unwrap(),
        ];
        let extent = EffectFrameExtent::new(w, h);
        let roi = input.region.pixel_roi(extent, origin)?;
        let support = if self.facts.producer_support {
            let continuous = if input.time < TimelineTime::ZERO {
                [-1.875, 3.125, -0.125, 5.875]
            } else {
                [4.125, -2.875, 7.875, -2.125]
            };
            EffectProcessorInputSupport::Producer(
                EffectImageSupport::new(
                    continuous,
                    [
                        i64::from(native_origin[0]),
                        i64::from(native_origin[1]),
                        i64::from(native_origin[0]) + i64::from(w),
                        i64::from(native_origin[1]) + i64::from(h),
                    ],
                    [0, i64::from(input.frame_extent.height())],
                )
                .unwrap(),
            )
        } else {
            EffectProcessorInputSupport::Raster
        };
        if self.facts.requires_full_images && !roi.is_empty() {
            assert_eq!(
                input.region,
                EffectProcessorInputRegion::FullFrame,
                "either native tile declaration must preserve full upstream pixel demand"
            );
        }
        if self.facts.empty && input.time == TimelineTime::new(3, 16).unwrap() {
            assert!(roi.is_empty());
            assert_eq!(
                matches!(input.region, EffectProcessorInputRegion::FullFrame),
                self.facts.pass.load(Ordering::SeqCst) % 2 == 1,
                "one empty-source service per invocation, alternating query order",
            );
        } else if self.facts.regions {
            let pass = self.facts.pass.load(Ordering::SeqCst);
            let service = (self.facts.requests.lock().unwrap().len() - 1) - (5 * pass + pass / 2);
            let expected = match service {
                0 | 1 => EffectProcessorInputRegion::PixelBounds { min: [0, 0], max: [0, 0] },
                2 => EffectProcessorInputRegion::PixelBounds {
                    min: [-2, -3],
                    max: [if self.facts.wider_first_region { 0 } else { -1 }, -1],
                },
                3 => EffectProcessorInputRegion::PixelBounds { min: [-1, -4], max: [0, -2] },
                4 => EffectProcessorInputRegion::PixelBounds { min: [5, 4], max: [7, 5] },
                5 if pass % 2 == 1 => {
                    if self.facts.declared_roi {
                        // A null native region now means the declared ROI.
                        // The probe overrides it with explicit complete bounds.
                        EffectProcessorInputRegion::PixelBounds { min: [-2, -4], max: [0, -1] }
                    } else {
                        EffectProcessorInputRegion::FullFrame
                    }
                }
                _ => unreachable!(),
            };
            assert_eq!(
                input.region, expected,
                "native region must reach the original source service"
            );
        } else if self.facts.geometry {
            let service = (self.facts.requests.lock().unwrap().len() - 1)
                % if self.facts.empty { 5 } else { 4 };
            assert_eq!(
                roi.is_empty(),
                service < 2,
                "RoD queries must not request pixels"
            );
        }
        let request = EffectTemporalExecutionRequest::new(
            19,
            EffectExecutionContinuity::Continuous,
            input.time,
            extent,
            input.sampling,
            roi,
            self.facts.cancellation.with_deadline(input.deadline),
        );
        let execution = self
            .program
            .input_for_stage(stage)
            .expect("borrow original program, no factory capture")
            .prepare_execution(&request, |_| Ok(0))?;
        assert_eq!(
            execution.graph().stage_bindings().len(),
            1,
            "only the actual upstream gain"
        );
        admit(execution.demands().coverage_bytes())?;
        self.facts
            .coverage
            .fetch_add(execution.demands().coverage_bytes(), Ordering::SeqCst);
        if roi.is_empty() {
            assert!(execution.demands().is_empty());
            let frames = PreparedTemporalFrameSet::prepare(
                EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([71; 32]),
                execution.demands().clone(),
                [],
            )
            .unwrap();
            return Ok(PreparedEffectProcessorInput::Temporal {
                execution,
                frames,
                origin,
                support,
            });
        }
        let r = execution.demands().requests()[0];
        let source_roi = r.input_roi().region();
        let seed = seed + self.facts.pass.load(Ordering::SeqCst) as f32;
        let pixels: Vec<_> = (source_roi.y()..source_roi.y() + source_roi.height())
            .flat_map(|y| {
                (source_roi.x()..source_roi.x() + source_roi.width()).map(move |x| {
                    let v = seed + (y * w + x) as f32 / 16.0;
                    [v, -2.0 * v, 4.0 * v, 1.0]
                })
            })
            .collect();
        let mut fingerprint = Sha256::new();
        fingerprint
            .update(b"owned-normal-factory-source/procedural-gradient/linear709/coverage/v3");
        fingerprint.update(input.time.numerator().to_le_bytes());
        fingerprint.update(input.time.denominator().to_le_bytes());
        // Complete procedural source identity, independent of requested coverage.
        fingerprint.update(w.to_le_bytes());
        fingerprint.update(h.to_le_bytes());
        fingerprint.update(input.sampling.sample_aspect_ratio().numerator().to_le_bytes());
        fingerprint.update(input.sampling.sample_aspect_ratio().denominator().to_le_bytes());
        for scale in input.sampling.render_scale() {
            fingerprint.update(scale.num.to_le_bytes());
            fingerprint.update(scale.den.to_le_bytes());
        }
        fingerprint.update(origin[0].to_le_bytes());
        fingerprint.update(origin[1].to_le_bytes());
        fingerprint.update(seed.to_bits().to_le_bytes());
        let frames = PreparedTemporalFrameSet::prepare(
            EffectTemporalSourceIdentity::from_complete_semantic_fingerprint(
                fingerprint.finalize().into(),
            ),
            execution.demands().clone(),
            [(
                r,
                EffectFrameTileF32::new(input.time, extent, input.sampling, source_roi, 0, pixels)
                    .unwrap(),
            )],
        )
        .unwrap();
        Ok(PreparedEffectProcessorInput::Temporal { execution, frames, origin, support })
    }
}

#[test]
#[ignore = "requires SourceDeliveryProbe/current compatible worker; normal factory finite source calibration"]
fn normal_openfx_factory_borrows_original_input_service_without_factory_program_cycle() {
    const TEST:&str="openfx_effect::input_owner_native_tests::normal_openfx_factory_borrows_original_input_service_without_factory_program_cycle";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    normal_factory(SourceScenario::Nominal);
}

#[test]
#[ignore = "requires SourceDeliveryProbe/current compatible worker; normal factory metadata/pixel separation"]
fn normal_openfx_source_rod_uses_original_graph_without_pixel_delivery() {
    const TEST: &str = "openfx_effect::input_owner_native_tests::normal_openfx_source_rod_uses_original_graph_without_pixel_delivery";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    normal_factory(SourceScenario::Geometry);
}

#[test]
#[ignore = "requires SourceDeliveryProbe/current compatible worker; empty-source absence and cache ownership"]
fn normal_openfx_empty_source_preserves_owner_for_metadata_and_pixel_first_queries() {
    const TEST: &str = "openfx_effect::input_owner_native_tests::normal_openfx_empty_source_preserves_owner_for_metadata_and_pixel_first_queries";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    normal_factory(SourceScenario::Empty);
}

#[test]
#[ignore = "requires SourceDeliveryProbe/current worker; explicit producer absence through the normal factory"]
fn normal_openfx_proven_absence_preserves_owner_without_preparing_an_empty_graph() {
    const TEST: &str = "openfx_effect::input_owner_native_tests::normal_openfx_proven_absence_preserves_owner_without_preparing_an_empty_graph";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    normal_factory(SourceScenario::Absent);
}

#[test]
#[ignore = "requires SourceDeliveryProbe/current compatible worker; regional payload and shared Source identity"]
fn normal_openfx_regions_transport_only_original_graph_coverage_with_stable_image_identity() {
    const TEST: &str = "openfx_effect::input_owner_native_tests::normal_openfx_regions_transport_only_original_graph_coverage_with_stable_image_identity";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    normal_factory(SourceScenario::Regions);
}

#[test]
#[ignore = "requires SourceDeliveryProbe/current normal worker; nonuniform scale and nonsquare pixels"]
fn normal_openfx_regions_preserve_nonuniform_sampling_and_pixel_aspect() {
    const TEST: &str = "openfx_effect::input_owner_native_tests::normal_openfx_regions_preserve_nonuniform_sampling_and_pixel_aspect";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    normal_factory(SourceScenario::ParRegions);
}

#[test]
#[ignore = "requires SourceDeliveryProbe/current normal worker; adjacent canonical boundary enclosure"]
fn normal_openfx_regions_preserve_adjacent_canonical_rounding() {
    const TEST: &str = "openfx_effect::input_owner_native_tests::normal_openfx_regions_preserve_adjacent_canonical_rounding";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    normal_factory(SourceScenario::AdjacentRegions);
}

#[test]
#[ignore = "requires SourceDeliveryProbe/current normal worker; independent effect tile opt-out"]
fn normal_openfx_nontiled_effect_keeps_full_source_bounds_for_explicit_region() {
    const TEST: &str = "openfx_effect::input_owner_native_tests::normal_openfx_nontiled_effect_keeps_full_source_bounds_for_explicit_region";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    normal_factory(SourceScenario::FullEffect);
}

#[test]
#[ignore = "requires SourceDeliveryProbe/current normal worker; independent Source Clip tile opt-out"]
fn normal_openfx_nontiled_clip_keeps_full_source_bounds_for_explicit_region() {
    const TEST: &str = "openfx_effect::input_owner_native_tests::normal_openfx_nontiled_clip_keeps_full_source_bounds_for_explicit_region";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    normal_factory(SourceScenario::FullClip);
}

#[test]
#[ignore = "requires SourceDeliveryProbe/current normal worker; declared ROI and null-bounds Source fetch"]
fn normal_openfx_declared_roi_drives_default_temporal_source_coverage() {
    const TEST: &str = "openfx_effect::input_owner_native_tests::normal_openfx_declared_roi_drives_default_temporal_source_coverage";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    normal_factory(SourceScenario::DeclaredRegions);
}

#[test]
#[ignore = "requires SourceDeliveryProbe/current normal worker; effect tile opt-out with declared ROI"]
fn normal_openfx_nontiled_effect_keeps_full_default_source_after_roi_declaration() {
    const TEST: &str = "openfx_effect::input_owner_native_tests::normal_openfx_nontiled_effect_keeps_full_default_source_after_roi_declaration";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    normal_factory(SourceScenario::DeclaredFullEffect);
}

#[test]
#[ignore = "requires SourceDeliveryProbe/current normal worker; Source Clip tile opt-out with declared ROI"]
fn normal_openfx_nontiled_clip_keeps_full_default_source_after_roi_declaration() {
    const TEST: &str = "openfx_effect::input_owner_native_tests::normal_openfx_nontiled_clip_keeps_full_default_source_after_roi_declaration";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    normal_factory(SourceScenario::DeclaredFullClip);
}

#[test]
#[ignore = "requires same-source normal Product/SourceDeliveryProbe; original Core input-service support propagation"]
fn normal_openfx_producer_support_survives_original_source_service_and_graph() {
    const TEST: &str = "openfx_effect::input_owner_native_tests::normal_openfx_producer_support_survives_original_source_service_and_graph";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    normal_factory(SourceScenario::ProducerSupport);
}

#[derive(Clone, Copy)]
enum SourceScenario {
    ProducerSupport,
    Nominal,
    Geometry,
    Empty,
    Absent,
    Regions,
    ParRegions,
    AdjacentRegions,
    FullEffect,
    FullClip,
    DeclaredRegions,
    DeclaredFullEffect,
    DeclaredFullClip,
}

fn normal_factory(scenario: SourceScenario) {
    let producer_support = matches!(scenario, SourceScenario::ProducerSupport);
    let geometry = !matches!(scenario, SourceScenario::Nominal);
    let absent = matches!(scenario, SourceScenario::Absent);
    let empty = matches!(scenario, SourceScenario::Empty | SourceScenario::Absent);
    let regions = matches!(
        scenario,
        SourceScenario::Regions
            | SourceScenario::ParRegions
            | SourceScenario::AdjacentRegions
            | SourceScenario::DeclaredRegions
    );
    let declared_roi = matches!(
        scenario,
        SourceScenario::DeclaredRegions
            | SourceScenario::DeclaredFullEffect
            | SourceScenario::DeclaredFullClip
    );
    let wider_first_region = matches!(scenario, SourceScenario::AdjacentRegions);
    let (sampling, project_extent, sampling_mode) = match scenario {
        SourceScenario::ParRegions => (
            mondrian_core::ImageSampling::new(
                mondrian_core::SampleAspectRatio::new(3, 2).unwrap(),
                [
                    mondrian_core::Rational::new(1, 2),
                    mondrian_core::Rational::new(2, 3),
                ],
            )
            .unwrap(),
            [6, 3],
            Some("par"),
        ),
        SourceScenario::AdjacentRegions => (
            mondrian_core::ImageSampling::new(
                mondrian_core::SampleAspectRatio::SQUARE,
                [
                    mondrian_core::Rational::new(3, 1),
                    mondrian_core::Rational::new(1, 1),
                ],
            )
            .unwrap(),
            [1, 2],
            Some("adjacent"),
        ),
        SourceScenario::ProducerSupport => (
            mondrian_core::ImageSampling::UNIT_SQUARE,
            [3, 2],
            Some("fractional"),
        ),
        _ => (mondrian_core::ImageSampling::UNIT_SQUARE, [3, 2], None),
    };
    let non_tiled = match scenario {
        SourceScenario::FullEffect | SourceScenario::DeclaredFullEffect => Some("effect"),
        SourceScenario::FullClip | SourceScenario::DeclaredFullClip => Some("clip"),
        _ => None,
    };
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_SOURCE_DELIVERY_BINARY").unwrap());
    let log = tempfile::NamedTempFile::new().unwrap();
    // This exact qualification has its own process; no concurrent test can
    // observe these environment values. The child exits after bank teardown.
    unsafe {
        std::env::set_var("MONDRIAN_OPENFX_SOURCE_DELIVERY_LOG", log.path());
        std::env::set_var("MONDRIAN_OPENFX_SOURCE_DELIVERY_THREADS", "1");
        if geometry {
            std::env::set_var("MONDRIAN_OPENFX_SOURCE_DELIVERY_GEOMETRY", "1");
        }
        if empty {
            std::env::set_var("MONDRIAN_OPENFX_SOURCE_DELIVERY_EMPTY", "1");
        }
        if absent {
            std::env::set_var("MONDRIAN_OPENFX_SOURCE_DELIVERY_ABSENT", "1");
        }
        if regions {
            std::env::set_var("MONDRIAN_OPENFX_SOURCE_DELIVERY_REGIONS", "1");
        }
        if let Some(mode) = sampling_mode {
            std::env::set_var("MONDRIAN_OPENFX_SOURCE_DELIVERY_SAMPLING", mode);
        }
        if declared_roi {
            std::env::set_var("MONDRIAN_OPENFX_SOURCE_DELIVERY_DECLARED_ROI", "1");
        }
        if let Some(declaration) = non_tiled {
            std::env::set_var("MONDRIAN_OPENFX_SOURCE_DELIVERY_NOTILED", declaration);
        }
    }
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let plugin = inspection
        .unique_plugin("org.mondrian.fixture.source-delivery")
        .unwrap()
        .clone();
    let native_type =
        register_selected_openfx_filter(&helper, &inspection, &plugin.identifier).unwrap();
    let facts = Arc::new(Facts {
        producer_support,
        geometry,
        empty,
        absent,
        regions,
        declared_roi,
        wider_first_region,
        expected_sampling: Some(sampling),
        requires_full_images: non_tiled.is_some(),
        ..Facts::default()
    });
    let gain_type = EffectType::External(format!(
        "test.normal-native-gain.{}",
        mondrian_core::EffectId::new()
    ));
    let definition = EffectDefinition::new(
        gain_type.key(),
        "Original upstream",
        Default::default(),
        EffectColorDomainContract::SCENE_LINEAR,
    )
    .with_execution_contract(EffectExecutionContract {
        execution_modes: EffectExecutionModes::CPU_F32,
        roi_propagation: if regions {
            EffectRoiPropagation::PixelLocal
        } else {
            EffectRoiPropagation::UnknownRequiresFullFrame
        },
        ..EffectExecutionContract::IDENTITY
    });
    let definition = if regions {
        definition.with_graph_builder(Arc::new(|_, _, graph| {
            graph.append_unary(EffectRenderOp::Crop {
                left: 0.0,
                top: 0.0,
                right: 0.0,
                bottom: 0.0,
            });
            Ok(())
        }))
    } else {
        definition.with_custom_float_processor_factory(Arc::new(|_,c| Ok(Some(serde_json::json!({"gain":if c.time<TimelineTime::ZERO {0.5} else if c.time>TimelineTime::ZERO {2.0} else {1.0}})))),
            None,EffectCachePolicy::Deterministic,Arc::new(GainFactory(facts.clone())))
    };
    register_effect_definition(definition).unwrap();
    let gain = EffectNode::new(gain_type);
    let native = EffectNode::new(native_type);
    let native_id = native.id;
    let context = EffectFrameContext::new(
        mondrian_core::Rational::new(24, 1),
        EffectProjectGeometry::new(
            project_extent[0],
            project_extent[1],
            sampling.sample_aspect_ratio(),
        )
        .unwrap(),
        // The probe's -1.5-frame demand must be inside the authored source
        // range. Keep the production out-of-range refusal intact.
        TimelineTimeRange::new(
            TimelineTime::new(-10, 24).unwrap(),
            TimelineTime::new(20, 24).unwrap(),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(context.available_frames().unwrap(), (-10, 9));
    let program = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        &[gain, native],
        &[],
        &[],
        &[],
        WorkingColorSpace::LinearRec709,
        context,
        &LutPreparationCache::uncached(),
    )
    .unwrap();
    let graph = program.evaluate(TimelineTime::new(1, 96).unwrap()).unwrap();
    // Size the actual production recipe; this is an ample finite calibration
    // grant, not a guessed minimum or a measurement of SDK heap/RSS.
    let recipe = OpenFxProcessorFactory {
        helper: helper.clone(),
        inspection: inspection.clone(),
        plugin,
        context: OpenFxContext::Filter,
        frame_order: OpenFxFrameOrder::Independent,
        instance_policy: crate::openfx_host::OpenFxInstancePolicy::MULTI_INSTANCE_FIXTURE,
        backend: OpenFxRenderBackend::Cpu,
        parameter_bytes_support: OpenFxBytesSupport::Disabled,
        current_source_only: false,
        input_layout: crate::openfx_host::OpenFxInputLayout::for_context(OpenFxContext::Filter)
            .unwrap(),
    };
    let storage = recipe
        .storage(EffectFloatProcessorSizing {
            occurrence_id: native_id.into(),
            parallelism: std::num::NonZeroUsize::MIN,
            width: 3,
            height: 2,
            alpha_formats: mondrian_core::ColorFrameAlphaFormats::only(
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
        })
        .unwrap();
    let retained = storage.retained_bytes() + if regions { 0 } else { 128 };
    let working = 4 * storage.active_peak_bytes()
        + 4 * recipe.feedback_budget_bytes()
        + 128 * 1024
        + EFFECT_PROCESSOR_FEEDBACK_SLOTS * std::mem::size_of::<EffectProcessorFeedbackReceipt>();
    let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: 2,
        max_processor_bytes: retained,
        ..EffectExecutionSessionConfig::uncached(working)
    });
    session.bind_generation(19);
    let mut identity = None;
    for pass in 0..4 {
        facts.pass.store(pass, Ordering::SeqCst);
        let current = raw(3, 2, 0.5 + pass as f32, sampling);
        let mut source = Source { program: &program, facts: &facts };
        let mut checkpoint =
            || facts.cancellation.is_canceled().then_some(EffectProcessorStopReason::Canceled);
        let mut control =
            EffectProcessorControl::new(&mut checkpoint).with_input_service(&mut source);
        let output = session
            .apply_compiled_rgba_f32(current.view(), &graph, 0, &mut control)
            .unwrap_or_else(|error| {
                panic!(
                    "normal factory failed: {error:?}; source requests={:?}; upstream DSP={}; actions={}",
                    facts.requests.lock().unwrap(),
                    facts.dsp.load(Ordering::SeqCst),
                    std::fs::read_to_string(log.path()).unwrap_or_default(),
                )
            });
        assert_eq!(output.sampling(), sampling);
        let past = raw(2, 3, 1.0 + pass as f32, sampling);
        let future = raw(4, 1, 2.0 + pass as f32, sampling);
        for (i, pixel) in output.pixels().iter().enumerate() {
            let mut expected = current.pixels()[i];
            for component in &mut expected[..3] {
                *component *= if regions { 1.0 } else { 2.0 };
            }
            for (input, index, factor, gain) in [
                (
                    &past,
                    if regions {
                        (if i % 2 == 0 { [2, 4] } else { [1, 3] })[(i / 2) % 2]
                    } else {
                        (i + 1) % 6
                    },
                    2.0,
                    0.5,
                ),
                (
                    &future,
                    if regions { [1, 2][i % 2] } else { (i + 2) % 4 },
                    3.0,
                    2.0,
                ),
            ] {
                for (lane, component) in expected.iter_mut().enumerate() {
                    *component += factor
                        * input.pixels()[index][lane]
                        * if lane < 3 && !regions { gain } else { 1.0 };
                }
            }
            assert_eq!(pixel.map(f32::to_bits), expected.map(f32::to_bits));
        }
        assert_eq!(
            output.alpha(),
            mondrian_core::ColorFrameAlpha::StraightFloat,
            "native alpha6 must remain Float"
        );
        let receipts = control.take_feedback().unwrap();
        let receipt = receipts.iter().next().unwrap();
        assert_eq!(receipts.iter().count(), 1);
        assert_eq!(receipt.occurrence_id(), native_id.into());
        let actual = (
            receipt.feedback.owner,
            receipt.feedback.snapshot.native_owner(),
        );
        assert_eq!(*identity.get_or_insert(actual), actual);
        assert_eq!(receipt.feedback.snapshot.invocation(), pass as u64 + 1);
        assert_eq!(
            session.diagnostics().processor_instances,
            if regions { 1 } else { 2 }
        );
        assert_eq!(session.diagnostics().processor_bytes, retained);
        assert_eq!(session.diagnostics().generation, Some(19));
        assert_eq!(session.diagnostics().cache_entries, 0);
        assert_eq!(
            facts.created.load(Ordering::SeqCst),
            if regions { 0 } else { 3 * (pass + 1) }
        );
        assert_eq!(
            facts.dropped.load(Ordering::SeqCst),
            if regions { 0 } else { 3 * (pass + 1) - 1 }
        );
    }
    assert_eq!(
        facts.dsp.load(Ordering::SeqCst),
        if regions { 0 } else { 12 }
    );
    assert_eq!(
        facts.coverage.load(Ordering::SeqCst),
        if regions {
            4 * (if wider_first_region { 8 } else { 6 }) + 2 * 6
        } else {
            4 * 10
        } * std::mem::size_of::<[f32; 4]>()
    );
    let expected = if regions {
        vec![
            TimelineTime::new(-1, 16).unwrap(),
            TimelineTime::new(3, 32).unwrap(),
            TimelineTime::new(-1, 16).unwrap(),
            TimelineTime::new(-1, 16).unwrap(),
            TimelineTime::new(3, 32).unwrap(),
        ]
    } else if empty {
        vec![
            TimelineTime::new(-1, 16).unwrap(),
            TimelineTime::new(3, 32).unwrap(),
            TimelineTime::new(3, 16).unwrap(),
            TimelineTime::new(-1, 16).unwrap(),
            TimelineTime::new(3, 32).unwrap(),
        ]
    } else {
        [
            TimelineTime::new(-1, 16).unwrap(),
            TimelineTime::new(3, 32).unwrap(),
        ]
        .repeat(if geometry { 2 } else { 1 })
    };
    let all_expected = if regions {
        (0..4)
            .flat_map(|pass| {
                expected
                    .iter()
                    .copied()
                    .chain((pass % 2 == 1).then_some(TimelineTime::new(-1, 16).unwrap()))
            })
            .collect::<Vec<_>>()
    } else {
        expected.repeat(4)
    };
    assert_eq!(*facts.requests.lock().unwrap(), all_expected);
    drop(session);
    assert_eq!(
        facts.dropped.load(Ordering::SeqCst),
        if regions { 0 } else { 12 }
    );
    let actions = std::fs::read_to_string(log.path()).unwrap();
    assert_eq!(
        actions.lines().filter(|l| *l == "OfxImageEffectActionRender").count(),
        4
    );
    assert_eq!(
        actions
            .lines()
            .filter(|l| *l
                == if regions {
                    "regional-sources-held"
                } else {
                    "sources-held"
                })
            .count(),
        4
    );
    assert_eq!(
        actions.lines().filter(|l| *l == "source-rods-known").count(),
        if geometry { 4 } else { 0 }
    );
    assert_eq!(
        actions.lines().filter(|l| *l == "empty-source-absent").count(),
        if empty { 4 } else { 0 }
    );
    assert_eq!(
        actions.lines().filter(|l| *l == "full-after-regions-held").count(),
        if regions { 2 } else { 0 }
    );
    assert_eq!(
        actions.lines().filter(|l| *l == "non-tiled-first-full").count(),
        if non_tiled.is_some() { 4 } else { 0 }
    );
    assert_eq!(
        actions.lines().filter(|l| *l == "declared-source-roi").count(),
        if declared_roi && non_tiled != Some("effect") {
            4
        } else {
            0
        }
    );
    println!("Normal installed OpenFX factory PASS: borrowed original service, four same-owner renders, {} exact source services, {} upstream configuration retirements, complete RGBA including Float alpha6; no factory/program bootstrap", all_expected.len(), facts.dropped.load(Ordering::SeqCst));
}
