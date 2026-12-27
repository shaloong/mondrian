use super::*;
use mondrian_core::effect_data::{EffectNode, EffectType};
use mondrian_core::{
    ExecutionCancellationToken, Keyframe, PropertyValue, TimelineTime, WorkingColorSpace,
};
use mondrian_effects::*;
use sha2::{Digest, Sha256};

#[test]
fn resolved_source_keeps_the_admitted_graph_allocation_and_representation() {
    let extent = EffectFrameExtent::new(2, 1);
    let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        mondrian_core::ColorFrameAlpha::PremultipliedFloat,
    );
    let pixels = vec![[3., -0.25, 2., 0.], [4., 1., 0., 1.5]];
    let tile = EffectFrameTileF32::new_with_format(
        mondrian_core::TimelineTime::new(-3, 2).unwrap(),
        extent,
        sampling,
        extent.full_frame_roi(),
        0,
        format,
        pixels.clone(),
    )
    .unwrap();
    let allocation = tile.pixels().as_ptr();
    let rod = InputBounds::from_extent(-2, 3, extent).unwrap();
    let canonical_rod = rod.canonical_region(sampling).unwrap();
    assert!(matches!(
        ResolvedInput::from_graph_tile(tile.clone(), [-2, 3], rod, canonical_rod),
        Err(OpenFxHostError::InputFailed(_))
    ));
    let resolved = ResolvedInput::from_graph_tile(tile, [-2, 3], rod, canonical_rod).unwrap();
    assert_eq!(resolved.frame().pixels().as_ptr(), allocation);
    assert_eq!(resolved.frame().pixels(), pixels);
    assert_eq!(resolved.frame().format(), format);
    assert_eq!(resolved.frame().sampling(), sampling);

    let mut unadmitted = EffectFloatFrame::from_pixels(extent, format, sampling, pixels).unwrap();
    unadmitted.pixels_mut()[0][1] = f32::NAN;
    assert!(matches!(
        ResolvedInput::from_frame(unadmitted, [-2, 3], rod, canonical_rod),
        Err(OpenFxHostError::InputFailed(_))
    ));
}

#[test]
fn empty_source_reserved_storage_uses_original_grant_and_refuses_without_hiding_capacity() {
    let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        mondrian_core::ColorFrameAlpha::StraightCoverage,
    );
    let frame = EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(0, 2),
        format,
        sampling,
        Vec::with_capacity(7),
    )
    .unwrap();
    let value = ResolvedInput::from_frame(
        frame,
        [7, -5],
        InputBounds { x1: 7, y1: -5, x2: 7, y2: -3 },
        [7., -5., 7., -3.],
    )
    .unwrap();
    let timing = OpenFxRenderTiming {
        frame: 0.25,
        frame_rate: 24.0,
        first_frame: -10.0,
        last_frame: 9.0,
    };
    let request = InputRequest {
        clip: InputClip::Source,
        negotiated: None,
        region: None,
        time: 4.5,
        held_native_bytes: value.frame.retained_bytes(),
        deadline: Instant::now() + Duration::from_secs(10),
    };
    let required = request.held_native_bytes + value.frame.retained_bytes();
    assert!(required > request.held_native_bytes);
    for granted in [true, false] {
        let mut grants = Vec::new();
        let mut observe =
            |_: OpenFxRenderObservation<'_>| Ok(EffectProcessorQuestionState::Unavailable);
        let mut memory = |bytes| {
            grants.push(bytes);
            Ok(granted)
        };
        let result = admit_absent_input(
            &value,
            request,
            &timing,
            sampling,
            format,
            &mut ClosureOwner { observe: &mut observe, memory: &mut memory },
        );
        assert_eq!(grants, [required]);
        if granted {
            let geometry = result.unwrap();
            assert_eq!(
                (geometry.x, geometry.y, geometry.width, geometry.height),
                (7, -5, 0, 2)
            );
        } else {
            assert!(matches!(result, Err(OpenFxHostError::HostResourceRefused(
                EffectProcessorHostResourceRefusal::InputDelivery { required_bytes }
            )) if required_bytes == required));
        }
    }
    let mut observe =
        |_: OpenFxRenderObservation<'_>| Ok(EffectProcessorQuestionState::Unavailable);
    let mut no_grant = |_| panic!("overflow must refuse before memory acquisition");
    assert!(admit_absent_input(
        &value,
        InputRequest { held_native_bytes: usize::MAX, ..request },
        &timing,
        sampling,
        format,
        &mut ClosureOwner { observe: &mut observe, memory: &mut no_grant }
    )
    .is_err());
    assert!(value.frame.pixels().is_empty());
}

#[test]
fn source_geometry_keeps_exact_time_sampling_and_checked_native_bounds() {
    let timing = OpenFxRenderTiming {
        frame: 0.25,
        frame_rate: 24.0,
        first_frame: -10.0,
        last_frame: 9.0,
    };
    let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
    let value = InputGeometry {
        time: -1.5,
        x: -2,
        y: 3,
        width: 2,
        height: 3,
        pixel_aspect_ratio: 1.0,
        canonical_rod: [-2., 3., 0., 6.],
    };
    assert!(value
        .validate_for_clip(value.time, &timing, sampling, InputClip::Source)
        .is_ok());
    assert!(value
        .validate_absence(value.time, &timing, sampling, InputClip::Source)
        .is_err());
    for empty in [
        InputGeometry {
            width: 0,
            canonical_rod: [-2., 3., -2., 6.],
            ..value
        },
        InputGeometry {
            height: 0,
            canonical_rod: [-2., 3., 0., 3.],
            ..value
        },
    ] {
        assert!(empty.validate_absence(value.time, &timing, sampling, InputClip::Source).is_ok());
    }
    // An empty domain is valid metadata; it does not claim a pixel image exists.
    assert!(InputGeometry {
        width: 0,
        canonical_rod: [-2., 3., -2., 6.],
        ..value
    }
    .validate_for_clip(value.time, &timing, sampling, InputClip::Source)
    .is_ok());
    for invalid in [
        InputGeometry { time: f64::NAN, ..value },
        InputGeometry { time: timing.frame, ..value },
        InputGeometry { time: timing.first_frame - 1.0, ..value },
        InputGeometry { width: -1, ..value },
        InputGeometry { height: 8193, ..value },
        InputGeometry { x: i32::MAX, ..value },
        InputGeometry { y: i32::MAX, ..value },
        InputGeometry { pixel_aspect_ratio: 2.0, ..value },
    ] {
        assert!(
            invalid
                .validate_for_clip(value.time, &timing, sampling, InputClip::Source)
                .is_err(),
            "{invalid:?}"
        );
    }
    assert!(value.validate_for_clip(2.25, &timing, sampling, InputClip::Source).is_err());
}

