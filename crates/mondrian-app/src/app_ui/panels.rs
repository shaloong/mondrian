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
use mondrian_media::{AudioStreamInfo, VideoColorDiagnosticIssueSummary};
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
use mondrian_ui_layout::AlignItems;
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
    TimelineEditCommand, TimelineFileDrop, TimelineInOutPoint,
    TimelinePrecisionEdit as WidgetTimelinePrecisionEdit, TimelineSeek,
    TimelineSeekSource as WidgetTimelineSeekSource, TimelineTool, TimelineToolbarIconSlot,
    TimelineTrack, TimelineTrackControl, TimelineTrackControlIconSlot, TimelineTrackMove,
    TimelineTrackRef, TimelineTransition, TimelineTransitionRef, TimelineTransitionResize,
    TimelineTrimEdge, TimelineView, ValueEdit, VideoScopesSettings, VideoScopesSurface,
    VideoScopesTextureSet, ViewerCanvasBackground, ViewerClipTransform, ViewerClipTransformEdit,
    ViewerComparisonLayout, ViewerComparisonReference, ViewerControl, ViewerFrameContent,
    ViewerPowerWindow, ViewerPowerWindowBezierPoint, ViewerPowerWindowShape, ViewerStatusTone,
    ViewerSurface, WaveformDisplay,
};

use super::mask_editor::{MaskEditorAction, MaskEditorEdit, MaskEditorSettings, MaskEditorTarget};
use crate::app::exporting::{builtin_export_presets, export_preset_extension};
use crate::app::paint_authoring::repair::{RepairSettings, RepairTarget};
use crate::app::preview_unavailability::{PreviewUnavailability, PreviewUnavailabilityDisposition};
use crate::app::product_action::{
    AssetTargetPayload, GradeAddEffectPayload, GradeCreateDefinitionPayload, GradeProductAction,
    ProductAction, TimelineEditScope, TimelinePrecisionEdit, TimelinePrecisionEditPayload,
    TimelineProductAction, ViewerProductAction, ViewerSourceCommand, ViewerSourceControlPayload,
    ViewerSourceScrubPhase,
};
use crate::app::proxy_generation::ProxyGenerationPresentation;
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
    timeline_set_selected_clips_enabled_action, timeline_slide_selected_clips_action,
    timeline_slip_selected_clips_action, timeline_trim_clips_action,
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
use crate::app_ui::shortcuts::{self, AppUiShortcutOverride};
use crate::app_ui::workspace_layout::{
    visible_tabs_for_panel as visible_tabs_for_slot, AppUiWorkspaceLayout,
};

