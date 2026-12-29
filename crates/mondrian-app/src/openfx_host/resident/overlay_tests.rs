use super::*;
use crate::app::preview_viewer_overlay::OpenFxViewerLayerProjection;
use crate::openfx_host::{
    overlay::OverlayAction, OverlayGeometry, OverlayInput, OverlayPen, OverlayResult,
};
use mondrian_core::{ColorFrameAlpha, ImageSampling, SampleAspectRatio};
use mondrian_effects::{EffectColorDomain, EffectValueFormat, EffectWorkingPrecision};
use mondrian_ui_core::types::Rect;
use mondrian_ui_widgets::{ViewerExternalTexturePresentation, ViewerPresentationGeometry};

#[test]
fn overlay_canonical_projection_uses_original_plane_and_asymmetric_sampling() {
    let size = [32, 20];
    let sampling = ImageSampling::new(
        SampleAspectRatio::new(2, 1).unwrap(),
        [
            mondrian_core::Rational::new(1, 2),
            mondrian_core::Rational::new(1, 4),
        ],
    )
    .unwrap();
    let frame = OpenFxOverlayFrame {
        owner: mondrian_core::EffectProcessorOwnerId::new(),
        sequence: 1,
        sampled_extent: size,
        sampling,
        content: crate::openfx_host::overlay::OverlayContent::Commands,
    };
    let layer = OpenFxViewerLayerProjection::new(size, [0.0, -0.5, 14.0, 2.0, 0.0, -5.0], [80, 40])
        .unwrap();
    let viewport = ViewerPresentationGeometry {
        canvas_rect: Rect::new(-4.0, 3.0, 160.0, 120.0),
        visible_rect: Rect::new(0.0, 3.0, 160.0, 65.0),
        presentation: ViewerExternalTexturePresentation::full_frame(320, 130).unwrap(),
    };
    let projection = layer.canonical_projection(frame, viewport, 2.0).unwrap();
    // [16, 60] in canonical coordinates is [4, 5] on the sampled plane.
    assert_eq!(projection.map_point([16.0, 60.0]), Some([19.0, 12.0]));
    assert_eq!(
        projection.map_point([16.0, 60.0]),
        layer.map_sampled_point([4.0, 5.0], viewport)
    );
    let geometry = projection.draw_geometry([[0.0, 0.0, 0.0, 1.0]; 7]).unwrap();
    assert_eq!(geometry.pixel_scale, [1.0 / 3.0, 2.0]);
    assert_eq!(geometry.viewport_size, [320.0, 130.0]);
    let pen = projection.pen_at([19.0, 12.0], 0.75).unwrap();
    assert_eq!(pen.canonical, [16.0, 60.0]);
    assert_eq!(pen.viewport, [38, 111]);
    assert_eq!(pen.pressure, 0.75);
    let outside = projection.pen_at([-1.0, 70.0], 0.0).unwrap();
    assert_eq!(outside.viewport, [-2, -5]);
    assert!(projection.pen_at([f64::INFINITY, 12.0], 0.75).is_none());
    assert!(projection.pen_at([19.0, 12.0], f64::NAN).is_none());
    assert!(projection.pen_at([f64::from(i32::MAX), 12.0], 0.75).is_none());
    assert!(layer.canonical_projection(frame, viewport, f32::NAN).is_none());
    let wrong_plane = OpenFxOverlayFrame { sampled_extent: [32, 10], ..frame };
    assert!(layer.canonical_projection(wrong_plane, viewport, 2.0).is_none());
}

#[test]
#[ignore = "requires the native ViewerOverlayProbe and the Mondrian product worker"]
fn viewer_overlay_follows_published_pixels_on_the_original_worker() {
    qualify_viewer_overlay(false);
}

#[test]
#[ignore = "requires ViewerOverlayProbe and matching normal Product"]
fn viewer_overlay_retries_setup_on_the_original_worker() {
    const TEST: &str =
        "openfx_host::resident::overlay_tests::viewer_overlay_retries_setup_on_the_original_worker";
    if super::super::shared_frame_tests::qualification_child(
        TEST,
        &[("MONDRIAN_OPENFX_VIEWER_RETRY_MEMORY", "1")],
    ) {
        qualify_viewer_overlay(true);
    }
}