#[test]
fn nominal_frame_period_and_actual_request_identity_are_distinct() {
    let timing = OpenFxRenderTiming {
        frame: 0.25,
        frame_rate: 16.,
        first_frame: -1.,
        last_frame: 1.,
    };
    let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
    let window = mondrian_core::TimelineTimeRange::new(
        mondrian_core::TimelineTime::new(-1, 16).unwrap(),
        mondrian_core::TimelineTime::new(3, 16).unwrap(),
    )
    .unwrap();
    for quarter in -5..=9 {
        let exact = mondrian_core::TimelineTime::new(quarter, 4 * 16).unwrap();
        let time = quarter as f64 / 4.;
        let in_range = window.contains(exact).unwrap();
        assert_eq!(
            admits_native_frame_sample(timing.first_frame, timing.last_frame, time),
            in_range,
            "output duration keeps the exact half-open grid rule"
        );
        let geometry = InputGeometry {
            time,
            x: -2,
            y: 3,
            width: 2,
            height: 3,
            pixel_aspect_ratio: 1.,
            canonical_rod: [-2., 3., 0., 6.],
        };
        for clip in [
            InputClip::Source,
            InputClip::Named { slot: 0 },
            InputClip::Named { slot: 1 },
        ] {
            assert!(
                clip.admits_request_time(&timing, time),
                "{clip:?} at {time}"
            );
            geometry.validate_for_clip(time, &timing, sampling, clip).unwrap();
        }
    }
}

#[test]
fn original_named_facts_can_be_outside_nominal_metadata_without_implying_absence() {
    let timing = OpenFxRenderTiming {
        frame: 1.25,
        frame_rate: 16.,
        first_frame: -16.,
        last_frame: -1.,
    };
    let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
    let empty = InputGeometry {
        time: timing.frame,
        x: -2,
        y: 3,
        width: 0,
        height: 3,
        pixel_aspect_ratio: 1.,
        canonical_rod: [-2., 3., -2., 6.],
    };
    for clip in [InputClip::Named { slot: 0 }, InputClip::Named { slot: 1 }] {
        assert!(empty.validate_absence(timing.frame, &timing, sampling, clip).is_ok());
        assert!(
            clip.admits_request_time(&timing, timing.frame),
            "actual producer admission, not nominal range, resolves the request"
        );
        assert!(InputGeometry {
            width: 2,
            canonical_rod: [-2., 3., 0., 6.],
            ..empty
        }
        .validate_for_clip(timing.frame, &timing, sampling, clip)
        .is_ok());
        assert!(
            InputGeometry {
                width: 2,
                canonical_rod: [-2., 3., 0., 6.],
                ..empty
            }
            .validate_absence(timing.frame, &timing, sampling, clip)
            .is_err(),
            "absence cannot discard a real nonempty domain"
        );
        assert!(
            InputGeometry { time: timing.frame + 1., ..empty }
                .validate_absence(timing.frame + 1., &timing, sampling, clip)
                .is_ok(),
            "the original producer can also prove historical absence"
        );
        for (first_frame, last_frame) in [
            (f64::NEG_INFINITY, f64::INFINITY),
            (f64::NEG_INFINITY, -1.),
            (-16., f64::INFINITY),
        ] {
            assert!(
                empty
                    .validate_absence(
                        timing.frame,
                        &OpenFxRenderTiming { first_frame, last_frame, ..timing.clone() },
                        sampling,
                        clip,
                    )
                    .is_ok(),
                "unbounded nominal metadata does not fabricate current pixels"
            );
        }
        for (first_frame, last_frame) in [
            (f64::NAN, -1.),
            (f64::INFINITY, f64::INFINITY),
            (f64::NEG_INFINITY, f64::NEG_INFINITY),
            (2., -1.),
        ] {
            assert!(empty
                .validate_absence(
                    timing.frame,
                    &OpenFxRenderTiming { first_frame, last_frame, ..timing.clone() },
                    sampling,
                    clip
                )
                .is_err());
        }
    }
    // Lookup may address current Source. Its initial port facts, rather than a
    // blanket time exclusion, prevent a late reply from fabricating absence.
    empty
        .validate_absence(timing.frame, &timing, sampling, InputClip::Source)
        .unwrap();
    empty.validate_against_current(empty).unwrap();
    let nonempty = InputGeometry {
        width: 2,
        canonical_rod: [-2., 3., 0., 6.],
        ..empty
    };
    assert!(empty.validate_against_current(nonempty).is_err());
    assert!(nonempty.validate_against_current(empty).is_err());
    InputGeometry { time: timing.frame + 1., ..nonempty }
        .validate_against_current(empty)
        .unwrap();
}

#[test]
fn source_metadata_wire_cannot_hide_backing_or_omit_request_purpose() {
    let value = serde_json::json!({"kind":"geometry", "value":{
        "time":-1.5,"x":-2,"y":3,"width":2,"height":3,"pixel_aspect_ratio":1.0,"canonical_rod":[-2.,3.,0.,6.]}});
    assert!(matches!(
        serde_json::from_value::<InputValue>(value.clone()),
        Ok(InputValue::Geometry(_))
    ));
    let mut absent = value.clone();
    absent["kind"] = serde_json::json!("absent");
    let absent: InputValue = serde_json::from_value(absent).unwrap();
    assert_eq!(absent.purpose(), InputPurpose::Pixels);
    let mut with_file = value;
    with_file["value"]["path"] = serde_json::json!("unexpected-pixels");
    assert!(serde_json::from_value::<InputValue>(with_file).is_err());
    assert!(
        serde_json::from_value::<InputIdentity>(serde_json::json!({"service":1,"time":-1.5}))
            .is_err()
    );
}

