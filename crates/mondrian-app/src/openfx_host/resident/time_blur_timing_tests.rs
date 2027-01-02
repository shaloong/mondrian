//! Resident Product IPC timing with immutable, already-resolved fixture pixels.

use super::*;
use mondrian_core::{ColorFrameAlpha, ImageSampling, SampleAspectRatio};
use mondrian_effects::{
    EffectColorDomain, EffectFrameExtent, EffectValueFormat, EffectWorkingPrecision,
};

#[test]
#[ignore = "requires the normal Product worker and published OpenFX-Misc TimeBlur 1.0"]
fn published_time_blur_resident_720p_measures_contiguous_frames() {
    measure_contiguous_frames(1280, 720, 4, Delivery::PreSupplied);
}

#[test]
#[ignore = "requires the normal Product worker and published OpenFX-Misc TimeBlur 1.0"]
fn published_time_blur_resident_720p_measures_on_demand_frames() {
    measure_contiguous_frames(1280, 720, 4, Delivery::OnDemand);
    if cfg!(target_os = "macos") {
        measure_contiguous_frames(1280, 720, 4, Delivery::ReferencedOnDemand);
    }
}

#[test]
#[ignore = "requires the normal Product worker and published OpenFX-Misc TimeBlur 1.0"]
fn published_time_blur_resident_160x90_measures_first_historical_source() {
    measure_contiguous_frames(160, 90, 4, Delivery::OnDemand);
}

#[test]
#[ignore = "requires the normal Product worker and published OpenFX-Misc TimeBlur 1.0"]
fn published_time_blur_resident_unmetered_accumulator_control() {
    measure_accumulator(Delivery::OnDemand);
}

#[test]
#[ignore = "requires the normal Product worker and published OpenFX-Misc TimeBlur 1.0"]
fn published_time_blur_resident_meters_accumulator_during_source_fetch() {
    measure_accumulator(Delivery::MeteredOnDemand);
}

#[test]
#[ignore = "requires the normal Product worker and published OpenFX-Misc TimeBlur 1.0"]
fn published_time_blur_resident_complete_source_loans_preserve_each_frame() {
    // Same four-sample shutter and changing Float32 pixels, at three Viewer
    // sizes. Measure only the effect of keeping the Source backing available.
    for (width, height) in [(320, 180), (640, 360), (1280, 720)] {
        for retain in [false, true] {
            measure_contiguous_frames(width, height, 4, Delivery::Complete { retain });
        }
    }
}

enum Delivery {
    PreSupplied,
    OnDemand,
    ReferencedOnDemand,
    MeteredOnDemand,
    Complete { retain: bool },
}

fn measure_accumulator(delivery: Delivery) {
    // Both arms must cross the published plug-in's four-input chunk limit.
    measure_contiguous_frames(160, 90, 8, delivery);
}

struct HistoricalOwner<'a> {
    times: &'a [f64],
    history: &'a mut [Option<EffectFloatFrame>],
    extent: EffectFrameExtent,
    memory_limit: usize,
    rod: source_input::InputBounds,
    canonical_rod: [f64; 4],
    first_source: Option<Instant>,
    requests: usize,
    metered_suite: Option<usize>,
    suite_grew: bool,
    scratch: Option<image_scratch::OpenFxImageScratch>,
    reference: Option<std::sync::Arc<crate::openfx_adapter::BinaryReference>>,
}

