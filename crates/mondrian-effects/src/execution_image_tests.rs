use crate::*;

#[test]
fn borrowed_raster_keeps_its_reference_and_rejects_equal_area_shape_mismatch() {
    let extent = EffectFrameExtent::new(2, 2);
    let nominal = EffectFrameExtent::new(4, 3);
    let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        mondrian_core::ColorFrameAlpha::PremultipliedFloat,
    );
    let pixels = vec![[2., -1., 3., 1.5]; 4];
    let input = EffectFloatFrameView::new(extent, format, sampling, &pixels);
    let support =
        EffectImageSupport::rectangular_raster(extent, [-3, -2], nominal, sampling).unwrap();
    let layout = EffectFloatImageLayout::new(Some((extent, [-3, -2])), format, sampling)
        .unwrap()
        .with_support(support)
        .unwrap();
    let graph = identity_compiled_effect_graph().unwrap();
    let mut session =
        EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(1024 * 1024));
    let actual = super::execute_borrowed_scalar_image_from_frame_on_bank(
        &mut session.processor_execution(),
        input,
        Some(layout),
        nominal,
        &graph,
        17,
        crate::EffectProcessorInputRegion::FullFrame,
        &[],
        &mut 0,
        &mut EffectProcessorControl::uncancelled(),
    )
    .unwrap()
    .into_complete();
    assert_eq!(actual.layout(), layout);
    assert_eq!(actual.image().unwrap().0.pixels(), pixels);
    let wrong = EffectFloatImageLayout::new(
        Some((EffectFrameExtent::new(1, 4), [-3, -2])),
        format,
        sampling,
    )
    .unwrap();
    let error = super::execute_borrowed_scalar_image_from_frame_on_bank(
        &mut session.processor_execution(),
        input,
        Some(wrong),
        nominal,
        &graph,
        17,
        crate::EffectProcessorInputRegion::FullFrame,
        &[],
        &mut 0,
        &mut EffectProcessorControl::uncancelled(),
    )
    .unwrap_err();
    assert!(matches!(
        error,
        EffectFloatExecutionError::FrameContract(
            EffectFloatFrameError::RasterLayoutMismatch { .. }
        )
    ));
    assert_eq!(pixels, vec![[2., -1., 3., 1.5]; 4]);
}

use mondrian_core::{
    types::BlendMode, ColorFrameAlpha, EffectId, ImageSampling, TimelineTime, WorkingColorSpace,
};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};

#[test]
fn borrowed_viewport_complete_entry_keeps_known_support_pixels_and_original_admission() {
    let (op, probe) = custom(None, None);
    let graph = compile_reference_effect_graph(&EffectRenderPlan { ops: vec![op] }).unwrap();
    let extent = EffectFrameExtent::new(3, 2);
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::PremultipliedFloat,
    );
    let sampling = ImageSampling::UNIT_SQUARE;
    let frame = EffectFloatFrame::from_pixels(
        extent,
        format,
        sampling,
        (0..6).map(|i| [i as f32 - 2., -3., 4., 1.5]).collect(),
    )
    .unwrap();
    let saved = frame.pixels().to_vec();
    let support =
        super::image_values::rectangular_support(extent, [0, 0], extent, sampling).unwrap();
    let complete = EffectFloatImage::from_frame(frame.clone(), [0, 0])
        .unwrap()
        .with_support(support)
        .unwrap();
    let mut reference = session(64 * 1024);
    let expected = reference
        .execute_compiled_image_f32(
            Some(&complete),
            extent,
            format,
            sampling,
            &graph,
            37,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
    let raster_bytes = std::mem::size_of_val(frame.pixels());
    // One caller raster and one returned raster fit. A scalar Source copy
    // would exhaust the working grant before the complete result can publish.
    let mut owner = session(2 * raster_bytes + ACTIVE);
    let actual = owner
        .execute_compiled_image_from_frame_f32(
            frame.view(),
            &graph,
            37,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
    assert_eq!(actual.layout(), expected.layout());
    assert_eq!(actual.layout().support(), Some(support));
    assert_eq!(
        actual.image().unwrap().0.pixels(),
        expected.image().unwrap().0.pixels()
    );
    assert_eq!(frame.pixels(), saved);
    assert_eq!(
        probe.input_backing.lock().unwrap().last().copied(),
        Some((frame.pixels().as_ptr() as usize, raster_bytes)),
    );
    assert_eq!(owner.diagnostics().processor_instances, 1);
    assert_eq!(owner.diagnostics().cache_entries, 0);
    assert!(probe
        .inputs
        .lock()
        .unwrap()
        .iter()
        .flatten()
        .all(|layout| layout.support() == Some(support)));
    let calls = probe.calls.load(Ordering::SeqCst);
    let created = probe.created.load(Ordering::SeqCst);
    let mut denied = session(0);
    assert!(matches!(
        denied.execute_compiled_image_from_frame_f32(
            frame.view(),
            &graph,
            37,
            &mut EffectProcessorControl::uncancelled()
        ),
        Err(EffectFloatExecutionError::WorkingSetBudgetExceeded { .. })
    ));
    assert_eq!(probe.calls.load(Ordering::SeqCst), calls);
    assert_eq!(probe.created.load(Ordering::SeqCst), created);
}
fn format(alpha: ColorFrameAlpha) -> EffectValueFormat {
    EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        alpha,
    )
}
fn session(bytes: usize) -> EffectExecutionSession {
    EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: 8,
        max_processor_bytes: 8192,
        ..EffectExecutionSessionConfig::uncached(bytes)
    })
}
fn execute(
    bank: &mut EffectExecutionSession,
    input: Option<&EffectFloatImage>,
    graph: &CompiledEffectGraph,
    nominal: EffectFrameExtent,
    control: &mut EffectProcessorControl<'_>,
) -> Result<EffectFloatImage, EffectFloatExecutionError> {
    bank.execute_compiled_image_f32(
        input,
        nominal,
        input.map_or(format(ColorFrameAlpha::PremultipliedFloat), |image| {
            image.layout().format()
        }),
        input.map_or(ImageSampling::UNIT_SQUARE, |image| {
            image.layout().sampling()
        }),
        graph,
        37,
        control,
    )
}
fn query(
    bank: &mut EffectExecutionSession,
    input: Option<EffectFloatImageLayout>,
    graph: &CompiledEffectGraph,
    nominal: EffectFrameExtent,
    control: &mut EffectProcessorControl<'_>,
) -> Result<EffectFloatImageLayout, EffectFloatExecutionError> {
    bank.query_compiled_image_layout_f32(
        input,
        nominal,
        input.map_or(
            format(ColorFrameAlpha::PremultipliedFloat),
            EffectFloatImageLayout::format,
        ),
        input.map_or(ImageSampling::UNIT_SQUARE, EffectFloatImageLayout::sampling),
        graph,
        37,
        control,
    )
}
fn image(
    origin: [i32; 2],
    extent: EffectFrameExtent,
    pixels: Vec<[f32; 4]>,
    alpha: ColorFrameAlpha,
) -> EffectFloatImage {
    EffectFloatImage::from_frame(
        EffectFloatFrame::from_pixels(extent, format(alpha), ImageSampling::UNIT_SQUARE, pixels)
            .unwrap(),
        origin,
    )
    .unwrap()
}
fn padded(origin: [i32; 2], values: Vec<[f32; 4]>) -> EffectFloatImage {
    let extent = EffectFrameExtent::new(3, 2);
    let mut pixels = vec![[8192., -4096., 2048., 1.]; 5 * 4];
    for row in 0..2 {
        pixels[(row + 1) * 5 + 1..(row + 1) * 5 + 4].copy_from_slice(&values[row * 3..row * 3 + 3]);
    }
    let support = EffectImageSupport::new(
        [0.125, 0.125, 2.875, 1.875],
        [0, 0, i64::from(extent.width()), i64::from(extent.height())],
        [i64::from(origin[0]), i64::from(origin[1]) + 2],
    )
    .unwrap();
    image(
        [origin[0] - 1, origin[1] - 1],
        EffectFrameExtent::new(5, 4),
        pixels,
        ColorFrameAlpha::StraightCoverage,
    )
    .with_support(support)
    .unwrap()
}
fn linear(ops: Vec<EffectRenderOp>) -> Arc<CompiledEffectGraph> {
    compile_reference_effect_graph(&EffectRenderPlan { ops }).unwrap()
}

fn ordered_probe(
    interactive_preview: bool,
    retained_bytes: usize,
) -> (PreparedEffectProgram, Arc<Probe>, mondrian_core::Rational) {
    use mondrian_core::{Rational, SampleAspectRatio, TimelineTimeRange};

    let key = format!("test.complete-image.sequence.{}", EffectId::new());
    let probe = Arc::new(Probe {
        interactive_preview,
        retained_bytes,
        ..Probe::default()
    });
    register_effect_definition(
        EffectDefinition::new(
            &key,
            "Ordered probe",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            state_model: EffectStateModel::StatefulSequential,
            resource_lifetime: EffectResourceLifetime::ContinuitySession,
            roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
            ..EffectExecutionContract::IDENTITY
        })
        .with_custom_float_processor_factory(
            Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
            None,
            EffectCachePolicy::Deterministic,
            Arc::new(Factory {
                probe: probe.clone(),
                source: None,
                nested: None,
                legacy: None,
                query: true,
            }),
        ),
    )
    .unwrap();
    let effect_type = EffectType::External(key);
    assert!(effect_library_types().contains(&effect_type));
    let effect = instantiate_effect_node(effect_type).unwrap();
    let rate = Rational::new(24000, 1001);
    let program = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        &[effect],
        &[],
        &[],
        &[],
        WorkingColorSpace::LinearRec709,
        EffectFrameContext::new(
            rate,
            EffectProjectGeometry::new(2, 1, SampleAspectRatio::SQUARE).unwrap(),
            TimelineTimeRange::new(ordered_probe_time(-2, rate), ordered_probe_time(4, rate))
                .unwrap(),
        )
        .unwrap(),
        &LutPreparationCache::uncached(),
    )
    .unwrap();
    (program, probe, rate)
}

fn ordered_probe_time(frame: i64, rate: mondrian_core::Rational) -> TimelineTime {
    TimelineTime::new(frame * rate.den, rate.num).unwrap()
}

