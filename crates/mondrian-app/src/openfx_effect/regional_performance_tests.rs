//! Published native Clip prefixes under complete and regional graph demands.
use super::*;
use mondrian_core::{
    AssetId, ColorFrameAlpha, ExecutionCancellationToken, FramePosition, ImageSampling, Rational,
    Resolution, TimelineTime, WorkingColorSpace, WorkingRgbaF32Frame,
};
use mondrian_effects::*;
use mondrian_renderer::{
    evaluate_prepared_visual_program, CpuColorFrame, PreparedTimelineClipInputPlan,
    PreparedVisualProgram, TimelineEvaluationRequest, TimelineFrameExecutionAuthority,
    TimelineFrameExecutionRequest, TimelineProcessorInputExecution, TimelineProcessorSources,
    TimelineRenderPlanElement, TimelineTemporalDemandBatch,
};
use mondrian_timeline::{Clip, Sequence, Track};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

// The sink supplies each demand to the same service that an effect uses.
// Conformance comparisons are outside the timing interval.
#[derive(Debug, Default)]
struct Requests {
    regions: Vec<EffectProcessorInputRegion>,
    elapsed: Duration,
}

#[derive(Debug, Clone)]
struct Sink {
    requests: Arc<Mutex<Requests>>,
    expected: fn(i32, i32) -> [f32; 4],
    translated_raster: Option<([i32; 2], EffectFrameExtent)>,
}

fn pixel(x: u32, y: u32) -> [f32; 4] {
    [
        ((x + y) % 7) as f32 / 8.,
        ((2 * x + y) % 13) as f32 / 16.,
        ((x + 3 * y) % 5) as f32 / 8.,
        1.,
    ]
}

impl EffectFloatProcessorFactory for Sink {
    fn requires_input_service(&self) -> bool {
        true
    }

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
        EffectFloatProcessorStorage::new(std::mem::size_of::<Self>(), std::mem::size_of::<Self>())
    }

    fn prepare(
        &self,
        _: EffectFloatProcessorPreparation,
        control: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        control.check()?;
        Ok(Box::new(self.clone()))
    }
}

impl EffectFloatProcessorInstance for Sink {
    fn process(
        &mut self,
        frame: &mut EffectFloatFrame,
        _: &serde_json::Value,
        _: i64,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        let mut work = self.requests.lock().unwrap();
        let scope = control.input_scope::<PreparedTimelineClipInputPlan>().unwrap();
        let mut elapsed = Duration::ZERO;
        for &region in &work.regions {
            let request = EffectProcessorInputRequest {
                time: scope.placement().clip_time,
                frame_extent: frame.extent(),
                region,
                format: frame.format().with_alpha(ColorFrameAlpha::StraightFloat),
                sampling: frame.sampling(),
                deadline: Instant::now() + Duration::from_secs(20),
            };
            let before = Instant::now();
            let result = resources.resolve_input_f32(request, 0, control);
            elapsed += before.elapsed();
            let (tile, origin) = result.unwrap().into_image().unwrap();
            let (expected_origin, expected_extent) =
                self.translated_raster.unwrap_or(([0, 0], frame.extent()));
            assert_eq!(origin, expected_origin);
            assert_eq!(tile.frame_extent(), expected_extent);
            assert_eq!(tile.format(), request.format);
            assert_eq!(
                tile.roi(),
                region.pixel_roi(expected_extent, origin).unwrap()
            );
            let roi = tile.roi();
            assert_eq!(
                tile.pixels().len(),
                roi.width() as usize * roi.height() as usize
            );
            for (row, scan) in tile.pixels().chunks_exact(roi.width() as usize).enumerate() {
                for (column, sample) in scan.iter().enumerate() {
                    let x = origin[0] + i32::try_from(roi.x() as usize + column).unwrap();
                    let y = origin[1] + i32::try_from(roi.y() as usize + row).unwrap();
                    let expected = (self.expected)(x, y);
                    assert_eq!(sample.map(f32::to_bits), expected.map(f32::to_bits));
                }
            }
        }
        work.elapsed = elapsed;
        Ok(None)
    }
}