fn qualify_viewer_overlay(retries_memory: bool) {
    let path = |key| PathBuf::from(std::env::var_os(key).expect(key));
    let helper = path("MONDRIAN_OPENFX_PRODUCT_BINARY");
    let binary = path("MONDRIAN_OPENFX_VIEWER_OVERLAY_BINARY");
    let log = path("MONDRIAN_OPENFX_VIEWER_OVERLAY_LOG");
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let plugin = inspection.unique_plugin("org.mondrian.fixture.viewer-overlay").unwrap();
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightFloat,
    );
    let context = OpenFxContext::Generator;
    let size = 16;
    let description = |overlay| {
        crate::openfx_host::description::observe_selected_openfx_with_profile(
            &helper,
            &inspection,
            plugin,
            context,
            overlay,
            &mut || Ok(()),
        )
        .unwrap()
        .outcome
        .unwrap()
    };
    let legacy = description(OpenFxOverlayMode::Disabled);
    let viewer = description(OpenFxOverlayMode::AdvertiseV2);
    assert_eq!(legacy.label, "Viewer Overlay Legacy");
    assert_eq!(viewer.label, "Viewer Overlay V2");
    assert_eq!(viewer.parameters, legacy.parameters);
    assert_eq!(viewer.clips, legacy.clips);

    let ordered =
        OpenFxRenderMode::Ordered(OpenFxSequentialRange { first_frame: 7, last_frame: 7 });
    assert!(validate_session_mode(ordered, OpenFxOverlayMode::AdvertiseV2).is_ok());
    assert!(validate_session_mode(ordered, OpenFxOverlayMode::DrawV2).is_err());

    let mut session = OpenFxFilterSession::prepare_selected_for_render(
        crate::openfx_host::OpenFxSessionRequest {
            helper: &helper,
            inspection: &inspection,
            plugin,
            width: size,
            height: size,
            input_format: format,
            project_geometry: EffectProjectGeometry::new(size, size, SampleAspectRatio::SQUARE)
                .unwrap(),
            context,
            input_layout: OpenFxInputLayout::for_context(context).unwrap(),
        },
        crate::openfx_host::OpenFxExecutionProfile::standard(
            OpenFxRenderMode::Independent,
            OpenFxFrameTransport::CompleteImage,
            OpenFxRenderBackend::Cpu,
            crate::openfx_host::OpenFxOverlayMode::DrawV2,
        ),
        None,
        &mut || Ok(()),
    )
    .unwrap();
    assert!(session.overlay_frame().is_none());
    let timing = OpenFxRenderTiming {
        frame: 7.25,
        frame_rate: 24.0,
        first_frame: 0.0,
        last_frame: 24.0,
    };
    let produce = |session: &mut OpenFxFilterSession| {
        let (output, origin) = session
            .produce_image(
                &timing,
                &BTreeMap::new(),
                None,
                ImageSampling::UNIT_SQUARE,
                &mut || Ok(()),
            )
            .unwrap()
            .into_image()
            .unwrap();
        assert_eq!(origin, [0, 0]);
        assert_eq!(output.pixels().len(), (size * size) as usize);
        assert!(output.pixels().iter().all(|pixel| *pixel == [0.125, 0.25, 0.5, 1.0]));
        session.overlay_frame().expect("the worker delivered actual generator pixels")
    };
    let geometry = |scale| OverlayGeometry {
        pixel_scale: [scale, 1.0],
        viewport_size: [640.0, 360.0],
        palette: [[0.25, 0.5, 0.75, 1.0]; 7],
    };
    let first = produce(&mut session);
    let initial = session.feedback.as_ref().unwrap().clone();
    let original = OpenFxNativeFrameIdentity::from_feedback(&initial).unwrap();
    assert_eq!(session.overlay_frame_for(original), Some(first));
    for invalid in [
        OpenFxNativeFrameIdentity {
            owner: mondrian_core::EffectProcessorOwnerId::new(),
            ..original
        },
        OpenFxNativeFrameIdentity {
            process_id: (if original.process_id.get() == 1 {
                2_u32
            } else {
                1
            })
            .try_into()
            .unwrap(),
            ..original
        },
        OpenFxNativeFrameIdentity {
            native_owner: original.native_owner + 1,
            ..original
        },
        OpenFxNativeFrameIdentity { invocation: original.invocation + 1, ..original },
    ] {
        assert!(session.overlay_frame_for(invalid).is_none());
    }
    assert_eq!(first.sampling(), ImageSampling::UNIT_SQUARE);
    assert_eq!(first.sampled_extent(), [size, size]);
    let projection = OpenFxViewerLayerProjection::new(
        [size, size],
        [0.125, 0.0, 1.0, 0.0, 0.25, 2.0],
        [size, size],
    )
    .unwrap();
    let viewport = ViewerPresentationGeometry {
        canvas_rect: Rect::new(8.0, 0.0, size as f32, size as f32),
        visible_rect: Rect::new(8.0, 0.0, 16.0, 10.0),
        presentation: ViewerExternalTexturePresentation::full_frame(16, 10).unwrap(),
    };
    let mut previous_action = first.sequence;
    if retries_memory {
        const ERR_MEMORY: i32 = 8;
        for _ in 0..2 {
            let refusal = session.draw_overlay(first, geometry(2.0)).unwrap();
            assert_eq!(
                refusal.result,
                OverlayResult::Refused { status: ERR_MEMORY }
            );
            assert!(refusal.keys.is_empty());
            let action = refusal.feedback.unwrap();
            assert_eq!(action.feedback.owner, initial.owner);
            assert_eq!(action.feedback.origin, initial.origin);
            assert_eq!(
                action.feedback.snapshot.invocation(),
                initial.snapshot.invocation()
            );
            assert!(action.action_sequence > previous_action);
            previous_action = action.action_sequence;
            assert_eq!(session.overlay_frame_for(original), Some(first));
        }
    }
    for (density, scale) in [(4.0, 2.0), (2.0, 4.0)] {
        let projection = projection.canonical_projection(first, viewport, density).unwrap();
        assert_eq!(
            projection.map_point([0.0, f64::from(size)]),
            Some([9.0, 2.0])
        );
        assert_eq!(projection.clip(), viewport.visible_rect);
        let derived = projection.draw_geometry(geometry(scale).palette).unwrap();
        assert_eq!(derived.pixel_scale, [scale, scale / 2.0]);
        let completed = session.draw_overlay(first, derived).unwrap();
        let OverlayResult::Drawn { commands, redraw } = completed.result else {
            panic!("worker dropped Draw on the current pixel frame");
        };
        let action = completed.feedback.unwrap();
        assert!(action.action_sequence > previous_action);
        previous_action = action.action_sequence;
        assert_eq!(action.feedback.owner, initial.owner);
        assert_eq!(
            action.feedback.snapshot.native_owner(),
            initial.snapshot.native_owner()
        );
        assert_eq!(
            action.feedback.snapshot.invocation(),
            initial.snapshot.invocation()
        );
        assert_eq!(action.feedback.snapshot.notices().len(), 1);
        assert_eq!(action.feedback.snapshot.notices()[0].id(), "overlay.draw");
        assert_eq!(action.feedback.snapshot.notices()[0].text(), "overlay drew");
        assert_eq!(
            action.feedback.snapshot.persistent().unwrap().id(),
            "overlay.warning"
        );
        assert_eq!(redraw, scale == 2.0);
        assert_eq!(commands.len(), 7);
        for (index, command) in commands[..6].iter().enumerate() {
            assert_eq!(command.primitive, index as i32);
            assert_eq!(command.points[0], [scale, timing.frame]);
            assert_eq!(command.colour, geometry(scale).palette[0]);
            assert_eq!((command.stipple, command.line_width), (4, 0.0));
        }
        assert_eq!(commands[6].points, [[scale, timing.frame]]);
        assert_eq!(commands[6].text.as_deref(), Some("\u{03b1}"));

        use crate::app_ui::openfx_overlay_paint::OpenFxCanvasOverlay;
        use mondrian_ui_core::PaintContext;
        use mondrian_ui_renderer::{DrawCommand, DrawEncoder};
        use mondrian_ui_widgets::ViewerCanvasOverlay;

        let overlay = OpenFxCanvasOverlay::new("qualified".into(), projection, commands, 11.0)
            .expect("prepare actual DrawSuite geometry");
        let mut encoder = DrawEncoder::new();
        let theme = mondrian_ui_theme::current_theme();
        let mut ctx = PaintContext {
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: viewport.visible_rect,
            pixels_per_point: density,
        };
        overlay.paint(&mut ctx, "stale", viewport);
        ctx.pixels_per_point = density * 2.0;
        overlay.paint(&mut ctx, "qualified", viewport);
        assert!(encoder.finish().is_empty());
        let mut encoder = DrawEncoder::new();
        let mut ctx = PaintContext {
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: viewport.visible_rect,
            pixels_per_point: density,
        };
        overlay.paint(&mut ctx, "qualified", viewport);
        let commands = encoder.finish();
        assert!(
            matches!(commands.first(), Some(DrawCommand::PushClip { bounds }) if *bounds == viewport.visible_rect)
        );
        assert!(matches!(commands.last(), Some(DrawCommand::PopClip)));
        assert!(commands.iter().any(
            |command| matches!(command, DrawCommand::Line { width, .. } if *width == 1.0 / density)
        ));
        assert_eq!(
            commands
                .iter()
                .filter(|command| matches!(command, DrawCommand::Triangles { .. }))
                .count(),
            2
        );
        assert!(commands.iter().any(
            |command| matches!(command, DrawCommand::Text { text, .. } if text == "\u{03b1}")
        ));
    }
    let refused = session.draw_overlay(first, geometry(19.0)).unwrap();
    assert_eq!(refused.result, OverlayResult::Refused { status: 1 });
    let refusal = refused.feedback.unwrap();
    assert!(refusal.action_sequence > previous_action);
    assert_eq!(refusal.feedback.snapshot.notices()[0].id(), "overlay.draw");
    assert_eq!(session.take_feedback(), Some(initial.clone()));

    let second = produce(&mut session);
    assert_ne!(first, second);
    let next_render = session.feedback.as_ref().unwrap().clone();
    assert!(session.overlay_frame_for(original).is_none());
    let second_origin = OpenFxNativeFrameIdentity::from_feedback(&next_render).unwrap();
    assert_eq!(session.overlay_frame_for(second_origin), Some(second));
    assert_eq!(
        next_render.snapshot.invocation(),
        initial.snapshot.invocation() + 1
    );
    assert!(
        next_render.snapshot.notices().is_empty(),
        "Draw notices must not leak to Render"
    );
    assert_eq!(
        next_render.snapshot.persistent().unwrap().id(),
        "overlay.warning"
    );
    let stale = session.draw_overlay(first, geometry(2.0)).unwrap();
    assert_eq!(stale.result, OverlayResult::Stale);
    assert!(stale.feedback.is_none());
    let stale = session
        .overlay_action(OverlayAction::Draw {
            frame_sequence: first.sequence,
            geometry: geometry(2.0),
        })
        .unwrap();
    assert_eq!(
        stale.result,
        OverlayResult::Stale,
        "the child verifies the frame sequence"
    );
    assert!(stale.feedback.is_none());
    assert!(session.draw_overlay(second, geometry(0.0)).is_err());

    let drawn = session.draw_overlay(second, geometry(2.0)).unwrap();
    assert!(matches!(drawn.result, OverlayResult::Drawn { .. }));
    let input_projection = projection.canonical_projection(second, viewport, 4.0).unwrap();
    let pen = input_projection.pen_at([9.15625, 6.625], 0.75).unwrap();
    let input_geometry = input_projection.draw_geometry(geometry(2.0).palette).unwrap();
    let input = |session: &mut OpenFxFilterSession, event| {
        session.input_overlay(second, input_geometry.clone(), event).unwrap().result
    };
    assert_eq!(
        session
            .input_overlay(first, input_geometry.clone(), OverlayInput::GainFocus)
            .unwrap()
            .result,
        OverlayResult::Stale
    );
    assert_eq!(
        input(
            &mut session,
            OverlayInput::PenDown { geometry: pen, authoring: false }
        ),
        OverlayResult::Input {
            status: 14,
            redraw: false,
            edits: Vec::new(),
            edit_label: None,
            key_edit_group: None
        }
    );
    assert_eq!(
        input(&mut session, OverlayInput::GainFocus),
        OverlayResult::Input {
            status: 14,
            redraw: false,
            edits: Vec::new(),
            edit_label: None,
            key_edit_group: None
        }
    );
    use crate::openfx_host::OverlayKeyPhase;
    let key = |phase, symbol, text: &str| OverlayInput::Key {
        phase,
        symbol,
        text: text.to_owned(),
        gesture: Some(std::num::NonZeroU64::MIN),
    };
    let key_down = || key(OverlayKeyPhase::Down, 0, "β");
    assert_eq!(
        session.input_overlay(first, input_geometry.clone(), key_down()).unwrap().result,
        OverlayResult::Stale,
    );
    assert!(session
        .input_overlay(
            second,
            input_geometry.clone(),
            key(OverlayKeyPhase::Down, 0, "a\0b")
        )
        .is_err());
    let down = input(&mut session, key_down());
    let OverlayResult::Input {
        status: 0,
        redraw: true,
        edits,
        edit_label,
        key_edit_group: None,
    } = down
    else {
        panic!("the focused UTF-8 key did not produce a labelled edit: {down:?}");
    };
    assert_eq!(edit_label.as_deref(), Some("Adjust by key"));
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].name, "Amount");
    assert_eq!(
        edits[0].value(),
        Some(&crate::openfx_host::OpenFxParameterValue::Double(0.625))
    );
    // OFX uses the X11 KeySym value of Return and an empty UTF-8 string.
    for (phase, status) in [(OverlayKeyPhase::Repeat, 14), (OverlayKeyPhase::Up, 0)] {
        assert_eq!(
            input(&mut session, key(phase, 0xff0d, "")),
            OverlayResult::Input {
                status,
                redraw: false,
                edits: Vec::new(),
                edit_label: None,
                key_edit_group: None
            },
        );
    }
    assert!(session
        .input_overlay(
            second,
            input_geometry.clone(),
            OverlayInput::PenDown {
                geometry: OverlayPen { pressure: 1.1, ..pen },
                authoring: false
            }
        )
        .is_err());
    assert_eq!(
        input(
            &mut session,
            OverlayInput::PenDown { geometry: pen, authoring: false }
        ),
        OverlayResult::Input {
            status: 0,
            redraw: true,
            edits: Vec::new(),
            edit_label: None,
            key_edit_group: None
        }
    );
    assert_eq!(
        input(
            &mut session,
            OverlayInput::PenMotion(OverlayPen { pressure: 0.5, ..pen })
        ),
        OverlayResult::Input {
            status: 14,
            redraw: false,
            edits: Vec::new(),
            edit_label: None,
            key_edit_group: None
        }
    );
    assert_eq!(
        input(
            &mut session,
            OverlayInput::PenUp(OverlayPen { pressure: 0.0, ..pen })
        ),
        OverlayResult::Input {
            status: 0,
            redraw: true,
            edits: Vec::new(),
            edit_label: None,
            key_edit_group: None
        }
    );
    assert_eq!(
        input(&mut session, OverlayInput::LoseFocus),
        OverlayResult::Input {
            status: 0,
            redraw: false,
            edits: Vec::new(),
            edit_label: None,
            key_edit_group: None
        }
    );
    assert_eq!(
        input(&mut session, OverlayInput::GainFocus),
        OverlayResult::Input {
            status: 14,
            redraw: false,
            edits: Vec::new(),
            edit_label: None,
            key_edit_group: None
        }
    );
    let completed = session.close_overlay().unwrap();
    assert_eq!(completed.result, OverlayResult::Closed { status: 0 });
    let closed = completed.feedback.unwrap();
    assert!(closed.action_sequence > drawn.feedback.unwrap().action_sequence);
    assert_eq!(closed.feedback.owner, next_render.owner);
    assert_eq!(
        closed.feedback.snapshot.invocation(),
        next_render.snapshot.invocation()
    );
    assert_eq!(closed.feedback.snapshot.notices().len(), 1);
    assert_eq!(closed.feedback.snapshot.notices()[0].id(), "overlay.close");
    assert!(closed.feedback.snapshot.persistent().is_none());
    let closed_again = session.close_overlay().unwrap();
    assert_eq!(closed_again.result, OverlayResult::Closed { status: 14 });
    assert!(closed_again.feedback.is_none());
    assert_eq!(session.take_feedback(), Some(next_render));
    assert_eq!(session.overlay_frame(), Some(second));
    produce(&mut session);
    let after_close = session.take_feedback().unwrap();
    assert_eq!(
        after_close.snapshot.invocation(),
        initial.snapshot.invocation() + 2
    );
    assert!(after_close.snapshot.notices().is_empty());
    assert!(after_close.snapshot.persistent().is_none());
    let last_origin = OpenFxNativeFrameIdentity::from_feedback(&after_close).unwrap();
    assert!(session.overlay_frame_for(last_origin).is_some());
    session.shutdown().unwrap();
    assert!(session.overlay_frame_for(last_origin).is_none());
    let viewer_actions = std::fs::read_to_string(&log).unwrap();
    let mut expected = vec![
        "effect-create",
        "overlay-describe",
        "overlay-create",
        "overlay-draw",
        "overlay-draw",
        "overlay-draw",
        "overlay-draw",
        "focus-gain",
        "key-down",
        "key-repeat",
        "key-up",
        "pen-down",
        "pen-motion",
        "pen-up",
        "focus-loss",
        "focus-gain",
        "focus-loss",
        "overlay-destroy",
        "effect-destroy",
    ];
    if retries_memory {
        expected.insert(2, "overlay-create-memory");
        expected.insert(1, "overlay-describe-memory");
    }
    if std::env::var_os("MONDRIAN_OPENFX_VIEWER_IDLE_MEMORY").is_some() {
        let draw = expected.iter().position(|action| *action == "overlay-draw").unwrap();
        expected.insert(draw + 1, "overlay-memory-admitted");
        let destroy = expected.iter().position(|action| *action == "overlay-destroy").unwrap();
        expected.insert(destroy + 1, "overlay-memory-release");
    }
    assert_eq!(viewer_actions.lines().collect::<Vec<_>>(), expected);

    if retries_memory {
        return;
    }

    // This process sees the same OFX 1.5 suites as the Viewer and can render
    // the same pixels. Without a Viewer owner it cannot dispatch Interact.
    let mut passive = OpenFxFilterSession::prepare_selected_for_render(
        crate::openfx_host::OpenFxSessionRequest {
            helper: &helper,
            inspection: &inspection,
            plugin,
            width: size,
            height: size,
            input_format: format,
            project_geometry: EffectProjectGeometry::new(size, size, SampleAspectRatio::SQUARE)
                .unwrap(),
            context,
            input_layout: OpenFxInputLayout::for_context(context).unwrap(),
        },
        crate::openfx_host::OpenFxExecutionProfile::standard(
            OpenFxRenderMode::Independent,
            OpenFxFrameTransport::CompleteImage,
            OpenFxRenderBackend::Cpu,
            OpenFxOverlayMode::AdvertiseV2,
        ),
        None,
        &mut || Ok(()),
    )
    .unwrap();
    let (output, origin) = passive
        .produce_image(
            &timing,
            &BTreeMap::new(),
            None,
            ImageSampling::UNIT_SQUARE,
            &mut || Ok(()),
        )
        .unwrap()
        .into_image()
        .unwrap();
    assert_eq!(origin, [0, 0]);
    assert!(output.pixels().iter().all(|pixel| *pixel == [0.125, 0.25, 0.5, 1.0]));
    assert!(passive.overlay_frame().is_none());
    assert!(passive.close_overlay().is_err());
    passive.shutdown().unwrap();
    let actions = std::fs::read_to_string(&log).unwrap();
    assert_eq!(
        actions
            .strip_prefix(viewer_actions.as_str())
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["effect-create", "effect-destroy"],
    );

    verify_registered_generator_draw(&helper, &inspection, plugin, size, &log, geometry(2.0));
}

