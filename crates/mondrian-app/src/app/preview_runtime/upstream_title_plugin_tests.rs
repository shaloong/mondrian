//! Actual glyph crops on authored General ports, without a canvas-sized source oracle.
use super::*;
use mondrian_core::BasicTitle;
use mondrian_effects::EffectProcessorControl;

const TITLE_RATE: Rational = Rational::FPS_24;
const TITLE_CANVAS: [u32; 2] = [317, 179];
const TITLE_END: i64 = 48;
const CURVE_END: i64 = 36;
const TITLE_FRAMES: [i64; 4] = [6, 18, 30, 18];

pub(super) fn write_title(state: &mut AppState, clip: ClipId, values: &[(&str, PropertyValue)]) {
    let bag = state
        .active_sequence()
        .unwrap()
        .find_clip(clip)
        .unwrap()
        .intrinsic_parameter_bag();
    let writes = values
        .iter()
        .filter(|(path, value)| {
            let parameter = bag.address_for_path(path).unwrap();
            let property = bag.property_by_address(&parameter).unwrap().1;
            property.is_animated() || property.static_value() != value
        })
        .map(|(path, value)| ParameterValueWrite::Value {
            parameter: bag.address_for_path(path).unwrap(),
            value: value.clone(),
        })
        .collect::<Vec<_>>();
    if !writes.is_empty() {
        state
            .dispatch_action(
                ProductAction::Clip(ClipProductAction::WriteParameterValues(Box::new(
                    ClipWriteParameterValuesPayload { clip_id: clip, writes },
                )))
                .into_external_action(),
            )
            .unwrap();
    }
}

pub(super) fn animate_title_input(
    state: &mut AppState,
    clip: ClipId,
    owner: Option<EffectId>,
    parameter: AnimationParameterAddress,
    end: TimelineTime,
    values: [f64; 2],
) {
    let dispatch = |state: &mut AppState, edit| {
        let action = if let Some(effect_id) = owner {
            ProductAction::VisualEffect(VisualEffectProductAction::EditNumericCurve(Box::new(
                VisualEffectEditNumericCurvePayload {
                    clip_id: clip,
                    effect_id,
                    parameter: parameter.clone(),
                    edit,
                },
            )))
        } else {
            ProductAction::Clip(ClipProductAction::EditNumericCurve(Box::new(
                ClipEditNumericCurvePayload {
                    clip_id: clip,
                    parameter: parameter.clone(),
                    channel_index: 0,
                    edit,
                },
            )))
        };
        state.dispatch_action(action.into_external_action()).unwrap();
    };
    for (time, value) in [TimelineTime::ZERO, end].into_iter().zip(values) {
        dispatch(
            state,
            ClipCurveEditPayload::Upsert {
                keyframe_id: None,
                point: ClipCurveAuthorPoint { time, value: AnimationChannelValue::Number(value) },
            },
        );
    }
    let bag = owner.map_or_else(
        || {
            state
                .active_sequence()
                .unwrap()
                .find_clip(clip)
                .unwrap()
                .intrinsic_parameter_bag()
        },
        |id| effect(state, clip, id).properties,
    );
    let keys = bag.property_by_address(&parameter).unwrap().1.channel(0).unwrap().keyframes();
    assert_eq!(keys.len(), values.len());
    let nonlinear = keys
        .iter()
        .filter(|key| {
            key.interp_in != KeyframeInterpolation::Linear
                || key.interp_out != KeyframeInterpolation::Linear
        })
        .map(|key| key.id)
        .collect::<Vec<_>>();
    if !nonlinear.is_empty() {
        dispatch(
            state,
            ClipCurveEditPayload::SetInterpolations {
                keyframe_ids: nonlinear,
                interpolation: mondrian_core::automation::InterpolationType::Linear,
            },
        );
    }
}

