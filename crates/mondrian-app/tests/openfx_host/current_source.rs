//! Real complete General output and padded Source -> official Basic, original bank.
use super::{app_host, fixture, producer_source};
use mondrian_core::{automation::PropertyValue, ImageSampling, Rational, SampleAspectRatio};
use mondrian_effects::*;

fn node(graph: &CompiledEffectGraph) -> EffectGraphNodeId {
    graph
        .graph()
        .nodes
        .iter()
        .find(|n| {
            matches!(
                n.kind,
                EffectGraphNodeKind::UnaryEffect { .. } | EffectGraphNodeKind::DomainEffect { .. }
            )
        })
        .expect("registered Filter's original single-image node")
        .id
}

fn viewport(sampling: ImageSampling) -> EffectFloatFrame {
    EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(4, 3),
        producer_source::format(),
        sampling,
        (0..12).map(|i| [i as f32 / 8. - 1., -2., 4., 1.5]).collect(),
    )
    .unwrap()
}

fn padded(sampling: ImageSampling) -> EffectFloatImage {
    let [sx, sy] = sampling.render_scale().map(|v| v.to_f64());
    let par = sampling.sample_aspect_ratio().to_f64();
    let frame = EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(6, 5),
        producer_source::format(),
        sampling,
        (0..30).map(|i| [i as f32 / 8. - 2., -3., 4., 1.5]).collect(),
    )
    .unwrap();
    EffectFloatImage::from_frame(frame, [-3, -1])
        .unwrap()
        .with_support(
            EffectImageSupport::new(
                [-1.875 * par / sx, -0.875 / sy, 1.875 * par / sx, 1.875 / sy],
                [-2, -1, 2, 2],
                [0, 3],
            )
            .unwrap(),
        )
        .unwrap()
}

fn invalid_support() -> [EffectFloatImage; 3] {
    let sampling = ImageSampling::UNIT_SQUARE;
    let inconsistent_grid = EffectFloatImage::from_frame(viewport(sampling), [0, 0])
        .unwrap()
        .with_support(EffectImageSupport::new([0.25, 0., 4.25, 3.], [0, 0, 4, 3], [0, 3]).unwrap())
        .unwrap();
    let tiny = EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(1, 1),
        producer_source::format(),
        sampling,
        vec![[-2., 4., 0.5, 1.5]],
    )
    .unwrap();
    let collapsed = EffectFloatImage::from_frame(tiny, [0, 1])
        .unwrap()
        .with_support(
            EffectImageSupport::new([0.125, 1e-300, 0.875, 1e-200], [0, 0, 1, 1], [0, 2]).unwrap(),
        )
        .unwrap();
    let unknown = EffectFloatImage::from_frame(viewport(sampling), [0, 0]).unwrap();
    [inconsistent_grid, collapsed, unknown]
}

/// The same compiler-selected current source remains available to lawful image
/// callbacks. Preparing this ready source only moves existing producer pixels;
/// its original Core work performs any requested ROI materialization.
struct CurrentSource<'a> {
    program: &'a PreparedEffectProgram,
    image: Option<EffectFloatImage>,
}

impl EffectProcessorInputService for CurrentSource<'_> {
    fn prepare_input(
        &mut self,
        stage: &CompiledEffectStageBinding,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        _: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        assert!(self.program.input_for_stage(stage).is_some());
        assert_eq!(request.time, producer_source::at(2.25));
        let image = self.image.as_ref().expect("one immutable current source");
        let metadata = matches!(request.region,
            EffectProcessorInputRegion::PixelBounds { min, max }
                if min[0] == max[0] || min[1] == max[1]);
        if metadata {
            PreparedEffectProcessorInput::from_producer_layout(image.layout(), request, 0, admit)
        } else {
            PreparedEffectProcessorInput::from_producer_image(
                self.image.take().unwrap(),
                request,
                0,
                admit,
            )
        }
    }
}