#[test]
fn continuous_support_is_distinct_from_its_pixel_enclosure() {
    use mondrian_core::{ImageSampling, Rational, SampleAspectRatio};
    let timing = OpenFxRenderTiming {
        frame: 0.25,
        frame_rate: 24.,
        first_frame: -10.,
        last_frame: 9.,
    };
    for (sampling, support) in [
        (ImageSampling::UNIT_SQUARE, [-1.875, 3.125, -0.125, 5.875]),
        (
            ImageSampling::new(
                SampleAspectRatio::new(3, 2).unwrap(),
                [Rational::new(1, 2), Rational::new(2, 3)],
            )
            .unwrap(),
            [-5.75, 4.625, -0.125, 8.875],
        ),
    ] {
        let raster =
            InputGeometry::from_raster(-1.5, -2, 3, EffectFrameExtent::new(2, 3), sampling)
                .unwrap();
        let value = InputGeometry { canonical_rod: support, ..raster };
        assert_ne!(
            value, raster,
            "a rounded enclosure cannot replace continuous support"
        );
        value
            .validate_for_clip(value.time, &timing, sampling, InputClip::Source)
            .unwrap();
        assert_eq!(
            value.native().canonical_rod.map(f64::to_bits),
            support.map(f64::to_bits)
        );
        let wire = serde_json::to_value(value).unwrap();
        assert_eq!(
            serde_json::from_value::<InputGeometry>(wire.clone()).unwrap(),
            value
        );
        let mut missing = wire;
        missing.as_object_mut().unwrap().remove("canonical_rod");
        assert!(serde_json::from_value::<InputGeometry>(missing).is_err());
        for canonical_rod in [
            [f64::NAN, 3., 0., 6.],
            [0., 6., -2., 3.],
            [support[0], support[1], support[0], support[3]],
            [support[0] - 100., support[1], support[2], support[3]],
        ] {
            assert!(InputGeometry { canonical_rod, ..value }
                .validate_for_clip(value.time, &timing, sampling, InputClip::Source)
                .is_err());
        }
        let empty = InputGeometry {
            width: 0,
            canonical_rod: [0.5, 0.5, 0.5, 1.5],
            ..value
        };
        empty
            .validate_absence(empty.time, &timing, sampling, InputClip::Source)
            .unwrap();
        assert_eq!(empty.native().canonical_rod, [0.5, 0.5, 0.5, 1.5]);
    }
}

fn signal(w: u32, h: u32, seed: f32) -> EffectFloatFrame {
    EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(w, h),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightFloat,
        ),
        mondrian_core::ImageSampling::UNIT_SQUARE,
        (0..w * h)
            .map(|i| {
                let v = seed + i as f32 / 16.0;
                [v, -2.0 * v, 4.0 * v, 1.0]
            })
            .collect(),
    )
    .unwrap()
}

#[derive(Clone, Copy)]
enum Failure {
    None,
    GraphBudget,
    Dependency,
    Cancel,
    CopyBudget,
}

struct GraphOwner {
    thread: thread::ThreadId,
    cancellation: ExecutionCancellationToken,
    graph: EffectExecutionSession,
    input: PreparedEffectInput,
    generation: u64,
    seed: f32,
    requests: Vec<(f64, usize)>,
    grants: Vec<usize>,
    failure: Failure,
    copy_ready: bool,
    expected_native: [[f32; 4]; 6],
}

impl GraphOwner {
    fn new(pass: u64, failure: Failure) -> Self {
        let mut effect = EffectNode::with_defaults(EffectType::BasicCorrection);
        let parameter = EffectType::BasicCorrection.parameter_id("master_exposure").unwrap();
        let path = effect
            .properties
            .iter()
            .find(|(_, p)| p.descriptor.parameter_id() == &parameter)
            .unwrap()
            .1
            .descriptor
            .path
            .clone();
        for (time, stops) in [
            (TimelineTime::new(-1, 12).unwrap(), -1.0),
            (TimelineTime::new(-1, 16).unwrap(), -1.0),
            (TimelineTime::new(1, 96).unwrap(), 0.0),
            (TimelineTime::new(7, 96).unwrap(), 1.0),
            (TimelineTime::new(3, 32).unwrap(), 1.0),
        ] {
            effect
                .properties
                .set_keyframe(&path, Keyframe::linear(time, PropertyValue::Float(stops)))
                .unwrap();
        }
        // Use the existing executor's actual finite temporal contract, not a
        // single-frame graph disguised as temporal execution. Its upstream
        // animated correction is evaluated at both exact source instants.
        let temporal_type = EffectType::External(format!(
            "fixture.source-input.{}",
            mondrian_core::EffectId::new()
        ));
        let offset = TimelineTime::new(1, 48).unwrap();
        register_effect_definition(
            EffectDefinition::new(
                temporal_type.key(),
                "Finite upstream graph calibration",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32,
                determinism: EffectDeterminism::Deterministic,
                state_model: EffectStateModel::Stateless,
                temporal_input: EffectTemporalInputExtent {
                    past: EffectTemporalSpan::Finite(offset),
                    future: EffectTemporalSpan::None,
                },
                roi_propagation: EffectRoiPropagation::PixelLocal,
                resource_lifetime: EffectResourceLifetime::Frame,
                topology: EffectGraphTopology::LinearChain,
            })
            .with_graph_builder(std::sync::Arc::new(move |_, _, graph| {
                graph.append_unary(EffectRenderOp::TemporalFrameBlend {
                    sample_offset: TimelineTime::ZERO.checked_sub(offset).unwrap(),
                    mix: 0.25,
                });
                Ok(())
            })),
        )
        .unwrap();
        let waiting_type = EffectType::External(format!(
            "fixture.waiting-input.{}",
            mondrian_core::EffectId::new()
        ));
        register_effect_definition(
            EffectDefinition::new(
                waiting_type.key(),
                "Waiting/downstream boundary",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32,
                determinism: EffectDeterminism::Deterministic,
                state_model: EffectStateModel::Stateless,
                temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
                roi_propagation: EffectRoiPropagation::PixelLocal,
                resource_lifetime: EffectResourceLifetime::Frame,
                topology: EffectGraphTopology::LinearChain,
            })
            .with_graph_builder(std::sync::Arc::new(|_, context, graph| {
                if context.time != TimelineTime::ZERO {
                    return Err(EffectGraphBuildError::InvalidGraph);
                }
                graph.append_unary(EffectRenderOp::Vignette { intensity: 0.25, feather: 0.75 });
                Ok(())
            })),
        )
        .unwrap();
        let program = PreparedEffectProgram::prepare(
            &[
                effect,
                EffectNode::new(temporal_type),
                EffectNode::new(waiting_type.clone()),
                EffectNode::new(waiting_type),
            ],
            &[],
            WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        let graph = program.evaluate(TimelineTime::ZERO).unwrap();
        let input = program.input_for_stage(&graph.stage_bindings()[2]).unwrap();
        Self {
            thread: thread::current().id(),
            cancellation: ExecutionCancellationToken::new(),
            graph: EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(64 * 1024)),
            input,
            generation: pass + 1,
            seed: 1.0 + pass as f32,
            requests: Vec::new(),
            grants: Vec::new(),
            failure,
            copy_ready: false,
            expected_native: signal(3, 2, 0.5).pixels().try_into().unwrap(),
        }
    }
}