#[test]
#[ignore = "requires same-source normal Product and published Natron Misc.ofx"]
fn published_invert_clip_prefix_regional_performance() {
    let product = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_INVERT_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&product, &binary).unwrap();
    let invert =
        register_selected_openfx_filter(&product, &inspection, "net.sf.openfx.Invert").unwrap();
    let (sink, work) = regional_sink("test.openfx.region-sampler", None, |x, y| {
        let [r, g, b, a] = pixel(x as u32, y as u32);
        [1. - r, 1. - g, 1. - b, a]
    });
    let retain_source = std::env::var_os("MONDRIAN_OPENFX_REGIONAL_COPY_SOURCE").is_none();

    for (width, height) in [(1920, 1080), (3840, 2160)] {
        let mut effect = instantiate_effect_node(invert.clone()).unwrap();
        for name in [
            "NatronOfxParamProcessR",
            "NatronOfxParamProcessG",
            "NatronOfxParamProcessB",
            "NatronOfxParamProcessA",
            "premult",
        ] {
            let identity = format!("net.sf.openfx.Invert\0{name}");
            let parameter_id =
                mondrian_core::ParameterId::new(stable_key("openfx.param.", identity.as_bytes()))
                    .unwrap();
            effect
                .set_static_value_by_parameter(
                    &parameter_id,
                    mondrian_core::automation::PropertyValue::Bool(name.ends_with(['R', 'G', 'B'])),
                )
                .unwrap();
        }
        let (w, h) = (
            i32::try_from(width).unwrap(),
            i32::try_from(height).unwrap(),
        );
        let (mx, my) = (w / 2 + 3, h / 2 - 5);
        let partition = [
            ([mx, 0], [w, my]),
            ([0, my], [mx, h]),
            ([0, 0], [mx, my]),
            ([mx, my], [w, h]),
        ]
        .map(|(min, max)| EffectProcessorInputRegion::PixelBounds { min, max });
        let modes: [&[EffectProcessorInputRegion]; 3] = [
            &[EffectProcessorInputRegion::FullFrame],
            &partition[..1],
            &partition,
        ];
        let mut samples = [Vec::new(), Vec::new(), Vec::new()];
        let mut source_copies = 0;
        with_regional_prefix(
            [width, height],
            effect,
            sink.clone(),
            &work,
            retain_source,
            |_| source_copies += 1,
            |render| {
                for round in 0..10 {
                    for offset in 0..modes.len() {
                        let mode = (round + offset) % modes.len();
                        let elapsed = render(modes[mode]);
                        if round != 0 {
                            samples[mode].push(elapsed.as_secs_f64() * 1000.);
                        }
                    }
                }
            },
        );
        assert_eq!(source_copies == 0, retain_source);
        for (name, times) in ["full", "quarter", "four-windows"].into_iter().zip(&mut samples) {
            times.sort_by(f64::total_cmp);
            println!(
                "{width}x{height} {name}: min {:.2} ms, p50 {:.2} ms, max {:.2} ms",
                times[0],
                times[times.len() / 2],
                times[times.len() - 1]
            );
        }
    }
}

fn regional_sink(
    key: &str,
    translated_raster: Option<([i32; 2], EffectFrameExtent)>,
    expected: fn(i32, i32) -> [f32; 4],
) -> (EffectType, Arc<Mutex<Requests>>) {
    let work = Arc::new(Mutex::new(Requests::default()));
    let sink = EffectType::External(key.into());
    register_effect_definition(
        EffectDefinition::new(
            sink.key(),
            "Region sampler",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Nondeterministic,
            roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
            ..EffectExecutionContract::IDENTITY
        })
        .with_custom_float_processor_factory(
            Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
            None,
            EffectCachePolicy::Uncacheable,
            Arc::new(Sink {
                requests: work.clone(),
                expected,
                translated_raster,
            }),
        ),
    )
    .unwrap();
    (sink, work)
}

struct RegionalSources<F> {
    retain_source: bool,
    observe_source: F,
}

impl<F: FnMut(&TimelineTemporalDemandBatch)> TimelineProcessorSources for RegionalSources<F> {
    fn attest_current_clip_raster(
        &self,
        _: &PreparedTimelineClipInputPlan,
        _: WorkingColorSpace,
    ) -> Result<bool, EffectTemporalExecutionError> {
        Ok(self.retain_source)
    }

