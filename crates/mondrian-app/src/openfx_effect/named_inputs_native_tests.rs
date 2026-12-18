//! Actual factory, original Core owner/bank, current Product worker and an
//! independent native plugin, including the original visual program's frozen
//! registered definition. Full ordered Timeline/Catalog consumers remain open.
use super::*;
use mondrian_core::{ColorFrameAlpha, ImageSampling, Rational, SampleAspectRatio, TimelineTime};
use mondrian_effects::*;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Mutex,
};

const WIDTH: u32 = 4;
const HEIGHT: u32 = 2;
const RATE: Rational = Rational::new(16, 1);
const CURRENT: f64 = 1.25;

fn format(alpha: ColorFrameAlpha) -> EffectValueFormat {
    EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        alpha,
    )
}

fn fixture_time(native: f64) -> TimelineTime {
    // All calibration instants are exact quarter frames on an explicit clock.
    assert_eq!((native * 4.).fract(), 0.);
    TimelineTime::new((native * 4.) as i64 * RATE.den, 4 * RATE.num).unwrap()
}

fn image(slot: u16, time: TimelineTime) -> EffectProcessorInputImage {
    let (extent, origin, par, alpha) = match slot {
        0 => (
            EffectFrameExtent::new(3, 2),
            [-1, 0],
            SampleAspectRatio::new(3, 2).unwrap(),
            ColorFrameAlpha::StraightCoverage,
        ),
        1 => (
            EffectFrameExtent::new(2, 3),
            [1, 0],
            SampleAspectRatio::SQUARE,
            ColorFrameAlpha::Opaque,
        ),
        _ => panic!("undeclared input"),
    };
    let sampling = ImageSampling::new(par, [Rational::new(1, 1); 2]).unwrap();
    EffectProcessorInputImage {
        support: mondrian_effects::EffectProcessorInputSupport::Raster,
        time,
        extent,
        origin,
        sampling,
        format: format(alpha),
        roi: extent.full_frame_roi(),
    }
}

fn pixel(slot: u16, time: TimelineTime, index: u32) -> [f32; 4] {
    let value = (time.to_f64() * RATE.to_f64()) as f32 + index as f32 / 8.;
    if slot == 0 {
        [-2. - value, 4. + value, 0.25, 0.25 + index as f32 / 32.]
    } else {
        [8. + value, -1. - value / 8., 2., 1.]
    }
}

#[derive(Default)]
struct Facts {
    requests: Mutex<Vec<(u16, TimelineTime, bool)>>,
    deliveries: AtomicUsize,
    fail: AtomicBool,
    cancel: AtomicBool,
    stopped: AtomicBool,
    absent_history: bool,
    initial_absent: bool,
    forbid_current_pixels: AtomicBool,
}

struct Pixels {
    image: EffectProcessorInputImage,
    pixels: Vec<[f32; 4]>,
    facts: Arc<Facts>,
}

impl EffectProcessorInputWork for Pixels {
    fn image(&self) -> EffectProcessorInputImage {
        self.image
    }
    fn retained_source_bytes(&self) -> usize {
        self.pixels.capacity() * std::mem::size_of::<[f32; 4]>()
    }
    fn execute(
        self: Box<Self>,
        _: &mut EffectProcessorResources<'_>,
        _: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectFrameTileF32, EffectTemporalExecutionError> {
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        self.facts.deliveries.fetch_add(1, Ordering::SeqCst);
        EffectFrameTileF32::new_with_format(
            self.image.time,
            self.image.extent,
            self.image.sampling,
            self.image.roi,
            0,
            self.image.format,
            self.pixels,
        )
        .map_err(Into::into)
    }
}

struct Source<'a> {
    binding: &'a EffectProcessorNamedInputBinding,
    facts: &'a Arc<Facts>,
    thread: std::thread::ThreadId,
}

