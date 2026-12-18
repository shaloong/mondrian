//! Complete native producer -> original deferred Source -> native consumer.
//! This is not yet an authored NLE connection or a transitive cache test.
use super::{app_host, fixture};
use mondrian_core::{
    ColorFrameAlpha, ImageSampling, Rational, SampleAspectRatio, TimelineTime, TimelineTimeRange,
    WorkingColorSpace,
};
use mondrian_effects::*;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

const RATE: Rational = Rational::new(24, 1);
const WIDTH: u32 = 4;
const HEIGHT: u32 = 3;
pub(super) fn at(frame: f64) -> TimelineTime {
    assert_eq!(
        (frame * 4.).fract(),
        0.,
        "fixture uses exact quarter-frame instants"
    );
    TimelineTime::new((frame * 4.) as i64 * RATE.den, 4 * RATE.num).unwrap()
}
pub(super) fn format() -> EffectValueFormat {
    EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::PremultipliedFloat,
    )
}
fn input_error() -> EffectTemporalExecutionError {
    EffectExecutionError::InputUnavailable {
        reason: "calibration source refused preparation".into(),
    }
    .into()
}
fn execution_error(error: EffectFloatExecutionError) -> EffectTemporalExecutionError {
    EffectExecutionError::FloatInput { error: Box::new(error) }.into()
}
#[derive(Default)]
struct Facts {
    events: Mutex<Vec<(bool, TimelineTime)>>,
    samples: Mutex<Vec<[f32; 4]>>,
    stopped: AtomicBool,
}
struct Sources<'a> {
    consumer: &'a PreparedEffectProgram,
    producer: Arc<CompiledEffectGraph>,
    node: EffectGraphNodeId,
    time: TimelineTime,
    facts: Arc<Facts>,
    scope: Arc<()>,
    fail: bool,
    cancel: bool,
}
struct Discover {
    producer: Arc<CompiledEffectGraph>,
    node: EffectGraphNodeId,
    request: EffectProcessorInputRequest,
    facts: Arc<Facts>,
    scope: Arc<()>,
    cancel: bool,
}
impl EffectProcessorInputService for Sources<'_> {
    fn prepare_input(
        &mut self,
        _: &CompiledEffectStageBinding,
        _: EffectProcessorInputRequest,
        _: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        _: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        panic!("complete producer must prepare after restoring the source-service loan")
    }
    fn prepare_input_plan(
        &mut self,
        stage: &CompiledEffectStageBinding,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectProcessorInputPreparation, EffectTemporalExecutionError> {
        assert!(
            self.consumer.input_for_stage(stage).is_some(),
            "original compiler provenance"
        );
        assert!(
            !control.resolves_processor_input(),
            "source service is loaned out"
        );
        assert_eq!(request.time, self.time);
        if self.fail {
            return Err(input_error());
        }
        EffectProcessorInputPreparation::deferred(
            Discover {
                producer: self.producer.clone(),
                node: self.node,
                request,
                facts: self.facts.clone(),
                scope: self.scope.clone(),
                cancel: self.cancel,
            },
            admit,
        )
    }
}
impl EffectProcessorInputPreparationWork for Discover {
    fn retained_source_bytes(&self) -> usize {
        0
    }
    fn prepare(
        self: Box<Self>,
        context: &mut EffectProcessorInputPreparationContext<'_, '_>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        assert!(
            control.resolves_processor_input(),
            "loan restored before original-bank work"
        );
        assert!(Arc::ptr_eq(
            &control.input_scope::<()>().unwrap(),
            &self.scope
        ));
        if self.cancel {
            self.facts.stopped.store(true, Ordering::SeqCst);
            return Err(input_error());
        }
        let metadata = matches!(self.request.region,EffectProcessorInputRegion::PixelBounds {min,max}
            if min[0]==max[0] || min[1]==max[1]);
        self.facts.events.lock().unwrap().push((metadata, self.request.time));
        let held = context.held_bytes();
        if metadata {
            let layout = context
                .resources()
                .query_processor_image_layout_f32(
                    &self.producer,
                    self.node,
                    None,
                    self.request.frame_extent,
                    self.request.format,
                    self.request.sampling,
                    0,
                    held,
                    control,
                )
                .map_err(execution_error)?;
            PreparedEffectProcessorInput::from_producer_layout(layout, self.request, 0, &mut |n| {
                context.admit(n)
            })
        } else {
            let image = context
                .resources()
                .produce_processor_image_f32(
                    &self.producer,
                    self.node,
                    None,
                    self.request.frame_extent,
                    self.request.format,
                    self.request.sampling,
                    0,
                    held,
                    control,
                )
                .map_err(execution_error)?;
            self.facts.samples.lock().unwrap().push(image.image().unwrap().0.pixels()[0]);
            PreparedEffectProcessorInput::from_producer_image(image, self.request, 0, &mut |n| {
                context.admit(n)
            })
        }
    }
}