fn copy_source(image: &EffectFloatImage) -> EffectFloatImage {
    let layout = image.layout();
    let value = if let Some((frame, origin)) = image.image() {
        EffectFloatImage::from_frame(frame.clone(), origin).unwrap()
    } else {
        EffectFloatImage::empty(layout.format(), layout.sampling()).unwrap()
    };
    value.with_support(layout.support().unwrap()).unwrap()
}

fn assert_pixels(output: &EffectFloatImage, input: EffectFloatImageInput<'_>) {
    assert_eq!(output.layout().format(), input.layout().format());
    assert_eq!(output.layout().sampling(), input.layout().sampling());
    let expected_raster = match input {
        EffectFloatImageInput::Viewport(frame) => Some((frame.extent(), [0, 0])),
        EffectFloatImageInput::Complete(image) => {
            let support = image.layout().support().unwrap();
            let actual = output.layout().support().unwrap();
            assert_eq!(
                actual.continuous_region().map(f64::to_bits),
                support.continuous_region().map(f64::to_bits)
            );
            assert_eq!(actual.pixel_region(), support.pixel_region());
            assert_eq!(actual.raster_reference(), support.raster_reference());
            support.raster_bounds().unwrap().map(|[x1, y1, x2, y2]| {
                (
                    EffectFrameExtent::new((x2 - x1) as u32, (y2 - y1) as u32),
                    [x1 as i32, y1 as i32],
                )
            })
        }
        EffectFloatImageInput::Layout(_) => panic!("pixel oracle requires actual source pixels"),
    };
    assert_eq!(output.layout().raster(), expected_raster);
    let Some((actual, [ox, oy])) = output.image() else {
        assert!(expected_raster.is_none());
        assert_eq!(output.retained_bytes(), 0);
        return;
    };
    let source = input.frame().expect("pixel oracle requires actual source pixels");
    let (source_extent, [sx, sy]) = input.layout().raster().unwrap();
    for (index, pixel) in actual.pixels().iter().enumerate() {
        let x = i64::from(ox) + (index % actual.width() as usize) as i64 - i64::from(sx);
        let y = i64::from(oy) + (index / actual.width() as usize) as i64 - i64::from(sy);
        assert!((0..i64::from(source_extent.width())).contains(&x));
        assert!((0..i64::from(source_extent.height())).contains(&y));
        let expected = source.pixels()[y as usize * source_extent.width() as usize + x as usize];
        assert_eq!(
            pixel.map(f32::to_bits),
            expected.map(|v| (2. * v).to_bits()),
            "pixel {index}"
        );
    }
}