/// Exercise ordinary definition construction and its compiled graph. Both
/// banks run the same provider and descriptors. Only the bank owned by the
/// Viewer dispatcher may resolve a rendered native frame to Draw.
fn verify_registered_generator_draw(
    helper: &std::path::Path,
    inspection: &crate::openfx_adapter::OpenFxBinaryInspection,
    plugin: &crate::openfx_adapter::OpenFxPluginDescriptor,
    size: u32,
    log: &std::path::Path,
    draw_geometry: OverlayGeometry,
) {
    use mondrian_core::types::{BlendMode, Color};
    use mondrian_core::{ColorEngine, Rational, TimelineTime, TimelineTimeRange};
    use mondrian_effects::{
        EffectExecutionSessionConfig, EffectFrameContext, EffectProcessorControl,
        EffectProcessorRetention, LutPreparationCache, PreparedEffectProgram,
    };
    use mondrian_renderer::{
        timeline_composite::{
            composite_timeline_elements_color_frame_observed, TimelineCompositeLayerFeedback,
        },
        TimelineCompositeElement, TimelineCompositeOptions, TimelineCompositeScratch,
        TimelineEffectColorRuntime, TimelineSolidColorLayer,
    };

    let kind = crate::openfx_effect::register_selected_openfx_generator(
        helper,
        inspection,
        &plugin.identifier,
    )
    .unwrap();
    assert_eq!(
        mondrian_effects::effect_definition(&kind).unwrap().display_name(),
        "Viewer Overlay V2 (Generator)"
    );
    let geometry = EffectProjectGeometry::new(size, size, SampleAspectRatio::SQUARE).unwrap();
    let mut effect =
        mondrian_effects::instantiate_effect_node_with_project_geometry(kind, geometry).unwrap();
    effect.instantiate_for_clip("Viewer Overlay".to_owned());
    let occurrence = effect.id.into();
    let context = EffectFrameContext::new(
        Rational::FPS_24,
        geometry,
        TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::new(1, 1).unwrap()).unwrap(),
    )
    .unwrap();
    let engine = ColorEngine::mondrian_standard();
    let space = engine.pinned_working_space().expect("packaged working space");
    let build_layer = |effect: &mondrian_effects::EffectNode| {
        let program = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
            std::slice::from_ref(effect),
            &[],
            &[],
            &[],
            space,
            context,
            &LutPreparationCache::uncached(),
        )
        .unwrap();
        TimelineCompositeElement::SolidColor(TimelineSolidColorLayer {
            color: Color::BLACK,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            transform: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            effect_graph: program.evaluate(TimelineTime::new(29, 96).unwrap()).unwrap(),
            frame_seed: 7,
            processor_input_plan: None,
        })
    };
    let layer = build_layer(&effect);
    let runtime = TimelineEffectColorRuntime::new(&engine, space, ImageSampling::UNIT_SQUARE);

    for viewer in [false, true] {
        let mut scratch = TimelineCompositeScratch::default();
        let budget = 64 * 1024 * 1024;
        scratch.reconfigure_effect_execution(EffectExecutionSessionConfig {
            max_processor_instances: 1,
            max_processor_bytes: budget,
            ..EffectExecutionSessionConfig::uncached(budget)
        });
        scratch.bind_effect_execution_generation(1);
        let mut control = EffectProcessorControl::uncancelled();
        if viewer {
            control.bind_native_viewer_owner();
        }
        let mut placed_occurrence = None;
        let mut place = |layer: TimelineCompositeLayerFeedback<'_>| {
            assert!(placed_occurrence.is_none(), "one composited source layer");
            assert_eq!(
                [layer.sampled_extent.width(), layer.sampled_extent.height()],
                [size; 2]
            );
            assert_eq!(layer.sampled_to_canvas, [1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
            let [receipt] = layer.receipts else {
                panic!("expected one completed frame")
            };
            assert_eq!(
                receipt.frame_output,
                mondrian_effects::EffectProcessorFrameOutput::Raster
            );
            placed_occurrence = Some(receipt.occurrence_id());
        };
        let picture = composite_timeline_elements_color_frame_observed(
            size,
            size,
            std::slice::from_ref(&layer),
            TimelineCompositeOptions::default(),
            runtime,
            &mut scratch,
            &mut control,
            None,
            Some(&mut place),
        )
        .unwrap()
        .frame;
        assert_eq!(placed_occurrence, Some(occurrence));
        assert_eq!(picture.rgba_f32().data.len(), (size * size) as usize);
        assert!(picture.rgba_f32().data.iter().all(|pixel| *pixel == [0.125, 0.25, 0.5, 1.0]));
        let feedback = control.take_feedback().unwrap();
        let receipts: Vec<_> = feedback
            .iter()
            .filter(|receipt| receipt.occurrence_id() == occurrence)
            .collect();
        let [receipt] = receipts.as_slice() else {
            panic!("one active generator receipt")
        };
        assert_eq!(receipt.retention, EffectProcessorRetention::Retained);
        assert_eq!(
            receipt.frame_output,
            mondrian_effects::EffectProcessorFrameOutput::Raster
        );
        let origin = OpenFxNativeFrameIdentity::from_feedback(&receipt.feedback).unwrap();
        use crate::app::preview_viewer_overlay::{PresentedOpenFxFrame, ViewerOverlayWorker};
        let projection =
            OpenFxViewerLayerProjection::new([size; 2], [1.0, 0.0, 0.0, 0.0, 1.0, 0.0], [size; 2])
                .unwrap();
        let presented = |origin| {
            PresentedOpenFxFrame::for_test(ViewerOverlayWorker::VisualExecution, origin, projection)
        };
        let suite_bytes = |scratch: &mut TimelineCompositeScratch| {
            crate::openfx_effect::invoke_retained_openfx_native_owner(
                scratch,
                occurrence,
                origin,
                0,
                |session, _| Ok(Some(session.retained_suite_memory_bytes())),
            )
            .unwrap()
            .expect("the composited native owner")
        };
        let before_draw = (viewer
            && std::env::var_os("MONDRIAN_OPENFX_VIEWER_IDLE_MEMORY").is_some())
        .then(|| suite_bytes(&mut scratch));
        let result = crate::openfx_effect::draw_retained_openfx_overlay(
            &mut scratch,
            occurrence,
            presented(origin),
            |frame| {
                Some((
                    draw_geometry.clone(),
                    None,
                    Instant::now() + Duration::from_secs(2),
                    frame.sampling(),
                ))
            },
        )
        .unwrap();
        if viewer {
            let (completion, sampling) = result.expect("Viewer owns last displayed native frame");
            assert!(matches!(completion.result, OverlayResult::Drawn { .. }));
            assert_eq!(sampling, ImageSampling::UNIT_SQUARE);
            if let Some(before) = before_draw {
                assert!(
                    suite_bytes(&mut scratch) > before,
                    "Draw retained its admitted image memory"
                );
            }

            use crate::app::preview_viewer_overlay::{ViewerOverlayBinding, ViewerOverlaySlot};
            let rect = Rect::new(0.0, 0.0, size as f32, size as f32);
            let binding = ViewerOverlayBinding {
                occurrence,
                frame: presented(origin),
                texture_key: "previous-picture".into(),
                presentation: ViewerPresentationGeometry {
                    canvas_rect: rect,
                    visible_rect: rect,
                    presentation: ViewerExternalTexturePresentation::full_frame(size, size)
                        .unwrap(),
                },
                pixels_per_point: 1.0,
                palette: draw_geometry.palette,
            };
            let slot = ViewerOverlaySlot::default();
            let focus = slot.submit_input(1, binding.clone(), OverlayInput::GainFocus).unwrap();
            assert!(slot.dispatch_next(&mut scratch));
            assert_eq!(
                focus.try_recv().unwrap().unwrap().result,
                OverlayResult::Input {
                    status: 14,
                    redraw: false,
                    edits: Vec::new(),
                    edit_label: None,
                    key_edit_group: None
                }
            );

            use crate::openfx_host::OverlayPenPhase;
            use std::num::NonZeroU64;

            let token = NonZeroU64::new(1).unwrap();
            let last_input_sequence = std::cell::Cell::new(None);
            let native_pen =
                |scratch: &mut TimelineCompositeScratch, origin, phase, gesture, pressure| {
                    crate::openfx_effect::invoke_retained_openfx_overlay(
                        scratch,
                        occurrence,
                        presented(origin),
                        0,
                        |session, frame, _| {
                            session
                                .input_overlay(
                                    frame,
                                    draw_geometry.clone(),
                                    OverlayInput::LivePen {
                                        phase,
                                        geometry: OverlayPen {
                                            canonical: [1.25, -2.5],
                                            viewport: [1, 3],
                                            pressure,
                                        },
                                        gesture,
                                    },
                                )
                                .map(Some)
                        },
                    )
                    .unwrap()
                    .map(|completion| {
                        last_input_sequence
                            .set(completion.feedback.map(|feedback| feedback.action_sequence));
                        completion.result
                    })
                };
            let Some(OverlayResult::Input {
                status: 0,
                redraw: true,
                edits,
                edit_label,
                key_edit_group: None,
            }) = native_pen(&mut scratch, origin, OverlayPenPhase::Down, token, 0.75)
            else {
                panic!("claimed Down must return its native edits");
            };
            let proposal_sequence =
                last_input_sequence.get().expect("proposal idle action sequence");
            use crate::openfx_host::OpenFxParameterValue;
            assert_eq!(edits.len(), 10);
            assert!(edits.iter().any(|edit| {
                edit.name == "Variant"
                    && edit.value() == Some(&OpenFxParameterValue::StrChoice("variant.β".into()))
            }));
            assert!(edits.iter().any(|edit| edit.name == "Radius"
                && edit.value() == Some(&OpenFxParameterValue::Integer(-7))));
            assert!(edits.iter().any(|edit| edit.name == "Shape"
                && edit.value() == Some(&OpenFxParameterValue::Choice(1))));
            assert_eq!(edit_label.as_deref(), Some("Move Viewer Position"));
            let mut edited = effect.clone();
            let writes =
                crate::openfx_effect::lower_overlay_parameter_edits(&edited, edits).unwrap();
            for write in writes {
                let mutation = edited
                    .properties
                    .prepare_parameter_write(&write, TimelineTime::ZERO)
                    .unwrap()
                    .expect("changed draft parameter");
                edited.properties.apply_mutation(mutation).unwrap();
            }
            let edited_layer = build_layer(&edited);

            let draw = |scratch: &mut TimelineCompositeScratch, origin| {
                crate::openfx_effect::draw_retained_openfx_overlay(
                    scratch,
                    occurrence,
                    presented(origin),
                    |_| {
                        Some((
                            draw_geometry.clone(),
                            None,
                            Instant::now() + Duration::from_secs(2),
                            (),
                        ))
                    },
                )
                .unwrap()
            };
            let draft_text = |result| {
                let OverlayResult::Drawn { commands, .. } = result else {
                    panic!("expected a Draw from the native Generator");
                };
                commands.iter().any(|command| command.text.as_deref() == Some("draft"))
            };
            assert!(draft_text(draw(&mut scratch, origin).unwrap().0.result));

            // Recompile the same occurrence with a changed parameter and
            // render at the same author time. Its old draft and action
            // authority expire even if the processor stays resident.
            assert_eq!(
                crate::openfx_effect::invoke_retained_openfx_overlay_owner(
                    &mut scratch,
                    occurrence,
                    origin,
                    0,
                    |session, _| Ok(Some(session.confirm_viewer_edit(origin, proposal_sequence))),
                )
                .unwrap(),
                Some(true),
            );
            scratch.bind_effect_execution_generation(2);
            let mut next = EffectProcessorControl::uncancelled();
            next.bind_native_viewer_owner();
            let edited_picture = composite_timeline_elements_color_frame_observed(
                size,
                size,
                std::slice::from_ref(&edited_layer),
                TimelineCompositeOptions::default(),
                runtime,
                &mut scratch,
                &mut next,
                None,
                None,
            )
            .unwrap()
            .frame;
            assert!(edited_picture
                .rgba_f32()
                .data
                .iter()
                .all(|pixel| *pixel == [0.25, 0.375, 0.75, 1.0]));
            let feedback = next.take_feedback().unwrap();
            let receipt = feedback
                .iter()
                .find(|receipt| receipt.occurrence_id() == occurrence)
                .expect("edited native Generator receipt");
            assert_eq!(receipt.retention, EffectProcessorRetention::Retained);
            let refreshed = OpenFxNativeFrameIdentity::from_feedback(&receipt.feedback).unwrap();
            assert_eq!(refreshed.owner, origin.owner);
            assert_eq!(refreshed.process_id, origin.process_id);
            assert_eq!(refreshed.native_owner, origin.native_owner);
            assert_ne!(refreshed.invocation, origin.invocation);
            assert!(draw(&mut scratch, origin).is_none());
            assert!(!draft_text(draw(&mut scratch, refreshed).unwrap().0.result));
            let wrong_token = NonZeroU64::new(2).unwrap();
            assert!(
                native_pen(&mut scratch, origin, OverlayPenPhase::Motion, token, 0.5).is_none()
            );
            assert_eq!(
                native_pen(
                    &mut scratch,
                    refreshed,
                    OverlayPenPhase::Motion,
                    wrong_token,
                    0.5
                ),
                Some(OverlayResult::Input {
                    status: 5,
                    redraw: false,
                    edits: Vec::new(),
                    edit_label: None,
                    key_edit_group: None
                }),
            );
            let Some(OverlayResult::Input { status: 14, redraw: true, edits, .. }) =
                native_pen(&mut scratch, refreshed, OverlayPenPhase::Motion, token, 0.5)
            else {
                panic!("the captured token must continue on the new frame");
            };
            assert!(edits.iter().any(|edit| edit.name == "Position"
                && edit.value()
                    == Some(&crate::openfx_host::OpenFxParameterValue::Double2([
                        14.5, -3.25
                    ]))));
            let Some(OverlayResult::Input { status: 0, edits, .. }) =
                native_pen(&mut scratch, refreshed, OverlayPenPhase::Up, token, 0.0)
            else {
                panic!("the captured token must finish on the new frame");
            };
            assert_eq!(edits.len(), 11);
            assert_eq!(
                native_pen(&mut scratch, refreshed, OverlayPenPhase::Up, token, 0.0),
                Some(OverlayResult::Input {
                    status: 5,
                    redraw: false,
                    edits: Vec::new(),
                    edit_label: None,
                    key_edit_group: None
                }),
            );
            let incomplete = NonZeroU64::new(3).unwrap();
            assert!(matches!(
                native_pen(
                    &mut scratch,
                    refreshed,
                    OverlayPenPhase::Down,
                    incomplete,
                    0.75
                ),
                Some(OverlayResult::Input { status: 0, .. }),
            ));
            assert_eq!(
                native_pen(
                    &mut scratch,
                    refreshed,
                    OverlayPenPhase::Up,
                    incomplete,
                    0.125
                ),
                Some(OverlayResult::Input {
                    status: 11,
                    redraw: true,
                    edits: Vec::new(),
                    edit_label: None,
                    key_edit_group: None,
                }),
            );
            let input = slot.submit_input(2, binding.clone(), OverlayInput::GainFocus).unwrap();
            assert!(slot.dispatch_next(&mut scratch));
            assert_eq!(
                input.try_recv().unwrap().unwrap().result,
                OverlayResult::Stale
            );

            let mut wrong = binding.clone();
            let mut wrong_origin = wrong.frame.origin();
            wrong_origin.native_owner += 1;
            wrong.frame = presented(wrong_origin);
            let refused = slot.submit_input(2, wrong, OverlayInput::LoseFocus).unwrap();
            assert!(slot.dispatch_next(&mut scratch));
            assert_eq!(
                refused.try_recv().unwrap().unwrap().result,
                OverlayResult::Stale
            );

            let release = slot.submit_input(1, binding, OverlayInput::LoseFocus).unwrap();
            slot.prune_before(2);
            assert!(slot.dispatch_next(&mut scratch));
            let completion = release.try_recv().unwrap().unwrap();
            assert_eq!(completion.result, OverlayResult::Closed { status: 0 });
            let feedback = completion.feedback.unwrap();
            assert_eq!(
                feedback.feedback.snapshot.notices()[0].id(),
                "overlay.close"
            );
            assert_eq!(
                feedback.feedback.snapshot.invocation(),
                origin.invocation + 1
            );
        } else {
            assert!(result.is_none());
        }
    }
    let TimelineCompositeElement::SolidColor(layer) = layer else {
        unreachable!()
    };
    crate::app::preview_cpu_fallback_task::assert_native_generator_working_overlay(
        layer, occurrence, size, engine,
    );
    let end = std::fs::read_to_string(log).unwrap();
    assert_eq!(
        end.lines().filter(|line| *line == "overlay-draw").count(),
        8
    );
    if std::env::var_os("MONDRIAN_OPENFX_VIEWER_IDLE_MEMORY").is_some() {
        let admitted = end.lines().filter(|line| *line == "overlay-memory-admitted").count();
        let released = end.lines().filter(|line| *line == "overlay-memory-release").count();
        assert!(admitted != 0);
        assert_eq!(released, admitted);
    }
    assert!(!end.lines().any(|line| line == "radius-user-edited-minus7"));
}

