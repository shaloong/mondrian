//! Modal host for app UI shell-local dialogs.
//!
//! `AppUiAppRoot` owns at most one modal at a time. Concrete dialogs stay
//! in their own modules; this enum is the narrow top-layer boundary that root
//! layout, event routing, painting, and tests can depend on.

use mondrian_ui_core::types::*;
use mondrian_ui_core::widget::{EventContext, PaintContext};
use mondrian_ui_core::{EventResult, Widget};

use crate::app_ui::about_dialog::AboutDialog;
use crate::app_ui::interpret_asset_dialog::{AppUiInterpretAssetDraft, InterpretAssetDialog};
use crate::app_ui::localization::AppUiLocale;
use crate::app_ui::new_project_dialog::{AppUiNewProjectDraft, NewProjectDialog};
use crate::app_ui::pending_close_dialog::{PendingCloseDialog, PendingCloseDialogAction};
use crate::app_ui::preferences_dialog::{
    AppUiPreferencesModel, PreferencesDialog, PreferencesDialogTab,
};
use crate::app_ui::project_settings_dialog::{AppUiProjectSettingsDraft, ProjectSettingsDialog};
use crate::app_ui::recovery_dialog::{RecoveryConfirmationDialog, RecoveryConfirmationModel};
use crate::app_ui::sequence_settings_dialog::{AppUiSequenceSettingsDraft, SequenceSettingsDialog};

use crate::app_ui::resource_dialog::ResourceDialog;

/// Shell-local modal dialog.
pub enum ShellModal {
    About(Box<AboutDialog>),
    NativeVisualQuestion(
        Box<crate::app_ui::native_visual_question_dialog::NativeVisualQuestionDialog>,
    ),
    Resource(Box<ResourceDialog>),
    InterpretAsset(Box<InterpretAssetDialog>),
    NewProject(Box<NewProjectDialog>),
    PendingClose(Box<PendingCloseDialog>),
    Preferences(Box<PreferencesDialog>),
    ProjectSettings(Box<ProjectSettingsDialog>),
    Recovery(Box<RecoveryConfirmationDialog>),
    SequenceSettings(Box<SequenceSettingsDialog>),
    MusicalTime(Box<crate::app_ui::musical_time_dialog::MusicalTimeDialog>),
    EffectImageInputs(Box<super::effect_image_inputs_dialog::EffectImageInputsDialog>),
    ExtensionScript(Box<super::extensions::ScriptEditor>),
    ExtensionPreview(Box<super::extensions::Preview>),
    ExtensionComputing(Box<super::extensions::ReviewSurface>),
    ExtensionTool(Box<super::extensions::ToolDialog>),
    ClapPortPreset(Box<super::clap_port_preset_dialog::ClapPortPresetDialog>),
    /// Live export draft settings and queue inspection.
    PanelDetails(Box<super::panels::DetailDialog>),
    /// Focused animation editor for the selected clip's transform channels.
    LayerCurves(Box<super::panels::LayerCurves>),
    WorkspaceName(Box<super::workspace_dialog::WorkspaceNameDialog>),
    ProjectPrompt(Box<super::project_prompt::ProjectPrompt>),
}

impl ShellModal {
    pub(crate) fn as_musical_time(
        &self,
    ) -> Option<&crate::app_ui::musical_time_dialog::MusicalTimeDialog> {
        match self {
            Self::MusicalTime(dialog) => Some(dialog),
            _ => None,
        }
    }
    pub(crate) fn as_musical_time_mut(
        &mut self,
    ) -> Option<&mut crate::app_ui::musical_time_dialog::MusicalTimeDialog> {
        match self {
            Self::MusicalTime(dialog) => Some(dialog),
            _ => None,
        }
    }

    pub(crate) fn native_visual_question(
        presentation: crate::app::preview_native_gui::NativeVisualQuestionPresentation,
        locale: AppUiLocale,
    ) -> Self {
        Self::NativeVisualQuestion(Box::new(
            crate::app_ui::native_visual_question_dialog::NativeVisualQuestionDialog::new(
                presentation,
                locale,
            ),
        ))
    }