    fn resolve_clip(
        &mut self,
        plan: &PreparedTimelineClipInputPlan,
        batch: &TimelineTemporalDemandBatch,
        current: Option<&CpuColorFrame>,
        space: WorkingColorSpace,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedTemporalFrameSet, EffectTemporalExecutionError> {
        (self.observe_source)(batch);
        assert_eq!(batch.source_demands().len(), 1);
        plan.prepare_sources(
            batch,
            space,
            &mut |_, _| Ok(current.unwrap().clone()),
            admit,
            control,
        )
    }

    fn prepare_transition_input(
        &mut self,
        _: &EffectProcessorNamedInputBinding,
        _: u16,
        _: EffectProcessorInputRequest,
        _: &TimelineFrameExecutionAuthority,
        _: WorkingColorSpace,
        _: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        _: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        unreachable!("Clip prefix fixture has no Transition")
    }
}

fn with_regional_prefix(
    [width, height]: [u32; 2],
    effect: EffectNode,
    sink: EffectType,
    work: &Mutex<Requests>,
    retain_source: bool,
    observe_source: impl FnMut(&TimelineTemporalDemandBatch),
    run: impl FnOnce(&mut dyn FnMut(&[EffectProcessorInputRegion]) -> Duration),
) {
    let extent = EffectFrameExtent::new(width, height);
    let sampling = ImageSampling::UNIT_SQUARE;
    let source = CpuColorFrame::working(WorkingRgbaF32Frame {
        width,
        height,
        color_space: WorkingColorSpace::LinearRec709,
        alpha: ColorFrameAlpha::StraightCoverage,
        sampling,
        data: (0..height).flat_map(|y| (0..width).map(move |x| pixel(x, y))).collect(),
    });
    let raster = source.rgba_f32();
    let view = EffectFloatFrameView::new(
        extent,
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            raster.alpha,
        ),
        sampling,
        &raster.data,
    );
    let native_id = effect.id;
    let mut sequence = Sequence::new("OpenFX regional native prefix");
    sequence.settings.resolution = Resolution { width, height };
    sequence.settings.frame_rate = Rational::FPS_24;
    sequence.settings.color.working_color_space = WorkingColorSpace::LinearRec709;
    let mut clip = Clip::new(AssetId::new(), TimelineTime::ZERO, TimelineTime::ONE).unwrap();
    clip.add_effect_node(effect);
    clip.add_effect_node(instantiate_effect_node(sink).unwrap());
    let mut track = Track::new_video("Picture");
    track.add_clip(clip).unwrap();
    sequence.video_tracks.clear();
    sequence.video_tracks.push(track);
    let program = Arc::new(PreparedVisualProgram::prepare(&sequence).unwrap());
    let evaluation = TimelineEvaluationRequest::export(FramePosition::new(0, Rational::new(1, 24)));
    let plan = evaluate_prepared_visual_program(&program, evaluation).unwrap();
    let [TimelineRenderPlanElement::Media(media)] = plan.elements.as_slice() else {
        panic!("one original Media Clip");
    };
    let request = TimelineFrameExecutionRequest::new(
        evaluation,
        1,
        EffectExecutionContinuity::Continuous,
        extent,
        extent.full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let scope = Arc::new(program.clip_processor_input_plan(media.placement, &request).unwrap());
    let mut fetch = RegionalSources { retain_source, observe_source };
    let mut sources = TimelineProcessorInputExecution::with_sources(
        TimelineFrameExecutionAuthority::new(
            request.generation(),
            request.continuity(),
            request.cancellation().clone(),
        ),
        &mut fetch,
    );
    let mut bank = EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: 2,
        max_processor_bytes: 512 * 1024 * 1024,
        // Allow the setup render and nested 4K prefix under the same host ledger.
        ..EffectExecutionSessionConfig::uncached(2 * 1024 * 1024 * 1024)
    });
    bank.bind_generation(request.generation());
    let mut native_owner = None;
    run(&mut |regions| {
        work.lock().unwrap().regions = regions.to_vec();
        let mut control = EffectProcessorControl::uncancelled();
        sources
            .with_clip_inputs(
                &scope,
                Some(&source),
                WorkingColorSpace::LinearRec709,
                &mut control,
                |control| {
                    control.with_input_scope(scope.clone(), |control| {
                        bank.execute_compiled_image_from_frame_f32(
                            view,
                            &media.effect_graph,
                            media.frame_seed,
                            control,
                        )
                    })
                },
            )
            .unwrap()
            .unwrap();
        let receipts = control.take_feedback().unwrap();
        let mut native_calls = 0;
        for receipt in receipts.iter().filter(|r| r.occurrence_id() == native_id.into()) {
            let owner = receipt.feedback.snapshot.native_owner();
            assert_eq!(owner, *native_owner.get_or_insert(owner));
            native_calls += 1;
        }
        assert_eq!(native_calls, 1 + regions.len());
        work.lock().unwrap().elapsed
    });
}