/// InstanceChanged(UserEdited) may fetch Source even when the enclosing request
/// only asks for output metadata. Two native handles must share one admitted
/// current image without requiring an eager pixel payload.
pub(super) fn callback_queries() {
    let helper = std::path::PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary =
        std::path::PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY").unwrap());
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_SESSION_PROBE_MODE").unwrap(),
        "normal"
    );
    let inspection = app_host::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let kind = app_host::openfx_effect::register_selected_openfx_filter(
        &helper,
        &inspection,
        "uk.co.thefoundry.BasicGainPlugin",
    )
    .unwrap();
    let mut author = instantiate_effect_node(kind.clone()).unwrap();
    let edits: Vec<_> = author
        .properties
        .iter()
        .filter_map(|(_, property)| {
            let value = match property.static_value() {
                PropertyValue::Double(_) => PropertyValue::Double(2.),
                PropertyValue::Bool(_) => PropertyValue::Bool(false),
                _ => return None,
            };
            Some((property.descriptor.parameter_id().clone(), value))
        })
        .collect();
    assert!(edits.iter().any(|(_, value)| matches!(value, PropertyValue::Double(_))));
    for (id, value) in &edits {
        author.set_static_value_by_parameter(id, value.clone()).unwrap();
    }
    let sampling = ImageSampling::UNIT_SQUARE;
    let frame = viewport(sampling);
    let source = EffectFloatImage::from_frame(frame.clone(), [0, 0])
        .unwrap()
        .with_support(EffectImageSupport::new([0., 0., 4., 3.], [0, 0, 4, 3], [0, 3]).unwrap())
        .unwrap();
    let shifted = EffectFloatImage::from_frame(frame.clone(), [1, 0])
        .unwrap()
        .with_support(EffectImageSupport::new([1., 0., 5., 3.], [1, 0, 5, 3], [0, 3]).unwrap())
        .unwrap();
    let empty = EffectFloatImage::empty(frame.format(), sampling)
        .unwrap()
        .with_support(EffectImageSupport::new([0.; 4], [0; 4], [0, 3]).unwrap())
        .unwrap();
    let initial = producer_source::prepare(&author, sampling)
        .evaluate(producer_source::at(2.25))
        .unwrap();
    for (id, value) in &edits {
        if matches!(value, PropertyValue::Double(_)) {
            author.set_static_value_by_parameter(id, PropertyValue::Double(3.)).unwrap();
        }
    }
    let saved_author = serde_json::to_value(&author).unwrap();
    let program = producer_source::prepare(&author, sampling);
    let graph = program.evaluate(producer_source::at(2.25)).unwrap();
    let mut expected = None;
    for (lazy, delivered) in [
        (false, &source),
        (true, &shifted),
        (true, &empty),
        (true, &source),
    ] {
        // Initial synchronization is not a user edit. Change explicit values on
        // the retained owner to execute the probe's UserEdited lifetime check.
        let mut bank = EffectExecutionSession::new(EffectExecutionSessionConfig {
            max_processor_instances: 1,
            max_processor_bytes: 128 * 1024 * 1024,
            ..EffectExecutionSessionConfig::uncached(512 * 1024 * 1024)
        });
        let mut control = EffectProcessorControl::uncancelled();
        bank.query_processor_image_layout_f32(
            &initial,
            node(&initial),
            Some(EffectFloatImageInput::Complete(source.view())),
            frame.extent(),
            frame.format(),
            sampling,
            0,
            &mut control,
        )
        .unwrap();
        let initial_feedback = control.take_feedback().unwrap();
        assert_eq!(initial_feedback.len(), 1);
        let first = &initial_feedback.iter().next().unwrap().feedback;
        assert_eq!(first.snapshot.invocation(), 1);
        let owner = (first.owner, first.snapshot.native_owner());
        let mut service = CurrentSource {
            program: &program,
            image: Some(copy_source(delivered)),
        };
        let input = if lazy {
            EffectFloatImageInput::Layout(source.layout())
        } else {
            EffectFloatImageInput::Complete(source.view())
        };
        let result = control.with_borrowed_input_service(&mut service, |control| {
            bank.query_processor_image_layout_f32(
                &graph,
                node(&graph),
                Some(input),
                frame.extent(),
                frame.format(),
                sampling,
                0,
                control,
            )
        });
        if delivered.layout() != source.layout() {
            assert!(
                matches!(result,
                Err(EffectFloatExecutionError::CustomProcessor(
                    EffectExecutionError::InputUnavailable { ref reason }
                )) if reason.contains("original current port geometry")),
                "changed input is a source failure: {result:?}"
            );
            assert!(service.image.is_none());
            assert!(control.take_feedback().unwrap().is_empty());
            assert_eq!(bank.diagnostics().processor_instances, 0);
            assert!(
                !effect_extension_runtime_status(&kind.key()).unwrap().disabled,
                "upstream errors must not quarantine the waiting plugin"
            );
            continue;
        }
        let layout = result.unwrap_or_else(|error| panic!("edited lazy={lazy}: {error:?}"));
        assert_eq!(
            service.image.is_none(),
            lazy,
            "one lazy delivery supplies both handles"
        );
        assert_eq!(*expected.get_or_insert(layout), layout);
        let feedback = control.take_feedback().unwrap();
        assert_eq!(feedback.len(), 1);
        let receipt = &feedback.iter().next().unwrap().feedback;
        assert_eq!((receipt.owner, receipt.snapshot.native_owner()), owner);
        assert_eq!(receipt.snapshot.invocation(), 2);
        bank.retire_processor_resources();
        assert_eq!(bank.diagnostics().processor_instances, 0);
        assert!(!effect_extension_runtime_status(&kind.key()).unwrap().disabled);
        assert_eq!(serde_json::to_value(&author).unwrap(), saved_author);
    }
}