    pub(crate) fn as_native_visual_question(
        &self,
    ) -> Option<&crate::app_ui::native_visual_question_dialog::NativeVisualQuestionDialog> {
        match self {
            Self::NativeVisualQuestion(dialog) => Some(dialog),
            _ => None,
        }
    }
    pub(crate) fn as_resource(&self) -> Option<&ResourceDialog> {
        match self {
            Self::Resource(dialog) => Some(dialog),
            _ => None,
        }
    }
    pub(crate) fn as_resource_mut(&mut self) -> Option<&mut ResourceDialog> {
        match self {
            Self::Resource(dialog) => Some(dialog),
            _ => None,
        }
    }

    /// Build the product about modal.
    pub fn about(locale: AppUiLocale) -> Self {
        Self::About(Box::new(AboutDialog::new(locale)))
    }

    /// Build the Interpret Footage modal from an initial draft.
    pub fn interpret_asset(draft: AppUiInterpretAssetDraft, locale: AppUiLocale) -> Self {
        Self::InterpretAsset(Box::new(InterpretAssetDialog::new(draft, locale)))
    }

    /// Build the new-project modal from an initial draft.
    pub fn new_project(draft: AppUiNewProjectDraft) -> Self {
        Self::NewProject(Box::new(NewProjectDialog::new(draft)))
    }

    /// Build the new-project modal in the selected machine-local UI language.
    pub fn new_project_with_locale(draft: AppUiNewProjectDraft, locale: AppUiLocale) -> Self {
        Self::NewProject(Box::new(NewProjectDialog::with_locale(draft, locale)))
    }

    /// Build the pending-close confirmation modal.
    pub fn pending_close(action: PendingCloseDialogAction, locale: AppUiLocale) -> Self {
        Self::PendingClose(Box::new(PendingCloseDialog::new(action, locale)))
    }

    /// Build the product preferences modal.
    pub fn preferences(model: AppUiPreferencesModel) -> Self {
        Self::Preferences(Box::new(PreferencesDialog::with_model(model)))
    }

    /// Build the product preferences modal with one selected section.
    pub fn preferences_with_tab(model: AppUiPreferencesModel, tab: PreferencesDialogTab) -> Self {
        Self::Preferences(Box::new(PreferencesDialog::with_model_and_tab(model, tab)))
    }

    /// Build the project-level color-settings modal.
    pub fn project_settings(draft: AppUiProjectSettingsDraft) -> Self {
        Self::ProjectSettings(Box::new(ProjectSettingsDialog::new(draft)))
    }

    /// Build project color settings in the selected machine-local UI language.
    pub fn project_settings_with_locale(
        draft: AppUiProjectSettingsDraft,
        locale: AppUiLocale,
    ) -> Self {
        Self::ProjectSettings(Box::new(ProjectSettingsDialog::with_locale(draft, locale)))
    }

    /// Build the startup recovery inspection modal.
    pub fn recovery(model: RecoveryConfirmationModel, locale: AppUiLocale) -> Self {
        Self::Recovery(Box::new(RecoveryConfirmationDialog::new(model, locale)))
    }

    /// Build the active-sequence settings modal.
    pub fn sequence_settings(draft: AppUiSequenceSettingsDraft) -> Self {
        Self::SequenceSettings(Box::new(SequenceSettingsDialog::new(draft)))
    }

    /// Build the sequence-settings modal in the selected machine-local UI language.
    pub fn sequence_settings_with_locale(
        draft: AppUiSequenceSettingsDraft,
        locale: AppUiLocale,
    ) -> Self {
        Self::SequenceSettings(Box::new(SequenceSettingsDialog::with_locale(draft, locale)))
    }

    /// Access the product about modal when it is active.
    pub fn as_about(&self) -> Option<&AboutDialog> {
        match self {
            Self::About(dialog) => Some(dialog.as_ref()),
            _ => None,
        }
    }

    /// Access the Interpret Footage modal when it is active.
    pub fn as_interpret_asset(&self) -> Option<&InterpretAssetDialog> {
        match self {
            Self::InterpretAsset(dialog) => Some(dialog.as_ref()),
            _ => None,
        }
    }