fn meters_parameter_fixture() -> bool {
    std::env::var_os("MONDRIAN_OPENFX_TEST_PARAMETER_IDLE_MEMORY").is_some()
}

fn produce_parameter_fixture(
    session: &mut OpenFxFilterSession,
    timing: &OpenFxRenderTiming,
    parameters: &BTreeMap<String, OpenFxParameterBinding>,
) -> Result<OpenFxProducedImage, OpenFxHostError> {
    if !meters_parameter_fixture() {
        return session.produce_image(
            timing,
            parameters,
            None,
            ImageSampling::UNIT_SQUARE,
            &mut || Ok(()),
        );
    }
    struct Owner;
    impl source_input::RenderOwner for Owner {
        fn observe(
            &mut self,
            _: OpenFxRenderObservation<'_>,
        ) -> Result<mondrian_effects::EffectProcessorQuestionState, OpenFxHostError> {
            Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
        }
        fn acquire_memory(&mut self, _: usize) -> Result<bool, OpenFxHostError> {
            Ok(true)
        }
        fn meters_suite_memory(&self) -> bool {
            true
        }
        fn acquire_suite_growth(&mut self, _: usize, _: usize) -> Result<bool, OpenFxHostError> {
            Ok(true)
        }
    }
    let ranges = session.input_layout.ports().map(|_| &[][..]);
    session.produce_image_with_owner(
        timing,
        parameters,
        None,
        ImageSampling::UNIT_SQUARE,
        ranges,
        None,
        mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
        None,
        &mut Owner,
    )
}

