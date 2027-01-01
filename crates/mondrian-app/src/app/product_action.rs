//! Closed product Actions and the external custom-action Adapter.
//!
//! Product code dispatches and admits the typed algebra in this Module.
//! `Action::Custom` remains an external transport for reusable Widgets,
//! scripting, and future Extension Adapters; it is decoded only at this seam.

mod visual_mask;

pub use visual_mask::*;

use std::path::PathBuf;

use mondrian_core::automation::AnimationParameterAddress;
/// Shared canonical value-edit contract used by all product parameter owners.
pub use mondrian_core::automation::ParameterValueWrite;
#[cfg(test)]
use mondrian_core::automation::PropertyValue;
use mondrian_core::effect_data::EffectType;
use mondrian_core::timeline_data::AssetMediaInterpretation;
use mondrian_core::types::{
    AssetId, AudioProcessorInstanceId, AudioSourceComponentId, BlendMode, ClipId, EffectId,
    FramePosition, GeneratedAssetKind, JobId, KeyframeId, SequenceId, TrackId, VideoTransitionId,
};
use mondrian_core::{
    Color, GalleryColorStatistics, GalleryStillId, GalleryStillRaster, GradeDefinitionId,
    GradeGraph, GradeVersionId, ProjectColorEnvironment, ProjectSettings, TimeScale, TimelineTime,
    TimelineTimeRange,
};
use mondrian_editor_state::Action;
use mondrian_export::preset::{BuiltinExportPreset, ExportPreset, TimelineExportRange};
use mondrian_timeline::{
    clip::Clip,
    sequence::{Sequence, SequenceSettings},
    AudioAutomationEditRequest, AudioChannelStripEditRequest, AudioComponentEditRequest,
    AudioProcessorRackEditRequest, AudioRoutingEditRequest, DynamicHdrAuthorEdit, EffectImageInput,
    EffectRelativePlacement, GradeScope, RangeEditKind, TrackRelativePlacement,
};
use serde::{Deserialize, Serialize};

use super::exporting::TimelineExportRequest;
use super::{clip_selection_unit, AppState, CrashRecoveryCandidate};

/// External custom-action namespace for Timeline product operations.
pub const TIMELINE_NAMESPACE: &str = "ui.timeline";

/// External action name for selecting one Timeline Clip.
pub const TIMELINE_SELECT_CLIP: &str = "select_clip";
/// External action name for moving one Timeline Clip.
pub const TIMELINE_MOVE_CLIP: &str = "move_clip";
/// External action name for trimming one or more Timeline Clips.
pub const TIMELINE_TRIM_CLIPS: &str = "trim_clips";
/// Commit one stable-operand timeline precision gesture.
pub const TIMELINE_PRECISION_EDIT: &str = "precision_edit";
/// External action name for seeking the active Timeline.
pub const TIMELINE_SEEK: &str = "seek";
/// External action name for setting one exact active-Sequence In/Out point.
pub const TIMELINE_SET_IN_OUT_POINT: &str = "set_in_out_point";
/// External action name for clearing the active Sequence In/Out range.
pub const TIMELINE_CLEAR_IN_OUT_POINTS: &str = "clear_in_out_points";
/// External action name for applying Lift or Extract to the active In/Out range.
pub const TIMELINE_APPLY_RANGE_EDIT: &str = "apply_range_edit";
/// External action name for editing the current Timeline Clip selection.
pub const TIMELINE_EDIT_SELECTION: &str = "edit_selection";
/// External action name for creating a generated Basic Title at the current edit range.
pub const TIMELINE_CREATE_BASIC_TITLE: &str = "create_basic_title";
pub const TIMELINE_CREATE_TIMECODE_TITLE: &str = "create_timecode_title";
pub const TIMELINE_CREATE_NUMBERS_TITLE: &str = "create_numbers_title";
pub const TIMELINE_CREATE_CLIP_INFO_TITLE: &str = "create_clip_info_title";
pub const TIMELINE_CREATE_METADATA_BURN_IN: &str = "create_metadata_burn_in";
/// External action name for placing one Asset on a stable Timeline Track.
pub const TIMELINE_PLACE_ASSET: &str = "place_asset";
pub const TIMELINE_PLACE_FILE: &str = "place_file";
/// External action name for inserting one Asset through an explicit edit scope.
pub const TIMELINE_INSERT_ASSET: &str = "insert_asset";
/// External action name for replacing the current Clip selection with a nested Sequence.
pub const TIMELINE_PRECOMPOSE_SELECTION: &str = "precompose_selection";

/// External custom-action namespace for Timeline Track operations.
pub const TRACK_NAMESPACE: &str = "ui.track";

/// External action name for adding one video or audio Track.
pub const TRACK_ADD: &str = "add";
/// External action name for moving one Track relative to a stable same-kind anchor.
pub const TRACK_MOVE: &str = "move";
/// External action name for changing one persistent Track control.
pub const TRACK_SET_AUTHOR_CONTROL: &str = "set_author_control";
/// External action name for changing one open-Session edit-policy control.
pub const TRACK_SET_EDIT_POLICY: &str = "set_edit_policy";

/// External custom-action namespace for Sequence-owned visual Transitions.
pub const VIDEO_TRANSITION_NAMESPACE: &str = "ui.video_transition";

/// External action name for selecting one visual Transition.
pub const VIDEO_TRANSITION_SELECT: &str = "select";
/// External action name for creating a product-default Cross Dissolve.
pub const VIDEO_TRANSITION_CREATE_CROSS_DISSOLVE: &str = "create_cross_dissolve";
/// External action name for creating a registered Sequence-owned Transition.
pub const VIDEO_TRANSITION_CREATE_REGISTERED: &str = "create_registered";
/// External action name for editing one original Transition parameter.
pub const VIDEO_TRANSITION_SET_PARAMETER_VALUE: &str = "set_parameter_value";
pub const VIDEO_TRANSITION_PRESS_BUTTON: &str = "press_button";
/// External action name for toggling a key in the owning Sequence clock.
pub const VIDEO_TRANSITION_TOGGLE_CURRENT_KEY: &str = "toggle_current_key";
/// Exact numeric keys in Sequence time.
pub const VIDEO_TRANSITION_EDIT_NUMERIC_CURVE: &str = "edit_numeric_curve";
/// Focused key clipboard operation on a real Transition parameter.
pub const VIDEO_TRANSITION_CURVE_CLIPBOARD: &str = "curve_clipboard";
/// External action name for changing one visual Transition's exact author range.
pub const VIDEO_TRANSITION_SET_RANGE: &str = "set_range";
/// External action name for removing one visual Transition.
pub const VIDEO_TRANSITION_REMOVE: &str = "remove";

/// External custom-action namespace for Viewer product operations.
pub const VIEWER_NAMESPACE: &str = "ui.viewer";

/// External action name for changing the active Sequence preview scale.
pub const VIEWER_SET_PREVIEW_RESOLUTION_SCALE: &str = "set_preview_resolution_scale";
pub const VIEWER_OPEN_SOURCE: &str = "open_source";
pub const VIEWER_CONTROL_SOURCE: &str = "control_source";
/// External custom-action namespace for Clip authoring operations.
pub const CLIP_NAMESPACE: &str = "ui.clip";

/// External action name for changing one Clip enabled state.
pub const CLIP_SET_ENABLED: &str = "set_enabled";
/// External action name for changing one Solid Color Clip's source color.
pub const CLIP_SET_SOLID_COLOR: &str = "set_solid_color";
/// External action name for choosing one video Clip's compositing mode.
pub const CLIP_SET_BLEND_MODE: &str = "set_blend_mode";
/// External action name for changing one Clip or linked group to an exact signed rate.
pub const CLIP_SET_RATE: &str = "set_rate";
/// External action name for holding one video Clip at an exact Sequence frame.
pub const CLIP_HOLD_FRAME: &str = "hold_frame";
/// External action name for atomically writing stable-address Clip parameters.
pub const CLIP_WRITE_PARAMETER_VALUES: &str = "write_parameter_values";
/// One transaction across multiple clips on the active sequence.
pub const CLIP_WRITE_PARAMETER_BATCH: &str = "write_parameter_batch";
pub(crate) const MAX_ATOMIC_PARAMETER_WRITES: usize = 32;
/// External action name for editing one numeric Clip curve by stable identity.
pub const CLIP_EDIT_NUMERIC_CURVE: &str = "edit_numeric_curve";
/// Toggle one complete intrinsic property key at current author time.
pub const CLIP_TOGGLE_CURRENT_KEY: &str = "toggle_current_key";
/// Clipboard command for one exact Clip-contained curve.
pub const CLIP_CURVE_CLIPBOARD: &str = "curve_clipboard";

/// External custom-action namespace for Project product operations.
pub const PROJECT_NAMESPACE: &str = "ui.project";

/// External action name for creating a Project with explicit settings.
pub const PROJECT_CREATE_WITH_SETTINGS: &str = "create_with_settings";
/// External action name for replacing the template copied into future Sequences.
pub const PROJECT_UPDATE_NEW_SEQUENCE_DEFAULTS: &str = "update_new_sequence_defaults";
/// External action name for atomically replacing the Project-wide color engine.
pub const PROJECT_UPDATE_COLOR_ENVIRONMENT: &str = "update_color_environment";
/// External action name for one atomic edit of project preferences.
pub const PROJECT_UPDATE_SETTINGS: &str = "update_settings";
/// Retry a failed recovery-point write without manually saving the project.
pub const PROJECT_RETRY_AUTOSAVE: &str = "retry_autosave";
/// External action name for recovering a Project from an autosave snapshot.
pub const PROJECT_RECOVER_FROM_AUTOSAVE: &str = "recover_from_autosave";

/// External custom-action namespace for Sequence product operations.
pub const SEQUENCE_NAMESPACE: &str = "ui.sequence";

/// External action name for returning from a nested Sequence to its parent.
pub const SEQUENCE_RETURN_TO_PARENT: &str = "return_to_parent";
/// External action name for making the active Sequence the Project default.
pub const SEQUENCE_SET_ACTIVE_DEFAULT: &str = "set_active_default";
/// External action name for creating a new Sequence from Project defaults.
pub const SEQUENCE_NEW: &str = "new";
/// External action for creating a named Sequence, optionally from an existing one.
pub const SEQUENCE_CREATE_NAMED: &str = "create_named";
/// External action name for switching the active Sequence.
pub const SEQUENCE_SWITCH_ACTIVE: &str = "switch_active";
/// External action name for entering a nested Sequence from the active parent.
pub const SEQUENCE_OPEN_NESTED: &str = "open_nested";
/// External action name for duplicating a Sequence.
pub const SEQUENCE_DUPLICATE: &str = "duplicate";
/// External action name for deleting a Sequence.
pub const SEQUENCE_DELETE: &str = "delete";
/// External action name for updating Sequence identity and settings.
pub const SEQUENCE_UPDATE_SETTINGS: &str = "update_settings";
/// Replace or explicitly clear the Sequence's sole constant musical reference.
pub const SEQUENCE_SET_MUSICAL_TIME_REFERENCE: &str = "set_musical_time_reference";

/// External custom-action namespace for Export product operations.
pub const EXPORT_NAMESPACE: &str = "ui.export";

/// External action name for updating the app-session Export draft.
pub const EXPORT_EDIT_DRAFT: &str = "edit_draft";
/// External action name for admitting an immutable Timeline Export Snapshot.
pub const EXPORT_ENQUEUE: &str = "enqueue";
/// Freeze and enqueue the current application-owned export draft on dispatch.
pub const EXPORT_ENQUEUE_DRAFT: &str = "enqueue_draft";
/// External action name for requesting cancellation of one Export attempt.
pub const EXPORT_CANCEL: &str = "cancel";
pub const EXPORT_RETRY: &str = "retry";
/// External action name for clearing bounded terminal Export evidence.
pub const EXPORT_CLEAR_TERMINAL_HISTORY: &str = "clear_terminal_history";

/// External custom-action namespace for visual Effect authoring operations.
pub const VISUAL_EFFECT_NAMESPACE: &str = "ui.visual_effect";

/// External action name for inserting one registered visual Effect on a Clip.
pub const VISUAL_EFFECT_ADD_TO_CLIP: &str = "add_to_clip";
/// External action name for installing a selected OpenFX Filter bundle.
pub const VISUAL_EFFECT_INSTALL_OPENFX_BUNDLE: &str = "install_openfx_bundle";
/// External action name for selecting one visual Effect instance.
pub const VISUAL_EFFECT_SELECT: &str = "select";
/// External action name for changing one visual Effect enabled state.
pub const VISUAL_EFFECT_SET_ENABLED: &str = "set_enabled";
/// External action name for analyzing the Clip's original media for a Stabilizer.
pub const VISUAL_EFFECT_ANALYZE_STABILIZATION: &str = "analyze_stabilization";
/// External action name for cancelling a Stabilizer analysis.
pub const VISUAL_EFFECT_CANCEL_STABILIZATION: &str = "cancel_stabilization";
/// Measure the original Clip raster at the selected point tracker's exact samples.
pub const VISUAL_EFFECT_ANALYZE_POINT_TRACKING: &str = "analyze_point_tracking";
/// Cancel the specified point analysis.
pub const VISUAL_EFFECT_CANCEL_POINT_TRACKING: &str = "cancel_point_tracking";
/// Publish the measured motion to another layer in the same Sequence.
pub const VISUAL_EFFECT_BAKE_POINT_TRACK: &str = "bake_point_track";
/// Measure the motion requested by the effect using the original clip.
pub const VISUAL_EFFECT_ANALYZE_MOTION: &str = "analyze_motion";
/// Cancel a planar, rolling shutter or framing analysis.
pub const VISUAL_EFFECT_CANCEL_MOTION: &str = "cancel_motion";
/// Bake the verified, complete shot sequence into the active scene camera.
pub const VISUAL_EFFECT_BAKE_CAMERA: &str = "bake_camera";
/// Transfer one verified surface onto another clip.
pub const VISUAL_EFFECT_BAKE_PLANAR_TRACK: &str = "bake_planar_track";
/// Trigger one declared effect button.
pub const VISUAL_EFFECT_PRESS_BUTTON: &str = "press_button";
/// External action name for replacing one visual Effect's named image inputs.
pub const VISUAL_EFFECT_SET_IMAGE_INPUTS: &str = "set_image_inputs";
/// External action name for removing one visual Effect instance.
pub const VISUAL_EFFECT_REMOVE: &str = "remove";
/// External action name for moving one visual Effect relative to another instance.
pub const VISUAL_EFFECT_REORDER: &str = "reorder";
/// External action name for writing one stable-address visual Effect parameter.
pub const VISUAL_EFFECT_SET_PARAMETER_VALUE: &str = "set_parameter_value";
/// External action name for editing a visual Effect numeric curve by stable key identity.
pub const VISUAL_EFFECT_EDIT_NUMERIC_CURVE: &str = "edit_numeric_curve";
/// External action name for toggling a key at the current Effect author time.
pub const VISUAL_EFFECT_TOGGLE_CURRENT_KEY: &str = "toggle_current_key";
/// External action name for resetting the twelve Channel Mixer weights to identity.
pub const VISUAL_EFFECT_RESET_CHANNEL_MIXER_MATRIX: &str = "reset_channel_mixer_matrix";

/// External custom-action namespace for Sequence grading hierarchy.
pub const GRADE_NAMESPACE: &str = "ui.grade";
pub const GRADE_CREATE_DEFINITION: &str = "create_definition";
pub const GRADE_ASSIGN: &str = "assign";
pub const GRADE_CREATE_GROUP: &str = "create_group";
pub const GRADE_ADD_VERSION: &str = "add_version";
pub const GRADE_ACTIVATE_VERSION: &str = "activate_version";
pub const GRADE_REPLACE_ACTIVE_GRAPH: &str = "replace_active_graph";
pub const GRADE_ADD_EFFECT: &str = "add_effect";

/// External custom-action namespace for Sequence Dynamic HDR authoring.
pub const DYNAMIC_HDR_NAMESPACE: &str = "ui.dynamic_hdr";
/// External action name for one atomic Dynamic HDR author edit.
pub const DYNAMIC_HDR_APPLY_EDIT: &str = "apply_edit";

/// External custom-action namespace for the Project color Gallery.
pub const GALLERY_NAMESPACE: &str = "ui.gallery";
pub const GALLERY_CAPTURE_STILL: &str = "capture_still";
pub const GALLERY_RENAME_STILL: &str = "rename_still";
pub const GALLERY_REMOVE_STILL: &str = "remove_still";
pub const GALLERY_SET_COMPARISON: &str = "set_comparison";
pub const GALLERY_APPLY_SHOT_MATCH: &str = "apply_shot_match";

/// External custom-action namespace for Sequence audio authoring operations.
pub const AUDIO_NAMESPACE: &str = "ui.audio";

/// External read-only processor input control operation.
pub const AUDIO_QUERY_PROCESSOR_INPUTS: &str = "query_processor_inputs";

/// External author action for connecting a current observed processor input.
pub const AUDIO_CONNECT_PROCESSOR_INPUT: &str = "connect_processor_input";
/// Rewire one retained input Route using the current observed native contract.
pub const AUDIO_REWIRE_PROCESSOR_INPUT: &str = "rewire_processor_input";

/// External action name for one atomic Audio Processor Rack edit.
pub const AUDIO_EDIT_PROCESSOR_RACK: &str = "edit_processor_rack";
/// External action name for inserting one product-visible built-in Processor.
pub const AUDIO_INSERT_BUILT_IN_PROCESSOR: &str = "insert_built_in_processor";
/// External action name for registering one selected CLAP library in this session.
pub const AUDIO_INSTALL_CLAP_LIBRARY: &str = "install_clap_library";
/// External action name for inserting one installed CLAP processor.
pub const AUDIO_INSERT_CLAP_PROCESSOR: &str = "insert_clap_processor";
pub const AUDIO_REBIND_CLAP_PROCESSOR: &str = "rebind_clap_processor";
pub const AUDIO_INSTALL_VST3_PLUGIN: &str = "install_vst3_plugin";
pub const AUDIO_INSERT_VST3_PROCESSOR: &str = "insert_vst3_processor";
pub const AUDIO_REBIND_VST3_PROCESSOR: &str = "rebind_vst3_processor";
/// External action name for one normative Channel Strip edit.
pub const AUDIO_EDIT_CHANNEL_STRIP: &str = "edit_channel_strip";
/// External action name for one atomic Bus/Route graph edit.
pub const AUDIO_EDIT_ROUTING: &str = "edit_routing";
/// External action name for one stable-address audio automation edit.
pub const AUDIO_EDIT_AUTOMATION: &str = "edit_automation";
/// External action name for focused audio curve clipboard operations.
pub const AUDIO_CURVE_CLIPBOARD: &str = "curve_clipboard";
/// External action name for one placement-local Audio Component edit.
pub const AUDIO_EDIT_COMPONENT: &str = "edit_component";
/// External action name for one open-Session Track solo change.
pub const AUDIO_SET_TRACK_SOLO: &str = "set_track_solo";
/// External action name for navigating an Inspector Scope occurrence without authoring.
pub const AUDIO_SELECT_SCOPE_OCCURRENCE: &str = "select_scope_occurrence";
/// External action for one exact native editor product surface.
pub const AUDIO_NATIVE_EDITOR: &str = "native_editor";
/// Explicit single-row native presentation query; never an author transaction.
pub const AUDIO_QUERY_NATIVE_PARAMETER: &str = "query_native_parameter";

/// External custom-action namespace for Project Asset Library operations.
pub const ASSET_NAMESPACE: &str = "ui.asset";

/// External action name for preparing one Asset for Timeline drag/drop.
pub const ASSET_PREPARE_DRAG: &str = "prepare_drag";
/// External action name for re-probing one Asset's audio Component evidence.
pub const ASSET_REFRESH_AUDIO_COMPONENTS: &str = "refresh_audio_components";
/// External action name for repairing one stable audio Component binding.
pub const ASSET_REBIND_AUDIO_COMPONENT: &str = "rebind_audio_component";
/// External action name for creating one generated Asset.
pub const ASSET_CREATE_GENERATED: &str = "create_generated";
/// External action name for creating one Asset Library folder.
pub const ASSET_CREATE_FOLDER: &str = "create_folder";
/// External action name for importing files into the Asset Library.
pub const ASSET_IMPORT_FILES: &str = "import_files";
/// External action name for relinking one Asset to a replacement file.
pub const ASSET_RELINK: &str = "relink";
/// External action for deciding a pending relink against a specific candidate.
pub const ASSET_DECIDE_RELINK: &str = "decide_relink";
/// External action name for changing persistent media interpretation.
pub const ASSET_SET_INTERPRETATION: &str = "set_interpretation";
/// External action name for renaming one Asset.
pub const ASSET_RENAME: &str = "rename";
/// External action name for renaming one Asset Library folder.
pub const ASSET_RENAME_FOLDER: &str = "rename_folder";
/// External action name for changing one Asset's proxy preference.
pub const ASSET_SET_PROXY_MODE: &str = "set_proxy_mode";
pub const ASSET_RETRY_PROXY: &str = "retry_proxy";
/// External action name for retiring Assets and deleting Library folders atomically.
pub const ASSET_REMOVE_ENTRIES: &str = "remove_entries";
/// External action name for moving Assets and folders atomically.
pub const ASSET_MOVE_ENTRIES: &str = "move_entries";

/// One closed product operation accepted by the App composition root.
///
/// Additional product domains may extend this algebra without making their
/// internal authoring or execution state part of the UI Interface.
#[derive(Debug, Clone, PartialEq)]
pub enum ProductAction {
    /// An operation owned by the active Timeline Interface.
    Timeline(TimelineProductAction),
    /// An operation owned by one Timeline Track or its editor-session policy.
    Track(TrackProductAction),
    /// An operation owned by a Sequence-local visual Transition.
    VideoTransition(VideoTransitionProductAction),
    /// An operation owned by Sequence audio authoring.
    Audio(AudioProductAction),
    /// An operation owned by the Project Asset Library Interface.
    Asset(AssetProductAction),
    /// An operation owned by the Viewer product Interface.
    Viewer(ViewerProductAction),
    /// An operation owned by one Timeline Clip's authoring Interface.
    Clip(ClipProductAction),
    /// An operation owned by the Project lifecycle or authoring Interface.
    Project(ProjectProductAction),
    /// An operation owned by the Sequence management Interface.
    Sequence(SequenceProductAction),
    /// An operation owned by Export draft or execution orchestration.
    Export(ExportProductAction),
    /// An operation owned by Clip-local visual Effect authoring or selection.
    VisualEffect(VisualEffectProductAction),
    /// An operation owned by Sequence grading hierarchy authoring.
    Grade(GradeProductAction),
    /// An operation owned by the Sequence Dynamic HDR Program Interface.
    DynamicHdr(DynamicHdrAuthorEdit),
    /// An operation owned by the Project Gallery and Viewer comparison session.
    Gallery(GalleryProductAction),
    /// An operation owned by Clip-local visual Mask authoring or selection.
    VisualMask(VisualMaskProductAction),
}

/// Closed Project Asset Library operations.
#[derive(Debug, Clone, PartialEq)]
pub enum AssetProductAction {
    /// Prepare one validated Asset for a Timeline placement gesture.
    PrepareDrag(AssetTargetPayload),
    /// Re-probe physical audio stream evidence without changing logical identity.
    RefreshAudioComponents(AssetTargetPayload),
    /// Repair one stable logical audio Component's physical binding.
    RebindAudioComponent(AssetAudioComponentRebindPayload),
    /// Create one generated Asset in a Library folder or at root.
    CreateGenerated(AssetCreateGeneratedPayload),
    /// Create one Library folder under an optional parent.
    CreateFolder(AssetCreateFolderPayload),
    /// Import one or more files into a Library folder or at root.
    ImportFiles(Box<AssetImportFilesPayload>),
    /// Relink one stable Asset identity to a replacement file.
    Relink(AssetRelinkPayload),
    /// Accept or decline one prepared replacement with conflicting probe facts.
    DecideRelink(AssetRelinkDecision),
    /// Replace one Asset's persistent media interpretation.
    SetInterpretation(AssetSetInterpretationPayload),
    /// Rename one Asset.
    Rename(AssetRenamePayload),
    /// Rename one Library folder.
    RenameFolder(AssetRenameFolderPayload),
    /// Change one video Asset's proxy preference.
    SetProxyMode(AssetSetProxyModePayload),
    /// Explicitly retry generation for an existing proxy-mode video Asset.
    RetryProxy(AssetTargetPayload),
    /// Atomically retire visible Asset memberships and delete Library folders.
    RemoveEntries(Box<AssetLibrarySelectionPayload>),
    /// Atomically move Asset memberships and folders to one destination.
    MoveEntries(Box<AssetLibraryMovePayload>),
}

/// Closed Project lifecycle and authoring operations.
#[derive(Debug, Clone, PartialEq)]
pub enum ProjectProductAction {
    /// Create one Project at an explicitly selected publication path.
    CreateWithSettings(ProjectCreateWithSettingsPayload),
    /// Replace the complete template copied into future Sequences.
    UpdateNewSequenceDefaults(ProjectUpdateNewSequenceDefaultsPayload),
    /// Atomically replace the Project-wide color engine.
    UpdateColorEnvironment(ProjectUpdateColorEnvironmentPayload),
    /// Update proxy policy and color engine in a single undo step.
    UpdateSettings(ProjectUpdateSettingsPayload),
    /// Retry the current Session's failed autosave using a fresh snapshot.
    RetryAutosave,
    /// Recover one exact durable autosave candidate.
    RecoverFromAutosave(ProjectRecoverFromAutosavePayload),
}

/// Closed Sequence management operations.
#[derive(Debug, Clone, PartialEq)]
pub enum SequenceProductAction {
    /// Return from a nested Sequence to its parent.
    ReturnToParent,
    /// Make the active Sequence the Project default.
    SetActiveDefault,
    /// Create a new Sequence from Project defaults.
    New,
    /// Create or fork a Sequence and assign the chosen name in one edit.
    CreateNamed(SequenceCreateNamedPayload),
    /// Switch the active Sequence.
    SwitchActive(SequenceTargetPayload),
    /// Enter one child Sequence referenced by the active parent Timeline.
    OpenNested(SequenceTargetPayload),
    /// Duplicate one Sequence with fresh author identities.
    Duplicate(SequenceTargetPayload),
    /// Delete one Sequence when author references permit it.
    Delete(SequenceTargetPayload),
    /// Replace one Sequence's name and complete settings atomically.
    UpdateSettings(Box<SequenceUpdateSettingsPayload>),
    /// Edit musical time without replacing unrelated Sequence settings or audio state.
    SetMusicalTimeReference(SequenceSetMusicalTimeReferencePayload),
}

/// Closed Export draft and execution operations.
#[derive(Debug, Clone, PartialEq)]
pub enum ExportProductAction {
    /// Apply one exact edit to the app-session Export draft.
    EditDraft(Box<ExportDraftEdit>),
    /// Admit one immutable Timeline Export request.
    Enqueue(Box<TimelineExportRequest>),
    /// Freeze current draft state once, at the user's enqueue action boundary.
    EnqueueDraft,
    /// Request cancellation for one retained Export attempt.
    Cancel(JobId),
    /// Retry a reversible terminal attempt with its immutable input.
    Retry(ExportRetryPayload),
    /// Remove all retained terminal Export evidence.
    ClearTerminalHistory,
}

/// Closed visual Effect installation, authoring, and selection operations.
#[derive(Debug, Clone, PartialEq)]
pub enum VisualEffectProductAction {
    /// Discover and register exactly the selected context from one bundle.
    InstallOpenFxBundle(VisualEffectInstallOpenFxBundlePayload),
    /// Instantiate one currently registered definition and append it to a Clip.
    AddToClip(VisualEffectAddToClipPayload),
    /// Select one existing Effect instance in the App selection scope.
    Select(VisualEffectTargetPayload),
    /// Change whether one Effect instance participates in rendering.
    SetEnabled(VisualEffectSetEnabledPayload),
    /// Analyze the Clip's original media for one Stabilizer instance.
    AnalyzeStabilization(VisualEffectTargetPayload),
    /// Cancel the matching running analysis, including queued publication.
    CancelStabilization(VisualEffectTargetPayload),
    /// Measure point tracks for one original video Clip.
    AnalyzePointTracking(VisualEffectTargetPayload),
    /// Cancel a point request before publication.
    CancelPointTracking(VisualEffectTargetPayload),
    /// Transfer a saved track into target transform animation.
    BakePointTrack(VisualEffectBakeTrackPayload),
    /// Start analysis, resolving the algorithm on the live effect.
    AnalyzeMotion(VisualEffectTargetPayload),
    /// Stop only the matching analysis.
    CancelMotion(VisualEffectTargetPayload),
    /// Replace the sequence camera with the verified clip observations.
    BakeCamera(VisualEffectTargetPayload),
    /// Bake surface measurements to a target in the same sequence.
    BakePlanarTrack(VisualEffectBakeTrackPayload),
    /// Run a button on the currently presented instance.
    PressButton(VisualEffectPressButtonPayload),
    /// Replace the named image connections owned by one Clip effect.
    SetImageInputs(VisualEffectSetImageInputsPayload),
    /// Remove one Effect instance from its Clip.
    Remove(VisualEffectTargetPayload),
    /// Move one Effect relative to another stable instance identity.
    Reorder(VisualEffectReorderPayload),
    /// Write one parameter value through its stable author instance address.
    SetParameterValue(Box<VisualEffectSetParameterValuePayload>),
    /// Edit one floating-point parameter curve using a stable Effect and key identity.
    EditNumericCurve(Box<VisualEffectEditNumericCurvePayload>),
    /// Toggle a key at the current author time without lossy UI time quantization.
    ToggleCurrentKey(VisualEffectParameterTargetPayload),
    /// Reset the twelve Channel Mixer weights to identity as one author transaction.
    ResetChannelMixerMatrix(VisualEffectTargetPayload),
}

/// Closed Sequence grading hierarchy operations.
#[derive(Debug, Clone, PartialEq)]
pub enum GradeProductAction {
    CreateDefinition(GradeCreateDefinitionPayload),
    Assign(GradeAssignPayload),
    CreateGroup(GradeCreateGroupPayload),
    AddVersion(GradeAddVersionPayload),
    ActivateVersion(GradeActivateVersionPayload),
    ReplaceActiveGraph(Box<GradeReplaceActiveGraphPayload>),
    AddEffect(GradeAddEffectPayload),
}

/// Closed Project Gallery and Shot Match operations.
#[derive(Debug, Clone, PartialEq)]
pub enum GalleryProductAction {
    CaptureStill(Box<GalleryCaptureStillPayload>),
    RenameStill(GalleryRenameStillPayload),
    RemoveStill(GalleryStillTargetPayload),
    SetComparison(GallerySetComparisonPayload),
    ApplyShotMatch(Box<GalleryApplyShotMatchPayload>),
}

/// Closed authoring operations on Timeline Clips.
#[derive(Debug, Clone, PartialEq)]
pub enum ClipProductAction {
    /// Change whether one Clip participates in picture or sound execution.
    SetEnabled(ClipSetEnabledPayload),
    /// Change the generated source color of one Solid Color Clip.
    SetSolidColor(ClipSetSolidColorPayload),
    /// Set or clear one video Clip's override of the owning Track blend mode.
    SetBlendMode(ClipSetBlendModePayload),
    /// Set an exact nonzero forward or reverse source-time rate.
    SetRate(ClipSetRatePayload),
    /// Hold a video Clip at the picture selected on the Sequence grid.
    HoldFrame(ClipHoldFramePayload),
    /// Atomically write one or more persistent Clip-owned parameters.
    WriteParameterValues(Box<ClipWriteParameterValuesPayload>),
    /// One duplicate-free group per clip. All writes share the same sequence time.
    WriteParameterBatch(Vec<ClipWriteParameterValuesPayload>),
    /// Insert, edit, or remove one complete numeric key by stable identity.
    EditNumericCurve(Box<ClipEditNumericCurvePayload>),
    /// Toggle one complete scalar or vector intrinsic key at the current author time.
    ToggleCurrentKey(ClipParameterTargetPayload),
    /// Copy or paste keys using the explicit focused curve target.
    CurveClipboard(Box<ClipCurveClipboardPayload>),
}

/// Closed Viewer operations that mutate product state.
#[derive(Debug, Clone, PartialEq)]
pub enum ViewerProductAction {
    /// Change the active Sequence's authored preview resolution scale.
    SetPreviewResolutionScale(ViewerSetPreviewResolutionScalePayload),
    /// Open a transient source monitor for a file Asset.
    OpenSource(AssetTargetPayload),
    /// Control the exact currently displayed source session.
    ControlSource(ViewerSourceControlPayload),
}

