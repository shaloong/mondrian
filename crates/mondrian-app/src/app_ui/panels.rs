//! Panel adapters for the app UI shell.
//!
//! These adapters translate application-facing panel concepts into generic
//! `mondrian-ui-widgets` view models. Demo data is kept behind explicit model
//! factories so typed `AppState` view-model adapters can replace it without
//! changing dock layout or widget construction.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use mondrian_assets::library::FolderRecord;
#[cfg(test)]
use mondrian_assets::AssetMediaProbeCandidate;
use mondrian_assets::{AssetKind, AssetLibrary, AssetRecord};
use mondrian_core::automation::{
    AnimationParameterAddress, InterpolationType, KeyframeInterpolation, NormalizedCurve,
    NormalizedCurvePoint, ParameterInterpolation, ParameterResourceReference, ParameterSchema,
    PropertyValue, PropertyValueType, QualifierSample, QualifierSampleOperation,
    QualifierSampleSet, MAX_QUALIFIER_SAMPLES,
};
use mondrian_core::display_labels::{color_space_label, frame_rate_label};
use mondrian_core::effect_data::{EffectNode, EffectType};
use mondrian_core::mask_data::{
    MaskParticipation, MaskTrackingDirection, MaskTrackingModel, MaskTrackingSettings,
};
use mondrian_core::types::{
    AssetId, AudioComponentEditId, AudioSourceComponentId, BlendMode, ClipId, ClipLinkGroupId,
    ColorSpace, EffectId, JobId, KeyframeId, MaskId, Rational, SequenceId, TrackId,
    VideoTransitionId,
};
use mondrian_core::{
    AudioChannelLayout, Color, DynamicHdrMetadataFamily, FramePosition, FrameRounding,
    ParameterUnit, SampleAspectRatio, SignalLegalizer, TimeScale, TimelineDisplayContract,
    TimelineDisplayFormat, TimelineTime, TimelineTimeRange, WorkingColorSpace,
};
use mondrian_editor_state::state::{PanelKind, WorkspacePreset};
use mondrian_editor_state::Action;
use mondrian_effects::{
    effect_display_name, effect_library_types, BezierPoint, MaskShape, MaskShapeInterpolation,
};
use mondrian_export::delivery::resolve_export_delivery;
use mondrian_export::preset::{
    AudioCodecConfig, Av1Profile, AvcIntraClass, BuiltinExportPreset, Container, DnxHrProfile,
    ExportAlphaMode, ExportArtifactEncoding, ExportChromaSampling, ExportColorTarget,
    ExportParameter, ExportPreset, H264Profile, HevcProfile, ImageSequenceFormat, ProResProfile,
    ProfessionalDeliveryProfile, Resolution as ExportResolution, TimelineExportRange,
    UncompressedVideoFormat, VideoCodecConfig, VideoRateControl,
};
use mondrian_export::queue::{
    ExportColorHealthSeverity, ExportJobColorDiagnostics, ExportProgress, ExportProgressDetail,
    ExportProgressPhase, JobStatus,
};
use mondrian_export::{VideoCodingStructure, VideoSceneCutPolicy};
use mondrian_media::info::ChannelLayout;
use mondrian_media::{
    AudioStreamInfo, VideoColorDiagnosticIssueAggregate, VideoColorDiagnosticIssueSummary,
};
use mondrian_timeline::audio::{
    AudioComponentEdit, AudioComponentSource, AudioFade, AudioFadeCurve, AUDIO_GAIN_DB_MAX,
    AUDIO_GAIN_DB_MIN,
};
use mondrian_timeline::clip::{Clip, Transform2D};
use mondrian_timeline::sequence::{
    DeliveryBitDepth, InputColorResolutionSource, MissingColorMetadataPolicy, Sequence, VideoRange,
};
use mondrian_timeline::track::Track;
use mondrian_timeline::VideoTransitionType;
use mondrian_timeline::{
    AudioComponentMutation, DynamicHdrAuthorEdit, DynamicHdrDeliveryIntent,
    EffectRelativePlacement, MaskRelativePlacement, TrackRelativePlacement,
};
use mondrian_ui_core::types::SplitDirection;
use mondrian_ui_core::Widget;
use mondrian_ui_core::{DragPayload, RasterImageColorSpace};
use mondrian_ui_theme::current_theme;
use mondrian_ui_widgets::dock_splitter::DockSplitter;
use mondrian_ui_widgets::dock_tab_bar::TabInfo;
use mondrian_ui_widgets::NumberInput;
use mondrian_ui_widgets::{
    AssetGrid, AssetGridBadgeTone, AssetGridDropOutcome, AssetGridItem, Button, Checkbox,
    ColorPickerAreaMode, ColorPickerTrigger, CurveEdit, CurveEditor, CurvePoint, CurvePointPolicy,
    DockPanel, DockPanelDropArea, Dropdown, FlexChild, FlexContainer, Label, MenuItem,
    MultilineTextInput, NodeGraphEdge, NodeGraphNode, NodeGraphView, PanelList, PanelListItem,
    PropertyPanel, PropertyPanelOptions, PropertyRow, PropertySection, RasterImage, ScrollView,
    Slider, TextInput, TimelineAssetDrop, TimelineClip, TimelineClipKind, TimelineClipMove,
    TimelineClipRef, TimelineClipSelectionMode, TimelineClipTrim, TimelineCutRef,
    TimelineEditCommand, TimelineFileDrop, TimelineInOutPoint, TimelineSeek,
    TimelineSeekSource as WidgetTimelineSeekSource, TimelineToolbarIconSlot, TimelineTrack,
    TimelineTrackControl, TimelineTrackControlIconSlot, TimelineTrackMove, TimelineTrackRef,
    TimelineTransition, TimelineTransitionRef, TimelineTransitionResize, TimelineTrimEdge,
    TimelineView, VideoScopesSettings, VideoScopesSurface, VideoScopesTextureSet,
    ViewerCanvasBackground, ViewerClipTransform, ViewerClipTransformEdit, ViewerComparisonLayout,
    ViewerComparisonReference, ViewerControl, ViewerFrameContent, ViewerPowerWindow,
    ViewerPowerWindowBezierPoint, ViewerPowerWindowShape, ViewerStatusTone, ViewerSurface,
    WaveformDisplay,
};

use super::mask_editor::{MaskEditorAction, MaskEditorEdit, MaskEditorSettings, MaskEditorTarget};
use crate::app::exporting::{builtin_export_presets, export_preset_extension};
use crate::app::preview_unavailability::{PreviewUnavailability, PreviewUnavailabilityDisposition};
use crate::app::product_action::{
    GradeAddEffectPayload, GradeCreateDefinitionPayload, GradeProductAction, ProductAction,
};
pub use crate::app::thumbnail_service::{
    ThumbnailFailure as AssetThumbnailFailure,
    ThumbnailFailureReason as AssetThumbnailFailureReason,
};
use crate::app::ui_actions::{
    app_shell_export_output_dialog_action, app_shell_import_media_dialog_action_with_target,
    app_shell_install_clap_library_dialog_action, app_shell_install_vst3_binary_dialog_action,
    app_shell_install_vst3_bundle_dialog_action, app_shell_interpret_asset_dialog_action,
    app_shell_relink_asset_dialog_action, app_shell_relocate_panel_action,
    app_shell_reveal_in_file_manager_action, app_shell_scopes_settings_changed_action,
    assets_create_adjustment_layer_action, assets_create_folder_action,
    assets_create_solid_color_action, assets_delete_asset_action, assets_delete_folder_action,
    assets_delete_selection_action, assets_import_files_action, assets_move_asset_action,
    assets_move_folder_action, assets_move_selection_action, assets_open_folder_action,
    assets_prepare_drag_action, assets_rebind_audio_component_action,
    assets_refresh_audio_components_action, assets_rename_asset_action,
    assets_rename_folder_action, assets_set_proxy_mode_action, clip_edit_numeric_curve_action,
    clip_set_enabled_action, clip_set_solid_color_action, clip_write_parameter_values_action,
    export_cancel_action, export_clear_terminal_history_action, export_edit_draft_action,
    timeline_clear_in_out_points_action, timeline_drop_asset_action, timeline_drop_file_action,
    timeline_extract_range_action, timeline_lift_range_action, timeline_link_selected_clips_action,
    timeline_move_clip_action, timeline_open_nested_sequence_action,
    timeline_roll_selected_cut_to_playhead_action, timeline_seek_with_source_action,
    timeline_select_clip_action, timeline_set_in_out_point_action,
    timeline_set_selected_clips_enabled_action, timeline_trim_clips_action,
    timeline_trim_selected_clips_to_playhead_action, timeline_unlink_selected_clips_action,
    track_add_action, track_move_action, track_set_author_control_action,
    track_set_edit_policy_action, video_transition_create_cross_dissolve_action,
    video_transition_select_action, video_transition_set_range_action,
    viewer_set_preview_resolution_scale_action, viewer_set_zoom_scale_action,
    visual_effect_add_to_clip_action, visual_effect_edit_numeric_curve_action,
    visual_effect_remove_action, visual_effect_reorder_action, visual_effect_select_action,
    visual_effect_set_enabled_action, visual_effect_toggle_current_key_action,
    visual_mask_add_to_clip_action, visual_mask_cancel_tracking_action,
    visual_mask_recompute_tracking_action, visual_mask_remove_action, visual_mask_reorder_action,
    visual_mask_select_action, visual_mask_set_enabled_action, visual_mask_set_locked_action,
    visual_mask_set_shape_animation_enabled_action, visual_mask_start_tracking_action,
    visual_mask_write_shape_action, AppShellInputColorPipelineDiagnostics,
    AppShellInterpretAssetDialogPayload, AppShellRelinkAssetDialogPayload,
    AppShellRelocatePanelPayload, AppShellRevealInFileManagerPayload,
    AppShellVideoSignalDiagnostics, AssetsCreateAssetPayload, AssetsCreateFolderPayload,
    AssetsDeleteAssetPayload, AssetsDeleteFolderPayload, AssetsDeleteSelectionPayload,
    AssetsImportFilesPayload, AssetsMoveAssetPayload, AssetsMoveFolderPayload,
    AssetsMoveSelectionPayload, AssetsOpenFolderPayload, AssetsPrepareDragPayload,
    AssetsRebindAudioComponentPayload, AssetsRefreshAudioComponentsPayload,
    AssetsRenameAssetPayload, AssetsRenameFolderPayload, AssetsSetProxyModePayload,
    ClipCurveAuthorPoint, ClipCurveEditPayload, ClipEditNumericCurvePayload, ClipSetEnabledPayload,
    ClipSetSolidColorPayload, ClipWriteParameterValuesPayload, DockDropAreaPayload,
    ExportDraftEdit, ExportOutputDialogPayload, ImportMediaDialogPayload, ParameterValueWrite,
    SequenceTargetPayload, TimelineClipSelectionModePayload, TimelineDropAssetPayload,
    TimelineDropFilePayload, TimelineExportRequest, TimelineInOutPointKind,
    TimelineMoveClipPayload, TimelineSeekSource as AppTimelineSeekSource,
    TimelineSelectClipPayload, TimelineSetInOutPointPayload, TimelineTrimClipsPayload,
    TimelineTrimPayloadEdge, TrackAddKind, TrackAddPayload, TrackAuthorControl,
    TrackEditPolicyControl, TrackMovePayload, TrackSetAuthorControlPayload,
    TrackSetEditPolicyPayload, VideoTransitionCreateCrossDissolvePayload,
    VideoTransitionHandlePolicy, VideoTransitionSetRangePayload, VideoTransitionTargetPayload,
    ViewerSetPreviewResolutionScalePayload, ViewerSetZoomScalePayload,
    VisualEffectAddToClipPayload, VisualEffectEditNumericCurvePayload,
    VisualEffectParameterTargetPayload, VisualEffectReorderPayload, VisualEffectSetEnabledPayload,
    VisualEffectTargetPayload, VisualMaskAddToClipPayload, VisualMaskReorderPayload,
    VisualMaskSetEnabledPayload, VisualMaskSetLockedPayload,
    VisualMaskSetShapeAnimationEnabledPayload, VisualMaskStartTrackingPayload,
    VisualMaskTargetPayload, VisualMaskWriteShapePayload,
};
#[cfg(test)]
use crate::app::ui_actions::{
    visual_effect_set_parameter_value_action, VisualEffectSetParameterValuePayload,
};
use crate::app::waveform_service::AudioWaveformSource;
use crate::app::{
    AppMessage, AppState, SelectedClipRef, SelectedVideoTransitionRef, VideoTransitionHandleState,
};
use crate::app_ui::action_availability::app_state_action_enabled;
use crate::app_ui::audio_automation::{
    audio_keyframe_interpolation, component_automation_viewport, project_audio_automation,
    AudioAutomationCurveModel,
};
use crate::app_ui::audio_component_mapping::{
    audio_component_mutation_action, project_audio_channel_mapping,
    with_audio_channel_mapping_rows, AudioChannelMappingModel,
};
use crate::app_ui::audio_mixer::{
    create_bus_action as audio_mixer_create_bus_action,
    create_route_action as audio_mixer_create_route_action,
    fader_target as audio_mixer_fader_target, input_trim_target as audio_mixer_input_trim_target,
    remove_bus_action as audio_mixer_remove_bus_action,
    remove_route_action as audio_mixer_remove_route_action,
    rename_bus_action as audio_mixer_rename_bus_action,
    rewire_route_action as audio_mixer_rewire_route_action,
    route_gain_target as audio_mixer_route_gain_target,
    set_route_enabled_action as audio_mixer_set_route_enabled_action,
    set_track_mute_action as audio_mixer_set_track_mute_action,
    set_track_solo_action as audio_mixer_set_track_solo_action, AudioMixerChannelKind,
    AudioMixerGainModel, AudioMixerPanelModel,
};
use crate::app_ui::audio_processor_rack::{
    append_clap_insert_options, append_vst3_insert_options,
    bypass_action as audio_processor_bypass_action, clip_processing_scope_racks,
    insert_option_action as audio_processor_insert_option_action,
    move_before_action as audio_processor_move_before_action,
    move_to_end_action as audio_processor_move_to_end_action,
    rebind_native_action as audio_processor_rebind_native_action,
    remove_action as audio_processor_remove_action,
    set_static_parameter_action as audio_processor_set_static_parameter_action,
    AudioProcessorRackModel,
};
use crate::app_ui::icons::AppIcon;
use crate::app_ui::inspector_source_timing::{
    inspector_hold_action, inspector_rate_action, inspector_source_timing_model,
};
pub use crate::app_ui::inspector_source_timing::{
    InspectorSourceTimingMode, InspectorSourceTimingModel,
};
use crate::app_ui::localization::{
    builtin_effect_message_id, effect_category_message_id, export_progress_phase_message_id,
    AppUiLocale, Localizer,
};
use crate::app_ui::preview_scale::normalize_preview_resolution_scale;
use crate::app_ui::resource_dialog::InspectorPropertyTarget;
use crate::app_ui::shortcuts::shortcut_label_for_action;
use crate::app_ui::workspace_layout::AppUiWorkspaceLayout;

/// Supplies already-decoded thumbnails for asset-grid cards.
///
/// Implementations may cache, schedule background work, or return `None` while
/// a thumbnail is unavailable. The panel adapter stays read-only and never
/// decodes media directly.
pub trait AssetThumbnailSource {
    /// Return the current thumbnail lifecycle state for an asset.
    fn thumbnail_for_asset(&self, asset: &AssetRecord) -> AssetThumbnailState;
}

/// Read-only auxiliary-input advisory returned by a Viewer preview source.
pub use crate::app::preview_timeline_execution::auxiliary_projection::PreviewAuxiliaryNotice as ViewerAuxiliaryNotice;

/// Supplies render-ready viewer preview frames for the active application state.
///
/// Implementations own preview caching, media decode, and render-plan execution.
/// Panel models only receive immutable renderer-ready frame content.
pub trait ViewerPreviewSource {
    /// Return the current viewer preview lifecycle state.
    fn viewer_preview_for_state(&self, state: &AppState) -> ViewerPreviewState;

    /// Return the latest color-management rejection for the current viewer request.
    fn viewer_color_rejection(&self) -> Option<ViewerPreviewColorRejectionModel> {
        None
    }

    /// Return the current color pipeline health status for the viewer.
    fn viewer_color_pipeline_status(&self) -> Option<ViewerColorPipelineStatus> {
        None
    }

    /// Optional advisories for the exact current frame.
    fn viewer_auxiliary_notices(&self, _state: &AppState) -> Vec<ViewerAuxiliaryNotice> {
        Vec::new()
    }
}

/// Current viewer preview lifecycle state for the active frame.
#[derive(Debug, Clone)]
pub enum ViewerPreviewState {
    /// No preview frame is expected for the current state.
    Unavailable(PreviewUnavailability),
    /// The active Sequence evaluates to a valid transparent canvas.
    Transparent,
    /// A previously presented transparent canvas remains visible while the
    /// current demand awaits exact presentation authority.
    StaleTransparent,
    /// Output awaits its first UI admission, is queued, or is rendering/decoding.
    Loading,
    /// The requested frame is not ready, so the viewer may keep the previous frame visible.
    Stale(ViewerFrameContent),
    /// A render-ready frame is available for the current playhead frame.
    Ready(ViewerFrameContent),
}

/// Viewer-facing color pipeline health status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewerColorPipelineStatus {
    /// All composites stayed on the float/linear path with no GPU blockers.
    FloatLinear,
    /// At least one composite required the legacy RGBA8 path.
    LegacyRgba8 { legacy_reasons: u64 },
    /// GPU color path has blockers preventing native GPU execution.
    GpuBlocked { gpu_blockers: u64 },
}

/// Viewer-facing color-management rejection details.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewerPreviewColorRejectionModel {
    /// Asset that could not be interpreted for preview.
    pub asset_id: AssetId,
    /// Media path shown in the viewer diagnostic.
    pub path: PathBuf,
    /// Active missing-metadata policy.
    pub missing_metadata_policy: MissingColorMetadataPolicy,
    /// Input color-resolution branch that rejected the media.
    pub source: InputColorResolutionSource,
    /// Clip/media color-space override in effect, if any.
    pub override_color_space: Option<ColorSpace>,
    /// Validated metadata identity that was eligible to drive pixels.
    pub executable_color_space: Option<ColorSpace>,
    /// Sequence working color space active during the decision.
    pub working_color_space: WorkingColorSpace,
    /// Compact media diagnostic summary.
    pub diagnostic_summary: String,
    /// Machine-readable media diagnostic issue summary.
    pub diagnostic_issue_summary: VideoColorDiagnosticIssueSummary,
}

/// Current thumbnail lifecycle state for one asset card.
#[derive(Debug, Clone)]
pub enum AssetThumbnailState {
    /// No thumbnail is expected for this asset.
    Unavailable,
    /// A thumbnail request has been queued or is currently decoding.
    Loading,
    /// A thumbnail was expected but could not be loaded.
    Failed(AssetThumbnailFailure),
    /// A render-ready thumbnail is available.
    Ready(RasterImage),
    /// An alternate representative sample is shown with its original failure.
    Degraded {
        image: RasterImage,
        failure: AssetThumbnailFailure,
    },
}

/// Complete set of view models needed by the app UI panel shell.
#[derive(Debug, Clone)]
pub struct AppUiPanelModels {
    pub(crate) author_control_scope:
        Option<(mondrian_editor_state::AuthoringSessionId, SequenceId)>,
    locale: AppUiLocale,
    panel_titles: HashMap<PanelKind, String>,
    pub assets: AssetGridModel,
    pub effects: PanelListModel,
    pub viewer: ViewerPanelModel,
    pub scopes: ScopesPanelModel,
    pub timeline: TimelinePanelModel,
    pub inspector: InspectorPanelModel,
    pub(crate) mixer: AudioMixerPanelModel,
    pub export: ExportPanelModel,
    pub node_graph: NodeGraphPanelModel,
}

impl AppUiPanelModels {
    /// Snapshot the current application state into app UI panel models.
    ///
    /// This is a read-only boundary: widgets receive generic view models and
    /// emit actions, while domain mutations stay in `AppState` handlers.
    pub fn from_app_state(state: &AppState) -> Self {
        Self::from_app_state_with_asset_folder(state, None)
    }

    /// Snapshot app state while keeping shell-local asset browser navigation.
    pub fn from_app_state_with_asset_folder(
        state: &AppState,
        asset_folder_id: Option<&str>,
    ) -> Self {
        Self::from_app_state_with_asset_folder_and_thumbnails(state, asset_folder_id, None)
    }

    /// Snapshot app state with an optional thumbnail source for asset cards.
    pub fn from_app_state_with_asset_folder_and_thumbnails(
        state: &AppState,
        asset_folder_id: Option<&str>,
        thumbnails: Option<&dyn AssetThumbnailSource>,
    ) -> Self {
        Self::from_app_state_with_asset_folder_thumbnails_and_preview(
            state,
            asset_folder_id,
            thumbnails,
            None,
        )
    }

    /// Snapshot app state with optional thumbnail and viewer preview sources.
    pub fn from_app_state_with_asset_folder_thumbnails_and_preview(
        state: &AppState,
        asset_folder_id: Option<&str>,
        thumbnails: Option<&dyn AssetThumbnailSource>,
        preview: Option<&dyn ViewerPreviewSource>,
    ) -> Self {
        Self::from_app_state_with_asset_folder_thumbnails_preview_and_locale(
            state,
            asset_folder_id,
            thumbnails,
            preview,
            None,
        )
    }

    /// Build panel labels for one UI locale snapshot without changing author data.
    pub(crate) fn from_app_state_with_asset_folder_thumbnails_preview_and_locale(
        state: &AppState,
        asset_folder_id: Option<&str>,
        thumbnails: Option<&dyn AssetThumbnailSource>,
        preview: Option<&dyn ViewerPreviewSource>,
        localizer: Option<&Localizer>,
    ) -> Self {
        let default_localizer = localizer.is_none().then(|| {
            Localizer::new(AppUiLocale::ZhCn).expect("bundled Chinese catalog must be valid")
        });
        let inspector_localizer = localizer
            .or(default_localizer.as_ref())
            .expect("explicit or default locale must exist");
        let viewer =
            ViewerPanelModel::from_app_state_with_preview_and_locale(state, preview, localizer);
        let scopes = ScopesPanelModel::from_viewer(&viewer);
        let input_pipeline = asset_input_pipeline_for_state(state);
        let mut models = Self {
            author_control_scope: state.authoring_session_id().zip(state.active_sequence_id()),
            locale: inspector_localizer.locale(),
            panel_titles: localized_panel_titles(localizer),
            assets: AssetGridModel::from_asset_library_in_folder_with_thumbnails_and_locale(
                state.asset_library(),
                asset_folder_id,
                thumbnails,
                Some(state.proxy_mode_assets()),
                Some(&input_pipeline),
                localizer,
            ),
            effects: PanelListModel::from_app_effect_registry_with_localizer(state, localizer),
            viewer,
            scopes,
            timeline: TimelinePanelModel::from_app_state(state),
            inspector: InspectorPanelModel::from_app_state(state, inspector_localizer),
            mixer: AudioMixerPanelModel::from_app_state(state, inspector_localizer),
            export: ExportPanelModel::from_app_state_with_localizer(state, inspector_localizer),
            node_graph: NodeGraphPanelModel::from_app_state_with_localizer(
                state,
                inspector_localizer,
            ),
        };
        models.project_audio_curve_selection(state);
        models
    }

    fn project_audio_curve_selection(&mut self, state: &AppState) {
        fn project_rack(rack: &mut AudioProcessorRackModel, state: &AppState) {
            if let Some(curve) = &mut rack.scope_input_gain_automation {
                curve.project_selection(state);
            }
            for processor in &mut rack.processors {
                for route in &mut processor.sidechain_routes {
                    if let Some(curve) = &mut route.gain_automation {
                        curve.project_selection(state);
                    }
                }
                for parameter in &mut processor.parameters {
                    if let Some(curve) = &mut parameter.automation {
                        curve.project_selection(state);
                    }
                }
            }
        }
        for component in &mut self.inspector.audio_components {
            for curve in [
                &mut component.volume_automation,
                &mut component.pan_automation,
            ]
            .into_iter()
            .flatten()
            {
                curve.project_selection(state);
            }
        }
        for rack in &mut self.inspector.audio_processor_racks {
            project_rack(rack, state);
        }
        for channel in &mut self.mixer.channels {
            if let Some(curve) = &mut channel.fader_automation {
                curve.project_selection(state);
            }
            for route in &mut channel.outbound_routes {
                if let Some(curve) = &mut route.gain_automation {
                    curve.project_selection(state);
                }
            }
            for rack in &mut channel.processor_racks {
                project_rack(rack, state);
            }
        }
    }

    /// Demo fixtures that keep rich browser panels while sourcing timeline and
    /// inspector state from an `AppState` snapshot.
    #[cfg(test)]
    pub fn demo_from_app_state(state: &AppState) -> Self {
        let localizer =
            Localizer::new(AppUiLocale::ZhCn).expect("bundled Chinese catalog must be valid");
        let viewer = ViewerPanelModel::from_app_state(state);
        let scopes = ScopesPanelModel::from_viewer(&viewer);
        Self {
            author_control_scope: state.authoring_session_id().zip(state.active_sequence_id()),
            locale: localizer.locale(),
            panel_titles: localized_panel_titles(None),
            assets: demo_asset_model(),
            effects: PanelListModel::from_app_effect_registry(state),
            viewer,
            scopes,
            timeline: state
                .active_sequence()
                .map(|sequence| {
                    TimelinePanelModel::from_sequence(
                        sequence,
                        state.selected_clips(),
                        state.selected_tracks(),
                    )
                    .with_playhead_frame(state.current_frame())
                    .with_app_edit_availability(state)
                })
                .unwrap_or_else(demo_timeline_model),
            inspector: InspectorPanelModel::from_app_state(state, &localizer),
            mixer: AudioMixerPanelModel::from_app_state(state, &localizer),
            export: ExportPanelModel::from_app_state(state),
            node_graph: NodeGraphPanelModel::from_app_state(state),
        }
    }

    /// Demo fixtures used by tests before the real editor state is wired into
    /// the app UI shell.
    #[cfg(test)]
    pub fn demo() -> Self {
        let state = demo_app_state();
        Self::demo_from_app_state(&state)
    }

    fn panel_title(&self, kind: PanelKind) -> &str {
        self.panel_titles
            .get(&kind)
            .map(String::as_str)
            .expect("every Dock panel has a title")
    }
}

fn localized_panel_titles(localizer: Option<&Localizer>) -> HashMap<PanelKind, String> {
    PanelKind::ALL
        .into_iter()
        .map(|kind| {
            let message_id = match kind {
                PanelKind::Viewer => "panel-viewer",
                PanelKind::Scopes => "panel-scopes",
                PanelKind::Timeline => "panel-timeline",
                PanelKind::Assets => "panel-assets",
                PanelKind::Inspector => "panel-inspector",
                PanelKind::Mixer => "panel-mixer",
                PanelKind::Effects => "panel-effects",
                PanelKind::NodeGraph => "panel-node-graph",
                PanelKind::Export => "panel-export",
            };
            (kind, asset_text(localizer, message_id, kind.display_name()))
        })
        .collect()
}

fn asset_input_pipeline_for_state(state: &AppState) -> AppShellInputColorPipelineDiagnostics {
    let Some(sequence) = state.active_sequence() else {
        return AppShellInputColorPipelineDiagnostics {
            engine: state.project_color_environment().engine().clone(),
            working_color_space: state.new_sequence_defaults().color.working_color_space,
        };
    };
    AppShellInputColorPipelineDiagnostics {
        engine: state.project_color_environment().engine().clone(),
        working_color_space: sequence.settings.color.working_color_space,
    }
}

/// Build a synthetic app state for app UI tests.
///
/// The generated timeline is intentionally real domain data so timeline widget
/// actions carry stable ids and can be dispatched through `AppState`.
#[cfg(test)]
pub fn demo_app_state() -> AppState {
    let mut state = AppState::new();
    let mut sequence = demo_sequence();
    sequence.playhead = crate::app::tt(76, sequence.time_base());

    if let Some(selection) = demo_selection(&sequence) {
        state.replace_clip_selection(vec![selection]);
    }
    state.test_set_sequence(Some(sequence));
    state.seek(76).expect("seek");
    state
}

/// List panel data independent from a concrete widget instance.
#[derive(Debug, Clone)]
pub struct PanelListModel {
    pub title: String,
    pub subtitle: String,
    pub items: Vec<PanelListItem>,
    pub filter_placeholder: Option<String>,
}

/// Asset-browser card-grid data independent from a concrete widget instance.
#[derive(Debug, Clone)]
pub struct AssetGridModel {
    pub title: String,
    pub subtitle: String,
    pub items: Vec<AssetGridItem>,
    pub filter_placeholder: Option<String>,
    pub accepts_file_drop: bool,
    pub current_folder_id: Option<String>,
    selection_delete_label: String,
    context_menu_items: Vec<MenuItem>,
    empty_state_copy: [String; 4],
}

impl AssetGridModel {
    pub fn new(title: impl Into<String>, items: Vec<AssetGridItem>) -> Self {
        Self {
            title: title.into(),
            subtitle: String::new(),
            items,
            filter_placeholder: None,
            accepts_file_drop: false,
            current_folder_id: None,
            selection_delete_label: "Delete selected".to_owned(),
            context_menu_items: Vec::new(),
            empty_state_copy: [
                "拖入媒体开始编辑".to_owned(),
                "支持视频、音频、图片与序列".to_owned(),
                "没有匹配的素材".to_owned(),
                "换个关键词或清空搜索条件".to_owned(),
            ],
        }
    }

    pub fn with_subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = subtitle.into();
        self
    }

    pub fn with_filter_placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.filter_placeholder = Some(placeholder.into());
        self
    }

    pub fn accepts_file_drop(mut self, accepts: bool) -> Self {
        self.accepts_file_drop = accepts;
        self
    }

    /// Build the project asset browser. Database read failures are represented
    /// as disabled cards so the panel can render without owning app errors.
    pub fn from_asset_library(library: Option<&AssetLibrary>) -> Self {
        Self::from_asset_library_in_folder(library, None)
    }

    /// Build the project asset browser for a shell-local folder selection.
    pub fn from_asset_library_in_folder(
        library: Option<&AssetLibrary>,
        current_folder_id: Option<&str>,
    ) -> Self {
        Self::from_asset_library_in_folder_with_thumbnails(
            library,
            current_folder_id,
            None,
            None,
            None,
        )
    }

    /// Build the project asset browser for a shell-local folder selection,
    /// optionally attaching already-decoded thumbnails.
    pub fn from_asset_library_in_folder_with_thumbnails(
        library: Option<&AssetLibrary>,
        current_folder_id: Option<&str>,
        thumbnails: Option<&dyn AssetThumbnailSource>,
        proxy_mode_assets: Option<&BTreeSet<AssetId>>,
        input_pipeline: Option<&AppShellInputColorPipelineDiagnostics>,
    ) -> Self {
        Self::from_asset_library_in_folder_with_thumbnails_and_locale(
            library,
            current_folder_id,
            thumbnails,
            proxy_mode_assets,
            input_pipeline,
            None,
        )
    }

    fn from_asset_library_in_folder_with_thumbnails_and_locale(
        library: Option<&AssetLibrary>,
        current_folder_id: Option<&str>,
        thumbnails: Option<&dyn AssetThumbnailSource>,
        proxy_mode_assets: Option<&BTreeSet<AssetId>>,
        input_pipeline: Option<&AppShellInputColorPipelineDiagnostics>,
        localizer: Option<&Localizer>,
    ) -> Self {
        let colors = current_theme().colors.clone();
        let title = asset_text(localizer, "panel-assets", "Assets");
        let library_label = asset_text(localizer, "asset-library", "项目素材库");
        let search = asset_text(localizer, "asset-search", "搜索素材");
        let selection_delete_label =
            asset_text(localizer, "asset-delete-selected", "Delete selected");
        let empty_state_copy = [
            asset_text(localizer, "asset-empty-title", "拖入媒体开始编辑"),
            asset_text(
                localizer,
                "asset-empty-description",
                "支持视频、音频、图片与序列",
            ),
            asset_text(localizer, "asset-no-results-title", "没有匹配的素材"),
            asset_text(
                localizer,
                "asset-no-results-description",
                "换个关键词或清空搜索条件",
            ),
        ];
        let Some(library) = library else {
            return AssetGridModel::new(
                title,
                vec![asset_empty_item(
                    "asset-library-disconnected",
                    asset_text(localizer, "asset-library-disconnected", "没有项目素材库"),
                    "",
                    colors.muted_foreground,
                    AppIcon::Folder,
                )],
            )
            .with_subtitle(library_label)
            .with_filter_placeholder(search)
            .with_selection_delete_label(selection_delete_label)
            .with_empty_state_copy(empty_state_copy);
        };

        let folders = match library.list_folders() {
            Ok(folders) => folders,
            Err(err) => {
                return AssetGridModel::new(
                    title,
                    vec![asset_empty_item(
                        "asset-library-error",
                        asset_text(localizer, "asset-library-unavailable", "素材库不可用"),
                        err.to_string(),
                        colors.error,
                        AppIcon::Warning,
                    )],
                )
                .with_subtitle(library_label)
                .with_filter_placeholder(search)
                .with_selection_delete_label(selection_delete_label)
                .with_empty_state_copy(empty_state_copy);
            }
        };
        let assets = match library.list_assets() {
            Ok(assets) => assets,
            Err(err) => {
                return AssetGridModel::new(
                    title,
                    vec![asset_empty_item(
                        "asset-library-error",
                        asset_text(localizer, "asset-library-unavailable", "素材库不可用"),
                        err.to_string(),
                        colors.error,
                        AppIcon::Warning,
                    )],
                )
                .with_subtitle(library_label)
                .with_filter_placeholder(search)
                .with_selection_delete_label(selection_delete_label)
                .with_empty_state_copy(empty_state_copy);
            }
        };

        let current_folder =
            current_folder_id.and_then(|id| folders.iter().find(|folder| folder.id == id));
        let subtitle = current_folder
            .map(|folder| format!("{library_label} / {}", folder.name))
            .unwrap_or_else(|| library_label.clone());
        let current_folder_id = current_folder.map(|folder| folder.id.clone());
        let items = asset_grid_items_from_library_records(
            &folders,
            assets,
            current_folder,
            thumbnails,
            proxy_mode_assets,
            input_pipeline,
            localizer,
        );
        let context_menu_items =
            asset_grid_context_menu_items(current_folder_id.as_deref(), localizer);
        if items.is_empty() {
            return AssetGridModel::new(title, Vec::new())
                .with_subtitle(subtitle)
                .with_filter_placeholder(search)
                .accepts_file_drop(true)
                .with_current_folder_id(current_folder_id)
                .with_selection_delete_label(selection_delete_label)
                .with_context_menu_items(context_menu_items)
                .with_empty_state_copy(empty_state_copy);
        }

        AssetGridModel::new(title, items)
            .with_subtitle(subtitle)
            .with_filter_placeholder(search)
            .accepts_file_drop(true)
            .with_current_folder_id(current_folder_id)
            .with_selection_delete_label(selection_delete_label)
            .with_context_menu_items(context_menu_items)
            .with_empty_state_copy(empty_state_copy)
    }

    pub fn with_current_folder_id(mut self, folder_id: Option<String>) -> Self {
        self.current_folder_id = folder_id;
        self
    }

    fn with_selection_delete_label(mut self, label: String) -> Self {
        self.selection_delete_label = label;
        self
    }

    fn with_context_menu_items(mut self, items: Vec<MenuItem>) -> Self {
        self.context_menu_items = items;
        self
    }

    fn with_empty_state_copy(mut self, copy: [String; 4]) -> Self {
        self.empty_state_copy = copy;
        self
    }
}

fn asset_text(localizer: Option<&Localizer>, id: &str, fallback: &str) -> String {
    localizer.map_or_else(|| fallback.to_owned(), |localizer| localizer.text(id))
}

impl PanelListModel {
    pub fn new(title: impl Into<String>, items: Vec<PanelListItem>) -> Self {
        Self {
            title: title.into(),
            subtitle: String::new(),
            items,
            filter_placeholder: None,
        }
    }

    pub fn with_subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = subtitle.into();
        self
    }

    pub fn with_filter_placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.filter_placeholder = Some(placeholder.into());
        self
    }

    /// Build the visible effect browser from the current app state.
    ///
    /// The widget rows stay domain-light. Browsing remains available even when
    /// the current selection cannot receive an effect; only the apply action is
    /// withheld in those states.
    pub fn from_app_effect_registry(state: &AppState) -> Self {
        Self::from_app_effect_registry_with_localizer(state, None)
    }

    fn from_app_effect_registry_with_localizer(
        state: &AppState,
        localizer: Option<&Localizer>,
    ) -> Self {
        let target = state.primary_selected_clip().filter(|selection| selection.is_video_track);
        let apply_blocker = match target {
            Some(selection) if selected_clip_track_is_locked(state, selection) => {
                Some("所选剪辑所在轨道已锁定")
            }
            Some(_) => None,
            None => Some("选择视频剪辑后应用效果"),
        };
        let action_target = if apply_blocker.is_none() {
            target
        } else {
            None
        };
        Self::effect_registry_model(action_target, apply_blocker, localizer)
    }

    /// Build the visible effect browser from the shared effect registry.
    pub fn from_effect_registry(selected_clip: Option<SelectedClipRef>) -> Self {
        let effect_target = selected_clip.filter(|selection| selection.is_video_track);
        let apply_blocker = effect_target.is_none().then_some("选择视频剪辑后应用效果");
        Self::effect_registry_model(effect_target, apply_blocker, None)
    }

    fn effect_registry_model(
        effect_target: Option<SelectedClipRef>,
        _apply_blocker: Option<&'static str>,
        localizer: Option<&Localizer>,
    ) -> Self {
        let mut effects = effect_library_types()
            .into_iter()
            .map(|effect| {
                let categories = mondrian_effects::effect_definition(&effect)
                    .map(|definition| definition.category_path().to_vec())
                    .filter(|categories| !categories.is_empty())
                    .unwrap_or_else(|| {
                        effect.category_path().into_iter().map(str::to_owned).collect()
                    });
                (effect, categories)
            })
            .collect::<Vec<_>>();
        effects.sort_by(|(left, left_categories), (right, right_categories)| {
            effect_category_order(left_categories)
                .cmp(&effect_category_order(right_categories))
                .then_with(|| {
                    localized_effect_name(left, localizer)
                        .cmp(&localized_effect_name(right, localizer))
                })
        });
        let items = if effects.is_empty() {
            vec![PanelListItem::new(localizer.map_or_else(
                || "没有可用效果".to_owned(),
                |localizer| localizer.text("effect-empty"),
            ))
            .disabled(true)]
        } else {
            let mut items = Vec::new();
            let mut emitted_categories = std::collections::BTreeSet::<String>::new();
            for (effect_type, categories) in effects {
                let mut prefix = String::new();
                for (depth, category) in categories.iter().enumerate() {
                    if !prefix.is_empty() {
                        prefix.push('/');
                    }
                    prefix.push_str(category);
                    if emitted_categories.insert(prefix.clone()) {
                        items.push(
                            PanelListItem::new(localized_effect_category(category, localizer))
                                .with_tree_depth(depth as u8)
                                .with_tree_node(prefix.clone(), true),
                        );
                    }
                }

                let name = localized_effect_name(&effect_type, localizer);
                let depth = categories.len();
                let mut item = PanelListItem::new(name).with_tree_depth(depth as u8);
                if let Some(selection) = effect_target {
                    item = item.with_activate_action(visual_effect_add_to_clip_action(
                        VisualEffectAddToClipPayload { clip_id: selection.clip_id, effect_type },
                    ));
                }
                items.push(item);
            }
            items
        };

        PanelListModel::new(
            localizer.map_or_else(
                || "Effects".to_owned(),
                |localizer| localizer.text("panel-effects"),
            ),
            items,
        )
        .with_filter_placeholder(localizer.map_or_else(
            || "搜索效果".to_owned(),
            |localizer| localizer.text("effect-search"),
        ))
    }
}