#[test]
#[ignore = "requires ViewerOverlayProbe with MONDRIAN_PARAMETRIC_BACKGROUND_PROBE and matching Product"]
fn native_parametric_background_uses_the_exact_published_effect_frame() {
    let path = |key| PathBuf::from(std::env::var_os(key).expect(key));
    let helper = path("MONDRIAN_OPENFX_PRODUCT_BINARY");
    let binary = path("MONDRIAN_OPENFX_VIEWER_OVERLAY_BINARY");
    let log = path("MONDRIAN_OPENFX_VIEWER_OVERLAY_LOG");
    assert!(std::env::var_os("MONDRIAN_OPENFX_VIEWER_PARAMETRIC").is_some());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let plugin = inspection.unique_plugin("org.mondrian.fixture.viewer-overlay").unwrap();
    let context = OpenFxContext::Generator;
    let size = 16;
    let mut session = OpenFxFilterSession::prepare_selected_for_render(
        crate::openfx_host::OpenFxSessionRequest {
            helper: &helper,
            inspection: &inspection,
            plugin,
            width: size,
            height: size,
            input_format: EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                ColorFrameAlpha::StraightFloat,
            ),
            project_geometry: EffectProjectGeometry::new(size, size, SampleAspectRatio::SQUARE)
                .unwrap(),
            context,
            input_layout: OpenFxInputLayout::for_context(context).unwrap(),
        },
        crate::openfx_host::OpenFxExecutionProfile::standard(
            OpenFxRenderMode::Independent,
            OpenFxFrameTransport::CompleteImage,
            OpenFxRenderBackend::Cpu,
            OpenFxOverlayMode::DrawV2,
        ),
        None,
        &mut || Ok(()),
    )
    .unwrap();
    let view = OpenFxParametricBackgroundView {
        bounds: [-2.0, -1.0, 6.0, 7.0],
        width: 8,
        height: 6,
    };
    let produce = |session: &mut OpenFxFilterSession, frame, parameters: &BTreeMap<_, _>| {
        let timing = OpenFxRenderTiming {
            frame,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 24.0,
        };
        produce_parameter_fixture(session, &timing, parameters)
            .unwrap()
            .into_image()
            .unwrap();
        session.overlay_frame().unwrap()
    };
    let render = |session: &mut OpenFxFilterSession, frame, name, budget| {
        session
            .draw_parametric_background(frame, name, view, Instant::now() + DEADLINE, budget)
            .unwrap()
    };
    let check = |raster, red| {
        let OpenFxParametricRaster::Drawn { rgba, redraw: false } = raster else {
            panic!("expected a completed native background, got {raster:?}");
        };
        assert_eq!(rgba.len(), view.byte_len().unwrap());
        for (index, pixel) in rgba.chunks_exact(4).enumerate() {
            let (x, y) = (index % view.width as usize, index / view.width as usize);
            let expected = if x < 4 && y < 3 {
                [red, 0, 192, 255]
            } else {
                [0; 4]
            };
            assert_eq!(pixel, expected);
        }
    };
    const BUDGET: usize = 64 * 1024;
    let first = produce(&mut session, 7.25, &BTreeMap::new());
    assert!(matches!(
        render(&mut session, first, "Transfer", 0),
        OpenFxParametricRaster::Refused { status: 8 }
    ));
    if meters_parameter_fixture() {
        let raster_only = OpenFxFilterSession::parametric_background_working_bytes(view).unwrap();
        let refused = render(&mut session, first, "Transfer", raster_only);
        assert!(
            matches!(refused, OpenFxParametricRaster::Refused { status: 8 }),
            "expected the native suite refusal, got {refused:?}"
        );
    }
    assert!(matches!(
        render(&mut session, first, "Amount", BUDGET),
        OpenFxParametricRaster::Refused { status: 14 }
    ));
    check(render(&mut session, first, "Transfer", BUDGET), 128);
    let endpoints = vec![
        mondrian_core::ParametricPoint { x: 0.0, y: 0.0 },
        mondrian_core::ParametricPoint { x: 1.0, y: 1.0 },
    ];
    let mut edited = endpoints.clone();
    edited[1].y = 0.5;
    let curves = mondrian_core::ParametricCurves::new([0.0, 1.0], vec![edited, endpoints]).unwrap();
    let parameters = BTreeMap::from([(
        "Transfer".into(),
        OpenFxParameterBinding::constant(OpenFxParameterValue::ParametricCurves(curves)),
    )]);
    let second = produce(&mut session, 8.25, &parameters);
    assert!(matches!(
        render(&mut session, first, "Transfer", BUDGET),
        OpenFxParametricRaster::Stale
    ));
    check(render(&mut session, second, "Transfer", BUDGET), 64);
    session.shutdown().unwrap();
    let events = std::fs::read_to_string(log).unwrap();
    let background: Vec<_> =
        events.lines().filter(|event| event.starts_with("background-")).collect();
    assert_eq!(
        background,
        [
            "background-create",
            "background-draw",
            "background-draw",
            "background-destroy"
        ]
    );
    if meters_parameter_fixture() {
        assert_eq!(
            events.lines().filter(|event| *event == "parametric-idle-memory").count(),
            2
        );
        assert_eq!(
            events.lines().filter(|event| *event == "parameter-idle-memory-refused").count(),
            1
        );
    }
    let actions: Vec<_> = events.lines().collect();
    assert!(actions.windows(2).any(|pair| pair == ["background-destroy", "effect-destroy"]));
}