impl RenderOwner for GraphOwner {
    fn observe(
        &mut self,
        _: OpenFxRenderObservation<'_>,
    ) -> Result<EffectProcessorQuestionState, OpenFxHostError> {
        assert_eq!(
            self.thread,
            thread::current().id(),
            "only the original graph owner may execute callbacks"
        );
        if self.cancellation.is_canceled() {
            Err(OpenFxHostError::Canceled)
        } else {
            Ok(EffectProcessorQuestionState::Unavailable)
        }
    }
    fn acquire_memory(&mut self, bytes: usize) -> Result<bool, OpenFxHostError> {
        self.observe(OpenFxRenderObservation::Checkpoint)?;
        self.grants.push(bytes);
        Ok(bytes <= storage_bytes_for_inputs(1, 256) + 320 + 128 * 1024
            && !(matches!(self.failure, Failure::CopyBudget) && self.copy_ready))
    }
    fn resolves_input(&self) -> bool {
        true
    }
    fn resolve_input(&mut self, request: InputRequest) -> Result<ResolvedInput, OpenFxHostError> {
        self.observe(OpenFxRenderObservation::Checkpoint)?;
        self.requests.push((request.time, request.held_native_bytes));
        if matches!(self.failure, Failure::Cancel) {
            self.cancellation.cancel();
            return Err(delivery_error(
                "dependency stop must defer to the owning generation",
            ));
        }
        if matches!(self.failure, Failure::Dependency) {
            return Err(OpenFxHostError::InputFailed(Box::new(
                EffectExecutionError::InputUnavailable {
                    reason: "original upstream dependency failed".into(),
                },
            )));
        }
        // Exact mapping for this finite 24fps fixture; no nearest-frame rounding.
        let (time, w, h, x, y, seed) = match request.time {
            -1.5 => (TimelineTime::new(-1, 16).unwrap(), 2, 3, -2, 3, self.seed),
            2.25 => (
                TimelineTime::new(3, 32).unwrap(),
                4,
                1,
                4,
                -3,
                self.seed + 1.0,
            ),
            other => panic!("unrequested source time {other}"),
        };
        assert!(request.held_native_bytes >= storage_bytes_for_inputs(1, 256) + 320);
        let graph_budget = if matches!(self.failure, Failure::GraphBudget) {
            0
        } else {
            64 * 1024
        };
        // The one owner admits held native backing + upstream working storage,
        // before creating pixels. No allocation authority runs in the child.
        assert!(self.acquire_memory(request.held_native_bytes + 64 * 1024)?);
        self.graph.reconfigure(EffectExecutionSessionConfig::uncached(graph_budget));
        let extent = EffectFrameExtent::new(w, h);
        let temporal = EffectTemporalExecutionRequest::new(
            self.generation,
            EffectExecutionContinuity::Discontinuous,
            time,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            extent.full_frame_roi(),
            self.cancellation.with_deadline(request.deadline),
        );
        let prepared = self.input.prepare_execution(&temporal, |_| Ok(0)).map_err(graph_error)?;
        let batch = prepared.demands().clone();
        assert_eq!(batch.requests().len(), 2);
        let previous = time.checked_sub(TimelineTime::new(1, 48).unwrap()).unwrap();
        let raw = signal(w, h, seed);
        let mut fingerprint = Sha256::new();
        fingerprint.update(b"source-input-fixture/unit-square/linear-rec709/coverage/v1");
        fingerprint.update(w.to_le_bytes());
        fingerprint.update(h.to_le_bytes());
        fingerprint.update(seed.to_le_bytes());
        fingerprint.update(request.time.to_le_bytes());
        // This finite source mapping is closed: current signal(seed), previous
        // signal(seed - 0.5), identical geometry/coverage and explicit seed0.
        let resolved = batch
            .requests()
            .iter()
            .copied()
            .map(|source_request| {
                let pixels = if source_request.time() == time {
                    raw.pixels().to_vec()
                } else {
                    assert_eq!(source_request.time(), previous);
                    signal(w, h, seed - 0.5).pixels().to_vec()
                };
                fingerprint.update(bytemuck::cast_slice::<_, u8>(&pixels));
                let tile = EffectFrameTileF32::new(
                    source_request.time(),
                    extent,
                    raw.sampling(),
                    extent.full_frame_roi(),
                    0,
                    pixels,
                )
                .unwrap();
                (source_request, tile)
            })
            .collect::<Vec<_>>();
        let identity = EffectTemporalSourceIdentity::from_complete_semantic_fingerprint(
            fingerprint.finalize().into(),
        );
        let mut provider = PreparedTemporalFrameSet::prepare(identity, batch, resolved).unwrap();
        let output = self
            .graph
            .execute_prepared_temporal_f32(&prepared, &mut provider)
            .map_err(graph_error)?;
        assert!(output.peak_working_bytes() <= graph_budget);
        let pointer = output.tile().pixels().as_ptr();
        drop(provider);
        let pixels = output
            .into_tile()
            .try_into_pixels()
            .expect("uncached output must transfer without a hidden copy");
        assert_eq!(pointer, pixels.as_ptr());
        // Preserve exact graph values for a separate bitwise IPC/native oracle.
        for (i, expected) in self.expected_native.iter_mut().enumerate() {
            let (index, factor) = if request.time == -1.5 {
                ((i + 1) % 6, 2.0)
            } else {
                ((i + 2) % 4, 3.0)
            };
            for lane in 0..4 {
                expected[lane] += factor * pixels[index][lane];
            }
        }
        self.copy_ready = true;
        let rod = InputBounds::from_extent(x, y, extent)?;
        let canonical_rod = rod.canonical_region(raw.sampling())?;
        let frame = EffectFloatFrame::from_pixels(extent, raw.format(), raw.sampling(), pixels)?;
        ResolvedInput::from_frame(frame, [x, y], rod, canonical_rod)
    }
}