fn title_reference(
    state: &AppState,
    clip: ClipId,
    frame: i64,
    authored: f64,
) -> mondrian_renderer::CpuColorFrame {
    use mondrian_renderer::*;
    let mut plain = state.active_sequence().unwrap().clone();
    let raw = plain
        .video_tracks
        .iter_mut()
        .flat_map(|track| &mut track.clips)
        .find(|candidate| candidate.id == clip)
        .unwrap();
    strip_fixture_effects(raw);
    let mondrian_core::timeline_data::ClipContent::BasicTitle { title } = &raw.content else {
        panic!("actual Basic Title author");
    };
    let title = title.clone();
    let color = plain
        .settings
        .root_program_color_context(state.project_color_environment())
        .unwrap();
    let program = PreparedVisualProgram::prepare(&plain).unwrap();
    let plan = evaluate_prepared_visual_program(
        &program,
        TimelineEvaluationRequest::export(FramePosition::new(frame, plain.time_base())),
    )
    .unwrap();
    let [TimelineRenderPlanElement::BasicTitle(title_plan)] = plan.elements.as_slice() else {
        panic!("one original title plan");
    };
    let contract = program.materialization_contract();
    let resolution = plain.settings.resolution;
    let ticks = [frame * 4, frame * 4 + 2, frame * 4 - 1];
    let mut rasterizer = BasicTitleRasterizer::new();
    let rasters = ticks.map(|tick| {
        rasterizer
            .rasterize(
                &title
                    .evaluate(TimelineTime::new(tick * TITLE_RATE.den, TITLE_RATE.num * 4).unwrap())
                    .unwrap(),
                contract.author_resolution(),
                contract.title_safe_margin(),
                resolution,
                color.working_color_space(),
                contract.sample_aspect_ratio(),
            )
            .unwrap()
    });
    let input = rasters.each_ref().map(|raster| raster.frame().rgba_f32());
    let origins = rasters.each_ref().map(|raster| raster.sampled_origin());
    assert!(input.iter().all(|source| !source.alpha.is_premultiplied()));
    assert!(
        input[0].data.iter().any(|pixel| pixel[3] == 0.),
        "glyph holes/padding"
    );
    assert!(
        input[0].data.iter().any(|pixel| pixel[3] > 0. && pixel[3] < 0.6),
        "glyph edge coverage"
    );
    assert_ne!(
        [input[0].width, input[0].height],
        TITLE_CANVAS,
        "actual crop, not canvas"
    );
    if frame == TITLE_FRAMES[2] {
        assert!(
            input[0].data.iter().enumerate().any(|(index, pixel)| {
                let x = i64::from(origins[0][0]) + (index % input[0].width as usize) as i64;
                // The explicit -24px Clip translation reveals this strip. Canvas
                // clipping in the source producer would discard visible glyphs.
                pixel[3] > 0.
                    && x >= i64::from(TITLE_CANVAS[0])
                    && x < i64::from(TITLE_CANVAS[0]) + 24
            }),
            "fixture retains glyph ink that Clip placement reveals from outside the canvas"
        );
    }
    assert!(
        input.iter().skip(1).zip(origins.iter().skip(1)).any(|(source, origin)| {
            [source.width, source.height] != [input[0].width, input[0].height]
                || *origin != origins[0]
        }),
        "fractional font animation changes an actual input domain"
    );
    let gains = ticks.map(|tick| 2_f32.powf(tick as f32 / (4 * CURVE_END) as f32));
    let mut output = input[0].clone();
    for y in 0..output.height {
        for x in 0..output.width {
            let mut pixel = [0., 0., 0., 0.6];
            for (index, source) in input.iter().enumerate() {
                // GeneralProbe samples straight RGB in one absolute title plane.
                // Its output alpha is 0.6 even in a glyph hole; multiplying these
                // input lanes by glyph coverage would conceal association bugs.
                let sx = i64::from(x) + i64::from(origins[0][0]) - i64::from(origins[index][0]);
                let sy = i64::from(y) + i64::from(origins[0][1]) - i64::from(origins[index][1]);
                if sx >= 0
                    && sy >= 0
                    && sx < i64::from(source.width)
                    && sy < i64::from(source.height)
                {
                    let sample = source.data[sy as usize * source.width as usize + sx as usize];
                    for lane in 0..3 {
                        pixel[lane] += (index + 1) as f32 * sample[lane] * gains[index];
                    }
                }
            }
            for lane in &mut pixel[..3] {
                *lane *= (1. + authored) as f32;
            }
            output.data[y as usize * output.width as usize + x as usize] = pixel;
        }
    }
    let output = CpuColorFrame::working(output);
    let transform = project_basic_title_transform(
        title_plan.transform,
        rasters[0].sampled_source_to_author(),
        contract.author_resolution(),
        resolution,
    )
    .unwrap();
    // Only final placement uses the original compositor. Neither the plugin,
    // its prefix, source callbacks nor graph executor participate in the oracle.
    composite_timeline_elements_color_frame(
        resolution.width,
        resolution.height,
        &[TimelineCompositeElement::Media(TimelineMediaLayer {
            frame: &output,
            opacity: title_plan.opacity,
            blend_mode: title_plan.blend_mode,
            transform,
            effect_graph: title_plan.effect_graph.clone(),
            frame_seed: title_plan.frame_seed,
            processor_input_plan: None,
        })],
        TimelineCompositeOptions::default(),
        TimelineEffectColorRuntime::new(
            color.engine(),
            color.working_color_space(),
            mondrian_core::ImageSampling::UNIT_SQUARE,
        ),
        &mut TimelineCompositeScratch::default(),
        &mut EffectProcessorControl::uncancelled(),
    )
    .unwrap()
}