#[test]
#[ignore = "requires the native ViewerOverlayProbe, its private sync mode, and normal Product"]
fn viewer_private_sync_is_committed_or_retires_the_original_instance() {
    use crate::openfx_host::OverlayPenPhase;
    use std::num::NonZeroU64;

    let path = |key| PathBuf::from(std::env::var_os(key).expect(key));
    let helper = path("MONDRIAN_OPENFX_PRODUCT_BINARY");
    let binary = path("MONDRIAN_OPENFX_VIEWER_OVERLAY_BINARY");
    let log = path("MONDRIAN_OPENFX_VIEWER_OVERLAY_LOG");
    let mode = std::env::var("MONDRIAN_OPENFX_VIEWER_PRIVATE_SYNC").unwrap();
    let fail = mode == "fail";
    let unchanged = matches!(mode.as_str(), "equal" | "clean");
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let plugin = inspection.unique_plugin("org.mondrian.fixture.viewer-overlay").unwrap();
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightFloat,
    );
    let context = OpenFxContext::Generator;
    let size = 16;
    let timing = OpenFxRenderTiming {
        frame: 7.25,
        frame_rate: 24.0,
        first_frame: 0.0,
        last_frame: 24.0,
    };
    let geometry = OverlayGeometry {
        pixel_scale: [1.0, 1.0],
        viewport_size: [640.0, 360.0],
        palette: [[0.25, 0.5, 0.75, 1.0]; 7],
    };
    let produce = |session: &mut OpenFxFilterSession,
                   parameters: &BTreeMap<String, OpenFxParameterBinding>,
                   expected: [f32; 4]| {
        let (image, _) = session
            .produce_image(
                &timing,
                parameters,
                None,
                ImageSampling::UNIT_SQUARE,
                &mut || Ok(()),
            )
            .unwrap()
            .into_image()
            .unwrap();
        assert!(image.pixels().iter().all(|&pixel| pixel == expected));
        OpenFxNativeFrameIdentity::from_feedback(session.feedback.as_ref().unwrap()).unwrap()
    };
    let prepare = || {
        OpenFxFilterSession::prepare_selected_for_render(
            crate::openfx_host::OpenFxSessionRequest {
                helper: &helper,
                inspection: &inspection,
                plugin,
                width: size,
                height: size,
                input_format: format,
                project_geometry: EffectProjectGeometry::new(size, size, SampleAspectRatio::SQUARE)
                    .unwrap(),
                context,
                input_layout: OpenFxInputLayout::for_context(context).unwrap(),
            },
            crate::openfx_host::OpenFxExecutionProfile::standard(
                OpenFxRenderMode::Independent,
                OpenFxFrameTransport::CompleteImage,
                OpenFxRenderBackend::Cpu,
                OpenFxOverlayMode::DrawV2,
            ),
            None,
            &mut || Ok(()),
        )
        .unwrap()
    };
    let confirmations: &[bool] = match mode.as_str() {
        "fail" => &[false],
        "equal" | "clean" => &[true],
        "pass" | "dirty" => &[true, false],
        _ => panic!("unsupported private sync fixture mode"),
    };
    for &confirm in confirmations {
        let mut session = prepare();
        let original = produce(&mut session, &BTreeMap::new(), [0.125, 0.25, 0.5, 1.0]);
        let frame = session.overlay_frame().unwrap();
        assert!(matches!(
            session.draw_overlay(frame, geometry.clone()).unwrap().result,
            OverlayResult::Drawn { .. }
        ));
        assert!(matches!(
            session
                .input_overlay(frame, geometry.clone(), OverlayInput::GainFocus)
                .unwrap()
                .result,
            OverlayResult::Input { status: 14, .. }
        ));
        let action = |phase, pressure, gesture| OverlayInput::LivePen {
            phase,
            geometry: OverlayPen {
                canonical: [1.25, -2.5],
                viewport: [1, 3],
                pressure,
            },
            gesture: NonZeroU64::new(gesture).unwrap(),
        };
        let down = session
            .input_overlay(
                frame,
                geometry.clone(),
                action(OverlayPenPhase::Down, 0.75, 1),
            )
            .unwrap();
        assert!(
            matches!(down.result, OverlayResult::Input { status: 0, ref edits, .. }
            if !edits.is_empty() && !has_private_viewer_edits(edits))
        );
        let wrong = session
            .input_overlay(frame, geometry.clone(), action(OverlayPenPhase::Up, 0.0, 2))
            .unwrap();
        assert!(
            matches!(wrong.result, OverlayResult::Input { status: 5, ref edits, .. } if edits.is_empty())
        );
        let up = session
            .input_overlay(frame, geometry.clone(), action(OverlayPenPhase::Up, 0.0, 1))
            .unwrap();
        let OverlayResult::Input { status, edits, edit_label, .. } = up.result else {
            panic!("the original instance must answer release");
        };
        if fail {
            assert_eq!(status, super::super::overlay::PRIVATE_SYNC_FAILED);
            assert!(edits.is_empty() && edit_label.is_none());
        } else {
            assert_eq!(status, 0);
            assert_eq!(edit_label.as_deref(), Some("Move Viewer Position"));
            if unchanged {
                assert!(!has_private_viewer_edits(&edits));
                assert!(matches!(
                    session.draw_overlay(frame, geometry.clone()).unwrap().result,
                    OverlayResult::Drawn { .. }
                ));
            } else {
                assert!(edits.iter().any(|edit| edit.name == "Private State"
                    && edit.value()
                        == Some(&OpenFxParameterValue::Custom("opaque-β\nline 2".into()))));
            }
        }
        if !fail && !unchanged {
            assert!(matches!(
                session.draw_overlay(frame, geometry.clone()).unwrap().result,
                OverlayResult::Stale
            ));
            assert!(matches!(
                session
                    .input_overlay(
                        frame,
                        geometry.clone(),
                        action(OverlayPenPhase::Down, 0.75, 3)
                    )
                    .unwrap()
                    .result,
                OverlayResult::Stale
            ));
        }
        if confirm {
            assert!(session.confirm_viewer_edit(original, up.feedback.unwrap().action_sequence));
        }
        let parameters = if confirm {
            edits
                .into_iter()
                .map(|edit| {
                    (
                        edit.name.clone(),
                        OpenFxParameterBinding::constant(edit.value().unwrap().clone()),
                    )
                })
                .collect()
        } else {
            BTreeMap::new()
        };
        if confirm {
            let blue = if unchanged { 0.5 } else { 0.875 };
            let next = produce(&mut session, &parameters, [0.25, 0.625, blue, 1.0]);
            assert_eq!(next.process_id, original.process_id);
            assert_eq!(next.native_owner, original.native_owner);
            assert!(session.overlay_frame_for(original).is_none());
            session.shutdown().unwrap();
        } else {
            assert!(
                session
                    .produce_image(
                        &timing,
                        &parameters,
                        None,
                        ImageSampling::UNIT_SQUARE,
                        &mut || Ok(()),
                    )
                    .is_err(),
                "the original owner may not render after rejected private state"
            );
            assert!(session.overlay_frame_for(original).is_none());
            session.shutdown().unwrap();
            let mut fresh = prepare();
            let replacement = produce(&mut fresh, &parameters, [0.125, 0.25, 0.5, 1.0]);
            assert_ne!(replacement.owner, original.owner);
            fresh.shutdown().unwrap();
        }
    }
    let trace = std::fs::read_to_string(log).unwrap();
    assert_eq!(
        trace.lines().filter(|entry| *entry == "private-sync").count(),
        if mode == "clean" {
            0
        } else {
            confirmations.len()
        }
    );
}