pub(super) fn run() {
    let (helper, inspection, plugin, _) = fixture::selected(super::describe_public);
    let producer_kind = app_host::openfx_effect::register_selected_openfx_version(
        &helper,
        &inspection,
        &plugin,
        app_host::openfx_host::OpenFxContext::General,
    )
    .unwrap();
    let basic =
        std::path::PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_REFERENCE_BINARY").unwrap());
    let inspection = app_host::openfx_adapter::inspect_openfx_binary(&helper, &basic).unwrap();
    let consumer_kind = app_host::openfx_effect::register_selected_openfx_filter(
        &helper,
        &inspection,
        "uk.co.thefoundry.BasicGainPlugin",
    )
    .unwrap();
    let sampling = [
        ImageSampling::UNIT_SQUARE,
        ImageSampling::new(
            SampleAspectRatio::new(3, 2).unwrap(),
            [Rational::new(1, 2), Rational::new(2, 3)],
        )
        .unwrap(),
    ];
    for complete_first in [false, true] {
        let mut producer = instantiate_effect_node(producer_kind.clone()).unwrap();
        let producer_parameter =
            producer.properties.iter().next().unwrap().1.descriptor.parameter_id().clone();
        let mut consumer = instantiate_effect_node(consumer_kind.clone()).unwrap();
        // Pinned Basic's numeric gains are all explicit; disabled component
        // scaling makes only the master effective. Never infer an ID from labels.
        let edits: Vec<_> = consumer
            .properties
            .iter()
            .filter_map(|(_, p)| {
                let value = match p.static_value() {
                    PropertyValue::Double(_) => PropertyValue::Double(2.),
                    PropertyValue::Bool(_) => PropertyValue::Bool(false),
                    _ => return None,
                };
                Some((p.descriptor.parameter_id().clone(), value))
            })
            .collect();
        assert!(edits.iter().any(|(_, v)| matches!(v, PropertyValue::Double(_))));
        assert_eq!(
            edits.iter().filter(|(_, v)| matches!(v, PropertyValue::Bool(_))).count(),
            1
        );
        for (id, value) in edits {
            consumer.set_static_value_by_parameter(&id, value).unwrap();
        }
        let saved_author = serde_json::to_value(&consumer).unwrap();
        let program = producer_source::prepare(&consumer, sampling[0]);
        let graph = program.evaluate(producer_source::at(2.25)).unwrap();
        let mut bank = EffectExecutionSession::new(EffectExecutionSessionConfig {
            max_processor_instances: 2,
            max_processor_bytes: 128 * 1024 * 1024,
            ..EffectExecutionSessionConfig::uncached(512 * 1024 * 1024)
        });
        let mut owner = None;
        let mut invocation = 0;
        let mut retained = None;
        let order = if complete_first {
            [1, 0, 2, 3, 4, 5, 6, 7]
        } else {
            [0, 1, 2, 3, 4, 5, 6, 7]
        };
        for case in order {
            let actual_sampling = sampling[usize::from(case == 5 || case == 6)];
            let eager = viewport(actual_sampling);
            let complete = match case {
                2 => Some(padded(actual_sampling)),
                1 | 3 | 4 | 5 => {
                    let value = match case {
                        3 => 0.125,
                        4 => -0.25,
                        _ => 0.25,
                    };
                    producer
                        .set_static_value_by_parameter(
                            &producer_parameter,
                            PropertyValue::Double(value),
                        )
                        .unwrap();
                    let prepared = producer_source::prepare(&producer, actual_sampling);
                    let compiled = prepared.evaluate(producer_source::at(2.25)).unwrap();
                    let source = compiled
                        .graph()
                        .nodes
                        .iter()
                        .find(|n| matches!(n.kind, EffectGraphNodeKind::CustomSource { .. }))
                        .unwrap()
                        .id;
                    let mut control = EffectProcessorControl::uncancelled();
                    let image = bank
                        .produce_processor_image_f32(
                            &compiled,
                            source,
                            None,
                            eager.extent(),
                            eager.format(),
                            actual_sampling,
                            0,
                            &mut control,
                        )
                        .unwrap();
                    if let Some((frame, _)) = image.image() {
                        assert!(frame.pixels().iter().all(|p| p[2..] == [-2., 1.5]));
                    }
                    assert!(!control.take_feedback().unwrap().is_empty());
                    Some(image)
                }
                _ => None,
            };
            let entering =
                complete.as_ref().map_or(EffectFloatImageInput::Viewport(&eager), |image| {
                    EffectFloatImageInput::Complete(image.view())
                });
            let saved_input = entering.frame().map(|f| f.pixels().to_vec());
            let mut control = EffectProcessorControl::uncancelled();
            let layout = bank
                .query_processor_image_layout_f32(
                    &graph,
                    node(&graph),
                    Some(entering),
                    eager.extent(),
                    eager.format(),
                    actual_sampling,
                    0,
                    &mut control,
                )
                .unwrap();
            let first = control.take_feedback().unwrap();
            let receipt = first.iter().next().unwrap();
            let identity = (
                receipt.feedback.owner,
                receipt.feedback.snapshot.native_owner(),
            );
            assert_eq!(*owner.get_or_insert(identity), identity);
            invocation += 1;
            assert_eq!(receipt.feedback.snapshot.invocation(), invocation);
            if let Some(source) = &complete {
                let metadata = EffectFloatImageInput::Layout(source.layout());
                assert_eq!(metadata.retained_bytes(), 0);
                if source.layout().raster().is_some() {
                    let refused = bank.query_processor_image_layout_f32(
                        &graph,
                        node(&graph),
                        Some(metadata),
                        eager.extent(),
                        eager.format(),
                        actual_sampling,
                        0,
                        &mut control,
                    );
                    assert!(matches!(
                        refused,
                        Err(EffectFloatExecutionError::CustomProcessor(
                            EffectExecutionError::InputUnavailable { .. }
                        ))
                    ));
                    assert!(control.take_feedback().unwrap().is_empty());
                }
                let mut service = CurrentSource {
                    program: &program,
                    image: Some(copy_source(source)),
                };
                let queried = control
                    .with_borrowed_input_service(&mut service, |control| {
                        bank.query_processor_image_layout_f32(
                            &graph,
                            node(&graph),
                            Some(metadata),
                            eager.extent(),
                            eager.format(),
                            actual_sampling,
                            0,
                            control,
                        )
                    })
                    .unwrap();
                assert_eq!(
                    queried, layout,
                    "metadata and actual input share the same RoD"
                );
                assert!(
                    service.image.is_some(),
                    "official Basic query performs no pixel fetch"
                );
                let feedback = control.take_feedback().unwrap();
                assert_eq!(feedback.len(), 1);
                let receipt = feedback.iter().next().unwrap();
                assert_eq!(
                    (
                        receipt.feedback.owner,
                        receipt.feedback.snapshot.native_owner()
                    ),
                    identity
                );
                invocation += 1;
                assert_eq!(receipt.feedback.snapshot.invocation(), invocation);
            }
            let output = bank
                .produce_processor_image_f32(
                    &graph,
                    node(&graph),
                    Some(entering),
                    eager.extent(),
                    eager.format(),
                    actual_sampling,
                    0,
                    &mut control,
                )
                .unwrap();
            assert_eq!(output.layout(), layout);
            assert_pixels(&output, entering);
            let next = control.take_feedback().unwrap();
            let receipt = next.iter().next().unwrap();
            assert_eq!(
                (
                    receipt.feedback.owner,
                    receipt.feedback.snapshot.native_owner()
                ),
                identity
            );
            invocation += 1;
            assert_eq!(receipt.feedback.snapshot.invocation(), invocation);
            assert_eq!(entering.frame().map(|f| f.pixels().to_vec()), saved_input);
            assert_eq!(serde_json::to_value(&consumer).unwrap(), saved_author);
            if retained.is_none() && output.image().is_some() {
                let saved = output.image().unwrap().0.pixels().to_vec();
                retained = Some((output, saved));
            }
            if case == 0 {
                for invalid in invalid_support() {
                    let result = bank.query_processor_image_layout_f32(
                        &graph,
                        node(&graph),
                        Some(EffectFloatImageInput::Complete(invalid.view())),
                        eager.extent(),
                        eager.format(),
                        actual_sampling,
                        0,
                        &mut control,
                    );
                    assert!(
                        matches!(
                            result,
                            Err(EffectFloatExecutionError::CustomProcessor(
                                EffectExecutionError::InputUnavailable { .. }
                            ))
                        ),
                        "invalid support must fail before native work: {result:?}"
                    );
                    assert!(control.take_feedback().unwrap().is_empty());
                    assert!(
                        !effect_extension_runtime_status(&consumer_kind.key()).unwrap().disabled
                    );
                }
                // The next real call must keep the owner and next serial. An
                // authored source error is neither an empty image nor a fault
                // that authorizes retirement/replay of this healthy instance.
            }
        }
        bank.retire_processor_resources();
        assert_eq!(bank.diagnostics().processor_instances, 0);
        let (image, saved) = retained.unwrap();
        assert_eq!(image.image().unwrap().0.pixels(), saved);
        assert!(!effect_extension_runtime_status(&consumer_kind.key()).unwrap().disabled);
    }
    run_prefix(&producer_kind, &consumer_kind, sampling);
}

