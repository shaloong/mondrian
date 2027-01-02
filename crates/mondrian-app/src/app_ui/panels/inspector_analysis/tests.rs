use super::*;
use crate::app_ui::test_utils::{event_ctx, DummyFocus, DummyShortcut, DummyTooltip};
use mondrian_effects::EffectNodeExt;
use mondrian_ui_core::types::{KeyCode, Modifiers, MouseButton, Point, Rect};
use mondrian_ui_core::widget::EventRequests;
use mondrian_ui_core::UiEvent;
use std::cell::RefCell;

fn clip(start: i64) -> Clip {
    Clip::new(
        AssetId::new(),
        TimelineTime::new(start, 1).unwrap(),
        TimelineTime::new(5, 1).unwrap(),
    )
    .unwrap()
}

fn inspector(kind: EffectType) -> InspectorAnalysis {
    let mut sequence = Sequence::new("Motion");
    let mut clip = clip(0);
    let id = clip.id;
    clip.add_effect_node(EffectNode::with_defaults(kind));
    sequence.video_tracks[0].add_clip(clip).unwrap();
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    state.select_clip_by_id(id).unwrap();
    let localizer = Localizer::new(AppUiLocale::EnUs).unwrap();
    let model = InspectorPanelModel::from_app_state(&state, &localizer);
    assert_eq!(model.effects.len(), 1);
    let analysis = model.effects[0].analysis.clone().unwrap();
    assert_eq!(analysis.target.clip_id, id);
    assert_eq!(analysis.target.effect_id, model.effects[0].effect_id);
    analysis
}

#[test]
fn inspector_analysis_projects_distinct_start_cancel_and_pending_states() {
    use VisualEffectProductAction as Effect;
    for kind in [
        EffectType::PointTracker,
        EffectType::Stabilizer,
        EffectType::PlanarTracker,
        EffectType::RollingShutterRepair,
        EffectType::SphericalStabilizer,
        EffectType::CameraTracker,
        EffectType::AutoReframe,
    ] {
        let mut model = inspector(kind.clone());
        let target = model.target;
        let (start, cancel) = match kind {
            EffectType::PointTracker => (
                Effect::AnalyzePointTracking(target),
                Effect::CancelPointTracking(target),
            ),
            EffectType::Stabilizer => (
                Effect::AnalyzeStabilization(target),
                Effect::CancelStabilization(target),
            ),
            _ => (Effect::AnalyzeMotion(target), Effect::CancelMotion(target)),
        };
        let command = |model: &InspectorAnalysis, editable| {
            model
                .command(editable)
                .1
                .map(|action| ProductAction::decode_external(&action).unwrap().unwrap())
        };
        assert_eq!(model.status, ClipAnalysisStatus::Required);
        assert_eq!(
            command(&model, true),
            Some(ProductAction::VisualEffect(start))
        );
        assert_eq!(command(&model, false), None);
        model.can_start = false;
        assert_eq!(command(&model, true), None);
        model.status = ClipAnalysisStatus::Analyzing { completed: 42, total: 85 };
        assert_eq!(
            command(&model, false),
            Some(ProductAction::VisualEffect(cancel))
        );
        for locale in [AppUiLocale::ZhCn, AppUiLocale::EnUs] {
            let localizer = Localizer::new(locale).unwrap();
            let progress = model.status_text(&localizer);
            assert!(progress.contains("42") && progress.contains("85"));
            assert!(model.destination_menu(&localizer).is_none());
        }
        model.status = ClipAnalysisStatus::Canceling;
        assert_eq!(command(&model, true), None);
    }
}

#[test]
fn inspector_analysis_bake_dispatches_only_the_explicit_overlapping_destination() {
    let mut seq = Sequence::new("Bake");
    let source = clip(5);
    let first = clip(4);
    let mut second = clip(7);
    second.label = Some("Follower".into());
    let target_clip_id = second.id;
    seq.video_tracks[0].add_clip(source.clone()).unwrap();
    seq.video_tracks[1].add_clip(clip(0)).unwrap();
    seq.video_tracks[1].add_clip(clip(10)).unwrap();
    seq.video_tracks[2].add_clip(first.clone()).unwrap();
    seq.add_video_track();
    seq.video_tracks[3].add_clip(second).unwrap();
    let mut inspected = Vec::new();
    let destinations = destinations(&seq, &source, |id| {
        inspected.push(id);
        true
    });
    assert_eq!(inspected, [first.id, target_clip_id]);
    let target = VisualEffectTargetPayload { clip_id: source.id, effect_id: EffectId::new() };
    let mut model = InspectorAnalysis {
        target,
        status: ClipAnalysisStatus::Saved,
        can_start: true,
        analysis: Analysis::Points { destinations: Some(destinations) },
    };
    let localizer = Localizer::new(AppUiLocale::EnUs).unwrap();
    let mut menu = model.destination_menu(&localizer).unwrap();
    assert!(menu.is_enabled());
    assert_eq!(menu.items().len(), 2);
    assert!(menu.items()[1].label.contains("Follower"));
    assert!(menu.items()[1].label.contains("V4"));
    menu.layout(Rect::new(0., 0., 240., 28.));
    let actions = RefCell::new(Vec::new());
    let dispatch = |action| actions.borrow_mut().push(action);
    let mut focus = DummyFocus;
    let mut shortcut = DummyShortcut;
    let mut tooltip = DummyTooltip;
    let mut requests = EventRequests::default();
    let mut ctx = event_ctx(
        &mut focus,
        &mut shortcut,
        &mut tooltip,
        &mut requests,
        &dispatch,
    );
    menu.event(
        &UiEvent::MouseDown {
            position: Point::new(8., 14.),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        &mut ctx,
    );
    menu.event(
        &UiEvent::KeyDown { key: KeyCode::Down, modifiers: Modifiers::none() },
        &mut ctx,
    );
    assert!(actions.borrow().is_empty());
    menu.event(
        &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
        &mut ctx,
    );
    let actions = actions.into_inner();
    assert_eq!(actions.len(), 1);
    assert_eq!(
        ProductAction::decode_external(&actions[0]).unwrap(),
        Some(ProductAction::VisualEffect(
            VisualEffectProductAction::BakePointTrack(VisualEffectBakeTrackPayload {
                clip_id: target.clip_id,
                effect_id: target.effect_id,
                target_clip_id,
            })
        ))
    );
    model.analysis = Analysis::Points { destinations: Some(Vec::new()) };
    let empty = model.destination_menu(&localizer).unwrap();
    assert!(!empty.is_enabled());
    assert!(empty.items().is_empty());
    model.analysis = Analysis::Motion {
        planar_targets: Some(vec![Destination {
            id: target_clip_id,
            label: "Follower".into(),
        }]),
        baked: false,
    };
    let planar = model.destination_menu(&localizer).unwrap();
    assert_eq!(
        ProductAction::decode_external(planar.items()[0].action().unwrap()).unwrap(),
        Some(ProductAction::VisualEffect(
            VisualEffectProductAction::BakePlanarTrack(VisualEffectBakeTrackPayload {
                clip_id: target.clip_id,
                effect_id: target.effect_id,
                target_clip_id,
            })
        ))
    );
    model.analysis = Analysis::Motion { planar_targets: None, baked: true };
    assert!(model.destination_menu(&localizer).is_none());
}