pub(super) fn prepare(author: &EffectNode, sampling: ImageSampling) -> PreparedEffectProgram {
    prepare_stack(std::slice::from_ref(author), sampling)
}

pub(super) fn prepare_stack(
    authors: &[EffectNode],
    sampling: ImageSampling,
) -> PreparedEffectProgram {
    let context = EffectFrameContext::new(
        RATE,
        EffectProjectGeometry::new(8, 6, sampling.sample_aspect_ratio()).unwrap(),
        TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::new(12, 24).unwrap()).unwrap(),
    )
    .unwrap();
    PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        authors,
        &[],
        &[],
        &[],
        WorkingColorSpace::LinearRec709,
        context,
        &LutPreparationCache::uncached(),
    )
    .unwrap()
}

pub(super) fn run() {
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_SOURCE_DELIVERY_PRODUCER").unwrap(),
        "1"
    );
    let helper = std::path::PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary = std::path::PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_SOURCE_DELIVERY_BINARY").unwrap(),
    );
    let log = tempfile::NamedTempFile::new().unwrap();
    // SAFETY: this bounded qualification owns the process; no workers exist yet.
    unsafe {
        std::env::set_var("MONDRIAN_OPENFX_SOURCE_DELIVERY_LOG", log.path());
    }
    let (_, inspection, plugin, _) = fixture::selected(super::describe_public);
    let producer_kind = app_host::openfx_effect::register_selected_openfx_version(
        &helper,
        &inspection,
        &plugin,
        app_host::openfx_host::OpenFxContext::General,
    )
    .unwrap();
    let inspection = app_host::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let consumer_kind = app_host::openfx_effect::register_selected_openfx_filter(
        &helper,
        &inspection,
        "org.mondrian.fixture.source-delivery",
    )
    .unwrap();
    let sampling = if std::env::var("MONDRIAN_OPENFX_SOURCE_DELIVERY_SAMPLING").ok().as_deref()
        == Some("par")
    {
        ImageSampling::new(
            SampleAspectRatio::new(3, 2).unwrap(),
            [Rational::new(1, 2), Rational::new(2, 3)],
        )
        .unwrap()
    } else {
        ImageSampling::UNIT_SQUARE
    };
    let mut producer = instantiate_effect_node(producer_kind).unwrap();
    let consumer = instantiate_effect_node(consumer_kind.clone()).unwrap();
    let parameter = producer.properties.iter().next().unwrap().1.descriptor.parameter_id().clone();
    let consumer_program = prepare(&consumer, sampling);
    let scope = Arc::new(());
    let facts = Arc::new(Facts::default());
    let mut bank = EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: 4,
        max_processor_bytes: 128 * 1024 * 1024,
        ..EffectExecutionSessionConfig::uncached(512 * 1024 * 1024)
    });
    let input = EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(WIDTH, HEIGHT),
        format(),
        sampling,
        vec![[0.25, -0.5, 2., 1.5]; (WIDTH * HEIGHT) as usize],
    )
    .unwrap();
    let mut completed = 0;
    let mut owner = None;
    let mut renders = 0.;
    let mut changes = None;
    let mut changed = 0.;
    let mut previous = None;
    for (current, value, fail, cancel) in [
        (2.25, 0.25, false, false),
        (2.25, 0.25, false, false),
        (4.25, 0.125, false, false),
        (6.25, -0.25, false, false),
        (2.25, 0.25, true, false),
        (2.25, 0.25, false, false),
        (2.25, 0.25, false, true),
        (2.25, 0.25, false, false),
    ] {
        producer
            .set_static_value_by_parameter(
                &parameter,
                mondrian_core::automation::PropertyValue::Double(value),
            )
            .unwrap();
        let program = prepare(&producer, sampling);
        let source = program.evaluate(at(current - 1.5)).unwrap();
        let node = source
            .graph()
            .nodes
            .iter()
            .find(|n| matches!(n.kind, EffectGraphNodeKind::CustomSource { .. }))
            .unwrap()
            .id;
        let graph = consumer_program.evaluate(at(current)).unwrap();
        let mut service = Sources {
            consumer: &consumer_program,
            producer: source,
            node,
            time: at(current - 1.5),
            facts: facts.clone(),
            scope: scope.clone(),
            fail,
            cancel,
        };
        facts.stopped.store(false, Ordering::SeqCst);
        let before = facts.events.lock().unwrap().len();
        let samples = facts.samples.lock().unwrap().len();
        let mut stop = || {
            facts
                .stopped
                .load(Ordering::SeqCst)
                .then_some(EffectProcessorStopReason::Canceled)
        };
        let mut control = EffectProcessorControl::new(&mut stop);
        let result = control.with_input_scope(scope.clone(), |control| {
            control.with_borrowed_input_service(&mut service, |control| {
                bank.apply_compiled_rgba_f32(input.view(), &graph, 0, control)
            })
        });
        if fail || cancel {
            assert!(result.is_err());
            assert_eq!(facts.events.lock().unwrap().len(), before);
            assert_eq!(facts.samples.lock().unwrap().len(), samples);
            assert_eq!(
                control.stop_reason(),
                cancel.then_some(EffectProcessorStopReason::Canceled)
            );
            assert!(!effect_extension_runtime_status(&consumer_kind.key()).unwrap().disabled);
            if cancel {
                // The original scalar stop retires the entire bank, including
                // this upstream producer. Recovery must use a fresh owner.
                assert_eq!(bank.diagnostics().processor_instances, 0);
                owner = None;
                renders = 0.;
                changes = None;
                changed = 0.;
                previous = None;
            }
            continue;
        }
        if previous.is_some_and(|old| old != value) {
            changed += 1.;
        }
        previous = Some(value);
        let expected = if value < 0. {
            assert_eq!(facts.samples.lock().unwrap().len(), samples);
            [0.25, -0.5, 2., 1.5]
        } else {
            renders += 1.;
            let sample = facts.samples.lock().unwrap()[samples];
            assert_eq!(sample[0], renders, "metadata/views never run producer DSP");
            let initial = *changes.get_or_insert(sample[1] - changed);
            assert_eq!(
                sample,
                [renders, initial + changed, -2., 1.5],
                "canonical parameters are not replayed"
            );
            [0.25 + renders, -0.5 + sample[1], 0., 3.]
        };
        let output = result.unwrap();
        completed += 1;
        assert_eq!(output.extent(), input.extent());
        assert_eq!(output.sampling(), sampling);
        assert_eq!(output.format(), format());
        assert!(output
            .pixels()
            .iter()
            .all(|p| p.map(f32::to_bits) == expected.map(f32::to_bits)));
        let events = facts.events.lock().unwrap();
        let expected_events = if value < 0. {
            vec![(true, at(current - 1.5))]
        } else {
            vec![(true, at(current - 1.5)), (false, at(current - 1.5))]
        };
        assert_eq!(&events[before..], expected_events);
        drop(events);
        let feedback = control.take_feedback().unwrap();
        let producer_feedback: Vec<_> =
            feedback.iter().filter(|r| r.occurrence_id() == producer.id.into()).collect();
        assert!(!producer_feedback.is_empty());
        for receipt in producer_feedback {
            let actual = (
                receipt.feedback.owner,
                receipt.feedback.snapshot.native_owner(),
            );
            assert_eq!(
                *owner.get_or_insert(actual),
                actual,
                "same original producer owner across source work"
            );
        }
    }
    bank.retire_processor_resources();
    assert_eq!(bank.diagnostics().processor_instances, 0);
    let text = std::fs::read_to_string(log.path()).unwrap();
    assert_eq!(
        text.lines().filter(|l| *l == "producer-source-held").count(),
        completed
    );
}