impl EffectProcessorInputService for Source<'_> {
    fn prepare_input(
        &mut self,
        _: &CompiledEffectStageBinding,
        _: EffectProcessorInputRequest,
        _: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        _: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        panic!("Transition must never request a Clip prefix")
    }
    fn prepare_named_input(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        slot: u16,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        assert_eq!(
            std::thread::current().id(),
            self.thread,
            "graph work stays on the original owner"
        );
        assert!(binding.shares_origin(self.binding));
        assert_eq!(binding.clock(), EffectProcessorInputClock::Sequence);
        assert_eq!(request.frame_extent, EffectFrameExtent::new(WIDTH, HEIGHT));
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        // Geometry requests demand no pixels; neither current input nor the
        // other clip may substitute for this selected historical value.
        let metadata = matches!(request.region, EffectProcessorInputRegion::PixelBounds { min, max } if min == max);
        self.facts.requests.lock().unwrap().push((slot, request.time, metadata));
        if !metadata
            && request.time == fixture_time(CURRENT)
            && self.facts.forbid_current_pixels.load(Ordering::SeqCst)
        {
            return Err(EffectExecutionError::InputUnavailable {
                reason: "unrequested current pixels must not be staged for metadata".into(),
            }
            .into());
        }
        if self.facts.initial_absent && request.time == fixture_time(CURRENT) {
            let selected = image(slot, request.time);
            return Ok(PreparedEffectProcessorInput::Absent {
                time: request.time,
                representation: Some((selected.format, selected.sampling)),
            });
        }
        // Resolve the known hole before the fixture's fallible real-image reads.
        if self.facts.absent_history && request.time == fixture_time(-0.5) {
            let selected = image(slot, request.time);
            assert_eq!(
                request.sampling, selected.sampling,
                "native port sampling reaches absence preparation"
            );
            let alpha = match selected.format.alpha() {
                ColorFrameAlpha::StraightCoverage => ColorFrameAlpha::StraightFloat,
                alpha => alpha,
            };
            assert_eq!(
                request.format,
                selected.format.with_alpha(alpha),
                "native port representation reaches absence preparation"
            );
            return Ok(PreparedEffectProcessorInput::Absent {
                time: request.time,
                representation: None,
            });
        }
        if slot == 1 && request.time < TimelineTime::ZERO {
            if self.facts.cancel.load(Ordering::SeqCst) {
                self.facts.stopped.store(true, Ordering::SeqCst);
                return Err(EffectTemporalExecutionError::Canceled);
            }
            if self.facts.fail.load(Ordering::SeqCst) {
                return Err(EffectExecutionError::InputUnavailable {
                    reason: "selected upstream source failed".into(),
                }
                .into());
            }
        }
        // Admit the finite calibration source and Work before allocation. This
        // is a test input producer, not a second application executor/cache.
        let (w, h) = if slot == 0 { (3, 2) } else { (2, 3) };
        admit((w * h) * std::mem::size_of::<[f32; 4]>() + std::mem::size_of::<Pixels>())?;
        let mut image = image(slot, request.time);
        image.roi = request.region.pixel_roi(image.extent, image.origin)?;
        let mut pixels = Vec::with_capacity((image.roi.width() * image.roi.height()) as usize);
        for y in image.roi.y()..image.roi.y() + image.roi.height() {
            for x in image.roi.x()..image.roi.x() + image.roi.width() {
                pixels.push(pixel(slot, request.time, y * image.extent.width() + x));
            }
        }
        PreparedEffectProcessorInput::from_work(
            Pixels { image, pixels, facts: self.facts.clone() },
            admit,
        )
    }
}

fn expected(progress: f32, offset: f64, roi: bool, same_history: bool) -> Vec<[f32; 4]> {
    let sample = |slot, native_time, x: u32, row: u32| {
        let time = fixture_time(native_time);
        let image = image(slot, time);
        let cx = f64::from(x) + 0.5;
        let cy = f64::from(HEIGHT - row) - 0.5;
        let par = image.sampling.sample_aspect_ratio().to_f64();
        let sx = (cx / par).floor() as i32;
        let sy = cy.floor() as i32;
        if roi {
            // ROI selects the enclosing input pixel rectangle, not canonical
            // sample centers. For PAR=3/2, canonical [0,2) needs pixels [0,2):
            // the second pixel also covers the Output sample centered at 2.5.
            let (left, right): (f64, f64) = if slot == 0 { (0., 2.) } else { (2., 4.) };
            if sx < (left / par).floor() as i32
                || sx >= (right / par).ceil() as i32
                || !(0..2).contains(&sy)
            {
                return [0.; 4];
            }
        }
        let native_y = HEIGHT as i32 - image.origin[1] - image.extent.height() as i32;
        if sx < image.origin[0]
            || sx >= image.origin[0] + image.extent.width() as i32
            || sy < native_y
            || sy >= native_y + image.extent.height() as i32
        {
            return [0.; 4];
        }
        let index = (native_y + image.extent.height() as i32 - 1 - sy) as u32
            * image.extent.width()
            + (sx - image.origin[0]) as u32;
        pixel(slot, time, index)
    };
    (0..WIDTH * HEIGHT)
        .map(|index| {
            let a = sample(0, CURRENT + offset, index % WIDTH, index / WIDTH);
            let to_time = if same_history {
                CURRENT + offset
            } else {
                CURRENT - offset
            };
            let b = sample(1, to_time, index % WIDTH, index / WIDTH);
            std::array::from_fn(|lane| {
                ((1. - f64::from(progress)) * f64::from(a[lane])
                    + f64::from(progress) * f64::from(b[lane])) as f32
            })
        })
        .collect()
}