#[test]
fn ordered_image_graph_pins_its_single_owner_through_optional_residency_pressure() {
    let retained = ACTIVE / 2;
    let (program, probe, rate) = ordered_probe(false, retained);
    let graphs: Vec<_> = (-2..=1)
        .map(|frame| program.evaluate(ordered_probe_time(frame, rate)).unwrap())
        .collect();
    let mut preflight = EffectSequentialRenderPreflight::default();
    for graph in &graphs {
        assert_eq!(graph.output_cache_policy(), EffectCachePolicy::Uncacheable);
        preflight.observe_graph(graph).unwrap();
    }
    let mut owner = EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: 1,
        max_processor_bytes: retained - 1,
        ..EffectExecutionSessionConfig::uncached(16 * 1024)
    });
    let extent = EffectFrameExtent::new(2, 1);
    let source = image(
        [0, 0],
        extent,
        vec![[0.25, -0.5, 1.25, 0.5]; 2],
        ColorFrameAlpha::StraightFloat,
    );
    let mut control = EffectProcessorControl::uncancelled();
    assert!(matches!(
        execute(&mut owner, Some(&source), &graphs[0], extent, &mut control),
        Err(EffectFloatExecutionError::ExecutionContract(
            EffectExecutionAdmissionError::ContinuitySessionRequired
        ))
    ));
    assert_eq!(probe.created.load(Ordering::SeqCst), 0);
    owner.begin_sequential_render(preflight.seal().unwrap()).unwrap();
    let (op, other) = custom(None, None);
    let stateless = linear(vec![op]);
    for graph in &graphs {
        let output = execute(&mut owner, Some(&source), graph, extent, &mut control).unwrap();
        assert_eq!(
            output.image().unwrap().0.pixels(),
            source.image().unwrap().0.pixels()
        );
        if !Arc::ptr_eq(graph, graphs.last().unwrap()) {
            execute(&mut owner, Some(&source), &stateless, extent, &mut control).unwrap();
            assert_eq!(owner.diagnostics().processor_instances, 1);
        }
    }
    owner.finish_sequential_render().unwrap();
    assert_eq!(probe.created.load(Ordering::SeqCst), 1);
    assert_eq!(probe.calls.load(Ordering::SeqCst), graphs.len());
    assert_eq!(other.created.load(Ordering::SeqCst), graphs.len() - 1);
    assert_eq!(owner.diagnostics().processor_instances, 0);
}

#[test]
fn processor_preflight_reports_the_bytes_held_by_a_pinned_ordered_sibling() {
    let pinned_bytes = ACTIVE / 2;
    let (program, _, rate) = ordered_probe(false, pinned_bytes);
    let mut preflight = EffectSequentialRenderPreflight::default();
    let graphs: Vec<_> = (-2..=1)
        .map(|frame| program.evaluate(ordered_probe_time(frame, rate)).unwrap())
        .collect();
    for graph in &graphs {
        preflight.observe_graph(graph).unwrap();
    }
    let mut owner = session(16 * 1024);
    owner.begin_sequential_render(preflight.seal().unwrap()).unwrap();
    let extent = EffectFrameExtent::new(2, 1);
    let source = image(
        [0, 0],
        extent,
        vec![[0.25, 0., 1., 1.]; 2],
        ColorFrameAlpha::StraightFloat,
    );
    let mut control = EffectProcessorControl::uncancelled();
    execute(&mut owner, Some(&source), &graphs[0], extent, &mut control).unwrap();
    assert_eq!(owner.diagnostics().processor_bytes, pinned_bytes);

    let (op, _) = custom_factory(Arc::new(Factory {
        probe: Arc::new(Probe { exhaust_transient_grant: true, ..Probe::default() }),
        source: None,
        nested: None,
        legacy: None,
        query: true,
    }));
    let error = execute(
        &mut owner,
        Some(&source),
        &linear(vec![op]),
        extent,
        &mut control,
    )
    .unwrap_err();
    let EffectFloatExecutionError::CustomProcessor(
        EffectExecutionError::CustomProcessorBudgetExceeded {
            required_bytes, budget_bytes, ..
        },
    ) = error
    else {
        panic!("expected an accurate budget refusal: {error:?}")
    };
    assert_eq!(required_bytes.checked_sub(budget_bytes), Some(pinned_bytes));
}

#[test]
fn ordered_history_preserves_the_selected_image_under_pressure_and_releases_it_on_abort() {
    use crate::sequential_render::{OrderedImage, OrderedImageKey};

    let (program, probe, rate) = ordered_probe(false, 0);
    let graphs: Vec<_> = (-2..=1)
        .map(|frame| program.evaluate(ordered_probe_time(frame, rate)).unwrap())
        .collect();
    let scope = EffectSequentialRenderScope::ROOT;
    let mut preflight = EffectSequentialRenderPreflight::default();
    for graph in &graphs {
        preflight.observe_graph(graph).unwrap();
    }
    let mut owner = session(16 * 1024);
    owner.begin_sequential_render(preflight.seal().unwrap()).unwrap();
    let frame_for = |index: usize| {
        graphs[index]
            .schedule()
            .ordered_nodes
            .iter()
            .find_map(|node| graphs[index].sequential_frame_for_node(*node).unwrap())
            .unwrap()
    };
    assert_eq!(
        owner.processors.admit_input_image_graph(&graphs[0], &scope),
        Err(EffectExecutionAdmissionError::SequentialRender(
            EffectSequentialRenderError::InputPending {
                occurrence_id: frame_for(0).occurrence_id,
                requested: frame_for(0).frame,
                next: frame_for(0).frame,
            }
        ))
    );

    let extent = EffectFrameExtent::new(2, 1);
    let mut control = EffectProcessorControl::uncancelled();
    for (index, graph) in graphs[..2].iter().enumerate() {
        let source = image(
            [0, 0],
            extent,
            vec![[0.25 + index as f32, 0., 1., 1.]; 2],
            ColorFrameAlpha::StraightFloat,
        );
        let output = execute(&mut owner, Some(&source), graph, extent, &mut control).unwrap();
        let plan = owner.processors.sequential.as_mut().unwrap();
        plan.reserve_image_slot().unwrap();
        plan.push_image(OrderedImage {
            key: OrderedImageKey {
                preparation: probe.requests.lock().unwrap()[0],
                frame: frame_for(index).frame,
                scope: scope.clone(),
                sampling: output.layout().sampling(),
                seed: 37,
            },
            image: output,
        });
    }

    let plan = owner.processors.sequential.as_ref().unwrap();
    let recent = &plan.images[1].key;
    assert_eq!(
        plan.image_index(frame_for(3), recent),
        Err(EffectSequentialRenderError::InputPending {
            occurrence_id: frame_for(3).occurrence_id,
            requested: frame_for(3).frame,
            next: frame_for(2).frame,
        })
    );
    let mut kept = plan.image_index(frame_for(1), recent).unwrap();
    assert_eq!(kept, 1);
    assert!(matches!(
        plan.image_index(
            frame_for(1),
            &OrderedImageKey {
                scope: scope.clone(),
                seed: recent.seed + 1,
                ..*recent
            }
        ),
        Err(EffectSequentialRenderError::HistoryUnavailable { .. })
    ));
    let removed_bytes = plan.images[0].image.retained_bytes();
    let grant = plan.retained_image_bytes() - removed_bytes;
    assert_eq!(
        owner.processors.admit_working_with_history(grant, 0, Some(&mut kept)).unwrap(),
        grant
    );
    assert_eq!(kept, 0);
    let plan = owner.processors.sequential.as_ref().unwrap();
    assert_eq!(plan.images[kept].key.frame, frame_for(1).frame);
    assert_eq!(
        plan.images[kept].image.image().unwrap().0.pixels()[0][0],
        1.25
    );
    assert!(plan.images.iter().all(|image| image.key.frame != frame_for(0).frame));
    assert_eq!(probe.calls.load(Ordering::SeqCst), 2);

    owner.processors.abort_sequential();
    assert_eq!(
        owner.processors.sequential.as_ref().unwrap().retained_image_bytes(),
        0
    );
    assert_eq!(
        owner.processors.admit_input_image_graph(&graphs[1], &scope),
        Err(EffectExecutionAdmissionError::SequentialRender(
            EffectSequentialRenderError::Aborted
        ))
    );
}

