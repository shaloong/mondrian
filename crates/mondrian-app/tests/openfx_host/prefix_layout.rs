//! Whole scalar layout action with lawful native current-Source image callbacks.
//! Source work uses the original compiler capability and waiting bank resources.
use super::{app_host, fixture, producer_source};
use mondrian_core::{automation::PropertyValue, ImageSampling, TimelineTime};
use mondrian_effects::*;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

#[derive(Default)]
struct Facts {
    requests: Mutex<Vec<(bool, TimelineTime)>>,
    stopped: AtomicBool,
}

struct Sources<'a> {
    program: &'a PreparedEffectProgram,
    graph: &'a CompiledEffectGraph,
    consumer: EffectGraphNodeId,
    facts: Arc<Facts>,
    cancel_pixels: bool,
}

struct Work {
    input: PreparedEffectInput,
    request: EffectProcessorInputRequest,
    facts: Arc<Facts>,
    cancel_pixels: bool,
}

impl EffectProcessorInputService for Sources<'_> {
    fn prepare_input(
        &mut self,
        _: &CompiledEffectStageBinding,
        _: EffectProcessorInputRequest,
        _: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        _: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        panic!("upstream work must wait for restoration of the source-service loan")
    }

    fn prepare_input_plan(
        &mut self,
        stage: &CompiledEffectStageBinding,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectProcessorInputPreparation, EffectTemporalExecutionError> {
        assert!(!control.resolves_processor_input());
        assert!(stage.emitted_nodes().contains(&self.consumer));
        assert!(self.program.input_for_stage(stage).is_some());
        assert_eq!(request.time, producer_source::at(2.25));
        // A Definition entering value alone is insufficient for an internal
        // processor. This API also proves its actual node directly consumes it.
        let input = self
            .program
            .input_for_processor(self.graph, self.consumer)
            .expect("actual direct-input processor and original compiler provenance");
        EffectProcessorInputPreparation::deferred(
            Work {
                input,
                request,
                facts: self.facts.clone(),
                cancel_pixels: self.cancel_pixels,
            },
            admit,
        )
    }
}

fn execution_error(error: EffectFloatExecutionError) -> EffectTemporalExecutionError {
    EffectExecutionError::FloatInput { error: Box::new(error) }.into()
}

impl EffectProcessorInputPreparationWork for Work {
    fn retained_source_bytes(&self) -> usize {
        0 // Immutable program capability; no additional pixel backing.
    }