#[test]
#[ignore = "requires owned TransitionProbe and same-source normal Product under native supervisor"]
fn normal_product_describes_transition_without_current_images() {
    const TEST: &str = "openfx_effect::named_inputs_native_tests::normal_product_describes_transition_without_current_images";
    if !crate::openfx_host::shared_frame_tests::qualification_child(
        TEST,
        &[("MONDRIAN_OPENFX_TRANSITION_MODE", "normal")],
    ) {
        return;
    }
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TRANSITION_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let plugin = inspection.unique_plugin("org.mondrian.fixture.transition").unwrap();
    let observed = observe_selected_openfx_with_checkpoint(
        &helper,
        &inspection,
        plugin,
        OpenFxContext::Transition,
        &mut || Ok(()),
    )
    .unwrap();
    assert!(observed.notices.complete && !observed.notices.fatal);
    assert_eq!(observed.notices.requested_plugin, *plugin);
    let description = observed.outcome.unwrap();
    assert_eq!(description.identifier, plugin.identifier);
    assert_eq!(description.label, "Transition input probe");
    assert_eq!(
        description.clips.iter().map(|clip| clip.name.as_str()).collect::<Vec<_>>(),
        ["SourceFrom", "SourceTo", "Output"],
        "same-source normal Product retains actual declaration order"
    );
    for clip in &description.clips {
        assert!(!clip.optional && !clip.is_mask);
        assert_eq!(clip.temporal_access, clip.name != "Output");
        assert_eq!(
            clip.supported_components,
            [crate::openfx_host::OpenFxClipComponent::Rgba]
        );
    }
    assert_eq!(description.parameters.len(), 2);
    let progress = description
        .parameters
        .iter()
        .find(|parameter| parameter.name == crate::openfx_host::OPENFX_TRANSITION_PROGRESS)
        .unwrap();
    assert!(matches!(
        progress.default_value,
        OpenFxParameterValue::Double(_)
    ));
    assert_eq!(progress.double_type, Some(OpenFxDoubleType::Plain));
    assert_eq!(progress.label, "Transition");
    assert_eq!(progress.numeric_channels.len(), 1);
    // These are the mandated progress bounds, independent of plugin defaults.
    assert_eq!(progress.numeric_channels[0].minimum, 0.);
    assert_eq!(progress.numeric_channels[0].maximum, 1.);
    assert!(description.parameters.iter().any(|parameter| {
        parameter.name == "SampleOffset"
            && matches!(parameter.default_value, OpenFxParameterValue::Double(_))
    }));
}

#[test]
#[ignore = "requires owned TransitionProbe and same-source normal Product under native supervisor"]
fn original_named_owner_runs_actual_native_inputs_and_recovers_after_source_failure_and_cancel() {
    const TEST: &str = "openfx_effect::named_inputs_native_tests::original_named_owner_runs_actual_native_inputs_and_recovers_after_source_failure_and_cancel";
    if crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        run(false, false);
    }
}

#[test]
#[ignore = "requires owned TransitionProbe ROI mode and same-source normal Product under native supervisor"]
fn declared_native_rois_preserve_each_named_inputs_own_domain() {
    const TEST: &str = "openfx_effect::named_inputs_native_tests::declared_native_rois_preserve_each_named_inputs_own_domain";
    if crate::openfx_host::shared_frame_tests::qualification_child(
        TEST,
        &[("MONDRIAN_OPENFX_TRANSITION_MODE", "roi")],
    ) {
        run(true, false);
    }
}

#[test]
#[ignore = "requires owned TransitionProbe same_history mode and current normal Product under native supervisor"]
fn equal_historical_time_inputs_keep_distinct_cache_entries_and_repeat_image_identity() {
    const TEST: &str = "openfx_effect::named_inputs_native_tests::equal_historical_time_inputs_keep_distinct_cache_entries_and_repeat_image_identity";
    if crate::openfx_host::shared_frame_tests::qualification_child(
        TEST,
        &[("MONDRIAN_OPENFX_TRANSITION_MODE", "same_history")],
    ) {
        run(false, true);
    }
}