#[test]
fn bounded_graph_owner_evaluates_exact_animated_temporal_inputs() {
    let mut owner = GraphOwner::new(0, Failure::None);
    for (time, width, height, seed, scale) in [(-1.5, 2, 3, 0.875, 0.5), (2.25, 4, 1, 1.875, 2.0)] {
        let output = owner
            .resolve_input(InputRequest {
                clip: InputClip::Source,
                negotiated: None,
                region: None,
                time,
                held_native_bytes: storage_bytes_for_inputs(1, 256) + 320,
                deadline: Instant::now() + Duration::from_secs(3),
            })
            .unwrap();
        let raw = signal(width, height, seed);
        for (actual, raw) in output.frame.pixels().iter().zip(raw.pixels()) {
            let expected = [raw[0] * scale, raw[1] * scale, raw[2] * scale, 1.0];
            // Primary correction evaluates pivot/luma/saturation in Float32
            // (~12 operations/sample); the algebraic reference omits those
            // intermediate roundings. This bound applies only to DSP math.
            // Native transport/publication below still compares exact bits.
            for lane in 0..4 {
                let bound = 32.0 * f32::EPSILON * expected[lane].abs().max(1.0);
                assert!(
                    (actual[lane] - expected[lane]).abs() <= bound,
                    "time {time}, lane {lane}: {} != {} within {bound}",
                    actual[lane],
                    expected[lane]
                );
            }
        }
    }
}

#[test]
fn input_work_expiry_preserves_parent_stop_and_typed_dependency_provenance() {
    let mut owner = GraphOwner::new(0, Failure::None);
    assert!(matches!(check_input_owner(&mut owner, Instant::now()),
        Err(OpenFxHostError::InputFailed(error)) if matches!(*error,
            EffectExecutionError::CustomProcessorStopped { reason: EffectProcessorStopReason::DeadlineExpired })));
    owner.cancellation.cancel();
    assert!(matches!(
        check_input_owner(&mut owner, Instant::now()),
        Err(OpenFxHostError::Canceled)
    ));
    let error = graph_error(EffectTemporalExecutionError::CustomProcessor(
        EffectExecutionError::InputUnavailable { reason: "original".into() },
    ));
    assert!(
        matches!(error, OpenFxHostError::InputFailed(error) if matches!(*error,
        EffectExecutionError::InputUnavailable { ref reason } if reason == "original"))
    );
}

#[test]
#[ignore = "requires normal Product worker and SourceDeliveryProbe in serial-chain mode"]
fn render_unsafe_resolves_declared_fractional_history_before_native_render() {
    struct Upstream {
        session: OpenFxFilterSession,
        input: EffectFloatFrame,
        timing: OpenFxRenderTiming,
        requests: Vec<f64>,
    }

    impl RenderOwner for Upstream {
        fn observe(
            &mut self,
            _: OpenFxRenderObservation<'_>,
        ) -> Result<EffectProcessorQuestionState, OpenFxHostError> {
            Ok(EffectProcessorQuestionState::Unavailable)
        }
        fn acquire_memory(&mut self, _: usize) -> Result<bool, OpenFxHostError> {
            Ok(true)
        }
        fn resolves_input(&self) -> bool {
            true
        }
        fn resolve_input(
            &mut self,
            request: InputRequest,
        ) -> Result<ResolvedInput, OpenFxHostError> {
            self.requests.push(request.time);
            let frame = self.session.render_observed(
                &OpenFxRenderTiming { frame: request.time, ..self.timing.clone() },
                &BTreeMap::new(),
                &self.input,
                Some(request.deadline),
                EffectProcessorGuiAdmission::CLOSED,
                &mut |_| Ok(EffectProcessorQuestionState::Unavailable),
            )?;
            let geometry =
                InputGeometry::from_raster(request.time, 0, 0, frame.extent(), frame.sampling())?;
            let rod = InputBounds::from_extent(0, 0, frame.extent())?;
            ResolvedInput::from_frame(frame, [0, 0], rod, geometry.canonical_rod)
        }
    }

    assert!(std::env::var_os("MONDRIAN_OPENFX_SOURCE_DELIVERY_SERIAL_CHAIN").is_some());
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_SOURCE_DELIVERY_BINARY").unwrap());
    let log = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_SOURCE_DELIVERY_LOG").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let source = signal(3, 2, 0.25);
    let current = signal(3, 2, -0.75);
    let geometry =
        EffectProjectGeometry::new(3, 2, mondrian_core::SampleAspectRatio::SQUARE).unwrap();
    let prepare = || {
        OpenFxFilterSession::prepare(
            &helper,
            &inspection,
            "org.mondrian.fixture.source-delivery",
            3,
            2,
            source.format(),
            geometry,
            &mut || Ok(()),
        )
        .unwrap()
    };
    let timing = OpenFxRenderTiming {
        frame: 1.5,
        frame_rate: 24.0,
        first_frame: 0.,
        last_frame: 2.,
    };
    let mut consumer = prepare();
    let mut upstream = Upstream {
        session: prepare(),
        input: source,
        timing: timing.clone(),
        requests: Vec::new(),
    };
    assert_ne!(
        consumer.worker_process_id(),
        upstream.session.worker_process_id()
    );
    let output = consumer
        .render_with_owner(
            &timing,
            &BTreeMap::new(),
            &current,
            &[],
            None,
            EffectProcessorGuiAdmission::CLOSED,
            &mut upstream,
        )
        .expect("declared history must resolve before the same class enters native Render");
    assert_eq!(upstream.requests, [0.5]);
    for (actual, [r, g, b, a]) in output.pixels().iter().zip(upstream.input.pixels()) {
        assert_eq!(*actual, [r * 4., g * 4., b * 4., *a]);
    }
    consumer.shutdown().unwrap();
    upstream.session.shutdown().unwrap();
    let actions = std::fs::read_to_string(log).unwrap();
    let render_order =
        actions.lines().filter(|line| line.starts_with("serial-")).collect::<Vec<_>>();
    assert_eq!(
        render_order,
        ["serial-producer-render", "serial-consumer-render"]
    );
}