/// Inspection commands addressed to a particular derived source graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewerSourceCommand {
    ReturnProgram,
    TogglePlayback,
    Insert,
    Overwrite,
    Seek {
        frame: i64,
    },
    Scrub {
        gesture: mondrian_core::AuthoringGestureId,
        phase: ViewerSourceScrubPhase,
    },
    StepBack,
    StepForward,
    JumpStart,
    JumpEnd,
    MarkIn,
    MarkOut,
    ClearMarks,
}

/// Input interaction boundaries for a transient frame seek.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewerSourceScrubPhase {
    Begin { frame: i64 },
    Update { frame: i64 },
    Finish { frame: i64 },
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewerSourceControlPayload {
    pub source_id: SequenceId,
    pub command: ViewerSourceCommand,
}

/// Closed Sequence audio authoring operations.
#[derive(Debug, Clone, PartialEq)]
pub enum AudioProductAction {
    /// Open or close the exact selected native author surface.
    NativeEditor(AudioNativeEditorPayload),
    /// Read one currently selected native-owned parameter without adopting it.
    QueryNativeParameter(AudioNativeParameterQueryPayload),
    /// Navigate a shared Scope curve using an explicit Component occurrence.
    SelectScopeOccurrence(AudioScopeOccurrencePayload),
    /// Query or cancel transient processor input observation.
    QueryProcessorInputs(AudioProcessorInputQueryPayload),
    /// Connect a source only to an exact current observed auxiliary input.
    ConnectProcessorInput(AudioProcessorInputConnectionPayload),
    /// Atomically replace a retained Route source without losing controls.
    RewireProcessorInput(AudioProcessorInputRewirePayload),
    /// Change one transient Track audition flag without mutating author state.
    SetTrackSolo(AudioTrackSoloPayload),
    /// Apply one exact owner-time curve mutation.
    EditAutomation(AudioAutomationEditRequest),
    /// Capture or paste complete keys through the sole transient clipboard.
    CurveClipboard(Box<AudioCurveClipboardPayload>),
    /// Apply one stable-address placement-local Component mutation.
    EditComponent(AudioComponentEditRequest),
    /// Apply one stable-address Rack mutation in one author transaction.
    EditProcessorRack(AudioProcessorRackEditRequest),
    /// Resolve and insert one canonical product-visible built-in Processor.
    InsertBuiltInProcessor(AudioProcessorInsertBuiltInPayload),
    /// Discover a selected library in an isolated helper and publish its definitions.
    InstallClapLibrary(AudioInstallClapLibraryPayload),
    /// Probe and insert an installed native processor in one author transaction.
    InsertClapProcessor(AudioProcessorInsertClapPayload),
    /// Re-probe an installed CLAP binary and explicitly update one authored instance.
    RebindClapProcessor(AudioProcessorRebindClapPayload),
    /// Discover the effect classes in a selected VST3 file or directory bundle.
    InstallVst3Plugin(AudioInstallVst3PluginPayload),
    /// Probe and insert an installed VST3 class in one author transaction.
    InsertVst3Processor(AudioProcessorInsertVst3Payload),
    /// Re-probe and explicitly rebind an authored VST3 instance.
    RebindVst3Processor(AudioProcessorRebindVst3Payload),
    /// Apply one Track, Bus, or Program Output Channel Strip mutation.
    EditChannelStrip(AudioChannelStripEditRequest),
    /// Apply one Bus/Route graph mutation.
    EditRouting(AudioRoutingEditRequest),
}

/// Closed high-frequency Timeline interaction operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimelineProductAction {
    /// Select one Clip through the App-owned selection policy.
    SelectClip(TimelineSelectClipPayload),
    /// Move one Clip through the App-owned edit transaction.
    MoveClip(TimelineMoveClipPayload),
    /// Trim one or more Clip edges through one App-owned edit transaction.
    TrimClips(TimelineTrimClipsPayload),
    /// Apply one explicit Roll, Slip, or Slide gesture.
    PrecisionEdit(TimelinePrecisionEditPayload),
    /// Seek the active Timeline through the transport Interface.
    Seek(TimelineSeekPayload),
    /// Set one exact In/Out point in the active Sequence author domain.
    SetInOutPoint(TimelineSetInOutPointPayload),
    /// Clear the active Sequence's authored In/Out range.
    ClearInOutPoints,
    /// Resolve current edit policy and apply one atomic Lift or Extract.
    ApplyRangeEdit(RangeEditKind),
    /// Apply one selection-scoped editorial intent against current Session state.
    EditSelection(TimelineSelectionEdit),
    /// Create one generated Basic Title using current edit state.
    CreateBasicTitle,
    CreateTimecodeTitle,
    CreateNumbersTitle,
    CreateClipInfoTitle,
    CreateMetadataBurnIn,
    /// Place one Asset on one stable Track at an explicit evaluation coordinate.
    PlaceAsset(TimelineDropAssetPayload),
    /// Probe and atomically place one external file on a Track.
    PlaceFile(TimelineDropFilePayload),
    /// Insert one Asset through an exact author-time edit scope.
    InsertAsset(Box<TimelineInsertAssetPayload>),
    /// Replace the current Clip selection with one nested Sequence atomically.
    PrecomposeSelection(TimelinePrecomposeSelectionPayload),
}

/// Closed editorial operations whose operands are the current Clip selection.
///
/// Selection identity and playhead position are resolved at dispatch so a
/// retained Widget action cannot carry stale Track or Clip projections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineSelectionEdit {
    /// Form one synchronization Link Group from the current selection.
    LinkClips,
    /// Remove current selection members from their Link Groups.
    UnlinkClips,
    /// Trim every selected Clip edge to the current playhead.
    TrimClipsToPlayhead {
        /// Selected edge; Out is interpreted as the playhead's exclusive frame.
        edge: TimelineTrimPayloadEdge,
    },
    /// Roll the cut adjacent to the primary selected Clip and its linked endpoints.
    RollCutToPlayhead,
    /// Shift selected source windows by a signed number of Sequence frame durations.
    SlipClipsByFrames {
        /// Signed displacement on the active Sequence's frame grid.
        delta_frames: i64,
    },
    /// Slide the selected adjacent placements with their outer cut edges.
    SlideClipsByFrames {
        /// Signed displacement on the active Sequence's frame grid.
        delta_frames: i64,
    },
    /// Change whether every selected Clip participates in execution.
    SetClipsEnabled {
        /// Requested enabled state for the complete selection.
        enabled: bool,
    },
}

/// Closed operations addressed to Timeline Tracks by stable identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrackProductAction {
    /// Add one Track of a supported media kind to the active Sequence.
    Add(TrackAddPayload),
    /// Move one Track relative to a stable same-kind anchor.
    Move(TrackMovePayload),
    /// Change one persistent author control in a single Author Transaction.
    SetAuthorControl(TrackSetAuthorControlPayload),
    /// Change one transient editor-session targeting policy.
    SetEditPolicy(TrackSetEditPolicyPayload),
}

/// Closed operations owned by Sequence-local visual Transitions.
#[derive(Debug, Clone, PartialEq)]
pub enum VideoTransitionProductAction {
    /// Select one existing Transition in the App selection scope.
    Select(VideoTransitionTargetPayload),
    /// Create the product-default Cross Dissolve on an adjacent Clip pair.
    CreateCrossDissolve(VideoTransitionCreateCrossDissolvePayload),
    /// Create one registered Transition with explicit Sequence-local geometry.
    CreateRegistered(VideoTransitionCreateRegisteredPayload),
    /// Write a complete/sparse value or restore the original parameter default.
    SetParameterValue(Box<VideoTransitionSetParameterValuePayload>),
    /// Request a button pulse on the presented native Transition.
    PressButton(VideoTransitionPressButtonPayload),
    /// Toggle one parameter key at the exact Sequence time.
    ToggleCurrentKey(VideoTransitionParameterTargetPayload),
    /// Edit stable keys without a Clip or render-span clamp.
    EditNumericCurve(Box<VideoTransitionEditNumericCurvePayload>),
    /// Reuse the sole app clipboard without a fabricated Clip owner.
    CurveClipboard(Box<VideoTransitionCurveClipboardPayload>),
    /// Change one Transition's exact Sequence-local author range.
    SetRange(VideoTransitionSetRangePayload),
    /// Remove one Transition through a single author transaction.
    Remove(VideoTransitionTargetPayload),
}

/// Failure to decode a recognized external custom Action.
///
/// Unknown namespaces and names are not errors: they return `None` from
/// [`ProductAction::decode_external`] so an owning legacy or Extension Adapter may
/// inspect them. A recognized product name with a malformed payload fails
/// closed and must never fall through to another interpretation.
#[derive(Debug, thiserror::Error)]
#[error("invalid payload for recognized product action {namespace}.{name}: {source}")]
pub struct ProductActionDecodeError {
    namespace: String,
    name: String,
    #[source]
    source: serde_json::Error,
}

impl ProductActionDecodeError {
    pub(crate) fn dispatch_step_id(&self) -> String {
        let domain = product_dispatch_domain(&self.namespace).unwrap_or("product_action");
        format!("{domain}.{}", self.name)
    }
}

fn product_dispatch_domain(namespace: &str) -> Option<&'static str> {
    match namespace {
        TIMELINE_NAMESPACE => Some("timeline_ui_action"),
        TRACK_NAMESPACE => Some("track_action"),
        VIDEO_TRANSITION_NAMESPACE => Some("video_transition_action"),
        AUDIO_NAMESPACE => Some("audio_action"),
        ASSET_NAMESPACE => Some("asset_action"),
        VIEWER_NAMESPACE => Some("viewer_action"),
        CLIP_NAMESPACE => Some("clip_action"),
        PROJECT_NAMESPACE => Some("project_action"),
        SEQUENCE_NAMESPACE => Some("sequence_action"),
        EXPORT_NAMESPACE => Some("export_action"),
        VISUAL_EFFECT_NAMESPACE => Some("visual_effect_action"),
        GRADE_NAMESPACE => Some("grade_action"),
        DYNAMIC_HDR_NAMESPACE => Some("dynamic_hdr_action"),
        GALLERY_NAMESPACE => Some("gallery_action"),
        VISUAL_MASK_NAMESPACE => Some("visual_mask_action"),
        _ => None,
    }
}

impl ProductAction {
    /// Classify an external namespace owned exclusively by the Product codec.
    pub(crate) fn unknown_external_action_error(
        namespace: &str,
        name: &str,
    ) -> Option<mondrian_core::MondrianError> {
        product_dispatch_domain(namespace).map(|domain| {
            mondrian_core::MondrianError::WorkflowStepFailed {
                step_id: format!("{domain}.{name}"),
                reason: format!("unknown app UI action: {name}"),
            }
        })
    }