fn verify_title(
    runtime: &PreviewProductionRuntime<()>,
    state: &mut AppState,
    clip: ClipId,
    id: EffectId,
    authored: f64,
    lifecycles: &mut Lifecycles,
) {
    let before = serde_json::to_value(state.active_sequence().unwrap().find_clip(clip)).unwrap();
    for frame in TITLE_FRAMES {
        let expected = title_reference(state, clip, frame, authored);
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        let (preview, feedback) = acquire_working(runtime, state, frame);
        assert_eq!(
            [preview.descriptor().width, preview.descriptor().height],
            TITLE_CANVAS
        );
        assert_eq!(preview.rgba_f32().sampling, expected.rgba_f32().sampling);
        assert_eq!(
            preview.rgba_f32().color_space,
            expected.rgba_f32().color_space
        );
        for (i, (actual, reference)) in
            preview.rgba_f32().data.iter().zip(&expected.rgba_f32().data).enumerate()
        {
            let actual = associated_sample(*actual, preview.descriptor().alpha);
            let reference = associated_sample(*reference, expected.descriptor().alpha);
            for lane in 0..4 {
                assert!(
                    (actual[lane] - reference[lane]).abs() < 2e-5,
                    "title frame={frame}, pixel={i}, lane={lane}: {actual:?} != {reference:?}"
                );
            }
        }
        let captured = crate::app::exporting::capture_timeline_export_snapshot(
            state,
            state.active_sequence().unwrap().clone(),
            vec![],
            mondrian_export::preset::TimelineExportRange::WorkArea {
                start_frame: 0,
                end_frame_exclusive: TITLE_END,
            },
            false,
        )
        .unwrap();
        let exported = mondrian_export::queue::export_visual_frame_validation(
            &captured,
            frame,
            state.active_sequence().unwrap().settings.resolution,
        )
        .unwrap();
        assert_eq!(
            preview, exported.working_frame,
            "actual title Preview/Export working pixels"
        );
        assert_eq!(feedback.len(), 1);
        let receipt = feedback.iter().next().unwrap();
        assert_eq!(receipt.occurrence_id(), id.into());
        assert_ne!(
            [receipt.preparation.width, receipt.preparation.height],
            TITLE_CANVAS,
            "original title reference differs from sequence canvas"
        );
        lifecycles.observe(receipt);
        assert_eq!(
            serde_json::to_value(state.active_sequence().unwrap().find_clip(clip)).unwrap(),
            before,
            "rendering preserves original title, curves and port intent"
        );
    }
    lifecycles.publish(runtime);
}