impl source_input::RenderOwner for HistoricalOwner<'_> {
    fn observe(
        &mut self,
        _: OpenFxRenderObservation<'_>,
    ) -> Result<mondrian_effects::EffectProcessorQuestionState, OpenFxHostError> {
        Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
    }

    fn acquire_memory(&mut self, bytes: usize) -> Result<bool, OpenFxHostError> {
        Ok(bytes <= self.memory_limit.saturating_sub(self.metered_suite.unwrap_or(0)))
    }

    fn meters_suite_memory(&self) -> bool {
        self.metered_suite.is_some()
    }

    fn image_scratch(&self) -> Option<image_scratch::OpenFxImageScratch> {
        self.scratch.clone()
    }

    fn binary_reference(&self) -> Option<std::sync::Arc<crate::openfx_adapter::BinaryReference>> {
        self.reference.clone()
    }

    fn acquire_suite_growth(
        &mut self,
        growth: usize,
        required: usize,
    ) -> Result<bool, OpenFxHostError> {
        if !self.acquire_memory(required)? {
            return Ok(false);
        }
        *self.metered_suite.as_mut().expect("managed accumulator") += growth;
        self.suite_grew = true;
        Ok(true)
    }

    fn resolves_input(&self) -> bool {
        true
    }

    fn resolve_geometry(
        &mut self,
        request: source_input::InputRequest,
    ) -> Result<source_input::InputGeometry, OpenFxHostError> {
        source_input::InputGeometry::from_raster(
            request.time,
            0,
            0,
            self.extent,
            ImageSampling::UNIT_SQUARE,
        )
    }

    fn resolve_input(
        &mut self,
        request: source_input::InputRequest,
    ) -> Result<source_input::ResolvedInput, OpenFxHostError> {
        if self.meters_suite_memory() {
            assert!(
                self.suite_grew,
                "the accumulator is admitted before pixel delivery"
            );
        }
        self.first_source.get_or_insert_with(Instant::now);
        self.requests += 1;
        let index = self
            .times
            .iter()
            .position(|time| *time == request.time)
            .expect("TimeBlur requested a declared historical time");
        // Keep fixture generation and an extra raster clone outside the comparison.
        let frame = self.history[index].take().expect("one delivery per historical time");
        let bytes = frame.retained_bytes();
        assert!(self.acquire_memory(request.held_native_bytes + bytes)?);
        source_input::ResolvedInput::from_frame(frame, [0, 0], self.rod, self.canonical_rod)
    }
}