    /// Decode one recognized product Action from the external intent envelope.
    ///
    /// This is the sole namespace/name/payload interpretation for the migrated
    /// product slice. Non-custom and unrecognized custom Actions return
    /// `Ok(None)`.
    pub fn decode_external(action: &Action) -> Result<Option<Self>, ProductActionDecodeError> {
        let Action::Custom { namespace, name, payload } = action else {
            return Ok(None);
        };
        match namespace.as_str() {
            TIMELINE_NAMESPACE => {
                let timeline_action = match name.as_str() {
                    TIMELINE_SELECT_CLIP => {
                        TimelineProductAction::SelectClip(decode_payload(namespace, name, payload)?)
                    }
                    TIMELINE_MOVE_CLIP => {
                        TimelineProductAction::MoveClip(decode_payload(namespace, name, payload)?)
                    }
                    TIMELINE_TRIM_CLIPS => {
                        TimelineProductAction::TrimClips(decode_payload(namespace, name, payload)?)
                    }
                    TIMELINE_PRECISION_EDIT => TimelineProductAction::PrecisionEdit(
                        decode_payload(namespace, name, payload)?,
                    ),
                    TIMELINE_SEEK => {
                        TimelineProductAction::Seek(decode_payload(namespace, name, payload)?)
                    }
                    TIMELINE_SET_IN_OUT_POINT => TimelineProductAction::SetInOutPoint(
                        decode_payload(namespace, name, payload)?,
                    ),
                    TIMELINE_CLEAR_IN_OUT_POINTS => {
                        decode_payload::<()>(namespace, name, payload)?;
                        TimelineProductAction::ClearInOutPoints
                    }
                    TIMELINE_APPLY_RANGE_EDIT => {
                        let payload: TimelineRangeEditWirePayload =
                            decode_payload(namespace, name, payload)?;
                        TimelineProductAction::ApplyRangeEdit(payload.kind)
                    }
                    TIMELINE_EDIT_SELECTION => {
                        let payload: TimelineSelectionEditWirePayload =
                            decode_payload(namespace, name, payload)?;
                        TimelineProductAction::EditSelection(payload.into())
                    }
                    TIMELINE_CREATE_BASIC_TITLE => {
                        decode_payload::<()>(namespace, name, payload)?;
                        TimelineProductAction::CreateBasicTitle
                    }
                    TIMELINE_CREATE_TIMECODE_TITLE => {
                        decode_payload::<()>(namespace, name, payload)?;
                        TimelineProductAction::CreateTimecodeTitle
                    }
                    TIMELINE_CREATE_NUMBERS_TITLE => {
                        decode_payload::<()>(namespace, name, payload)?;
                        TimelineProductAction::CreateNumbersTitle
                    }
                    TIMELINE_CREATE_CLIP_INFO_TITLE => {
                        decode_payload::<()>(namespace, name, payload)?;
                        TimelineProductAction::CreateClipInfoTitle
                    }
                    TIMELINE_CREATE_METADATA_BURN_IN => {
                        decode_payload::<()>(namespace, name, payload)?;
                        TimelineProductAction::CreateMetadataBurnIn
                    }
                    TIMELINE_PLACE_ASSET => {
                        TimelineProductAction::PlaceAsset(decode_payload(namespace, name, payload)?)
                    }
                    TIMELINE_PLACE_FILE => {
                        TimelineProductAction::PlaceFile(decode_payload(namespace, name, payload)?)
                    }
                    TIMELINE_INSERT_ASSET => TimelineProductAction::InsertAsset(Box::new(
                        decode_payload(namespace, name, payload)?,
                    )),
                    TIMELINE_PRECOMPOSE_SELECTION => TimelineProductAction::PrecomposeSelection(
                        decode_payload(namespace, name, payload)?,
                    ),
                    _ => return Ok(None),
                };
                Ok(Some(Self::Timeline(timeline_action)))
            }
            TRACK_NAMESPACE => match name.as_str() {
                TRACK_ADD => Ok(Some(Self::Track(TrackProductAction::Add(decode_payload(
                    namespace, name, payload,
                )?)))),
                TRACK_MOVE => Ok(Some(Self::Track(TrackProductAction::Move(decode_payload(
                    namespace, name, payload,
                )?)))),
                TRACK_SET_AUTHOR_CONTROL => Ok(Some(Self::Track(
                    TrackProductAction::SetAuthorControl(decode_payload(namespace, name, payload)?),
                ))),
                TRACK_SET_EDIT_POLICY => Ok(Some(Self::Track(TrackProductAction::SetEditPolicy(
                    decode_payload(namespace, name, payload)?,
                )))),
                _ => Ok(None),
            },
            VIDEO_TRANSITION_NAMESPACE => match name.as_str() {
                VIDEO_TRANSITION_SELECT => Ok(Some(Self::VideoTransition(
                    VideoTransitionProductAction::Select(decode_payload(namespace, name, payload)?),
                ))),
                VIDEO_TRANSITION_CREATE_CROSS_DISSOLVE => Ok(Some(Self::VideoTransition(
                    VideoTransitionProductAction::CreateCrossDissolve(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                VIDEO_TRANSITION_CREATE_REGISTERED => Ok(Some(Self::VideoTransition(
                    VideoTransitionProductAction::CreateRegistered(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                VIDEO_TRANSITION_SET_PARAMETER_VALUE => Ok(Some(Self::VideoTransition(
                    VideoTransitionProductAction::SetParameterValue(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                VIDEO_TRANSITION_PRESS_BUTTON => Ok(Some(Self::VideoTransition(
                    VideoTransitionProductAction::PressButton(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                VIDEO_TRANSITION_CURVE_CLIPBOARD => Ok(Some(Self::VideoTransition(
                    VideoTransitionProductAction::CurveClipboard(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                VIDEO_TRANSITION_EDIT_NUMERIC_CURVE => Ok(Some(Self::VideoTransition(
                    VideoTransitionProductAction::EditNumericCurve(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                VIDEO_TRANSITION_TOGGLE_CURRENT_KEY => Ok(Some(Self::VideoTransition(
                    VideoTransitionProductAction::ToggleCurrentKey(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                VIDEO_TRANSITION_SET_RANGE => Ok(Some(Self::VideoTransition(
                    VideoTransitionProductAction::SetRange(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                VIDEO_TRANSITION_REMOVE => Ok(Some(Self::VideoTransition(
                    VideoTransitionProductAction::Remove(decode_payload(namespace, name, payload)?),
                ))),
                _ => Ok(None),
            },
            AUDIO_NAMESPACE => match name.as_str() {
                AUDIO_REWIRE_PROCESSOR_INPUT => {
                    Ok(Some(Self::Audio(AudioProductAction::RewireProcessorInput(
                        decode_payload(namespace, name, payload)?,
                    ))))
                }
                AUDIO_CONNECT_PROCESSOR_INPUT => Ok(Some(Self::Audio(
                    AudioProductAction::ConnectProcessorInput(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                AUDIO_QUERY_PROCESSOR_INPUTS => {
                    Ok(Some(Self::Audio(AudioProductAction::QueryProcessorInputs(
                        decode_payload(namespace, name, payload)?,
                    ))))
                }
                AUDIO_QUERY_NATIVE_PARAMETER => {
                    Ok(Some(Self::Audio(AudioProductAction::QueryNativeParameter(
                        decode_payload(namespace, name, payload)?,
                    ))))
                }
                AUDIO_NATIVE_EDITOR => Ok(Some(Self::Audio(AudioProductAction::NativeEditor(
                    decode_payload(namespace, name, payload)?,
                )))),
                AUDIO_SELECT_SCOPE_OCCURRENCE => Ok(Some(Self::Audio(
                    AudioProductAction::SelectScopeOccurrence(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                AUDIO_CURVE_CLIPBOARD => Ok(Some(Self::Audio(AudioProductAction::CurveClipboard(
                    Box::new(decode_payload(namespace, name, payload)?),
                )))),
                AUDIO_EDIT_AUTOMATION => Ok(Some(Self::Audio(AudioProductAction::EditAutomation(
                    decode_payload(namespace, name, payload)?,
                )))),
                AUDIO_EDIT_COMPONENT => Ok(Some(Self::Audio(AudioProductAction::EditComponent(
                    decode_payload(namespace, name, payload)?,
                )))),
                AUDIO_SET_TRACK_SOLO => Ok(Some(Self::Audio(AudioProductAction::SetTrackSolo(
                    decode_payload(namespace, name, payload)?,
                )))),
                AUDIO_EDIT_PROCESSOR_RACK => {
                    Ok(Some(Self::Audio(AudioProductAction::EditProcessorRack(
                        decode_payload(namespace, name, payload)?,
                    ))))
                }
                AUDIO_INSERT_BUILT_IN_PROCESSOR => Ok(Some(Self::Audio(
                    AudioProductAction::InsertBuiltInProcessor(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                AUDIO_INSTALL_CLAP_LIBRARY => {
                    Ok(Some(Self::Audio(AudioProductAction::InstallClapLibrary(
                        decode_payload(namespace, name, payload)?,
                    ))))
                }
                AUDIO_INSERT_CLAP_PROCESSOR => {
                    Ok(Some(Self::Audio(AudioProductAction::InsertClapProcessor(
                        decode_payload(namespace, name, payload)?,
                    ))))
                }
                AUDIO_REBIND_CLAP_PROCESSOR => {
                    Ok(Some(Self::Audio(AudioProductAction::RebindClapProcessor(
                        decode_payload(namespace, name, payload)?,
                    ))))
                }
                AUDIO_INSTALL_VST3_PLUGIN => {
                    Ok(Some(Self::Audio(AudioProductAction::InstallVst3Plugin(
                        decode_payload(namespace, name, payload)?,
                    ))))
                }
                AUDIO_INSERT_VST3_PROCESSOR => {
                    Ok(Some(Self::Audio(AudioProductAction::InsertVst3Processor(
                        decode_payload(namespace, name, payload)?,
                    ))))
                }
                AUDIO_REBIND_VST3_PROCESSOR => {
                    Ok(Some(Self::Audio(AudioProductAction::RebindVst3Processor(
                        decode_payload(namespace, name, payload)?,
                    ))))
                }
                AUDIO_EDIT_CHANNEL_STRIP => Ok(Some(Self::Audio(
                    AudioProductAction::EditChannelStrip(decode_payload(namespace, name, payload)?),
                ))),
                AUDIO_EDIT_ROUTING => Ok(Some(Self::Audio(AudioProductAction::EditRouting(
                    decode_payload(namespace, name, payload)?,
                )))),
                _ => Ok(None),
            },
            ASSET_NAMESPACE => match name.as_str() {
                ASSET_PREPARE_DRAG => Ok(Some(Self::Asset(AssetProductAction::PrepareDrag(
                    decode_payload(namespace, name, payload)?,
                )))),
                ASSET_REFRESH_AUDIO_COMPONENTS => Ok(Some(Self::Asset(
                    AssetProductAction::RefreshAudioComponents(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                ASSET_REBIND_AUDIO_COMPONENT => {
                    Ok(Some(Self::Asset(AssetProductAction::RebindAudioComponent(
                        decode_payload(namespace, name, payload)?,
                    ))))
                }
                ASSET_CREATE_GENERATED => Ok(Some(Self::Asset(
                    AssetProductAction::CreateGenerated(decode_payload(namespace, name, payload)?),
                ))),
                ASSET_CREATE_FOLDER => Ok(Some(Self::Asset(AssetProductAction::CreateFolder(
                    decode_payload(namespace, name, payload)?,
                )))),
                ASSET_IMPORT_FILES => Ok(Some(Self::Asset(AssetProductAction::ImportFiles(
                    Box::new(decode_payload(namespace, name, payload)?),
                )))),
                ASSET_DECIDE_RELINK => Ok(Some(Self::Asset(AssetProductAction::DecideRelink(
                    decode_payload(namespace, name, payload)?,
                )))),
                ASSET_RELINK => Ok(Some(Self::Asset(AssetProductAction::Relink(
                    decode_payload(namespace, name, payload)?,
                )))),
                ASSET_SET_INTERPRETATION => {
                    Ok(Some(Self::Asset(AssetProductAction::SetInterpretation(
                        decode_payload(namespace, name, payload)?,
                    ))))
                }
                ASSET_RENAME => Ok(Some(Self::Asset(AssetProductAction::Rename(
                    decode_payload(namespace, name, payload)?,
                )))),
                ASSET_RENAME_FOLDER => Ok(Some(Self::Asset(AssetProductAction::RenameFolder(
                    decode_payload(namespace, name, payload)?,
                )))),
                ASSET_SET_PROXY_MODE => Ok(Some(Self::Asset(AssetProductAction::SetProxyMode(
                    decode_payload(namespace, name, payload)?,
                )))),
                ASSET_RETRY_PROXY => Ok(Some(Self::Asset(AssetProductAction::RetryProxy(
                    decode_payload(namespace, name, payload)?,
                )))),
                ASSET_REMOVE_ENTRIES => Ok(Some(Self::Asset(AssetProductAction::RemoveEntries(
                    Box::new(decode_payload(namespace, name, payload)?),
                )))),
                ASSET_MOVE_ENTRIES => Ok(Some(Self::Asset(AssetProductAction::MoveEntries(
                    Box::new(decode_payload(namespace, name, payload)?),
                )))),
                _ => Ok(None),
            },
            VIEWER_NAMESPACE => match name.as_str() {
                VIEWER_OPEN_SOURCE => Ok(Some(Self::Viewer(ViewerProductAction::OpenSource(
                    decode_payload(namespace, name, payload)?,
                )))),
                VIEWER_CONTROL_SOURCE => Ok(Some(Self::Viewer(
                    ViewerProductAction::ControlSource(decode_payload(namespace, name, payload)?),
                ))),
                VIEWER_SET_PREVIEW_RESOLUTION_SCALE => Ok(Some(Self::Viewer(
                    ViewerProductAction::SetPreviewResolutionScale(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                _ => Ok(None),
            },
            CLIP_NAMESPACE => match name.as_str() {
                CLIP_SET_ENABLED => Ok(Some(Self::Clip(ClipProductAction::SetEnabled(
                    decode_payload(namespace, name, payload)?,
                )))),
                CLIP_SET_SOLID_COLOR => Ok(Some(Self::Clip(ClipProductAction::SetSolidColor(
                    decode_payload(namespace, name, payload)?,
                )))),
                CLIP_SET_BLEND_MODE => Ok(Some(Self::Clip(ClipProductAction::SetBlendMode(
                    decode_payload(namespace, name, payload)?,
                )))),
                CLIP_SET_RATE => Ok(Some(Self::Clip(ClipProductAction::SetRate(
                    decode_payload(namespace, name, payload)?,
                )))),
                CLIP_HOLD_FRAME => Ok(Some(Self::Clip(ClipProductAction::HoldFrame(
                    decode_payload(namespace, name, payload)?,
                )))),
                CLIP_WRITE_PARAMETER_BATCH => {
                    Ok(Some(Self::Clip(ClipProductAction::WriteParameterBatch(
                        decode_payload(namespace, name, payload)?,
                    ))))
                }
                CLIP_WRITE_PARAMETER_VALUES => {
                    Ok(Some(Self::Clip(ClipProductAction::WriteParameterValues(
                        Box::new(decode_payload(namespace, name, payload)?),
                    ))))
                }
                CLIP_CURVE_CLIPBOARD => Ok(Some(Self::Clip(ClipProductAction::CurveClipboard(
                    Box::new(decode_payload(namespace, name, payload)?),
                )))),
                CLIP_TOGGLE_CURRENT_KEY => Ok(Some(Self::Clip(
                    ClipProductAction::ToggleCurrentKey(decode_payload(namespace, name, payload)?),
                ))),
                CLIP_EDIT_NUMERIC_CURVE => {
                    Ok(Some(Self::Clip(ClipProductAction::EditNumericCurve(
                        Box::new(decode_payload(namespace, name, payload)?),
                    ))))
                }
                _ => Ok(None),
            },
            PROJECT_NAMESPACE => match name.as_str() {
                PROJECT_CREATE_WITH_SETTINGS => Ok(Some(Self::Project(
                    ProjectProductAction::CreateWithSettings(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                PROJECT_UPDATE_NEW_SEQUENCE_DEFAULTS => Ok(Some(Self::Project(
                    ProjectProductAction::UpdateNewSequenceDefaults(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                PROJECT_UPDATE_COLOR_ENVIRONMENT => Ok(Some(Self::Project(
                    ProjectProductAction::UpdateColorEnvironment(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                PROJECT_RETRY_AUTOSAVE => {
                    decode_payload::<()>(namespace, name, payload)?;
                    Ok(Some(Self::Project(ProjectProductAction::RetryAutosave)))
                }
                PROJECT_UPDATE_SETTINGS => Ok(Some(Self::Project(
                    ProjectProductAction::UpdateSettings(decode_payload(namespace, name, payload)?),
                ))),
                PROJECT_RECOVER_FROM_AUTOSAVE => Ok(Some(Self::Project(
                    ProjectProductAction::RecoverFromAutosave(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                _ => Ok(None),
            },
            SEQUENCE_NAMESPACE => match name.as_str() {
                SEQUENCE_RETURN_TO_PARENT => {
                    decode_payload::<()>(namespace, name, payload)?;
                    Ok(Some(Self::Sequence(SequenceProductAction::ReturnToParent)))
                }
                SEQUENCE_SET_ACTIVE_DEFAULT => {
                    decode_payload::<()>(namespace, name, payload)?;
                    Ok(Some(Self::Sequence(
                        SequenceProductAction::SetActiveDefault,
                    )))
                }
                SEQUENCE_NEW => {
                    decode_payload::<()>(namespace, name, payload)?;
                    Ok(Some(Self::Sequence(SequenceProductAction::New)))
                }
                SEQUENCE_CREATE_NAMED => Ok(Some(Self::Sequence(
                    SequenceProductAction::CreateNamed(decode_payload(namespace, name, payload)?),
                ))),
                SEQUENCE_SWITCH_ACTIVE => Ok(Some(Self::Sequence(
                    SequenceProductAction::SwitchActive(decode_payload(namespace, name, payload)?),
                ))),
                SEQUENCE_OPEN_NESTED => Ok(Some(Self::Sequence(
                    SequenceProductAction::OpenNested(decode_payload(namespace, name, payload)?),
                ))),
                SEQUENCE_DUPLICATE => Ok(Some(Self::Sequence(SequenceProductAction::Duplicate(
                    decode_payload(namespace, name, payload)?,
                )))),
                SEQUENCE_DELETE => Ok(Some(Self::Sequence(SequenceProductAction::Delete(
                    decode_payload(namespace, name, payload)?,
                )))),
                SEQUENCE_UPDATE_SETTINGS => {
                    Ok(Some(Self::Sequence(SequenceProductAction::UpdateSettings(
                        Box::new(decode_payload(namespace, name, payload)?),
                    ))))
                }
                SEQUENCE_SET_MUSICAL_TIME_REFERENCE => Ok(Some(Self::Sequence(
                    SequenceProductAction::SetMusicalTimeReference(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                _ => Ok(None),
            },
            EXPORT_NAMESPACE => match name.as_str() {
                EXPORT_EDIT_DRAFT => Ok(Some(Self::Export(ExportProductAction::EditDraft(
                    Box::new(decode_payload(namespace, name, payload)?),
                )))),
                EXPORT_ENQUEUE => Ok(Some(Self::Export(ExportProductAction::Enqueue(Box::new(
                    decode_payload(namespace, name, payload)?,
                ))))),
                EXPORT_ENQUEUE_DRAFT => {
                    decode_payload::<()>(namespace, name, payload)?;
                    Ok(Some(Self::Export(ExportProductAction::EnqueueDraft)))
                }
                EXPORT_CANCEL => {
                    let target: ExportCancelWirePayload = decode_payload(namespace, name, payload)?;
                    Ok(Some(Self::Export(ExportProductAction::Cancel(
                        target.job_id,
                    ))))
                }
                EXPORT_RETRY => Ok(Some(Self::Export(ExportProductAction::Retry(
                    decode_payload(namespace, name, payload)?,
                )))),
                EXPORT_CLEAR_TERMINAL_HISTORY => {
                    decode_payload::<()>(namespace, name, payload)?;
                    Ok(Some(Self::Export(
                        ExportProductAction::ClearTerminalHistory,
                    )))
                }
                _ => Ok(None),
            },
            VISUAL_EFFECT_NAMESPACE => match name.as_str() {
                VISUAL_EFFECT_INSTALL_OPENFX_BUNDLE => Ok(Some(Self::VisualEffect(
                    VisualEffectProductAction::InstallOpenFxBundle(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                VISUAL_EFFECT_ADD_TO_CLIP => Ok(Some(Self::VisualEffect(
                    VisualEffectProductAction::AddToClip(decode_payload(namespace, name, payload)?),
                ))),
                VISUAL_EFFECT_SELECT => Ok(Some(Self::VisualEffect(
                    VisualEffectProductAction::Select(decode_payload(namespace, name, payload)?),
                ))),
                VISUAL_EFFECT_SET_ENABLED => Ok(Some(Self::VisualEffect(
                    VisualEffectProductAction::SetEnabled(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                VISUAL_EFFECT_ANALYZE_STABILIZATION => Ok(Some(Self::VisualEffect(
                    VisualEffectProductAction::AnalyzeStabilization(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                VISUAL_EFFECT_CANCEL_STABILIZATION => Ok(Some(Self::VisualEffect(
                    VisualEffectProductAction::CancelStabilization(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                VISUAL_EFFECT_ANALYZE_POINT_TRACKING => Ok(Some(Self::VisualEffect(
                    VisualEffectProductAction::AnalyzePointTracking(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                VISUAL_EFFECT_CANCEL_POINT_TRACKING => Ok(Some(Self::VisualEffect(
                    VisualEffectProductAction::CancelPointTracking(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                VISUAL_EFFECT_BAKE_POINT_TRACK => Ok(Some(Self::VisualEffect(
                    VisualEffectProductAction::BakePointTrack(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                VISUAL_EFFECT_ANALYZE_MOTION => Ok(Some(Self::VisualEffect(
                    VisualEffectProductAction::AnalyzeMotion(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                VISUAL_EFFECT_CANCEL_MOTION => Ok(Some(Self::VisualEffect(
                    VisualEffectProductAction::CancelMotion(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                VISUAL_EFFECT_BAKE_CAMERA => Ok(Some(Self::VisualEffect(
                    VisualEffectProductAction::BakeCamera(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                VISUAL_EFFECT_BAKE_PLANAR_TRACK => Ok(Some(Self::VisualEffect(
                    VisualEffectProductAction::BakePlanarTrack(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                VISUAL_EFFECT_PRESS_BUTTON => Ok(Some(Self::VisualEffect(
                    VisualEffectProductAction::PressButton(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                VISUAL_EFFECT_SET_IMAGE_INPUTS => Ok(Some(Self::VisualEffect(
                    VisualEffectProductAction::SetImageInputs(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                VISUAL_EFFECT_REMOVE => Ok(Some(Self::VisualEffect(
                    VisualEffectProductAction::Remove(decode_payload(namespace, name, payload)?),
                ))),
                VISUAL_EFFECT_REORDER => Ok(Some(Self::VisualEffect(
                    VisualEffectProductAction::Reorder(decode_payload(namespace, name, payload)?),
                ))),
                VISUAL_EFFECT_SET_PARAMETER_VALUE => Ok(Some(Self::VisualEffect(
                    VisualEffectProductAction::SetParameterValue(Box::new(decode_payload(
                        namespace, name, payload,
                    )?)),
                ))),
                VISUAL_EFFECT_EDIT_NUMERIC_CURVE => Ok(Some(Self::VisualEffect(
                    VisualEffectProductAction::EditNumericCurve(Box::new(decode_payload(
                        namespace, name, payload,
                    )?)),
                ))),
                VISUAL_EFFECT_TOGGLE_CURRENT_KEY => Ok(Some(Self::VisualEffect(
                    VisualEffectProductAction::ToggleCurrentKey(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                VISUAL_EFFECT_RESET_CHANNEL_MIXER_MATRIX => Ok(Some(Self::VisualEffect(
                    VisualEffectProductAction::ResetChannelMixerMatrix(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                _ => Ok(None),
            },
            GRADE_NAMESPACE => match name.as_str() {
                GRADE_CREATE_DEFINITION => Ok(Some(Self::Grade(
                    GradeProductAction::CreateDefinition(decode_payload(namespace, name, payload)?),
                ))),
                GRADE_ASSIGN => Ok(Some(Self::Grade(GradeProductAction::Assign(
                    decode_payload(namespace, name, payload)?,
                )))),
                GRADE_CREATE_GROUP => Ok(Some(Self::Grade(GradeProductAction::CreateGroup(
                    decode_payload(namespace, name, payload)?,
                )))),
                GRADE_ADD_VERSION => Ok(Some(Self::Grade(GradeProductAction::AddVersion(
                    decode_payload(namespace, name, payload)?,
                )))),
                GRADE_ACTIVATE_VERSION => Ok(Some(Self::Grade(
                    GradeProductAction::ActivateVersion(decode_payload(namespace, name, payload)?),
                ))),
                GRADE_REPLACE_ACTIVE_GRAPH => {
                    Ok(Some(Self::Grade(GradeProductAction::ReplaceActiveGraph(
                        Box::new(decode_payload(namespace, name, payload)?),
                    ))))
                }
                GRADE_ADD_EFFECT => Ok(Some(Self::Grade(GradeProductAction::AddEffect(
                    decode_payload(namespace, name, payload)?,
                )))),
                _ => Ok(None),
            },
            DYNAMIC_HDR_NAMESPACE => match name.as_str() {
                DYNAMIC_HDR_APPLY_EDIT => Ok(Some(Self::DynamicHdr(decode_payload(
                    namespace, name, payload,
                )?))),
                _ => Ok(None),
            },
            GALLERY_NAMESPACE => match name.as_str() {
                GALLERY_CAPTURE_STILL => {
                    Ok(Some(Self::Gallery(GalleryProductAction::CaptureStill(
                        Box::new(decode_payload(namespace, name, payload)?),
                    ))))
                }
                GALLERY_RENAME_STILL => Ok(Some(Self::Gallery(GalleryProductAction::RenameStill(
                    decode_payload(namespace, name, payload)?,
                )))),
                GALLERY_REMOVE_STILL => Ok(Some(Self::Gallery(GalleryProductAction::RemoveStill(
                    decode_payload(namespace, name, payload)?,
                )))),
                GALLERY_SET_COMPARISON => Ok(Some(Self::Gallery(
                    GalleryProductAction::SetComparison(decode_payload(namespace, name, payload)?),
                ))),
                GALLERY_APPLY_SHOT_MATCH => {
                    Ok(Some(Self::Gallery(GalleryProductAction::ApplyShotMatch(
                        Box::new(decode_payload(namespace, name, payload)?),
                    ))))
                }
                _ => Ok(None),
            },
            VISUAL_MASK_NAMESPACE => match name.as_str() {
                VISUAL_MASK_ADD_TO_CLIP => Ok(Some(Self::VisualMask(
                    VisualMaskProductAction::AddToClip(decode_payload(namespace, name, payload)?),
                ))),
                VISUAL_MASK_SELECT => Ok(Some(Self::VisualMask(VisualMaskProductAction::Select(
                    decode_payload(namespace, name, payload)?,
                )))),
                VISUAL_MASK_SET_ENABLED => Ok(Some(Self::VisualMask(
                    VisualMaskProductAction::SetEnabled(decode_payload(namespace, name, payload)?),
                ))),
                VISUAL_MASK_SET_PARTICIPATION => Ok(Some(Self::VisualMask(
                    VisualMaskProductAction::SetParticipation(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                VISUAL_MASK_SET_LOCKED => Ok(Some(Self::VisualMask(
                    VisualMaskProductAction::SetLocked(decode_payload(namespace, name, payload)?),
                ))),
                VISUAL_MASK_REMOVE => Ok(Some(Self::VisualMask(VisualMaskProductAction::Remove(
                    decode_payload(namespace, name, payload)?,
                )))),
                VISUAL_MASK_REORDER => Ok(Some(Self::VisualMask(
                    VisualMaskProductAction::Reorder(decode_payload(namespace, name, payload)?),
                ))),
                VISUAL_MASK_SET_SHAPE_ANIMATION_ENABLED => Ok(Some(Self::VisualMask(
                    VisualMaskProductAction::SetShapeAnimationEnabled(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                VISUAL_MASK_WRITE_SHAPE => Ok(Some(Self::VisualMask(
                    VisualMaskProductAction::WriteShape(decode_payload(namespace, name, payload)?),
                ))),
                VISUAL_MASK_SET_PARAMETER_VALUE => Ok(Some(Self::VisualMask(
                    VisualMaskProductAction::SetParameterValue(Box::new(decode_payload(
                        namespace, name, payload,
                    )?)),
                ))),
                VISUAL_MASK_START_TRACKING => Ok(Some(Self::VisualMask(
                    VisualMaskProductAction::StartTracking(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                VISUAL_MASK_CANCEL_TRACKING => Ok(Some(Self::VisualMask(
                    VisualMaskProductAction::CancelTracking(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                VISUAL_MASK_RECOMPUTE_TRACKING => Ok(Some(Self::VisualMask(
                    VisualMaskProductAction::RecomputeTracking(decode_payload(
                        namespace, name, payload,
                    )?),
                ))),
                _ => Ok(None),
            },
            _ => Ok(None),
        }
    }

    /// Encode a typed product Action for an external Widget or Extension envelope.
    ///
    /// Product dispatch immediately lowers this envelope back through
    /// [`Self::decode_external`]; no other App Module may reinterpret these wire
    /// names or payloads.
    pub fn into_external_action(self) -> Action {
        let (namespace, name, payload) = match self {
            Self::Audio(AudioProductAction::RewireProcessorInput(payload)) => (
                AUDIO_NAMESPACE,
                AUDIO_REWIRE_PROCESSOR_INPUT,
                serde_json::json!(payload),
            ),
            Self::Audio(AudioProductAction::ConnectProcessorInput(payload)) => (
                AUDIO_NAMESPACE,
                AUDIO_CONNECT_PROCESSOR_INPUT,
                serde_json::json!(payload),
            ),
            Self::Audio(AudioProductAction::QueryProcessorInputs(payload)) => (
                AUDIO_NAMESPACE,
                AUDIO_QUERY_PROCESSOR_INPUTS,
                serde_json::json!(payload),
            ),
            Self::Audio(AudioProductAction::QueryNativeParameter(payload)) => (
                AUDIO_NAMESPACE,
                AUDIO_QUERY_NATIVE_PARAMETER,
                serde_json::json!(payload),
            ),
            Self::Audio(AudioProductAction::NativeEditor(payload)) => (
                AUDIO_NAMESPACE,
                AUDIO_NATIVE_EDITOR,
                serde_json::json!(payload),
            ),
            Self::Audio(AudioProductAction::SelectScopeOccurrence(payload)) => (
                AUDIO_NAMESPACE,
                AUDIO_SELECT_SCOPE_OCCURRENCE,
                serde_json::json!(payload),
            ),
            Self::Audio(AudioProductAction::SetTrackSolo(payload)) => (
                AUDIO_NAMESPACE,
                AUDIO_SET_TRACK_SOLO,
                serde_json::json!(payload),
            ),
            Self::Audio(AudioProductAction::CurveClipboard(payload)) => (
                AUDIO_NAMESPACE,
                AUDIO_CURVE_CLIPBOARD,
                serde_json::json!(payload),
            ),
            Self::Audio(AudioProductAction::EditAutomation(request)) => (
                AUDIO_NAMESPACE,
                AUDIO_EDIT_AUTOMATION,
                serde_json::json!(request),
            ),
            Self::Audio(AudioProductAction::EditComponent(request)) => (
                AUDIO_NAMESPACE,
                AUDIO_EDIT_COMPONENT,
                serde_json::json!(request),
            ),
            Self::Asset(AssetProductAction::PrepareDrag(payload)) => (
                ASSET_NAMESPACE,
                ASSET_PREPARE_DRAG,
                serde_json::json!(payload),
            ),
            Self::Asset(AssetProductAction::RefreshAudioComponents(payload)) => (
                ASSET_NAMESPACE,
                ASSET_REFRESH_AUDIO_COMPONENTS,
                serde_json::json!(payload),
            ),
            Self::Asset(AssetProductAction::RebindAudioComponent(payload)) => (
                ASSET_NAMESPACE,
                ASSET_REBIND_AUDIO_COMPONENT,
                serde_json::json!(payload),
            ),
            Self::Asset(AssetProductAction::CreateGenerated(payload)) => (
                ASSET_NAMESPACE,
                ASSET_CREATE_GENERATED,
                serde_json::json!(payload),
            ),
            Self::Asset(AssetProductAction::CreateFolder(payload)) => (
                ASSET_NAMESPACE,
                ASSET_CREATE_FOLDER,
                serde_json::json!(payload),
            ),
            Self::Asset(AssetProductAction::ImportFiles(payload)) => (
                ASSET_NAMESPACE,
                ASSET_IMPORT_FILES,
                serde_json::json!(payload),
            ),
            Self::Asset(AssetProductAction::DecideRelink(payload)) => (
                ASSET_NAMESPACE,
                ASSET_DECIDE_RELINK,
                serde_json::json!(payload),
            ),
            Self::Asset(AssetProductAction::Relink(payload)) => {
                (ASSET_NAMESPACE, ASSET_RELINK, serde_json::json!(payload))
            }
            Self::Asset(AssetProductAction::SetInterpretation(payload)) => (
                ASSET_NAMESPACE,
                ASSET_SET_INTERPRETATION,
                serde_json::json!(payload),
            ),
            Self::Asset(AssetProductAction::Rename(payload)) => {
                (ASSET_NAMESPACE, ASSET_RENAME, serde_json::json!(payload))
            }
            Self::Asset(AssetProductAction::RenameFolder(payload)) => (
                ASSET_NAMESPACE,
                ASSET_RENAME_FOLDER,
                serde_json::json!(payload),
            ),
            Self::Asset(AssetProductAction::SetProxyMode(payload)) => (
                ASSET_NAMESPACE,
                ASSET_SET_PROXY_MODE,
                serde_json::json!(payload),
            ),
            Self::Asset(AssetProductAction::RetryProxy(payload)) => (
                ASSET_NAMESPACE,
                ASSET_RETRY_PROXY,
                serde_json::json!(payload),
            ),
            Self::Asset(AssetProductAction::RemoveEntries(payload)) => (
                ASSET_NAMESPACE,
                ASSET_REMOVE_ENTRIES,
                serde_json::json!(payload),
            ),
            Self::Asset(AssetProductAction::MoveEntries(payload)) => (
                ASSET_NAMESPACE,
                ASSET_MOVE_ENTRIES,
                serde_json::json!(payload),
            ),
            Self::Timeline(TimelineProductAction::SelectClip(payload)) => (
                TIMELINE_NAMESPACE,
                TIMELINE_SELECT_CLIP,
                serde_json::json!({
                    "clip_id": payload.clip_id,
                    "mode": payload.mode,
                }),
            ),
            Self::Timeline(TimelineProductAction::MoveClip(payload)) => (
                TIMELINE_NAMESPACE,
                TIMELINE_MOVE_CLIP,
                serde_json::json!(payload),
            ),
            Self::Timeline(TimelineProductAction::TrimClips(payload)) => (
                TIMELINE_NAMESPACE,
                TIMELINE_TRIM_CLIPS,
                serde_json::json!(payload),
            ),
            Self::Timeline(TimelineProductAction::PrecisionEdit(payload)) => (
                TIMELINE_NAMESPACE,
                TIMELINE_PRECISION_EDIT,
                serde_json::json!(payload),
            ),
            Self::Timeline(TimelineProductAction::Seek(payload)) => (
                TIMELINE_NAMESPACE,
                TIMELINE_SEEK,
                serde_json::json!(payload),
            ),
            Self::Timeline(TimelineProductAction::SetInOutPoint(payload)) => (
                TIMELINE_NAMESPACE,
                TIMELINE_SET_IN_OUT_POINT,
                serde_json::json!(payload),
            ),
            Self::Timeline(TimelineProductAction::ClearInOutPoints) => (
                TIMELINE_NAMESPACE,
                TIMELINE_CLEAR_IN_OUT_POINTS,
                serde_json::Value::Null,
            ),
            Self::Timeline(TimelineProductAction::ApplyRangeEdit(kind)) => (
                TIMELINE_NAMESPACE,
                TIMELINE_APPLY_RANGE_EDIT,
                serde_json::json!(TimelineRangeEditWirePayload { kind }),
            ),
            Self::Timeline(TimelineProductAction::EditSelection(edit)) => (
                TIMELINE_NAMESPACE,
                TIMELINE_EDIT_SELECTION,
                serde_json::json!(TimelineSelectionEditWirePayload::from(edit)),
            ),
            Self::Timeline(TimelineProductAction::CreateBasicTitle) => (
                TIMELINE_NAMESPACE,
                TIMELINE_CREATE_BASIC_TITLE,
                serde_json::Value::Null,
            ),
            Self::Timeline(TimelineProductAction::CreateTimecodeTitle) => (
                TIMELINE_NAMESPACE,
                TIMELINE_CREATE_TIMECODE_TITLE,
                serde_json::Value::Null,
            ),
            Self::Timeline(TimelineProductAction::CreateNumbersTitle) => (
                TIMELINE_NAMESPACE,
                TIMELINE_CREATE_NUMBERS_TITLE,
                serde_json::Value::Null,
            ),
            Self::Timeline(TimelineProductAction::CreateClipInfoTitle) => (
                TIMELINE_NAMESPACE,
                TIMELINE_CREATE_CLIP_INFO_TITLE,
                serde_json::Value::Null,
            ),
            Self::Timeline(TimelineProductAction::CreateMetadataBurnIn) => (
                TIMELINE_NAMESPACE,
                TIMELINE_CREATE_METADATA_BURN_IN,
                serde_json::Value::Null,
            ),
            Self::Timeline(TimelineProductAction::PlaceAsset(payload)) => (
                TIMELINE_NAMESPACE,
                TIMELINE_PLACE_ASSET,
                serde_json::json!(payload),
            ),
            Self::Timeline(TimelineProductAction::PlaceFile(payload)) => (
                TIMELINE_NAMESPACE,
                TIMELINE_PLACE_FILE,
                serde_json::json!(payload),
            ),
            Self::Timeline(TimelineProductAction::InsertAsset(payload)) => (
                TIMELINE_NAMESPACE,
                TIMELINE_INSERT_ASSET,
                serde_json::json!(payload),
            ),
            Self::Timeline(TimelineProductAction::PrecomposeSelection(payload)) => (
                TIMELINE_NAMESPACE,
                TIMELINE_PRECOMPOSE_SELECTION,
                serde_json::json!(payload),
            ),
            Self::Track(TrackProductAction::Add(payload)) => {
                (TRACK_NAMESPACE, TRACK_ADD, serde_json::json!(payload))
            }
            Self::Track(TrackProductAction::Move(payload)) => {
                (TRACK_NAMESPACE, TRACK_MOVE, serde_json::json!(payload))
            }
            Self::Track(TrackProductAction::SetAuthorControl(payload)) => (
                TRACK_NAMESPACE,
                TRACK_SET_AUTHOR_CONTROL,
                serde_json::json!(payload),
            ),
            Self::Track(TrackProductAction::SetEditPolicy(payload)) => (
                TRACK_NAMESPACE,
                TRACK_SET_EDIT_POLICY,
                serde_json::json!(payload),
            ),
            Self::VideoTransition(VideoTransitionProductAction::Select(payload)) => (
                VIDEO_TRANSITION_NAMESPACE,
                VIDEO_TRANSITION_SELECT,
                serde_json::json!(payload),
            ),
            Self::VideoTransition(VideoTransitionProductAction::CreateCrossDissolve(payload)) => (
                VIDEO_TRANSITION_NAMESPACE,
                VIDEO_TRANSITION_CREATE_CROSS_DISSOLVE,
                serde_json::json!(payload),
            ),
            Self::VideoTransition(VideoTransitionProductAction::CreateRegistered(payload)) => (
                VIDEO_TRANSITION_NAMESPACE,
                VIDEO_TRANSITION_CREATE_REGISTERED,
                serde_json::json!(payload),
            ),
            Self::VideoTransition(VideoTransitionProductAction::SetParameterValue(payload)) => (
                VIDEO_TRANSITION_NAMESPACE,
                VIDEO_TRANSITION_SET_PARAMETER_VALUE,
                serde_json::json!(payload),
            ),
            Self::VideoTransition(VideoTransitionProductAction::PressButton(payload)) => (
                VIDEO_TRANSITION_NAMESPACE,
                VIDEO_TRANSITION_PRESS_BUTTON,
                serde_json::json!(payload),
            ),
            Self::VideoTransition(VideoTransitionProductAction::CurveClipboard(payload)) => (
                VIDEO_TRANSITION_NAMESPACE,
                VIDEO_TRANSITION_CURVE_CLIPBOARD,
                serde_json::json!(payload),
            ),
            Self::VideoTransition(VideoTransitionProductAction::EditNumericCurve(payload)) => (
                VIDEO_TRANSITION_NAMESPACE,
                VIDEO_TRANSITION_EDIT_NUMERIC_CURVE,
                serde_json::json!(payload),
            ),
            Self::VideoTransition(VideoTransitionProductAction::ToggleCurrentKey(payload)) => (
                VIDEO_TRANSITION_NAMESPACE,
                VIDEO_TRANSITION_TOGGLE_CURRENT_KEY,
                serde_json::json!(payload),
            ),
            Self::VideoTransition(VideoTransitionProductAction::SetRange(payload)) => (
                VIDEO_TRANSITION_NAMESPACE,
                VIDEO_TRANSITION_SET_RANGE,
                serde_json::json!(payload),
            ),
            Self::VideoTransition(VideoTransitionProductAction::Remove(payload)) => (
                VIDEO_TRANSITION_NAMESPACE,
                VIDEO_TRANSITION_REMOVE,
                serde_json::json!(payload),
            ),
            Self::Audio(AudioProductAction::EditProcessorRack(request)) => (
                AUDIO_NAMESPACE,
                AUDIO_EDIT_PROCESSOR_RACK,
                serde_json::json!(request),
            ),
            Self::Audio(AudioProductAction::InsertBuiltInProcessor(payload)) => (
                AUDIO_NAMESPACE,
                AUDIO_INSERT_BUILT_IN_PROCESSOR,
                serde_json::json!(payload),
            ),
            Self::Audio(AudioProductAction::InstallClapLibrary(payload)) => (
                AUDIO_NAMESPACE,
                AUDIO_INSTALL_CLAP_LIBRARY,
                serde_json::json!(payload),
            ),
            Self::Audio(AudioProductAction::InsertClapProcessor(payload)) => (
                AUDIO_NAMESPACE,
                AUDIO_INSERT_CLAP_PROCESSOR,
                serde_json::json!(payload),
            ),
            Self::Audio(AudioProductAction::RebindClapProcessor(payload)) => (
                AUDIO_NAMESPACE,
                AUDIO_REBIND_CLAP_PROCESSOR,
                serde_json::json!(payload),
            ),
            Self::Audio(AudioProductAction::InstallVst3Plugin(payload)) => (
                AUDIO_NAMESPACE,
                AUDIO_INSTALL_VST3_PLUGIN,
                serde_json::json!(payload),
            ),
            Self::Audio(AudioProductAction::InsertVst3Processor(payload)) => (
                AUDIO_NAMESPACE,
                AUDIO_INSERT_VST3_PROCESSOR,
                serde_json::json!(payload),
            ),
            Self::Audio(AudioProductAction::RebindVst3Processor(payload)) => (
                AUDIO_NAMESPACE,
                AUDIO_REBIND_VST3_PROCESSOR,
                serde_json::json!(payload),
            ),
            Self::Audio(AudioProductAction::EditChannelStrip(request)) => (
                AUDIO_NAMESPACE,
                AUDIO_EDIT_CHANNEL_STRIP,
                serde_json::json!(request),
            ),
            Self::Audio(AudioProductAction::EditRouting(request)) => (
                AUDIO_NAMESPACE,
                AUDIO_EDIT_ROUTING,
                serde_json::json!(request),
            ),
            Self::Viewer(ViewerProductAction::OpenSource(payload)) => (
                VIEWER_NAMESPACE,
                VIEWER_OPEN_SOURCE,
                serde_json::json!(payload),
            ),
            Self::Viewer(ViewerProductAction::ControlSource(payload)) => (
                VIEWER_NAMESPACE,
                VIEWER_CONTROL_SOURCE,
                serde_json::json!(payload),
            ),
            Self::Viewer(ViewerProductAction::SetPreviewResolutionScale(payload)) => (
                VIEWER_NAMESPACE,
                VIEWER_SET_PREVIEW_RESOLUTION_SCALE,
                serde_json::json!(payload),
            ),
            Self::Clip(ClipProductAction::SetEnabled(payload)) => {
                (CLIP_NAMESPACE, CLIP_SET_ENABLED, serde_json::json!(payload))
            }
            Self::Clip(ClipProductAction::SetSolidColor(payload)) => (
                CLIP_NAMESPACE,
                CLIP_SET_SOLID_COLOR,
                serde_json::json!(payload),
            ),
            Self::Clip(ClipProductAction::SetBlendMode(payload)) => (
                CLIP_NAMESPACE,
                CLIP_SET_BLEND_MODE,
                serde_json::json!(payload),
            ),
            Self::Clip(ClipProductAction::SetRate(payload)) => {
                (CLIP_NAMESPACE, CLIP_SET_RATE, serde_json::json!(payload))
            }
            Self::Clip(ClipProductAction::HoldFrame(payload)) => {
                (CLIP_NAMESPACE, CLIP_HOLD_FRAME, serde_json::json!(payload))
            }
            Self::Clip(ClipProductAction::WriteParameterBatch(batch)) => (
                CLIP_NAMESPACE,
                CLIP_WRITE_PARAMETER_BATCH,
                serde_json::json!(batch),
            ),
            Self::Clip(ClipProductAction::WriteParameterValues(payload)) => (
                CLIP_NAMESPACE,
                CLIP_WRITE_PARAMETER_VALUES,
                serde_json::json!(payload),
            ),
            Self::Clip(ClipProductAction::CurveClipboard(payload)) => (
                CLIP_NAMESPACE,
                CLIP_CURVE_CLIPBOARD,
                serde_json::json!(payload),
            ),
            Self::Clip(ClipProductAction::ToggleCurrentKey(payload)) => (
                CLIP_NAMESPACE,
                CLIP_TOGGLE_CURRENT_KEY,
                serde_json::json!(payload),
            ),
            Self::Clip(ClipProductAction::EditNumericCurve(payload)) => (
                CLIP_NAMESPACE,
                CLIP_EDIT_NUMERIC_CURVE,
                serde_json::json!(payload),
            ),
            Self::Project(ProjectProductAction::CreateWithSettings(payload)) => (
                PROJECT_NAMESPACE,
                PROJECT_CREATE_WITH_SETTINGS,
                serde_json::json!(payload),
            ),
            Self::Project(ProjectProductAction::UpdateNewSequenceDefaults(payload)) => (
                PROJECT_NAMESPACE,
                PROJECT_UPDATE_NEW_SEQUENCE_DEFAULTS,
                serde_json::json!(payload),
            ),
            Self::Project(ProjectProductAction::UpdateColorEnvironment(payload)) => (
                PROJECT_NAMESPACE,
                PROJECT_UPDATE_COLOR_ENVIRONMENT,
                serde_json::json!(payload),
            ),
            Self::Project(ProjectProductAction::RetryAutosave) => (
                PROJECT_NAMESPACE,
                PROJECT_RETRY_AUTOSAVE,
                serde_json::Value::Null,
            ),
            Self::Project(ProjectProductAction::UpdateSettings(payload)) => (
                PROJECT_NAMESPACE,
                PROJECT_UPDATE_SETTINGS,
                serde_json::json!(payload),
            ),
            Self::Project(ProjectProductAction::RecoverFromAutosave(payload)) => (
                PROJECT_NAMESPACE,
                PROJECT_RECOVER_FROM_AUTOSAVE,
                serde_json::json!(payload),
            ),
            Self::Sequence(SequenceProductAction::ReturnToParent) => (
                SEQUENCE_NAMESPACE,
                SEQUENCE_RETURN_TO_PARENT,
                serde_json::Value::Null,
            ),
            Self::Sequence(SequenceProductAction::SetActiveDefault) => (
                SEQUENCE_NAMESPACE,
                SEQUENCE_SET_ACTIVE_DEFAULT,
                serde_json::Value::Null,
            ),
            Self::Sequence(SequenceProductAction::New) => {
                (SEQUENCE_NAMESPACE, SEQUENCE_NEW, serde_json::Value::Null)
            }
            Self::Sequence(SequenceProductAction::CreateNamed(payload)) => (
                SEQUENCE_NAMESPACE,
                SEQUENCE_CREATE_NAMED,
                serde_json::json!(payload),
            ),
            Self::Sequence(SequenceProductAction::SwitchActive(payload)) => (
                SEQUENCE_NAMESPACE,
                SEQUENCE_SWITCH_ACTIVE,
                serde_json::json!(payload),
            ),
            Self::Sequence(SequenceProductAction::OpenNested(payload)) => (
                SEQUENCE_NAMESPACE,
                SEQUENCE_OPEN_NESTED,
                serde_json::json!(payload),
            ),
            Self::Sequence(SequenceProductAction::Duplicate(payload)) => (
                SEQUENCE_NAMESPACE,
                SEQUENCE_DUPLICATE,
                serde_json::json!(payload),
            ),
            Self::Sequence(SequenceProductAction::Delete(payload)) => (
                SEQUENCE_NAMESPACE,
                SEQUENCE_DELETE,
                serde_json::json!(payload),
            ),
            Self::Sequence(SequenceProductAction::UpdateSettings(payload)) => (
                SEQUENCE_NAMESPACE,
                SEQUENCE_UPDATE_SETTINGS,
                serde_json::json!(payload),
            ),
            Self::Sequence(SequenceProductAction::SetMusicalTimeReference(payload)) => (
                SEQUENCE_NAMESPACE,
                SEQUENCE_SET_MUSICAL_TIME_REFERENCE,
                serde_json::json!(payload),
            ),
            Self::Export(ExportProductAction::EditDraft(edit)) => {
                (EXPORT_NAMESPACE, EXPORT_EDIT_DRAFT, serde_json::json!(edit))
            }
            Self::Export(ExportProductAction::Enqueue(request)) => {
                (EXPORT_NAMESPACE, EXPORT_ENQUEUE, serde_json::json!(request))
            }
            Self::Export(ExportProductAction::EnqueueDraft) => (
                EXPORT_NAMESPACE,
                EXPORT_ENQUEUE_DRAFT,
                serde_json::Value::Null,
            ),
            Self::Export(ExportProductAction::Cancel(job_id)) => (
                EXPORT_NAMESPACE,
                EXPORT_CANCEL,
                serde_json::json!(ExportCancelWirePayload { job_id }),
            ),
            Self::Export(ExportProductAction::Retry(payload)) => {
                (EXPORT_NAMESPACE, EXPORT_RETRY, serde_json::json!(payload))
            }
            Self::Export(ExportProductAction::ClearTerminalHistory) => (
                EXPORT_NAMESPACE,
                EXPORT_CLEAR_TERMINAL_HISTORY,
                serde_json::Value::Null,
            ),
            Self::VisualEffect(VisualEffectProductAction::AddToClip(payload)) => (
                VISUAL_EFFECT_NAMESPACE,
                VISUAL_EFFECT_ADD_TO_CLIP,
                serde_json::json!(payload),
            ),
            Self::VisualEffect(VisualEffectProductAction::InstallOpenFxBundle(payload)) => (
                VISUAL_EFFECT_NAMESPACE,
                VISUAL_EFFECT_INSTALL_OPENFX_BUNDLE,
                serde_json::json!(payload),
            ),
            Self::VisualEffect(VisualEffectProductAction::Select(payload)) => (
                VISUAL_EFFECT_NAMESPACE,
                VISUAL_EFFECT_SELECT,
                serde_json::json!(payload),
            ),
            Self::VisualEffect(VisualEffectProductAction::SetEnabled(payload)) => (
                VISUAL_EFFECT_NAMESPACE,
                VISUAL_EFFECT_SET_ENABLED,
                serde_json::json!(payload),
            ),
            Self::VisualEffect(VisualEffectProductAction::AnalyzeStabilization(payload)) => (
                VISUAL_EFFECT_NAMESPACE,
                VISUAL_EFFECT_ANALYZE_STABILIZATION,
                serde_json::json!(payload),
            ),
            Self::VisualEffect(VisualEffectProductAction::CancelStabilization(payload)) => (
                VISUAL_EFFECT_NAMESPACE,
                VISUAL_EFFECT_CANCEL_STABILIZATION,
                serde_json::json!(payload),
            ),
            Self::VisualEffect(VisualEffectProductAction::AnalyzePointTracking(payload)) => (
                VISUAL_EFFECT_NAMESPACE,
                VISUAL_EFFECT_ANALYZE_POINT_TRACKING,
                serde_json::json!(payload),
            ),
            Self::VisualEffect(VisualEffectProductAction::CancelPointTracking(payload)) => (
                VISUAL_EFFECT_NAMESPACE,
                VISUAL_EFFECT_CANCEL_POINT_TRACKING,
                serde_json::json!(payload),
            ),
            Self::VisualEffect(VisualEffectProductAction::BakePointTrack(payload)) => (
                VISUAL_EFFECT_NAMESPACE,
                VISUAL_EFFECT_BAKE_POINT_TRACK,
                serde_json::json!(payload),
            ),
            Self::VisualEffect(VisualEffectProductAction::AnalyzeMotion(payload)) => (
                VISUAL_EFFECT_NAMESPACE,
                VISUAL_EFFECT_ANALYZE_MOTION,
                serde_json::json!(payload),
            ),
            Self::VisualEffect(VisualEffectProductAction::CancelMotion(payload)) => (
                VISUAL_EFFECT_NAMESPACE,
                VISUAL_EFFECT_CANCEL_MOTION,
                serde_json::json!(payload),
            ),
            Self::VisualEffect(VisualEffectProductAction::BakeCamera(payload)) => (
                VISUAL_EFFECT_NAMESPACE,
                VISUAL_EFFECT_BAKE_CAMERA,
                serde_json::json!(payload),
            ),
            Self::VisualEffect(VisualEffectProductAction::BakePlanarTrack(payload)) => (
                VISUAL_EFFECT_NAMESPACE,
                VISUAL_EFFECT_BAKE_PLANAR_TRACK,
                serde_json::json!(payload),
            ),
            Self::VisualEffect(VisualEffectProductAction::PressButton(payload)) => (
                VISUAL_EFFECT_NAMESPACE,
                VISUAL_EFFECT_PRESS_BUTTON,
                serde_json::json!(payload),
            ),
            Self::VisualEffect(VisualEffectProductAction::SetImageInputs(payload)) => (
                VISUAL_EFFECT_NAMESPACE,
                VISUAL_EFFECT_SET_IMAGE_INPUTS,
                serde_json::json!(payload),
            ),
            Self::VisualEffect(VisualEffectProductAction::Remove(payload)) => (
                VISUAL_EFFECT_NAMESPACE,
                VISUAL_EFFECT_REMOVE,
                serde_json::json!(payload),
            ),
            Self::VisualEffect(VisualEffectProductAction::Reorder(payload)) => (
                VISUAL_EFFECT_NAMESPACE,
                VISUAL_EFFECT_REORDER,
                serde_json::json!(payload),
            ),
            Self::VisualEffect(VisualEffectProductAction::SetParameterValue(payload)) => (
                VISUAL_EFFECT_NAMESPACE,
                VISUAL_EFFECT_SET_PARAMETER_VALUE,
                serde_json::json!(payload),
            ),
            Self::VisualEffect(VisualEffectProductAction::EditNumericCurve(payload)) => (
                VISUAL_EFFECT_NAMESPACE,
                VISUAL_EFFECT_EDIT_NUMERIC_CURVE,
                serde_json::json!(payload),
            ),
            Self::VisualEffect(VisualEffectProductAction::ToggleCurrentKey(payload)) => (
                VISUAL_EFFECT_NAMESPACE,
                VISUAL_EFFECT_TOGGLE_CURRENT_KEY,
                serde_json::json!(payload),
            ),
            Self::VisualEffect(VisualEffectProductAction::ResetChannelMixerMatrix(payload)) => (
                VISUAL_EFFECT_NAMESPACE,
                VISUAL_EFFECT_RESET_CHANNEL_MIXER_MATRIX,
                serde_json::json!(payload),
            ),
            Self::Grade(GradeProductAction::CreateDefinition(payload)) => (
                GRADE_NAMESPACE,
                GRADE_CREATE_DEFINITION,
                serde_json::json!(payload),
            ),
            Self::Grade(GradeProductAction::Assign(payload)) => {
                (GRADE_NAMESPACE, GRADE_ASSIGN, serde_json::json!(payload))
            }
            Self::Grade(GradeProductAction::CreateGroup(payload)) => (
                GRADE_NAMESPACE,
                GRADE_CREATE_GROUP,
                serde_json::json!(payload),
            ),
            Self::Grade(GradeProductAction::AddVersion(payload)) => (
                GRADE_NAMESPACE,
                GRADE_ADD_VERSION,
                serde_json::json!(payload),
            ),
            Self::Grade(GradeProductAction::ActivateVersion(payload)) => (
                GRADE_NAMESPACE,
                GRADE_ACTIVATE_VERSION,
                serde_json::json!(payload),
            ),
            Self::Grade(GradeProductAction::ReplaceActiveGraph(payload)) => (
                GRADE_NAMESPACE,
                GRADE_REPLACE_ACTIVE_GRAPH,
                serde_json::json!(payload),
            ),
            Self::Grade(GradeProductAction::AddEffect(payload)) => (
                GRADE_NAMESPACE,
                GRADE_ADD_EFFECT,
                serde_json::json!(payload),
            ),
            Self::DynamicHdr(edit) => (
                DYNAMIC_HDR_NAMESPACE,
                DYNAMIC_HDR_APPLY_EDIT,
                serde_json::json!(edit),
            ),
            Self::Gallery(GalleryProductAction::CaptureStill(payload)) => (
                GALLERY_NAMESPACE,
                GALLERY_CAPTURE_STILL,
                serde_json::json!(payload),
            ),
            Self::Gallery(GalleryProductAction::RenameStill(payload)) => (
                GALLERY_NAMESPACE,
                GALLERY_RENAME_STILL,
                serde_json::json!(payload),
            ),
            Self::Gallery(GalleryProductAction::RemoveStill(payload)) => (
                GALLERY_NAMESPACE,
                GALLERY_REMOVE_STILL,
                serde_json::json!(payload),
            ),
            Self::Gallery(GalleryProductAction::SetComparison(payload)) => (
                GALLERY_NAMESPACE,
                GALLERY_SET_COMPARISON,
                serde_json::json!(payload),
            ),
            Self::Gallery(GalleryProductAction::ApplyShotMatch(payload)) => (
                GALLERY_NAMESPACE,
                GALLERY_APPLY_SHOT_MATCH,
                serde_json::json!(payload),
            ),
            Self::VisualMask(VisualMaskProductAction::AddToClip(payload)) => (
                VISUAL_MASK_NAMESPACE,
                VISUAL_MASK_ADD_TO_CLIP,
                serde_json::json!(payload),
            ),
            Self::VisualMask(VisualMaskProductAction::Select(payload)) => (
                VISUAL_MASK_NAMESPACE,
                VISUAL_MASK_SELECT,
                serde_json::json!(payload),
            ),
            Self::VisualMask(VisualMaskProductAction::SetEnabled(payload)) => (
                VISUAL_MASK_NAMESPACE,
                VISUAL_MASK_SET_ENABLED,
                serde_json::json!(payload),
            ),
            Self::VisualMask(VisualMaskProductAction::SetParticipation(payload)) => (
                VISUAL_MASK_NAMESPACE,
                VISUAL_MASK_SET_PARTICIPATION,
                serde_json::json!(payload),
            ),
            Self::VisualMask(VisualMaskProductAction::SetLocked(payload)) => (
                VISUAL_MASK_NAMESPACE,
                VISUAL_MASK_SET_LOCKED,
                serde_json::json!(payload),
            ),
            Self::VisualMask(VisualMaskProductAction::Remove(payload)) => (
                VISUAL_MASK_NAMESPACE,
                VISUAL_MASK_REMOVE,
                serde_json::json!(payload),
            ),
            Self::VisualMask(VisualMaskProductAction::Reorder(payload)) => (
                VISUAL_MASK_NAMESPACE,
                VISUAL_MASK_REORDER,
                serde_json::json!(payload),
            ),
            Self::VisualMask(VisualMaskProductAction::SetShapeAnimationEnabled(payload)) => (
                VISUAL_MASK_NAMESPACE,
                VISUAL_MASK_SET_SHAPE_ANIMATION_ENABLED,
                serde_json::json!(payload),
            ),
            Self::VisualMask(VisualMaskProductAction::WriteShape(payload)) => (
                VISUAL_MASK_NAMESPACE,
                VISUAL_MASK_WRITE_SHAPE,
                serde_json::json!(payload),
            ),
            Self::VisualMask(VisualMaskProductAction::SetParameterValue(payload)) => (
                VISUAL_MASK_NAMESPACE,
                VISUAL_MASK_SET_PARAMETER_VALUE,
                serde_json::json!(payload),
            ),
            Self::VisualMask(VisualMaskProductAction::StartTracking(payload)) => (
                VISUAL_MASK_NAMESPACE,
                VISUAL_MASK_START_TRACKING,
                serde_json::json!(payload),
            ),
            Self::VisualMask(VisualMaskProductAction::CancelTracking(payload)) => (
                VISUAL_MASK_NAMESPACE,
                VISUAL_MASK_CANCEL_TRACKING,
                serde_json::json!(payload),
            ),
            Self::VisualMask(VisualMaskProductAction::RecomputeTracking(payload)) => (
                VISUAL_MASK_NAMESPACE,
                VISUAL_MASK_RECOMPUTE_TRACKING,
                serde_json::json!(payload),
            ),
        };
        Action::Custom {
            namespace: namespace.to_owned(),
            name: name.to_owned(),
            payload,
        }
    }
}

/// Stable target of a single-Asset product operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetTargetPayload {
    /// Canonical Asset identity.
    pub asset_id: AssetId,
}

/// Repair one logical audio Component's physical stream binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetAudioComponentRebindPayload {
    /// Asset that owns the stable logical Component.
    pub asset_id: AssetId,
    /// Logical Component identity preserved by the operation.
    pub component_id: AudioSourceComponentId,
    /// Absolute stream index selected from current probe evidence.
    pub stream_index: u32,
}

/// Create one generated Asset in an optional Library folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetCreateGeneratedPayload {
    /// Exact generated-content kind.
    pub kind: GeneratedAssetKind,
    /// Target folder, or `None` for the root/unfiled view.
    pub folder_id: Option<String>,
}

/// Create one Asset Library folder under an optional parent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetCreateFolderPayload {
    /// Parent folder, or `None` for a root-level folder.
    pub parent_folder_id: Option<String>,
}

/// Import files into one Asset Library location.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetImportFilesPayload {
    /// Media file paths selected by the user or dropped onto the Asset browser.
    pub paths: Vec<PathBuf>,
    /// Target folder, or `None` for the root/unfiled view.
    pub folder_id: Option<String>,
}

/// Relink one stable Asset identity to a replacement media file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetRelinkPayload {
    /// Asset to relink.
    pub asset_id: AssetId,
    /// Replacement media path.
    pub path: PathBuf,
}

/// Decision bound to a single probed candidate within the active library binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetRelinkDecision {
    /// Asset whose source was reviewed.
    pub asset_id: AssetId,
    /// Current library generation.
    pub generation: u64,
    /// Specific probe attempt whose facts were shown.
    pub operation_id: u64,
    /// Commit this exact candidate, or discard it without publishing a change.
    pub accept: bool,
}

/// Replace one Asset's persistent media interpretation intent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetSetInterpretationPayload {
    /// Asset to update.
    pub asset_id: AssetId,
    /// Persistent user intent stored independently of transient probe evidence.
    pub interpretation: AssetMediaInterpretation,
}

/// Rename one Asset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetRenamePayload {
    /// Asset to rename.
    pub asset_id: AssetId,
    /// New user-facing name; dispatch trims surrounding whitespace.
    pub name: String,
}

/// Rename one Asset Library folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetRenameFolderPayload {
    /// Folder to rename.
    pub folder_id: String,
    /// New user-facing name; dispatch trims surrounding whitespace.
    pub name: String,
}

/// Change one video Asset's proxy preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetSetProxyModePayload {
    /// Video Asset to update.
    pub asset_id: AssetId,
    /// Whether playback should prefer a qualified proxy.
    pub enabled: bool,
}

/// One atomic Asset Library removal selection.
///
/// Asset identities are retired from visible Library membership; strong
/// Sequence, history, proxy, and recovery references remain addressable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetLibrarySelectionPayload {
    /// Asset memberships to retire.
    pub asset_ids: Vec<AssetId>,
    /// Library folders to delete.
    pub folder_ids: Vec<String>,
}

/// One atomic Asset Library organization edit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetLibraryMovePayload {
    /// Asset memberships to move.
    pub asset_ids: Vec<AssetId>,
    /// Library folders to reparent.
    pub folder_ids: Vec<String>,
    /// Destination folder/parent, or `None` for the root level.
    pub target_folder_id: Option<String>,
}

/// Product-visible built-in Processor choice.
///
/// This closed presentation catalog is deliberately separate from persistent
/// [`mondrian_timeline::audio::AudioProcessorDefinitionRef`]. Projects retain
/// definition identity and schema snapshots; the menu only exposes built-ins
/// whose production resolver and editor contract are currently complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioProcessorBuiltInPreset {
    /// Stateless decibel gain.
    Gain,
    /// Linked-channel sample-peak limiter with compensated lookahead.
    LookaheadLimiter,
}

/// Insert one canonical built-in at a stable Rack-relative placement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioProcessorInsertBuiltInPayload {
    /// Rack receiving the new Processor.
    pub address: mondrian_timeline::AudioProcessorRackAddress,
    /// Product-visible canonical built-in.
    pub preset: AudioProcessorBuiltInPreset,
    /// Stable position inside the Rack.
    pub placement: mondrian_timeline::AudioProcessorRackPlacement,
}

/// Explicit native library selected by the user for session discovery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioInstallClapLibraryPayload {
    /// Absolute path selected by the native file dialog.
    pub path: PathBuf,
}

/// Stable plugin ID and Rack placement for an installed CLAP definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioProcessorInsertClapPayload {
    /// Rack receiving the new processor.
    pub address: mondrian_timeline::AudioProcessorRackAddress,
    /// CLAP identity discovered from the selected binary.
    pub plugin_id: String,
    /// Explicit preset from the selected binary, or automatic negotiation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_port_configuration:
        Option<mondrian_timeline::audio::ClapAudioPortConfigurationSelection>,
    /// Stable position inside the Rack.
    pub placement: mondrian_timeline::AudioProcessorRackPlacement,
}

/// Existing processor selected for an explicit installed CLAP revision rebind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioProcessorRebindClapPayload {
    /// Rack containing the processor.
    pub address: mondrian_timeline::AudioProcessorRackAddress,
    /// Stable processor instance identity.
    pub processor_id: AudioProcessorInstanceId,
}

/// Explicit VST3 binary selected by the user for session discovery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioInstallVst3PluginPayload {
    /// Absolute path to a selected VST3 file or directory bundle.
    pub path: PathBuf,
}

/// Stable class identity and Rack placement for an installed VST3 effect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioProcessorInsertVst3Payload {
    /// Rack receiving the new processor.
    pub address: mondrian_timeline::AudioProcessorRackAddress,
    /// VST3 class identity discovered from the selected binary.
    pub class_id: String,
    /// Stable position inside the Rack.
    pub placement: mondrian_timeline::AudioProcessorRackPlacement,
}

/// Existing VST3 processor selected for an explicit installed-revision rebind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioProcessorRebindVst3Payload {
    /// Rack containing the processor.
    pub address: mondrian_timeline::AudioProcessorRackAddress,
    /// Stable processor instance identity.
    pub processor_id: AudioProcessorInstanceId,
}

/// Captured single-row query intent. The current App surface and schema must
/// still match at submission and completion; no child ticket is serialized here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioNativeParameterQueryPayload {
    pub(crate) target: Box<super::parameter_gesture::AudioScalarGestureTarget>,
    pub(crate) expected_author_generation: u64,
}

/// Closed native editor surface intent; metadata cannot mint runtime permission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioNativeEditorPayload {
    /// Real open author lifetime observed by the source projection.
    pub session_id: mondrian_editor_state::AuthoringSessionId,
    /// Exact source Sequence of the selected surface.
    pub sequence_id: SequenceId,
    /// Stable authored rack.
    pub address: mondrian_timeline::AudioProcessorRackAddress,
    /// Required materialization for a shared Scope.
    pub occurrence: Option<mondrian_timeline::AudioComponentAddress>,
    /// Stable processor within that rack.
    pub processor_id: AudioProcessorInstanceId,
    /// Complete installed binary/definition binding at projection.
    pub definition: mondrian_timeline::audio::AudioProcessorDefinitionRef,
    /// Explicit edit time chosen at this surface; no later active-frame inference.
    pub sequence_time: mondrian_core::DomainTime,
    /// True opens the selected editor, false closes its actual current target.
    pub open: bool,
}

/// Inspector navigation into one shared Scope occurrence in the active Sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioScopeOccurrencePayload {
    /// Sequence owning the occurrence; stale cross-Sequence actions are rejected.
    pub sequence_id: SequenceId,
    /// Shared author definition whose current-time coordinate is selected.
    pub scope_id: mondrian_core::AudioProcessingScopeId,
    /// Explicit placement-local Component occurrence.
    pub address: mondrian_timeline::AudioComponentAddress,
}

/// Transient Track audition intent owned by the open App Session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioTrackSoloPayload {
    /// Audio Track whose program contribution changes audition state.
    pub track_id: TrackId,
    /// Whether the Track participates in the current solo set.
    pub soloed: bool,
}

fn decode_payload<T: serde::de::DeserializeOwned>(
    namespace: &str,
    name: &str,
    payload: &serde_json::Value,
) -> Result<T, ProductActionDecodeError> {
    serde_json::from_value(payload.clone()).map_err(|source| ProductActionDecodeError {
        namespace: namespace.to_owned(),
        name: name.to_owned(),
        source,
    })
}

/// Select a Clip in the active Sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TimelineClipSelectionModePayload {
    /// Replace the current Clip selection.
    Replace,
    /// Toggle the complete Clip selection unit.
    Toggle,
    /// Preserve an existing multi-selection for a context command.
    Preserve,
}

/// Select one Clip in the active Sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineSelectClipPayload {
    /// Clip selected by the input Adapter.
    pub clip_id: ClipId,
    /// Selection-set operation requested by the input Adapter.
    pub mode: TimelineClipSelectionModePayload,
}

/// Move one Clip to a target Track and explicitly gridded position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimelineMoveClipPayload {
    /// Track that should own the Clip after the move.
    pub target_track_id: TrackId,
    /// Clip being moved.
    pub clip_id: ClipId,
    /// Target coordinate and the evaluation grid that produced it.
    pub position: FramePosition,
}

/// Clip edge addressed by a Timeline trim interaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TimelineTrimPayloadEdge {
    /// Trim the inclusive Clip start.
    In,
    /// Trim the exclusive Clip end.
    Out,
}

/// Authoring identity captured by an interactive Timeline projection.
/// A replacement project or intervening author transaction invalidates the gesture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimelineEditScope {
    /// Owning open authoring lifetime.
    pub session_id: mondrian_editor_state::AuthoringSessionId,
    /// Sequence addressed by the interaction.
    pub sequence_id: SequenceId,
    /// Author generation at capture.
    pub author_generation: u64,
}

impl TimelineEditScope {
    pub(crate) fn capture(state: &super::AppState) -> Option<Self> {
        Some(Self {
            session_id: state.authoring_session_id()?,
            sequence_id: state.active_sequence_id()?,
            author_generation: state.project_author_generation(),
        })
    }

    pub(crate) fn current(self, state: &super::AppState) -> bool {
        !state.project_lifecycle_blocks_actions() && Self::capture(state) == Some(self)
    }
}

/// Explicitly scoped precision edit; time coordinates retain their input grid.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimelinePrecisionEditPayload {
    /// Authoring projection that supplied the stable operands.
    pub scope: TimelineEditScope,
    /// Captured edit and requested coordinate.
    pub edit: TimelinePrecisionEdit,
}

/// Pointer-captured operands for the same canonical precision edit operations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TimelinePrecisionEdit {
    /// Roll the fixed edge to an absolute position.
    Roll {
        /// Clip owning the captured edge.
        clip_id: ClipId,
        /// Captured In or Out edge, held constant for the full gesture.
        edge: TimelineTrimPayloadEdge,
        /// Requested cut position.
        position: FramePosition,
    },
    /// Shift source windows without moving placements.
    Slip {
        /// Captured Clip identities.
        clip_ids: Vec<ClipId>,
        /// Signed displacement with the original frame grid.
        delta: FramePosition,
    },
    /// Move placements together with their adjacent cut edges.
    Slide {
        /// Captured Clip identities.
        clip_ids: Vec<ClipId>,
        /// Signed displacement with the original frame grid.
        delta: FramePosition,
    },
}

/// Trim one or more Clip edges to one explicitly gridded position.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimelineTrimClipsPayload {
    /// Clips being trimmed in one author transaction.
    pub clip_ids: Vec<ClipId>,
    /// Edge that should be trimmed.
    pub edge: TimelineTrimPayloadEdge,
    /// Target coordinate and the evaluation grid that produced it.
    pub position: FramePosition,
}

/// User interaction source for a Timeline seek.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TimelineSeekSource {
    /// Continuous playhead or ruler pointer drag.
    PointerDrag,
    /// Stable click, keyboard command, programmatic seek, or drag release.
    Settled,
}

/// Seek the active Timeline to one explicitly gridded position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimelineSeekPayload {
    /// Target coordinate and the evaluation grid that produced it.
    pub position: FramePosition,
    /// User interaction source for this seek.
    pub source: TimelineSeekSource,
}

/// Authored Timeline work-range endpoint selected by an input Adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimelineInOutPointKind {
    /// Inclusive work-range start.
    In,
    /// Exclusive work-range end.
    Out,
}

/// Set one active-Sequence In/Out point from an explicit evaluation grid.
///
/// The App Adapter converts this position exactly to canonical
/// [`TimelineTime`] before entering the Author Transaction. Carrying the grid
/// prevents a bare frame integer from being interpreted at the wrong rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimelineSetInOutPointPayload {
    /// In or Out endpoint being changed.
    pub point: TimelineInOutPointKind,
    /// Exact frame coordinate and its declared evaluation time base.
    pub position: FramePosition,
}

/// Place one Asset on a stable Track at one explicitly gridded Timeline coordinate.
///
/// Track media kind is resolved from current author state at dispatch; callers do
/// not transport a parallel video/audio assertion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimelineDropAssetPayload {
    /// Asset being placed.
    pub asset_id: AssetId,
    /// Track that should receive the created Clip.
    pub target_track_id: TrackId,
    /// Exact input frame coordinate and its declared evaluation time base.
    pub position: FramePosition,
}

/// One external file and exact Track target captured at pointer release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimelineDropFilePayload {
    /// Source file to probe without importing first.
    pub path: PathBuf,
    /// Track that should receive the created Clip.
    pub target_track_id: TrackId,
    /// Exact input frame coordinate and its declared evaluation time base.
    pub position: FramePosition,
}

/// Insert one Asset through an exact professional edit scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimelineInsertAssetPayload {
    /// Asset whose selected source interval should be inserted.
    pub asset_id: AssetId,
    /// Exact insertion boundary in the active Sequence author domain.
    pub at: TimelineTime,
    /// Exact selected source start in the Asset source domain.
    pub source_in: TimelineTime,
    /// Positive exact selected source and placement duration.
    pub duration: TimelineTime,
    /// Target video Track when this insertion contains picture.
    pub video_target_track_id: Option<TrackId>,
    /// Target audio Track when this insertion contains sound.
    pub audio_target_track_id: Option<TrackId>,
    /// Complete Track set admitted for the ripple closure.
    pub ripple_track_ids: Vec<TrackId>,
    /// Sequence-time automation behavior.
    pub automation_policy: mondrian_timeline::InsertAutomationPolicy,
    /// Disposition for Transitions intersected by the edit.
    pub transition_policy: mondrian_timeline::InsertTransitionPolicy,
    /// Playhead and In/Out behavior.
    pub timeline_state_policy: mondrian_timeline::InsertTimelineStatePolicy,
}

/// Replace the current Clip selection with one nested Sequence placement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimelinePrecomposeSelectionPayload {
    /// User-facing name assigned to the new nested Sequence.
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TimelineRangeEditWirePayload {
    kind: RangeEditKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TimelineSelectionEditWirePayload {
    LinkClips(EmptyProductActionPayload),
    UnlinkClips(EmptyProductActionPayload),
    TrimClipsToPlayhead(TimelineSelectionTrimWirePayload),
    RollCutToPlayhead(EmptyProductActionPayload),
    SlipClipsByFrames(TimelineSelectionDeltaWirePayload),
    SlideClipsByFrames(TimelineSelectionDeltaWirePayload),
    SetClipsEnabled(TimelineSelectionEnabledWirePayload),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyProductActionPayload {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TimelineSelectionTrimWirePayload {
    edge: TimelineTrimPayloadEdge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TimelineSelectionDeltaWirePayload {
    delta_frames: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TimelineSelectionEnabledWirePayload {
    enabled: bool,
}

impl From<TimelineSelectionEditWirePayload> for TimelineSelectionEdit {
    fn from(payload: TimelineSelectionEditWirePayload) -> Self {
        match payload {
            TimelineSelectionEditWirePayload::LinkClips(_) => Self::LinkClips,
            TimelineSelectionEditWirePayload::UnlinkClips(_) => Self::UnlinkClips,
            TimelineSelectionEditWirePayload::TrimClipsToPlayhead(payload) => {
                Self::TrimClipsToPlayhead { edge: payload.edge }
            }
            TimelineSelectionEditWirePayload::RollCutToPlayhead(_) => Self::RollCutToPlayhead,
            TimelineSelectionEditWirePayload::SlipClipsByFrames(payload) => {
                Self::SlipClipsByFrames { delta_frames: payload.delta_frames }
            }
            TimelineSelectionEditWirePayload::SlideClipsByFrames(payload) => {
                Self::SlideClipsByFrames { delta_frames: payload.delta_frames }
            }
            TimelineSelectionEditWirePayload::SetClipsEnabled(payload) => {
                Self::SetClipsEnabled { enabled: payload.enabled }
            }
        }
    }
}

impl From<TimelineSelectionEdit> for TimelineSelectionEditWirePayload {
    fn from(edit: TimelineSelectionEdit) -> Self {
        match edit {
            TimelineSelectionEdit::LinkClips => Self::LinkClips(EmptyProductActionPayload {}),
            TimelineSelectionEdit::UnlinkClips => Self::UnlinkClips(EmptyProductActionPayload {}),
            TimelineSelectionEdit::TrimClipsToPlayhead { edge } => {
                Self::TrimClipsToPlayhead(TimelineSelectionTrimWirePayload { edge })
            }
            TimelineSelectionEdit::RollCutToPlayhead => {
                Self::RollCutToPlayhead(EmptyProductActionPayload {})
            }
            TimelineSelectionEdit::SlipClipsByFrames { delta_frames } => {
                Self::SlipClipsByFrames(TimelineSelectionDeltaWirePayload { delta_frames })
            }
            TimelineSelectionEdit::SlideClipsByFrames { delta_frames } => {
                Self::SlideClipsByFrames(TimelineSelectionDeltaWirePayload { delta_frames })
            }
            TimelineSelectionEdit::SetClipsEnabled { enabled } => {
                Self::SetClipsEnabled(TimelineSelectionEnabledWirePayload { enabled })
            }
        }
    }
}

/// Media kind supported by the product Add Track operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackAddKind {
    /// Add a video Track.
    Video,
    /// Add an audio Track.
    Audio,
}

/// Add one Track to the active Sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrackAddPayload {
    /// Media kind of the new Track.
    pub kind: TrackAddKind,
}

/// Move one Track relative to a stable same-kind anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrackMovePayload {
    /// Stable identity of the Track being moved.
    pub track_id: TrackId,
    /// Requested relation in canonical Sequence author order.
    pub placement: TrackRelativePlacement,
}

/// Persistent Track control owned by Sequence author state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackAuthorControl {
    /// Video Track participation in picture compositing.
    Visibility,
    /// Audio Track participation in the authored mix.
    Mute,
    /// Video or audio Track protection from author edits.
    Lock,
}

/// Change one persistent Track control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrackSetAuthorControlPayload {
    /// Stable identity of the Track being changed.
    pub track_id: TrackId,
    /// Author control being changed.
    pub control: TrackAuthorControl,
    /// Requested control state.
    pub enabled: bool,
}

/// Transient Track policy owned by the open editor Session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackEditPolicyControl {
    /// Whether structural content edits directly affect this Track.
    Target,
    /// Whether downstream placements follow program-time ripple edits.
    SyncLock,
}

/// Change one transient Track edit-policy control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrackSetEditPolicyPayload {
    /// Stable Track identity in the active Sequence.
    pub track_id: TrackId,
    /// Session policy being changed.
    pub control: TrackEditPolicyControl,
    /// Requested policy state.
    pub enabled: bool,
}

/// Create a Project at a user-selected path with explicit initial settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectCreateWithSettingsPayload {
    /// Target `.mdp` Project container path.
    pub project_file: PathBuf,
    /// Initial Project and Sequence display name.
    pub name: String,
    /// Initial Sequence settings.
    pub sequence_settings: SequenceSettings,
    /// Project-wide color engine shared by every Sequence.
    pub color_environment: ProjectColorEnvironment,
    /// Initial Project-level settings.
    pub project_settings: ProjectSettings,
}

/// Replace the complete template copied into future Sequences.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectUpdateNewSequenceDefaultsPayload {
    /// Complete validated Sequence settings template.
    pub settings: SequenceSettings,
}

/// Atomically replace the Project-wide color engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectUpdateColorEnvironmentPayload {
    /// Complete version-pinned engine environment.
    pub color_environment: ProjectColorEnvironment,
}

/// Project fields edited together in the Project Settings form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectUpdateSettingsPayload {
    /// Whether preview and automatic generation may use project proxies.
    pub proxy_enabled: bool,
    /// Only supplied when the user also changed the color engine.
    pub color_environment: Option<ProjectColorEnvironment>,
}

/// Recover a Project from one exact durable autosave candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectRecoverFromAutosavePayload {
    /// Exact discovery evidence selected by the user.
    pub candidate: CrashRecoveryCandidate,
}

/// Create from project defaults or duplicate an existing Sequence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SequenceCreateNamedPayload {
    /// Display name chosen by the author.
    pub name: String,
    /// Fork the referenced Sequence when present.
    pub duplicate_of: Option<SequenceId>,
}

/// Target one Project Sequence from a product operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SequenceTargetPayload {
    /// Sequence to operate on.
    pub sequence_id: SequenceId,
}

/// Apply edited identity and settings to one Sequence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SequenceUpdateSettingsPayload {
    /// Sequence whose name and settings should be replaced.
    pub sequence_id: SequenceId,
    /// User-facing Sequence name.
    pub name: String,
    /// Complete Sequence settings after applying shell-local edits.
    pub settings: SequenceSettings,
    /// Complete light list when the Lighting tab edited it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene_lights:
        Option<mondrian_core::AuthoringList<mondrian_timeline::scene_light::SceneLight>>,
    /// Only replace camera data if explicitly edited in this draft.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene_camera: Option<mondrian_timeline::scene_camera::SceneCamera>,
}

impl SequenceUpdateSettingsPayload {
    /// Only a name-only edit may bypass render settings validation and refresh.
    /// A draft omitting scene data preserves the current authored values.
    pub(super) fn changes_render_settings(&self, current: &mondrian_timeline::Sequence) -> bool {
        self.settings != current.settings
            || self.scene_lights.as_ref().is_some_and(|lights| lights != &current.scene_lights)
            || self.scene_camera.as_ref().is_some_and(|camera| camera != &current.scene_camera)
    }
}

/// Replace the complete constant reference owned by one stable Sequence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SequenceSetMusicalTimeReferencePayload {
    /// Explicit owner; switching the active Sequence cannot redirect a retained action.
    pub sequence_id: SequenceId,
    /// `null` explicitly clears musical time. Omission must not accidentally clear it.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub reference: Option<mondrian_core::MusicalTimeline>,
}

/// One exact edit to the app-session Export draft.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportDraftEdit {
    /// Reset the materialized draft from a stable built-in preset.
    BuiltinPreset(BuiltinExportPreset),
    /// Replace the complete typed delivery draft after one form edit.
    Preset(ExportPreset),
    /// Select the Sequence to export; `None` follows the active Sequence.
    Sequence(Option<SequenceId>),
    /// Select the Timeline range to export.
    Range(TimelineExportRange),
    /// Replace the user-entered output path without syntactic correction.
    OutputPath(String),
    /// One-shot explicit replacement authority for the draft destination.
    OutputPolicy(mondrian_export::preset::ExportOutputPolicy),
    /// Import one explicit canonical ANC JSON file into the immutable draft.
    ImportAncillary(PathBuf),
    /// Remove the current ANC attachment from future submissions.
    ClearAncillary,
    /// Import one explicit regulatory PSE provider and QC profile selection.
    ImportRegulatoryPse(PathBuf),
    /// Remove the regulatory PSE selection from future submissions.
    ClearRegulatoryPse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportCancelWirePayload {
    job_id: JobId,
}

/// Retry an exact immutable export attempt, optionally at another new destination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportRetryPayload {
    /// Retained reversible terminal attempt.
    pub job_id: JobId,
    /// Optional alternative create-only destination.
    #[serde(default)]
    pub output_path: Option<PathBuf>,
}

/// Machine-local OpenFX bundle and context explicitly selected for installation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VisualEffectInstallOpenFxBundlePayload {
    /// Absolute `.ofx.bundle` directory chosen through the native picker.
    pub path: PathBuf,
    /// Missing legacy command fields retain the original Filter selection.
    #[serde(default)]
    pub context: crate::openfx_host::OpenFxContext,
}

/// Clip and registered definition selected for one visual Effect insertion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VisualEffectAddToClipPayload {
    /// Canonical Clip identity; current Track placement is derived at dispatch.
    pub clip_id: ClipId,
    /// Definition identity to instantiate from the current Effect registry.
    pub effect_type: EffectType,
}

/// Stable identity of one visual Effect instance on one Clip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VisualEffectTargetPayload {
    /// Canonical Clip identity; current Track placement is derived at dispatch.
    pub clip_id: ClipId,
    /// Stable Effect instance identity owned by the Clip.
    pub effect_id: EffectId,
}

/// Stable source and destination identities for one atomic motion bake.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VisualEffectBakeTrackPayload {
    /// Original video Clip owning the measurement.
    pub clip_id: ClipId,
    /// Tracking effect instance to verify and replay.
    pub effect_id: EffectId,
    /// Existing destination Clip in the same Sequence.
    pub target_clip_id: ClipId,
}

/// Trigger one button on the variant currently registered for the effect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VisualEffectPressButtonPayload {
    /// Clip and effect identities.
    pub target: VisualEffectTargetPayload,
    /// Declared button name.
    pub name: String,
}

/// Change one visual Effect's enabled state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VisualEffectSetEnabledPayload {
    /// Canonical Clip identity; current Track placement is derived at dispatch.
    pub clip_id: ClipId,
    /// Stable Effect instance identity owned by the Clip.
    pub effect_id: EffectId,
    /// Whether the Effect participates in prepared visual execution.
    pub enabled: bool,
}

/// Replace one Clip effect's complete named input configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VisualEffectSetImageInputsPayload {
    /// Clip that owns the effect.
    pub clip_id: ClipId,
    /// Stable effect instance identity on that Clip.
    pub effect_id: EffectId,
    /// An explicit null clears the configuration. An empty array declares zero connections.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub inputs: Option<Vec<EffectImageInput>>,
}

/// Move one visual Effect relative to another stable instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VisualEffectReorderPayload {
    /// Canonical Clip identity; current Track placement is derived at dispatch.
    pub clip_id: ClipId,
    /// Stable Effect instance being moved.
    pub effect_id: EffectId,
    /// Stable relative placement requested inside the same Effect chain.
    pub placement: EffectRelativePlacement,
}

/// Write one visual Effect parameter through stable author identity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VisualEffectSetParameterValuePayload {
    /// Canonical Clip identity; current Track placement is derived at dispatch.
    pub clip_id: ClipId,
    /// Stable Effect instance that owns the parameter.
    pub effect_id: EffectId,
    /// Complete or sparse edit resolved against the current parameter owner.
    pub write: ParameterValueWrite,
}

/// Edit one numeric visual Effect curve over the owning Clip's author span.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VisualEffectEditNumericCurvePayload {
    /// Canonical Clip identity; current Track placement is derived at dispatch.
    pub clip_id: ClipId,
    /// Stable Effect instance owned by the Clip.
    pub effect_id: EffectId,
    /// Stable parameter instance and definition identity.
    pub parameter: AnimationParameterAddress,
    /// One stable-key normalized curve edit.
    pub edit: ClipCurveEditPayload,
}

/// Stable identity for one Effect parameter key at the current author time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VisualEffectParameterTargetPayload {
    /// Canonical Clip identity.
    pub clip_id: ClipId,
    /// Stable Effect instance.
    pub effect_id: EffectId,
    /// Stable parameter instance and definition identity.
    pub parameter: AnimationParameterAddress,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GradeCreateDefinitionPayload {
    pub name: String,
    pub assign_to: Option<GradeScope>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GradeAssignPayload {
    pub scope: GradeScope,
    pub definition_id: Option<GradeDefinitionId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GradeCreateGroupPayload {
    pub name: String,
    pub clip_id: Option<ClipId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GradeAddVersionPayload {
    pub definition_id: GradeDefinitionId,
    pub name: String,
    pub activate: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GradeActivateVersionPayload {
    pub definition_id: GradeDefinitionId,
    pub version_id: GradeVersionId,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GradeReplaceActiveGraphPayload {
    pub definition_id: GradeDefinitionId,
    pub graph: GradeGraph,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GradeAddEffectPayload {
    pub definition_id: GradeDefinitionId,
    pub effect_type: EffectType,
}

/// Frozen Viewer raster and working-linear statistics for a new still.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GalleryCaptureStillPayload {
    pub name: String,
    pub presentation_fingerprint: [u8; 32],
    pub raster: GalleryStillRaster,
    pub statistics: GalleryColorStatistics,
}

/// Stable Gallery still target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GalleryStillTargetPayload {
    pub still_id: GalleryStillId,
}

/// Rename one frozen still without changing its identity or capture evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GalleryRenameStillPayload {
    pub still_id: GalleryStillId,
    pub name: String,
}

/// Viewer-only Gallery comparison layout.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum GalleryComparisonLayout {
    /// Reference occupies the left part of the Viewer.
    WipeVertical { position: f32 },
    /// Reference occupies the upper part of the Viewer.
    WipeHorizontal { position: f32 },
    /// Fixed side-by-side split at the Viewer center.
    SplitVertical,
    /// Fixed top/bottom split at the Viewer center.
    SplitHorizontal,
}

impl GalleryComparisonLayout {
    pub fn validate(self) -> bool {
        match self {
            Self::WipeVertical { position } | Self::WipeHorizontal { position } => {
                position.is_finite() && (0.0..=1.0).contains(&position)
            }
            Self::SplitVertical | Self::SplitHorizontal => true,
        }
    }
}

/// Select or clear one Viewer Gallery comparison.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GallerySetComparisonPayload {
    pub still_id: Option<GalleryStillId>,
    pub layout: GalleryComparisonLayout,
}

/// Create one deterministic Shot Match Grade Version from current target stats.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GalleryApplyShotMatchPayload {
    pub still_id: GalleryStillId,
    pub definition_id: GradeDefinitionId,
    pub target_statistics: GalleryColorStatistics,
    pub version_name: String,
    pub activate: bool,
}

/// Explicit author policy when real endpoint handles cannot satisfy a visual
/// Transition range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoTransitionHandlePolicy {
    /// Preserve the requested range or reject the complete operation.
    Reject,
    /// Intersect with proven endpoint extents while retaining the edit cut.
    ShortenToAvailable,
}

/// Address one Sequence-local visual Transition by stable identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoTransitionTargetPayload {
    /// Stable Transition identity; Track membership is derived at dispatch.
    pub transition_id: VideoTransitionId,
}

/// Create the product-default Cross Dissolve between an ordered adjacent edit
/// pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoTransitionCreateCrossDissolvePayload {
    /// Clip ending at the shared edit.
    pub left_clip_id: ClipId,
    /// Clip beginning at the shared edit.
    pub right_clip_id: ClipId,
    /// Explicit behavior when current media/nested handles are insufficient.
    pub handle_policy: VideoTransitionHandlePolicy,
}

/// Create from an installed definition; no plugin binary or native instance is
/// opened during authoring. Defaults use the owning Sequence's geometry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoTransitionCreateRegisteredPayload {
    /// Exact key in the existing effect definition registry.
    pub definition_key: String,
    /// Clip ending at the shared edit.
    pub left_clip_id: ClipId,
    /// Clip beginning at the shared edit.
    pub right_clip_id: ClipId,
    /// Exact requested half-open Sequence-local range.
    pub requested_range: TimelineTimeRange,
    /// Explicit behavior when current media/nested handles are insufficient.
    pub handle_policy: VideoTransitionHandlePolicy,
}

/// Stable original Transition parameter owner, without an invented Clip identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoTransitionParameterTargetPayload {
    pub transition_id: VideoTransitionId,
    pub parameter: AnimationParameterAddress,
}

/// Pulse a declared button on the currently presented Transition instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoTransitionPressButtonPayload {
    pub transition_id: VideoTransitionId,
    pub name: String,
}

/// Edit the original PropertyBag at current Sequence time. Resource resolution,
/// complete/sparse writes and default reset use the shared parameter contract.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoTransitionSetParameterValuePayload {
    pub transition_id: VideoTransitionId,
    pub write: ParameterValueWrite,
}

/// Focused key operations preserve the original clipboard's canonical data.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoTransitionCurveClipboardPayload {
    pub transition_id: VideoTransitionId,
    pub parameter: AnimationParameterAddress,
    pub operation: CurveClipboardOperation,
}

/// Exact owner and keys; no UI display range is author authority.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoTransitionEditNumericCurvePayload {
    pub transition_id: VideoTransitionId,
    pub parameter: AnimationParameterAddress,
    pub edit: ClipCurveEditPayload,
}

/// Change one visual Transition through exact Sequence-local author time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoTransitionSetRangePayload {
    /// Stable Transition identity; endpoint Track membership is derived.
    pub transition_id: VideoTransitionId,
    /// Exact requested half-open Sequence-local range.
    pub requested_range: TimelineTimeRange,
    /// Explicit behavior when current media/nested handles are insufficient.
    pub handle_policy: VideoTransitionHandlePolicy,
}

/// Change one Clip's enabled state through its canonical identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipSetEnabledPayload {
    /// Canonical Clip identity; current Track placement is derived at dispatch.
    pub clip_id: ClipId,
    /// Whether the Clip participates in picture or sound execution.
    pub enabled: bool,
}

/// Change the generated source color of one Solid Color Clip.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipSetSolidColorPayload {
    /// Canonical Clip identity; current Track placement is derived at dispatch.
    pub clip_id: ClipId,
    /// Straight-alpha source color authored by the generated Clip.
    pub color: Color,
}

/// Set an explicit video Clip blend mode, or inherit its Track mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipSetBlendModePayload {
    /// Canonical Clip identity; current Track placement is derived at dispatch.
    pub clip_id: ClipId,
    /// `None` follows the owning Track's current mode.
    pub blend_mode: Option<BlendMode>,
}

/// Change one Clip and, optionally, its complete link group to an exact signed rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipSetRatePayload {
    /// Canonical Clip identity; current Track placement is derived at dispatch.
    pub clip_id: ClipId,
    /// Nonzero exact source-time delta per unit of placement time.
    pub rate: TimeScale,
    /// Whether the complete Sequence-local link group changes atomically.
    pub include_linked: bool,
}

/// Hold one video Clip at the source picture visible on an exact Sequence frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipHoldFramePayload {
    /// Canonical video Clip identity.
    pub clip_id: ClipId,
    /// Exact frame coordinate in the active Sequence Evaluation Grid.
    pub sequence_time: FramePosition,
}

/// Atomically write one or more persistent parameters owned directly by a Clip.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipWriteParameterValuesPayload {
    /// Canonical Clip identity; current Track placement is derived at dispatch.
    pub clip_id: ClipId,
    /// Non-empty, duplicate-free parameter writes committed as one gesture.
    pub writes: Vec<ParameterValueWrite>,
}

pub use super::animation_authoring::ClipCurveAuthorPoint;

/// One stable-key numeric curve edit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClipCurveEditPayload {
    /// Transform complete stable keys from one gesture origin in a single candidate.
    TransformMany {
        /// Nonempty unique complete key identities.
        keyframe_ids: Vec<KeyframeId>,
        /// Signed exact owner-time translation.
        time_delta: TimelineTime,
        /// Finite common displacement in author value units.
        value_delta: f64,
        /// Signed value increment count.
        steps: i8,
    },

    /// Offset complete stable keys with one common numeric displacement.
    OffsetValuesMany {
        /// Nonempty unique complete key identities.
        keyframe_ids: Vec<KeyframeId>,
        /// Finite increment in author value units.
        delta: f64,
        /// Signed increment count.
        steps: i8,
    },
    /// Translate complete stable keys together in their exact owner-time domain.
    ShiftMany {
        /// Nonempty unique complete canonical key identities.
        keyframe_ids: Vec<KeyframeId>,
        /// Signed exact owner-time translation.
        delta: TimelineTime,
    },
    /// Remove a unique nonempty key set in one author transaction.
    RemoveMany {
        /// Complete canonical key identities.
        keyframe_ids: Vec<KeyframeId>,
        /// Exact owner time whose original evaluation survives deletion of all keys.
        retain_time: TimelineTime,
    },
    /// Edit sparse exact coordinates of a stable key's temporal control.
    EditHandle {
        /// Existing canonical key identity.
        keyframe_id: KeyframeId,
        /// Incoming or outgoing control.
        side: mondrian_core::BezierHandleSide,
        /// Omitted coordinates retain their exact author values.
        edit: mondrian_core::ExactBezierHandleEdit,
    },
    /// Move supplied exact author coordinates of an existing complete key.
    Move {
        /// Existing complete key's stable identity.
        keyframe_id: KeyframeId,
        /// Absolute owner time; omission retains the current exact author time.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "mondrian_core::deserialize_present_coordinate"
        )]
        time: Option<TimelineTime>,
        /// Canonical scalar channel value; omission retains the current author value.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "mondrian_core::deserialize_present_coordinate"
        )]
        value: Option<mondrian_core::automation::AnimationChannelValue>,
    },
    /// Insert a key, or edit one existing complete key.
    Upsert {
        /// Existing stable identity; `None` inserts or resolves by exact time.
        keyframe_id: Option<KeyframeId>,
        /// Exact owner time and typed author value.
        point: ClipCurveAuthorPoint,
    },
    /// Remove one complete key by stable identity.
    Remove {
        /// Stable key identity captured by the current projection.
        keyframe_id: KeyframeId,
    },
    /// Set one interpolation preset on a complete stable selection atomically.
    SetInterpolations {
        /// Nonempty unique complete key identities.
        keyframe_ids: Vec<KeyframeId>,
        /// Current-schema interpolation preset.
        interpolation: mondrian_core::automation::InterpolationType,
    },
    /// Change the interpolation preset of one existing complete key.
    SetInterpolation {
        /// Stable key identity captured by the current projection.
        keyframe_id: KeyframeId,
        /// Authoring preset, including constrained Bezier modes.
        interpolation: mondrian_core::automation::InterpolationType,
    },
}

impl ClipCurveEditPayload {
    /// Complete group retained after a successful non-deleting batch edit.
    pub(crate) fn retained_group_keyframe_ids(&self) -> Option<&[KeyframeId]> {
        match self {
            Self::TransformMany { keyframe_ids, .. }
            | Self::OffsetValuesMany { keyframe_ids, .. }
            | Self::ShiftMany { keyframe_ids, .. }
            | Self::SetInterpolations { keyframe_ids, .. } => Some(keyframe_ids),
            Self::RemoveMany { .. }
            | Self::EditHandle { .. }
            | Self::Move { .. }
            | Self::Upsert { .. }
            | Self::Remove { .. }
            | Self::SetInterpolation { .. } => None,
        }
    }

    /// Stable deletion targets used to update selection after a successful commit.
    pub(crate) fn removed_keyframe_ids(&self) -> Option<&[KeyframeId]> {
        match self {
            Self::Remove { keyframe_id } => Some(std::slice::from_ref(keyframe_id)),
            Self::RemoveMany { keyframe_ids, .. } => Some(keyframe_ids),
            Self::TransformMany { .. }
            | Self::OffsetValuesMany { .. }
            | Self::ShiftMany { .. }
            | Self::EditHandle { .. }
            | Self::Move { .. }
            | Self::Upsert { .. }
            | Self::SetInterpolations { .. }
            | Self::SetInterpolation { .. } => None,
        }
    }
}

/// Clipboard intent for a complete stable selection or the focused paste target.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum CurveClipboardOperation {
    /// Capture a unique nonempty set of complete keys.
    Copy {
        /// Stable authored identities in the addressed property.
        keyframe_ids: Vec<KeyframeId>,
    },
    /// Capture and remove the complete group in one author transaction.
    Cut {
        /// Stable authored identities in the addressed property.
        keyframe_ids: Vec<KeyframeId>,
    },
    /// Paste at the current playhead into exactly the addressed property.
    Paste {},
}

/// Focus-qualified clipboard request for one exact audio curve and occurrence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioCurveClipboardPayload {
    /// Sequence that owns the target; another active sequence never adopts it.
    pub sequence_id: SequenceId,
    /// Stable curve address, independent of its visible panel or row.
    pub target: mondrian_timeline::AudioAutomationTarget,
    /// Explicit occurrence for a shared Processing Scope's owner-time mapping.
    pub scope_occurrence: Option<mondrian_timeline::AudioComponentAddress>,
    /// Complete capture or focused target paste.
    pub operation: CurveClipboardOperation,
}

/// Focus-qualified clipboard request; parameter identity names its exact instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipCurveClipboardPayload {
    /// Current Clip containing the intrinsic or effect-owned property.
    pub clip_id: ClipId,
    /// Exact property instance; no display path or parameter-name fallback.
    pub parameter: AnimationParameterAddress,
    /// Focused graph channel, or a whole-property capture when absent.
    #[serde(default)]
    pub channel_index: Option<usize>,
    /// Complete selection capture or explicit target paste.
    pub operation: CurveClipboardOperation,
}

/// Stable intrinsic Clip parameter targeted by a current-time key command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipParameterTargetPayload {
    /// Clip owning the property.
    pub clip_id: ClipId,
    /// Stable intrinsic parameter address.
    pub parameter: AnimationParameterAddress,
}

/// Edit one Clip-owned numeric curve through stable author identity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipEditNumericCurvePayload {
    /// Canonical Clip identity; current Track placement is derived at dispatch.
    pub clip_id: ClipId,
    /// Stable owner-local parameter instance and Definition identity.
    pub parameter: AnimationParameterAddress,
    /// Declared numeric channel in the parameter definition.
    #[serde(default)]
    pub channel_index: usize,
    /// Incremental key edit; never a replacement curve or point index.
    pub edit: ClipCurveEditPayload,
}

/// Change the active Viewer preview resolution scale.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewerSetPreviewResolutionScalePayload {
    /// Preview resolution scale requested by the UI.
    pub scale: f32,
}

/// Stable read-only admission projection for migrated product Actions.
///
/// Its facts are deliberately private. UI Adapters can ask whether a typed
/// operation is currently useful, but cannot observe or reinterpret Sequence,
/// Track, Clip, authoring-session, or execution internals.
pub struct ProductActionAvailability<'a> {
    state: &'a AppState,
}

impl<'a> ProductActionAvailability<'a> {
    fn new(state: &'a AppState) -> Self {
        Self { state }
    }

    /// Return whether a typed product operation has a useful current target.
    ///
    /// This is an early, read-only UI projection. The owning mutation or
    /// transport Interface still revalidates authoritative state at dispatch.
    pub fn allows(&self, action: &ProductAction) -> bool {
        match action {
            ProductAction::Timeline(action) => self.allows_timeline(action),
            ProductAction::Track(action) => self.allows_track(action),
            ProductAction::VideoTransition(action) => self.allows_video_transition(action),
            ProductAction::Audio(AudioProductAction::CurveClipboard(payload)) => {
                self.state.audio_curve_clipboard_available(payload)
            }
            ProductAction::Audio(_) => self.state.active_sequence().is_some(),
            ProductAction::Asset(action) => self.allows_asset(action),
            ProductAction::Viewer(action) => self.allows_viewer(action),
            ProductAction::Clip(action) => self.allows_clip(action),
            ProductAction::Project(action) => self.allows_project(action),
            ProductAction::Sequence(action) => self.allows_sequence(action),
            ProductAction::Export(action) => self.allows_export(action),
            ProductAction::VisualEffect(action) => self.allows_visual_effect(action),
            ProductAction::Grade(action) => self.allows_grade(action),
            ProductAction::DynamicHdr(edit) => self.allows_dynamic_hdr(edit),
            ProductAction::Gallery(action) => self.allows_gallery(action),
            ProductAction::VisualMask(action) => self.allows_visual_mask(action),
        }
    }

    fn allows_dynamic_hdr(&self, edit: &DynamicHdrAuthorEdit) -> bool {
        let Some(sequence) = self.state.active_sequence() else {
            return false;
        };
        let mut candidate = sequence.dynamic_hdr.clone();
        matches!(
            candidate.apply(edit.clone(), sequence.settings.frame_rate),
            Ok(true)
        )
    }

    fn allows_asset(&self, action: &AssetProductAction) -> bool {
        let Some(library) = self.state.asset_library_handle() else {
            return false;
        };
        let asset_record = |asset_id| {
            library
                .get_asset(asset_id)
                .ok()
                .flatten()
                .filter(|asset| !asset.membership.is_retired())
        };
        let asset_exists = |asset_id| asset_record(asset_id).is_some();
        let folder_id_valid = |folder_id: &Option<String>| {
            folder_id.as_ref().is_none_or(|folder_id| !folder_id.trim().is_empty())
        };
        match action {
            AssetProductAction::PrepareDrag(payload)
            | AssetProductAction::RefreshAudioComponents(payload) => asset_exists(payload.asset_id),
            AssetProductAction::RebindAudioComponent(payload) => asset_exists(payload.asset_id),
            AssetProductAction::CreateGenerated(payload) => folder_id_valid(&payload.folder_id),
            AssetProductAction::CreateFolder(payload) => folder_id_valid(&payload.parent_folder_id),
            AssetProductAction::ImportFiles(payload) => {
                !payload.paths.is_empty()
                    && payload.paths.iter().all(|path| !path.as_os_str().is_empty())
                    && folder_id_valid(&payload.folder_id)
            }
            AssetProductAction::Relink(payload) => {
                asset_exists(payload.asset_id) && !payload.path.as_os_str().is_empty()
            }
            AssetProductAction::DecideRelink(decision) => {
                self.state.pending_relink_decision()
                    == Some(AssetRelinkDecision { accept: false, ..*decision })
            }
            AssetProductAction::SetInterpretation(payload) => asset_record(payload.asset_id)
                .is_some_and(|asset| asset.interpretation != payload.interpretation),
            AssetProductAction::Rename(payload) => {
                asset_record(payload.asset_id).is_some_and(|asset| {
                    !payload.name.trim().is_empty() && asset.name != payload.name.trim()
                })
            }
            AssetProductAction::RenameFolder(payload) => {
                !payload.folder_id.trim().is_empty()
                    && !payload.name.trim().is_empty()
                    && library.list_folders().ok().is_some_and(|folders| {
                        folders.iter().any(|folder| {
                            folder.id == payload.folder_id && folder.name != payload.name.trim()
                        })
                    })
            }
            AssetProductAction::SetProxyMode(payload) => asset_record(payload.asset_id)
                .is_some_and(|asset| {
                    matches!(asset.kind, mondrian_assets::AssetKind::Video)
                        && (!payload.enabled
                            || (self.state.project_settings().proxy_enabled
                                && asset.file_path().is_some()))
                        && self.state.proxy_mode_assets().contains(&payload.asset_id)
                            != payload.enabled
                }),
            AssetProductAction::RetryProxy(payload) => {
                asset_record(payload.asset_id).is_some_and(|asset| {
                    matches!(asset.kind, mondrian_assets::AssetKind::Video)
                        && asset.file_path().is_some()
                        && self.state.project_settings().proxy_enabled
                        && self.state.proxy_mode_assets().contains(&payload.asset_id)
                })
            }
            AssetProductAction::RemoveEntries(payload) => {
                !payload.asset_ids.is_empty() || !payload.folder_ids.is_empty()
            }
            AssetProductAction::MoveEntries(payload) => {
                (!payload.asset_ids.is_empty() || !payload.folder_ids.is_empty())
                    && folder_id_valid(&payload.target_folder_id)
            }
        }
    }

    fn allows_timeline(&self, action: &TimelineProductAction) -> bool {
        let Some(sequence) = self.state.active_sequence() else {
            return false;
        };
        match action {
            TimelineProductAction::SelectClip(payload) => {
                visual_effect_clip(sequence, payload.clip_id).is_some()
            }
            TimelineProductAction::MoveClip(payload) => {
                self.state.can_move_clip_from_product_action(*payload)
            }
            TimelineProductAction::TrimClips(payload) => {
                self.state.can_trim_clips_from_product_action(payload)
            }
            TimelineProductAction::PrecisionEdit(payload) => self.state.can_precision_edit(payload),
            TimelineProductAction::Seek(payload) => {
                self.state.can_seek_from_product_action(*payload)
            }
            TimelineProductAction::SetInOutPoint(payload) => {
                self.state.can_set_timeline_in_out_point(*payload)
            }
            TimelineProductAction::ClearInOutPoints => {
                sequence.in_point.is_some() || sequence.out_point.is_some()
            }
            TimelineProductAction::ApplyRangeEdit(kind) => {
                self.state.can_apply_timeline_range_edit(*kind)
            }
            TimelineProductAction::EditSelection(edit) => {
                self.state.can_apply_timeline_selection_edit(*edit)
            }
            TimelineProductAction::CreateBasicTitle
            | TimelineProductAction::CreateTimecodeTitle
            | TimelineProductAction::CreateNumbersTitle
            | TimelineProductAction::CreateClipInfoTitle
            | TimelineProductAction::CreateMetadataBurnIn => true,
            TimelineProductAction::PlaceAsset(payload) => {
                self.state.can_place_asset_on_timeline(*payload)
            }
            TimelineProductAction::PlaceFile(payload) => {
                self.state.can_queue_file_on_timeline(payload)
            }
            TimelineProductAction::InsertAsset(payload) => {
                self.state.can_insert_asset_from_product_action(payload)
            }
            TimelineProductAction::PrecomposeSelection(payload) => {
                self.state.can_precompose_selection(&payload.name)
            }
        }
    }

    fn allows_track(&self, action: &TrackProductAction) -> bool {
        let Some(sequence) = self.state.active_sequence() else {
            return false;
        };
        match action {
            TrackProductAction::Add(_) => true,
            TrackProductAction::Move(payload) => sequence
                .track_relative_placement_would_change(payload.track_id, payload.placement)
                .unwrap_or(false),
            TrackProductAction::SetAuthorControl(payload) => {
                let Some(track) = sequence
                    .video_tracks
                    .iter()
                    .chain(&sequence.audio_tracks)
                    .find(|track| track.id == payload.track_id)
                else {
                    return false;
                };
                match payload.control {
                    TrackAuthorControl::Visibility => {
                        track.track_type == mondrian_timeline::TrackType::Video
                            && track.is_visible != payload.enabled
                    }
                    TrackAuthorControl::Mute => {
                        track.track_type == mondrian_timeline::TrackType::Audio
                            && track.is_muted != payload.enabled
                    }
                    TrackAuthorControl::Lock => track.is_locked != payload.enabled,
                }
            }
            TrackProductAction::SetEditPolicy(payload) => {
                let exists = sequence
                    .video_tracks
                    .iter()
                    .chain(&sequence.audio_tracks)
                    .any(|track| track.id == payload.track_id);
                exists
                    && match payload.control {
                        TrackEditPolicyControl::Target => {
                            self.state.timeline_track_targeted(sequence.id, payload.track_id)
                                != payload.enabled
                        }
                        TrackEditPolicyControl::SyncLock => {
                            self.state.timeline_track_sync_locked(sequence.id, payload.track_id)
                                != payload.enabled
                        }
                    }
            }
        }
    }

    fn allows_video_transition(&self, action: &VideoTransitionProductAction) -> bool {
        match action {
            VideoTransitionProductAction::Select(payload) => {
                self.state.video_transition_selection_available(payload.transition_id)
            }
            VideoTransitionProductAction::CreateCrossDissolve(payload) => self
                .state
                .video_transition_creation_available(payload.left_clip_id, payload.right_clip_id),
            VideoTransitionProductAction::CreateRegistered(payload) => {
                self.state.registered_video_transition_creation_available(payload)
            }
            VideoTransitionProductAction::SetParameterValue(payload) => {
                self.state.video_transition_parameter_edit_available(
                    payload.transition_id,
                    payload.write.parameter(),
                )
            }
            VideoTransitionProductAction::PressButton(payload) => self
                .state
                .video_transition_button_available(payload.transition_id, &payload.name),
            VideoTransitionProductAction::CurveClipboard(payload) => {
                self.state.visual_curve_clipboard_available(
                    super::AnimationOwner::VideoTransition(payload.transition_id),
                    &payload.parameter,
                    None,
                    &payload.operation,
                )
            }
            VideoTransitionProductAction::EditNumericCurve(payload) => {
                super::clip_authoring::numeric_curve_edit_from_payload(&payload.edit)
                    .ok()
                    .is_some_and(|edit| {
                        self.state
                            .video_transition_numeric_curve_edit_would_change(
                                payload.transition_id,
                                &payload.parameter,
                                edit,
                            )
                            .unwrap_or(false)
                    })
            }
            VideoTransitionProductAction::ToggleCurrentKey(payload) => self
                .state
                .video_transition_key_edit_available(payload.transition_id, &payload.parameter),
            VideoTransitionProductAction::SetRange(payload) => {
                self.state.video_transition_range_edit_available(
                    payload.transition_id,
                    payload.requested_range,
                )
            }
            VideoTransitionProductAction::Remove(payload) => {
                self.state.video_transition_removal_available(payload.transition_id)
            }
        }
    }

    fn allows_viewer(&self, action: &ViewerProductAction) -> bool {
        let Some(_sequence) = self.state.active_sequence() else {
            return false;
        };
        match action {
            ViewerProductAction::SetPreviewResolutionScale(_) => true,
            ViewerProductAction::OpenSource(payload) => {
                self.state.can_open_source_monitor(payload.asset_id)
            }
            ViewerProductAction::ControlSource(payload) => {
                self.state.source_monitor_id() == Some(payload.source_id)
                    && (self.state.source_transport_available()
                        || payload.command == ViewerSourceCommand::ReturnProgram)
                    && match payload.command {
                        ViewerSourceCommand::Insert => self
                            .state
                            .source_edit_projection()
                            .is_some_and(|projection| projection.insert_enabled),
                        ViewerSourceCommand::Overwrite => self
                            .state
                            .source_edit_projection()
                            .is_some_and(|projection| projection.overwrite_enabled),
                        _ => true,
                    }
            }
        }
    }

    fn allows_clip(&self, action: &ClipProductAction) -> bool {
        let Some(sequence) = self.state.active_sequence() else {
            return false;
        };
        match action {
            ClipProductAction::SetEnabled(payload) => self
                .state
                .clip_enabled_write_would_change(payload.clip_id, payload.enabled)
                .unwrap_or(false),
            ClipProductAction::SetSolidColor(payload) => self
                .state
                .clip_solid_color_write_would_change(payload.clip_id, payload.color)
                .unwrap_or(false),
            ClipProductAction::SetBlendMode(payload) => self
                .state
                .clip_blend_mode_write_would_change(payload.clip_id, payload.blend_mode)
                .unwrap_or(false),
            ClipProductAction::SetRate(payload) => {
                if payload.rate.numerator() == 0 {
                    return false;
                }
                let clip_ids = if payload.include_linked {
                    clip_selection_unit(sequence, payload.clip_id).unwrap_or_default()
                } else {
                    vec![payload.clip_id]
                };
                !clip_ids.is_empty()
                    && clip_ids.iter().all(|clip_id| {
                        product_clip(sequence, *clip_id).is_some_and(|target| target.track_unlocked)
                    })
                    && clip_ids.iter().any(|clip_id| {
                        product_clip(sequence, *clip_id)
                            .is_some_and(|target| target.clip.source_time_scale() != payload.rate)
                    })
            }
            ClipProductAction::HoldFrame(payload) => product_clip(sequence, payload.clip_id)
                .is_some_and(|target| {
                    target.track_unlocked
                        && target.is_video_track
                        && target.clip.source_time_scale().numerator() != 0
                        && payload.sequence_time.time_base == sequence.time_base()
                        && TimelineTime::from_frame_position(payload.sequence_time)
                            .is_ok_and(|time| target.clip.contains(time).unwrap_or(false))
                }),
            ClipProductAction::WriteParameterValues(payload) => self
                .state
                .clip_parameter_writes_would_change(std::slice::from_ref(payload.as_ref()))
                .unwrap_or(false),
            ClipProductAction::WriteParameterBatch(batch) => {
                self.state.clip_parameter_writes_would_change(batch).unwrap_or(false)
            }
            ClipProductAction::ToggleCurrentKey(payload) => self
                .state
                .clip_current_key_toggle_available(payload.clip_id, &payload.parameter),
            ClipProductAction::EditNumericCurve(payload) => {
                self.state.clip_numeric_curve_payload_would_change(payload).unwrap_or(false)
            }
            ClipProductAction::CurveClipboard(payload) => {
                self.state.curve_clipboard_available(payload)
            }
        }
    }

    fn allows_project(&self, action: &ProjectProductAction) -> bool {
        match action {
            ProjectProductAction::CreateWithSettings(payload) => {
                !payload.project_file.as_os_str().is_empty()
            }
            ProjectProductAction::RecoverFromAutosave(payload) => {
                recovery_candidate_is_addressable(&payload.candidate)
            }
            ProjectProductAction::UpdateNewSequenceDefaults(payload) => {
                self.state.authoring.as_ref().is_some_and(|session| {
                    session.document().new_sequence_defaults != payload.settings
                })
            }
            ProjectProductAction::UpdateColorEnvironment(payload) => {
                self.state.authoring.as_ref().is_some_and(|session| {
                    session.document().color_environment != payload.color_environment
                })
            }
            ProjectProductAction::RetryAutosave => {
                self.state.save_retry_available()
                    && self.state.save_recovery().is_some_and(|issue| issue.autosave)
            }
            ProjectProductAction::UpdateSettings(payload) => {
                self.state.authoring.as_ref().is_some_and(|session| {
                    let document = session.document();
                    document.settings.proxy_enabled != payload.proxy_enabled
                        || payload
                            .color_environment
                            .as_ref()
                            .is_some_and(|color| *color != document.color_environment)
                })
            }
        }
    }

    fn allows_sequence(&self, action: &SequenceProductAction) -> bool {
        let Some(session) = self.state.authoring.as_ref() else {
            return false;
        };
        let document = session.document();
        let active = document.sequences.active_sequence_id;
        match action {
            SequenceProductAction::ReturnToParent => !session.navigation_stack().is_empty(),
            SequenceProductAction::SetActiveDefault => {
                document.sequences.default_sequence_id != active
            }
            SequenceProductAction::New => true,
            SequenceProductAction::CreateNamed(payload) => {
                !payload.name.trim().is_empty()
                    && payload
                        .duplicate_of
                        .is_none_or(|id| document.sequences.sequence(id).is_some())
            }
            SequenceProductAction::SwitchActive(payload) => {
                active != payload.sequence_id
                    && document.sequences.sequence(payload.sequence_id).is_some()
            }
            SequenceProductAction::OpenNested(payload) => {
                self.state.can_open_nested_sequence(payload.sequence_id)
            }
            SequenceProductAction::Duplicate(payload) => {
                document.sequences.sequence(payload.sequence_id).is_some()
            }
            SequenceProductAction::Delete(payload) => {
                self.state.can_delete_sequence(payload.sequence_id)
            }
            SequenceProductAction::UpdateSettings(payload) => {
                document.sequences.sequence(payload.sequence_id).is_some_and(|sequence| {
                    let name = payload.name.trim();
                    !name.is_empty()
                        && (sequence.name != name || payload.changes_render_settings(sequence))
                })
            }
            SequenceProductAction::SetMusicalTimeReference(payload) => {
                document.sequences.sequence(payload.sequence_id).is_some_and(|sequence| {
                    sequence.audio_program.musical_timeline != payload.reference
                })
            }
        }
    }

    fn allows_export(&self, action: &ExportProductAction) -> bool {
        match action {
            ExportProductAction::EditDraft(edit) => match edit.as_ref() {
                ExportDraftEdit::BuiltinPreset(preset) => {
                    self.state.export_draft.selected_builtin_preset != *preset
                        || self.state.export_draft.preset != preset.preset()
                }
                ExportDraftEdit::Preset(preset) => self.state.export_draft.preset != *preset,
                ExportDraftEdit::Sequence(sequence_id) => {
                    sequence_id
                        .is_none_or(|sequence_id| self.state.sequence_by_id(sequence_id).is_some())
                        && self.state.export_draft.selected_sequence_id != *sequence_id
                }
                ExportDraftEdit::Range(range) => self.state.export_draft.range != *range,
                ExportDraftEdit::OutputPath(output_path) => {
                    self.state.export_draft.output_path != *output_path
                }
                ExportDraftEdit::OutputPolicy(policy) => {
                    self.state.export_draft_output_policy() != *policy
                        && (*policy == mondrian_export::preset::ExportOutputPolicy::CreateNew
                            || self.state.can_replace_export_output())
                }
                ExportDraftEdit::ImportAncillary(path) => !path.as_os_str().is_empty(),
                ExportDraftEdit::ClearAncillary => self.state.export_draft.ancillary.is_some(),
                ExportDraftEdit::ImportRegulatoryPse(path) => !path.as_os_str().is_empty(),
                ExportDraftEdit::ClearRegulatoryPse => {
                    self.state.export_draft.regulatory_pse.is_some()
                }
            },
            ExportProductAction::Enqueue(request) => {
                let sequence = request.sequence_id.map_or_else(
                    || self.state.active_sequence(),
                    |sequence_id| self.state.sequence_by_id(sequence_id),
                );
                !request.output_path.as_os_str().is_empty()
                    && (request.output_policy
                        == mondrian_export::preset::ExportOutputPolicy::CreateNew
                        || request.preset.supports_replace_existing())
                    && sequence.is_some_and(|sequence| {
                        mondrian_export::delivery::resolve_export_delivery(
                            &request.preset,
                            &sequence.settings,
                            self.state.project_color_environment(),
                        )
                        .is_ok()
                    })
            }
            ExportProductAction::EnqueueDraft => self.state.can_enqueue_export_draft(),
            ExportProductAction::Cancel(job_id) => self.state.render_queue.can_cancel(*job_id),
            ExportProductAction::Retry(payload) => {
                payload.output_path.as_ref().is_none_or(|path| !path.as_os_str().is_empty())
                    && self.state.render_queue.can_retry(payload.job_id)
            }
            ExportProductAction::ClearTerminalHistory => {
                self.state.render_queue.has_terminal_history()
            }
        }
    }

    fn allows_visual_effect(&self, action: &VisualEffectProductAction) -> bool {
        if let VisualEffectProductAction::InstallOpenFxBundle(payload) = action {
            return payload.path.is_absolute();
        }
        let Some(sequence) = self.state.active_sequence() else {
            return false;
        };
        match action {
            VisualEffectProductAction::InstallOpenFxBundle(_) => false,
            VisualEffectProductAction::AddToClip(payload) => {
                visual_effect_clip(sequence, payload.clip_id).is_some_and(|target| {
                    target.track_unlocked
                        && target.is_video_track
                        && (!payload.effect_type.requires_clip_media()
                            || target.clip.media_asset_id().is_some())
                        && target.clip.effect_insertion_index(&payload.effect_type).is_ok()
                        && mondrian_effects::effect_definition(&payload.effect_type)
                            .is_some_and(|definition| definition.supports_visual_evaluation())
                })
            }
            VisualEffectProductAction::Select(payload) => {
                visual_effect_target(sequence, payload.clip_id, payload.effect_id).is_some()
                    && self.state.primary_selected_effect().is_none_or(|selected| {
                        selected.clip.clip_id != payload.clip_id
                            || selected.effect_id != payload.effect_id
                    })
            }
            VisualEffectProductAction::SetEnabled(payload) => {
                visual_effect_target(sequence, payload.clip_id, payload.effect_id).is_some_and(
                    |target| {
                        target.track_unlocked
                            && target.effect.is_enabled != payload.enabled
                            && target
                                .clip
                                .validate_effect_enabled_change(payload.effect_id, payload.enabled)
                                .is_ok()
                    },
                )
            }
            VisualEffectProductAction::AnalyzeStabilization(payload) => {
                self.state.can_analyze_clip_stabilization()
                    && visual_effect_target(sequence, payload.clip_id, payload.effect_id)
                        .is_some_and(|target| {
                            target.track_unlocked
                                && target.clip.media_asset_id().is_some()
                                && target.effect.effect_type
                                    == mondrian_effects::EffectType::Stabilizer
                        })
            }
            VisualEffectProductAction::CancelStabilization(payload) => matches!(
                self.state.clip_stabilization_status(payload.clip_id, payload.effect_id, false),
                super::clip_analysis::ClipAnalysisStatus::Analyzing { .. }
            ),
            VisualEffectProductAction::AnalyzePointTracking(payload) => {
                self.state.can_analyze_point_tracking()
                    && visual_effect_target(sequence, payload.clip_id, payload.effect_id)
                        .is_some_and(|target| {
                            target.track_unlocked
                                && target.clip.media_asset_id().is_some()
                                && target.effect.effect_type
                                    == mondrian_effects::EffectType::PointTracker
                        })
            }
            VisualEffectProductAction::CancelPointTracking(payload) => matches!(
                self.state.point_tracking_status(payload.clip_id, payload.effect_id, false),
                super::clip_analysis::ClipAnalysisStatus::Analyzing { .. }
            ),
            VisualEffectProductAction::BakePointTrack(payload) => self.state.can_bake_point_track(
                payload.clip_id,
                payload.effect_id,
                payload.target_clip_id,
            ),
            VisualEffectProductAction::AnalyzeMotion(payload) => {
                self.state.can_analyze_motion(payload.clip_id, payload.effect_id)
            }
            VisualEffectProductAction::CancelMotion(payload) => {
                self.state.can_cancel_motion(payload.clip_id, payload.effect_id)
            }
            VisualEffectProductAction::BakeCamera(payload) => {
                self.state.can_bake_camera(payload.clip_id, payload.effect_id)
            }
            VisualEffectProductAction::BakePlanarTrack(payload) => self
                .state
                .can_bake_planar_track(payload.clip_id, payload.effect_id, payload.target_clip_id),
            VisualEffectProductAction::PressButton(payload) => {
                visual_effect_target(sequence, payload.target.clip_id, payload.target.effect_id)
                    .is_some_and(|target| {
                        target.track_unlocked
                            && target.effect.is_enabled
                            && mondrian_effects::effect_definition(&target.effect.effect_type)
                                .is_some_and(|definition| {
                                    definition
                                        .buttons()
                                        .iter()
                                        .any(|button| button.enabled && button.name == payload.name)
                                })
                    })
            }
            VisualEffectProductAction::SetImageInputs(payload) => {
                visual_effect_target(sequence, payload.clip_id, payload.effect_id).is_some_and(
                    |target| {
                        target.track_unlocked
                            && (payload.inputs.is_none()
                                || !target.effect.effect_type.requires_title_geometry())
                            && target.clip.image_inputs_for_effect(payload.effect_id)
                                != payload.inputs.as_deref()
                    },
                )
            }
            VisualEffectProductAction::Remove(payload) => {
                visual_effect_target(sequence, payload.clip_id, payload.effect_id)
                    .is_some_and(|target| target.track_unlocked)
            }
            VisualEffectProductAction::Reorder(payload) => {
                visual_effect_target(sequence, payload.clip_id, payload.effect_id).is_some_and(
                    |target| {
                        target.track_unlocked
                            && target
                                .clip
                                .effect_relative_placement_would_change(
                                    payload.effect_id,
                                    payload.placement,
                                )
                                .unwrap_or(false)
                    },
                )
            }
            VisualEffectProductAction::SetParameterValue(payload) => {
                visual_effect_target(sequence, payload.clip_id, payload.effect_id).is_some_and(
                    |target| {
                        if !target.track_unlocked {
                            return false;
                        }
                        visual_effect_author_time(self.state, sequence, target.clip)
                            .and_then(|time| {
                                target
                                    .effect
                                    .properties
                                    .prepare_parameter_write(&payload.write, time)
                                    .ok()
                                    .flatten()
                            })
                            .is_some()
                    },
                )
            }
            VisualEffectProductAction::EditNumericCurve(payload) => {
                super::clip_authoring::numeric_curve_edit_from_payload(&payload.edit)
                    .ok()
                    .and_then(|edit| {
                        self.state
                            .effect_numeric_curve_edit_would_change(
                                payload.clip_id,
                                payload.effect_id,
                                &payload.parameter,
                                edit,
                            )
                            .ok()
                    })
                    .unwrap_or(false)
            }
            VisualEffectProductAction::ToggleCurrentKey(payload) => {
                self.state.effect_current_key_toggle_available(
                    payload.clip_id,
                    payload.effect_id,
                    &payload.parameter,
                )
            }
            VisualEffectProductAction::ResetChannelMixerMatrix(payload) => {
                visual_effect_target(sequence, payload.clip_id, payload.effect_id).is_some_and(
                    |target| {
                        target.track_unlocked
                            && target.effect.effect_type
                                == mondrian_effects::EffectType::ChannelMixer
                            && super::channel_mixer_matrix::channel_mixer_matrix_reset_would_change(
                                target.effect,
                            )
                    },
                )
            }
        }
    }

    fn allows_grade(&self, action: &GradeProductAction) -> bool {
        let Some(sequence) = self.state.active_sequence() else {
            return false;
        };
        let scope_exists = |scope: GradeScope| match scope {
            GradeScope::Clip(_) => {
                super::grade_authoring::validate_grade_scope_write(sequence, scope).is_ok()
            }
            GradeScope::GroupPre(group_id) | GradeScope::GroupPost(group_id) => {
                sequence.grade_groups.iter().any(|group| group.id == group_id)
            }
            GradeScope::Timeline => true,
        };
        let definition = |definition_id| sequence.grade_definition(definition_id);
        match action {
            GradeProductAction::CreateDefinition(payload) => {
                !payload.name.trim().is_empty() && payload.assign_to.is_none_or(scope_exists)
            }
            GradeProductAction::Assign(payload) => {
                scope_exists(payload.scope)
                    && payload.definition_id.is_none_or(|id| definition(id).is_some())
                    && grade_scope_assignment(sequence, payload.scope) != payload.definition_id
            }
            GradeProductAction::CreateGroup(payload) => {
                !payload.name.trim().is_empty()
                    && payload.clip_id.is_none_or(|clip_id| scope_exists(GradeScope::Clip(clip_id)))
            }
            GradeProductAction::AddVersion(payload) => definition(payload.definition_id)
                .is_some_and(|definition| {
                    !payload.name.trim().is_empty()
                        && definition.versions.len() < mondrian_core::MAX_GRADE_VERSIONS
                        && definition.active().is_some()
                }),
            GradeProductAction::ActivateVersion(payload) => definition(payload.definition_id)
                .is_some_and(|definition| {
                    definition.active_version != payload.version_id
                        && definition
                            .versions
                            .iter()
                            .any(|version| version.id == payload.version_id)
                }),
            GradeProductAction::ReplaceActiveGraph(payload) => definition(payload.definition_id)
                .and_then(|definition| definition.active())
                .is_some_and(|version| {
                    version.graph != payload.graph && payload.graph.validate_author_state().is_ok()
                }),
            GradeProductAction::AddEffect(payload) => definition(payload.definition_id)
                .and_then(|definition| definition.active())
                .is_some_and(|version| {
                    version.graph.nodes.len() < mondrian_core::MAX_GRADE_GRAPH_NODES
                        && !payload.effect_type.requires_clip_media()
                        && !payload.effect_type.requires_title_geometry()
                        && mondrian_effects::effect_definition(&payload.effect_type)
                            .is_some_and(|effect| effect.supports_visual_evaluation())
                }),
        }
    }

    fn allows_gallery(&self, action: &GalleryProductAction) -> bool {
        let Some(session) = self.state.authoring.as_ref() else {
            return false;
        };
        let document = session.document();
        let still = |still_id| document.gallery.stills.iter().find(|still| still.id == still_id);
        match action {
            GalleryProductAction::CaptureStill(payload) => {
                document.gallery.stills.len() < mondrian_core::MAX_GALLERY_STILLS
                    && self.state.active_sequence().is_some()
                    && !payload.name.trim().is_empty()
                    && payload.raster.validate().is_ok()
                    && payload.statistics.validate().is_ok()
            }
            GalleryProductAction::RenameStill(payload) => {
                still(payload.still_id).is_some_and(|still| {
                    !payload.name.trim().is_empty() && still.name != payload.name.trim()
                })
            }
            GalleryProductAction::RemoveStill(payload) => still(payload.still_id).is_some(),
            GalleryProductAction::SetComparison(payload) => {
                payload.layout.validate()
                    && payload.still_id.is_none_or(|still_id| still(still_id).is_some())
            }
            GalleryProductAction::ApplyShotMatch(payload) => {
                still(payload.still_id).is_some()
                    && !payload.version_name.trim().is_empty()
                    && payload.target_statistics.validate().is_ok()
                    && self.state.active_sequence().is_some_and(|sequence| {
                        sequence.grade_definition(payload.definition_id).is_some_and(|definition| {
                            definition.versions.len() < mondrian_core::MAX_GRADE_VERSIONS
                                && definition.active().is_some()
                        })
                    })
            }
        }
    }

    fn allows_visual_mask(&self, action: &VisualMaskProductAction) -> bool {
        visual_mask_action_available(self.state, action)
    }
}

fn grade_scope_assignment(sequence: &Sequence, scope: GradeScope) -> Option<GradeDefinitionId> {
    match scope {
        GradeScope::Clip(clip_id) => sequence.find_clip(clip_id).and_then(|clip| clip.grade),
        GradeScope::GroupPre(group_id) => sequence
            .grade_groups
            .iter()
            .find(|group| group.id == group_id)
            .and_then(|group| group.pre_clip_grade),
        GradeScope::GroupPost(group_id) => sequence
            .grade_groups
            .iter()
            .find(|group| group.id == group_id)
            .and_then(|group| group.post_clip_grade),
        GradeScope::Timeline => sequence.timeline_grade,
    }
}

#[derive(Clone, Copy)]
struct VisualEffectClip<'a> {
    clip: &'a Clip,
    track_unlocked: bool,
    is_video_track: bool,
}

fn product_clip(sequence: &Sequence, clip_id: ClipId) -> Option<VisualEffectClip<'_>> {
    visual_effect_clip(sequence, clip_id)
}

#[derive(Clone, Copy)]
struct VisualEffectTarget<'a> {
    clip: &'a Clip,
    effect: &'a mondrian_core::effect_data::EffectNode,
    track_unlocked: bool,
}

fn visual_effect_clip(sequence: &Sequence, clip_id: ClipId) -> Option<VisualEffectClip<'_>> {
    sequence
        .video_tracks
        .iter()
        .map(|track| (track, true))
        .chain(sequence.audio_tracks.iter().map(|track| (track, false)))
        .find_map(|(track, is_video_track)| {
            track.clips.iter().find(|clip| clip.id == clip_id).map(|clip| VisualEffectClip {
                clip,
                track_unlocked: !track.is_locked,
                is_video_track,
            })
        })
}

fn visual_effect_target(
    sequence: &Sequence,
    clip_id: ClipId,
    effect_id: EffectId,
) -> Option<VisualEffectTarget<'_>> {
    let target = visual_effect_clip(sequence, clip_id)?;
    if !target.is_video_track {
        return None;
    }
    let effect = target.clip.effects.iter().find(|effect| effect.id == effect_id)?;
    Some(VisualEffectTarget {
        clip: target.clip,
        effect,
        track_unlocked: target.track_unlocked,
    })
}

fn visual_effect_author_time(
    state: &AppState,
    sequence: &Sequence,
    clip: &Clip,
) -> Option<TimelineTime> {
    let sequence_time = state.current_timeline_time().ok().flatten().unwrap_or(sequence.playhead);
    let end = clip.end_position().ok()?;
    clip.timeline_to_clip_time(sequence_time.clamp(clip.position, end)).ok()
}

fn recovery_candidate_is_addressable(candidate: &CrashRecoveryCandidate) -> bool {
    !candidate.runtime_root.as_os_str().is_empty()
        && !candidate.project_file.as_os_str().is_empty()
        && !candidate.autosave_file.as_os_str().is_empty()
        && candidate.archive_sha256.len() == 64
        && candidate.archive_sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
        && candidate.total_snapshots > 0
}

impl AppState {
    /// Borrow the read-only admission Interface for migrated product Actions.
    pub fn product_action_availability(&self) -> ProductActionAvailability<'_> {
        ProductActionAvailability::new(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::types::{AssetId, ClipLinkGroupId};
    use mondrian_core::Rational;
    use mondrian_timeline::{
        audio::{AudioProcessorInstance, BUILTIN_GAIN_DEFINITION_ID},
        clip::{Clip, Transform2D},
        AudioAutomationEdit, AudioAutomationEditRequest, AudioAutomationTarget,
        AudioChannelStripOwner, AudioChannelStripRack, AudioProcessorRackAddress,
        AudioProcessorRackEdit, AudioProcessorRackPlacement, AudioRouteDestination,
        AudioRoutingEdit, AudioRoutingEditRequest, MaskRelativePlacement,
    };

    fn tt(frame: i64, time_base: Rational) -> TimelineTime {
        let numerator = frame.checked_mul(time_base.num).expect("test time fits");
        TimelineTime::new(numerator, time_base.den).expect("valid test time")
    }

    #[test]
    fn external_codec_round_trips_every_timeline_product_action() {
        let clip_id = ClipId::new();
        let track_id = TrackId::new();
        let actions = [
            ProductAction::Timeline(TimelineProductAction::SelectClip(
                TimelineSelectClipPayload {
                    clip_id,
                    mode: TimelineClipSelectionModePayload::Toggle,
                },
            )),
            ProductAction::Timeline(TimelineProductAction::MoveClip(TimelineMoveClipPayload {
                target_track_id: track_id,
                clip_id,
                position: FramePosition::new(17, Rational::new(1, 24)),
            })),
            ProductAction::Timeline(TimelineProductAction::TrimClips(TimelineTrimClipsPayload {
                clip_ids: vec![clip_id],
                edge: TimelineTrimPayloadEdge::Out,
                position: FramePosition::new(29, Rational::new(1, 24)),
            })),
            ProductAction::Timeline(TimelineProductAction::Seek(TimelineSeekPayload {
                position: FramePosition::new(21, Rational::new(1, 24)),
                source: TimelineSeekSource::PointerDrag,
            })),
            ProductAction::Timeline(TimelineProductAction::SetInOutPoint(
                TimelineSetInOutPointPayload {
                    point: TimelineInOutPointKind::In,
                    position: FramePosition::new(11, Rational::new(1, 24)),
                },
            )),
            ProductAction::Timeline(TimelineProductAction::ClearInOutPoints),
            ProductAction::Timeline(TimelineProductAction::ApplyRangeEdit(RangeEditKind::Lift)),
            ProductAction::Timeline(TimelineProductAction::ApplyRangeEdit(
                RangeEditKind::Extract,
            )),
            ProductAction::Timeline(TimelineProductAction::EditSelection(
                TimelineSelectionEdit::LinkClips,
            )),
            ProductAction::Timeline(TimelineProductAction::EditSelection(
                TimelineSelectionEdit::UnlinkClips,
            )),
            ProductAction::Timeline(TimelineProductAction::EditSelection(
                TimelineSelectionEdit::TrimClipsToPlayhead { edge: TimelineTrimPayloadEdge::Out },
            )),
            ProductAction::Timeline(TimelineProductAction::EditSelection(
                TimelineSelectionEdit::RollCutToPlayhead,
            )),
            ProductAction::Timeline(TimelineProductAction::EditSelection(
                TimelineSelectionEdit::SlipClipsByFrames { delta_frames: -1 },
            )),
            ProductAction::Timeline(TimelineProductAction::EditSelection(
                TimelineSelectionEdit::SlideClipsByFrames { delta_frames: 2 },
            )),
            ProductAction::Timeline(TimelineProductAction::EditSelection(
                TimelineSelectionEdit::SetClipsEnabled { enabled: false },
            )),
            ProductAction::Timeline(TimelineProductAction::CreateBasicTitle),
            ProductAction::Timeline(TimelineProductAction::CreateTimecodeTitle),
            ProductAction::Timeline(TimelineProductAction::CreateNumbersTitle),
            ProductAction::Timeline(TimelineProductAction::CreateClipInfoTitle),
            ProductAction::Timeline(TimelineProductAction::CreateMetadataBurnIn),
            ProductAction::Timeline(TimelineProductAction::PlaceAsset(
                TimelineDropAssetPayload {
                    asset_id: AssetId::new(),
                    target_track_id: track_id,
                    position: FramePosition::new(33, Rational::new(1, 25)),
                },
            )),
            ProductAction::Timeline(TimelineProductAction::PlaceFile(TimelineDropFilePayload {
                path: PathBuf::from("E:/media/external.mov"),
                target_track_id: track_id,
                position: FramePosition::new(34, Rational::new(1, 25)),
            })),
            ProductAction::Timeline(TimelineProductAction::InsertAsset(Box::new(
                TimelineInsertAssetPayload {
                    asset_id: AssetId::new(),
                    at: tt(40, Rational::new(1, 25)),
                    source_in: TimelineTime::ZERO,
                    duration: tt(12, Rational::new(1, 25)),
                    video_target_track_id: Some(track_id),
                    audio_target_track_id: None,
                    ripple_track_ids: vec![track_id],
                    automation_policy:
                        mondrian_timeline::InsertAutomationPolicy::FollowEditorialContent,
                    transition_policy: mondrian_timeline::InsertTransitionPolicy::RejectAffected,
                    timeline_state_policy: mondrian_timeline::InsertTimelineStatePolicy::FollowEdit,
                },
            ))),
            ProductAction::Timeline(TimelineProductAction::PrecomposeSelection(
                TimelinePrecomposeSelectionPayload { name: "Nested 01".to_owned() },
            )),
        ];

        for expected in actions {
            let external = expected.clone().into_external_action();
            let decoded = ProductAction::decode_external(&external)
                .expect("valid external payload")
                .expect("recognized product action");
            assert_eq!(decoded, expected);
        }
    }

    #[test]
    fn external_timeline_work_range_codec_rejects_implicit_frame_and_unknown_kind() {
        let implicit_frame = Action::Custom {
            namespace: TIMELINE_NAMESPACE.to_owned(),
            name: TIMELINE_SET_IN_OUT_POINT.to_owned(),
            payload: serde_json::json!({ "point": "in", "frame": 10 }),
        };
        let error = ProductAction::decode_external(&implicit_frame)
            .expect_err("bare frame must not cross the exact-time boundary");
        assert_eq!(
            error.dispatch_step_id(),
            "timeline_ui_action.set_in_out_point"
        );

        let unknown_kind = Action::Custom {
            namespace: TIMELINE_NAMESPACE.to_owned(),
            name: TIMELINE_APPLY_RANGE_EDIT.to_owned(),
            payload: serde_json::json!({ "kind": "roll" }),
        };
        let error = ProductAction::decode_external(&unknown_kind)
            .expect_err("unknown Range Edit kind must fail closed");
        assert_eq!(
            error.dispatch_step_id(),
            "timeline_ui_action.apply_range_edit"
        );

        let selection_extra_field = Action::Custom {
            namespace: TIMELINE_NAMESPACE.to_owned(),
            name: TIMELINE_EDIT_SELECTION.to_owned(),
            payload: serde_json::json!({
                "link_clips": { "enabled": true },
            }),
        };
        let error = ProductAction::decode_external(&selection_extra_field)
            .expect_err("selection edit variants must reject unrelated fields");
        assert_eq!(
            error.dispatch_step_id(),
            "timeline_ui_action.edit_selection"
        );

        let unknown_selection_edit = Action::Custom {
            namespace: TIMELINE_NAMESPACE.to_owned(),
            name: TIMELINE_EDIT_SELECTION.to_owned(),
            payload: serde_json::json!({ "quantize_clips": {} }),
        };
        let error = ProductAction::decode_external(&unknown_selection_edit)
            .expect_err("unknown selection edit must fail closed");
        assert_eq!(
            error.dispatch_step_id(),
            "timeline_ui_action.edit_selection"
        );
    }

    #[test]
    fn external_timeline_gesture_codec_requires_explicit_grids_and_authoritative_tracks() {
        let clip_id = ClipId::new();
        let track_id = TrackId::new();
        for (name, payload) in [
            (
                TIMELINE_MOVE_CLIP,
                serde_json::json!({
                    "target_track_id": track_id,
                    "clip_id": clip_id,
                    "frame": 12,
                    "is_video_track": true,
                }),
            ),
            (
                TIMELINE_TRIM_CLIPS,
                serde_json::json!({
                    "clip_ids": [clip_id],
                    "edge": "out",
                    "frame": 20,
                }),
            ),
            (
                TIMELINE_SEEK,
                serde_json::json!({
                    "frame": 8,
                    "source": "settled",
                }),
            ),
        ] {
            let action = Action::Custom {
                namespace: TIMELINE_NAMESPACE.to_owned(),
                name: name.to_owned(),
                payload,
            };
            ProductAction::decode_external(&action)
                .expect_err("bare gesture frame or copied Track kind must fail closed");
        }

        let copied_track_kind = Action::Custom {
            namespace: TIMELINE_NAMESPACE.to_owned(),
            name: TIMELINE_MOVE_CLIP.to_owned(),
            payload: serde_json::json!({
                "target_track_id": track_id,
                "clip_id": clip_id,
                "position": FramePosition::new(12, Rational::new(1, 25)),
                "is_video_track": true,
            }),
        };
        ProductAction::decode_external(&copied_track_kind)
            .expect_err("Move must derive Track media kind from stable Track identity");
    }

    #[test]
    fn external_timeline_creation_codec_rejects_legacy_or_ambiguous_payloads() {
        let legacy_drop = Action::Custom {
            namespace: TIMELINE_NAMESPACE.to_owned(),
            name: "drop_asset".to_owned(),
            payload: serde_json::json!({
                "asset_id": AssetId::new(),
                "target_track_id": TrackId::new(),
                "is_video_track": true,
                "frame": 12,
            }),
        };
        assert!(ProductAction::decode_external(&legacy_drop)
            .expect("legacy name is not recognized")
            .is_none());

        let copied_track_kind = Action::Custom {
            namespace: TIMELINE_NAMESPACE.to_owned(),
            name: TIMELINE_PLACE_ASSET.to_owned(),
            payload: serde_json::json!({
                "asset_id": AssetId::new(),
                "target_track_id": TrackId::new(),
                "position": FramePosition::new(12, Rational::new(1, 25)),
                "is_video_track": true,
            }),
        };
        ProductAction::decode_external(&copied_track_kind)
            .expect_err("parallel Track media kind must fail closed");

        let legacy_insert_frames = Action::Custom {
            namespace: TIMELINE_NAMESPACE.to_owned(),
            name: TIMELINE_INSERT_ASSET.to_owned(),
            payload: serde_json::json!({
                "asset_id": AssetId::new(),
                "insert_frame": 12,
                "source_in_frame": 0,
                "duration_frames": 8,
            }),
        };
        ProductAction::decode_external(&legacy_insert_frames)
            .expect_err("bare Insert frame coordinates must fail closed");

        let title_with_payload = Action::Custom {
            namespace: TIMELINE_NAMESPACE.to_owned(),
            name: TIMELINE_CREATE_BASIC_TITLE.to_owned(),
            payload: serde_json::json!({ "duration_frames": 125 }),
        };
        ProductAction::decode_external(&title_with_payload)
            .expect_err("Basic Title creation owns its current edit-range policy");
    }

    #[test]
    fn external_codec_round_trips_every_track_product_action() {
        let track_id = TrackId::new();
        let anchor_id = TrackId::new();
        let actions = [
            ProductAction::Track(TrackProductAction::Add(TrackAddPayload {
                kind: TrackAddKind::Video,
            })),
            ProductAction::Track(TrackProductAction::Move(TrackMovePayload {
                track_id,
                placement: TrackRelativePlacement::After(anchor_id),
            })),
            ProductAction::Track(TrackProductAction::SetAuthorControl(
                TrackSetAuthorControlPayload {
                    track_id,
                    control: TrackAuthorControl::Lock,
                    enabled: true,
                },
            )),
            ProductAction::Track(TrackProductAction::SetEditPolicy(
                TrackSetEditPolicyPayload {
                    track_id,
                    control: TrackEditPolicyControl::SyncLock,
                    enabled: false,
                },
            )),
        ];

        for expected in actions {
            let decoded = ProductAction::decode_external(&expected.clone().into_external_action())
                .expect("valid external payload")
                .expect("recognized Track product action");
            assert_eq!(decoded, expected);
        }
    }

    #[test]
    fn external_track_codec_rejects_unknown_fields_and_malformed_relative_placement() {
        let unknown_field = Action::Custom {
            namespace: TRACK_NAMESPACE.to_owned(),
            name: TRACK_SET_AUTHOR_CONTROL.to_owned(),
            payload: serde_json::json!({
                "track_id": TrackId::new(),
                "control": "lock",
                "enabled": true,
                "is_video_track": true,
            }),
        };
        let error = ProductAction::decode_external(&unknown_field)
            .expect_err("recognized Track payload must reject legacy fields");
        assert_eq!(error.dispatch_step_id(), "track_action.set_author_control");

        let malformed_placement = Action::Custom {
            namespace: TRACK_NAMESPACE.to_owned(),
            name: TRACK_MOVE.to_owned(),
            payload: serde_json::json!({
                "track_id": TrackId::new(),
                "placement": { "before": null },
            }),
        };
        let error = ProductAction::decode_external(&malformed_placement)
            .expect_err("malformed stable placement must fail closed");
        assert_eq!(error.dispatch_step_id(), "track_action.move");
    }

    #[test]
    fn external_codec_round_trips_every_asset_product_action() {
        let asset_id = AssetId::new();
        let folder_id = "folder-a".to_owned();
        let actions = vec![
            ProductAction::Asset(AssetProductAction::PrepareDrag(AssetTargetPayload {
                asset_id,
            })),
            ProductAction::Asset(AssetProductAction::RefreshAudioComponents(
                AssetTargetPayload { asset_id },
            )),
            ProductAction::Asset(AssetProductAction::RebindAudioComponent(
                AssetAudioComponentRebindPayload {
                    asset_id,
                    component_id: AudioSourceComponentId::new(),
                    stream_index: 3,
                },
            )),
            ProductAction::Asset(AssetProductAction::CreateGenerated(
                AssetCreateGeneratedPayload {
                    kind: GeneratedAssetKind::SolidColor,
                    folder_id: Some(folder_id.clone()),
                },
            )),
            ProductAction::Asset(AssetProductAction::CreateFolder(AssetCreateFolderPayload {
                parent_folder_id: Some(folder_id.clone()),
            })),
            ProductAction::Asset(AssetProductAction::ImportFiles(Box::new(
                AssetImportFilesPayload {
                    paths: vec![PathBuf::from("media.mov")],
                    folder_id: Some(folder_id.clone()),
                },
            ))),
            ProductAction::Asset(AssetProductAction::Relink(AssetRelinkPayload {
                asset_id,
                path: PathBuf::from("replacement.mov"),
            })),
            ProductAction::Asset(AssetProductAction::DecideRelink(AssetRelinkDecision {
                asset_id,
                generation: 2,
                operation_id: 8,
                accept: true,
            })),
            ProductAction::Asset(AssetProductAction::SetInterpretation(
                AssetSetInterpretationPayload {
                    asset_id,
                    interpretation: AssetMediaInterpretation::default(),
                },
            )),
            ProductAction::Asset(AssetProductAction::Rename(AssetRenamePayload {
                asset_id,
                name: "Interview A".to_owned(),
            })),
            ProductAction::Asset(AssetProductAction::RenameFolder(AssetRenameFolderPayload {
                folder_id: folder_id.clone(),
                name: "Interviews".to_owned(),
            })),
            ProductAction::Asset(AssetProductAction::SetProxyMode(AssetSetProxyModePayload {
                asset_id,
                enabled: true,
            })),
            ProductAction::Asset(AssetProductAction::RetryProxy(AssetTargetPayload {
                asset_id,
            })),
            ProductAction::Asset(AssetProductAction::RemoveEntries(Box::new(
                AssetLibrarySelectionPayload {
                    asset_ids: vec![asset_id],
                    folder_ids: vec![folder_id.clone()],
                },
            ))),
            ProductAction::Asset(AssetProductAction::MoveEntries(Box::new(
                AssetLibraryMovePayload {
                    asset_ids: vec![asset_id],
                    folder_ids: vec![folder_id],
                    target_folder_id: Some("folder-b".to_owned()),
                },
            ))),
        ];

        for expected in actions {
            let external = expected.clone().into_external_action();
            let decoded = ProductAction::decode_external(&external)
                .expect("valid external payload")
                .expect("recognized Asset product action");
            assert_eq!(decoded, expected);
        }
    }

    #[test]
    fn external_codec_rejects_unknown_asset_payload_fields() {
        let action = Action::Custom {
            namespace: ASSET_NAMESPACE.to_owned(),
            name: ASSET_PREPARE_DRAG.to_owned(),
            payload: serde_json::json!({
                "asset_id": AssetId::new(),
                "legacy_folder_hint": "bin-a",
            }),
        };

        let error = ProductAction::decode_external(&action)
            .expect_err("recognized Asset payload must fail closed");
        assert_eq!(error.dispatch_step_id(), "asset_action.prepare_drag");
    }

    #[test]
    fn external_codec_round_trips_every_video_transition_product_action() {
        let transition_id = VideoTransitionId::new();
        let left_clip_id = ClipId::new();
        let right_clip_id = ClipId::new();
        let range = TimelineTimeRange::new(
            TimelineTime::new(7, 20).expect("range start"),
            TimelineTime::new(1, 10).expect("range duration"),
        )
        .expect("exact range");
        let parameter = AnimationParameterAddress {
            animation_track_id: mondrian_core::AnimationTrackId::new(),
            parameter_id: mondrian_core::ParameterId::new("test.transition.scalar").unwrap(),
        };
        let actions = [
            ProductAction::VideoTransition(VideoTransitionProductAction::Select(
                VideoTransitionTargetPayload { transition_id },
            )),
            ProductAction::VideoTransition(VideoTransitionProductAction::CreateCrossDissolve(
                VideoTransitionCreateCrossDissolvePayload {
                    left_clip_id,
                    right_clip_id,
                    handle_policy: VideoTransitionHandlePolicy::Reject,
                },
            )),
            ProductAction::VideoTransition(VideoTransitionProductAction::SetRange(
                VideoTransitionSetRangePayload {
                    transition_id,
                    requested_range: range,
                    handle_policy: VideoTransitionHandlePolicy::ShortenToAvailable,
                },
            )),
            ProductAction::VideoTransition(VideoTransitionProductAction::CreateRegistered(
                VideoTransitionCreateRegisteredPayload {
                    definition_key: "test.registered.transition".to_owned(),
                    left_clip_id,
                    right_clip_id,
                    requested_range: range,
                    handle_policy: VideoTransitionHandlePolicy::Reject,
                },
            )),
            ProductAction::VideoTransition(VideoTransitionProductAction::SetParameterValue(
                Box::new(VideoTransitionSetParameterValuePayload {
                    transition_id,
                    write: ParameterValueWrite::Value {
                        parameter: parameter.clone(),
                        value: mondrian_core::PropertyValue::Double(1.5),
                    },
                }),
            )),
            ProductAction::VideoTransition(VideoTransitionProductAction::CurveClipboard(Box::new(
                VideoTransitionCurveClipboardPayload {
                    transition_id,
                    parameter: parameter.clone(),
                    operation: CurveClipboardOperation::Copy {
                        keyframe_ids: vec![KeyframeId::new()],
                    },
                },
            ))),
            ProductAction::VideoTransition(VideoTransitionProductAction::EditNumericCurve(
                Box::new(VideoTransitionEditNumericCurvePayload {
                    transition_id,
                    parameter: parameter.clone(),
                    edit: ClipCurveEditPayload::RemoveMany {
                        keyframe_ids: vec![mondrian_core::KeyframeId::new()],
                        retain_time: range.start,
                    },
                }),
            )),
            ProductAction::VideoTransition(VideoTransitionProductAction::ToggleCurrentKey(
                VideoTransitionParameterTargetPayload { transition_id, parameter },
            )),
            ProductAction::VideoTransition(VideoTransitionProductAction::Remove(
                VideoTransitionTargetPayload { transition_id },
            )),
        ];

        for expected in actions {
            let external = expected.clone().into_external_action();
            let decoded = ProductAction::decode_external(&external)
                .expect("valid external payload")
                .expect("recognized visual Transition product action");
            assert_eq!(decoded, expected);
        }
    }

    #[test]
    fn registered_transition_codec_rejects_missing_geometry_and_unknown_author_state() {
        let mut payload = serde_json::json!({
            "definition_key": "installed.transition",
            "left_clip_id": ClipId::new(), "right_clip_id": ClipId::new(),
            "handle_policy": "reject",
        });
        let make = |payload| Action::Custom {
            namespace: VIDEO_TRANSITION_NAMESPACE.to_owned(),
            name: VIDEO_TRANSITION_CREATE_REGISTERED.to_owned(),
            payload,
        };
        assert!(ProductAction::decode_external(&make(payload.clone())).is_err());
        payload["requested_range"] = serde_json::to_value(
            TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::ONE).unwrap(),
        )
        .unwrap();
        payload["native_instance"] = serde_json::json!("must not enter author payload");
        assert!(ProductAction::decode_external(&make(payload)).is_err());
    }

    #[test]
    fn external_codec_round_trips_every_viewer_product_action() {
        let actions = [ProductAction::Viewer(
            ViewerProductAction::SetPreviewResolutionScale(
                ViewerSetPreviewResolutionScalePayload { scale: 0.25 },
            ),
        )];

        for expected in actions {
            let external = expected.clone().into_external_action();
            let decoded = ProductAction::decode_external(&external)
                .expect("valid external payload")
                .expect("recognized Viewer product action");
            assert_eq!(decoded, expected);
        }
    }

    #[test]
    fn external_codec_round_trips_signed_rate_and_hold_actions() {
        let clip_id = ClipId::new();
        let actions = [
            ProductAction::Clip(ClipProductAction::SetRate(ClipSetRatePayload {
                clip_id,
                rate: TimeScale::new(-3, 2).expect("signed rate"),
                include_linked: true,
            })),
            ProductAction::Clip(ClipProductAction::HoldFrame(ClipHoldFramePayload {
                clip_id,
                sequence_time: FramePosition::new(42, mondrian_core::Rational::new(1, 25)),
            })),
        ];

        for expected in actions {
            let external = expected.clone().into_external_action();
            let decoded = ProductAction::decode_external(&external)
                .expect("valid external payload")
                .expect("recognized Clip timing action");
            assert_eq!(decoded, expected);
        }
    }

    #[test]
    fn focused_curve_clipboard_codec_requires_exact_targets_and_closed_operations() {
        let parameter = AnimationParameterAddress {
            animation_track_id: mondrian_core::AnimationTrackId::new(),
            parameter_id: mondrian_core::ParameterId::new("transform.opacity")
                .expect("parameter ID"),
        };
        for operation in [
            CurveClipboardOperation::Cut { keyframe_ids: vec![KeyframeId::new()] },
            CurveClipboardOperation::Copy { keyframe_ids: vec![KeyframeId::new()] },
            CurveClipboardOperation::Paste {},
        ] {
            let expected = ProductAction::Clip(ClipProductAction::CurveClipboard(Box::new(
                ClipCurveClipboardPayload {
                    channel_index: None,
                    clip_id: ClipId::new(),
                    parameter: parameter.clone(),
                    operation,
                },
            )));
            let action = expected.clone().into_external_action();
            assert_eq!(
                ProductAction::decode_external(&action).expect("decode"),
                Some(expected)
            );
            let Action::Custom { namespace, name, mut payload } = action else {
                panic!("custom transport");
            };
            payload["operation"]["unexpected"] = serde_json::json!(true);
            assert!(
                ProductAction::decode_external(&Action::Custom { namespace, name, payload })
                    .is_err(),
                "Copy, Cut and Paste reject unknown operation fields"
            );
        }
    }

    #[test]
    fn external_codec_round_trips_atomic_clip_parameter_writes() {
        let expected = ProductAction::Clip(ClipProductAction::WriteParameterValues(Box::new(
            ClipWriteParameterValuesPayload {
                clip_id: ClipId::new(),
                writes: vec![ParameterValueWrite::Value {
                    parameter: AnimationParameterAddress {
                        animation_track_id: mondrian_core::AnimationTrackId::new(),
                        parameter_id: mondrian_core::ParameterId::new_static("transform.position"),
                    },
                    value: PropertyValue::Vec2(glam::Vec2::new(320.0, 180.0)),
                }],
            },
        )));

        let decoded = ProductAction::decode_external(&expected.clone().into_external_action())
            .expect("valid external payload")
            .expect("recognized Clip product action");
        assert_eq!(decoded, expected);
    }

    #[test]
    fn external_codec_round_trips_every_project_product_action() {
        let actions = [
            ProductAction::Project(ProjectProductAction::CreateWithSettings(
                ProjectCreateWithSettingsPayload {
                    project_file: PathBuf::from("edit.mdp"),
                    name: "Edit".to_owned(),
                    sequence_settings: SequenceSettings::default(),
                    color_environment: ProjectColorEnvironment::default(),
                    project_settings: ProjectSettings::default(),
                },
            )),
            ProductAction::Project(ProjectProductAction::UpdateNewSequenceDefaults(
                ProjectUpdateNewSequenceDefaultsPayload { settings: SequenceSettings::default() },
            )),
            ProductAction::Project(ProjectProductAction::UpdateColorEnvironment(
                ProjectUpdateColorEnvironmentPayload {
                    color_environment: ProjectColorEnvironment::default(),
                },
            )),
            ProductAction::Project(ProjectProductAction::RetryAutosave),
            ProductAction::Project(ProjectProductAction::UpdateSettings(
                ProjectUpdateSettingsPayload { proxy_enabled: true, color_environment: None },
            )),
            ProductAction::Project(ProjectProductAction::RecoverFromAutosave(
                ProjectRecoverFromAutosavePayload {
                    candidate: CrashRecoveryCandidate {
                        project_id: mondrian_core::ProjectId::new(),
                        runtime_root: PathBuf::from("runtime"),
                        project_file: PathBuf::from("edit.mdp"),
                        canonical_target: crate::app::RecoveryCanonicalTargetEvidence::Missing,
                        autosave_file: PathBuf::from("autosave.mdp"),
                        author_generation: 4,
                        asset_library_revision: 3,
                        document_revision: 2,
                        archive_sha256: "a".repeat(64),
                        saved_at_unix_ms: 1,
                        total_snapshots: 1,
                    },
                },
            )),
        ];

        for expected in actions {
            let decoded = ProductAction::decode_external(&expected.clone().into_external_action())
                .expect("valid external payload")
                .expect("recognized Project product action");
            assert_eq!(decoded, expected);
        }
    }

    #[test]
    fn external_codec_round_trips_every_sequence_product_action() {
        let sequence_id = SequenceId::new();
        let actions = [
            ProductAction::Sequence(SequenceProductAction::ReturnToParent),
            ProductAction::Sequence(SequenceProductAction::SetActiveDefault),
            ProductAction::Sequence(SequenceProductAction::New),
            ProductAction::Sequence(SequenceProductAction::CreateNamed(
                SequenceCreateNamedPayload { name: "Rough cut".into(), duplicate_of: None },
            )),
            ProductAction::Sequence(SequenceProductAction::SwitchActive(SequenceTargetPayload {
                sequence_id,
            })),
            ProductAction::Sequence(SequenceProductAction::OpenNested(SequenceTargetPayload {
                sequence_id,
            })),
            ProductAction::Sequence(SequenceProductAction::Duplicate(SequenceTargetPayload {
                sequence_id,
            })),
            ProductAction::Sequence(SequenceProductAction::Delete(SequenceTargetPayload {
                sequence_id,
            })),
            ProductAction::Sequence(SequenceProductAction::UpdateSettings(Box::new(
                SequenceUpdateSettingsPayload {
                    sequence_id,
                    name: "Updated".to_owned(),
                    settings: SequenceSettings::default(),
                    scene_lights: None,
                    scene_camera: None,
                },
            ))),
        ];

        for expected in actions {
            let decoded = ProductAction::decode_external(&expected.clone().into_external_action())
                .expect("valid external payload")
                .expect("recognized Sequence product action");
            assert_eq!(decoded, expected);
        }
    }

    #[test]
    fn external_codec_round_trips_every_export_product_action() {
        let sequence_id = SequenceId::new();
        let job_id = JobId::new();
        let preset = ExportPreset::h264_aac_sdr_1080p();
        let actions = [
            ProductAction::Export(ExportProductAction::EditDraft(Box::new(
                ExportDraftEdit::BuiltinPreset(BuiltinExportPreset::H264AacSdr1080p),
            ))),
            ProductAction::Export(ExportProductAction::EditDraft(Box::new(
                ExportDraftEdit::Preset(preset.clone()),
            ))),
            ProductAction::Export(ExportProductAction::EditDraft(Box::new(
                ExportDraftEdit::Sequence(Some(sequence_id)),
            ))),
            ProductAction::Export(ExportProductAction::EditDraft(Box::new(
                ExportDraftEdit::Range(TimelineExportRange::EntireSequence),
            ))),
            ProductAction::Export(ExportProductAction::EditDraft(Box::new(
                ExportDraftEdit::OutputPath("delivery.mp4".to_owned()),
            ))),
            ProductAction::Export(ExportProductAction::Enqueue(Box::new(
                TimelineExportRequest {
                    preset,
                    sequence_id: Some(sequence_id),
                    range: TimelineExportRange::EntireSequence,
                    output_path: PathBuf::from("delivery.mp4"),
                    output_policy: mondrian_export::preset::ExportOutputPolicy::CreateNew,
                    regulatory_pse: None,
                    frozen_ancillary: None,
                    broadcast_qc: Some(mondrian_broadcast::BroadcastQcProfile {
                        id: "external-broadcast-profile".to_owned(),
                        edition: "2026-01".to_owned(),
                        source_sha256: [3; 32],
                        signal_color_space: mondrian_core::ColorSpace::Rec709,
                        observation_tap: mondrian_broadcast::BroadcastQcObservationTap::DeliveryPictureAfterLegalizer,
                        active_picture: mondrian_broadcast::QcActivePicture::full(1920, 1080),
                        rules: vec![mondrian_broadcast::BroadcastQcRule::SignalExcursion {
                            rule_id: "delivery-signal".to_owned(),
                            tolerance_per_mille: 50,
                            maximum_coverage_ppm: 10_000,
                            severity: mondrian_broadcast::BroadcastQcSeverity::Fail,
                        }],
                        maximum_retained_findings: 1_024,
                        require_regulatory_flash_analysis: true,
                        require_encoded_artifact_revalidation: true,
                    }),
                },
            ))),
            ProductAction::Export(ExportProductAction::Cancel(job_id)),
            ProductAction::Export(ExportProductAction::Retry(ExportRetryPayload {
                job_id,
                output_path: Some(PathBuf::from("retry.mp4")),
            })),
            ProductAction::Export(ExportProductAction::EnqueueDraft),
            ProductAction::Export(ExportProductAction::EditDraft(Box::new(
                ExportDraftEdit::OutputPolicy(mondrian_export::preset::ExportOutputPolicy::OverwriteExisting),
            ))),
            ProductAction::Export(ExportProductAction::EditDraft(Box::new(ExportDraftEdit::ImportAncillary(PathBuf::from("canonical.json"))))),
            ProductAction::Export(ExportProductAction::EditDraft(Box::new(ExportDraftEdit::ClearAncillary))),
            ProductAction::Export(ExportProductAction::EditDraft(Box::new(ExportDraftEdit::ImportRegulatoryPse(PathBuf::from("pse.json"))))),
            ProductAction::Export(ExportProductAction::EditDraft(Box::new(ExportDraftEdit::ClearRegulatoryPse))),
            ProductAction::Export(ExportProductAction::ClearTerminalHistory),
        ];

        for expected in actions {
            let decoded = ProductAction::decode_external(&expected.clone().into_external_action())
                .expect("valid external payload")
                .expect("recognized Export product action");
            assert_eq!(decoded, expected);
        }
    }

    #[test]
    fn external_codec_round_trips_every_visual_effect_product_action() {
        let clip_id = ClipId::new();
        let effect_id = EffectId::new();
        let anchor_id = EffectId::new();
        let parameter = AnimationParameterAddress {
            animation_track_id: mondrian_core::AnimationTrackId::new(),
            parameter_id: mondrian_core::ParameterId::new_static("mondrian.effect.test.amount"),
        };
        let actions = [
            ProductAction::VisualEffect(VisualEffectProductAction::InstallOpenFxBundle(
                VisualEffectInstallOpenFxBundlePayload {
                    path: PathBuf::from("E:/plugins/Basic.ofx.bundle"),
                    context: crate::openfx_host::OpenFxContext::Filter,
                },
            )),
            ProductAction::VisualEffect(VisualEffectProductAction::AddToClip(
                VisualEffectAddToClipPayload { clip_id, effect_type: EffectType::GaussianBlur },
            )),
            ProductAction::VisualEffect(VisualEffectProductAction::AddToClip(
                VisualEffectAddToClipPayload { clip_id, effect_type: EffectType::GamutCompression },
            )),
            ProductAction::VisualEffect(VisualEffectProductAction::AddToClip(
                VisualEffectAddToClipPayload {
                    clip_id,
                    effect_type: EffectType::HighlightRecovery,
                },
            )),
            ProductAction::VisualEffect(VisualEffectProductAction::AddToClip(
                VisualEffectAddToClipPayload { clip_id, effect_type: EffectType::HdrGrading },
            )),
            ProductAction::VisualEffect(VisualEffectProductAction::Select(
                VisualEffectTargetPayload { clip_id, effect_id },
            )),
            ProductAction::VisualEffect(VisualEffectProductAction::SetEnabled(
                VisualEffectSetEnabledPayload { clip_id, effect_id, enabled: false },
            )),
            ProductAction::VisualEffect(VisualEffectProductAction::AnalyzeStabilization(
                VisualEffectTargetPayload { clip_id, effect_id },
            )),
            ProductAction::VisualEffect(VisualEffectProductAction::CancelStabilization(
                VisualEffectTargetPayload { clip_id, effect_id },
            )),
            ProductAction::VisualEffect(VisualEffectProductAction::AnalyzePointTracking(
                VisualEffectTargetPayload { clip_id, effect_id },
            )),
            ProductAction::VisualEffect(VisualEffectProductAction::CancelPointTracking(
                VisualEffectTargetPayload { clip_id, effect_id },
            )),
            ProductAction::VisualEffect(VisualEffectProductAction::BakePointTrack(
                VisualEffectBakeTrackPayload { clip_id, effect_id, target_clip_id: ClipId::new() },
            )),
            ProductAction::VisualEffect(VisualEffectProductAction::AnalyzeMotion(
                VisualEffectTargetPayload { clip_id, effect_id },
            )),
            ProductAction::VisualEffect(VisualEffectProductAction::CancelMotion(
                VisualEffectTargetPayload { clip_id, effect_id },
            )),
            ProductAction::VisualEffect(VisualEffectProductAction::BakeCamera(
                VisualEffectTargetPayload { clip_id, effect_id },
            )),
            ProductAction::VisualEffect(VisualEffectProductAction::BakePlanarTrack(
                VisualEffectBakeTrackPayload { clip_id, effect_id, target_clip_id: ClipId::new() },
            )),
            ProductAction::VisualEffect(VisualEffectProductAction::Remove(
                VisualEffectTargetPayload { clip_id, effect_id },
            )),
            ProductAction::VisualEffect(VisualEffectProductAction::Reorder(
                VisualEffectReorderPayload {
                    clip_id,
                    effect_id,
                    placement: EffectRelativePlacement::After(anchor_id),
                },
            )),
            ProductAction::VisualEffect(VisualEffectProductAction::SetParameterValue(Box::new(
                VisualEffectSetParameterValuePayload {
                    clip_id,
                    effect_id,
                    write: ParameterValueWrite::Value {
                        parameter: parameter.clone(),
                        value: PropertyValue::Float(0.75),
                    },
                },
            ))),
            ProductAction::VisualEffect(VisualEffectProductAction::EditNumericCurve(Box::new(
                VisualEffectEditNumericCurvePayload {
                    clip_id,
                    effect_id,
                    parameter: parameter.clone(),
                    edit: ClipCurveEditPayload::SetInterpolation {
                        keyframe_id: KeyframeId::new(),
                        interpolation: mondrian_core::automation::InterpolationType::AutoBezier,
                    },
                },
            ))),
            ProductAction::VisualEffect(VisualEffectProductAction::ToggleCurrentKey(
                VisualEffectParameterTargetPayload { clip_id, effect_id, parameter },
            )),
            ProductAction::VisualEffect(VisualEffectProductAction::ResetChannelMixerMatrix(
                VisualEffectTargetPayload { clip_id, effect_id },
            )),
        ];

        for expected in actions {
            let decoded = ProductAction::decode_external(&expected.clone().into_external_action())
                .expect("valid external payload")
                .expect("recognized visual Effect product action");
            assert_eq!(decoded, expected);
        }
        assert_eq!(
            ProductAction::VisualEffect(VisualEffectProductAction::ResetChannelMixerMatrix(
                VisualEffectTargetPayload { clip_id, effect_id },
            ))
            .into_external_action(),
            mondrian_editor_state::Action::Custom {
                namespace: "ui.visual_effect".to_owned(),
                name: "reset_channel_mixer_matrix".to_owned(),
                payload: serde_json::json!({ "clip_id": clip_id, "effect_id": effect_id }),
            }
        );
    }

    #[test]
    fn visual_effect_image_input_action_distinguishes_clear_empty_and_missing() {
        let clip_id = ClipId::new();
        let effect_id = EffectId::new();
        for inputs in [
            None,
            Some(Vec::new()),
            Some(vec![EffectImageInput {
                port: "Mask".into(),
                source: mondrian_timeline::EffectImageInputSource::ClipImage {
                    clip_id: ClipId::new(),
                },
            }]),
        ] {
            let expected = ProductAction::VisualEffect(VisualEffectProductAction::SetImageInputs(
                VisualEffectSetImageInputsPayload { clip_id, effect_id, inputs },
            ));
            let action = expected.clone().into_external_action();
            assert_eq!(
                ProductAction::decode_external(&action).unwrap(),
                Some(expected)
            );
            let Action::Custom { namespace, name, mut payload } = action else {
                panic!("custom transport");
            };
            payload.as_object_mut().unwrap().remove("inputs").unwrap();
            assert!(
                ProductAction::decode_external(&Action::Custom { namespace, name, payload })
                    .is_err()
            );
        }
    }

    #[test]
    fn external_codec_round_trips_every_visual_mask_product_action() {
        let clip_id = ClipId::new();
        let mask_id = mondrian_core::MaskId::new();
        let anchor_id = mondrian_core::MaskId::new();
        let parameter = AnimationParameterAddress {
            animation_track_id: mondrian_core::AnimationTrackId::new(),
            parameter_id: mondrian_core::ParameterId::new_static("mondrian.mask.opacity"),
        };
        let actions = [
            ProductAction::VisualMask(VisualMaskProductAction::AddToClip(
                VisualMaskAddToClipPayload {
                    clip_id,
                    shape: mondrian_core::mask_data::MaskShape::default(),
                },
            )),
            ProductAction::VisualMask(VisualMaskProductAction::Select(VisualMaskTargetPayload {
                clip_id,
                mask_id,
            })),
            ProductAction::VisualMask(VisualMaskProductAction::SetEnabled(
                VisualMaskSetEnabledPayload { clip_id, mask_id, enabled: false },
            )),
            ProductAction::VisualMask(VisualMaskProductAction::SetParticipation(
                VisualMaskSetParticipationPayload {
                    clip_id,
                    mask_id,
                    participation: mondrian_core::mask_data::MaskParticipation::EffectOnly,
                },
            )),
            ProductAction::VisualMask(VisualMaskProductAction::SetLocked(
                VisualMaskSetLockedPayload { clip_id, mask_id, locked: true },
            )),
            ProductAction::VisualMask(VisualMaskProductAction::Remove(VisualMaskTargetPayload {
                clip_id,
                mask_id,
            })),
            ProductAction::VisualMask(VisualMaskProductAction::Reorder(VisualMaskReorderPayload {
                clip_id,
                mask_id,
                placement: MaskRelativePlacement::After(anchor_id),
            })),
            ProductAction::VisualMask(VisualMaskProductAction::SetShapeAnimationEnabled(
                VisualMaskSetShapeAnimationEnabledPayload { clip_id, mask_id, enabled: true },
            )),
            ProductAction::VisualMask(VisualMaskProductAction::WriteShape(
                VisualMaskWriteShapePayload {
                    clip_id,
                    mask_id,
                    shape: mondrian_core::mask_data::MaskShape::default(),
                    interpolation: mondrian_core::mask_data::MaskShapeInterpolation::Linear,
                },
            )),
            ProductAction::VisualMask(VisualMaskProductAction::SetParameterValue(Box::new(
                VisualMaskSetParameterValuePayload {
                    clip_id,
                    mask_id,
                    write: ParameterValueWrite::Value {
                        parameter,
                        value: PropertyValue::Float(0.75),
                    },
                },
            ))),
            ProductAction::VisualMask(VisualMaskProductAction::StartTracking(
                VisualMaskStartTrackingPayload {
                    clip_id,
                    mask_id,
                    model: mondrian_core::mask_data::MaskTrackingModel::PlanarHomography,
                    direction: mondrian_core::mask_data::MaskTrackingDirection::Both,
                    settings: mondrian_core::mask_data::MaskTrackingSettings::default(),
                },
            )),
            ProductAction::VisualMask(VisualMaskProductAction::CancelTracking(
                VisualMaskTargetPayload { clip_id, mask_id },
            )),
            ProductAction::VisualMask(VisualMaskProductAction::RecomputeTracking(
                VisualMaskTargetPayload { clip_id, mask_id },
            )),
        ];

        for expected in actions {
            let decoded = ProductAction::decode_external(&expected.clone().into_external_action())
                .expect("valid external payload")
                .expect("recognized visual Mask product action");
            assert_eq!(decoded, expected);
        }
    }

    #[test]
    fn external_codec_round_trips_audio_processor_rack_edits() {
        let request = AudioProcessorRackEditRequest {
            address: AudioProcessorRackAddress::ChannelStrip {
                owner: AudioChannelStripOwner::Track { track_id: TrackId::new() },
                rack: AudioChannelStripRack::PreFader,
            },
            edit: AudioProcessorRackEdit::Insert {
                processor: AudioProcessorInstance::built_in(BUILTIN_GAIN_DEFINITION_ID, 1),
                placement: AudioProcessorRackPlacement::End,
            },
        };
        let expected = ProductAction::Audio(AudioProductAction::EditProcessorRack(request));

        let external = expected.clone().into_external_action();
        let decoded = ProductAction::decode_external(&external)
            .expect("valid external payload")
            .expect("recognized product action");

        assert_eq!(decoded, expected);
    }

    #[test]
    fn external_codec_round_trips_transient_track_solo_intent() {
        let expected =
            ProductAction::Audio(AudioProductAction::SetTrackSolo(AudioTrackSoloPayload {
                track_id: TrackId::new(),
                soloed: true,
            }));

        let external = expected.clone().into_external_action();
        let decoded = ProductAction::decode_external(&external)
            .expect("valid external payload")
            .expect("recognized product action");

        assert_eq!(decoded, expected);
    }

    #[test]
    fn external_codec_round_trips_stable_audio_automation_edits() {
        let expected = ProductAction::Audio(AudioProductAction::EditAutomation(
            AudioAutomationEditRequest {
                target: AudioAutomationTarget::ChannelFader {
                    owner: AudioChannelStripOwner::Track { track_id: TrackId::new() },
                },
                edit: AudioAutomationEdit::UpsertKeyframe {
                    keyframe: mondrian_core::ExactAutomationKeyframe::linear(
                        TimelineTime::new(1, 48_000).expect("sample time"),
                        -6.0,
                    ),
                },
            },
        ));

        let external = expected.clone().into_external_action();
        let decoded = ProductAction::decode_external(&external)
            .expect("valid external payload")
            .expect("recognized product action");

        assert_eq!(decoded, expected);
    }

    #[test]
    fn external_codec_round_trips_audio_component_edits() {
        let address = mondrian_timeline::AudioComponentAddress {
            track_id: TrackId::new(),
            clip_id: ClipId::new(),
            edit_id: mondrian_core::AudioComponentEditId::new(),
        };
        let actions = [
            ProductAction::Audio(AudioProductAction::EditComponent(
                AudioComponentEditRequest {
                    address,
                    mutation: mondrian_timeline::AudioComponentMutation::SetSource {
                        value: mondrian_timeline::audio::AudioComponentSource::Media {
                            component_id: AudioSourceComponentId::new(),
                        },
                    },
                },
            )),
            ProductAction::Audio(AudioProductAction::EditComponent(
                AudioComponentEditRequest {
                    address: mondrian_timeline::AudioComponentAddress {
                        track_id: TrackId::new(),
                        clip_id: ClipId::new(),
                        edit_id: mondrian_core::AudioComponentEditId::new(),
                    },
                    mutation: mondrian_timeline::AudioComponentMutation::SetChannelMapping {
                        value: mondrian_timeline::audio::AudioComponentChannelMapping::Explicit(
                            mondrian_core::AudioChannelMixMatrix::standard(
                                mondrian_core::AudioChannelLayout::Mono,
                                mondrian_core::AudioChannelLayout::Stereo,
                            )
                            .expect("standard matrix"),
                        ),
                    },
                },
            )),
        ];

        for expected in actions {
            let external = expected.clone().into_external_action();
            let decoded = ProductAction::decode_external(&external)
                .expect("valid external payload")
                .expect("recognized product action");

            assert_eq!(decoded, expected);
        }
    }

    #[test]
    fn external_audio_component_codec_rejects_unknown_mutation_fields() {
        let action = Action::Custom {
            namespace: AUDIO_NAMESPACE.to_owned(),
            name: AUDIO_EDIT_COMPONENT.to_owned(),
            payload: serde_json::json!({
                "address": {
                    "track_id": TrackId::new(),
                    "clip_id": ClipId::new(),
                    "edit_id": mondrian_core::AudioComponentEditId::new(),
                },
                "mutation": {
                    "operation": "set_source",
                    "value": {
                        "Media": { "component_id": AudioSourceComponentId::new() },
                    },
                    "legacy_clip_id": ClipId::new(),
                },
            }),
        };

        let error = ProductAction::decode_external(&action)
            .expect_err("recognized Component mutation must reject unknown fields");
        assert_eq!(error.dispatch_step_id(), "audio_action.edit_component");
    }

    #[test]
    fn external_codec_round_trips_audio_processor_builtin_insertion_intent() {
        let expected = ProductAction::Audio(AudioProductAction::InsertBuiltInProcessor(
            AudioProcessorInsertBuiltInPayload {
                address: AudioProcessorRackAddress::ProcessingScope {
                    scope_id: mondrian_core::AudioProcessingScopeId::new(),
                },
                preset: AudioProcessorBuiltInPreset::LookaheadLimiter,
                placement: AudioProcessorRackPlacement::End,
            },
        ));

        let external = expected.clone().into_external_action();
        let decoded = ProductAction::decode_external(&external)
            .expect("valid external payload")
            .expect("recognized product action");

        assert_eq!(decoded, expected);
    }

    #[test]
    fn external_codec_round_trips_native_plugin_install_and_insertion_intents() {
        let address = AudioProcessorRackAddress::ProcessingScope {
            scope_id: mondrian_core::AudioProcessingScopeId::new(),
        };
        for expected in [
            ProductAction::Audio(AudioProductAction::InstallClapLibrary(
                AudioInstallClapLibraryPayload { path: PathBuf::from("C:/plugins/gain.clap") },
            )),
            ProductAction::Audio(AudioProductAction::InsertClapProcessor(
                AudioProcessorInsertClapPayload {
                    address,
                    plugin_id: "org.example.gain".to_owned(),
                    audio_port_configuration: Some(
                        mondrian_timeline::audio::ClapAudioPortConfigurationSelection {
                            id: 7,
                            binary_sha256: [8; 32],
                        },
                    ),
                    placement: AudioProcessorRackPlacement::End,
                },
            )),
            ProductAction::Audio(AudioProductAction::RebindClapProcessor(
                AudioProcessorRebindClapPayload {
                    address,
                    processor_id: AudioProcessorInstanceId::new(),
                },
            )),
            ProductAction::Audio(AudioProductAction::InstallVst3Plugin(
                AudioInstallVst3PluginPayload { path: PathBuf::from("C:/plugins/gain.vst3") },
            )),
            ProductAction::Audio(AudioProductAction::InsertVst3Processor(
                AudioProcessorInsertVst3Payload {
                    address,
                    class_id: "0123456789ABCDEF0123456789ABCDEF".to_owned(),
                    placement: AudioProcessorRackPlacement::End,
                },
            )),
            ProductAction::Audio(AudioProductAction::RebindVst3Processor(
                AudioProcessorRebindVst3Payload {
                    address,
                    processor_id: AudioProcessorInstanceId::new(),
                },
            )),
        ] {
            assert_eq!(
                ProductAction::decode_external(&expected.clone().into_external_action())
                    .expect("valid external payload"),
                Some(expected)
            );
        }
    }

    #[test]
    fn external_codec_round_trips_channel_strip_edits() {
        let expected = ProductAction::Audio(AudioProductAction::EditChannelStrip(
            AudioChannelStripEditRequest {
                owner: AudioChannelStripOwner::Bus { bus_id: mondrian_core::MixBusId::new() },
                edit: mondrian_timeline::AudioChannelStripEdit::SetFaderDb { value: -3.0 },
            },
        ));

        let external = expected.clone().into_external_action();
        let decoded = ProductAction::decode_external(&external)
            .expect("valid external payload")
            .expect("recognized product action");

        assert_eq!(decoded, expected);
    }

    #[test]
    fn external_codec_round_trips_audio_routing_edits() {
        let expected =
            ProductAction::Audio(AudioProductAction::EditRouting(AudioRoutingEditRequest {
                edit: AudioRoutingEdit::CreateBus {
                    name: "Dialogue".to_owned(),
                    route_to: Some(AudioRouteDestination::Output(
                        mondrian_core::ProgramOutputId::new(),
                    )),
                },
            }));

        let external = expected.clone().into_external_action();
        let decoded = ProductAction::decode_external(&external)
            .expect("valid external payload")
            .expect("recognized product action");

        assert_eq!(decoded, expected);
    }

    #[test]
    fn external_codec_distinguishes_unknown_and_malformed_known_actions() {
        let unknown = Action::Custom {
            namespace: TIMELINE_NAMESPACE.to_owned(),
            name: "extension_example".to_owned(),
            payload: serde_json::json!({"anything": true}),
        };
        assert!(ProductAction::decode_external(&unknown)
            .expect("unknown names are not decode failures")
            .is_none());

        let malformed = Action::Custom {
            namespace: TIMELINE_NAMESPACE.to_owned(),
            name: TIMELINE_MOVE_CLIP.to_owned(),
            payload: serde_json::json!({"clip_id": ClipId::new()}),
        };
        assert!(ProductAction::decode_external(&malformed).is_err());

        let unknown_audio = Action::Custom {
            namespace: AUDIO_NAMESPACE.to_owned(),
            name: "extension_example".to_owned(),
            payload: serde_json::json!({"anything": true}),
        };
        assert!(ProductAction::decode_external(&unknown_audio)
            .expect("unknown names are not decode failures")
            .is_none());

        let malformed_audio = Action::Custom {
            namespace: AUDIO_NAMESPACE.to_owned(),
            name: AUDIO_EDIT_PROCESSOR_RACK.to_owned(),
            payload: serde_json::json!({"address": {"kind": "processing_scope"}}),
        };
        let error = ProductAction::decode_external(&malformed_audio)
            .expect_err("recognized malformed payload fails closed");
        assert_eq!(error.dispatch_step_id(), "audio_action.edit_processor_rack");

        let shell_zoom = Action::Custom {
            namespace: VIEWER_NAMESPACE.to_owned(),
            name: "cycle_zoom".to_owned(),
            payload: serde_json::json!(null),
        };
        assert!(ProductAction::decode_external(&shell_zoom)
            .expect("shell-local Viewer names are not decode failures")
            .is_none());

        let malformed_clip = Action::Custom {
            namespace: CLIP_NAMESPACE.to_owned(),
            name: CLIP_WRITE_PARAMETER_VALUES.to_owned(),
            payload: serde_json::json!({"clip_id": ClipId::new()}),
        };
        let error = ProductAction::decode_external(&malformed_clip)
            .expect_err("recognized malformed Clip payload fails closed");
        assert_eq!(
            error.dispatch_step_id(),
            "clip_action.write_parameter_values"
        );

        let malformed_transition = Action::Custom {
            namespace: VIDEO_TRANSITION_NAMESPACE.to_owned(),
            name: VIDEO_TRANSITION_SET_RANGE.to_owned(),
            payload: serde_json::json!({"transition_id": VideoTransitionId::new()}),
        };
        let error = ProductAction::decode_external(&malformed_transition)
            .expect_err("recognized malformed visual Transition payload fails closed");
        assert_eq!(
            error.dispatch_step_id(),
            "video_transition_action.set_range"
        );

        for (namespace, name, step_id) in [
            (
                PROJECT_NAMESPACE,
                PROJECT_CREATE_WITH_SETTINGS,
                "project_action.create_with_settings",
            ),
            (SEQUENCE_NAMESPACE, SEQUENCE_NEW, "sequence_action.new"),
            (
                EXPORT_NAMESPACE,
                EXPORT_CLEAR_TERMINAL_HISTORY,
                "export_action.clear_terminal_history",
            ),
        ] {
            let malformed = Action::Custom {
                namespace: namespace.to_owned(),
                name: name.to_owned(),
                payload: serde_json::json!({}),
            };
            let error = ProductAction::decode_external(&malformed)
                .expect_err("recognized malformed product payload fails closed");
            assert_eq!(error.dispatch_step_id(), step_id);
        }

        for namespace in [PROJECT_NAMESPACE, SEQUENCE_NAMESPACE, EXPORT_NAMESPACE] {
            let unknown = Action::Custom {
                namespace: namespace.to_owned(),
                name: "extension_example".to_owned(),
                payload: serde_json::Value::Null,
            };
            assert!(ProductAction::decode_external(&unknown)
                .expect("unknown product name remains available to another Adapter")
                .is_none());
        }
    }

    #[test]
    fn interaction_projection_hides_state_but_preserves_lock_and_range_admission() {
        let mut sequence = Sequence::new("Edit");
        let time_base = sequence.time_base();
        let clip =
            Clip::new(AssetId::new(), tt(10, time_base), tt(20, time_base)).expect("valid clip");
        let clip_id = clip.id;
        let position_parameter = clip
            .intrinsic_parameter_bag()
            .address_for_path(Transform2D::POSITION_PATH)
            .expect("position parameter");
        let track_id = sequence.video_tracks[0].id;
        let audio_track_id = sequence.audio_tracks[0].id;
        sequence.video_tracks[0].add_clip(clip).expect("add clip");
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));

        let projection = state.product_action_availability();
        assert!(
            projection.allows(&ProductAction::Timeline(TimelineProductAction::SelectClip(
                TimelineSelectClipPayload {
                    clip_id,
                    mode: TimelineClipSelectionModePayload::Replace,
                },
            )))
        );
        assert!(
            projection.allows(&ProductAction::Timeline(TimelineProductAction::MoveClip(
                TimelineMoveClipPayload {
                    target_track_id: track_id,
                    clip_id,
                    position: FramePosition::new(12, time_base),
                }
            )))
        );
        assert!(
            !projection.allows(&ProductAction::Timeline(TimelineProductAction::MoveClip(
                TimelineMoveClipPayload {
                    target_track_id: audio_track_id,
                    clip_id,
                    position: FramePosition::new(12, time_base),
                }
            )))
        );
        assert!(
            projection.allows(&ProductAction::Timeline(TimelineProductAction::TrimClips(
                TimelineTrimClipsPayload {
                    clip_ids: vec![clip_id],
                    edge: TimelineTrimPayloadEdge::In,
                    position: FramePosition::new(15, time_base),
                },
            )))
        );
        assert!(
            !projection.allows(&ProductAction::Timeline(TimelineProductAction::TrimClips(
                TimelineTrimClipsPayload {
                    clip_ids: vec![clip_id],
                    edge: TimelineTrimPayloadEdge::In,
                    position: FramePosition::new(10, time_base),
                },
            )))
        );
        assert!(projection.allows(&ProductAction::Viewer(
            ViewerProductAction::SetPreviewResolutionScale(
                ViewerSetPreviewResolutionScalePayload { scale: 0.25 }
            )
        )));
        assert!(projection.allows(&ProductAction::Clip(
            ClipProductAction::WriteParameterValues(Box::new(ClipWriteParameterValuesPayload {
                clip_id,
                writes: vec![ParameterValueWrite::Value {
                    parameter: position_parameter.clone(),
                    value: PropertyValue::Vec2(glam::Vec2::new(10.0, 20.0)),
                }],
            }))
        )));
        assert!(!projection.allows(&ProductAction::Clip(
            ClipProductAction::WriteParameterValues(Box::new(ClipWriteParameterValuesPayload {
                clip_id,
                writes: Vec::new(),
            }))
        )));
        assert!(!projection.allows(&ProductAction::Clip(
            ClipProductAction::WriteParameterValues(Box::new(ClipWriteParameterValuesPayload {
                clip_id: ClipId::new(),
                writes: vec![ParameterValueWrite::Value {
                    parameter: position_parameter.clone(),
                    value: PropertyValue::Vec2(glam::Vec2::new(10.0, 20.0)),
                }],
            }))
        )));

        state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0].is_locked = true;
        let locked = state.product_action_availability();
        assert!(
            !locked.allows(&ProductAction::Timeline(TimelineProductAction::MoveClip(
                TimelineMoveClipPayload {
                    target_track_id: track_id,
                    clip_id,
                    position: FramePosition::new(12, time_base),
                }
            )))
        );
        assert!(
            !locked.allows(&ProductAction::Timeline(TimelineProductAction::TrimClips(
                TimelineTrimClipsPayload {
                    clip_ids: vec![clip_id],
                    edge: TimelineTrimPayloadEdge::Out,
                    position: FramePosition::new(20, time_base),
                },
            )))
        );
        assert!(!locked.allows(&ProductAction::Clip(
            ClipProductAction::WriteParameterValues(Box::new(ClipWriteParameterValuesPayload {
                clip_id,
                writes: vec![ParameterValueWrite::Value {
                    parameter: position_parameter,
                    value: PropertyValue::Vec2(glam::Vec2::new(10.0, 20.0)),
                }],
            }))
        )));
        assert!(
            locked.allows(&ProductAction::Timeline(TimelineProductAction::Seek(
                TimelineSeekPayload {
                    position: FramePosition::new(0, time_base),
                    source: TimelineSeekSource::Settled,
                }
            )))
        );
        assert!(
            !locked.allows(&ProductAction::Timeline(TimelineProductAction::Seek(
                TimelineSeekPayload {
                    position: FramePosition::new(-1, time_base),
                    source: TimelineSeekSource::Settled,
                }
            )))
        );

        let empty = AppState::new();
        assert!(
            !empty.product_action_availability().allows(&ProductAction::Timeline(
                TimelineProductAction::Seek(TimelineSeekPayload {
                    position: FramePosition::new(0, time_base),
                    source: TimelineSeekSource::Settled
                })
            ))
        );
        assert!(
            !empty.product_action_availability().allows(&ProductAction::Viewer(
                ViewerProductAction::SetPreviewResolutionScale(
                    ViewerSetPreviewResolutionScalePayload { scale: 0.25 }
                )
            ))
        );
    }

    #[test]
    fn timing_availability_observes_the_complete_link_group_and_hold_noops() {
        let mut sequence = Sequence::new("timing availability");
        let time_base = sequence.time_base();
        let group = ClipLinkGroupId::new();
        let mut video =
            Clip::new(AssetId::new(), TimelineTime::ZERO, tt(20, time_base)).expect("video Clip");
        video.link_group = Some(group);
        video
            .set_constant_source_time_map(TimelineTime::ZERO, TimeScale::ZERO)
            .expect("held video");
        let video_id = video.id;
        let mut audio =
            Clip::new(AssetId::new(), TimelineTime::ZERO, tt(20, time_base)).expect("audio Clip");
        audio.link_group = Some(group);
        let audio_id = audio.id;
        sequence.video_tracks[0].add_clip(video).expect("add video");
        sequence.audio_tracks[0].add_clip(audio).expect("add audio");
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));

        let linked_rate = ProductAction::Clip(ClipProductAction::SetRate(ClipSetRatePayload {
            clip_id: audio_id,
            rate: TimeScale::ONE,
            include_linked: true,
        }));
        let unlinked_rate = ProductAction::Clip(ClipProductAction::SetRate(ClipSetRatePayload {
            clip_id: audio_id,
            rate: TimeScale::ONE,
            include_linked: false,
        }));
        let held_again = ProductAction::Clip(ClipProductAction::HoldFrame(ClipHoldFramePayload {
            clip_id: video_id,
            sequence_time: FramePosition::new(5, time_base),
        }));
        let availability = state.product_action_availability();
        assert!(availability.allows(&linked_rate));
        assert!(!availability.allows(&unlinked_rate));
        assert!(!availability.allows(&held_again));
    }

    #[test]
    fn visual_effect_availability_uses_authoritative_targets_and_exact_noop_semantics() {
        let mut sequence = Sequence::new("Visual Effects");
        let time_base = sequence.time_base();
        let mut clip =
            Clip::new(AssetId::new(), tt(0, time_base), tt(30, time_base)).expect("valid Clip");
        let first = mondrian_effects::instantiate_effect_node(EffectType::GaussianBlur)
            .expect("registered Effect");
        let first_id = first.id;
        // The fixture's original first property was Radius before the schema
        // expanded with Direction/Repeat Edge Pixels; keep addressing the
        // Float radius explicitly so the changed-value write stays typed.
        let (_, first_property) = first
            .properties
            .iter()
            .find(|(path, _)| path.ends_with(".radius"))
            .expect("Gaussian Blur radius property");
        let parameter = AnimationParameterAddress {
            animation_track_id: first_property.track_id,
            parameter_id: first_property.descriptor.parameter_id().clone(),
        };
        let initial_value = first_property.static_value().clone();
        let second = mondrian_effects::instantiate_effect_node(EffectType::Sharpen)
            .expect("registered anchor Effect");
        let second_id = second.id;
        clip.add_effect_node(first);
        clip.add_effect_node(second);
        let clip_id = clip.id;
        sequence.video_tracks[0].add_clip(clip).expect("add Clip");
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));

        let add = ProductAction::VisualEffect(VisualEffectProductAction::AddToClip(
            VisualEffectAddToClipPayload { clip_id, effect_type: EffectType::BasicCorrection },
        ));
        let missing_add = ProductAction::VisualEffect(VisualEffectProductAction::AddToClip(
            VisualEffectAddToClipPayload {
                clip_id,
                effect_type: EffectType::External("plugin.test.missing".to_owned()),
            },
        ));
        let select = ProductAction::VisualEffect(VisualEffectProductAction::Select(
            VisualEffectTargetPayload { clip_id, effect_id: first_id },
        ));
        let set_same = ProductAction::VisualEffect(VisualEffectProductAction::SetEnabled(
            VisualEffectSetEnabledPayload { clip_id, effect_id: first_id, enabled: true },
        ));
        let set_changed = ProductAction::VisualEffect(VisualEffectProductAction::SetEnabled(
            VisualEffectSetEnabledPayload { clip_id, effect_id: first_id, enabled: false },
        ));
        let already_before = ProductAction::VisualEffect(VisualEffectProductAction::Reorder(
            VisualEffectReorderPayload {
                clip_id,
                effect_id: first_id,
                placement: EffectRelativePlacement::Before(second_id),
            },
        ));
        let move_after = ProductAction::VisualEffect(VisualEffectProductAction::Reorder(
            VisualEffectReorderPayload {
                clip_id,
                effect_id: first_id,
                placement: EffectRelativePlacement::After(second_id),
            },
        ));
        let same_parameter =
            ProductAction::VisualEffect(VisualEffectProductAction::SetParameterValue(Box::new(
                VisualEffectSetParameterValuePayload {
                    clip_id,
                    effect_id: first_id,
                    write: ParameterValueWrite::Value {
                        parameter: parameter.clone(),
                        value: initial_value,
                    },
                },
            )));
        let changed_parameter =
            ProductAction::VisualEffect(VisualEffectProductAction::SetParameterValue(Box::new(
                VisualEffectSetParameterValuePayload {
                    clip_id,
                    effect_id: first_id,
                    write: ParameterValueWrite::Value {
                        parameter,
                        value: PropertyValue::Float(3.0),
                    },
                },
            )));

        let availability = state.product_action_availability();
        assert!(availability.allows(&add));
        assert!(!availability.allows(&missing_add));
        assert!(availability.allows(&select));
        assert!(!availability.allows(&set_same));
        assert!(availability.allows(&set_changed));
        assert!(!availability.allows(&already_before));
        assert!(availability.allows(&move_after));
        assert!(!availability.allows(&same_parameter));
        assert!(availability.allows(&changed_parameter));

        state.active_sequence_mut_uncommitted().expect("Sequence").video_tracks[0].is_locked = true;
        assert!(!state.product_action_availability().allows(&add));
        assert!(!state.product_action_availability().allows(&set_changed));
        assert!(!state.product_action_availability().allows(&move_after));
        assert!(state.product_action_availability().allows(&select));
    }

    #[test]
    fn openfx_install_is_machine_local_and_requires_an_absolute_selection() {
        let state = AppState::new();
        let availability = state.product_action_availability();
        let absolute = ProductAction::VisualEffect(VisualEffectProductAction::InstallOpenFxBundle(
            VisualEffectInstallOpenFxBundlePayload {
                path: std::env::temp_dir().join("Basic.ofx.bundle"),
                context: crate::openfx_host::OpenFxContext::Filter,
            },
        ));
        let relative = ProductAction::VisualEffect(VisualEffectProductAction::InstallOpenFxBundle(
            VisualEffectInstallOpenFxBundlePayload {
                path: PathBuf::from("Basic.ofx.bundle"),
                context: crate::openfx_host::OpenFxContext::Filter,
            },
        ));
        assert!(availability.allows(&absolute));
        assert!(!availability.allows(&relative));
    }

    #[test]
    fn openfx_install_codec_keeps_generator_selection_and_legacy_filter_default() {
        use crate::openfx_host::OpenFxContext;
        let path = std::env::temp_dir().join("selected.ofx.bundle");
        let legacy: VisualEffectInstallOpenFxBundlePayload =
            serde_json::from_value(serde_json::json!({"path":path})).unwrap();
        assert_eq!(legacy.context, OpenFxContext::Filter);
        for context in [
            OpenFxContext::Generator,
            OpenFxContext::Retimer,
            OpenFxContext::Transition,
            OpenFxContext::General,
        ] {
            let action =
                ProductAction::VisualEffect(VisualEffectProductAction::InstallOpenFxBundle(
                    VisualEffectInstallOpenFxBundlePayload { path: path.clone(), context },
                ));
            assert_eq!(
                ProductAction::decode_external(&action.clone().into_external_action()).unwrap(),
                Some(action)
            );
        }
        for value in [
            serde_json::json!({"path":path,"context":"unrecognized_context"}),
            serde_json::json!({"path":path,"context":null}),
        ] {
            assert!(
                serde_json::from_value::<VisualEffectInstallOpenFxBundlePayload>(value).is_err()
            );
        }
    }

    #[test]
    fn product_availability_uses_authoritative_project_and_sequence_targets() {
        let mut state = AppState::new();
        let first = Sequence::new("First");
        let first_id = first.id;
        state.test_set_sequence(Some(first));

        let create = ProductAction::Project(ProjectProductAction::CreateWithSettings(
            ProjectCreateWithSettingsPayload {
                project_file: PathBuf::from("edit.mdp"),
                name: "Edit".to_owned(),
                sequence_settings: SequenceSettings::default(),
                color_environment: ProjectColorEnvironment::default(),
                project_settings: ProjectSettings::default(),
            },
        ));
        assert!(state.product_action_availability().allows(&create));
        let empty_create = ProductAction::Project(ProjectProductAction::CreateWithSettings(
            ProjectCreateWithSettingsPayload {
                project_file: PathBuf::new(),
                name: "Edit".to_owned(),
                sequence_settings: SequenceSettings::default(),
                color_environment: ProjectColorEnvironment::default(),
                project_settings: ProjectSettings::default(),
            },
        ));
        assert!(!state.product_action_availability().allows(&empty_create));

        let unchanged_defaults =
            ProductAction::Project(ProjectProductAction::UpdateNewSequenceDefaults(
                ProjectUpdateNewSequenceDefaultsPayload { settings: SequenceSettings::default() },
            ));
        assert!(!state.product_action_availability().allows(&unchanged_defaults));
        let mut changed_settings = SequenceSettings::default();
        changed_settings.preview.resolution_scale = 0.25;
        let changed_defaults =
            ProductAction::Project(ProjectProductAction::UpdateNewSequenceDefaults(
                ProjectUpdateNewSequenceDefaultsPayload { settings: changed_settings },
            ));
        assert!(state.product_action_availability().allows(&changed_defaults));

        assert!(state
            .product_action_availability()
            .allows(&ProductAction::Sequence(SequenceProductAction::New)));
        let second_id = state.new_sequence("Second").expect("new sequence");
        let first_target = SequenceTargetPayload { sequence_id: first_id };
        let second_target = SequenceTargetPayload { sequence_id: second_id };
        assert!(
            state.product_action_availability().allows(&ProductAction::Sequence(
                SequenceProductAction::SwitchActive(first_target)
            ))
        );
        assert!(
            !state.product_action_availability().allows(&ProductAction::Sequence(
                SequenceProductAction::SwitchActive(second_target)
            ))
        );
        assert!(
            !state.product_action_availability().allows(&ProductAction::Sequence(
                SequenceProductAction::SwitchActive(SequenceTargetPayload {
                    sequence_id: SequenceId::new(),
                })
            ))
        );
        assert!(
            state.product_action_availability().allows(&ProductAction::Sequence(
                SequenceProductAction::Duplicate(first_target)
            ))
        );
        assert!(
            state.product_action_availability().allows(&ProductAction::Sequence(
                SequenceProductAction::Delete(first_target)
            ))
        );
        assert!(
            state.product_action_availability().allows(&ProductAction::Sequence(
                SequenceProductAction::SetActiveDefault
            ))
        );
        assert!(
            !state.product_action_availability().allows(&ProductAction::Sequence(
                SequenceProductAction::ReturnToParent
            ))
        );

        let second = state.sequence_by_id(second_id).expect("second sequence");
        let unchanged = ProductAction::Sequence(SequenceProductAction::UpdateSettings(Box::new(
            SequenceUpdateSettingsPayload {
                sequence_id: second_id,
                name: second.name.clone(),
                settings: second.settings.clone(),
                scene_lights: None,
                scene_camera: None,
            },
        )));
        assert!(!state.product_action_availability().allows(&unchanged));
        let changed = ProductAction::Sequence(SequenceProductAction::UpdateSettings(Box::new(
            SequenceUpdateSettingsPayload {
                sequence_id: second_id,
                name: "Renamed".to_owned(),
                settings: second.settings.clone(),
                scene_lights: None,
                scene_camera: None,
            },
        )));
        assert!(state.product_action_availability().allows(&changed));
    }

    #[test]
    fn export_availability_rejects_noops_and_stale_targets_without_cloning_jobs() {
        let mut state = AppState::new();
        let sequence = Sequence::new("Export");
        let sequence_id = sequence.id;
        state.test_set_sequence(Some(sequence));

        let unchanged_builtin = ProductAction::Export(ExportProductAction::EditDraft(Box::new(
            ExportDraftEdit::BuiltinPreset(state.export_draft.selected_builtin_preset),
        )));
        assert!(!state.product_action_availability().allows(&unchanged_builtin));
        let output_edit = ProductAction::Export(ExportProductAction::EditDraft(Box::new(
            ExportDraftEdit::OutputPath("delivery.mp4".to_owned()),
        )));
        assert!(state.product_action_availability().allows(&output_edit));
        let select_sequence = ProductAction::Export(ExportProductAction::EditDraft(Box::new(
            ExportDraftEdit::Sequence(Some(sequence_id)),
        )));
        assert!(state.product_action_availability().allows(&select_sequence));
        let stale_sequence = ProductAction::Export(ExportProductAction::EditDraft(Box::new(
            ExportDraftEdit::Sequence(Some(SequenceId::new())),
        )));
        assert!(!state.product_action_availability().allows(&stale_sequence));

        let valid_request = TimelineExportRequest {
            preset: ExportPreset::h264_aac_sdr_1080p(),
            sequence_id: Some(sequence_id),
            range: TimelineExportRange::EntireSequence,
            output_path: PathBuf::from("delivery.mp4"),
            output_policy: mondrian_export::preset::ExportOutputPolicy::CreateNew,
            broadcast_qc: None,
            regulatory_pse: None,
            frozen_ancillary: None,
        };
        let valid_enqueue = ProductAction::Export(ExportProductAction::Enqueue(Box::new(
            valid_request.clone(),
        )));
        assert!(state.product_action_availability().allows(&valid_enqueue));
        let stale_enqueue = ProductAction::Export(ExportProductAction::Enqueue(Box::new(
            TimelineExportRequest {
                sequence_id: Some(SequenceId::new()),
                ..valid_request
            },
        )));
        assert!(!state.product_action_availability().allows(&stale_enqueue));
        let imf_enqueue = ProductAction::Export(ExportProductAction::Enqueue(Box::new(
            TimelineExportRequest {
                preset: ExportPreset::imf_app_prores_rdd45_1080p25(),
                sequence_id: Some(sequence_id),
                range: TimelineExportRange::EntireSequence,
                output_path: PathBuf::from("delivery.imf"),
                output_policy: mondrian_export::preset::ExportOutputPolicy::CreateNew,
                broadcast_qc: None,
                regulatory_pse: None,
                frozen_ancillary: None,
            },
        )));
        assert!(state.product_action_availability().allows(&imf_enqueue));
        let mut invalid_dcp = ExportPreset::smpte_dcp_2k_flat_24();
        invalid_dcp.resolution =
            Some(mondrian_export::preset::Resolution { width: 2_048, height: 1_080 });
        let dcp_enqueue = ProductAction::Export(ExportProductAction::Enqueue(Box::new(
            TimelineExportRequest {
                preset: invalid_dcp,
                sequence_id: Some(sequence_id),
                range: TimelineExportRange::EntireSequence,
                output_path: PathBuf::from("delivery.dcp"),
                output_policy: mondrian_export::preset::ExportOutputPolicy::CreateNew,
                broadcast_qc: None,
                regulatory_pse: None,
                frozen_ancillary: None,
            },
        )));
        assert!(!state.product_action_availability().allows(&dcp_enqueue));
        assert!(
            !state.product_action_availability().allows(&ProductAction::Export(
                ExportProductAction::Cancel(JobId::new())
            ))
        );
        assert!(
            !state.product_action_availability().allows(&ProductAction::Export(
                ExportProductAction::ClearTerminalHistory
            ))
        );
    }
}

/// Read-only processor input observation operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioProcessorInputQueryOperation {
    /// Inspect the actual selected class/state in a bounded control worker.
    Query,
    /// Discard this target's observations while retaining ownership of active work.
    Cancel,
}

/// Session-bound input observation intent; this never edits the project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioProcessorInputQueryPayload {
    /// Exact in-memory editing session, including across reopening the same archive.
    pub session_id: mondrian_editor_state::AuthoringSessionId,
    /// Exact active author Sequence.
    pub sequence_id: SequenceId,
    /// Canonical owner and explicit Scope occurrence.
    pub target: mondrian_audio::AudioProcessorInputInspectionTarget,
    /// Processor within the addressed rack.
    pub processor_id: AudioProcessorInstanceId,
    /// Query or cancel transient observation work.
    pub operation: AudioProcessorInputQueryOperation,
}

/// Exact transient input contract that authorized a product connection menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioProcessorInputBinding {
    /// In-memory session; reopening the same archive invalidates this binding.
    pub session_id: mondrian_editor_state::AuthoringSessionId,
    /// Canonical active Sequence identity.
    pub sequence_id: SequenceId,
    /// Canonical rack owner and explicit Scope occurrence.
    pub target: mondrian_audio::AudioProcessorInputInspectionTarget,
    /// Exact processor instance within the addressed rack.
    pub processor_id: AudioProcessorInstanceId,
    /// Identity minted for this exact successful control observation.
    pub observation_id: mondrian_core::AudioProcessorInputObservationId,
}

impl AudioProcessorInputBinding {
    pub(crate) fn query_payload(self) -> AudioProcessorInputQueryPayload {
        AudioProcessorInputQueryPayload {
            session_id: self.session_id,
            sequence_id: self.sequence_id,
            target: self.target,
            processor_id: self.processor_id,
            operation: AudioProcessorInputQueryOperation::Query,
        }
    }
}

/// Connect one source using a current realized input contract, then one author transaction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioProcessorInputConnectionPayload {
    /// Exact menu authorization; never persisted in the project.
    pub binding: AudioProcessorInputBinding,
    /// Track/Bus output tap supplying the auxiliary signal.
    pub source: mondrian_timeline::audio::AudioRouteSource,
    /// Exact definition-owned key present in the observed contract.
    pub bus_key: String,
}

/// Current-observation-bound source replacement for one retained auxiliary Route.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioProcessorInputRewirePayload {
    /// Exact current native target, input and replacement source.
    pub connection: AudioProcessorInputConnectionPayload,
    /// Existing Route whose identity and controls must be retained.
    pub route_id: mondrian_core::AudioRouteId,
    /// Source shown in the originating menu; changed routes refuse stale intents.
    pub expected_source: mondrian_timeline::audio::AudioRouteSource,
}