#[test]
#[ignore = "requires owned TransitionProbe and same-source normal Product under native supervisor"]
fn registered_transition_compiles_original_author_state_and_preserves_native_owner() {
    const TEST: &str = "openfx_effect::named_inputs_native_tests::registered_transition_compiles_original_author_state_and_preserves_native_owner";
    if crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        assert_eq!(
            std::env::var("MONDRIAN_OPENFX_TRANSITION_MODE").unwrap(),
            "progress_queries",
            "the registered qualification must exercise the actual native temporal parameter suite"
        );
        run_case(false, false, true);
    }
}

fn run(roi: bool, same_history: bool) {
    run_case(roi, same_history, false);
}

#[test]
#[ignore = "requires owned TransitionProbe/current normal Product; named absence retains negotiated alpha/PAR"]
fn named_absence_retains_each_negotiated_port_and_original_owner() {
    const TEST: &str = "openfx_effect::named_inputs_native_tests::named_absence_retains_each_negotiated_port_and_original_owner";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    // This case owns one process and all its native descendants.
    unsafe {
        std::env::set_var("MONDRIAN_OPENFX_TRANSITION_MODE", "absent_history");
    }
    run_case(false, false, false);
}

#[test]
#[ignore = "requires owned TransitionProbe/current normal Product; initial absence keeps original port facts"]
fn initially_absent_named_inputs_keep_original_port_facts_and_fetch_history() {
    const TEST: &str = "openfx_effect::named_inputs_native_tests::initially_absent_named_inputs_keep_original_port_facts_and_fetch_history";
    if crate::openfx_host::shared_frame_tests::qualification_child(
        TEST,
        &[("MONDRIAN_OPENFX_TRANSITION_MODE", "temporal_rod")],
    ) {
        run_input_case(false, false, false, InitialInput::AbsentTemporal);
    }
}

#[test]
#[ignore = "requires owned TransitionProbe/current normal Product; default empty Transition RoD"]
fn initially_absent_named_inputs_preserve_default_empty_output_domain() {
    const TEST: &str = "openfx_effect::named_inputs_native_tests::initially_absent_named_inputs_preserve_default_empty_output_domain";
    if crate::openfx_host::shared_frame_tests::qualification_child(
        TEST,
        &[("MONDRIAN_OPENFX_TRANSITION_MODE", "normal")],
    ) {
        run_input_case(false, false, false, InitialInput::AbsentDefault);
    }
}

#[test]
#[ignore = "requires owned TransitionProbe/current normal Product; disjoint input ranges and temporal RoD"]
fn registered_transition_with_current_outside_both_input_ranges_fetches_history() {
    const TEST: &str = "openfx_effect::named_inputs_native_tests::registered_transition_with_current_outside_both_input_ranges_fetches_history";
    if crate::openfx_host::shared_frame_tests::qualification_child(
        TEST,
        &[("MONDRIAN_OPENFX_TRANSITION_MODE", "temporal_rod")],
    ) {
        run_input_case(false, false, true, InitialInput::OutsideRanges);
    }
}

#[test]
#[ignore = "requires owned TransitionProbe/current normal Product; actual producer beyond nominal FrameRange"]
fn registered_transition_resolves_real_images_outside_unchanged_nominal_ranges() {
    const TEST: &str = "openfx_effect::named_inputs_native_tests::registered_transition_resolves_real_images_outside_unchanged_nominal_ranges";
    if crate::openfx_host::shared_frame_tests::qualification_child(
        TEST,
        &[("MONDRIAN_OPENFX_TRANSITION_MODE", "advisory_range")],
    ) {
        run_input_case(false, false, true, InitialInput::OutsideNominal);
    }
}