/// The actual compiled schedule now owns both native actions. No hand-written
/// producer traversal or viewport staging substitutes for the complete prefix.
fn run_prefix(
    producer_kind: &EffectType,
    consumer_kind: &EffectType,
    sampling: [ImageSampling; 2],
) {
    let mut producer = instantiate_effect_node(producer_kind.clone()).unwrap();
    let parameter = producer.properties.iter().next().unwrap().1.descriptor.parameter_id().clone();
    let mut consumer = instantiate_effect_node(consumer_kind.clone()).unwrap();
    let edits: Vec<_> = consumer
        .properties
        .iter()
        .filter_map(|(_, p)| {
            let value = match p.static_value() {
                PropertyValue::Double(_) => PropertyValue::Double(2.),
                PropertyValue::Bool(_) => PropertyValue::Bool(false),
                _ => return None,
            };
            Some((p.descriptor.parameter_id().clone(), value))
        })
        .collect();
    for (id, value) in edits {
        consumer.set_static_value_by_parameter(&id, value).unwrap();
    }
    let mut bank = EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: 2,
        max_processor_bytes: 128 * 1024 * 1024,
        ..EffectExecutionSessionConfig::uncached(512 * 1024 * 1024)
    });
    let mut owners = std::collections::HashMap::new();
    let mut producer_renders = 0.;
    // Project geometry is an instance key. Only image sampling changes here;
    // changing project PAR would correctly retire/reprepare both owners.
    let project_sampling = ImageSampling::UNIT_SQUARE;
    for sampling in sampling {
        for value in [0.25, 0.125, -0.25, 0.25] {
            producer
                .set_static_value_by_parameter(&parameter, PropertyValue::Double(value))
                .unwrap();
            let producer_graph = producer_source::prepare(&producer, project_sampling)
                .evaluate(producer_source::at(2.25))
                .unwrap();
            let source = producer_graph
                .graph()
                .nodes
                .iter()
                .find(|node| matches!(node.kind, EffectGraphNodeKind::CustomSource { .. }))
                .unwrap()
                .id;
            let nominal = EffectFrameExtent::new(4, 3);
            let baseline = bank
                .produce_processor_image_f32(
                    &producer_graph,
                    source,
                    None,
                    nominal,
                    producer_source::format(),
                    sampling,
                    0,
                    &mut EffectProcessorControl::uncancelled(),
                )
                .unwrap();
            // GeneralProbe deliberately writes its native Render counter into
            // R. The standalone reference Render and compiled-graph Render are
            // consecutive stateful calls, not interchangeable cached images.
            let expected = if let Some((frame, origin)) = baseline.image() {
                producer_renders += 1.;
                assert!(frame.pixels().iter().all(|pixel| pixel[0] == producer_renders),
                    "baseline R {:?}, expected {producer_renders}, parameter {value}, sampling {sampling:?}, bank {:?}, declared Filter storage {:?}",
                    frame.pixels().first(), bank.diagnostics(), app_host::openfx_host::OpenFxFilterSession::storage(nominal.width(), nominal.height()));
                producer_renders += 1.; // exactly one Render in the whole prefix
                let frame = EffectFloatFrame::from_pixels(
                    frame.extent(),
                    frame.format(),
                    frame.sampling(),
                    frame.pixels().iter().map(|p| [producer_renders, p[1], p[2], p[3]]).collect(),
                )
                .unwrap();
                EffectFloatImage::from_frame(frame, origin)
                    .unwrap()
                    .with_support(baseline.layout().support().unwrap())
                    .unwrap()
            } else {
                baseline
            };
            let graph = producer_source::prepare_stack(
                &[producer.clone(), consumer.clone()],
                project_sampling,
            )
            .evaluate(producer_source::at(2.25))
            .unwrap();
            let mut control = EffectProcessorControl::uncancelled();
            let output = bank
                .execute_compiled_image_f32(
                    None,
                    nominal,
                    producer_source::format(),
                    sampling,
                    &graph,
                    0,
                    &mut control,
                )
                .unwrap();
            assert_pixels(&output, EffectFloatImageInput::Complete(expected.view()));
            let feedback = control.take_feedback().unwrap();
            assert_eq!(
                bank.diagnostics().processor_instances,
                2,
                "this fixture grants both owners: {:?}",
                bank.diagnostics()
            );
            assert_eq!(
                feedback.iter().count(),
                2,
                "both original native actions actually entered"
            );
            for receipt in feedback.iter() {
                let identity = (
                    receipt.feedback.owner,
                    receipt.feedback.snapshot.native_owner(),
                );
                assert_eq!(
                    *owners.entry(receipt.occurrence_id()).or_insert(identity),
                    identity,
                    "geometry, sampling and connected empty changes keep original owners"
                );
            }
        }
    }
    assert_eq!(owners.len(), 2);
    run_cpu_prefix(consumer_kind, sampling);
    bank.retire_processor_resources();
    assert_eq!(bank.diagnostics().processor_instances, 0);
}

