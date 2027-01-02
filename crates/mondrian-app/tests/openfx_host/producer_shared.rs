//! Real native producer -> original shared Deferred value -> two native inputs.
//! The scope deliberately denotes one immutable recipe; this is not arbitrary
//! NLE source identity, a second cache or a complete multi-node graph executor.
use super::{app_host, fixture, producer_source};
use mondrian_core::{ImageSampling, Rational, SampleAspectRatio, TimelineTime, WorkingColorSpace};
use mondrian_effects::*;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex,
};

use producer_source::{at, format};
const WIDTH: u32 = 4;
const HEIGHT: u32 = 3;

#[derive(Default)]
struct Facts {
    shared: AtomicUsize,
    samples: Mutex<Vec<[f32; 4]>>,
    pointers: Mutex<Vec<usize>>,
    requests: Mutex<Vec<(u16, bool, TimelineTime)>>,
    stopped: AtomicBool,
}
struct Recipe {
    graph: Arc<CompiledEffectGraph>,
    node: EffectGraphNodeId,
    time: TimelineTime,
    scope: Arc<()>,
    facts: Arc<Facts>,
    fail: bool,
    cancel: bool,
}
struct Sources<'a> {
    consumer: &'a PreparedEffectProgram,
    recipe: Arc<Recipe>,
}
fn source_error() -> EffectTemporalExecutionError {
    EffectExecutionError::InputUnavailable { reason: "calibration shared source refused".into() }
        .into()
}
fn execution_error(error: EffectFloatExecutionError) -> EffectTemporalExecutionError {
    EffectExecutionError::FloatInput { error: Box::new(error) }.into()
}
fn metadata(region: EffectProcessorInputRegion) -> bool {
    matches!(region, EffectProcessorInputRegion::PixelBounds { min, max }
        if min[0] == max[0] || min[1] == max[1])
}
impl EffectProcessorInputService for Sources<'_> {
    fn prepare_input(
        &mut self,
        _: &CompiledEffectStageBinding,
        _: EffectProcessorInputRequest,
        _: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        _: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        panic!("named ports cannot substitute a Definition Source")
    }
    fn prepare_named_input_plan(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        slot: u16,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectProcessorInputPreparation, EffectTemporalExecutionError> {
        assert!(
            self.consumer.input_for_named_processor(binding).is_some(),
            "compiler provenance"
        );
        assert!(slot < 2);
        assert!(
            !control.resolves_named_processor_inputs(),
            "service loan forbids DSP"
        );
        assert_eq!(request.time, self.recipe.time);
        self.recipe.facts.requests.lock().unwrap().push((
            slot,
            metadata(request.region),
            request.time,
        ));
        EffectProcessorInputPreparation::deferred(
            DiscoverPort { recipe: self.recipe.clone(), request },
            admit,
        )
    }
    fn prepare_shared_input_plan(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        source: EffectProcessorSharedInput,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectProcessorInputPreparation, EffectTemporalExecutionError> {
        assert!(self.consumer.input_for_named_processor(binding).is_some());
        assert_eq!(source, EffectProcessorSharedInput::Common);
        assert!(!control.resolves_named_processor_inputs());
        assert_eq!(request.region, EffectProcessorInputRegion::FullFrame);
        assert_eq!(request.time, self.recipe.time);
        self.recipe.facts.shared.fetch_add(1, Ordering::SeqCst);
        EffectProcessorInputPreparation::deferred(
            DiscoverShared { recipe: self.recipe.clone(), request },
            admit,
        )
    }
}
struct DiscoverPort {
    recipe: Arc<Recipe>,
    request: EffectProcessorInputRequest,
}
fn restored(recipe: &Recipe, control: &EffectProcessorControl<'_>) {
    assert!(
        control.resolves_named_processor_inputs(),
        "source loan restored before producer work"
    );
    assert!(Arc::ptr_eq(
        &control.input_scope::<()>().unwrap(),
        &recipe.scope
    ));
}
impl EffectProcessorInputPreparationWork for DiscoverPort {
    fn retained_source_bytes(&self) -> usize {
        0
    }
    fn prepare(
        self: Box<Self>,
        context: &mut EffectProcessorInputPreparationContext<'_, '_>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        restored(&self.recipe, control);
        let held = context.held_bytes();
        let layout = context
            .resources()
            .query_processor_image_layout_f32(
                &self.recipe.graph,
                self.recipe.node,
                None,
                self.request.frame_extent,
                self.request.format,
                self.request.sampling,
                0,
                held,
                control,
            )
            .map_err(execution_error)?;
        if metadata(self.request.region) || layout.raster().is_none() {
            return PreparedEffectProcessorInput::from_producer_layout(
                layout,
                self.request,
                0,
                &mut |n| context.admit(n),
            );
        }
        let (extent, origin) = layout.raster().unwrap();
        let full = EffectProcessorInputImage {
            time: self.request.time,
            extent,
            origin,
            format: layout.format(),
            sampling: layout.sampling(),
            roi: extent.full_frame_roi(),
            support: EffectProcessorInputSupport::Producer(
                layout.support().expect("exact producer domain"),
            ),
        };
        self.request.region.pixel_roi(extent, origin)?;
        PreparedEffectProcessorInput::from_work(
            Region {
                recipe: self.recipe.clone(),
                full,
                request: self.request,
            },
            &mut |n| context.admit(n),
        )
    }
}
struct DiscoverShared {
    recipe: Arc<Recipe>,
    request: EffectProcessorInputRequest,
}
impl EffectProcessorInputPreparationWork for DiscoverShared {
    fn retained_source_bytes(&self) -> usize {
        0
    }
    fn prepare(
        self: Box<Self>,
        context: &mut EffectProcessorInputPreparationContext<'_, '_>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        restored(&self.recipe, control);
        if self.recipe.cancel {
            self.recipe.facts.stopped.store(true, Ordering::SeqCst);
            return Err(source_error());
        }
        if self.recipe.fail {
            return Err(source_error());
        }
        let held = context.held_bytes();
        let image = context
            .resources()
            .produce_processor_image_f32(
                &self.recipe.graph,
                self.recipe.node,
                None,
                EffectFrameExtent::new(WIDTH, HEIGHT),
                self.request.format,
                self.request.sampling,
                0,
                held,
                control,
            )
            .map_err(execution_error)?;
        self.recipe
            .facts
            .samples
            .lock()
            .unwrap()
            .push(image.image().unwrap().0.pixels()[0]);
        PreparedEffectProcessorInput::from_producer_image(image, self.request, 0, &mut |n| {
            context.admit(n)
        })
    }
}
struct Region {
    recipe: Arc<Recipe>,
    full: EffectProcessorInputImage,
    request: EffectProcessorInputRequest,
}
impl EffectProcessorInputWork for Region {
    fn image(&self) -> EffectProcessorInputImage {
        EffectProcessorInputImage {
            roi: self
                .request
                .region
                .pixel_roi(self.full.extent, self.full.origin)
                .expect("frozen producer demand was validated before boxing"),
            ..self.full
        }
    }
    fn retained_source_bytes(&self) -> usize {
        0
    }
    fn execute(
        self: Box<Self>,
        resources: &mut EffectProcessorResources<'_>,
        held: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectFrameTileF32, EffectTemporalExecutionError> {
        resources.with_shared_input_f32(
            &self.recipe.scope,
            EffectProcessorSharedInput::Common,
            self.full,
            held,
            control,
            |full, resources, control| {
                self.recipe.facts.pointers.lock().unwrap().push(full.pixels().as_ptr() as usize);
                let length = full.pixels().len();
                let bytes = length
                    .checked_mul(std::mem::size_of::<[f32; 4]>())
                    .and_then(|n| n.checked_add(held))
                    .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
                resources.acquire_transient(bytes).map_err(|e| {
                    EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                        required_bytes: e.required_bytes,
                        budget_bytes: e.available_bytes,
                    }
                })?;
                // A borrowed common value cannot be relabeled as owned output.
                // Admit this copy, then use the existing complete-value adapter
                // for its work/owner accounting and in-place regional packing.
                let mut selected = Vec::with_capacity(length);
                for block in full.pixels().chunks(4096) {
                    control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
                    selected.extend_from_slice(block);
                }
                let frame = EffectFloatFrame::from_pixels(
                    full.extent(),
                    full.format(),
                    full.sampling(),
                    selected,
                )?;
                let EffectProcessorInputSupport::Producer(support) = self.full.support else {
                    unreachable!()
                };
                let value = EffectFloatImage::from_frame(frame, self.full.origin)?
                    .with_support(support)
                    .expect("same admitted allocation and exact support");
                let prepared = PreparedEffectProcessorInput::from_producer_image(
                    value,
                    self.request,
                    0,
                    &mut |n| {
                        resources
                            .acquire_transient(
                                held.checked_add(n).ok_or(
                                    EffectTemporalExecutionError::SourceCoverageSizeOverflow,
                                )?,
                            )
                            .map_err(|e| EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                                required_bytes: e.required_bytes,
                                budget_bytes: e.available_bytes,
                            })
                    },
                )?;
                prepared.execute(resources, held, control)
            },
        )
    }
}
fn prepare_consumer(author: &EffectNode, source: EffectFrameContext) -> PreparedEffectProgram {
    // Compiler order differs from the native declaration; both ports have one recipe.
    let ports: Vec<_> = ["Peer", "Source"]
        .map(|name| EffectImageInputPort {
            name: name.into(),
            nominal_range: EffectImageInputNominalRange::Finite(source.available_range()),
        })
        .into();
    let layout = effect_definition(&author.effect_type)
        .unwrap()
        .prepare_image_inputs(author, &ports, EffectProcessorInputClock::Clip, None)
        .unwrap();
    PreparedEffectProgram::prepare_hierarchical_with_resources(
        std::slice::from_ref(author),
        &[],
        &[],
        &[],
        WorkingColorSpace::LinearRec709,
        Some(source),
        EffectPreparationContext::new(&LutPreparationCache::uncached())
            .with_image_inputs(&[layout]),
        false,
    )
    .unwrap()
}