#[test]
#[ignore = "requires normal Product and a published Natron FrameBlend"]
fn published_frame_blend_requests_only_selected_history() {
    struct History {
        format: EffectValueFormat,
        extent: EffectFrameExtent,
        requested: Vec<f64>,
    }

    impl RenderOwner for History {
        fn observe(
            &mut self,
            _: OpenFxRenderObservation<'_>,
        ) -> Result<EffectProcessorQuestionState, OpenFxHostError> {
            Ok(EffectProcessorQuestionState::Unavailable)
        }

        fn acquire_memory(&mut self, _: usize) -> Result<bool, OpenFxHostError> {
            Ok(true)
        }

        fn resolves_input(&self) -> bool {
            true
        }

        fn resolve_geometry(
            &mut self,
            request: InputRequest,
        ) -> Result<InputGeometry, OpenFxHostError> {
            InputGeometry::from_raster(
                request.time,
                0,
                0,
                self.extent,
                mondrian_core::ImageSampling::UNIT_SQUARE,
            )
        }

        fn resolve_input(
            &mut self,
            request: InputRequest,
        ) -> Result<ResolvedInput, OpenFxHostError> {
            self.requested.push(request.time);
            let rod = self.resolve_geometry(request)?.canonical_rod;
            let sample = request.time as f32;
            let frame = EffectFloatFrame::from_pixels(
                self.extent,
                self.format,
                mondrian_core::ImageSampling::UNIT_SQUARE,
                vec![[sample, -sample * 0.5, sample * 0.25, 0.125]; 6],
            )
            .unwrap();
            ResolvedInput::from_frame(
                frame,
                [0, 0],
                InputBounds::from_extent(0, 0, self.extent)?,
                rod,
            )
        }
    }

    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_INVERT_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let plugin = inspection.unique_plugin("net.sf.openfx.FrameBlend").unwrap();
    let current = signal(3, 2, 0.125);
    let geometry =
        EffectProjectGeometry::new(3, 2, mondrian_core::SampleAspectRatio::SQUARE).unwrap();
    let mut session = OpenFxFilterSession::prepare(
        &helper,
        &inspection,
        &plugin.identifier,
        3,
        2,
        current.format(),
        geometry,
        &mut || Ok(()),
    )
    .unwrap();
    // Version 2 anchors its truncated tap count at the end of the range.
    // Version 3 anchors at the start. Both authored ranges select 2, 4, 6.
    let range = match plugin.version_major {
        2 => [-6, -1],
        3 => [-5, -1],
        major => panic!("FrameBlend {major} has no qualified tap-selection oracle"),
    };
    let parameters = [
        ("frameRange", OpenFxParameterValue::Integer2(range)),
        ("frameInterval", OpenFxParameterValue::Integer(2)),
        ("absolute", OpenFxParameterValue::Boolean(false)),
        ("operation", OpenFxParameterValue::Choice(3)),
        ("mix", OpenFxParameterValue::Double(1.0)),
        ("decay", OpenFxParameterValue::Double(0.0)),
        ("outputCount", OpenFxParameterValue::Boolean(false)),
        (
            "NatronOfxParamProcessR",
            OpenFxParameterValue::Boolean(true),
        ),
        (
            "NatronOfxParamProcessG",
            OpenFxParameterValue::Boolean(true),
        ),
        (
            "NatronOfxParamProcessB",
            OpenFxParameterValue::Boolean(true),
        ),
        (
            "NatronOfxParamProcessA",
            OpenFxParameterValue::Boolean(true),
        ),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), OpenFxParameterBinding::constant(value)))
    .collect();

    let mut history = History {
        format: current.format(),
        extent: current.extent(),
        requested: Vec::new(),
    };
    let timing = OpenFxRenderTiming {
        frame: 7.,
        frame_rate: 24.,
        first_frame: 0.,
        last_frame: 10.,
    };
    let output = session
        .render_with_owner(
            &timing,
            &parameters,
            &current,
            &[],
            None,
            EffectProcessorGuiAdmission::CLOSED,
            &mut history,
        )
        .expect("published FrameBlend must render from the original Source service");
    history.requested.sort_by(f64::total_cmp);
    assert_eq!(history.requested, [2., 4., 6.]);
    assert_eq!(output.pixels(), [[12., -6., 3., 0.375]; 6]);
    session.shutdown().unwrap();
    println!(
        "FrameBlend {}.{} exact sparse Source and Float32 render",
        plugin.version_major, plugin.version_minor
    );
}