    fn prepare(
        self: Box<Self>,
        context: &mut EffectProcessorInputPreparationContext<'_, '_>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        assert!(
            control.resolves_processor_input(),
            "loan restored before upstream work"
        );
        let graph = self.input.evaluate(self.request.time).map_err(|error| {
            EffectTemporalExecutionError::SampleGraphEvaluation {
                time: self.request.time,
                reason: error.to_string(),
            }
        })?;
        assert!(
            !graph.requires_source_image(),
            "selected upstream General is NoImage"
        );
        let metadata = matches!(self.request.region,
            EffectProcessorInputRegion::PixelBounds { min, max }
                if min[0] == max[0] || min[1] == max[1]);
        self.facts.requests.lock().unwrap().push((metadata, self.request.time));
        if self.cancel_pixels && !metadata {
            self.facts.stopped.store(true, Ordering::SeqCst);
        }
        let held = context.held_bytes();
        if metadata {
            let layout = context
                .resources()
                .query_compiled_input_image_layout_f32(
                    None,
                    self.request.frame_extent,
                    self.request.format,
                    self.request.sampling,
                    &graph,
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
                .execute_compiled_input_image_coverage_f32(
                    None,
                    self.request.frame_extent,
                    self.request.format,
                    self.request.sampling,
                    &graph,
                    0,
                    self.request.region,
                    held,
                    control,
                )
                .map_err(execution_error)?;
            let EffectFloatImageOutput::Region(image) = image else {
                panic!("a terminal native producer must honor the explicit Source region");
            };
            let input = image.prepare_input(self.request, 0, &mut |n| context.admit(n))?;
            let declared = input.image().unwrap();
            assert_eq!(declared.origin, [-2, -1]);
            assert_eq!(declared.extent, EffectFrameExtent::new(12, 6));
            assert_eq!(declared.roi, EffectPixelRoi::new(1, 3, 2, 2));
            let retained = input.retained_source_bytes();
            let pixel_bytes = std::mem::size_of::<[f32; 4]>();
            assert!(retained >= 4 * pixel_bytes && retained < 12 * 6 * pixel_bytes);
            Ok(input)
        }
    }
}

pub(super) fn run() {
    // SAFETY: the supervised test process owns this fixture before any worker starts.
    unsafe { std::env::set_var("MONDRIAN_OPENFX_PREFIX_REGION", "1") };
    let helper = std::path::PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary =
        std::path::PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY").unwrap());
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_SESSION_PROBE_MODE").unwrap(),
        "normal"
    );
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
        "uk.co.thefoundry.BasicGainPlugin",
    )
    .unwrap();
    let mut producer = instantiate_effect_node(producer_kind.clone()).unwrap();
    let producer_parameter = producer
        .properties
        .iter()
        .find(|(_, property)| matches!(property.static_value(), PropertyValue::Double(_)))
        .unwrap()
        .1
        .descriptor
        .parameter_id()
        .clone();
    producer
        .set_static_value_by_parameter(&producer_parameter, PropertyValue::Double(0.25))
        .unwrap();
    let mut consumer = instantiate_effect_node(consumer_kind.clone()).unwrap();
    let numeric: Vec<_> = consumer
        .properties
        .iter()
        .filter(|(_, property)| matches!(property.static_value(), PropertyValue::Double(_)))
        .map(|(_, property)| property.descriptor.parameter_id().clone())
        .collect();
    assert!(!numeric.is_empty());
    let toggles: Vec<_> = consumer
        .properties
        .iter()
        .filter(|(_, property)| matches!(property.static_value(), PropertyValue::Bool(_)))
        .map(|(_, property)| property.descriptor.parameter_id().clone())
        .collect();
    for id in toggles {
        consumer.set_static_value_by_parameter(&id, PropertyValue::Bool(false)).unwrap();
    }
    let mut bank = EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: 2,
        max_processor_bytes: 128 * 1024 * 1024,
        ..EffectExecutionSessionConfig::uncached(512 * 1024 * 1024)
    });
    let facts = Arc::new(Facts::default());
    let mut owners = std::collections::HashMap::new();
    let mut expected = None;
    for (gain, cancel_pixels, fetches) in [
        (2., false, false),
        (3., false, true),
        (4., true, true),
        (4., false, false),
        (5., false, true),
    ] {
        for id in &numeric {
            consumer.set_static_value_by_parameter(id, PropertyValue::Double(gain)).unwrap();
        }
        let authors = [producer.clone(), consumer.clone()];
        let saved = serde_json::to_value(&authors).unwrap();
        let program = producer_source::prepare_stack(&authors, ImageSampling::UNIT_SQUARE);
        let graph = program.evaluate(producer_source::at(2.25)).unwrap();
        let consumer_node = node_for_filter(&graph);
        let mut service = Sources {
            program: &program,
            graph: &graph,
            consumer: consumer_node,
            facts: facts.clone(),
            cancel_pixels,
        };
        let before = facts.requests.lock().unwrap().len();
        facts.stopped.store(false, Ordering::SeqCst);
        let mut stop = || {
            facts
                .stopped
                .load(Ordering::SeqCst)
                .then_some(EffectProcessorStopReason::Canceled)
        };
        let mut control = EffectProcessorControl::new(&mut stop);
        let result = control.with_borrowed_input_service(&mut service, |control| {
            bank.query_compiled_image_layout_f32(
                None,
                EffectFrameExtent::new(4, 3),
                producer_source::format(),
                ImageSampling::UNIT_SQUARE,
                &graph,
                0,
                control,
            )
        });
        assert_eq!(serde_json::to_value(&authors).unwrap(), saved);
        let events = facts.requests.lock().unwrap();
        assert_eq!(
            &events[before..],
            if fetches {
                vec![(false, producer_source::at(2.25))]
            } else {
                vec![]
            },
            "metadata walks do not demand pixels; repeated native handles share one delivery"
        );
        if cancel_pixels {
            assert!(matches!(
                result,
                Err(EffectFloatExecutionError::Stopped {
                    reason: EffectProcessorStopReason::Canceled
                })
            ));
            assert_eq!(
                control.stop_reason(),
                Some(EffectProcessorStopReason::Canceled)
            );
            assert_eq!(bank.diagnostics().processor_instances, 0);
            owners.clear();
        } else {
            let layout = result.unwrap();
            assert!(layout.raster().is_some());
            assert_eq!(*expected.get_or_insert(layout), layout);
            assert_eq!(bank.diagnostics().processor_instances, 2);
            let feedback = control.take_feedback().unwrap();
            for receipt in feedback.iter() {
                let identity = (
                    receipt.feedback.owner,
                    receipt.feedback.snapshot.native_owner(),
                );
                let previous = owners.entry(receipt.occurrence_id()).or_insert((identity, 0u64));
                assert_eq!(
                    previous.0, identity,
                    "same original owners during upstream work"
                );
                assert_eq!(receipt.feedback.snapshot.invocation(), previous.1 + 1);
                previous.1 = receipt.feedback.snapshot.invocation();
            }
            assert_eq!(owners.len(), 2);
        }
        assert!(!effect_extension_runtime_status(&producer_kind.key()).unwrap().disabled);
        assert!(!effect_extension_runtime_status(&consumer_kind.key()).unwrap().disabled);
    }
    bank.retire_processor_resources();
    assert_eq!(bank.diagnostics().processor_instances, 0);
}

fn node_for_filter(graph: &CompiledEffectGraph) -> EffectGraphNodeId {
    let nodes: Vec<_> = graph
        .graph()
        .nodes
        .iter()
        .filter(|node| {
            matches!(
                node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Custom { .. }, .. }
                    | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Custom { .. }, .. }
            )
        })
        .map(|node| node.id)
        .collect();
    assert_eq!(
        nodes.len(),
        1,
        "fixture has one direct-input Filter Definition"
    );
    nodes[0]
}