fn measure_contiguous_frames(width: u32, height: u32, divisions: i32, delivery: Delivery) {
    let on_demand = !matches!(delivery, Delivery::PreSupplied);
    let meter_suite = matches!(delivery, Delivery::MeteredOnDemand);
    let complete = matches!(delivery, Delivery::Complete { .. });
    let retain = matches!(delivery, Delivery::Complete { retain: true });
    let scratch = image_scratch::OpenFxImageScratch::default();
    let helper = PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").expect("normal Product worker"),
    );
    let binary = PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_INVERT_BINARY").expect("published TimeBlur binary"),
    );
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    // Supply the optional capacity separately from the identical pixel grant.
    let reference = matches!(delivery, Delivery::ReferencedOnDemand).then(|| {
        let len = usize::try_from(inspection.binary_path.metadata().unwrap().len()).unwrap();
        std::sync::Arc::new(crate::openfx_adapter::BinaryReference::new(
            inspection.binary_content(),
            len,
        ))
    });
    let plugin = inspection
        .plugins
        .iter()
        .find(|plugin| plugin.identifier == "net.sf.openfx.TimeBlur")
        .expect("published TimeBlur descriptor");
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    let extent = EffectFrameExtent::new(width, height);
    let geometry = EffectProjectGeometry::new(width, height, SampleAspectRatio::SQUARE).unwrap();
    let rod = source_input::InputBounds::from_extent(0, 0, extent).unwrap();
    let canonical_rod = [0.0, 0.0, f64::from(width), f64::from(height)];
    let workers = 4;
    let started = Instant::now();
    let startup = OpenFxFilterSession::launch_selected_for_render(
        crate::openfx_host::OpenFxSessionRequest {
            helper: &helper,
            inspection: &inspection,
            plugin,
            width,
            height,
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
            callback_workers: workers,
            parameter_bytes_support: OpenFxBytesSupport::Disabled,
            opencl_device: None,
        },
        None,
        &mut || Ok(()),
    )
    .unwrap();
    let OpenFxStartup::Ready(mut session) = startup.advance(None, &mut || Ok(())).unwrap() else {
        panic!("startup did not produce a Ready worker");
    };
    let startup = started.elapsed();
    let pid = session.worker_process_id();
    let parameters = [
        ("division", OpenFxParameterValue::Integer(divisions)),
        ("shutter", OpenFxParameterValue::Double(1.0)),
        ("shutterOffset", OpenFxParameterValue::Choice(0)),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), OpenFxParameterBinding::constant(value)))
    .collect();
    let frame_at = |time: f64| {
        EffectFloatFrame::from_pixels(
            extent,
            format,
            ImageSampling::UNIT_SQUARE,
            (0..width * height)
                .map(|index| {
                    let base = (index % 16) as f32 / 16.0;
                    [
                        base + time as f32,
                        -base - 2.0 * time as f32,
                        4.0 * base + (time * time) as f32,
                        1.0,
                    ]
                })
                .collect(),
        )
        .unwrap()
    };
    let measure_phases =
        on_demand || std::env::var_os("MONDRIAN_TIME_BLUR_RESIDENT_PHASES").is_some();
    let mut elapsed = Vec::with_capacity(15);
    let mut previous = None;
    for index in 0..15 {
        let time = f64::from(2 + index);
        let current = frame_at(time);
        let samples: Vec<_> = (0..divisions)
            .map(|index| time - 0.5 + f64::from(index) / f64::from(divisions))
            .collect();
        let times: Vec<_> = samples.iter().copied().filter(|sample| *sample != time).collect();
        let mut history: Vec<_> = times.iter().map(|&time| Some(frame_at(time))).collect();
        let sources: Vec<_> = times
            .iter()
            .zip(&history)
            .map(|(&time, frame)| source_frames::SourceFrame {
                time,
                x: 0,
                y: 0,
                frame: frame.as_ref().unwrap().view(),
                rod,
                canonical_rod,
            })
            .collect();
        let timing = OpenFxRenderTiming {
            frame: time,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 20.0,
        };
        let mut diagnostic = OpenFxRenderDiagnostic::default();
        let measure_frame = measure_phases && index >= 3;
        // Keep the same per-sample allowance as the four-division gate,
        // including the graph pixels, mapped delivery and native raster.
        let memory_limit = current.retained_bytes() * samples.len() * 3;
        let raster_bytes = std::mem::size_of_val(current.pixels());
        let mut memory = |bytes| Ok(bytes <= memory_limit);
        let mut observe = |_: OpenFxRenderObservation<'_>| {
            Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
        };
        let started = Instant::now();
        let mut first_source_ns = None;
        let rendered = if on_demand {
            let image;
            let input = if complete {
                let support = mondrian_effects::EffectImageSupport::rectangular_raster(
                    extent,
                    [0, 0],
                    extent,
                    ImageSampling::UNIT_SQUARE,
                )
                .unwrap();
                image = mondrian_effects::EffectFloatImage::from_frame(current, [0, 0])
                    .unwrap()
                    .with_support(support)
                    .unwrap();
                EffectFloatImageInput::Complete(image.view())
            } else {
                EffectFloatImageInput::Viewport(&current)
            };
            let request = FrameRequest::processor_image(
                Some(input),
                extent,
                format,
                ImageSampling::UNIT_SQUARE,
                None,
            );
            let mut owner = HistoricalOwner {
                times: &times,
                history: &mut history,
                extent,
                memory_limit: memory_limit - scratch.retained_bytes(),
                scratch: retain.then(|| scratch.start_action(memory_limit)),
                reference: reference.clone(),
                rod,
                canonical_rod,
                first_source: None,
                requests: 0,
                metered_suite: meter_suite.then(|| session.retained_suite_memory_bytes()),
                suite_grew: false,
            };
            let output = session
                .render_owned(
                    &timing,
                    &parameters,
                    request,
                    None,
                    RenderObservation {
                        owner: &mut owner,
                        gui: mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                        probe: &mut diagnostic,
                    },
                    reserve_native_output,
                )
                .unwrap();
            assert_eq!(owner.requests, times.len());
            // Geometry and borrowed requests may bypass the pixel producer.
            assert!(diagnostic.input_service_calls >= owner.requests);
            if complete {
                // Fileports remain invocation-local on macOS. Elsewhere the
                // current image overlaps all three historical pixel loans.
                let reusable = retain && !cfg!(target_os = "macos");
                let retained = if reusable {
                    samples.len() * raster_bytes
                } else {
                    0
                };
                assert_eq!(scratch.retained_bytes(), retained);
                assert_eq!(
                    diagnostic.current_source_backing_reused,
                    reusable && index > 0
                );
            }
            if let Some(granted) = owner.metered_suite {
                assert!(owner.suite_grew && session.retained_suite_memory_bytes() < granted);
            }
            let commit = diagnostic.committed_at.expect("request committed before source");
            let source = owner.first_source.expect("native historical Source callback");
            assert!(source >= commit);
            first_source_ns = Some(source.duration_since(commit).as_nanos());
            Ok(output)
        } else if measure_frame {
            session.render_owned(
                &timing,
                &parameters,
                FrameRequest { sources: &sources, ..FrameRequest::image(&current) },
                None,
                RenderObservation {
                    owner: &mut source_input::ClosureOwner {
                        observe: &mut observe,
                        memory: &mut memory,
                    },
                    gui: mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                    probe: &mut diagnostic,
                },
                reserve_native_output,
            )
        } else {
            session.render_observed_with_sources(
                &timing,
                &parameters,
                &current,
                &sources,
                None,
                mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                &mut memory,
                &mut observe,
            )
        }
        .unwrap();
        elapsed.push(started.elapsed().as_secs_f64() * 1000.0);
        if measure_frame {
            if let Some(first_source_ns) = first_source_ns {
                let child = diagnostic.child.expect("matching child timing");
                println!(
                    "TimeBlur first source frame={index} commit_to_source={first_source_ns} parent_identity={} child_admission={} child_identity={} child_parameters={} native_dispatch={} plugin_render_inclusive={}",
                    diagnostic.elapsed(OpenFxRenderPhase::IdentityBefore).unwrap().as_nanos(),
                    child.elapsed_ns(OpenFxChildRenderPhase::RequestAdmission).unwrap(),
                    child.elapsed_ns(OpenFxChildRenderPhase::BinaryIdentity).unwrap(),
                    child.elapsed_ns(OpenFxChildRenderPhase::ParameterArena).unwrap(),
                    child.elapsed_ns(OpenFxChildRenderPhase::NativeDispatch).unwrap(),
                    child.native_elapsed_ns(OpenFxNativeRenderPhase::PluginRender).unwrap(),
                );
            }
            // A complete current image is staged before dispatch even when
            // history is fetched on demand. A viewport uses the input slot.
            let stages_source =
                matches!(delivery, Delivery::PreSupplied | Delivery::Complete { .. });
            print_resident_phases(index, &diagnostic, stages_source);
        }

        let mean = (samples.iter().sum::<f64>() / f64::from(divisions)) as f32;
        let square_mean = (samples.iter().map(|sample| sample * sample).sum::<f64>()
            / f64::from(divisions)) as f32;
        assert_eq!(rendered.extent(), extent);
        for (index, pixel) in rendered.pixels().iter().enumerate() {
            let base = (index % 16) as f32 / 16.0;
            assert_eq!(
                *pixel,
                [
                    base + mean,
                    -base - 2.0 * mean,
                    4.0 * base + square_mean,
                    1.0
                ],
                "frame {time}, pixel {index}"
            );
        }
        let snapshot = session
            .take_feedback()
            .expect("each invocation reports native identity")
            .snapshot;
        assert_eq!(session.worker_process_id(), pid);
        if let Some(commit_to_source) = first_source_ns {
            // The on-demand path already collects this report, including the
            // first three frames excluded from the steady-state distribution.
            let child = diagnostic.child.expect("correlated on-demand render");
            assert_eq!(child.invocation(), snapshot.invocation());
            assert!(!child.counter_overflowed());
            let create = child.elapsed_ns(OpenFxChildRenderPhase::NativeCreate);
            assert_eq!(
                create.is_some(),
                previous.is_none(),
                "unexpected native lifetime at frame {index}"
            );
            if let Some(create) = create {
                let dispatch = child.elapsed_ns(OpenFxChildRenderPhase::NativeDispatch).unwrap();
                let plugin =
                    child.native_elapsed_ns(OpenFxNativeRenderPhase::PluginRender).unwrap();
                println!(
                    "TimeBlur cold {width}x{height} complete={complete} retain={retain} native_create_ns={create} commit_to_source_ns={commit_to_source} native_dispatch_ns={dispatch} plugin_render_inclusive_ns={plugin}"
                );
            }
        }
        if let Some((owner, invocation)) = previous {
            assert_eq!(snapshot.native_owner(), owner);
            assert_eq!(snapshot.invocation(), invocation + 1);
        }
        previous = Some((snapshot.native_owner(), snapshot.invocation()));
    }
    session.shutdown().expect("resident worker settles");
    if let Some(reference) = reference {
        assert!(reference.is_populated());
    }
    let retained = scratch.retained_bytes();
    assert_eq!(scratch.release_idle(), retained);
    let mut steady = elapsed[3..].to_vec();
    steady.sort_by(f64::total_cmp);
    let delivery = match delivery {
        Delivery::PreSupplied => "pre-supplied",
        Delivery::OnDemand | Delivery::MeteredOnDemand => "on-demand",
        Delivery::ReferencedOnDemand => "on-demand-reference",
        Delivery::Complete { retain: false } => "complete-fresh",
        Delivery::Complete { retain: true } => "complete-retained",
    };
    println!(
        "TimeBlur resident {width}x{height} delivery={delivery} workers={workers} startup={:.3}ms first={:.3}ms steady n={} min={:.3}ms median={:.3}ms max={:.3}ms divisions={divisions} meter_suite={meter_suite}",
        startup.as_secs_f64() * 1000.0, elapsed[0], steady.len(), steady[0],
        (steady[steady.len() / 2 - 1] + steady[steady.len() / 2]) / 2.0,
        steady.last().unwrap(),
    );
}