#[test]
#[ignore = "requires GeneralProbe upstream, same-source normal Product and OCIO; original glyph producer"]
fn general_upstream_real_title_uses_original_preview_and_export_sources() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    enter_qualification("general_upstream_real_title_uses_original_preview_and_export_sources");
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERAL_BINARY").unwrap());
    assert_eq!(
        crate::app::packaged_worker::discover_openfx_worker().unwrap(),
        helper
    );
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let [plugin] = inspection.plugins.as_slice() else {
        panic!("one General fixture");
    };
    let kind = crate::openfx_effect::register_selected_openfx_version(
        &helper,
        &inspection,
        plugin,
        crate::openfx_host::OpenFxContext::General,
    )
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let mut state = AppState::new();
    pin_standard_execution_resources(&mut state);
    state
        .create_new_project_at(
            directory.path().join("title.mdp"),
            "General real title",
            TITLE_CANVAS[0],
            TITLE_CANVAS[1],
            TITLE_RATE,
        )
        .unwrap();
    state.seek(0).unwrap();
    let clip = state.create_basic_title_at_playhead().unwrap();
    let time_base = state.active_sequence().unwrap().time_base();
    let end = TimelineTime::from_frame_position(FramePosition::new(TITLE_END, time_base)).unwrap();
    if state
        .active_sequence()
        .unwrap()
        .find_clip(clip)
        .unwrap()
        .end_position()
        .unwrap()
        != end
    {
        state
            .dispatch_action(
                ProductAction::Timeline(TimelineProductAction::TrimClips(
                    TimelineTrimClipsPayload {
                        clip_ids: vec![clip],
                        edge: TimelineTrimPayloadEdge::Out,
                        position: FramePosition::new(TITLE_END, time_base),
                    },
                ))
                .into_external_action(),
            )
            .unwrap();
    }
    write_title(
        &mut state,
        clip,
        &[
            (
                BasicTitle::FONT_FAMILY_PATH,
                PropertyValue::Text(
                    std::env::var("MONDRIAN_OPENFX_TITLE_FONT_FAMILY")
                        .expect("explicit installed fixture font"),
                ),
            ),
            (BasicTitle::FONT_WEIGHT_PATH, PropertyValue::Int(400)),
            (
                BasicTitle::FONT_STYLE_PATH,
                PropertyValue::Enum("normal".into()),
            ),
            (BasicTitle::TRACKING_PATH, PropertyValue::Float(0.)),
            (BasicTitle::LINE_HEIGHT_PATH, PropertyValue::Float(1.2)),
            (
                BasicTitle::HORIZONTAL_ALIGN_PATH,
                PropertyValue::Enum("center".into()),
            ),
            (
                BasicTitle::VERTICAL_ALIGN_PATH,
                PropertyValue::Enum("center".into()),
            ),
            (
                BasicTitle::TEXT_PATH,
                PropertyValue::Text("MMMMMMMMO".into()),
            ),
            (
                BasicTitle::FILL_PATH,
                PropertyValue::Color(Color { r: 2., g: -0.25, b: 1.5, a: 0.6 }),
            ),
        ],
    );
    let bag = state
        .active_sequence()
        .unwrap()
        .find_clip(clip)
        .unwrap()
        .intrinsic_parameter_bag();
    let position = bag
        .address_for_path(mondrian_timeline::clip::Transform2D::POSITION_PATH)
        .unwrap();
    state
        .dispatch_action(
            ProductAction::Clip(ClipProductAction::WriteParameterValues(Box::new(
                ClipWriteParameterValuesPayload {
                    clip_id: clip,
                    writes: vec![ParameterValueWrite::Channels {
                        parameter: position,
                        channel_values: vec![(0, -24.), (1, -11.)],
                    }],
                },
            )))
            .into_external_action(),
        )
        .unwrap();
    let curve_end = TimelineTime::new(CURVE_END * TITLE_RATE.den, TITLE_RATE.num).unwrap();
    animate_title_input(
        &mut state,
        clip,
        None,
        bag.address_for_path(BasicTitle::FONT_SIZE_PATH).unwrap(),
        curve_end,
        [40., 72.],
    );
    install_temporal_plugin_catalog(
        &mut state,
        &binary,
        &kind,
        &directory.path().join("preferences.json"),
        crate::openfx_host::OpenFxContext::General,
    );
    let correction = state
        .add_effect_to_clip(clip, mondrian_effects::EffectType::BasicCorrection)
        .unwrap();
    // This scene tests exposure, not the product's calibration defaults.
    for name in ["contrast", "saturation"] {
        let node = effect(&state, clip, correction);
        let parameter = node
            .properties
            .unique_address_for_parameter_id(
                &mondrian_effects::EffectType::BasicCorrection.parameter_id(name).unwrap(),
            )
            .unwrap();
        let value = PropertyValue::Float(1.);
        if node.properties.property_by_address(&parameter).unwrap().1.static_value() != &value {
            state
                .dispatch_action(
                    ProductAction::VisualEffect(VisualEffectProductAction::SetParameterValue(
                        Box::new(VisualEffectSetParameterValuePayload {
                            clip_id: clip,
                            effect_id: correction,
                            write: ParameterValueWrite::Value { parameter, value },
                        }),
                    ))
                    .into_external_action(),
                )
                .unwrap();
        }
    }
    let exposure = effect(&state, clip, correction)
        .properties
        .unique_address_for_parameter_id(
            &mondrian_effects::EffectType::BasicCorrection.parameter_id("exposure").unwrap(),
        )
        .unwrap();
    animate_title_input(
        &mut state,
        clip,
        Some(correction),
        exposure,
        curve_end,
        [0., 1.],
    );
    let id = state.add_effect_to_clip(clip, kind).unwrap();
    let connections = ["Detail", "Backdrop", "Foreground"]
        .map(|port| EffectImageInput {
            port: port.into(),
            source: EffectImageInputSource::Upstream,
        })
        .into();
    assert!(state.set_clip_effect_image_inputs(clip, id, Some(connections)).unwrap());
    let parameters = effect(&state, clip, id)
        .properties
        .iter()
        .filter(|(_, property)| matches!(property.static_value(), PropertyValue::Double(_)))
        .map(|(_, property)| property.address())
        .collect::<Vec<_>>();
    let [parameter] = parameters.as_slice() else {
        panic!("one native Double");
    };
    set_value(&mut state, clip, id, parameter, 0.5);
    let owners = with_preview_runtime(|runtime| {
        let mut lifecycles = Lifecycles { phase: "title_live", ..Default::default() };
        verify_title(runtime, &mut state, clip, id, 0.5, &mut lifecycles);
        set_value(&mut state, clip, id, parameter, 0.875);
        verify_title(runtime, &mut state, clip, id, 0.875, &mut lifecycles);
        write_title(
            &mut state,
            clip,
            &[(
                BasicTitle::TEXT_PATH,
                PropertyValue::Text("OOOOOOOOj".into()),
            )],
        );
        verify_title(runtime, &mut state, clip, id, 0.875, &mut lifecycles);
        assert!(state.undo_timeline().unwrap());
        verify_title(runtime, &mut state, clip, id, 0.875, &mut lifecycles);
        assert!(state.redo_timeline().unwrap());
        verify_title(runtime, &mut state, clip, id, 0.875, &mut lifecycles);
        lifecycles.owners
    });
    let before = serde_json::to_value(state.active_sequence().unwrap().find_clip(clip)).unwrap();
    let saved = directory.path().join("reopened.mdp");
    state.save_project_file_as(saved.clone()).unwrap();
    state.close_project().unwrap();
    drop(state);
    let mut reopened = AppState::new();
    pin_standard_execution_resources(&mut reopened);
    reopened.open_project_file(saved).unwrap();
    assert_eq!(
        serde_json::to_value(reopened.active_sequence().unwrap().find_clip(clip)).unwrap(),
        before
    );
    with_preview_runtime(|runtime| {
        let mut lifecycles = Lifecycles { phase: "title_reopened", ..Default::default() };
        verify_title(runtime, &mut reopened, clip, id, 0.875, &mut lifecycles);
        assert!(
            lifecycles.owners.keys().all(|owner| !owners.contains_key(owner)),
            "fresh Runtime cannot reuse retired title processor owners"
        );
    });
    reopened.close_project().unwrap();
}