#[test]
#[ignore = "requires fresh normal Product worker and SourceDeliveryProbe; finite graph/transport calibration only"]
fn actual_resident_resolves_late_sources_on_original_bounded_graph_owner() {
    const TEST: &str = "openfx_host::resident::source_input::tests::actual_resident_resolves_late_sources_on_original_bounded_graph_owner";
    if !super::super::super::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_SOURCE_DELIVERY_BINARY").unwrap());
    let log = tempfile::NamedTempFile::new().unwrap();
    // Single isolated qualification process, serial workers. Concurrent native
    // readers do not access these environment variables after fixture admission.
    unsafe {
        std::env::set_var("MONDRIAN_OPENFX_SOURCE_DELIVERY_LOG", log.path());
        std::env::set_var("MONDRIAN_OPENFX_SOURCE_DELIVERY_THREADS", "1");
    }
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let current = signal(3, 2, 0.5);
    let timing = OpenFxRenderTiming {
        frame: 0.25,
        frame_rate: 24.0,
        first_frame: -10.0,
        last_frame: 10.0,
    };
    let prepare = || {
        OpenFxFilterSession::prepare(
            &helper,
            &inspection,
            "org.mondrian.fixture.source-delivery",
            3,
            2,
            current.format(),
            EffectProjectGeometry::new(3, 2, mondrian_core::SampleAspectRatio::SQUARE).unwrap(),
            &mut || Ok(()),
        )
        .unwrap()
    };
    let mut session = prepare();
    let worker = session.worker_process_id();
    let mut native_owner = None;
    for pass in 0..4 {
        let mut owner = GraphOwner::new(pass, Failure::None);
        let output = session
            .render_with_owner(
                &timing,
                &BTreeMap::new(),
                &current,
                &[],
                None,
                EffectProcessorGuiAdmission::CLOSED,
                &mut owner,
            )
            .unwrap();
        assert_eq!(session.worker_process_id(), worker);
        assert!(session.pending_inputs.is_empty());
        let feedback = session.take_feedback().unwrap();
        let actual_owner = feedback.snapshot.native_owner();
        assert_eq!(*native_owner.get_or_insert(actual_owner), actual_owner);
        assert_eq!(
            owner.requests.iter().map(|r| r.0).collect::<Vec<_>>(),
            [-1.5, 2.25],
            "eight readers coalesce two exact dependencies"
        );
        assert_eq!(owner.requests[0].1, storage_bytes_for_inputs(1, 256) + 320);
        assert_eq!(
            owner.requests[1].1,
            storage_bytes_for_inputs(1, 256) + 320 + 96
        );
        for i in 0..6 {
            assert_eq!(
                output.pixels()[i].map(f32::to_bits),
                owner.expected_native[i].map(f32::to_bits)
            );
        }
    }
    session.shutdown().unwrap();
    assert_eq!(session.process.state, ProcessState::Settled);
    for failure in [
        Failure::GraphBudget,
        Failure::Dependency,
        Failure::Cancel,
        Failure::CopyBudget,
    ] {
        let mut session = prepare();
        let mut owner = GraphOwner::new(0, failure);
        let error = session
            .render_with_owner(
                &timing,
                &BTreeMap::new(),
                &current,
                &[],
                None,
                EffectProcessorGuiAdmission::CLOSED,
                &mut owner,
            )
            .unwrap_err();
        match failure {
            Failure::Cancel => assert!(matches!(error, OpenFxHostError::Canceled)),
            Failure::GraphBudget => assert!(matches!(error,
                OpenFxHostError::InputFailed(error) if matches!(&*error, EffectExecutionError::TemporalInput { source }
                    if matches!(**source, EffectTemporalExecutionError::WorkingSetBudgetExceeded { budget_bytes: 0, .. })))),
            Failure::Dependency => assert!(matches!(error,
                OpenFxHostError::InputFailed(error) if matches!(&*error, EffectExecutionError::InputUnavailable { reason }
                    if reason == "original upstream dependency failed"))),
            Failure::CopyBudget => assert!(matches!(error, OpenFxHostError::InputFailed(_))),
            Failure::None => unreachable!(),
        }
        assert_eq!(session.process.state, ProcessState::Settled);
        assert!(session.pending_inputs.is_empty());
    }
    assert_eq!(current.pixels(), signal(3, 2, 0.5).pixels());
    println!("Late Source RPC PASS: 4 exact full-RGBA graph renders/same native owner; 8 readers coalesced; held Output/current leases; graph/dependency/cancel/copy failures settle without publication");
}