fn run_cpu_prefix(consumer_kind: &EffectType, samplings: [ImageSampling; 2]) {
    let configure = |gain: f64| {
        let mut author = instantiate_effect_node(consumer_kind.clone()).unwrap();
        let edits: Vec<_> = author
            .properties
            .iter()
            .filter_map(|(_, p)| {
                let value = match p.static_value() {
                    PropertyValue::Double(_) => PropertyValue::Double(gain),
                    PropertyValue::Bool(_) => PropertyValue::Bool(false),
                    _ => return None,
                };
                Some((p.descriptor.parameter_id().clone(), value))
            })
            .collect();
        for (id, value) in edits {
            author.set_static_value_by_parameter(&id, value).unwrap();
        }
        author
    };
    let first = configure(0.5);
    let last = configure(2.);
    let mut grain = instantiate_effect_node(EffectType::Grain).unwrap();
    grain
        .set_static_value_by_parameter(
            &EffectType::Grain.parameter_id("amount").expect("builtin Grain amount identity"),
            PropertyValue::Float(0.25),
        )
        .unwrap();
    let mut bank = EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: 2,
        max_processor_bytes: 128 * 1024 * 1024,
        ..EffectExecutionSessionConfig::uncached(512 * 1024 * 1024)
    });
    for sampling in samplings {
        let image = padded(sampling);
        let support = image.layout().support().unwrap();
        let (mut pixels, origin) = image.into_image().unwrap();
        for pixel in pixels.pixels_mut() {
            pixel[3] = 1.;
        }
        let input = EffectFloatImage::from_frame(pixels, origin)
            .unwrap()
            .with_support(support)
            .unwrap();
        let graph =
            producer_source::prepare_stack(&[first.clone(), grain.clone(), last.clone()], sampling)
                .evaluate(producer_source::at(2.25))
                .unwrap();
        let mut control = EffectProcessorControl::uncancelled();
        let output = bank
            .execute_compiled_image_f32(
                Some(&input),
                EffectFrameExtent::new(4, 3),
                input.layout().format(),
                sampling,
                &graph,
                37,
                &mut control,
            )
            .unwrap();
        let receipt = control.take_feedback().unwrap();
        assert_eq!(receipt.iter().count(), 2);
        assert_eq!(output.layout().support(), input.layout().support());
        assert_eq!(output.layout().sampling(), sampling);
        assert_eq!(output.image().unwrap().1, [-2, 1]);
        assert!(output.image().unwrap().0.pixels().iter().all(|pixel| pixel[3] == 1.));
        let bounds = support.raster_bounds().unwrap().unwrap();
        let extent = EffectFrameExtent::new(
            (bounds[2] - bounds[0]) as u32,
            (bounds[3] - bounds[1]) as u32,
        );
        let source = input.image().unwrap().0;
        let mut tight = Vec::new();
        for y in bounds[1]..bounds[3] {
            for x in bounds[0]..bounds[2] {
                let pixel = source.pixels()[(y - i64::from(origin[1])) as usize
                    * source.width() as usize
                    + (x - i64::from(origin[0])) as usize];
                tight.push([pixel[0], pixel[1], pixel[2], 0.5]);
            }
        }
        let reference = EffectFloatImage::from_frame(
            EffectFloatFrame::from_pixels(
                extent,
                producer_source::format()
                    .with_alpha(mondrian_core::ColorFrameAlpha::StraightCoverage),
                sampling,
                tight,
            )
            .unwrap(),
            [-2, 1],
        )
        .unwrap()
        .with_support(support)
        .unwrap();
        let grain_only = producer_source::prepare(&grain, sampling)
            .evaluate(producer_source::at(2.25))
            .unwrap();
        let expected = bank
            .execute_compiled_image_f32(
                Some(&reference),
                EffectFrameExtent::new(4, 3),
                reference.layout().format(),
                sampling,
                &grain_only,
                37,
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        for (actual, expected) in output
            .image()
            .unwrap()
            .0
            .pixels()
            .iter()
            .zip(expected.image().unwrap().0.pixels())
        {
            assert_eq!(
                actual.map(f32::to_bits),
                expected.map(|value| (2. * value).to_bits())
            );
        }
    }
    bank.retire_processor_resources();
}