fn localized_effect_name(effect_type: &EffectType, localizer: Option<&Localizer>) -> String {
    if let (Some(localizer), Some(message_id)) = (localizer, builtin_effect_message_id(effect_type))
    {
        localizer.text(&message_id)
    } else {
        effect_display_name(effect_type)
    }
}

fn localized_effect_category(category: &str, localizer: Option<&Localizer>) -> String {
    if let (Some(localizer), Some(message_id)) = (localizer, effect_category_message_id(category)) {
        localizer.text(message_id)
    } else {
        category.to_owned()
    }
}

fn effect_category_order(categories: &[String]) -> (u8, u8) {
    let primary = match categories.first().map(String::as_str) {
        Some("颜色") => 0,
        Some("变换") => 1,
        Some("抠像") => 2,
        Some("插件") => 3,
        _ => 4,
    };
    let secondary = match categories.get(1).map(String::as_str) {
        Some("调色") => 0,
        Some("模糊与锐化") => 1,
        Some("风格化") => 2,
        _ => 3,
    };
    (primary, secondary)
}

/// Viewer panel data independent from preview texture plumbing.
#[derive(Debug, Clone)]
pub struct ViewerPanelModel {
    pub title: String,
    pub status: String,
    pub status_tone: ViewerStatusTone,
    pub(crate) status_detail: Option<String>,
    pub resolution_label: String,
    pub position_label: String,
    pub duration_label: String,
    pub zoom_label: String,
    pub fit_label: String,
    pub zoom_scale: Option<f32>,
    pub preview_quality_label: String,
    pub preview_resolution_scale: f32,
    pub width: u32,
    pub height: u32,
    pub sample_aspect_ratio: SampleAspectRatio,
    pub playing: bool,
    pub preview_waiting: bool,
    pub enabled: bool,
    pub frame_content: Option<ViewerFrameContent>,
    /// Frozen Project Gallery reference painted over the current frame.
    pub comparison_reference: Option<ViewerComparisonReference>,
    pub canvas_background: ViewerCanvasBackground,
    /// Whether the exact current presentation is a texture-free transparent canvas.
    pub transparent_canvas: bool,
    pub empty_message: Option<String>,
    pub preview_unavailability: Option<PreviewUnavailability>,
    pub color_rejection: Option<ViewerPreviewColorRejectionModel>,
    pub color_pipeline_status: Option<ViewerColorPipelineStatus>,
    /// Selected Clip-local Power Window projected at the current author time.
    pub power_window: Option<ViewerPowerWindowModel>,
    /// Selected visible Clip transform projected at the current author time.
    pub clip_transform: Option<ViewerClipTransformModel>,
    pub(super) paint: Option<ViewerPaintModel>,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct ViewerPaintModel {
    capture: crate::app::paint_authoring::PaintCapture,
    overlay: ViewerClipTransform,
    guides: Vec<mondrian_ui_widgets::ViewerRepairGuide>,
    repair_geometry: Option<ViewerRepairGeometry>,
    liquify_guides: Option<crate::app::paint_authoring::LiquifyGuides>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct ViewerRepairGeometry {
    source_extent: [f32; 2],
    display_from_source: [f32; 6],
}

impl ViewerRepairGeometry {
    fn media(geometry: mondrian_core::ResolvedPictureGeometry) -> Self {
        let encoded = geometry.encoded_resolution();
        let [width, height] = [encoded.width as f32, encoded.height as f32];
        let [display_width, display_height] = geometry.display_extent().map(|value| value as f32);
        let [a, b, tx, c, d, ty] = geometry.source_to_display_affine();
        // Normalizing a cardinal orientation cancels the display scale.
        let display_from_source = [
            a * width / display_width,
            b * height / display_width,
            tx / display_width,
            c * width / display_height,
            d * height / display_height,
            ty / display_height,
        ]
        .map(f32::round);
        Self {
            source_extent: [
                width * geometry.sample_aspect_ratio().to_f64() as f32,
                height,
            ],
            display_from_source,
        }
    }

    fn source_point(self, [x, y]: [f32; 2]) -> [f32; 2] {
        let [a, b, tx, c, d, ty] = self.display_from_source;
        let [x, y] = [x - tx, y - ty];
        // The linear part is orthogonal, so the inverse is its transpose.
        [a * x + c * y, b * x + d * y]
    }

    fn guide(
        self,
        patch: mondrian_effects::dead_pixel_fixer::RepairPatch,
    ) -> mondrian_ui_widgets::ViewerRepairGuide {
        let [a, b, tx, c, d, ty] = self.display_from_source;
        let [x, y] = patch.center;
        let [w, h] = std::array::from_fn(|axis| patch.size[axis] / self.source_extent[axis]);
        mondrian_ui_widgets::ViewerRepairGuide {
            center: [a * x + b * y + tx, c * x + d * y + ty],
            normalized_size: [a.abs() * w + b.abs() * h, c.abs() * w + d.abs() * h],
            ellipse: patch.shape == mondrian_effects::dead_pixel_fixer::PatchShape::Ellipse,
            enabled: patch.enabled,
        }
    }
}

#[cfg(test)]
#[test]
fn dead_pixel_repair_guide_and_pointer_agree_on_rotated_anamorphic_media() {
    use mondrian_core::{
        PictureOrientation, PictureStreamMetadata, ResolvedPictureGeometry, SampleAspectRatio,
    };
    use mondrian_effects::dead_pixel_fixer::{PatchFill, PatchShape, RepairPatch};

    let picture = ResolvedPictureGeometry::resolve_with_overrides(
        mondrian_core::Resolution { width: 128, height: 64 },
        PictureStreamMetadata {
            sample_aspect_ratio: Some(SampleAspectRatio::new(2, 1).unwrap()),
            orientation: PictureOrientation::RotateClockwise90,
            ..Default::default()
        },
        Default::default(),
    )
    .unwrap();
    let geometry = ViewerRepairGeometry::media(picture);
    let patch = RepairPatch {
        id: 1,
        center: [0.25, 0.75],
        size: [10.0, 8.0],
        feather: 0.0,
        shape: PatchShape::Rectangle,
        fill: PatchFill::Grid,
        enabled: true,
    };
    let guide = geometry.guide(patch);
    assert_eq!(geometry.source_extent, [256.0, 64.0]);
    assert_eq!(guide.center, [0.25, 0.25]);
    assert_eq!(guide.normalized_size, [8.0 / 64.0, 10.0 / 256.0]);
    assert_eq!(geometry.source_point(guide.center), patch.center);
}

/// App-owned identity plus domain-light Viewer geometry for one Power Window.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewerPowerWindowModel {
    pub(super) target: MaskEditorTarget,
    pub author_time: TimelineTime,
    pub overlay: ViewerPowerWindow,
    pub(super) presentation: MaskEditorSettings,
}

impl ViewerPowerWindowModel {
    pub(super) fn same_projection(&self, other: &Self) -> bool {
        self.target == other.target
            && self.author_time == other.author_time
            && self.overlay == other.overlay
    }
}

/// App-owned stable parameter addresses and domain-light Viewer transform geometry.
#[derive(Debug, Clone)]
pub struct ViewerClipTransformModel {
    pub clip_id: ClipId,
    pub position: AnimationParameterAddress,
    pub scale: AnimationParameterAddress,
    pub rotation: AnimationParameterAddress,
    pub anchor: AnimationParameterAddress,
    pub overlay: ViewerClipTransform,
}

/// Program Output scopes data independent from renderer GPU handles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopesPanelModel {
    /// Stable registry keys become available only with a current external GPU frame.
    pub textures: Option<VideoScopesTextureSet>,
    /// Machine-local controls shared by the widget and GPU request adapter.
    pub settings: VideoScopesSettings,
    /// Exact encoded signal identity used for guide geometry and labels.
    pub signal_color_space: ColorSpace,
}

impl ScopesPanelModel {
    pub(crate) fn from_viewer(viewer: &ViewerPanelModel) -> Self {
        Self::from_viewer_with_settings(viewer, VideoScopesSettings::default(), ColorSpace::Rec709)
    }

    pub(crate) fn from_viewer_with_settings(
        viewer: &ViewerPanelModel,
        settings: VideoScopesSettings,
        signal_color_space: ColorSpace,
    ) -> Self {
        let textures = matches!(
            viewer.frame_content.as_ref(),
            Some(ViewerFrameContent::ExternalTexture(_))
        )
        .then(crate::app_ui::scopes::texture_set);
        Self { textures, settings, signal_color_space }
    }
}

impl ViewerPanelModel {
    /// Retain the installed presentation while refreshing transport chrome only.
    ///
    /// Transport actions must not synchronously re-enter Preview production,
    /// but they also must not erase the last usable output or its typed
    /// lifecycle while a later Preview turn proves the replacement.
    pub(crate) fn retain_presentation_from(
        &mut self,
        current: &Self,
        state: &AppState,
        localizer: Option<&Localizer>,
    ) {
        self.frame_content = current.frame_content.clone();
        self.canvas_background = current.canvas_background;
        self.transparent_canvas = current.transparent_canvas;
        self.preview_waiting = current.preview_waiting;
        self.empty_message = current.empty_message.clone();
        self.preview_unavailability = current.preview_unavailability.clone();
        self.color_rejection = current.color_rejection.clone();
        self.color_pipeline_status = current.color_pipeline_status.clone();

        let color_rejected =
            self.preview_unavailability.is_some() && self.color_rejection.is_some();
        let (status, status_tone) = viewer_status(
            state.is_playing(),
            self.preview_waiting,
            color_rejected,
            self.preview_unavailability.as_ref().map(PreviewUnavailability::disposition),
            localizer,
        );
        let (status, status_tone) =
            viewer_processor_progress_status(state, status, status_tone, localizer);
        self.status = status;
        self.status_tone = status_tone;
    }

    /// Keep a usable fallback visible while a transport intent awaits exact proof.
    pub(crate) fn mark_presentation_pending_after_transport_intent(
        &mut self,
        state: &AppState,
        localizer: Option<&Localizer>,
    ) {
        self.status_detail = None;
        if self.frame_content.is_none() && !self.transparent_canvas {
            return;
        }
        self.preview_waiting = true;
        let (status, status_tone) = viewer_status(
            state.is_playing(),
            true,
            false,
            self.preview_unavailability.as_ref().map(PreviewUnavailability::disposition),
            localizer,
        );
        let (status, status_tone) =
            viewer_processor_progress_status(state, status, status_tone, localizer);
        self.status = status;
        self.status_tone = status_tone;
    }

    /// Payload-free lifecycle classification for the playback feedback Adapter.
    pub(crate) fn preview_state_kind(
        &self,
    ) -> crate::app_ui::playback_feedback::ViewerPreviewStateKind {
        if self.frame_content.is_some() || self.transparent_canvas {
            if self.preview_waiting {
                crate::app_ui::playback_feedback::ViewerPreviewStateKind::Stale
            } else {
                crate::app_ui::playback_feedback::ViewerPreviewStateKind::Ready
            }
        } else if self.preview_waiting {
            crate::app_ui::playback_feedback::ViewerPreviewStateKind::Loading
        } else {
            crate::app_ui::playback_feedback::ViewerPreviewStateKind::Unavailable
        }
    }

    /// Snapshot viewer chrome data from app state.
    pub fn from_app_state(state: &AppState) -> Self {
        Self::from_app_state_with_preview(state, None)
    }

    /// Snapshot viewer chrome data and attach an optional render-ready frame.
    pub fn from_app_state_with_preview(
        state: &AppState,
        preview: Option<&dyn ViewerPreviewSource>,
    ) -> Self {
        Self::from_app_state_with_preview_and_locale(state, preview, None)
    }

    pub(crate) fn from_app_state_with_preview_and_locale(
        state: &AppState,
        preview: Option<&dyn ViewerPreviewSource>,
        localizer: Option<&Localizer>,
    ) -> Self {
        let Some(sequence) = state.active_sequence() else {
            return Self::empty_with_locale(localizer);
        };
        let resolution = sequence.settings.resolution;
        let current_frame = state.current_frame();
        let position_label = sequence
            .settings
            .timeline_display_contract()
            .ok()
            .and_then(|display| {
                display.format_frame_offset(current_frame).ok().map(|label| {
                    match display.format() {
                        TimelineDisplayFormat::Frames => format!("F{label}"),
                        TimelineDisplayFormat::Timecode(_) => label,
                    }
                })
            })
            .unwrap_or_else(|| "--:--:--:--".to_owned());
        let Ok(duration_frame) = sequence.total_duration().and_then(|time| {
            time.to_frame_position(sequence.settings.frame_rate, FrameRounding::Ceil)
                .map_err(Into::into)
        }) else {
            return Self::empty_with_locale(localizer);
        };
        let duration_frame = duration_frame.frame.max(0);
        let fps = sequence.settings.frame_rate.to_f64();
        let preview_state = preview.map(|preview| preview.viewer_preview_for_state(state));
        let color_rejection = preview.and_then(ViewerPreviewSource::viewer_color_rejection);
        let preview_unavailability = preview_state.as_ref().and_then(|state| match state {
            ViewerPreviewState::Unavailable(reason) => Some(reason.clone()),
            ViewerPreviewState::Transparent | ViewerPreviewState::StaleTransparent => None,
            ViewerPreviewState::Loading
            | ViewerPreviewState::Stale(_)
            | ViewerPreviewState::Ready(_) => None,
        });
        let frame_content = preview_state.as_ref().and_then(|state| match state {
            ViewerPreviewState::Ready(frame) | ViewerPreviewState::Stale(frame) => {
                Some(frame.clone())
            }
            ViewerPreviewState::Unavailable(_)
            | ViewerPreviewState::Transparent
            | ViewerPreviewState::StaleTransparent
            | ViewerPreviewState::Loading => None,
        });
        let comparison_reference = state.gallery_comparison().and_then(|comparison| {
            let layout = match comparison.layout {
                crate::app::product_action::GalleryComparisonLayout::WipeVertical { position } => {
                    ViewerComparisonLayout::WipeVertical { position }
                }
                crate::app::product_action::GalleryComparisonLayout::WipeHorizontal {
                    position,
                } => ViewerComparisonLayout::WipeHorizontal { position },
                crate::app::product_action::GalleryComparisonLayout::SplitVertical => {
                    ViewerComparisonLayout::SplitVertical
                }
                crate::app::product_action::GalleryComparisonLayout::SplitHorizontal => {
                    ViewerComparisonLayout::SplitHorizontal
                }
            };
            RasterImage::new(
                format!("gallery.still:{}", comparison.still_id),
                comparison.width,
                comparison.height,
                RasterImageColorSpace::Srgb,
                std::sync::Arc::clone(&comparison.rgba),
            )
            .map(|frame| ViewerComparisonReference { frame, layout })
        });
        let transparent_canvas = matches!(
            preview_state,
            Some(ViewerPreviewState::Transparent | ViewerPreviewState::StaleTransparent)
        );
        let preview_resolution_scale =
            normalize_preview_resolution_scale(sequence.settings.preview.resolution_scale);
        let preview_quality_label = viewer_preview_quality_label(preview_resolution_scale);
        let preview_waiting = matches!(
            preview_state.as_ref(),
            Some(
                ViewerPreviewState::Loading
                    | ViewerPreviewState::Stale(_)
                    | ViewerPreviewState::StaleTransparent
            )
        );
        let color_rejected = matches!(
            preview_state.as_ref(),
            Some(ViewerPreviewState::Unavailable(_))
        ) && color_rejection.is_some();
        let unavailability_disposition =
            preview_unavailability.as_ref().map(PreviewUnavailability::disposition);

        let (status, status_tone) = viewer_status(
            state.is_playing(),
            preview_waiting,
            color_rejected,
            unavailability_disposition,
            localizer,
        );

        let (status, status_tone) =
            viewer_processor_progress_status(state, status, status_tone, localizer);
        let (status, status_tone, status_detail) =
            if matches!(preview_state, Some(ViewerPreviewState::Ready(_)))
                && state.processor_feedback.active_progress().is_none()
                && let Some(preview) = preview
                && let Some((summary, detail)) = viewer_auxiliary_status(state, preview, localizer)
            {
                (summary, ViewerStatusTone::Warning, Some(detail))
            } else {
                (status, status_tone, None)
            };
        let paint = viewer_paint_model(state, sequence);
        let status_detail = status_detail.or_else(|| {
            paint.as_ref().map(|model| {
                if let Some(brush) = model.capture.liquify_brush() {
                    if brush.tool == mondrian_effects::liquify::LiquifyTool::Clone {
                        viewer_text(
                            localizer,
                            "viewer-liquify-clone-hint",
                            "按住 Alt 单击以选择仿制源，再拖动以复制该处的变形。",
                        )
                    } else {
                        viewer_text(
                            localizer,
                            "viewer-liquify-hint",
                            "在画面上拖动以扭曲图像，松开后可撤销整笔。",
                        )
                    }
                } else if let Some(hint) = model.capture.repair_hint() {
                    viewer_text(localizer, hint, "在 Viewer 上编辑坏点补丁。")
                } else if model.capture.needs_out_point() {
                    viewer_text(
                        localizer,
                        "viewer-paint-custom-range-hint",
                        "将序列出点设在当前帧之后，以指定笔触的结束位置。",
                    )
                } else {
                    viewer_text(
                        localizer,
                        "viewer-paint-hint",
                        "在 Viewer 的片段图像上绘制，松开鼠标提交笔触。",
                    )
                }
            })
        });
        Self {
            title: sequence.name.clone(),
            status,
            status_tone,
            status_detail,
            resolution_label: format!(
                "{}x{} @ {:.2} fps",
                resolution.width, resolution.height, fps
            ),
            position_label,
            duration_label: viewer_frame_count(duration_frame, localizer),
            zoom_label: viewer_text(localizer, "viewer-fit", "适合"),
            fit_label: viewer_text(localizer, "viewer-fit", "适合"),
            zoom_scale: None,
            preview_quality_label,
            preview_resolution_scale,
            width: resolution.width,
            height: resolution.height,
            sample_aspect_ratio: sequence
                .settings
                .pixel_aspect_ratio
                .exact_ratio()
                .unwrap_or_default(),
            playing: state.is_playing(),
            preview_waiting,
            enabled: true,
            frame_content,
            comparison_reference,
            canvas_background: ViewerCanvasBackground::default(),
            transparent_canvas,
            empty_message: if let Some(rejection) =
                color_rejection.as_ref().filter(|_| color_rejected)
            {
                Some(viewer_color_rejection_empty_message(rejection, localizer))
            } else if matches!(preview_state.as_ref(), Some(ViewerPreviewState::Loading)) {
                Some(viewer_text(localizer, "viewer-loading", "预览准备中"))
            } else {
                preview_unavailability
                    .as_ref()
                    .filter(|reason| {
                        reason.disposition() != PreviewUnavailabilityDisposition::NoContent
                    })
                    .map(|reason| reason.detail().to_owned())
            },
            preview_unavailability,
            color_rejection,
            color_pipeline_status: preview
                .and_then(ViewerPreviewSource::viewer_color_pipeline_status),
            power_window: viewer_power_window_model(state, sequence),
            clip_transform: viewer_clip_transform_model(state, sequence),
            paint,
        }
    }

    /// Empty viewer shown before a sequence is open.
    pub fn empty() -> Self {
        Self::empty_with_locale(None)
    }

    fn empty_with_locale(localizer: Option<&Localizer>) -> Self {
        Self {
            title: viewer_text(localizer, "panel-viewer", "预览"),
            status: viewer_text(localizer, "viewer-no-sequence", "没有序列"),
            status_tone: ViewerStatusTone::Neutral,
            status_detail: None,
            resolution_label: viewer_text(localizer, "viewer-no-signal", "无信号"),
            position_label: "00:00:00:00".into(),
            duration_label: String::new(),
            zoom_label: viewer_text(localizer, "viewer-fit", "适合"),
            fit_label: viewer_text(localizer, "viewer-fit", "适合"),
            zoom_scale: None,
            preview_quality_label: "1/1".into(),
            preview_resolution_scale: 1.0,
            width: 16,
            height: 9,
            sample_aspect_ratio: SampleAspectRatio::SQUARE,
            playing: false,
            preview_waiting: false,
            enabled: false,
            frame_content: None,
            comparison_reference: None,
            canvas_background: ViewerCanvasBackground::default(),
            transparent_canvas: false,
            empty_message: Some(viewer_text(
                localizer,
                "viewer-no-sequence-loaded",
                "未载入序列",
            )),
            preview_unavailability: None,
            color_rejection: None,
            color_pipeline_status: None,
            power_window: None,
            clip_transform: None,
            paint: None,
        }
    }
}

fn viewer_auxiliary_status(
    state: &AppState,
    preview: &dyn ViewerPreviewSource,
    localizer: Option<&Localizer>,
) -> Option<(String, String)> {
    let notices = preview.viewer_auxiliary_notices(state);
    if notices.is_empty() {
        return None;
    }
    let fallback;
    let localizer = match localizer {
        Some(localizer) => localizer,
        None => {
            fallback = Localizer::new(AppUiLocale::ZhCn).ok()?;
            &fallback
        }
    };
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("count", notices.len() as i64);
    let summary = localizer.format("viewer-auxiliary-effects-skipped", Some(&args));
    let detail = notices
        .iter()
        .filter_map(|notice| viewer_auxiliary_detail(state, notice, localizer))
        .collect::<Vec<_>>()
        .join("\n");
    Some((summary, detail))
}

fn viewer_auxiliary_detail(
    state: &AppState,
    notice: &ViewerAuxiliaryNotice,
    localizer: &Localizer,
) -> Option<String> {
    use mondrian_core::{
        timeline_data::{TimelineClipEndpointContext, TimelineClipExecutionRef},
        GradeGraphNodeKind,
    };
    use mondrian_effects::AuxiliaryPreviewFallbackCause;
    use mondrian_renderer::{PreparedAuxiliaryConsumerLocation, PreparedGradeAssignmentScope};
    let find_sequence = |id| state.sequences().iter().find(|sequence| sequence.id == id);
    let sequence = find_sequence(notice.sequence_id)?;
    let mut location = Vec::new();
    let mut push_placement = |placement: TimelineClipExecutionRef| -> Option<()> {
        let owner = find_sequence(placement.sequence_id)?;
        let clip = owner.find_clip(placement.clip_id)?;
        location.push(owner.name.clone());
        location.push(clip.label.clone().unwrap_or_else(|| default_clip_label(clip)));
        match placement.endpoint {
            TimelineClipEndpointContext::Ordinary => {}
            TimelineClipEndpointContext::TransitionLeft { .. } => {
                location.push(localizer.text("viewer-auxiliary-transition-outgoing"));
            }
            TimelineClipEndpointContext::TransitionRight { .. } => {
                location.push(localizer.text("viewer-auxiliary-transition-incoming"));
            }
        }
        Some(())
    };
    for step in notice.path.iter() {
        let placement = match step {
            mondrian_renderer::PreparedVisualInstanceStep::Nested(step) => Some(step.placement),
            mondrian_renderer::PreparedVisualInstanceStep::Auxiliary(key) => key.placement,
        };
        if let Some(placement) = placement {
            push_placement(placement)?;
        }
    }
    if let Some(placement) = notice.placement {
        push_placement(placement)?;
    } else {
        location.push(sequence.name.clone());
    }
    let effect_id = notice.fallback.effect_id();
    let effect = match notice.location {
        PreparedAuxiliaryConsumerLocation::ClipEffect => sequence
            .find_clip(notice.placement?.clip_id)?
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)?,
        PreparedAuxiliaryConsumerLocation::Grade { scope, definition, node } => {
            let grade = sequence.grade_definition(definition)?;
            location.push(localizer.text(match scope {
                PreparedGradeAssignmentScope::GroupPreClip => "viewer-auxiliary-grade-before",
                PreparedGradeAssignmentScope::Clip => "inspector-grade-clip",
                PreparedGradeAssignmentScope::GroupPostClip => "viewer-auxiliary-grade-after",
                PreparedGradeAssignmentScope::Timeline => "inspector-grade-timeline",
            }));
            location.push(grade.name.clone());
            let version = grade.active()?;
            let node = version.graph.nodes.iter().find(|candidate| candidate.id == node)?;
            let GradeGraphNodeKind::Effect { effect, .. } = &node.kind else {
                return None;
            };
            if effect.id != effect_id {
                return None;
            }
            effect
        }
    };
    let (_, property) = effect.properties.iter().find(|(_, property)| {
        property.descriptor.parameter_id() == notice.fallback.parameter_id()
    })?;
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("location", location.join(" › "));
    args.set(
        "effect",
        localized_effect_name(&effect.effect_type, Some(localizer)),
    );
    args.set(
        "parameter",
        localizer.parameter_text(
            &property.descriptor.schema.message_id,
            &property.descriptor.display_name,
        ),
    );
    args.set(
        "reason",
        localizer.text(match notice.fallback.cause() {
            AuxiliaryPreviewFallbackCause::Unbound => "viewer-auxiliary-unbound",
            AuxiliaryPreviewFallbackCause::Unavailable => "viewer-auxiliary-unavailable",
        }),
    );
    Some(localizer.format("viewer-auxiliary-detail", Some(&args)))
}

fn viewer_paint_model(state: &AppState, sequence: &Sequence) -> Option<ViewerPaintModel> {
    let capture = state.selected_paint_capture()?;
    let transform = viewer_clip_transform_model(state, sequence)?;
    if capture.clip != transform.clip_id || !transform.overlay.editable {
        return None;
    }
    let mut liquify_guides = None;
    let repair_geometry = if capture.repair_hint().is_some() || capture.liquify_brush().is_some() {
        let (_, clip) = clip_for_selection(sequence, &state.primary_selected_clip()?)?;
        liquify_guides = capture.liquify_guides(clip);
        let geometry = if clip.media_asset_id().is_some() {
            ViewerRepairGeometry::media(viewer_media_picture_geometry(state, clip)?)
        } else {
            let owner = match clip.nested_sequence_id() {
                Some(id) => state.sequences().iter().find(|child| child.id == id)?,
                None => sequence,
            };
            let [width, height] = transform.overlay.frame_extent;
            ViewerRepairGeometry {
                source_extent: [
                    width * owner.settings.pixel_aspect_ratio.ratio().unwrap_or(1.0),
                    height,
                ],
                display_from_source: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            }
        };
        Some(geometry)
    } else {
        None
    };
    let guides = repair_geometry.map_or_else(Vec::new, |geometry| {
        state
            .repair_patch_guides(capture)
            .into_iter()
            .map(|patch| geometry.guide(patch))
            .collect()
    });
    Some(ViewerPaintModel {
        capture,
        overlay: transform.overlay,
        guides,
        repair_geometry,
        liquify_guides,
    })
}

fn viewer_clip_transform_model(
    state: &AppState,
    sequence: &Sequence,
) -> Option<ViewerClipTransformModel> {
    let selection = state.primary_selected_clip()?;
    let (selection, clip) = clip_for_selection(sequence, &selection)?;
    if !selection.is_video_track
        || state
            .primary_selected_mask()
            .is_some_and(|(_, clip_id, _)| clip_id == selection.clip_id)
    {
        return None;
    }
    let track = sequence.video_tracks.iter().find(|track| track.id == selection.track_id)?;
    if !track.is_visible || track.is_muted || clip.is_disabled {
        return None;
    }
    let time = state.current_timeline_time().ok().flatten().unwrap_or(sequence.playhead);
    if !clip.contains(time).ok()? {
        return None;
    }
    let author_time = clip.clamped_visual_author_time(time).ok()?;
    let parameters = clip.intrinsic_parameter_bag();
    let frame_extent = viewer_clip_frame_extent(state, sequence, clip)?;
    Some(ViewerClipTransformModel {
        clip_id: clip.id,
        position: parameters.address_for_path(Transform2D::POSITION_PATH)?,
        scale: parameters.address_for_path(Transform2D::SCALE_PATH)?,
        rotation: parameters.address_for_path(Transform2D::ROTATION_PATH)?,
        anchor: parameters.address_for_path(Transform2D::ANCHOR_POINT_PATH)?,
        overlay: ViewerClipTransform {
            frame_extent,
            position: clip.transform.get_position(author_time).to_array(),
            scale: clip.transform.get_scale(author_time).to_array(),
            rotation_degrees: clip_rotation_degrees(clip, time),
            anchor: clip.transform.get_anchor_point(author_time).to_array(),
            editable: !state.is_playing() && !track.is_locked,
        },
    })
}

fn viewer_clip_frame_extent(
    state: &AppState,
    sequence: &Sequence,
    clip: &Clip,
) -> Option<[f32; 2]> {
    let resolution = if clip.media_asset_id().is_some() {
        let geometry = viewer_media_picture_geometry(state, clip)?;
        let [width, height] = geometry.display_extent();
        [width as f32, height as f32]
    } else if let Some(child_id) = clip.nested_sequence_id() {
        let child = state.sequences().iter().find(|child| child.id == child_id)?;
        [
            child.settings.resolution.width as f32,
            child.settings.resolution.height as f32,
        ]
    } else {
        [
            sequence.settings.resolution.width as f32,
            sequence.settings.resolution.height as f32,
        ]
    };
    resolution
        .into_iter()
        .all(|extent| extent.is_finite() && extent > 0.0)
        .then_some(resolution)
}

fn viewer_media_picture_geometry(
    state: &AppState,
    clip: &Clip,
) -> Option<mondrian_core::ResolvedPictureGeometry> {
    let asset = state.asset_library()?.get_asset(clip.media_asset_id()?).ok()??;
    let video = asset.media_probe()?.primary_video()?;
    mondrian_core::ResolvedPictureGeometry::resolve_with_overrides(
        mondrian_core::Resolution { width: video.width, height: video.height },
        video.picture,
        clip.media_interpretation()?.picture_overrides(),
    )
    .ok()
}

pub(super) fn viewer_power_window_model(
    state: &AppState,
    sequence: &Sequence,
) -> Option<ViewerPowerWindowModel> {
    let target = MaskEditorTarget::selected(state)?;
    let selection = state.primary_selected_clip()?;
    let (resolved_selection, clip) = clip_for_selection(sequence, &selection)?;
    let mask = clip.mask(target.mask_id)?;
    let timeline_time = state.current_timeline_time().ok()?.unwrap_or(sequence.playhead);
    let author_time = clip.clamped_visual_author_time(timeline_time).ok()?;
    let shape = viewer_power_window_shape(&mask.evaluate_at(author_time).shape);
    Some(ViewerPowerWindowModel {
        target,
        author_time,
        presentation: MaskEditorSettings::default(),
        overlay: ViewerPowerWindow {
            shape,
            editable: !state.is_playing()
                && !mask.locked
                && !selected_clip_track_is_locked(state, resolved_selection),
        },
    })
}

fn viewer_power_window_shape(shape: &MaskShape) -> ViewerPowerWindowShape {
    match shape {
        MaskShape::Rectangle { x, y, width, height, corner_radius } => {
            ViewerPowerWindowShape::Rectangle {
                x: *x,
                y: *y,
                width: *width,
                height: *height,
                corner_radius: *corner_radius,
            }
        }
        MaskShape::Ellipse { center, radii } => {
            ViewerPowerWindowShape::Ellipse { center: center.to_array(), radii: radii.to_array() }
        }
        MaskShape::Path { points, closed } => ViewerPowerWindowShape::Bezier {
            points: points
                .iter()
                .map(|point| ViewerPowerWindowBezierPoint {
                    position: point.position.to_array(),
                    control_in: point.control_in.to_array(),
                    control_out: point.control_out.to_array(),
                })
                .collect(),
            closed: *closed,
        },
    }
}

pub(super) fn mask_shape_from_viewer(shape: ViewerPowerWindowShape) -> MaskShape {
    match shape {
        ViewerPowerWindowShape::Rectangle { x, y, width, height, corner_radius } => {
            MaskShape::Rectangle { x, y, width, height, corner_radius }
        }
        ViewerPowerWindowShape::Ellipse { center, radii } => MaskShape::Ellipse {
            center: glam::Vec2::from_array(center),
            radii: glam::Vec2::from_array(radii),
        },
        ViewerPowerWindowShape::Bezier { points, closed } => MaskShape::Path {
            points: points
                .into_iter()
                .map(|point| mondrian_effects::BezierPoint {
                    position: glam::Vec2::from_array(point.position),
                    control_in: glam::Vec2::from_array(point.control_in),
                    control_out: glam::Vec2::from_array(point.control_out),
                })
                .collect(),
            closed,
        },
    }
}

fn viewer_processor_progress_status(
    state: &AppState,
    fallback: String,
    tone: ViewerStatusTone,
    localizer: Option<&Localizer>,
) -> (String, ViewerStatusTone) {
    let Some(receipt) = state.processor_feedback.active_progress() else {
        return (fallback, tone);
    };
    let progress = &receipt.progress.progress;
    let percent = (progress.fraction() * 100.0).round() as u8;
    let text = if let Some(localizer) = localizer {
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("message", progress.label().text());
        args.set("percent", i64::from(percent));
        localizer.format("viewer-native-progress", Some(&args))
    } else {
        format!("{} · {}%", progress.label().text(), percent)
    };
    (text, ViewerStatusTone::Neutral)
}

fn viewer_status(
    playing: bool,
    preview_waiting: bool,
    color_rejected: bool,
    unavailability: Option<PreviewUnavailabilityDisposition>,
    localizer: Option<&Localizer>,
) -> (String, ViewerStatusTone) {
    let (id, fallback) = if preview_waiting {
        ("viewer-loading", "预览准备中")
    } else if color_rejected {
        ("viewer-color-rejected", "色彩解释被拒绝")
    } else if unavailability == Some(PreviewUnavailabilityDisposition::Blocked) {
        ("viewer-blocked", "预览被阻止")
    } else if unavailability == Some(PreviewUnavailabilityDisposition::Failed) {
        ("viewer-failed", "预览失败")
    } else if playing {
        ("viewer-playing", "播放中")
    } else {
        ("viewer-ready", "就绪")
    };
    let tone = if preview_waiting
        || color_rejected
        || matches!(
            unavailability,
            Some(
                PreviewUnavailabilityDisposition::Blocked
                    | PreviewUnavailabilityDisposition::Failed
            )
        ) {
        ViewerStatusTone::Warning
    } else if playing {
        ViewerStatusTone::Accent
    } else {
        ViewerStatusTone::Neutral
    };
    (viewer_text(localizer, id, fallback), tone)
}

fn viewer_text(localizer: Option<&Localizer>, id: &str, fallback: &str) -> String {
    localizer.map_or_else(|| fallback.to_owned(), |localizer| localizer.text(id))
}

fn viewer_frame_count(count: i64, localizer: Option<&Localizer>) -> String {
    if let Some(localizer) = localizer {
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("count", count);
        localizer.format("viewer-frame-count", Some(&args))
    } else {
        format!("{count} 帧")
    }
}

fn viewer_color_rejection_empty_message(
    rejection: &ViewerPreviewColorRejectionModel,
    localizer: Option<&Localizer>,
) -> String {
    let summary = &rejection.diagnostic_issue_summary;
    let issue_tags = color_issue_summary_tags(summary);
    let issues = if issue_tags.is_empty() {
        "none".to_owned()
    } else {
        issue_tags.join(" / ")
    };
    if let Some(localizer) = localizer {
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("asset", rejection.path.display().to_string());
        args.set("policy", format!("{:?}", rejection.missing_metadata_policy));
        args.set("source", format!("{:?}", rejection.source));
        args.set("method", format!("{:?}", summary.method));
        args.set("confidence", format!("{:?}", summary.confidence));
        args.set("warnings", summary.warning_count as i64);
        args.set("issues", issues);
        args.set("detail", rejection.diagnostic_summary.clone());
        return localizer.format("viewer-color-rejection-detail", Some(&args));
    }
    format!(
        "色彩解释被拒绝\n素材：{}\n策略：{:?} / {:?}\n检测：{:?} / {:?} / warnings {}\n问题：{}\n{}",
        rejection.path.display(),
        rejection.missing_metadata_policy,
        rejection.source,
        summary.method,
        summary.confidence,
        summary.warning_count,
        issues,
        rejection.diagnostic_summary
    )
}

fn viewer_preview_quality_label(scale: f32) -> String {
    let scale = normalize_preview_resolution_scale(scale);
    if (scale - 1.0).abs() <= f32::EPSILON {
        "1/1".into()
    } else if (scale - 0.5).abs() <= f32::EPSILON {
        "1/2".into()
    } else if (scale - 0.25).abs() <= f32::EPSILON {
        "1/4".into()
    } else {
        "1/8".into()
    }
}

/// Timeline panel data in frame space.
#[derive(Debug, Clone)]
pub struct TimelinePanelModel {
    pub tracks: Vec<TimelineTrack>,
    pub playhead_frame: i64,
    pub in_point_frame: i64,
    pub out_point_frame: Option<i64>,
    pub timeline_display: TimelineDisplayContract,
    pub enabled: bool,
    /// Language-neutral empty or invalid status, formatted using the current UI locale.
    pub empty_message: Option<AppMessage>,
    edit_availability: Option<TimelineEditAvailability>,
    track_refs: Vec<AppTimelineTrackRef>,
    clip_refs: Vec<Vec<ClipId>>,
    transition_refs: Vec<Vec<VideoTransitionId>>,
    nested_sequence_refs: Vec<Vec<Option<SequenceId>>>,
    pub waveform_display: WaveformDisplay,
    pub(crate) waveform_source: Option<AudioWaveformSource>,
}