#[test]
#[ignore = "requires the actual OpenFX helper and TransitionProbe"]
fn registered_frame_plan_runs_native_processing_with_original_schedule_timing() {
    const TEST: &str = "openfx_effect::named_inputs_native_tests::registered_frame_plan_runs_native_processing_with_original_schedule_timing";
    if crate::openfx_host::shared_frame_tests::qualification_child(
        TEST,
        &[("MONDRIAN_OPENFX_TRANSITION_MODE", "roi")],
    ) {
        run_input_case(true, false, true, InitialInput::FramePlan);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InitialInput {
    Image,
    AbsentTemporal,
    AbsentDefault,
    OutsideRanges,
    OutsideNominal,
    FramePlan,
}

fn run_case(roi: bool, same_history: bool, registered: bool) {
    run_input_case(roi, same_history, registered, InitialInput::Image);
}

fn run_input_case(roi: bool, same_history: bool, registered: bool, initial: InitialInput) {
    let frame_plan = initial == InitialInput::FramePlan;
    let initial_absent = matches!(
        initial,
        InitialInput::AbsentTemporal | InitialInput::AbsentDefault | InitialInput::OutsideRanges
    );
    let empty_output = initial == InitialInput::AbsentDefault;
    let outside_ranges = initial == InitialInput::OutsideRanges;
    let outside_nominal = initial == InitialInput::OutsideNominal;
    // Explicit half-open producer ranges. SourceFrom reads current + offset,
    // SourceTo current - offset; neither range contains the output's current.
    let input_ranges = if frame_plan {
        // Canonical complete-producer envelopes of this explicit two-Clip scene.
        [(0., 3.), (1., 5.)]
    } else if outside_ranges {
        [(2., 49.), (-16., 0.)]
    } else if outside_nominal {
        [(1., 2.); 2]
    } else {
        [(-16., 33.), (-24., 49.)]
    };
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TRANSITION_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let plugin = inspection.unique_plugin("org.mondrian.fixture.transition").unwrap().clone();
    let transition_id = mondrian_core::VideoTransitionId::new();
    let occurrence = transition_id.into();
    let recipe = Arc::new(OpenFxProcessorFactory {
        helper,
        inspection,
        plugin,
        context: OpenFxContext::Transition,
        frame_order: OpenFxFrameOrder::Independent,
        instance_policy: crate::openfx_host::OpenFxInstancePolicy::MULTI_INSTANCE_FIXTURE,
        backend: OpenFxRenderBackend::Cpu,
        parameter_bytes_support: OpenFxBytesSupport::Disabled,
        current_source_only: false,
        input_layout: crate::openfx_host::OpenFxInputLayout::for_context(OpenFxContext::Transition)
            .unwrap(),
    });
    let registration = registered.then(|| {
        let key =
            register_selected_openfx_transition(&recipe.helper, &recipe.inspection, &recipe.plugin)
                .unwrap();
        assert!(!effect_library_types().iter().any(|kind| kind.key() == key));
        let author = Arc::new(
            instantiate_video_transition_definition(
                &key,
                Some(EffectProjectGeometry::new(WIDTH, HEIGHT, SampleAspectRatio::SQUARE).unwrap()),
            )
            .unwrap(),
        );
        assert_eq!(
            author.properties.iter().count(),
            1,
            "host progress must not be an editable author parameter"
        );
        (
            key,
            registered_visual_sequence(transition_id, (*author).clone(), frame_plan),
        )
    });
    let sizing = recipe
        .storage(EffectFloatProcessorSizing {
            occurrence_id: occurrence,
            parallelism: std::num::NonZeroUsize::MIN,
            width: WIDTH,
            height: HEIGHT,
            alpha_formats: recipe.alpha_contract().source_outputs(),
        })
        .unwrap();
    let geometry = EffectProjectGeometry::new(WIDTH, HEIGHT, SampleAspectRatio::SQUARE).unwrap();
    let standalone = (!registered).then(|| {
        CustomEffectProcessorBinding::bind_named_float_factory(
            recipe.clone(),
            occurrence,
            EffectProcessorInputClock::Sequence,
            Some(geometry),
        )
        .unwrap()
    });
    let working_bytes =
        4 * sizing.active_peak_bytes() + 4 * recipe.feedback_budget_bytes() + 1024 * 1024;
    let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: 1,
        // The owner also retains admitted Suite storage. The factory's static
        // estimate alone is not the budget for this lifecycle test.
        max_processor_bytes: working_bytes,
        ..EffectExecutionSessionConfig::uncached(working_bytes)
    });
    let facts = Arc::new(Facts {
        initial_absent,
        absent_history: std::env::var("MONDRIAN_OPENFX_TRANSITION_MODE").as_deref()
            == Ok("absent_history"),
        ..Facts::default()
    });
    let mut native_owner = None;
    let mut retired_owner = None;
    for (progress, offset, failure) in [
        (0., 0., 0),
        (0.25, 0.5, 0),
        (1., 2.5, 0),
        (0.5, 2.5, 1),
        (0.5, 2.5, 0),
        (0.5, 2.5, 2),
        (0.5, 2.5, 0),
    ] {
        // This control uses the actual frozen range [1, 3) at frame 1.25:
        // progress is exactly 1/8, independent of the DSP-only coefficient matrix.
        let progress = if frame_plan { 0.125_f32 } else { progress };
        let offset = if outside_ranges || outside_nominal {
            2.5
        } else {
            offset
        };
        if (initial_absent && offset == 0.) || (empty_output && failure != 0) {
            // This new control requests only historical pixels while current
            // inputs are absent. Original current-image cases remain above.
            continue;
        }
        // Both clips sample the same historical instant, including a negative
        // instant outside the output range but inside each declared input.
        let offset = if same_history { -offset } else { offset };
        facts.fail.store(failure == 1, Ordering::SeqCst);
        facts.cancel.store(failure == 2, Ordering::SeqCst);
        facts.stopped.store(false, Ordering::SeqCst);
        facts.forbid_current_pixels.store(offset != 0., Ordering::SeqCst);
        let before = facts.requests.lock().unwrap().len();
        let compiled = registration.as_ref().map(|(_, original)| {
            let mut sequence = original.clone();
            let author = &mut sequence.video_transitions[0];
            let path = author.properties.iter().next().unwrap().1.descriptor.path.clone();
            author
                .properties
                .write_value(
                    &path,
                    TimelineTime::ZERO,
                    PropertyValue::Double(offset),
                    mondrian_core::automation::InterpolationType::Linear,
                )
                .unwrap();
            let program = mondrian_renderer::PreparedVisualProgram::prepare(&sequence).unwrap();
            assert!(
                program.preflight_frame(1).is_err(),
                "ordered Product consumer remains closed"
            );
            program
        });
        let evaluator = compiled
            .as_ref()
            .map(|program| program.video_transition_evaluator(transition_id).unwrap());
        if let (Some(program), Some(evaluator)) = (&compiled, evaluator) {
            let (_, author) = program.schedule().video_transition_definitions().next().unwrap();
            assert!(Arc::ptr_eq(evaluator.author_snapshot(), author));
        }
        let binding = evaluator.map(|prepared| prepared.binding()).or(standalone.as_ref()).unwrap();
        assert!(
            binding.occurrence_id().is_none(),
            "no fake EffectId or Clip definition"
        );
        let parameters = if frame_plan {
            let program = compiled.as_ref().unwrap();
            let upper = program
                .schedule()
                .video_transition_definitions()
                .map(|(id, _)| id)
                .find(|id| *id != transition_id)
                .unwrap();
            let boundary = program
                .schedule()
                .transition_input_placement_at(upper, 0, fixture_time(CURRENT))
                .unwrap();
            // Canonical lower-Track compilation admits exact historical/off-grid
            // time. It must retain the registered operation rather than eagerly
            // evaluating its current endpoints or rebuilding a separate graph.
            let elements =
                mondrian_renderer::evaluate_prepared_transition_backdrop_elements_uncached(
                    program,
                    boundary,
                    fixture_time(CURRENT),
                    program.evaluation_time_base(),
                )
                .unwrap();
            let [mondrian_renderer::TimelineRenderPlanElement::RegisteredTransition(plan)] =
                elements.as_slice()
            else {
                panic!("original ordinary plan must contain the named operation")
            };
            let layer = plan.composite_layer(ColorFrameAlpha::StraightFloat);
            assert!(layer
                .evaluator
                .binding()
                .named_inputs()
                .unwrap()
                .shares_origin(binding.named_inputs().unwrap()));
            assert_eq!(
                facts.requests.lock().unwrap().len(),
                before,
                "frame lowering must not fetch an endpoint"
            );
            layer.params.clone()
        } else if let Some(prepared) = evaluator {
            let range = |start: f64, end: f64| {
                mondrian_core::TimelineTimeRange::new(
                    fixture_time(start),
                    fixture_time(end - start),
                )
                .unwrap()
            };
            prepared
                .evaluate(EffectTransitionEvalContext {
                    effect: EffectEvalContext {
                        time: fixture_time(CURRENT),
                        working_color_space: mondrian_core::WorkingColorSpace::LinearRec709,
                        frame_context: Some(
                            EffectFrameContext::new(RATE, geometry, range(0., 5.)).unwrap(),
                        ),
                    },
                    progress: mondrian_core::timeline_data::FlatTransitionProgress {
                        elapsed: TimelineTime::new((f64::from(progress) * 4.) as i64, 4).unwrap(),
                        duration: TimelineTime::new(1, 1).unwrap(),
                    },
                    input_ranges: input_ranges.map(|(start, end)| range(start, end)),
                })
                .unwrap()
        } else {
            serde_json::to_value(OpenFxGraphParameters {
                author_frame_rate: RATE,
                author_time: None,
                timing: OpenFxRenderTiming {
                    frame: CURRENT,
                    frame_rate: RATE.to_f64(),
                    first_frame: 0.,
                    last_frame: 4.,
                },
                values: BTreeMap::from([
                    (
                        "Transition".into(),
                        OpenFxParameterBinding::constant(OpenFxParameterValue::Double(
                            progress.into(),
                        )),
                    ),
                    (
                        "SampleOffset".into(),
                        OpenFxParameterBinding::constant(OpenFxParameterValue::Double(offset)),
                    ),
                ]),
                binary_parameters: BTreeMap::new(),
                input_ranges: Some(
                    input_ranges
                        .map(|(first, end)| crate::openfx_host::OpenFxInputRange {
                            first,
                            last: end - 1.,
                        })
                        .into(),
                ),
            })
            .unwrap()
        };
        let mut source = Source {
            binding: binding.named_inputs().unwrap(),
            facts: &facts,
            thread: std::thread::current().id(),
        };
        let staging = EffectFloatFrame::from_pixels(
            EffectFrameExtent::new(WIDTH, HEIGHT),
            format(ColorFrameAlpha::StraightFloat),
            ImageSampling::UNIT_SQUARE,
            vec![[0.; 4]; (WIDTH * HEIGHT) as usize],
        )
        .unwrap();
        let mut checkpoint = || {
            facts
                .stopped
                .load(Ordering::SeqCst)
                .then_some(EffectProcessorStopReason::Canceled)
        };
        let mut control = EffectProcessorControl::new(&mut checkpoint);
        let output = control.with_borrowed_input_service(&mut source, |control| {
            session.execute_named_processor_f32_owned(
                staging,
                binding,
                registration
                    .as_ref()
                    .map_or("fixture.actual-native-transition", |(key, _)| key.as_str()),
                &parameters,
                1,
                0,
                control,
            )
        });
        if let Some((key, _)) = &registration {
            assert!(!effect_extension_runtime_status(key).unwrap().disabled,
                "upstream source failures and owner cancellation must not quarantine the registered plugin");
        }
        if failure == 1 {
            assert!(
                matches!(
                    output,
                    Err(EffectFloatExecutionError::CustomProcessor(
                        EffectExecutionError::InputUnavailable { .. }
                    ))
                ),
                "source failure must retain provenance: {output:?}"
            );
            retired_owner = native_owner.take();
        } else if failure == 2 {
            assert!(
                matches!(
                    output,
                    Err(EffectFloatExecutionError::Stopped {
                        reason: EffectProcessorStopReason::Canceled
                    })
                ),
                "actual native Source wait must honor the owner stop: {output:?}"
            );
            retired_owner = native_owner.take();
        } else {
            let output = output.unwrap_or_else(|error| {
                panic!(
                    "actual native named render: {error:?}; requests={:?}",
                    facts.requests.lock().unwrap()
                )
            });
            assert_eq!(output.sampling(), ImageSampling::UNIT_SQUARE);
            assert_eq!(output.format().alpha(), ColorFrameAlpha::StraightFloat);
            let expected = if empty_output {
                vec![[0.; 4]; (WIDTH * HEIGHT) as usize]
            } else {
                expected(progress, offset, roi, same_history)
            };
            for (index, (pixel, expected)) in output.pixels().iter().zip(expected).enumerate() {
                assert_eq!(
                    pixel.map(f32::to_bits),
                    expected.map(f32::to_bits),
                    "complete output pixel {index}, offset {offset}"
                );
            }
            let feedback = control.take_feedback().unwrap();
            let receipt = feedback.iter().next().unwrap();
            assert_eq!(feedback.iter().count(), 1);
            assert_eq!(receipt.occurrence_id(), occurrence);
            let owner = (
                receipt.feedback.owner,
                receipt.feedback.snapshot.native_owner(),
            );
            if let Some(retired) = retired_owner.take() {
                assert_ne!(owner, retired, "recovery must acquire a fresh native owner");
            }
            if let Some(original) = native_owner {
                assert_eq!(
                    owner, original,
                    "same native owner across successful parameter changes"
                );
            }
            native_owner = Some(owner);
        }
        let requests = facts.requests.lock().unwrap();
        let current = fixture_time(CURRENT);
        for slot in [0, 1] {
            assert!(
                requests[before..].contains(&(slot, current, true)),
                "each initial port fact comes from the original metadata request"
            );
            if offset != 0. {
                assert!(
                    !requests[before..].contains(&(slot, current, false)),
                    "historical native processing never stages unused current pixels"
                );
            } else if failure == 0 {
                assert_eq!(
                    requests[before..]
                        .iter()
                        .filter(|&&(selected, time, metadata)| selected == slot
                            && time == current
                            && !metadata)
                        .count(),
                    1,
                    "current pixel work is resolved lazily once per selected port"
                );
            }
        }
        if empty_output {
            assert!(
                requests[before..].iter().all(|&(_, _, metadata)| metadata),
                "the default empty output domain must not run upstream pixel work"
            );
        }
        if offset != 0. && !empty_output {
            let to_time = fixture_time(if same_history {
                CURRENT + offset
            } else {
                CURRENT - offset
            });
            assert!(requests[before..].iter().any(|&(slot, time, _)| slot == 1 && time == to_time));
            if same_history && failure == 0 {
                for slot in [0, 1] {
                    assert_eq!(
                        requests[before..]
                            .iter()
                            .filter(|&&(selected, time, metadata)| selected == slot
                                && time == to_time
                                && !metadata)
                            .count(),
                        1,
                        "repeated native image reads reuse this clip's own historical payload"
                    );
                }
            }
        }
        if facts.absent_history && failure == 0 {
            for slot in [0, 1] {
                assert_eq!(
                    requests[before..]
                        .iter()
                        .filter(
                            |&&(selected, time, _)| selected == slot && time == fixture_time(-0.5)
                        )
                        .count(),
                    1,
                    "repeated pixel/metadata requests reuse this port's one proven absence"
                );
            }
        }
        assert!(
            !control.resolves_named_processor_inputs(),
            "original scope restored after success/failure/stop"
        );
        assert_eq!(
            session.diagnostics().processor_instances,
            usize::from(failure == 0)
        );
    }
    if empty_output {
        assert_eq!(facts.deliveries.load(Ordering::SeqCst), 0);
    } else {
        assert!(facts.deliveries.load(Ordering::SeqCst) > 0);
    }
    assert_eq!(
        session.diagnostics().cache_entries,
        0,
        "native bridge creates no temporal cache in the original Session"
    );
}