fn print_resident_phases(index: i32, report: &OpenFxRenderDiagnostic, stages_source: bool) {
    use OpenFxRenderPhase::*;
    assert!(report.request_committed && !report.counter_overflowed);
    let child = report.child.expect("the original child returned its correlated report");
    assert!(!child.counter_overflowed());
    assert!(child.elapsed_ns(OpenFxChildRenderPhase::NativeCreate).is_none());
    let parent = |phase| report.elapsed(phase).expect("completed parent phase").as_nanos();
    let child_duration = |phase| child.elapsed_ns(phase).expect("completed child phase");
    let native = |phase| child.native_elapsed_ns(phase).expect("completed native phase");
    let source_staging = report.elapsed(SourceStaging);
    assert_eq!(source_staging.is_some(), stages_source);
    let service = report.input_service_elapsed.as_nanos();
    let remaining = parent(AwaitCompletion)
        .checked_sub(service)
        .expect("serial input service is contained in the parent wait");
    println!(
        "TimeBlur resident wait frame={index} input_calls={} input_service={service} await_excluding_service={remaining} child_dispatch={}",
        report.input_service_calls,
        child.dispatch_elapsed_ns().expect("complete child dispatch"),
    );
    println!(
        "TimeBlur resident phases frame={index} source={} id_before={} input_copy={} await={} id_after={} output_copy={} output_admission={} child_admission={} child_id={} child_parameters={} native_dispatch={} child_terminal={} plugin_render={} native_output_validation={} idle_wait_requested={} idle_wait_elapsed={} output_pages={}",
        source_staging.unwrap_or_default().as_nanos(),
        parent(IdentityBefore), parent(InputCopy), parent(AwaitCompletion),
        parent(IdentityAfter), parent(OutputCopy), parent(OutputAdmission),
        child_duration(OpenFxChildRenderPhase::RequestAdmission),
        child_duration(OpenFxChildRenderPhase::BinaryIdentity),
        child_duration(OpenFxChildRenderPhase::ParameterArena),
        child_duration(OpenFxChildRenderPhase::NativeDispatch),
        child_duration(OpenFxChildRenderPhase::TerminalPreparation),
        native(OpenFxNativeRenderPhase::PluginRender),
        native(OpenFxNativeRenderPhase::OutputValidation),
        report.idle_sleep_requested.as_nanos(),
        report.idle_sleep_elapsed.as_nanos(),
        report.output_page_preparation_elapsed.as_nanos(),
    );
}