    /// Mutably access the Interpret Footage modal when it is active.
    pub fn as_interpret_asset_mut(&mut self) -> Option<&mut InterpretAssetDialog> {
        match self {
            Self::InterpretAsset(dialog) => Some(dialog.as_mut()),
            _ => None,
        }
    }

    /// Access the new-project modal when it is active.
    pub fn as_new_project(&self) -> Option<&NewProjectDialog> {
        match self {
            Self::NewProject(dialog) => Some(dialog.as_ref()),
            _ => None,
        }
    }

    /// Mutably access the new-project modal when it is active.
    pub fn as_new_project_mut(&mut self) -> Option<&mut NewProjectDialog> {
        match self {
            Self::NewProject(dialog) => Some(dialog.as_mut()),
            _ => None,
        }
    }

    /// Access the pending-close modal when it is active.
    pub fn as_pending_close(&self) -> Option<&PendingCloseDialog> {
        match self {
            Self::PendingClose(dialog) => Some(dialog.as_ref()),
            _ => None,
        }
    }

    /// Access the preferences modal when it is active.
    pub fn as_preferences(&self) -> Option<&PreferencesDialog> {
        match self {
            Self::Preferences(dialog) => Some(dialog.as_ref()),
            _ => None,
        }
    }

    /// Mutably access the preferences modal when it is active.
    pub fn as_preferences_mut(&mut self) -> Option<&mut PreferencesDialog> {
        match self {
            Self::Preferences(dialog) => Some(dialog.as_mut()),
            _ => None,
        }
    }

    /// Access the project-settings modal when it is active.
    pub fn as_project_settings(&self) -> Option<&ProjectSettingsDialog> {
        match self {
            Self::ProjectSettings(dialog) => Some(dialog.as_ref()),
            _ => None,
        }
    }

    /// Mutably access the project-settings modal when it is active.
    pub fn as_project_settings_mut(&mut self) -> Option<&mut ProjectSettingsDialog> {
        match self {
            Self::ProjectSettings(dialog) => Some(dialog.as_mut()),
            _ => None,
        }
    }

    /// Access the recovery confirmation modal when it is active.
    pub fn as_recovery(&self) -> Option<&RecoveryConfirmationDialog> {
        match self {
            Self::Recovery(dialog) => Some(dialog.as_ref()),
            _ => None,
        }
    }

    /// Access the sequence-settings modal when it is active.
    pub fn as_sequence_settings(&self) -> Option<&SequenceSettingsDialog> {
        match self {
            Self::SequenceSettings(dialog) => Some(dialog.as_ref()),
            _ => None,
        }
    }

    /// Mutably access the sequence-settings modal when it is active.
    pub fn as_sequence_settings_mut(&mut self) -> Option<&mut SequenceSettingsDialog> {
        match self {
            Self::SequenceSettings(dialog) => Some(dialog.as_mut()),
            _ => None,
        }
    }
}

impl Widget for ShellModal {
    fn id(&self) -> WidgetId {
        match self {
            Self::About(dialog) => dialog.id(),
            Self::NativeVisualQuestion(dialog) => dialog.id(),
            Self::Resource(dialog) => dialog.id(),
            Self::InterpretAsset(dialog) => dialog.id(),
            Self::NewProject(dialog) => dialog.id(),
            Self::PendingClose(dialog) => dialog.id(),
            Self::Preferences(dialog) => dialog.id(),
            Self::ProjectSettings(dialog) => dialog.id(),
            Self::Recovery(dialog) => dialog.id(),
            Self::SequenceSettings(dialog) => dialog.id(),
            Self::MusicalTime(dialog) => dialog.id(),
            Self::EffectImageInputs(dialog) => dialog.id(),
            Self::ExtensionPreview(dialog) => dialog.view.id(),
            Self::ExtensionComputing(dialog) => dialog.id(),
            Self::ExtensionScript(dialog) => dialog.view().id(),
            Self::ExtensionTool(dialog) => dialog.id(),
            Self::ClapPortPreset(dialog) => dialog.id(),
            Self::PanelDetails(dialog) => dialog.id(),
            Self::LayerCurves(dialog) => dialog.id(),
            Self::WorkspaceName(dialog) => dialog.id(),
            Self::ProjectPrompt(dialog) => dialog.id(),
        }
    }