pub(super) fn run() {
    let helper = std::path::PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary =
        std::path::PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_SHARED_SOURCE_BINARY").unwrap());
    let log = tempfile::NamedTempFile::new().unwrap();
    // SAFETY: this bounded process owns its environment and has no workers yet.
    unsafe {
        std::env::set_var("MONDRIAN_OPENFX_SHARED_SOURCE_LOG", log.path());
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
    let consumer_plugin = inspection
        .plugins
        .iter()
        .find(|p| p.identifier == "org.mondrian.fixture.shared-source")
        .unwrap();
    let consumer_kind = app_host::openfx_effect::register_selected_openfx_version(
        &helper,
        &inspection,
        consumer_plugin,
        app_host::openfx_host::OpenFxContext::General,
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
    let parameter = producer.properties.iter().next().unwrap().1.descriptor.parameter_id().clone();
    let consumer = instantiate_effect_node(consumer_kind.clone()).unwrap();
    let source_context = producer_source::prepare(&producer, sampling).frame_context().unwrap();
    let consumer_program = prepare_consumer(&consumer, source_context);
    let facts = Arc::new(Facts::default());
    let scope = Arc::new(());
    let mut bank = EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: 4,
        max_processor_bytes: 128 * 1024 * 1024,
        ..EffectExecutionSessionConfig::uncached(512 * 1024 * 1024)
    });
    let mut owner = None;
    let mut renders = 0.;
    let mut initial_changes = None;
    let mut changed = 0.;
    let mut previous = None;
    let mut completed = 0;
    let mut nonempty = 0;
    for (frame, value, fail, cancel) in [
        (0.75, 0.25, false, false),
        (0.75, 0.25, false, false),
        (2.75, 0.125, false, false),
        (4.75, -0.25, false, false),
        (0.75, 0.25, true, false),
        (0.75, 0.25, false, false),
        (0.75, 0.25, false, true),
        (0.75, 0.25, false, false),
    ] {
        producer
            .set_static_value_by_parameter(
                &parameter,
                mondrian_core::automation::PropertyValue::Double(value),
            )
            .unwrap();
        let producer_program = producer_source::prepare(&producer, sampling);
        let graph = producer_program.evaluate(at(frame)).unwrap();
        let node = graph
            .graph()
            .nodes
            .iter()
            .find(|n| matches!(n.kind, EffectGraphNodeKind::CustomSource { .. }))
            .unwrap()
            .id;
        let recipe = Arc::new(Recipe {
            graph,
            node,
            time: at(frame),
            scope: scope.clone(),
            facts: facts.clone(),
            fail,
            cancel,
        });
        let mut service = Sources { consumer: &consumer_program, recipe };
        let graph = consumer_program.evaluate(at(frame)).unwrap();
        let before = (
            facts.shared.load(Ordering::SeqCst),
            facts.samples.lock().unwrap().len(),
            facts.pointers.lock().unwrap().len(),
            facts.requests.lock().unwrap().len(),
        );
        let mut stop = || {
            facts
                .stopped
                .load(Ordering::SeqCst)
                .then_some(EffectProcessorStopReason::Canceled)
        };
        let mut control = EffectProcessorControl::new(&mut stop);
        let result = control.with_input_scope(scope.clone(), |control| {
            control.with_borrowed_input_service(&mut service, |control| {
                bank.generate_compiled_rgba_f32(
                    EffectFrameExtent::new(WIDTH, HEIGHT),
                    format(),
                    sampling,
                    &graph,
                    0,
                    control,
                )
            })
        });
        if previous.is_some_and(|old| old != value) {
            changed += 1.;
        }
        previous = Some(value);
        if fail || cancel {
            assert!(result.is_err());
            assert_eq!(facts.samples.lock().unwrap().len(), before.1);
            assert_eq!(
                control.stop_reason(),
                cancel.then_some(EffectProcessorStopReason::Canceled)
            );
            assert!(!effect_extension_runtime_status(&consumer_kind.key()).unwrap().disabled);
            if cancel {
                assert_eq!(bank.diagnostics().processor_instances, 0);
                facts.stopped.store(false, Ordering::SeqCst);
                owner = None;
                renders = 0.;
                initial_changes = None;
                changed = 0.;
                previous = None;
            }
            continue;
        }
        assert!(result.is_ok(), "native shared consumer: {result:?}");
        completed += 1;
        let expected = if value < 0. {
            assert_eq!(facts.shared.load(Ordering::SeqCst), before.0);
            assert_eq!(facts.samples.lock().unwrap().len(), before.1);
            assert_eq!(facts.pointers.lock().unwrap().len(), before.2);
            [0.; 4]
        } else {
            nonempty += 1;
            renders += 1.;
            assert_eq!(
                facts.shared.load(Ordering::SeqCst),
                before.0 + 1,
                "one original shared miss"
            );
            let samples = facts.samples.lock().unwrap();
            assert_eq!(
                samples.len(),
                before.1 + 1,
                "one actual complete producer render"
            );
            let sample = samples[before.1];
            let initial = *initial_changes.get_or_insert(sample[1] - changed);
            assert_eq!(
                sample,
                [renders, initial + changed, -2., 1.5],
                "queries, sibling ports and views do not replay DSP/parameters"
            );
            let pointers = facts.pointers.lock().unwrap();
            let requests = facts.requests.lock().unwrap();
            let pixels: Vec<_> = requests[before.3..]
                .iter()
                .filter(|(_, metadata, _)| !metadata)
                .map(|(slot, _, time)| {
                    assert_eq!(*time, at(frame));
                    *slot
                })
                .collect();
            assert!(
                pixels.contains(&1) && pixels.contains(&0),
                "both compiler slots must be selected: {pixels:?}"
            );
            // A cold Source ROI may need one later full mapping, while a full
            // bootstrap can already cover it. Neither policy replays the producer.
            assert!(
                (2..=3).contains(&pixels.len()),
                "warm views reuse mappings: {pixels:?}"
            );
            assert_eq!(pointers.len() - before.2, pixels.len());
            assert!(
                pointers[before.2..].iter().all(|p| *p == pointers[before.2]),
                "all regions and clips borrow the original complete Core value"
            );
            sample.map(|v| v * 2.)
        };
        let output = result.unwrap();
        assert_eq!(output.extent(), EffectFrameExtent::new(WIDTH, HEIGHT));
        assert_eq!(output.sampling(), sampling);
        assert_eq!(output.format(), format());
        assert!(output
            .pixels()
            .iter()
            .all(|p| p.map(f32::to_bits) == expected.map(f32::to_bits)));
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
                "same original producer owner"
            );
        }
    }
    bank.retire_processor_resources();
    assert_eq!(bank.diagnostics().processor_instances, 0);
    assert_eq!(bank.diagnostics().cache_entries, 0);
    let text = std::fs::read_to_string(log.path()).unwrap();
    assert_eq!(
        text.lines().filter(|l| *l == "shared-consumer-rendered").count(),
        completed
    );
    assert_eq!(
        text.lines().filter(|l| *l == "cold-then-full-and-peer").count(),
        nonempty
    );
}