impl Default for TimelinePanelModel {
    fn default() -> Self {
        Self {
            tracks: Vec::new(),
            playhead_frame: 0,
            in_point_frame: 0,
            out_point_frame: None,
            timeline_display: TimelineDisplayContract::default(),
            enabled: false,
            empty_message: None,
            edit_availability: None,
            track_refs: Vec::new(),
            clip_refs: Vec::new(),
            transition_refs: Vec::new(),
            nested_sequence_refs: Vec::new(),
            waveform_display: WaveformDisplay::BottomAligned,
            waveform_source: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct TimelineEditAvailability {
    cut: bool,
    copy: bool,
    paste: bool,
    duplicate: bool,
    delete: bool,
    ripple_delete: bool,
    split: bool,
    trim_in_to_playhead: bool,
    trim_out_to_playhead: bool,
    roll_cut_to_playhead: bool,
    set_selected_enabled: bool,
    mark_in: bool,
    mark_out: bool,
    clear_in_out: bool,
    lift_range: bool,
    extract_range: bool,
    toggle_playback: bool,
}

impl TimelineEditAvailability {
    fn from_app_state(state: &AppState) -> Self {
        Self {
            cut: app_state_action_enabled(&Action::Cut, state),
            copy: app_state_action_enabled(&Action::Copy, state),
            paste: app_state_action_enabled(&Action::Paste, state),
            duplicate: app_state_action_enabled(&Action::Duplicate, state),
            delete: app_state_action_enabled(&Action::DeleteSelection, state),
            ripple_delete: app_state_action_enabled(&Action::RippleDeleteSelection, state),
            split: app_state_action_enabled(&Action::SplitClipAtPlayhead, state),
            trim_in_to_playhead: app_state_action_enabled(
                &timeline_trim_selected_clips_to_playhead_action(TimelineTrimPayloadEdge::In),
                state,
            ),
            trim_out_to_playhead: app_state_action_enabled(
                &timeline_trim_selected_clips_to_playhead_action(TimelineTrimPayloadEdge::Out),
                state,
            ),
            roll_cut_to_playhead: app_state_action_enabled(
                &timeline_roll_selected_cut_to_playhead_action(),
                state,
            ),
            set_selected_enabled: selected_clip_tracks_are_editable(state),
            mark_in: app_state_action_enabled(&Action::MarkInAtPlayhead, state),
            mark_out: app_state_action_enabled(&Action::MarkOutAtPlayhead, state),
            clear_in_out: app_state_action_enabled(&timeline_clear_in_out_points_action(), state),
            lift_range: app_state_action_enabled(&timeline_lift_range_action(), state),
            extract_range: app_state_action_enabled(&timeline_extract_range_action(), state),
            toggle_playback: app_state_action_enabled(&Action::TogglePlay, state),
        }
    }

    fn allows(self, command: TimelineEditCommand) -> bool {
        match command {
            TimelineEditCommand::CutSelection => self.cut,
            TimelineEditCommand::CopySelection => self.copy,
            TimelineEditCommand::PasteAtPlayhead => self.paste,
            TimelineEditCommand::DuplicateSelection => self.duplicate,
            TimelineEditCommand::DeleteSelection => self.delete,
            TimelineEditCommand::RippleDeleteSelection => self.ripple_delete,
            TimelineEditCommand::SplitAtPlayhead => self.split,
            TimelineEditCommand::TrimSelectionInToPlayhead => self.trim_in_to_playhead,
            TimelineEditCommand::TrimSelectionOutToPlayhead => self.trim_out_to_playhead,
            TimelineEditCommand::RollSelectedCutToPlayhead => self.roll_cut_to_playhead,
            TimelineEditCommand::EnableSelection | TimelineEditCommand::DisableSelection => {
                self.set_selected_enabled
            }
            TimelineEditCommand::LinkSelection | TimelineEditCommand::UnlinkSelection => true,
            TimelineEditCommand::LiftInOutRange => self.lift_range,
            TimelineEditCommand::ExtractInOutRange => self.extract_range,
            TimelineEditCommand::OpenNestedSequence(_) => true,
            TimelineEditCommand::MarkInAtPlayhead => self.mark_in,
            TimelineEditCommand::MarkOutAtPlayhead => self.mark_out,
            TimelineEditCommand::ClearInOutPoints => self.clear_in_out,
            TimelineEditCommand::TogglePlayback => self.toggle_playback,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AppTimelineTrackRef {
    track_id: TrackId,
    is_video_track: bool,
}

impl TimelinePanelModel {
    /// Snapshot the app timeline with app-level command availability.
    pub fn from_app_state(state: &AppState) -> Self {
        state.active_sequence().map_or_else(Self::empty, |sequence| {
            Self::from_sequence_with_library(
                sequence,
                state.selected_clips(),
                state.selected_tracks(),
                state.asset_library(),
                state.selected_video_transition(),
                Some(state),
            )
            .with_playhead_frame(state.current_frame())
            .with_app_edit_availability(state)
        })
    }

    /// Map the current timeline sequence into app UI timeline view models.
    ///
    /// The widget layer stays index-based and domain-light; this adapter is the
    /// app-side boundary that carries stable track/clip ids into emitted
    /// actions.
    pub fn from_sequence(
        sequence: &Sequence,
        selected_clips: &[SelectedClipRef],
        selected_tracks: &[TrackId],
    ) -> Self {
        Self::from_sequence_with_library(
            sequence,
            selected_clips,
            selected_tracks,
            None,
            None,
            None,
        )
    }

    /// Same as [`from_sequence`] but attaches audio waveform peaks for
    /// clips whose backing assets exist in `library`.
    fn from_sequence_with_library(
        sequence: &Sequence,
        selected_clips: &[SelectedClipRef],
        selected_tracks: &[TrackId],
        library: Option<&AssetLibrary>,
        selected_transition: Option<SelectedVideoTransitionRef>,
        state: Option<&AppState>,
    ) -> Self {
        let transition_handle_states = state.map(AppState::video_transition_handle_states);
        let mut link_groups = BTreeMap::<ClipLinkGroupId, (usize, bool)>::new();
        for track in sequence.video_tracks.iter().chain(&sequence.audio_tracks) {
            for clip in &track.clips {
                if let Some(group) = clip.link_group {
                    let entry = link_groups.entry(group).or_insert((0, true));
                    entry.0 += 1;
                    entry.1 &= !track.is_locked;
                }
            }
        }
        let video_tracks = sequence.video_tracks.iter().enumerate().rev().map(|(index, track)| {
            let label = format!("V{}", index + 1);
            let mut projection = timeline_track_projection_from_sequence_track(
                track,
                true,
                sequence.settings.frame_rate,
                selected_clips,
                selected_tracks,
                library,
                &link_groups,
                state.is_none_or(|state| state.timeline_track_targeted(sequence.id, track.id)),
                state.is_none_or(|state| state.timeline_track_sync_locked(sequence.id, track.id)),
            );
            projection.track.label = label;
            let transition_views = timeline_transition_views_for_track(
                sequence,
                track,
                sequence.settings.frame_rate,
                selected_transition,
                transition_handle_states.as_deref(),
            );
            let transition_ids = transition_views
                .iter()
                .map(|(transition_id, _)| *transition_id)
                .collect::<Vec<_>>();
            projection.track.transitions =
                transition_views.into_iter().map(|(_, transition)| transition).collect();
            (
                AppTimelineTrackRef { track_id: track.id, is_video_track: true },
                projection.clip_ids,
                projection.nested_sequence_ids,
                transition_ids,
                projection.track,
            )
        });
        let audio_tracks = sequence.audio_tracks.iter().enumerate().map(|(index, track)| {
            let mut projection = timeline_track_projection_from_sequence_track(
                track,
                false,
                sequence.settings.frame_rate,
                selected_clips,
                selected_tracks,
                library,
                &link_groups,
                state.is_none_or(|state| state.timeline_track_targeted(sequence.id, track.id)),
                state.is_none_or(|state| state.timeline_track_sync_locked(sequence.id, track.id)),
            );
            projection.track.label = format!("A{}", index + 1);
            (
                AppTimelineTrackRef { track_id: track.id, is_video_track: false },
                projection.clip_ids,
                projection.nested_sequence_ids,
                Vec::new(),
                projection.track,
            )
        });

        let mut tracks = Vec::new();
        let mut track_refs = Vec::new();
        let mut clip_refs = Vec::new();
        let mut nested_sequence_refs = Vec::new();
        let mut transition_refs = Vec::new();
        for (track_ref, clip_ids, nested_ids, transition_ids, track) in
            video_tracks.chain(audio_tracks)
        {
            track_refs.push(track_ref);
            clip_refs.push(clip_ids);
            nested_sequence_refs.push(nested_ids);
            transition_refs.push(transition_ids);
            tracks.push(track);
        }
        let display = sequence.settings.timeline_display_contract();
        let display_valid = display.is_ok();
        let display_error = display.as_ref().err().map(|error| {
            AppMessage::new("timeline-invalid-display")
                .with_message("reason", AppMessage::from_error(error))
        });
        let empty_message = display_error
            .or_else(|| tracks.is_empty().then(|| AppMessage::new("timeline-empty-no-tracks")));
        Self {
            tracks,
            playhead_frame: sequence
                .playhead
                .to_frame_position(sequence.settings.frame_rate, FrameRounding::Nearest)
                .map(|position| position.frame.max(0))
                .unwrap_or(0),
            in_point_frame: sequence
                .in_point()
                .to_frame_position(sequence.settings.frame_rate, FrameRounding::Floor)
                .map(|position| position.frame.max(0))
                .unwrap_or(0),
            out_point_frame: sequence.out_point().and_then(|time| {
                time.to_frame_position(sequence.settings.frame_rate, FrameRounding::Floor)
                    .ok()
                    .map(|position| position.frame.max(0))
            }),
            timeline_display: display.unwrap_or_default(),
            enabled: display_valid,
            empty_message,
            edit_availability: None,
            track_refs,
            clip_refs,
            transition_refs,
            nested_sequence_refs,
            waveform_display: WaveformDisplay::BottomAligned,
            waveform_source: None,
        }
    }

    /// Empty timeline shown before a sequence is open.
    pub fn empty() -> Self {
        Self {
            tracks: Vec::new(),
            playhead_frame: 0,
            in_point_frame: 0,
            out_point_frame: None,
            timeline_display: TimelineDisplayContract::default(),
            enabled: false,
            empty_message: Some(AppMessage::new("timeline-empty-no-sequence")),
            edit_availability: Some(TimelineEditAvailability::default()),
            track_refs: Vec::new(),
            clip_refs: Vec::new(),
            transition_refs: Vec::new(),
            nested_sequence_refs: Vec::new(),
            waveform_display: WaveformDisplay::BottomAligned,
            waveform_source: None,
        }
    }

    /// Override the playhead frame when the app playback state is newer than
    /// the serialized sequence playhead.
    pub fn with_playhead_frame(mut self, frame: i64) -> Self {
        self.playhead_frame = frame.max(0);
        self
    }

    fn with_app_edit_availability(mut self, state: &AppState) -> Self {
        self.edit_availability = Some(TimelineEditAvailability::from_app_state(state));
        self
    }

    fn edit_command_available(&self, command: TimelineEditCommand) -> bool {
        self.edit_availability.is_none_or(|availability| availability.allows(command))
    }

    fn clip_identity(
        &self,
        clip_ref: TimelineClipRef,
        mode: TimelineClipSelectionMode,
    ) -> Option<TimelineSelectClipPayload> {
        let clip_id = self.clip_id(clip_ref)?;
        let mode = match mode {
            TimelineClipSelectionMode::Replace => TimelineClipSelectionModePayload::Replace,
            TimelineClipSelectionMode::Toggle => TimelineClipSelectionModePayload::Toggle,
            TimelineClipSelectionMode::Preserve => TimelineClipSelectionModePayload::Preserve,
        };
        Some(TimelineSelectClipPayload { clip_id, mode })
    }

    fn clip_id(&self, clip_ref: TimelineClipRef) -> Option<ClipId> {
        self.clip_refs.get(clip_ref.track_index)?.get(clip_ref.clip_index).copied()
    }

    fn transition_identity(
        &self,
        transition_ref: TimelineTransitionRef,
    ) -> Option<VideoTransitionTargetPayload> {
        let transition_id = *self
            .transition_refs
            .get(transition_ref.track_index)?
            .get(transition_ref.transition_index)?;
        Some(VideoTransitionTargetPayload { transition_id })
    }

    fn cut_transition_payload(
        &self,
        cut_ref: TimelineCutRef,
    ) -> Option<VideoTransitionCreateCrossDissolvePayload> {
        let clips = self.clip_refs.get(cut_ref.track_index)?;
        Some(VideoTransitionCreateCrossDissolvePayload {
            left_clip_id: *clips.get(cut_ref.left_clip_index)?,
            right_clip_id: *clips.get(cut_ref.right_clip_index)?,
            handle_policy: VideoTransitionHandlePolicy::Reject,
        })
    }

    fn transition_resize_payload(
        &self,
        resize: TimelineTransitionResize,
    ) -> Option<VideoTransitionSetRangePayload> {
        let transition_id = self.transition_identity(resize.transition_ref)?.transition_id;
        let start_frame = resize.new_start_frame.max(0);
        let end_frame =
            resize.new_start_frame.saturating_add(resize.new_duration_frames.max(1)).max(1);
        let frame_rate = self.timeline_display.frame_rate();
        let time_base = Rational::new(frame_rate.den, frame_rate.num);
        let start =
            TimelineTime::from_frame_position(FramePosition::new(start_frame, time_base)).ok()?;
        let end =
            TimelineTime::from_frame_position(FramePosition::new(end_frame, time_base)).ok()?;
        let requested_range = TimelineTimeRange::new(start, end.checked_sub(start).ok()?).ok()?;
        Some(VideoTransitionSetRangePayload {
            transition_id,
            requested_range,
            handle_policy: VideoTransitionHandlePolicy::Reject,
        })
    }

    fn open_nested_payload(&self, clip_ref: TimelineClipRef) -> Option<SequenceTargetPayload> {
        let sequence_id = self
            .nested_sequence_refs
            .get(clip_ref.track_index)?
            .get(clip_ref.clip_index)
            .copied()
            .flatten()?;
        Some(SequenceTargetPayload { sequence_id })
    }

    fn track_identity(&self, track_ref: TimelineTrackRef) -> Option<AppTimelineTrackRef> {
        self.track_refs.get(track_ref.track_index).copied()
    }

    fn track_control_payload(
        &self,
        control: TimelineTrackControl,
        track_ref: TimelineTrackRef,
        track: &TimelineTrack,
    ) -> Option<TrackSetAuthorControlPayload> {
        let identity = self.track_identity(track_ref)?;
        let (control, enabled) = match control {
            TimelineTrackControl::Target | TimelineTrackControl::SyncLock => return None,
            TimelineTrackControl::Visibility => (TrackAuthorControl::Visibility, !track.visible),
            TimelineTrackControl::Mute => (TrackAuthorControl::Mute, !track.muted),
            TimelineTrackControl::Lock => (TrackAuthorControl::Lock, !track.locked),
        };
        Some(TrackSetAuthorControlPayload { track_id: identity.track_id, control, enabled })
    }

    fn track_targeting_payload(
        &self,
        control: TimelineTrackControl,
        track_ref: TimelineTrackRef,
        track: &TimelineTrack,
    ) -> Option<TrackSetEditPolicyPayload> {
        let identity = self.track_identity(track_ref)?;
        let (control, enabled) = match control {
            TimelineTrackControl::Target => (TrackEditPolicyControl::Target, !track.targeted),
            TimelineTrackControl::SyncLock => {
                (TrackEditPolicyControl::SyncLock, !track.sync_locked)
            }
            TimelineTrackControl::Visibility
            | TimelineTrackControl::Mute
            | TimelineTrackControl::Lock => return None,
        };
        Some(TrackSetEditPolicyPayload { track_id: identity.track_id, control, enabled })
    }

    fn track_move_payload(&self, movement: TimelineTrackMove) -> Option<TrackMovePayload> {
        let source = self.track_identity(movement.track_ref)?;
        let target = *self.track_refs.get(movement.new_track_index)?;
        if source.is_video_track != target.is_video_track
            || movement.old_track_index == movement.new_track_index
            || source.track_id == target.track_id
        {
            return None;
        }
        let moved_toward_display_start = movement.new_track_index < movement.old_track_index;
        let placement = if moved_toward_display_start == source.is_video_track {
            TrackRelativePlacement::After(target.track_id)
        } else {
            TrackRelativePlacement::Before(target.track_id)
        };
        Some(TrackMovePayload { track_id: source.track_id, placement })
    }

    fn asset_drop_payload(&self, drop: TimelineAssetDrop) -> Option<TimelineDropAssetPayload> {
        let target = self.track_identity(drop.track_ref)?;
        let frame_rate = self.timeline_display.frame_rate();
        Some(TimelineDropAssetPayload {
            asset_id: drop.asset_id,
            target_track_id: target.track_id,
            position: FramePosition::new(
                drop.frame.max(0),
                Rational::new(frame_rate.den, frame_rate.num),
            ),
        })
    }

    fn file_drop_payload(&self, drop: TimelineFileDrop) -> Option<TimelineDropFilePayload> {
        let target = self.track_identity(drop.track_ref)?;
        let frame_rate = self.timeline_display.frame_rate();
        Some(TimelineDropFilePayload {
            path: drop.path,
            target_track_id: target.track_id,
            position: FramePosition::new(
                drop.frame.max(0),
                Rational::new(frame_rate.den, frame_rate.num),
            ),
        })
    }

    fn move_payload(&self, movement: TimelineClipMove) -> Option<TimelineMoveClipPayload> {
        let clip_id = self.clip_id(movement.clip_ref)?;
        let source = *self.track_refs.get(movement.clip_ref.track_index)?;
        let target = *self.track_refs.get(movement.new_track_index)?;
        if source.is_video_track != target.is_video_track {
            return None;
        }
        Some(TimelineMoveClipPayload {
            target_track_id: target.track_id,
            clip_id,
            position: FramePosition::new(
                movement.new_start_frame.max(0),
                Rational::new(
                    self.timeline_display.frame_rate().den,
                    self.timeline_display.frame_rate().num,
                ),
            ),
        })
    }

    fn trim_payload(&self, trim: TimelineClipTrim) -> Option<TimelineTrimClipsPayload> {
        let clip_id = self.clip_id(trim.clip_ref)?;
        let edge = match trim.edge {
            TimelineTrimEdge::In => TimelineTrimPayloadEdge::In,
            TimelineTrimEdge::Out => TimelineTrimPayloadEdge::Out,
        };
        let frame = match trim.edge {
            TimelineTrimEdge::In => trim.new_start_frame,
            TimelineTrimEdge::Out => trim.new_start_frame.checked_add(trim.new_duration_frames)?,
        };
        Some(TimelineTrimClipsPayload {
            clip_ids: vec![clip_id],
            edge,
            position: FramePosition::new(
                frame.max(0),
                Rational::new(
                    self.timeline_display.frame_rate().den,
                    self.timeline_display.frame_rate().num,
                ),
            ),
        })
    }
}

/// One editable key projected into the normalized Curve Editor viewport.
#[derive(Debug, Clone)]
pub struct InspectorCurveKeyModel {
    /// Stable author identity. Virtual Clip-boundary points have no key yet.
    pub keyframe_id: Option<KeyframeId>,
    /// Current authoring preset when one complete key exists.
    pub interpolation: Option<InterpolationType>,
    /// Normalized screen-space position.
    pub point: CurvePoint,
}

/// Stable author target plus editable keys and read-only evaluated samples.
#[derive(Debug, Clone)]
pub struct InspectorCurveModel {
    /// Explicit owner selection projected after author commands such as Paste.
    pub selected_keyframe_ids: Vec<KeyframeId>,
    /// Current exact Clip author time, retained when a selection removes every key.
    pub(crate) author_time: TimelineTime,
    /// Exact duration of one sequence frame in this owner time domain.
    pub(crate) frame_time_step: TimelineTime,
    /// Immutable canonical property used solely to derive current display samples.
    pub(crate) curve_source: std::sync::Arc<mondrian_core::automation::AnimatedProperty>,
    /// Exact owner-local interval represented by the normalized graph.
    pub(crate) owner_range: mondrian_core::TimelineTimeRange,
    /// Stable property instance and definition identity.
    pub property: AnimationParameterAddress,
    /// Validated soft display bounds, hard input bounds and author-unit step.
    pub value_axis: mondrian_ui_widgets::CurveValueAxis,
    /// Editable keys in monotonic-time order.
    pub keys: Vec<InspectorCurveKeyModel>,
    /// Evaluated samples used to paint Hold/Bezier semantics faithfully.
    pub display_points: Vec<CurvePoint>,
}

/// Stable Clip-owned parameter targets projected for direct Inspector gestures.
#[derive(Debug, Clone)]
pub struct InspectorVisualParameterTargets {
    /// Transform opacity parameter, present for every visual Clip.
    pub opacity: Option<AnimationParameterAddress>,
    /// Transform position parameter, absent for Clip kinds that expose opacity only.
    pub position: Option<AnimationParameterAddress>,
    /// Transform scale parameter, absent for Clip kinds that expose opacity only.
    pub scale: Option<AnimationParameterAddress>,
    /// Transform anchor parameter, absent for Clip kinds that expose opacity only.
    pub anchor: Option<AnimationParameterAddress>,
    /// Transform rotation parameter, absent for Clip kinds that expose opacity only.
    pub rotation: Option<AnimationParameterAddress>,
}

/// Inspector fixture data independent from a concrete property widget tree.
#[derive(Debug, Clone)]
pub struct InspectorPanelModel {
    /// Selected clip targeted by value edits, if the model is backed by app state.
    pub selected_clip: Option<SelectedClipRef>,
    /// Empty-state message shown instead of clip controls when no target exists.
    /// Language-neutral empty or invalid status, formatted using the current UI locale.
    pub empty_message: Option<AppMessage>,
    /// Selected effect nested inside the selected clip.
    pub selected_effect_id: Option<EffectId>,
    /// Selected Mask nested inside the selected video Clip.
    pub selected_mask_id: Option<MaskId>,
    pub(super) mask_editor: Option<(MaskEditorTarget, MaskEditorSettings)>,
    /// Whether inspector controls may dispatch mutations for the selected clip.
    pub is_editable: bool,
    /// Human-readable reason shown when a selected clip cannot be edited.
    pub edit_disabled_reason: Option<String>,
    /// Whether the selected clip is enabled.
    pub enabled: bool,
    /// Video Clip blend-mode override and localized menu presentation.
    pub blend_mode: Option<InspectorBlendModeModel>,
    /// Opacity shown in UI percent units.
    pub opacity: f64,
    /// Solid/tint color shown by the color trigger.
    pub tint: Color,
    /// Whether the selected Clip owns the editable solid-color property.
    pub shows_tint: bool,
    /// Horizontal transform position in sequence pixels.
    pub position_x: f32,
    /// Vertical transform position in sequence pixels.
    pub position_y: f32,
    /// Horizontal transform scale shown in UI percent units.
    pub scale_x_percent: f64,
    /// Vertical transform scale shown in UI percent units.
    pub scale_y_percent: f64,
    /// Horizontal anchor coordinate in source-authoring pixels.
    pub anchor_x: f32,
    /// Vertical anchor coordinate in source-authoring pixels.
    pub anchor_y: f32,
    /// Transform rotation shown in degrees.
    pub rotation_degrees: f32,
    /// Stable author targets for direct visual parameter gestures.
    pub visual_parameters: Option<InspectorVisualParameterTargets>,
    /// Clip in point shown as an absolute timeline frame.
    pub in_frame: f32,
    /// Clip out point shown as an absolute timeline frame.
    pub out_frame: f32,
    /// Maximum timeline frame used by timing sliders.
    pub max_frame: f32,
    /// Explicit Sequence evaluation time base for timing gestures.
    pub timeline_time_base: Rational,
    /// Canonical source-time state for file-backed or nested content.
    pub source_timing: Option<InspectorSourceTimingModel>,
    /// Preferred color-picker area style for this inspector instance.
    pub tint_area_mode: ColorPickerAreaMode,
    /// Opacity animation projected through stable property/key identities.
    pub opacity_curve: Option<InspectorCurveModel>,
    /// Placement-local audio Component Edits and their source choices.
    pub audio_components: Vec<InspectorAudioComponentModel>,
    /// Unique Clip Processing Scope Racks projected through the shared Rack Module.
    pub(crate) audio_processor_racks: Vec<AudioProcessorRackModel>,
    /// Definition-backed properties owned by the selected Clip content.
    pub clip_properties: Vec<InspectorEffectPropertyModel>,
    /// Effects currently attached to the selected clip.
    pub effects: Vec<InspectorEffectModel>,
    /// Sequence-owned clip/group/timeline Grade Graph hierarchy.
    pub grade: InspectorGradeHierarchyModel,
    /// Masks currently attached to the selected video Clip.
    pub masks: Vec<InspectorMaskModel>,
}

/// One localized Clip blend-mode control; authoring uses typed modes only.
#[derive(Debug, Clone)]
pub struct InspectorBlendModeModel {
    /// Selected override, or `None` when inheriting the Track mode.
    pub selected: Option<BlendMode>,
    /// Localized property row label.
    pub row_label: String,
    /// Localized trigger text for the selected mode.
    pub selected_label: String,
    /// Canonical semantic ordering with group boundaries.
    pub options: Vec<InspectorBlendModeOption>,
}

/// One typed blend-mode choice in Inspector display order.
#[derive(Debug, Clone)]
pub struct InspectorBlendModeOption {
    /// Typed Clip override; `None` inherits the owning Track mode.
    pub mode: Option<BlendMode>,
    /// Localized display label.
    pub label: String,
    /// Whether this option begins a new visual group.
    pub separator_before: bool,
}

/// One placement-local audio Component Edit shown by the Inspector.
#[derive(Debug, Clone)]
pub struct InspectorAudioComponentModel {
    /// Stable edit identity targeted by source-selection actions.
    pub edit_id: AudioComponentEditId,
    /// Trigger text for the selected logical source.
    pub source_label: String,
    /// Valid logical sources from the owning Asset or nested Sequence.
    pub source_options: Vec<InspectorAudioSourceOptionModel>,
    /// Asset-global physical binding editor for media Components only.
    pub binding: Option<InspectorAudioBindingModel>,
    /// Exact channel-mapping policy, observed source evidence, and review matrix.
    pub(crate) channel_mapping: AudioChannelMappingModel,
    /// Whether this Component contributes signal.
    pub enabled: bool,
    /// Static post-processing placement volume in dB.
    pub volume_db: f64,
    /// Exact Component-local volume curve projected into the visible Clip span.
    pub(crate) volume_automation: Option<AudioAutomationCurveModel>,
    /// Static stereo pan/balance in normalized `[-1, 1]` units.
    pub pan: f64,
    /// Exact Component-local pan curve projected into the visible Clip span.
    pub(crate) pan_automation: Option<AudioAutomationCurveModel>,
    /// Optional exact unary fade beginning at the Clip in edge.
    pub fade_in: Option<AudioFade>,
    /// Optional exact unary fade ending at the Clip out edge.
    pub fade_out: Option<AudioFade>,
    /// Exact upper bound shared by both edge fades.
    pub clip_duration: TimelineTime,
}

/// One logical source option for a Clip audio Component Edit.
#[derive(Debug, Clone)]
pub struct InspectorAudioSourceOptionModel {
    /// Human-readable Component or public-output label.
    pub label: String,
    /// Typed target; physical media indices never enter Timeline authoring.
    pub source: AudioComponentSource,
    /// Whether this option is the edit's current source.
    pub selected: bool,
    /// Whether selecting it preserves the Clip's author invariants.
    pub selectable: bool,
}

/// Asset-global physical stream mapping shown under one media Component Edit.
#[derive(Debug, Clone)]
pub struct InspectorAudioBindingModel {
    /// Asset that owns the Component catalog.
    pub asset_id: AssetId,
    /// Stable Component identity preserved by a rebind.
    pub component_id: AudioSourceComponentId,
    /// Trigger text describing the current physical binding.
    pub label: String,
    /// Current stored probe candidates. Rebind re-probes before committing.
    pub options: Vec<InspectorAudioStreamOptionModel>,
}

/// One physical stream candidate for an explicit Asset Component repair.
#[derive(Debug, Clone)]
pub struct InspectorAudioStreamOptionModel {
    /// Human-readable stream evidence.
    pub label: String,
    /// Absolute container stream index passed to the Asset rebind transaction.
    pub stream_index: u32,
    /// Whether current stored evidence matches the Component binding exactly.
    pub selected: bool,
}

/// Effect row data shown by the app UI inspector.
#[derive(Debug, Clone)]
pub struct InspectorEffectModel {
    /// Current read-only Session address; never native or author-write authority.
    pub(crate) native_author_view: Option<mondrian_editor_state::NativeVisualAuthorView>,
    /// Shared metadata only. The actual section Widget separately acquires presence.
    pub(crate) native_gui_controller:
        Option<std::sync::Arc<crate::app::preview_native_gui::PreviewNativeGuiController>>,
    /// Effect instance id targeted by enable/disable actions.
    pub effect_id: EffectId,
    pub(crate) stabilization_status:
        Option<crate::app::clip_stabilization::ClipStabilizationStatus>,
    pub(crate) can_analyze_stabilization: bool,
    /// Human-readable effect name.
    pub label: String,
    /// Whether the effect is enabled.
    pub enabled: bool,
    /// Whether this is a Vignette with no controlled-dialect keys yet.
    pub legacy_vignette: bool,
    /// Per-property editor values, one per row in the PropertyBag.
    pub properties: Vec<InspectorEffectPropertyModel>,
    /// CMT-13 dedicated 3×4 Color Matrix projection for a complete Channel Mixer.
    pub(crate) channel_matrix: Option<crate::app_ui::channel_matrix::InspectorChannelMatrixModel>,
}

/// Compact Inspector projection of the selected Clip's grading hierarchy.
#[derive(Debug, Clone, Default)]
pub struct InspectorGradeHierarchyModel {
    pub clip_definition_id: Option<mondrian_core::GradeDefinitionId>,
    pub clip_grade: Option<String>,
    pub group: Option<String>,
    pub group_pre_grade: Option<String>,
    pub group_post_grade: Option<String>,
    pub timeline_grade: Option<String>,
    pub active_version: Option<String>,
    pub version_count: usize,
    pub node_count: usize,
    /// Clip-grade creation command admitted against current Track authority.
    pub create_clip_grade_action: Option<Action>,
    /// Sequence-level shared-definition edits admitted independently of Clip lock state.
    pub add_node_actions: Vec<InspectorGradeNodeActionModel>,
}

/// One admitted Grade Graph node command shown by the Inspector.
#[derive(Debug, Clone)]
pub struct InspectorGradeNodeActionModel {
    pub label: String,
    pub action: Action,
}

/// Display-independent primitive family of an evaluated Mask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectorMaskShapeKind {
    /// Rectangular Power Window.
    Rectangle,
    /// Elliptical Power Window.
    Ellipse,
    /// Bezier path Power Window.
    Path,
}

impl InspectorMaskShapeKind {
    const fn message_id(self) -> &'static str {
        match self {
            Self::Rectangle => "mask-shape-rectangle",
            Self::Ellipse => "mask-shape-ellipse",
            Self::Path => "mask-shape-path",
        }
    }
}

/// One Clip-local visual Mask projected into the Inspector.
#[derive(Debug, Clone)]
pub struct InspectorMaskModel {
    /// Stable Mask identity targeted by all mutations.
    pub mask_id: MaskId,
    /// Human-readable author label.
    pub label: String,
    /// Whether the Mask participates in picture execution.
    pub enabled: bool,
    /// Which parts of the render graph may use this enabled Mask.
    pub participation: MaskParticipation,
    /// Whether geometry, parameters, order, and removal are locked.
    pub locked: bool,
    /// Whether complete geometry is stored as exact Clip-local shape keys.
    pub shape_animation_enabled: bool,
    /// Current evaluated primitive family, independent of display language.
    pub shape_kind: InspectorMaskShapeKind,
    /// Latest background tracking state, when any request has run this Session.
    pub tracking_status: Option<crate::app::visual_tracking::VisualTrackingStatus>,
    /// Whether a completed recomputable recipe is persisted on the Mask.
    pub has_tracking_recipe: bool,
    /// Stable-address scalar Mask parameters.
    pub properties: Vec<InspectorEffectPropertyModel>,
}

/// One property row inside an effect inspector section.
#[derive(Debug, Clone)]
pub struct InspectorEffectPropertyModel {
    /// Stable parameter schema consumed independently from the instance address.
    pub schema: ParameterSchema,
    /// Stable owner-local parameter instance used by authoring Actions.
    pub address: AnimationParameterAddress,
    /// Namespaced property path, e.g. `effect.<id>.exposure`.
    ///
    /// This is presentation and resource-editing metadata, never Action identity.
    pub path: String,
    /// Localized property presentation, falling back to the definition-owned display name.
    pub label: String,
    /// Definition-owned Inspector group; adjacent equal values form one visual subgroup.
    pub group_name: Option<String>,
    /// Localized group heading, independent of adjacent-group identity.
    pub group_label: Option<String>,
    /// Localized hover explanation for a parameter when the definition supplies one.
    pub description: Option<String>,
    /// Display-only choice labels indexed by exact author option keys.
    pub enum_labels: BTreeMap<String, String>,
    /// The evaluated value at the current playback time.
    pub value: PropertyValue,
    /// UI min/max bounds extracted from the descriptor.
    pub min: Option<f64>,
    pub max: Option<f64>,
    /// Author-valid bounds; soft min/max above only shape slider travel.
    pub hard_min: Option<f64>,
    pub hard_max: Option<f64>,
    pub step: Option<f64>,
    /// Whether the complete author state differs from the current definition default.
    pub can_reset: bool,
    /// Whether the property supports animation.
    pub is_animatable: bool,
    /// Exact numeric key state and sampled curve for scalar Effect parameters.
    pub numeric_curve: Option<InspectorPropertyCurveModel>,
}

/// One scalar parameter curve plus its exact current-time key identity.
#[derive(Debug, Clone)]
pub struct InspectorPropertyCurveModel {
    pub curve: InspectorCurveModel,
    pub current_keyframe_id: Option<KeyframeId>,
}

fn inspector_property_model(
    path: &str,
    property: &mondrian_core::automation::AnimatedProperty,
    author_time: TimelineTime,
    localizer: &Localizer,
) -> InspectorEffectPropertyModel {
    let numeric = (property.value_type().channel_count() == 1)
        .then(|| {
            property
                .descriptor
                .schema
                .numeric
                .as_ref()
                .and_then(|contracts| contracts.first())
                .copied()
        })
        .flatten();
    InspectorEffectPropertyModel {
        schema: property.descriptor.schema.clone(),
        address: AnimationParameterAddress {
            animation_track_id: property.track_id,
            parameter_id: property.descriptor.parameter_id().clone(),
        },
        path: path.to_owned(),
        label: localizer.parameter_text(
            &property.descriptor.schema.message_id,
            &property.descriptor.display_name,
        ),
        group_name: property.descriptor.ui_metadata.group_name.clone(),
        group_label: property.descriptor.ui_metadata.group_name.as_deref().map(|group| {
            localizer.parameter_group_text(property.descriptor.parameter_id().as_str(), group)
        }),
        description: localizer.parameter_description(property.descriptor.parameter_id().as_str()),
        enum_labels: property
            .descriptor
            .schema
            .enum_options
            .iter()
            .map(|option| {
                (
                    option.key.clone(),
                    localizer.parameter_text(&option.message_id, &option.display_name),
                )
            })
            .collect(),
        value: property.evaluate(author_time),
        min: numeric.map(|contract| contract.soft_range.min),
        max: numeric.map(|contract| contract.soft_range.max),
        hard_min: numeric.map(|contract| contract.hard_range.min),
        hard_max: numeric.map(|contract| contract.hard_range.max),
        step: numeric.and_then(|contract| contract.step),
        can_reset: !property.is_at_default(),
        is_animatable: property.descriptor.schema.is_animatable,
        numeric_curve: None,
    }
}

fn inspector_effect_property_model(
    path: &str,
    property: &mondrian_core::automation::AnimatedProperty,
    author_time: TimelineTime,
    clip: &Clip,
    localizer: &Localizer,
    time_base: mondrian_core::Rational,
) -> InspectorEffectPropertyModel {
    let mut model = inspector_property_model(path, property, author_time, localizer);
    model.numeric_curve = numeric_curve_model_for_property(property, clip, time_base, author_time)
        .map(|curve| InspectorPropertyCurveModel {
            curve,
            current_keyframe_id: property.keyframe_at(author_time).map(|key| key.id),
        });
    model
}

/// Project the dedicated CMT-13 3×4 Color Matrix from a Channel Mixer snapshot.
///
/// This is fail-closed: all twelve weights must resolve uniquely by
/// definition-stable parameter identity to finite Float cells with finite hard
/// ranges. A missing, ambiguous, or mistyped weight hides the table while the
/// existing scalar Inspector rows remain untouched.
fn project_channel_matrix(
    effect: &EffectNode,
    properties: &[InspectorEffectPropertyModel],
) -> Option<crate::app_ui::channel_matrix::InspectorChannelMatrixModel> {
    use crate::app_ui::channel_matrix::{InspectorChannelMatrixCell, InspectorChannelMatrixModel};

    if effect.effect_type != EffectType::ChannelMixer {
        return None;
    }
    let mut cells = Vec::with_capacity(12);
    let mut can_reset_identity = false;
    for key in crate::app::channel_mixer_matrix::CHANNEL_MIXER_MATRIX_KEYS {
        let parameter_id = effect.effect_type.parameter_id(key).ok()?;
        let stable_address = effect.properties.unique_address_for_parameter_id(&parameter_id)?;
        let mut matches = properties.iter().filter(|property| property.address == stable_address);
        let property = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        let PropertyValue::Float(value) = &property.value else {
            return None;
        };
        let hard_min = property.hard_min.filter(|value| value.is_finite())?;
        let hard_max = property.hard_max.filter(|value| value.is_finite())?;
        if hard_min > hard_max {
            return None;
        }
        can_reset_identity |= property.can_reset;
        cells.push(InspectorChannelMatrixCell {
            address: property.address.clone(),
            value: *value,
            hard_min,
            hard_max,
            step: property.step.filter(|step| step.is_finite() && *step > 0.0),
            decimals: property_panels::numeric_decimals(property.step, *value),
        });
    }
    let cells: [InspectorChannelMatrixCell; 12] = cells.try_into().ok()?;
    Some(InspectorChannelMatrixModel { cells, can_reset_identity })
}

fn inspector_grade_hierarchy_model(
    state: &AppState,
    sequence: &Sequence,
    clip: &Clip,
) -> InspectorGradeHierarchyModel {
    let definition_label =
        |id| sequence.grade_definition(id).map(|definition| definition.name.clone());
    let group = clip
        .grade_group
        .and_then(|id| sequence.grade_groups.iter().find(|group| group.id == id));
    let clip_definition = clip.grade.and_then(|id| sequence.grade_definition(id));
    let active = clip_definition.and_then(|definition| definition.active());
    let create_clip_grade = ProductAction::Grade(GradeProductAction::CreateDefinition(
        GradeCreateDefinitionPayload {
            name: "Clip Grade".to_owned(),
            assign_to: Some(mondrian_timeline::GradeScope::Clip(clip.id)),
        },
    ));
    let create_clip_grade_action = (clip_definition.is_none()
        && state.product_action_availability().allows(&create_clip_grade))
    .then(|| create_clip_grade.into_external_action());
    let add_node_actions = clip_definition.map_or_else(Vec::new, |definition| {
        effect_library_types()
            .iter()
            .filter(|effect_type| {
                matches!(
                    effect_type,
                    EffectType::BasicCorrection
                        | EffectType::WhiteBalance
                        | EffectType::Lut3D
                        | EffectType::ColorWheel
                        | EffectType::HdrGrading
                        | EffectType::AscCdl
                        | EffectType::Curves
                        | EffectType::GamutCompression
                        | EffectType::HighlightRecovery
                        | EffectType::ColorCompressor
                        | EffectType::GamutMapping
                        | EffectType::LumetriColor
                        | EffectType::HueSaturationLightness
                )
            })
            .filter_map(|effect_type| {
                let action =
                    ProductAction::Grade(GradeProductAction::AddEffect(GradeAddEffectPayload {
                        definition_id: definition.id,
                        effect_type: effect_type.clone(),
                    }));
                state.product_action_availability().allows(&action).then(|| {
                    InspectorGradeNodeActionModel {
                        label: effect_type.display_name().to_owned(),
                        action: action.into_external_action(),
                    }
                })
            })
            .collect()
    });
    InspectorGradeHierarchyModel {
        clip_definition_id: clip_definition.map(|definition| definition.id),
        clip_grade: clip_definition.map(|definition| definition.name.clone()),
        group: group.map(|group| group.name.clone()),
        group_pre_grade: group.and_then(|group| group.pre_clip_grade).and_then(&definition_label),
        group_post_grade: group.and_then(|group| group.post_clip_grade).and_then(&definition_label),
        timeline_grade: sequence.timeline_grade.and_then(&definition_label),
        active_version: active.map(|version| version.name.clone()),
        version_count: clip_definition.map_or(0, |definition| definition.versions.len()),
        node_count: active.map_or(0, |version| version.graph.nodes.len()),
        create_clip_grade_action,
        add_node_actions,
    }
}

fn inspector_blend_mode_model(
    selected: Option<BlendMode>,
    localizer: &Localizer,
) -> InspectorBlendModeModel {
    let options = mondrian_core::display_labels::blend_mode_options()
        .iter()
        .map(|option| InspectorBlendModeOption {
            mode: option.mode,
            label: localizer.text(&format!("blend-mode-{}", option.value.to_ascii_lowercase())),
            separator_before: matches!(
                option.value,
                "Normal" | "Darken" | "Lighten" | "Overlay" | "Difference" | "Hue"
            ),
        })
        .collect::<Vec<_>>();
    let selected_label = options
        .iter()
        .find(|option| option.mode == selected)
        .expect("every BlendMode must have an Inspector option")
        .label
        .clone();
    InspectorBlendModeModel {
        selected,
        row_label: localizer.text("inspector-blend-mode"),
        selected_label,
        options,
    }
}

impl InspectorPanelModel {
    pub fn from_app_state(state: &AppState, localizer: &Localizer) -> Self {
        let Some(sequence) = state.active_sequence() else {
            return Self::empty();
        };
        let Some(selection) = state.primary_selected_clip() else {
            return Self::empty();
        };
        let Some((resolved_selection, clip)) = clip_for_selection(sequence, &selection) else {
            return Self::empty();
        };

        let ocio_names = std::cell::OnceCell::new();
        let time = state.current_timeline_time().ok().flatten().unwrap_or(sequence.playhead);
        let clip_author_time = clip.clamped_visual_author_time(time).unwrap_or(clip.clip_time_in);
        let opacity = (f64::from(clip.transform.evaluate_opacity(clip_author_time)) * 100.0)
            .clamp(0.0, 100.0);
        let position = clip.transform.get_position(clip_author_time);
        let scale = clip.transform.get_scale(clip_author_time);
        let anchor = clip.transform.get_anchor_point(clip_author_time);
        let intrinsic_parameters = clip.intrinsic_parameter_bag();
        let visual_parameters = InspectorVisualParameterTargets {
            opacity: intrinsic_parameters.address_for_path(Transform2D::OPACITY_PATH),
            position: intrinsic_parameters.address_for_path(Transform2D::POSITION_PATH),
            scale: intrinsic_parameters.address_for_path(Transform2D::SCALE_PATH),
            anchor: intrinsic_parameters.address_for_path(Transform2D::ANCHOR_POINT_PATH),
            rotation: intrinsic_parameters.address_for_path(Transform2D::ROTATION_PATH),
        };
        let is_editable = !selected_clip_track_is_locked(state, resolved_selection);
        let clip_properties = clip
            .content
            .basic_title()
            .map(|title| {
                use mondrian_core::{
                    BasicTitle, BasicTitleContentKind, TitleMetadataField, TitleTimecode,
                    TitleTimecodeSource, TITLE_METADATA_LINE_PATHS,
                };

                let properties = title.property_bag();
                let content_kind = title.content_kind();
                let generated_paths = match content_kind {
                    BasicTitleContentKind::Text | BasicTitleContentKind::MetadataBurnIn => &[][..],
                    BasicTitleContentKind::Timecode => {
                        BasicTitle::TIMECODE_PROPERTY_PATHS.as_slice()
                    }
                    BasicTitleContentKind::Numbers => BasicTitle::NUMBERS_PROPERTY_PATHS.as_slice(),
                    BasicTitleContentKind::ClipInfo => {
                        BasicTitle::CLIP_INFO_PROPERTY_PATHS.as_slice()
                    }
                };
                let metadata_lines = title.metadata_lines().ok().flatten();
                let metadata_paths = metadata_lines
                    .into_iter()
                    .flatten()
                    .zip(TITLE_METADATA_LINE_PATHS)
                    .flat_map(|(line, paths)| {
                        let timecode = line.enabled && line.field.is_timecode();
                        [
                            Some(paths.enabled),
                            line.enabled.then_some(paths.field),
                            line.enabled.then_some(paths.position),
                            line.enabled.then_some(paths.scale),
                            (line.enabled && line.field != TitleMetadataField::SequenceTimecode)
                                .then_some(paths.track),
                            timecode.then_some(paths.format),
                            timecode.then_some(paths.time_origin),
                            timecode.then_some(paths.offset),
                            (timecode && line.custom_start_frame.is_some())
                                .then_some(paths.start_frame),
                        ]
                        .into_iter()
                        .flatten()
                    });
                let decimal_controls = title
                    .numbers_format()
                    .ok()
                    .flatten()
                    .is_some_and(mondrian_core::TitleNumbersFormat::uses_decimal_controls);
                let clock =
                    title.timecode().ok().flatten().map(|TitleTimecode { source, .. }| source);
                let is_custom = matches!(clock, Some(TitleTimecodeSource::Custom { .. }));
                let is_media = matches!(clock, Some(TitleTimecodeSource::Media { .. }));
                let shows_original = properties.evaluate(
                    BasicTitle::TIMECODE_COMPOSITE_ORIGINAL_PATH,
                    clip_author_time,
                ) == Some(PropertyValue::Bool(true));
                generated_paths
                    .iter()
                    .copied()
                    .chain(metadata_paths)
                    .chain(BasicTitle::PROPERTY_PATHS)
                    .filter(|path| match *path {
                        BasicTitle::TEXT_PATH => content_kind == BasicTitleContentKind::Text,
                        BasicTitle::HORIZONTAL_ALIGN_PATH => !title.is_timecode(),
                        BasicTitle::VERTICAL_ALIGN_PATH => {
                            matches!(
                                content_kind,
                                BasicTitleContentKind::Text | BasicTitleContentKind::Numbers
                            )
                        }
                        BasicTitle::TIMECODE_RATE_PATH
                        | BasicTitle::TIMECODE_DROP_PATH
                        | BasicTitle::TIMECODE_START_PATH => is_custom,
                        BasicTitle::TIMECODE_MEDIA_CLIP_PATH => is_media || !shows_original,
                        BasicTitle::NUMBERS_DECIMALS_PATH
                        | BasicTitle::NUMBERS_GROUP_PATH
                        | BasicTitle::NUMBERS_ZERO_PAD_PATH => decimal_controls,
                        _ => true,
                    })
                    .filter_map(|path| {
                        properties.property(path).map(|property| {
                            let mut model = inspector_property_model(
                                path,
                                property,
                                clip_author_time,
                                localizer,
                            );
                            if path == BasicTitle::CLIP_INFO_TRACK_PATH
                                || TITLE_METADATA_LINE_PATHS.iter().any(|line| path == line.track)
                            {
                                let sound = metadata_lines.is_some_and(|lines| {
                                    lines.into_iter().zip(TITLE_METADATA_LINE_PATHS).any(
                                        |(line, paths)| {
                                            paths.track == path
                                                && line.field == TitleMetadataField::SoundTimecode
                                        },
                                    )
                                });
                                let (prefix, tracks) = if sound {
                                    ("A", &sequence.audio_tracks)
                                } else {
                                    ("V", &sequence.video_tracks)
                                };
                                model.enum_labels.extend(tracks.iter().enumerate().map(
                                    |(index, track)| {
                                        (
                                            track.id.to_string(),
                                            format!("{prefix}{} · {}", index + 1, track.name),
                                        )
                                    },
                                ));
                            }
                            model
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut model = Self {
            selected_clip: Some(resolved_selection),
            empty_message: None,
            selected_effect_id: state.primary_selected_effect().and_then(|selection| {
                (selection.clip.clip_id == resolved_selection.clip_id)
                    .then_some(selection.effect_id)
            }),
            selected_mask_id: state.primary_selected_mask().and_then(|(mask_id, clip_id, _)| {
                (clip_id == resolved_selection.clip_id).then_some(mask_id)
            }),
            mask_editor: MaskEditorTarget::selected(state)
                .map(|target| (target, MaskEditorSettings::default())),
            is_editable,
            edit_disabled_reason: (!is_editable).then(|| localizer.text("inspector-track-locked")),
            enabled: !clip.is_disabled,
            blend_mode: resolved_selection
                .is_video_track
                .then(|| inspector_blend_mode_model(clip.blend_mode, localizer)),
            opacity,
            tint: clip
                .content
                .solid_color()
                .or_else(|| timeline_clip_color(clip, resolved_selection.is_video_track))
                .unwrap_or_else(|| current_theme().colors.media_video),
            shows_tint: clip.is_solid_color(),
            position_x: position.x,
            position_y: position.y,
            scale_x_percent: f64::from(scale.x) * 100.0,
            scale_y_percent: f64::from(scale.y) * 100.0,
            anchor_x: anchor.x,
            anchor_y: anchor.y,
            rotation_degrees: clip_rotation_degrees(clip, time),
            visual_parameters: Some(visual_parameters),
            in_frame: clip
                .position
                .to_frame_position(sequence.settings.frame_rate, FrameRounding::Nearest)
                .map(|position| position.frame as f32)
                .unwrap_or(0.0),
            out_frame: clip
                .end_position()
                .and_then(|time| {
                    time.to_frame_position(sequence.settings.frame_rate, FrameRounding::Nearest)
                        .map_err(Into::into)
                })
                .map(|position| position.frame as f32)
                .unwrap_or(0.0),
            max_frame: sequence
                .total_duration()
                .and_then(|time| {
                    time.to_frame_position(sequence.settings.frame_rate, FrameRounding::Ceil)
                        .map_err(Into::into)
                })
                .map(|position| position.frame.max(1) as f32)
                .unwrap_or(1.0),
            timeline_time_base: sequence.time_base(),
            source_timing: inspector_source_timing_model(
                state,
                sequence,
                resolved_selection,
                clip,
                time,
            ),
            tint_area_mode: ColorPickerAreaMode::Wheel,
            opacity_curve: opacity_curve_model_for_clip(
                clip,
                sequence.time_base(),
                clip_author_time,
            ),
            audio_components: inspector_audio_components(
                state,
                sequence,
                resolved_selection,
                clip,
                localizer,
            ),
            audio_processor_racks: {
                let mut racks = clip_processing_scope_racks(
                    sequence,
                    clip,
                    localizer,
                    crate::app_ui::audio_automation::AudioAutomationTimeContext::at_sequence_time(
                        sequence, time,
                    ),
                    |scope_id| {
                        state
                            .selection
                            .audio_scope_occurrences
                            .get(&(sequence.id, scope_id))
                            .copied()
                    },
                );
                if let Ok(descriptors) = state.installed_clap_processors() {
                    append_clap_insert_options(&mut racks, &descriptors);
                }
                if let Ok(descriptors) = state.installed_vst3_processors() {
                    append_vst3_insert_options(&mut racks, &descriptors);
                }
                super::audio_processor_rack::bind_audio_scalar_author_lease(&mut racks, state);
                super::audio_processor_rack::bind_processor_input_queries(
                    &mut racks, state, localizer, None,
                );
                racks
            },
            clip_properties,
            effects: clip
                .effects
                .iter()
                .map(|effect| {
                    let properties: Vec<InspectorEffectPropertyModel> = {
                        let collage_grid =
                            (effect.effect_type == EffectType::VideoCollage).then(|| {
                                ["columns", "rows"].map(|key| {
                                    match effect.evaluate_property(
                                        &effect.effect_type.property_path(key),
                                        clip_author_time,
                                    ) {
                                        Some(PropertyValue::Int(value)) => {
                                            u32::try_from(value).unwrap_or(0)
                                        }
                                        _ => 0,
                                    }
                                })
                            });
                        let vignette_controlled = effect.effect_type == EffectType::Vignette
                            && mondrian_effects::vignette::vignette_is_controlled(effect);
                        // STY-17 additive v2 on the legacy Chromatic Aberration
                        // builtin: the fresh bag hides the inert legacy `amount`
                        // row behind the six Prism Blur rows, the legacy bag
                        // keeps only `amount`, and a malformed bag carrying any
                        // v2 key stays v2 (never shown as editable legacy).
                        let prism_controlled = effect.effect_type == EffectType::ChromaticAberration
                            && mondrian_effects::prism_blur::chromatic_aberration_uses_prism_dialect(
                                effect,
                            );
                        // CMT-08 additive v2 on the legacy Gamut Compression
                        // builtin: the fresh bag hides the inert legacy `amount`
                        // row behind the three menu rows, the legacy bag keeps
                        // only `amount`, and a malformed bag carrying any v2
                        // key stays v2 (never shown as editable legacy).
                        let gamut_limiter_controlled = effect.effect_type
                            == EffectType::GamutCompression
                            && mondrian_effects::gamut_limiter::gamut_compression_uses_limiter_dialect(
                                effect,
                            );
                        // FLM-01 additive v2 on the legacy Grain builtin: the
                        // fresh 51-property bag hides the inert legacy
                        // `amount`/`size` rows behind the 31 Stage-A/B, 11
                        // Stage C and 7 Stage D controls; the legacy bag keeps
                        // only `amount`/`size`, preserved Stage-C (44) and
                        // Stage-A/B (33) bags show only their stored rows
                        // without synthesized later-stage rows, and a malformed
                        // bag carrying any v2 key stays v2 (never shown as
                        // editable legacy rows).
                        let film_grain_controlled = effect.effect_type == EffectType::Grain
                            && mondrian_effects::grain_uses_film_grain_dialect(effect);
                        // COL-14 additive v2 Stage A/B on the legacy Highlight
                        // Recovery builtin: the fresh 17-property bag hides the
                        // inert legacy threshold/rolloff/strength rows behind
                        // the 12 Stage-A + 2 Stage-B temporal workbook controls;
                        // a legacy bag keeps only those three rows, and a
                        // malformed bag carrying any v2 key stays v2 (never
                        // shown as editable legacy rows). A preserved Stage-A
                        // 15-property bag shows only the 12 rows it stores.
                        let shadow_highlight_controlled = effect.effect_type
                            == EffectType::HighlightRecovery
                            && mondrian_effects::shadow_highlight_uses_shadow_highlight_dialect(
                                effect,
                            );
                        // COL-09 additive v2 on builtin.color_wheel: the fresh
                        // 35-property bag hides the frozen legacy Primaries
                        // rows; a legacy bag (0–4 keys) keeps only those old
                        // rows, and a malformed bag carrying any v2 key stays
                        // v2 (never shown as editable legacy rows).
                        let color_wheel_three_way = effect.effect_type
                            == EffectType::ColorWheel
                            && mondrian_effects::color_wheel_uses_three_way_dialect(effect);
                        let mut properties = effect.properties.iter().collect::<Vec<_>>();
                        properties.sort_by(|(left_path, left), (right_path, right)| {
                            left.descriptor
                                .ui_metadata
                                .display_order
                                .unwrap_or(u32::MAX)
                                .cmp(
                                    &right.descriptor.ui_metadata.display_order.unwrap_or(u32::MAX),
                                )
                                .then_with(|| left_path.cmp(right_path))
                        });
                        properties
                            .into_iter()
                            .filter(|(_, property)| {
                                if effect.effect_type == EffectType::Vignette {
                                    let parameter = property.descriptor.parameter_id();
                                    let name =
                                        parameter.as_str().rsplit('.').next().unwrap_or_default();
                                    let belongs = match name {
                                        "intensity" | "feather" => !vignette_controlled,
                                        "amount"
                                        | "angle_of_view"
                                        | "center_x"
                                        | "center_y"
                                        | "pin_highlights" => vignette_controlled,
                                        _ => true,
                                    };
                                    if !belongs {
                                        return false;
                                    }
                                }
                                if effect.effect_type == EffectType::BasicCorrection
                                    && (mondrian_effects::basic_correction_uses_exposure_dialect(effect)
                                        || mondrian_effects::basic_correction_dialect(effect).is_err())
                                {
                                    let parameter = property.descriptor.parameter_id();
                                    let name =
                                        parameter.as_str().rsplit('.').next().unwrap_or_default();
                                    if matches!(name, "exposure" | "contrast" | "saturation") {
                                        return false;
                                    }
                                }
                                if effect.effect_type == EffectType::ChromaticAberration {
                                    let parameter = property.descriptor.parameter_id();
                                    let name =
                                        parameter.as_str().rsplit('.').next().unwrap_or_default();
                                    let belongs = match name {
                                        "amount" => !prism_controlled,
                                        "position"
                                        | "blur_strength"
                                        | "aberration_distance"
                                        | "aberration_strength"
                                        | "vignette_size"
                                        | "vignette_sharpness" => prism_controlled,
                                        _ => true,
                                    };
                                    if !belongs {
                                        return false;
                                    }
                                }
                                if effect.effect_type == EffectType::GamutCompression {
                                    let parameter = property.descriptor.parameter_id();
                                    let name =
                                        parameter.as_str().rsplit('.').next().unwrap_or_default();
                                    let belongs = match name {
                                        "amount" => !gamut_limiter_controlled,
                                        "current_gamut" | "current_gamma" | "limiting_gamut" => {
                                            gamut_limiter_controlled
                                        }
                                        _ => true,
                                    };
                                    if !belongs {
                                        return false;
                                    }
                                }
                                if effect.effect_type == EffectType::Grain {
                                    let parameter = property.descriptor.parameter_id();
                                    let name =
                                        parameter.as_str().rsplit('.').next().unwrap_or_default();
                            let belongs = match name {
                                "amount" | "size" => !film_grain_controlled,
                                _ => {
                                    !(mondrian_effects::FILM_GRAIN_V2_PARAMETER_IDS
                                        .contains(&name)
                                        || mondrian_effects::FILM_GRAIN_STAGE_C_PARAMETER_IDS
                                            .contains(&name)
                                        || mondrian_effects::FILM_GRAIN_STAGE_D_PARAMETER_IDS
                                            .contains(&name))
                                        || film_grain_controlled
                                }
                            };
                                    if !belongs {
                                        return false;
                                    }
                                }
                                if effect.effect_type == EffectType::HighlightRecovery {
                                    let parameter = property.descriptor.parameter_id();
                                    let name =
                                        parameter.as_str().rsplit('.').next().unwrap_or_default();
                                    let belongs = match name {
                                        "threshold" | "rolloff" | "strength" => {
                                            !shadow_highlight_controlled
                                        }
                                        _ => {
                                            !mondrian_effects::SHADOW_HIGHLIGHT_V2_PARAMETER_IDS
                                                .contains(&name)
                                                || shadow_highlight_controlled
                                        }
                                    };
                                    if !belongs {
                                        return false;
                                    }
                                }
                                if effect.effect_type == EffectType::ColorWheel {
                                    let parameter = property.descriptor.parameter_id();
                                    let name =
                                        parameter.as_str().rsplit('.').next().unwrap_or_default();
                                    let belongs = if color_wheel_three_way {
                                        !mondrian_effects::LEGACY_COLOR_WHEEL_PARAMETER_IDS
                                            .contains(&name)
                                    } else {
                                        mondrian_effects::LEGACY_COLOR_WHEEL_PARAMETER_IDS
                                            .contains(&name)
                                    };
                                    if !belongs {
                                        return false;
                                    }
                                }
                                let Some([columns, rows]) = collage_grid else {
                                    return true;
                                };
                                mondrian_effects::video_collage_source_position(
                                    property.descriptor.parameter_id(),
                                )
                                .is_none_or(|(column, row)| column < columns && row < rows)
                            })
                            .map(|(path, property)| {
                                let mut model = inspector_effect_property_model(
                                    path,
                                    property,
                                    clip_author_time,
                                    clip,
                                    localizer,
                                    sequence.time_base(),
                                );
                                if effect.effect_type == EffectType::OcioColorSpaceTransform {
                                    let names = ocio_names.get_or_init(|| {
                                        mondrian_core::OcioNamedColorSpaceTransform::available_color_spaces(
                                            state.project_color_environment().engine(),
                                        ).unwrap_or_default()
                                    });
                                    model.enum_labels.extend(names.iter().map(|name| (name.clone(), name.clone())));
                                }
                                model
                            })
                            .collect()
                    };
                    let channel_matrix = (effect.effect_type == EffectType::ChannelMixer)
                        .then(|| project_channel_matrix(effect, &properties))
                        .flatten();
                    InspectorEffectModel {
                        native_author_view: matches!(effect.effect_type, EffectType::External(_))
                            .then(|| {
                                state.native_visual_author_view(sequence.id, clip.id, effect.id).ok()
                            })
                            .flatten(),
                        native_gui_controller: None,
                        effect_id: effect.id,
                        stabilization_status: (effect.effect_type == EffectType::Stabilizer).then(
                            || {
                                state.clip_stabilization_status(
                                    clip.id,
                                    effect.id,
                                mondrian_effects::stabilization::StabilizationRecord::has_saved_analysis(effect),
                                )
                            },
                        ),
                        can_analyze_stabilization: clip.media_asset_id().is_some()
                            && state.can_analyze_clip_stabilization(),
                        label: localized_effect_name(&effect.effect_type, Some(localizer)),
                        enabled: effect.is_enabled,
                        legacy_vignette: effect.effect_type == EffectType::Vignette
                            && !mondrian_effects::vignette::vignette_is_controlled(effect),
                        properties,
                        channel_matrix,
                    }
                })
                .collect(),
            grade: inspector_grade_hierarchy_model(state, sequence, clip),
            masks: clip
                .masks
                .iter()
                .map(|mask| {
                    let evaluated = mask.evaluate_at(clip_author_time);
                    let shape_kind = match evaluated.shape {
                        MaskShape::Rectangle { .. } => InspectorMaskShapeKind::Rectangle,
                        MaskShape::Ellipse { .. } => InspectorMaskShapeKind::Ellipse,
                        MaskShape::Path { .. } => InspectorMaskShapeKind::Path,
                    };
                    InspectorMaskModel {
                        mask_id: mask.id,
                        label: mask.name.clone(),
                        enabled: mask.enabled,
                        participation: mask.participation,
                        locked: mask.locked,
                        shape_animation_enabled: mask.shape_animation_enabled,
                        shape_kind,
                        tracking_status: state.visual_tracking_status(clip.id, mask.id).cloned(),
                        has_tracking_recipe: mask.tracking.is_some(),
                        properties: mask
                            .properties
                            .iter()
                            .map(|(path, property)| {
                                inspector_property_model(
                                    path,
                                    property,
                                    clip_author_time,
                                    localizer,
                                )
                            })
                            .collect(),
                    }
                })
                .collect(),
        };
        let selected = state.selected_animation_keyframes_for_clip(clip.id);
        for curve in model.opacity_curve.iter_mut().chain(
            model
                .effects
                .iter_mut()
                .flat_map(|effect| effect.properties.iter_mut())
                .filter_map(|property| {
                    property.numeric_curve.as_mut().map(|model| &mut model.curve)
                }),
        ) {
            curve.selected_keyframe_ids = selected
                .iter()
                .filter(|selection| selection.property.property == curve.property)
                .map(|selection| selection.keyframe_id)
                .collect();
        }
        model
    }

    pub fn empty() -> Self {
        Self {
            selected_clip: None,
            empty_message: Some(AppMessage::new("inspector-empty-selection")),
            selected_effect_id: None,
            selected_mask_id: None,
            mask_editor: None,
            is_editable: false,
            edit_disabled_reason: None,
            enabled: false,
            blend_mode: None,
            opacity: 100.0,
            tint: Color::from_rgba8(128, 128, 128, 255),
            shows_tint: false,
            position_x: 0.0,
            position_y: 0.0,
            scale_x_percent: 100.0,
            scale_y_percent: 100.0,
            anchor_x: 0.0,
            anchor_y: 0.0,
            rotation_degrees: 0.0,
            visual_parameters: None,
            in_frame: 0.0,
            out_frame: 1.0,
            max_frame: 1.0,
            timeline_time_base: Rational::new(1, 25),
            source_timing: None,
            tint_area_mode: ColorPickerAreaMode::Wheel,
            opacity_curve: None,
            audio_components: Vec::new(),
            audio_processor_racks: Vec::new(),
            clip_properties: Vec::new(),
            effects: Vec::new(),
            grade: InspectorGradeHierarchyModel::default(),
            masks: Vec::new(),
        }
    }

    #[cfg(test)]
    pub fn demo() -> Self {
        Self {
            selected_clip: None,
            empty_message: None,
            selected_effect_id: None,
            selected_mask_id: None,
            mask_editor: None,
            is_editable: false,
            edit_disabled_reason: None,
            enabled: true,
            blend_mode: None,
            opacity: 72.0,
            tint: Color::from_rgba8(132, 180, 255, 220),
            shows_tint: true,
            position_x: 12.0,
            position_y: -8.0,
            scale_x_percent: 100.0,
            scale_y_percent: 100.0,
            anchor_x: 0.0,
            anchor_y: 0.0,
            rotation_degrees: 0.0,
            visual_parameters: None,
            in_frame: 0.0,
            out_frame: 96.0,
            max_frame: 240.0,
            timeline_time_base: Rational::new(1, 25),
            source_timing: None,
            tint_area_mode: ColorPickerAreaMode::Wheel,
            opacity_curve: None,
            audio_components: Vec::new(),
            audio_processor_racks: Vec::new(),
            clip_properties: Vec::new(),
            effects: Vec::new(),
            grade: InspectorGradeHierarchyModel::default(),
            masks: Vec::new(),
        }
    }
}

/// 导出 panel data independent from a concrete widget tree.
#[derive(Debug, Clone)]
pub struct ExportPanelModel {
    locale: AppUiLocale,
    pub queue_count: usize,
    pub presets: Vec<ExportPresetOptionModel>,
    pub selected_preset_idx: usize,
    /// Materialized editable delivery settings, independent from catalog order.
    pub preset: ExportPreset,
    /// Whether the materialized settings differ from their selected reset point.
    pub preset_customized: bool,
    pub sequences: Vec<ExportSequenceOptionModel>,
    pub selected_sequence_id: Option<SequenceId>,
    /// Sequence-owned Dynamic HDR author intent and admitted product commands.
    pub dynamic_hdr: ExportDynamicHdrModel,
    pub range: TimelineExportRange,
    pub output_path: String,
    /// Explicit immutable ANC selection; clones retain the owner cheaply.
    pub ancillary: Option<crate::app::exporting::ImportedAncillaryProgram>,
    /// Shared Export selection/profile preflight failure for the attachment.
    pub ancillary_error: Option<String>,
    /// Explicit provider/QC selection frozen independently from UI rendering.
    pub regulatory_pse: Option<crate::app::exporting::ImportedRegulatoryPseConfiguration>,
    pub delivery_error: Option<String>,
    pub status: Option<(crate::app::AppMessage, bool)>,
    pub jobs: Vec<ExportJobModel>,
    pub can_clear_terminal_history: bool,
}

/// Dynamic HDR delivery state shown by the Export workspace.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportDynamicHdrModel {
    /// Current persistent delivery intent.
    pub intent_label: String,
    /// Honest readiness statement; never a branded-certification claim.
    pub readiness: String,
    /// Number of analyzed final-Program definitions retained by the Sequence.
    pub program_count: usize,
    /// Alternative author intents admitted for the active Sequence.
    pub intent_actions: Vec<ExportDynamicHdrIntentActionModel>,
}

/// One admitted Dynamic HDR delivery-intent command.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportDynamicHdrIntentActionModel {
    /// Product-visible alternative intent label.
    pub label: String,
    /// External typed Product Action emitted by the dropdown.
    pub action: Action,
}

#[derive(Debug, Clone)]
pub struct ExportPresetOptionModel {
    pub id: BuiltinExportPreset,
    pub label: String,
    pub preset: ExportPreset,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportSequenceOptionModel {
    pub id: SequenceId,
    pub name: String,
    pub video_clips: usize,
    pub audio_clips: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExportJobModel {
    pub id: JobId,
    pub title: String,
    pub status: String,
    pub color_diagnostics: Option<String>,
    /// Frozen broadcaster-profile report summary, when QC was requested.
    pub broadcast_qc: Option<String>,
    pub progress_percent: u8,
    pub can_cancel: bool,
    pub is_completed: bool,
}

/// Node graph panel data independent from a concrete widget tree.
#[derive(Debug, Clone)]
pub struct NodeGraphPanelModel {
    pub title: String,
    pub subtitle: String,
    pub selected_clip: Option<SelectedClipRef>,
    pub nodes: Vec<NodeGraphNode>,
    pub edges: Vec<NodeGraphEdge>,
    pub node_targets: Vec<NodeGraphNodeTarget>,
    pub selected_node_id: Option<String>,
}

/// Application target attached to one domain-light graph node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeGraphNodeTarget {
    pub node_id: String,
    pub target: NodeGraphTarget,
}

/// Semantic target for a node graph item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeGraphTarget {
    Clip,
    Effect(EffectId),
    Output,
}

impl NodeGraphPanelModel {
    pub fn from_app_state(state: &AppState) -> Self {
        let localizer =
            Localizer::new(AppUiLocale::ZhCn).expect("bundled Chinese catalog must be valid");
        Self::from_app_state_with_localizer(state, &localizer)
    }

    fn from_app_state_with_localizer(state: &AppState, localizer: &Localizer) -> Self {
        let Some(sequence) = state.active_sequence() else {
            return Self::empty_with_localizer(localizer);
        };
        let Some(selection) = state.primary_selected_clip() else {
            return Self::empty_with_localizer(localizer);
        };
        let Some((selected_clip, clip)) = clip_for_selection(sequence, &selection) else {
            return Self::empty_with_localizer(localizer);
        };

        let clip_label = clip.label.clone().unwrap_or_else(|| default_clip_label(clip));
        let selected_effect_id = state.primary_selected_effect().and_then(|selection| {
            (selection.clip.clip_id == selected_clip.clip_id).then_some(selection.effect_id)
        });
        let mut nodes = vec![
            NodeGraphNode::new("source", localizer.text("node-graph-source"))
                .with_subtitle(localizer.text(clip_source_message_id(clip)))
                .with_accent(current_theme().colors.node_source)
                .disabled(clip.is_disabled),
        ];
        let mut node_targets = vec![NodeGraphNodeTarget {
            node_id: "source".to_owned(),
            target: NodeGraphTarget::Clip,
        }];
        let mut edges = Vec::new();
        let mut previous_id = "source".to_owned();

        for (index, effect) in clip.effects.iter().enumerate() {
            let id = format!("effect:{}", effect.id);
            nodes.push(
                NodeGraphNode::new(
                    id.clone(),
                    localized_effect_name(&effect.effect_type, Some(localizer)),
                )
                .with_subtitle(format!(
                    "{} {}",
                    effect_badge(&effect.effect_type),
                    index + 1
                ))
                .with_accent(effect_node_accent(&effect.effect_type))
                .disabled(!effect.is_enabled),
            );
            node_targets.push(NodeGraphNodeTarget {
                node_id: id.clone(),
                target: NodeGraphTarget::Effect(effect.id),
            });
            edges.push(NodeGraphEdge::new(previous_id, id.clone()));
            previous_id = id;
        }

        nodes.push(
            NodeGraphNode::new("output", localizer.text("node-graph-output"))
                .with_subtitle(localizer.text("node-graph-composite"))
                .with_accent(current_theme().colors.node_output),
        );
        node_targets.push(NodeGraphNodeTarget {
            node_id: "output".to_owned(),
            target: NodeGraphTarget::Output,
        });
        edges.push(NodeGraphEdge::new(previous_id, "output"));

        Self {
            title: localizer.text("node-graph-title"),
            subtitle: localizer.format(
                "node-graph-clip-effects",
                Some(&{
                    let mut args = fluent_bundle::FluentArgs::new();
                    args.set("clip", clip_label.as_str());
                    args.set("count", clip.effects.len() as i64);
                    args
                }),
            ),
            selected_clip: Some(selected_clip),
            nodes,
            edges,
            node_targets,
            selected_node_id: selected_effect_id
                .map(|effect_id| format!("effect:{effect_id}"))
                .or_else(|| Some("source".to_owned())),
        }
    }

    pub fn empty() -> Self {
        let localizer =
            Localizer::new(AppUiLocale::ZhCn).expect("bundled Chinese catalog must be valid");
        Self::empty_with_localizer(&localizer)
    }

    fn empty_with_localizer(localizer: &Localizer) -> Self {
        Self {
            title: localizer.text("node-graph-title"),
            subtitle: localizer.text("node-graph-select-clip"),
            selected_clip: None,
            nodes: Vec::new(),
            edges: Vec::new(),
            node_targets: Vec::new(),
            selected_node_id: None,
        }
    }
}

impl ExportPanelModel {
    pub fn from_app_state(state: &AppState) -> Self {
        let localizer =
            Localizer::new(AppUiLocale::ZhCn).expect("bundled Chinese catalog must be valid");
        Self::from_app_state_with_localizer(state, &localizer)
    }

    fn from_app_state_with_localizer(state: &AppState, localizer: &Localizer) -> Self {
        let presets = builtin_export_presets()
            .into_iter()
            .map(|option| ExportPresetOptionModel {
                id: option.id,
                label: option.label,
                preset: option.preset,
            })
            .collect::<Vec<_>>();
        let selected_preset_idx = presets
            .iter()
            .position(|option| option.id == state.export_draft.selected_builtin_preset)
            .unwrap_or_default();
        let preset = state.export_draft.preset.clone();
        let preset_customized =
            presets.get(selected_preset_idx).is_none_or(|option| option.preset != preset);
        let sequence_snapshots = state.export_sequences_snapshot();
        let sequences = sequence_snapshots
            .iter()
            .map(|sequence| ExportSequenceOptionModel {
                id: sequence.id,
                name: sequence.name.clone(),
                video_clips: sequence.video_tracks.iter().map(|track| track.clips.len()).sum(),
                audio_clips: sequence.audio_tracks.iter().map(|track| track.clips.len()).sum(),
            })
            .collect::<Vec<_>>();
        let selected_sequence_id = state
            .export_draft
            .selected_sequence_id
            .filter(|id| sequences.iter().any(|sequence| sequence.id == *id))
            .or(state.active_sequence_id())
            .or(state.default_sequence_id())
            .filter(|id| sequences.iter().any(|sequence| sequence.id == *id))
            .or_else(|| sequences.first().map(|sequence| sequence.id));
        let selected_sequence_snapshot = selected_sequence_id
            .and_then(|id| sequence_snapshots.iter().find(|sequence| sequence.id == id));
        let dynamic_hdr = selected_sequence_snapshot.map_or_else(
            || ExportDynamicHdrModel {
                intent_label: localizer.text("export-no-sequence"),
                readiness: localizer.text("export-hdr-select-sequence"),
                program_count: 0,
                intent_actions: Vec::new(),
            },
            |sequence| export_dynamic_hdr_model(state, sequence, localizer),
        );
        let delivery_error = selected_sequence_id
            .and_then(|id| sequence_snapshots.iter().find(|sequence| sequence.id == id))
            .and_then(|sequence| {
                resolve_export_delivery(
                    &preset,
                    &sequence.settings,
                    state.project_color_environment(),
                )
                .err()
                .map(|error| error.to_string())
            });
        let ancillary = state.export_draft.ancillary.clone();
        let ancillary_error = ancillary.as_ref().and_then(|item| {
            selected_sequence_snapshot.map_or_else(
                || Some(localizer.text("export-anc-select-sequence")),
                |sequence| {
                    mondrian_export::queue::check_ancillary_export_selection(
                        &item.program,
                        &preset,
                        sequence,
                        state.export_draft.range,
                        state.project_color_environment(),
                    )
                    .err()
                },
            )
        });

        let jobs = state.export_jobs_snapshot();
        let queue_count = jobs.len();
        let can_clear_terminal_history = jobs.iter().any(|job| job.status.is_terminal());
        let jobs = jobs
            .into_iter()
            .rev()
            .take(6)
            .map(|job| ExportJobModel {
                id: job.id,
                title: export_job_title(job.output_path.as_path()),
                status: export_job_status_label(&job.status, job.progress, localizer),
                color_diagnostics: export_job_color_diagnostics_label(
                    job.diagnostics.color,
                    localizer,
                ),
                broadcast_qc: export_job_broadcast_qc_label(
                    job.diagnostics.broadcast_qc.as_ref(),
                    localizer,
                ),
                progress_percent: (job.progress.fraction.clamp(0.0, 1.0) * 100.0).round() as u8,
                can_cancel: job.status.can_cancel(),
                is_completed: job.status.is_terminal(),
            })
            .collect();

        Self {
            locale: localizer.locale(),
            queue_count,
            presets,
            selected_preset_idx,
            preset,
            preset_customized,
            sequences,
            selected_sequence_id,
            dynamic_hdr,
            range: state.export_draft.range,
            output_path: state.export_draft.output_path.clone(),
            ancillary,
            ancillary_error,
            regulatory_pse: state.export_draft.regulatory_pse.clone(),
            delivery_error,
            status: state.status_hint().cloned(),
            jobs,
            can_clear_terminal_history,
        }
    }

    fn selected_preset(&self) -> Option<&ExportPreset> {
        (!self.presets.is_empty()).then_some(&self.preset)
    }

    fn can_enqueue(&self) -> bool {
        self.selected_preset().is_some()
            && self.selected_sequence_id.is_some()
            && !self.output_path.trim().is_empty()
            && self.delivery_error.is_none()
            && self.ancillary_error.is_none()
    }

    fn can_choose_output(&self) -> bool {
        self.selected_preset().is_some() && self.selected_sequence_id.is_some()
    }

    fn can_select_range(&self) -> bool {
        self.selected_sequence_id.is_some()
    }

    fn readiness_status(&self) -> String {
        let localizer = Localizer::new(self.locale).expect("bundled UI catalogs must be valid");
        if self.selected_sequence_id.is_none() {
            localizer.text("export-status-select-sequence")
        } else if self.selected_preset().is_none() {
            localizer.text("export-status-no-presets")
        } else if let Some(error) = &self.delivery_error {
            localizer.format_text("export-status-incompatible", "error", error)
        } else if let Some(error) = &self.ancillary_error {
            localizer.format_text("export-status-anc-failed", "error", error)
        } else if let Some((message, true)) = &self.status {
            localizer.format_text("export-status-error", "error", &localizer.message(message))
        } else if self.output_path.trim().is_empty() {
            localizer.text("export-status-select-output")
        } else if let Some((message, false)) = &self.status {
            localizer.message(message)
        } else {
            localizer.text("export-status-ready")
        }
    }

    /// Materialize this snapshot for non-interactive callers. The product button
    /// uses EnqueueDraft so large ANC payloads are frozen only at dispatch.
    pub fn enqueue_request(&self) -> Option<TimelineExportRequest> {
        let preset = self.selected_preset()?.clone();
        let sequence_id = self.selected_sequence_id?;
        if self.delivery_error.is_some() || self.ancillary_error.is_some() {
            return None;
        }
        let output_path = self.output_path.trim();
        if output_path.is_empty() {
            return None;
        }
        Some(TimelineExportRequest {
            preset,
            sequence_id: Some(sequence_id),
            range: self.range,
            output_path: output_path.into(),
            output_policy: mondrian_export::preset::ExportOutputPolicy::CreateNew,
            broadcast_qc: self.regulatory_pse.as_ref().map(|selected| selected.qc_profile.clone()),
            regulatory_pse: self.regulatory_pse.as_ref().map(|selected| selected.provider.clone()),
            frozen_ancillary: self.ancillary.as_ref().map(|item| item.program.as_ref().clone()),
        })
    }

    fn selected_sequence(&self) -> Option<&ExportSequenceOptionModel> {
        self.selected_sequence_id
            .and_then(|id| self.sequences.iter().find(|sequence| sequence.id == id))
            .or_else(|| self.sequences.first())
    }
}

fn export_dynamic_hdr_model(
    state: &AppState,
    sequence: &Sequence,
    localizer: &Localizer,
) -> ExportDynamicHdrModel {
    let intent_label = match sequence.dynamic_hdr.delivery_intent() {
        DynamicHdrDeliveryIntent::Omit => localizer.text("export-hdr-omit"),
        DynamicHdrDeliveryIntent::PreserveSourceExact { family } => {
            localizer.format_text("export-hdr-preserve", "family", family.diagnostic_label())
        }
        DynamicHdrDeliveryIntent::Remake { program_id } => sequence
            .dynamic_hdr
            .program(*program_id)
            .map(|program| localizer.format_text("export-hdr-remake", "program", &program.name))
            .unwrap_or_else(|| localizer.text("export-hdr-missing-program")),
    };
    let active = state.active_sequence_id() == Some(sequence.id);
    let readiness = match sequence.dynamic_hdr.delivery_intent() {
        DynamicHdrDeliveryIntent::Omit => localizer.text("export-hdr-omit-readiness"),
        DynamicHdrDeliveryIntent::PreserveSourceExact { family } => localizer.format_text(
            "export-hdr-preserve-readiness",
            "family",
            family.diagnostic_label(),
        ),
        DynamicHdrDeliveryIntent::Remake { program_id } => sequence
            .dynamic_hdr
            .program(*program_id)
            .map(|program| {
                let mut args = fluent_bundle::FluentArgs::new();
                args.set("standard", program.standard.diagnostic_label());
                args.set("shots", program.shots.len() as i64);
                localizer.format("export-hdr-remake-readiness", Some(&args))
            })
            .unwrap_or_else(|| localizer.text("export-hdr-missing-readiness")),
    };
    let mut alternatives = vec![
        (
            localizer.text("export-hdr-omit"),
            DynamicHdrDeliveryIntent::Omit,
        ),
        (
            localizer.text("export-hdr-preserve-st2094"),
            DynamicHdrDeliveryIntent::PreserveSourceExact {
                family: DynamicHdrMetadataFamily::St2094_40Application4,
            },
        ),
        (
            localizer.text("export-hdr-preserve-dolby"),
            DynamicHdrDeliveryIntent::PreserveSourceExact {
                family: DynamicHdrMetadataFamily::DolbyVision,
            },
        ),
    ];
    alternatives.extend(sequence.dynamic_hdr.programs().iter().map(|program| {
        (
            localizer.format_text("export-hdr-remake", "program", &program.name),
            DynamicHdrDeliveryIntent::Remake { program_id: program.id },
        )
    }));
    let intent_actions = if active {
        alternatives
            .into_iter()
            .filter_map(|(label, intent)| {
                let action =
                    ProductAction::DynamicHdr(DynamicHdrAuthorEdit::SetDeliveryIntent { intent });
                state.product_action_availability().allows(&action).then(|| {
                    ExportDynamicHdrIntentActionModel {
                        label,
                        action: action.into_external_action(),
                    }
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    let readiness = if active {
        readiness
    } else {
        localizer.format_text("export-hdr-open-sequence", "readiness", &readiness)
    };
    ExportDynamicHdrModel {
        intent_label,
        readiness,
        program_count: sequence.dynamic_hdr.programs().len(),
        intent_actions,
    }
}

/// Build the default app UI dock tree from explicit panel models.
pub fn build_dock_tree(models: AppUiPanelModels) -> DockSplitter {
    build_dock_tree_for_preset(models, WorkspacePreset::Editing)
}

/// Build an app UI dock tree for one built-in workspace preset.
pub fn build_dock_tree_for_preset(
    models: AppUiPanelModels,
    preset: WorkspacePreset,
) -> DockSplitter {
    match preset {
        WorkspacePreset::Editing | WorkspacePreset::Custom => editing_workspace(models),
        WorkspacePreset::Color => color_workspace(models),
        WorkspacePreset::Audio => audio_workspace(models),
        WorkspacePreset::Compositing => compositing_workspace(models),
        WorkspacePreset::Export => export_workspace(models),
    }
}

/// Build an app UI dock tree from a persisted custom workspace layout.
pub fn build_dock_tree_from_layout(
    models: AppUiPanelModels,
    layout: &AppUiWorkspaceLayout,
) -> Option<DockSplitter> {
    match layout {
        AppUiWorkspaceLayout::Split { direction, ratio, first, second } => Some(DockSplitter::new(
            *direction,
            *ratio,
            dock_widget_from_layout(models.clone(), first),
            dock_widget_from_layout(models, second),
        )),
        AppUiWorkspaceLayout::Panel { .. } => None,
    }
}

fn dock_widget_from_layout(
    models: AppUiPanelModels,
    layout: &AppUiWorkspaceLayout,
) -> Box<dyn Widget> {
    match layout {
        AppUiWorkspaceLayout::Split { direction, ratio, first, second } => {
            Box::new(DockSplitter::new(
                *direction,
                *ratio,
                dock_widget_from_layout(models.clone(), first),
                dock_widget_from_layout(models, second),
            ))
        }
        AppUiWorkspaceLayout::Panel { kind, active_index, hidden_tabs, tabs } => {
            let tab_kinds = if tabs.is_empty() {
                visible_tabs_for_slot(*kind, hidden_tabs)
            } else {
                tabs.clone()
            };
            let mut panel = slot_with_tabs(tab_kinds, models);
            if let Some(panel) =
                panel.as_mut().as_any_mut().and_then(|any| any.downcast_mut::<DockPanel>())
            {
                panel.set_active_index(*active_index);
            }
            panel
        }
    }
}

fn editing_workspace(models: AppUiPanelModels) -> DockSplitter {
    let viewer_and_inspector = DockSplitter::new(
        SplitDirection::Horizontal,
        0.70,
        slot(PanelKind::Viewer, models.clone()),
        slot(PanelKind::Inspector, models.clone()),
    );
    let upper = DockSplitter::new(
        SplitDirection::Horizontal,
        0.22,
        slot(PanelKind::Assets, models.clone()),
        Box::new(viewer_and_inspector),
    );
    DockSplitter::new(
        SplitDirection::Vertical,
        0.66,
        Box::new(upper),
        slot(PanelKind::Timeline, models),
    )
}

fn color_workspace(models: AppUiPanelModels) -> DockSplitter {
    let right = DockSplitter::new(
        SplitDirection::Vertical,
        0.56,
        slot(PanelKind::Inspector, models.clone()),
        slot(PanelKind::Scopes, models.clone()),
    );
    let center = DockSplitter::new(
        SplitDirection::Vertical,
        0.66,
        slot(PanelKind::Viewer, models.clone()),
        slot(PanelKind::Timeline, models.clone()),
    );
    DockSplitter::new(
        SplitDirection::Horizontal,
        0.72,
        Box::new(center),
        Box::new(right),
    )
}

fn audio_workspace(models: AppUiPanelModels) -> DockSplitter {
    let upper = DockSplitter::new(
        SplitDirection::Horizontal,
        0.34,
        slot(PanelKind::Assets, models.clone()),
        slot(PanelKind::Viewer, models.clone()),
    );
    let lower = DockSplitter::new(
        SplitDirection::Horizontal,
        0.74,
        slot(PanelKind::Timeline, models.clone()),
        slot(PanelKind::Mixer, models.clone()),
    );
    DockSplitter::new(
        SplitDirection::Vertical,
        0.38,
        Box::new(upper),
        Box::new(lower),
    )
}

fn compositing_workspace(models: AppUiPanelModels) -> DockSplitter {
    let right = DockSplitter::new(
        SplitDirection::Vertical,
        0.58,
        slot(PanelKind::Viewer, models.clone()),
        slot(PanelKind::Inspector, models.clone()),
    );
    let left = DockSplitter::new(
        SplitDirection::Vertical,
        0.68,
        slot(PanelKind::NodeGraph, models.clone()),
        slot(PanelKind::Effects, models.clone()),
    );
    DockSplitter::new(
        SplitDirection::Horizontal,
        0.42,
        Box::new(left),
        Box::new(right),
    )
}

fn export_workspace(models: AppUiPanelModels) -> DockSplitter {
    DockSplitter::new(
        SplitDirection::Horizontal,
        0.42,
        slot(PanelKind::Export, models.clone()),
        slot(PanelKind::Viewer, models),
    )
}

/// Build a dock tree using built-in demo panel fixtures.
#[cfg(test)]
pub fn build_demo_dock_tree() -> DockSplitter {
    build_dock_tree(AppUiPanelModels::demo())
}

fn slot(kind: PanelKind, models: AppUiPanelModels) -> Box<dyn Widget> {
    slot_with_hidden_tabs(kind, models, &[])
}

fn slot_with_hidden_tabs(
    kind: PanelKind,
    models: AppUiPanelModels,
    hidden_tabs: &[PanelKind],
) -> Box<dyn Widget> {
    slot_with_tabs(visible_tabs_for_slot(kind, hidden_tabs), models)
}

fn slot_with_tabs(mut tab_kinds: Vec<PanelKind>, models: AppUiPanelModels) -> Box<dyn Widget> {
    if tab_kinds.is_empty() {
        tab_kinds.push(PanelKind::Viewer);
    }
    let owner = tab_kinds[0];
    let tabs = tab_kinds
        .iter()
        .enumerate()
        .map(|(index, kind)| TabInfo {
            label: models.panel_title(*kind).to_owned(),
            active: index == 0,
            panel_kind: Some(*kind),
        })
        .collect();
    Box::new(
        DockPanel::new(owner, tabs, move |kind, _active| {
            panel_content_for_slot(kind, &models)
        })
        .on_panel_drop(|panel, target, area, tab_index| {
            app_shell_relocate_panel_action(AppShellRelocatePanelPayload {
                panel,
                target,
                area: dock_drop_area_payload(area),
                tab_index,
            })
        }),
    )
}

fn dock_drop_area_payload(area: DockPanelDropArea) -> DockDropAreaPayload {
    match area {
        DockPanelDropArea::Center => DockDropAreaPayload::Center,
        DockPanelDropArea::Left => DockDropAreaPayload::Left,
        DockPanelDropArea::Right => DockDropAreaPayload::Right,
        DockPanelDropArea::Top => DockDropAreaPayload::Top,
        DockPanelDropArea::Bottom => DockDropAreaPayload::Bottom,
    }
}

fn visible_tabs_for_slot(kind: PanelKind, hidden_tabs: &[PanelKind]) -> Vec<PanelKind> {
    default_tabs_for_slot(kind)
        .iter()
        .copied()
        .filter(|tab| *tab == kind || !hidden_tabs.contains(tab))
        .collect()
}

fn default_tabs_for_slot(kind: PanelKind) -> &'static [PanelKind] {
    match kind {
        PanelKind::Assets => &[PanelKind::Assets, PanelKind::Effects],
        PanelKind::Viewer => &[PanelKind::Viewer],
        PanelKind::Scopes => &[PanelKind::Scopes],
        PanelKind::Timeline => &[PanelKind::Timeline],
        PanelKind::Inspector => &[PanelKind::Inspector],
        PanelKind::Mixer => &[PanelKind::Mixer, PanelKind::Inspector],
        PanelKind::Effects => &[PanelKind::Effects],
        PanelKind::NodeGraph => &[PanelKind::NodeGraph],
        PanelKind::Export => &[PanelKind::Export],
    }
}

fn panel_content_for_slot(kind: PanelKind, models: &AppUiPanelModels) -> Box<dyn Widget> {
    match kind {
        PanelKind::Assets => Box::new(ScrollView::new(Some(Box::new(asset_grid(&models.assets))))),
        PanelKind::Effects => Box::new(panel_list(&models.effects)),
        PanelKind::Viewer => Box::new(viewer_panel(&models.viewer)),
        PanelKind::Scopes => Box::new(scopes_panel(&models.scopes)),
        PanelKind::Timeline => {
            let localizer =
                Localizer::new(models.locale).expect("bundled UI catalogs must be valid");
            Box::new(timeline_panel(&models.timeline, &localizer))
        }
        PanelKind::Export => {
            let localizer =
                Localizer::new(models.locale).expect("bundled UI catalogs must be valid");
            Box::new(ScrollView::new(Some(Box::new(export_panel(
                &models.export,
                &localizer,
            )))))
        }
        PanelKind::Inspector => {
            let localizer =
                Localizer::new(models.locale).expect("bundled UI catalogs must be valid");
            Box::new(ScrollView::new(Some(Box::new(inspector_panel(
                &models.inspector,
                &localizer,
            )))))
        }
        PanelKind::Mixer => {
            let localizer =
                Localizer::new(models.locale).expect("bundled UI catalogs must be valid");
            Box::new(ScrollView::new(Some(Box::new(audio_mixer_panel(
                &models.mixer,
                &localizer,
            )))))
        }
        PanelKind::NodeGraph => Box::new(node_graph_panel(&models.node_graph)),
    }
}

fn scopes_panel(model: &ScopesPanelModel) -> VideoScopesSurface {
    let surface = VideoScopesSurface::new()
        .with_settings(model.settings, model.signal_color_space)
        .on_settings_changed(app_shell_scopes_settings_changed_action);
    match model.textures.clone() {
        Some(textures) => surface.with_textures(textures),
        None => surface,
    }
}

pub(super) fn configure_viewer_power_window(
    surface: &mut ViewerSurface,
    window: Option<&ViewerPowerWindowModel>,
) {
    surface.replace_power_window_projection(window.map(|window| {
        let target = window.target;
        let author_time = window.author_time;
        let original = mask_shape_from_viewer(window.overlay.shape.clone());
        let action: Box<mondrian_ui_widgets::ViewerPowerWindowAction> = Box::new(move |shape| {
            MaskEditorAction::action(
                target,
                MaskEditorEdit::WriteShape {
                    author_time,
                    original: original.clone(),
                    shape: mask_shape_from_viewer(shape),
                },
            )
        });
        (window.overlay.clone(), action)
    }));
    if let Some(window) = window {
        surface.set_mask_editor_presentation(
            window.presentation.selection.viewer_mode(),
            window.presentation.viewer_style(),
        );
    }
}

pub(super) fn configure_viewer_paint(
    surface: &mut ViewerSurface,
    model: Option<&ViewerPaintModel>,
) {
    surface.replace_paint_projection(model.map(|model| {
        let capture = model.capture;
        let extent = model.overlay.frame_extent;
        let repair_geometry = model.repair_geometry;
        let action: Box<mondrian_ui_widgets::ViewerPaintStrokeAction> =
            Box::new(move |mut path| {
                if let Some(geometry) = repair_geometry {
                    for point in &mut path {
                        *point = geometry.source_point(*point);
                    }
                    capture.action(path, geometry.source_extent)
                } else {
                    capture.action(path, extent)
                }
            });
        (model.overlay, action)
    }));
    if let Some(model) = model {
        surface.set_repair_guides(model.guides.clone());
        if let (Some(brush), Some(geometry)) =
            (model.capture.liquify_brush(), model.repair_geometry)
        {
            let capture = model.capture;
            let [a, b, tx, c, d, ty] = geometry.display_from_source;
            let [w, h] = geometry.source_extent.map(|v| brush.diameter / v);
            let size = [a.abs() * w + b.abs() * h, c.abs() * w + d.abs() * h];
            let picker: Option<Box<mondrian_ui_widgets::ViewerPaintStrokeAction>> =
                if brush.tool == mondrian_effects::liquify::LiquifyTool::Clone {
                    Some(Box::new(move |path| {
                        capture.stroke_action(
                            path.into_iter().map(|point| geometry.source_point(point)).collect(),
                            geometry.source_extent,
                            true,
                        )
                    }))
                } else {
                    None
                };
            let mut grid = Vec::new();
            let mut ink = Color::WHITE;
            if let Some(guides) = &model.liquify_guides {
                let [r, g, b_ink] = guides.rgb;
                ink = Color::from_rgba8(r, g, b_ink, 200);
                if let Ok(mut lines) =
                    guides.frame.viewer_grid(geometry.source_extent, guides.divisions)
                {
                    for point in lines.iter_mut().flatten() {
                        let [x, y] = *point;
                        *point = [a * x + b * y + tx, c * x + d * y + ty];
                    }
                    grid = lines;
                }
            }
            surface.set_distortion_brush(grid, ink, size, picker);
        }
    }
}

fn viewer_panel(model: &ViewerPanelModel) -> ViewerSurface {
    let mut surface = ViewerSurface::new(model.title.clone(), model.width, model.height)
        .with_status(model.status.clone())
        .with_status_tone(model.status_tone)
        .with_resolution_label(model.resolution_label.clone())
        .with_position_label(model.position_label.clone())
        .with_duration_label(model.duration_label.clone())
        .with_zoom_label(model.zoom_label.clone())
        .with_fit_label(model.fit_label.clone())
        .with_zoom_scale(model.zoom_scale)
        .with_sample_aspect_ratio(model.sample_aspect_ratio)
        .with_preview_quality_label(model.preview_quality_label.clone())
        .with_canvas_background(model.canvas_background)
        .playing(model.playing)
        .enabled(model.enabled)
        .on_control(viewer_control_action)
        .on_zoom(|scale| viewer_set_zoom_scale_action(ViewerSetZoomScalePayload { scale }))
        .on_preview_quality(|scale| {
            viewer_set_preview_resolution_scale_action(ViewerSetPreviewResolutionScalePayload {
                scale,
            })
        });
    surface.set_status_detail(model.status_detail.clone());
    let surface = with_viewer_transport_icons(surface);
    let surface = if let Some(message) = model.empty_message.clone() {
        surface.with_empty_message(message)
    } else {
        surface
    };
    let surface = match model.frame_content.clone() {
        Some(frame_content) => surface.with_frame_content(frame_content),
        None => surface,
    };
    let surface = match model.comparison_reference.clone() {
        Some(reference) => surface.with_comparison_reference(reference),
        None => surface,
    };
    let mut surface = surface;
    configure_viewer_power_window(&mut surface, model.power_window.as_ref());
    configure_viewer_paint(&mut surface, model.paint.as_ref());
    if let Some(transform) = model.clip_transform.clone() {
        surface
            .with_clip_transform(transform.overlay)
            .on_clip_transform_edit(move |edit| {
                let writes = match edit {
                    ViewerClipTransformEdit::Position(value) => {
                        vec![ParameterValueWrite::Value {
                            parameter: transform.position.clone(),
                            value: PropertyValue::Vec2(glam::Vec2::from_array(value)),
                        }]
                    }
                    ViewerClipTransformEdit::Scale(value) => vec![ParameterValueWrite::Value {
                        parameter: transform.scale.clone(),
                        value: PropertyValue::Vec2(glam::Vec2::from_array(value)),
                    }],
                    ViewerClipTransformEdit::Rotation(value) => {
                        vec![ParameterValueWrite::Value {
                            parameter: transform.rotation.clone(),
                            value: PropertyValue::Float(value),
                        }]
                    }
                    ViewerClipTransformEdit::Anchor { anchor, position } => vec![
                        ParameterValueWrite::Value {
                            parameter: transform.anchor.clone(),
                            value: PropertyValue::Vec2(glam::Vec2::from_array(anchor)),
                        },
                        ParameterValueWrite::Value {
                            parameter: transform.position.clone(),
                            value: PropertyValue::Vec2(glam::Vec2::from_array(position)),
                        },
                    ],
                };
                clip_write_parameter_values_action(ClipWriteParameterValuesPayload {
                    clip_id: transform.clip_id,
                    writes,
                })
            })
    } else {
        surface
    }
}

fn with_viewer_transport_icons(mut surface: ViewerSurface) -> ViewerSurface {
    if let (Ok(play), Ok(pause)) = (
        AppIcon::PlayFilled.vector_icon(),
        AppIcon::PauseFilled.vector_icon(),
    ) {
        surface = surface.with_play_pause_icons(play, pause);
    }
    for (control, icon) in [
        (ViewerControl::JumpStart, AppIcon::HomeFrameFilled),
        (ViewerControl::StepBack, AppIcon::LeftFrameFilled),
        (ViewerControl::StepForward, AppIcon::RightFrameFilled),
        (ViewerControl::JumpEnd, AppIcon::EndFrameFilled),
    ] {
        if let Ok(vector_icon) = icon.vector_icon() {
            surface = surface.with_control_icon(control, vector_icon);
        }
    }
    surface
}

fn with_timeline_toolbar_icons(mut timeline: TimelineView) -> TimelineView {
    for (slot, icon) in [
        (TimelineToolbarIconSlot::SelectTool, AppIcon::CursorFilled),
        (TimelineToolbarIconSlot::BladeTool, AppIcon::Cut),
        (TimelineToolbarIconSlot::Snapping, AppIcon::Magnet),
        (
            TimelineToolbarIconSlot::MarkInAtPlayhead,
            AppIcon::BracketsLeft,
        ),
        (
            TimelineToolbarIconSlot::MarkOutAtPlayhead,
            AppIcon::BracketsRight,
        ),
    ] {
        if let Ok(vector_icon) = icon.vector_icon() {
            timeline = timeline.with_toolbar_icon(slot, vector_icon);
        }
    }
    for (slot, icon) in [
        (
            TimelineTrackControlIconSlot::VisibilityOn,
            AppIcon::EyeVisible,
        ),
        (
            TimelineTrackControlIconSlot::VisibilityOff,
            AppIcon::EyeHidden,
        ),
        (TimelineTrackControlIconSlot::MuteOff, AppIcon::Speaker),
        (TimelineTrackControlIconSlot::MuteOn, AppIcon::SpeakerMuted),
        (TimelineTrackControlIconSlot::LockOff, AppIcon::Unlock),
        (TimelineTrackControlIconSlot::LockOn, AppIcon::Lock),
    ] {
        if let Ok(vector_icon) = icon.vector_icon() {
            timeline = timeline.with_track_control_icon(slot, vector_icon);
        }
    }
    timeline
}

fn viewer_control_action(control: ViewerControl) -> Action {
    match control {
        ViewerControl::MarkIn => Action::MarkInAtPlayhead,
        ViewerControl::MarkOut => Action::MarkOutAtPlayhead,
        ViewerControl::JumpStart => Action::GoToStart,
        ViewerControl::StepBack => Action::StepBack,
        ViewerControl::PlayPause => Action::TogglePlay,
        ViewerControl::StepForward => Action::StepForward,
        ViewerControl::JumpEnd => Action::GoToEnd,
    }
}

struct TimelineTrackProjection {
    track: TimelineTrack,
    clip_ids: Vec<ClipId>,
    nested_sequence_ids: Vec<Option<SequenceId>>,
}

fn timeline_track_projection_from_sequence_track(
    track: &Track,
    is_video_track: bool,
    frame_rate: Rational,
    selected_clips: &[SelectedClipRef],
    selected_tracks: &[TrackId],
    library: Option<&AssetLibrary>,
    link_groups: &BTreeMap<ClipLinkGroupId, (usize, bool)>,
    targeted: bool,
    sync_locked: bool,
) -> TimelineTrackProjection {
    let muted = track.is_muted;
    let locked = track.is_locked;
    let visible = track.is_visible;
    let selected = selected_tracks.contains(&track.id);
    let mut clips = Vec::with_capacity(track.clips.len());
    let mut clip_ids = Vec::with_capacity(track.clips.len());
    let mut nested_sequence_ids = Vec::with_capacity(track.clips.len());
    for clip in &track.clips {
        let Some(view) = timeline_clip_from_sequence_clip(
            is_video_track,
            clip,
            frame_rate,
            selected_clips,
            library,
            track.is_locked,
            link_groups,
        ) else {
            continue;
        };
        clips.push(view);
        clip_ids.push(clip.id);
        nested_sequence_ids.push(clip.nested_sequence_id());
    }

    let track = if is_video_track {
        TimelineTrack::video(track.name.clone(), clips)
    } else {
        TimelineTrack::audio(track.name.clone(), clips)
    };
    TimelineTrackProjection {
        track: track
            .selected(selected)
            .targeted(targeted)
            .sync_locked(sync_locked)
            .visible(visible)
            .muted(muted)
            .locked(locked),
        clip_ids,
        nested_sequence_ids,
    }
}

fn timeline_transition_views_for_track(
    sequence: &Sequence,
    track: &Track,
    frame_rate: Rational,
    selected_transition: Option<SelectedVideoTransitionRef>,
    handle_states: Option<&HashMap<VideoTransitionId, VideoTransitionHandleState>>,
) -> Vec<(VideoTransitionId, TimelineTransition)> {
    sequence
        .video_transitions
        .iter()
        .filter_map(|transition| {
            let left = track.clips.iter().find(|clip| clip.id == transition.left)?;
            let right = track.clips.iter().find(|clip| clip.id == transition.right)?;
            let start_frame = transition
                .sequence_range
                .start
                .to_frame_position(frame_rate, FrameRounding::Floor)
                .ok()?
                .frame
                .max(0);
            let end_frame = transition
                .sequence_range
                .end()
                .ok()?
                .to_frame_position(frame_rate, FrameRounding::Ceil)
                .ok()?
                .frame
                .max(start_frame.saturating_add(1));
            let cut_frame = left
                .end_position()
                .ok()?
                .to_frame_position(frame_rate, FrameRounding::Nearest)
                .ok()?
                .frame
                .max(0);
            let minimum_start_frame = left
                .position
                .to_frame_position(frame_rate, FrameRounding::Floor)
                .ok()?
                .frame
                .max(0);
            let maximum_end_frame = right
                .end_position()
                .ok()?
                .to_frame_position(frame_rate, FrameRounding::Ceil)
                .ok()?
                .frame
                .max(end_frame);
            let label = match &transition.transition_type {
                VideoTransitionType::CrossDissolve => "Cross Dissolve".to_owned(),
                VideoTransitionType::External { definition_id } => definition_id.clone(),
            };
            let mut view = TimelineTransition::new(
                label,
                start_frame,
                end_frame.saturating_sub(start_frame),
                cut_frame,
                minimum_start_frame,
                maximum_end_frame,
            )
            .selected(
                selected_transition
                    .is_some_and(|selection| selection.transition_id == transition.id),
            )
            .enabled(transition.is_enabled);
            if let Some(handle_states) = handle_states {
                let issue = match handle_states.get(&transition.id) {
                    Some(VideoTransitionHandleState::Available) => None,
                    Some(VideoTransitionHandleState::Insufficient) => {
                        Some("当前源素材句柄不足，预览和导出将失败关闭".to_owned())
                    }
                    Some(VideoTransitionHandleState::Unresolved { reason }) => {
                        Some(format!("无法解析当前源素材句柄：{reason}"))
                    }
                    Some(VideoTransitionHandleState::InvalidAuthorState { reason }) => {
                        Some(format!("视频转场作者状态无效：{reason}"))
                    }
                    None => Some("视频转场缺少句柄诊断快照".to_owned()),
                };
                if let Some(issue) = issue {
                    view = view.with_handle_issue(issue);
                }
            }
            Some((transition.id, view))
        })
        .collect()
}

fn timeline_clip_from_sequence_clip(
    is_video_track: bool,
    clip: &Clip,
    frame_rate: Rational,
    selected_clips: &[SelectedClipRef],
    library: Option<&AssetLibrary>,
    track_locked: bool,
    link_groups: &BTreeMap<ClipLinkGroupId, (usize, bool)>,
) -> Option<TimelineClip> {
    let selected = selected_clips.iter().any(|selection| selection.clip_id == clip.id);
    let label = clip.label.clone().unwrap_or_else(|| default_clip_label(clip));
    let is_video = is_video_track;
    let kind = if clip.is_adjustment_layer() {
        TimelineClipKind::Adjustment
    } else if clip.is_nested_sequence() {
        TimelineClipKind::NestedSequence
    } else if clip.is_solid_color() {
        TimelineClipKind::SolidColor
    } else if clip.is_basic_title() {
        TimelineClipKind::BasicTitle
    } else if is_video {
        TimelineClipKind::Video
    } else {
        TimelineClipKind::Audio
    };
    let start = clip
        .position
        .to_frame_position(frame_rate, FrameRounding::Nearest)
        .ok()?
        .frame
        .max(0);
    let duration = clip
        .duration
        .to_frame_position(frame_rate, FrameRounding::Ceil)
        .ok()?
        .frame
        .max(1);
    let mut view = TimelineClip::new(label, start, duration)
        .kind(kind)
        .selected(selected)
        .disabled(clip.is_disabled)
        .nested(clip.is_nested_sequence());
    view.link_group_editable = !track_locked;
    if let Some(group) = clip.link_group {
        let (member_count, editable) = link_groups.get(&group).copied().unwrap_or((2, false));
        view = view.linked(group, member_count, editable);
    }
    if let Some(color) = timeline_clip_color(clip, is_video) {
        view = view.with_color(color);
    }
    if kind == TimelineClipKind::Audio
        && let Some(lib) = library
        && let Some(asset_id) = clip.media_asset_id()
        && let Ok(Some(record)) = lib.get_asset(asset_id)
        && let Some(selection) =
            record.admitted_audio_source_selection(AudioSourceComponentId::primary())
    {
        view = view.with_source_identity(
            record.id,
            selection,
            clip.source_origin().to_f64(),
            clip.source_terminal_boundary().ok()?.to_f64(),
        );
    }
    Some(view)
}

fn default_clip_label(clip: &Clip) -> String {
    if clip.is_adjustment_layer() {
        "Adjustment".to_string()
    } else if clip.is_nested_sequence() {
        "Nested Sequence".to_string()
    } else if clip.is_solid_color() {
        "Solid Color".to_string()
    } else if clip.is_basic_title() {
        "Basic Title".to_string()
    } else {
        format!("Clip {}", clip.id)
    }
}

fn timeline_clip_color(clip: &Clip, is_video_track: bool) -> Option<Color> {
    if let Some(color) = clip.content.solid_color() {
        return Some(color);
    }
    let colors = current_theme().colors.clone();
    if clip.is_adjustment_layer() {
        Some(colors.timeline_clip_adjustment)
    } else if clip.is_basic_title() {
        Some(colors.timeline_clip_title)
    } else if clip.is_nested_sequence() {
        Some(colors.timeline_clip_nested)
    } else if is_video_track {
        Some(colors.timeline_clip_video)
    } else {
        Some(colors.timeline_clip_audio)
    }
}

fn clip_rotation_degrees(clip: &Clip, time: TimelineTime) -> f32 {
    let author_time = clip.clamped_visual_author_time(time).unwrap_or(clip.clip_time_in);
    clip.transform
        .to_property_bag()
        .evaluate(Transform2D::ROTATION_PATH, author_time)
        .and_then(|value| value.as_f32())
        .unwrap_or(0.0)
}

fn opacity_curve_model_for_clip(
    clip: &Clip,
    time_base: mondrian_core::Rational,
    author_time: TimelineTime,
) -> Option<InspectorCurveModel> {
    let bag = clip.transform.to_property_bag();
    let opacity = bag.property(Transform2D::OPACITY_PATH)?;
    numeric_curve_model_for_property(opacity, clip, time_base, author_time)
}

fn numeric_curve_model_for_property(
    property: &mondrian_core::automation::AnimatedProperty,
    clip: &Clip,
    time_base: mondrian_core::Rational,
    author_time: TimelineTime,
) -> Option<InspectorCurveModel> {
    if !property.descriptor.schema.is_animatable
        || property.channel_count() != 1
        || !matches!(
            property.value_type(),
            PropertyValueType::Float | PropertyValueType::Double | PropertyValueType::Int
        )
    {
        return None;
    }
    let numeric = property.descriptor.schema.numeric.as_ref()?.first().copied()?;
    let value_axis = mondrian_ui_widgets::CurveValueAxis::new(
        numeric.soft_range,
        numeric.hard_range,
        if property.value_type() == PropertyValueType::Int {
            Some(numeric.step.unwrap_or(1.0).round().max(1.0))
        } else {
            numeric.step
        },
    )
    .ok()?;
    let start_tick = clip.clip_time_in;
    let end_tick = clip.clip_time_out().ok()?;
    let duration_ticks = end_tick.checked_sub(start_tick).ok()?;
    if duration_ticks.is_zero() {
        return None;
    }

    let author_value = |value: PropertyValue| {
        let value = value.as_numeric_f64()?;
        value.is_finite().then_some(value)
    };
    let normalized_time = |keyframe_time: TimelineTime| {
        let elapsed = keyframe_time.checked_sub(start_tick).ok()?.to_f64();
        Some((elapsed / duration_ticks.to_f64()).clamp(0.0, 1.0) as f32)
    };

    let channel_keys = property.channels().first()?.keyframes();
    let first = channel_keys.partition_point(|key| key.time < start_tick);
    let last = channel_keys.partition_point(|key| key.time <= end_tick);
    let visible = channel_keys.get(first..last)?;
    let mut keys = Vec::with_capacity(visible.len().saturating_add(2));
    if visible.first().is_none_or(|key| key.time > start_tick) {
        keys.push(InspectorCurveKeyModel {
            keyframe_id: None,
            interpolation: None,
            point: CurvePoint {
                x: 0.0,
                y: author_value(property.evaluate(start_tick))?,
            },
        });
    }
    for key in visible {
        keys.push(InspectorCurveKeyModel {
            keyframe_id: Some(key.id),
            interpolation: Some(interpolation_preset_for_keyframe(key)),
            point: CurvePoint {
                x: normalized_time(key.time)?,
                y: key.value.projection(),
            },
        });
    }
    if visible.last().is_none_or(|key| key.time < end_tick) {
        keys.push(InspectorCurveKeyModel {
            keyframe_id: None,
            interpolation: None,
            point: CurvePoint {
                x: 1.0,
                y: author_value(property.evaluate(end_tick))?,
            },
        });
    }

    const DISPLAY_SEGMENTS: i64 = 128;
    let display_points = (0..=DISPLAY_SEGMENTS)
        .map(|index| {
            let scale = TimeScale::new(index, DISPLAY_SEGMENTS).ok()?;
            let sample_time =
                start_tick.checked_add(duration_ticks.checked_scale(scale).ok()?).ok()?;
            Some(CurvePoint {
                x: index as f32 / DISPLAY_SEGMENTS as f32,
                y: author_value(property.evaluate(sample_time))?,
            })
        })
        .collect::<Option<Vec<_>>>()?;

    Some(InspectorCurveModel {
        selected_keyframe_ids: Vec::new(),
        author_time,
        frame_time_step: TimelineTime::from_frame_position(mondrian_core::FramePosition::new(
            1, time_base,
        ))
        .ok()?,
        curve_source: std::sync::Arc::new(property.clone()),
        owner_range: mondrian_core::TimelineTimeRange::new(start_tick, duration_ticks).ok()?,
        property: property.address(),
        value_axis,
        keys,
        display_points,
    })
}

fn interpolation_preset_for_keyframe<T>(
    keyframe: &mondrian_core::automation::Keyframe<T>,
) -> InterpolationType {
    if keyframe.temporal_flags.auto_bezier {
        return InterpolationType::AutoBezier;
    }
    if keyframe.temporal_flags.continuous && !keyframe.temporal_flags.broken_handles {
        return InterpolationType::ContinuousBezier;
    }
    match (keyframe.interp_in, keyframe.interp_out) {
        (KeyframeInterpolation::Hold, KeyframeInterpolation::Hold) => InterpolationType::Hold,
        (KeyframeInterpolation::Linear, KeyframeInterpolation::Linear) => InterpolationType::Linear,
        (KeyframeInterpolation::Linear, KeyframeInterpolation::Bezier(_)) => {
            InterpolationType::EaseIn
        }
        (KeyframeInterpolation::Bezier(_), KeyframeInterpolation::Linear) => {
            InterpolationType::EaseOut
        }
        _ => InterpolationType::Bezier,
    }
}

fn asset_grid_item_from_asset(
    asset: AssetRecord,
    thumbnails: Option<&dyn AssetThumbnailSource>,
    proxy_mode: bool,
    input_pipeline: Option<&AppShellInputColorPipelineDiagnostics>,
    localizer: Option<&Localizer>,
) -> AssetGridItem {
    let badge = asset_kind_badge(&asset.kind, localizer);
    let accent = asset_kind_accent(&asset.kind);
    let icon = asset_kind_icon(&asset.kind);
    let thumbnail_state = thumbnails.map(|source| source.thumbnail_for_asset(&asset));
    let context_menu_items =
        asset_grid_asset_context_menu_items(&asset, proxy_mode, input_pipeline, localizer);
    let offline = asset_is_offline(&asset);
    let proxied = proxy_mode && matches!(asset.kind, AssetKind::Video);
    let duration_label = asset
        .media_probe()
        .map(|probe| asset_duration_label(probe.duration))
        .unwrap_or_default();
    let mut item = AssetGridItem::new(asset.id.to_string(), asset.name, accent)
        .with_subtitle(duration_label)
        .with_badge(badge)
        .with_drag_payload(DragPayload::Asset(asset.id))
        .with_activate_action(assets_prepare_drag_action(AssetsPrepareDragPayload {
            asset_id: asset.id,
        }))
        .with_context_menu(context_menu_items)
        .renamable(true);
    if offline {
        item = item.with_badge_tone(
            asset_text(localizer, "asset-offline", "离线"),
            AssetGridBadgeTone::Warning,
        );
    } else if proxied {
        item = item.with_badge_tone(
            asset_text(localizer, "asset-proxy", "代理"),
            AssetGridBadgeTone::Success,
        );
    }
    if let Some(state) = thumbnail_state {
        item = match state {
            AssetThumbnailState::Unavailable => item,
            AssetThumbnailState::Loading => item.with_thumbnail_loading(),
            AssetThumbnailState::Failed(_) => item.with_thumbnail_failed(),
            AssetThumbnailState::Ready(thumbnail) => item.with_thumbnail(thumbnail),
            AssetThumbnailState::Degraded { image, .. } => {
                item.with_thumbnail(image).with_badge_tone(
                    asset_text(localizer, "asset-thumbnail-alternate", "首帧预览"),
                    AssetGridBadgeTone::Warning,
                )
            }
        };
    }
    with_asset_icon(item, icon)
}

fn asset_grid_asset_context_menu_items(
    asset: &AssetRecord,
    proxy_mode: bool,
    input_pipeline: Option<&AppShellInputColorPipelineDiagnostics>,
    localizer: Option<&Localizer>,
) -> Vec<MenuItem> {
    let mut items = Vec::new();
    if let Some(file_path) = asset.file_path() {
        let media_probe = asset.media_probe();
        items.push(asset_menu_item(
            MenuItem::new(
                asset_text(localizer, "asset-interpret", "解释素材..."),
                app_shell_interpret_asset_dialog_action(AppShellInterpretAssetDialogPayload {
                    asset_id: asset.id,
                    asset_name: asset.name.clone(),
                    interpretation: asset.interpretation,
                    auto_interpretation: media_probe
                        .and_then(|probe| probe.primary_video())
                        .map(|video| video.color_interpretation.clone()),
                    video_signal: media_probe.and_then(|probe| probe.primary_video()).map(
                        |video| AppShellVideoSignalDiagnostics {
                            range: video.color_range,
                            sampling: video.proven_sampling(),
                            color_metadata: video.color_metadata.clone(),
                            color_metadata_hints: video.color_metadata_hints.clone(),
                            camera_raw: video.camera_raw.as_deref().cloned(),
                        },
                    ),
                    input_pipeline: input_pipeline.cloned(),
                }),
            ),
            AppIcon::Film,
        ));
        items.push(asset_menu_item(
            MenuItem::new(
                asset_text(localizer, "asset-reveal", "在文件管理器中显示"),
                app_shell_reveal_in_file_manager_action(AppShellRevealInFileManagerPayload {
                    path: file_path.to_path_buf(),
                }),
            ),
            AppIcon::FolderOpenFilled,
        ));
        if asset_is_offline(asset) {
            items.push(asset_menu_item(
                MenuItem::new(
                    asset_text(localizer, "asset-relink", "重新链接媒体..."),
                    app_shell_relink_asset_dialog_action(AppShellRelinkAssetDialogPayload {
                        asset_id: asset.id,
                    }),
                ),
                AppIcon::Import,
            ));
        } else if matches!(asset.kind, AssetKind::Video) {
            let (label, enabled) = if proxy_mode {
                (
                    asset_text(localizer, "asset-disable-proxy", "关闭代理模式"),
                    false,
                )
            } else {
                (
                    asset_text(localizer, "asset-enable-proxy", "启用代理模式"),
                    true,
                )
            };
            items.push(asset_menu_item(
                MenuItem::new(
                    label,
                    assets_set_proxy_mode_action(AssetsSetProxyModePayload {
                        asset_id: asset.id,
                        enabled,
                    }),
                ),
                AppIcon::Film,
            ));
        }
        items.push(MenuItem::separator());
    }
    items.push(asset_menu_item(
        MenuItem::new(
            asset_text(localizer, "asset-delete", "删除素材"),
            assets_delete_asset_action(AssetsDeleteAssetPayload { asset_id: asset.id }),
        ),
        AppIcon::Trash,
    ));
    items
}

fn asset_is_offline(asset: &AssetRecord) -> bool {
    asset.file_path().is_some_and(|path| !path.exists())
}

fn asset_grid_items_from_library_records(
    folders: &[FolderRecord],
    assets: Vec<AssetRecord>,
    current_folder: Option<&FolderRecord>,
    thumbnails: Option<&dyn AssetThumbnailSource>,
    proxy_mode_assets: Option<&BTreeSet<AssetId>>,
    input_pipeline: Option<&AppShellInputColorPipelineDiagnostics>,
    localizer: Option<&Localizer>,
) -> Vec<AssetGridItem> {
    let mut items =
        Vec::with_capacity(folders.len() + assets.len() + usize::from(current_folder.is_some()));
    let parent_id = current_folder.map(|folder| folder.id.as_str());
    if let Some(folder) = current_folder {
        items.push(asset_grid_parent_item(folder.parent_id.clone(), localizer));
    }
    for folder in folders.iter().filter(|folder| folder.parent_id.as_deref() == parent_id) {
        let item_count = asset_folder_direct_item_count(folders, &assets, folder);
        items.push(asset_grid_item_from_folder(folder, item_count, localizer));
    }
    items.extend(
        assets
            .into_iter()
            .filter(|asset| asset.folder_id.as_deref() == parent_id)
            .map(|asset| {
                let proxy_mode = proxy_mode_assets.is_some_and(|ids| ids.contains(&asset.id));
                asset_grid_item_from_asset(asset, thumbnails, proxy_mode, input_pipeline, localizer)
            }),
    );
    items
}

fn asset_folder_direct_item_count(
    folders: &[FolderRecord],
    assets: &[AssetRecord],
    folder: &FolderRecord,
) -> usize {
    let folder_id = folder.id.as_str();
    let child_folders = folders
        .iter()
        .filter(|child| child.parent_id.as_deref() == Some(folder_id))
        .count();
    let child_assets = assets
        .iter()
        .filter(|asset| asset.folder_id.as_deref() == Some(folder_id))
        .count();
    child_folders + child_assets
}

fn asset_grid_parent_item(
    parent_id: Option<String>,
    localizer: Option<&Localizer>,
) -> AssetGridItem {
    let (title, badge) = if parent_id.is_some() {
        (
            asset_text(localizer, "asset-back", "返回"),
            asset_text(localizer, "asset-parent", "上级"),
        )
    } else {
        (
            asset_text(localizer, "asset-all", "全部素材"),
            asset_text(localizer, "asset-all-badge", "全部"),
        )
    };
    with_asset_icon(
        AssetGridItem::new("asset-folder-up", title, current_theme().colors.secondary)
            .with_badge(badge)
            .with_activate_action(assets_open_folder_action(AssetsOpenFolderPayload {
                folder_id: parent_id,
            })),
        AppIcon::CaretLeft,
    )
}

fn asset_grid_item_from_folder(
    folder: &FolderRecord,
    item_count: usize,
    localizer: Option<&Localizer>,
) -> AssetGridItem {
    let badge = if let Some(localizer) = localizer {
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("count", item_count as i64);
        localizer.format("asset-item-count", Some(&args))
    } else {
        format!("{item_count} 项")
    };
    let folder_id = folder.id.clone();
    with_asset_icon(
        AssetGridItem::new(
            format!("folder:{folder_id}"),
            folder.name.clone(),
            current_theme().colors.secondary,
        )
        .with_badge(badge)
        .with_drag_payload(DragPayload::AssetFolder(folder_id.clone()))
        .with_activate_action(assets_open_folder_action(AssetsOpenFolderPayload {
            folder_id: Some(folder_id.clone()),
        }))
        .with_context_menu(vec![asset_menu_item(
            MenuItem::new(
                asset_text(localizer, "asset-delete-folder", "删除文件夹"),
                assets_delete_folder_action(AssetsDeleteFolderPayload { folder_id }),
            ),
            AppIcon::Trash,
        )])
        .renamable(true),
        AppIcon::Folder,
    )
}

fn asset_empty_item(
    id: impl Into<String>,
    title: impl Into<String>,
    _subtitle: impl Into<String>,
    accent: Color,
    icon: AppIcon,
) -> AssetGridItem {
    with_asset_icon(AssetGridItem::new(id, title, accent).disabled(true), icon)
}

fn with_asset_icon(item: AssetGridItem, icon: AppIcon) -> AssetGridItem {
    match icon.vector_icon() {
        Ok(icon) => item.with_icon(icon),
        Err(_) => item,
    }
}

fn effect_icon_button(
    icon: AppIcon,
    fallback_label: impl Into<String>,
    tooltip: impl Into<String>,
    enabled: bool,
    action: Option<Action>,
) -> Box<dyn Widget> {
    match icon.icon_button() {
        Ok(button) => Box::new(button.with_tooltip(tooltip).enabled(enabled).on_click(action)),
        Err(_) => Box::new(Button::new(fallback_label).enabled(enabled).on_click(action)),
    }
}

fn color_picker_trigger(color: Color) -> ColorPickerTrigger {
    let mut trigger = ColorPickerTrigger::new(color);
    if let Ok(icon) = AppIcon::Eyedropper.vector_icon() {
        trigger.picker_mut().set_eyedropper_icon(icon);
    }
    trigger
}

fn asset_kind_badge(kind: &AssetKind, localizer: Option<&Localizer>) -> String {
    let (id, fallback) = match kind {
        AssetKind::Video => ("asset-kind-video", "视频"),
        AssetKind::StillImage => ("asset-kind-still", "静帧"),
        AssetKind::Audio => ("asset-kind-audio", "音频"),
        AssetKind::AdjustmentLayer => ("asset-kind-adjustment", "序列"),
        AssetKind::SolidColor => ("asset-kind-solid", "图片"),
    };
    asset_text(localizer, id, fallback)
}

fn asset_duration_label(duration: std::time::Duration) -> String {
    let total_secs = duration.as_secs();
    if total_secs == 0 {
        return String::new();
    }
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let seconds = total_secs % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

fn asset_kind_accent(kind: &AssetKind) -> Color {
    let colors = current_theme().colors.clone();
    match kind {
        AssetKind::Video => colors.media_video,
        AssetKind::StillImage => colors.media_solid,
        AssetKind::Audio => colors.media_audio,
        AssetKind::AdjustmentLayer => colors.media_adjustment,
        AssetKind::SolidColor => colors.media_solid,
    }
}

fn asset_kind_icon(kind: &AssetKind) -> AppIcon {
    match kind {
        AssetKind::Video => AppIcon::Film,
        AssetKind::StillImage => AppIcon::Rectangle,
        AssetKind::Audio => AppIcon::Music,
        AssetKind::AdjustmentLayer => AppIcon::Grid,
        AssetKind::SolidColor => AppIcon::Rectangle,
    }
}

fn effect_node_accent(effect_type: &EffectType) -> Color {
    let colors = current_theme().colors.clone();
    match effect_type {
        EffectType::External(_) => colors.effect_external,
        EffectType::GaussianBlur
        | EffectType::Sharpen
        | EffectType::BoxBlur
        | EffectType::DirectionalBlur => colors.effect_filter,
        EffectType::UnsharpMask => colors.effect_filter,
        EffectType::Lut3D => colors.effect_lut,
        EffectType::ChromaKey | EffectType::LumaKey => colors.effect_key,
        _ => colors.effect_default,
    }
}

fn clip_source_message_id(clip: &Clip) -> &'static str {
    if clip.is_adjustment_layer() {
        "node-graph-adjustment"
    } else if clip.is_nested_sequence() {
        "node-graph-nested-sequence"
    } else if clip.is_solid_color() {
        "node-graph-solid-color"
    } else {
        "node-graph-media-clip"
    }
}

fn clip_for_selection<'a>(
    sequence: &'a Sequence,
    selection: &SelectedClipRef,
) -> Option<(SelectedClipRef, &'a Clip)> {
    for track in &sequence.video_tracks {
        if let Some(clip) = track.clips.iter().find(|clip| clip.id == selection.clip_id) {
            return Some((
                SelectedClipRef {
                    track_id: track.id,
                    is_video_track: true,
                    clip_id: clip.id,
                },
                clip,
            ));
        }
    }

    for track in &sequence.audio_tracks {
        if let Some(clip) = track.clips.iter().find(|clip| clip.id == selection.clip_id) {
            return Some((
                SelectedClipRef {
                    track_id: track.id,
                    is_video_track: false,
                    clip_id: clip.id,
                },
                clip,
            ));
        }
    }

    None
}

fn inspector_audio_components(
    state: &AppState,
    sequence: &Sequence,
    selection: SelectedClipRef,
    clip: &Clip,
    localizer: &Localizer,
) -> Vec<InspectorAudioComponentModel> {
    let asset = (!clip.is_nested_sequence())
        .then(|| {
            state.asset_library().and_then(|library| {
                clip.media_asset_id()
                    .and_then(|asset_id| library.get_asset(asset_id).ok().flatten())
            })
        })
        .flatten();
    let child = clip.nested_sequence_id().and_then(|sequence_id| {
        state.sequences().iter().find(|sequence| sequence.id == sequence_id)
    });

    let time_context =
        crate::app_ui::audio_automation::AudioAutomationTimeContext::at_sequence_time(
            sequence,
            state.current_timeline_time().ok().flatten().unwrap_or(sequence.playhead),
        );
    clip.audio_components
        .iter()
        .map(|edit| match edit.source {
            AudioComponentSource::Media { component_id } => {
                let Some(asset) = asset.as_ref() else {
                    return inspector_audio_component_model(
                        edit,
                        localizer.format_text(
                            "inspector-audio-asset-unavailable",
                            "identity",
                            &component_id.to_string(),
                        ),
                        Vec::new(),
                        None,
                        None,
                        clip.duration,
                        sequence,
                        selection.track_id,
                        clip.id,
                        localizer,
                        time_context,
                    );
                };
                let source_options = asset
                    .audio_components
                    .components
                    .iter()
                    .map(|component| {
                        let selected = component.id == component_id;
                        let used_by_sibling = clip.audio_components.iter().any(|sibling| {
                            sibling.id != edit.id
                                && matches!(
                                    sibling.source,
                                    AudioComponentSource::Media {
                                        component_id: sibling_id
                                    } if sibling_id == component.id
                                )
                        });
                        InspectorAudioSourceOptionModel {
                            label: asset_audio_component_label(asset, component.id, localizer),
                            source: AudioComponentSource::Media { component_id: component.id },
                            selected,
                            selectable: selected || !used_by_sibling,
                        }
                    })
                    .collect::<Vec<_>>();
                let source_label = source_options
                    .iter()
                    .find(|option| option.selected)
                    .map(|option| option.label.clone())
                    .unwrap_or_else(|| {
                        localizer.format_text(
                            "inspector-audio-component-missing",
                            "identity",
                            &component_id.to_string(),
                        )
                    });
                let binding = asset
                    .audio_components
                    .components
                    .iter()
                    .find(|component| component.id == component_id)
                    .map(|component| InspectorAudioBindingModel {
                        asset_id: asset.id,
                        component_id,
                        label: asset_audio_binding_label(asset, component_id, localizer),
                        options: asset
                            .media_probe()
                            .map(|probe| {
                                probe
                                    .audio_streams
                                    .iter()
                                    .map(|stream| InspectorAudioStreamOptionModel {
                                        label: audio_stream_label(stream, localizer),
                                        stream_index: stream.index,
                                        selected: component.binding.matches_stream(stream),
                                    })
                                    .collect()
                            })
                            .unwrap_or_default(),
                    });
                let source_layout = asset
                    .admitted_audio_source_selection(component_id)
                    .and_then(|selection| selection.source_layout().exact_signal_layout());
                inspector_audio_component_model(
                    edit,
                    source_label,
                    source_options,
                    binding,
                    source_layout,
                    clip.duration,
                    sequence,
                    selection.track_id,
                    clip.id,
                    localizer,
                    time_context,
                )
            }
            AudioComponentSource::NestedOutput { output_id } => {
                let source_options = child
                    .map(|sequence| {
                        sequence
                            .audio_program
                            .outputs
                            .iter()
                            .map(|output| InspectorAudioSourceOptionModel {
                                label: format!("{} · {}", output.name, output.id),
                                source: AudioComponentSource::NestedOutput { output_id: output.id },
                                selected: output.id == output_id,
                                selectable: true,
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let source_label = source_options
                    .iter()
                    .find(|option| option.selected)
                    .map(|option| option.label.clone())
                    .unwrap_or_else(|| {
                        localizer.format_text(
                            "inspector-audio-output-unavailable",
                            "identity",
                            &output_id.to_string(),
                        )
                    });
                inspector_audio_component_model(
                    edit,
                    source_label,
                    source_options,
                    None,
                    child.and_then(|child| {
                        child
                            .audio_program
                            .outputs
                            .iter()
                            .any(|output| output.id == output_id)
                            .then_some(child.settings.audio_channel_layout)
                    }),
                    clip.duration,
                    sequence,
                    selection.track_id,
                    clip.id,
                    localizer,
                    time_context,
                )
            }
        })
        .collect()
}

fn inspector_audio_component_model(
    edit: &AudioComponentEdit,
    source_label: String,
    source_options: Vec<InspectorAudioSourceOptionModel>,
    binding: Option<InspectorAudioBindingModel>,
    observed_source_layout: Option<AudioChannelLayout>,
    clip_duration: TimelineTime,
    sequence: &Sequence,
    track_id: TrackId,
    clip_id: ClipId,
    localizer: &Localizer,
    time_context: crate::app_ui::audio_automation::AudioAutomationTimeContext,
) -> InspectorAudioComponentModel {
    let viewport = component_automation_viewport(edit.id, edit.local_time_in, clip_duration);
    InspectorAudioComponentModel {
        edit_id: edit.id,
        source_label,
        source_options,
        binding,
        channel_mapping: project_audio_channel_mapping(
            &edit.channel_mapping,
            observed_source_layout,
            sequence.settings.audio_channel_layout,
            localizer,
        ),
        enabled: edit.enabled,
        volume_db: edit.volume_db,
        volume_automation: viewport.and_then(|viewport| {
            project_audio_automation(
                sequence,
                mondrian_timeline::AudioAutomationTarget::ComponentVolume {
                    track_id,
                    clip_id,
                    edit_id: edit.id,
                },
                viewport,
                time_context,
            )
        }),
        pan: edit.pan,
        pan_automation: viewport.and_then(|viewport| {
            project_audio_automation(
                sequence,
                mondrian_timeline::AudioAutomationTarget::ComponentPan {
                    track_id,
                    clip_id,
                    edit_id: edit.id,
                },
                viewport,
                time_context,
            )
        }),
        fade_in: edit.fades.fade_in,
        fade_out: edit.fades.fade_out,
        clip_duration,
    }
}

fn asset_audio_component_label(
    asset: &AssetRecord,
    component_id: AudioSourceComponentId,
    localizer: &Localizer,
) -> String {
    let Some(component) = asset
        .audio_components
        .components
        .iter()
        .find(|component| component.id == component_id)
    else {
        return localizer.format_text(
            "inspector-audio-component-missing",
            "identity",
            &component_id.to_string(),
        );
    };
    let stream = asset.media_probe().and_then(|probe| {
        probe
            .audio_streams
            .iter()
            .find(|stream| component.binding.matches_stream(stream))
    });
    let label = match stream {
        Some(stream) => audio_stream_label(stream, localizer),
        None => {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("index", component.binding.stream_index.to_string());
            args.set(
                "layout",
                native_audio_layout_label(&component.binding.channel_layout, localizer),
            );
            localizer.format("inspector-audio-stream-rebind", Some(&args))
        }
    };
    if component_id == AudioSourceComponentId::primary() {
        localizer.format_text("inspector-audio-primary", "label", &label)
    } else {
        label
    }
}

fn asset_audio_binding_label(
    asset: &AssetRecord,
    component_id: AudioSourceComponentId,
    localizer: &Localizer,
) -> String {
    asset
        .audio_components
        .components
        .iter()
        .find(|component| component.id == component_id)
        .map(|component| {
            asset
                .media_probe()
                .and_then(|probe| {
                    probe
                        .audio_streams
                        .iter()
                        .find(|stream| component.binding.matches_stream(stream))
                })
                .map(|stream| audio_stream_label(stream, localizer))
                .unwrap_or_else(|| {
                    localizer.format_text(
                        "inspector-audio-stream-rebind-short",
                        "index",
                        &component.binding.stream_index.to_string(),
                    )
                })
        })
        .unwrap_or_else(|| localizer.text("inspector-audio-binding-unavailable"))
}

fn audio_stream_label(stream: &AudioStreamInfo, localizer: &Localizer) -> String {
    let mut details = vec![
        localizer.format_text("inspector-audio-stream", "index", &stream.index.to_string()),
        native_audio_layout_label(&stream.channel_layout, localizer),
    ];
    if let Some(language) = stream.language.as_deref().filter(|value| !value.trim().is_empty()) {
        details.push(language.to_owned());
    }
    if let Some(title) = stream.title.as_deref().filter(|value| !value.trim().is_empty()) {
        details.push(title.to_owned());
    }
    if stream.is_default {
        details.push(localizer.text("inspector-audio-stream-default"));
    }
    details.join(" · ")
}

fn native_audio_layout_label(layout: &ChannelLayout, localizer: &Localizer) -> String {
    match layout {
        ChannelLayout::Exact(AudioChannelLayout::Mono) => localizer.text("sequence-audio-mono"),
        ChannelLayout::Exact(AudioChannelLayout::Stereo) => localizer.text("sequence-audio-stereo"),
        ChannelLayout::Exact(layout) => layout.to_string(),
        ChannelLayout::Unspecified(channels) => localizer.format_text(
            "inspector-audio-layout-unspecified",
            "count",
            &channels.to_string(),
        ),
        ChannelLayout::Unsupported(channels) => localizer.format_text(
            "inspector-audio-layout-unsupported",
            "count",
            &channels.to_string(),
        ),
    }
}

fn selected_clip_track_is_locked(state: &AppState, selection: SelectedClipRef) -> bool {
    let Some(sequence) = state.active_sequence() else {
        return false;
    };
    if selection.is_video_track {
        sequence
            .video_tracks
            .iter()
            .find(|track| track.clips.iter().any(|clip| clip.id == selection.clip_id))
            .is_some_and(|track| track.is_locked)
    } else {
        sequence
            .audio_tracks
            .iter()
            .find(|track| track.clips.iter().any(|clip| clip.id == selection.clip_id))
            .is_some_and(|track| track.is_locked)
    }
}

fn selected_clip_tracks_are_editable(state: &AppState) -> bool {
    let Some(sequence) = state.active_sequence() else {
        return false;
    };
    if state.selected_clips().is_empty() {
        return false;
    }
    state.selected_clips().iter().all(|selection| {
        let tracks = if selection.is_video_track {
            &sequence.video_tracks
        } else {
            &sequence.audio_tracks
        };
        tracks
            .iter()
            .find(|track| track.clips.iter().any(|clip| clip.id == selection.clip_id))
            .is_some_and(|track| !track.is_locked)
    })
}

fn panel_list(model: &PanelListModel) -> PanelList {
    let mut list = PanelList::new(model.title.clone(), model.items.clone())
        .with_subtitle(model.subtitle.clone())
        .with_embedded_panel_chrome();
    if let Some(placeholder) = &model.filter_placeholder {
        list = list.with_filter(placeholder.clone());
    }
    if model.title == "Effects" {
        list = list.with_row_height(30.0);
        if let (Ok(collapsed), Ok(expanded)) = (
            AppIcon::CaretRight.vector_icon(),
            AppIcon::CaretDown.vector_icon(),
        ) {
            list = list.with_tree_icons(collapsed, expanded);
        }
    }
    list
}

fn asset_grid(model: &AssetGridModel) -> AssetGrid {
    let mut grid = AssetGrid::new(model.title.clone(), model.items.clone())
        .with_subtitle(model.subtitle.clone())
        .with_embedded_panel_chrome()
        .with_empty_state_copy(
            &model.empty_state_copy[0],
            &model.empty_state_copy[1],
            &model.empty_state_copy[2],
            &model.empty_state_copy[3],
        )
        .on_rename(asset_grid_rename_action);
    if let Some(placeholder) = &model.filter_placeholder {
        grid = grid.with_filter(placeholder.clone());
    }
    if model.accepts_file_drop {
        let drop_folder_id = model.current_folder_id.clone();
        let selection_delete_label = model.selection_delete_label.clone();
        grid = grid
            .on_drop(move |payload, _position| match payload {
                DragPayload::File(paths) if !paths.is_empty() => {
                    Some(assets_import_files_action(AssetsImportFilesPayload {
                        paths: paths.clone(),
                        folder_id: drop_folder_id.clone(),
                    }))
                }
                DragPayload::Asset(asset_id) => {
                    Some(assets_move_asset_action(AssetsMoveAssetPayload {
                        asset_id: *asset_id,
                        folder_id: drop_folder_id.clone(),
                    }))
                }
                DragPayload::AssetFolder(folder_id) => {
                    Some(assets_move_folder_action(AssetsMoveFolderPayload {
                        folder_id: folder_id.clone(),
                        parent_folder_id: drop_folder_id.clone(),
                    }))
                }
                DragPayload::AssetSelection { assets, folders } => {
                    move_asset_selection_action(assets, folders, drop_folder_id.clone())
                }
                _ => None,
            })
            .on_item_drop(|payload, _index, item| {
                let Some(target_folder_id) = item.id.strip_prefix("folder:").map(str::to_owned)
                else {
                    return AssetGridDropOutcome::Unhandled;
                };
                match payload {
                    DragPayload::Asset(asset_id) => AssetGridDropOutcome::Dispatch(
                        assets_move_asset_action(AssetsMoveAssetPayload {
                            asset_id: *asset_id,
                            folder_id: Some(target_folder_id),
                        }),
                    ),
                    DragPayload::AssetFolder(folder_id) => {
                        if folder_id == &target_folder_id {
                            AssetGridDropOutcome::Consumed
                        } else {
                            AssetGridDropOutcome::Dispatch(assets_move_folder_action(
                                AssetsMoveFolderPayload {
                                    folder_id: folder_id.clone(),
                                    parent_folder_id: Some(target_folder_id),
                                },
                            ))
                        }
                    }
                    DragPayload::AssetSelection { assets, folders } => {
                        move_asset_selection_action(assets, folders, Some(target_folder_id)).map_or(
                            AssetGridDropOutcome::Consumed,
                            AssetGridDropOutcome::Dispatch,
                        )
                    }
                    _ => AssetGridDropOutcome::Unhandled,
                }
            })
            .with_context_menu(if model.context_menu_items.is_empty() {
                asset_grid_context_menu_items(model.current_folder_id.as_deref(), None)
            } else {
                model.context_menu_items.clone()
            })
            .with_selection_context_menu(move |indices, items| {
                asset_grid_selection_context_menu_items(indices, items, &selection_delete_label)
            });
    }
    grid
}

fn asset_grid_rename_action(_index: usize, item: &AssetGridItem, name: &str) -> Option<Action> {
    match item.drag_payload.as_ref() {
        Some(DragPayload::Asset(asset_id)) => {
            Some(assets_rename_asset_action(AssetsRenameAssetPayload {
                asset_id: *asset_id,
                name: name.to_owned(),
            }))
        }
        Some(DragPayload::AssetFolder(folder_id)) => {
            Some(assets_rename_folder_action(AssetsRenameFolderPayload {
                folder_id: folder_id.clone(),
                name: name.to_owned(),
            }))
        }
        _ => None,
    }
}

fn effect_badge(effect_type: &EffectType) -> &'static str {
    match effect_type {
        EffectType::External(_) => "PLG",
        EffectType::GaussianBlur | EffectType::Sharpen => "GPU",
        EffectType::Lut3D => "3D",
        EffectType::ChromaKey | EffectType::LumaKey => "KEY",
        _ => "FX",
    }
}

fn asset_grid_selection_context_menu_items(
    _indices: &[usize],
    items: &[&AssetGridItem],
    delete_label: &str,
) -> Vec<MenuItem> {
    let mut asset_ids = Vec::new();
    let mut folder_ids = Vec::new();
    for item in items {
        match item.drag_payload.as_ref() {
            Some(DragPayload::Asset(asset_id)) => asset_ids.push(*asset_id),
            Some(DragPayload::AssetFolder(folder_id)) => folder_ids.push(folder_id.clone()),
            _ => {}
        }
    }
    if asset_ids.is_empty() && folder_ids.is_empty() {
        return Vec::new();
    }
    vec![asset_menu_item(
        MenuItem::new(
            delete_label,
            assets_delete_selection_action(AssetsDeleteSelectionPayload { asset_ids, folder_ids }),
        ),
        AppIcon::Trash,
    )]
}

fn move_asset_selection_action(
    assets: &[mondrian_core::types::AssetId],
    folders: &[String],
    target_folder_id: Option<String>,
) -> Option<Action> {
    let folder_ids: Vec<String> = folders
        .iter()
        .filter(|folder_id| Some(folder_id.as_str()) != target_folder_id.as_deref())
        .cloned()
        .collect();
    if assets.is_empty() && folder_ids.is_empty() {
        return None;
    }
    Some(assets_move_selection_action(AssetsMoveSelectionPayload {
        asset_ids: assets.to_vec(),
        folder_ids,
        target_folder_id,
    }))
}

fn asset_grid_context_menu_items(
    current_folder_id: Option<&str>,
    localizer: Option<&Localizer>,
) -> Vec<MenuItem> {
    vec![
        asset_menu_item(
            MenuItem::new(
                asset_text(localizer, "asset-import", "导入媒体..."),
                app_shell_import_media_dialog_action_with_target(ImportMediaDialogPayload {
                    folder_id: current_folder_id.map(str::to_owned),
                }),
            ),
            AppIcon::Import,
        ),
        MenuItem::separator(),
        asset_menu_item(
            MenuItem::submenu(
                asset_text(localizer, "asset-new", "新建"),
                vec![
                    asset_menu_item(
                        MenuItem::new(
                            asset_text(localizer, "asset-new-adjustment", "调整图层"),
                            assets_create_adjustment_layer_action(AssetsCreateAssetPayload {
                                folder_id: current_folder_id.map(str::to_owned),
                            }),
                        ),
                        AppIcon::Grid,
                    ),
                    asset_menu_item(
                        MenuItem::new(
                            asset_text(localizer, "asset-new-solid", "纯色"),
                            assets_create_solid_color_action(AssetsCreateAssetPayload {
                                folder_id: current_folder_id.map(str::to_owned),
                            }),
                        ),
                        AppIcon::Rectangle,
                    ),
                    asset_menu_item(
                        MenuItem::new(
                            asset_text(localizer, "asset-new-folder", "文件夹"),
                            assets_create_folder_action(AssetsCreateFolderPayload {
                                parent_folder_id: current_folder_id.map(str::to_owned),
                            }),
                        ),
                        AppIcon::Folder,
                    ),
                ],
            ),
            AppIcon::Grid,
        ),
    ]
}

fn asset_menu_item(item: MenuItem, icon: AppIcon) -> MenuItem {
    match icon.vector_icon() {
        Ok(icon) => item.with_icon(icon),
        Err(_) => item,
    }
}

#[cfg(test)]
fn demo_asset_model() -> AssetGridModel {
    let colors = current_theme().colors.clone();
    AssetGridModel::new(
        "Assets",
        vec![
            with_asset_icon(
                AssetGridItem::new("demo-footage", "Footage", colors.media_video)
                    .with_subtitle("Imported camera clips")
                    .with_badge("12")
                    .with_select_action(demo_panel_action("assets.select.footage"))
                    .with_activate_action(demo_panel_action("assets.activate.footage")),
                AppIcon::Film,
            ),
            with_asset_icon(
                AssetGridItem::new("demo-audio", "Audio", colors.media_audio)
                    .with_subtitle("Music, voiceover, and ambience")
                    .with_badge("5")
                    .with_select_action(demo_panel_action("assets.select.audio"))
                    .with_activate_action(demo_panel_action("assets.activate.audio")),
                AppIcon::Music,
            ),
            with_asset_icon(
                AssetGridItem::new("demo-images", "Images", colors.media_solid)
                    .with_subtitle("Still frames and references")
                    .with_badge("8")
                    .with_select_action(demo_panel_action("assets.select.images"))
                    .with_activate_action(demo_panel_action("assets.activate.images")),
                AppIcon::Rectangle,
            ),
            with_asset_icon(
                AssetGridItem::new("demo-sequences", "Sequences", colors.media_adjustment)
                    .with_subtitle("Nested edits and reusable timelines")
                    .with_badge("2")
                    .with_select_action(demo_panel_action("assets.select.sequences"))
                    .with_activate_action(demo_panel_action("assets.activate.sequences")),
                AppIcon::Film,
            ),
        ],
    )
    .with_subtitle("Project library")
    .with_filter_placeholder("搜索素材")
    .accepts_file_drop(true)
}

#[cfg(test)]
fn demo_timeline_model() -> TimelinePanelModel {
    let sequence = demo_sequence();
    let selected = demo_selection(&sequence).into_iter().collect::<Vec<_>>();
    TimelinePanelModel::from_sequence(&sequence, &selected, &[]).with_playhead_frame(76)
}

#[cfg(test)]
fn demo_sequence() -> Sequence {
    let mut sequence = Sequence::new("Demo edit");
    while sequence.video_tracks.len() < 3 {
        sequence.add_video_track();
    }
    while sequence.audio_tracks.len() < 2 {
        sequence.add_audio_track();
    }
    sequence.video_tracks[0].name = "V1".to_string();
    sequence.video_tracks[1].name = "V2".to_string();
    sequence.video_tracks[2].name = "V3".to_string();
    sequence.audio_tracks[0].name = "A1".to_string();
    sequence.audio_tracks[1].name = "A2".to_string();

    let tb = sequence.time_base();
    let nested_id = SequenceId::new();

    let mut adjustment = Clip::new_adjustment_layer(
        AssetId::new(),
        crate::app::tt(36, tb),
        crate::app::tt(84, tb),
    )
    .expect("valid clip");
    adjustment.label = Some("Adjustment".to_string());
    sequence.video_tracks[2].add_clip(adjustment).expect("add adjustment");

    let title = Clip::new_nested_sequence(
        nested_id,
        crate::app::tt(132, tb),
        crate::app::tt(48, tb),
        Some("Title".to_string()),
    )
    .expect("valid clip");
    sequence.video_tracks[2].add_clip(title).expect("add title");

    let mut b_roll = Clip::new(
        AssetId::new(),
        crate::app::tt(18, tb),
        crate::app::tt(72, tb),
    )
    .expect("valid clip");
    b_roll.label = Some("B-roll".to_string());
    sequence.video_tracks[1].add_clip(b_roll).expect("add b-roll");

    let mut overlay = Clip::new_solid_color(
        AssetId::new(),
        Color::from_hex(0x805AD5),
        crate::app::tt(112, tb),
        crate::app::tt(56, tb),
    )
    .expect("valid clip");
    overlay.label = Some("Overlay".to_string());
    sequence.video_tracks[1].add_clip(overlay).expect("add overlay");

    let mut interview = Clip::new(
        AssetId::new(),
        crate::app::tt(0, tb),
        crate::app::tt(96, tb),
    )
    .expect("valid clip");
    interview.label = Some("Interview".to_string());
    sequence.video_tracks[0].add_clip(interview).expect("add interview");

    let mut cutaway = Clip::new(
        AssetId::new(),
        crate::app::tt(104, tb),
        crate::app::tt(72, tb),
    )
    .expect("valid clip");
    cutaway.label = Some("Cutaway".to_string());
    sequence.video_tracks[0].add_clip(cutaway).expect("add cutaway");

    let mut outro = Clip::new(
        AssetId::new(),
        crate::app::tt(190, tb),
        crate::app::tt(44, tb),
    )
    .expect("valid clip");
    outro.label = Some("Outro".to_string());
    sequence.video_tracks[0].add_clip(outro).expect("add outro");

    let mut dialogue = Clip::new(
        AssetId::new(),
        crate::app::tt(0, tb),
        crate::app::tt(176, tb),
    )
    .expect("valid clip");
    dialogue.label = Some("Dialogue".to_string());
    sequence.audio_tracks[0].add_clip(dialogue).expect("add dialogue");

    let mut music = Clip::new(
        AssetId::new(),
        crate::app::tt(24, tb),
        crate::app::tt(210, tb),
    )
    .expect("valid clip");
    music.label = Some("Music Bed".to_string());
    sequence.audio_tracks[1].add_clip(music).expect("add music");

    sequence
}

#[cfg(test)]
fn demo_selection(sequence: &Sequence) -> Option<SelectedClipRef> {
    sequence.video_tracks.get(1).and_then(|track| {
        track.clips.get(1).map(|clip| SelectedClipRef {
            track_id: track.id,
            is_video_track: true,
            clip_id: clip.id,
        })
    })
}

fn timeline_panel(model: &TimelinePanelModel, localizer: &Localizer) -> TimelineView {
    let action_model = model.clone();
    let frame_rate = model.timeline_display.frame_rate();
    let in_out_time_base = Rational::new(frame_rate.den, frame_rate.num);
    let timeline = TimelineView::new(model.tracks.clone())
        .with_accessible_name(localizer.text("panel-timeline"))
        .enabled(model.enabled)
        .with_header_width(144.0)
        .with_timeline_display(model.timeline_display)
        .with_playhead(model.playhead_frame)
        .with_in_out_points(model.in_point_frame, model.out_point_frame)
        .on_clip_select({
            let action_model = action_model.clone();
            move |clip_ref, _clip, mode| {
                action_model.clip_identity(clip_ref, mode).map(timeline_select_clip_action)
            }
        })
        .on_transition_select({
            let action_model = action_model.clone();
            move |transition_ref, _transition| {
                action_model
                    .transition_identity(transition_ref)
                    .map(video_transition_select_action)
            }
        })
        .on_transition_resize({
            let action_model = action_model.clone();
            move |resize, _transition| {
                action_model
                    .transition_resize_payload(resize)
                    .map(video_transition_set_range_action)
            }
        })
        .on_cut_transition_create({
            let action_model = action_model.clone();
            move |cut_ref| {
                action_model
                    .cut_transition_payload(cut_ref)
                    .map(video_transition_create_cross_dissolve_action)
            }
        })
        .on_track_select({
            let action_model = action_model.clone();
            move |track_ref, _track| {
                action_model.track_identity(track_ref).map(|track| {
                    Action::Select(mondrian_editor_state::action::SelectionTarget::Track(
                        track.track_id,
                    ))
                })
            }
        })
        .on_track_move({
            let action_model = action_model.clone();
            move |movement, _track| action_model.track_move_payload(movement).map(track_move_action)
        })
        .on_track_control({
            let action_model = action_model.clone();
            move |control, track_ref, track| {
                if matches!(
                    control,
                    TimelineTrackControl::Target | TimelineTrackControl::SyncLock
                ) {
                    action_model
                        .track_targeting_payload(control, track_ref, track)
                        .map(track_set_edit_policy_action)
                } else {
                    action_model
                        .track_control_payload(control, track_ref, track)
                        .map(track_set_author_control_action)
                }
            }
        })
        .on_track_add(|kind| {
            let kind = match kind {
                mondrian_ui_widgets::TimelineTrackKind::Video => TrackAddKind::Video,
                mondrian_ui_widgets::TimelineTrackKind::Audio => TrackAddKind::Audio,
            };
            track_add_action(TrackAddPayload { kind })
        })
        .on_asset_drop({
            let action_model = action_model.clone();
            move |drop, _track| {
                action_model.asset_drop_payload(drop).map(timeline_drop_asset_action)
            }
        })
        .on_file_drop({
            let action_model = action_model.clone();
            move |drop, _track| action_model.file_drop_payload(drop).map(timeline_drop_file_action)
        })
        .on_edit_command({
            let action_model = action_model.clone();
            move |command| timeline_edit_command_action(&action_model, command)
        })
        .on_edit_command_available({
            let action_model = action_model.clone();
            move |command| action_model.edit_command_available(command)
        })
        .on_edit_command_shortcut(timeline_edit_command_shortcut_label)
        .on_clip_move({
            let action_model = action_model.clone();
            move |movement, _clip| {
                action_model.move_payload(movement).map(timeline_move_clip_action)
            }
        })
        .on_clip_trim({
            let action_model = action_model.clone();
            move |trim, _clip| action_model.trim_payload(trim).map(timeline_trim_clips_action)
        })
        .on_in_out_point(move |point, frame| {
            timeline_set_in_out_point_action(TimelineSetInOutPointPayload {
                point: timeline_in_out_point_payload_kind(point),
                position: FramePosition::new(frame.max(0), in_out_time_base),
            })
        })
        .on_seek(move |seek| timeline_seek_action_from_widget(seek, in_out_time_base))
        .with_waveform_display(model.waveform_display);
    let timeline = if let Some(source) = model.waveform_source.clone() {
        timeline.with_waveform_lookup(
            move |asset_id, selection, start_secs, end_secs, pixel_width| {
                source.lookup(asset_id, selection, start_secs, end_secs, pixel_width)
            },
        )
    } else {
        timeline
    };
    let timeline = if let Some(message) = &model.empty_message {
        timeline.with_empty_message(localizer.message(message))
    } else {
        timeline
    };
    with_timeline_toolbar_icons(timeline)
}

fn timeline_seek_action_from_widget(seek: TimelineSeek, time_base: Rational) -> Action {
    timeline_seek_with_source_action(
        FramePosition::new(seek.frame, time_base),
        timeline_seek_source_from_widget(seek.source),
    )
}

fn timeline_seek_source_from_widget(source: WidgetTimelineSeekSource) -> AppTimelineSeekSource {
    match source {
        WidgetTimelineSeekSource::PointerDrag => AppTimelineSeekSource::PointerDrag,
        WidgetTimelineSeekSource::Settled => AppTimelineSeekSource::Settled,
    }
}

fn timeline_in_out_point_payload_kind(point: TimelineInOutPoint) -> TimelineInOutPointKind {
    match point {
        TimelineInOutPoint::In => TimelineInOutPointKind::In,
        TimelineInOutPoint::Out => TimelineInOutPointKind::Out,
    }
}

fn timeline_edit_command_action(
    model: &TimelinePanelModel,
    command: TimelineEditCommand,
) -> Option<Action> {
    match command {
        TimelineEditCommand::CutSelection => Some(Action::Cut),
        TimelineEditCommand::CopySelection => Some(Action::Copy),
        TimelineEditCommand::PasteAtPlayhead => Some(Action::Paste),
        TimelineEditCommand::DuplicateSelection => Some(Action::Duplicate),
        TimelineEditCommand::DeleteSelection => Some(Action::DeleteSelection),
        TimelineEditCommand::RippleDeleteSelection => Some(Action::RippleDeleteSelection),
        TimelineEditCommand::SplitAtPlayhead => Some(Action::SplitClipAtPlayhead),
        TimelineEditCommand::TrimSelectionInToPlayhead => Some(
            timeline_trim_selected_clips_to_playhead_action(TimelineTrimPayloadEdge::In),
        ),
        TimelineEditCommand::TrimSelectionOutToPlayhead => Some(
            timeline_trim_selected_clips_to_playhead_action(TimelineTrimPayloadEdge::Out),
        ),
        TimelineEditCommand::RollSelectedCutToPlayhead => {
            Some(timeline_roll_selected_cut_to_playhead_action())
        }
        TimelineEditCommand::EnableSelection => {
            Some(timeline_set_selected_clips_enabled_action(true))
        }
        TimelineEditCommand::DisableSelection => {
            Some(timeline_set_selected_clips_enabled_action(false))
        }
        TimelineEditCommand::LinkSelection => Some(timeline_link_selected_clips_action()),
        TimelineEditCommand::UnlinkSelection => Some(timeline_unlink_selected_clips_action()),
        TimelineEditCommand::LiftInOutRange => Some(timeline_lift_range_action()),
        TimelineEditCommand::ExtractInOutRange => Some(timeline_extract_range_action()),
        TimelineEditCommand::OpenNestedSequence(clip_ref) => {
            model.open_nested_payload(clip_ref).map(timeline_open_nested_sequence_action)
        }
        TimelineEditCommand::MarkInAtPlayhead => Some(Action::MarkInAtPlayhead),
        TimelineEditCommand::MarkOutAtPlayhead => Some(Action::MarkOutAtPlayhead),
        TimelineEditCommand::ClearInOutPoints => Some(timeline_clear_in_out_points_action()),
        TimelineEditCommand::TogglePlayback => Some(Action::TogglePlay),
    }
}

fn timeline_edit_command_shortcut_label(command: TimelineEditCommand) -> Option<String> {
    let action = match command {
        TimelineEditCommand::OpenNestedSequence(_)
        | TimelineEditCommand::LinkSelection
        | TimelineEditCommand::UnlinkSelection
        | TimelineEditCommand::LiftInOutRange
        | TimelineEditCommand::ExtractInOutRange => return None,
        TimelineEditCommand::ClearInOutPoints => return None,
        TimelineEditCommand::TogglePlayback => return Some("Space".to_owned()),
        TimelineEditCommand::CutSelection => Action::Cut,
        TimelineEditCommand::CopySelection => Action::Copy,
        TimelineEditCommand::PasteAtPlayhead => Action::Paste,
        TimelineEditCommand::DuplicateSelection => Action::Duplicate,
        TimelineEditCommand::DeleteSelection => Action::DeleteSelection,
        TimelineEditCommand::RippleDeleteSelection => Action::RippleDeleteSelection,
        TimelineEditCommand::SplitAtPlayhead => Action::SplitClipAtPlayhead,
        TimelineEditCommand::TrimSelectionInToPlayhead => {
            timeline_trim_selected_clips_to_playhead_action(TimelineTrimPayloadEdge::In)
        }
        TimelineEditCommand::TrimSelectionOutToPlayhead => {
            timeline_trim_selected_clips_to_playhead_action(TimelineTrimPayloadEdge::Out)
        }
        TimelineEditCommand::RollSelectedCutToPlayhead => {
            timeline_roll_selected_cut_to_playhead_action()
        }
        TimelineEditCommand::EnableSelection => timeline_set_selected_clips_enabled_action(true),
        TimelineEditCommand::DisableSelection => timeline_set_selected_clips_enabled_action(false),
        TimelineEditCommand::MarkInAtPlayhead => Action::MarkInAtPlayhead,
        TimelineEditCommand::MarkOutAtPlayhead => Action::MarkOutAtPlayhead,
    };
    shortcut_label_for_action(&action)
}

fn node_graph_panel(model: &NodeGraphPanelModel) -> NodeGraphView {
    let selected_clip = model.selected_clip;
    let node_targets = model.node_targets.clone();
    let mut graph = NodeGraphView::new(model.nodes.clone(), model.edges.clone())
        .with_title(model.title.clone())
        .with_subtitle(model.subtitle.clone())
        .on_select(move |node_id| node_graph_node_action(selected_clip, &node_targets, node_id));
    if model.nodes.is_empty() {
        graph = graph.with_empty_message(model.subtitle.clone()).disabled();
    }
    if let Some(selected_node_id) = &model.selected_node_id {
        graph = graph.with_selected_node(selected_node_id.clone());
    }
    graph
}

fn export_preset_update_action(preset: ExportPreset) -> Action {
    export_edit_draft_action(ExportDraftEdit::Preset(preset))
}

fn export_container_label(container: &Container) -> &'static str {
    match container {
        Container::Mp4 => "MP4",
        Container::Mov => "MOV",
        Container::Mkv => "Matroska (MKV)",
        Container::Gif => "GIF",
        Container::Mxf => "MXF",
        Container::Webm => "WebM",
    }
}

fn export_container_items(preset: &ExportPreset) -> Vec<MenuItem> {
    if preset.media_file().is_none() {
        return Vec::new();
    }
    [
        Container::Mp4,
        Container::Mov,
        Container::Mkv,
        Container::Mxf,
        Container::Webm,
        Container::Gif,
    ]
    .into_iter()
    .map(|container| {
        let label = export_container_label(&container);
        let mut updated = preset.clone();
        if let Some(media) = updated.media_file_mut() {
            media.container = container;
        }
        MenuItem::new(label, export_preset_update_action(updated))
    })
    .collect()
}

fn export_video_codec_label(video: &VideoCodecConfig) -> &'static str {
    if let Some(label) = mondrian_export::mezzanine::professional_mezzanine_label(video) {
        return label;
    }
    match video {
        VideoCodecConfig::H264 { profile: H264Profile::High, .. } => "H.264 High",
        VideoCodecConfig::Hevc { profile: HevcProfile::Main, .. } => "HEVC Main",
        VideoCodecConfig::Hevc { profile: HevcProfile::Main10, .. } => "HEVC Main 10",
        VideoCodecConfig::Av1 { profile: Av1Profile::Main, .. } => "AV1 Main",
        VideoCodecConfig::ProRes { profile: ProResProfile::Proxy } => "ProRes 422 Proxy",
        VideoCodecConfig::ProRes { profile: ProResProfile::Lt } => "ProRes 422 LT",
        VideoCodecConfig::ProRes { profile: ProResProfile::Standard } => "ProRes 422",
        VideoCodecConfig::ProRes { profile: ProResProfile::Hq } => "ProRes 422 HQ",
        VideoCodecConfig::ProRes { profile: ProResProfile::FourFourFourFour } => "ProRes 4444",
        VideoCodecConfig::ProRes { profile: ProResProfile::FourFourFourFourXq } => "ProRes 4444 XQ",
        VideoCodecConfig::Gif { .. } => "GIF palette",
        VideoCodecConfig::DnxHr { .. }
        | VideoCodecConfig::AvcIntra { .. }
        | VideoCodecConfig::Uncompressed { .. } => unreachable!("handled above"),
    }
}

fn export_image_sequence_format_label(
    format: ImageSequenceFormat,
    localizer: &Localizer,
) -> String {
    let message_id = match format {
        ImageSequenceFormat::Png8 => "export-image-png8",
        ImageSequenceFormat::Png16 => "export-image-png16",
        ImageSequenceFormat::OpenExrHalf => "export-image-exr-half",
        ImageSequenceFormat::OpenExrFloat => "export-image-exr-float",
        ImageSequenceFormat::Dpx16 => "export-image-dpx16",
        ImageSequenceFormat::Tiff16 => "export-image-tiff16",
        ImageSequenceFormat::TiffFloat => "export-image-tiff-float",
    };
    localizer.text(message_id)
}

fn export_video_rate_control(video: &VideoCodecConfig) -> Option<(VideoRateControl, u8)> {
    match video {
        VideoCodecConfig::H264 { rate_control, .. }
        | VideoCodecConfig::Hevc { rate_control, .. } => Some((*rate_control, 51)),
        VideoCodecConfig::Av1 { rate_control, .. } => Some((*rate_control, 63)),
        VideoCodecConfig::ProRes { .. }
        | VideoCodecConfig::DnxHr { .. }
        | VideoCodecConfig::AvcIntra { .. }
        | VideoCodecConfig::Uncompressed { .. }
        | VideoCodecConfig::Gif { .. } => None,
    }
}

fn export_video_codec_items(preset: &ExportPreset) -> Vec<MenuItem> {
    let Some(media) = preset.media_file() else {
        return Vec::new();
    };
    let rate_control = export_video_rate_control(&media.video)
        .map(|(rate_control, _)| rate_control)
        .unwrap_or_else(|| VideoRateControl::constant_quality(20));
    let (gif_colors, gif_dither) = match media.video {
        VideoCodecConfig::Gif { colors, dither } => (colors, dither),
        _ => (256, true),
    };
    let choices = vec![
        VideoCodecConfig::H264 { profile: H264Profile::High, rate_control },
        VideoCodecConfig::Hevc { profile: HevcProfile::Main, rate_control },
        VideoCodecConfig::Hevc { profile: HevcProfile::Main10, rate_control },
        VideoCodecConfig::Av1 { profile: Av1Profile::Main, rate_control },
        VideoCodecConfig::ProRes { profile: ProResProfile::Proxy },
        VideoCodecConfig::ProRes { profile: ProResProfile::Lt },
        VideoCodecConfig::ProRes { profile: ProResProfile::Standard },
        VideoCodecConfig::ProRes { profile: ProResProfile::Hq },
        VideoCodecConfig::ProRes { profile: ProResProfile::FourFourFourFour },
        VideoCodecConfig::ProRes { profile: ProResProfile::FourFourFourFourXq },
        VideoCodecConfig::DnxHr { profile: DnxHrProfile::Lb },
        VideoCodecConfig::DnxHr { profile: DnxHrProfile::Sq },
        VideoCodecConfig::DnxHr { profile: DnxHrProfile::Hq },
        VideoCodecConfig::DnxHr { profile: DnxHrProfile::Hqx },
        VideoCodecConfig::DnxHr { profile: DnxHrProfile::FourFourFour },
        VideoCodecConfig::AvcIntra { class: AvcIntraClass::Class100 },
        VideoCodecConfig::AvcIntra { class: AvcIntraClass::Class200 },
        VideoCodecConfig::Uncompressed { format: UncompressedVideoFormat::Yuv422Eight },
        VideoCodecConfig::Uncompressed { format: UncompressedVideoFormat::Yuv422Ten },
        VideoCodecConfig::Uncompressed { format: UncompressedVideoFormat::RgbEight },
        VideoCodecConfig::Uncompressed { format: UncompressedVideoFormat::RgbTen },
        VideoCodecConfig::Gif { colors: gif_colors, dither: gif_dither },
    ];
    choices
        .into_iter()
        .map(|video| {
            let label = export_video_codec_label(&video);
            let mut updated = preset.clone();
            let video_coding = match video {
                VideoCodecConfig::H264 { .. } | VideoCodecConfig::Hevc { .. } => {
                    VideoCodingStructure::h26x_delivery()
                }
                VideoCodecConfig::Av1 { .. } => VideoCodingStructure::av1_delivery(),
                VideoCodecConfig::ProRes { .. }
                | VideoCodecConfig::DnxHr { .. }
                | VideoCodecConfig::AvcIntra { .. }
                | VideoCodecConfig::Uncompressed { .. }
                | VideoCodecConfig::Gif { .. } => VideoCodingStructure::IntraOnly,
            };
            if let Some(defaults) =
                mondrian_export::mezzanine::professional_mezzanine_authoring_defaults(&video)
            {
                updated.video_signal.bit_depth = ExportParameter::Explicit(defaults.bit_depth);
                updated.video_signal.range = ExportParameter::Explicit(defaults.video_range);
                updated.video_signal.chroma_sampling = defaults.chroma_sampling;
                updated.alpha_mode = ExportAlphaMode::FlattenBlack;
                if let Some(resolution) = defaults.resolution {
                    updated.resolution = Some(ExportResolution {
                        width: resolution.width,
                        height: resolution.height,
                    });
                }
                if let Some(frame_rate) = defaults.frame_rate {
                    updated.frame_rate = ExportParameter::Explicit(frame_rate);
                }
            }
            if let Some(media) = updated.media_file_mut() {
                media.video_coding = video_coding;
                media.video = video.clone();
                if let Some(defaults) =
                    mondrian_export::mezzanine::professional_mezzanine_authoring_defaults(&video)
                {
                    media.container = defaults.container;
                    if defaults.video_only {
                        media.audio = AudioCodecConfig::Disabled;
                    }
                }
            }
            MenuItem::new(label, export_preset_update_action(updated))
        })
        .collect()
}

fn export_audio_codec_label(audio: &AudioCodecConfig, localizer: &Localizer) -> String {
    match audio {
        AudioCodecConfig::Disabled => localizer.text("export-no-audio"),
        AudioCodecConfig::Aac { .. } => "AAC".to_owned(),
        AudioCodecConfig::Pcm { .. } => "PCM".to_owned(),
        AudioCodecConfig::Mp3 { .. } => "MP3".to_owned(),
    }
}

fn export_audio_codec_items(preset: &ExportPreset, localizer: &Localizer) -> Vec<MenuItem> {
    let Some(media) = preset.media_file() else {
        return Vec::new();
    };
    let aac_bitrate = match media.audio {
        AudioCodecConfig::Aac { bitrate_kbps } => bitrate_kbps,
        _ => 192,
    };
    let pcm_bit_depth = match media.audio {
        AudioCodecConfig::Pcm { bit_depth } => bit_depth,
        _ => 24,
    };
    let mp3_bitrate = match media.audio {
        AudioCodecConfig::Mp3 { bitrate_kbps } => bitrate_kbps,
        _ => 192,
    };
    [
        AudioCodecConfig::Disabled,
        AudioCodecConfig::Aac { bitrate_kbps: aac_bitrate },
        AudioCodecConfig::Pcm { bit_depth: pcm_bit_depth },
        AudioCodecConfig::Mp3 { bitrate_kbps: mp3_bitrate },
    ]
    .into_iter()
    .map(|audio| {
        let label = export_audio_codec_label(&audio, localizer);
        let mut updated = preset.clone();
        if let Some(media) = updated.media_file_mut() {
            media.audio = audio;
        }
        MenuItem::new(label, export_preset_update_action(updated))
    })
    .collect()
}

fn export_resolution_label(resolution: Option<ExportResolution>, localizer: &Localizer) -> String {
    resolution
        .map(|resolution| format!("{} × {}", resolution.width, resolution.height))
        .unwrap_or_else(|| localizer.text("export-follow-sequence"))
}

fn export_resolution_items(preset: &ExportPreset, localizer: &Localizer) -> Vec<MenuItem> {
    [
        (localizer.text("export-follow-sequence"), None),
        (
            "1280 × 720".to_owned(),
            Some(ExportResolution { width: 1280, height: 720 }),
        ),
        (
            "1920 × 1080".to_owned(),
            Some(ExportResolution { width: 1920, height: 1080 }),
        ),
        (
            "UHD 3840 × 2160".to_owned(),
            Some(ExportResolution { width: 3840, height: 2160 }),
        ),
        (
            "DCI 4096 × 2160".to_owned(),
            Some(ExportResolution { width: 4096, height: 2160 }),
        ),
    ]
    .into_iter()
    .map(|(label, resolution)| {
        let mut updated = preset.clone();
        updated.resolution = resolution;
        MenuItem::new(label, export_preset_update_action(updated))
    })
    .collect()
}

fn export_frame_rate_label(frame_rate: ExportParameter<Rational>, localizer: &Localizer) -> String {
    match frame_rate {
        ExportParameter::FollowSequence => localizer.text("export-follow-sequence"),
        ExportParameter::Explicit(frame_rate) => frame_rate_label(frame_rate),
    }
}

fn export_frame_rate_items(preset: &ExportPreset, localizer: &Localizer) -> Vec<MenuItem> {
    std::iter::once(ExportParameter::FollowSequence)
        .chain(Rational::SEQUENCE_FRAME_RATES.into_iter().map(ExportParameter::Explicit))
        .map(|frame_rate| {
            let mut updated = preset.clone();
            updated.frame_rate = frame_rate;
            MenuItem::new(
                export_frame_rate_label(frame_rate, localizer),
                export_preset_update_action(updated),
            )
        })
        .collect()
}

fn export_bit_depth_label(
    bit_depth: ExportParameter<DeliveryBitDepth>,
    localizer: &Localizer,
) -> String {
    match bit_depth {
        ExportParameter::FollowSequence => localizer.text("export-follow-sequence"),
        ExportParameter::Explicit(DeliveryBitDepth::Eight) => {
            localizer.format_text("export-depth-value", "bits", "8")
        }
        ExportParameter::Explicit(DeliveryBitDepth::Ten) => {
            localizer.format_text("export-depth-value", "bits", "10")
        }
        ExportParameter::Explicit(DeliveryBitDepth::Twelve) => {
            localizer.format_text("export-depth-value", "bits", "12")
        }
    }
}

fn export_bit_depth_items(preset: &ExportPreset, localizer: &Localizer) -> Vec<MenuItem> {
    [
        ExportParameter::FollowSequence,
        ExportParameter::Explicit(DeliveryBitDepth::Eight),
        ExportParameter::Explicit(DeliveryBitDepth::Ten),
        ExportParameter::Explicit(DeliveryBitDepth::Twelve),
    ]
    .into_iter()
    .map(|bit_depth| {
        let mut updated = preset.clone();
        updated.video_signal.bit_depth = bit_depth;
        MenuItem::new(
            export_bit_depth_label(bit_depth, localizer),
            export_preset_update_action(updated),
        )
    })
    .collect()
}

fn export_video_range_label(range: ExportParameter<VideoRange>, localizer: &Localizer) -> String {
    match range {
        ExportParameter::FollowSequence => localizer.text("export-follow-sequence"),
        ExportParameter::Explicit(VideoRange::Full) => localizer.text("export-video-range-full"),
        ExportParameter::Explicit(VideoRange::Legal) => localizer.text("export-video-range-legal"),
    }
}

fn export_video_range_items(preset: &ExportPreset, localizer: &Localizer) -> Vec<MenuItem> {
    [
        ExportParameter::FollowSequence,
        ExportParameter::Explicit(VideoRange::Full),
        ExportParameter::Explicit(VideoRange::Legal),
    ]
    .into_iter()
    .map(|range| {
        let mut updated = preset.clone();
        updated.video_signal.range = range;
        MenuItem::new(
            export_video_range_label(range, localizer),
            export_preset_update_action(updated),
        )
    })
    .collect()
}

fn export_chroma_label(chroma: ExportChromaSampling) -> &'static str {
    match chroma {
        ExportChromaSampling::Yuv420 => "YUV 4:2:0",
        ExportChromaSampling::Yuv422 => "YUV 4:2:2",
        ExportChromaSampling::Yuv444 => "YUV 4:4:4",
        ExportChromaSampling::Rgb => "RGB",
    }
}

fn export_chroma_items(preset: &ExportPreset) -> Vec<MenuItem> {
    [
        ExportChromaSampling::Yuv420,
        ExportChromaSampling::Yuv422,
        ExportChromaSampling::Yuv444,
        ExportChromaSampling::Rgb,
    ]
    .into_iter()
    .map(|chroma| {
        let mut updated = preset.clone();
        updated.video_signal.chroma_sampling = chroma;
        MenuItem::new(
            export_chroma_label(chroma),
            export_preset_update_action(updated),
        )
    })
    .collect()
}

fn export_alpha_mode_label(alpha_mode: ExportAlphaMode, localizer: &Localizer) -> String {
    localizer.text(match alpha_mode {
        ExportAlphaMode::FlattenBlack => "export-alpha-flatten-black",
        ExportAlphaMode::Preserve => "export-alpha-preserve",
    })
}

fn export_alpha_mode_items(preset: &ExportPreset, localizer: &Localizer) -> Vec<MenuItem> {
    [ExportAlphaMode::FlattenBlack, ExportAlphaMode::Preserve]
        .into_iter()
        .map(|alpha_mode| {
            let mut updated = preset.clone();
            updated.alpha_mode = alpha_mode;
            MenuItem::new(
                export_alpha_mode_label(alpha_mode, localizer),
                export_preset_update_action(updated),
            )
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExportColorTargetMode {
    FollowSequence,
    RenderingView,
    Colorimetric,
}

fn export_color_target_mode(target: ExportColorTarget) -> ExportColorTargetMode {
    match target {
        ExportColorTarget::FollowSequence => ExportColorTargetMode::FollowSequence,
        ExportColorTarget::RenderingView(_) => ExportColorTargetMode::RenderingView,
        ExportColorTarget::Colorimetric(_) => ExportColorTargetMode::Colorimetric,
    }
}

fn export_color_target_mode_label(mode: ExportColorTargetMode, localizer: &Localizer) -> String {
    localizer.text(match mode {
        ExportColorTargetMode::FollowSequence => "export-color-follow-sequence",
        ExportColorTargetMode::RenderingView => "export-color-rendering-view",
        ExportColorTargetMode::Colorimetric => "export-color-colorimetric",
    })
}

fn export_color_target_label(target: ExportColorTarget, localizer: &Localizer) -> String {
    match target {
        ExportColorTarget::FollowSequence => {
            export_color_target_mode_label(ExportColorTargetMode::FollowSequence, localizer)
        }
        ExportColorTarget::RenderingView(color_space) => format!(
            "{} / {}",
            export_color_target_mode_label(ExportColorTargetMode::RenderingView, localizer),
            color_space_label(color_space)
        ),
        ExportColorTarget::Colorimetric(color_space) => format!(
            "{} / {}",
            export_color_target_mode_label(ExportColorTargetMode::Colorimetric, localizer),
            color_space_label(color_space)
        ),
    }
}

fn export_color_target_with_mode(
    target: ExportColorTarget,
    mode: ExportColorTargetMode,
) -> ExportColorTarget {
    match mode {
        ExportColorTargetMode::FollowSequence => ExportColorTarget::FollowSequence,
        ExportColorTargetMode::RenderingView => {
            let color_space = match target {
                ExportColorTarget::RenderingView(color_space)
                | ExportColorTarget::Colorimetric(color_space)
                    if color_space.is_display_referred() =>
                {
                    color_space
                }
                ExportColorTarget::FollowSequence
                | ExportColorTarget::RenderingView(_)
                | ExportColorTarget::Colorimetric(_) => ColorSpace::Rec709,
            };
            ExportColorTarget::RenderingView(color_space)
        }
        ExportColorTargetMode::Colorimetric => {
            let color_space = match target {
                ExportColorTarget::RenderingView(color_space)
                | ExportColorTarget::Colorimetric(color_space)
                    if is_explicit_export_color_space(color_space) =>
                {
                    color_space
                }
                ExportColorTarget::FollowSequence
                | ExportColorTarget::RenderingView(_)
                | ExportColorTarget::Colorimetric(_) => ColorSpace::Rec709,
            };
            ExportColorTarget::Colorimetric(color_space)
        }
    }
}

fn is_explicit_export_color_space(color_space: ColorSpace) -> bool {
    color_space.is_display_referred() || color_space.encoding().is_scene_log()
}

fn export_color_target_spaces(
    mode: ExportColorTargetMode,
    preset: &ExportPreset,
) -> Vec<ColorSpace> {
    ColorSpace::ALL
        .into_iter()
        .filter(|color_space| match mode {
            ExportColorTargetMode::FollowSequence => false,
            ExportColorTargetMode::RenderingView => color_space.is_display_referred(),
            ExportColorTargetMode::Colorimetric => {
                is_explicit_export_color_space(*color_space)
                    || (preset.image_sequence_format().is_some_and(|format| {
                        !matches!(
                            format,
                            ImageSequenceFormat::Png8 | ImageSequenceFormat::Png16
                        )
                    }) && color_space.is_scene_linear())
            }
        })
        .collect()
}

fn export_color_target_mode_items(preset: &ExportPreset, localizer: &Localizer) -> Vec<MenuItem> {
    [
        ExportColorTargetMode::FollowSequence,
        ExportColorTargetMode::RenderingView,
        ExportColorTargetMode::Colorimetric,
    ]
    .into_iter()
    .map(|mode| {
        let mut updated = preset.clone();
        updated.color_target = export_color_target_with_mode(updated.color_target, mode);
        MenuItem::new(
            export_color_target_mode_label(mode, localizer),
            export_preset_update_action(updated),
        )
    })
    .collect()
}

fn export_color_target_space_items(preset: &ExportPreset) -> Vec<MenuItem> {
    let mode = export_color_target_mode(preset.color_target);
    export_color_target_spaces(mode, preset)
        .into_iter()
        .map(|color_space| {
            let mut updated = preset.clone();
            updated.color_target = match mode {
                ExportColorTargetMode::FollowSequence => ExportColorTarget::FollowSequence,
                ExportColorTargetMode::RenderingView => {
                    ExportColorTarget::RenderingView(color_space)
                }
                ExportColorTargetMode::Colorimetric => ExportColorTarget::Colorimetric(color_space),
            };
            MenuItem::new(
                color_space_label(color_space),
                export_preset_update_action(updated),
            )
        })
        .collect()
}

fn export_with_rate_control(
    mut preset: ExportPreset,
    rate_control: VideoRateControl,
) -> ExportPreset {
    let Some(media) = preset.media_file_mut() else {
        return preset;
    };
    match &mut media.video {
        VideoCodecConfig::H264 { rate_control: current, .. }
        | VideoCodecConfig::Hevc { rate_control: current, .. }
        | VideoCodecConfig::Av1 { rate_control: current, .. } => *current = rate_control,
        VideoCodecConfig::ProRes { .. }
        | VideoCodecConfig::DnxHr { .. }
        | VideoCodecConfig::AvcIntra { .. }
        | VideoCodecConfig::Uncompressed { .. }
        | VideoCodecConfig::Gif { .. } => {}
    }
    preset
}

#[derive(Clone, Copy)]
enum ProfessionalMetadataField {
    Title,
    Issuer,
    Creator,
    Language,
}

fn export_professional_metadata_action(
    mut preset: ExportPreset,
    field: ProfessionalMetadataField,
    value: &str,
) -> Action {
    if let ExportArtifactEncoding::ProfessionalDelivery(delivery) = &mut preset.artifact {
        match field {
            ProfessionalMetadataField::Title => delivery.metadata.title = value.to_owned(),
            ProfessionalMetadataField::Issuer => delivery.metadata.issuer = value.to_owned(),
            ProfessionalMetadataField::Creator => delivery.metadata.creator = value.to_owned(),
            ProfessionalMetadataField::Language => delivery.metadata.language = value.to_owned(),
        }
    }
    export_preset_update_action(preset)
}

fn export_panel(model: &ExportPanelModel, localizer: &Localizer) -> PropertyPanel {
    let mut preset_label = model
        .presets
        .get(model.selected_preset_idx)
        .or_else(|| model.presets.first())
        .map(|option| option.label.clone())
        .unwrap_or_else(|| localizer.text("export-status-no-presets"));
    if model.preset_customized {
        preset_label.push_str(&localizer.text("export-preset-modified"));
    }
    let preset_items = model
        .presets
        .iter()
        .map(|option| {
            MenuItem::new(
                option.label.clone(),
                export_edit_draft_action(ExportDraftEdit::BuiltinPreset(option.id)),
            )
        })
        .collect::<Vec<_>>();
    let preset_dropdown = Dropdown::new(preset_label, preset_items).with_max_visible_items(6);
    let media = model.preset.media_file();
    let professional = model.preset.professional_delivery();
    let professional_container_label = professional.map(|delivery| match delivery.profile {
        ProfessionalDeliveryProfile::ImfAppProResRdd45_1080p25 => {
            localizer.text("export-container-imf")
        }
        ProfessionalDeliveryProfile::As11X9NabaHd720p5994 => "AS-11 X9 OP1a MXF".to_owned(),
        ProfessionalDeliveryProfile::SmpteDcp2kFlat24 => localizer.text("export-container-dcp"),
    });
    let professional_video_label = professional.map(|delivery| match delivery.profile {
        ProfessionalDeliveryProfile::ImfAppProResRdd45_1080p25 => {
            "ProRes 422 HQ / RDD 45".to_owned()
        }
        ProfessionalDeliveryProfile::As11X9NabaHd720p5994 => "AVC High 4:2:2 / AS-11 X9".to_owned(),
        ProfessionalDeliveryProfile::SmpteDcp2kFlat24 => {
            localizer.text("export-professional-dcp-video")
        }
    });
    let container_dropdown = Dropdown::new(
        media
            .map(|media| export_container_label(&media.container).to_owned())
            .or(professional_container_label)
            .unwrap_or_else(|| localizer.text("export-image-sequence-directory")),
        export_container_items(&model.preset),
    )
    .with_max_visible_items(6)
    .enabled(media.is_some() && professional.is_none());
    let video_codec_dropdown = Dropdown::new(
        media
            .map(|media| export_video_codec_label(&media.video).to_owned())
            .or(professional_video_label)
            .unwrap_or_else(|| {
                model
                    .preset
                    .image_sequence_format()
                    .map(|format| export_image_sequence_format_label(format, localizer))
                    .unwrap_or_else(|| localizer.text("export-no-video"))
            }),
        export_video_codec_items(&model.preset),
    )
    .with_max_visible_items(8)
    .enabled(media.is_some() && professional.is_none());
    let resolution_dropdown = Dropdown::new(
        export_resolution_label(model.preset.resolution, localizer),
        export_resolution_items(&model.preset, localizer),
    )
    .with_max_visible_items(5)
    .enabled(professional.is_none());
    let frame_rate_dropdown = Dropdown::new(
        export_frame_rate_label(model.preset.frame_rate, localizer),
        export_frame_rate_items(&model.preset, localizer),
    )
    .with_max_visible_items(8)
    .enabled(professional.is_none());
    let bit_depth_dropdown = Dropdown::new(
        export_bit_depth_label(model.preset.video_signal.bit_depth, localizer),
        export_bit_depth_items(&model.preset, localizer),
    )
    .with_max_visible_items(4)
    .enabled(media.is_some() && professional.is_none());
    let color_target_mode = export_color_target_mode(model.preset.color_target);
    let color_target_mode_dropdown = Dropdown::new(
        export_color_target_mode_label(color_target_mode, localizer),
        export_color_target_mode_items(&model.preset, localizer),
    )
    .with_max_visible_items(3)
    .enabled(professional.is_none());
    let color_target_space_label = match model.preset.color_target {
        ExportColorTarget::FollowSequence => localizer.text("export-follow-sequence-output"),
        ExportColorTarget::RenderingView(color_space)
        | ExportColorTarget::Colorimetric(color_space) => color_space_label(color_space).to_owned(),
    };
    let color_target_space_dropdown = Dropdown::new(
        color_target_space_label,
        export_color_target_space_items(&model.preset),
    )
    .with_max_visible_items(8)
    .enabled(professional.is_none() && color_target_mode != ExportColorTargetMode::FollowSequence);
    let video_range_dropdown = Dropdown::new(
        export_video_range_label(model.preset.video_signal.range, localizer),
        export_video_range_items(&model.preset, localizer),
    )
    .with_max_visible_items(3)
    .enabled(media.is_some() && professional.is_none());
    let chroma_dropdown = Dropdown::new(
        export_chroma_label(model.preset.video_signal.chroma_sampling),
        export_chroma_items(&model.preset),
    )
    .with_max_visible_items(4)
    .enabled(media.is_some() && professional.is_none());
    let alpha_dropdown = Dropdown::new(
        export_alpha_mode_label(model.preset.alpha_mode, localizer),
        export_alpha_mode_items(&model.preset, localizer),
    )
    .with_max_visible_items(2)
    .enabled(professional.is_none());
    let legalizer_preset = model.preset.clone();
    let legalizer_checkbox = Checkbox::new(
        localizer.text("export-legal-rgb-range"),
        model.preset.legalizer == SignalLegalizer::ClampRgb,
    )
    .enabled(
        professional.is_none()
            && !matches!(
                model.preset.artifact,
                mondrian_export::preset::ExportArtifactEncoding::AudioStems { .. }
            ),
    )
    .on_change(move |enabled| {
        let mut updated = legalizer_preset.clone();
        updated.legalizer = if enabled {
            SignalLegalizer::ClampRgb
        } else {
            SignalLegalizer::Off
        };
        export_preset_update_action(updated)
    });
    let audio_codec_dropdown = Dropdown::new(
        media
            .map(|media| export_audio_codec_label(&media.audio, localizer))
            .or_else(|| professional.map(|_| localizer.text("export-professional-pcm")))
            .unwrap_or_else(|| localizer.text("export-no-audio-image-sequence")),
        export_audio_codec_items(&model.preset, localizer),
    )
    .with_max_visible_items(4)
    .enabled(media.is_some() && professional.is_none());
    let metadata = professional.map(|delivery| delivery.metadata.clone());
    let metadata_enabled = metadata.is_some();
    let title_preset = model.preset.clone();
    let title_input = TextInput::new(localizer.text("export-delivery-title"))
        .with_text(metadata.as_ref().map(|value| value.title.clone()).unwrap_or_default())
        .enabled(metadata_enabled)
        .on_change(move |value| {
            export_professional_metadata_action(
                title_preset.clone(),
                ProfessionalMetadataField::Title,
                value,
            )
        });
    let issuer_preset = model.preset.clone();
    let issuer_input = TextInput::new(localizer.text("export-issuer"))
        .with_text(metadata.as_ref().map(|value| value.issuer.clone()).unwrap_or_default())
        .enabled(metadata_enabled)
        .on_change(move |value| {
            export_professional_metadata_action(
                issuer_preset.clone(),
                ProfessionalMetadataField::Issuer,
                value,
            )
        });
    let creator_preset = model.preset.clone();
    let creator_input = TextInput::new(localizer.text("export-creator-system"))
        .with_text(metadata.as_ref().map(|value| value.creator.clone()).unwrap_or_default())
        .enabled(metadata_enabled)
        .on_change(move |value| {
            export_professional_metadata_action(
                creator_preset.clone(),
                ProfessionalMetadataField::Creator,
                value,
            )
        });
    let language_preset = model.preset.clone();
    let language_input = TextInput::new(localizer.text("export-language"))
        .with_text(metadata.as_ref().map(|value| value.language.clone()).unwrap_or_default())
        .enabled(metadata_enabled)
        .on_change(move |value| {
            export_professional_metadata_action(
                language_preset.clone(),
                ProfessionalMetadataField::Language,
                value,
            )
        });

    let selected_sequence = model.selected_sequence();
    let sequence_label = selected_sequence
        .map(|sequence| sequence.name.clone())
        .unwrap_or_else(|| localizer.text("export-no-sequence"));
    let sequence_items = model
        .sequences
        .iter()
        .map(|sequence| {
            MenuItem::new(
                sequence.name.clone(),
                export_edit_draft_action(ExportDraftEdit::Sequence(Some(sequence.id))),
            )
        })
        .collect::<Vec<_>>();
    let sequence_dropdown =
        Dropdown::new(sequence_label, sequence_items).enabled(!model.sequences.is_empty());

    let range_dropdown = Dropdown::new(
        export_range_label(model.range, localizer),
        vec![
            MenuItem::new(
                export_range_label(TimelineExportRange::SequenceInOut, localizer),
                export_edit_draft_action(ExportDraftEdit::Range(
                    TimelineExportRange::SequenceInOut,
                )),
            ),
            MenuItem::new(
                export_range_label(TimelineExportRange::EntireSequence, localizer),
                export_edit_draft_action(ExportDraftEdit::Range(
                    TimelineExportRange::EntireSequence,
                )),
            ),
        ],
    )
    .enabled(model.can_select_range());
    let dynamic_hdr_dropdown = Dropdown::new(
        model.dynamic_hdr.intent_label.clone(),
        model
            .dynamic_hdr
            .intent_actions
            .iter()
            .map(|item| MenuItem::new(item.label.clone(), item.action.clone()))
            .collect(),
    )
    .with_max_visible_items(8)
    .enabled(!model.dynamic_hdr.intent_actions.is_empty());

    let selected_preset = model.selected_preset();
    let output_extension = selected_preset.map(export_preset_extension).unwrap_or("mp4").to_owned();
    let can_choose_output = model.can_choose_output();
    let output_browse = AppIcon::Folder
        .text_button_or_label(localizer.text("export-browse"))
        .on_click(app_shell_export_output_dialog_action(
            ExportOutputDialogPayload {
                default_file_name: export_default_file_name(selected_preset),
                extension: output_extension,
            },
        ))
        .enabled(can_choose_output);
    let output_input = TextInput::new(localizer.text("export-output-path"))
        .with_text(model.output_path.clone())
        .enabled(can_choose_output)
        .on_change(|text| export_edit_draft_action(ExportDraftEdit::OutputPath(text.to_owned())));
    let output_row = FlexContainer::row(vec![
        FlexChild::flex(Box::new(output_input), 1.0),
        FlexChild::fixed(Box::new(output_browse)),
    ])
    .with_gap(8.0);
    let enqueue_action = crate::app::ui_actions::export_enqueue_draft_action();
    let enqueue_button = AppIcon::Export
        .text_button_or_label(localizer.text("export-add-to-queue"))
        .enabled(model.can_enqueue())
        .on_click(enqueue_action);
    let ancillary_import = AppIcon::Folder
        .text_button_or_label(localizer.text("export-import-anc"))
        .on_click(crate::app::ui_actions::app_shell_import_export_ancillary_dialog_action());
    let ancillary_clear = AppIcon::Trash
        .text_button_or_label(localizer.text("export-remove"))
        .enabled(model.ancillary.is_some())
        .on_click(export_edit_draft_action(ExportDraftEdit::ClearAncillary));
    let ancillary_row = FlexContainer::row(vec![
        FlexChild::fixed(Box::new(ancillary_import)),
        FlexChild::fixed(Box::new(ancillary_clear)),
    ])
    .with_gap(current_theme().spacing.sm);
    let ancillary_source = model
        .ancillary
        .as_ref()
        .map(|item| item.path.display().to_string())
        .unwrap_or_else(|| localizer.text("export-anc-none"));
    let ancillary_range = model
        .ancillary
        .as_ref()
        .map(|item| {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("last", item.program.frame_count().saturating_sub(1) as i64);
            args.set("count", item.program.frame_count() as i64);
            args.set("start", item.program.source_start().to_string());
            localizer.format("export-anc-frame-range", Some(&args))
        })
        .unwrap_or_else(|| "—".to_owned());
    let ancillary_cadence = model
        .ancillary
        .as_ref()
        .map(|item| {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set(
                "rate",
                format!(
                    "{}/{}",
                    item.program.output_frame_rate().num,
                    item.program.output_frame_rate().den
                ),
            );
            args.set("packets", item.packet_count as i64);
            localizer.format("export-anc-cadence", Some(&args))
        })
        .unwrap_or_else(|| "—".to_owned());
    let ancillary_readiness = model.ancillary_error.clone().unwrap_or_else(|| {
        if let Some(source) =
            model.ancillary.as_ref().and_then(|item| item.program.caption_source())
        {
            let format = match source.source_format {
                mondrian_broadcast::CaptionSourceFormat::ScenaristSccV1 => {
                    localizer.text("export-anc-source-scc")
                }
                mondrian_broadcast::CaptionSourceFormat::RawCdpSt334_2_2015 => {
                    localizer.text("export-anc-source-cdp")
                }
            };
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("format", format);
            args.set("version", source.importer_version as i64);
            args.set("channels", format!("{:04b}", source.cea608_channels));
            args.set("services", format!("{:?}", source.cea708_services));
            localizer.format("export-anc-caption-readiness", Some(&args))
        } else if model.ancillary.is_some() {
            localizer.text("export-anc-structure-readiness")
        } else {
            localizer.text("export-anc-guidance")
        }
    });
    let pse_import = AppIcon::Folder
        .text_button_or_label(localizer.text("export-import-pse"))
        .on_click(crate::app::ui_actions::app_shell_import_export_pse_dialog_action());
    let pse_clear = AppIcon::Trash
        .text_button_or_label(localizer.text("export-remove"))
        .enabled(model.regulatory_pse.is_some())
        .on_click(export_edit_draft_action(
            ExportDraftEdit::ClearRegulatoryPse,
        ));
    let pse_row = FlexContainer::row(vec![
        FlexChild::fixed(Box::new(pse_import)),
        FlexChild::fixed(Box::new(pse_clear)),
    ])
    .with_gap(current_theme().spacing.sm);
    let pse_identity = model
        .regulatory_pse
        .as_ref()
        .map(|item| {
            format!(
                "{} / {}",
                item.provider.approval.provider_id, item.provider.approval.provider_version
            )
        })
        .unwrap_or_else(|| localizer.text("export-pse-none"));
    let pse_status = if model.regulatory_pse.is_some() {
        localizer.text("export-pse-configured")
    } else {
        localizer.text("export-pse-guidance")
    };
    let clear_terminal_button = AppIcon::Trash
        .text_button_or_label(localizer.text("export-clear-finished"))
        .enabled(model.can_clear_terminal_history)
        .on_click(export_clear_terminal_history_action());

    let sequence_summary = selected_sequence
        .map(|sequence| {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("video", sequence.video_clips as i64);
            args.set("audio", sequence.audio_clips as i64);
            localizer.format("export-sequence-summary", Some(&args))
        })
        .unwrap_or_else(|| localizer.text("export-no-exportable-sequence"));
    let status_text = model.readiness_status();

    let mut format_section = PropertySection::new(localizer.text("export-format"))
        .with_row(PropertyRow::new(
            localizer.text("export-container"),
            Box::new(container_dropdown),
        ))
        .with_row(PropertyRow::new(
            localizer.text("export-video-codec"),
            Box::new(video_codec_dropdown),
        ))
        .with_row(PropertyRow::new(
            localizer.text("export-resolution"),
            Box::new(resolution_dropdown),
        ))
        .with_row(PropertyRow::new(
            localizer.text("export-frame-rate"),
            Box::new(frame_rate_dropdown),
        ));
    if let Some(resolution) = model.preset.resolution {
        let width_preset = model.preset.clone();
        let width_input = NumberInput::new(
            resolution.width as i64,
            mondrian_timeline::SequenceSettings::MIN_WIDTH as i64,
            mondrian_timeline::SequenceSettings::MAX_WIDTH as i64,
        )
        .with_step(1)
        .on_change(move |width| {
            let mut updated = width_preset.clone();
            if let Some(resolution) = &mut updated.resolution {
                resolution.width = width as u32;
            }
            export_preset_update_action(updated)
        });
        let height_preset = model.preset.clone();
        let height_input = NumberInput::new(
            resolution.height as i64,
            mondrian_timeline::SequenceSettings::MIN_HEIGHT as i64,
            mondrian_timeline::SequenceSettings::MAX_HEIGHT as i64,
        )
        .with_step(1)
        .on_change(move |height| {
            let mut updated = height_preset.clone();
            if let Some(resolution) = &mut updated.resolution {
                resolution.height = height as u32;
            }
            export_preset_update_action(updated)
        });
        format_section = format_section
            .with_row(PropertyRow::new(
                localizer.text("export-width"),
                Box::new(width_input),
            ))
            .with_row(PropertyRow::new(
                localizer.text("export-height"),
                Box::new(height_input),
            ));
    }

    let signal_section = PropertySection::new(localizer.text("export-video-signal"))
        .with_row(PropertyRow::new(
            localizer.text("export-bit-depth"),
            Box::new(bit_depth_dropdown),
        ))
        .with_row(PropertyRow::new(
            localizer.text("export-range"),
            Box::new(video_range_dropdown),
        ))
        .with_row(PropertyRow::new(
            localizer.text("export-chroma"),
            Box::new(chroma_dropdown),
        ))
        .with_row(PropertyRow::new(
            localizer.text("export-alpha"),
            Box::new(alpha_dropdown),
        ));
    let color_section = PropertySection::new(localizer.text("export-color-output"))
        .with_row(PropertyRow::new(
            localizer.text("export-processing-mode"),
            Box::new(color_target_mode_dropdown),
        ))
        .with_row(PropertyRow::new(
            localizer.text("export-target-space"),
            Box::new(color_target_space_dropdown),
        ))
        .with_row(PropertyRow::new(
            localizer.text("export-legalizer"),
            Box::new(legalizer_checkbox),
        ));

    let mut encoding_section = PropertySection::new(localizer.text("export-encoding-parameters"));
    if let Some((rate_control, max_crf)) =
        media.and_then(|media| export_video_rate_control(&media.video))
    {
        let crf_preset = model.preset.clone();
        let crf_input = NumberInput::new(rate_control.crf as i64, 0, max_crf as i64)
            .with_step(1)
            .on_change(move |crf| {
                let mut updated = rate_control;
                updated.crf = crf as u8;
                export_preset_update_action(export_with_rate_control(crf_preset.clone(), updated))
            });
        let max_bitrate_preset = model.preset.clone();
        let max_bitrate_input = NumberInput::new(
            rate_control.max_bitrate_kbps.unwrap_or_default() as i64,
            0,
            2_000_000,
        )
        .with_step(100)
        .on_change(move |max_bitrate| {
            let mut updated = rate_control;
            let value = max_bitrate as u32;
            updated.max_bitrate_kbps = (value > 0).then_some(value);
            export_preset_update_action(export_with_rate_control(
                max_bitrate_preset.clone(),
                updated,
            ))
        });
        let buffer_preset = model.preset.clone();
        let buffer_input = NumberInput::new(
            rate_control.buffer_size_kbits.unwrap_or_default() as i64,
            0,
            4_000_000,
        )
        .with_step(100)
        .on_change(move |buffer_size| {
            let mut updated = rate_control;
            let value = buffer_size as u32;
            updated.buffer_size_kbits = (value > 0).then_some(value);
            export_preset_update_action(export_with_rate_control(buffer_preset.clone(), updated))
        });
        encoding_section = encoding_section
            .with_row(PropertyRow::new("CRF", Box::new(crf_input)))
            .with_row(PropertyRow::new(
                localizer.text("export-max-bitrate"),
                Box::new(max_bitrate_input),
            ))
            .with_row(PropertyRow::new(
                localizer.text("export-vbv-buffer"),
                Box::new(buffer_input),
            ));

        match media.map(|media| media.video_coding) {
            Some(VideoCodingStructure::H26xLongGop {
                keyframe_interval_seconds,
                max_b_frames,
                closed_gop,
                scene_cut,
            }) => {
                let keyframe_preset = model.preset.clone();
                let keyframe_input = NumberInput::new(keyframe_interval_seconds as i64, 1, 10)
                    .with_step(1)
                    .on_change(move |seconds| {
                        let mut updated = keyframe_preset.clone();
                        if let Some(media) = updated.media_file_mut()
                            && let VideoCodingStructure::H26xLongGop {
                                keyframe_interval_seconds,
                                ..
                            } = &mut media.video_coding
                        {
                            *keyframe_interval_seconds = seconds as u16;
                        }
                        export_preset_update_action(updated)
                    });
                let b_frame_preset = model.preset.clone();
                let b_frame_input = NumberInput::new(max_b_frames as i64, 0, 4)
                    .with_step(1)
                    .on_change(move |frames| {
                        let mut updated = b_frame_preset.clone();
                        if let Some(media) = updated.media_file_mut()
                            && let VideoCodingStructure::H26xLongGop { max_b_frames, .. } =
                                &mut media.video_coding
                        {
                            *max_b_frames = frames as u8;
                        }
                        export_preset_update_action(updated)
                    });
                let closed_preset = model.preset.clone();
                let closed_checkbox =
                    Checkbox::new(localizer.text("export-closed-gop"), closed_gop).on_change(
                        move |enabled| {
                            let mut updated = closed_preset.clone();
                            if let Some(media) = updated.media_file_mut()
                                && let VideoCodingStructure::H26xLongGop { closed_gop, .. } =
                                    &mut media.video_coding
                            {
                                *closed_gop = enabled;
                            }
                            export_preset_update_action(updated)
                        },
                    );
                let scene_cut_preset = model.preset.clone();
                let scene_cut_checkbox = Checkbox::new(
                    localizer.text("export-scene-cut-keyframes"),
                    scene_cut == VideoSceneCutPolicy::Adaptive,
                )
                .on_change(move |enabled| {
                    let mut updated = scene_cut_preset.clone();
                    if let Some(media) = updated.media_file_mut()
                        && let VideoCodingStructure::H26xLongGop { scene_cut, .. } =
                            &mut media.video_coding
                    {
                        *scene_cut = if enabled {
                            VideoSceneCutPolicy::Adaptive
                        } else {
                            VideoSceneCutPolicy::Disabled
                        };
                    }
                    export_preset_update_action(updated)
                });
                encoding_section = encoding_section
                    .with_row(PropertyRow::new(
                        localizer.text("export-keyframe-interval"),
                        Box::new(keyframe_input),
                    ))
                    .with_row(PropertyRow::new(
                        localizer.text("export-max-b-frames"),
                        Box::new(b_frame_input),
                    ))
                    .with_row(PropertyRow::new("GOP", Box::new(closed_checkbox)))
                    .with_row(PropertyRow::new(
                        localizer.text("export-scene-cut"),
                        Box::new(scene_cut_checkbox),
                    ));
            }
            Some(VideoCodingStructure::Av1RandomAccess {
                keyframe_interval_seconds,
                lookahead_frames,
            }) => {
                let keyframe_preset = model.preset.clone();
                let keyframe_input = NumberInput::new(keyframe_interval_seconds as i64, 1, 10)
                    .with_step(1)
                    .on_change(move |seconds| {
                        let mut updated = keyframe_preset.clone();
                        if let Some(media) = updated.media_file_mut()
                            && let VideoCodingStructure::Av1RandomAccess {
                                keyframe_interval_seconds,
                                ..
                            } = &mut media.video_coding
                        {
                            *keyframe_interval_seconds = seconds as u16;
                        }
                        export_preset_update_action(updated)
                    });
                let lookahead_preset = model.preset.clone();
                let lookahead_input = NumberInput::new(lookahead_frames as i64, 0, 120)
                    .with_step(1)
                    .on_change(move |frames| {
                        let mut updated = lookahead_preset.clone();
                        if let Some(media) = updated.media_file_mut()
                            && let VideoCodingStructure::Av1RandomAccess {
                                lookahead_frames, ..
                            } = &mut media.video_coding
                        {
                            *lookahead_frames = frames as u16;
                        }
                        export_preset_update_action(updated)
                    });
                encoding_section = encoding_section
                    .with_row(PropertyRow::new(
                        localizer.text("export-keyframe-interval"),
                        Box::new(keyframe_input),
                    ))
                    .with_row(PropertyRow::new(
                        localizer.text("export-lookahead-frames"),
                        Box::new(lookahead_input),
                    ));
            }
            Some(VideoCodingStructure::IntraOnly) | None => {}
        }
    } else if let Some(VideoCodecConfig::Gif { colors, dither }) =
        media.map(|media| media.video.clone())
    {
        let colors_preset = model.preset.clone();
        let colors_input =
            NumberInput::new(colors as i64, 2, 256).with_step(1).on_change(move |colors| {
                let mut updated = colors_preset.clone();
                if let Some(media) = updated.media_file_mut()
                    && let VideoCodecConfig::Gif { colors: current, .. } = &mut media.video
                {
                    *current = colors as u16;
                }
                export_preset_update_action(updated)
            });
        let dither_preset = model.preset.clone();
        let dither_checkbox = Checkbox::new(localizer.text("export-palette-dither"), dither)
            .on_change(move |enabled| {
                let mut updated = dither_preset.clone();
                if let Some(media) = updated.media_file_mut()
                    && let VideoCodecConfig::Gif { dither, .. } = &mut media.video
                {
                    *dither = enabled;
                }
                export_preset_update_action(updated)
            });
        encoding_section = encoding_section
            .with_row(PropertyRow::new(
                localizer.text("export-palette-colors"),
                Box::new(colors_input),
            ))
            .with_row(PropertyRow::new(
                localizer.text("export-dither"),
                Box::new(dither_checkbox),
            ));
    } else {
        encoding_section = encoding_section.with_row(PropertyRow::new(
            localizer.text("export-controls"),
            Box::new(Label::new(localizer.text("export-fixed-profile")).muted()),
        ));
    }

    let mut audio_section =
        PropertySection::new(localizer.text("export-audio")).with_row(PropertyRow::new(
            localizer.text("export-codec"),
            Box::new(audio_codec_dropdown),
        ));
    match media.map(|media| media.audio.clone()) {
        None | Some(AudioCodecConfig::Disabled) => {}
        Some(AudioCodecConfig::Aac { bitrate_kbps })
        | Some(AudioCodecConfig::Mp3 { bitrate_kbps }) => {
            let bitrate_preset = model.preset.clone();
            let bitrate_input = NumberInput::new(bitrate_kbps as i64, 1, 1_536)
                .with_step(8)
                .on_change(move |bitrate| {
                    let mut updated = bitrate_preset.clone();
                    if let Some(media) = updated.media_file_mut() {
                        match &mut media.audio {
                            AudioCodecConfig::Aac { bitrate_kbps }
                            | AudioCodecConfig::Mp3 { bitrate_kbps } => {
                                *bitrate_kbps = bitrate as u32;
                            }
                            AudioCodecConfig::Disabled | AudioCodecConfig::Pcm { .. } => {}
                        }
                    }
                    export_preset_update_action(updated)
                });
            audio_section = audio_section.with_row(PropertyRow::new(
                localizer.text("export-audio-bitrate"),
                Box::new(bitrate_input),
            ));
        }
        Some(AudioCodecConfig::Pcm { bit_depth }) => {
            let items = [16u8, 24, 32]
                .into_iter()
                .map(|candidate| {
                    let mut updated = model.preset.clone();
                    if let Some(media) = updated.media_file_mut() {
                        media.audio = AudioCodecConfig::Pcm { bit_depth: candidate };
                    }
                    MenuItem::new(
                        localizer.format_text(
                            "export-integer-depth",
                            "bits",
                            &candidate.to_string(),
                        ),
                        export_preset_update_action(updated),
                    )
                })
                .collect();
            audio_section = audio_section.with_row(PropertyRow::new(
                localizer.text("export-sample-depth"),
                Box::new(
                    Dropdown::new(
                        localizer.format_text(
                            "export-integer-depth",
                            "bits",
                            &bit_depth.to_string(),
                        ),
                        items,
                    )
                    .with_max_visible_items(3),
                ),
            ));
        }
    }

    let mut queue_section = PropertySection::new(localizer.text("export-queue"));
    if model.jobs.is_empty() {
        queue_section = queue_section.with_row(PropertyRow::new(
            localizer.text("export-jobs"),
            Box::new(Label::new(localizer.text("export-no-jobs")).muted()),
        ));
    } else {
        for job in &model.jobs {
            queue_section = queue_section.with_row(export_job_row(job, localizer));
        }
        queue_section =
            queue_section.with_row(PropertyRow::new("", Box::new(clear_terminal_button)));
    }

    PropertyPanel::new(localizer.text("panel-export"))
        .with_subtitle({
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("count", model.queue_count as i64);
            localizer.format("export-queued-jobs", Some(&args))
        })
        .with_section(
            PropertySection::new(localizer.text("export-preset"))
                .with_row(PropertyRow::new(
                    localizer.text("export-preset"),
                    Box::new(preset_dropdown),
                ))
                .with_row(
                    PropertyRow::new(
                        localizer.text("export-details"),
                        Box::new(
                            Label::new(export_preset_summary(selected_preset, localizer))
                                .muted()
                                .wrapped(),
                        ),
                    )
                    .with_height(72.0),
                ),
        )
        .with_section(format_section)
        .with_section(
            PropertySection::new(localizer.text("export-delivery-metadata"))
                .with_row(PropertyRow::new(
                    localizer.text("export-title"),
                    Box::new(title_input),
                ))
                .with_row(PropertyRow::new(
                    localizer.text("export-issuer"),
                    Box::new(issuer_input),
                ))
                .with_row(PropertyRow::new(
                    localizer.text("export-creator"),
                    Box::new(creator_input),
                ))
                .with_row(PropertyRow::new(
                    localizer.text("export-language-short"),
                    Box::new(language_input),
                )),
        )
        .with_section(color_section)
        .with_section(signal_section)
        .with_section(encoding_section)
        .with_section(audio_section)
        .with_section(
            PropertySection::new(localizer.text("export-broadcast-anc"))
                .with_row(PropertyRow::new(
                    localizer.text("export-select"),
                    Box::new(ancillary_row),
                ))
                .with_row(
                    PropertyRow::new(
                        localizer.text("export-source"),
                        Box::new(Label::new(ancillary_source).muted().wrapped()),
                    )
                    .with_height(current_theme().spacing.interact_height * 2.0),
                )
                .with_row(
                    PropertyRow::new(
                        localizer.text("export-frame-range"),
                        Box::new(Label::new(ancillary_range).muted().wrapped()),
                    )
                    .with_height(current_theme().spacing.interact_height * 2.0),
                )
                .with_row(PropertyRow::new(
                    localizer.text("export-frame-rate-packets"),
                    Box::new(Label::new(ancillary_cadence).muted()),
                ))
                .with_row(
                    PropertyRow::new(
                        localizer.text("export-qualification"),
                        Box::new(Label::new(ancillary_readiness).muted().wrapped()),
                    )
                    .with_height(current_theme().spacing.interact_height * 5.0),
                ),
        )
        .with_section(
            PropertySection::new(localizer.text("export-regulatory-pse"))
                .with_row(PropertyRow::new(
                    localizer.text("export-select"),
                    Box::new(pse_row),
                ))
                .with_row(
                    PropertyRow::new(
                        localizer.text("export-analyzer"),
                        Box::new(Label::new(pse_identity).muted().wrapped()),
                    )
                    .with_height(current_theme().spacing.interact_height * 2.0),
                )
                .with_row(
                    PropertyRow::new(
                        localizer.text("export-status"),
                        Box::new(Label::new(pse_status).muted().wrapped()),
                    )
                    .with_height(current_theme().spacing.interact_height * 3.0),
                ),
        )
        .with_section(
            PropertySection::new(localizer.text("export-dynamic-hdr-delivery"))
                .with_row(PropertyRow::new(
                    localizer.text("export-intent"),
                    Box::new(dynamic_hdr_dropdown),
                ))
                .with_row(PropertyRow::new(
                    "Program",
                    Box::new(
                        Label::new({
                            let mut args = fluent_bundle::FluentArgs::new();
                            args.set("count", model.dynamic_hdr.program_count as i64);
                            localizer.format("export-hdr-program-count", Some(&args))
                        })
                        .muted(),
                    ),
                ))
                .with_row(
                    PropertyRow::new(
                        localizer.text("export-qualification-status"),
                        Box::new(Label::new(model.dynamic_hdr.readiness.clone()).muted().wrapped()),
                    )
                    .with_height(58.0),
                ),
        )
        .with_section(
            PropertySection::new(localizer.text("export-input"))
                .with_row(PropertyRow::new(
                    localizer.text("export-sequence"),
                    Box::new(sequence_dropdown),
                ))
                .with_row(PropertyRow::new(
                    localizer.text("export-summary"),
                    Box::new(Label::new(sequence_summary).muted()),
                ))
                .with_row(PropertyRow::new(
                    localizer.text("export-range"),
                    Box::new(range_dropdown),
                )),
        )
        .with_section(
            PropertySection::new(localizer.text("export-output"))
                .with_row(PropertyRow::new(
                    localizer.text("export-path"),
                    Box::new(output_row),
                ))
                .with_row(
                    PropertyRow::new(
                        localizer.text("export-status"),
                        Box::new(Label::new(status_text).muted().wrapped()),
                    )
                    .with_content_height(),
                )
                .with_row(PropertyRow::new("", Box::new(enqueue_button))),
        )
        .with_section(queue_section)
}

fn export_job_row(job: &ExportJobModel, localizer: &Localizer) -> PropertyRow {
    let mut summary_children = vec![
        FlexChild::fixed(Box::new(
            Label::new(job.title.clone()).wrapped().with_padding(0.0, 0.0),
        )),
        FlexChild::fixed(Box::new(
            Label::new(format!("{} / {}%", job.status, job.progress_percent))
                .muted()
                .wrapped()
                .with_padding(0.0, 0.0),
        )),
    ];
    if let Some(color_diagnostics) = &job.color_diagnostics {
        summary_children.push(FlexChild::fixed(Box::new(
            Label::new(color_diagnostics.clone()).muted().wrapped().with_padding(0.0, 0.0),
        )));
    }
    if let Some(broadcast_qc) = &job.broadcast_qc {
        summary_children.push(FlexChild::fixed(Box::new(
            Label::new(broadcast_qc.clone()).muted().wrapped().with_padding(0.0, 0.0),
        )));
    }
    if job.can_cancel {
        let cancel = AppIcon::Trash
            .text_button_or_label(localizer.text("export-cancel"))
            .on_click(export_cancel_action(job.id));
        summary_children.insert(2, FlexChild::fixed(Box::new(cancel)));
    }
    let summary = FlexContainer::column(summary_children).with_gap(4.0);
    PropertyRow::new(localizer.text("export-job"), Box::new(summary)).with_content_height()
}

fn export_job_broadcast_qc_label(
    report: Option<&mondrian_broadcast::BroadcastQcReport>,
    localizer: &Localizer,
) -> Option<String> {
    use mondrian_broadcast::BroadcastQcVerdict;
    let report = report?;
    let coverage = match (report.first_frame, report.last_frame) {
        (Some(first), Some(last)) => format!("{first}..={last}"),
        _ => localizer.text("export-diagnostic-none"),
    };
    let verdict = localizer.text(match report.verdict {
        BroadcastQcVerdict::Pass => "export-diagnostic-pass",
        BroadcastQcVerdict::Warn => "export-diagnostic-warn",
        BroadcastQcVerdict::Fail => "export-diagnostic-fail",
        BroadcastQcVerdict::Incomplete => "export-diagnostic-incomplete",
    });
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("profile", report.profile_id.as_str());
    args.set("edition", report.profile_edition.as_str());
    args.set("verdict", verdict);
    args.set("coverage", coverage);
    args.set("frames", report.analyzed_frames.to_string());
    args.set("findings", report.finding_count.to_string());
    args.set("retained", report.findings.len().to_string());
    args.set("overflow", report.overflow_count.to_string());
    args.set("obligations", report.obligations.len().to_string());
    args.set(
        "complete",
        localizer.text(if report.complete {
            "export-diagnostic-complete"
        } else {
            "export-diagnostic-incomplete"
        }),
    );
    Some(localizer.format("export-broadcast-qc-summary", Some(&args)))
}

fn export_job_color_diagnostics_label(
    diagnostics: ExportJobColorDiagnostics,
    localizer: &Localizer,
) -> Option<String> {
    let report = diagnostics.health_report("export-panel")?;
    let summary = report.summary;
    let asset_issue_tags = color_issue_aggregate_tags(&summary.asset_issue_summary);
    let mut asset_args = fluent_bundle::FluentArgs::new();
    asset_args.set("count", summary.asset_issue_summary.diagnostics.to_string());
    asset_args.set(
        "issues",
        if asset_issue_tags.is_empty() {
            localizer.text("export-diagnostic-none")
        } else {
            asset_issue_tags.join(" ")
        },
    );
    let asset_issue_segment = localizer.format("export-color-assets-summary", Some(&asset_args));
    let root_causes = if report.root_causes.is_empty() {
        localizer.text("export-diagnostic-none")
    } else {
        report
            .root_causes
            .iter()
            .map(|root| {
                if root.severity == ExportColorHealthSeverity::Warn {
                    let mut args = fluent_bundle::FluentArgs::new();
                    args.set("code", root.code);
                    localizer.format("export-diagnostic-warning-code", Some(&args))
                } else {
                    root.code.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    };
    let actions = if report.actions.is_empty() {
        localizer.text("export-diagnostic-none")
    } else {
        report.actions.iter().map(|action| action.code).collect::<Vec<_>>().join(" ")
    };
    let verdict = localizer.text(match report.verdict {
        mondrian_export::queue::ExportColorHealthVerdict::Pass => "export-diagnostic-pass",
        mondrian_export::queue::ExportColorHealthVerdict::Warn => "export-diagnostic-warn",
        mondrian_export::queue::ExportColorHealthVerdict::Fail => "export-diagnostic-fail",
    });
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("verdict", verdict);
    args.set("assets", asset_issue_segment);
    args.set("causes", root_causes);
    args.set("actions", actions);
    args.set("frames", summary.diagnosed_frames.to_string());
    args.set("metadata", summary.detected_metadata.to_string());
    args.set("overrides", summary.override_count.to_string());
    args.set("policy", summary.policy_assumptions.to_string());
    args.set("data", summary.data_textures.to_string());
    args.set("rejected", summary.policy_rejections.to_string());
    args.set("checks", report.checks.len().to_string());
    args.set("cpu_in", summary.cpu_input_stages.to_string());
    args.set("cpu_out", summary.cpu_output_stages.to_string());
    args.set("gpu", summary.gpu_color_stages.to_string());
    args.set("blockers", summary.gpu_blockers.to_string());
    args.set("transfer", summary.transfer_stages.to_string());
    args.set(
        "shader",
        summary.gpu_blocker_breakdown.shader_module_not_prepared.to_string(),
    );
    args.set(
        "resource",
        summary.gpu_blocker_breakdown.ocio_resource_bind_group_not_prepared.to_string(),
    );
    args.set(
        "wrapper",
        summary.gpu_blocker_breakdown.fullscreen_wrapper_not_prepared.to_string(),
    );
    args.set(
        "pipeline",
        summary.gpu_blocker_breakdown.render_pipeline_not_prepared.to_string(),
    );
    args.set("float", summary.float_linear_composites.to_string());
    args.set("legacy", summary.legacy_rgba8_composites.to_string());
    args.set("reasons", summary.legacy_reason_total.to_string());
    Some(localizer.format("export-color-health-summary", Some(&args)))
}

fn color_issue_summary_tags(summary: &VideoColorDiagnosticIssueSummary) -> Vec<String> {
    let mut tags = Vec::new();
    push_issue_metric(&mut tags, "missing-cicp", summary.missing_cicp_tags);
    push_issue_metric(&mut tags, "unsupported-cicp", summary.unsupported_cicp_tags);
    push_issue_metric(&mut tags, "decoder", summary.decoder_unavailable);
    push_issue_metric(&mut tags, "partial-cicp", summary.partial_cicp_tags);
    push_issue_metric(
        &mut tags,
        "hint-conflict",
        summary.metadata_hint_overrides_cicp_tags,
    );
    push_issue_metric(&mut tags, "multi-hint", summary.multiple_metadata_hints);
    push_issue_metric(&mut tags, "ignored-hints", summary.ignored_metadata_hints);
    push_issue_metric(&mut tags, "metadata-hints", summary.metadata_hint_count);
    push_issue_metric(&mut tags, "hdr", summary.hdr_side_data_count);
    if summary.has_raw_cicp_metadata {
        tags.push("raw-cicp".to_owned());
    }
    if summary.has_icc_profile {
        tags.push("icc".to_owned());
    }
    tags
}

fn color_issue_aggregate_tags(summary: &VideoColorDiagnosticIssueAggregate) -> Vec<String> {
    let mut tags = Vec::new();
    push_issue_metric(&mut tags, "warn", summary.diagnostics_with_warnings);
    push_issue_metric(&mut tags, "missing-cicp", summary.missing_cicp_tags);
    push_issue_metric(&mut tags, "unsupported-cicp", summary.unsupported_cicp_tags);
    push_issue_metric(&mut tags, "decoder", summary.decoder_unavailable);
    push_issue_metric(
        &mut tags,
        "hint-conflict",
        summary.metadata_hint_overrides_cicp_tags,
    );
    push_issue_metric(&mut tags, "multi-hint", summary.multiple_metadata_hints);
    push_issue_metric(&mut tags, "partial-cicp", summary.partial_cicp_tags);
    push_issue_metric(&mut tags, "hdr", summary.hdr_side_data_count);
    tags
}

fn push_issue_metric(tags: &mut Vec<String>, label: &str, value: u64) {
    if value > 0 {
        tags.push(format!("{label} {value}"));
    }
}

fn export_default_file_name(preset: Option<&ExportPreset>) -> String {
    format!(
        "mondrian-export.{}",
        preset.map(export_preset_extension).unwrap_or("mp4")
    )
}

fn export_preset_summary(preset: Option<&ExportPreset>, localizer: &Localizer) -> String {
    let Some(preset) = preset else {
        return localizer.text("export-status-no-presets");
    };
    let resolution = preset
        .resolution
        .as_ref()
        .map(|resolution| format!("{}x{}", resolution.width, resolution.height))
        .unwrap_or_else(|| localizer.text("export-follow-sequence"));
    if let Some(delivery) = preset.professional_delivery() {
        let (profile, layout, essence) = match delivery.profile {
            ProfessionalDeliveryProfile::ImfAppProResRdd45_1080p25 => (
                "IMF RDD 45",
                localizer.text("export-directory-package"),
                localizer.text("export-essence-prores"),
            ),
            ProfessionalDeliveryProfile::As11X9NabaHd720p5994 => (
                "AMWA AS-11 X9",
                localizer.text("export-op1a-mxf-file"),
                localizer.text("export-essence-avc"),
            ),
            ProfessionalDeliveryProfile::SmpteDcp2kFlat24 => (
                "SMPTE DCP 2K Flat",
                localizer.text("export-directory-package"),
                localizer.text("export-essence-jpeg2000"),
            ),
        };
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("resolution", resolution);
        args.set("profile", profile);
        args.set("essence", essence);
        args.set(
            "frame_rate",
            export_frame_rate_label(preset.frame_rate, localizer),
        );
        args.set("layout", layout);
        args.set("extension", export_preset_extension(preset));
        return localizer.format("export-summary-professional", Some(&args));
    }
    if matches!(&preset.artifact, ExportArtifactEncoding::AudioStems { .. }) {
        return localizer.text("export-summary-audio-stems");
    }
    let Some(media) = preset.media_file() else {
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("resolution", resolution);
        args.set(
            "format",
            preset
                .image_sequence_format()
                .map(|format| export_image_sequence_format_label(format, localizer))
                .unwrap_or_else(|| localizer.text("export-image-sequence-directory")),
        );
        args.set(
            "alpha",
            export_alpha_mode_label(preset.alpha_mode, localizer),
        );
        args.set(
            "color",
            export_color_target_label(preset.color_target, localizer),
        );
        args.set(
            "frame_rate",
            export_frame_rate_label(preset.frame_rate, localizer),
        );
        args.set("extension", export_preset_extension(preset));
        return localizer.format("export-summary-image-sequence", Some(&args));
    };
    let bitrate = match &media.video {
        VideoCodecConfig::H264 { rate_control, .. } => {
            export_rate_control_label(*rate_control, localizer)
        }
        VideoCodecConfig::Hevc { rate_control, .. } => {
            export_rate_control_label(*rate_control, localizer)
        }
        VideoCodecConfig::Av1 { rate_control, .. } => {
            export_rate_control_label(*rate_control, localizer)
        }
        VideoCodecConfig::ProRes { .. }
        | VideoCodecConfig::DnxHr { .. }
        | VideoCodecConfig::AvcIntra { .. }
        | VideoCodecConfig::Uncompressed { .. } => localizer.text("export-fixed-profile-class"),
        VideoCodecConfig::Gif { colors, dither } => {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("colors", *colors as i64);
            args.set(
                "dither",
                localizer.text(if *dither { "export-on" } else { "export-off" }),
            );
            localizer.format("export-gif-rate-control", Some(&args))
        }
    };
    let audio = match media.audio {
        AudioCodecConfig::Disabled => localizer.text("export-no-audio"),
        AudioCodecConfig::Aac { bitrate_kbps } => format!("AAC {bitrate_kbps} kbps"),
        AudioCodecConfig::Pcm { bit_depth } => {
            localizer.format_text("export-pcm-depth", "bits", &bit_depth.to_string())
        }
        AudioCodecConfig::Mp3 { bitrate_kbps } => format!("MP3 {bitrate_kbps} kbps"),
    };
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("resolution", resolution);
    args.set("codec", export_video_codec_label(&media.video));
    args.set("bitrate", bitrate);
    args.set(
        "color",
        export_color_target_label(preset.color_target, localizer),
    );
    args.set(
        "bit_depth",
        export_bit_depth_label(preset.video_signal.bit_depth, localizer),
    );
    args.set(
        "range",
        export_video_range_label(preset.video_signal.range, localizer),
    );
    args.set(
        "chroma",
        export_chroma_label(preset.video_signal.chroma_sampling),
    );
    args.set(
        "alpha",
        export_alpha_mode_label(preset.alpha_mode, localizer),
    );
    args.set("audio", audio);
    args.set("extension", export_preset_extension(preset));
    localizer.format("export-summary-media", Some(&args))
}

fn export_rate_control_label(
    rate_control: mondrian_export::preset::VideoRateControl,
    localizer: &Localizer,
) -> String {
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("crf", rate_control.crf as i64);
    match rate_control.max_bitrate_kbps {
        Some(max_bitrate) => {
            args.set("max", max_bitrate as i64);
            localizer.format("export-rate-control-max", Some(&args))
        }
        None => localizer.format("export-rate-control", Some(&args)),
    }
}

fn export_range_label(range: TimelineExportRange, localizer: &Localizer) -> String {
    localizer.text(match range {
        TimelineExportRange::SequenceInOut => "export-range-in-out",
        TimelineExportRange::EntireSequence => "export-range-entire",
        TimelineExportRange::WorkArea { .. } => "export-range-work-area",
    })
}

fn export_job_title(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| path.display().to_string())
}

fn export_job_status_label(
    status: &JobStatus,
    progress: ExportProgress,
    localizer: &Localizer,
) -> String {
    match status {
        JobStatus::Pending => localizer.text("export-job-pending"),
        JobStatus::Running { phase } => match progress.detail {
            ExportProgressDetail::Frames { completed, total }
                if *phase == ExportProgressPhase::Rendering =>
            {
                let mut args = fluent_bundle::FluentArgs::new();
                args.set("completed", completed as i64);
                args.set("total", total as i64);
                localizer.format("export-job-rendering-progress", Some(&args))
            }
            _ => localizer.text(export_progress_phase_message_id(*phase)),
        },
        JobStatus::Cancelling { .. } => localizer.text("export-job-cancelling"),
        JobStatus::Completed => localizer.text("export-job-completed"),
        JobStatus::Failed(failure) => {
            localizer.format_text("export-job-failed", "detail", &failure.detail)
        }
        JobStatus::Cancelled => localizer.text("export-job-cancelled"),
    }
}

#[cfg(test)]
fn demo_panel_action(name: &str) -> Action {
    Action::Custom {
        namespace: "ui.demo_panel".into(),
        name: name.into(),
        payload: serde_json::Value::Null,
    }
}

mod property_panels;
use property_panels::*;

#[cfg(test)]
mod tests;