/// Supplies already-decoded thumbnails for asset-grid cards.
///
/// Implementations may cache, schedule background work, or return `None` while
/// a thumbnail is unavailable. The panel adapter stays read-only and never
/// decodes media directly.
pub trait AssetThumbnailSource {
    /// Retire observations outside the current asset-browser folder.
    fn reconcile_file_sources(
        &self,
        _assets: &[crate::app::thumbnail_service::AssetSourceDemand<'_>],
    ) {
    }

    /// Latest background file observation. Unknown is not an online claim.
    fn source_status(
        &self,
        _asset: &AssetRecord,
    ) -> crate::app::thumbnail_service::AssetFileStatus {
        crate::app::thumbnail_service::AssetFileStatus::Unobserved
    }

    /// Last exact proxy readiness observation for the visible media source.
    fn proxy_status(
        &self,
        _asset: &AssetRecord,
    ) -> crate::app::thumbnail_service::AssetProxyStatus {
        crate::app::thumbnail_service::AssetProxyStatus::NotRequested
    }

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

    /// Native occurrence on the current accepted picture, if this source tracks it.
    fn presented_native_effect_frame(
        &self,
        _state: &AppState,
        _occurrence: mondrian_effects::EffectProcessorOccurrenceId,
    ) -> Option<crate::openfx_host::OpenFxNativeFrameIdentity> {
        None
    }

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
    pub(super) extensions: super::extensions::DockViews,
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
            LayerCurveChannel::default(),
        )
    }

    /// Build panel labels for one UI locale snapshot without changing author data.
    pub(crate) fn from_app_state_with_asset_folder_thumbnails_preview_and_locale(
        state: &AppState,
        asset_folder_id: Option<&str>,
        thumbnails: Option<&dyn AssetThumbnailSource>,
        preview: Option<&dyn ViewerPreviewSource>,
        localizer: Option<&Localizer>,
        layer_curve_channel: LayerCurveChannel,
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
            extensions: super::extensions::DockViews::project(state, inspector_localizer),
            assets: AssetGridModel::from_asset_library_in_folder_with_thumbnails_and_locale(
                state.asset_library(),
                asset_folder_id,
                thumbnails,
                AssetProxyProjection::State(state),
                Some(&input_pipeline),
                localizer,
            ),
            effects: PanelListModel::from_app_effect_registry_with_localizer(state, localizer),
            viewer,
            scopes,
            timeline: TimelinePanelModel::from_app_state_with_preview(state, preview),
            inspector: InspectorPanelModel::from_app_state_with_layer_curve(
                state,
                inspector_localizer,
                layer_curve_channel,
            ),
            mixer: AudioMixerPanelModel::from_app_state(state, inspector_localizer),
            export: ExportPanelModel::from_app_state_with_localizer(state, inspector_localizer),
            node_graph: NodeGraphPanelModel::from_app_state_with_localizer(
                state,
                inspector_localizer,
            ),
        };
        super::extensions::append(
            &mut models.assets.context_menu_items,
            super::extensions::Slot::Assets,
            state,
            models.locale,
        );
        models.inspector.refresh_parameter_presentation(state, preview, |_| {});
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
            extensions: Default::default(),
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
        if let PanelKind::Extension(id) = kind {
            return self.extensions.title(id);
        }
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
                PanelKind::Extension(_) => unreachable!("built-in titles only"),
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
    empty_state_copy: [String; 2],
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
    rename_label: String,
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
            rename_label: "Rename".to_owned(),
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
            AssetProxyProjection::Intent(proxy_mode_assets),
            input_pipeline,
            None,
        )
    }

    fn from_asset_library_in_folder_with_thumbnails_and_locale(
        library: Option<&AssetLibrary>,
        current_folder_id: Option<&str>,
        thumbnails: Option<&dyn AssetThumbnailSource>,
        proxy: AssetProxyProjection<'_>,
        input_pipeline: Option<&AppShellInputColorPipelineDiagnostics>,
        localizer: Option<&Localizer>,
    ) -> Self {
        let colors = current_theme().colors.clone();
        let title = asset_text(localizer, "panel-assets", "Assets");
        let library_label = asset_text(localizer, "asset-library", "项目素材库");
        let search = asset_text(localizer, "asset-search", "搜索素材");
        let rename_label = asset_text(localizer, "asset-rename", "Rename");
        let selection_delete_label =
            asset_text(localizer, "asset-delete-selected", "Delete selected");
        let empty_state_copy = [
            asset_text(localizer, "asset-empty-title", "双击导入素材"),
            asset_text(localizer, "asset-empty-description", "或将文件拖到这里"),
            asset_text(localizer, "asset-no-results-title", "没有匹配的素材"),
            asset_text(
                localizer,
                "asset-no-results-description",
                "换个关键词或清空搜索条件",
            ),
        ];
        let Some(library) = library else {
            if let Some(source) = thumbnails {
                source.reconcile_file_sources(&[]);
            }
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
            .with_context_action_labels(rename_label, selection_delete_label)
            .with_empty_state_copy(empty_state_copy);
        };

        let folders = match library.list_folders() {
            Ok(folders) => folders,
            Err(err) => {
                if let Some(source) = thumbnails {
                    source.reconcile_file_sources(&[]);
                }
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
                .with_context_action_labels(rename_label, selection_delete_label)
                .with_empty_state_copy(empty_state_copy);
            }
        };
        let assets = match library.list_assets() {
            Ok(assets) => assets,
            Err(err) => {
                if let Some(source) = thumbnails {
                    source.reconcile_file_sources(&[]);
                }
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
                .with_context_action_labels(rename_label, selection_delete_label)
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
            proxy,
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
                .with_context_action_labels(rename_label, selection_delete_label)
                .with_context_menu_items(context_menu_items)
                .with_empty_state_copy(empty_state_copy);
        }

        AssetGridModel::new(title, items)
            .with_subtitle(subtitle)
            .with_filter_placeholder(search)
            .accepts_file_drop(true)
            .with_current_folder_id(current_folder_id)
            .with_context_action_labels(rename_label, selection_delete_label)
            .with_context_menu_items(context_menu_items)
            .with_empty_state_copy(empty_state_copy)
    }

    pub fn with_current_folder_id(mut self, folder_id: Option<String>) -> Self {
        self.current_folder_id = folder_id;
        self
    }

    fn with_context_action_labels(mut self, rename: String, selection_delete: String) -> Self {
        self.rename_label = rename;
        self.selection_delete_label = selection_delete;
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
            empty_state_copy: ["No items".to_owned(), "No matches".to_owned()],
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
        let action_target =
            target.filter(|selection| !selected_clip_track_is_locked(state, *selection));
        let clip = action_target
            .and_then(|selection| state.active_sequence()?.find_clip(selection.clip_id));
        let mut model = Self::effect_registry_model(action_target, clip, localizer);
        video_transitions::append_registered_transitions(&mut model, state, localizer);
        model
    }

    /// Build the visible effect browser from the shared effect registry.
    pub fn from_effect_registry(selected_clip: Option<SelectedClipRef>) -> Self {
        let effect_target = selected_clip.filter(|selection| selection.is_video_track);
        Self::effect_registry_model(effect_target, None, None)
    }

    fn effect_registry_model(
        effect_target: Option<SelectedClipRef>,
        clip: Option<&Clip>,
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
                if effect_type.requires_title_geometry()
                    && let Some(clip) = clip
                {
                    let message = if !clip.is_basic_title() {
                        Some(("vector-motion-needs-title", "仅可用于可编辑的标题"))
                    } else if clip.effect_insertion_index(&effect_type).is_err() {
                        Some((
                            "vector-motion-needs-prefix",
                            "请将矢量运动放在像素效果之前并断开图像输入",
                        ))
                    } else {
                        None
                    };
                    if let Some((key, fallback)) = message {
                        let reason =
                            localizer.map_or_else(|| fallback.to_owned(), |ui| ui.text(key));
                        items.push(item.with_subtitle(reason).disabled(true));
                        continue;
                    }
                }
                if let Some(selection) = effect_target {
                    item = item.with_activate_action(visual_effect_add_to_clip_action(
                        VisualEffectAddToClipPayload { clip_id: selection.clip_id, effect_type },
                    ));
                }
                items.push(item);
            }
            items
        };

        let mut model = PanelListModel::new(
            localizer.map_or_else(
                || "Effects".to_owned(),
                |localizer| localizer.text("panel-effects"),
            ),
            items,
        )
        .with_filter_placeholder(localizer.map_or_else(
            || "搜索效果".to_owned(),
            |localizer| localizer.text("effect-search"),
        ));
        model.empty_state_copy = [
            localizer.map_or_else(|| "没有可用效果".to_owned(), |l| l.text("effect-empty")),
            localizer.map_or_else(
                || "没有匹配的效果".to_owned(),
                |l| l.text("effect-no-results"),
            ),
        ];
        model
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
    pub source: Option<ViewerSourceModel>,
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
    /// Effective playback ratio when the runtime temporarily reduces Program quality.
    pub reduced_preview_quality_label: Option<String>,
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
    pub(super) reshape: Option<reshape::ViewerReshapeModel>,
    pub(super) qualifier_picker: Option<ViewerQualifierPicker>,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct ViewerPaintModel {
    capture: crate::app::paint_authoring::PaintCapture,
    overlay: ViewerClipTransform,
    guides: mondrian_ui_widgets::ViewerRepairOverlay,
    repair_geometry: Option<ViewerSourceGeometry>,
    liquify_guides: Option<crate::app::paint_authoring::LiquifyGuides>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct ViewerSourceGeometry {
    source_extent: [f32; 2],
    display_from_source: [f32; 6],
}

impl ViewerSourceGeometry {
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

    fn display_vector(self, [x, y]: [f32; 2]) -> [f32; 2] {
        let [a, b, _, c, d, _] = self.display_from_source;
        [a * x + b * y, c * x + d * y]
    }

    fn guide(
        self,
        patch: mondrian_effects::dead_pixel_fixer::RepairPatch,
        selected: Option<u32>,
    ) -> mondrian_ui_widgets::ViewerRepairGuide {
        let [a, b, tx, c, d, ty] = self.display_from_source;
        let [x, y] = patch.center;
        let center = [a * x + b * y + tx, c * x + d * y + ty];
        let [w, h] = std::array::from_fn(|axis| patch.size[axis] / self.source_extent[axis]);
        mondrian_ui_widgets::ViewerRepairGuide {
            center,
            selected: selected == Some(patch.id),
            donor: patch.clone_offset().map(|offset| {
                let [dx, dy] = self.display_vector(offset);
                [center[0] + dx, center[1] + dy]
            }),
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
    let geometry = ViewerSourceGeometry::media(picture);
    let patch = RepairPatch {
        id: 1,
        center: [0.25, 0.75],
        follow_anchor: None,
        size: [10.0, 8.0],
        feather: 0.0,
        shape: PatchShape::Rectangle,
        fill: PatchFill::Grid,
        enabled: true,
    };
    let guide = geometry.guide(patch, None);
    assert_eq!(geometry.source_extent, [256.0, 64.0]);
    assert_eq!(guide.center, [0.25, 0.25]);
    assert_eq!(guide.normalized_size, [8.0 / 64.0, 10.0 / 256.0]);
    assert_eq!(geometry.source_point(guide.center), patch.center);
    let clone = geometry.guide(
        RepairPatch {
            fill: PatchFill::Clone { center: [0.5, 0.625] },
            ..patch
        },
        Some(1),
    );
    assert!(clone.selected);
    assert_eq!(clone.donor, Some([0.375, 0.5]));
    assert_eq!(geometry.display_vector([0.25, -0.125]), [0.125, 0.25]);
}

/// Source controls are a projection of its independent paused transport.
#[derive(Debug, Clone)]
pub struct ViewerSourceModel {
    id: mondrian_core::SequenceId,
    pub(super) frame: i64,
    last_frame: i64,
    available: bool,
    in_label: String,
    out_label: String,
    target_names: Vec<String>,
    insert_enabled: bool,
    overwrite_enabled: bool,
}

impl ViewerSourceModel {
    pub(super) fn frame_control_key(&self) -> String {
        format!("viewer.source.frame:{}", self.id)
    }

    pub(super) fn scrub_control_key(&self) -> String {
        format!("viewer.source.scrub:{}", self.id)
    }

    pub(super) fn scrub_ratio(&self) -> f32 {
        if self.last_frame <= 0 {
            0.0
        } else {
            (self.frame.clamp(0, self.last_frame) as f64 / self.last_frame as f64) as f32
        }
    }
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
        if self.source.as_ref().map(|source| source.id)
            != current.source.as_ref().map(|source| source.id)
        {
            return;
        }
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
        let Some(sequence) = state.viewer_sequence() else {
            return Self::empty_with_locale(localizer);
        };
        let source_id = state.source_monitor_id();
        let resolution = sequence.settings.resolution;
        let current_frame = state.viewer_frame();
        let position_label = sequence
            .settings
            .timeline_display_contract()
            .ok()
            .map(|display| timeline_position_label(display, current_frame))
            .unwrap_or_else(|| "--:--:--:--".to_owned());
        let Ok(total_time) = sequence.total_duration() else {
            return Self::empty_with_locale(localizer);
        };
        let Ok(duration_frame) =
            total_time.to_frame_position(sequence.settings.frame_rate, FrameRounding::Ceil)
        else {
            return Self::empty_with_locale(localizer);
        };
        let duration_frame = duration_frame.frame.max(0);
        let source_bounds = state.source_selection_bounds();
        let source = source_id.map(|id| {
            let label = |time: TimelineTime| {
                sequence
                    .settings
                    .timeline_display_contract()
                    .ok()
                    .and_then(|display| {
                        time.to_frame_position(sequence.settings.frame_rate, FrameRounding::Ceil)
                            .ok()
                            .map(|position| timeline_position_label(display, position.frame))
                    })
                    .unwrap_or_else(|| "--:--:--:--".to_owned())
            };
            let projection = state.source_edit_projection();
            let (in_label, out_label) = source_bounds.map_or_else(
                || ("--:--:--:--".to_owned(), "--:--:--:--".to_owned()),
                |(start, end)| (label(start), label(end)),
            );
            ViewerSourceModel {
                id,
                frame: current_frame,
                available: state.source_transport_available(),
                last_frame: duration_frame.saturating_sub(1).max(0),
                in_label,
                out_label,
                target_names: projection
                    .as_ref()
                    .map_or_else(Vec::new, |projection| projection.target_names.clone()),
                insert_enabled: projection
                    .as_ref()
                    .is_some_and(|projection| projection.insert_enabled),
                overwrite_enabled: projection
                    .as_ref()
                    .is_some_and(|projection| projection.overwrite_enabled),
            }
        });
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
        let comparison_reference = state
            .gallery_comparison()
            .filter(|_| source_id.is_none())
            .and_then(|comparison| {
                let layout = match comparison.layout {
                    crate::app::product_action::GalleryComparisonLayout::WipeVertical {
                        position,
                    } => ViewerComparisonLayout::WipeVertical { position },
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
        let divisor = state.playback_preview_resolution_scale().dimension_divisor();
        let reduced_preview_quality_label = (source.is_none() && divisor > 1)
            .then(|| viewer_preview_quality_label(preview_resolution_scale / divisor as f32));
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
        let clip_transform = source_id
            .is_none()
            .then(|| viewer_clip_transform_model(state, sequence))
            .flatten();
        let reshape = clip_transform
            .as_ref()
            .and_then(|transform| reshape::project(state, sequence, transform));
        let qualifier_picker =
            clip_transform.as_ref().and_then(|_| viewer_qualifier_picker(state, sequence));
        let status_detail = status_detail.or_else(|| {
            qualifier_picker.map(|picker| {
                if picker.target.three_d {
                    viewer_text(
                        localizer,
                        "viewer-qualifier-3d-hint",
                        "按住 Alt 单击取样，另按 Shift 添加或 Ctrl 排除。",
                    )
                } else {
                    viewer_text(
                        localizer,
                        "viewer-qualifier-hsl-hint",
                        "Alt 单击或拖线取样设置已启用的范围，另按 Shift 扩大或 Ctrl 收窄。",
                    )
                }
            })
        });
        let status_detail = status_detail.or_else(|| {
            reshape.as_ref().map(|_| {
                viewer_text(
                    localizer,
                    "viewer-reshape-hint",
                    "单击轮廓添加点对，拖动方形源点或圆形目标点。重叠时按住 Shift 选择目标点。",
                )
            })
        });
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
            source,
            status,
            status_tone,
            status_detail,
            resolution_label: format!(
                "{}x{} @ {:.2} fps",
                resolution.width, resolution.height, fps
            ),
            position_label,
            duration_label: if source_id.is_some() {
                source_bounds
                    .and_then(|(start, end)| end.checked_sub(start).ok())
                    .and_then(|duration| {
                        duration
                            .to_frame_position(sequence.settings.frame_rate, FrameRounding::Ceil)
                            .ok()
                    })
                    .map(|position| viewer_frame_count(position.frame, localizer))
                    .unwrap_or_else(|| "--".to_owned())
            } else {
                viewer_frame_count(duration_frame, localizer)
            },
            zoom_label: viewer_text(localizer, "viewer-fit", "适合"),
            fit_label: viewer_text(localizer, "viewer-fit", "适合"),
            zoom_scale: None,
            preview_quality_label,
            reduced_preview_quality_label,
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
            power_window: source_id
                .is_none()
                .then(|| viewer_power_window_model(state, sequence))
                .flatten(),
            clip_transform,
            paint,
            reshape,
            qualifier_picker,
        }
    }

    /// Empty viewer shown before a sequence is open.
    pub fn empty() -> Self {
        Self::empty_with_locale(None)
    }

    fn empty_with_locale(localizer: Option<&Localizer>) -> Self {
        Self {
            title: viewer_text(localizer, "panel-viewer", "预览"),
            source: None,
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
            reduced_preview_quality_label: None,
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
            reshape: None,
            qualifier_picker: None,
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

fn viewer_source_geometry(
    state: &AppState,
    sequence: &Sequence,
    clip: &Clip,
    [width, height]: [f32; 2],
) -> Option<ViewerSourceGeometry> {
    if clip.media_asset_id().is_some() {
        return Some(ViewerSourceGeometry::media(viewer_media_picture_geometry(
            state, clip,
        )?));
    }
    let owner = match clip.nested_sequence_id() {
        Some(id) => state.sequences().iter().find(|child| child.id == id)?,
        None => sequence,
    };
    Some(ViewerSourceGeometry {
        source_extent: [
            width * owner.settings.pixel_aspect_ratio.ratio().unwrap_or(1.0),
            height,
        ],
        display_from_source: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
    })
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
        Some(viewer_source_geometry(
            state,
            sequence,
            clip,
            transform.overlay.frame_extent,
        )?)
    } else {
        None
    };
    let guides = repair_geometry.zip(capture.repair_settings()).map_or_else(
        Default::default,
        |(geometry, settings)| mondrian_ui_widgets::ViewerRepairOverlay {
            patches: state
                .repair_patch_guides(capture)
                .into_iter()
                .map(|patch| geometry.guide(patch, capture.selected_repair_id()))
                .collect(),
            line_width: settings.line_width,
            hide_during_edit: settings.hide_during_edit,
            clone_offset: capture
                .clone_cursor_offset()
                .filter(|_| settings.show)
                .map(|offset| geometry.display_vector(offset)),
        },
    );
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

/// Match the compositor's order. Normalize only at the two endpoints so the
/// Viewer can resize or render a proxy without changing source-space edits.
fn mask_sequence_projection(
    placement: [f32; 6],
    picture: Option<mondrian_core::ResolvedPictureGeometry>,
    source: mondrian_core::Resolution,
    output: mondrian_core::Resolution,
) -> Option<[f32; 6]> {
    let (placement, source) = match picture {
        Some(geometry) => (
            mondrian_core::compose_picture_affine(placement, geometry.source_to_display_affine())?,
            geometry.encoded_resolution(),
        ),
        None => (placement, source),
    };
    // Same cutoff as the timeline sampler, measured before normalization.
    let det = placement[0] * placement[4] - placement[1] * placement[3];
    if !det.is_finite() || det.abs() <= 1.0e-6 {
        return None;
    }
    let unit = mondrian_core::Resolution { width: 1, height: 1 };
    mondrian_renderer::project_affine_to_sampled_extents(placement, source, unit, output, unit)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ViewerQualifierPicker {
    target: crate::app::clip_analysis::qualifier_pick::Target,
    sequence_from_source: [f32; 6],
}

fn viewer_qualifier_picker(state: &AppState, sequence: &Sequence) -> Option<ViewerQualifierPicker> {
    let target = state.qualifier_pick_target()?;
    let (_, clip) = clip_for_selection(sequence, &state.primary_selected_clip()?)?;
    let time = state.current_timeline_time().ok()?.unwrap_or(sequence.playhead);
    let placement = clip.transform.evaluate_affine(clip.timeline_to_clip_time(time).ok()?);
    let picture = if clip.media_asset_id().is_some() {
        Some(viewer_media_picture_geometry(state, clip)?)
    } else {
        None
    };
    let extent = sequence.settings.resolution;
    Some(ViewerQualifierPicker {
        target,
        sequence_from_source: mask_sequence_projection(placement, picture, extent, extent)?,
    })
}

pub(super) fn configure_qualifier_picker(
    surface: &mut ViewerSurface,
    picker: Option<ViewerQualifierPicker>,
) {
    use crate::app::clip_analysis::qualifier_pick::{Operation, Pick, ACTION};
    use mondrian_ui_widgets::viewer_surface::{ViewerSampleAction, ViewerSamplePicker};
    surface.replace_sample_picker(picker.map(|picker| {
        let target = picker.target;
        let action: Box<ViewerSampleAction> = Box::new(move |position, end, modifiers| {
            let operation = if modifiers.ctrl {
                Operation::Exclude
            } else if modifiers.shift {
                Operation::Include
            } else {
                Operation::Replace
            };
            Action::Custom {
                namespace: crate::app::ui_actions::APP_SHELL_NAMESPACE.into(),
                name: ACTION.into(),
                payload: serde_json::to_value(Pick { target, position, end, operation })
                    .expect("finite source coordinates"),
            }
        });
        ViewerSamplePicker {
            sequence_from_source: picker.sequence_from_source,
            allow_segment: !target.three_d,
            action,
        }
    }));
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
    let track = sequence
        .video_tracks
        .iter()
        .find(|track| track.id == resolved_selection.track_id)?;
    if !track.is_visible
        || track.is_muted
        || clip.is_disabled
        || !clip.contains(timeline_time).ok()?
    {
        return None;
    }
    let author_time = clip.clamped_visual_author_time(timeline_time).ok()?;
    let picture = if clip.media_asset_id().is_some() {
        Some(viewer_media_picture_geometry(state, clip)?)
    } else {
        None
    };
    let source = match clip.nested_sequence_id() {
        Some(child) => state.sequences().iter().find(|s| s.id == child)?.settings.resolution,
        None => sequence.settings.resolution,
    };
    let sequence_from_source = mask_sequence_projection(
        clip.transform.evaluate_affine(author_time),
        picture,
        source,
        sequence.settings.resolution,
    )?;
    let shape = viewer_power_window_shape(&mask.evaluate_at(author_time).shape);
    Some(ViewerPowerWindowModel {
        target,
        author_time,
        presentation: MaskEditorSettings::default(),
        overlay: ViewerPowerWindow {
            shape,
            sequence_from_source,
            editable: !state.is_playing() && !mask.locked && !track.is_locked,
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
    (text, ViewerStatusTone::Progress)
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
    for divisor in [1, 2, 4, 8, 16, 32] {
        if (scale - 1.0 / divisor as f32).abs() <= f32::EPSILON {
            return format!("1/{divisor}");
        }
    }
    format!("{:.1}%", scale * 100.0)
}

/// Timeline panel data in frame space.
#[derive(Debug, Clone)]
pub struct TimelinePanelModel {
    pub tracks: Vec<TimelineTrack>,
    pub playhead_frame: i64,
    pub in_point_frame: i64,
    pub out_point_frame: Option<i64>,
    pub(crate) effect_markers: Vec<f64>,
    pub timeline_display: TimelineDisplayContract,
    pub enabled: bool,
    /// Language-neutral empty or invalid status, formatted using the current UI locale.
    pub empty_message: Option<AppMessage>,
    edit_scope: Option<TimelineEditScope>,
    edit_availability: Option<TimelineEditAvailability>,
    track_refs: Vec<AppTimelineTrackRef>,
    clip_refs: Vec<Vec<ClipId>>,
    transition_refs: Vec<Vec<VideoTransitionId>>,
    nested_sequence_refs: Vec<Vec<Option<SequenceId>>>,
    pub waveform_display: WaveformDisplay,
    pub(super) shortcut_overrides: Vec<AppUiShortcutOverride>,
    pub(crate) waveform_source: Option<AudioWaveformSource>,
}

impl Default for TimelinePanelModel {
    fn default() -> Self {
        Self {
            tracks: Vec::new(),
            playhead_frame: 0,
            in_point_frame: 0,
            out_point_frame: None,
            effect_markers: Vec::new(),
            timeline_display: TimelineDisplayContract::default(),
            enabled: false,
            empty_message: None,
            edit_scope: None,
            edit_availability: None,
            track_refs: Vec::new(),
            clip_refs: Vec::new(),
            transition_refs: Vec::new(),
            nested_sequence_refs: Vec::new(),
            waveform_display: WaveformDisplay::BottomAligned,
            shortcut_overrides: Vec::new(),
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
    slip_earlier: bool,
    slip_later: bool,
    slide_earlier: bool,
    slide_later: bool,
    set_selected_enabled: bool,
    mark_in: bool,
    mark_out: bool,
    clear_in_out: bool,
    lift_range: bool,
    extract_range: bool,
    toggle_playback: bool,
    undo: bool,
    redo: bool,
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
            slip_earlier: app_state_action_enabled(&timeline_slip_selected_clips_action(-1), state),
            slip_later: app_state_action_enabled(&timeline_slip_selected_clips_action(1), state),
            slide_earlier: app_state_action_enabled(
                &timeline_slide_selected_clips_action(-1),
                state,
            ),
            slide_later: app_state_action_enabled(&timeline_slide_selected_clips_action(1), state),
            set_selected_enabled: selected_clip_tracks_are_editable(state),
            mark_in: app_state_action_enabled(&Action::MarkInAtPlayhead, state),
            mark_out: app_state_action_enabled(&Action::MarkOutAtPlayhead, state),
            clear_in_out: app_state_action_enabled(&timeline_clear_in_out_points_action(), state),
            lift_range: app_state_action_enabled(&timeline_lift_range_action(), state),
            extract_range: app_state_action_enabled(&timeline_extract_range_action(), state),
            toggle_playback: app_state_action_enabled(&Action::TogglePlay, state),
            undo: app_state_action_enabled(&Action::Undo, state),
            redo: app_state_action_enabled(&Action::Redo, state),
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
            TimelineEditCommand::SlipSelection { delta_frames } => {
                if delta_frames < 0 {
                    self.slip_earlier
                } else {
                    delta_frames > 0 && self.slip_later
                }
            }
            TimelineEditCommand::SlideSelection { delta_frames } => {
                if delta_frames < 0 {
                    self.slide_earlier
                } else {
                    delta_frames > 0 && self.slide_later
                }
            }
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
            TimelineEditCommand::Undo => self.undo,
            TimelineEditCommand::Redo => self.redo,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AppTimelineTrackRef {
    track_id: TrackId,
    is_video_track: bool,
}

fn timeline_position_label(display: TimelineDisplayContract, frame: i64) -> String {
    display
        .format_frame_offset(frame)
        .ok()
        .map(|label| match display.format() {
            TimelineDisplayFormat::Frames => format!("F{label}"),
            TimelineDisplayFormat::Timecode(_) => label,
        })
        .unwrap_or_else(|| "--:--:--:--".to_owned())
}

impl TimelinePanelModel {
    pub(crate) fn playhead_label(&self) -> String {
        timeline_position_label(self.timeline_display, self.playhead_frame)
    }

    /// Snapshot the app timeline with app-level command availability.
    pub fn from_app_state(state: &AppState) -> Self {
        Self::from_app_state_with_preview(state, None)
    }

    fn from_app_state_with_preview(
        state: &AppState,
        preview: Option<&dyn ViewerPreviewSource>,
    ) -> Self {
        let mut model = state.active_sequence().map_or_else(Self::empty, |sequence| {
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
        });
        model.refresh_effect_markers(state, preview);
        model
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
            effect_markers: Vec::new(),
            timeline_display: display.unwrap_or_default(),
            enabled: display_valid,
            empty_message,
            edit_scope: None,
            edit_availability: None,
            track_refs,
            clip_refs,
            transition_refs,
            nested_sequence_refs,
            waveform_display: WaveformDisplay::BottomAligned,
            shortcut_overrides: Vec::new(),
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
            effect_markers: Vec::new(),
            timeline_display: TimelineDisplayContract::default(),
            enabled: false,
            empty_message: Some(AppMessage::new("timeline-empty-no-sequence")),
            edit_scope: None,
            edit_availability: Some(TimelineEditAvailability::default()),
            track_refs: Vec::new(),
            clip_refs: Vec::new(),
            transition_refs: Vec::new(),
            nested_sequence_refs: Vec::new(),
            waveform_display: WaveformDisplay::BottomAligned,
            shortcut_overrides: Vec::new(),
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
        self.edit_scope = TimelineEditScope::capture(state);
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

    pub(super) fn clip_id(&self, clip_ref: TimelineClipRef) -> Option<ClipId> {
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

    fn precision_edit_action(&self, proposal: WidgetTimelinePrecisionEdit) -> Option<Action> {
        let scope = self.edit_scope?;
        let rate = self.timeline_display.frame_rate();
        let grid = Rational::new(rate.den, rate.num);
        let edit = match proposal {
            WidgetTimelinePrecisionEdit::Roll { clip_ref, edge, frame } => {
                TimelinePrecisionEdit::Roll {
                    clip_id: self.clip_id(clip_ref)?,
                    edge: match edge {
                        TimelineTrimEdge::In => TimelineTrimPayloadEdge::In,
                        TimelineTrimEdge::Out => TimelineTrimPayloadEdge::Out,
                    },
                    position: FramePosition::new(frame, grid),
                }
            }
            WidgetTimelinePrecisionEdit::Slip { clips, delta_frames } => {
                TimelinePrecisionEdit::Slip {
                    clip_ids: clips
                        .into_iter()
                        .map(|clip| self.clip_id(clip))
                        .collect::<Option<Vec<_>>>()?,
                    delta: FramePosition::new(delta_frames, grid),
                }
            }
            WidgetTimelinePrecisionEdit::Slide { clips, delta_frames } => {
                TimelinePrecisionEdit::Slide {
                    clip_ids: clips
                        .into_iter()
                        .map(|clip| self.clip_id(clip))
                        .collect::<Option<Vec<_>>>()?,
                    delta: FramePosition::new(delta_frames, grid),
                }
            }
        };
        Some(
            ProductAction::Timeline(TimelineProductAction::PrecisionEdit(
                TimelinePrecisionEditPayload { scope, edit },
            ))
            .into_external_action(),
        )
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

/// Shell-local selection of a Layer numeric parameter and its declared channel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LayerCurveChannel {
    #[default]
    Opacity,
    PositionX,
    PositionY,
    ScaleX,
    ScaleY,
    Rotation,
    AnchorX,
    AnchorY,
}

pub(crate) const SELECT_LAYER_CURVE_CHANNEL: &str = "select_layer_curve_channel";

impl LayerCurveChannel {
    const ALL: [Self; 8] = [
        Self::Opacity,
        Self::PositionX,
        Self::PositionY,
        Self::ScaleX,
        Self::ScaleY,
        Self::Rotation,
        Self::AnchorX,
        Self::AnchorY,
    ];

    fn label_id(self) -> &'static str {
        match self {
            Self::Opacity => "inspector-opacity",
            Self::PositionX => "inspector-position-x",
            Self::PositionY => "inspector-position-y",
            Self::ScaleX => "inspector-curve-scale-x",
            Self::ScaleY => "inspector-curve-scale-y",
            Self::Rotation => "inspector-rotation",
            Self::AnchorX => "inspector-anchor-x",
            Self::AnchorY => "inspector-anchor-y",
        }
    }

    pub(crate) fn action(self) -> Action {
        Action::Custom {
            namespace: crate::app::ui_actions::APP_SHELL_NAMESPACE.into(),
            name: SELECT_LAYER_CURVE_CHANNEL.into(),
            payload: serde_json::to_value(self).expect("layer channel is serializable"),
        }
    }

    fn project(
        self,
        clip: &Clip,
        time_base: Rational,
        author_time: TimelineTime,
        resolution: mondrian_core::Resolution,
    ) -> Option<InspectorCurveModel> {
        let (path, channel_index, static_half_span) = match self {
            Self::Opacity => return opacity_curve_model_for_clip(clip, time_base, author_time),
            Self::PositionX => (
                Transform2D::POSITION_PATH,
                0,
                f64::from(resolution.width) / 2.0,
            ),
            Self::PositionY => (
                Transform2D::POSITION_PATH,
                1,
                f64::from(resolution.height) / 2.0,
            ),
            Self::ScaleX => (Transform2D::SCALE_PATH, 0, 1.0),
            Self::ScaleY => (Transform2D::SCALE_PATH, 1, 1.0),
            Self::Rotation => (Transform2D::ROTATION_PATH, 0, 180.0),
            Self::AnchorX => (
                Transform2D::ANCHOR_POINT_PATH,
                0,
                f64::from(resolution.width) / 2.0,
            ),
            Self::AnchorY => (
                Transform2D::ANCHOR_POINT_PATH,
                1,
                f64::from(resolution.height) / 2.0,
            ),
        };
        let bag = clip.transform.to_property_bag();
        numeric_curve_model_for_channel(
            bag.property(path)?,
            channel_index,
            clip,
            time_base,
            author_time,
            static_half_span,
        )
    }
}

/// Stable author target plus editable keys and read-only evaluated samples.
#[derive(Debug, Clone)]
pub struct InspectorCurveModel {
    /// Declared channel represented by this curve.
    pub channel_index: usize,
    /// Explicit owner selection projected after author commands such as Paste.
    pub selected_keyframe_ids: Vec<KeyframeId>,
    /// Current exact owner author time, retained when a selection removes every key.
    pub(crate) author_time: TimelineTime,
    /// Exact duration of one sequence frame in this owner time domain.
    pub(crate) frame_time_step: TimelineTime,
    /// Immutable canonical property used solely to derive current display samples.
    pub(crate) curve_source: std::sync::Arc<mondrian_core::automation::AnimatedProperty>,
    /// Exact owner-local interval represented by the normalized graph.
    pub(crate) visible_range: mondrian_core::TimelineTimeRange,
    /// Preview admission mirrors the real owner. None is unbounded Sequence time;
    /// this snapshot never overrides the backend's independent owner resolution.
    pub(crate) time_bounds: Option<mondrian_core::TimelineTimeRange>,
    /// Stable property instance and definition identity.
    pub property: AnimationParameterAddress,
    /// Validated soft display bounds, hard input bounds and author-unit step.
    pub value_axis: mondrian_ui_widgets::CurveValueAxis,
    /// Editable keys in monotonic-time order.
    pub keys: Vec<InspectorCurveKeyModel>,
    /// Evaluated samples used to paint Hold/Bezier semantics faithfully.
    pub display_points: Vec<CurvePoint>,
}

/// Current author-time key presence projected from the intrinsic Property Bag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectorKeyframeState {
    Static,
    Animated,
    Current,
}

impl InspectorKeyframeState {
    fn from_property(
        property: &mondrian_core::automation::AnimatedProperty,
        author_time: TimelineTime,
    ) -> Option<Self> {
        (property.descriptor.schema.is_animatable
            && property.channel_count() > 0
            && !property.descriptor.schema.allowed_interpolations.is_empty())
        .then(|| {
            if !property.is_enabled() {
                Self::Static
            } else if property.keyframe_at(author_time).is_some() {
                Self::Current
            } else {
                Self::Animated
            }
        })
    }
}

/// One visual parameter and the corresponding current-time animation state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectorVisualParameter {
    pub address: AnimationParameterAddress,
    pub keyframe: Option<InspectorKeyframeState>,
}

/// Stable Clip-owned parameter targets projected for direct Inspector gestures.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InspectorVisualParameterTargets {
    pub opacity: Option<InspectorVisualParameter>,
    pub position: Option<InspectorVisualParameter>,
    pub scale: Option<InspectorVisualParameter>,
    pub anchor: Option<InspectorVisualParameter>,
    pub rotation: Option<InspectorVisualParameter>,
}

/// The visual layer's evaluated Inspector values and stable editing identities.
#[derive(Debug, Clone, PartialEq)]
pub struct InspectorLayerModel {
    pub position: [f64; 2],
    pub scale_percent: [f64; 2],
    pub rotation_degrees: f64,
    pub anchor: [f64; 2],
    pub opacity_percent: f64,
    pub parameters: InspectorVisualParameterTargets,
}

impl Default for InspectorLayerModel {
    fn default() -> Self {
        Self {
            position: [0.0; 2],
            scale_percent: [100.0; 2],
            rotation_degrees: 0.0,
            anchor: [0.0; 2],
            opacity_percent: 100.0,
            parameters: InspectorVisualParameterTargets::default(),
        }
    }
}

/// Present an authoring f32 in display units using a compact decimal
/// whenever its inverse conversion recovers the same stored bits. The shared
/// NumberInput can keep its exact editing contract without displaying
/// widening artifacts such as 60.00000238418579 percent.
fn compact_layer_value(value: f32, scale: f64) -> f64 {
    let exact = f64::from(value) * scale;
    let mut decimal_scale = 1.0;
    for _ in 0..=f32::DIGITS + 2 {
        let candidate = (exact * decimal_scale).round() / decimal_scale;
        if ((candidate / scale) as f32).to_bits() == value.to_bits() {
            return candidate;
        }
        decimal_scale *= 10.0;
    }
    exact
}

impl InspectorLayerModel {
    fn project(clip: &Clip, author_time: TimelineTime) -> Self {
        let bag = clip.intrinsic_parameter_bag();
        let parameter = |path| {
            let address = bag.address_for_path(path)?;
            let (_, property) = bag.property_by_address(&address)?;
            let keyframe = InspectorKeyframeState::from_property(property, author_time);
            Some(InspectorVisualParameter { address, keyframe })
        };
        let position = clip
            .transform
            .get_position(author_time)
            .to_array()
            .map(|value| compact_layer_value(value, 1.0));
        let scale_percent = clip
            .transform
            .get_scale(author_time)
            .to_array()
            .map(|value| compact_layer_value(value, 100.0));
        let anchor = clip
            .transform
            .get_anchor_point(author_time)
            .to_array()
            .map(|value| compact_layer_value(value, 1.0));
        let rotation_degrees = bag
            .evaluate(Transform2D::ROTATION_PATH, author_time)
            .and_then(|value| value.as_f32())
            .map(|value| compact_layer_value(value, 1.0))
            .unwrap_or(0.0);
        Self {
            position,
            scale_percent,
            rotation_degrees,
            anchor,
            opacity_percent: compact_layer_value(
                clip.transform.evaluate_opacity(author_time),
                100.0,
            )
            .clamp(0.0, 100.0),
            parameters: InspectorVisualParameterTargets {
                opacity: parameter(Transform2D::OPACITY_PATH),
                position: parameter(Transform2D::POSITION_PATH),
                scale: parameter(Transform2D::SCALE_PATH),
                anchor: parameter(Transform2D::ANCHOR_POINT_PATH),
                rotation: parameter(Transform2D::ROTATION_PATH),
            },
        }
    }
}

/// Inspector fixture data independent from a concrete property widget tree.
#[derive(Debug, Clone)]
pub struct InspectorPanelModel {
    pub(super) expanded: std::collections::HashSet<InspectorGroup>,
    pub(super) clip_actions: Option<super::extensions::ClipActions>,
    /// Selected clip targeted by value edits, if the model is backed by app state.
    pub selected_clip: Option<SelectedClipRef>,
    /// Sequence-owned Transition snapshot; never represented as a Clip Effect.
    pub video_transition: Option<InspectorVideoTransitionModel>,
    /// Empty-state message shown instead of clip controls when no target exists.
    /// Language-neutral empty or invalid status, formatted using the current UI locale.
    pub empty_message: Option<AppMessage>,
    /// Selected effect nested inside the selected clip.
    pub selected_effect_id: Option<EffectId>,
    /// Selected Mask nested inside the selected video Clip.
    pub selected_mask_id: Option<MaskId>,
    pub(super) mask_editor: Option<(MaskEditorTarget, MaskEditorSettings)>,
    pub(super) repair_editor: Option<(RepairTarget, RepairSettings)>,
    /// Whether inspector controls may dispatch mutations for the selected clip.
    pub is_editable: bool,
    /// Human-readable reason shown when a selected clip cannot be edited.
    pub edit_disabled_reason: Option<String>,
    /// Whether the selected clip is enabled.
    pub enabled: bool,
    /// Video Clip blend-mode override and localized menu presentation.
    pub blend_mode: Option<InspectorBlendModeModel>,
    /// Visual layer controls, absent for audio-only selections.
    pub layer: Option<InspectorLayerModel>,
    /// Machine-local proportion-link interaction mode.
    pub scale_linked: bool,
    /// Solid/tint color shown by the color trigger.
    pub tint: Color,
    /// Whether the selected Clip owns the editable solid-color property.
    pub shows_tint: bool,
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
    /// One selected Layer curve projected through stable parameter/channel/key identities.
    pub(crate) layer_curve_channel: LayerCurveChannel,
    pub layer_curve: Option<InspectorCurveModel>,
    /// Placement-local audio Component Edits and their source choices.
    pub audio_components: Vec<InspectorAudioComponentModel>,
    /// Unique Clip Processing Scope Racks projected through the shared Rack Module.
    pub(crate) audio_processor_racks: Vec<AudioProcessorRackModel>,
    /// Definition-backed properties owned by the selected Clip content.
    pub clip_properties: Vec<InspectorEffectPropertyModel>,
    /// Machine-local font catalog projected from the existing title worker.
    pub(crate) title_font_catalog: crate::app::preview_title_task::TitleFontCatalogState,
    /// Effects currently attached to the selected clip.
    pub effects: Vec<InspectorEffectModel>,
    /// Sequence-owned clip/group/timeline Grade Graph hierarchy.
    pub grade: InspectorGradeHierarchyModel,
    /// Masks currently attached to the selected video Clip.
    pub masks: Vec<InspectorMaskModel>,
}

/// Read-only projection of the selected Sequence Transition at Sequence time.
#[derive(Debug, Clone)]
pub struct InspectorVideoTransitionModel {
    pub transition_id: mondrian_core::VideoTransitionId,
    pub label: String,
    pub properties: Vec<InspectorEffectPropertyModel>,
    pub current_keys: Vec<AnimationParameterAddress>,
    pub(super) buttons: Vec<mondrian_effects::effect::EffectButtonDescription>,
    pub(super) groups: Option<inspector_groups::InspectorEffectGroups>,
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
    analysis: Option<inspector_analysis::InspectorAnalysis>,
    /// Human-readable effect name.
    pub label: String,
    /// Whether the effect is enabled.
    pub enabled: bool,
    /// Whether the registered definition exposes editable named image ports.
    pub has_image_inputs: bool,
    /// Momentary commands declared for this effect.
    pub buttons: Vec<mondrian_effects::effect::EffectButtonDescription>,
    pub(super) groups: Option<inspector_groups::InspectorEffectGroups>,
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
    /// Display rows from the current presented plugin frame, never author schema.
    pub(crate) presented_choices: Option<Box<[mondrian_effects::EffectProcessorChoiceOption]>>,
    /// Live editability of this authorable property in the presented instance.
    pub(crate) native_enabled: Option<bool>,
    pub(crate) initially_disabled: bool,
    /// Editability inherited from the definition's enclosing Groups.
    pub(crate) group_disabled: bool,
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
    /// Complete intrinsic key state at the author time, when exposed by this pane.
    pub(crate) keyframe_state: Option<InspectorKeyframeState>,
    /// Exact numeric key state and sampled curve for scalar Effect parameters.
    pub numeric_curve: Option<InspectorPropertyCurveModel>,
    pub(super) parametric_selection: parametric_editor::PointSelection,
    pub(super) parametric_channel_labels: Option<mondrian_core::AuthoringList<String>>,
    pub(super) parametric_background: Option<String>,
}

impl InspectorEffectPropertyModel {
    pub(super) fn is_enabled(&self) -> bool {
        !self.group_disabled && self.native_enabled.unwrap_or(!self.initially_disabled)
    }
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
        presented_choices: None,
        native_enabled: None,
        initially_disabled: property.descriptor.ui_metadata.initially_disabled,
        group_disabled: false,
        value: property.evaluate(author_time),
        min: numeric.map(|contract| contract.soft_range.min),
        max: numeric.map(|contract| contract.soft_range.max),
        hard_min: numeric.map(|contract| contract.hard_range.min),
        hard_max: numeric.map(|contract| contract.hard_range.max),
        step: numeric.and_then(|contract| contract.step),
        can_reset: !property.is_at_default(),
        is_animatable: property.descriptor.schema.is_animatable,
        keyframe_state: None,
        numeric_curve: None,
        parametric_selection: Default::default(),
        parametric_channel_labels: property
            .descriptor
            .ui_metadata
            .parametric_channel_labels
            .clone(),
        parametric_background: property.descriptor.ui_metadata.parametric_background.clone(),
    }
}

fn project_ocio_choices(
    model: &mut InspectorEffectPropertyModel,
    effect: &mondrian_effects::EffectNode,
    catalog: &mondrian_core::OcioEffectCatalog,
    localizer: &Localizer,
) {
    let parameter = model.schema.parameter_id.as_str().rsplit('.').next().unwrap_or_default();
    let blank = if matches!(parameter, "input_color_space" | "output_color_space") {
        localizer.text("ocio-effect-working-space")
    } else {
        localizer.text("resource-unbound")
    };
    model.enum_labels.insert(String::new(), blank);
    let choices: &[String] = match parameter {
        "input_color_space" | "output_color_space" => &catalog.color_spaces,
        "display" => {
            model
                .enum_labels
                .extend(catalog.displays.iter().map(|(name, _)| (name.clone(), name.clone())));
            return;
        }
        "view" => {
            let selected = effect.evaluate_text_parameter(
                &effect.effect_type.parameter_id("display").expect("OCIO display"),
                TimelineTime::ZERO,
            );
            catalog
                .displays
                .iter()
                .find(|(name, _)| Some(name) == selected.as_ref())
                .map_or(&[][..], |(_, views)| views.as_slice())
        }
        "look" => &catalog.looks,
        "file" => &catalog.files,
        _ => &[],
    };
    model
        .enum_labels
        .extend(choices.iter().map(|name| (name.clone(), name.clone())));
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
                        | EffectType::IntegratedColor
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

pub(super) enum InspectorPresentationChange<'a> {
    GroupVisibility,
    Property {
        property: &'a InspectorEffectPropertyModel,
        target: InspectorPropertyTarget,
        enabled_changed: bool,
    },
    Button {
        owner: inspector_groups::InspectorEffectOwner,
        button: &'a mondrian_effects::effect::EffectButtonDescription,
        enabled: bool,
    },
    TransitionProperty {
        transition_id: mondrian_core::VideoTransitionId,
        property: &'a InspectorEffectPropertyModel,
        current_key: Option<bool>,
    },
}

impl InspectorPanelModel {
    /// Refresh only intrinsic layer values/key markers from the current Program time.
    /// The live widget adapter preserves active drafts and captured pointer ownership.
    pub(super) fn refresh_layer_presentation(&mut self, state: &AppState) -> bool {
        let Some(selection) = self.selected_clip.filter(|selection| selection.is_video_track)
        else {
            return false;
        };
        let Some(sequence) = state.active_sequence() else {
            return false;
        };
        let Some(clip) = sequence.find_clip(selection.clip_id) else {
            return false;
        };
        let time = state.current_timeline_time().ok().flatten().unwrap_or(sequence.playhead);
        let author_time = clip.clamped_visual_author_time(time).unwrap_or(clip.clip_time_in);
        let next = InspectorLayerModel::project(clip, author_time);
        if self.layer.as_ref() == Some(&next) {
            return false;
        }
        self.layer = Some(next);
        true
    }

    /// Refresh only animated title presentation. Stable addresses and locale
    /// metadata remain intact; no shaping or preview computation runs here.
    pub(super) fn refresh_title_presentation(&mut self, state: &AppState) -> bool {
        let Some(selection) = self.selected_clip else {
            return false;
        };
        if self.clip_properties.is_empty() {
            return false;
        }
        let Some(sequence) = state.active_sequence() else {
            return false;
        };
        let Some(clip) = sequence.find_clip(selection.clip_id) else {
            return false;
        };
        let Some(title) = clip.content.basic_title() else {
            return false;
        };
        let time = state.current_timeline_time().ok().flatten().unwrap_or(sequence.playhead);
        let author_time = clip.clamped_visual_author_time(time).unwrap_or(clip.clip_time_in);
        let bag = title.property_bag();
        let mut changed = false;
        for model in &mut self.clip_properties {
            if model.keyframe_state.is_none() {
                continue;
            }
            let Some((_, property)) = bag.property_by_address(&model.address) else {
                continue;
            };
            let next = property.evaluate(author_time);
            let marker = InspectorKeyframeState::from_property(property, author_time);
            if model.value != next || model.keyframe_state != marker {
                model.value = next;
                model.keyframe_state = marker;
                changed = true;
            }
        }
        changed
    }

    pub(super) fn refresh_parameter_presentation(
        &mut self,
        state: &AppState,
        preview: Option<&dyn ViewerPreviewSource>,
        mut changed: impl FnMut(InspectorPresentationChange<'_>),
    ) {
        if let Some(transition) = &mut self.video_transition {
            transition.refresh_parameter_editability(state, preview, changed);
            return;
        }
        let Some(selection) = self.selected_clip else {
            return;
        };
        if !self.effects.iter().any(|effect| effect.native_author_view.is_some()) {
            return;
        }
        let Some(sequence) = state.active_sequence() else {
            return;
        };
        let Some(clip) = sequence.find_clip(selection.clip_id) else {
            return;
        };
        let time = state.current_timeline_time().ok().flatten().unwrap_or(sequence.playhead);
        let author_time = clip.clamped_visual_author_time(time).unwrap_or(clip.clip_time_in);
        for effect in &mut self.effects {
            if effect.native_author_view.is_none() {
                continue;
            }
            let Some(author) = clip.effects.iter().find(|author| author.id == effect.effect_id)
            else {
                continue;
            };
            let rows =
                state.processor_feedback.presented_parameter_presentation(effect.effect_id, || {
                    preview.and_then(|source| {
                        source.presented_native_effect_frame(state, effect.effect_id.into())
                    })
                });
            let previous_enabled = if let (Some(rows), Some(groups)) = (rows, &mut effect.groups) {
                use inspector_groups::GroupPresentationChange;
                match groups.observe_presentation(rows) {
                    GroupPresentationChange::Unchanged => None,
                    GroupPresentationChange::Visibility => {
                        groups.rebuild_rows(&mut effect.properties, &effect.buttons);
                        changed(InspectorPresentationChange::GroupVisibility);
                        None
                    }
                    GroupPresentationChange::Editability => {
                        let prior: Vec<_> = effect
                            .properties
                            .iter()
                            .map(InspectorEffectPropertyModel::is_enabled)
                            .collect();
                        let buttons = &effect.buttons;
                        let owner = inspector_groups::InspectorEffectOwner::Effect {
                            clip_id: selection.clip_id,
                            effect_id: effect.effect_id,
                        };
                        let effect_enabled = effect.enabled;
                        groups.apply_enabled(&mut effect.properties, |index, enabled| {
                            changed(InspectorPresentationChange::Button {
                                owner,
                                button: &buttons[index],
                                enabled: effect_enabled && enabled,
                            });
                        });
                        Some(prior)
                    }
                }
            } else {
                None
            };
            for (index, property) in effect.properties.iter_mut().enumerate() {
                let previously_enabled = previous_enabled
                    .as_ref()
                    .map_or_else(|| property.is_enabled(), |prior| prior[index]);
                property.native_enabled = rows
                    .map(|rows| {
                        super::inspector_choice::presented_enabled(
                            rows,
                            effect.effect_id,
                            &property.path,
                            property.initially_disabled,
                        )
                    })
                    .or(property.native_enabled);
                let enabled_changed = previously_enabled != property.is_enabled();
                let is_choice = !property.schema.enum_options.is_empty();
                if !enabled_changed && !is_choice {
                    continue;
                }
                let options = super::inspector_choice::presented_options(
                    rows.unwrap_or_default(),
                    effect.effect_id,
                    property,
                );
                let value = author
                    .properties
                    .property(&property.path)
                    .filter(|source| {
                        source.track_id == property.address.animation_track_id
                            && source.is_animated()
                    })
                    .map(|source| source.evaluate(author_time))
                    .filter(|value| value != &property.value);
                let options_changed = property.presented_choices.as_deref() != options;
                if !enabled_changed && !options_changed && value.is_none() {
                    continue;
                }
                if options_changed {
                    property.presented_choices = options.map(Box::from);
                }
                if let Some(value) = value {
                    property.value = value;
                }
                changed(InspectorPresentationChange::Property {
                    property,
                    target: InspectorPropertyTarget::Effect {
                        clip_id: selection.clip_id,
                        effect_id: effect.effect_id,
                        parameter: property.address.clone(),
                    },
                    enabled_changed,
                });
            }
        }
    }

    pub(crate) fn retain_effect_group_expansion(&mut self, previous: &Self) {
        if let (Some(transition), Some(prior)) =
            (&mut self.video_transition, &previous.video_transition)
            && transition.transition_id == prior.transition_id
            && let (Some(groups), Some(prior_groups)) = (&mut transition.groups, &prior.groups)
        {
            groups.retain_expansion(prior_groups);
        }
        if self.selected_clip.map(|clip| clip.clip_id)
            != previous.selected_clip.map(|clip| clip.clip_id)
        {
            return;
        }
        for effect in &mut self.effects {
            if let Some(current) = &mut effect.groups
                && let Some(prior) = previous
                    .effects
                    .iter()
                    .find(|prior| prior.effect_id == effect.effect_id)
                    .and_then(|prior| prior.groups.as_ref())
            {
                current.retain_expansion(prior);
            }
        }
    }

    pub(super) fn retain_parametric_selection(&mut self, previous: &Self) {
        use parametric_editor::retain_selection;

        if let (Some(current), Some(prior)) =
            (&mut self.video_transition, &previous.video_transition)
            && current.transition_id == prior.transition_id
        {
            retain_selection(&mut current.properties, &prior.properties);
        }
        let same_clip = self
            .selected_clip
            .zip(previous.selected_clip)
            .is_some_and(|(current, prior)| current.clip_id == prior.clip_id);
        if !same_clip {
            return;
        }
        retain_selection(&mut self.clip_properties, &previous.clip_properties);
        for effect in &mut self.effects {
            if let Some(prior) =
                previous.effects.iter().find(|prior| prior.effect_id == effect.effect_id)
            {
                retain_selection(&mut effect.properties, &prior.properties);
            }
        }
        for mask in &mut self.masks {
            if let Some(prior) = previous.masks.iter().find(|prior| prior.mask_id == mask.mask_id) {
                retain_selection(&mut mask.properties, &prior.properties);
            }
        }
    }

    pub(super) fn toggle_effect_group(
        &mut self,
        toggle: &inspector_groups::ToggleEffectGroup,
    ) -> bool {
        use inspector_groups::InspectorEffectOwner;

        let groups = match toggle.owner {
            InspectorEffectOwner::Effect { clip_id, effect_id } => {
                if self.selected_clip.is_none_or(|clip| clip.clip_id != clip_id) {
                    return false;
                }
                self.effects
                    .iter_mut()
                    .find(|effect| effect.effect_id == effect_id)
                    .and_then(|effect| effect.groups.as_mut())
            }
            InspectorEffectOwner::VideoTransition(id) => self
                .video_transition
                .as_mut()
                .filter(|transition| transition.transition_id == id)
                .and_then(|transition| transition.groups.as_mut()),
        };
        groups.is_some_and(|groups| groups.toggle(&toggle.group_id))
    }

    /// A rebuilt model can carry the last observed editability for the same
    /// owner while awaiting a frame. Any fresh observation takes precedence.
    pub(crate) fn retain_parameter_editability(&mut self, previous: &Self) {
        if let (Some(current), Some(prior)) =
            (&mut self.video_transition, &previous.video_transition)
            && current.transition_id == prior.transition_id
        {
            current.retain_parameter_editability(prior);
        }
        if self.selected_clip.map(|clip| clip.clip_id)
            != previous.selected_clip.map(|clip| clip.clip_id)
        {
            return;
        }
        for effect in &mut self.effects {
            let Some(view) = effect.native_author_view.as_ref() else {
                continue;
            };
            let Some(previous_effect) = previous.effects.iter().find(|previous_effect| {
                previous_effect.effect_id == effect.effect_id
                    && previous_effect.native_author_view.as_ref().is_some_and(|previous_view| {
                        previous_view.definition() == view.definition()
                    })
            }) else {
                continue;
            };
            if let (Some(groups), Some(previous_groups)) =
                (&mut effect.groups, &previous_effect.groups)
            {
                groups.retain_presentation(
                    previous_groups,
                    &mut effect.properties,
                    &effect.buttons,
                );
            }
            for property in &mut effect.properties {
                if property.native_enabled.is_none() {
                    property.native_enabled = previous_effect
                        .properties
                        .iter()
                        .find(|previous| previous.address == property.address)
                        .and_then(|previous| previous.native_enabled);
                }
            }
        }
    }

    pub fn from_app_state(state: &AppState, localizer: &Localizer) -> Self {
        Self::from_app_state_with_layer_curve(state, localizer, LayerCurveChannel::default())
    }

    fn from_app_state_with_layer_curve(
        state: &AppState,
        localizer: &Localizer,
        layer_curve_channel: LayerCurveChannel,
    ) -> Self {
        let Some(sequence) = state.active_sequence() else {
            return Self::empty();
        };
        if let Some(transition) = video_transitions::inspector_transition_model(state, localizer) {
            let mut model = Self::empty();
            model.empty_message = None;
            model.is_editable = state.video_transition_edit_available(transition.transition_id);
            model.edit_disabled_reason =
                (!model.is_editable).then(|| localizer.text("inspector-transition-track-locked"));
            model.video_transition = Some(transition);
            return model;
        }
        let Some(selection) = state.primary_selected_clip() else {
            return Self::empty();
        };
        let Some((resolved_selection, clip)) = clip_for_selection(sequence, &selection) else {
            return Self::empty();
        };

        let time = state.current_timeline_time().ok().flatten().unwrap_or(sequence.playhead);
        let clip_author_time = clip.clamped_visual_author_time(time).unwrap_or(clip.clip_time_in);
        let layer = resolved_selection
            .is_video_track
            .then(|| InspectorLayerModel::project(clip, clip_author_time));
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
                            timecode.then_some(paths.display_rate),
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
                            model.keyframe_state =
                                InspectorKeyframeState::from_property(property, clip_author_time);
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
            video_transition: None,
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
            repair_editor: state.selected_repair_editor(),
            is_editable,
            edit_disabled_reason: (!is_editable).then(|| localizer.text("inspector-track-locked")),
            enabled: !clip.is_disabled,
            blend_mode: resolved_selection
                .is_video_track
                .then(|| inspector_blend_mode_model(clip.blend_mode, localizer)),
            scale_linked: true,
            tint: clip
                .content
                .solid_color()
                .or_else(|| timeline_clip_color(clip, resolved_selection.is_video_track))
                .unwrap_or_else(|| current_theme().colors.media_video),
            shows_tint: clip.is_solid_color(),
            clip_actions: if resolved_selection.is_video_track
                && is_editable
                && state.selection.selected_clips.len() == 1
                && layer.as_ref().is_some_and(|layer| layer.parameters.scale.is_some())
            {
                super::extensions::ClipActions::project(state, localizer.locale())
            } else {
                None
            },
            layer,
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
            expanded: Default::default(),
            layer_curve_channel,
            layer_curve: resolved_selection
                .is_video_track
                .then(|| {
                    layer_curve_channel.project(
                        clip,
                        sequence.time_base(),
                        clip_author_time,
                        sequence.settings.resolution,
                    )
                })
                .flatten(),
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
            title_font_catalog: Default::default(),
            effects: {
                let ocio_catalog = std::cell::OnceCell::new();
                clip.effects
                    .iter()
                    .map(|effect| {
                        let definition = mondrian_effects::effect_definition(&effect.effect_type);
                        let properties: Vec<InspectorEffectPropertyModel> =
                            if mondrian_effects::tracking::baked_mesh::BakedMesh::is_baked(effect) {
                                // Baked destinations retain the effect row but have no measurement controls.
                                Vec::new()
                            } else {
                                let ocio_mode = (effect.effect_type
                                    == EffectType::OcioColorSpaceTransform)
                                    .then(|| {
                                        mondrian_effects::OcioTransformMode::from_node(effect)
                                            .unwrap_or(mondrian_effects::OcioTransformMode::Convert)
                                    });
                                let collage_grid = (effect.effect_type == EffectType::VideoCollage)
                                    .then(|| {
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

                                let mut properties = effect.properties.iter().collect::<Vec<_>>();
                                properties.sort_by(|(left_path, left), (right_path, right)| {
                                    left.descriptor
                                        .ui_metadata
                                        .display_order
                                        .unwrap_or(u32::MAX)
                                        .cmp(
                                            &right
                                                .descriptor
                                                .ui_metadata
                                                .display_order
                                                .unwrap_or(u32::MAX),
                                        )
                                        .then_with(|| left_path.cmp(right_path))
                                });
                                properties
                                    .into_iter()
                                    .filter(|(_, property)| {
                                        if let Some(mode) = ocio_mode {
                                            return property
                                                .descriptor
                                                .parameter_id()
                                                .as_str()
                                                .rsplit('.')
                                                .next()
                                                .is_some_and(|name| mode.uses(name));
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
                                        if ocio_mode.is_some()
                                            && matches!(model.value, PropertyValue::Text(_))
                                        {
                                            let catalog = ocio_catalog.get_or_init(|| {
                                                mondrian_core::OcioEffectCatalog::for_engine(
                                                    state.project_color_environment().engine(),
                                                )
                                                .unwrap_or_default()
                                            });
                                            project_ocio_choices(
                                                &mut model, effect, catalog, localizer,
                                            );
                                        }
                                        model
                                    })
                                    .collect()
                            };
                        let channel_matrix = (effect.effect_type == EffectType::ChannelMixer)
                            .then(|| project_channel_matrix(effect, &properties))
                            .flatten();
                        let mut model = InspectorEffectModel {
                            native_author_view: matches!(
                                effect.effect_type,
                                EffectType::External(_)
                            )
                            .then(|| {
                                state
                                    .native_visual_author_view(sequence.id, clip.id, effect.id)
                                    .ok()
                            })
                            .flatten(),
                            native_gui_controller: None,
                            effect_id: effect.id,
                            analysis: inspector_analysis::InspectorAnalysis::project(
                                state, sequence, clip, effect,
                            ),
                            label: localized_effect_name(&effect.effect_type, Some(localizer)),
                            enabled: effect.is_enabled,
                            has_image_inputs: definition.as_ref().is_some_and(|definition| {
                                !definition.image_input_declaration().is_empty()
                            }),
                            buttons: definition
                                .as_ref()
                                .map_or_else(Vec::new, |definition| definition.buttons().to_vec()),
                            groups: None,
                            properties,
                            channel_matrix,
                        };
                        if let Some(layout) =
                            definition.as_ref().and_then(|definition| definition.inspector_layout())
                        {
                            model.groups = Some(inspector_groups::InspectorEffectGroups::project(
                                layout.clone(),
                                &mut model.properties,
                                &model.buttons,
                            ));
                        }
                        model
                    })
                    .collect()
            },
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
        for curve in model.layer_curve.iter_mut().chain(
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
                .filter(|selection| {
                    selection.property.property == curve.property
                        && curve
                            .keys
                            .iter()
                            .any(|key| key.keyframe_id == Some(selection.keyframe_id))
                })
                .map(|selection| selection.keyframe_id)
                .collect();
        }
        model
    }

    pub fn empty() -> Self {
        Self {
            selected_clip: None,
            video_transition: None,
            empty_message: Some(AppMessage::new("inspector-empty-selection")),
            selected_effect_id: None,
            selected_mask_id: None,
            mask_editor: None,
            repair_editor: None,
            is_editable: false,
            edit_disabled_reason: None,
            enabled: false,
            blend_mode: None,
            layer: None,
            scale_linked: true,
            tint: Color::from_rgba8(128, 128, 128, 255),
            shows_tint: false,
            clip_actions: None,
            in_frame: 0.0,
            out_frame: 1.0,
            max_frame: 1.0,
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
        }
    }

    #[cfg(test)]
    pub fn demo() -> Self {
        Self {
            selected_clip: None,
            video_transition: None,
            empty_message: None,
            selected_effect_id: None,
            selected_mask_id: None,
            mask_editor: None,
            repair_editor: None,
            is_editable: false,
            edit_disabled_reason: None,
            enabled: true,
            blend_mode: None,
            layer: Some(InspectorLayerModel {
                position: [12.0, -8.0],
                opacity_percent: 72.0,
                ..InspectorLayerModel::default()
            }),
            scale_linked: true,
            tint: Color::from_rgba8(132, 180, 255, 220),
            shows_tint: true,
            clip_actions: None,
            in_frame: 0.0,
            out_frame: 96.0,
            max_frame: 240.0,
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
        }
    }
}

/// 导出 panel data independent from a concrete widget tree.
#[derive(Debug, Clone, PartialEq)]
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
    pub output_policy: mondrian_export::preset::ExportOutputPolicy,
    pub can_replace_output: bool,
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

/// Dynamic HDR delivery state shown by the Export dialog.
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

#[derive(Debug, Clone, PartialEq)]
pub struct ExportPresetOptionModel {
    pub id: BuiltinExportPreset,
    pub label: String,
    pub preset: ExportPreset,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportSequenceOptionModel {
    pub id: SequenceId,
    pub name: String,
    /// Source raster and frame rate shown below the sequence name.
    pub format: String,
    pub video_clips: usize,
    pub audio_clips: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExportJobModel {
    pub id: JobId,
    pub title: String,
    pub output_path: PathBuf,
    pub status: String,
    pub color_diagnostics: Option<String>,
    /// Frozen broadcaster-profile report summary, when QC was requested.
    pub broadcast_qc: Option<String>,
    pub progress_percent: u8,
    pub can_cancel: bool,
    pub can_retry: bool,
    /// Lifecycle used for ordering, action availability and compact queue labels.
    pub state: JobStatus,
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
            subtitle: if clip.effects.is_empty() {
                clip_label.to_string()
            } else {
                localizer.format(
                    "node-graph-clip-effects",
                    Some(&{
                        let mut args = fluent_bundle::FluentArgs::new();
                        args.set("clip", clip_label.as_str());
                        args.set("count", clip.effects.len() as i64);
                        args
                    }),
                )
            },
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
                label: export_preset_label(option.id, localizer),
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
                format: format!(
                    "{} × {} · {}",
                    sequence.settings.resolution.width,
                    sequence.settings.resolution.height,
                    frame_rate_label(sequence.settings.frame_rate),
                ),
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

        let jobs = Self::project_jobs(state, localizer);

        Self {
            locale: localizer.locale(),
            queue_count: jobs.len(),
            presets,
            selected_preset_idx,
            preset,
            preset_customized,
            sequences,
            selected_sequence_id,
            dynamic_hdr,
            range: state.export_draft.range,
            output_path: state.export_draft.output_path.clone(),
            output_policy: state.export_draft_output_policy(),
            can_replace_output: state.export_draft_hit_existing_output(),
            ancillary,
            ancillary_error,
            regulatory_pse: state.export_draft.regulatory_pse.clone(),
            delivery_error,
            status: state.status_hint().cloned(),
            can_clear_terminal_history: jobs.iter().any(|job| job.state.is_terminal()),
            jobs,
        }
    }

    fn project_jobs(state: &AppState, localizer: &Localizer) -> Vec<ExportJobModel> {
        let mut jobs: Vec<_> = state
            .export_jobs_snapshot()
            .into_iter()
            .map(|job| ExportJobModel {
                id: job.id,
                title: export_job_title(job.output_path.as_path()),
                output_path: job.output_path,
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
                can_cancel: job.status.can_cancel()
                    && job.publication
                        != mondrian_export::queue::ExportPublicationState::Committing,
                can_retry: job.can_retry,
                state: job.status,
            })
            .collect();
        // Queue order for work still to do, newest first only for history.
        jobs.sort_by_key(|job| match job.state {
            JobStatus::Running { .. } | JobStatus::Cancelling { .. } => 0,
            JobStatus::Pending => 1,
            _ => 2,
        });
        let finished = jobs.partition_point(|job| !job.state.is_terminal());
        jobs[finished..].reverse();
        jobs
    }

    pub(super) fn refresh_jobs(
        &mut self,
        state: &AppState,
        localizer: &Localizer,
    ) -> Vec<ExportJobModel> {
        let jobs = Self::project_jobs(state, localizer);
        self.queue_count = jobs.len();
        self.can_clear_terminal_history = jobs.iter().any(|job| job.state.is_terminal());
        std::mem::replace(&mut self.jobs, jobs)
    }

    fn form_error(&self) -> bool {
        self.delivery_error.is_some()
            || self.ancillary_error.is_some()
            || (!self.can_replace_output
                && self.status.as_ref().is_some_and(|(message, error)| {
                    *error && message.id == "status-export-blocked"
                }))
    }

    fn selected_preset(&self) -> Option<&ExportPreset> {
        (!self.presets.is_empty()).then_some(&self.preset)
    }

    fn can_enqueue(&self) -> bool {
        self.ready_for_output() && !self.output_path.trim().is_empty()
    }

    fn ready_for_output(&self) -> bool {
        self.can_choose_output() && self.delivery_error.is_none() && self.ancillary_error.is_none()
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
            localizer.message(message)
        } else if self.output_path.trim().is_empty() {
            localizer.text("export-status-select-output")
        } else if let Some((message, false)) = &self.status {
            localizer.message(message)
        } else {
            localizer.text("export-status-ready")
        }
    }

    /// Materialize a create-only snapshot for non-interactive callers. The
    /// product button uses EnqueueDraft to consume one-shot replacement
    /// authority and freeze large ANC payloads only at dispatch.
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
    // Tab factories retain one immutable snapshot for this dock generation.
    let models = Rc::new(models);
    match preset {
        WorkspacePreset::Editing | WorkspacePreset::Custom | WorkspacePreset::Named(_) => {
            editing_workspace(models)
        }
        WorkspacePreset::Color => color_workspace(models),
        WorkspacePreset::Audio => audio_workspace(models),
        WorkspacePreset::Compositing => compositing_workspace(models),
    }
}

/// Build an app UI dock tree from a persisted custom workspace layout.
pub fn build_dock_tree_from_layout(
    models: AppUiPanelModels,
    layout: &AppUiWorkspaceLayout,
) -> Option<DockSplitter> {
    let models = Rc::new(models);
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
    models: Rc<AppUiPanelModels>,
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

// Keep the ruler and the first three video lanes accessible on laptop displays.
fn preferred_timeline_height() -> f32 {
    let spacing = &current_theme().spacing;
    spacing.dock_header_compact_height
        + spacing.timeline_toolbar_height
        + spacing.timeline_ruler_height
        + spacing.timeline_track_height * 3.0
        + spacing.timeline_scrollbar_size
}

fn editing_workspace(models: Rc<AppUiPanelModels>) -> DockSplitter {
    let viewer_and_inspector = DockSplitter::new(
        SplitDirection::Horizontal,
        0.70,
        slot(PanelKind::Viewer, models.clone()),
        slot(PanelKind::Inspector, models.clone()),
    )
    .with_preferred_second_extent(current_theme().spacing.inspector_field_height * 8.0);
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
    .with_preferred_second_extent(preferred_timeline_height())
}

fn color_workspace(models: Rc<AppUiPanelModels>) -> DockSplitter {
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
    )
    .with_preferred_second_extent(preferred_timeline_height());
    DockSplitter::new(
        SplitDirection::Horizontal,
        0.72,
        Box::new(center),
        Box::new(right),
    )
}

fn audio_workspace(models: Rc<AppUiPanelModels>) -> DockSplitter {
    let upper = DockSplitter::new(
        SplitDirection::Horizontal,
        0.34,
        slot(PanelKind::Assets, models.clone()),
        slot(PanelKind::Viewer, models.clone()),
    );
    let lower = DockSplitter::new(
        SplitDirection::Horizontal,
        0.62,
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

fn compositing_workspace(models: Rc<AppUiPanelModels>) -> DockSplitter {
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

/// Build a dock tree using built-in demo panel fixtures.
#[cfg(test)]
pub fn build_demo_dock_tree() -> DockSplitter {
    build_dock_tree(AppUiPanelModels::demo())
}

fn slot(kind: PanelKind, models: Rc<AppUiPanelModels>) -> Box<dyn Widget> {
    slot_with_hidden_tabs(kind, models, &[])
}

fn slot_with_hidden_tabs(
    kind: PanelKind,
    models: Rc<AppUiPanelModels>,
    hidden_tabs: &[PanelKind],
) -> Box<dyn Widget> {
    slot_with_tabs(visible_tabs_for_slot(kind, hidden_tabs), models)
}

fn slot_with_tabs(mut tab_kinds: Vec<PanelKind>, models: Rc<AppUiPanelModels>) -> Box<dyn Widget> {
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
    let timeline_annotation = tab_kinds
        .contains(&PanelKind::Timeline)
        .then(|| models.timeline.playhead_label());
    let mut panel = DockPanel::new(owner, tabs, move |kind, _active| {
        panel_content_for_slot(kind, &models)
    })
    .with_compact_header(tab_kinds.as_slice() == [PanelKind::Timeline]);
    if let Some(annotation) = timeline_annotation {
        panel = panel.with_header_annotation(PanelKind::Timeline, &annotation);
    }
    Box::new(panel.on_panel_drop(|panel, target, area, tab_index| {
        app_shell_relocate_panel_action(AppShellRelocatePanelPayload {
            panel,
            target,
            area: dock_drop_area_payload(area),
            tab_index,
        })
    }))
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

fn panel_content_for_slot(kind: PanelKind, models: &AppUiPanelModels) -> Box<dyn Widget> {
    match kind {
        PanelKind::Assets => Box::new(ScrollView::new(Some(Box::new(asset_grid(&models.assets))))),
        PanelKind::Effects => Box::new(effect_panel_list(&models.effects)),
        PanelKind::Viewer => viewer_panel_content(&models.viewer, models.locale),
        PanelKind::Scopes => Box::new(scopes_panel(&models.scopes, models.locale)),
        PanelKind::Timeline => {
            let localizer =
                Localizer::new(models.locale).expect("bundled UI catalogs must be valid");
            Box::new(timeline_panel(&models.timeline, &localizer))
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
        PanelKind::Extension(id) => models.extensions.widget(id, models.locale),
    }
}

fn scopes_panel(model: &ScopesPanelModel, locale: AppUiLocale) -> VideoScopesSurface {
    let localizer = Localizer::new(locale).expect("bundled UI catalogs must be valid");
    let surface = VideoScopesSurface::new()
        .with_waiting_label(localizer.text("scopes-waiting"))
        .with_tool_labels(|id| localizer.text(id))
        .with_settings(model.settings, model.signal_color_space)
        .on_settings_changed(app_shell_scopes_settings_changed_action);
    match model.textures.clone() {
        Some(textures) => surface.with_textures(textures),
        None => surface,
    }
}

fn viewer_source_action(
    source_id: mondrian_core::SequenceId,
    command: ViewerSourceCommand,
) -> Action {
    ProductAction::Viewer(ViewerProductAction::ControlSource(
        ViewerSourceControlPayload { source_id, command },
    ))
    .into_external_action()
}

// Pointer navigation is normalized to screen geometry; the selected evaluation
// coordinate is always an integer. The adjacent NumberInput also permits exact
// keyboard access to every frame, independent of the scrub track's resolution.
fn source_frame_at_scrub_ratio(last_frame: i64, ratio: f32) -> i64 {
    if last_frame <= 0 || !ratio.is_finite() || ratio <= 0.0 {
        0
    } else if ratio >= 1.0 {
        last_frame
    } else {
        ((f64::from(ratio) * last_frame as f64).round() as i64).clamp(0, last_frame)
    }
}

pub(super) fn configure_viewer_power_window(
    surface: &mut ViewerSurface,
    window: Option<&ViewerPowerWindowModel>,
) {
    surface.replace_power_window_projection(window.map(|window| {
        let target = window.target;
        let author_time = window.author_time;
        let sequence_from_source = window.overlay.sequence_from_source;
        let original = mask_shape_from_viewer(window.overlay.shape.clone());
        let action: Box<mondrian_ui_widgets::ViewerPowerWindowAction> = Box::new(move |shape| {
            MaskEditorAction::action(
                target,
                MaskEditorEdit::WriteShape {
                    author_time,
                    sequence_from_source,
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

fn viewer_panel_content(model: &ViewerPanelModel, locale: AppUiLocale) -> Box<dyn Widget> {
    let viewer = Box::new(viewer_panel(model));
    let Some(source) = model.source.as_ref() else {
        return viewer;
    };
    let source_id = source.id;
    let localizer = Localizer::new(locale).expect("bundled UI catalogs must be valid");
    let control = |label: String, command| {
        FlexChild::fixed(Box::new(
            Button::new(label)
                .enabled(source.available || command == ViewerSourceCommand::ReturnProgram)
                .on_click(viewer_source_action(source_id, command)),
        ))
    };
    let spacing = &current_theme().spacing;
    let header = FlexContainer::row(vec![
        FlexChild::flex(
            Box::new(Label::new(format!(
                "{} · {}",
                localizer.text("viewer-source"),
                model.title
            ))),
            1.0,
        ),
        control(
            localizer.text("viewer-source-return"),
            ViewerSourceCommand::ReturnProgram,
        ),
    ])
    .with_gap(spacing.sm);
    let mut frame_input = NumberInput::new(source.frame, 0, source.last_frame)
        .with_width(spacing.interact_height * 3.0)
        .with_step(1)
        .enabled(source.available)
        .on_change(move |frame| {
            viewer_source_action(source_id, ViewerSourceCommand::Seek { frame })
        });
    frame_input.set_accessible_name(Some(localizer.text("viewer-source-frame")));
    frame_input.set_control_inspection_key(Some(source.frame_control_key()));
    let marks = FlexContainer::row(vec![
        FlexChild::fixed(Box::new(Label::new(localizer.text("viewer-source-frame")))),
        FlexChild::flex(Box::new(frame_input), 1.0),
        control(
            localizer.text("viewer-source-in"),
            ViewerSourceCommand::MarkIn,
        ),
        control(
            localizer.text("viewer-source-out"),
            ViewerSourceCommand::MarkOut,
        ),
        control(
            localizer.text("viewer-source-clear"),
            ViewerSourceCommand::ClearMarks,
        ),
    ])
    .with_gap(spacing.sm);
    let range_label = format!(
        "{} {}   {} {}",
        localizer.text("viewer-source-in"),
        source.in_label,
        localizer.text("viewer-source-out"),
        source.out_label
    );
    let target_names = if source.target_names.is_empty() {
        localizer.text("viewer-source-no-targets")
    } else {
        source.target_names.join(" · ")
    };
    let edit = |key, command, enabled| {
        FlexChild::fixed(Box::new(
            Button::new(localizer.text(key))
                .enabled(enabled)
                .on_click(viewer_source_action(source_id, command)),
        ))
    };
    let edits = FlexContainer::row(vec![
        FlexChild::flex(
            Box::new(Label::new(format!(
                "{} · {target_names}",
                localizer.text("viewer-source-targets")
            ))),
            1.0,
        ),
        edit(
            "viewer-source-insert",
            ViewerSourceCommand::Insert,
            source.insert_enabled,
        ),
        edit(
            "viewer-source-overwrite",
            ViewerSourceCommand::Overwrite,
            source.overwrite_enabled,
        ),
    ])
    .with_gap(spacing.sm);
    let last_frame = source.last_frame;
    let last_pointer_frame = std::cell::Cell::new(None::<i64>);
    let mut scrub = Slider::new(source.scrub_ratio(), 0.0, 1.0)
        .with_control_inspection_key(Some(source.scrub_control_key()))
        .with_step((1.0 / last_frame.max(1) as f32).max(f32::EPSILON))
        .enabled(source.available && last_frame > 0)
        .on_edit(move |edit, ratio| {
            let frame = source_frame_at_scrub_ratio(last_frame, ratio);
            let (gesture, phase) = match edit {
                ValueEdit::Single => {
                    return Some(viewer_source_action(
                        source_id,
                        ViewerSourceCommand::Seek { frame },
                    ))
                }
                ValueEdit::Begin(gesture) => {
                    last_pointer_frame.set(Some(frame));
                    (gesture, ViewerSourceScrubPhase::Begin { frame })
                }
                ValueEdit::Update(gesture) => {
                    if last_pointer_frame.get().is_some_and(|last| {
                        frame.abs_diff(last)
                            < mondrian_ui_widgets::timeline_view::DRAG_SEEK_COALESCE_FRAMES as u64
                    }) {
                        return None;
                    }
                    last_pointer_frame.set(Some(frame));
                    (gesture, ViewerSourceScrubPhase::Update { frame })
                }
                ValueEdit::Finish(gesture) => {
                    last_pointer_frame.set(None);
                    (gesture, ViewerSourceScrubPhase::Finish { frame })
                }
                ValueEdit::Cancel(gesture) => {
                    last_pointer_frame.set(None);
                    (gesture, ViewerSourceScrubPhase::Cancel)
                }
            };
            Some(viewer_source_action(
                source_id,
                ViewerSourceCommand::Scrub { gesture, phase },
            ))
        });
    scrub.set_accessible_name(Some(localizer.text("viewer-source-scrub")));
    let chrome = FlexContainer::column(vec![
        FlexChild::fixed(Box::new(header)),
        FlexChild::fixed(Box::new(marks)),
        FlexChild::fixed(Box::new(scrub)),
        FlexChild::fixed(Box::new(Label::new(range_label))),
        FlexChild::fixed(Box::new(edits)),
    ])
    .with_gap(spacing.xs)
    .with_padding(spacing.xs);
    Box::new(
        FlexContainer::column(vec![
            FlexChild::fixed(Box::new(chrome)),
            FlexChild::flex(viewer, 1.0),
        ])
        .with_align_items(AlignItems::Stretch),
    )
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
        .with_preview_quality(
            model.preview_quality_label.clone(),
            model.reduced_preview_quality_label.as_deref(),
        )
        .with_canvas_background(model.canvas_background)
        .playing(model.playing)
        .enabled(model.enabled && model.source.as_ref().is_none_or(|source| source.available))
        .playback_available(model.source.as_ref().is_none_or(|source| source.available))
        .on_control({
            let source_id = model.source.as_ref().map(|source| source.id);
            move |control| match source_id {
                Some(source_id) => viewer_source_action(
                    source_id,
                    match control {
                        ViewerControl::MarkIn => ViewerSourceCommand::MarkIn,
                        ViewerControl::MarkOut => ViewerSourceCommand::MarkOut,
                        ViewerControl::JumpStart => ViewerSourceCommand::JumpStart,
                        ViewerControl::StepBack => ViewerSourceCommand::StepBack,
                        ViewerControl::StepForward => ViewerSourceCommand::StepForward,
                        ViewerControl::JumpEnd => ViewerSourceCommand::JumpEnd,
                        ViewerControl::PlayPause => ViewerSourceCommand::TogglePlayback,
                    },
                ),
                None => viewer_control_action(control),
            }
        })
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
    reshape::configure(&mut surface, model.reshape.as_ref());
    configure_qualifier_picker(&mut surface, model.qualifier_picker);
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
    if let (Ok(play), Ok(pause)) = (AppIcon::Play.vector_icon(), AppIcon::Pause.vector_icon()) {
        surface = surface.with_play_pause_icons(play, pause);
    }
    for (control, icon) in [
        (ViewerControl::JumpStart, AppIcon::JumpStart),
        (ViewerControl::StepBack, AppIcon::StepBack),
        (ViewerControl::StepForward, AppIcon::StepForward),
        (ViewerControl::JumpEnd, AppIcon::JumpEnd),
    ] {
        if let Ok(vector_icon) = icon.vector_icon() {
            surface = surface.with_control_icon(control, vector_icon);
        }
    }
    surface
}

fn with_timeline_toolbar_icons(mut timeline: TimelineView) -> TimelineView {
    for (slot, icon) in [
        (TimelineToolbarIconSlot::SelectTool, AppIcon::Pointer),
        (TimelineToolbarIconSlot::BladeTool, AppIcon::Cut),
        (TimelineToolbarIconSlot::Snapping, AppIcon::Magnet),
        (TimelineToolbarIconSlot::Undo, AppIcon::Undo),
        (TimelineToolbarIconSlot::Redo, AppIcon::Redo),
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

fn asset_grid_item_from_asset(
    asset: AssetRecord,
    thumbnails: Option<&dyn AssetThumbnailSource>,
    proxy_mode: bool,
    proxy_project_enabled: bool,
    generation: ProxyGenerationPresentation,
    input_pipeline: Option<&AppShellInputColorPipelineDiagnostics>,
    localizer: Option<&Localizer>,
) -> AssetGridItem {
    let badge = asset_kind_badge(&asset.kind, localizer);
    let accent = asset_kind_accent(&asset.kind);
    let icon = asset_kind_icon(&asset.kind);
    use crate::app::thumbnail_service::{AssetFileStatus, AssetProxyStatus};
    let source_status = thumbnails.map_or(AssetFileStatus::Unobserved, |source| {
        source.source_status(&asset)
    });
    let thumbnail_state = thumbnails.map(|source| source.thumbnail_for_asset(&asset));
    let proxy_requested = proxy_mode && matches!(asset.kind, AssetKind::Video);
    let proxy_status = thumbnails.map(|source| source.proxy_status(&asset)).unwrap_or_default();
    let proxy_action = if proxy_requested
        && proxy_project_enabled
        && matches!(&source_status, AssetFileStatus::Present(fingerprint) if fingerprint.authorizes_reuse())
        && proxy_status != AssetProxyStatus::Ready
    {
        match generation {
            ProxyGenerationPresentation::WaitingForResources { can_prioritize: true } => Some(
                asset_text(localizer, "asset-prioritize-proxy", "优先生成代理"),
            ),
            _ if !generation.is_active()
                && (matches!(
                    proxy_status,
                    AssetProxyStatus::Missing
                        | AssetProxyStatus::Stale
                        | AssetProxyStatus::Unavailable(_)
                ) || matches!(generation, ProxyGenerationPresentation::Failed(_))) =>
            {
                Some(asset_text(localizer, "asset-retry-proxy", "重新生成代理"))
            }
            _ => None,
        }
    } else {
        None
    };
    let context_menu_items = asset_grid_asset_context_menu_items(
        &asset,
        proxy_mode,
        proxy_project_enabled,
        proxy_action,
        input_pipeline,
        localizer,
    );
    let duration_label = asset
        .media_probe()
        .map(|probe| asset_duration_label(probe.duration))
        .unwrap_or_default();
    let activate = if matches!(
        asset.kind,
        AssetKind::Video | AssetKind::StillImage | AssetKind::Audio
    ) && asset.media_probe().is_some()
    {
        ProductAction::Viewer(ViewerProductAction::OpenSource(AssetTargetPayload {
            asset_id: asset.id,
        }))
        .into_external_action()
    } else {
        assets_prepare_drag_action(AssetsPrepareDragPayload { asset_id: asset.id })
    };
    let mut item = AssetGridItem::new(asset.id.to_string(), asset.name, accent)
        .with_subtitle(duration_label)
        .with_badge(badge)
        .with_drag_payload(DragPayload::Asset(asset.id))
        .with_activate_action(activate)
        .with_context_menu(context_menu_items)
        .renamable(true);
    match source_status {
        AssetFileStatus::Missing => {
            item = item.with_badge_tone(
                asset_text(localizer, "asset-offline", "离线"),
                AssetGridBadgeTone::Warning,
            );
        }
        AssetFileStatus::Unavailable(detail) => {
            item = item.with_detail(detail).with_badge_tone(
                asset_text(localizer, "asset-source-unavailable", "无法访问"),
                AssetGridBadgeTone::Warning,
            );
        }
        AssetFileStatus::WorkerUnavailable => {
            item = item.with_badge_tone(
                asset_text(localizer, "asset-source-unavailable", "无法访问"),
                AssetGridBadgeTone::Warning,
            );
        }
        AssetFileStatus::Present(_) | AssetFileStatus::Unobserved
            if proxy_requested && !proxy_project_enabled =>
        {
            item = item.with_detail(asset_text(
                localizer,
                "asset-proxy-project-disabled",
                "项目已关闭代理",
            ));
        }
        AssetFileStatus::Present(_) | AssetFileStatus::Unobserved if proxy_requested => {
            let (id, fallback, tone) = match (proxy_status, generation) {
                (AssetProxyStatus::Ready, _) => {
                    ("asset-proxy-ready", "代理就绪", AssetGridBadgeTone::Success)
                }
                (_, ProxyGenerationPresentation::WaitingForResources { .. }) => (
                    "asset-proxy-waiting",
                    "代理等待资源",
                    AssetGridBadgeTone::Accent,
                ),
                (_, ProxyGenerationPresentation::Queued) => (
                    "asset-proxy-queued",
                    "代理排队中",
                    AssetGridBadgeTone::Accent,
                ),
                (_, ProxyGenerationPresentation::Running) => (
                    "asset-proxy-generating",
                    "代理生成中",
                    AssetGridBadgeTone::Accent,
                ),
                (_, ProxyGenerationPresentation::Yielding) => (
                    "asset-proxy-yielding",
                    "代理暂停中",
                    AssetGridBadgeTone::Accent,
                ),
                (_, ProxyGenerationPresentation::Failed(detail)) => {
                    item = item.with_detail(detail);
                    (
                        "asset-proxy-failed",
                        "代理生成失败",
                        AssetGridBadgeTone::Error,
                    )
                }
                (AssetProxyStatus::Missing, _) => (
                    "asset-proxy-missing",
                    "代理未生成",
                    AssetGridBadgeTone::Warning,
                ),
                (AssetProxyStatus::Stale, _) => (
                    "asset-proxy-stale",
                    "代理已过期",
                    AssetGridBadgeTone::Warning,
                ),
                (AssetProxyStatus::Unavailable(detail), _) => {
                    item = item.with_detail(detail);
                    (
                        "asset-proxy-unavailable",
                        "代理不可用",
                        AssetGridBadgeTone::Warning,
                    )
                }
                (AssetProxyStatus::Checking | AssetProxyStatus::NotRequested, _) => (
                    "asset-proxy-requested",
                    "代理模式",
                    AssetGridBadgeTone::Accent,
                ),
            };
            let label = asset_text(localizer, id, fallback);
            item = if tone == AssetGridBadgeTone::Success {
                item.with_detail(label)
            } else {
                item.with_badge_tone(label, tone)
            };
        }
        _ => {}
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
    proxy_project_enabled: bool,
    proxy_action: Option<String>,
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
        items.push(asset_menu_item(
            MenuItem::new(
                asset_text(localizer, "asset-relink", "重新链接媒体..."),
                app_shell_relink_asset_dialog_action(AppShellRelinkAssetDialogPayload {
                    asset_id: asset.id,
                }),
            ),
            AppIcon::Import,
        ));
        // Per-Asset proxy mode is a persisted preference, including while
        // the file is offline. Actual readiness and retry are separate facts.
        if matches!(asset.kind, AssetKind::Video) {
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
            let item = MenuItem::new(
                label,
                assets_set_proxy_mode_action(AssetsSetProxyModePayload {
                    asset_id: asset.id,
                    enabled,
                }),
            );
            if proxy_mode || proxy_project_enabled {
                items.push(asset_menu_item(item, AppIcon::Film));
            }
            if !proxy_project_enabled {
                items.push(asset_menu_item(
                    MenuItem::new(
                        asset_text(localizer, "asset-project-proxy-settings", "项目代理设置…"),
                        crate::app::ui_actions::app_shell_project_settings_action(),
                    ),
                    AppIcon::Film,
                ));
            }
        }
        if let Some(label) = proxy_action {
            items.push(asset_menu_item(
                MenuItem::new(
                    label,
                    ProductAction::Asset(
                        crate::app::product_action::AssetProductAction::RetryProxy(
                            AssetTargetPayload { asset_id: asset.id },
                        ),
                    )
                    .into_external_action(),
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

/// Browser projection combines author proxy intent with the existing generation
/// configuration. Color and revision admission remain in the media services.
#[derive(Clone, Copy)]
enum AssetProxyProjection<'a> {
    State(&'a AppState),
    Intent(Option<&'a BTreeSet<AssetId>>),
}

impl AssetProxyProjection<'_> {
    fn project_enabled(self) -> bool {
        match self {
            Self::State(state) => state.project_settings().proxy_enabled,
            Self::Intent(_) => true,
        }
    }

    fn enabled(self, id: AssetId) -> bool {
        match self {
            Self::State(state) => state.proxy_mode_assets().contains(&id),
            Self::Intent(ids) => ids.is_some_and(|ids| ids.contains(&id)),
        }
    }

    fn demands<'a>(
        self,
        assets: impl Iterator<Item = &'a AssetRecord>,
    ) -> Vec<crate::app::thumbnail_service::AssetSourceDemand<'a>> {
        use crate::app::proxy_generation::{
            resolve_app_state_proxy_input_color, resolve_asset_proxy_color_contract,
        };
        use crate::app::thumbnail_service::{AssetProxyRequest, AssetSourceDemand};

        let context = match self {
            Self::State(state)
                if self.project_enabled() && !state.proxy_mode_assets().is_empty() =>
            {
                let config = state
                    .proxy_config()
                    .freeze_cache_root()
                    .map(std::sync::Arc::new)
                    .map_err(|error| error.to_string());
                let color = resolve_app_state_proxy_input_color(state);
                let revisions = state
                    .proxy_generation_diagnostics()
                    .terminal_records
                    .into_iter()
                    .map(|record| (record.asset_id, record.terminal_sequence))
                    .collect::<HashMap<AssetId, u64>>();
                Some((config, color, revisions))
            }
            _ => None,
        };
        assets
            .map(|asset| {
                let proxy = match &context {
                    Some((config, color, revisions))
                        if self.enabled(asset.id) && matches!(asset.kind, AssetKind::Video) =>
                    {
                        let contract = config.as_ref().and_then(|config| {
                            let color = color.as_ref()?;
                            Ok((config, color))
                        });
                        match contract {
                            Ok((config, color)) => {
                                match resolve_asset_proxy_color_contract(asset, color) {
                                    Ok(color) => AssetProxyRequest::Check {
                                        config: config.clone(),
                                        color,
                                        terminal_sequence: revisions
                                            .get(&asset.id)
                                            .copied()
                                            .unwrap_or_default(),
                                    },
                                    Err(detail) => AssetProxyRequest::Unavailable(detail),
                                }
                            }
                            Err(detail) => AssetProxyRequest::Unavailable(detail.clone()),
                        }
                    }
                    _ => AssetProxyRequest::NotRequested,
                };
                AssetSourceDemand { asset, proxy }
            })
            .collect()
    }
}

fn asset_grid_items_from_library_records(
    folders: &[FolderRecord],
    assets: Vec<AssetRecord>,
    current_folder: Option<&FolderRecord>,
    thumbnails: Option<&dyn AssetThumbnailSource>,
    proxy: AssetProxyProjection<'_>,
    input_pipeline: Option<&AppShellInputColorPipelineDiagnostics>,
    localizer: Option<&Localizer>,
) -> Vec<AssetGridItem> {
    let mut items =
        Vec::with_capacity(folders.len() + assets.len() + usize::from(current_folder.is_some()));
    let parent_id = current_folder.map(|folder| folder.id.as_str());
    let mut attempts = HashMap::new();
    if let Some(source) = thumbnails {
        let visible = assets.iter().filter(|asset| asset.folder_id.as_deref() == parent_id);
        let demands = proxy.demands(visible);
        source.reconcile_file_sources(&demands);
        if let AssetProxyProjection::State(state) = proxy {
            use crate::app::thumbnail_service::{AssetFileStatus, AssetProxyRequest};
            for demand in &demands {
                if let AssetProxyRequest::Check { config, color, .. } = &demand.proxy
                    && let AssetFileStatus::Present(fingerprint) =
                        source.source_status(demand.asset)
                    && let Some(path) = demand.asset.file_path()
                {
                    let attempt = state.proxy_generation_presentation(
                        demand.asset.id,
                        path,
                        fingerprint,
                        config,
                        *color,
                    );
                    if attempt != ProxyGenerationPresentation::Idle {
                        attempts.insert(demand.asset.id, attempt);
                    }
                }
            }
        }
    }
    let mut direct_counts = HashMap::<&str, usize>::new();
    for parent in folders
        .iter()
        .filter_map(|folder| folder.parent_id.as_deref())
        .chain(assets.iter().filter_map(|asset| asset.folder_id.as_deref()))
    {
        *direct_counts.entry(parent).or_default() += 1;
    }
    if let Some(folder) = current_folder {
        items.push(asset_grid_parent_item(folder.parent_id.clone(), localizer));
    }
    for folder in folders.iter().filter(|folder| folder.parent_id.as_deref() == parent_id) {
        let item_count = direct_counts.get(folder.id.as_str()).copied().unwrap_or_default();
        items.push(asset_grid_item_from_folder(folder, item_count, localizer));
    }
    drop(direct_counts);
    items.extend(
        assets
            .into_iter()
            .filter(|asset| asset.folder_id.as_deref() == parent_id)
            .map(|asset| {
                let proxy_mode = proxy.enabled(asset.id);
                let generation = attempts.remove(&asset.id).unwrap_or_default();
                asset_grid_item_from_asset(
                    asset,
                    thumbnails,
                    proxy_mode,
                    proxy.project_enabled(),
                    generation,
                    input_pipeline,
                    localizer,
                )
            }),
    );
    items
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

pub(super) fn native_audio_layout_label(layout: &ChannelLayout, localizer: &Localizer) -> String {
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

fn effect_panel_list(model: &PanelListModel) -> PanelList {
    let mut items = model.items.clone();
    if let Ok(icon) = AppIcon::Effect.vector_icon() {
        for item in &mut items {
            if item.tree_id.is_none() && !item.disabled && item.icon.is_none() {
                item.icon = Some(icon.clone());
            }
        }
    }
    let mut list = PanelList::new(model.title.clone(), items)
        .with_subtitle(model.subtitle.clone())
        .with_embedded_panel_chrome()
        .with_empty_state_copy(&model.empty_state_copy[0], &model.empty_state_copy[1])
        .with_row_height(current_theme().spacing.inspector_transform_row_height);
    if let Some(placeholder) = &model.filter_placeholder {
        list = list.with_filter_icon(placeholder.clone(), AppIcon::Search.vector_icon().ok());
    }
    if let (Ok(collapsed), Ok(expanded)) = (
        AppIcon::CaretRight.vector_icon(),
        AppIcon::CaretDown.vector_icon(),
    ) {
        list = list.with_tree_icons(collapsed, expanded);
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
        .with_rename_label(&model.rename_label)
        .on_rename(asset_grid_rename_action);
    if !model.items.is_empty()
        && let Some(placeholder) = &model.filter_placeholder
    {
        grid = grid.with_filter_icon(placeholder.clone(), AppIcon::Search.vector_icon().ok());
    }
    if model.accepts_file_drop {
        if let Ok(icon) = AppIcon::Import.vector_icon() {
            grid = grid.with_empty_state_icon(icon);
        }
        grid = grid.on_empty_activate(app_shell_import_media_dialog_action_with_target(
            ImportMediaDialogPayload { folder_id: model.current_folder_id.clone() },
        ));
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
                    asset_menu_item(
                        MenuItem::new(
                            asset_text(localizer, "sequence-new-menu", "新建序列…"),
                            super::project_prompt::action(super::project_prompt::NEW),
                        ),
                        AppIcon::Film,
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

fn node_graph_panel(model: &NodeGraphPanelModel) -> NodeGraphView {
    let selected_clip = model.selected_clip;
    let node_targets = model.node_targets.clone();
    let mut graph = NodeGraphView::new(model.nodes.clone(), model.edges.clone())
        .with_title("")
        .on_select(move |node_id| node_graph_node_action(selected_clip, &node_targets, node_id));
    if model.nodes.is_empty() {
        graph = graph.with_empty_message(model.subtitle.clone()).disabled();
    } else {
        graph = graph.with_subtitle(model.subtitle.clone());
    }
    if let Some(selected_node_id) = &model.selected_node_id {
        graph = graph.with_selected_node(selected_node_id.clone());
    }
    graph
}

#[cfg(test)]
fn demo_panel_action(name: &str) -> Action {
    Action::Custom {
        namespace: "ui.demo_panel".into(),
        name: name.into(),
        payload: serde_json::Value::Null,
    }
}

mod inspector_analysis;
pub(super) mod inspector_groups;
pub(super) mod parametric_editor;
pub(super) mod reshape;
pub(super) use timeline_panel::default_clip_label;
mod export_panel;
use export_panel::*;
mod details;
pub(super) use details::{DetailDialog, DetailPage, OPEN_DETAILS};
mod timeline_panel;
use timeline_panel::*;

mod property_panels;
pub(super) use property_panels::{InspectorGroup, TOGGLE_INSPECTOR_GROUP};
mod layer_curves;
pub(super) use layer_curves::{LayerCurves, OPEN_LAYER_CURVES};
mod timeline_markers;
use property_panels::*;
pub(super) use property_panels::{inspector_panel, replace_inspector_button_row};
pub(crate) use property_panels::{
    replace_inspector_effect_parameter_rows, replace_inspector_transition_parameter_rows,
    update_inspector_choice_widget, update_inspector_layer_widgets, update_inspector_title_widgets,
};
mod video_transitions;

#[cfg(test)]
mod tests;