struct PreciseOwner {
    graph: GraphOwner,
    metadata: Vec<f64>,
    bordered: bool,
}
impl PreciseOwner {
    fn support(time: f64) -> [f64; 4] {
        match time {
            -1.5 => [-1.875, 3.125, -0.125, 5.875],
            2.25 => [4.125, -2.875, 7.875, -2.125],
            _ => panic!("not an admitted fixture dependency"),
        }
    }
}
impl RenderOwner for PreciseOwner {
    fn observe(
        &mut self,
        event: OpenFxRenderObservation<'_>,
    ) -> Result<EffectProcessorQuestionState, OpenFxHostError> {
        self.graph.observe(event)
    }
    fn acquire_memory(&mut self, bytes: usize) -> Result<bool, OpenFxHostError> {
        self.graph.acquire_memory(bytes)
    }
    fn resolves_input(&self) -> bool {
        true
    }
    fn resolve_geometry(
        &mut self,
        request: InputRequest,
    ) -> Result<InputGeometry, OpenFxHostError> {
        self.observe(OpenFxRenderObservation::Checkpoint)?;
        assert!(
            self.graph.requests.is_empty(),
            "preflight metadata executes no upstream pixels"
        );
        self.metadata.push(request.time);
        let (x, y, w, h) = if request.time == -1.5 {
            (-2, 3, 2, 3)
        } else {
            (4, -3, 4, 1)
        };
        Ok(InputGeometry {
            canonical_rod: Self::support(request.time),
            ..InputGeometry::from_raster(
                request.time,
                x,
                y,
                EffectFrameExtent::new(w, h),
                mondrian_core::ImageSampling::UNIT_SQUARE,
            )?
        })
    }
    fn resolve_input(&mut self, request: InputRequest) -> Result<ResolvedInput, OpenFxHostError> {
        let mut image = self.graph.resolve_input(request)?;
        image.canonical_rod = Self::support(request.time);
        if self.bordered {
            let width = image.frame.width().checked_add(2).unwrap();
            let height = image.frame.height().checked_add(2).unwrap();
            let count = width as usize * height as usize;
            let bytes = count * std::mem::size_of::<[f32; 4]>();
            let required = request
                .held_native_bytes
                .checked_add(image.frame.retained_bytes())
                .and_then(|n| n.checked_add(bytes))
                .unwrap();
            if !self.graph.acquire_memory(required)? {
                return Err(source_frames::refusal(required));
            }
            let mut pixels = vec![[1000., -1000., 37., 1.]; count];
            for (row, values) in
                image.frame.pixels().chunks_exact(image.frame.width() as usize).enumerate()
            {
                let start = (row + 1) * width as usize + 1;
                pixels[start..start + values.len()].copy_from_slice(values);
            }
            image.frame = EffectFloatFrame::from_pixels(
                EffectFrameExtent::new(width, height),
                image.frame.format(),
                image.frame.sampling(),
                pixels,
            )
            .unwrap();
            image.x = image.x.checked_sub(1).unwrap();
            image.y = image.y.checked_sub(1).unwrap();
        }
        Ok(image)
    }
}

#[test]
#[ignore = "requires fresh normal IPC30 Product and SourceDeliveryProbe; source support/transport qualification"]
fn actual_resident_preserves_fractional_source_support_before_and_after_pixels() {
    const TEST: &str = "openfx_host::resident::source_input::tests::actual_resident_preserves_fractional_source_support_before_and_after_pixels";
    source_support_qualification(TEST, false);
}

#[test]
#[ignore = "requires fresh normal Product and SourceDeliveryProbe; larger source allocation and true stride"]
fn actual_resident_uses_larger_source_backing_without_changing_support_or_pixels() {
    const TEST: &str = "openfx_host::resident::source_input::tests::actual_resident_uses_larger_source_backing_without_changing_support_or_pixels";
    source_support_qualification(TEST, true);
}

fn source_support_qualification(test: &str, bordered: bool) {
    let mut environment = vec![
        ("MONDRIAN_OPENFX_SOURCE_DELIVERY_SAMPLING", "fractional"),
        ("MONDRIAN_OPENFX_SOURCE_DELIVERY_GEOMETRY", "1"),
        ("MONDRIAN_OPENFX_SOURCE_DELIVERY_THREADS", "1"),
    ];
    if bordered {
        environment.push(("MONDRIAN_OPENFX_SOURCE_DELIVERY_BORDERED", "1"));
    }
    if !super::super::super::shared_frame_tests::qualification_child(test, &environment) {
        return;
    }
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_SOURCE_DELIVERY_BINARY").unwrap());
    let log = tempfile::NamedTempFile::new().unwrap();
    // SAFETY: isolated qualification child; set before any native worker starts.
    unsafe {
        std::env::set_var("MONDRIAN_OPENFX_SOURCE_DELIVERY_LOG", log.path());
        if !bordered {
            std::env::remove_var("MONDRIAN_OPENFX_SOURCE_DELIVERY_BORDERED");
        }
    }
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let current = signal(3, 2, 0.5);
    let timing = OpenFxRenderTiming {
        frame: 0.25,
        frame_rate: 24.,
        first_frame: -10.,
        last_frame: 10.,
    };
    let mut session = OpenFxFilterSession::prepare(
        &helper,
        &inspection,
        "org.mondrian.fixture.source-delivery",
        3,
        2,
        current.format(),
        EffectProjectGeometry::new(3, 2, mondrian_core::SampleAspectRatio::SQUARE).unwrap(),
        &mut || Ok(()),
    )
    .unwrap();
    let worker = session.worker_process_id();
    let mut native_owner = None;
    let mut previous_serial = None;
    for pass in 0..4 {
        let mut owner = PreciseOwner {
            graph: GraphOwner::new(pass, Failure::None),
            metadata: Vec::new(),
            bordered,
        };
        let output = session
            .render_with_owner(
                &timing,
                &BTreeMap::new(),
                &current,
                &[],
                None,
                EffectProcessorGuiAdmission::CLOSED,
                &mut owner,
            )
            .unwrap();
        assert_eq!(owner.metadata, [-1.5, 2.25]);
        assert_eq!(
            owner.graph.requests.iter().map(|r| r.0).collect::<Vec<_>>(),
            [-1.5, 2.25]
        );
        let first_source_bytes =
            if bordered { 4 * 5 } else { 2 * 3 } * std::mem::size_of::<[f32; 4]>();
        assert_eq!(
            owner.graph.requests[1].1 - owner.graph.requests[0].1,
            first_source_bytes,
            "the original source arena retains and charges the complete backing"
        );
        for (actual, expected) in output.pixels().iter().zip(owner.graph.expected_native) {
            assert_eq!(actual.map(f32::to_bits), expected.map(f32::to_bits));
        }
        let feedback = session.take_feedback().unwrap();
        let actual = feedback.snapshot.native_owner();
        assert_eq!(*native_owner.get_or_insert(actual), actual);
        let serial = feedback.snapshot.invocation();
        if let Some(previous) = previous_serial {
            assert_eq!(serial, previous + 1);
        }
        previous_serial = Some(serial);
        assert_eq!(session.worker_process_id(), worker);
        assert!(session.pending_inputs.is_empty());
    }
    session.shutdown().unwrap();
    assert_eq!(session.process.state, ProcessState::Settled);
    let log = std::fs::read_to_string(log.path()).unwrap();
    assert_eq!(
        log.lines().filter(|line| *line == "source-rods-known").count(),
        4
    );
}