    fn measure(&self, constraint: LayoutConstraint) -> Size {
        match self {
            Self::About(dialog) => dialog.measure(constraint),
            Self::NativeVisualQuestion(dialog) => dialog.measure(constraint),
            Self::Resource(dialog) => dialog.measure(constraint),
            Self::InterpretAsset(dialog) => dialog.measure(constraint),
            Self::NewProject(dialog) => dialog.measure(constraint),
            Self::PendingClose(dialog) => dialog.measure(constraint),
            Self::Preferences(dialog) => dialog.measure(constraint),
            Self::ProjectSettings(dialog) => dialog.measure(constraint),
            Self::Recovery(dialog) => dialog.measure(constraint),
            Self::SequenceSettings(dialog) => dialog.measure(constraint),
            Self::MusicalTime(dialog) => dialog.measure(constraint),
            Self::EffectImageInputs(dialog) => dialog.measure(constraint),
            Self::ExtensionPreview(dialog) => dialog.view.measure(constraint),
            Self::ExtensionComputing(dialog) => dialog.measure(constraint),
            Self::ExtensionScript(dialog) => dialog.view().measure(constraint),
            Self::ExtensionTool(dialog) => dialog.measure(constraint),
            Self::ClapPortPreset(dialog) => dialog.measure(constraint),
            Self::PanelDetails(dialog) => dialog.measure(constraint),
            Self::LayerCurves(dialog) => dialog.measure(constraint),
            Self::WorkspaceName(dialog) => dialog.measure(constraint),
            Self::ProjectPrompt(dialog) => dialog.measure(constraint),
        }
    }

