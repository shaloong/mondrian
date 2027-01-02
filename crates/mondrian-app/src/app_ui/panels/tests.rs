use super::*;
use crate::app::preview_unavailability::PreviewOutputStage;
use crate::app::product_action::TimelineSelectionEdit;
use crate::app::AppMessage;
use mondrian_core::automation::{
    ParameterInvalidValuePolicy, ParameterNumericContract, PropertyValueType,
};
use mondrian_export::queue::{ExportFailure, ExportFailureReason};
use mondrian_media::VideoColorDiagnosticIssueAggregate;
use mondrian_ui_widgets::CurvePointTarget;

#[cfg(windows)]
#[test]
fn export_display_paths_expand_only_drive_and_share_prefixes_for_reading() {
    for (original, expected) in [
        (r"\\?\D:\项目\剪辑.mp4", r"D:\项目\剪辑.mp4"),
        (r"\\?\UNC\studio\cut\Master.mp4", r"\\studio\cut\Master.mp4"),
        (r"\\?\Volume{abc}\Review.mp4", r"\\?\Volume{abc}\Review.mp4"),
        (r"\\studio\cut\Review.mp4", r"\\studio\cut\Review.mp4"),
        (r"review.mp4", r"review.mp4"),
    ] {
        assert_eq!(export_display_path(Path::new(original)), expected);
    }
}

fn numeric_target(model: &InspectorCurveModel, index: usize) -> CurvePointTarget {
    model.keys[index].keyframe_id.map_or(
        CurvePointTarget::VirtualBoundary(if model.keys[index].point.x == 0.0 {
            mondrian_ui_widgets::CurveBoundary::Start
        } else {
            mondrian_ui_widgets::CurveBoundary::End
        }),
        CurvePointTarget::Keyframe,
    )
}

fn chinese_localizer() -> Localizer {
    Localizer::new(AppUiLocale::ZhCn).expect("bundled Chinese catalog")
}

#[test]
fn parameter_reset_audio_menu_routes_keyboard_without_a_key_selection() {
    use mondrian_timeline::{
        AudioAutomationEdit, AudioAutomationEditRequest, AudioAutomationTarget,
        AudioChannelStripOwner,
    };
    for locale in [AppUiLocale::EnUs, AppUiLocale::ZhCn, AppUiLocale::Pseudo] {
        let localizer = Localizer::new(locale).expect("catalog");
        let mut sequence = mondrian_timeline::Sequence::new("Audio reset menu");
        let track_id = sequence.audio_tracks[0].id;
        let target = AudioAutomationTarget::ChannelFader {
            owner: AudioChannelStripOwner::Track { track_id },
        };
        sequence.video_tracks[0]
            .add_clip(
                mondrian_timeline::Clip::new_basic_title(
                    "Menu",
                    "Arial",
                    TimelineTime::ZERO,
                    TimelineTime::ONE,
                )
                .expect("title"),
            )
            .expect("viewport clip");
        mondrian_timeline::apply_audio_automation_edit(
            &mut sequence,
            &AudioAutomationEditRequest {
                target: target.clone(),
                edit: AudioAutomationEdit::UpsertKeyframe {
                    keyframe: mondrian_core::ExactAutomationKeyframe::linear(
                        TimelineTime::ZERO,
                        -6.0,
                    ),
                },
            },
        )
        .expect("authored curve");
        let original = sequence.clone();
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        let mixer = AudioMixerPanelModel::from_app_state(&state, &localizer);
        let model = mixer
            .channels
            .iter()
            .find(|channel| channel.owner == AudioChannelStripOwner::Track { track_id })
            .and_then(|channel| channel.fader_automation.as_ref())
            .expect("fader projection");
        let mut widget = audio_automation_curve_control(model, &localizer);
        widget.layout(Rect::new(0.0, 0.0, 320.0, 120.0));
        let actions = RefCell::new(Vec::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut router = EventRouter::new(widget.id());
        {
            let mut tree = WidgetTreeView::new(widget.as_mut());
            router.route(
                UiEvent::KeyDown { key: KeyCode::Tab, modifiers: Modifiers::none() },
                &mut tree,
                &dispatch,
            );
            router.route(
                UiEvent::KeyDown { key: KeyCode::F10, modifiers: Modifiers::shift() },
                &mut tree,
                &dispatch,
            );
        }
        assert_eq!(
            widget.accessibility().expect("curve").state.expanded,
            Some(true)
        );
        let nodes = mondrian_ui_core::widget::collect_accessibility_nodes(widget.as_ref());
        let reset = nodes
            .iter()
            .find(|node| {
                node.name.as_deref() == Some(localizer.text("parameter-reset-to-default").as_str())
            })
            .expect("localized reset menu item");
        assert_eq!(
            reset.role,
            mondrian_ui_core::widget::AccessibilityRole::MenuItem
        );
        assert!(reset.parent_id.is_some());
        assert!(reset.focus_order.is_none());
        assert!(
            actions.borrow().is_empty(),
            "inspection must not dispatch an edit"
        );

        {
            let mut tree = WidgetTreeView::new(widget.as_mut());
            for key in [KeyCode::End, KeyCode::Enter] {
                router.route(
                    UiEvent::KeyDown { key, modifiers: Modifiers::none() },
                    &mut tree,
                    &dispatch,
                );
            }
        }
        assert_eq!(actions.borrow().len(), 1);
        let action = actions.borrow_mut().remove(0);
        assert_eq!(
            ProductAction::decode_external(&action).expect("codec"),
            Some(ProductAction::Audio(
                crate::app::product_action::AudioProductAction::EditAutomation(
                    AudioAutomationEditRequest {
                        target: target.clone(),
                        edit: AudioAutomationEdit::ResetToDefault,
                    }
                ),
            ))
        );
        state.dispatch_action(action).expect("reset from keyboard menu");
        let inspection = mondrian_timeline::inspect_audio_automation(
            state.active_sequence().expect("sequence"),
            &target,
        )
        .expect("target");
        assert!(inspection.curve().is_none());
        assert_eq!(inspection.default_value(), 0.0);
        let mixer = AudioMixerPanelModel::from_app_state(&state, &localizer);
        let model = mixer
            .channels
            .iter()
            .find(|channel| channel.owner == AudioChannelStripOwner::Track { track_id })
            .and_then(|channel| channel.fader_automation.as_ref())
            .expect("default projection");
        assert!(crate::app_ui::audio_automation::audio_parameter_reset_action(model).is_none());
        assert!(state.undo_timeline().expect("one Undo"));
        assert!(state
            .active_sequence()
            .expect("restored")
            .author_state_eq_ignoring_revision(&original));
    }
}

#[test]
fn parameter_reset_inspector_routes_localized_keyboard_and_disables_default_or_locked_state() {
    use mondrian_ui_core::tree::WidgetTreeView;
    use mondrian_ui_events::EventRouter;
    fn find_button<'a>(widget: &'a dyn Widget, name: &str) -> Option<&'a dyn Widget> {
        if widget.accessibility().is_some_and(|node| node.name.as_deref() == Some(name)) {
            return Some(widget);
        }
        (0..widget.child_count()).find_map(|index| find_button(widget.child(index)?, name))
    }
    for locale in [AppUiLocale::EnUs, AppUiLocale::ZhCn, AppUiLocale::Pseudo] {
        let localizer = Localizer::new(locale).expect("catalog");
        let mut authored = mondrian_core::automation::AnimatedProperty::from_descriptor(
            mondrian_core::automation::PropertyDescriptor::new(
                "parameter",
                "Parameter",
                PropertyValue::Float(1.0),
            ),
        );
        let selection = SelectedClipRef {
            clip_id: ClipId::new(),
            track_id: TrackId::new(),
            is_video_track: true,
        };
        for changed in [false, true] {
            authored
                .set_static_value(PropertyValue::Float(if changed { 0.5 } else { 1.0 }))
                .expect("static");
            let model =
                inspector_property_model("parameter", &authored, TimelineTime::ZERO, &localizer);
            assert_eq!(model.can_reset, changed);
            for can_edit in [false, true] {
                for target in [
                    InspectorPropertyTarget::Clip {
                        clip_id: selection.clip_id,
                        parameter: authored.address(),
                    },
                    InspectorPropertyTarget::Effect {
                        clip_id: selection.clip_id,
                        effect_id: EffectId::new(),
                        parameter: authored.address(),
                    },
                    InspectorPropertyTarget::Mask {
                        clip_id: selection.clip_id,
                        mask_id: MaskId::new(),
                        parameter: authored.address(),
                    },
                ] {
                    let row = inspector_property_row(
                        &localizer,
                        &model,
                        can_edit,
                        Some(target.clone()),
                        None,
                    );
                    let mut panel = PropertyPanel::new("Inspector")
                        .with_section(PropertySection::new("Parameter").with_row(row));
                    panel.layout(Rect::new(0.0, 0.0, 420.0, 120.0));
                    let reset = find_button(&panel, &localizer.text("parameter-reset-to-default"))
                        .expect("reset button");
                    assert_eq!(
                        reset.accessibility().expect("button").state.disabled,
                        !changed || !can_edit
                    );
                    let id = reset.id();
                    let actions = RefCell::new(Vec::new());
                    let dispatch = |action| actions.borrow_mut().push(action);
                    let mut router = EventRouter::new(panel.id());
                    router.focus_manager_mut().set_focused_widget(Some(id), None);
                    let mut tree = WidgetTreeView::new(&mut panel);
                    router.route(
                        UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
                        &mut tree,
                        &dispatch,
                    );
                    assert!(actions.borrow().is_empty(), "reset fires on release");
                    router.route(
                        UiEvent::KeyUp { key: KeyCode::Enter, modifiers: Modifiers::none() },
                        &mut tree,
                        &dispatch,
                    );
                    let actions = actions.borrow();
                    assert_eq!(actions.len(), usize::from(changed && can_edit));
                    if let Some(action) = actions.first() {
                        let decoded = ProductAction::decode_external(action)
                            .expect("codec")
                            .expect("typed action");
                        let write = match (target, decoded) {
                            (InspectorPropertyTarget::Clip { .. }, ProductAction::Clip(crate::app::product_action::ClipProductAction::WriteParameterValues(payload))) => {
                                assert_eq!(payload.clip_id, selection.clip_id);
                                assert_eq!(payload.writes.len(), 1);
                                payload.writes[0].clone()
                            }
                            (InspectorPropertyTarget::Effect { effect_id, .. }, ProductAction::VisualEffect(crate::app::product_action::VisualEffectProductAction::SetParameterValue(payload))) => {
                                assert_eq!(payload.clip_id, selection.clip_id);
                                assert_eq!(payload.effect_id, effect_id);
                                payload.write
                            }
                            (InspectorPropertyTarget::Mask { mask_id, .. }, ProductAction::VisualMask(crate::app::product_action::VisualMaskProductAction::SetParameterValue(payload))) => {
                                assert_eq!(payload.clip_id, selection.clip_id);
                                assert_eq!(payload.mask_id, mask_id);
                                payload.write
                            }
                            _ => panic!("reset must retain owner identity"),
                        };
                        assert_eq!(
                            write,
                            ParameterValueWrite::ResetToDefault { parameter: authored.address() }
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn mask_shape_and_tracking_status_follow_locale_without_label_based_branching() {
    let chinese = chinese_localizer();
    let english = Localizer::new(AppUiLocale::EnUs).expect("bundled English catalog");
    let mut mask = InspectorMaskModel {
        mask_id: MaskId::new(),
        label: "Mask 1".to_owned(),
        enabled: true,
        participation: MaskParticipation::ClipCoverage,
        locked: false,
        shape_animation_enabled: true,
        shape_kind: InspectorMaskShapeKind::Path,
        tracking_status: None,
        has_tracking_recipe: false,
        properties: Vec::new(),
    };
    assert_eq!(chinese.text(mask.shape_kind.message_id()), "路径");
    assert_eq!(english.text(mask.shape_kind.message_id()), "Path");
    assert_eq!(
        inspector_tracking_status_label(&mask, &english),
        "Not tracked"
    );
    mask.tracking_status = Some(crate::app::visual_tracking::VisualTrackingStatus {
        tracking_id: mondrian_core::types::TrackingId::new(),
        phase: crate::app::visual_tracking::VisualTrackingPhase::Analyzing,
        completed_pairs: 2,
        total_pairs: 5,
        detail: None,
    });
    let visible = |text: String| text.replace(['\u{2068}', '\u{2069}'], "");
    assert_eq!(
        visible(inspector_tracking_status_label(&mask, &chinese)),
        "分析中 2/5"
    );
    assert_eq!(
        visible(inspector_tracking_status_label(&mask, &english)),
        "Analyzing 2/5"
    );
}

#[test]
fn mixer_automation_and_meter_status_follow_locale() {
    let chinese = chinese_localizer();
    let english = Localizer::new(AppUiLocale::EnUs).expect("bundled English catalog");
    let visible = |text: String| text.replace(['\u{2068}', '\u{2069}'], "");
    assert_eq!(
        visible(mixer_automation_label(&chinese, 3)),
        "自动化 · 3 个关键帧"
    );
    assert_eq!(
        visible(mixer_automation_label(&english, 3)),
        "Automated · 3 keyframes"
    );
    assert_eq!(chinese.text("mixer-meter-not-running"), "未执行");
    assert_eq!(english.text("mixer-meter-not-running"), "Not running");
    assert_eq!(
        visible(english.format_text("mixer-route-count", "count", "2")),
        "2 routes"
    );
}

#[test]
fn empty_timeline_projection_does_not_construct_an_app_owner() {
    let before = crate::app::test_app_state_construction_count();
    let model = TimelinePanelModel::empty();
    assert_eq!(crate::app::test_app_state_construction_count(), before);
    assert!(!model.enabled);
    assert!(!model.edit_availability.expect("explicit unavailable edits").toggle_playback);
}

fn tt(frame: i64, time_base: mondrian_core::Rational) -> mondrian_core::TimelineTime {
    let numerator = frame.checked_mul(time_base.num).expect("test time fits i64");
    mondrian_core::TimelineTime::new(numerator, time_base.den).expect("valid test time")
}

fn test_parameter_address(parameter_id: &'static str) -> AnimationParameterAddress {
    AnimationParameterAddress {
        animation_track_id: mondrian_core::types::AnimationTrackId::new(),
        parameter_id: mondrian_core::ParameterId::new_static(parameter_id),
    }
}
use crate::app::product_action::{
    ExportProductAction, ProductAction, SequenceProductAction, TimelineProductAction,
};
use crate::app::ui_actions::{
    AppShellInterpretAssetDialogPayload, AppShellRelinkAssetDialogPayload,
    AssetsDeleteSelectionPayload, AssetsImportFilesPayload, AssetsMoveSelectionPayload,
    AssetsOpenFolderPayload, AssetsRenameAssetPayload, AssetsSetProxyModePayload,
    ImportMediaDialogPayload, APP_SHELL_ASSET_BROWSER_OPEN_FOLDER, APP_SHELL_IMPORT_MEDIA_DIALOG,
    APP_SHELL_INTERPRET_ASSET_DIALOG, APP_SHELL_NAMESPACE, APP_SHELL_RELINK_ASSET_DIALOG,
    ASSET_CREATE_FOLDER, ASSET_CREATE_GENERATED, ASSET_IMPORT_FILES, ASSET_MOVE_ENTRIES,
    ASSET_NAMESPACE, ASSET_PREPARE_DRAG, ASSET_REBIND_AUDIO_COMPONENT,
    ASSET_REFRESH_AUDIO_COMPONENTS, ASSET_REMOVE_ENTRIES, ASSET_RENAME, ASSET_SET_PROXY_MODE,
    AUDIO_EDIT_COMPONENT, AUDIO_NAMESPACE, CLIP_EDIT_NUMERIC_CURVE, CLIP_NAMESPACE,
    CLIP_WRITE_PARAMETER_VALUES, TIMELINE_CLEAR_IN_OUT_POINTS, TIMELINE_NAMESPACE,
    TIMELINE_SELECT_CLIP, TIMELINE_SET_IN_OUT_POINT, TRACK_ADD, TRACK_MOVE, TRACK_NAMESPACE,
    VIDEO_TRANSITION_CREATE_CROSS_DISSOLVE, VIDEO_TRANSITION_NAMESPACE, VIDEO_TRANSITION_SELECT,
    VIDEO_TRANSITION_SET_RANGE, VISUAL_EFFECT_ADD_TO_CLIP, VISUAL_EFFECT_NAMESPACE,
    VISUAL_EFFECT_SELECT, VISUAL_EFFECT_SET_PARAMETER_VALUE,
};
use crate::app_ui::test_utils::{event_ctx, DummyFocus, DummyShortcut, DummyTooltip};
use mondrian_core::automation::{
    Keyframe, PropertyHost, PropertyMutation, PropertyValue, QualifierSample,
    QualifierSampleOperation, QualifierSampleSet,
};
use mondrian_core::types::AssetId;
use mondrian_core::{SmpteCountingMode, TimelineDisplaySettings};
use mondrian_effects::EffectNodeExt;
use mondrian_ui_core::tree::WidgetTreeView;
use mondrian_ui_core::types::{
    DragPayload, EventResult, KeyCode, LayoutConstraint, Modifiers, MouseButton, Point, Rect, Size,
    WidgetId,
};
use mondrian_ui_core::widget::{EventContext, EventRequests, PaintContext};
use mondrian_ui_core::UiEvent;
use mondrian_ui_events::EventRouter;
use mondrian_ui_widgets::menu::MenuItemKind;
use mondrian_ui_widgets::{ViewerExternalTextureFrame, ViewerFrameImage};
use std::cell::RefCell;
use std::path::PathBuf;

fn timeline_content_point(x: f32, y: f32) -> Point {
    const LEGACY_APP_TIMELINE_HEADER_WIDTH: f32 = 104.0;
    const CURRENT_TIMELINE_HEADER_WIDTH: f32 = 144.0;
    Point::new(
        x + CURRENT_TIMELINE_HEADER_WIDTH - LEGACY_APP_TIMELINE_HEADER_WIDTH,
        y + 30.0,
    )
}

fn video_display_index(sequence: &Sequence, domain_index: usize) -> usize {
    sequence.video_tracks.len() - 1 - domain_index
}

fn badge_labels(item: &AssetGridItem) -> Vec<&str> {
    item.badges.iter().map(|badge| badge.label.as_str()).collect()
}

struct AssetTimelineDragHarness {
    id: WidgetId,
    bounds: Rect,
    assets: AssetGrid,
    timeline: TimelineView,
}

impl AssetTimelineDragHarness {
    fn new(assets: AssetGrid, timeline: TimelineView) -> Self {
        Self {
            id: WidgetId::new(),
            bounds: Rect::ZERO,
            assets,
            timeline,
        }
    }
}

impl Widget for AssetTimelineDragHarness {
    fn id(&self) -> WidgetId {
        self.id
    }

    fn measure(&self, constraint: LayoutConstraint) -> Size {
        constraint.constrain(Size::new(840.0, 240.0))
    }

    fn layout(&mut self, bounds: Rect) {
        self.bounds = bounds;
        self.assets.layout(Rect::new(bounds.x, bounds.y, 260.0, 180.0));
        self.timeline.layout(Rect::new(bounds.x + 300.0, bounds.y, 520.0, 220.0));
    }

    fn event(&mut self, _event: &UiEvent, _ctx: &mut EventContext) -> EventResult {
        EventResult::Ignored
    }

    fn paint(&self, _ctx: &mut PaintContext) {}

    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point)
    }

    fn child_count(&self) -> usize {
        2
    }

    fn child(&self, index: usize) -> Option<&dyn Widget> {
        match index {
            0 => Some(&self.assets),
            1 => Some(&self.timeline),
            _ => None,
        }
    }

    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        match index {
            0 => Some(&mut self.assets),
            1 => Some(&mut self.timeline),
            _ => None,
        }
    }
}

#[test]
fn demo_panel_models_cover_primary_editor_surfaces() {
    let models = AppUiPanelModels::demo();

    assert!(!models.assets.items.is_empty());
    assert!(models.assets.items.iter().all(|item| item.icon.is_some()));
    assert!(!models.effects.items.is_empty());
    assert_eq!(models.viewer.title, "Demo edit");
    assert!(models.viewer.enabled);
    assert_eq!(models.viewer.status_tone, ViewerStatusTone::Neutral);
    assert_eq!(models.viewer.empty_message, None);
    assert_eq!(models.viewer.zoom_label, "适合");
    assert_eq!(models.viewer.preview_quality_label, "1/2");
    assert_eq!(models.viewer.preview_resolution_scale, 0.5);
    assert!(!models.timeline.tracks.is_empty());
    let opacity_curve = models
        .inspector
        .layer_curve
        .as_ref()
        .expect("selected demo Clip exposes its opacity curve");
    assert_eq!(
        opacity_curve.property.parameter_id,
        mondrian_core::ParameterId::new_static("mondrian.transform.opacity")
    );
    assert_eq!(opacity_curve.keys.len(), 2);
    assert!(opacity_curve.keys.iter().all(|key| key.keyframe_id.is_none()));
    assert_eq!(opacity_curve.keys[0].point.x, 0.0);
    assert_eq!(opacity_curve.keys[1].point.x, 1.0);
    assert_eq!(opacity_curve.display_points.len(), 129);
    assert!(!models.node_graph.nodes.is_empty());
}

#[test]
fn inspector_model_projects_asset_components_and_physical_binding_separately() {
    let root = unique_temp_dir("inspector-audio-components");
    let library = AssetLibrary::open(root.join("library")).expect("asset library");
    let media_path = root.join("dual-audio.mov");
    std::fs::write(&media_path, [0u8]).expect("media fixture");
    let stream = |index, stream_id, language: &str, is_default| AudioStreamInfo {
        index,
        stream_id: Some(stream_id),
        language: Some(language.to_owned()),
        title: None,
        is_default,
        codec: mondrian_media::info::AudioCodec::Aac,
        duration: Some(std::time::Duration::from_secs(1)),
        sample_rate: 48_000,
        channels: 2,
        channel_layout: ChannelLayout::Stereo,
        bit_depth: 24,
        avg_bitrate: 256_000,
        source_timecode: None,
    };
    let info = mondrian_media::MediaInfo {
        duration: std::time::Duration::from_secs(1),
        file_size: 1,
        container: "mov".to_owned(),
        video_streams: Vec::new(),
        audio_streams: vec![stream(1, 10, "eng", false), stream(3, 30, "jpn", true)],
        has_video: false,
        has_audio: true,
    };
    let asset_id = commit_test_media_asset(&library, media_path.clone(), info);
    let mut sequence = Sequence::new("Inspector audio");
    let track_id = sequence.audio_tracks[0].id;
    let clip =
        Clip::new(asset_id, TimelineTime::ZERO, tt(25, sequence.time_base())).expect("audio Clip");
    let clip_id = clip.id;
    sequence
        .add_media_audio_clip(track_id, clip, AudioSourceComponentId::primary())
        .expect("add audio Clip");
    let scope_id = sequence.audio_tracks[0].clips[0].audio_components[0].processing.scope_id;
    sequence
        .audio_program
        .processing_scopes
        .iter_mut()
        .find(|scope| scope.id == scope_id)
        .expect("Processing Scope")
        .processors
        .processors
        .push(mondrian_timeline::audio::AudioProcessorInstance::built_in(
            mondrian_timeline::audio::BUILTIN_GAIN_DEFINITION_ID,
            1,
        ));
    let authored_fade = AudioFade {
        duration: TimelineTime::new(1, 4).expect("fade duration"),
        curve: AudioFadeCurve::EqualPower,
    };
    let edit = &mut sequence.audio_tracks[0].clips[0].audio_components[0];
    edit.enabled = false;
    edit.volume_db = -6.0;
    edit.pan = 0.25;
    edit.fades.fade_in = Some(authored_fade);
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    state.test_set_asset_library(Some(library));
    state.selection.selected_clips =
        vec![SelectedClipRef { track_id, is_video_track: false, clip_id }];

    let model = InspectorPanelModel::from_app_state(&state, &chinese_localizer());

    assert_eq!(model.audio_components.len(), 1);
    let component = &model.audio_components[0];
    assert!(!component.enabled);
    assert_eq!(component.volume_db, -6.0);
    assert_eq!(component.pan, 0.25);
    assert_eq!(component.fade_in, Some(authored_fade));
    assert_eq!(component.fade_out, None);
    assert_eq!(
        component.clip_duration,
        tt(25, state.active_sequence().unwrap().time_base())
    );
    assert_eq!(component.source_options.len(), 2);
    assert_eq!(
        component.source_options.iter().filter(|option| option.selected).count(),
        1
    );
    let binding = component.binding.as_ref().expect("media binding editor");
    assert_eq!(binding.asset_id, asset_id);
    assert_eq!(binding.options.len(), 2);
    assert_eq!(
        binding.options.iter().filter(|option| option.selected).count(),
        1
    );
    assert_eq!(
        component.channel_mapping.observed_source_layout,
        Some(AudioChannelLayout::Stereo)
    );
    assert_eq!(
        component.channel_mapping.destination_layout,
        AudioChannelLayout::Stereo
    );
    assert!(component
        .channel_mapping
        .review_matrix
        .as_ref()
        .is_some_and(mondrian_core::AudioChannelMixMatrix::is_identity));
    assert!(!component.channel_mapping.matrix_is_explicit);
    assert!(component.channel_mapping.diagnostic.is_none());
    assert_eq!(model.audio_processor_racks.len(), 1);
    assert_eq!(model.audio_processor_racks[0].processors.len(), 1);
    assert_eq!(model.audio_processor_racks[0].processors[0].label, "增益");

    let english = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
    let author_before = state.active_sequence().expect("sequence").clone();
    let generation_before = state.project_author_generation();
    let english_model = InspectorPanelModel::from_app_state(&state, &english);
    let english_component = &english_model.audio_components[0];
    let visible = |text: &str| text.replace(['\u{2068}', '\u{2069}'], "");
    assert!(visible(&component.source_label).starts_with("主音频流 · 流 #3"));
    assert!(visible(&english_component.source_label).starts_with("Primary · Stream #3"));
    assert!(english_component.source_label.contains("jpn"));
    assert!(english_component.source_label.contains("Default"));
    assert!(
        visible(&english_component.binding.as_ref().expect("binding").label)
            .starts_with("Stream #3")
    );
    let selections = |component: &InspectorAudioComponentModel| {
        component
            .source_options
            .iter()
            .map(|option| (option.source.clone(), option.selected, option.selectable))
            .collect::<Vec<_>>()
    };
    assert_eq!(selections(component), selections(english_component));
    assert_eq!(
        english_component.channel_mapping.mapping,
        component.channel_mapping.mapping
    );
    assert_eq!(
        english_component.channel_mapping.observed_source_layout,
        component.channel_mapping.observed_source_layout
    );
    assert_eq!(
        english_component.channel_mapping.destination_layout,
        component.channel_mapping.destination_layout
    );
    assert_eq!(
        english_component.channel_mapping.review_matrix,
        component.channel_mapping.review_matrix
    );
    assert_eq!(
        english_component.channel_mapping.matrix_is_explicit,
        component.channel_mapping.matrix_is_explicit
    );
    assert_eq!(state.active_sequence().expect("sequence"), &author_before);
    assert_eq!(state.project_author_generation(), generation_before);

    let asset = state
        .asset_library()
        .expect("library")
        .get_asset(asset_id)
        .expect("lookup")
        .expect("asset");
    let mut named_stream = asset.media_probe().expect("probe").audio_streams[0].clone();
    named_stream.title = Some("Commentary / 注释".to_owned());
    let named_label = audio_stream_label(&named_stream, &english);
    assert!(named_label.contains("Commentary / 注释"));
    assert!(named_label.contains("eng"));
    let missing_id = AudioSourceComponentId::new();
    assert!(
        asset_audio_component_label(&asset, missing_id, &english).contains("missing from catalog")
    );
    assert_eq!(
        asset_audio_binding_label(&asset, missing_id, &english),
        "No valid physical mapping"
    );
    let mut stale = asset.clone();
    stale
        .audio_components
        .components
        .iter_mut()
        .find(|component| component.id == AudioSourceComponentId::primary())
        .expect("primary")
        .binding
        .stream_index = 255;
    assert!(
        asset_audio_component_label(&stale, AudioSourceComponentId::primary(), &english)
            .contains("rebind required")
    );
    assert!(
        asset_audio_binding_label(&stale, AudioSourceComponentId::primary(), &english)
            .contains("rebind required")
    );
    assert!(asset_audio_binding_label(
        &stale,
        AudioSourceComponentId::primary(),
        &chinese_localizer()
    )
    .contains("需重绑定"));
    drop(english_model);
    drop(model);
    drop(state);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn inspector_model_uses_child_sequence_layout_for_nested_output_mapping() {
    let mut child = Sequence::new("Nested source");
    child.settings.audio_channel_layout = AudioChannelLayout::Surround51Side;
    let output_id = child.audio_program.outputs[0].id;

    let mut parent = Sequence::new("Nested parent");
    let track_id = parent.audio_tracks[0].id;
    let clip = Clip::new_nested_sequence(
        child.id,
        TimelineTime::ZERO,
        tt(25, parent.time_base()),
        None,
    )
    .expect("nested Clip");
    let clip_id = clip.id;
    parent
        .add_nested_audio_clip(track_id, clip, output_id)
        .expect("nested audio Clip");
    let mut state = AppState::new();
    state.test_set_sequence(Some(parent));
    state.test_set_sequences(vec![child]);
    state.selection.selected_clips =
        vec![SelectedClipRef { track_id, is_video_track: false, clip_id }];

    let model = InspectorPanelModel::from_app_state(&state, &chinese_localizer());
    let mapping = &model.audio_components[0].channel_mapping;
    assert_eq!(
        mapping.observed_source_layout,
        Some(AudioChannelLayout::Surround51Side)
    );
    assert_eq!(mapping.destination_layout, AudioChannelLayout::Stereo);
    assert_eq!(
        mapping.review_matrix.as_ref().map(|matrix| matrix.entries().len()),
        Some(6)
    );
    assert!(mapping.diagnostic.is_none());
}

#[test]
fn inspector_model_projects_exact_forward_rate_and_playhead_hold_target() {
    let root = unique_temp_dir("inspector-source-timing");
    let library = AssetLibrary::open(root.join("library")).expect("asset library");
    let media_path = root.join("retime-source.mp4");
    std::fs::write(&media_path, [0u8]).expect("media fixture");
    let media_info = test_video_media_info(&media_path);
    let asset_id = commit_test_media_asset(&library, media_path.clone(), media_info);
    let mut sequence = Sequence::new("Inspector source timing");
    let time_base = sequence.time_base();
    let track_id = sequence.video_tracks[0].id;
    let mut clip = Clip::new(asset_id, TimelineTime::ZERO, tt(12, time_base)).expect("video Clip");
    clip.set_constant_source_time_map(
        TimelineTime::ZERO,
        TimeScale::new(3, 2).expect("exact 150 percent rate"),
    )
    .expect("set source-time map");
    let clip_id = clip.id;
    sequence.video_tracks[0].add_clip(clip).expect("add video Clip");
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    state.test_set_asset_library(Some(library));
    state.selection.selected_clips =
        vec![SelectedClipRef { track_id, is_video_track: true, clip_id }];
    state.seek(4).expect("seek");

    let model = InspectorPanelModel::from_app_state(&state, &chinese_localizer());
    let source_timing = model.source_timing.expect("source-timing model");
    assert_eq!(
        source_timing.mode,
        InspectorSourceTimingMode::Rate { rate_percent: 150.0 }
    );
    assert!(source_timing.can_set_rate);
    assert!(source_timing.supports_picture_hold);
    assert_eq!(
        source_timing.freeze_at_playhead,
        Some(FramePosition::new(4, time_base))
    );

    state.active_sequence_mut_uncommitted().expect("active Sequence").video_tracks[0].clips[0]
        .set_constant_source_time_map(tt(6, time_base), TimeScale::new(0, 1).expect("exact hold"))
        .expect("set hold");
    let held_model = InspectorPanelModel::from_app_state(&state, &chinese_localizer());
    let held_timing = held_model.source_timing.expect("held source-timing model");
    assert_eq!(held_timing.mode, InspectorSourceTimingMode::Hold);
    assert!(held_timing.can_set_rate);
    assert_eq!(
        held_timing.freeze_at_playhead,
        Some(FramePosition::new(4, time_base))
    );

    state.active_sequence_mut_uncommitted().expect("active Sequence").video_tracks[0].clips[0]
        .set_constant_source_time_map(tt(12, time_base), TimeScale::NEGATIVE_ONE)
        .expect("set reverse map fixture");
    let reverse_model = InspectorPanelModel::from_app_state(&state, &chinese_localizer());
    let reverse_timing = reverse_model.source_timing.expect("reverse source-timing model");
    assert_eq!(
        reverse_timing.mode,
        InspectorSourceTimingMode::Rate { rate_percent: -100.0 }
    );
    assert!(reverse_timing.can_set_rate);
    assert!(reverse_timing.supports_picture_hold);
    assert_eq!(
        reverse_timing.freeze_at_playhead,
        Some(FramePosition::new(4, time_base))
    );

    drop(state);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn inspector_model_does_not_offer_retime_for_known_still_images() {
    let root = unique_temp_dir("inspector-still-source-timing");
    let library = AssetLibrary::open(root.join("library")).expect("asset library");
    let media_path = root.join("still.png");
    std::fs::write(&media_path, [0u8]).expect("media fixture");
    let mut media_info = test_video_media_info(&media_path);
    media_info.video_streams[0].total_frames = Some(1);
    let asset_id = commit_test_media_asset(&library, media_path.clone(), media_info);
    let mut sequence = Sequence::new("Inspector still");
    let time_base = sequence.time_base();
    let track_id = sequence.video_tracks[0].id;
    let clip =
        Clip::new_still_image(asset_id, TimelineTime::ZERO, tt(25, time_base)).expect("still Clip");
    let clip_id = clip.id;
    sequence.video_tracks[0].add_clip(clip).expect("add still Clip");
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    state.test_set_asset_library(Some(library));
    state.selection.selected_clips =
        vec![SelectedClipRef { track_id, is_video_track: true, clip_id }];

    let model = InspectorPanelModel::from_app_state(&state, &chinese_localizer());

    assert_eq!(model.source_timing, None);
    drop(state);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn inspector_source_timing_actions_use_exact_typed_author_commands() {
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: true,
        clip_id: ClipId::new(),
    };
    assert_eq!(
        inspector_rate_action(Some(selection), 150.0),
        Some(crate::app::ui_actions::clip_set_rate_action(
            crate::app::product_action::ClipSetRatePayload {
                clip_id: selection.clip_id,
                rate: TimeScale::new(3, 2).expect("exact 150 percent rate"),
                include_linked: true,
            },
        ))
    );
    assert_eq!(
        inspector_rate_action(Some(selection), -33.33),
        Some(crate::app::ui_actions::clip_set_rate_action(
            crate::app::product_action::ClipSetRatePayload {
                clip_id: selection.clip_id,
                rate: TimeScale::new(-3_333, 10_000).expect("signed basis-point rate"),
                include_linked: true,
            },
        ))
    );
    assert_eq!(inspector_rate_action(None, 100.0), None);
    for invalid in [f32::NAN, f32::INFINITY, 0.0, 10_000.01, -10_000.01] {
        assert_eq!(inspector_rate_action(Some(selection), invalid), None);
    }

    let sequence_time = FramePosition::new(42, Rational::new(1, 25));
    assert_eq!(
        inspector_hold_action(Some(selection), Some(sequence_time)),
        Some(crate::app::ui_actions::clip_hold_frame_action(
            crate::app::product_action::ClipHoldFramePayload {
                clip_id: selection.clip_id,
                sequence_time,
            },
        ))
    );
    assert_eq!(inspector_hold_action(Some(selection), None), None);
    assert_eq!(
        inspector_hold_action(
            Some(SelectedClipRef { is_video_track: false, ..selection }),
            Some(sequence_time),
        ),
        None
    );
}

#[test]
fn inspector_parameter_label_uses_declared_message_address_and_vendor_fallback() {
    use mondrian_core::automation::{AnimatedProperty, PropertyDescriptor};
    let mut descriptor =
        PropertyDescriptor::new("vendor.amount", "Vendor amount", PropertyValue::Float(0.5))
            .with_parameter_id(mondrian_core::ParameterId::new_static(
                "vendor.test.caption.amount",
            ));
    descriptor.schema.message_id = "inspector-opacity".to_owned();
    let mut property = AnimatedProperty::from_descriptor(descriptor);
    property.validate().expect("valid declared schema");
    for locale in [AppUiLocale::EnUs, AppUiLocale::ZhCn, AppUiLocale::Pseudo] {
        let localizer = Localizer::new(locale).expect("catalog");
        let model =
            inspector_property_model("vendor.amount", &property, TimelineTime::ZERO, &localizer);
        assert_eq!(model.label, localizer.text("inspector-opacity"));
        assert_eq!(model.schema, property.descriptor.schema);
        assert_eq!(
            model.address.parameter_id,
            property.descriptor.schema.parameter_id
        );
        assert_eq!(model.value, PropertyValue::Float(0.5));
    }
    property.descriptor.schema.message_id = "vendor.missing.caption".to_owned();
    let model = inspector_property_model(
        "vendor.amount",
        &property,
        TimelineTime::ZERO,
        &Localizer::new(AppUiLocale::EnUs).expect("catalog"),
    );
    assert_eq!(model.label, "Vendor amount");
}

#[test]
fn inspector_blend_choices_resolve_declared_catalog_addresses() {
    use mondrian_core::automation::PropertyHost;
    let clip = Clip::new(AssetId::new(), TimelineTime::ZERO, TimelineTime::ONE).expect("Clip");
    let bag = clip.property_bag().expect("Clip properties");
    let property = bag.property(Clip::BLEND_MODE_PATH).expect("blend mode");
    let options = mondrian_core::display_labels::blend_mode_options();
    assert_eq!(property.descriptor.schema.enum_options.len(), options.len());
    for locale in [AppUiLocale::EnUs, AppUiLocale::ZhCn, AppUiLocale::Pseudo] {
        let localizer = Localizer::new(locale).expect("catalog");
        let model = inspector_property_model(
            Clip::BLEND_MODE_PATH,
            property,
            TimelineTime::ZERO,
            &localizer,
        );
        assert_eq!(model.schema, property.descriptor.schema);
        assert_eq!(model.value, PropertyValue::Enum("inherit".to_owned()));
        for (choice, option) in model.schema.enum_options.iter().zip(options) {
            assert_eq!(choice.key, option.value);
            let message = format!("blend-mode-{}", option.value.to_ascii_lowercase());
            assert_eq!(choice.message_id, message);
            assert_eq!(model.enum_labels[&choice.key], localizer.text(&message));
        }
        assert_eq!(
            model.enum_labels["inherit"],
            localizer.text("blend-mode-inherit")
        );
    }
}

#[test]
fn inspector_updates_presented_choice_without_replacing_its_widget() {
    use mondrian_core::automation::{AnimatedProperty, ParameterEnumOption, PropertyDescriptor};
    use mondrian_effects::EffectProcessorChoiceOption;
    let property = AnimatedProperty::from_descriptor(
        PropertyDescriptor::new(
            "vendor.mode",
            "Mode",
            PropertyValue::Enum("stable-b".into()),
        )
        .with_enum_options(vec![
            ParameterEnumOption::new("stable-a", "A", "vendor.a"),
            ParameterEnumOption::new("stable-b", "B", "vendor.b"),
        ]),
    );
    let localizer = chinese_localizer();
    let mut model =
        inspector_property_model("vendor.mode", &property, TimelineTime::ZERO, &localizer);
    let target = InspectorPropertyTarget::Effect {
        clip_id: ClipId::new(),
        effect_id: EffectId::new(),
        parameter: model.address.clone(),
    };
    let mut widget =
        inspector_property_value_widget(&localizer, &model, true, Some(target.clone()));
    let id = widget.id();
    model.presented_choices = Some(Box::new([
        EffectProcessorChoiceOption {
            key: "stable-b".into(),
            label: "Live B".into(),
            display_rank: Some(0),
        },
        EffectProcessorChoiceOption {
            key: "stable-a".into(),
            label: "Live A".into(),
            display_rank: Some(1),
        },
    ]));
    update_inspector_choice_widget(widget.as_mut(), &model, target.clone());
    assert_eq!(widget.id(), id);
    assert_eq!(
        widget.accessibility().unwrap().name.as_deref(),
        Some("Live B")
    );
    assert_eq!(model.schema, property.descriptor.schema);
    assert_eq!(model.value, PropertyValue::Enum("stable-b".into()));

    model.presented_choices = None;
    update_inspector_choice_widget(widget.as_mut(), &model, target);
    assert_eq!(widget.id(), id);
    assert_eq!(widget.accessibility().unwrap().name.as_deref(), Some("B"));
}

#[test]
fn inspector_instance_choice_dispatch_rechecks_current_menu_membership() {
    use crate::app_ui::inspector_choice::{presented_options, InstanceChoiceSelection};
    use mondrian_core::automation::{
        AnimatedProperty, ParameterEnumDomain, ParameterEnumOption, PropertyDescriptor,
    };
    use mondrian_effects::{EffectProcessorChoiceOption, EffectProcessorParameterPresentation};

    let effect_id = EffectId::new();
    let native_path = "vendor.mode";
    let path = mondrian_core::effect_data::namespaced_effect_path(effect_id, native_path);
    let mut descriptor =
        PropertyDescriptor::new(path.clone(), "Mode", PropertyValue::Enum("initial".into()))
            .with_enum_options(vec![ParameterEnumOption::new(
                "initial",
                "Initial",
                "mode.initial",
            )]);
    let localizer = chinese_localizer();
    let option = |key: &str, label: &str| EffectProcessorParameterPresentation {
        target: mondrian_effects::EffectProcessorPresentationTarget::Parameter(native_path.into()),
        enabled: None,
        group_secret: None,
        show_time_marker: None,
        options: Box::new([EffectProcessorChoiceOption {
            key: key.into(),
            label: label.into(),
            display_rank: None,
        }]),
    };
    let live = [option("runtime.β", "Runtime choice")];
    let changed = [option("next", "Replacement")];
    let declared = AnimatedProperty::from_descriptor(descriptor.clone());
    let declared_model = inspector_property_model(&path, &declared, TimelineTime::ZERO, &localizer);
    assert!(presented_options(&live, effect_id, &declared_model).is_none());

    descriptor.schema.enum_domain = ParameterEnumDomain::Instance { max_key_bytes: 256 };
    let property = AnimatedProperty::from_descriptor(descriptor);
    let mut model = inspector_property_model(&path, &property, TimelineTime::ZERO, &localizer);
    model.presented_choices = presented_options(&live, effect_id, &model).map(Box::from);
    let target = InspectorPropertyTarget::Effect {
        clip_id: ClipId::new(),
        effect_id,
        parameter: model.address.clone(),
    };
    let mut widget =
        inspector_property_value_widget(&localizer, &model, true, Some(target.clone()));
    widget.layout(Rect::new(0.0, 0.0, 220.0, 28.0));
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
    widget.event(
        &UiEvent::MouseDown {
            position: Point::new(20.0, 14.0),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        &mut ctx,
    );
    widget.event(
        &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
        &mut ctx,
    );
    let action = actions.into_inner().pop().expect("queued Inspector selection");
    let queued = || InstanceChoiceSelection::decode(&action).unwrap().unwrap();
    assert!(queued().resolve(&model, &[]).is_none());
    assert!(queued().resolve(&model, &changed).is_none());
    assert!(queued().resolve(&declared_model, &live).is_none());
    let Action::Custom { payload, .. } = queued().resolve(&model, &live).expect("current member")
    else {
        panic!("ordinary effect author action");
    };
    let payload: crate::app::product_action::VisualEffectSetParameterValuePayload =
        serde_json::from_value(payload).expect("effect parameter write");
    assert_eq!(payload.effect_id, effect_id);
    assert_eq!(
        payload.write,
        ParameterValueWrite::Value {
            parameter: model.address.clone(),
            value: PropertyValue::Enum("runtime.β".into()),
        }
    );

    let fallback = InstanceChoiceSelection::action(target, "initial", false);
    let fallback = || InstanceChoiceSelection::decode(&fallback).unwrap().unwrap();
    assert!(fallback().resolve(&model, &live).is_none());
    assert!(fallback().resolve(&model, &[]).is_some());
}

#[test]
fn inspector_vendor_choice_caption_keeps_canonical_dispatch_across_locales() {
    use mondrian_core::automation::{AnimatedProperty, ParameterEnumOption, PropertyDescriptor};
    for ranked in [false, true] {
        let mut descriptor = PropertyDescriptor::new(
            "vendor.mode",
            "Mode",
            PropertyValue::Enum("vendor:43".to_owned()),
        )
        .with_enum_options(vec![
            ParameterEnumOption::new("vendor:42", "Écho / 回声", "vendor.mode.echo"),
            ParameterEnumOption::new("vendor:43", "Écho / 回声", "vendor.mode.echo.second"),
        ]);
        if ranked {
            descriptor.schema.enum_options[0].display_rank = Some(i32::MAX);
            descriptor.schema.enum_options[1].display_rank = Some(i32::MIN);
        }
        descriptor.validate().expect("declared vendor captions");
        let property = AnimatedProperty::from_descriptor(descriptor);
        let selection = SelectedClipRef {
            track_id: TrackId::new(),
            is_video_track: true,
            clip_id: ClipId::new(),
        };
        for locale in [AppUiLocale::EnUs, AppUiLocale::ZhCn, AppUiLocale::Pseudo] {
            let localizer = Localizer::new(locale).expect("catalog");
            let model =
                inspector_property_model("vendor.mode", &property, TimelineTime::ZERO, &localizer);
            assert_eq!(model.schema, property.descriptor.schema);
            assert_eq!(model.value, PropertyValue::Enum("vendor:43".to_owned()));
            assert_eq!(model.enum_labels["vendor:42"], "Écho / 回声");
            assert_eq!(model.enum_labels["vendor:43"], "Écho / 回声");
            let mut widget = inspector_property_value_widget(
                &localizer,
                &model,
                true,
                Some(InspectorPropertyTarget::Clip {
                    clip_id: selection.clip_id,
                    parameter: model.address.clone(),
                }),
            );
            assert_eq!(
                widget.accessibility().expect("choice").name.as_deref(),
                Some("Écho / 回声")
            );
            widget.layout(Rect::new(0.0, 0.0, 220.0, 28.0));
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
            widget.event(
                &UiEvent::MouseDown {
                    position: Point::new(20.0, 14.0),
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            );
            widget.event(
                &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
                &mut ctx,
            );
            let actions = actions.borrow();
            assert_eq!(actions.len(), 1);
            let Action::Custom { payload, .. } = &actions[0] else {
                panic!("parameter action");
            };
            let payload: ClipWriteParameterValuesPayload =
                serde_json::from_value(payload.clone()).expect("typed parameter write");
            assert_eq!(
                payload.writes,
                vec![ParameterValueWrite::Value {
                    parameter: model.address.clone(),
                    value: PropertyValue::Enum(
                        if ranked { "vendor:43" } else { "vendor:42" }.to_owned()
                    )
                }]
            );
            let mut declared = property.clone();
            declared.descriptor.schema.enum_options[0].message_id = "inspector-opacity".to_owned();
            let translated =
                inspector_property_model("vendor.mode", &declared, TimelineTime::ZERO, &localizer);
            assert_eq!(
                translated.enum_labels["vendor:42"],
                localizer.text("inspector-opacity")
            );
            assert_eq!(translated.enum_labels["vendor:43"], "Écho / 回声");
        }
    }
}

#[test]
fn inspector_mask_reference_lists_available_masks_and_writes_stable_identity() {
    use crate::app::product_action::VisualEffectSetParameterValuePayload;
    use mondrian_core::automation::{AnimatedProperty, PropertyDescriptor};

    let make_mask = |label: &str, enabled| InspectorMaskModel {
        mask_id: MaskId::new(),
        label: label.to_owned(),
        enabled,
        participation: MaskParticipation::ClipCoverage,
        locked: false,
        shape_animation_enabled: false,
        shape_kind: InspectorMaskShapeKind::Rectangle,
        tracking_status: None,
        has_tracking_recipe: false,
        properties: Vec::new(),
    };
    let enabled = make_mask("Geometry", true);
    let disabled = make_mask("Disabled", false);
    let duplicate = make_mask("Duplicate", true);
    let mut property = AnimatedProperty::from_descriptor(PropertyDescriptor::new(
        "fixture.geometry",
        "Geometry",
        PropertyValue::MaskReference(None),
    ));
    property
        .set_static_value(PropertyValue::MaskReference(Some(disabled.mask_id)))
        .unwrap();
    let localizer = Localizer::new(AppUiLocale::EnUs).unwrap();
    let model = inspector_property_model(
        "fixture.geometry",
        &property,
        TimelineTime::ZERO,
        &localizer,
    );
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: true,
        clip_id: ClipId::new(),
    };
    let effect_id = EffectId::new();
    let mut widget = inspector_property_value_widget_with_masks(
        &localizer,
        &model,
        true,
        Some(InspectorPropertyTarget::Effect {
            clip_id: selection.clip_id,
            effect_id,
            parameter: model.address.clone(),
        }),
        &[disabled, duplicate.clone(), enabled.clone(), duplicate],
    );
    assert_eq!(
        widget.accessibility().unwrap().name,
        Some(localizer.text("mask-reference-unavailable"))
    );
    widget.layout(Rect::new(0.0, 0.0, 220.0, 28.0));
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
    widget.event(
        &UiEvent::MouseDown {
            position: Point::new(20.0, 14.0),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        &mut ctx,
    );
    let choices = widget.accessibility_virtual_children();
    assert_eq!(
        choices.iter().map(|choice| choice.name.as_str()).collect::<Vec<_>>(),
        ["No mask", "Geometry"]
    );
    let position = Point::new(choices[1].bounds.x + 5.0, choices[1].bounds.y + 5.0);
    widget.event(
        &UiEvent::MouseMove { position, modifiers: Modifiers::none() },
        &mut ctx,
    );
    widget.event(
        &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
        &mut ctx,
    );
    let actions = actions.borrow();
    let [Action::Custom { payload, .. }] = actions.as_slice() else {
        panic!("one effect parameter write expected");
    };
    let write: VisualEffectSetParameterValuePayload =
        serde_json::from_value(payload.clone()).unwrap();
    assert_eq!(write.clip_id, selection.clip_id);
    assert_eq!(write.effect_id, effect_id);
    assert_eq!(
        write.write,
        ParameterValueWrite::Value {
            parameter: model.address,
            value: PropertyValue::MaskReference(Some(enabled.mask_id)),
        }
    );
}

#[test]
fn reshape_inspector_adds_a_localized_pair_through_the_typed_property_action() {
    use crate::app::product_action::VisualEffectSetParameterValuePayload;
    use mondrian_core::{
        MaskCorrespondenceInterpolation, MaskCorrespondencePoint, MaskCorrespondencePoints,
    };

    let kind = EffectType::Reshape;
    let mut effect = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
    let parameter = kind.parameter_id("correspondence_points").unwrap();
    let pair = MaskCorrespondencePoint {
        id: 4,
        source: 0.125,
        destination: 0.375,
        interpolation: MaskCorrespondenceInterpolation::Smooth,
    };
    effect
        .set_static_value_by_parameter(
            &parameter,
            PropertyValue::MaskCorrespondencePoints(
                MaskCorrespondencePoints::new(vec![pair]).unwrap(),
            ),
        )
        .unwrap();
    let (path, property) = effect
        .properties
        .iter()
        .find(|(_, property)| property.descriptor.parameter_id() == &parameter)
        .unwrap();
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: true,
        clip_id: ClipId::new(),
    };
    for locale in [AppUiLocale::EnUs, AppUiLocale::ZhCn] {
        let localizer = Localizer::new(locale).unwrap();
        let model = inspector_property_model(path, property, TimelineTime::ZERO, &localizer);
        let height = effect_property_row_height(&model.value).unwrap();
        let mut widget =
            effect_property_value_widget(&localizer, &model, true, Some(selection), effect.id);
        widget.layout(Rect::new(0.0, 0.0, 170.0, height));
        assert_eq!(widget.child_count(), 4);
        for (index, id) in [
            "inspector-reshape-source-position",
            "inspector-reshape-destination-position",
        ]
        .into_iter()
        .enumerate()
        {
            let coordinate = widget.child(index).unwrap().child(1).unwrap();
            assert_eq!(
                coordinate.accessibility().unwrap().name,
                Some(localizer.text(id))
            );
        }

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
        let add = widget.child_mut(3).unwrap();
        assert_eq!(
            add.accessibility().unwrap().name,
            Some(localizer.text("inspector-reshape-add-pair"))
        );
        let point = Point::new(20.0, height - 17.0);
        assert!(add.hit_test(point));
        for event in [
            UiEvent::MouseDown {
                position: point,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseUp {
                position: point,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
        ] {
            add.event(&event, &mut ctx);
        }
        let recorded = actions.borrow();
        let [Action::Custom { payload, .. }] = recorded.as_slice() else {
            panic!("expected one point pair write");
        };
        let payload: VisualEffectSetParameterValuePayload =
            serde_json::from_value(payload.clone()).unwrap();
        assert_eq!(payload.clip_id, selection.clip_id);
        assert_eq!(payload.effect_id, effect.id);
        let ParameterValueWrite::Value {
            parameter,
            value: PropertyValue::MaskCorrespondencePoints(points),
        } = payload.write
        else {
            panic!("expected typed correspondence points");
        };
        assert_eq!(parameter, model.address);
        assert_eq!(
            points.points(),
            &[
                pair,
                MaskCorrespondencePoint {
                    id: 1,
                    source: 0.625,
                    destination: 0.875,
                    interpolation: MaskCorrespondenceInterpolation::Smooth,
                },
            ]
        );
    }
}

#[test]
fn inspector_parameter_locale_preserves_title_author_keys_and_history() {
    let mut sequence = Sequence::new("Localized Title");
    let track_id = sequence.video_tracks[0].id;
    let clip = Clip::new_basic_title(
        "Title",
        mondrian_core::default_basic_title_font_family(),
        TimelineTime::ZERO,
        tt(25, sequence.time_base()),
    )
    .expect("title");
    let clip_id = clip.id;
    sequence.video_tracks[0].add_clip(clip).expect("placement");
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    let selection = SelectedClipRef { track_id, is_video_track: true, clip_id };
    state.selection.selected_clips = vec![selection];
    let before = state.active_sequence().expect("Sequence").clone();
    let generation = state.project_author_generation();
    let english = Localizer::new(AppUiLocale::EnUs).expect("English");
    let model = InspectorPanelModel::from_app_state(&state, &english);
    assert_eq!(
        model
            .clip_properties
            .iter()
            .map(|property| property.label.as_str())
            .collect::<Vec<_>>(),
        [
            "Text",
            "Font family",
            "Font weight",
            "Font style",
            "Font size",
            "Fill",
            "Tracking",
            "Text Reveal",
            "Line height",
            "Horizontal alignment",
            "Vertical alignment",
            "Outline width (px)",
            "Outline color",
            "Shadow distance (px)",
            "Shadow angle (°)",
            "Shadow softness (px)",
            "Shadow color",
            "Background color",
            "Background opacity (%)",
            "Title opacity (%)"
        ]
    );
    let chinese = InspectorPanelModel::from_app_state(&state, &chinese_localizer());
    let pseudo = InspectorPanelModel::from_app_state(
        &state,
        &Localizer::new(AppUiLocale::Pseudo).expect("pseudo"),
    );
    for ((en, zh), pseudo) in model
        .clip_properties
        .iter()
        .zip(&chinese.clip_properties)
        .zip(&pseudo.clip_properties)
    {
        assert_eq!(en.schema, zh.schema);
        assert_eq!(en.address, zh.address);
        assert_eq!(en.value, zh.value);
        assert_eq!(en.schema, pseudo.schema);
        assert_eq!(en.address, pseudo.address);
        assert_eq!(en.value, pseudo.value);
        assert_ne!(en.label, pseudo.label);
    }
    let property = model
        .clip_properties
        .iter()
        .find(|property| property.schema.parameter_id.as_str() == "mondrian.title.horizontal_align")
        .expect("horizontal alignment remains independently addressable");
    let mut widget = inspector_property_value_widget(
        &english,
        property,
        true,
        Some(InspectorPropertyTarget::Clip {
            clip_id: selection.clip_id,
            parameter: property.address.clone(),
        }),
    );
    assert_eq!(
        widget.accessibility().expect("dropdown").name.as_deref(),
        Some("Center")
    );
    widget.layout(Rect::new(0.0, 0.0, 220.0, 28.0));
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
    widget.event(
        &UiEvent::MouseDown {
            position: Point::new(20.0, 14.0),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        &mut ctx,
    );
    widget.event(
        &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
        &mut ctx,
    );
    assert_eq!(state.active_sequence().expect("Sequence"), &before);
    assert_eq!(state.project_author_generation(), generation);
    let actions = actions.borrow();
    assert_eq!(actions.len(), 1);
    let Action::Custom { payload, .. } = &actions[0] else {
        panic!("author action");
    };
    let payload: ClipWriteParameterValuesPayload =
        serde_json::from_value(payload.clone()).expect("parameter write");
    assert_eq!(
        payload.writes,
        vec![ParameterValueWrite::Value {
            parameter: property.address.clone(),
            value: PropertyValue::Enum("left".to_owned())
        }]
    );
    state.dispatch_action(actions[0].clone()).expect("apply stable enum key");
    assert!(state.undo_timeline().expect("undo"));
    assert_eq!(
        state.active_sequence().expect("Sequence").video_tracks[0].clips[0].content,
        before.video_tracks[0].clips[0].content
    );
}

#[test]
fn inspector_title_layout_routes_named_alignment_and_exact_typed_number_transactions() {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    use mondrian_ui_widgets::{NumberInput, SegmentedButtonGroup};

    fn find(widget: &dyn Widget, label: &str) -> Option<WidgetId> {
        if widget.accessibility().is_some_and(|node| node.name.as_deref() == Some(label))
            && widget.as_any().is_some_and(|any| {
                any.is::<NumberInput<f32>>()
                    || any.is::<NumberInput<i64>>()
                    || any.is::<SegmentedButtonGroup>()
            })
        {
            return Some(widget.id());
        }
        (0..widget.child_count()).find_map(|index| find(widget.child(index)?, label))
    }

    let mut sequence = Sequence::new("Title authoring");
    let track_id = sequence.video_tracks[0].id;
    let clip = Clip::new_basic_title(
        "Title",
        mondrian_core::default_basic_title_font_family(),
        TimelineTime::ZERO,
        TimelineTime::ONE,
    )
    .unwrap();
    let clip_id = clip.id;
    sequence.video_tracks[0].add_clip(clip).unwrap();
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    state.selection.selected_clips =
        vec![SelectedClipRef { track_id, clip_id, is_video_track: true }];
    let before = state.active_sequence().unwrap().clone();
    let localizer = Localizer::new(AppUiLocale::EnUs).unwrap();
    let model = InspectorPanelModel::from_app_state(&state, &localizer);
    let mut panel = inspector_panel(&model, &localizer);
    panel.layout(Rect::new(0.0, 0.0, 374.0, 1000.0));
    let size_id = find(&panel, "Font size").expect("compact font size");
    let line_height_id = find(&panel, "Line height").expect("title line height");
    let weight_id = find(&panel, "Font weight").expect("compact exact font weight");
    let horizontal_id = find(&panel, "Horizontal alignment").expect("horizontal icon group");
    let vertical_id = find(&panel, "Vertical alignment").expect("vertical icon group");
    assert_ne!(horizontal_id, vertical_id);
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
    {
        let mut tree = WidgetTreeView::new(&mut panel);
        let size = tree
            .get(size_id)
            .unwrap()
            .as_any()
            .unwrap()
            .downcast_ref::<NumberInput<f32>>()
            .unwrap();
        let line_height = tree
            .get(line_height_id)
            .unwrap()
            .as_any()
            .unwrap()
            .downcast_ref::<NumberInput<f32>>()
            .unwrap();
        assert_eq!(line_height.text(), "1.20");
        let weight = tree
            .get(weight_id)
            .unwrap()
            .as_any()
            .unwrap()
            .downcast_ref::<NumberInput<i64>>()
            .unwrap();
        let size_bounds = size.accessibility_bounds().unwrap();
        let weight_bounds = weight.accessibility_bounds().unwrap();
        assert!(size_bounds.width > 0.0 && weight_bounds.width > 0.0);
        assert_eq!(size_bounds.y, weight_bounds.y);
        assert!(size_bounds.x + size_bounds.width <= weight_bounds.x);
        assert!(size.range().0 < size.range().1 && weight.range().0 < weight.range().1);
        let group = tree
            .get_mut(horizontal_id)
            .unwrap()
            .as_any_mut()
            .unwrap()
            .downcast_mut::<SegmentedButtonGroup>()
            .unwrap();
        let point = group.segment_rect(0).center();
        group.event(
            &UiEvent::MouseDown {
                position: point,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );
        group.event(
            &UiEvent::MouseUp {
                position: point,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );
    }
    let action = actions.borrow().first().cloned().expect("title author action");
    state.dispatch_action(action).unwrap();
    let updated = InspectorPanelModel::from_app_state(&state, &localizer);
    let horizontal = updated
        .clip_properties
        .iter()
        .find(|property| property.path == mondrian_core::BasicTitle::HORIZONTAL_ALIGN_PATH)
        .unwrap();
    assert_eq!(horizontal.value, PropertyValue::Enum("left".to_owned()));
    assert!(state.undo_timeline().unwrap());
    assert!(state.active_sequence().unwrap().author_state_eq_ignoring_revision(&before));
}

#[test]
fn inspector_title_font_catalog_preserves_unavailable_names_and_routes_exact_family() {
    use crate::app::preview_title_task::TitleFontCatalogState;
    use mondrian_ui_widgets::Dropdown;

    fn find_picker(widget: &mut dyn Widget) -> Option<&mut Dropdown> {
        if widget
            .accessibility()
            .is_some_and(|node| node.name.as_deref() == Some("Installed font families"))
        {
            return widget.as_any_mut()?.downcast_mut::<Dropdown>();
        }
        let index = (0..widget.child_count()).find(|&index| {
            fn contains(node: &dyn Widget) -> bool {
                node.accessibility()
                    .is_some_and(|access| access.name.as_deref() == Some("Installed font families"))
                    || (0..node.child_count()).any(|i| node.child(i).is_some_and(contains))
            }
            widget.child(index).is_some_and(contains)
        })?;
        find_picker(widget.child_mut(index)?)
    }

    let mut sequence = Sequence::new("Font selection");
    let track_id = sequence.video_tracks[0].id;
    let clip = Clip::new_basic_title(
        "Text",
        "Missing Font",
        TimelineTime::ZERO,
        TimelineTime::ONE,
    )
    .unwrap();
    let clip_id = clip.id;
    sequence.video_tracks[0].add_clip(clip).unwrap();
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    state.selection.selected_clips =
        vec![SelectedClipRef { track_id, clip_id, is_video_track: true }];
    let localizer = Localizer::new(AppUiLocale::EnUs).unwrap();
    let mut model = InspectorPanelModel::from_app_state(&state, &localizer);
    let current = model
        .clip_properties
        .iter()
        .find(|p| p.path == mondrian_core::BasicTitle::FONT_FAMILY_PATH)
        .unwrap();
    assert_eq!(
        current.value,
        PropertyValue::Text("Missing Font".to_owned())
    );
    model.title_font_catalog =
        TitleFontCatalogState::Ready(vec!["Family A".to_owned(), "Family B".to_owned()].into());
    let mut panel = inspector_panel(&model, &localizer);
    let picker = find_picker(&mut panel).expect("font catalog picker");
    assert!(picker.is_enabled());
    assert_eq!(picker.items().len(), 2);
    assert!(picker.items().iter().all(|item| item.checked == Some(false)));
    let first = &picker.items()[0];
    let action = first.action().cloned().expect("stable family action");
    state.dispatch_action(action).unwrap();
    let updated = InspectorPanelModel::from_app_state(&state, &localizer);
    let current = updated
        .clip_properties
        .iter()
        .find(|p| p.path == mondrian_core::BasicTitle::FONT_FAMILY_PATH)
        .unwrap();
    assert_eq!(current.value, PropertyValue::Text(first.label.clone()));
    assert!(state.undo_timeline().unwrap());
    let restored = InspectorPanelModel::from_app_state(&state, &localizer);
    let current = restored
        .clip_properties
        .iter()
        .find(|p| p.path == mondrian_core::BasicTitle::FONT_FAMILY_PATH)
        .unwrap();
    assert_eq!(
        current.value,
        PropertyValue::Text("Missing Font".to_owned())
    );
}

#[test]
fn inspector_metadata_burn_in_video_choices_resolve_in_both_catalogs_for_all_lines() {
    use mondrian_core::{BasicTitle, TITLE_METADATA_LINE_PATHS};
    let properties =
        BasicTitle::new_metadata_burn_in(mondrian_core::default_basic_title_font_family())
            .unwrap()
            .property_bag();
    for (locale, labels) in [
        (
            AppUiLocale::EnUs,
            [
                "Video codec",
                "Encoded resolution",
                "Media frame rate",
                "Sound timecode",
                "Scene",
                "Shot",
                "Take",
                "Camera",
                "Keywords",
                "External source ID",
            ],
        ),
        (
            AppUiLocale::ZhCn,
            [
                "视频编码",
                "编码分辨率",
                "媒体帧率",
                "声音时码",
                "场次",
                "镜号",
                "拍次",
                "机位",
                "关键词",
                "外部素材标识",
            ],
        ),
    ] {
        let localizer = Localizer::new(locale).unwrap();
        for paths in TITLE_METADATA_LINE_PATHS {
            let grid = inspector_property_model(
                paths.display_rate,
                properties.property(paths.display_rate).unwrap(),
                TimelineTime::ZERO,
                &localizer,
            );
            assert_eq!(grid.enum_labels.len(), 11);
            for (key, label) in &grid.enum_labels {
                assert_eq!(
                    localizer.parameter_text(&format!("mondrian.title.option.{key}"), "missing"),
                    *label
                );
            }
            let field = properties.property(paths.field).unwrap();
            let model =
                inspector_property_model(paths.field, field, TimelineTime::ZERO, &localizer);
            for (key, label) in [
                "video_codec",
                "encoded_resolution",
                "media_frame_rate",
                "sound_timecode",
                "scene",
                "shot",
                "take",
                "camera",
                "keywords",
                "external_source_id",
            ]
            .into_iter()
            .zip(labels)
            {
                assert_eq!(model.enum_labels[key], label);
                assert_eq!(
                    localizer.parameter_text(&format!("mondrian.title.option.{key}"), "missing"),
                    label
                );
            }
        }
    }
}

#[test]
fn inspector_title_sections_group_visible_native_fields_and_keep_compact_typography() {
    use mondrian_core::{TitleTimecode, TITLE_METADATA_LINE_PATHS};
    let start = TimelineTime::ZERO;
    let end = TimelineTime::ONE;
    let font = mondrian_core::default_basic_title_font_family();
    for (clip, group) in [
        (Clip::new_basic_title("Text", font, start, end), None),
        (
            Clip::new_timecode_title(TitleTimecode::default(), font, start, end),
            Some("inspector-title-timecode"),
        ),
        (
            Clip::new_numbers_title(font, start, end),
            Some("inspector-title-numbers"),
        ),
        (
            Clip::new_clip_info_title(font, start, end),
            Some("inspector-title-clip-info"),
        ),
        (
            Clip::new_metadata_burn_in_title(font, start, end),
            Some("metadata"),
        ),
    ] {
        let clip = clip.unwrap();
        let mut sequence = Sequence::new("Inspector titles");
        let track_id = sequence.video_tracks[0].id;
        let clip_id = clip.id;
        sequence.video_tracks[0].add_clip(clip).unwrap();
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        state.selection.selected_clips =
            vec![SelectedClipRef { track_id, clip_id, is_video_track: true }];
        for localizer in [
            chinese_localizer(),
            Localizer::new(AppUiLocale::EnUs).unwrap(),
        ] {
            let model = InspectorPanelModel::from_app_state(&state, &localizer);
            let mut panel = inspector_panel(&model, &localizer);
            let mut actual = Vec::new();
            while let Some(section) = panel.pop_section() {
                actual.push((section.title().to_owned(), section.row_count()));
            }
            actual.reverse();
            let mut expected = Vec::new();
            match group {
                Some("metadata") => {
                    for (index, line) in TITLE_METADATA_LINE_PATHS.into_iter().enumerate() {
                        let count =
                            model.clip_properties.iter().filter(|p| line.contains(&p.path)).count();
                        assert!(count >= 1);
                        expected.push((
                            localizer.text(&format!("inspector-title-metadata-line-{}", index + 1)),
                            count,
                        ));
                    }
                }
                Some(heading) => {
                    let count = model
                        .clip_properties
                        .iter()
                        .filter(|p| {
                            !mondrian_core::BasicTitle::PROPERTY_PATHS.contains(&p.path.as_str())
                        })
                        .count();
                    assert!(count > 0);
                    expected.push((localizer.text(heading), count));
                }
                None => {}
            }
            let typography_rows = match group {
                None => 8,
                Some("inspector-title-timecode") => 6,
                _ => 7,
            };
            assert!(model
                .clip_properties
                .iter()
                .any(|property| property.path == mondrian_core::BasicTitle::REVEAL_PATH));
            expected.extend([
                (localizer.text("inspector-basic-title"), typography_rows),
                (localizer.text("inspector-title-outline"), 2),
                (localizer.text("inspector-title-shadow"), 4),
                (localizer.text("inspector-title-background"), 2),
                (localizer.text("inspector-title-compositing"), 1),
            ]);
            assert!(
                actual.windows(expected.len()).any(|slice| slice == expected),
                "expected {expected:?} in {actual:?}"
            );
        }
    }
}

#[test]
fn inspector_model_exposes_basic_title_properties_in_canonical_order() {
    let mut sequence = Sequence::new("Inspector Basic Title");
    let track_id = sequence.video_tracks[0].id;
    let clip = Clip::new_basic_title(
        "Mondrian",
        mondrian_core::default_basic_title_font_family(),
        TimelineTime::ZERO,
        tt(25, sequence.time_base()),
    )
    .expect("Basic Title");
    let clip_id = clip.id;
    sequence.video_tracks[0].add_clip(clip).expect("title placement");
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    state.selection.selected_clips =
        vec![SelectedClipRef { track_id, is_video_track: true, clip_id }];

    let model = InspectorPanelModel::from_app_state(&state, &chinese_localizer());

    assert_eq!(
        model.clip_properties.len(),
        mondrian_core::BasicTitle::PROPERTY_PATHS.len()
    );
    assert_eq!(
        model
            .clip_properties
            .iter()
            .map(|property| property.path.as_str())
            .collect::<Vec<_>>(),
        mondrian_core::BasicTitle::PROPERTY_PATHS
    );
    assert!(!model.shows_tint);
    assert_eq!(model.source_timing, None);
    assert_eq!(
        model.clip_properties[0].value,
        PropertyValue::Text("Mondrian".to_owned())
    );

    let english =
        Localizer::new(crate::app_ui::localization::AppUiLocale::EnUs).expect("English catalog");
    let english_model = InspectorPanelModel::from_app_state(&state, &english);
    for (path, zh, en) in [
        (
            mondrian_core::BasicTitle::STROKE_WIDTH_PATH,
            "描边宽度（px）",
            "Outline width (px)",
        ),
        (
            mondrian_core::BasicTitle::SHADOW_DISTANCE_PATH,
            "阴影距离（px）",
            "Shadow distance (px)",
        ),
        (
            mondrian_core::BasicTitle::SHADOW_ANGLE_PATH,
            "阴影角度（°）",
            "Shadow angle (°)",
        ),
        (
            mondrian_core::BasicTitle::BACKGROUND_OPACITY_PATH,
            "背景不透明度（%）",
            "Background opacity (%)",
        ),
        (
            mondrian_core::BasicTitle::OPACITY_PATH,
            "标题不透明度（%）",
            "Title opacity (%)",
        ),
    ] {
        let localized = model.clip_properties.iter().find(|row| row.path == path).unwrap();
        let translated = english_model.clip_properties.iter().find(|row| row.path == path).unwrap();
        assert_eq!(localized.label, zh);
        assert_eq!(translated.label, en);
        assert_eq!(localized.address, translated.address);
        assert!(!localized.is_animatable);
    }
}

#[test]
fn numbers_title_inspector_keeps_alignment_and_hides_dormant_decimal_controls() {
    use mondrian_core::{BasicTitle, PropertyHost, PropertyMutation};

    for (format, shows_digits) in [("currency", true), ("date", false), ("timecode", false)] {
        let mut sequence = Sequence::new("Numbers");
        let track_id = sequence.video_tracks[0].id;
        let mut clip = Clip::new_numbers_title(
            mondrian_core::default_basic_title_font_family(),
            TimelineTime::ZERO,
            tt(25, sequence.time_base()),
        )
        .unwrap();
        clip.apply_property_mutation(PropertyMutation::SetStaticValue {
            path: BasicTitle::NUMBERS_FORMAT_PATH.to_owned(),
            value: PropertyValue::Enum(format.to_owned()),
        })
        .unwrap();
        let clip_id = clip.id;
        sequence.video_tracks[0].add_clip(clip).unwrap();
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        state.selection.selected_clips =
            vec![SelectedClipRef { track_id, is_video_track: true, clip_id }];
        let model = InspectorPanelModel::from_app_state(&state, &chinese_localizer());
        let property = |path| model.clip_properties.iter().find(|item| item.path == path);
        assert!(property(BasicTitle::TEXT_PATH).is_none());
        assert!(property(BasicTitle::HORIZONTAL_ALIGN_PATH).is_some());
        assert_eq!(
            property(BasicTitle::NUMBERS_STEP_PATH).unwrap().label,
            "步长"
        );
        assert_eq!(
            property(BasicTitle::NUMBERS_DECIMALS_PATH).is_some(),
            shows_digits
        );
        assert_eq!(
            property(BasicTitle::NUMBERS_FORMAT_PATH).unwrap().enum_labels["number"],
            "数字"
        );
    }
}

#[test]
fn timecode_title_inspector_exposes_only_relevant_localized_clock_controls() {
    use mondrian_core::{BasicTitle, TitleTimecode, TitleTimecodeSource};

    for source in [
        TitleTimecodeSource::Sequence,
        TitleTimecodeSource::Media {
            reference: mondrian_core::VisualSourceReference::Unbound,
        },
        TitleTimecodeSource::Custom {
            frames_per_second: 30,
            drop_frame: false,
            start_frame: 0,
        },
    ] {
        let mut sequence = Sequence::new("Timecode");
        let track_id = sequence.video_tracks[0].id;
        let clip = Clip::new_timecode_title(
            TitleTimecode { source, ..TitleTimecode::default() },
            mondrian_core::default_basic_title_font_family(),
            TimelineTime::ZERO,
            tt(25, sequence.time_base()),
        )
        .unwrap();
        let clip_id = clip.id;
        sequence.video_tracks[0].add_clip(clip).unwrap();
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        state.selection.selected_clips =
            vec![SelectedClipRef { track_id, is_video_track: true, clip_id }];
        let model = InspectorPanelModel::from_app_state(&state, &chinese_localizer());
        let property = |path| model.clip_properties.iter().find(|item| item.path == path);
        assert_eq!(
            property(BasicTitle::TIMECODE_FORMAT_PATH).unwrap().label,
            "显示格式"
        );
        assert_eq!(
            property(BasicTitle::TIMECODE_POSITION_PATH).unwrap().label,
            "文本位置（像素）"
        );
        assert!(property(BasicTitle::TEXT_PATH).is_none());
        assert_eq!(
            property(BasicTitle::TIMECODE_MEDIA_CLIP_PATH).map(|model| model.label.as_str()),
            matches!(source, TitleTimecodeSource::Media { .. }).then_some("媒体片段")
        );
        for path in [
            BasicTitle::TIMECODE_RATE_PATH,
            BasicTitle::TIMECODE_DROP_PATH,
            BasicTitle::TIMECODE_START_PATH,
        ] {
            assert_eq!(
                property(path).is_some(),
                matches!(source, TitleTimecodeSource::Custom { .. })
            );
        }
    }
}

#[test]
fn asset_browser_tabs_expose_effect_browser() {
    let tabs = visible_tabs_for_slot(PanelKind::Assets, &[]);

    assert_eq!(tabs.len(), 2);
    assert_eq!(tabs[0], PanelKind::Assets);
    assert_eq!(tabs[1], PanelKind::Effects);
}

#[test]
fn dock_tabs_project_locale_without_changing_panel_identity() {
    let state = AppState::new();
    let english =
        Localizer::new(crate::app_ui::localization::AppUiLocale::EnUs).expect("English catalog");
    let chinese =
        Localizer::new(crate::app_ui::localization::AppUiLocale::ZhCn).expect("Chinese catalog");
    let models_for = |localizer: &Localizer| {
        AppUiPanelModels::from_app_state_with_asset_folder_thumbnails_preview_and_locale(
            &state,
            None,
            None,
            None,
            Some(localizer),
            LayerCurveChannel::default(),
        )
    };
    let english_models = models_for(&english);
    let chinese_models = models_for(&chinese);
    for (models, locale) in [(&english_models, &english), (&chinese_models, &chinese)] {
        assert_eq!(models.assets.rename_label, locale.text("asset-rename"));
        assert_eq!(
            models.effects.empty_state_copy[0],
            locale.text("effect-empty")
        );
        assert_eq!(
            models.effects.empty_state_copy[1],
            locale.text("effect-no-results")
        );
    }
    assert_eq!(english_models.panel_title(PanelKind::Viewer), "Viewer");
    assert_eq!(
        english_models.panel_title(PanelKind::Inspector),
        "Inspector"
    );
    assert_eq!(english_models.panel_title(PanelKind::Mixer), "Mixer");
    assert_eq!(chinese_models.panel_title(PanelKind::Viewer), "预览");
    assert_eq!(chinese_models.panel_title(PanelKind::Inspector), "检查器");
    assert_eq!(english_models.panel_titles.len(), PanelKind::ALL.len());
    assert_eq!(chinese_models.panel_titles.len(), PanelKind::ALL.len());
    let dock = build_dock_tree(english_models);
    let assets = dock_panel_for_kind(&dock, PanelKind::Assets).expect("assets panel");
    assert_eq!(
        assets.tab_kinds(),
        vec![PanelKind::Assets, PanelKind::Effects]
    );
}

#[test]
fn inspector_blend_menu_keeps_typed_order_groups_and_locale() {
    let english =
        Localizer::new(crate::app_ui::localization::AppUiLocale::EnUs).expect("English catalog");
    let chinese =
        Localizer::new(crate::app_ui::localization::AppUiLocale::ZhCn).expect("Chinese catalog");
    let english_model = inspector_blend_mode_model(None, &english);
    let chinese_model = inspector_blend_mode_model(None, &chinese);
    assert_eq!(english_model.row_label, "Blend Mode");
    assert_eq!(english_model.selected_label, "Inherit Track");
    assert_eq!(chinese_model.row_label, "混合模式");
    assert_eq!(chinese_model.selected_label, "继承轨道");
    assert_eq!(english_model.options.len(), chinese_model.options.len());
    assert_eq!(
        english_model.options.iter().map(|option| option.mode).collect::<Vec<_>>(),
        chinese_model.options.iter().map(|option| option.mode).collect::<Vec<_>>()
    );
    let clip_id = ClipId::new();
    let dropdown = inspector_blend_mode_dropdown(&english_model, clip_id, true);
    assert_eq!(dropdown.label(), "Inherit Track");
    assert_eq!(
        dropdown.items().iter().filter(|item| item.is_separator()).count(),
        6
    );
    let inherit = dropdown
        .items()
        .iter()
        .find(|item| item.label == "Inherit Track")
        .expect("inherit row");
    assert_eq!(inherit.checked, Some(true));
    assert!(!inherit.enabled);
    let multiply = dropdown
        .items()
        .iter()
        .find(|item| item.label == "Multiply")
        .expect("Multiply row");
    let mondrian_ui_widgets::menu::MenuItemCommand::Action(action) = &multiply.command else {
        panic!("Multiply must dispatch a typed product action");
    };
    let decoded = crate::app::product_action::ProductAction::decode_external(action)
        .expect("decode blend action")
        .expect("product action");
    assert!(matches!(
        decoded,
        crate::app::product_action::ProductAction::Clip(
            crate::app::product_action::ClipProductAction::SetBlendMode(payload)
        ) if payload.clip_id == clip_id && payload.blend_mode == Some(BlendMode::Multiply)
    ));
    assert!(!inspector_blend_mode_dropdown(&english_model, clip_id, false).is_enabled());
    let state = demo_app_state();
    let inspector = InspectorPanelModel::from_app_state(&state, &english);
    assert!(
        inspector.blend_mode.is_some(),
        "selected video Clip exposes Blend Mode"
    );
}

fn dock_panel_for_kind(widget: &dyn Widget, kind: PanelKind) -> Option<&DockPanel> {
    if let Some(panel) = widget.as_any().and_then(|any| any.downcast_ref::<DockPanel>())
        && panel.kind() == kind
    {
        return Some(panel);
    }
    for index in 0..widget.child_count() {
        if let Some(child) = widget.child(index)
            && let Some(panel) = dock_panel_for_kind(child, kind)
        {
            return Some(panel);
        }
    }
    None
}

#[test]
fn custom_layout_hidden_grouped_tabs_filter_asset_browser_tabs() {
    let layout = AppUiWorkspaceLayout::Split {
        direction: SplitDirection::Horizontal,
        ratio: 0.37,
        first: Box::new(AppUiWorkspaceLayout::Panel {
            kind: PanelKind::Assets,
            active_index: 1,
            hidden_tabs: vec![PanelKind::Effects],
            tabs: Vec::new(),
        }),
        second: Box::new(AppUiWorkspaceLayout::Panel {
            kind: PanelKind::Viewer,
            active_index: 0,
            hidden_tabs: Vec::new(),
            tabs: vec![PanelKind::Viewer],
        }),
    };

    let dock = build_dock_tree_from_layout(AppUiPanelModels::demo(), &layout).expect("dock tree");
    let assets = dock_panel_for_kind(&dock, PanelKind::Assets).expect("assets panel");

    assert_eq!(assets.tab_count(), 1);
    assert_eq!(assets.active_index(), 0);
}

fn panel_at_point(widget: &dyn Widget, point: Point) -> Option<PanelKind> {
    if !widget.hit_test(point) {
        return None;
    }
    for index in (0..widget.child_count()).rev() {
        if let Some(child) = widget.child(index)
            && let Some(kind) = panel_at_point(child, point)
        {
            return Some(kind);
        }
    }
    widget.panel_kind()
}

#[test]
fn editing_workspace_uses_full_width_bottom_timeline() {
    let mut dock = build_dock_tree_for_preset(AppUiPanelModels::demo(), WorkspacePreset::Editing);
    dock.layout(Rect::new(0.0, 0.0, 1000.0, 600.0));

    assert_eq!(
        panel_at_point(&dock, Point::new(120.0, 90.0)),
        Some(PanelKind::Assets)
    );
    assert_eq!(
        panel_at_point(&dock, Point::new(520.0, 90.0)),
        Some(PanelKind::Viewer)
    );
    assert_eq!(
        panel_at_point(&dock, Point::new(900.0, 90.0)),
        Some(PanelKind::Inspector)
    );
    assert_eq!(
        panel_at_point(&dock, Point::new(500.0, 520.0)),
        Some(PanelKind::Timeline)
    );
}

#[test]
fn built_in_workspace_presets_route_primary_regions_to_expected_panels() {
    let cases = [
        (
            WorkspacePreset::Color,
            Point::new(500.0, 90.0),
            PanelKind::Viewer,
        ),
        (
            WorkspacePreset::Color,
            Point::new(500.0, 520.0),
            PanelKind::Timeline,
        ),
        (
            WorkspacePreset::Color,
            Point::new(900.0, 90.0),
            PanelKind::Inspector,
        ),
        (
            WorkspacePreset::Audio,
            Point::new(500.0, 520.0),
            PanelKind::Timeline,
        ),
        (
            WorkspacePreset::Audio,
            Point::new(900.0, 520.0),
            PanelKind::Mixer,
        ),
        (
            WorkspacePreset::Compositing,
            Point::new(180.0, 90.0),
            PanelKind::NodeGraph,
        ),
        (
            WorkspacePreset::Compositing,
            Point::new(180.0, 520.0),
            PanelKind::Effects,
        ),
    ];

    for (preset, point, expected) in cases {
        let mut dock = build_dock_tree_for_preset(AppUiPanelModels::demo(), preset);
        dock.layout(Rect::new(0.0, 0.0, 1000.0, 600.0));

        assert_eq!(
            panel_at_point(&dock, point),
            Some(expected),
            "{preset:?} should route {point:?} to {expected:?}"
        );
    }
}

#[test]
fn app_state_models_are_safe_without_an_open_project() {
    let state = AppState::new();
    let models = AppUiPanelModels::from_app_state(&state);

    assert!(models.timeline.tracks.is_empty());
    assert_eq!(models.timeline.playhead_frame, 0);
    assert!(!models.timeline.enabled);
    assert_eq!(
        models
            .timeline
            .empty_message
            .as_ref()
            .map(|message| chinese_localizer().message(message))
            .as_deref(),
        Some("未载入序列\n打开项目或创建序列以开始编辑")
    );
    assert!(!timeline_panel(
        &models.timeline,
        &Localizer::new(AppUiLocale::ZhCn).expect("catalog")
    )
    .can_focus());
    assert_eq!(models.assets.items[0].title, "没有项目素材库");
    assert!(models.assets.items[0].icon.is_some());
    assert!(models.assets.items[0].disabled);
    assert!(!models.effects.items.is_empty());
    assert_eq!(models.viewer.title, "预览");
    assert!(!models.viewer.enabled);
    assert_eq!(models.viewer.status_tone, ViewerStatusTone::Neutral);
    assert_eq!(models.viewer.empty_message.as_deref(), Some("未载入序列"));
    assert_eq!(models.viewer.resolution_label, "无信号");
    assert_eq!(models.viewer.position_label, "00:00:00:00");
    assert_eq!(models.viewer.zoom_label, "适合");
    assert_eq!(models.viewer.preview_quality_label, "1/1");
    assert_eq!(models.inspector.selected_clip, None);
    assert_eq!(
        models
            .inspector
            .empty_message
            .as_ref()
            .map(|message| chinese_localizer().message(message))
            .as_deref(),
        Some("未选择剪辑\n选择剪辑、图层或效果后，可在这里调整参数。")
    );
    assert!(!models.inspector.is_editable);
    assert_eq!(models.inspector.edit_disabled_reason, None);
    assert!(models.inspector.layer.is_none());
    assert!(models.inspector.effects.is_empty());
    assert!(models.export.sequences.is_empty());
    assert!(!models.export.can_enqueue());
    assert!(models.node_graph.nodes.is_empty());
    assert!(models.node_graph.edges.is_empty());
    assert_eq!(models.node_graph.subtitle, "选择剪辑以检查渲染链");
    let node_graph = node_graph_panel(&models.node_graph);
    assert!(!node_graph.is_enabled());
    assert!(!node_graph.can_focus());
}

#[test]
fn timeline_accessibility_uses_current_catalog_in_all_product_locales() {
    let sequence = Sequence::new("Vendor🙂 sequence");
    let model = TimelinePanelModel::from_sequence(&sequence, &[], &[]);
    for locale in [AppUiLocale::EnUs, AppUiLocale::ZhCn, AppUiLocale::Pseudo] {
        let localizer = Localizer::new(locale).expect("catalog");
        let panel = timeline_panel(&model, &localizer);
        let nodes = mondrian_ui_core::widget::collect_accessibility_nodes(&panel);
        assert_eq!(nodes[0].name, Some(localizer.text("panel-timeline")));
        assert_eq!(nodes[0].focus_order, Some(0));
    }
}

#[test]
fn sequence_backed_empty_timeline_keeps_add_track_entrypoints_enabled() {
    let mut sequence = Sequence::new("empty edit");
    sequence.video_tracks.clear();
    sequence.audio_tracks.clear();
    sequence.audio_program = mondrian_timeline::AudioProgram::for_tracks([]);

    let model = TimelinePanelModel::from_sequence(&sequence, &[], &[]);

    assert!(model.enabled);
    assert!(model.tracks.is_empty());
    assert_eq!(
        model
            .empty_message
            .as_ref()
            .map(|message| chinese_localizer().message(message))
            .as_deref(),
        Some("当前序列没有轨道\n添加视频轨道或音频轨道后开始编辑")
    );
    assert!(
        timeline_panel(&model, &Localizer::new(AppUiLocale::ZhCn).expect("catalog")).can_focus()
    );
}

#[test]
fn empty_inspector_panel_shows_status_only_and_does_not_dispatch_clip_controls() {
    let model = InspectorPanelModel::empty();
    let mut panel = inspector_panel(&model, &chinese_localizer());
    panel.layout(Rect::new(0.0, 0.0, 320.0, 220.0));

    assert_eq!(
        model
            .empty_message
            .as_ref()
            .map(|message| chinese_localizer().message(message))
            .as_deref(),
        Some("未选择剪辑\n选择剪辑、图层或效果后，可在这里调整参数。")
    );
    assert_eq!(panel.section_count(), 0);

    let actions = RefCell::new(Vec::<Action>::new());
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

    assert_eq!(
        panel.event(
            &UiEvent::MouseDown {
                position: Point::new(132.0, 94.0),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Ignored
    );
    assert!(actions.borrow().is_empty());
}

#[test]
fn node_graph_without_clip_selection_uses_disabled_empty_state() {
    let mut state = AppState::new();
    state.test_set_sequence(Some(Sequence::new("edit")));

    let model = NodeGraphPanelModel::from_app_state(&state);

    assert!(model.nodes.is_empty());
    assert!(model.edges.is_empty());
    assert_eq!(model.selected_clip, None);
    assert_eq!(model.subtitle, "选择剪辑以检查渲染链");
    let panel = node_graph_panel(&model);
    assert!(!panel.is_enabled());
    assert!(!panel.can_focus());

    let english = Localizer::new(AppUiLocale::EnUs).expect("bundled English catalog");
    let english_model = NodeGraphPanelModel::from_app_state_with_localizer(&state, &english);
    assert_eq!(english_model.title, "Node Graph");
    assert_eq!(
        english_model.subtitle,
        "Select a clip to inspect its render chain"
    );
}

#[test]
fn viewer_panel_play_pause_control_dispatches_toggle_play() {
    let mut viewer = viewer_panel(&AppUiPanelModels::demo().viewer);
    viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
    let play_pause_center = Point::new(250.0, 299.0);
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

    assert_eq!(
        viewer.event(
            &UiEvent::MouseDown {
                position: play_pause_center,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            &mut ctx,
        ),
        EventResult::Handled
    );
    assert_eq!(
        viewer.event(
            &UiEvent::MouseUp {
                position: play_pause_center,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            &mut ctx,
        ),
        EventResult::Handled
    );

    assert_eq!(actions.borrow().as_slice(), &[Action::TogglePlay]);
}

#[test]
fn viewer_panel_disabled_controls_do_not_dispatch() {
    let mut viewer = viewer_panel(&ViewerPanelModel::empty());
    viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
    let play_pause_center = Point::new(281.0, 299.0);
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

    assert_eq!(
        viewer.event(
            &UiEvent::MouseDown {
                position: play_pause_center,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            &mut ctx,
        ),
        EventResult::Ignored
    );
    assert_eq!(
        viewer.event(
            &UiEvent::MouseUp {
                position: play_pause_center,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            &mut ctx,
        ),
        EventResult::Ignored
    );

    assert!(actions.borrow().is_empty());
}

#[test]
fn viewer_control_action_maps_every_transport_control() {
    let cases = [
        (ViewerControl::MarkIn, Action::MarkInAtPlayhead),
        (ViewerControl::MarkOut, Action::MarkOutAtPlayhead),
        (ViewerControl::JumpStart, Action::GoToStart),
        (ViewerControl::StepBack, Action::StepBack),
        (ViewerControl::PlayPause, Action::TogglePlay),
        (ViewerControl::StepForward, Action::StepForward),
        (ViewerControl::JumpEnd, Action::GoToEnd),
    ];

    for (control, action) in cases {
        assert_eq!(viewer_control_action(control), action);
    }
}

// Read the visible rows at each position. Offscreen rows emit no draw commands.
fn export_dialog_text(dialog: &mut DetailDialog) -> String {
    let mut text = owned_panel_status_painted_text(dialog);
    let body = dialog.child_count() - 2;
    loop {
        let scroll = dialog
            .child_mut(body)
            .and_then(|widget| widget.as_any_mut())
            .and_then(|widget| widget.downcast_mut::<mondrian_ui_widgets::ScrollView>())
            .expect("export form scroll view");
        if scroll.is_at_bottom() {
            scroll.set_scroll_offset(Default::default());
            break;
        }
        let mut offset = scroll.scroll_offset();
        let previous = offset.y;
        offset.y += 160.0;
        scroll.set_scroll_offset(offset);
        assert!(scroll.scroll_offset().y > previous);
        text.extend(owned_panel_status_painted_text(dialog));
    }
    text.join(" ")
}

#[test]
fn export_overview_keeps_the_action_visible_and_discloses_technical_controls_on_demand() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let mut state = AppState::new();
    state.test_set_sequence(Some(Sequence::new("Deliverable")));
    state.set_export_draft_output_path("review.mp4");
    for locale in [AppUiLocale::EnUs, AppUiLocale::ZhCn] {
        let localizer = Localizer::new(locale).expect("catalog");
        let mut model = ExportPanelModel::from_app_state_with_localizer(&state, &localizer);
        let mut panel =
            DetailDialog::new(DetailPage::Overview, &model, &localizer).expect("overview");
        let overview = export_dialog_text(&mut panel);
        assert!(overview.contains("Deliverable"));
        assert!(overview.contains(&localizer.text("export-open-details")));
        let replacement = localizer.text("export-replace-existing-once");
        assert!(!overview.contains(&replacement));
        let mut conflict = model.clone();
        conflict.can_replace_output = true;
        let mut blocked =
            DetailDialog::new(DetailPage::Overview, &conflict, &localizer).expect("rejected path");
        assert!(export_dialog_text(&mut blocked).contains(&replacement));
        assert!(!overview.contains(&localizer.text("export-queue-title")));
        if locale == AppUiLocale::EnUs {
            let labels: Vec<_> = model
                .presets
                .iter()
                .map(|preset| preset.label.replace(['\u{2068}', '\u{2069}'], ""))
                .collect();
            for expected in ["HEVC Main 10 · Match sequence", "PNG 16-bit sequence"] {
                assert!(labels.iter().any(|label| label == expected), "{labels:?}");
            }
        }
        let mut no_path = model.clone();
        no_path.output_path.clear();
        no_path.can_replace_output = false;
        let mut empty =
            DetailDialog::new(DetailPage::Overview, &no_path, &localizer).expect("overview");
        assert!(!export_dialog_text(&mut empty)
            .contains(&localizer.text("export-replace-existing-once")));
        for hidden in [
            "export-video-codec",
            "export-bit-depth",
            "export-import-anc",
            "export-no-jobs",
            "export-clear-finished",
        ] {
            assert!(
                !overview.contains(&localizer.text(hidden)),
                "{hidden}: {overview}"
            );
        }
        for (width, height) in [(320.0, 240.0), (673.0, 575.0)] {
            panel.layout(Rect::new(0.0, 0.0, width, height));
            let primary = panel.child(2).expect("queue button");
            let rect = primary.accessibility_bounds().expect("button bounds");
            assert!(rect.x >= 0.0 && rect.x + rect.width <= width);
            assert!(
                rect.y > height * 0.6 && rect.y + rect.height <= height,
                "{rect:?}"
            );
            assert!(!primary.accessibility().expect("button").state.disabled);
        }
        for (page, visible, hidden) in [
            (
                DetailPage::Format,
                "export-video-codec",
                "export-import-anc",
            ),
            (DetailPage::Color, "export-bit-depth", "export-video-codec"),
            (DetailPage::Delivery, "export-import-anc", "export-remove"),
        ] {
            let mut dialog = DetailDialog::new(page, &model, &localizer).expect("settings");
            let text = export_dialog_text(&mut dialog);
            assert!(text.contains(&localizer.text(visible)), "{visible}: {text}");
            assert!(!text.contains(&localizer.text(hidden)), "{hidden}: {text}");
        }
        model.delivery_error = Some("Invalid delivery".into());
        let mut panel =
            DetailDialog::new(DetailPage::Overview, &model, &localizer).expect("overview");
        let text = export_dialog_text(&mut panel);
        assert!(text.contains("Invalid delivery"), "{text}");
        let primary = panel.child(2).expect("queue button");
        assert!(primary.accessibility().expect("button").state.disabled);
    }
}

#[test]
fn export_path_enables_the_first_click_without_committing_every_keystroke() {
    fn input_id(widget: &dyn Widget) -> Option<WidgetId> {
        if widget.as_any().is_some_and(|w| w.is::<TextInput>()) {
            return Some(widget.id());
        }
        (0..widget.child_count()).find_map(|i| input_id(widget.child(i)?))
    }
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let localizer = chinese_localizer();
    let mut state = AppState::new();
    state.test_set_sequence(Some(Sequence::new("Review")));
    state.set_status_hint(
        AppMessage::new("status-export-failed").with_text("reason", "old job"),
        true,
    );
    let model = ExportPanelModel::from_app_state_with_localizer(&state, &localizer);
    assert!(!model.form_error());
    let dialog = DetailDialog::new(DetailPage::Overview, &model, &localizer).expect("draft");
    let mut panel = crate::app_ui::modal::ShellModal::PanelDetails(Box::new(dialog));
    panel.layout(Rect::new(0.0, 0.0, 750.0, 550.0));
    let path = input_id(&panel).expect("destination");
    let mut router = EventRouter::new(panel.id());
    let actions = RefCell::new(Vec::new());
    let dispatch = |action| actions.borrow_mut().push(action);
    assert!(router.focus_widget(&mut WidgetTreeView::new(&mut panel), path, &dispatch));
    for (event, disabled) in [
        (UiEvent::TextInput(" ".into()), true),
        (UiEvent::ImePreedit("film".into()), true),
        (UiEvent::ImeCommit("电影".into()), false),
        (
            UiEvent::KeyDown { key: KeyCode::Escape, modifiers: Modifiers::none() },
            true,
        ),
    ] {
        router.route(event, &mut WidgetTreeView::new(&mut panel), &dispatch);
        let submit = panel.child(2).expect("submit").accessibility().expect("button");
        assert_eq!(
            submit.state.disabled,
            disabled,
            "focus: {:?}",
            router.focused()
        );
    }
    assert!(router.focus_widget(&mut WidgetTreeView::new(&mut panel), path, &dispatch));
    router.route(
        UiEvent::TextInput("Review.mp4".into()),
        &mut WidgetTreeView::new(&mut panel),
        &dispatch,
    );
    assert!(!panel.child(2).expect("submit").accessibility().expect("button").state.disabled);
    assert!(actions.borrow().is_empty());
    let rect = panel.child(2).expect("submit").accessibility_bounds().expect("bounds");
    let position = Point::new(rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
    let button = MouseButton::Left;
    let modifiers = Modifiers::none();
    for event in [
        UiEvent::MouseDown { position, button, modifiers },
        UiEvent::MouseUp { position, button, modifiers },
    ] {
        router.route(event, &mut WidgetTreeView::new(&mut panel), &dispatch);
    }
    assert_eq!(
        *actions.borrow(),
        vec![
            export_edit_draft_action(ExportDraftEdit::OutputPath("Review.mp4".into())),
            crate::app::ui_actions::export_enqueue_draft_action(),
        ]
    );
}

#[test]
fn export_queue_preserves_live_editors_and_discloses_diagnostics_separately() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let localizer = chinese_localizer();
    let mut state = AppState::new();
    state.test_set_sequence(Some(Sequence::new("Sequence")));
    let mut model = ExportPanelModel::from_app_state_with_localizer(&state, &localizer);
    let id = JobId::new();
    let empty = model.clone();
    let mut queue = DetailDialog::new(DetailPage::Overview, &empty, &localizer).expect("draft");
    model.queue_count = 1;
    model.jobs.push(ExportJobModel {
        id,
        title: "review.mp4".into(),
        output_path: "deliverables/review.mp4".into(),
        status: "Rendering".into(),
        color_diagnostics: Some("Color diagnostics".into()),
        broadcast_qc: Some("Broadcast QC".into()),
        progress_percent: 56,
        can_cancel: true,
        can_retry: false,
        state: JobStatus::Running { phase: ExportProgressPhase::Rendering },
    });
    let mut overview =
        DetailDialog::new(DetailPage::Overview, &model, &localizer).expect("overview");
    let mut dialog = DetailDialog::new(DetailPage::Job(id), &model, &localizer).expect("job");
    let summary = export_dialog_text(&mut overview);
    assert!(queue.refresh(&empty, &model, &localizer));
    let form_id = |view: &DetailDialog| {
        view.child(view.child_count() - 2).expect("scroll").child(0).expect("form").id()
    };
    let queue_id = form_id(&queue);
    let initial = export_dialog_text(&mut queue);
    assert!(
        initial.contains("review.mp4") && initial.contains("56%"),
        "{initial}"
    );
    assert!(!initial.contains(&localizer.text("export-open-details")));
    assert!(!summary.contains("review.mp4"));
    let original = form_id(&overview);
    let mut progressed = model.clone();
    progressed.jobs[0].progress_percent = 73;
    assert!(overview.refresh(&model, &progressed, &localizer));
    assert_eq!(form_id(&overview), original);
    let link = export_dialog_text(&mut overview);
    assert!(
        link.contains(&localizer.format_text("export-queue-progress", "percent", "73")),
        "{link}"
    );
    assert!(queue.refresh_queue(&model.jobs, &progressed, &localizer));
    assert_eq!(form_id(&queue), queue_id);
    let current = export_dialog_text(&mut queue);
    assert!(
        current.contains("73%") && !current.contains("56%"),
        "{current}"
    );
    let details = export_dialog_text(&mut dialog);
    for value in ["Broadcast QC", "deliverables/review.mp4"] {
        assert!(!summary.contains(value), "{summary}");
        assert!(!current.contains(value), "{current}");
        assert!(details.contains(value), "{details}");
    }
    assert!(!details.contains("Color diagnostics"));
    let mut technical =
        DetailDialog::new(DetailPage::Diagnostics(id), &model, &localizer).expect("technical");
    assert!(export_dialog_text(&mut technical).contains("Color diagnostics"));
    let mut failed = model.clone();
    failed.jobs[0].state = JobStatus::Failed(ExportFailure {
        reason: ExportFailureReason::ExecutionFailed,
        detail: "Disk full".into(),
    });
    failed.jobs[0].status = "Disk full".into();
    failed.jobs[0].can_retry = true;
    failed.jobs[0].can_cancel = false;
    assert!(queue.refresh(&progressed, &failed, &localizer));
    let failure = export_dialog_text(&mut queue);
    assert!(failure.contains(&localizer.text("export-retry")));
    assert!(!failure.contains(&localizer.text("export-retry-as")));
    fn find_retry_control<'a>(widget: &'a dyn Widget, name: &str) -> Option<&'a dyn Widget> {
        if widget.accessibility().is_some_and(|node| node.name.as_deref() == Some(name)) {
            return Some(widget);
        }
        (0..widget.child_count()).find_map(|i| find_retry_control(widget.child(i)?, name))
    }
    for locale in [AppUiLocale::ZhCn, AppUiLocale::EnUs] {
        let catalog = Localizer::new(locale).expect("catalog");
        let mut list = DetailDialog::new(DetailPage::Queue, &failed, &catalog).expect("queue");
        for width in [320.0, 540.0, 1280.0] {
            list.layout(Rect::new(0.0, 0.0, width, 540.0));
            let retry = find_retry_control(&list, &catalog.text("export-retry")).expect("retry");
            let bounds = retry.accessibility_bounds().expect("retry bounds");
            assert!(
                bounds.x >= 0.0 && bounds.x + bounds.width <= width,
                "{bounds:?}"
            );
            assert!(
                bounds.width + 1.0 >= retry.measure(LayoutConstraint::LOOSE).width,
                "{locale:?} at {width}: {bounds:?}"
            );
        }
    }
    assert!(dialog.refresh(&model, &failed, &localizer));
    assert!(export_dialog_text(&mut dialog).contains(&localizer.text("export-retry-as")));
    let mut waiting = model.clone();
    waiting.jobs[0].state = JobStatus::Pending;
    waiting.jobs[0].status = localizer.text("export-job-pending");
    waiting.jobs[0].progress_percent = 0;
    assert!(queue.refresh(&failed, &waiting, &localizer));
    let pending = export_dialog_text(&mut queue);
    assert!(
        pending.contains(&localizer.text("export-job-pending")) && !pending.contains("0%"),
        "{pending}"
    );
    let mut cleared = model.clone();
    cleared.jobs.clear();
    cleared.queue_count = 0;
    assert!(!dialog.refresh(&model, &cleared, &localizer));
    assert!(queue.refresh(&waiting, &cleared, &localizer));
    assert!(export_dialog_text(&mut queue).contains(&localizer.text("export-open-details")));
}

#[test]
fn mixer_discloses_only_the_requested_channels_routes() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let mut state = AppState::new();
    state.test_set_sequence(Some(Sequence::new("Mix")));
    let localizer = chinese_localizer();
    let mut model = AudioMixerPanelModel::from_app_state(&state, &localizer);
    let bounds = Rect::new(0.0, 0.0, 720.0, 1600.0);
    let overview =
        panel_text_in_bounds(&mut audio_mixer_panel(&model, &localizer), bounds).join(" ");
    assert!(overview.contains(&localizer.text("mixer-routing-details")));
    assert!(!overview.contains(&localizer.text("mixer-pass-signal")));
    model.expanded = Some(model.channels[0].owner);
    let expanded =
        panel_text_in_bounds(&mut audio_mixer_panel(&model, &localizer), bounds).join(" ");
    assert_eq!(
        expanded.matches(&localizer.text("mixer-pass-signal")).count(),
        model.channels[0].outbound_routes.len()
    );
}

#[test]
fn export_panel_model_reads_app_export_draft() {
    let mut state = AppState::new();
    let sequence = Sequence::new("Deliverable");
    let sequence_id = sequence.id;
    state.test_set_sequence(Some(sequence));
    state.set_export_draft_builtin_preset(BuiltinExportPreset::HevcMain10Aac);
    state.set_export_draft_sequence_id(Some(sequence_id));
    state.set_export_draft_range(TimelineExportRange::EntireSequence);
    state.set_export_draft_output_path("E:/renders/deliverable.mp4");
    state.set_status_hint(
        AppMessage::new("status-opaque-detail").with_text("detail", "Ready to export"),
        false,
    );

    let model = ExportPanelModel::from_app_state(&state);

    assert_eq!(model.selected_preset_idx, 1);
    assert_eq!(model.selected_sequence_id, Some(sequence_id));
    assert_eq!(model.range, TimelineExportRange::EntireSequence);
    assert_eq!(model.output_path, "E:/renders/deliverable.mp4");
    assert_eq!(model.sequences.len(), 1);
    assert_eq!(model.sequences[0].name, "Deliverable");
    assert!(model.can_select_range());
    assert!(model.can_choose_output());
    assert!(model.can_enqueue());
    assert_eq!(model.readiness_status(), "Ready to export");
    let payload = model.enqueue_request().expect("enqueue request");
    assert_eq!(payload.sequence_id, Some(sequence_id));
    assert_eq!(payload.range, TimelineExportRange::EntireSequence);
    assert_eq!(
        payload.output_path,
        std::path::PathBuf::from("E:/renders/deliverable.mp4")
    );
    assert_eq!(payload.preset, BuiltinExportPreset::HevcMain10Aac.preset());
    assert!(!model.preset_customized);
}

#[test]
fn export_projection_uses_locale_without_changing_authoring_state() {
    let mut state = AppState::new();
    let sequence = Sequence::new("Delivery");
    let sequence_id = sequence.id;
    state.test_set_sequence(Some(sequence));
    state.set_export_draft_sequence_id(Some(sequence_id));
    let english = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
    let chinese = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");

    let en_model = ExportPanelModel::from_app_state_with_localizer(&state, &english);
    let zh_model = ExportPanelModel::from_app_state_with_localizer(&state, &chinese);
    assert_eq!(
        en_model.readiness_status(),
        "Choose an output path to add this job to the queue"
    );
    assert_eq!(zh_model.readiness_status(), "选择输出路径后即可加入队列");
    assert_eq!(en_model.dynamic_hdr.intent_label, "Omit Dynamic HDR");
    assert_eq!(zh_model.dynamic_hdr.intent_label, "省略 Dynamic HDR");
    assert_eq!(en_model.selected_sequence_id, zh_model.selected_sequence_id);
    assert_eq!(en_model.preset, zh_model.preset);
}

#[test]
fn export_image_sequence_summary_names_the_selected_format_in_both_locales() {
    let chinese = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
    let english = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
    let preset = ExportPreset::open_exr_half_sequence();

    let zh_summary = export_preset_summary(Some(&preset), &chinese);
    let en_summary = export_preset_summary(Some(&preset), &english);
    assert!(zh_summary.contains("OpenEXR Half"));
    assert!(en_summary.contains("OpenEXR Half"));
    assert!(!zh_summary.contains("PNG"));
    assert!(!en_summary.contains("PNG"));
    assert!(!zh_summary.contains("sRGB"));
    assert!(!en_summary.contains("sRGB"));
    let stems_summary = export_preset_summary(Some(&ExportPreset::audio_stems_pcm24()), &english);
    assert!(stems_summary.contains("Program Output stems"));
    assert!(!stems_summary.contains("image sequence"));
    assert_eq!(
        export_range_label(TimelineExportRange::EntireSequence, &english),
        "Entire sequence"
    );
    assert_eq!(
        export_range_label(TimelineExportRange::EntireSequence, &chinese),
        "整个序列"
    );
}

#[test]
fn export_ancillary_import_freezes_selection_and_preflights_format_and_range() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("ANC delivery");
    sequence.settings.frame_rate = Rational::new(60000, 1001);
    let sequence_id = sequence.id;
    state.test_set_sequence(Some(sequence));
    state.set_export_draft_builtin_preset(BuiltinExportPreset::As11X9NabaHd);
    state.set_export_draft_sequence_id(Some(sequence_id));
    state.set_export_draft_range(TimelineExportRange::EntireSequence);
    state.set_export_draft_output_path("E:/renders/ancillary.mxf");
    let work = tempfile::tempdir().expect("work");
    let path = work.path().join("canonical.json");
    let program = mondrian_broadcast::FrozenAncillaryProgram::new(
        mondrian_core::TimelineTime::ZERO,
        Rational::new(60000, 1001),
        1,
        vec![],
    )
    .expect("program");
    std::fs::write(&path, serde_json::to_vec(&program).expect("JSON")).expect("file");
    state
        .dispatch_action(export_edit_draft_action(ExportDraftEdit::ImportAncillary(
            path.clone(),
        )))
        .expect("typed import");
    let model = ExportPanelModel::from_app_state(&state);
    assert!(
        model.ancillary_error.is_none(),
        "{:?}",
        model.ancillary_error
    );
    assert!(model.can_enqueue());
    assert!(state.can_enqueue_export_draft());
    assert_eq!(
        model.enqueue_request().expect("request").frozen_ancillary,
        Some(program)
    );
    std::fs::write(&path, b"{}").expect("later source edit");
    assert!(state.import_export_draft_ancillary(path.clone()).is_err());
    assert_eq!(
        state
            .export_draft
            .ancillary
            .as_ref()
            .expect("retained owner")
            .program
            .frame_count(),
        1
    );
    state.set_export_draft_builtin_preset(BuiltinExportPreset::H264AacSdr1080p);
    let unsupported = ExportPanelModel::from_app_state(&state);
    assert!(unsupported.ancillary_error.is_some());
    assert!(!unsupported.can_enqueue());
    assert!(unsupported.enqueue_request().is_none());
    assert!(!state.can_enqueue_export_draft());
    state.set_export_draft_builtin_preset(BuiltinExportPreset::As11X9NabaHd);
    let mismatch = mondrian_broadcast::FrozenAncillaryProgram::new(
        mondrian_core::TimelineTime::ZERO,
        Rational::new(60000, 1001),
        2,
        vec![],
    )
    .expect("mismatch");
    std::fs::write(&path, serde_json::to_vec(&mismatch).expect("JSON")).expect("file");
    state.import_export_draft_ancillary(path).expect("valid structure");
    assert!(!ExportPanelModel::from_app_state(&state).can_enqueue());
    state
        .dispatch_action(export_edit_draft_action(ExportDraftEdit::ClearAncillary))
        .expect("typed clear");
    assert!(state.export_draft.ancillary.is_none());
    assert!(ExportPanelModel::from_app_state(&state).can_enqueue());
}

#[test]
fn export_scc_import_uses_typed_draft_action_and_freezes_caption_transport() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("Caption import");
    sequence.settings.frame_rate = Rational::new(60000, 1001);
    let sequence_id = sequence.id;
    state.test_set_sequence(Some(sequence));
    state.set_export_draft_sequence_id(Some(sequence_id));
    state.set_export_draft_range(TimelineExportRange::EntireSequence);
    state.set_export_draft_output_path("E:/renders/caption.mxf");
    let work = tempfile::tempdir().expect("work");
    let path = work.path().join("caption.scc");
    std::fs::write(&path, b"Scenarist_SCC V1.0\n00:00:00:00\t9420").expect("SCC");
    state.set_export_draft_builtin_preset(BuiltinExportPreset::H264AacSdr1080p);
    assert!(state
        .dispatch_action(export_edit_draft_action(ExportDraftEdit::ImportAncillary(
            path.clone()
        )))
        .is_err());
    assert!(state.export_draft.ancillary.is_none());
    state.set_export_draft_builtin_preset(BuiltinExportPreset::As11X9NabaHd);
    state
        .dispatch_action(export_edit_draft_action(ExportDraftEdit::ImportAncillary(
            path.clone(),
        )))
        .expect("typed SCC import");
    let model = ExportPanelModel::from_app_state(&state);
    assert!(model.can_enqueue());
    let program = model
        .enqueue_request()
        .expect("request")
        .frozen_ancillary
        .expect("frozen program");
    assert_eq!(
        program.caption_source().expect("format").source_format,
        mondrian_broadcast::CaptionSourceFormat::ScenaristSccV1
    );
    assert_eq!(
        program.caption_source().expect("channels").cea608_channels,
        1
    );
    assert_eq!(
        program.frame(0).expect("frame").packets()[0].validation,
        mondrian_broadcast::AncillaryValidationLevel::Transport
    );
    std::fs::write(&path, b"Scenarist_SCC V1.0\n00:00:00:00\t1420").expect("bad parity");
    assert!(state.import_export_draft_ancillary(path).is_err());
    assert_eq!(
        state.export_draft.ancillary.as_ref().expect("retained").program.as_ref(),
        &program
    );
    let cdp_path = work.path().join("caption.cdp");
    std::fs::write(
        &cdp_path,
        program.frame(0).expect("frame").packets()[0]
            .packet
            .payload_bytes()
            .expect("actual CDP bytes"),
    )
    .expect("CDP");
    state
        .dispatch_action(export_edit_draft_action(ExportDraftEdit::ImportAncillary(
            cdp_path,
        )))
        .expect("typed CDP import");
    assert_eq!(
        state
            .export_draft
            .ancillary
            .as_ref()
            .expect("selection")
            .program
            .caption_source()
            .expect("format")
            .source_format,
        mondrian_broadcast::CaptionSourceFormat::RawCdpSt334_2_2015
    );
    state
        .dispatch_action(export_edit_draft_action(ExportDraftEdit::ClearAncillary))
        .expect("clear");
    assert!(state.export_draft.ancillary.is_none());
}

#[test]
fn export_codec_menu_exposes_the_complete_professional_mezzanine_matrix() {
    let items = export_video_codec_items(&ExportPreset::h264_aac_sdr_1080p());
    let labels = items.iter().map(|item| item.label.as_str()).collect::<Vec<_>>();
    for expected in [
        "DNxHR LB",
        "DNxHR SQ",
        "DNxHR HQ",
        "DNxHR HQX",
        "DNxHR 444 RGB",
        "AVC-Intra Class 100",
        "AVC-Intra Class 200",
        "Uncompressed YUV 4:2:2 8-bit (2vuy)",
        "Uncompressed YUV 4:2:2 10-bit (v210)",
        "Uncompressed RGB 8-bit",
        "Uncompressed RGB 10-bit (r210)",
    ] {
        assert!(
            labels.contains(&expected),
            "missing codec menu item: {expected}"
        );
    }

    let presets = builtin_export_presets();
    for expected in [
        BuiltinExportPreset::DnxHrHqx,
        BuiltinExportPreset::AvcIntra100,
        BuiltinExportPreset::UncompressedV210,
        BuiltinExportPreset::UncompressedR210,
    ] {
        assert!(presets.iter().any(|preset| preset.id == expected));
    }
}

#[test]
fn export_panel_validates_the_materialized_signal_draft_and_submits_it_exactly() {
    let mut state = AppState::new();
    let sequence = Sequence::new("Deliverable");
    let sequence_id = sequence.id;
    state.test_set_sequence(Some(sequence));
    state.set_export_draft_builtin_preset(BuiltinExportPreset::H264AacSdr1080p);
    state.set_export_draft_sequence_id(Some(sequence_id));
    state.set_export_draft_output_path("E:/renders/deliverable.mp4");

    let mut invalid = state.export_draft.preset.clone();
    invalid.video_signal.bit_depth = ExportParameter::Explicit(DeliveryBitDepth::Ten);
    state.set_export_draft_preset(invalid);
    let blocked = ExportPanelModel::from_app_state(&state);

    assert!(blocked.preset_customized);
    assert!(!blocked.can_enqueue());
    assert!(blocked.delivery_error.as_deref().is_some_and(|error| error.contains("位深")));

    let mut valid = state.export_draft.preset.clone();
    valid.video_signal.bit_depth = ExportParameter::Explicit(DeliveryBitDepth::Eight);
    state.set_export_draft_preset(valid.clone());
    let ready = ExportPanelModel::from_app_state(&state);
    let payload = ready.enqueue_request().expect("valid edited preset");

    assert!(!ready.preset_customized);
    assert_eq!(payload.preset, valid);
}

#[test]
fn export_color_target_modes_expose_only_semantically_valid_spaces() {
    let media_preset = ExportPreset::h264_aac_sdr_1080p();
    let rendering = export_color_target_spaces(ExportColorTargetMode::RenderingView, &media_preset);
    assert!(rendering.contains(&ColorSpace::Rec709));
    assert!(rendering.contains(&ColorSpace::Rec2100Hlg));
    assert!(rendering.contains(&ColorSpace::Rec2100Pq));
    assert!(!rendering.contains(&ColorSpace::AppleLogBt2020));
    assert!(!rendering.contains(&ColorSpace::LinearRec709));

    let colorimetric =
        export_color_target_spaces(ExportColorTargetMode::Colorimetric, &media_preset);
    assert!(colorimetric.contains(&ColorSpace::Rec709));
    assert!(colorimetric.contains(&ColorSpace::AppleLogBt2020));
    assert!(!colorimetric.contains(&ColorSpace::LinearRec709));
    assert!(!colorimetric.contains(&ColorSpace::Aces2065_1));

    let image_master = export_color_target_spaces(
        ExportColorTargetMode::Colorimetric,
        &ExportPreset::open_exr_float_sequence(),
    );
    assert!(image_master.contains(&ColorSpace::LinearRec709));
    assert!(image_master.contains(&ColorSpace::Aces2065_1));
    assert!(image_master.contains(&ColorSpace::AcesCg));
}

#[test]
fn export_color_target_mode_change_preserves_only_legal_endpoints() {
    assert_eq!(
        export_color_target_with_mode(
            ExportColorTarget::Colorimetric(ColorSpace::Rec2100Pq),
            ExportColorTargetMode::RenderingView,
        ),
        ExportColorTarget::RenderingView(ColorSpace::Rec2100Pq)
    );
    assert_eq!(
        export_color_target_with_mode(
            ExportColorTarget::Colorimetric(ColorSpace::AppleLogBt2020),
            ExportColorTargetMode::RenderingView,
        ),
        ExportColorTarget::RenderingView(ColorSpace::Rec709)
    );
    assert_eq!(
        export_color_target_with_mode(
            ExportColorTarget::FollowSequence,
            ExportColorTargetMode::Colorimetric,
        ),
        ExportColorTarget::Colorimetric(ColorSpace::Rec709)
    );
}

#[test]
fn export_summary_offers_an_alpha_route_without_changing_the_preset() {
    let english = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
    let chinese = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
    let mut preset = ExportPreset::prores_4444_alpha();
    let alpha = export_compact_summary(&preset, &english);
    assert!(alpha.contains("ProRes 4444"));
    assert_eq!(alpha.contains("16-bit PNG"), !cfg!(target_os = "macos"));
    assert_eq!(
        export_compact_summary(&preset, &chinese).contains("16 位 PNG"),
        !cfg!(target_os = "macos")
    );
    assert_eq!(preset, ExportPreset::prores_4444_alpha());
    preset.alpha_mode = ExportAlphaMode::FlattenBlack;
    assert_eq!(
        export_compact_summary(&preset, &english).contains("422 HQ"),
        !cfg!(target_os = "macos")
    );
    assert!(
        !export_compact_summary(&ExportPreset::hevc_main10_aac(), &english).contains("unavailable")
    );
}

#[test]
fn export_panel_submits_an_explicit_log_target_without_mutating_the_sequence() {
    let mut state = AppState::new();
    let sequence = Sequence::new("Log Deliverable");
    let sequence_id = sequence.id;
    let program_output = sequence.settings.color.program_output.clone();
    state.test_set_sequence(Some(sequence));
    state.set_export_draft_sequence_id(Some(sequence_id));
    state.set_export_draft_output_path("E:/renders/log.mov");

    let mut preset = ExportPreset::prores_4444_alpha();
    preset.alpha_mode = ExportAlphaMode::FlattenBlack;
    preset.color_target = ExportColorTarget::Colorimetric(ColorSpace::AppleLogBt2020);
    state.set_export_draft_preset(preset.clone());

    let model = ExportPanelModel::from_app_state(&state);
    let payload = model.enqueue_request().expect("valid explicit log target");

    assert_eq!(payload.preset, preset);
    assert_eq!(
        state.active_sequence().expect("active sequence").settings.color.program_output,
        program_output
    );
}

#[test]
fn export_panel_model_does_not_build_enqueue_request_when_disabled() {
    let mut state = AppState::new();
    let sequence = Sequence::new("Deliverable");
    let sequence_id = sequence.id;
    state.test_set_sequence(Some(sequence));
    state.set_export_draft_sequence_id(Some(sequence_id));
    state.set_export_draft_output_path("   ");

    let model = ExportPanelModel::from_app_state(&state);

    assert!(!model.can_enqueue());
    assert!(model.can_select_range());
    assert!(model.can_choose_output());
    assert_eq!(model.readiness_status(), "选择输出路径后即可加入队列");
    assert!(model.enqueue_request().is_none());
}

#[test]
fn export_panel_rejects_incompatible_delivery_before_building_an_action() {
    let mut state = AppState::default();
    let mut sequence = Sequence::new("HDR Deliverable");
    sequence.settings.color.program_output.color_space = ColorSpace::Rec2100Pq;
    let sequence_id = sequence.id;
    state.test_set_sequence(Some(sequence));
    state.set_export_draft_builtin_preset(BuiltinExportPreset::H264AacSdr1080p);
    let mut incompatible = state.export_draft.preset.clone();
    incompatible.color_target = ExportColorTarget::RenderingView(ColorSpace::Rec2100Pq);
    state.set_export_draft_preset(incompatible);
    state.set_export_draft_sequence_id(Some(sequence_id));
    state.set_export_draft_output_path("E:/renders/hdr.mp4");
    state.set_status_hint(
        AppMessage::new("status-opaque-detail")
            .with_text("detail", "stale success must not hide the blocker"),
        false,
    );

    let model = ExportPanelModel::from_app_state(&state);

    assert!(!model.can_enqueue());
    assert!(model.enqueue_request().is_none());
    assert!(model.delivery_error.as_deref().is_some_and(|error| error.contains("HDR")));
    assert!(model.readiness_status().starts_with("交付设置不兼容："));
}

#[test]
fn export_panel_preserves_professional_metadata_and_reports_the_physical_artifact() {
    let mut state = AppState::new();
    let sequence = Sequence::new("IMF Deliverable");
    let sequence_id = sequence.id;
    state.test_set_sequence(Some(sequence));
    state.set_export_draft_builtin_preset(BuiltinExportPreset::ImfAppProResRdd45);
    state.set_export_draft_sequence_id(Some(sequence_id));
    state.set_export_draft_output_path("E:/renders/master.imf");
    let preset = state.export_draft.preset.clone();

    let action = export_professional_metadata_action(
        preset,
        ProfessionalMetadataField::Title,
        "Festival Master",
    );
    let ProductAction::Export(ExportProductAction::EditDraft(edit)) =
        ProductAction::decode_external(&action)
            .expect("valid export metadata payload")
            .expect("recognized export metadata action")
    else {
        panic!("expected export draft edit");
    };
    let ExportDraftEdit::Preset(updated) = *edit else {
        panic!("expected materialized preset edit");
    };
    assert_eq!(
        updated.professional_delivery().expect("professional output").metadata.title,
        "Festival Master"
    );

    let model = ExportPanelModel::from_app_state(&state);
    assert!(model.can_enqueue());
    let english = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
    let summary = export_preset_summary(Some(&model.preset), &english);
    assert!(summary.contains("IMF RDD 45"));
    assert!(summary.contains("ProRes 422 HQ 10-bit 4:2:2"));
    assert!(summary.contains("PCM 24-bit 48 kHz stereo"));
    assert!(summary.contains("directory package"));
    assert_eq!(
        export_default_file_name(Some(&model.preset)),
        "mondrian-export.imf"
    );
}

#[test]
fn export_panel_model_disables_sequence_scoped_controls_without_sequences() {
    let state = AppState::new();

    let model = ExportPanelModel::from_app_state(&state);

    assert!(model.sequences.is_empty());
    assert_eq!(model.selected_sequence_id, None);
    assert!(!model.can_select_range());
    assert!(!model.can_choose_output());
    assert!(!model.can_enqueue());
    assert_eq!(model.readiness_status(), "导出前请打开或选择序列");
    assert!(model.enqueue_request().is_none());
}

#[test]
fn export_panel_formats_structured_queue_status_and_diagnostics() {
    let mut input_counts = mondrian_timeline::sequence::InputColorResolutionSourceCounts::default();
    input_counts.record(mondrian_timeline::sequence::InputColorResolutionSource::DetectedMetadata);
    input_counts.record(mondrian_timeline::sequence::InputColorResolutionSource::Override);
    let mut diagnostics = ExportJobColorDiagnostics::default();
    diagnostics.record_frame_diagnostics(
        input_counts,
        mondrian_renderer::color::RenderColorStageDiagnostics {
            total_stages: 2,
            cpu_input_stages: 1,
            cpu_output_stages: 1,
            gpu_blockers: 1,
            gpu_blocker_breakdown: mondrian_renderer::color::RenderColorStageGpuBlockerBreakdown {
                render_pipeline_not_prepared: 1,
                ..mondrian_renderer::color::RenderColorStageGpuBlockerBreakdown::default()
            },
            stage_pixels: 960 * 540 * 2,
            ..mondrian_renderer::color::RenderColorStageDiagnostics::default()
        },
        mondrian_renderer::TimelineCompositeDiagnostics {
            elements: 2,
            float_linear_composites: 1,
            ..mondrian_renderer::TimelineCompositeDiagnostics::default()
        },
    );
    diagnostics.record_asset_issue_summary(VideoColorDiagnosticIssueAggregate {
        diagnostics: 2,
        diagnostics_with_warnings: 2,
        missing_cicp_tags: 1,
        unsupported_cicp_tags: 0,
        decoder_unavailable: 1,
        ..VideoColorDiagnosticIssueAggregate::default()
    });
    let legacy_summary = diagnostics.composite_color_path_summary();
    assert_eq!(legacy_summary.float_linear_composites, 1);
    assert_eq!(legacy_summary.legacy_rgba8_composites, 0);
    let progress = ExportProgress {
        phase: ExportProgressPhase::Encoding,
        fraction: 0.82,
        detail: ExportProgressDetail::None,
    };
    let localizer = Localizer::new(AppUiLocale::EnUs).expect("bundled English catalog");
    assert_eq!(
        export_job_status_label(
            &JobStatus::Running { phase: ExportProgressPhase::Encoding },
            progress,
            &localizer,
        ),
        "Encoding"
    );
    assert_eq!(
        export_job_status_label(
            &JobStatus::Running { phase: ExportProgressPhase::Packaging },
            ExportProgress {
                phase: ExportProgressPhase::Packaging,
                fraction: 0.9,
                detail: ExportProgressDetail::None,
            },
            &localizer,
        ),
        "Packaging"
    );
    assert_eq!(
        export_job_status_label(
            &JobStatus::Failed(ExportFailure {
                reason: ExportFailureReason::ExecutionFailed,
                detail: "disk full".to_owned(),
            }),
            progress,
            &localizer,
        ),
        "Failed: \u{2068}disk full\u{2069}"
    );
    let color_diagnostics = export_job_color_diagnostics_label(diagnostics, &localizer)
        .expect("encoding color diagnostics")
        .replace(['\u{2068}', '\u{2069}'], "");
    assert_eq!(
        color_diagnostics.lines().collect::<Vec<_>>(),
        [
            "Color checks · Warning",
            "Frames checked · 1",
            "Review source color metadata",
            "Some GPU color stages were unavailable",
        ]
    );
    let chinese = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
    let chinese_diagnostics = export_job_color_diagnostics_label(diagnostics, &chinese)
        .expect("Chinese diagnostic summary");
    assert!(chinese_diagnostics.contains("色彩检查"));
    assert!(chinese_diagnostics.contains("请核对素材的色彩元数据"));
    assert!(chinese_diagnostics.contains("部分 GPU 色彩处理不可用"));
    assert!(!chinese_diagnostics.contains("asset_color_diagnostics_warning"));

    let report = diagnostics.health_report("qualification").expect("technical evidence");
    assert_eq!(report.summary.detected_metadata, 1);
    assert_eq!(report.summary.override_count, 1);
    assert_eq!(report.summary.asset_issue_summary.missing_cicp_tags, 1);
    assert_eq!(report.summary.asset_issue_summary.decoder_unavailable, 1);
    assert_eq!(
        report.summary.gpu_blocker_breakdown.render_pipeline_not_prepared,
        1
    );
    assert!(report
        .root_causes
        .iter()
        .any(|root| root.code == "asset_color_diagnostics_warning"));
    assert!(report
        .root_causes
        .iter()
        .any(|root| root.code == "export_gpu_color_stage_blocked"));
    assert!(report
        .actions
        .iter()
        .any(|action| action.code == "inspect_asset_color_warning_evidence"));

    let mut transferred = ExportJobColorDiagnostics::default();
    transferred.record_frame_diagnostics(
        Default::default(),
        mondrian_renderer::color::RenderColorStageDiagnostics {
            total_stages: 3,
            gpu_color_stages: 1,
            upload_stages: 1,
            readback_stages: 1,
            ..Default::default()
        },
        mondrian_renderer::TimelineCompositeDiagnostics {
            elements: 1,
            float_linear_composites: 1,
            ..Default::default()
        },
    );
    let transferred_label = export_job_color_diagnostics_label(transferred, &localizer)
        .expect("transfer-only diagnostics")
        .replace(['\u{2068}', '\u{2069}'], "");
    assert_eq!(
        transferred_label.lines().collect::<Vec<_>>(),
        [
            "Color checks · Passed",
            "Frames checked · 1",
            "GPU processing used data transfers"
        ]
    );
    let report = transferred.health_report("qualification").expect("strict technical evidence");
    assert_eq!(
        report.verdict,
        mondrian_export::ExportColorHealthVerdict::Fail
    );
    assert!(report
        .root_causes
        .iter()
        .any(|root| root.code == "export_transfer_stage_present"));
    transferred.gpu_output_cpu_fallbacks = 1;
    let fallback = export_job_color_diagnostics_label(transferred, &chinese).expect("fallback");
    assert!(fallback.contains("部分帧已改由 CPU 处理"));
    assert!(!fallback.contains("GPU 处理包含数据传输"));

    let broadcast_qc = export_job_broadcast_qc_label(
        Some(&mondrian_broadcast::BroadcastQcReport {
            schema_version: 1,
            profile_id: "network-x".to_owned(),
            profile_edition: "2026-01".to_owned(),
            profile_fingerprint: [1; 32],
            verdict: mondrian_broadcast::BroadcastQcVerdict::Warn,
            complete: true,
            analyzed_frames: 240,
            first_frame: Some(100),
            last_frame: Some(339),
            finding_count: 2,
            findings: Vec::new(),
            overflow_count: 0,
            obligations: vec![mondrian_broadcast::BroadcastQcObligation {
                kind: mondrian_broadcast::BroadcastQcObligationKind::EncodedArtifactRevalidation,
                status: mondrian_broadcast::BroadcastQcRuleStatus::NotTested,
                detail: "external rescan required".to_owned(),
            }],
            evidence_sha256: [2; 32],
        }),
        &localizer,
    )
    .expect("broadcast QC summary")
    .replace(['\u{2068}', '\u{2069}'], "");
    assert!(broadcast_qc.contains("network-x@2026-01 / Warning / 240 frames (100..=339)"));
    assert!(broadcast_qc.contains("findings 2, retained 0, overflow 0 / obligations 1 / Complete"));
}

#[test]
fn app_ui_content_factory_covers_every_panel_kind() {
    let models = AppUiPanelModels::from_app_state(&AppState::new());
    let constraint = LayoutConstraint { min: Size::ZERO, max: Size::new(320.0, 240.0) };

    for kind in PanelKind::ALL {
        let widget = panel_content_for_slot(kind, &models);
        let measured = widget.measure(constraint);

        assert!(
            measured.width.is_finite(),
            "{kind:?} width should be finite"
        );
        assert!(
            measured.height.is_finite(),
            "{kind:?} height should be finite"
        );
    }
}

#[test]
fn source_frame_feedback_updates_existing_number_and_slider_controls() {
    let mut model = AppUiPanelModels::demo().viewer;
    model.source = Some(ViewerSourceModel {
        id: SequenceId::new(),
        frame: 0,
        last_frame: 100,
        available: true,
        in_label: "0".to_owned(),
        out_label: "100".to_owned(),
        target_names: Vec::new(),
        insert_enabled: false,
        overwrite_enabled: false,
    });
    let source = model.source.as_ref().unwrap();
    let frame_key = source.frame_control_key();
    let scrub_key = source.scrub_control_key();
    let mut widget = viewer_panel_content(&model, AppUiLocale::EnUs);
    fn number(root: &dyn Widget, key: &str) -> Option<(mondrian_ui_core::WidgetId, i64)> {
        if let Some(input) = root.as_any().and_then(|any| any.downcast_ref::<NumberInput<i64>>())
            && input.control_inspection_key() == Some(key)
        {
            return Some((input.id(), input.committed_value()));
        }
        (0..root.child_count()).find_map(|i| number(root.child(i)?, key))
    }
    fn slider(root: &dyn Widget, key: &str) -> Option<(mondrian_ui_core::WidgetId, f32)> {
        if let Some(slider) = root.as_any().and_then(|any| any.downcast_ref::<Slider>())
            && slider.control_inspection_state().is_some_and(|state| state.key == key)
        {
            return Some((slider.id(), slider.value()));
        }
        (0..root.child_count()).find_map(|i| slider(root.child(i)?, key))
    }
    let (number_id, value) = number(&*widget, &frame_key).unwrap();
    let (slider_id, ratio) = slider(&*widget, &scrub_key).unwrap();
    assert_eq!((value, ratio), (0, 0.0));
    model.source.as_mut().unwrap().frame = 63;
    assert!(crate::app_ui::shell::update_viewer_widgets(
        &mut *widget,
        &model,
        false,
        false
    ));
    assert_eq!(number(&*widget, &frame_key), Some((number_id, 63)));
    assert_eq!(slider(&*widget, &scrub_key), Some((slider_id, 0.63)));
}

#[test]
fn source_viewer_uses_remaining_panel_height_and_full_width() {
    let mut model = AppUiPanelModels::demo().viewer;
    model.source = Some(ViewerSourceModel {
        id: SequenceId::new(),
        frame: 0,
        last_frame: 100,
        available: true,
        in_label: "0".to_owned(),
        out_label: "100".to_owned(),
        target_names: Vec::new(),
        insert_enabled: false,
        overwrite_enabled: false,
    });
    for locale in [AppUiLocale::EnUs, AppUiLocale::ZhCn] {
        let mut panel = viewer_panel_content(&model, locale);
        for height in [300.0, 560.0] {
            let bounds = Rect::new(20.0, 40.0, 800.0, height);
            panel.layout(bounds);
            let viewer = panel.child(1).unwrap().accessibility_bounds().unwrap();
            assert_eq!(viewer.x, bounds.x);
            assert_eq!(viewer.width, bounds.width);
            assert!(viewer.height > 0.0 && viewer.y > bounds.y);
            assert!((viewer.y + viewer.height - bounds.y - bounds.height).abs() < 0.001);
        }
    }
}

#[test]
fn normalized_source_scrub_selects_bounded_integer_frames_for_long_media() {
    for last in [0, 1, i64::from(u32::MAX), i64::MAX] {
        assert_eq!(source_frame_at_scrub_ratio(last, 0.0), 0);
        assert_eq!(source_frame_at_scrub_ratio(last, 1.0), last);
        let lower = source_frame_at_scrub_ratio(last, 0.3);
        let upper = source_frame_at_scrub_ratio(last, 0.7);
        assert!(0 <= lower && lower <= upper && upper <= last);
    }
}

#[test]
fn demo_timeline_model_has_valid_frame_ranges() {
    let model = demo_timeline_model();
    let mut max_end = 0;

    for track in &model.tracks {
        assert!(!track.label.is_empty());
        for clip in &track.clips {
            assert!(clip.duration_frames > 0);
            max_end = max_end.max(clip.start_frame + clip.duration_frames);
        }
    }

    assert!(model.playhead_frame >= 0);
    assert!(model.playhead_frame <= max_end);
}

#[test]
fn empty_assets_panel_activates_import_for_its_current_folder() {
    let folder = Some("rushes".to_owned());
    let model = AssetGridModel::new("Assets", Vec::new())
        .with_filter_placeholder("Search")
        .accepts_file_drop(true)
        .with_current_folder_id(folder.clone());
    let mut grid = asset_grid(&model);
    let bounds = Rect::new(0.0, 0.0, 360.0, 240.0);
    grid.layout(bounds);
    let actions = RefCell::new(Vec::<Action>::new());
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
    let position = bounds.center();
    let down = UiEvent::MouseDown {
        position,
        button: MouseButton::Left,
        modifiers: Modifiers::none(),
    };
    let up = UiEvent::MouseUp {
        position,
        button: MouseButton::Left,
        modifiers: Modifiers::none(),
    };
    grid.event(&down, &mut ctx);
    grid.event(&up, &mut ctx);
    assert!(
        actions.borrow().is_empty(),
        "single click only focuses the browser"
    );
    grid.event(&down, &mut ctx);
    grid.event(&up, &mut ctx);
    let expected = app_shell_import_media_dialog_action_with_target(ImportMediaDialogPayload {
        folder_id: folder,
    });
    assert_eq!(actions.borrow().as_slice(), std::slice::from_ref(&expected));
    grid.event(
        &UiEvent::FocusGained { source: mondrian_ui_core::FocusSource::Keyboard },
        &mut ctx,
    );
    grid.event(
        &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
        &mut ctx,
    );
    assert_eq!(actions.borrow().as_slice(), &[expected.clone(), expected]);

    let model = AssetGridModel::new(
        "Assets",
        vec![AssetGridItem::new(
            "media",
            "Media",
            current_theme().colors.media_video,
        )],
    )
    .with_filter_placeholder("Search")
    .accepts_file_drop(true);
    let mut filtered = asset_grid(&model);
    filtered.set_filter_query("no matching item");
    filtered.layout(bounds);
    filtered.event(&down, &mut ctx);
    filtered.event(&up, &mut ctx);
    filtered.event(&down, &mut ctx);
    filtered.event(&up, &mut ctx);
    assert_eq!(
        actions.borrow().len(),
        2,
        "filtered results must never open import"
    );
}

#[test]
fn assets_panel_file_drop_dispatches_import_files_action_for_current_folder() {
    let model = AssetGridModel::new(
        "Assets",
        vec![AssetGridItem::new(
            "drop-target",
            "Drop target",
            current_theme().colors.media_video,
        )
        .with_subtitle("Project library")],
    )
    .accepts_file_drop(true)
    .with_current_folder_id(Some("rushes".to_owned()));
    let mut grid = asset_grid(&model);
    grid.layout(Rect::new(0.0, 0.0, 320.0, 180.0));
    let actions = RefCell::new(Vec::<Action>::new());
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
    let path = PathBuf::from("E:/media/clip.mov");

    let result = grid.event(
        &UiEvent::Drop {
            payload: DragPayload::File(vec![path.clone()]),
            position: Point::new(24.0, 76.0),
        },
        &mut ctx,
    );

    assert_eq!(result, EventResult::Handled);
    let actions = actions.borrow();
    assert_eq!(actions.len(), 1);
    let Action::Custom { namespace, name, payload } = &actions[0] else {
        panic!("expected import-files custom action");
    };
    assert_eq!(namespace, ASSET_NAMESPACE);
    assert_eq!(name, ASSET_IMPORT_FILES);
    let payload: AssetsImportFilesPayload =
        serde_json::from_value(payload.clone()).expect("import files payload");
    assert_eq!(payload.paths, vec![path]);
    assert_eq!(payload.folder_id.as_deref(), Some("rushes"));
}

#[test]
fn assets_panel_card_drop_moves_asset_into_folder_card() {
    let asset_id = AssetId::new();
    let model = AssetGridModel::new(
        "Assets",
        vec![AssetGridItem::new(
            "folder:rushes",
            "Rushes",
            current_theme().colors.secondary,
        )],
    )
    .accepts_file_drop(true);
    let mut grid = asset_grid(&model);
    grid.layout(Rect::new(0.0, 0.0, 360.0, 240.0));
    let card = grid.card_rect_for_index(0).expect("folder card");
    let actions = RefCell::new(Vec::<Action>::new());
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

    let result = grid.event(
        &UiEvent::Drop {
            payload: DragPayload::Asset(asset_id),
            position: card.center(),
        },
        &mut ctx,
    );

    assert_eq!(result, EventResult::Handled);
    let actions = actions.borrow();
    assert_eq!(actions.len(), 1);
    let Action::Custom { namespace, name, payload } = &actions[0] else {
        panic!("expected move asset custom action");
    };
    assert_eq!(namespace, ASSET_NAMESPACE);
    assert_eq!(name, ASSET_MOVE_ENTRIES);
    let payload: AssetsMoveSelectionPayload =
        serde_json::from_value(payload.clone()).expect("move asset payload");
    assert_eq!(payload.asset_ids, vec![asset_id]);
    assert!(payload.folder_ids.is_empty());
    assert_eq!(payload.target_folder_id.as_deref(), Some("rushes"));
}

#[test]
fn assets_panel_grid_drop_moves_folder_to_current_folder() {
    let model = AssetGridModel::new("Assets", Vec::new())
        .accepts_file_drop(true)
        .with_current_folder_id(Some("parent".to_owned()));
    let mut grid = asset_grid(&model);
    grid.layout(Rect::new(0.0, 0.0, 360.0, 240.0));
    let actions = RefCell::new(Vec::<Action>::new());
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

    let result = grid.event(
        &UiEvent::Drop {
            payload: DragPayload::AssetFolder("child".to_owned()),
            position: Point::new(24.0, 96.0),
        },
        &mut ctx,
    );

    assert_eq!(result, EventResult::Handled);
    let actions = actions.borrow();
    assert_eq!(actions.len(), 1);
    let Action::Custom { namespace, name, payload } = &actions[0] else {
        panic!("expected move folder custom action");
    };
    assert_eq!(namespace, ASSET_NAMESPACE);
    assert_eq!(name, ASSET_MOVE_ENTRIES);
    let payload: AssetsMoveSelectionPayload =
        serde_json::from_value(payload.clone()).expect("move folder payload");
    assert!(payload.asset_ids.is_empty());
    assert_eq!(payload.folder_ids, vec!["child"]);
    assert_eq!(payload.target_folder_id.as_deref(), Some("parent"));
}

#[test]
fn assets_panel_card_drop_moves_asset_selection_into_folder_card() {
    let first_asset = AssetId::new();
    let second_asset = AssetId::new();
    let model = AssetGridModel::new(
        "Assets",
        vec![AssetGridItem::new(
            "folder:rushes",
            "Rushes",
            current_theme().colors.secondary,
        )],
    )
    .accepts_file_drop(true);
    let mut grid = asset_grid(&model);
    grid.layout(Rect::new(0.0, 0.0, 360.0, 240.0));
    let card = grid.card_rect_for_index(0).expect("folder card");
    let actions = RefCell::new(Vec::<Action>::new());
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

    let result = grid.event(
        &UiEvent::Drop {
            payload: DragPayload::AssetSelection {
                assets: vec![first_asset, second_asset],
                folders: vec!["rushes".to_owned(), "selects".to_owned()],
            },
            position: card.center(),
        },
        &mut ctx,
    );

    assert_eq!(result, EventResult::Handled);
    let actions = actions.borrow();
    assert_eq!(actions.len(), 1);
    let Action::Custom { namespace, name, payload } = &actions[0] else {
        panic!("expected move selection custom action");
    };
    assert_eq!(namespace, ASSET_NAMESPACE);
    assert_eq!(name, ASSET_MOVE_ENTRIES);
    let payload: AssetsMoveSelectionPayload =
        serde_json::from_value(payload.clone()).expect("move selection payload");
    assert_eq!(payload.asset_ids, vec![first_asset, second_asset]);
    assert_eq!(payload.folder_ids, vec!["selects"]);
    assert_eq!(payload.target_folder_id.as_deref(), Some("rushes"));
}

#[test]
fn assets_panel_context_menu_uses_shell_and_asset_actions() {
    let items = asset_grid_context_menu_items(None, None);

    assert_eq!(items.len(), 3);
    assert_shell_action(items[0].action(), APP_SHELL_IMPORT_MEDIA_DIALOG);
    assert!(items[1].is_separator());
    assert_eq!(items[2].label, "新建");
    // Verify submenu children
    match &items[2].kind {
        MenuItemKind::Submenu { children } => {
            assert_eq!(children.len(), 4);
            assert_assets_action(children[0].action(), ASSET_CREATE_GENERATED);
            assert_assets_action(children[1].action(), ASSET_CREATE_GENERATED);
            assert_assets_action(children[2].action(), ASSET_CREATE_FOLDER);
            assert_shell_action(children[3].action(), crate::app_ui::project_prompt::NEW);
        }
        _ => panic!("expected 新建 submenu"),
    }
}

#[test]
fn assets_panel_context_menu_creates_folders_inside_current_folder() {
    let items = asset_grid_context_menu_items(Some("rushes"), None);

    let Action::Custom { namespace, name, payload } =
        items[0].action().expect("import dialog action")
    else {
        panic!("expected import dialog custom action");
    };
    assert_eq!(namespace, APP_SHELL_NAMESPACE);
    assert_eq!(name, APP_SHELL_IMPORT_MEDIA_DIALOG);
    let payload: ImportMediaDialogPayload =
        serde_json::from_value(payload.clone()).expect("import dialog payload");
    assert_eq!(payload.folder_id.as_deref(), Some("rushes"));

    // Verify 新建 submenu children carry the folder context.
    let children = match &items[2].kind {
        MenuItemKind::Submenu { children } => children,
        _ => panic!("expected 新建 submenu"),
    };
    assert_assets_action(children[0].action(), ASSET_CREATE_GENERATED);
    assert_assets_action(children[1].action(), ASSET_CREATE_GENERATED);
    assert_assets_action(children[2].action(), ASSET_CREATE_FOLDER);
}

#[test]
fn assets_panel_context_menu_dispatches_import_from_grid_overlay() {
    let model = AssetGridModel::new(
        "Assets",
        vec![AssetGridItem::new(
            "context-target",
            "Context target",
            current_theme().colors.media_video,
        )],
    )
    .accepts_file_drop(true);
    let mut grid = asset_grid(&model);
    grid.layout(Rect::new(0.0, 0.0, 320.0, 180.0));
    let actions = RefCell::new(Vec::<Action>::new());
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

    assert_eq!(
        grid.event(
            &UiEvent::MouseDown {
                position: Point::new(24.0, 76.0),
                button: MouseButton::Right,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Handled
    );
    assert!(grid.overlay_hit_test(Point::new(640.0, 480.0)));
    assert_eq!(
        grid.event(
            &UiEvent::KeyDown { key: KeyCode::Down, modifiers: Modifiers::none() },
            &mut ctx,
        ),
        EventResult::Handled
    );
    assert_eq!(
        grid.event(
            &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
            &mut ctx,
        ),
        EventResult::Handled
    );

    assert_eq!(actions.borrow().len(), 1);
    assert_shell_action(actions.borrow().first(), APP_SHELL_IMPORT_MEDIA_DIALOG);
}

#[test]
fn assets_panel_card_context_menu_dispatches_delete_asset() {
    let root = unique_temp_dir("asset-panel-delete-menu");
    let library = AssetLibrary::open(root.clone()).expect("open asset library");
    let asset_id = library.create_solid_color_asset(Some("Temp Plate")).expect("create asset");
    let mut state = AppState::new();
    state.test_set_asset_library(Some(library));
    let model = AppUiPanelModels::from_app_state(&state).assets;
    let mut grid = asset_grid(&model);
    grid.layout(Rect::new(0.0, 0.0, 360.0, 240.0));
    let card = grid.card_rect_for_index(0).expect("asset card");
    let actions = RefCell::new(Vec::<Action>::new());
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

    assert_eq!(
        grid.event(
            &UiEvent::MouseDown {
                position: card.center(),
                button: MouseButton::Right,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Handled
    );
    for _ in 0..2 {
        assert_eq!(
            grid.event(
                &UiEvent::KeyDown { key: KeyCode::Down, modifiers: Modifiers::none() },
                &mut ctx,
            ),
            EventResult::Handled
        );
    }
    assert_eq!(
        grid.event(
            &UiEvent::MouseDown {
                position: Point::new(card.center().x + 20.0, card.center().y + 69.0),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Handled
    );

    let actions = actions.borrow();
    assert_eq!(actions.len(), 1);
    let Action::Custom { namespace, name, payload } = &actions[0] else {
        panic!("expected asset delete action");
    };
    assert_eq!(namespace, ASSET_NAMESPACE);
    assert_eq!(name, ASSET_REMOVE_ENTRIES);
    let payload: AssetsDeleteSelectionPayload =
        serde_json::from_value(payload.clone()).expect("delete payload");
    assert_eq!(payload.asset_ids, vec![asset_id]);
    assert!(payload.folder_ids.is_empty());

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn assets_panel_file_card_context_menu_dispatches_interpret_first() {
    let root = unique_temp_dir("asset-panel-file-context-menu");
    std::fs::create_dir_all(&root).expect("create temp root");
    let path = root.join("shot.mov");
    std::fs::write(&path, b"fixture").expect("write media");
    let asset = test_video_asset(path.clone());
    let asset_id = asset.id;
    let item = asset_grid_item_from_asset(
        asset,
        None,
        false,
        true,
        ProxyGenerationPresentation::Idle,
        None,
        None,
    );
    let model = AssetGridModel::new("Assets", vec![item]);
    let mut grid = asset_grid(&model);
    grid.layout(Rect::new(0.0, 0.0, 360.0, 240.0));
    let card = grid.card_rect_for_index(0).expect("asset card");
    let actions = RefCell::new(Vec::<Action>::new());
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

    assert_eq!(
        grid.event(
            &UiEvent::MouseDown {
                position: card.center(),
                button: MouseButton::Right,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Handled
    );
    for _ in 0..2 {
        assert_eq!(
            grid.event(
                &UiEvent::KeyDown { key: KeyCode::Down, modifiers: Modifiers::none() },
                &mut ctx,
            ),
            EventResult::Handled
        );
    }
    assert_eq!(
        grid.event(
            &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
            &mut ctx,
        ),
        EventResult::Handled
    );

    let actions = actions.borrow();
    assert_eq!(actions.len(), 1);
    let Action::Custom { namespace, name, payload } = &actions[0] else {
        panic!("expected interpret action");
    };
    assert_eq!(namespace, APP_SHELL_NAMESPACE);
    assert_eq!(name, APP_SHELL_INTERPRET_ASSET_DIALOG);
    let payload: AppShellInterpretAssetDialogPayload =
        serde_json::from_value(payload.clone()).expect("interpret payload");
    assert_eq!(payload.asset_id, asset_id);
    assert_eq!(payload.asset_name, "shot.mov");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn assets_panel_inline_rename_dispatches_asset_rename_action() {
    let root = unique_temp_dir("asset-panel-inline-rename");
    let library = AssetLibrary::open(root.clone()).expect("open asset library");
    let asset_id = library.create_solid_color_asset(Some("Old Plate")).expect("create asset");
    let mut state = AppState::new();
    state.test_set_asset_library(Some(library));
    let model = AppUiPanelModels::from_app_state(&state).assets;
    let mut grid = asset_grid(&model);
    grid.layout(Rect::new(0.0, 0.0, 360.0, 240.0));
    let actions = RefCell::new(Vec::<Action>::new());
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

    grid.event(&UiEvent::focus_gained_keyboard(), &mut ctx);
    grid.event(
        &UiEvent::MouseDown {
            position: grid.card_rect_for_index(0).expect("asset card").center(),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        &mut ctx,
    );
    grid.event(
        &UiEvent::KeyDown { key: KeyCode::F2, modifiers: Modifiers::none() },
        &mut ctx,
    );
    grid.event(&UiEvent::TextInput("New Plate".to_owned()), &mut ctx);
    grid.event(
        &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
        &mut ctx,
    );

    let actions = actions.borrow();
    assert_eq!(actions.len(), 1);
    let Action::Custom { namespace, name, payload } = &actions[0] else {
        panic!("expected asset rename action");
    };
    assert_eq!(namespace, ASSET_NAMESPACE);
    assert_eq!(name, ASSET_RENAME);
    let payload: AssetsRenameAssetPayload =
        serde_json::from_value(payload.clone()).expect("rename payload");
    assert_eq!(payload.asset_id, asset_id);
    assert_eq!(payload.name, "New Plate");

    let _ = std::fs::remove_dir_all(root);
}

struct ObservedAssetSource(crate::app::thumbnail_service::AssetFileStatus);

impl AssetThumbnailSource for ObservedAssetSource {
    fn source_status(&self, _: &AssetRecord) -> crate::app::thumbnail_service::AssetFileStatus {
        self.0.clone()
    }
    fn thumbnail_for_asset(&self, _: &AssetRecord) -> AssetThumbnailState {
        AssetThumbnailState::Unavailable
    }
}

#[test]
fn assets_panel_offline_file_card_context_menu_includes_relink() {
    let root = unique_temp_dir("asset-panel-offline-context-menu");
    std::fs::create_dir_all(&root).expect("create temp root");
    let media_path = root.join("shot.mov");
    std::fs::write(&media_path, b"fixture").expect("write media");
    let asset = test_video_asset(media_path.clone());
    let asset_id = asset.id;
    std::fs::remove_file(&media_path).expect("make fixture offline");
    let input_pipeline = AppShellInputColorPipelineDiagnostics {
        engine: mondrian_core::ColorEngine::mondrian_standard(),
        working_color_space: WorkingColorSpace::LinearP3D65,
    };
    let source = ObservedAssetSource(crate::app::thumbnail_service::AssetFileStatus::Missing);
    let item = asset_grid_item_from_asset(
        asset,
        Some(&source),
        false,
        true,
        ProxyGenerationPresentation::Idle,
        Some(&input_pipeline),
        None,
    );

    assert_eq!(badge_labels(&item), ["视频", "离线"]);
    assert_eq!(item.badges[1].tone, AssetGridBadgeTone::Warning);
    assert_eq!(item.context_menu_items.len(), 6);
    assert_eq!(item.context_menu_items[0].label, "解释素材...");
    assert_eq!(item.context_menu_items[1].label, "在文件管理器中显示");
    assert_eq!(item.context_menu_items[2].label, "重新链接媒体...");
    assert_eq!(item.context_menu_items[3].label, "启用代理模式");
    assert!(item.context_menu_items[4].is_separator());
    assert_eq!(item.context_menu_items[5].label, "删除素材");
    let Action::Custom { namespace, name, payload } =
        item.context_menu_items[2].action().expect("relink shell action")
    else {
        panic!("expected relink shell action");
    };
    assert_eq!(namespace, APP_SHELL_NAMESPACE);
    assert_eq!(name, APP_SHELL_RELINK_ASSET_DIALOG);
    let payload: AppShellRelinkAssetDialogPayload =
        serde_json::from_value(payload.clone()).expect("relink payload");
    assert_eq!(payload.asset_id, asset_id);

    let Action::Custom { namespace, name, payload } =
        item.context_menu_items[0].action().expect("interpret shell action")
    else {
        panic!("expected interpret shell action");
    };
    assert_eq!(namespace, APP_SHELL_NAMESPACE);
    assert_eq!(name, APP_SHELL_INTERPRET_ASSET_DIALOG);
    let payload: AppShellInterpretAssetDialogPayload =
        serde_json::from_value(payload.clone()).expect("interpret payload");
    assert_eq!(payload.asset_id, asset_id);
    assert_eq!(payload.asset_name, "shot.mov");
    let signal = payload.video_signal.expect("primary-video signal diagnostics");
    assert_eq!(signal.range, mondrian_media::DecodedVideoRange::Limited);
    assert_eq!(
        signal.color_metadata.expect("raw CICP metadata").primaries.name.as_deref(),
        Some("bt709")
    );
    assert_eq!(
        payload.input_pipeline.expect("effective input pipeline").working_color_space,
        WorkingColorSpace::LinearP3D65
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn assets_panel_proxy_badges_only_show_pending_or_actionable_states() {
    use crate::app::thumbnail_service::{AssetFileStatus, AssetProxyStatus};
    struct Source(AssetProxyStatus);
    impl AssetThumbnailSource for Source {
        fn source_status(&self, _: &AssetRecord) -> AssetFileStatus {
            AssetFileStatus::Unobserved
        }
        fn proxy_status(&self, _: &AssetRecord) -> AssetProxyStatus {
            self.0.clone()
        }
        fn thumbnail_for_asset(&self, _: &AssetRecord) -> AssetThumbnailState {
            AssetThumbnailState::Unavailable
        }
    }
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("source.mov");
    std::fs::write(&path, b"asset grid projection fixture").unwrap();
    let asset = test_video_asset(path);
    for (status, label, tone) in [
        (
            AssetProxyStatus::Checking,
            "代理模式",
            AssetGridBadgeTone::Accent,
        ),
        (
            AssetProxyStatus::Missing,
            "代理未生成",
            AssetGridBadgeTone::Warning,
        ),
        (
            AssetProxyStatus::Stale,
            "代理已过期",
            AssetGridBadgeTone::Warning,
        ),
        (
            AssetProxyStatus::Unavailable("invalid contract".into()),
            "代理不可用",
            AssetGridBadgeTone::Warning,
        ),
    ] {
        let source = Source(status);
        let item = asset_grid_item_from_asset(
            asset.clone(),
            Some(&source),
            true,
            true,
            ProxyGenerationPresentation::Idle,
            None,
            None,
        );
        assert_eq!(badge_labels(&item), ["视频", label]);
        assert_eq!(item.badges[1].tone, tone);
        let disabled = asset_grid_item_from_asset(
            asset.clone(),
            Some(&source),
            false,
            true,
            ProxyGenerationPresentation::Idle,
            None,
            None,
        );
        assert_eq!(badge_labels(&disabled), ["视频"]);
    }
}

#[test]
fn assets_panel_generation_phase_and_failure_are_distinct_from_artifact_readiness() {
    use crate::app::thumbnail_service::{AssetFileStatus, AssetProxyStatus};
    struct Source(mondrian_media::MediaFileFingerprint, AssetProxyStatus);
    impl AssetThumbnailSource for Source {
        fn source_status(&self, _: &AssetRecord) -> AssetFileStatus {
            AssetFileStatus::Present(self.0)
        }
        fn proxy_status(&self, _: &AssetRecord) -> AssetProxyStatus {
            self.1.clone()
        }
        fn thumbnail_for_asset(&self, _: &AssetRecord) -> AssetThumbnailState {
            AssetThumbnailState::Unavailable
        }
    }
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("shot.mov");
    std::fs::write(&path, b"source revision fixture").unwrap();
    let asset = test_video_asset(path.clone());
    let source = Source(
        mondrian_media::MediaFileFingerprint::capture(&path),
        AssetProxyStatus::Missing,
    );
    let retry_possible = |item: &AssetGridItem| {
        item.context_menu_items.iter().any(|entry| entry.label == "重新生成代理")
    };
    for (generation, label, retry, tone) in [
        (
            ProxyGenerationPresentation::WaitingForResources { can_prioritize: true },
            "代理等待资源",
            false,
            AssetGridBadgeTone::Accent,
        ),
        (
            ProxyGenerationPresentation::WaitingForResources { can_prioritize: false },
            "代理等待资源",
            false,
            AssetGridBadgeTone::Accent,
        ),
        (
            ProxyGenerationPresentation::Queued,
            "代理排队中",
            false,
            AssetGridBadgeTone::Accent,
        ),
        (
            ProxyGenerationPresentation::Running,
            "代理生成中",
            false,
            AssetGridBadgeTone::Accent,
        ),
        (
            ProxyGenerationPresentation::Yielding,
            "代理暂停中",
            false,
            AssetGridBadgeTone::Accent,
        ),
        (
            ProxyGenerationPresentation::Failed("transcode error".into()),
            "代理生成失败",
            true,
            AssetGridBadgeTone::Error,
        ),
        (
            ProxyGenerationPresentation::Idle,
            "代理未生成",
            true,
            AssetGridBadgeTone::Warning,
        ),
    ] {
        let item = asset_grid_item_from_asset(
            asset.clone(),
            Some(&source),
            true,
            true,
            generation.clone(),
            None,
            None,
        );
        assert_eq!(badge_labels(&item), ["视频", label]);
        assert_eq!(item.badges[1].tone, tone);
        assert_eq!(retry_possible(&item), retry);
        assert_eq!(
            item.context_menu_items.iter().any(|entry| entry.label == "优先生成代理"),
            matches!(
                generation,
                ProxyGenerationPresentation::WaitingForResources { can_prioritize: true }
            )
        );
        if let ProxyGenerationPresentation::Failed(detail) = generation {
            assert_eq!(item.detail.as_deref(), Some(detail.as_str()));
        }
    }
    let ready = Source(source.0, AssetProxyStatus::Ready);
    let suspended = asset_grid_item_from_asset(
        asset.clone(),
        Some(&ready),
        true,
        false,
        ProxyGenerationPresentation::Idle,
        None,
        None,
    );
    assert_eq!(badge_labels(&suspended), ["视频"]);
    assert_eq!(suspended.detail.as_deref(), Some("项目已关闭代理"));
    assert!(!retry_possible(&suspended));
    assert!(suspended
        .context_menu_items
        .iter()
        .any(|entry| entry.label == "关闭代理模式" && entry.enabled));
    let inactive = asset_grid_item_from_asset(
        asset.clone(),
        Some(&ready),
        false,
        false,
        ProxyGenerationPresentation::Idle,
        None,
        None,
    );
    for source in [&inactive, &suspended] {
        let settings = source
            .context_menu_items
            .iter()
            .find(|entry| entry.label == "项目代理设置…")
            .expect("project policy");
        assert!(settings.enabled);
        assert_eq!(
            settings.action(),
            Some(&crate::app::ui_actions::app_shell_project_settings_action())
        );
        assert!(!source.context_menu_items.iter().any(|entry| entry.label == "启用代理模式"));
    }
    let item = asset_grid_item_from_asset(
        asset,
        Some(&ready),
        true,
        true,
        ProxyGenerationPresentation::Running,
        None,
        None,
    );
    assert_eq!(badge_labels(&item), ["视频"]);
    assert_eq!(item.detail.as_deref(), Some("代理就绪"));
    assert!(!retry_possible(&item));
}

#[test]
fn assets_panel_online_video_card_context_menu_toggles_proxy_mode() {
    let root = unique_temp_dir("asset-panel-proxy-menu");
    std::fs::create_dir_all(&root).expect("create temp root");
    let media_path = root.join("shot.mov");
    std::fs::write(&media_path, b"not decoded in this view-model test").expect("write media");
    let asset = test_video_asset(media_path.clone());
    let asset_id = asset.id;
    let source = ObservedAssetSource(crate::app::thumbnail_service::AssetFileStatus::Present(
        mondrian_media::MediaFileFingerprint::capture(&media_path),
    ));
    let item = asset_grid_item_from_asset(
        asset.clone(),
        Some(&source),
        false,
        true,
        ProxyGenerationPresentation::Idle,
        None,
        None,
    );

    assert_eq!(badge_labels(&item), ["视频"]);
    assert_eq!(item.context_menu_items.len(), 6);
    assert_eq!(item.context_menu_items[0].label, "解释素材...");
    assert_eq!(item.context_menu_items[1].label, "在文件管理器中显示");
    assert_eq!(item.context_menu_items[2].label, "重新链接媒体...");
    assert_eq!(item.context_menu_items[3].label, "启用代理模式");
    assert!(item.context_menu_items[4].is_separator());
    let Action::Custom { namespace, name, payload } =
        item.context_menu_items[3].action().expect("proxy mode action")
    else {
        panic!("expected proxy mode custom action");
    };
    assert_eq!(namespace, ASSET_NAMESPACE);
    assert_eq!(name, ASSET_SET_PROXY_MODE);
    let payload: AssetsSetProxyModePayload =
        serde_json::from_value(payload.clone()).expect("proxy payload");
    assert_eq!(payload.asset_id, asset_id);
    assert!(payload.enabled);

    let proxied = asset_grid_item_from_asset(
        asset,
        Some(&source),
        true,
        true,
        ProxyGenerationPresentation::Idle,
        None,
        None,
    );
    assert_eq!(badge_labels(&proxied), ["视频", "代理模式"]);
    assert_eq!(proxied.badges[1].tone, AssetGridBadgeTone::Accent);
    assert_eq!(proxied.context_menu_items[3].label, "关闭代理模式");
    let Action::Custom { payload, .. } =
        proxied.context_menu_items[3].action().expect("proxy mode action")
    else {
        panic!("expected proxy mode custom action");
    };
    let payload: AssetsSetProxyModePayload =
        serde_json::from_value(payload.clone()).expect("proxy payload");
    assert!(!payload.enabled);

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn assets_panel_folder_card_context_menu_dispatches_delete_folder() {
    let root = unique_temp_dir("asset-panel-delete-folder-menu");
    let library = AssetLibrary::open(root.clone()).expect("open asset library");
    let folder_id = library.create_folder("Rushes", None).expect("create folder");
    let mut state = AppState::new();
    state.test_set_asset_library(Some(library));
    let model = AppUiPanelModels::from_app_state(&state).assets;
    let mut grid = asset_grid(&model);
    grid.layout(Rect::new(0.0, 0.0, 360.0, 240.0));
    let card = grid.card_rect_for_index(0).expect("folder card");
    let actions = RefCell::new(Vec::<Action>::new());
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

    assert_eq!(
        grid.event(
            &UiEvent::MouseDown {
                position: card.center(),
                button: MouseButton::Right,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Handled
    );
    assert_eq!(
        grid.event(
            &UiEvent::KeyDown { key: KeyCode::Down, modifiers: Modifiers::none() },
            &mut ctx,
        ),
        EventResult::Handled
    );
    assert_eq!(
        grid.event(
            &UiEvent::KeyDown { key: KeyCode::Down, modifiers: Modifiers::none() },
            &mut ctx,
        ),
        EventResult::Handled
    );
    assert_eq!(
        grid.event(
            &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
            &mut ctx,
        ),
        EventResult::Handled
    );

    let actions = actions.borrow();
    assert_eq!(actions.len(), 1);
    let Action::Custom { namespace, name, payload } = &actions[0] else {
        panic!("expected folder delete action");
    };
    assert_eq!(namespace, ASSET_NAMESPACE);
    assert_eq!(name, ASSET_REMOVE_ENTRIES);
    let payload: AssetsDeleteSelectionPayload =
        serde_json::from_value(payload.clone()).expect("delete folder payload");
    assert!(payload.asset_ids.is_empty());
    assert_eq!(payload.folder_ids, vec![folder_id]);

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn assets_panel_multi_selection_context_menu_dispatches_delete_selection() {
    let root = unique_temp_dir("asset-panel-delete-selection-menu");
    let library = AssetLibrary::open(root.clone()).expect("open asset library");
    let folder_id = library.create_folder("Rushes", None).expect("create folder");
    let asset_id = library.create_solid_color_asset(Some("Temp Plate")).expect("create asset");
    let mut state = AppState::new();
    state.test_set_asset_library(Some(library));
    let model = AppUiPanelModels::from_app_state(&state).assets;
    let mut grid = asset_grid(&model);
    grid.layout(Rect::new(0.0, 0.0, 520.0, 260.0));
    let first = grid.card_rect_for_index(0).expect("first card").center();
    let second = grid.card_rect_for_index(1).expect("second card").center();
    let actions = RefCell::new(Vec::<Action>::new());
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

    let _ = grid.event(
        &UiEvent::MouseDown {
            position: first,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        &mut ctx,
    );
    let _ = grid.event(
        &UiEvent::MouseDown {
            position: second,
            button: MouseButton::Left,
            modifiers: Modifiers::primary(),
        },
        &mut ctx,
    );
    assert_eq!(
        grid.event(
            &UiEvent::MouseDown {
                position: second,
                button: MouseButton::Right,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Handled
    );
    assert_eq!(
        grid.event(
            &UiEvent::KeyDown { key: KeyCode::Down, modifiers: Modifiers::none() },
            &mut ctx,
        ),
        EventResult::Handled
    );
    assert_eq!(
        grid.event(
            &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
            &mut ctx,
        ),
        EventResult::Handled
    );

    let actions = actions.borrow();
    assert_eq!(actions.len(), 1);
    let Action::Custom { namespace, name, payload } = &actions[0] else {
        panic!("expected delete selection action");
    };
    assert_eq!(namespace, ASSET_NAMESPACE);
    assert_eq!(name, ASSET_REMOVE_ENTRIES);
    let payload: AssetsDeleteSelectionPayload =
        serde_json::from_value(payload.clone()).expect("delete selection payload");
    assert_eq!(payload.folder_ids, vec![folder_id]);
    assert_eq!(payload.asset_ids, vec![asset_id]);

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn assets_panel_delete_key_dispatches_delete_selection() {
    let root = unique_temp_dir("asset-panel-delete-selection-key");
    let library = AssetLibrary::open(root.clone()).expect("open asset library");
    let folder_id = library.create_folder("Rushes", None).expect("create folder");
    let asset_id = library.create_solid_color_asset(Some("Temp Plate")).expect("create asset");
    let mut state = AppState::new();
    state.test_set_asset_library(Some(library));
    let model = AppUiPanelModels::from_app_state(&state).assets;
    let mut grid = asset_grid(&model);
    grid.layout(Rect::new(0.0, 0.0, 520.0, 260.0));
    let actions = RefCell::new(Vec::<Action>::new());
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

    let _ = grid.event(&UiEvent::focus_gained_keyboard(), &mut ctx);
    assert_eq!(
        grid.event(
            &UiEvent::KeyDown { key: KeyCode::A, modifiers: Modifiers::primary() },
            &mut ctx,
        ),
        EventResult::Handled
    );
    assert_eq!(
        grid.event(
            &UiEvent::KeyDown { key: KeyCode::Delete, modifiers: Modifiers::none() },
            &mut ctx,
        ),
        EventResult::Handled
    );

    let actions = actions.borrow();
    assert_eq!(actions.len(), 1);
    let Action::Custom { namespace, name, payload } = &actions[0] else {
        panic!("expected delete selection action");
    };
    assert_eq!(namespace, ASSET_NAMESPACE);
    assert_eq!(name, ASSET_REMOVE_ENTRIES);
    let payload: AssetsDeleteSelectionPayload =
        serde_json::from_value(payload.clone()).expect("delete selection payload");
    assert_eq!(payload.folder_ids, vec![folder_id]);
    assert_eq!(payload.asset_ids, vec![asset_id]);

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn demo_timeline_model_carries_stable_clip_identity() {
    let model = demo_timeline_model();
    let identity = model
        .clip_identity(
            TimelineClipRef { track_index: 1, clip_index: 1 },
            TimelineClipSelectionMode::Replace,
        )
        .expect("demo overlay clip identity");
    let movement = model
        .move_payload(TimelineClipMove {
            clip_ref: TimelineClipRef { track_index: 1, clip_index: 1 },
            old_start_frame: 112,
            new_start_frame: 120,
            new_track_index: 2,
        })
        .expect("demo move payload");

    assert_eq!(identity.mode, TimelineClipSelectionModePayload::Replace);
    assert_eq!(movement.clip_id, identity.clip_id);
    assert_eq!(movement.position.frame, 120);
    let frame_rate = model.timeline_display.frame_rate();
    assert_eq!(
        movement.position.time_base,
        Rational::new(frame_rate.den, frame_rate.num)
    );
    assert_eq!(movement.target_track_id, model.track_refs[2].track_id);
}

#[test]
fn timeline_model_rejects_cross_media_clip_moves() {
    let model = demo_timeline_model();
    let audio_track_index = model
        .track_refs
        .iter()
        .position(|track| !track.is_video_track)
        .expect("demo audio track");

    assert!(model
        .move_payload(TimelineClipMove {
            clip_ref: TimelineClipRef { track_index: 1, clip_index: 1 },
            old_start_frame: 112,
            new_start_frame: 120,
            new_track_index: audio_track_index,
        })
        .is_none());
}

#[test]
fn timeline_model_rejects_stale_clip_refs() {
    let model = demo_timeline_model();
    let stale_ref = TimelineClipRef { track_index: usize::MAX, clip_index: 0 };

    assert!(model.clip_identity(stale_ref, TimelineClipSelectionMode::Replace).is_none());
    assert!(model
        .move_payload(TimelineClipMove {
            clip_ref: stale_ref,
            old_start_frame: 0,
            new_start_frame: 12,
            new_track_index: 0,
        })
        .is_none());
    assert!(model
        .trim_payload(TimelineClipTrim {
            clip_ref: stale_ref,
            edge: TimelineTrimEdge::In,
            old_start_frame: 0,
            old_duration_frames: 24,
            new_start_frame: 4,
            new_duration_frames: 20,
        })
        .is_none());
}

#[test]
fn precision_panel_maps_all_captured_view_refs_on_original_grid() {
    let mut sequence = Sequence::new("precision mapping");
    let tb = sequence.time_base();
    let track_id = sequence.video_tracks[0].id;
    let clips = [0, 20].map(|frame| {
        Clip::new(
            AssetId::new(),
            TimelineTime::from_frame_position(FramePosition::new(frame, tb)).unwrap(),
            TimelineTime::from_frame_position(FramePosition::new(20, tb)).unwrap(),
        )
        .unwrap()
    });
    let ids = clips.each_ref().map(|clip| clip.id);
    for clip in clips {
        sequence.video_tracks[0].add_clip(clip).unwrap();
    }
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    let model = TimelinePanelModel::from_app_state(&state);
    let track_index = model.track_refs.iter().position(|track| track.track_id == track_id).unwrap();
    let refs = [0, 1].map(|clip_index| TimelineClipRef { track_index, clip_index });
    let action = model
        .precision_edit_action(WidgetTimelinePrecisionEdit::Slide {
            clips: refs.to_vec(),
            delta_frames: -2,
        })
        .expect("mapped stable proposal");
    let Some(ProductAction::Timeline(TimelineProductAction::PrecisionEdit(payload))) =
        ProductAction::decode_external(&action).unwrap()
    else {
        panic!("wrong precision action");
    };
    assert_eq!(payload.scope, TimelineEditScope::capture(&state).unwrap());
    assert_eq!(
        payload.edit,
        TimelinePrecisionEdit::Slide {
            clip_ids: ids.to_vec(),
            delta: FramePosition::new(-2, tb),
        }
    );
    assert!(model
        .precision_edit_action(WidgetTimelinePrecisionEdit::Slip {
            clips: vec![
                refs[0],
                TimelineClipRef { track_index, clip_index: usize::MAX }
            ],
            delta_frames: 1,
        })
        .is_none());
}

#[test]
fn timeline_model_keeps_clip_identity_paired_when_one_projection_fails() {
    let mut sequence = Sequence::new("projection pairing");
    let unprojectable = Clip::new(
        AssetId::new(),
        TimelineTime::new(i64::MIN, 1).expect("canonical extreme time"),
        TimelineTime::ONE,
    )
    .expect("structurally valid Clip");
    let expected =
        Clip::new(AssetId::new(), TimelineTime::ZERO, TimelineTime::ONE).expect("visible Clip");
    let expected_id = expected.id;
    let track_id = sequence.video_tracks[0].id;
    sequence.video_tracks[0]
        .add_clip(unprojectable)
        .expect("add unprojectable Clip");
    sequence.video_tracks[0].add_clip(expected).expect("add visible Clip");

    let model = TimelinePanelModel::from_sequence(&sequence, &[], &[]);
    let track_index = model
        .track_refs
        .iter()
        .position(|track| track.track_id == track_id)
        .expect("projected track");

    assert_eq!(model.tracks[track_index].clips.len(), 1);
    assert_eq!(
        model
            .clip_identity(
                TimelineClipRef { track_index, clip_index: 0 },
                TimelineClipSelectionMode::Replace,
            )
            .expect("visible identity")
            .clip_id,
        expected_id
    );
}

#[test]
fn timeline_effect_markers_use_clip_author_origin_and_transition_start() {
    use mondrian_core::automation::{
        ParameterInvalidValuePolicy, ParameterNumericContract, ParameterUnit, PropertyDescriptor,
    };
    use mondrian_effects::{
        register_effect_definition, EffectColorDomainContract, EffectDefinition, EffectNode,
        EffectType,
    };

    let mut sequence = Sequence::new("Effect references");
    let tb = sequence.time_base();
    let definition_key = format!("test.marker.{}", EffectId::new());
    let reference = PropertyDescriptor::new("reference", "Reference", PropertyValue::Double(8.25))
        .with_numeric_contract(
            ParameterUnit::Frames,
            ParameterNumericContract::closed(
                -100.0,
                100.0,
                None,
                ParameterInvalidValuePolicy::Reject,
            )
            .unwrap(),
        );
    let definition = EffectDefinition::new(
        &definition_key,
        "Reference",
        Default::default(),
        EffectColorDomainContract::SCENE_LINEAR,
    )
    .with_property(reference.clone())
    .with_timeline_marker_parameters(vec![("reference".into(), true)]);
    let mut effect = EffectNode::new(EffectType::External(definition_key.clone()));
    (effect.properties, effect.params) = definition.instantiate_author_state(None).unwrap();
    register_effect_definition(definition).unwrap();
    let mut clip =
        Clip::new_solid_color(AssetId::new(), Color::BLACK, tt(20, tb), tt(20, tb)).unwrap();
    clip.clip_time_in = tt(6, tb);
    clip.add_effect_node(effect);
    let clip_id = clip.id;
    let right =
        Clip::new_solid_color(AssetId::new(), Color::BLACK, tt(40, tb), tt(20, tb)).unwrap();
    let mut transition = mondrian_timeline::VideoTransition::cross_dissolve(
        clip_id,
        right.id,
        mondrian_core::TimelineTimeRange::new(tt(38, tb), tt(4, tb)).unwrap(),
    );
    transition.transition_type = VideoTransitionType::External { definition_id: definition_key };
    transition.properties.define(reference);
    let transition_id = transition.id;
    sequence.video_tracks[0].add_clip(clip).unwrap();
    sequence.video_tracks[0].add_clip(right).unwrap();
    sequence.video_transitions.push(transition);

    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    assert!(TimelinePanelModel::from_app_state(&state).effect_markers.is_empty());
    state.select_clip_by_id(clip_id).unwrap();
    assert_eq!(
        TimelinePanelModel::from_app_state(&state).effect_markers,
        [22.25]
    );
    state.select_video_transition_by_id(transition_id).unwrap();
    assert_eq!(
        TimelinePanelModel::from_app_state(&state).effect_markers,
        [46.25]
    );
}

#[test]
fn timeline_model_maps_sequence_tracks_clips_and_selection() {
    let mut sequence = Sequence::new("edit");
    let tb = sequence.time_base();
    sequence.playhead = tt(42, tb);
    sequence.mark_in(tt(12, tb));
    sequence.mark_out(tt(64, tb));

    let mut video = Clip::new(AssetId::new(), tt(10, tb), tt(20, tb)).expect("valid clip");
    video.label = Some("Interview".to_string());
    let video_id = video.id;
    let video_track_id = sequence.video_tracks[0].id;
    sequence.video_tracks[0].add_clip(video).expect("add video clip");

    let mut audio = Clip::new(AssetId::new(), tt(12, tb), tt(48, tb)).expect("valid clip");
    audio.label = Some("Dialogue".to_string());
    audio.is_disabled = true;
    sequence.audio_tracks[0].add_clip(audio).expect("add audio clip");
    sequence.audio_tracks[0].is_muted = true;
    sequence.audio_tracks[0].is_locked = true;

    let selected = SelectedClipRef {
        track_id: video_track_id,
        is_video_track: true,
        clip_id: video_id,
    };
    let selected_track_id = sequence.audio_tracks[0].id;
    let model = TimelinePanelModel::from_sequence(&sequence, &[selected], &[selected_track_id]);

    assert_eq!(model.playhead_frame, 42);
    assert_eq!(model.in_point_frame, 12);
    assert_eq!(model.out_point_frame, Some(64));
    assert_eq!(
        model.tracks.len(),
        sequence.video_tracks.len() + sequence.audio_tracks.len()
    );
    assert_eq!(model.tracks[0].label, "V3");
    let selected_video = sequence.video_tracks.len() - 1;
    assert_eq!(model.tracks[selected_video].label, "V1");
    assert_eq!(
        model.tracks[selected_video].kind,
        mondrian_ui_widgets::TimelineTrackKind::Video
    );
    assert_eq!(model.tracks[selected_video].clips[0].label, "Interview");
    assert_eq!(model.tracks[selected_video].clips[0].start_frame, 10);
    assert_eq!(model.tracks[selected_video].clips[0].duration_frames, 20);
    assert!(model.tracks[selected_video].clips[0].selected);
    assert!(model.tracks[selected_video].clips[0].select_action.is_none());
    assert!(!model.tracks[selected_video].selected);
    let first_audio = sequence.video_tracks.len();
    assert_eq!(
        model.track_identity(TimelineTrackRef { track_index: first_audio }),
        Some(AppTimelineTrackRef { track_id: selected_track_id, is_video_track: false })
    );

    assert_eq!(
        model.tracks[first_audio].kind,
        mondrian_ui_widgets::TimelineTrackKind::Audio
    );
    assert!(model.tracks[first_audio].selected);
    assert!(model.tracks[first_audio].muted);
    assert!(model.tracks[first_audio].locked);
    assert!(model.tracks[first_audio].clips[0].disabled);
}

#[test]
fn timeline_model_maps_transition_identity_geometry_and_resize_payload() {
    let mut sequence = Sequence::new("transition edit");
    let tb = sequence.time_base();
    let left = Clip::new_solid_color(
        AssetId::new(),
        Color::from_rgba8(255, 0, 0, 255),
        tt(0, tb),
        tt(10, tb),
    )
    .expect("left Clip");
    let right = Clip::new_solid_color(
        AssetId::new(),
        Color::from_rgba8(0, 0, 255, 255),
        tt(10, tb),
        tt(10, tb),
    )
    .expect("right Clip");
    let (left_id, right_id) = (left.id, right.id);
    sequence.video_tracks[0].add_clip(left).expect("left placement");
    sequence.video_tracks[0].add_clip(right).expect("right placement");

    let model_without_transition = TimelinePanelModel::from_sequence(&sequence, &[], &[]);
    let display_track_index = sequence.video_tracks.len() - 1;
    let create_payload = model_without_transition
        .cut_transition_payload(TimelineCutRef {
            track_index: display_track_index,
            left_clip_index: 0,
            right_clip_index: 1,
        })
        .expect("create payload");
    assert_eq!(
        create_payload,
        VideoTransitionCreateCrossDissolvePayload {
            left_clip_id: left_id,
            right_clip_id: right_id,
            handle_policy: VideoTransitionHandlePolicy::Reject,
        }
    );
    let Action::Custom { namespace, name, .. } =
        video_transition_create_cross_dissolve_action(create_payload)
    else {
        panic!("expected create action");
    };
    assert_eq!(namespace, VIDEO_TRANSITION_NAMESPACE);
    assert_eq!(name, VIDEO_TRANSITION_CREATE_CROSS_DISSOLVE);

    let transition = mondrian_timeline::VideoTransition::cross_dissolve(
        left_id,
        right_id,
        mondrian_core::TimelineTimeRange::new(tt(8, tb), tt(4, tb)).expect("Transition range"),
    );
    let transition_id = transition.id;
    sequence.video_transitions.push(transition);
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    state.select_video_transition_by_id(transition_id).expect("select Transition");

    let model = TimelinePanelModel::from_app_state(&state);
    let transition_ref = TimelineTransitionRef {
        track_index: display_track_index,
        transition_index: 0,
    };
    let view = &model.tracks[display_track_index].transitions[0];
    assert_eq!(view.start_frame, 8);
    assert_eq!(view.duration_frames, 4);
    assert_eq!(view.cut_frame, 10);
    assert!(view.selected);
    assert!(view.handle_issue.is_none());
    assert_eq!(
        model.transition_identity(transition_ref),
        Some(VideoTransitionTargetPayload { transition_id })
    );
    let Action::Custom { namespace, name, .. } = video_transition_select_action(
        model.transition_identity(transition_ref).expect("selection payload"),
    ) else {
        panic!("expected selection action");
    };
    assert_eq!(namespace, VIDEO_TRANSITION_NAMESPACE);
    assert_eq!(name, VIDEO_TRANSITION_SELECT);
    assert_eq!(
        model.transition_resize_payload(TimelineTransitionResize {
            transition_ref,
            edge: mondrian_ui_widgets::TimelineTransitionEdge::In,
            old_start_frame: 8,
            old_duration_frames: 4,
            new_start_frame: 7,
            new_duration_frames: 6,
        }),
        Some(VideoTransitionSetRangePayload {
            transition_id,
            requested_range: TimelineTimeRange::new(tt(7, tb), tt(6, tb))
                .expect("exact resized range"),
            handle_policy: VideoTransitionHandlePolicy::Reject,
        })
    );
    let resize_payload = model
        .transition_resize_payload(TimelineTransitionResize {
            transition_ref,
            edge: mondrian_ui_widgets::TimelineTransitionEdge::Out,
            old_start_frame: 8,
            old_duration_frames: 4,
            new_start_frame: 8,
            new_duration_frames: 5,
        })
        .expect("resize payload");
    let Action::Custom { namespace, name, .. } = video_transition_set_range_action(resize_payload)
    else {
        panic!("expected resize action");
    };
    assert_eq!(namespace, VIDEO_TRANSITION_NAMESPACE);
    assert_eq!(name, VIDEO_TRANSITION_SET_RANGE);
}

#[test]
fn timeline_model_maps_track_control_payloads_to_stable_track_ids() {
    let mut sequence = Sequence::new("edit");
    sequence.video_tracks[0].is_visible = false;
    sequence.audio_tracks[0].is_muted = true;

    let model = TimelinePanelModel::from_sequence(&sequence, &[], &[]);
    let video_ref = TimelineTrackRef { track_index: sequence.video_tracks.len() - 1 };
    let first_audio_ref = TimelineTrackRef { track_index: sequence.video_tracks.len() };

    let visibility = model
        .track_control_payload(
            TimelineTrackControl::Visibility,
            video_ref,
            &model.tracks[video_ref.track_index],
        )
        .expect("visibility payload");
    assert_eq!(visibility.track_id, sequence.video_tracks[0].id);
    assert_eq!(visibility.control, TrackAuthorControl::Visibility);
    assert!(visibility.enabled);

    let mute = model
        .track_control_payload(
            TimelineTrackControl::Mute,
            first_audio_ref,
            &model.tracks[first_audio_ref.track_index],
        )
        .expect("mute payload");
    assert_eq!(mute.track_id, sequence.audio_tracks[0].id);
    assert_eq!(mute.control, TrackAuthorControl::Mute);
    assert!(!mute.enabled);
}

#[test]
fn timeline_model_maps_track_move_to_stable_author_order_anchor() {
    let mut sequence = Sequence::new("edit");
    sequence.add_video_track();
    sequence.add_audio_track();
    let video_count = sequence.video_tracks.len();
    let moved_track_id = sequence.video_tracks[1].id;
    let anchor_track_id = sequence.video_tracks[video_count - 1].id;
    let first_audio_ref = TimelineTrackRef { track_index: sequence.video_tracks.len() };
    let model = TimelinePanelModel::from_sequence(&sequence, &[], &[]);
    let moved_display_index = video_count - 1 - 1;

    let payload = model
        .track_move_payload(TimelineTrackMove {
            track_ref: TimelineTrackRef { track_index: moved_display_index },
            old_track_index: moved_display_index,
            new_track_index: 0,
        })
        .expect("same-kind video move payload");

    assert_eq!(payload.track_id, moved_track_id);
    assert_eq!(
        payload.placement,
        TrackRelativePlacement::After(anchor_track_id)
    );
    assert!(model
        .track_move_payload(TimelineTrackMove {
            track_ref: TimelineTrackRef { track_index: 0 },
            old_track_index: 0,
            new_track_index: first_audio_ref.track_index,
        })
        .is_none());
}

#[test]
fn timeline_model_maps_asset_drop_payload_to_stable_track_id() {
    let mut sequence = Sequence::new("edit");
    sequence.add_audio_track();
    let first_audio_ref = TimelineTrackRef { track_index: sequence.video_tracks.len() };
    let target_track_id = sequence.audio_tracks[0].id;
    let asset_id = AssetId::new();
    let model = TimelinePanelModel::from_sequence(&sequence, &[], &[]);

    let payload = model
        .asset_drop_payload(TimelineAssetDrop { asset_id, track_ref: first_audio_ref, frame: -12 })
        .expect("asset drop payload");

    assert_eq!(payload.asset_id, asset_id);
    assert_eq!(payload.target_track_id, target_track_id);
    assert_eq!(payload.position.frame, 0);
    assert_eq!(payload.position.time_base, sequence.time_base());
    assert!(model
        .asset_drop_payload(TimelineAssetDrop {
            asset_id,
            track_ref: TimelineTrackRef { track_index: usize::MAX },
            frame: 24,
        })
        .is_none());

    let file = PathBuf::from("E:/media/external.wav");
    let file_payload = model
        .file_drop_payload(TimelineFileDrop {
            path: file.clone(),
            track_ref: first_audio_ref,
            frame: 18,
        })
        .expect("file drop payload");
    assert_eq!(file_payload.path, file);
    assert_eq!(file_payload.target_track_id, target_track_id);
    assert_eq!(file_payload.position.frame, 18);
    assert_eq!(file_payload.position.time_base, sequence.time_base());
}

#[test]
fn timeline_panel_context_menu_add_track_emits_typed_timeline_actions() {
    for kind in [None, Some(TrackAddKind::Video), Some(TrackAddKind::Audio)] {
        let model = demo_timeline_model();
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut panel =
            timeline_panel(&model, &Localizer::new(AppUiLocale::ZhCn).expect("catalog"));
        panel.layout(mondrian_ui_core::types::Rect::new(0.0, 0.0, 520.0, 180.0));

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

        let result = panel.event(
            &UiEvent::MouseDown {
                position: Point::new(500.0, 42.0),
                button: MouseButton::Right,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );

        assert_eq!(result, EventResult::Handled);
        assert!(panel.overlay_hit_test(Point::new(900.0, 900.0)));
        actions.borrow_mut().clear();
        assert_eq!(
            panel.event(
                &UiEvent::KeyDown { key: KeyCode::Down, modifiers: Modifiers::none() },
                &mut ctx
            ),
            EventResult::Handled
        );
        // The timeline background offers title creation before the track submenu.
        let Some(kind) = kind else {
            assert_eq!(
                panel.event(
                    &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
                    &mut ctx
                ),
                EventResult::Handled
            );
            assert_eq!(
                actions.borrow().as_slice(),
                &[crate::app::ui_actions::timeline_create_basic_title_action()]
            );
            continue;
        };
        assert_eq!(
            panel.event(
                &UiEvent::KeyDown { key: KeyCode::Down, modifiers: Modifiers::none() },
                &mut ctx
            ),
            EventResult::Handled
        );

        assert_eq!(
            panel.event(
                &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
                &mut ctx,
            ),
            EventResult::Handled
        );

        assert!(
            actions.borrow().is_empty(),
            "parent submenu entry is not an AddTrack author action"
        );
        if kind == TrackAddKind::Audio {
            assert_eq!(
                panel.event(
                    &UiEvent::KeyDown { key: KeyCode::Down, modifiers: Modifiers::none() },
                    &mut ctx
                ),
                EventResult::Handled
            );
        }
        assert_eq!(
            panel.event(
                &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
                &mut ctx
            ),
            EventResult::Handled
        );
        let recorded = actions.borrow();
        assert_eq!(recorded.len(), 1);
        let Action::Custom { namespace, name, payload } = &recorded[0] else {
            panic!("expected custom add-track action");
        };
        assert_eq!(namespace, TRACK_NAMESPACE);
        assert_eq!(name, TRACK_ADD);
        let payload: TrackAddPayload =
            serde_json::from_value(payload.clone()).expect("add track payload");
        assert_eq!(payload.kind, kind);
    }
}

#[test]
fn layer_numeric_projection_preserves_author_bits_with_compact_display_units() {
    assert_eq!(super::compact_layer_value(0.6, 100.0), 60.0);
    assert_eq!(super::compact_layer_value(0.84, 100.0), 84.0);
    assert_eq!(super::compact_layer_value(0.1, 1.0), 0.1);
    for value in [
        -0.0_f32,
        0.0,
        0.1,
        0.6,
        0.84,
        1.25,
        -2.5,
        f32::from_bits(0x3f800003),
        f32::from_bits(1),
        f32::MIN_POSITIVE,
        f32::MAX,
    ] {
        for scale in [1.0, 100.0] {
            let projected = super::compact_layer_value(value, scale);
            assert_eq!(((projected / scale) as f32).to_bits(), value.to_bits());
        }
    }
}

#[test]
fn timeline_panel_track_header_drag_emits_typed_move_track_action() {
    let model = demo_timeline_model();
    let moved = model.track_identity(TimelineTrackRef { track_index: 1 }).expect("track");
    let anchor = model.track_identity(TimelineTrackRef { track_index: 0 }).expect("anchor");
    let actions = RefCell::new(Vec::<Action>::new());
    let dispatch = |action| actions.borrow_mut().push(action);
    let mut panel = timeline_panel(&model, &Localizer::new(AppUiLocale::ZhCn).expect("catalog"));
    panel.layout(mondrian_ui_core::types::Rect::new(0.0, 0.0, 520.0, 220.0));

    let spacing = &current_theme().spacing;
    let track_top = spacing.timeline_toolbar_height + spacing.timeline_ruler_height;
    let track_height = panel.track_height();
    let drag_from = Point::new(12.0, track_top + track_height * 1.5);
    let drag_to = Point::new(12.0, track_top + track_height * 0.75);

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

    panel.event(
        &UiEvent::MouseDown {
            position: drag_from,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        &mut ctx,
    );
    panel.event(
        &UiEvent::MouseMove { position: drag_to, modifiers: Modifiers::none() },
        &mut ctx,
    );
    panel.event(
        &UiEvent::MouseUp {
            position: drag_to,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        &mut ctx,
    );

    let recorded = actions.borrow();
    let move_action = recorded
        .iter()
        .find(|action| {
            matches!(
                action,
                Action::Custom { namespace, name, .. }
                    if namespace == TRACK_NAMESPACE && name == TRACK_MOVE
            )
        })
        .expect("move track action");
    let Action::Custom { payload, .. } = move_action else {
        panic!("expected custom move-track action");
    };
    let payload: TrackMovePayload =
        serde_json::from_value(payload.clone()).expect("move track payload");
    assert_eq!(payload.track_id, moved.track_id);
    assert_eq!(
        payload.placement,
        TrackRelativePlacement::After(anchor.track_id)
    );
}

#[test]
fn timeline_panel_disabled_clip_still_selects_for_inspection() {
    let mut sequence = Sequence::new("edit");
    let tb = sequence.time_base();
    let mut clip = Clip::new(AssetId::new(), tt(0, tb), tt(24, tb)).expect("valid clip");
    clip.is_disabled = true;
    let clip_id = clip.id;
    sequence.video_tracks[0].add_clip(clip).expect("add clip");
    let display_track_index = video_display_index(&sequence, 0);
    let model = TimelinePanelModel::from_sequence(&sequence, &[], &[]);
    assert!(model.tracks[display_track_index].clips[0].disabled);

    let actions = RefCell::new(Vec::<Action>::new());
    let dispatch = |action| actions.borrow_mut().push(action);
    let mut panel = timeline_panel(&model, &Localizer::new(AppUiLocale::ZhCn).expect("catalog"));
    panel.layout(mondrian_ui_core::types::Rect::new(0.0, 0.0, 520.0, 180.0));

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

    assert_eq!(
        panel.event(
            &UiEvent::MouseDown {
                position: timeline_content_point(140.0, 42.0 + display_track_index as f32 * 42.0,),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Handled
    );

    let recorded = actions.borrow();
    let Action::Custom { namespace, name, payload } = &recorded[0] else {
        panic!("expected custom timeline select action");
    };
    assert_eq!(namespace, TIMELINE_NAMESPACE);
    assert_eq!(name, TIMELINE_SELECT_CLIP);
    let payload: TimelineSelectClipPayload =
        serde_json::from_value(payload.clone()).expect("select payload");
    assert_eq!(payload.clip_id, clip_id);
    assert_eq!(payload.mode, TimelineClipSelectionModePayload::Replace);
}

#[test]
fn timeline_panel_asset_drop_emits_typed_drop_asset_action() {
    let model = demo_timeline_model();
    let target = model.track_identity(TimelineTrackRef { track_index: 0 }).expect("track");
    let asset_id = AssetId::new();
    let actions = RefCell::new(Vec::<Action>::new());
    let dispatch = |action| actions.borrow_mut().push(action);
    let mut panel = timeline_panel(&model, &Localizer::new(AppUiLocale::ZhCn).expect("catalog"));
    panel.layout(mondrian_ui_core::types::Rect::new(0.0, 0.0, 520.0, 220.0));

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

    panel.event(
        &UiEvent::Drop {
            payload: DragPayload::Asset(asset_id),
            position: timeline_content_point(144.0, 55.0),
        },
        &mut ctx,
    );

    let recorded = actions.borrow();
    let payload = recorded
        .iter()
        .find_map(
            |action| match ProductAction::decode_external(action).ok().flatten()? {
                ProductAction::Timeline(TimelineProductAction::PlaceAsset(payload)) => {
                    Some(payload)
                }
                _ => None,
            },
        )
        .expect("drop asset action");
    assert_eq!(payload.asset_id, asset_id);
    assert_eq!(payload.target_track_id, target.track_id);
    assert_eq!(
        payload.position,
        FramePosition::new(10, Rational::new(1, 25))
    );
}

#[test]
fn router_drags_asset_grid_card_to_timeline_drop_action() {
    let model = demo_timeline_model();
    let target = model.track_identity(TimelineTrackRef { track_index: 0 }).expect("track");
    let asset_id = AssetId::new();
    let actions = RefCell::new(Vec::<Action>::new());
    let dispatch = |action| actions.borrow_mut().push(action);
    let assets = AssetGrid::new(
        "Assets",
        vec![
            AssetGridItem::new("clip-a", "Clip A", current_theme().colors.media_video)
                .with_drag_payload(DragPayload::Asset(asset_id)),
        ],
    );
    let timeline = timeline_panel(&model, &Localizer::new(AppUiLocale::ZhCn).expect("catalog"));
    let mut root = AssetTimelineDragHarness::new(assets, timeline);
    root.layout(Rect::new(0.0, 0.0, 840.0, 240.0));
    let asset_card = root.assets.card_rect_for_index(0).expect("asset card");
    let drag_start = asset_card.center();
    let mut router = EventRouter::new(root.id());

    {
        let mut tree = WidgetTreeView::new(&mut root);
        router.route(
            UiEvent::MouseDown {
                position: drag_start,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            &mut tree,
            &dispatch,
        );
    }
    {
        let mut tree = WidgetTreeView::new(&mut root);
        router.route(
            UiEvent::MouseMove {
                position: Point::new(drag_start.x + 12.0, drag_start.y),
                modifiers: Modifiers::default(),
            },
            &mut tree,
            &dispatch,
        );
    }

    assert_eq!(
        router.active_drag_payload(),
        Some(&DragPayload::Asset(asset_id))
    );

    {
        let mut tree = WidgetTreeView::new(&mut root);
        router.route(
            UiEvent::MouseMove {
                position: timeline_content_point(444.0, 55.0),
                modifiers: Modifiers::default(),
            },
            &mut tree,
            &dispatch,
        );
    }
    {
        let mut tree = WidgetTreeView::new(&mut root);
        router.route(
            UiEvent::MouseUp {
                position: timeline_content_point(444.0, 55.0),
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            &mut tree,
            &dispatch,
        );
    }

    assert!(router.active_drag_payload().is_none());
    let recorded = actions.borrow();
    let payload = recorded
        .iter()
        .find_map(
            |action| match ProductAction::decode_external(action).ok().flatten()? {
                ProductAction::Timeline(TimelineProductAction::PlaceAsset(payload)) => {
                    Some(payload)
                }
                _ => None,
            },
        )
        .expect("drop asset action");
    assert_eq!(payload.asset_id, asset_id);
    assert_eq!(payload.target_track_id, target.track_id);
    assert_eq!(
        payload.position,
        FramePosition::new(10, Rational::new(1, 25))
    );
}

#[test]
fn timeline_panel_delete_key_emits_shared_delete_selection_action() {
    let model = demo_timeline_model();
    let actions = RefCell::new(Vec::<Action>::new());
    let dispatch = |action| actions.borrow_mut().push(action);
    let mut panel = timeline_panel(&model, &Localizer::new(AppUiLocale::ZhCn).expect("catalog"));
    panel.layout(mondrian_ui_core::types::Rect::new(0.0, 0.0, 520.0, 180.0));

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

    panel.event(&UiEvent::focus_gained_keyboard(), &mut ctx);
    let result = panel.event(
        &UiEvent::KeyDown {
            key: KeyCode::Backspace,
            modifiers: Modifiers::none(),
        },
        &mut ctx,
    );

    assert_eq!(result, EventResult::Handled);
    assert_eq!(actions.borrow().as_slice(), &[Action::DeleteSelection]);
}

#[test]
fn timeline_panel_shift_delete_key_emits_shared_ripple_delete_action() {
    let model = demo_timeline_model();
    let actions = RefCell::new(Vec::<Action>::new());
    let dispatch = |action| actions.borrow_mut().push(action);
    let mut panel = timeline_panel(&model, &Localizer::new(AppUiLocale::ZhCn).expect("catalog"));
    panel.layout(mondrian_ui_core::types::Rect::new(0.0, 0.0, 520.0, 180.0));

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

    panel.event(&UiEvent::focus_gained_keyboard(), &mut ctx);
    let result = panel.event(
        &UiEvent::KeyDown {
            key: KeyCode::Delete,
            modifiers: Modifiers::shift(),
        },
        &mut ctx,
    );

    assert_eq!(result, EventResult::Handled);
    assert_eq!(
        actions.borrow().as_slice(),
        &[Action::RippleDeleteSelection]
    );
}

#[test]
fn timeline_panel_clipboard_keys_emit_shared_edit_actions() {
    let model = demo_timeline_model();
    let actions = RefCell::new(Vec::<Action>::new());
    let dispatch = |action| actions.borrow_mut().push(action);
    let mut panel = timeline_panel(&model, &Localizer::new(AppUiLocale::ZhCn).expect("catalog"));
    panel.layout(mondrian_ui_core::types::Rect::new(0.0, 0.0, 520.0, 180.0));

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

    panel.event(&UiEvent::focus_gained_keyboard(), &mut ctx);
    for key in [KeyCode::X, KeyCode::C, KeyCode::V, KeyCode::D, KeyCode::K] {
        assert_eq!(
            panel.event(
                &UiEvent::KeyDown { key, modifiers: Modifiers::ctrl() },
                &mut ctx,
            ),
            EventResult::Handled
        );
    }

    assert_eq!(
        actions.borrow().as_slice(),
        &[
            Action::Cut,
            Action::Copy,
            Action::Paste,
            Action::Duplicate,
            Action::SplitClipAtPlayhead,
        ]
    );
}

#[test]
fn timeline_panel_ctrl_b_emits_shared_split_action() {
    let model = demo_timeline_model();
    let actions = RefCell::new(Vec::<Action>::new());
    let dispatch = |action| actions.borrow_mut().push(action);
    let mut panel = timeline_panel(&model, &Localizer::new(AppUiLocale::ZhCn).expect("catalog"));
    panel.layout(mondrian_ui_core::types::Rect::new(0.0, 0.0, 520.0, 180.0));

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

    panel.event(&UiEvent::focus_gained_keyboard(), &mut ctx);
    let result = panel.event(
        &UiEvent::KeyDown { key: KeyCode::B, modifiers: Modifiers::ctrl() },
        &mut ctx,
    );

    assert_eq!(result, EventResult::Handled);
    assert_eq!(actions.borrow().as_slice(), &[Action::SplitClipAtPlayhead]);
}

#[test]
fn timeline_panel_i_o_emit_shared_mark_actions() {
    let model = demo_timeline_model();
    let actions = RefCell::new(Vec::<Action>::new());
    let dispatch = |action| actions.borrow_mut().push(action);
    let mut panel = timeline_panel(&model, &Localizer::new(AppUiLocale::ZhCn).expect("catalog"));
    panel.layout(mondrian_ui_core::types::Rect::new(0.0, 0.0, 520.0, 180.0));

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

    panel.event(&UiEvent::focus_gained_keyboard(), &mut ctx);
    let in_result = panel.event(
        &UiEvent::KeyDown { key: KeyCode::I, modifiers: Modifiers::none() },
        &mut ctx,
    );
    let out_result = panel.event(
        &UiEvent::KeyDown { key: KeyCode::O, modifiers: Modifiers::none() },
        &mut ctx,
    );

    assert_eq!(in_result, EventResult::Handled);
    assert_eq!(out_result, EventResult::Handled);
    assert_eq!(
        actions.borrow().as_slice(),
        &[Action::MarkInAtPlayhead, Action::MarkOutAtPlayhead]
    );
}

#[test]
fn timeline_panel_dragged_in_marker_emits_typed_range_payload() {
    let mut model = demo_timeline_model();
    model.in_point_frame = 10;
    model.out_point_frame = Some(30);
    let actions = RefCell::new(Vec::<Action>::new());
    let dispatch = |action| actions.borrow_mut().push(action);
    let mut panel = timeline_panel(&model, &Localizer::new(AppUiLocale::ZhCn).expect("catalog"));
    panel.layout(mondrian_ui_core::types::Rect::new(0.0, 0.0, 520.0, 180.0));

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

    assert_eq!(
        panel.event(
            &UiEvent::MouseDown {
                position: timeline_content_point(144.0, 12.0),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Handled
    );
    assert_eq!(
        panel.event(
            &UiEvent::MouseMove {
                position: timeline_content_point(184.0, 12.0),
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Handled
    );
    assert_eq!(
        panel.event(
            &UiEvent::MouseUp {
                position: timeline_content_point(184.0, 12.0),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Handled
    );

    let recorded = actions.borrow();
    assert_eq!(recorded.len(), 1);
    let Action::Custom { namespace, name, payload } = &recorded[0] else {
        panic!("expected timeline custom action, got {:?}", recorded[0]);
    };
    assert_eq!(namespace, TIMELINE_NAMESPACE);
    assert_eq!(name, TIMELINE_SET_IN_OUT_POINT);
    let payload: TimelineSetInOutPointPayload =
        serde_json::from_value(payload.clone()).expect("timeline in/out payload");
    assert_eq!(payload.point, TimelineInOutPointKind::In);
    assert_eq!(payload.position.frame, 20);
    assert_eq!(payload.position.time_base, Rational::new(1, 25));
}

#[test]
fn timeline_edit_command_mapping_emits_selection_trim_and_enable_actions() {
    let model = TimelinePanelModel::default();
    assert_eq!(
        timeline_edit_command_action(&model, TimelineEditCommand::CutSelection),
        Some(Action::Cut)
    );
    assert_eq!(
        timeline_edit_command_action(&model, TimelineEditCommand::CopySelection),
        Some(Action::Copy)
    );
    assert_eq!(
        timeline_edit_command_action(&model, TimelineEditCommand::PasteAtPlayhead),
        Some(Action::Paste)
    );
    assert_eq!(
        timeline_edit_command_action(&model, TimelineEditCommand::DuplicateSelection),
        Some(Action::Duplicate)
    );
    assert_eq!(
        timeline_edit_command_action(&model, TimelineEditCommand::TogglePlayback),
        Some(Action::TogglePlay)
    );
    let shortcuts = shortcuts::active_shortcuts(&[]);
    let expected_copy = crate::app_ui::test_utils::expected_shortcut("Ctrl+C");
    assert_eq!(
        timeline_edit_command_shortcut_label(TimelineEditCommand::CopySelection, &shortcuts)
            .as_deref(),
        Some(expected_copy.as_str())
    );
    let expected_duplicate = crate::app_ui::test_utils::expected_shortcut("Ctrl+D");
    assert_eq!(
        timeline_edit_command_shortcut_label(TimelineEditCommand::DuplicateSelection, &shortcuts)
            .as_deref(),
        Some(expected_duplicate.as_str())
    );
    assert_eq!(
        timeline_edit_command_shortcut_label(
            TimelineEditCommand::TrimSelectionInToPlayhead,
            &shortcuts
        ),
        None
    );
    assert_eq!(
        timeline_edit_command_shortcut_label(TimelineEditCommand::TogglePlayback, &shortcuts)
            .as_deref(),
        Some("Space")
    );
    let customized = shortcuts::active_shortcuts(&[AppUiShortcutOverride {
        id: "timeline.link_selection".into(),
        binding: None,
    }]);
    assert_eq!(
        timeline_edit_command_shortcut_label(TimelineEditCommand::LinkSelection, &customized),
        None
    );
    assert_eq!(
        timeline_edit_command_shortcut_label(TimelineEditCommand::LinkSelection, &shortcuts),
        Some(crate::app_ui::test_utils::expected_shortcut("Ctrl+L"))
    );

    let trim_action =
        timeline_edit_command_action(&model, TimelineEditCommand::TrimSelectionInToPlayhead)
            .expect("selected trim action");
    assert_eq!(
        ProductAction::decode_external(&trim_action)
            .expect("valid product payload")
            .expect("recognized product action"),
        ProductAction::Timeline(TimelineProductAction::EditSelection(
            TimelineSelectionEdit::TrimClipsToPlayhead { edge: TimelineTrimPayloadEdge::In }
        ))
    );

    let roll_action =
        timeline_edit_command_action(&model, TimelineEditCommand::RollSelectedCutToPlayhead)
            .expect("roll cut action");
    assert_eq!(
        ProductAction::decode_external(&roll_action)
            .expect("valid product payload")
            .expect("recognized product action"),
        ProductAction::Timeline(TimelineProductAction::EditSelection(
            TimelineSelectionEdit::RollCutToPlayhead
        ))
    );

    for delta_frames in [-1, 1] {
        let slip = timeline_edit_command_action(
            &model,
            TimelineEditCommand::SlipSelection { delta_frames },
        )
        .expect("slip action");
        assert_eq!(
            ProductAction::decode_external(&slip).unwrap().unwrap(),
            ProductAction::Timeline(TimelineProductAction::EditSelection(
                TimelineSelectionEdit::SlipClipsByFrames { delta_frames }
            ))
        );
    }

    for delta_frames in [-1, 1] {
        let slide = timeline_edit_command_action(
            &model,
            TimelineEditCommand::SlideSelection { delta_frames },
        )
        .expect("slide action");
        assert_eq!(
            ProductAction::decode_external(&slide).unwrap().unwrap(),
            ProductAction::Timeline(TimelineProductAction::EditSelection(
                TimelineSelectionEdit::SlideClipsByFrames { delta_frames }
            ))
        );
    }

    let disable_action =
        timeline_edit_command_action(&model, TimelineEditCommand::DisableSelection)
            .expect("selected enabled action");
    assert_eq!(
        ProductAction::decode_external(&disable_action)
            .expect("valid product payload")
            .expect("recognized product action"),
        ProductAction::Timeline(TimelineProductAction::EditSelection(
            TimelineSelectionEdit::SetClipsEnabled { enabled: false }
        ))
    );

    let clear_action = timeline_edit_command_action(&model, TimelineEditCommand::ClearInOutPoints);
    let Some(Action::Custom { namespace, name, payload }) = clear_action else {
        panic!("expected clear in/out custom action");
    };
    assert_eq!(namespace, TIMELINE_NAMESPACE);
    assert_eq!(name, TIMELINE_CLEAR_IN_OUT_POINTS);
    assert!(payload.is_null());
}

#[test]
fn timeline_open_nested_command_maps_clip_ref_to_nested_sequence_action() {
    let nested_id = SequenceId::new();
    let mut sequence = Sequence::new("parent");
    let tb = sequence.time_base();
    sequence.video_tracks[0]
        .add_clip(
            Clip::new_nested_sequence(nested_id, tt(0, tb), tt(24, tb), Some("Nested".to_owned()))
                .expect("valid clip"),
        )
        .expect("add nested clip");
    let display_track_index = video_display_index(&sequence, 0);
    let model = TimelinePanelModel::from_sequence(&sequence, &[], &[]);

    let action = timeline_edit_command_action(
        &model,
        TimelineEditCommand::OpenNestedSequence(TimelineClipRef {
            track_index: display_track_index,
            clip_index: 0,
        }),
    );

    let Some(action) = action else {
        panic!("expected open nested action");
    };
    let Some(ProductAction::Sequence(SequenceProductAction::OpenNested(payload))) =
        ProductAction::decode_external(&action).expect("decode open nested action")
    else {
        panic!("expected typed open nested action");
    };
    assert_eq!(payload.sequence_id, nested_id);

    assert_eq!(
        timeline_edit_command_action(
            &model,
            TimelineEditCommand::OpenNestedSequence(TimelineClipRef {
                track_index: usize::MAX,
                clip_index: usize::MAX,
            }),
        ),
        None
    );
}

#[test]
fn app_state_models_resolve_stale_selected_clip_metadata_by_clip_id() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("edit");
    sequence.add_video_track();
    let tb = sequence.time_base();
    let actual_track_id = sequence.video_tracks[0].id;
    let stale_track_id = sequence.video_tracks[1].id;
    let clip = Clip::new(AssetId::new(), tt(0, tb), tt(24, tb)).expect("valid clip");
    let clip_id = clip.id;
    sequence.video_tracks[0].add_clip(clip).expect("add clip");
    let display_track_index = video_display_index(&sequence, 0);
    state.test_set_sequence(Some(sequence));
    state.selection.selected_clips = vec![SelectedClipRef {
        track_id: stale_track_id,
        is_video_track: false,
        clip_id,
    }];

    let models = AppUiPanelModels::from_app_state(&state);

    assert!(models.timeline.tracks[display_track_index].clips[0].selected);
    assert_eq!(
        models.inspector.selected_clip,
        Some(SelectedClipRef {
            track_id: actual_track_id,
            is_video_track: true,
            clip_id
        })
    );
    assert!(
        models.effects.items.iter().any(|item| item.activate_action.is_some()),
        "video clip selection should keep Effects rows actionable"
    );
}

#[test]
fn app_state_models_map_sequence_selection_and_basic_inspector_values() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut state = AppState::new();
    let mut sequence = Sequence::new("edit");
    let tb = sequence.time_base();
    let color = Color::from_rgba8(20, 90, 160, 180);
    let mut clip =
        Clip::new_solid_color(AssetId::new(), color, tt(4, tb), tt(18, tb)).expect("valid clip");
    clip.is_disabled = true;
    clip.transform.set_position(glam::Vec2::new(192.0, 108.0));
    clip.transform.set_scale(glam::Vec2::new(1.25, 0.75));
    clip.transform.set_anchor_point(glam::Vec2::new(320.0, 180.0));
    clip.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: Transform2D::ROTATION_PATH.to_string(),
        value: PropertyValue::Float(15.0),
    })
    .expect("set rotation");
    let mut effect = mondrian_effects::EffectNode::with_defaults(EffectType::GaussianBlur);
    effect.is_enabled = false;
    let effect_id = effect.id;
    clip.add_effect_node(effect);
    let clip_id = clip.id;
    let track_id = sequence.video_tracks[0].id;
    sequence.video_tracks[0].add_clip(clip).expect("add solid clip");
    let display_track_index = video_display_index(&sequence, 0);
    state.test_set_sequence(Some(sequence));
    assert!(
        state.select_effect_by_id(clip_id, effect_id).is_some(),
        "seed selected effect"
    );
    state.seek(7).expect("seek");

    let models = AppUiPanelModels::from_app_state(&state);
    let colors = current_theme().colors.clone();

    assert_eq!(models.viewer.title, "edit");
    assert_eq!(models.viewer.position_label, "F7");
    assert_eq!(models.viewer.status_tone, ViewerStatusTone::Neutral);
    assert_eq!(models.viewer.empty_message, None);
    assert!(models.viewer.resolution_label.contains("1920x1080"));
    assert_eq!(models.viewer.zoom_label, "适合");
    assert_eq!(models.viewer.preview_quality_label, "1/2");
    assert_eq!(models.timeline.playhead_frame, 7);
    assert!(models.timeline.tracks[display_track_index].clips[0].selected);
    assert!(models.timeline.tracks[display_track_index].clips[0].disabled);
    assert!(models.inspector.is_editable);
    assert_eq!(models.inspector.edit_disabled_reason, None);
    assert!(!models.inspector.enabled);
    assert_eq!(
        models.inspector.layer.as_ref().unwrap().opacity_percent,
        100.0
    );
    assert_eq!(
        models
            .inspector
            .layer_curve
            .as_ref()
            .expect("opacity curve")
            .keys
            .iter()
            .map(|key| key.point)
            .collect::<Vec<_>>(),
        vec![CurvePoint::new(0.0, 1.0), CurvePoint::new(1.0, 1.0)]
    );

    state.play().expect("play");
    let playing_models = AppUiPanelModels::from_app_state(&state);
    assert_eq!(playing_models.viewer.status, "播放中");
    assert_eq!(playing_models.viewer.status_tone, ViewerStatusTone::Accent);
    assert!(playing_models.viewer.playing);
    assert_eq!(models.inspector.tint.to_rgba8(), color.to_rgba8());
    assert_eq!(models.inspector.layer.as_ref().unwrap().position[0], 192.0);
    assert_eq!(models.inspector.layer.as_ref().unwrap().position[1], 108.0);
    assert_eq!(
        models.inspector.layer.as_ref().unwrap().scale_percent[0],
        125.0
    );
    assert_eq!(
        models.inspector.layer.as_ref().unwrap().scale_percent[1],
        75.0
    );
    assert_eq!(models.inspector.layer.as_ref().unwrap().anchor[0], 320.0);
    assert_eq!(models.inspector.layer.as_ref().unwrap().anchor[1], 180.0);
    assert_eq!(
        models.inspector.layer.as_ref().unwrap().rotation_degrees,
        15.0
    );
    assert_eq!(models.inspector.in_frame, 4.0);
    assert_eq!(models.inspector.out_frame, 22.0);
    assert_eq!(models.inspector.max_frame, 22.0);
    assert_eq!(models.inspector.effects.len(), 1);
    assert_eq!(models.inspector.selected_effect_id, Some(effect_id));
    assert_eq!(models.inspector.effects[0].effect_id, effect_id);
    let blur_property = &models.inspector.effects[0].properties[0];
    assert_eq!(
        blur_property.schema.parameter_id.as_str(),
        "mondrian.effect.builtin.gaussian_blur.radius"
    );
    assert_eq!(blur_property.schema.schema_version, 1);
    assert_eq!(
        blur_property.schema.message_id,
        "mondrian.effect.builtin.gaussian_blur.radius.label"
    );
    assert!(blur_property.path.contains(&effect_id.to_string()));
    assert_eq!(models.inspector.effects[0].label, "高斯模糊");
    assert!(!models.inspector.effects[0].enabled);
    assert_eq!(
        models.node_graph.selected_clip,
        Some(SelectedClipRef { track_id, is_video_track: true, clip_id })
    );
    assert_eq!(models.node_graph.nodes.len(), 3);
    assert_eq!(models.node_graph.edges.len(), 2);
    assert_eq!(models.node_graph.nodes[0].id, "source");
    assert_eq!(models.node_graph.nodes[0].accent, Some(colors.node_source));
    assert_eq!(models.node_graph.nodes[1].id, format!("effect:{effect_id}"));
    assert_eq!(
        models.node_graph.nodes[1].accent,
        Some(colors.effect_filter)
    );
    assert_eq!(
        models.node_graph.selected_node_id,
        Some(format!("effect:{effect_id}"))
    );
    assert_eq!(
        models.node_graph.node_targets,
        vec![
            NodeGraphNodeTarget {
                node_id: "source".to_owned(),
                target: NodeGraphTarget::Clip,
            },
            NodeGraphNodeTarget {
                node_id: format!("effect:{effect_id}"),
                target: NodeGraphTarget::Effect(effect_id),
            },
            NodeGraphNodeTarget {
                node_id: "output".to_owned(),
                target: NodeGraphTarget::Output,
            },
        ]
    );
    assert_eq!(models.node_graph.nodes[1].title, "高斯模糊");
    assert!(models.node_graph.nodes[1].disabled);
    assert_eq!(models.node_graph.nodes[2].id, "output");
    assert_eq!(models.node_graph.nodes[2].accent, Some(colors.node_output));
    assert_eq!(
        models.node_graph.edges[0],
        NodeGraphEdge::new("source", format!("effect:{effect_id}"))
    );
    assert_eq!(
        models.node_graph.edges[1],
        NodeGraphEdge::new(format!("effect:{effect_id}"), "output")
    );
}

#[test]
fn crop_definition_projects_current_parameters_into_inspector() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("Crop inspector");
    let tb = sequence.time_base();
    let mut clip = Clip::new_solid_color(AssetId::new(), Color::WHITE, tt(0, tb), tt(24, tb))
        .expect("valid solid Clip");
    let effect = mondrian_effects::EffectNode::with_defaults(EffectType::Crop);
    let effect_id = effect.id;
    clip.add_effect_node(effect);
    let clip_id = clip.id;
    sequence.video_tracks[0].add_clip(clip).expect("add Crop Clip");
    state.test_set_sequence(Some(sequence));
    assert!(state.select_effect_by_id(clip_id, effect_id).is_some());

    let models = AppUiPanelModels::from_app_state(&state);
    let crop = models
        .inspector
        .effects
        .iter()
        .find(|effect| effect.effect_id == effect_id)
        .expect("Crop inspector section");
    let parameter_ids = crop
        .properties
        .iter()
        .map(|property| property.schema.parameter_id.as_str())
        .collect::<Vec<_>>();

    assert_eq!(crop.label, effect_display_name(&EffectType::Crop));
    assert_eq!(
        parameter_ids,
        vec![
            "mondrian.effect.builtin.crop.left",
            "mondrian.effect.builtin.crop.top",
            "mondrian.effect.builtin.crop.right",
            "mondrian.effect.builtin.crop.bottom",
            "mondrian.effect.builtin.crop.zoom",
            "mondrian.effect.builtin.crop.feather",
        ]
    );
    // The four legacy insets keep their percent bounds; the later Zoom/Feather
    // controls carry bool / output-pixel contracts and stay visible.
    assert!(crop.properties[..4].iter().all(|property| {
        property.hard_min == Some(0.0)
            && property.hard_max == Some(100.0)
            && property.step == Some(0.1)
            && property.is_animatable
    }));
    assert_eq!(crop.properties[4].value, PropertyValue::Bool(false));
    assert!(crop.properties[4].is_animatable);
    assert_eq!(crop.properties[5].value, PropertyValue::Float(0.0));
    assert_eq!(crop.properties[5].hard_min, Some(0.0));
    assert_eq!(crop.properties[5].hard_max, Some(100.0));
    assert_eq!(crop.properties[5].step, Some(0.1));
    assert!(crop.properties[5].is_animatable);
}

#[test]
fn viewer_and_timeline_share_the_sequence_drop_frame_display_contract() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut state = AppState::new();
    let mut sequence = Sequence::new("drop-frame");
    sequence.settings.frame_rate = Rational::FPS_2997;
    sequence.settings.timeline_display =
        TimelineDisplaySettings::timecode(SmpteCountingMode::DropFrame, 107_892);
    state.test_set_sequence(Some(sequence));
    state.seek(1_800).expect("seek");

    let models = AppUiPanelModels::from_app_state(&state);

    assert_eq!(models.viewer.position_label, "01:01:00;02");
    assert_eq!(
        models
            .timeline
            .timeline_display
            .format_frame_offset(models.timeline.playhead_frame)
            .expect("Timeline display label"),
        models.viewer.position_label
    );
}

#[test]
fn app_state_models_attach_viewer_preview_frame_from_source() {
    struct TestPreview;

    impl ViewerPreviewSource for TestPreview {
        fn viewer_preview_for_state(&self, _state: &AppState) -> ViewerPreviewState {
            ViewerPreviewState::Ready(ViewerFrameContent::Raster(
                ViewerFrameImage::new(
                    "test-preview",
                    320,
                    180,
                    mondrian_ui_core::RasterImageColorSpace::Srgb,
                    vec![128; 320 * 180 * 4],
                )
                .expect("preview frame"),
            ))
        }
    }

    let mut state = AppState::new();
    state.test_set_sequence(Some(Sequence::new("edit")));

    let models = AppUiPanelModels::from_app_state_with_asset_folder_thumbnails_and_preview(
        &state,
        None,
        None,
        Some(&TestPreview),
    );

    let ViewerFrameContent::Raster(frame) = models.viewer.frame_content.expect("preview frame")
    else {
        panic!("expected raster preview frame");
    };
    assert_eq!(frame.key, "test-preview");
    assert_eq!(frame.width, 320);
    assert_eq!(frame.height, 180);
    assert_eq!(models.viewer.preview_quality_label, "1/2");
    assert_eq!(models.viewer.preview_resolution_scale, 0.5);
}

#[test]
fn app_state_models_surface_viewer_preview_loading_state() {
    struct LoadingPreview;

    impl ViewerPreviewSource for LoadingPreview {
        fn viewer_preview_for_state(&self, _state: &AppState) -> ViewerPreviewState {
            ViewerPreviewState::Loading
        }
    }

    let mut state = AppState::new();
    state.test_set_sequence(Some(Sequence::new("edit")));

    let models = AppUiPanelModels::from_app_state_with_asset_folder_thumbnails_and_preview(
        &state,
        None,
        None,
        Some(&LoadingPreview),
    );

    assert_eq!(models.viewer.status, "预览准备中");
    assert_eq!(models.viewer.status_tone, ViewerStatusTone::Warning);
    assert!(models.viewer.preview_waiting);
    assert!(models.viewer.frame_content.is_none());
    assert_eq!(models.viewer.empty_message.as_deref(), Some("预览准备中"));
}

#[test]
fn app_state_models_project_typed_preview_blocker_without_reclassification() {
    struct BlockedPreview;

    impl ViewerPreviewSource for BlockedPreview {
        fn viewer_preview_for_state(&self, _state: &AppState) -> ViewerPreviewState {
            ViewerPreviewState::Unavailable(PreviewUnavailability::blocked(
                PreviewOutputStage::MediaResolution,
                "源素材离线",
            ))
        }
    }

    let mut state = AppState::new();
    state.test_set_sequence(Some(Sequence::new("edit")));
    let models = AppUiPanelModels::from_app_state_with_asset_folder_thumbnails_and_preview(
        &state,
        None,
        None,
        Some(&BlockedPreview),
    );

    assert_eq!(models.viewer.status, "预览被阻止");
    assert_eq!(models.viewer.status_tone, ViewerStatusTone::Warning);
    assert_eq!(models.viewer.empty_message.as_deref(), Some("源素材离线"));
    let reason = models.viewer.preview_unavailability.expect("typed blocker");
    assert_eq!(
        reason.disposition(),
        PreviewUnavailabilityDisposition::Blocked
    );
    assert_eq!(reason.stage(), PreviewOutputStage::MediaResolution);
}

#[test]
fn app_state_models_treat_timeline_no_content_as_a_clean_canvas() {
    struct NoContentPreview;

    impl ViewerPreviewSource for NoContentPreview {
        fn viewer_preview_for_state(&self, _state: &AppState) -> ViewerPreviewState {
            ViewerPreviewState::Unavailable(PreviewUnavailability::no_content(
                PreviewOutputStage::TimelineEvaluation,
                "current Timeline position contains no visible elements",
            ))
        }
    }

    let mut state = AppState::new();
    state.test_set_sequence(Some(Sequence::new("edit")));
    let models = AppUiPanelModels::from_app_state_with_asset_folder_thumbnails_and_preview(
        &state,
        None,
        None,
        Some(&NoContentPreview),
    );

    assert_eq!(models.viewer.status, "就绪");
    assert_eq!(models.viewer.status_tone, ViewerStatusTone::Neutral);
    assert!(models.viewer.frame_content.is_none());
    assert!(
        models.viewer.empty_message.is_none(),
        "expected empty Timeline detail to remain diagnostic-only"
    );
}

#[test]
fn app_state_models_project_an_exact_transparent_canvas_as_ready() {
    struct TransparentPreview;

    impl ViewerPreviewSource for TransparentPreview {
        fn viewer_preview_for_state(&self, _state: &AppState) -> ViewerPreviewState {
            ViewerPreviewState::Transparent
        }
    }

    let mut state = AppState::new();
    state.test_set_sequence(Some(Sequence::new("edit")));
    let models = AppUiPanelModels::from_app_state_with_asset_folder_thumbnails_and_preview(
        &state,
        None,
        None,
        Some(&TransparentPreview),
    );

    assert!(models.viewer.transparent_canvas);
    assert!(models.viewer.frame_content.is_none());
    assert!(models.viewer.empty_message.is_none());
    assert_eq!(
        models.viewer.preview_state_kind(),
        crate::app_ui::playback_feedback::ViewerPreviewStateKind::Ready
    );
}

#[test]
fn app_state_models_surface_viewer_color_rejection() {
    struct RejectedPreview;

    impl ViewerPreviewSource for RejectedPreview {
        fn viewer_preview_for_state(&self, _state: &AppState) -> ViewerPreviewState {
            ViewerPreviewState::Unavailable(PreviewUnavailability::blocked(
                PreviewOutputStage::InputColor,
                "test color rejection",
            ))
        }

        fn viewer_color_rejection(&self) -> Option<ViewerPreviewColorRejectionModel> {
            Some(ViewerPreviewColorRejectionModel {
                asset_id: AssetId::new(),
                path: PathBuf::from("E:/media/missing-color-tags.mov"),
                missing_metadata_policy: MissingColorMetadataPolicy::RejectMedia,
                source: InputColorResolutionSource::MissingPolicyRejectMedia,
                override_color_space: None,
                executable_color_space: None,
                working_color_space: WorkingColorSpace::LinearRec2020,
                diagnostic_summary: "source=MissingMetadata,warnings=missing_cicp".to_string(),
                diagnostic_issue_summary: VideoColorDiagnosticIssueSummary {
                    executable_color_space: None,
                    source: mondrian_media::VideoColorSpaceSource::MissingMetadata,
                    method: mondrian_media::VideoColorDetectionMethod::MissingMetadata,
                    confidence: mondrian_media::VideoColorInterpretationConfidence::None,
                    has_raw_cicp_metadata: false,
                    metadata_hint_count: 0,
                    evidence_count: 0,
                    warning_count: 1,
                    multiple_metadata_hints: 0,
                    ignored_metadata_hints: 0,
                    metadata_hint_overrides_cicp_tags: 0,
                    lower_priority_metadata_hints: 0,
                    ignored_lower_priority_metadata_hints: 0,
                    partial_cicp_tags: 0,
                    missing_cicp_tags: 1,
                    unsupported_cicp_tags: 0,
                    decoder_unavailable: 0,
                    hdr_side_data_count: 0,
                    has_mastering_display_metadata: false,
                    has_content_light_metadata: false,
                    has_dynamic_hdr10_plus: false,
                    has_dolby_vision_config: false,
                    has_icc_profile: false,
                    icc_cicp_mismatch: 0,
                    icc_profile_unmapped: 0,
                    has_user_visible_warnings: true,
                },
            })
        }
    }

    let mut state = AppState::new();
    state.test_set_sequence(Some(Sequence::new("edit")));

    let models = AppUiPanelModels::from_app_state_with_asset_folder_thumbnails_and_preview(
        &state,
        None,
        None,
        Some(&RejectedPreview),
    );

    assert_eq!(models.viewer.status, "色彩解释被拒绝");
    assert_eq!(models.viewer.status_tone, ViewerStatusTone::Warning);
    assert!(models.viewer.frame_content.is_none());
    assert!(models.viewer.color_rejection.is_some());
    let empty = models.viewer.empty_message.as_deref().expect("empty message");
    assert!(empty.contains("色彩解释被拒绝"));
    assert!(empty.contains("missing-color-tags.mov"));
    assert!(empty.contains("MissingPolicyRejectMedia"));
    assert!(empty.contains("检测：MissingMetadata / None / warnings 1"));
    assert!(empty.contains("问题：missing-cicp 1"));
    assert!(empty.contains("missing_cicp"));

    let english =
        crate::app_ui::localization::Localizer::new(crate::app_ui::localization::AppUiLocale::EnUs)
            .expect("English catalog");
    let localized =
        AppUiPanelModels::from_app_state_with_asset_folder_thumbnails_preview_and_locale(
            &state,
            None,
            None,
            Some(&RejectedPreview),
            Some(&english),
            LayerCurveChannel::default(),
        );
    assert_eq!(localized.viewer.status, "Color interpretation rejected");
    assert_eq!(localized.viewer.fit_label, "Fit");
    let detail = localized.viewer.empty_message.as_deref().expect("localized detail");
    assert!(detail.contains("Asset:"));
    assert!(detail.contains("missing-color-tags.mov"));
    assert!(detail.contains("Detection:"));
    assert!(detail.contains("Issues:"));
}

#[test]
fn viewer_localized_status_and_frame_count_cover_playback_and_failure_states() {
    let english =
        crate::app_ui::localization::Localizer::new(crate::app_ui::localization::AppUiLocale::EnUs)
            .expect("English catalog");
    assert_eq!(
        viewer_status(false, true, false, None, Some(&english)).0,
        "Preparing preview"
    );
    assert_eq!(
        viewer_status(
            false,
            false,
            false,
            Some(PreviewUnavailabilityDisposition::Blocked),
            Some(&english)
        )
        .0,
        "Preview blocked"
    );
    assert_eq!(
        viewer_status(
            false,
            false,
            false,
            Some(PreviewUnavailabilityDisposition::Failed),
            Some(&english)
        )
        .0,
        "Preview failed"
    );
    assert_eq!(
        viewer_status(true, false, false, None, Some(&english)).0,
        "Playing"
    );
    assert_eq!(
        viewer_status(false, false, false, None, Some(&english)).0,
        "Ready"
    );
    assert_eq!(viewer_frame_count(1, Some(&english)), "1 frame");
    let two_frames = viewer_frame_count(2, Some(&english));
    assert!(two_frames.contains('2'));
    assert!(two_frames.ends_with(" frames"));
}

#[test]
fn app_state_models_keep_stale_viewer_preview_frame_visible() {
    struct StalePreview;

    impl ViewerPreviewSource for StalePreview {
        fn viewer_preview_for_state(&self, _state: &AppState) -> ViewerPreviewState {
            ViewerPreviewState::Stale(ViewerFrameContent::Raster(
                ViewerFrameImage::new(
                    "stale-preview",
                    320,
                    180,
                    mondrian_ui_core::RasterImageColorSpace::Srgb,
                    vec![96; 320 * 180 * 4],
                )
                .expect("stale preview frame"),
            ))
        }
    }

    let mut state = AppState::new();
    state.test_set_sequence(Some(Sequence::new("edit")));

    let models = AppUiPanelModels::from_app_state_with_asset_folder_thumbnails_and_preview(
        &state,
        None,
        None,
        Some(&StalePreview),
    );

    let ViewerFrameContent::Raster(frame) =
        models.viewer.frame_content.expect("stale frame remains visible")
    else {
        panic!("expected raster stale preview frame");
    };
    assert_eq!(models.viewer.status, "预览准备中");
    assert_eq!(models.viewer.status_tone, ViewerStatusTone::Warning);
    assert!(models.viewer.preview_waiting);
    assert_eq!(frame.key, "stale-preview");
    assert_eq!(models.viewer.empty_message, None);
}

#[test]
fn scopes_model_exposes_gpu_registry_keys_only_for_external_viewer_frames() {
    struct ExternalPreview;

    impl ViewerPreviewSource for ExternalPreview {
        fn viewer_preview_for_state(&self, _state: &AppState) -> ViewerPreviewState {
            ViewerPreviewState::Ready(ViewerFrameContent::ExternalTexture(
                ViewerExternalTextureFrame::new("viewer-current", 320, 180)
                    .expect("external frame"),
            ))
        }
    }

    let mut state = AppState::new();
    state.test_set_sequence(Some(Sequence::new("edit")));
    let external = AppUiPanelModels::from_app_state_with_asset_folder_thumbnails_and_preview(
        &state,
        None,
        None,
        Some(&ExternalPreview),
    );
    let textures = external.scopes.textures.expect("GPU scope texture keys");
    assert_eq!(
        textures.waveform,
        crate::app_ui::scopes::WAVEFORM_TEXTURE_KEY
    );

    let cpu = AppUiPanelModels::from_app_state(&state);
    assert!(cpu.scopes.textures.is_none());
}

#[test]
fn app_state_models_do_not_request_viewer_preview_without_sequence() {
    struct UnexpectedPreview;

    impl ViewerPreviewSource for UnexpectedPreview {
        fn viewer_preview_for_state(&self, _state: &AppState) -> ViewerPreviewState {
            ViewerPreviewState::Ready(ViewerFrameContent::Raster(
                ViewerFrameImage::new(
                    "unexpected-preview",
                    320,
                    180,
                    mondrian_ui_core::RasterImageColorSpace::Srgb,
                    vec![128; 320 * 180 * 4],
                )
                .expect("preview frame"),
            ))
        }
    }

    let state = AppState::new();

    let models = AppUiPanelModels::from_app_state_with_asset_folder_thumbnails_and_preview(
        &state,
        None,
        None,
        Some(&UnexpectedPreview),
    );

    assert!(!models.viewer.enabled);
    assert!(models.viewer.frame_content.is_none());
    assert_eq!(models.viewer.empty_message.as_deref(), Some("未载入序列"));
}

#[test]
fn app_state_models_label_full_resolution_viewer_preview_scale() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("edit");
    sequence.settings.preview.resolution_scale = 1.0;
    state.test_set_sequence(Some(sequence));

    let models = AppUiPanelModels::from_app_state(&state);

    assert_eq!(models.viewer.preview_quality_label, "1/1");
    assert_eq!(models.viewer.preview_resolution_scale, 1.0);
    assert_eq!(models.viewer.reduced_preview_quality_label, None);
}

#[test]
fn app_state_models_report_playback_reduction_without_changing_the_sequence() {
    use crate::app::execution_resource_coordination::ExecutionResourcePressure;
    let mut state = AppState::new();
    let mut sequence = Sequence::new("edit");
    sequence.settings.preview.resolution_scale = 0.125;
    state.test_set_sequence(Some(sequence));
    state.observe_execution_resource_pressure(ExecutionResourcePressure::Critical);
    let viewer = ViewerPanelModel::from_app_state(&state);
    assert_eq!(viewer.preview_quality_label, "1/8");
    assert_eq!(
        viewer.reduced_preview_quality_label.as_deref(),
        Some("1/32")
    );
    assert_eq!(viewer.preview_resolution_scale, 0.125);
    assert_eq!(
        state.active_sequence().expect("sequence").settings.preview.resolution_scale,
        0.125
    );
}

#[test]
fn app_state_models_clamp_viewer_preview_scale_label() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("edit");
    sequence.settings.preview.resolution_scale = 0.0;
    state.test_set_sequence(Some(sequence));

    let models = AppUiPanelModels::from_app_state(&state);

    assert_eq!(models.viewer.preview_quality_label, "1/8");
    assert_eq!(models.viewer.preview_resolution_scale, 0.125);
}

#[test]
fn app_state_models_read_opacity_keyframes_as_curve_points() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("edit");
    let tb = sequence.time_base();
    let mut clip = Clip::new(AssetId::new(), tt(10, tb), tt(20, tb)).expect("valid clip");
    let clip_id = clip.id;
    let track_id = sequence.video_tracks[0].id;

    clip.apply_property_mutation(PropertyMutation::SetKeyframe {
        path: Transform2D::OPACITY_PATH.to_string(),
        keyframe: Keyframe::linear(tt(0, tb), PropertyValue::Float(0.0)),
    })
    .expect("set start opacity");
    clip.apply_property_mutation(PropertyMutation::SetKeyframe {
        path: Transform2D::OPACITY_PATH.to_string(),
        keyframe: Keyframe::linear(tt(10, tb), PropertyValue::Float(0.5)),
    })
    .expect("set mid opacity");
    clip.apply_property_mutation(PropertyMutation::SetKeyframe {
        path: Transform2D::OPACITY_PATH.to_string(),
        keyframe: Keyframe::linear(tt(20, tb), PropertyValue::Float(1.0)),
    })
    .expect("set end opacity");

    sequence.video_tracks[0].add_clip(clip).expect("add clip");
    state.test_set_sequence(Some(sequence));
    state.selection.selected_clips.push(SelectedClipRef {
        track_id,
        is_video_track: true,
        clip_id,
    });

    let models = AppUiPanelModels::from_app_state(&state);

    let opacity_curve = models.inspector.layer_curve.expect("opacity curve");
    assert_eq!(
        opacity_curve.keys.iter().map(|key| key.point).collect::<Vec<_>>(),
        vec![
            CurvePoint::new(0.0, 0.0),
            CurvePoint::new(0.5, 0.5),
            CurvePoint::new(1.0, 1.0),
        ]
    );
    assert!(opacity_curve.keys.iter().all(|key| key.keyframe_id.is_some()));
    assert_eq!(opacity_curve.display_points.len(), 129);
}

#[test]
fn flat_layer_curve_uses_project_extent_for_initial_value_view() {
    let sequence = Sequence::new("Layer curve view");
    let clip = Clip::new_solid_color(
        AssetId::new(),
        Color::WHITE,
        TimelineTime::ZERO,
        TimelineTime::ONE,
    )
    .unwrap();
    let resolution = sequence.settings.resolution;
    let graph = LayerCurveChannel::PositionY
        .project(&clip, sequence.time_base(), TimelineTime::ZERO, resolution)
        .unwrap();
    assert_eq!(graph.channel_index, 1);
    let value = graph.display_points[0].y;
    let visible = graph.value_axis.soft_range();
    let half_height = f64::from(resolution.height) / 2.0;
    assert!(visible.min <= value - half_height);
    assert!(visible.max >= value + half_height);
    let hard = graph.value_axis.hard_range();
    assert!((hard.min..=hard.max).contains(&value));
}

#[test]
fn app_state_models_synthesize_opacity_curve_endpoints_from_evaluated_values() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("edit");
    let tb = sequence.time_base();
    let mut clip = Clip::new(AssetId::new(), tt(10, tb), tt(20, tb)).expect("valid clip");
    let clip_id = clip.id;
    let track_id = sequence.video_tracks[0].id;

    clip.apply_property_mutation(PropertyMutation::SetKeyframe {
        path: Transform2D::OPACITY_PATH.to_string(),
        keyframe: Keyframe::linear(tt(10, tb), PropertyValue::Float(0.5)),
    })
    .expect("set midpoint opacity");

    sequence.video_tracks[0].add_clip(clip).expect("add clip");
    state.test_set_sequence(Some(sequence));
    state.selection.selected_clips.push(SelectedClipRef {
        track_id,
        is_video_track: true,
        clip_id,
    });

    let models = AppUiPanelModels::from_app_state(&state);

    let opacity_curve = models.inspector.layer_curve.expect("opacity curve");
    assert_eq!(
        opacity_curve.keys.iter().map(|key| key.point).collect::<Vec<_>>(),
        vec![
            CurvePoint::new(0.0, 0.5),
            CurvePoint::new(0.5, 0.5),
            CurvePoint::new(1.0, 0.5),
        ]
    );
    assert_eq!(
        opacity_curve
            .keys
            .iter()
            .map(|key| key.keyframe_id.is_some())
            .collect::<Vec<_>>(),
        vec![false, true, false]
    );
}

#[test]
fn asset_panel_model_reads_project_library() {
    let root = unique_temp_dir("asset-panel-model");
    let library = AssetLibrary::open(root.clone()).expect("open asset library");
    let asset_id = library
        .create_solid_color_asset(Some("Brand Purple"))
        .expect("create solid color asset");
    let mut state = AppState::new();
    state.test_set_asset_library(Some(library));

    let models = AppUiPanelModels::from_app_state(&state);

    assert_eq!(models.assets.items.len(), 1);
    assert_eq!(
        models.assets.filter_placeholder.as_deref(),
        Some("搜索素材")
    );
    let item = &models.assets.items[0];
    assert_eq!(item.title, "Brand Purple");
    assert_eq!(badge_labels(item), ["图片"]);
    assert!(item.icon.is_some());
    assert!(item.select_action.is_none());
    assert_eq!(item.drag_payload, Some(DragPayload::Asset(asset_id)));
    let action = item.activate_action.as_ref().expect("activate action");
    let Action::Custom { namespace, name, payload } = action else {
        panic!("expected asset custom action, got {action:?}");
    };
    assert_eq!(namespace, ASSET_NAMESPACE);
    assert_eq!(name, ASSET_PREPARE_DRAG);
    let payload: AssetsPrepareDragPayload =
        serde_json::from_value(payload.clone()).expect("asset drag payload");
    assert_eq!(payload.asset_id, asset_id);
    assert_eq!(item.context_menu_items.len(), 1);
    assert_eq!(item.context_menu_items[0].label, "删除素材");
    assert!(item.context_menu_items[0].icon.is_some());
    let Action::Custom { namespace, name, payload } =
        item.context_menu_items[0].action().expect("asset delete action")
    else {
        panic!("expected asset delete custom action");
    };
    assert_eq!(namespace, ASSET_NAMESPACE);
    assert_eq!(name, ASSET_REMOVE_ENTRIES);
    let payload: AssetsDeleteSelectionPayload =
        serde_json::from_value(payload.clone()).expect("asset delete payload");
    assert_eq!(payload.asset_ids, vec![asset_id]);
    assert!(payload.folder_ids.is_empty());

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn asset_panel_model_attaches_available_thumbnails_to_asset_cards() {
    struct TestThumbnails;

    impl AssetThumbnailSource for TestThumbnails {
        fn thumbnail_for_asset(&self, asset: &AssetRecord) -> AssetThumbnailState {
            AssetThumbnailState::Ready(
                RasterImage::new(
                    format!("test-thumb:{}", asset.id),
                    2,
                    2,
                    mondrian_ui_core::RasterImageColorSpace::Srgb,
                    vec![0, 0, 0, 255, 80, 0, 0, 255, 0, 80, 0, 255, 0, 0, 80, 255],
                )
                .expect("valid test thumbnail"),
            )
        }
    }

    let root = unique_temp_dir("asset-panel-thumbnails");
    let library = AssetLibrary::open(root.clone()).expect("open asset library");
    let asset_id = library
        .create_solid_color_asset(Some("Brand Purple"))
        .expect("create solid color asset");
    let mut state = AppState::new();
    state.test_set_asset_library(Some(library));

    let models = AppUiPanelModels::from_app_state_with_asset_folder_and_thumbnails(
        &state,
        None,
        Some(&TestThumbnails),
    );

    let thumbnail = models.assets.items[0].thumbnail.as_ref().expect("thumbnail");
    assert_eq!(thumbnail.key, format!("test-thumb:{asset_id}"));
    assert_eq!((thumbnail.width, thumbnail.height), (2, 2));

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn asset_panel_model_maps_thumbnail_loading_and_failed_states() {
    struct TestThumbnails(AssetThumbnailState);

    impl AssetThumbnailSource for TestThumbnails {
        fn thumbnail_for_asset(&self, _asset: &AssetRecord) -> AssetThumbnailState {
            self.0.clone()
        }
    }

    let root = unique_temp_dir("asset-panel-thumbnail-states");
    let library = AssetLibrary::open(root.clone()).expect("open asset library");
    library
        .create_solid_color_asset(Some("Brand Purple"))
        .expect("create solid color asset");
    let mut state = AppState::new();
    state.test_set_asset_library(Some(library));

    let loading = AppUiPanelModels::from_app_state_with_asset_folder_and_thumbnails(
        &state,
        None,
        Some(&TestThumbnails(AssetThumbnailState::Loading)),
    );
    assert_eq!(
        loading.assets.items[0].thumbnail_status,
        mondrian_ui_widgets::AssetGridThumbnailStatus::Loading
    );

    let failed = AppUiPanelModels::from_app_state_with_asset_folder_and_thumbnails(
        &state,
        None,
        Some(&TestThumbnails(AssetThumbnailState::Failed(
            AssetThumbnailFailure::new(AssetThumbnailFailureReason::DecodeFailed, "test failure"),
        ))),
    );
    assert_eq!(
        failed.assets.items[0].thumbnail_status,
        mondrian_ui_widgets::AssetGridThumbnailStatus::Failed
    );

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn asset_panel_model_shows_top_level_folders_before_root_assets() {
    let root = unique_temp_dir("asset-panel-folders");
    let library = AssetLibrary::open(root.clone()).expect("open asset library");
    let folder_id = library.create_folder("Rushes", None).expect("create folder");
    let _nested_id =
        library.create_folder("Nested", Some(&folder_id)).expect("create nested folder");
    let filed_asset_id = library
        .create_solid_color_asset(Some("Filed Solid"))
        .expect("create filed solid");
    library
        .move_asset_to_folder(filed_asset_id, Some(&folder_id))
        .expect("move into folder");
    let root_asset_id = library
        .create_adjustment_layer_asset(Some("Root Adjustment"))
        .expect("create root adjustment");
    let mut state = AppState::new();
    state.test_set_asset_library(Some(library));

    let models = AppUiPanelModels::from_app_state(&state);

    assert_eq!(models.assets.items.len(), 2);
    let folder = &models.assets.items[0];
    assert_eq!(folder.id, format!("folder:{folder_id}"));
    assert_eq!(folder.title, "Rushes");
    assert!(folder.subtitle.is_empty());
    assert_eq!(badge_labels(folder), ["2 项"]);
    assert!(folder.icon.is_some());
    assert_eq!(
        folder.drag_payload,
        Some(DragPayload::AssetFolder(folder_id.clone()))
    );
    assert_eq!(folder.context_menu_items.len(), 1);
    assert_eq!(folder.context_menu_items[0].label, "删除文件夹");
    assert!(folder.context_menu_items[0].icon.is_some());
    let Action::Custom { namespace, name, payload } =
        folder.context_menu_items[0].action().expect("asset folder delete action")
    else {
        panic!("expected asset folder delete custom action");
    };
    assert_eq!(namespace, ASSET_NAMESPACE);
    assert_eq!(name, ASSET_REMOVE_ENTRIES);
    let payload: AssetsDeleteSelectionPayload =
        serde_json::from_value(payload.clone()).expect("folder delete payload");
    assert!(payload.asset_ids.is_empty());
    assert_eq!(payload.folder_ids, vec![folder_id.clone()]);
    let action = folder.activate_action.as_ref().expect("folder activate action");
    let Action::Custom { namespace, name, payload } = action else {
        panic!("expected asset folder custom action, got {action:?}");
    };
    assert_eq!(namespace, APP_SHELL_NAMESPACE);
    assert_eq!(name, APP_SHELL_ASSET_BROWSER_OPEN_FOLDER);
    let payload: AssetsOpenFolderPayload =
        serde_json::from_value(payload.clone()).expect("folder open payload");
    assert_eq!(payload.folder_id.as_deref(), Some(folder_id.as_str()));

    let asset = &models.assets.items[1];
    assert_eq!(asset.title, "Root Adjustment");
    assert_eq!(badge_labels(asset), ["序列"]);
    assert_eq!(asset.drag_payload, Some(DragPayload::Asset(root_asset_id)));
    assert!(
        !models.assets.items.iter().any(|item| item.title == "Nested"),
        "root asset view should not flatten nested folders"
    );
    assert!(
        !models.assets.items.iter().any(|item| item.title == "Filed Solid"),
        "root asset view should not flatten assets inside folders"
    );

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn asset_browser_locale_changes_copy_without_changing_folder_or_asset_actions() {
    let root = unique_temp_dir("asset-panel-localization");
    let library = AssetLibrary::open(root.clone()).expect("open asset library");
    let folder_id = library.create_folder("Rushes", None).expect("create folder");
    let asset_id = library.create_solid_color_asset(Some("Slate")).expect("create solid color");
    library
        .move_asset_to_folder(asset_id, Some(&folder_id))
        .expect("move into folder");
    let english =
        crate::app_ui::localization::Localizer::new(crate::app_ui::localization::AppUiLocale::EnUs)
            .expect("English catalog");
    let chinese =
        crate::app_ui::localization::Localizer::new(crate::app_ui::localization::AppUiLocale::ZhCn)
            .expect("Chinese catalog");
    let english_root = AssetGridModel::from_asset_library_in_folder_with_thumbnails_and_locale(
        Some(&library),
        None,
        None,
        AssetProxyProjection::Intent(None),
        None,
        Some(&english),
    );
    let chinese_root = AssetGridModel::from_asset_library_in_folder_with_thumbnails_and_locale(
        Some(&library),
        None,
        None,
        AssetProxyProjection::Intent(None),
        None,
        Some(&chinese),
    );
    assert_eq!(english_root.subtitle, "Project library");
    assert_eq!(
        english_root.empty_state_copy[0],
        "Double-click to import media"
    );
    assert_eq!(chinese_root.empty_state_copy[2], "没有匹配的素材");
    assert_eq!(
        english_root.filter_placeholder.as_deref(),
        Some("Search assets")
    );
    assert_eq!(english_root.items[0].title, "Rushes");
    assert_eq!(badge_labels(&english_root.items[0]), ["1 item"]);
    assert!(badge_labels(&chinese_root.items[0])[0].contains('1'));
    assert!(badge_labels(&chinese_root.items[0])[0].ends_with(" 项"));
    assert_eq!(
        english_root.items[0].activate_action,
        chinese_root.items[0].activate_action
    );
    assert_eq!(
        english_root.items[0].drag_payload,
        chinese_root.items[0].drag_payload
    );
    assert_eq!(
        english_root.items[0].context_menu_items[0].label,
        "Delete folder"
    );
    assert_eq!(
        chinese_root.items[0].context_menu_items[0].label,
        "删除文件夹"
    );
    assert_eq!(
        english_root.items[0].context_menu_items[0].action(),
        chinese_root.items[0].context_menu_items[0].action()
    );
    assert_eq!(english_root.context_menu_items[0].label, "Import media...");
    assert_eq!(chinese_root.context_menu_items[0].label, "导入媒体...");
    assert_eq!(
        english_root.context_menu_items[0].action(),
        chinese_root.context_menu_items[0].action()
    );

    let english_folder = AssetGridModel::from_asset_library_in_folder_with_thumbnails_and_locale(
        Some(&library),
        Some(&folder_id),
        None,
        AssetProxyProjection::Intent(None),
        None,
        Some(&english),
    );
    let chinese_folder = AssetGridModel::from_asset_library_in_folder_with_thumbnails_and_locale(
        Some(&library),
        Some(&folder_id),
        None,
        AssetProxyProjection::Intent(None),
        None,
        Some(&chinese),
    );
    assert_eq!(english_folder.subtitle, "Project library / Rushes");
    assert_eq!(english_folder.items[0].title, "All assets");
    assert_eq!(
        english_folder.items[0].activate_action,
        chinese_folder.items[0].activate_action
    );
    assert_eq!(english_folder.items[1].title, "Slate");
    assert_eq!(badge_labels(&english_folder.items[1]), ["Solid color"]);
    assert_eq!(badge_labels(&chinese_folder.items[1]), ["图片"]);
    assert_eq!(
        english_folder.items[1].drag_payload,
        chinese_folder.items[1].drag_payload
    );
    assert_eq!(
        english_folder.items[1].activate_action,
        chinese_folder.items[1].activate_action
    );

    drop(library);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn asset_panel_model_can_show_one_folder_with_parent_navigation() {
    let root = unique_temp_dir("asset-panel-folder-view");
    let library = AssetLibrary::open(root.clone()).expect("open asset library");
    let folder_id = library.create_folder("Rushes", None).expect("create folder");
    let nested_id = library
        .create_folder("Selects", Some(&folder_id))
        .expect("create nested folder");
    let filed_asset_id = library
        .create_solid_color_asset(Some("Filed Solid"))
        .expect("create filed solid");
    library
        .move_asset_to_folder(filed_asset_id, Some(&folder_id))
        .expect("move into folder");
    let nested_asset_id = library
        .create_adjustment_layer_asset(Some("Nested Adjustment"))
        .expect("create nested asset");
    library
        .move_asset_to_folder(nested_asset_id, Some(&nested_id))
        .expect("move into nested folder");
    let _root_asset_id = library
        .create_adjustment_layer_asset(Some("Root Adjustment"))
        .expect("create root adjustment");
    let mut state = AppState::new();
    state.test_set_asset_library(Some(library));

    let models = AppUiPanelModels::from_app_state_with_asset_folder(&state, Some(&folder_id));

    assert_eq!(models.assets.subtitle, "项目素材库 / Rushes");
    assert_eq!(
        models.assets.current_folder_id.as_deref(),
        Some(folder_id.as_str())
    );
    assert_eq!(models.assets.items.len(), 3);

    let parent = &models.assets.items[0];
    assert_eq!(parent.id, "asset-folder-up");
    assert_eq!(parent.title, "全部素材");
    assert!(parent.subtitle.is_empty());
    assert_eq!(badge_labels(parent), ["全部"]);
    let Action::Custom { namespace, name, payload } =
        parent.activate_action.as_ref().expect("parent activate action")
    else {
        panic!("expected parent navigation action");
    };
    assert_eq!(namespace, APP_SHELL_NAMESPACE);
    assert_eq!(name, APP_SHELL_ASSET_BROWSER_OPEN_FOLDER);
    let payload: AssetsOpenFolderPayload =
        serde_json::from_value(payload.clone()).expect("parent open payload");
    assert_eq!(payload.folder_id, None);
    assert!(parent.context_menu_items.is_empty());

    let nested = &models.assets.items[1];
    assert_eq!(nested.id, format!("folder:{nested_id}"));
    assert_eq!(nested.title, "Selects");
    assert!(nested.subtitle.is_empty());
    assert_eq!(badge_labels(nested), ["1 项"]);
    assert_eq!(
        nested.drag_payload,
        Some(DragPayload::AssetFolder(nested_id.clone()))
    );
    assert_eq!(nested.context_menu_items.len(), 1);
    let Action::Custom { namespace, name, payload } =
        nested.context_menu_items[0].action().expect("nested folder delete action")
    else {
        panic!("expected nested folder delete custom action");
    };
    assert_eq!(namespace, ASSET_NAMESPACE);
    assert_eq!(name, ASSET_REMOVE_ENTRIES);
    let payload: AssetsDeleteSelectionPayload =
        serde_json::from_value(payload.clone()).expect("nested folder delete payload");
    assert!(payload.asset_ids.is_empty());
    assert_eq!(payload.folder_ids, vec![nested_id]);

    let asset = &models.assets.items[2];
    assert_eq!(asset.title, "Filed Solid");
    assert_eq!(asset.drag_payload, Some(DragPayload::Asset(filed_asset_id)));
    assert!(
        !models.assets.items.iter().any(|item| item.title == "Root Adjustment"),
        "folder view should not include root assets"
    );
    assert!(
        !models.assets.items.iter().any(|item| item.title == "Nested Adjustment"),
        "folder view should not flatten assets from nested folders"
    );

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn asset_panel_empty_library_uses_true_empty_grid_state() {
    let root = unique_temp_dir("asset-panel-empty-library");
    let library = AssetLibrary::open(root.clone()).expect("open asset library");
    let mut state = AppState::new();
    state.test_set_asset_library(Some(library));

    let models = AppUiPanelModels::from_app_state(&state);

    assert!(models.assets.items.is_empty());
    assert!(models.assets.accepts_file_drop);

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn effect_panel_model_keeps_catalog_browsable_without_apply_target() {
    let model = PanelListModel::from_effect_registry(None);

    assert!(model.subtitle.is_empty());
    assert_eq!(model.filter_placeholder.as_deref(), Some("搜索效果"));
    assert!(model.items.iter().all(|item| item.select_action.is_none()));
    assert!(model.items.iter().all(|item| item.activate_action.is_none()));
    assert!(model.items.iter().all(|item| item.icon.is_none()));
    assert!(model.items.iter().all(|item| item.badge.is_none()));
    assert!(model.items.iter().all(|item| item.subtitle.is_empty()));
    assert!(model.items.iter().any(|item| {
        item.title == "颜色" && item.tree_depth == 0 && item.tree_expanded == Some(true)
    }));
    assert!(model
        .items
        .iter()
        .any(|item| { item.tree_depth > 0 && item.tree_expanded.is_none() && !item.disabled }));
}

#[test]
fn effect_panel_localizes_labels_while_preserving_tree_and_action_identity() {
    let state = AppState::new();
    let localizer =
        crate::app_ui::localization::Localizer::new(crate::app_ui::localization::AppUiLocale::EnUs)
            .expect("English catalog");
    let model = PanelListModel::from_app_effect_registry_with_localizer(&state, Some(&localizer));
    assert_eq!(model.title, "Effects");
    assert_eq!(model.filter_placeholder.as_deref(), Some("Search effects"));
    let root_categories: Vec<&str> = model
        .items
        .iter()
        .filter(|item| item.tree_depth == 0 && item.tree_expanded.is_some())
        .map(|item| item.title.as_str())
        .collect();
    assert!(
        root_categories.starts_with(&["Color", "Transform", "Keying"]),
        "built-in roots must retain their order when extension tests register extra roots: {root_categories:?}"
    );
    let color = model
        .items
        .iter()
        .find(|item| item.title == "Color")
        .expect("translated Color category");
    assert_eq!(color.tree_id.as_deref(), Some("颜色"));
    assert!(model.items.iter().any(|item| item.title == "Gaussian Blur"));
    assert!(model.items.iter().all(|item| item.activate_action.is_none()));

    let target = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: true,
        clip_id: ClipId::new(),
    };
    let english = PanelListModel::effect_registry_model(Some(target), None, Some(&localizer));
    let chinese_localizer =
        crate::app_ui::localization::Localizer::new(crate::app_ui::localization::AppUiLocale::ZhCn)
            .expect("Chinese catalog");
    let chinese =
        PanelListModel::effect_registry_model(Some(target), None, Some(&chinese_localizer));
    let english_blur = english
        .items
        .iter()
        .find(|item| item.title == "Gaussian Blur")
        .expect("English blur");
    let chinese_blur = chinese
        .items
        .iter()
        .find(|item| item.title == "高斯模糊")
        .expect("Chinese blur");
    assert_eq!(english_blur.activate_action, chinese_blur.activate_action);
    assert!(english_blur.activate_action.is_some());
}

#[test]
fn vector_motion_reports_title_only_availability_and_inserts_before_raster_effects() {
    use mondrian_effects::EffectType;
    let mut sequence = Sequence::new("Title geometry");
    let track_id = sequence.video_tracks[0].id;
    let tb = sequence.time_base();
    let media = Clip::new(AssetId::new(), tt(0, tb), tt(20, tb)).unwrap();
    let title = Clip::new_basic_title(
        "Title",
        mondrian_core::default_basic_title_font_family(),
        tt(20, tb),
        tt(20, tb),
    )
    .unwrap();
    let media_id = media.id;
    let title_id = title.id;
    sequence.video_tracks[0].add_clip(media).unwrap();
    sequence.video_tracks[0].add_clip(title).unwrap();
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    let select = |clip_id| SelectedClipRef { track_id, is_video_track: true, clip_id };
    state.selection.selected_clips = vec![select(media_id)];
    for (locale, name, reason) in [
        (
            AppUiLocale::EnUs,
            "Vector Motion",
            "Requires an editable title",
        ),
        (AppUiLocale::ZhCn, "矢量运动", "仅可用于可编辑的标题"),
    ] {
        let localizer = Localizer::new(locale).unwrap();
        let panel =
            PanelListModel::from_app_effect_registry_with_localizer(&state, Some(&localizer));
        let item = panel.items.iter().find(|row| row.title == name).unwrap();
        assert!(item.disabled && item.activate_action.is_none());
        assert_eq!(item.subtitle, reason);
    }
    assert!(state.add_effect_to_clip(media_id, EffectType::VectorMotion).is_err());
    state.selection.selected_clips = vec![select(title_id)];
    let panel = PanelListModel::from_app_effect_registry(&state);
    let item = panel.items.iter().find(|row| row.title == "矢量运动").unwrap();
    assert!(!item.disabled && item.activate_action.is_some());
    let pixel = state.add_effect_to_clip(title_id, EffectType::Sharpen).unwrap();
    let motion = state.add_effect_to_clip(title_id, EffectType::VectorMotion).unwrap();
    let title = state.active_sequence().unwrap().find_clip(title_id).unwrap();
    assert_eq!([title.effects[0].id, title.effects[1].id], [motion, pixel]);
}

#[test]
fn effect_panel_model_adds_effect_actions_for_selected_video_clip() {
    let mut sequence = Sequence::new("edit");
    let tb = sequence.time_base();
    let clip = Clip::new(AssetId::new(), tt(0, tb), tt(30, tb)).expect("valid clip");
    let clip_id = clip.id;
    let track_id = sequence.video_tracks[0].id;
    sequence.video_tracks[0].add_clip(clip).expect("add video clip");
    let selection = SelectedClipRef { track_id, is_video_track: true, clip_id };

    let model = PanelListModel::from_effect_registry(Some(selection));

    assert!(model.subtitle.is_empty());
    assert!(model.items.iter().all(|item| item.icon.is_none()));
    assert!(model.items.iter().all(|item| item.badge.is_none()));
    assert!(model.items.iter().all(|item| item.subtitle.is_empty()));
    assert!(model.items.iter().any(|item| item.tree_expanded.is_some()));
    let action = model
        .items
        .iter()
        .find_map(|item| item.activate_action.as_ref())
        .expect("effect activate action");
    let Action::Custom { namespace, name, payload } = action else {
        panic!("expected effect custom action, got {action:?}");
    };
    assert_eq!(namespace, VISUAL_EFFECT_NAMESPACE);
    assert_eq!(name, VISUAL_EFFECT_ADD_TO_CLIP);
    let payload: VisualEffectAddToClipPayload =
        serde_json::from_value(payload.clone()).expect("effect add payload");
    assert_eq!(payload.clip_id, clip_id);
}

#[test]
fn effect_panel_model_keeps_category_rows_separate_from_effect_apply_rows() {
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: true,
        clip_id: ClipId::new(),
    };

    let model = PanelListModel::from_effect_registry(Some(selection));

    let color_category = model
        .items
        .iter()
        .find(|item| item.title == "颜色" && item.tree_depth == 0)
        .expect("top-level color category");
    assert_eq!(color_category.tree_id.as_deref(), Some("颜色"));
    assert_eq!(color_category.tree_expanded, Some(true));
    assert!(color_category.activate_action.is_none());

    let blur_effect = model
        .items
        .iter()
        .find(|item| item.title == effect_display_name(&EffectType::GaussianBlur))
        .expect("Gaussian blur effect row");
    assert_eq!(
        blur_effect.tree_depth,
        EffectType::GaussianBlur.category_path().len() as u8
    );
    assert!(blur_effect.tree_id.is_none());
    assert!(blur_effect.tree_expanded.is_none());
    assert!(blur_effect.activate_action.is_some());
    assert_eq!(model.filter_placeholder.as_deref(), Some("搜索效果"));
    assert_eq!(
        blur_effect.title,
        effect_display_name(&EffectType::GaussianBlur)
    );
}

#[test]
fn effects_add_refreshes_inspector_and_node_graph_selection_models() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("edit");
    let tb = sequence.time_base();
    let clip = Clip::new(AssetId::new(), tt(0, tb), tt(30, tb)).expect("valid clip");
    let clip_id = clip.id;
    let track_id = sequence.video_tracks[0].id;
    sequence.video_tracks[0].add_clip(clip).expect("add video clip");
    state.test_set_sequence(Some(sequence));
    state.selection.selected_clips.push(SelectedClipRef {
        track_id,
        is_video_track: true,
        clip_id,
    });

    state
        .dispatch_action(visual_effect_add_to_clip_action(
            VisualEffectAddToClipPayload { clip_id, effect_type: EffectType::GaussianBlur },
        ))
        .expect("dispatch add effect");

    let selected = state.primary_selected_effect().expect("new effect selected");
    assert_eq!(selected.clip.clip_id, clip_id);
    let models = AppUiPanelModels::from_app_state(&state);

    assert_eq!(
        models.inspector.selected_effect_id,
        Some(selected.effect_id)
    );
    assert_eq!(models.inspector.effects.len(), 1);
    assert_eq!(models.inspector.effects[0].effect_id, selected.effect_id);
    assert_eq!(
        models.node_graph.selected_node_id,
        Some(format!("effect:{}", selected.effect_id))
    );
    assert!(models.node_graph.node_targets.iter().any(|target| {
        target.target == NodeGraphTarget::Effect(selected.effect_id)
            && target.node_id == format!("effect:{}", selected.effect_id)
    }));

    let scalar = models.inspector.effects[0]
        .properties
        .iter()
        .find(|property| property.numeric_curve.is_some())
        .expect("animatable scalar effect parameter");
    let address = scalar.address.clone();
    let curve = scalar.numeric_curve.as_ref().expect("curve");
    assert!(curve.current_keyframe_id.is_none());
    assert!(curve.curve.keys.iter().all(|key| key.keyframe_id.is_none()));
    state
        .dispatch_action(visual_effect_toggle_current_key_action(
            VisualEffectParameterTargetPayload {
                clip_id,
                effect_id: selected.effect_id,
                parameter: address.clone(),
            },
        ))
        .expect("add current key");
    let models = AppUiPanelModels::from_app_state(&state);
    let scalar = models.inspector.effects[0]
        .properties
        .iter()
        .find(|property| property.address == address)
        .expect("same stable address");
    let curve = scalar.numeric_curve.as_ref().expect("curve");
    let key_id = curve.current_keyframe_id.expect("current key");
    assert!(curve.curve.keys.iter().any(|key| key.keyframe_id == Some(key_id)));
    state
        .dispatch_action(visual_effect_edit_numeric_curve_action(
            VisualEffectEditNumericCurvePayload {
                clip_id,
                effect_id: selected.effect_id,
                parameter: address.clone(),
                edit: ClipCurveEditPayload::SetInterpolation {
                    keyframe_id: key_id,
                    interpolation: InterpolationType::AutoBezier,
                },
            },
        ))
        .expect("set effect key interpolation");
    let models = AppUiPanelModels::from_app_state(&state);
    let curve = models.inspector.effects[0]
        .properties
        .iter()
        .find(|property| property.address == address)
        .and_then(|property| property.numeric_curve.as_ref())
        .expect("same effect curve");
    assert!(curve.curve.keys.iter().any(|key| {
        key.keyframe_id == Some(key_id) && key.interpolation == Some(InterpolationType::AutoBezier)
    }));
}

#[test]
fn primary_grade_catalog_and_inspector_are_typed_animatable_and_undoable() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("primary-grade-ui");
    let tb = sequence.time_base();
    let clip = Clip::new(AssetId::new(), tt(0, tb), tt(30, tb)).expect("valid clip");
    let clip_id = clip.id;
    let track_id = sequence.video_tracks[0].id;
    sequence.video_tracks[0].add_clip(clip).expect("add video clip");
    state.test_set_sequence(Some(sequence));
    let selection = SelectedClipRef { track_id, is_video_track: true, clip_id };
    state.selection.selected_clips.push(selection);

    let catalog = PanelListModel::from_effect_registry(Some(selection));
    for effect_type in [
        EffectType::WhiteBalance,
        EffectType::ColorWheel,
        EffectType::AscCdl,
    ] {
        let row = catalog
            .items
            .iter()
            .find(|item| item.title == effect_display_name(&effect_type))
            .unwrap_or_else(|| panic!("missing {} catalog row", effect_type.key()));
        assert!(row.activate_action.is_some());
        assert!(!row.disabled);
    }

    for effect_type in [
        EffectType::WhiteBalance,
        EffectType::ColorWheel,
        EffectType::AscCdl,
    ] {
        state
            .dispatch_action(visual_effect_add_to_clip_action(
                VisualEffectAddToClipPayload { clip_id, effect_type },
            ))
            .expect("add primary grade effect");
    }

    let models = AppUiPanelModels::from_app_state(&state);
    assert_eq!(models.inspector.effects.len(), 3);
    let white_balance = &models.inspector.effects[0];
    assert_eq!(white_balance.label, "白平衡");
    assert_eq!(
        white_balance
            .properties
            .iter()
            .map(|property| property.label.as_str())
            .collect::<Vec<_>>(),
        ["色温", "色调", "强度", "吸管取样"]
    );
    // COL-21 added the Strength Float and eyedropper Color after the original
    // Kelvin/Tint workbook rows; the typed rows remain visible in schema order.
    assert!(white_balance.properties[..3].iter().all(|property| {
        property.is_animatable && matches!(property.value, PropertyValue::Float(_))
    }));
    assert!(matches!(
        white_balance.properties[3].value,
        PropertyValue::Color(_)
    ));

    let primaries = &models.inspector.effects[1];
    assert_eq!(primaries.label, "主色轮");
    assert_eq!(primaries.properties.len(), 55);
    assert_eq!(
        primaries
            .properties
            .iter()
            .map(|property| property.label.as_str())
            .take(8)
            .collect::<Vec<_>>(),
        [
            "黑平衡",
            "灰平衡",
            "白平衡",
            "阴影阈值",
            "阴影柔和度",
            "高光阈值",
            "高光柔和度",
            "色相角度"
        ]
    );
    assert!(
        primaries.properties[..49].iter().all(|property| property.is_animatable),
        "all primary and secondary continuous controls are animatable"
    );
    assert!(primaries.properties[49..52].iter().all(|row| !row.is_animatable));
    assert!(primaries.properties[52..].iter().all(|row| row.is_animatable));
    let trims = &primaries.properties[53..];
    assert_eq!(trims[0].label, "RGB 增益");
    assert_eq!(trims[1].label, "RGB 偏移");
    assert_eq!(trims[0].value, PropertyValue::Vec3(glam::Vec3::ONE));
    assert_eq!(trims[1].value, PropertyValue::Vec3(glam::Vec3::ZERO));
    assert_eq!(
        primaries
            .properties
            .iter()
            .filter(|property| matches!(property.value, PropertyValue::Color(_)))
            .count(),
        6
    );

    let cdl = &models.inspector.effects[2];
    assert_eq!(cdl.label, "ASC CDL");
    assert_eq!(
        cdl.properties
            .iter()
            .map(|property| property.label.as_str())
            .collect::<Vec<_>>(),
        ["斜率", "偏移", "幂", "饱和度"]
    );
    assert!(cdl.properties.iter().all(|property| property.is_animatable));
    let slope = &cdl.properties[0];
    let cdl_id = cdl.effect_id;
    let edited_slope = glam::Vec3::new(1.1, 0.9, 1.2);
    let action = inspector_effect_property_action(
        Some(selection),
        cdl_id,
        slope.address.clone(),
        PropertyValue::Vec3(edited_slope),
    )
    .expect("typed CDL slope action");
    state.dispatch_action(action).expect("edit CDL slope");

    let edited = AppUiPanelModels::from_app_state(&state);
    assert_eq!(
        edited.inspector.effects[2].properties[0].value,
        PropertyValue::Vec3(edited_slope)
    );
    state
        .dispatch_action(mondrian_editor_state::Action::Undo)
        .expect("undo CDL slope edit");
    let undone = AppUiPanelModels::from_app_state(&state);
    assert_eq!(
        undone.inspector.effects[2].properties[0].value,
        PropertyValue::Vec3(glam::Vec3::ONE)
    );
}

#[test]
fn inspector_exposes_gamut_compression_and_highlight_recovery_schema() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("gamut-inspector");
    let tb = sequence.time_base();
    let clip = Clip::new(AssetId::new(), tt(0, tb), tt(30, tb)).expect("valid clip");
    let clip_id = clip.id;
    let track_id = sequence.video_tracks[0].id;
    sequence.video_tracks[0].add_clip(clip).expect("add clip");
    state.test_set_sequence(Some(sequence));
    let selection = SelectedClipRef { track_id, is_video_track: true, clip_id };
    state.selection.selected_clips.push(selection);

    for effect_type in [EffectType::GamutCompression, EffectType::HighlightRecovery] {
        state
            .dispatch_action(visual_effect_add_to_clip_action(
                VisualEffectAddToClipPayload { clip_id, effect_type },
            ))
            .expect("add gamut/highlight effect");
    }

    let models = AppUiPanelModels::from_app_state(&state);
    assert_eq!(models.inspector.effects.len(), 2);
    let gamut = &models.inspector.effects[0];
    assert_eq!(gamut.label, "色域压缩");
    assert_eq!(
        gamut
            .properties
            .iter()
            .map(|property| property.label.as_str())
            .collect::<Vec<_>>(),
        ["当前色域", "当前伽马", "限制色域到"]
    );
    assert!(gamut
        .properties
        .iter()
        .all(|property| property.group_label.as_deref() == Some("色域限制器")));
    assert!(gamut.properties.iter().all(|property| !property.is_animatable));
    assert!(gamut
        .properties
        .iter()
        .all(|property| property.value == PropertyValue::Enum("timeline".to_owned())));
    assert_eq!(
        gamut
            .properties
            .iter()
            .map(|property| property.enum_labels.len())
            .collect::<Vec<_>>(),
        [11, 14, 11]
    );
    assert_eq!(
        gamut.properties[0].enum_labels["timeline"],
        "时间线工作色域"
    );
    assert_eq!(gamut.properties[0].enum_labels["aces_ap0"], "ACES AP0");
    assert_eq!(
        gamut.properties[0].enum_labels["davinci_wide_gamut"],
        "DaVinci Wide Gamut"
    );
    assert_eq!(
        gamut.properties[0].enum_labels["arri_wide_gamut3"],
        "ARRI Wide Gamut 3"
    );
    assert_eq!(
        gamut.properties[0].enum_labels["arri_wide_gamut4"],
        "ARRI Wide Gamut 4"
    );
    assert_eq!(
        gamut.properties[1].enum_labels["timeline"],
        "时间线（线性）"
    );
    assert_eq!(
        gamut.properties[2].enum_labels["timeline"],
        "时间线工作色域"
    );
    assert_eq!(gamut.properties[1].enum_labels["gamma_2_2"], "Gamma 2.2");
    assert_eq!(gamut.properties[1].enum_labels["gamma_2_5"], "Gamma 2.5");
    assert_eq!(gamut.properties[1].enum_labels["acescct"], "ACEScct");
    assert_eq!(
        gamut.properties[1].enum_labels["davinci_intermediate"],
        "DaVinci Intermediate"
    );
    assert_eq!(gamut.properties[1].enum_labels["st2084"], "ST2084");
    assert_eq!(
        gamut.properties[1].enum_labels["rec2100_hlg"],
        "Rec.2100 HLG"
    );
    assert_eq!(gamut.properties[1].enum_labels["arri_logc3"], "ARRI LogC3");
    assert_eq!(gamut.properties[1].enum_labels["arri_logc4"], "ARRI LogC4");
    assert_eq!(gamut.properties[2].enum_labels["p3d65"], "P3 D65");
    assert_eq!(
        gamut.properties[2].enum_labels["davinci_wide_gamut"],
        "DaVinci Wide Gamut"
    );
    assert_eq!(
        gamut.properties[2].enum_labels["arri_wide_gamut3"],
        "ARRI Wide Gamut 3"
    );
    assert_eq!(
        gamut.properties[2].enum_labels["arri_wide_gamut4"],
        "ARRI Wide Gamut 4"
    );
    assert!(
        gamut.properties.iter().all(|property| property.label != "强度"),
        "fresh v2 must hide the inert legacy amount row"
    );

    let highlight = &models.inspector.effects[1];
    assert_eq!(highlight.label, "高光恢复");
    assert_eq!(
        highlight
            .properties
            .iter()
            .map(|property| property.label.as_str())
            .collect::<Vec<_>>(),
        [
            "自动数量",
            "阴影数量",
            "高光数量",
            "阴影色调宽度",
            "阴影半径",
            "高光色调宽度",
            "高光半径",
            "颜色校正",
            "中间调对比度",
            "修剪黑色",
            "修剪白色",
            "与原始图像混合",
            "时域平滑（秒）",
            "场景切换阈值",
        ]
    );
    assert_eq!(
        highlight.properties.len(),
        14,
        "Highlight Recovery exposes twelve spatial and two temporal controls"
    );
    assert!(highlight
        .properties
        .iter()
        .all(|property| property.group_label.as_deref() == Some("阴影/高光")));
    assert!(
        highlight.properties.iter().all(|property| property.is_animatable),
        "fresh Stage-A rows (including the Auto Amounts Bool) are animatable"
    );
    assert_eq!(highlight.properties[0].value, PropertyValue::Bool(false));
    assert_eq!(highlight.properties[1].value, PropertyValue::Float(50.0));
    assert_eq!(highlight.properties[12].value, PropertyValue::Float(0.0));
    assert_eq!(highlight.properties[13].value, PropertyValue::Float(0.0));
    assert!(
        !highlight.properties.iter().any(|property| matches!(
            property.label.as_str(),
            "起始阈值" | "过渡宽度" | "恢复强度"
        )),
        "fresh v2 must hide the inert legacy threshold/rolloff/strength rows"
    );

    // Inspect truncated catalogs verbatim. They cannot be compiled.
    let effect_id = gamut.effect_id;
    let clip = state
        .active_sequence_mut_uncommitted()
        .expect("active Sequence")
        .find_clip_mut(clip_id)
        .expect("Clip");
    let effect = clip
        .effects
        .iter_mut()
        .find(|effect| effect.id == effect_id)
        .expect("Gamut Compression");
    let stored_paths = [
        ("current_gamut", 8_usize),
        ("current_gamma", 7),
        ("limiting_gamut", 8),
    ]
    .into_iter()
    .map(|(parameter, old_option_count)| {
        let parameter_id =
            EffectType::GamutCompression.parameter_id(parameter).expect("v2 parameter id");
        let stored_path = effect
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.parameter_id() == &parameter_id)
            .map(|(path, _)| path.to_string())
            .expect("stored menu path");
        (stored_path, old_option_count)
    })
    .collect::<Vec<_>>();
    let mut old_v20 = serde_json::to_value(&*effect).expect("serialize fresh v2");
    let fresh_json = old_v20.clone();
    for (property_path, old_option_count) in &stored_paths {
        let options = old_v20["properties"]["properties"][property_path]["descriptor"]["schema"]
            ["enum_options"]
            .as_array_mut()
            .expect("menu enum options");
        options.truncate(*old_option_count);
    }
    *effect = serde_json::from_value(old_v20).expect("deserialize frozen v2.0 schema");
    let v20_models = AppUiPanelModels::from_app_state(&state);
    let v20_gamut = &v20_models.inspector.effects[0];
    assert_eq!(
        v20_gamut
            .properties
            .iter()
            .map(|property| property.enum_labels.len())
            .collect::<Vec<_>>(),
        [8, 7, 8],
        "v2.0 Inspector keeps its stored 8/7/8 menu options"
    );
    assert_eq!(
        v20_gamut.properties[1].enum_labels["timeline"],
        "时间线（线性）"
    );
    assert!(
        v20_gamut.properties[0].enum_labels.contains_key("aces_ap0")
            && !v20_gamut.properties[0].enum_labels.contains_key("davinci_wide_gamut")
            && !v20_gamut.properties[0].enum_labels.contains_key("arri_wide_gamut3")
            && !v20_gamut.properties[0].enum_labels.contains_key("arri_wide_gamut4")
    );
    assert!(
        v20_gamut.properties[1].enum_labels.contains_key("gamma_2_6")
            && !v20_gamut.properties[1].enum_labels.contains_key("gamma_2_5")
            && !v20_gamut.properties[1].enum_labels.contains_key("rec2100_hlg")
            && !v20_gamut.properties[1].enum_labels.contains_key("arri_logc3")
            && !v20_gamut.properties[1].enum_labels.contains_key("arri_logc4")
    );
    assert!(
        v20_gamut.properties[2].enum_labels.contains_key("aces_ap0")
            && !v20_gamut.properties[2].enum_labels.contains_key("davinci_wide_gamut")
            && !v20_gamut.properties[2].enum_labels.contains_key("arri_wide_gamut3")
            && !v20_gamut.properties[2].enum_labels.contains_key("arri_wide_gamut4")
    );

    // The same rule applies when only the final menu entries are absent.
    let mut old_stage_a = fresh_json;
    for (property_path, old_v20_option_count) in &stored_paths {
        let stage_a_option_count = match old_v20_option_count {
            8 => 9_usize,
            7 => 12,
            _ => unreachable!("v2.0 stored menu counts"),
        };
        let options = old_stage_a["properties"]["properties"][property_path]["descriptor"]
            ["schema"]["enum_options"]
            .as_array_mut()
            .expect("menu enum options");
        options.truncate(stage_a_option_count);
    }
    let clip = state
        .active_sequence_mut_uncommitted()
        .expect("active Sequence")
        .find_clip_mut(clip_id)
        .expect("Clip");
    let effect = clip
        .effects
        .iter_mut()
        .find(|effect| effect.id == effect_id)
        .expect("Gamut Compression");
    *effect = serde_json::from_value(old_stage_a).expect("deserialize frozen Stage A schema");
    let stage_a_models = AppUiPanelModels::from_app_state(&state);
    let stage_a_gamut = &stage_a_models.inspector.effects[0];
    assert_eq!(
        stage_a_gamut
            .properties
            .iter()
            .map(|property| property.enum_labels.len())
            .collect::<Vec<_>>(),
        [9, 12, 9],
        "Stage A Inspector keeps its stored 9/12/9 menu options"
    );
    assert!(
        stage_a_gamut.properties[0].enum_labels.contains_key("davinci_wide_gamut")
            && !stage_a_gamut.properties[0].enum_labels.contains_key("arri_wide_gamut3")
            && !stage_a_gamut.properties[0].enum_labels.contains_key("arri_wide_gamut4")
    );
    assert!(
        stage_a_gamut.properties[1].enum_labels.contains_key("rec2100_hlg")
            && !stage_a_gamut.properties[1].enum_labels.contains_key("arri_logc3")
            && !stage_a_gamut.properties[1].enum_labels.contains_key("arri_logc4")
    );
    assert!(
        stage_a_gamut.properties[2].enum_labels.contains_key("davinci_wide_gamut")
            && !stage_a_gamut.properties[2].enum_labels.contains_key("arri_wide_gamut3")
            && !stage_a_gamut.properties[2].enum_labels.contains_key("arri_wide_gamut4")
    );

    // Removing all menus must leave no fallback control on the clip.
    let clip = state
        .active_sequence_mut_uncommitted()
        .expect("active Sequence")
        .find_clip_mut(clip_id)
        .expect("Clip");
    let effect = clip
        .effects
        .iter_mut()
        .find(|effect| effect.id == effect_id)
        .expect("Gamut Compression");
    for parameter in ["current_gamut", "current_gamma", "limiting_gamut"] {
        let expected =
            EffectType::GamutCompression.parameter_id(parameter).expect("v2 parameter id");
        let stored_path = effect
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.parameter_id() == &expected)
            .map(|(path, _)| path.to_owned())
            .expect("stored v2 path");
        assert!(
            effect.properties.remove_property(&stored_path).is_some(),
            "remove stored {parameter}"
        );
    }
    assert!(effect
        .set_static_value_by_parameter(
            &EffectType::GamutCompression.parameter_id("amount").unwrap(),
            PropertyValue::Float(0.5),
        )
        .is_err());
    let empty = AppUiPanelModels::from_app_state(&state);
    assert!(empty.inspector.effects[0].properties.is_empty());

    // A missing menu must never reveal an unrelated slider.
    state
        .dispatch_action(visual_effect_add_to_clip_action(
            VisualEffectAddToClipPayload { clip_id, effect_type: EffectType::GamutCompression },
        ))
        .expect("add second Gamut Compression");
    let models = AppUiPanelModels::from_app_state(&state);
    assert_eq!(models.inspector.effects.len(), 3);
    let second_id = models.inspector.effects[2].effect_id;
    let clip = state
        .active_sequence_mut_uncommitted()
        .expect("active Sequence")
        .find_clip_mut(clip_id)
        .expect("Clip");
    let second = clip
        .effects
        .iter_mut()
        .find(|effect| effect.id == second_id)
        .expect("second Gamut Compression");
    let expected = EffectType::GamutCompression
        .parameter_id("current_gamma")
        .expect("current_gamma parameter id");
    let gamma_path = second
        .properties
        .iter()
        .find(|(_, property)| property.descriptor.parameter_id() == &expected)
        .map(|(path, _)| path.to_owned())
        .expect("stored current_gamma path");
    assert!(second.properties.remove_property(&gamma_path).is_some());
    let malformed = AppUiPanelModels::from_app_state(&state);
    let rows = &malformed.inspector.effects[2];
    let labels = rows
        .properties
        .iter()
        .map(|property| property.label.as_str())
        .collect::<Vec<_>>();
    assert_eq!(labels, ["当前色域", "限制色域到"]);
    assert!(
        !labels.contains(&"强度"),
        "malformed v2 must not reveal the legacy amount row"
    );
}

#[test]
fn inspector_shows_only_stored_shadow_highlight_controls() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("shadow-highlight-inspector");
    let tb = sequence.time_base();
    let clip = Clip::new(AssetId::new(), tt(0, tb), tt(30, tb)).expect("valid clip");
    let clip_id = clip.id;
    let track_id = sequence.video_tracks[0].id;
    sequence.video_tracks[0].add_clip(clip).expect("add clip");
    state.test_set_sequence(Some(sequence));
    let selection = SelectedClipRef { track_id, is_video_track: true, clip_id };
    state.selection.selected_clips.push(selection);
    state
        .dispatch_action(visual_effect_add_to_clip_action(
            VisualEffectAddToClipPayload {
                clip_id,
                effect_type: EffectType::HighlightRecovery,
            },
        ))
        .expect("add Highlight Recovery");

    let expected_labels = [
        "自动数量",
        "阴影数量",
        "高光数量",
        "阴影色调宽度",
        "阴影半径",
        "高光色调宽度",
        "高光半径",
        "颜色校正",
        "中间调对比度",
        "修剪黑色",
        "修剪白色",
        "与原始图像混合",
        "时域平滑（秒）",
        "场景切换阈值",
    ];

    let models = AppUiPanelModels::from_app_state(&state);
    let fresh = &models.inspector.effects[0];
    assert_eq!(fresh.label, "高光恢复");
    assert_eq!(
        fresh
            .properties
            .iter()
            .map(|property| property.label.as_str())
            .collect::<Vec<_>>(),
        expected_labels
    );
    assert!(fresh
        .properties
        .iter()
        .all(|property| property.group_label.as_deref() == Some("阴影/高光")));
    assert!(
        !fresh.properties.iter().any(|property| matches!(
            property.label.as_str(),
            "起始阈值" | "过渡宽度" | "恢复强度"
        )),
        "no retired controls"
    );
    assert_eq!(fresh.properties[0].value, PropertyValue::Bool(false));
    assert_eq!(fresh.properties[1].value, PropertyValue::Float(50.0));
    assert_eq!(fresh.properties[2].value, PropertyValue::Float(0.0));
    assert_eq!(fresh.properties[3].value, PropertyValue::Float(50.0));
    assert_eq!(fresh.properties[4].value, PropertyValue::Float(30.0));
    assert_eq!(fresh.properties[5].value, PropertyValue::Float(50.0));
    assert_eq!(fresh.properties[6].value, PropertyValue::Float(30.0));
    assert_eq!(fresh.properties[7].value, PropertyValue::Float(20.0));
    assert_eq!(fresh.properties[8].value, PropertyValue::Float(0.0));
    assert_eq!(fresh.properties[9].value, PropertyValue::Float(0.01));
    assert_eq!(fresh.properties[10].value, PropertyValue::Float(0.01));
    assert_eq!(fresh.properties[11].value, PropertyValue::Float(0.0));
    assert_eq!(fresh.properties[12].value, PropertyValue::Float(0.0));
    assert_eq!(fresh.properties[13].value, PropertyValue::Float(0.0));
    assert!(fresh.properties.iter().all(|property| property.is_animatable));

    // Inspector rows match the declared controls even on a placed clip.
    let clip = state.active_sequence().unwrap().find_clip(clip_id).unwrap();
    let node = clip.effects.iter().find(|e| e.id == fresh.effect_id).unwrap();
    assert_eq!(node.properties.iter().count(), 14);
    for name in mondrian_effects::SHADOW_HIGHLIGHT_PARAMETER_IDS {
        let expected = EffectType::HighlightRecovery.parameter_id(name).unwrap();
        assert!(node.properties.iter().any(|(_, p)| p.descriptor.parameter_id() == &expected));
    }
    // A missing row must not synthesize substitute controls.
    state
        .dispatch_action(visual_effect_add_to_clip_action(
            VisualEffectAddToClipPayload {
                clip_id,
                effect_type: EffectType::HighlightRecovery,
            },
        ))
        .expect("add second Highlight Recovery");
    let models = AppUiPanelModels::from_app_state(&state);
    assert_eq!(models.inspector.effects.len(), 2);
    let second_id = models.inspector.effects[1].effect_id;
    let clip = state
        .active_sequence_mut_uncommitted()
        .expect("active Sequence")
        .find_clip_mut(clip_id)
        .expect("Clip");
    let second = clip
        .effects
        .iter_mut()
        .find(|effect| effect.id == second_id)
        .expect("second Highlight Recovery");
    let expected = EffectType::HighlightRecovery
        .parameter_id("shadow_amount")
        .expect("shadow_amount parameter id");
    let shadow_amount_path = second
        .properties
        .iter()
        .find(|(_, property)| property.descriptor.parameter_id() == &expected)
        .map(|(path, _)| path.to_owned())
        .expect("stored shadow_amount path");
    assert!(second.properties.remove_property(&shadow_amount_path).is_some());
    let malformed = AppUiPanelModels::from_app_state(&state);
    let rows = &malformed.inspector.effects[1];
    let labels = rows
        .properties
        .iter()
        .map(|property| property.label.as_str())
        .collect::<Vec<_>>();
    let mut expected_malformed = expected_labels.to_vec();
    expected_malformed.retain(|label| *label != "阴影数量");
    assert_eq!(labels, expected_malformed);
    assert!(
        !labels.contains(&"起始阈值")
            && !labels.contains(&"过渡宽度")
            && !labels.contains(&"恢复强度"),
        "no substitute controls"
    );

    // Removing both temporal rows must not make the inspector invent defaults.
    state
        .dispatch_action(visual_effect_add_to_clip_action(
            VisualEffectAddToClipPayload {
                clip_id,
                effect_type: EffectType::HighlightRecovery,
            },
        ))
        .expect("add third Highlight Recovery");
    let models = AppUiPanelModels::from_app_state(&state);
    assert_eq!(models.inspector.effects.len(), 3);
    let third_id = models.inspector.effects[2].effect_id;
    let clip = state
        .active_sequence_mut_uncommitted()
        .expect("active Sequence")
        .find_clip_mut(clip_id)
        .expect("Clip");
    let third = clip
        .effects
        .iter_mut()
        .find(|effect| effect.id == third_id)
        .expect("third Highlight Recovery");
    for parameter in ["temporal_smoothing", "scene_detection"] {
        let expected = EffectType::HighlightRecovery
            .parameter_id(parameter)
            .expect("temporal parameter id");
        let stored_path = third
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.parameter_id() == &expected)
            .map(|(path, _)| path.to_owned())
            .unwrap_or_else(|| panic!("stored temporal path for {parameter}"));
        assert!(
            third.properties.remove_property(&stored_path).is_some(),
            "remove stored {parameter}"
        );
    }
    let incomplete_models = AppUiPanelModels::from_app_state(&state);
    let incomplete_rows = &incomplete_models.inspector.effects[2];
    assert_eq!(
        incomplete_rows
            .properties
            .iter()
            .map(|property| property.label.as_str())
            .collect::<Vec<_>>(),
        expected_labels[..12].to_vec(),
        "only the twelve remaining rows are displayed"
    );
    assert!(incomplete_rows
        .properties
        .iter()
        .all(|property| property.group_label.as_deref() == Some("阴影/高光")));
}

#[test]
fn inspector_exposes_color_compressor_six_rows_and_add_node_action() {
    use mondrian_timeline::GradeScope;

    let mut state = AppState::new();
    let mut sequence = Sequence::new("color-compressor-inspector");
    let tb = sequence.time_base();
    let clip = Clip::new(AssetId::new(), tt(0, tb), tt(30, tb)).expect("valid clip");
    let clip_id = clip.id;
    let track_id = sequence.video_tracks[0].id;
    sequence.video_tracks[0].add_clip(clip).expect("add clip");
    state.test_set_sequence(Some(sequence));
    let selection = SelectedClipRef { track_id, is_video_track: true, clip_id };
    state.selection.selected_clips.push(selection);

    state
        .dispatch_action(visual_effect_add_to_clip_action(
            VisualEffectAddToClipPayload { clip_id, effect_type: EffectType::ColorCompressor },
        ))
        .expect("add Color Compressor");

    let models = AppUiPanelModels::from_app_state(&state);
    assert_eq!(models.inspector.effects.len(), 1);
    let effect = &models.inspector.effects[0];
    assert_eq!(effect.label, "色彩压缩");
    assert_eq!(
        effect
            .properties
            .iter()
            .map(|property| property.label.as_str())
            .collect::<Vec<_>>(),
        [
            "目标色红色分量",
            "目标色绿色分量",
            "目标色蓝色分量",
            "压缩色相",
            "压缩饱和度",
            "压缩亮度",
        ],
        "fresh Color Compressor shows exactly the six workbook rows in order"
    );
    assert!(effect
        .properties
        .iter()
        .all(|property| property.group_label.as_deref() == Some("色彩压缩")));
    assert!(effect.properties.iter().all(|property| property.is_animatable));
    assert_eq!(
        effect
            .properties
            .iter()
            .map(|property| property.value.clone())
            .collect::<Vec<_>>(),
        [
            PropertyValue::Float(1.0),
            PropertyValue::Float(1.0),
            PropertyValue::Float(1.0),
            PropertyValue::Float(0.0),
            PropertyValue::Float(0.0),
            PropertyValue::Float(0.0),
        ],
        "workbook defaults: white target, compressions off"
    );
    assert!(
        effect.properties.iter().all(|property| property.enum_labels.is_empty()),
        "no preset-colour or other enum menu is invented"
    );
    assert!(
        !effect.properties.iter().any(|property| matches!(
            property.label.as_str(),
            "强度" | "压缩量" | "目标色域" | "映射方法" | "当前色域" | "限制色域到"
        )),
        "no legacy amount or stale gamut-squeeze rows are exposed"
    );

    // The add-node allowlist reaches the new effect from the grade hierarchy;
    // its label is the localized 色彩压缩 and there is exactly one entry.
    state
        .dispatch_action(
            ProductAction::Grade(GradeProductAction::CreateDefinition(
                GradeCreateDefinitionPayload {
                    name: "Color Compressor Grade".to_owned(),
                    assign_to: Some(GradeScope::Clip(clip_id)),
                },
            ))
            .into_external_action(),
        )
        .expect("create clip grade");
    let models = AppUiPanelModels::from_app_state(&state);
    let add_labels = models
        .inspector
        .grade
        .add_node_actions
        .iter()
        .map(|action| action.label.as_str())
        .collect::<Vec<_>>();
    assert!(
        add_labels.contains(&"色彩压缩"),
        "add-node allowlist must expose 色彩压缩: {add_labels:?}"
    );
    assert_eq!(
        add_labels.iter().filter(|label| **label == "色彩压缩").count(),
        1,
        "one add-node action for the new effect"
    );
}

#[test]
fn inspector_exposes_grouped_typed_hdr_grading_and_supports_undo() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("hdr-grading-inspector");
    let tb = sequence.time_base();
    let clip = Clip::new(AssetId::new(), tt(0, tb), tt(30, tb)).expect("valid clip");
    let clip_id = clip.id;
    let track_id = sequence.video_tracks[0].id;
    sequence.video_tracks[0].add_clip(clip).expect("add clip");
    state.test_set_sequence(Some(sequence));
    let selection = SelectedClipRef { track_id, is_video_track: true, clip_id };
    state.selection.selected_clips.push(selection);

    state
        .dispatch_action(visual_effect_add_to_clip_action(
            VisualEffectAddToClipPayload { clip_id, effect_type: EffectType::HdrGrading },
        ))
        .expect("add HDR grading effect");

    let models = AppUiPanelModels::from_app_state(&state);
    let hdr = &models.inspector.effects[0];
    assert_eq!(hdr.label, "HDR 调色");
    assert_eq!(hdr.properties.len(), 33);
    let groups = hdr
        .properties
        .iter()
        .filter_map(|property| property.group_name.as_deref())
        .fold(Vec::<&str>::new(), |mut groups, group| {
            if groups.last().copied() != Some(group) {
                groups.push(group);
            }
            groups
        });
    assert_eq!(
        groups,
        [
            "HDR · Global",
            "HDR · Blacks",
            "HDR · Dark",
            "HDR · Shadows",
            "HDR · Light",
            "HDR · Highlights",
            "HDR · Specular",
        ]
    );
    assert!(hdr.properties.iter().all(|property| property.is_animatable));
    assert!(matches!(hdr.properties[2].value, PropertyValue::Vec3(_)));

    let exposure = &hdr.properties[0];
    let effect_id = hdr.effect_id;
    let action = inspector_effect_property_action(
        Some(selection),
        effect_id,
        exposure.address.clone(),
        PropertyValue::Float(1.5),
    )
    .expect("typed HDR exposure action");
    state.dispatch_action(action).expect("edit HDR exposure");
    let edited = AppUiPanelModels::from_app_state(&state);
    assert_eq!(
        edited.inspector.effects[0].properties[0].value,
        PropertyValue::Float(1.5)
    );

    state
        .dispatch_action(mondrian_editor_state::Action::Undo)
        .expect("undo HDR exposure edit");
    let undone = AppUiPanelModels::from_app_state(&state);
    assert_eq!(
        undone.inspector.effects[0].properties[0].value,
        PropertyValue::Float(0.0)
    );
}

#[test]
fn inspector_shows_the_authored_exposure_controls_without_synthesizing_rows() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("exposure-inspector");
    let tb = sequence.time_base();
    let clip = Clip::new(AssetId::new(), tt(0, tb), tt(30, tb)).expect("valid clip");
    let clip_id = clip.id;
    let track_id = sequence.video_tracks[0].id;
    sequence.video_tracks[0].add_clip(clip).expect("add clip");
    state.test_set_sequence(Some(sequence));
    let selection = SelectedClipRef { track_id, is_video_track: true, clip_id };
    state.selection.selected_clips.push(selection);
    state
        .dispatch_action(visual_effect_add_to_clip_action(
            VisualEffectAddToClipPayload { clip_id, effect_type: EffectType::BasicCorrection },
        ))
        .expect("add Basic Correction");

    let models = AppUiPanelModels::from_app_state(&state);
    let exposure = &models.inspector.effects[0];
    assert_eq!(exposure.label, "基础调色");
    assert_eq!(
        exposure
            .properties
            .iter()
            .map(|property| property.label.as_str())
            .collect::<Vec<_>>(),
        [
            "通道",
            "曝光度",
            "偏移",
            "灰度系数校正",
            "红色曝光度",
            "红色偏移",
            "红色灰度系数校正",
            "绿色曝光度",
            "绿色偏移",
            "绿色灰度系数校正",
            "蓝色曝光度",
            "蓝色偏移",
            "蓝色灰度系数校正",
            "不使用线性光转换",
        ]
    );
    assert_eq!(
        exposure
            .properties
            .iter()
            .map(|property| property.group_label.as_deref().expect("group label"))
            .collect::<Vec<_>>(),
        [
            "曝光", "主控", "主控", "主控", "红色", "红色", "红色", "绿色", "绿色", "绿色", "蓝色",
            "蓝色", "蓝色", "曝光",
        ]
    );
    let channels = &exposure.properties[0];
    assert_eq!(
        channels.enum_labels.get("master").map(String::as_str),
        Some("主通道")
    );
    assert_eq!(
        channels.enum_labels.get("individual_channels").map(String::as_str),
        Some("单个通道")
    );
    assert_eq!(
        exposure.properties[13].description.as_deref(),
        Some(
            "说明：关闭时，控件直接在场景线性 RGB 上运算。开启时，各通道先转换为 sRGB 编码值，在编码域执行同一组控件，再用标准分段 sRGB 传递函数转换回场景线性。此 sRGB 路径是 Mondrian 的自定义约定，并不表示其他应用使用相同传递函数。"
        )
    );
    assert!(exposure.properties[..13].iter().all(|property| property.description.is_none()));
    assert!(exposure.properties[1..13].iter().all(|property| property.is_animatable));
    assert!(!exposure.properties[0].is_animatable);
    assert!(!exposure.properties[13].is_animatable);
    assert_eq!(
        exposure.properties[0].value,
        PropertyValue::Enum("master".to_owned())
    );
    assert_eq!(exposure.properties[13].value, PropertyValue::Bool(false));

    // Simulate a damaged descriptor set while the inspector is open.
    let effect_id = exposure.effect_id;
    let clip = state
        .active_sequence_mut_uncommitted()
        .expect("active Sequence")
        .find_clip_mut(clip_id)
        .expect("Clip");
    let effect = clip
        .effects
        .iter_mut()
        .find(|effect| effect.id == effect_id)
        .expect("Basic Correction");
    let channels = EffectType::BasicCorrection
        .parameter_id("exposure_channels")
        .expect("channels parameter ID");
    let channels_path = {
        let properties = &effect.properties;
        properties
            .iter()
            .find(|(_, property)| property.descriptor.parameter_id() == &channels)
            .map(|(path, _)| path.to_owned())
            .expect("stored channels path")
    };
    let removed = effect.properties.remove_property(&channels_path);
    assert!(removed.is_some());
    let malformed = AppUiPanelModels::from_app_state(&state);
    let labels: Vec<&str> = malformed.inspector.effects[0]
        .properties
        .iter()
        .map(|row| row.label.as_str())
        .collect();
    assert_eq!(labels.len(), 13);
    for missing in ["曝光", "对比度", "饱和度", "通道"] {
        assert!(!labels.contains(&missing));
    }
    assert!(labels.contains(&"曝光度"));
}

#[test]
fn inspector_shows_all_six_authored_prism_blur_controls() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("prism-blur-inspector");
    let tb = sequence.time_base();
    let clip = Clip::new(AssetId::new(), tt(0, tb), tt(30, tb)).expect("valid clip");
    let clip_id = clip.id;
    let track_id = sequence.video_tracks[0].id;
    sequence.video_tracks[0].add_clip(clip).expect("add clip");
    state.test_set_sequence(Some(sequence));
    let selection = SelectedClipRef { track_id, is_video_track: true, clip_id };
    state.selection.selected_clips.push(selection);
    state
        .dispatch_action(visual_effect_add_to_clip_action(
            VisualEffectAddToClipPayload {
                clip_id,
                effect_type: EffectType::ChromaticAberration,
            },
        ))
        .expect("add Chromatic Aberration");

    let models = AppUiPanelModels::from_app_state(&state);
    let fresh = &models.inspector.effects[0];
    assert_eq!(fresh.label, "色差与棱镜模糊");
    assert_eq!(
        fresh
            .properties
            .iter()
            .map(|property| property.label.as_str())
            .collect::<Vec<_>>(),
        [
            "位置",
            "模糊强度",
            "像差距离",
            "像差强度",
            "暗角大小",
            "暗角锐度"
        ]
    );
    assert!(fresh
        .properties
        .iter()
        .all(|property| property.group_label.as_deref() == Some("棱镜模糊")));

    assert_eq!(
        fresh.properties[0].value,
        PropertyValue::Vec2(glam::Vec2::splat(0.5))
    );
    assert!(fresh.properties[0].is_animatable);

    let effect_id = fresh.effect_id;
    let clip = state
        .active_sequence_mut_uncommitted()
        .expect("active Sequence")
        .find_clip_mut(clip_id)
        .expect("Clip");
    let effect = clip
        .effects
        .iter_mut()
        .find(|effect| effect.id == effect_id)
        .expect("Chromatic Aberration");
    assert_eq!(effect.properties.iter().count(), fresh.properties.len());
    assert!(effect.properties.iter().all(|(_, property)| {
        let id = property.descriptor.parameter_id().as_str();
        !id.ends_with(".amount")
    }));

    // Removing a control in memory must not synthesize another row.
    state
        .dispatch_action(visual_effect_add_to_clip_action(
            VisualEffectAddToClipPayload {
                clip_id,
                effect_type: EffectType::ChromaticAberration,
            },
        ))
        .expect("add second Chromatic Aberration");
    let models = AppUiPanelModels::from_app_state(&state);
    assert_eq!(models.inspector.effects.len(), 2);
    let second_id = models.inspector.effects[1].effect_id;
    let clip = state
        .active_sequence_mut_uncommitted()
        .expect("active Sequence")
        .find_clip_mut(clip_id)
        .expect("Clip");
    let second = clip
        .effects
        .iter_mut()
        .find(|effect| effect.id == second_id)
        .expect("second Chromatic Aberration");
    let expected = EffectType::ChromaticAberration
        .parameter_id("blur_strength")
        .expect("blur_strength parameter id");
    let blur_path = second
        .properties
        .iter()
        .find(|(_, property)| property.descriptor.parameter_id() == &expected)
        .map(|(path, _)| path.to_owned())
        .expect("stored blur_strength path");
    assert!(second.properties.remove_property(&blur_path).is_some());
    assert!(mondrian_effects::compile_clip_effect_graph(
        std::slice::from_ref(second),
        &[],
        mondrian_core::TimelineTime::ZERO,
        mondrian_core::WorkingColorSpace::LinearRec709,
    )
    .is_err());
    let malformed = AppUiPanelModels::from_app_state(&state);
    let rows = &malformed.inspector.effects[1];
    let labels = rows
        .properties
        .iter()
        .map(|property| property.label.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        labels,
        ["位置", "像差距离", "像差强度", "暗角大小", "暗角锐度"]
    );
}

#[test]
fn inspector_shows_stored_film_grain_controls_without_inventing_missing_rows() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("film-grain-inspector");
    let tb = sequence.time_base();
    let clip = Clip::new(AssetId::new(), tt(0, tb), tt(30, tb)).expect("valid clip");
    let clip_id = clip.id;
    let track_id = sequence.video_tracks[0].id;
    sequence.video_tracks[0].add_clip(clip).expect("add clip");
    state.test_set_sequence(Some(sequence));
    let selection = SelectedClipRef { track_id, is_video_track: true, clip_id };
    state.selection.selected_clips.push(selection);
    state
        .dispatch_action(visual_effect_add_to_clip_action(
            VisualEffectAddToClipPayload { clip_id, effect_type: EffectType::Grain },
        ))
        .expect("add Grain");

    let stage_ab_labels = [
        "强度",
        "颗粒大小",
        "柔和度",
        "长宽比",
        "红色强度",
        "绿色强度",
        "蓝色强度",
        "红色大小",
        "绿色大小",
        "蓝色大小",
        "单色",
        "饱和度",
        "色调量",
        "色调颜色",
        "混合模式",
        "阴影",
        "中间调",
        "高光",
        "中点",
        "红色阴影",
        "红色中间调",
        "红色高光",
        "绿色阴影",
        "绿色中间调",
        "绿色高光",
        "蓝色阴影",
        "蓝色中间调",
        "蓝色高光",
        "动画速度",
        "帧间平滑度",
        "随机种子",
    ];
    let stage_c_labels = [
        "数量",
        "结合匹配和蒙版使用",
        "模糊遮罩",
        "匹配颜色使用",
        "匹配颜色",
        "匹配容差",
        "匹配柔和度",
        "反转匹配",
        "蒙版图层",
        "蒙版模式",
        "如果蒙版大小不同",
    ];
    let stage_d_labels = [
        "预设",
        "查看模式",
        "预览中心",
        "宽度",
        "高度",
        "显示方框",
        "方框颜色",
    ];
    let stage_abc_labels =
        stage_ab_labels.iter().copied().chain(stage_c_labels).collect::<Vec<_>>();
    let stage_abcd_labels = stage_ab_labels
        .iter()
        .copied()
        .chain(stage_c_labels)
        .chain(["匹配原片颗粒", "原片采样帧"])
        .chain(stage_d_labels)
        .collect::<Vec<_>>();

    // The preset stays with the lattice, the preview window has its own group.
    let models = AppUiPanelModels::from_app_state(&state);
    let fresh = &models.inspector.effects[0];
    assert_eq!(fresh.label, "颗粒");
    assert_eq!(
        fresh
            .properties
            .iter()
            .map(|property| property.label.as_str())
            .collect::<Vec<_>>(),
        stage_abcd_labels
    );
    for (index, property) in fresh.properties.iter().enumerate() {
        assert_eq!(
            property.group_label.as_deref(),
            Some(if index < 45 {
                "颗粒"
            } else {
                "颗粒预览区域"
            }),
            "fresh Grain row {index} group"
        );
    }
    assert!(
        !fresh
            .properties
            .iter()
            .any(|property| matches!(property.label.as_str(), "颗粒强度" | "颗粒尺寸")),
        "obsolete amount and size must not appear",
    );
    assert_eq!(fresh.properties[0].value, PropertyValue::Float(1.0));
    assert_eq!(
        fresh.properties[2].value,
        PropertyValue::Float(1.0),
        "softness default"
    );
    assert_eq!(
        fresh.properties[10].value,
        PropertyValue::Bool(false),
        "monochrome default"
    );
    assert_eq!(
        fresh.properties[14].value,
        PropertyValue::Enum("film".to_owned()),
        "film is the documented Mondrian default"
    );
    let blend = &fresh.properties[14];
    assert_eq!(blend.enum_labels.len(), 5);
    assert_eq!(blend.enum_labels["film"], "胶片");
    assert_eq!(blend.enum_labels["multiply"], "正片叠底");
    assert_eq!(blend.enum_labels["add"], "相加");
    assert_eq!(blend.enum_labels["screen"], "滤色");
    assert_eq!(blend.enum_labels["overlay"], "叠加");
    assert_eq!(
        fresh.properties[13].group_label.as_deref(),
        Some("颗粒"),
        "tint colour stays under the same group"
    );
    assert_eq!(fresh.properties.len(), 51);
    assert_eq!(fresh.properties[31].label, "数量");
    assert_eq!(fresh.properties[31].value, PropertyValue::Float(0.0));
    assert_eq!(fresh.properties[32].label, "结合匹配和蒙版使用");
    assert_eq!(
        fresh.properties[32].value,
        PropertyValue::Enum("multiply".to_owned())
    );
    assert_eq!(fresh.properties[32].enum_labels["multiply"], "正片叠底");
    assert_eq!(fresh.properties[32].enum_labels["screen"], "滤色");
    assert_eq!(fresh.properties[33].label, "模糊遮罩");
    assert_eq!(fresh.properties[33].value, PropertyValue::Float(0.0));
    assert_eq!(fresh.properties[34].label, "匹配颜色使用");
    assert_eq!(
        fresh.properties[34].value,
        PropertyValue::Enum("rgb".to_owned())
    );
    for (key, label) in [
        ("off", "关闭"),
        ("rgb", "RGB"),
        ("hue", "色相"),
        ("chroma", "色度"),
        ("luminance", "亮度"),
        ("red", "红色通道"),
        ("green", "绿色通道"),
        ("blue", "蓝色通道"),
    ] {
        assert_eq!(fresh.properties[34].enum_labels[key], label);
    }
    assert_eq!(fresh.properties[35].label, "匹配颜色");
    assert_eq!(fresh.properties[36].label, "匹配容差");
    assert_eq!(fresh.properties[36].value, PropertyValue::Float(0.1));
    assert_eq!(fresh.properties[37].label, "匹配柔和度");
    assert_eq!(fresh.properties[37].value, PropertyValue::Float(0.1));
    assert_eq!(fresh.properties[38].label, "反转匹配");
    assert_eq!(fresh.properties[38].value, PropertyValue::Bool(false));
    assert_eq!(fresh.properties[39].label, "蒙版图层");
    assert!(matches!(
        &fresh.properties[39].value,
        PropertyValue::VisualSource(_)
    ));
    assert_eq!(fresh.properties[40].label, "蒙版模式");
    assert_eq!(
        fresh.properties[40].value,
        PropertyValue::Enum("intensity".to_owned())
    );
    for (key, label) in [
        ("intensity", "强度"),
        ("alpha", "Alpha"),
        ("inverted_intensity", "反转强度"),
        ("inverted_alpha", "反转 Alpha"),
    ] {
        assert_eq!(fresh.properties[40].enum_labels[key], label);
    }
    assert_eq!(fresh.properties[41].label, "如果蒙版大小不同");
    assert_eq!(
        fresh.properties[41].value,
        PropertyValue::Enum("center".to_owned())
    );
    assert_eq!(fresh.properties[41].enum_labels["center"], "居中");
    assert_eq!(fresh.properties[41].enum_labels["stretch"], "拉伸以适合");

    assert_eq!(fresh.properties[42].value, PropertyValue::Float(0.0));
    assert_eq!(fresh.properties[43].value, PropertyValue::Int(0));
    // Stage D rows: `preset` under 颗粒, the six viewer-only controls under
    // 颗粒预览区域, with the authored defaults and localized enum captions.
    assert_eq!(fresh.properties[44].label, "预设");
    assert_eq!(
        fresh.properties[44].value,
        PropertyValue::Enum("none".to_owned())
    );
    assert_eq!(fresh.properties[44].group_label.as_deref(), Some("颗粒"));
    assert_eq!(fresh.properties[44].enum_labels.len(), 14);
    assert_eq!(fresh.properties[44].enum_labels["none"], "无");
    assert_eq!(
        fresh.properties[44].enum_labels["eastman_color_neg_ii_100t_5247"],
        "Eastman Color Neg II 100T (5247)"
    );
    assert_eq!(
        fresh.properties[44].enum_labels["kodak_vision_500t_5279"],
        "Kodak Vision 500T (5279)"
    );
    assert_eq!(fresh.properties[45].label, "查看模式");
    assert_eq!(
        fresh.properties[45].value,
        PropertyValue::Enum("final".to_owned())
    );
    assert_eq!(
        fresh.properties[45].group_label.as_deref(),
        Some("颗粒预览区域")
    );
    assert_eq!(fresh.properties[45].enum_labels.len(), 2);
    assert_eq!(fresh.properties[45].enum_labels["final"], "最终输出");
    assert_eq!(fresh.properties[45].enum_labels["preview"], "预览");
    assert_eq!(fresh.properties[46].label, "预览中心");
    assert_eq!(
        fresh.properties[46].value,
        PropertyValue::Vec2(glam::Vec2::new(128.0, 128.0))
    );
    assert_eq!(fresh.properties[47].label, "宽度");
    assert_eq!(fresh.properties[47].value, PropertyValue::Float(200.0));
    assert_eq!(fresh.properties[48].label, "高度");
    assert_eq!(fresh.properties[48].value, PropertyValue::Float(200.0));
    assert_eq!(fresh.properties[49].label, "显示方框");
    assert_eq!(fresh.properties[49].value, PropertyValue::Bool(true));
    assert_eq!(fresh.properties[50].label, "方框颜色");
    assert_eq!(
        fresh.properties[50].value,
        PropertyValue::Color(Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 })
    );
    for (index, property) in fresh.properties.iter().enumerate().skip(45) {
        assert_eq!(
            property.group_label.as_deref(),
            Some("颗粒预览区域"),
            "Stage D preview row {index}"
        );
    }

    // A damaged snapshot must never gain synthetic rows in the inspector.
    let effect_id = fresh.effect_id;
    {
        let clip = state
            .active_sequence_mut_uncommitted()
            .expect("active Sequence")
            .find_clip_mut(clip_id)
            .expect("Clip");
        let effect = clip
            .effects
            .iter_mut()
            .find(|effect| effect.id == effect_id)
            .expect("Grain effect");
        for parameter in mondrian_effects::FILM_GRAIN_STAGE_D_PARAMETER_IDS
            .into_iter()
            .chain(["source_match", "sample_frame"])
        {
            let expected = EffectType::Grain.parameter_id(parameter).expect("Stage D parameter id");
            let stored_path = effect
                .properties
                .iter()
                .find(|(_, property)| property.descriptor.parameter_id() == &expected)
                .map(|(path, _)| path.to_owned())
                .unwrap_or_else(|| panic!("stored Stage D path for {parameter}"));
            assert!(
                stored_path.ends_with(&format!(".{parameter}")),
                "placed clip path {stored_path} is namespaced and ends in the parameter"
            );
            assert!(
                effect.properties.remove_property(&stored_path).is_some(),
                "remove stored Stage D {parameter}"
            );
        }
    }
    let stage_c_models = AppUiPanelModels::from_app_state(&state);
    let stage_c = &stage_c_models.inspector.effects[0];
    assert_eq!(
        stage_c
            .properties
            .iter()
            .map(|property| property.label.as_str())
            .collect::<Vec<_>>(),
        stage_abc_labels
    );
    assert!(stage_c
        .properties
        .iter()
        .all(|property| property.group_label.as_deref() == Some("颗粒")));
    assert!(
        !stage_c
            .properties
            .iter()
            .any(|property| stage_d_labels.contains(&property.label.as_str())),
        "a preserved Stage-C bag must not synthesize Stage D rows"
    );

    // Remove all matte controls as well.
    {
        let clip = state
            .active_sequence_mut_uncommitted()
            .expect("active Sequence")
            .find_clip_mut(clip_id)
            .expect("Clip");
        let effect = clip
            .effects
            .iter_mut()
            .find(|effect| effect.id == effect_id)
            .expect("Grain effect");
        for parameter in mondrian_effects::FILM_GRAIN_STAGE_C_PARAMETER_IDS {
            let expected = EffectType::Grain.parameter_id(parameter).expect("Stage C parameter id");
            let stored_path = effect
                .properties
                .iter()
                .find(|(_, property)| property.descriptor.parameter_id() == &expected)
                .map(|(path, _)| path.to_owned())
                .unwrap_or_else(|| panic!("stored Stage C path for {parameter}"));
            assert!(
                stored_path.ends_with(&format!(".{parameter}")),
                "placed clip path {stored_path} is namespaced and ends in the parameter"
            );
            assert!(
                effect.properties.remove_property(&stored_path).is_some(),
                "remove stored Stage C {parameter}"
            );
        }
    }
    let stage_ab_models = AppUiPanelModels::from_app_state(&state);
    let stage_ab = &stage_ab_models.inspector.effects[0];
    assert_eq!(
        stage_ab
            .properties
            .iter()
            .map(|property| property.label.as_str())
            .collect::<Vec<_>>(),
        stage_ab_labels
    );
    assert!(stage_ab
        .properties
        .iter()
        .all(|property| property.group_label.as_deref() == Some("颗粒")));
    assert!(
        !stage_ab
            .properties
            .iter()
            .any(|property| stage_c_labels.contains(&property.label.as_str())),
        "missing matte controls stay absent"
    );

    // Verify even a completely empty snapshot cannot revive unrelated parameters.
    {
        let clip = state
            .active_sequence_mut_uncommitted()
            .expect("active Sequence")
            .find_clip_mut(clip_id)
            .expect("Clip");
        let effect = clip
            .effects
            .iter_mut()
            .find(|effect| effect.id == effect_id)
            .expect("Grain effect");
        for parameter in mondrian_effects::FILM_GRAIN_V2_PARAMETER_IDS {
            let expected = EffectType::Grain.parameter_id(parameter).expect("Stage-A parameter id");
            let stored_path = effect
                .properties
                .iter()
                .find(|(_, property)| property.descriptor.parameter_id() == &expected)
                .map(|(path, _)| path.to_owned())
                .unwrap_or_else(|| panic!("stored v2 path for {parameter}"));
            assert!(
                stored_path.ends_with(&format!(".{parameter}")),
                "placed clip path {stored_path} is namespaced and ends in the parameter"
            );
            assert!(
                effect.properties.remove_property(&stored_path).is_some(),
                "remove stored {parameter}"
            );
        }
        assert_eq!(effect.properties.iter().count(), 0);
    }
    let empty_models = AppUiPanelModels::from_app_state(&state);
    assert!(empty_models.inspector.effects[0].properties.is_empty());
    // Remove a lattice control from a separate instance.
    state
        .dispatch_action(visual_effect_add_to_clip_action(
            VisualEffectAddToClipPayload { clip_id, effect_type: EffectType::Grain },
        ))
        .expect("add second Grain");
    let models = AppUiPanelModels::from_app_state(&state);
    assert_eq!(models.inspector.effects.len(), 2);
    let second_id = models.inspector.effects[1].effect_id;
    let clip = state
        .active_sequence_mut_uncommitted()
        .expect("active Sequence")
        .find_clip_mut(clip_id)
        .expect("Clip");
    let second = clip
        .effects
        .iter_mut()
        .find(|effect| effect.id == second_id)
        .expect("second Grain");
    let expected = EffectType::Grain.parameter_id("softness").expect("softness parameter id");
    let softness_path = second
        .properties
        .iter()
        .find(|(_, property)| property.descriptor.parameter_id() == &expected)
        .map(|(path, _)| path.to_owned())
        .expect("stored softness path");
    assert!(second.properties.remove_property(&softness_path).is_some());
    let malformed = AppUiPanelModels::from_app_state(&state);
    let rows = &malformed.inspector.effects[1];
    let labels = rows
        .properties
        .iter()
        .map(|property| property.label.as_str())
        .collect::<Vec<_>>();
    let mut expected_malformed = stage_abcd_labels.clone();
    expected_malformed.retain(|label| *label != "柔和度");
    assert_eq!(labels, expected_malformed);
    assert!(
        !labels.contains(&"颗粒强度") && !labels.contains(&"颗粒尺寸"),
        "malformed v2 must not reveal the legacy amount/size rows"
    );

    // A missing matte control is also visible as a missing inspector row.
    state
        .dispatch_action(visual_effect_add_to_clip_action(
            VisualEffectAddToClipPayload { clip_id, effect_type: EffectType::Grain },
        ))
        .expect("add third Grain");
    let models = AppUiPanelModels::from_app_state(&state);
    assert_eq!(models.inspector.effects.len(), 3);
    let third_id = models.inspector.effects[2].effect_id;
    let clip = state
        .active_sequence_mut_uncommitted()
        .expect("active Sequence")
        .find_clip_mut(clip_id)
        .expect("Clip");
    let third = clip
        .effects
        .iter_mut()
        .find(|effect| effect.id == third_id)
        .expect("third Grain");
    for parameter in mondrian_effects::FILM_GRAIN_STAGE_D_PARAMETER_IDS.into_iter().chain([
        "source_match",
        "sample_frame",
        "blend_amount",
    ]) {
        let expected = EffectType::Grain.parameter_id(parameter).expect("malformed Stage C id");
        let stored_path = third
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.parameter_id() == &expected)
            .map(|(path, _)| path.to_owned())
            .unwrap_or_else(|| panic!("stored path for {parameter}"));
        assert!(
            third.properties.remove_property(&stored_path).is_some(),
            "remove stored {parameter}"
        );
    }
    let malformed_c = AppUiPanelModels::from_app_state(&state);
    let rows = &malformed_c.inspector.effects[2];
    let labels = rows
        .properties
        .iter()
        .map(|property| property.label.as_str())
        .collect::<Vec<_>>();
    let mut expected_stage_c_malformed = stage_abc_labels.clone();
    expected_stage_c_malformed.retain(|label| *label != "数量");
    assert_eq!(labels, expected_stage_c_malformed);
    assert!(rows
        .properties
        .iter()
        .all(|property| property.group_label.as_deref() == Some("颗粒")));
    assert!(
        !labels.iter().any(|label| stage_d_labels.contains(label)),
        "malformed Stage C must not synthesize Stage D rows"
    );
    assert!(
        !labels.contains(&"颗粒强度") && !labels.contains(&"颗粒尺寸"),
        "malformed Stage C must not reveal legacy amount/size rows"
    );
}

#[test]
fn node_graph_model_falls_back_to_source_after_selected_effect_removal() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("edit");
    let tb = sequence.time_base();
    let mut clip = Clip::new(AssetId::new(), tt(0, tb), tt(30, tb)).expect("valid clip");
    let remove_effect = mondrian_effects::EffectNode::with_defaults(EffectType::GaussianBlur);
    let keep_effect = mondrian_effects::EffectNode::with_defaults(EffectType::Sharpen);
    let remove_id = remove_effect.id;
    let keep_id = keep_effect.id;
    clip.add_effect_node(remove_effect);
    clip.add_effect_node(keep_effect);
    let clip_id = clip.id;
    sequence.video_tracks[0].add_clip(clip).expect("add video clip");
    state.test_set_sequence(Some(sequence));
    let selection = state
        .select_effect_by_id(clip_id, remove_id)
        .expect("seed selected effect")
        .clip;

    state
        .dispatch_action(visual_effect_remove_action(VisualEffectTargetPayload {
            clip_id: selection.clip_id,
            effect_id: remove_id,
        }))
        .expect("dispatch remove selected effect");

    assert!(state.primary_selected_effect().is_none());
    let models = AppUiPanelModels::from_app_state(&state);

    assert_eq!(models.node_graph.selected_clip, Some(selection));
    assert_eq!(
        models.node_graph.selected_node_id,
        Some("source".to_owned())
    );
    assert_eq!(
        models.node_graph.nodes.iter().map(|node| node.id.clone()).collect::<Vec<_>>(),
        vec![
            "source".to_owned(),
            format!("effect:{keep_id}"),
            "output".to_owned(),
        ]
    );
    assert!(!models
        .node_graph
        .node_targets
        .iter()
        .any(|target| target.target == NodeGraphTarget::Effect(remove_id)));
}

#[test]
fn node_graph_model_preserves_selected_effect_after_reorder() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("edit");
    let tb = sequence.time_base();
    let mut clip = Clip::new(AssetId::new(), tt(0, tb), tt(30, tb)).expect("valid clip");
    let first = mondrian_effects::EffectNode::with_defaults(EffectType::GaussianBlur);
    let second = mondrian_effects::EffectNode::with_defaults(EffectType::Sharpen);
    let third = mondrian_effects::EffectNode::with_defaults(EffectType::BasicCorrection);
    let first_id = first.id;
    let second_id = second.id;
    let third_id = third.id;
    clip.add_effect_node(first);
    clip.add_effect_node(second);
    clip.add_effect_node(third);
    let clip_id = clip.id;
    sequence.video_tracks[0].add_clip(clip).expect("add video clip");
    state.test_set_sequence(Some(sequence));
    state.select_effect_by_id(clip_id, second_id).expect("seed selected effect");

    state
        .dispatch_action(visual_effect_reorder_action(VisualEffectReorderPayload {
            clip_id,
            effect_id: second_id,
            placement: EffectRelativePlacement::Before(first_id),
        }))
        .expect("dispatch reorder selected effect");

    let models = AppUiPanelModels::from_app_state(&state);
    let selected = state.primary_selected_effect().expect("selected effect survives reorder");

    assert_eq!(selected.effect_id, second_id);
    assert_eq!(models.node_graph.selected_clip, Some(selected.clip));
    assert_eq!(
        models.node_graph.selected_node_id,
        Some(format!("effect:{second_id}"))
    );
    assert_eq!(
        models.node_graph.nodes.iter().map(|node| node.id.clone()).collect::<Vec<_>>(),
        vec![
            "source".to_owned(),
            format!("effect:{second_id}"),
            format!("effect:{first_id}"),
            format!("effect:{third_id}"),
            "output".to_owned(),
        ]
    );
    assert_eq!(
        models.node_graph.edges,
        vec![
            NodeGraphEdge::new("source", format!("effect:{second_id}")),
            NodeGraphEdge::new(format!("effect:{second_id}"), format!("effect:{first_id}")),
            NodeGraphEdge::new(format!("effect:{first_id}"), format!("effect:{third_id}")),
            NodeGraphEdge::new(format!("effect:{third_id}"), "output"),
        ]
    );
    assert!(models.node_graph.node_targets.iter().any(|target| {
        target.node_id == format!("effect:{second_id}")
            && target.target == NodeGraphTarget::Effect(second_id)
    }));
}

#[test]
fn precise_compound_inspector_rows_reserve_every_component() {
    for value in [
        PropertyValue::DoubleVec2([0.0; 2]),
        PropertyValue::DoubleVec3([0.0; 3]),
        PropertyValue::DoubleRgb([0.0; 3]),
        PropertyValue::DoubleColor([0.0; 4]),
        PropertyValue::IntVec2([0; 2]),
        PropertyValue::IntVec3([0; 3]),
    ] {
        let count = value.channel_count();
        assert_eq!(
            effect_property_row_height(&value),
            Some(count as f32 * 30.0 + (count - 1) as f32 * 4.0)
        );
    }
}

#[test]
fn inspector_effect_vector_property_rows_get_multi_component_height() {
    assert_eq!(
        effect_property_row_height(&PropertyValue::Vec2(glam::Vec2::ZERO)),
        Some(64.0)
    );
    assert_eq!(
        effect_property_row_height(&PropertyValue::Vec4([0.0, 0.0, 0.0, 0.0])),
        Some(132.0)
    );
    assert_eq!(effect_property_row_height(&PropertyValue::Float(0.5)), None);
    assert_eq!(
        effect_property_row_height(&PropertyValue::Curve(NormalizedCurve::identity())),
        Some(150.0)
    );
}

#[test]
fn inspector_parametric_point_edits_preserve_exact_siblings_and_history() {
    use mondrian_core::automation::{ParametricCurves, ParametricPoint, PropertyDescriptor};
    use mondrian_ui_widgets::CurveEditor;

    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut sequence = Sequence::new("Curve controls");
    let mut clip = Clip::new(AssetId::new(), TimelineTime::ZERO, TimelineTime::ONE).unwrap();
    let clip_id = clip.id;
    let from = ParametricPoint { x: 0.25, y: 0.75 };
    let neighbor = ParametricPoint { x: from.x.next_up(), y: 0.75 };
    let original = ParametricCurves::new([0.0, 1.0], vec![vec![from, neighbor], vec![]]).unwrap();
    let mut effect = mondrian_effects::EffectNode::new(EffectType::External("test.curve".into()));
    effect.define_property(PropertyDescriptor::new(
        "lookup",
        "Lookup",
        PropertyValue::ParametricCurves(original.clone()),
    ));
    let effect_id = clip.add_effect_node(effect);
    sequence.video_tracks[0].add_clip(clip).unwrap();
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    state.select_clip_by_id(clip_id).unwrap();
    let localizer = chinese_localizer();
    let models = InspectorPanelModel::from_app_state(&state, &localizer);
    let property = &models.effects[0].properties[0];
    let parameter = property.address.clone();
    let mut widget = inspector_property_value_widget(
        &localizer,
        property,
        true,
        Some(InspectorPropertyTarget::Effect { clip_id, effect_id, parameter: parameter.clone() }),
    );
    widget.layout(Rect::new(0.0, 0.0, 215.0, 270.0));
    let value = |state: &AppState| {
        state.active_sequence().unwrap().find_clip(clip_id).unwrap().effects[0]
            .properties
            .property_by_address(&parameter)
            .unwrap()
            .1
            .static_value()
            .clone()
    };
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
    let graph = widget
        .child_mut(4)
        .unwrap()
        .as_any_mut()
        .unwrap()
        .downcast_mut::<CurveEditor>()
        .unwrap();
    assert_eq!(graph.points().len(), 2);
    assert_eq!(graph.points()[0], graph.points()[1]);
    let start = graph.point_position(graph.points()[1]);
    let end = Point::new(start.x, start.y + graph.plot_bounds().height / 8.0);
    let down = UiEvent::MouseDown {
        button: MouseButton::Left,
        position: start,
        modifiers: Modifiers::none(),
    };
    let motion = UiEvent::MouseMove { position: end, modifiers: Modifiers::none() };
    graph.event(&down, &mut ctx);
    graph.event(&motion, &mut ctx);
    assert!(actions.borrow().is_empty(), "dragging is a local draft");
    graph.event(
        &UiEvent::KeyDown { key: KeyCode::Escape, modifiers: Modifiers::none() },
        &mut ctx,
    );
    assert_eq!(graph.points()[0], graph.points()[1]);
    assert!(actions.borrow().is_empty(), "Escape drops the draft");

    graph.event(&down, &mut ctx);
    graph.event(&motion, &mut ctx);
    graph.event(
        &UiEvent::MouseUp {
            button: MouseButton::Left,
            position: end,
            modifiers: Modifiers::none(),
        },
        &mut ctx,
    );
    let [action] = actions.take().try_into().expect("one point edit on release");
    state.dispatch_action(action).unwrap();
    let PropertyValue::ParametricCurves(edited) = value(&state) else {
        panic!("expected a curve")
    };
    let points = &edited.channels()[0];
    assert_eq!(points[0], from);
    assert_eq!(points[1].x, neighbor.x);
    assert!(points[1].y < neighbor.y);
    assert!(state.undo_timeline().unwrap());
    assert_eq!(
        value(&state),
        PropertyValue::ParametricCurves(original.clone())
    );
    assert!(state.redo_timeline().unwrap());
    assert_eq!(value(&state), PropertyValue::ParametricCurves(edited));
    assert!(state.undo_timeline().unwrap());

    let input = widget.child_mut(2).unwrap().child_mut(0).unwrap().child_mut(1).unwrap();
    input.event(
        &UiEvent::FocusGained { source: mondrian_ui_core::FocusSource::Keyboard },
        &mut ctx,
    );
    input.event(
        &UiEvent::KeyDown {
            key: KeyCode::A,
            modifiers: crate::app_ui::test_utils::primary_text_modifiers(),
        },
        &mut ctx,
    );
    let out_of_domain = -1.25_f64.next_up();
    input.event(&UiEvent::TextInput(out_of_domain.to_string()), &mut ctx);
    assert!(
        actions.borrow().is_empty(),
        "typing stays in the input field"
    );
    input.event(
        &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
        &mut ctx,
    );
    assert_eq!(actions.borrow().len(), 1);
    state.dispatch_action(actions.borrow()[0].clone()).unwrap();
    let expected = ParametricCurves::new(
        original.domain(),
        vec![
            vec![ParametricPoint { x: out_of_domain, ..from }, neighbor],
            vec![],
        ],
    )
    .unwrap();
    assert_eq!(
        value(&state),
        PropertyValue::ParametricCurves(expected.clone())
    );
    assert!(state.undo_timeline().unwrap());
    assert_eq!(value(&state), PropertyValue::ParametricCurves(original));
    assert!(state.redo_timeline().unwrap());
    assert_eq!(value(&state), PropertyValue::ParametricCurves(expected));
}

#[test]
fn inspector_qualifier_sample_editor_preserves_typed_stable_address_and_validity() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let effect_id = EffectId::new();
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: true,
        clip_id: ClipId::new(),
    };
    let parameter = test_parameter_address("mondrian.effect.builtin.qualifier.samples");
    let path = "effect.qualifier.samples".to_owned();
    let samples = QualifierSampleSet::new(vec![
        QualifierSample::new([0.0, 1.0, 0.0], QualifierSampleOperation::Include),
        QualifierSample::new([1.0, 0.0, 0.0], QualifierSampleOperation::Exclude),
    ])
    .expect("valid Qualifier samples");
    let property = InspectorEffectPropertyModel {
        schema: ParameterSchema::v1(
            parameter.parameter_id.clone(),
            PropertyValue::QualifierSamples(samples.clone()),
        ),
        address: parameter.clone(),
        path: path.clone(),
        label: "Samples".to_owned(),
        group_name: None,
        group_label: None,
        description: None,
        enum_labels: BTreeMap::new(),
        presented_choices: None,
        native_enabled: None,
        group_disabled: false,
        initially_disabled: false,
        value: PropertyValue::QualifierSamples(samples.clone()),
        min: None,
        max: None,
        hard_min: None,
        hard_max: None,
        step: None,
        can_reset: true,
        is_animatable: false,
        keyframe_state: None,
        numeric_curve: None,
        parametric_selection: Default::default(),
        parametric_channel_labels: None,
        parametric_background: None,
    };
    assert_eq!(
        effect_property_row_height(&property.value),
        Some(102.0),
        "two samples plus the add row own their full inspector height"
    );
    for locale in [AppUiLocale::EnUs, AppUiLocale::ZhCn, AppUiLocale::Pseudo] {
        let localizer = Localizer::new(locale).expect("catalog");
        let mut widget =
            effect_property_value_widget(&localizer, &property, true, Some(selection), effect_id);
        widget.layout(Rect::new(0.0, 0.0, 220.0, 102.0));
        assert_eq!(widget.child_count(), 3);
        for (index, message_id) in ["inspector-qualifier-include", "inspector-qualifier-exclude"]
            .into_iter()
            .enumerate()
        {
            let row = widget.child(index).expect("sample row");
            assert_eq!(
                row.child(1).expect("operation").accessibility().expect("dropdown").name,
                Some(localizer.text(message_id))
            );
            assert_eq!(
                row.child(2).expect("remove").accessibility().expect("button").name,
                Some(localizer.text("inspector-qualifier-remove-sample"))
            );
        }
        let add_row = widget.child(2).expect("add row");
        for (index, message_id) in [
            "inspector-qualifier-add-include",
            "inspector-qualifier-add-exclude",
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(
                add_row.child(index).expect("add").accessibility().expect("button").name,
                Some(localizer.text(message_id))
            );
        }
        if locale == AppUiLocale::EnUs {
            assert_eq!(localizer.text("inspector-qualifier-include"), "Include");
        }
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
        let add_exclude = widget.child_mut(2).expect("add row").child_mut(1).expect("add exclude");
        let click = Point::new(180.0, 90.0);
        assert!(
            add_exclude.hit_test(click),
            "the add action must be visible in its row"
        );
        add_exclude.event(
            &UiEvent::MouseDown {
                position: click,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );
        add_exclude.event(
            &UiEvent::MouseUp {
                position: click,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );
        let recorded = actions.borrow();
        assert_eq!(recorded.len(), 1);
        let Action::Custom { payload, .. } = &recorded[0] else {
            panic!("author action");
        };
        let payload: VisualEffectSetParameterValuePayload =
            serde_json::from_value(payload.clone()).expect("sample action");
        assert_eq!(payload.clip_id, selection.clip_id);
        assert_eq!(payload.effect_id, effect_id);
        let ParameterValueWrite::Value {
            parameter: written_parameter,
            value: PropertyValue::QualifierSamples(changed),
        } = payload.write
        else {
            panic!("typed sample write");
        };
        assert_eq!(written_parameter, parameter);
        assert_eq!(changed.samples().len(), 3);
        assert_eq!(&changed.samples()[..2], samples.samples());
        assert_eq!(
            changed.samples()[2].operation,
            QualifierSampleOperation::Exclude
        );
    }

    let mut changed = samples.samples().to_vec();
    changed[0].rgb = [0.1, 0.8, 0.2];
    changed.push(QualifierSample::new(
        [0.2, 0.2, 0.9],
        QualifierSampleOperation::Exclude,
    ));
    let Some(Action::Custom { namespace, name, payload }) = qualifier_sample_set_action(
        Some(InspectorPropertyTarget::Effect {
            clip_id: selection.clip_id,
            effect_id,
            parameter: parameter.clone(),
        }),
        changed.clone(),
    ) else {
        panic!("valid Qualifier edit must dispatch");
    };
    assert_eq!(namespace, VISUAL_EFFECT_NAMESPACE);
    assert_eq!(name, VISUAL_EFFECT_SET_PARAMETER_VALUE);
    let payload: VisualEffectSetParameterValuePayload =
        serde_json::from_value(payload).expect("Qualifier action payload");
    let ParameterValueWrite::Value { parameter: written_parameter, value } = payload.write else {
        panic!("expected complete property write");
    };
    assert_eq!(payload.clip_id, selection.clip_id);
    assert_eq!(payload.effect_id, effect_id);
    assert_eq!(written_parameter, parameter);
    assert_eq!(
        value,
        PropertyValue::QualifierSamples(
            QualifierSampleSet::new(changed).expect("same valid sample payload")
        )
    );

    assert!(qualifier_sample_set_action(
        Some(InspectorPropertyTarget::Effect {
            clip_id: selection.clip_id,
            effect_id,
            parameter: test_parameter_address("mondrian.effect.builtin.qualifier.samples"),
        }),
        vec![QualifierSample::new(
            [1.0, 0.0, 0.0],
            QualifierSampleOperation::Exclude,
        )],
    )
    .is_none());
    assert!(qualifier_sample_set_action(
        Some(InspectorPropertyTarget::Effect {
            clip_id: selection.clip_id,
            effect_id,
            parameter: test_parameter_address("mondrian.effect.builtin.qualifier.samples"),
        }),
        Vec::new(),
    )
    .is_none());
}

#[test]
fn inspector_effect_curve_editor_dispatches_structured_curve_value() {
    let effect_id = EffectId::new();
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: true,
        clip_id: ClipId::new(),
    };
    let property = InspectorEffectPropertyModel {
        schema: ParameterSchema::v1(
            mondrian_core::ParameterId::new_static("mondrian.test.curves.master"),
            PropertyValue::Curve(NormalizedCurve::identity()),
        ),
        address: test_parameter_address("mondrian.test.curves.master"),
        path: "curves.master".to_string(),
        label: "Master".to_string(),
        group_name: None,
        group_label: None,
        description: None,
        enum_labels: BTreeMap::new(),
        presented_choices: None,
        native_enabled: None,
        group_disabled: false,
        initially_disabled: false,
        value: PropertyValue::Curve(NormalizedCurve::identity()),
        min: None,
        max: None,
        hard_min: None,
        hard_max: None,
        step: None,
        can_reset: true,
        is_animatable: false,
        keyframe_state: None,
        numeric_curve: None,
        parametric_selection: Default::default(),
        parametric_channel_labels: None,
        parametric_background: None,
    };
    let mut widget = effect_property_value_widget(
        &chinese_localizer(),
        &property,
        true,
        Some(selection),
        effect_id,
    );
    widget.layout(Rect::new(0.0, 0.0, 220.0, 150.0));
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

    assert_eq!(
        widget.event(
            &UiEvent::MouseDown {
                position: Point::new(110.0, 75.0),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Handled
    );

    use crate::app::parameter_gesture::{ParameterGestureAction, ParameterGestureEdit};
    let recorded = actions.borrow();
    assert_eq!(
        recorded.len(),
        2,
        "insertion starts an author lease before changing values"
    );
    let Some(ParameterGestureAction::Begin {
        gesture_id,
        edit: ParameterGestureEdit::Effect(begin),
    }) = ParameterGestureAction::decode(&recorded[0]).expect("typed Begin")
    else {
        panic!("expected initial effect value author lease");
    };
    assert_eq!(begin.clip_id, selection.clip_id);
    assert_eq!(begin.effect_id, effect_id);
    assert_eq!(
        begin.write,
        ParameterValueWrite::Value {
            parameter: property.address.clone(),
            value: property.value.clone(),
        }
    );
    let Some(ParameterGestureAction::Update {
        gesture_id: update_id,
        edit: ParameterGestureEdit::Effect(payload),
    }) = ParameterGestureAction::decode(&recorded[1]).expect("typed Update")
    else {
        panic!("expected complete live curve value");
    };
    assert_eq!(update_id, gesture_id);
    let ParameterValueWrite::Value { parameter, value } = payload.write else {
        panic!("expected complete property write");
    };
    assert_eq!(payload.clip_id, selection.clip_id);
    assert_eq!(payload.effect_id, effect_id);
    assert_eq!(parameter, property.address);
    let PropertyValue::Curve(curve) = value else {
        panic!("expected structured Curve payload");
    };
    assert_eq!(curve.points().len(), 3);
    assert_eq!(curve.points()[0], NormalizedCurvePoint::new(0.0, 0.0));
    assert_eq!(curve.points()[2], NormalizedCurvePoint::new(1.0, 1.0));
    assert!(curve.points()[1].x > 0.4 && curve.points()[1].x < 0.6);
    drop(recorded);
    widget.event(
        &UiEvent::MouseUp {
            position: Point::new(110.0, 75.0),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        &mut ctx,
    );
    assert_eq!(actions.borrow().len(), 3);
    assert!(matches!(
        ParameterGestureAction::decode(&actions.borrow()[2]).expect("typed Finish"),
        Some(ParameterGestureAction::Finish { gesture_id: finish_id }) if finish_id == gesture_id
    ));
}

#[test]
fn inspector_effect_vec3_property_widget_dispatches_component_change() {
    let effect_id = EffectId::new();
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: true,
        clip_id: ClipId::new(),
    };
    let property = InspectorEffectPropertyModel {
        schema: ParameterSchema::v1(
            mondrian_core::ParameterId::new_static("mondrian.test.lighting_direction"),
            PropertyValue::Vec3(glam::Vec3::new(0.1, 0.2, 0.3)),
        ),
        address: test_parameter_address("mondrian.test.lighting_direction"),
        path: "lighting.direction".to_string(),
        label: "Direction".to_string(),
        group_name: None,
        group_label: None,
        description: None,
        enum_labels: BTreeMap::new(),
        presented_choices: None,
        native_enabled: None,
        group_disabled: false,
        initially_disabled: false,
        value: PropertyValue::Vec3(glam::Vec3::new(0.1, 0.2, 0.3)),
        min: Some(0.0),
        max: Some(1.0),
        hard_min: None,
        hard_max: None,
        step: Some(0.01),
        can_reset: true,
        is_animatable: true,
        keyframe_state: None,
        numeric_curve: None,
        parametric_selection: Default::default(),
        parametric_channel_labels: None,
        parametric_background: None,
    };
    let mut widget = effect_property_value_widget(
        &chinese_localizer(),
        &property,
        true,
        Some(selection),
        effect_id,
    );
    widget.layout(Rect::new(0.0, 0.0, 220.0, 94.0));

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

    let result = widget.event(
        &UiEvent::MouseDown {
            position: Point::new(80.0, 75.0),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        &mut ctx,
    );

    assert_eq!(result, EventResult::Handled);
    let recorded = actions.borrow();
    assert_eq!(recorded.len(), 1);
    let Some(crate::app::parameter_gesture::ParameterGestureAction::Begin {
        edit: crate::app::parameter_gesture::ParameterGestureEdit::Effect(payload),
        ..
    }) = crate::app::parameter_gesture::ParameterGestureAction::decode(&recorded[0])
        .expect("valid gesture envelope")
    else {
        panic!("expected effect gesture begin, got {:?}", recorded[0]);
    };
    assert_eq!(payload.clip_id, selection.clip_id);
    assert_eq!(payload.effect_id, effect_id);
    let ParameterValueWrite::Channels { parameter, channel_values } = payload.write else {
        panic!("expected sparse component write");
    };
    assert_eq!(parameter, property.address);
    assert_eq!(channel_values.len(), 1);
    assert_eq!(channel_values[0].0, 2);
    assert!(channel_values[0].1 > 0.3, "third slider should change z");
}

fn slider_bounds(widget: &dyn Widget, bounds: &mut Vec<Rect>) {
    if widget
        .accessibility()
        .is_some_and(|node| node.role == mondrian_ui_core::AccessibilityRole::Slider)
    {
        bounds.push(widget.accessibility_bounds().expect("laid-out slider bounds"));
    }
    for index in 0..widget.child_count() {
        slider_bounds(widget.child(index).expect("declared child"), bounds);
    }
}

#[test]
fn inspector_numeric_slider_keeps_decimal_endpoint_in_author_precision() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    for (value, component, animatable) in [
        (PropertyValue::Vec3(glam::Vec3::splat(0.125)), 2, true),
        (PropertyValue::Float(0.125), 0, true),
        (PropertyValue::Vec3(glam::Vec3::splat(0.125)), 2, false),
        (PropertyValue::Float(0.125), 0, false),
    ] {
        let effect_id = EffectId::new();
        let selection = SelectedClipRef {
            track_id: TrackId::new(),
            is_video_track: true,
            clip_id: ClipId::new(),
        };
        let descriptor =
            mondrian_core::automation::PropertyDescriptor::new("point", "Point", value)
                .with_animatable(animatable)
                .with_numeric_contract(
                    mondrian_core::automation::ParameterUnit::Normalized,
                    mondrian_core::automation::ParameterNumericContract::closed(
                        0.0,
                        0.2,
                        Some(0.01),
                        mondrian_core::automation::ParameterInvalidValuePolicy::Reject,
                    )
                    .expect("exact range"),
                );
        let mut authored = mondrian_core::automation::AnimatedProperty::from_descriptor(descriptor);
        authored.validate().expect("canonical author");
        let property =
            inspector_property_model("point", &authored, TimelineTime::ZERO, &chinese_localizer());
        let mut widget = effect_property_value_widget(
            &chinese_localizer(),
            &property,
            true,
            Some(selection),
            effect_id,
        );
        widget.layout(Rect::new(0.0, 0.0, 220.0, 94.0));
        let mut bounds = Vec::new();
        slider_bounds(widget.as_ref(), &mut bounds);
        let center = bounds[component].center();
        let y = center.y;
        let actions = RefCell::new(Vec::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut router = mondrian_ui_events::EventRouter::new(widget.id());
        let mut tree = mondrian_ui_core::tree::WidgetTreeView::new(widget.as_mut());
        assert_eq!(
            router.route(
                UiEvent::MouseDown {
                    position: center,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut tree,
                &dispatch
            ),
            EventResult::Handled
        );
        router.route(
            UiEvent::MouseMove {
                position: Point::new(500.0, y),
                modifiers: Modifiers::none(),
            },
            &mut tree,
            &dispatch,
        );
        router.route(
            UiEvent::MouseUp {
                position: Point::new(500.0, y),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut tree,
            &dispatch,
        );
        let payload = actions
            .borrow()
            .iter()
            .rev()
            .find_map(
                |action| match crate::app::parameter_gesture::ParameterGestureAction::decode(action)
                    .expect("typed gesture")
                {
                    Some(crate::app::parameter_gesture::ParameterGestureAction::Update {
                        edit: crate::app::parameter_gesture::ParameterGestureEdit::Effect(payload),
                        ..
                    }) => Some(payload),
                    _ => None,
                },
            )
            .expect("captured slider update");
        assert_eq!(payload.clip_id, selection.clip_id);
        assert_eq!(payload.effect_id, effect_id);
        let ParameterValueWrite::Channels { parameter, channel_values } = payload.write else {
            panic!("expected component write");
        };
        assert_eq!(parameter, property.address);
        assert_eq!(
            channel_values,
            vec![(component, 0.2)],
            "exact endpoint with animatable={animatable}"
        );
        authored
            .write_channels(
                TimelineTime::ZERO,
                &channel_values,
                InterpolationType::Linear,
            )
            .expect("Reject admits UI endpoint");
        authored.validate().expect("physical value stays within exact bounds");
        if !animatable {
            assert_eq!(authored.channel_count(), 0);
        }
    }
}

#[test]
fn inspector_vector_slider_uses_its_own_channel_contract() {
    let effect_id = EffectId::new();
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: true,
        clip_id: ClipId::new(),
    };
    let property = InspectorEffectPropertyModel {
        schema: ParameterSchema::v1(
            mondrian_core::ParameterId::new_static("mondrian.test.lighting_direction"),
            PropertyValue::Vec3(glam::Vec3::new(0.1, 20.0, -20.0)),
        )
        .with_channel_numeric_contracts(
            mondrian_core::automation::ParameterUnit::Unitless,
            [(0.0, 1.0, 0.01), (10.0, 30.0, 0.1), (-30.0, -10.0, 1.0)]
                .into_iter()
                .map(|(min, max, step)| {
                    mondrian_core::automation::ParameterNumericContract::closed(
                        min,
                        max,
                        Some(step),
                        mondrian_core::automation::ParameterInvalidValuePolicy::Reject,
                    )
                    .expect("channel contract")
                })
                .collect::<Vec<_>>(),
        ),
        address: test_parameter_address("mondrian.test.lighting_direction"),
        path: "lighting.direction".to_string(),
        label: "Direction".to_string(),
        group_name: None,
        group_label: None,
        description: None,
        enum_labels: BTreeMap::new(),
        presented_choices: None,
        native_enabled: None,
        group_disabled: false,
        initially_disabled: false,
        value: PropertyValue::Vec3(glam::Vec3::new(0.1, 20.0, -20.0)),
        min: Some(0.0),
        max: Some(1.0),
        hard_min: None,
        hard_max: None,
        step: Some(0.01),
        can_reset: true,
        is_animatable: true,
        keyframe_state: None,
        numeric_curve: None,
        parametric_selection: Default::default(),
        parametric_channel_labels: None,
        parametric_background: None,
    };
    let mut widget = effect_property_value_widget(
        &chinese_localizer(),
        &property,
        true,
        Some(selection),
        effect_id,
    );
    let size =
        widget.measure(LayoutConstraint { min: Size::ZERO, max: Size::new(220.0, f32::MAX) });
    widget.layout(Rect::new(0.0, 0.0, 220.0, size.height));

    let mut bounds = Vec::new();
    slider_bounds(widget.as_ref(), &mut bounds);
    assert_eq!(bounds.len(), 3, "one slider for each Vec3 channel");
    let z = bounds[2];
    // Select a value away from the current midpoint using the actual layout,
    // independent of platform font metrics and numeric-input width.
    let position = Point::new(z.x + z.width * 0.8, z.y + z.height * 0.5);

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

    let result = widget.event(
        &UiEvent::MouseDown {
            position,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        &mut ctx,
    );

    assert_eq!(result, EventResult::Handled);
    let recorded = actions.borrow();
    assert_eq!(recorded.len(), 1);
    let Some(crate::app::parameter_gesture::ParameterGestureAction::Begin {
        edit: crate::app::parameter_gesture::ParameterGestureEdit::Effect(payload),
        ..
    }) = crate::app::parameter_gesture::ParameterGestureAction::decode(&recorded[0])
        .expect("valid gesture envelope")
    else {
        panic!("expected effect gesture begin, got {:?}", recorded[0]);
    };
    assert_eq!(payload.clip_id, selection.clip_id);
    assert_eq!(payload.effect_id, effect_id);
    let ParameterValueWrite::Channels { parameter, channel_values } = payload.write else {
        panic!("expected sparse component write");
    };
    assert_eq!(parameter, property.address);
    assert_eq!(channel_values.len(), 1);
    assert_eq!(channel_values[0].0, 2);
    assert!(
        (-30.0..=-10.0).contains(&channel_values[0].1),
        "Z must use its negative range, not X or model scalar hints"
    );
    assert_eq!(
        channel_values[0].1.fract(),
        0.0,
        "Z uses its own integer step"
    );
    assert_ne!(
        channel_values[0].1, -20.0,
        "pointer changes the selected component"
    );
}

#[test]
fn numeric_draft_cancel_preserves_automation_and_history() {
    use mondrian_core::automation::{Keyframe, PropertyHost, PropertyMutation};
    let mut sequence = Sequence::new("Draft Cancellation");
    sequence.settings.frame_rate = Rational::FPS_24;
    let track_id = sequence.video_tracks[0].id;
    let mut clip = Clip::new(AssetId::new(), TimelineTime::ZERO, TimelineTime::ONE).expect("clip");
    for (time, value) in [(TimelineTime::ZERO, 0.25), (TimelineTime::ONE, 0.75)] {
        clip.apply_property_mutation(PropertyMutation::SetKeyframe {
            path: Transform2D::OPACITY_PATH.to_owned(),
            keyframe: Keyframe::linear(time, PropertyValue::Float(value)),
        })
        .expect("seed opacity curve");
    }
    let clip_id = clip.id;
    sequence.video_tracks[0].add_clip(clip).expect("clip");
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    state
        .dispatch_action(crate::app::ui_actions::timeline_seek_action(
            FramePosition::new(1, Rational::new(1, 2)),
        ))
        .expect("seek between keys");
    assert_eq!(
        state.current_timeline_time().expect("time"),
        Some(TimelineTime::new(1, 2).expect("half"))
    );
    let selection = Some(SelectedClipRef { track_id, is_video_track: true, clip_id });
    let snapshot = |state: &AppState| {
        state
            .active_sequence()
            .expect("sequence")
            .find_clip(clip_id)
            .expect("clip")
            .intrinsic_parameter_bag()
    };
    let before = snapshot(&state);
    let address = before.address_for_path(Transform2D::OPACITY_PATH).expect("opacity");
    let mut widget =
        numeric_slider_input_control(50.0_f32, 0.0, 100.0, Some(1.0), 0, true, move |value| {
            inspector_parameter_action(
                selection,
                Some(address.clone()),
                PropertyValue::Float(value / 100.0),
            )
        });
    widget.layout(Rect::new(0.0, 0.0, 220.0, 28.0));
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
    widget.event(
        &UiEvent::MouseDown {
            position: Point::new(190.0, 14.0),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        &mut ctx,
    );
    widget.event(
        &UiEvent::KeyDown {
            key: KeyCode::A,
            modifiers: crate::app_ui::test_utils::primary_text_modifiers(),
        },
        &mut ctx,
    );
    widget.event(&UiEvent::TextInput("75".to_owned()), &mut ctx);
    widget.event(
        &UiEvent::KeyDown { key: KeyCode::Escape, modifiers: Modifiers::none() },
        &mut ctx,
    );
    for action in actions.borrow().iter() {
        state.dispatch_action(action.clone()).expect("numeric action");
    }
    let after = snapshot(&state);
    assert_eq!(
        after, before,
        "cancel must retain original curve and key identities"
    );
    assert!(
        !state.undo_timeline().expect("undo"),
        "canceled drafts must create no history"
    );
    assert!(
        actions.borrow().is_empty(),
        "uncommitted numeric text must not publish author actions"
    );
}

#[test]
fn precise_inspector_entry_commits_and_undoes_exact_integer_and_double_values() {
    use mondrian_core::automation::PropertyDescriptor;
    use mondrian_effects::{
        instantiate_effect_node, register_effect_definition, EffectColorDomainContract,
        EffectDeterminism, EffectExecutionContract, EffectExecutionModes,
        EffectExtensionDefinitionBuilder, EffectGraphTopology, EffectRenderOp,
        EffectResourceLifetime, EffectRoiPropagation, EffectStateModel, EffectTemporalInputExtent,
    };
    let kind = EffectType::External("plugin.test.precise_inspector".to_owned());
    let cases = [
        (
            "float",
            PropertyValue::Float(0.12345679),
            "16777220",
            PropertyValue::Float(16777220.0),
        ),
        (
            "integer",
            PropertyValue::Int(9_007_199_254_740_993),
            "9223372036854775806",
            PropertyValue::Int(i64::MAX - 1),
        ),
        (
            "double",
            PropertyValue::Double(0.12345678901234568),
            "0.23456789012345678",
            PropertyValue::Double(0.23456789012345678),
        ),
        (
            "double_vec2",
            PropertyValue::DoubleVec2([0.12345678901234568, 0.12500000000000003]),
            "0.23456789012345678",
            PropertyValue::DoubleVec2([0.12345678901234568, 0.23456789012345678]),
        ),
        (
            "double_vec3",
            PropertyValue::DoubleVec3([
                0.12345678901234568,
                0.12500000000000003,
                0.12500000000000003,
            ]),
            "0.23456789012345678",
            PropertyValue::DoubleVec3([
                0.12345678901234568,
                0.12500000000000003,
                0.23456789012345678,
            ]),
        ),
        (
            "double_rgb",
            PropertyValue::DoubleRgb([
                0.12345678901234568,
                0.12500000000000003,
                0.12500000000000003,
            ]),
            "0.23456789012345678",
            PropertyValue::DoubleRgb([
                0.12345678901234568,
                0.12500000000000003,
                0.23456789012345678,
            ]),
        ),
        (
            "double_color",
            PropertyValue::DoubleColor([
                0.12345678901234568,
                0.12500000000000003,
                0.12500000000000003,
                0.12500000000000003,
            ]),
            "0.23456789012345678",
            PropertyValue::DoubleColor([
                0.12345678901234568,
                0.12500000000000003,
                0.12500000000000003,
                0.23456789012345678,
            ]),
        ),
        (
            "int_vec2",
            PropertyValue::IntVec2([0, i32::MIN]),
            "2147483647",
            PropertyValue::IntVec2([0, i32::MAX]),
        ),
        (
            "int_vec3",
            PropertyValue::IntVec3([0, i32::MIN, i32::MAX]),
            "-2147483648",
            PropertyValue::IntVec3([0, i32::MIN, i32::MIN]),
        ),
    ];
    let mut builder = EffectExtensionDefinitionBuilder::new(
        kind.key(),
        "Precise Inspector",
        EffectColorDomainContract::SCENE_LINEAR,
    )
    .with_execution_contract(EffectExecutionContract {
        execution_modes: EffectExecutionModes::CPU_F32,
        determinism: EffectDeterminism::Deterministic,
        state_model: EffectStateModel::Stateless,
        temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
        roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
        resource_lifetime: EffectResourceLifetime::Frame,
        topology: EffectGraphTopology::LinearChain,
    })
    .with_branching_graph(|_, _, graph| {
        graph.apply(EffectRenderOp::Sharpen { amount: 0.0 });
    });
    for (name, initial, _, _) in &cases {
        builder = builder.property(
            PropertyDescriptor::new(
                format!("plugin.test.precise_inspector.{name}"),
                *name,
                initial.clone(),
            )
            .with_parameter_id(kind.parameter_id(name).expect("parameter")),
        );
    }
    register_effect_definition(builder.build()).expect("definition");
    let effect = instantiate_effect_node(kind.clone()).expect("effect");
    let effect_id = effect.id;
    let mut sequence = Sequence::new("Precision");
    let track_id = sequence.video_tracks[0].id;
    let mut clip = Clip::new(
        AssetId::new(),
        TimelineTime::ZERO,
        TimelineTime::new(1, 1).expect("duration"),
    )
    .expect("clip");
    let clip_id = clip.id;
    clip.add_effect_node(effect);
    sequence.video_tracks[0].add_clip(clip).expect("add clip");
    let mut state = crate::app::AppState::new();
    state.test_set_sequence(Some(sequence));
    let selection = SelectedClipRef { track_id, is_video_track: true, clip_id };
    for (name, initial, text, expected) in cases {
        let parameter_id = kind.parameter_id(name).expect("parameter");
        let owned = state
            .active_sequence()
            .expect("sequence")
            .find_clip(clip_id)
            .expect("clip")
            .effects[0]
            .properties
            .iter()
            .map(|(_, property)| property)
            .find(|property| property.descriptor.schema.parameter_id == parameter_id)
            .expect("property")
            .clone();
        let path = owned.descriptor.path.clone();
        let property = InspectorEffectPropertyModel {
            schema: owned.descriptor.schema.clone(),
            address: owned.address(),
            path: path.clone(),
            label: name.to_owned(),
            group_name: None,
            group_label: None,
            description: None,
            enum_labels: BTreeMap::new(),
            presented_choices: None,
            native_enabled: None,
            group_disabled: false,
            initially_disabled: false,
            value: initial.clone(),
            min: None,
            max: None,
            hard_min: None,
            hard_max: None,
            step: (name == "double").then_some(0.1),
            can_reset: true,
            is_animatable: true,
            keyframe_state: None,
            numeric_curve: None,
            parametric_selection: Default::default(),
            parametric_channel_labels: None,
            parametric_background: None,
        };
        let mut widget = effect_property_value_widget(
            &chinese_localizer(),
            &property,
            true,
            Some(selection),
            effect_id,
        );
        let component = initial.channel_count().saturating_sub(1);
        let height = effect_property_row_height(&initial).unwrap_or(28.0);
        widget.layout(Rect::new(0.0, 0.0, 220.0, height));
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
        widget.event(
            &UiEvent::MouseDown {
                position: Point::new(190.0, component as f32 * 34.0 + 14.0),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );
        widget.event(
            &UiEvent::KeyDown {
                key: KeyCode::A,
                modifiers: crate::app_ui::test_utils::primary_text_modifiers(),
            },
            &mut ctx,
        );
        widget.event(&UiEvent::TextInput(text.to_owned()), &mut ctx);
        assert!(actions.borrow().is_empty());
        widget.event(
            &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
            &mut ctx,
        );
        assert_eq!(actions.borrow().len(), 1);
        state.dispatch_action(actions.borrow()[0].clone()).expect("author value");
        let snapshot = |state: &crate::app::AppState| {
            state
                .active_sequence()
                .expect("sequence")
                .find_clip(clip_id)
                .expect("clip")
                .effects[0]
                .properties
                .property(&path)
                .expect("property")
                .static_value()
                .clone()
        };
        assert_eq!(snapshot(&state), expected);
        assert!(state.undo_timeline().expect("undo"));
        assert_eq!(snapshot(&state), initial);
        assert!(state.redo_timeline().expect("redo"));
        assert_eq!(snapshot(&state), expected);
        widget.event(
            &UiEvent::KeyDown {
                key: KeyCode::A,
                modifiers: crate::app_ui::test_utils::primary_text_modifiers(),
            },
            &mut ctx,
        );
        widget.event(&UiEvent::TextInput("0".to_owned()), &mut ctx);
        widget.event(
            &UiEvent::KeyDown { key: KeyCode::Escape, modifiers: Modifiers::none() },
            &mut ctx,
        );
        assert_eq!(actions.borrow().len(), 1);
        assert_eq!(snapshot(&state), expected);
    }
}

#[test]
fn inspector_effect_float_property_text_input_preserves_value_between_steps() {
    let effect_id = EffectId::new();
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: true,
        clip_id: ClipId::new(),
    };
    let property = InspectorEffectPropertyModel {
        schema: ParameterSchema::v1(
            mondrian_core::ParameterId::new_static("mondrian.test.color_exposure"),
            PropertyValue::Float(0.2),
        ),
        address: test_parameter_address("mondrian.test.color_exposure"),
        path: "color.exposure".to_string(),
        label: "Exposure".to_string(),
        group_name: None,
        group_label: None,
        description: None,
        enum_labels: BTreeMap::new(),
        presented_choices: None,
        native_enabled: None,
        group_disabled: false,
        initially_disabled: false,
        value: PropertyValue::Float(0.2),
        min: Some(0.0),
        max: Some(1.0),
        hard_min: None,
        hard_max: None,
        step: Some(0.25),
        can_reset: true,
        is_animatable: true,
        keyframe_state: None,
        numeric_curve: None,
        parametric_selection: Default::default(),
        parametric_channel_labels: None,
        parametric_background: None,
    };
    let mut widget = effect_property_value_widget(
        &chinese_localizer(),
        &property,
        true,
        Some(selection),
        effect_id,
    );
    widget.layout(Rect::new(0.0, 0.0, 220.0, 28.0));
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

    assert_eq!(
        widget.event(
            &UiEvent::MouseDown {
                position: Point::new(190.0, 14.0),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Handled
    );
    assert_eq!(
        widget.event(
            &UiEvent::KeyDown {
                key: KeyCode::A,
                modifiers: crate::app_ui::test_utils::primary_text_modifiers()
            },
            &mut ctx,
        ),
        EventResult::Handled
    );
    assert_eq!(
        widget.event(&UiEvent::TextInput("0.62".to_string()), &mut ctx),
        EventResult::Handled
    );
    assert!(actions.borrow().is_empty());
    widget.event(
        &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
        &mut ctx,
    );
    let recorded = actions.borrow();
    assert_eq!(recorded.len(), 1);
    let Action::Custom { payload, .. } = &recorded[0] else {
        panic!("expected inspector custom action, got {:?}", recorded[0]);
    };
    let payload: VisualEffectSetParameterValuePayload =
        serde_json::from_value(payload.clone()).expect("set effect property payload");
    let ParameterValueWrite::Channels { parameter, channel_values } = payload.write else {
        panic!("expected precise Float channel write");
    };
    assert_eq!(channel_values.len(), 1);
    assert_eq!(channel_values[0].0, 0);
    let value = channel_values[0].1;
    assert_eq!(parameter, property.address);
    assert!(
        (value - 0.62).abs() <= 0.0001,
        "expected exact typed value 0.62, got {value}"
    );
}

#[test]
fn inspector_disabled_effect_property_row_remains_editable_for_unlocked_clip() {
    let effect_id = EffectId::new();
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: true,
        clip_id: ClipId::new(),
    };
    let property = InspectorEffectPropertyModel {
        schema: ParameterSchema::v1(
            mondrian_core::ParameterId::new_static("mondrian.test.blur_radius"),
            PropertyValue::Float(0.2),
        ),
        address: test_parameter_address("mondrian.test.blur_radius"),
        path: "blur.radius".to_string(),
        label: "Radius".to_string(),
        group_name: None,
        group_label: None,
        description: None,
        enum_labels: BTreeMap::new(),
        presented_choices: None,
        native_enabled: None,
        group_disabled: false,
        initially_disabled: false,
        value: PropertyValue::Float(0.2),
        min: Some(0.0),
        max: Some(1.0),
        hard_min: None,
        hard_max: None,
        step: Some(0.1),
        can_reset: true,
        is_animatable: true,
        keyframe_state: None,
        numeric_curve: None,
        parametric_selection: Default::default(),
        parametric_channel_labels: None,
        parametric_background: None,
    };
    let disabled_effect = InspectorEffectModel {
        has_image_inputs: false,
        buttons: Vec::new(),
        native_author_view: None,
        native_gui_controller: None,
        groups: None,
        effect_id,
        label: "Gaussian Blur".to_string(),
        enabled: false,
        analysis: None,
        properties: vec![property.clone()],
        channel_matrix: None,
    };
    assert!(
        !disabled_effect.enabled,
        "effect runtime bypass state should not imply read-only property rows"
    );

    let mut widget = effect_property_value_widget(
        &chinese_localizer(),
        &property,
        true,
        Some(selection),
        effect_id,
    );
    widget.layout(Rect::new(0.0, 0.0, 220.0, 28.0));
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

    assert_eq!(
        widget.event(
            &UiEvent::MouseDown {
                position: Point::new(80.0, 14.0),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Handled
    );

    let recorded = actions.borrow();
    assert_eq!(recorded.len(), 1);
    let Some(crate::app::parameter_gesture::ParameterGestureAction::Begin {
        edit: crate::app::parameter_gesture::ParameterGestureEdit::Effect(payload),
        ..
    }) = crate::app::parameter_gesture::ParameterGestureAction::decode(&recorded[0])
        .expect("valid gesture envelope")
    else {
        panic!("expected effect gesture begin, got {:?}", recorded[0]);
    };
    let ParameterValueWrite::Channels { parameter, channel_values } = payload.write else {
        panic!("expected precise Float channel write");
    };
    assert_eq!(channel_values.len(), 1);
    assert_eq!(channel_values[0].0, 0);
    let value = channel_values[0].1;
    assert_eq!(payload.clip_id, selection.clip_id);
    assert_eq!(payload.effect_id, effect_id);
    assert_eq!(parameter, property.address);
    assert!(
        value > 0.2,
        "clicking the enabled property row should update a disabled effect's property, got {value}"
    );
}

#[test]
fn inspector_effect_float_property_keyboard_nudge_sanitizes_descriptor_bounds() {
    let effect_id = EffectId::new();
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: true,
        clip_id: ClipId::new(),
    };
    let property = InspectorEffectPropertyModel {
        schema: ParameterSchema::v1(
            mondrian_core::ParameterId::new_static("mondrian.test.color_exposure"),
            PropertyValue::Float(0.2),
        ),
        address: test_parameter_address("mondrian.test.color_exposure"),
        path: "color.exposure".to_string(),
        label: "Exposure".to_string(),
        group_name: None,
        group_label: None,
        description: None,
        enum_labels: BTreeMap::new(),
        presented_choices: None,
        native_enabled: None,
        group_disabled: false,
        initially_disabled: false,
        value: PropertyValue::Float(0.2),
        min: Some(f64::NAN),
        max: Some(f64::INFINITY),
        hard_min: None,
        hard_max: None,
        step: Some(0.25),
        can_reset: true,
        is_animatable: true,
        keyframe_state: None,
        numeric_curve: None,
        parametric_selection: Default::default(),
        parametric_channel_labels: None,
        parametric_background: None,
    };
    let mut widget = effect_property_value_widget(
        &chinese_localizer(),
        &property,
        true,
        Some(selection),
        effect_id,
    );
    widget.layout(Rect::new(0.0, 0.0, 220.0, 28.0));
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

    assert_eq!(
        widget.event(
            &UiEvent::MouseDown {
                position: Point::new(190.0, 14.0),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Handled
    );
    assert_eq!(
        widget.event(
            &UiEvent::KeyDown { key: KeyCode::Up, modifiers: Modifiers::none() },
            &mut ctx,
        ),
        EventResult::Handled
    );

    let recorded = actions.borrow();
    assert_eq!(recorded.len(), 1);
    let Action::Custom { payload, .. } = &recorded[0] else {
        panic!("expected inspector custom action, got {:?}", recorded[0]);
    };
    let payload: VisualEffectSetParameterValuePayload =
        serde_json::from_value(payload.clone()).expect("set effect property payload");
    let ParameterValueWrite::Channels { parameter, channel_values } = payload.write else {
        panic!("expected precise Float channel write");
    };
    assert_eq!(channel_values.len(), 1);
    assert_eq!(channel_values[0].0, 0);
    let value = channel_values[0].1;
    assert_eq!(parameter, property.address);
    assert!(
        (value - 0.45).abs() <= 0.0001,
        "expected finite stepped nudge, got {value}"
    );
}

#[test]
fn inspector_effect_int_property_number_input_defaults_to_unit_step() {
    let effect_id = EffectId::new();
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: true,
        clip_id: ClipId::new(),
    };
    let property = InspectorEffectPropertyModel {
        schema: ParameterSchema::v1(
            mondrian_core::ParameterId::new_static("mondrian.test.level_iterations"),
            PropertyValue::Int(10),
        ),
        address: test_parameter_address("mondrian.test.level_iterations"),
        path: "levels.iterations".to_string(),
        label: "Iterations".to_string(),
        group_name: None,
        group_label: None,
        description: None,
        enum_labels: BTreeMap::new(),
        presented_choices: None,
        native_enabled: None,
        group_disabled: false,
        initially_disabled: false,
        value: PropertyValue::Int(10),
        min: Some(0.0),
        max: Some(1000.0),
        hard_min: None,
        hard_max: None,
        step: None,
        can_reset: true,
        is_animatable: false,
        keyframe_state: None,
        numeric_curve: None,
        parametric_selection: Default::default(),
        parametric_channel_labels: None,
        parametric_background: None,
    };
    let mut widget = effect_property_value_widget(
        &chinese_localizer(),
        &property,
        true,
        Some(selection),
        effect_id,
    );
    widget.layout(Rect::new(0.0, 0.0, 220.0, 28.0));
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

    assert_eq!(
        widget.event(
            &UiEvent::MouseDown {
                position: Point::new(190.0, 14.0),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Handled
    );
    assert_eq!(
        widget.event(
            &UiEvent::KeyDown {
                key: KeyCode::A,
                modifiers: crate::app_ui::test_utils::primary_text_modifiers()
            },
            &mut ctx,
        ),
        EventResult::Handled
    );
    assert_eq!(
        widget.event(&UiEvent::TextInput("12".to_string()), &mut ctx),
        EventResult::Handled
    );
    widget.event(
        &UiEvent::KeyDown { key: KeyCode::Up, modifiers: Modifiers::none() },
        &mut ctx,
    );
    let recorded = actions.borrow();
    assert_eq!(recorded.len(), 1);
    let Action::Custom { payload, .. } = &recorded[0] else {
        panic!("expected inspector custom action, got {:?}", recorded[0]);
    };
    let payload: VisualEffectSetParameterValuePayload =
        serde_json::from_value(payload.clone()).expect("set effect property payload");
    let ParameterValueWrite::Value { parameter, value } = payload.write else {
        panic!("expected complete property write");
    };
    assert_eq!(parameter, property.address);
    assert_eq!(value, PropertyValue::Int(13));
}

#[test]
fn inspector_effect_color_property_action_uses_typed_payload() {
    let effect_id = EffectId::new();
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: true,
        clip_id: ClipId::new(),
    };
    let color = Color::from_rgba8(24, 96, 180, 220);

    let action = inspector_effect_property_action(
        Some(selection),
        effect_id,
        test_parameter_address("mondrian.test.key_color"),
        PropertyValue::Color(color),
    );

    let Some(Action::Custom { namespace, name, payload }) = action else {
        panic!("expected inspector set effect property action");
    };
    assert_eq!(namespace, VISUAL_EFFECT_NAMESPACE);
    assert_eq!(name, VISUAL_EFFECT_SET_PARAMETER_VALUE);
    let payload: VisualEffectSetParameterValuePayload =
        serde_json::from_value(payload).expect("set effect property payload");
    let ParameterValueWrite::Value { parameter, value } = payload.write else {
        panic!("expected complete property write");
    };
    assert_eq!(payload.clip_id, selection.clip_id);
    assert_eq!(payload.effect_id, effect_id);
    assert_eq!(
        parameter.parameter_id,
        mondrian_core::ParameterId::new_static("mondrian.test.key_color")
    );
    assert_eq!(value, PropertyValue::Color(color));
}

#[test]
fn effect_long_text_controls_confirm_or_cancel_without_partial_author_writes() {
    use mondrian_core::automation::PropertyDescriptor;
    use mondrian_effects::{
        instantiate_effect_node, register_effect_definition, EffectColorDomainContract,
        EffectDeterminism, EffectExecutionContract, EffectExecutionModes,
        EffectExtensionDefinitionBuilder, EffectGraphTopology, EffectRenderOp,
        EffectResourceLifetime, EffectRoiPropagation, EffectStateModel, EffectTemporalInputExtent,
    };
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let kind = EffectType::External("plugin.test.long_text_controls".to_owned());
    let cases = [
        (
            "long",
            "插件文本默认内容".repeat(20),
            "Changed Unicode 文本".to_owned(),
        ),
        (
            "multiline",
            format!("First line\n{}", "第二行参数".repeat(20)),
            "Changed\n第二行".to_owned(),
        ),
        ("empty_multiline", String::new(), "New\n第二行".to_owned()),
        (
            "single_multiline_value",
            "First\nsecond".to_owned(),
            "Changed".to_owned(),
        ),
    ];
    let mut builder = EffectExtensionDefinitionBuilder::new(
        kind.key(),
        "Text controls",
        EffectColorDomainContract::SCENE_LINEAR,
    )
    .with_execution_contract(EffectExecutionContract {
        execution_modes: EffectExecutionModes::CPU_F32,
        determinism: EffectDeterminism::Deterministic,
        state_model: EffectStateModel::Stateless,
        temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
        roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
        resource_lifetime: EffectResourceLifetime::Frame,
        topology: EffectGraphTopology::LinearChain,
    })
    .with_branching_graph(|_, _, graph| {
        graph.apply(EffectRenderOp::Sharpen { amount: 0.0 });
    });
    for (name, initial, _) in &cases {
        builder = builder.property(
            PropertyDescriptor::new(*name, "Vendor text", PropertyValue::Text(initial.clone()))
                .with_parameter_id(kind.parameter_id(name).expect("parameter"))
                .with_animatable(false)
                .with_text_mode(if matches!(*name, "multiline" | "empty_multiline") {
                    mondrian_core::ParameterTextMode::MultiLine
                } else {
                    mondrian_core::ParameterTextMode::SingleLine
                }),
        );
    }
    register_effect_definition(builder.build()).expect("definition");
    let effect = instantiate_effect_node(kind.clone()).expect("effect");
    let effect_id = effect.id;
    let mut sequence = Sequence::new("Text controls");
    let track_id = sequence.video_tracks[0].id;
    let mut clip = Clip::new(
        AssetId::new(),
        TimelineTime::ZERO,
        tt(25, sequence.time_base()),
    )
    .expect("clip");
    let clip_id = clip.id;
    clip.add_effect_node(effect);
    sequence.video_tracks[0].add_clip(clip).expect("placement");
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    let selection = SelectedClipRef { track_id, is_video_track: true, clip_id };
    state.selection.selected_clips = vec![selection];
    for (name, initial, changed) in &cases {
        let model = InspectorPanelModel::from_app_state(&state, &chinese_localizer());
        let property = model.effects[0]
            .properties
            .iter()
            .find(|property| {
                property.address.parameter_id == kind.parameter_id(name).expect("parameter")
            })
            .expect("property");
        assert_eq!(property.label, "Vendor text");
        let multiline = matches!(*name, "multiline" | "empty_multiline");
        let size = effect_property_value_widget(
            &chinese_localizer(),
            property,
            true,
            Some(selection),
            effect_id,
        )
        .measure(LayoutConstraint { min: Size::ZERO, max: Size::new(280.0, f32::MAX) });
        if multiline {
            assert!(
                size.height > 60.0,
                "declared multiline must keep its text area even when empty"
            );
        } else {
            assert!(
                size.height < 60.0,
                "single-line mode must not change with authored line breaks"
            );
        }
        if multiline {
            let constraint = LayoutConstraint { min: Size::ZERO, max: Size::new(280.0, f32::MAX) };
            let required_height = effect_property_value_widget(
                &chinese_localizer(),
                property,
                true,
                Some(selection),
                effect_id,
            )
            .measure(constraint)
            .height;
            let mut panel = PropertyPanel::new("").with_embedded_panel_chrome().with_section(
                PropertySection::new("")
                    .with_row(effect_property_row(
                        &chinese_localizer(),
                        property,
                        true,
                        Some(selection),
                        effect_id,
                        &[],
                    ))
                    .with_row(PropertyRow::new(
                        "After text",
                        Box::new(Button::new("After")),
                    )),
            );
            let size = panel.measure(constraint);
            panel.layout(Rect::new(0.0, 0.0, size.width, size.height));
            let text_control = panel.child(0).expect("multiline control");
            let following_control = panel.child(1).expect("following control");
            let lane_x = size.width - 24.0;
            let top = (0..size.height.ceil() as usize)
                .find(|y| text_control.hit_test(Point::new(lane_x, *y as f32)))
                .expect("the multiline control must have an editable lane")
                as f32;
            assert!(
                text_control.hit_test(Point::new(lane_x, top + required_height - 1.0)),
                "the actual Inspector row must fit all three editable text lines"
            );
            assert!(
                (0..size.height.ceil() as usize).all(|y| {
                    let point = Point::new(lane_x, y as f32);
                    !text_control.hit_test(point) || !following_control.hit_test(point)
                }),
                "the next property must not overlap multiline text"
            );
        }
        assert!(!effect_property_value_widget(
            &chinese_localizer(),
            property,
            false,
            Some(selection),
            effect_id
        )
        .can_focus());
        for confirm in [false, true] {
            let before = state.active_sequence().expect("Sequence").clone();
            let generation = state.project_author_generation();
            let mut widget = effect_property_value_widget(
                &chinese_localizer(),
                property,
                true,
                Some(selection),
                effect_id,
            );
            assert!(widget.can_focus(), "long plugin text must remain editable");
            assert_eq!(
                widget.accessibility().expect("text input").value,
                Some(mondrian_ui_core::AccessibilityValue::Text(initial.clone())),
                "the value must be real editable text, not a placeholder"
            );
            widget.layout(Rect::new(0.0, 0.0, 260.0, 100.0));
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
            widget.event(
                &UiEvent::FocusGained {
                    source: mondrian_ui_core::types::FocusSource::Keyboard,
                },
                &mut ctx,
            );
            assert!(
                !widget.commit_pending_input(&mut ctx),
                "unchanged input must be a no-op"
            );
            let primary = Modifiers {
                ctrl: !cfg!(target_os = "macos"),
                meta: cfg!(target_os = "macos"),
                ..Modifiers::none()
            };
            widget.event(
                &UiEvent::KeyDown { key: KeyCode::A, modifiers: primary },
                &mut ctx,
            );
            widget.event(&UiEvent::TextInput(changed.clone()), &mut ctx);
            assert!(
                actions.borrow().is_empty(),
                "draft must not produce author history"
            );
            assert_eq!(state.active_sequence().expect("Sequence"), &before);
            assert_eq!(state.project_author_generation(), generation);
            if confirm {
                assert!(widget.commit_pending_input(&mut ctx));
                assert!(
                    !widget.commit_pending_input(&mut ctx),
                    "submit must not duplicate a write"
                );
                let recorded = actions.borrow();
                assert_eq!(recorded.len(), 1);
                let Action::Custom { payload, .. } = &recorded[0] else {
                    panic!("author action");
                };
                let payload: VisualEffectSetParameterValuePayload =
                    serde_json::from_value(payload.clone()).expect("text write");
                assert_eq!(
                    payload.write,
                    ParameterValueWrite::Value {
                        parameter: property.address.clone(),
                        value: PropertyValue::Text(changed.clone())
                    }
                );
                state.dispatch_action(recorded[0].clone()).expect("commit text");
                assert!(state.undo_timeline().expect("undo"));
                assert_eq!(
                    state.active_sequence().expect("Sequence").video_tracks[0].clips[0].effects,
                    before.video_tracks[0].clips[0].effects
                );
            } else {
                widget.event(
                    &UiEvent::KeyDown { key: KeyCode::Escape, modifiers: Modifiers::none() },
                    &mut ctx,
                );
                widget.event(&UiEvent::FocusLost, &mut ctx);
                assert!(actions.borrow().is_empty());
                assert_eq!(
                    widget.accessibility().expect("restored text").value,
                    Some(mondrian_ui_core::AccessibilityValue::Text(initial.clone()))
                );
                assert_eq!(state.active_sequence().expect("Sequence"), &before);
                assert_eq!(state.project_author_generation(), generation);
            }
        }
    }
}

#[test]
fn effect_vector_controls_preserve_current_siblings_keys_and_exact_history() {
    use mondrian_core::automation::PropertyDescriptor;
    use mondrian_effects::{
        instantiate_effect_node, register_effect_definition, EffectColorDomainContract,
        EffectDeterminism, EffectExecutionContract, EffectExecutionModes,
        EffectExtensionDefinitionBuilder, EffectGraphTopology, EffectRenderOp,
        EffectResourceLifetime, EffectRoiPropagation, EffectStateModel, EffectTemporalInputExtent,
    };
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let kind = EffectType::External("plugin.test.sparse_vector_controls".to_owned());
    let initial = [
        PropertyValue::Vec2(glam::Vec2::new(f32::from_bits(0x3f800001), 0.75)),
        PropertyValue::Vec3(glam::Vec3::new(f32::from_bits(0x3f800001), 0.75, 0.5)),
        PropertyValue::Vec4([f32::from_bits(0x3f800001), 0.75, 0.5, 0.25]),
    ];
    let mut builder = EffectExtensionDefinitionBuilder::new(
        kind.key(),
        "Sparse vector controls",
        EffectColorDomainContract::SCENE_LINEAR,
    )
    .with_execution_contract(EffectExecutionContract {
        execution_modes: EffectExecutionModes::CPU_F32,
        determinism: EffectDeterminism::Deterministic,
        state_model: EffectStateModel::Stateless,
        temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
        roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
        resource_lifetime: EffectResourceLifetime::Frame,
        topology: EffectGraphTopology::LinearChain,
    })
    .with_branching_graph(|_, _, graph| {
        graph.apply(EffectRenderOp::Sharpen { amount: 0.0 });
    });
    for (index, value) in initial.iter().enumerate() {
        let name = format!("vector{index}");
        builder = builder.property(
            PropertyDescriptor::new(name.clone(), name.clone(), value.clone())
                .with_parameter_id(kind.parameter_id(&name).expect("parameter")),
        );
    }
    register_effect_definition(builder.build()).expect("definition");
    let author_time = TimelineTime::new(3, 25).expect("Clip-local time");
    for (dimension, initial) in initial.into_iter().enumerate() {
        let count = dimension + 2;
        let path = format!("vector{dimension}");
        for animated in [false, true] {
            for index in 0..count {
                let mut effect = instantiate_effect_node(kind.clone()).expect("effect");
                let effect_id = effect.id;
                if animated {
                    effect
                        .apply_property_mutation(PropertyMutation::EnableAnimation {
                            path: path.clone(),
                            time: TimelineTime::ZERO,
                        })
                        .expect("enable animation");
                    effect
                        .apply_property_mutation(PropertyMutation::WriteChannels {
                            path: path.clone(),
                            time: author_time,
                            channel_values: initial
                                .to_channel_values()
                                .into_iter()
                                .enumerate()
                                .collect(),
                            interpolation: mondrian_core::automation::InterpolationType::Linear,
                        })
                        .expect("seed independent keys");
                }
                let owned = effect.properties.property(&path).expect("property").clone();
                let mut sequence = Sequence::new("Vector controls");
                sequence.settings.frame_rate = Rational::new(25, 1);
                let track_id = sequence.video_tracks[0].id;
                let mut clip = Clip::new(
                    AssetId::new(),
                    TimelineTime::new(2, 5).expect("offset"),
                    TimelineTime::new(4, 5).expect("duration"),
                )
                .expect("clip");
                let clip_id = clip.id;
                clip.add_effect_node(effect);
                sequence.video_tracks[0].add_clip(clip).expect("add clip");
                let mut state = AppState::new();
                state.test_set_sequence(Some(sequence));
                state.seek(13).expect("seek inside offset Clip");
                let selection = SelectedClipRef { track_id, is_video_track: true, clip_id };
                let model = InspectorEffectPropertyModel {
                    schema: owned.descriptor.schema.clone(),
                    address: owned.address(),
                    path: path.clone(),
                    label: path.clone(),
                    group_name: None,
                    group_label: None,
                    description: None,
                    enum_labels: BTreeMap::new(),
                    presented_choices: None,
                    native_enabled: None,
                    group_disabled: false,
                    initially_disabled: false,
                    value: initial.clone(),
                    min: None,
                    max: None,
                    hard_min: None,
                    hard_max: None,
                    step: None,
                    can_reset: true,
                    is_animatable: true,
                    keyframe_state: None,
                    numeric_curve: None,
                    parametric_selection: Default::default(),
                    parametric_channel_labels: None,
                    parametric_background: None,
                };
                // Build the actual widget before an independent author edit.
                let mut widget = effect_property_value_widget(
                    &chinese_localizer(),
                    &model,
                    true,
                    Some(selection),
                    effect_id,
                );
                let sibling = (index + 1) % count;
                let sibling_value = f32::from_bits(0x3fc00001);
                let component_action = |index, value| {
                    visual_effect_set_parameter_value_action(VisualEffectSetParameterValuePayload {
                        clip_id,
                        effect_id,
                        write: ParameterValueWrite::Channels {
                            parameter: owned.address(),
                            channel_values: vec![(index, value)],
                        },
                    })
                };
                state
                    .dispatch_action(component_action(sibling, f64::from(sibling_value)))
                    .expect("concurrent sibling write");
                let before = state.active_sequence().expect("sequence").clone();
                let before_property = before.find_clip(clip_id).expect("clip").effects[0]
                    .properties
                    .property_by_address(&owned.address())
                    .expect("stable property")
                    .1
                    .clone();
                let row = widget.child_mut(index).expect("component row");
                row.layout(Rect::new(0.0, 0.0, 220.0, 28.0));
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
                row.event(
                    &UiEvent::MouseDown {
                        position: Point::new(190.0, 14.0),
                        button: MouseButton::Left,
                        modifiers: Modifiers::none(),
                    },
                    &mut ctx,
                );
                row.event(
                    &UiEvent::KeyDown {
                        key: KeyCode::A,
                        modifiers: crate::app_ui::test_utils::primary_text_modifiers(),
                    },
                    &mut ctx,
                );
                row.event(&UiEvent::TextInput("0.625".to_owned()), &mut ctx);
                assert!(actions.borrow().is_empty(), "draft must not write");
                row.event(
                    &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
                    &mut ctx,
                );
                assert_eq!(actions.borrow().len(), 1);
                state.dispatch_action(actions.borrow()[0].clone()).expect("commit component");
                let after = state.active_sequence().expect("sequence").clone();
                let property = after.find_clip(clip_id).expect("clip").effects[0]
                    .properties
                    .property_by_address(&owned.address())
                    .expect("stable property")
                    .1;
                let values = property.evaluate(author_time).to_channel_values();
                assert_eq!(values[index], f64::from(0.625_f32));
                assert_eq!(values[sibling], f64::from(sibling_value));
                for other in 0..count {
                    if other != index {
                        assert_eq!(property.channel(other), before_property.channel(other));
                    }
                }
                if animated {
                    let old_key = before_property
                        .channel(index)
                        .expect("channel")
                        .keyframes()
                        .last()
                        .expect("key");
                    let key =
                        property.channel(index).expect("channel").keyframes().last().expect("key");
                    assert_eq!(key.id, old_key.id);
                    assert_eq!(key.time, author_time);
                    assert_eq!(key.interp_in, old_key.interp_in);
                    assert_eq!(key.interp_out, old_key.interp_out);
                    assert_eq!(key.temporal_flags, old_key.temporal_flags);
                }
                assert!(state.undo_timeline().expect("undo component"));
                assert_eq!(
                    state.current_timeline_time().expect("current time"),
                    Some(TimelineTime::new(13, 25).expect("timeline time")),
                    "undo must preserve the edit cursor",
                );
                let undone = state.active_sequence().expect("sequence");
                assert_eq!(undone.revision.get(), after.revision.get() + 1);
                let mut expected = before;
                expected.revision = undone.revision;
                assert_eq!(undone, &expected);
                assert!(state.redo_timeline().expect("redo component"));
                assert_eq!(
                    state.current_timeline_time().expect("current time"),
                    Some(TimelineTime::new(13, 25).expect("timeline time")),
                    "redo must preserve the edit cursor",
                );
                let redone = state.active_sequence().expect("sequence");
                assert_eq!(redone.revision.get(), after.revision.get() + 2);
                let mut expected = after;
                expected.revision = redone.revision;
                assert_eq!(redone, &expected);
                // Canonical no-op is disabled and must not advance the author generation.
                let noop = component_action(index, f64::from(0.625_f32));
                assert!(!app_state_action_enabled(&noop, &state));
                assert!(matches!(
                    state.dispatch_action(noop),
                    Err(mondrian_core::MondrianError::ActionNotExecuted { .. })
                ));
                assert_eq!(state.active_sequence().expect("sequence"), &expected);
                let invalid = visual_effect_set_parameter_value_action(
                    VisualEffectSetParameterValuePayload {
                        clip_id,
                        effect_id,
                        write: ParameterValueWrite::Channels {
                            parameter: owned.address(),
                            channel_values: vec![(index, 0.7), (index, 0.8)],
                        },
                    },
                );
                assert!(!app_state_action_enabled(&invalid, &state));
                assert!(state.dispatch_action(invalid).is_err());
                assert_eq!(state.active_sequence().expect("sequence"), &expected);
            }
        }
    }
}

fn inspector_number_by_key<'a>(
    widget: &'a mut dyn Widget,
    key: &str,
) -> Option<&'a mut dyn Widget> {
    let matched = widget.as_any().is_some_and(|any| {
        any.downcast_ref::<NumberInput<f32>>()
            .is_some_and(|input| input.control_inspection_key() == Some(key))
            || any
                .downcast_ref::<NumberInput<f64>>()
                .is_some_and(|input| input.control_inspection_key() == Some(key))
    });
    if matched {
        return Some(widget);
    }
    let index = (0..widget.child_count()).find(|&index| {
        fn contains(widget: &dyn Widget, key: &str) -> bool {
            widget.as_any().is_some_and(|any| {
                any.downcast_ref::<NumberInput<f32>>()
                    .is_some_and(|input| input.control_inspection_key() == Some(key))
                    || any
                        .downcast_ref::<NumberInput<f64>>()
                        .is_some_and(|input| input.control_inspection_key() == Some(key))
            }) || (0..widget.child_count())
                .any(|i| widget.child(i).is_some_and(|child| contains(child, key)))
        }
        widget.child(index).is_some_and(|child| contains(child, key))
    })?;
    inspector_number_by_key(widget.child_mut(index)?, key)
}

#[test]
fn inspector_axis_controls_preserve_concurrent_siblings_and_canonical_percent_bits() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    for (path, index, text, expected) in [
        (Transform2D::POSITION_PATH, 0, "42.25", 42.25_f32),
        (Transform2D::POSITION_PATH, 1, "42.25", 42.25_f32),
        (Transform2D::SCALE_PATH, 0, "125", 1.25_f32),
        (Transform2D::SCALE_PATH, 1, "125", 1.25_f32),
        (Transform2D::ANCHOR_POINT_PATH, 0, "42.25", 42.25_f32),
        (Transform2D::ANCHOR_POINT_PATH, 1, "42.25", 42.25_f32),
    ] {
        let original = glam::Vec2::new(f32::from_bits(0x3f800003), f32::from_bits(0x3f800001));
        let opacity = f32::from_bits(0x3e800001);
        let mut sequence = Sequence::new("component edits");
        let mut clip = Clip::new_solid_color(
            AssetId::new(),
            Color::WHITE,
            TimelineTime::ZERO,
            TimelineTime::ONE,
        )
        .expect("clip");
        clip.transform.set_position(original);
        clip.transform.set_scale(original);
        clip.transform.set_anchor_point(original);
        clip.apply_property_mutation(PropertyMutation::SetStaticValue {
            path: Transform2D::OPACITY_PATH.to_owned(),
            value: PropertyValue::Float(opacity),
        })
        .expect("opacity");
        let clip_id = clip.id;
        let track_id = sequence.video_tracks[0].id;
        sequence.video_tracks[0].add_clip(clip).expect("clip");
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        state.selection.selected_clips =
            vec![SelectedClipRef { track_id, is_video_track: true, clip_id }];
        let mut model = AppUiPanelModels::from_app_state(&state).inspector;
        assert_eq!(
            ((model.layer.as_ref().unwrap().opacity_percent / 100.0) as f32).to_bits(),
            opacity.to_bits()
        );
        assert_eq!(
            ((model.layer.as_ref().unwrap().scale_percent[0] / 100.0) as f32).to_bits(),
            original.x.to_bits()
        );
        assert_eq!(
            ((model.layer.as_ref().unwrap().scale_percent[1] / 100.0) as f32).to_bits(),
            original.y.to_bits()
        );
        // Verify independent sparse-axis semantics with the proportion control unlocked.
        model.scale_linked = false;
        model.shows_tint = false;
        model.blend_mode = None;
        let parameter = state
            .active_sequence()
            .expect("sequence")
            .find_clip(clip_id)
            .expect("clip")
            .intrinsic_parameter_bag()
            .address_for_path(path)
            .expect("address");
        let mut panel = inspector_panel(&model, &chinese_localizer());
        let sibling = f32::from_bits(0x40400001);
        state
            .dispatch_action(
                inspector_parameter_channel_action(
                    model.selected_clip,
                    Some(parameter.clone()),
                    1 - index,
                    f64::from(sibling),
                )
                .expect("sibling action"),
            )
            .expect("concurrent sibling edit");
        let mut before = state.active_sequence().expect("sequence").clone();
        let axis = ["X", "Y"][index];
        let key = format!(
            "inspector.layer.{}.{}.{}.{}",
            clip_id, parameter.animation_track_id, parameter.parameter_id, axis
        );
        let widget = inspector_number_by_key(&mut panel, &key).expect("stable transform control");
        widget.layout(Rect::new(0.0, 0.0, 220.0, 32.0));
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
        widget.event(
            &UiEvent::MouseDown {
                position: Point::new(110.0, 16.0),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );
        widget.event(
            &UiEvent::KeyDown {
                key: KeyCode::A,
                modifiers: crate::app_ui::test_utils::primary_text_modifiers(),
            },
            &mut ctx,
        );
        widget.event(&UiEvent::TextInput(text.to_owned()), &mut ctx);
        assert!(actions.borrow().is_empty());
        widget.event(
            &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
            &mut ctx,
        );
        assert_eq!(actions.borrow().len(), 1);
        state.dispatch_action(actions.borrow()[0].clone()).expect("commit axis");
        let value = state
            .active_sequence()
            .expect("sequence")
            .find_clip(clip_id)
            .expect("clip")
            .intrinsic_parameter_bag()
            .evaluate(path, TimelineTime::ZERO)
            .expect("value");
        let PropertyValue::Vec2(value) = value else {
            panic!("vector");
        };
        assert_eq!(value[index].to_bits(), expected.to_bits());
        assert_eq!(value[1 - index].to_bits(), sibling.to_bits());
        assert!(state.undo_timeline().expect("undo axis"));
        let undone = state.active_sequence().expect("sequence");
        assert_eq!(undone.revision.get(), before.revision.get() + 2);
        before.revision = undone.revision;
        assert_eq!(state.active_sequence().expect("sequence"), &before);
    }
}

#[test]
fn inspector_linked_scale_text_edit_preserves_proportion_in_one_author_transaction() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut sequence = Sequence::new("linked scale");
    let mut clip = Clip::new_solid_color(
        AssetId::new(),
        Color::WHITE,
        TimelineTime::ZERO,
        TimelineTime::ONE,
    )
    .unwrap();
    let original = glam::Vec2::new(1.5, -0.75);
    clip.transform.set_scale(original);
    let clip_id = clip.id;
    let address = clip
        .intrinsic_parameter_bag()
        .address_for_path(Transform2D::SCALE_PATH)
        .unwrap();
    sequence.video_tracks[0].add_clip(clip).unwrap();
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    state.select_clip_by_id(clip_id).unwrap();
    let model = AppUiPanelModels::from_app_state(&state).inspector;
    assert!(model.scale_linked);
    let mut panel = inspector_panel(&model, &chinese_localizer());
    let key = format!(
        "inspector.layer.{}.{}.{}.X",
        clip_id, address.animation_track_id, address.parameter_id
    );
    let widget = inspector_number_by_key(&mut panel, &key).expect("scale X field");
    widget.layout(Rect::new(0.0, 0.0, 220.0, 32.0));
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
    for event in [
        UiEvent::MouseDown {
            position: Point::new(110.0, 16.0),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::KeyDown {
            key: KeyCode::A,
            modifiers: crate::app_ui::test_utils::primary_text_modifiers(),
        },
        UiEvent::TextInput("300".to_owned()),
        UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
    ] {
        widget.event(&event, &mut ctx);
    }
    assert_eq!(actions.borrow().len(), 1);
    let generation = state.project_author_generation();
    state.dispatch_action(actions.borrow()[0].clone()).unwrap();
    assert_eq!(state.project_author_generation(), generation + 1);
    let scale = |state: &AppState| {
        state
            .active_sequence()
            .unwrap()
            .find_clip(clip_id)
            .unwrap()
            .transform
            .get_scale(TimelineTime::ZERO)
    };
    assert_eq!(scale(&state), glam::Vec2::new(3.0, -1.5));
    assert!(state.undo_timeline().unwrap());
    assert_eq!(scale(&state), original);
}

#[test]
fn numeric_slider_input_control_text_input_dispatches_typed_transform_action() {
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: true,
        clip_id: ClipId::new(),
    };
    let parameter = test_parameter_address("mondrian.transform.rotation");
    let expected_parameter = parameter.clone();
    let mut widget =
        numeric_slider_input_control(12.0, -180.0, 180.0, Some(0.1), 1, true, move |value| {
            inspector_parameter_action(
                Some(selection),
                Some(parameter.clone()),
                PropertyValue::Float(value),
            )
        });
    widget.layout(Rect::new(0.0, 0.0, 220.0, 28.0));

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

    assert_eq!(
        widget.event(
            &UiEvent::MouseDown {
                position: Point::new(190.0, 14.0),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Handled
    );
    assert_eq!(
        widget.event(
            &UiEvent::KeyDown {
                key: KeyCode::A,
                modifiers: crate::app_ui::test_utils::primary_text_modifiers()
            },
            &mut ctx,
        ),
        EventResult::Handled
    );
    assert_eq!(
        widget.event(&UiEvent::TextInput("45.6".to_string()), &mut ctx),
        EventResult::Handled
    );

    assert!(actions.borrow().is_empty());
    widget.event(
        &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
        &mut ctx,
    );
    let recorded = actions.borrow();
    assert_eq!(recorded.len(), 1);
    let Action::Custom { namespace, name, payload } = &recorded[0] else {
        panic!("expected inspector custom action, got {:?}", recorded[0]);
    };
    assert_eq!(namespace, CLIP_NAMESPACE);
    assert_eq!(name, CLIP_WRITE_PARAMETER_VALUES);
    let payload: ClipWriteParameterValuesPayload =
        serde_json::from_value(payload.clone()).expect("transform payload");
    assert_eq!(payload.clip_id, selection.clip_id);
    assert_eq!(payload.writes.len(), 1);
    assert_eq!(*payload.writes[0].parameter(), expected_parameter);
    let ParameterValueWrite::Value { value: PropertyValue::Float(value), .. } = payload.writes[0]
    else {
        panic!("rotation payload must remain Float");
    };
    assert!((value - 45.6).abs() < 0.0001);
}

#[test]
fn numeric_slider_input_control_disabled_text_input_does_not_dispatch() {
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: true,
        clip_id: ClipId::new(),
    };
    let parameter = test_parameter_address("mondrian.transform.opacity");
    let mut widget =
        numeric_slider_input_control(50.0, 0.0, 100.0, Some(1.0), 0, false, move |value| {
            inspector_parameter_action(
                Some(selection),
                Some(parameter.clone()),
                PropertyValue::Float(value / 100.0),
            )
        });
    widget.layout(Rect::new(0.0, 0.0, 220.0, 28.0));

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

    assert_eq!(
        widget.event(
            &UiEvent::MouseDown {
                position: Point::new(190.0, 14.0),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Ignored
    );
    assert_eq!(
        widget.event(&UiEvent::TextInput("75".to_string()), &mut ctx),
        EventResult::Ignored
    );
    assert!(actions.borrow().is_empty());
}

#[test]
fn ocio_color_space_transform_inspector_uses_canonical_project_spaces() {
    let kind = EffectType::OcioColorSpaceTransform;
    let mut effect = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
    effect
        .set_static_value_by_parameter(
            &kind.parameter_id("input_color_space").unwrap(),
            PropertyValue::Text("Linear Rec.2020".to_owned()),
        )
        .unwrap();
    let mut sequence = Sequence::new("OCIO color spaces");
    let track_id = sequence.video_tracks[0].id;
    let mut clip = Clip::new(
        AssetId::new(),
        TimelineTime::ZERO,
        tt(25, sequence.time_base()),
    )
    .unwrap();
    let clip_id = clip.id;
    clip.add_effect_node(effect);
    sequence.video_tracks[0].add_clip(clip).unwrap();
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    state.selection.selected_clips.push(SelectedClipRef {
        track_id,
        is_video_track: true,
        clip_id,
    });
    let english = Localizer::new(AppUiLocale::EnUs).unwrap();
    let model = InspectorPanelModel::from_app_state(&state, &english);
    let [mode, input, output] = model.effects[0].properties.as_slice() else {
        panic!("OCIO conversion exposes its selector and two endpoint controls");
    };
    assert_eq!(mode.value, PropertyValue::Enum("convert".into()));
    assert_eq!(mode.enum_labels.len(), 5);
    assert_eq!(
        mode.enum_labels["display_input"],
        "Decode Display Input (Inverse View)"
    );
    assert_eq!(input.enum_labels[""], "Sequence Working Space");
    assert_eq!(input.label, "Input Color Space");
    assert_eq!(
        input.value,
        PropertyValue::Text("Linear Rec.2020".to_owned())
    );
    assert_eq!(output.label, "Output Color Space");
    assert_eq!(output.value, PropertyValue::Text(String::new()));
    assert_eq!(input.enum_labels, output.enum_labels);
    assert_eq!(
        input.enum_labels.get("Linear Rec.2020").map(String::as_str),
        Some("Linear Rec.2020")
    );
    assert!(!input.schema.is_animatable && !output.schema.is_animatable);
    for (key, count) in [("cdl", 11), ("display_input", 3), ("look", 2), ("file", 2)] {
        let clip = state.active_sequence_mut_uncommitted().unwrap().find_clip_mut(clip_id).unwrap();
        clip.effects[0]
            .set_static_value_by_parameter(
                &kind.parameter_id("mode").unwrap(),
                PropertyValue::Enum(key.into()),
            )
            .unwrap();
        let model = InspectorPanelModel::from_app_state(&state, &english);
        let rows = &model.effects[0].properties;
        assert_eq!(rows.len(), count);
        assert!(rows.iter().all(|row| !row.schema.is_animatable));
        if key == "cdl" {
            assert_eq!(rows[1].label, "Red Slope");
            assert!(rows[1..]
                .iter()
                .all(|row| row.schema.numeric.is_some() && row.enum_labels.is_empty()));
        } else {
            assert!(rows[1..].iter().all(|row| row.enum_labels.contains_key("")));
        }
    }
}

#[test]
fn app_state_models_disable_effect_actions_for_locked_selected_track() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("edit");
    let tb = sequence.time_base();
    let clip = Clip::new(AssetId::new(), tt(0, tb), tt(30, tb)).expect("valid clip");
    let clip_id = clip.id;
    let track_id = sequence.video_tracks[0].id;
    sequence.video_tracks[0].add_clip(clip).expect("add video clip");
    sequence.video_tracks[0].is_locked = true;
    state.test_set_sequence(Some(sequence));
    state.selection.selected_clips.push(SelectedClipRef {
        track_id,
        is_video_track: true,
        clip_id,
    });

    let english = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
    let english_model = InspectorPanelModel::from_app_state(&state, &english);
    assert_eq!(
        english_model.edit_disabled_reason.as_deref(),
        Some("The selected clip's track is locked")
    );
    let chinese_model = InspectorPanelModel::from_app_state(&state, &chinese_localizer());
    assert_eq!(
        chinese_model.edit_disabled_reason.as_deref(),
        Some("所选剪辑所在轨道已锁定")
    );
    let models = AppUiPanelModels::from_app_state(&state);

    assert!(models.effects.subtitle.is_empty());
    assert!(models.effects.items.iter().all(|item| item.activate_action.is_none()));
    assert!(models
        .effects
        .items
        .iter()
        .all(|item| item.icon.is_none() && item.badge.is_none() && item.subtitle.is_empty()));
}

#[test]
fn app_state_timeline_model_uses_app_command_availability_for_locked_tracks() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("edit");
    let tb = sequence.time_base();
    let clip = Clip::new(AssetId::new(), tt(0, tb), tt(30, tb)).expect("valid clip");
    let clip_id = clip.id;
    let track_id = sequence.video_tracks[0].id;
    sequence.video_tracks[0].add_clip(clip).expect("add video clip");
    sequence.video_tracks[0].is_locked = true;
    state.test_set_sequence(Some(sequence));
    state.selection.selected_clips.push(SelectedClipRef {
        track_id,
        is_video_track: true,
        clip_id,
    });
    state.seek(15).expect("seek");

    let model = TimelinePanelModel::from_app_state(&state);

    assert!(model.edit_command_available(TimelineEditCommand::CopySelection));
    for command in [
        TimelineEditCommand::CutSelection,
        TimelineEditCommand::DuplicateSelection,
        TimelineEditCommand::DeleteSelection,
        TimelineEditCommand::RippleDeleteSelection,
        TimelineEditCommand::SplitAtPlayhead,
        TimelineEditCommand::TrimSelectionInToPlayhead,
        TimelineEditCommand::TrimSelectionOutToPlayhead,
        TimelineEditCommand::RollSelectedCutToPlayhead,
        TimelineEditCommand::SlipSelection { delta_frames: -1 },
        TimelineEditCommand::SlipSelection { delta_frames: 1 },
        TimelineEditCommand::SlideSelection { delta_frames: -1 },
        TimelineEditCommand::SlideSelection { delta_frames: 1 },
        TimelineEditCommand::EnableSelection,
        TimelineEditCommand::DisableSelection,
    ] {
        assert!(!model.edit_command_available(command), "{command:?}");
    }
}

#[test]
fn app_state_timeline_model_uses_edge_specific_trim_availability() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("edit");
    let tb = sequence.time_base();
    let clip = Clip::new(AssetId::new(), tt(10, tb), tt(20, tb)).expect("valid clip");
    let clip_id = clip.id;
    let track_id = sequence.video_tracks[0].id;
    sequence.video_tracks[0].add_clip(clip).expect("add video clip");
    state.test_set_sequence(Some(sequence));
    state.selection.selected_clips.push(SelectedClipRef {
        track_id,
        is_video_track: true,
        clip_id,
    });

    state.seek(10).expect("seek");
    let at_clip_start = TimelinePanelModel::from_app_state(&state);
    assert!(!at_clip_start.edit_command_available(TimelineEditCommand::TrimSelectionInToPlayhead));
    assert!(at_clip_start.edit_command_available(TimelineEditCommand::TrimSelectionOutToPlayhead));

    state.seek(29).expect("seek");
    let at_clip_end = TimelinePanelModel::from_app_state(&state);
    assert!(at_clip_end.edit_command_available(TimelineEditCommand::TrimSelectionInToPlayhead));
    assert!(!at_clip_end.edit_command_available(TimelineEditCommand::TrimSelectionOutToPlayhead));
}

#[test]
fn app_state_models_mark_inspector_readonly_for_locked_selected_track() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("edit");
    let tb = sequence.time_base();
    let clip = Clip::new(AssetId::new(), tt(0, tb), tt(30, tb)).expect("valid clip");
    let clip_id = clip.id;
    let track_id = sequence.video_tracks[0].id;
    sequence.video_tracks[0].add_clip(clip).expect("add video clip");
    sequence.video_tracks[0].is_locked = true;
    state.test_set_sequence(Some(sequence));
    state.selection.selected_clips.push(SelectedClipRef {
        track_id,
        is_video_track: true,
        clip_id,
    });

    let models = AppUiPanelModels::from_app_state(&state);

    assert_eq!(
        models.inspector.selected_clip,
        Some(SelectedClipRef { track_id, is_video_track: true, clip_id })
    );
    assert!(!models.inspector.is_editable);
    assert_eq!(
        models.inspector.edit_disabled_reason.as_deref(),
        Some("所选剪辑所在轨道已锁定")
    );
}

#[test]
fn demo_asset_model_uses_explicit_item_actions() {
    let model = demo_asset_model();

    assert!(model.items.iter().all(|item| item.activate_action.is_some()));
    assert!(model.items.iter().all(|item| item.select_action.is_some()));
    let action = model.items[0].select_action.as_ref().expect("select");
    let Action::Custom { namespace, name, payload } = action else {
        panic!("expected demo custom action, got {action:?}");
    };
    assert_eq!(namespace, "ui.demo_panel");
    assert_eq!(name, "assets.select.footage");
    assert!(payload.is_null());

    let action = model.items[0].activate_action.as_ref().expect("activate");
    let Action::Custom { namespace, name, payload } = action else {
        panic!("expected demo custom action, got {action:?}");
    };
    assert_eq!(namespace, "ui.demo_panel");
    assert_eq!(name, "assets.activate.footage");
    assert!(payload.is_null());
}

#[test]
fn timeline_model_uses_solid_color_clip_color() {
    let mut sequence = Sequence::new("edit");
    let tb = sequence.time_base();
    let color = Color::from_rgba8(12, 34, 56, 200);
    let solid =
        Clip::new_solid_color(AssetId::new(), color, tt(0, tb), tt(30, tb)).expect("valid clip");
    sequence.video_tracks[0].add_clip(solid).expect("add solid clip");
    let display_track_index = video_display_index(&sequence, 0);

    let model = TimelinePanelModel::from_sequence(&sequence, &[], &[]);

    assert_eq!(model.tracks[display_track_index].clips[0].label, "纯色层");
    assert_eq!(
        model.tracks[display_track_index].clips[0].color.map(|c| c.to_rgba8()),
        Some(color.to_rgba8())
    );
}

#[test]
fn timeline_clip_fallback_colors_use_theme_tokens() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    mondrian_ui_theme::set_theme_preset(mondrian_ui_theme::ThemePreset::Light);
    let mut sequence = Sequence::new("edit");
    let tb = sequence.time_base();
    sequence.video_tracks[0]
        .add_clip(Clip::new(AssetId::new(), tt(0, tb), tt(30, tb)).expect("valid clip"))
        .expect("add video clip");
    sequence.video_tracks[0]
        .add_clip(
            Clip::new_adjustment_layer(AssetId::new(), tt(40, tb), tt(30, tb)).expect("valid clip"),
        )
        .expect("add adjustment clip");
    sequence.audio_tracks[0]
        .add_clip(Clip::new(AssetId::new(), tt(0, tb), tt(30, tb)).expect("valid clip"))
        .expect("add audio clip");

    let model = TimelinePanelModel::from_sequence(&sequence, &[], &[]);
    let colors = current_theme().colors.clone();
    let video_track = video_display_index(&sequence, 0);
    let first_audio_track = sequence.video_tracks.len();

    assert_eq!(
        model.tracks[video_track].clips[0].color,
        Some(colors.timeline_clip_video)
    );
    assert_eq!(
        model.tracks[video_track].clips[1].color,
        Some(colors.timeline_clip_adjustment)
    );
    assert_eq!(
        model.tracks[first_audio_track].clips[0].color,
        Some(colors.timeline_clip_audio)
    );
}

#[test]
fn panel_domain_accents_use_theme_tokens() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    mondrian_ui_theme::set_theme_preset(mondrian_ui_theme::ThemePreset::Light);
    let colors = current_theme().colors.clone();

    assert_eq!(asset_kind_accent(&AssetKind::Video), colors.media_video);
    assert_eq!(asset_kind_accent(&AssetKind::Audio), colors.media_audio);
    assert_eq!(
        asset_kind_accent(&AssetKind::AdjustmentLayer),
        colors.media_adjustment
    );
    assert_eq!(
        asset_kind_accent(&AssetKind::SolidColor),
        colors.media_solid
    );
    assert_eq!(
        effect_node_accent(&EffectType::External("extension.demo".to_owned())),
        colors.effect_external
    );
    assert_eq!(
        effect_node_accent(&EffectType::GaussianBlur),
        colors.effect_filter
    );
    assert_eq!(
        effect_node_accent(&EffectType::Sharpen),
        colors.effect_filter
    );
    assert_eq!(effect_node_accent(&EffectType::Lut3D), colors.effect_lut);
    assert_eq!(
        effect_node_accent(&EffectType::ChromaKey),
        colors.effect_key
    );
    assert_eq!(effect_node_accent(&EffectType::LumaKey), colors.effect_key);
    assert_eq!(
        effect_node_accent(&EffectType::Vignette),
        colors.effect_default
    );
}

#[test]
fn live_visual_curve_samples_equal_real_author_results() {
    use crate::app::product_action::{ClipCurveEditPayload, ClipEditNumericCurvePayload};
    for interpolation in [
        InterpolationType::Hold,
        InterpolationType::Linear,
        InterpolationType::Bezier,
        InterpolationType::AutoBezier,
        InterpolationType::ContinuousBezier,
    ] {
        for nonzero_handles in [false, true] {
            if nonzero_handles
                && !matches!(
                    interpolation,
                    InterpolationType::Bezier | InterpolationType::ContinuousBezier
                )
            {
                continue;
            }
            for operation in 0..3 {
                let mut sequence = mondrian_timeline::Sequence::new("Visual sample acceptance");
                let clip =
                    Clip::new_basic_title("Title", "Arial", TimelineTime::ZERO, TimelineTime::ONE)
                        .unwrap();
                let clip_id = clip.id;
                let selection = SelectedClipRef {
                    track_id: sequence.video_tracks[0].id,
                    is_video_track: true,
                    clip_id,
                };
                sequence.video_tracks[0].add_clip(clip).unwrap();
                let mut state = crate::app::AppState::new();
                state.test_set_sequence(Some(sequence));
                state.select_clip_by_id(clip_id).unwrap();
                let initial = opacity_curve_model_for_clip(
                    state.active_sequence().unwrap().find_clip(clip_id).unwrap(),
                    mondrian_core::Rational::new(1, 30),
                    state
                        .active_sequence()
                        .expect("sequence")
                        .find_clip(clip_id)
                        .expect("clip")
                        .clip_time_in,
                )
                .unwrap();
                for (x, y) in [(0.0, 0.2), (0.5, 0.8), (1.0, 0.4)] {
                    let keyframe_id = KeyframeId::new();
                    state
                        .dispatch_action(
                            inspector_curve_edit_action(
                                Some(selection),
                                &initial,
                                CurveEdit::Insert {
                                    keyframe_id,
                                    index: 1,
                                    point: CurvePoint::new(x, y),
                                },
                            )
                            .unwrap(),
                        )
                        .unwrap();
                    let current = opacity_curve_model_for_clip(
                        state.active_sequence().unwrap().find_clip(clip_id).unwrap(),
                        mondrian_core::Rational::new(1, 30),
                        state
                            .active_sequence()
                            .expect("sequence")
                            .find_clip(clip_id)
                            .expect("clip")
                            .clip_time_in,
                    )
                    .unwrap();
                    if current
                        .keys
                        .iter()
                        .find(|key| key.keyframe_id == Some(keyframe_id))
                        .unwrap()
                        .interpolation
                        != Some(interpolation)
                    {
                        state
                            .dispatch_action(clip_edit_numeric_curve_action(
                                ClipEditNumericCurvePayload {
                                    channel_index: 0,
                                    clip_id,
                                    parameter: initial.property.clone(),
                                    edit: ClipCurveEditPayload::SetInterpolation {
                                        keyframe_id,
                                        interpolation,
                                    },
                                },
                            ))
                            .unwrap();
                    }
                }
                if nonzero_handles {
                    state.active_sequence_mut_uncommitted().unwrap().find_clip_mut(clip_id).unwrap()
                    .transform.apply_property_mutation(mondrian_core::automation::PropertyMutation::UpdateChannelKeyframeHandles {
                        path: Transform2D::OPACITY_PATH.to_owned(),
                        time: TimelineTime::new(1, 2).unwrap(),
                        channel_index: 0,
                        interp_in: mondrian_core::automation::KeyframeInterpolation::Bezier(mondrian_core::automation::ExactBezierHandle {
                            time_offset: TimelineTime::new(-1, 4).unwrap(),
                            value_offset: -1.0 / 3.0,
                        }),
                        interp_out: mondrian_core::automation::KeyframeInterpolation::Bezier(mondrian_core::automation::ExactBezierHandle {
                            time_offset: TimelineTime::new(1, 4).unwrap(),
                            value_offset: -1.0 / 2.0,
                        }),
                    }).unwrap();
                }
                let model = opacity_curve_model_for_clip(
                    state.active_sequence().unwrap().find_clip(clip_id).unwrap(),
                    mondrian_core::Rational::new(1, 30),
                    state
                        .active_sequence()
                        .expect("sequence")
                        .find_clip(clip_id)
                        .expect("clip")
                        .clip_time_in,
                )
                .unwrap();
                assert_eq!(model.keys[1].interpolation, Some(interpolation));
                if nonzero_handles {
                    let key = model
                        .curve_source
                        .keyframe_by_id(model.keys[1].keyframe_id.unwrap())
                        .unwrap();
                    for handle in [key.interp_in, key.interp_out] {
                        assert!(
                            matches!(handle, mondrian_core::automation::KeyframeInterpolation::Bezier(handle) if handle.value_offset != 0.0),
                            "the nonzero control fixture must retain authored handles"
                        );
                    }
                }
                let mut preview_source = model.curve_source.clone();
                if operation == 0 {
                    let intermediate = CurveEdit::Move {
                        target: numeric_target(&model, 1),
                        point: CurvePoint::new(0.55, 0.65),
                    };
                    let predicted = property_panels::preview_numeric_curve_points(
                        &model,
                        &mut preview_source,
                        intermediate.clone(),
                    )
                    .unwrap();
                    state
                        .dispatch_action(
                            inspector_curve_edit_action(Some(selection), &model, intermediate)
                                .unwrap(),
                        )
                        .unwrap();
                    let current = opacity_curve_model_for_clip(
                        state.active_sequence().unwrap().find_clip(clip_id).unwrap(),
                        mondrian_core::Rational::new(1, 30),
                        state
                            .active_sequence()
                            .expect("sequence")
                            .find_clip(clip_id)
                            .expect("clip")
                            .clip_time_in,
                    )
                    .unwrap();
                    assert_eq!(
                        predicted, current.display_points,
                        "intermediate preview must match author state"
                    );
                }
                let edit = match operation {
                    0 => CurveEdit::Move {
                        target: numeric_target(&model, 1),
                        point: CurvePoint::new(0.6, 0.7),
                    },
                    1 => CurveEdit::Insert {
                        keyframe_id: KeyframeId::new(),
                        index: 1,
                        point: CurvePoint::new(0.25, 0.3),
                    },
                    _ => CurveEdit::Delete { target: numeric_target(&model, 1) },
                };
                let display = property_panels::preview_numeric_curve_points(
                    &model,
                    &mut preview_source,
                    edit.clone(),
                )
                .unwrap();
                state
                    .dispatch_action(
                        inspector_curve_edit_action(Some(selection), &model, edit.clone()).unwrap(),
                    )
                    .unwrap();
                let authored = opacity_curve_model_for_clip(
                    state.active_sequence().unwrap().find_clip(clip_id).unwrap(),
                    mondrian_core::Rational::new(1, 30),
                    state
                        .active_sequence()
                        .expect("sequence")
                        .find_clip(clip_id)
                        .expect("clip")
                        .clip_time_in,
                )
                .unwrap();
                assert_eq!(
                display, authored.display_points,
                "canonical sample mismatch for {interpolation:?}/{edit:?}, nonzero handles: {nonzero_handles}"
            );
            }
        }
    }
}

#[test]
fn live_visual_curve_return_to_origin_restores_exact_author_coordinates() {
    use crate::app::parameter_gesture::{
        ParameterCurveGestureTarget, ParameterGestureAction, ParameterGestureEdit,
    };
    use mondrian_core::automation::{
        ExactBezierHandle, Keyframe, KeyframeInterpolation, PropertyMutation,
    };
    let mut sequence = mondrian_timeline::Sequence::new("Exact curve gesture origin");
    let mut clip =
        Clip::new_basic_title("Title", "Arial", TimelineTime::ZERO, TimelineTime::ONE).unwrap();
    let clip_id = clip.id;
    let mut key = Keyframe::linear(TimelineTime::new(1, 3).unwrap(), PropertyValue::Float(0.8));
    key.interp_in = KeyframeInterpolation::Bezier(ExactBezierHandle {
        time_offset: TimelineTime::new(-1, 4).unwrap(),
        value_offset: -0.1,
    });
    key.interp_out = KeyframeInterpolation::Bezier(ExactBezierHandle {
        time_offset: TimelineTime::new(1, 4).unwrap(),
        value_offset: 0.1,
    });
    let key_id = key.id;
    for seeded in [
        Keyframe::linear(TimelineTime::ZERO, PropertyValue::Float(0.0)),
        key.clone(),
        Keyframe::linear(TimelineTime::ONE, PropertyValue::Float(1.0)),
    ] {
        clip.transform
            .apply_property_mutation(PropertyMutation::SetKeyframe {
                path: Transform2D::OPACITY_PATH.to_owned(),
                keyframe: seeded,
            })
            .unwrap();
    }
    let selection = SelectedClipRef {
        track_id: sequence.video_tracks[0].id,
        is_video_track: true,
        clip_id,
    };
    sequence.video_tracks[0].add_clip(clip).unwrap();
    let mut state = crate::app::AppState::new();
    state.test_set_sequence(Some(sequence));
    state.select_clip_by_id(clip_id).unwrap();
    let original = state.active_sequence().unwrap().clone();
    let model = opacity_curve_model_for_clip(
        state.active_sequence().unwrap().find_clip(clip_id).unwrap(),
        mondrian_core::Rational::new(1, 30),
        state
            .active_sequence()
            .expect("sequence")
            .find_clip(clip_id)
            .expect("clip")
            .clip_time_in,
    )
    .unwrap();
    let index = model
        .keys
        .iter()
        .position(|candidate| candidate.keyframe_id == Some(key_id))
        .unwrap();
    let gesture_id = mondrian_core::AuthoringGestureId::new();
    state
        .dispatch_action(
            ParameterGestureAction::BeginCurve {
                gesture_id,
                target: ParameterCurveGestureTarget::Clip {
                    clip_id,
                    channel_index: model.channel_index,
                    parameter: model.property.clone(),
                },
            }
            .action(),
        )
        .unwrap();
    let mut preview_source = model.curve_source.clone();
    for point in [
        CurvePoint::new(0.9, 0.7),
        CurvePoint::new(0.6, 0.9),
        model.keys[index].point,
    ] {
        preview_source = model.curve_source.clone();
        let action = inspector_curve_edit_action(
            Some(selection),
            &model,
            CurveEdit::Move { target: numeric_target(&model, index), point },
        )
        .expect("canonical action");
        let ParameterGestureEdit::ClipCurve(payload) =
            ParameterGestureEdit::from_action(&action).expect("canonical curve action")
        else {
            panic!("Clip curve expected")
        };
        crate::app::preview_numeric_curve_edit(
            &preview_source,
            model.time_bounds,
            model.channel_index,
            &payload.edit,
        )
        .expect("absolute author candidate admission");
        preview_numeric_curve_points(
            &model,
            &mut preview_source,
            CurveEdit::Move { target: numeric_target(&model, index), point },
        )
        .expect("canonical curve preview");

        state
            .dispatch_action(
                ParameterGestureAction::Update {
                    gesture_id,
                    edit: ParameterGestureEdit::from_action(&action).unwrap(),
                }
                .action(),
            )
            .unwrap();
    }
    let restored = state
        .active_sequence()
        .unwrap()
        .find_clip(clip_id)
        .unwrap()
        .transform
        .to_property_bag()
        .property(Transform2D::OPACITY_PATH)
        .unwrap()
        .keyframe_by_id(key_id)
        .unwrap();
    assert_eq!(
        restored.time, key.time,
        "returning to the grab point must restore the exact one-third-second author time"
    );
    assert_eq!(
        restored.value, key.value,
        "returning to the grab point must restore the original value"
    );
    assert_eq!(
        restored.interp_in, key.interp_in,
        "restore incoming world control"
    );
    assert_eq!(
        restored.interp_out, key.interp_out,
        "restore outgoing world control after span shortening"
    );
    assert_eq!(
        preview_source, model.curve_source,
        "preview must restore complete original geometry"
    );
    state
        .dispatch_action(ParameterGestureAction::Finish { gesture_id }.action())
        .unwrap();
    assert!(state.active_sequence().unwrap().author_state_eq_ignoring_revision(&original));
    assert!(
        !state.undo_timeline().unwrap(),
        "a gesture returning to its origin must leave no Undo entry"
    );
}

#[test]
fn inspector_curve_edit_action_uses_stable_typed_payload_for_selected_clip() {
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: true,
        clip_id: ClipId::new(),
    };
    let keyframe_id = KeyframeId::new();
    let property = AnimationParameterAddress {
        animation_track_id: mondrian_core::types::AnimationTrackId::new(),
        parameter_id: mondrian_core::ParameterId::new_static("mondrian.transform.opacity"),
    };
    let mut source_clip =
        Clip::new(AssetId::new(), TimelineTime::ZERO, TimelineTime::ONE).expect("source clip");
    let mut key = Keyframe::linear(
        TimelineTime::new(1, 2).expect("middle time"),
        PropertyValue::Float(0.5),
    );
    key.id = keyframe_id;
    source_clip
        .apply_property_mutation(PropertyMutation::SetKeyframe {
            path: Transform2D::OPACITY_PATH.to_owned(),
            keyframe: key,
        })
        .expect("canonical source key");
    let model = InspectorCurveModel {
        channel_index: 0,
        selected_keyframe_ids: Vec::new(),
        author_time: TimelineTime::ZERO,
        frame_time_step: TimelineTime::new(1, 30).expect("fixture grid"),
        curve_source: std::sync::Arc::new(
            source_clip
                .intrinsic_parameter_bag()
                .property(Transform2D::OPACITY_PATH)
                .expect("fixture property")
                .clone(),
        ),
        visible_range: mondrian_core::TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::ONE)
            .expect("fixture owner interval"),
        time_bounds: Some(
            mondrian_core::TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::ONE)
                .expect("fixture owner interval"),
        ),
        value_axis: mondrian_ui_widgets::CurveValueAxis::new(
            mondrian_core::automation::ParameterNumericRange::new(0.0, 1.0).expect("soft"),
            mondrian_core::automation::ParameterNumericRange::new(0.0, 1.0).expect("hard"),
            None,
        )
        .expect("axis"),
        property: property.clone(),
        keys: vec![
            InspectorCurveKeyModel {
                keyframe_id: None,
                interpolation: None,
                point: CurvePoint::new(0.0, 0.25),
            },
            InspectorCurveKeyModel {
                keyframe_id: Some(keyframe_id),
                interpolation: Some(mondrian_core::automation::InterpolationType::Linear),
                point: CurvePoint::new(0.5, 0.5),
            },
            InspectorCurveKeyModel {
                keyframe_id: None,
                interpolation: None,
                point: CurvePoint::new(1.0, 0.75),
            },
        ],
        display_points: Vec::new(),
    };
    let action = inspector_curve_edit_action(
        Some(selection),
        &model,
        CurveEdit::Move {
            target: numeric_target(&model, 1),
            point: CurvePoint::new(0.6, 0.7),
        },
    );

    match action {
        Some(Action::Custom { namespace, name, payload }) => {
            assert_eq!(namespace, CLIP_NAMESPACE);
            assert_eq!(name, CLIP_EDIT_NUMERIC_CURVE);
            let payload: ClipEditNumericCurvePayload =
                serde_json::from_value(payload).expect("curve payload");
            assert_eq!(payload.clip_id, selection.clip_id);
            assert_eq!(payload.parameter, property);
            assert_eq!(
                payload.edit,
                ClipCurveEditPayload::Move {
                    keyframe_id,
                    time: Some(TimelineTime::new(3, 5).unwrap()),
                    value: Some(mondrian_core::automation::AnimationChannelValue::Number(
                        f64::from(0.7_f32)
                    )),
                }
            );
        }
        other => panic!("expected inspector curve action, got {other:?}"),
    }

    let boundary_keyframe_id = KeyframeId::new();
    let boundary_model = InspectorCurveModel {
        channel_index: 0,
        selected_keyframe_ids: Vec::new(),
        author_time: TimelineTime::ZERO,
        frame_time_step: TimelineTime::new(1, 30).expect("fixture grid"),
        curve_source: std::sync::Arc::new(
            Transform2D::identity()
                .to_property_bag()
                .property(Transform2D::OPACITY_PATH)
                .expect("fixture property")
                .clone(),
        ),
        visible_range: mondrian_core::TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::ONE)
            .expect("fixture owner interval"),
        time_bounds: Some(
            mondrian_core::TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::ONE)
                .expect("fixture owner interval"),
        ),
        value_axis: mondrian_ui_widgets::CurveValueAxis::new(
            mondrian_core::automation::ParameterNumericRange::new(0.0, 1.0).expect("soft"),
            mondrian_core::automation::ParameterNumericRange::new(0.0, 1.0).expect("hard"),
            None,
        )
        .expect("axis"),
        property: property.clone(),
        keys: vec![
            InspectorCurveKeyModel {
                keyframe_id: Some(boundary_keyframe_id),
                interpolation: Some(mondrian_core::automation::InterpolationType::Linear),
                point: CurvePoint::new(0.0, 0.25),
            },
            InspectorCurveKeyModel {
                keyframe_id: None,
                interpolation: None,
                point: CurvePoint::new(1.0, 0.75),
            },
        ],
        display_points: Vec::new(),
    };
    let boundary_delete = inspector_curve_edit_action(
        Some(selection),
        &boundary_model,
        CurveEdit::Delete { target: numeric_target(&boundary_model, 0) },
    );
    let Some(Action::Custom { payload, .. }) = boundary_delete else {
        panic!("expected boundary keyframe removal action");
    };
    let payload: ClipEditNumericCurvePayload =
        serde_json::from_value(payload).expect("boundary curve payload");
    assert_eq!(
        payload.edit,
        ClipCurveEditPayload::Remove { keyframe_id: boundary_keyframe_id }
    );
}

#[test]
fn visual_curve_single_axis_drag_preserves_exact_untouched_author_coordinate() {
    for horizontal in [true, false] {
        let mut state = AppState::new();
        let mut sequence = Sequence::new("Exact curve axes");
        let mut clip =
            Clip::new(AssetId::new(), TimelineTime::ZERO, TimelineTime::ONE).expect("clip");
        let clip_id = clip.id;
        let track_id = sequence.video_tracks[0].id;
        let time = TimelineTime::new(1, 3).expect("exact third");
        let value = PropertyValue::Float(0.123_456_79);
        let keyframe = Keyframe::linear(time, value.clone());
        let keyframe_id = keyframe.id;
        clip.apply_property_mutation(PropertyMutation::SetKeyframe {
            path: Transform2D::OPACITY_PATH.to_owned(),
            keyframe,
        })
        .expect("exact key");
        sequence.video_tracks[0].add_clip(clip).expect("add clip");
        state.test_set_sequence(Some(sequence));
        state.select_clip_by_id(clip_id).expect("select");
        let model = AppUiPanelModels::from_app_state(&state)
            .inspector
            .layer_curve
            .expect("projected curve");
        let index = model
            .keys
            .iter()
            .position(|key| key.keyframe_id == Some(keyframe_id))
            .expect("stable projected key");
        let origin = model.keys[index].point;
        let point = if horizontal {
            CurvePoint { x: origin.x + 0.1, y: origin.y }
        } else {
            CurvePoint { x: origin.x, y: origin.y + 0.1 }
        };
        let before = state.active_sequence().expect("before").clone();
        state
            .dispatch_action(
                inspector_curve_edit_action(
                    Some(SelectedClipRef { track_id, clip_id, is_video_track: true }),
                    &model,
                    CurveEdit::Move { target: numeric_target(&model, index), point },
                )
                .expect("real curve action"),
            )
            .expect("author edit");
        let after = state.active_sequence().expect("after").clone();
        let bag = after.find_clip(clip_id).expect("clip").intrinsic_parameter_bag();
        let (_, property) = bag.property_by_address(&model.property).expect("property");
        let key = property.keyframe_by_id(keyframe_id).expect("same stable key");
        if horizontal {
            assert_eq!(
                key.value, value,
                "horizontal drag must retain exact author value"
            );
            assert_ne!(key.time, time);
        } else {
            assert_eq!(
                key.time, time,
                "vertical drag must retain exact author time"
            );
            assert_ne!(key.value, value);
        }
        assert!(state.undo_timeline().expect("Undo"));
        assert!(state
            .active_sequence()
            .expect("Undo state")
            .author_state_eq_ignoring_revision(&before));
        assert!(state.redo_timeline().expect("Redo"));
        assert!(state
            .active_sequence()
            .expect("Redo state")
            .author_state_eq_ignoring_revision(&after));
    }
}

#[test]
fn effect_curve_axis_drag_preserves_double_value_and_exact_time() {
    effect_curve_axis_contract(
        "precision",
        ParameterNumericContract::closed(0.0, 1.0, None, ParameterInvalidValuePolicy::Reject)
            .expect("contract"),
        0.12345678901234568,
    );
}

#[test]
fn effect_curve_supports_full_finite_double_range() {
    effect_curve_axis_contract(
        "full_finite",
        ParameterNumericContract::closed(
            -f64::MAX,
            f64::MAX,
            None,
            ParameterInvalidValuePolicy::Reject,
        )
        .expect("contract"),
        0.12345678901234568,
    );
}

#[test]
fn effect_curve_fixed_value_range_retains_time_editing() {
    effect_curve_axis_contract(
        "fixed",
        ParameterNumericContract::closed(
            0.12345678901234568,
            0.12345678901234568,
            None,
            ParameterInvalidValuePolicy::Reject,
        )
        .expect("fixed contract"),
        0.12345678901234568,
    );
}

#[test]
fn effect_curve_author_values_beyond_soft_range_preserve_exact_axes_and_history() {
    let numeric = ParameterNumericContract::new(
        mondrian_core::automation::ParameterNumericRange::new(-2.0, 2.0).expect("hard"),
        mondrian_core::automation::ParameterNumericRange::new(0.0, 1.0).expect("soft"),
        None,
        ParameterInvalidValuePolicy::Reject,
    )
    .expect("contract");
    effect_curve_axis_contract("beyond_soft", numeric, 1.5000000000000002);
}

#[test]
fn effect_curve_value_nudges_preserve_full_integer_precision_and_history() {
    let numeric = ParameterNumericContract::closed(
        i64::MIN as f64,
        i64::MAX as f64,
        Some(1.0),
        ParameterInvalidValuePolicy::Reject,
    )
    .expect("integer domain");
    for (case, value, delta, expected) in [
        ("integer_max", i64::MAX, -1.0, i64::MAX - 1),
        ("integer_min", i64::MIN, 1.0, i64::MIN + 1),
        (
            "integer_precise",
            9_007_199_254_740_993,
            1.0,
            9_007_199_254_740_994,
        ),
    ] {
        effect_curve_author_contract(
            case,
            numeric,
            PropertyValue::Int(value),
            Some((delta, PropertyValue::Int(expected))),
            None,
        );
    }
}

#[test]
fn inspector_dense_curve_reordering_preserves_exact_steps_and_durable_history() {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    fn editor(widget: &dyn Widget) -> &CurveEditor {
        widget
            .as_any()
            .and_then(|any| any.downcast_ref::<CurveEditor>())
            .expect("curve")
    }
    fn find_curve(widget: &dyn Widget) -> Option<WidgetId> {
        if widget
            .as_any()
            .and_then(|any| any.downcast_ref::<CurveEditor>())
            .is_some_and(|curve| {
                curve.points().len() == 5 && curve.points().iter().all(|point| point.y == 0.5)
            })
        {
            return Some(widget.id());
        }
        (0..widget.child_count()).find_map(|i| widget.child(i).and_then(find_curve))
    }
    for (interpolation, collapsed) in [
        (InterpolationType::AutoBezier, false),
        (InterpolationType::ContinuousBezier, false),
        (InterpolationType::AutoBezier, true),
        (InterpolationType::ContinuousBezier, true),
    ] {
        let (duration, times) = if collapsed {
            let origin = TimelineTime::new(16_777_216, 1).expect("wide owner time");
            (
                TimelineTime::new(33_554_432, 1).expect("wide interval"),
                [
                    origin
                        .checked_sub(TimelineTime::new(1, 10).expect("previous offset"))
                        .expect("previous"),
                    origin,
                    origin
                        .checked_add(TimelineTime::new(1, 50).expect("next offset"))
                        .expect("next"),
                ],
            )
        } else {
            (
                TimelineTime::new(600, 1).expect("duration"),
                [
                    TimelineTime::new(2997, 10).expect("previous"),
                    TimelineTime::new(300, 1).expect("middle"),
                    TimelineTime::new(3003, 10).expect("next"),
                ],
            )
        };
        let mut clip = Clip::new_basic_title("Dense keys", "Arial", TimelineTime::ZERO, duration)
            .expect("title");
        let clip_id = clip.id;
        let mut ids = Vec::new();
        for time in times {
            let key = Keyframe::from_preset(time, PropertyValue::Float(0.5), interpolation);
            ids.push(key.id);
            clip.apply_property_mutation(PropertyMutation::SetKeyframe {
                path: Transform2D::OPACITY_PATH.into(),
                keyframe: key,
            })
            .expect("seed canonical key");
        }
        let mut sequence = Sequence::new("Dense temporal authoring");
        sequence.video_tracks[0].add_clip(clip).expect("place title");
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        state.select_clip_by_id(clip_id).expect("selection");
        let original = state.active_sequence().expect("origin").clone();
        let models = AppUiPanelModels::from_app_state(&state);
        let frame = models.inspector.layer_curve.as_ref().expect("model").frame_time_step;
        let mut panel = inspector_panel(&models.inspector, &chinese_localizer());
        let id = find_curve(&panel).expect("actual dense Inspector");
        let mut tree = WidgetTreeView::new(&mut panel);
        let curve = tree.get_mut(id).expect("curve");
        curve.layout(Rect::new(0.0, 0.0, 220.0, 104.0));
        let plot = curve
            .as_any()
            .and_then(|any| any.downcast_ref::<mondrian_ui_widgets::CurveEditor>())
            .expect("curve")
            .plot_bounds();
        let screen = |x: f32, y: f32| {
            Point::new(
                plot.x + plot.width * (x - 10.0) / 200.0,
                plot.y + plot.height * (y - 10.0) / 84.0,
            )
        };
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
        let center = screen(110.0, 52.0);
        if collapsed {
            assert!(
                editor(curve).points()[1..4].iter().all(|point| point.x == 0.5),
                "the exact author times genuinely share one projected coordinate"
            );
            curve
                .as_any_mut()
                .and_then(|any| any.downcast_mut::<CurveEditor>())
                .expect("curve")
                .select(Some(2));
        } else {
            for _ in 0..3 {
                curve.event(
                    &UiEvent::MouseWheel {
                        position: center,
                        delta: -200.0,
                        modifiers: Modifiers::ctrl(),
                    },
                    &mut ctx,
                );
            }
            assert!(actions.borrow().is_empty(), "zoom never authors keys");
            curve.event(
                &UiEvent::MouseDown {
                    position: center,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            );
            assert_eq!(
                editor(curve).point_target(editor(curve).selected_index().expect("selected")),
                Some(CurvePointTarget::Keyframe(ids[1]))
            );
            let destination = Point::new(120.0, 52.0);
            curve.event(
                &UiEvent::MouseMove {
                    position: destination,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            );
            curve.event(
                &UiEvent::MouseUp {
                    position: destination,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            );
            for action in actions.borrow_mut().drain(..) {
                state.dispatch_action(action).expect("dense pointer gesture");
            }
            let dragged = state.active_sequence().expect("dragged").clone();
            assert!(!dragged.author_state_eq_ignoring_revision(&original));
        }
        let key_time = |state: &AppState| {
            state
                .active_sequence()
                .expect("sequence")
                .find_clip(clip_id)
                .expect("clip")
                .intrinsic_parameter_bag()
                .property(Transform2D::OPACITY_PATH)
                .expect("opacity")
                .keyframe_by_id(ids[1])
                .expect("stable middle")
                .time
        };
        let mut snapshots = vec![original.clone()];
        if !collapsed {
            snapshots.push(state.active_sequence().expect("dragged").clone());
        }
        while key_time(&state) <= times[2] {
            assert!(snapshots.len() < 32, "bounded frame crossing");
            let previous = key_time(&state);
            curve.event(
                &UiEvent::KeyDown { key: KeyCode::Right, modifiers: Modifiers::shift() },
                &mut ctx,
            );
            for action in actions.borrow_mut().drain(..) {
                state.dispatch_action(action).expect("exact frame intent");
            }
            assert_eq!(
                key_time(&state),
                previous
                    .checked_add(
                        frame
                            .checked_scale(TimeScale::new(5, 1).expect("steps"))
                            .expect("exact delta")
                    )
                    .expect("exact owner time")
            );
            snapshots.push(state.active_sequence().expect("step").clone());
        }
        assert!(
            editor(curve).points().windows(2).all(|pair| pair[0].x <= pair[1].x),
            "canonical time crossing must reorder local points"
        );
        let selected = editor(curve).selected_index().expect("same selected key");
        assert_eq!(
            editor(curve).point_target(selected),
            Some(CurvePointTarget::Keyframe(ids[1]))
        );
        let displayed_ids = (0..editor(curve).points().len())
            .filter_map(|index| match editor(curve).point_target(index) {
                Some(CurvePointTarget::Keyframe(id)) => Some(id),
                _ => None,
            })
            .collect::<Vec<_>>();
        let bag = state
            .active_sequence()
            .expect("sequence")
            .find_clip(clip_id)
            .expect("clip")
            .intrinsic_parameter_bag();
        let canonical_ids = bag.property(Transform2D::OPACITY_PATH).expect("opacity").channels()[0]
            .keyframes()
            .iter()
            .map(|key| key.id)
            .collect::<Vec<_>>();
        assert_eq!(
            displayed_ids, canonical_ids,
            "exact canonical order survives collapsed screen coordinates"
        );
        let final_state = snapshots.last().expect("final").clone();
        for expected in snapshots[..snapshots.len() - 1].iter().rev() {
            assert!(state.undo_timeline().expect("one edit Undo"));
            assert!(state
                .active_sequence()
                .expect("Undo state")
                .author_state_eq_ignoring_revision(expected));
        }
        assert!(!state.can_undo_action());
        let directory = tempfile::tempdir().expect("archives");
        let undone_path = directory.path().join("密集撤销😀.mdp");
        state.save_project_file_as(undone_path.clone()).expect("save undone");
        assert!(state.can_redo_action());
        {
            let mut reopened = AppState::new();
            reopened.open_project_file(undone_path).expect("fresh undone reopen");
            assert!(reopened
                .active_sequence()
                .expect("saved origin")
                .author_state_eq_ignoring_revision(&original));
            assert!(!reopened.can_undo_action() && !reopened.can_redo_action());
        }
        for expected in &snapshots[1..] {
            assert!(state.redo_timeline().expect("one edit Redo"));
            assert!(state
                .active_sequence()
                .expect("Redo state")
                .author_state_eq_ignoring_revision(expected));
        }
        let redone_path = directory.path().join("密集编辑😀.mdp");
        state.save_project_file_as(redone_path.clone()).expect("save redone");
        let mut reopened = AppState::new();
        reopened.open_project_file(redone_path).expect("fresh redone reopen");
        assert!(reopened
            .active_sequence()
            .expect("saved edits")
            .author_state_eq_ignoring_revision(&final_state));
        assert!(!reopened.can_undo_action() && !reopened.can_redo_action());
    }
}

#[test]
fn inspector_crossed_curve_escape_restores_author_and_projected_identity_order() {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    fn editor(widget: &dyn Widget) -> &CurveEditor {
        widget
            .as_any()
            .and_then(|any| any.downcast_ref::<CurveEditor>())
            .expect("curve")
    }
    fn find_curve(widget: &dyn Widget) -> Option<WidgetId> {
        if widget
            .as_any()
            .and_then(|any| any.downcast_ref::<CurveEditor>())
            .is_some_and(|curve| curve.points().len() == 5 && curve.points()[2].y == 0.5)
        {
            return Some(widget.id());
        }
        (0..widget.child_count()).find_map(|i| widget.child(i).and_then(find_curve))
    }
    for (interpolation, collapsed, collision) in [
        (InterpolationType::AutoBezier, false, false),
        (InterpolationType::ContinuousBezier, false, false),
        (InterpolationType::AutoBezier, true, false),
        (InterpolationType::ContinuousBezier, true, false),
        (InterpolationType::AutoBezier, false, true),
        (InterpolationType::ContinuousBezier, false, true),
    ] {
        let (duration, times) = if collision {
            (
                TimelineTime::ONE,
                [
                    TimelineTime::new(1, 4).expect("previous"),
                    TimelineTime::new(1, 2).expect("middle"),
                    TimelineTime::new(3, 4).expect("next"),
                ],
            )
        } else if collapsed {
            let origin = TimelineTime::new(16_777_216, 1).expect("wide owner time");
            (
                TimelineTime::new(33_554_432, 1).expect("wide interval"),
                [
                    origin
                        .checked_sub(TimelineTime::new(1, 10).expect("previous offset"))
                        .expect("previous"),
                    origin,
                    origin
                        .checked_add(TimelineTime::new(1, 50).expect("next offset"))
                        .expect("next"),
                ],
            )
        } else {
            (
                TimelineTime::new(600, 1).expect("duration"),
                [
                    TimelineTime::new(2997, 10).expect("previous"),
                    TimelineTime::new(300, 1).expect("middle"),
                    TimelineTime::new(3003, 10).expect("next"),
                ],
            )
        };
        let mut clip = Clip::new_basic_title("Dense keys", "Arial", TimelineTime::ZERO, duration)
            .expect("title");
        let clip_id = clip.id;
        let mut ids = Vec::new();
        for (key_index, time) in times.into_iter().enumerate() {
            let key = Keyframe::from_preset(
                time,
                PropertyValue::Float((key_index + 1) as f32 * 0.25),
                interpolation,
            );
            ids.push(key.id);
            clip.apply_property_mutation(PropertyMutation::SetKeyframe {
                path: Transform2D::OPACITY_PATH.into(),
                keyframe: key,
            })
            .expect("seed canonical key");
        }
        let mut sequence = Sequence::new("Dense temporal authoring");
        sequence.video_tracks[0].add_clip(clip).expect("place title");
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        state.select_clip_by_id(clip_id).expect("selection");
        let original = state.active_sequence().expect("origin").clone();
        let mut redo_key = state
            .active_sequence()
            .expect("origin")
            .find_clip(clip_id)
            .expect("clip")
            .intrinsic_parameter_bag()
            .property(Transform2D::OPACITY_PATH)
            .expect("opacity")
            .keyframe_by_id(ids[1])
            .expect("middle key");
        redo_key.value = PropertyValue::Float(0.625);
        state
            .mutate_clip_property(
                state.selected_clips()[0],
                PropertyMutation::SetKeyframe {
                    path: Transform2D::OPACITY_PATH.into(),
                    keyframe: redo_key,
                },
                "Seed previous Redo",
            )
            .expect("seed reversible author edit");
        let redo_state = state.active_sequence().expect("seeded Redo").clone();
        assert!(state.undo_timeline().expect("retain previous Redo"));
        assert!(state
            .active_sequence()
            .expect("origin")
            .author_state_eq_ignoring_revision(&original));
        assert!(state.can_redo_action());
        let models = AppUiPanelModels::from_app_state(&state);
        let mut panel = inspector_panel(&models.inspector, &chinese_localizer());
        let id = find_curve(&panel).expect("actual dense Inspector");
        let mut tree = WidgetTreeView::new(&mut panel);
        let curve = tree.get_mut(id).expect("curve");
        curve.layout(Rect::new(0.0, 0.0, 220.0, 104.0));
        let plot = curve
            .as_any()
            .and_then(|any| any.downcast_ref::<mondrian_ui_widgets::CurveEditor>())
            .expect("curve")
            .plot_bounds();
        let screen = |x: f32, y: f32| {
            Point::new(
                plot.x + plot.width * (x - 10.0) / 200.0,
                plot.y + plot.height * (y - 10.0) / 84.0,
            )
        };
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
        let center = screen(110.0, 52.0);
        let destination = screen(if collision { 185.0 } else { 130.0 }, 52.0);
        let origin_points = editor(curve).points().to_vec();
        let targets = |curve: &dyn Widget| {
            (0..editor(curve).points().len())
                .map(|index| editor(curve).point_target(index))
                .collect::<Vec<_>>()
        };
        let origin_targets = targets(curve);
        if collapsed {
            assert!(editor(curve).points()[1..4].iter().all(|point| point.x == 0.5));
        }
        curve.event(
            &UiEvent::MouseDown {
                position: center,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );
        assert_eq!(
            editor(curve).point_target(editor(curve).selected_index().expect("selected")),
            Some(CurvePointTarget::Keyframe(ids[1]))
        );
        curve.event(
            &UiEvent::MouseMove {
                position: destination,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );
        for action in actions.borrow_mut().drain(..) {
            state.dispatch_action(action).expect("crossed pointer candidate");
        }
        assert!(!state
            .active_sequence()
            .expect("draft")
            .author_state_eq_ignoring_revision(&original));
        let selected = editor(curve).selected_index().expect("captured key");
        assert_eq!(
            editor(curve).point_target(selected),
            Some(CurvePointTarget::Keyframe(ids[1]))
        );
        assert_eq!(selected, 3, "middle key has crossed the right neighbor");
        assert!(curve.has_active_pointer_interaction());
        if collision {
            let admitted = state.active_sequence().expect("admitted").clone();
            let admitted_points = editor(curve).points().to_vec();
            let admitted_targets = targets(curve);
            curve.event(
                &UiEvent::MouseMove {
                    position: screen(160.0, 52.0),
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            );
            assert!(
                actions.borrow().is_empty(),
                "exact neighbor collision cannot dispatch author mutation"
            );
            assert!(state
                .active_sequence()
                .expect("rejected")
                .author_state_eq_ignoring_revision(&admitted));
            assert_eq!(editor(curve).points(), admitted_points);
            assert_eq!(targets(curve), admitted_targets);
            assert!(
                curve.has_active_pointer_interaction(),
                "refusal permits recovery"
            );
            curve.event(
                &UiEvent::MouseMove {
                    position: screen(170.0, 52.0),
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            );
            for action in actions.borrow_mut().drain(..) {
                state.dispatch_action(action).expect("recover from collision");
            }
            assert!(!state
                .active_sequence()
                .expect("recovered")
                .author_state_eq_ignoring_revision(&admitted));
            assert_eq!(
                editor(curve)
                    .point_target(editor(curve).selected_index().expect("stable selection")),
                Some(CurvePointTarget::Keyframe(ids[1]))
            );
            assert!(curve.has_active_pointer_interaction());
        }
        curve.event(
            &UiEvent::KeyDown { key: KeyCode::Escape, modifiers: Modifiers::none() },
            &mut ctx,
        );
        for action in actions.borrow_mut().drain(..) {
            state.dispatch_action(action).expect("cancel crossed author gesture");
        }
        assert!(state
            .active_sequence()
            .expect("cancelled")
            .author_state_eq_ignoring_revision(&original));
        assert!(!state.can_undo_action());
        assert!(!curve.has_active_pointer_interaction());
        assert_eq!(
            targets(curve),
            origin_targets,
            "cancel restores exact origin identity order"
        );
        assert_eq!(
            editor(curve).points(),
            origin_points,
            "cancel restores projected origin"
        );
        assert_eq!(editor(curve).selected_index(), Some(2));
        assert!(state.can_redo_action(), "cancel preserves previous Redo");
        // A finished excursion returning to the exact origin is also a no-op.
        curve.event(
            &UiEvent::MouseDown {
                position: center,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );
        for position in [destination, center] {
            curve.event(
                &UiEvent::MouseMove { position, modifiers: Modifiers::none() },
                &mut ctx,
            );
            for action in actions.borrow_mut().drain(..) {
                state.dispatch_action(action).expect("return to exact origin");
            }
        }
        curve.event(
            &UiEvent::MouseUp {
                position: center,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );
        for action in actions.borrow_mut().drain(..) {
            state.dispatch_action(action).expect("finish origin no-op");
        }
        assert!(state
            .active_sequence()
            .expect("origin")
            .author_state_eq_ignoring_revision(&original));
        assert_eq!(targets(curve), origin_targets);
        assert_eq!(editor(curve).points(), origin_points);
        assert!(!state.can_undo_action());
        assert!(state.can_redo_action());
        assert!(state.redo_timeline().expect("previous Redo still executes"));
        assert!(state
            .active_sequence()
            .expect("Redone")
            .author_state_eq_ignoring_revision(&redo_state));
    }
}

#[test]
fn inspector_boundary_key_preview_matches_canonical_owner_model() {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    fn editor(widget: &dyn Widget) -> &CurveEditor {
        widget
            .as_any()
            .and_then(|any| any.downcast_ref::<CurveEditor>())
            .expect("curve")
    }
    fn find_curve(widget: &dyn Widget) -> Option<WidgetId> {
        if widget
            .as_any()
            .and_then(|any| any.downcast_ref::<CurveEditor>())
            .is_some_and(|curve| curve.points().len() == 5 && curve.points()[2].y == 0.5)
        {
            return Some(widget.id());
        }
        (0..widget.child_count()).find_map(|i| widget.child(i).and_then(find_curve))
    }
    for (interpolation, at_end) in [
        (InterpolationType::AutoBezier, false),
        (InterpolationType::ContinuousBezier, false),
        (InterpolationType::AutoBezier, true),
        (InterpolationType::ContinuousBezier, true),
    ] {
        let duration = TimelineTime::ONE;
        let times = [
            TimelineTime::new(1, 4).expect("previous"),
            TimelineTime::new(1, 2).expect("middle"),
            TimelineTime::new(3, 4).expect("next"),
        ];
        let mut clip = Clip::new_basic_title("Dense keys", "Arial", TimelineTime::ZERO, duration)
            .expect("title");
        let clip_id = clip.id;
        let mut ids = Vec::new();
        for (key_index, time) in times.into_iter().enumerate() {
            let key = Keyframe::from_preset(
                time,
                PropertyValue::Float((key_index + 1) as f32 * 0.25),
                interpolation,
            );
            ids.push(key.id);
            clip.apply_property_mutation(PropertyMutation::SetKeyframe {
                path: Transform2D::OPACITY_PATH.into(),
                keyframe: key,
            })
            .expect("seed canonical key");
        }
        let mut sequence = Sequence::new("Dense temporal authoring");
        sequence.video_tracks[0].add_clip(clip).expect("place title");
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        state.select_clip_by_id(clip_id).expect("selection");
        let original = state.active_sequence().expect("origin").clone();
        let models = AppUiPanelModels::from_app_state(&state);
        let mut panel = inspector_panel(&models.inspector, &chinese_localizer());
        let id = find_curve(&panel).expect("actual Inspector curve");
        let mut tree = WidgetTreeView::new(&mut panel);
        let curve = tree.get_mut(id).expect("curve");
        curve.layout(Rect::new(0.0, 0.0, 220.0, 104.0));
        let plot = curve
            .as_any()
            .and_then(|any| any.downcast_ref::<mondrian_ui_widgets::CurveEditor>())
            .expect("curve")
            .plot_bounds();
        let screen = |x: f32, y: f32| {
            Point::new(
                plot.x + plot.width * (x - 10.0) / 200.0,
                plot.y + plot.height * (y - 10.0) / 84.0,
            )
        };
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
        let center = screen(110.0, 52.0);
        curve.event(
            &UiEvent::MouseDown {
                position: center,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );
        curve.event(
            &UiEvent::MouseMove {
                position: screen(if at_end { 210.0 } else { 10.0 }, 52.0),
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );
        for action in actions.borrow_mut().drain(..) {
            state.dispatch_action(action).expect("move real key to owner boundary");
        }
        let current = AppUiPanelModels::from_app_state(&state);
        let model = current.inspector.layer_curve.as_ref().expect("canonical moved curve");
        let moved = model.curve_source.keyframe_by_id(ids[1]).expect("same middle key");
        assert_eq!(
            moved.time,
            if at_end {
                TimelineTime::ONE
            } else {
                TimelineTime::ZERO
            }
        );
        assert_eq!(
            editor(curve).points(),
            model.keys.iter().map(|key| key.point).collect::<Vec<_>>(),
            "live point projection must equal canonical owner, including virtual boundaries"
        );
        let displayed_ids = (0..editor(curve).points().len())
            .filter_map(|i| match editor(curve).point_target(i) {
                Some(CurvePointTarget::Keyframe(id)) => Some(id),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            displayed_ids,
            model.keys.iter().filter_map(|key| key.keyframe_id).collect::<Vec<_>>()
        );
        assert!(curve.has_active_pointer_interaction());
        curve.event(
            &UiEvent::MouseMove { position: center, modifiers: Modifiers::none() },
            &mut ctx,
        );
        for action in actions.borrow_mut().drain(..) {
            state.dispatch_action(action).expect("move away from boundary");
        }
        assert!(state
            .active_sequence()
            .expect("origin draft")
            .author_state_eq_ignoring_revision(&original));
        assert_eq!(
            editor(curve).points(),
            models
                .inspector
                .layer_curve
                .as_ref()
                .expect("origin")
                .keys
                .iter()
                .map(|key| key.point)
                .collect::<Vec<_>>()
        );
        curve.event(
            &UiEvent::MouseMove {
                position: screen(if at_end { 210.0 } else { 10.0 }, 52.0),
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );
        for action in actions.borrow_mut().drain(..) {
            state.dispatch_action(action).expect("boundary retry");
        }
        curve.event(
            &UiEvent::KeyDown { key: KeyCode::Escape, modifiers: Modifiers::none() },
            &mut ctx,
        );
        for action in actions.borrow_mut().drain(..) {
            state.dispatch_action(action).expect("cancel boundary edit");
        }
        assert!(state
            .active_sequence()
            .expect("cancelled")
            .author_state_eq_ignoring_revision(&original));
        assert_eq!(
            editor(curve).points(),
            models
                .inspector
                .layer_curve
                .as_ref()
                .expect("origin")
                .keys
                .iter()
                .map(|key| key.point)
                .collect::<Vec<_>>()
        );
        assert!(!state.can_undo_action());
    }
}

#[test]
fn effect_curve_rejected_native_float_preview_preserves_geometry_and_author_history() {
    use mondrian_core::automation::{ParameterUnit, PropertyDescriptor, PropertyMutation};
    use mondrian_effects::{
        instantiate_effect_node, register_effect_definition, EffectColorDomainContract,
        EffectDeterminism, EffectExecutionContract, EffectExecutionModes,
        EffectExtensionDefinitionBuilder, EffectGraphTopology, EffectRenderOp,
        EffectResourceLifetime, EffectRoiPropagation, EffectStateModel, EffectTemporalInputExtent,
    };
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let kind = EffectType::External("plugin.test.rejected_float_preview".into());
    let path = "plugin.test.rejected_float_preview.value";
    let parameter_id = kind.parameter_id("value").expect("parameter");
    let numeric = ParameterNumericContract::closed(
        -f64::MAX,
        f64::MAX,
        None,
        ParameterInvalidValuePolicy::Reject,
    )
    .expect("declared bounds");
    register_effect_definition(
        EffectExtensionDefinitionBuilder::new(
            kind.key(),
            "Float preview",
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Deterministic,
            state_model: EffectStateModel::Stateless,
            temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
            roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
            resource_lifetime: EffectResourceLifetime::Frame,
            topology: EffectGraphTopology::LinearChain,
        })
        .with_branching_graph(|_, _, graph| {
            graph.apply(EffectRenderOp::Sharpen { amount: 0.0 });
        })
        .property(
            PropertyDescriptor::new(path, "Float", PropertyValue::Float(0.5))
                .with_parameter_id(parameter_id.clone())
                .with_animatable(true)
                .with_numeric_contract(ParameterUnit::Unitless, numeric),
        )
        .build(),
    )
    .expect("definition");
    let mut effect = instantiate_effect_node(kind).expect("effect");
    let effect_id = effect.id;
    let key = Keyframe::linear(
        TimelineTime::new(1, 2).expect("time"),
        PropertyValue::Float(0.5),
    );
    let key_id = key.id;
    effect
        .properties
        .apply_mutation(PropertyMutation::SetKeyframe { path: path.into(), keyframe: key })
        .expect("seed");
    let mut clip = Clip::new_basic_title("Preview", "Arial", TimelineTime::ZERO, TimelineTime::ONE)
        .expect("title");
    let clip_id = clip.id;
    clip.add_effect_node(effect);
    let mut sequence = Sequence::new("Rejected Float preview");
    sequence.video_tracks[0].add_clip(clip).expect("placement");
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    state.select_clip_by_id(clip_id).expect("selection");
    let original = state.active_sequence().expect("origin").clone();
    let models = AppUiPanelModels::from_app_state(&state);
    fn find_curve(widget: &dyn Widget) -> Option<WidgetId> {
        if widget
            .as_any()
            .and_then(|value| value.downcast_ref::<CurveEditor>())
            .is_some_and(|curve| {
                curve.points().len() == 3 && curve.points().iter().all(|point| point.y == 0.5)
            })
        {
            return Some(widget.id());
        }
        (0..widget.child_count()).find_map(|index| widget.child(index).and_then(find_curve))
    }
    fn points(widget: &dyn Widget) -> Vec<CurvePoint> {
        widget
            .as_any()
            .and_then(|value| value.downcast_ref::<CurveEditor>())
            .expect("curve")
            .points()
            .to_vec()
    }
    let mut panel = inspector_panel(&models.inspector, &chinese_localizer());
    let id = find_curve(&panel).expect("actual Float Inspector curve");
    let mut tree = WidgetTreeView::new(&mut panel);
    let curve = tree.get_mut(id).expect("curve");
    curve.layout(Rect::new(0.0, 0.0, 220.0, 104.0));
    let plot = curve
        .as_any()
        .and_then(|any| any.downcast_ref::<mondrian_ui_widgets::CurveEditor>())
        .expect("curve")
        .plot_bounds();
    let screen = |x: f32, y: f32| {
        Point::new(
            plot.x + plot.width * (x - 10.0) / 200.0,
            plot.y + plot.height * (y - 10.0) / 84.0,
        )
    };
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
    let start = screen(110.0, 52.0);
    curve.event(
        &UiEvent::MouseDown {
            position: start,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        &mut ctx,
    );
    curve.event(
        &UiEvent::MouseMove {
            position: screen(120.0, 52.0),
            modifiers: Modifiers::none(),
        },
        &mut ctx,
    );
    for action in actions.borrow_mut().drain(..) {
        state.dispatch_action(action).expect("admitted author update");
    }
    let admitted_points = points(curve);
    let admitted = state.active_sequence().expect("admitted").clone();
    assert!(!admitted.author_state_eq_ignoring_revision(&original));
    curve.event(
        &UiEvent::MouseMove {
            position: screen(120.0, 42.0),
            modifiers: Modifiers::none(),
        },
        &mut ctx,
    );
    assert!(
        actions.borrow().is_empty(),
        "finite editor value outside Float primitive range is rejected before author dispatch"
    );
    assert_eq!(
        points(curve),
        admitted_points,
        "real canonical rejection cannot leave ghost geometry"
    );
    assert!(curve.has_active_pointer_interaction());
    assert!(state
        .active_sequence()
        .expect("after rejection")
        .author_state_eq_ignoring_revision(&admitted));
    curve.event(
        &UiEvent::MouseUp {
            position: screen(120.0, 42.0),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        &mut ctx,
    );
    for action in actions.borrow_mut().drain(..) {
        state.dispatch_action(action).expect("finish valid draft");
    }
    assert!(state.undo_timeline().expect("single Undo"));
    assert!(state
        .active_sequence()
        .expect("Undo")
        .author_state_eq_ignoring_revision(&original));
    assert!(!state.can_undo_action());
    assert!(state.redo_timeline().expect("Redo"));
    assert!(state
        .active_sequence()
        .expect("Redo")
        .author_state_eq_ignoring_revision(&admitted));
    let property = &state
        .active_sequence()
        .expect("sequence")
        .find_clip(clip_id)
        .expect("clip")
        .effects
        .iter()
        .find(|effect| effect.id == effect_id)
        .expect("effect")
        .properties
        .iter()
        .find(|(_, property)| property.descriptor.schema.parameter_id == parameter_id)
        .expect("same stable parameter")
        .1;
    assert_eq!(
        property.keyframe_by_id(key_id).expect("stable key").value,
        PropertyValue::Float(0.5)
    );
}

#[test]
fn effect_curve_time_only_edits_preserve_raw_float_channel_precision() {
    let numeric =
        ParameterNumericContract::closed(0.1, 0.2, None, ParameterInvalidValuePolicy::Reject)
            .expect("float hard bounds");
    effect_curve_author_contract(
        "float_raw_endpoint",
        numeric,
        PropertyValue::Float(0.2_f32.next_down()),
        None,
        Some(0.2),
    );
}

fn effect_curve_axis_contract(case: &str, numeric: ParameterNumericContract, author_value: f64) {
    effect_curve_author_contract(
        case,
        numeric,
        PropertyValue::Double(author_value),
        None,
        None,
    );
}

fn effect_curve_author_contract(
    case: &str,
    numeric: ParameterNumericContract,
    value: PropertyValue,
    nudge: Option<(f64, PropertyValue)>,
    raw_author_value: Option<f64>,
) {
    use mondrian_core::automation::{ParameterUnit, PropertyDescriptor};
    use mondrian_effects::{
        instantiate_effect_node, register_effect_definition, EffectColorDomainContract,
        EffectDeterminism, EffectExecutionContract, EffectExecutionModes,
        EffectExtensionDefinitionBuilder, EffectGraphTopology, EffectRenderOp,
        EffectResourceLifetime, EffectRoiPropagation, EffectStateModel, EffectTemporalInputExtent,
    };
    let kind = EffectType::External(format!("plugin.test.curve_axis_{case}"));
    let parameter_id = kind.parameter_id("value").expect("parameter");
    let (min, max) = (numeric.hard_range.min, numeric.hard_range.max);
    let path = format!("plugin.test.curve_axis_{case}.value");
    let descriptor = PropertyDescriptor::new(&path, "Precise value", value.clone())
        .with_parameter_id(parameter_id.clone())
        .with_animatable(true)
        .with_numeric_contract(ParameterUnit::Normalized, numeric);
    register_effect_definition(
        EffectExtensionDefinitionBuilder::new(
            kind.key(),
            "Curve precision",
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Deterministic,
            state_model: EffectStateModel::Stateless,
            temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
            roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
            resource_lifetime: EffectResourceLifetime::Frame,
            topology: EffectGraphTopology::LinearChain,
        })
        .with_branching_graph(|_, _, graph| {
            graph.apply(EffectRenderOp::Sharpen { amount: 0.0 });
        })
        .property(descriptor)
        .build(),
    )
    .expect("canonical definition");
    let axes: &[bool] = if raw_author_value.is_some() {
        &[true]
    } else if nudge.is_some() {
        &[false]
    } else if min == max {
        &[true]
    } else {
        &[true, false]
    };
    for &horizontal in axes {
        let time = TimelineTime::new(1, 3).expect("exact third");
        let mut effect = instantiate_effect_node(kind.clone()).expect("effect");
        let effect_id = effect.id;
        let keyframe = Keyframe::from_preset(
            time,
            value.clone(),
            if matches!(value, PropertyValue::Int(_)) {
                InterpolationType::Hold
            } else {
                InterpolationType::Linear
            },
        );
        let keyframe_id = keyframe.id;
        effect
            .properties
            .apply_mutation(PropertyMutation::SetKeyframe { path: path.to_owned(), keyframe })
            .expect("key");
        if let Some(raw_value) = raw_author_value {
            effect
                .properties
                .apply_mutation(PropertyMutation::UpdateChannelKeyframeValue {
                    path: path.to_owned(),
                    time,
                    channel_index: 0,
                    value: raw_value,
                })
                .expect("exact float author endpoint");
        }
        let mut clip = if nudge.is_some() || raw_author_value.is_some() {
            Clip::new_basic_title("Precision", "Arial", TimelineTime::ZERO, TimelineTime::ONE)
                .expect("synthetic owner")
        } else {
            Clip::new(AssetId::new(), TimelineTime::ZERO, TimelineTime::ONE).expect("clip")
        };
        let clip_id = clip.id;
        clip.add_effect_node(effect);
        let mut sequence = Sequence::new("Exact effect axes");
        let track_id = sequence.video_tracks[0].id;
        sequence.video_tracks[0].add_clip(clip).expect("clip placement");
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        state.select_clip_by_id(clip_id).expect("select");
        let models = AppUiPanelModels::from_app_state(&state);
        if min == max {
            assert_fixed_curve_input_constraint(&models.inspector);
        }
        let model = &models
            .inspector
            .effects
            .iter()
            .find(|effect| effect.effect_id == effect_id)
            .expect("same Effect")
            .properties
            .iter()
            .find(|property| property.schema.parameter_id == parameter_id)
            .expect("effect property")
            .numeric_curve
            .as_ref()
            .expect("effect curve")
            .curve;
        let index = model
            .keys
            .iter()
            .position(|key| key.keyframe_id == Some(keyframe_id))
            .expect("stable key");
        let origin = model.keys[index].point;
        let point = if horizontal {
            CurvePoint { x: origin.x + 0.1, y: origin.y }
        } else {
            CurvePoint { x: origin.x, y: origin.y + 0.1 }
        };
        let before = state.active_sequence().expect("before").clone();
        state
            .dispatch_action(
                effect_curve_edit_action(
                    Some(SelectedClipRef { track_id, clip_id, is_video_track: true }),
                    effect_id,
                    model,
                    nudge.as_ref().map_or_else(
                        || CurveEdit::Move { target: numeric_target(model, index), point },
                        |(delta, _)| CurveEdit::NudgeValue { keyframe_id, delta: *delta, steps: 1 },
                    ),
                )
                .expect("effect curve action"),
            )
            .expect("canonical edit");
        let after = state.active_sequence().expect("after").clone();
        let property = after
            .find_clip(clip_id)
            .expect("clip")
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .expect("same Effect")
            .properties
            .property_by_address(&model.property)
            .expect("same parameter")
            .1;
        let key = property.keyframe_by_id(keyframe_id).expect("same key");
        if let Some((_, expected)) = &nudge {
            assert_eq!(&key.value, expected, "canonical integer increment");
            assert_eq!(key.time, time, "retain exact owner time");
            assert_eq!(
                key.interp_out,
                mondrian_core::automation::KeyframeInterpolation::Hold
            );
        } else if horizontal {
            assert_eq!(
                key.value, value,
                "horizontal effect drag retains every double bit"
            );
            assert_ne!(key.time, time);
        } else {
            assert_eq!(key.time, time, "vertical effect drag retains exact third");
            assert_ne!(key.value, value);
        }
        if let Some(raw_value) = raw_author_value {
            let raw_key = &property
                .channel(0)
                .expect("channel")
                .keyframes()
                .iter()
                .find(|key| key.id == keyframe_id)
                .expect("same author key")
                .value;
            assert_eq!(
                raw_key.projection().to_bits(),
                raw_value.to_bits(),
                "retain raw author bits"
            );
        }
        assert!(state.undo_timeline().expect("Undo"));
        assert!(state
            .active_sequence()
            .expect("Undo state")
            .author_state_eq_ignoring_revision(&before));
        if raw_author_value.is_some() {
            use crate::app::parameter_gesture::{
                ParameterCurveGestureTarget, ParameterGestureAction, ParameterGestureEdit,
            };
            for cancel in [false, true] {
                assert!(state.can_redo_action());
                let gesture_id = mondrian_core::AuthoringGestureId::new();
                state
                    .dispatch_action(
                        ParameterGestureAction::BeginCurve {
                            gesture_id,
                            target: ParameterCurveGestureTarget::Effect {
                                clip_id,
                                effect_id,
                                parameter: model.property.clone(),
                            },
                        }
                        .action(),
                    )
                    .expect("begin exact Float gesture");
                let candidates = if cancel {
                    vec![CurvePoint { x: origin.x + 0.1, y: 0.18 }]
                } else {
                    vec![
                        CurvePoint { x: origin.x + 0.1, y: 0.18 },
                        CurvePoint { x: origin.x + 0.2, y: 0.16 },
                        origin,
                    ]
                };
                for candidate in candidates {
                    let action = effect_curve_edit_action(
                        Some(SelectedClipRef { track_id, clip_id, is_video_track: true }),
                        effect_id,
                        model,
                        CurveEdit::Move {
                            target: numeric_target(model, index),
                            point: candidate,
                        },
                    )
                    .expect("absolute Float candidate");
                    let edit =
                        ParameterGestureEdit::from_action(&action).expect("curve gesture edit");
                    state
                        .dispatch_action(
                            ParameterGestureAction::Update { gesture_id, edit }.action(),
                        )
                        .expect("update exact Float gesture");
                }
                let end = if cancel {
                    ParameterGestureAction::Cancel { gesture_id }
                } else {
                    ParameterGestureAction::Finish { gesture_id }
                };
                state.dispatch_action(end.action()).expect("end exact Float gesture");
                assert!(state
                    .active_sequence()
                    .expect("restored sequence")
                    .author_state_eq_ignoring_revision(&before));
                assert!(
                    state.can_redo_action(),
                    "exact Float no-op retains previous Redo"
                );
            }
        }
        let archive_directory = (nudge.is_some() || raw_author_value.is_some())
            .then(|| tempfile::tempdir().expect("archive directory"));
        if let Some(directory) = &archive_directory {
            let path = directory.path().join("撤销😀.mdp");
            state.save_project_file_as(path.clone()).expect("save undone exact keys");
            assert!(state.can_redo_action(), "saving preserves live Redo");
            let mut reopened = AppState::new();
            reopened.open_project_file(path).expect("fresh undone reopen");
            assert!(reopened
                .active_sequence()
                .expect("reopened sequence")
                .author_state_eq_ignoring_revision(&before));
            assert!(!reopened.can_undo_action() && !reopened.can_redo_action());
        }
        assert!(state.redo_timeline().expect("Redo"));
        assert!(state
            .active_sequence()
            .expect("Redo state")
            .author_state_eq_ignoring_revision(&after));
        if let Some(directory) = &archive_directory {
            let path = directory.path().join("编辑😀.mdp");
            state.save_project_file_as(path.clone()).expect("save edited exact keys");
            let mut reopened = AppState::new();
            reopened.open_project_file(path).expect("fresh edited reopen");
            assert!(reopened
                .active_sequence()
                .expect("reopened sequence")
                .author_state_eq_ignoring_revision(&after));
            assert!(!reopened.can_undo_action() && !reopened.can_redo_action());
        }
    }
}

fn assert_fixed_curve_input_constraint(model: &InspectorPanelModel) {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    fn editor(widget: &dyn Widget) -> &CurveEditor {
        widget
            .as_any()
            .and_then(|value| value.downcast_ref::<CurveEditor>())
            .expect("curve control")
    }
    fn find_curve(widget: &dyn Widget) -> Option<WidgetId> {
        if widget
            .as_any()
            .and_then(|value| value.downcast_ref::<CurveEditor>())
            .is_some_and(|curve| {
                curve.points().len() == 3
                    && curve.points().iter().all(|point| point.y == curve.points()[0].y)
            })
        {
            return Some(widget.id());
        }
        (0..widget.child_count()).find_map(|index| widget.child(index).and_then(find_curve))
    }
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    for input in 0..3 {
        let mut panel = inspector_panel(model, &chinese_localizer());
        let id = find_curve(&panel).expect("actual fixed-value Effect curve");
        let mut tree = WidgetTreeView::new(&mut panel);
        let curve = tree.get_mut(id).expect("fixed curve route");
        curve.layout(Rect::new(0.0, 0.0, 220.0, 104.0));
        let plot = curve
            .as_any()
            .and_then(|any| any.downcast_ref::<mondrian_ui_widgets::CurveEditor>())
            .expect("curve")
            .plot_bounds();
        let screen = |x: f32, y: f32| {
            Point::new(
                plot.x + plot.width * (x - 10.0) / 200.0,
                plot.y + plot.height * (y - 10.0) / 84.0,
            )
        };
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
        let origin = editor(curve).points()[1];
        let grab = screen(10.0 + 200.0 * origin.x, 52.0);
        match input {
            0 => {
                curve.event(
                    &UiEvent::MouseDown {
                        position: grab,
                        button: MouseButton::Left,
                        modifiers: Modifiers::none(),
                    },
                    &mut ctx,
                );
                assert_eq!(editor(curve).selected_index(), Some(1));
                curve.event(
                    &UiEvent::MouseMove {
                        position: Point::new(grab.x, 27.0),
                        modifiers: Modifiers::none(),
                    },
                    &mut ctx,
                );
                assert_eq!(
                    editor(curve).points()[1],
                    origin,
                    "fixed-value pointer movement must not produce an impossible visible draft"
                );
            }
            1 => {
                curve.event(
                    &UiEvent::MouseDown {
                        position: grab,
                        button: MouseButton::Left,
                        modifiers: Modifiers::none(),
                    },
                    &mut ctx,
                );
                curve.event(
                    &UiEvent::MouseUp {
                        position: grab,
                        button: MouseButton::Left,
                        modifiers: Modifiers::none(),
                    },
                    &mut ctx,
                );
                actions.borrow_mut().clear();
                curve.event(
                    &UiEvent::KeyDown { key: KeyCode::Up, modifiers: Modifiers::none() },
                    &mut ctx,
                );
                assert_eq!(
                    editor(curve).points()[1],
                    origin,
                    "fixed-value keyboard movement must not alter the draft"
                );
                assert!(
                    actions.borrow().is_empty(),
                    "blocked value movement publishes no edit"
                );
            }
            _ => {
                curve.event(
                    &UiEvent::MouseDown {
                        position: screen(160.0, 27.0),
                        button: MouseButton::Left,
                        modifiers: Modifiers::ctrl(),
                    },
                    &mut ctx,
                );
                assert_eq!(
                    editor(curve).points().len(),
                    4,
                    "fixed value still supports key insertion"
                );
                assert!(
                    editor(curve).points().iter().all(|point| point.y == origin.y),
                    "insertion must respect the fixed value before release"
                );
            }
        }
    }
}

#[test]
fn audio_rack_numeric_widget_preserves_double_and_rejects_fractional_integer_input() {
    use mondrian_timeline::audio::{
        AudioProcessorInstance, BUILTIN_GAIN_DEFINITION_ID, BUILTIN_SAMPLE_DELAY_DEFINITION_ID,
    };
    let mut sequence = Sequence::new("Precise Rack");
    let track_id = sequence.audio_tracks[0].id;
    let clip = Clip::new(AssetId::new(), TimelineTime::ZERO, TimelineTime::ONE).expect("clip");
    let clip_id = clip.id;
    sequence
        .add_media_audio_clip(track_id, clip, AudioSourceComponentId::primary())
        .expect("audio clip");
    let scope_id = sequence.audio_tracks[0].clips[0].audio_components[0].processing.scope_id;
    let scope = sequence
        .audio_program
        .processing_scopes
        .iter_mut()
        .find(|scope| scope.id == scope_id)
        .expect("scope");
    for definition in [
        BUILTIN_GAIN_DEFINITION_ID,
        BUILTIN_SAMPLE_DELAY_DEFINITION_ID,
    ] {
        scope
            .processors
            .processors
            .push(AudioProcessorInstance::built_in(definition, 1));
    }
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    state.select_clip_by_id(clip_id).expect("select exact scalar owner");
    for (index, text, expected) in [
        (0, "-6.123456789123456", -6.123456789123456_f64),
        (1, "192000", 192000.0),
    ] {
        let model = InspectorPanelModel::from_app_state(&state, &chinese_localizer());
        let rack = &model.audio_processor_racks[0];
        let processor = &rack.processors[index];
        let parameter = &processor.parameters[0];
        let target = crate::app_ui::audio_processor_rack::static_parameter_target(
            rack, processor, parameter,
        )
        .expect("fresh parameter owner");
        let mut widget = audio_processor_static_parameter_control(
            rack,
            processor,
            parameter,
            parameter
                .schema
                .numeric
                .as_ref()
                .and_then(|contracts| contracts.first())
                .copied()
                .expect("numeric"),
            true,
            &chinese_localizer(),
        );
        widget.layout(Rect::new(0.0, 0.0, 220.0, 28.0));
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
        widget.event(
            &UiEvent::MouseDown {
                position: Point::new(190.0, 14.0),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );
        if index == 1 {
            widget.event(
                &UiEvent::KeyDown {
                    key: KeyCode::A,
                    modifiers: crate::app_ui::test_utils::primary_text_modifiers(),
                },
                &mut ctx,
            );
            widget.event(&UiEvent::TextInput("12.4".to_owned()), &mut ctx);
            assert!(actions.borrow().is_empty());
            assert!(audio_processor_set_static_parameter_action(&target, 12.4).is_none());
            assert!(audio_processor_set_static_parameter_action(&target, f64::INFINITY).is_none());
        }
        widget.event(
            &UiEvent::KeyDown {
                key: KeyCode::A,
                modifiers: crate::app_ui::test_utils::primary_text_modifiers(),
            },
            &mut ctx,
        );
        widget.event(&UiEvent::TextInput(text.to_owned()), &mut ctx);
        assert!(actions.borrow().is_empty());
        widget.event(
            &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
            &mut ctx,
        );
        assert_eq!(actions.borrow().len(), 1);
        state.dispatch_action(actions.borrow()[0].clone()).expect("author parameter");
        let snapshot = |state: &AppState| {
            let sequence = state.active_sequence().expect("sequence");
            clip_processing_scope_racks(
                sequence,
                sequence.find_clip(clip_id).expect("clip"),
                &chinese_localizer(),
                crate::app_ui::audio_automation::AudioAutomationTimeContext::at_sequence_time(
                    sequence,
                    sequence.playhead,
                ),
                |_| None,
            )[0]
            .processors[index]
                .parameters[0]
                .static_value
        };
        assert_eq!(snapshot(&state), Some(expected));
        assert!(state.undo_timeline().expect("undo"));
        assert_eq!(snapshot(&state), parameter.static_value);
        assert!(state.redo_timeline().expect("redo"));
        assert_eq!(snapshot(&state), Some(expected));
    }
}

#[test]
fn audio_unit_controls_cancel_to_exact_canonical_baseline() {
    let selection = Some(SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: false,
        clip_id: ClipId::new(),
    });
    let edit_id = AudioComponentEditId::new();
    let pan = 0.0006999300069993001_f64;
    assert_ne!((pan * 100.0) / 100.0, pan);
    for (baseline, _expected, mut widget) in [
        (
            pan * 100.0,
            AudioComponentMutation::SetPan { value: pan },
            numeric_slider_input_control(
                pan * 100.0,
                -100.0,
                100.0,
                Some(1.0),
                0,
                true,
                move |value| inspector_audio_pan_action(selection, edit_id, pan, value),
            ),
        ),
        {
            let fade = AudioFade {
                duration: TimelineTime::new(23, 48000).expect("sample duration"),
                curve: AudioFadeCurve::ConstantGain,
            };
            (
                fade.duration.to_f64(),
                AudioComponentMutation::SetFadeIn { value: Some(fade) },
                numeric_slider_input_control(
                    fade.duration.to_f64(),
                    0.0,
                    1.0,
                    Some(0.01),
                    3,
                    true,
                    move |value| {
                        inspector_audio_fade_duration_action(
                            selection,
                            edit_id,
                            true,
                            value,
                            Some(fade),
                        )
                    },
                ),
            )
        },
    ] {
        widget.layout(Rect::new(0.0, 0.0, 220.0, 28.0));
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
        widget.event(
            &UiEvent::MouseDown {
                position: Point::new(190.0, 14.0),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );
        widget.event(
            &UiEvent::KeyDown {
                key: KeyCode::A,
                modifiers: crate::app_ui::test_utils::primary_text_modifiers(),
            },
            &mut ctx,
        );
        widget.event(&UiEvent::TextInput("0.5".to_owned()), &mut ctx);
        widget.event(
            &UiEvent::KeyDown { key: KeyCode::Escape, modifiers: Modifiers::none() },
            &mut ctx,
        );
        assert!(actions.borrow().is_empty(), "baseline {baseline}");
    }
}

#[test]
fn long_audio_fade_input_preserves_the_declared_millisecond_grid() {
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: false,
        clip_id: ClipId::new(),
    };
    let action = inspector_audio_fade_duration_action(
        Some(selection),
        AudioComponentEditId::new(),
        true,
        86400.001,
        None,
    )
    .expect("fade action");
    let Action::Custom { payload, .. } = action else {
        panic!("component action");
    };
    let request: mondrian_timeline::AudioComponentEditRequest =
        serde_json::from_value(payload).expect("decode");
    let AudioComponentMutation::SetFadeIn { value: Some(fade) } = request.mutation else {
        panic!("fade");
    };
    assert_eq!(
        fade.duration,
        TimelineTime::new(86_400_001, 1000).expect("exact duration")
    );
}

#[test]
fn inspector_audio_actions_keep_logical_selection_separate_from_asset_rebind() {
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: false,
        clip_id: ClipId::new(),
    };
    let edit_id = AudioComponentEditId::new();
    let component_id = AudioSourceComponentId::new();
    let source_action = inspector_audio_source_action(
        Some(selection),
        edit_id,
        AudioComponentSource::Media { component_id },
    );
    let Some(Action::Custom { namespace, name, payload }) = source_action else {
        panic!("expected typed Inspector audio source action");
    };
    assert_eq!(namespace, AUDIO_NAMESPACE);
    assert_eq!(name, AUDIO_EDIT_COMPONENT);
    let payload: mondrian_timeline::AudioComponentEditRequest =
        serde_json::from_value(payload).expect("audio source payload");
    assert_eq!(payload.address.track_id, selection.track_id);
    assert_eq!(payload.address.clip_id, selection.clip_id);
    assert_eq!(payload.address.edit_id, edit_id);
    assert_eq!(
        payload.mutation,
        AudioComponentMutation::SetSource {
            value: AudioComponentSource::Media { component_id }
        }
    );

    let field_action = audio_component_mutation_action(
        Some(selection),
        edit_id,
        AudioComponentMutation::SetVolumeDb { value: -3.5 },
    );
    let Some(Action::Custom { namespace, name, payload }) = field_action else {
        panic!("expected typed Inspector audio field action");
    };
    assert_eq!(namespace, AUDIO_NAMESPACE);
    assert_eq!(name, AUDIO_EDIT_COMPONENT);
    let payload: mondrian_timeline::AudioComponentEditRequest =
        serde_json::from_value(payload).expect("audio field payload");
    assert_eq!(payload.address.clip_id, selection.clip_id);
    assert_eq!(payload.address.edit_id, edit_id);
    assert_eq!(
        payload.mutation,
        AudioComponentMutation::SetVolumeDb { value: -3.5 }
    );

    let zero_fade_action =
        inspector_audio_fade_duration_action(Some(selection), edit_id, true, 0.0, None);
    let Some(Action::Custom { payload, .. }) = zero_fade_action else {
        panic!("expected typed zero-fade action");
    };
    let payload: mondrian_timeline::AudioComponentEditRequest =
        serde_json::from_value(payload).expect("zero-fade payload");
    assert_eq!(
        payload.mutation,
        AudioComponentMutation::SetFadeIn { value: None }
    );

    let asset_id = AssetId::new();
    let rebind_action = inspector_audio_rebind_action(asset_id, component_id, 7);
    let Action::Custom { namespace, name, payload } = rebind_action else {
        panic!("expected typed Asset audio rebind action");
    };
    assert_eq!(namespace, ASSET_NAMESPACE);
    assert_eq!(name, ASSET_REBIND_AUDIO_COMPONENT);
    let payload: AssetsRebindAudioComponentPayload =
        serde_json::from_value(payload).expect("audio rebind payload");
    assert_eq!(payload.asset_id, asset_id);
    assert_eq!(payload.component_id, component_id);
    assert_eq!(payload.stream_index, 7);

    let refresh_action = inspector_audio_refresh_action(asset_id);
    let Action::Custom { namespace, name, payload } = refresh_action else {
        panic!("expected typed Asset audio refresh action");
    };
    assert_eq!(namespace, ASSET_NAMESPACE);
    assert_eq!(name, ASSET_REFRESH_AUDIO_COMPONENTS);
    let payload: AssetsRefreshAudioComponentsPayload =
        serde_json::from_value(payload).expect("audio refresh payload");
    assert_eq!(payload.asset_id, asset_id);
}

#[test]
fn inspector_actions_without_selection_produce_no_command() {
    assert_eq!(
        inspector_parameter_action(
            None,
            Some(test_parameter_address("mondrian.transform.opacity")),
            PropertyValue::Float(0.42),
        ),
        None
    );
    assert_eq!(inspector_bool_action(None, true), None);
    assert_eq!(
        inspector_audio_source_action(
            None,
            AudioComponentEditId::new(),
            AudioComponentSource::Media { component_id: AudioSourceComponentId::new() },
        ),
        None
    );
    assert_eq!(
        audio_component_mutation_action(
            None,
            AudioComponentEditId::new(),
            AudioComponentMutation::SetEnabled { value: false },
        ),
        None
    );
    assert_eq!(
        inspector_color_action(None, Color::from_rgba8(1, 2, 3, 4)),
        None
    );
    assert_eq!(
        inspector_parameter_action(
            None,
            Some(test_parameter_address("mondrian.transform.position")),
            PropertyValue::Vec2(glam::Vec2::new(12.0, 0.0)),
        ),
        None
    );
    assert_eq!(
        inspector_timing_action(
            None,
            TimelineTrimPayloadEdge::In,
            10.0,
            Rational::new(1, 25),
        ),
        None
    );
    assert_eq!(
        inspector_effect_enabled_action(None, EffectId::new(), false),
        None
    );
    assert_eq!(
        inspector_remove_effect_row_action(None, EffectId::new()),
        None
    );
    assert_eq!(
        inspector_reorder_effect_action(
            None,
            EffectId::new(),
            EffectRelativePlacement::Before(EffectId::new()),
        ),
        None
    );
    assert_eq!(
        inspector_effect_property_action(
            None,
            EffectId::new(),
            test_parameter_address("mondrian.test.color_tint"),
            PropertyValue::Color(Color::from_rgba8(1, 2, 3, 4)),
        ),
        None
    );
    let curve_model = InspectorCurveModel {
        channel_index: 0,
        selected_keyframe_ids: Vec::new(),
        author_time: TimelineTime::ZERO,
        frame_time_step: TimelineTime::new(1, 30).expect("fixture grid"),
        curve_source: std::sync::Arc::new(
            Transform2D::identity()
                .to_property_bag()
                .property(Transform2D::OPACITY_PATH)
                .expect("fixture property")
                .clone(),
        ),
        visible_range: mondrian_core::TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::ONE)
            .expect("fixture owner interval"),
        time_bounds: Some(
            mondrian_core::TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::ONE)
                .expect("fixture owner interval"),
        ),
        value_axis: mondrian_ui_widgets::CurveValueAxis::new(
            mondrian_core::automation::ParameterNumericRange::new(0.0, 1.0).expect("soft"),
            mondrian_core::automation::ParameterNumericRange::new(0.0, 1.0).expect("hard"),
            None,
        )
        .expect("axis"),
        property: AnimationParameterAddress {
            animation_track_id: mondrian_core::types::AnimationTrackId::new(),
            parameter_id: mondrian_core::ParameterId::new_static("mondrian.transform.opacity"),
        },
        keys: Vec::new(),
        display_points: Vec::new(),
    };
    assert_eq!(
        inspector_curve_edit_action(
            None,
            &curve_model,
            CurveEdit::Insert {
                keyframe_id: mondrian_core::KeyframeId::new(),
                index: 0,
                point: CurvePoint::new(0.0, 1.0)
            },
        ),
        None
    );
}

#[test]
fn inspector_panel_locked_target_controls_do_not_dispatch() {
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: true,
        clip_id: ClipId::new(),
    };
    let model = InspectorPanelModel {
        selected_clip: Some(selection),
        video_transition: None,
        empty_message: None,
        selected_effect_id: None,
        selected_mask_id: None,
        is_editable: false,
        edit_disabled_reason: Some("所选剪辑所在轨道已锁定".to_owned()),
        enabled: true,
        blend_mode: None,
        layer: Some(InspectorLayerModel::default()),
        scale_linked: true,
        tint: Color::from_rgba8(64, 128, 192, 255),
        shows_tint: true,
        clip_actions: None,
        in_frame: 0.0,
        out_frame: 30.0,
        max_frame: 60.0,
        timeline_time_base: Rational::new(1, 25),
        source_timing: None,
        tint_area_mode: ColorPickerAreaMode::Wheel,
        expanded: Default::default(),
        layer_curve_channel: LayerCurveChannel::default(),
        layer_curve: None,
        audio_components: Vec::new(),
        audio_processor_racks: Vec::new(),
        clip_properties: Vec::new(),
        title_font_catalog: Default::default(),
        effects: Vec::new(),
        grade: InspectorGradeHierarchyModel::default(),
        masks: Vec::new(),
        mask_editor: None,
        repair_editor: None,
    };
    let mut panel = inspector_panel(&model, &chinese_localizer());
    panel.layout(Rect::new(0.0, 0.0, 320.0, 220.0));

    let actions = RefCell::new(Vec::<Action>::new());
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
    let enabled_checkbox_point = Point::new(132.0, 94.0);

    let down = panel.event(
        &UiEvent::MouseDown {
            position: enabled_checkbox_point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        &mut ctx,
    );
    let up = panel.event(
        &UiEvent::MouseUp {
            position: enabled_checkbox_point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        &mut ctx,
    );

    assert_eq!(down, EventResult::Ignored);
    assert_eq!(up, EventResult::Ignored);
    assert!(actions.borrow().is_empty());
}

#[test]
fn inspector_projects_mask_identity_and_emits_closed_product_actions() {
    use crate::app::product_action::{
        ProductAction, VisualMaskProductAction, VisualMaskSetParticipationPayload,
    };
    use mondrian_ui_core::tree::WidgetTreeView;
    use mondrian_ui_events::EventRouter;
    let mut sequence = Sequence::new("Inspector Mask");
    sequence.add_video_track();
    let track_id = sequence.video_tracks[0].id;
    let mut clip = Clip::new(
        AssetId::new(),
        TimelineTime::ZERO,
        TimelineTime::new(5, 1).expect("duration"),
    )
    .expect("Clip");
    let mask_id = clip.add_mask_component(mondrian_core::mask_data::MaskComponent::new(
        "Subject".to_owned(),
        mondrian_core::mask_data::MaskEvaluation::default(),
    ));
    let clip_id = clip.id;
    sequence.video_tracks[0].add_clip(clip).expect("add Clip");
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    state.select_clip_by_id(clip_id).expect("select Clip");

    let model = InspectorPanelModel::from_app_state(&state, &chinese_localizer());
    assert_eq!(
        model.selected_clip.map(|selection| selection.track_id),
        Some(track_id)
    );
    assert_eq!(model.masks.len(), 1);
    assert_eq!(model.masks[0].mask_id, mask_id);
    assert_eq!(model.masks[0].properties.len(), 5);
    assert_eq!(
        model.masks[0].participation,
        MaskParticipation::ClipCoverage
    );

    let english = Localizer::new(AppUiLocale::EnUs).unwrap();
    for (localizer, label) in [
        (&english, "Clip coverage"),
        (&chinese_localizer(), "剪辑覆盖"),
    ] {
        let mut control =
            mask_participation_control(localizer, &model.masks[0], model.selected_clip, true);
        assert_eq!(
            control.accessibility().unwrap().name.as_deref(),
            Some(label)
        );
        control.layout(Rect::new(0.0, 0.0, 220.0, 28.0));
        let mut router = EventRouter::new(control.id());
        let actions = RefCell::new(Vec::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut tree = WidgetTreeView::new(&mut control);
        for key in [KeyCode::Tab, KeyCode::Enter, KeyCode::Down, KeyCode::Enter] {
            router.route(
                UiEvent::KeyDown { key, modifiers: Modifiers::none() },
                &mut tree,
                &dispatch,
            );
        }
        let actions = actions.into_inner();
        assert_eq!(actions.len(), 1);
        assert_eq!(
            ProductAction::decode_external(&actions[0]).unwrap(),
            Some(ProductAction::VisualMask(
                VisualMaskProductAction::SetParticipation(VisualMaskSetParticipationPayload {
                    clip_id,
                    mask_id,
                    participation: MaskParticipation::EffectOnly,
                })
            ))
        );
    }

    let action = inspector_mask_shape_animation_action(model.selected_clip, mask_id, true)
        .expect("Mask animation action");
    let decoded = crate::app::product_action::ProductAction::decode_external(&action)
        .expect("valid payload")
        .expect("recognized Mask action");
    assert_eq!(
        decoded,
        crate::app::product_action::ProductAction::VisualMask(
            crate::app::product_action::VisualMaskProductAction::SetShapeAnimationEnabled(
                VisualMaskSetShapeAnimationEnabledPayload { clip_id, mask_id, enabled: true },
            ),
        )
    );
}

#[test]
fn viewer_power_window_follows_oriented_anamorphic_media_and_nested_raster_extents() {
    use mondrian_core::{
        PictureOrientation, PictureStreamMetadata, Resolution, ResolvedPictureGeometry,
        SampleAspectRatio,
    };
    let output = Resolution { width: 256, height: 128 };
    let picture = ResolvedPictureGeometry::resolve_with_overrides(
        Resolution { width: 128, height: 64 },
        PictureStreamMetadata {
            sample_aspect_ratio: Some(SampleAspectRatio::new(2, 1).unwrap()),
            orientation: PictureOrientation::RotateClockwise90,
            ..Default::default()
        },
        Default::default(),
    )
    .unwrap();
    // The source point (32,48) displays at (16,64) after PAR and orientation,
    // then the reflected, resized Clip places it at (128,52) in the sequence.
    let [a, b, tx, c, d, ty] =
        mask_sequence_projection([-2., 0., 160., 0., 0.5, 20.], Some(picture), output, output)
            .unwrap();
    assert_eq!(a * 0.25 + b * 0.75 + tx, 0.5);
    assert_eq!(c * 0.25 + d * 0.75 + ty, 52. / 128.);
    let child = Resolution { width: 64, height: 32 };
    assert_eq!(
        mask_sequence_projection([1., 0., 0., 0., 1., 0.], None, child, output),
        Some([0.25, 0., 0., 0., 0.25, 0.])
    );
    assert!(mask_sequence_projection([0., 0., 0., 0., 1., 0.], None, child, output).is_none());
    assert!(
        mask_sequence_projection([1., 0., f32::NAN, 0., 1., 0.], None, child, output).is_none()
    );
}

#[test]
fn viewer_power_window_refuses_a_media_mask_without_a_resolvable_picture() {
    let mut sequence = Sequence::new("Offline media");
    let mut clip = Clip::new(
        AssetId::new(),
        TimelineTime::ZERO,
        TimelineTime::new(1, 1).unwrap(),
    )
    .unwrap();
    let clip_id = clip.id;
    let mask = clip.add_mask_component(mondrian_core::mask_data::MaskComponent::new(
        "Missing grid".into(),
        Default::default(),
    ));
    sequence.video_tracks[0].add_clip(clip).unwrap();
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    state.select_mask_by_id(clip_id, mask).unwrap();
    assert!(viewer_power_window_model(&state, state.active_sequence().unwrap()).is_none());
}

#[test]
fn viewer_power_window_projection_round_trips_bezier_handles_without_loss() {
    let shape = MaskShape::Path {
        points: vec![
            BezierPoint {
                position: glam::Vec2::new(0.12, 0.24),
                control_in: glam::Vec2::new(-0.07, 0.03),
                control_out: glam::Vec2::new(0.11, -0.05),
            },
            BezierPoint {
                position: glam::Vec2::new(0.83, 0.31),
                control_in: glam::Vec2::new(-0.13, -0.09),
                control_out: glam::Vec2::new(0.04, 0.17),
            },
            BezierPoint {
                position: glam::Vec2::new(0.61, 0.86),
                control_in: glam::Vec2::new(0.08, -0.14),
                control_out: glam::Vec2::new(-0.16, 0.02),
            },
        ],
        closed: false,
    };

    assert_eq!(
        mask_shape_from_viewer(viewer_power_window_shape(&shape)),
        shape
    );
}

#[test]
fn viewer_power_window_fails_closed_for_playback_track_lock_and_mask_lock() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("Viewer Power Window");
    let tb = sequence.time_base();
    let mut clip = Clip::new_solid_color(
        AssetId::new(),
        Color::from_rgba8(32, 64, 128, 255),
        tt(0, tb),
        tt(24, tb),
    )
    .expect("solid Clip");
    let mask_id = clip.add_mask_component(mondrian_core::mask_data::MaskComponent::new(
        "Power Window".to_owned(),
        mondrian_core::mask_data::MaskEvaluation {
            shape: default_bezier_power_window(),
            ..Default::default()
        },
    ));
    let clip_id = clip.id;
    sequence.video_tracks[0].add_clip(clip).expect("add Clip");
    state.test_set_sequence(Some(sequence));
    state.select_mask_by_id(clip_id, mask_id).expect("select Power Window");

    let editable = AppUiPanelModels::from_app_state(&state)
        .viewer
        .power_window
        .expect("project selected Power Window");
    assert!(editable.overlay.editable);

    state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0].clips[0].masks[0]
        .locked = true;
    assert!(
        !AppUiPanelModels::from_app_state(&state)
            .viewer
            .power_window
            .expect("locked Power Window")
            .overlay
            .editable
    );

    state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0].clips[0].masks[0]
        .locked = false;
    state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0].is_locked = true;
    assert!(
        !AppUiPanelModels::from_app_state(&state)
            .viewer
            .power_window
            .expect("track-locked Power Window")
            .overlay
            .editable
    );

    state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0].is_locked = false;
    state.play().expect("play synthetic Clip");
    assert!(
        !AppUiPanelModels::from_app_state(&state)
            .viewer
            .power_window
            .expect("playing Power Window")
            .overlay
            .editable
    );
}

#[test]
fn viewer_clip_transform_projects_selected_visible_clip_and_respects_lock_and_mask_mode() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("Viewer Clip Transform");
    let tb = sequence.time_base();
    let clip = Clip::new_solid_color(
        AssetId::new(),
        Color::from_rgba8(32, 64, 128, 255),
        tt(0, tb),
        tt(24, tb),
    )
    .expect("solid Clip");
    let clip_id = clip.id;
    sequence.video_tracks[0].add_clip(clip).expect("add Clip");
    state.test_set_sequence(Some(sequence));
    state.select_clip_by_id(clip_id).expect("select Clip");

    let projected = ViewerPanelModel::from_app_state(&state)
        .clip_transform
        .expect("selected Clip transform");
    assert_eq!(projected.clip_id, clip_id);
    assert!(projected.overlay.editable);
    assert_eq!(projected.overlay.scale, [1.0, 1.0]);
    assert_ne!(projected.position, projected.anchor);

    state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0].is_locked = true;
    assert!(
        !ViewerPanelModel::from_app_state(&state)
            .clip_transform
            .expect("locked selection remains visible")
            .overlay
            .editable
    );
    state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0].is_visible = false;
    assert!(ViewerPanelModel::from_app_state(&state).clip_transform.is_none());
}

#[test]
fn viewer_clip_transform_uses_media_display_extent_instead_of_sequence_extent() {
    let root = unique_temp_dir("viewer-media-transform-extent");
    std::fs::create_dir_all(&root).expect("fixture root");
    let library = AssetLibrary::open(root.join("library")).expect("asset library");
    let path = root.join("small.mov");
    std::fs::write(&path, [0u8]).expect("media fixture");
    let mut info = test_video_media_info(&path);
    info.video_streams[0].width = 640;
    info.video_streams[0].height = 360;
    info.video_streams[0].picture.sample_aspect_ratio =
        Some(mondrian_core::SampleAspectRatio::new(2, 1).expect("wide pixels"));
    let asset_id = commit_test_media_asset(&library, path, info);
    let mut sequence = Sequence::new("Viewer Media Extent");
    let clip =
        Clip::new(asset_id, TimelineTime::ZERO, tt(24, sequence.time_base())).expect("media Clip");
    let clip_id = clip.id;
    sequence.video_tracks[0].add_clip(clip).expect("add Clip");
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    state.test_set_asset_library(Some(library));
    state.select_clip_by_id(clip_id).expect("select Clip");

    let overlay = ViewerPanelModel::from_app_state(&state)
        .clip_transform
        .expect("selected media transform")
        .overlay;
    assert_eq!(overlay.frame_extent, [1280.0, 360.0]);
}

#[test]
fn viewer_anchor_gesture_emits_one_atomic_stable_address_action() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("Viewer Anchor Gesture");
    let tb = sequence.time_base();
    let clip = Clip::new_solid_color(
        AssetId::new(),
        Color::from_rgba8(32, 64, 128, 255),
        tt(0, tb),
        tt(24, tb),
    )
    .expect("solid Clip");
    let clip_id = clip.id;
    sequence.video_tracks[0].add_clip(clip).expect("add Clip");
    state.test_set_sequence(Some(sequence));
    state.select_clip_by_id(clip_id).expect("select Clip");
    let model = ViewerPanelModel::from_app_state(&state);
    let expected = model.clip_transform.as_ref().expect("transform projection").clone();
    let mut viewer = viewer_panel(&model);
    viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
    let canvas = viewer.presentation_geometry(1.0).expect("visible canvas").canvas_rect;
    let anchor = Point::new(canvas.x, canvas.y);
    let end = Point::new(anchor.x + 20.0, anchor.y + 10.0);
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
    assert_eq!(
        viewer.event(
            &UiEvent::MouseDown {
                position: anchor,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Handled
    );
    assert!(actions.borrow().is_empty());
    assert_eq!(
        viewer.event(
            &UiEvent::MouseUp {
                position: end,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Handled
    );
    let recorded = actions.borrow();
    assert_eq!(recorded.len(), 1);
    let Action::Custom { namespace, name, payload } = &recorded[0] else {
        panic!("expected one Clip authoring action");
    };
    assert_eq!(namespace, CLIP_NAMESPACE);
    assert_eq!(name, CLIP_WRITE_PARAMETER_VALUES);
    let payload: ClipWriteParameterValuesPayload =
        serde_json::from_value(payload.clone()).expect("transform payload");
    assert_eq!(payload.clip_id, clip_id);
    assert_eq!(payload.writes.len(), 2);
    assert_eq!(*payload.writes[0].parameter(), expected.anchor);
    assert_eq!(*payload.writes[1].parameter(), expected.position);
}

#[test]
fn inspector_bezier_power_window_creation_emits_complete_closed_shape() {
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: true,
        clip_id: ClipId::new(),
    };
    let action = inspector_add_mask_action(Some(selection), default_bezier_power_window())
        .expect("Bezier Power Window action");
    let decoded = ProductAction::decode_external(&action)
        .expect("valid Power Window payload")
        .expect("recognized Power Window action");
    let ProductAction::VisualMask(crate::app::product_action::VisualMaskProductAction::AddToClip(
        payload,
    )) = decoded
    else {
        panic!("expected add Power Window action");
    };
    let MaskShape::Path { points, closed } = payload.shape else {
        panic!("expected Bezier Power Window");
    };
    assert!(closed);
    assert_eq!(points.len(), 4);
    assert!(points.iter().all(|point| {
        point.control_in != glam::Vec2::ZERO && point.control_out != glam::Vec2::ZERO
    }));
}

#[test]
fn inspector_effect_section_header_selects_effect_for_graph_sync() {
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: true,
        clip_id: ClipId::new(),
    };
    let effect_id = EffectId::new();
    let model = InspectorPanelModel {
        selected_clip: Some(selection),
        video_transition: None,
        empty_message: None,
        selected_effect_id: None,
        selected_mask_id: None,
        is_editable: true,
        edit_disabled_reason: None,
        enabled: true,
        blend_mode: None,
        layer: Some(InspectorLayerModel::default()),
        scale_linked: true,
        tint: Color::from_rgba8(64, 128, 192, 255),
        shows_tint: true,
        clip_actions: None,
        in_frame: 0.0,
        out_frame: 30.0,
        max_frame: 60.0,
        timeline_time_base: Rational::new(1, 25),
        source_timing: None,
        tint_area_mode: ColorPickerAreaMode::Wheel,
        expanded: Default::default(),
        layer_curve_channel: LayerCurveChannel::default(),
        layer_curve: None,
        audio_components: Vec::new(),
        audio_processor_racks: Vec::new(),
        clip_properties: Vec::new(),
        title_font_catalog: Default::default(),
        effects: vec![InspectorEffectModel {
            has_image_inputs: false,
            buttons: Vec::new(),
            native_author_view: None,
            native_gui_controller: None,
            groups: None,
            effect_id,
            label: "Gaussian Blur".to_owned(),
            enabled: true,
            analysis: None,
            properties: Vec::new(),
            channel_matrix: None,
        }],
        grade: InspectorGradeHierarchyModel::default(),
        masks: Vec::new(),
        mask_editor: None,
        repair_editor: None,
    };
    let mut panel = inspector_panel(&model, &chinese_localizer());
    panel.layout(Rect::new(0.0, 0.0, 340.0, 720.0));

    let actions = RefCell::new(Vec::<Action>::new());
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

    let mut encoder = OwnedPanelStatusPaintEncoder::default();
    let theme = current_theme();
    panel.paint(&mut PaintContext {
        pixels_per_point: 1.0,
        encoder: &mut encoder,
        theme: &theme,
        clip_rect: Rect::new(0.0, 0.0, 340.0, 720.0),
    });
    let index = encoder
        .texts
        .iter()
        .position(|text| text == "Gaussian Blur")
        .expect("effect header");
    let title = encoder.positions[index];
    let position = Point::new(
        title.x + theme.spacing.xs,
        title.y + theme.typography.body.line_height * 0.5,
    );
    assert_eq!(
        panel.event(
            &UiEvent::MouseDown {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Handled,
        "laid-out effect section must expose a selectable label gutter"
    );
    assert!(requests.repaint);
    let recorded = actions.borrow();
    assert_eq!(recorded.len(), 1);
    let Action::Custom { namespace, name, payload } = &recorded[0] else {
        panic!(
            "expected inspector select effect action, got {:?}",
            recorded[0]
        );
    };
    assert_eq!(namespace, VISUAL_EFFECT_NAMESPACE);
    assert_eq!(name, VISUAL_EFFECT_SELECT);
    let payload: VisualEffectTargetPayload =
        serde_json::from_value(payload.clone()).expect("inspector select effect payload");
    assert_eq!(payload.clip_id, selection.clip_id);
    assert_eq!(payload.effect_id, effect_id);
}

#[test]
fn inspector_reorder_effect_action_uses_typed_app_action() {
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: true,
        clip_id: ClipId::new(),
    };
    let effect_id = EffectId::new();
    let anchor_id = EffectId::new();

    assert_eq!(
        inspector_reorder_effect_action(
            Some(selection),
            effect_id,
            EffectRelativePlacement::Before(anchor_id),
        ),
        Some(visual_effect_reorder_action(VisualEffectReorderPayload {
            clip_id: selection.clip_id,
            effect_id,
            placement: EffectRelativePlacement::Before(anchor_id),
        }))
    );
}

#[test]
fn node_graph_clip_action_uses_timeline_select_payload() {
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: true,
        clip_id: ClipId::new(),
    };

    match node_graph_clip_action(Some(selection)) {
        Some(Action::Custom { namespace, name, payload }) => {
            assert_eq!(namespace, TIMELINE_NAMESPACE);
            assert_eq!(name, TIMELINE_SELECT_CLIP);
            let payload: TimelineSelectClipPayload =
                serde_json::from_value(payload).expect("timeline select payload");
            assert_eq!(payload.clip_id, selection.clip_id);
            assert_eq!(payload.mode, TimelineClipSelectionModePayload::Replace);
        }
        other => panic!("expected timeline select action, got {other:?}"),
    }

    assert_eq!(node_graph_clip_action(None), None);
}

#[test]
fn node_graph_effect_node_action_selects_effect_scope() {
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: true,
        clip_id: ClipId::new(),
    };
    let effect_id = EffectId::new();
    let targets = vec![
        NodeGraphNodeTarget {
            node_id: "source".to_owned(),
            target: NodeGraphTarget::Clip,
        },
        NodeGraphNodeTarget {
            node_id: "effect-node".to_owned(),
            target: NodeGraphTarget::Effect(effect_id),
        },
    ];

    match node_graph_node_action(Some(selection), &targets, "effect-node") {
        Some(Action::Custom { namespace, name, payload }) => {
            assert_eq!(namespace, VISUAL_EFFECT_NAMESPACE);
            assert_eq!(name, VISUAL_EFFECT_SELECT);
            let payload: VisualEffectTargetPayload =
                serde_json::from_value(payload).expect("inspector select effect payload");
            assert_eq!(payload.clip_id, selection.clip_id);
            assert_eq!(payload.effect_id, effect_id);
        }
        other => panic!("expected inspector select effect action, got {other:?}"),
    }

    assert_eq!(
        node_graph_node_action(Some(selection), &targets, "missing-node"),
        None
    );
    assert_eq!(node_graph_node_action(None, &targets, "effect-node"), None);
}

#[test]
fn node_graph_panel_dispatches_clip_selection_from_keyboard() {
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: false,
        clip_id: ClipId::new(),
    };
    let model = NodeGraphPanelModel {
        title: "Node Graph".to_owned(),
        subtitle: "Audio / 0 effect(s)".to_owned(),
        selected_clip: Some(selection),
        nodes: vec![
            NodeGraphNode::new("source", "Source"),
            NodeGraphNode::new("output", "Output"),
        ],
        edges: vec![NodeGraphEdge::new("source", "output")],
        node_targets: vec![
            NodeGraphNodeTarget {
                node_id: "source".to_owned(),
                target: NodeGraphTarget::Clip,
            },
            NodeGraphNodeTarget {
                node_id: "output".to_owned(),
                target: NodeGraphTarget::Output,
            },
        ],
        selected_node_id: Some("source".to_owned()),
    };
    let mut panel = node_graph_panel(&model);
    panel.layout(Rect::new(0.0, 0.0, 420.0, 220.0));
    let actions = RefCell::new(Vec::<Action>::new());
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

    assert_eq!(
        panel.event(&UiEvent::focus_gained_keyboard(), &mut ctx),
        EventResult::Handled
    );
    assert_eq!(
        panel.event(
            &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
            &mut ctx,
        ),
        EventResult::Handled
    );

    let recorded = actions.borrow();
    assert_eq!(recorded.len(), 1);
    let Action::Custom { namespace, name, payload } = &recorded[0] else {
        panic!("expected timeline select action, got {:?}", recorded[0]);
    };
    assert_eq!(namespace, TIMELINE_NAMESPACE);
    assert_eq!(name, TIMELINE_SELECT_CLIP);
    let payload: TimelineSelectClipPayload =
        serde_json::from_value(payload.clone()).expect("timeline select payload");
    assert_eq!(payload.clip_id, selection.clip_id);
    assert_eq!(payload.mode, TimelineClipSelectionModePayload::Replace);
}

#[test]
fn node_graph_panel_pointer_selection_focuses_keyboard_navigation() {
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: true,
        clip_id: ClipId::new(),
    };
    let effect_id = EffectId::new();
    let model = NodeGraphPanelModel {
        title: "Node Graph".to_owned(),
        subtitle: "Video / 1 effect(s)".to_owned(),
        selected_clip: Some(selection),
        nodes: vec![
            NodeGraphNode::new("source", "Source"),
            NodeGraphNode::new("effect:grade", "Grade"),
            NodeGraphNode::new("output", "Output"),
        ],
        edges: vec![
            NodeGraphEdge::new("source", "effect:grade"),
            NodeGraphEdge::new("effect:grade", "output"),
        ],
        node_targets: vec![
            NodeGraphNodeTarget {
                node_id: "source".to_owned(),
                target: NodeGraphTarget::Clip,
            },
            NodeGraphNodeTarget {
                node_id: "effect:grade".to_owned(),
                target: NodeGraphTarget::Effect(effect_id),
            },
            NodeGraphNodeTarget {
                node_id: "output".to_owned(),
                target: NodeGraphTarget::Output,
            },
        ],
        selected_node_id: None,
    };
    let mut panel = node_graph_panel(&model);
    panel.layout(Rect::new(0.0, 0.0, 520.0, 240.0));
    let actions = RefCell::new(Vec::<Action>::new());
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

    assert_eq!(
        panel.event(
            &UiEvent::MouseDown {
                position: Point::new(103.0, 120.0),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Handled
    );
    assert_eq!(
        panel.event(
            &UiEvent::KeyDown { key: KeyCode::Right, modifiers: Modifiers::none() },
            &mut ctx,
        ),
        EventResult::Handled
    );

    let recorded = actions.borrow();
    assert_eq!(recorded.len(), 2);
    let Action::Custom { namespace, name, payload } = &recorded[1] else {
        panic!(
            "expected inspector select effect action, got {:?}",
            recorded[1]
        );
    };
    assert_eq!(namespace, VISUAL_EFFECT_NAMESPACE);
    assert_eq!(name, VISUAL_EFFECT_SELECT);
    let payload: VisualEffectTargetPayload =
        serde_json::from_value(payload.clone()).expect("inspector select effect payload");
    assert_eq!(payload.clip_id, selection.clip_id);
    assert_eq!(payload.effect_id, effect_id);
}

#[test]
fn node_graph_panel_background_click_focuses_keyboard_navigation() {
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: true,
        clip_id: ClipId::new(),
    };
    let effect_id = EffectId::new();
    let model = NodeGraphPanelModel {
        title: "Node Graph".to_owned(),
        subtitle: "Video / 1 effect(s)".to_owned(),
        selected_clip: Some(selection),
        nodes: vec![
            NodeGraphNode::new("source", "Source"),
            NodeGraphNode::new("effect:grade", "Grade"),
            NodeGraphNode::new("output", "Output"),
        ],
        edges: vec![
            NodeGraphEdge::new("source", "effect:grade"),
            NodeGraphEdge::new("effect:grade", "output"),
        ],
        node_targets: vec![
            NodeGraphNodeTarget {
                node_id: "source".to_owned(),
                target: NodeGraphTarget::Clip,
            },
            NodeGraphNodeTarget {
                node_id: "effect:grade".to_owned(),
                target: NodeGraphTarget::Effect(effect_id),
            },
            NodeGraphNodeTarget {
                node_id: "output".to_owned(),
                target: NodeGraphTarget::Output,
            },
        ],
        selected_node_id: None,
    };
    let mut panel = node_graph_panel(&model);
    panel.layout(Rect::new(0.0, 0.0, 520.0, 240.0));
    let actions = RefCell::new(Vec::<Action>::new());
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

    assert_eq!(
        panel.event(
            &UiEvent::MouseDown {
                position: Point::new(500.0, 220.0),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Handled
    );
    assert!(actions.borrow().is_empty());
    assert_eq!(
        panel.event(
            &UiEvent::KeyDown { key: KeyCode::Right, modifiers: Modifiers::none() },
            &mut ctx,
        ),
        EventResult::Handled
    );

    let recorded = actions.borrow();
    assert_eq!(recorded.len(), 1);
    let Action::Custom { namespace, name, payload } = &recorded[0] else {
        panic!("expected timeline select action, got {:?}", recorded[0]);
    };
    assert_eq!(namespace, TIMELINE_NAMESPACE);
    assert_eq!(name, TIMELINE_SELECT_CLIP);
    let payload: TimelineSelectClipPayload =
        serde_json::from_value(payload.clone()).expect("timeline select payload");
    assert_eq!(payload.clip_id, selection.clip_id);
    assert_eq!(payload.mode, TimelineClipSelectionModePayload::Replace);
}

#[test]
fn node_graph_panel_home_end_dispatches_edge_node_actions() {
    let selection = SelectedClipRef {
        track_id: TrackId::new(),
        is_video_track: true,
        clip_id: ClipId::new(),
    };
    let effect_id = EffectId::new();
    let model = NodeGraphPanelModel {
        title: "Node Graph".to_owned(),
        subtitle: "Video / 1 effect(s)".to_owned(),
        selected_clip: Some(selection),
        nodes: vec![
            NodeGraphNode::new("source", "Source"),
            NodeGraphNode::new("effect:grade", "Grade"),
        ],
        edges: vec![NodeGraphEdge::new("source", "effect:grade")],
        node_targets: vec![
            NodeGraphNodeTarget {
                node_id: "source".to_owned(),
                target: NodeGraphTarget::Clip,
            },
            NodeGraphNodeTarget {
                node_id: "effect:grade".to_owned(),
                target: NodeGraphTarget::Effect(effect_id),
            },
        ],
        selected_node_id: Some("effect:grade".to_owned()),
    };
    let mut panel = node_graph_panel(&model);
    panel.layout(Rect::new(0.0, 0.0, 520.0, 240.0));
    let actions = RefCell::new(Vec::<Action>::new());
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

    assert_eq!(
        panel.event(&UiEvent::focus_gained_keyboard(), &mut ctx),
        EventResult::Handled
    );
    assert_eq!(
        panel.event(
            &UiEvent::KeyDown { key: KeyCode::Home, modifiers: Modifiers::none() },
            &mut ctx,
        ),
        EventResult::Handled
    );
    assert_eq!(
        panel.event(
            &UiEvent::KeyDown { key: KeyCode::End, modifiers: Modifiers::none() },
            &mut ctx,
        ),
        EventResult::Handled
    );

    let recorded = actions.borrow();
    assert_eq!(recorded.len(), 2);
    let Action::Custom { namespace, name, payload } = &recorded[0] else {
        panic!("expected timeline select action, got {:?}", recorded[0]);
    };
    assert_eq!(namespace, TIMELINE_NAMESPACE);
    assert_eq!(name, TIMELINE_SELECT_CLIP);
    let clip_payload: TimelineSelectClipPayload =
        serde_json::from_value(payload.clone()).expect("timeline select payload");
    assert_eq!(clip_payload.clip_id, selection.clip_id);

    let Action::Custom { namespace, name, payload } = &recorded[1] else {
        panic!(
            "expected inspector select effect action, got {:?}",
            recorded[1]
        );
    };
    assert_eq!(namespace, VISUAL_EFFECT_NAMESPACE);
    assert_eq!(name, VISUAL_EFFECT_SELECT);
    let effect_payload: VisualEffectTargetPayload =
        serde_json::from_value(payload.clone()).expect("inspector select effect payload");
    assert_eq!(effect_payload.effect_id, effect_id);
}

fn unique_temp_dir(prefix: &str) -> std::path::PathBuf {
    let suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system time after epoch")
        .as_nanos();
    std::env::temp_dir().join(format!("mondrian-{prefix}-{suffix}"))
}

fn test_video_media_info(path: &Path) -> mondrian_media::MediaInfo {
    let primaries = mondrian_media::VideoColorTag {
        code: 1,
        name: Some("bt709".to_owned()),
        specified: true,
    };
    let transfer = primaries.clone();
    let matrix = primaries.clone();
    let color_metadata = mondrian_media::VideoColorMetadata {
        primaries: primaries.clone(),
        transfer: transfer.clone(),
        matrix: matrix.clone(),
    };
    let duration = std::time::Duration::from_secs(10);
    mondrian_media::MediaInfo {
        duration,
        file_size: std::fs::metadata(path).expect("media fixture metadata").len(),
        container: "mov".to_owned(),
        video_streams: vec![mondrian_media::VideoStreamInfo {
            index: 0,
            codec: mondrian_media::info::VideoCodec::H264,
            duration: Some(duration),
            exact_duration: None,
            codec_profile: mondrian_media::VideoCodecProfile::Unknown,
            width: 1920,
            height: 1080,
            picture: Default::default(),
            frame_rate: Rational::FPS_24,
            frame_rate_proven: true,
            source_timecode: None,
            production: Default::default(),
            pixel_format: mondrian_media::info::PixelFormat::Yuv420p,
            pixel_format_proven: true,
            color_range: mondrian_media::DecodedVideoRange::Limited,
            color_interpretation: mondrian_media::DetectedColorInterpretation {
                candidate_color_space: Some(ColorSpace::Rec709),
                confidence: mondrian_media::VideoColorInterpretationConfidence::High,
                source: mondrian_media::VideoColorSpaceSource::Metadata,
                method: mondrian_media::VideoColorDetectionMethod::CicpTags,
                evidence: vec![
                    mondrian_media::VideoColorInterpretationEvidence::ExactCicpTags {
                        primaries,
                        transfer,
                        matrix,
                        detected_color_space: ColorSpace::Rec709,
                    },
                ],
                warnings: Vec::new(),
                user_overridable: true,
            },
            color_metadata: Some(color_metadata),
            color_metadata_hints: Vec::new(),
            hdr_metadata: Vec::new(),
            camera_raw: None,
            bit_depth: 8,
            has_alpha: false,
            avg_bitrate: 10_000_000,
            total_frames: Some(240),
        }],
        audio_streams: Vec::new(),
        has_video: true,
        has_audio: false,
    }
}

fn commit_test_media_asset(
    library: &AssetLibrary,
    path: PathBuf,
    media_info: mondrian_media::MediaInfo,
) -> AssetId {
    let path = std::fs::canonicalize(path).expect("canonical panel test media fixture");
    let fingerprint = mondrian_media::MediaFileFingerprint::capture(&path);
    let candidate =
        AssetMediaProbeCandidate::new(path, fingerprint, media_info).expect("media candidate");
    library.commit_media_probe(candidate, None).expect("register Asset")
}

fn test_video_asset(path: PathBuf) -> AssetRecord {
    let library_root = path.parent().expect("media fixture parent").join("asset-library");
    let library = AssetLibrary::open(library_root).expect("fixture Asset Library");
    let media_info = test_video_media_info(&path);
    let asset_id = commit_test_media_asset(&library, path, media_info);
    library.get_asset(asset_id).expect("read fixture Asset").expect("fixture Asset")
}

fn assert_shell_action(action: Option<&Action>, name: &str) {
    match action {
        Some(Action::Custom { namespace, name: action_name, .. }) => {
            assert_eq!(namespace, APP_SHELL_NAMESPACE);
            assert_eq!(action_name, name);
        }
        other => panic!("expected app shell action, got {other:?}"),
    }
}

fn assert_assets_action(action: Option<&Action>, name: &str) {
    match action {
        Some(Action::Custom { namespace, name: action_name, .. }) => {
            assert_eq!(namespace, ASSET_NAMESPACE);
            assert_eq!(action_name, name);
        }
        other => panic!("expected assets action, got {other:?}"),
    }
}

#[test]
fn sequence_form_confirms_numeric_draft_before_submission_and_cancel_discards_it() {
    use crate::app::ui_actions::{
        SequenceSettingsDraftUpdatePayload, APP_SHELL_CLOSE_MODAL,
        APP_SHELL_CONFIRM_SEQUENCE_SETTINGS, APP_SHELL_SEQUENCE_SETTINGS_DRAFT_CHANGED,
    };
    use crate::app_ui::sequence_settings_dialog::{
        AppUiSequenceSettingsDraft, SequenceSettingsDialog,
    };
    for cancel in [false, true] {
        let sequence = Sequence::new("Form draft");
        let mut dialog = SequenceSettingsDialog::with_locale(
            AppUiSequenceSettingsDraft::from_sequence(&sequence),
            AppUiLocale::EnUs,
        );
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
        let width = dialog.child_mut(16).expect("width field");
        width.event(
            &UiEvent::FocusGained {
                source: mondrian_ui_core::types::FocusSource::Keyboard,
            },
            &mut ctx,
        );
        width.event(
            &UiEvent::KeyDown {
                key: KeyCode::A,
                modifiers: crate::app_ui::test_utils::primary_text_modifiers(),
            },
            &mut ctx,
        );
        width.event(&UiEvent::TextInput("2560".to_owned()), &mut ctx);
        assert!(actions.borrow().is_empty());
        dialog.event(
            &UiEvent::KeyDown {
                key: if cancel {
                    KeyCode::Escape
                } else {
                    KeyCode::Enter
                },
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );
        let actions = actions.borrow();
        assert_eq!(actions.len(), if cancel { 1 } else { 2 });
        let Action::Custom { name, .. } = actions.last().expect("form command") else {
            panic!("form command must use shell protocol");
        };
        assert_eq!(
            name,
            if cancel {
                APP_SHELL_CLOSE_MODAL
            } else {
                APP_SHELL_CONFIRM_SEQUENCE_SETTINGS
            }
        );
        if !cancel {
            let Action::Custom { name, payload, .. } = &actions[0] else {
                panic!("numeric draft command");
            };
            assert_eq!(name, APP_SHELL_SEQUENCE_SETTINGS_DRAFT_CHANGED);
            let update: SequenceSettingsDraftUpdatePayload =
                serde_json::from_value(payload.clone()).expect("draft update");
            assert!(matches!(
                update,
                SequenceSettingsDraftUpdatePayload::ResolutionWidth(2560)
            ));
        }
    }
}

#[test]
fn native_audio_layout_labels_follow_locale_and_retain_exact_layout_names() {
    let english = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
    let chinese = chinese_localizer();
    let visible = |text: String| text.replace(['\u{2068}', '\u{2069}'], "");
    assert_eq!(
        native_audio_layout_label(&ChannelLayout::Mono, &english),
        "Mono"
    );
    assert_eq!(
        native_audio_layout_label(&ChannelLayout::Stereo, &chinese),
        "立体声"
    );
    for count in [0, 1, 255] {
        assert_eq!(
            visible(native_audio_layout_label(
                &ChannelLayout::Unspecified(count),
                &english
            )),
            format!("Unspecified {count}ch")
        );
        assert_eq!(
            visible(native_audio_layout_label(
                &ChannelLayout::Unsupported(count),
                &chinese
            )),
            format!("不支持的命名布局 {count}ch")
        );
    }
    let surround = ChannelLayout::Exact(AudioChannelLayout::Surround51Side);
    assert_eq!(
        native_audio_layout_label(&surround, &english),
        native_audio_layout_label(&surround, &chinese)
    );
}

#[test]
fn audio_scope_occurrence_dropdown_routes_navigation_and_atomic_delete_through_reopen() {
    use crate::app::product_action::{
        AudioProductAction, AudioScopeOccurrencePayload, ProductAction,
    };
    use mondrian_core::{AudioProcessingScopeId, ExactAutomationKeyframe, SequenceId};
    use mondrian_timeline::{
        apply_audio_automation_edit, inspect_audio_automation, AudioAutomationEdit,
        AudioAutomationEditRequest, AudioAutomationTarget, AudioComponentAddress,
    };
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let mut sequence = Sequence::new("Shared Scope navigation");
    let track_id = sequence.audio_tracks[0].id;
    let clip = Clip::new(AssetId::new(), TimelineTime::ZERO, TimelineTime::ONE).expect("clip");
    let clip_id = clip.id;
    sequence
        .add_media_audio_clip(track_id, clip, AudioSourceComponentId::primary())
        .expect("audio");
    let clip = &mut sequence.audio_tracks[0].clips[0];
    let scope_id = clip.audio_components[0].processing.scope_id;
    clip.audio_components[0].processing.scope_in = TimelineTime::new(7, 1).expect("first origin");
    let mut second = mondrian_timeline::audio::AudioComponentEdit::media(
        AudioSourceComponentId::new(),
        scope_id,
    );
    second.processing.scope_in = TimelineTime::new(9, 1).expect("second origin");
    let address = AudioComponentAddress { track_id, clip_id, edit_id: second.id };
    clip.audio_components.push(second);
    let target = AudioAutomationTarget::ProcessingScopeInputGain { scope_id };
    for (time, value) in [(7, -24.0), (9, -6.0), (10, -18.0)] {
        apply_audio_automation_edit(
            &mut sequence,
            &AudioAutomationEditRequest {
                target: target.clone(),
                edit: AudioAutomationEdit::UpsertKeyframe {
                    keyframe: ExactAutomationKeyframe::linear(
                        TimelineTime::new(time, 1).expect("time"),
                        value,
                    ),
                },
            },
        )
        .expect("seed canonical curve");
    }
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    state.select_clip_by_id(clip_id).expect("inspect clip");
    let original = state.active_sequence().expect("sequence").clone();
    let chinese = chinese_localizer();
    let english = Localizer::new(AppUiLocale::EnUs).expect("English");
    let initial = InspectorPanelModel::from_app_state(&state, &english);
    let rack = &initial.audio_processor_racks[0];
    assert!(rack
        .scope_input_gain_automation
        .as_ref()
        .expect("curve")
        .current_author_time
        .is_err());
    let selector = rack.scope_occurrence_selector.as_ref().expect("ambiguous selector");
    assert_eq!(selector.options.len(), 2);
    assert!(selector.options[1].label.contains("9"));
    let translated = InspectorPanelModel::from_app_state(&state, &chinese);
    let translated = translated.audio_processor_racks[0]
        .scope_occurrence_selector
        .as_ref()
        .expect("Chinese selector");
    assert_ne!(selector.options[1].label, translated.options[1].label);
    assert_eq!(selector.options[1].intent, translated.options[1].intent);
    let mut dropdown = audio_scope_occurrence_control(selector);
    dropdown.layout(Rect::new(0.0, 0.0, 320.0, 28.0));
    let mut router = EventRouter::new(dropdown.id());
    let actions = RefCell::new(Vec::new());
    let dispatch = |action| actions.borrow_mut().push(action);
    {
        let mut tree = WidgetTreeView::new(&mut dropdown);
        for key in [KeyCode::Tab, KeyCode::Enter, KeyCode::Down, KeyCode::Enter] {
            router.route(
                UiEvent::KeyDown { key, modifiers: Modifiers::none() },
                &mut tree,
                &dispatch,
            );
        }
    }
    assert_eq!(actions.borrow().len(), 1, "one explicit navigation action");
    let action = actions.borrow_mut().remove(0);
    let expected = AudioScopeOccurrencePayload { sequence_id: original.id, scope_id, address };
    assert_eq!(
        ProductAction::decode_external(&action).expect("codec"),
        Some(ProductAction::Audio(
            AudioProductAction::SelectScopeOccurrence(expected)
        ))
    );
    state.dispatch_action(action).expect("navigate second occurrence");
    assert!(state
        .active_sequence()
        .expect("sequence")
        .author_state_eq_ignoring_revision(&original));
    assert_eq!(
        state.active_sequence().expect("navigation revision").revision,
        original.revision
    );
    assert!(!state.can_undo_action());
    assert_eq!(
        state.selection.audio_scope_occurrences.get(&(original.id, scope_id)),
        Some(&address)
    );
    for rejected in [
        AudioScopeOccurrencePayload { sequence_id: SequenceId::new(), ..expected },
        AudioScopeOccurrencePayload {
            scope_id: AudioProcessingScopeId::new(),
            ..expected
        },
        AudioScopeOccurrencePayload {
            address: AudioComponentAddress {
                edit_id: mondrian_core::AudioComponentEditId::new(),
                ..address
            },
            ..expected
        },
    ] {
        assert!(state
            .dispatch_action(
                ProductAction::Audio(AudioProductAction::SelectScopeOccurrence(rejected))
                    .into_external_action()
            )
            .is_err());
        assert!(state
            .active_sequence()
            .expect("unchanged")
            .author_state_eq_ignoring_revision(&original));
        assert_eq!(
            state.active_sequence().expect("rejection revision").revision,
            original.revision
        );
        assert_eq!(state.selection.audio_scope_occurrences.len(), 1);
        assert!(!state.can_undo_action());
    }
    state.active_sequence_mut_uncommitted().expect("lock fixture").audio_tracks[0].is_locked = true;
    state
        .dispatch_action(
            ProductAction::Audio(AudioProductAction::SelectScopeOccurrence(expected))
                .into_external_action(),
        )
        .expect("read-only navigation on locked Track");
    let locked = InspectorPanelModel::from_app_state(&state, &english);
    let locked_curve = locked.audio_processor_racks[0]
        .scope_input_gain_automation
        .as_ref()
        .expect("locked curve");
    assert!(!locked_curve.is_editable);
    assert!(
        locked_curve.current_author_time.is_ok(),
        "navigation remains readable"
    );
    let mut disabled = audio_automation_curve_control(locked_curve, &english);
    disabled.layout(Rect::new(0.0, 0.0, 320.0, 104.0));
    let mut locked_router = EventRouter::new(disabled.id());
    {
        let mut tree = WidgetTreeView::new(disabled.as_mut());
        for (key, modifiers) in [
            (KeyCode::Tab, Modifiers::none()),
            (KeyCode::A, Modifiers::ctrl()),
            (KeyCode::Delete, Modifiers::none()),
        ] {
            locked_router.route(UiEvent::KeyDown { key, modifiers }, &mut tree, &dispatch);
        }
    }
    assert!(
        actions.borrow().is_empty(),
        "locked curve cannot publish any author edit"
    );
    assert!(!state.can_undo_action());
    state.active_sequence_mut_uncommitted().expect("unlock fixture").audio_tracks[0].is_locked =
        false;
    let refreshed = InspectorPanelModel::from_app_state(&state, &english);
    let model = refreshed.audio_processor_racks[0]
        .scope_input_gain_automation
        .as_ref()
        .expect("current curve");
    assert_eq!(
        model.current_author_time.as_ref().expect("selected coordinate").time,
        TimelineTime::new(9, 1).expect("second origin")
    );
    let mut curve = audio_automation_curve_control(model, &english);
    curve.layout(Rect::new(0.0, 0.0, 320.0, 104.0));
    let mut router = EventRouter::new(curve.id());
    {
        let mut tree = WidgetTreeView::new(curve.as_mut());
        for (key, modifiers) in [
            (KeyCode::Tab, Modifiers::none()),
            (KeyCode::A, Modifiers::ctrl()),
            (KeyCode::Delete, Modifiers::none()),
        ] {
            router.route(UiEvent::KeyDown { key, modifiers }, &mut tree, &dispatch);
        }
    }
    let edits = actions.borrow_mut().drain(..).collect::<Vec<_>>();
    assert!(!edits.is_empty(), "actual curve must publish author edit");
    for edit in edits {
        state.dispatch_action(edit).expect("canonical delete");
    }
    let inspect = inspect_audio_automation(state.active_sequence().expect("sequence"), &target)
        .expect("Scope");
    assert!(inspect.curve().is_none());
    assert_eq!(
        inspect.default_value(),
        -6.0,
        "retain second occurrence, never first's -24"
    );
    let accepted = state.active_sequence().expect("accepted").clone();
    assert!(state.undo_timeline().expect("Undo"));
    assert!(state
        .active_sequence()
        .expect("restored")
        .author_state_eq_ignoring_revision(&original));
    assert!(
        !state.can_undo_action(),
        "navigation must not be in author history"
    );
    assert!(state.redo_timeline().expect("Redo"));
    assert!(state
        .active_sequence()
        .expect("redo")
        .author_state_eq_ignoring_revision(&accepted));
    let directory =
        std::env::temp_dir().join(format!("mondrian-scope-choice-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).expect("directory");
    let project = directory.join("共享实例🙂.mdp");
    state.save_project_file_as(project.clone()).expect("save");
    let mut reopened = AppState::new();
    reopened.open_project_file(project).expect("fresh reopen");
    assert!(reopened
        .active_sequence()
        .expect("reopened")
        .author_state_eq_ignoring_revision(&accepted));
    assert!(
        reopened.selection.audio_scope_occurrences.is_empty(),
        "navigation is Session-only"
    );
    assert!(!reopened.can_undo_action());
    state.clear_selection();
    assert!(state.selection.audio_scope_occurrences.is_empty());
}

#[test]
fn audio_scope_occurrence_view_survives_track_move_but_not_instance_switch() {
    use crate::app::product_action::{
        AudioProductAction, AudioScopeOccurrencePayload, ProductAction,
    };
    use mondrian_core::ExactAutomationKeyframe;
    use mondrian_timeline::{
        apply_audio_automation_edit, AudioAutomationEdit, AudioAutomationEditRequest,
        AudioAutomationTarget, AudioComponentAddress,
    };
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let mut sequence = Sequence::new("Occurrence view identity");
    let track_id = sequence.audio_tracks[0].id;
    let clip = Clip::new(AssetId::new(), TimelineTime::ZERO, TimelineTime::ONE).expect("clip");
    let clip_id = clip.id;
    sequence
        .add_media_audio_clip(track_id, clip, AudioSourceComponentId::primary())
        .expect("audio");
    let scope_id = sequence.audio_tracks[0].clips[0].audio_components[0].processing.scope_id;
    let first = AudioComponentAddress {
        track_id,
        clip_id,
        edit_id: sequence.audio_tracks[0].clips[0].audio_components[0].id,
    };
    let component = mondrian_timeline::audio::AudioComponentEdit::media(
        AudioSourceComponentId::new(),
        scope_id,
    );
    let second = AudioComponentAddress { edit_id: component.id, ..first };
    sequence.audio_tracks[0].clips[0].audio_components.push(component);
    for (time, value) in [
        (TimelineTime::ZERO, -24.0),
        (TimelineTime::new(1, 2).expect("middle"), -6.0),
        (TimelineTime::ONE, -18.0),
    ] {
        apply_audio_automation_edit(
            &mut sequence,
            &AudioAutomationEditRequest {
                target: AudioAutomationTarget::ProcessingScopeInputGain { scope_id },
                edit: AudioAutomationEdit::UpsertKeyframe {
                    keyframe: ExactAutomationKeyframe::linear(time, value),
                },
            },
        )
        .expect("seed curve");
    }
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    state.select_clip_by_id(clip_id).expect("inspect");
    let sequence_id = state.active_sequence().expect("sequence").id;
    state
        .dispatch_action(
            ProductAction::Audio(AudioProductAction::SelectScopeOccurrence(
                AudioScopeOccurrencePayload { sequence_id, scope_id, address: second },
            ))
            .into_external_action(),
        )
        .expect("select second");
    let locale = chinese_localizer();
    let before = InspectorPanelModel::from_app_state(&state, &locale);
    let mut widget = audio_automation_curve_control(
        before.audio_processor_racks[0]
            .scope_input_gain_automation
            .as_ref()
            .expect("curve"),
        &locale,
    );
    widget.layout(Rect::new(0.0, 0.0, 320.0, 104.0));
    let mut router = EventRouter::new(widget.id());
    let actions = RefCell::new(Vec::new());
    let dispatch = |action| actions.borrow_mut().push(action);
    {
        let mut tree = WidgetTreeView::new(widget.as_mut());
        for (key, modifiers) in [
            (KeyCode::Tab, Modifiers::none()),
            (KeyCode::A, Modifiers::ctrl()),
        ] {
            router.route(UiEvent::KeyDown { key, modifiers }, &mut tree, &dispatch);
        }
    }
    let editor = widget
        .as_any()
        .and_then(|any| any.downcast_ref::<mondrian_ui_widgets::CurveEditor>())
        .expect("editor");
    let selected = editor.selected_keyframe_ids();
    assert_eq!(selected.len(), 3);
    let snapshot = editor.view_state().expect("inactive selected view");
    let mut moved = state.active_sequence().expect("sequence").clone();
    let new_track_id = moved.add_audio_track();
    let destination = moved
        .audio_tracks
        .iter()
        .position(|track| track.id == new_track_id)
        .expect("destination");
    assert!(moved.move_clip_to_track_at_time(false, clip_id, destination, TimelineTime::ZERO));
    state.test_set_sequence(Some(moved));
    let after = InspectorPanelModel::from_app_state(&state, &locale);
    let model = after.audio_processor_racks[0]
        .scope_input_gain_automation
        .as_ref()
        .expect("moved curve");
    assert_eq!(
        model.time_context.scope_occurrence,
        Some(AudioComponentAddress { track_id: new_track_id, ..second })
    );
    let mut replacement = audio_automation_curve_control(model, &locale);
    let editor = replacement
        .as_any_mut()
        .and_then(|any| any.downcast_mut::<mondrian_ui_widgets::CurveEditor>())
        .expect("replacement");
    assert!(
        editor.restore_view_state(&snapshot),
        "same occurrence survives Track locator change"
    );
    assert_eq!(editor.selected_keyframe_ids(), selected);
    state
        .dispatch_action(
            ProductAction::Audio(AudioProductAction::SelectScopeOccurrence(
                AudioScopeOccurrencePayload {
                    sequence_id,
                    scope_id,
                    address: AudioComponentAddress { track_id: new_track_id, ..first },
                },
            ))
            .into_external_action(),
        )
        .expect("switch occurrence");
    let switched = InspectorPanelModel::from_app_state(&state, &locale);
    let mut replacement = audio_automation_curve_control(
        switched.audio_processor_racks[0]
            .scope_input_gain_automation
            .as_ref()
            .expect("other occurrence"),
        &locale,
    );
    let editor = replacement
        .as_any_mut()
        .and_then(|any| any.downcast_mut::<mondrian_ui_widgets::CurveEditor>())
        .expect("other editor");
    assert!(
        !editor.restore_view_state(&snapshot),
        "different occurrence must not inherit selection"
    );
    assert!(editor.selected_keyframe_ids().is_empty());
    assert!(actions.borrow().is_empty());
    assert!(!state.can_undo_action());
}

#[test]
fn selected_key_time_keyboard_routes_one_transaction_and_preserves_saved_redo() {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    fn find_curve(widget: &dyn Widget, id: KeyframeId) -> Option<WidgetId> {
        if widget
            .as_any()
            .and_then(|any| any.downcast_ref::<CurveEditor>())
            .is_some_and(|curve| {
                (0..curve.points().len())
                    .any(|index| curve.point_target(index) == Some(CurvePointTarget::Keyframe(id)))
            })
        {
            return Some(widget.id());
        }
        (0..widget.child_count())
            .find_map(|index| widget.child(index).and_then(|child| find_curve(child, id)))
    }
    for mode in [
        InterpolationType::AutoBezier,
        InterpolationType::ContinuousBezier,
    ] {
        let mut sequence = Sequence::new("Selected temporal keys");
        let frame =
            TimelineTime::new(sequence.time_base().num, sequence.time_base().den).expect("frame");
        let mut clip =
            Clip::new_basic_title("Group", "Arial", TimelineTime::ZERO, TimelineTime::ONE)
                .expect("title");
        let clip_id = clip.id;
        let mut ids = Vec::new();
        for count in [5, 6, 24] {
            let key = Keyframe::from_preset(
                frame
                    .checked_scale(TimeScale::new(count, 1).expect("frame count"))
                    .expect("time"),
                PropertyValue::Float(0.5),
                mode,
            );
            ids.push(key.id);
            clip.apply_property_mutation(PropertyMutation::SetKeyframe {
                path: Transform2D::OPACITY_PATH.into(),
                keyframe: key,
            })
            .expect("seed canonical curve");
        }
        sequence.video_tracks[0].add_clip(clip).expect("place");
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        state.select_clip_by_id(clip_id).expect("select");
        let original = state.active_sequence().expect("origin").clone();
        assert!(!state.can_undo_action());
        let models = AppUiPanelModels::from_app_state(&state);
        let mut panel = inspector_panel(&models.inspector, &chinese_localizer());
        let curve_id = find_curve(&panel, ids[0]).expect("actual Inspector curve");
        let mut panel_tree = WidgetTreeView::new(&mut panel);
        let widget = panel_tree.get_mut(curve_id).expect("curve");
        widget.layout(Rect::new(0.0, 0.0, 320.0, 104.0));
        let mut router = EventRouter::new(curve_id);
        let actions = RefCell::new(Vec::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        {
            let mut tree = WidgetTreeView::new(widget);
            for (key, modifiers) in [
                (KeyCode::Tab, Modifiers::none()),
                (KeyCode::A, Modifiers::ctrl()),
                (KeyCode::Right, Modifiers::none()),
            ] {
                router.route(UiEvent::KeyDown { key, modifiers }, &mut tree, &dispatch);
            }
        }
        assert_eq!(actions.borrow().len(), 1, "one closed group author action");
        state
            .dispatch_action(actions.borrow_mut().remove(0))
            .expect("translate adjacent selected keys together");
        let moved = state.active_sequence().expect("moved").clone();
        let bag = moved.find_clip(clip_id).expect("clip").intrinsic_parameter_bag();
        let property = bag.property(Transform2D::OPACITY_PATH).expect("opacity");
        for id in &ids {
            let before = original
                .find_clip(clip_id)
                .expect("clip")
                .intrinsic_parameter_bag()
                .property(Transform2D::OPACITY_PATH)
                .expect("opacity")
                .keyframe_by_id(*id)
                .expect("origin key");
            let after = property.keyframe_by_id(*id).expect("stable shifted key");
            assert_eq!(
                after.time,
                before.time.checked_add(frame).expect("one frame")
            );
            assert_eq!(after.value, before.value);
            assert_eq!(after.temporal_flags, before.temporal_flags);
        }
        property.validate().expect("constrained topology");
        let points = widget
            .as_any()
            .and_then(|any| any.downcast_ref::<CurveEditor>())
            .expect("curve")
            .points()
            .to_vec();
        let generation = state.project_author_generation();
        let history = state.authoring_history().expect("history").diagnostics();
        {
            let mut tree = WidgetTreeView::new(widget);
            router.route(
                UiEvent::KeyDown { key: KeyCode::Right, modifiers: Modifiers::shift() },
                &mut tree,
                &dispatch,
            );
        }
        assert!(
            actions.borrow().is_empty(),
            "one key beyond the owner interval rejects the whole group"
        );
        assert_eq!(
            widget
                .as_any()
                .and_then(|any| any.downcast_ref::<CurveEditor>())
                .expect("curve")
                .points(),
            points
        );
        assert_eq!(state.project_author_generation(), generation);
        assert_eq!(
            state.authoring_history().expect("history").diagnostics(),
            history
        );
        assert!(state.undo_timeline().expect("single undo"));
        assert!(state
            .active_sequence()
            .expect("undone")
            .author_state_eq_ignoring_revision(&original));
        assert!(!state.can_undo_action() && state.can_redo_action());
        let directory = tempfile::tempdir().expect("archives");
        let path = directory.path().join("整组时间🙂.mdp");
        state.save_project_file_as(path.clone()).expect("save undone");
        assert!(state.can_redo_action(), "save cannot consume group redo");
        let mut reopened = AppState::new();
        reopened.open_project_file(path).expect("fresh saved reopen");
        assert!(reopened
            .active_sequence()
            .expect("reopened")
            .author_state_eq_ignoring_revision(&original));
        assert!(!reopened.can_undo_action() && !reopened.can_redo_action());
        assert!(state.redo_timeline().expect("single redo"));
        assert!(state
            .active_sequence()
            .expect("redone")
            .author_state_eq_ignoring_revision(&moved));
    }
}

#[test]
fn selected_audio_key_time_keyboard_preserves_owner_domain_and_saved_redo() {
    use mondrian_core::ExactAutomationKeyframe;
    use mondrian_timeline::{
        apply_audio_automation_edit, inspect_audio_automation, AudioAutomationEdit,
        AudioAutomationEditRequest, AudioAutomationTarget,
    };
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    for scope in [false, true] {
        let mut sequence = Sequence::new("Audio group time");
        let frame =
            TimelineTime::new(sequence.time_base().num, sequence.time_base().den).expect("frame");
        let track_id = sequence.audio_tracks[0].id;
        let clip = Clip::new(
            AssetId::new(),
            TimelineTime::new(3, 1).expect("placement"),
            TimelineTime::ONE,
        )
        .expect("clip");
        let clip_id = clip.id;
        sequence
            .add_media_audio_clip(track_id, clip, AudioSourceComponentId::primary())
            .expect("audio placement");
        let component = &mut sequence.audio_tracks[0].clips[0].audio_components[0];
        component.processing.scope_in = TimelineTime::new(7, 1).expect("Scope origin");
        component.local_time_in = TimelineTime::new(11, 1).expect("Component origin");
        let target = if scope {
            AudioAutomationTarget::ProcessingScopeInputGain {
                scope_id: component.processing.scope_id,
            }
        } else {
            AudioAutomationTarget::ComponentVolume { track_id, clip_id, edit_id: component.id }
        };
        let origin = if scope {
            component.processing.scope_in
        } else {
            component.local_time_in
        };
        let mut ids = Vec::new();
        for (count, value) in [(5, -24.0), (6, -23.0), (24, -18.0)] {
            let keyframe = ExactAutomationKeyframe::linear(
                origin
                    .checked_add(
                        frame
                            .checked_scale(TimeScale::new(count, 1).expect("count"))
                            .expect("offset"),
                    )
                    .expect("owner time"),
                value,
            );
            ids.push(keyframe.id);
            apply_audio_automation_edit(
                &mut sequence,
                &AudioAutomationEditRequest {
                    target: target.clone(),
                    edit: AudioAutomationEdit::UpsertKeyframe { keyframe },
                },
            )
            .expect("seed curve");
        }
        for keyframe_id in &ids {
            apply_audio_automation_edit(
                &mut sequence,
                &AudioAutomationEditRequest {
                    target: target.clone(),
                    edit: AudioAutomationEdit::SetInterpolation {
                        keyframe_id: *keyframe_id,
                        interpolation: if scope {
                            InterpolationType::AutoBezier
                        } else {
                            InterpolationType::ContinuousBezier
                        },
                    },
                },
            )
            .expect("seed constrained mode");
        }
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        state.select_clip_by_id(clip_id).expect("inspect");
        let original = state.active_sequence().expect("original").clone();
        let locale = chinese_localizer();
        let inspector = InspectorPanelModel::from_app_state(&state, &locale);
        let model = if scope {
            inspector.audio_processor_racks[0]
                .scope_input_gain_automation
                .as_ref()
                .expect("Scope curve")
        } else {
            inspector.audio_components[0]
                .volume_automation
                .as_ref()
                .expect("Component curve")
        };
        assert_eq!(model.viewport.range.start, origin);
        assert!(model.current_author_time.is_ok());
        let mut widget = audio_automation_curve_control(model, &locale);
        widget.layout(Rect::new(0.0, 0.0, 320.0, 104.0));
        let mut router = EventRouter::new(widget.id());
        let actions = RefCell::new(Vec::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        {
            let mut tree = WidgetTreeView::new(widget.as_mut());
            for (key, modifiers) in [
                (KeyCode::Tab, Modifiers::none()),
                (KeyCode::A, Modifiers::ctrl()),
                (KeyCode::Right, Modifiers::none()),
            ] {
                router.route(UiEvent::KeyDown { key, modifiers }, &mut tree, &dispatch);
            }
        }
        assert_eq!(actions.borrow().len(), 1, "one complete group intent");
        state
            .dispatch_action(actions.borrow_mut().remove(0))
            .expect("canonical group shift");
        let moved = state.active_sequence().expect("moved").clone();
        let before = inspect_audio_automation(&original, &target).expect("original owner");
        let after = inspect_audio_automation(&moved, &target).expect("shifted owner");
        assert_eq!(before.time_domain(), after.time_domain());
        for (before, after) in before
            .curve()
            .expect("original curve")
            .keyframes
            .iter()
            .zip(&after.curve().expect("moved curve").keyframes)
        {
            assert_eq!(before.id, after.id);
            assert_eq!(
                after.time,
                before.time.checked_add(frame).expect("exact delta")
            );
            assert_eq!(after.value, before.value);
            assert_eq!(after.tangent_mode, before.tangent_mode);
        }
        after.curve().expect("moved curve").validate().expect("constraints");
        let generation = state.project_author_generation();
        let history = state.authoring_history().expect("history").diagnostics();
        {
            let mut tree = WidgetTreeView::new(widget.as_mut());
            router.route(
                UiEvent::KeyDown { key: KeyCode::Right, modifiers: Modifiers::shift() },
                &mut tree,
                &dispatch,
            );
        }
        if scope {
            assert_eq!(
                actions.borrow().len(),
                1,
                "Scope movement beyond the viewport is one group intent"
            );
            state
                .dispatch_action(actions.borrow_mut().remove(0))
                .expect("shared owner author admission");
            let outside =
                inspect_audio_automation(state.active_sequence().expect("outside view"), &target)
                    .expect("shared owner");
            let shift =
                frame.checked_scale(TimeScale::new(5, 1).expect("five frames")).expect("shift");
            for (before, after) in after
                .curve()
                .expect("previous curve")
                .keyframes
                .iter()
                .zip(&outside.curve().expect("outside curve").keyframes)
            {
                assert_eq!(after.id, before.id);
                assert_eq!(
                    after.time,
                    before.time.checked_add(shift).expect("exact shared time")
                );
                assert_eq!(after.value, before.value);
                assert_eq!(after.tangent_mode, before.tangent_mode);
                let editor = widget
                    .as_any()
                    .and_then(|any| any.downcast_ref::<mondrian_ui_widgets::CurveEditor>())
                    .expect("actual shared curve widget");
                let point = editor
                    .points()
                    .iter()
                    .enumerate()
                    .find_map(|(index, point)| {
                        (editor.point_target(index)
                            == Some(mondrian_ui_widgets::CurvePointTarget::Keyframe(after.id)))
                        .then_some(*point)
                    })
                    .expect("moving selected keys retains stable projected identities");
                let elapsed =
                    after.time.checked_sub(model.viewport.range.start).expect("owner offset");
                assert_eq!(
                    point,
                    mondrian_ui_widgets::CurvePoint {
                        x: (elapsed.to_f64() / model.viewport.range.duration.to_f64()) as f32,
                        y: after.value,
                    },
                    "out-of-view key projection must follow canonical owner time"
                );
            }
            assert!(
                outside.curve().expect("curve").keyframes.last().expect("last key").time
                    > model.viewport.range.end().expect("visible end")
            );
            assert_eq!(state.project_author_generation(), generation + 1);
            assert_eq!(
                state
                    .authoring_history()
                    .expect("one additional group")
                    .diagnostics()
                    .undo_entries,
                history.undo_entries + 1
            );
            assert!(state.undo_timeline().expect("Undo shared extension"));
            assert!(state
                .active_sequence()
                .expect("previous group")
                .author_state_eq_ignoring_revision(&moved));
        } else {
            assert!(
                actions.borrow().is_empty(),
                "Component boundary refusal is whole-set"
            );
            assert_eq!(state.project_author_generation(), generation);
            assert_eq!(
                state.authoring_history().expect("history").diagnostics(),
                history
            );
        }
        assert!(state.undo_timeline().expect("one Undo"));
        assert!(state
            .active_sequence()
            .expect("Undo state")
            .author_state_eq_ignoring_revision(&original));
        assert!(!state.can_undo_action() && state.can_redo_action());
        let directory = tempfile::tempdir().expect("archives");
        let path = directory.path().join("音频整组时间🙂.mdp");
        state.save_project_file_as(path.clone()).expect("save undone");
        assert!(state.can_redo_action(), "save retains live Redo");
        let mut reopened = AppState::new();
        reopened.open_project_file(path).expect("fresh reopen");
        assert!(reopened
            .active_sequence()
            .expect("reopened")
            .author_state_eq_ignoring_revision(&original));
        assert!(!reopened.can_undo_action() && !reopened.can_redo_action());
        assert!(state.redo_timeline().expect("one Redo"));
        assert!(state
            .active_sequence()
            .expect("Redo state")
            .author_state_eq_ignoring_revision(&moved));
    }
}

#[test]
fn audio_group_crossing_widget_refuses_invalid_controls_and_keeps_legal_crossing_undoable() {
    use crate::app_ui::audio_automation::{
        project_audio_automation, sequence_automation_viewport, AudioAutomationTimeContext,
    };
    use mondrian_core::ExactAutomationKeyframe;
    use mondrian_timeline::{
        apply_audio_automation_edit, inspect_audio_automation, AudioAutomationEdit,
        AudioAutomationEditRequest, AudioAutomationTarget, AudioChannelStripOwner,
    };
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    for invalid in [true, false] {
        let mut sequence = Sequence::new("Crossing controls");
        let target = AudioAutomationTarget::ChannelFader {
            owner: AudioChannelStripOwner::Track { track_id: sequence.audio_tracks[0].id },
        };
        let mut ids = Vec::new();
        for (num, den, value) in [
            (1, 5, if invalid { 12.0 } else { 0.0 }),
            (6, 25, if invalid { -60.0 } else { -6.0 }),
            (37, 100, if invalid { -60.0 } else { -6.0 }),
        ] {
            let keyframe =
                ExactAutomationKeyframe::linear(TimelineTime::new(num, den).expect("time"), value);
            ids.push(keyframe.id);
            apply_audio_automation_edit(
                &mut sequence,
                &AudioAutomationEditRequest {
                    target: target.clone(),
                    edit: AudioAutomationEdit::UpsertKeyframe { keyframe },
                },
            )
            .expect("seed");
        }
        apply_audio_automation_edit(
            &mut sequence,
            &AudioAutomationEditRequest {
                target: target.clone(),
                edit: AudioAutomationEdit::SetInterpolation {
                    keyframe_id: ids[0],
                    interpolation: InterpolationType::ContinuousBezier,
                },
            },
        )
        .expect("legal original constraint");
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        let original = state.active_sequence().expect("sequence").clone();
        let model = project_audio_automation(
            &original,
            target.clone(),
            sequence_automation_viewport(&original).expect("viewport"),
            AudioAutomationTimeContext::at_sequence_time(&original, TimelineTime::ZERO),
        )
        .expect("actual model");
        let mut widget = audio_automation_curve_control(&model, &chinese_localizer());
        widget.layout(Rect::new(0.0, 0.0, 480.0, 160.0));
        let positions = {
            let curve = widget
                .as_any()
                .and_then(|any| any.downcast_ref::<CurveEditor>())
                .expect("curve");
            model
                .keys
                .iter()
                .filter(|key| key.keyframe.as_ref().is_some_and(|key| ids[..2].contains(&key.id)))
                .map(|key| curve.point_position(key.point))
                .collect::<Vec<_>>()
        };
        assert_eq!(positions.len(), 2);
        let mut router = EventRouter::new(widget.id());
        let actions = RefCell::new(Vec::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        {
            let mut tree = WidgetTreeView::new(widget.as_mut());
            router.route(
                UiEvent::KeyDown { key: KeyCode::Tab, modifiers: Modifiers::none() },
                &mut tree,
                &dispatch,
            );
            for position in positions {
                router.route(
                    UiEvent::MouseDown {
                        position,
                        button: MouseButton::Left,
                        modifiers: Modifiers::shift(),
                    },
                    &mut tree,
                    &dispatch,
                );
                router.route(
                    UiEvent::MouseUp {
                        position,
                        button: MouseButton::Left,
                        modifiers: Modifiers::shift(),
                    },
                    &mut tree,
                    &dispatch,
                );
            }
        }
        let points = {
            let curve = widget
                .as_any()
                .and_then(|any| any.downcast_ref::<CurveEditor>())
                .expect("curve");
            assert_eq!(curve.selected_keyframe_ids(), ids[..2]);
            curve.points().to_vec()
        };
        assert!(actions.borrow().is_empty());
        assert!(router.captured().is_none());
        let generation = state.project_author_generation();
        {
            let mut tree = WidgetTreeView::new(widget.as_mut());
            router.route(
                UiEvent::KeyDown { key: KeyCode::Right, modifiers: Modifiers::shift() },
                &mut tree,
                &dispatch,
            );
        }
        if invalid {
            assert!(
                actions.borrow().is_empty(),
                "illegal new incoming control cannot publish an action"
            );
            let curve = widget
                .as_any()
                .and_then(|any| any.downcast_ref::<CurveEditor>())
                .expect("curve");
            assert_eq!(curve.points(), points);
            assert_eq!(curve.selected_keyframe_ids(), ids[..2]);
            assert_eq!(state.project_author_generation(), generation);
            assert!(!state.can_undo_action());
            assert!(state
                .active_sequence()
                .expect("unchanged")
                .author_state_eq_ignoring_revision(&original));
        } else {
            assert_eq!(actions.borrow().len(), 1);
            state.dispatch_action(actions.borrow_mut().remove(0)).expect("legal crossing");
            assert_eq!(state.project_author_generation(), generation + 1);
            let moved = state.active_sequence().expect("moved").clone();
            let curve = inspect_audio_automation(&moved, &target)
                .expect("owner")
                .curve()
                .expect("curve")
                .clone();
            assert_eq!(
                curve.keyframes.iter().map(|key| key.id).collect::<Vec<_>>(),
                [ids[2], ids[0], ids[1]]
            );
            assert_eq!(
                curve.keyframes[1].time,
                TimelineTime::new(2, 5).expect("shifted first")
            );
            assert!(
                curve.keyframes[1].in_handle.is_some(),
                "new opposite handle admitted"
            );
            assert!(state.undo_timeline().expect("single Undo"));
            assert!(!state.can_undo_action() && state.can_redo_action());
            assert!(state
                .active_sequence()
                .expect("undone")
                .author_state_eq_ignoring_revision(&original));
            let directory = tempfile::tempdir().expect("archives");
            let path = directory.path().join("跨键控制🙂.mdp");
            state.save_project_file_as(path.clone()).expect("save undone");
            assert!(state.can_redo_action());
            let mut reopened = AppState::new();
            reopened.open_project_file(path).expect("fresh reopen");
            assert!(reopened
                .active_sequence()
                .expect("reopened")
                .author_state_eq_ignoring_revision(&original));
            assert!(!reopened.can_undo_action() && !reopened.can_redo_action());
            assert!(state.redo_timeline().expect("single Redo"));
            assert!(state
                .active_sequence()
                .expect("redone")
                .author_state_eq_ignoring_revision(&moved));
        }
    }
}

#[test]
fn group_value_keyboard_commits_once_and_roundtrips_both_history_states() {
    use crate::app_ui::audio_automation::{
        project_audio_automation, sequence_automation_viewport, AudioAutomationTimeContext,
    };
    use mondrian_core::ExactAutomationKeyframe;
    use mondrian_timeline::{
        apply_audio_automation_edit, inspect_audio_automation, AudioAutomationEdit,
        AudioAutomationEditRequest, AudioAutomationTarget, AudioChannelStripOwner,
    };
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    fn find_curve(widget: &dyn Widget, ids: &[KeyframeId]) -> Option<WidgetId> {
        if widget
            .as_any()
            .and_then(|any| any.downcast_ref::<CurveEditor>())
            .is_some_and(|curve| {
                let actual = (0..curve.points().len())
                    .filter_map(|index| match curve.point_target(index) {
                        Some(CurvePointTarget::Keyframe(id)) => Some(id),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                actual == ids
            })
        {
            return Some(widget.id());
        }
        (0..widget.child_count())
            .find_map(|index| widget.child(index).and_then(|child| find_curve(child, ids)))
    }
    fn values(
        sequence: &Sequence,
        clip_id: Option<ClipId>,
        audio: Option<&AudioAutomationTarget>,
    ) -> Vec<(KeyframeId, TimelineTime, f64)> {
        if let Some(target) = audio {
            inspect_audio_automation(sequence, target)
                .expect("audio owner")
                .curve()
                .expect("audio curve")
                .keyframes
                .iter()
                .map(|key| (key.id, key.time, key.value))
                .collect()
        } else {
            let bag = sequence
                .find_clip(clip_id.expect("visual owner"))
                .expect("Clip")
                .intrinsic_parameter_bag();
            bag.property(Transform2D::OPACITY_PATH)
                .expect("opacity")
                .channel(0)
                .expect("channel")
                .keyframes()
                .iter()
                .map(|key| (key.id, key.time, key.value.projection()))
                .collect()
        }
    }
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    for audio in [false, true] {
        for mode in [
            InterpolationType::AutoBezier,
            InterpolationType::ContinuousBezier,
        ] {
            let mut sequence = Sequence::new("Group value keyboard");
            let mut ids = Vec::new();
            let (clip_id, target) = if audio {
                let target = AudioAutomationTarget::ChannelFader {
                    owner: AudioChannelStripOwner::Track { track_id: sequence.audio_tracks[0].id },
                };
                for (time, value) in [
                    (1, -6.0),
                    (3, mondrian_timeline::audio::AUDIO_GAIN_DB_MAX - 0.1),
                ] {
                    let keyframe = ExactAutomationKeyframe::linear(
                        TimelineTime::new(time, 4).expect("exact time"),
                        value,
                    );
                    ids.push(keyframe.id);
                    apply_audio_automation_edit(
                        &mut sequence,
                        &AudioAutomationEditRequest {
                            target: target.clone(),
                            edit: AudioAutomationEdit::UpsertKeyframe { keyframe },
                        },
                    )
                    .expect("seed audio");
                }
                for id in &ids {
                    apply_audio_automation_edit(
                        &mut sequence,
                        &AudioAutomationEditRequest {
                            target: target.clone(),
                            edit: AudioAutomationEdit::SetInterpolation {
                                keyframe_id: *id,
                                interpolation: mode,
                            },
                        },
                    )
                    .expect("audio mode");
                }
                (None, Some(target))
            } else {
                let mut clip = Clip::new_basic_title(
                    "Group values",
                    "Arial",
                    TimelineTime::ZERO,
                    TimelineTime::ONE,
                )
                .expect("title");
                let clip_id = clip.id;
                for (time, value) in [(1, 0.2), (3, 0.98)] {
                    let keyframe = Keyframe::linear(
                        TimelineTime::new(time, 4).expect("exact time"),
                        PropertyValue::Float(value),
                    );
                    ids.push(keyframe.id);
                    clip.apply_property_mutation(PropertyMutation::SetKeyframe {
                        path: Transform2D::OPACITY_PATH.into(),
                        keyframe,
                    })
                    .expect("seed visual");
                }
                for time in [1, 3] {
                    clip.apply_property_mutation(PropertyMutation::UpdateKeyframeInterpolation {
                        path: Transform2D::OPACITY_PATH.into(),
                        time: TimelineTime::new(time, 4).expect("time"),
                        interpolation: mode,
                    })
                    .expect("visual mode");
                }
                sequence.video_tracks[0].add_clip(clip).expect("place title");
                (Some(clip_id), None)
            };
            let mut state = AppState::new();
            state.test_set_sequence(Some(sequence));
            if let Some(id) = clip_id {
                state.select_clip_by_id(id).expect("select Clip");
            }
            let original = state.active_sequence().expect("origin").clone();
            let original_values = values(&original, clip_id, target.as_ref());
            let mut widget: Box<dyn Widget> = if let Some(target) = &target {
                let model = project_audio_automation(
                    &original,
                    target.clone(),
                    sequence_automation_viewport(&original).expect("viewport"),
                    AudioAutomationTimeContext::at_sequence_time(&original, TimelineTime::ZERO),
                )
                .expect("audio model");
                audio_automation_curve_control(&model, &chinese_localizer())
            } else {
                let models = AppUiPanelModels::from_app_state(&state);
                Box::new(inspector_panel(&models.inspector, &chinese_localizer()))
            };
            let curve_id = find_curve(widget.as_ref(), &ids).expect("actual product curve");
            let mut panel_tree = WidgetTreeView::new(widget.as_mut());
            let curve = panel_tree.get_mut(curve_id).expect("curve");
            curve.layout(Rect::new(0.0, 0.0, 480.0, 160.0));
            let mut router = EventRouter::new(curve_id);
            let actions = RefCell::new(Vec::new());
            let dispatch = |action| actions.borrow_mut().push(action);
            {
                let mut tree = WidgetTreeView::new(curve);
                router.route(
                    UiEvent::KeyDown { key: KeyCode::Tab, modifiers: Modifiers::none() },
                    &mut tree,
                    &dispatch,
                );
                router.route(
                    UiEvent::KeyDown { key: KeyCode::A, modifiers: Modifiers::ctrl() },
                    &mut tree,
                    &dispatch,
                );
            }
            let editor = curve
                .as_any()
                .and_then(|any| any.downcast_ref::<CurveEditor>())
                .expect("curve editor");
            assert_eq!(editor.selected_keyframe_ids(), ids);
            let generation = state.project_author_generation();
            {
                let mut tree = WidgetTreeView::new(curve);
                router.route(
                    UiEvent::KeyDown { key: KeyCode::Up, modifiers: Modifiers::shift() },
                    &mut tree,
                    &dispatch,
                );
            }
            assert_eq!(actions.borrow().len(), 1, "one group intent");
            state.dispatch_action(actions.borrow_mut().remove(0)).expect("author group");
            assert_eq!(state.project_author_generation(), generation + 1);
            if let Some(clip_id) = clip_id {
                assert_eq!(
                    state
                        .selected_animation_keyframes_for_clip(clip_id)
                        .iter()
                        .map(|selection| selection.keyframe_id)
                        .collect::<std::collections::BTreeSet<_>>(),
                    ids.iter().copied().collect(),
                    "committed value batch retains the complete visual selection"
                );
            }
            let moved = state.active_sequence().expect("moved").clone();
            let moved_values = values(&moved, clip_id, target.as_ref());
            let upper = if audio {
                mondrian_timeline::audio::AUDIO_GAIN_DB_MAX
            } else {
                1.0
            };
            assert_eq!(moved_values[1].2, upper, "group stops at shared boundary");
            let displacement = upper - original_values[1].2;
            assert!((moved_values[0].2 - original_values[0].2 - displacement).abs() < 1e-12);
            for (old, new) in original_values.iter().zip(&moved_values) {
                assert_eq!(old.0, new.0);
                assert_eq!(old.1, new.1);
            }
            assert_eq!(
                curve
                    .as_any()
                    .and_then(|any| any.downcast_ref::<CurveEditor>())
                    .expect("editor")
                    .selected_keyframe_ids(),
                ids
            );
            let unchanged_generation = state.project_author_generation();
            {
                let mut tree = WidgetTreeView::new(curve);
                router.route(
                    UiEvent::KeyDown { key: KeyCode::Up, modifiers: Modifiers::shift() },
                    &mut tree,
                    &dispatch,
                );
            }
            assert!(
                actions.borrow().is_empty(),
                "boundary no-op cannot emit an unexecuted action"
            );
            assert_eq!(state.project_author_generation(), unchanged_generation);
            assert!(state
                .active_sequence()
                .expect("no-op")
                .author_state_eq_ignoring_revision(&moved));
            assert!(state.undo_timeline().expect("single group Undo"));
            assert!(!state.can_undo_action() && state.can_redo_action());
            assert!(state
                .active_sequence()
                .expect("undone")
                .author_state_eq_ignoring_revision(&original));
            let directory = tempfile::tempdir().expect("archives");
            let undone_path = directory.path().join("共同数值撤销🙂.mdp");
            state.save_project_file_as(undone_path.clone()).expect("save origin");
            assert!(state.can_redo_action());
            {
                let mut reopened = AppState::new();
                reopened.open_project_file(undone_path).expect("fresh origin reopen");
                assert!(reopened
                    .active_sequence()
                    .expect("origin")
                    .author_state_eq_ignoring_revision(&original));
                assert!(!reopened.can_undo_action() && !reopened.can_redo_action());
            }
            assert!(state.redo_timeline().expect("single group Redo"));
            assert!(state
                .active_sequence()
                .expect("redone")
                .author_state_eq_ignoring_revision(&moved));
            let edited_path = directory.path().join("共同数值重做🙂.mdp");
            state.save_project_file_as(edited_path.clone()).expect("save group");
            let mut reopened = AppState::new();
            reopened.open_project_file(edited_path).expect("fresh group reopen");
            assert!(reopened
                .active_sequence()
                .expect("group")
                .author_state_eq_ignoring_revision(&moved));
            assert_eq!(
                values(
                    reopened.active_sequence().expect("reopened"),
                    clip_id,
                    target.as_ref()
                ),
                moved_values
            );
            assert!(!reopened.can_undo_action() && !reopened.can_redo_action());
        }
    }
}

#[test]
fn group_interpolation_menu_commits_once_and_roundtrips_both_history_states() {
    use crate::app_ui::audio_automation::{
        project_audio_automation, sequence_automation_viewport, AudioAutomationTimeContext,
    };
    use mondrian_core::ExactAutomationKeyframe;
    use mondrian_timeline::{
        apply_audio_automation_edit, inspect_audio_automation, AudioAutomationEdit,
        AudioAutomationEditRequest, AudioAutomationTarget, AudioChannelStripOwner,
    };
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    fn find_curve(widget: &dyn Widget, ids: &[KeyframeId]) -> Option<WidgetId> {
        if widget
            .as_any()
            .and_then(|any| any.downcast_ref::<CurveEditor>())
            .is_some_and(|curve| {
                (0..curve.points().len())
                    .filter_map(|index| match curve.point_target(index) {
                        Some(CurvePointTarget::Keyframe(id)) => Some(id),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    == ids
            })
        {
            return Some(widget.id());
        }
        (0..widget.child_count())
            .find_map(|index| widget.child(index).and_then(|child| find_curve(child, ids)))
    }
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    for audio in [false, true] {
        for mode in [
            InterpolationType::AutoBezier,
            InterpolationType::ContinuousBezier,
        ] {
            let mut sequence = Sequence::new("Group interpolation menu");
            let mut ids = Vec::new();
            let (clip_id, target) = if audio {
                let target = AudioAutomationTarget::ChannelFader {
                    owner: AudioChannelStripOwner::Track { track_id: sequence.audio_tracks[0].id },
                };
                for (time, value) in [(1, -6.0), (3, -3.0)] {
                    let keyframe = ExactAutomationKeyframe::linear(
                        TimelineTime::new(time, 4).expect("time"),
                        value,
                    );
                    ids.push(keyframe.id);
                    apply_audio_automation_edit(
                        &mut sequence,
                        &AudioAutomationEditRequest {
                            target: target.clone(),
                            edit: AudioAutomationEdit::UpsertKeyframe { keyframe },
                        },
                    )
                    .expect("seed");
                }
                apply_audio_automation_edit(
                    &mut sequence,
                    &AudioAutomationEditRequest {
                        target: target.clone(),
                        edit: AudioAutomationEdit::SetInterpolation {
                            keyframe_id: ids[0],
                            interpolation: InterpolationType::Hold,
                        },
                    },
                )
                .expect("mixed mode");
                (None, Some(target))
            } else {
                let mut clip = Clip::new_basic_title(
                    "Presets",
                    "Arial",
                    TimelineTime::ZERO,
                    TimelineTime::ONE,
                )
                .expect("title");
                let id = clip.id;
                for (time, value, interpolation) in [
                    (1, 0.2, InterpolationType::Hold),
                    (3, 0.7, InterpolationType::Linear),
                ] {
                    let keyframe = Keyframe::from_preset(
                        TimelineTime::new(time, 4).expect("time"),
                        PropertyValue::Float(value),
                        interpolation,
                    );
                    ids.push(keyframe.id);
                    clip.apply_property_mutation(PropertyMutation::SetKeyframe {
                        path: Transform2D::OPACITY_PATH.into(),
                        keyframe,
                    })
                    .expect("seed");
                }
                sequence.video_tracks[0].add_clip(clip).expect("place");
                (Some(id), None)
            };
            let mut state = AppState::new();
            state.test_set_sequence(Some(sequence));
            if let Some(id) = clip_id {
                state.select_clip_by_id(id).expect("select");
            }
            let original = state.active_sequence().expect("origin").clone();
            let mut widget: Box<dyn Widget> = if let Some(target) = &target {
                let model = project_audio_automation(
                    &original,
                    target.clone(),
                    sequence_automation_viewport(&original).expect("viewport"),
                    AudioAutomationTimeContext::at_sequence_time(&original, TimelineTime::ZERO),
                )
                .expect("model");
                audio_automation_curve_control(&model, &chinese_localizer())
            } else {
                let models = AppUiPanelModels::from_app_state(&state);
                Box::new(inspector_panel(&models.inspector, &chinese_localizer()))
            };
            let curve_id = find_curve(widget.as_ref(), &ids).expect("actual product curve");
            let mut panel_tree = WidgetTreeView::new(widget.as_mut());
            let curve = panel_tree.get_mut(curve_id).expect("curve");
            curve.layout(Rect::new(0.0, 0.0, 480.0, 160.0));
            let actions = RefCell::new(Vec::new());
            let dispatch = |action| actions.borrow_mut().push(action);
            let mut router = EventRouter::new(curve_id);
            let generation = state.project_author_generation();
            {
                let mut tree = WidgetTreeView::new(curve);
                for event in [
                    UiEvent::KeyDown { key: KeyCode::Tab, modifiers: Modifiers::none() },
                    UiEvent::KeyDown { key: KeyCode::A, modifiers: Modifiers::ctrl() },
                    UiEvent::KeyDown { key: KeyCode::F10, modifiers: Modifiers::shift() },
                ] {
                    router.route(event, &mut tree, &dispatch);
                }
                assert!(
                    actions.borrow().is_empty(),
                    "opening a menu is not an author edit"
                );
                let choice = if mode == InterpolationType::AutoBezier {
                    3
                } else {
                    4
                };
                for _ in 0..choice {
                    router.route(
                        UiEvent::KeyDown { key: KeyCode::Down, modifiers: Modifiers::none() },
                        &mut tree,
                        &dispatch,
                    );
                }
                router.route(
                    UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
                    &mut tree,
                    &dispatch,
                );
            }
            assert_eq!(actions.borrow().len(), 1, "one complete selection request");
            let action = actions.borrow_mut().remove(0);
            for lock_owner in [true, false] {
                let mut refused_sequence = original.clone();
                if lock_owner {
                    if audio {
                        refused_sequence.audio_tracks[0].is_locked = true;
                    } else {
                        refused_sequence.video_tracks[0].is_locked = true;
                    }
                } else if let Some(target) = &target {
                    apply_audio_automation_edit(
                        &mut refused_sequence,
                        &AudioAutomationEditRequest {
                            target: target.clone(),
                            edit: AudioAutomationEdit::RemoveKeyframe { keyframe_id: ids[1] },
                        },
                    )
                    .expect("late key removal");
                } else {
                    refused_sequence.video_tracks[0].clips[0]
                        .apply_property_mutation(PropertyMutation::RemoveKeyframe {
                            path: Transform2D::OPACITY_PATH.into(),
                            time: TimelineTime::new(3, 4).expect("time"),
                        })
                        .expect("late key removal");
                }
                let before_refusal = refused_sequence.clone();
                let mut refused = AppState::new();
                refused.test_set_sequence(Some(refused_sequence));
                if let Some(id) = clip_id {
                    refused.select_clip_by_id(id).expect("select refused owner");
                }
                let refused_generation = refused.project_author_generation();
                assert!(
                    refused.dispatch_action(action.clone()).is_err(),
                    "late lock or missing key refuses entire menu intent"
                );
                assert_eq!(refused.project_author_generation(), refused_generation);
                assert!(refused
                    .active_sequence()
                    .expect("refused")
                    .author_state_eq_ignoring_revision(&before_refusal));
                assert!(!refused.can_undo_action() && !refused.can_redo_action());
            }
            state.dispatch_action(action).expect("publish preset");
            assert_eq!(state.project_author_generation(), generation + 1);
            if let Some(clip_id) = clip_id {
                assert_eq!(
                    state
                        .selected_animation_keyframes_for_clip(clip_id)
                        .iter()
                        .map(|selection| selection.keyframe_id)
                        .collect::<std::collections::BTreeSet<_>>(),
                    ids.iter().copied().collect(),
                    "committed interpolation batch retains the complete visual selection"
                );
            }
            assert_eq!(
                curve
                    .as_any()
                    .and_then(|any| any.downcast_ref::<CurveEditor>())
                    .expect("editor")
                    .selected_keyframe_ids(),
                ids
            );
            let edited = state.active_sequence().expect("edited").clone();
            if let Some(target) = &target {
                let old = inspect_audio_automation(&original, target).expect("before");
                let new = inspect_audio_automation(&edited, target).expect("after");
                for (old, new) in old
                    .curve()
                    .expect("oldcurve")
                    .keyframes
                    .iter()
                    .zip(&new.curve().expect("newcurve").keyframes)
                {
                    assert_eq!(new.id, old.id);
                    assert_eq!(new.time, old.time);
                    assert_eq!(new.value.to_bits(), old.value.to_bits());
                    assert_eq!(
                        crate::app_ui::audio_automation::audio_keyframe_interpolation(new),
                        mode
                    );
                }
                let model = project_audio_automation(
                    &edited,
                    target.clone(),
                    sequence_automation_viewport(&edited).expect("viewport"),
                    AudioAutomationTimeContext::at_sequence_time(&edited, TimelineTime::ZERO),
                )
                .expect("refreshed model");
                assert!(
                    crate::app_ui::audio_automation::audio_automation_interpolations_action(
                        &model, &ids, mode
                    )
                    .is_none(),
                    "current complete preset cannot emit a no-op action"
                );
            } else {
                let old = original
                    .find_clip(clip_id.expect("owner"))
                    .expect("clip")
                    .intrinsic_parameter_bag();
                let new = edited
                    .find_clip(clip_id.expect("owner"))
                    .expect("clip")
                    .intrinsic_parameter_bag();
                let old = old.property(Transform2D::OPACITY_PATH).expect("before");
                let new = new.property(Transform2D::OPACITY_PATH).expect("after");
                for (old, new) in old
                    .channel(0)
                    .expect("channel")
                    .keyframes()
                    .iter()
                    .zip(new.channel(0).expect("channel").keyframes())
                {
                    assert_eq!(new.id, old.id);
                    assert_eq!(new.time, old.time);
                    assert_eq!(new.value, old.value);
                    assert_eq!(
                        mondrian_core::automation::interpolation_mode_from_keyframe(
                            new.interp_in,
                            new.interp_out,
                            new.temporal_flags
                        ),
                        mode
                    );
                }
            }
            assert!(state.undo_timeline().expect("one Undo"));
            assert!(!state.can_undo_action() && state.can_redo_action());
            assert!(state
                .active_sequence()
                .expect("undone")
                .author_state_eq_ignoring_revision(&original));
            let directory = tempfile::tempdir().expect("archives");
            let undone_path = directory.path().join("整组选区撤销🙂.mdp");
            state.save_project_file_as(undone_path.clone()).expect("save undone");
            assert!(state.can_redo_action());
            {
                let mut reopened = AppState::new();
                reopened.open_project_file(undone_path).expect("fresh undone");
                assert!(reopened
                    .active_sequence()
                    .expect("reopen")
                    .author_state_eq_ignoring_revision(&original));
                assert!(!reopened.can_undo_action() && !reopened.can_redo_action());
            }
            assert!(state.redo_timeline().expect("one Redo"));
            assert!(state
                .active_sequence()
                .expect("redone")
                .author_state_eq_ignoring_revision(&edited));
            let path = directory.path().join("整组选区重做🙂.mdp");
            state.save_project_file_as(path.clone()).expect("save edited");
            let mut reopened = AppState::new();
            reopened.open_project_file(path).expect("fresh edited");
            assert!(reopened
                .active_sequence()
                .expect("reopen")
                .author_state_eq_ignoring_revision(&edited));
            assert!(!reopened.can_undo_action() && !reopened.can_redo_action());
        }
    }
}

#[derive(Default)]
struct OwnedPanelStatusPaintEncoder {
    texts: Vec<String>,
    positions: Vec<Point>,
}

impl mondrian_ui_core::DrawCommandEncoder for OwnedPanelStatusPaintEncoder {
    fn push_clip(&mut self, _bounds: Rect) {}
    fn pop_clip(&mut self) {}
    fn draw_rect(&mut self, _bounds: Rect, _color: Color, _corner_radius: f32) {}
    fn draw_line(&mut self, _start: Point, _end: Point, _width: f32, _color: Color) {}
    fn draw_text(&mut self, text: &str, _size: f32, position: Point, _color: Color) {
        self.texts.push(text.to_owned());
        self.positions.push(position);
    }
    fn push_translate(&mut self, _offset: glam::Vec2) {}
    fn pop_transform(&mut self) {}
}

pub(super) fn owned_panel_status_painted_text(widget: &mut dyn Widget) -> Vec<String> {
    panel_text_in_bounds(widget, Rect::new(0.0, 0.0, 720.0, 420.0))
}

fn panel_text_in_bounds(widget: &mut dyn Widget, bounds: Rect) -> Vec<String> {
    widget.layout(bounds);
    let theme = mondrian_ui_theme::ThemePreset::Dark.build();
    let mut encoder = OwnedPanelStatusPaintEncoder::default();
    widget.paint(&mut PaintContext {
        pixels_per_point: 1.0,
        encoder: &mut encoder,
        theme: &theme,
        clip_rect: bounds,
    });
    encoder.texts
}

fn assert_owned_panel_status_painted(widget: &mut dyn Widget, message: &str) {
    let painted = owned_panel_status_painted_text(widget);
    let (title, description) = message.split_once('\n').expect("title and guidance");
    assert!(
        painted.iter().any(|text| text == title),
        "actual title {title:?} missing from {painted:?}"
    );
    assert!(
        painted.iter().any(|text| text == description),
        "actual guidance {description:?} missing from {painted:?}"
    );
}

#[test]
fn owned_panel_status_no_sequence_and_inspector_empty_use_current_locale_in_actual_paint() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let state = AppState::new();
    let models = AppUiPanelModels::from_app_state(&state);
    assert!(models.timeline.tracks.is_empty());
    for locale in [AppUiLocale::EnUs, AppUiLocale::ZhCn, AppUiLocale::Pseudo] {
        let localizer = Localizer::new(locale).expect("catalog");
        let timeline_message = localizer.text("timeline-empty-no-sequence");
        let inspector_message = localizer.text("inspector-empty-selection");
        match locale {
            AppUiLocale::EnUs => {
                assert_eq!(
                    timeline_message,
                    "No active sequence\nOpen a project or create a sequence to start editing"
                );
                assert_eq!(inspector_message, "No clip selected\nSelect a clip, layer or effect to adjust its parameters here.");
            }
            AppUiLocale::ZhCn => {
                assert_eq!(timeline_message, "未载入序列\n打开项目或创建序列以开始编辑");
                assert_eq!(
                    inspector_message,
                    "未选择剪辑\n选择剪辑、图层或效果后，可在这里调整参数。"
                );
            }
            AppUiLocale::Pack(_) => unreachable!("bundled locales only"),
            AppUiLocale::Pseudo => {
                assert_ne!(timeline_message, "timeline-empty-no-sequence");
                assert_ne!(timeline_message, "未载入序列\n打开项目或创建序列以开始编辑");
                assert_ne!(inspector_message, "inspector-empty-selection");
            }
        }
        let mut timeline = timeline_panel(&models.timeline, &localizer);
        assert!(!timeline.can_focus());
        assert_owned_panel_status_painted(&mut timeline, &timeline_message);
        let mut inspector = inspector_panel(&models.inspector, &localizer);
        assert_eq!(inspector.section_count(), 0);
        assert_owned_panel_status_painted(&mut inspector, &inspector_message);
    }
    assert!(
        !state.can_undo_action(),
        "repainting retained model in another locale never authors an edit"
    );
}

#[test]
fn owned_panel_status_empty_tracks_localizes_real_canvas_and_keeps_track_entrypoints() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut sequence = Sequence::new("User sequence 示例🙂");
    sequence.video_tracks.clear();
    sequence.audio_tracks.clear();
    sequence.audio_program = mondrian_timeline::AudioProgram::for_tracks([]);
    let original = sequence.clone();
    let model = TimelinePanelModel::from_sequence(&sequence, &[], &[]);
    assert!(model.enabled);
    assert!(model.tracks.is_empty());
    for locale in [AppUiLocale::EnUs, AppUiLocale::ZhCn, AppUiLocale::Pseudo] {
        let localizer = Localizer::new(locale).expect("catalog");
        let mut timeline = timeline_panel(&model, &localizer);
        assert!(
            timeline.can_focus(),
            "zero tracks is an editable canvas, not an invalid sequence"
        );
        assert_owned_panel_status_painted(
            &mut timeline,
            &localizer.text("timeline-empty-no-tracks"),
        );
    }
    assert!(sequence.author_state_eq_ignoring_revision(&original));
    assert_eq!(sequence.name, "User sequence 示例🙂");
}

#[test]
fn owned_panel_status_invalid_display_localizes_owned_context_and_preserves_typed_reason() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut sequence = Sequence::new("User invalid display");
    sequence.video_tracks.clear();
    sequence.audio_tracks.clear();
    sequence.audio_program = mondrian_timeline::AudioProgram::for_tracks([]);
    sequence.settings.timeline_display =
        TimelineDisplaySettings::timecode(SmpteCountingMode::DropFrame, 0);
    let error = sequence
        .settings
        .timeline_display_contract()
        .expect_err("25fps cannot count drop-frame");
    let reason = AppMessage::from_error(&error);
    let expected =
        AppMessage::new("timeline-invalid-display").with_message("reason", reason.clone());
    let original = sequence.clone();
    let model = TimelinePanelModel::from_sequence(&sequence, &[], &[]);
    assert!(!model.enabled);
    for locale in [AppUiLocale::EnUs, AppUiLocale::ZhCn, AppUiLocale::Pseudo] {
        let localizer = Localizer::new(locale).expect("catalog");
        let mut timeline = timeline_panel(&model, &localizer);
        assert!(!timeline.can_focus());
        let text = localizer.message(&expected);
        assert!(text.contains(&localizer.message(&reason)));
        assert_owned_panel_status_painted(&mut timeline, &text);
    }
    assert!(sequence.author_state_eq_ignoring_revision(&original));
}

#[test]
fn owned_panel_status_real_locale_projection_does_not_translate_user_clip_or_sequence_content() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut state = AppState::new();
    let sequence_name = "User: No active sequence / 用户🙂";
    let clip_text = "Vendor🙂 未选择剪辑 / No clip selected";
    let mut sequence = Sequence::new(sequence_name);
    let mut clip = Clip::new_basic_title(clip_text, "Arial", TimelineTime::ZERO, TimelineTime::ONE)
        .expect("title");
    clip.label = Some(clip_text.to_owned());
    let clip_id = clip.id;
    sequence.video_tracks[0].add_clip(clip).expect("clip");
    let original = sequence.clone();
    state.test_set_sequence(Some(sequence));
    for locale in [AppUiLocale::EnUs, AppUiLocale::ZhCn, AppUiLocale::Pseudo] {
        let localizer = Localizer::new(locale).expect("catalog");
        let models =
            AppUiPanelModels::from_app_state_with_asset_folder_thumbnails_preview_and_locale(
                &state,
                None,
                None,
                None,
                Some(&localizer),
                LayerCurveChannel::default(),
            );
        let mut timeline = timeline_panel(&models.timeline, &localizer);
        let painted = owned_panel_status_painted_text(&mut timeline);
        assert!(
            painted.iter().any(|text| text == clip_text),
            "clip content is opaque to the locale projector: {painted:?}"
        );
        let sequence = state.active_sequence().expect("sequence");
        assert_eq!(sequence.name, sequence_name);
        assert_eq!(sequence.video_tracks[0].clips[0].id, clip_id);
        assert!(sequence.author_state_eq_ignoring_revision(&original));
    }
    assert!(!state.can_undo_action());
}

#[test]
fn owned_panel_status_nonempty_invalid_display_paints_actionable_reason_over_retained_tracks() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut sequence = Sequence::new("Nonempty invalid display");
    sequence.settings.timeline_display =
        TimelineDisplaySettings::timecode(SmpteCountingMode::DropFrame, 0);
    let error = sequence.settings.timeline_display_contract().expect_err("invalid display");
    let expected = AppMessage::new("timeline-invalid-display")
        .with_message("reason", AppMessage::from_error(&error));
    let model = TimelinePanelModel::from_sequence(&sequence, &[], &[]);
    assert!(
        !model.tracks.is_empty(),
        "the retained tracks must not hide the actionable display failure"
    );
    assert!(!model.enabled);
    for locale in [AppUiLocale::EnUs, AppUiLocale::ZhCn, AppUiLocale::Pseudo] {
        let localizer = Localizer::new(locale).expect("catalog");
        let mut timeline = timeline_panel(&model, &localizer);
        assert_owned_panel_status_painted(&mut timeline, &localizer.message(&expected));
    }
}

#[test]
fn owned_panel_status_valid_nonempty_timeline_does_not_paint_empty_guidance() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut sequence = Sequence::new("Visible valid timeline");
    let mut clip = Clip::new_basic_title(
        "Retained valid clip",
        "Arial",
        TimelineTime::ZERO,
        TimelineTime::new(10, 1).expect("duration"),
    )
    .expect("clip");
    clip.label = Some("Retained valid clip".to_owned());
    sequence.video_tracks[0].add_clip(clip).expect("clip track");
    let model = TimelinePanelModel::from_sequence(&sequence, &[], &[]);
    assert!(model.enabled && !model.tracks.is_empty());
    let mut widget = timeline_panel(&model, &chinese_localizer()).with_empty_message(
        "Empty guidance must stay hidden\nA valid populated canvas is available",
    );
    let painted = owned_panel_status_painted_text(&mut widget);
    assert!(painted.iter().any(|text| text == "Retained valid clip"));
    assert!(!painted.iter().any(|text| text == "Empty guidance must stay hidden"));
}

#[test]
fn owned_panel_status_disabled_nonempty_timeline_without_message_keeps_retained_clip_paint() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut sequence = Sequence::new("Disabled inspection without status");
    let mut clip = Clip::new_basic_title(
        "Retained disabled clip",
        "Arial",
        TimelineTime::ZERO,
        TimelineTime::new(10, 1).expect("duration"),
    )
    .expect("clip");
    clip.label = Some("Retained disabled clip".to_owned());
    sequence.video_tracks[0].add_clip(clip).expect("clip track");
    let model = TimelinePanelModel::from_sequence(&sequence, &[], &[]);
    let mut widget = timeline_panel(&model, &chinese_localizer()).disabled();
    let painted = owned_panel_status_painted_text(&mut widget);
    assert!(painted.iter().any(|text| text == "Retained disabled clip"));
    assert!(!painted.iter().any(|text| text == "序列时间显示设置无效"));
}

fn typed_static_parameter_widget_fixture() -> (
    AppState,
    mondrian_core::ClipId,
    mondrian_core::AudioProcessingScopeId,
) {
    let mut sequence = Sequence::new("Scalar control author lease");
    let track_id = sequence.audio_tracks[0].id;
    let clip = Clip::new(AssetId::new(), TimelineTime::ZERO, TimelineTime::ONE).expect("Clip");
    let clip_id = clip.id;
    sequence
        .add_media_audio_clip(track_id, clip, AudioSourceComponentId::primary())
        .expect("audio Clip");
    let scope_id = sequence.audio_tracks[0].clips[0].audio_components[0].processing.scope_id;
    sequence
        .audio_program
        .processing_scopes
        .iter_mut()
        .find(|scope| scope.id == scope_id)
        .expect("Scope")
        .processors
        .processors
        .push(mondrian_timeline::audio::AudioProcessorInstance::built_in(
            mondrian_timeline::audio::BUILTIN_GAIN_DEFINITION_ID,
            1,
        ));
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    state.select_clip_by_id(clip_id).expect("selected scalar owner");
    (state, clip_id, scope_id)
}

fn typed_static_parameter_widget_for_rack(rack: &AudioProcessorRackModel) -> Box<dyn Widget> {
    let processor = &rack.processors[0];
    let parameter = &processor.parameters[0];
    audio_processor_static_parameter_control(
        rack,
        processor,
        parameter,
        parameter
            .schema
            .numeric
            .as_ref()
            .and_then(|contracts| contracts.first())
            .copied()
            .expect("scalar contract"),
        true,
        &chinese_localizer(),
    )
}

#[test]
fn typed_static_parameter_widget_without_app_lease_is_disabled_and_has_no_author_callbacks() {
    use mondrian_ui_core::tree::WidgetTreeView;
    let (state, clip_id, _) = typed_static_parameter_widget_fixture();
    let sequence = state.active_sequence().expect("Sequence");
    let racks = clip_processing_scope_racks(
        sequence,
        sequence.find_clip(clip_id).expect("Clip"),
        &chinese_localizer(),
        crate::app_ui::audio_automation::AudioAutomationTimeContext::at_sequence_time(
            sequence,
            sequence.playhead,
        ),
        |_| None,
    );
    assert!(
        racks[0].is_editable,
        "Timeline author admission alone is not a concrete control lifetime"
    );
    assert!(racks[0].scalar_author_lease.is_none());
    let mut wrong_source = racks.clone();
    wrong_source[0].source_sequence_id = mondrian_core::SequenceId::new();
    crate::app_ui::audio_processor_rack::bind_audio_scalar_author_lease(&mut wrong_source, &state);
    assert!(
        wrong_source[0].scalar_author_lease.is_none(),
        "a Rack projected from another Sequence cannot be stamped with the current App lease"
    );
    let mut control = typed_static_parameter_widget_for_rack(&racks[0]);
    control.layout(Rect::new(0.0, 0.0, 220.0, 28.0));
    let nodes = mondrian_ui_core::widget::collect_accessibility_nodes(control.as_ref());
    for role in [
        mondrian_ui_core::AccessibilityRole::Slider,
        mondrian_ui_core::AccessibilityRole::TextInput,
    ] {
        let node = nodes
            .iter()
            .find(|node| node.role == role)
            .expect("numeric control remains readable");
        assert!(
            node.state.disabled && !node.state.focusable,
            "missing lease disables both input adapters"
        );
    }
    let actions = RefCell::new(Vec::new());
    let mut router = mondrian_ui_events::EventRouter::new(control.id());
    for event in [
        UiEvent::KeyDown { key: KeyCode::Tab, modifiers: Modifiers::none() },
        UiEvent::KeyDown { key: KeyCode::Right, modifiers: Modifiers::none() },
        UiEvent::MouseDown {
            position: Point::new(40.0, 14.0),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseMove {
            position: Point::new(100.0, 14.0),
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseUp {
            position: Point::new(100.0, 14.0),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::TextInput("-12".to_owned()),
        UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
    ] {
        router.route(
            event,
            &mut WidgetTreeView::new(control.as_mut()),
            &|action| actions.borrow_mut().push(action),
        );
    }
    assert!(actions.borrow().is_empty());
    assert!(router.captured().is_none());
    let fresh = InspectorPanelModel::from_app_state(&state, &chinese_localizer());
    let mut wrong_bound = fresh.audio_processor_racks[0].clone();
    wrong_bound.source_sequence_id = mondrian_core::SequenceId::new();
    let wrong_processor = &wrong_bound.processors[0];
    assert!(crate::app_ui::audio_processor_rack::static_parameter_target(&wrong_bound,wrong_processor,&wrong_processor.parameters[0]).is_none(),"target construction validates the explicit source/lease relation even if a malformed model carries Some lease");
    let valid = typed_static_parameter_widget_for_rack(&fresh.audio_processor_racks[0]);
    assert!(
        mondrian_ui_core::widget::collect_accessibility_nodes(valid.as_ref())
            .iter()
            .filter(|node| matches!(
                node.role,
                mondrian_ui_core::AccessibilityRole::Slider
                    | mondrian_ui_core::AccessibilityRole::TextInput
            ))
            .all(|node| !node.state.disabled && node.state.focusable),
        "same author value in a real App lifetime enables both adapters"
    );
    assert!(!state.can_undo_action());
}

#[test]
fn typed_static_parameter_widget_ambiguous_scope_requires_choice_and_uses_fresh_occurrence() {
    use mondrian_ui_core::tree::WidgetTreeView;
    let (mut state, clip_id, scope_id) = typed_static_parameter_widget_fixture();
    let second_address = {
        let sequence = state.active_sequence_mut_uncommitted().expect("Sequence");
        let track_id = sequence.audio_tracks[0].id;
        let second = mondrian_timeline::audio::AudioComponentEdit::media(
            AudioSourceComponentId::new(),
            scope_id,
        );
        let address =
            mondrian_timeline::AudioComponentAddress { track_id, clip_id, edit_id: second.id };
        sequence.find_clip_mut(clip_id).expect("Clip").audio_components.push(second);
        address
    };
    let model = InspectorPanelModel::from_app_state(&state, &chinese_localizer());
    let rack = &model.audio_processor_racks[0];
    assert!(rack.scalar_author_lease.is_some());
    assert!(
        rack.input_inspection_target.is_none(),
        "two materializations require explicit choice"
    );
    let disabled = typed_static_parameter_widget_for_rack(rack);
    assert!(
        mondrian_ui_core::widget::collect_accessibility_nodes(disabled.as_ref())
            .iter()
            .filter(|node| matches!(
                node.role,
                mondrian_ui_core::AccessibilityRole::Slider
                    | mondrian_ui_core::AccessibilityRole::TextInput
            ))
            .all(|node| node.state.disabled && !node.state.focusable)
    );
    let sequence_id = state.active_sequence().expect("Sequence").id;
    let before = state.active_sequence().expect("before").clone();
    state
        .dispatch_action(
            ProductAction::Audio(
                crate::app::product_action::AudioProductAction::SelectScopeOccurrence(
                    crate::app::product_action::AudioScopeOccurrencePayload {
                        sequence_id,
                        scope_id,
                        address: second_address,
                    },
                ),
            )
            .into_external_action(),
        )
        .expect("explicit navigation choice");
    assert!(
        !state.can_undo_action(),
        "occurrence navigation has no author history"
    );
    let fresh = InspectorPanelModel::from_app_state(&state, &chinese_localizer());
    let mut control = typed_static_parameter_widget_for_rack(&fresh.audio_processor_racks[0]);
    control.layout(Rect::new(0.0, 0.0, 220.0, 28.0));
    let actions = RefCell::new(Vec::new());
    let mut router = mondrian_ui_events::EventRouter::new(control.id());
    for event in [
        UiEvent::KeyDown { key: KeyCode::Tab, modifiers: Modifiers::none() },
        UiEvent::KeyDown { key: KeyCode::Tab, modifiers: Modifiers::none() },
        UiEvent::KeyDown {
            key: KeyCode::A,
            modifiers: crate::app_ui::test_utils::primary_text_modifiers(),
        },
        UiEvent::TextInput("-12.123456789123456".to_owned()),
        UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
    ] {
        router.route(
            event,
            &mut WidgetTreeView::new(control.as_mut()),
            &|action| actions.borrow_mut().push(action),
        );
    }
    assert_eq!(
        actions.borrow().len(),
        1,
        "fresh confirmed input emits one scalar intent"
    );
    let action = actions.borrow_mut().remove(0);
    let Some(crate::app::parameter_gesture::ParameterGestureAction::SetAudioScalar { edit }) =
        crate::app::parameter_gesture::ParameterGestureAction::decode(&action)
            .expect("typed scalar")
    else {
        panic!("Set scalar")
    };
    let crate::app::parameter_gesture::AudioScalarOwner::Parameter { owner, .. } =
        &edit.target.owner
    else {
        panic!("exact processor parameter owner")
    };
    assert_eq!(
        *owner,
        mondrian_audio::AudioProcessorInputInspectionTarget::ProcessingScope {
            scope_id,
            occurrence: second_address
        }
    );
    assert_eq!(edit.value.to_bits(), (-12.123456789123456_f64).to_bits());
    state.dispatch_action(action).expect("canonical scalar confirmation");
    assert_eq!(
        state.authoring_history().expect("history").diagnostics().undo_entries,
        1
    );
    assert!(state.undo_timeline().expect("one Undo"));
    assert!(state
        .active_sequence()
        .expect("restored")
        .author_state_eq_ignoring_revision(&before));
}

#[test]
fn numeric_peer_fallback_second_drag_cancel_restores_current_exact_scalar_origin() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let values = Rc::new(RefCell::new(Vec::<f64>::new()));
    let observed = Rc::clone(&values);
    let mut widget = numeric_slider_input_control_with_hard_range(
        0.12345678901234568_f64,
        0.0,
        1.0,
        -10.0,
        10.0,
        None,
        2,
        true,
        move |value| {
            observed.borrow_mut().push(value);
            Some(Action::ToggleFullscreen)
        },
    );
    widget.layout(Rect::new(0.0, 0.0, 280.0, 28.0));
    let slider = widget.child(0).expect("paired Slider").id();
    let dispatch = |_: Action| {};
    let mut router = EventRouter::new(widget.id());
    for event in [
        UiEvent::MouseDown {
            position: Point::new(100.0, 14.0),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseMove {
            position: Point::new(140.0, 14.0),
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseUp {
            position: Point::new(140.0, 14.0),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
    ] {
        assert_eq!(
            router.route(event, &mut WidgetTreeView::new(widget.as_mut()), &dispatch),
            EventResult::Handled
        );
    }
    let first = *values.borrow().last().expect("first drag callback");
    assert_ne!(first.to_bits(), 0.12345678901234568_f64.to_bits());
    for event in [
        UiEvent::MouseDown {
            position: Point::new(40.0, 14.0),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseMove {
            position: Point::new(70.0, 14.0),
            modifiers: Modifiers::none(),
        },
    ] {
        assert_eq!(
            router.route(event, &mut WidgetTreeView::new(widget.as_mut()), &dispatch),
            EventResult::Handled
        );
        assert_eq!(router.captured(), Some(slider));
    }
    assert_ne!(
        values.borrow().last().expect("second live callback").to_bits(),
        first.to_bits()
    );
    assert_eq!(
        router.route(
            UiEvent::KeyDown { key: KeyCode::Escape, modifiers: Modifiers::none() },
            &mut WidgetTreeView::new(widget.as_mut()),
            &dispatch
        ),
        EventResult::Handled
    );
    assert!(router.captured().is_none());
    assert_eq!(values.borrow().last().expect("Cancel callback").to_bits(), first.to_bits(),
        "non-Parameter callbacks cancel to this drag's exact scalar origin, not construction baseline");
}

#[test]
fn numeric_peer_outside_soft_range_drag_cancel_preserves_exact_entry_baseline() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let baseline = 42.123456789012344_f64;
    let values = Rc::new(RefCell::new(Vec::<f64>::new()));
    let observed = Rc::clone(&values);
    let mut widget = numeric_slider_input_control_with_hard_range(
        baseline,
        0.0,
        1.0,
        -100.0,
        100.0,
        None,
        2,
        true,
        move |value| {
            observed.borrow_mut().push(value);
            Some(Action::ToggleFullscreen)
        },
    );
    widget.layout(Rect::new(0.0, 0.0, 280.0, 28.0));
    let dispatch = |_: Action| {};
    let mut router = EventRouter::new(widget.id());
    let text_value = |widget: &dyn Widget| {
        let Some(mondrian_ui_core::AccessibilityValue::Text(text)) = widget
            .child(1)
            .expect("NumberInput peer")
            .accessibility()
            .expect("peer node")
            .value
        else {
            panic!("numeric Text")
        };
        text.parse::<f64>().expect("exact numeric peer")
    };
    assert_eq!(text_value(widget.as_ref()).to_bits(), baseline.to_bits());
    router.route(
        UiEvent::MouseDown {
            position: Point::new(70.0, 14.0),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        &mut WidgetTreeView::new(widget.as_mut()),
        &dispatch,
    );
    let live = *values.borrow().last().expect("live callback");
    assert!((0.0..=1.0).contains(&live));
    assert_eq!(
        text_value(widget.as_ref()).to_bits(),
        live.to_bits(),
        "peer must show live scalar, not original outside-soft-range value"
    );
    router.route(
        UiEvent::KeyDown { key: KeyCode::Escape, modifiers: Modifiers::none() },
        &mut WidgetTreeView::new(widget.as_mut()),
        &dispatch,
    );
    assert_eq!(
        values.borrow().last().expect("Cancel callback").to_bits(),
        baseline.to_bits()
    );
    assert_eq!(
        text_value(widget.as_ref()).to_bits(),
        baseline.to_bits(),
        "Cancel retains the exact author baseline even beyond slider's soft range"
    );
    assert!(router.captured().is_none());
}

#[test]
fn numeric_accessibility_integer_pair_confirms_exact_values_beyond_float64_precision() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let values = Rc::new(RefCell::new(Vec::<i64>::new()));
    let observed = Rc::clone(&values);
    let initial = 9_007_199_254_740_993_i64;
    let mut widget = numeric_slider_input_control_with_hard_range(
        initial,
        -10_i64,
        10_i64,
        i64::MIN,
        i64::MAX,
        Some(1_i64),
        0,
        true,
        move |value| {
            observed.borrow_mut().push(value);
            None::<Action>
        },
    );
    widget.layout(Rect::new(0.0, 0.0, 280.0, 28.0));
    let slider_value = |widget: &dyn Widget| {
        widget
            .child(0)
            .expect("paired Slider")
            .accessibility()
            .expect("numeric Slider")
            .value
            .expect("declared integer")
    };
    let text_value = |widget: &dyn Widget| {
        let Some(mondrian_ui_core::AccessibilityValue::Text(text)) = widget
            .child(1)
            .expect("NumberInput")
            .accessibility()
            .expect("entry semantics")
            .value
        else {
            panic!("real numeric Text")
        };
        text.parse::<i64>().expect("exact entry")
    };
    assert_eq!(
        slider_value(widget.as_ref()),
        mondrian_ui_core::AccessibilityValue::Integer {
            value: initial,
            min: i64::MIN,
            max: i64::MAX
        }
    );
    assert_eq!(text_value(widget.as_ref()), initial);
    let mut router = EventRouter::new(widget.id());
    let dispatch = |_: Action| {};
    for _ in 0..2 {
        router.route(
            UiEvent::KeyDown { key: KeyCode::Tab, modifiers: Modifiers::none() },
            &mut WidgetTreeView::new(widget.as_mut()),
            &dispatch,
        );
    }
    assert_eq!(router.focused(), Some(widget.child(1).expect("entry").id()));
    for exact in [i64::MIN, i64::MAX] {
        for event in [
            UiEvent::KeyDown {
                key: KeyCode::A,
                modifiers: crate::app_ui::test_utils::primary_text_modifiers(),
            },
            UiEvent::TextInput(exact.to_string()),
        ] {
            router.route(event, &mut WidgetTreeView::new(widget.as_mut()), &dispatch);
        }
        // A live text draft keeps its scalar peer at the admitted baseline.
        let expected_before = values.borrow().last().copied().unwrap_or(initial);
        assert_eq!(
            slider_value(widget.as_ref()),
            mondrian_ui_core::AccessibilityValue::Integer {
                value: expected_before,
                min: i64::MIN,
                max: i64::MAX
            }
        );
        assert_eq!(text_value(widget.as_ref()), exact);
        router.route(
            UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
            &mut WidgetTreeView::new(widget.as_mut()),
            &dispatch,
        );
        assert_eq!(
            slider_value(widget.as_ref()),
            mondrian_ui_core::AccessibilityValue::Integer {
                value: exact,
                min: i64::MIN,
                max: i64::MAX
            }
        );
        assert_eq!(text_value(widget.as_ref()), exact);
    }
    assert_eq!(
        &*values.borrow(),
        &[i64::MIN, i64::MAX],
        "only confirmation emits the two exact UI intents; no author f64 conversion"
    );
}

#[test]
fn numeric_accessibility_disabled_pair_reports_admitted_hard_range_and_real_entry() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let values = Rc::new(RefCell::new(Vec::<f64>::new()));
    let observed = Rc::clone(&values);
    let mut widget = numeric_slider_input_control_with_hard_range(
        1000.0_f64,
        0.0,
        1.0,
        10.0,
        -10.0,
        None,
        2,
        false,
        move |value| {
            observed.borrow_mut().push(value);
            None::<Action>
        },
    );
    widget.layout(Rect::new(0.0, 0.0, 280.0, 28.0));
    for index in [0, 1] {
        let node = widget.child(index).expect("peer").accessibility().expect("numeric semantics");
        assert!(node.state.disabled && !node.state.focusable && !node.state.focused);
    }
    assert_eq!(
        widget
            .child(0)
            .expect("Slider")
            .accessibility()
            .expect("scalar semantics")
            .value,
        Some(mondrian_ui_core::AccessibilityValue::Number { value: 10.0, min: -10.0, max: 10.0 })
    );
    assert_eq!(
        widget.child(1).expect("NumberInput").accessibility().expect("raw Text").value,
        Some(mondrian_ui_core::AccessibilityValue::Text(
            "10.00".to_owned()
        ))
    );
    let mut router = EventRouter::new(widget.id());
    let dispatch = |_: Action| {};
    for event in [
        UiEvent::MouseDown {
            position: Point::new(80.0, 14.0),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::KeyDown { key: KeyCode::Tab, modifiers: Modifiers::none() },
        UiEvent::KeyDown { key: KeyCode::Right, modifiers: Modifiers::none() },
        UiEvent::TextInput("7".to_owned()),
    ] {
        router.route(event, &mut WidgetTreeView::new(widget.as_mut()), &dispatch);
    }
    assert!(router.focused().is_none() && router.captured().is_none());
    assert!(values.borrow().is_empty());
}

#[test]
fn typed_audio_scalar_mixer_missing_or_mismatched_lease_disables_real_numeric_adapters() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let mut state = AppState::new();
    state.test_set_sequence(Some(mondrian_timeline::Sequence::new(
        "Explicit Mixer lease",
    )));
    let localizer = Localizer::new(AppUiLocale::EnUs).expect("catalog");
    let model = AudioMixerPanelModel::from_app_state(&state, &localizer);
    let names = ["mixer-input-trim", "mixer-fader", "mixer-level"]
        .map(|key| format!("{} (dB)", localizer.text(key)));
    for wrong_source in [false, true] {
        let mut missing = model.clone();
        missing.channels.truncate(1);
        let channel = &mut missing.channels[0];
        assert!(channel.is_editable && channel.scalar_author_lease.is_some());
        if wrong_source {
            channel.source_sequence_id = mondrian_core::SequenceId::new();
        } else {
            channel.scalar_author_lease = None;
        }
        for route in &mut channel.outbound_routes {
            assert!(route.scalar_author_lease.is_some());
            if wrong_source {
                route.source_sequence_id = mondrian_core::SequenceId::new();
            } else {
                route.scalar_author_lease = None;
            }
        }
        assert!(crate::app_ui::audio_mixer::input_trim_target(channel).is_none());
        assert!(crate::app_ui::audio_mixer::fader_target(channel).is_none());
        assert!(channel
            .outbound_routes
            .iter()
            .all(|route| crate::app_ui::audio_mixer::route_gain_target(route).is_none()));
        missing.expanded = Some(channel.owner);
        let mut panel = audio_mixer_panel(&missing, &localizer);
        panel.layout(Rect::new(0.0, 0.0, 640.0, 2000.0));
        let nodes = mondrian_ui_core::widget::collect_accessibility_nodes(&panel);
        for name in &names {
            for role in [
                mondrian_ui_core::AccessibilityRole::Slider,
                mondrian_ui_core::AccessibilityRole::TextInput,
            ] {
                let numeric = nodes
                    .iter()
                    .find(|node| node.role == role && node.name.as_deref() == Some(name.as_str()))
                    .expect("actual named numeric adapter");
                assert!(
                    numeric.state.disabled && !numeric.state.focusable,
                    "explicit missing or mismatched projection lifetime disables both adapters"
                );
                assert!(
                    numeric.value.is_some(),
                    "disabled author controls retain a readable admitted value"
                );
            }
        }
    }
    let mut model = model;
    model.expanded = Some(model.channels[0].owner);
    let panel = audio_mixer_panel(&model, &localizer);
    let nodes = mondrian_ui_core::widget::collect_accessibility_nodes(&panel);
    for name in &names {
        for role in [
            mondrian_ui_core::AccessibilityRole::Slider,
            mondrian_ui_core::AccessibilityRole::TextInput,
        ] {
            let numeric = nodes
                .iter()
                .find(|node| node.role == role && node.name.as_deref() == Some(name.as_str()))
                .expect("actual current numeric adapter");
            assert!(
                !numeric.state.disabled && numeric.state.focusable,
                "a genuine current App lease enables both adapters"
            );
        }
    }
    assert!(
        !state.can_undo_action(),
        "projection admission itself cannot mutate author history"
    );
}

mod channel_matrix_editor_tests {
    use super::*;
    use crate::app::product_action::{
        ProductAction, VisualEffectProductAction, VisualEffectSetParameterValuePayload,
    };
    use crate::app::ui_actions::visual_effect_reset_channel_mixer_matrix_action;
    use mondrian_core::automation::{
        Keyframe, ParameterValueWrite, PropertyDescriptor, PropertyHost, PropertyMutation,
    };
    use mondrian_core::effect_data::EffectNode;
    use mondrian_ui_core::tree::WidgetTreeView;
    use mondrian_ui_events::EventRouter;
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};

    type MatrixModel = crate::app_ui::channel_matrix::InspectorChannelMatrixModel;

    fn effect_fixture(effect: EffectNode) -> (AppState, SelectedClipRef, EffectId) {
        let mut sequence = Sequence::new("Color Matrix editor");
        sequence.add_video_track();
        let track_id = sequence.video_tracks[0].id;
        let mut clip = Clip::new(
            AssetId::new(),
            TimelineTime::ZERO,
            TimelineTime::new(5, 1).expect("duration"),
        )
        .expect("valid clip");
        let clip_id = clip.id;
        let effect_id = effect.id;
        clip.add_effect_node(effect);
        sequence.video_tracks[0].add_clip(clip).expect("add clip");
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        state.select_clip_by_id(clip_id).expect("select clip");
        (
            state,
            SelectedClipRef { track_id, is_video_track: true, clip_id },
            effect_id,
        )
    }

    fn channel_mixer_fixture() -> (AppState, SelectedClipRef, EffectId) {
        effect_fixture(mondrian_effects::EffectNodeExt::with_defaults(
            EffectType::ChannelMixer,
        ))
    }

    fn effect_mut(state: &mut AppState, clip_id: ClipId, effect_id: EffectId) -> &mut EffectNode {
        state
            .active_sequence_mut_uncommitted()
            .expect("sequence")
            .find_clip_mut(clip_id)
            .expect("clip")
            .effects
            .iter_mut()
            .find(|effect| effect.id == effect_id)
            .expect("effect")
    }

    fn parameter_address(
        effect: &EffectNode,
        key: &str,
    ) -> mondrian_core::automation::AnimationParameterAddress {
        let parameter_id = effect.effect_type.parameter_id(key).expect("parameter id");
        effect
            .properties
            .unique_address_for_parameter_id(&parameter_id)
            .expect("parameter address")
    }

    fn edit_channel_weight(
        state: &mut AppState,
        clip_id: ClipId,
        effect_id: EffectId,
        key: &str,
        value: f32,
    ) {
        let effect = effect_mut(state, clip_id, effect_id);
        let parameter = parameter_address(effect, key);
        let mutation = effect
            .properties
            .prepare_parameter_write(
                &ParameterValueWrite::Value { parameter, value: PropertyValue::Float(value) },
                TimelineTime::ZERO,
            )
            .expect("prepare weight write")
            .expect("weight write would change");
        effect.apply_property_mutation(mutation).expect("apply weight write");
    }

    fn edit_channel_bool(
        state: &mut AppState,
        clip_id: ClipId,
        effect_id: EffectId,
        key: &str,
        value: bool,
    ) {
        let effect = effect_mut(state, clip_id, effect_id);
        let parameter = parameter_address(effect, key);
        let mutation = effect
            .properties
            .prepare_parameter_write(
                &ParameterValueWrite::Value { parameter, value: PropertyValue::Bool(value) },
                TimelineTime::ZERO,
            )
            .expect("prepare switch write")
            .expect("switch write would change");
        effect.apply_property_mutation(mutation).expect("apply switch write");
    }

    fn key_channel_weight(
        state: &mut AppState,
        clip_id: ClipId,
        effect_id: EffectId,
        key: &str,
        time: TimelineTime,
        value: f32,
    ) {
        let effect = effect_mut(state, clip_id, effect_id);
        let parameter = parameter_address(effect, key);
        let (path, _) = effect.properties.property_by_address(&parameter).expect("weight property");
        let path = path.to_owned();
        effect
            .apply_property_mutation(PropertyMutation::SetKeyframe {
                path,
                keyframe: Keyframe::from_preset(
                    time,
                    PropertyValue::Float(value),
                    mondrian_core::InterpolationType::Linear,
                ),
            })
            .expect("key weight");
    }

    fn projected_matrix(
        state: &AppState,
        localizer: &Localizer,
        effect_id: EffectId,
    ) -> MatrixModel {
        let model = InspectorPanelModel::from_app_state(state, localizer);
        model
            .effects
            .iter()
            .find(|effect| effect.effect_id == effect_id)
            .expect("Channel Mixer effect")
            .channel_matrix
            .clone()
            .expect("Channel Mixer matrix")
    }

    fn cell_name(localizer: &Localizer, row: &str, column: &str) -> String {
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("row", row);
        args.set("column", column);
        localizer.format("inspector-channel-matrix-cell-name", Some(&args))
    }

    fn matrix_cell_nodes<'a>(
        nodes: &'a [mondrian_ui_core::AccessibilityNode],
        localizer: &Localizer,
    ) -> (
        mondrian_ui_core::AccessibilityNode,
        Vec<&'a mondrian_ui_core::AccessibilityNode>,
    ) {
        let title = localizer.text("inspector-channel-matrix-title");
        let group = nodes
            .iter()
            .find(|node| {
                node.role == mondrian_ui_core::AccessibilityRole::Group
                    && node.name.as_deref() == Some(title.as_str())
            })
            .cloned()
            .expect("matrix accessibility group");
        let cells = nodes
            .iter()
            .filter(|node| {
                node.role == mondrian_ui_core::AccessibilityRole::TextInput
                    && node.parent_id == Some(group.widget_id)
            })
            .collect::<Vec<_>>();
        assert_eq!(cells.len(), 12, "one accessible input per matrix cell");
        (group, cells)
    }

    fn widget_bounds_by_id(
        widget: &dyn Widget,
        bounds: &mut HashMap<mondrian_ui_core::types::WidgetId, Rect>,
    ) {
        if let Some(node) = widget.accessibility()
            && let Some(widget_bounds) = widget.accessibility_bounds()
        {
            bounds.insert(node.widget_id, widget_bounds);
        }
        for index in 0..widget.child_count() {
            if let Some(child) = widget.child(index) {
                widget_bounds_by_id(child, bounds);
            }
        }
    }

    #[test]
    fn channel_matrix_inspector_projects_rows_in_weight_order() {
        let localizer = chinese_localizer();
        let (mut state, selection, effect_id) = channel_mixer_fixture();
        let model = InspectorPanelModel::from_app_state(&state, &localizer);
        let effect = model
            .effects
            .iter()
            .find(|effect| effect.effect_id == effect_id)
            .expect("effect model");
        assert_eq!(
            effect.properties.len(),
            14,
            "all twelve scalar weights plus both switches remain Inspector rows"
        );
        let matrix = effect.channel_matrix.as_ref().expect("complete matrix projection");
        let keys = crate::app::channel_mixer_matrix::CHANNEL_MIXER_MATRIX_KEYS;
        let identity = [
            100.0_f32, 0.0, 0.0, 0.0, 0.0, 100.0, 0.0, 0.0, 0.0, 0.0, 100.0, 0.0,
        ];
        assert_eq!(matrix.cells.len(), 12);
        for (index, cell) in matrix.cells.iter().enumerate() {
            assert_eq!(
                cell.address.parameter_id,
                EffectType::ChannelMixer.parameter_id(keys[index]).expect("weight id"),
                "cell {index} addresses {} in def order",
                keys[index]
            );
            assert_eq!(cell.value, identity[index], "cell {index} value");
            assert_eq!(cell.hard_min, -200.0);
            assert_eq!(cell.hard_max, 200.0);
            assert_eq!(cell.step, Some(1.0));
            assert_eq!(cell.decimals, 0);
            let scalar = effect
                .properties
                .iter()
                .find(|property| property.address == cell.address)
                .expect("cell and scalar row share stable address");
            assert_eq!(scalar.value, PropertyValue::Float(cell.value));
            assert_eq!(scalar.hard_min, Some(cell.hard_min));
            assert_eq!(scalar.hard_max, Some(cell.hard_max));
        }
        assert!(!matrix.can_reset_identity);
        // A real placed effect stores `effect.<UUID>.effect.builtin...` paths.
        let placed = state
            .active_sequence()
            .expect("sequence")
            .find_clip(selection.clip_id)
            .expect("clip")
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .expect("placed effect");
        assert!(
            placed
                .properties
                .property(&placed.effect_type.property_path("red_red"))
                .is_none(),
            "placed Effect bags are namespaced and must resolve through parameter ids"
        );
        assert!(placed.properties.iter().any(|(path, _)| {
            path.starts_with(&format!("effect.{effect_id}."))
                && path.ends_with(".channel_mixer.red_red")
        }));

        edit_channel_weight(&mut state, selection.clip_id, effect_id, "green_blue", 25.0);
        edit_channel_bool(&mut state, selection.clip_id, effect_id, "inverse", true);
        edit_channel_bool(&mut state, selection.clip_id, effect_id, "monochrome", true);
        let matrix = projected_matrix(&state, &localizer, effect_id);
        assert_eq!(matrix.cells[6].value, 25.0);
        assert!(matrix.can_reset_identity);
        let model = InspectorPanelModel::from_app_state(&state, &localizer);
        assert_eq!(model.effects[0].properties.len(), 14);
        assert_eq!(
            model.effects[0]
                .properties
                .iter()
                .find(|property| property.address == matrix.cells[6].address)
                .expect("scalar green_blue")
                .value,
            PropertyValue::Float(25.0)
        );

        // Only the inverse switch differs: resetting the twelve weights would
        // be a no-op even though the inverse Bool row differs from its default.
        let (mut inverse_state, inverse_selection, inverse_effect) = channel_mixer_fixture();
        edit_channel_bool(
            &mut inverse_state,
            inverse_selection.clip_id,
            inverse_effect,
            "inverse",
            true,
        );
        assert!(!projected_matrix(&inverse_state, &localizer, inverse_effect).can_reset_identity);

        // An animated weight that evaluates to a value keeps the table current
        // and marks identity reset as available.
        let (mut keyed_state, keyed_selection, keyed_effect) = channel_mixer_fixture();
        key_channel_weight(
            &mut keyed_state,
            keyed_selection.clip_id,
            keyed_effect,
            "green_blue",
            TimelineTime::ZERO,
            17.0,
        );
        let keyed = projected_matrix(&keyed_state, &localizer, keyed_effect);
        assert_eq!(keyed.cells[6].value, 17.0);
        assert!(keyed.can_reset_identity);

        // Non-ChannelMixer effects never project a matrix.
        let (blur_state, _, blur_effect) = effect_fixture(
            mondrian_effects::EffectNodeExt::with_defaults(EffectType::GaussianBlur),
        );
        let blur_model = InspectorPanelModel::from_app_state(&blur_state, &localizer);
        assert!(blur_model
            .effects
            .iter()
            .find(|effect| effect.effect_id == blur_effect)
            .expect("blur effect")
            .channel_matrix
            .is_none());
    }

    #[test]
    fn channel_matrix_projection_checks_weights_without_synthesizing_scalar_properties() {
        let localizer = chinese_localizer();

        // A missing weight hides only the table; every scalar row remains.
        let (mut missing_state, missing_selection, missing_effect) = channel_mixer_fixture();
        {
            let effect = effect_mut(
                &mut missing_state,
                missing_selection.clip_id,
                missing_effect,
            );
            let parameter = parameter_address(effect, "green_blue");
            let (path, _) = effect.properties.property_by_address(&parameter).expect("green_blue");
            let path = path.to_owned();
            assert!(effect.properties.remove_property(&path).is_some());
        }
        let missing_model = InspectorPanelModel::from_app_state(&missing_state, &localizer);
        assert!(missing_model.effects[0].channel_matrix.is_none());
        assert_eq!(missing_model.effects[0].properties.len(), 13);

        // A mistyped weight (Int instead of Float) fails closed without hiding
        // the remaining scalar rows.
        let (mut mistyped_state, mistyped_selection, mistyped_effect) = channel_mixer_fixture();
        {
            let effect = effect_mut(
                &mut mistyped_state,
                mistyped_selection.clip_id,
                mistyped_effect,
            );
            let parameter_id = effect.effect_type.parameter_id("green_blue").expect("weight id");
            let (path, _) = effect
                .properties
                .property_by_address(&parameter_address(effect, "green_blue"))
                .expect("green_blue");
            let path = path.to_owned();
            let mut descriptor = PropertyDescriptor::new(path, "green_blue", PropertyValue::Int(0))
                .with_parameter_id(parameter_id)
                .with_animatable(false);
            descriptor.ui_metadata.group_name = Some("通道混合器".to_owned());
            descriptor.ui_metadata.display_order = Some(6);
            effect
                .properties
                .upsert(mondrian_core::automation::AnimatedProperty::from_descriptor(descriptor));
        }
        let mistyped_model = InspectorPanelModel::from_app_state(&mistyped_state, &localizer);
        assert!(mistyped_model.effects[0].channel_matrix.is_none());
        assert_eq!(mistyped_model.effects[0].properties.len(), 14);

        let mut partial: EffectNode =
            mondrian_effects::EffectNodeExt::with_defaults(EffectType::ChannelMixer);
        let inverse_path = partial.effect_type.property_path("inverse");
        assert!(partial.properties.remove_property(&inverse_path).is_some());
        let partial_json = serde_json::to_value(&partial).expect("partial JSON");
        let restored: EffectNode = serde_json::from_value(partial_json).expect("partial load");
        assert_eq!(restored, partial);
        let (partial_state, _, partial_effect) = effect_fixture(restored);
        let partial_model = InspectorPanelModel::from_app_state(&partial_state, &localizer);
        let partial_projected = partial_model
            .effects
            .iter()
            .find(|effect| effect.effect_id == partial_effect)
            .expect("partial effect");
        assert_eq!(partial_projected.properties.len(), 13);
        let partial_matrix = partial_projected
            .channel_matrix
            .as_ref()
            .expect("partial Channel Mixer still projects a matrix");
        assert_eq!(partial_matrix.cells[0].value, 100.0);
        assert_eq!(partial_matrix.cells[5].value, 100.0);
        assert_eq!(partial_matrix.cells[10].value, 100.0);
        // The twelve authored weights are independent of the missing switch.
        // Projection must not add it or write a second matrix representation.
        let serialized = serde_json::to_value(
            partial_state
                .active_sequence()
                .expect("sequence")
                .find_clip(partial_model.selected_clip.expect("selected clip").clip_id)
                .expect("clip")
                .effects
                .iter()
                .find(|effect| effect.id == partial_effect)
                .expect("placed partial effect"),
        )
        .expect("serialize placed partial effect");
        assert!(serialized["properties"].get("matrix").is_none());
        assert!(serialized.get("matrix").is_none());
    }

    #[test]
    fn channel_matrix_renders_localized_grid_with_scalar_rows_and_accessible_cells() {
        for (locale, width) in [
            (AppUiLocale::ZhCn, 340.0_f32),
            (AppUiLocale::EnUs, 340.0),
            (AppUiLocale::ZhCn, 280.0),
            (AppUiLocale::EnUs, 280.0),
        ] {
            let localizer = Localizer::new(locale).expect("catalog");
            let (mut state, selection, effect_id) = channel_mixer_fixture();
            edit_channel_weight(&mut state, selection.clip_id, effect_id, "green_blue", 25.0);
            let model = InspectorPanelModel::from_app_state(&state, &localizer);
            let mut panel = inspector_panel(&model, &localizer);
            panel.layout(Rect::new(0.0, 0.0, width, 1000.0));
            let nodes = mondrian_ui_core::widget::collect_accessibility_nodes(&panel);
            let (group, cells) = matrix_cell_nodes(&nodes, &localizer);
            assert!(!group.state.disabled);
            assert!(
                !group.state.focusable,
                "the group is structural, not in Tab order"
            );
            assert!(group.focus_order.is_none());

            let row_labels = [
                localizer.text("inspector-channel-matrix-row-red"),
                localizer.text("inspector-channel-matrix-row-green"),
                localizer.text("inspector-channel-matrix-row-blue"),
            ];
            let column_labels = [
                localizer.text("inspector-channel-matrix-column-red"),
                localizer.text("inspector-channel-matrix-column-green"),
                localizer.text("inspector-channel-matrix-column-blue"),
                localizer.text("inspector-channel-matrix-column-offset"),
            ];
            let expected_names = (0..12)
                .map(|index| {
                    cell_name(
                        &localizer,
                        &row_labels[index / 4],
                        &column_labels[index % 4],
                    )
                })
                .collect::<Vec<_>>();
            let names = cells
                .iter()
                .map(|cell| cell.name.clone().expect("cell accessible name"))
                .collect::<Vec<_>>();
            assert_eq!(names, expected_names);
            assert_eq!(
                names.iter().collect::<HashSet<_>>().len(),
                12,
                "matrix cell names must be unique"
            );
            for (index, cell) in cells.iter().enumerate() {
                let expected_value = match index {
                    0 | 5 | 10 => "100",
                    6 => "25",
                    _ => "0",
                };
                assert_eq!(
                    cell.value,
                    Some(mondrian_ui_core::AccessibilityValue::Text(
                        expected_value.to_owned()
                    )),
                    "cell {index} value at {locale:?}"
                );
                assert!(cell.state.focusable && !cell.state.disabled);
                let order = cell.focus_order.expect("focusable cell order");
                if index > 0 {
                    assert_eq!(
                        Some(order),
                        cells[index - 1].focus_order.map(|previous| previous + 1),
                        "cells are consecutively ordered row-major"
                    );
                }
            }

            let reset_label = localizer.text("inspector-channel-matrix-reset-identity");
            let reset = nodes
                .iter()
                .find(|node| {
                    node.role == mondrian_ui_core::AccessibilityRole::Button
                        && node.name.as_deref() == Some(reset_label.as_str())
                })
                .expect("reset button");
            assert!(!reset.state.disabled, "a non-default weight enables reset");
            assert!(
                reset.focus_order.expect("enabled reset order")
                    > cells[11].focus_order.expect("last cell order"),
                "reset follows the twelve cells in Tab order"
            );

            let mut bounds = HashMap::new();
            widget_bounds_by_id(&panel, &mut bounds);
            let group_bounds = bounds[&group.widget_id];
            let cell_bounds = cells.iter().map(|cell| bounds[&cell.widget_id]).collect::<Vec<_>>();
            for row in 0..3 {
                for column in 0..4 {
                    let cell = cell_bounds[row * 4 + column];
                    let minimum_cell_width = if width >= 340.0 { 44.0 } else { 40.0 };
                    assert!(
                        cell.width >= minimum_cell_width,
                        "3-digit cells fit at width {width} ({locale:?}): {cell:?}"
                    );
                    assert!(cell.x >= group_bounds.x);
                    assert!(
                        cell.x + cell.width <= group_bounds.x + group_bounds.width + 0.01,
                        "cells never leave the editor width at {width}"
                    );
                    assert!(cell.y >= group_bounds.y);
                    assert!(cell.y + cell.height <= group_bounds.y + group_bounds.height + 0.01);
                    assert!((cell.y - cell_bounds[row * 4].y).abs() < 0.01);
                    if column > 0 {
                        let previous = cell_bounds[row * 4 + column - 1];
                        assert!((cell.x - (previous.x + previous.width) - 4.0).abs() < 0.01);
                    }
                    if row > 0 {
                        let above = cell_bounds[(row - 1) * 4 + column];
                        assert!((cell.x - above.x).abs() < 0.01);
                        assert!((cell.width - above.width).abs() < 0.01);
                        assert!((cell.y - (above.y + above.height) - 4.0).abs() < 0.01);
                    }
                }
            }
            assert!(
                cell_bounds[0].x - group_bounds.x >= 34.0,
                "row-header lane precedes the first column"
            );

            // The table is a pure additive view: removing only the matrix
            // projection leaves every other accessible control untouched.
            let mut baseline_model = model.clone();
            baseline_model.effects[0].channel_matrix = None;
            let mut baseline_panel = inspector_panel(&baseline_model, &localizer);
            baseline_panel.layout(Rect::new(0.0, 0.0, width, 1000.0));
            let baseline_nodes =
                mondrian_ui_core::widget::collect_accessibility_nodes(&baseline_panel);
            for role in [
                mondrian_ui_core::AccessibilityRole::Label,
                mondrian_ui_core::AccessibilityRole::Button,
                mondrian_ui_core::AccessibilityRole::Checkbox,
                mondrian_ui_core::AccessibilityRole::Slider,
                mondrian_ui_core::AccessibilityRole::TextInput,
                mondrian_ui_core::AccessibilityRole::MultilineTextInput,
                mondrian_ui_core::AccessibilityRole::Menu,
                mondrian_ui_core::AccessibilityRole::MenuItem,
                mondrian_ui_core::AccessibilityRole::ScrollView,
                mondrian_ui_core::AccessibilityRole::Splitter,
                mondrian_ui_core::AccessibilityRole::Timeline,
                mondrian_ui_core::AccessibilityRole::Grid,
                mondrian_ui_core::AccessibilityRole::Canvas,
                mondrian_ui_core::AccessibilityRole::ColorPicker,
                mondrian_ui_core::AccessibilityRole::Group,
            ] {
                let before = baseline_nodes.iter().filter(|node| node.role == role).count();
                let after = nodes.iter().filter(|node| node.role == role).count();
                let expected = match role {
                    mondrian_ui_core::AccessibilityRole::TextInput => before + 12,
                    mondrian_ui_core::AccessibilityRole::Button => before + 1,
                    mondrian_ui_core::AccessibilityRole::Group => before + 1,
                    _ => before,
                };
                assert_eq!(
                    after, expected,
                    "role {role:?} changed unexpectedly at {width}"
                );
            }
            let baseline_sliders = baseline_nodes
                .iter()
                .filter(|node| node.role == mondrian_ui_core::AccessibilityRole::Slider)
                .count();
            assert!(
                baseline_sliders >= 12,
                "the twelve scalar weight sliders stay rendered"
            );
            let baseline_checkboxes = baseline_nodes
                .iter()
                .filter(|node| node.role == mondrian_ui_core::AccessibilityRole::Checkbox)
                .filter_map(|node| node.name.as_deref())
                .collect::<HashSet<_>>();
            for switch in ["monochrome", "inverse"] {
                let label = localizer.parameter_text(
                    &format!("mondrian.effect.builtin.channel_mixer.{switch}.label"),
                    switch,
                );
                assert!(
                    baseline_checkboxes.contains(label.as_str()),
                    "existing {switch} switch stays visible and accessible"
                );
            }
        }
    }

    #[test]
    fn channel_matrix_cells_use_existing_channel_write_and_keyboard_navigation() {
        let localizer = chinese_localizer();
        let (mut state, selection, effect_id) = channel_mixer_fixture();
        edit_channel_weight(&mut state, selection.clip_id, effect_id, "red_blue", 25.0);
        let model = InspectorPanelModel::from_app_state(&state, &localizer);
        let matrix = model.effects[0].channel_matrix.clone().expect("matrix");
        let green_blue_address = matrix.cells[6].address.clone();
        let mut panel = inspector_panel(&model, &localizer);
        panel.layout(Rect::new(0.0, 0.0, 340.0, 1000.0));
        let nodes = mondrian_ui_core::widget::collect_accessibility_nodes(&panel);
        let (_, cells) = matrix_cell_nodes(&nodes, &localizer);
        let cell_ids = cells.iter().map(|cell| cell.widget_id).collect::<Vec<_>>();
        let reset_label = localizer.text("inspector-channel-matrix-reset-identity");
        let reset_id = nodes
            .iter()
            .find(|node| {
                node.role == mondrian_ui_core::AccessibilityRole::Button
                    && node.name.as_deref() == Some(reset_label.as_str())
            })
            .expect("enabled reset button")
            .widget_id;
        let focusables = nodes
            .iter()
            .filter(|node| node.state.focusable)
            .map(|node| node.widget_id)
            .collect::<Vec<_>>();
        let first_cell = focusables
            .iter()
            .position(|id| *id == cell_ids[0])
            .expect("first matrix cell is in the focus order");
        assert!(
            first_cell > 0,
            "effect controls precede the matrix in Tab order"
        );
        let previous_focus = focusables[first_cell - 1];

        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action: Action| actions.borrow_mut().push(action);
        let mut router = EventRouter::new(panel.id());
        router.focus_manager_mut().set_focused_widget(Some(previous_focus), None);
        let mut tree = WidgetTreeView::new(&mut panel);
        assert_eq!(cell_ids.len(), 12);
        for (index, &cell_id) in cell_ids.iter().enumerate() {
            router.route(
                UiEvent::KeyDown { key: KeyCode::Tab, modifiers: Modifiers::none() },
                &mut tree,
                &dispatch,
            );
            assert_eq!(
                router.focused(),
                Some(cell_id),
                "Tab traverses matrix cell {index} in row-major order"
            );
        }
        router.route(
            UiEvent::KeyDown { key: KeyCode::Tab, modifiers: Modifiers::none() },
            &mut tree,
            &dispatch,
        );
        assert_eq!(
            router.focused(),
            Some(reset_id),
            "Tab continues to the reset row"
        );

        // Shift+Tab walks back from reset through cells 11..6 to green_blue.
        for _ in 0..6 {
            router.route(
                UiEvent::KeyDown { key: KeyCode::Tab, modifiers: Modifiers::shift() },
                &mut tree,
                &dispatch,
            );
        }
        assert_eq!(
            router.focused(),
            Some(cell_ids[6]),
            "green_blue cell is focused"
        );
        router.route(
            UiEvent::KeyDown { key: KeyCode::Up, modifiers: Modifiers::none() },
            &mut tree,
            &dispatch,
        );
        assert_eq!(
            actions.borrow().len(),
            1,
            "Up dispatches exactly one cell write"
        );
        let up_action = actions.borrow_mut().remove(0);
        let expected_up =
            ProductAction::VisualEffect(VisualEffectProductAction::SetParameterValue(Box::new(
                VisualEffectSetParameterValuePayload {
                    clip_id: selection.clip_id,
                    effect_id,
                    write: ParameterValueWrite::Channels {
                        parameter: green_blue_address.clone(),
                        channel_values: vec![(0, 1.0)],
                    },
                },
            )));
        assert_eq!(
            ProductAction::decode_external(&up_action).expect("codec"),
            Some(expected_up)
        );
        state.dispatch_action(up_action).expect("apply Up write");

        // Enter commits a typed draft through the same single-channel write.
        router.route(
            UiEvent::KeyDown { key: KeyCode::A, modifiers: Modifiers::primary() },
            &mut tree,
            &dispatch,
        );
        router.route(UiEvent::TextInput("25".to_owned()), &mut tree, &dispatch);
        router.route(
            UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
            &mut tree,
            &dispatch,
        );
        assert_eq!(
            actions.borrow().len(),
            1,
            "Enter dispatches exactly one cell write"
        );
        let enter_action = actions.borrow_mut().remove(0);
        let expected_enter =
            ProductAction::VisualEffect(VisualEffectProductAction::SetParameterValue(Box::new(
                VisualEffectSetParameterValuePayload {
                    clip_id: selection.clip_id,
                    effect_id,
                    write: ParameterValueWrite::Channels {
                        parameter: green_blue_address.clone(),
                        channel_values: vec![(0, 25.0)],
                    },
                },
            )));
        assert_eq!(
            ProductAction::decode_external(&enter_action).expect("codec"),
            Some(expected_enter)
        );
        state.dispatch_action(enter_action).expect("apply Enter write");

        // NumberInput's hard range clamps out-of-range drafts before dispatch;
        // Up at the +200 boundary is a no-op with no action.
        router.route(
            UiEvent::KeyDown { key: KeyCode::A, modifiers: Modifiers::primary() },
            &mut tree,
            &dispatch,
        );
        router.route(UiEvent::TextInput("999".to_owned()), &mut tree, &dispatch);
        router.route(
            UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
            &mut tree,
            &dispatch,
        );
        assert_eq!(
            actions.borrow().len(),
            1,
            "clamped Enter dispatches one write"
        );
        let clamped_action = actions.borrow_mut().remove(0);
        let expected_clamped =
            ProductAction::VisualEffect(VisualEffectProductAction::SetParameterValue(Box::new(
                VisualEffectSetParameterValuePayload {
                    clip_id: selection.clip_id,
                    effect_id,
                    write: ParameterValueWrite::Channels {
                        parameter: green_blue_address.clone(),
                        channel_values: vec![(0, 200.0)],
                    },
                },
            )));
        assert_eq!(
            ProductAction::decode_external(&clamped_action).expect("codec"),
            Some(expected_clamped)
        );
        state.dispatch_action(clamped_action).expect("apply clamped write");
        router.route(
            UiEvent::KeyDown { key: KeyCode::Up, modifiers: Modifiers::none() },
            &mut tree,
            &dispatch,
        );
        assert!(
            actions.borrow().is_empty(),
            "Up at +200 never dispatches a value beyond the authored range"
        );

        let effect = state
            .active_sequence()
            .expect("sequence")
            .find_clip(selection.clip_id)
            .expect("clip")
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .expect("effect");
        let weight_value = |key: &str| {
            let parameter_id = effect.effect_type.parameter_id(key).expect("id");
            let address = effect
                .properties
                .unique_address_for_parameter_id(&parameter_id)
                .expect("address");
            effect
                .properties
                .property_by_address(&address)
                .expect("property")
                .1
                .evaluate(TimelineTime::ZERO)
        };
        assert_eq!(weight_value("green_blue"), PropertyValue::Float(200.0));
        assert_eq!(
            weight_value("red_blue"),
            PropertyValue::Float(25.0),
            "editing green_blue never rewrites another weight"
        );
        assert_eq!(
            weight_value("inverse"),
            PropertyValue::Bool(false),
            "cell edits never toggle inverse"
        );
        assert_eq!(
            weight_value("monochrome"),
            PropertyValue::Bool(false),
            "cell edits never toggle monochrome"
        );
    }

    #[test]
    fn channel_matrix_cell_edit_preserves_existing_weight_animation() {
        let localizer = chinese_localizer();
        let (mut state, selection, effect_id) = channel_mixer_fixture();
        let second_key_time = TimelineTime::new(1, 10).expect("time");
        key_channel_weight(
            &mut state,
            selection.clip_id,
            effect_id,
            "green_blue",
            TimelineTime::ZERO,
            17.0,
        );
        key_channel_weight(
            &mut state,
            selection.clip_id,
            effect_id,
            "green_blue",
            second_key_time,
            31.0,
        );
        let model = InspectorPanelModel::from_app_state(&state, &localizer);
        let matrix = model.effects[0].channel_matrix.clone().expect("matrix");
        assert_eq!(
            matrix.cells[6].value, 17.0,
            "the table samples the animated value at the current author time"
        );
        assert!(
            matrix.can_reset_identity,
            "an animated weight can be reset to identity"
        );
        let address = matrix.cells[6].address.clone();
        let mut panel = inspector_panel(&model, &localizer);
        panel.layout(Rect::new(0.0, 0.0, 340.0, 1000.0));
        let nodes = mondrian_ui_core::widget::collect_accessibility_nodes(&panel);
        let (_, cells) = matrix_cell_nodes(&nodes, &localizer);
        let cell_ids = cells.iter().map(|cell| cell.widget_id).collect::<Vec<_>>();
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action: Action| actions.borrow_mut().push(action);
        let mut router = EventRouter::new(panel.id());
        router.focus_manager_mut().set_focused_widget(Some(cell_ids[5]), None);
        let mut tree = WidgetTreeView::new(&mut panel);
        router.route(
            UiEvent::KeyDown { key: KeyCode::Tab, modifiers: Modifiers::none() },
            &mut tree,
            &dispatch,
        );
        assert_eq!(router.focused(), Some(cell_ids[6]));
        router.route(
            UiEvent::KeyDown { key: KeyCode::Up, modifiers: Modifiers::none() },
            &mut tree,
            &dispatch,
        );
        assert_eq!(actions.borrow().len(), 1);
        let action = actions.borrow_mut().remove(0);
        let expected = ProductAction::VisualEffect(VisualEffectProductAction::SetParameterValue(
            Box::new(VisualEffectSetParameterValuePayload {
                clip_id: selection.clip_id,
                effect_id,
                write: ParameterValueWrite::Channels {
                    parameter: address.clone(),
                    channel_values: vec![(0, 18.0)],
                },
            }),
        ));
        assert_eq!(
            ProductAction::decode_external(&action).expect("codec"),
            Some(expected)
        );
        state.dispatch_action(action).expect("apply animated cell write");
        let effect = state
            .active_sequence()
            .expect("sequence")
            .find_clip(selection.clip_id)
            .expect("clip")
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .expect("effect");
        let property = effect.properties.property_by_address(&address).expect("animated weight").1;
        assert!(
            property.is_animated(),
            "a table edit keeps the weight animated"
        );
        assert_eq!(
            property.evaluate(TimelineTime::ZERO),
            PropertyValue::Float(18.0)
        );
        assert_eq!(
            property.evaluate(second_key_time),
            PropertyValue::Float(31.0)
        );
        assert_eq!(
            property.keyframe_at(TimelineTime::ZERO).expect("edited key").value,
            PropertyValue::Float(18.0)
        );
        assert_eq!(
            property.keyframe_at(second_key_time).expect("preserved later key").value,
            PropertyValue::Float(31.0)
        );
    }

    #[test]
    fn channel_matrix_identity_row_action_uses_typed_payload() {
        let localizer = chinese_localizer();
        let reset_label = localizer.text("inspector-channel-matrix-reset-identity");
        let (mut state, selection, effect_id) = channel_mixer_fixture();
        edit_channel_weight(&mut state, selection.clip_id, effect_id, "green_blue", 25.0);
        let model = InspectorPanelModel::from_app_state(&state, &localizer);
        let mut panel = inspector_panel(&model, &localizer);
        panel.layout(Rect::new(0.0, 0.0, 340.0, 1000.0));
        let nodes = mondrian_ui_core::widget::collect_accessibility_nodes(&panel);
        let reset = nodes
            .iter()
            .find(|node| {
                node.role == mondrian_ui_core::AccessibilityRole::Button
                    && node.name.as_deref() == Some(reset_label.as_str())
            })
            .expect("reset button")
            .widget_id;
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action: Action| actions.borrow_mut().push(action);
        let expected =
            ProductAction::VisualEffect(VisualEffectProductAction::ResetChannelMixerMatrix(
                VisualEffectTargetPayload { clip_id: selection.clip_id, effect_id },
            ));

        for key in [KeyCode::Enter, KeyCode::Space] {
            let mut router = EventRouter::new(panel.id());
            router.focus_manager_mut().set_focused_widget(Some(reset), None);
            let mut tree = WidgetTreeView::new(&mut panel);
            router.route(
                UiEvent::KeyDown { key, modifiers: Modifiers::none() },
                &mut tree,
                &dispatch,
            );
            router.route(
                UiEvent::KeyUp { key, modifiers: Modifiers::none() },
                &mut tree,
                &dispatch,
            );
            assert_eq!(actions.borrow().len(), 1, "{key:?} activates reset once");
            let action = actions.borrow_mut().remove(0);
            assert_eq!(
                ProductAction::decode_external(&action).expect("codec"),
                Some(expected.clone())
            );
            assert_eq!(
                action,
                visual_effect_reset_channel_mixer_matrix_action(VisualEffectTargetPayload {
                    clip_id: selection.clip_id,
                    effect_id,
                })
            );
        }

        // Default weights: reset is disabled and cannot dispatch.
        let (default_state, _, default_effect) = channel_mixer_fixture();
        let default_model = InspectorPanelModel::from_app_state(&default_state, &localizer);
        let mut default_panel = inspector_panel(&default_model, &localizer);
        default_panel.layout(Rect::new(0.0, 0.0, 340.0, 1000.0));
        let default_nodes = mondrian_ui_core::widget::collect_accessibility_nodes(&default_panel);
        let default_reset = default_nodes
            .iter()
            .find(|node| {
                node.role == mondrian_ui_core::AccessibilityRole::Button
                    && node.name.as_deref() == Some(reset_label.as_str())
            })
            .expect("disabled reset button");
        assert!(default_reset.state.disabled);
        assert!(!default_reset.state.focusable);
        assert!(default_reset.focus_order.is_none());
        let default_actions = RefCell::new(Vec::<Action>::new());
        let default_dispatch = |action: Action| default_actions.borrow_mut().push(action);
        let mut default_router = EventRouter::new(default_panel.id());
        default_router
            .focus_manager_mut()
            .set_focused_widget(Some(default_reset.widget_id), None);
        {
            let mut tree = WidgetTreeView::new(&mut default_panel);
            default_router.route(
                UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
                &mut tree,
                &default_dispatch,
            );
        }
        assert!(default_actions.borrow().is_empty());
        let _ = default_effect;

        // Locked track and absent selection expose no editable matrix action.
        let (mut locked_state, locked_selection, locked_effect) = channel_mixer_fixture();
        locked_state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0]
            .is_locked = true;
        let locked_model = InspectorPanelModel::from_app_state(&locked_state, &localizer);
        let mut unselected_model = locked_model.clone();
        unselected_model.selected_clip = None;
        for (name, model) in [("locked", locked_model), ("unselected", unselected_model)] {
            let mut locked_panel = inspector_panel(&model, &localizer);
            locked_panel.layout(Rect::new(0.0, 0.0, 340.0, 1000.0));
            let locked_nodes = mondrian_ui_core::widget::collect_accessibility_nodes(&locked_panel);
            let (group, cells) = matrix_cell_nodes(&locked_nodes, &localizer);
            assert!(group.state.disabled, "{name}: group disabled");
            assert!(
                cells.iter().all(|cell| cell.state.disabled && !cell.state.focusable),
                "{name}: every cell disabled"
            );
            let reset = locked_nodes
                .iter()
                .find(|node| {
                    node.role == mondrian_ui_core::AccessibilityRole::Button
                        && node.name.as_deref() == Some(reset_label.as_str())
                })
                .expect("disabled reset button");
            assert!(reset.state.disabled, "{name}: reset disabled");
            assert!(!reset.state.focusable, "{name}: reset not focusable");
            let _ = locked_effect;
            let _ = locked_selection;
        }
    }
}

#[test]
fn inspector_exposes_gamut_mapping_fourteen_rows_and_add_node_action() {
    use mondrian_timeline::GradeScope;

    let mut state = AppState::new();
    let mut sequence = Sequence::new("gamut-mapping-inspector");
    let tb = sequence.time_base();
    let clip = Clip::new(AssetId::new(), tt(0, tb), tt(30, tb)).expect("valid clip");
    let clip_id = clip.id;
    let track_id = sequence.video_tracks[0].id;
    sequence.video_tracks[0].add_clip(clip).expect("add clip");
    state.test_set_sequence(Some(sequence));
    let selection = SelectedClipRef { track_id, is_video_track: true, clip_id };
    state.selection.selected_clips.push(selection);

    state
        .dispatch_action(visual_effect_add_to_clip_action(
            VisualEffectAddToClipPayload { clip_id, effect_type: EffectType::GamutMapping },
        ))
        .expect("add Gamut Mapping");

    let models = AppUiPanelModels::from_app_state(&state);
    assert_eq!(models.inspector.effects.len(), 1);
    let effect = &models.inspector.effects[0];
    assert_eq!(effect.label, "色域映射");
    assert_eq!(
        effect
            .properties
            .iter()
            .map(|property| property.label.as_str())
            .collect::<Vec<_>>(),
        [
            "伽马",
            "色调映射方式",
            "最大输入亮度",
            "最大输出亮度",
            "平均输入亮度",
            "动态范围",
            "饱和度过渡开始（尼特）",
            "饱和度过渡限制（尼特）",
            "色域映射方式",
            "饱和度拐点",
            "饱和度最大值",
            "高级",
            "应用正向OOTF",
            "应用反向OOTF",
        ],
        "fresh Gamut Mapping shows exactly the fourteen workbook rows in order"
    );
    assert!(effect
        .properties
        .iter()
        .all(|property| property.group_label.as_deref() == Some("色域映射")));
    assert_eq!(
        effect
            .properties
            .iter()
            .map(|property| property.is_animatable)
            .collect::<Vec<_>>(),
        [false, false, true, true, true, false, true, true, false, true, true, true, true, true,],
        "four non-animatable menus followed by ten animatable numeric rows"
    );
    assert_eq!(
        effect
            .properties
            .iter()
            .map(|property| property.value.clone())
            .collect::<Vec<_>>(),
        [
            PropertyValue::Enum("timeline".to_owned()),
            PropertyValue::Enum("adaptive_chroma".to_owned()),
            PropertyValue::Float(100.0),
            PropertyValue::Float(100.0),
            PropertyValue::Float(9.0),
            PropertyValue::Enum("compress".to_owned()),
            PropertyValue::Float(100.0),
            PropertyValue::Float(10_000.0),
            PropertyValue::Enum("none".to_owned()),
            PropertyValue::Float(0.9),
            PropertyValue::Float(1.0),
            PropertyValue::Float(1.0),
            PropertyValue::Float(0.0),
            PropertyValue::Float(0.0),
        ],
        "workbook defaults in schema order"
    );

    // Four localized menus with their exact 7/6/2/3 option tables.
    let gamma = &effect.properties[0];
    assert_eq!(gamma.enum_labels.len(), 14);
    assert_eq!(gamma.enum_labels["timeline"], "使用时间线");
    assert_eq!(gamma.enum_labels["linear"], "线性");
    assert_eq!(gamma.enum_labels["srgb"], "sRGB");
    assert_eq!(gamma.enum_labels["rec709"], "Rec.709");
    assert_eq!(gamma.enum_labels["gamma_2_2"], "Gamma 2.2");
    assert_eq!(gamma.enum_labels["gamma_2_4"], "Gamma 2.4");
    assert_eq!(gamma.enum_labels["gamma_2_6"], "Gamma 2.6");
    assert_eq!(gamma.enum_labels["gamma_2_5"], "Gamma 2.5");
    assert_eq!(gamma.enum_labels["acescct"], "ACEScct");
    assert_eq!(gamma.enum_labels["st2084"], "ST2084");
    assert_eq!(gamma.enum_labels["rec2100_hlg"], "Rec.2100 HLG");
    let tone = &effect.properties[1];
    assert_eq!(tone.enum_labels.len(), 6);
    assert_eq!(tone.enum_labels["none"], "无");
    assert_eq!(tone.enum_labels["clip"], "裁切");
    assert_eq!(tone.enum_labels["simple"], "简单");
    assert_eq!(tone.enum_labels["luminance_mapping"], "亮度映射");
    assert_eq!(tone.enum_labels["adaptive_chroma"], "自适应色度");
    assert_eq!(tone.enum_labels["saturation_preserving"], "保留饱和度");
    let dynamic_range = &effect.properties[5];
    assert_eq!(dynamic_range.enum_labels.len(), 2);
    assert_eq!(dynamic_range.enum_labels["compress"], "压缩");
    assert_eq!(dynamic_range.enum_labels["expand"], "扩展");
    let gamut = &effect.properties[8];
    assert_eq!(gamut.enum_labels.len(), 3);
    assert_eq!(gamut.enum_labels["none"], "无");
    assert_eq!(gamut.enum_labels["saturation_compression"], "饱和度压缩");
    assert_eq!(gamut.enum_labels["clip"], "裁切");
    for index in [2, 3, 4, 6, 7, 9, 10, 11, 12, 13] {
        assert!(
            effect.properties[index].enum_labels.is_empty(),
            "numeric row {index} carries no enum options"
        );
    }

    // Numeric hard bounds and UI steps from the schema render in the model.
    for (index, hard_min, hard_max, step) in [
        (2, 1.0, 10_000.0, 1.0),
        (3, 1.0, 10_000.0, 1.0),
        (4, 0.0, 100.0, 1.0),
        (6, 1.0, 10_000.0, 1.0),
        (7, 1.0, 10_000.0, 1.0),
        (9, 0.0, 1.0, 0.01),
        (10, 0.0, 1.0, 0.01),
        (11, 0.0, 1.0, 1.0),
        (12, 0.0, 1.0, 1.0),
        (13, 0.0, 1.0, 1.0),
    ] {
        let property = &effect.properties[index];
        assert_eq!(property.hard_min, Some(hard_min), "row {index} min");
        assert_eq!(property.hard_max, Some(hard_max), "row {index} max");
        assert_eq!(property.step, Some(step), "row {index} step");
    }

    // The add-node allowlist reaches the new effect from the grade hierarchy;
    // its label is the localized 色域映射 and there is exactly one entry.
    state
        .dispatch_action(
            ProductAction::Grade(GradeProductAction::CreateDefinition(
                GradeCreateDefinitionPayload {
                    name: "Gamut Mapping Grade".to_owned(),
                    assign_to: Some(GradeScope::Clip(clip_id)),
                },
            ))
            .into_external_action(),
        )
        .expect("create clip grade");
    let models = AppUiPanelModels::from_app_state(&state);
    let add_labels = models
        .inspector
        .grade
        .add_node_actions
        .iter()
        .map(|action| action.label.as_str())
        .collect::<Vec<_>>();
    assert!(
        add_labels.contains(&"色域映射"),
        "add-node allowlist must expose 色域映射: {add_labels:?}"
    );
    assert_eq!(
        add_labels.iter().filter(|label| **label == "色域映射").count(),
        1,
        "one add-node action for the new effect"
    );
}

#[test]
fn inspector_exposes_all_hsl_keyer_controls() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("key14-hsl-keyer-inspector");
    let tb = sequence.time_base();
    let clip = Clip::new(AssetId::new(), tt(0, tb), tt(30, tb)).expect("valid clip");
    let clip_id = clip.id;
    let track_id = sequence.video_tracks[0].id;
    sequence.video_tracks[0].add_clip(clip).expect("add clip");
    state.test_set_sequence(Some(sequence));
    let selection = SelectedClipRef { track_id, is_video_track: true, clip_id };
    state.selection.selected_clips.push(selection);

    state
        .dispatch_action(visual_effect_add_to_clip_action(
            VisualEffectAddToClipPayload { clip_id, effect_type: EffectType::Qualifier },
        ))
        .expect("add Qualifier");

    {
        let models = AppUiPanelModels::from_app_state(&state);
        assert_eq!(models.inspector.effects.len(), 1);
        let effect = &models.inspector.effects[0];
        assert_eq!(effect.label, "限定器");
        assert_eq!(
            effect
                .properties
                .iter()
                .map(|property| property.label.as_str())
                .collect::<Vec<_>>(),
            [
                "选择模式",
                "采样颜色",
                "色相中心",
                "色相宽度",
                "色相柔化",
                "饱和度低",
                "饱和度高",
                "饱和度柔化",
                "亮度低",
                "亮度高",
                "亮度柔化",
                "3D 容差",
                "3D 柔化",
                "模糊半径",
                "净化黑场",
                "净化白场",
                "降噪",
                "反向",
                "Matte 预览",
                "使用色相",
                "使用饱和度",
                "使用亮度",
                "选色前平滑",
                "黑场裁切",
                "白场裁切",
                "内/外比例",
                "形态学操作",
                "结构元素形状",
                "形态学半径",
                "半径倍数",
                "阴影",
                "中间调",
                "高光",
                "蒙版保边平滑",
                "蒙版形状",
                "边缘柔化",
                "反向",
                "中心",
                "边框宽度",
                "边框高度",
                "旋转",
            ],
            "the HSL Keyer shows every control in schema order"
        );
        assert_eq!(
            effect
                .properties
                .iter()
                .map(|property| property.group_label.as_deref())
                .collect::<Vec<_>>(),
            [
                Some("颜色选择器"),
                Some("颜色选择器 · 3D"),
                Some("颜色选择器"),
                Some("颜色选择器"),
                Some("颜色选择器"),
                Some("颜色选择器"),
                Some("颜色选择器"),
                Some("颜色选择器"),
                Some("颜色选择器"),
                Some("颜色选择器"),
                Some("颜色选择器"),
                Some("颜色选择器"),
                Some("颜色选择器"),
                Some("颜色选择器"),
                Some("颜色选择器"),
                Some("颜色选择器"),
                Some("颜色选择器 · 遮罩"),
                Some("颜色选择器 · 遮罩"),
                Some("颜色选择器 · 遮罩"),
                Some("HSL 键控"),
                Some("HSL 键控"),
                Some("HSL 键控"),
                Some("HSL 键控 · 蒙版优化"),
                Some("HSL 键控 · 蒙版优化"),
                Some("HSL 键控 · 蒙版优化"),
                Some("HSL 键控 · 蒙版优化"),
                Some("HSL 键控 · 蒙版优化"),
                Some("HSL 键控 · 蒙版优化"),
                Some("HSL 键控 · 蒙版优化"),
                Some("HSL 键控 · 蒙版优化"),
                Some("HSL 键控 · 蒙版优化"),
                Some("HSL 键控 · 蒙版优化"),
                Some("HSL 键控 · 蒙版优化"),
                Some("HSL 键控 · 蒙版优化"),
                Some("HSL 键控 · 垃圾蒙版"),
                Some("HSL 键控 · 垃圾蒙版"),
                Some("HSL 键控 · 垃圾蒙版"),
                Some("HSL 键控 · 垃圾蒙版"),
                Some("HSL 键控 · 垃圾蒙版"),
                Some("HSL 键控 · 垃圾蒙版"),
                Some("HSL 键控 · 垃圾蒙版"),
            ]
        );
        // Fresh workbook defaults and the three reused shared labels.
        assert_eq!(effect.properties[13].value, PropertyValue::Float(0.0));
        assert_eq!(effect.properties[15].value, PropertyValue::Float(0.0));
        assert_eq!(effect.properties[16].value, PropertyValue::Int(0));
        assert_eq!(effect.properties[17].value, PropertyValue::Bool(true));
        assert_eq!(effect.properties[18].value, PropertyValue::Bool(false));
        assert_eq!(effect.properties[13].hard_max, Some(2000.0));
        assert_eq!(effect.properties[13].hard_min, Some(0.0));
        assert_eq!(effect.properties[13].step, Some(0.1));
        assert_eq!(effect.properties[17].label, "反向");
        assert_eq!(effect.properties[18].label, "Matte 预览");
        assert_eq!(effect.properties[19].value, PropertyValue::Bool(true));
        assert_eq!(effect.properties[21].value, PropertyValue::Bool(true));
        assert_eq!(effect.properties[22].value, PropertyValue::Float(0.0));
        assert_eq!(effect.properties[22].label, "选色前平滑");
        assert_eq!(effect.properties[22].hard_min, Some(0.0));
        assert_eq!(effect.properties[22].hard_max, Some(1.0));
        assert_eq!(effect.properties[22].step, Some(0.01));
        assert_eq!(effect.properties[23].value, PropertyValue::Float(0.0));
        assert_eq!(effect.properties[24].value, PropertyValue::Float(100.0));
        assert_eq!(effect.properties[25].value, PropertyValue::Float(0.0));
        assert_eq!(
            effect.properties[26].value,
            PropertyValue::Enum("closing".to_owned())
        );
        assert_eq!(
            effect.properties[27].value,
            PropertyValue::Enum("circle".to_owned())
        );
        assert_eq!(effect.properties[28].value, PropertyValue::Float(0.0));
        assert_eq!(effect.properties[29].value, PropertyValue::Int(1));
        assert_eq!(effect.properties[30].value, PropertyValue::Float(1.0));
        assert_eq!(effect.properties[32].value, PropertyValue::Float(1.0));
        assert_eq!(effect.properties[33].value, PropertyValue::Float(0.0));
        assert_eq!(effect.properties[33].label, "蒙版保边平滑");
        assert_eq!(effect.properties[33].hard_min, Some(0.0));
        assert_eq!(effect.properties[33].hard_max, Some(1.0));
        assert_eq!(effect.properties[33].step, Some(0.01));
        assert_eq!(
            effect.properties[34].value,
            PropertyValue::Enum("none".to_owned())
        );
        assert_eq!(effect.properties[35].value, PropertyValue::Float(0.35));
        assert_eq!(effect.properties[36].value, PropertyValue::Bool(false));
        assert_eq!(
            effect.properties[37].value,
            PropertyValue::Vec2(glam::Vec2::new(0.5, 0.5))
        );
        assert_eq!(effect.properties[38].value, PropertyValue::Float(0.75));
        assert_eq!(effect.properties[39].value, PropertyValue::Float(0.75));
        assert_eq!(effect.properties[40].value, PropertyValue::Float(0.0));
        for index in [0, 1, 26, 27, 34] {
            assert!(
                !effect.properties[index].is_animatable,
                "menu/sample row {index} is not animatable"
            );
        }
        for index in [17, 19, 22, 23, 28, 29, 30, 33, 37] {
            assert!(
                effect.properties[index].is_animatable,
                "boolean/int/vec2 row {index} is animatable at exact time"
            );
        }
        assert_eq!(effect.properties[13].enum_labels.len(), 0);
        assert_eq!(effect.properties[22].enum_labels.len(), 0);
        assert_eq!(effect.properties[33].enum_labels.len(), 0);
        let morph_operation = &effect.properties[26];
        assert_eq!(morph_operation.enum_labels.len(), 4);
        assert_eq!(morph_operation.enum_labels["shrink"], "收缩");
        assert_eq!(morph_operation.enum_labels["grow"], "扩展");
        assert_eq!(morph_operation.enum_labels["opening"], "开运算");
        assert_eq!(morph_operation.enum_labels["closing"], "闭运算");
        let morph_shape = &effect.properties[27];
        assert_eq!(morph_shape.enum_labels.len(), 3);
        assert_eq!(morph_shape.enum_labels["circle"], "圆形");
        assert_eq!(morph_shape.enum_labels["square"], "方形");
        assert_eq!(morph_shape.enum_labels["diamond"], "菱形");
        let garbage_shape = &effect.properties[34];
        assert_eq!(garbage_shape.enum_labels.len(), 3);
        assert_eq!(garbage_shape.enum_labels["none"], "无");
        assert_eq!(garbage_shape.enum_labels["rectangle"], "矩形");
        assert_eq!(garbage_shape.enum_labels["ellipse"], "椭圆");
    }
}

#[test]
fn inspector_does_not_synthesize_absent_filters_and_the_graph_rejects_incomplete_keyers() {
    let mut state = AppState::new();
    let mut sequence = Sequence::new("key14-stage-a-inspector");
    let tb = sequence.time_base();
    let clip = Clip::new(AssetId::new(), tt(0, tb), tt(30, tb)).expect("valid clip");
    let clip_id = clip.id;
    let track_id = sequence.video_tracks[0].id;
    sequence.video_tracks[0].add_clip(clip).expect("add clip");
    state.test_set_sequence(Some(sequence));
    let selection = SelectedClipRef { track_id, is_video_track: true, clip_id };
    state.selection.selected_clips.push(selection);
    state
        .dispatch_action(visual_effect_add_to_clip_action(
            VisualEffectAddToClipPayload { clip_id, effect_type: EffectType::Qualifier },
        ))
        .expect("add Qualifier");

    let (fresh_properties, pre_filter_path, post_filter_path) = {
        let sequence = state.active_sequence().expect("sequence");
        let properties = &sequence.video_tracks[0].clips[0].effects[0].properties;
        let pre_filter_id = EffectType::Qualifier
            .parameter_id("pre_filter")
            .expect("pre_filter parameter ID");
        let post_filter_id = EffectType::Qualifier
            .parameter_id("post_filter")
            .expect("post_filter parameter ID");
        let path_for = |parameter_id: &mondrian_core::ParameterId| {
            properties
                .iter()
                .find(|(_, property)| property.descriptor.parameter_id() == parameter_id)
                .map(|(path, _)| path.to_owned())
                .expect("fresh filter property")
        };
        (
            properties.clone(),
            path_for(&pre_filter_id),
            path_for(&post_filter_id),
        )
    };

    {
        let sequence = state.active_sequence_mut_uncommitted().expect("sequence");
        let effect = &mut sequence.video_tracks[0].clips[0].effects[0];
        effect.properties = fresh_properties.clone();
        assert!(effect.properties.remove_property(&pre_filter_path).is_some());
        assert!(effect.properties.remove_property(&post_filter_path).is_some());
        assert_eq!(effect.properties.iter().count(), 39);
    }
    let models = AppUiPanelModels::from_app_state(&state);
    let effect = &models.inspector.effects[0];
    let stage_a_labels = effect
        .properties
        .iter()
        .map(|property| property.label.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        stage_a_labels.len(),
        39,
        "only the stored Stage-A controls are shown"
    );
    assert_eq!(
        &stage_a_labels[19..],
        [
            "使用色相",
            "使用饱和度",
            "使用亮度",
            "黑场裁切",
            "白场裁切",
            "内/外比例",
            "形态学操作",
            "结构元素形状",
            "形态学半径",
            "半径倍数",
            "阴影",
            "中间调",
            "高光",
            "蒙版形状",
            "边缘柔化",
            "反向",
            "中心",
            "边框宽度",
            "边框高度",
            "旋转",
        ],
        "the frozen Stage-A rows keep their stored order"
    );
    assert!(
        stage_a_labels
            .iter()
            .all(|label| *label != "选色前平滑" && *label != "蒙版保边平滑"),
        "Stage-B filter rows must not be synthesized for a 39-key bag"
    );
    assert_eq!(effect.properties[22].label, "黑场裁切");
    assert_eq!(effect.properties[31].label, "高光");
    assert_eq!(effect.properties[32].label, "蒙版形状");
    assert_eq!(effect.properties[33].label, "边缘柔化");
    assert_eq!(
        effect.properties[32].group_label.as_deref(),
        Some("HSL 键控 · 垃圾蒙版")
    );

    let stage_a_node =
        state.active_sequence().expect("sequence").video_tracks[0].clips[0].effects[0].clone();
    let error = mondrian_effects::build_effect_render_graph(
        std::slice::from_ref(&stage_a_node),
        mondrian_core::TimelineTime::ZERO,
        mondrian_core::WorkingColorSpace::LinearRec709,
    )
    .expect_err("both filters are required");
    let message = format!("{error:?}");
    assert!(
        message.contains("pre_filter") && message.contains("post_filter"),
        "{message}"
    );

    // A 40-key bag carrying only pre_filter is malformed: the inspector shows
    // exactly the stored rows and the graph boundary fails closed, naming the
    // missing filter rather than repairing it to Stage-A or Stage-B.
    {
        let sequence = state.active_sequence_mut_uncommitted().expect("sequence");
        let effect = &mut sequence.video_tracks[0].clips[0].effects[0];
        effect.properties = fresh_properties;
        assert!(effect.properties.remove_property(&post_filter_path).is_some());
        assert_eq!(effect.properties.iter().count(), 40);
    }
    let models = AppUiPanelModels::from_app_state(&state);
    let effect = &models.inspector.effects[0];
    let partial_labels = effect
        .properties
        .iter()
        .map(|property| property.label.as_str())
        .collect::<Vec<_>>();
    assert_eq!(partial_labels.len(), 40);
    assert!(partial_labels.contains(&"选色前平滑"));
    assert!(
        !partial_labels.contains(&"蒙版保边平滑"),
        "a partial filter bag must not gain a synthesized post_filter row"
    );
    let partial_node =
        state.active_sequence().expect("sequence").video_tracks[0].clips[0].effects[0].clone();
    let error = mondrian_effects::build_effect_render_graph(
        std::slice::from_ref(&partial_node),
        mondrian_core::TimelineTime::ZERO,
        mondrian_core::WorkingColorSpace::LinearRec709,
    )
    .expect_err("39 Stage-A keys plus one filter must fail closed");
    let reason = format!("{error:?}");
    assert!(reason.contains("missing:"), "{reason}");
    assert!(
        reason.contains("mondrian.effect.builtin.qualifier.post_filter"),
        "{reason}"
    );
    assert!(
        reason.contains("definition declares 41 parameters"),
        "{reason}"
    );
}

#[test]
fn inspector_exposes_all_three_way_and_rgb_trim_controls() {
    use mondrian_effects::three_way_color::THREE_WAY_COLOR_GROUP_PREVIEW;
    use mondrian_effects::{
        THREE_WAY_COLOR_GROUP_BALANCE, THREE_WAY_COLOR_GROUP_HIGHLIGHTS,
        THREE_WAY_COLOR_GROUP_INPUT, THREE_WAY_COLOR_GROUP_LEVELS, THREE_WAY_COLOR_GROUP_MASTER,
        THREE_WAY_COLOR_GROUP_MIDTONES, THREE_WAY_COLOR_GROUP_SECONDARY,
        THREE_WAY_COLOR_GROUP_SHADOWS, THREE_WAY_COLOR_GROUP_TONE_RANGE,
    };

    let mut state = AppState::new();
    let mut sequence = Sequence::new("col09-inspector");
    let tb = sequence.time_base();
    let clip = Clip::new(AssetId::new(), tt(0, tb), tt(30, tb)).expect("valid clip");
    let clip_id = clip.id;
    let track_id = sequence.video_tracks[0].id;
    sequence.video_tracks[0].add_clip(clip).expect("add video clip");
    state.test_set_sequence(Some(sequence));
    let selection = SelectedClipRef { track_id, is_video_track: true, clip_id };
    state.selection.selected_clips.push(selection);

    state
        .dispatch_action(visual_effect_add_to_clip_action(
            VisualEffectAddToClipPayload { clip_id, effect_type: EffectType::ColorWheel },
        ))
        .expect("add Color Wheel effect");

    let fresh_labels = [
        "黑平衡",
        "灰平衡",
        "白平衡",
        "阴影阈值",
        "阴影柔和度",
        "高光阈值",
        "高光柔和度",
        "色相角度",
        "平衡数量级",
        "平衡增益",
        "平衡角度",
        "饱和度",
        "输入黑色阶",
        "输入黑色拾色器",
        "输入灰色阶",
        "输入灰色拾色器",
        "输入白色阶",
        "输入白色拾色器",
        "输出黑色阶",
        "输出白色阶",
        "色相角度",
        "平衡数量级",
        "平衡增益",
        "平衡角度",
        "饱和度",
        "色相角度",
        "平衡数量级",
        "平衡增益",
        "平衡角度",
        "饱和度",
        "色相角度",
        "平衡数量级",
        "平衡增益",
        "平衡角度",
        "饱和度",
        "色相·起始阈值",
        "色相·起始柔和度",
        "色相·结尾阈值",
        "色相·结尾柔和度",
        "饱和度·起始阈值",
        "饱和度·起始柔和度",
        "饱和度·结尾阈值",
        "饱和度·结尾柔和度",
        "亮度·起始阈值",
        "亮度·起始柔和度",
        "亮度·结尾阈值",
        "亮度·结尾柔和度",
        "柔化",
        "薄化边缘",
        "反转",
        "显示拆分视图",
        "拆分布局",
        "调色区域占比",
        "RGB 增益",
        "RGB 偏移",
    ];
    let fresh_groups = [
        THREE_WAY_COLOR_GROUP_BALANCE,
        THREE_WAY_COLOR_GROUP_BALANCE,
        THREE_WAY_COLOR_GROUP_BALANCE,
        THREE_WAY_COLOR_GROUP_TONE_RANGE,
        THREE_WAY_COLOR_GROUP_TONE_RANGE,
        THREE_WAY_COLOR_GROUP_TONE_RANGE,
        THREE_WAY_COLOR_GROUP_TONE_RANGE,
        THREE_WAY_COLOR_GROUP_MASTER,
        THREE_WAY_COLOR_GROUP_MASTER,
        THREE_WAY_COLOR_GROUP_MASTER,
        THREE_WAY_COLOR_GROUP_MASTER,
        THREE_WAY_COLOR_GROUP_MASTER,
        THREE_WAY_COLOR_GROUP_LEVELS,
        THREE_WAY_COLOR_GROUP_LEVELS,
        THREE_WAY_COLOR_GROUP_LEVELS,
        THREE_WAY_COLOR_GROUP_LEVELS,
        THREE_WAY_COLOR_GROUP_LEVELS,
        THREE_WAY_COLOR_GROUP_LEVELS,
        THREE_WAY_COLOR_GROUP_LEVELS,
        THREE_WAY_COLOR_GROUP_LEVELS,
        THREE_WAY_COLOR_GROUP_SHADOWS,
        THREE_WAY_COLOR_GROUP_SHADOWS,
        THREE_WAY_COLOR_GROUP_SHADOWS,
        THREE_WAY_COLOR_GROUP_SHADOWS,
        THREE_WAY_COLOR_GROUP_SHADOWS,
        THREE_WAY_COLOR_GROUP_MIDTONES,
        THREE_WAY_COLOR_GROUP_MIDTONES,
        THREE_WAY_COLOR_GROUP_MIDTONES,
        THREE_WAY_COLOR_GROUP_MIDTONES,
        THREE_WAY_COLOR_GROUP_MIDTONES,
        THREE_WAY_COLOR_GROUP_HIGHLIGHTS,
        THREE_WAY_COLOR_GROUP_HIGHLIGHTS,
        THREE_WAY_COLOR_GROUP_HIGHLIGHTS,
        THREE_WAY_COLOR_GROUP_HIGHLIGHTS,
        THREE_WAY_COLOR_GROUP_HIGHLIGHTS,
        THREE_WAY_COLOR_GROUP_SECONDARY,
        THREE_WAY_COLOR_GROUP_SECONDARY,
        THREE_WAY_COLOR_GROUP_SECONDARY,
        THREE_WAY_COLOR_GROUP_SECONDARY,
        THREE_WAY_COLOR_GROUP_SECONDARY,
        THREE_WAY_COLOR_GROUP_SECONDARY,
        THREE_WAY_COLOR_GROUP_SECONDARY,
        THREE_WAY_COLOR_GROUP_SECONDARY,
        THREE_WAY_COLOR_GROUP_SECONDARY,
        THREE_WAY_COLOR_GROUP_SECONDARY,
        THREE_WAY_COLOR_GROUP_SECONDARY,
        THREE_WAY_COLOR_GROUP_SECONDARY,
        THREE_WAY_COLOR_GROUP_SECONDARY,
        THREE_WAY_COLOR_GROUP_SECONDARY,
        THREE_WAY_COLOR_GROUP_SECONDARY,
        THREE_WAY_COLOR_GROUP_PREVIEW,
        THREE_WAY_COLOR_GROUP_PREVIEW,
        THREE_WAY_COLOR_GROUP_PREVIEW,
        THREE_WAY_COLOR_GROUP_INPUT,
        THREE_WAY_COLOR_GROUP_INPUT,
    ];
    {
        let models = AppUiPanelModels::from_app_state(&state);
        let effect = &models.inspector.effects[0];
        assert_eq!(effect.label, "主色轮");
        assert_eq!(effect.properties.len(), 55);
        assert_eq!(
            effect
                .properties
                .iter()
                .map(|property| property.label.as_str())
                .collect::<Vec<_>>(),
            fresh_labels
        );
        assert_eq!(
            effect
                .properties
                .iter()
                .map(|property| property.group_label.as_deref())
                .collect::<Vec<_>>(),
            fresh_groups.map(Some)
        );
        assert!(
            effect.properties[..49].iter().all(|property| property.is_animatable),
            "the 49 Float/Color rows are animatable"
        );
        assert!(
            !effect.properties[49].is_animatable,
            "invert enum is not animatable"
        );
        assert_eq!(
            effect.properties[49].value,
            PropertyValue::Enum("none".to_owned())
        );
        assert_eq!(
            effect.properties[49].enum_labels,
            std::collections::BTreeMap::from([
                ("none".to_owned(), "无".to_owned()),
                ("invert_limit_color".to_owned(), "细化前反转选区".to_owned()),
                ("invert_mask".to_owned(), "细化后反转蒙版".to_owned()),
            ]),
            "invert menu labels are localized from the FTL option messages"
        );
        assert_eq!(effect.properties[50].value, PropertyValue::Bool(false));
        assert_eq!(
            effect.properties[51].value,
            PropertyValue::Enum("vertical".into())
        );
        assert_eq!(
            effect.properties[51].enum_labels,
            std::collections::BTreeMap::from([
                ("vertical".to_owned(), "左右（左侧调色）".to_owned()),
                ("horizontal".to_owned(), "上下（上侧调色）".to_owned()),
            ])
        );
        assert_eq!(effect.properties[52].value, PropertyValue::Float(50.));
        let color_rows: Vec<_> = effect
            .properties
            .iter()
            .filter(|property| matches!(property.value, PropertyValue::Color(_)))
            .collect();
        assert_eq!(color_rows.len(), 6, "six independent Color picker rows");
        for (index, expected) in [
            (0, Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }),
            (
                1,
                Color {
                    r: 128.0 / 255.0,
                    g: 128.0 / 255.0,
                    b: 128.0 / 255.0,
                    a: 1.0,
                },
            ),
            (2, Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }),
            (13, Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }),
            (
                15,
                Color {
                    r: 128.0 / 255.0,
                    g: 128.0 / 255.0,
                    b: 128.0 / 255.0,
                    a: 1.0,
                },
            ),
            (17, Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }),
        ] {
            assert_eq!(
                effect.properties[index].value,
                PropertyValue::Color(expected),
                "fresh Color row {index}"
            );
        }
        assert_eq!(
            effect.properties[0].schema.value_type,
            PropertyValueType::Color
        );
        assert_eq!(effect.properties[13].label, "输入黑色拾色器");
        assert_eq!(effect.properties[15].label, "输入灰色拾色器");
        assert_eq!(effect.properties[17].label, "输入白色拾色器");
        assert_eq!(effect.properties[3].value, PropertyValue::Float(64.0));
        assert_eq!(effect.properties[8].value, PropertyValue::Float(0.0));
        assert_eq!(effect.properties[9].value, PropertyValue::Float(50.0));
        assert_eq!(effect.properties[11].value, PropertyValue::Float(100.0));
        assert_eq!(
            effect.properties[13].schema.value_type,
            PropertyValueType::Color
        );
    }

    // Picker rows use the existing typed Color property path: editing one
    // round-trips a Color value through the Inspector action and undo. The
    // shared widget layer already renders PropertyValue::Color with the
    // ColorPickerTrigger + Eyedropper (COL-21).
    {
        let models = AppUiPanelModels::from_app_state(&state);
        let picker = &models.inspector.effects[0].properties[13];
        assert_eq!(picker.label, "输入黑色拾色器");
        let effect_id = models.inspector.effects[0].effect_id;
        let edited = Color { r: 0.25, g: 0.5, b: 0.75, a: 1.0 };
        let action = inspector_effect_property_action(
            Some(selection),
            effect_id,
            picker.address.clone(),
            PropertyValue::Color(edited),
        )
        .expect("typed Color picker edit action");
        state.dispatch_action(action).expect("edit input black picker");
        let after = AppUiPanelModels::from_app_state(&state);
        assert_eq!(
            after.inspector.effects[0].properties[13].value,
            PropertyValue::Color(edited)
        );
        state
            .dispatch_action(mondrian_editor_state::Action::Undo)
            .expect("undo Color picker edit");
        let undone = AppUiPanelModels::from_app_state(&state);
        assert_eq!(
            undone.inspector.effects[0].properties[13].value,
            PropertyValue::Color(Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 })
        );
    }

    let models = AppUiPanelModels::from_app_state(&state);
    let effect = &models.inspector.effects[0];
    let action = inspector_effect_property_action(
        Some(selection),
        effect.effect_id,
        effect.properties[50].address.clone(),
        PropertyValue::Bool(true),
    )
    .expect("enable viewer split");
    state.dispatch_action(action).unwrap();
    let after = AppUiPanelModels::from_app_state(&state);
    assert_eq!(
        after.inspector.effects[0].properties[50].value,
        PropertyValue::Bool(true)
    );
    state.dispatch_action(mondrian_editor_state::Action::Undo).unwrap();
    let restored = AppUiPanelModels::from_app_state(&state);
    assert_eq!(
        restored.inspector.effects[0].properties[50].value,
        PropertyValue::Bool(false)
    );

    for (index, default, edited) in [
        (53, glam::Vec3::ONE, glam::Vec3::new(0., 1.1, 4.)),
        (54, glam::Vec3::ZERO, glam::Vec3::new(-2., 0.1, 2.)),
    ] {
        let row = &effect.properties[index];
        assert_eq!(row.value, PropertyValue::Vec3(default));
        assert_eq!(row.schema.value_type, PropertyValueType::Vec3);
        assert!(row.is_animatable);
        let action = inspector_effect_property_action(
            Some(selection),
            effect.effect_id,
            row.address.clone(),
            PropertyValue::Vec3(edited),
        )
        .expect("RGB input edit");
        state.dispatch_action(action).unwrap();
        let read = |state: &AppState| {
            AppUiPanelModels::from_app_state(state).inspector.effects[0].properties[index]
                .value
                .clone()
        };
        assert_eq!(read(&state), PropertyValue::Vec3(edited));
        state.dispatch_action(mondrian_editor_state::Action::Undo).unwrap();
        assert_eq!(read(&state), PropertyValue::Vec3(default));
    }
}

#[test]
fn inspector_exposes_integrated_color_transform_grade_pickers_and_add_node_action() {
    use mondrian_timeline::GradeScope;

    let mut state = AppState::new();
    let mut sequence = Sequence::new("integrated-color-inspector");
    let tb = sequence.time_base();
    let clip = Clip::new(AssetId::new(), tt(0, tb), tt(30, tb)).expect("valid clip");
    let clip_id = clip.id;
    let track_id = sequence.video_tracks[0].id;
    sequence.video_tracks[0].add_clip(clip).expect("add clip");
    state.test_set_sequence(Some(sequence));
    let selection = SelectedClipRef { track_id, is_video_track: true, clip_id };
    state.selection.selected_clips.push(selection);

    state
        .dispatch_action(visual_effect_add_to_clip_action(
            VisualEffectAddToClipPayload { clip_id, effect_type: EffectType::IntegratedColor },
        ))
        .expect("add Integrated Color");

    let mut models = AppUiPanelModels::from_app_state(&state);
    assert_eq!(models.inspector.effects.len(), 1);
    let effect = &models.inspector.effects[0];
    assert_eq!(effect.label, "综合调色");
    let fresh_labels = [
        "启用基本校正",
        "输入 LUT",
        "输入 LUT 处理空间",
        "高动态范围",
        "基本校正·HDR 白色",
        "白平衡",
        "颜色·色温",
        "颜色·色调",
        "颜色·饱和度",
        "曝光度",
        "亮度·对比度",
        "高光",
        "阴影",
        "白色",
        "黑色",
        "HDR 高光",
        "自动色阶",
        "自动色阶强度",
        "人脸优先测光",
        "人脸检测模型",
        "启用创意调色",
        "Look",
        "创意·强度",
        "淡化胶片",
        "调整·锐化",
        "自然饱和度",
        "调整·饱和度",
        "色调平衡",
        "启用曲线",
        "色相对饱和度",
        "色相对色相",
        "色相对亮度",
        "亮度对饱和度",
        "饱和度对饱和度",
        "启用 HDR 色轮",
        "色轮·HDR 白色",
        "白场以上过渡范围",
        "阴影色轮",
        "阴影曝光",
        "中间调色轮",
        "中间调曝光",
        "高光色轮",
        "高光曝光",
        "镜面高光色轮",
        "镜面高光曝光",
        "启用 HSL 辅助",
        "设置颜色",
        "添加颜色",
        "移除颜色",
        "显示蒙版",
        "反转蒙版",
        "蒙版降噪",
        "蒙版模糊",
        "更正·色温",
        "更正·色调",
        "更正·对比度",
        "更正·锐化",
        "更正·饱和度",
        "启用晕影",
        "数量",
        "中点",
        "圆度",
        "羽化",
    ];
    assert_eq!(
        effect
            .properties
            .iter()
            .map(|property| property.label.as_str())
            .collect::<Vec<_>>(),
        fresh_labels,
        "fresh Integrated Color shows all six sections in order"
    );
    assert_eq!(
        effect
            .properties
            .iter()
            .map(|property| property.group_label.as_deref())
            .collect::<Vec<_>>(),
        {
            let mut groups = vec![Some("基本校正"); 20];
            groups.extend(vec![Some("创意"); 8]);
            groups.extend(vec![Some("曲线"); 6]);
            groups.extend(vec![Some("HDR 色轮"); 11]);
            groups.extend(vec![Some("HSL 辅助"); 13]);
            groups.extend(vec![Some("晕影"); 5]);
            groups
        },
        "20 Basic, 8 Creative, 6 Curves, 11 HDR Wheels, 13 HSL Secondary, 5 Vignette"
    );
    assert_eq!(
        effect
            .properties
            .iter()
            .map(|property| property.is_animatable)
            .collect::<Vec<_>>(),
        {
            let mut flags = vec![false; 4];
            flags.extend([true; 12]);
            flags.extend([false, true, false, false, false, false]);
            flags.extend([true; 6]);
            flags.extend([false; 7]);
            flags.extend([true; 10]);
            flags.push(false);
            flags.extend([true; 3]);
            flags.extend([false; 2]);
            flags.extend([true; 7]);
            flags.push(false);
            flags.extend([true; 4]);
            flags
        },
        "LUT binding, enums, curves and toggles are static"
    );
    assert_eq!(
        effect
            .properties
            .iter()
            .map(|property| property.value.clone())
            .collect::<Vec<_>>(),
        {
            let g0 = 192.0 / 255.0;
            let anchor = |r: f32, g: f32, b: f32| PropertyValue::Color(Color { r, g, b, a: 1.0 });
            let mut values = vec![
                PropertyValue::Bool(true),
                PropertyValue::Resource(
                    mondrian_core::automation::ParameterResourceReference::Unbound,
                ),
                PropertyValue::Enum("scene_linear".into()),
                PropertyValue::Bool(false),
                PropertyValue::Float(100.0),
                PropertyValue::Color(Color { r: g0, g: g0, b: g0, a: 1.0 }),
                PropertyValue::Float(0.0),
                PropertyValue::Float(0.0),
                PropertyValue::Float(100.0),
                PropertyValue::Float(0.0),
                PropertyValue::Float(0.0),
                PropertyValue::Float(0.0),
                PropertyValue::Float(0.0),
                PropertyValue::Float(0.0),
                PropertyValue::Float(0.0),
                PropertyValue::Float(0.0),
                PropertyValue::Bool(false),
                PropertyValue::Float(50.0),
                PropertyValue::Bool(false),
                PropertyValue::Enum("yunet_2023".to_owned()),
                PropertyValue::Bool(true),
                PropertyValue::Enum("none".to_owned()),
                PropertyValue::Float(100.0),
                PropertyValue::Float(0.0),
                PropertyValue::Float(0.0),
                PropertyValue::Float(0.0),
                PropertyValue::Float(100.0),
                PropertyValue::Float(0.0),
                PropertyValue::Bool(true),
                PropertyValue::Bool(true),
                anchor(0.0, 0.0, 0.0),
                anchor(0.0, 0.0, 0.0),
                anchor(0.0, 0.0, 0.0),
                PropertyValue::Bool(false),
                PropertyValue::Bool(false),
                PropertyValue::Float(0.0),
                PropertyValue::Float(0.0),
                PropertyValue::Float(0.0),
                PropertyValue::Float(0.0),
                PropertyValue::Float(0.0),
                PropertyValue::Float(0.0),
                PropertyValue::Float(100.0),
                PropertyValue::Bool(true),
                PropertyValue::Float(0.0),
                PropertyValue::Float(50.0),
                PropertyValue::Float(0.0),
                PropertyValue::Float(50.0),
            ];
            values.splice(
                29..29,
                vec![PropertyValue::Curve(mondrian_core::NormalizedCurve::flat(0.5).unwrap()); 5],
            );
            values.splice(
                34..34,
                [
                    PropertyValue::Bool(true),
                    PropertyValue::Float(100.0),
                    PropertyValue::Float(100.0),
                    anchor(1., 1., 1.),
                    PropertyValue::Float(0.),
                    anchor(1., 1., 1.),
                    PropertyValue::Float(0.),
                    anchor(1., 1., 1.),
                    PropertyValue::Float(0.),
                    anchor(1., 1., 1.),
                    PropertyValue::Float(0.),
                ],
            );
            assert_eq!(values.len(), 63);
            values
        },
        "workbook defaults in schema order"
    );
    let model_property = &effect.properties[19];
    assert_eq!(model_property.label, "人脸检测模型");
    assert_eq!(model_property.schema.value_type, PropertyValueType::Enum);
    assert_eq!(
        model_property.enum_labels,
        std::collections::BTreeMap::from([("yunet_2023".to_owned(), "YuNet 2023".to_owned())])
    );
    let look_property = &effect.properties[21];
    assert_eq!(look_property.label, "Look");
    assert_eq!(look_property.schema.value_type, PropertyValueType::Enum);
    assert_eq!(
        look_property.enum_labels,
        std::collections::BTreeMap::from([
            ("none".to_owned(), "无".to_owned()),
            ("warm_film".to_owned(), "暖调胶片".to_owned()),
            ("cool_film".to_owned(), "冷调胶片".to_owned()),
            ("faded_matte".to_owned(), "褪色哑光".to_owned()),
            ("high_contrast".to_owned(), "高对比".to_owned()),
            ("bleach_bypass".to_owned(), "漂白旁路".to_owned()),
            ("monochrome".to_owned(), "单色".to_owned()),
            ("teal_orange".to_owned(), "青橙".to_owned()),
        ]),
        "the Look Enum localizes all eight clean-room option labels"
    );
    assert!(
        effect.properties.iter().enumerate().all(
            |(index, property)| matches!(index, 2 | 19 | 21) || property.enum_labels.is_empty()
        ),
        "only the LUT space, face model and Look have menus"
    );
    let color_rows: Vec<_> = effect
        .properties
        .iter()
        .enumerate()
        .filter(|(_, property)| matches!(property.value, PropertyValue::Color(_)))
        .collect();
    assert_eq!(
        color_rows.iter().map(|(index, _)| *index).collect::<Vec<_>>(),
        vec![5, 37, 39, 41, 43, 46, 47, 48],
        "white balance, four HDR wheels, and three HSL anchors"
    );
    assert_eq!(
        color_rows
            .iter()
            .map(|(_, property)| property.label.as_str())
            .collect::<Vec<_>>(),
        vec![
            "白平衡",
            "阴影色轮",
            "中间调色轮",
            "高光色轮",
            "镜面高光色轮",
            "设置颜色",
            "添加颜色",
            "移除颜色"
        ]
    );
    for (index, property) in &color_rows {
        let mut widget = property_panels::effect_property_value_widget(
            &chinese_localizer(),
            property,
            true,
            Some(selection),
            effect.effect_id,
        );
        let picker = widget
            .as_any_mut()
            .unwrap()
            .downcast_mut::<ColorPickerTrigger>()
            .expect("color trigger");
        let expected = if (37..=43).contains(index) {
            ColorPickerAreaMode::Wheel
        } else {
            ColorPickerAreaMode::Square
        };
        assert_eq!(
            picker.picker_mut().area_mode(),
            expected,
            "{}",
            property.label
        );
    }
    assert!(
        !effect.properties.iter().any(|property| matches!(
            property.label.as_str(),
            "基本校正·强度" | "色彩空间" | "自定义图层" | "旧版色调和饱和度" | "亮度"
        )),
        "excluded and absent Brightness rows must not appear"
    );
    for parameter in [
        "basic_intensity",
        "look_color_space",
        "hue_saturation_selector",
        "hue_hue_selector",
        "hue_luminance_selector",
        "luminance_saturation_selector",
        "saturation_saturation_selector",
        "speedgrade_custom_layer",
        "legacy_tone_and_saturation",
    ] {
        assert!(
            !effect.properties.iter().any(|property| property
                .schema
                .parameter_id
                .as_str()
                .ends_with(&format!(".{parameter}"))),
            "excluded row {parameter} must not be shown"
        );
    }
    for (index, parameter) in
        mondrian_effects::INTEGRATED_COLOR_STAGE_C_PARAMETER_IDS.into_iter().enumerate()
    {
        assert!(
            effect.properties[46 + index + usize::from(index >= 12)]
                .schema
                .parameter_id
                .as_str()
                .ends_with(&format!(".{parameter}")),
            "Stage C row {parameter} must be shown at schema index {}",
            46 + index + usize::from(index >= 12)
        );
    }

    let effect_id = effect.effect_id;
    let detection = &effect.properties[18];
    assert_eq!(detection.label, "人脸优先测光");
    let action = inspector_effect_property_action(
        Some(selection),
        effect_id,
        detection.address.clone(),
        PropertyValue::Bool(true),
    )
    .expect("enable face metering");
    state.dispatch_action(action).unwrap();
    let edited = AppUiPanelModels::from_app_state(&state);
    let controls = &edited.inspector.effects[0].properties;
    assert_eq!(controls[18].value, PropertyValue::Bool(true));
    assert_eq!(controls[19].value, PropertyValue::Enum("yunet_2023".into()));
    assert_eq!(controls[16].value, PropertyValue::Bool(false));
    state
        .dispatch_action(mondrian_editor_state::Action::Undo)
        .expect("undo face metering");
    let restored = AppUiPanelModels::from_app_state(&state);
    assert_eq!(
        restored.inspector.effects[0].properties[18].value,
        PropertyValue::Bool(false)
    );

    // A Color edit round-trips through the Inspector action and undo.
    let picker = &effect.properties[5];
    let edited = Color { r: 0.25, g: 0.5, b: 0.75, a: 1.0 };
    let action = inspector_effect_property_action(
        Some(selection),
        effect_id,
        picker.address.clone(),
        PropertyValue::Color(edited),
    )
    .expect("typed Color picker edit action");
    state.dispatch_action(action).expect("edit white balance picker");
    let after = AppUiPanelModels::from_app_state(&state);
    assert_eq!(
        after.inspector.effects[0].properties[5].value,
        PropertyValue::Color(edited)
    );
    state
        .dispatch_action(mondrian_editor_state::Action::Undo)
        .expect("undo Color picker edit");
    let undone = AppUiPanelModels::from_app_state(&state);
    assert_eq!(
        undone.inspector.effects[0].properties[5].value,
        PropertyValue::Color(Color {
            r: 192.0 / 255.0,
            g: 192.0 / 255.0,
            b: 192.0 / 255.0,
            a: 1.0,
        })
    );

    // The HDR wheel and HSL anchor edits use the same typed inspector action
    // and preserve one another's state across undo.
    let wheel = &undone.inspector.effects[0].properties[43];
    assert_eq!(wheel.label, "镜面高光色轮");
    let action = inspector_effect_property_action(
        Some(selection),
        effect_id,
        wheel.address.clone(),
        PropertyValue::Color(edited),
    )
    .unwrap();
    state.dispatch_action(action).expect("edit HDR wheel");
    let after = AppUiPanelModels::from_app_state(&state);
    assert_eq!(
        after.inspector.effects[0].properties[43].value,
        PropertyValue::Color(edited)
    );
    state.dispatch_action(mondrian_editor_state::Action::Undo).expect("undo wheel");
    let undone = AppUiPanelModels::from_app_state(&state);
    assert_eq!(
        undone.inspector.effects[0].properties[43].value,
        PropertyValue::Color(Color::WHITE)
    );
    let anchor_index = 46;
    let anchor_picker = &undone.inspector.effects[0].properties[anchor_index];
    assert_eq!(anchor_picker.label, "设置颜色");
    let anchor_edited = Color { r: 0.9, g: 0.2, b: 0.1, a: 1.0 };
    let anchor_action = inspector_effect_property_action(
        Some(selection),
        effect_id,
        anchor_picker.address.clone(),
        PropertyValue::Color(anchor_edited),
    )
    .expect("typed HSL anchor Color edit action");
    state.dispatch_action(anchor_action).expect("edit HSL set color picker");
    let after_anchor = AppUiPanelModels::from_app_state(&state);
    assert_eq!(
        after_anchor.inspector.effects[0].properties[anchor_index].value,
        PropertyValue::Color(anchor_edited)
    );
    state
        .dispatch_action(mondrian_editor_state::Action::Undo)
        .expect("undo HSL anchor Color edit");
    let undone = AppUiPanelModels::from_app_state(&state);
    assert_eq!(
        undone.inspector.effects[0].properties[anchor_index].value,
        PropertyValue::Color(Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 })
    );

    // The Show Mask Bool round-trips through the Inspector property action and
    // undo (generic static toggle, not a color picker).
    let mask_index = 49;
    let mask_property = &undone.inspector.effects[0].properties[mask_index];
    assert_eq!(mask_property.label, "显示蒙版");
    assert_eq!(mask_property.value, PropertyValue::Bool(false));
    let mask_action = inspector_effect_property_action(
        Some(selection),
        effect_id,
        mask_property.address.clone(),
        PropertyValue::Bool(true),
    )
    .expect("typed Show Mask Bool toggle action");
    state.dispatch_action(mask_action).expect("toggle Show Mask");
    let after_mask = AppUiPanelModels::from_app_state(&state);
    assert_eq!(
        after_mask.inspector.effects[0].properties[mask_index].value,
        PropertyValue::Bool(true)
    );
    state
        .dispatch_action(mondrian_editor_state::Action::Undo)
        .expect("undo Show Mask toggle");
    let undone = AppUiPanelModels::from_app_state(&state);
    assert_eq!(
        undone.inspector.effects[0].properties[mask_index].value,
        PropertyValue::Bool(false)
    );

    // The Look Enum round-trips through the same typed Inspector property
    // action and undo.
    let look_picker = &undone.inspector.effects[0].properties[21];
    assert_eq!(look_picker.value, PropertyValue::Enum("none".to_owned()));
    let look_action = inspector_effect_property_action(
        Some(selection),
        effect_id,
        look_picker.address.clone(),
        PropertyValue::Enum("teal_orange".to_owned()),
    )
    .expect("typed Look Enum edit action");
    state.dispatch_action(look_action).expect("edit Look enum");
    let after_look = AppUiPanelModels::from_app_state(&state);
    assert_eq!(
        after_look.inspector.effects[0].properties[21].value,
        PropertyValue::Enum("teal_orange".to_owned())
    );
    state
        .dispatch_action(mondrian_editor_state::Action::Undo)
        .expect("undo Look enum edit");
    let undone = AppUiPanelModels::from_app_state(&state);
    assert_eq!(
        undone.inspector.effects[0].properties[21].value,
        PropertyValue::Enum("none".to_owned())
    );

    // The shared widget layer renders the eight Color rows with eight additional
    // ColorPickers (the existing ColorPickerTrigger + Eyedropper route). Compare
    // against a baseline that removes only the effect rows, so unrelated
    // inspector pickers (if any) do not affect the count.
    let localizer = chinese_localizer();
    let mut baseline_model = undone.inspector.clone();
    baseline_model.effects.clear();
    let mut baseline_panel = inspector_panel(&baseline_model, &localizer);
    baseline_panel.layout(Rect::new(0.0, 0.0, 380.0, 3000.0));
    let baseline_nodes = mondrian_ui_core::widget::collect_accessibility_nodes(&baseline_panel);
    let baseline_color_pickers = baseline_nodes
        .iter()
        .filter(|node| node.role == mondrian_ui_core::AccessibilityRole::ColorPicker)
        .count();
    let mut panel = inspector_panel(&undone.inspector, &localizer);
    panel.layout(Rect::new(0.0, 0.0, 380.0, 3000.0));
    let nodes = mondrian_ui_core::widget::collect_accessibility_nodes(&panel);
    assert_eq!(
        nodes
            .iter()
            .filter(|node| node.role == mondrian_ui_core::AccessibilityRole::ColorPicker)
            .count(),
        baseline_color_pickers + 8,
        "eight additional ColorPicker affordances for the eight Color rows"
    );

    // The add-node allowlist reaches the new effect from the grade hierarchy;
    // its label is the localized 综合调色 and there is exactly one entry.
    state
        .dispatch_action(
            ProductAction::Grade(GradeProductAction::CreateDefinition(
                GradeCreateDefinitionPayload {
                    name: "Integrated Color Grade".to_owned(),
                    assign_to: Some(GradeScope::Clip(clip_id)),
                },
            ))
            .into_external_action(),
        )
        .expect("create clip grade");
    models = AppUiPanelModels::from_app_state(&state);
    let add_labels = models
        .inspector
        .grade
        .add_node_actions
        .iter()
        .map(|action| action.label.as_str())
        .collect::<Vec<_>>();
    assert!(
        add_labels.contains(&"综合调色"),
        "add-node allowlist must expose 综合调色: {add_labels:?}"
    );
    assert_eq!(
        add_labels.iter().filter(|label| **label == "综合调色").count(),
        1,
        "one add-node action for the new effect"
    );

    // Display only persisted rows when inspecting an invalid snapshot.
    // Evaluation must reject every incomplete or extra field set.
    let layout_error = |node: &mondrian_effects::EffectNode| {
        let error = mondrian_effects::integrated_color::integrated_stages(
            node,
            TimelineTime::ZERO,
            mondrian_core::WorkingColorSpace::LinearRec709,
        )
        .expect_err("malformed integrated color snapshot");
        let mondrian_effects::IntegratedColorError::InvalidBag { reason } = error else {
            panic!("expected a layout diagnostic, got {error:?}");
        };
        reason
    };
    {
        let sequence = state.active_sequence_mut_uncommitted().expect("sequence");
        let mut properties = mondrian_effects::instantiate_effect_node(EffectType::IntegratedColor)
            .expect("fresh Integrated Color")
            .properties;
        for parameter in &mondrian_effects::INTEGRATED_COLOR_PARAMETER_IDS[20..] {
            assert!(
                properties
                    .remove_property(&EffectType::IntegratedColor.property_path(parameter))
                    .is_some(),
                "remove stored post-Stage-A row {parameter}"
            );
        }
        assert_eq!(properties.iter().count(), 20);
        sequence.video_tracks[0].clips[0].effects[0].properties = properties;
    }
    {
        let stored =
            &state.active_sequence().expect("sequence").video_tracks[0].clips[0].effects[0];
        assert!(layout_error(stored).contains("look"));
        let models = AppUiPanelModels::from_app_state(&state);
        let effect = &models.inspector.effects[0];
        assert_eq!(
            effect.properties.len(),
            20,
            "Stage A bag shows only its 20 stored rows"
        );
        assert_eq!(
            effect
                .properties
                .iter()
                .map(|property| property.label.as_str())
                .collect::<Vec<_>>(),
            fresh_labels[..20].to_vec()
        );
        assert!(effect
            .properties
            .iter()
            .all(|property| property.group_label.as_deref() == Some("基本校正")));
        assert!(
            effect
                .properties
                .iter()
                .enumerate()
                .all(|(index, property)| property.enum_labels.is_empty() != matches!(index, 2 | 19)),
            "Stage A stored-only rows synthesize no Look menu"
        );
        assert!(effect.properties.iter().all(|property| property.label != "Look"));
        assert!(effect
            .properties
            .iter()
            .all(|property| property.label != "设置颜色" && property.label != "数量"));
    }

    // Saved 28-key Stage A+B bag: Inspector shows exactly the stored Basic
    // Correction + Creative rows (localized Look menu) and synthesizes none of
    // the sixteen Stage C rows.
    {
        let sequence = state.active_sequence_mut_uncommitted().expect("sequence");
        let mut properties = mondrian_effects::instantiate_effect_node(EffectType::IntegratedColor)
            .expect("fresh Integrated Color")
            .properties;
        for &parameter in &mondrian_effects::INTEGRATED_COLOR_PARAMETER_IDS[28..] {
            assert!(
                properties
                    .remove_property(&EffectType::IntegratedColor.property_path(parameter))
                    .is_some(),
                "remove stored Stage C row {parameter}"
            );
        }
        assert_eq!(properties.iter().count(), 28);
        sequence.video_tracks[0].clips[0].effects[0].properties = properties;
    }
    {
        let stored =
            &state.active_sequence().expect("sequence").video_tracks[0].clips[0].effects[0];
        assert!(layout_error(stored).contains("hsl_set_color"));
        let models = AppUiPanelModels::from_app_state(&state);
        let effect = &models.inspector.effects[0];
        assert_eq!(
            effect.properties.len(),
            28,
            "Stage A+B bag shows only its 28 stored rows"
        );
        assert_eq!(
            effect
                .properties
                .iter()
                .map(|property| property.label.as_str())
                .collect::<Vec<_>>(),
            fresh_labels[..28].to_vec()
        );
        assert_eq!(
            effect
                .properties
                .iter()
                .map(|property| property.group_label.as_deref())
                .collect::<Vec<_>>(),
            {
                let mut groups = vec![Some("基本校正"); 20];
                groups.extend(vec![Some("创意"); 8]);
                groups
            }
        );
        assert_eq!(
            effect.properties[21].enum_labels,
            std::collections::BTreeMap::from([
                ("none".to_owned(), "无".to_owned()),
                ("warm_film".to_owned(), "暖调胶片".to_owned()),
                ("cool_film".to_owned(), "冷调胶片".to_owned()),
                ("faded_matte".to_owned(), "褪色哑光".to_owned()),
                ("high_contrast".to_owned(), "高对比".to_owned()),
                ("bleach_bypass".to_owned(), "漂白旁路".to_owned()),
                ("monochrome".to_owned(), "单色".to_owned()),
                ("teal_orange".to_owned(), "青橙".to_owned()),
            ]),
            "stored Stage B bag still localizes the Look menu"
        );
        assert!(effect
            .properties
            .iter()
            .all(|property| property.group_label.as_deref() != Some("HSL 辅助")));
        assert!(effect
            .properties
            .iter()
            .all(|property| property.group_label.as_deref() != Some("晕影")));
        assert!(effect
            .properties
            .iter()
            .all(|property| property.label != "设置颜色" && property.label != "数量"));
    }

    // An unexpected LUT strength row remains visible for diagnosis. It cannot
    // synthesize missing rows or satisfy the integrated definition.
    {
        let sequence = state.active_sequence_mut_uncommitted().expect("sequence");
        let mut properties = mondrian_effects::instantiate_effect_node(EffectType::IntegratedColor)
            .expect("fresh Integrated Color")
            .properties;
        for parameter in &mondrian_effects::INTEGRATED_COLOR_PARAMETER_IDS[20..] {
            assert!(
                properties
                    .remove_property(&EffectType::IntegratedColor.property_path(parameter))
                    .is_some(),
                "remove stored post-Stage-A row {parameter}"
            );
        }
        let stale = mondrian_core::automation::PropertyDescriptor::new(
            EffectType::IntegratedColor.property_path("input_lut_strength"),
            "输入 LUT 强度",
            PropertyValue::Float(0.0),
        );
        properties.upsert(mondrian_core::automation::AnimatedProperty::from_descriptor(stale));
        assert_eq!(properties.iter().count(), 21);
        sequence.video_tracks[0].clips[0].effects[0].properties = properties;
    }
    {
        let stored =
            &state.active_sequence().expect("sequence").video_tracks[0].clips[0].effects[0];
        let reason = layout_error(stored);
        assert!(reason.contains("input_lut_strength"), "{reason}");
        let models = AppUiPanelModels::from_app_state(&state);
        let effect = &models.inspector.effects[0];
        assert_eq!(effect.properties.len(), 21);
        let mut expected_stale_labels = fresh_labels[..20].to_vec();
        expected_stale_labels.push("输入 LUT 强度");
        assert_eq!(
            effect
                .properties
                .iter()
                .map(|property| property.label.as_str())
                .collect::<Vec<_>>(),
            expected_stale_labels
        );
        assert!(
            effect
                .properties
                .iter()
                .all(|property| property.group_label.as_deref() != Some("创意")),
            "stale bag synthesizes no Creative group rows"
        );
        assert!(effect
            .properties
            .iter()
            .enumerate()
            .all(|(index, property)| property.enum_labels.is_empty() != matches!(index, 2 | 19)));
        assert!(effect.properties.iter().all(|property| property.label != "Look"));
    }

    // Malformed 29-key partial Stage C bag (Stage A+B + Show Mask only): the
    // Inspector shows only the 29 stored rows in workbook order, localizes the
    // stored Look menu and the stored Show Mask label, and never synthesizes the
    // fifteen missing Stage C controls. The dialect gate names the missing keys.
    {
        let sequence = state.active_sequence_mut_uncommitted().expect("sequence");
        let mut properties = mondrian_effects::instantiate_effect_node(EffectType::IntegratedColor)
            .expect("fresh Integrated Color")
            .properties;
        for &parameter in &mondrian_effects::INTEGRATED_COLOR_PARAMETER_IDS[28..] {
            if parameter == "hsl_show_mask" {
                continue;
            }
            assert!(
                properties
                    .remove_property(&EffectType::IntegratedColor.property_path(parameter))
                    .is_some(),
                "remove missing Stage C row {parameter}"
            );
        }
        assert_eq!(properties.iter().count(), 29);
        sequence.video_tracks[0].clips[0].effects[0].properties = properties;
    }
    {
        let stored =
            &state.active_sequence().expect("sequence").video_tracks[0].clips[0].effects[0];
        let reason = layout_error(stored);
        assert!(reason.contains("hsl_add_color"), "{reason}");
        assert!(reason.contains("vignette_feather"), "{reason}");
        assert!(reason.contains("hsl_invert_mask"), "{reason}");
        let models = AppUiPanelModels::from_app_state(&state);
        let effect = &models.inspector.effects[0];
        assert_eq!(
            effect.properties.len(),
            29,
            "malformed partial shows stored rows only"
        );
        let mut expected_partial_labels = fresh_labels[..28].to_vec();
        expected_partial_labels.push("显示蒙版");
        assert_eq!(
            effect
                .properties
                .iter()
                .map(|property| property.label.as_str())
                .collect::<Vec<_>>(),
            expected_partial_labels
        );
        assert_eq!(
            effect
                .properties
                .iter()
                .map(|property| property.group_label.as_deref())
                .collect::<Vec<_>>(),
            {
                let mut groups = vec![Some("基本校正"); 20];
                groups.extend(vec![Some("创意"); 8]);
                groups.push(Some("HSL 辅助"));
                groups
            }
        );
        assert_eq!(
            effect.properties[21].enum_labels.len(),
            8,
            "stored Look menu still localizes all eight options"
        );
        assert_eq!(
            effect.properties[28].value,
            PropertyValue::Bool(false),
            "stored Show Mask Bool keeps its default value"
        );
        for missing in &fresh_labels[28..] {
            if *missing == "显示蒙版" {
                continue;
            }
            assert!(
                effect.properties.iter().all(|property| property.label.as_str() != *missing),
                "malformed partial must not synthesize missing row {missing}"
            );
        }
        assert!(effect
            .properties
            .iter()
            .all(|property| property.group_label.as_deref() != Some("晕影")));
        assert!(effect
            .properties
            .iter()
            .all(|property| property.label != "输入 LUT 强度" && property.label != "数量"));
    }
}