#[test]
#[ignore = "requires same-source normal Product and published Natron Misc.ofx"]
fn published_transform_clip_prefix_matches_exact_pixels_in_adjacent_windows() {
    use mondrian_core::automation::PropertyValue;

    const EXTENT: [u32; 2] = [40, 24];
    const TRANSLATE_X: i32 = 5;
    const SPLIT_X: i32 = 19;
    // This release pads transformed support by a pixel on each side even
    // with Impulse sampling. The padded pixels have no source coverage.
    const OUTPUT_MIN: [i32; 2] = [4, -1];
    const OUTPUT_MAX: [i32; 2] = [46, 25];
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_INVERT_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let identifier = "net.sf.openfx.TransformPlugin";
    let transform = register_selected_openfx_filter(&helper, &inspection, identifier).unwrap();
    let geometry = EffectProjectGeometry::new(
        EXTENT[0],
        EXTENT[1],
        mondrian_core::SampleAspectRatio::SQUARE,
    )
    .unwrap();
    let mut effect = instantiate_effect_node_with_project_geometry(transform, geometry).unwrap();
    for (name, value) in [
        (
            "translate",
            PropertyValue::DoubleVec2([f64::from(TRANSLATE_X), 0.]),
        ),
        ("filter", PropertyValue::Enum("0".into())), // Impulse sampling
        ("black_outside", PropertyValue::Bool(true)),
    ] {
        let identity = format!("{identifier}\0{name}");
        let id = mondrian_core::ParameterId::new(stable_key("openfx.param.", identity.as_bytes()))
            .unwrap();
        effect.set_static_value_by_parameter(&id, value).unwrap();
    }
    let extent = EffectFrameExtent::new(42, 26);
    let (sink, work) = regional_sink(
        "test.openfx.translated-regions",
        Some((OUTPUT_MIN, extent)),
        |x, y| {
            let source_x = x - TRANSLATE_X;
            if (0..EXTENT[0] as i32).contains(&source_x) && (0..EXTENT[1] as i32).contains(&y) {
                pixel(source_x as u32, y as u32)
            } else {
                [0.; 4]
            }
        },
    );
    let regions = [
        EffectProcessorInputRegion::FullFrame,
        EffectProcessorInputRegion::PixelBounds { min: OUTPUT_MIN, max: [SPLIT_X, OUTPUT_MAX[1]] },
        EffectProcessorInputRegion::PixelBounds { min: [SPLIT_X, OUTPUT_MIN[1]], max: OUTPUT_MAX },
    ];
    let mut raw_source_extents = Vec::new();
    with_regional_prefix(
        EXTENT,
        effect,
        sink,
        &work,
        false,
        |batch| {
            raw_source_extents.extend(
                batch.source_demands().iter().map(|demand| demand.effect_request.frame_extent()),
            )
        },
        |render| {
            render(&regions);
        },
    );
    // This observer sees original media demands, below the native image
    // fetch. The untransformed raster must survive both regional outputs.
    assert!(!raw_source_extents.is_empty());
    assert!(
        raw_source_extents
            .iter()
            .all(|&extent| extent == EffectFrameExtent::new(EXTENT[0], EXTENT[1])),
        "raw Source demands inherited the transformed output: {raw_source_extents:?}"
    );
}