fn registered_visual_sequence(
    id: mondrian_core::VideoTransitionId,
    author: mondrian_core::timeline_data::FlatVideoTransitionDefinitionSnapshot,
    prefix_boundary: bool,
) -> mondrian_timeline::Sequence {
    use mondrian_timeline::{Clip, Sequence, Track, VideoTransition, VideoTransitionType};
    let mut sequence = Sequence::new("native registered visual-program qualification");
    sequence.settings.frame_rate = RATE;
    sequence.settings.color.working_color_space = mondrian_core::WorkingColorSpace::LinearRec709;
    sequence.settings.resolution = mondrian_core::Resolution { width: WIDTH, height: HEIGHT };
    sequence.video_tracks.clear();
    let mut track = Track::new_video("V1");
    let left = Clip::new_solid_color(
        mondrian_core::AssetId::new(),
        mondrian_core::Color::BLACK,
        fixture_time(0.),
        fixture_time(2.),
    )
    .unwrap();
    let right = Clip::new_solid_color(
        mondrian_core::AssetId::new(),
        mondrian_core::Color::WHITE,
        fixture_time(2.),
        fixture_time(3.),
    )
    .unwrap();
    let mut transition = VideoTransition::cross_dissolve(
        left.id,
        right.id,
        mondrian_core::TimelineTimeRange::new(fixture_time(1.), fixture_time(2.)).unwrap(),
    );
    transition.id = id;
    let mondrian_core::timeline_data::FlatVideoTransitionDefinition::External { definition_id } =
        author.definition
    else {
        panic!("registered fixture must retain its real definition key");
    };
    transition.transition_type = VideoTransitionType::External { definition_id };
    transition.properties = author.properties;
    transition.params = author.params;
    track.add_clip(left).unwrap();
    track.add_clip(right).unwrap();
    sequence.video_tracks.push(track);
    sequence.video_transitions.push(transition);
    if prefix_boundary {
        // A real upper Track supplies the original compiler boundary only.
        // Its pixels and the upper Transition never enter this input prefix.
        let mut upper = Track::new_video("input-prefix boundary");
        upper.is_visible = true;
        upper.is_muted = false;
        let left = Clip::new_solid_color(
            mondrian_core::AssetId::new(),
            mondrian_core::Color::BLACK,
            fixture_time(0.),
            fixture_time(2.),
        )
        .unwrap();
        let right = Clip::new_solid_color(
            mondrian_core::AssetId::new(),
            mondrian_core::Color::WHITE,
            fixture_time(2.),
            fixture_time(3.),
        )
        .unwrap();
        let upper_transition = VideoTransition::cross_dissolve(
            left.id,
            right.id,
            mondrian_core::TimelineTimeRange::new(fixture_time(1.), fixture_time(2.)).unwrap(),
        );
        upper.add_clip(left).unwrap();
        upper.add_clip(right).unwrap();
        sequence.video_tracks.push(upper);
        sequence.video_transitions.push(upper_transition);
    }
    sequence
}