    fn layout(&mut self, bounds: Rect) {
        match self {
            Self::About(dialog) => dialog.layout(bounds),
            Self::NativeVisualQuestion(dialog) => dialog.layout(bounds),
            Self::Resource(dialog) => dialog.layout(bounds),
            Self::InterpretAsset(dialog) => dialog.layout(bounds),
            Self::NewProject(dialog) => dialog.layout(bounds),
            Self::PendingClose(dialog) => dialog.layout(bounds),
            Self::Preferences(dialog) => dialog.layout(bounds),
            Self::ProjectSettings(dialog) => dialog.layout(bounds),
            Self::Recovery(dialog) => dialog.layout(bounds),
            Self::SequenceSettings(dialog) => dialog.layout(bounds),
            Self::MusicalTime(dialog) => dialog.layout(bounds),
            Self::EffectImageInputs(dialog) => dialog.layout(bounds),
            Self::ExtensionPreview(dialog) => dialog.view.layout(bounds),
            Self::ExtensionComputing(dialog) => dialog.layout(bounds),
            Self::ExtensionScript(dialog) => dialog.view_mut().layout(bounds),
            Self::ExtensionTool(dialog) => dialog.layout(bounds),
            Self::ClapPortPreset(dialog) => dialog.layout(bounds),
            Self::PanelDetails(dialog) => dialog.layout(bounds),
            Self::LayerCurves(dialog) => dialog.layout(bounds),
            Self::WorkspaceName(dialog) => dialog.layout(bounds),
            Self::ProjectPrompt(dialog) => dialog.layout(bounds),
        }
    }

    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        match self {
            Self::About(dialog) => dialog.event(event, ctx),
            Self::NativeVisualQuestion(dialog) => dialog.event(event, ctx),
            Self::Resource(dialog) => dialog.event(event, ctx),
            Self::InterpretAsset(dialog) => dialog.event(event, ctx),
            Self::NewProject(dialog) => dialog.event(event, ctx),
            Self::PendingClose(dialog) => dialog.event(event, ctx),
            Self::Preferences(dialog) => dialog.event(event, ctx),
            Self::ProjectSettings(dialog) => dialog.event(event, ctx),
            Self::Recovery(dialog) => dialog.event(event, ctx),
            Self::SequenceSettings(dialog) => dialog.event(event, ctx),
            Self::MusicalTime(dialog) => dialog.event(event, ctx),
            Self::EffectImageInputs(dialog) => dialog.event(event, ctx),
            Self::ExtensionPreview(dialog) => dialog.view.event(event, ctx),
            Self::ExtensionComputing(dialog) => dialog.event(event, ctx),
            Self::ExtensionScript(dialog) => dialog.view_mut().event(event, ctx),
            Self::ExtensionTool(dialog) => dialog.event(event, ctx),
            Self::ClapPortPreset(dialog) => dialog.event(event, ctx),
            Self::PanelDetails(dialog) => dialog.event(event, ctx),
            Self::LayerCurves(dialog) => dialog.event(event, ctx),
            Self::WorkspaceName(dialog) => dialog.event(event, ctx),
            Self::ProjectPrompt(dialog) => dialog.event(event, ctx),
        }
    }

    fn after_child_event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        // The modal occupies the dialog's place in the tree. Forward edits
        // while the destination still owns focus, before the first click.
        match self {
            Self::PanelDetails(dialog) => dialog.after_child_event(event, ctx),
            _ => EventResult::Ignored,
        }
    }

    fn paint(&self, ctx: &mut PaintContext) {
        match self {
            Self::About(dialog) => dialog.paint(ctx),
            Self::NativeVisualQuestion(dialog) => dialog.paint(ctx),
            Self::Resource(dialog) => dialog.paint(ctx),
            Self::InterpretAsset(dialog) => dialog.paint(ctx),
            Self::NewProject(dialog) => dialog.paint(ctx),
            Self::PendingClose(dialog) => dialog.paint(ctx),
            Self::Preferences(dialog) => dialog.paint(ctx),
            Self::ProjectSettings(dialog) => dialog.paint(ctx),
            Self::Recovery(dialog) => dialog.paint(ctx),
            Self::SequenceSettings(dialog) => dialog.paint(ctx),
            Self::MusicalTime(dialog) => dialog.paint(ctx),
            Self::EffectImageInputs(dialog) => dialog.paint(ctx),
            Self::ExtensionPreview(dialog) => dialog.view.paint(ctx),
            Self::ExtensionComputing(dialog) => dialog.paint(ctx),
            Self::ExtensionScript(dialog) => dialog.view().paint(ctx),
            Self::ExtensionTool(dialog) => dialog.paint(ctx),
            Self::ClapPortPreset(dialog) => dialog.paint(ctx),
            Self::PanelDetails(dialog) => dialog.paint(ctx),
            Self::LayerCurves(dialog) => dialog.paint(ctx),
            Self::WorkspaceName(dialog) => dialog.paint(ctx),
            Self::ProjectPrompt(dialog) => dialog.paint(ctx),
        }
    }

    fn hit_test(&self, point: Point) -> bool {
        match self {
            Self::About(dialog) => dialog.hit_test(point),
            Self::NativeVisualQuestion(dialog) => dialog.hit_test(point),
            Self::Resource(dialog) => dialog.hit_test(point),
            Self::InterpretAsset(dialog) => dialog.hit_test(point),
            Self::NewProject(dialog) => dialog.hit_test(point),
            Self::PendingClose(dialog) => dialog.hit_test(point),
            Self::Preferences(dialog) => dialog.hit_test(point),
            Self::ProjectSettings(dialog) => dialog.hit_test(point),
            Self::Recovery(dialog) => dialog.hit_test(point),
            Self::SequenceSettings(dialog) => dialog.hit_test(point),
            Self::MusicalTime(dialog) => dialog.hit_test(point),
            Self::EffectImageInputs(dialog) => dialog.hit_test(point),
            Self::ExtensionPreview(dialog) => dialog.view.hit_test(point),
            Self::ExtensionComputing(dialog) => dialog.hit_test(point),
            Self::ExtensionScript(dialog) => dialog.view().hit_test(point),
            Self::ExtensionTool(dialog) => dialog.hit_test(point),
            Self::ClapPortPreset(dialog) => dialog.hit_test(point),
            Self::PanelDetails(dialog) => dialog.hit_test(point),
            Self::LayerCurves(dialog) => dialog.hit_test(point),
            Self::WorkspaceName(dialog) => dialog.hit_test(point),
            Self::ProjectPrompt(dialog) => dialog.hit_test(point),
        }
    }

    fn overlay_hit_test(&self, point: Point) -> bool {
        self.hit_test(point)
    }

    fn can_focus(&self) -> bool {
        match self {
            Self::About(dialog) => dialog.can_focus(),
            Self::NativeVisualQuestion(dialog) => dialog.can_focus(),
            Self::Resource(dialog) => dialog.can_focus(),
            Self::InterpretAsset(dialog) => dialog.can_focus(),
            Self::NewProject(dialog) => dialog.can_focus(),
            Self::PendingClose(dialog) => dialog.can_focus(),
            Self::Preferences(dialog) => dialog.can_focus(),
            Self::ProjectSettings(dialog) => dialog.can_focus(),
            Self::Recovery(dialog) => dialog.can_focus(),
            Self::SequenceSettings(dialog) => dialog.can_focus(),
            Self::MusicalTime(dialog) => dialog.can_focus(),
            Self::EffectImageInputs(dialog) => dialog.can_focus(),
            Self::ExtensionPreview(dialog) => dialog.view.can_focus(),
            Self::ExtensionComputing(dialog) => dialog.can_focus(),
            Self::ExtensionScript(dialog) => dialog.view().can_focus(),
            Self::ExtensionTool(dialog) => dialog.can_focus(),
            Self::ClapPortPreset(dialog) => dialog.can_focus(),
            Self::PanelDetails(dialog) => dialog.can_focus(),
            Self::LayerCurves(dialog) => dialog.can_focus(),
            Self::WorkspaceName(dialog) => dialog.can_focus(),
            Self::ProjectPrompt(dialog) => dialog.can_focus(),
        }
    }

    fn accepts_text_input(&self) -> bool {
        match self {
            Self::About(dialog) => dialog.accepts_text_input(),
            Self::NativeVisualQuestion(dialog) => dialog.accepts_text_input(),
            Self::Resource(dialog) => dialog.accepts_text_input(),
            Self::InterpretAsset(dialog) => dialog.accepts_text_input(),
            Self::NewProject(dialog) => dialog.accepts_text_input(),
            Self::PendingClose(dialog) => dialog.accepts_text_input(),
            Self::Preferences(dialog) => dialog.accepts_text_input(),
            Self::ProjectSettings(dialog) => dialog.accepts_text_input(),
            Self::Recovery(dialog) => dialog.accepts_text_input(),
            Self::SequenceSettings(dialog) => dialog.accepts_text_input(),
            Self::MusicalTime(dialog) => dialog.accepts_text_input(),
            Self::EffectImageInputs(dialog) => dialog.accepts_text_input(),
            Self::ExtensionPreview(dialog) => dialog.view.accepts_text_input(),
            Self::ExtensionComputing(dialog) => dialog.accepts_text_input(),
            Self::ExtensionScript(dialog) => dialog.view().accepts_text_input(),
            Self::ExtensionTool(dialog) => dialog.accepts_text_input(),
            Self::ClapPortPreset(dialog) => dialog.accepts_text_input(),
            Self::PanelDetails(dialog) => dialog.accepts_text_input(),
            Self::LayerCurves(dialog) => dialog.accepts_text_input(),
            Self::WorkspaceName(dialog) => dialog.accepts_text_input(),
            Self::ProjectPrompt(dialog) => dialog.accepts_text_input(),
        }
    }

    fn child_count(&self) -> usize {
        match self {
            Self::About(dialog) => dialog.child_count(),
            Self::NativeVisualQuestion(dialog) => dialog.child_count(),
            Self::Resource(dialog) => dialog.child_count(),
            Self::InterpretAsset(dialog) => dialog.child_count(),
            Self::NewProject(dialog) => dialog.child_count(),
            Self::PendingClose(dialog) => dialog.child_count(),
            Self::Preferences(dialog) => dialog.child_count(),
            Self::ProjectSettings(dialog) => dialog.child_count(),
            Self::Recovery(dialog) => dialog.child_count(),
            Self::SequenceSettings(dialog) => dialog.child_count(),
            Self::MusicalTime(dialog) => dialog.child_count(),
            Self::EffectImageInputs(dialog) => dialog.child_count(),
            Self::ExtensionPreview(dialog) => dialog.view.child_count(),
            Self::ExtensionComputing(dialog) => dialog.child_count(),
            Self::ExtensionScript(dialog) => dialog.view().child_count(),
            Self::ExtensionTool(dialog) => dialog.child_count(),
            Self::ClapPortPreset(dialog) => dialog.child_count(),
            Self::PanelDetails(dialog) => dialog.child_count(),
            Self::LayerCurves(dialog) => dialog.child_count(),
            Self::WorkspaceName(dialog) => dialog.child_count(),
            Self::ProjectPrompt(dialog) => dialog.child_count(),
        }
    }

    fn child(&self, index: usize) -> Option<&dyn Widget> {
        match self {
            Self::About(dialog) => dialog.child(index),
            Self::NativeVisualQuestion(dialog) => dialog.child(index),
            Self::Resource(dialog) => dialog.child(index),
            Self::InterpretAsset(dialog) => dialog.child(index),
            Self::NewProject(dialog) => dialog.child(index),
            Self::PendingClose(dialog) => dialog.child(index),
            Self::Preferences(dialog) => dialog.child(index),
            Self::ProjectSettings(dialog) => dialog.child(index),
            Self::Recovery(dialog) => dialog.child(index),
            Self::SequenceSettings(dialog) => dialog.child(index),
            Self::MusicalTime(dialog) => dialog.child(index),
            Self::EffectImageInputs(dialog) => dialog.child(index),
            Self::ExtensionPreview(dialog) => dialog.view.child(index),
            Self::ExtensionComputing(dialog) => dialog.child(index),
            Self::ExtensionScript(dialog) => dialog.view().child(index),
            Self::ExtensionTool(dialog) => dialog.child(index),
            Self::ClapPortPreset(dialog) => dialog.child(index),
            Self::PanelDetails(dialog) => dialog.child(index),
            Self::LayerCurves(dialog) => dialog.child(index),
            Self::WorkspaceName(dialog) => dialog.child(index),
            Self::ProjectPrompt(dialog) => dialog.child(index),
        }
    }

    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        match self {
            Self::About(dialog) => dialog.child_mut(index),
            Self::NativeVisualQuestion(dialog) => dialog.child_mut(index),
            Self::Resource(dialog) => dialog.child_mut(index),
            Self::InterpretAsset(dialog) => dialog.child_mut(index),
            Self::NewProject(dialog) => dialog.child_mut(index),
            Self::PendingClose(dialog) => dialog.child_mut(index),
            Self::Preferences(dialog) => dialog.child_mut(index),
            Self::ProjectSettings(dialog) => dialog.child_mut(index),
            Self::Recovery(dialog) => dialog.child_mut(index),
            Self::SequenceSettings(dialog) => dialog.child_mut(index),
            Self::MusicalTime(dialog) => dialog.child_mut(index),
            Self::EffectImageInputs(dialog) => dialog.child_mut(index),
            Self::ExtensionPreview(dialog) => dialog.view.child_mut(index),
            Self::ExtensionComputing(dialog) => dialog.child_mut(index),
            Self::ExtensionScript(dialog) => dialog.view_mut().child_mut(index),
            Self::ExtensionTool(dialog) => dialog.child_mut(index),
            Self::ClapPortPreset(dialog) => dialog.child_mut(index),
            Self::PanelDetails(dialog) => dialog.child_mut(index),
            Self::LayerCurves(dialog) => dialog.child_mut(index),
            Self::WorkspaceName(dialog) => dialog.child_mut(index),
            Self::ProjectPrompt(dialog) => dialog.child_mut(index),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_modal_exposes_dialog_keyboard_focus() {
        let modal = ShellModal::preferences_with_tab(
            AppUiPreferencesModel::default(),
            PreferencesDialogTab::Shortcuts,
        );

        assert!(modal.can_focus());
    }
}