#[test]
#[ignore = "requires the unmodified SDK Basic bundle and the matching normal Product"]
fn published_basic_preview_graph_callback_performance() {
    use crate::app::execution_resource_coordination::{
        ExecutionResourceCoordinator, MachineResourceClass, MachineResourceProfile,
    };
    use crate::app::preview_cpu_execution::composite_resolved_preview_working;
    use crate::app::preview_timeline_execution::{
        resolve_preview_timeline_with_programs, PreviewTimelineResolution,
    };
    use crate::openfx_host::{
        measure_graph_image, OpenFxChildRenderPhase, OpenFxNativeRenderPhase, OpenFxRenderPhase,
    };
    use mondrian_core::automation::{InterpolationType, PropertyValue};
    use mondrian_core::{Color, ProjectColorEnvironment};
    use mondrian_playback::PreviewResolutionScale;
    use mondrian_renderer::{
        PreparedVisualProgramCache, TimelineCompositeScratch, TimelineCpuExecutionPolicy,
    };
    use std::cell::RefCell;

    const TEST: &str = concat!(
        "openfx_effect::regional_performance_tests::",
        "published_basic_preview_graph_callback_performance",
    );
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }

    let setting = |name: &str| -> u32 { std::env::var(name).expect(name).parse().expect(name) };
    let width = setting("MONDRIAN_OPENFX_PERF_WIDTH");
    let height = setting("MONDRIAN_OPENFX_PERF_HEIGHT");
    let warmup = setting("MONDRIAN_OPENFX_PERF_WARMUP");
    let count = setting("MONDRIAN_OPENFX_PERF_FRAMES");
    assert!(width > 0 && height > 0 && (1..=600).contains(&count) && (1..=64).contains(&warmup));
    let measure = std::env::var_os("MONDRIAN_OPENFX_PERF_PHASES").is_some();
    let expect_output_reuse =
        std::env::var_os("MONDRIAN_OPENFX_PERF_EXPECT_OUTPUT_REUSE").is_some();
    let expect_source_reuse =
        std::env::var_os("MONDRIAN_OPENFX_PERF_EXPECT_SOURCE_REUSE").is_some();
    let vary_output = std::env::var_os("MONDRIAN_OPENFX_PERF_VARY_OUTPUT").is_some();
    let publish_exr = std::env::var_os("MONDRIAN_OPENFX_PERF_PUBLISH_EXR").is_some();
    assert!(
        !(expect_output_reuse || expect_source_reuse) || measure,
        "the reuse gate requires phase measurements"
    );
    let tier = match std::env::var("MONDRIAN_OPENFX_PERF_RESOURCE_CLASS") {
        Ok(name) => Some(match name.as_str() {
            "standard" => ("standard", MachineResourceClass::Standard),
            "professional" => ("professional", MachineResourceClass::Professional),
            _ => panic!("unknown Preview resource class: {name}"),
        }),
        Err(std::env::VarError::NotPresent) => None,
        Err(error) => panic!("invalid Preview resource class: {error}"),
    };
    let resources = tier.map(|(_, class)| {
        let logical_cpus = std::thread::available_parallelism().map_or(1, usize::from);
        ExecutionResourceCoordinator::new(MachineResourceProfile {
            class,
            ..MachineResourceProfile::from_capacity(None, logical_cpus)
        })
        .decision()
    });
    assert!(
        !publish_exr || resources.is_some(),
        "file delivery requires a resource policy"
    );
    let mut effect_session = EffectExecutionSessionConfig {
        max_cache_entries: 0,
        max_cache_bytes: 0,
        max_processor_instances: 1,
        ..EffectExecutionSessionConfig::default()
    };
    if let Some(resources) = &resources {
        let policy = resources.preview.effect_cache;
        assert!(policy.max_processor_instances >= effect_session.max_processor_instances);
        effect_session.max_working_bytes = policy.max_working_bytes;
        effect_session.max_processor_bytes = policy.max_processor_bytes;
    }

    let resolution = Resolution { width, height };
    let rate = Rational::new(60, 1);
    let at = |frame| TimelineTime::new(i64::from(frame), rate.num).unwrap();

    mondrian_core::ensure_mondrian_default_ocio_loaded().unwrap();
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_REFERENCE_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let identifier = "uk.co.thefoundry.BasicGainPlugin";
    let kind = register_selected_openfx_filter(&helper, &inspection, identifier).unwrap();

    let mut sequence = Sequence::new("Basic Preview callback timing");
    sequence.settings.frame_rate = rate;
    sequence.settings.resolution = resolution;
    sequence.settings.preview.resolution_scale = 1.0;
    let mut track = Track::new_video("Source");
    track
        .add_clip(
            Clip::new_solid_color(
                AssetId::new(),
                Color::from_rgba8(160, 80, 40, 255),
                at(0),
                at(warmup + count),
            )
            .unwrap(),
        )
        .unwrap();
    sequence.video_tracks.clear();
    sequence.video_tracks.push(track);
    let dry = sequence.clone();

    let mut node = instantiate_effect_node(kind).unwrap();
    // Halve scene-linear RGB while retaining identical coverage.
    for (name, value) in [
        ("scale", PropertyValue::Double(0.5)),
        ("scaleComponents", PropertyValue::Bool(true)),
        ("scaleR", PropertyValue::Double(1.0)),
        ("scaleG", PropertyValue::Double(1.0)),
        ("scaleB", PropertyValue::Double(1.0)),
        ("scaleA", PropertyValue::Double(2.0)),
    ] {
        let id = ParameterId::new(stable_key(
            "openfx.param.",
            &[identifier.as_bytes(), &[0_u8], name.as_bytes()].concat(),
        ))
        .unwrap();
        let address = node.properties.unique_address_for_parameter_id(&id).unwrap();
        let path = node.properties.property_by_address(&address).unwrap().1.descriptor.path.clone();
        node.properties
            .write_value(&path, TimelineTime::ZERO, value, InterpolationType::Linear)
            .unwrap();
        if vary_output && name == "scaleR" {
            for frame in 0..(warmup + count) {
                let scale = if frame.is_multiple_of(2) { 1.0 } else { 0.25 };
                node.properties
                    .set_keyframe(
                        &path,
                        mondrian_core::automation::Keyframe::from_preset(
                            at(frame),
                            PropertyValue::Double(scale),
                            InterpolationType::Hold,
                        ),
                    )
                    .unwrap();
            }
        }
    }
    let occurrence: EffectProcessorOccurrenceId = node.id.into();
    sequence.video_tracks[0].clips[0].add_effect_node(node);
    sequence.validate_author_identities().unwrap();

    let color = sequence
        .settings
        .root_program_color_context(&ProjectColorEnvironment::default())
        .unwrap();
    let render = |sequence: &Sequence,
                  frame,
                  programs: &RefCell<PreparedVisualProgramCache>,
                  scratch: &RefCell<TimelineCompositeScratch>| {
        let start = Instant::now();
        let resolved = resolve_preview_timeline_with_programs(
            sequence,
            &[],
            frame,
            resolution,
            PreviewResolutionScale::Full,
            color.clone(),
            &mut |_| panic!("procedural Clip must not decode media"),
            &mut |_| panic!("no title source"),
            programs,
            scratch,
        );
        let PreviewTimelineResolution::Ready(resolved) = resolved else {
            panic!("Preview did not resolve frame {frame}: {resolved:?}");
        };
        let resolution_time = start.elapsed();
        let mut control = EffectProcessorControl::uncancelled();
        let output = composite_resolved_preview_working(
            width,
            height,
            &resolved.plan.elements,
            &resolved.plan.color_context,
            ImageSampling::UNIT_SQUARE,
            &mut scratch.borrow_mut(),
            &mut control,
        )
        .unwrap();
        let elapsed = u64::try_from(start.elapsed().as_nanos()).unwrap();
        let graph_phases = [
            (
                "timeline_resolve",
                u64::try_from(resolution_time.as_nanos()).unwrap(),
            ),
            (
                "preview_working_prepare",
                output.execution_durations.working_prepare_us * 1_000,
            ),
            (
                "cpu_composite",
                output.execution_durations.cpu_composite_us * 1_000,
            ),
        ];
        (
            output.frame,
            control.take_feedback().unwrap(),
            elapsed,
            graph_phases,
        )
    };

    let (reference, feedback, _, _) = render(
        &dry,
        0,
        &RefCell::new(PreparedVisualProgramCache::default()),
        &RefCell::new(TimelineCompositeScratch::default()),
    );
    assert!(feedback.is_empty());
    let reference = reference.rgba_f32();
    assert!(reference
        .data
        .iter()
        .any(|pixel| { pixel[3] > 0.0 && pixel[..3].iter().any(|value| *value > 0.0) }));
    let premultiplied = |pixel: [f32; 4], alpha: ColorFrameAlpha| {
        let factor = if alpha.is_premultiplied() {
            1.0
        } else {
            pixel[3]
        };
        [
            pixel[0] * factor,
            pixel[1] * factor,
            pixel[2] * factor,
            pixel[3],
        ]
    };
    let expected_pixel = |sample: [f32; 4], frame: u32| {
        let red_gain = if vary_output && !frame.is_multiple_of(2) {
            0.125
        } else {
            0.5
        };
        let [r, g, b, a] = premultiplied(sample, reference.alpha);
        [r * red_gain, g * 0.5, b * 0.5, a]
    };
    let verify_pixels = |output: &mondrian_renderer::CpuColorFrame, frame: u32, path: &str| {
        let output = output.rgba_f32();
        assert_eq!((output.width, output.height), (width, height));
        assert_eq!(output.data.len(), reference.data.len());
        for (actual, expected) in output.data.iter().zip(&reference.data) {
            let actual = premultiplied(*actual, output.alpha);
            let expected = expected_pixel(*expected, frame);
            assert!(
                (0..4).all(|c| (actual[c] - expected[c]).abs() < 1e-6),
                "{path}, frame {frame}: {actual:?} != {expected:?}"
            );
        }
    };
    for workers in [1, 4] {
        let mut scratch = TimelineCompositeScratch::default();
        let default = TimelineCpuExecutionPolicy::default();
        scratch.reconfigure_cpu_execution(TimelineCpuExecutionPolicy::new(
            workers,
            default.parallel_pixel_threshold(),
        ));
        if let Some(resources) = &resources {
            scratch.reconfigure_cpu_working_set(resources.preview.cpu_composite_working_set);
        }
        scratch.reconfigure_effect_execution(effect_session);

        let programs = RefCell::new(PreparedVisualProgramCache::default());
        let scratch = RefCell::new(scratch);
        let mut previous = None;
        let mut samples = Vec::with_capacity(count as usize);
        let mut phases = BTreeMap::<String, Vec<u64>>::new();
        for frame in 0..(warmup + count) {
            let run = || render(&sequence, i64::from(frame), &programs, &scratch);
            let ((output, feedback, elapsed, graph_phases), diagnostic) =
                if measure && frame >= warmup {
                    let (output, diagnostic) = measure_graph_image(run);
                    (output, Some(diagnostic))
                } else {
                    (run(), None)
                };
            if let Some(diagnostic) = diagnostic {
                assert!(diagnostic.accepted_output && diagnostic.request_committed);
                if expect_source_reuse {
                    assert!(
                        diagnostic.current_source_backing_reused,
                        "warm current Source must reuse its mapping"
                    );
                }
                if expect_output_reuse {
                    assert!(
                        diagnostic.output_backing_reused,
                        "warm Output must reuse its mapping"
                    );
                }
                let native = diagnostic.child.expect("correlated native image report");
                for phase in OpenFxRenderPhase::ALL {
                    if let Some(time) = diagnostic.elapsed(phase) {
                        phases
                            .entry(phase.name().into())
                            .or_default()
                            .push(u64::try_from(time.as_nanos()).unwrap());
                    }
                }
                for phase in OpenFxChildRenderPhase::ALL {
                    if let Some(time) = native.elapsed_ns(phase) {
                        phases.entry(format!("child_{}", phase.name())).or_default().push(time);
                    }
                }
                for phase in OpenFxNativeRenderPhase::ALL {
                    if let Some(time) = native.native_elapsed_ns(phase) {
                        phases.entry(format!("native_{}", phase.name())).or_default().push(time);
                    }
                }
                if let Some(time) = native.output_clear_ns() {
                    phases.entry("native_output_clear_nested".into()).or_default().push(time);
                }
                let host_ns =
                    u64::try_from(diagnostic.owned_invocation_elapsed.unwrap().as_nanos()).unwrap();
                for (phase, time_ns) in graph_phases {
                    phases.entry(phase.into()).or_default().push(time_ns);
                }
                phases.entry("complete_image_host".into()).or_default().push(host_ns);
                phases
                    .entry("graph_outside_image_host".into())
                    .or_default()
                    .push(elapsed - host_ns);
            }
            let mut receipts = feedback.iter();
            let receipt = receipts.next().expect("one native Preview invocation");
            assert!(receipts.next().is_none());
            assert_eq!(receipt.occurrence_id(), occurrence);
            assert_eq!(receipt.retention, EffectProcessorRetention::Retained);
            assert!(matches!(
                receipt.feedback.origin,
                EffectProcessorExecutionOrigin::SupervisedChild { .. }
            ));
            let owner = (
                receipt.feedback.owner,
                receipt.feedback.origin,
                receipt.feedback.snapshot.native_owner(),
            );
            let invocation = receipt.feedback.snapshot.invocation();
            if let Some((old_owner, old_invocation)) = previous.replace((owner, invocation)) {
                assert_eq!(owner, old_owner, "each arm must retain its native owner");
                assert!(
                    invocation > old_invocation,
                    "graph output must reflect fresh native work"
                );
            }

            verify_pixels(&output, frame, "Preview");
            if frame >= warmup {
                samples.push(elapsed);
            }
        }
        samples.sort_unstable();
        let percentile = |p: usize| samples[(samples.len() * p).div_ceil(100) - 1];
        let phase_medians: BTreeMap<_, _> = phases
            .into_iter()
            .map(|(phase, mut values)| {
                values.sort_unstable();
                (phase, values[values.len().div_ceil(2) - 1])
            })
            .collect();
        println!(
            "{}",
            serde_json::json!({
                "gate": "openfx_basic_preview_working_graph",
                "debug_assertions": cfg!(debug_assertions),
                "resource_class": tier.map_or("fixture", |(name, _)| name),
                "effect_working_bytes": effect_session.max_working_bytes,
                "phase_p50_ns": phase_medians,
                "workers_granted": workers, "width": width, "height": height, "fps": 60,
                "warmup_excluded": warmup, "samples": samples.len(),
                "p50_ns": percentile(50), "p95_ns": percentile(95), "max_ns": samples.last(),
            })
        );
    }
    if let Some(resources) = resources {
        let state = crate::app::AppState::new();
        let frame = u32::from(vary_output);
        let frame_index = i64::from(frame);
        let snapshot = crate::app::exporting::capture_timeline_export_snapshot(
            &state,
            sequence,
            Vec::new(),
            mondrian_export::preset::TimelineExportRange::WorkArea {
                start_frame: frame_index,
                end_frame_exclusive: frame_index + 1,
            },
            false,
        )
        .expect("capture the authored Basic timeline");
        if publish_exr {
            qualify_basic_published_exr(
                snapshot,
                resources.export.resource_policy,
                resolution,
                reference,
                |pixel| expected_pixel(pixel, frame),
            );
        } else {
            let output = mondrian_export::queue::export_ordered_working_frame_validation(
                &snapshot,
                frame_index,
                resolution,
                resources.export.resource_policy,
            )
            .expect("full-resolution Export frame under the matching policy");
            verify_pixels(&output, frame, "Export");
            println!(
                "Basic Export working pixels verified at {width}x{height}, CPU grant {} bytes",
                resources.export.resource_policy.effect_working_bytes,
            );
        }
    }
}