#[test]
#[ignore = "requires the native ViewerOverlayProbe command fixture and normal Product"]
fn explicit_private_sync_uses_the_published_owner_without_overlay() {
    let path = |key| PathBuf::from(std::env::var_os(key).expect(key));
    let helper = path("MONDRIAN_OPENFX_PRODUCT_BINARY");
    let binary = path("MONDRIAN_OPENFX_VIEWER_OVERLAY_BINARY");
    let log = path("MONDRIAN_OPENFX_VIEWER_OVERLAY_LOG");
    let mode = std::env::var("MONDRIAN_OPENFX_VIEWER_PRIVATE_SYNC").unwrap();
    let fail = matches!(mode.as_str(), "command-fail" | "command-numeric-invalid");
    let numeric = mode == "command-numeric";
    assert!(fail || numeric || mode == "command");

    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let plugin = inspection.unique_plugin("org.mondrian.fixture.viewer-overlay").unwrap();
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightFloat,
    );
    let size = 16;
    let prepare = || {
        let context = OpenFxContext::Generator;
        OpenFxFilterSession::prepare_selected_for_render(
            crate::openfx_host::OpenFxSessionRequest {
                helper: &helper,
                inspection: &inspection,
                plugin,
                width: size,
                height: size,
                input_format: format,
                project_geometry: EffectProjectGeometry::new(size, size, SampleAspectRatio::SQUARE)
                    .unwrap(),
                context,
                input_layout: OpenFxInputLayout::for_context(context).unwrap(),
            },
            crate::openfx_host::OpenFxExecutionProfile::standard(
                OpenFxRenderMode::Independent,
                OpenFxFrameTransport::CompleteImage,
                OpenFxRenderBackend::Cpu,
                OpenFxOverlayMode::Disabled,
            ),
            None,
            &mut || Ok(()),
        )
        .unwrap()
    };
    let timing = OpenFxRenderTiming {
        frame: 7.25,
        frame_rate: 24.0,
        first_frame: 0.0,
        last_frame: 24.0,
    };
    let sample = |session: &mut OpenFxFilterSession,
                  values: &BTreeMap<String, OpenFxParameterBinding>,
                  blue: f32| {
        let (image, _) = produce_parameter_fixture(session, &timing, values)
            .unwrap()
            .into_image()
            .unwrap();
        let green = match values.get("Amount").map(|binding| &binding.value) {
            Some(OpenFxParameterValue::Double(value)) => *value as f32,
            None => 0.25,
            _ => panic!("fixture Amount must be Double"),
        };
        assert!(image.pixels().iter().all(|&pixel| pixel == [0.125, green, blue, 1.0]));
        OpenFxNativeFrameIdentity::from_feedback(session.feedback.as_ref().unwrap()).unwrap()
    };
    let canonical = BTreeMap::new();
    let deadline = || Instant::now() + Duration::from_secs(3);
    let budget = if meters_parameter_fixture() {
        64 * 1024
    } else {
        0
    };
    let cases: &[(bool, bool)] = if fail {
        &[(false, false)]
    } else {
        &[(true, false), (false, false), (false, true)]
    };
    for &(confirm, close_before_render) in cases {
        let mut session = prepare();
        let old = sample(&mut session, &canonical, 0.5);
        let live = sample(&mut session, &canonical, 0.5);
        assert!(live.same_instance(old));
        assert!(session.overlay_frame().is_none());
        assert!(session.capture_private_state(old, deadline(), 0).is_err());
        let future = session.capture_private_state(live, deadline(), budget);
        let mut unconfirmed_parameters = BTreeMap::new();
        if fail {
            assert!(future.is_err());
        } else {
            let proposal = future.unwrap().expect("dirty owner must offer state");
            if numeric {
                let offered: BTreeMap<_, _> = proposal
                    .edits
                    .iter()
                    .map(|edit| (edit.name.as_str(), edit.value().unwrap().clone()))
                    .collect();
                assert_eq!(
                    offered,
                    BTreeMap::from([
                        ("Amount", OpenFxParameterValue::Double(0.6250000000000001)),
                        ("Offset", OpenFxParameterValue::Integer3([-3, 4, 5])),
                        ("Radius", OpenFxParameterValue::Integer(-6)),
                        ("Shape", OpenFxParameterValue::Choice(1)),
                        (
                            "Variant",
                            OpenFxParameterValue::StrChoice("variant.final".into())
                        ),
                    ])
                );
            } else {
                assert!(matches!(proposal.edits.as_slice(), [edit]
                    if edit.name == "Private State"
                        && edit.value() == Some(&OpenFxParameterValue::Custom("opaque-β\nline 2".into()))));
            }
            assert!(session.capture_private_state(live, deadline(), budget).is_err());
            if close_before_render {
                assert!(session.confirm_private_state(&proposal));
                session.close_gui(Some(budget)).unwrap();
                assert!(!session.confirm_private_state(&proposal));
                unconfirmed_parameters.extend(proposal.edits.iter().map(|edit| {
                    (
                        edit.name.clone(),
                        OpenFxParameterBinding::constant(edit.value().unwrap().clone()),
                    )
                }));
            }
            if confirm {
                assert!(session.confirm_private_state(&proposal));
                let values = proposal
                    .edits
                    .into_iter()
                    .map(|edit| {
                        (
                            edit.name.clone(),
                            OpenFxParameterBinding::constant(edit.value().unwrap().clone()),
                        )
                    })
                    .collect();
                let published = sample(&mut session, &values, if numeric { 0.5 } else { 0.875 });
                assert!(published.same_instance(live));
                assert!(session
                    .capture_private_state(published, deadline(), budget)
                    .unwrap()
                    .is_none());
                session.shutdown().unwrap();
                continue;
            }
        }
        assert!(produce_parameter_fixture(&mut session, &timing, &unconfirmed_parameters).is_err());
        session.shutdown().unwrap();
        let mut replacement = prepare();
        let fresh = sample(&mut replacement, &canonical, 0.5);
        assert!(!fresh.same_instance(live));
        replacement.shutdown().unwrap();
    }
    let trace = std::fs::read_to_string(log).unwrap();
    assert_eq!(
        trace.lines().filter(|&line| line == "private-sync").count(),
        cases.len()
    );
    if meters_parameter_fixture() && !numeric {
        assert_eq!(
            trace.lines().filter(|&line| line == "private-idle-memory").count(),
            cases.len()
        );
    }
    assert!(!trace.lines().any(|line| line.starts_with("overlay-")));
}