#[test]
fn ordered_image_graph_refuses_incomplete_coverage_and_cannot_restart_after_a_gap() {
    let (program, probe, rate) = ordered_probe(false, 0);
    let graphs: Vec<_> = (-2..=1)
        .map(|frame| program.evaluate(ordered_probe_time(frame, rate)).unwrap())
        .collect();
    let mut partial = EffectSequentialRenderPreflight::default();
    partial.observe_graph(&graphs[0]).unwrap();
    assert!(matches!(
        partial.seal(),
        Err(EffectExecutionAdmissionError::SequentialRender(
            EffectSequentialRenderError::Incomplete { next: -1, last: 1, .. }
        ))
    ));
    let half_step = TimelineTime::new(-3 * rate.den, 2 * rate.num).unwrap();
    let half_graph = program.evaluate(half_step).unwrap();
    let mut partial = EffectSequentialRenderPreflight::default();
    assert!(matches!(
        partial.observe_graph(&half_graph),
        Err(EffectExecutionAdmissionError::SequentialRender(
            EffectSequentialRenderError::OffGrid { .. }
        ))
    ));
    let mut complete = EffectSequentialRenderPreflight::default();
    for graph in &graphs {
        complete.observe_graph(graph).unwrap();
    }
    let mut owner = session(16 * 1024);
    owner.begin_sequential_render(complete.seal().unwrap()).unwrap();
    let extent = EffectFrameExtent::new(2, 1);
    let source = image(
        [0, 0],
        extent,
        vec![[0.25, 0., 1., 1.]; 2],
        ColorFrameAlpha::StraightFloat,
    );
    let mut control = EffectProcessorControl::uncancelled();
    execute(&mut owner, Some(&source), &graphs[0], extent, &mut control).unwrap();
    assert!(matches!(
        execute(&mut owner, Some(&source), &graphs[2], extent, &mut control),
        Err(EffectFloatExecutionError::ExecutionContract(
            EffectExecutionAdmissionError::SequentialRender(
                EffectSequentialRenderError::FrameOrder { expected: Some(-1), actual: 0, .. }
            )
        ))
    ));
    assert_eq!(owner.diagnostics().processor_instances, 0);
    assert_eq!(
        owner.finish_sequential_render(),
        Err(EffectSequentialRenderError::Aborted)
    );
    assert_eq!(probe.created.load(Ordering::SeqCst), 1);
    assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn interactive_image_graph_reuses_only_its_own_processor_and_ignores_ordered_grid() {
    let (program, probe, rate) = ordered_probe(true, 0);
    let (unsupported, _, _) = ordered_probe(false, 0);
    let first = ordered_probe_time(-2, rate);
    let unsupported = unsupported.evaluate(first).unwrap();
    assert!(matches!(
        unsupported.admit_interactive_preview_image_graph(),
        Err(EffectExecutionAdmissionError::InteractivePreviewUnsupported { .. })
    ));

    let mut control = EffectProcessorControl::uncancelled();
    control.enable_interactive_preview();
    let mut owner = session(16 * 1024);
    let extent = EffectFrameExtent::new(2, 1);
    let source = image(
        [0, 0],
        extent,
        vec![[0.25, -0.5, 1.25, 0.5]; 2],
        ColorFrameAlpha::StraightFloat,
    );
    let off_grid = TimelineTime::new(-3 * rate.den, 2 * rate.num).unwrap();
    let interactive = program.evaluate(off_grid).unwrap();
    assert_eq!(
        interactive.output_cache_policy(),
        EffectCachePolicy::Uncacheable
    );
    for graph in [
        program.evaluate(ordered_probe_time(1, rate)).unwrap(),
        interactive,
    ] {
        let output = execute(&mut owner, Some(&source), &graph, extent, &mut control).unwrap();
        assert_eq!(
            output.image().unwrap().0.pixels(),
            source.image().unwrap().0.pixels()
        );
    }
    assert_eq!(probe.interactive_preparations.load(Ordering::SeqCst), 1);
    assert_eq!(probe.created.load(Ordering::SeqCst), 1);
    assert_eq!(probe.calls.load(Ordering::SeqCst), 2);
    assert_eq!(owner.diagnostics().cache_entries, 0);

    let mut ordered = EffectSequentialRenderPreflight::default();
    let complete = [-2, -1, 0, 1].map(|frame| {
        let graph = program.evaluate(ordered_probe_time(frame, rate)).unwrap();
        ordered.observe_graph(&graph).unwrap();
        graph
    });
    owner.begin_sequential_render(ordered.seal().unwrap()).unwrap();
    assert_eq!(owner.diagnostics().processor_instances, 0);
    let mut exact_control = EffectProcessorControl::uncancelled();
    for graph in &complete {
        execute(&mut owner, Some(&source), graph, extent, &mut exact_control).unwrap();
    }
    owner.finish_sequential_render().unwrap();
    assert_eq!(probe.created.load(Ordering::SeqCst), 2);
    assert_eq!(probe.calls.load(Ordering::SeqCst), 2 + complete.len());
}

#[test]
fn complete_identity_preserves_allocation_exact_support_and_connected_empty() {
    let graph = linear(vec![]);
    let source = padded([-2, 7], vec![[0.125, -0., 4., 0.5]; 6]);
    let mut bank = session(8192);
    let output = execute(
        &mut bank,
        Some(&source),
        &graph,
        EffectFrameExtent::new(8, 6),
        &mut EffectProcessorControl::uncancelled(),
    )
    .unwrap();
    assert_eq!(output.layout(), source.layout());
    assert_eq!(
        output.image().unwrap().0.pixels(),
        source.image().unwrap().0.pixels()
    );
    assert_eq!(
        output.image().unwrap().0.pixels()[6][1].to_bits(),
        (-0.0_f32).to_bits()
    );
    let support = EffectImageSupport::new([0.5, 0.5, 0.5, 2.], [0; 4], [-7, 9]).unwrap();
    let empty = EffectFloatImage::empty(
        format(ColorFrameAlpha::StraightFloat),
        ImageSampling::UNIT_SQUARE,
    )
    .unwrap()
    .with_support(support)
    .unwrap();
    let output = execute(
        &mut bank,
        Some(&empty),
        &graph,
        EffectFrameExtent::new(8, 6),
        &mut EffectProcessorControl::uncancelled(),
    )
    .unwrap();
    assert_eq!(output.layout(), empty.layout());
    assert_eq!(output.retained_bytes(), 0);
    assert!(execute(
        &mut bank,
        None,
        &graph,
        EffectFrameExtent::new(8, 6),
        &mut EffectProcessorControl::uncancelled()
    )
    .is_err());
}

#[test]
fn complete_local_ops_use_nominal_coordinates_and_exclude_allocation_fringe() {
    let nominal = EffectFrameExtent::new(8, 6);
    let pixels = vec![[0.25, 0.5, 1.5, 0.75]; 6];
    let source = padded([2, 1], pixels);
    let dense = EffectFloatFrame::from_pixels(
        nominal,
        format(ColorFrameAlpha::StraightCoverage),
        ImageSampling::UNIT_SQUARE,
        vec![[0.25, 0.5, 1.5, 0.75]; 48],
    )
    .unwrap();
    for op in [
        EffectRenderOp::Crop { left: 0.5, top: 0., right: 0., bottom: 0. },
        EffectRenderOp::Vignette { intensity: 0.7, feather: 0.4 },
        EffectRenderOp::Grain { amount: 0.5 },
        EffectRenderOp::ChromaticAberration { amount: 0.4 },
    ] {
        let graph = linear(vec![op]);
        let expected = session(8192)
            .apply_compiled_rgba_f32(
                dense.view(),
                &graph,
                37,
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        let actual = execute(
            &mut session(8192),
            Some(&source),
            &graph,
            nominal,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        assert_eq!(actual.layout().support(), source.layout().support());
        assert_eq!(
            actual.layout().raster(),
            Some((EffectFrameExtent::new(3, 2), [2, 1]))
        );
        for row in 0..2 {
            assert_eq!(
                &actual.image().unwrap().0.pixels()[row * 3..row * 3 + 3],
                &expected.pixels()[(row + 1) * 8 + 2..(row + 1) * 8 + 5]
            );
        }
    }
    let source = padded([-2, -1], vec![[0.25, 0.5, 1.5, 0.75]; 6]);
    let output = execute(
        &mut session(8192),
        Some(&source),
        &linear(vec![EffectRenderOp::Crop {
            left: 0.,
            top: 0.,
            right: 0.,
            bottom: 0.,
        }]),
        nominal,
        &mut EffectProcessorControl::uncancelled(),
    )
    .unwrap();
    assert_eq!(output.image().unwrap().1, [-2, -1]);
    assert_eq!(&output.image().unwrap().0.pixels()[..5], &[[0.; 4]; 5]);
    assert_eq!(
        output.image().unwrap().0.pixels()[5],
        [0.25, 0.5, 1.5, 0.75]
    );
}

#[test]
fn complete_blur_uses_supported_edges_instead_of_padded_storage() {
    let pixels = vec![
        [1., 0.25, 0., 1.],
        [0., 0., 0., 1.],
        [0.; 4],
        [0.; 4],
        [0.; 4],
        [0.; 4],
    ];
    let source = padded([-2, 4], pixels.clone());
    let graph = linear(vec![EffectRenderOp::GaussianBlur { radius: 2. }]);
    let tight = EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(3, 2),
        format(ColorFrameAlpha::StraightCoverage),
        ImageSampling::UNIT_SQUARE,
        pixels,
    )
    .unwrap();
    let expected = session(8192)
        .apply_compiled_rgba_f32(
            tight.view(),
            &graph,
            37,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
    let actual = execute(
        &mut session(8192),
        Some(&source),
        &graph,
        EffectFrameExtent::new(8, 6),
        &mut EffectProcessorControl::uncancelled(),
    )
    .unwrap();
    assert_eq!(actual.image().unwrap().0.pixels(), expected.pixels());
    assert_eq!(actual.image().unwrap().1, [-2, 4]);
    assert_eq!(actual.layout().support(), source.layout().support());
}

const ACTIVE: usize = 64;
#[derive(Debug, Default)]
struct Probe {
    created: AtomicUsize,
    calls: AtomicUsize,
    queries: AtomicUsize,
    requests: Mutex<Vec<EffectFloatProcessorPreparation>>,
    inputs: Mutex<Vec<Option<EffectFloatImageLayout>>>,
    input_backing: Mutex<Vec<(usize, usize)>>,
    interactive_preview: bool,
    interactive_preparations: AtomicUsize,
    retained_bytes: usize,
    exhaust_transient_grant: bool,
}
#[derive(Debug)]
struct Factory {
    probe: Arc<Probe>,
    source: Option<([i32; 2], [f32; 4])>,
    nested: Option<Arc<CompiledEffectGraph>>,
    legacy: Option<EffectAlphaContract>,
    query: bool,
}
impl EffectFloatProcessorFactory for Factory {
    fn supports_image_output(&self) -> bool {
        self.legacy.is_none()
    }
    fn supports_image_layout(&self) -> bool {
        self.query
    }
    fn supports_interactive_preview(&self) -> bool {
        self.probe.interactive_preview
    }
    fn input_role(&self) -> EffectFloatProcessorInputRole {
        if self.source.is_some() {
            EffectFloatProcessorInputRole::NoImage
        } else {
            EffectFloatProcessorInputRole::SingleImage
        }
    }
    fn alpha_contract(&self) -> EffectAlphaContract {
        if let Some(contract) = self.legacy {
            contract
        } else if self.source.is_some() {
            EffectAlphaContract::SOURCE_FLOAT
        } else if self.nested.is_some() {
            EffectAlphaContract::new(
                ColorFrameAlphaFormats::ALL,
                EffectAlphaOutputContract::Negotiated(ColorFrameAlphaFormats::ALL),
            )
        } else {
            EffectAlphaContract::IDENTITY
        }
    }
    fn feedback_budget_bytes(&self) -> usize {
        0
    }
    fn storage(
        &self,
        _: EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<EffectFloatProcessorStorage> {
        EffectFloatProcessorStorage::new(ACTIVE, self.probe.retained_bytes)
    }
    fn prepare(
        &self,
        request: EffectFloatProcessorPreparation,
        _: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        self.probe.created.fetch_add(1, Ordering::SeqCst);
        self.probe.requests.lock().unwrap().push(request);
        Ok(Box::new(Self {
            probe: self.probe.clone(),
            source: self.source,
            nested: self.nested.clone(),
            legacy: self.legacy,
            query: self.query,
        }))
    }

    fn prepare_interactive_preview(
        &self,
        request: EffectFloatProcessorPreparation,
        control: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        assert!(self.probe.interactive_preview);
        self.probe.interactive_preparations.fetch_add(1, Ordering::SeqCst);
        self.prepare(request, control)
    }
}
impl EffectFloatProcessorInstance for Factory {
    fn process(
        &mut self,
        frame: &mut EffectFloatFrame,
        _: &serde_json::Value,
        _: i64,
        _: &mut EffectProcessorControl<'_>,
        _: &mut EffectProcessorResources<'_>,
    ) -> Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        let Some(contract) = self.legacy else {
            panic!("complete-prefix fixture must use its actual image action")
        };
        self.probe.calls.fetch_add(1, Ordering::SeqCst);
        let alpha = match contract.output() {
            EffectAlphaOutputContract::Preserve => frame.alpha(),
            EffectAlphaOutputContract::Fixed(alpha) => alpha,
            EffectAlphaOutputContract::Negotiated(_) => ColorFrameAlpha::Opaque,
        };
        if matches!(contract.output(), EffectAlphaOutputContract::Negotiated(_)) {
            for pixel in frame.pixels_mut() {
                pixel[3] = 1.;
            }
        }
        frame.set_format_after_write(frame.format().with_alpha(alpha));
        Ok(None)
    }
    fn query_image_layout(
        &mut self,
        request: EffectFloatProcessorPreparation,
        input: Option<EffectFloatImageInput<'_>>,
        sampling: ImageSampling,
        _: &serde_json::Value,
        seed: i64,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> Result<
        (EffectFloatImageLayout, Option<EffectProcessorFeedback>),
        EffectProcessorInvocationError,
    > {
        assert!(self.query);
        assert!(input.is_none() || matches!(input, Some(EffectFloatImageInput::Layout(_))));
        self.probe.queries.fetch_add(1, Ordering::SeqCst);
        self.probe.inputs.lock().unwrap().push(input.map(EffectFloatImageInput::layout));
        let layout = if let Some(nested) = &self.nested {
            resources
                .query_compiled_input_image_layout_f32(
                    input.map(EffectFloatImageInput::layout),
                    EffectFrameExtent::new(request.width, request.height),
                    request.format,
                    sampling,
                    nested,
                    seed,
                    0,
                    control,
                )
                .map_err(|error| {
                    EffectProcessorInvocationError::InputFailed(Box::new(
                        EffectExecutionError::FloatInput { error: Box::new(error) },
                    ))
                })?
        } else if let Some((origin, _)) = self.source {
            let extent = EffectFrameExtent::new(2, 1);
            EffectFloatImageLayout::new(Some((extent, origin)), request.format, sampling)
                .unwrap()
                .with_support(
                    super::image_values::rectangular_support(
                        extent,
                        origin,
                        EffectFrameExtent::new(request.width, request.height),
                        sampling,
                    )
                    .unwrap(),
                )
                .unwrap()
        } else {
            let input = input.unwrap().layout();
            if let Some(contract) = self.legacy {
                let alpha = match contract.output() {
                    EffectAlphaOutputContract::Preserve => input.format().alpha(),
                    EffectAlphaOutputContract::Fixed(alpha) => alpha,
                    EffectAlphaOutputContract::Negotiated(_) => ColorFrameAlpha::Opaque,
                };
                super::image_values::with_format(input, input.format().with_alpha(alpha)).unwrap()
            } else {
                input
            }
        };
        Ok((layout, None))
    }
    fn produce_image(
        &mut self,
        request: EffectFloatProcessorPreparation,
        input: Option<EffectFloatImageInput<'_>>,
        sampling: ImageSampling,
        _: crate::EffectProcessorInputRegion,
        _: &serde_json::Value,
        seed: i64,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> Result<
        (
            crate::EffectFloatImageOutput,
            Option<EffectProcessorFeedback>,
        ),
        EffectProcessorInvocationError,
    > {
        self.probe.calls.fetch_add(1, Ordering::SeqCst);
        self.probe.inputs.lock().unwrap().push(input.map(|value| value.layout()));
        if let Some((input, frame)) =
            input.and_then(|input| input.frame().map(|frame| (input, frame)))
        {
            self.probe
                .input_backing
                .lock()
                .unwrap()
                .push((frame.pixels().as_ptr() as usize, input.retained_bytes()));
        }
        if self.probe.exhaust_transient_grant {
            let scope = resources.acquire_transient(usize::MAX).unwrap_err().available_bytes;
            let refusal = resources.acquire_transient(scope).unwrap_err();
            return Err(EffectProcessorInvocationError::PreflightBudgetRefused {
                refusal,
                feedback: None,
            });
        }
        let value = if let Some(nested) = &self.nested {
            let Some(EffectFloatImageInput::Complete(input)) = input else {
                panic!("actual complete input")
            };
            resources
                .execute_compiled_input_image_f32(
                    Some(input),
                    EffectFrameExtent::new(request.width, request.height),
                    request.format,
                    sampling,
                    nested,
                    seed,
                    0,
                    control,
                )
                .map_err(|error| {
                    EffectProcessorInvocationError::InputFailed(Box::new(
                        EffectExecutionError::FloatInput { error: Box::new(error) },
                    ))
                })?
        } else if let Some((origin, pixel)) = self.source {
            let extent = EffectFrameExtent::new(2, 1);
            resources
                .acquire_image_output(
                    2 * std::mem::size_of::<[f32; 4]>(),
                    2 * std::mem::size_of::<[f32; 4]>(),
                )
                .map_err(
                    |refusal| EffectProcessorInvocationError::PreflightBudgetRefused {
                        refusal,
                        feedback: None,
                    },
                )?;
            let frame =
                EffectFloatFrame::from_pixels(extent, request.format, sampling, vec![pixel; 2])
                    .unwrap();
            EffectFloatImage::from_frame(frame, origin)
                .unwrap()
                .with_support(
                    super::image_values::rectangular_support(
                        extent,
                        origin,
                        EffectFrameExtent::new(request.width, request.height),
                        sampling,
                    )
                    .unwrap(),
                )
                .unwrap()
        } else {
            let input = input.unwrap();
            let layout = input.layout();
            resources
                .acquire_image_output(layout.pixel_bytes(), layout.pixel_bytes())
                .map_err(
                    |refusal| EffectProcessorInvocationError::PreflightBudgetRefused {
                        refusal,
                        feedback: None,
                    },
                )?;
            super::image_values::with_frame(
                layout,
                input.frame().map(|view| view.to_owned()).transpose().unwrap(),
            )
            .unwrap()
        };
        resources
            .acquire_image_output(value.retained_bytes(), value.retained_bytes())
            .map_err(
                |refusal| EffectProcessorInvocationError::PreflightBudgetRefused {
                    refusal,
                    feedback: None,
                },
            )?;
        Ok((crate::EffectFloatImageOutput::Complete(value), None))
    }
}
fn custom(
    source: Option<([i32; 2], [f32; 4])>,
    nested: Option<Arc<CompiledEffectGraph>>,
) -> (EffectRenderOp, Arc<Probe>) {
    let probe = Arc::new(Probe::default());
    custom_factory(Arc::new(Factory {
        probe,
        source,
        nested,
        legacy: None,
        query: true,
    }))
}
fn custom_factory(factory: Arc<Factory>) -> (EffectRenderOp, Arc<Probe>) {
    let probe = factory.probe.clone();
    let key = format!("test.complete-prefix.{}", EffectId::new());
    register_effect_definition(
        EffectDefinition::new(
            &key,
            "Complete prefix probe",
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
            factory,
        ),
    )
    .unwrap();
    let author = instantiate_effect_node(EffectType::External(key)).unwrap();
    let graph = PreparedEffectProgram::prepare(&[author], &[], WorkingColorSpace::LinearRec709)
        .unwrap()
        .evaluate(TimelineTime::ZERO)
        .unwrap();
    let op = graph
        .graph()
        .nodes
        .iter()
        .find_map(|node| match &node.kind {
            EffectGraphNodeKind::CustomSource { op, .. }
            | EffectGraphNodeKind::UnaryEffect { op, .. } => Some(op.clone()),
            _ => None,
        })
        .unwrap();
    (op, probe)
}
fn source(id: u32, op: EffectRenderOp) -> EffectGraphNode {
    EffectGraphNode {
        id: EffectGraphNodeId(id),
        kind: EffectGraphNodeKind::CustomSource {
            op,
            domain_contract: EffectColorDomainContract::SCENE_LINEAR,
        },
    }
}
fn raw(nodes: Vec<EffectGraphNode>, output: u32) -> Arc<CompiledEffectGraph> {
    compile_reference_render_graph(EffectRenderGraph {
        nodes,
        output: Some(EffectGraphNodeId(output)),
    })
    .unwrap()
}

#[test]
fn whole_layout_action_matches_images_across_scalar_shapes_and_shared_branches() {
    let id = EffectGraphNodeId;
    let nodes = vec![
        EffectGraphNode { id: id(1), kind: EffectGraphNodeKind::Source },
        EffectGraphNode {
            id: id(2),
            kind: EffectGraphNodeKind::UnaryEffect {
                input: id(1),
                op: EffectRenderOp::Grain { amount: 0.25 },
            },
        },
        mask_source(3, 0.5),
        mask_source(4, 0.75),
        EffectGraphNode {
            id: id(5),
            kind: EffectGraphNodeKind::MaskCombine {
                left: id(3),
                right: id(4),
                mask_op: crate::MaskCombineMode::Coverage(crate::mask::MaskOp::Add),
            },
        },
        EffectGraphNode {
            id: id(6),
            kind: EffectGraphNodeKind::Mask {
                input: id(2),
                mask: id(5),
                invert: true,
                mask_op: crate::mask::MaskOp::Intersect,
            },
        },
        EffectGraphNode {
            id: id(7),
            kind: EffectGraphNodeKind::MatteMix {
                base: id(1),
                graded: id(2),
                matte: id(3),
                amount: 1.0,
            },
        },
        EffectGraphNode {
            id: id(8),
            kind: EffectGraphNodeKind::Blend {
                base: id(6),
                overlay: id(7),
                blend_mode: BlendMode::Normal,
                opacity: 0.5,
            },
        },
        EffectGraphNode {
            id: id(9),
            kind: EffectGraphNodeKind::MultiInput {
                inputs: vec![id(1), id(2), id(8)],
                blend_mode: BlendMode::Normal,
                opacity: 0.5,
            },
        },
    ];
    let input = padded([-2, 1], vec![[0.25, 0.5, 1.5, 0.75]; 6]);
    let nominal = EffectFrameExtent::new(4, 3);
    for output in [1, 2, 3, 5, 6, 7, 8, 9] {
        let graph = raw(nodes.clone(), output);
        let layout = query(
            &mut session(16 * 1024),
            Some(input.layout()),
            &graph,
            nominal,
            &mut EffectProcessorControl::uncancelled(),
        );
        let actual = execute(
            &mut session(16 * 1024),
            Some(&input),
            &graph,
            nominal,
            &mut EffectProcessorControl::uncancelled(),
        );
        if output == 3 || output == 5 {
            // This reference graph explicitly has an RGB output contract. A
            // bare AlphaMask output needs its real mask consumer, not a guessed
            // RGB conversion. Both execution actions must retain that blocker.
            assert!(matches!(
                layout,
                Err(EffectFloatExecutionError::UnsupportedNode {
                    reason: EffectFloatUnsupportedReason::ColorDomainBlocked { .. },
                    ..
                })
            ));
            assert!(matches!(
                actual,
                Err(EffectFloatExecutionError::UnsupportedNode {
                    reason: EffectFloatUnsupportedReason::ColorDomainBlocked { .. },
                    ..
                })
            ));
        } else {
            assert_eq!(layout.unwrap(), actual.unwrap().layout(), "node {output}");
        }
    }
    for opacity in [0., 0.5, 1.] {
        let graph = raw(
            vec![
                nodes[0].clone(),
                nodes[1].clone(),
                EffectGraphNode {
                    id: id(3),
                    kind: EffectGraphNodeKind::Blend {
                        base: id(1),
                        overlay: id(2),
                        blend_mode: BlendMode::Multiply,
                        opacity,
                    },
                },
            ],
            3,
        );
        let layout = query(
            &mut session(16 * 1024),
            Some(input.layout()),
            &graph,
            nominal,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        let actual = execute(
            &mut session(16 * 1024),
            Some(&input),
            &graph,
            nominal,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        assert_eq!(layout, actual.layout());
        if opacity == 0. {
            assert_eq!(
                layout,
                input.layout(),
                "zero opacity retains padded base allocation"
            );
        }
    }
}

#[test]
fn spatial_layout_and_pixels_share_signed_growth_sampling_and_support() {
    let nominal = EffectFrameExtent::new(8, 6);
    let extent = EffectFrameExtent::new(3, 2);
    let origin = [-2, 7];
    let base = || {
        image(
            origin,
            extent,
            vec![[1.5, 0.5, 0.25, 1.0]; 6],
            ColorFrameAlpha::StraightCoverage,
        )
    };
    let support = super::image_values::rectangular_support(
        extent,
        origin,
        nominal,
        ImageSampling::UNIT_SQUARE,
    )
    .unwrap();
    for input in [base().with_support(support).unwrap(), base()] {
        for (op, dimensions, shifted) in [
            (
                EffectRenderOp::GrowBounds { grade: crate::GrowBoundsGrade::new(2.0).unwrap() },
                (7, 6),
                [-4, 5],
            ),
            (
                EffectRenderOp::DetailPreservingUpscale {
                    grade: crate::DetailPreservingUpscaleGrade::new(
                        200.0,
                        0.0,
                        0.0,
                        Default::default(),
                    )
                    .unwrap(),
                },
                (6, 4),
                [-4, 6],
            ),
        ] {
            let graph = linear(vec![
                op,
                EffectRenderOp::ChromaticAberration { amount: 0.25 },
            ]);
            let mut control = EffectProcessorControl::uncancelled();
            let expected = query(
                &mut session(1024 * 1024),
                Some(input.layout()),
                &graph,
                nominal,
                &mut control,
            )
            .unwrap();
            let actual = execute(
                &mut session(1024 * 1024),
                Some(&input),
                &graph,
                nominal,
                &mut control,
            )
            .unwrap();
            let output = EffectFrameExtent::new(dimensions.0, dimensions.1);
            assert_eq!(actual.layout(), expected);
            assert_eq!(expected.raster(), Some((output, shifted)));
            assert_eq!(expected.sampling(), input.layout().sampling());
            assert_eq!(
                expected.support().is_some(),
                input.layout().support().is_some()
            );
            if let Some(support) = expected.support() {
                assert_eq!(
                    support,
                    super::image_values::rectangular_support(
                        output,
                        shifted,
                        nominal,
                        expected.sampling()
                    )
                    .unwrap()
                );
            }
        }
    }
}

fn map_graph(amount: f32) -> Arc<CompiledEffectGraph> {
    let grade = crate::VectorBlurGrade::new(
        crate::VectorBlurType::Natural,
        amount,
        0.,
        0.,
        crate::VectorBlurProperty::Red,
        0.,
        [0.25, 0.5, 0.25],
    )
    .unwrap();
    let mut builder = crate::EffectGraphBuilderState::new();
    let primary = builder.current_output();
    let auxiliary = builder.append_external_input(
        7,
        format(ColorFrameAlpha::StraightCoverage),
        crate::EffectColorDomainContract::SCENE_LINEAR,
    );
    let output = builder.add_auxiliary_effect_with_role(
        primary,
        auxiliary,
        EffectRenderOp::VectorBlur { grade },
        crate::AuxiliaryRole::Map,
    );
    builder.set_current_output(output);
    compile_reference_render_graph(builder.finish()).expect("independent map slot")
}

#[test]
fn optional_map_layout_matches_the_kernel_for_associated_inputs_and_noop_grades() {
    let extent = EffectFrameExtent::new(3, 2);
    // The frame entry point declares the whole viewport as known support.
    // Supply exactly that metadata to the independent, pixel-free query.
    let support = crate::EffectImageSupport::rectangular_raster(
        extent,
        [0, 0],
        extent,
        ImageSampling::UNIT_SQUARE,
    )
    .unwrap();
    let input = image(
        [0, 0],
        extent,
        vec![[0.25, 0.125, 0.0, 0.5]; 6],
        ColorFrameAlpha::PremultipliedFloat,
    )
    .with_support(support)
    .unwrap();
    let primary = input.image().unwrap().0.view();
    let map = image(
        [0, 0],
        extent,
        vec![[0.5, 0., 0., 1.]; 6],
        ColorFrameAlpha::StraightCoverage,
    );
    let binding = crate::AuxiliaryFloatInput {
        slot: 7,
        raster: crate::AuxiliaryFloatFrame::new(
            map.image().unwrap().0.view(),
            crate::AuxiliaryPolicy::MATCH_PRIMARY,
        ),
    };
    for (amount, alpha) in [
        (0.0, ColorFrameAlpha::PremultipliedFloat),
        (5.0, ColorFrameAlpha::StraightCoverage),
    ] {
        let graph = map_graph(amount);
        let mut control = EffectProcessorControl::uncancelled();
        let mut bank = session(1024 * 1024);
        let expected = bank
            .query_compiled_image_layout_f32_with_auxiliary(
                Some(input.layout()),
                extent,
                primary.format(),
                primary.sampling(),
                &graph,
                37,
                &[binding.into()],
                &mut control,
            )
            .unwrap();
        let actual = bank
            .execute_compiled_image_coverage_from_frame_f32_with_auxiliary(
                primary,
                &graph,
                37,
                crate::EffectProcessorInputRegion::FullFrame,
                &[binding],
                &mut control,
            )
            .unwrap()
            .into_complete();
        assert_eq!(expected.format().alpha(), alpha);
        assert_eq!(expected.support(), Some(support));
        assert_eq!(actual.layout(), expected);
        let pixel = actual.image().unwrap().0.pixels()[0];
        let red = if amount == 0.0 { 0.25 } else { 0.5 };
        assert!((pixel[0] - red).abs() < 1e-6, "{pixel:?}");
    }
}

#[test]
fn complete_image_and_layout_reject_duplicate_slots_before_dispatch() {
    let extent = EffectFrameExtent::new(2, 1);
    let input = image(
        [0, 0],
        extent,
        vec![[0.25, 0.125, 0.0, 0.5]; 2],
        ColorFrameAlpha::StraightCoverage,
    );
    let primary = input.image().unwrap().0.view();
    let binding = crate::AuxiliaryFloatInput {
        slot: 7,
        raster: crate::AuxiliaryFloatFrame::new(primary, crate::AuxiliaryPolicy::MATCH_PRIMARY),
    };
    let layout = crate::AuxiliaryFloatLayout::from(binding);
    let graph = map_graph(5.);
    let mut bank = session(1024 * 1024);
    let mut control = EffectProcessorControl::uncancelled();
    let query = bank
        .query_compiled_image_layout_f32_with_auxiliary(
            Some(input.layout()),
            extent,
            primary.format(),
            primary.sampling(),
            &graph,
            37,
            &[layout; 2],
            &mut control,
        )
        .unwrap_err();
    let render = bank
        .execute_compiled_image_coverage_from_frame_f32_with_auxiliary(
            primary,
            &graph,
            37,
            crate::EffectProcessorInputRegion::FullFrame,
            &[binding; 2],
            &mut control,
        )
        .unwrap_err();
    for err in [query, render] {
        assert!(matches!(
            err,
            EffectFloatExecutionError::AuxiliaryInput(
                crate::EffectExecutionError::InvalidAuxiliaryFrame {
                    slot: 7,
                    reason: "duplicate_slot"
                }
            )
        ));
    }
    let wrong_size = crate::AuxiliaryFloatLayout { extent: EffectFrameExtent::new(1, 1), ..layout };
    assert!(matches!(
        bank.query_compiled_image_layout_f32_with_auxiliary(
            Some(input.layout()),
            extent,
            primary.format(),
            primary.sampling(),
            &graph,
            37,
            &[wrong_size],
            &mut control,
        ),
        Err(EffectFloatExecutionError::AuxiliaryInput(
            crate::EffectExecutionError::InvalidAuxiliaryFrame {
                slot: 7,
                reason: "resolution_mismatch"
            }
        ))
    ));
}

#[test]
fn complete_spatial_image_is_distinct_from_a_tile_of_the_same_size() {
    use crate::adjustment::{apply_render_op_f32_region_controlled, EffectRasterRegion};
    let mut pixels = vec![[1.0, 0.5, 0.0, 1.0]; 16];
    let mut apply = |region| {
        apply_render_op_f32_region_controlled(
            &mut pixels,
            region,
            ImageSampling::UNIT_SQUARE,
            &EffectRenderOp::ChromaticAberration { amount: 0.5 },
            0,
            &mut || Ok::<(), ()>(()),
        )
        .unwrap()
    };
    assert!(!apply(EffectRasterRegion::new(8, 8, 1, 1, 4, 4)));
    assert!(apply(EffectRasterRegion::complete_image(
        8,
        8,
        [-1, 1],
        4,
        4
    )));
}

#[test]
fn whole_layout_action_queries_shared_and_nested_processors_without_dsp_or_new_owners() {
    let (producer, a) = custom(Some(([-2, 7], [0.25, 0.5, 0.75, 1.])), None);
    let (consumer, b) = custom(
        None,
        Some(linear(vec![EffectRenderOp::Grain { amount: 0.25 }])),
    );
    let graph = raw(
        vec![
            source(1, producer),
            EffectGraphNode {
                id: EffectGraphNodeId(2),
                kind: EffectGraphNodeKind::UnaryEffect {
                    input: EffectGraphNodeId(1),
                    op: consumer,
                },
            },
            EffectGraphNode {
                id: EffectGraphNodeId(3),
                kind: EffectGraphNodeKind::Blend {
                    base: EffectGraphNodeId(1),
                    overlay: EffectGraphNodeId(2),
                    blend_mode: BlendMode::Normal,
                    opacity: 0.5,
                },
            },
        ],
        3,
    );
    let nominal = EffectFrameExtent::new(8, 6);
    let mut bank = session(16 * 1024);
    let layout = query(
        &mut bank,
        None,
        &graph,
        nominal,
        &mut EffectProcessorControl::uncancelled(),
    )
    .unwrap();
    for probe in [&a, &b] {
        assert_eq!(
            probe.queries.load(Ordering::SeqCst),
            1,
            "one query per scheduled occurrence"
        );
        assert_eq!(probe.calls.load(Ordering::SeqCst), 0);
        assert_eq!(probe.created.load(Ordering::SeqCst), 1);
    }
    let actual = execute(
        &mut bank,
        None,
        &graph,
        nominal,
        &mut EffectProcessorControl::uncancelled(),
    )
    .unwrap();
    assert_eq!(layout, actual.layout());
    assert_eq!(
        query(
            &mut bank,
            None,
            &graph,
            nominal,
            &mut EffectProcessorControl::uncancelled()
        )
        .unwrap(),
        layout
    );
    for probe in [&a, &b] {
        assert_eq!(probe.queries.load(Ordering::SeqCst), 2);
        assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
        assert_eq!(probe.created.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn whole_layout_action_keeps_legacy_window_keys_and_requires_real_alpha_negotiation() {
    let input = padded([2, 1], vec![[0.25, 0.5, 1.5, 0.75]; 6]);
    let nominal = EffectFrameExtent::new(8, 6);
    for (contract, has_query) in [
        (EffectAlphaContract::IDENTITY, false),
        (EffectAlphaContract::COVERAGE_OPERATION, true),
    ] {
        let (op, probe) = custom_factory(Arc::new(Factory {
            probe: Arc::new(Probe::default()),
            source: None,
            nested: None,
            legacy: Some(contract),
            query: has_query,
        }));
        let graph = linear(vec![op]);
        let mut bank = session(16 * 1024);
        let layout = query(
            &mut bank,
            Some(input.layout()),
            &graph,
            nominal,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        assert_eq!(probe.calls.load(Ordering::SeqCst), 0);
        assert_eq!(probe.queries.load(Ordering::SeqCst), usize::from(has_query));
        let actual = execute(
            &mut bank,
            Some(&input),
            &graph,
            nominal,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        assert_eq!(layout, actual.layout());
        assert_eq!(probe.created.load(Ordering::SeqCst), 1);
        assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
        assert!(probe.requests.lock().unwrap().iter().all(|r| (r.width, r.height) == (3, 2)));
        assert_eq!(
            layout.format().alpha(),
            if has_query {
                ColorFrameAlpha::Opaque
            } else {
                input.layout().format().alpha()
            }
        );
    }
    let (op, probe) = custom_factory(Arc::new(Factory {
        probe: Arc::new(Probe::default()),
        source: None,
        nested: None,
        legacy: Some(EffectAlphaContract::COVERAGE_OPERATION),
        query: false,
    }));
    let graph = linear(vec![op]);
    assert!(matches!(
        query(
            &mut session(16 * 1024),
            Some(input.layout()),
            &graph,
            nominal,
            &mut EffectProcessorControl::uncancelled()
        ),
        Err(EffectFloatExecutionError::CustomProcessor(
            EffectExecutionError::ProcessorImageLayoutUnavailable { .. }
        ))
    ));
    let empty = EffectFloatImage::empty(
        format(ColorFrameAlpha::StraightFloat),
        ImageSampling::UNIT_SQUARE,
    )
    .unwrap();
    let layout = query(
        &mut session(16 * 1024),
        Some(empty.layout()),
        &graph,
        nominal,
        &mut EffectProcessorControl::uncancelled(),
    )
    .unwrap();
    assert_eq!(
        layout,
        execute(
            &mut session(16 * 1024),
            Some(&empty),
            &graph,
            nominal,
            &mut EffectProcessorControl::uncancelled()
        )
        .unwrap()
        .layout()
    );
    assert_eq!(probe.created.load(Ordering::SeqCst), 0);
}

#[test]
fn whole_layout_action_admits_metadata_not_pixels_and_preflights_unavailable_queries_and_stops() {
    let nominal = EffectFrameExtent::new(8, 6);
    let layout = EffectFloatImageLayout::new(
        Some((EffectFrameExtent::new(4096, 4096), [-4, 9])),
        format(ColorFrameAlpha::StraightCoverage),
        ImageSampling::UNIT_SQUARE,
    )
    .unwrap();
    let graph = linear(vec![EffectRenderOp::Grain { amount: 0.25 }]);
    let budget = 16 * 1024;
    assert!(layout.pixel_bytes() > budget);
    assert_eq!(
        query(
            &mut session(budget),
            Some(layout),
            &graph,
            nominal,
            &mut EffectProcessorControl::uncancelled()
        )
        .unwrap(),
        layout
    );
    let (producer, a) = custom(Some(([0, 0], [0.25, 0.5, 0.75, 1.])), None);
    let graph = raw(vec![source(1, producer.clone())], 1);
    assert!(matches!(
        query(
            &mut session(0),
            None,
            &graph,
            nominal,
            &mut EffectProcessorControl::uncancelled()
        ),
        Err(EffectFloatExecutionError::WorkingSetBudgetExceeded { .. })
    ));
    assert_eq!(a.created.load(Ordering::SeqCst), 0);
    let (consumer, b) = custom_factory(Arc::new(Factory {
        probe: Arc::new(Probe::default()),
        source: None,
        nested: None,
        legacy: None,
        query: false,
    }));
    let unavailable = raw(
        vec![
            source(1, producer),
            EffectGraphNode {
                id: EffectGraphNodeId(2),
                kind: EffectGraphNodeKind::UnaryEffect {
                    input: EffectGraphNodeId(1),
                    op: consumer,
                },
            },
        ],
        2,
    );
    assert!(matches!(
        query(
            &mut session(budget),
            None,
            &unavailable,
            nominal,
            &mut EffectProcessorControl::uncancelled()
        ),
        Err(EffectFloatExecutionError::CustomProcessor(
            EffectExecutionError::ProcessorImageLayoutUnavailable { .. }
        ))
    ));
    assert_eq!(a.created.load(Ordering::SeqCst), 0);
    assert_eq!(b.created.load(Ordering::SeqCst), 0);
    let mut checkpoint =
        || (a.queries.load(Ordering::SeqCst) > 0).then_some(EffectProcessorStopReason::Canceled);
    let mut bank = session(budget);
    assert!(matches!(
        query(
            &mut bank,
            None,
            &graph,
            nominal,
            &mut EffectProcessorControl::new(&mut checkpoint)
        ),
        Err(EffectFloatExecutionError::Stopped { reason: EffectProcessorStopReason::Canceled })
    ));
    assert_eq!(a.queries.load(Ordering::SeqCst), 1);
    assert_eq!(a.calls.load(Ordering::SeqCst), 0);
    assert_eq!(bank.diagnostics().processor_instances, 0);
}

#[test]
fn complete_prefix_keeps_nominal_native_key_and_branch_uses_without_replay() {
    let (producer, produced) = custom(Some(([-2, 7], [2., -1., 0.5, 1.])), None);
    let (consumer, consumed) = custom(None, None);
    let graph = raw(
        vec![
            source(1, producer),
            EffectGraphNode {
                id: EffectGraphNodeId(2),
                kind: EffectGraphNodeKind::UnaryEffect {
                    input: EffectGraphNodeId(1),
                    op: consumer,
                },
            },
            EffectGraphNode {
                id: EffectGraphNodeId(3),
                kind: EffectGraphNodeKind::Blend {
                    base: EffectGraphNodeId(1),
                    overlay: EffectGraphNodeId(2),
                    blend_mode: BlendMode::Normal,
                    opacity: 0.5,
                },
            },
        ],
        3,
    );
    let nominal = EffectFrameExtent::new(8, 6);
    let mut bank = session(8192);
    for _ in 0..2 {
        let output = execute(
            &mut bank,
            None,
            &graph,
            nominal,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        assert_eq!(
            output.layout().raster(),
            Some((EffectFrameExtent::new(2, 1), [-2, 7]))
        );
        assert_eq!(output.image().unwrap().0.pixels(), &[[2., -1., 0.5, 1.]; 2]);
    }
    for probe in [&produced, &consumed] {
        assert_eq!(probe.calls.load(Ordering::SeqCst), 2);
        assert_eq!(probe.created.load(Ordering::SeqCst), 1);
        assert!(probe.requests.lock().unwrap().iter().all(|request| (
            request.width,
            request.height
        ) == (
            nominal.width(),
            nominal.height()
        )));
    }
    assert!(consumed
        .inputs
        .lock()
        .unwrap()
        .iter()
        .all(|input| input.unwrap().raster() == Some((EffectFrameExtent::new(2, 1), [-2, 7]))));
}

#[test]
fn complete_disjoint_join_has_transparent_exterior_and_preserves_emission() {
    let (left, _) = custom(Some(([-2, 1], [0.25, 0.5, 0.75, 1.])), None);
    let (right, _) = custom(Some(([1, 1], [2., -1., 0.5, 0.])), None);
    for multi in [false, true] {
        let kind = if multi {
            EffectGraphNodeKind::MultiInput {
                inputs: vec![EffectGraphNodeId(1), EffectGraphNodeId(2)],
                blend_mode: BlendMode::Normal,
                opacity: 1.,
            }
        } else {
            EffectGraphNodeKind::Blend {
                base: EffectGraphNodeId(1),
                overlay: EffectGraphNodeId(2),
                blend_mode: BlendMode::Normal,
                opacity: 1.,
            }
        };
        let graph = raw(
            vec![
                source(1, left.clone()),
                source(2, right.clone()),
                EffectGraphNode { id: EffectGraphNodeId(3), kind },
            ],
            3,
        );
        let output = execute(
            &mut session(8192),
            None,
            &graph,
            EffectFrameExtent::new(8, 6),
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        assert_eq!(
            output.layout().raster(),
            Some((EffectFrameExtent::new(5, 1), [-2, 1]))
        );
        assert_eq!(
            output.layout().format().alpha(),
            ColorFrameAlpha::PremultipliedFloat
        );
        assert_eq!(
            output.image().unwrap().0.pixels(),
            &[
                [0.25, 0.5, 0.75, 1.],
                [0.25, 0.5, 0.75, 1.],
                [0.; 4],
                [2., -1., 0.5, 0.],
                [2., -1., 0.5, 0.]
            ]
        );
    }
}

#[test]
fn complete_late_join_budget_refusal_never_replays_completed_producers() {
    let (left, a) = custom(Some(([-2, 1], [0.25, 0.5, 0.75, 1.])), None);
    let (right, b) = custom(Some(([3, 1], [0.5, 0.25, 0.125, 1.])), None);
    let graph = raw(
        vec![
            source(1, left),
            source(2, right),
            EffectGraphNode {
                id: EffectGraphNodeId(3),
                kind: EffectGraphNodeKind::Blend {
                    base: EffectGraphNodeId(1),
                    overlay: EffectGraphNodeId(2),
                    blend_mode: BlendMode::Normal,
                    opacity: 1.,
                },
            },
        ],
        3,
    );
    let grant = ACTIVE + 5 * std::mem::size_of::<[f32; 4]>();
    assert!(matches!(
        execute(
            &mut session(grant),
            None,
            &graph,
            EffectFrameExtent::new(8, 6),
            &mut EffectProcessorControl::uncancelled()
        ),
        Err(EffectFloatExecutionError::WorkingSetBudgetExceeded { .. })
    ));
    assert_eq!(a.calls.load(Ordering::SeqCst), 1);
    assert_eq!(b.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn complete_nested_prefix_borrows_the_original_bank_and_inherited_control() {
    let nested = linear(vec![EffectRenderOp::Grain { amount: 0.25 }]);
    let (producer, a) = custom(Some(([-2, 7], [0.25, 0.5, 0.75, 1.])), None);
    let (consumer, b) = custom(None, Some(nested));
    let graph = raw(
        vec![
            source(1, producer),
            EffectGraphNode {
                id: EffectGraphNodeId(2),
                kind: EffectGraphNodeKind::UnaryEffect {
                    input: EffectGraphNodeId(1),
                    op: consumer,
                },
            },
        ],
        2,
    );
    let mut bank = session(8192);
    for _ in 0..2 {
        let output = execute(
            &mut bank,
            None,
            &graph,
            EffectFrameExtent::new(8, 6),
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        assert_eq!(output.image().unwrap().1, [-2, 7]);
        assert_ne!(output.image().unwrap().0.pixels()[0][0], 0.25);
    }
    assert_eq!(a.created.load(Ordering::SeqCst), 1);
    assert_eq!(b.created.load(Ordering::SeqCst), 1);
    assert_eq!(a.calls.load(Ordering::SeqCst), 2);
    assert_eq!(b.calls.load(Ordering::SeqCst), 2);
}

fn mask_source(id: u32, opacity: f32) -> EffectGraphNode {
    EffectGraphNode {
        id: EffectGraphNodeId(id),
        kind: EffectGraphNodeKind::MaskSource {
            shape: crate::mask::MaskShape::Rectangle {
                x: 0.,
                y: 0.,
                width: 1.,
                height: 1.,
                corner_radius: 0.,
            },
            feather: 0.,
            expansion: 0.,
            opacity,
            invert: false,
        },
    }
}

#[test]
fn complete_masks_and_grade_mattes_use_signed_alignment_and_original_alpha_laws() {
    let nominal = EffectFrameExtent::new(2, 1);
    let (picture, _) = custom(Some(([-1, 0], [0.25, 0.5, 0.75, 1.])), None);
    for (invert, op, expected) in [
        (false, crate::mask::MaskOp::Add, [0., 0.5, 0.]),
        (true, crate::mask::MaskOp::Add, [1., 0.5, 0.]),
        (false, crate::mask::MaskOp::Difference, [1., 0.5, 0.5]),
    ] {
        let graph = raw(
            vec![
                source(1, picture.clone()),
                mask_source(2, 0.5),
                EffectGraphNode {
                    id: EffectGraphNodeId(3),
                    kind: EffectGraphNodeKind::Mask {
                        input: EffectGraphNodeId(1),
                        mask: EffectGraphNodeId(2),
                        invert,
                        mask_op: op,
                    },
                },
            ],
            3,
        );
        let output = execute(
            &mut session(8192),
            None,
            &graph,
            nominal,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        assert_eq!(
            output.layout().raster(),
            Some((EffectFrameExtent::new(3, 1), [-1, 0]))
        );
        assert_eq!(
            output.image().unwrap().0.pixels().iter().map(|p| p[3]).collect::<Vec<_>>(),
            expected
        );
    }
    for (op, alpha) in [
        (crate::mask::MaskOp::Add, 0.5),
        (crate::mask::MaskOp::Subtract, 0.375),
        (crate::mask::MaskOp::Intersect, 0.25),
        (crate::mask::MaskOp::Difference, 0.25),
    ] {
        let graph = raw(
            vec![
                mask_source(1, 0.5),
                mask_source(2, 0.25),
                EffectGraphNode {
                    id: EffectGraphNodeId(3),
                    kind: EffectGraphNodeKind::MaskCombine {
                        left: EffectGraphNodeId(1),
                        right: EffectGraphNodeId(2),
                        mask_op: crate::MaskCombineMode::Coverage(op),
                    },
                },
                source(4, picture.clone()),
                EffectGraphNode {
                    id: EffectGraphNodeId(5),
                    kind: EffectGraphNodeKind::Mask {
                        input: EffectGraphNodeId(4),
                        mask: EffectGraphNodeId(3),
                        invert: false,
                        mask_op: crate::mask::MaskOp::Add,
                    },
                },
            ],
            5,
        );
        let output = execute(
            &mut session(8192),
            None,
            &graph,
            nominal,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        assert_eq!(
            output.image().unwrap().0.pixels().iter().map(|p| p[3]).collect::<Vec<_>>(),
            [0., alpha, 0.]
        );
    }
    let (grade, _) = custom(Some(([-1, 0], [0.75, 0.5, 0.25, 1.])), None);
    let graph = raw(
        vec![
            source(1, picture),
            source(2, grade),
            mask_source(3, 0.5),
            EffectGraphNode {
                id: EffectGraphNodeId(4),
                kind: EffectGraphNodeKind::MatteMix {
                    base: EffectGraphNodeId(1),
                    graded: EffectGraphNodeId(2),
                    matte: EffectGraphNodeId(3),
                    amount: 1.0,
                },
            },
        ],
        4,
    );
    let output = execute(
        &mut session(8192),
        None,
        &graph,
        nominal,
        &mut EffectProcessorControl::uncancelled(),
    )
    .unwrap();
    assert_eq!(
        output.image().unwrap().0.pixels(),
        &[[0.25, 0.5, 0.75, 1.], [0.5, 0.5, 0.5, 1.], [0.; 4]]
    );
}

#[test]
fn complete_stop_blocks_publication_and_later_native_nodes() {
    let (producer, a) = custom(Some(([-2, 7], [0.25, 0.5, 0.75, 1.])), None);
    let (consumer, b) = custom(None, None);
    let graph = raw(
        vec![
            source(1, producer),
            EffectGraphNode {
                id: EffectGraphNodeId(2),
                kind: EffectGraphNodeKind::UnaryEffect {
                    input: EffectGraphNodeId(1),
                    op: EffectRenderOp::GaussianBlur { radius: 2. },
                },
            },
            EffectGraphNode {
                id: EffectGraphNodeId(3),
                kind: EffectGraphNodeKind::UnaryEffect {
                    input: EffectGraphNodeId(2),
                    op: consumer,
                },
            },
        ],
        3,
    );
    let mut after_producer = 0;
    let mut checkpoint = || {
        if a.calls.load(Ordering::SeqCst) > 0 {
            after_producer += 1;
        }
        (after_producer >= 3).then_some(EffectProcessorStopReason::Canceled)
    };
    let mut bank = session(8192);
    assert!(matches!(
        execute(
            &mut bank,
            None,
            &graph,
            EffectFrameExtent::new(8, 6),
            &mut EffectProcessorControl::new(&mut checkpoint)
        ),
        Err(EffectFloatExecutionError::Stopped { reason: EffectProcessorStopReason::Canceled })
    ));
    assert_eq!(a.calls.load(Ordering::SeqCst), 1);
    assert_eq!(b.calls.load(Ordering::SeqCst), 0);
    assert_eq!(bank.diagnostics().processor_instances, 0);
}

#[test]
fn complete_domain_edges_transform_only_supported_pixels_on_inherited_converter() {
    let display =
        EffectColorDomain::DisplayEncodedRgb { color_space: mondrian_core::ColorSpace::Rec709 };
    let graph = compile_reference_effect_graph_in_domain(
        &EffectRenderPlan {
            ops: vec![EffectRenderOp::ColorAdjust {
                exposure: 1.,
                contrast: 1.,
                saturation: 1.,
                working_color_space: WorkingColorSpace::LinearRec709,
            }],
        },
        EffectColorDomainContract::preserving(display),
    )
    .unwrap();
    let source = padded([-2, 4], vec![[0.25, 0.5, 1.5, 0.75]; 6]);
    let mut calls = Vec::new();
    let mut converter = |pixels: &mut [[f32; 4]], edge: EffectDomainTransition| {
        assert_eq!(
            pixels.len(),
            6,
            "allocation fringe cannot enter color processing"
        );
        calls.push(edge);
        let gain = if edge.from == EffectColorDomain::SceneLinearRgb {
            2.
        } else {
            0.5
        };
        for pixel in pixels {
            for channel in &mut pixel[..3] {
                *channel *= gain;
            }
        }
        Ok(())
    };
    let output = EffectProcessorControl::uncancelled()
        .with_borrowed_domain_processor(&mut converter, |control| {
            execute(
                &mut session(8192),
                Some(&source),
                &graph,
                EffectFrameExtent::new(8, 6),
                control,
            )
        })
        .unwrap();
    assert_eq!(calls.len(), graph.domain_plan().transitions.len());
    assert_eq!(output.layout().support(), source.layout().support());
    // Layout propagation uses the same domain/alpha rules without requesting a
    // pixel converter. Actual upstream DSP, if demanded by a provider, still
    // needs the original conversion service in that invocation.
    let layout = query(
        &mut session(8192),
        Some(source.layout()),
        &graph,
        EffectFrameExtent::new(8, 6),
        &mut EffectProcessorControl::uncancelled(),
    )
    .unwrap();
    assert_eq!(layout, output.layout());
    assert_eq!(calls.len(), graph.domain_plan().transitions.len());
    assert_eq!(output.image().unwrap().1, [-2, 4]);
    for pixel in output.image().unwrap().0.pixels() {
        for (actual, expected) in pixel.iter().zip([0.5, 1., 3., 0.75]) {
            assert!((*actual - expected).abs() < 1e-5);
        }
    }
}

#[test]
fn complete_actual_sampling_and_unknown_support_survive_cpu_and_image_nodes() {
    let sampling = ImageSampling::new(
        mondrian_core::SampleAspectRatio::new(3, 2).unwrap(),
        [
            mondrian_core::Rational::new(1, 2),
            mondrian_core::Rational::new(2, 3),
        ],
    )
    .unwrap();
    let input = EffectFloatImage::from_frame(
        EffectFloatFrame::from_pixels(
            EffectFrameExtent::new(2, 1),
            format(ColorFrameAlpha::StraightFloat),
            sampling,
            vec![[0.25, 0.5, 1.5, 0.75]; 2],
        )
        .unwrap(),
        [-2, 7],
    )
    .unwrap();
    let (echo, probe) = custom(None, None);
    let graph = linear(vec![EffectRenderOp::Grain { amount: 0.25 }, echo]);
    let output = execute(
        &mut session(8192),
        Some(&input),
        &graph,
        EffectFrameExtent::new(8, 6),
        &mut EffectProcessorControl::uncancelled(),
    )
    .unwrap();
    assert_eq!(output.layout().sampling(), sampling);
    assert_eq!(output.layout().support(), None);
    assert_eq!(output.layout().raster(), input.layout().raster());
    assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn complete_input_admission_counts_actual_capacity_before_any_provider() {
    let mut pixels = Vec::with_capacity(1024);
    pixels.resize(2, [0.25, 0.5, 1.5, 0.75]);
    let input = image(
        [-2, 7],
        EffectFrameExtent::new(2, 1),
        pixels,
        ColorFrameAlpha::StraightFloat,
    );
    let (echo, probe) = custom(None, None);
    let graph = linear(vec![echo]);
    let grant = input.layout().pixel_bytes() * 4;
    assert!(input.retained_bytes() > grant);
    assert!(
        matches!(execute(&mut session(grant), Some(&input), &graph, EffectFrameExtent::new(8, 6), &mut EffectProcessorControl::uncancelled()),
        Err(EffectFloatExecutionError::WorkingSetBudgetExceeded { required_bytes, .. }) if required_bytes == input.retained_bytes())
    );
    assert_eq!(probe.calls.load(Ordering::SeqCst), 0);
    assert_eq!(probe.created.load(Ordering::SeqCst), 0);

    let frame = input.image().unwrap().0;
    let grant = input.retained_bytes() + input.layout().pixel_bytes() + ACTIVE;
    let output = execute(
        &mut session(grant),
        Some(&input),
        &graph,
        EffectFrameExtent::new(8, 6),
        &mut EffectProcessorControl::uncancelled(),
    )
    .unwrap();
    assert_eq!(output.image().unwrap().0.pixels(), frame.pixels());
    assert_eq!(
        probe.input_backing.lock().unwrap().as_slice(),
        &[(frame.pixels().as_ptr() as usize, input.retained_bytes())],
    );
}

#[test]
fn aligned_mask_and_matte_kernels_match_narrow_inputs_on_signed_rasters() {
    use super::image_values::{self, ScalarImageBuffers, ScalarImageJoin};
    let origin = [-3, 2];
    let full = EffectFrameExtent::new(3, 1);
    let support = EffectImageSupport::new([0., 0., 3., 1.], [0, 0, 3, 1], [-3, 3]).unwrap();
    let narrow = EffectImageSupport::new([1., 0., 2., 1.], [1, 0, 2, 1], [-3, 3]).unwrap();
    let value = |pixels: Vec<[f32; 4]>, domain, compact| {
        let frame = EffectFloatFrame::from_pixels(
            if compact {
                EffectFrameExtent::new(1, 1)
            } else {
                full
            },
            format(ColorFrameAlpha::StraightCoverage).with_domain(domain),
            ImageSampling::UNIT_SQUARE,
            pixels,
        )
        .unwrap();
        EffectFloatImage::from_frame(frame, if compact { [-2, 2] } else { origin })
            .unwrap()
            .with_support(if compact { narrow } else { support })
            .unwrap()
    };
    for mode in 0..10 {
        let op = [
            crate::mask::MaskOp::Add,
            crate::mask::MaskOp::Subtract,
            crate::mask::MaskOp::Intersect,
            crate::mask::MaskOp::Difference,
        ][mode % 4];
        let mut outputs = Vec::new();
        for compact in [false, true] {
            let mut inputs = vec![value(
                vec![[0.25, 0.5, 0.75, 0.75]; 3],
                if mode < 4 {
                    EffectColorDomain::AlphaMask
                } else {
                    EffectColorDomain::SceneLinearRgb
                },
                false,
            )];
            if mode == 9 {
                inputs.push(value(
                    vec![[0.75, 0.5, 0.25, 0.75]; 3],
                    EffectColorDomain::SceneLinearRgb,
                    false,
                ));
            }
            inputs.push(value(
                if compact {
                    vec![[0., 0., 0., 0.25]]
                } else {
                    vec![[0.; 4], [0., 0., 0., 0.25], [0.; 4]]
                },
                EffectColorDomain::AlphaMask,
                compact,
            ));
            let kind = if mode < 4 {
                ScalarImageJoin::Masks(crate::MaskCombineMode::Coverage(op))
            } else if mode == 9 {
                ScalarImageJoin::Matte { amount: 1.0 }
            } else {
                ScalarImageJoin::Mask { invert: mode == 8, op }
            };
            let mut owner = session(8192);
            let output = image_values::join(
                &mut ScalarImageBuffers::new(3, true, 0).unwrap(),
                inputs,
                kind,
                EffectFrameExtent::new(8, 6),
                &mut owner.processor_execution(),
                &mut 0,
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
            assert_eq!(output.layout().raster(), Some((full, origin)));
            assert_eq!(output.layout().support(), Some(support));
            outputs.push(output);
        }
        assert_eq!(outputs[0].layout(), outputs[1].layout());
        assert_eq!(
            outputs[0].image().unwrap().0.pixels(),
            outputs[1].image().unwrap().0.pixels()
        );
        if mode == 9 {
            assert_eq!(
                outputs[0].image().unwrap().0.pixels(),
                &[
                    [0.25, 0.5, 0.75, 0.75],
                    [0.375, 0.5, 0.625, 0.75],
                    [0.25, 0.5, 0.75, 0.75]
                ]
            );
        }
    }
}

#[test]
fn motion_warp_uses_the_actual_complete_image_and_charges_one_snapshot() {
    let extent = EffectFrameExtent::new(32, 16);
    let nominal = EffectFrameExtent::new(65, 49);
    let grade = MotionWarpGrade::reframe([0., 0., 1., 1.], [0.25, 0., 0.75, 1.]).unwrap();
    let op = EffectRenderOp::MotionWarp { grade: Arc::new(grade) };
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 1);
    assert_eq!(
        crate::adjustment::render_op_tile_scratch_bytes(&op, 32, 16),
        0
    );
    let graph = linear(vec![op]);
    let input = image(
        [-5, 4],
        extent,
        vec![[2., -0.3, 0.12, 0.5]; 512],
        ColorFrameAlpha::StraightCoverage,
    );
    let run = |bytes| {
        execute(
            &mut session(bytes),
            Some(&input),
            &graph,
            nominal,
            &mut EffectProcessorControl::uncancelled(),
        )
    };
    let bytes = input.retained_bytes() * 3;
    assert!(
        matches!(run(bytes-1),Err(EffectFloatExecutionError::WorkingSetBudgetExceeded{required_bytes,budget_bytes})
         if required_bytes==budget_bytes+1)
    );
    let frame = run(bytes).unwrap();
    assert_eq!(frame.layout().raster(), Some((extent, [-5, 4])));
    let pixels = frame.image().unwrap().0.pixels();
    assert_eq!(pixels[0], [0.; 4]);
    assert_eq!(pixels[8], [2., -0.3, 0.12, 0.5]);
    assert_eq!(pixels[24], [0.; 4]);
}

fn point_trails_op() -> EffectRenderOp {
    use crate::tracking::{
        trajectories::{PointSample, PointSeeds, PointTracks, TrackRequest},
        PointMatch, PointTrackingSettings,
    };
    let time = TimelineTime::new(0, 1).unwrap();
    let sample = PointSample {
        time,
        observations: Box::new([PointMatch::Tracked {
            position: [8.5 / 32., 12.5 / 32.],
            confidence: 1.,
            round_trip_error_px: 0.,
        }]),
    };
    let request = TrackRequest {
        reference: 0,
        seeds: PointSeeds::Automatic(1),
        matching: PointTrackingSettings::default(),
    };
    let tracks: PointTracks = serde_json::from_value(serde_json::json!({
        "request": request, "raster": [32, 32], "samples": [sample],
    }))
    .unwrap();
    EffectRenderOp::PointTrails {
        grade: Arc::new(PointTrailsGrade::new(&tracks, time, 0).unwrap().unwrap()),
    }
}

#[test]
fn point_trails_charge_tile_scratch_once_on_the_grown_raster() {
    let extent = EffectFrameExtent::new(32, 32);
    let graph = linear(vec![
        EffectRenderOp::GrowBounds { grade: GrowBoundsGrade::new(2.).unwrap() },
        point_trails_op(),
    ]);
    let budget = estimate_compiled_float_raster_working_bytes(&graph, extent, &[]).unwrap();
    // One input raster, one grown raster, one marker and 3x3 tile words.
    assert_eq!(budget, (32 * 32 + 36 * 36) * 16 + 48 + 9 * 4);
    let data = vec![[0.; 4]; 32 * 32];
    let input = EffectFloatFrameView::new(
        extent,
        format(ColorFrameAlpha::StraightCoverage),
        ImageSampling::UNIT_SQUARE,
        &data,
    );
    let run = |bytes| {
        session(bytes).apply_compiled_rgba_f32(
            input,
            &graph,
            0,
            &mut EffectProcessorControl::uncancelled(),
        )
    };
    assert!(
        matches!(run(budget-1),Err(EffectFloatExecutionError::AuxiliaryInput(
        EffectExecutionError::AuxiliaryWorkingSetBudgetExceeded {required_bytes,..}
    )) if required_bytes==budget)
    );
    let result = run(budget).unwrap();
    assert_eq!(result.extent(), EffectFrameExtent::new(36, 36));
    assert_eq!(result.pixels()[14 * 36 + 10], [0., 0.85, 1., 1.]);
}

#[test]
fn point_trails_complete_image_respects_signed_placement_and_live_scratch() {
    let nominal = EffectFrameExtent::new(32, 32);
    let extent = EffectFrameExtent::new(20, 20);
    let graph = linear(vec![point_trails_op()]);
    let input = image(
        [-3, 4],
        extent,
        vec![[0.; 4]; 400],
        ColorFrameAlpha::StraightCoverage,
    );
    // The caller retains the complete image while a private copy is drawn.
    let bytes = 2 * input.retained_bytes() + 48 + 4 * 4;
    let run = |limit| {
        execute(
            &mut session(limit),
            Some(&input),
            &graph,
            nominal,
            &mut EffectProcessorControl::uncancelled(),
        )
    };
    assert!(
        matches!(run(bytes-1),Err(EffectFloatExecutionError::WorkingSetBudgetExceeded{required_bytes,budget_bytes})
        if required_bytes==budget_bytes+1)
    );
    let result = run(bytes).unwrap();
    assert_eq!(result.layout().raster(), Some((extent, [-3, 4])));
    assert_eq!(
        result.image().unwrap().0.pixels()[8 * 20 + 11],
        [0., 0.85, 1., 1.]
    );
    assert_eq!(input.image().unwrap().0.pixels()[8 * 20 + 11], [0.; 4]);
}

#[test]
fn point_trails_recover_the_full_origin_after_two_odd_resizes() {
    let extent = EffectFrameExtent::new(32, 32);
    let enlarge = || EffectRenderOp::DetailPreservingUpscale {
        grade: DetailPreservingUpscaleGrade::new(103., 0., 0., UpscaleAlpha::Bilinear).unwrap(),
    };
    let graph = linear(vec![enlarge(), enlarge(), point_trails_op()]);
    let data = vec![[0.; 4]; 32 * 32];
    let input = EffectFloatFrameView::new(
        extent,
        format(ColorFrameAlpha::StraightCoverage),
        ImageSampling::UNIT_SQUARE,
        &data,
    );
    let result = apply_compiled_effect_graph_rgba_f32(input, &graph, 0).unwrap();
    assert_eq!(result.extent(), EffectFrameExtent::new(34, 34));
    assert_eq!(result.pixels()[13 * 34 + 9], [0., 0.85, 1., 1.]);
    assert_ne!(result.pixels()[14 * 34 + 10], [0., 0.85, 1., 1.]);
}