fn qualify_basic_published_exr(
    snapshot: mondrian_export::preset::TimelineExportSnapshot,
    mut policy: mondrian_export::queue::ExportExecutionResourcePolicy,
    resolution: Resolution,
    reference: &WorkingRgbaF32Frame,
    expected_pixel: impl Fn([f32; 4]) -> [f32; 4],
) {
    use mondrian_core::ColorSpace;
    use mondrian_export::preset::{
        ExportColorTarget, ExportConfig, ExportOutputPolicy, ExportPreset, ExportSmartRenderPolicy,
    };
    use mondrian_export::queue::{ExportPublicationState, JobStatus, RenderJob, RenderQueue};

    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("basic.exrseq");
    let frame_rate = snapshot.sequence.settings.frame_rate;
    let color_space = match snapshot.sequence.settings.color.working_color_space {
        WorkingColorSpace::LinearRec709 => ColorSpace::LinearRec709,
        WorkingColorSpace::LinearRec2020 => ColorSpace::LinearRec2020,
        WorkingColorSpace::LinearP3D65 => ColorSpace::LinearP3D65,
        WorkingColorSpace::AcesCg => ColorSpace::AcesCg,
    };
    let mut preset = ExportPreset::open_exr_float_sequence();
    preset.color_target = ExportColorTarget::Colorimetric(color_space);
    let queue = RenderQueue::new();
    policy.opportunistic_gpu_acceleration = false;
    queue.set_resource_policy(policy);
    let id = queue
        .enqueue(RenderJob::new(ExportConfig {
            preset,
            timeline: Box::new(snapshot),
            output_path: output.clone(),
            output_policy: ExportOutputPolicy::CreateNew,
            smart_render: ExportSmartRenderPolicy::Disabled,
            broadcast_qc: None,
            regulatory_pse: None,
            frozen_ancillary: None,
            approved_bmx: None,
        }))
        .expect("admit the authored Basic timeline");
    let deadline = Instant::now() + Duration::from_secs(120);
    let job = loop {
        let job = queue.list_jobs().into_iter().find(|job| job.id == id).unwrap();
        if job.status.is_terminal() {
            break job;
        }
        assert!(
            Instant::now() < deadline,
            "Basic EXR publication did not settle: {job:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(matches!(job.status, JobStatus::Completed), "{job:?}");
    assert_eq!(job.publication, ExportPublicationState::Published);
    assert!(job.artifact_publication.is_some());
    let settled = queue.shutdown_and_wait(Duration::from_secs(2));
    assert!(settled.all_resources_released(), "{settled:?}");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);

    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(output.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["width"], resolution.width);
    assert_eq!(manifest["height"], resolution.height);
    assert_eq!(
        manifest["frame_rate"],
        serde_json::to_value(frame_rate).unwrap()
    );
    assert_eq!(
        manifest["color_space"],
        serde_json::to_value(color_space).unwrap()
    );
    assert_eq!(manifest["output_pixel_format"], "gbrapf32le");
    let [frame] = manifest["frames"].as_array().unwrap().as_slice() else {
        panic!("expected one published Basic frame");
    };
    let file = output.join(frame["file_name"].as_str().unwrap());
    let decoded = exr::prelude::read_all_flat_layers_from_file(file).unwrap();
    let [layer] = decoded.layer_data.as_slice() else {
        panic!("expected one EXR layer");
    };
    assert_eq!(
        (layer.size.width(), layer.size.height()),
        (resolution.width as usize, resolution.height as usize)
    );
    assert_eq!(layer.channel_data.list.len(), 4);
    for (lane, name) in ["R", "G", "B", "A"].into_iter().enumerate() {
        let channel = layer
            .channel_data
            .list
            .iter()
            .find(|channel| channel.name.to_string() == name)
            .expect("required EXR channel");
        let exr::image::FlatSamples::F32(samples) = &channel.sample_data else {
            panic!("expected Float32 EXR channel {name}");
        };
        assert_eq!(samples.len(), reference.data.len());
        for (index, (&sample, &input)) in samples.iter().zip(&reference.data).enumerate() {
            let expected = expected_pixel(input)[lane];
            assert!(
                (sample - expected).abs() < 1e-6,
                "Basic EXR channel {name}, pixel {index}: {sample} != {expected}"
            );
        }
    }
    println!(
        "Basic published Float32 EXR pixels verified at {}x{}",
        resolution.width, resolution.height
    );
}
